//! JSON/YAML/TOML emission for the library and WebAssembly playground.
//!
//! `build_emit_json` is the single source of truth for the shape of emitted
//! config (the explicit `sparOutput: Record` root, keys sorted) — as a
//! `serde_json::Value`, which every supported output format serializes from.
//! `emit_to_json`/`emit_to_yaml`/`emit_to_toml` (single-file, no imports)
//! funnel through it so their output is identical modulo format.

use crate::evaluator::{ConfigValue, EvalResult};
use crate::resolver::SymbolTable;
use crate::{CompileOptions, Engine};

/// Output format for configuration serialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmitFormat {
    Json,
    Yaml,
    Toml,
}

/// Compile a single Spar source string (no cross-file imports — the
/// browser/playground has no filesystem) to a `serde_json::Value`. On failure
/// returns one human-readable message per pipeline error.
fn compile_for_emit(src: &str) -> Result<serde_json::Value, Vec<String>> {
    let options = CompileOptions {
        allow_schema_file: false,
        ..CompileOptions::default()
    };
    let compilation = Engine::new(options).emit_source(src);
    if !compilation.errors.is_empty() {
        return Err(compilation.errors.iter().map(ToString::to_string).collect());
    }
    build_emit_json(
        compilation
            .result
            .as_ref()
            .expect("successful compilation evaluates"),
        compilation
            .symbols
            .as_ref()
            .expect("successful compilation resolves"),
    )
    .map_err(|error| vec![error])
}

/// Compile a single Spar source string to pretty-printed JSON, with no
/// cross-file imports (the browser/playground has no filesystem). On failure
/// returns one human-readable message per pipeline error.
pub fn emit_to_json(src: &str) -> Result<String, Vec<String>> {
    let value = compile_for_emit(src)?;
    serde_json::to_string_pretty(&value).map_err(|error| vec![error.to_string()])
}

/// Compile a single Spar source string to YAML. Same scope/error contract as
/// [`emit_to_json`].
pub fn emit_to_yaml(src: &str) -> Result<String, Vec<String>> {
    let value = compile_for_emit(src)?;
    serde_yaml::to_string(&value).map_err(|e| vec![e.to_string()])
}

/// Compile a single Spar source string to TOML. Same scope/error contract as
/// [`emit_to_json`].
pub fn emit_to_toml(src: &str) -> Result<String, Vec<String>> {
    let value = compile_for_emit(src)?;
    toml::to_string_pretty(&value).map_err(|e| vec![e.to_string()])
}

/// Build the emitted JSON value from the explicit `sparOutput: Record` root.
/// Other globals, including exported values, are never selected implicitly.
pub fn build_emit_json(
    result: &EvalResult,
    symbols: &SymbolTable,
) -> Result<serde_json::Value, String> {
    let Some(crate::resolver::GlobalEntry::Var {
        ty: crate::ast::SparType::Named(ty),
        ..
    }) = symbols.globals.get("sparOutput")
    else {
        return Err("nothing to emit: declare `var sparOutput: Record = { ... };`".into());
    };
    if ty != "Record" {
        return Err("`sparOutput` must be declared as `Record`".into());
    }
    let Some(value @ ConfigValue::Object(_)) = result.globals.get("sparOutput") else {
        return Err("`sparOutput` must evaluate to a Record".into());
    };
    Ok(sort_keys(config_value_to_json(value)?))
}

/// Recursively sort object keys. `serde_json` preserves insertion order when
/// any crate in the build enables `preserve_order` (scoc does), so emitted
/// output sorts explicitly to stay deterministic.
fn sort_keys(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut entries: Vec<_> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            serde_json::Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, sort_keys(value)))
                    .collect(),
            )
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(sort_keys).collect())
        }
        other => other,
    }
}

fn config_value_to_json(val: &ConfigValue) -> Result<serde_json::Value, String> {
    Ok(match val {
        ConfigValue::Str(s) => serde_json::Value::String(s.clone()),
        ConfigValue::Int(i) => serde_json::json!(i),
        ConfigValue::UInt(i) => serde_json::json!(i),
        ConfigValue::Fixed(value) => match value {
            crate::numeric::FixedValue::F32(value) if !value.is_finite() => {
                return Err("non-finite f32 cannot be serialized as configuration".into());
            }
            crate::numeric::FixedValue::F32(value) => serde_json::json!(value),
            other => serde_json::json!(other.integer().expect("integer kind") as i64),
        },
        ConfigValue::Float(f) if !f.is_finite() => {
            return Err("non-finite float cannot be serialized as configuration".into());
        }
        ConfigValue::Float(f) => serde_json::json!(f),
        ConfigValue::Bool(b) => serde_json::Value::Bool(*b),
        ConfigValue::List(vs) => serde_json::Value::Array(
            vs.iter()
                .map(config_value_to_json)
                .collect::<Result<Vec<_>, _>>()?,
        ),
        ConfigValue::Object(map) => {
            let mut obj = serde_json::Map::new();
            let mut pairs: Vec<_> = map.iter().collect();
            pairs.sort_by_key(|(k, _)| k.as_str());
            for (k, v) in pairs {
                obj.insert(k.clone(), config_value_to_json(v)?);
            }
            serde_json::Value::Object(obj)
        }
        ConfigValue::Nominal(value) if !value.private_fields.is_empty() => {
            return Err("struct with private fields cannot be emitted as JSON".into());
        }
        ConfigValue::Nominal(value) => config_value_to_json(&value.value)?,
        ConfigValue::Map(entries) => {
            let mut obj = serde_json::Map::new();
            for (key, value) in entries {
                let ConfigValue::Str(key) = key else {
                    return Err(
                        "JSON/TOML emission requires Map keys to be string; convert non-string keys explicitly"
                            .into(),
                    );
                };
                obj.insert(key.clone(), config_value_to_json(value)?);
            }
            serde_json::Value::Object(obj)
        }
        ConfigValue::Option(None) => serde_json::Value::Null,
        ConfigValue::Option(Some(value)) => config_value_to_json(value)?,
        ConfigValue::Result(Ok(value)) => serde_json::json!({ "ok": config_value_to_json(value)? }),
        ConfigValue::Result(Err(value)) => {
            serde_json::json!({ "err": config_value_to_json(value)? })
        }
        ConfigValue::Shell(plan) => shell_plan_to_json(plan),
        ConfigValue::ShellProgram(_) => {
            return Err("deferred shell programs cannot be emitted as configuration data".into())
        }
        ConfigValue::Promise(_) => {
            return Err("promise values cannot be emitted as configuration data".into())
        }
        ConfigValue::Error {
            message,
            kind,
            code,
            cause,
        } => serde_json::json!({
            "message": message,
            "kind": kind,
            "code": code,
            "cause": cause.as_deref().map(config_value_to_json).transpose()?,
        }),
    })
}

fn shell_plan_to_json(plan: &spar_command::ShellPlan) -> serde_json::Value {
    serde_json::json!({
        "steps": plan.steps.iter().map(|(join, step)| {
            let join = match join {
                spar_command::Join::Always => "always",
                spar_command::Join::OnSuccess => "onSuccess",
                spar_command::Join::OnFailure => "onFailure",
            };
            let (kind, commands): (&str, Vec<&spar_command::CommandPlan>) = match step {
                spar_command::Step::Command(command) => ("command", vec![command]),
                spar_command::Step::Pipeline(pipeline) => {
                    ("pipeline", pipeline.commands.iter().collect())
                }
            };
            serde_json::json!({
                "join": join,
                "kind": kind,
                "commands": commands.into_iter().map(command_plan_to_json).collect::<Vec<_>>(),
            })
        }).collect::<Vec<_>>()
    })
}

fn command_plan_to_json(command: &spar_command::CommandPlan) -> serde_json::Value {
    serde_json::json!({
        "program": command.program,
        "args": command.args,
        "environment": command.env.iter().map(|entry| {
            serde_json::json!({ "key": entry.key, "value": entry.value })
        }).collect::<Vec<_>>(),
        "cwd": command.cwd.as_ref().map(|cwd| match cwd {
            spar_command::WorkingDirectory::Path(path) => path,
        }),
        "stdin": command.stdin.as_ref().map(redirection_to_json),
        "stdout": command.stdout.as_ref().map(redirection_to_json),
        "stderr": command.stderr.as_ref().map(redirection_to_json),
    })
}

fn redirection_to_json(redirection: &spar_command::Redirection) -> serde_json::Value {
    match redirection {
        spar_command::Redirection::File { path, mode } => serde_json::json!({
            "kind": "file",
            "path": path,
            "mode": match mode {
                spar_command::RedirectMode::Truncate => "truncate",
                spar_command::RedirectMode::Append => "append",
            },
        }),
        spar_command::Redirection::DuplicateFd(fd) => {
            serde_json::json!({ "kind": "duplicateFd", "fd": fd })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn promise_values_cannot_be_emitted() {
        let errors = emit_to_json(
            "async function value() -> int { return 1; };\nvar sparOutput: Record = { pending: value(); };",
        )
        .unwrap_err();
        assert!(errors
            .iter()
            .any(|error| error.contains("promise values cannot be emitted")));
    }

    const SRC: &str = r#"
var name: string = "spar";

struct Server {
    port: int = 8080;
};
var sparOutput: Record = { name: name; Server: Server(); };
"#;

    #[test]
    fn emit_to_yaml_renders_nested_sections() {
        let yaml = emit_to_yaml(SRC).expect("compiles");
        assert_eq!(yaml, "Server:\n  port: 8080\nname: spar\n");
    }

    #[test]
    fn emit_to_toml_orders_scalars_before_tables() {
        let toml = emit_to_toml(SRC).expect("compiles");
        assert_eq!(toml, "name = \"spar\"\n\n[Server]\nport = 8080\n");
    }

    #[test]
    fn emit_to_yaml_reports_pipeline_errors() {
        let errors = emit_to_yaml("var x: int = \"not an int\";").unwrap_err();
        assert!(!errors.is_empty());
    }

    #[test]
    fn emit_to_toml_reports_pipeline_errors() {
        let errors = emit_to_toml("var x: int = \"not an int\";").unwrap_err();
        assert!(!errors.is_empty());
    }

    #[test]
    fn only_explicit_root_fields_are_emitted() {
        let json = emit_to_json(
            "struct A { x: int = 1; };\nstruct B { y: int = 2; };\nvar c: int = 3;\nvar d: int = 4;\nexport var e: int = 5;\nvar sparOutput: Record = { A: A(); c: c; };\n",
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value, serde_json::json!({"A": {"x": 1}, "c": 3}));
    }

    #[test]
    fn exported_var_outside_root_does_not_leak_env_values() {
        let json = emit_to_json(
            "struct Ok { a: int = 1; };\nexport var secret: string = env(name: \"HOME\") ?? \"x\";\nvar sparOutput: Record = { Ok: Ok(); };\n",
        )
        .unwrap();
        assert!(!json.contains("secret"), "{json}");
    }

    #[test]
    fn private_struct_can_be_selected_explicitly() {
        let json = emit_to_json(
            "private struct P { x: int = 1; };\nvar sparOutput: Record = { P: P(); };\n",
        )
        .unwrap();
        assert!(json.contains("\"P\""), "{json}");
    }

    #[test]
    fn missing_output_root_is_an_error() {
        let errors =
            emit_to_json("struct A { x: int = 1; };\nexport var b: int = 2;\n").unwrap_err();
        assert_eq!(
            errors,
            vec!["nothing to emit: declare `var sparOutput: Record = { ... };`".to_string()]
        );
    }

    #[test]
    fn old_emit_attribute_has_migration_error() {
        let errors = emit_to_json("#[emit] var secret: string = \"no\";").unwrap_err();
        assert!(errors
            .iter()
            .any(|error| error.contains("`#[emit]` was removed")));
    }
}
