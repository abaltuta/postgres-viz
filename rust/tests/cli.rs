use std::process::Command;

#[test]
fn help_command_accepts_a_topic() {
    let result = Command::new(env!("CARGO_BIN_EXE_postgres-viz-rs"))
        .args(["help", "--out"])
        .output()
        .unwrap();
    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("postgres-viz scan"));
}

#[test]
fn scan_preserves_existing_output_on_missing_connection() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("capture.json");
    std::fs::write(&path, "original").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_postgres-viz-rs"))
        .args(["scan", "--out"])
        .arg(&path)
        .env_remove("DATABASE_URL")
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("DATABASE_URL"));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "original");
}

#[test]
fn native_only_scan_reports_connection_options_that_require_compatibility() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("capture.json");
    std::fs::write(&path, "original").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_postgres-viz-rs"))
        .args([
            "scan",
            "postgresql://test@localhost/test?target_session_attrs=standby",
            "--out",
        ])
        .arg(&path)
        .env("PGVIZ_ANALYZER", "native")
        .env_remove("PGSERVICE")
        .output()
        .unwrap();
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains(
            "connection option target_session_attrs requires the Go compatibility helper"
        )
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "original");
}
