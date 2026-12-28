use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);

#[test]
fn native_release_executes_explicit_same_name_call_without_swap_hook() {
    let project = temp_dir("release_swap_call");
    fs::create_dir_all(project.join("src")).unwrap();
    fs::write(project.join("stasis.json"), r#"{"manifest_version":1,"name":"release_swap_call","entry":"src/main.stasis","tests":"tests","output":"build"}"#).unwrap();
    fs::write(project.join("src/main.stasis"), "function on_code_swap(value: i32): i32 { return value + 1; } function on_code_swap(): void { print_i32(654); } function main(): i32 { return on_code_swap(6); }").unwrap();
    let result = stasis(&["build", "--mode", "release", "--json"], &project);
    assert!(
        result.status.success(),
        "{} {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let receipt: Value = serde_json::from_slice(&result.stdout).unwrap();
    let executable = receipt["result"]["output"].as_str().unwrap();
    let run = Command::new(executable)
        .current_dir(&project)
        .output()
        .expect("run final native executable");
    assert_eq!(
        run.status.code(),
        Some(7),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(
        run.stdout.is_empty(),
        "release invoked the unused reload callback"
    );
    fs::remove_dir_all(project).unwrap();
}

#[test]
fn retired_ai_commands_fail_before_runtime_dispatch() {
    let project = temp_dir("retired_commands");
    fs::create_dir_all(&project).unwrap();
    for command in ["ai", "editor", "tui", "gauntlet"] {
        for suffix in [vec![], vec!["--help"], vec!["--ticks", "1"]] {
            let mut args = vec![command];
            args.extend(suffix);
            let output = stasis(&args, &project);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
            assert!(
                stderr.contains("unrecognized subcommand"),
                "{args:?}: {stderr}"
            );
            assert!(stderr.contains(command), "{args:?}: {stderr}");
            assert!(
                output.stdout.is_empty(),
                "retired command started runtime output"
            );
        }
    }
    assert_eq!(fs::read_dir(&project).unwrap().count(), 0);
    fs::remove_dir_all(project).unwrap();
}

fn temp_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "stasis_cli_integration_{name}_{}_{}",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::SeqCst)
    ))
}

fn crlf(source: &str) -> String {
    source.replace('\n', "\r\n")
}

fn stasis(args: &[&str], cwd: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_stasis"))
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run stasis CLI")
}

fn stasis_with_stdin(args: &[&str], cwd: &Path, input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_stasis"))
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start stasis CLI");
    child
        .stdin
        .take()
        .expect("stasis stdin")
        .write_all(input.as_bytes())
        .expect("write stasis stdin");
    child.wait_with_output().expect("wait for stasis CLI")
}

fn git(args: &[&str], cwd: &Path) -> Output {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run git")
}

fn git_with_stasis_on_path(args: &[&str], cwd: &Path) -> Output {
    let stasis_executable = Path::new(env!("CARGO_BIN_EXE_stasis"));
    let stasis_directory = stasis_executable.parent().expect("stasis binary directory");
    let path = std::env::join_paths(
        std::iter::once(stasis_directory.to_path_buf()).chain(
            std::env::var_os("PATH")
                .as_deref()
                .map(std::env::split_paths)
                .into_iter()
                .flatten(),
        ),
    )
    .expect("compose test PATH");
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("PATH", path)
        .output()
        .expect("run git with stasis on PATH")
}

fn json_stdout(output: &Output) -> Value {
    assert!(
        output.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("single JSON stdout object")
}

fn json_stderr(output: &Output) -> Value {
    assert!(
        output.stdout.is_empty(),
        "stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    serde_json::from_slice(&output.stderr).expect("single JSON stderr object")
}

fn assert_test_timing_fields(result: &Value) {
    let phases = [
        "timing_discovery_us",
        "timing_prepare_us",
        "timing_compile_us",
        "timing_execute_us",
    ];
    let phase_total = phases.iter().fold(0u64, |total, field| {
        total.saturating_add(
            result[field]
                .as_u64()
                .unwrap_or_else(|| panic!("missing numeric {field}: {result}")),
        )
    });
    let total = result["timing_total_us"]
        .as_u64()
        .expect("numeric timing_total_us");
    assert!(total > 0, "test runner total timing must be positive");
    assert!(
        phase_total <= total,
        "measured phases exceed runner total: phases={phase_total} total={total}"
    );
}

fn assert_text_test_timings(output: &str) {
    let line = output
        .lines()
        .find(|line| line.starts_with("timings: "))
        .expect("human test output includes its timing line");
    let fields = line
        .strip_prefix("timings: ")
        .expect("timing line prefix")
        .split_whitespace()
        .collect::<Vec<_>>();
    assert_eq!(fields.len(), 5, "timing fields: {line}");
    for (field, label) in fields
        .iter()
        .zip(["discovery", "prepare", "compile", "execute", "total"])
    {
        let prefix = format!("{label}=");
        let value = field
            .strip_prefix(prefix.as_str())
            .and_then(|value| value.strip_suffix("ms"))
            .unwrap_or_else(|| panic!("missing {label} millisecond timing in {line}"));
        let (whole, fractional) = value
            .split_once('.')
            .unwrap_or_else(|| panic!("timing has no decimal point: {field}"));
        assert!(!whole.is_empty() && whole.bytes().all(|byte| byte.is_ascii_digit()));
        assert_eq!(fractional.len(), 3, "timing needs three decimals: {field}");
        assert!(fractional.bytes().all(|byte| byte.is_ascii_digit()));
    }
}

fn copy_tree(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).expect("create copied tree directory");
    for entry in fs::read_dir(source).expect("read copied tree directory") {
        let entry = entry.expect("read copied tree entry");
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        if source_path.is_dir() {
            copy_tree(&source_path, &destination_path);
        } else {
            fs::copy(&source_path, &destination_path).expect("copy tree file");
        }
    }
}

#[test]
fn help_explains_how_to_build_each_supported_target() {
    let output = stasis(&["help"], Path::new(env!("CARGO_MANIFEST_DIR")));
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let help = String::from_utf8(output.stdout).expect("UTF-8 help output");

    for expected in [
        "Build targets:",
        "Windows, Linux, or macOS (current host)",
        "stasis build --mode release",
        "stasis package --target desktop",
        "stasis package --target web",
        "stasis package-mobile --target android-arm64",
        "stasis package-mobile --target android-x86_64 --development-build",
        "stasis package-mobile --target ios-arm64",
        "stasis package-mobile --target ios-simulator-arm64 --development-build",
        "prepare",
        "Mobile commands create Gradle or Xcode projects",
    ] {
        assert!(help.contains(expected), "missing help text: {expected}");
    }
}

#[test]
fn build_confirmation_reports_elapsed_time() {
    let project = temp_dir("build_elapsed");
    fs::create_dir_all(project.join("src")).expect("source directory");
    fs::write(
        project.join("stasis.json"),
        r#"{"manifest_version":1,"name":"build_elapsed","entry":"src/main.stasis","tests":"tests","output":"build"}"#,
    )
    .expect("workspace manifest");
    fs::write(
        project.join("src/main.stasis"),
        "function main(): i32 { return 0; }\n",
    )
    .expect("entry source");

    let output = stasis(&["build", "--mode", "dev"], &project);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 build output");
    let confirmation = stdout.lines().last().expect("elapsed confirmation");
    assert!(confirmation.starts_with("Completed in "), "{stdout}");
    assert!(confirmation.ends_with('.'), "{stdout}");

    let json_output = stasis(&["--json", "build", "--mode", "dev"], &project);
    let json = json_stdout(&json_output);
    assert_eq!(json["command"], "build");
    assert!(json["result"].get("elapsed_ms").is_none());

    fs::remove_dir_all(project).ok();
}

#[test]
fn check_reports_structured_asset_diagnostics_and_build_is_atomic() {
    let project = temp_dir("asset_validation");
    fs::create_dir_all(project.join("src")).expect("source directory");
    fs::create_dir_all(project.join("assets/fonts")).expect("asset directory");
    fs::write(
        project.join("stasis.json"),
        r#"{"manifest_version":1,"name":"asset_validation","entry":"src/main.stasis","tests":"tests","output":"build"}"#,
    )
    .expect("workspace manifest");
    fs::write(project.join("assets/fonts/ui.ttf"), b"font").expect("font asset");
    fs::write(
        project.join("src/main.stasis"),
        concat!(
            "function @asset_path(path) request_font(path: string, size: i32): i32 { return 1; }\n",
            "function main(): i32 { return request_font(\"../assets/fonts/UI.ttf\", 16); }\n"
        ),
    )
    .expect("entry source");

    let checked = stasis(&["--json", "check"], &project);
    assert_eq!(checked.status.code(), Some(1));
    let error = json_stderr(&checked);
    assert_eq!(error["code"], "asset_validation_failed");
    assert_eq!(error["diagnostics"][0]["code"], "asset_path_case_mismatch");
    assert_eq!(error["diagnostics"][0]["api"], "request_font");
    assert_eq!(
        error["diagnostics"][0]["logical_path"],
        "../assets/fonts/UI.ttf"
    );
    assert!(error["diagnostics"][0]["start"].as_u64().is_some());
    assert!(error["diagnostics"][0]["attempted_paths"]
        .as_array()
        .is_some_and(|paths| paths.len() == 2));

    let built = stasis(&["--json", "build", "--mode", "dev"], &project);
    assert_eq!(built.status.code(), Some(1));
    assert!(!project.join("build/dev-build.json").exists());

    fs::write(
        project.join("src/main.stasis"),
        concat!(
            "function @asset_path(path) request_font(path: string, size: i32): i32 { return 1; }\n",
            "function main(): i32 { return request_font(\"../assets/fonts/ui.ttf\", 16); }\n"
        ),
    )
    .expect("corrected entry source");
    let checked = stasis(&["--json", "check"], &project);
    assert_eq!(checked.status.code(), Some(0));
    assert_eq!(json_stdout(&checked)["result"]["name"], "asset_validation");

    fs::write(
        project.join("src/main.stasis"),
        concat!(
            "function @asset_path(path) request_font(path: string, size: i32): i32 { return 1; }\n",
            "const FONT_PATH: string = \"../assets/fonts/ui.ttf\";\n",
            "function choose_font(FONT_PATH: string): i32 { return request_font(FONT_PATH, 16); }\n",
            "function main(): i32 { return choose_font(\"../assets/fonts/ui.ttf\"); }\n"
        ),
    )
    .expect("shadowed asset source");
    let checked = stasis(&["--json", "check"], &project);
    assert_eq!(checked.status.code(), Some(1));
    let error = json_stderr(&checked);
    assert_eq!(error["code"], "asset_validation_failed");
    assert_eq!(
        error["diagnostics"][0]["code"],
        "asset_dynamic_path_undeclared"
    );
    assert_eq!(error["diagnostics"][0]["logical_path"], Value::Null);

    fs::create_dir_all(project.join("tests")).expect("test directory");
    fs::write(
        project.join("tests/assets.test.stasis"),
        concat!(
            "function @asset_path(path) request_font(path: string, size: i32): i32 { return 1; }\n",
            "test `invalid asset is never executed`(): bool {\n",
            "    return request_font(\"../assets/fonts/missing.ttf\", 16) > 0;\n",
            "}\n"
        ),
    )
    .expect("asset test source");
    let tested = stasis(&["--json", "test"], &project);
    assert_eq!(tested.status.code(), Some(1));
    assert_eq!(json_stderr(&tested)["code"], "asset_validation_failed");

    fs::remove_dir_all(project).ok();
}

#[test]
fn check_resolves_nested_asset_calls_from_the_entry_source_boundary() {
    let project = temp_dir("nested_entry_asset_boundary");
    fs::create_dir_all(project.join("src/game/view")).expect("nested source directory");
    fs::create_dir_all(project.join("assets/fonts")).expect("asset directory");
    fs::write(
        project.join("stasis.json"),
        r#"{"manifest_version":1,"name":"nested_entry_asset_boundary","entry":"src/main.stasis","tests":"tests","output":"build"}"#,
    )
    .expect("workspace manifest");
    fs::write(project.join("assets/fonts/ui.ttf"), b"font").expect("font asset");
    fs::write(
        project.join("src/main.stasis"),
        concat!(
            "import \"game/view/assets.stasis\";\n",
            "function main(): i32 { return load_ui_font(); }\n",
        ),
    )
    .expect("entry source");
    fs::write(
        project.join("src/game/view/assets.stasis"),
        concat!(
            "function @asset_path(path) request_font(path: string, size: i32): i32 { return 1; }\n",
            "function load_ui_font(): i32 { return request_font(\"../assets/fonts/ui.ttf\", 16); }\n",
        ),
    )
    .expect("nested asset source");

    let checked = stasis(&["--json", "check"], &project);
    assert_eq!(
        checked.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&checked.stderr)
    );
    assert_eq!(
        json_stdout(&checked)["result"]["name"],
        "nested_entry_asset_boundary"
    );

    fs::remove_dir_all(project).ok();
}

fn lsp_frame(message: Value) -> String {
    let body = message.to_string();
    format!("Content-Length: {}\r\n\r\n{body}", body.len())
}

fn lsp_messages(bytes: &[u8]) -> Vec<Value> {
    let mut remaining = bytes;
    let mut messages = Vec::new();
    while !remaining.is_empty() {
        let header_end = remaining
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("LSP header terminator");
        let header = std::str::from_utf8(&remaining[..header_end]).expect("LSP header UTF-8");
        let length = header
            .lines()
            .find_map(|line| line.strip_prefix("Content-Length: "))
            .expect("Content-Length header")
            .parse::<usize>()
            .expect("Content-Length value");
        let body_start = header_end + 4;
        let body_end = body_start + length;
        messages.push(
            serde_json::from_slice(&remaining[body_start..body_end]).expect("LSP JSON message"),
        );
        remaining = &remaining[body_end..];
    }
    messages
}

fn file_uri(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/");
    if path.starts_with('/') {
        format!("file://{path}")
    } else {
        format!("file:///{path}")
    }
}

#[test]
fn lsp_stdio_publishes_and_clears_compiler_diagnostics() {
    let project = temp_dir("lsp_diagnostics");
    fs::create_dir_all(project.join("src")).expect("create LSP fixture");
    fs::write(
        project.join("stasis.json"),
        r#"{"manifest_version":1,"name":"lsp_fixture","entry":"src/main.stasis","tests":"tests","output":"build"}"#,
    )
    .expect("write LSP manifest");
    let source_path = project.join("src/main.stasis");
    fs::write(&source_path, "function main(): i32 { return 0; }\n").expect("write LSP source");
    let stale_cache = project.join(".stasis_cache/toolchain/stale.bin");
    fs::create_dir_all(stale_cache.parent().expect("stale cache parent"))
        .expect("create stale cache fixture");
    fs::write(&stale_cache, "stale").expect("write stale cache fixture");
    let stale_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
    fs::File::options()
        .write(true)
        .open(&stale_cache)
        .expect("open stale cache fixture")
        .set_times(
            fs::FileTimes::new()
                .set_accessed(stale_time)
                .set_modified(stale_time),
        )
        .expect("age stale cache fixture");
    let uri = file_uri(&source_path);
    let fixed_source = "// Adds two values.\nfunction add_score(amount: i32, bonus: i32): i32 { return amount + bonus; }\nfunction main(): i32 { return add_score(1, 2); }\n";
    let input = [
        lsp_frame(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "capabilities": {} }
        })),
        lsp_frame(json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        })),
        lsp_frame(json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": uri.clone(),
                    "languageId": "stasis",
                    "version": 1,
                    "text": "function main(): i32 { return 0; }\nfunction broken(): i32 { while (true) { return 1; } }\n"
                }
            }
        })),
        lsp_frame(json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": { "uri": uri.clone(), "version": 2 },
                "contentChanges": [{
                    "text": fixed_source
                }]
            }
        })),
        lsp_frame(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "textDocument/completion",
            "params": {
                "textDocument": { "uri": uri.clone() },
                "position": { "line": 2, "character": 35 }
            }
        })),
        lsp_frame(json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "textDocument/hover",
            "params": {
                "textDocument": { "uri": uri.clone() },
                "position": { "line": 2, "character": 32 }
            }
        })),
        lsp_frame(json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "textDocument/signatureHelp",
            "params": {
                "textDocument": { "uri": uri.clone() },
                "position": { "line": 2, "character": 43 }
            }
        })),
        lsp_frame(json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "textDocument/inlayHint",
            "params": {
                "textDocument": { "uri": uri },
                "range": {
                    "start": { "line": 0, "character": 0 },
                    "end": { "line": 3, "character": 0 }
                }
            }
        })),
        lsp_frame(json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "textDocument/definition",
            "params": {
                "textDocument": { "uri": uri },
                "position": { "line": 0, "character": 0 }
            }
        })),
        lsp_frame(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "shutdown",
            "params": null
        })),
        lsp_frame(json!({
            "jsonrpc": "2.0",
            "method": "exit",
            "params": null
        })),
    ]
    .concat();

    let output = stasis_with_stdin(&["lsp", "--stdio"], &project, &input);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let messages = lsp_messages(&output.stdout);
    assert!(String::from_utf8_lossy(&output.stderr).contains("cache_cleanup_removed_files=1"));
    assert_eq!(messages[0]["id"], 1);
    assert_eq!(
        messages[0]["result"]["capabilities"]["positionEncoding"],
        "utf-16"
    );
    assert_eq!(messages[0]["result"]["capabilities"]["hoverProvider"], true);
    assert!(messages[0]["result"]["capabilities"]["completionProvider"].is_object());
    assert!(messages[0]["result"]["capabilities"]["signatureHelpProvider"].is_object());
    assert!(messages[0]["result"]["capabilities"]["inlayHintProvider"].is_object());
    let diagnostics = messages
        .iter()
        .filter(|message| message["method"] == "textDocument/publishDiagnostics")
        .collect::<Vec<_>>();
    assert_eq!(diagnostics.len(), 2);
    assert_eq!(diagnostics[0]["params"]["version"], 1);
    assert_eq!(diagnostics[0]["params"]["diagnostics"][0]["severity"], 1);
    assert!(diagnostics[0]["params"]["diagnostics"][0]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("while"));
    assert_eq!(diagnostics[1]["params"]["version"], 2);
    assert_eq!(diagnostics[1]["params"]["diagnostics"], json!([]));
    let completion = messages
        .iter()
        .find(|message| message["id"] == 3)
        .expect("completion response");
    assert!(completion["result"]["items"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["label"] == "add_score")));
    let hover = messages
        .iter()
        .find(|message| message["id"] == 4)
        .expect("hover response");
    assert!(hover["result"]["contents"]["value"]
        .as_str()
        .unwrap_or_default()
        .contains("Adds two values"));
    let signature = messages
        .iter()
        .find(|message| message["id"] == 5)
        .expect("signature response");
    assert_eq!(signature["result"]["activeParameter"], 1);
    assert_eq!(
        signature["result"]["signatures"][0]["label"],
        "add_score(amount: i32, bonus: i32): i32"
    );
    let inlays = messages
        .iter()
        .find(|message| message["id"] == 6)
        .expect("inlay-hint response");
    assert!(inlays["result"].as_array().is_some_and(|hints| {
        hints.iter().any(|hint| hint["label"] == "amount:")
            && hints.iter().any(|hint| hint["label"] == "bonus:")
    }));
    let definition_miss = messages
        .iter()
        .find(|message| message["id"] == 7)
        .expect("definition response");
    assert_eq!(definition_miss["result"], Value::Null);
    assert!(definition_miss.get("error").is_none());
    assert!(messages
        .iter()
        .any(|message| message["id"] == 2 && message["result"].is_null()));
    fs::remove_dir_all(project).ok();
}

fn assert_generated_knowledge(project: &Path) {
    let knowledge_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/knowledge");
    let knowledge_documents = [
        "README.md",
        "a-little-stasis/01-three-entry-points.md",
        "a-little-stasis/02-state-has-owners.md",
        "a-little-stasis/03-a-tick-is-an-ordered-recipe.md",
        "a-little-stasis/04-input-crosses-a-boundary.md",
        "a-little-stasis/05-bounded-storage-is-policy.md",
        "a-little-stasis/06-query-materialize-commit.md",
        "a-little-stasis/07-test-systems-not-balance-numbers.md",
        "a-little-stasis/08-projection-is-not-authority.md",
        "practical-examples/breakout-remove-one-brick-per-collision.md",
        "practical-examples/platformer-land-in-the-crossing-tick.md",
        "practical-examples/pong-score-after-the-ball-crosses-the-goal.md",
        "practical-examples/snake-reject-a-reverse-turn.md",
        "geometry-and-collision.md",
        "display-and-coordinate-spaces.md",
        "loading-screens.md",
        "semantic-edit-and-validation.md",
        "language-quick-reference.md",
        "graphics-and-assets.md",
        "sdl-scancodes.md",
        "project-and-cli.md",
        "bounded-collections.md",
        "storage-and-host-services.md",
        "record-and-replay.md",
        "benchmarking.md",
    ];
    for document in knowledge_documents.iter().copied() {
        assert_eq!(
            fs::read(project.join("vendor/stasis/docs").join(document))
                .expect("read generated knowledge document"),
            fs::read(knowledge_source.join(document)).expect("read source knowledge document"),
            "generated knowledge document differs: {document}"
        );
    }
    let knowledge_examples = [
        "examples/src/breakout_brick.stasis",
        "examples/src/game_patterns.stasis",
        "examples/src/platformer_landing.stasis",
        "examples/src/pong_goal.stasis",
        "examples/src/snake_turn.stasis",
        "examples/src/loading_screen.stasis",
        "examples/src/loading_batch.stasis",
        "examples/src/display_spaces.stasis",
        "examples/src/feature_reference.stasis",
        "examples/src/sdl_keyboard.stasis",
        "examples/assets/hero.svg",
        "examples/assets/music.wav",
        "media/loading-screen/success.mp4",
        "media/loading-screen/failure.mp4",
        "media/loading-screen/loading.png",
        "media/loading-screen/progress.png",
        "media/loading-screen/gameplay.png",
        "media/loading-screen/error.png",
        "examples/stasis.json",
        "examples/tests/breakout_brick.test.stasis",
        "examples/tests/game_patterns.test.stasis",
        "examples/tests/platformer_landing.test.stasis",
        "examples/tests/pong_goal.test.stasis",
        "examples/tests/snake_turn.test.stasis",
        "examples/tests/loading_screen.test.stasis",
        "examples/tests/loading_batch.test.stasis",
        "examples/tests/display_spaces.test.stasis",
        "examples/tests/feature_reference.test.stasis",
        "examples/tests/sdl_keyboard.test.stasis",
    ];
    for example in knowledge_examples.iter().copied() {
        assert_eq!(
            fs::read(project.join("vendor/stasis/docs").join(example))
                .expect("read generated knowledge example"),
            fs::read(knowledge_source.join(example)).expect("read source knowledge example"),
            "generated knowledge example differs: {example}"
        );
    }

    let compiled_examples = knowledge_examples
        .iter()
        .filter(|path| path.ends_with(".stasis"))
        .map(|path| {
            fs::read_to_string(knowledge_source.join(path))
                .expect("read knowledge example Stasis source")
        })
        .collect::<Vec<_>>()
        .join("\n")
        .replace("\r\n", "\n");
    let mut checked_stasis_blocks = 0;
    for document in knowledge_documents.iter().copied() {
        let path = knowledge_source.join(document);
        let markdown = fs::read_to_string(&path)
            .expect("read knowledge Markdown")
            .replace("\r\n", "\n");
        let mut remaining = markdown.as_str();
        while let Some(start) = remaining.find("```stasis\n") {
            let block_start = start + "```stasis\n".len();
            let after_start = &remaining[block_start..];
            let end = after_start
                .find("\n```")
                .expect("close Stasis Markdown fence");
            let block = &after_start[..end];
            assert!(
                compiled_examples.contains(block),
                "Stasis block in {} is not an exact compiler-checked excerpt:\n{block}",
                path.display()
            );
            checked_stasis_blocks += 1;
            remaining = &after_start[end + "\n```".len()..];
        }
    }
    assert!(
        checked_stasis_blocks > 0,
        "no Stasis Markdown blocks checked"
    );

    let generated_examples = project.join("vendor/stasis/docs/examples");
    let vendor_before = snapshot_project_bytes(&project.join("vendor/stasis"));
    let runnable_examples = project.join("build/knowledge-examples");
    copy_tree(&generated_examples, &runnable_examples);
    let examples_prepared = stasis(
        &[
            "--json",
            "--workspace",
            "build/knowledge-examples",
            "vendor",
            "update",
        ],
        project,
    );
    assert_eq!(
        examples_prepared.status.code(),
        Some(0),
        "copied knowledge vendor update failed: stdout={} stderr={}",
        String::from_utf8_lossy(&examples_prepared.stdout),
        String::from_utf8_lossy(&examples_prepared.stderr)
    );

    let examples_checked = stasis(
        &["--json", "--workspace", "build/knowledge-examples", "check"],
        project,
    );
    assert_eq!(
        examples_checked.status.code(),
        Some(0),
        "generated knowledge examples check failed: stdout={} stderr={}",
        String::from_utf8_lossy(&examples_checked.stdout),
        String::from_utf8_lossy(&examples_checked.stderr)
    );
    let example_manifest_path = runnable_examples.join("stasis.json");
    let original_example_manifest =
        fs::read(&example_manifest_path).expect("read copied knowledge manifest");
    let mut coordinate_manifest: Value = serde_json::from_slice(&original_example_manifest)
        .expect("parse copied knowledge manifest");
    coordinate_manifest["entry"] = Value::String("src/display_spaces.stasis".to_string());
    fs::write(
        &example_manifest_path,
        serde_json::to_vec_pretty(&coordinate_manifest).expect("write coordinate manifest"),
    )
    .expect("select coordinate example in copied workspace");
    let coordinate_checked = stasis(
        &["--json", "--workspace", "build/knowledge-examples", "check"],
        project,
    );
    assert_eq!(
        coordinate_checked.status.code(),
        Some(0),
        "coordinate knowledge example check failed: stdout={} stderr={}",
        String::from_utf8_lossy(&coordinate_checked.stdout),
        String::from_utf8_lossy(&coordinate_checked.stderr)
    );
    fs::write(&example_manifest_path, original_example_manifest)
        .expect("restore copied knowledge manifest");
    let examples_tested = stasis(
        &["--json", "--workspace", "build/knowledge-examples", "test"],
        project,
    );
    assert_eq!(
        examples_tested.status.code(),
        Some(0),
        "generated knowledge examples test failed: stdout={} stderr={}",
        String::from_utf8_lossy(&examples_tested.stdout),
        String::from_utf8_lossy(&examples_tested.stderr)
    );
    let examples_test_result = json_stdout(&examples_tested);
    assert!(
        examples_test_result["result"]["tests_passed"]
            .as_u64()
            .is_some_and(|count| count > 0),
        "generated knowledge examples discovered no tests"
    );
    assert_eq!(examples_test_result["result"]["tests_failed"], 0);

    assert!(
        !generated_examples.join(".stasis_cache").exists(),
        "running the knowledge examples changed the vendored package"
    );
    assert_eq!(
        snapshot_project_bytes(&project.join("vendor/stasis")),
        vendor_before,
        "running the knowledge examples changed the vendor fingerprint inputs"
    );
    let symbols = stasis(&["--json", "symbol", "list", "--limit", "1"], project);
    assert_eq!(
        symbols.status.code(),
        Some(0),
        "parent read-only symbol query rejected vendor snapshot: stdout={} stderr={}",
        String::from_utf8_lossy(&symbols.stdout),
        String::from_utf8_lossy(&symbols.stderr)
    );
}

#[test]
fn generated_knowledge_examples_compile_and_test() {
    let parent = temp_dir("knowledge_examples");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");

    let created = stasis(&["--json", "new", "demo", "--dir", "demo"], &parent);
    assert_eq!(
        created.status.code(),
        Some(0),
        "generated knowledge project creation failed: stdout={} stderr={}",
        String::from_utf8_lossy(&created.stdout),
        String::from_utf8_lossy(&created.stderr)
    );
    assert_generated_knowledge(&project);

    fs::remove_dir_all(parent).ok();
}

#[test]
fn generated_project_contains_container_geometry_guidance() {
    let parent = temp_dir("geometry_guidance");
    fs::create_dir_all(&parent).expect("create temp parent");
    let created = stasis(&["--json", "new", "demo", "--dir", "demo"], &parent);
    assert_eq!(
        created.status.code(),
        Some(0),
        "project creation failed: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let agent_guide = fs::read_to_string(parent.join("demo/AGENTS.md")).expect("read agent guide");
    let workflow_guide = include_str!("../../../docs/agent_workflow.md");
    let local_validation_guide = include_str!("../templates/local-validation/agent-guidance.md");
    assert_eq!(
        agent_guide,
        format!("{workflow_guide}{local_validation_guide}")
    );
    assert!(agent_guide.starts_with(workflow_guide));
    for rule in [
        "## Touch and pointer input",
        "Import `/vendor/stasis/stdlib/ui_pointer.stasis` directly",
        "Refresh `HostFrame` once per tick",
        "`primary_pointer_index()` and check for `-1`",
        "On native SDL, treat slot 0",
        "Slots 1+ are SDL",
        "not guaranteed physical fingers",
        "On Web, slot 0 tracks mouse or pen and can mirror the primary touch.",
        "Slots 1–7 track individual touch contacts.",
        "`touch_pair(pair_result)` and",
        "`pinch(minimum_native_surface_px, pair_result, sample_result)`",
        "compare both pair IDs across frames",
        "baselines whenever either output is invalid",
        "pair and sample outputs are caller-owned and rewritten on every call",
        "pair can be valid while its sample is invalid",
        "`native_surface_px_to_logical()`",
        "48 native-surface pixels is a starting",
        "## Container-derived UI geometry",
        "real safe/current container",
        "`ui_begin_frame`",
        "`ui_vstack_begin`/`ui_hstack_begin` with matching ends",
        "fixed/rest children",
        "`ui_inset`",
        "`ui_anchor`/`ui_anchor_current`",
        "`ui_current_x`, `ui_current_y`, `ui_current_width`, and `ui_current_height`",
        "same resolved rectangle for drawing and hit testing",
        "Recompute ephemeral rectangles each frame",
        "retain only semantic interaction state",
        "do not add a measurement pass or retained widget tree",
        "`ui_place_x`/`ui_place_y` with `UiHorizontal`/`UiVertical`",
        "repeated hand-derived offsets",
        "measured or intentionally cached text width",
        "actual inner content box after icon/padding allocation",
        "expensive measurement outside render hot paths",
        "nominal display bounds with aspect/alpha-safe padding",
        "container-derived origins",
        "source bitmap dimensions or opaque-trim guesses",
        "Allow direct offsets only for deliberate local decoration, fixed spacing inside an",
        "authored world coordinates, or a tested pixel adjustment",
        "deterministic geometry/hit tests",
        "inspected desktop and phone evidence",
    ] {
        assert!(
            agent_guide.contains(rule),
            "generated guidance missing: {rule}"
        );
    }
    fs::remove_dir_all(parent).ok();
}

#[test]
fn project_commands_emit_stable_json_from_nested_directories() {
    let parent = temp_dir("success");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");

    let created = stasis(&["--json", "new", "demo", "--dir", "demo"], &parent);
    assert_eq!(created.status.code(), Some(0));
    let created_json = json_stdout(&created);
    assert_eq!(created_json["ok"], true);
    assert_eq!(created_json["command"], "new");
    assert_eq!(created_json["result"]["github_actions"], true);
    let manifest: Value = serde_json::from_slice(
        &fs::read(project.join("stasis.json")).expect("read generated manifest"),
    )
    .expect("parse generated manifest");
    assert_eq!(
        fs::read_to_string(project.join("assets/manifest.json"))
            .expect("read generated asset manifest"),
        "{\n  \"schema\": \"stasis-assets\",\n  \"version\": 1,\n  \"assets\": []\n}\n"
    );
    let asset_manifest: Value = serde_json::from_str(
        &fs::read_to_string(project.join("assets/manifest.json"))
            .expect("read generated asset manifest"),
    )
    .expect("parse generated asset manifest");
    assert_eq!(
        asset_manifest,
        json!({
            "schema": "stasis-assets",
            "version": 1,
            "assets": [],
        })
    );
    assert!(manifest["vendor"]["stasis"].get("update_policy").is_none());
    assert_eq!(
        manifest["vendor"]["stasis"]["sha256"]
            .as_str()
            .map(str::len),
        Some(64)
    );
    let vendor_status = stasis(&["--json", "vendor", "status"], &project);
    assert_eq!(vendor_status.status.code(), Some(0));
    assert_eq!(json_stdout(&vendor_status)["result"]["current"], true);
    let agent_guide = fs::read_to_string(project.join("AGENTS.md")).expect("read agent guide");
    assert!(agent_guide.contains("stasis --json symbol list"));
    assert!(agent_guide.contains("stasis --json symbol references SYMBOL"));
    assert!(agent_guide.contains("stasis validate PATH OP VALUE --frames N"));
    assert!(agent_guide.contains("## Theory-building practice"));
    assert!(agent_guide.contains("Mapping:"));
    assert!(agent_guide.contains("Rationale:"));
    assert!(agent_guide.contains("Extension:"));
    assert!(agent_guide.contains("Read `PROJECT_ARCHITECTURE.md`"));
    assert!(agent_guide.contains("tools/local-validation.ps1"));
    assert!(project.join("tools/local-validation.json").is_file());
    assert!(project.join("tools/local-validation.ps1").is_file());
    assert!(project.join("tools/resolve-pinned-stasis.ps1").is_file());
    let validation_config: Value = serde_json::from_slice(
        &fs::read(project.join("tools/local-validation.json")).expect("read validation config"),
    )
    .expect("parse validation config");
    assert_eq!(validation_config["schema_version"], 1);
    assert_eq!(validation_config["deterministic_tests"], json!([]));
    assert_eq!(validation_config["web_package"], Value::Null);
    assert_eq!(validation_config["after_web_package"], json!([]));
    let claude_guide = fs::read_to_string(project.join("CLAUDE.md")).expect("read Claude guide");
    assert_eq!(claude_guide, "# CLAUDE.md\n\n@AGENTS.md\n");
    let architecture_guide = fs::read_to_string(project.join("PROJECT_ARCHITECTURE.md"))
        .expect("read project architecture guide");
    assert_eq!(
        architecture_guide,
        include_str!("../../../docs/project_architecture.md")
    );
    assert!(project.join(".git").is_dir());
    assert_eq!(
        String::from_utf8_lossy(
            &git(&["config", "--local", "--get", "core.hooksPath"], &project).stdout
        )
        .trim(),
        ".githooks"
    );
    let pre_commit = fs::read_to_string(project.join(".githooks/pre-commit"))
        .expect("read generated pre-commit wrapper");
    assert!(pre_commit.contains("pwsh"));
    assert!(pre_commit.contains(".githooks/pre-commit.ps1"));
    let pre_commit_script = fs::read_to_string(project.join(".githooks/pre-commit.ps1"))
        .expect("read generated pre-commit script");
    assert!(pre_commit_script.contains("fmt --check"));
    assert!(pre_commit_script.contains("-LocalFormatOnly"));
    assert!(pre_commit_script.contains("$identity.executable format"));
    assert!(!pre_commit_script.contains("format src tests"));
    let pre_push = fs::read_to_string(project.join(".githooks/pre-push"))
        .expect("read generated pre-push wrapper");
    assert!(pre_push.contains("pwsh"));
    assert!(project.join(".githooks/pre-push.ps1").is_file());
    let generated_attributes =
        fs::read_to_string(project.join(".gitattributes")).expect("read generated Git attributes");
    for required_rule in [
        "* text=auto eol=lf",
        "*.bat text eol=crlf",
        "*.cmd text eol=crlf",
        "*.stasis text eol=lf",
        "*.png -text",
        "*.dll -text",
        "*.[sS][vV][gG] text eol=lf",
    ] {
        assert!(
            generated_attributes
                .lines()
                .any(|line| line == required_rule),
            "generated .gitattributes is missing required rule {required_rule:?}"
        );
    }
    assert!(generated_attributes.ends_with('\n'));
    assert_eq!(
        fs::read(project.join(".gitignore")).expect("read generated Git ignore"),
        b"# Track vendor/stasis/stdlib and vendor/stasis/docs together.\n.stasis/\n.stasis_cache/\nartifacts/\nbuild/\ndist/\n"
    );
    assert_eq!(
        git(
            &[
                "check-ignore",
                "--quiet",
                "--no-index",
                "--",
                "vendor/stasis/docs/README.md",
            ],
            &project
        )
        .status
        .code(),
        Some(1)
    );
    assert!(!git(
        &[
            "check-ignore",
            "--quiet",
            "--no-index",
            "--",
            "vendor/stasis/stdlib/internal/host_frame_raw.stasis",
        ],
        &project
    )
    .status
    .success());
    for generated_output in [
        ".stasis/toolchain/bin/stasis",
        ".stasis_cache/toolchain/src/stdlib.stasis",
        "artifacts/validation/pre-pr.json",
        "build/dev-build.json",
        "dist/demo-desktop/stasis.json",
    ] {
        assert!(
            git(
                &[
                    "check-ignore",
                    "--quiet",
                    "--no-index",
                    "--",
                    generated_output
                ],
                &project,
            )
            .status
            .success(),
            "generated output is not ignored: {generated_output}"
        );
    }
    for path in [
        "assets/example.svg",
        "assets/example.SVG",
        "assets/example.SvG",
    ] {
        let svg_eol = git(&["check-attr", "eol", "--", path], &project);
        assert!(svg_eol.status.success());
        assert_eq!(
            String::from_utf8_lossy(&svg_eol.stdout),
            format!("{path}: eol: lf\n")
        );
    }
    assert_eq!(
        fs::read_to_string(project.join(".vscode/settings.json"))
            .expect("read generated VS Code settings"),
        "{\n  \"[stasis]\": {\n    \"editor.defaultFormatter\": \"stasislang.stasis\",\n    \"editor.formatOnSave\": true\n  }\n}\n"
    );
    assert_eq!(
        fs::read_to_string(project.join(".vscode/extensions.json"))
            .expect("read generated VS Code recommendations"),
        "{\n  \"recommendations\": [\n    \"stasislang.stasis\"\n  ]\n}\n"
    );
    assert!(project
        .join("vendor/stasis/stdlib/internal/host_frame_raw.stasis")
        .is_file());
    assert!(project
        .join("vendor/stasis/stdlib/internal/gfx_cmd.stasis")
        .is_file());
    assert_generated_knowledge(&project);
    assert!(!project.join("vendor/stasis/src").exists());
    assert!(!project.join("vendor/stasis/runtime").exists());
    assert!(!project.join("vendor/stasis/stdlib/gfx_cmd.stasis").exists());

    fs::create_dir_all(project.join("src/game")).expect("create nested game source directory");
    fs::write(
        project.join("src/main.stasis"),
        crlf(
            "import \"game/player.stasis\";\n\nfunction main(): i32 {\n    return player_ready();\n}\n",
        ),
    )
    .expect("write generated-project package import smoke entry");
    fs::write(
        project.join("src/game/player.stasis"),
        crlf(
            "import \"/vendor/stasis/stdlib/graphics.stasis\";\n\nfunction player_ready(): i32 {\n    return 1;\n}\n",
        ),
    )
    .expect("write nested generated-project package import smoke");

    let formatted = stasis(&["--json", "fmt", "--check"], &project);
    assert_eq!(formatted.status.code(), Some(0));
    let formatted_json = json_stdout(&formatted);
    assert_eq!(formatted_json["command"], "fmt");

    let format_alias = stasis(&["--json", "format", "--check"], &project);
    assert_eq!(format_alias.status.code(), Some(0));
    let format_alias_json = json_stdout(&format_alias);
    assert_eq!(format_alias_json["command"], "fmt");
    assert_eq!(format_alias_json["result"], formatted_json["result"]);

    let version = stasis(&["--json", "--version"], &parent);
    assert_eq!(version.status.code(), Some(0));
    assert_eq!(json_stdout(&version)["command"], "version");

    let checked = stasis(&["--json", "check"], &project.join("src"));
    assert_eq!(checked.status.code(), Some(0));
    let checked_json = json_stdout(&checked);
    assert_eq!(checked_json["command"], "check");
    assert_eq!(checked_json["result"]["name"], "demo");

    let missing = stasis(&["--json", "--workspace", "missing", "check"], &project);
    assert_eq!(missing.status.code(), Some(1));
    assert!(json_stderr(&missing)["message"]
        .as_str()
        .unwrap_or_default()
        .contains("does not exist"));

    let build_ready = stasis(&["build", "--mode", "dev"], &project);
    assert_eq!(
        build_ready.status.code(),
        Some(0),
        "generated project build should have its canonical asset manifest: stdout={} stderr={}",
        String::from_utf8_lossy(&build_ready.stdout),
        String::from_utf8_lossy(&build_ready.stderr)
    );

    fs::remove_dir_all(&parent).ok();
}

#[test]
fn new_always_generates_github_actions() {
    let parent = temp_dir("github_actions_development");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");

    let output = stasis(&["--json", "new", "demo", "--dir", "demo"], &parent);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(json_stdout(&output)["result"]["github_actions"], true);
    for path in [
        ".github/workflows/stasis-pr.yml",
        ".github/workflows/stasis-weekly.yml",
        "tools/restore-stasis-release.ps1",
        "tools/resolve-stasis-nightly.ps1",
    ] {
        assert!(project.join(path).is_file(), "missing generated {path}");
    }
    let pr = fs::read_to_string(project.join(".github/workflows/stasis-pr.yml"))
        .expect("read generated PR workflow");
    assert!(pr.contains("stasis --json vendor status --workspace ."));
    assert!(pr.contains("$status.result.current -ne $true"));
    let weekly = fs::read_to_string(project.join(".github/workflows/stasis-weekly.yml"))
        .expect("read generated weekly workflow");
    assert!(weekly.contains("asset: stasis-nightly-linux-x64.tar.gz"));
    assert!(weekly.contains("asset: stasis-nightly-win-x64.zip"));
    assert!(weekly.contains("platform: android-web"));
    assert!(weekly.contains("platform: win-x64"));
    assert!(weekly.contains("Build Windows desktop within 120 seconds"));
    assert!(weekly.contains("timeout-minutes: 2"));
    assert!(weekly.contains("& $stasisPath package --target desktop"));
    assert!(weekly.contains("budgetSeconds = 120.0"));
    assert!(weekly.contains("Package Android arm64 and web within 180 seconds"));
    assert!(weekly.contains("timeout-minutes: 3"));
    assert!(weekly.contains("readonly budget_ms=180000"));
    assert!(weekly.contains("Windows package time budget"));
    assert!(weekly.contains("Linux Android and web package time budget"));
    assert!(weekly.contains("stasis package --target android-arm64"));
    assert!(weekly.contains("--out dist/stasis-android"));
    assert!(weekly.contains("stasis package --target web"));
    assert!(weekly.contains("--out dist/stasis-web"));
    assert!(weekly.contains("actions/setup-java@v5"));
    assert!(weekly.contains(":app:assembleRelease"));
    assert!(weekly.contains("app-release-unsigned.apk"));
    assert!(weekly.contains("stasis-game-android-arm64-unsigned.apk"));
    assert!(weekly.contains("stasis-game-web.tar.gz"));
    assert!(weekly.contains("stasis-game-win-x64.zip"));
    assert!(weekly.contains("cannot be installed or used to upgrade an existing app"));
    assert!(weekly.contains("mapfile -t actual"));
    assert!(!weekly.contains("stasis-game-linux-x64.tar.gz"));
    assert!(!weekly.contains("$lastTag = $lastTag.Trim()"));
    assert!(!weekly.contains("macos-"));
    assert!(!weekly.contains("osx-arm64"));
    assert!(!weekly.contains("ios-arm64"));
    let resolver = fs::read_to_string(project.join("tools/resolve-stasis-nightly.ps1"))
        .expect("read generated nightly resolver");
    assert!(resolver.contains("stasis-nightly-linux-x64.tar.gz"));
    assert!(resolver.contains("stasis-nightly-win-x64.zip"));
    assert!(!resolver.contains("osx-arm64"));
    let restore = fs::read_to_string(project.join("tools/restore-stasis-release.ps1"))
        .expect("read generated restore helper");
    assert!(restore.contains("StartsWith($prefix, $pathComparison)"));
    assert!(!restore.contains("StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)"));
    let manifest: Value =
        serde_json::from_slice(&fs::read(project.join("stasis.json")).expect("read manifest"))
            .expect("parse manifest");
    assert_eq!(
        manifest["vendor"]["stasis"]["release_id"],
        option_env!("STASIS_RELEASE_ID").unwrap_or("development")
    );

    let initialized = parent.join("initialized");
    fs::create_dir_all(&initialized).expect("create init directory");
    let init = stasis(&["--json", "init", "--name", "initialized"], &initialized);
    assert_eq!(init.status.code(), Some(0));
    assert_eq!(json_stdout(&init)["result"]["github_actions"], false);
    assert!(!initialized.join(".github").exists());
    assert!(!initialized.join("tools").exists());
    fs::remove_dir_all(parent).ok();
}

#[test]
fn init_preserves_existing_svg_line_ending_policy() {
    let parent = temp_dir("init_existing_gitattributes");
    let project = parent.join("demo");
    fs::create_dir_all(&project).expect("create project directory");
    fs::write(project.join(".gitattributes"), "*.png binary\n").expect("write existing policy");

    let initialized = stasis(&["--json", "init", "--name", "demo", "."], &project);
    assert_eq!(initialized.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(project.join(".gitattributes")).expect("read existing Git attributes"),
        "*.png binary\n"
    );

    fs::remove_dir_all(&parent).ok();
}

#[test]
fn init_preserves_existing_git_ignore_policy() {
    let parent = temp_dir("init_existing_gitignore");
    let project = parent.join("demo");
    fs::create_dir_all(&project).expect("create project directory");
    fs::write(project.join(".gitignore"), "custom-cache/\n")
        .expect("write existing Git ignore policy");

    let initialized = stasis(&["--json", "init", "--name", "demo", "."], &project);
    assert_eq!(initialized.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(project.join(".gitignore")).expect("read existing Git ignore policy"),
        "custom-cache/\n"
    );

    fs::remove_dir_all(&parent).ok();
}

#[test]
fn new_refuses_to_overwrite_existing_svg_line_ending_policy() {
    let parent = temp_dir("new_existing_gitattributes");
    let project = parent.join("demo");
    fs::create_dir_all(&project).expect("create project directory");
    fs::write(project.join(".gitattributes"), "*.png binary\n").expect("write existing policy");

    let created = stasis(&["--json", "new", "demo", "--dir", "demo"], &parent);
    assert_ne!(created.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(project.join(".gitattributes")).expect("read existing Git attributes"),
        "*.png binary\n"
    );
    assert!(!project.join("stasis.json").exists());

    fs::remove_dir_all(&parent).ok();
}

#[test]
fn new_refuses_to_overwrite_existing_git_ignore_policy() {
    let parent = temp_dir("new_existing_gitignore");
    let project = parent.join("demo");
    fs::create_dir_all(&project).expect("create project directory");
    fs::write(project.join(".gitignore"), "custom-cache/\n")
        .expect("write existing Git ignore policy");

    let created = stasis(&["--json", "new", "demo", "--dir", "demo"], &parent);
    assert_ne!(created.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(project.join(".gitignore")).expect("read existing Git ignore policy"),
        "custom-cache/\n"
    );
    assert!(!project.join("stasis.json").exists());

    fs::remove_dir_all(&parent).ok();
}

fn normalize_hook_diagnostic_whitespace(diagnostic: &str) -> String {
    let bytes = diagnostic.as_bytes();
    let mut without_color = String::with_capacity(diagnostic.len());
    let mut offset = 0;
    while offset < bytes.len() {
        if bytes[offset] == 0x1b && bytes.get(offset + 1) == Some(&b'[') {
            let mut end = offset + 2;
            while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b';') {
                end += 1;
            }
            if bytes.get(end) == Some(&b'm') {
                offset = end + 1;
                continue;
            }
        }

        let character = diagnostic[offset..]
            .chars()
            .next()
            .expect("offset must remain on a UTF-8 character boundary");
        without_color.push(character);
        offset += character.len_utf8();
    }

    without_color
        .lines()
        .map(|line| {
            let line = line.trim_start();
            line.strip_prefix('|').unwrap_or(line).trim()
        })
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn hook_formatting_diagnostic_matching_ignores_terminal_wrapping() {
    let captured_wrapped = concat!(
        "\x1b[31;1m\x1b[0m\x1b[36;1m\x1b[36;1m\x1b[0m\x1b[36;1m\x1b[0m",
        "\x1b[36;1m\x1b[31;1m\x1b[31;1m\x1b[36;1m     | \x1b[31;1m",
        "Commit blocked: Stasis formatting changed source files. Review and stage\x1b[0m\n",
        "\x1b[31;1m\x1b[0m\x1b[36;1m\x1b[36;1m\x1b[0m\x1b[36;1m\x1b[0m",
        "\x1b[36;1m\x1b[31;1m\x1b[31;1m\x1b[36;1m\x1b[31;1m\x1b[36;1m     | \x1b[31;1m",
        "the enforced formatting, then commit again.\x1b[0m",
    );
    let plain_wrapped =
        "Commit blocked: Stasis formatting changed source files. Review and stage\n    the enforced formatting, then commit again.";
    let different_error = "Commit blocked: stage the source before committing.";

    assert!(normalize_hook_diagnostic_whitespace(captured_wrapped)
        .contains("stage the enforced formatting"));
    assert!(normalize_hook_diagnostic_whitespace(plain_wrapped)
        .contains("stage the enforced formatting"));
    assert!(!normalize_hook_diagnostic_whitespace(different_error)
        .contains("stage the enforced formatting"));
}

#[test]
fn new_project_enforces_formatting_before_commits() {
    let parent = temp_dir("format_hook");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    assert_eq!(
        stasis(&["new", "demo", "--dir", "demo"], &parent)
            .status
            .code(),
        Some(0)
    );
    let created_manifest_bytes =
        fs::read(project.join("stasis.json")).expect("read created project manifest");
    let created_manifest: Value =
        serde_json::from_slice(&created_manifest_bytes).expect("parse created project manifest");
    let created_pin = &created_manifest["vendor"]["stasis"];
    assert_eq!(
        created_pin["release_id"],
        option_env!("STASIS_RELEASE_ID").unwrap_or("development")
    );
    assert_eq!(created_pin["hash_version"], 2);
    let created_vendor = stasis(&["--json", "vendor", "status"], &project);
    assert!(
        created_vendor.status.success(),
        "created project vendor status failed: {}",
        String::from_utf8_lossy(&created_vendor.stderr)
    );
    let created_vendor_json = json_stdout(&created_vendor);
    assert_eq!(created_vendor_json["result"]["current"], true);
    assert_eq!(created_vendor_json["result"]["pin_verified"], true);
    assert_eq!(created_vendor_json["result"]["update_available"], false);
    assert_eq!(
        created_vendor_json["result"]["legacy_pin_unverified"],
        false
    );
    assert_eq!(created_vendor_json["result"]["local_changes"], false);
    assert_eq!(created_vendor_json["result"]["actual_hash_version"], 2);
    assert_eq!(created_vendor_json["result"]["expected_hash_version"], 2);
    assert_eq!(created_vendor_json["result"]["recorded_hash_version"], 2);
    assert_eq!(
        created_vendor_json["result"]["installed"]["release_id"],
        created_pin["release_id"]
    );
    assert_eq!(
        created_vendor_json["result"]["recorded"]["release_id"],
        created_pin["release_id"]
    );
    assert_eq!(
        created_vendor_json["result"]["installed"]["hash_version"],
        2
    );
    assert_eq!(created_vendor_json["result"]["recorded"]["hash_version"], 2);
    assert_eq!(
        created_vendor_json["result"]["recorded_sha256"],
        created_pin["sha256"]
    );
    assert_eq!(
        created_vendor_json["result"]["actual_sha256"],
        created_pin["sha256"]
    );
    assert_eq!(
        created_vendor_json["result"]["expected_sha256"],
        created_pin["sha256"]
    );
    assert_eq!(
        created_vendor_json["result"]["installed"]["sha256"],
        created_pin["sha256"]
    );
    assert_eq!(
        created_vendor_json["result"]["recorded"]["sha256"],
        created_pin["sha256"]
    );
    assert!(git(&["config", "user.name", "Stasis Test"], &project)
        .status
        .success());
    assert!(git(
        &["config", "user.email", "stasis@example.invalid"],
        &project
    )
    .status
    .success());
    assert!(git(&["config", "commit.gpgsign", "false"], &project)
        .status
        .success());

    fs::write(
        project.join("src/main.stasis"),
        "function main():i32{return 0;}\n",
    )
    .expect("write unformatted source");
    assert!(git(&["add", "-A"], &project).status.success());
    let blocked = git_with_stasis_on_path(&["commit", "-m", "unformatted"], &project);
    assert!(!blocked.status.success());
    let blocked_stderr = String::from_utf8_lossy(&blocked.stderr);
    assert!(
        normalize_hook_diagnostic_whitespace(&blocked_stderr)
            .contains("stage the enforced formatting"),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&blocked.stdout),
        blocked_stderr
    );
    assert_eq!(
        fs::read_to_string(project.join("src/main.stasis")).expect("read hook-formatted source"),
        "function main(): i32 {\n    return 0;\n}\n"
    );
    let still_blocked = git_with_stasis_on_path(&["commit", "-m", "still unformatted"], &project);
    assert!(!still_blocked.status.success());
    let still_blocked_stderr = String::from_utf8_lossy(&still_blocked.stderr);
    assert!(
        normalize_hook_diagnostic_whitespace(&still_blocked_stderr)
            .contains("stage the source before committing"),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&still_blocked.stdout),
        still_blocked_stderr
    );

    assert!(git(&["add", "-A"], &project).status.success());
    let committed = git_with_stasis_on_path(&["commit", "-m", "formatted"], &project);
    assert!(
        committed.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&committed.stdout),
        String::from_utf8_lossy(&committed.stderr)
    );
    assert_eq!(
        fs::read(project.join("stasis.json")).expect("read final project manifest"),
        created_manifest_bytes,
        "formatting hooks must not rewrite or promote the generated pin"
    );

    fs::remove_dir_all(&parent).ok();
}

#[test]
fn init_includes_the_project_architecture_guide() {
    let parent = temp_dir("init_architecture");
    let project = parent.join("existing");
    fs::create_dir_all(&project).expect("create existing project directory");

    let initialized = stasis(&["--json", "init", "--name", "existing", "."], &project);
    assert_eq!(initialized.status.code(), Some(0));
    assert_eq!(json_stdout(&initialized)["command"], "init");
    assert_eq!(
        fs::read_to_string(project.join("PROJECT_ARCHITECTURE.md"))
            .expect("read project architecture guide"),
        include_str!("../../../docs/project_architecture.md")
    );
    assert!(!project.join(".git").exists());
    assert!(!project.join(".githooks/pre-commit").exists());

    fs::remove_dir_all(&parent).ok();
}

#[test]
fn format_alias_applies_canonical_layout_and_fmt_check_enforces_it() {
    let parent = temp_dir("opinionated_format");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    assert_eq!(
        stasis(&["new", "demo", "--dir", "demo"], &parent)
            .status
            .code(),
        Some(0)
    );
    let entry = project.join("src/main.stasis");
    fs::write(
        &entry,
        "struct Player{health:i32;active:bool;}enum Mode{Menu Playing}global score:i32;global player:Player;function update(amount:i32):void{if(amount>0){player.health+=amount;}else{player.health=0;}}function main():i32{update(1);return player.health;}\n",
    )
    .expect("write unformatted fixture");

    let before = stasis(&["--json", "fmt", "--check"], &project);
    assert_eq!(before.status.code(), Some(1));
    assert!(json_stderr(&before)["message"]
        .as_str()
        .unwrap_or_default()
        .contains("src/main.stasis"));

    let formatted = stasis(&["--json", "format"], &project);
    assert_eq!(formatted.status.code(), Some(0));
    assert_eq!(json_stdout(&formatted)["command"], "fmt");
    assert_eq!(
        fs::read_to_string(&entry).expect("read formatted fixture"),
        "struct Player {\n    health: i32;\n    active: bool;\n}\n\nenum Mode {\n    Menu,\n    Playing,\n}\n\nglobal score: i32;\nglobal player: Player;\n\nfunction update(amount: i32): void {\n    if (amount > 0) {\n        player.health += amount;\n    } else {\n        player.health = 0;\n    }\n}\n\nfunction main(): i32 {\n    update(1);\n    return player.health;\n}\n"
    );

    let fixed_modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs::File::options()
        .write(true)
        .open(&entry)
        .expect("open formatted fixture without truncating")
        .set_times(fs::FileTimes::new().set_modified(fixed_modified))
        .expect("set fixture modification time");
    let baseline_modified = fs::metadata(&entry)
        .expect("read fixture metadata")
        .modified()
        .expect("read fixture modification time");

    for command in ["fmt", "format"] {
        let unchanged = stasis(&["--json", command], &project);
        assert_eq!(unchanged.status.code(), Some(0));
        assert_eq!(json_stdout(&unchanged)["result"]["changed"], json!([]));
        assert_eq!(
            fs::metadata(&entry)
                .expect("read unchanged fixture metadata")
                .modified()
                .expect("read unchanged fixture modification time"),
            baseline_modified,
            "{command} rewrote an unchanged source file"
        );
    }

    assert_eq!(stasis(&["fmt", "--check"], &project).status.code(), Some(0));
    let checked = stasis(&["check"], &project);
    assert_eq!(
        checked.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&checked.stdout),
        String::from_utf8_lossy(&checked.stderr)
    );
    fs::remove_dir_all(&parent).ok();
}

#[test]
fn format_accepts_explicit_sources_without_a_project_manifest() {
    let root = temp_dir("explicit_format_paths");
    fs::create_dir_all(&root).expect("create standalone source directory");
    let source = root.join("standalone.stasis");
    fs::write(&source, "function main():i32{return 0;}\n")
        .expect("write standalone unformatted source");

    let before = stasis(&["format", "--check", "standalone.stasis"], &root);
    assert_eq!(before.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&before.stderr).contains("formatting required"));
    assert!(stasis(&["format", "standalone.stasis"], &root)
        .status
        .success());
    assert_eq!(
        fs::read_to_string(&source).expect("read standalone formatted source"),
        "function main(): i32 {\n    return 0;\n}\n"
    );

    fs::remove_dir_all(&root).ok();
}

#[test]
fn format_stdin_returns_only_canonical_source_without_a_manifest() {
    let root = temp_dir("format_stdin");
    fs::create_dir_all(&root).expect("create stdin format directory");
    let output = stasis_with_stdin(
        &["format", "--stdin"],
        &root,
        "enum Mode{Menu Playing}function main():i32{return 0;}\n",
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    assert_eq!(
        String::from_utf8(output.stdout).expect("formatted UTF-8"),
        "enum Mode {\n    Menu,\n    Playing,\n}\n\nfunction main(): i32 {\n    return 0;\n}\n"
    );

    let rejected = stasis_with_stdin(&["--json", "format", "--stdin"], &root, "");
    assert_eq!(rejected.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("stdout is the formatted source"));
    fs::remove_dir_all(root).ok();
}

#[test]
fn inspect_reports_compiler_state_memory_and_capacity_projection() {
    let parent = temp_dir("memory_report");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    assert_eq!(
        stasis(&["new", "demo", "--dir", "demo"], &parent)
            .status
            .code(),
        Some(0)
    );
    fs::write(
        project.join("src/main.stasis"),
        "import \"../tests/stasis/seams/state.stasis\";\nfunction main(): i32 { return state.score; }\n",
    )
    .expect("write memory entry fixture");
    fs::create_dir_all(project.join("tests/stasis/seams"))
        .expect("create explicit graphics seam directory");
    fs::write(
        project.join("tests/stasis/seams/state.stasis"),
        "struct Enemy { hp: i32; speed: f64; }\n\
         struct GameState { score: i32; enemies: Enemy[4]; }\n\
         global state: GameState;\n\
         global render_cmd_i32: i32[8];\n",
    )
    .expect("write imported memory fixture");

    let inspected = stasis(
        &[
            "--json",
            "inspect",
            "--capacity",
            "state.enemies=8",
            "--mobile-budget-bytes",
            "64",
        ],
        &project,
    );
    assert_eq!(
        inspected.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&inspected.stdout),
        String::from_utf8_lossy(&inspected.stderr)
    );
    let result = json_stdout(&inspected);
    let memory = &result["result"]["memory"];
    assert_eq!(memory["storage_model"], "soa_direct_bindings");
    assert_eq!(memory["capacity_changes"][0]["path"], "state.enemies");
    assert_eq!(memory["capacity_changes"][0]["delta_bytes"], 48);
    assert!(memory["structs"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["path"] == "state")));
    assert!(memory["command_buffers"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["path"] == "render_cmd_i32")));
    assert!(memory["warnings"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item
            .as_str()
            .unwrap_or_default()
            .contains("mobile snapshot budget"))));

    let invalid = stasis(&["--json", "inspect", "--capacity", "missing=4"], &project);
    assert_eq!(invalid.status.code(), Some(1));
    assert!(json_stderr(&invalid)["message"]
        .as_str()
        .unwrap_or_default()
        .contains("not found in compiler collection metadata"));
    fs::remove_dir_all(parent).ok();
}

#[test]
fn inspect_reports_nested_costs_tick_budget_layout_and_mobile_estimates() {
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/bounded_performance");
    let inspected = stasis(&["--json", "inspect"], &project);
    assert_eq!(
        inspected.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&inspected.stdout),
        String::from_utf8_lossy(&inspected.stderr)
    );
    let result = json_stdout(&inspected);
    let inlining = &result["result"]["inlining"];
    assert_eq!(inlining["schema_version"], 1);
    assert_eq!(inlining["automatic_body_nodes"], 16);
    assert!(inlining["functions"].is_array());
    let performance = &result["result"]["performance"];
    assert_eq!(performance["schema_version"], 1);
    assert_eq!(performance["tick_budget_us"], 1);
    let expensive = performance["functions"]
        .as_array()
        .and_then(|functions| {
            functions
                .iter()
                .find(|function| function["function"] == "expensive_scan")
        })
        .expect("expensive scan report");
    assert_eq!(expensive["worst_nested_iteration_product"], 512);
    assert_eq!(expensive["structural_bound_complete"], true);
    assert!(expensive["fields_scanned"]
        .as_array()
        .is_some_and(|fields| fields.iter().any(|field| {
            field["path"] == "particles[*].score"
                && field["conservative_max_visits"] == 512
                && field["conservative_max_bytes"] == 2048
        })));
    assert!(expensive["fields_scanned"]
        .as_array()
        .is_some_and(|fields| fields.iter().any(|field| {
            field["path"] == "values[*]"
                && field["element_bytes"] == 4
                && field["conservative_max_visits"] == 5
        })));
    assert!(expensive["pools_iterated"]
        .as_array()
        .is_some_and(|pools| pools
            .iter()
            .any(|pool| { pool["path"] == "values" && pool["bytes_per_element"] == 4 })));
    assert!(expensive["pools_iterated"]
        .as_array()
        .is_some_and(|pools| pools.iter().any(|pool| pool["path"] == "particles")));

    let layout = performance["layout_choices"]
        .as_array()
        .and_then(|layouts| layouts.iter().find(|layout| layout["path"] == "particles"))
        .expect("particle layout choice");
    assert_eq!(layout["active_layout"], "soa");
    assert!(layout["aos_padding_bytes_per_element"]
        .as_u64()
        .is_some_and(|padding| padding > 0));
    assert!(performance["mobile"]["aot_object_code_bytes"]
        .as_u64()
        .is_some_and(|bytes| bytes > 0));
    assert!(performance["mobile"]["package_estimate_bytes"]
        .as_u64()
        .is_some_and(|bytes| bytes > 512 * 1024));
}

#[cfg(windows)]
#[test]
fn play_reports_real_tick_budget_average_p99_and_overruns() {
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/bounded_performance");
    let entry = project.join("src/main.stasis");
    let output = stasis(
        &[
            "play",
            entry.to_str().expect("entry path"),
            "--watch-dir",
            project.to_str().expect("project path"),
            "--ticks",
            "3",
        ],
        &project,
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report_line = stdout
        .lines()
        .find(|line| line.contains("[tick-budget]"))
        .expect("tick budget report");
    let report = &report_line[report_line.find("[tick-budget]").expect("report marker")..];
    assert!(report.contains("generation=0 budget_us=1 samples=3"));
    assert!(report.contains("average_us="));
    assert!(report.contains("p99_us="));
    let overruns = report
        .split_whitespace()
        .find_map(|field| field.strip_prefix("overruns="))
        .and_then(|value| value.parse::<u64>().ok())
        .expect("overrun count");
    assert!(
        overruns > 0,
        "expected real tick work to exceed 1 us: {report}"
    );
}

#[test]
fn fresh_runtime_validation_runs_in_a_separate_cli_process() {
    let parent = temp_dir("fresh_validation");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    assert_eq!(
        stasis(&["new", "demo", "--dir", "demo"], &parent)
            .status
            .code(),
        Some(0)
    );
    fs::write(
        project.join("src/main.stasis"),
        "global State { value: i32; rendered: i32; }\nfunction main(): i32 { State.value = 1; return 0; }\nfunction tick(): i32 { State.value += 1; return 0; }\nfunction render(): i32 { State.rendered = 1; return 0; }\n",
    )
    .expect("write validation game");
    let requirements = r#"[{"path":"State.value","op":"eq","value":3},{"path":"State.rendered","op":"eq","value":1}]"#;

    let output = stasis(
        &[
            "--json",
            "__validate-runtime",
            "--frames",
            "2",
            "--requirements-json",
            requirements,
        ],
        &project,
    );

    assert_eq!(output.status.code(), Some(0));
    let result = json_stdout(&output);
    assert_eq!(result["command"], "__validate-runtime");
    assert_eq!(result["result"]["baseline"], "fresh");
    assert_eq!(result["result"]["requirements_met"], true);

    let human_validation = stasis(
        &[
            "--json",
            "validate",
            "State.value",
            "eq",
            "3",
            "--frames",
            "2",
        ],
        &project,
    );
    assert_eq!(human_validation.status.code(), Some(0));
    assert_eq!(
        json_stdout(&human_validation)["result"]["requirements_met"],
        true
    );

    let references = stasis(&["--json", "symbol", "references", "State.value"], &project);
    assert_eq!(references.status.code(), Some(0));
    assert!(json_stdout(&references)["result"]["references"]
        .as_array()
        .is_some_and(|references| references.len() >= 2));
    fs::remove_dir_all(&parent).ok();
}

#[test]
fn audio_device_profiles_fail_abandoned_refusal_and_accept_retries_at_120_and_50_hz() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repository root");
    let fixture = root.join("tests/fixtures/audio_device_profile");
    let parent = temp_dir("audio_device_profile");
    let project = parent.join("profile_project");
    fs::create_dir_all(&project).expect("create temporary profile project");
    fs::write(
        project.join("stasis.json"),
        r#"{"manifest_version":1,"name":"audio_device_profile","entry":"main.stasis","tests":"tests","output":"build","stdlib":"toolchain"}"#,
    )
    .expect("write profile project manifest");
    fs::copy(
        fixture.join("tick-120-callback-50.json"),
        project.join("profile-120.json"),
    )
    .expect("copy 120 Hz profile");
    fs::copy(
        fixture.join("tick-50-callback-120.json"),
        project.join("profile-50.json"),
    )
    .expect("copy 50 Hz profile");
    fs::copy(
        fixture.join("tick-120-callback-50-short-pause.json"),
        project.join("profile-short-pause.json"),
    )
    .expect("copy mismatched-rate short-pause profile");
    let cli_dir = parent.join("cli");
    fs::create_dir_all(&cli_dir).expect("create isolated CLI directory");
    let built_cli = PathBuf::from(env!("CARGO_BIN_EXE_stasis"));
    let Some(runtime) = std::env::var_os("STASIS_TEST_AUDIO_RUNTIME_PATH").map(PathBuf::from)
    else {
        eprintln!(
            "audio device profile integration skipped: STASIS_TEST_AUDIO_RUNTIME_PATH does not name a freshly built graphics runtime"
        );
        fs::remove_dir_all(&parent).ok();
        return;
    };
    if !runtime.is_file() {
        eprintln!(
            "audio device profile integration skipped: fresh graphics runtime is unavailable at {}",
            runtime.display()
        );
        fs::remove_dir_all(&parent).ok();
        return;
    }
    let staged_cli = cli_dir.join(built_cli.file_name().expect("built CLI filename"));
    fs::copy(&built_cli, &staged_cli).expect("stage CLI for audio device profile validation");
    let runtime_name = if cfg!(windows) {
        "stasis_graphics.dll"
    } else if cfg!(target_os = "macos") {
        "libstasis_graphics.dylib"
    } else {
        "libstasis_graphics.so"
    };
    fs::copy(&runtime, cli_dir.join(runtime_name))
        .expect("stage verified audio graphics runtime beside CLI");
    let built_cli_dir = built_cli.parent().expect("built CLI directory");
    let bridge_name = format!(
        "{}stasis_dynload{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let bridge_candidates = [
        built_cli_dir.join(&bridge_name),
        built_cli_dir.join("deps").join(&bridge_name),
    ];
    let bridge = bridge_candidates
        .iter()
        .find(|path| path.is_file())
        .expect("built CLI runtime bridge");
    fs::copy(bridge, cli_dir.join(&bridge_name)).expect("stage CLI runtime bridge");

    for (tick_hz, profile_name) in [(120, "profile-120.json"), (50, "profile-50.json")] {
        for (source_name, expected_status, expected_exit) in [
            ("retry.stasis", "warning", 0),
            ("broken.stasis", "failed", 1),
        ] {
            fs::copy(fixture.join(source_name), project.join("main.stasis"))
                .expect("install audio producer fixture");
            let workspace = project.to_str().expect("workspace path is UTF-8");
            let profile = project
                .join(profile_name)
                .to_str()
                .expect("profile path is UTF-8")
                .to_string();
            let frames = "40";
            let mut command = Command::new(&staged_cli);
            command
                .env_remove("STASIS_RUNTIME_DLL_PATH")
                .env("STASIS_RUNTIME_LIBRARY_PATH", &runtime)
                .args([
                    "--json",
                    "--workspace",
                    workspace,
                    "validate",
                    "ticks",
                    "eq",
                    frames,
                    "--frames",
                    frames,
                ])
                .arg("--audio-device-profile")
                .arg(&profile);
            let output = command.output().unwrap_or_else(|error| {
                panic!("run {tick_hz} Hz {source_name} validation: {error}")
            });
            assert_eq!(
                output.status.code(),
                Some(expected_exit),
                "stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let receipt: Value = serde_json::from_slice(&output.stdout)
                .expect("parse audio profile validation JSON");
            assert_eq!(receipt["result"]["audio_health"]["status"], expected_status);
            assert_eq!(receipt["ok"], true);
            assert!(receipt["result"]["audio_health"]["push_attempts"]
                .as_u64()
                .is_some_and(|count| count > 0));
            if expected_status == "failed" {
                assert_eq!(receipt["result"]["audio_health"]["accepted_frames"], 0);
                assert!(!receipt["result"]["audio_health"]["warnings"]
                    .as_array()
                    .expect("health warnings")
                    .is_empty());
            } else {
                assert!(receipt["result"]["audio_health"]["accepted_frames"]
                    .as_u64()
                    .is_some_and(|count| count > 0));
            }
        }
    }

    fs::copy(
        fixture.join("resume-once.stasis"),
        project.join("main.stasis"),
    )
    .expect("install one-shot producer for pause/resume regression");
    let workspace = project.to_str().expect("workspace path is UTF-8");
    let profile = project.join("profile-short-pause.json");
    let mut short_pause = Command::new(&staged_cli);
    short_pause
        .env_remove("STASIS_RUNTIME_DLL_PATH")
        .env("STASIS_RUNTIME_LIBRARY_PATH", &runtime)
        .args([
            "--json",
            "--workspace",
            workspace,
            "validate",
            "ticks",
            "eq",
            "40",
            "--frames",
            "40",
        ])
        .arg("--audio-device-profile")
        .arg(&profile);
    let short_pause_output = short_pause
        .output()
        .expect("run mismatched-rate pause/resume validation");
    assert_eq!(
        short_pause_output.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&short_pause_output.stdout),
        String::from_utf8_lossy(&short_pause_output.stderr)
    );
    let short_pause_receipt: Value = serde_json::from_slice(&short_pause_output.stdout)
        .expect("parse mismatched-rate pause/resume receipt");
    assert!(
        short_pause_receipt["result"]["audio_health"]["accepted_frames"]
            .as_u64()
            .is_some_and(|count| count > 0)
    );
    assert_eq!(
        short_pause_receipt["result"]["audio_health"]["first_sound_frame"], 960,
        "the first callback after resume must retain the one-shot producer buffer"
    );

    fs::copy(fixture.join("broken.stasis"), project.join("main.stasis"))
        .expect("install broken producer for record warning check");
    let workspace = project.to_str().expect("workspace path is UTF-8");
    let profile = project.join("profile-120.json");
    let output_dir = project.join("recorded-warning");
    let mut record = Command::new(&staged_cli);
    record
        .env_remove("STASIS_RUNTIME_DLL_PATH")
        .env("STASIS_RUNTIME_LIBRARY_PATH", &runtime)
        .args([
            "--json",
            "--workspace",
            workspace,
            "record",
            "main.stasis",
            "--output",
        ])
        .arg(&output_dir)
        .args([
            "--width", "2", "--height", "2", "--fps", "120", "--frames", "40",
        ])
        .arg("--audio-device-profile")
        .arg(&profile);
    let record_output = record.output().expect("run profiled PNG record");
    assert_eq!(
        record_output.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&record_output.stdout),
        String::from_utf8_lossy(&record_output.stderr)
    );
    let record_stdout = String::from_utf8_lossy(&record_output.stdout);
    let record_json = record_stdout
        .lines()
        .rev()
        .find(|line| line.starts_with("{\"command\":\"record\""))
        .expect("record JSON receipt follows renderer diagnostics");
    let record_receipt: Value = serde_json::from_str(record_json).expect("parse record JSON");
    assert_eq!(record_receipt["result"]["audio_health"]["status"], "failed");
    assert!(record_receipt["result"]["audio_health"]["warnings"]
        .as_array()
        .is_some_and(|warnings| !warnings.is_empty()));
    assert!(output_dir.join("frame-000001.png").is_file());
    fs::remove_dir_all(&parent).ok();
}

#[test]
fn usage_compile_test_and_guest_exit_codes_are_stable() {
    let parent = temp_dir("failures");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    let created = stasis(&["new", "demo", "--dir", "demo"], &parent);
    assert_eq!(created.status.code(), Some(0));

    let usage = stasis(&["--json", "build", "--unknown"], &project);
    assert_eq!(usage.status.code(), Some(2));
    assert_eq!(json_stderr(&usage)["code"], "usage_error");

    fs::write(project.join("src/main.stasis"), "function main(: i32 {\n")
        .expect("write invalid source");
    let compile = stasis(&["--json", "check"], &project);
    assert_eq!(compile.status.code(), Some(1));
    let compile_json = json_stderr(&compile);
    assert_eq!(compile_json["code"], "command_failed");
    assert!(compile_json.get("result").is_none());

    fs::write(
        project.join("tests/main.test.stasis"),
        "test `fails`(): bool {\n    return false;\n}\n",
    )
    .expect("write failing test");
    let setup_error = stasis(&["--json", "test", "tests/missing"], &project);
    assert_eq!(setup_error.status.code(), Some(1));
    let setup_error_json = json_stderr(&setup_error);
    assert_eq!(setup_error_json["command"], "test");
    assert_eq!(setup_error_json["code"], "command_failed");
    assert!(setup_error_json.get("result").is_none());
    assert!(!setup_error_json.to_string().contains("timing_total_us"));

    let tests = stasis(&["--json", "test"], &project);
    assert_eq!(tests.status.code(), Some(1));
    let test_json = json_stderr(&tests);
    assert_eq!(test_json["code"], "command_failed");
    assert!(test_json["message"]
        .as_str()
        .unwrap_or_default()
        .starts_with("1 test(s) and 0 scenario case(s) failed: "));
    assert!(test_json["message"]
        .as_str()
        .unwrap_or_default()
        .contains("fails"));
    assert_eq!(test_json["ok"], false);
    assert_eq!(test_json["result"]["tests_discovered"], 1);
    assert_eq!(test_json["result"]["tests_run"], 1);
    assert_eq!(test_json["result"]["tests_failed"], 1);
    assert!(test_json["result"]["failures"][0]
        .as_str()
        .unwrap_or_default()
        .contains("fails"));
    assert_test_timing_fields(&test_json["result"]);

    let text_failed = stasis(&["test"], &project);
    assert_eq!(text_failed.status.code(), Some(1));
    assert!(text_failed.stdout.is_empty());
    let text_failed_stderr = String::from_utf8_lossy(&text_failed.stderr);
    assert!(
        text_failed_stderr.starts_with("stasis test: 1 test(s) and 0 scenario case(s) failed: ")
    );
    assert_text_test_timings(&text_failed_stderr);

    fs::write(
        project.join("tests/main.test.stasis"),
        "test `passes`(): bool {\n    return true;\n}\n",
    )
    .expect("write passing test");
    let passed = stasis(&["--json", "test"], &project);
    assert_eq!(passed.status.code(), Some(0));
    let passed_json = json_stdout(&passed);
    assert_eq!(passed_json["ok"], true);
    assert_eq!(passed_json["result"]["files_discovered"], 1);
    assert_eq!(passed_json["result"]["files_with_tests"], 1);
    assert_eq!(passed_json["result"]["tests_discovered"], 1);
    assert_eq!(passed_json["result"]["tests_run"], 1);
    assert_eq!(passed_json["result"]["tests_passed"], 1);
    assert_eq!(passed_json["result"]["tests_failed"], 0);
    assert_test_timing_fields(&passed_json["result"]);

    let text_passed = stasis(&["test"], &project);
    assert_eq!(text_passed.status.code(), Some(0));
    assert!(text_passed.stderr.is_empty());
    let text_passed_stdout = String::from_utf8_lossy(&text_passed.stdout);
    assert_eq!(
        text_passed_stdout.lines().next(),
        Some("1 test(s) passed in 1 file(s); 0 scenario case(s) passed")
    );
    assert_text_test_timings(&text_passed_stdout);

    fs::write(
        project.join("src/main.stasis"),
        "function main(): i32 {\n    return 7;\n}\n",
    )
    .expect("write runnable source");
    let run = stasis(&["--json", "run", "--headless"], &project);
    assert_eq!(
        run.status.code(),
        Some(7),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let run_json = json_stdout(&run);
    assert_eq!(run_json["ok"], true);
    assert_eq!(run_json["result"]["exit_code"], 7);

    fs::remove_dir_all(&parent).ok();
}

#[test]
fn headless_ticks_and_seeded_scenarios_are_deterministic_and_reproducible() {
    let parent = temp_dir("headless_scenarios");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    assert_eq!(
        stasis(&["new", "demo", "--dir", "demo"], &parent)
            .status
            .code(),
        Some(0)
    );
    fs::write(
        project.join("src/main.stasis"),
        "global ticks: i32;\nglobal render_calls: i32;\nglobal seed: i32;\nglobal base: i32;\nglobal bad: i32;\nglobal checksum: i32;\nglobal values: i32[2];\nfunction main(): i32 { ticks = 0; render_calls = 0; seed = 0; base = 0; bad = 0; checksum = 0; values[0] = 0; values[1] = 0; return 0; }\nfunction tick(): i32 { ticks += 1; seed += 1; values[1] += 1; checksum = base * 10000 + seed * 100 + ticks + values[0]; if (ticks > 3) { bad = 1; } return 0; }\nfunction render(): i32 { render_calls += 1; return 0; }\n",
    )
    .expect("write headless game");

    let first = stasis(
        &[
            "--json",
            "run",
            "--headless",
            "--ticks",
            "3",
            "--fast-forward",
        ],
        &project,
    );
    assert_eq!(
        first.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&first.stdout),
        String::from_utf8_lossy(&first.stderr)
    );
    let first_json = json_stdout(&first);
    assert_eq!(first_json["result"]["ticks_executed"], 3);
    assert_eq!(first_json["result"]["fast_forward"], true);
    let first_hash = first_json["result"]["state_hash"]
        .as_str()
        .expect("state hash")
        .to_string();
    assert_eq!(first_hash.len(), 64);

    let second = stasis(
        &[
            "--json",
            "run",
            "--headless",
            "--ticks",
            "3",
            "--fast-forward",
        ],
        &project,
    );
    assert_eq!(second.status.code(), Some(0));
    assert_eq!(json_stdout(&second)["result"]["state_hash"], first_hash);

    fs::write(
        project.join("tests/baseline.state.json"),
        "{\"base\":7,\"values[0]\":11}\n",
    )
    .expect("write saved state");
    let scenario_path = project.join("tests/determinism with spaces.scenario.json");
    fs::write(
        &scenario_path,
        r#"{
  "schema_version": 1,
  "name": "seeded isolation",
  "ticks": 3,
  "state_file": "baseline.state.json",
  "invariants": [
    {"path": "base", "op": "eq", "value": 7},
    {"path": "bad", "op": "eq", "value": 0},
    {"path": "values[0]", "op": "eq", "value": 11},
    {"path": "values[1]", "op": "lte", "value": 3},
    {"path": "render_calls", "op": "eq", "value": 0}
  ],
  "property": {"seed_path": "seed", "seeds": [2, 5]}
}
"#,
    )
    .expect("write passing scenario");
    let scenarios = stasis(&["--json", "test"], &project);
    assert_eq!(
        scenarios.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&scenarios.stdout),
        String::from_utf8_lossy(&scenarios.stderr)
    );
    let scenarios_json = json_stdout(&scenarios);
    assert_eq!(scenarios_json["result"]["scenarios_discovered"], 1);
    assert_eq!(scenarios_json["result"]["scenario_cases_run"], 2);
    assert_eq!(scenarios_json["result"]["scenario_cases_passed"], 2);

    fs::write(
        &scenario_path,
        r#"{
  "schema_version": 1,
  "name": "seeded isolation",
  "ticks": 3,
  "state_file": "baseline.state.json",
  "invariants": [{"path": "ticks", "op": "lt", "value": 2}],
  "property": {"seed_path": "seed", "seeds": [2, 5]}
}
"#,
    )
    .expect("write failing scenario");
    let failed = stasis(&["--json", "test"], &project);
    assert_eq!(failed.status.code(), Some(1));
    let failed_json = json_stderr(&failed);
    assert_eq!(failed_json["code"], "command_failed");
    assert!(failed_json["message"]
        .as_str()
        .unwrap_or_default()
        .contains("seeded isolation"));
    assert_eq!(failed_json["result"]["scenario_cases_failed"], 1);
    assert_test_timing_fields(&failed_json["result"]);
    let reported_receipts = failed_json["result"]["scenario_failure_receipts"]
        .as_array()
        .expect("scenario failure receipts in command result");
    assert_eq!(reported_receipts.len(), 1);
    let reported_receipt = reported_receipts[0]
        .as_str()
        .expect("scenario receipt path");
    assert!(project.join(reported_receipt).is_file());
    let receipt_dir = project.join("build/headless-replays");
    let receipts = fs::read_dir(&receipt_dir)
        .expect("read receipt directory")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect receipts");
    assert_eq!(receipts.len(), 1);
    let receipt = receipts[0].path();
    let receipt_json: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(&receipt).expect("read deterministic failure receipt"),
    )
    .expect("parse deterministic failure receipt");
    assert_eq!(receipt_json["seed"], 2);
    assert_eq!(receipt_json["failed_tick"], 2);
    assert_eq!(receipt_json["observed_hashes_truncated"], false);
    assert_eq!(
        receipt_json["observed_hashes"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(
        receipt_json["scenario"],
        "tests/determinism with spaces.scenario.json"
    );
    assert_eq!(
        receipt_json["rerun"],
        "stasis test \"tests/determinism with spaces.scenario.json\""
    );
    assert_eq!(
        receipt_json["rerun_argv"],
        serde_json::json!(["test", "tests/determinism with spaces.scenario.json"])
    );

    fs::write(
        &scenario_path,
        r#"{
  "schema_version": 1,
  "name": "seeded isolation",
  "ticks": 3,
  "state_file": "baseline.state.json",
  "invariants": [{"path": "values[0]", "op": "eq", "value": 11}],
  "expected_hashes": [
    "0000000000000000000000000000000000000000000000000000000000000000",
    "0000000000000000000000000000000000000000000000000000000000000000",
    "0000000000000000000000000000000000000000000000000000000000000000"
  ],
  "property": {"seed_path": "seed", "seeds": [2]}
}
"#,
    )
    .expect("write hash mismatch scenario");
    let hash_failed = stasis(&["--json", "test"], &project);
    assert_eq!(hash_failed.status.code(), Some(1));
    let hash_receipt: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&receipt).expect("read hash mismatch receipt"))
            .expect("parse hash mismatch receipt");
    assert_eq!(hash_receipt["failed_tick"], 1);
    assert!(hash_receipt["reason"]
        .as_str()
        .is_some_and(|reason| reason.contains("state hash mismatch")));
    assert_eq!(
        hash_receipt["observed_hashes"].as_array().map(Vec::len),
        Some(1)
    );

    fs::remove_dir_all(&parent).ok();
}

#[test]
fn semantic_symbol_queries_ignore_quoted_keywords() {
    let parent = temp_dir("quoted_symbols");
    fs::create_dir_all(&parent).unwrap();
    let project = parent.join("demo");
    assert!(stasis(&["new", "demo", "--dir", "demo"], &parent)
        .status
        .success());
    let source = r#"
/* invokes `update */
/* " global const struct enum function test import { //
 actual */
const words: string = "global const struct enum function test import from as { } ` actual";
struct Real { value: i32; }
enum Choice { One, Two }
global state: Real;
function actual(): i32 { return 1; }
test `checkers mandatory capture is global and removes one piece`(): bool { return actual() == 1; }
test `const struct enum function test import from as " // { } actual`(): bool { return true; }
"#;
    let file = "tests/checkers.test.stasis";
    fs::write(project.join(file), source).unwrap();
    let listed = stasis(&["--json", "symbol", "list", "--file", file], &project);
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let listing = json_stdout(&listed);
    let items = listing["result"]["items"].as_array().unwrap();
    for name in [
        "globals",
        "Real",
        "actual",
        "checkers mandatory capture is global and removes one piece",
    ] {
        assert!(
            items.iter().any(|item| item["name"] == name),
            "missing {name}: {listing}"
        );
    }
    assert_eq!(items.len(), 5, "{listing}");
    let read = stasis(
        &["--json", "symbol", "read", "actual", "--file", file],
        &project,
    );
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    assert!(json_stdout(&read).to_string().contains("return 1;"));
    let references = stasis(&["--json", "symbol", "references", "actual"], &project);
    assert!(
        references.status.success(),
        "{}",
        String::from_utf8_lossy(&references.stderr)
    );
    assert_eq!(
        json_stdout(&references)["result"]["references"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let executed = stasis(&["--json", "test", file], &project);
    assert!(
        executed.status.success(),
        "{}",
        String::from_utf8_lossy(&executed.stderr)
    );
    assert_eq!(json_stdout(&executed)["result"]["tests_passed"], 2);
    for (invalid, message) in [
        ("/* invokes `update", "unterminated block comment"),
        (
            "test `global const function",
            "unterminated test name (missing closing backtick)",
        ),
        (
            "const words: string = \"global",
            "unterminated string literal",
        ),
    ] {
        fs::write(project.join(file), invalid).unwrap();
        let output = stasis(&["--json", "symbol", "list", "--file", file], &project);
        assert!(!output.status.success());
        assert!(json_stderr(&output)["message"]
            .as_str()
            .unwrap()
            .contains(message));
    }
    fs::remove_dir_all(parent).ok();
}

#[test]
fn semantic_symbol_cli_previews_applies_runs_and_reverts() {
    let parent = temp_dir("semantic_symbols");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    let created = stasis(&["new", "demo", "--dir", "demo"], &parent);
    assert_eq!(created.status.code(), Some(0));

    fs::write(
        project.join("src/main.stasis"),
        "import \"old.stasis\";\n\nconst LIMIT: i32 = 2;\n\nstruct Config { width: i32; }\n\nfunction main(): i32 { return tick(); }\n\n// Tick behavior.\nfunction tick(): i32 { return old_value(); }\n",
    )
    .expect("write main");
    fs::write(
        project.join("src/old.stasis"),
        "function old_value(): i32 { return 1; }\n",
    )
    .expect("write old module");
    fs::write(
        project.join("src/new.stasis"),
        "function new_value(): i32 { return 9; }\n",
    )
    .expect("write new module");
    fs::create_dir_all(project.join("edits")).expect("create edits");
    fs::write(
        project.join("edits/tick.stasis"),
        "// Tick behavior.\nfunction tick(): i32 {\n    import \"new.stasis\";\n    return new_value();\n}\n",
    )
    .expect("write edit");
    fs::write(
        project.join("edits/globals.stasis"),
        "const LIMIT: i32 = 4;\n",
    )
    .expect("write globals edit");
    fs::write(
        project.join("edits/config.stasis"),
        "struct Config { width: i32; height: i32; }\n",
    )
    .expect("write struct edit");

    let listed = stasis(&["--json", "symbol", "list"], &project);
    assert_eq!(listed.status.code(), Some(0));
    let listed_json = json_stdout(&listed);
    let listed_items = listed_json["result"]["items"].as_array().expect("items");
    assert!(listed_items.iter().all(|item| item["kind"] != "imports"));
    assert!(listed_items
        .iter()
        .all(|item| item.get("source").is_none() && item.get("source_hash").is_none()));
    assert!(listed_items
        .iter()
        .any(|item| item["name"] == "tick" && item["file"] == "src/main.stasis"));
    assert_eq!(
        listed_json["result"]["files"],
        json!(["src/main.stasis", "src/old.stasis"])
    );
    assert_eq!(
        listed_json["result"]["imports"],
        json!({"src/main.stasis": ["src/old.stasis"], "src/old.stasis": []})
    );
    assert!(listed_items.iter().any(|item| item["name"] == "old_value"));

    let widened = stasis(
        &[
            "--json",
            "symbol",
            "list",
            "--file",
            "src/main.stasis",
            "--file",
            "src/old.stasis",
        ],
        &project,
    );
    assert_eq!(widened.status.code(), Some(0));
    let widened_json = json_stdout(&widened);
    assert_eq!(
        widened_json["result"]["files"],
        json!(["src/main.stasis", "src/old.stasis"])
    );
    assert_eq!(
        widened_json["result"]["imports"],
        json!({"src/main.stasis": ["src/old.stasis"], "src/old.stasis": []})
    );
    assert!(widened_json["result"]["items"]
        .as_array()
        .expect("widened items")
        .iter()
        .any(|item| item["name"] == "old_value"));

    let preview = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "tick",
            "--kind",
            "function",
            "--file",
            "src/main.stasis",
            "--source-file",
            "edits/tick.stasis",
            "--dry-run",
        ],
        &project,
    );
    assert_eq!(preview.status.code(), Some(0));
    assert_eq!(json_stdout(&preview)["result"]["status"], "preview");
    assert!(fs::read_to_string(project.join("src/main.stasis"))
        .expect("preview source")
        .contains("old_value"));

    let applied = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "tick",
            "--kind",
            "function",
            "--file",
            "src/main.stasis",
            "--source-file",
            "edits/tick.stasis",
        ],
        &project,
    );
    assert_eq!(
        applied.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let applied_json = json_stdout(&applied);
    assert_eq!(applied_json["result"]["status"], "applied");
    let receipt = applied_json["result"]["receipt"]
        .as_str()
        .expect("receipt")
        .to_string();
    let updated = fs::read_to_string(project.join("src/main.stasis")).expect("updated source");
    assert!(updated.starts_with("import \"new.stasis\";\n"));
    assert!(!updated.contains("old.stasis"));
    assert!(!updated.contains("    import"));

    let run = stasis(&["--json", "run", "--headless"], &project);
    assert_eq!(run.status.code(), Some(9));
    assert_eq!(json_stdout(&run)["result"]["exit_code"], 9);

    let reverted = stasis(
        &["--json", "symbol", "revert", "--receipt", &receipt],
        &project,
    );
    assert_eq!(
        reverted.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&reverted.stderr)
    );
    assert_eq!(json_stdout(&reverted)["result"]["status"], "reverted");
    let restored = fs::read_to_string(project.join("src/main.stasis")).expect("restored source");
    assert!(restored.contains("old.stasis"));
    assert!(restored.contains("old_value"));

    fs::create_dir_all(project.join("build")).expect("create build");
    fs::remove_dir_all(project.join("build/semantic-edits")).expect("remove receipt directory");
    fs::write(
        project.join("build/semantic-edits"),
        "blocks receipt directory",
    )
    .expect("block receipt directory");
    let receipt_failure = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "tick",
            "--kind",
            "function",
            "--file",
            "src/main.stasis",
            "--source-file",
            "edits/tick.stasis",
        ],
        &project,
    );
    assert_eq!(receipt_failure.status.code(), Some(1));
    assert!(json_stderr(&receipt_failure)["message"]
        .as_str()
        .unwrap_or_default()
        .contains("rolled back"));
    assert_eq!(
        fs::read_to_string(project.join("src/main.stasis")).expect("source after receipt failure"),
        restored
    );
    fs::remove_file(project.join("build/semantic-edits")).expect("remove receipt blocker");

    let globals = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "globals",
            "--kind",
            "globals",
            "--file",
            "src/main.stasis",
            "--source-file",
            "edits/globals.stasis",
        ],
        &project,
    );
    assert_eq!(globals.status.code(), Some(0));
    let globals_receipt = json_stdout(&globals)["result"]["receipt"]
        .as_str()
        .expect("globals receipt")
        .to_string();
    assert!(fs::read_to_string(project.join("src/main.stasis"))
        .expect("constant source")
        .contains("LIMIT: i32 = 4"));

    let structure = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "Config",
            "--kind",
            "struct",
            "--file",
            "src/main.stasis",
            "--source-file",
            "edits/config.stasis",
        ],
        &project,
    );
    assert_eq!(structure.status.code(), Some(0));
    let structure_receipt = json_stdout(&structure)["result"]["receipt"]
        .as_str()
        .expect("struct receipt")
        .to_string();
    assert!(fs::read_to_string(project.join("src/main.stasis"))
        .expect("struct source")
        .contains("height: i32"));

    assert_eq!(
        stasis(
            &[
                "--json",
                "symbol",
                "revert",
                "--receipt",
                &structure_receipt
            ],
            &project,
        )
        .status
        .code(),
        Some(0)
    );
    assert_eq!(
        stasis(
            &["--json", "symbol", "revert", "--receipt", &globals_receipt],
            &project,
        )
        .status
        .code(),
        Some(0)
    );

    fs::write(
        project.join("edits/bad_tick.stasis"),
        "function tick(): i32 { return missing_symbol(); }\n",
    )
    .expect("write invalid edit");
    let invalid = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "tick",
            "--kind",
            "function",
            "--file",
            "src/main.stasis",
            "--source-file",
            "edits/bad_tick.stasis",
        ],
        &project,
    );
    assert_eq!(invalid.status.code(), Some(1));
    assert!(json_stderr(&invalid)["message"]
        .as_str()
        .unwrap_or_default()
        .contains("missing_symbol"));
    assert_eq!(
        fs::read_to_string(project.join("src/main.stasis")).expect("source after invalid edit"),
        restored
    );

    fs::write(
        project.join("edits/failing_test.stasis"),
        "test `new project is ready`(): bool {\n    return false;\n}\n",
    )
    .expect("write failing test edit");
    let original_test =
        fs::read_to_string(project.join("tests/main.test.stasis")).expect("read original test");
    let failing_test = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "new project is ready",
            "--kind",
            "test",
            "--file",
            "tests/main.test.stasis",
            "--source-file",
            "edits/failing_test.stasis",
        ],
        &project,
    );
    assert_eq!(failing_test.status.code(), Some(1));
    assert!(json_stderr(&failing_test)["message"]
        .as_str()
        .unwrap_or_default()
        .contains("rolled back"));
    assert_eq!(
        fs::read_to_string(project.join("tests/main.test.stasis")).expect("test after rollback"),
        original_test
    );

    fs::remove_dir_all(&parent).ok();
}

#[test]
fn semantic_symbol_queries_are_read_only_in_a_linked_vendor_worktree() {
    let parent = temp_dir("semantic_symbols_vendor_readonly");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("consumer");
    let created = stasis(&["new", "consumer", "--dir", "consumer"], &parent);
    assert_eq!(
        created.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&created.stdout),
        String::from_utf8_lossy(&created.stderr)
    );
    fs::write(
        project.join("src/main.stasis"),
        concat!(
            "import \"/vendor/stasis/stdlib/graphics.stasis\";\n",
            "import \"/vendor/stasis/stdlib/network_client.stasis\";\n",
            "function main(): i32 { return network_client_supported(); }\n",
        ),
    )
    .expect("write vendor consumer entry");
    assert!(git(&["config", "user.name", "Stasis Test"], &project)
        .status
        .success());
    assert!(git(
        &["config", "user.email", "stasis@example.invalid"],
        &project,
    )
    .status
    .success());
    assert!(git(&["add", "-A"], &project).status.success());
    let committed = git(&["commit", "--no-verify", "-m", "initial"], &project);
    assert!(
        committed.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&committed.stdout),
        String::from_utf8_lossy(&committed.stderr)
    );

    let linked = parent.join("consumer-linked");
    let linked_arg = linked.to_string_lossy().to_string();
    let worktree = git(
        &["worktree", "add", "--detach", &linked_arg, "HEAD"],
        &project,
    );
    assert!(
        worktree.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&worktree.stdout),
        String::from_utf8_lossy(&worktree.stderr)
    );
    let vendor_updated = stasis(&["--json", "vendor", "update"], &linked);
    assert_eq!(
        vendor_updated.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&vendor_updated.stdout),
        String::from_utf8_lossy(&vendor_updated.stderr)
    );
    let stale_cache = linked.join(".stasis_cache/toolchain/stale.bin");
    fs::create_dir_all(stale_cache.parent().expect("stale cache parent"))
        .expect("create stale cache fixture");
    fs::write(&stale_cache, "stale").expect("write stale cache fixture");
    let stale_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
    fs::File::options()
        .write(true)
        .open(&stale_cache)
        .expect("open stale cache fixture")
        .set_times(
            fs::FileTimes::new()
                .set_accessed(stale_time)
                .set_modified(stale_time),
        )
        .expect("age stale cache fixture");

    let before_noop_prepare = snapshot_project_bytes(&linked);
    let noop_prepare = stasis(&["--json", "prepare"], &linked);
    assert_eq!(noop_prepare.status.code(), Some(0));
    assert_eq!(json_stdout(&noop_prepare)["result"]["prepared"], false);
    assert_eq!(snapshot_project_bytes(&linked), before_noop_prepare);

    let run_query = |args: &[&str]| {
        let before = snapshot_project_bytes(&linked);
        let output = stasis(args, &linked);
        assert_eq!(
            snapshot_project_bytes(&linked),
            before,
            "query changed project bytes for {:?}",
            args
        );
        output
    };

    let listed = run_query(&["--json", "symbol", "list", "--limit", "200"]);
    assert_eq!(
        listed.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&listed.stdout),
        String::from_utf8_lossy(&listed.stderr)
    );
    let listed_json = json_stdout(&listed);
    let listed_files = listed_json["result"]["files"]
        .as_array()
        .expect("default query files");
    assert!(listed_files
        .iter()
        .any(|file| file == "vendor/stasis/stdlib/graphics.stasis"));
    assert!(listed_files
        .iter()
        .any(|file| file == "vendor/stasis/stdlib/network_client.stasis"));
    let listed_items = listed_json["result"]["items"]
        .as_array()
        .expect("default query items");
    assert!(listed_items
        .iter()
        .any(|item| item["name"] == "network_client_supported"));

    for (file, name) in [
        ("vendor/stasis/stdlib/host_frame.stasis", "refresh"),
        (
            "vendor/stasis/stdlib/network_client.stasis",
            "network_client_supported",
        ),
    ] {
        let scoped = run_query(&[
            "--json", "symbol", "list", "--file", file, "--kind", "function",
        ]);
        assert_eq!(scoped.status.code(), Some(0));
        let scoped_json = json_stdout(&scoped);
        let scoped_items = scoped_json["result"]["items"]
            .as_array()
            .expect("scoped query items");
        assert!(scoped_items.iter().any(|item| item["name"] == name));
    }

    let found = run_query(&[
        "--json",
        "symbol",
        "find",
        "network_client_supported",
        "--kind",
        "function",
        "--file",
        "vendor/stasis/stdlib/network_client.stasis",
    ]);
    assert_eq!(found.status.code(), Some(0));
    assert_eq!(
        json_stdout(&found)["result"]["matches"]
            .as_array()
            .expect("vendor symbol matches")
            .len(),
        1
    );

    let read = run_query(&[
        "--json",
        "symbol",
        "read",
        "refresh",
        "--kind",
        "function",
        "--file",
        "vendor/stasis/stdlib/host_frame.stasis",
    ]);
    assert_eq!(read.status.code(), Some(0));
    assert!(json_stdout(&read)["result"]["item"]["source"]
        .as_str()
        .is_some_and(|source| source.contains("function refresh")));

    let references = run_query(&["--json", "symbol", "references", "network_client_supported"]);
    assert_eq!(references.status.code(), Some(0));
    assert!(json_stdout(&references)["result"]["references"]
        .as_array()
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item["file"] == "vendor/stasis/stdlib/network_client.stasis")
        }));

    let manifest_path = linked.join("stasis.json");
    let mut byte_current_manifest: Value =
        serde_json::from_slice(&fs::read(&manifest_path).expect("current manifest"))
            .expect("parse current manifest");
    byte_current_manifest["vendor"]["stasis"]["release_id"] =
        Value::String("older-toolchain".to_string());
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&byte_current_manifest).expect("serialize byte-current manifest"),
    )
    .expect("write byte-current manifest");
    assert_eq!(
        run_query(&["--json", "symbol", "list"]).status.code(),
        Some(0)
    );

    let mut inconsistent_manifest: Value = serde_json::from_slice(
        &fs::read(&manifest_path).expect("manifest after release-only edit"),
    )
    .expect("parse inconsistent manifest");
    inconsistent_manifest["vendor"]["stasis"]["sha256"] = Value::String("0".repeat(64));
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&inconsistent_manifest).expect("serialize inconsistent manifest"),
    )
    .expect("write inconsistent manifest");
    let before_inconsistent = snapshot_project_bytes(&linked);
    let inconsistent = stasis(&["--json", "symbol", "list"], &linked);
    assert_eq!(inconsistent.status.code(), Some(1));
    assert_eq!(
        json_stderr(&inconsistent)["message"],
        "read-only symbol query did not update files: checked-in vendor snapshot has an inconsistent manifest fingerprint; run 'stasis vendor status' then 'stasis vendor update'"
    );
    assert_eq!(snapshot_project_bytes(&linked), before_inconsistent);
    assert_eq!(
        stasis(&["--json", "vendor", "update"], &linked)
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        run_query(&["--json", "symbol", "list"]).status.code(),
        Some(0)
    );

    fs::remove_dir_all(linked.join("vendor/stasis")).expect("remove vendor snapshot");
    let before_missing = snapshot_project_bytes(&linked);
    let missing = stasis(&["--json", "symbol", "list"], &linked);
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(
        json_stderr(&missing)["message"],
        "read-only symbol query did not update files: checked-in vendor snapshot is missing; run 'stasis vendor status' then 'stasis vendor update'"
    );
    assert_eq!(snapshot_project_bytes(&linked), before_missing);
    let repaired = stasis(&["--json", "vendor", "update"], &linked);
    assert_eq!(
        repaired.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&repaired.stdout),
        String::from_utf8_lossy(&repaired.stderr)
    );
    assert_eq!(
        run_query(&["--json", "symbol", "list"]).status.code(),
        Some(0)
    );

    let edited_vendor = linked.join("vendor/stasis/stdlib/graphics.stasis");
    let mut edited_source = fs::read_to_string(&edited_vendor).expect("read vendor source");
    edited_source.push_str("// local vendor edit\n");
    fs::write(&edited_vendor, edited_source).expect("edit vendor source");
    let before_local_change = snapshot_project_bytes(&linked);
    let local_change = stasis(&["--json", "symbol", "list"], &linked);
    assert_eq!(local_change.status.code(), Some(1));
    assert_eq!(
        json_stderr(&local_change)["message"],
        "read-only symbol query did not update files: checked-in vendor snapshot has local changes; run 'stasis vendor status' then 'stasis vendor update'"
    );
    assert_eq!(snapshot_project_bytes(&linked), before_local_change);
    assert_eq!(
        stasis(&["--json", "vendor", "update"], &linked)
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        run_query(&["--json", "symbol", "list"]).status.code(),
        Some(0)
    );

    let mut stale_source = fs::read_to_string(&edited_vendor).expect("read repaired vendor");
    stale_source.push_str("// stale toolchain fixture\n");
    fs::write(&edited_vendor, stale_source).expect("write stale vendor fixture");
    let status = stasis(&["--json", "vendor", "status"], &linked);
    assert_eq!(status.status.code(), Some(0));
    let actual_sha256 = json_stdout(&status)["result"]["actual_sha256"]
        .as_str()
        .expect("stale fixture hash")
        .to_string();
    let mut manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).expect("manifest"))
        .expect("parse manifest");
    manifest["vendor"]["stasis"]["sha256"] = Value::String(actual_sha256);
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).expect("serialize stale manifest"),
    )
    .expect("write stale manifest");
    let before_stale = snapshot_project_bytes(&linked);
    let stale = stasis(&["--json", "symbol", "list"], &linked);
    assert_eq!(stale.status.code(), Some(1));
    assert_eq!(
        json_stderr(&stale)["message"],
        "read-only symbol query did not update files: checked-in vendor snapshot is stale for the selected toolchain; run 'stasis vendor status' then 'stasis vendor update'"
    );
    assert_eq!(snapshot_project_bytes(&linked), before_stale);
    assert_eq!(
        stasis(&["--json", "vendor", "update"], &linked)
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        run_query(&["--json", "symbol", "list"]).status.code(),
        Some(0)
    );

    let removed = git(&["worktree", "remove", "--force", &linked_arg], &project);
    assert!(
        removed.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&removed.stdout),
        String::from_utf8_lossy(&removed.stderr)
    );
    fs::remove_dir_all(parent).ok();
}

#[test]
fn toolchain_stdlib_queries_require_explicit_prepare_in_a_linked_worktree() {
    let parent = temp_dir("semantic_symbols_toolchain_readonly");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("consumer");
    let created = stasis(&["new", "consumer", "--dir", "consumer"], &parent);
    assert_eq!(
        created.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&created.stdout),
        String::from_utf8_lossy(&created.stderr)
    );

    let manifest_path = project.join("stasis.json");
    let mut manifest: Value =
        serde_json::from_slice(&fs::read(&manifest_path).expect("read generated manifest"))
            .expect("parse generated manifest");
    manifest["stdlib"] = Value::String("toolchain".to_string());
    manifest
        .as_object_mut()
        .expect("manifest object")
        .remove("vendor");
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).expect("serialize toolchain manifest"),
    )
    .expect("write toolchain manifest");
    fs::write(
        project.join("src/main.stasis"),
        concat!(
            "import \"/.stasis_cache/toolchain/src/stdlib/graphics.stasis\";\n",
            "import \"/.stasis_cache/toolchain/src/stdlib/network_client.stasis\";\n",
            "function main(): i32 { return network_client_supported(); }\n",
        ),
    )
    .expect("write toolchain consumer entry");
    fs::remove_dir_all(project.join("vendor")).expect("remove unused vendor snapshot");
    if project.join(".stasis_cache").exists() {
        fs::remove_dir_all(project.join(".stasis_cache")).expect("remove initial toolchain cache");
    }
    assert!(git(&["config", "user.name", "Stasis Test"], &project)
        .status
        .success());
    assert!(git(
        &["config", "user.email", "stasis@example.invalid"],
        &project,
    )
    .status
    .success());
    assert!(git(&["add", "-A"], &project).status.success());
    let committed = git(&["commit", "--no-verify", "-m", "initial"], &project);
    assert!(
        committed.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&committed.stdout),
        String::from_utf8_lossy(&committed.stderr)
    );

    let linked = parent.join("consumer-linked");
    let linked_arg = linked.to_string_lossy().to_string();
    let worktree = git(
        &["worktree", "add", "--detach", &linked_arg, "HEAD"],
        &project,
    );
    assert!(
        worktree.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&worktree.stdout),
        String::from_utf8_lossy(&worktree.stderr)
    );

    let run_query = |args: &[&str]| {
        let before = snapshot_project_bytes(&linked);
        let output = stasis(args, &linked);
        assert_eq!(
            snapshot_project_bytes(&linked),
            before,
            "query changed project bytes for {:?}",
            args
        );
        output
    };

    let missing = run_query(&["--json", "symbol", "list"]);
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(
        json_stderr(&missing)["message"],
        "read-only symbol query did not update files: toolchain stdlib cache is missing or unprepared; run 'stasis prepare'"
    );

    let prepared = stasis(&["--json", "prepare"], &linked);
    assert_eq!(
        prepared.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&prepared.stdout),
        String::from_utf8_lossy(&prepared.stderr)
    );
    assert_eq!(json_stdout(&prepared)["result"]["prepared"], true);
    assert!(linked
        .join(".stasis_cache/toolchain/src/.toolchain-sha256")
        .is_file());

    let listed = run_query(&["--json", "symbol", "list", "--limit", "200"]);
    assert_eq!(listed.status.code(), Some(0));
    let listed_json = json_stdout(&listed);
    let listed_files = listed_json["result"]["files"]
        .as_array()
        .expect("toolchain query files");
    assert!(listed_files
        .iter()
        .any(|file| file == ".stasis_cache/toolchain/src/stdlib/graphics.stasis"));
    assert!(listed_files
        .iter()
        .any(|file| file == ".stasis_cache/toolchain/src/stdlib/network_client.stasis"));
    let listed_items = listed_json["result"]["items"]
        .as_array()
        .expect("toolchain query items");
    assert!(listed_items
        .iter()
        .any(|item| item["name"] == "network_client_supported"));

    for (file, name) in [
        (
            ".stasis_cache/toolchain/src/stdlib/host_frame.stasis",
            "refresh",
        ),
        (
            ".stasis_cache/toolchain/src/stdlib/network_client.stasis",
            "network_client_supported",
        ),
    ] {
        let scoped = run_query(&[
            "--json", "symbol", "list", "--file", file, "--kind", "function",
        ]);
        assert_eq!(scoped.status.code(), Some(0));
        assert!(json_stdout(&scoped)["result"]["items"]
            .as_array()
            .expect("scoped toolchain items")
            .iter()
            .any(|item| item["name"] == name));
    }

    let read = run_query(&[
        "--json",
        "symbol",
        "read",
        "refresh",
        "--kind",
        "function",
        "--file",
        ".stasis_cache/toolchain/src/stdlib/host_frame.stasis",
    ]);
    assert_eq!(read.status.code(), Some(0));
    assert!(json_stdout(&read)["result"]["item"]["source"]
        .as_str()
        .is_some_and(|source| source.contains("function refresh")));

    let references = run_query(&["--json", "symbol", "references", "network_client_supported"]);
    assert_eq!(references.status.code(), Some(0));
    assert!(json_stdout(&references)["result"]["references"]
        .as_array()
        .is_some_and(|items| {
            items.iter().any(|item| {
                item["file"] == ".stasis_cache/toolchain/src/stdlib/network_client.stasis"
            })
        }));

    let marker = linked.join(".stasis_cache/toolchain/src/.toolchain-sha256");
    fs::write(&marker, "stale-toolchain\n").expect("write stale toolchain marker");
    let before_stale = snapshot_project_bytes(&linked);
    let stale = stasis(&["--json", "symbol", "list"], &linked);
    assert_eq!(stale.status.code(), Some(1));
    assert_eq!(
        json_stderr(&stale)["message"],
        "read-only symbol query did not update files: toolchain stdlib cache is stale for the selected toolchain; run 'stasis prepare'"
    );
    assert_eq!(snapshot_project_bytes(&linked), before_stale);

    let repaired = stasis(&["--json", "prepare"], &linked);
    assert_eq!(repaired.status.code(), Some(0));
    assert_eq!(json_stdout(&repaired)["result"]["prepared"], true);
    assert_eq!(
        run_query(&["--json", "symbol", "list"]).status.code(),
        Some(0)
    );

    let removed = git(&["worktree", "remove", "--force", &linked_arg], &project);
    assert!(
        removed.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&removed.stdout),
        String::from_utf8_lossy(&removed.stderr)
    );
    fs::remove_dir_all(parent).ok();
}

#[test]
fn package_mobile_builds_android_and_ios_projects_from_one_entry() {
    let parent = temp_dir("mobile_package");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("mobile_game");
    let created = stasis(&["new", "mobile_game", "--dir", "mobile_game"], &parent);
    assert_eq!(created.status.code(), Some(0));
    fs::write(
        project.join("src/main.stasis"),
        "import \"/vendor/stasis/stdlib/graphics.stasis\";\nfunction main(): i32 { return load_font(\"/assets/fonts/ui.ttf\", 16); }\nfunction tick(): i32 { return 0; }\nfunction render(): i32 { return 0; }\n",
    )
    .expect("write mobile entry");
    fs::create_dir_all(project.join("assets/fonts")).expect("create assets");
    fs::write(project.join("assets/fonts/ui.ttf"), b"font").expect("write font asset");
    fs::write(
        project.join("assets/manifest.json"),
        "{\n  \"schema\": \"stasis-assets\",\n  \"version\": 1,\n  \"assets\": [\n    {\"id\":\"ui_font\",\"path\":\"assets/fonts/ui.ttf\",\"content_sha256\":\"795ea3efa43d0872b63bf0067be97553b46983e4f075097669391e9d15388ecc\",\"format\":{\"kind\":\"font\",\"encoding\":\"ttf\"},\"dependencies\":[]}\n  ]\n}\n",
    )
    .expect("write asset manifest");

    for (target, output) in [
        ("android-arm64", "android"),
        ("android-x86_64", "android_x86"),
        ("ios-arm64", "ios"),
    ] {
        let packaged = stasis(
            &[
                "package-mobile",
                "--target",
                target,
                "--entry",
                "src/main.stasis",
                "--out",
                output,
                "--development-build",
            ],
            &project,
        );
        assert_eq!(
            packaged.status.code(),
            Some(0),
            "stdout={} stderr={}",
            String::from_utf8_lossy(&packaged.stdout),
            String::from_utf8_lossy(&packaged.stderr)
        );
        assert!(
            String::from_utf8_lossy(&packaged.stdout).contains("\nCompleted in "),
            "stdout={}",
            String::from_utf8_lossy(&packaged.stdout)
        );
        assert!(project
            .join(output)
            .join("stasis_mobile_package.json")
            .is_file());
        let provenance: Value = serde_json::from_str(
            &fs::read_to_string(project.join(output).join("stasis_provenance.json"))
                .expect("read package provenance"),
        )
        .expect("parse package provenance");
        assert_eq!(provenance["schema"], "stasis.release_provenance.v1");
        assert_eq!(provenance["development_build"], true);
        assert_eq!(provenance["dirty_state"], true);
        assert!(provenance["mobile_shell_sources"].as_object().is_some_and(
            |sources| sources.contains_key("mobile/shells/common/stasis_mobile_main.c")
        ));
        assert!(provenance["runtime_sources"]
            .as_object()
            .is_some_and(|sources| sources.contains_key("runtime/stasis_renderer_lifecycle.h")));
        assert!(provenance["runtime_sources"]
            .as_object()
            .is_some_and(|sources| sources.contains_key("runtime/stasis_audio_assets.c")));
        assert!(provenance["runtime_sources"]
            .as_object()
            .is_some_and(|sources| sources.contains_key("runtime/minimp3.h")));
        assert!(project
            .join(output)
            .join("runtime")
            .join("stasis_audio_assets.h")
            .is_file());
        assert!(project
            .join(output)
            .join("runtime")
            .join("minimp3_ex.h")
            .is_file());
        assert!(project
            .join(output)
            .join("runtime")
            .join("MINIMP3-LICENSE.txt")
            .is_file());
        let receipt: Value = serde_json::from_str(
            &fs::read_to_string(project.join(output).join("stasis_mobile_package.json"))
                .expect("read package receipt"),
        )
        .expect("parse package receipt");
        assert_eq!(receipt["provenance"], "stasis_provenance.json");
        assert_eq!(receipt["development_build"], true);
        assert!(fs::read_to_string(
            project
                .join(output)
                .join("common/stasis_package_provenance.h")
        )
        .expect("read provenance header")
        .contains("non-release development build"));
        let aot_manifest_path = project
            .join(output)
            .join("aot/mobile_aot_bundle_manifest.json");
        assert!(aot_manifest_path.is_file());
        let aot_manifest: Value = serde_json::from_str(
            &fs::read_to_string(&aot_manifest_path).expect("read mobile AOT manifest"),
        )
        .expect("parse mobile AOT manifest");
        for field in [
            "engine_manifest",
            "symbols_header",
            "bindings_source",
            "asset_root",
            "asset_manifest",
        ] {
            let path = aot_manifest[field].as_str().expect("manifest path");
            assert!(!Path::new(path).is_absolute(), "{field} must be relative");
            assert!(!path.contains(".staging"), "{field} must survive publish");
        }
        let engine_manifest = fs::read_to_string(
            aot_manifest_path
                .parent()
                .expect("mobile AOT manifest parent")
                .join(
                    aot_manifest["engine_manifest"]
                        .as_str()
                        .expect("engine manifest path"),
                ),
        )
        .expect("read engine manifest");
        assert!(
            engine_manifest.contains("\"path\":\"gfx_cmd_f32\",\"max_length\":146564"),
            "mobile render ABI must publish the full f32 command buffer"
        );
        assert!(aot_manifest["objects"]
            .as_array()
            .expect("manifest objects")
            .iter()
            .all(|entry| entry["path"].as_str().is_some_and(|path| {
                !Path::new(path).is_absolute() && !path.contains(".staging")
            })));
    }
    let android_cmake_path = project.join("android/android/app/src/main/cpp/CMakeLists.txt");
    assert!(android_cmake_path.is_file());
    let android_cmake = fs::read_to_string(&android_cmake_path).expect("read Android CMake");
    assert!(android_cmake.contains("set(SDLIMAGE_BACKEND_STB ON CACHE BOOL \"\" FORCE)"));
    assert!(android_cmake.contains("set(SDLIMAGE_PNG ON CACHE BOOL \"\" FORCE)"));
    assert!(android_cmake.contains("set(SDLIMAGE_VENDORED OFF CACHE BOOL \"\" FORCE)"));
    assert!(android_cmake.contains("set(SDLIMAGE_PNG_LIBPNG OFF CACHE BOOL \"\" FORCE)"));
    // This project ships no JPEG or WebP, so the build links no optional decoder.
    assert!(android_cmake.contains("set(STASIS_IMAGE_DECODERS \"\" CACHE STRING \"\" FORCE)"));
    assert!(project
        .join("android/android/app/src/main/assets/stasis_game/assets/manifest.json")
        .is_file());
    assert!(project
        .join("android/android/app/src/main/assets/stasis_game/assets/fonts/ui.ttf")
        .is_file());
    let arm64_gradle = fs::read_to_string(project.join("android/android/app/build.gradle"))
        .expect("read arm64 Gradle");
    assert!(arm64_gradle.contains("abiFilters 'arm64-v8a'"));
    assert!(!arm64_gradle.contains("abiFilters 'x86_64'"));
    let x86_gradle = fs::read_to_string(project.join("android_x86/android/app/build.gradle"))
        .expect("read x86_64 Gradle");
    assert!(x86_gradle.contains("abiFilters 'x86_64'"));
    assert!(!x86_gradle.contains("abiFilters 'arm64-v8a'"));
    assert!(project
        .join("ios/ios/StasisMobile.xcodeproj/project.pbxproj")
        .is_file());
    assert!(project
        .join("ios/ios/StasisMobile/stasis_game/assets/manifest.json")
        .is_file());
    assert!(!walk_files(&project.join("android"))
        .iter()
        .any(|path| path.extension().and_then(|value| value.to_str()) == Some("stasis")));
    assert!(!walk_files(&project.join("ios"))
        .iter()
        .any(|path| path.extension().and_then(|value| value.to_str()) == Some("stasis")));

    let graphics_source = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime/stasis_graphics.c"),
    )
    .expect("read desktop graphics runtime");
    assert!(graphics_source.contains("STASIS_PACKAGE_PROVENANCE_MAX_BYTES"));
    assert!(graphics_source.contains("Stasis package provenance: path=%s manifest=%.*s"));

    let refused = stasis(
        &[
            "package-mobile",
            "--target",
            "android-x86_64",
            "--out",
            "x86_release",
        ],
        &project,
    );
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stderr)
        .contains("android-x86_64 is a test-only emulator target; pass --development-build"));
    assert!(!project.join("x86_release").exists());

    if !cfg!(target_os = "macos") {
        let manifest_path = project.join("stasis.json");
        let mut network_manifest: Value = serde_json::from_slice(
            &fs::read(&manifest_path).expect("read mobile manifest for network fixture"),
        )
        .expect("parse mobile manifest for network fixture");
        network_manifest["capabilities"] = json!({"network": true});
        network_manifest["libraries"] = json!({
            "selections": {"stasis.network": {"features": ["host"]}}
        });
        network_manifest["web"] = json!({"entry": "src/main.stasis"});
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&network_manifest).expect("encode network fixture manifest"),
        )
        .expect("write network fixture manifest");
        let network_ios = stasis(
            &[
                "package-mobile",
                "--target",
                "ios-arm64",
                "--out",
                "network_ios",
                "--development-build",
            ],
            &project,
        );
        assert_eq!(network_ios.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&network_ios.stderr)
            .contains("requires a macOS host with Xcode"));
        assert!(!project.join("network_ios").exists());
        assert!(!project.join(".network_ios.staging").exists());
    }

    fs::write(project.join("src/main.stasis"), "function main(: i32 {\n")
        .expect("write invalid mobile entry");
    let failed = stasis(
        &[
            "package-mobile",
            "--target",
            "android-arm64",
            "--out",
            "broken",
            "--development-build",
        ],
        &project,
    );
    assert_eq!(failed.status.code(), Some(1));
    assert!(!project.join("broken").exists());
    assert!(!project.join(".broken.staging").exists());

    fs::remove_dir_all(&parent).ok();
}

#[test]
fn semantic_symbol_cli_supports_inline_crud_and_stale_guards() {
    let parent = temp_dir("semantic_inline");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    let created = stasis(&["new", "demo", "--dir", "demo"], &parent);
    assert_eq!(created.status.code(), Some(0));

    let added = stasis(
        &[
            "--json",
            "symbol",
            "add",
            "helper",
            "--kind",
            "function",
            "--file",
            "src/main.stasis",
            "--source",
            "// Inline helper.\nfunction helper(): i32 { return 4; }",
        ],
        &project,
    );
    assert_eq!(
        added.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );

    let found = stasis(
        &["--json", "symbol", "find", "helper", "--kind", "function"],
        &project,
    );
    assert_eq!(found.status.code(), Some(0));
    assert_eq!(
        json_stdout(&found)["result"]["matches"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let normalized_list = stasis(
        &[
            "--json",
            "symbol",
            "list",
            "--kind",
            "function",
            "--file",
            ".\\src\\main.stasis",
        ],
        &project,
    );
    assert_eq!(normalized_list.status.code(), Some(0));
    assert!(json_stdout(&normalized_list)["result"]["items"]
        .as_array()
        .expect("normalized items")
        .iter()
        .any(|item| item["name"] == "helper"));

    let read = stasis(
        &[
            "--json",
            "symbol",
            "read",
            "helper",
            "--kind",
            "function",
            "--file",
            "src/main.stasis",
        ],
        &project,
    );
    assert_eq!(read.status.code(), Some(0));
    let read_json = json_stdout(&read);
    assert!(read_json["result"]["item"]["source"]
        .as_str()
        .unwrap()
        .starts_with("// Inline helper."));
    let original_hash = read_json["result"]["item"]["source_hash"]
        .as_str()
        .expect("source hash")
        .to_string();

    let preview = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "helper",
            "--kind",
            "function",
            "--file",
            "src/main.stasis",
            "--source",
            "function helper(): i32 {\n    return 5;\n}",
            "--expected-source-hash",
            &original_hash,
            "--dry-run",
        ],
        &project,
    );
    assert_eq!(preview.status.code(), Some(0));
    assert_eq!(json_stdout(&preview)["result"]["status"], "preview");
    assert!(fs::read_to_string(project.join("src/main.stasis"))
        .expect("preview source")
        .contains("return 4;"));

    fs::create_dir_all(project.join("edits")).expect("create edits");
    fs::write(
        project.join("edits/helper.stasis"),
        "function helper(): i32 { return 6; }\n",
    )
    .expect("write helper source");
    let conflicting_inputs = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "helper",
            "--kind",
            "function",
            "--file",
            "src/main.stasis",
            "--source",
            "function helper(): i32 { return 5; }",
            "--source-file",
            "edits/helper.stasis",
        ],
        &project,
    );
    assert_eq!(conflicting_inputs.status.code(), Some(2));
    assert_eq!(json_stderr(&conflicting_inputs)["code"], "usage_error");

    let stale = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "helper",
            "--kind",
            "function",
            "--file",
            "src/main.stasis",
            "--source",
            "function helper(): i32 { return 5; }",
            "--expected-source-hash",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ],
        &project,
    );
    assert_eq!(stale.status.code(), Some(1));
    assert!(json_stderr(&stale)["message"]
        .as_str()
        .unwrap_or_default()
        .contains("stale semantic edit target"));

    let updated = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "helper",
            "--kind",
            "function",
            "--file",
            "src/main.stasis",
            "--source",
            "function helper(): i32 { return 5; }",
            "--expected-source-hash",
            &original_hash,
        ],
        &project,
    );
    assert_eq!(updated.status.code(), Some(0));

    let updated_read = stasis(
        &["--json", "symbol", "read", "helper", "--kind", "function"],
        &project,
    );
    let updated_json = json_stdout(&updated_read);
    let updated_hash = updated_json["result"]["item"]["source_hash"]
        .as_str()
        .expect("updated hash")
        .to_string();
    assert!(updated_json["result"]["item"]["source"]
        .as_str()
        .unwrap()
        .contains("return 5;"));

    let deleted = stasis(
        &[
            "--json",
            "symbol",
            "delete",
            "helper",
            "--kind",
            "function",
            "--file",
            "src/main.stasis",
            "--expected-source-hash",
            &updated_hash,
        ],
        &project,
    );
    assert_eq!(deleted.status.code(), Some(0));
    let delete_receipt = json_stdout(&deleted)["result"]["receipt"]
        .as_str()
        .expect("delete receipt")
        .to_string();
    assert!(!fs::read_to_string(project.join("src/main.stasis"))
        .expect("deleted source")
        .contains("function helper"));

    let mut future_receipt: Value = serde_json::from_str(
        &fs::read_to_string(project.join(&delete_receipt)).expect("read delete receipt"),
    )
    .expect("parse delete receipt");
    future_receipt["schema_version"] = Value::from(3);
    let future_receipt_path = project.join("future-receipt.json");
    fs::write(
        &future_receipt_path,
        serde_json::to_string(&future_receipt).expect("serialize future receipt"),
    )
    .expect("write future receipt");
    let unsupported = stasis(
        &[
            "--json",
            "symbol",
            "revert",
            "--receipt",
            "future-receipt.json",
        ],
        &project,
    );
    assert_eq!(unsupported.status.code(), Some(1));
    assert!(json_stderr(&unsupported)["message"]
        .as_str()
        .unwrap_or_default()
        .contains("unsupported semantic edit receipt schema version 3"));
    assert!(!fs::read_to_string(project.join("src/main.stasis"))
        .expect("source after unsupported receipt")
        .contains("function helper"));

    let mut legacy_receipt = future_receipt;
    legacy_receipt["schema_version"] = Value::from(1);
    fs::write(
        project.join("legacy-receipt.json"),
        serde_json::to_string(&legacy_receipt).expect("serialize legacy receipt"),
    )
    .expect("write legacy receipt");
    let legacy_preview = stasis(
        &[
            "--json",
            "symbol",
            "revert",
            "--receipt",
            "legacy-receipt.json",
            "--dry-run",
        ],
        &project,
    );
    assert_eq!(legacy_preview.status.code(), Some(0));
    assert_eq!(
        json_stdout(&legacy_preview)["result"]["status"],
        "revert_preview"
    );
    assert!(!fs::read_to_string(project.join("src/main.stasis"))
        .expect("source after legacy preview")
        .contains("function helper"));

    let reverted = stasis(
        &["--json", "symbol", "revert", "--receipt", &delete_receipt],
        &project,
    );
    assert_eq!(reverted.status.code(), Some(0));
    assert!(fs::read_to_string(project.join("src/main.stasis"))
        .expect("reverted source")
        .contains("return 5;"));
    fs::remove_dir_all(parent).ok();
}

#[test]
fn semantic_symbol_agent_guide_example_executes() {
    let parent = temp_dir("agent_guide_symbol_batch");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    let created = stasis(&["--json", "new", "demo", "--dir", "demo"], &parent);
    assert_eq!(
        created.status.code(),
        Some(0),
        "generated project creation failed: stdout={} stderr={}",
        String::from_utf8_lossy(&created.stdout),
        String::from_utf8_lossy(&created.stderr)
    );

    let source_path = project.join("src/main.stasis");
    let original_source =
        "function main(): i32 {\n    return tick();\n}\n\nfunction tick(): i32 {\n    return 1;\n}\n";
    fs::write(&source_path, original_source).expect("write fixture source");

    let guide = fs::read_to_string(project.join("AGENTS.md")).expect("read generated guide");
    let example = guide
        .split("```")
        .find_map(|block| block.trim().strip_prefix("json").map(str::trim))
        .expect("generated guide has a JSON request example");
    let mut request: Value = serde_json::from_str(example).expect("parse guide request example");
    assert_eq!(request["schema_version"], 2);
    let edits = request["edits"]
        .as_array_mut()
        .expect("request edits array");
    assert_eq!(edits.len(), 1, "guide example should update one symbol");
    let edit = &mut edits[0];
    assert_eq!(edit["operation"], "update");
    assert_eq!(edit["target"]["name"], "tick");
    assert_eq!(edit["target"]["symbol_id"], "SYMBOL_ID_FROM_READ");
    assert_eq!(edit["expected_source_hash"], "HASH_FROM_SYMBOL_READ");

    let read = stasis(
        &[
            "--json",
            "symbol",
            "read",
            "tick",
            "--kind",
            "function",
            "--file",
            "src/main.stasis",
        ],
        &project,
    );
    assert_eq!(
        read.status.code(),
        Some(0),
        "symbol read failed: stdout={} stderr={}",
        String::from_utf8_lossy(&read.stdout),
        String::from_utf8_lossy(&read.stderr)
    );
    let read_json = json_stdout(&read);
    let item = &read_json["result"]["item"];
    edit["target"]["symbol_id"] = Value::String(
        item["symbol_id"]
            .as_str()
            .expect("symbol read identity")
            .to_owned(),
    );
    edit["expected_source_hash"] = Value::String(
        item["source_hash"]
            .as_str()
            .expect("symbol read source hash")
            .to_owned(),
    );

    let request_path = "build/agent-guide/request.json";
    fs::create_dir_all(project.join("build/agent-guide")).expect("create request directory");
    fs::write(
        project.join(request_path),
        serde_json::to_vec_pretty(&request).expect("serialize guide request"),
    )
    .expect("write guide request");

    let preview = stasis(
        &[
            "--json",
            "symbol",
            "apply",
            "--request",
            request_path,
            "--dry-run",
        ],
        &project,
    );
    assert_eq!(
        preview.status.code(),
        Some(0),
        "guide request preview failed: stdout={} stderr={}",
        String::from_utf8_lossy(&preview.stdout),
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview_json = json_stdout(&preview);
    assert_eq!(preview_json["result"]["status"], "preview");
    assert_eq!(preview_json["result"]["tests"], "not_run_for_preview");
    assert_eq!(
        fs::read(&source_path).expect("source after preview"),
        original_source.as_bytes()
    );

    let applied = stasis(
        &["--json", "symbol", "apply", "--request", request_path],
        &project,
    );
    assert_eq!(
        applied.status.code(),
        Some(0),
        "guide request apply failed: stdout={} stderr={}",
        String::from_utf8_lossy(&applied.stdout),
        String::from_utf8_lossy(&applied.stderr)
    );
    let applied_json = json_stdout(&applied);
    assert_eq!(applied_json["result"]["status"], "applied");
    assert_eq!(applied_json["result"]["validation"]["tests"], "passed");
    let receipt = applied_json["result"]["receipt"]
        .as_str()
        .expect("semantic edit receipt")
        .to_owned();
    let edited_source = fs::read(&source_path).expect("read edited source");

    let edited_run = stasis(&["--json", "run", "--headless"], &project);
    assert_eq!(
        edited_run.status.code(),
        Some(2),
        "edited program should return 2: stdout={} stderr={}",
        String::from_utf8_lossy(&edited_run.stdout),
        String::from_utf8_lossy(&edited_run.stderr)
    );
    assert_eq!(json_stdout(&edited_run)["result"]["exit_code"], 2);

    let stale = stasis(
        &["--json", "symbol", "apply", "--request", request_path],
        &project,
    );
    assert_eq!(stale.status.code(), Some(1));
    let stale_message = json_stderr(&stale)["message"]
        .as_str()
        .expect("stale request error message")
        .to_ascii_lowercase();
    assert!(
        stale_message.contains("hash"),
        "reused request should fail its source hash guard: {stale_message}"
    );
    assert_eq!(
        fs::read(&source_path).expect("source after stale reuse"),
        edited_source
    );

    let reverted = stasis(
        &["--json", "symbol", "revert", "--receipt", &receipt],
        &project,
    );
    assert_eq!(
        reverted.status.code(),
        Some(0),
        "receipt revert failed: stdout={} stderr={}",
        String::from_utf8_lossy(&reverted.stdout),
        String::from_utf8_lossy(&reverted.stderr)
    );
    assert_eq!(json_stdout(&reverted)["result"]["status"], "reverted");
    assert_eq!(
        fs::read(&source_path).expect("restored source"),
        original_source.as_bytes()
    );

    let restored_run = stasis(&["--json", "run", "--headless"], &project);
    assert_eq!(
        restored_run.status.code(),
        Some(1),
        "restored program should return 1: stdout={} stderr={}",
        String::from_utf8_lossy(&restored_run.stdout),
        String::from_utf8_lossy(&restored_run.stderr)
    );
    assert_eq!(json_stdout(&restored_run)["result"]["exit_code"], 1);

    fs::remove_dir_all(parent).ok();
}

#[test]
fn semantic_symbol_cli_batch_apply_is_atomic_and_revertible() {
    let parent = temp_dir("semantic_batch");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    assert_eq!(
        stasis(&["new", "demo", "--dir", "demo"], &parent)
            .status
            .code(),
        Some(0)
    );
    let original_main = "import \"helper.stasis\";\nfunction main(): i32 { return helper(); }\n";
    let original_helper = "function helper(): i32 { return 1; }\n";
    fs::write(project.join("src/main.stasis"), original_main).expect("write main");
    fs::write(project.join("src/helper.stasis"), original_helper).expect("write helper");
    fs::create_dir_all(project.join("edits")).expect("create edits");
    let request = serde_json::json!({
        "schema_version": 1,
        "edits": [
            {
                "operation": "update",
                "target": {
                    "kind": "function",
                    "file": "src/main.stasis",
                    "name": "main"
                },
                "new_source": "// Batch main.\nfunction main(): i32 { return helper(); }"
            },
            {
                "operation": "update",
                "target": {
                    "kind": "function",
                    "file": "src/helper.stasis",
                    "name": "helper"
                },
                "new_source": "function helper(): i32 { return 2; }"
            }
        ]
    });
    fs::write(
        project.join("edits/batch.json"),
        serde_json::to_vec_pretty(&request).expect("serialize request"),
    )
    .expect("write request");

    let preview = stasis(
        &[
            "--json",
            "symbol",
            "apply",
            "--request",
            "edits/batch.json",
            "--dry-run",
            "--no-tests",
        ],
        &project,
    );
    assert_eq!(preview.status.code(), Some(0));
    let preview_json = json_stdout(&preview);
    assert_eq!(preview_json["result"]["status"], "preview");
    assert_eq!(
        preview_json["result"]["plan"]["changed_files"]
            .as_array()
            .expect("changed files")
            .len(),
        2
    );
    assert_eq!(
        fs::read_to_string(project.join("src/main.stasis")).expect("preview main"),
        original_main
    );
    assert_eq!(
        fs::read_to_string(project.join("src/helper.stasis")).expect("preview helper"),
        original_helper
    );

    let applied = stasis(
        &[
            "--json",
            "symbol",
            "apply",
            "--request",
            "edits/batch.json",
            "--no-tests",
        ],
        &project,
    );
    assert_eq!(applied.status.code(), Some(0));
    let receipt = json_stdout(&applied)["result"]["receipt"]
        .as_str()
        .expect("receipt")
        .to_string();
    assert!(fs::read_to_string(project.join("src/main.stasis"))
        .expect("applied main")
        .starts_with("import \"helper.stasis\";\n// Batch main."));
    assert!(fs::read_to_string(project.join("src/helper.stasis"))
        .expect("applied helper")
        .contains("return 2;"));

    let reverted = stasis(
        &[
            "--json",
            "symbol",
            "revert",
            "--receipt",
            &receipt,
            "--no-tests",
        ],
        &project,
    );
    assert_eq!(reverted.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(project.join("src/main.stasis")).expect("reverted main"),
        original_main
    );
    assert_eq!(
        fs::read_to_string(project.join("src/helper.stasis")).expect("reverted helper"),
        original_helper
    );

    let invalid_request = serde_json::json!({
        "schema_version": 1,
        "edits": [
            {
                "operation": "update",
                "target": {"kind": "function", "file": "src/main.stasis", "name": "main"},
                "new_source": "function main(): i32 { return 9; }"
            },
            {
                "operation": "update",
                "target": {"kind": "function", "file": "src/helper.stasis", "name": "missing"},
                "new_source": "function missing(): i32 { return 9; }"
            }
        ]
    });
    fs::write(
        project.join("edits/invalid-batch.json"),
        serde_json::to_vec_pretty(&invalid_request).expect("serialize invalid request"),
    )
    .expect("write invalid request");
    let invalid = stasis(
        &[
            "--json",
            "symbol",
            "apply",
            "--request",
            "edits/invalid-batch.json",
            "--no-tests",
        ],
        &project,
    );
    assert_eq!(invalid.status.code(), Some(1));
    assert_eq!(
        fs::read_to_string(project.join("src/main.stasis")).expect("atomic main"),
        original_main
    );
    assert_eq!(
        fs::read_to_string(project.join("src/helper.stasis")).expect("atomic helper"),
        original_helper
    );
    fs::remove_dir_all(parent).ok();
}

#[test]
fn semantic_symbol_cli_reapplies_edit_when_revert_tests_fail() {
    let parent = temp_dir("semantic_revert_failure");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    assert_eq!(
        stasis(&["new", "demo", "--dir", "demo"], &parent)
            .status
            .code(),
        Some(0)
    );
    let rejected_source = "function main(): i32 { return 1; }\n";
    let accepted_source = "function main(): i32 { return 0; }\n";
    fs::write(project.join("src/main.stasis"), rejected_source).expect("write rejected source");
    fs::write(
        project.join("tests/main.test.stasis"),
        "import \"../src/main.stasis\";\ntest `main remains zero`(): bool { return main() == 0; }\n",
    )
    .expect("write behavioral test");

    let applied = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "main",
            "--kind",
            "function",
            "--file",
            "src/main.stasis",
            "--source",
            "function main(): i32 { return 0; }",
        ],
        &project,
    );
    assert_eq!(
        applied.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let receipt = json_stdout(&applied)["result"]["receipt"]
        .as_str()
        .expect("receipt")
        .to_string();
    assert_eq!(
        fs::read_to_string(project.join("src/main.stasis")).expect("accepted source"),
        accepted_source
    );

    let reverted = stasis(
        &["--json", "symbol", "revert", "--receipt", &receipt],
        &project,
    );
    assert_eq!(reverted.status.code(), Some(1));
    assert!(json_stderr(&reverted)["message"]
        .as_str()
        .unwrap_or_default()
        .contains("edited sources were reapplied"));
    assert_eq!(
        fs::read_to_string(project.join("src/main.stasis")).expect("reapplied source"),
        accepted_source
    );
    fs::remove_dir_all(parent).ok();
}

#[cfg(windows)]
#[test]
fn live_live_cli_updates_mutates_and_undoes_while_process_stays_alive() {
    let parent = temp_dir("interactive_live");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    assert_eq!(
        stasis(&["new", "demo", "--dir", "demo"], &parent)
            .status
            .code(),
        Some(0)
    );
    fs::write(
        project.join("src/main.stasis"),
        "struct Player { hp: i32; }\nglobal score: i32;\nglobal swaps: i32;\nfunction main(): i32 { score = 1; swaps = 0; return 0; }\nfunction tick(): i32 { score += 1; return 0; }\nfunction render(): i32 { return 0; }\nfunction on_code_swap(): void { swaps += 1; return; }\nfunction damage(player: Player, amount: i32): i32 { let hero: Player; return amount; }\n",
    )
    .expect("write live project");
    fs::write(
        project.join("tests/main.test.stasis"),
        "test `live edit remains valid`(): bool { return 1 == 1; }\n",
    )
    .expect("write live test");
    fs::write(
        project.join("live.commands"),
        ":palette hrohp --owner damage --file src/main.stasis\n:palette :pa\n:complete sco\n:pause\n:update function tick src/main.stasis\nfunction tick(): i32 { score += 4; return 0; }\n:end\n:inspect swaps\n:set score 10\n:step 1\n:inspect score\n:undo\n:inspect swaps\n:step 1\n:inspect score\n:quit\n",
    )
    .expect("write live script");

    let output = stasis(
        &[
            "live",
            "src/main.stasis",
            "--live-script",
            "live.commands",
            "--live-json",
        ],
        &project,
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let responses = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.starts_with('{'))
        .map(|line| serde_json::from_str::<Value>(line).expect("live response JSON"))
        .collect::<Vec<_>>();
    assert!(responses.iter().all(|response| response["ok"] == true));
    assert!(responses.iter().all(|response| response["tick"].is_u64()));
    let palettes = responses
        .iter()
        .filter(|response| response["kind"] == "palette")
        .collect::<Vec<_>>();
    assert_eq!(palettes[0]["data"]["items"][0]["text"], "hero.hp");
    assert_eq!(palettes[0]["data"]["items"][0]["kind"], "field");
    assert_eq!(palettes[1]["data"]["items"][0]["text"], ":pause");
    assert!(responses
        .iter()
        .any(|response| response["kind"] == "completion_preparing"));
    let completion = responses
        .iter()
        .find(|response| response["kind"] == "completion")
        .expect("background completion result");
    assert_eq!(completion["data"]["items"][0]["text"], "score");
    let inspected = responses
        .iter()
        .filter(|response| response["kind"] == "inspection")
        .map(|response| {
            response["data"]["value"]["value"]
                .as_i64()
                .expect("i32 value")
        })
        .collect::<Vec<_>>();
    assert_eq!(inspected, vec![1, 14, 2, 15]);
    assert!(fs::read_to_string(project.join("src/main.stasis"))
        .expect("final source")
        .contains("score += 1"));

    fs::write(
        project.join("failed-live.commands"),
        ":pause\n:inspect missing_global\n:quit\n",
    )
    .expect("write failing live script");
    let failed = stasis(
        &[
            "live",
            "src/main.stasis",
            "--live-script",
            "failed-live.commands",
            "--live-json",
        ],
        &project,
    );
    assert_eq!(
        failed.status.code(),
        Some(1),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&failed.stdout),
        String::from_utf8_lossy(&failed.stderr)
    );
    assert!(String::from_utf8_lossy(&failed.stdout)
        .lines()
        .filter(|line| line.starts_with('{'))
        .map(|line| serde_json::from_str::<Value>(line).expect("failed live response JSON"))
        .any(|response| response["ok"] == false));

    fs::write(
        project.join("human-live.commands"),
        ":palette hrohp --owner damage --file src/main.stasis\n:pause\n:inspect score\n:status\n:quit\n",
    )
    .expect("write human live script");
    let human = stasis(
        &[
            "live",
            "src/main.stasis",
            "--live-script",
            "human-live.commands",
        ],
        &project,
    );
    assert_eq!(
        human.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&human.stdout),
        String::from_utf8_lossy(&human.stderr)
    );
    let human_stdout = String::from_utf8_lossy(&human.stdout);
    assert!(human_stdout.contains("paused"));
    assert!(human_stdout.contains("hero.hp  field"));
    assert!(human_stdout.contains("score: i32 ="));
    assert!(human_stdout.contains("edits 0/0"));
    assert!(human_stdout.contains("session closed"));
    assert!(!human_stdout.contains("@ tick"));
    assert!(!human_stdout.contains("[live tick"));
    assert!(!human_stdout.contains("{\"path\""));

    fs::write(
        project.join("unfinished-live.commands"),
        ":update function tick src/main.stasis\nfunction tick(): i32 { score += 9; return 0; }\n",
    )
    .expect("write unfinished live script");
    let unfinished = stasis(
        &[
            "live",
            "src/main.stasis",
            "--live-script",
            "unfinished-live.commands",
        ],
        &project,
    );
    assert_eq!(
        unfinished.status.code(),
        Some(1),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&unfinished.stdout),
        String::from_utf8_lossy(&unfinished.stderr)
    );
    assert!(String::from_utf8_lossy(&unfinished.stderr)
        .contains("live script ended with unfinished multiline input"));
    fs::remove_dir_all(parent).ok();
}

#[cfg(windows)]
#[test]
fn live_live_stdio_keeps_a_jsonl_editor_session_open() {
    let parent = temp_dir("live_stdio");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    assert_eq!(
        stasis(&["new", "demo", "--dir", "demo"], &parent)
            .status
            .code(),
        Some(0)
    );
    fs::write(
        project.join("src/main.stasis"),
        "global score: i32;\nfunction main(): i32 { score = 1; return 0; }\nfunction tick(): i32 { score += 1; return 0; }\nfunction render(): i32 { return 0; }\nfunction on_code_swap(): void { return; }\n",
    )
    .expect("write stdio live project");

    let output = stasis_with_stdin(
        &["live", "src/main.stasis", "--live-stdio"],
        &project,
        concat!(
            "{\"schema_version\":1,\"request_id\":101,\"type\":\"pause\"}\n",
            "{\"schema_version\":1,\"request_id\":102,\"type\":\"inspect\",\"path\":\"score\"}\n",
            "{\"schema_version\":1,\"request_id\":103,\"type\":\"watch\",\"path\":\"score\"}\n",
            "{\"schema_version\":1,\"request_id\":104,\"type\":\"step\",\"ticks\":1}\n",
            "{\"schema_version\":1,\"request_id\":105,\"type\":\"inspect\",\"path\":\"score\"}\n",
            "{\"schema_version\":1,\"request_id\":106,\"type\":\"quit\"}\n",
        ),
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let responses = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("stdio response JSON"))
        .collect::<Vec<_>>();
    assert!(responses
        .iter()
        .all(|response| response["schema_version"] == 1));
    assert!(responses
        .iter()
        .any(|response| response["kind"] == "watch_added"));
    assert!(responses
        .iter()
        .any(|response| response["kind"] == "quitting"));
    assert!(responses
        .iter()
        .any(|response| response["request_id"] == 101));
    assert!(responses
        .iter()
        .any(|response| response["request_id"] == 106));
    let inspected = responses
        .iter()
        .filter(|response| response["kind"] == "inspection")
        .map(|response| {
            response["data"]["value"]["value"]
                .as_i64()
                .expect("i32 value")
        })
        .collect::<Vec<_>>();
    assert_eq!(inspected, vec![1, 2]);
    fs::remove_dir_all(parent).ok();
}

#[cfg(windows)]
#[test]
fn live_discovers_entry_workspace_and_anchors_source_relative_assets() {
    let parent = temp_dir("live_asset_root");
    let project = parent.join("demo");
    fs::create_dir_all(project.join("src")).expect("create source directory");
    fs::create_dir_all(project.join("assets")).expect("create asset directory");

    let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/render_parity");
    let main_source =
        fs::read_to_string(sample.join("main.stasis")).expect("read render parity entry");
    let rooted_source = main_source.replace("\"assets/", "\"/assets/");
    fs::write(project.join("src/main.stasis"), rooted_source).expect("write rooted entry");
    fs::copy(
        sample.join("frame.stasis"),
        project.join("src/frame.stasis"),
    )
    .expect("copy frame module");
    for asset in [
        "opaque.svg",
        "translucent.svg",
        "full_canvas.svg",
        "parity.ttf",
    ] {
        fs::copy(
            sample.join("assets").join(asset),
            project.join("assets").join(asset),
        )
        .expect("copy render asset");
    }
    fs::write(
        project.join("stasis.json"),
        "{\n  \"manifest_version\": 1,\n  \"name\": \"TUI Asset Root\",\n  \"stdlib\": \"toolchain\",\n  \"entry\": \"src/main.stasis\",\n  \"tests\": \"tests\",\n  \"output\": \"build\"\n}\n",
    )
    .expect("write manifest");
    fs::write(project.join("live.commands"), ":quit\n").expect("write live script");

    let rooted_output = stasis(
        &[
            "live",
            "demo/src/main.stasis",
            "--live-script",
            "live.commands",
            "--live-json",
        ],
        &parent,
    );
    assert_eq!(
        rooted_output.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&rooted_output.stdout),
        String::from_utf8_lossy(&rooted_output.stderr)
    );
    assert!(String::from_utf8_lossy(&rooted_output.stdout).contains("\"kind\":\"quitting\""));
    assert!(!String::from_utf8_lossy(&rooted_output.stderr).contains("failed to open"));

    let legacy_source = main_source.replace("\"assets/", "\"../assets/");
    fs::write(project.join("src/main.stasis"), legacy_source).expect("write legacy entry");
    let output = stasis(
        &[
            "live",
            "demo/src/main.stasis",
            "--live-script",
            "live.commands",
            "--live-json",
        ],
        &parent,
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("\"kind\":\"quitting\""));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("failed to open"));

    let manifest_entry = stasis(
        &["live", "--live-script", "live.commands", "--live-json"],
        &project,
    );
    assert_eq!(
        manifest_entry.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&manifest_entry.stdout),
        String::from_utf8_lossy(&manifest_entry.stderr)
    );
    assert!(String::from_utf8_lossy(&manifest_entry.stdout).contains("\"kind\":\"quitting\""));
    assert!(!String::from_utf8_lossy(&manifest_entry.stderr).contains("failed to open"));

    let removed_alias = stasis(&["run", "--interactive"], &project);
    assert_eq!(removed_alias.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&removed_alias.stderr).contains("unexpected argument"));

    fs::remove_dir_all(parent).ok();
}

#[test]
#[cfg(windows)]
fn state_inspection_sample_browses_state_and_watches_live_runtime() {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");

    let output = stasis(
        &[
            "live",
            "samples/state_inspection/src/main.stasis",
            "--live-script",
            "live.commands",
        ],
        &repository,
    );

    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("state.enemies [4/4]"), "{stdout}");
    assert!(stdout.contains("state: SimulationState"), "{stdout}");
    assert!(
        stdout.contains("memory: 132 bytes; snapshot: 132 bytes"),
        "{stdout}"
    );
    assert!(stdout.contains("state.enemies[1].hp: i32 = 8"), "{stdout}");
    assert!(
        stdout.contains("state.enemies[?hp >= 8]: 2 match(es)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("watching state.score + state.enemies[1].hp = 18"),
        "{stdout}"
    );
    assert!(stdout.contains("session closed"), "{stdout}");
}

#[test]
fn generic_cli_projects_cross_file_metadata_diagnostics_and_recovery() {
    let parent = temp_dir("generic_tooling");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    let created = stasis(&["new", "demo", "--dir", "demo"], &parent);
    assert_eq!(created.status.code(), Some(0));

    fs::write(
        project.join("src/main.stasis"),
        concat!(
            "import \"types.stasis\";\n",
            "global samples: types.Buffer<i32, 4>;\n",
            "function main(): i32 { return types.capacity(samples); }\n",
            "function tick(): i32 { return 0; }\n",
            "function render(): i32 { return 0; }\n",
            "function on_code_swap(): void { return; }\n",
        ),
    )
    .expect("write generic entry");
    fs::write(
        project.join("src/types.stasis"),
        "struct Buffer<T: type, N: i32> { values: T[N]; }\nfunction capacity(self: Buffer<T, N>): i32 { return N; }\n",
    )
    .expect("write generic module");

    let listed = stasis(&["--json", "symbol", "list"], &project);
    assert_eq!(listed.status.code(), Some(0));
    let listed_json = json_stdout(&listed);
    let listed = listed_json["result"]["items"]
        .as_array()
        .expect("symbol list items");
    let buffer = listed
        .iter()
        .find(|item| item["name"] == "Buffer")
        .expect("generic Buffer item");
    assert_eq!(buffer["file"], "src/types.stasis");
    assert_eq!(buffer["generic_parameters"][0]["name"], "T");
    assert_eq!(buffer["generic_parameters"][1]["name"], "N");
    let capacity = listed
        .iter()
        .find(|item| item["name"] == "capacity")
        .expect("generic capacity item");
    assert_eq!(capacity["generic_parameters"][0]["name"], "T");
    assert_eq!(capacity["generic_parameters"][1]["name"], "N");

    let references = stasis(&["--json", "symbol", "references", "capacity"], &project);
    assert_eq!(references.status.code(), Some(0));
    let references_json = json_stdout(&references);
    let references = references_json["result"]["references"]
        .as_array()
        .expect("generic references");
    assert!(references.iter().any(|reference| {
        reference["file"] == "src/types.stasis"
            && reference["source_span"]["start"].as_u64().is_some()
    }));
    assert!(references.iter().any(|reference| {
        reference["file"] == "src/main.stasis"
            && reference["symbol"] == "capacity"
            && reference["source_span"]["end"].as_u64().is_some()
    }));

    let invalid = fs::read_to_string(project.join("src/main.stasis"))
        .expect("read generic entry")
        .replace(
            "types.capacity(samples)",
            "types.capacity::<i32, 4>(samples)",
        );
    fs::write(project.join("src/main.stasis"), invalid).expect("write explicit generic call");
    let checked = stasis(&["--json", "check"], &project);
    assert_eq!(checked.status.code(), Some(1));
    let error = json_stderr(&checked);
    assert_eq!(error["code"], "command_failed");
    let diagnostic = &error["diagnostic"];
    assert!(diagnostic["path"]
        .as_str()
        .is_some_and(|path| path.ends_with("src/main.stasis")));
    assert_eq!(diagnostic["symbol"], "capacity", "{error}");
    assert_eq!(diagnostic["code"], "stasis.explicitGenericCall");
    assert_eq!(diagnostic["related"][0]["symbol"], "capacity");
    assert!(diagnostic["related"][0]["path"]
        .as_str()
        .is_some_and(|path| path.ends_with("src/types.stasis")));

    fs::write(
        project.join("src/main.stasis"),
        concat!(
            "import \"types.stasis\";\n",
            "global samples: types.Buffer<i32, 4>;\n",
            "function main(): i32 { return types.capacity(samples); }\n",
            "function tick(): i32 { return 0; }\n",
            "function render(): i32 { return 0; }\n",
            "function on_code_swap(): void { return; }\n",
        ),
    )
    .expect("restore generic entry");
    let recovered = stasis(&["--json", "check"], &project);
    assert_eq!(recovered.status.code(), Some(0));

    let read = stasis(
        &[
            "--json",
            "symbol",
            "read",
            "capacity",
            "--kind",
            "function",
            "--file",
            "src/types.stasis",
        ],
        &project,
    );
    assert_eq!(read.status.code(), Some(0));
    let source_hash = json_stdout(&read)["result"]["item"]["source_hash"]
        .as_str()
        .expect("capacity source hash")
        .to_string();
    let stale_hash = "0".repeat(64);
    let before = fs::read_to_string(project.join("src/types.stasis")).expect("types before stale");
    let stale = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "capacity",
            "--kind",
            "function",
            "--file",
            "src/types.stasis",
            "--source",
            "function capacity(self: Buffer<T, N>): i32 { return N + 1; }",
            "--expected-source-hash",
            &stale_hash,
        ],
        &project,
    );
    assert_eq!(stale.status.code(), Some(1));
    assert!(json_stderr(&stale)["message"]
        .as_str()
        .unwrap_or_default()
        .contains("stale semantic edit target"));
    assert_eq!(
        fs::read_to_string(project.join("src/types.stasis")).expect("types after stale"),
        before
    );

    let applied = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "capacity",
            "--kind",
            "function",
            "--file",
            "src/types.stasis",
            "--source",
            "function capacity(self: Buffer<T, N>): i32 { return N + 1; }",
            "--expected-source-hash",
            &source_hash,
        ],
        &project,
    );
    assert_eq!(
        applied.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    assert!(fs::read_to_string(project.join("src/types.stasis"))
        .expect("types after apply")
        .contains("return N + 1"));
    fs::remove_dir_all(parent).ok();
}

#[test]
fn semantic_validation_failure_keeps_structured_compiler_diagnostic_provenance() {
    let parent = temp_dir("semantic_diagnostic_provenance");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    let created = stasis(&["new", "demo", "--dir", "demo"], &parent);
    assert_eq!(created.status.code(), Some(0));
    fs::write(
        project.join("src/main.stasis"),
        concat!(
            "import \"types.stasis\";\n",
            "global samples: types.Buffer<i32, 4>;\n",
            "function main(): i32 { return types.capacity(samples); }\n",
            "function tick(): i32 { return 0; }\n",
            "function render(): i32 { return 0; }\n",
            "function on_code_swap(): void { return; }\n",
        ),
    )
    .expect("write semantic entry");
    fs::write(
        project.join("src/types.stasis"),
        "struct Buffer<T: type, N: i32> { values: T[N]; }\nfunction capacity(self: Buffer<T, N>): i32 { return N; }\n",
    )
    .expect("write semantic module");

    let read = stasis(
        &[
            "--json",
            "symbol",
            "read",
            "main",
            "--kind",
            "function",
            "--file",
            "src/main.stasis",
        ],
        &project,
    );
    assert_eq!(read.status.code(), Some(0));
    let source_hash = json_stdout(&read)["result"]["item"]["source_hash"]
        .as_str()
        .expect("main source hash")
        .to_string();
    let invalid_source =
        concat!("function main(): i32 { return types.capacity::<i32, 4>(samples); }");
    let failed = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "main",
            "--kind",
            "function",
            "--file",
            "src/main.stasis",
            "--source",
            invalid_source,
            "--expected-source-hash",
            &source_hash,
            "--no-tests",
        ],
        &project,
    );
    assert_eq!(failed.status.code(), Some(1));
    let error = json_stderr(&failed);
    assert_eq!(error["code"], "command_failed");
    let diagnostic = &error["diagnostic"];
    assert!(
        diagnostic["path"]
            .as_str()
            .is_some_and(|path| path.ends_with("src/main.stasis")),
        "{error}"
    );
    assert_eq!(diagnostic["symbol"], "capacity", "{error}");
    assert_eq!(diagnostic["code"], "stasis.explicitGenericCall", "{error}");
    assert!(diagnostic["start"].as_u64().is_some());
    assert!(diagnostic["end"].as_u64().is_some());
    assert_eq!(diagnostic["related"][0]["symbol"], "capacity");
    assert!(diagnostic["related"][0]["path"]
        .as_str()
        .is_some_and(|path| path.ends_with("src/types.stasis")));
    assert_eq!(
        fs::read_to_string(project.join("src/main.stasis")).expect("read unchanged entry"),
        concat!(
            "import \"types.stasis\";\n",
            "global samples: types.Buffer<i32, 4>;\n",
            "function main(): i32 { return types.capacity(samples); }\n",
            "function tick(): i32 { return 0; }\n",
            "function render(): i32 { return 0; }\n",
            "function on_code_swap(): void { return; }\n",
        )
    );
    fs::remove_dir_all(parent).ok();
}

#[test]
fn semantic_test_update_rejects_explicit_generic_call_without_mutating_file() {
    let parent = temp_dir("semantic_test_diagnostic_provenance");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    let created = stasis(&["new", "demo", "--dir", "demo"], &parent);
    assert_eq!(created.status.code(), Some(0));
    let original = concat!(
        "test `before template`(): bool { return true; }\n",
        "struct Buffer<N: i32> { values: i32[N]; }\n",
        "function capacity(self: Buffer<N>): i32 { return N; }\n",
        "global samples: Buffer<4>;\n",
        "test `generic editor`(): bool { capacity(samples); return true; }\n",
    );
    fs::write(project.join("tests/generic.test.stasis"), original).expect("write generic test");

    let read = stasis(
        &[
            "--json",
            "symbol",
            "read",
            "generic editor",
            "--kind",
            "test",
            "--file",
            "tests/generic.test.stasis",
        ],
        &project,
    );
    assert_eq!(
        read.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    let source_hash = json_stdout(&read)["result"]["item"]["source_hash"]
        .as_str()
        .expect("test source hash")
        .to_string();
    let valid_test = "test `generic editor`(): bool { capacity(samples); return true; }";
    let replacement = "test `generic editor`(): bool { capacity<4>(samples); return true; }";
    let staged = original.replace(valid_test, replacement);
    let failed = stasis(
        &[
            "--json",
            "symbol",
            "update",
            "generic editor",
            "--kind",
            "test",
            "--file",
            "tests/generic.test.stasis",
            "--source",
            replacement,
            "--expected-source-hash",
            &source_hash,
            "--no-tests",
        ],
        &project,
    );
    assert_eq!(failed.status.code(), Some(1));
    let error = json_stderr(&failed);
    assert_eq!(error["diagnostic"]["code"], "stasis.explicitGenericCall");
    assert!(error["diagnostic"]["path"]
        .as_str()
        .is_some_and(|path| path.ends_with("tests/generic.test.stasis")));
    let start = error["diagnostic"]["start"].as_u64().expect("start") as usize;
    let end = error["diagnostic"]["end"].as_u64().expect("end") as usize;
    assert_eq!(&staged[start..end], "capacity");
    let related = &error["diagnostic"]["related"][0];
    let related_start = related["start"].as_u64().expect("related start") as usize;
    let related_end = related["end"].as_u64().expect("related end") as usize;
    assert_eq!(
        &staged[related_start..related_end],
        "function capacity(self: Buffer<N>): i32 "
    );
    assert_eq!(
        fs::read_to_string(project.join("tests/generic.test.stasis"))
            .expect("unchanged generic test"),
        original
    );
    fs::remove_dir_all(parent).ok();
}

#[test]
fn web_package_failure_keeps_structured_compiler_diagnostic_provenance() {
    let parent = temp_dir("web_diagnostic_provenance");
    fs::create_dir_all(&parent).expect("create temp parent");
    let project = parent.join("demo");
    let created = stasis(&["new", "demo", "--dir", "demo"], &parent);
    assert_eq!(created.status.code(), Some(0));
    fs::write(
        project.join("src/main.stasis"),
        concat!(
            "import \"types.stasis\";\n",
            "global samples: types.Buffer<i32, 4>;\n",
            "function main(): i32 { return types.capacity::<i32, 4>(samples); }\n",
            "function tick(): i32 { return 0; }\n",
            "function render(): i32 { return 0; }\n",
        ),
    )
    .expect("write web entry");
    fs::write(
        project.join("src/types.stasis"),
        "struct Buffer<T: type, N: i32> { values: T[N]; }\nfunction capacity(self: Buffer<T, N>): i32 { return N; }\n",
    )
    .expect("write web module");

    let failed = stasis(
        &[
            "--json",
            "package",
            "--target",
            "web",
            "--development-build",
        ],
        &project,
    );
    assert_eq!(failed.status.code(), Some(1));
    let error = json_stderr(&failed);
    assert_eq!(error["code"], "command_failed");
    let diagnostic = &error["diagnostic"];
    assert!(
        diagnostic["path"]
            .as_str()
            .is_some_and(|path| path.ends_with("src/main.stasis")),
        "{error}"
    );
    assert_eq!(diagnostic["symbol"], "capacity", "{error}");
    assert_eq!(diagnostic["code"], "stasis.explicitGenericCall");
    assert!(diagnostic["start"].as_u64().is_some());
    assert!(diagnostic["end"].as_u64().is_some());
    assert_eq!(diagnostic["related"][0]["symbol"], "capacity");
    assert!(diagnostic["related"][0]["path"]
        .as_str()
        .is_some_and(|path| path.ends_with("src/types.stasis")));
    fs::remove_dir_all(parent).ok();
}

fn walk_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).expect("read directory") {
            let path = entry.expect("read entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files
}

fn snapshot_project_bytes(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files = walk_files_without_git(root)
        .into_iter()
        .map(|path| {
            let relative = path
                .strip_prefix(root)
                .expect("snapshot path under root")
                .to_string_lossy()
                .replace('\\', "/");
            (relative, fs::read(path).expect("read snapshot file"))
        })
        .collect::<Vec<_>>();
    files.sort_by(|left, right| left.0.cmp(&right.0));
    files
}

fn walk_files_without_git(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).expect("read snapshot directory") {
            let path = entry.expect("read snapshot entry").path();
            if path.file_name().and_then(|name| name.to_str()) == Some(".git") {
                continue;
            }
            if path.is_dir() {
                pending.push(path);
            } else if path.is_file() {
                files.push(path);
            }
        }
    }
    files
}

#[test]
fn desktop_package_rejects_adapter_for_standalone_guest_and_keeps_plain_standalone() {
    let adapter_project = temp_dir("desktop_adapter_standalone_package");
    let baseline_project = temp_dir("plain_standalone_package_baseline");

    let prepare_project = |project: &Path, name: &str, with_adapter: bool| {
        fs::create_dir_all(project.join("src")).expect("create source directory");
        fs::create_dir_all(project.join("tests")).expect("create tests directory");
        let mut manifest = json!({
            "manifest_version": 3,
            "name": name,
            "entry": "src/main.stasis",
            "tests": "tests",
            "output": "build"
        });
        if with_adapter {
            fs::create_dir_all(project.join("native")).expect("create adapter directory");
            manifest["desktop"] = json!({
                "native_adapter": {
                    "abi_version": 1,
                    "source": "native/adapter.c"
                }
            });
            fs::write(
                project.join("native/adapter.c"),
                concat!(
                    "#include \"stasis_desktop_adapter.h\"\n",
                    "int32_t stasis_desktop_adapter_initialize(const StasisDesktopAdapterContext *context) { return context ? 0 : 1; }\n",
                    "int32_t stasis_desktop_adapter_pump(const StasisDesktopAdapterContext *context) { (void)context; return STASIS_DESKTOP_ADAPTER_PUMP_CONTINUE; }\n",
                    "int32_t stasis_desktop_adapter_on_foreground(const StasisDesktopAdapterContext *context) { (void)context; return 0; }\n",
                    "void stasis_desktop_adapter_shutdown(const StasisDesktopAdapterContext *context) { (void)context; }\n"
                ),
            )
            .expect("write valid adapter source");
        }
        fs::write(
            project.join("stasis.json"),
            serde_json::to_vec_pretty(&manifest).expect("serialize manifest"),
        )
        .expect("write project manifest");
        fs::write(
            project.join("src/main.stasis"),
            "function main(): i32 { return 0; }\n",
        )
        .expect("write standalone guest");
    };

    prepare_project(&adapter_project, "standalone_adapter_probe", true);
    prepare_project(&baseline_project, "standalone_plain_baseline", false);

    let adapter_package = stasis(
        &[
            "--json",
            "package",
            "--target",
            "desktop",
            "--development-build",
        ],
        &adapter_project,
    );
    let adapter_diagnostic = serde_json::from_slice::<Value>(&adapter_package.stderr)
        .ok()
        .and_then(|value| value["message"].as_str().map(str::to_owned));
    let adapter_output_exists = adapter_project
        .join("dist/standalone_adapter_probe-desktop")
        .exists();

    let baseline_package = stasis(
        &[
            "--json",
            "package",
            "--target",
            "desktop",
            "--development-build",
        ],
        &baseline_project,
    );
    let baseline_output_exists = baseline_project
        .join("dist/standalone_plain_baseline-desktop")
        .exists();

    fs::remove_dir_all(&adapter_project).ok();
    fs::remove_dir_all(&baseline_project).ok();

    assert_eq!(
        adapter_package.status.code(),
        Some(1),
        "adapter-enabled standalone package should be rejected; stdout={} stderr={}",
        String::from_utf8_lossy(&adapter_package.stdout),
        String::from_utf8_lossy(&adapter_package.stderr)
    );
    assert!(
        adapter_package.stdout.is_empty(),
        "rejected adapter package should not report success"
    );
    assert_eq!(
        adapter_diagnostic.as_deref(),
        Some("desktop native adapter requires engine-mode guest entrypoints: zero-argument tick() and render"),
        "adapter rejection must identify the missing engine contract"
    );
    assert!(
        !adapter_output_exists,
        "rejected adapter package must not publish a standalone package"
    );
    assert_eq!(
        baseline_package.status.code(),
        Some(0),
        "plain standalone desktop package regressed; stdout={} stderr={}",
        String::from_utf8_lossy(&baseline_package.stdout),
        String::from_utf8_lossy(&baseline_package.stderr)
    );
    assert!(
        baseline_output_exists,
        "plain standalone desktop package was not published"
    );
}

#[test]
fn test_reports_a_trapping_test_by_name_and_runs_the_rest() {
    let project = temp_dir("trapping_test");
    fs::create_dir_all(project.join("src")).expect("source directory");
    fs::create_dir_all(project.join("tests")).expect("test directory");
    fs::write(
        project.join("stasis.json"),
        r#"{"manifest_version":1,"name":"trapping_test","entry":"src/main.stasis","tests":"tests","output":"build"}"#,
    )
    .expect("workspace manifest");
    fs::write(
        project.join("src/main.stasis"),
        "function main(): i32 { return 0; }
",
    )
    .expect("entry source");
    fs::write(
        project.join("tests/main.test.stasis"),
        concat!(
            "global period: i32;
",
            "global values: i32[4];
",
            "function due(tick: i32): bool { return tick % period == 0; }
",
            "test `divides by zero`(): bool { return due(7); }
",
            "test `divides by zero in text`(): string { if (due(7)) { return \"due\"; } return \"\"; }
",
            "test `reads out of bounds`(): bool { return values[period + 9] == 0; }
",
            "test `still runs`(): bool { return period == 0; }
",
        ),
    )
    .expect("test source");

    let tested = stasis(&["--json", "test"], &project);
    assert_eq!(tested.status.code(), Some(1), "{tested:?}");
    let result = &json_stderr(&tested)["result"];
    assert_eq!(result["tests_passed"], 1, "{result}");
    let failures = result["failures"].as_array().expect("failures");
    assert_eq!(failures.len(), 3, "{result}");
    for (failure, (name, cause)) in failures.iter().zip([
        ("divides by zero", "integer division by zero"),
        ("divides by zero in text", "integer division by zero"),
        ("reads out of bounds", "index out of bounds"),
    ]) {
        let failure = failure.as_str().expect("failure text");
        assert!(failure.contains(&format!(":: {name} ::")), "{failure}");
        assert!(failure.contains(cause), "{failure}");
    }

    fs::remove_dir_all(project).ok();
}
