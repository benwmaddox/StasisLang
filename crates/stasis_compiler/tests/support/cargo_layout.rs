use std::path::{Path, PathBuf};

/// Directory holding the freshly built `stasis_dynload` runtime for this test
/// binary. Older Cargo runs tests from `<profile>/deps` next to the library.
/// Cargo 1.100 runs them from `<profile>/build/<package>/<hash>/out` and leaves
/// the library in `<profile>/build/stasis_dynload/<hash>/out`, so search there
/// and pick the newest copy. Callers also check this directory's parent.
// Some tests call this only on certain platforms.
#[allow(dead_code)]
pub fn cargo_deps_dir() -> PathBuf {
    let executable = std::env::current_exe().expect("test executable");
    let parent = executable.parent().expect("test executable directory");
    if parent.file_name().is_some_and(|name| name == "deps") {
        return parent.to_path_buf();
    }
    let Some(profile) = executable
        .ancestors()
        .skip(1)
        .find(|ancestor| ancestor.file_name().is_some_and(|name| name == "build"))
        .and_then(Path::parent)
    else {
        return parent.to_path_buf();
    };
    let library = if cfg!(windows) {
        "stasis_dynload.dll"
    } else if cfg!(target_os = "macos") {
        "libstasis_dynload.dylib"
    } else {
        "libstasis_dynload.so"
    };
    std::fs::read_dir(profile.join("build").join("stasis_dynload"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join("out"))
        .filter_map(|out| {
            let modified = std::fs::metadata(out.join(library)).ok()?.modified().ok()?;
            Some((modified, out))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, out)| out)
        .unwrap_or_else(|| profile.join("deps"))
}
