use std::process::Command;

#[test]
fn removed_emit_command_fails_without_running_a_task() {
    let output = Command::new(env!("CARGO_BIN_EXE_spar"))
        .args(["emit", "missing.spar"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("`spar emit` was removed"));

    let help = Command::new(env!("CARGO_BIN_EXE_spar"))
        .arg("--help")
        .output()
        .unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(!help.contains("    emit "), "{help}");
    assert!(!help.contains("Evaluate and print the config"), "{help}");
}
