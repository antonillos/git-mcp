use super::{Flags, Plan, Registration, Result, UNEXPECTED, run};
use std::fs;

#[test]
fn preserves_and_deduplicates_existing_signers_before_roots() {
    let registration = Registration {
        binary: "/bin/git-mcp".into(),
        flags: Flags::default(),
    };
    let args = [
        "--root",
        "/repo",
        "--pre-push-signer",
        "key.pub",
        "--pre-push-signer",
        "other.pub",
        "--pre-push-signer",
        "key.pub",
    ]
    .map(str::to_owned);
    assert_eq!(
        registration.command("/old/git-mcp", &args).unwrap(),
        [
            "/bin/git-mcp",
            "--pre-push-signer",
            "key.pub",
            "--pre-push-signer",
            "other.pub",
            "--root",
            "/repo"
        ]
    );
}

#[test]
fn rejects_new_or_missing_signer_operands() {
    let error = run(
        "/bin/git-mcp".into(),
        vec!["--pre-push-signer".into(), "key.pub".into()],
    )
    .unwrap_err();
    assert_eq!(error.to_string(), UNEXPECTED);
    assert_eq!(
        Flags::parse(&["--pre-push-signer".into()])
            .err()
            .unwrap()
            .to_string(),
        "Unexpected git-mcp command. Argument #1 \"--pre-push-signer\": expected a non-empty value after this option, not another flag"
    );
}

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
