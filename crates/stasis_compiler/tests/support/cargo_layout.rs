use std::path::PathBuf;

/// Cargo's `deps` directory for the running test binary. Older Cargo runs
/// tests from `<profile>/deps`; newer Cargo runs them from
/// `<profile>/build/<package>/<hash>/out` and uplifts cdylibs into `<profile>`.
/// Callers search this directory and its parent (the profile directory).
// Some tests call this only on certain platforms.
#[allow(dead_code)]
pub fn cargo_deps_dir() -> PathBuf {
    let executable = std::env::current_exe().expect("test executable");
    let parent = executable.parent().expect("test executable directory");
    if parent.file_name().is_some_and(|name| name == "deps") {
        return parent.to_path_buf();
    }
    executable
        .ancestors()
        .skip(1)
        .find(|ancestor| ancestor.file_name().is_some_and(|name| name == "build"))
        .and_then(|build| build.parent())
        .map(|profile| profile.join("deps"))
        .unwrap_or_else(|| parent.to_path_buf())
}
