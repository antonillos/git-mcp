pub fn fixture_path() -> std::ffi::OsString {
    let path = std::env::var_os("PATH").unwrap();
    // Prefer system Git to developer tracking shims that require a real HOME.
    if cfg!(target_os = "macos") {
        return std::env::join_paths(
            std::iter::once("/usr/bin".into()).chain(std::env::split_paths(&path)),
        )
        .unwrap();
    }
    path
}
