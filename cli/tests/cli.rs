use std::process::Command;

#[test]
fn help_command_accepts_a_topic() {
    let result = Command::new(env!("CARGO_BIN_EXE_postgres-viz"))
        .args(["help", "--out"])
        .output()
        .unwrap();
    assert!(result.status.success());
    let help = String::from_utf8_lossy(&result.stdout);
    assert!(help.contains("postgres-viz scan"));
    assert!(help.contains("refs starts at the selected endpoint"));
    assert!(help.contains("impact --object also starts at its columns and direct child objects"));
    assert!(help.contains("--require-definitions implies --definitions"));
    assert!(help.contains("--schema takes precedence over --exclude-schema"));
}

#[test]
fn scan_preserves_existing_output_on_missing_connection() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("capture.json");
    std::fs::write(&path, "original").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_postgres-viz"))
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
fn unsupported_authentication_option_preserves_existing_output() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("capture.json");
    std::fs::write(&path, "original").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_postgres-viz"))
        .args([
            "scan",
            "postgresql://test:secret@localhost/test?require_auth=scram-sha-256",
            "--out",
        ])
        .arg(&path)
        .env_remove("PGSERVICE")
        .output()
        .unwrap();
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("cannot connect to PostgreSQL"));
    assert!(!stderr.contains("secret"));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "original");
}
