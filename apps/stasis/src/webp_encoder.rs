//! Build-host WebP encoder (libwebp 1.6.0), built on demand from tools/webp-encode.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use sha2::{Digest, Sha256};
use stasis_assets::WebpEncoder;

const CMAKE_LISTS: &str = include_str!("../../../tools/webp-encode/CMakeLists.txt");
const ENCODER_SOURCE: &str = include_str!("../../../tools/webp-encode/stasis_webp_encode.c");
const LIBWEBP_VERSION: &str = "libwebp-1.6.0";
const IDENTITY: &str = "libwebp-1.6.0;stasis_webp_encode-v1";
const EXE_NAME: &str = if cfg!(windows) {
    "stasis_webp_encode.exe"
} else {
    "stasis_webp_encode"
};

#[derive(Debug, Clone)]
pub(crate) struct ProcessWebpEncoder {
    executable: PathBuf,
    identity: String,
}

impl WebpEncoder for ProcessWebpEncoder {
    fn identity(&self) -> String {
        self.identity.clone()
    }

    fn encode_rgba(
        &self,
        width: u32,
        height: u32,
        rgba: &[u8],
        quality: Option<u8>,
    ) -> Result<Vec<u8>, String> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| format!("WebP image size {width}x{height} overflows"))?;
        if rgba.len() != expected {
            return Err(format!(
                "WebP encode expected {expected} RGBA bytes for {width}x{height}, got {}",
                rgba.len()
            ));
        }
        let mode = match quality {
            Some(q) => q.to_string(),
            None => "lossless".to_string(),
        };
        let mut child = Command::new(&self.executable)
            .arg(width.to_string())
            .arg(height.to_string())
            .arg(&mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run {}: {e}", self.executable.display()))?;
        let mut stdin = child.stdin.take().ok_or("helper stdin unavailable")?;
        // Feed stdin from a thread so a large image cannot deadlock against stdout.
        let output = std::thread::scope(|scope| {
            let writer = scope.spawn(move || {
                let result = stdin.write_all(rgba);
                drop(stdin);
                result
            });
            let output = child.wait_with_output();
            let _ = writer.join();
            output
        })
        .map_err(|e| format!("WebP helper failed to finish: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "WebP helper exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let webp = output.stdout;
        if webp.len() < 12 || &webp[0..4] != b"RIFF" || &webp[8..12] != b"WEBP" {
            return Err("WebP helper output is not a RIFF/WEBP file".to_string());
        }
        Ok(webp)
    }
}

fn build_key() -> String {
    let mut hasher = Sha256::new();
    hasher.update(CMAKE_LISTS.as_bytes());
    hasher.update(ENCODER_SOURCE.as_bytes());
    hasher.update(LIBWEBP_VERSION.as_bytes());
    // 16 hex chars (64 bits) keep the cache path short.
    hasher
        .finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn run_tool(command: &mut Command, what: &str) -> Result<(), String> {
    let output = command.output().map_err(|e| {
        format!(
            "WebP output needs CMake and a C compiler to build the libwebp encoder, \
             but {what} could not start: {e}"
        )
    })?;
    if output.status.success() {
        return Ok(());
    }
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    let tail: Vec<&str> = text.lines().rev().take(40).collect();
    let tail: Vec<&str> = tail.into_iter().rev().collect();
    Err(format!(
        "WebP output needs the libwebp encoder helper, which failed at {what} ({}). \
         It requires CMake, a C compiler, and network access to download libwebp 1.6.0.\n{}",
        output.status,
        tail.join("\n")
    ))
}

/// The helper under `stasis_cache`, building it on a miss. Only the executable
/// is kept; the CMake tree is built in a short scratch directory and removed.
pub(crate) fn ensure_webp_encoder(stasis_cache: &Path) -> Result<ProcessWebpEncoder, String> {
    static BUILD_COUNT: AtomicUsize = AtomicUsize::new(0);
    let root = stasis_cache.join("webp");
    let dir = root.join(build_key());
    let executable = dir.join(EXE_NAME);
    let make = |executable: PathBuf| ProcessWebpEncoder {
        executable,
        identity: IDENTITY.to_string(),
    };
    if executable.is_file() {
        return Ok(make(executable));
    }
    // Unique per build, so concurrent packages never share a CMake tree.
    let scratch = root.join(format!(
        "b{}-{}",
        std::process::id(),
        BUILD_COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    let installed = build_webp_encoder(&scratch, &dir, &executable);
    // Removed after a failure too; the error already carries the tool output.
    let _ = fs::remove_dir_all(&scratch);
    installed?;
    Ok(make(executable))
}

fn build_webp_encoder(scratch: &Path, dir: &Path, executable: &Path) -> Result<(), String> {
    if scratch.exists() {
        fs::remove_dir_all(scratch)
            .map_err(|e| format!("cannot clear {}: {e}", scratch.display()))?;
    }
    let src = scratch.join("s");
    let build = scratch.join("b");
    for path in [src.as_path(), dir] {
        fs::create_dir_all(path).map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    }
    for (name, text) in [
        ("CMakeLists.txt", CMAKE_LISTS),
        ("stasis_webp_encode.c", ENCODER_SOURCE),
    ] {
        fs::write(src.join(name), text)
            .map_err(|e| format!("cannot write {}: {e}", src.join(name).display()))?;
    }
    run_tool(
        Command::new("cmake")
            .arg("-S")
            .arg(&src)
            .arg("-B")
            .arg(&build)
            .arg("-DCMAKE_BUILD_TYPE=Release"),
        "cmake configure",
    )?;
    run_tool(
        Command::new("cmake")
            .arg("--build")
            .arg(&build)
            .arg("--config")
            .arg("Release"),
        "cmake build",
    )?;
    // Multi-config generators put the executable under Release/.
    let built = [build.join(EXE_NAME), build.join("Release").join(EXE_NAME)]
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| {
            format!(
                "cmake build produced no {EXE_NAME} under {}",
                build.display()
            )
        })?;
    let temp = scratch.join(EXE_NAME);
    fs::copy(&built, &temp).map_err(|e| format!("cannot copy {}: {e}", built.display()))?;
    if let Err(error) = fs::rename(&temp, executable) {
        // Another package may have installed the same build first.
        if !executable.is_file() {
            return Err(format!("cannot install {}: {error}", executable.display()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static BUILD_LOCK: Mutex<()> = Mutex::new(());

    fn encoder() -> ProcessWebpEncoder {
        let _guard = BUILD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join("stasis-webp-encoder-test-cache");
        ensure_webp_encoder(&root).expect("build webp encoder")
    }

    #[test]
    fn only_the_executable_is_kept_in_the_cache() {
        let executable = encoder().executable;
        let dir = executable.parent().expect("encoder directory");
        let kept: Vec<_> = fs::read_dir(dir)
            .expect("list encoder directory")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(kept, [std::ffi::OsString::from(EXE_NAME)]);
        assert_eq!(
            dir.parent().and_then(Path::file_name),
            Some("webp".as_ref())
        );
    }

    #[test]
    fn lossless_2x2_is_vp8l() {
        let rgba = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128,
        ];
        let webp = encoder().encode_rgba(2, 2, &rgba, None).unwrap();
        assert_eq!(&webp[0..4], b"RIFF");
        assert_eq!(&webp[8..12], b"WEBP");
        assert_eq!(&webp[12..16], b"VP8L");
    }

    #[test]
    fn lossy_16x16_with_alpha_reports_sizes() {
        let mut rgba = Vec::new();
        for y in 0..16u32 {
            for x in 0..16u32 {
                rgba.extend_from_slice(&[
                    (x * 16) as u8,
                    (y * 16) as u8,
                    128,
                    (x * 8 + y * 8) as u8,
                ]);
            }
        }
        let enc = encoder();
        let lossy = enc.encode_rgba(16, 16, &rgba, Some(80)).unwrap();
        let lossless = enc.encode_rgba(16, 16, &rgba, None).unwrap();
        eprintln!(
            "webp sizes: lossy={} lossless={}",
            lossy.len(),
            lossless.len()
        );
        assert_eq!(&lossy[12..16], b"VP8X");
    }

    #[test]
    fn wrong_byte_count_is_rejected_without_running_helper() {
        let enc = ProcessWebpEncoder {
            executable: PathBuf::from("does-not-exist"),
            identity: IDENTITY.to_string(),
        };
        let err = enc.encode_rgba(2, 2, &[0; 15], None).unwrap_err();
        assert!(err.contains("expected 16"), "{err}");
    }
}
