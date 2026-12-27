#![cfg(windows)]

use image::GenericImageView;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);
const TIMEOUT: Duration = Duration::from_secs(60);
const RELEASE_BUILD_TIMEOUT: Duration = Duration::from_secs(180);

struct CompletedProcess {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

struct TestTree(PathBuf);

impl Drop for TestTree {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn temp_dir(name: &str) -> PathBuf {
    repository_root()
        .join("target/windows-launch-tests")
        .join(format!(
            "stasis_windows_launch_{name}_{}_{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::SeqCst)
        ))
}

fn copy_tree(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).expect("create fixture destination");
    for entry in fs::read_dir(source).expect("read fixture directory") {
        let entry = entry.expect("read fixture entry");
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        if source_path.is_dir() {
            copy_tree(&source_path, &destination_path);
        } else {
            fs::copy(&source_path, &destination_path).expect("copy fixture file");
        }
    }
}

fn materialize_toolchain_stdlib(project: &Path) {
    let destination = project.join(".stasis_cache/toolchain/src/stdlib");
    copy_tree(&repository_root().join("src/stdlib"), &destination);
    assert!(
        destination.join("graphics.stasis").is_file(),
        "toolchain stdlib staging omitted graphics.stasis"
    );
}

fn finish_child(mut child: Child, description: &str, timeout: Duration) -> CompletedProcess {
    let stdout_pipe = child.stdout.take().expect("capture child stdout");
    let stderr_pipe = child.stderr.take().expect("capture child stderr");
    let stdout_reader = thread::spawn(move || {
        let mut output = Vec::new();
        let mut pipe = stdout_pipe;
        pipe.read_to_end(&mut output).expect("read child stdout");
        output
    });
    let stderr_reader = thread::spawn(move || {
        let mut output = Vec::new();
        let mut pipe = stderr_pipe;
        pipe.read_to_end(&mut output).expect("read child stderr");
        output
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll child") {
            break status;
        }
        if started.elapsed() >= timeout {
            child.kill().ok();
            child.wait().ok();
            let stdout = stdout_reader.join().expect("join stdout reader");
            let stderr = stderr_reader.join().expect("join stderr reader");
            panic!(
                "{description} exceeded {} seconds: stdout={} stderr={}",
                timeout.as_secs(),
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr)
            );
        }
        thread::sleep(Duration::from_millis(25));
    };
    CompletedProcess {
        status,
        stdout: stdout_reader.join().expect("join stdout reader"),
        stderr: stderr_reader.join().expect("join stderr reader"),
    }
}

fn launch_with_timeout(
    mut command: Command,
    description: &str,
    timeout: Duration,
) -> CompletedProcess {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = command
        .spawn()
        .unwrap_or_else(|error| panic!("start {description}: {error}"));
    finish_child(child, description, timeout)
}

fn launch(command: Command, description: &str) -> CompletedProcess {
    launch_with_timeout(command, description, TIMEOUT)
}

fn launch_release_build(command: Command) -> CompletedProcess {
    launch_with_timeout(command, "release build", RELEASE_BUILD_TIMEOUT)
}

fn configure_capture(command: &mut Command, screenshot: &Path, exit_after: bool) {
    command
        .env("STASIS_SCREENSHOT_ONCE", screenshot)
        .env("STASIS_SCREENSHOT_FRAME", "2")
        .env("STASIS_GFX_LOG_SPRITES", "1");
    if exit_after {
        command.env("STASIS_EXIT_AFTER_SCREENSHOT", "1");
    } else {
        command.env_remove("STASIS_EXIT_AFTER_SCREENSHOT");
    }
}

fn ffmpeg_directory(root: &Path) -> Option<PathBuf> {
    let code_root = root.parent().and_then(Path::parent).unwrap_or(root);
    for bundled in [
        code_root.join("ffmpeg-9.0.1-essentials_build/bin"),
        code_root.join("ffmpeg-9.0.1-essentials_build/ffmpeg-9.0.1-essentials_build/bin"),
    ] {
        if bundled.join("ffmpeg.exe").is_file() && bundled.join("ffprobe.exe").is_file() {
            return Some(bundled);
        }
    }
    let ffmpeg = Command::new("ffmpeg").arg("-version").output().ok();
    let ffprobe = Command::new("ffprobe").arg("-version").output().ok();
    if ffmpeg
        .as_ref()
        .is_some_and(|output| output.status.success())
        && ffprobe
            .as_ref()
            .is_some_and(|output| output.status.success())
    {
        Some(PathBuf::from(""))
    } else {
        None
    }
}

fn add_ffmpeg_path(command: &mut Command, directory: &Path) {
    if !directory.as_os_str().is_empty() {
        let current = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = std::env::split_paths(&current).collect::<Vec<_>>();
        paths.insert(0, directory.to_path_buf());
        if let Ok(path) = std::env::join_paths(paths) {
            command.env("PATH", path);
        }
    }
}

fn assert_launch(description: &str, completed: CompletedProcess, screenshot: &Path) {
    let stdout = String::from_utf8_lossy(&completed.stdout);
    let stderr = String::from_utf8_lossy(&completed.stderr);
    assert!(
        completed.status.success(),
        "{description} failed with {:?}\nstdout={stdout}\nstderr={stderr}",
        completed.status.code()
    );
    let log = format!("{stdout}\n{stderr}").replace('\\', "/");
    assert!(
        log.contains("Stasis renderer loading screen presented:"),
        "{description} did not present the cross-platform startup loading frame: {log}"
    );
    assert!(
        log.contains("assets/smoke.ttf"),
        "{description} did not load the smoke font: {log}"
    );
    assert!(
        log.contains("Stasis render contract v8"),
        "{description} did not submit a frame"
    );
    let image = image::open(screenshot)
        .unwrap_or_else(|error| panic!("{description} did not capture a PNG: {error}"));
    assert_eq!(image.dimensions(), (320, 180), "{description} capture size");
    let rgba = image.to_rgba8();
    let png_pixel = rgba.get_pixel(80, 62).0;
    let svg_pixel = rgba.get_pixel(220, 50).0;
    assert!(
        png_pixel[0] > 180 && png_pixel[2] > 180,
        "{description} PNG pixel {png_pixel:?}"
    );
    assert!(svg_pixel[1] > 150, "{description} SVG pixel {svg_pixel:?}");

    // The launch fixture deliberately uses a rooted virtual font path.  A
    // successful load log is not enough: an old graphics DLL can report a
    // nonzero handle while the command buffer still renders no glyphs.  Keep
    // this region around the cached label and count its warm, high-contrast
    // pixels so every launch path proves the font reached the compositor.
    let glyph_pixels = rgba
        .pixels()
        .enumerate()
        .filter(|(index, pixel)| {
            let x = (*index as u32) % image.width();
            let y = (*index as u32) / image.width();
            x >= 48
                && x < 280
                && y >= 108
                && y < 168
                && pixel[0] > 120
                && pixel[1] > 70
                && pixel[0] > pixel[2].saturating_add(35)
        })
        .count();
    assert!(
        glyph_pixels >= 20,
        "{description} cached label did not render visible glyph pixels: {glyph_pixels}"
    );
}

fn parse_dimensions(log: &str, key: &str) -> (u32, u32) {
    let value = log
        .split_whitespace()
        .find_map(|part| part.strip_prefix(key))
        .unwrap_or_else(|| panic!("missing {key} in presentation log: {log}"));
    let (width, height) = value
        .trim_end_matches(|character: char| !character.is_ascii_digit())
        .split_once('x')
        .unwrap_or_else(|| panic!("invalid {key} dimensions: {value}"));
    (
        width.parse().expect("numeric presentation width"),
        height.parse().expect("numeric presentation height"),
    )
}

fn assert_maximized_portrait(description: &str, completed: CompletedProcess, screenshot: &Path) {
    let stdout = String::from_utf8_lossy(&completed.stdout);
    let stderr = String::from_utf8_lossy(&completed.stderr);
    assert!(
        completed.status.success(),
        "{description} failed with {:?}\nstdout={stdout}\nstderr={stderr}",
        completed.status.code()
    );
    let log = format!("{stdout}\n{stderr}");
    let presentation = log
        .lines()
        .filter(|line| line.contains("Stasis window presentation: mode=maximized"))
        .last()
        .unwrap_or_else(|| panic!("{description} did not maximize its desktop window: {log}"));
    let mut modes = Vec::new();
    for line in log
        .lines()
        .filter(|line| line.contains("Stasis window presentation: mode="))
    {
        let mode = line
            .split_whitespace()
            .find_map(|part| part.strip_prefix("mode="))
            .expect("presentation mode token");
        if modes.last().copied() != Some(mode) {
            modes.push(mode);
        }
    }
    assert_eq!(
        modes,
        [
            "maximized",
            "fullscreen",
            "maximized",
            "windowed",
            "maximized"
        ],
        "{description} should apply tick requests at distinct host boundaries"
    );
    assert_eq!(
        parse_dimensions(presentation, "logical="),
        (360, 720),
        "{description} logical canvas"
    );
    let native = parse_dimensions(presentation, "native=");
    let bounds = parse_dimensions(presentation, "bounds=");
    let usable = parse_dimensions(presentation, "usable=");
    assert_eq!(
        native.0, usable.0,
        "{description} client width should fill the usable work area"
    );
    assert!(
        native.1 <= usable.1
            && usable.1 - native.1 < 128
            && bounds.0 >= usable.0
            && bounds.1 >= usable.1,
        "{description} should use normal maximized chrome inside the usable work area: native={native:?} bounds={bounds:?} usable={usable:?}"
    );

    let image = image::open(screenshot)
        .unwrap_or_else(|error| panic!("{description} did not capture a PNG: {error}"))
        .to_rgba8();
    let drawable = parse_dimensions(presentation, "drawable=");
    let capture = image.dimensions();
    assert!(
        capture.0 > 0
            && capture.1 > 0
            && capture.0 <= drawable.0
            && capture.1 <= drawable.1,
        "{description} fitted capture should be contained within the full drawable backing: capture={capture:?} drawable={drawable:?}"
    );
    let aspect_error = (capture.0 * 720).abs_diff(capture.1 * 360);
    assert!(
        aspect_error <= 360,
        "{description} capture should preserve the 360x720 logical aspect within half a physical pixel: capture={}x{} error={aspect_error}",
        capture.0,
        capture.1
    );
    let last_x = image.width() - 1;
    let last_y = image.height() - 1;
    for (name, pixels) in [
        (
            "top",
            (0..image.width())
                .map(|x| *image.get_pixel(x, 0))
                .collect::<Vec<_>>(),
        ),
        (
            "right",
            (0..image.height())
                .map(|y| *image.get_pixel(last_x, y))
                .collect(),
        ),
        (
            "bottom",
            (0..image.width())
                .map(|x| *image.get_pixel(x, last_y))
                .collect(),
        ),
        (
            "left",
            (0..image.height())
                .map(|y| *image.get_pixel(0, y))
                .collect(),
        ),
    ] {
        assert!(
            pixels
                .iter()
                .any(|pixel| pixel.0[0] > 80 || pixel.0[1] > 80 || pixel.0[2] > 80),
            "{description} clipped the {name} logical framebuffer edge"
        );
    }
}

fn app_control_blocked(completed: &CompletedProcess) -> bool {
    !completed.status.success()
        && String::from_utf8_lossy(&completed.stderr)
            .contains("err=4551 An Application Control policy has blocked this file")
}

fn stasis_command(project: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_stasis"));
    let root = repository_root();
    command.current_dir(project);
    let runner = root.join("runtime/build/bin/Release/stasis_runner.exe");
    if std::env::var_os("STASIS_RUNTIME_RUNNER_PATH").is_none() && runner.is_file() {
        command.env("STASIS_RUNTIME_RUNNER_PATH", runner);
    }
    let graphics = root.join("runtime/build/bin/Release/stasis_graphics.dll");
    if std::env::var_os("STASIS_RUNTIME_DLL_PATH").is_none() && graphics.is_file() {
        command.env("STASIS_RUNTIME_DLL_PATH", graphics);
    }
    command
}

#[test]
fn every_supported_windows_game_launch_path_loads_assets_and_renders() {
    let root = repository_root();
    let fixture = root.join("samples/windows_launch_smoke");
    let test_tree = TestTree(temp_dir("matrix"));
    let parent = &test_tree.0;
    let project = parent.join("windows_launch_smoke");
    copy_tree(&fixture, &project);
    for generated in ["build", "dist", "target", ".stasis_cache"] {
        fs::remove_dir_all(project.join(generated)).ok();
    }
    materialize_toolchain_stdlib(&project);

    let nested_launch_dir = project.join("nested/launch");
    fs::create_dir_all(&nested_launch_dir).expect("create nested manifest launch directory");
    for case in ["play", "play_manifest_nested", "run_watch", "live"] {
        let screenshot = parent.join(format!("{case}.png"));
        let command_dir = if case == "play_manifest_nested" {
            &nested_launch_dir
        } else {
            &project
        };
        let mut command = stasis_command(command_dir);
        match case {
            "play" => {
                command.args([
                    "play",
                    "main.stasis",
                    "--ticks",
                    "2",
                    "--screenshot-frame",
                    "2",
                    "--screenshot",
                    screenshot.to_str().unwrap(),
                    "--exit-after-screenshot",
                ]);
            }
            "play_manifest_nested" => {
                command.args([
                    "play",
                    "--ticks",
                    "2",
                    "--screenshot-frame",
                    "2",
                    "--screenshot",
                    screenshot.to_str().unwrap(),
                    "--exit-after-screenshot",
                ]);
            }
            "run_watch" => {
                command.args(["run", "--watch"]);
                configure_capture(&mut command, &screenshot, true);
            }
            "live" => {
                command.args([
                    "live",
                    "main.stasis",
                    "--live-script",
                    "live.commands",
                    "--live-json",
                ]);
                configure_capture(&mut command, &screenshot, false);
            }
            _ => unreachable!(),
        }
        assert_launch(case, launch(command, case), &screenshot);
    }

    let release = launch_release_build({
        let mut command = stasis_command(&project);
        command.args(["build", "--mode", "release"]);
        command
    });
    assert!(
        release.status.success(),
        "release build failed: {}",
        String::from_utf8_lossy(&release.stderr)
    );
    let release_screenshot = parent.join("release.png");
    let mut release_command = Command::new(project.join("build/windows_launch_smoke.exe"));
    release_command.current_dir(&project);
    configure_capture(&mut release_command, &release_screenshot, true);
    let release_run = launch(release_command, "release executable");
    let release_blocked = app_control_blocked(&release_run);
    if release_blocked {
        eprintln!("release executable was blocked by Windows Application Control (error 4551)");
    } else {
        assert_launch("release executable", release_run, &release_screenshot);
    }

    let package = launch_with_timeout(
        {
            let mut command = stasis_command(&project);
            command.args(["package", "--target", "desktop", "--development-build"]);
            command
        },
        "desktop package",
        RELEASE_BUILD_TIMEOUT,
    );
    assert!(
        package.status.success(),
        "desktop package failed: {}",
        String::from_utf8_lossy(&package.stderr)
    );
    let package_root = project.join("dist/windows_launch_smoke-desktop");
    let package_payload = package_root.join("app");
    assert!(package_root.join("windows_launch_smoke.exe").is_file());
    assert!(package_payload.is_dir());
    for relative in [
        "assets/manifest.json",
        "stasis.json",
        "stasis_provenance.json",
    ] {
        assert!(
            package_payload.join(relative).exists(),
            "Windows package payload should contain {relative}"
        );
    }
    for obsolete in [
        "stasis_dynload.dll",
        "stasis_graphics.dll",
        "windows_launch_smoke.dll",
        "windows_launch_smoke.exe.launch",
    ] {
        assert!(
            !package_payload.join(obsolete).exists(),
            "Windows production package should not contain {obsolete}"
        );
    }
    assert!(!package_root.join("stasis_graphics.dll").exists());
    let package_screenshot = parent.join("package.png");
    let mut package_command = Command::new(package_root.join("windows_launch_smoke.exe"));
    package_command.current_dir(&package_root);
    configure_capture(&mut package_command, &package_screenshot, true);
    let package_run = launch(package_command, "packaged executable");
    let package_blocked = app_control_blocked(&package_run);
    if package_blocked {
        eprintln!("packaged executable was blocked by Windows Application Control (error 4551)");
    } else {
        assert_launch("packaged executable", package_run, &package_screenshot);
    }
    assert_eq!(
        release_blocked, package_blocked,
        "Application Control must not hide a failure in only one AOT launch path"
    );
}

#[test]
fn recording_composites_a_cached_scene_without_a_reload_hook() {
    let root = repository_root();
    if !std::env::var_os("STASIS_RUNTIME_DLL_PATH")
        .as_deref()
        .is_some_and(|path| Path::new(path).is_file())
        && !root
            .join("runtime/build/bin/Release/stasis_graphics.dll")
            .is_file()
    {
        eprintln!("Scene3D integration skipped: graphics runtime is unavailable");
        return;
    }
    let test_tree = TestTree(temp_dir("scene_recording"));
    let project = test_tree.0.join("project");
    copy_tree(&root.join("samples/windows_launch_smoke"), &project);
    materialize_toolchain_stdlib(&project);
    fs::write(
        project.join("main.stasis"),
        r#"import "/.stasis_cache/toolchain/src/stdlib/graphics.stasis";
import "/.stasis_cache/toolchain/src/stdlib/graphics3d.stasis";
import "/.stasis_cache/toolchain/src/stdlib/stdlib.stasis";
global scene: Scene3D<1, 1, 0>;
global mesh: Mesh3D;
global camera: Camera3D;
function main(): i32 {
    init_window(320, 180, "Scene recording");
    camera.pixels_per_unit = 32.0;
    scene.prelit = true;
    scene.start_mesh(mesh);
    scene.triangle(mesh, -1.0, -1.0, 0.0, 1.0, -1.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0);
    return 0;
}
function tick(): i32 { return 0; }
function render(): i32 {
    clear(0.0, 0.0, 1.0, 1.0);
    if (!scene.image.valid()) {
        scene.begin_scene(camera);
        scene.draw_mesh(mesh, 0.0, 0.0, 0.0, 0.0, 1.0);
        if (!scene.end_scene(80, 80)) { return 1; }
    }
    scene.image.draw(120.0, 50.0, 255, 0);
    return 0;
}
"#,
    )
    .unwrap();
    let screenshot = test_tree.0.join("scene.png");
    let mut command = stasis_command(&project);
    command.args(["record", "main.stasis", "--output"]);
    command.arg(&screenshot).args([
        "--width", "320", "--height", "180", "--fps", "60", "--frames", "3",
    ]);
    let result = launch(command, "Scene3D recording");
    assert!(
        result.status.success(),
        "scene recording failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let image = image::open(screenshot).unwrap().to_rgba8();
    assert_eq!(image.get_pixel(160, 90).0, [255, 0, 0, 255]);
    assert_eq!(image.get_pixel(124, 54).0, [0, 0, 255, 255]);
}

#[test]
fn recording_single_png_matches_final_frame_and_preserves_existing_output() {
    let root = repository_root();
    if !std::env::var_os("STASIS_RUNTIME_DLL_PATH")
        .as_deref()
        .is_some_and(|path| Path::new(path).is_file())
        && !root
            .join("runtime/build/bin/Release/stasis_graphics.dll")
            .is_file()
    {
        eprintln!("single PNG integration skipped: graphics runtime is unavailable");
        return;
    }
    let test_tree = TestTree(temp_dir("single_png_recording"));
    let project = test_tree.0.join("project");
    copy_tree(&root.join("samples/windows_launch_smoke"), &project);
    materialize_toolchain_stdlib(&project);
    fs::write(
        project.join("main.stasis"),
        r#"import "/.stasis_cache/toolchain/src/stdlib/graphics.stasis";
global screenshot_tick: i32;
function main(): i32 {
    init_window(320, 180, "Single PNG");
    screenshot_tick = 0;
    return 0;
}
function tick(): i32 {
    screenshot_tick += 1;
    return 0;
}
function render(): i32 {
    clear(i32_to_f32(screenshot_tick) / 4.0, 0.0, 0.0, 1.0);
    return 0;
}
function on_code_swap(): void {
}
"#,
    )
    .expect("write changing screenshot scene");
    let capture = |output: &Path| {
        let mut command = stasis_command(&project);
        command.args(["--json", "record", "main.stasis", "--output"]);
        command.arg(output).args([
            "--width", "321", "--height", "181", "--fps", "60", "--frames", "3",
        ]);
        launch(command, "single PNG recording")
    };
    let sequence = test_tree.0.join("sequence");
    let sequence_run = capture(&sequence);
    assert!(
        sequence_run.status.success(),
        "sequence failed: stdout={} stderr={}",
        String::from_utf8_lossy(&sequence_run.stdout),
        String::from_utf8_lossy(&sequence_run.stderr)
    );
    let screenshot = test_tree.0.join("screenshot.PNG");
    let screenshot_run = capture(&screenshot);
    assert!(
        screenshot_run.status.success(),
        "screenshot failed: stdout={} stderr={}",
        String::from_utf8_lossy(&screenshot_run.stdout),
        String::from_utf8_lossy(&screenshot_run.stderr)
    );
    let bytes = fs::read(&screenshot).expect("read direct PNG screenshot");
    assert_eq!(bytes, fs::read(sequence.join("frame-000003.png")).unwrap());
    assert_ne!(bytes, fs::read(sequence.join("frame-000001.png")).unwrap());
    assert_eq!(
        image::open(&screenshot).unwrap().to_rgba8().dimensions(),
        (321, 181)
    );
    let stdout = String::from_utf8_lossy(&screenshot_run.stdout);
    let receipt: serde_json::Value = serde_json::from_str(
        stdout
            .lines()
            .rev()
            .find(|line| line.starts_with("{\"command\":\"record\""))
            .expect("record JSON receipt"),
    )
    .expect("parse screenshot receipt");
    assert_eq!(receipt["result"]["format"], "png");
    assert_eq!(receipt["result"]["frames"], 3);
    let overwrite = capture(&screenshot);
    assert!(!overwrite.status.success());
    assert_eq!(fs::read(&screenshot).unwrap(), bytes);
    assert!(!fs::read_dir(&test_tree.0).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".stasis-recording-")
    }));
    if let Some(evidence) = std::env::var_os("STASIS_SINGLE_PNG_EVIDENCE") {
        fs::copy(&screenshot, evidence).expect("preserve screenshot evidence");
    }
}

#[test]
fn recording_matches_visible_play_letterbox_and_input_timeline() {
    let root = repository_root();
    let configured_runtime = std::env::var_os("STASIS_RUNTIME_DLL_PATH")
        .as_deref()
        .is_some_and(|path| Path::new(path).is_file());
    if !configured_runtime
        && !root
            .join("runtime/build/bin/Release/stasis_graphics.dll")
            .is_file()
    {
        eprintln!(
            "native recording integration skipped: runtime/build/bin/Release/stasis_graphics.dll is unavailable"
        );
        return;
    }
    let fixture = root.join("samples/windows_launch_smoke");
    let test_tree = TestTree(temp_dir("headless_recording"));
    let project = test_tree.0.join("windows_launch_smoke");
    copy_tree(&fixture, &project);
    materialize_toolchain_stdlib(&project);

    let visible = test_tree.0.join("visible.png");
    let visible_run = launch(
        {
            let mut command = stasis_command(&project);
            command.args([
                "play",
                "main.stasis",
                "--ticks",
                "2",
                "--screenshot-frame",
                "2",
                "--screenshot",
                visible.to_str().unwrap(),
                "--exit-after-screenshot",
            ]);
            command
        },
        "visible parity play",
    );
    assert_launch("visible parity play", visible_run, &visible);
    let visible_image = image::open(&visible)
        .expect("visible parity screenshot")
        .to_rgba8();
    let parity_points = [
        (10, 10),   // background
        (310, 170), // background
        (84, 66),   // PNG sprite interior
        (236, 66),  // SVG sprite interior
    ];

    let baseline = test_tree.0.join("baseline");
    let replay_session = test_tree.0.join("baseline.replay.json");
    let baseline_run = launch(
        {
            let mut command = stasis_command(&project);
            command.args([
                "record",
                "main.stasis",
                "--output",
                baseline.to_str().unwrap(),
                "--width",
                "640",
                "--height",
                "400",
                "--fps",
                "60",
                "--frames",
                "3",
                "--record-replay",
                replay_session.to_str().unwrap(),
            ]);
            command
        },
        "headless recording baseline",
    );
    assert!(
        baseline_run.status.success(),
        "headless recording baseline failed: stdout={} stderr={}",
        String::from_utf8_lossy(&baseline_run.stdout),
        String::from_utf8_lossy(&baseline_run.stderr)
    );
    let baseline_log = format!(
        "{}\n{}",
        String::from_utf8_lossy(&baseline_run.stdout),
        String::from_utf8_lossy(&baseline_run.stderr)
    );
    assert!(
        baseline_log.contains("Stasis recording presentation: hidden=1"),
        "recording did not report hidden presentation: {baseline_log}"
    );
    let baseline_files = recording_frames(&baseline);
    assert_eq!(baseline_files.len(), 3);
    let replay_json: serde_json::Value =
        serde_json::from_slice(&fs::read(&replay_session).expect("read replay session"))
            .expect("parse replay session");
    assert_eq!(replay_json["schema_version"], 3);
    assert_eq!(replay_json["total_ticks"], 3);
    assert_eq!(replay_json["final_state"]["tick"], 3);
    assert!(replay_json["segments"]
        .as_array()
        .is_some_and(|segments| !segments.is_empty() && segments.len() <= 3));
    assert!(replay_json["identity"]["compatibility"]["observed_i32"].is_array());
    assert!(replay_json["identity"]["compatibility"]["observed_f32"].is_array());
    assert!(replay_json["identity"]["producer"]["target"].is_string());
    assert_eq!(
        replay_json["identity"]["producer"]["runtime_sha256"]
            .as_str()
            .map(str::len),
        Some(64)
    );

    let replayed = test_tree.0.join("replayed");
    let replay_run = launch(
        {
            let mut command = stasis_command(&project);
            command.args([
                "record",
                "main.stasis",
                "--output",
                replayed.to_str().unwrap(),
                "--width",
                "640",
                "--height",
                "400",
                "--fps",
                "60",
                "--frames",
                "3",
                "--replay",
                replay_session.to_str().unwrap(),
            ]);
            command
        },
        "headless replay recording",
    );
    assert!(
        replay_run.status.success(),
        "headless replay recording failed: stdout={} stderr={}",
        String::from_utf8_lossy(&replay_run.stdout),
        String::from_utf8_lossy(&replay_run.stderr)
    );
    let replayed_files = recording_frames(&replayed);
    assert_eq!(replayed_files.len(), baseline_files.len());
    for (baseline, replayed) in baseline_files.iter().zip(&replayed_files) {
        assert_eq!(
            fs::read(baseline).expect("read baseline frame"),
            fs::read(replayed).expect("read replayed frame"),
            "replayed PNG must exactly match its recorded source frame"
        );
    }
    let baseline_first = image::open(&baseline_files[0])
        .expect("baseline first frame")
        .to_rgba8();
    assert_eq!(baseline_first.dimensions(), (640, 400));
    assert_eq!(baseline_first.get_pixel(0, 0).0, [0, 0, 0, 255]);
    assert_eq!(baseline_first.get_pixel(639, 399).0, [0, 0, 0, 255]);
    for (x, y) in parity_points {
        assert_eq!(
            baseline_first.get_pixel(x * 2, y * 2 + 20).0,
            visible_image.get_pixel(x, y).0,
            "letterbox parity mismatch at visible pixel ({x},{y})"
        );
    }
    let visible_background = visible_image.get_pixel(10, 10).0;
    let mut visible_text_pixels = 0;
    for x in 50..150 {
        for y in 120..155 {
            if visible_image.get_pixel(x, y).0 != visible_background {
                visible_text_pixels += 1;
            }
        }
    }
    let mut recorded_text_pixels = 0;
    for x in 100..300 {
        for y in 260..330 {
            if baseline_first.get_pixel(x, y).0 != [0, 0, 0, 255] {
                recorded_text_pixels += 1;
            }
        }
    }
    assert!(
        visible_text_pixels > 0,
        "visible cached text oracle has no glyph pixels"
    );
    assert!(
        recorded_text_pixels > 0,
        "recorded cached text oracle has no glyph pixels"
    );

    let scripted = test_tree.0.join("scripted");
    let scripted_run = launch(
        {
            let mut command = stasis_command(&project);
            command.args([
                "record",
                "main.stasis",
                "--output",
                scripted.to_str().unwrap(),
                "--width",
                "640",
                "--height",
                "400",
                "--fps",
                "60",
                "--frames",
                "3",
                "--input-script",
                "record_input.json",
            ]);
            command
        },
        "headless recording input script",
    );
    assert!(
        scripted_run.status.success(),
        "headless recording input script failed: stdout={} stderr={}",
        String::from_utf8_lossy(&scripted_run.stdout),
        String::from_utf8_lossy(&scripted_run.stderr)
    );
    let scripted_files = recording_frames(&scripted);
    assert_eq!(scripted_files.len(), 3);
    let scripted_first = image::open(&scripted_files[0])
        .expect("scripted first frame")
        .to_rgba8();
    let scripted_pixel = scripted_first.get_pixel(20, 40).0;
    assert_ne!(scripted_pixel, baseline_first.get_pixel(20, 40).0);
    assert!(
        scripted_pixel[0] > scripted_pixel[2],
        "input script should switch the known fixture pixel to red: {scripted_pixel:?}"
    );

    let scripted_again = test_tree.0.join("scripted-again");
    let rerun = launch(
        {
            let mut command = stasis_command(&project);
            command.args([
                "record",
                "main.stasis",
                "--output",
                scripted_again.to_str().unwrap(),
                "--width",
                "640",
                "--height",
                "400",
                "--fps",
                "60",
                "--frames",
                "3",
                "--input-script",
                "record_input.json",
            ]);
            command
        },
        "headless recording input repeat",
    );
    assert!(rerun.status.success(), "input repeat failed");
    assert_eq!(
        fs::read(&scripted_files[0]).expect("scripted frame bytes"),
        fs::read(&recording_frames(&scripted_again)[0]).expect("repeated frame bytes")
    );

    if let Some(ffmpeg_dir) = ffmpeg_directory(&root) {
        let mp4 = test_tree.0.join("recording.mp4");
        let mp4_run = launch(
            {
                let mut command = stasis_command(&project);
                add_ffmpeg_path(&mut command, &ffmpeg_dir);
                command.args([
                    "record",
                    "main.stasis",
                    "--output",
                    mp4.to_str().unwrap(),
                    "--width",
                    "640",
                    "--height",
                    "400",
                    "--fps",
                    "60",
                    "--frames",
                    "3",
                    "--replay",
                    replay_session.to_str().unwrap(),
                ]);
                command
            },
            "headless recording MP4",
        );
        assert!(mp4_run.status.success(), "MP4 recording failed");
        assert!(fs::metadata(&mp4).expect("MP4 artifact").len() > 0);
        let ffprobe = if ffmpeg_dir.as_os_str().is_empty() {
            PathBuf::from("ffprobe")
        } else {
            ffmpeg_dir.join("ffprobe.exe")
        };
        if Command::new(&ffprobe).arg("-version").output().is_ok() {
            let probe = Command::new(&ffprobe)
                .args([
                    "-v",
                    "error",
                    "-count_frames",
                    "-select_streams",
                    "v:0",
                    "-show_entries",
                    "stream=r_frame_rate,nb_read_frames",
                    "-of",
                    "default=noprint_wrappers=1:nokey=1",
                ])
                .arg(&mp4)
                .output()
                .expect("run ffprobe");
            assert!(probe.status.success(), "ffprobe failed");
            let probe_text = String::from_utf8_lossy(&probe.stdout);
            assert!(
                probe_text.contains("60/1"),
                "unexpected MP4 rate: {probe_text}"
            );
            assert!(
                probe_text.lines().any(|line| line.trim() == "3"),
                "unexpected MP4 frame count: {probe_text}"
            );
            let audio_probe = Command::new(&ffprobe)
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "a:0",
                    "-show_entries",
                    "stream=codec_name,sample_rate,channels",
                    "-of",
                    "default=noprint_wrappers=1:nokey=1",
                ])
                .arg(&mp4)
                .output()
                .expect("run audio ffprobe");
            assert!(audio_probe.status.success(), "audio ffprobe failed");
            let audio_text = String::from_utf8_lossy(&audio_probe.stdout);
            assert!(
                audio_text.contains("aac"),
                "unexpected audio codec: {audio_text}"
            );
            assert!(
                audio_text.contains("48000"),
                "unexpected audio rate: {audio_text}"
            );
            assert!(
                audio_text.lines().any(|line| line.trim() == "2"),
                "unexpected audio channels: {audio_text}"
            );
        }
    } else {
        eprintln!("ffmpeg unavailable; MP4 artifact validation skipped");
    }
}

#[test]
fn headless_compact_replay_round_trip_verifies_final_state_and_mp4() {
    let root = repository_root();
    let configured_runtime = std::env::var_os("STASIS_RUNTIME_DLL_PATH")
        .as_deref()
        .is_some_and(|path| Path::new(path).is_file());
    if !configured_runtime
        && !root
            .join("runtime/build/bin/Release/stasis_graphics.dll")
            .is_file()
    {
        eprintln!(
            "compact replay integration skipped: runtime/build/bin/Release/stasis_graphics.dll is unavailable"
        );
        return;
    }
    if let Err(error) = Command::new(env!("CARGO_BIN_EXE_stasis"))
        .arg("help")
        .output()
    {
        if error.raw_os_error() == Some(4551) {
            eprintln!(
                "compact replay integration skipped: Windows Application Control blocked the test CLI"
            );
            return;
        }
        panic!("probe stasis CLI for compact replay recording: {error}");
    }

    let fixture = root.join("samples/windows_launch_smoke");
    let test_tree = TestTree(temp_dir("compact_replay_mp4"));
    let project = test_tree.0.join("windows_launch_smoke");
    copy_tree(&fixture, &project);
    materialize_toolchain_stdlib(&project);

    let width = 320_u32;
    let height = 180_u32;
    let fps = 30_u32;
    let frame_count = 4_u64;
    let baseline = test_tree.0.join("baseline");
    let replay_session = test_tree.0.join("compact.replay.json");
    let baseline_run = launch(
        {
            let mut command = stasis_command(&project);
            command.args([
                "record",
                "main.stasis",
                "--output",
                baseline.to_str().unwrap(),
                "--width",
                &width.to_string(),
                "--height",
                &height.to_string(),
                "--fps",
                &fps.to_string(),
                "--frames",
                &frame_count.to_string(),
                "--record-replay",
                replay_session.to_str().unwrap(),
            ]);
            command
        },
        "compact replay baseline recording",
    );
    assert!(
        baseline_run.status.success(),
        "compact replay baseline recording failed: stdout={} stderr={}",
        String::from_utf8_lossy(&baseline_run.stdout),
        String::from_utf8_lossy(&baseline_run.stderr)
    );
    let baseline_files = recording_frames(&baseline);
    assert_eq!(baseline_files.len(), frame_count as usize);
    for frame in &baseline_files {
        assert_eq!(
            image::open(frame)
                .expect("open compact baseline frame")
                .dimensions(),
            (width, height)
        );
    }

    let replay_json: serde_json::Value =
        serde_json::from_slice(&fs::read(&replay_session).expect("read compact replay session"))
            .expect("parse compact replay session");
    assert_eq!(replay_json["schema_version"], 3);
    assert_eq!(replay_json["total_ticks"].as_u64(), Some(frame_count));
    assert_eq!(
        replay_json["final_state"]["tick"].as_u64(),
        Some(frame_count)
    );
    assert_eq!(
        replay_json["final_state"]["state_sha256"]
            .as_str()
            .map(str::len),
        Some(64)
    );
    assert!(replay_json["segments"]
        .as_array()
        .is_some_and(|segments| !segments.is_empty()));
    assert!(replay_json["identity"]["compatibility"]["observed_i32"].is_array());
    assert!(replay_json["identity"]["compatibility"]["observed_f32"].is_array());
    assert!(replay_json["identity"]["producer"]["target"].is_string());
    assert_eq!(
        replay_json["identity"]["producer"]["runtime_sha256"]
            .as_str()
            .map(str::len),
        Some(64)
    );

    let replayed = test_tree.0.join("replayed");
    let replay_run = launch(
        {
            let mut command = stasis_command(&project);
            command.args([
                "record",
                "main.stasis",
                "--output",
                replayed.to_str().unwrap(),
                "--width",
                &width.to_string(),
                "--height",
                &height.to_string(),
                "--fps",
                &fps.to_string(),
                "--frames",
                &frame_count.to_string(),
                "--replay",
                replay_session.to_str().unwrap(),
            ]);
            command
        },
        "compact replay playback",
    );
    let replay_log = format!(
        "{}\n{}",
        String::from_utf8_lossy(&replay_run.stdout),
        String::from_utf8_lossy(&replay_run.stderr)
    );
    assert!(
        replay_run.status.success(),
        "compact replay playback failed: {replay_log}"
    );
    assert!(
        !replay_log.contains("replay diverged"),
        "compact replay playback reported divergence: {replay_log}"
    );
    let replayed_files = recording_frames(&replayed);
    assert_eq!(replayed_files.len(), baseline_files.len());
    for (baseline_frame, replayed_frame) in baseline_files.iter().zip(&replayed_files) {
        assert_eq!(
            fs::read(baseline_frame).expect("read compact baseline PNG"),
            fs::read(replayed_frame).expect("read compact replay PNG"),
            "compact replay final verification must preserve every rendered frame"
        );
    }

    if let Some(ffmpeg_dir) = ffmpeg_directory(&root) {
        let mp4 = test_tree.0.join("replayed.mp4");
        let mp4_run = launch(
            {
                let mut command = stasis_command(&project);
                add_ffmpeg_path(&mut command, &ffmpeg_dir);
                command.args([
                    "record",
                    "main.stasis",
                    "--output",
                    mp4.to_str().unwrap(),
                    "--width",
                    &width.to_string(),
                    "--height",
                    &height.to_string(),
                    "--fps",
                    &fps.to_string(),
                    "--frames",
                    &frame_count.to_string(),
                    "--replay",
                    replay_session.to_str().unwrap(),
                ]);
                command
            },
            "compact replay MP4 playback",
        );
        assert!(
            mp4_run.status.success(),
            "compact replay MP4 playback failed: stdout={} stderr={}",
            String::from_utf8_lossy(&mp4_run.stdout),
            String::from_utf8_lossy(&mp4_run.stderr)
        );
        assert!(
            fs::metadata(&mp4)
                .expect("compact replay MP4 artifact")
                .len()
                > 0
        );

        let ffprobe = if ffmpeg_dir.as_os_str().is_empty() {
            PathBuf::from("ffprobe")
        } else {
            ffmpeg_dir.join("ffprobe.exe")
        };
        let probe = Command::new(&ffprobe)
            .args([
                "-v",
                "error",
                "-count_frames",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=width,height,r_frame_rate,nb_read_frames",
                "-of",
                "json",
            ])
            .arg(&mp4)
            .output()
            .expect("run compact replay MP4 ffprobe");
        assert!(
            probe.status.success(),
            "compact replay MP4 ffprobe failed: {}",
            String::from_utf8_lossy(&probe.stderr)
        );
        let probe_json: serde_json::Value =
            serde_json::from_slice(&probe.stdout).expect("parse compact replay MP4 ffprobe");
        let video = probe_json["streams"]
            .as_array()
            .and_then(|streams| streams.first())
            .expect("compact replay MP4 video stream");
        assert_eq!(video["width"].as_u64(), Some(u64::from(width)));
        assert_eq!(video["height"].as_u64(), Some(u64::from(height)));
        assert_eq!(video["r_frame_rate"].as_str(), Some("30/1"));
        let frame_count_from_probe = video["nb_read_frames"]
            .as_u64()
            .or_else(|| video["nb_read_frames"].as_str()?.parse().ok());
        assert_eq!(frame_count_from_probe, Some(frame_count));
    } else {
        eprintln!("ffmpeg unavailable; compact replay MP4 validation skipped");
    }
}

#[test]
fn packaged_native_replay_consumes_jit_recording_and_reports_final_divergence() {
    let root = repository_root();
    let runtime = std::env::var_os("STASIS_RUNTIME_DLL_PATH")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| {
            let path = root.join("runtime/build/bin/Release/stasis_graphics.dll");
            path.is_file().then_some(path)
        });
    let Some(runtime) = runtime else {
        eprintln!("native packaged replay skipped: graphics runtime is unavailable");
        return;
    };
    let test_tree = TestTree(temp_dir("packaged_native_replay"));
    let project = test_tree.0.join("windows_launch_smoke");
    copy_tree(&root.join("samples/windows_launch_smoke"), &project);
    for generated in ["build", "dist", "target", ".stasis_cache"] {
        fs::remove_dir_all(project.join(generated)).ok();
    }
    materialize_toolchain_stdlib(&project);

    let recording = test_tree.0.join("packaged.replay.json");
    let mut record = stasis_command(&project);
    record.env("STASIS_RUNTIME_DLL_PATH", &runtime).args([
        "record",
        "main.stasis",
        "--output",
        test_tree.0.join("baseline").to_str().unwrap(),
        "--width",
        "320",
        "--height",
        "180",
        "--fps",
        "30",
        "--frames",
        "4",
        "--record-replay",
        recording.to_str().unwrap(),
    ]);
    let recorded = launch(record, "JIT recording for native package");
    assert!(
        recorded.status.success(),
        "JIT recording failed: {}",
        String::from_utf8_lossy(&recorded.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(&recording).unwrap()).unwrap()
            ["schema_version"],
        3
    );

    let mut package = stasis_command(&project);
    package.args(["package", "--target", "desktop", "--development-build"]);
    let packaged = launch_with_timeout(package, "native replay package", Duration::from_secs(600));
    assert!(
        packaged.status.success(),
        "native package failed: {}",
        String::from_utf8_lossy(&packaged.stderr)
    );
    let exe = project.join("dist/windows_launch_smoke-desktop/windows_launch_smoke.exe");
    assert!(exe.is_file());

    let screenshot = test_tree.0.join("packaged-replay.png");
    let mut replay = Command::new(&exe);
    replay
        .current_dir(exe.parent().unwrap())
        .arg("--replay")
        .arg(&recording);
    configure_capture(&mut replay, &screenshot, false);
    let result = launch(replay, "native packaged replay");
    if app_control_blocked(&result) {
        eprintln!("native packaged replay skipped: Windows Application Control blocked package");
        return;
    }
    let output = format!(
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        result.status.success(),
        "native packaged replay failed: {output}"
    );
    assert!(
        output.contains("Stasis replay receipt: code=replay_complete")
            && output.contains("tick=4")
            && output.contains("verified=1 completed=1"),
        "native packaged replay omitted verified completion receipt: {output}"
    );
    assert!(screenshot.is_file(), "native replay did not render a frame");

    let corrupted = test_tree.0.join("diverged.replay.json");
    let mut document: serde_json::Value =
        serde_json::from_slice(&fs::read(&recording).unwrap()).expect("parse recorded replay");
    document["final_state"]["state_sha256"] = serde_json::Value::String("0".repeat(64));
    fs::write(&corrupted, serde_json::to_vec(&document).unwrap()).unwrap();
    let mut diverged = Command::new(&exe);
    diverged
        .current_dir(exe.parent().unwrap())
        .arg("--replay")
        .arg(&corrupted);
    let result = launch(diverged, "native packaged replay final divergence");
    let output = format!(
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        !result.status.success(),
        "native packaged divergence should fail: {output}"
    );
    assert!(
        output.contains("replay_diverged") && output.contains("tick=4"),
        "native packaged divergence omitted bounded final receipt: {output}"
    );
}

#[test]
fn recording_audio_asset_mp4_is_non_silent_repeatable_and_aligned() {
    let root = repository_root();
    let Some(ffmpeg_dir) = ffmpeg_directory(&root) else {
        eprintln!("audio recording integration skipped: FFmpeg is unavailable");
        return;
    };
    let runtime = std::env::var_os("STASIS_RUNTIME_DLL_PATH")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| {
            let path = root.join("runtime/build/bin/Release/stasis_graphics.dll");
            path.is_file().then_some(path)
        });
    let Some(runtime) = runtime else {
        eprintln!("audio recording integration skipped: graphics runtime is unavailable");
        return;
    };
    let fixture = root.join("samples/audio_asset_playback");
    let test_tree = TestTree(temp_dir("audio_recording"));
    let project = test_tree.0.join("audio_asset_playback");
    copy_tree(&fixture, &project);
    copy_tree(&root.join("src"), &project.join("vendor/stasis/src"));

    let record = |output: &Path, label: &str, fps: u32, frames: u64, before_tick: Option<&str>| {
        let mut command = stasis_command(&project);
        command.env("STASIS_RUNTIME_DLL_PATH", &runtime);
        add_ffmpeg_path(&mut command, &ffmpeg_dir);
        command
            .args([
                "record",
                "audio_asset_playback.stasis",
                "--output",
                output.to_str().unwrap(),
                "--width",
                "480",
                "--height",
                "270",
                "--fps",
            ])
            .arg(fps.to_string())
            .arg("--frames")
            .arg(frames.to_string());
        if let Some(before_tick) = before_tick {
            command.arg("--before-tick").arg(before_tick);
        }
        let completed = launch(command, label);
        assert!(
            completed.status.success(),
            "{label} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&completed.stdout),
            String::from_utf8_lossy(&completed.stderr)
        );
    };
    let first = test_tree.0.join("audio-first.mp4");
    let second = test_tree.0.join("audio-second.mp4");
    record(&first, "audio recording first", 60, 60, None);
    record(&second, "audio recording repeat", 60, 60, None);

    let ffprobe = if ffmpeg_dir.as_os_str().is_empty() {
        PathBuf::from("ffprobe")
    } else {
        ffmpeg_dir.join("ffprobe.exe")
    };
    let probe = |path: &Path, selector: &str, entries: &str| -> serde_json::Value {
        let output = Command::new(&ffprobe)
            .args([
                "-v",
                "error",
                "-count_frames",
                "-select_streams",
                selector,
                "-show_entries",
                entries,
                "-of",
                "json",
            ])
            .arg(path)
            .output()
            .expect("run ffprobe");
        assert!(
            output.status.success(),
            "ffprobe failed: {:?}",
            output.status
        );
        let payload: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("parse ffprobe JSON");
        payload["streams"]
            .as_array()
            .and_then(|streams| streams.first())
            .cloned()
            .expect("ffprobe stream")
    };
    let video = probe(
        &first,
        "v:0",
        "stream=codec_name,r_frame_rate,nb_read_frames,start_time,duration",
    );
    assert_eq!(video["codec_name"], "h264", "unexpected video stream");
    assert_eq!(video["r_frame_rate"], "60/1", "unexpected video rate");
    assert_eq!(video["nb_read_frames"], "60", "unexpected video count");
    assert_eq!(video["start_time"], "0.000000", "unexpected video start");
    let audio = probe(
        &first,
        "a:0",
        "stream=codec_name,sample_rate,channels,start_time,duration",
    );
    assert_eq!(audio["codec_name"], "aac", "unexpected audio stream");
    assert_eq!(audio["sample_rate"], "48000", "unexpected audio rate");
    assert_eq!(audio["channels"], 2, "unexpected audio channels");
    assert_eq!(audio["start_time"], "0.000000", "unexpected audio start");
    let video_duration = video["duration"]
        .as_str()
        .expect("video duration")
        .parse::<f64>()
        .expect("numeric video duration");
    let audio_duration = audio["duration"]
        .as_str()
        .expect("audio duration")
        .parse::<f64>()
        .expect("numeric audio duration");
    assert!(
        (video_duration - 1.0).abs() < 0.02,
        "video duration {video_duration}"
    );
    assert!(
        (audio_duration - video_duration).abs() <= 1024.0 / 48_000.0,
        "A/V duration mismatch: {audio_duration} vs {video_duration}"
    );

    let decode = |path: &Path| {
        let output = Command::new(if ffmpeg_dir.as_os_str().is_empty() {
            PathBuf::from("ffmpeg")
        } else {
            ffmpeg_dir.join("ffmpeg.exe")
        })
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-f", "s16le", "-acodec", "pcm_s16le", "-"])
        .output()
        .expect("decode audio");
        assert!(output.status.success(), "audio decode failed");
        output.stdout
    };
    let first_pcm = decode(&first);
    let second_pcm = decode(&second);
    assert!(
        !first_pcm.is_empty()
            && first_pcm
                .chunks_exact(2)
                .any(|sample| i16::from_le_bytes([sample[0], sample[1]]) != 0)
    );
    assert_eq!(first_pcm, second_pcm, "recorded PCM must be repeatable");

    let mp3_first = test_tree.0.join("audio-first.mp3");
    let mp3_second = test_tree.0.join("audio-second.mp3");
    let source_path = project.join("audio_asset_playback.stasis");
    let source = fs::read_to_string(&source_path).expect("read audio hook fixture");
    fs::write(
        &source_path,
        format!(
            "{source}\nfunction recording_demo(frame: i32): i32 {{\n    if (frame == 0) {{\n        effect.play_once(0.25, 0.0);\n    }}\n    if (frame == 20) {{\n        music_voice.set_volume_pan(0.05, 0.0);\n    }}\n    if (frame == 40) {{\n        music_voice.set_volume_pan(0.18, 0.0);\n    }}\n    return 0;\n}}\n"
        ),
    )
    .expect("write audio hook fixture");
    record(
        &mp3_first,
        "hooked audio-only recording first",
        59,
        60,
        Some("recording_demo"),
    );
    record(
        &mp3_second,
        "hooked audio-only recording repeat",
        59,
        60,
        Some("recording_demo"),
    );
    let mp3_audio = probe(
        &mp3_first,
        "a:0",
        "stream=codec_name,sample_rate,channels,start_time,duration",
    );
    assert_eq!(mp3_audio["codec_name"], "mp3", "unexpected MP3 codec");
    assert_eq!(mp3_audio["sample_rate"], "48000", "unexpected MP3 rate");
    assert_eq!(mp3_audio["channels"], 2, "unexpected MP3 channels");
    let mp3_start = mp3_audio["start_time"]
        .as_str()
        .expect("MP3 start time")
        .parse::<f64>()
        .expect("numeric MP3 start time");
    let mp3_duration = mp3_audio["duration"]
        .as_str()
        .expect("MP3 duration")
        .parse::<f64>()
        .expect("numeric MP3 duration");
    let mp3_pcm = decode(&mp3_first);
    let mp3_pcm_repeat = decode(&mp3_second);
    let expected_mp3_samples = 60_u64 * 48_000 / 59;
    let expected_mp3_duration = expected_mp3_samples as f64 / 48_000.0;
    let mp3_frame_duration = 1152.0 / 48_000.0;
    assert!(
        (0.0..=mp3_frame_duration).contains(&mp3_start),
        "MP3 encoder delay start {mp3_start} exceeds one MPEG audio frame"
    );
    assert!(
        mp3_duration >= expected_mp3_duration
            && mp3_duration - expected_mp3_duration <= 2.0 * mp3_frame_duration,
        "MP3 container duration {mp3_duration} does not account for bounded encoder delay/padding around {expected_mp3_duration}"
    );
    assert_eq!(
        mp3_pcm.len(),
        usize::try_from(expected_mp3_samples * 4).expect("MP3 PCM byte count"),
        "gapless MP3 decode must trim encoder delay/padding to the cumulative sample schedule"
    );
    assert!(
        mp3_pcm
            .chunks_exact(2)
            .any(|sample| i16::from_le_bytes([sample[0], sample[1]]) != 0),
        "audio-only MP3 is silent"
    );
    assert_eq!(mp3_pcm, mp3_pcm_repeat, "audio-only MP3 must be repeatable");
}

#[test]
fn record_recompiles_changed_imports_across_fresh_cli_processes() {
    let root = repository_root();
    let runtime = std::env::var_os("STASIS_RUNTIME_DLL_PATH")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| {
            let path = root.join("runtime/build/bin/Release/stasis_graphics.dll");
            path.is_file().then_some(path)
        });
    let Some(runtime) = runtime else {
        eprintln!("imported-source recording integration skipped: graphics runtime is unavailable");
        return;
    };
    let cli = std::env::var_os("STASIS_RECORD_TEST_CLI")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_stasis")));
    if let Err(error) = Command::new(&cli).arg("help").output() {
        if error.raw_os_error() == Some(4551) {
            eprintln!(
                "imported-source recording integration skipped: Windows Application Control blocked the test CLI"
            );
            return;
        }
        panic!("probe stasis CLI for imported-source recording: {error}");
    }

    let fixture = root.join("samples/windows_launch_smoke");
    let test_tree = TestTree(temp_dir("record_import_invalidation"));
    let project = test_tree.0.join("windows_launch_smoke");
    copy_tree(&fixture, &project);
    materialize_toolchain_stdlib(&project);

    let entry = project.join("main.stasis");
    let entry_source = r#"
import "src/render.stasis";

function main(): i32 { return 0; }
function tick(): i32 { return 0; }
function render(): i32 {
    render_scene();
    return 0;
}
function on_code_swap(): void { return; }
"#;
    fs::create_dir_all(project.join("src")).expect("create source graph directory");
    fs::write(&entry, entry_source).expect("write recording entry fixture");

    let render = project.join("src/render.stasis");
    let initial_render_source = r#"
import "/.stasis_cache/toolchain/src/stdlib/graphics.stasis";
import "palette.stasis";

function render_scene(): i32 {
    clear(palette_red(), palette_green(), palette_blue(), 1.0);
    return 0;
}
"#;
    fs::write(&render, initial_render_source).expect("write imported renderer fixture");
    let palette = project.join("src/palette.stasis");
    fs::write(
        &palette,
        "function palette_red(): f32 { return 0.05; }\n\
         function palette_green(): f32 { return 0.07; }\n\
         function palette_blue(): f32 { return 0.80; }\n",
    )
    .expect("write transitive palette fixture");
    let entry_before = fs::read(&entry).expect("snapshot entry source");
    let evidence_directory =
        std::env::var_os("STASIS_RECORD_IMPORT_EVIDENCE_DIR").map(PathBuf::from);

    let record_frame = |name: &str| {
        // Each record command is a separate child CLI process by design.
        let output = test_tree.0.join(name);
        let replay = test_tree.0.join(format!("{name}.replay.json"));
        let mut command = Command::new(&cli);
        command
            .current_dir(&project)
            .env("STASIS_RUNTIME_DLL_PATH", &runtime)
            .args([
                "record",
                "main.stasis",
                "--output",
                output.to_str().expect("record output path"),
                "--width",
                "320",
                "--height",
                "180",
                "--fps",
                "60",
                "--frames",
                "1",
                "--record-replay",
            ])
            .arg(replay.to_str().expect("record replay path"));
        let completed = launch(command, &format!("import invalidation record {name}"));
        assert!(
            completed.status.success(),
            "recording {name} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&completed.stdout),
            String::from_utf8_lossy(&completed.stderr)
        );
        let frames = recording_frames(&output);
        assert_eq!(frames.len(), 1, "recording {name} frame count");
        if let Some(evidence_directory) = evidence_directory.as_ref() {
            fs::create_dir_all(evidence_directory).expect("create recording evidence directory");
            fs::copy(&frames[0], evidence_directory.join(format!("{name}.png")))
                .expect("preserve recording evidence PNG");
        }
        let replay: serde_json::Value =
            serde_json::from_slice(&fs::read(&replay).expect("read recording replay identity"))
                .expect("parse recording replay identity");
        let identity = &replay["identity"];
        let source_hash = identity["compatibility"]["source_sha256"]
            .as_str()
            .or_else(|| identity["source_sha256"].as_str())
            .unwrap_or_else(|| panic!("recording {name} omitted source identity: {replay}"))
            .to_string();
        assert_eq!(source_hash.len(), 64, "recording {name} source SHA-256");
        let pixel = image::open(&frames[0])
            .unwrap_or_else(|error| panic!("decode recording {name}: {error}"))
            .to_rgba8()
            .get_pixel(160, 90)
            .0;
        (pixel, source_hash)
    };

    let (baseline, baseline_source_hash) = record_frame("baseline");
    assert!(
        baseline[2] > baseline[0].saturating_add(60),
        "baseline did not render the palette's blue from the full import graph: {baseline:?}"
    );

    let changed_render_source = initial_render_source.replace(
        "clear(palette_red(), palette_green(), palette_blue(), 1.0);",
        "clear(palette_blue(), palette_green(), palette_red(), 1.0);",
    );
    fs::write(&render, changed_render_source).expect("change direct imported renderer");
    let (changed_render, changed_render_source_hash) = record_frame("changed-render");
    assert!(
        changed_render[0] > changed_render[2].saturating_add(60),
        "new CLI process reused the old compiled renderer after src/render.stasis changed: {changed_render:?}"
    );
    assert_ne!(
        baseline_source_hash, changed_render_source_hash,
        "recording identity must include the changed direct import"
    );

    fs::write(
        &palette,
        "function palette_red(): f32 { return 0.05; }\n\
         function palette_green(): f32 { return 1.0; }\n\
         function palette_blue(): f32 { return 0.80; }\n",
    )
    .expect("change transitive imported palette");
    let (changed_transitive_import, changed_transitive_source_hash) =
        record_frame("changed-transitive-palette");
    assert!(
        changed_transitive_import[1] > changed_transitive_import[0].saturating_add(10),
        "new CLI process did not compile the changed transitive palette: {changed_transitive_import:?}"
    );
    assert_ne!(
        changed_render_source_hash, changed_transitive_source_hash,
        "recording identity must include the changed transitive import"
    );
    assert_eq!(
        fs::read(&entry).expect("entry source after import changes"),
        entry_before,
        "recording imported-source changes must not touch the entry file"
    );
}

#[test]
fn recording_imported_network_client_is_offline_repeatable_and_non_mutating() {
    let root = repository_root();
    let runtime = std::env::var_os("STASIS_RUNTIME_DLL_PATH")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| {
            let path = root.join("runtime/build/bin/Release/stasis_graphics.dll");
            path.is_file().then_some(path)
        });
    let Some(runtime) = runtime else {
        eprintln!("network-client recording integration skipped: graphics runtime is unavailable");
        return;
    };
    if let Err(error) = Command::new(env!("CARGO_BIN_EXE_stasis"))
        .arg("help")
        .output()
    {
        if error.raw_os_error() == Some(4551) {
            eprintln!(
                "network-client recording integration skipped: Windows Application Control blocked the test CLI"
            );
            return;
        }
        panic!("probe stasis CLI for network-client recording: {error}");
    }

    let fixture = root.join("samples/windows_launch_smoke");
    let test_tree = TestTree(temp_dir("network_client_recording"));
    let project = test_tree.0.join("windows_launch_smoke");
    copy_tree(&fixture, &project);
    materialize_toolchain_stdlib(&project);

    let vendor_file = project.join("vendor/stasis/stdlib/network_client.stasis");
    fs::create_dir_all(vendor_file.parent().expect("vendor stdlib parent"))
        .expect("create vendor stdlib directory");
    let network_client = root.join("src/stdlib/network_client.stasis");
    fs::copy(&network_client, &vendor_file).expect("copy network client stdlib");
    let source_file = project.join("main.stasis");
    let graphics_import = "import \".stasis_cache/toolchain/src/stdlib/graphics.stasis\";";
    let source = fs::read_to_string(&source_file)
        .expect("read network-client recording fixture")
        .replace("\r\n", "\n");
    assert!(
        source.contains(graphics_import),
        "network-client fixture is missing the public graphics import anchor"
    );
    let source = source.replacen(
        graphics_import,
        &format!(
            "{graphics_import}\nimport \"/vendor/stasis/stdlib/network_client.stasis\";\nglobal network_probe: u8[4];"
        ),
        1,
    )
        + r#"

function before_record(frame: i32): i32 {
    if (frame < 0) { return 90; }
    if (network_client_supported() != 0) { return 91; }
    if (network_client_connect() != -4) { return 92; }
    if (network_client_status() != -4) { return 93; }
    if (network_client_poll(network_probe) != -4) { return 94; }
    if (network_client_send(network_probe, 4) != -4) { return 95; }
    if (network_client_resume_seat() != -1) { return 96; }
    if (network_client_last_sequence() != 0) { return 97; }
    if (network_client_checkpoint(-1, 0) != -4) { return 98; }
    return 0;
}
"#;
    assert!(
        source.contains("import \"/vendor/stasis/stdlib/network_client.stasis\";")
            && source.contains("function before_record(frame: i32): i32"),
        "network-client recording fixture injection did not match"
    );
    fs::write(&source_file, source).expect("write network-client recording fixture");

    let source_before = fs::read(&source_file).expect("snapshot consumer source");
    let vendor_before = fs::read(&vendor_file).expect("snapshot vendored network client");

    for (width, height) in [(1280_u32, 720_u32), (844_u32, 390_u32)] {
        let first = test_tree
            .0
            .join(format!("network-record-{width}x{height}-first"));
        let second = test_tree
            .0
            .join(format!("network-record-{width}x{height}-second"));
        for (output, label) in [(&first, "first"), (&second, "repeat")] {
            let mut command = stasis_command(&project);
            command.env("STASIS_RUNTIME_DLL_PATH", &runtime);
            command.args([
                "record",
                "main.stasis",
                "--output",
                output.to_str().expect("record output path"),
                "--width",
                &width.to_string(),
                "--height",
                &height.to_string(),
                "--fps",
                "60",
                "--frames",
                "1",
                "--before-tick",
                "before_record",
            ]);
            let completed = launch(
                command,
                &format!("network-client recording {width}x{height} {label}"),
            );
            assert!(
                completed.status.success(),
                "network-client recording {width}x{height} {label} failed: stdout={} stderr={}",
                String::from_utf8_lossy(&completed.stdout),
                String::from_utf8_lossy(&completed.stderr)
            );
            let frames = recording_frames(output);
            assert_eq!(frames.len(), 1, "network-client recording frame count");
            let frame = image::open(&frames[0])
                .expect("network-client recording PNG")
                .to_rgba8();
            assert_eq!(frame.dimensions(), (width, height));
            let visible_pixels = frame
                .pixels()
                .filter(|pixel| pixel.0 != [0, 0, 0, 255])
                .count();
            assert!(
                visible_pixels > 100,
                "network-client recording {width}x{height} did not render visible pixels: {visible_pixels}"
            );
        }
        assert_eq!(
            fs::read(&first.join("frame-000001.png")).expect("first network frame"),
            fs::read(&second.join("frame-000001.png")).expect("repeat network frame"),
            "network-client recording {width}x{height} must be byte-repeatable"
        );
    }

    assert_eq!(
        fs::read(&source_file).expect("consumer source after record"),
        source_before
    );
    assert_eq!(
        fs::read(&vendor_file).expect("vendored network client after record"),
        vendor_before
    );
}

#[test]
fn recording_before_tick_hook_observes_input_and_failure_publishes_nothing() {
    let root = repository_root();
    let runtime = std::env::var_os("STASIS_RUNTIME_DLL_PATH")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| {
            let path = root.join("runtime/build/bin/Release/stasis_graphics.dll");
            path.is_file().then_some(path)
        });
    let Some(runtime) = runtime else {
        eprintln!("before-tick integration skipped: graphics runtime is unavailable");
        return;
    };
    let fixture = root.join("samples/windows_launch_smoke");
    let test_tree = TestTree(temp_dir("before_tick_hook"));
    let project = test_tree.0.join("windows_launch_smoke");
    copy_tree(&fixture, &project);
    materialize_toolchain_stdlib(&project);
    let source_path = project.join("main.stasis");
    let source = fs::read_to_string(&source_path)
        .expect("read hook fixture")
        .replace("\r\n", "\n");
    let source = source
        .replace(
            "global ticks: i32;",
            "global ticks: i32;\nglobal hook_frame: i32;\nglobal hook_input: i32;",
        )
        .replace(
            "function tick(): i32 {\n    ticks += 1;\n    return 0;\n}",
            "function before_record(frame: i32): i32 {\n    hook_frame = frame;\n    hook_input = host_i32[545];\n    return 0;\n}\n\nfunction tick(): i32 {\n    if (hook_frame != ticks) {\n        return 51;\n    }\n    if (ticks == 0 && hook_input == 0) {\n        return 52;\n    }\n    ticks += 1;\n    return 0;\n}",
        );
    assert!(
        source.contains("function before_record(frame: i32): i32"),
        "before-tick hook injection did not match the fixture"
    );
    fs::write(&source_path, source).expect("write hook fixture");

    let output = test_tree.0.join("hooked");
    let mut hooked = stasis_command(&project);
    hooked.env("STASIS_RUNTIME_DLL_PATH", &runtime);
    hooked.args([
        "record",
        "main.stasis",
        "--output",
        output.to_str().unwrap(),
        "--width",
        "640",
        "--height",
        "400",
        "--fps",
        "60",
        "--frames",
        "3",
        "--input-script",
        "record_input.json",
        "--before-tick",
        "before_record",
    ]);
    let hooked = launch(hooked, "before-tick hook recording");
    assert!(
        hooked.status.success(),
        "hook recording failed: stdout={} stderr={}",
        String::from_utf8_lossy(&hooked.stdout),
        String::from_utf8_lossy(&hooked.stderr)
    );
    assert_eq!(recording_frames(&output).len(), 3);

    let failed_source = fs::read_to_string(&source_path)
        .expect("read successful hook fixture")
        .replace(
            "    return 0;\n}\n\nfunction tick(): i32 {",
            "    return 9;\n}\n\nfunction tick(): i32 {",
        );
    fs::write(&source_path, failed_source).expect("write failing hook fixture");
    let failed_output = test_tree.0.join("hook-failure");
    let mut failed = stasis_command(&project);
    failed.env("STASIS_RUNTIME_DLL_PATH", &runtime);
    failed.args([
        "record",
        "main.stasis",
        "--output",
        failed_output.to_str().unwrap(),
        "--width",
        "640",
        "--height",
        "400",
        "--fps",
        "60",
        "--frames",
        "3",
        "--before-tick",
        "before_record",
    ]);
    let failed = launch(failed, "failing before-tick hook recording");
    assert!(
        !failed.status.success(),
        "failing hook unexpectedly succeeded"
    );
    let failure_log = format!(
        "{}\n{}",
        String::from_utf8_lossy(&failed.stdout),
        String::from_utf8_lossy(&failed.stderr)
    );
    assert!(
        failure_log.contains("before_record"),
        "missing hook in failure: {failure_log}"
    );
    assert!(
        failure_log.contains("frame 0"),
        "missing frame in failure: {failure_log}"
    );
    assert!(!failed_output.exists(), "hook failure published an output");
    assert!(
        fs::read_dir(&test_tree.0)
            .expect("inspect hook staging parent")
            .all(|entry| !entry
                .expect("read hook staging entry")
                .file_name()
                .to_string_lossy()
                .starts_with(".stasis-recording-")),
        "hook failure left a recording staging directory"
    );
}

fn recording_frames(directory: &Path) -> Vec<PathBuf> {
    let mut frames = fs::read_dir(directory)
        .expect("recording output directory")
        .map(|entry| entry.expect("recording output entry").path())
        .collect::<Vec<_>>();
    frames.sort();
    assert!(frames
        .iter()
        .all(|path| path.extension().and_then(|value| value.to_str()) == Some("png")));
    frames
}

#[test]
fn maximized_portrait_preserves_canvas_in_jit_and_release() {
    let root = repository_root();
    let fixture = root.join("samples/maximized_portrait");
    let test_tree = TestTree(temp_dir("maximized_portrait"));
    let project = test_tree.0.join("maximized_portrait");
    copy_tree(&fixture, &project);
    copy_tree(&root.join("src"), &project.join("vendor/stasis/src"));

    let jit_screenshot = test_tree.0.join("jit-maximized.png");
    let jit = launch(
        {
            let mut command = stasis_command(&project);
            command.args([
                "play",
                "main.stasis",
                "--ticks",
                "6",
                "--screenshot-frame",
                "6",
                "--screenshot",
                jit_screenshot.to_str().unwrap(),
                "--exit-after-screenshot",
            ]);
            command
        },
        "maximized portrait JIT",
    );
    assert_maximized_portrait("maximized portrait JIT", jit, &jit_screenshot);

    let release = launch_release_build({
        let mut command = stasis_command(&project);
        command.args(["build", "--mode", "release"]);
        command
    });
    assert!(
        release.status.success(),
        "maximized portrait release build failed: {}",
        String::from_utf8_lossy(&release.stderr)
    );
    let release_screenshot = test_tree.0.join("release-maximized.png");
    let mut release_command = Command::new(project.join("build/maximized_portrait.exe"));
    release_command.current_dir(&project);
    configure_capture(&mut release_command, &release_screenshot, true);
    release_command.env("STASIS_SCREENSHOT_FRAME", "6");
    let release_run = launch(release_command, "maximized portrait release");
    if app_control_blocked(&release_run) {
        eprintln!("maximized portrait release executable was blocked by Windows Application Control (error 4551)");
    } else {
        assert_maximized_portrait(
            "maximized portrait release",
            release_run,
            &release_screenshot,
        );
    }
}

#[test]
fn release_audio_sample_loads_compressed_music_and_starts_playback() {
    let root = repository_root();
    let fixture = root.join("samples/audio_asset_playback");
    let test_tree = TestTree(temp_dir("audio_asset_playback"));
    let project = test_tree.0.join("audio_asset_playback");
    copy_tree(&fixture, &project);
    copy_tree(&root.join("src"), &project.join("vendor/stasis/src"));

    let release = launch_release_build({
        let mut command = stasis_command(&project);
        command
            .env(
                "STASIS_RUNTIME_DLL_PATH",
                root.join("runtime/build/bin/stasis_graphics.dll"),
            )
            .env(
                "STASIS_RUNTIME_RUNNER_PATH",
                root.join("runtime/build/bin/Debug/stasis_runner.exe"),
            );
        command.args(["build", "--mode", "release"]);
        command
    });
    assert!(
        release.status.success(),
        "audio release build failed: {}",
        String::from_utf8_lossy(&release.stderr)
    );

    let screenshot = test_tree.0.join("audio-release.png");
    let mut release_command = Command::new(project.join("build/audio_asset_playback.exe"));
    release_command
        .current_dir(&project)
        .env("SDL_AUDIO_DRIVER", "dummy");
    configure_capture(&mut release_command, &screenshot, true);
    let completed = launch(release_command, "audio release executable");
    let stdout = String::from_utf8_lossy(&completed.stdout);
    let stderr = String::from_utf8_lossy(&completed.stderr);
    assert!(
        completed.status.success(),
        "audio release executable failed with {:?}\nstdout={stdout}\nstderr={stderr}",
        completed.status.code()
    );
    assert!(
        screenshot.is_file(),
        "audio release executable did not submit its frame"
    );
    assert_eq!(
        image::open(&screenshot)
            .expect("open audio screenshot")
            .dimensions(),
        (480, 270)
    );
}
