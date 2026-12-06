use std::process::Command;

fn run(arguments: &[&str]) -> std::process::Output {
    let directory = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_xtask"))
        .args(arguments)
        .current_dir(directory.path())
        .output()
        .unwrap()
}

#[test]
fn help_describes_the_rust_only_tasks() {
    let output = run(&["--help"]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    for command in [
        "assets verify",
        "check",
        "test",
        "build",
        "run",
        "--data-dir",
    ] {
        assert!(stdout.contains(command), "missing help for {command}");
    }
}

#[test]
fn asset_command_is_independent_of_the_callers_working_directory() {
    let output = run(&["assets", "verify"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8(output.stdout).unwrap().contains("[PASS]"));
}

#[test]
fn invalid_commands_and_options_fail_without_running_other_tools() {
    for arguments in [
        vec!["package"],
        vec!["assets", "verify", "--fix"],
        vec!["check", "--unknown"],
        vec!["test", "--release"],
        vec!["build", "--data-dir", "data"],
        vec!["run", "--target"],
        vec!["build", "--release", "--release"],
        vec!["run", "--unknown"],
    ] {
        let output = run(&arguments);
        assert!(!output.status.success(), "accepted {arguments:?}");
        assert!(!output.stderr.is_empty());
    }
}

#[test]
fn failed_builds_cannot_report_success_or_start_the_desktop() {
    for command in ["build", "run"] {
        let directory = tempfile::tempdir().unwrap();
        // The nested runner rejects Cargo's flags before it can start another process.
        let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
            .arg(command)
            .env("CARGO", env!("CARGO_BIN_EXE_xtask"))
            .current_dir(directory.path())
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("Cargo desktop build failed"));
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Desktop executable:"));
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }
}
