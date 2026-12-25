use super::{Flags, Plan, Registration, Result};
use std::fs;

fn non_idempotent(text: &str, _: &Registration) -> Result<String> {
    Ok(format!("{text}changed"))
}

#[test]
fn rejects_unstable_registration_before_creating_configuration() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap().join("config.toml");
    let registration = Registration {
        binary: "/bin/git-mcp".into(),
        flags: Flags::default(),
    };
    let result = Plan::new(path.clone(), "", &registration, non_idempotent);
    assert_eq!(result.err().unwrap().to_string(), "Unstable registration");
    assert!(!path.exists());
}

#[test]
fn detects_changed_configuration_and_cleans_temporary_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap().join("config.toml");
    fs::write(&path, "external edit").unwrap();
    let plan = Plan {
        path: path.clone(),
        default: "",
        old: "old".into(),
        new: "new".into(),
    };
    assert_eq!(
        plan.apply().unwrap_err().to_string(),
        "Configuration changed during registration"
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "external edit");
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}
