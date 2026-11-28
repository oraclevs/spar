use spar::{Engine, PreparedRuntime, RuntimeContext, Value};

#[test]
fn prepared_runtime_calls_same_compiled_function_twice() {
    let engine = Engine::default();
    let program = engine
        .compile_source("fn double(value: int) -> int { return value * 2; };")
        .expect("compile");
    let function = program.function_entry("double").expect("function");
    let runtime = PreparedRuntime::new(
        program.clone(),
        RuntimeContext::for_base_dir(program.base_dir()),
    )
    .expect("prepare");
    for (input, expected) in [(2, 4), (7, 14)] {
        let result = runtime
            .call(
                Value::Function(function),
                vec![Value::Int(input)],
                RuntimeContext::for_base_dir(program.base_dir()),
            )
            .expect("call");
        assert_eq!(result, Value::Int(expected));
    }
}
