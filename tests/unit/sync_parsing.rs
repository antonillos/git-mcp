use super::{
    Source, authority_host, clamp_url, conflict_paths, count_conflict_hunks, credentialed_host,
    fetch_response, parse_refspec, parse_remote_lines, remote_entries, scp_host, strip_credentials,
    valid_branch, valid_host_name, valid_ref_component, valid_refspec_destination,
    valid_remote_name, valid_ssh_authority, valid_ssh_user, valid_url,
    validate_configured_spec_text,
};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn strips_userinfo_from_known_schemes() {
    assert_eq!(
        strip_credentials("https://user:secret@example.com/owner/repo.git"),
        "https://example.com/owner/repo.git"
    );
    assert_eq!(
        strip_credentials("https://token@example.com/owner/repo.git"),
        "https://example.com/owner/repo.git"
    );
    assert_eq!(
        strip_credentials("https://user%3Ap%40ss:word@example.com/repo.git"),
        "https://example.com/repo.git"
    );
    assert_eq!(
        strip_credentials("ssh://git@host.example/owner/repo.git"),
        "ssh://host.example/owner/repo.git"
    );
}

#[test]
fn keeps_urls_without_embedded_userinfo() {
    assert_eq!(
        strip_credentials("https://example.com/owner/repo.git"),
        "https://example.com/owner/repo.git"
    );
    assert_eq!(
        strip_credentials("git@github.com:owner/repo.git"),
        "git@github.com:owner/repo.git"
    );
    assert_eq!(
        strip_credentials("/absolute/path/to/repo"),
        "/absolute/path/to/repo"
    );
    assert_eq!(
        strip_credentials("https://example.com/a@b/repo.git"),
        "https://example.com/a@b/repo.git"
    );
    assert_eq!(
        strip_credentials("https://example.com//owner/repo.git"),
        "https://example.com//owner/repo.git"
    );
    assert_eq!(
        strip_credentials("file://user@host/tmp/x"),
        "file://host/tmp/x"
    );
    assert_eq!(
        strip_credentials("notascheme@host/path"),
        "notascheme@host/path"
    );
}

#[test]
fn clamps_urls_at_a_character_boundary() {
    let long = format!("https://example.com/{}", "e".repeat(3000));
    let clamped = clamp_url(&long);
    assert!(clamped.chars().count() <= 2048);
    assert!(long.starts_with(clamped));
    assert_eq!(clamp_url("https://example.com/r"), "https://example.com/r");
}

#[test]
fn validates_remote_names() {
    assert!(valid_remote_name("origin"));
    assert!(valid_remote_name("up-stream_2.x"));
    assert!(!valid_remote_name("."));
    assert!(!valid_remote_name(".."));
    assert!(!valid_remote_name("bad name"));
    assert!(!valid_remote_name("-dash"));
    let long = "a".repeat(65);
    assert!(!valid_remote_name(&long));
}

#[test]
fn validates_branch_names() {
    assert!(valid_branch("main"));
    assert!(valid_branch("feature/one.two-three"));
    assert!(!valid_branch("-x"));
    assert!(!valid_branch("a..b"));
    assert!(!valid_branch("ends/"));
    assert!(!valid_branch(""));
}

#[test]
fn validates_ref_components() {
    assert!(valid_ref_component("upstream"));
    assert!(!valid_ref_component("a/b"));
    assert!(!valid_ref_component(".."));
    assert!(!valid_ref_component("branch.lock"));
}

#[test]
fn accepts_only_refs_remotes_destinations() {
    assert!(valid_refspec_destination("refs/remotes/upstream/main"));
    assert!(valid_refspec_destination("refs/remotes/o-r_1.x/topic"));
    assert!(!valid_refspec_destination("refs/heads/nope"));
    assert!(!valid_refspec_destination("refs/remotes/"));
    assert!(!valid_refspec_destination("refs/remotes/.."));
    let long = "refs/remotes/".to_owned() + &"a".repeat(600);
    assert!(!valid_refspec_destination(&long));
}

#[test]
fn parses_bounded_refspecs() {
    let spec = parse_refspec("main:refs/remotes/upstream/main").unwrap();
    assert_eq!(spec.destination, "refs/remotes/upstream/main");
    let forced = parse_refspec("+topic:refs/remotes/up/x").unwrap();
    assert_eq!(forced.destination, "refs/remotes/up/x");
    assert!(parse_refspec("main").is_err());
    assert!(parse_refspec("main:refs/heads/local").is_err());
    assert!(parse_refspec("a..b:refs/remotes/up/x").is_err());
    assert!(parse_refspec(":refs/remotes/up/x").is_err());
}

#[test]
fn validates_urls() {
    assert!(valid_url("https://example.com/owner/repo.git"));
    assert!(valid_url("ssh://git@host.example/owner/repo.git"));
    assert!(valid_url("git@github.com:owner/repo.git"));
    assert!(!valid_url("git://example.com/owner/repo.git"));
    assert!(!valid_url("https://example.com/a b"));
    assert!(!valid_url("relative/path"));
    assert!(!valid_url(""));
    let long = "https://example.com/".to_owned() + &"a".repeat(2100);
    assert!(!valid_url(&long));
}

#[test]
fn validates_ssh_url_shapes() {
    assert!(valid_url("ssh://host.example/owner/repo.git"));
    assert!(valid_url("ssh://[2001:db8::1]/owner/repo.git"));
    assert!(valid_url("user@github.com:owner/repo.git"));
    assert!(!valid_url("ssh:///missing-host/path"));
    assert!(!valid_url("user@-bad:owner/repo.git"));
    assert!(!valid_url("host:/absolute"));
    assert!(!valid_url("host:"));
}

#[test]
fn splits_ssh_authorities_from_url_bodies() {
    assert_eq!(authority_host("host.example/path"), "host.example");
    assert_eq!(authority_host("user@host.example/path"), "host.example");
    assert_eq!(authority_host("host.example?q=1"), "host.example");
    assert_eq!(authority_host(""), "");
}

#[test]
fn validates_ssh_authority_hosts() {
    assert!(valid_ssh_authority("host.example"));
    assert!(valid_ssh_authority("[::1]"));
    assert!(valid_ssh_authority("[2001:db8::1]"));
    assert!(!valid_ssh_authority(""));
    assert!(!valid_ssh_authority("-bad"));
    assert!(!valid_ssh_authority("host t"));
    assert!(!valid_ssh_authority("[not-alnum]"));
}

#[test]
fn validates_scp_like_hosts() {
    assert_eq!(
        scp_host("git@github.com", "owner/repo.git"),
        Some("github.com")
    );
    assert_eq!(scp_host("github.com", "owner/repo.git"), Some("github.com"));
    assert_eq!(scp_host("", "path"), None);
    assert_eq!(scp_host("host", ""), None);
    assert_eq!(scp_host("host", "/absolute"), None);
    assert_eq!(scp_host("bad user@host", "path"), None);
    assert_eq!(scp_host("user@-bad", "path"), None);
    assert_eq!(scp_host("user@", "path"), None);
    assert!(valid_host_name("a.b-c_d"));
    assert!(!valid_host_name("-bad"));
    assert!(valid_ssh_user("git"));
    assert!(!valid_ssh_user(""));
    assert!(!valid_ssh_user("bad user"));
}

#[test]
fn separates_credential_free_hosts() {
    assert_eq!(
        credentialed_host("https", "user:pw@example.com/r"),
        Some("example.com/r")
    );
    assert_eq!(credentialed_host("https", "example.com/r"), None);
    assert_eq!(credentialed_host("unknown", "u@h/r"), None);
    assert_eq!(credentialed_host("https", "//double//host"), None);
    assert_eq!(credentialed_host("https", "@host/r"), None);
    assert_eq!(credentialed_host("https", "/user@host/r"), None);
    assert_eq!(credentialed_host("ht tps", "u@h/r"), None);
    // Scheme matching is strict lowercase; uppercase schemes keep the URL untouched.
    assert_eq!(credentialed_host("HTTPS", "u@h/r"), None);
}

#[test]
fn parses_remote_verbose_lines() {
    let text = "origin\thttps://example.com/r.git (fetch)\norigin\tgit@h:o/p.git (push)\nbad name\tx (fetch)\nnourl\tx (push)\n";
    assert_eq!(
        parse_remote_lines(text),
        vec![("origin", "https://example.com/r.git")]
    );
}

#[test]
fn collects_bounded_conflict_paths() {
    let text = String::from("tree\0a\0b\0\0ignored");
    let mut parts = text.split('\0');
    let _tree = parts.next().unwrap();
    assert_eq!(conflict_paths(parts).unwrap(), vec!["a", "b"]);
    let empty = String::from("tree\0\0x");
    let mut parts = empty.split('\0');
    let _tree = parts.next().unwrap();
    assert_eq!(conflict_paths(parts).unwrap(), Vec::<String>::new());
    let long = "tree\0".to_owned() + &"a\0".repeat(300);
    let mut parts = long.split('\0');
    let _tree = parts.next().unwrap();
    assert!(conflict_paths(parts).is_err());
}

#[test]
fn builds_credential_free_remote_entries() {
    let text = "origin\thttps://u:pw@example.com/r.git (fetch)\n";
    let entries = remote_entries(text).unwrap();
    assert_eq!(entries[0]["name"], "origin");
    assert_eq!(entries[0]["fetch_url"], "https://example.com/r.git");
    let long = ("r\thttps://example.com/x (fetch)\n").repeat(70);
    assert!(remote_entries(&long).is_err());
    let empty = "";
    assert_eq!(
        remote_entries(empty).unwrap(),
        Vec::<serde_json::Value>::new()
    );
}

#[test]
fn validates_configured_fetch_refspec_text() {
    use super::validate_configured_spec_text;
    assert!(validate_configured_spec_text("").is_ok());
    assert!(validate_configured_spec_text("+refs/heads/*:refs/remotes/upstream/*\n").is_ok());
    assert!(validate_configured_spec_text("refs/heads/main:refs/remotes/up/main\n").is_ok());
    assert!(validate_configured_spec_text("+refs/heads/*:refs/heads/evil\n").is_err());
    assert!(
        validate_configured_spec_text(
            "refs/heads/*:refs/remotes/upstream/*\nrefs/tags/*:refs/tags/*\n"
        )
        .is_err()
    );
    assert!(validate_configured_spec_text("+refs/heads/*:refs/remotes/upstream/*\n").is_ok());
}

#[test]
fn builds_fetch_response_summary() {
    let mut before = BTreeMap::new();
    before.insert("refs/remotes/up/main".to_owned(), "a".repeat(40));
    let mut after = BTreeMap::new();
    after.insert("refs/remotes/up/main".to_owned(), "b".repeat(40));
    after.insert("refs/remotes/up/new".to_owned(), "c".repeat(40));
    let response = fetch_response(
        &Source::Remote("up".to_owned()),
        &before,
        &after,
        json!({"commit": "d".repeat(40)}),
    );
    assert_eq!(response["ok"], true);
    assert_eq!(response["source"]["remote"], "up");
    let refs = response["refs"].as_array().unwrap();
    assert_eq!(refs.len(), 2);
    assert_eq!(response["fetch_head"]["commit"], "d".repeat(40));
    let url_response = fetch_response(
        &Source::Url("https://u:pw@example.com/r.git".to_owned()),
        &before,
        &after,
        serde_json::Value::Null,
    );
    assert_eq!(url_response["source"]["url"], "https://example.com/r.git");
    assert!(url_response["fetch_head"].is_null());
}

#[test]
fn counts_completed_conflict_hunks() {
    let text = "<<<<<<< ours\nleft\n=======\nright\n>>>>>>> theirs\nrest\n";
    assert_eq!(count_conflict_hunks(text), 1);
    assert_eq!(count_conflict_hunks("<<<<<<< only\n"), 0);
    assert_eq!(
        count_conflict_hunks("<<<<<<< a\n=======\n>>>>>>> b\ndiff --git a/f b/f\n<<<<<<<\n"),
        1
    );
    assert_eq!(count_conflict_hunks("clean text\n=======\n"), 0);
}
