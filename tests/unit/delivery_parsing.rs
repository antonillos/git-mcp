use super::{effective_host, host_shape, ssh_origin};

#[test]
fn parses_only_supported_ssh_origins() {
    assert_eq!(
        ssh_origin("git@work:owner/demo.git"),
        Some(("work", "owner/demo.git"))
    );
    assert_eq!(
        ssh_origin("ssh://git@work/owner/demo.git"),
        Some(("work", "owner/demo.git"))
    );
    assert_eq!(ssh_origin("git@-option:owner/demo.git"), None);
    assert_eq!(ssh_origin("ssh://git@work:2222/owner/demo.git"), None);
    assert_eq!(ssh_origin("https://github.com/owner/demo.git"), None);
}

#[test]
fn classifies_literal_github_hostname_case_insensitively() {
    for host in ["github.com", "GITHUB.COM"] {
        assert_eq!(host_shape(host), "literal GitHub SSH URL");
    }
    assert_eq!(host_shape("work"), "SSH alias URL");
}

#[test]
fn reads_only_effective_hostname() {
    assert_eq!(
        effective_host("host work\nhostname github.com\nuser git\n"),
        Some("github.com")
    );
    assert_eq!(
        effective_host("hostname other.example\n"),
        Some("other.example")
    );
    assert_eq!(effective_host("hostname github.com trailing\n"), None);
    assert_eq!(effective_host("host work\n"), None);
}
