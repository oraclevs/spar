use std::collections::{HashMap, VecDeque};

use crate::compiled::FunctionId;
use crate::{PromiseHandle, SparError, Value};

#[derive(Clone, Debug)]
pub(crate) enum RuntimeFault {
    // Boxed so `Result<Value, RuntimeFault>` stays small on the hot path.
    Raised(Box<SparError>),
    Fatal(Box<SparError>),
    /// Internal control flow from a `return` inside an expression scope.
    Return(Value),
    Break,
    Continue,
    /// A spawned task's own execution called `exit(code:)`. This is not a
    /// user-facing error — it's a side channel from a worker-side `Runtime`
    /// (whose `RuntimeContext` is an isolated `spawn_child()` copy, so
    /// setting `requested_exit` on it is invisible to the awaiting side)
    /// back to whichever `Runtime` `await`s this task's promise, so it can
    /// apply the same exit request to its own context and keep the
    /// existing per-statement unwind-on-`requested_exit` mechanism working
    /// across an `await` boundary the same way it always did within one
    /// thread. See `Runtime::apply_exit_and_unwrap`.
    Exit(i32),
}

impl RuntimeFault {
    /// The call expression at `call_span` produced this fault.
    pub(crate) fn note_call(self, call_span: &crate::error::Span) -> Self {
        self.map_error(|error| {
            let trace = error.traced_mut();
            // The call itself never happened (its arguments failed).
            if std::mem::take(&mut trace.suppress_next_note) {
                return;
            }
            trace.note_call(call_span.clone());
        })
    }

    /// The fault is leaving the user function `function`.
    pub(crate) fn leave_function(self, function: &str) -> Self {
        self.map_error(|error| {
            let at = error.span().clone();
            let trace = error.traced_mut();
            // An argument failed before the callee started: it has no frame.
            if std::mem::take(&mut trace.suppress_next_leave) {
                trace.suppress_next_note = true;
                return;
            }
            trace.push_frame(function, &at);
        })
    }

    /// The fault came from evaluating a call's arguments, so the callee
    /// being called never ran and must not appear in the trace.
    pub(crate) fn in_arguments(self) -> Self {
        self.map_error(|error| error.traced_mut().suppress_next_leave = true)
    }

    fn map_error(self, apply: impl FnOnce(&mut SparError)) -> Self {
        match self {
            Self::Raised(mut error) => {
                apply(&mut error);
                Self::Raised(error)
            }
            Self::Fatal(mut error) => {
                apply(&mut error);
                Self::Fatal(error)
            }
            flow @ (Self::Exit(_) | Self::Return(_) | Self::Break | Self::Continue) => flow,
        }
    }

    pub(crate) fn into_error(self) -> SparError {
        match self {
            Self::Raised(error) | Self::Fatal(error) => *error,
            // Should never actually surface: every place that consumes a
            // task's result (`drive_promise`, `race`, `timeout`) translates
            // `Exit` before it can reach a caller that renders it as a
            // diagnostic. This is a defensive fallback, not a normal path.
            Self::Exit(code) => SparError::EvalError {
                message: format!(
                    "internal runtime error: exit request (code {code}) was not applied \
                     before its promise result was rendered as an error"
                ),
                span: crate::error::Span::dummy(),
            },
            Self::Return(_) => SparError::EvalError {
                message: "internal runtime error: return escaped its function".into(),
                span: crate::error::Span::dummy(),
            },
            Self::Break | Self::Continue => SparError::EvalError {
                message: "loop control escaped its enclosing loop".into(),
                span: crate::error::Span::dummy(),
            },
        }
    }
}

impl std::fmt::Display for RuntimeFault {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Raised(error) | Self::Fatal(error) => error.fmt(formatter),
            Self::Exit(code) => write!(formatter, "exit request (code {code})"),
            Self::Return(_) => write!(formatter, "return escaped its function"),
            Self::Break => write!(formatter, "break escaped its enclosing loop"),
            Self::Continue => write!(formatter, "continue escaped its enclosing loop"),
        }
    }
}

impl From<SparError> for RuntimeFault {
    fn from(error: SparError) -> Self {
        Self::Raised(Box::new(error))
    }
}

#[derive(Debug)]
pub(crate) struct TaskInvocation {
    pub(crate) function: FunctionId,
    pub(crate) arguments: Vec<Value>,
    pub(crate) type_bindings: Vec<(String, crate::runtime::RuntimeTypeBinding)>,
    pub(crate) context: crate::runtime::context::RuntimeContext,
    /// The spawning `Runtime`'s `call_depth`. Entering the task function
    /// increments it once, just as a synchronous function call does.
    /// Each worker-side `Runtime` built to run this task starts its
    /// `call_depth` from here instead of 0 — otherwise `MAX_CALL_DEPTH`
    /// never trips for recursion that goes through `async fn`/`await`
    /// (every nested async call would reset the counter), turning a
    /// language-level "recursion too deep" diagnostic into an unbounded
    /// resource consumer instead.
    pub(crate) call_depth: usize,
}

enum TaskState {
    Pending(Box<TaskInvocation>),
    Running,
    Ready(Result<Value, RuntimeFault>),
    Cancelled,
}

#[derive(Default)]
pub(crate) struct TaskTable {
    next_id: u64,
    queue: VecDeque<PromiseHandle>,
    states: HashMap<u64, TaskState>,
    owners: HashMap<u64, std::sync::Weak<()>>,
    created: HashMap<u64, std::time::Instant>,
    fatal: Option<RuntimeFault>,
}

impl TaskTable {
    fn sweep(&mut self) {
        self.states.retain(|id, state| {
            matches!(state, TaskState::Pending(_) | TaskState::Running)
                || self
                    .owners
                    .get(id)
                    .is_some_and(|owner| owner.strong_count() > 0)
        });
        self.owners.retain(|id, _| self.states.contains_key(id));
        self.created.retain(|id, _| self.states.contains_key(id));
    }

    #[cfg(test)]
    pub(crate) fn spawn(
        &mut self,
        function: FunctionId,
        arguments: Vec<Value>,
        context: crate::runtime::context::RuntimeContext,
        call_depth: usize,
    ) -> PromiseHandle {
        self.spawn_typed(function, arguments, Vec::new(), context, call_depth)
    }

    pub(crate) fn spawn_typed(
        &mut self,
        function: FunctionId,
        arguments: Vec<Value>,
        type_bindings: Vec<(String, crate::runtime::RuntimeTypeBinding)>,
        context: crate::runtime::context::RuntimeContext,
        call_depth: usize,
    ) -> PromiseHandle {
        self.sweep();
        let handle = PromiseHandle::new(self.next_id);
        self.next_id += 1;
        self.states.insert(
            handle.id(),
            TaskState::Pending(Box::new(TaskInvocation {
                function,
                arguments,
                type_bindings,
                context,
                call_depth,
            })),
        );
        self.owners.insert(handle.id(), handle.lifetime());
        self.created.insert(handle.id(), std::time::Instant::now());
        self.queue.push_back(handle.clone());
        handle
    }

    /// A promise completed from outside the pool (native async operations). It starts `Running`,
    /// so awaiting it blocks until `complete_if_running` or shutdown cancels it.
    pub(crate) fn create_running(&mut self) -> PromiseHandle {
        self.sweep();
        let handle = PromiseHandle::new(self.next_id);
        self.next_id += 1;
        self.states.insert(handle.id(), TaskState::Running);
        self.owners.insert(handle.id(), handle.lifetime());
        self.created.insert(handle.id(), std::time::Instant::now());
        handle
    }

    /// Completes `handle` only if it is still `Running`; false when it was cancelled/settled.
    pub(crate) fn complete_if_running(
        &mut self,
        handle: &PromiseHandle,
        result: Result<Value, RuntimeFault>,
    ) -> bool {
        match self.states.get(&handle.id()) {
            Some(TaskState::Running) => {
                if let Err(fault @ RuntimeFault::Fatal(_)) = &result {
                    self.fatal.get_or_insert_with(|| fault.clone());
                }
                self.states.insert(handle.id(), TaskState::Ready(result));
                self.sweep();
                true
            }
            _ => false,
        }
    }

    /// When the promise was created; deadlines are measured from here so a
    /// promise that was slow to run still counts against its timeout.
    pub(crate) fn created_at(&self, handle: &PromiseHandle) -> Option<std::time::Instant> {
        self.created.get(&handle.id()).copied()
    }

    pub(crate) fn start(&mut self, handle: &PromiseHandle) -> Result<TaskInvocation, TaskStatus> {
        let Some(state) = self.states.get_mut(&handle.id()) else {
            return Err(TaskStatus::Unknown);
        };
        match state {
            TaskState::Pending(_) => {
                // `RuntimeContext` (inside `TaskInvocation`) intentionally
                // isn't `Clone` — it owns per-task resource handles — so the
                // invocation is moved out of `Pending` rather than cloned.
                let TaskState::Pending(invocation) = std::mem::replace(state, TaskState::Running)
                else {
                    unreachable!("state was just matched as Pending")
                };
                Ok(*invocation)
            }
            TaskState::Running => Err(TaskStatus::Running),
            TaskState::Ready(result) => Err(TaskStatus::Ready(result.clone())),
            TaskState::Cancelled => Err(TaskStatus::Cancelled),
        }
    }

    pub(crate) fn next_pending(&mut self) -> Option<(PromiseHandle, TaskInvocation)> {
        while let Some(handle) = self.queue.pop_front() {
            if let Ok(invocation) = self.start(&handle) {
                return Some((handle, invocation));
            }
        }
        None
    }

    pub(crate) fn status(&self, handle: &PromiseHandle) -> TaskStatus {
        match self.states.get(&handle.id()) {
            Some(TaskState::Pending(_)) => TaskStatus::Pending,
            Some(TaskState::Running) => TaskStatus::Running,
            Some(TaskState::Ready(result)) => TaskStatus::Ready(result.clone()),
            Some(TaskState::Cancelled) => TaskStatus::Cancelled,
            None => TaskStatus::Unknown,
        }
    }

    pub(crate) fn complete(&mut self, handle: &PromiseHandle, result: Result<Value, RuntimeFault>) {
        if let Err(fault @ RuntimeFault::Fatal(_)) = &result {
            self.fatal.get_or_insert_with(|| fault.clone());
        }
        self.states.insert(handle.id(), TaskState::Ready(result));
        self.sweep();
    }

    pub(crate) fn cancel_pending(&mut self) {
        for state in self.states.values_mut() {
            if matches!(state, TaskState::Pending(_) | TaskState::Running) {
                *state = TaskState::Cancelled;
            }
        }
        self.queue.clear();
    }

    /// Whether any task is still `Pending` or `Running` — used to wait for
    /// every spawned task (including ones nothing ever `await`s) to reach a
    /// final state before an entry point declares success.
    pub(crate) fn any_unsettled(&self) -> bool {
        self.states
            .values()
            .any(|state| matches!(state, TaskState::Pending(_) | TaskState::Running))
    }

    /// The first `Fatal` fault among completed tasks, if any — a panic
    /// inside a spawned-but-never-`await`ed task must still abort the
    /// program, the same way it did under the old single-threaded
    /// cooperative scheduler (where every statement ticked the queue).
    pub(crate) fn first_fatal(&self) -> Option<RuntimeFault> {
        self.fatal.clone()
    }
}

#[derive(Debug)]
pub(crate) enum TaskStatus {
    Unknown,
    Pending,
    Running,
    Ready(Result<Value, RuntimeFault>),
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_context() -> crate::runtime::context::RuntimeContext {
        crate::runtime::context::RuntimeContext::new(std::path::PathBuf::from("/tmp"))
    }

    #[test]
    fn spawned_task_captures_a_context_snapshot() {
        let mut tasks = TaskTable::default();
        let ctx = crate::runtime::context::RuntimeContext::new(std::path::PathBuf::from("/tmp"));
        let handle = tasks.spawn(FunctionId(1), Vec::new(), ctx.spawn_child(), 0);
        let invocation = tasks.start(&handle).unwrap();
        assert_eq!(invocation.context.cwd(), std::path::Path::new("/tmp"));
    }

    #[test]
    fn completed_task_is_started_only_once() {
        let mut tasks = TaskTable::default();
        let handle = tasks.spawn(FunctionId(7), vec![Value::Int(3)], test_context(), 0);
        let invocation = tasks.start(&handle).unwrap();
        assert_eq!(invocation.function, FunctionId(7));
        tasks.complete(&handle, Ok(Value::Int(4)));

        assert!(matches!(
            tasks.start(&handle),
            Err(TaskStatus::Ready(Ok(Value::Int(4))))
        ));
    }

    #[test]
    fn pending_tasks_are_cancelled_at_shutdown() {
        let mut tasks = TaskTable::default();
        let handle = tasks.spawn(FunctionId(1), Vec::new(), test_context(), 0);
        tasks.cancel_pending();
        assert!(matches!(tasks.start(&handle), Err(TaskStatus::Cancelled)));
    }

    #[test]
    fn running_tasks_are_cancelled_at_shutdown() {
        let mut tasks = TaskTable::default();
        let handle = tasks.spawn(FunctionId(1), Vec::new(), test_context(), 0);
        tasks.start(&handle).unwrap();
        tasks.cancel_pending();
        assert!(matches!(tasks.status(&handle), TaskStatus::Cancelled));
    }

    #[test]
    fn starting_a_running_task_reports_a_cycle_candidate() {
        let mut tasks = TaskTable::default();
        let handle = tasks.spawn(FunctionId(1), Vec::new(), test_context(), 0);
        assert!(tasks.start(&handle).is_ok());
        assert!(matches!(tasks.start(&handle), Err(TaskStatus::Running)));
    }

    #[test]
    fn queued_task_reports_pending_until_the_scheduler_starts_it() {
        let mut tasks = TaskTable::default();
        let handle = tasks.spawn(FunctionId(1), Vec::new(), test_context(), 0);
        assert!(matches!(tasks.status(&handle), TaskStatus::Pending));
        assert!(tasks.next_pending().is_some());
        assert!(matches!(tasks.status(&handle), TaskStatus::Running));
    }

    #[test]
    fn completed_results_live_only_while_a_handle_is_owned() {
        let mut tasks = TaskTable::default();
        let handle = tasks.create_running();
        let copy = handle.clone();
        assert!(tasks.complete_if_running(&handle, Ok(Value::Int(7))));
        drop(handle);
        let another = tasks.create_running();
        assert!(matches!(
            tasks.status(&copy),
            TaskStatus::Ready(Ok(Value::Int(7)))
        ));
        assert!(matches!(
            tasks.status(&copy),
            TaskStatus::Ready(Ok(Value::Int(7)))
        ));
        drop(copy);
        tasks.complete(&another, Ok(Value::Int(8)));
        let _next = tasks.create_running();
        assert_eq!(tasks.states.len(), 2);
        assert_eq!(tasks.created.len(), 2);
        drop(another);
        for _ in 0..1_000 {
            let handle = tasks.create_running();
            tasks.complete(&handle, Ok(Value::String("result".repeat(1_000))));
            drop(handle);
        }
        let _last = tasks.create_running();
        assert_eq!(tasks.states.len(), 2);
    }

    #[test]
    fn detached_fatal_survives_result_reclamation() {
        let mut tasks = TaskTable::default();
        let handle = tasks.create_running();
        tasks.complete(
            &handle,
            Err(RuntimeFault::Fatal(Box::new(SparError::EvalError {
                message: "detached panic".into(),
                span: crate::Span::dummy(),
            }))),
        );
        drop(handle);
        let _next = tasks.create_running();
        assert_eq!(tasks.states.len(), 1);
        assert!(tasks
            .first_fatal()
            .unwrap()
            .to_string()
            .contains("detached panic"));
    }
}
