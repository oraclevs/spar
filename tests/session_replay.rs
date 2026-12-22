use spar::{ConfigValue, Engine, HostFunction, HostRegistry, InteractiveEvalResult};
use std::fs;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[test]
fn callable_initializer_host_effect_runs_once_across_submissions() {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let mut hosts = HostRegistry::new();
    hosts
        .register(HostFunction::new(
            "probe",
            "bump",
            vec![],
            spar::ast::SparType::Int,
            move |_| {
                observed.fetch_add(1, Ordering::SeqCst);
                Ok(ConfigValue::Int(2))
            },
        ))
        .unwrap();
    let mut session = Engine::default().with_hosts(hosts).session();
    session
        .eval("fn make() -> fn(value: int) -> int { var base: int = probe::bump(); return |value: int| value + base; }; var f: fn(value: int) -> int = make();")
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    session.eval("var mut marker: int = 1;").unwrap();
    session.eval("marker = 2;").unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        session.eval_interactive("f(value: 3);").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(5))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn callable_capture_and_mutable_global_survive_replay_and_failed_submission() {
    let mut session = Engine::default().session();
    session
        .eval("var mut base: int = 1; fn make() -> fn(value: int) -> int { var captured: int = base; base = base + 1; return |value: int| value + captured; }; var f: fn(value: int) -> int = make();")
        .unwrap();
    assert_eq!(session.value("base"), Some(&ConfigValue::Int(2)));
    assert_eq!(
        session.eval_interactive("f(value: 3);").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(4))
    );
    assert_eq!(session.value("base"), Some(&ConfigValue::Int(2)));
    assert!(session.eval("var broken: int = missingName;").is_err());
    assert!(session
        .eval("fn fail() -> fn(value: int) -> int { panic(message: \"boom\"); return |value: int| value; }; var failed: fn(value: int) -> int = fail();")
        .is_err());
    assert_eq!(
        session.eval_interactive("f(value: 5);").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(6))
    );
    assert_eq!(session.value("base"), Some(&ConfigValue::Int(2)));
    session.eval("base = 20;").unwrap();
    assert_eq!(
        session.eval_interactive("f(value: 7);").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(8))
    );
    assert_eq!(session.value("base"), Some(&ConfigValue::Int(20)));
}

#[test]
fn imported_function_in_cached_closure_rebinds_after_import_order_changes() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("z.spar"),
        "export fn plus(value: int) -> int { return value + 3; };",
    )
    .unwrap();
    fs::write(
        root.path().join("a.spar"),
        "export fn other(value: int) -> int { return value * 2; };",
    )
    .unwrap();
    let mut session = Engine::default().with_base_dir(root.path()).session();
    session
        .eval("use mod z::plus; fn make() -> fn(value: int) -> int { return |value: int| plus(value: value); }; var f: fn(value: int) -> int = make();")
        .unwrap();
    session.eval("use mod a::other;").unwrap();
    assert_eq!(
        session.eval_interactive("f(value: 4);").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(7))
    );
}

#[test]
fn new_prefix_assignment_runs_once_against_persisted_globals() {
    let mut session = Engine::default().session();
    session
        .eval("var mut base: int = 1; var f: fn(value: int) -> int = |value: int| value + base;")
        .unwrap();
    assert_eq!(
        session
            .eval_interactive("base = base + 4; f(value: base);")
            .unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(10))
    );
    assert_eq!(session.value("base"), Some(&ConfigValue::Int(5)));
    assert_eq!(
        session.eval_interactive("f(value: base);").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(10))
    );
    assert_eq!(session.value("base"), Some(&ConfigValue::Int(5)));
}

#[test]
fn imported_module_initializer_does_not_replay_when_called_again() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("z.spar"),
        "var tick: int = probe::bump(); export fn plus(value: int) -> int { return value + tick; };",
    )
    .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let mut hosts = HostRegistry::new();
    hosts
        .register(HostFunction::new(
            "probe",
            "bump",
            vec![],
            spar::ast::SparType::Int,
            move |_| {
                observed.fetch_add(1, Ordering::SeqCst);
                Ok(ConfigValue::Int(2))
            },
        ))
        .unwrap();
    let mut session = Engine::default()
        .with_base_dir(root.path())
        .with_hosts(hosts)
        .session();
    session.eval("use mod z::plus;").unwrap();
    assert_eq!(
        session.eval_interactive("plus(value: 1);").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(3))
    );
    assert_eq!(
        session.eval_interactive("plus(value: 2);").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(4))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn imported_callable_global_keeps_capture_across_submissions() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("z.spar"),
        "fn make() -> fn(value: int) -> int { var offset: int = probe::bump(); return |value: int| value + offset; }; var f: fn(value: int) -> int = make(); export fn plus(value: int) -> int { return f(value: value); };",
    )
    .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let mut hosts = HostRegistry::new();
    hosts
        .register(HostFunction::new(
            "probe",
            "bump",
            vec![],
            spar::ast::SparType::Int,
            move |_| {
                observed.fetch_add(1, Ordering::SeqCst);
                Ok(ConfigValue::Int(2))
            },
        ))
        .unwrap();
    let mut session = Engine::default()
        .with_base_dir(root.path())
        .with_hosts(hosts)
        .session();
    session.eval("use mod z::plus;").unwrap();
    assert_eq!(
        session.eval_interactive("plus(value: 1);").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(3))
    );
    assert_eq!(
        session.eval_interactive("plus(value: 2);").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(4))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn edited_imported_module_refreshes_its_global_state() {
    let root = tempfile::tempdir().unwrap();
    let module = root.path().join("z.spar");
    fs::write(
        &module,
        "var answer: int = 1; export fn get() -> int { return answer; };",
    )
    .unwrap();
    let mut session = Engine::default().with_base_dir(root.path()).session();
    session.eval("use mod z::get;").unwrap();
    assert_eq!(
        session.eval_interactive("get();").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(1))
    );
    fs::write(
        &module,
        "var answer: int = 5; export fn get() -> int { return answer; };",
    )
    .unwrap();
    assert_eq!(
        session.eval_interactive("get();").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(5))
    );
}

#[test]
fn cached_callable_keeps_its_overload_after_import_reorder() {
    let root = tempfile::tempdir().unwrap();
    let module = root.path().join("z.spar");
    fs::write(
        &module,
        "export fn choose(value: int) -> int { return value + 1; }; export fn choose(value: string) -> int { return value.length(); };",
    )
    .unwrap();
    let mut session = Engine::default().with_base_dir(root.path()).session();
    session
        .eval("use mod z::choose; fn make() -> fn(value: int) -> int { return |value: int| choose(value: value); }; var f: fn(value: int) -> int = make();")
        .unwrap();
    assert_eq!(
        session.eval_interactive("f(value: 4);").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(5))
    );
    fs::write(
        &module,
        "export fn choose(value: string) -> int { return value.length(); }; export fn choose(value: int) -> int { return value + 2; };",
    )
    .unwrap();
    assert_eq!(
        session.eval_interactive("f(value: 4);").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(6))
    );
}

#[test]
fn changing_a_dependency_refreshes_importer_initializers() {
    let root = tempfile::tempdir().unwrap();
    let provider = root.path().join("a.spar");
    fs::write(&provider, "export var answer: int = 1;").unwrap();
    fs::write(
        root.path().join("b.spar"),
        "use mod a as a; var derived: int = a::answer + 1; export fn get() -> int { return derived; };",
    )
    .unwrap();
    let mut session = Engine::default().with_base_dir(root.path()).session();
    session.eval("use mod b as b;").unwrap();
    assert_eq!(
        session.eval_interactive("b::get();").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(2))
    );
    fs::write(&provider, "export var answer: int = 5;").unwrap();
    assert_eq!(
        session.eval_interactive("b::get();").unwrap(),
        InteractiveEvalResult::Value(ConfigValue::Int(6))
    );
}

#[test]
fn unused_changed_imported_function_does_not_block_submission() {
    let root = tempfile::tempdir().unwrap();
    let module = root.path().join("a.spar");
    fs::write(&module, "fn unused(value: int) -> int { return value; };").unwrap();
    let mut session = Engine::default().with_base_dir(root.path()).session();
    session.eval("use mod a as a;").unwrap();
    fs::write(
        &module,
        "fn unused(value: string) -> int { return value.length(); };",
    )
    .unwrap();
    session.eval("var x: int = 2;").unwrap();
    assert_eq!(session.value("x"), Some(&ConfigValue::Int(2)));
}

#[test]
fn initially_empty_import_refreshes_when_it_gains_a_global() {
    let root = tempfile::tempdir().unwrap();
    let module = root.path().join("a.spar");
    fs::write(&module, "// initially empty\n").unwrap();
    let mut session = Engine::default().with_base_dir(root.path()).session();
    session.eval("use mod a as a;").unwrap();
    fs::write(&module, "export var answer: int = 5;").unwrap();
    session.eval("var result: int = a::answer;").unwrap();
    assert_eq!(session.value("result"), Some(&ConfigValue::Int(5)));
}
