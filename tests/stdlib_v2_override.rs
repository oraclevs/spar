use std::fs;
use std::process::Command;

#[test]
fn version_two_override_executes_reserved_package_imports() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("src")).unwrap();
    fs::write(
        root.path().join("SparManifest.spar"),
        "var sparConfig: Record = { name: \"std\"; version: \"2.0.0-dev.0\"; kind: \"library\"; entry: \"src/lib.spar\"; };",
    )
    .unwrap();
    fs::write(
        root.path().join("src/lib.spar"),
        "export fn version() -> string { return \"2.0.0-dev.0\"; };",
    )
    .unwrap();
    fs::write(
        root.path().join("src/prelude.spar"),
        include_str!("../stdlib/src/prelude.spar"),
    )
    .unwrap();
    fs::write(
        root.path().join("src/data.spar"),
        "export fn answer() -> int { return 42; };",
    )
    .unwrap();
    let source = root.path().join("probe.spar");
    fs::write(
        &source,
        "use pkg std::{version}; use pkg std::data::{answer}; fn main() -> int { if version() != \"2.0.0-dev.0\" { return 1; } return answer() - 42; };",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_spar"))
        .arg("exec")
        .arg(&source)
        .env("SPAR_STDLIB_ROOT", root.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn invalid_override_fails_without_embedded_fallback() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("src")).unwrap();
    fs::write(
        root.path().join("SparManifest.spar"),
        "var sparConfig: Record = { name: \"std\"; version: \"0.3.0\"; kind: \"library\"; entry: \"src/lib.spar\"; };",
    )
    .unwrap();
    fs::write(
        root.path().join("src/lib.spar"),
        "fn version() -> string { return \"old\"; };",
    )
    .unwrap();
    fs::write(root.path().join("src/prelude.spar"), "").unwrap();
    let source = root.path().join("probe.spar");
    fs::write(
        &source,
        "use pkg std::{version}; fn main() -> int { return 0; };",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_spar"))
        .arg("check")
        .arg(&source)
        .env("SPAR_STDLIB_ROOT", root.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("version 2 std library package"), "{stderr}");
}
