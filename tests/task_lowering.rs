use spar::runner::{BoundValue, TaskDependency, TaskInvocation, TemplatePart};
use spar::{CompileOptions, Compiler};
use std::fs;
use tempfile::tempdir;

fn compile(src: &str) -> spar::Compilation {
    Compiler::new(CompileOptions::default()).compile(src)
}

fn errors_contain(compilation: &spar::Compilation, needle: &str) -> bool {
    compilation
        .errors
        .iter()
        .any(|e| format!("{e}").contains(needle) || format!("{e:?}").contains(needle))
}

#[test]
fn parameterized_dependency_binds_before_running_its_parent() {
    let compilation = compile(
        r#"
        task Default(name: string = "dev") { run { echo 'Am First'; }; };
        task StartUp {
            dependsOn: [Default(name: "prod")];
            run { echo 'i have started'; };
        };
        "#,
    );
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let tasks = compilation.tasks.unwrap();
    let plan = tasks
        .plan(&TaskInvocation {
            task: "StartUp".into(),
            arguments: vec![],
        })
        .unwrap();
    assert_eq!(plan.tasks.len(), 2);
    assert_eq!(plan.tasks[0].task.name, "Default");
    assert_eq!(
        plan.tasks[0].parameter_values.get("name"),
        Some(&BoundValue::Scalar("prod".into()))
    );
    assert_eq!(plan.tasks[1].task.name, "StartUp");
}

#[test]
fn dependency_graph_deduplicates_normalized_arguments() {
    let compilation = compile(
        r#"
        task Build(target: string = "dev") { run { echo ${target}; }; };
        task Root {
            dependsOn: [Build, Build(target: "dev"), Build(target: "prod")];
            run { echo root; };
        };
        "#,
    );
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let plan = compilation
        .tasks
        .unwrap()
        .plan(&TaskInvocation {
            task: "Root".into(),
            arguments: vec![],
        })
        .unwrap();
    assert_eq!(plan.tasks.len(), 3);
    assert_eq!(
        plan.tasks[0].parameter_values.get("target"),
        Some(&BoundValue::Scalar("dev".into()))
    );
    assert_eq!(
        plan.tasks[1].parameter_values.get("target"),
        Some(&BoundValue::Scalar("prod".into()))
    );
    assert_eq!(plan.tasks[2].task.name, "Root");
}

#[test]
fn dependency_binding_preserves_optional_variadic_parameters() {
    let compilation = compile(
        r#"
        task Build(*tags: string) { run { echo build; }; };
        task Root {
            dependsOn: [Build, Build(tags: "a", tags: "b")];
            run { echo root; };
        };
        "#,
    );
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let plan = compilation
        .tasks
        .unwrap()
        .plan(&TaskInvocation {
            task: "Root".into(),
            arguments: vec![],
        })
        .unwrap();
    assert_eq!(plan.tasks.len(), 3);
    assert_eq!(
        plan.tasks[0].parameter_values.get("tags"),
        Some(&BoundValue::Variadic(vec![]))
    );
    assert_eq!(
        plan.tasks[1].parameter_values.get("tags"),
        Some(&BoundValue::Variadic(vec!["a".into(), "b".into()]))
    );
}

#[test]
fn task_dependency_arguments_are_checked_without_execution() {
    let base = "task Build(target: string) { run { echo ${target}; }; }; task Root { dependsOn: [%DEP%]; run { echo root; }; };";
    for (dependency, expected) in [
        ("Build", "missing required argument"),
        ("Build(wrong: \"dev\")", "no parameter named"),
        (
            "Build(target: \"dev\", target: \"prod\")",
            "repeats argument",
        ),
        ("Build(target: 4)", "must be a string"),
        (
            "Build(target: env(name: \"HOME\"))",
            "side-effect-free literals",
        ),
        (
            r#"Build(target: "${env(name: "HOME")}")"#,
            "side-effect-free literals",
        ),
    ] {
        let compilation = compile(&base.replace("%DEP%", dependency));
        assert!(
            errors_contain(&compilation, expected),
            "{dependency}: {:?}",
            compilation.errors
        );
    }
}

#[test]
fn parameterized_dependency_cycle_reports_bound_path() {
    let compilation = compile(
        "task Loop(name: string = \"dev\") { dependsOn: [Loop(name: \"dev\")]; run { echo loop; }; };",
    );
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let error = compilation
        .tasks
        .unwrap()
        .plan(&TaskInvocation {
            task: "Loop".into(),
            arguments: vec![],
        })
        .unwrap_err();
    assert!(
        error.to_string().contains("task dependency cycle"),
        "{error}"
    );
    assert!(error.to_string().contains("name"), "{error}");
}

#[test]
fn pure_task_parameter_expression_is_bound_during_planning() {
    let compilation = compile(
        r#"
        task Build(target: string) { run { echo ${target}; }; };
        task Root(target: string) {
            dependsOn: [Build(target: target)];
            run { echo root; };
        };
    "#,
    );
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let plan = compilation
        .tasks
        .unwrap()
        .plan(&TaskInvocation {
            task: "Root".into(),
            arguments: vec!["prod".into()],
        })
        .unwrap();
    assert_eq!(
        plan.tasks[0].parameter_values.get("target"),
        Some(&BoundValue::Scalar("prod".into()))
    );
}

#[test]
fn exported_task_can_be_imported_as_a_dependency() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("tasks.spar"),
        r#"
        export task Build(target: string = "dev") { run bash { echo ${target}; }; };
    "#,
    )
    .unwrap();
    let source = r#"
        use mod tasks::Build;
        task Root { dependsOn: [Build(target:"prod")]; run bash { echo root; }; };
    "#;
    let compilation = spar::Compiler::new(spar::CompileOptions {
        base_dir: root.path().to_path_buf(),
        ..spar::CompileOptions::default()
    })
    .compile(source);
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
    let plan = compilation
        .tasks
        .unwrap()
        .plan(&TaskInvocation {
            task: "Root".into(),
            arguments: vec![],
        })
        .unwrap();
    assert_eq!(
        plan.tasks
            .iter()
            .map(|task| task.task.name.as_str())
            .collect::<Vec<_>>(),
        ["Build", "Root"]
    );
    assert_eq!(
        plan.tasks[0].parameter_values.get("target"),
        Some(&BoundValue::Scalar("prod".into()))
    );
}

#[test]
fn imported_task_pulls_its_private_dependency_without_exposing_it() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("tasks.spar"),
        r#"
        task Prepare { private: true; run bash { echo prepare; }; };
        export task Build { dependsOn: [Prepare]; run bash { echo build; }; };
    "#,
    )
    .unwrap();
    let source =
        "use mod tasks::Build; task Root { dependsOn: [Build]; run bash { echo root; }; };";
    let compilation = spar::Compiler::new(spar::CompileOptions {
        base_dir: root.path().to_path_buf(),
        ..spar::CompileOptions::default()
    })
    .compile(source);
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
    let plan = compilation
        .tasks
        .as_ref()
        .unwrap()
        .plan(&TaskInvocation {
            task: "Root".into(),
            arguments: vec![],
        })
        .unwrap();
    assert_eq!(plan.tasks.len(), 3);
    assert!(plan.tasks[0].task.name.starts_with("SparModule"));
    assert!(plan.tasks[0].task.private);
}

#[test]
fn namespace_task_dependency_preserves_module_qualification() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("tasks.spar"),
        "export task Build(target: string) { run bash { echo ${target}; }; };",
    )
    .unwrap();
    let source = "use mod tasks as jobs; task Root { dependsOn: [jobs::Build(target:\"prod\")]; run bash { echo root; }; };";
    let compilation = spar::Compiler::new(spar::CompileOptions {
        base_dir: root.path().to_path_buf(),
        ..spar::CompileOptions::default()
    })
    .compile(source);
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
    let plan = compilation
        .tasks
        .unwrap()
        .plan(&TaskInvocation {
            task: "Root".into(),
            arguments: vec![],
        })
        .unwrap();
    assert_eq!(plan.tasks[0].task.name, "jobs::Build");
}

#[test]
fn two_aliases_of_one_task_share_a_graph_node() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("tasks.spar"),
        "export task Build { run bash { echo build; }; };",
    )
    .unwrap();
    let source = "use mod tasks::{Build as First}; use mod tasks::{Build as Second}; task Root { dependsOn: [First, Second]; run bash { echo root; }; };";
    let compilation = spar::Compiler::new(spar::CompileOptions {
        base_dir: root.path().to_path_buf(),
        ..spar::CompileOptions::default()
    })
    .compile(source);
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
    let plan = compilation
        .tasks
        .unwrap()
        .plan(&TaskInvocation {
            task: "Root".into(),
            arguments: vec![],
        })
        .unwrap();
    assert_eq!(plan.tasks.len(), 2);
}

#[test]
fn imported_task_resolves_its_own_namespace_dependency() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("helper.spar"),
        "export task Prepare { run bash { echo prepare; }; };",
    )
    .unwrap();
    std::fs::write(root.path().join("tasks.spar"),
        "use mod helper as jobs; export task Build { dependsOn: [jobs::Prepare]; run bash { echo build; }; };",
    ).unwrap();
    let source =
        "use mod tasks::Build; task Root { dependsOn: [Build]; run bash { echo root; }; };";
    let compilation = spar::Compiler::new(spar::CompileOptions {
        base_dir: root.path().to_path_buf(),
        ..spar::CompileOptions::default()
    })
    .compile(source);
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
    let plan = compilation
        .tasks
        .unwrap()
        .plan(&TaskInvocation {
            task: "Root".into(),
            arguments: vec![],
        })
        .unwrap();
    assert_eq!(plan.tasks.len(), 3);
    assert!(plan.tasks[0].task.name.contains("Prepare"));
}

#[test]
fn non_exported_task_is_not_importable() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("tasks.spar"),
        "task Hidden { run bash { echo hidden; }; };",
    )
    .unwrap();
    let compilation = spar::Compiler::new(spar::CompileOptions {
        base_dir: root.path().to_path_buf(),
        ..spar::CompileOptions::default()
    })
    .compile("use mod tasks::Hidden;");
    assert!(
        errors_contain(&compilation, "not exported"),
        "{:#?}",
        compilation.errors
    );
}

#[test]
fn hidden_imported_default_does_not_replace_entry_default() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("tasks.spar"),
        "export task Build { default: true; run bash { echo build; }; };",
    )
    .unwrap();
    let source = "use mod tasks as jobs; task Root { default: true; dependsOn: [jobs::Build]; run bash { echo root; }; };";
    let compilation = spar::Compiler::new(spar::CompileOptions {
        base_dir: root.path().to_path_buf(),
        ..spar::CompileOptions::default()
    })
    .compile(source);
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
    let tasks = compilation.tasks.unwrap();
    assert_eq!(tasks.default_task().unwrap().name, "Root");
}

#[test]
fn parameter_recursion_expansion_hits_planning_budget() {
    let compilation = compile(
        r#"
        task Loop(n: int = 0) {
            dependsOn: [Loop(n: n + 1)];
            run { echo loop; };
        };
    "#,
    );
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let error = compilation
        .tasks
        .unwrap()
        .plan(&TaskInvocation {
            task: "Loop".into(),
            arguments: vec![],
        })
        .unwrap_err();
    assert!(error.to_string().contains("exceeds 512 nodes"), "{error}");
}

#[test]
fn planning_integer_addition_reports_overflow() {
    let compilation = compile(
        r#"
        task Build(n: int) { run { echo build; }; };
        task Root(n: int) {
            dependsOn: [Build(n: n + 1)];
            run { echo root; };
        };
    "#,
    );
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let error = compilation
        .tasks
        .unwrap()
        .plan(&TaskInvocation {
            task: "Root".into(),
            arguments: vec![i64::MAX.to_string()],
        })
        .unwrap_err();
    assert!(
        error.to_string().contains("integer addition overflow"),
        "{error}"
    );
}

#[test]
fn planning_integer_arithmetic_binds_checked_values() {
    for (expression, expected) in [
        ("n - 3", "9"),
        ("n * 3", "36"),
        ("n / 3", "4"),
        ("n % 5", "2"),
        ("-(n - 15)", "3"),
    ] {
        let source = format!("task Build(n: int) {{ run {{ echo build; }}; }}; task Root(n: int) {{ dependsOn: [Build(n: {expression})]; run {{ echo root; }}; }};");
        let compilation = compile(&source);
        assert!(
            compilation.errors.is_empty(),
            "{expression}: {:?}",
            compilation.errors
        );
        let plan = compilation
            .tasks
            .unwrap()
            .plan(&TaskInvocation {
                task: "Root".into(),
                arguments: vec!["12".into()],
            })
            .unwrap();
        assert_eq!(
            plan.tasks[0].parameter_values.get("n"),
            Some(&BoundValue::Scalar(expected.into())),
            "{expression}"
        );
    }
}

#[test]
fn planning_string_concatenation_and_boolean_logic_are_pure() {
    let compilation = compile(
        r#"
        task Build(target: string, enabled: bool) { run bash { echo build; }; };
        task Root(prefix: string, enabled: bool) {
            dependsOn: [Build(target: prefix + "-prod", enabled: !enabled || false)];
            run bash { echo root; };
        };
    "#,
    );
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
    let plan = compilation
        .tasks
        .unwrap()
        .plan(&TaskInvocation {
            task: "Root".into(),
            arguments: vec!["web".into(), "true".into()],
        })
        .unwrap();
    assert_eq!(
        plan.tasks[0].parameter_values.get("target"),
        Some(&BoundValue::Scalar("web-prod".into()))
    );
    assert_eq!(
        plan.tasks[0].parameter_values.get("enabled"),
        Some(&BoundValue::Scalar("false".into()))
    );
}

#[test]
fn planning_float_arithmetic_and_scalar_comparisons_are_pure() {
    let compilation = compile(
        r#"
        task Build(half: float, selected: bool) { run bash { echo build; }; };
        task Root(n: int, amount: float) {
            dependsOn: [Build(half: amount / 2.0, selected: n + 1 > 4 && amount < 10.0)];
            run bash { echo root; };
        };
    "#,
    );
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
    let plan = compilation
        .tasks
        .unwrap()
        .plan(&TaskInvocation {
            task: "Root".into(),
            arguments: vec!["4".into(), "7.5".into()],
        })
        .unwrap();
    assert_eq!(
        plan.tasks[0].parameter_values.get("half"),
        Some(&BoundValue::Scalar("3.75".into()))
    );
    assert_eq!(
        plan.tasks[0].parameter_values.get("selected"),
        Some(&BoundValue::Scalar("true".into()))
    );
}

#[test]
fn planning_interpolated_string_uses_only_bound_parameters() {
    let compilation = compile(
        r#"
        task Build(target: string) { run bash { echo build; }; };
        task Root(prefix: string, number: int) {
            dependsOn: [Build(target: "${prefix}-${number + 1}")];
            run bash { echo root; };
        };
    "#,
    );
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
    let plan = compilation
        .tasks
        .unwrap()
        .plan(&TaskInvocation {
            task: "Root".into(),
            arguments: vec!["web".into(), "2".into()],
        })
        .unwrap();
    assert_eq!(
        plan.tasks[0].parameter_values.get("target"),
        Some(&BoundValue::Scalar("web-3".into()))
    );
}

#[test]
fn planning_integer_arithmetic_rejects_invalid_results() {
    for (expression, argument, expected) in [
        ("n - 1", i64::MIN.to_string(), "integer arithmetic overflow"),
        ("n * 2", i64::MAX.to_string(), "integer arithmetic overflow"),
        ("n / 0", "12".into(), "integer division by zero"),
        ("n % 0", "12".into(), "integer division by zero"),
        ("-n", i64::MIN.to_string(), "integer arithmetic overflow"),
    ] {
        let source = format!("task Build(n: int) {{ run {{ echo build; }}; }}; task Root(n: int) {{ dependsOn: [Build(n: {expression})]; run {{ echo root; }}; }};");
        let compilation = compile(&source);
        assert!(
            compilation.errors.is_empty(),
            "{expression}: {:?}",
            compilation.errors
        );
        let error = compilation
            .tasks
            .unwrap()
            .plan(&TaskInvocation {
                task: "Root".into(),
                arguments: vec![argument],
            })
            .unwrap_err();
        assert!(
            error.to_string().contains(expected),
            "{expression}: {error}"
        );
    }
}

#[test]
fn parameterized_dependency_formatting_is_idempotent() {
    let source = "export task Build(target:string=\"dev\"){run{echo dev;};}; task Root{dependsOn:[Build(target:\"prod\")];run{echo root;};};";
    let formatted = spar::formatter::format_source(source).unwrap();
    assert!(formatted.contains("export task Build"), "{formatted}");
    assert!(formatted.contains("Build(target: \"prod\")"), "{formatted}");
    assert_eq!(
        spar::formatter::format_source(&formatted).unwrap(),
        formatted
    );
}

#[test]
fn duplicate_task_names_produce_a_diagnostic() {
    let src = r#"
task Build {
    run { echo first; };
};
task Build {
    run { echo second; };
};
"#;
    let compilation = compile(src);
    assert!(!compilation.errors.is_empty());
    assert!(
        errors_contain(&compilation, "already defined"),
        "{:?}",
        compilation.errors
    );
}

#[test]
fn duplicate_default_tasks_produce_a_diagnostic() {
    let src = r#"
task Build {
    default: true;
    run { echo build; };
};
task Test {
    default: true;
    run { echo test; };
};
"#;
    let compilation = compile(src);
    assert!(!compilation.errors.is_empty());
    assert!(
        errors_contain(&compilation, "multiple default tasks"),
        "{:?}",
        compilation.errors
    );
}

#[test]
fn unknown_dependency_produces_a_diagnostic_before_running_anything() {
    let src = r#"
task Test {
    dependsOn: [DoesNotExist];
    run { echo test; };
};
"#;
    let compilation = compile(src);
    assert!(!compilation.errors.is_empty());
    assert!(
        errors_contain(&compilation, "unknown task"),
        "{:?}",
        compilation.errors
    );
}

#[test]
fn bad_metadata_type_produces_a_diagnostic() {
    let src = r#"
task Build {
    default: "yes";
    run { echo build; };
};
"#;
    let compilation = compile(src);
    assert!(!compilation.errors.is_empty());
    assert!(
        errors_contain(&compilation, "default") && errors_contain(&compilation, "bool"),
        "{:?}",
        compilation.errors
    );
}

#[test]
fn non_scalar_parameter_produces_a_diagnostic() {
    let src = r#"
task Build(names: [string]) {
    run { echo build; };
};
"#;
    let compilation = compile(src);
    assert!(!compilation.errors.is_empty());
    assert!(
        errors_contain(&compilation, "scalar") || errors_contain(&compilation, "string"),
        "{:?}",
        compilation.errors
    );
}

#[test]
fn task_local_unknown_name_in_run_body_produces_a_diagnostic() {
    let src = r#"
task Build {
    run { echo ${nope}; };
};
"#;
    let compilation = compile(src);
    assert!(!compilation.errors.is_empty());
}

/// A `${...}` interpolation that mixes a task parameter with anything else
/// (here, `+` with a global) can't be pre-evaluated at compile time — the
/// parameter's value isn't known until the CLI binds it — so it's lowered
/// to a `TemplatePart::Expr` and deferred to task-run time instead of
/// being rejected.
#[test]
fn parameter_combined_with_other_values_in_one_interpolation_is_deferred_to_run_time() {
    let src = r#"
export var suffix: string = "prod";

task Deploy(environment: string) {
    run bash { ./deploy.sh ${environment + suffix}; };
};
"#;
    let compilation = compile(src);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);

    let tasks = compilation.tasks.expect("task set must be lowered");
    let task = tasks.get("deploy").expect("Deploy task must be lowered");
    let parts = &task.commands[0].template().unwrap().parts;
    assert!(
        parts.iter().any(
            |p| matches!(p, TemplatePart::Expr { source, .. } if source.contains("environment"))
        ),
        "{parts:?}"
    );
    assert_eq!(compilation.task_exprs.len(), 1);
    assert!(compilation.task_exprs[0]
        .param_kinds
        .contains_key("environment"));
}

/// The exact shape that motivated deferred evaluation: a function call
/// that takes a task parameter as an argument. Not a bare parameter
/// reference, so it must lower to `TemplatePart::Expr` rather than being
/// rejected or silently pre-evaluated (the function's result depends on
/// the parameter value, which isn't known until the CLI binds it).
#[test]
fn function_call_taking_a_task_parameter_is_deferred_to_run_time() {
    let src = r#"
function fetchContainerName(forProd: bool) -> string {
    if forProd { return "prod-db"; } else { return "dev-db"; }
};

task DbDown(isProd: bool = false) {
    run bash { docker stop ${fetchContainerName(forProd: isProd)}; };
};
"#;
    let compilation = compile(src);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);

    let tasks = compilation.tasks.expect("task set must be lowered");
    let task = tasks.get("dbdown").expect("DbDown task must be lowered");
    let parts = &task.commands[0].template().unwrap().parts;
    assert!(
        parts.iter().any(|p| matches!(p, TemplatePart::Expr { .. })),
        "{parts:?}"
    );
    assert_eq!(compilation.task_exprs.len(), 1);
    assert_eq!(
        compilation.task_exprs[0].param_kinds.get("isProd"),
        Some(&spar::runner::ScalarKind::Bool)
    );
}

/// Critical architecture proof (Test 2 from the design): a normal Spar
/// configuration value AND a task argument both reach the same command
/// template — proving `task_lowering` is genuinely wired into the Spar
/// evaluator, not an unrelated embedded implementation.
#[test]
fn spar_value_and_task_argument_both_reach_the_command_template() {
    let src = r#"
export var port: int = 8080;

task Deploy(environment: string) {
    default: true;

    run bash {
        cargo run -- --port ${port} --env ${environment};
    };
};
"#;
    let compilation = compile(src);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);

    let tasks = compilation.tasks.expect("task set must be lowered");
    let task = tasks.get("deploy").expect("Deploy task must be lowered");
    assert!(task.default);
    assert_eq!(task.commands.len(), 1);
    let parts = &task.commands[0].template().unwrap().parts;

    let has_evaluated_port = parts
        .iter()
        .any(|p| matches!(p, TemplatePart::Literal(s) if s.contains("8080")));
    assert!(
        has_evaluated_port,
        "the ordinary Spar value `port` must be pre-evaluated into the template: {parts:?}"
    );

    let has_neutral_param_slot = parts
        .iter()
        .any(|p| matches!(p, TemplatePart::Parameter(name) if name == "environment"));
    assert!(
        has_neutral_param_slot,
        "the task parameter `environment` must stay a neutral slot until CLI binding: {parts:?}"
    );
}

#[test]
fn task_with_no_parameters_and_no_metadata_lowers_cleanly() {
    let src = r#"
task Build {
    run {
        cargo build;
    };
};
"#;
    let compilation = compile(src);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let tasks = compilation.tasks.expect("task set must be lowered");
    let task = tasks.get("build").unwrap();
    assert!(!task.default);
    assert!(task.dependencies.is_empty());
    assert!(task.parameters.is_empty());
}

#[test]
fn hash_escape_lowers_to_literal_shell_parameter_expansion() {
    let src = r#"
task Build {
    run bash {
        echo #{HOME:-x};
    };
};
"#;
    let compilation = compile(src);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let tasks = compilation.tasks.expect("task set must be lowered");
    let task = tasks.get("build").expect("Build task must be lowered");

    assert_eq!(task.commands[0].render_unbound(), "echo ${HOME:-x}");
}

#[test]
fn dependencies_and_env_and_cwd_lower_correctly() {
    let src = r#"
task Prepare {
    run { echo prepare; };
};
task Build {
    dependsOn: [Prepare];
    cwd: "./web";
    env: {
        RUST_LOG: "debug";
    };
    run { cargo build; };
};
"#;
    let compilation = compile(src);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let tasks = compilation.tasks.expect("task set must be lowered");
    let build = tasks.get("build").unwrap();
    assert_eq!(
        build.dependencies,
        vec![TaskDependency {
            task: "Prepare".into(),
            arguments: vec![]
        }]
    );
    assert_eq!(build.cwd.as_deref().unwrap().to_str().unwrap(), "./web");
    assert_eq!(build.environment.get("RUST_LOG").unwrap(), "debug");
}

#[test]
fn bare_load_env_loads_dotenv_from_the_base_directory() {
    let directory = tempdir().unwrap();
    fs::write(
        directory.path().join(".env"),
        "SPAR_TEST_BARE_LOAD_ENV=bare\n",
    )
    .unwrap();
    let compilation = Compiler::new(CompileOptions {
        base_dir: directory.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .compile("#![LoadEnv]\ntask Build { run { echo build; }; };");

    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let tasks = compilation.tasks.expect("task set must be lowered");
    assert_eq!(
        tasks
            .get("build")
            .unwrap()
            .environment
            .get("SPAR_TEST_BARE_LOAD_ENV")
            .map(String::as_str),
        Some("bare")
    );
}

#[test]
fn load_env_custom_path_is_resolved_from_the_base_directory() {
    let directory = tempdir().unwrap();
    fs::write(
        directory.path().join(".env.production"),
        "SPAR_TEST_CUSTOM_LOAD_ENV=production\n",
    )
    .unwrap();
    let compilation = Compiler::new(CompileOptions {
        base_dir: directory.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .compile("#![LoadEnv(path:\".env.production\")]\ntask Build { run { echo build; }; };");

    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let tasks = compilation.tasks.expect("task set must be lowered");
    assert_eq!(
        tasks
            .get("build")
            .unwrap()
            .environment
            .get("SPAR_TEST_CUSTOM_LOAD_ENV")
            .map(String::as_str),
        Some("production")
    );
}

#[test]
fn program_with_no_tasks_lowers_to_no_task_set() {
    let src = "export var port: int = 8080;\n";
    let compilation = compile(src);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert!(compilation.tasks.is_none());
}

#[test]
fn lowers_v2_metadata_defaults_and_shebang_commands() {
    let compilation = compile(
        r#"
task Deploy(environment: string = "staging", *extra: string) {
    private: true;
    group: "release";
    confirm: "Really deploy?";
    run bash {
        #!/usr/bin/env bash
        echo ${environment} ${extra}
    };
};
"#,
    );
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let tasks = compilation.tasks.unwrap();
    let task = tasks.get("deploy").unwrap();
    assert!(task.private);
    assert_eq!(task.group.as_deref(), Some("release"));
    assert_eq!(task.confirm.as_deref(), Some("Really deploy?"));
    assert_eq!(task.parameters[0].default.as_deref(), Some("staging"));
    assert!(task.parameters[1].variadic);
    assert!(matches!(
        task.commands[0],
        spar::runner::TaskCommand::BashScript(_)
    ));
}

#[test]
fn run_block_matching_current_os_is_selected_over_default() {
    let os = std::env::consts::OS;
    let src = format!(
        r#"
task T {{
    run {{
        echo default;
    }};
    run {os} {{
        echo current-os;
    }};
}};
"#
    );
    let compilation = compile(&src);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let tasks = compilation.tasks.expect("task set must be lowered");
    let task = tasks.get("t").expect("T task must be lowered");
    assert_eq!(task.commands.len(), 1);
    assert_eq!(task.commands[0].render_unbound(), "echo current-os");
}

#[test]
fn default_run_block_is_selected_when_no_os_specific_block_matches() {
    let other_os = ["windows", "linux", "macos"]
        .into_iter()
        .find(|candidate| *candidate != std::env::consts::OS)
        .unwrap();
    let src = format!(
        r#"
task T {{
    run {{
        echo default;
    }};
    run {other_os} {{
        echo other;
    }};
}};
"#
    );
    let compilation = compile(&src);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let tasks = compilation.tasks.expect("task set must be lowered");
    let task = tasks.get("t").expect("T task must be lowered");
    assert_eq!(task.commands.len(), 1);
    assert_eq!(task.commands[0].render_unbound(), "echo default");
}

#[test]
fn missing_run_block_for_current_os_with_no_default_is_a_clear_lowering_error() {
    let other_oses: Vec<&str> = ["windows", "linux", "macos"]
        .into_iter()
        .filter(|candidate| *candidate != std::env::consts::OS)
        .collect();
    let src = format!(
        r#"
task T {{
    run {} {{
        echo one;
    }};
    run {} {{
        echo two;
    }};
}};
"#,
        other_oses[0], other_oses[1]
    );
    let compilation = compile(&src);
    assert!(!compilation.errors.is_empty());
    assert!(
        errors_contain(&compilation, std::env::consts::OS)
            && errors_contain(&compilation, "default"),
        "{:?}",
        compilation.errors
    );
}

#[test]
fn injected_task_function_runs_the_native_run_block_live_with_bound_params() {
    use spar::runner::{BoundValue, ScalarKind};
    use spar::{CompiledProgram, Engine};
    use std::collections::BTreeMap;

    let temp = tempdir().unwrap();
    let out = temp.path().join("out.txt");
    let src = format!(
        r#"
        task Greet(name: string) {{
            run {{
                echo "${{name}}" > "{}";
            }};
        }};
        "#,
        out.display()
    );
    let mut compilation = compile(&src);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let program = compilation.program.take().expect("compiled program");
    let symbols = compilation.symbols.clone().expect("symbols");
    let imports = compilation.imports.clone();

    let mut program_for_compiled = program.clone();
    spar::task_lowering::inject_task_functions(&mut program_for_compiled);

    let compiled_input = spar::Compilation {
        program: Some(program_for_compiled),
        symbols: Some(symbols),
        imports,
        result: None,
        tasks: None,
        task_exprs: Vec::new(),
        native_task_names: Vec::new(),
        errors: Vec::new(),
        warnings: Vec::new(),
        lints: Vec::new(),
    };
    let compiled = std::sync::Arc::new(
        CompiledProgram::from_compilation(compiled_input, CompileOptions::default())
            .expect("injected task function should lower"),
    );
    let function = compiled
        .task_entry("Greet")
        .expect("Greet's native run block should have a compiled entry");

    let context = spar::RuntimeContext::for_base_dir(compiled.base_dir());
    let outcome = Engine::default()
        .call_function_with_context(
            &compiled,
            function,
            vec![spar::Value::String("world".into())],
            context,
        )
        .expect("Greet should execute");
    assert_eq!(outcome.exit_status, 0);
    assert_eq!(std::fs::read_to_string(out).unwrap().trim(), "world");

    // Silence unused-import warnings for BoundValue/ScalarKind/BTreeMap —
    // removed once a later task's tests exercise them in this file.
    let _ = (
        BoundValue::Scalar(String::new()),
        ScalarKind::Str,
        BTreeMap::<String, String>::new(),
    );
}

#[test]
fn native_run_blocks_get_their_own_id_table_separate_from_bash_template_exprs() {
    use spar::runner::TaskCommand;

    let src = r#"
    task Native {
        run {
            echo hi;
        };
    };
    task Templated(env: string) {
        run bash {
            deploy ${env + env};
        };
    };
    "#;
    let compilation = compile(src);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let tasks = compilation.tasks.as_ref().expect("tasks");

    let native_task = tasks.get("Native").unwrap();
    let TaskCommand::Native(native_command) = &native_task.commands[0] else {
        panic!("expected a native command");
    };
    assert_eq!(compilation.native_task_names[native_command.id], "Native");

    // The bash template's non-bare-param expression (`${1 + 1}`) still
    // goes through task_exprs, untouched by this change — and its id
    // space no longer shares a counter with native_task_names.
    assert!(!compilation.task_exprs.is_empty());
}
