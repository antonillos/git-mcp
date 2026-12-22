# Git MCP policy

Keep the default tool surface read-only. Require --allow-write for delivery.
Allow exact checkout roots or a canonical subtree strictly inside a read root. Sign commits and verify signatures
before pushing. Never force push. Never accept arbitrary Git arguments, shell
commands, environment overrides or client-supplied authorization roots.
Require canonical checkout scope on every call. Keep outputs bounded and
avoid logging paths, patches, repository configuration and Git stderr.

Keep tests in separate files. Exercise protocol changes over stdio with
temporary repositories. Check invalid inputs, linked worktrees and index
preservation. Never use a developer checkout as a mutation fixture.

Before delivery run locked cargo_verify with all targets, denied warnings
and CRAP enabled, cargo_deny for bans and sources, and cargo_audit.
Treat incomplete measurements and scanner errors as failures. Keep the
CRAP threshold at 8 and the warning budget at zero. Fix findings without
relaxing gates or excluding production code. Commit Cargo.lock.
