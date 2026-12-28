use clap::{Args, Parser, Subcommand, ValueEnum};
use flate2::{Compression, GzBuilder};
use oxc_allocator::Allocator;
use oxc_codegen::{Codegen, CodegenOptions, CommentOptions};
use oxc_minifier::{
    CompressOptions, MangleOptions, MangleOptionsKeepNames, Minifier, MinifierOptions,
};
use oxc_parser::Parser as JavaScriptParser;
use oxc_span::SourceType;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stasis::{
    load_and_apply_play_data_bindings_for_test, load_packaged_state_data,
    packaged_replay_compatibility, provision_local_certificate, resolve_play_data_binding_paths,
    run_live_in_process_with_data_and_project_configuration,
    run_play_in_process_with_replay_and_project_configuration,
    run_play_in_process_with_window_title_and_project_configuration,
    run_self_host_aot_cli_with_project_configuration,
    run_self_host_aot_cli_with_project_configuration_and_release_asset_transforms, sign_artifacts,
    sign_output_artifact_if_configured, signing_status, verify_artifacts,
    DesktopNativeAdapterConfig, DesktopNetworkMode, LiveRunConfig, PlayReplayConfig,
    ProjectCompilationConfiguration, RecordingAudioDeviceSimulation, SigningOptions,
    StasisTestRunSession, StasisTestRunSummary,
};
use stasis_assets::{
    load_project_asset_manifest, resolve_project_asset_paths, write_asset_package_identity,
    AssetFormat, AssetLimits, AudioEncoding, FontEncoding, SpriteEncoding,
    ASSET_PACKAGE_IDENTITY_PATH, DEFAULT_ASSET_MANIFEST_PATH,
};
use stasis_compiler::backend::aot::AotProcess;
use stasis_compiler::backend::jit::{JitExternProfile, JitProcess};
use stasis_compiler::backend::program_snapshot::{ProgramSnapshot, ProjectConfiguration};
use stasis_compiler::backend::state_migration::MAX_STATE_SNAPSHOT_BYTES;
use stasis_compiler::backend::wasm::{
    WasmProcess, COLLECTION_VIEW_ABI_VERSION, STRING_LITERAL_TABLE_VERSION, WEB_HOST_GLOBALS,
};
use stasis_compiler::backend::ReachabilityPolicy;
use stasis_compiler::frontend::formatter::format_source;
use stasis_compiler::frontend::parser::{
    map_rewritten_test_range_to_original, rewrite_top_level_test_declarations,
};
use stasis_compiler::frontend::types::{TYPE_ID_F32, TYPE_ID_I32};
use stasis_compiler::frontend::workshop::{
    find_workshop_references, find_workshop_symbols, load_workshop_edit_workspace,
    plan_workshop_semantic_edits, workshop_direct_import_files, workshop_reachable_files,
    workshop_source_hash, workshop_source_items, write_workshop_semantic_plan,
    write_workshop_semantic_receipt, WorkshopSemanticEdit, WorkshopSemanticEditBatch,
    WorkshopSemanticEditOperation, WorkshopSemanticEditPlan, WorkshopSourceFile,
    WorkshopSourceItemKind, WorkshopSymbolSelector,
};
use stasis_compiler::SourceDiagnostic;
use stasis_jit::AotTarget;
pub(super) use stasis_runner::live::LiveValidationRequirement as RuntimeValidationRequirement;
use stasis_runner::live::{
    compare_live_validation_values, live_session, LiveCommand, LiveRequest, LiveResponse,
    TerminalBuffer, TerminalInput,
};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zip::System as ZipSystem;
use zip::{write::SimpleFileOptions, CompressionMethod, DateTime as ZipDateTime, ZipWriter};

mod dap;
mod headless;
mod included_libraries;
pub(crate) mod project_settings;
mod record;

use project_settings::{CanonicalTarget, ProjectSettingsManifest, ResolvedProjectSettings};

const MANIFEST_NAME: &str = "stasis.json";
const MANIFEST_VERSION: u32 = 3;
const RELEASE_PROVENANCE_NAME: &str = "stasis_release_provenance.json";
const PACKAGE_PROVENANCE_NAME: &str = "stasis_provenance.json";
const COMPILER_DIAGNOSTIC_PREFIX: &str = "__STASIS_COMPILER_DIAGNOSTIC__:";
const GFX_CMD_NAME: &str = "gfx_cmd";
const GFX_CMD_VERSION: i64 = 8;
const GFX_CMD_LEGACY_VERSION: i64 = 7;
const WINDOWS_DESKTOP_PAYLOAD_DIR: &str = "app";
const MAX_DESKTOP_NATIVE_ADAPTER_SOURCE_BYTES: u64 = 1024 * 1024;
const DESKTOP_NETWORK_ARTIFACTS: &[&str] = &[
    if cfg!(windows) {
        "desktop/network/windows-x86_64/stasis_network.dll.lib"
    } else if cfg!(target_os = "macos") && cfg!(target_arch = "aarch64") {
        "desktop/network/macos-arm64/libstasis_network.dylib"
    } else if cfg!(target_os = "macos") {
        "desktop/network/macos-x86_64/libstasis_network.dylib"
    } else if cfg!(target_arch = "aarch64") {
        "desktop/network/linux-arm64/libstasis_network.so"
    } else {
        "desktop/network/linux-x86_64/libstasis_network.so"
    },
    if cfg!(windows) {
        "desktop/network/windows-x86_64/stasis_network.dll"
    } else if cfg!(target_os = "macos") && cfg!(target_arch = "aarch64") {
        "desktop/network/macos-arm64/libstasis_network.dylib"
    } else if cfg!(target_os = "macos") {
        "desktop/network/macos-x86_64/libstasis_network.dylib"
    } else if cfg!(target_arch = "aarch64") {
        "desktop/network/linux-arm64/libstasis_network.so"
    } else {
        "desktop/network/linux-x86_64/libstasis_network.so"
    },
    "desktop/network/include/stasis_network.h",
];
const MOBILE_NETWORK_REQUIRED_ARTIFACTS: &[&str] = &[
    "mobile/network/include/stasis_network.h",
    "mobile/network/android-arm64/libstasis_network_v1.so",
    "mobile/network/android-x86_64/libstasis_network_v1.so",
];
const MOBILE_NETWORK_OPTIONAL_ARTIFACTS: &[&str] = &[
    "mobile/network/ios-arm64/libstasis_network.a",
    "mobile/network/ios-simulator-arm64/libstasis_network.a",
];
const MOBILE_RUNTIME_FILES: &[&str] = &[
    "CMakeLists.txt",
    "MINIMP3-LICENSE.txt",
    "minimp3.h",
    "minimp3_ex.h",
    "cJSON.c",
    "cJSON.h",
    "stasis_svg.cpp",
    "stasis_svg.h",
    "stasis_display_scale.h",
    "stasis_desktop_adapter.h",
    "stasis_desktop_adapter_links.cmake",
    "stasis_asset_path.h",
    "stasis_render_contract.h",
    "stasis_renderer_lifecycle.h",
    "stasis_performance_metrics.h",
    "stasis_package_provenance_reader.h",
    "stasis_audio_assets.c",
    "stasis_audio_assets.h",
    "stasis_recording_audio.h",
    "stasis_graphics.c",
    "stasis_scene3d.h",
    "stasis_scene3d.c",
    "stasis_scene3d_software.c",
    "stasis_scene3d_d3d11.cpp",
    "stasis_scene3d_gles.c",
    "stasis_scene3d_metal.m",
    "stasis_mixed_quad_planner.h",
    "stasis_sprite_atlas_policy.h",
    "stasis_image_writer.c",
    "stasis_image_writer.h",
    "stasis_runner.manifest",
    "stasis_runner_macos.plist.in",
    "stasis_mobile_aot_runtime.c",
    "stasis_mobile_aot_runtime.h",
    "stasis_mobile_runtime.c",
    "stasis_mobile_runtime.h",
    "stasis_replay_consumer.c",
    "stasis_replay_consumer.h",
    "stasis_network_join_card.h",
    "stasis_platform_storage.c",
    "stasis_platform_storage.h",
    "stasis_platform_services.c",
    "stasis_platform_services.h",
    "stb_truetype.h",
    "stb_image.h",
    "stasis_image_formats.h",
    "stasis_image_jpg.c",
    "stasis_image_webp.c",
    "stasis_image_decoders.cmake",
    "LIBWEBP-LICENSE.txt",
];
const MOBILE_RUNTIME_DIRS: &[&str] = &["third_party/thorvg"];
const PROJECT_AGENT_GUIDE: &str = include_str!("../../../docs/agent_workflow.md");
const PROJECT_CLAUDE_GUIDE: &str = "# CLAUDE.md\n\n@AGENTS.md\n";
const PROJECT_ARCHITECTURE_GUIDE: &str = include_str!("../../../docs/project_architecture.md");
const PROJECT_ARCHITECTURE_NAME: &str = "PROJECT_ARCHITECTURE.md";
const PROJECT_LOCAL_VALIDATION_GUIDE: &str =
    include_str!("../templates/local-validation/agent-guidance.md");
const PROJECT_GIT_ATTRIBUTES: &str = r#"* text=auto eol=lf
*.bat text eol=crlf
*.cmd text eol=crlf
*.stasis text eol=lf
*.png -text
*.jpg -text
*.jpeg -text
*.gif -text
*.webp -text
*.bmp -text
*.ico -text
*.tif -text
*.tiff -text
*.avif -text
*.wav -text
*.mp3 -text
*.ogg -text
*.flac -text
*.aac -text
*.m4a -text
*.opus -text
*.mp4 -text
*.mov -text
*.avi -text
*.webm -text
*.pdf -text
*.ttf -text
*.otf -text
*.woff -text
*.woff2 -text
*.eot -text
*.zip -text
*.gz -text
*.7z -text
*.tar -text
*.bin -text
*.dat -text
*.exe -text
*.dll -text
*.so -text
*.dylib -text
*.a -text
*.lib -text
*.obj -text
*.o -text
*.wasm -text
*.class -text
*.jar -text
*.[sS][vV][gG] text eol=lf
"#;
const PROJECT_EDITOR_CONFIG: &str =
    "root = true\n\n[*]\nend_of_line = lf\ninsert_final_newline = true\n";
const PROJECT_GIT_IGNORE: &str = r#"# Track vendor/stasis/stdlib and vendor/stasis/docs together.
.stasis/
.stasis_cache/
artifacts/
build/
dist/
"#;
const KNOWLEDGE_FILES: &[&str] = &[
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
    "geometry-and-collision.md",
    "display-and-coordinate-spaces.md",
    "loading-screens.md",
    "media/loading-screen/success.mp4",
    "media/loading-screen/failure.mp4",
    "media/loading-screen/loading.png",
    "media/loading-screen/progress.png",
    "media/loading-screen/gameplay.png",
    "media/loading-screen/error.png",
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
const DEFAULT_PROJECT_SOURCE: &str = r#"import "/vendor/stasis/stdlib/stdlib.stasis";
import "/vendor/stasis/stdlib/graphics.stasis";
import "/vendor/stasis/stdlib/ui_single_pass.stasis";

struct GameState {
    ticks: i32;
}

global state: GameState;

function main(): i32 {
    state.ticks = 0;
    return 0;
}

function @effects(state) tick(): i32 {
    state.ticks += 1;
    return 0;
}

function @effects(graphics) render(): i32 {
    clear(0.05, 0.07, 0.10, 1.0);
    return 0;
}
"#;
const DEFAULT_ASSET_MANIFEST: &str = r#"{
  "schema": "stasis-assets",
  "version": 1,
  "assets": []
}
"#;
const PROJECT_VSCODE_SETTINGS: &str = r#"{
  "[stasis]": {
    "editor.defaultFormatter": "stasislang.stasis",
    "editor.formatOnSave": true
  }
}
"#;
const PROJECT_VSCODE_EXTENSIONS: &str = r#"{
  "recommendations": [
    "stasislang.stasis"
  ]
}
"#;
const TARGET_BUILD_HELP: &str = r#"Build targets:
  Windows, Linux, or macOS (current host)
    stasis build --mode release
    stasis package --target desktop

  Web (WebAssembly browser bundle)
    stasis package --target web

  Android devices (64-bit ARM app project)
    stasis package-mobile --target android-arm64

  Android emulator (x86-64 test app project)
    stasis package-mobile --target android-x86_64 --development-build

  iPhone and iPad (64-bit ARM app project)
    stasis package-mobile --target ios-arm64

  iPhone and iPad simulator (64-bit ARM development project)
    stasis package-mobile --target ios-simulator-arm64 --development-build

Desktop builds target the operating system running stasis. Web output is a static bundle to
serve over HTTP. Mobile commands create Gradle or Xcode projects for final SDK builds; source
toolchains create local release packages when official provenance is absent.

Manifest v2 project settings and manifest v3 included libraries use exact canonical targets: web, windows-x86_64,
windows-arm64, linux-x86_64, linux-arm64, macos-x86_64, macos-arm64,
android-arm64, android-x86_64, ios-arm64, and ios-simulator-arm64. See docs/toolchain_cli.md."#;
const COMMANDS: &[&str] = &[
    "new",
    "init",
    "fmt",
    "format",
    "check",
    "test",
    "validate",
    "run",
    "record",
    "lsp",
    "dap",
    "live",
    "build",
    "package",
    "package-mobile",
    "prepare",
    "signing",
    "inspect",
    "replay",
    "verify",
    "version",
    "editor-info",
    "env",
    "vendor",
    "symbol",
    "help",
    "__validate-runtime",
];

#[derive(Debug, Parser)]
#[command(
    name = "stasis",
    version,
    about = "The batteries-included Stasis toolchain",
    long_about = "Create, format, check, test, run, live-edit, build, inspect, and package Stasis projects without invoking Cargo.",
    after_help = TARGET_BUILD_HELP
)]
struct ToolchainCli {
    #[arg(
        long,
        global = true,
        help = "Emit one deterministic JSON result object"
    )]
    json: bool,

    #[arg(
        long,
        global = true,
        value_name = "PATH",
        help = "Use this project or project directory"
    )]
    workspace: Option<PathBuf>,

    #[command(subcommand)]
    command: ToolchainCommand,
}

#[derive(Debug, Subcommand)]
enum ToolchainCommand {
    /// Create a project in a new directory.
    New {
        name: String,
        #[arg(long, value_name = "PATH")]
        dir: Option<PathBuf>,
        /// Android application id (default: org.stasis.<name>).
        #[arg(long, value_name = "ID")]
        android_id: Option<String>,
        /// Android screen orientation.
        #[arg(
            long,
            value_name = "ORIENTATION",
            value_parser = ["unspecified", "sensorLandscape", "sensorPortrait", "fullSensor"]
        )]
        orientation: Option<String>,
    },
    /// Initialize a project in an existing directory.
    Init {
        #[arg(default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        name: Option<String>,
    },
    /// Apply the canonical Stasis source layout.
    #[command(visible_alias = "format")]
    Fmt {
        #[arg(long)]
        check: bool,
        /// Read source from stdin and write the formatted source to stdout.
        #[arg(long, conflicts_with_all = ["check", "paths"])]
        stdin: bool,
        #[arg(value_name = "PATH")]
        paths: Vec<PathBuf>,
    },
    /// Parse, analyze, and JIT-compile the project without running it.
    Check,
    /// Run project tests in one isolated JIT session.
    Test {
        #[arg(value_name = "PATH")]
        path: Option<PathBuf>,
    },
    /// Boot a fresh isolated runtime and validate one scalar requirement.
    Validate {
        path: String,
        op: String,
        value: String,
        #[arg(long, default_value_t = 0)]
        frames: u32,
        #[arg(long, default_value = "main")]
        setup: String,
        #[arg(long, default_value = "tick")]
        tick: String,
        #[arg(long, default_value = "render")]
        render: String,
        /// Simulate deterministic callback/refusal behavior from a versioned JSON profile.
        #[arg(long, value_name = "PATH")]
        audio_device_profile: Option<PathBuf>,
    },
    #[command(name = "__validate-runtime", hide = true)]
    ValidateRuntime {
        #[arg(long, default_value_t = 0)]
        frames: u32,
        #[arg(long)]
        requirements_json: String,
        #[arg(long, default_value = "main")]
        setup: String,
        #[arg(long, default_value = "tick")]
        tick: String,
        #[arg(long, default_value = "render")]
        render: String,
        #[arg(long, value_name = "PATH")]
        audio_device_profile: Option<PathBuf>,
    },
    /// JIT-compile and run main() in the headless toolchain runtime.
    Run {
        /// Recompile and rerun when project .stasis files change.
        #[arg(long)]
        watch: bool,
        /// Explicitly select the headless runtime (currently the default).
        #[arg(long)]
        headless: bool,
        /// Execute exactly this many simulation ticks after main().
        #[arg(long, default_value_t = 0, value_name = "COUNT")]
        ticks: u64,
        /// Run bounded ticks without wall-clock pacing (headless only).
        #[arg(long)]
        fast_forward: bool,
    },
    /// Render a deterministic PNG sequence, MP4, or audio-only MP3 recording.
    Record {
        #[command(flatten)]
        args: record::RecordArgs,
    },
    /// Run the persistent Stasis language server.
    Lsp {
        /// Communicate with the editor over standard input and output.
        #[arg(long)]
        stdio: bool,
    },
    /// Run the Stasis debug adapter over the Debug Adapter Protocol.
    Dap {
        /// Communicate with the editor over standard input and output.
        #[arg(long)]
        stdio: bool,
    },
    /// Run a graphical live workspace over scripted commands or standard input.
    Live {
        /// Override the entry declared in stasis.json.
        #[arg(value_name = "ENTRY")]
        entry: Option<PathBuf>,
        /// Override the watched directory; defaults to the entry file's parent.
        #[arg(long, value_name = "PATH")]
        watch_dir: Option<PathBuf>,
        /// Override the project data and struct-metadata files.
        #[arg(long, num_args = 2, value_names = ["DATA_PATH", "STRUCT_META_PATH"])]
        data_bind: Vec<PathBuf>,
        /// Read live commands from a deterministic script.
        #[arg(long, value_name = "PATH", required_unless_present = "live_stdio")]
        live_script: Option<PathBuf>,
        /// Emit versioned live response envelopes as JSON lines.
        #[arg(long)]
        live_json: bool,
        /// Read live commands from stdin and emit response envelopes as JSON lines.
        #[arg(long, conflicts_with = "live_script")]
        live_stdio: bool,
        /// Restrict live control to the supervisor's private bounded pipe protocol.
        #[arg(long, requires = "live_stdio")]
        supervised_live: bool,
        /// Retain supervised captures and peer receipts under this private run directory.
        #[arg(long, value_name = "PATH", requires = "supervised_live")]
        evidence_root: Option<PathBuf>,
        #[arg(long, default_value_t = 16_000)]
        tick_sleep_us: u64,
        #[arg(long)]
        ticks: Option<u64>,
    },
    /// Build the project for development or as a release executable.
    Build {
        #[arg(long, value_enum, default_value_t = BuildMode::Release)]
        mode: BuildMode,
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
        /// Select optional, required, or automatic Windows signing behavior.
        #[arg(long, value_enum, default_value_t = SigningSelection::Auto)]
        signing: SigningSelection,
    },
    /// Assemble a distributable desktop or mobile directory.
    Package {
        #[arg(long, value_enum, default_value_t = PackageTarget::Desktop)]
        target: PackageTarget,
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
        /// Select the Web portal adapter profile.
        #[arg(long, value_enum)]
        portal_profile: Option<WebPortalProvider>,
        /// Set the public game ID for GameMonetize or GameDistribution.
        #[arg(long, value_name = "ID")]
        portal_game_id: Option<String>,
        /// Force a visibly labeled development package.
        #[arg(long)]
        development_build: bool,
        /// Select optional, required, or automatic Windows signing behavior.
        #[arg(long, value_enum, default_value_t = SigningSelection::Auto)]
        signing: SigningSelection,
    },
    /// Assemble a release-only Android or iOS app project around one AOT game.
    PackageMobile {
        #[arg(long, value_enum)]
        target: MobilePackageTarget,
        #[arg(long, value_name = "PATH")]
        entry: Option<PathBuf>,
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
        /// Force a visibly labeled development package.
        #[arg(long)]
        development_build: bool,
        /// Select named Stasis functions for bounded mobile AOT profiling.
        #[arg(long, value_delimiter = ',', value_name = "NAME[,NAME...]")]
        profile_functions: Vec<String>,
        #[arg(long, default_value_t = 120)]
        profile_warmup_frames: u32,
        #[arg(long, default_value_t = 300)]
        profile_sample_frames: u32,
    },
    /// Inspect and operate the repository-owned Windows signing policy.
    Signing {
        #[command(subcommand)]
        command: SigningCommand,
    },
    /// Report compiler-owned state memory, layout, and mobile budget information.
    Inspect {
        /// Inspect compiler state (default) or the resolved included-library set.
        #[arg(value_enum)]
        subject: Option<InspectSubject>,
        /// Exact canonical target for library resolution.
        #[arg(long, value_name = "CANONICAL-TARGET")]
        target: Option<String>,
        /// Project the byte impact of a collection capacity change (PATH=COUNT).
        #[arg(long = "capacity", value_name = "PATH=COUNT")]
        capacities: Vec<String>,
        /// Mobile snapshot budget used for deterministic warnings.
        #[arg(long, default_value_t = MAX_STATE_SNAPSHOT_BYTES as u64)]
        mobile_budget_bytes: u64,
    },
    /// Replay one recorded HostFrame-diff session through tick and render.
    Replay {
        #[arg(value_name = "RECORDING")]
        recording: PathBuf,
        /// Override the manifest entry with a project-relative .stasis file.
        #[arg(long, value_name = "ENTRY")]
        entry: Option<PathBuf>,
        #[arg(long, default_value_t = 16_000)]
        tick_sleep_us: u64,
    },
    /// Replay verification is reserved until the replay runtime lands.
    Verify,
    /// Print the installed toolchain version.
    Version,
    /// Report the editor protocols and the sibling graphics runtime identity.
    EditorInfo,
    /// Print toolchain, workspace, cache, and offline capability information.
    Env,
    /// Inspect or update the checked-in Stasis vendor snapshot.
    Vendor {
        #[command(subcommand)]
        command: VendorCommand,
    },
    /// Materialize the selected toolchain standard library cache.
    Prepare,
    /// Find and transactionally edit compiler-owned semantic symbols.
    Symbol {
        #[command(subcommand)]
        command: SymbolCommand,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
enum InspectSubject {
    Libraries,
}

#[derive(Debug, Subcommand)]
enum VendorCommand {
    /// Compare the checked-in snapshot with its manifest and this executable.
    Status,
    /// Atomically update stdlib and offline vendor/stasis/docs from this toolchain.
    Update,
}

#[derive(Debug, Subcommand)]
enum SigningCommand {
    /// Report deterministic signer discovery and credential configuration status.
    Status,
    /// Explicitly provision a non-exportable CurrentUser development certificate.
    Provision,
    /// Sign explicit executable or toolchain artifact paths.
    Sign {
        #[arg(value_name = "ARTIFACT", required = true)]
        artifacts: Vec<PathBuf>,
        #[arg(long, value_name = "PATH")]
        tool: Option<PathBuf>,
        #[arg(long, value_name = "PATH")]
        certificate: Option<PathBuf>,
        #[arg(long, value_name = "THUMBPRINT")]
        thumbprint: Option<String>,
        #[arg(long, value_name = "URL")]
        timestamp_url: Option<String>,
    },
    /// Verify Authenticode signatures on explicit artifact paths.
    Verify {
        #[arg(value_name = "ARTIFACT", required = true)]
        artifacts: Vec<PathBuf>,
        #[arg(long, value_name = "PATH")]
        tool: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum SymbolCommand {
    /// List symbols in deterministic source order.
    List {
        #[arg(long)]
        query: Option<String>,
        #[arg(long, value_enum)]
        kind: Option<SymbolKindArg>,
        #[arg(long)]
        file: Vec<String>,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long, default_value_t = 0)]
        page: usize,
        #[arg(long, default_value_t = 32)]
        limit: usize,
    },
    /// Find symbol metadata without returning its source.
    Find(SymbolSelectorArgs),
    /// Read one unambiguous symbol and its source.
    Read(SymbolSelectorArgs),
    /// Find compact definitions, reads, writes, and calls for a symbol or field.
    References {
        symbol: String,
        #[arg(long, default_value_t = 128)]
        limit: usize,
    },
    /// Add one declaration to an existing imported file.
    Add {
        #[command(flatten)]
        target: RequiredSymbolTargetArgs,
        #[arg(
            long,
            value_name = "SOURCE",
            conflicts_with = "source_file",
            required_unless_present = "source_file"
        )]
        source: Option<String>,
        #[arg(long, value_name = "PATH", conflicts_with = "source")]
        source_file: Option<PathBuf>,
        #[command(flatten)]
        options: SymbolEditOptions,
    },
    /// Replace one existing declaration.
    Update {
        #[command(flatten)]
        target: SymbolSelectorArgs,
        #[arg(
            long,
            value_name = "SOURCE",
            conflicts_with = "source_file",
            required_unless_present = "source_file"
        )]
        source: Option<String>,
        #[arg(long, value_name = "PATH", conflicts_with = "source")]
        source_file: Option<PathBuf>,
        #[arg(long)]
        expected_source_hash: Option<String>,
        #[command(flatten)]
        options: SymbolEditOptions,
    },
    /// Delete one existing declaration.
    Delete {
        #[command(flatten)]
        target: SymbolSelectorArgs,
        #[arg(long)]
        expected_source_hash: Option<String>,
        #[command(flatten)]
        options: SymbolEditOptions,
    },
    /// Preview or apply a shared semantic-edit request JSON file.
    Apply {
        #[arg(long, value_name = "PATH")]
        request: PathBuf,
        #[command(flatten)]
        options: SymbolEditOptions,
    },
    /// Revert a previously applied semantic-edit receipt.
    Revert {
        #[arg(long, value_name = "PATH")]
        receipt: PathBuf,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        no_tests: bool,
    },
}

impl SymbolCommand {
    fn is_read_only(&self) -> bool {
        matches!(
            self,
            Self::List { .. } | Self::Find(_) | Self::Read(_) | Self::References { .. }
        )
    }
}

#[derive(Debug, Clone, Args)]
struct SymbolSelectorArgs {
    name: String,
    #[arg(long, value_enum)]
    kind: Option<SymbolKindArg>,
    #[arg(long)]
    file: Option<String>,
    #[arg(long)]
    owner: Option<String>,
    #[arg(long)]
    signature: Option<String>,
}

#[derive(Debug, Clone, Args)]
struct RequiredSymbolTargetArgs {
    name: String,
    #[arg(long, value_enum)]
    kind: SymbolKindArg,
    #[arg(long)]
    file: String,
    #[arg(long)]
    owner: Option<String>,
    #[arg(long)]
    signature: Option<String>,
}

#[derive(Debug, Clone, Args)]
struct SymbolEditOptions {
    /// Validate and report the edit without writing files.
    #[arg(long)]
    dry_run: bool,
    /// Skip project tests after compiler validation.
    #[arg(long)]
    no_tests: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SymbolKindArg {
    Imports,
    Globals,
    Struct,
    Function,
    Test,
}

impl From<SymbolKindArg> for WorkshopSourceItemKind {
    fn from(value: SymbolKindArg) -> Self {
        match value {
            SymbolKindArg::Imports => Self::Imports,
            SymbolKindArg::Globals => Self::Globals,
            SymbolKindArg::Struct => Self::Struct,
            SymbolKindArg::Function => Self::Function,
            SymbolKindArg::Test => Self::Test,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum BuildMode {
    Dev,
    Release,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SigningSelection {
    Auto,
    Optional,
    Required,
}

impl SigningSelection {
    fn env_value(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Optional => Some("optional"),
            Self::Required => Some("required"),
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum PackageTarget {
    Desktop,
    Web,
    AndroidArm64,
    #[value(name = "android-x86_64")]
    AndroidX86_64,
    IosArm64,
    IosSimulatorArm64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ValueEnum)]
#[serde(rename_all = "lowercase")]
enum WebPortalProvider {
    None,
    Crazygames,
    Gamemonetize,
    Gamedistribution,
    Poki,
}

impl WebPortalProvider {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Crazygames => "crazygames",
            Self::Gamemonetize => "gamemonetize",
            Self::Gamedistribution => "gamedistribution",
            Self::Poki => "poki",
        }
    }

    fn requires_game_id(self) -> bool {
        matches!(self, Self::Gamemonetize | Self::Gamedistribution)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct WebPortalManifest {
    provider: WebPortalProvider,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    game_id: Option<String>,
}

impl WebPortalManifest {
    fn none() -> Self {
        Self {
            provider: WebPortalProvider::None,
            game_id: None,
        }
    }

    fn validate(&self) -> Result<(), String> {
        match (self.provider.requires_game_id(), self.game_id.as_deref()) {
            (true, None) => Err(format!(
                "web.portal.provider '{}' requires a public game_id",
                self.provider.as_str()
            )),
            (true, Some(game_id)) => validate_web_portal_game_id(game_id),
            (false, Some(_)) => Err(format!(
                "web.portal.provider '{}' does not accept a game ID",
                self.provider.as_str()
            )),
            (false, None) => Ok(()),
        }
    }
}

fn validate_web_portal_game_id(game_id: &str) -> Result<(), String> {
    if game_id.is_empty()
        || game_id.len() > 128
        || !game_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(
            "portal game ID must contain 1 to 128 ASCII letters, numbers, underscores, or hyphens"
                .to_string(),
        );
    }
    Ok(())
}

fn resolve_web_portal_profile(
    target: PackageTarget,
    manifest: Option<&WebPortalManifest>,
    cli_provider: Option<WebPortalProvider>,
    cli_game_id: Option<&str>,
) -> Result<WebPortalManifest, String> {
    let has_cli_options = cli_provider.is_some() || cli_game_id.is_some();
    if !matches!(target, PackageTarget::Web) {
        if has_cli_options {
            return Err("portal options are only supported for --target web".to_string());
        }
        return Ok(WebPortalManifest::none());
    }

    if let Some(game_id) = cli_game_id {
        validate_web_portal_game_id(game_id)?;
        if cli_provider.is_none() && manifest.is_none() {
            return Err("--portal-game-id requires a manifest profile".to_string());
        }
    }

    let provider = cli_provider
        .or_else(|| manifest.map(|profile| profile.provider))
        .unwrap_or(WebPortalProvider::None);
    let inherited_game_id = manifest
        .filter(|profile| profile.provider == provider)
        .and_then(|profile| profile.game_id.clone());
    let game_id = if provider.requires_game_id() {
        if let Some(game_id) = cli_game_id {
            Some(game_id.to_string())
        } else if let Some(game_id) = inherited_game_id {
            Some(game_id)
        } else {
            return Err(format!(
                "portal profile '{}' requires --portal-game-id unless the same provider has a manifest game_id",
                provider.as_str()
            ));
        }
    } else {
        if cli_game_id.is_some() {
            return Err(format!(
                "portal profile '{}' does not accept a game ID",
                provider.as_str()
            ));
        }
        None
    };
    let profile = WebPortalManifest { provider, game_id };
    profile.validate()?;
    Ok(profile)
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum MobilePackageTarget {
    AndroidArm64,
    #[value(name = "android-x86_64")]
    AndroidX86_64,
    IosArm64,
    IosSimulatorArm64,
}

impl MobilePackageTarget {
    fn package_target(self) -> PackageTarget {
        match self {
            Self::AndroidArm64 => PackageTarget::AndroidArm64,
            Self::AndroidX86_64 => PackageTarget::AndroidX86_64,
            Self::IosArm64 => PackageTarget::IosArm64,
            Self::IosSimulatorArm64 => PackageTarget::IosSimulatorArm64,
        }
    }
}

impl PackageTarget {
    fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Web => "web",
            Self::AndroidArm64 => "android-arm64",
            Self::AndroidX86_64 => "android-x86_64",
            Self::IosArm64 => "ios-arm64",
            Self::IosSimulatorArm64 => "ios-simulator-arm64",
        }
    }

    fn is_android(self) -> bool {
        matches!(self, Self::AndroidArm64 | Self::AndroidX86_64)
    }

    fn is_mobile(self) -> bool {
        matches!(
            self,
            Self::AndroidArm64 | Self::AndroidX86_64 | Self::IosArm64 | Self::IosSimulatorArm64
        )
    }

    fn android_abi(self) -> Option<&'static str> {
        match self {
            Self::AndroidArm64 => Some("arm64-v8a"),
            Self::AndroidX86_64 => Some("x86_64"),
            Self::Desktop | Self::Web | Self::IosArm64 | Self::IosSimulatorArm64 => None,
        }
    }

    fn canonical(self) -> CanonicalTarget {
        match self {
            Self::Desktop => CanonicalTarget::host(),
            Self::Web => CanonicalTarget::Web,
            Self::AndroidArm64 => CanonicalTarget::AndroidArm64,
            Self::AndroidX86_64 => CanonicalTarget::AndroidX86_64,
            Self::IosArm64 => CanonicalTarget::IosArm64,
            Self::IosSimulatorArm64 => CanonicalTarget::IosSimulatorArm64,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct ProjectManifest {
    manifest_version: u32,
    name: String,
    entry: String,
    tests: String,
    output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stdlib: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vendor: Option<VendorManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    android: Option<AndroidProjectManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    desktop: Option<DesktopProjectManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capabilities: Option<ProjectCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    web: Option<WebProjectManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    graphics: Option<GraphicsProjectManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings: Option<ProjectSettingsManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    libraries: Option<included_libraries::LibrariesManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    release: Option<ReleaseProjectManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    assets: Option<ProjectAssetsManifest>,
}

/// `stasis.json` asset settings for manifest-free projects.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct ProjectAssetsManifest {
    /// Screen envelope used to shrink PNG masters to their load size at build time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display: Option<stasis_assets::AssetDisplay>,
    /// Per-target image transcoding; validated by `stasis_assets::parse_transcode_targets`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    targets: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct ReleaseProjectManifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    font_subsetting: Option<crate::release_assets::ReleaseFontSubsettingManifest>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct DesktopProjectManifest {
    native_adapter: DesktopNativeAdapterConfig,
}

#[derive(Debug, Clone, Deserialize)]
struct LegacyProjectManifest {
    manifest_version: u32,
    name: String,
    entry: String,
    tests: String,
    output: String,
    #[serde(default)]
    stdlib: Option<String>,
    #[serde(default)]
    vendor: Option<LegacyVendorManifest>,
    #[serde(default)]
    android: Option<LegacyAndroidProjectManifest>,
    #[serde(default)]
    capabilities: Option<LegacyProjectCapabilities>,
    #[serde(default)]
    web: Option<LegacyWebProjectManifest>,
    #[serde(default)]
    graphics: Option<GraphicsProjectManifest>,
}

#[derive(Debug, Clone, Deserialize)]
struct LegacyProjectCapabilities {
    #[serde(default)]
    network: bool,
    #[serde(default)]
    network_client: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct LegacyWebProjectManifest {
    #[serde(default)]
    entry: String,
    #[serde(default)]
    replay: bool,
    #[serde(default)]
    loading_font: Option<String>,
    #[serde(default)]
    viewport: Option<LegacyWebViewportManifest>,
    #[serde(default, deserialize_with = "deserialize_optional_json_value")]
    atlas_budget_bytes: Option<Value>,
    #[serde(default)]
    portal: Option<WebPortalManifest>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
struct LegacyWebViewportManifest {
    width: u32,
    height: u32,
}

#[derive(Debug, Clone, Deserialize)]
struct LegacyVendorManifest {
    stasis: LegacyStasisVendorManifest,
}

#[derive(Debug, Clone, Deserialize)]
struct LegacyStasisVendorManifest {
    release_id: String,
    sha256: String,
    #[serde(default)]
    hash_version: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
struct LegacyAndroidProjectManifest {
    application_id: String,
    label: String,
    orientation: String,
    version_code: u32,
    version_name: String,
    #[serde(default)]
    launcher_resources: Option<String>,
}

impl From<LegacyProjectManifest> for ProjectManifest {
    fn from(value: LegacyProjectManifest) -> Self {
        Self {
            manifest_version: value.manifest_version,
            name: value.name,
            entry: value.entry,
            tests: value.tests,
            output: value.output,
            stdlib: value.stdlib,
            vendor: value.vendor.map(|vendor| VendorManifest {
                stasis: StasisVendorManifest {
                    release_id: vendor.stasis.release_id,
                    sha256: vendor.stasis.sha256,
                    hash_version: vendor.stasis.hash_version,
                },
            }),
            android: value.android.map(|android| AndroidProjectManifest {
                application_id: android.application_id,
                label: android.label,
                orientation: android.orientation,
                version_code: android.version_code,
                version_name: android.version_name,
                launcher_resources: android.launcher_resources,
            }),
            desktop: None,
            capabilities: value.capabilities.map(|capabilities| ProjectCapabilities {
                network: capabilities.network,
                network_client: capabilities.network_client,
            }),
            web: value.web.map(|web| WebProjectManifest {
                entry: web.entry,
                replay: web.replay,
                loading_font: web.loading_font,
                viewport: web.viewport.map(|viewport| WebViewportManifest {
                    width: viewport.width,
                    height: viewport.height,
                }),
                atlas_budget_bytes: web.atlas_budget_bytes,
                portal: web.portal,
            }),
            graphics: value.graphics,
            settings: None,
            libraries: None,
            release: None,
            assets: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
struct ProjectCapabilities {
    #[serde(default)]
    network: bool,
    #[serde(default)]
    network_client: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct WebProjectManifest {
    #[serde(default)]
    entry: String,
    #[serde(default)]
    replay: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    loading_font: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    viewport: Option<WebViewportManifest>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_json_value",
        skip_serializing_if = "Option::is_none"
    )]
    atlas_budget_bytes: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    portal: Option<WebPortalManifest>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
struct GraphicsProjectManifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sprite_atlas_page_size: Option<Value>,
    /// Native hosts give back sprite growth that draws no longer need.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    shrink_unused_sprites: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct WebViewportManifest {
    width: u32,
    height: u32,
}

const DEFAULT_WEB_VIEWPORT: WebViewportManifest = WebViewportManifest {
    width: 640,
    height: 360,
};
const WEB_VIEWPORT_MAX_DIMENSION: u32 = 8192;
const DEFAULT_SPRITE_ATLAS_PAGE_SIZE: u32 = 2048;
const MIN_SPRITE_ATLAS_PAGE_SIZE: u32 = 256;
const MAX_SPRITE_ATLAS_PAGE_SIZE: u32 = 4096;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct VendorManifest {
    stasis: StasisVendorManifest,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct StasisVendorManifest {
    release_id: String,
    sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hash_version: Option<u32>,
}

impl StasisVendorManifest {
    fn hash_version(&self) -> u32 {
        self.hash_version.unwrap_or(VENDOR_HASH_VERSION_LEGACY_RAW)
    }
}

const VENDOR_HASH_VERSION_LEGACY_RAW: u32 = 1;
const VENDOR_HASH_VERSION_CANONICAL_LF: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct AndroidProjectManifest {
    application_id: String,
    label: String,
    orientation: String,
    version_code: u32,
    version_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launcher_resources: Option<String>,
}

fn validate_desktop_native_adapter(adapter: &DesktopNativeAdapterConfig) -> Result<(), String> {
    if adapter.abi_version != 1 {
        return Err(format!(
            "desktop.native_adapter.abi_version must be 1 (found {})",
            adapter.abi_version
        ));
    }
    validate_relative_path("desktop.native_adapter.source", &adapter.source)?;
    if adapter.source.extension().and_then(|value| value.to_str()) != Some("c") {
        return Err("desktop.native_adapter.source must name one .c source file".to_string());
    }
    let link_count = adapter.system_links.windows.len()
        + adapter.system_links.linux.len()
        + adapter.system_links.macos.len();
    if link_count > 8 {
        return Err("desktop.native_adapter.system_links permits at most 8 entries".to_string());
    }
    fn reject_duplicates<T: Copy + Ord>(values: &[T], field: &str) -> Result<(), String> {
        let unique = values.iter().copied().collect::<BTreeSet<_>>();
        if unique.len() != values.len() {
            return Err(format!(
                "desktop.native_adapter.system_links.{field} must not contain duplicates"
            ));
        }
        Ok(())
    }
    reject_duplicates(&adapter.system_links.windows, "windows")?;
    reject_duplicates(&adapter.system_links.linux, "linux")?;
    reject_duplicates(&adapter.system_links.macos, "macos")?;
    Ok(())
}

impl ProjectManifest {
    fn uses_included_libraries(&self) -> bool {
        self.manifest_version >= 3 && self.libraries.is_some()
    }

    fn new(name: String) -> Self {
        Self {
            manifest_version: MANIFEST_VERSION,
            name,
            entry: "src/main.stasis".to_string(),
            tests: "tests".to_string(),
            output: "build".to_string(),
            stdlib: None,
            vendor: None,
            android: None,
            desktop: None,
            capabilities: None,
            web: None,
            graphics: None,
            settings: None,
            libraries: None,
            release: None,
            assets: None,
        }
    }

    fn validate(&self) -> Result<(), String> {
        if !(1..=MANIFEST_VERSION).contains(&self.manifest_version) {
            return Err(format!(
                "unsupported manifest_version {}; expected 1..={}",
                self.manifest_version, MANIFEST_VERSION
            ));
        }
        if self.manifest_version == 1 && self.settings.is_some() {
            return Err("project settings require manifest_version 2".to_string());
        }
        if self.manifest_version < 3 && self.libraries.is_some() {
            return Err("included libraries require manifest_version 3".to_string());
        }
        if self.manifest_version < 3 && self.desktop.is_some() {
            return Err("desktop native adapters require manifest_version 3".to_string());
        }
        if self.manifest_version == 3
            && self.libraries.is_none()
            && self
                .capabilities
                .as_ref()
                .is_some_and(|capabilities| capabilities.network || capabilities.network_client)
        {
            return Err(
                "manifest_version 3 network capabilities require explicit included libraries"
                    .to_string(),
            );
        }
        if self.manifest_version == 1 && self.release.is_some() {
            return Err("release configuration requires manifest_version 2".to_string());
        }
        if self.manifest_version == 1 && self.graphics.is_some() {
            return Err("graphics configuration requires manifest_version 2".to_string());
        }
        if let Some(settings) = self.settings.as_ref() {
            project_settings::validate_manifest(settings)?;
        }
        if let Some(desktop) = self.desktop.as_ref() {
            validate_desktop_native_adapter(&desktop.native_adapter)?;
        }
        if let Some(libraries) = self.libraries.as_ref() {
            included_libraries::validate_manifest(libraries)?;
            for target in CanonicalTarget::ALL {
                let result = included_libraries::resolve(
                    self.manifest_version,
                    Some(libraries),
                    self.capabilities.as_ref(),
                    target,
                );
                if let Err(error) = result {
                    if !included_libraries::has_authenticated_artifact(target)
                        && error.contains("has no authenticated artifact")
                    {
                        continue;
                    }
                    return Err(error);
                }
            }
        }
        if let Some(font_subsetting) = self
            .release
            .as_ref()
            .and_then(|release| release.font_subsetting.as_ref())
        {
            crate::release_assets::validate_font_subsetting_manifest(None, font_subsetting)?;
        }
        validate_project_name(&self.name)?;
        for (field, value) in [
            ("entry", self.entry.as_str()),
            ("tests", self.tests.as_str()),
            ("output", self.output.as_str()),
        ] {
            validate_relative_path(field, Path::new(value))?;
        }
        if let Some(web) = &self.web {
            if !web.entry.is_empty() {
                validate_relative_path("web.entry", Path::new(&web.entry))?;
            }
        }
        if self.manifest_version < 3
            && self
                .capabilities
                .as_ref()
                .is_some_and(|capabilities| capabilities.network && capabilities.network_client)
        {
            return Err(
                "capabilities.network and capabilities.network_client are mutually exclusive"
                    .to_string(),
            );
        }
        if self
            .stdlib
            .as_deref()
            .is_some_and(|value| value != "toolchain")
        {
            return Err("stdlib must be 'toolchain' when specified".to_string());
        }
        if self.stdlib.is_some() && self.vendor.is_some() {
            return Err("stdlib and vendor modes cannot be enabled together".to_string());
        }
        if let Some(vendor) = &self.vendor {
            if vendor.stasis.release_id.trim().is_empty() {
                return Err("vendor.stasis.release_id must not be empty".to_string());
            }
            if vendor.stasis.sha256.len() != 64
                || !vendor
                    .stasis
                    .sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
            {
                return Err("vendor.stasis.sha256 must be a lowercase SHA-256 digest".to_string());
            }
            if vendor.stasis.hash_version.is_some_and(|version| {
                !matches!(
                    version,
                    VENDOR_HASH_VERSION_LEGACY_RAW | VENDOR_HASH_VERSION_CANONICAL_LF
                )
            }) {
                return Err("vendor.stasis.hash_version must be 1 or 2".to_string());
            }
        }
        if let Some(android) = &self.android {
            validate_android_application_id(&android.application_id)?;
            if android.label.trim().is_empty()
                || android.label != android.label.trim()
                || !android.label.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b' ' | b'_' | b'-' | b'.')
                })
            {
                return Err(
                    "android label must use letters, numbers, spaces, _, -, or .".to_string(),
                );
            }
            if !matches!(
                android.orientation.as_str(),
                "unspecified" | "sensorLandscape" | "sensorPortrait" | "fullSensor"
            ) {
                return Err(
                    "android orientation must be unspecified, sensorLandscape, sensorPortrait, or fullSensor"
                        .to_string(),
                );
            }
            if android.version_code == 0 {
                return Err("android version_code must be positive".to_string());
            }
            if android.version_name.is_empty()
                || !android.version_name.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+')
                })
            {
                return Err("android version_name is invalid".to_string());
            }
            if let Some(path) = android.launcher_resources.as_deref() {
                validate_relative_path("android.launcher_resources", Path::new(path))?;
            }
        }
        if let Some(web) = &self.web {
            if let Some(portal) = web.portal.as_ref() {
                portal.validate()?;
            }
            if let Some(path) = web.loading_font.as_deref() {
                normalize_web_loading_font_path(path)?;
            }
            if let Some(budget) = validate_web_atlas_budget(web.atlas_budget_bytes.as_ref())? {
                let page_size = configured_sprite_atlas_page_size(self.graphics.as_ref())?;
                let required_bytes = u64::from(page_size) * u64::from(page_size) * 4;
                if budget < required_bytes {
                    return Err(format!(
                        "web.atlas_budget_bytes must fit one configured {page_size}x{page_size} sprite atlas page ({required_bytes} bytes)"
                    ));
                }
            }
            if let Some(viewport) = web.viewport {
                for (field, value) in [
                    ("web.viewport.width", viewport.width),
                    ("web.viewport.height", viewport.height),
                ] {
                    if !(1..=WEB_VIEWPORT_MAX_DIMENSION).contains(&value) {
                        return Err(format!(
                            "{field} must be between 1 and {WEB_VIEWPORT_MAX_DIMENSION}"
                        ));
                    }
                }
            }
        }
        if let Some(graphics) = &self.graphics {
            validate_sprite_atlas_page_size(graphics.sprite_atlas_page_size.as_ref())?;
        }
        Ok(())
    }

    fn network_roles_for(&self, target: CanonicalTarget) -> Result<(bool, bool), String> {
        if !self.uses_included_libraries() {
            let capabilities = self.capabilities.as_ref().cloned().unwrap_or_default();
            return Ok((capabilities.network, capabilities.network_client));
        }
        let resolved = included_libraries::resolve(
            self.manifest_version,
            self.libraries.as_ref(),
            self.capabilities.as_ref(),
            target,
        )?;
        Ok(included_libraries::network_roles(&resolved))
    }
}

fn validate_sprite_atlas_page_size(value: Option<&Value>) -> Result<u32, String> {
    let Some(value) = value else {
        return Ok(DEFAULT_SPRITE_ATLAS_PAGE_SIZE);
    };
    let size = value.as_u64().and_then(|size| u32::try_from(size).ok());
    let Some(size) = size.filter(|size| {
        (MIN_SPRITE_ATLAS_PAGE_SIZE..=MAX_SPRITE_ATLAS_PAGE_SIZE).contains(size)
            && size.is_power_of_two()
    }) else {
        return Err(format!(
            "graphics.sprite_atlas_page_size must be a power of two between {MIN_SPRITE_ATLAS_PAGE_SIZE} and {MAX_SPRITE_ATLAS_PAGE_SIZE}"
        ));
    };
    Ok(size)
}

fn configured_shrink_unused_sprites(graphics: Option<&GraphicsProjectManifest>) -> bool {
    graphics.is_some_and(|graphics| graphics.shrink_unused_sprites)
}

fn configured_sprite_atlas_page_size(
    graphics: Option<&GraphicsProjectManifest>,
) -> Result<u32, String> {
    validate_sprite_atlas_page_size(
        graphics.and_then(|graphics| graphics.sprite_atlas_page_size.as_ref()),
    )
}

const MAX_WEB_ATLAS_BUDGET_BYTES: u64 = 9_007_199_254_740_991;

fn deserialize_optional_json_value<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

fn validate_web_atlas_budget(value: Option<&Value>) -> Result<Option<u64>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let budget = value
        .as_u64()
        .or_else(|| {
            value
                .as_f64()
                .filter(|number| {
                    number.is_finite()
                        && number.fract() == 0.0
                        && *number > 0.0
                        && *number <= MAX_WEB_ATLAS_BUDGET_BYTES as f64
                })
                .map(|number| number as u64)
        })
        .ok_or_else(|| {
            "web.atlas_budget_bytes must be a positive JavaScript safe integer".to_string()
        })?;
    if budget == 0 || budget > MAX_WEB_ATLAS_BUDGET_BYTES {
        return Err(
            "web.atlas_budget_bytes must be a positive JavaScript safe integer".to_string(),
        );
    }
    Ok(Some(budget))
}

fn validate_android_application_id(value: &str) -> Result<(), String> {
    let parts = value.split('.').collect::<Vec<_>>();
    if parts.len() < 2
        || parts.iter().any(|part| {
            part.is_empty()
                || !part.as_bytes()[0].is_ascii_alphabetic()
                || !part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
    {
        return Err(format!("invalid android application_id: {value}"));
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct Workspace {
    root: PathBuf,
    manifest: ProjectManifest,
    resolved_settings: Option<ResolvedProjectSettings>,
}

impl Workspace {
    fn resolve_for(mut self, target: CanonicalTarget) -> Result<Self, String> {
        let mut resolved_settings = project_settings::resolve(
            self.manifest.settings.as_ref(),
            target,
            self.manifest.manifest_version >= 2,
        )?;
        if self.manifest.uses_included_libraries() {
            let libraries = included_libraries::resolve(
                self.manifest.manifest_version,
                self.manifest.libraries.as_ref(),
                self.manifest.capabilities.as_ref(),
                target,
            )?;
            included_libraries::apply_to_configuration(
                &mut resolved_settings.configuration,
                &libraries,
            );
            if resolved_settings.configuration.generated_api_enabled {
                resolved_settings
                    .generated_source
                    .push_str(&included_libraries::generated_source(&libraries));
            }
        }
        self.resolved_settings = Some(resolved_settings);
        Ok(self)
    }

    fn network_roles(&self) -> Result<(bool, bool), String> {
        let configuration = self.project_configuration()?;
        let libraries = &configuration.libraries;
        let features = libraries.get(included_libraries::NETWORK_LIBRARY_ID);
        let roles = (
            features.is_some_and(|features| features.iter().any(|feature| feature == "host")),
            features.is_some_and(|features| features.iter().any(|feature| feature == "client")),
        );
        if self.manifest.uses_included_libraries() {
            return Ok(roles);
        }
        let capabilities = self
            .manifest
            .capabilities
            .as_ref()
            .cloned()
            .unwrap_or_default();
        Ok((capabilities.network, capabilities.network_client))
    }

    fn project_configuration(&self) -> Result<&ProjectConfiguration, String> {
        self.resolved_settings
            .as_ref()
            .map(|settings| &settings.configuration)
            .ok_or_else(|| "project target was not resolved before compilation".to_string())
    }

    fn generated_settings_source(&self) -> Result<&str, String> {
        self.resolved_settings
            .as_ref()
            .map(|settings| settings.generated_source.as_str())
            .ok_or_else(|| "project target was not resolved before compilation".to_string())
    }
}

#[derive(Debug)]
enum CommandResultDisposition {
    Success,
    TestFailure { message: String },
}

#[derive(Debug)]
struct CommandResult {
    code: i32,
    disposition: CommandResultDisposition,
    human: String,
    data: Value,
}

impl CommandResult {
    fn success(human: impl Into<String>, data: Value) -> Self {
        Self {
            code: 0,
            disposition: CommandResultDisposition::Success,
            human: human.into(),
            data,
        }
    }

    fn test_failure(human: impl Into<String>, message: impl Into<String>, data: Value) -> Self {
        Self {
            code: 1,
            disposition: CommandResultDisposition::TestFailure {
                message: message.into(),
            },
            human: human.into(),
            data,
        }
    }
}

pub(super) fn is_read_only_symbol_invocation() -> bool {
    let args: Vec<OsString> = env::args_os().collect();
    is_read_only_symbol_args(&args)
}

fn is_read_only_symbol_args(args: &[OsString]) -> bool {
    matches!(parse_toolchain_command(args), Some(ToolchainCommand::Symbol { command }) if command.is_read_only())
}

pub(super) fn should_skip_stale_stasis_cache_cleanup() -> bool {
    if is_read_only_symbol_invocation() {
        return true;
    }
    let args: Vec<OsString> = env::args_os().collect();
    matches!(
        parse_toolchain_command(&args),
        Some(ToolchainCommand::Prepare)
    )
}

#[cfg(test)]
fn should_skip_stale_stasis_cache_cleanup_args(args: &[OsString]) -> bool {
    match parse_toolchain_command(args) {
        Some(ToolchainCommand::Prepare) => true,
        Some(ToolchainCommand::Symbol { command }) => command.is_read_only(),
        _ => false,
    }
}

fn parse_toolchain_command(args: &[OsString]) -> Option<ToolchainCommand> {
    if !is_toolchain_invocation(args) {
        return None;
    }
    ToolchainCli::try_parse_from(args.to_vec())
        .ok()
        .map(|parsed| parsed.command)
}
pub(super) fn try_run() -> Option<i32> {
    let args: Vec<OsString> = env::args_os().collect();
    if !is_toolchain_invocation(&args) {
        return None;
    }
    let wants_json = args.iter().any(|arg| arg == "--json");
    let wants_version = args.iter().any(|arg| arg == "--version" || arg == "-V");
    let parsed = match ToolchainCli::try_parse_from(args) {
        Ok(parsed) => parsed,
        Err(error) => {
            let exit_code = error.exit_code();
            if wants_json {
                if exit_code == 0 {
                    if wants_version {
                        println!(
                            "{}",
                            json!({
                                "ok": true,
                                "command": "version",
                                "result": {"version": env!("CARGO_PKG_VERSION")},
                            })
                        );
                    } else {
                        println!("{}", json!({"ok": true, "commands": COMMANDS}));
                    }
                } else {
                    eprintln!(
                        "{}",
                        json!({
                            "ok": false,
                            "code": "usage_error",
                            "message": error.to_string(),
                        })
                    );
                }
            } else {
                let _ = error.print();
            }
            return Some(exit_code);
        }
    };
    let command_name = command_name(&parsed.command);
    let raw_output = matches!(&parsed.command, ToolchainCommand::Fmt { stdin: true, .. });
    let started_at = (!parsed.json
        && matches!(
            &parsed.command,
            ToolchainCommand::Build { .. }
                | ToolchainCommand::Package { .. }
                | ToolchainCommand::PackageMobile { .. }
        ))
    .then(Instant::now);
    match execute(parsed.command, parsed.workspace, parsed.json) {
        Ok(mut result) => {
            if let Some(started_at) = started_at {
                append_elapsed_confirmation(&mut result.human, started_at.elapsed());
            }
            if let CommandResultDisposition::TestFailure { message } = &result.disposition {
                if parsed.json {
                    eprintln!(
                        "{}",
                        json!({
                            "ok": false,
                            "command": command_name,
                            "code": "command_failed",
                            "message": message,
                            "result": result.data,
                        })
                    );
                } else {
                    eprintln!("stasis {command_name}: {}", result.human);
                }
            } else if parsed.json {
                println!(
                    "{}",
                    json!({
                        "ok": true,
                        "command": command_name,
                        "result": result.data,
                    })
                );
            } else if raw_output {
                print!("{}", result.human);
                let _ = io::stdout().flush();
            } else if !result.human.is_empty() {
                println!("{}", result.human);
            }
            Some(result.code)
        }
        Err(message) => {
            let compiler_diagnostic = message
                .strip_prefix(COMPILER_DIAGNOSTIC_PREFIX)
                .and_then(|payload| serde_json::from_str::<Value>(payload).ok());
            let public_message = compiler_diagnostic
                .as_ref()
                .and_then(|payload| payload.get("display_message"))
                .and_then(Value::as_str)
                .unwrap_or(&message);
            if parsed.json {
                let mut error = json!({
                    "ok": false,
                    "command": command_name,
                    "code": "command_failed",
                    "message": public_message,
                });
                if let Some(payload) = compiler_diagnostic {
                    if let Some(diagnostic) = payload.get("diagnostic") {
                        error["diagnostic"] = diagnostic.clone();
                    }
                }
                if let Some(payload) = message
                    .strip_prefix(crate::release_assets::ASSET_DIAGNOSTIC_PREFIX)
                    .and_then(|payload| serde_json::from_str::<Value>(payload).ok())
                {
                    error["code"] = json!("asset_validation_failed");
                    error["message"] = json!("asset validation failed");
                    error["diagnostics"] = payload;
                }
                eprintln!("{error}");
            } else {
                eprintln!("stasis {command_name}: {public_message}");
            }
            Some(1)
        }
    }
}

fn append_elapsed_confirmation(output: &mut String, elapsed: Duration) {
    if !output.is_empty() {
        output.push('\n');
    }
    output.push_str("Completed in ");
    if elapsed.as_secs() >= 60 {
        let minutes = elapsed.as_secs() / 60;
        let seconds = elapsed.as_secs_f64() - minutes as f64 * 60.0;
        output.push_str(&format!("{minutes}m {seconds:.1}s."));
    } else if elapsed.as_secs() >= 1 {
        output.push_str(&format!("{:.2}s.", elapsed.as_secs_f64()));
    } else {
        output.push_str(&format!("{}ms.", elapsed.as_millis()));
    }
}

fn is_toolchain_invocation(args: &[OsString]) -> bool {
    let Some(first) = args.get(1).and_then(|arg| arg.to_str()) else {
        return true;
    };
    first == "--help"
        || first == "-h"
        || first == "--version"
        || first == "-V"
        || first == "--json"
        || first == "--workspace"
        || COMMANDS.contains(&first)
        // Retired commands must reach Clap rejection, never the legacy runtime.
        || matches!(first, "ai" | "editor" | "tui" | "gauntlet")
}

fn command_name(command: &ToolchainCommand) -> &'static str {
    match command {
        ToolchainCommand::New { .. } => "new",
        ToolchainCommand::Init { .. } => "init",
        ToolchainCommand::Fmt { .. } => "fmt",
        ToolchainCommand::Check => "check",
        ToolchainCommand::Test { .. } => "test",
        ToolchainCommand::Validate { .. } => "validate",
        ToolchainCommand::ValidateRuntime { .. } => "__validate-runtime",
        ToolchainCommand::Run { .. } => "run",
        ToolchainCommand::Record { .. } => "record",
        ToolchainCommand::Lsp { .. } => "lsp",
        ToolchainCommand::Dap { .. } => "dap",
        ToolchainCommand::Live { .. } => "live",
        ToolchainCommand::Build { .. } => "build",
        ToolchainCommand::Package { .. } => "package",
        ToolchainCommand::PackageMobile { .. } => "package-mobile",
        ToolchainCommand::Prepare => "prepare",
        ToolchainCommand::Inspect { .. } => "inspect",
        ToolchainCommand::Replay { .. } => "replay",
        ToolchainCommand::Verify => "verify",
        ToolchainCommand::Version => "version",
        ToolchainCommand::EditorInfo => "editor-info",
        ToolchainCommand::Env => "env",
        ToolchainCommand::Vendor { .. } => "vendor",
        ToolchainCommand::Symbol { .. } => "symbol",
        ToolchainCommand::Signing { .. } => "signing",
    }
}

fn with_signing_selection<T>(selection: SigningSelection, operation: impl FnOnce() -> T) -> T {
    let Some(value) = selection.env_value() else {
        return operation();
    };
    let previous = env::var_os("STASIS_SIGNING_MODE");
    env::set_var("STASIS_SIGNING_MODE", value);
    let result = operation();
    match previous {
        Some(value) => env::set_var("STASIS_SIGNING_MODE", value),
        None => env::remove_var("STASIS_SIGNING_MODE"),
    }
    result
}

fn signing_command(command: SigningCommand) -> Result<CommandResult, String> {
    match command {
        SigningCommand::Status => {
            let status = signing_status();
            let human = if status.diagnostics.is_empty() {
                format!(
                    "Windows signing ready: signer={} certificate_configured={}",
                    status.signer.as_deref().unwrap_or("none"),
                    status.certificate_configured
                )
            } else {
                format!("Windows signing status: {}", status.diagnostics.join("; "))
            };
            Ok(CommandResult::success(
                human,
                serde_json::to_value(status)
                    .map_err(|error| format!("failed to serialize signing status: {error}"))?,
            ))
        }
        SigningCommand::Provision => {
            let result = provision_local_certificate()?;
            Ok(CommandResult::success(
                format!(
                    "provisioned CurrentUser development certificate {}",
                    result.thumbprint
                ),
                serde_json::to_value(result).map_err(|error| {
                    format!("failed to serialize signing provisioning result: {error}")
                })?,
            ))
        }
        SigningCommand::Sign {
            artifacts,
            tool,
            certificate,
            thumbprint,
            timestamp_url,
        } => {
            let options = SigningOptions {
                tool,
                certificate,
                thumbprint,
                timestamp_url,
            };
            sign_artifacts(&artifacts, &options)?;
            Ok(CommandResult::success(
                format!("signed {} artifact(s)", artifacts.len()),
                json!({"artifacts": artifacts.iter().map(|path| display_path(path)).collect::<Vec<_>>(), "digest": "SHA256", "page_hashes": true}),
            ))
        }
        SigningCommand::Verify { artifacts, tool } => {
            verify_artifacts(&artifacts, tool.as_deref())?;
            Ok(CommandResult::success(
                format!("verified {} artifact(s)", artifacts.len()),
                json!({"artifacts": artifacts.iter().map(|path| display_path(path)).collect::<Vec<_>>(), "verified": true}),
            ))
        }
    }
}

fn command_configuration_target(command: &ToolchainCommand) -> Option<CanonicalTarget> {
    match command {
        ToolchainCommand::Package { target, .. } => Some(target.canonical()),
        ToolchainCommand::PackageMobile { target, .. } => Some(target.package_target().canonical()),
        ToolchainCommand::Symbol { command } if !command.is_read_only() => {
            Some(CanonicalTarget::host())
        }
        ToolchainCommand::Inspect {
            subject: Some(InspectSubject::Libraries),
            target,
            ..
        } => target
            .as_deref()
            .and_then(CanonicalTarget::parse)
            .or_else(|| Some(CanonicalTarget::host())),
        ToolchainCommand::Check
        | ToolchainCommand::Test { .. }
        | ToolchainCommand::Validate { .. }
        | ToolchainCommand::ValidateRuntime { .. }
        | ToolchainCommand::Run { .. }
        | ToolchainCommand::Record { .. }
        | ToolchainCommand::Replay { .. }
        | ToolchainCommand::Dap { .. }
        | ToolchainCommand::Live { .. }
        | ToolchainCommand::Build { .. }
        | ToolchainCommand::Inspect { .. } => Some(CanonicalTarget::host()),
        _ => None,
    }
}

fn execute(
    command: ToolchainCommand,
    workspace_arg: Option<PathBuf>,
    json_output: bool,
) -> Result<CommandResult, String> {
    if let ToolchainCommand::Record { args } = &command {
        // Bounds only: the script length is checked once the script is read.
        let _ = record::validate_args(args, args.input_script.is_some().then_some(1))?;
    }
    if command_requires_runtime(&command) {
        verify_installed_toolchain_identity()?;
    }
    match command {
        ToolchainCommand::New {
            name,
            dir,
            android_id,
            orientation,
        } => create_new_project_with_android(
            dir.unwrap_or_else(|| PathBuf::from(&name)),
            name,
            android_id,
            orientation,
        ),
        ToolchainCommand::Init { dir, name } => {
            let root = absolute_path(&dir)?;
            let inferred = root
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("stasis_game")
                .to_string();
            create_project(root, name.unwrap_or(inferred))
        }
        ToolchainCommand::Version => Ok(version_result()),
        ToolchainCommand::EditorInfo => editor_info_result(),
        ToolchainCommand::Env => env_result(workspace_arg.as_deref()),
        ToolchainCommand::Signing { command } => signing_command(command),
        ToolchainCommand::Verify => Err(
            "verify is unavailable in toolchain 0.1; no replay verification contract is implemented"
                .to_string(),
        ),
        ToolchainCommand::Fmt {
            stdin: true,
            check,
            paths,
        } => {
            debug_assert!(!check);
            debug_assert!(paths.is_empty());
            if workspace_arg.is_some() {
                Err("--workspace cannot be combined with format --stdin".to_string())
            } else if json_output {
                Err("--json cannot be combined with format --stdin; stdout is the formatted source".to_string())
            } else {
                let mut source = String::new();
                io::stdin()
                    .read_to_string(&mut source)
                    .map_err(|error| format!("failed reading source from stdin: {error}"))?;
                let formatted = format_source(&source)?;
                Ok(CommandResult::success(formatted, json!({"source": "stdin"})))
            }
        }
        ToolchainCommand::Fmt {
            check,
            paths,
            stdin: false,
        } if !paths.is_empty() => {
            if workspace_arg.is_some() {
                Err("--workspace cannot be combined with explicit format paths".to_string())
            } else {
                format_explicit_paths(&paths, check)
            }
        }
        other => {
            let workspace_path = workspace_arg.as_deref().or(match &other {
                ToolchainCommand::Live { entry, .. } => entry.as_deref(),
                _ => None,
            });
            let vendor_gate = match &other {
                ToolchainCommand::Fmt { .. }
                | ToolchainCommand::Vendor { .. }
                | ToolchainCommand::Prepare
                | ToolchainCommand::Check
                | ToolchainCommand::Test { .. }
                | ToolchainCommand::Record { .. } => VendorGate::Inspect,
                ToolchainCommand::Symbol { command } if command.is_read_only() => {
                    VendorGate::ReadOnly
                }
                _ => VendorGate::Sync,
            };
            let workspace = load_workspace_with_vendor_gate(workspace_path, vendor_gate)?;
            let workspace = match command_configuration_target(&other) {
                Some(target) => workspace.resolve_for(target)?,
                None => workspace,
            };
            match other {
                ToolchainCommand::Fmt { check, .. } => format_workspace(&workspace, check),
                ToolchainCommand::Check => check_workspace(&workspace),
                ToolchainCommand::Test { path } => {
                    validate_optional_workspace_path(&workspace, "test path", path.as_deref())?;
                    test_workspace_report(&workspace, path.as_deref())
                }
                ToolchainCommand::Validate {
                    path,
                    op,
                    value,
                    frames,
                    setup,
                    tick,
                    render,
                    audio_device_profile,
                } => validate_runtime_command(
                    &workspace,
                    path,
                    op,
                    value,
                    frames,
                    setup,
                    tick,
                    render,
                    audio_device_profile.as_deref(),
                ),
                ToolchainCommand::ValidateRuntime {
                    frames,
                    requirements_json,
                    setup,
                    tick,
                    render,
                    audio_device_profile,
                } => validate_fresh_runtime(
                    &workspace,
                    frames,
                    &requirements_json,
                    &setup,
                    &tick,
                    &render,
                    audio_device_profile.as_deref(),
                ),
                ToolchainCommand::Run {
                    watch,
                    headless,
                    ticks,
                    fast_forward,
                } => {
                    if watch && json_output {
                        Err("--json cannot be combined with --watch; watch mode is an unbounded event stream".to_string())
                    } else if watch && headless {
                        Err("--headless cannot be combined with --watch; watch mode uses the graphical hot-swap runner".to_string())
                    } else if watch && ticks != 0 {
                        Err("--ticks cannot be combined with --watch; use play --ticks for a bounded graphical run".to_string())
                    } else if watch && fast_forward {
                        Err("--fast-forward cannot be combined with --watch".to_string())
                    } else if fast_forward && ticks == 0 {
                        Err("--fast-forward requires --ticks greater than zero".to_string())
                    } else if watch {
                        run_workspace_watch(&workspace)
                    } else {
                        run_workspace(&workspace, headless, ticks, fast_forward)
                    }
                }
                ToolchainCommand::Record { args } => record::execute(&workspace, args),
                ToolchainCommand::Replay {
                    recording,
                    entry,
                    tick_sleep_us,
                } => replay_workspace(
                    &workspace,
                    &recording,
                    entry.as_deref(),
                    tick_sleep_us,
                ),
                ToolchainCommand::Lsp { stdio } => {
                    if json_output {
                        Err("--json cannot be combined with lsp; LSP owns stdout".to_string())
                    } else {
                        let _ = stdio;
                        stasis_lsp::run_stdio(&workspace.root)?;
                        Ok(CommandResult::success(String::new(), json!({})))
                    }
                }
                ToolchainCommand::Dap { stdio } => {
                    if json_output {
                        Err("--json cannot be combined with dap; DAP owns stdout".to_string())
                    } else {
                        let _ = stdio;
                        dap::run(&workspace)?;
                        Ok(CommandResult::success(String::new(), json!({})))
                    }
                }
                ToolchainCommand::Live {
                    entry,
                    watch_dir,
                    data_bind,
                    live_script,
                    live_json,
                    live_stdio,
                    supervised_live,
                    evidence_root,
                    tick_sleep_us,
                    ticks,
                } => {
                    if json_output {
                        Err("--json cannot be combined with live; use --live-json for the response stream".to_string())
                    } else {
                        let entry = entry
                            .as_deref()
                            .unwrap_or_else(|| Path::new(&workspace.manifest.entry));
                        run_workspace_live(
                            &workspace,
                            entry,
                            watch_dir.as_deref(),
                            &data_bind,
                            live_script.as_deref(),
                            live_json,
                            live_stdio,
                            supervised_live,
                            evidence_root.as_deref(),
                            tick_sleep_us,
                            ticks,
                        )
                    }
                }
                ToolchainCommand::Build { mode, out, signing } => {
                    validate_optional_workspace_path(&workspace, "build output", out.as_deref())?;
                    with_signing_selection(signing, || {
                        build_workspace(&workspace, mode, out.as_deref())
                    })
                }
                ToolchainCommand::Package {
                    target,
                    out,
                    portal_profile,
                    portal_game_id,
                    development_build,
                    signing,
                } => {
                    let portal_profile = resolve_web_portal_profile(
                        target,
                        workspace
                            .manifest
                            .web
                            .as_ref()
                            .and_then(|web| web.portal.as_ref()),
                        portal_profile,
                        portal_game_id.as_deref(),
                    )?;
                    validate_optional_workspace_path(&workspace, "package output", out.as_deref())?;
                    with_signing_selection(signing, || {
                        package_workspace_with_portal(
                            &workspace,
                            target,
                            out.as_deref(),
                            development_build,
                            &portal_profile,
                        )
                    })
                }
                ToolchainCommand::PackageMobile {
                    target,
                    entry,
                    out,
                    development_build,
                    profile_functions,
                    profile_warmup_frames,
                    profile_sample_frames,
                } => {
                    validate_optional_workspace_path(
                        &workspace,
                        "mobile entry",
                        entry.as_deref(),
                    )?;
                    validate_optional_workspace_path(
                        &workspace,
                        "package output",
                        out.as_deref(),
                    )?;
                    package_mobile_command(
                        &workspace,
                        target,
                        entry.as_deref(),
                        out.as_deref(),
                        development_build,
                        &profile_functions,
                        profile_warmup_frames,
                        profile_sample_frames,
                    )
                }
                ToolchainCommand::Inspect {
                    subject,
                    target,
                    capacities,
                    mobile_budget_bytes,
                } => {
                    if subject == Some(InspectSubject::Libraries) {
                        inspect_libraries(&workspace, target.as_deref(), &capacities)
                    } else {
                        if target.is_some() {
                            return Err("inspect --target requires the 'libraries' subject".to_string());
                        }
                        inspect_workspace(&workspace, &capacities, mobile_budget_bytes)
                    }
                }
                ToolchainCommand::Vendor { command } => vendor_command(&workspace, command),
                ToolchainCommand::Prepare => prepare_workspace(&workspace),
                ToolchainCommand::Symbol { command } => symbol_workspace(&workspace, command),
                _ => Err("unsupported command routing".to_string()),
            }
        }
    }
}

fn command_requires_runtime(command: &ToolchainCommand) -> bool {
    match command {
        ToolchainCommand::Validate { .. }
        | ToolchainCommand::ValidateRuntime { .. }
        | ToolchainCommand::Record { .. }
        | ToolchainCommand::Replay { .. }
        | ToolchainCommand::Lsp { .. }
        | ToolchainCommand::Dap { .. }
        | ToolchainCommand::Live { .. }
        | ToolchainCommand::Build { .. }
        | ToolchainCommand::Package { .. }
        | ToolchainCommand::PackageMobile { .. } => true,
        ToolchainCommand::Run { .. } => true,
        ToolchainCommand::New { .. }
        | ToolchainCommand::Init { .. }
        | ToolchainCommand::Version
        | ToolchainCommand::EditorInfo
        | ToolchainCommand::Env
        | ToolchainCommand::Signing { .. }
        | ToolchainCommand::Verify
        | ToolchainCommand::Fmt { .. }
        | ToolchainCommand::Check
        | ToolchainCommand::Test { .. }
        | ToolchainCommand::Inspect { .. }
        | ToolchainCommand::Vendor { .. }
        | ToolchainCommand::Prepare
        | ToolchainCommand::Symbol { .. } => false,
    }
}

#[cfg(test)]
fn create_new_project(path: PathBuf, name: String) -> Result<CommandResult, String> {
    create_new_project_with_android(path, name, None, None)
}

fn create_new_project_with_android(
    path: PathBuf,
    name: String,
    android_id: Option<String>,
    orientation: Option<String>,
) -> Result<CommandResult, String> {
    if let Some(id) = android_id.as_deref() {
        validate_android_application_id(id)?;
    }
    create_project_with_options(
        path,
        name,
        true,
        true,
        Some(NewAndroidOptions {
            android_id,
            orientation,
        }),
    )
}

fn create_project(path: PathBuf, name: String) -> Result<CommandResult, String> {
    create_project_with_options(path, name, false, false, None)
}

/// Android manifest choices for `stasis new`; `None` fields use defaults.
struct NewAndroidOptions {
    android_id: Option<String>,
    orientation: Option<String>,
}

const ANDROID_APK_HELPER_PATH: &str = "tools/build-android-apk.ps1";

fn create_project_with_options(
    path: PathBuf,
    name: String,
    initialize_git: bool,
    github_actions: bool,
    android: Option<NewAndroidOptions>,
) -> Result<CommandResult, String> {
    let android_defaults = android.is_some();
    validate_project_name(&name)?;
    if initialize_git {
        require_git()?;
    }
    let root = absolute_path(&path)?;
    let vendor_manifest = current_vendor_manifest()?;
    let local_validation_templates = initialize_git || github_actions;
    let manifest_path = root.join(MANIFEST_NAME);
    let mut reserved_paths = vec![
        manifest_path.clone(),
        root.join("AGENTS.md"),
        root.join("CLAUDE.md"),
        root.join(PROJECT_ARCHITECTURE_NAME),
        root.join("src/main.stasis"),
        root.join("tests/main.test.stasis"),
        root.join("assets/manifest.json"),
        root.join("vendor/stasis"),
        root.join(".vscode/settings.json"),
        root.join(".vscode/extensions.json"),
    ];
    if initialize_git {
        reserved_paths.push(root.join(".gitattributes"));
        reserved_paths.push(root.join(".editorconfig"));
        reserved_paths.push(root.join(".gitignore"));
        reserved_paths.push(root.join(".githooks/pre-commit"));
        reserved_paths.push(root.join(".githooks/pre-commit.ps1"));
        reserved_paths.push(root.join(".githooks/pre-push"));
        reserved_paths.push(root.join(".githooks/pre-push.ps1"));
    }
    if local_validation_templates {
        reserved_paths.extend([
            root.join("tools/local-validation.json"),
            root.join("tools/local-validation.ps1"),
            root.join("tools/resolve-pinned-stasis.ps1"),
            root.join("tools/restore-stasis-release.ps1"),
        ]);
    }
    if github_actions {
        reserved_paths.extend([
            root.join(".github/workflows/stasis-pr.yml"),
            root.join(".github/workflows/stasis-weekly.yml"),
            root.join(".github/workflows/stasis-quarterly.yml"),
            root.join("tools/resolve-stasis-nightly.ps1"),
            root.join("tools/update-stasis-pin.ps1"),
            root.join("tools/validate-before-pr.ps1"),
        ]);
        for directory in [root.join(".github"), root.join(".github/workflows")] {
            validate_safe_project_directory(
                &directory,
                "refusing to generate GitHub Actions through",
            )?;
        }
    }
    if local_validation_templates {
        validate_safe_project_directory(
            &root.join("tools"),
            "refusing to generate local validation tools through",
        )?;
    }
    if initialize_git {
        validate_safe_project_directory(
            &root.join(".githooks"),
            "refusing to install Git hooks through",
        )?;
    }
    if android_defaults {
        reserved_paths.push(root.join(ANDROID_APK_HELPER_PATH));
        reserved_paths.extend(
            DEFAULT_ANDROID_LAUNCHER_FILES
                .iter()
                .map(|(relative, _)| root.join(relative)),
        );
        let mut directories = BTreeSet::new();
        for (relative, _) in DEFAULT_ANDROID_LAUNCHER_FILES {
            let mut path = PathBuf::new();
            if let Some(parent) = Path::new(relative).parent() {
                for component in parent.components() {
                    path.push(component);
                    directories.insert(root.join(&path));
                }
            }
        }
        for directory in directories {
            validate_safe_project_directory(
                &directory,
                "refusing to write Android launcher resources through",
            )?;
        }
    }
    let vscode_directory = root.join(".vscode");
    validate_safe_project_directory(
        &vscode_directory,
        "refusing to write editor settings through",
    )?;
    let vendor_directory = root.join("vendor");
    validate_safe_project_directory(
        &vendor_directory,
        "refusing to write vendored packages through",
    )?;
    let assets_directory = root.join("assets");
    validate_safe_project_directory(
        &assets_directory,
        "refusing to write asset manifest through",
    )?;
    for reserved in &reserved_paths {
        match fs::symlink_metadata(reserved) {
            Ok(_) => return Err(format!("refusing to overwrite {}", reserved.display())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("failed to inspect {}: {error}", reserved.display())),
        }
    }
    fs::create_dir_all(root.join("src"))
        .map_err(|error| format!("failed to create {}: {error}", root.display()))?;
    fs::create_dir_all(root.join("tests"))
        .map_err(|error| format!("failed to create tests directory: {error}"))?;
    fs::create_dir_all(&assets_directory)
        .map_err(|error| format!("failed to create assets directory: {error}"))?;
    let mut manifest = ProjectManifest::new(name.clone());
    if let Some(android) = android.as_ref() {
        manifest.android = Some(AndroidProjectManifest {
            application_id: android
                .android_id
                .clone()
                .unwrap_or_else(|| default_android_application_id(&name)),
            label: name.clone(),
            orientation: android
                .orientation
                .clone()
                .unwrap_or_else(|| "unspecified".to_string()),
            version_code: 1,
            version_name: "1.0.0".to_string(),
            launcher_resources: Some(DEFAULT_ANDROID_LAUNCHER_RESOURCE_DIRECTORY.to_string()),
        });
    }
    manifest.vendor = Some(vendor_manifest);
    write_manifest(&manifest_path, &manifest)?;
    let vendor_package = root.join("vendor/stasis");
    copy_bundled_vendor_package(&vendor_package)?;
    let agent_guide = if local_validation_templates {
        format!("{PROJECT_AGENT_GUIDE}{PROJECT_LOCAL_VALIDATION_GUIDE}")
    } else {
        PROJECT_AGENT_GUIDE.to_string()
    };
    write_new_file(&root.join("AGENTS.md"), &agent_guide)?;
    write_new_file(&root.join("CLAUDE.md"), PROJECT_CLAUDE_GUIDE)?;
    write_new_file(
        &root.join(PROJECT_ARCHITECTURE_NAME),
        PROJECT_ARCHITECTURE_GUIDE,
    )?;
    if initialize_git {
        write_new_file(&root.join(".gitattributes"), PROJECT_GIT_ATTRIBUTES)?;
        write_new_file(&root.join(".editorconfig"), PROJECT_EDITOR_CONFIG)?;
        write_new_file(&root.join(".gitignore"), PROJECT_GIT_IGNORE)?;
    }
    if github_actions {
        fs::create_dir_all(root.join(".github/workflows"))
            .map_err(|error| format!("failed to create GitHub workflows directory: {error}"))?;
        fs::create_dir_all(root.join("tools"))
            .map_err(|error| format!("failed to create tools directory: {error}"))?;
        write_new_file(
            &root.join(".github/workflows/stasis-pr.yml"),
            include_str!("../templates/github-actions/stasis-pr.yml"),
        )?;
        write_new_file(
            &root.join(".github/workflows/stasis-weekly.yml"),
            include_str!("../templates/github-actions/stasis-weekly.yml"),
        )?;
        write_new_file(
            &root.join(".github/workflows/stasis-quarterly.yml"),
            include_str!("../templates/github-actions/stasis-quarterly.yml"),
        )?;
        write_new_file(
            &root.join("tools/resolve-stasis-nightly.ps1"),
            include_str!("../templates/github-actions/resolve-stasis-nightly.ps1"),
        )?;
        write_new_file(
            &root.join("tools/update-stasis-pin.ps1"),
            include_str!("../templates/github-actions/update-stasis-pin.ps1"),
        )?;
        write_new_file(
            &root.join("tools/validate-before-pr.ps1"),
            include_str!("../templates/github-actions/validate-before-pr.ps1"),
        )?;
    }
    if local_validation_templates {
        fs::create_dir_all(root.join("tools")).map_err(|error| {
            format!("failed to create local validation tools directory: {error}")
        })?;
        for (relative, contents) in [
            (
                "tools/local-validation.json",
                include_str!("../templates/local-validation/local-validation.json"),
            ),
            (
                "tools/local-validation.ps1",
                include_str!("../templates/local-validation/local-validation.ps1"),
            ),
            (
                "tools/resolve-pinned-stasis.ps1",
                include_str!("../templates/local-validation/resolve-pinned-stasis.ps1"),
            ),
            (
                "tools/restore-stasis-release.ps1",
                include_str!("../templates/github-actions/restore-stasis-release.ps1"),
            ),
        ] {
            write_new_file(&root.join(relative), contents)?;
        }
    }
    write_new_file(&root.join("src/main.stasis"), DEFAULT_PROJECT_SOURCE)?;
    write_new_file(&root.join("assets/manifest.json"), DEFAULT_ASSET_MANIFEST)?;
    if android_defaults {
        write_default_android_launcher_resources(&root)?;
        fs::create_dir_all(root.join("tools"))
            .map_err(|error| format!("failed to create tools directory: {error}"))?;
        write_new_file(
            &root.join(ANDROID_APK_HELPER_PATH),
            include_str!("../templates/android/build-android-apk.ps1"),
        )?;
    }
    write_new_file(
        &root.join("tests/main.test.stasis"),
        "test `new project is ready`(): bool {\r\n    return 1 == 1;\r\n}\r\n",
    )?;
    fs::create_dir_all(root.join(".vscode"))
        .map_err(|error| format!("failed to create VS Code settings directory: {error}"))?;
    write_new_file(&root.join(".vscode/settings.json"), PROJECT_VSCODE_SETTINGS)?;
    write_new_file(
        &root.join(".vscode/extensions.json"),
        PROJECT_VSCODE_EXTENSIONS,
    )?;
    if initialize_git {
        fs::create_dir_all(root.join(".githooks"))
            .map_err(|error| format!("failed to create Git hooks directory: {error}"))?;
        for (relative, contents) in [
            (
                ".githooks/pre-commit",
                include_str!("../templates/local-validation/pre-commit"),
            ),
            (
                ".githooks/pre-commit.ps1",
                include_str!("../templates/local-validation/pre-commit.ps1"),
            ),
            (
                ".githooks/pre-push",
                include_str!("../templates/local-validation/pre-push"),
            ),
            (
                ".githooks/pre-push.ps1",
                include_str!("../templates/local-validation/pre-push.ps1"),
            ),
        ] {
            let hook = root.join(relative);
            write_new_file(&hook, contents)?;
            if relative.ends_with("pre-commit") || relative.ends_with("pre-push") {
                make_executable(&hook)?;
            }
        }
        initialize_git_hooks(&root)?;
    }
    Ok(CommandResult::success(
        format!("created {} at {}", name, root.display()),
        json!({
            "name": name,
            "root": display_path(&root),
            "manifest": MANIFEST_NAME,
            "format_hook": initialize_git,
            "github_actions": github_actions,
        }),
    ))
}

fn default_android_application_id(project_name: &str) -> String {
    let mut suffix = project_name
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() {
                (byte as char).to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect::<String>();
    if !suffix.as_bytes()[0].is_ascii_alphabetic() {
        suffix.insert_str(0, "game_");
    }
    format!("org.stasis.{suffix}")
}

fn write_default_android_launcher_resources(project_root: &Path) -> Result<(), String> {
    for (relative, contents) in DEFAULT_ANDROID_LAUNCHER_FILES {
        let path = project_root.join(relative);
        let parent = path
            .parent()
            .expect("Android launcher template file has a parent directory");
        fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
        write_new_bytes_file(&path, contents)?;
    }
    Ok(())
}

fn write_new_bytes_file(path: &Path, contents: &[u8]) -> Result<(), String> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                format!("refusing to overwrite {}", path.display())
            } else {
                format!("failed to write {}: {error}", path.display())
            }
        })?;
    file.write_all(contents)
        .map_err(|error| format!("failed to write {}: {error}", path.display()))
}

fn validate_safe_project_directory(path: &Path, refusal: &str) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            #[cfg(windows)]
            let reparse_point = {
                use std::os::windows::fs::MetadataExt;
                metadata.file_attributes() & 0x400 != 0
            };
            #[cfg(not(windows))]
            let reparse_point = false;
            if metadata.file_type().is_symlink() || reparse_point || !metadata.is_dir() {
                return Err(format!("{refusal} {}", path.display()));
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("failed to inspect {}: {error}", path.display())),
    }
}

fn require_git() -> Result<(), String> {
    let output = Command::new("git")
        .arg("--version")
        .output()
        .map_err(|error| format!("stasis new requires Git to install its format hook: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err("stasis new requires Git to install its format hook".to_string())
    }
}

fn initialize_git_hooks(root: &Path) -> Result<(), String> {
    for args in [
        &["init", "--quiet"][..],
        &["config", "--local", "core.hooksPath", ".githooks"][..],
    ] {
        let output = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .map_err(|error| format!("failed to run git {}: {error}", args.join(" ")))?;
        if !output.status.success() {
            let diagnostic = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(format!(
                "failed to run git {}{}",
                args.join(" "),
                if diagnostic.is_empty() {
                    String::new()
                } else {
                    format!(": {diagnostic}")
                }
            ));
        }
    }
    Ok(())
}

fn make_executable(path: &Path) -> Result<(), String> {
    #[cfg(not(unix))]
    let _ = path;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut permissions = fs::metadata(path)
            .map_err(|error| format!("failed to inspect {}: {error}", path.display()))?
            .permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions)
            .map_err(|error| format!("failed to make {} executable: {error}", path.display()))?;
    }
    Ok(())
}

fn write_new_file(path: &Path, contents: &str) -> Result<(), String> {
    if path.exists() {
        return Err(format!("refusing to overwrite {}", path.display()));
    }
    fs::write(path, contents)
        .map_err(|error| format!("failed to write {}: {error}", path.display()))
}

fn write_manifest(path: &Path, manifest: &ProjectManifest) -> Result<(), String> {
    let mut contents = serde_json::to_string_pretty(manifest)
        .map_err(|error| format!("failed to serialize manifest: {error}"))?;
    contents.push('\n');
    fs::write(path, contents)
        .map_err(|error| format!("failed to write {}: {error}", path.display()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VendorGate {
    Sync,
    Inspect,
    ReadOnly,
}

fn load_workspace(explicit: Option<&Path>) -> Result<Workspace, String> {
    load_workspace_with_vendor_gate(explicit, VendorGate::Sync)
}

fn parse_project_manifest(bytes: &[u8]) -> Result<ProjectManifest, String> {
    let value = project_settings::parse_strict_json(bytes)?;
    let version = value
        .get("manifest_version")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            "invalid stasis.json: manifest_version must be an unsigned integer".to_string()
        })?;
    let manifest = match version {
        1 => {
            if value.get("settings").is_some() {
                return Err("project settings require manifest_version 2".to_string());
            }
            if value.get("release").is_some() {
                return Err("release configuration requires manifest_version 2".to_string());
            }
            serde_json::from_value::<LegacyProjectManifest>(value)
                .map(ProjectManifest::from)
                .map_err(|error| format!("invalid {MANIFEST_NAME}: {error}"))?
        }
        2 | 3 => serde_json::from_value::<ProjectManifest>(value)
            .map_err(|error| format!("invalid {MANIFEST_NAME}: {error}"))?,
        _ => {
            return Err(format!(
                "unsupported manifest_version {version}; expected 1..={MANIFEST_VERSION}"
            ))
        }
    };
    manifest.validate()?;
    Ok(manifest)
}

pub(super) fn load_project_configuration(
    project_dir: &Path,
    target: CanonicalTarget,
) -> Result<ResolvedProjectSettings, String> {
    let bytes = fs::read(project_dir.join(MANIFEST_NAME))
        .map_err(|error| format!("failed to read {MANIFEST_NAME}: {error}"))?;
    let manifest = parse_project_manifest(&bytes)?;
    validate_generated_settings_path(project_dir, &manifest)?;
    let mut resolved = project_settings::resolve(
        manifest.settings.as_ref(),
        target,
        manifest.manifest_version >= 2,
    )?;
    if manifest.uses_included_libraries() {
        let libraries = included_libraries::resolve(
            manifest.manifest_version,
            manifest.libraries.as_ref(),
            manifest.capabilities.as_ref(),
            target,
        )?;
        included_libraries::apply_to_configuration(&mut resolved.configuration, &libraries);
        resolved.included_libraries = Some(
            serde_json::to_value(&libraries)
                .map_err(|error| format!("failed to serialize library provenance: {error}"))?,
        );
        if resolved.configuration.generated_api_enabled {
            resolved
                .generated_source
                .push_str(&included_libraries::generated_source(&libraries));
        }
    }
    Ok(resolved)
}

pub(super) fn load_release_font_subsetting(
    project_dir: &Path,
) -> Result<Option<crate::release_assets::ReleaseFontSubsettingManifest>, String> {
    let bytes = fs::read(project_dir.join(MANIFEST_NAME))
        .map_err(|error| format!("failed to read {MANIFEST_NAME}: {error}"))?;
    let manifest = parse_project_manifest(&bytes)?;
    Ok(manifest.release.and_then(|release| release.font_subsetting))
}

pub(super) fn resolve_manifestless_project_configuration(
    target: CanonicalTarget,
) -> Result<ResolvedProjectSettings, String> {
    project_settings::resolve(None, target, false)
}

fn validate_generated_settings_path(
    project_dir: &Path,
    manifest: &ProjectManifest,
) -> Result<(), String> {
    if manifest.manifest_version < 2 {
        return Ok(());
    }
    let reserved_name = Path::new(project_settings::GENERATED_SETTINGS_FILE)
        .file_name()
        .expect("generated settings path has a basename");
    fn find_reserved(
        dir: &Path,
        reserved_name: &std::ffi::OsStr,
    ) -> Result<Option<PathBuf>, String> {
        let entries = fs::read_dir(dir)
            .map_err(|error| format!("failed to scan workspace {}: {error}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                format!(
                    "failed to scan workspace entry in {}: {error}",
                    dir.display()
                )
            })?;
            let file_type = entry.file_type().map_err(|error| {
                format!(
                    "failed to inspect workspace path {}: {error}",
                    entry.path().display()
                )
            })?;
            if (file_type.is_file() || file_type.is_symlink()) && entry.file_name() == reserved_name
            {
                return Ok(Some(entry.path()));
            }
            if file_type.is_dir()
                && !matches!(
                    entry.file_name().to_str(),
                    Some(".git" | ".stasis_cache" | "build" | "target" | "node_modules")
                )
            {
                if let Some(found) = find_reserved(&entry.path(), reserved_name)? {
                    return Ok(Some(found));
                }
            }
        }
        Ok(None)
    }
    if let Some(reserved) = find_reserved(project_dir, reserved_name)? {
        return Err(format!(
            "manifest_version 2 reserves the filename '{}' for the generated project settings API; found {}",
            reserved_name.to_string_lossy(),
            reserved.display()
        ));
    }
    Ok(())
}

pub(super) fn load_project_compilation_configuration(
    project_dir: &Path,
    target: CanonicalTarget,
) -> Result<ProjectCompilationConfiguration, String> {
    let resolved = load_project_configuration(project_dir, target)?;
    let manifest_bytes = fs::read(project_dir.join(MANIFEST_NAME))
        .map_err(|error| format!("failed to read {MANIFEST_NAME}: {error}"))?;
    let manifest = parse_project_manifest(&manifest_bytes)?;
    Ok(ProjectCompilationConfiguration {
        configuration: resolved.configuration,
        generated_path: project_settings::GENERATED_SETTINGS_FILE.to_string(),
        generated_source: resolved.generated_source,
        sprite_atlas_page_size: configured_sprite_atlas_page_size(manifest.graphics.as_ref())?,
        shrink_unused_sprites: configured_shrink_unused_sprites(manifest.graphics.as_ref()),
        desktop_native_adapter: manifest.desktop.map(|desktop| desktop.native_adapter),
    })
}

pub(super) fn load_manifest_entry_and_name(root: &Path) -> Result<(String, String), String> {
    let bytes = fs::read(root.join(MANIFEST_NAME))
        .map_err(|error| format!("failed to read {MANIFEST_NAME}: {error}"))?;
    let manifest = parse_project_manifest(&bytes)?;
    Ok((manifest.entry, manifest.name))
}

fn load_workspace_with_vendor_gate(
    explicit: Option<&Path>,
    vendor_gate: VendorGate,
) -> Result<Workspace, String> {
    if let Some(path) = explicit {
        let absolute = absolute_path(path)?;
        if !absolute.exists() {
            return Err(format!(
                "workspace path does not exist: {}",
                absolute.display()
            ));
        }
    }
    let start = explicit.map(absolute_path).transpose()?.unwrap_or(
        env::current_dir().map_err(|error| format!("failed to read current directory: {error}"))?,
    );
    let start_dir = if start.is_file() {
        start.parent().unwrap_or(&start).to_path_buf()
    } else {
        start
    };
    let discovered_root = find_workspace_root(&start_dir).ok_or_else(|| {
        format!(
            "no {MANIFEST_NAME} found from {}; run 'stasis init' first",
            start_dir.display()
        )
    })?;
    let root = canonical_workspace_root(&discovered_root)?;
    let bytes = fs::read(root.join(MANIFEST_NAME))
        .map_err(|error| format!("failed to read {MANIFEST_NAME}: {error}"))?;
    let mut manifest = parse_project_manifest(&bytes)?;
    validate_generated_settings_path(&root, &manifest)?;
    if let Some(web) = manifest.web.as_ref() {
        if let Some(path) = web.loading_font.as_deref() {
            let normalized = normalize_web_loading_font_path(path)?;
            let font = root.join(&normalized);
            let assets_root = root.join("assets").canonicalize().ok();
            let resolved_font = font.canonicalize().ok();
            if !font.is_file()
                || !assets_root.as_deref().is_some_and(|assets| {
                    resolved_font
                        .as_deref()
                        .is_some_and(|resolved| resolved.starts_with(assets))
                })
            {
                return Err(format!(
                    "web.loading_font must name an existing file under assets: {}",
                    font.display()
                ));
            }
        }
    }
    if manifest.stdlib.as_deref() == Some("toolchain") && vendor_gate == VendorGate::Sync {
        sync_toolchain_stdlib(&root)?;
    }
    match vendor_gate {
        VendorGate::Sync => reconcile_project_vendor(&root, &mut manifest)?,
        VendorGate::Inspect => {}
        VendorGate::ReadOnly => {
            validate_read_only_vendor(&root, &manifest)?;
            if manifest.stdlib.as_deref() == Some("toolchain") {
                validate_read_only_toolchain_stdlib(&root)?;
            }
        }
    }
    Ok(Workspace {
        root,
        manifest,
        resolved_settings: None,
    })
}

fn bundled_stdlib_source_tree() -> Result<PathBuf, String> {
    let stdlib = bundled_stdlib_dir()?;
    stdlib
        .parent()
        .ok_or_else(|| format!("bundled stdlib has no src parent: {}", stdlib.display()))
        .map(Path::to_path_buf)
}

fn sync_toolchain_stdlib(workspace_root: &Path) -> Result<(), String> {
    let source = bundled_stdlib_source_tree()?;
    let fingerprint = directory_sha256(&source)?;
    let cache_root = workspace_root.join(".stasis_cache/toolchain");
    let target = cache_root.join("src");
    let marker = target.join(".toolchain-sha256");
    if fs::read_to_string(&marker)
        .ok()
        .is_some_and(|value| value.trim() == fingerprint)
    {
        return Ok(());
    }

    fs::create_dir_all(&cache_root)
        .map_err(|error| format!("failed to create {}: {error}", cache_root.display()))?;
    let suffix = std::process::id();
    let staging = cache_root.join(format!("src.sync-{suffix}"));
    let backup = cache_root.join(format!("src.previous-{suffix}"));
    for path in [&staging, &backup] {
        if path.exists() {
            fs::remove_dir_all(path)
                .map_err(|error| format!("failed to clear {}: {error}", path.display()))?;
        }
    }
    copy_dir_if_exists(&source, &staging)?;
    fs::write(
        staging.join(".toolchain-sha256"),
        format!("{fingerprint}\n"),
    )
    .map_err(|error| format!("failed to write stdlib fingerprint: {error}"))?;

    if target.exists() {
        let metadata = fs::symlink_metadata(&target)
            .map_err(|error| format!("failed to inspect {}: {error}", target.display()))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(format!(
                "refusing to replace non-directory stdlib cache {}",
                target.display()
            ));
        }
        fs::rename(&target, &backup).map_err(|error| {
            format!(
                "failed to stage existing stdlib cache {}: {error}",
                target.display()
            )
        })?;
    }
    if let Err(error) = fs::rename(&staging, &target) {
        if backup.exists() {
            let _ = fs::rename(&backup, &target);
        }
        return Err(format!(
            "failed to publish toolchain stdlib cache {}: {error}",
            target.display()
        ));
    }
    if backup.exists() {
        fs::remove_dir_all(&backup)
            .map_err(|error| format!("failed to clear {}: {error}", backup.display()))?;
    }
    Ok(())
}

fn collect_mapped_files(
    root: &Path,
    directory: &Path,
    prefix: &Path,
    files: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<(), String> {
    let mut entries = fs::read_dir(directory)
        .map_err(|error| format!("failed to read {}: {error}", directory.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("failed to enumerate {}: {error}", directory.display()))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let kind = entry
            .file_type()
            .map_err(|error| format!("failed to inspect {}: {error}", entry.path().display()))?;
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            collect_mapped_files(root, &entry.path(), prefix, files)?;
        } else if kind.is_file() {
            let physical = entry.path();
            let relative = physical
                .strip_prefix(root)
                .map_err(|_| format!("file escaped mapped directory {}", root.display()))?;
            files.push((prefix.join(relative), physical));
        }
    }
    Ok(())
}

fn canonical_vendor_text<'a>(relative: &Path, bytes: &'a [u8]) -> Cow<'a, [u8]> {
    let is_text = relative
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| matches!(extension, "stasis" | "md" | "json" | "svg"));
    if !is_text {
        return Cow::Borrowed(bytes);
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Cow::Borrowed(bytes);
    };
    if bytes.contains(&0) || !bytes.windows(2).any(|pair| pair == b"\r\n") {
        return Cow::Borrowed(bytes);
    }
    Cow::Owned(text.replace("\r\n", "\n").into_bytes())
}

fn mapped_files_sha256(mut files: Vec<(PathBuf, PathBuf)>) -> Result<String, String> {
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut digest = Sha256::new();
    for (relative, physical) in files {
        digest.update(relative.to_string_lossy().replace('\\', "/").as_bytes());
        digest.update([0]);
        let bytes = fs::read(&physical)
            .map_err(|error| format!("failed to read {}: {error}", physical.display()))?;
        digest.update(bytes);
        digest.update([0]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn normalized_vendor_path(relative: &Path) -> Result<String, String> {
    relative
        .components()
        .map(|component| match component {
            Component::Normal(name) => name
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("vendor path is not valid UTF-8: {}", relative.display())),
            _ => Err(format!(
                "vendor path is not relative: {}",
                relative.display()
            )),
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|components| components.join("/"))
}

fn vendor_mapped_files_sha256(files: Vec<(PathBuf, PathBuf)>) -> Result<String, String> {
    let mut files = files
        .into_iter()
        .map(|(relative, physical)| Ok((normalized_vendor_path(&relative)?, relative, physical)))
        .collect::<Result<Vec<_>, String>>()?;
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut digest = Sha256::new();
    for (normalized_path, relative, physical) in files {
        digest.update(normalized_path.as_bytes());
        digest.update([0]);
        let bytes = fs::read(&physical)
            .map_err(|error| format!("failed to read {}: {error}", physical.display()))?;
        digest.update(canonical_vendor_text(&relative, &bytes).as_ref());
        digest.update([0]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn directory_sha256(root: &Path) -> Result<String, String> {
    let mut files = Vec::new();
    collect_mapped_files(root, root, Path::new(""), &mut files)?;
    mapped_files_sha256(files)
}

fn vendor_directory_sha256(root: &Path) -> Result<String, String> {
    let mut files = Vec::new();
    collect_mapped_files(root, root, Path::new(""), &mut files)?;
    vendor_mapped_files_sha256(files)
}

fn legacy_vendor_directory_sha256(root: &Path) -> Result<String, String> {
    let mut files = Vec::new();
    collect_mapped_files(root, root, Path::new(""), &mut files)?;
    mapped_files_sha256(files)
}

fn bundled_vendor_sha256() -> Result<String, String> {
    let (stdlib, docs) = bundled_vendor_directories()?;
    let mut files = Vec::new();
    collect_mapped_files(&stdlib, &stdlib, Path::new("stdlib"), &mut files)?;
    collect_mapped_files(&docs, &docs, Path::new("docs"), &mut files)?;
    vendor_mapped_files_sha256(files)
}

fn bundled_legacy_vendor_sha256() -> Result<String, String> {
    let (stdlib, docs) = bundled_vendor_directories()?;
    let mut files = Vec::new();
    collect_mapped_files(&stdlib, &stdlib, Path::new("stdlib"), &mut files)?;
    collect_mapped_files(&docs, &docs, Path::new("docs"), &mut files)?;
    mapped_files_sha256(files)
}

// Audited from the published nightly-20260919-337 artifact and matching source
// tag ad00c329a9d9cd9a3c328c7540034c3e30d5b457. The 61 files under src/stdlib
// and docs/knowledge hash to the legacy Windows digest below; replacing CRLF
// with LF in UTF-8 .stasis/.md/.json/.svg files and sorting slash-normalized
// relative paths yields the canonical digest below.
const LEGACY_VENDOR_HASH_ALIASES: &[(&str, &str, &str)] = &[(
    "nightly-20260919-337",
    "08c438cdff0536bf416c0717426dee7a68d986728bb941aee757e01543897af4",
    "5c58b2908bcbfe113d942734a5a2a76ffaad98f874f7a5c920ce6fa9a972142d",
)];

fn verified_legacy_vendor_baseline(
    recorded: &StasisVendorManifest,
    installed: &StasisVendorManifest,
) -> Result<Option<String>, String> {
    if let Some((_, _, canonical_sha256)) =
        LEGACY_VENDOR_HASH_ALIASES
            .iter()
            .find(|(release_id, legacy_sha256, _)| {
                recorded.release_id == *release_id && recorded.sha256 == *legacy_sha256
            })
    {
        return Ok(Some((*canonical_sha256).to_string()));
    }

    if recorded.release_id == installed.release_id
        && installed.hash_version() == VENDOR_HASH_VERSION_CANONICAL_LF
        && bundled_legacy_vendor_sha256()? == recorded.sha256
    {
        return Ok(Some(installed.sha256.clone()));
    }
    Ok(None)
}

fn current_release_id() -> &'static str {
    option_env!("STASIS_RELEASE_ID").unwrap_or("development")
}

fn current_vendor_manifest() -> Result<VendorManifest, String> {
    Ok(VendorManifest {
        stasis: StasisVendorManifest {
            release_id: current_release_id().to_string(),
            sha256: bundled_vendor_sha256()?,
            hash_version: Some(VENDOR_HASH_VERSION_CANONICAL_LF),
        },
    })
}

fn copy_bundled_vendor_package(destination: &Path) -> Result<(), String> {
    let (stdlib, docs) = bundled_vendor_directories()?;
    copy_dir_if_exists(&stdlib, &destination.join("stdlib"))?;
    copy_dir_if_exists(&docs, &destination.join("docs"))
}

fn validate_vendor_sources(source_root: &Path) -> Result<(), String> {
    let mut files = Vec::new();
    collect_stasis_files(source_root, &mut files)?;
    for file in files {
        let source = fs::read_to_string(&file)
            .map_err(|error| format!("failed to read {}: {error}", file.display()))?;
        let formatted = format_source(&source)
            .map_err(|error| format!("failed to format {}: {error}", file.display()))?;
        if formatted != source {
            return Err(format!(
                "selected toolchain contains noncanonical vendored source {}",
                file.display()
            ));
        }
        let relative = file
            .strip_prefix(source_root)
            .map_err(|_| format!("vendor source escaped {}", source_root.display()))?;
        let logical = format!(
            "vendor/stasis/{}",
            relative.to_string_lossy().replace('\\', "/")
        );
        let imports = stasis_compiler::frontend::module_graph::parse_imports(&logical, &source)
            .map_err(|diagnostic| format!("invalid vendor import in {logical}: {diagnostic:?}"))?;
        for import in imports {
            let relative_target =
                import
                    .target
                    .strip_prefix("vendor/stasis/")
                    .ok_or_else(|| {
                        format!(
                            "vendor import '{}' from {logical} escapes the Stasis package",
                            import.path
                        )
                    })?;
            if !source_root.join(relative_target).is_file() {
                return Err(format!(
                    "vendor import '{}' from {logical} is missing its target",
                    import.path
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug)]
struct VendorStatus {
    recorded: Option<StasisVendorManifest>,
    installed: StasisVendorManifest,
    expected_sha256: Option<String>,
    actual_sha256: Option<String>,
    actual_legacy_sha256: Option<String>,
    pin_verified: bool,
    legacy_pin_unverified: bool,
    local_changes: bool,
    update_available: bool,
}

fn inspect_project_vendor(
    workspace_root: &Path,
    manifest: &ProjectManifest,
) -> Result<VendorStatus, String> {
    let installed = current_vendor_manifest()?.stasis;
    let recorded = manifest.vendor.as_ref().map(|vendor| vendor.stasis.clone());
    let vendor_package = workspace_root.join("vendor/stasis");
    let actual_sha256 = if vendor_package.exists() {
        let metadata = fs::symlink_metadata(&vendor_package)
            .map_err(|error| format!("failed to inspect {}: {error}", vendor_package.display()))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(format!(
                "refusing to inspect vendored sources through {}",
                vendor_package.display()
            ));
        }
        Some(vendor_directory_sha256(&vendor_package)?)
    } else {
        None
    };
    let legacy_actual_sha256 = if vendor_package.is_dir()
        && recorded
            .as_ref()
            .is_some_and(|recorded| recorded.hash_version() == VENDOR_HASH_VERSION_LEGACY_RAW)
    {
        Some(legacy_vendor_directory_sha256(&vendor_package)?)
    } else {
        None
    };
    let (expected_sha256, pin_verified, legacy_pin_unverified, local_changes) =
        match (recorded.as_ref(), actual_sha256.as_deref()) {
            (None, _) => (None, false, false, false),
            (Some(recorded), None) => {
                let expected = if recorded.hash_version() == VENDOR_HASH_VERSION_CANONICAL_LF {
                    Some(recorded.sha256.clone())
                } else {
                    verified_legacy_vendor_baseline(recorded, &installed)?
                };
                (expected, false, false, true)
            }
            (Some(recorded), Some(actual))
                if recorded.hash_version() == VENDOR_HASH_VERSION_CANONICAL_LF =>
            {
                let matches = actual == recorded.sha256;
                (Some(recorded.sha256.clone()), matches, false, !matches)
            }
            (Some(recorded), Some(actual)) => {
                if legacy_actual_sha256.as_deref() == Some(recorded.sha256.as_str()) {
                    (Some(actual.to_string()), true, false, false)
                } else if let Some(baseline) =
                    verified_legacy_vendor_baseline(recorded, &installed)?
                {
                    let matches = actual == baseline;
                    (Some(baseline), matches, false, !matches)
                } else {
                    (None, false, true, false)
                }
            }
        };
    let update_available = match recorded.as_ref() {
        None => true,
        Some(recorded) if recorded.hash_version() == VENDOR_HASH_VERSION_CANONICAL_LF => {
            recorded.sha256 != installed.sha256
        }
        Some(recorded) => {
            verified_legacy_vendor_baseline(recorded, &installed)?.is_none_or(|baseline| {
                recorded.release_id != installed.release_id || baseline != installed.sha256
            })
        }
    };
    Ok(VendorStatus {
        recorded,
        installed,
        expected_sha256,
        actual_sha256,
        actual_legacy_sha256: legacy_actual_sha256,
        pin_verified,
        legacy_pin_unverified,
        local_changes,
        update_available,
    })
}

fn validate_read_only_vendor(
    workspace_root: &Path,
    manifest: &ProjectManifest,
) -> Result<(), String> {
    if manifest.vendor.is_none() {
        return Ok(());
    }
    let status = inspect_project_vendor(workspace_root, manifest)?;
    let Some(_actual_sha256) = status.actual_sha256.as_deref() else {
        return Err("read-only symbol query did not update files: checked-in vendor snapshot is missing; run 'stasis vendor status' then 'stasis vendor update'".to_string());
    };
    if status.legacy_pin_unverified {
        return Err("read-only symbol query did not update files: legacy vendor hash version 1 cannot be verified against a trusted release baseline; run 'stasis vendor status' then 'stasis vendor update'".to_string());
    }
    if status.local_changes
        && status.actual_sha256.as_deref() == Some(status.installed.sha256.as_str())
    {
        return Err("read-only symbol query did not update files: checked-in vendor snapshot has an inconsistent manifest fingerprint; run 'stasis vendor status' then 'stasis vendor update'".to_string());
    }
    if status.local_changes {
        return Err("read-only symbol query did not update files: checked-in vendor snapshot has local changes; run 'stasis vendor status' then 'stasis vendor update'".to_string());
    }
    if !status.update_available {
        return Ok(());
    }
    Err(format!(
        "read-only symbol query did not update files: checked-in vendor snapshot is stale for the selected toolchain; run 'stasis vendor status' then 'stasis vendor update'"
    ))
}

fn vendor_status_message(status: &VendorStatus, current: bool) -> String {
    let selected = format!(
        "selected release '{}' hash version {} SHA-256 {}",
        status.installed.release_id,
        status.installed.hash_version(),
        status.installed.sha256
    );
    let recorded = status.recorded.as_ref().map_or_else(
        || "no vendor pin is recorded".to_string(),
        |recorded| {
            format!(
                "recorded release '{}' hash version {} SHA-256 {}",
                recorded.release_id,
                recorded.hash_version(),
                recorded.sha256
            )
        },
    );
    let canonical_actual = status.actual_sha256.as_deref().unwrap_or("missing");
    if current {
        return format!(
            "Stasis vendor is current (canonical hash version 2 SHA-256 {canonical_actual})"
        );
    }
    if status.local_changes {
        let expected = status.expected_sha256.as_deref().unwrap_or("unavailable");
        if status.actual_sha256.is_none() {
            return format!(
                "Stasis vendor snapshot is missing: {recorded}; expected canonical hash version 2 SHA-256 {expected}, actual missing. Review the checkout, then run 'stasis vendor update' to restore the selected snapshot."
            );
        }
        return format!(
            "Stasis vendor has local changes: expected canonical hash version 2 SHA-256 {expected}, actual {canonical_actual}. Review tracked changes with 'git diff -- vendor/stasis stasis.json' and inspect ignored or untracked files with 'git status --ignored --short -- vendor/stasis'; run 'stasis vendor update' to replace it from the selected release."
        );
    }
    if status.legacy_pin_unverified {
        let raw_actual = status
            .actual_legacy_sha256
            .as_deref()
            .unwrap_or("unavailable");
        return format!(
            "legacy Stasis vendor pin is unverified: {recorded}; actual raw hash version 1 SHA-256 {raw_actual}, actual canonical hash version 2 SHA-256 {canonical_actual}. Without a trusted release baseline, checkout conversion cannot be distinguished from real edits; review with 'git diff -- vendor/stasis stasis.json' and run 'stasis vendor update' to migrate explicitly."
        );
    }
    format!(
        "Stasis vendor update is available: {recorded}; {selected}. Run 'stasis vendor update' to adopt the selected snapshot."
    )
}

fn reconcile_project_vendor(
    workspace_root: &Path,
    manifest: &mut ProjectManifest,
) -> Result<(), String> {
    if manifest.vendor.is_none() {
        return Ok(());
    }
    let status = inspect_project_vendor(workspace_root, manifest)?;
    if !status.update_available
        && !status.local_changes
        && status.actual_sha256.as_deref() == Some(status.installed.sha256.as_str())
    {
        return Ok(());
    }
    update_vendor_snapshot(workspace_root, manifest, false)?;
    Ok(())
}

fn transaction_suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    format!("{}-{nanos}", std::process::id())
}

fn serialized_manifest(manifest: &ProjectManifest) -> Result<String, String> {
    let mut contents = serde_json::to_string_pretty(manifest)
        .map_err(|error| format!("failed to serialize manifest: {error}"))?;
    contents.push('\n');
    Ok(contents)
}

fn update_vendor_snapshot(
    workspace_root: &Path,
    manifest: &mut ProjectManifest,
    migrate_legacy_hash: bool,
) -> Result<bool, String> {
    let status = inspect_project_vendor(workspace_root, manifest)?;
    update_vendor_snapshot_with_status(workspace_root, manifest, migrate_legacy_hash, status)
}

fn update_vendor_snapshot_with_status(
    workspace_root: &Path,
    manifest: &mut ProjectManifest,
    migrate_legacy_hash: bool,
    status: VendorStatus,
) -> Result<bool, String> {
    if !status.update_available
        && !status.local_changes
        && !status.legacy_pin_unverified
        && (!migrate_legacy_hash
            || status.recorded.as_ref().is_some_and(|recorded| {
                recorded.hash_version() == VENDOR_HASH_VERSION_CANONICAL_LF
            }))
        && status.actual_sha256.as_deref() == Some(status.installed.sha256.as_str())
    {
        return Ok(false);
    }
    let vendor_root = workspace_root.join("vendor");
    fs::create_dir_all(&vendor_root)
        .map_err(|error| format!("failed to create {}: {error}", vendor_root.display()))?;
    let metadata = fs::symlink_metadata(&vendor_root)
        .map_err(|error| format!("failed to inspect {}: {error}", vendor_root.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!(
            "refusing to write vendored packages through {}",
            vendor_root.display()
        ));
    }

    let suffix = transaction_suffix();
    let target = vendor_root.join("stasis");
    let staging = vendor_root.join(format!(".stasis.sync-{suffix}"));
    let backup = vendor_root.join(format!(".stasis.previous-{suffix}"));
    let manifest_path = workspace_root.join(MANIFEST_NAME);
    let manifest_staging = workspace_root.join(format!("{MANIFEST_NAME}.vendor-sync-{suffix}"));
    let manifest_backup = workspace_root.join(format!("{MANIFEST_NAME}.vendor-previous-{suffix}"));

    if let Err(error) = copy_bundled_vendor_package(&staging) {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    if let Err(error) = validate_vendor_sources(&staging) {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    let staged_hash = vendor_directory_sha256(&staging)?;
    if staged_hash != status.installed.sha256 {
        let _ = fs::remove_dir_all(&staging);
        return Err("staged Stasis vendor fingerprint does not match the toolchain".to_string());
    }

    let mut updated_manifest = manifest.clone();
    updated_manifest.vendor = Some(VendorManifest {
        stasis: status.installed.clone(),
    });
    fs::write(&manifest_staging, serialized_manifest(&updated_manifest)?)
        .map_err(|error| format!("failed to stage {MANIFEST_NAME}: {error}"))?;

    let had_target = target.exists();
    if had_target {
        let metadata = fs::symlink_metadata(&target)
            .map_err(|error| format!("failed to inspect {}: {error}", target.display()))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(format!("refusing to replace {}", target.display()));
        }
        fs::rename(&target, &backup)
            .map_err(|error| format!("failed to stage {}: {error}", target.display()))?;
    }
    if let Err(error) = fs::rename(&staging, &target) {
        if had_target {
            let _ = fs::rename(&backup, &target);
        }
        return Err(format!("failed to publish {}: {error}", target.display()));
    }
    if let Err(error) = fs::rename(&manifest_path, &manifest_backup) {
        let _ = fs::remove_dir_all(&target);
        if had_target {
            let _ = fs::rename(&backup, &target);
        }
        return Err(format!("failed to stage {MANIFEST_NAME}: {error}"));
    }
    if let Err(error) = fs::rename(&manifest_staging, &manifest_path) {
        let _ = fs::rename(&manifest_backup, &manifest_path);
        let _ = fs::remove_dir_all(&target);
        if had_target {
            let _ = fs::rename(&backup, &target);
        }
        return Err(format!("failed to publish {MANIFEST_NAME}: {error}"));
    }
    *manifest = updated_manifest;
    if had_target {
        fs::remove_dir_all(&backup)
            .map_err(|error| format!("failed to clear {}: {error}", backup.display()))?;
    }
    fs::remove_file(&manifest_backup)
        .map_err(|error| format!("failed to clear {}: {error}", manifest_backup.display()))?;
    Ok(true)
}

fn vendor_command(workspace: &Workspace, command: VendorCommand) -> Result<CommandResult, String> {
    match command {
        VendorCommand::Status => {
            let status = inspect_project_vendor(&workspace.root, &workspace.manifest)?;
            let current =
                !status.update_available && !status.local_changes && !status.legacy_pin_unverified;
            let message = vendor_status_message(&status, current);
            Ok(CommandResult::success(
                message,
                json!({
                    "current": current,
                    "update_available": status.update_available,
                    "pin_verified": status.pin_verified,
                    "legacy_pin_unverified": status.legacy_pin_unverified,
                    "local_changes": status.local_changes,
                    "recorded": status.recorded,
                    "recorded_hash_version": status.recorded.as_ref().map(StasisVendorManifest::hash_version),
                    "recorded_sha256": status.recorded.as_ref().map(|recorded| &recorded.sha256),
                    "installed": status.installed,
                    "expected_sha256": status.expected_sha256,
                    "expected_hash_version": VENDOR_HASH_VERSION_CANONICAL_LF,
                    "actual_sha256": status.actual_sha256,
                    "actual_legacy_sha256": status.actual_legacy_sha256,
                    "actual_hash_version": VENDOR_HASH_VERSION_CANONICAL_LF,
                }),
            ))
        }
        VendorCommand::Update => {
            let mut manifest = workspace.manifest.clone();
            let changed = update_vendor_snapshot(&workspace.root, &mut manifest, true)?;
            Ok(CommandResult::success(
                if changed {
                    "updated vendor/stasis from the selected toolchain".to_string()
                } else {
                    "Stasis vendor is already current".to_string()
                },
                json!({
                    "changed": changed,
                    "release_id": manifest.vendor.as_ref().map(|vendor| &vendor.stasis.release_id),
                    "sha256": manifest.vendor.as_ref().map(|vendor| &vendor.stasis.sha256),
                    "hash_version": manifest.vendor.as_ref().and_then(|vendor| vendor.stasis.hash_version),
                }),
            ))
        }
    }
}

fn prepare_workspace(workspace: &Workspace) -> Result<CommandResult, String> {
    if workspace.manifest.stdlib.as_deref() != Some("toolchain") {
        return Ok(CommandResult::success(
            "toolchain stdlib preparation is not needed for this workspace",
            json!({"prepared": false, "stdlib": workspace.manifest.stdlib}),
        ));
    }

    sync_toolchain_stdlib(&workspace.root)?;
    Ok(CommandResult::success(
        "prepared the selected toolchain stdlib in .stasis_cache/toolchain/src",
        json!({
            "prepared": true,
            "stdlib": "toolchain",
            "path": ".stasis_cache/toolchain/src",
        }),
    ))
}

fn canonical_workspace_root(root: &Path) -> Result<PathBuf, String> {
    let canonical = root
        .canonicalize()
        .map_err(|error| format!("failed to resolve workspace root: {error}"))?;
    #[cfg(windows)]
    {
        let text = canonical.to_string_lossy();
        if text.starts_with(r"\\?\UNC\") {
            return Err("workspace root must not use a UNC path".to_string());
        }
        if let Some(path) = text.strip_prefix(r"\\?\") {
            return Ok(PathBuf::from(path));
        }
    }
    Ok(canonical)
}

fn find_workspace_root(start: &Path) -> Option<PathBuf> {
    let mut current = start.to_path_buf();
    loop {
        if current.join(MANIFEST_NAME).is_file() {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

fn format_workspace(workspace: &Workspace, check: bool) -> Result<CommandResult, String> {
    let mut files = Vec::new();
    let source_root = workspace.root.join("src");
    let test_root = workspace.root.join(&workspace.manifest.tests);
    validate_workspace_destination(workspace, "source directory", &source_root)?;
    validate_workspace_destination(workspace, "test directory", &test_root)?;
    collect_stasis_files(&source_root, &mut files)?;
    collect_stasis_files(&test_root, &mut files)?;
    format_files(&workspace.root, files, check)
}

fn format_explicit_paths(paths: &[PathBuf], check: bool) -> Result<CommandResult, String> {
    let root =
        env::current_dir().map_err(|error| format!("failed to read current directory: {error}"))?;
    let mut files = Vec::new();
    for input in paths {
        let path = absolute_path(input)?;
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("failed to inspect {}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!("refusing to format symlink {}", path.display()));
        }
        if metadata.is_dir() {
            collect_stasis_files(&path, &mut files)?;
        } else if path.extension().and_then(|value| value.to_str()) == Some("stasis") {
            files.push(path);
        } else {
            return Err(format!(
                "expected a .stasis file or directory: {}",
                path.display()
            ));
        }
    }
    format_files(&root, files, check)
}

fn format_files(
    root: &Path,
    mut files: Vec<PathBuf>,
    check: bool,
) -> Result<CommandResult, String> {
    files.sort();
    files.dedup();
    struct FormatChange {
        path: PathBuf,
        relative: String,
        original: String,
        formatted: String,
    }

    let mut changes = Vec::new();
    for file in files {
        let original = fs::read_to_string(&file)
            .map_err(|error| format!("failed to read {}: {error}", file.display()))?;
        let formatted = format_source(&original)
            .map_err(|error| format!("failed to format {}: {error}", file.display()))?;
        let reformatted = format_source(&formatted)
            .map_err(|error| format!("failed to verify {}: {error}", file.display()))?;
        if formatted != reformatted {
            return Err(format!(
                "formatter is not idempotent for {}",
                file.display()
            ));
        }
        if original != formatted {
            changes.push(FormatChange {
                relative: relative_display(root, &file),
                path: file,
                original,
                formatted,
            });
        }
    }
    let changed = changes
        .iter()
        .map(|change| change.relative.clone())
        .collect::<Vec<_>>();
    if check && !changed.is_empty() {
        return Err(format!("formatting required: {}", changed.join(", ")));
    }
    if !check {
        for (index, change) in changes.iter().enumerate() {
            if let Err(error) = fs::write(&change.path, &change.formatted) {
                let mut rollback_errors = Vec::new();
                for applied in changes[..=index].iter().rev() {
                    if let Err(rollback_error) = fs::write(&applied.path, &applied.original) {
                        rollback_errors
                            .push(format!("{}: {rollback_error}", applied.path.display()));
                    }
                }
                let rollback = if rollback_errors.is_empty() {
                    "previous writes were rolled back".to_string()
                } else {
                    format!("rollback also failed for {}", rollback_errors.join(", "))
                };
                return Err(format!(
                    "failed to write {}: {error}; {rollback}",
                    change.path.display()
                ));
            }
        }
    }
    Ok(CommandResult::success(
        if changed.is_empty() {
            "all Stasis files are formatted".to_string()
        } else {
            format!("formatted {} file(s)", changed.len())
        },
        json!({"changed": changed, "check": check}),
    ))
}

fn check_workspace(workspace: &Workspace) -> Result<CommandResult, String> {
    desktop_native_adapter_provenance(workspace)?;
    if let Some(resources) = workspace
        .manifest
        .android
        .as_ref()
        .and_then(|android| android.launcher_resources.as_deref())
    {
        let directory = workspace.root.join(resources);
        if !directory.is_dir() {
            return Err(format!(
                "android.launcher_resources must name an existing directory: {}",
                directory.display()
            ));
        }
    }
    if let Some(font_subsetting) = workspace
        .manifest
        .release
        .as_ref()
        .and_then(|release| release.font_subsetting.as_ref())
    {
        crate::release_assets::validate_font_subsetting_manifest(
            Some(&workspace.root),
            font_subsetting,
        )?;
    }
    let jit = compile_workspace_jit(workspace)?;
    validate_compiled_workspace_assets(workspace, &jit)?;
    Ok(CommandResult::success(
        format!("checked {}", workspace.manifest.name),
        json!({
            "name": workspace.manifest.name,
            "entry": workspace.manifest.entry,
            "functions_emitted": jit.artifacts().len(),
        }),
    ))
}

fn validate_compiled_workspace_assets(
    workspace: &Workspace,
    jit: &JitProcess,
) -> Result<Option<stasis_assets::ResolvedAssetManifest>, String> {
    let snapshot = jit
        .program_snapshot()
        .ok_or_else(|| "asset validation compile produced no ProgramSnapshot".to_string())?;
    validate_program_snapshot_assets(workspace, snapshot)
}

fn validate_program_snapshot_assets(
    workspace: &Workspace,
    snapshot: &ProgramSnapshot,
) -> Result<Option<stasis_assets::ResolvedAssetManifest>, String> {
    let manifest = if workspace.root.join(DEFAULT_ASSET_MANIFEST_PATH).is_file() {
        Some(
            load_project_asset_manifest(&workspace.root, AssetLimits::default())
                .map_err(|error| format!("failed to resolve project assets: {error}"))?,
        )
    } else {
        None
    };
    crate::release_assets::validate_snapshot_assets(&workspace.root, snapshot, manifest.as_ref())?;
    Ok(manifest)
}

fn generated_settings_path(workspace: &Workspace) -> String {
    let _ = workspace;
    project_settings::GENERATED_SETTINGS_FILE.to_string()
}

fn project_compilation_configuration(
    workspace: &Workspace,
) -> Result<ProjectCompilationConfiguration, String> {
    desktop_native_adapter_provenance(workspace)?;
    Ok(ProjectCompilationConfiguration {
        configuration: workspace.project_configuration()?.clone(),
        generated_path: generated_settings_path(workspace),
        generated_source: workspace.generated_settings_source()?.to_string(),
        sprite_atlas_page_size: configured_sprite_atlas_page_size(
            workspace.manifest.graphics.as_ref(),
        )?,
        shrink_unused_sprites: configured_shrink_unused_sprites(
            workspace.manifest.graphics.as_ref(),
        ),
        desktop_native_adapter: workspace
            .manifest
            .desktop
            .as_ref()
            .map(|desktop| desktop.native_adapter.clone()),
    })
}

fn project_configuration_provenance(workspace: &Workspace) -> Result<Value, String> {
    let configuration = workspace.project_configuration()?;
    if !workspace.manifest.uses_included_libraries() {
        return Ok(project_settings::provenance_summary(configuration));
    }
    let target = CanonicalTarget::parse(&configuration.target).ok_or_else(|| {
        format!(
            "project configuration has unknown target '{}'",
            configuration.target
        )
    })?;
    let libraries = included_libraries::resolve(
        workspace.manifest.manifest_version,
        workspace.manifest.libraries.as_ref(),
        workspace.manifest.capabilities.as_ref(),
        target,
    )?;
    let included = serde_json::to_value(libraries)
        .map_err(|error| format!("failed to serialize library provenance: {error}"))?;
    Ok(project_settings::provenance_summary_with_libraries(
        configuration,
        &included,
    ))
}

fn validate_snapshot_project_configuration(
    workspace: &Workspace,
    snapshot: &ProgramSnapshot,
    context: &str,
) -> Result<(), String> {
    if snapshot.project_configuration() != Some(workspace.project_configuration()?) {
        return Err(format!(
            "{context} ProgramSnapshot project configuration differs from the resolved workspace target"
        ));
    }
    Ok(())
}

fn configure_jit_project(workspace: &Workspace, process: &mut JitProcess) -> Result<(), String> {
    process.set_project_configuration(workspace.project_configuration()?.clone());
    let generated_source = workspace.generated_settings_source()?;
    if !generated_source.is_empty() {
        process.upsert_file(
            generated_settings_path(workspace),
            generated_source.to_string(),
        );
    }
    Ok(())
}

fn configure_aot_project(workspace: &Workspace, process: &mut AotProcess) -> Result<(), String> {
    process.set_project_configuration(workspace.project_configuration()?.clone());
    let generated_source = workspace.generated_settings_source()?;
    if !generated_source.is_empty() {
        process.upsert_file(
            generated_settings_path(workspace),
            generated_source.to_string(),
        );
    }
    Ok(())
}

fn configure_wasm_project(workspace: &Workspace, process: &mut WasmProcess) -> Result<(), String> {
    process.set_project_configuration(workspace.project_configuration()?.clone());
    let generated_source = workspace.generated_settings_source()?;
    if !generated_source.is_empty() {
        process.upsert_file(
            generated_settings_path(workspace),
            generated_source.to_string(),
        );
    }
    Ok(())
}

fn validate_included_library_imports(
    workspace: &Workspace,
    files: &[WorkshopSourceFile],
) -> Result<(), String> {
    if !workspace.manifest.uses_included_libraries() {
        return Ok(());
    }
    let (_, client_enabled) = workspace.network_roles()?;
    if client_enabled {
        return Ok(());
    }
    const NETWORK_CLIENT_MODULE: &str = "/stdlib/network_client.stasis";
    for file in files {
        let normalized_file = file.path.replace('\\', "/");
        if normalized_file.ends_with(NETWORK_CLIENT_MODULE) {
            continue;
        }
        let imports = workshop_direct_import_files(files, Path::new(&file.path))?;
        if imports
            .iter()
            .map(|path| path.replace('\\', "/"))
            .any(|path| path.ends_with(NETWORK_CLIENT_MODULE))
        {
            return Err(format!(
                "library {} is disabled for {}; imported by {}",
                included_libraries::NETWORK_LIBRARY_ID,
                workspace.project_configuration()?.target,
                relative_display(&workspace.root, Path::new(&file.path))
            ));
        }
    }
    Ok(())
}

fn compile_workspace_jit(workspace: &Workspace) -> Result<JitProcess, String> {
    compile_workspace_jit_with_options(workspace, false, None)
}

fn compile_workspace_jit_with_debug(
    workspace: &Workspace,
    debug_instrumentation: bool,
) -> Result<JitProcess, String> {
    compile_workspace_jit_with_options(workspace, debug_instrumentation, None)
}

fn compile_workspace_jit_with_options(
    workspace: &Workspace,
    debug_instrumentation: bool,
    extern_profile: Option<JitExternProfile>,
) -> Result<JitProcess, String> {
    let entry = workspace.root.join(&workspace.manifest.entry);
    validate_workspace_destination(workspace, "entry", &entry)?;
    let files =
        load_workshop_edit_workspace(&workspace.root, Path::new(&workspace.manifest.entry))?;
    validate_included_library_imports(workspace, &files)?;
    let files = workshop_reachable_files(&files, Path::new(&workspace.manifest.entry))?;
    let mut jit = JitProcess::new();
    configure_jit_project(workspace, &mut jit)?;
    jit.set_debug_instrumentation(debug_instrumentation)?;
    if let Some(profile) = extern_profile {
        jit.set_extern_profile(profile)?;
    }
    jit.set_project_root(display_path(&workspace.root))?;
    jit.set_required_emit_roots(&runtime_analysis_roots());
    let mut sources = BTreeMap::new();
    for file in files {
        let path = workspace.root.join(&file.path);
        let path = path.canonicalize().unwrap_or(path);
        let path = path.to_string_lossy().to_string();
        sources.insert(path.clone(), file.source.clone());
        jit.upsert_file(path, file.source);
    }
    jit.compile().map_err(|error| {
        if let Some(diagnostic) = jit.last_source_diagnostic() {
            let source =
                source_for_diagnostic(&sources, &workspace.root, &diagnostic.path).unwrap_or("");
            let (line, column) = line_column(source, diagnostic.start);
            let display_message = format!(
                "{}:{}:{}: {}",
                diagnostic.path, line, column, diagnostic.message
            );
            encoded_source_diagnostic(diagnostic, display_message)
        } else {
            format!("{error:?}")
        }
    })?;
    validate_snapshot_project_configuration(
        workspace,
        jit.program_snapshot()
            .ok_or_else(|| "JIT compile produced no ProgramSnapshot".to_string())?,
        "JIT compile",
    )?;
    Ok(jit)
}

fn compile_workspace_mobile_costs(workspace: &Workspace) -> Result<(u64, u64), String> {
    let files =
        load_workshop_edit_workspace(&workspace.root, Path::new(&workspace.manifest.entry))?;
    validate_included_library_imports(workspace, &files)?;
    let files = workshop_reachable_files(&files, Path::new(&workspace.manifest.entry))?;
    let mut aot = AotProcess::new();
    configure_aot_project(workspace, &mut aot)?;
    aot.set_project_root(display_path(&workspace.root))?;
    aot.set_target(AotTarget::android_arm64_default());
    aot.set_required_emit_roots(&runtime_analysis_roots());
    for file in files {
        let path = workspace.root.join(&file.path);
        let path = path.canonicalize().unwrap_or(path);
        aot.upsert_file(path.to_string_lossy().to_string(), file.source);
    }
    aot.compile().map_err(|error| format!("{error:?}"))?;
    validate_snapshot_project_configuration(
        workspace,
        aot.program_snapshot()
            .ok_or_else(|| "mobile cost compile produced no ProgramSnapshot".to_string())?,
        "mobile cost compile",
    )?;
    let code_bytes = aot
        .artifacts()
        .iter()
        .try_fold(0u64, |total, artifact| {
            total.checked_add(artifact.object_bytes_len as u64)
        })
        .ok_or_else(|| "AOT object byte estimate overflow".to_string())?;
    let literal_bytes = aot
        .string_literals()
        .values()
        .try_fold(0u64, |total, literal| {
            total.checked_add(literal.len() as u64)
        })
        .ok_or_else(|| "literal data byte estimate overflow".to_string())?;
    Ok((code_bytes, literal_bytes))
}

fn runtime_analysis_roots() -> Vec<String> {
    ["main", "tick", "render", "on_code_swap"]
        .into_iter()
        .map(str::to_string)
        .collect()
}

fn validate_fresh_runtime(
    workspace: &Workspace,
    frames: u32,
    requirements_json: &str,
    setup: &str,
    tick: &str,
    render: &str,
    audio_device_profile_path: Option<&Path>,
) -> Result<CommandResult, String> {
    if frames > 600 {
        return Err("frames exceeds the 600-frame limit".to_string());
    }
    let requirements = serde_json::from_str::<Vec<RuntimeValidationRequirement>>(requirements_json)
        .map_err(|error| format!("invalid runtime validation requirements: {error}"))?;
    if requirements.is_empty() || requirements.len() > 16 {
        return Err("requirements must contain 1..=16 checks".to_string());
    }
    for (label, name) in [("setup", setup), ("tick", tick), ("render", render)] {
        if name.is_empty()
            || !name.bytes().enumerate().all(|(index, byte)| {
                byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
            })
        {
            return Err(format!(
                "fresh validation {label} must be a Stasis identifier"
            ));
        }
    }
    let entry = workspace.root.join(&workspace.manifest.entry);
    validate_workspace_destination(workspace, "entry", &entry)?;
    let audio_device_profile = audio_device_profile_path
        .map(|path| record::load_audio_device_profile(workspace, path, None))
        .transpose()?;
    let audio_gfx = audio_device_profile
        .as_ref()
        .map(|_| stasis_dynload::StasisGraphicsApi::load_default())
        .transpose()?;
    if let Some(gfx) = audio_gfx.as_ref() {
        gfx.set_recording_audio_config(true)?;
    }
    let _recording_audio_guard = audio_gfx.as_ref().map(RecordingAudioConfigGuard::new);
    let mut audio_simulation = match (audio_gfx.as_ref(), audio_device_profile) {
        (Some(gfx), Some(profile)) => Some(RecordingAudioDeviceSimulation::new(gfx, profile)?),
        _ => None,
    };
    let source = fs::read_to_string(&entry)
        .map_err(|error| format!("failed to read entry {}: {error}", entry.display()))?;
    let mut jit = JitProcess::new();
    configure_jit_project(workspace, &mut jit)?;
    jit.set_project_root(display_path(&workspace.root))?;
    jit.set_required_emit_roots(&[setup.to_string(), tick.to_string(), render.to_string()]);
    jit.upsert_file(display_path(&entry), source);
    jit.compile()
        .map_err(|error| format!("fresh validation compile failed: {error:?}"))?;
    if let Some(simulation) = audio_simulation.as_mut() {
        simulation.advance_to_tick(0)?;
    }
    execute_noarg_entry(&jit, setup)?;
    for tick_index in 0..frames {
        if let Some(simulation) = audio_simulation.as_mut() {
            simulation.advance_to_tick(u64::from(tick_index))?;
        }
        execute_noarg_entry(&jit, tick)?;
        if let Some(simulation) = audio_simulation.as_mut() {
            simulation.finish_tick(tick_index.saturating_add(1))?;
        }
    }
    if let Some(simulation) = audio_simulation.as_mut() {
        simulation.advance_to_tick(u64::from(frames))?;
    }
    execute_noarg_entry(&jit, render)?;

    let mut requirements_met = true;
    let mut checks = Vec::with_capacity(requirements.len());
    for requirement in requirements {
        let actual = serde_json::to_value(jit.read_global_scalar(&requirement.path)?)
            .map_err(|error| format!("failed encoding {}: {error}", requirement.path))?
            .get("value")
            .cloned()
            .ok_or_else(|| {
                format!(
                    "inspection for {} returned no scalar value",
                    requirement.path
                )
            })?;
        let passed = compare_live_validation_values(&actual, &requirement.op, &requirement.value)?;
        requirements_met &= passed;
        checks.push(json!({
            "path": requirement.path,
            "op": requirement.op,
            "expected": requirement.value,
            "actual": actual,
            "passed": passed,
        }));
    }
    let mut data = json!({
        "baseline": "fresh",
        "entrypoints": {"setup": setup, "tick": tick, "render": render},
        "frames": frames,
        "requirements_met": requirements_met,
        "checks": checks,
    });
    let audio_health = audio_simulation
        .as_ref()
        .map(RecordingAudioDeviceSimulation::health)
        .transpose()?;
    let audio_failed = audio_health
        .as_ref()
        .is_some_and(|health| health.status == "failed");
    if let Some(health) = audio_health {
        data["audio_health"] = serde_json::to_value(&health)
            .map_err(|error| format!("failed to encode audio health report: {error}"))?;
    }
    let result = CommandResult {
        code: i32::from(audio_failed),
        disposition: CommandResultDisposition::Success,
        human: if audio_failed {
            "fresh runtime audio validation failed".to_string()
        } else {
            "fresh runtime validation complete".to_string()
        },
        data,
    };
    Ok(result)
}

struct RecordingAudioConfigGuard<'a>(&'a stasis_dynload::StasisGraphicsApi);

impl<'a> RecordingAudioConfigGuard<'a> {
    fn new(gfx: &'a stasis_dynload::StasisGraphicsApi) -> Self {
        Self(gfx)
    }
}

impl Drop for RecordingAudioConfigGuard<'_> {
    fn drop(&mut self) {
        let _ = self.0.set_recording_audio_config(false);
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_runtime_command(
    workspace: &Workspace,
    path: String,
    op: String,
    value: String,
    frames: u32,
    setup: String,
    tick: String,
    render: String,
    audio_device_profile_path: Option<&Path>,
) -> Result<CommandResult, String> {
    let expected = serde_json::from_str(&value).unwrap_or(Value::String(value));
    let requirements = serde_json::to_string(&[RuntimeValidationRequirement {
        path: path.clone(),
        op: op.clone(),
        value: expected,
    }])
    .map_err(|error| format!("failed encoding runtime requirement: {error}"))?;
    let result = validate_fresh_runtime(
        workspace,
        frames,
        &requirements,
        &setup,
        &tick,
        &render,
        audio_device_profile_path,
    )?;
    if result.code != 0 {
        return Ok(result);
    }
    if !result
        .data
        .get("requirements_met")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let check = result
            .data
            .get("checks")
            .and_then(Value::as_array)
            .and_then(|checks| checks.first())
            .cloned()
            .unwrap_or(Value::Null);
        return Err(format!(
            "runtime validation failed: {path} {op} {}; actual {}",
            scalar_text(check.get("expected").unwrap_or(&Value::Null)),
            scalar_text(check.get("actual").unwrap_or(&Value::Null)),
        ));
    }
    let check = result
        .data
        .get("checks")
        .and_then(Value::as_array)
        .and_then(|checks| checks.first())
        .cloned()
        .unwrap_or(Value::Null);
    Ok(CommandResult::success(
        format!(
            "runtime validation passed: {path} {op} {} (actual {}, {frames} frame(s))",
            scalar_text(check.get("expected").unwrap_or(&Value::Null)),
            scalar_text(check.get("actual").unwrap_or(&Value::Null)),
        ),
        result.data,
    ))
}

fn execute_noarg_entry(jit: &JitProcess, name: &str) -> Result<(), String> {
    match jit.execute_i32_noarg_by_name(name) {
        Ok(_) => Ok(()),
        Err(error) if error.contains("not i32-returning") => jit.execute_void_noarg_by_name(name),
        Err(error) => Err(error),
    }
}

fn test_workspace(workspace: &Workspace, path: Option<&Path>) -> Result<CommandResult, String> {
    let result = test_workspace_report(workspace, path)?;
    if let CommandResultDisposition::TestFailure { message } = &result.disposition {
        return Err(message.clone());
    }
    Ok(result)
}

fn test_workspace_report(
    workspace: &Workspace,
    path: Option<&Path>,
) -> Result<CommandResult, String> {
    let directory = path
        .map(|value| workspace.root.join(value))
        .unwrap_or_else(|| workspace.root.join(&workspace.manifest.tests));
    validate_workspace_destination(workspace, "test directory", &directory)?;
    let manifest = if workspace.root.join(DEFAULT_ASSET_MANIFEST_PATH).is_file() {
        Some(
            load_project_asset_manifest(&workspace.root, AssetLimits::default())
                .map_err(|error| format!("failed to resolve test assets: {error}"))?,
        )
    } else {
        None
    };
    let data_binding_paths = resolve_play_data_binding_paths(
        &workspace.root.join(&workspace.manifest.entry),
        &workspace.root,
        None,
        None,
    )?;
    let mut session = StasisTestRunSession::new();
    session.set_project_configuration(
        workspace.project_configuration()?.clone(),
        generated_settings_path(workspace),
        workspace.generated_settings_source()?.to_string(),
    );
    let summary = stasis::run_jit_tests_in_directory_with_project_root_session_and_validator(
        &directory,
        &workspace.root,
        &mut session,
        |jit| {
            let snapshot = jit
                .program_snapshot()
                .ok_or_else(|| "test compilation did not publish a program snapshot".to_string())?;
            crate::release_assets::validate_snapshot_assets(
                &workspace.root,
                snapshot,
                manifest.as_ref(),
            )?;
            load_and_apply_play_data_bindings_for_test(&data_binding_paths, jit)?;
            Ok(())
        },
    )?;
    let scenarios = headless::run_scenarios(workspace, &directory)?;
    let failed = summary.tests_failed > 0 || scenarios.cases_failed > 0;
    let message = format!(
        "{} test(s) and {} scenario case(s) failed: {}",
        summary.tests_failed,
        scenarios.cases_failed,
        summary
            .failures
            .iter()
            .chain(scenarios.failures.iter())
            .cloned()
            .collect::<Vec<_>>()
            .join(" | ")
    );
    let human_summary = if failed {
        message.clone()
    } else {
        format!(
            "{} test(s) passed in {} file(s); {} scenario case(s) passed",
            summary.tests_passed, summary.files_with_tests, scenarios.cases_passed
        )
    };
    let human = format!("{human_summary}\n{}", format_test_timing_line(&summary));
    let data = json!({
        "files_discovered": summary.files_discovered,
        "files_with_tests": summary.files_with_tests,
        "tests_discovered": summary.tests_discovered,
        "tests_run": summary.tests_run,
        "tests_passed": summary.tests_passed,
        "tests_failed": summary.tests_failed,
        "passed_tests": summary.passed_tests,
        "failures": summary.failures,
        "scenarios_discovered": scenarios.scenarios_discovered,
        "scenario_cases_run": scenarios.cases_run,
        "scenario_cases_passed": scenarios.cases_passed,
        "scenario_cases_failed": scenarios.cases_failed,
        "scenario_failures": scenarios.failures,
        "scenario_failure_receipts": scenarios.failure_receipts,
        "timing_discovery_us": summary.timing_discovery_us,
        "timing_prepare_us": summary.timing_prepare_us,
        "timing_compile_us": summary.timing_compile_us,
        "timing_execute_us": summary.timing_execute_us,
        "timing_total_us": summary.timing_total_us,
    });
    if failed {
        return Ok(CommandResult::test_failure(human, message, data));
    }
    Ok(CommandResult::success(human, data))
}

fn format_test_timing_line(summary: &StasisTestRunSummary) -> String {
    format!(
        "timings: discovery={:.3}ms prepare={:.3}ms compile={:.3}ms execute={:.3}ms total={:.3}ms",
        summary.timing_discovery_us as f64 / 1000.0,
        summary.timing_prepare_us as f64 / 1000.0,
        summary.timing_compile_us as f64 / 1000.0,
        summary.timing_execute_us as f64 / 1000.0,
        summary.timing_total_us as f64 / 1000.0,
    )
}

fn run_workspace(
    workspace: &Workspace,
    _headless: bool,
    ticks: u64,
    fast_forward: bool,
) -> Result<CommandResult, String> {
    let jit = compile_workspace_jit(workspace)?;
    let guest_exit = match jit.execute_i32_noarg_by_name("main") {
        Ok(value) => value,
        Err(error) if error.contains("not i32-returning") => {
            jit.execute_void_noarg_by_name("main")?;
            0
        }
        Err(error) => return Err(error),
    };
    let run = headless::run_ticks(&jit, ticks)?;
    Ok(CommandResult {
        code: guest_exit,
        disposition: CommandResultDisposition::Success,
        human: format!(
            "program exited with code {guest_exit} after {} headless tick(s)",
            run.ticks_executed
        ),
        data: json!({
            "exit_code": guest_exit,
            "backend": "jit",
            "headless": true,
            "ticks_executed": run.ticks_executed,
            "fast_forward": fast_forward,
            "state_hash": run.state_hash,
        }),
    })
}

fn run_workspace_watch(workspace: &Workspace) -> Result<CommandResult, String> {
    let entry = workspace.root.join(&workspace.manifest.entry);
    run_play_in_process_with_window_title_and_project_configuration(
        &entry,
        Some(&workspace.root),
        None,
        None,
        16_000,
        None,
        &workspace.manifest.name,
        project_compilation_configuration(workspace)?,
    )?;
    Ok(CommandResult::success(
        "graphical watch session ended",
        json!({"backend": "jit", "headless": false, "watch": true}),
    ))
}

fn replay_workspace(
    workspace: &Workspace,
    recording: &Path,
    entry: Option<&Path>,
    tick_sleep_us: u64,
) -> Result<CommandResult, String> {
    let entry = entry.unwrap_or_else(|| Path::new(&workspace.manifest.entry));
    validate_relative_path("replay entry", entry)?;
    let entry = workspace.root.join(entry);
    validate_workspace_destination(workspace, "replay entry", &entry)?;
    let recording = absolute_path(recording)?;
    run_play_in_process_with_replay_and_project_configuration(
        &entry,
        Some(&workspace.root),
        None,
        None,
        None,
        tick_sleep_us,
        None,
        Some(&workspace.manifest.name),
        None,
        None,
        PlayReplayConfig::Replay(recording.clone()),
        project_compilation_configuration(workspace)?,
    )?;
    Ok(CommandResult::success(
        format!("replayed {}", recording.display()),
        json!({
            "backend": "jit",
            "recording": recording,
            "verified": true,
        }),
    ))
}

#[allow(clippy::too_many_arguments)]
fn run_workspace_live(
    workspace: &Workspace,
    entry: &Path,
    watch_dir: Option<&Path>,
    data_bind: &[PathBuf],
    script: Option<&Path>,
    json_lines: bool,
    stdio: bool,
    supervised_live: bool,
    evidence_root: Option<&Path>,
    tick_sleep_micros: u64,
    max_ticks: Option<u64>,
) -> Result<CommandResult, String> {
    if supervised_live && (!stdio || script.is_some() || json_lines || max_ticks.is_some()) {
        return Err("supervised live requires interactive private-pipe mode".to_string());
    }
    if supervised_live != evidence_root.is_some() {
        return Err("supervised live requires an evidence root".to_string());
    }
    if !data_bind.is_empty() && data_bind.len() != 2 {
        return Err("--data-bind requires DATA_PATH and STRUCT_META_PATH".to_string());
    }
    let (entry_path, entry_relative) = resolve_live_entry(workspace, entry)?;
    validate_optional_workspace_path(workspace, "watch directory", watch_dir)?;
    validate_optional_workspace_path(workspace, "live script", script)?;
    for path in data_bind {
        validate_relative_path("data binding", path)?;
        validate_workspace_destination(workspace, "data binding", &workspace.root.join(path))?;
    }
    let data_json = data_bind.first().map(|path| workspace.root.join(path));
    let data_meta = data_bind.get(1).map(|path| workspace.root.join(path));
    let watch_dir = watch_dir.map(|path| workspace.root.join(path));
    let (client, server) = live_session(stasis_runner::live::DEFAULT_LIVE_QUEUE_CAPACITY);
    let transport = if stdio { "stdio" } else { "script" };
    let script = script.map(|path| workspace.root.join(path));
    let (supervised_control, supervised_response, supervised_capture_root, supervised_host) =
        if supervised_live {
            let (control, response, capture_root) = stasis_network::supervision::take_child_pipes()
                .map_err(|_| "supervised live pipes are invalid".to_string())?
                .into_parts();
            let requested_root =
                validate_supervised_live_evidence_root(evidence_root.expect("required above"))?;
            let inherited_root = capture_root
                .canonicalize()
                .map_err(|_| "supervised live evidence root is invalid".to_string())?;
            if inherited_root != requested_root {
                return Err(
                    "supervised live evidence root did not match its inherited handle".into(),
                );
            }
            let bundle = build_supervised_live_network_bundle(workspace)?;
            let host = stasis_dynload::SupervisedNetworkHostGuard::start(&bundle)
                .map_err(|_| "supervised live network host could not start".to_string())?;
            (
                Some(control),
                Some(response),
                Some(requested_root),
                Some(host),
            )
        } else {
            (None, None, None, None)
        };
    let terminal = match (supervised_control, supervised_response) {
        (Some(control), Some(response)) => {
            thread::spawn(move || run_supervised_live_terminal(client, control, response))
        }
        (None, None) => {
            thread::spawn(move || run_live_terminal(client, script.as_deref(), json_lines, stdio))
        }
        _ => return Err("supervised live pipes are incomplete".to_string()),
    };
    let config = LiveRunConfig::new(
        workspace.root.clone(),
        entry_relative,
        PathBuf::from(&workspace.manifest.output),
    )
    .with_window_title(&workspace.manifest.name);
    let config = match (supervised_capture_root.as_ref(), supervised_host.as_ref()) {
        (Some(capture_root), Some(host)) => config
            .with_supervised_capture_root(capture_root.clone())
            .with_supervised_host(host.clone()),
        (None, None) => config,
        _ => return Err("supervised live setup is incomplete".to_string()),
    };
    let run_result = run_live_in_process_with_data_and_project_configuration(
        &entry_path,
        watch_dir.as_deref(),
        data_json.as_deref(),
        data_meta.as_deref(),
        tick_sleep_micros,
        max_ticks,
        server,
        config,
        project_compilation_configuration(workspace)?,
    );
    if !wait_for_live_terminal_shutdown(&terminal, run_result.is_ok()) {
        return match run_result {
            Ok(()) => Err("live runner ended before the terminal session completed".to_string()),
            Err(error) => Err(error),
        };
    }
    let terminal_result = terminal
        .join()
        .map_err(|_| "live terminal thread panicked".to_string())?;
    run_result?;
    terminal_result?;
    Ok(CommandResult::success(
        if stdio {
            String::new()
        } else {
            "interactive live session ended".to_string()
        },
        json!({
            "backend": "jit",
            "headless": false,
            "interactive": true,
            "transport": transport,
        }),
    ))
}

static NEXT_SUPERVISED_BUNDLE_STAGE: AtomicUsize = AtomicUsize::new(0);

struct SupervisedBundleStage(PathBuf);

impl SupervisedBundleStage {
    fn create() -> Result<Self, String> {
        let temp = env::temp_dir()
            .canonicalize()
            .map_err(|_| "temporary network staging root is unavailable".to_string())?;
        for _ in 0..32 {
            let nonce = NEXT_SUPERVISED_BUNDLE_STAGE.fetch_add(1, Ordering::Relaxed);
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let candidate = temp.join(format!(
                "stasis-supervised-network-{}-{stamp}-{nonce}",
                std::process::id()
            ));
            match fs::create_dir(&candidate) {
                Ok(()) => return Ok(Self(candidate)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err("temporary network staging root could not be created".into()),
            }
        }
        Err("temporary network staging root could not be created".into())
    }
}

impl Drop for SupervisedBundleStage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn build_supervised_live_network_bundle(workspace: &Workspace) -> Result<Vec<u8>, String> {
    let stage = SupervisedBundleStage::create()?;
    stage_desktop_network_guest(workspace, &stage.0, true)
        .map_err(|_| "supervised live network guest could not be staged".to_string())?;
    let bundle_path = stage.0.join("network_guest.bundle");
    let manifest_path = stage.0.join("network_guest.bundle.json");
    let bundle_metadata = fs::symlink_metadata(&bundle_path)
        .map_err(|_| "supervised live network guest bundle is unavailable".to_string())?;
    let manifest_metadata = fs::symlink_metadata(&manifest_path)
        .map_err(|_| "supervised live network guest metadata is unavailable".to_string())?;
    let max_bytes = (stasis_network::MAX_TOTAL_BYTES + 1024) as u64;
    if bundle_metadata.file_type().is_symlink()
        || path_is_reparse_point(&bundle_path)?
        || !bundle_metadata.is_file()
        || bundle_metadata.len() == 0
        || bundle_metadata.len() > max_bytes
        || manifest_metadata.file_type().is_symlink()
        || path_is_reparse_point(&manifest_path)?
        || !manifest_metadata.is_file()
        || manifest_metadata.len() > 4096
    {
        return Err("supervised live network guest bundle is invalid".into());
    }
    let manifest_bytes = fs::read(&manifest_path)
        .map_err(|_| "supervised live network guest metadata is unavailable".to_string())?;
    let manifest: Value = serde_json::from_slice(&manifest_bytes)
        .map_err(|_| "supervised live network guest metadata is invalid".to_string())?;
    if manifest.as_object().is_none_or(|object| object.len() != 4)
        || manifest.get("format").and_then(Value::as_str) != Some("stasis.static_bundle.v1")
        || manifest.get("path").and_then(Value::as_str) != Some("network_guest.bundle")
        || manifest.get("length").and_then(Value::as_u64) != Some(bundle_metadata.len())
    {
        return Err("supervised live network guest metadata is invalid".into());
    }
    let file = fs::File::open(&bundle_path)
        .map_err(|_| "supervised live network guest bundle is unavailable".to_string())?;
    let capacity = usize::try_from(bundle_metadata.len())
        .map_err(|_| "supervised live network guest bundle is invalid".to_string())?;
    let mut bytes = Vec::with_capacity(capacity);
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "supervised live network guest bundle is unavailable".to_string())?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    if bytes.len() as u64 != bundle_metadata.len()
        || manifest.get("sha256").and_then(Value::as_str) != Some(digest.as_str())
    {
        return Err("supervised live network guest bundle identity is invalid".into());
    }
    Ok(bytes)
}

fn validate_supervised_live_evidence_root(root: &Path) -> Result<PathBuf, String> {
    if !root.is_absolute() {
        return Err("supervised live evidence root is invalid".into());
    }
    let metadata = fs::symlink_metadata(root)
        .map_err(|_| "supervised live evidence root is unavailable".to_string())?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() || path_is_reparse_point(root)? {
        return Err("supervised live evidence root is invalid".into());
    }
    let canonical = root
        .canonicalize()
        .map_err(|_| "supervised live evidence root is invalid".to_string())?;
    let temp = env::temp_dir()
        .canonicalize()
        .map_err(|_| "supervised live evidence root is invalid".to_string())?;
    if canonical == temp || !canonical.starts_with(&temp) {
        return Err("supervised live evidence root is invalid".into());
    }
    let mut entries = fs::read_dir(&canonical)
        .map_err(|_| "supervised live evidence root is unavailable".to_string())?;
    if entries
        .next()
        .transpose()
        .map_err(|_| "supervised live evidence root is unavailable".to_string())?
        .is_some()
    {
        return Err("supervised live evidence root must be empty".into());
    }
    Ok(canonical)
}

fn path_is_reparse_point(path: &Path) -> Result<bool, String> {
    #[cfg(windows)]
    {
        stasis_network::supervision_windows::is_reparse_point(path)
            .map_err(|_| "supervised path could not be validated".to_string())
    }
    #[cfg(not(windows))]
    {
        let metadata = fs::symlink_metadata(path)
            .map_err(|_| "supervised path could not be validated".to_string())?;
        Ok(metadata.file_type().is_symlink())
    }
}

fn resolve_live_entry(workspace: &Workspace, entry: &Path) -> Result<(PathBuf, PathBuf), String> {
    if entry.as_os_str().is_empty() {
        return Err("live transport entry must not be empty".to_string());
    }
    let workspace_candidate = if entry.is_absolute() {
        entry.to_path_buf()
    } else {
        workspace.root.join(entry)
    };
    let launch_candidate = absolute_path(entry)?;
    let entry_path = if workspace_candidate.is_file() {
        workspace_candidate
    } else {
        launch_candidate
    };
    validate_workspace_destination(workspace, "live transport entry", &entry_path)?;
    if !entry_path.is_file() {
        return Err(format!(
            "live transport entry is not a file: {}",
            entry_path.display()
        ));
    }
    let root = workspace
        .root
        .canonicalize()
        .map_err(|error| format!("failed to resolve workspace root: {error}"))?;
    let entry_path = entry_path
        .canonicalize()
        .map_err(|error| format!("failed to resolve live transport entry: {error}"))?;
    let entry_relative = entry_path
        .strip_prefix(&root)
        .map_err(|_| "live transport entry resolves outside the workspace".to_string())?
        .to_path_buf();
    Ok((entry_path, entry_relative))
}

fn read_supervised_control_line<R: BufRead>(
    reader: &mut R,
) -> Result<Option<Vec<u8>>, &'static str> {
    const MAX_LINE_BYTES: usize = stasis_runner::supervised_live::MAX_SUPERVISED_LIVE_LINE_BYTES;
    let mut line = Vec::with_capacity(128);
    loop {
        let available = reader.fill_buf().map_err(|_| "control pipe read failed")?;
        if available.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Err("control line was unterminated")
            };
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(available.len(), |index| index + 1);
        let content = newline.map_or(consumed, |index| index);
        if line.len().saturating_add(content) > MAX_LINE_BYTES {
            return Err("control line exceeded its bound");
        }
        line.extend_from_slice(&available[..content]);
        reader.consume(consumed);
        if newline.is_some() {
            return Ok(Some(line));
        }
    }
}

fn run_supervised_live_terminal(
    client: stasis_runner::live::LiveSessionClient,
    control: fs::File,
    mut response_writer: fs::File,
) -> Result<(), String> {
    use stasis_runner::supervised_live::{
        response_for_request, SupervisedLiveErrorCode, SupervisedLiveEvent, SupervisedLiveRequest,
        SupervisedLiveRequestBudget,
    };

    let result = (|| {
        let mut reader = io::BufReader::with_capacity(1024, control);
        let mut budget = SupervisedLiveRequestBudget::new(Instant::now());
        let mut seen_ids = BTreeSet::new();
        loop {
            let line = match read_supervised_control_line(&mut reader) {
                Ok(Some(line)) => line,
                Ok(None) => {
                    client.submit(LiveRequest::new(u64::MAX, LiveCommand::Quit))?;
                    return Ok(());
                }
                Err(_) => return Err("supervised live control input was invalid".into()),
            };
            let budget_result = budget.record(Instant::now());
            let request = SupervisedLiveRequest::parse_line(&line)
                .map_err(|_| "supervised live control request was invalid".to_string())?;
            if !seen_ids.insert(request.request_id) {
                let response = response_for_request(
                    &request,
                    0,
                    SupervisedLiveEvent::Rejected,
                    None,
                    Some(SupervisedLiveErrorCode::InvalidRequest),
                )
                .map_err(|_| "supervised live request was invalid".to_string())?;
                write_supervised_live_response(&mut response_writer, &response)?;
                return Err("supervised live request was duplicated".into());
            }
            let request_error = budget_result
                .err()
                .or_else(|| budget.capture_attempt(&request).err());
            if let Some(error) = request_error {
                let response = response_for_request(
                    &request,
                    0,
                    SupervisedLiveEvent::Rejected,
                    None,
                    Some(error),
                )
                .map_err(|_| "supervised live request was invalid".to_string())?;
                write_supervised_live_response(&mut response_writer, &response)?;
                return Err("supervised live request limit was reached".into());
            }
            let live_request = request.to_live_request();
            let request_id = live_request.request_id;
            client.submit(live_request)?;
            let deadline = Instant::now() + Duration::from_secs(60);
            let live_response = loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err("supervised live command timed out".into());
                }
                let response = client.receive_timeout(remaining)?;
                if response.request_id == request_id {
                    break response;
                }
            };
            let response = project_supervised_live_response(&request, live_response)?;
            write_supervised_live_response(&mut response_writer, &response)?;
            if matches!(
                request.command,
                stasis_runner::supervised_live::SupervisedLiveCommand::Quit
            ) {
                return if response.ok {
                    Ok(())
                } else {
                    Err("supervised live quit was rejected".into())
                };
            }
        }
    })();
    if result.is_err() {
        let _ = client.submit(LiveRequest::new(u64::MAX, LiveCommand::Quit));
    }
    result
}

fn write_supervised_live_response(
    writer: &mut fs::File,
    response: &stasis_runner::supervised_live::SupervisedLiveResponse,
) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(response)
        .map_err(|_| "supervised live response could not be serialized".to_string())?;
    if bytes.len() > stasis_runner::supervised_live::MAX_SUPERVISED_LIVE_LINE_BYTES {
        return Err("supervised live response exceeded its bound".into());
    }
    bytes.push(b'\n');
    // The supervisor permits one outstanding response and continuously drains this 4096-byte pipe.
    writer
        .write_all(&bytes)
        .and_then(|()| writer.flush())
        .map_err(|_| "supervised live response pipe failed".to_string())
}

fn project_supervised_live_response(
    request: &stasis_runner::supervised_live::SupervisedLiveRequest,
    response: LiveResponse,
) -> Result<stasis_runner::supervised_live::SupervisedLiveResponse, String> {
    use stasis_runner::supervised_live::{
        response_for_request, SupervisedLiveCapture, SupervisedLiveCommand,
        SupervisedLiveErrorCode, SupervisedLiveEvent,
    };
    if response.request_id != u64::from(request.request_id) {
        return Err("supervised live response ID did not match".into());
    }
    let expected = match &request.command {
        SupervisedLiveCommand::Pause => ("paused", SupervisedLiveEvent::Paused),
        SupervisedLiveCommand::Resume => ("resumed", SupervisedLiveEvent::Resumed),
        SupervisedLiveCommand::Step { .. } => {
            ("step_scheduled", SupervisedLiveEvent::StepScheduled)
        }
        SupervisedLiveCommand::SetInputState { .. } => {
            ("input_state_set", SupervisedLiveEvent::InputApplied)
        }
        SupervisedLiveCommand::CaptureFrame { .. } => {
            ("capture_completed", SupervisedLiveEvent::CaptureSaved)
        }
        SupervisedLiveCommand::Quit => ("quitting", SupervisedLiveEvent::Quit),
    };
    if !response.ok || response.kind != expected.0 {
        let code = match &request.command {
            SupervisedLiveCommand::CaptureFrame { .. } => SupervisedLiveErrorCode::CaptureRejected,
            SupervisedLiveCommand::SetInputState { .. } => SupervisedLiveErrorCode::InvalidRequest,
            _ => SupervisedLiveErrorCode::RuntimeFailed,
        };
        return response_for_request(
            request,
            response.tick,
            SupervisedLiveEvent::Rejected,
            None,
            Some(code),
        )
        .map_err(|_| "supervised live response was invalid".to_string());
    }
    let capture = if let SupervisedLiveCommand::CaptureFrame { artifact_id } = &request.command {
        let artifact_id = *artifact_id;
        let data = response
            .data
            .as_ref()
            .ok_or_else(|| "supervised live capture metadata was invalid".to_string())?;
        let expected_artifact = stasis_runner::supervised_live::artifact_name(artifact_id)
            .ok_or_else(|| "supervised live capture ID was invalid".to_string())?;
        if data.get("artifact").and_then(Value::as_str) != Some(expected_artifact.as_str()) {
            return Err("supervised live capture metadata was invalid".into());
        }
        Some(SupervisedLiveCapture {
            artifact_id,
            width: u16::try_from(
                data.get("width")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "supervised live capture metadata was invalid".to_string())?,
            )
            .map_err(|_| "supervised live capture metadata was invalid".to_string())?,
            height: u16::try_from(
                data.get("height")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "supervised live capture metadata was invalid".to_string())?,
            )
            .map_err(|_| "supervised live capture metadata was invalid".to_string())?,
            byte_length: u32::try_from(
                data.get("byte_length")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "supervised live capture metadata was invalid".to_string())?,
            )
            .map_err(|_| "supervised live capture metadata was invalid".to_string())?,
            sha256: data
                .get("sha256")
                .and_then(Value::as_str)
                .ok_or_else(|| "supervised live capture metadata was invalid".to_string())?
                .to_string(),
        })
    } else {
        None
    };
    response_for_request(request, response.tick, expected.1, capture, None)
        .map_err(|_| "supervised live response was invalid".to_string())
}

fn run_live_terminal(
    client: stasis_runner::live::LiveSessionClient,
    script: Option<&Path>,
    json_lines: bool,
    stdio: bool,
) -> Result<(), String> {
    let result = run_live_terminal_inner(&client, script, json_lines, stdio);
    if result.is_err() {
        let _ = client.submit(LiveRequest::new(u64::MAX, LiveCommand::Quit));
    }
    result
}

fn run_live_terminal_inner(
    client: &stasis_runner::live::LiveSessionClient,
    script: Option<&Path>,
    json_lines: bool,
    stdio: bool,
) -> Result<(), String> {
    let mut terminal = TerminalBuffer::new();
    let mut saw_quit = false;
    let mut script_failure = None;
    if stdio {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            let line =
                line.map_err(|error| format!("failed reading live command from stdin: {error}"))?;
            if let TerminalInput::Request(request) = terminal.feed_line(&line)? {
                saw_quit |= matches!(&request.command, LiveCommand::Quit);
                submit_and_print_live_response(client, request, true, true)?;
                io::stdout()
                    .flush()
                    .map_err(|error| format!("failed flushing live response: {error}"))?;
                if saw_quit {
                    break;
                }
            }
        }
        if terminal.cancel_pending() {
            return Err(
                "live stdin ended with unfinished multiline input; send :end or :abort".to_string(),
            );
        }
    } else if let Some(script) = script {
        let file = fs::File::open(script)
            .map_err(|error| format!("failed to open live script {}: {error}", script.display()))?;
        for line in io::BufReader::new(file).lines() {
            let line = line.map_err(|error| format!("failed reading live script: {error}"))?;
            if let TerminalInput::Request(request) = terminal.feed_line(&line)? {
                saw_quit |= matches!(&request.command, LiveCommand::Quit);
                let request_id = request.request_id;
                if !submit_and_print_live_response(client, request, json_lines, true)?
                    && script_failure.is_none()
                {
                    script_failure = Some(format!("live request {request_id} failed"));
                }
            }
        }
        if terminal.cancel_pending() {
            return Err(
                "live script ended with unfinished multiline input; add :end or :abort".to_string(),
            );
        }
    } else {
        return Err("live requires --live-script or --live-stdio".to_string());
    }
    if !saw_quit {
        submit_and_print_live_response(
            client,
            LiveRequest::new(u64::MAX, LiveCommand::Quit),
            json_lines,
            true,
        )?;
    }
    match script_failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn submit_and_print_live_response(
    client: &stasis_runner::live::LiveSessionClient,
    request: LiveRequest,
    json_lines: bool,
    wait_for_preparation: bool,
) -> Result<bool, String> {
    let request_id = request.request_id;
    client.submit(request)?;
    loop {
        let response = client.receive_timeout(Duration::from_secs(300))?;
        let request_succeeded = response.ok;
        print_live_response(&response, json_lines)?;
        if response.request_id == request_id {
            if wait_for_preparation
                && matches!(
                    response.kind.as_str(),
                    "edit_preparing" | "completion_preparing"
                )
            {
                continue;
            }
            return Ok(request_succeeded);
        }
    }
}

fn print_live_response(response: &LiveResponse, json_lines: bool) -> Result<(), String> {
    if json_lines {
        println!(
            "{}",
            serde_json::to_string(response)
                .map_err(|error| format!("failed serializing live response: {error}"))?
        );
    } else if response.ok {
        println!("{}", format_live_response(response));
    } else {
        eprintln!("{}", format_live_response(response));
    }
    Ok(())
}

fn format_live_response(response: &LiveResponse) -> String {
    if !response.ok {
        return format!(
            "error: {}",
            response.error.as_deref().unwrap_or("unknown live error")
        );
    }
    let data = response.data.as_ref().unwrap_or(&Value::Null);
    match response.kind.as_str() {
        "help" => format_live_help(data),
        "status" => format_live_status(data),
        "paused" => "paused".to_string(),
        "resumed" => "running".to_string(),
        "step_scheduled" => format!(
            "step scheduled: {} tick(s)",
            data.get("ticks").and_then(Value::as_u64).unwrap_or(0)
        ),
        "quitting" => "session closed".to_string(),
        "cancellation_requested" => format!(
            "cancel requested for #{}{}",
            data.get("request_id").and_then(Value::as_u64).unwrap_or(0),
            if data
                .get("background")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                " (background edit)"
            } else {
                ""
            }
        ),
        "symbols" => format_live_symbols(data),
        "symbol" => format_live_symbol(data),
        "references" => format_live_references(data),
        "diagnostics" => format_live_diagnostics(data),
        "hover" => format_live_hover(data),
        "definition" => format_live_definition(data),
        "code_actions" => format_live_code_actions(data),
        "inlay_hints" => format_live_inlay_hints(data),
        "rename_preview" => format!(
            "rename {} -> {} ({} validated edit(s))",
            string_field(data, "old_name", "symbol"),
            string_field(data, "new_name", "symbol"),
            data.get("edits")
                .and_then(Value::as_array)
                .map_or(0, Vec::len)
        ),
        "completion" | "palette" if response.truncated => {
            "completion response exceeded the output bound; narrow the query".to_string()
        }
        "completion" | "palette" => format_live_completion(data),
        "inspection" => format_live_inspection(data),
        "state_inspection" => format_live_state_inspection(data),
        "runtime_validation" => format_live_runtime_validation(data),
        "print" | "evaluation" => format!(
            "{} = {}",
            string_field(data, "static_type", "value"),
            scalar_text(data.get("value").unwrap_or(&Value::Null))
        ),
        "watch_added" => format!(
            "watching {} = {}",
            string_field(data, "path", "value"),
            scalar_text(data.get("value").unwrap_or(&Value::Null))
        ),
        "watch" => format!(
            "{} -> {}",
            string_field(data, "path", "value"),
            scalar_text(data.get("value").unwrap_or(&Value::Null))
        ),
        "watch_error" => format!(
            "{} watch error: {}",
            string_field(data, "path", "value"),
            string_field(data, "error", "unknown watch error")
        ),
        "watch_removed" => format_live_watch_removed(data),
        "watch_backpressure" => format!(
            "watch output dropped {} event(s)",
            data.get("dropped_events")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        ),
        "mutation_preview" => format_live_mutation(data, "preview"),
        "mutation_committed" => format_live_mutation(data, "set"),
        "transaction_preview" => format_live_transaction(data, "preview"),
        "transaction_committed" => format_live_transaction(data, "committed"),
        "cell_saved" => format!(
            "saved scratch cell '{}'",
            string_field(data, "name", "unnamed")
        ),
        "cells" => format_live_cells(data),
        "cells_cleared" => match data.get("name").and_then(Value::as_str) {
            Some(name) => format!("cleared scratch cell '{name}'"),
            None => "cleared all scratch cells".to_string(),
        },
        "edit_preparing" => format!(
            "preparing edit #{}...",
            data.get("request_id").and_then(Value::as_u64).unwrap_or(0)
        ),
        "edit_preview" => format!("preview ready: {}", format_live_plan(data)),
        "edit_applied" => format!(
            "applied: {} (tests {})",
            format_live_plan(data),
            string_field(data, "tests", "unknown")
        ),
        "edit_undone" => format!(
            "undo complete (tests {})",
            string_field(data, "tests", "unknown")
        ),
        "edit_redone" => format!(
            "redo complete (tests {})",
            string_field(data, "tests", "unknown")
        ),
        "changes" => format_live_changes(data),
        kind => kind.to_string(),
    }
}

fn format_live_diagnostics(data: &Value) -> String {
    let Some(diagnostics) = data.get("diagnostics").and_then(Value::as_array) else {
        return "diagnostics unavailable".to_string();
    };
    if diagnostics.is_empty() {
        return "no compiler diagnostics".to_string();
    }
    diagnostics
        .iter()
        .map(|diagnostic| {
            format!(
                "{}:{}..{}: {}: {}",
                string_field(diagnostic, "file", "source"),
                diagnostic.get("start").and_then(Value::as_u64).unwrap_or(0),
                diagnostic.get("end").and_then(Value::as_u64).unwrap_or(0),
                string_field(diagnostic, "severity", "error"),
                string_field(diagnostic, "message", "compiler diagnostic")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_live_hover(data: &Value) -> String {
    let Some(hover) = data.get("hover").filter(|hover| !hover.is_null()) else {
        return "no symbol at offset".to_string();
    };
    let symbol = string_field(hover, "symbol", "symbol");
    let type_name = hover.get("type_name").and_then(Value::as_str);
    let live_value = hover.get("live_value").and_then(Value::as_str);
    match (type_name, live_value) {
        (Some(type_name), Some(value)) => format!("{symbol}: {type_name} = {value}"),
        (Some(type_name), None) => format!("{symbol}: {type_name}"),
        (None, Some(value)) => format!("{symbol} = {value}"),
        (None, None) => symbol.to_string(),
    }
}

fn format_live_definition(data: &Value) -> String {
    let Some(locations) = data.get("locations").and_then(Value::as_array) else {
        return "definition unavailable".to_string();
    };
    if locations.is_empty() {
        return "definition not found".to_string();
    }
    locations
        .iter()
        .map(|location| {
            format!(
                "{}:{}..{}",
                string_field(location, "file", "source"),
                location.get("start").and_then(Value::as_u64).unwrap_or(0),
                location.get("end").and_then(Value::as_u64).unwrap_or(0)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_live_code_actions(data: &Value) -> String {
    let Some(actions) = data.get("actions").and_then(Value::as_array) else {
        return "code actions unavailable".to_string();
    };
    if actions.is_empty() {
        return "no safe code actions available".to_string();
    }
    actions
        .iter()
        .map(|action| {
            let edits = action
                .get("edits")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            format!(
                "{} ({} edit(s), preview only)",
                string_field(action, "title", "code action"),
                edits
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_live_inlay_hints(data: &Value) -> String {
    let Some(hints) = data.get("hints").and_then(Value::as_array) else {
        return "inlay hints unavailable".to_string();
    };
    if hints.is_empty() {
        return "no inlay hints".to_string();
    }
    hints
        .iter()
        .map(|hint| {
            format!(
                "{} @ {}:{}..{} {}",
                string_field(hint, "kind", "hint"),
                string_field(data, "file", "source"),
                hint.get("start").and_then(Value::as_u64).unwrap_or(0),
                hint.get("end").and_then(Value::as_u64).unwrap_or(0),
                string_field(hint, "label", "")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn string_field<'a>(data: &'a Value, name: &str, fallback: &'a str) -> &'a str {
    data.get(name).and_then(Value::as_str).unwrap_or(fallback)
}

fn scalar_text(value: &Value) -> String {
    let value = value.get("value").unwrap_or(value);
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        Value::String(value) => value.clone(),
        _ => "<structured value>".to_string(),
    }
}

fn format_live_inspection(data: &Value) -> String {
    if data.get("kind").and_then(Value::as_str) == Some("predicate") {
        let matches = data
            .get("total_matches")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let suffix = if data
            .get("scan_truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || data
                .get("matches_truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            " (bounded)"
        } else {
            ""
        };
        return format!(
            "{}: {matches} match(es){suffix}",
            string_field(data, "query", "predicate")
        );
    }
    format!(
        "{}: {} = {}",
        string_field(data, "path", "value"),
        string_field(data, "static_type", "unknown"),
        scalar_text(data.get("value").unwrap_or(&Value::Null))
    )
}

fn format_live_state_inspection(data: &Value) -> String {
    let mut lines = vec![format!(
        "{} live state value(s){}",
        data.get("total").and_then(Value::as_u64).unwrap_or(0),
        if data
            .get("truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            " (view bounded)"
        } else {
            ""
        }
    )];
    for item in data
        .get("items")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        lines.push(format!(
            "  {}: {} = {}",
            string_field(item, "path", "value"),
            string_field(item, "static_type", "unknown"),
            scalar_text(item.get("value").unwrap_or(&Value::Null))
        ));
    }
    for collection in data
        .get("collections")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        lines.push(format!(
            "  {} [{}/{}]",
            string_field(collection, "path", "collection"),
            collection
                .get("active_count")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            collection
                .get("capacity")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        ));
        for field in collection
            .get("fields")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            let name = string_field(field, "field", "element");
            lines.push(format!(
                "    {}: {}",
                if name.is_empty() { "element" } else { name },
                string_field(field, "type_name", "unknown")
            ));
        }
    }
    for state_struct in data
        .get("structs")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        lines.push(format!(
            "  {}: {}",
            string_field(state_struct, "path", "state"),
            string_field(state_struct, "type_name", "struct")
        ));
    }
    if let Some(memory) = data.get("memory") {
        lines.push(format!(
            "  memory: {} bytes; snapshot: {} bytes",
            memory
                .get("total_capacity_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            memory
                .get("snapshot_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        ));
    }
    lines.join("\n")
}

fn format_live_help(data: &Value) -> String {
    let commands = data
        .get("commands")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut lines = vec!["Commands:".to_string()];
    for group in commands.chunks(3) {
        lines.push(format!(
            "  {}",
            group
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("  ")
        ));
    }
    lines.push("Multiline: :end to submit; :abort or Ctrl-C to cancel.".to_string());
    lines.join("\n")
}

fn format_live_status(data: &Value) -> String {
    let state = if data.get("paused").and_then(Value::as_bool).unwrap_or(false) {
        "paused"
    } else {
        "running"
    };
    let cursor = data
        .get("history_cursor")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let history = data
        .get("history_length")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let watches = string_array(data.get("watches"));
    let cells = data
        .get("scratch_cells")
        .and_then(Value::as_array)
        .map(|cells| {
            cells
                .iter()
                .filter_map(|cell| cell.get("name").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let mut line = format!("{state} | edits {cursor}/{history}");
    if !watches.is_empty() {
        line.push_str(&format!(" | watches {watches}"));
    }
    if !cells.is_empty() {
        line.push_str(&format!(" | cells {cells}"));
    }
    if let Some(request) = data.get("preparing_request_id").and_then(Value::as_u64) {
        line.push_str(&format!(" | preparing #{request}"));
    }
    line
}

fn string_array(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

fn format_live_symbols(data: &Value) -> String {
    let total = data.get("total").and_then(Value::as_u64).unwrap_or(0);
    let page = data.get("page").and_then(Value::as_u64).unwrap_or(0);
    let mut lines = vec![format!("{total} symbol(s), page {page}:")];
    if let Some(items) = data.get("items").and_then(Value::as_array) {
        for item in items {
            lines.push(format!(
                "  {}  [{}]",
                string_field(item, "signature", string_field(item, "name", "unnamed")),
                string_field(item, "file", "unknown file")
            ));
        }
    }
    lines.join("\n")
}

fn format_live_symbol(data: &Value) -> String {
    let header = format!(
        "{}  [{}]",
        string_field(data, "signature", string_field(data, "name", "unnamed")),
        string_field(data, "file", "unknown file")
    );
    match data.get("source").and_then(Value::as_str) {
        Some(source) => format!("{header}\n{}", source.trim()),
        None => header,
    }
}

fn format_live_references(data: &Value) -> String {
    let references = data
        .get("references")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if references.is_empty() {
        return format!(
            "no references found for {}",
            string_field(data, "symbol", "symbol")
        );
    }
    references
        .iter()
        .map(|reference| {
            format!(
                "{}  {}  {}  {}",
                string_field(reference, "kind", "read"),
                string_field(reference, "file", "unknown"),
                string_field(reference, "containing_name", "unknown"),
                string_field(reference, "containing_signature", ""),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_live_runtime_validation(data: &Value) -> String {
    let Some(check) = data
        .get("checks")
        .and_then(Value::as_array)
        .and_then(|checks| checks.first())
    else {
        return "runtime validation returned no check".to_string();
    };
    format!(
        "{}: {} {} {} (actual {}, {} frame(s))",
        if check
            .get("passed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            "PASS"
        } else {
            "FAIL"
        },
        string_field(check, "path", "value"),
        string_field(check, "op", "eq"),
        scalar_text(check.get("expected").unwrap_or(&Value::Null)),
        scalar_text(check.get("actual").unwrap_or(&Value::Null)),
        data.get("frames").and_then(Value::as_u64).unwrap_or(0),
    )
}

fn format_live_completion(data: &Value) -> String {
    let mut lines = Vec::new();
    if let Some(items) = data.get("items").and_then(Value::as_array) {
        for item in items {
            lines.push(format!(
                "{}  {}  {}",
                string_field(item, "text", ""),
                string_field(item, "kind", ""),
                string_field(item, "detail", "")
            ));
        }
    }
    if data
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        lines.push("... more matches; keep typing".to_string());
    }
    if lines.is_empty() {
        "no completions".to_string()
    } else {
        lines.join("\n")
    }
}

fn format_live_watch_removed(data: &Value) -> String {
    let watches = string_array(data.get("watches"));
    if watches.is_empty() {
        "no active watches".to_string()
    } else {
        format!("active watches: {watches}")
    }
}

fn format_live_mutation(data: &Value, action: &str) -> String {
    format!(
        "{action} {}: {} -> {} ({})",
        string_field(data, "path", "value"),
        scalar_text(data.get("old").unwrap_or(&Value::Null)),
        scalar_text(data.get("new").unwrap_or(&Value::Null)),
        string_field(data, "static_type", "unknown")
    )
}

fn format_live_transaction(data: &Value, action: &str) -> String {
    let transaction = data.get("result").unwrap_or(data);
    let name = data.get("name").and_then(Value::as_str);
    let mut lines = vec![match name {
        Some(name) => format!("scratch '{name}' {action}:"),
        None => format!("transaction {action}:"),
    }];
    if let Some(mutations) = transaction.get("mutations").and_then(Value::as_array) {
        for mutation in mutations {
            lines.push(format!(
                "  {}: {} -> {} ({})",
                string_field(mutation, "path", "value"),
                scalar_text(mutation.get("old").unwrap_or(&Value::Null)),
                scalar_text(mutation.get("new").unwrap_or(&Value::Null)),
                string_field(mutation, "static_type", "unknown")
            ));
        }
    }
    lines.join("\n")
}

fn format_live_cells(data: &Value) -> String {
    let Some(cells) = data.get("cells").and_then(Value::as_array) else {
        return "no scratch cells".to_string();
    };
    if cells.is_empty() {
        return "no scratch cells".to_string();
    }
    cells
        .iter()
        .map(|cell| string_field(cell, "name", "unnamed").to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_live_plan(data: &Value) -> String {
    let plan = data.get("plan").unwrap_or(data);
    let file_count = plan
        .get("changed_files")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let symbols = plan
        .pointer("/reload/changed_symbols")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("name").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let reload = plan
        .pointer("/reload/expected_reload")
        .and_then(Value::as_str)
        .unwrap_or("reload unknown");
    let mut summary = if symbols.is_empty() {
        format!("{file_count} file(s), {reload}")
    } else {
        format!("{symbols}; {file_count} file(s), {reload}")
    };
    if let Some(swap) = data.get("swap") {
        let compatible = if swap
            .get("state_layout_compatible")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            "compatible"
        } else {
            "incompatible"
        };
        let migration_steps = swap
            .get("migration_steps")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let estimated_us = swap
            .get("estimated_commit_cost_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        summary.push_str(&format!(
            "; state layout {compatible}, {migration_steps} migration step(s), estimated commit {estimated_us} us"
        ));
        if let Some(functions) = swap.get("changed_functions").and_then(Value::as_array) {
            let functions = functions
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            summary.push_str(&format!(
                "\nchanged functions: {}",
                if functions.is_empty() {
                    "none"
                } else {
                    &functions
                }
            ));
        }
        if let (Some(from), Some(to)) = (
            swap.get("from_layout_version").and_then(Value::as_str),
            swap.get("to_layout_version").and_then(Value::as_str),
        ) {
            summary.push_str(&format!("\nlayout version: {from} -> {to}"));
        }
        if let Some(scope) = swap.get("migration_scope") {
            let kind = string_field(scope, "kind", "none");
            let path = scope.get("path").and_then(Value::as_str);
            summary.push_str(&format!(
                "\nmigration scope: {kind}{}",
                path.map_or_else(String::new, |path| format!(" ({path})"))
            ));
        }
        if let Some(steps) = swap.get("migration_steps").and_then(Value::as_array) {
            for step in steps {
                let path = string_field(step, "path", "state");
                let field = step.get("field").and_then(Value::as_str);
                let start = step.get("start_index").and_then(Value::as_u64).unwrap_or(0);
                let elements = step.get("elements").and_then(Value::as_u64).unwrap_or(1);
                let target = field.map_or_else(
                    || path.to_string(),
                    |field| {
                        if field.is_empty() {
                            path.to_string()
                        } else {
                            display_live_collection_path(path, field)
                        }
                    },
                );
                let range = field
                    .is_some()
                    .then(|| format!("[{start}..{})", start.saturating_add(elements)))
                    .unwrap_or_default();
                summary.push_str(&format!(
                    "\nmigration: {} {target}{range} ({})",
                    string_field(step, "kind", "unknown"),
                    string_field(step, "type_name", "unknown")
                ));
            }
        }
        if let Some(warnings) = swap.get("warnings").and_then(Value::as_array) {
            for warning in warnings.iter().filter_map(Value::as_str) {
                summary.push_str(&format!("\nwarning: {warning}"));
            }
        }
        if let Some(rejection) = swap.get("rejection").and_then(Value::as_str) {
            summary.push_str(&format!("\nrejected: {rejection}"));
        }
    }
    summary
}

fn display_live_collection_path(path: &str, field: &str) -> String {
    if field.is_empty() {
        format!("{path}[]")
    } else {
        format!("{path}[].{field}")
    }
}

fn format_live_changes(data: &Value) -> String {
    let cursor = data.get("cursor").and_then(Value::as_u64).unwrap_or(0);
    let Some(entries) = data.get("entries").and_then(Value::as_array) else {
        return "no semantic edit history".to_string();
    };
    if entries.is_empty() {
        return "no semantic edit history".to_string();
    }
    let mut lines = vec![format!(
        "edit history ({cursor}/{} applied):",
        entries.len()
    )];
    for entry in entries {
        let index = entry.get("index").and_then(Value::as_u64).unwrap_or(0);
        let marker = if entry
            .get("applied")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            "*"
        } else {
            " "
        };
        let files = entry
            .get("changed_files")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        lines.push(format!(" {marker} #{index}: {files} file(s)"));
    }
    lines.join("\n")
}

fn build_workspace(
    workspace: &Workspace,
    mode: BuildMode,
    output: Option<&Path>,
) -> Result<CommandResult, String> {
    build_workspace_with_desktop_network(
        workspace,
        mode,
        output,
        None,
        None,
        matches!(mode, BuildMode::Release),
    )
}

struct DesktopNetworkBuild<'a> {
    library: &'a Path,
    include_dir: &'a Path,
    mode: DesktopNetworkMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NativeNetworkArtifacts {
    link_library: PathBuf,
    runtime_library: Option<PathBuf>,
    header: PathBuf,
    source: &'static str,
    build_duration_ms: u64,
}

fn build_workspace_with_desktop_network(
    workspace: &Workspace,
    mode: BuildMode,
    output: Option<&Path>,
    desktop_network: Option<DesktopNetworkBuild<'_>>,
    aot_artifact_root: Option<&Path>,
    apply_release_asset_transforms: bool,
) -> Result<CommandResult, String> {
    match mode {
        BuildMode::Dev => {
            let jit = compile_workspace_jit(workspace)?;
            let manifest = validate_compiled_workspace_assets(workspace, &jit)?;
            let receipt = output
                .map(|path| workspace.root.join(path))
                .unwrap_or_else(|| {
                    workspace
                        .root
                        .join(&workspace.manifest.output)
                        .join("dev-build.json")
                });
            validate_workspace_destination(workspace, "build output", &receipt)?;
            if let Some(parent) = receipt.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
            }
            let data = json!({
                "backend": "jit",
                "entry": workspace.manifest.entry,
                "functions_emitted": jit.artifacts().len(),
                "project_configuration": project_configuration_provenance(workspace)?,
            });
            let mut contents = serde_json::to_string_pretty(&data)
                .map_err(|error| format!("failed to serialize dev build receipt: {error}"))?;
            contents.push('\n');
            stage_workspace_assets(
                workspace,
                receipt.parent().ok_or_else(|| {
                    format!(
                        "development build receipt has no parent: {}",
                        receipt.display()
                    )
                })?,
                manifest.as_ref(),
                "desktop",
            )?;
            fs::write(&receipt, contents)
                .map_err(|error| format!("failed to write {}: {error}", receipt.display()))?;
            Ok(CommandResult::success(
                format!("built JIT development image: {}", receipt.display()),
                json!({"backend": "jit", "receipt": display_path(&receipt)}),
            ))
        }
        BuildMode::Release => {
            let validation_aot = compile_workspace_release_preflight(workspace)?;
            let validation_snapshot = validation_aot.program_snapshot().ok_or_else(|| {
                "release asset preflight did not publish a ProgramSnapshot".to_string()
            })?;
            let manifest = Some(crate::release_assets::resolve_snapshot_assets(
                &workspace.root,
                validation_snapshot,
            )?);
            preflight_release_asset_preparation(workspace, validation_snapshot, manifest.as_ref())?;
            let output = output
                .map(|path| workspace.root.join(path))
                .unwrap_or_else(|| default_release_output(workspace));
            validate_workspace_destination(workspace, "build output", &output)?;
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
            }
            let entry = Path::new(&workspace.manifest.entry);
            let run_aot = if apply_release_asset_transforms {
                run_self_host_aot_cli_with_project_configuration_and_release_asset_transforms
            } else {
                run_self_host_aot_cli_with_project_configuration
            };
            let summary = run_aot(
                &workspace.root,
                &output,
                None,
                Some(entry),
                aot_artifact_root,
                desktop_network
                    .as_ref()
                    .map(|network| (network.library, network.include_dir, network.mode)),
                project_compilation_configuration(workspace)?,
            )?;
            let build_snapshot = summary.program_snapshot.as_ref().ok_or_else(|| {
                "release build did not publish its authoritative ProgramSnapshot".to_string()
            })?;
            validate_snapshot_project_configuration(
                workspace,
                validation_snapshot,
                "release preflight",
            )?;
            validate_snapshot_project_configuration(workspace, build_snapshot, "release build")?;
            if build_snapshot.asset_references() != validation_snapshot.asset_references() {
                return Err(
                    "release build asset roots changed after successful preflight validation"
                        .to_string(),
                );
            }
            let retained = manifest
                .as_ref()
                .map(|resolved| {
                    crate::release_assets::retain_snapshot_assets(
                        &workspace.root,
                        build_snapshot,
                        resolved,
                    )
                })
                .transpose()?;
            let asset_output = release_asset_output_directory(
                &output,
                &summary.linked_image_path,
                desktop_network.is_some(),
            )?;
            stage_workspace_assets(workspace, asset_output, retained.as_ref(), "desktop")?;
            if apply_release_asset_transforms {
                apply_workspace_release_font_subsetting(
                    workspace,
                    asset_output,
                    build_snapshot,
                    None,
                    None,
                )?;
            }
            Ok(CommandResult::success(
                format!(
                    "built release executable: {}",
                    summary.linked_image_path.display()
                ),
                json!({
                    "backend": "aot",
                    "output": display_path(&summary.linked_image_path),
                    "source_files": summary.source_file_count,
                    "entry_symbol": summary.entry_symbol,
                    "project_configuration": project_configuration_provenance(workspace)?,
                }),
            ))
        }
    }
}

fn compile_workspace_release_preflight(workspace: &Workspace) -> Result<AotProcess, String> {
    let files =
        load_workshop_edit_workspace(&workspace.root, Path::new(&workspace.manifest.entry))?;
    validate_included_library_imports(workspace, &files)?;
    let files = workshop_reachable_files(&files, Path::new(&workspace.manifest.entry))?;
    let mut validation_aot = AotProcess::new();
    configure_aot_project(workspace, &mut validation_aot)?;
    validation_aot.set_reachability_policy(ReachabilityPolicy::Release);
    validation_aot.set_project_root(display_path(&workspace.root))?;
    for file in files {
        validation_aot.upsert_file(file.path, file.source);
    }
    validation_aot
        .compile()
        .map_err(|error| format!("release preflight compile failed: {error:?}"))?;
    validate_snapshot_project_configuration(
        workspace,
        validation_aot
            .program_snapshot()
            .ok_or_else(|| "release preflight produced no ProgramSnapshot".to_string())?,
        "release preflight",
    )?;
    Ok(validation_aot)
}

fn preflight_release_asset_preparation(
    workspace: &Workspace,
    snapshot: &ProgramSnapshot,
    resolved: Option<&stasis_assets::ResolvedAssetManifest>,
) -> Result<(), String> {
    let Some(resolved) = resolved else {
        return Ok(());
    };
    let retained =
        crate::release_assets::retain_snapshot_assets(&workspace.root, snapshot, resolved)?;
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let destination = workspace
        .root
        .join(".stasis_cache")
        .join(format!("asset-preflight-{}-{stamp}", std::process::id()));
    let prepared = crate::release_assets::prepare_target_assets(
        &workspace.root,
        "desktop",
        &retained,
        &destination,
        &workspace.root.join(".stasis_cache/assets"),
    )
    .map_err(|error| format!("release asset preparation failed: {error}"));
    let cleanup = if destination.exists() {
        fs::remove_dir_all(&destination).map_err(|error| {
            format!(
                "failed to remove asset preflight {}: {error}",
                destination.display()
            )
        })
    } else {
        Ok(())
    };
    prepared?;
    cleanup
}

fn release_asset_output_directory<'a>(
    requested: &'a Path,
    linked: &'a Path,
    network_package: bool,
) -> Result<&'a Path, String> {
    // Network monoliths share the package root with the browser guest bundle,
    // including when the executable lives inside a macOS app bundle.
    let output = if network_package { requested } else { linked };
    output
        .parent()
        .ok_or_else(|| format!("release output has no parent: {}", output.display()))
}

fn build_desktop_network_library(
    staging_root: &Path,
    development_build: bool,
) -> Result<NativeNetworkArtifacts, String> {
    let build_started = Instant::now();
    if let Some(artifacts) = bundled_network_artifacts_for_executable(
        &env::current_exe()
            .map_err(|error| format!("failed to locate stasis executable: {error}"))?,
        PackageTarget::Desktop,
    )? {
        authenticate_bundled_desktop_network_artifacts(
            &artifacts.link_library,
            artifacts.runtime_library.as_deref(),
            &artifacts.header,
            development_build,
        )?;
        return Ok(NativeNetworkArtifacts {
            source: "prebuilt-release",
            build_duration_ms: 0,
            ..artifacts
        });
    }
    if release_provenance_path()?.is_some() {
        return Err(
            "installed toolchain release provenance requires its prebuilt desktop/network library and header"
                .to_string(),
        );
    }
    let source_root = source_network_workspace().ok_or_else(|| {
        "installed toolchain is missing its prebuilt desktop/network library; reinstall the complete release archive"
            .to_string()
    })?;
    included_libraries::authenticate_source_workspace(&source_root, CanonicalTarget::host())?;
    let target_dir = staging_root.join(".network-rust-target");
    let cargo = env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let mut rustflags = env::var("RUSTFLAGS").unwrap_or_default();
    if cfg!(windows) {
        if !rustflags.is_empty() {
            rustflags.push(' ');
        }
        rustflags.push_str("-C target-feature=+crt-static");
    } else if cfg!(target_os = "macos") {
        if !rustflags.is_empty() {
            rustflags.push(' ');
        }
        rustflags.push_str("-C link-arg=-Wl,-install_name,@rpath/libstasis_network.dylib");
    }
    let output = Command::new(cargo)
        .current_dir(&source_root)
        .args(["build", "-p", "stasis_network", "--release", "--target-dir"])
        .arg(&target_dir)
        .env("RUSTFLAGS", rustflags)
        .output()
        .map_err(|error| format!("failed to build stasis_network for desktop: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "desktop stasis_network build failed with exit code {}: stdout={} stderr={}",
            output.status.code().unwrap_or(1),
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let release_dir = target_dir.join("release");
    let link_library = release_dir.join(if cfg!(windows) {
        "stasis_network.dll.lib"
    } else if cfg!(target_os = "macos") {
        "libstasis_network.dylib"
    } else {
        "libstasis_network.so"
    });
    let runtime_library = release_dir.join(if cfg!(windows) {
        "stasis_network.dll"
    } else if cfg!(target_os = "macos") {
        "libstasis_network.dylib"
    } else {
        "libstasis_network.so"
    });
    if !link_library.is_file() || !runtime_library.is_file() {
        return Err(format!(
            "desktop stasis_network build did not produce shared artifact pair {} and {}",
            link_library.display(),
            runtime_library.display()
        ));
    }
    sign_output_artifact_if_configured(&runtime_library)?;
    let include_dir = source_root.join("crates/stasis_network/include");
    if !include_dir.join("stasis_network.h").is_file() {
        return Err(format!(
            "desktop stasis_network headers are missing from {}",
            include_dir.display()
        ));
    }
    Ok(NativeNetworkArtifacts {
        link_library,
        runtime_library: Some(runtime_library),
        header: include_dir.join("stasis_network.h"),
        source: "source-build",
        build_duration_ms: build_started
            .elapsed()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX),
    })
}

fn stage_desktop_network_guest(
    workspace: &Workspace,
    staging_root: &Path,
    development_build: bool,
) -> Result<(), String> {
    let web_root = staging_root.join(".network-web");
    let web_workspace = workspace.clone().resolve_for(CanonicalTarget::Web)?;
    package_web_workspace(&web_workspace, &web_root, development_build)?;
    for name in ["network_guest.bundle", "network_guest.bundle.json"] {
        let source = web_root.join(name);
        if !source.is_file() {
            return Err(format!(
                "network-enabled web packaging did not produce {}",
                source.display()
            ));
        }
        copy_file(&source, &staging_root.join(name))?;
    }
    fs::remove_dir_all(&web_root).map_err(|error| {
        format!(
            "failed to remove temporary web guest package {}: {error}",
            web_root.display()
        )
    })
}

fn validate_desktop_network_guest_contract(manifest: &ProjectManifest) -> Result<(), String> {
    let (network_enabled, _) = manifest.network_roles_for(CanonicalTarget::host())?;
    if network_enabled
        && manifest
            .web
            .as_ref()
            .map_or(true, |web| web.entry.is_empty())
    {
        return Err(
            "network-enabled desktop projects must declare web.entry for the guest bundle"
                .to_string(),
        );
    }
    Ok(())
}

fn validate_network_client_target(
    manifest: &ProjectManifest,
    target: PackageTarget,
) -> Result<(), String> {
    let Some(capabilities) = manifest.capabilities.as_ref() else {
        return Ok(());
    };
    if manifest.manifest_version >= 3 {
        included_libraries::resolve(
            manifest.manifest_version,
            manifest.libraries.as_ref(),
            manifest.capabilities.as_ref(),
            target.canonical(),
        )?;
        return Ok(());
    }
    if capabilities.network && capabilities.network_client {
        return Err(
            "capabilities.network and capabilities.network_client are mutually exclusive"
                .to_string(),
        );
    }
    if !capabilities.network_client {
        return Ok(());
    }
    if matches!(
        target,
        PackageTarget::AndroidArm64 | PackageTarget::AndroidX86_64
    ) || (matches!(target, PackageTarget::Desktop) && cfg!(windows))
    {
        return Ok(());
    }
    Err(format!(
        "capabilities.network_client is not supported for {} packages",
        target.as_str()
    ))
}

const DESKTOP_PACKAGE_AOT_ARTIFACT_PREFIX: &str = "stasis-pkg-aot";

struct DesktopPackageAotArtifactRoot {
    path: Option<PathBuf>,
}

impl DesktopPackageAotArtifactRoot {
    fn new() -> Result<Self, String> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let path = env::temp_dir().join(format!(
            "{DESKTOP_PACKAGE_AOT_ARTIFACT_PREFIX}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&path).map_err(|error| {
            format!(
                "failed to create temporary desktop package AOT artifact root {}: {error}",
                path.display()
            )
        })?;
        Ok(Self { path: Some(path) })
    }

    fn path(&self) -> &Path {
        self.path
            .as_deref()
            .expect("desktop package AOT artifact root already cleaned")
    }

    fn cleanup(&mut self) -> Result<(), String> {
        let Some(path) = self.path.take() else {
            return Ok(());
        };
        match fs::remove_dir_all(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => {
                self.path = Some(path.clone());
                Err(format!(
                    "failed to remove temporary desktop package AOT artifact root {}: {error}",
                    path.display()
                ))
            }
        }
    }
}

impl Drop for DesktopPackageAotArtifactRoot {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

#[cfg(test)]
fn package_workspace(
    workspace: &Workspace,
    target: PackageTarget,
    output: Option<&Path>,
    development_build: bool,
) -> Result<CommandResult, String> {
    let portal_profile = resolve_web_portal_profile(
        target,
        workspace
            .manifest
            .web
            .as_ref()
            .and_then(|web| web.portal.as_ref()),
        None,
        None,
    )?;
    package_workspace_with_portal(
        workspace,
        target,
        output,
        development_build,
        &portal_profile,
    )
}

fn package_workspace_with_portal(
    workspace: &Workspace,
    target: PackageTarget,
    output: Option<&Path>,
    development_build: bool,
    portal_profile: &WebPortalManifest,
) -> Result<CommandResult, String> {
    validate_network_client_target(&workspace.manifest, target)?;
    let package_root = output
        .map(|path| workspace.root.join(path))
        .unwrap_or_else(|| {
            let directory = if matches!(target, PackageTarget::Web)
                && portal_profile.provider != WebPortalProvider::None
            {
                format!(
                    "{}-web-{}",
                    workspace.manifest.name,
                    portal_profile.provider.as_str()
                )
            } else {
                format!("{}-{}", workspace.manifest.name, target.as_str())
            };
            workspace.root.join("dist").join(directory)
        });
    validate_workspace_destination(workspace, "package output", &package_root)?;
    if package_root.exists() && !matches!(target, PackageTarget::Web) {
        return Err(format!(
            "package output already exists: {}",
            package_root.display()
        ));
    }
    if matches!(target, PackageTarget::Web) {
        return package_web_workspace_with_portal(
            workspace,
            &package_root,
            development_build,
            portal_profile,
        );
    }
    if !matches!(target, PackageTarget::Desktop) {
        return package_mobile_workspace(
            workspace,
            target,
            Path::new(&workspace.manifest.entry),
            &package_root,
            development_build,
            &[],
            0,
            0,
        );
    }
    validate_desktop_network_guest_contract(&workspace.manifest)?;
    validate_desktop_package_output_location(workspace, &package_root)?;
    let staging_name = format!(
        ".{}.staging",
        package_root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("stasis-package")
    );
    let staging_root = package_root.with_file_name(staging_name);
    if staging_root.exists() {
        return Err(format!(
            "package staging output already exists: {}",
            staging_root.display()
        ));
    }
    let manifest_path = workspace.root.join(MANIFEST_NAME);
    let manifest_bytes = fs::read(&manifest_path).map_err(|error| {
        format!(
            "failed to read desktop package manifest {}: {error}",
            manifest_path.display()
        )
    })?;
    let manifest_snapshot = parse_project_manifest(&manifest_bytes)?;
    if manifest_snapshot != workspace.manifest {
        return Err(format!(
            "desktop package manifest changed after workspace load: {}",
            manifest_path.display()
        ));
    }
    let mut provenance = resolve_package_provenance(development_build)?;
    provenance["project_configuration"] = project_configuration_provenance(workspace)?;
    let (network_enabled, network_client_enabled) = workspace.network_roles()?;
    let mut aot_artifact_root = DesktopPackageAotArtifactRoot::new()?;
    fs::create_dir_all(&staging_root)
        .map_err(|error| format!("failed to create {}: {error}", staging_root.display()))?;
    let executable_file_name = executable_name(&workspace.manifest.name);
    let assembled = (|| -> Result<(), String> {
        let source_snapshot_root = staging_root.join(".source-snapshot");
        let snapshot_workspace =
            capture_desktop_package_workspace(workspace, &manifest_bytes, &source_snapshot_root)?;
        provenance["desktop_package"] =
            desktop_package_project_provenance(&snapshot_workspace, &manifest_bytes)?;
        let package_assembly_root = source_snapshot_root.join(".package-output");
        fs::create_dir_all(&package_assembly_root).map_err(|error| {
            format!(
                "failed to create desktop package assembly {}: {error}",
                package_assembly_root.display()
            )
        })?;
        let network_build = if network_enabled || network_client_enabled {
            if network_enabled {
                stage_desktop_network_guest(
                    &snapshot_workspace,
                    &package_assembly_root,
                    development_build,
                )?;
            }
            Some(build_desktop_network_library(
                &package_assembly_root,
                development_build,
            )?)
        } else {
            None
        };
        let executable = package_assembly_root.join(&executable_file_name);
        let build_result = build_workspace_with_desktop_network(
            &snapshot_workspace,
            BuildMode::Release,
            Some(&executable),
            network_build.as_ref().map(|artifacts| DesktopNetworkBuild {
                library: &artifacts.link_library,
                include_dir: artifacts
                    .header
                    .parent()
                    .expect("network header has a parent directory"),
                mode: if network_enabled && network_client_enabled {
                    DesktopNetworkMode::Dual
                } else if network_enabled {
                    DesktopNetworkMode::Host
                } else {
                    DesktopNetworkMode::Client
                },
            }),
            Some(aot_artifact_root.path()),
            !development_build,
        )?;
        if let Some(runtime_library) = network_build
            .as_ref()
            .and_then(|artifacts| artifacts.runtime_library.as_deref())
        {
            let file_name = runtime_library
                .file_name()
                .ok_or_else(|| "network runtime library has no file name".to_string())?;
            let linked_output = build_result
                .data
                .get("output")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| executable.clone());
            let staged_runtime = desktop_network_runtime_destination(&linked_output, file_name)?;
            if let Some(parent) = staged_runtime.parent() {
                fs::create_dir_all(parent).map_err(|error| {
                    format!(
                        "failed to create desktop network runtime directory {}: {error}",
                        parent.display()
                    )
                })?;
            }
            copy_file(runtime_library, &staged_runtime)?;
            if cfg!(target_os = "macos") {
                sign_output_artifact_if_configured(&staged_runtime)?;
            }
            if snapshot_workspace.manifest.uses_included_libraries() {
                let artifacts = network_build.as_ref().expect("network build exists");
                let catalog_artifact =
                    included_libraries::catalog_artifact(CanonicalTarget::host())
                        .expect("selected desktop target has a catalog artifact");
                let package_relative_runtime = staged_runtime
                    .strip_prefix(&package_assembly_root)
                    .map_err(|_| {
                        format!(
                            "network runtime {} is outside package assembly {}",
                            staged_runtime.display(),
                            package_assembly_root.display()
                        )
                    })?;
                let provenance_relative_runtime = if cfg!(windows) {
                    format!("../{}", display_path(package_relative_runtime))
                } else {
                    display_path(package_relative_runtime)
                };
                provenance["included_library_artifacts"] = json!({
                    "stasis.network": {
                        "path": provenance_relative_runtime,
                        "kind": if cfg!(windows) { "pe-shared-library" } else if cfg!(target_os = "macos") { "mach-o-dynamic-library" } else { "elf-shared-object" },
                        "load_policy": "normal-platform-dependency",
                        "sha256": sha256_file(&staged_runtime)?,
                        "size_bytes": fs::metadata(&staged_runtime)
                            .map_err(|error| format!("failed to measure {}: {error}", staged_runtime.display()))?
                            .len(),
                        "source": artifacts.source,
                        "build_duration_ms": artifacts.build_duration_ms,
                        "catalog_release": catalog_artifact.catalog_release,
                        "source_set_sha256": catalog_artifact.source_set_sha256,
                        "toolchain_sha256": catalog_artifact.toolchain_sha256,
                    }
                });
            }
        }
        let network_target = package_assembly_root.join(".network-rust-target");
        if network_target.exists() {
            fs::remove_dir_all(&network_target).map_err(|error| {
                format!("failed to remove temporary desktop network build: {error}")
            })?;
        }
        let summary = executable.with_file_name(format!(
            "{}.summary.json",
            executable.file_name().unwrap_or_default().to_string_lossy()
        ));
        if summary.exists() {
            fs::remove_file(&summary).map_err(|error| {
                format!(
                    "failed to remove package build receipt {}: {error}",
                    summary.display()
                )
            })?;
        }
        if cfg!(target_os = "macos") && network_build.is_some() {
            let linked_output = build_result
                .data
                .get("output")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| executable.clone());
            sign_output_artifact_if_configured(&macos_app_bundle_for_executable(&linked_output)?)?;
        }
        let current_manifest_bytes =
            fs::read(source_snapshot_root.join(MANIFEST_NAME)).map_err(|error| {
                format!("failed to verify captured desktop package manifest: {error}")
            })?;
        if current_manifest_bytes != manifest_bytes {
            return Err("captured desktop package manifest changed during packaging".to_string());
        }
        let current_project_provenance =
            desktop_package_project_provenance(&snapshot_workspace, &current_manifest_bytes)?;
        if current_project_provenance != provenance["desktop_package"] {
            return Err(
                "captured desktop package host source, network guest source, or vendored runtime changed during packaging"
                    .to_string(),
            );
        }
        move_dir_contents(&package_assembly_root, &staging_root)?;
        fs::remove_dir_all(&source_snapshot_root).map_err(|error| {
            format!(
                "failed to remove captured desktop package workspace {}: {error}",
                source_snapshot_root.display()
            )
        })?;
        #[cfg(windows)]
        nest_windows_desktop_payload(&staging_root, &staging_root.join(&executable_file_name))?;
        let payload_root = if cfg!(windows) {
            staging_root.join(WINDOWS_DESKTOP_PAYLOAD_DIR)
        } else {
            staging_root.clone()
        };
        fs::write(payload_root.join(MANIFEST_NAME), &manifest_bytes)
            .map_err(|error| format!("failed to stage desktop package manifest: {error}"))?;
        if !cfg!(windows) && !network_enabled && !network_client_enabled {
            if let Some(runtime) = installed_runtime_library() {
                copy_file(
                    &runtime,
                    &payload_root.join(runtime.file_name().unwrap_or_default()),
                )?;
            }
        }
        let staged_manifest = fs::read(payload_root.join(MANIFEST_NAME)).map_err(|error| {
            format!("failed to verify staged desktop package manifest: {error}")
        })?;
        if staged_manifest != manifest_bytes {
            return Err(
                "staged desktop package manifest does not match the compiled project".to_string(),
            );
        }
        write_json_file(&payload_root.join(PACKAGE_PROVENANCE_NAME), &provenance)?;
        Ok(())
    })();
    let cleanup = aot_artifact_root.cleanup();
    if let Err(error) = assembled {
        let _ = fs::remove_dir_all(&staging_root);
        return Err(error);
    }
    if let Err(error) = cleanup {
        let _ = fs::remove_dir_all(&staging_root);
        return Err(error);
    }
    fs::rename(&staging_root, &package_root).map_err(|error| {
        let _ = fs::remove_dir_all(&staging_root);
        format!(
            "failed to publish package {}: {error}",
            package_root.display()
        )
    })?;
    Ok(CommandResult::success(
        format!("packaged {} at {}", target.as_str(), package_root.display()),
        json!({
            "target": target.as_str(),
            "output": display_path(&package_root),
            "provenance": if cfg!(windows) {
                format!("{WINDOWS_DESKTOP_PAYLOAD_DIR}/{PACKAGE_PROVENANCE_NAME}")
            } else {
                PACKAGE_PROVENANCE_NAME.to_string()
            },
            "development_build": provenance["development_build"],
            "network_guest_bundle": network_enabled.then_some(if cfg!(windows) {
                format!("{WINDOWS_DESKTOP_PAYLOAD_DIR}/network_guest.bundle")
            } else {
                "network_guest.bundle".to_string()
            }),
            "network_client": network_client_enabled,
        }),
    ))
}

fn desktop_network_runtime_destination(
    linked_output: &Path,
    runtime_file_name: &std::ffi::OsStr,
) -> Result<PathBuf, String> {
    let executable_dir = linked_output.parent().ok_or_else(|| {
        format!(
            "linked desktop executable has no parent: {}",
            linked_output.display()
        )
    })?;
    if cfg!(target_os = "macos") {
        let contents = executable_dir.parent().ok_or_else(|| {
            format!(
                "macOS packaged executable is missing its Contents directory: {}",
                linked_output.display()
            )
        })?;
        Ok(contents.join("Frameworks").join(runtime_file_name))
    } else {
        Ok(executable_dir.join(runtime_file_name))
    }
}

fn macos_app_bundle_for_executable(linked_output: &Path) -> Result<PathBuf, String> {
    linked_output
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .filter(|path| path.extension().is_some_and(|extension| extension == "app"))
        .ok_or_else(|| {
            format!(
                "macOS packaged executable is not inside an app bundle: {}",
                linked_output.display()
            )
        })
}

const WEB_INDEX_HTML: &str = include_str!("../../../runtime/web/index.html");
const WEB_PORTAL_CSS: &str = include_str!("../../../runtime/web/portal.css");
const WEB_PORTAL_CONTROLS: &str = include_str!("../../../runtime/web/portal_controls.html");
const WEB_RUNTIME_JS: &str = include_str!("../../../runtime/web/game.js");
const WEB_AD_LIFECYCLE_JS: &str = include_str!("../../../runtime/web/ad_lifecycle.js");
const WEB_REPLAY_CONTROLLER_JS: &str = include_str!("../../../runtime/web/replay_controller.mjs");

struct WebWasmArtifact {
    bytes: Vec<u8>,
    optimized: bool,
    input_bytes: usize,
}

fn prepare_web_wasm(
    module_bytes: &[u8],
    staging_root: &Path,
    development_build: bool,
) -> Result<WebWasmArtifact, String> {
    if development_build {
        return Ok(WebWasmArtifact {
            bytes: module_bytes.to_vec(),
            optimized: false,
            input_bytes: module_bytes.len(),
        });
    }

    let configured = env::var_os("STASIS_WASM_OPT");
    let executables = configured.clone().map_or_else(
        || vec![OsString::from("wasm-opt"), OsString::from("wasmopt")],
        |executable| vec![executable],
    );
    let input_path = staging_root.join(".game.unoptimized.wasm");
    let output_path = staging_root.join(".game.optimized.wasm");
    fs::write(&input_path, module_bytes)
        .map_err(|error| format!("failed to stage {}: {error}", input_path.display()))?;
    let mut result = None;
    for executable in &executables {
        match Command::new(executable)
            .arg("-Oz")
            .arg(&input_path)
            .arg("-o")
            .arg(&output_path)
            .output()
        {
            Ok(output) => {
                result = Some((executable, output));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && configured.is_none() => {}
            Err(error) => {
                let _ = fs::remove_file(&input_path);
                return Err(format!(
                    "failed to run wasm-opt at {}: {error}",
                    Path::new(executable).display()
                ));
            }
        }
    }
    let _ = fs::remove_file(&input_path);

    let Some((_, output)) = result else {
        return Ok(WebWasmArtifact {
            bytes: module_bytes.to_vec(),
            optimized: false,
            input_bytes: module_bytes.len(),
        });
    };
    if !output.status.success() {
        let _ = fs::remove_file(&output_path);
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!(
            "wasm-opt failed with status {}{}",
            output.status,
            if stderr.is_empty() {
                String::new()
            } else {
                format!(": {stderr}")
            }
        ));
    }
    let bytes = fs::read(&output_path)
        .map_err(|error| format!("failed to read {}: {error}", output_path.display()))?;
    let _ = fs::remove_file(&output_path);
    if !bytes.starts_with(b"\0asm\x01\0\0\0") {
        return Err("wasm-opt produced an invalid WebAssembly module header".to_string());
    }
    Ok(WebWasmArtifact {
        bytes,
        optimized: true,
        input_bytes: module_bytes.len(),
    })
}

fn normalize_web_package_source_path(path: &str) -> String {
    let mut normalized = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized.to_string_lossy().replace('\\', "/")
}

fn package_input_directory_provenance(
    workspace: &Workspace,
    relative: &Path,
) -> Result<Value, String> {
    validate_relative_path("desktop package input", relative)?;
    let directory = workspace.root.join(relative);
    if !directory.exists() {
        return Ok(Value::Null);
    }
    if !directory.is_dir() {
        return Err(format!(
            "desktop package input is not a directory: {}",
            directory.display()
        ));
    }
    Ok(json!({
        "path": normalize_web_package_source_path(&relative.to_string_lossy()),
        "sha256": directory_sha256(&directory)?,
    }))
}

fn desktop_entry_support_path(entry: &str) -> Result<PathBuf, String> {
    let entry_path = Path::new(entry);
    validate_relative_path("desktop package entry", entry_path)?;
    let entry_stem = entry_path.file_stem().ok_or_else(|| {
        format!(
            "desktop package entry has no file name: {}",
            entry_path.display()
        )
    })?;
    Ok(entry_path
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(entry_stem))
}

fn resolve_destination_path(candidate: &Path) -> Result<PathBuf, String> {
    let mut normalized = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err(format!("failed to resolve path {}", candidate.display()));
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    let mut ancestor = normalized.as_path();
    let mut missing = Vec::new();
    while !ancestor.exists() {
        let name = ancestor
            .file_name()
            .ok_or_else(|| format!("failed to resolve path {}", candidate.display()))?;
        missing.push(name.to_os_string());
        ancestor = ancestor
            .parent()
            .ok_or_else(|| format!("failed to resolve path {}", candidate.display()))?;
    }
    let mut resolved = ancestor
        .canonicalize()
        .map_err(|error| format!("failed to resolve path {}: {error}", candidate.display()))?;
    for component in missing.iter().rev() {
        resolved.push(component);
    }
    Ok(resolved)
}

fn destination_starts_with(candidate: &Path, base: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut candidate = candidate.components();
        for expected in base.components() {
            let Some(actual) = candidate.next() else {
                return false;
            };
            if !actual
                .as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&expected.as_os_str().to_string_lossy())
            {
                return false;
            }
        }
        true
    }
    #[cfg(not(windows))]
    {
        candidate.starts_with(base)
    }
}

fn validate_desktop_package_output_location(
    workspace: &Workspace,
    package_root: &Path,
) -> Result<(), String> {
    let resolved_output = resolve_destination_path(package_root)?;
    let mut captured_inputs = vec![
        PathBuf::from("vendor"),
        PathBuf::from("assets"),
        PathBuf::from("data"),
    ];
    captured_inputs.push(desktop_entry_support_path(&workspace.manifest.entry)?);
    if workspace
        .manifest
        .network_roles_for(CanonicalTarget::host())?
        .0
    {
        if let Some(web_entry) = workspace
            .manifest
            .web
            .as_ref()
            .map(|web| web.entry.as_str())
            .filter(|entry| !entry.is_empty())
        {
            captured_inputs.push(desktop_entry_support_path(web_entry)?);
        }
    }
    captured_inputs.sort();
    captured_inputs.dedup();

    for relative in captured_inputs {
        let input = workspace.root.join(&relative);
        let resolved_input = resolve_destination_path(&input)?;
        if destination_starts_with(&resolved_output, &resolved_input) {
            return Err(format!(
                "desktop package output must not be inside captured input directory {}",
                input.display()
            ));
        }
    }
    Ok(())
}

fn package_project_provenance(
    workspace: &Workspace,
    entry: &str,
    manifest_bytes: &[u8],
) -> Result<Value, String> {
    let files = load_workshop_edit_workspace(&workspace.root, Path::new(entry))?;
    let files = workshop_reachable_files(&files, Path::new(entry))?;
    let reachable_sources = files
        .iter()
        .map(|file| {
            let source_path = Path::new(&file.path);
            let relative = source_path
                .strip_prefix(&workspace.root)
                .unwrap_or(source_path);
            (
                normalize_web_package_source_path(&relative.to_string_lossy()),
                format!("{:x}", Sha256::digest(file.source.as_bytes())),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let normalized_entry = normalize_web_package_source_path(entry);
    let entry_sha256 = reachable_sources
        .get(&normalized_entry)
        .cloned()
        .ok_or_else(|| {
            format!(
                "compiled package entry is missing from reachable source provenance: {normalized_entry}"
            )
        })?;
    let vendor = workspace
        .manifest
        .vendor
        .as_ref()
        .map(|vendor| {
            let actual_sha256 = vendor_directory_sha256(&workspace.root.join("vendor/stasis"));
            actual_sha256.map(|actual_sha256| {
                json!({
                    "release_id": vendor.stasis.release_id,
                    "recorded_sha256": vendor.stasis.sha256,
                    "recorded_hash_version": vendor.stasis.hash_version(),
                    "actual_sha256": actual_sha256,
                    "actual_hash_version": VENDOR_HASH_VERSION_CANONICAL_LF,
                })
            })
        })
        .transpose()?;
    let entry_support = desktop_entry_support_path(entry)?;
    Ok(json!({
        "manifest": {
            "path": MANIFEST_NAME,
            "sha256": format!("{:x}", Sha256::digest(manifest_bytes)),
        },
        "entry": {
            "path": normalized_entry,
            "sha256": entry_sha256,
        },
        "reachable_sources": reachable_sources,
        "vendor": vendor,
        "captured_inputs": {
            "assets": package_input_directory_provenance(workspace, Path::new("assets"))?,
            "data": package_input_directory_provenance(workspace, Path::new("data"))?,
            "entry_support": package_input_directory_provenance(workspace, &entry_support)?,
        },
    }))
}

fn desktop_native_adapter_provenance(workspace: &Workspace) -> Result<Option<Value>, String> {
    let Some(adapter) = workspace
        .manifest
        .desktop
        .as_ref()
        .map(|desktop| &desktop.native_adapter)
    else {
        return Ok(None);
    };
    let source = workspace.root.join(&adapter.source);
    let resolved = source.canonicalize().map_err(|error| {
        format!(
            "failed to resolve desktop native adapter source {}: {error}",
            source.display()
        )
    })?;
    let workspace_root = workspace.root.canonicalize().map_err(|error| {
        format!(
            "failed to resolve desktop native adapter workspace {}: {error}",
            workspace.root.display()
        )
    })?;
    if !destination_starts_with(&resolved, &workspace_root) {
        return Err(format!(
            "desktop native adapter source resolves outside the workspace: {}",
            source.display()
        ));
    }
    let metadata = fs::metadata(&resolved).map_err(|error| {
        format!(
            "failed to inspect desktop native adapter source {}: {error}",
            source.display()
        )
    })?;
    if !metadata.is_file() {
        return Err(format!(
            "desktop native adapter source is not a file: {}",
            source.display()
        ));
    }
    if metadata.len() > MAX_DESKTOP_NATIVE_ADAPTER_SOURCE_BYTES {
        return Err(format!(
            "desktop native adapter source exceeds {} bytes: {}",
            MAX_DESKTOP_NATIVE_ADAPTER_SOURCE_BYTES,
            source.display()
        ));
    }
    let bytes = fs::read(&resolved).map_err(|error| {
        format!(
            "failed to read desktop native adapter source {}: {error}",
            source.display()
        )
    })?;
    Ok(Some(json!({
        "abi_version": adapter.abi_version,
        "source": normalize_web_package_source_path(&adapter.source.to_string_lossy()),
        "sha256": format!("{:x}", Sha256::digest(&bytes)),
        "system_links": adapter.system_links,
    })))
}

fn capture_desktop_package_workspace(
    workspace: &Workspace,
    manifest_bytes: &[u8],
    snapshot_root: &Path,
) -> Result<Workspace, String> {
    if snapshot_root.exists() {
        return Err(format!(
            "desktop package source snapshot already exists: {}",
            snapshot_root.display()
        ));
    }
    desktop_native_adapter_provenance(workspace)?;

    let mut entries = vec![workspace.manifest.entry.as_str()];
    if workspace.network_roles()?.0 {
        let web_entry = workspace
            .manifest
            .web
            .as_ref()
            .map(|web| web.entry.as_str())
            .filter(|entry| !entry.is_empty())
            .ok_or_else(|| {
                "network-enabled desktop projects must declare web.entry for the guest bundle"
                    .to_string()
            })?;
        entries.push(web_entry);
    }

    let mut sources = BTreeMap::<PathBuf, String>::new();
    for entry in &entries {
        let files = load_workshop_edit_workspace(&workspace.root, Path::new(entry))?;
        for file in workshop_reachable_files(&files, Path::new(entry))? {
            let source_path = Path::new(&file.path);
            let relative = if source_path.is_absolute() {
                source_path.strip_prefix(&workspace.root).map_err(|_| {
                    format!(
                        "desktop package source resolves outside the workspace: {}",
                        source_path.display()
                    )
                })?
            } else {
                source_path
            };
            validate_relative_path("desktop package source", relative)?;
            if let Some(previous) = sources.insert(relative.to_path_buf(), file.source.clone()) {
                if previous != file.source {
                    return Err(format!(
                        "desktop package source changed while capturing it: {}",
                        relative.display()
                    ));
                }
            }
        }
    }

    fs::create_dir_all(snapshot_root).map_err(|error| {
        format!(
            "failed to create desktop package source snapshot {}: {error}",
            snapshot_root.display()
        )
    })?;
    fs::write(snapshot_root.join(MANIFEST_NAME), manifest_bytes).map_err(|error| {
        format!(
            "failed to capture desktop package manifest in {}: {error}",
            snapshot_root.display()
        )
    })?;
    for directory in ["vendor", "assets", "data"] {
        copy_dir_if_exists(
            &workspace.root.join(directory),
            &snapshot_root.join(directory),
        )?;
    }
    stasis::rewrite_packaged_json_asset_paths(&snapshot_root.join("data"), "data")?;
    for entry in entries {
        let entry = Path::new(entry);
        validate_relative_path("desktop package entry", entry)?;
        let package_dir_name = entry.file_stem().ok_or_else(|| {
            format!(
                "desktop package entry has no file name: {}",
                entry.display()
            )
        })?;
        let package_dir_name = package_dir_name.to_str().ok_or_else(|| {
            format!(
                "desktop package entry has a non-UTF-8 file name: {}",
                entry.display()
            )
        })?;
        let support_relative = entry
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .join(package_dir_name);
        copy_dir_if_exists(
            &workspace.root.join(&support_relative),
            &snapshot_root.join(&support_relative),
        )?;
        stasis::rewrite_packaged_json_asset_paths(
            &snapshot_root.join(&support_relative),
            package_dir_name,
        )?;
    }
    for (relative, source) in sources {
        let destination = snapshot_root.join(&relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "failed to create captured source directory {}: {error}",
                    parent.display()
                )
            })?;
        }
        fs::write(&destination, source).map_err(|error| {
            format!(
                "failed to capture desktop package source {}: {error}",
                destination.display()
            )
        })?;
    }
    if let Some(adapter) = workspace
        .manifest
        .desktop
        .as_ref()
        .map(|desktop| &desktop.native_adapter)
    {
        let source = workspace.root.join(&adapter.source);
        let destination = snapshot_root.join(&adapter.source);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "failed to create captured adapter directory {}: {error}",
                    parent.display()
                )
            })?;
        }
        let bytes = fs::read(&source).map_err(|error| {
            format!(
                "failed to capture desktop native adapter source {}: {error}",
                source.display()
            )
        })?;
        fs::write(&destination, bytes).map_err(|error| {
            format!(
                "failed to write captured desktop native adapter source {}: {error}",
                destination.display()
            )
        })?;
    }

    Ok(Workspace {
        root: canonical_workspace_root(snapshot_root)?,
        manifest: workspace.manifest.clone(),
        resolved_settings: workspace.resolved_settings.clone(),
    })
}

fn desktop_package_project_provenance(
    workspace: &Workspace,
    manifest_bytes: &[u8],
) -> Result<Value, String> {
    let project =
        package_project_provenance(workspace, workspace.manifest.entry.as_str(), manifest_bytes)?;
    let network_enabled = workspace.network_roles()?.0;
    let network_guest = if network_enabled {
        let web_entry = workspace
            .manifest
            .web
            .as_ref()
            .map(|web| web.entry.as_str())
            .filter(|entry| !entry.is_empty())
            .ok_or_else(|| {
                "network-enabled desktop projects must declare web.entry for the guest bundle"
                    .to_string()
            })?;
        Some(package_project_provenance(
            workspace,
            web_entry,
            manifest_bytes,
        )?)
    } else {
        None
    };
    Ok(json!({
        "project": project,
        "network_guest": network_guest,
        "native_adapter": desktop_native_adapter_provenance(workspace)?,
    }))
}

fn package_web_workspace(
    workspace: &Workspace,
    package_root: &Path,
    development_build: bool,
) -> Result<CommandResult, String> {
    package_web_workspace_with_portal(
        workspace,
        package_root,
        development_build,
        &WebPortalManifest::none(),
    )
}

fn package_web_workspace_with_portal(
    workspace: &Workspace,
    package_root: &Path,
    development_build: bool,
    portal_profile: &WebPortalManifest,
) -> Result<CommandResult, String> {
    let manifest_path = workspace.root.join(MANIFEST_NAME);
    let manifest_bytes = fs::read(&manifest_path).map_err(|error| {
        format!(
            "failed to read Web package manifest {}: {error}",
            manifest_path.display()
        )
    })?;
    let manifest_snapshot = parse_project_manifest(&manifest_bytes)?;
    if manifest_snapshot != workspace.manifest {
        return Err(format!(
            "Web package manifest changed after workspace load: {}",
            manifest_path.display()
        ));
    }
    let (network_library_host_enabled, _) = workspace.network_roles()?;
    let web_entry = workspace
        .manifest
        .web
        .as_ref()
        .and_then(|web| (!web.entry.is_empty()).then_some(web.entry.as_str()))
        .unwrap_or(workspace.manifest.entry.as_str());
    let files = load_workshop_edit_workspace(&workspace.root, Path::new(web_entry))?;
    validate_included_library_imports(workspace, &files)?;
    let staging_name = format!(
        ".{}.staging",
        package_root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("stasis-web-package")
    );
    let staging_root = package_root.with_file_name(staging_name);
    if staging_root.exists() {
        return Err(format!(
            "package staging output already exists: {}",
            staging_root.display()
        ));
    }
    let mut provenance = resolve_package_provenance(development_build)?;
    provenance["project_configuration"] = project_configuration_provenance(workspace)?;
    let development_build = provenance["development_build"].as_bool() == Some(true);
    fs::create_dir_all(&staging_root)
        .map_err(|error| format!("failed to create {}: {error}", staging_root.display()))?;

    let assembled = (|| -> Result<(bool, usize, usize, Value), String> {
        let files = workshop_reachable_files(&files, Path::new(web_entry))?;
        let source_provenance = files
            .iter()
            .map(|file| {
                let source_path = Path::new(&file.path);
                let relative = source_path
                    .strip_prefix(&workspace.root)
                    .unwrap_or(source_path);
                (
                    normalize_web_package_source_path(&relative.to_string_lossy()),
                    format!("{:x}", Sha256::digest(file.source.as_bytes())),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let normalized_web_entry = normalize_web_package_source_path(web_entry);
        let entry_sha256 = source_provenance
            .get(&normalized_web_entry)
            .cloned()
            .ok_or_else(|| {
                format!(
                    "compiled Web entry is missing from reachable source provenance: {normalized_web_entry}"
                )
            })?;
        let vendor_provenance = workspace
            .manifest
            .vendor
            .as_ref()
            .map(|vendor| {
                let actual_sha256 = vendor_directory_sha256(&workspace.root.join("vendor/stasis"));
                actual_sha256.map(|actual_sha256| {
                    json!({
                        "release_id": vendor.stasis.release_id,
                        "recorded_sha256": vendor.stasis.sha256,
                        "recorded_hash_version": vendor.stasis.hash_version(),
                        "actual_sha256": actual_sha256,
                        "actual_hash_version": VENDOR_HASH_VERSION_CANONICAL_LF,
                    })
                })
            })
            .transpose()?;
        let mut process = WasmProcess::new();
        configure_wasm_project(workspace, &mut process)?;
        process.set_state_data(load_packaged_state_data(
            &workspace.root,
            Some(Path::new(web_entry)),
        )?);
        process.set_reachability_policy(if development_build {
            ReachabilityPolicy::Development
        } else {
            ReachabilityPolicy::Release
        });
        process.set_debug_symbols(development_build);
        let replay_enabled = workspace
            .manifest
            .web
            .as_ref()
            .is_some_and(|web| web.replay);
        // Release packages snapshot state only through the replay controller,
        // which `web.replay` opts into; the exports cannot be removed later.
        process.set_replay_state_snapshot(development_build || replay_enabled);
        process.set_project_root(display_path(&workspace.root))?;
        process.set_required_emit_roots(&[
            "main".to_string(),
            "tick".to_string(),
            "render".to_string(),
        ]);
        let mut sources = BTreeMap::new();
        for file in files {
            let path = workspace.root.join(&file.path);
            let path = path.canonicalize().unwrap_or(path);
            let compiler_path = path.to_string_lossy().to_string();
            sources.insert(compiler_path.clone(), file.source.clone());
            process.upsert_file(compiler_path, file.source);
        }
        process.compile().map_err(|error| {
            if let Some(diagnostic) = process.last_source_diagnostic() {
                let source = source_for_diagnostic(&sources, &workspace.root, &diagnostic.path)
                    .unwrap_or("");
                let (line, column) = line_column(source, diagnostic.start);
                let display_message = format!(
                    "{}:{}:{}: {}",
                    diagnostic.path, line, column, diagnostic.message
                );
                encoded_source_diagnostic(diagnostic, display_message)
            } else {
                format!("{error:?}")
            }
        })?;
        let wasm = prepare_web_wasm(process.module_bytes(), &staging_root, development_build)?;

        let snapshot = process
            .program_snapshot()
            .ok_or_else(|| "web compile produced no ProgramSnapshot".to_string())?;
        validate_snapshot_project_configuration(workspace, snapshot, "Web compile")?;
        let loading_font = workspace
            .manifest
            .web
            .as_ref()
            .and_then(|web| web.loading_font.as_deref())
            .map(normalize_web_loading_font_path)
            .transpose()?;
        let resolved = if development_build {
            validate_program_snapshot_assets(workspace, snapshot)?
        } else {
            Some(crate::release_assets::resolve_snapshot_assets(
                &workspace.root,
                snapshot,
            )?)
        };
        let mut retained = resolved
            .as_ref()
            .map(|manifest| {
                crate::release_assets::retain_snapshot_assets(&workspace.root, snapshot, manifest)
            })
            .transpose()?;
        if !development_build {
            if let (Some(manifest), Some(loading_font)) =
                (retained.as_mut(), loading_font.as_deref())
            {
                retain_opted_in_web_loading_font(workspace, manifest, loading_font)?;
            }
        }
        stage_workspace_assets(workspace, &staging_root, retained.as_ref(), "web")?;
        stage_web_loading_font(workspace, &staging_root)?;
        if !development_build {
            apply_workspace_release_font_subsetting(
                workspace,
                &staging_root,
                snapshot,
                Some(workspace.manifest.name.as_str()),
                loading_font.as_deref(),
            )?;
        }
        let asset_paths =
            staged_web_asset_paths(&staging_root, retained.as_ref(), loading_font.as_deref())?;
        let asset_urls = staged_web_asset_urls(&staging_root, &asset_paths)?;
        let audit_asset_metadata = staged_web_asset_metadata(&staging_root)?;
        let runtime_asset_metadata = if development_build {
            audit_asset_metadata.clone()
        } else {
            release_web_asset_metadata(&audit_asset_metadata)
        };
        let mut runtime_config =
            web_runtime_config(workspace, &process, development_build, replay_enabled);
        let portal_enabled = portal_profile.provider != WebPortalProvider::None;
        runtime_config["portal"] = json!(portal_profile);
        if !portal_enabled {
            runtime_config
                .as_object_mut()
                .expect("generated Web runtime config object")
                .remove("adLifecycleUrl");
        } else {
            runtime_config["adLifecycleUrl"] = json!(web_content_hash_url(
                "ad_lifecycle.js",
                WEB_AD_LIFECYCLE_JS.as_bytes()
            ));
        }
        runtime_config["asset_urls"] = asset_urls.clone();
        runtime_config["asset_metadata"] = runtime_asset_metadata.clone();
        let asset_identity_path = staging_root.join(ASSET_PACKAGE_IDENTITY_PATH);
        if development_build && asset_identity_path.is_file() {
            runtime_config["asset_package"] =
                serde_json::from_slice(&fs::read(&asset_identity_path).map_err(|error| {
                    format!(
                        "failed to read Web asset package identity {}: {error}",
                        asset_identity_path.display()
                    )
                })?)
                .map_err(|error| format!("failed to decode Web asset package identity: {error}"))?;
        }
        let audio_enabled = process.imported_symbols().iter().any(|symbol| {
            symbol.starts_with("audio_") || symbol.contains("_audio_") || symbol == "web_play_tone"
        });
        let network_runtime_imported = process
            .imported_symbols()
            .iter()
            .any(|symbol| symbol.starts_with("stasis_web_network_"));
        let wasm_url = web_content_hash_url("game.wasm", &wasm.bytes);
        let linked_runtime = link_web_runtime(
            &process,
            audio_enabled,
            network_runtime_imported,
            development_build,
            replay_enabled,
            portal_enabled,
        )?
        .replace("__STASIS_WASM_URL__", &wasm_url)
        .replace("__STASIS_WASM_BYTES__", &wasm.bytes.len().to_string());
        let packaged_runtime = if development_build {
            linked_runtime.clone()
        } else {
            minify_web_script(&linked_runtime)?
        };
        let replay_controller_bytes = replay_enabled.then_some(WEB_REPLAY_CONTROLLER_JS.as_bytes());
        if let Some(replay_controller_bytes) = replay_controller_bytes {
            let replay_controller_url =
                web_content_hash_url("replay_controller.mjs", replay_controller_bytes);
            let snapshot = process
                .program_snapshot()
                .ok_or_else(|| "web compile produced no ProgramSnapshot".to_string())?;
            let mut runtime_identity = Sha256::new();
            runtime_identity.update(b"stasis.replay.web-runtime.v1\0");
            runtime_identity.update((packaged_runtime.len() as u64).to_le_bytes());
            runtime_identity.update(packaged_runtime.as_bytes());
            runtime_identity.update((replay_controller_bytes.len() as u64).to_le_bytes());
            runtime_identity.update(replay_controller_bytes);
            let asset_manifest_sha256 = if asset_identity_path.is_file() {
                let identity: stasis_assets::AssetPackageIdentity =
                    serde_json::from_slice(&fs::read(&asset_identity_path).map_err(|error| {
                        format!(
                            "failed to read Web asset package identity {}: {error}",
                            asset_identity_path.display()
                        )
                    })?)
                    .map_err(|error| {
                        format!("failed to decode Web asset package identity: {error}")
                    })?;
                identity.validate().map_err(|error| error.to_string())?;
                Some(identity.manifest_sha256)
            } else {
                None
            };
            let consumer_runtime_sha256 = format!("{:x}", runtime_identity.finalize());
            let compatibility =
                packaged_replay_compatibility(snapshot, asset_manifest_sha256.clone())?;
            runtime_config["replayControllerUrl"] = json!(replay_controller_url);
            runtime_config["replayIdentity"] = json!({
                "compatibility": compatibility,
                "consumer": {
                    "target": "wasm32-web",
                    "runtime_sha256": consumer_runtime_sha256,
                },
            });
        }
        let runtime_json = serde_json::to_string(&runtime_config)
            .map_err(|error| format!("failed to encode static web runtime metadata: {error}"))?
            .replace("</", "<\\/");
        let linked_bundle = format!("window.STASIS_GAME = {runtime_json};\n{linked_runtime}");
        let runtime_bundle = format!("window.STASIS_GAME = {runtime_json};\n{packaged_runtime}");
        let size_metrics = web_package_size_metrics(
            &linked_bundle,
            &runtime_bundle,
            &audit_asset_metadata,
            &runtime_asset_metadata,
            !development_build,
        )?;
        provenance["web_package"] = json!({
            "asset_metadata_audit": audit_asset_metadata,
            "size_metrics": size_metrics.clone(),
            "project": {
                "manifest": {
                    "path": MANIFEST_NAME,
                    "sha256": format!("{:x}", Sha256::digest(&manifest_bytes)),
                },
                "entry": {
                    "path": normalized_web_entry,
                    "sha256": entry_sha256,
                },
                "reachable_sources": source_provenance,
                "vendor": vendor_provenance,
            },
        });
        let wasm_path = staging_root.join("game.wasm");
        fs::write(&wasm_path, &wasm.bytes)
            .map_err(|error| format!("failed to write {}: {error}", wasm_path.display()))?;
        fs::write(staging_root.join("game.js"), &runtime_bundle)
            .map_err(|error| format!("failed to write web runtime: {error}"))?;
        if portal_profile.provider != WebPortalProvider::None {
            fs::write(
                staging_root.join("ad_lifecycle.js"),
                WEB_AD_LIFECYCLE_JS.as_bytes(),
            )
            .map_err(|error| format!("failed to write Web ad lifecycle module: {error}"))?;
        }
        if let Some(replay_controller_bytes) = replay_controller_bytes {
            fs::write(
                staging_root.join("replay_controller.mjs"),
                replay_controller_bytes,
            )
            .map_err(|error| format!("failed to write Web replay controller: {error}"))?;
        }
        let game_url = web_content_hash_url("game.js", runtime_bundle.as_bytes());
        let loading_font_url = loading_font
            .as_deref()
            .map(|path| {
                asset_urls.get(path).and_then(Value::as_str).ok_or_else(|| {
                    format!("staged Web loading font is missing from hashed asset URLs: {path}")
                })
            })
            .transpose()?;
        let web_index = web_index_html_with_script(
            &workspace.manifest.name,
            development_build,
            portal_enabled,
            loading_font_url.as_deref(),
            workspace.manifest.web.as_ref().and_then(|web| web.viewport),
            &game_url,
        );
        let web_index = if development_build {
            web_index
        } else {
            minify_web_index_script(&web_index)?
        };
        fs::write(staging_root.join("index.html"), web_index)
            .map_err(|error| format!("failed to write web index: {error}"))?;

        if network_library_host_enabled {
            let mut bundle_files = vec![
                stasis_network::BundleFile {
                    path: "index.html".to_string(),
                    mime: "text/html; charset=utf-8".to_string(),
                    bytes: fs::read(staging_root.join("index.html"))
                        .map_err(|error| format!("failed to read staged web index: {error}"))?,
                },
                stasis_network::BundleFile {
                    path: "game.js".to_string(),
                    mime: "text/javascript".to_string(),
                    bytes: runtime_bundle.as_bytes().to_vec(),
                },
                stasis_network::BundleFile {
                    path: "game.wasm".to_string(),
                    mime: "application/wasm".to_string(),
                    bytes: wasm.bytes.clone(),
                },
            ];
            if portal_profile.provider != WebPortalProvider::None {
                bundle_files.push(stasis_network::BundleFile {
                    path: "ad_lifecycle.js".to_string(),
                    mime: "text/javascript".to_string(),
                    bytes: WEB_AD_LIFECYCLE_JS.as_bytes().to_vec(),
                });
            }
            if let Some(replay_controller_bytes) = replay_controller_bytes {
                bundle_files.push(stasis_network::BundleFile {
                    path: "replay_controller.mjs".to_string(),
                    mime: "text/javascript".to_string(),
                    bytes: replay_controller_bytes.to_vec(),
                });
            }
            for path in &asset_paths {
                let staged_path = staging_root.join(path);
                let bytes = fs::read(&staged_path).map_err(|error| {
                    format!(
                        "failed to read staged network guest asset {}: {error}",
                        staged_path.display()
                    )
                })?;
                bundle_files.push(stasis_network::BundleFile {
                    path: path.clone(),
                    mime: network_guest_asset_mime_for_path(path, retained.as_ref()).to_string(),
                    bytes,
                });
            }
            append_staged_font_license_files(&staging_root, &mut bundle_files)?;
            let bundle = stasis_network::StaticBundle::new(bundle_files)
                .map_err(|error| format!("failed to create network guest bundle: {error}"))?;
            let encoded = bundle
                .encode()
                .map_err(|error| format!("failed to encode network guest bundle: {error}"))?;
            fs::write(staging_root.join("network_guest.bundle"), &encoded)
                .map_err(|error| format!("failed to write network guest bundle: {error}"))?;
            write_json_file(
                &staging_root.join("network_guest.bundle.json"),
                &json!({
                    "format": "stasis.static_bundle.v1",
                    "path": "network_guest.bundle",
                    "length": encoded.len(),
                    "sha256": format!("{:x}", Sha256::digest(&encoded)),
                }),
            )?;
        }

        write_json_file(&staging_root.join(PACKAGE_PROVENANCE_NAME), &provenance)?;
        if portal_profile.provider != WebPortalProvider::None {
            create_web_upload_zip(&staging_root, portal_profile.provider)?;
        }
        Ok((
            wasm.optimized,
            wasm.input_bytes,
            wasm.bytes.len(),
            size_metrics,
        ))
    })();
    let (wasm_optimized, wasm_input_bytes, wasm_output_bytes, web_size_metrics) = match assembled {
        Ok(package) => package,
        Err(error) => {
            let _ = fs::remove_dir_all(&staging_root);
            return Err(error);
        }
    };
    let current_manifest_bytes = match fs::read(&manifest_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = fs::remove_dir_all(&staging_root);
            return Err(format!(
                "failed to re-read Web package manifest {}: {error}",
                manifest_path.display()
            ));
        }
    };
    if current_manifest_bytes != manifest_bytes {
        let _ = fs::remove_dir_all(&staging_root);
        return Err(format!(
            "Web package manifest changed while packaging: {}",
            manifest_path.display()
        ));
    }
    publish_package_output(&staging_root, package_root)?;
    let optimization = if wasm_optimized {
        "wasm-opt -Oz"
    } else if development_build {
        "development Wasm"
    } else {
        "unoptimized Wasm; wasm-opt not found"
    };
    Ok(CommandResult::success(
        format!(
            "packaged web at {} ({optimization})",
            package_root.display()
        ),
        json!({
            "target": "web",
            "output": display_path(package_root),
            "play": "index.html",
            "wasm": "game.wasm",
            "wasm_optimized": wasm_optimized,
            "wasm_input_bytes": wasm_input_bytes,
            "wasm_output_bytes": wasm_output_bytes,
            "web_size_metrics": web_size_metrics,
            "provenance": PACKAGE_PROVENANCE_NAME,
            "project_configuration": provenance["project_configuration"],
            "development_build": provenance["development_build"],
            "web_entry": workspace
                .manifest
                .web
                .as_ref()
                .and_then(|web| (!web.entry.is_empty()).then_some(web.entry.as_str()))
                .unwrap_or(workspace.manifest.entry.as_str()),
            "network_guest_bundle": network_library_host_enabled.then_some("network_guest.bundle"),
            "portal_profile": portal_profile,
        }),
    ))
}

fn publish_package_output(staging_root: &Path, package_root: &Path) -> Result<(), String> {
    let previous_root = package_root.with_file_name(format!(
        ".{}.previous",
        package_root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("stasis-package")
    ));
    let replacing = package_root.exists();
    if replacing {
        if previous_root.exists() {
            let _ = fs::remove_dir_all(staging_root);
            return Err(format!(
                "package replacement backup already exists: {}",
                previous_root.display()
            ));
        }
        fs::rename(package_root, &previous_root).map_err(|error| {
            let _ = fs::remove_dir_all(staging_root);
            format!(
                "failed to prepare package replacement {}: {error}",
                package_root.display()
            )
        })?;
    }
    if let Err(error) = fs::rename(staging_root, package_root) {
        let rollback = if replacing {
            fs::rename(&previous_root, package_root)
                .map_err(|rollback_error| format!("; rollback failed: {rollback_error}"))
        } else {
            Ok(())
        };
        let _ = fs::remove_dir_all(staging_root);
        return Err(format!(
            "failed to publish package {}: {error}{}",
            package_root.display(),
            rollback.err().unwrap_or_default()
        ));
    }
    if replacing {
        fs::remove_dir_all(&previous_root).map_err(|error| {
            format!(
                "published package but failed to remove previous output {}: {error}",
                previous_root.display()
            )
        })?;
    }
    Ok(())
}

#[cfg(test)]
fn web_index_html(
    title: &str,
    development_build: bool,
    loading_font: Option<&str>,
    viewport: Option<WebViewportManifest>,
) -> String {
    web_index_html_with_script(
        title,
        development_build,
        false,
        loading_font,
        viewport,
        "game.js",
    )
}

fn web_index_html_with_script(
    title: &str,
    development_build: bool,
    portal_enabled: bool,
    loading_font: Option<&str>,
    viewport: Option<WebViewportManifest>,
    game_script: &str,
) -> String {
    let viewport = viewport.unwrap_or(DEFAULT_WEB_VIEWPORT);
    let (hud_style, hud) = if development_build {
        (
            "#stasis-hud { position: absolute; top: 10px; left: 10px; padding: 8px 10px; background: #000b; border: 1px solid #53d8fb88; line-height: 1.4; pointer-events: none; } #stasis-hud[hidden] { display: none !important; }",
            r#"<div id="stasis-hud" role="status" aria-live="polite" aria-hidden="true" hidden>Starting Wasm...</div>"#,
        )
    } else {
        ("", "")
    };
    let (loading_font_face, loading_font_family) = loading_font
        .map(|path| {
            let unhashed_path = path.split_once('?').map_or(path, |(path, _)| path);
            let (mime, format) = match Path::new(unhashed_path)
                .extension()
                .and_then(|extension| extension.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("ttf") => ("ttf", "truetype"),
                Some("otf") => ("otf", "opentype"),
                Some("woff") => ("woff", "woff"),
                Some("woff2") => ("woff2", "woff2"),
                _ => ("font", "font"),
            };
            (
                format!(
                    "<link rel=\"preload\" href=\"{path}\" as=\"font\" type=\"font/{mime}\" crossorigin>\n  <style>@font-face {{ font-family: \"StasisLoadingFont\"; src: url(\"{path}\") format(\"{format}\"); font-display: block; }}</style>"
                ),
                "\"StasisLoadingFont\", ".to_string(),
            )
        })
        .unwrap_or_else(|| (String::new(), String::new()));
    WEB_INDEX_HTML
        .replace(
            "    /* __STASIS_PORTAL_CSS__ */",
            if portal_enabled {
                WEB_PORTAL_CSS.trim_end()
            } else {
                ""
            },
        )
        .replace(
            "    <!-- __STASIS_PORTAL_CONTROLS__ -->",
            if portal_enabled {
                WEB_PORTAL_CONTROLS.trim_end()
            } else {
                ""
            },
        )
        .replace("__STASIS_GAME_TITLE__", title)
        .replace("__STASIS_PERFORMANCE_HUD_STYLE__", hud_style)
        .replace("__STASIS_PERFORMANCE_HUD__", hud)
        .replace("__STASIS_LOADING_FONT_FACE__", &loading_font_face)
        .replace("__STASIS_LOADING_FONT_FAMILY__", &loading_font_family)
        .replace("__STASIS_LOGICAL_WIDTH__", &viewport.width.to_string())
        .replace("__STASIS_LOGICAL_HEIGHT__", &viewport.height.to_string())
        .replace("__STASIS_GAME_SCRIPT__", game_script)
}

fn link_web_runtime(
    process: &WasmProcess,
    audio_enabled: bool,
    network_enabled: bool,
    development_build: bool,
    replay_enabled: bool,
    portal_enabled: bool,
) -> Result<String, String> {
    let runtime = strip_web_runtime_feature(WEB_RUNTIME_JS, "audio", audio_enabled);
    let runtime = strip_web_runtime_feature(&runtime, "network", network_enabled);
    let runtime = strip_web_runtime_imports(&runtime, process.imported_symbols())?;
    if development_build {
        return Ok(runtime);
    }
    let mut runtime = runtime.replace(
        "const RELEASE_WEB_HOST = false;",
        "const RELEASE_WEB_HOST = true;",
    );
    if !portal_enabled {
        runtime = runtime.replace(
            "const WEB_PORTAL_RUNTIME = true;",
            "const WEB_PORTAL_RUNTIME = false;",
        );
    }
    let memory = process.memory_layout();
    if !memory.contains_key("gfx_cmd_i32") || !memory.contains_key("gfx_cmd_f32") {
        runtime = runtime.replace(
            "const WEB_COMMAND_BUFFER = true;",
            "const WEB_COMMAND_BUFFER = false;",
        );
    }
    Ok(if replay_enabled {
        runtime
    } else {
        runtime.replace(
            "const WEB_REPLAY_RUNTIME = true;",
            "const WEB_REPLAY_RUNTIME = false;",
        )
    })
}

fn strip_web_runtime_imports(
    source: &str,
    imported_symbols: &BTreeSet<String>,
) -> Result<String, String> {
    const PREFIX: &str = "// @stasis-import ";
    let mut active: Option<(String, bool)> = None;
    let mut output = Vec::new();

    for (index, line) in source.lines().enumerate() {
        let trimmed = line.trim();
        if let Some(marker) = trimmed.strip_prefix(PREFIX) {
            if let Some(symbol) = marker.strip_suffix(" begin") {
                if symbol.is_empty() || symbol.split_whitespace().count() != 1 {
                    return Err(format!(
                        "invalid Web runtime import marker on line {}: {trimmed}",
                        index + 1
                    ));
                }
                if let Some((active_symbol, _)) = active.as_ref() {
                    return Err(format!(
                        "nested Web runtime import marker for {symbol} inside {active_symbol} on line {}",
                        index + 1
                    ));
                }
                active = Some((symbol.to_string(), imported_symbols.contains(symbol)));
                continue;
            }
            if let Some(symbol) = marker.strip_suffix(" end") {
                match active.take() {
                    Some((active_symbol, _)) if active_symbol == symbol => continue,
                    Some((active_symbol, _)) => {
                        return Err(format!(
                            "mismatched Web runtime import marker for {symbol}; expected {active_symbol} on line {}",
                            index + 1
                        ));
                    }
                    None => {
                        return Err(format!(
                            "unmatched Web runtime import end marker for {symbol} on line {}",
                            index + 1
                        ));
                    }
                }
            }
            return Err(format!(
                "invalid Web runtime import marker on line {}: {trimmed}",
                index + 1
            ));
        }

        if active.as_ref().is_none_or(|(_, retain)| *retain) {
            output.push(line);
        }
    }

    if let Some((symbol, _)) = active {
        return Err(format!(
            "unterminated Web runtime import marker for {symbol}"
        ));
    }
    Ok(output.join("\n"))
}

fn strip_web_runtime_feature(source: &str, feature: &str, enabled: bool) -> String {
    let begin = format!("// @stasis-feature {feature} begin");
    let end = format!("// @stasis-feature {feature} end");
    let mut inside = false;
    source
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed == begin {
                inside = true;
                return None;
            }
            if trimmed == end {
                inside = false;
                return None;
            }
            (enabled || !inside).then_some(line)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// Keep these aligned with the metadata reads in runtime/web/game.js. Development
// packages retain the complete reflection tables for inspection and tooling.
const WEB_RUNTIME_BUFFERS: [&str; 5] = [
    "gfx_cmd_i32",
    "gfx_cmd_f32",
    "gfx_cmd_u8",
    "host_i32",
    "host_f32",
];
fn web_runtime_config(
    workspace: &Workspace,
    process: &WasmProcess,
    development_build: bool,
    replay_enabled: bool,
) -> Value {
    let string_literal_table = process
        .string_literal_metadata()
        .iter()
        .map(|(id, metadata)| {
            (
                id.to_string(),
                json!([metadata.offset, metadata.byte_length]),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    let memory = process
        .memory_layout()
        .iter()
        .map(|(path, layout)| {
            (
                path.clone(),
                json!({
                    "offset": layout.offset,
                    "type_id": layout.type_id,
                    "length": layout.length,
                    "stride": layout.stride,
                    "byte_backed": layout.byte_backed,
                }),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    let render_construction_lifecycle_version = process.program_snapshot().is_some_and(|snapshot| {
        let has = |name: &str| {
            snapshot
                .functions()
                .iter()
                .any(|function| function.name == name)
        };
        has("gfx_cmd_construction_reset") && has("gfx_cmd_construction_finish")
    }) as u8;
    let replay_compatibility = process.program_snapshot().map(|snapshot| {
        let mut compatibility = snapshot.replay_compatibility();
        if development_build || replay_enabled {
            if process.replay_state_snapshot_supported() {
                compatibility.state_snapshot.support = "canonical_bytes".to_string();
            }
            json!(compatibility)
        } else {
            // observedInputSlots uses these fields for the live host frame.
            json!({
                "schema": compatibility.schema,
                "host_frame_schema_version": compatibility.host_frame_schema_version,
                "observed_i32": compatibility.observed_i32,
                "observed_f32": compatibility.observed_f32,
            })
        }
    });
    let mut config = json!({
        "name": workspace.manifest.name,
        // Static literal payloads live in the Wasm UTF-8 table.  Keep an
        // empty dynamic compatibility map for hand-authored/test hosts;
        // package literals must never be copied into this JavaScript object.
        "strings": {},
        "stringLiteralTable": string_literal_table,
        "stringLiteralTableVersion": STRING_LITERAL_TABLE_VERSION,
        "memory": memory,
        "assets": {},
        "collectionViewAbiVersion": COLLECTION_VIEW_ABI_VERSION,
        "host_exports": process.host_exports(),
        "renderContractVersion": if render_construction_lifecycle_version == 1 { GFX_CMD_VERSION } else { GFX_CMD_LEGACY_VERSION },
        "renderConstructionLifecycleVersion": render_construction_lifecycle_version,
        "spriteAtlasPageSize": configured_sprite_atlas_page_size(workspace.manifest.graphics.as_ref())
            .expect("validated sprite atlas page size"),
        "replayCompatibility": replay_compatibility,
    });
    if let Some(web) = workspace.manifest.web.as_ref() {
        if let Some(budget) = validate_web_atlas_budget(web.atlas_budget_bytes.as_ref())
            .expect("validated Web manifest atlas budget")
        {
            config["atlasBudgetBytes"] = json!(budget);
        }
    }
    if !development_build {
        let mut host_symbols = process.imported_symbols().clone();
        // The module copies bytes itself; keep the same layouts as when the
        // host did the copy.
        if process.copies_bytes() {
            host_symbols.insert("sys_memcpy_u8".to_string());
        }
        prune_release_web_runtime_config(&mut config, &host_symbols);
    }
    config
}

fn prune_release_web_runtime_config(config: &mut Value, imported_symbols: &BTreeSet<String>) {
    let retain_byte_backed_memory = [
        "sys_memcpy_u8",
        "stasis_jit_sprite_from_indexed",
        "stasis_jit_storage_load_ascii",
        "stasis_jit_storage_save_ascii",
        "stasis_jit_clipboard_load_ascii",
        "stasis_jit_clipboard_save_ascii",
    ]
    .iter()
    .any(|symbol| imported_symbols.contains(*symbol));
    // Published pixels read guest i32 palettes and packed colors.
    let retain_i32_memory = [
        "sys_memcpy_i32",
        "stasis_jit_sprite_from_indexed",
        "stasis_jit_sprite_from_rgba",
    ]
    .iter()
    .any(|symbol| imported_symbols.contains(*symbol));
    let retain_f32_memory = [
        "sys_memcpy_f32",
        "audio_push_f32_interleaved",
        "stasis_jit_audio_push_f32_interleaved",
    ]
    .iter()
    .any(|symbol| imported_symbols.contains(*symbol));
    let dynamic_text_paths = if imported_symbols.contains("stasis_jit_text_run_replace")
        || imported_symbols.contains("stasis_jit_open_external_url")
    {
        config["memory"]
            .as_object()
            .expect("generated memory layouts")
            .iter()
            .filter(|(_, layout)| layout["byte_backed"].as_bool() == Some(true))
            .map(|(path, _)| path.clone())
            .collect::<BTreeSet<_>>()
    } else {
        BTreeSet::new()
    };
    config["memory"]
        .as_object_mut()
        .expect("generated memory layouts")
        .retain(|path, layout| {
            WEB_RUNTIME_BUFFERS.contains(&path.as_str())
                || WEB_HOST_GLOBALS.contains(&path.as_str())
                || dynamic_text_paths.contains(path)
                || (retain_byte_backed_memory && layout["byte_backed"].as_bool() == Some(true))
                || (retain_i32_memory && layout["type_id"].as_i64() == Some(i64::from(TYPE_ID_I32)))
                || (retain_f32_memory && layout["type_id"].as_i64() == Some(i64::from(TYPE_ID_F32)))
        });
}

#[cfg(windows)]
fn nest_windows_desktop_payload(staging_root: &Path, executable: &Path) -> Result<(), String> {
    let payload_root = staging_root.join(WINDOWS_DESKTOP_PAYLOAD_DIR);
    fs::create_dir_all(&payload_root)
        .map_err(|error| format!("failed to create {}: {error}", payload_root.display()))?;
    let entries = fs::read_dir(staging_root)
        .map_err(|error| format!("failed to read {}: {error}", staging_root.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("failed to inspect {}: {error}", staging_root.display()))?;

    for entry in entries {
        let source = entry.path();
        if source == executable
            || source == payload_root
            || entry.file_name().to_string_lossy() == "stasis_network.dll"
        {
            continue;
        }
        let destination = payload_root.join(entry.file_name());
        fs::rename(&source, &destination).map_err(|error| {
            format!(
                "failed to move Windows package payload {} to {}: {error}",
                source.display(),
                destination.display()
            )
        })?;
    }
    Ok(())
}

/// Stages the assets for one package target (`desktop` or `web`). The target's
/// `assets.targets` settings decide any per-file transcoding.
fn stage_workspace_assets(
    workspace: &Workspace,
    destination_root: &Path,
    resolved: Option<&stasis_assets::ResolvedAssetManifest>,
    target: &str,
) -> Result<(), String> {
    let assets = workspace.root.join("assets");
    validate_workspace_destination(workspace, "assets directory", &assets)?;
    if let Some(resolved) = resolved {
        // No inferred assets means there is no asset package to publish.
        if resolved.assets.is_empty()
            && resolved.dynamic_assets.is_empty()
            && !workspace.root.join(DEFAULT_ASSET_MANIFEST_PATH).is_file()
        {
            return Ok(());
        }
        crate::release_assets::prepare_target_assets(
            &workspace.root,
            target,
            resolved,
            destination_root,
            &workspace.root.join(".stasis_cache/assets"),
        )
        .map_err(|error| format!("failed to prepare {target} build assets: {error}"))?;
    } else {
        copy_dir_if_exists(&assets, &destination_root.join("assets"))?;
    }
    if destination_root.join(DEFAULT_ASSET_MANIFEST_PATH).is_file() {
        write_asset_package_identity(destination_root)?;
    }
    Ok(())
}

fn apply_workspace_release_font_subsetting(
    workspace: &Workspace,
    destination_root: &Path,
    snapshot: &ProgramSnapshot,
    shell_title: Option<&str>,
    shell_font_path: Option<&str>,
) -> Result<(), String> {
    let config = workspace
        .manifest
        .release
        .as_ref()
        .and_then(|release| release.font_subsetting.as_ref());
    if config.is_none() {
        return Ok(());
    }
    crate::release_assets::apply_release_font_subsetting(
        &workspace.root,
        destination_root,
        &workspace.root.join(".stasis_cache/font-subsets"),
        snapshot.text_coverage(),
        config,
        shell_title,
        shell_font_path,
    )?;
    Ok(())
}

fn retain_opted_in_web_loading_font(
    workspace: &Workspace,
    retained: &mut stasis_assets::ResolvedAssetManifest,
    loading_font: &str,
) -> Result<(), String> {
    let opted_in = workspace
        .manifest
        .release
        .as_ref()
        .and_then(|release| release.font_subsetting.as_ref())
        .is_some_and(|config| config.fonts.iter().any(|font| font.path == loading_font));
    if !opted_in
        || retained
            .assets
            .iter()
            .any(|asset| asset.entry.path == loading_font)
    {
        return Ok(());
    }
    if !workspace.root.join(DEFAULT_ASSET_MANIFEST_PATH).is_file() {
        let mut paths = retained
            .assets
            .iter()
            .map(|asset| asset.entry.path.clone())
            .collect::<BTreeSet<_>>();
        paths.insert(loading_font.to_string());
        *retained = resolve_project_asset_paths(&workspace.root, &paths, AssetLimits::default())
            .map_err(|error| {
                format!("failed to infer opted-in Web loading font metadata: {error}")
            })?;
        return Ok(());
    }
    let source = load_project_asset_manifest(&workspace.root, AssetLimits::default())
        .map_err(|error| format!("failed to load Web loading font metadata: {error}"))?;
    let font = source
        .assets
        .iter()
        .find(|asset| asset.entry.path == loading_font)
        .cloned()
        .map(Ok)
        .unwrap_or_else(|| {
            let paths = BTreeSet::from([loading_font.to_string()]);
            resolve_project_asset_paths(&workspace.root, &paths, AssetLimits::default())
                .map_err(|error| {
                    format!("failed to infer opted-in Web loading font metadata: {error}")
                })
                .and_then(|mut inferred| {
                    inferred.assets.pop().ok_or_else(|| {
                        format!(
                            "failed to infer opted-in Web loading font metadata for {loading_font}"
                        )
                    })
                })
        })?;
    if retained
        .assets
        .iter()
        .any(|asset| asset.entry.id == font.entry.id || asset.handle == font.handle)
    {
        return Err(format!(
            "inferred Web loading font metadata collides with an authored asset: {loading_font}"
        ));
    }
    retained.assets.push(font);
    retained
        .assets
        .sort_by(|left, right| left.entry.path.cmp(&right.entry.path));
    Ok(())
}

fn web_content_hash_url(path: &str, bytes: &[u8]) -> String {
    format!("{path}?hash={:x}", Sha256::digest(bytes))
}

fn create_web_upload_zip(package_root: &Path, provider: WebPortalProvider) -> Result<(), String> {
    let archive_path = package_root.join(format!("{}-upload.zip", provider.as_str()));
    let mut files = Vec::new();
    collect_web_upload_files(package_root, package_root, &archive_path, &mut files)?;
    files.sort_by(|left: &(String, PathBuf), right| left.0.cmp(&right.0));

    let archive_file = fs::File::create(&archive_path).map_err(|error| {
        format!(
            "failed to create Web upload archive {}: {error}",
            archive_path.display()
        )
    })?;
    let mut archive = ZipWriter::new(archive_file);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(6))
        .last_modified_time(ZipDateTime::DEFAULT)
        .unix_permissions(0o644)
        .large_file(false)
        .system(ZipSystem::Dos);
    for (name, path) in files {
        archive
            .start_file(&name, options)
            .map_err(|error| format!("failed to add {name} to Web upload archive: {error}"))?;
        let mut file = fs::File::open(&path).map_err(|error| {
            format!("failed to open Web upload file {}: {error}", path.display())
        })?;
        io::copy(&mut file, &mut archive)
            .map_err(|error| format!("failed to write {name} to Web upload archive: {error}"))?;
    }
    archive
        .finish()
        .map_err(|error| format!("failed to finish Web upload archive: {error}"))?;
    Ok(())
}

fn collect_web_upload_files(
    root: &Path,
    directory: &Path,
    archive_path: &Path,
    files: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let mut entries = fs::read_dir(directory)
        .map_err(|error| {
            format!(
                "failed to read Web package {}: {error}",
                directory.display()
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("failed to enumerate Web package files: {error}"))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        if path == archive_path {
            continue;
        }
        let file_type = entry.file_type().map_err(|error| {
            format!(
                "failed to inspect Web package file {}: {error}",
                path.display()
            )
        })?;
        if file_type.is_symlink() {
            return Err(format!(
                "symbolic link in Web package cannot be included in upload archive: {}",
                path.display()
            ));
        }
        if file_type.is_dir() {
            collect_web_upload_files(root, &path, archive_path, files)?;
            continue;
        }
        if !file_type.is_file() {
            return Err(format!(
                "unsupported special file in Web package: {}",
                path.display()
            ));
        }
        let relative = path
            .strip_prefix(root)
            .map_err(|_| format!("Web package file escaped its root: {}", path.display()))?;
        if relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(format!(
                "invalid Web upload archive path: {}",
                relative.display()
            ));
        }
        let name = relative
            .to_str()
            .ok_or_else(|| {
                format!(
                    "Web upload archive path is not Unicode: {}",
                    relative.display()
                )
            })?
            .replace('\\', "/");
        files.push((name, path));
    }
    Ok(())
}

fn staged_web_asset_paths(
    staging_root: &Path,
    retained: Option<&stasis_assets::ResolvedAssetManifest>,
    loading_font: Option<&str>,
) -> Result<Vec<String>, String> {
    let assets_root = staging_root.join("assets");
    let mut paths = if let Some(retained) = retained {
        retained
            .assets
            .iter()
            .map(|asset| asset.entry.path.clone())
            .collect::<Vec<_>>()
    } else if assets_root.is_dir() {
        content_hashes(&assets_root, "assets")?
            .into_iter()
            .map(|(path, _)| path)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    if let Some(loading_font) = loading_font {
        paths.push(loading_font.to_string());
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

fn staged_web_asset_urls(staging_root: &Path, asset_paths: &[String]) -> Result<Value, String> {
    let mut urls = serde_json::Map::new();
    for path in asset_paths {
        let bytes = fs::read(staging_root.join(&path)).map_err(|error| {
            format!(
                "failed to read staged Web asset {} for cache key: {error}",
                staging_root.join(&path).display()
            )
        })?;
        urls.insert(
            path.clone(),
            Value::String(web_content_hash_url(path, &bytes)),
        );
    }
    Ok(Value::Object(urls))
}

fn staged_web_asset_metadata(destination_root: &Path) -> Result<Value, String> {
    let manifest_path = destination_root.join(DEFAULT_ASSET_MANIFEST_PATH);
    if !manifest_path.is_file() {
        return Ok(json!({}));
    }
    let bytes = fs::read(&manifest_path).map_err(|error| {
        format!(
            "failed to read staged Web asset manifest {}: {error}",
            manifest_path.display()
        )
    })?;
    let manifest: Value = serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "failed to decode staged Web asset manifest {}: {error}",
            manifest_path.display()
        )
    })?;
    let mut metadata = serde_json::Map::new();
    for entry in manifest
        .get("assets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(path) = entry.get("path").and_then(Value::as_str) else {
            continue;
        };
        let format = entry.get("format").cloned().unwrap_or_else(|| json!({}));
        let mut item = serde_json::Map::new();
        item.insert("path".to_string(), Value::String(path.to_string()));
        if let Some(encoding) = format.get("encoding").and_then(Value::as_str) {
            item.insert("encoding".to_string(), Value::String(encoding.to_string()));
        }
        for (source, target) in [("width", "prepared_width"), ("height", "prepared_height")] {
            if let Some(value) = format.get(source).and_then(Value::as_u64) {
                item.insert(target.to_string(), Value::Number(value.into()));
            }
        }
        let prepared_path = destination_root.join(path);
        if let Ok(length) = fs::metadata(&prepared_path).map(|metadata| metadata.len()) {
            item.insert("prepared_bytes".to_string(), Value::Number(length.into()));
            if entry.get("prepared_from_sha256").is_none() && entry.get("source_bytes").is_none() {
                // Copied masters retain their source byte length in the
                // staged package; transformed assets intentionally expose
                // only the prepared length unless the manifest carries a
                // retained source length.
                item.insert("source_bytes".to_string(), Value::Number(length.into()));
            }
        }
        if let Some(value) = entry.get("source_bytes").and_then(Value::as_u64) {
            item.insert("source_bytes".to_string(), Value::Number(value.into()));
        }
        if let Some(prepare) = entry.get("prepare") {
            for (source, target) in [
                ("max_logical_width", "logical_width"),
                ("max_logical_height", "logical_height"),
            ] {
                if let Some(value) = prepare.get(source).and_then(Value::as_u64) {
                    item.insert(target.to_string(), Value::Number(value.into()));
                }
            }
        } else {
            for (source, target) in [("width", "logical_width"), ("height", "logical_height")] {
                if let Some(value) = format.get(source).and_then(Value::as_u64) {
                    item.entry(target.to_string())
                        .or_insert_with(|| Value::Number(value.into()));
                }
            }
        }
        if let Some(value) = entry
            .get("prepared_from_sha256")
            .and_then(Value::as_str)
            .or_else(|| entry.get("content_sha256").and_then(Value::as_str))
        {
            item.insert(
                "source_sha256".to_string(),
                Value::String(value.to_string()),
            );
        }
        if let Some(value) = entry.get("content_sha256").and_then(Value::as_str) {
            item.insert(
                "prepared_sha256".to_string(),
                Value::String(value.to_string()),
            );
        }
        metadata.insert(path.to_string(), Value::Object(item));
    }
    Ok(Value::Object(metadata))
}

const WEB_RELEASE_ASSET_METADATA_FIELDS: [&str; 5] = [
    "encoding",
    "prepared_width",
    "prepared_height",
    "logical_width",
    "logical_height",
];

fn release_web_asset_metadata(audit: &Value) -> Value {
    let metadata = audit
        .as_object()
        .into_iter()
        .flat_map(|metadata| metadata.iter())
        .map(|(path, item)| {
            let projected = item
                .as_object()
                .into_iter()
                .flat_map(|item| item.iter())
                .filter(|(field, _)| WEB_RELEASE_ASSET_METADATA_FIELDS.contains(&field.as_str()))
                .map(|(field, value)| (field.clone(), value.clone()))
                .collect();
            (path.clone(), Value::Object(projected))
        })
        .collect();
    Value::Object(metadata)
}

fn minify_web_script(source: &str) -> Result<String, String> {
    let allocator = Allocator::default();
    let parsed = JavaScriptParser::new(&allocator, source, SourceType::cjs()).parse();
    if !parsed.errors.is_empty() {
        return Err(format!(
            "failed to parse Web JavaScript for minification: {}",
            parsed
                .errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    let mut program = parsed.program;
    let minified = Minifier::new(MinifierOptions {
        compress: Some(CompressOptions::smallest()),
        mangle: Some(MangleOptions {
            top_level: Some(false),
            keep_names: MangleOptionsKeepNames::all_true(),
            ..MangleOptions::default()
        }),
        ..MinifierOptions::default()
    })
    .minify(&allocator, &mut program);
    Ok(Codegen::new()
        .with_options(CodegenOptions {
            minify: true,
            comments: CommentOptions::disabled(),
            ..CodegenOptions::default()
        })
        .with_scoping(minified.scoping)
        .build(&program)
        .code)
}

fn minify_web_index_script(html: &str) -> Result<String, String> {
    // The viewport fitter is the template's only inline script. Keep it
    // inline so sizing and the loading shell work before the game JS loads.
    let (before, rest) = html
        .rsplit_once("<script>")
        .ok_or("Web index is missing its inline viewport script")?;
    let (script, after) = rest
        .split_once("</script>")
        .ok_or("Web index has an unterminated inline viewport script")?;
    let compact = minify_web_script(script)?;
    if compact.to_ascii_lowercase().contains("</script") {
        return Err("minified Web viewport script contains an HTML closing script tag".into());
    }
    Ok(format!("{before}<script>{compact}</script>{after}"))
}

fn deterministic_gzip_size(bytes: &[u8]) -> Result<usize, String> {
    let mut encoder = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::best());
    encoder
        .write_all(bytes)
        .map_err(|error| format!("failed to measure Web package gzip size: {error}"))?;
    encoder
        .finish()
        .map(|gzip| gzip.len())
        .map_err(|error| format!("failed to finish Web package gzip measurement: {error}"))
}

fn byte_size_metrics(bytes: &[u8]) -> Result<Value, String> {
    Ok(json!({
        "raw_bytes": bytes.len(),
        "gzip_bytes": deterministic_gzip_size(bytes)?,
    }))
}

fn web_package_size_metrics(
    javascript_before: &str,
    javascript_after: &str,
    metadata_before: &Value,
    metadata_after: &Value,
    javascript_minified: bool,
) -> Result<Value, String> {
    let metadata_before = serde_json::to_vec(metadata_before)
        .map_err(|error| format!("failed to encode Web asset audit metadata: {error}"))?;
    let metadata_after = serde_json::to_vec(metadata_after)
        .map_err(|error| format!("failed to encode Web runtime asset metadata: {error}"))?;
    Ok(json!({
        "definition": "raw is the exact UTF-8 byte length; gzip is RFC 1952 at level 9 with mtime 0",
        "javascript_minified": javascript_minified,
        "javascript": {
            "before": byte_size_metrics(javascript_before.as_bytes())?,
            "after": byte_size_metrics(javascript_after.as_bytes())?,
        },
        "asset_metadata": {
            "before": byte_size_metrics(&metadata_before)?,
            "after": byte_size_metrics(&metadata_after)?,
        },
    }))
}

fn network_guest_asset_mime(format: &AssetFormat) -> &'static str {
    match format {
        AssetFormat::Sprite { encoding, .. } => match encoding {
            SpriteEncoding::Png => "image/png",
            SpriteEncoding::Svg => "image/svg+xml",
            SpriteEncoding::Jpeg => "image/jpeg",
            SpriteEncoding::Webp => "image/webp",
        },
        AssetFormat::Audio { encoding, .. } => match encoding {
            AudioEncoding::Wav => "audio/wav",
            AudioEncoding::Ogg => "audio/ogg",
            AudioEncoding::Mp3 => "audio/mpeg",
            AudioEncoding::M4a => "audio/mp4",
        },
        AssetFormat::Font { encoding } => match encoding {
            FontEncoding::Ttf => "font/ttf",
            FontEncoding::Otf => "font/otf",
        },
    }
}

fn network_guest_asset_mime_for_path(
    path: &str,
    retained: Option<&stasis_assets::ResolvedAssetManifest>,
) -> &'static str {
    if let Some(asset) = retained
        .into_iter()
        .flat_map(|manifest| manifest.assets.iter())
        .find(|asset| asset.entry.path == path)
    {
        return network_guest_asset_mime(&asset.entry.format);
    }
    match Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        Some("mp3") => "audio/mpeg",
        Some("m4a") => "audio/mp4",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    }
}

fn append_staged_font_license_files(
    staging_root: &Path,
    bundle_files: &mut Vec<stasis_network::BundleFile>,
) -> Result<(), String> {
    let license_root = staging_root.join("font_licenses");
    if !license_root.is_dir() {
        return Ok(());
    }
    let mut notices = fs::read_dir(&license_root)
        .map_err(|error| {
            format!(
                "failed to inspect staged font licenses {}: {error}",
                license_root.display()
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("failed to inspect staged font licenses: {error}"))?;
    notices.sort_by_key(|entry| entry.file_name());
    for notice in notices {
        let file_type = notice
            .file_type()
            .map_err(|error| format!("failed to inspect staged font license: {error}"))?;
        if !file_type.is_file()
            || notice
                .path()
                .extension()
                .and_then(|extension| extension.to_str())
                != Some("txt")
        {
            continue;
        }
        let name = notice
            .file_name()
            .into_string()
            .map_err(|_| "staged font license filename is not valid Unicode".to_string())?;
        let bytes = fs::read(notice.path()).map_err(|error| {
            format!(
                "failed to read staged font license {}: {error}",
                notice.path().display()
            )
        })?;
        bundle_files.push(stasis_network::BundleFile {
            path: format!("font_licenses/{name}"),
            mime: "text/plain; charset=utf-8".to_string(),
            bytes,
        });
    }
    Ok(())
}

fn package_mobile_command(
    workspace: &Workspace,
    target: MobilePackageTarget,
    entry: Option<&Path>,
    output: Option<&Path>,
    development_build: bool,
    profile_functions: &[String],
    profile_warmup_frames: u32,
    profile_sample_frames: u32,
) -> Result<CommandResult, String> {
    let target = target.package_target();
    let entry = entry.unwrap_or_else(|| Path::new(&workspace.manifest.entry));
    let package_root = output
        .map(|path| workspace.root.join(path))
        .unwrap_or_else(|| {
            workspace.root.join("dist").join(format!(
                "{}-{}",
                workspace.manifest.name,
                target.as_str()
            ))
        });
    validate_workspace_destination(workspace, "package output", &package_root)?;
    package_mobile_workspace(
        workspace,
        target,
        entry,
        &package_root,
        development_build,
        profile_functions,
        profile_warmup_frames,
        profile_sample_frames,
    )
}

fn validate_mobile_network_guest_contract(
    manifest: &ProjectManifest,
    target: PackageTarget,
) -> Result<(), String> {
    let (network_enabled, _) = manifest.network_roles_for(target.canonical())?;
    if target.is_mobile()
        && network_enabled
        && manifest
            .web
            .as_ref()
            .map_or(true, |web| web.entry.is_empty())
    {
        return Err(
            "network-enabled mobile projects must declare web.entry for the guest bundle"
                .to_string(),
        );
    }
    Ok(())
}

fn package_mobile_workspace(
    workspace: &Workspace,
    target: PackageTarget,
    entry: &Path,
    package_root: &Path,
    development_build: bool,
    profile_functions: &[String],
    profile_warmup_frames: u32,
    profile_sample_frames: u32,
) -> Result<CommandResult, String> {
    validate_network_client_target(&workspace.manifest, target)?;
    validate_mobile_network_guest_contract(&workspace.manifest, target)?;
    let (network_enabled, network_client_enabled) = workspace.network_roles()?;
    let files = load_workshop_edit_workspace(&workspace.root, entry)?;
    validate_included_library_imports(workspace, &files)?;
    if matches!(
        target,
        PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64
    ) && (network_enabled || network_client_enabled)
        && !cfg!(target_os = "macos")
    {
        return Err(
            "network-enabled iOS packaging requires a macOS host with Xcode and the iOS Rust toolchain"
                .to_string(),
        );
    }
    if matches!(target, PackageTarget::AndroidX86_64) && !development_build {
        return Err(
            "android-x86_64 is a test-only emulator target; pass --development-build".to_string(),
        );
    }
    if matches!(target, PackageTarget::IosSimulatorArm64) && !development_build {
        return Err(
            "ios-simulator-arm64 is a test-only simulator target; pass --development-build"
                .to_string(),
        );
    }
    if !profile_functions.is_empty() && !development_build {
        return Err("mobile function profiling requires --development-build".to_string());
    }
    if profile_functions.len() > 64 {
        return Err("mobile function profiling supports at most 64 functions".to_string());
    }
    if !profile_functions.is_empty() && profile_sample_frames == 0 {
        return Err("mobile function profiling requires at least one sample frame".to_string());
    }
    let unique_profile_functions: BTreeSet<&str> =
        profile_functions.iter().map(String::as_str).collect();
    if unique_profile_functions.len() != profile_functions.len() {
        return Err("mobile function profiling function names must be unique".to_string());
    }
    if package_root.exists() {
        return Err(format!(
            "package output already exists: {}",
            package_root.display()
        ));
    }
    let staging_root = package_root.with_file_name(format!(
        ".{}.staging",
        package_root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("stasis-mobile")
    ));
    if staging_root.exists() {
        return Err(format!(
            "package staging output already exists: {}",
            staging_root.display()
        ));
    }
    let mut provenance = resolve_package_provenance(development_build)?;
    provenance["project_configuration"] = project_configuration_provenance(workspace)?;
    fs::create_dir_all(&staging_root)
        .map_err(|error| format!("failed to create {}: {error}", staging_root.display()))?;
    let child_result = (|| -> Result<(), String> {
        let aot_root = staging_root.join("aot");
        let executable = env::current_exe()
            .map_err(|error| format!("failed to locate stasis executable: {error}"))?;
        let mut child_command = Command::new(executable);
        child_command
            .arg("mobile-aot-bundle")
            .arg("--target")
            .arg(target.as_str())
            .arg("--project-dir")
            .arg(&workspace.root)
            .arg("--entry-file")
            .arg(entry)
            .arg("--out-dir")
            .arg(&aot_root);
        if development_build {
            child_command.arg("--development-build");
        }
        if !profile_functions.is_empty() {
            child_command
                .arg("--profile-functions")
                .arg(profile_functions.join(","))
                .arg("--profile-warmup-frames")
                .arg(profile_warmup_frames.to_string())
                .arg("--profile-sample-frames")
                .arg(profile_sample_frames.to_string());
        }
        let child = child_command
            .output()
            .map_err(|error| format!("failed to launch mobile AOT packaging: {error}"))?;
        if !child.status.success() {
            return Err(format!(
                "mobile AOT packaging failed with exit code {}: stdout={} stderr={}",
                child.status.code().unwrap_or(1),
                String::from_utf8_lossy(&child.stdout).trim(),
                String::from_utf8_lossy(&child.stderr).trim()
            ));
        }
        let aot_manifest_path = aot_root.join("mobile_aot_bundle_manifest.json");
        let aot_manifest: Value =
            serde_json::from_slice(&fs::read(&aot_manifest_path).map_err(|error| {
                format!(
                    "failed to read mobile AOT bundle manifest {}: {error}",
                    aot_manifest_path.display()
                )
            })?)
            .map_err(|error| format!("failed to parse mobile AOT bundle manifest: {error}"))?;
        validate_mobile_aot_child_manifest(
            &aot_manifest,
            target,
            &provenance["project_configuration"],
        )?;
        let web_guest_bundle = if network_enabled {
            let web_guest_root = staging_root.join("web-guest");
            let web_workspace = workspace.clone().resolve_for(CanonicalTarget::Web)?;
            package_web_workspace(&web_workspace, &web_guest_root, development_build)?;
            Some(web_guest_root.join("network_guest.bundle"))
        } else {
            None
        };
        let network_artifacts = if network_enabled || network_client_enabled {
            Some(if workspace.manifest.uses_included_libraries() {
                stage_mobile_network_library(&staging_root, target)?
            } else {
                stage_legacy_mobile_network_library(&staging_root, target)?
            })
        } else {
            None
        };
        assemble_mobile_shell(
            workspace,
            target,
            &aot_root,
            &staging_root,
            &provenance,
            web_guest_bundle.as_deref(),
            network_artifacts.as_ref(),
        )?;
        Ok(())
    })();
    if let Err(error) = child_result {
        let _ = fs::remove_dir_all(&staging_root);
        return Err(error);
    }
    fs::rename(&staging_root, package_root).map_err(|error| {
        let _ = fs::remove_dir_all(&staging_root);
        format!(
            "failed to publish mobile package {}: {error}",
            package_root.display()
        )
    })?;
    Ok(CommandResult::success(
        format!("packaged {} at {}", target.as_str(), package_root.display()),
        json!({
            "target": target.as_str(),
            "output": display_path(package_root),
            "entry": display_path(entry),
            "project": match target {
                PackageTarget::AndroidArm64 | PackageTarget::AndroidX86_64 => "android",
                PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64 => {
                    "ios/StasisMobile.xcodeproj"
                }
                PackageTarget::Desktop | PackageTarget::Web => unreachable!(),
            },
            "provenance": PACKAGE_PROVENANCE_NAME,
            "development_build": provenance["development_build"],
        }),
    ))
}

fn validate_mobile_aot_child_manifest(
    manifest: &Value,
    target: PackageTarget,
    expected_configuration: &Value,
) -> Result<(), String> {
    if manifest.get("schema").and_then(Value::as_str) != Some("stasis.mobile_aot_bundle.v2")
        || manifest.get("target").and_then(Value::as_str) != Some(target.as_str())
    {
        return Err("mobile AOT child returned an unexpected schema or target".to_string());
    }
    if manifest.get("project_configuration") != Some(expected_configuration) {
        return Err(
            "mobile AOT child project configuration differs from package provenance".to_string(),
        );
    }
    Ok(())
}

fn stage_mobile_network_library(
    staging_root: &Path,
    target: PackageTarget,
) -> Result<NativeNetworkArtifacts, String> {
    match target {
        PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64 => {
            stage_ios_network_library(staging_root, target)
        }
        PackageTarget::AndroidArm64 | PackageTarget::AndroidX86_64 => {
            stage_android_network_library(staging_root, target)
        }
        PackageTarget::Desktop | PackageTarget::Web => {
            Err("native network library requires a mobile target".to_string())
        }
    }
}

fn network_support_target(target: PackageTarget) -> Option<&'static str> {
    match target {
        PackageTarget::AndroidArm64 => Some("android-arm64"),
        PackageTarget::AndroidX86_64 => Some("android-x86_64"),
        PackageTarget::IosArm64 => Some("ios-arm64"),
        PackageTarget::IosSimulatorArm64 => Some("ios-simulator-arm64"),
        PackageTarget::Desktop if cfg!(windows) => Some("windows-x86_64"),
        PackageTarget::Desktop if cfg!(target_os = "macos") && cfg!(target_arch = "aarch64") => {
            Some("macos-arm64")
        }
        PackageTarget::Desktop if cfg!(target_os = "macos") => Some("macos-x86_64"),
        PackageTarget::Desktop if cfg!(target_arch = "aarch64") => Some("linux-arm64"),
        PackageTarget::Desktop => Some("linux-x86_64"),
        PackageTarget::Web => None,
    }
}

fn bundled_network_artifacts_for_executable(
    executable: &Path,
    target: PackageTarget,
) -> Result<Option<NativeNetworkArtifacts>, String> {
    let target_name = network_support_target(target)
        .ok_or_else(|| "native network library is unavailable for this target".to_string())?;
    let executable_dir = executable.parent().unwrap_or(Path::new("."));
    for support_root in [
        executable_dir.join("desktop/network"),
        executable_dir.join("../desktop/network"),
        executable_dir.join("mobile/network"),
        executable_dir.join("../mobile/network"),
    ] {
        let target_root = support_root.join(target_name);
        let (link_name, runtime_name) = match target {
            PackageTarget::Desktop if cfg!(windows) => {
                ("stasis_network.dll.lib", Some("stasis_network.dll"))
            }
            PackageTarget::Desktop if cfg!(target_os = "macos") => {
                ("libstasis_network.dylib", Some("libstasis_network.dylib"))
            }
            PackageTarget::Desktop => ("libstasis_network.so", Some("libstasis_network.so")),
            PackageTarget::AndroidArm64 | PackageTarget::AndroidX86_64 => {
                ("libstasis_network_v1.so", Some("libstasis_network_v1.so"))
            }
            PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64 => {
                ("libstasis_network.a", None)
            }
            PackageTarget::Web => unreachable!(),
        };
        let link_library = target_root.join(link_name);
        let runtime_library = runtime_name.map(|name| target_root.join(name));
        let header = support_root.join("include/stasis_network.h");
        if link_library.is_file()
            && runtime_library.as_ref().is_none_or(|path| path.is_file())
            && header.is_file()
        {
            return Ok(Some(NativeNetworkArtifacts {
                link_library,
                runtime_library,
                header,
                source: "prebuilt-release",
                build_duration_ms: 0,
            }));
        }
    }
    Ok(None)
}

fn stage_network_artifacts(
    staging_root: &Path,
    target: PackageTarget,
    artifacts: &NativeNetworkArtifacts,
    header: &Path,
) -> Result<NativeNetworkArtifacts, String> {
    let header_destination = match target {
        PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64 => {
            staging_root.join("ios/network")
        }
        PackageTarget::AndroidArm64 | PackageTarget::AndroidX86_64 => {
            staging_root.join("android/app/src/main/cpp/network")
        }
        PackageTarget::Desktop | PackageTarget::Web => {
            return Err("native network library requires a mobile target".to_string())
        }
    };
    fs::create_dir_all(header_destination.join("include"))
        .map_err(|error| format!("failed to create network staging: {error}"))?;
    let library_destination = match target {
        PackageTarget::AndroidArm64 | PackageTarget::AndroidX86_64 => {
            header_destination.join("libstasis_network_v1.so")
        }
        PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64 => {
            header_destination.join("libstasis_network.a")
        }
        PackageTarget::Desktop | PackageTarget::Web => unreachable!(),
    };
    if let Some(parent) = library_destination.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create network staging: {error}"))?;
    }
    let source_library = artifacts
        .runtime_library
        .as_deref()
        .unwrap_or(&artifacts.link_library);
    copy_file(source_library, &library_destination)?;
    copy_file(header, &header_destination.join("include/stasis_network.h"))?;
    Ok(artifacts.clone())
}

fn source_network_workspace() -> Option<PathBuf> {
    let source_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)?
        .to_path_buf();
    (source_root.join("Cargo.toml").is_file()
        && source_root
            .join("crates/stasis_network/Cargo.toml")
            .is_file())
    .then_some(source_root)
}

fn stage_android_network_library(
    staging_root: &Path,
    target: PackageTarget,
) -> Result<NativeNetworkArtifacts, String> {
    let executable = env::current_exe()
        .map_err(|error| format!("failed to locate stasis executable: {error}"))?;
    stage_android_network_library_from_executable(staging_root, target, &executable)
}

fn stage_android_network_library_from_executable(
    staging_root: &Path,
    target: PackageTarget,
    executable: &Path,
) -> Result<NativeNetworkArtifacts, String> {
    if let Some(artifacts) = bundled_network_artifacts_for_executable(executable, target)? {
        let header = artifacts.header.clone();
        return stage_network_artifacts(staging_root, target, &artifacts, &header);
    }
    let source_root = source_network_workspace().ok_or_else(|| {
        "installed toolchain is missing prebuilt mobile/network network libraries; reinstall the complete release archive"
            .to_string()
    })?;
    included_libraries::authenticate_source_workspace(&source_root, target.canonical())?;
    let build_started = Instant::now();
    let (rust_target, api_level) = match target {
        PackageTarget::AndroidArm64 => ("aarch64-linux-android", "aarch64-linux-android26"),
        PackageTarget::AndroidX86_64 => ("x86_64-linux-android", "x86_64-linux-android26"),
        _ => return Err("native network library requires an Android target".to_string()),
    };
    let cargo = env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let mut command = Command::new(cargo);
    command.current_dir(&source_root).args([
        "build",
        "-p",
        "stasis_network",
        "--target",
        rust_target,
        "--release",
    ]);
    let Some(clang) = android_ndk_clang("clang") else {
        return Err(
            "network-enabled Android packaging requires an installed Android NDK clang".to_string(),
        );
    };
    let mut rustflags = env::var("RUSTFLAGS").unwrap_or_default();
    if !rustflags.is_empty() {
        rustflags.push(' ');
    }
    rustflags.push_str(&format!(
        "-C link-arg=--target={api_level} -C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,-soname,libstasis_network_v1.so"
    ));
    let linker_key = format!(
        "CARGO_TARGET_{}_LINKER",
        rust_target.replace('-', "_").to_ascii_uppercase()
    );
    command
        .env(linker_key, &clang)
        .env(format!("CC_{rust_target}"), &clang)
        .env(format!("CXX_{rust_target}"), &clang)
        .env(
            format!("CFLAGS_{rust_target}"),
            format!("--target={api_level}"),
        )
        .env("RUSTFLAGS", rustflags);
    let output = command
        .output()
        .map_err(|error| format!("failed to build stasis_network for Android: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Android stasis_network build failed with exit code {}: stdout={} stderr={}",
            output.status.code().unwrap_or(1),
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let library = source_root.join(format!("target/{rust_target}/release/libstasis_network.so"));
    if !library.is_file() {
        return Err(format!(
            "Android stasis_network build did not produce {}",
            library.display()
        ));
    }
    let artifacts = NativeNetworkArtifacts {
        link_library: library.clone(),
        runtime_library: Some(library),
        header: source_root.join("crates/stasis_network/include/stasis_network.h"),
        source: "source-build",
        build_duration_ms: build_started
            .elapsed()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX),
    };
    let header = artifacts.header.clone();
    stage_network_artifacts(staging_root, target, &artifacts, &header)
}

fn stage_ios_network_library(
    staging_root: &Path,
    target: PackageTarget,
) -> Result<NativeNetworkArtifacts, String> {
    if !cfg!(target_os = "macos") {
        return Err(
            "network-enabled iOS packaging requires a macOS host with Xcode and the iOS Rust toolchain"
                .to_string(),
        );
    }
    if let Some(artifacts) = bundled_network_artifacts_for_executable(
        &env::current_exe()
            .map_err(|error| format!("failed to locate stasis executable: {error}"))?,
        target,
    )? {
        let header = artifacts.header.clone();
        return stage_network_artifacts(staging_root, target, &artifacts, &header);
    }
    let source_root = source_network_workspace().ok_or_else(|| {
        "installed toolchain is missing prebuilt mobile/network network libraries; reinstall the complete release archive"
            .to_string()
    })?;
    included_libraries::authenticate_source_workspace(&source_root, target.canonical())?;
    let build_started = Instant::now();
    let simulator = matches!(target, PackageTarget::IosSimulatorArm64);
    let rust_target = if simulator {
        "aarch64-apple-ios-sim"
    } else {
        "aarch64-apple-ios"
    };
    let sdk = if simulator {
        "iphonesimulator"
    } else {
        "iphoneos"
    };
    let xcrun = Command::new("xcrun")
        .args(["--sdk", sdk, "--find", "clang"])
        .output()
        .map_err(|error| {
            format!(
                "network-enabled iOS packaging requires Xcode's {sdk} clang (run xcrun --sdk {sdk} --find clang): {error}"
            )
        })?;
    if !xcrun.status.success() {
        return Err(format!(
            "network-enabled iOS packaging requires Xcode's {sdk} clang (xcrun failed): {}",
            String::from_utf8_lossy(&xcrun.stderr).trim()
        ));
    }
    let clang = String::from_utf8_lossy(&xcrun.stdout).trim().to_string();
    if clang.is_empty() {
        return Err(
            "network-enabled iOS packaging requires Xcode's selected iOS SDK clang (xcrun returned no path)"
                .to_string(),
        );
    }
    let cargo = env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let rust_target_env = rust_target.replace('-', "_");
    let mut command = Command::new(cargo);
    command
        .current_dir(&source_root)
        .args([
            "build",
            "-p",
            "stasis_network",
            "--target",
            rust_target,
            "--release",
        ])
        .env(
            format!(
                "CARGO_TARGET_{}_LINKER",
                rust_target_env.to_ascii_uppercase()
            ),
            &clang,
        )
        .env(format!("CC_{rust_target_env}"), &clang)
        .env(format!("CXX_{rust_target_env}"), &clang);
    let output = command
        .output()
        .map_err(|error| format!("failed to build stasis_network for iOS: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "iOS stasis_network build failed with exit code {}: stdout={} stderr={}",
            output.status.code().unwrap_or(1),
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let library = source_root.join(format!("target/{rust_target}/release/libstasis_network.a"));
    if !library.is_file() {
        return Err(format!(
            "iOS stasis_network build did not produce {}",
            library.display()
        ));
    }
    let artifacts = NativeNetworkArtifacts {
        link_library: library,
        runtime_library: None,
        header: source_root.join("crates/stasis_network/include/stasis_network.h"),
        source: "source-build",
        build_duration_ms: build_started
            .elapsed()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX),
    };
    let header = artifacts.header.clone();
    stage_network_artifacts(staging_root, target, &artifacts, &header)
}

fn stage_legacy_mobile_network_library(
    staging_root: &Path,
    target: PackageTarget,
) -> Result<NativeNetworkArtifacts, String> {
    let executable = env::current_exe()
        .map_err(|error| format!("failed to locate stasis executable: {error}"))?;
    stage_legacy_mobile_network_library_from_executable(staging_root, target, &executable)
}

fn stage_legacy_mobile_network_library_from_executable(
    staging_root: &Path,
    target: PackageTarget,
    executable: &Path,
) -> Result<NativeNetworkArtifacts, String> {
    match target {
        PackageTarget::AndroidArm64 | PackageTarget::AndroidX86_64 => {
            stage_android_network_library_from_executable(staging_root, target, executable)
        }
        PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64 => {
            stage_ios_network_library(staging_root, target)
        }
        PackageTarget::Desktop | PackageTarget::Web => {
            Err("native network library requires a mobile target".to_string())
        }
    }
}

fn android_ndk_clang(executable: &str) -> Option<PathBuf> {
    let sdk = env::var_os("ANDROID_NDK_HOME")
        .or_else(|| env::var_os("ANDROID_NDK_ROOT"))
        .map(PathBuf::from)
        .or_else(|| {
            let sdk = env::var_os("ANDROID_SDK_ROOT")
                .or_else(|| env::var_os("ANDROID_HOME"))
                .map(PathBuf::from)?;
            let mut versions = fs::read_dir(sdk.join("ndk"))
                .ok()?
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect::<Vec<_>>();
            versions.sort();
            versions.pop()
        })?;
    let directory = sdk.join("toolchains/llvm/prebuilt/windows-x86_64/bin");
    let exe_path = directory.join(format!("{executable}.exe"));
    if exe_path.is_file() {
        return Some(exe_path);
    }
    let path = directory.join(executable);
    if path.is_file() {
        return Some(path);
    }
    let cmd_path = directory.join(format!("{executable}.cmd"));
    cmd_path.is_file().then_some(cmd_path)
}

const ANDROID_LAUNCHER_DENSITIES: [&str; 5] = ["mdpi", "hdpi", "xhdpi", "xxhdpi", "xxxhdpi"];
const ANDROID_LAUNCHER_ADAPTIVE_XML: &str = "mipmap-anydpi-v26/ic_launcher.xml";
const DEFAULT_ANDROID_LAUNCHER_RESOURCE_DIRECTORY: &str = "branding/android/res";
const DEFAULT_ANDROID_LAUNCHER_FILES: &[(&str, &[u8])] = &[
    (
        "branding/icon.svg",
        include_bytes!("../templates/new-project/branding/icon.svg"),
    ),
    (
        "branding/android/res/drawable-xxxhdpi/stasis_icon_foreground.png",
        include_bytes!(
            "../templates/new-project/branding/android/res/drawable-xxxhdpi/stasis_icon_foreground.png"
        ),
    ),
    (
        "branding/android/res/mipmap-anydpi-v26/ic_launcher.xml",
        include_bytes!(
            "../templates/new-project/branding/android/res/mipmap-anydpi-v26/ic_launcher.xml"
        ),
    ),
    (
        "branding/android/res/mipmap-mdpi/ic_launcher.png",
        include_bytes!(
            "../templates/new-project/branding/android/res/mipmap-mdpi/ic_launcher.png"
        ),
    ),
    (
        "branding/android/res/mipmap-hdpi/ic_launcher.png",
        include_bytes!(
            "../templates/new-project/branding/android/res/mipmap-hdpi/ic_launcher.png"
        ),
    ),
    (
        "branding/android/res/mipmap-xhdpi/ic_launcher.png",
        include_bytes!(
            "../templates/new-project/branding/android/res/mipmap-xhdpi/ic_launcher.png"
        ),
    ),
    (
        "branding/android/res/mipmap-xxhdpi/ic_launcher.png",
        include_bytes!(
            "../templates/new-project/branding/android/res/mipmap-xxhdpi/ic_launcher.png"
        ),
    ),
    (
        "branding/android/res/mipmap-xxxhdpi/ic_launcher.png",
        include_bytes!(
            "../templates/new-project/branding/android/res/mipmap-xxxhdpi/ic_launcher.png"
        ),
    ),
];
#[cfg(test)]
const ANDROID_LAUNCHER_FOREGROUND_NAME: &str = "stasis_icon_foreground";

fn stage_android_launcher_resources(
    workspace: &Workspace,
    staging_root: &Path,
    development_build: bool,
) -> Result<Option<String>, String> {
    let configured = workspace
        .manifest
        .android
        .as_ref()
        .and_then(|android| android.launcher_resources.as_deref());
    let Some(relative) = configured else {
        if development_build {
            return Ok(None);
        }
        return Err(
            "release Android packaging requires android.launcher_resources with complete launcher icon resources"
                .to_string(),
        );
    };
    let relative_path = Path::new(relative);
    validate_relative_path("android.launcher_resources", relative_path)?;
    let workspace_root = workspace
        .root
        .canonicalize()
        .map_err(|error| format!("failed to resolve workspace root: {error}"))?;
    let source = workspace.root.join(relative_path);
    validate_android_resource_path_components(&workspace_root, relative_path)?;
    let source_root = source.canonicalize().map_err(|error| {
        format!(
            "failed to resolve android.launcher_resources {}: {error}",
            source.display()
        )
    })?;
    if !source_root.starts_with(&workspace_root) {
        return Err("android.launcher_resources resolves outside the workspace".to_string());
    }
    validate_android_resource_tree(&workspace_root, &source)?;

    for density in ANDROID_LAUNCHER_DENSITIES {
        validate_android_launcher_png(
            &workspace_root,
            &source.join(format!("mipmap-{density}/ic_launcher.png")),
        )?;
    }
    let adaptive_icon = source.join(ANDROID_LAUNCHER_ADAPTIVE_XML);
    let adaptive_xml = fs::read_to_string(&adaptive_icon).map_err(|error| {
        format!(
            "failed to read Android adaptive launcher icon {}: {error}",
            adaptive_icon.display()
        )
    })?;
    let foreground_name = android_adaptive_icon_foreground(&adaptive_xml).ok_or_else(|| {
        format!(
            "Android adaptive launcher icon must reference a drawable foreground resource: {}",
            adaptive_icon.display()
        )
    })?;
    validate_android_launcher_foreground(&workspace_root, &source, foreground_name)?;

    let destination = staging_root.join("android/app/src/main/res");
    copy_android_launcher_resource_tree(&workspace_root, &source, &destination)?;
    Ok(Some(relative.to_string()))
}

fn android_adaptive_icon_foreground(xml: &str) -> Option<&str> {
    let adaptive_start = xml.find("<adaptive-icon")?;
    let after_name = xml
        .as_bytes()
        .get(adaptive_start + "<adaptive-icon".len())?;
    if !matches!(after_name, b' ' | b'\t' | b'\r' | b'\n' | b'>')
        || !xml.contains("</adaptive-icon>")
        || !xml.contains("xmlns:android=\"http://schemas.android.com/apk/res/android\"")
    {
        return None;
    }
    let start = xml.find("<foreground")?;
    let end = xml[start..].find('>')? + start;
    let tag = &xml[start..end];
    let attribute = "android:drawable";
    let attribute_start = tag.find(attribute)? + attribute.len();
    let value = tag[attribute_start..]
        .trim_start()
        .strip_prefix('=')?
        .trim_start();
    let value = value.strip_prefix('"')?;
    let name = value.strip_prefix("@drawable/")?.split('"').next()?;
    let mut bytes = name.bytes();
    if !bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        || !bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return None;
    }
    Some(name)
}

fn validate_android_launcher_foreground(
    workspace_root: &Path,
    resource_root: &Path,
    name: &str,
) -> Result<(), String> {
    let mut directories = fs::read_dir(resource_root)
        .map_err(|error| {
            format!(
                "failed to read Android resources {}: {error}",
                resource_root.display()
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            format!(
                "failed to enumerate Android resources {}: {error}",
                resource_root.display()
            )
        })?;
    directories.sort_by_key(|entry| entry.file_name());
    let mut found = false;
    for directory in directories {
        let file_type = directory.file_type().map_err(|error| {
            format!("failed to inspect {}: {error}", directory.path().display())
        })?;
        let folder_name = directory.file_name().to_string_lossy().into_owned();
        if !file_type.is_dir()
            || !(folder_name == "drawable" || folder_name.starts_with("drawable-"))
        {
            continue;
        }
        for extension in ["png", "webp", "jpg", "jpeg", "xml"] {
            let path = directory.path().join(format!("{name}.{extension}"));
            if !path.exists() {
                continue;
            }
            let metadata = fs::symlink_metadata(&path).map_err(|error| {
                format!(
                    "failed to inspect launcher foreground {}: {error}",
                    path.display()
                )
            })?;
            if metadata.file_type().is_symlink()
                || metadata_is_reparse_point(&metadata)
                || !metadata.is_file()
            {
                return Err(format!(
                    "Android adaptive launcher foreground must be a regular resource file: {}",
                    path.display()
                ));
            }
            let resolved = path.canonicalize().map_err(|error| {
                format!(
                    "failed to resolve launcher foreground {}: {error}",
                    path.display()
                )
            })?;
            if !resolved.starts_with(workspace_root) {
                return Err(format!(
                    "Android adaptive launcher foreground resolves outside the workspace: {}",
                    path.display()
                ));
            }
            match extension {
                "png" => validate_android_launcher_png(workspace_root, &path)?,
                "webp" => {
                    let bytes = fs::read(&path).map_err(|error| {
                        format!(
                            "failed to read launcher foreground {}: {error}",
                            path.display()
                        )
                    })?;
                    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
                        return Err(format!(
                            "invalid Android launcher foreground image: {}",
                            path.display()
                        ));
                    }
                }
                "jpg" | "jpeg" => {
                    let bytes = fs::read(&path).map_err(|error| {
                        format!(
                            "failed to read launcher foreground {}: {error}",
                            path.display()
                        )
                    })?;
                    if bytes.len() < 3 || !bytes.starts_with(&[0xff, 0xd8, 0xff]) {
                        return Err(format!(
                            "invalid Android launcher foreground image: {}",
                            path.display()
                        ));
                    }
                }
                "xml" => {
                    let body = fs::read_to_string(&path).map_err(|error| {
                        format!(
                            "failed to read launcher foreground {}: {error}",
                            path.display()
                        )
                    })?;
                    if !body.trim_start().starts_with('<') || !body.contains('>') {
                        return Err(format!(
                            "invalid Android launcher foreground drawable XML: {}",
                            path.display()
                        ));
                    }
                }
                _ => unreachable!(),
            }
            found = true;
        }
    }
    if found {
        Ok(())
    } else {
        Err(format!(
            "Android adaptive launcher foreground @drawable/{name} is missing from drawable/ or drawable-* resources"
        ))
    }
}

fn validate_android_resource_path_components(
    workspace_root: &Path,
    relative: &Path,
) -> Result<(), String> {
    let mut current = workspace_root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(
                "android.launcher_resources must be a project-relative resource directory"
                    .to_string(),
            );
        };
        current.push(name);
        let metadata = fs::symlink_metadata(&current).map_err(|error| {
            format!(
                "failed to inspect android.launcher_resources path {}: {error}",
                current.display()
            )
        })?;
        if metadata.file_type().is_symlink() || metadata_is_reparse_point(&metadata) {
            return Err(format!(
                "android.launcher_resources cannot contain symlinks or reparse points: {}",
                current.display()
            ));
        }
        if !metadata.is_dir() {
            return Err(format!(
                "android.launcher_resources must name a directory: {}",
                current.display()
            ));
        }
    }
    Ok(())
}

fn validate_android_resource_tree(workspace_root: &Path, directory: &Path) -> Result<(), String> {
    let mut entries = fs::read_dir(directory)
        .map_err(|error| {
            format!(
                "failed to read Android resource directory {}: {error}",
                directory.display()
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            format!(
                "failed to enumerate Android resource directory {}: {error}",
                directory.display()
            )
        })?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            format!(
                "failed to inspect Android resource {}: {error}",
                path.display()
            )
        })?;
        if metadata.file_type().is_symlink() || metadata_is_reparse_point(&metadata) {
            return Err(format!(
                "Android launcher resources cannot contain symlinks or reparse points: {}",
                path.display()
            ));
        }
        let resolved = path.canonicalize().map_err(|error| {
            format!(
                "failed to resolve Android resource {}: {error}",
                path.display()
            )
        })?;
        if !resolved.starts_with(workspace_root) {
            return Err(format!(
                "Android launcher resource resolves outside the workspace: {}",
                path.display()
            ));
        }
        if metadata.is_dir() {
            validate_android_resource_tree(workspace_root, &path)?;
        } else if !metadata.is_file() {
            return Err(format!(
                "unsupported Android launcher resource: {}",
                path.display()
            ));
        }
    }
    Ok(())
}

fn validate_android_launcher_png(workspace_root: &Path, path: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        format!(
            "required Android launcher PNG is missing or invalid at {}: {error}",
            path.display()
        )
    })?;
    if metadata.file_type().is_symlink()
        || metadata_is_reparse_point(&metadata)
        || !metadata.is_file()
    {
        return Err(format!(
            "required Android launcher resource must be a regular PNG file: {}",
            path.display()
        ));
    }
    let resolved = path.canonicalize().map_err(|error| {
        format!(
            "failed to resolve Android launcher PNG {}: {error}",
            path.display()
        )
    })?;
    if !resolved.starts_with(workspace_root) {
        return Err(format!(
            "Android launcher PNG resolves outside the workspace: {}",
            path.display()
        ));
    }
    let bytes = fs::read(path).map_err(|error| {
        format!(
            "failed to read Android launcher PNG {}: {error}",
            path.display()
        )
    })?;
    if bytes.len() < 24
        || !bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || &bytes[12..16] != b"IHDR"
        || u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) == 0
        || u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]) == 0
    {
        return Err(format!(
            "required Android launcher resource is not a valid PNG file: {}",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn metadata_is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn metadata_is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

fn copy_android_launcher_resource_tree(
    workspace_root: &Path,
    source: &Path,
    destination: &Path,
) -> Result<(), String> {
    fs::create_dir_all(destination).map_err(|error| {
        format!(
            "failed to create Android resources {}: {error}",
            destination.display()
        )
    })?;
    let mut entries = fs::read_dir(source)
        .map_err(|error| {
            format!(
                "failed to read Android resource directory {}: {error}",
                source.display()
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            format!(
                "failed to enumerate Android resource directory {}: {error}",
                source.display()
            )
        })?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let from = entry.path();
        let to = destination.join(entry.file_name());
        let metadata = fs::symlink_metadata(&from).map_err(|error| {
            format!(
                "failed to inspect Android resource {}: {error}",
                from.display()
            )
        })?;
        if metadata.file_type().is_symlink() || metadata_is_reparse_point(&metadata) {
            return Err(format!(
                "Android launcher resources cannot contain symlinks or reparse points: {}",
                from.display()
            ));
        }
        let resolved = from.canonicalize().map_err(|error| {
            format!(
                "failed to resolve Android resource {}: {error}",
                from.display()
            )
        })?;
        if !resolved.starts_with(workspace_root) {
            return Err(format!(
                "Android launcher resource resolves outside the workspace: {}",
                from.display()
            ));
        }
        if metadata.is_dir() {
            copy_android_launcher_resource_tree(workspace_root, &from, &to)?;
        } else if metadata.is_file() {
            copy_file(&from, &to)?;
        } else {
            return Err(format!(
                "unsupported Android launcher resource: {}",
                from.display()
            ));
        }
    }
    Ok(())
}

// Inspect the emitted code rather than source imports. Unused graphics helpers
// must not raise the minimum Android device requirements for a 2D game.
fn android_requires_scene3d(aot_root: &Path) -> Result<bool, String> {
    use object::{Object, ObjectSymbol};
    for entry in fs::read_dir(aot_root).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("o") {
            continue;
        }
        let bytes = fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let file = object::File::parse(bytes.as_slice())
            .map_err(|e| format!("parse Android object {}: {e}", path.display()))?;
        if file
            .symbols()
            .any(|symbol| symbol.is_undefined() && symbol.name().ok() == Some("stasis_jit_scene3d"))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn assemble_mobile_shell(
    workspace: &Workspace,
    target: PackageTarget,
    aot_root: &Path,
    staging_root: &Path,
    provenance: &Value,
    web_guest_bundle: Option<&Path>,
    network_artifacts: Option<&NativeNetworkArtifacts>,
) -> Result<(), String> {
    let mobile_assets = bundled_mobile_assets_dir()?;
    let platform = match target {
        PackageTarget::AndroidArm64 | PackageTarget::AndroidX86_64 => "android",
        PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64 => "ios",
        PackageTarget::Desktop | PackageTarget::Web => {
            return Err("selected target is not a mobile package target".to_string())
        }
    };
    let common_destination = staging_root.join("common");
    let platform_destination = staging_root.join(platform);
    copy_required_dir(&mobile_assets.join("common"), &common_destination)?;
    copy_required_dir(&mobile_assets.join(platform), &platform_destination)?;
    let prebuilt_android_runtime = uses_prebuilt_android_runtime(target, provenance);
    let android_gles_version = if target.is_android() && android_requires_scene3d(aot_root)? {
        "0x00030000"
    } else {
        "0x00020000"
    };
    let (network_enabled, network_client_enabled) = workspace.network_roles()?;
    let android_runtime_variant = if network_enabled && network_client_enabled {
        "dual"
    } else if network_enabled {
        "host"
    } else if network_client_enabled {
        "client"
    } else {
        "offline"
    };
    let android_runtime_manifest = if prebuilt_android_runtime {
        let runtime = bundled_android_runtime_dir()?;
        let manifest = validate_android_runtime_kit(&runtime, provenance, android_runtime_variant)?;
        copy_required_dir(&runtime, &staging_root.join("android/runtime"))?;
        Some(manifest)
    } else {
        let runtime = bundled_mobile_runtime_dir()?;
        copy_mobile_runtime(&runtime, &staging_root.join("runtime"))?;
        None
    };
    write_json_file(&staging_root.join(PACKAGE_PROVENANCE_NAME), provenance)?;
    write_mobile_provenance_header(&common_destination, provenance)?;

    let asset_source = match target {
        PackageTarget::AndroidArm64 | PackageTarget::AndroidX86_64 => {
            aot_root.join("apk_assets/stasis_game")
        }
        PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64 => {
            aot_root.join("ios_assets/stasis_game")
        }
        PackageTarget::Desktop | PackageTarget::Web => unreachable!(),
    };
    let asset_destination = match target {
        PackageTarget::AndroidArm64 | PackageTarget::AndroidX86_64 => {
            staging_root.join("android/app/src/main/assets/stasis_game")
        }
        PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64 => {
            staging_root.join("ios/StasisMobile/stasis_game")
        }
        PackageTarget::Desktop | PackageTarget::Web => unreachable!(),
    };
    let android_manifest = if target.is_android() {
        workspace.manifest.android.as_ref()
    } else {
        None
    };
    let package_id = android_manifest
        .map(|manifest| manifest.application_id.clone())
        .unwrap_or_else(|| mobile_package_id(&workspace.manifest.name));
    let app_name = android_manifest
        .map(|manifest| manifest.label.as_str())
        .unwrap_or(workspace.manifest.name.as_str());
    let sprite_atlas_page_size =
        configured_sprite_atlas_page_size(workspace.manifest.graphics.as_ref())?.to_string();
    let shrink_unused_sprites = u8::from(configured_shrink_unused_sprites(
        workspace.manifest.graphics.as_ref(),
    ))
    .to_string();
    let android_launcher_resources = if target.is_android() {
        stage_android_launcher_resources(
            workspace,
            staging_root,
            provenance["development_build"].as_bool() == Some(true),
        )?
    } else {
        None
    };
    let android_icon_attributes = if android_launcher_resources.is_some() {
        "        android:icon=\"@mipmap/ic_launcher\"\n        android:roundIcon=\"@mipmap/ic_launcher\""
    } else {
        ""
    };
    let android_orientation = android_manifest
        .map(|manifest| manifest.orientation.as_str())
        .unwrap_or("sensorLandscape");
    let android_version_code = android_manifest
        .map(|manifest| manifest.version_code)
        .unwrap_or(1)
        .to_string();
    let android_version_name = android_manifest
        .map(|manifest| manifest.version_name.as_str())
        .unwrap_or("1.0");
    let jni_package = package_id.replace('.', "_");
    let native_network_enabled = network_enabled || network_client_enabled;
    let local_network_usage = if native_network_enabled
        && matches!(
            target,
            PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64
        ) {
        let discovery = if network_client_enabled {
            "    <key>NSBonjourServices</key><array><string>_stasis._tcp</string></array>\n"
        } else {
            ""
        };
        format!(
            "    <key>NSLocalNetworkUsageDescription</key><string>{app_name} uses your local network to play with nearby friends.</string>\n{discovery}"
        )
    } else {
        String::new()
    };
    let client_permission = if network_client_enabled && !network_enabled {
        format!(
            "    <permission android:name=\"{package_id}.permission.PROVISION_NETWORK_CLIENT\" android:protectionLevel=\"signature\" />"
        )
    } else {
        String::new()
    };
    let client_alias = if network_client_enabled && !network_enabled {
        format!(
            "        <activity-alias android:name=\".NetworkJoin\" android:targetActivity=\".MainActivity\" android:exported=\"true\" android:permission=\"{package_id}.permission.PROVISION_NETWORK_CLIENT\" />"
        )
    } else {
        String::new()
    };
    // A decoder is linked only when the packaged assets include its format.
    let image_decoder_list =
        crate::release_assets::required_image_decoders(std::slice::from_ref(&asset_source))?;
    let image_decoders = image_decoder_list.join(";");
    let replacements = [
        ("@STASIS_IMAGE_DECODERS@", image_decoders.as_str()),
        (
            "@STASIS_PERFORMANCE_HUD@",
            if provenance["development_build"].as_bool() == Some(true) {
                "true"
            } else {
                "false"
            },
        ),
        ("@STASIS_APP_NAME@", app_name),
        (
            "@STASIS_SPRITE_ATLAS_PAGE_SIZE@",
            sprite_atlas_page_size.as_str(),
        ),
        (
            "@STASIS_SHRINK_UNUSED_SPRITES@",
            shrink_unused_sprites.as_str(),
        ),
        ("@STASIS_ANDROID_ICON_ATTRIBUTES@", android_icon_attributes),
        ("@STASIS_PACKAGE_ID@", package_id.as_str()),
        ("@STASIS_JNI_PACKAGE@", jni_package.as_str()),
        ("@STASIS_ASSET_BASE@", "."),
        ("@STASIS_ANDROID_ORIENTATION@", android_orientation),
        (
            "@STASIS_ANDROID_VERSION_CODE@",
            android_version_code.as_str(),
        ),
        ("@STASIS_ANDROID_VERSION_NAME@", android_version_name),
        ("@STASIS_ANDROID_ABI@", target.android_abi().unwrap_or("")),
        (
            "@STASIS_ANDROID_RUNTIME_MODE@",
            if prebuilt_android_runtime {
                "prebuilt"
            } else {
                "source"
            },
        ),
        ("@STASIS_ANDROID_RUNTIME_VARIANT@", android_runtime_variant),
        ("@STASIS_ANDROID_GLES_VERSION@", android_gles_version),
        (
            "@STASIS_NETWORK_ENABLED@",
            if network_enabled { "1" } else { "0" },
        ),
        (
            "@STASIS_NETWORK_CLIENT_ENABLED@",
            if network_client_enabled { "1" } else { "0" },
        ),
        (
            "@STASIS_NETWORK_CLIENT_PERMISSION@",
            client_permission.as_str(),
        ),
        ("@STASIS_NETWORK_CLIENT_ALIAS@", client_alias.as_str()),
        (
            "@STASIS_NETWORK_PERMISSION@",
            if native_network_enabled {
                "    <uses-permission android:name=\"android.permission.INTERNET\" />\n"
            } else {
                ""
            },
        ),
        ("@STASIS_LOCAL_NETWORK_USAGE@", local_network_usage.as_str()),
    ];
    replace_shell_tokens(&common_destination, &replacements)?;
    replace_shell_tokens(&platform_destination, &replacements)?;
    copy_required_dir(&asset_source, &asset_destination)?;
    if image_decoder_list.contains(&"webp") {
        // libwebp is linked into the native library, so its license ships in the app assets.
        copy_file(
            &bundled_mobile_runtime_dir()?.join("LIBWEBP-LICENSE.txt"),
            &asset_destination.join("LIBWEBP-LICENSE.txt"),
        )?;
    }
    if let Some(bundle) = web_guest_bundle {
        copy_file(bundle, &asset_destination.join("network_guest.bundle"))?;
        let metadata = bundle.with_extension("bundle.json");
        if metadata.is_file() {
            copy_file(
                &metadata,
                &asset_destination.join("network_guest.bundle.json"),
            )?;
        }
    }
    write_json_file(&asset_destination.join(PACKAGE_PROVENANCE_NAME), provenance)?;
    fs::write(
        asset_destination.join("stasis_asset_base.marker"),
        b"stasis.mobile.asset_base.v1\n",
    )
    .map_err(|error| format!("failed to write packaged asset base marker: {error}"))?;
    if !asset_destination.join("assets/manifest.json").is_file() {
        return Err(format!(
            "mobile AOT bundle is missing asset manifest: {}",
            asset_destination.join("assets/manifest.json").display()
        ));
    }
    if matches!(
        target,
        PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64
    ) {
        write_ios_object_config(
            aot_root,
            &staging_root.join("ios/StasisMobile.xcconfig"),
            network_enabled,
            network_client_enabled,
            target,
        )?;
    }
    let network_library = if native_network_enabled {
        Some(match target {
            PackageTarget::AndroidArm64 | PackageTarget::AndroidX86_64 => {
                "android/app/src/main/cpp/network/libstasis_network_v1.so"
            }
            PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64 => {
                "ios/network/libstasis_network.a"
            }
            PackageTarget::Desktop | PackageTarget::Web => unreachable!(),
        })
    } else {
        None
    };
    let network_header = if native_network_enabled {
        Some(match target {
            PackageTarget::AndroidArm64 | PackageTarget::AndroidX86_64 => {
                "android/app/src/main/cpp/network/include/stasis_network.h"
            }
            PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64 => {
                "ios/network/include/stasis_network.h"
            }
            PackageTarget::Desktop | PackageTarget::Web => unreachable!(),
        })
    } else {
        None
    };
    let network_guest_bundle = if network_enabled {
        Some(match target {
            PackageTarget::AndroidArm64 | PackageTarget::AndroidX86_64 => {
                "android/app/src/main/assets/stasis_game/network_guest.bundle"
            }
            PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64 => {
                "ios/StasisMobile/stasis_game/network_guest.bundle"
            }
            PackageTarget::Desktop | PackageTarget::Web => unreachable!(),
        })
    } else {
        None
    };
    let network_artifact = workspace
        .manifest
        .uses_included_libraries()
        .then_some(network_library)
        .flatten()
        .map(|relative| -> Result<Value, String> {
            let path = staging_root.join(relative);
            let catalog_artifact = included_libraries::catalog_artifact(target.canonical())
                .expect("selected mobile target has a catalog artifact");
            Ok(json!({
                "id": "stasis.network",
                "path": relative,
                "kind": if target.is_android() { "elf-shared-object" } else { "apple-static-archive" },
                "load_policy": if target.is_android() { "normal-platform-dependency" } else { "static-link" },
                "sha256": sha256_file(&path)?,
                "size_bytes": fs::metadata(&path)
                    .map_err(|error| format!("failed to measure {}: {error}", path.display()))?
                    .len(),
                "source": network_artifacts
                    .expect("native network artifacts accompany the staged library")
                    .source,
                "build_duration_ms": network_artifacts
                    .expect("native network artifacts accompany the staged library")
                    .build_duration_ms,
                "catalog_release": catalog_artifact.catalog_release,
                "source_set_sha256": catalog_artifact.source_set_sha256,
                "toolchain_sha256": catalog_artifact.toolchain_sha256,
            }))
        })
        .transpose()?;
    let mut package_receipt = json!({
        "schema": "stasis.mobile_package.v2",
        "target": target.as_str(),
        "name": workspace.manifest.name,
        "app_name": app_name,
        "package_id": package_id,
        "android_orientation": android_orientation,
        "android_version_code": android_version_code,
        "android_version_name": android_version_name,
        "android_gles_version": target.is_android().then_some(android_gles_version),
        "aot_manifest": "aot/mobile_aot_bundle_manifest.json",
        "provenance": PACKAGE_PROVENANCE_NAME,
        "project_configuration": provenance["project_configuration"],
        "development_build": provenance["development_build"],
        "android_launcher_resources": android_launcher_resources,
        "assets": match target {
            PackageTarget::AndroidArm64 | PackageTarget::AndroidX86_64 => {
                "android/app/src/main/assets/stasis_game"
            }
            PackageTarget::IosArm64 | PackageTarget::IosSimulatorArm64 => {
                "ios/StasisMobile/stasis_game"
            }
            PackageTarget::Desktop | PackageTarget::Web => unreachable!(),
        },
        "network": network_enabled,
        "network_client": network_client_enabled,
        "network_library": network_library,
        "network_header": network_header,
        "network_guest_bundle": network_guest_bundle,
        "android_runtime": if target.is_android() {
            Some(json!({
                "mode": if prebuilt_android_runtime { "prebuilt" } else { "source" },
                "variant": android_runtime_variant,
                "manifest": android_runtime_manifest.as_ref().map(|_| "android/runtime/manifest.json"),
                "identity": android_runtime_manifest,
            }))
        } else {
            None
        },
    });
    if workspace.manifest.uses_included_libraries() {
        package_receipt["network_artifact"] = network_artifact.unwrap_or(Value::Null);
    }
    fs::write(
        staging_root.join("stasis_mobile_package.json"),
        serde_json::to_string_pretty(&package_receipt)
            .map_err(|error| format!("failed to encode mobile package manifest: {error}"))?
            + "\n",
    )
    .map_err(|error| format!("failed to write mobile package manifest: {error}"))?;
    Ok(())
}

fn mobile_package_id(project_name: &str) -> String {
    let mut component = "game".to_string();
    for byte in project_name.bytes() {
        if byte.is_ascii_alphanumeric() {
            component.push((byte as char).to_ascii_lowercase());
        } else {
            component.push_str(&format!("x{byte:02x}"));
        }
    }
    format!("com.stasislang.{component}")
}

fn copy_required_dir(source: &Path, destination: &Path) -> Result<(), String> {
    if !source.is_dir() {
        return Err(format!(
            "required directory is missing: {}",
            source.display()
        ));
    }
    copy_dir_if_exists(source, destination)
}

fn copy_mobile_runtime(source: &Path, destination: &Path) -> Result<(), String> {
    fs::create_dir_all(destination)
        .map_err(|error| format!("failed to create {}: {error}", destination.display()))?;
    for name in MOBILE_RUNTIME_FILES {
        copy_file(&source.join(name), &destination.join(name))?;
    }
    for name in MOBILE_RUNTIME_DIRS {
        copy_required_dir(&source.join(name), &destination.join(name))?;
    }
    Ok(())
}

fn validate_android_runtime_kit(
    root: &Path,
    provenance: &Value,
    variant: &str,
) -> Result<Value, String> {
    let manifest_path = root.join("manifest.json");
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path).map_err(|error| {
        format!(
            "failed to read prebuilt Android runtime manifest {}: {error}",
            manifest_path.display()
        )
    })?)
    .map_err(|error| format!("failed to parse prebuilt Android runtime manifest: {error}"))?;
    let expected_release = provenance["release_tag"]
        .as_str()
        .ok_or_else(|| "official package provenance is missing its release tag".to_string())?;
    let expected_commit = provenance["source_commit"]
        .as_str()
        .ok_or_else(|| "official package provenance is missing its source commit".to_string())?;
    if manifest["schema"] != "stasis.android_runtime.v1"
        || manifest["release_id"] != expected_release
        || manifest["source_commit"] != expected_commit
        || manifest["target"] != "android-arm64"
        || manifest["abi"] != "arm64-v8a"
        || manifest["android_api"] != 26
        || manifest["ndk_version"] != "27.0.12077973"
        || manifest["cmake_version"] != "3.22.1"
        || manifest["generator"] != "Ninja"
        || manifest["cxx_runtime"] != "c++_static"
        || manifest["runtime_abi_version"] != 2
        || manifest["graphics_abi_version"] != 4
        || manifest["dependencies"]["sdl3"] != "3.4.10"
        || manifest["dependencies"]["sdl3_image"] != "3.4.4"
        || manifest["compile_contract"]["build_type"] != "Release"
        || manifest["compile_contract"]["position_independent_code"] != true
        || manifest["compile_contract"]["runtime_variants"]
            != json!(["offline", "host", "client", "dual"])
        || manifest["compile_contract"]["system_libraries"]
            != json!([
                "m",
                "dl",
                "OpenSLES",
                "log",
                "android",
                "GLESv1_CM",
                "GLESv2"
            ])
    {
        return Err(
            "prebuilt Android runtime identity differs from the selected release, ABI, NDK, or pinned dependencies"
                .to_string(),
        );
    }
    let build_fingerprint = manifest["build_fingerprint"]
        .as_str()
        .filter(|value| stasis_dynload::is_verified_build_fingerprint(value))
        .ok_or_else(|| "prebuilt Android runtime has an invalid build fingerprint".to_string())?;
    let sources = manifest["source_hashes"]
        .as_object()
        .filter(|sources| {
            ["stasis_runtime", "sdl3", "sdl3_image"].iter().all(|name| {
                sources
                    .get(*name)
                    .and_then(Value::as_str)
                    .is_some_and(|digest| {
                        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
            })
        })
        .ok_or_else(|| "prebuilt Android runtime source hashes are malformed".to_string())?;
    let runtime_library = manifest["runtime_variants"][variant]
        .as_str()
        .ok_or_else(|| format!("prebuilt Android runtime is missing the {variant} variant"))?;
    let expected_files = manifest["files"]
        .as_object()
        .filter(|files| !files.is_empty())
        .ok_or_else(|| "prebuilt Android runtime file manifest is missing".to_string())?;
    let actual_files = content_hashes(root, "android-runtime")?;
    if actual_files.len() != expected_files.len() + 1 {
        return Err("prebuilt Android runtime file set differs from its manifest".to_string());
    }
    for (relative, expected) in expected_files {
        let selected = provenance_relative_path(root, relative)?;
        let expected = expected.as_str().ok_or_else(|| {
            format!("prebuilt Android runtime has an invalid hash for {relative}")
        })?;
        let actual = sha256_file(&selected)?;
        if actual != expected {
            return Err(format!(
                "prebuilt Android runtime hash mismatch for {relative}: expected {expected}, found {actual}"
            ));
        }
    }
    if !expected_files.contains_key(runtime_library) {
        return Err(format!(
            "prebuilt Android runtime variant {variant} is not authenticated by its file manifest"
        ));
    }
    Ok(json!({
        "schema": "stasis.android_runtime.v1",
        "release_id": expected_release,
        "source_commit": expected_commit,
        "build_fingerprint": build_fingerprint,
        "abi": "arm64-v8a",
        "android_api": 26,
        "ndk_version": "27.0.12077973",
        "cmake_version": "3.22.1",
        "generator": "Ninja",
        "cxx_runtime": "c++_static",
        "runtime_abi_version": 2,
        "graphics_abi_version": 4,
        "variant": variant,
        "runtime_library": runtime_library,
        "source_hashes": sources,
        "compile_contract": manifest["compile_contract"].clone(),
    }))
}

fn uses_prebuilt_android_runtime(target: PackageTarget, provenance: &Value) -> bool {
    matches!(target, PackageTarget::AndroidArm64)
        && provenance["development_build"].as_bool() == Some(false)
        && provenance["release_tag"].as_str().is_some()
}

fn write_json_file(path: &Path, value: &Value) -> Result<(), String> {
    let mut body = serde_json::to_string_pretty(value)
        .map_err(|error| format!("failed to encode {}: {error}", path.display()))?;
    body.push('\n');
    fs::write(path, body).map_err(|error| format!("failed to write {}: {error}", path.display()))
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|error| {
        format!(
            "failed to read provenance input {}: {error}",
            path.display()
        )
    })?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|error| format!("failed to hash {}: {error}", path.display()))?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn provenance_relative_path(root: &Path, value: &str) -> Result<PathBuf, String> {
    let relative = Path::new(value);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(format!("release provenance contains unsafe path: {value}"));
    }
    Ok(root.join(relative))
}

fn content_hashes(root: &Path, prefix: &str) -> Result<serde_json::Map<String, Value>, String> {
    fn visit(
        root: &Path,
        directory: &Path,
        prefix: &str,
        output: &mut serde_json::Map<String, Value>,
    ) -> Result<(), String> {
        let mut entries = fs::read_dir(directory)
            .map_err(|error| format!("failed to read {}: {error}", directory.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("failed to enumerate {}: {error}", directory.display()))?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let kind = entry.file_type().map_err(|error| {
                format!("failed to inspect {}: {error}", entry.path().display())
            })?;
            if kind.is_symlink() {
                return Err(format!(
                    "provenance input cannot contain a symlink: {}",
                    entry.path().display()
                ));
            }
            if kind.is_dir() {
                visit(root, &entry.path(), prefix, output)?;
            } else if kind.is_file() {
                let path = entry.path();
                let relative = path
                    .strip_prefix(root)
                    .map_err(|_| format!("provenance path escaped root: {}", path.display()))?;
                let key = format!("{prefix}/{}", relative.to_string_lossy().replace('\\', "/"));
                output.insert(key, Value::String(sha256_file(&path)?));
            }
        }
        Ok(())
    }

    let mut output = serde_json::Map::new();
    visit(root, root, prefix, &mut output)?;
    Ok(output)
}

fn release_provenance_path() -> Result<Option<PathBuf>, String> {
    let executable = env::current_exe()
        .map_err(|error| format!("failed to locate stasis executable: {error}"))?;
    let directory = executable.parent().unwrap_or(Path::new("."));
    Ok([
        directory.join(RELEASE_PROVENANCE_NAME),
        directory.join("..").join(RELEASE_PROVENANCE_NAME),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file()))
}

fn provenance_string_field<'a>(value: &'a Value, field: &str) -> Result<&'a str, String> {
    value[field]
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| format!("release provenance is missing {field}"))
}

fn read_release_provenance(path: &Path) -> Result<Value, String> {
    let bytes = fs::read(path).map_err(|error| {
        format!(
            "failed to read release provenance {}: {error}",
            path.display()
        )
    })?;
    serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "failed to parse release provenance {}: {error}",
            path.display()
        )
    })
}

fn verify_release_compiler(value: &Value, path: &Path) -> Result<(), String> {
    let root = path.parent().unwrap_or(Path::new("."));
    let compiler = &value["compiler"];
    let compiler_path = provenance_relative_path(root, provenance_string_field(compiler, "path")?)?;
    let expected_compiler = provenance_string_field(compiler, "sha256")?;
    let actual_compiler = sha256_file(&compiler_path)?;
    let running_compiler = sha256_file(
        &env::current_exe()
            .map_err(|error| format!("failed to locate stasis executable: {error}"))?,
    )?;
    if actual_compiler != expected_compiler || running_compiler != expected_compiler {
        return Err(format!(
            "release compiler hash mismatch for {}: expected {expected_compiler}, packaged {actual_compiler}, running {running_compiler}",
            compiler_path.display()
        ));
    }
    Ok(())
}

fn verify_desktop_network_artifact_hashes(value: &Value, root: &Path) -> Result<(), String> {
    let Some(artifacts) = value.get("desktop_network_artifacts") else {
        return Ok(());
    };
    let artifacts = artifacts.as_object().ok_or_else(|| {
        "release provenance desktop_network_artifacts must be an object".to_string()
    })?;
    if artifacts.is_empty() {
        return Ok(());
    }
    let expected_keys = DESKTOP_NETWORK_ARTIFACTS
        .iter()
        .map(|path| path.to_string())
        .collect::<BTreeSet<_>>();
    let actual_keys = artifacts.keys().cloned().collect::<BTreeSet<_>>();
    if actual_keys != expected_keys {
        return Err(format!(
            "release provenance desktop network artifact set mismatch: expected {expected_keys:?}, found {actual_keys:?}"
        ));
    }
    for relative in DESKTOP_NETWORK_ARTIFACTS {
        let expected = artifacts[*relative].as_str().ok_or_else(|| {
            format!("release provenance has an invalid desktop network hash for {relative}")
        })?;
        let actual = sha256_file(&provenance_relative_path(root, relative)?)?;
        if actual != expected {
            return Err(format!(
                "release desktop network artifact hash mismatch for {relative}: expected {expected}, found {actual}"
            ));
        }
    }
    Ok(())
}

fn verify_mobile_network_artifact_hashes(value: &Value, root: &Path) -> Result<(), String> {
    let Some(artifacts) = value.get("mobile_network_artifacts") else {
        return Ok(());
    };
    let artifacts = artifacts.as_object().ok_or_else(|| {
        "release provenance mobile_network_artifacts must be an object".to_string()
    })?;
    if artifacts.is_empty() {
        return Ok(());
    }
    let required = MOBILE_NETWORK_REQUIRED_ARTIFACTS
        .iter()
        .copied()
        .collect::<BTreeSet<_>>();
    let allowed = MOBILE_NETWORK_REQUIRED_ARTIFACTS
        .iter()
        .chain(MOBILE_NETWORK_OPTIONAL_ARTIFACTS)
        .copied()
        .collect::<BTreeSet<_>>();
    let actual = artifacts
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    if !required.is_subset(&actual) || !actual.is_subset(&allowed) {
        return Err(format!(
            "release provenance mobile network artifact set mismatch: required {required:?}, found {actual:?}"
        ));
    }
    for (relative, expected) in artifacts {
        let expected = expected.as_str().ok_or_else(|| {
            format!("release provenance has an invalid mobile network hash for {relative}")
        })?;
        let actual = sha256_file(&provenance_relative_path(root, relative)?)?;
        if actual != expected {
            return Err(format!(
                "release mobile network artifact hash mismatch for {relative}: expected {expected}, found {actual}"
            ));
        }
    }
    Ok(())
}

fn verify_release_provenance(path: &Path) -> Result<Value, String> {
    let value = read_release_provenance(path)?;
    let command_buffer = &value["command_buffer"];
    let command_buffer_version = command_buffer["version"].as_i64();
    let current_command_buffer = command_buffer_version == Some(GFX_CMD_VERSION);
    if value["schema"] != "stasis.release_provenance.v1"
        || value["development_build"] != false
        || value["dirty_state"] != false
        || command_buffer["name"] != GFX_CMD_NAME
        || !current_command_buffer
    {
        return Err(
            "release provenance is not a clean official gfx_cmd schema 7 build".to_string(),
        );
    }
    let release_tag = provenance_string_field(&value, "release_tag")?;
    let source_commit = provenance_string_field(&value, "source_commit")?;
    if !(release_tag.starts_with("v") || release_tag.starts_with("nightly-"))
        || source_commit.len() != 40
        || !source_commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("release provenance has an invalid release tag or source commit".to_string());
    }
    if value["dependencies"]
        .as_object()
        .is_none_or(|items| items.is_empty())
        || value["backends"].as_array().is_none_or(Vec::is_empty)
        || value["features"].as_array().is_none_or(Vec::is_empty)
    {
        return Err(
            "release provenance is missing dependencies, backends, or features".to_string(),
        );
    }
    let dependencies = &value["dependencies"];
    if dependencies["cargo_packages"]
        .as_array()
        .is_none_or(Vec::is_empty)
        || dependencies["sdl3"] != "3.4.10-static"
        || dependencies["sdl3_image"] != "3.4.4-static"
    {
        return Err(
            "release provenance must use SDL3 3.4.10-static and SDL3_image 3.4.4-static"
                .to_string(),
        );
    }
    let root = path.parent().unwrap_or(Path::new("."));
    verify_release_compiler(&value, path)?;
    let sources = value["runtime_sources"]
        .as_object()
        .ok_or_else(|| "release provenance is missing runtime_sources".to_string())?;
    for name in MOBILE_RUNTIME_FILES {
        let key = format!("runtime/{name}");
        let expected = sources
            .get(&key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("release provenance is missing runtime hash {key}"))?;
        let source = provenance_relative_path(root, &key)?;
        let actual = sha256_file(&source)?;
        if actual != expected {
            return Err(format!(
                "release runtime hash mismatch for {key}: expected {expected}, found {actual}"
            ));
        }
    }
    for name in MOBILE_RUNTIME_DIRS {
        let prefix = format!("runtime/{name}");
        let actual = content_hashes(&root.join("runtime").join(name), &prefix)?;
        let expected = sources
            .iter()
            .filter(|(key, _)| key.starts_with(&format!("{prefix}/")))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect::<serde_json::Map<String, Value>>();
        if actual != expected {
            return Err(format!(
                "release runtime directory hash mismatch for {prefix}"
            ));
        }
    }
    let expected_shells = value["mobile_shell_sources"]
        .as_object()
        .ok_or_else(|| "release provenance is missing mobile_shell_sources".to_string())?;
    let shell_root = root.join("mobile/shells");
    let actual_shells = content_hashes(&shell_root, "mobile/shells")?;
    if &actual_shells != expected_shells {
        return Err(
            "release mobile shell source hashes do not match the installed templates".to_string(),
        );
    }
    let expected_android_runtime = value["android_runtime_artifacts"]
        .as_object()
        .filter(|artifacts| !artifacts.is_empty())
        .ok_or_else(|| {
            "release provenance is missing prebuilt Android runtime artifacts".to_string()
        })?;
    let android_runtime_root = root.join("mobile/android-runtime/arm64-v8a");
    let actual_android_runtime =
        content_hashes(&android_runtime_root, "mobile/android-runtime/arm64-v8a")?;
    if &actual_android_runtime != expected_android_runtime {
        return Err(
            "release prebuilt Android runtime hashes do not match the installed artifact"
                .to_string(),
        );
    }
    verify_desktop_network_artifact_hashes(&value, root)?;
    verify_mobile_network_artifact_hashes(&value, root)?;
    Ok(value)
}

fn authenticate_bundled_desktop_network_artifacts(
    library: &Path,
    runtime_library: Option<&Path>,
    header: &Path,
    development_build: bool,
) -> Result<(), String> {
    let provenance_path = release_provenance_path()?.ok_or_else(|| {
        "prebuilt desktop network artifacts require release provenance".to_string()
    })?;
    authenticate_bundled_desktop_network_artifacts_with_provenance(
        library,
        runtime_library,
        header,
        &provenance_path,
        development_build,
    )
}

fn authenticate_bundled_desktop_network_artifacts_with_provenance(
    library: &Path,
    runtime_library: Option<&Path>,
    header: &Path,
    provenance_path: &Path,
    development_build: bool,
) -> Result<(), String> {
    let provenance = if development_build {
        let provenance = read_release_provenance(provenance_path)?;
        if provenance["development_build"] == false {
            verify_release_provenance(provenance_path)?
        } else {
            if provenance["schema"] != "stasis.release_provenance.v1"
                || provenance["development_build"] != true
                || provenance["dirty_state"] != true
            {
                return Err(
                    "development package requires valid development release provenance".to_string(),
                );
            }
            verify_release_compiler(&provenance, provenance_path)?;
            verify_desktop_network_artifact_hashes(
                &provenance,
                provenance_path.parent().unwrap_or(Path::new(".")),
            )?;
            provenance
        }
    } else {
        verify_release_provenance(provenance_path)?
    };
    let artifacts = provenance["desktop_network_artifacts"]
        .as_object()
        .filter(|artifacts| !artifacts.is_empty())
        .ok_or_else(|| {
            "release provenance does not authenticate prebuilt desktop network artifacts"
                .to_string()
        })?;
    let root = provenance_path.parent().unwrap_or(Path::new("."));
    let mut selected_artifacts = vec![(library, DESKTOP_NETWORK_ARTIFACTS[0])];
    if let Some(runtime_library) = runtime_library {
        selected_artifacts.push((runtime_library, DESKTOP_NETWORK_ARTIFACTS[1]));
    }
    selected_artifacts.push((
        header,
        *DESKTOP_NETWORK_ARTIFACTS
            .last()
            .expect("desktop network artifact header"),
    ));
    for (selected, relative) in selected_artifacts {
        if !artifacts.contains_key(relative) {
            return Err(format!(
                "release provenance does not authenticate desktop network artifact {relative}"
            ));
        }
        let expected =
            fs::canonicalize(provenance_relative_path(root, relative)?).map_err(|error| {
                format!("failed to resolve authenticated artifact {relative}: {error}")
            })?;
        let selected = fs::canonicalize(selected).map_err(|error| {
            format!(
                "failed to resolve selected desktop network artifact {}: {error}",
                selected.display()
            )
        })?;
        if selected != expected {
            return Err(format!(
                "selected desktop network artifact {} is not the provenance-authenticated {relative}",
                selected.display()
            ));
        }
    }
    Ok(())
}

fn git_text(args: &[&str]) -> Option<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn local_provenance(development_build: bool) -> Result<Value, String> {
    let executable = env::current_exe()
        .map_err(|error| format!("failed to locate stasis executable: {error}"))?;
    let runtime = bundled_mobile_runtime_dir()?;
    let mobile_shells = bundled_mobile_assets_dir()?;
    let mut sources = serde_json::Map::new();
    for name in MOBILE_RUNTIME_FILES {
        sources.insert(
            format!("runtime/{name}"),
            Value::String(sha256_file(&runtime.join(name))?),
        );
    }
    for name in MOBILE_RUNTIME_DIRS {
        sources.extend(content_hashes(
            &runtime.join(name),
            &format!("runtime/{name}"),
        )?);
    }
    let dirty_state = development_build
        || git_text(&["status", "--porcelain", "--untracked-files=no"])
            .map_or(true, |status| !status.is_empty());
    let build_class = if development_build {
        "development"
    } else {
        "local_release"
    };
    Ok(json!({
        "schema": "stasis.release_provenance.v1",
        "build_class": build_class,
        "release_tag": Value::Null,
        "source_commit": git_text(&["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".to_string()),
        "dirty_state": dirty_state,
        "development_build": development_build,
        "compiler": {
            "path": executable.file_name().unwrap_or_default().to_string_lossy(),
            "sha256": sha256_file(&executable)?,
        },
        "runtime_sources": sources,
        "mobile_shell_sources": content_hashes(&mobile_shells, "mobile/shells")?,
        "desktop_network_artifacts": {},
        "command_buffer": {"name": GFX_CMD_NAME, "version": GFX_CMD_VERSION},
        "backends": ["sdl3"],
        "features": ["aot", "jit", "mobile-aot", "shared-renderer"],
        "dependencies": {
            "stasis": env!("CARGO_PKG_VERSION"),
            "toolchain": build_class,
            "sdl3": "3.4.10-static",
            "sdl3_image": "3.4.4-static",
        },
    }))
}

fn resolve_package_provenance(development_build: bool) -> Result<Value, String> {
    if development_build {
        local_provenance(true)
    } else if let Some(path) = release_provenance_path()? {
        verify_release_provenance(&path)
    } else {
        local_provenance(false)
    }
}

fn c_string(value: &str) -> Result<String, String> {
    serde_json::to_string(value)
        .map_err(|error| format!("failed to quote provenance text: {error}"))
}

fn write_mobile_provenance_header(destination: &Path, provenance: &Value) -> Result<(), String> {
    let tag = provenance["release_tag"].as_str().unwrap_or("development");
    let commit = provenance["source_commit"].as_str().unwrap_or("unknown");
    let label = if provenance["development_build"].as_bool() == Some(true) {
        "non-release development build"
    } else if provenance["build_class"] == "local_release" {
        "local release"
    } else {
        "official release"
    };
    let body = format!(
        "#ifndef STASIS_PACKAGE_PROVENANCE_H\n#define STASIS_PACKAGE_PROVENANCE_H\n#define STASIS_PACKAGE_RELEASE_TAG {}\n#define STASIS_PACKAGE_SOURCE_COMMIT {}\n#define STASIS_PACKAGE_BUILD_LABEL {}\n#endif\n",
        c_string(tag)?,
        c_string(commit)?,
        c_string(label)?,
    );
    fs::write(destination.join("stasis_package_provenance.h"), body)
        .map_err(|error| format!("failed to write mobile provenance header: {error}"))
}

fn replace_shell_tokens(root: &Path, replacements: &[(&str, &str)]) -> Result<(), String> {
    for entry in
        fs::read_dir(root).map_err(|error| format!("failed to read {}: {error}", root.display()))?
    {
        let path = entry
            .map_err(|error| format!("failed to read {} entry: {error}", root.display()))?
            .path();
        if path.is_dir() {
            replace_shell_tokens(&path, replacements)?;
            continue;
        }
        let Ok(mut source) = fs::read_to_string(&path) else {
            continue;
        };
        let original = source.clone();
        for (token, value) in replacements {
            source = source.replace(token, value);
        }
        if source != original {
            fs::write(&path, source)
                .map_err(|error| format!("failed to update {}: {error}", path.display()))?;
        }
    }
    Ok(())
}

fn write_ios_object_config(
    aot_root: &Path,
    output: &Path,
    network_enabled: bool,
    network_client_enabled: bool,
    target: PackageTarget,
) -> Result<(), String> {
    let mut objects = Vec::new();
    for entry in fs::read_dir(aot_root)
        .map_err(|error| format!("failed to read {}: {error}", aot_root.display()))?
    {
        let path = entry
            .map_err(|error| format!("failed to read {} entry: {error}", aot_root.display()))?
            .path();
        if path.extension().and_then(|value| value.to_str()) == Some("o") {
            objects.push(path);
        }
    }
    objects.sort();
    if objects.is_empty() {
        return Err("mobile AOT bundle did not emit any object files".to_string());
    }
    let object_flags = objects
        .iter()
        .map(|path| {
            format!(
                "$(PROJECT_DIR)/../aot/{}",
                path.file_name().unwrap_or_default().to_string_lossy()
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    let network_flags = match (network_enabled, network_client_enabled) {
        (true, true) => {
            " STASIS_NETWORK_ENABLED=1 STASIS_NETWORK_CLIENT_ENABLED=1 STASIS_MOBILE_LAN_CHOOSER=1"
        }
        (true, false) => " STASIS_NETWORK_ENABLED=1",
        (false, true) => " STASIS_NETWORK_CLIENT_ENABLED=1 STASIS_MOBILE_LAN_CHOOSER=1",
        (false, false) => "",
    };
    let network_headers = if network_enabled || network_client_enabled {
        " $(PROJECT_DIR)/network/include"
    } else {
        ""
    };
    let network_library = if network_enabled || network_client_enabled {
        " $(PROJECT_DIR)/network/libstasis_network.a"
    } else {
        ""
    };
    let (sdl_platform, sdk_root, supported_platforms) = match target {
        PackageTarget::IosArm64 => ("ios-arm64", "iphoneos", "iphoneos"),
        PackageTarget::IosSimulatorArm64 => (
            "ios-arm64_x86_64-simulator",
            "iphonesimulator",
            "iphonesimulator",
        ),
        PackageTarget::Desktop
        | PackageTarget::Web
        | PackageTarget::AndroidArm64
        | PackageTarget::AndroidX86_64 => {
            return Err("iOS object config requires an iOS target".to_string())
        }
    };
    fs::write(
        output,
        format!(
            "STASIS_SDL_PLATFORM = {sdl_platform}\nSDKROOT = {sdk_root}\nSUPPORTED_PLATFORMS = {supported_platforms}\nGCC_PREPROCESSOR_DEFINITIONS = $(inherited){network_flags}\nFRAMEWORK_SEARCH_PATHS = $(inherited) $(STASIS_SDL_FRAMEWORKS)/SDL3.xcframework/$(STASIS_SDL_PLATFORM) $(STASIS_SDL_FRAMEWORKS)/SDL3_image.xcframework/$(STASIS_SDL_PLATFORM)\nHEADER_SEARCH_PATHS = $(inherited) $(PROJECT_DIR)/../aot $(PROJECT_DIR)/../runtime $(STASIS_SDL_FRAMEWORKS)/SDL3.xcframework/$(STASIS_SDL_PLATFORM)/SDL3.framework/Headers $(STASIS_SDL_FRAMEWORKS)/SDL3_image.xcframework/$(STASIS_SDL_PLATFORM)/SDL3_image.framework/Headers{network_headers}\nLD_RUNPATH_SEARCH_PATHS = $(inherited) @executable_path/Frameworks\nOTHER_LDFLAGS = $(inherited) -framework UIKit -framework SDL3 -framework SDL3_image{network_library} {object_flags}\n",
            sdl_platform = sdl_platform,
            sdk_root = sdk_root,
            supported_platforms = supported_platforms,
            network_flags = network_flags,
            network_headers = network_headers,
            network_library = network_library,
            object_flags = object_flags,
        ),
    )
    .map_err(|error| format!("failed to write {}: {error}", output.display()))
}

impl SymbolSelectorArgs {
    fn selector(&self) -> WorkshopSymbolSelector {
        WorkshopSymbolSelector {
            symbol_id: None,
            name: self.name.clone(),
            kind: self.kind.map(Into::into),
            file: self.file.clone(),
            owner: self.owner.clone(),
            signature: self.signature.clone(),
        }
    }
}

impl RequiredSymbolTargetArgs {
    fn selector(&self) -> WorkshopSymbolSelector {
        WorkshopSymbolSelector {
            symbol_id: None,
            name: self.name.clone(),
            kind: Some(self.kind.into()),
            file: Some(self.file.clone()),
            owner: self.owner.clone(),
            signature: self.signature.clone(),
        }
    }
}

fn symbol_workspace(
    workspace: &Workspace,
    command: SymbolCommand,
) -> Result<CommandResult, String> {
    let files =
        load_workshop_edit_workspace(&workspace.root, Path::new(&workspace.manifest.entry))?;
    let editable_files = files
        .iter()
        .filter(|file| is_editable_workshop_path(&file.path))
        .cloned()
        .collect::<Vec<_>>();
    let query_files = &files;
    match command {
        SymbolCommand::List {
            query,
            kind,
            file: requested_files,
            owner,
            page,
            limit,
        } => {
            let limit = limit.clamp(1, 200);
            let mut items = workshop_source_items(query_files)?;
            if requested_files.len() > 16 {
                return Err("symbol list accepts at most 16 --file values".to_string());
            }
            let default_scope = requested_files.is_empty();
            let mut scope_files = if default_scope {
                vec![normalize_symbol_file(&workspace.manifest.entry)]
            } else {
                requested_files
                    .iter()
                    .map(|file| normalize_symbol_file(file))
                    .collect::<Vec<_>>()
            };
            if default_scope {
                scope_files.extend(workshop_direct_import_files(
                    &files,
                    Path::new(&workspace.manifest.entry),
                )?);
            }
            let available_files = items
                .iter()
                .map(|item| normalize_symbol_file(&item.file))
                .collect::<BTreeSet<_>>();
            for file in &scope_files {
                if !available_files.contains(file) {
                    return Err(format!("symbol list file is not in the project: {file}"));
                }
            }
            let scope_files = scope_files.into_iter().collect::<BTreeSet<_>>();
            let imports = scope_files
                .iter()
                .map(|file| {
                    Ok((
                        file.clone(),
                        workshop_direct_import_files(&files, Path::new(file))?,
                    ))
                })
                .collect::<Result<BTreeMap<_, _>, String>>()?;
            items.retain(|item| {
                item.exposure.is_public()
                    && item.kind != WorkshopSourceItemKind::Imports
                    && !(item.kind == WorkshopSourceItemKind::Globals
                        && item.source.trim().is_empty())
                    && query.as_deref().is_none_or(|query| {
                        let query = query.to_ascii_lowercase();
                        item.name.to_ascii_lowercase().contains(&query)
                            || item.signature.to_ascii_lowercase().contains(&query)
                    })
                    && kind.is_none_or(|kind| item.kind == kind.into())
                    && scope_files.contains(&normalize_symbol_file(&item.file))
                    && owner
                        .as_deref()
                        .is_none_or(|owner| item.owner.as_deref() == Some(owner))
            });
            let total = items.len();
            let items = items
                .into_iter()
                .skip(page.saturating_mul(limit))
                .take(limit)
                .collect::<Vec<_>>();
            let human = items
                .iter()
                .map(|item| {
                    format!(
                        "{:?}\t{}\t{}\t{}",
                        item.kind,
                        item.file,
                        item.owner.as_deref().unwrap_or(""),
                        item.name
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            let metadata = items
                .into_iter()
                .map(|item| {
                    let mut value = json!({
                        "symbol_id": item.symbol_id,
                        "kind": item.kind,
                        "name": item.name,
                        "file": item.file,
                        "signature": item.signature,
                        "source_spans": item.source_spans,
                        "generic_parameters": item.generic_parameters,
                    });
                    if let Some(owner) = item.owner {
                        value["owner"] = Value::String(owner);
                    }
                    value
                })
                .collect::<Vec<_>>();
            Ok(CommandResult::success(
                human,
                json!({"schema_version": 1, "files": scope_files, "imports": imports, "page": page, "limit": limit, "total": total, "items": metadata}),
            ))
        }
        SymbolCommand::Find(args) => {
            let items = find_workshop_symbols(query_files, &args.selector())?;
            let metadata = items
                .iter()
                .map(|item| {
                    json!({
                        "kind": item.kind,
                        "name": item.name,
                        "owner": item.owner,
                        "file": item.file,
                        "signature": item.signature,
                        "source_hash": item.source_hash,
                    })
                })
                .collect::<Vec<_>>();
            Ok(CommandResult::success(
                format!("found {} item(s)", metadata.len()),
                json!({"schema_version": 1, "matches": metadata}),
            ))
        }
        SymbolCommand::Read(args) => {
            let selector = args.selector();
            let mut items = find_workshop_symbols(query_files, &selector)?;
            if items.len() != 1 {
                return Err(format!(
                    "symbol read requires exactly one match; found {}",
                    items.len()
                ));
            }
            let item = items.remove(0);
            Ok(CommandResult::success(
                item.source.clone(),
                json!({"schema_version": 1, "item": item}),
            ))
        }
        SymbolCommand::References { symbol, limit } => {
            let references = find_workshop_references(query_files, &symbol, limit)?;
            let human = references
                .iter()
                .map(|reference| {
                    format!(
                        "{:?}\t{}\t{}\t{}",
                        reference.kind,
                        reference.file,
                        reference.containing_name,
                        reference.containing_signature,
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(CommandResult::success(
                human,
                json!({"schema_version": 1, "symbol": symbol, "references": references}),
            ))
        }
        SymbolCommand::Add {
            target,
            source,
            source_file,
            options,
        } => {
            let source = read_symbol_source(workspace, source, source_file)?;
            let batch = WorkshopSemanticEditBatch {
                schema_version: 1,
                edits: vec![WorkshopSemanticEdit {
                    operation: WorkshopSemanticEditOperation::Add,
                    target: target.selector(),
                    new_source: Some(source),
                    expected_source_hash: None,
                }],
            };
            apply_symbol_batch(workspace, &editable_files, query_files, batch, options)
        }
        SymbolCommand::Update {
            target,
            source,
            source_file,
            expected_source_hash,
            options,
        } => {
            let source = read_symbol_source(workspace, source, source_file)?;
            let batch = WorkshopSemanticEditBatch {
                schema_version: 1,
                edits: vec![WorkshopSemanticEdit {
                    operation: WorkshopSemanticEditOperation::Update,
                    target: target.selector(),
                    new_source: Some(source),
                    expected_source_hash,
                }],
            };
            apply_symbol_batch(workspace, &editable_files, query_files, batch, options)
        }
        SymbolCommand::Delete {
            target,
            expected_source_hash,
            options,
        } => {
            let batch = WorkshopSemanticEditBatch {
                schema_version: 1,
                edits: vec![WorkshopSemanticEdit {
                    operation: WorkshopSemanticEditOperation::Delete,
                    target: target.selector(),
                    new_source: None,
                    expected_source_hash,
                }],
            };
            apply_symbol_batch(workspace, &editable_files, query_files, batch, options)
        }
        SymbolCommand::Apply { request, options } => {
            let source = read_workspace_input(workspace, "semantic edit request", &request)?;
            let batch = serde_json::from_str::<WorkshopSemanticEditBatch>(&source)
                .map_err(|error| format!("invalid semantic edit request: {error}"))?;
            apply_symbol_batch(workspace, &editable_files, query_files, batch, options)
        }
        SymbolCommand::Revert {
            receipt,
            dry_run,
            no_tests,
        } => revert_symbol_plan(workspace, &receipt, dry_run, no_tests),
    }
}

fn normalize_symbol_file(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches("./").to_string()
}

fn read_symbol_source(
    workspace: &Workspace,
    source: Option<String>,
    source_file: Option<PathBuf>,
) -> Result<String, String> {
    match (source, source_file) {
        (Some(source), None) => Ok(source),
        (None, Some(path)) => read_workspace_input(workspace, "symbol source", &path),
        (Some(_), Some(_)) => Err("use only one of --source or --source-file".to_string()),
        (None, None) => Err("symbol add/update requires --source or --source-file".to_string()),
    }
}

fn apply_symbol_batch(
    workspace: &Workspace,
    editable_files: &[WorkshopSourceFile],
    query_files: &[WorkshopSourceFile],
    batch: WorkshopSemanticEditBatch,
    options: SymbolEditOptions,
) -> Result<CommandResult, String> {
    let plan = plan_symbol_batch(workspace, editable_files, query_files, batch)?;
    apply_symbol_plan(workspace, plan, options)
}

fn plan_symbol_batch(
    workspace: &Workspace,
    editable_files: &[WorkshopSourceFile],
    query_files: &[WorkshopSourceFile],
    mut batch: WorkshopSemanticEditBatch,
) -> Result<WorkshopSemanticEditPlan, String> {
    normalize_cli_semantic_batch(editable_files, &mut batch)?;
    preflight_explicit_generic_updates(workspace, query_files, &batch)?;
    let (after, plan) = plan_workshop_semantic_edits(editable_files, &batch)?;
    ensure_editable_semantic_plan(&plan)?;
    let validation_files = overlay_workshop_files(query_files, &after);
    reject_explicit_generic_edits(workspace, &validation_files, &plan)?;
    validate_semantic_files(workspace, &validation_files)?;
    Ok(plan)
}

fn reject_explicit_generic_edits(
    workspace: &Workspace,
    files: &[WorkshopSourceFile],
    plan: &WorkshopSemanticEditPlan,
) -> Result<(), String> {
    let changed_paths = plan
        .changed_files
        .iter()
        .map(|change| normalize_symbol_file(&change.file))
        .collect::<BTreeSet<_>>();
    reject_explicit_generic_paths(workspace, files, &changed_paths)
}

fn preflight_explicit_generic_updates(
    workspace: &Workspace,
    files: &[WorkshopSourceFile],
    batch: &WorkshopSemanticEditBatch,
) -> Result<(), String> {
    let mut candidate = files.to_vec();
    let mut changed_paths = BTreeSet::new();
    for edit in &batch.edits {
        if edit.operation != WorkshopSemanticEditOperation::Update {
            continue;
        }
        let Some(replacement) = edit.new_source.as_deref() else {
            continue;
        };
        let matches = find_workshop_symbols(&candidate, &edit.target)?;
        let [symbol] = matches.as_slice() else {
            continue;
        };
        if edit
            .expected_source_hash
            .as_deref()
            .is_some_and(|expected| workshop_source_hash(&symbol.source) != expected)
        {
            // Preserve the planner's stale-hash diagnostic precedence.
            continue;
        }
        let symbol = symbol.clone();
        let Some(file) = candidate.iter_mut().find(|file| file.path == symbol.file) else {
            continue;
        };
        let Some(span) = symbol.source_spans.iter().find(|span| {
            file.source
                .get(span.start as usize..span.end as usize)
                .is_some_and(|source| source == symbol.source)
        }) else {
            continue;
        };
        let range = span.start as usize..span.end as usize;
        if range.end > file.source.len()
            || !file.source.is_char_boundary(range.start)
            || !file.source.is_char_boundary(range.end)
        {
            continue;
        }
        file.source.replace_range(range, replacement);
        changed_paths.insert(normalize_symbol_file(&file.path));
    }
    reject_explicit_generic_paths(workspace, &candidate, &changed_paths)
}

fn reject_explicit_generic_paths(
    workspace: &Workspace,
    files: &[WorkshopSourceFile],
    changed_paths: &BTreeSet<String>,
) -> Result<(), String> {
    for changed_path in changed_paths {
        let closure = workshop_reachable_files(files, Path::new(&changed_path))?;
        let mut compiler = stasis_compiler::compiler::Compiler::new();
        let mut sources = BTreeMap::new();
        let mut test_rewrites = BTreeMap::new();
        for file in closure {
            // Test declarations are rewritten only for this validation compiler;
            // the semantic plan and disk sources retain their original spelling.
            let original = file.source;
            let (source, declarations) = rewrite_top_level_test_declarations(&original)
                .unwrap_or_else(|_| (original.clone(), Vec::new()));
            sources.insert(file.path.clone(), original.clone());
            if !declarations.is_empty() {
                test_rewrites.insert(file.path.clone(), (original, declarations));
            }
            compiler.upsert_file(file.path, source);
        }
        if compiler.check().is_err() {
            if let Some(diagnostic) = compiler.last_source_diagnostic().filter(|diagnostic| {
                diagnostic.code == stasis_compiler::SourceDiagnosticCode::ExplicitGenericCall
            }) {
                let mut diagnostic = diagnostic.clone();
                if let Some((original, declarations)) = test_rewrites.get(&diagnostic.path) {
                    let range = map_rewritten_test_range_to_original(
                        original,
                        declarations,
                        diagnostic.start..diagnostic.end,
                    );
                    diagnostic.start = range.start;
                    diagnostic.end = range.end;
                }
                for related in &mut diagnostic.related {
                    if let Some((original, declarations)) = test_rewrites.get(&related.path) {
                        let range = map_rewritten_test_range_to_original(
                            original,
                            declarations,
                            related.start..related.end,
                        );
                        related.start = range.start;
                        related.end = range.end;
                    }
                }
                let source = source_for_diagnostic(&sources, &workspace.root, &diagnostic.path)
                    .unwrap_or("");
                let (line, column) = line_column(source, diagnostic.start);
                let display_message = format!(
                    "{}:{}:{}: {}",
                    diagnostic.path, line, column, diagnostic.message
                );
                return Err(encoded_source_diagnostic(&diagnostic, display_message));
            }
        }
    }
    Ok(())
}

fn apply_symbol_plan(
    workspace: &Workspace,
    plan: WorkshopSemanticEditPlan,
    options: SymbolEditOptions,
) -> Result<CommandResult, String> {
    if options.dry_run {
        return Ok(CommandResult::success(
            format!(
                "preview: {} file(s) would change; {:?}",
                plan.changed_files.len(),
                plan.reload.expected_reload
            ),
            json!({
                "status": "preview",
                "validated": true,
                "tests": "not_run_for_preview",
                "plan": plan,
            }),
        ));
    }

    write_workshop_semantic_plan(&workspace.root, &plan, false)?;
    let validation = if options.no_tests {
        Ok(json!({"compiler": "passed", "tests": "skipped"}))
    } else {
        test_workspace(workspace, None).map(
            |result| json!({"compiler": "passed", "tests": "passed", "test_result": result.data}),
        )
    };
    let validation = match validation {
        Ok(validation) => validation,
        Err(error) => {
            write_workshop_semantic_plan(&workspace.root, &plan, true).map_err(|rollback| {
                format!(
                    "semantic edit validation failed: {error}; rollback also failed: {rollback}"
                )
            })?;
            let restored = load_workshop_edit_workspace(
                &workspace.root,
                Path::new(&workspace.manifest.entry),
            )?;
            validate_semantic_files(workspace, &restored)?;
            return Err(format!(
                "semantic edit validation failed and all source changes were rolled back: {error}"
            ));
        }
    };
    let receipt = match write_symbol_receipt(workspace, &plan) {
        Ok(receipt) => receipt,
        Err(error) => {
            write_workshop_semantic_plan(&workspace.root, &plan, true).map_err(|rollback| {
                format!("semantic receipt failed: {error}; rollback also failed: {rollback}")
            })?;
            let restored = load_workshop_edit_workspace(
                &workspace.root,
                Path::new(&workspace.manifest.entry),
            )?;
            validate_semantic_files(workspace, &restored)?;
            return Err(format!(
                "semantic receipt failed and all source changes were rolled back: {error}"
            ));
        }
    };
    Ok(CommandResult::success(
        format!(
            "applied {} semantic edit(s); receipt {}",
            plan.edits.len(),
            receipt.display()
        ),
        json!({
            "status": "applied",
            "plan": plan,
            "validation": validation,
            "receipt": relative_display(&workspace.root, &receipt),
        }),
    ))
}

fn overlay_workshop_files(
    query_files: &[WorkshopSourceFile],
    edited_files: &[WorkshopSourceFile],
) -> Vec<WorkshopSourceFile> {
    let mut files = query_files
        .iter()
        .map(|file| (file.path.clone(), file.clone()))
        .collect::<BTreeMap<_, _>>();
    for file in edited_files {
        files.insert(file.path.clone(), file.clone());
    }
    files.into_values().collect()
}

fn normalize_cli_semantic_batch(
    files: &[WorkshopSourceFile],
    batch: &mut WorkshopSemanticEditBatch,
) -> Result<(), String> {
    let editable = files
        .iter()
        .filter(|file| is_editable_workshop_path(&file.path))
        .cloned()
        .collect::<Vec<_>>();
    for edit in &mut batch.edits {
        if let Some(file) = edit.target.file.as_deref() {
            if !is_editable_workshop_path(file) {
                return Err(format!(
                    "semantic edits are limited to project src/ and tests/ files: {file}"
                ));
            }
            continue;
        }
        if edit.operation == WorkshopSemanticEditOperation::Add {
            return Err("semantic add requires target.file".to_string());
        }
        let matches = find_workshop_symbols(&editable, &edit.target)?;
        if matches.len() != 1 {
            return Err(format!(
                "semantic edit requires one editable target; found {}",
                matches.len()
            ));
        }
        edit.target.file = Some(matches[0].file.clone());
    }
    Ok(())
}

fn validate_semantic_files(
    workspace: &Workspace,
    files: &[WorkshopSourceFile],
) -> Result<(), String> {
    let files = workshop_reachable_files(files, Path::new(&workspace.manifest.entry))?;
    let mut jit = JitProcess::new();
    configure_jit_project(workspace, &mut jit)?;
    jit.set_project_root(display_path(&workspace.root))?;
    jit.set_local_runtime_helper_trampolines(true);
    jit.set_required_emit_roots(&[
        "main".to_string(),
        "tick".to_string(),
        "render".to_string(),
        "on_code_swap".to_string(),
    ]);
    let mut sources = BTreeMap::new();
    for file in &files {
        // The compiler already owns `workspace.root`; keep source identities
        // project-relative so import aliases and diagnostic paths use the same
        // canonical spelling on Windows and Unix.
        let compiler_path = file.path.replace('\\', "/");
        sources.insert(compiler_path.clone(), file.source.clone());
        jit.upsert_file(compiler_path, file.source.clone());
    }
    jit.compile().map_err(|error| {
        let Some(diagnostic) = jit.last_source_diagnostic() else {
            return format!("{error:?}");
        };
        let source =
            source_for_diagnostic(&sources, &workspace.root, &diagnostic.path).unwrap_or("");
        let (line, column) = line_column(source, diagnostic.start);
        let display_message = format!(
            "{}:{}:{}: {}",
            diagnostic.path, line, column, diagnostic.message
        );
        encoded_source_diagnostic(diagnostic, display_message)
    })?;
    Ok(())
}

fn write_symbol_receipt(
    workspace: &Workspace,
    plan: &WorkshopSemanticEditPlan,
) -> Result<PathBuf, String> {
    let relative_directory = Path::new(&workspace.manifest.output).join("semantic-edits");
    let receipt = workspace
        .root
        .join(&relative_directory)
        .join("receipt.json");
    validate_workspace_destination(workspace, "semantic edit receipt", &receipt)?;
    write_workshop_semantic_receipt(&workspace.root, &relative_directory, plan)
        .map(|relative| workspace.root.join(relative))
}

fn revert_symbol_plan(
    workspace: &Workspace,
    receipt: &Path,
    dry_run: bool,
    no_tests: bool,
) -> Result<CommandResult, String> {
    let source = read_workspace_input(workspace, "semantic edit receipt", receipt)?;
    let plan = serde_json::from_str::<WorkshopSemanticEditPlan>(&source)
        .map_err(|error| format!("invalid semantic edit receipt: {error}"))?;
    if !matches!(plan.schema_version, 1 | 2) {
        return Err(format!(
            "unsupported semantic edit receipt schema version {}",
            plan.schema_version
        ));
    }
    let current =
        load_workshop_edit_workspace(&workspace.root, Path::new(&workspace.manifest.entry))?;
    let mut restored = current.clone();
    for change in &plan.changed_files {
        if !is_editable_workshop_path(&change.file) {
            return Err(format!(
                "semantic edits are limited to project src/ and tests/ files: {}",
                change.file
            ));
        }
        let file = restored
            .iter_mut()
            .find(|file| file.path == change.file)
            .ok_or_else(|| format!("receipt file is no longer imported: {}", change.file))?;
        if workshop_source_hash(&file.source) != change.after_hash {
            return Err(format!(
                "refusing revert because {} changed after the recorded edit",
                change.file
            ));
        }
        file.source = change.before_source.clone();
    }
    validate_semantic_files(workspace, &restored)?;
    if dry_run {
        return Ok(CommandResult::success(
            format!(
                "preview: {} file(s) would be restored",
                plan.changed_files.len()
            ),
            json!({"status": "revert_preview", "validated": true, "plan": plan}),
        ));
    }
    write_workshop_semantic_plan(&workspace.root, &plan, true)?;
    if !no_tests {
        if let Err(error) = test_workspace(workspace, None) {
            write_workshop_semantic_plan(&workspace.root, &plan, false).map_err(|rollback| {
                format!("revert tests failed: {error}; reapply also failed: {rollback}")
            })?;
            return Err(format!(
                "revert tests failed and the edited sources were reapplied: {error}"
            ));
        }
    }
    Ok(CommandResult::success(
        format!("reverted {} file(s)", plan.changed_files.len()),
        json!({
            "status": "reverted",
            "changed_files": plan.changed_files.iter().map(|change| &change.file).collect::<Vec<_>>(),
            "compiler": "passed",
            "tests": if no_tests { "skipped" } else { "passed" },
        }),
    ))
}

fn read_workspace_input(workspace: &Workspace, field: &str, path: &Path) -> Result<String, String> {
    validate_optional_workspace_path(workspace, field, Some(path))?;
    let absolute = workspace.root.join(path);
    fs::read_to_string(&absolute)
        .map_err(|error| format!("failed to read {}: {error}", absolute.display()))
}

fn ensure_editable_semantic_plan(plan: &WorkshopSemanticEditPlan) -> Result<(), String> {
    if let Some(change) = plan
        .changed_files
        .iter()
        .find(|change| !is_editable_workshop_path(&change.file))
    {
        return Err(format!(
            "semantic edits are limited to project src/ and tests/ files: {}",
            change.file
        ));
    }
    Ok(())
}

fn validate_read_only_toolchain_stdlib(workspace_root: &Path) -> Result<(), String> {
    let source = bundled_stdlib_source_tree()?;
    let expected_fingerprint = directory_sha256(&source)?;
    let target = workspace_root.join(".stasis_cache/toolchain/src");
    let marker = target.join(".toolchain-sha256");
    let missing_message = "read-only symbol query did not update files: toolchain stdlib cache is missing or unprepared; run 'stasis prepare'";
    let stale_message = "read-only symbol query did not update files: toolchain stdlib cache is stale for the selected toolchain; run 'stasis prepare'";

    let target_metadata = match fs::symlink_metadata(&target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(missing_message.to_string());
        }
        Err(_) => return Err(missing_message.to_string()),
    };
    if target_metadata.file_type().is_symlink() || !target_metadata.is_dir() {
        return Err(stale_message.to_string());
    }

    let marker_metadata = match fs::symlink_metadata(&marker) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(missing_message.to_string());
        }
        Err(_) => return Err(stale_message.to_string()),
    };
    if marker_metadata.file_type().is_symlink() || !marker_metadata.is_file() {
        return Err(stale_message.to_string());
    }
    let actual_fingerprint = fs::read_to_string(&marker).map_err(|_| stale_message.to_string())?;
    if actual_fingerprint.trim() != expected_fingerprint {
        return Err(stale_message.to_string());
    }
    Ok(())
}
fn is_editable_workshop_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    normalized.starts_with("src/") || normalized.starts_with("tests/")
}

fn inspect_libraries(
    workspace: &Workspace,
    target: Option<&str>,
    capacities: &[String],
) -> Result<CommandResult, String> {
    if !capacities.is_empty() {
        return Err("inspect libraries does not accept --capacity".to_string());
    }
    let target = target
        .ok_or_else(|| "inspect libraries requires --target <canonical-target>".to_string())?;
    let target = CanonicalTarget::parse(target).ok_or_else(|| {
        format!(
            "unknown libraries target '{target}'; expected {}",
            CanonicalTarget::ALL
                .iter()
                .map(|target| target.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    if workspace.project_configuration()?.target != target.as_str() {
        return Err("library inspection target was not resolved consistently".to_string());
    }
    let resolved = included_libraries::resolve(
        workspace.manifest.manifest_version,
        workspace.manifest.libraries.as_ref(),
        workspace.manifest.capabilities.as_ref(),
        target,
    )?;
    let human = if resolved.libraries.is_empty() {
        format!("{}: no included libraries", target.as_str())
    } else {
        let selections = resolved
            .libraries
            .iter()
            .map(|library| {
                format!(
                    "{} {} [{}] -> {} ({})",
                    library.id,
                    library.version,
                    library.features.join(","),
                    library.artifact.path,
                    library.artifact.kind
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!("{} included libraries:\n{selections}", target.as_str())
    };
    Ok(CommandResult::success(
        human,
        serde_json::to_value(resolved)
            .map_err(|error| format!("failed to serialize resolved libraries: {error}"))?,
    ))
}

fn inspect_workspace(
    workspace: &Workspace,
    capacities: &[String],
    mobile_budget_bytes: u64,
) -> Result<CommandResult, String> {
    let entry = workspace.root.join(&workspace.manifest.entry);
    let tests = workspace.root.join(&workspace.manifest.tests);
    let output = workspace.root.join(&workspace.manifest.output);
    let capacity_overrides = parse_capacity_overrides(capacities)?;
    let mut jit = compile_workspace_jit(workspace)?;
    let memory = jit.state_memory_report(&capacity_overrides, mobile_budget_bytes)?;
    let (aot_object_code_bytes, literal_data_bytes) = compile_workspace_mobile_costs(workspace)?;
    let performance =
        jit.performance_cost_report(&memory, aot_object_code_bytes, literal_data_bytes)?;
    let inlining = jit.inline_report()?;
    let mut data_flow = jit.function_data_flow_summaries().to_vec();
    let canonical_root = workspace
        .root
        .canonicalize()
        .unwrap_or_else(|_| workspace.root.clone());
    for summary in &mut data_flow {
        summary.file = relative_display(&canonical_root, Path::new(&summary.file));
    }
    let mut human = vec![format!(
        "state memory: {} capacity bytes; {} snapshot bytes; {} mobile budget bytes",
        memory.total_capacity_bytes, memory.snapshot_bytes, memory.mobile_budget_bytes
    )];
    if memory.projected_capacity_bytes != memory.total_capacity_bytes {
        human.push(format!(
            "projected capacity: {} bytes ({:+} bytes)",
            memory.projected_capacity_bytes,
            i128::from(memory.projected_capacity_bytes) - i128::from(memory.total_capacity_bytes)
        ));
    }
    if !memory.largest_pools.is_empty() {
        human.push("largest pools:".to_string());
        human.extend(memory.largest_pools.iter().map(|pool| {
            format!(
                "  {}: {} bytes ({} x {})",
                pool.path, pool.capacity_bytes, pool.capacity, pool.bytes_per_element
            )
        }));
    }
    human.extend(
        memory
            .warnings
            .iter()
            .map(|warning| format!("warning: {warning}")),
    );
    if !data_flow.is_empty() {
        human.push("function data flow:".to_string());
        human.extend(data_flow.iter().map(|summary| {
            format!(
                "  {}: reads=[{}] writes=[{}] calls=[{}] host_calls=[{}] bounded_iterations={}",
                summary.function,
                summary.direct.reads.join(", "),
                summary.direct.writes.join(", "),
                summary.direct.calls.join(", "),
                summary.direct.host_calls.join(", "),
                summary.direct.bounded_iterations.len()
            )
        }));
    }
    if let Some(budget_us) = performance.tick_budget_us {
        human.push(format!(
            "tick budget: {budget_us} us (runtime average/p99 reported by play)"
        ));
    }
    if !performance.functions.is_empty() {
        human.push("bounded performance costs:".to_string());
        human.extend(performance.functions.iter().map(|function| {
            format!(
                "  {}: nested_product={} fields={} bytes_scanned={} pools={} host_calls=[{}]{}",
                function.function,
                function
                    .worst_nested_iteration_product
                    .map_or_else(|| "unknown".to_string(), |value| value.to_string()),
                function.fields_scanned.len(),
                function.conservative_max_bytes_scanned,
                function.pools_iterated.len(),
                function
                    .host_calls
                    .iter()
                    .map(|call| format!(
                        "{}:{}",
                        call.function,
                        call.max_invocations
                            .map_or_else(|| "unknown".to_string(), |count| count.to_string())
                    ))
                    .collect::<Vec<_>>()
                    .join(", "),
                if function.structural_bound_complete {
                    ""
                } else {
                    " (incomplete bound)"
                }
            )
        }));
    }
    if !performance.layout_choices.is_empty() {
        human.push("layout choices (active lowering remains explicit SoA):".to_string());
        human.extend(performance.layout_choices.iter().map(|layout| {
            format!(
                "  {}: SoA={} bytes; AoS={} bytes (stride {}, padding {}/element); recommendation={}",
                layout.path,
                layout.soa_bytes,
                layout.aos_bytes,
                layout.aos_stride_bytes,
                layout.aos_padding_bytes_per_element,
                layout.recommendation
            )
        }));
    }
    human.extend(inline_report_lines(&inlining));
    human.push(format!(
        "mobile estimate: code={} data={} state={} buffers={} package={} peak_state_recommendation={}",
        performance.mobile.aot_object_code_bytes,
        performance.mobile.literal_data_bytes,
        performance.mobile.state_capacity_bytes,
        performance.mobile.command_buffer_bytes,
        performance.mobile.package_estimate_bytes,
        performance.mobile.peak_state_recommendation_bytes
    ));
    Ok(CommandResult::success(
        human.join("\n"),
        json!({
            "name": workspace.manifest.name,
            "root": display_path(&workspace.root),
            "entry": display_path(&entry),
            "tests": display_path(&tests),
            "output": display_path(&output),
            "manifest_version": workspace.manifest.manifest_version,
            "memory": memory,
            "function_data_flow": {
                "schema_version": stasis_compiler::data_flow::FUNCTION_DATA_FLOW_SCHEMA_VERSION,
                "functions": data_flow,
            },
            "performance": performance,
            "inlining": inlining,
        }),
    ))
}

/// The inline report's summary, then only the functions worth a decision.
fn inline_report_lines(report: &stasis_compiler::performance::InlineReport) -> Vec<String> {
    use stasis_compiler::performance::{InlineExpansion, InlineNote};
    let count = |expansion| {
        report
            .functions
            .iter()
            .filter(|function| function.expansion == expansion)
            .count()
    };
    let copied: usize = report
        .functions
        .iter()
        .map(|function| function.copied_nodes)
        .sum();
    let mut lines = vec![format!(
        "inlining: {} @inline, {} automatic (bodies up to {} nodes), {} stay calls; {} nodes copied to call sites",
        count(InlineExpansion::Always),
        count(InlineExpansion::Automatic),
        report.automatic_body_nodes,
        count(InlineExpansion::Call),
        copied
    )];
    for (note, heading) in [
        (
            InlineNote::Candidate,
            "  small functions that stay calls (consider @inline where they run often; this counts call sites, not calls):",
        ),
        (
            InlineNote::Costly,
            "  @inline functions that copy much code (consider removing @inline):",
        ),
    ] {
        let noted = report
            .functions
            .iter()
            .filter(|function| function.note == Some(note))
            .collect::<Vec<_>>();
        if noted.is_empty() {
            continue;
        }
        lines.push(heading.to_string());
        lines.extend(noted.iter().map(|function| {
            format!(
                "    {}: {} nodes x {} call sites = {}",
                function.function,
                function.body_nodes,
                function.call_sites,
                function.body_nodes * function.call_sites
            )
        }));
    }
    lines
}

fn parse_capacity_overrides(values: &[String]) -> Result<BTreeMap<String, u64>, String> {
    let mut overrides = BTreeMap::new();
    for value in values {
        let (path, count) = value
            .split_once('=')
            .ok_or_else(|| format!("invalid capacity override '{value}'; expected PATH=COUNT"))?;
        if path.is_empty() {
            return Err(format!(
                "invalid capacity override '{value}'; path cannot be empty"
            ));
        }
        let count = count
            .parse::<u64>()
            .map_err(|error| format!("invalid capacity override '{value}': {error}"))?;
        if overrides.insert(path.to_string(), count).is_some() {
            return Err(format!("duplicate capacity override for '{path}'"));
        }
    }
    Ok(overrides)
}

fn env_result(explicit: Option<&Path>) -> Result<CommandResult, String> {
    let executable = env::current_exe()
        .map_err(|error| format!("failed to locate stasis executable: {error}"))?;
    let workspace = if explicit.is_some() {
        Some(load_workspace(explicit)?)
    } else {
        load_workspace(None).ok()
    };
    let cache = workspace
        .as_ref()
        .map(|value| value.root.join(".stasis_cache"));
    let data = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "executable": display_path(&executable),
        "toolchain_root": display_path(executable.parent().unwrap_or(Path::new("."))),
        "workspace": workspace.as_ref().map(|value| display_path(&value.root)),
        "cache": cache.as_ref().map(|value| display_path(value)),
        "offline_core_workflows": true,
        "manifest": MANIFEST_NAME,
    });
    Ok(CommandResult::success(
        format!(
            "stasis={} executable={} workspace={}",
            env!("CARGO_PKG_VERSION"),
            executable.display(),
            workspace
                .as_ref()
                .map(|value| value.root.display().to_string())
                .unwrap_or_else(|| "none".to_string())
        ),
        data,
    ))
}

fn version_result() -> CommandResult {
    CommandResult::success(
        format!("stasis {}", env!("CARGO_PKG_VERSION")),
        json!({"version": env!("CARGO_PKG_VERSION")}),
    )
}

fn editor_info_result() -> Result<CommandResult, String> {
    let executable = env::current_exe()
        .map_err(|error| format!("failed to locate stasis executable: {error}"))?
        .canonicalize()
        .map_err(|error| format!("failed to resolve stasis executable: {error}"))?;
    let runtime = require_installed_runtime(&executable, installed_runtime_library())?;
    let runtime = runtime
        .canonicalize()
        .map_err(|error| format!("failed to resolve graphics runtime: {error}"))?;

    let version = env!("CARGO_PKG_VERSION");
    let release_id = option_env!("STASIS_RELEASE_ID").unwrap_or("development");
    let build_fingerprint = option_env!("STASIS_BUILD_FINGERPRINT").ok_or_else(|| {
        "stasis CLI has no verified build fingerprint; refusing installed runtime startup"
            .to_string()
    })?;
    if !stasis_dynload::is_verified_build_fingerprint(build_fingerprint) {
        return Err(format!(
            "stasis CLI has invalid build fingerprint '{build_fingerprint}'; refusing installed runtime startup"
        ));
    }
    let (runtime_release_id, runtime_build_fingerprint) =
        stasis_dynload::graphics_runtime_identity(&runtime)?;
    if runtime_release_id != release_id {
        return Err(format!(
            "toolchain release mismatch: stasis is '{release_id}' but {} is '{runtime_release_id}'",
            runtime.display()
        ));
    }
    ensure_matching_build_fingerprints(build_fingerprint, &runtime_build_fingerprint, &runtime)?;
    stasis_dynload::StasisGraphicsApi::load(&runtime)
        .map_err(|error| format!("the sibling graphics runtime is incompatible: {error}"))?;
    let source_commit = option_env!("STASIS_SOURCE_COMMIT").unwrap_or("development");
    let target = option_env!("STASIS_BUILD_TARGET")
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}-{}", env::consts::ARCH, env::consts::OS));
    let data = json!({
        "schema": 1,
        "release_id": release_id,
        "build_fingerprint": build_fingerprint,
        "version": version,
        "source_commit": source_commit,
        "target": target,
        "protocols": {
            "lsp": 1,
            "dap": 1,
            "live": 1,
            "graphics_abi": 1,
        },
        "executable": {
            "path": executable,
            "sha256": sha256_file(&executable)?,
        },
        "graphics_runtime": {
            "path": runtime,
            "release_id": runtime_release_id,
            "build_fingerprint": runtime_build_fingerprint,
            "sha256": sha256_file(&runtime)?,
        },
    });
    Ok(CommandResult::success(
        format!("stasis editor toolchain {release_id} ({target})"),
        data,
    ))
}

fn ensure_matching_build_fingerprints(
    expected: &str,
    actual: &str,
    runtime: &Path,
) -> Result<(), String> {
    if !stasis_dynload::is_verified_build_fingerprint(expected) {
        return Err(format!(
            "stasis CLI has invalid build fingerprint '{expected}'; refusing installed runtime startup"
        ));
    }
    if !stasis_dynload::is_verified_build_fingerprint(actual) {
        return Err(format!(
            "incompatible stasis graphics runtime {}: invalid build fingerprint '{actual}'",
            runtime.display()
        ));
    }
    if expected != actual {
        return Err(format!(
            "toolchain build fingerprint mismatch: stasis is '{expected}' but {} is '{actual}'",
            runtime.display()
        ));
    }
    Ok(())
}

fn require_installed_runtime(
    executable: &Path,
    runtime: Option<PathBuf>,
) -> Result<PathBuf, String> {
    runtime.ok_or_else(|| {
        format!(
            "the Stasis graphics runtime is not installed beside {}",
            executable.display()
        )
    })
}

/// Check the installed executable/runtime pair before a graphical service is
/// started. This is intentionally independent of project loading so a stale
/// DLL cannot execute guest startup code.
pub(crate) fn verify_installed_toolchain_identity() -> Result<(), String> {
    let expected = option_env!("STASIS_BUILD_FINGERPRINT");
    let runtime = installed_runtime_library();
    let release_id = option_env!("STASIS_RELEASE_ID").unwrap_or("development");
    if runtime.is_none() && expected.is_none() && release_id == "development" {
        return Ok(());
    }
    let executable = env::current_exe()
        .map_err(|error| format!("failed to locate stasis executable: {error}"))?;
    verify_installed_toolchain_identity_for(&executable, runtime, expected, release_id)
}

fn verify_installed_toolchain_identity_for(
    executable: &Path,
    runtime: Option<PathBuf>,
    expected: Option<&str>,
    release_id: &str,
) -> Result<(), String> {
    let Some(expected) = expected else {
        if runtime.is_none() && release_id == "development" {
            return Ok(());
        }
        return Err(
            "stasis CLI has no verified build fingerprint; refusing installed runtime startup"
                .to_string(),
        );
    };
    if !stasis_dynload::is_verified_build_fingerprint(expected) {
        return Err(format!(
            "stasis CLI has invalid build fingerprint '{expected}'; refusing installed runtime startup"
        ));
    }
    let runtime = require_installed_runtime(executable, runtime)?
        .canonicalize()
        .map_err(|error| format!("failed to resolve graphics runtime: {error}"))?;
    let (runtime_release_id, actual) = stasis_dynload::graphics_runtime_identity(&runtime)?;
    if runtime_release_id != release_id {
        return Err(format!(
            "toolchain release mismatch: stasis is '{release_id}' but {} is '{runtime_release_id}'",
            runtime.display()
        ));
    }
    ensure_matching_build_fingerprints(expected, &actual, &runtime)
}

fn wait_for_live_terminal_shutdown(
    terminal: &thread::JoinHandle<Result<(), String>>,
    runner_succeeded: bool,
) -> bool {
    if runner_succeeded {
        for _ in 0..200 {
            if terminal.is_finished() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    terminal.is_finished()
}

fn default_release_output(workspace: &Workspace) -> PathBuf {
    workspace
        .root
        .join(&workspace.manifest.output)
        .join(executable_name(&workspace.manifest.name))
}

fn executable_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

fn installed_runtime_library() -> Option<PathBuf> {
    let executable = env::current_exe().ok()?;
    let directory = executable.parent()?;
    let name = if cfg!(windows) {
        "stasis_graphics.dll"
    } else if cfg!(target_os = "macos") {
        "libstasis_graphics.dylib"
    } else {
        "libstasis_graphics.so"
    };
    let path = directory.join(name);
    path.is_file().then_some(path)
}

fn bundled_stdlib_dir() -> Result<PathBuf, String> {
    let executable = env::current_exe()
        .map_err(|error| format!("failed to locate stasis executable: {error}"))?;
    let executable_dir = executable.parent().unwrap_or(Path::new("."));
    let source_tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src/stdlib");
    for candidate in [
        executable_dir.join("src/stdlib"),
        executable_dir.join("../src/stdlib"),
        source_tree,
    ] {
        if candidate.join("stdlib.stasis").is_file()
            && candidate.join("internal/host_frame_raw.stasis").is_file()
            && candidate.join("internal/gfx_cmd.stasis").is_file()
            && candidate.join("math.stasis").is_file()
        {
            return Ok(candidate);
        }
    }
    Err("installed toolchain is missing the complete src/stdlib hierarchy; reinstall the complete release archive".to_string())
}

fn bundled_vendor_directories() -> Result<(PathBuf, PathBuf), String> {
    let executable = env::current_exe()
        .map_err(|error| format!("failed to locate stasis executable: {error}"))?;
    let executable_dir = executable.parent().unwrap_or(Path::new("."));
    resolve_vendor_directories(&[
        executable_dir.to_path_buf(),
        executable_dir.join(".."),
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
    ])
}

fn resolve_vendor_directories(roots: &[PathBuf]) -> Result<(PathBuf, PathBuf), String> {
    for root in roots {
        let stdlib = root.join("src/stdlib");
        let docs = root.join("docs/knowledge");
        if !stdlib.exists() && !docs.exists() {
            continue;
        }
        let complete_stdlib = [
            "stdlib.stasis",
            "internal/host_frame_raw.stasis",
            "internal/gfx_cmd.stasis",
            "math.stasis",
        ]
        .iter()
        .all(|file| stdlib.join(file).is_file());
        if complete_stdlib && KNOWLEDGE_FILES.iter().all(|file| docs.join(file).is_file()) {
            return Ok((stdlib, docs));
        }
        return Err(format!(
            "installed toolchain has incomplete stdlib or documentation at {}; reinstall the complete release archive",
            root.display()
        ));
    }
    Err("installed toolchain is missing stdlib and documentation; reinstall the complete release archive".to_string())
}

fn bundled_mobile_assets_dir() -> Result<PathBuf, String> {
    bundled_toolchain_directory("mobile/shells", "mobile shell templates")
}

fn bundled_mobile_runtime_dir() -> Result<PathBuf, String> {
    bundled_toolchain_directory("runtime", "mobile runtime sources")
}

fn bundled_android_runtime_dir() -> Result<PathBuf, String> {
    bundled_toolchain_directory(
        "mobile/android-runtime/arm64-v8a",
        "prebuilt Android arm64 runtime",
    )
}

fn bundled_toolchain_directory(relative: &str, label: &str) -> Result<PathBuf, String> {
    let executable = env::current_exe()
        .map_err(|error| format!("failed to locate stasis executable: {error}"))?;
    let executable_dir = executable.parent().unwrap_or(Path::new("."));
    let source_tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for candidate in [
        executable_dir.join(relative),
        executable_dir.join("..").join(relative),
        source_tree.join(relative),
    ] {
        if candidate.is_dir() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "installed toolchain is missing {relative} ({label}); reinstall the complete release archive"
    ))
}

fn collect_stasis_files(root: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
    if !root.exists() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(root)
        .map_err(|error| format!("failed to read {}: {error}", root.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("failed to enumerate {}: {error}", root.display()))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let file_type = entry
            .file_type()
            .map_err(|error| format!("failed to inspect {}: {error}", entry.path().display()))?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            collect_stasis_files(&entry.path(), files)?;
        } else if entry.path().extension().and_then(|value| value.to_str()) == Some("stasis") {
            files.push(entry.path());
        }
    }
    Ok(())
}

fn copy_dir_if_exists(source: &Path, destination: &Path) -> Result<(), String> {
    if !source.exists() {
        return Ok(());
    }
    fs::create_dir_all(destination)
        .map_err(|error| format!("failed to create {}: {error}", destination.display()))?;
    let mut entries: Vec<_> = fs::read_dir(source)
        .map_err(|error| format!("failed to read {}: {error}", source.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("failed to enumerate {}: {error}", source.display()))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let kind = entry
            .file_type()
            .map_err(|error| format!("failed to inspect {}: {error}", entry.path().display()))?;
        let target = destination.join(entry.file_name());
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            copy_dir_if_exists(&entry.path(), &target)?;
        } else {
            copy_file(&entry.path(), &target)?;
        }
    }
    Ok(())
}

fn move_dir_contents(source: &Path, destination: &Path) -> Result<(), String> {
    let mut entries: Vec<_> = fs::read_dir(source)
        .map_err(|error| format!("failed to read {}: {error}", source.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("failed to enumerate {}: {error}", source.display()))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let target = destination.join(entry.file_name());
        if target.exists() {
            return Err(format!(
                "desktop package assembly conflicts with {}",
                target.display()
            ));
        }
        fs::rename(entry.path(), &target).map_err(|error| {
            format!(
                "failed to move desktop package assembly {} to {}: {error}",
                entry.path().display(),
                target.display()
            )
        })?;
    }
    Ok(())
}

fn copy_file(source: &Path, destination: &Path) -> Result<(), String> {
    fs::copy(source, destination).map(|_| ()).map_err(|error| {
        format!(
            "failed to copy {} to {}: {error}",
            source.display(),
            destination.display()
        )
    })
}

fn validate_project_name(name: &str) -> Result<(), String> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name.trim_matches(' ') == name
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == ' ');
    if valid {
        Ok(())
    } else {
        Err(
            "project name must be 1-64 ASCII letters, digits, spaces, '-' or '_', without leading or trailing spaces"
                .to_string(),
        )
    }
}

fn validate_relative_path(field: &str, path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::Prefix(_)))
    {
        return Err(format!("{field} must be a non-empty project-relative path"));
    }
    Ok(())
}

fn stage_web_loading_font(workspace: &Workspace, destination_root: &Path) -> Result<(), String> {
    let Some(path) = workspace
        .manifest
        .web
        .as_ref()
        .and_then(|web| web.loading_font.as_deref())
    else {
        return Ok(());
    };
    let path = normalize_web_loading_font_path(path)?;
    let source = workspace.root.join(&path);
    let destination = destination_root.join(&path);
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
    }
    copy_file(&source, &destination)
}

fn normalize_web_loading_font_path(value: &str) -> Result<String, String> {
    let value = value.trim();
    let value = value.strip_prefix('/').unwrap_or(value);
    if value.is_empty() || value.contains('\\') {
        return Err(
            "web.loading_font must be an assets-relative path such as /assets/ui.ttf".to_string(),
        );
    }
    let path = Path::new(value);
    validate_relative_path("web.loading_font", path)?;
    let normalized = value.replace('\\', "/");
    if !normalized.starts_with("assets/") || normalized.len() == "assets/".len() {
        return Err("web.loading_font must point to a file under assets/".to_string());
    }
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| "web.loading_font must have a web font extension".to_string())?;
    if !matches!(extension.as_str(), "ttf" | "otf" | "woff" | "woff2") {
        return Err(
            "web.loading_font must use a .ttf, .otf, .woff, or .woff2 extension".to_string(),
        );
    }
    Ok(normalized)
}

fn validate_optional_workspace_path(
    workspace: &Workspace,
    field: &str,
    path: Option<&Path>,
) -> Result<(), String> {
    let Some(path) = path else {
        return Ok(());
    };
    validate_relative_path(field, path)?;
    validate_workspace_destination(workspace, field, &workspace.root.join(path))
}

fn validate_workspace_destination(
    workspace: &Workspace,
    field: &str,
    candidate: &Path,
) -> Result<(), String> {
    let root = workspace
        .root
        .canonicalize()
        .map_err(|error| format!("failed to resolve workspace root: {error}"))?;
    let mut ancestor = candidate;
    while !ancestor.exists() {
        ancestor = ancestor
            .parent()
            .ok_or_else(|| format!("failed to resolve {field}"))?;
    }
    let resolved = ancestor
        .canonicalize()
        .map_err(|error| format!("failed to resolve {field}: {error}"))?;
    if !resolved.starts_with(&root) {
        return Err(format!("{field} resolves outside the workspace"));
    }
    Ok(())
}

fn absolute_path(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        env::current_dir()
            .map(|current| current.join(path))
            .map_err(|error| format!("failed to read current directory: {error}"))
    }
}

fn display_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn relative_display(root: &Path, path: &Path) -> String {
    display_path(path.strip_prefix(root).unwrap_or(path))
}

fn line_column(source: &str, offset: usize) -> (usize, usize) {
    let mut bounded = offset.min(source.len());
    while !source.is_char_boundary(bounded) {
        bounded -= 1;
    }
    let prefix = &source[..bounded];
    let line = prefix.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let column = prefix
        .rsplit_once('\n')
        .map(|(_, tail)| tail.chars().count() + 1)
        .unwrap_or_else(|| prefix.chars().count() + 1);
    (line, column)
}

fn source_for_diagnostic<'a>(
    sources: &'a BTreeMap<String, String>,
    workspace_root: &Path,
    diagnostic_path: &str,
) -> Option<&'a str> {
    if let Some(source) = sources.get(diagnostic_path) {
        return Some(source);
    }

    let path = Path::new(diagnostic_path);
    let workspace_path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace_root.join(path)
    };
    let canonical = workspace_path.canonicalize().unwrap_or(workspace_path);
    let normalized = normalized_comparison_path(&canonical);

    sources.iter().find_map(|(candidate, source)| {
        let candidate_path = Path::new(candidate);
        let candidate_workspace_path = if candidate_path.is_absolute() {
            candidate_path.to_path_buf()
        } else {
            workspace_root.join(candidate_path)
        };
        let candidate_canonical = candidate_workspace_path
            .canonicalize()
            .unwrap_or(candidate_workspace_path);
        (normalized_comparison_path(&candidate_canonical) == normalized).then_some(source.as_str())
    })
}

fn normalized_comparison_path(path: &Path) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

fn encoded_source_diagnostic(diagnostic: &SourceDiagnostic, display_message: String) -> String {
    format!(
        "{COMPILER_DIAGNOSTIC_PREFIX}{}",
        json!({
            "display_message": display_message,
            "diagnostic": source_diagnostic_json(diagnostic),
        })
    )
}

fn source_diagnostic_json(diagnostic: &SourceDiagnostic) -> Value {
    json!({
        "path": diagnostic.path,
        "start": diagnostic.start,
        "end": diagnostic.end,
        "symbol": diagnostic.symbol,
        "code": diagnostic.code.as_str(),
        "message": diagnostic.message,
        "related": diagnostic.related.iter().map(|related| json!({
            "path": related.path,
            "start": related.start,
            "end": related.end,
            "symbol": related.symbol,
            "message": related.message,
        })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn removed_ai_commands_are_rejected() {
        for command in ["ai", "editor", "tui", "gauntlet"] {
            assert!(
                ToolchainCli::try_parse_from(["stasis", command]).is_err(),
                "{command}"
            );
        }
    }

    #[test]
    fn new_project_manifest_has_no_desktop_ai_settings() {
        let manifest = serde_json::to_value(ProjectManifest::new("demo".into())).unwrap();
        assert!(manifest.get("ai").is_none());
        assert_eq!(manifest["manifest_version"], MANIFEST_VERSION);
    }

    #[test]
    fn new_project_accepts_android_id_orientation_and_writes_apk_helper() {
        let root = temp_dir("new_project_android_options");
        create_new_project_with_android(
            root.clone(),
            "Three Worlds".to_string(),
            Some("com.example.threeworlds".to_string()),
            Some("sensorLandscape".to_string()),
        )
        .expect("create project with Android options");
        let manifest: ProjectManifest = serde_json::from_slice(
            &fs::read(root.join(MANIFEST_NAME)).expect("read generated manifest"),
        )
        .expect("parse generated manifest");
        let android = manifest.android.as_ref().expect("Android settings");
        assert_eq!(android.application_id, "com.example.threeworlds");
        assert_eq!(android.orientation, "sensorLandscape");
        // The helper derives its APK name from stasis.json, so it never carries
        // another project's name.
        let helper = fs::read_to_string(root.join(ANDROID_APK_HELPER_PATH)).expect("APK helper");
        assert!(helper.contains("ConvertFrom-Json") && helper.contains(":app:assembleDebug"));
        assert!(!helper.to_ascii_lowercase().contains("three"));
        let _ = fs::remove_dir_all(&root);

        let rejected = temp_dir("new_project_android_bad_id");
        assert!(create_new_project_with_android(
            rejected.clone(),
            "demo".to_string(),
            Some("not an id".to_string()),
            None,
        )
        .is_err());
        assert!(!rejected.join(MANIFEST_NAME).exists());
    }

    #[test]
    fn new_project_has_android_packaging_defaults() {
        let root = temp_dir("new_project_android_defaults");
        create_new_project(root.clone(), "9 lives-game".to_string())
            .expect("create Android-ready project");

        let manifest: ProjectManifest = serde_json::from_slice(
            &fs::read(root.join(MANIFEST_NAME)).expect("read generated manifest"),
        )
        .expect("parse generated manifest");
        let android = manifest
            .android
            .as_ref()
            .expect("generated Android defaults");
        assert_eq!(android.application_id, "org.stasis.game_9_lives_game");
        assert_eq!(android.label, "9 lives-game");
        assert_eq!(android.orientation, "unspecified");
        assert_eq!(android.version_code, 1);
        assert_eq!(android.version_name, "1.0.0");
        assert_eq!(
            android.launcher_resources.as_deref(),
            Some(DEFAULT_ANDROID_LAUNCHER_RESOURCE_DIRECTORY)
        );
        assert!(manifest.validate().is_ok());
        assert_eq!(
            default_android_application_id("_snake-case"),
            "org.stasis.game__snake_case"
        );

        let workspace = load_workspace(Some(&root)).expect("load generated workspace");
        let staging = root.join("android-release-staging");
        assert_eq!(
            stage_android_launcher_resources(&workspace, &staging, false)
                .expect("stage generated release icons"),
            Some(DEFAULT_ANDROID_LAUNCHER_RESOURCE_DIRECTORY.to_string())
        );
        for density in ANDROID_LAUNCHER_DENSITIES {
            assert!(staging
                .join("android/app/src/main/res")
                .join(format!("mipmap-{density}/ic_launcher.png"))
                .is_file());
        }
        assert!(staging
            .join("android/app/src/main/res")
            .join(ANDROID_LAUNCHER_ADAPTIVE_XML)
            .is_file());
        assert!(staging
            .join("android/app/src/main/res/drawable-xxxhdpi/stasis_icon_foreground.png")
            .is_file());
        assert!(root.join("branding/icon.svg").is_file());
        remove_temp(&root);
    }

    use super::*;
    use stasis::DesktopSystemLinks;

    #[test]
    fn supervised_live_projection_keeps_scheduled_steps_and_errors_fixed() {
        use stasis_runner::supervised_live::{
            SupervisedLiveCommand, SupervisedLiveErrorCode, SupervisedLiveEvent,
            SupervisedLiveRequest,
        };

        let step = SupervisedLiveRequest {
            schema_version: stasis_runner::supervised_live::SUPERVISED_LIVE_SCHEMA_VERSION,
            request_id: 41,
            command: SupervisedLiveCommand::Step { ticks: 1 },
        };
        let projected = project_supervised_live_response(
            &step,
            LiveResponse::success(41, 9, "step_scheduled", serde_json::json!({})),
        )
        .expect("scheduled step projection");
        assert_eq!(projected.event, SupervisedLiveEvent::StepScheduled);
        assert_eq!(projected.tick, 9);

        let input = SupervisedLiveRequest {
            schema_version: stasis_runner::supervised_live::SUPERVISED_LIVE_SCHEMA_VERSION,
            request_id: 42,
            command: SupervisedLiveCommand::SetInputState { pointers: vec![] },
        };
        let projected = project_supervised_live_response(
            &input,
            LiveResponse::failure(42, 9, "C:/private/source + invite=https://secret"),
        )
        .expect("fixed rejection projection");
        assert_eq!(projected.event, SupervisedLiveEvent::Rejected);
        assert_eq!(
            projected.error_code,
            Some(SupervisedLiveErrorCode::InvalidRequest)
        );
        let encoded = serde_json::to_string(&projected).expect("encode projected response");
        assert!(!encoded.contains("private"));
        assert!(!encoded.contains("invite"));
        assert!(!encoded.contains("secret"));
    }

    #[test]
    fn supervised_live_capture_projection_requires_fixed_artifact_metadata() {
        use stasis_runner::supervised_live::{
            SupervisedLiveCommand, SupervisedLiveEvent, SupervisedLiveRequest,
        };

        let request = SupervisedLiveRequest {
            schema_version: stasis_runner::supervised_live::SUPERVISED_LIVE_SCHEMA_VERSION,
            request_id: 43,
            command: SupervisedLiveCommand::CaptureFrame { artifact_id: 3 },
        };
        let digest = "a".repeat(64);
        let response = LiveResponse::success(
            43,
            9,
            "capture_completed",
            serde_json::json!({
                "artifact": "supervised-capture-03",
                "width": 640,
                "height": 360,
                "byte_length": 1024,
                "sha256": digest,
                "path": "C:/private/capture.png"
            }),
        );
        let projected =
            project_supervised_live_response(&request, response).expect("fixed capture projection");
        assert_eq!(projected.event, SupervisedLiveEvent::CaptureSaved);
        assert_eq!(
            projected
                .capture
                .as_ref()
                .map(|capture| capture.artifact_id),
            Some(3)
        );
        let encoded = serde_json::to_string(&projected).expect("encode capture response");
        assert!(!encoded.contains("path"));
        assert!(!encoded.contains("private"));
    }

    fn mobile_network_artifact_fixture() -> NativeNetworkArtifacts {
        NativeNetworkArtifacts {
            link_library: PathBuf::new(),
            runtime_library: None,
            header: PathBuf::new(),
            source: "source-build",
            build_duration_ms: 17,
        }
    }

    #[test]
    fn manifest_v1_remains_permissive_but_cannot_silently_ignore_settings() {
        let legacy = br#"{
            "manifest_version": 1,
            "name": "legacy",
            "entry": "src/main.stasis",
            "tests": "tests",
            "output": "build",
            "legacy_top_level": true,
            "capabilities": {"network": false, "legacy_nested": true},
            "web": {
                "entry": "src/web.stasis",
                "viewport": {"width": 640, "height": 360, "legacy_viewport": true},
                "legacy_web": true
            }
        }"#;
        let parsed = parse_project_manifest(legacy).expect("read legacy v1 extensions");
        assert_eq!(parsed.manifest_version, 1);
        assert_eq!(parsed.web.unwrap().viewport.unwrap().width, 640);

        let with_settings = br#"{
            "manifest_version": 1,
            "name": "legacy",
            "entry": "src/main.stasis",
            "tests": "tests",
            "output": "build",
            "settings": {"schema_version": 1, "definitions": {}}
        }"#;
        assert_eq!(
            parse_project_manifest(with_settings).unwrap_err(),
            "project settings require manifest_version 2"
        );

        let with_release = br#"{
            "manifest_version": 1,
            "name": "legacy",
            "entry": "src/main.stasis",
            "tests": "tests",
            "output": "build",
            "release": {"font_subsetting": {"fonts": []}}
        }"#;
        assert_eq!(
            parse_project_manifest(with_release).unwrap_err(),
            "release configuration requires manifest_version 2"
        );
    }

    #[test]
    fn manifest_v3_validates_bounded_desktop_native_adapter_declarations() {
        let valid = json!({
            "manifest_version": 3,
            "name": "adapter_fixture",
            "entry": "src/main.stasis",
            "tests": "tests",
            "output": "build",
            "desktop": {"native_adapter": {
                "abi_version": 1,
                "source": "native/store_adapter.c",
                "system_links": {
                    "windows": ["windows_app", "runtime_object"],
                    "linux": ["pthread"],
                    "macos": ["store_kit"]
                }
            }}
        });
        let parsed = parse_project_manifest(&serde_json::to_vec(&valid).unwrap())
            .expect("valid adapter declaration");
        assert_eq!(
            parsed.desktop.unwrap().native_adapter.source,
            PathBuf::from("native/store_adapter.c")
        );

        for (label, value, expected) in [
            (
                "old manifest",
                {
                    let mut value = valid.clone();
                    value["manifest_version"] = json!(2);
                    value
                },
                "desktop native adapters require manifest_version 3",
            ),
            (
                "wrong ABI",
                {
                    let mut value = valid.clone();
                    value["desktop"]["native_adapter"]["abi_version"] = json!(2);
                    value
                },
                "abi_version must be 1",
            ),
            (
                "traversal",
                {
                    let mut value = valid.clone();
                    value["desktop"]["native_adapter"]["source"] = json!("../adapter.c");
                    value
                },
                "must be a non-empty project-relative path",
            ),
            (
                "wrong extension",
                {
                    let mut value = valid.clone();
                    value["desktop"]["native_adapter"]["source"] = json!("native/adapter.cpp");
                    value
                },
                "must name one .c source file",
            ),
            (
                "duplicate link",
                {
                    let mut value = valid.clone();
                    value["desktop"]["native_adapter"]["system_links"]["windows"] =
                        json!(["windows_app", "windows_app"]);
                    value
                },
                "must not contain duplicates",
            ),
            (
                "unknown link",
                {
                    let mut value = valid.clone();
                    value["desktop"]["native_adapter"]["system_links"]["windows"] =
                        json!(["arbitrary_library"]);
                    value
                },
                "unknown variant",
            ),
            (
                "too many links",
                {
                    let mut value = valid.clone();
                    value["desktop"]["native_adapter"]["system_links"]["windows"] = json!([
                        "advapi32",
                        "ole32",
                        "runtime_object",
                        "shell32",
                        "user32",
                        "windows_app"
                    ]);
                    value["desktop"]["native_adapter"]["system_links"]["linux"] =
                        json!(["dl", "m", "pthread"]);
                    value
                },
                "permits at most 8 entries",
            ),
        ] {
            let error =
                parse_project_manifest(&serde_json::to_vec(&value).unwrap()).expect_err(label);
            assert!(error.contains(expected), "{label}: {error}");
        }
    }

    #[test]
    fn legacy_project_configuration_and_receipt_schema_remain_exact() {
        for manifest_version in [1, 2] {
            let mut manifest = ProjectManifest::new(format!("legacy_v{manifest_version}"));
            manifest.manifest_version = manifest_version;
            manifest.capabilities = Some(ProjectCapabilities {
                network: true,
                ..ProjectCapabilities::default()
            });
            let workspace = Workspace {
                root: PathBuf::new(),
                manifest,
                resolved_settings: None,
            }
            .resolve_for(CanonicalTarget::host())
            .expect("resolve legacy project");
            let settings = workspace.resolved_settings.as_ref().unwrap();
            assert!(settings.configuration.libraries.is_empty());
            assert_eq!(settings.configuration.libraries_digest, [0; 32]);
            assert!(settings.included_libraries.is_none());
            assert!(!settings.generated_source.contains("project_library_"));
            let provenance = project_configuration_provenance(&workspace)
                .expect("serialize legacy project configuration");
            assert_eq!(
                provenance
                    .as_object()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect::<BTreeSet<_>>(),
                BTreeSet::from([
                    "settings".to_string(),
                    "settings_sha256".to_string(),
                    "target".to_string(),
                ])
            );
            assert_eq!(
                serde_json::to_vec(&provenance).unwrap(),
                serde_json::to_vec(&project_settings::provenance_summary(
                    &settings.configuration
                ))
                .unwrap()
            );
        }
        let manifestless = resolve_manifestless_project_configuration(CanonicalTarget::host())
            .expect("resolve manifestless project");
        assert!(manifestless.included_libraries.is_none());
        assert!(manifestless.configuration.libraries.is_empty());
    }

    #[test]
    fn manifest_v2_parses_strict_release_font_subsetting_metadata() {
        let valid = br#"{
            "manifest_version": 2,
            "name": "strict",
            "entry": "src/main.stasis",
            "tests": "tests",
            "output": "build",
            "release": {"font_subsetting": {"fonts": [{
                "path": "assets/fonts/ui.ttf",
                "license_path": "assets/fonts/OFL.txt",
                "modification_permitted": true,
                "reserved_names": [],
                "replacement_family": "Strict UI"
            }]}}
        }"#;
        let parsed = parse_project_manifest(valid).expect("parse release font metadata");
        let font = &parsed.release.unwrap().font_subsetting.unwrap().fonts[0];
        assert_eq!(font.path, "assets/fonts/ui.ttf");
        assert_eq!(font.reserved_names, Vec::<String>::new());

        let missing_reserved_names = br#"{
            "manifest_version": 2,
            "name": "strict",
            "entry": "src/main.stasis",
            "tests": "tests",
            "output": "build",
            "release": {"font_subsetting": {"fonts": [{
                "path": "assets/fonts/ui.ttf",
                "license_path": "assets/fonts/OFL.txt",
                "modification_permitted": true
            }]}}
        }"#;
        let error = parse_project_manifest(missing_reserved_names).unwrap_err();
        assert!(error.contains("missing field `reserved_names`"), "{error}");
    }

    #[test]
    fn manifest_v3_resolves_target_libraries_and_rejects_legacy_versions() {
        let manifest = br#"{
            "manifest_version": 3,
            "name": "library_fixture",
            "entry": "src/main.stasis",
            "tests": "tests",
            "output": "build",
            "capabilities": {"network": true, "network_client": true},
            "libraries": {
                "selections": {"stasis.network": {"features": ["host"]}},
                "targets": {
                    "android-arm64": {"stasis.network": {"features": ["client", "host"]}},
                    "web": {"stasis.network": {"enabled": false}}
                }
            }
        }"#;
        let parsed = parse_project_manifest(manifest).expect("parse manifest v3 libraries");
        assert_eq!(
            parsed.network_roles_for(CanonicalTarget::AndroidArm64),
            Ok((true, true))
        );
        assert_eq!(
            parsed.network_roles_for(CanonicalTarget::Web),
            Ok((false, false))
        );

        let legacy = String::from_utf8(manifest.to_vec())
            .expect("utf8 manifest")
            .replacen("\"manifest_version\": 3", "\"manifest_version\": 2", 1);
        assert_eq!(
            parse_project_manifest(legacy.as_bytes()).unwrap_err(),
            "included libraries require manifest_version 3"
        );

        let absent = br#"{
            "manifest_version": 3,
            "name": "library_fixture",
            "entry": "src/main.stasis",
            "tests": "tests",
            "output": "build",
            "capabilities": {"network": true}
        }"#;
        assert_eq!(
            parse_project_manifest(absent).unwrap_err(),
            "manifest_version 3 network capabilities require explicit included libraries"
        );

        let mixed = br#"{
            "manifest_version": 3,
            "name": "library_fixture",
            "entry": "src/main.stasis",
            "tests": "tests",
            "output": "build",
            "capabilities": {"network": true},
            "libraries": {
                "targets": {
                    "web": {"stasis.network": {"features": ["host"]}}
                }
            }
        }"#;
        let mixed_error = parse_project_manifest(mixed).unwrap_err();
        assert!(
            mixed_error.contains(
                "manifest_version 3 network capabilities require an explicit stasis.network selection for windows-x86_64"
            ),
            "{mixed_error}"
        );
    }

    #[test]
    fn disabled_target_library_reports_the_importing_file() {
        let root = temp_dir("disabled_target_library_import");
        fs::create_dir_all(root.join("src")).expect("create source");
        fs::create_dir_all(root.join("vendor/stasis/stdlib")).expect("create vendor stdlib");
        fs::write(
            root.join("src/main.stasis"),
            "import \"/vendor/stasis/stdlib/network_client.stasis\";\nfunction main(): i32 { return network_client_supported(); }\n",
        )
        .expect("write entry");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src/stdlib/network_client.stasis"),
            root.join("vendor/stasis/stdlib/network_client.stasis"),
        )
        .expect("copy network module");
        let manifest_bytes = br#"{
                "manifest_version": 3,
                "name": "disabled_library",
                "entry": "src/main.stasis",
                "tests": "tests",
                "output": "build",
                "capabilities": {"network_client": true},
                "libraries": {
                    "selections": {"stasis.network": {"features": ["client"]}},
                    "targets": {
                        "android-arm64": {"stasis.network": {"enabled": false}},
                        "web": {"stasis.network": {"enabled": false}}
                    }
                }
            }"#;
        fs::write(root.join(MANIFEST_NAME), manifest_bytes).expect("write manifest fixture");
        let manifest =
            parse_project_manifest(manifest_bytes).expect("parse disabled target fixture");
        let workspace = Workspace {
            root: canonical_workspace_root(&root).expect("canonical fixture root"),
            manifest,
            resolved_settings: None,
        }
        .resolve_for(CanonicalTarget::AndroidArm64)
        .expect("resolve Android target");
        let error = match compile_workspace_jit(&workspace) {
            Ok(_) => panic!("disabled import must fail"),
            Err(error) => error,
        };
        assert!(
            error.contains(
                "library stasis.network is disabled for android-arm64; imported by src/main.stasis"
            ),
            "{error}"
        );

        let web_workspace = Workspace {
            root: canonical_workspace_root(&root).expect("canonical fixture root"),
            manifest: parse_project_manifest(manifest_bytes).expect("parse Web fixture"),
            resolved_settings: None,
        }
        .resolve_for(CanonicalTarget::Web)
        .expect("resolve Web target");
        let web_output = root.join("web-output");
        let web_error = package_web_workspace(&web_workspace, &web_output, true)
            .expect_err("disabled Web import must fail before Wasm output");
        assert!(
            web_error.contains(
                "library stasis.network is disabled for web; imported by src/main.stasis"
            ),
            "{web_error}"
        );
        assert!(!web_output.exists());
        assert!(!root.join(".web-output.staging").exists());

        let mobile_output = root.join("android-output");
        let mobile_error = package_mobile_workspace(
            &workspace,
            PackageTarget::AndroidArm64,
            Path::new("src/main.stasis"),
            &mobile_output,
            true,
            &[],
            0,
            0,
        )
        .expect_err("disabled Android import must fail before AOT output");
        assert!(
            mobile_error.contains(
                "library stasis.network is disabled for android-arm64; imported by src/main.stasis"
            ),
            "{mobile_error}"
        );
        assert!(!mobile_output.exists());
        assert!(!root.join(".android-output.staging").exists());
        remove_temp(&root);
    }

    #[test]
    fn manifest_v2_rejects_unknown_and_duplicate_fields() {
        let unknown = br#"{
            "manifest_version": 2,
            "name": "strict",
            "entry": "src/main.stasis",
            "tests": "tests",
            "output": "build",
            "web": {"entry": "src/web.stasis", "unknown": true}
        }"#;
        let error = parse_project_manifest(unknown).unwrap_err();
        assert!(error.contains("unknown field `unknown`"), "{error}");

        let duplicate = br#"{
            "manifest_version": 2,
            "name": "strict",
            "entry": "src/main.stasis",
            "tests": "tests",
            "output": "build",
            "settings": {
                "schema_version": 1,
                "definitions": {
                    "channel": {"type": "string", "default": "first", "default": "second"}
                }
            }
        }"#;
        let error = parse_project_manifest(duplicate).unwrap_err();
        assert!(error.contains("duplicate JSON key 'default'"), "{error}");
    }

    #[test]
    fn manifest_v1_guest_project_target_does_not_collide_with_generated_api() {
        let root = temp_dir("legacy_project_target");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join(MANIFEST_NAME),
            r#"{
                "manifest_version": 1,
                "name": "legacy_target",
                "entry": "src/main.stasis",
                "tests": "tests",
                "output": "build"
            }"#,
        )
        .unwrap();
        fs::write(
            root.join("src/main.stasis"),
            "function project_target(): string { return \"guest-owned\"; }\nfunction main(): i32 { return 0; }\n",
        )
        .unwrap();
        let workspace = load_workspace(Some(&root))
            .unwrap()
            .resolve_for(CanonicalTarget::host())
            .unwrap();
        assert!(workspace.generated_settings_source().unwrap().is_empty());
        compile_workspace_jit(&workspace).expect("legacy guest-defined project_target compiles");
        remove_temp(&root);
    }

    #[test]
    fn manifest_v2_rejects_reserved_generated_path_and_invalid_settings_before_output() {
        let reserved_root = temp_dir("reserved_project_settings_path");
        fs::create_dir_all(reserved_root.join("src")).unwrap();
        fs::write(
            reserved_root.join("src/main.stasis"),
            "function main(): i32 { return 0; }\n",
        )
        .unwrap();
        fs::write(
            reserved_root.join("src").join(
                Path::new(project_settings::GENERATED_SETTINGS_FILE)
                    .file_name()
                    .unwrap(),
            ),
            "function project_target(): string { return \"shadowed\"; }\n",
        )
        .unwrap();
        fs::write(
            reserved_root.join(MANIFEST_NAME),
            r#"{
                "manifest_version": 2,
                "name": "reserved_path",
                "entry": "src/main.stasis",
                "tests": "tests",
                "output": "build"
            }"#,
        )
        .unwrap();
        let error = load_workspace(Some(&reserved_root)).unwrap_err();
        assert!(error.contains("reserves"), "{error}");
        remove_temp(&reserved_root);

        let invalid_root = temp_dir("settings_fail_before_output");
        fs::create_dir_all(invalid_root.join("src")).unwrap();
        fs::write(
            invalid_root.join("src/main.stasis"),
            "function main(): i32 { return 0; }\n",
        )
        .unwrap();
        fs::write(
            invalid_root.join(MANIFEST_NAME),
            r#"{
                "manifest_version": 2,
                "name": "invalid_settings",
                "entry": "src/main.stasis",
                "tests": "tests",
                "output": "build",
                "settings": {
                    "schema_version": 1,
                    "definitions": {
                        "channel": {"type": "string", "required": true}
                    }
                }
            }"#,
        )
        .unwrap();
        let error = load_workspace(Some(&invalid_root))
            .unwrap()
            .resolve_for(CanonicalTarget::Web)
            .unwrap_err();
        assert!(error.contains("required setting 'channel'"), "{error}");
        assert!(!invalid_root.join("dist").exists());
        assert!(!invalid_root.join("build").exists());
        remove_temp(&invalid_root);
    }

    #[test]
    fn diagnostic_source_lookup_resolves_project_relative_path_against_absolute_map() {
        let root = temp_dir("diagnostic_source_lookup");
        fs::create_dir_all(root.join("src")).expect("source directory");
        let source_path = root.join("src/main.stasis");
        fs::write(
            &source_path,
            "// source\nfunction main(): i32 { return 0; }\n",
        )
        .expect("source file");
        let absolute = source_path.canonicalize().expect("canonical source path");
        let mut sources = BTreeMap::new();
        sources.insert(
            display_path(&absolute),
            "// source\nfunction main(): i32 { return 0; }\n".to_string(),
        );

        let source = source_for_diagnostic(&sources, &root, "src/main.stasis")
            .expect("relative diagnostic path should resolve");
        assert!(source.contains("function main"));
        remove_temp(&root);
    }

    #[test]
    fn diagnostic_source_lookup_resolves_absolute_path_against_project_relative_map() {
        let root = temp_dir("diagnostic_source_lookup_reverse");
        fs::create_dir_all(root.join("src")).expect("source directory");
        let source_path = root.join("src/main.stasis");
        fs::write(
            &source_path,
            "// source\nfunction main(): i32 { return 0; }\n",
        )
        .expect("source file");
        let absolute = source_path.canonicalize().expect("canonical source path");
        let mut sources = BTreeMap::new();
        sources.insert(
            "src/main.stasis".to_string(),
            "// source\nfunction main(): i32 { return 0; }\n".to_string(),
        );

        let source = source_for_diagnostic(&sources, &root, &display_path(&absolute))
            .expect("absolute diagnostic path should resolve");
        assert!(source.contains("function main"));
        remove_temp(&root);
    }

    #[test]
    fn desktop_package_project_provenance_detects_source_mutation() {
        let root = temp_dir("desktop_package_project_provenance");
        create_project(
            root.clone(),
            "desktop_package_project_provenance".to_string(),
        )
        .expect("create project");
        let workspace = load_workspace(Some(&root)).expect("load generated workspace");
        let manifest_bytes = fs::read(root.join(MANIFEST_NAME)).expect("read manifest snapshot");
        let before = package_project_provenance(
            &workspace,
            workspace.manifest.entry.as_str(),
            &manifest_bytes,
        )
        .expect("capture project provenance");
        fs::write(
            root.join(&workspace.manifest.entry),
            "function main(): i32 { return 41; }\n",
        )
        .expect("mutate package entry");
        let after = package_project_provenance(
            &workspace,
            workspace.manifest.entry.as_str(),
            &manifest_bytes,
        )
        .expect("recapture project provenance");
        assert_ne!(
            before, after,
            "source mutation must change package provenance"
        );
        remove_temp(&root);
    }

    #[test]
    fn desktop_package_captures_and_hashes_native_adapter_source() {
        let root = temp_dir("desktop_native_adapter_provenance");
        create_project(
            root.clone(),
            "desktop_native_adapter_provenance".to_string(),
        )
        .expect("create project");
        fs::create_dir_all(root.join("native")).expect("create native source directory");
        fs::write(
            root.join("native/adapter.c"),
            b"int adapter_revision(void) { return 1; }\n",
        )
        .expect("write adapter source");
        let mut manifest: ProjectManifest =
            serde_json::from_slice(&fs::read(root.join(MANIFEST_NAME)).expect("read manifest"))
                .expect("parse manifest");
        manifest.desktop = Some(DesktopProjectManifest {
            native_adapter: DesktopNativeAdapterConfig {
                abi_version: 1,
                source: PathBuf::from("native/adapter.c"),
                system_links: DesktopSystemLinks::default(),
            },
        });
        write_manifest(&root.join(MANIFEST_NAME), &manifest).expect("write adapter manifest");
        let workspace = load_workspace(Some(&root))
            .expect("load adapter workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve adapter workspace");
        let manifest_bytes = fs::read(root.join(MANIFEST_NAME)).expect("manifest bytes");
        let before = desktop_package_project_provenance(&workspace, &manifest_bytes)
            .expect("adapter provenance");
        assert_eq!(before["native_adapter"]["abi_version"], 1);
        assert_eq!(before["native_adapter"]["source"], "native/adapter.c");

        fs::write(
            root.join("native/adapter.c"),
            b"int adapter_revision(void) { return 2; }\n",
        )
        .expect("mutate adapter source");
        let after = desktop_package_project_provenance(&workspace, &manifest_bytes)
            .expect("mutated adapter provenance");
        assert_eq!(before["project"], after["project"]);
        assert_ne!(
            before["native_adapter"]["sha256"],
            after["native_adapter"]["sha256"]
        );

        let snapshot_root = root.join("captured");
        let snapshot =
            capture_desktop_package_workspace(&workspace, &manifest_bytes, &snapshot_root)
                .expect("capture adapter workspace");
        assert_eq!(
            fs::read(snapshot.root.join("native/adapter.c")).expect("captured adapter"),
            b"int adapter_revision(void) { return 2; }\n"
        );
        remove_temp(&root);
    }

    #[test]
    fn jit_check_validates_but_does_not_compile_desktop_adapter_source() {
        let root = temp_dir("desktop_native_adapter_jit_scope");
        create_project(root.clone(), "desktop_native_adapter_jit_scope".to_string())
            .expect("create project");
        fs::create_dir_all(root.join("native")).expect("create native source directory");
        fs::write(
            root.join("native/adapter.c"),
            b"this is deliberately not valid C; JIT must ignore it\n",
        )
        .expect("write adapter source");
        let mut manifest: ProjectManifest =
            serde_json::from_slice(&fs::read(root.join(MANIFEST_NAME)).expect("read manifest"))
                .expect("parse manifest");
        manifest.manifest_version = 3;
        manifest.desktop = Some(DesktopProjectManifest {
            native_adapter: DesktopNativeAdapterConfig {
                abi_version: 1,
                source: PathBuf::from("native/adapter.c"),
                system_links: DesktopSystemLinks::default(),
            },
        });
        write_manifest(&root.join(MANIFEST_NAME), &manifest).expect("write adapter manifest");
        let workspace = load_workspace(Some(&root))
            .expect("load adapter workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve adapter workspace");
        check_workspace(&workspace).expect("JIT check ignores desktop-only C compilation");
        remove_temp(&root);
    }

    #[test]
    fn desktop_package_output_rejects_captured_input_descendants() {
        let root = temp_dir("desktop_package_output_location");
        create_project(root.clone(), "desktop_package_output_location".to_string())
            .expect("create project");
        let workspace = load_workspace(Some(&root)).expect("load generated workspace");

        validate_desktop_package_output_location(&workspace, &root.join("dist/game"))
            .expect("ordinary distribution output");
        validate_desktop_package_output_location(&workspace, &root.join("data/../dist/game"))
            .expect("normalized distribution output");
        for output in [
            root.join("assets/package"),
            root.join("data/package"),
            root.join("vendor/package"),
            root.join("src/main/package"),
        ] {
            let error = validate_desktop_package_output_location(&workspace, &output)
                .expect_err("captured input descendant must be rejected");
            assert!(
                error.contains("must not be inside captured input directory"),
                "unexpected error for {}: {error}",
                output.display()
            );
        }
        #[cfg(windows)]
        assert!(
            validate_desktop_package_output_location(&workspace, &root.join("ASSETS/package"))
                .is_err(),
            "Windows captured-input matching must be case-insensitive"
        );
        let error = package_workspace(
            &workspace,
            PackageTarget::Desktop,
            Some(Path::new("data/package")),
            true,
        )
        .expect_err("desktop package command must reject a captured-input output");
        assert!(error.contains("must not be inside captured input directory"));
        assert!(!root.join("data/.package.staging").exists());
        remove_temp(&root);
    }

    #[test]
    fn desktop_package_project_provenance_detects_network_guest_mutation() {
        let root = temp_dir("desktop_package_network_guest_provenance");
        create_project(
            root.clone(),
            "desktop_package_network_guest_provenance".to_string(),
        )
        .expect("create project");
        fs::write(
            root.join("src/guest.stasis"),
            "function main(): i32 { return 42; }\n",
        )
        .expect("write guest entry");
        let mut manifest: ProjectManifest = serde_json::from_slice(
            &fs::read(root.join(MANIFEST_NAME)).expect("read generated manifest"),
        )
        .expect("parse generated manifest");
        manifest.manifest_version = 2;
        manifest.capabilities = Some(ProjectCapabilities {
            network: true,
            ..ProjectCapabilities::default()
        });
        manifest.web = Some(WebProjectManifest {
            entry: "src/guest.stasis".to_string(),
            replay: false,
            loading_font: None,
            viewport: None,
            atlas_budget_bytes: None,
            portal: None,
        });
        write_manifest(&root.join(MANIFEST_NAME), &manifest).expect("write network manifest");
        let workspace = load_workspace(Some(&root))
            .expect("load network workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        let manifest_bytes = fs::read(root.join(MANIFEST_NAME)).expect("read manifest snapshot");
        let before = desktop_package_project_provenance(&workspace, &manifest_bytes)
            .expect("capture desktop provenance");

        fs::write(
            root.join("src/guest.stasis"),
            "function main(): i32 { return 43; }\n",
        )
        .expect("mutate guest entry");
        let after = desktop_package_project_provenance(&workspace, &manifest_bytes)
            .expect("recapture desktop provenance");

        assert_eq!(
            before["project"], after["project"],
            "host source graph must be unchanged"
        );
        assert_ne!(
            before["network_guest"], after["network_guest"],
            "guest source mutation must change desktop package provenance"
        );
        remove_temp(&root);
    }

    #[test]
    fn desktop_package_project_provenance_hashes_non_source_inputs() {
        let root = temp_dir("desktop_package_non_source_provenance");
        create_project(
            root.clone(),
            "desktop_package_non_source_provenance".to_string(),
        )
        .expect("create project");
        fs::create_dir_all(root.join("assets")).expect("create assets");
        fs::create_dir_all(root.join("data")).expect("create data");
        fs::create_dir_all(root.join("src/main")).expect("create entry support");
        fs::write(root.join("assets/marker.png"), b"asset-a").expect("write asset");
        fs::write(root.join("data/config.json"), b"data-a").expect("write data");
        fs::write(root.join("src/main/config.json"), b"support-a").expect("write entry support");
        let workspace = load_workspace(Some(&root))
            .expect("load generated workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        let manifest_bytes = fs::read(root.join(MANIFEST_NAME)).expect("read manifest snapshot");
        let before = package_project_provenance(
            &workspace,
            workspace.manifest.entry.as_str(),
            &manifest_bytes,
        )
        .expect("capture non-source provenance");

        fs::write(root.join("assets/marker.png"), b"asset-b").expect("mutate asset");
        let after_asset = package_project_provenance(
            &workspace,
            workspace.manifest.entry.as_str(),
            &manifest_bytes,
        )
        .expect("recapture asset provenance");
        assert_ne!(
            before["captured_inputs"]["assets"],
            after_asset["captured_inputs"]["assets"]
        );

        fs::write(root.join("data/config.json"), b"data-b").expect("mutate data");
        let after_data = package_project_provenance(
            &workspace,
            workspace.manifest.entry.as_str(),
            &manifest_bytes,
        )
        .expect("recapture data provenance");
        assert_ne!(
            after_asset["captured_inputs"]["data"],
            after_data["captured_inputs"]["data"]
        );

        fs::write(root.join("src/main/config.json"), b"support-b").expect("mutate entry support");
        let after_support = package_project_provenance(
            &workspace,
            workspace.manifest.entry.as_str(),
            &manifest_bytes,
        )
        .expect("recapture entry-support provenance");
        assert_ne!(
            after_data["captured_inputs"]["entry_support"],
            after_support["captured_inputs"]["entry_support"]
        );
        remove_temp(&root);
    }

    #[test]
    fn desktop_package_workspace_snapshot_isolated_from_original_source_mutation() {
        let root = temp_dir("desktop_package_workspace_snapshot");
        create_project(
            root.clone(),
            "desktop_package_workspace_snapshot".to_string(),
        )
        .expect("create project");
        fs::write(
            root.join("src/main.stasis"),
            "function main(): i32 { return 40; }\n",
        )
        .expect("write host entry");
        fs::write(
            root.join("src/guest.stasis"),
            "function main(): i32 { return 42; }\n",
        )
        .expect("write guest entry");
        fs::create_dir_all(root.join("external")).expect("create external asset directory");
        let external_asset = root.join("external/source.png");
        fs::write(&external_asset, b"captured-asset").expect("write external asset");
        fs::create_dir_all(root.join("src/main")).expect("create entry support directory");
        fs::write(
            root.join("src/main/config.json"),
            serde_json::to_vec(&json!({
                "value": 40,
                "asset": display_path(&external_asset),
            }))
            .expect("serialize entry support data"),
        )
        .expect("write entry support data");
        fs::create_dir_all(root.join("data")).expect("create project data");
        fs::write(root.join("data/package.txt"), "captured\n").expect("write project data");
        let mut manifest: ProjectManifest = serde_json::from_slice(
            &fs::read(root.join(MANIFEST_NAME)).expect("read generated manifest"),
        )
        .expect("parse generated manifest");
        manifest.manifest_version = 2;
        manifest.capabilities = Some(ProjectCapabilities {
            network: true,
            ..ProjectCapabilities::default()
        });
        manifest.web = Some(WebProjectManifest {
            entry: "src/guest.stasis".to_string(),
            replay: false,
            loading_font: None,
            viewport: None,
            atlas_budget_bytes: None,
            portal: None,
        });
        write_manifest(&root.join(MANIFEST_NAME), &manifest).expect("write network manifest");
        let workspace = load_workspace(Some(&root))
            .expect("load network workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        let manifest_bytes = fs::read(root.join(MANIFEST_NAME)).expect("read manifest snapshot");
        let snapshot_root = root.join(".desktop-source-snapshot");
        let snapshot =
            capture_desktop_package_workspace(&workspace, &manifest_bytes, &snapshot_root)
                .expect("capture desktop package workspace");
        let captured_provenance = desktop_package_project_provenance(&snapshot, &manifest_bytes)
            .expect("capture snapshot provenance");

        fs::write(
            root.join(&workspace.manifest.entry),
            "function main(): i32 { return 41; }\n",
        )
        .expect("mutate original host entry");
        fs::write(
            root.join("src/guest.stasis"),
            "function main(): i32 { return 43; }\n",
        )
        .expect("mutate original guest entry");
        fs::write(root.join("data/package.txt"), "mutated\n").expect("mutate original data");
        fs::write(root.join("src/main/config.json"), "{\"value\":41}\n")
            .expect("mutate original entry support data");
        fs::write(&external_asset, b"mutated-asset").expect("mutate original external asset");

        assert_eq!(
            desktop_package_project_provenance(&snapshot, &manifest_bytes)
                .expect("re-read snapshot provenance"),
            captured_provenance,
            "original source mutations must not alter captured package inputs"
        );
        assert_eq!(
            fs::read_to_string(snapshot.root.join("data/package.txt")).expect("read captured data"),
            "captured\n"
        );
        let captured_support: Value = serde_json::from_slice(
            &fs::read(snapshot.root.join("src/main/config.json"))
                .expect("read captured entry support data"),
        )
        .expect("parse captured entry support data");
        assert_eq!(captured_support["value"], 40);
        let captured_asset = captured_support["asset"]
            .as_str()
            .expect("captured package-relative asset path");
        assert!(captured_asset.starts_with("main/assets/external/"));
        assert!(captured_asset.ends_with("-source.png"));
        assert_eq!(
            fs::read(snapshot.root.join("src").join(captured_asset))
                .expect("read captured absolute asset"),
            b"captured-asset"
        );
        let jit = compile_workspace_jit(&snapshot).expect("compile captured workspace");
        assert_eq!(
            jit.execute_i32_noarg_by_name("main")
                .expect("execute captured host entry"),
            40,
            "the captured workspace, not the mutated original, must be compiled"
        );
        remove_temp(&root);
    }

    #[test]
    fn generated_graphical_project_has_effect_boundaries_and_checks() {
        let root = temp_dir("effect_template");
        create_project(root.clone(), "effect_template".to_string()).expect("create project");
        let agent_guide = fs::read_to_string(root.join("AGENTS.md")).expect("read agent guide");
        assert!(agent_guide.contains("Runtime-tunable values belong in feature-owned state"));
        assert!(agent_guide.contains("A field default initializes new state"));
        let architecture = fs::read_to_string(root.join(PROJECT_ARCHITECTURE_NAME))
            .expect("read project architecture");
        assert!(architecture.contains("Runtime settings belong in the state that owns them"));
        assert!(architecture.contains("ordinary compatible hot swap"));
        let source = fs::read_to_string(root.join("src/main.stasis")).expect("read source");
        assert_eq!(
            source
                .matches("function @effects(state) tick(): i32")
                .count(),
            1
        );
        assert_eq!(
            source
                .matches("function @effects(graphics) render(): i32")
                .count(),
            1
        );
        assert!(!source.contains("function @effects(state, graphics)"));
        let workspace = load_workspace(Some(&root))
            .expect("load generated workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        check_workspace(&workspace).expect("generated project checks");
        remove_temp(&root);
    }

    #[test]
    fn check_requires_declared_android_launcher_directory() {
        let root = temp_dir("check_android_launcher_directory");
        create_project(root.clone(), "check_android_launcher_directory".to_string())
            .expect("create project");
        let manifest_path = root.join(MANIFEST_NAME);
        let mut manifest: ProjectManifest =
            serde_json::from_slice(&fs::read(&manifest_path).expect("read manifest"))
                .expect("parse manifest");
        manifest.android = Some(AndroidProjectManifest {
            application_id: "com.example.game".to_string(),
            label: "Example Game".to_string(),
            orientation: "sensorLandscape".to_string(),
            version_code: 1,
            version_name: "1.0.0".to_string(),
            launcher_resources: Some("branding/android/res".to_string()),
        });
        write_manifest(&manifest_path, &manifest).expect("write Android manifest");
        let workspace = load_workspace(Some(&root))
            .expect("load Android project")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        let error = check_workspace(&workspace).expect_err("missing launcher directory must fail");
        assert!(error.contains("android.launcher_resources must name an existing directory"));
        fs::create_dir_all(root.join("branding/android/res")).expect("create launcher directory");
        check_workspace(&workspace).expect("existing launcher directory passes check");
        remove_temp(&root);
    }
    use stasis_compiler::frontend::types::TYPE_ID_U8;
    use std::collections::BTreeMap;

    #[test]
    fn release_web_index_omits_performance_hud() {
        let release = web_index_html("release-game", false, None, None);
        assert!(!release.contains("stasis-hud"));
        assert!(!release.contains("__STASIS_"));
        assert!(release.contains(r#"<h1 id="stasis-loading-title">release-game</h1>"#));
        assert!(release.contains(r#"id="stasis-loading-status">Preparing…</div>"#));
        assert!(release.contains(r#"id="stasis-loading" role="status" aria-live="polite""#));
        assert!(release.contains(
            r#"width="640" height="360" data-logical-width="640" data-logical-height="360""#
        ));

        let development = web_index_html("development-game", true, None, None);
        assert!(development.contains(r#"id="stasis-hud""#));
        assert!(development.contains(r#"aria-live="polite" aria-hidden="true" hidden"#));
        assert!(development.contains("#stasis-hud[hidden] { display: none !important; }"));
        assert!(development.contains(r#"<h1 id="stasis-loading-title">development-game</h1>"#));
        for html in [&release, &development] {
            assert!(!html.contains("__STASIS_"));
            assert!(html.contains("#stasis-error { position: absolute;"));
            assert!(html.contains("inset: 0; margin: 0;"));
            assert!(html.contains("white-space: pre-wrap;"));
            assert!(html.contains("#stasis-error:empty { display: none; }"));
        }
    }

    #[test]
    fn sheep_herder_web_index_starts_with_authored_viewport() {
        let html = web_index_html(
            "sheep-herder",
            false,
            None,
            Some(WebViewportManifest {
                width: 1600,
                height: 900,
            }),
        );
        assert!(html.contains(
            r#"width="640" height="360" data-logical-width="1600" data-logical-height="900""#
        ));
        assert!(!html.contains("__STASIS_"));
    }

    #[test]
    fn web_package_propagates_sheep_herder_viewport_to_startup_html() {
        let root = temp_dir("sheep_herder_web_viewport");
        fs::create_dir_all(root.join("src")).expect("source directory");
        fs::write(
            root.join("src/main.stasis"),
            concat!(
                "function main(): i32 { return 0; }\n",
                "function tick(): i32 { return 0; }\n",
                "function render(): i32 { return 0; }\n"
            ),
        )
        .expect("entry source");
        let mut manifest = ProjectManifest::new("sheep_herder".to_string());
        manifest.web = Some(WebProjectManifest {
            entry: String::new(),
            replay: false,
            loading_font: None,
            viewport: Some(WebViewportManifest {
                width: 1600,
                height: 900,
            }),
            atlas_budget_bytes: None,
            portal: None,
        });
        write_manifest(&root.join(MANIFEST_NAME), &manifest).expect("write project manifest");
        let workspace = Workspace {
            root: root.clone(),
            manifest,
            resolved_settings: Some(
                project_settings::resolve(None, CanonicalTarget::Web, true)
                    .expect("resolve test project settings"),
            ),
        };
        let output = root.join("dist/sheep-herder-web");

        package_web_workspace(&workspace, &output, true).expect("package web workspace");

        let html = fs::read_to_string(output.join("index.html")).expect("packaged web index");
        assert!(html.contains(
            r#"width="640" height="360" data-logical-width="1600" data-logical-height="900""#
        ));
        assert!(!html.contains("__STASIS_"));
        remove_temp(&root);
    }

    #[test]
    fn release_web_package_emits_replay_snapshot_only_when_replay_is_enabled() {
        let package = |name: &str, replay: bool, development_build: bool| {
            let root = temp_dir(name);
            fs::create_dir_all(root.join("src")).expect("source directory");
            fs::write(
                root.join("src/main.stasis"),
                concat!(
                    "global score: i32;\n",
                    "struct Board { cells: i32[4]; }\n",
                    "global board: Board;\n",
                    "function main(): i32 { return 0; }\n",
                    "function tick(): i32 { score += 1; board.cells[1] = score; return 0; }\n",
                    "function render(): i32 { return score + board.cells[1]; }\n"
                ),
            )
            .expect("entry source");
            let mut manifest = ProjectManifest::new(name.to_string());
            manifest.web = Some(WebProjectManifest {
                entry: String::new(),
                replay,
                loading_font: None,
                viewport: None,
                atlas_budget_bytes: None,
                portal: None,
            });
            write_manifest(&root.join(MANIFEST_NAME), &manifest).expect("write project manifest");
            let workspace = Workspace {
                root: root.clone(),
                manifest,
                resolved_settings: Some(
                    project_settings::resolve(None, CanonicalTarget::Web, true)
                        .expect("resolve test project settings"),
                ),
            };
            let output = root.join("dist/web");
            package_web_workspace(&workspace, &output, development_build)
                .expect("package web workspace");
            let wasm = fs::read(output.join("game.wasm")).expect("packaged game.wasm");
            remove_temp(&root);
            let name = b"stasis_replay_state_snapshot_write";
            wasm.windows(name.len()).any(|window| window == name)
        };
        assert!(!package("replay_snapshot_release_off", false, false));
        assert!(package("replay_snapshot_release_on", true, false));
        assert!(package("replay_snapshot_development", false, true));
    }

    #[test]
    fn desktop_network_guest_staging_reuses_the_declared_web_entry_bundle() {
        let root = temp_dir("desktop_network_guest");
        fs::create_dir_all(root.join("src")).expect("source directory");
        // Match load_workspace: Windows temp paths can use a different spelling
        // than the canonical source paths passed to the compiler.
        let root = canonical_workspace_root(&root).expect("canonical workspace root");
        fs::write(
            root.join("src/guest.stasis"),
            concat!(
                "function main(): i32 { return 0; }\n",
                "function tick(): i32 { return 0; }\n",
                "function render(): i32 { return 0; }\n"
            ),
        )
        .expect("guest entry source");
        let mut manifest = ProjectManifest::new("network_guest".to_string());
        manifest.manifest_version = 2;
        manifest.capabilities = Some(ProjectCapabilities {
            network: true,
            ..ProjectCapabilities::default()
        });
        manifest.web = Some(WebProjectManifest {
            entry: "src/guest.stasis".to_string(),
            replay: false,
            loading_font: None,
            viewport: None,
            atlas_budget_bytes: None,
            portal: None,
        });
        write_manifest(&root.join(MANIFEST_NAME), &manifest).expect("write project manifest");
        let workspace = Workspace {
            root: root.clone(),
            manifest,
            resolved_settings: Some(
                project_settings::resolve(None, CanonicalTarget::Web, true)
                    .expect("resolve test project settings"),
            ),
        };
        let staging = root.join("desktop-stage");
        fs::create_dir_all(&staging).expect("desktop staging directory");

        stage_desktop_network_guest(&workspace, &staging, true)
            .expect("stage desktop browser guest");

        let encoded = fs::read(staging.join("network_guest.bundle")).expect("guest bundle");
        let bundle = stasis_network::StaticBundle::decode(&encoded).expect("decode guest bundle");
        for path in ["index.html", "game.js", "game.wasm"] {
            assert!(bundle.get(path).is_some(), "missing bundled {path}");
        }
        assert!(staging.join("network_guest.bundle.json").is_file());
        assert!(!staging.join(".network-web").exists());
        remove_temp(&root);
    }

    #[test]
    fn configured_web_loading_font_is_preloaded_and_used_by_shell() {
        let font_url = "assets/fonts/ui.ttf?hash=0123456789abcdef";
        let html = web_index_html("font-game", false, Some(font_url), None);
        assert!(html.contains(
            r#"<link rel="preload" href="assets/fonts/ui.ttf?hash=0123456789abcdef" as="font" type="font/ttf" crossorigin>"#
        ));
        assert!(html.contains(
            r#"@font-face { font-family: "StasisLoadingFont"; src: url("assets/fonts/ui.ttf?hash=0123456789abcdef") format("truetype");"#
        ));
        assert!(
            html.contains(r#"font-family: "StasisLoadingFont", Georgia, "Times New Roman", serif"#)
        );
        assert!(!html.contains("__STASIS_"));
    }

    #[test]
    fn network_guest_bundle_includes_staged_font_license_notices() {
        let root = temp_dir("network_guest_font_license");
        let license_root = root.join("font_licenses");
        fs::create_dir_all(&license_root).expect("license directory");
        let notice_name = format!("{}.txt", "a".repeat(64));
        fs::write(license_root.join(&notice_name), b"font license\n").expect("license notice");
        let mut files = Vec::new();

        append_staged_font_license_files(&root, &mut files).expect("append license notice");
        let bundle = stasis_network::StaticBundle::new(files).expect("network guest bundle");
        let notice = bundle
            .get(&format!("font_licenses/{notice_name}"))
            .expect("bundled license notice");

        assert_eq!(notice.mime, "text/plain; charset=utf-8");
        assert_eq!(notice.bytes, b"font license\n");
        remove_temp(&root);
    }

    #[test]
    fn opted_in_loading_font_is_added_to_an_inferred_asset_manifest() {
        let root = temp_dir("inferred_loading_font");
        fs::create_dir_all(root.join("assets/fonts")).expect("font directory");
        fs::write(root.join("assets/fonts/ui.ttf"), b"font bytes").expect("font fixture");
        fs::write(root.join("assets/fonts/LICENSE.txt"), b"font license").expect("license fixture");
        let root = canonical_workspace_root(&root).expect("canonical workspace root");
        let mut manifest = ProjectManifest::new("inferred-font".to_string());
        manifest.web = Some(WebProjectManifest {
            entry: "src/main.stasis".to_string(),
            replay: false,
            loading_font: Some("assets/fonts/ui.ttf".to_string()),
            viewport: None,
            atlas_budget_bytes: None,
            portal: None,
        });
        manifest.release = Some(ReleaseProjectManifest {
            font_subsetting: Some(crate::release_assets::ReleaseFontSubsettingManifest {
                fonts: vec![crate::release_assets::ReleaseFontSubsetEntry {
                    path: "assets/fonts/ui.ttf".to_string(),
                    license_path: "assets/fonts/LICENSE.txt".to_string(),
                    modification_permitted: true,
                    reserved_names: Vec::new(),
                    replacement_family: None,
                }],
            }),
        });
        let workspace = Workspace {
            root: root.clone(),
            manifest,
            resolved_settings: None,
        };
        let mut retained =
            resolve_project_asset_paths(&root, &BTreeSet::new(), AssetLimits::default())
                .expect("empty inferred manifest");

        retain_opted_in_web_loading_font(&workspace, &mut retained, "assets/fonts/ui.ttf")
            .expect("retain loading font");

        assert_eq!(retained.assets.len(), 1);
        assert_eq!(retained.assets[0].entry.path, "assets/fonts/ui.ttf");
        let staging = root.join("stage");
        stasis_assets::prepare_asset_bundle(&retained, &staging, root.join("cache"))
            .expect("prepare inferred font bundle");
        let prepared: serde_json::Value = serde_json::from_slice(
            &fs::read(staging.join(DEFAULT_ASSET_MANIFEST_PATH)).expect("prepared manifest"),
        )
        .expect("decode prepared manifest");
        assert_eq!(prepared["assets"][0]["path"], "assets/fonts/ui.ttf");
        remove_temp(&root);
    }

    #[test]
    fn opted_in_loading_font_is_inferred_when_authored_manifest_omits_it() {
        let root = temp_dir("authored_manifest_missing_loading_font");
        fs::create_dir_all(root.join("assets/fonts")).expect("font directory");
        fs::write(root.join("assets/fonts/ui.ttf"), b"loading font bytes")
            .expect("loading font fixture");
        fs::write(root.join("assets/fonts/other.ttf"), b"authored font bytes")
            .expect("authored font fixture");
        fs::write(root.join("assets/fonts/LICENSE.txt"), b"font license").expect("license fixture");
        let authored_sha = stasis_assets::sha256_bytes(b"authored font bytes");
        let authored = json!({
            "schema": "stasis-assets",
            "version": 2,
            "assets": [{
                "id": "authored-font",
                "path": "assets/fonts/other.ttf",
                "content_sha256": authored_sha,
                "format": {"kind": "font", "encoding": "ttf"},
                "dependencies": []
            }]
        });
        fs::write(
            root.join(DEFAULT_ASSET_MANIFEST_PATH),
            serde_json::to_vec_pretty(&authored).expect("encode authored manifest"),
        )
        .expect("authored manifest fixture");
        let root = canonical_workspace_root(&root).expect("canonical workspace root");
        let mut manifest = ProjectManifest::new("authored-font".to_string());
        manifest.web = Some(WebProjectManifest {
            entry: "src/main.stasis".to_string(),
            replay: false,
            loading_font: Some("assets/fonts/ui.ttf".to_string()),
            viewport: None,
            atlas_budget_bytes: None,
            portal: None,
        });
        manifest.release = Some(ReleaseProjectManifest {
            font_subsetting: Some(crate::release_assets::ReleaseFontSubsettingManifest {
                fonts: vec![crate::release_assets::ReleaseFontSubsetEntry {
                    path: "assets/fonts/ui.ttf".to_string(),
                    license_path: "assets/fonts/LICENSE.txt".to_string(),
                    modification_permitted: true,
                    reserved_names: Vec::new(),
                    replacement_family: None,
                }],
            }),
        });
        let workspace = Workspace {
            root: root.clone(),
            manifest,
            resolved_settings: None,
        };
        let mut retained =
            load_project_asset_manifest(&root, AssetLimits::default()).expect("authored manifest");

        retain_opted_in_web_loading_font(&workspace, &mut retained, "assets/fonts/ui.ttf")
            .expect("infer omitted loading font");

        assert_eq!(retained.assets.len(), 2);
        assert!(retained
            .assets
            .iter()
            .any(|asset| asset.entry.id == "authored-font"));
        assert!(retained
            .assets
            .iter()
            .any(|asset| asset.entry.path == "assets/fonts/ui.ttf"));
        let staging = root.join("stage");
        stasis_assets::prepare_asset_bundle(&retained, &staging, root.join("cache"))
            .expect("prepare combined bundle");
        let prepared: serde_json::Value = serde_json::from_slice(
            &fs::read(staging.join(DEFAULT_ASSET_MANIFEST_PATH)).expect("prepared manifest"),
        )
        .expect("decode prepared manifest");
        assert_eq!(prepared["assets"].as_array().expect("asset array").len(), 2);
        remove_temp(&root);
    }

    #[test]
    fn check_rejects_an_opted_in_missing_release_font() {
        let root = temp_dir("check_missing_release_font");
        fs::create_dir_all(root.join("assets/fonts")).expect("font directory");
        fs::write(root.join("assets/fonts/LICENSE.txt"), b"font license").expect("license fixture");
        let root = canonical_workspace_root(&root).expect("canonical workspace root");
        let mut manifest = ProjectManifest::new("missing-font".to_string());
        manifest.release = Some(ReleaseProjectManifest {
            font_subsetting: Some(crate::release_assets::ReleaseFontSubsettingManifest {
                fonts: vec![crate::release_assets::ReleaseFontSubsetEntry {
                    path: "assets/fonts/missing.ttf".to_string(),
                    license_path: "assets/fonts/LICENSE.txt".to_string(),
                    modification_permitted: true,
                    reserved_names: Vec::new(),
                    replacement_family: None,
                }],
            }),
        });
        let workspace = Workspace {
            root: root.clone(),
            manifest,
            resolved_settings: None,
        };

        let error = check_workspace(&workspace).expect_err("missing release font must fail check");

        assert!(error.contains("assets/fonts/missing.ttf"), "{error}");
        remove_temp(&root);
    }

    #[test]
    fn web_loading_font_paths_accept_rooted_assets_and_reject_escape() {
        assert_eq!(
            normalize_web_loading_font_path("/assets/fonts/ui.ttf").unwrap(),
            "assets/fonts/ui.ttf"
        );
        assert_eq!(
            normalize_web_loading_font_path("assets/fonts/ui.woff2").unwrap(),
            "assets/fonts/ui.woff2"
        );
        for path in [
            "../assets/fonts/ui.ttf",
            "assets/../outside.ttf",
            "assets/fonts/ui.txt",
            "fonts/ui.ttf",
            "assets/fonts\\ui.ttf",
        ] {
            assert!(
                normalize_web_loading_font_path(path).is_err(),
                "accepted invalid web loading font path {path}"
            );
        }
    }

    #[test]
    fn web_package_source_paths_match_workshop_normalization() {
        assert_eq!(
            normalize_web_package_source_path("./src/./main.stasis"),
            "src/main.stasis"
        );
        assert_eq!(
            normalize_web_package_source_path("src\\main.stasis"),
            "src/main.stasis"
        );
    }

    #[test]
    fn sprite_asset_tasks_survive_audio_feature_stripping() {
        let runtime = strip_web_runtime_feature(WEB_RUNTIME_JS, "audio", false);
        assert!(runtime.contains("const assetTasks = new Map()"));
        assert!(runtime.contains("const requestSprite = (path, width, height) =>"));
        assert!(runtime.contains("const releaseSprite = handle =>"));
        assert!(runtime.contains("stasis_jit_asset_request_sprite"));
        assert!(runtime.contains("stasis_jit_asset_task_poll"));
        assert!(runtime.contains("stasis_jit_gfx_release_sprite"));
        assert!(!runtime.contains("const requestAudio = path =>"));
        assert!(!runtime.contains("stasis_jit_asset_request_audio"));
        assert!(!runtime.contains("let audioContext"));
        assert!(!runtime.contains("@stasis-feature audio"));
    }

    #[test]
    fn web_draw_checks_context_without_polling_gl_errors() {
        let draw = WEB_RUNTIME_JS
            .split("const draw = (values, count, texture) => {")
            .nth(1)
            .expect("WebGL draw function")
            .split("return (gpuBatcher = {")
            .next()
            .expect("end of WebGL draw function");
        assert!(draw.contains("failIfLost();"));
        assert!(!draw.contains("failIfBad();"));
        assert!(!draw.contains("getError"));

        let upload = WEB_RUNTIME_JS
            .split("const uploadAtlasEntry = ")
            .nth(1)
            .expect("WebGL atlas upload function")
            .split("const atlasFor = ")
            .next()
            .expect("end of WebGL atlas upload function");
        assert!(upload.contains("gl.texSubImage2D"));
        assert!(upload.contains("drainPendingErrors();"));
        assert!(upload.contains("failIfBad();"));

        let allocation = WEB_RUNTIME_JS
            .split("const createAtlasPage = (size, domain = \"sprite\") => {")
            .nth(1)
            .and_then(|source| source.split("const deleteAtlasPage = page =>").next())
            .expect("WebGL atlas allocation function");
        assert!(allocation.contains("drainPendingErrors();"));
        assert!(allocation.contains("gl.texImage2D"));
        assert_eq!(WEB_RUNTIME_JS.matches("drainPendingErrors();").count(), 5);
        // Scene creation, geometry publication and instance buffer growth check
        // allocations. Reusing the buffers must not add any query to a 2D draw.
        let flat = strip_web_runtime_imports(WEB_RUNTIME_JS, &BTreeSet::new()).unwrap();
        assert_eq!(flat.matches("failIfBad();").count(), 5);
        assert_eq!(WEB_RUNTIME_JS.matches("failIfBad();").count(), 8);
        assert_eq!(WEB_RUNTIME_JS.matches("gl.getError()").count(), 2);
    }

    #[test]
    fn release_web_runtime_keeps_only_required_host_interop() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/windows_launch_smoke");
        let workspace = load_workspace(Some(&root)).expect("load web sample workspace");
        let source_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let entry = Path::new("tests/stasis/seams/asset_extern_abi_probe.stasis");
        let files =
            load_workshop_edit_workspace(&source_root, entry).expect("load asset ABI sample files");
        let files = workshop_reachable_files(&files, entry).expect("prune asset ABI sample files");
        let mut process = WasmProcess::new();
        process
            .set_project_root(display_path(&source_root))
            .expect("set web sample root");
        process.set_required_emit_roots(&["main".to_string()]);
        for file in files {
            process.upsert_file(source_root.join(file.path).to_string_lossy(), file.source);
        }
        process.compile().expect("compile web sample");

        let release = web_runtime_config(&workspace, &process, false, false);
        let replay_release = web_runtime_config(&workspace, &process, false, true);
        let development = web_runtime_config(&workspace, &process, true, false);
        let full_replay = &replay_release["replayCompatibility"];
        assert_eq!(full_replay["schema"], "stasis.replay_compatibility.v1");
        assert_eq!(full_replay["support"], "metadata_only");
        assert_eq!(full_replay["state_snapshot"]["support"], "canonical_bytes");
        assert_eq!(&development["replayCompatibility"], full_replay);
        assert_eq!(
            release["replayCompatibility"],
            json!({
                "schema": full_replay["schema"],
                "host_frame_schema_version": full_replay["host_frame_schema_version"],
                "observed_i32": full_replay["observed_i32"],
                "observed_f32": full_replay["observed_f32"],
            })
        );
        // Text runs pass field addresses, so no struct view table ships.
        assert!(release.get("views").is_none());
        let release_memory = release["memory"].as_object().expect("release memory");
        assert!(release_memory
            .iter()
            .all(
                |(path, layout)| WEB_RUNTIME_BUFFERS.contains(&path.as_str())
                    || WEB_HOST_GLOBALS.contains(&path.as_str())
                    || (process
                        .imported_symbols()
                        .contains("stasis_jit_text_run_replace")
                        && layout["byte_backed"].as_bool() == Some(true))
            ));
        // The host reads exported Wasm globals or memory offsets, never a globals table.
        assert!(release.get("globals").is_none());

        assert!(development.get("views").is_none());
        assert!(development.get("globals").is_none());
        assert!(development.get("memory").is_some());
        assert!(
            serde_json::to_vec(&release)
                .expect("encode release runtime")
                .len()
                < serde_json::to_vec(&development)
                    .expect("encode development runtime")
                    .len()
        );
    }

    #[test]
    fn release_web_runtime_retains_hashed_u8_layouts_for_memcpy() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/windows_launch_smoke");
        let workspace = load_workspace(Some(&root)).expect("load web sample workspace");
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&[
            "main".to_string(),
            "tick".to_string(),
            "render".to_string(),
        ]);
        process.upsert_file(
            "memcpy.stasis",
            "extern function sys_memcpy_u8(dst: u8[], dst_index: i32, src: u8[], src_index: i32, count: i32): void; global source: u8[4]; global destination: u8[4]; global source_utf8: utf8[4]; global destination_ascii: ascii[4]; global scratch: u8[2]; global unrelated: i32[4]; function main(): i32 { source[0] = 65; source_utf8[0] = 66; sys_memcpy_u8(destination, 0, source, 0, 4); sys_memcpy_u8(destination_ascii, 0, source_utf8, 0, 1); return destination[0]; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process.compile().expect("compile web memcpy fixture");
        assert!(!process.imported_symbols().contains("sys_memcpy_u8"));
        assert!(process.copies_bytes());

        let release = web_runtime_config(&workspace, &process, false, false);
        let memory = release["memory"].as_object().expect("release memory");
        for path in ["source", "destination", "scratch"] {
            let layout = memory
                .get(path)
                .unwrap_or_else(|| panic!("release omitted u8 layout {path}"));
            assert_eq!(layout["type_id"], json!(TYPE_ID_U8));
        }
        for path in ["source_utf8", "destination_ascii"] {
            let layout = memory
                .get(path)
                .unwrap_or_else(|| panic!("release omitted byte-backed layout {path}"));
            assert_eq!(layout["byte_backed"], json!(true));
        }
        assert!(!memory.contains_key("unrelated"));

        let runtime = link_web_runtime(&process, false, false, false, false, false)
            .expect("link Web runtime");
        assert!(!runtime.contains("sysMemcpyU8"));
    }

    #[test]
    fn release_web_runtime_retains_layouts_for_direct_collection_host_calls() {
        let runtime_config = || {
            json!({
                "memory": {
                    "text": { "byte_backed": true, "type_id": TYPE_ID_U8 },
                    "samples": { "byte_backed": false, "type_id": TYPE_ID_F32 },
                    "unrelated": { "byte_backed": false, "type_id": TYPE_ID_I32 },
                },
            })
        };

        for symbol in [
            "stasis_jit_storage_load_ascii",
            "stasis_jit_storage_save_ascii",
            "stasis_jit_clipboard_load_ascii",
            "stasis_jit_clipboard_save_ascii",
        ] {
            let mut config = runtime_config();
            prune_release_web_runtime_config(&mut config, &BTreeSet::from([symbol.to_string()]));
            let memory = config["memory"].as_object().expect("release memory");
            assert!(memory.contains_key("text"), "{symbol} omitted ASCII memory");
            assert!(!memory.contains_key("samples"));
            assert!(!memory.contains_key("unrelated"));
        }

        for symbol in [
            "audio_push_f32_interleaved",
            "stasis_jit_audio_push_f32_interleaved",
        ] {
            let mut config = runtime_config();
            prune_release_web_runtime_config(&mut config, &BTreeSet::from([symbol.to_string()]));
            let memory = config["memory"].as_object().expect("release memory");
            assert!(
                memory.contains_key("samples"),
                "{symbol} omitted f32 sample memory"
            );
            assert!(!memory.contains_key("text"));
            assert!(!memory.contains_key("unrelated"));
        }

        // Published pixels read guest u8 indices and i32 palettes or colors.
        let mut config = runtime_config();
        prune_release_web_runtime_config(
            &mut config,
            &BTreeSet::from(["stasis_jit_sprite_from_indexed".to_string()]),
        );
        let memory = config["memory"].as_object().expect("release memory");
        assert!(memory.contains_key("text") && memory.contains_key("unrelated"));
        assert!(!memory.contains_key("samples"));
        let mut config = runtime_config();
        prune_release_web_runtime_config(
            &mut config,
            &BTreeSet::from(["stasis_jit_sprite_from_rgba".to_string()]),
        );
        let memory = config["memory"].as_object().expect("release memory");
        assert!(memory.contains_key("unrelated"));
        assert!(!memory.contains_key("text") && !memory.contains_key("samples"));
    }

    #[test]
    fn release_web_runtime_retains_dynamic_text_length_metadata() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/windows_launch_smoke");
        let workspace = load_workspace(Some(&root)).expect("load web sample workspace");
        let mut process = WasmProcess::new();
        let source_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        process
            .set_project_root(display_path(&source_root))
            .expect("set compiler-owned graphics project root");
        process.set_required_emit_roots(&[
            "main".to_string(),
            "tick".to_string(),
            "render".to_string(),
        ]);
        process.upsert_file(
            "tests/stasis/compiler/dynamic_text_release.stasis",
            "import \"../../../src/stdlib/graphics.stasis\"; global run: TextRun; global text: utf8[8]; function main(): i32 { text[0] = 65; text.length = 1; if (run.replace_text_from(1, text)) { return 1; } return 0; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process.compile().expect("compile Web dynamic text fixture");
        assert!(process
            .imported_symbols()
            .contains("stasis_jit_text_run_replace"));

        let release = web_runtime_config(&workspace, &process, false, false);
        assert_eq!(release["memory"]["text"]["byte_backed"], json!(true));
    }

    #[test]
    fn release_web_runtime_retains_external_url_text_and_import() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/windows_launch_smoke");
        let workspace = load_workspace(Some(&root)).expect("load web sample workspace");
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".to_string()]);
        process.upsert_file(
            "external_url.stasis",
            "function @extern(\"stasis_jit_open_external_url\") open_external_url_raw(url: string): i32; global url: utf8[64]; function main(): i32 { url.length = 0; return open_external_url_raw(url); }",
        );
        process.compile().expect("compile Web external URL fixture");
        assert!(process
            .imported_symbols()
            .contains("stasis_jit_open_external_url"));

        let release = web_runtime_config(&workspace, &process, false, false);
        assert_eq!(release["memory"]["url"]["byte_backed"], json!(true));
        let runtime = link_web_runtime(&process, false, false, false, false, false)
            .expect("link Web runtime");
        assert!(runtime.contains("stasis_jit_open_external_url: openExternalUrl"));
    }

    #[test]
    fn web_scene_renderer_is_linked_only_for_reachable_scene_imports() {
        let compile = |render: &str| {
            let mut process = WasmProcess::new();
            process
                .set_project_root(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../..")
                        .to_string_lossy(),
                )
                .expect("repository root");
            process.set_required_emit_roots(&["main".to_string(), "render".to_string()]);
            process.upsert_file(
                "scene_pruning.stasis",
                format!(
                    r#"import "src/stdlib/graphics3d.stasis";
                       global scene: Scene3D<1, 1, 1>;
                       global camera: Camera3D;
                       function main(): i32 {{ return 0; }}
                       function render(): i32 {{ {render} return 0; }}"#
                ),
            );
            process.compile().expect("compile scene fixture");
            process
        };
        let unused = compile("clear(0.0, 0.0, 0.0, 1.0);");
        let live = compile(
            "camera.pixels_per_unit = 16.0; scene.begin_scene(camera); if (!scene.end_scene(64, 64)) { return 1; }",
        );
        for development in [false, true] {
            let flat = link_web_runtime(&unused, false, false, development, false, false).unwrap();
            let scene = link_web_runtime(&live, false, false, development, false, false).unwrap();
            for symbol in [
                "stasis_jit_scene3d",
                "sceneGeneration",
                "scenePrograms",
                "gl.DEPTH_TEST",
                "gl.createFramebuffer",
                "renderScene3d",
            ] {
                assert!(scene.contains(symbol), "missing linked feature {symbol}");
                assert!(!flat.contains(symbol), "unused feature leaked {symbol}");
            }
        }
    }

    #[test]
    fn web_runtime_import_markers_follow_imports_and_reject_malformed_layout() {
        let source = "before\n// @stasis-import web_input_axis begin\naxis\n// @stasis-import web_input_axis end\nmiddle\n// @stasis-import web_input_fire begin\nfire\n// @stasis-import web_input_fire end\nafter";
        let imports = BTreeSet::from(["web_input_fire".to_string()]);
        let stripped = strip_web_runtime_imports(source, &imports).expect("strip imports");
        assert_eq!(stripped, "before\nmiddle\nfire\nafter");

        let runtime = strip_web_runtime_imports(WEB_RUNTIME_JS, &imports)
            .expect("strip optional imports from runtime");
        assert!(runtime.contains("web_input_fire: () =>"));
        assert!(!runtime.contains("web_input_axis: () =>"));
        assert!(!runtime.contains("@stasis-import"));

        for malformed in [
            "// @stasis-import a begin\n// @stasis-import b begin\nvalue",
            "// @stasis-import a begin\nvalue\n// @stasis-import b end",
            "// @stasis-import a end",
            "// @stasis-import a begin\nvalue",
        ] {
            assert!(
                strip_web_runtime_imports(malformed, &BTreeSet::new()).is_err(),
                "accepted malformed marker layout: {malformed}"
            );
        }
    }

    #[test]
    fn release_web_runtime_retains_typed_layouts_for_memcpy() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/windows_launch_smoke");
        let workspace = load_workspace(Some(&root)).expect("load web sample workspace");
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&[
            "main".to_string(),
            "tick".to_string(),
            "render".to_string(),
        ]);
        process.upsert_file(
            "typed_memcpy.stasis",
            "extern function sys_memcpy_i32(dst: i32[], dst_index: i32, src: i32[], src_index: i32, count: i32): void; extern function sys_memcpy_f32(dst: f32[], dst_index: i32, src: f32[], src_index: i32, count: i32): void; global i32_source: i32[4]; global i32_destination: i32[4]; global i32_scratch: i32[2]; global f32_source: f32[4]; global f32_destination: f32[4]; global f32_scratch: f32[2]; global unrelated: u8[4]; function main(): i32 { i32_source[0] = 41; f32_source[0] = 1.0; sys_memcpy_i32(i32_destination, 0, i32_source, 0, 4); sys_memcpy_f32(f32_destination, 0, f32_source, 0, 4); return i32_destination[0]; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process.compile().expect("compile typed web memcpy fixture");
        assert!(process.imported_symbols().contains("sys_memcpy_i32"));
        assert!(process.imported_symbols().contains("sys_memcpy_f32"));

        let release = web_runtime_config(&workspace, &process, false, false);
        let memory = release["memory"].as_object().expect("release memory");
        for (paths, type_id) in [
            (
                ["i32_source", "i32_destination", "i32_scratch"],
                TYPE_ID_I32,
            ),
            (
                ["f32_source", "f32_destination", "f32_scratch"],
                TYPE_ID_F32,
            ),
        ] {
            for path in paths {
                let layout = memory
                    .get(path)
                    .unwrap_or_else(|| panic!("release omitted typed layout {path}"));
                assert_eq!(layout["type_id"], json!(type_id));
                assert_eq!(
                    layout["offset"],
                    json!(
                        process
                            .memory_layout()
                            .get(path)
                            .expect("typed layout")
                            .offset
                    )
                );
            }
        }
        assert!(!memory.contains_key("unrelated"));
    }

    #[test]
    fn successful_live_runner_allows_terminal_acknowledgement_to_finish() {
        let terminal = thread::spawn(|| {
            thread::sleep(Duration::from_millis(25));
            Ok(())
        });
        assert!(wait_for_live_terminal_shutdown(&terminal, true));
        terminal
            .join()
            .expect("join terminal")
            .expect("terminal result");
    }

    #[test]
    fn web_network_runtime_is_feature_stripped_for_normal_games() {
        let stripped = strip_web_runtime_feature(WEB_RUNTIME_JS, "network", false);
        assert!(!stripped.contains("stasis_web_network_connect"));
        assert!(!stripped.contains("stasis_web_network_checkpoint"));
        let linked = strip_web_runtime_feature(WEB_RUNTIME_JS, "network", true);
        assert!(linked.contains("stasis_web_network_connect"));
        assert!(linked.contains("stasis_web_network_checkpoint"));
    }

    #[test]
    fn inspect_exposes_compiler_function_data_flow() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/function_data_flow");
        let workspace = load_workspace(Some(&root))
            .expect("load sample workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        let result = inspect_workspace(&workspace, &[], MAX_STATE_SNAPSHOT_BYTES as u64)
            .expect("inspect sample workspace");
        let functions = result.data["function_data_flow"]["functions"]
            .as_array()
            .expect("data-flow functions");
        let tick = functions
            .iter()
            .find(|summary| summary["function"] == "tick")
            .expect("tick summary");

        assert_eq!(
            tick["schema_version"],
            stasis_compiler::data_flow::FUNCTION_DATA_FLOW_SCHEMA_VERSION
        );
        assert_eq!(tick["file"], "src/main.stasis");
        assert_eq!(
            tick["signature_hash"]
                .as_str()
                .expect("signature hash")
                .len(),
            16
        );
        assert_eq!(tick["direct"]["calls"], json!(["sum_enemy_health"]));
        assert_eq!(tick["direct"]["host_calls"], json!(["print_i32"]));
        assert_eq!(tick["direct"]["bounded_iterations"][0]["max_iterations"], 3);
        assert!(result.human.contains("function data flow:"));
    }

    #[test]
    fn invalid_interactive_command_does_not_poison_terminal_buffer() {
        let mut terminal = TerminalBuffer::new();
        assert_eq!(
            terminal.feed_line("view render"),
            Err("unknown live command 'view'; use :help".to_string())
        );
        let TerminalInput::Request(request) = terminal
            .feed_line(":status")
            .expect("valid command after invalid input")
        else {
            panic!("expected status request")
        };
        assert_eq!(request.command, LiveCommand::Status);
    }

    #[test]
    fn human_palette_output_reports_bounded_truncation() {
        let response = LiveResponse::success(
            9,
            44,
            "palette",
            json!({
                "replacement_start": 0,
                "replacement_end": 2,
                "page": 0,
                "truncated": true,
                "items": [{"text": "tick", "kind": "function", "detail": "tick(): i32"}]
            }),
        );
        assert_eq!(
            format_live_response(&response),
            "tick  function  tick(): i32\n... more matches; keep typing"
        );
        let bounded = LiveResponse::success(
            10,
            45,
            "palette",
            json!({"items": [{"text": "x".repeat(1024), "kind": "function", "detail": "x"}]}),
        )
        .bounded(256);
        assert_eq!(
            format_live_response(&bounded),
            "completion response exceeded the output bound; narrow the query"
        );
    }

    #[test]
    fn human_live_output_formats_scalars_without_json_envelopes() {
        let response = LiveResponse::success(
            7,
            42,
            "inspection",
            json!({
                "path": "player.score",
                "static_type": "i32",
                "value": {"type": "i32", "value": 12}
            }),
        );
        assert_eq!(format_live_response(&response), "player.score: i32 = 12");
    }

    #[test]
    fn human_live_output_formats_shared_language_queries() {
        let diagnostics = LiveResponse::success(8, 42, "diagnostics", json!({"diagnostics": []}));
        assert_eq!(
            format_live_response(&diagnostics),
            "no compiler diagnostics"
        );

        let hover = LiveResponse::success(
            9,
            43,
            "hover",
            json!({"hover": {
                "symbol": "score",
                "type_name": "i32",
                "live_value": "12 (tick 43)"
            }}),
        );
        assert_eq!(format_live_response(&hover), "score: i32 = 12 (tick 43)");

        let definition = LiveResponse::success(
            10,
            43,
            "definition",
            json!({"locations": [{
                "file": "src/main.stasis",
                "start": 7,
                "end": 12
            }]}),
        );
        assert_eq!(format_live_response(&definition), "src/main.stasis:7..12");

        let rename = LiveResponse::success(
            11,
            43,
            "rename_preview",
            json!({
                "old_name": "score",
                "new_name": "points",
                "edits": [{"file": "src/main.stasis"}, {"file": "src/ui.stasis"}]
            }),
        );
        assert_eq!(
            format_live_response(&rename),
            "rename score -> points (2 validated edit(s))"
        );

        let organize = LiveResponse::success(
            12,
            43,
            "code_actions",
            json!({"actions": [{
                "title": "Organize Stasis imports",
                "edits": [{"file": "src/main.stasis"}]
            }]}),
        );
        assert_eq!(
            format_live_response(&organize),
            "Organize Stasis imports (1 edit(s), preview only)"
        );

        let inlays = LiveResponse::success(
            13,
            43,
            "inlay_hints",
            json!({
                "file": "src/main.stasis",
                "hints": [{
                    "kind": "type",
                    "start": 21,
                    "end": 26,
                    "label": ": i32"
                }]
            }),
        );
        assert_eq!(
            format_live_response(&inlays),
            "type @ src/main.stasis:21..26 : i32"
        );
    }

    #[test]
    fn human_live_output_formats_references_and_validation_evidence() {
        let references = LiveResponse::success(
            12,
            42,
            "references",
            json!({
                "symbol": "GameState.player_y",
                "references": [{
                    "kind": "write",
                    "file": "src/main.stasis",
                    "containing_name": "update_player_paddle",
                    "containing_signature": "update_player_paddle(): void"
                }]
            }),
        );
        assert_eq!(
            format_live_response(&references),
            "write  src/main.stasis  update_player_paddle  update_player_paddle(): void"
        );

        let validation = LiveResponse::success(
            13,
            42,
            "runtime_validation",
            json!({
                "frames": 2,
                "checks": [{
                    "path": "Render.command1_h",
                    "op": "eq",
                    "expected": 144,
                    "actual": 144,
                    "passed": true
                }]
            }),
        );
        assert_eq!(
            format_live_response(&validation),
            "PASS: Render.command1_h eq 144 (actual 144, 2 frame(s))"
        );
    }

    #[test]
    fn human_live_output_summarizes_plans_without_source_or_receipt_json() {
        let response = LiveResponse::success(
            8,
            43,
            "edit_applied",
            json!({
                "plan": {
                    "changed_files": [{
                        "file": "src/main.stasis",
                        "before_source": "old source",
                        "after_source": "very long new source"
                    }],
                    "reload": {
                        "changed_symbols": [{"name": "tick"}],
                        "expected_reload": "FastReload"
                    }
                },
                "receipt": "build/live-edits/receipt.json",
                "tests": "passed"
            }),
        );
        let output = format_live_response(&response);
        assert_eq!(
            output,
            "applied: tick; 1 file(s), FastReload (tests passed)"
        );
        assert!(!output.contains("source"));
        assert!(!output.contains("receipt"));
        assert!(!output.contains('{'));
    }

    #[test]
    fn human_live_preview_shows_layout_migration_cost_and_warning() {
        let response = LiveResponse::success(
            9,
            44,
            "edit_preview",
            json!({
                "plan": {
                    "changed_files": [{"file": "src/main.stasis"}],
                    "reload": {
                        "changed_symbols": [{"name": "State"}],
                        "expected_reload": "ResetRequired"
                    }
                },
                "swap": {
                    "state_layout_compatible": true,
                    "changed_functions": ["tick"],
                    "from_layout_version": "layout-v1",
                    "to_layout_version": "layout-v2",
                    "migration_scope": {"kind": "struct", "path": "State"},
                    "migration_steps": [
                        {"kind": "copy", "path": "State.score", "type_name": "i32", "elements": 1, "start_index": 0},
                        {"kind": "initialize", "path": "State.items", "field": "", "type_name": "i32", "elements": 4, "start_index": 4}
                    ],
                    "estimated_commit_cost_us": 37,
                    "warnings": ["collection 'State.items' shrinks from 8 to 4"]
                }
            }),
        );
        assert_eq!(
            format_live_response(&response),
            "preview ready: State; 1 file(s), ResetRequired; state layout compatible, 2 migration step(s), estimated commit 37 us\nchanged functions: tick\nlayout version: layout-v1 -> layout-v2\nmigration scope: struct (State)\nmigration: copy State.score (i32)\nmigration: initialize State.items[4..8) (i32)\nwarning: collection 'State.items' shrinks from 8 to 4"
        );
    }

    #[test]
    fn human_live_output_formats_scratch_transactions_as_mutation_lines() {
        let response = LiveResponse::success(
            9,
            44,
            "transaction_preview",
            json!({
                "name": "lift_ball",
                "persistent": false,
                "result": {
                    "preview": true,
                    "mutations": [{
                        "path": "ball_y",
                        "static_type": "f32",
                        "old": {"type": "f32", "value": 300.0},
                        "new": {"type": "f32", "value": 180.0}
                    }]
                }
            }),
        );
        assert_eq!(
            format_live_response(&response),
            "scratch 'lift_ball' preview:\n  ball_y: 300.0 -> 180.0 (f32)"
        );
    }

    #[test]
    fn human_live_output_never_uses_raw_json_as_an_unknown_fallback() {
        let response = LiveResponse::success(
            10,
            45,
            "future_response",
            json!({"large": {"nested": [1, 2, 3]}}),
        );
        assert_eq!(format_live_response(&response), "future_response");

        let failure = LiveResponse::failure(11, 46, "layout change rejected");
        assert_eq!(
            format_live_response(&failure),
            "error: layout change rejected"
        );
    }

    #[test]
    fn human_live_output_reports_watch_backpressure_count() {
        let response =
            LiveResponse::success(12, 47, "watch_backpressure", json!({"dropped_events": 9}));
        assert_eq!(
            format_live_response(&response),
            "watch output dropped 9 event(s)"
        );
    }
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn elapsed_confirmation_uses_readable_units() {
        for (elapsed, expected) in [
            (Duration::from_millis(482), "built\nCompleted in 482ms."),
            (Duration::from_millis(1_250), "built\nCompleted in 1.25s."),
            (
                Duration::from_millis(301_500),
                "built\nCompleted in 5m 1.5s.",
            ),
        ] {
            let mut output = "built".to_string();
            append_elapsed_confirmation(&mut output, elapsed);
            assert_eq!(output, expected);
        }
    }

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(name: &str) -> PathBuf {
        env::temp_dir().join(format!(
            "stasis_toolchain_cli_{name}_{}_{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::SeqCst)
        ))
    }

    fn create_android_launcher_resources(project_root: &Path) -> String {
        let relative = "launcher-res";
        let root = project_root.join(relative);
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01";
        for density in ANDROID_LAUNCHER_DENSITIES {
            let path = root.join(format!("mipmap-{density}/ic_launcher.png"));
            fs::create_dir_all(path.parent().unwrap()).expect("create launcher density");
            fs::write(path, png).expect("write launcher PNG");
        }
        let foreground = root.join(format!(
            "drawable-xxxhdpi/{ANDROID_LAUNCHER_FOREGROUND_NAME}.png"
        ));
        fs::create_dir_all(foreground.parent().unwrap()).expect("create launcher drawable");
        fs::write(foreground, png).expect("write launcher foreground");
        let adaptive = root.join(ANDROID_LAUNCHER_ADAPTIVE_XML);
        fs::create_dir_all(adaptive.parent().unwrap()).expect("create adaptive icon directory");
        fs::write(
            adaptive,
            r#"<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android"><foreground android:drawable="@drawable/stasis_icon_foreground"/></adaptive-icon>"#,
        )
        .expect("write adaptive icon");
        relative.to_string()
    }

    fn android_test_workspace(root: &Path, launcher_resources: Option<String>) -> Workspace {
        Workspace {
            root: root.to_path_buf(),
            manifest: ProjectManifest {
                android: Some(AndroidProjectManifest {
                    application_id: "org.example.launcher".to_string(),
                    label: "Launcher Test".to_string(),
                    orientation: "sensorLandscape".to_string(),
                    version_code: 3,
                    version_name: "1.2.3".to_string(),
                    launcher_resources,
                }),
                ..ProjectManifest::new("launcher_test".to_string())
            },
            resolved_settings: Some(
                project_settings::resolve(None, CanonicalTarget::AndroidArm64, true)
                    .expect("resolve test project settings"),
            ),
        }
    }

    pub(super) fn remove_temp(path: &Path) {
        let _ = fs::remove_dir_all(path);
    }

    #[test]
    fn development_web_wasm_keeps_diagnostic_module_unchanged() {
        let root = temp_dir("development_web_wasm");
        fs::create_dir_all(&root).expect("create optimizer fixture");
        let module = b"\0asm\x01\0\0\0diagnostic-names";
        let artifact = prepare_web_wasm(module, &root, true).expect("prepare development Wasm");
        assert!(!artifact.optimized);
        assert_eq!(artifact.input_bytes, module.len());
        assert_eq!(artifact.bytes, module);
        remove_temp(&root);
    }

    #[test]
    fn configured_wasm_opt_produces_a_valid_release_module() {
        if env::var_os("STASIS_WASM_OPT").is_none() {
            return;
        }
        let root = temp_dir("release_web_wasm");
        fs::create_dir_all(&root).expect("create optimizer fixture");
        let module = b"\0asm\x01\0\0\0";
        let artifact = prepare_web_wasm(module, &root, false).expect("optimize release Wasm");
        assert!(artifact.optimized);
        assert!(artifact.bytes.starts_with(b"\0asm\x01\0\0\0"));
        assert!(!root.join(".game.unoptimized.wasm").exists());
        assert!(!root.join(".game.optimized.wasm").exists());
        remove_temp(&root);
    }

    /// A function returning text has several Wasm results. Nightly 468 emitted
    /// no `target_features` section for such a module, so a release package ran
    /// `wasm-opt -Oz` without multivalue and failed validation.
    #[test]
    fn configured_wasm_opt_validates_a_release_package_with_multi_value_returns() {
        if env::var_os("STASIS_WASM_OPT").is_none() {
            return;
        }
        let root = temp_dir("release_web_multi_value");
        fs::create_dir_all(root.join("src")).expect("source directory");
        let root = canonical_workspace_root(&root).expect("canonical workspace root");
        fs::write(
            root.join("src/main.stasis"),
            concat!(
                "function word(): string { return \"hi\"; }\n",
                "function main(): i32 { let w: string = word(); return 0; }\n",
                "function tick(): i32 { return 0; }\n",
                "function render(): i32 { return 0; }\n"
            ),
        )
        .expect("entry source");
        let manifest = ProjectManifest::new("multi_value".to_string());
        write_manifest(&root.join(MANIFEST_NAME), &manifest).expect("write project manifest");
        let workspace = Workspace {
            root: root.clone(),
            manifest,
            resolved_settings: Some(
                project_settings::resolve(None, CanonicalTarget::Web, true)
                    .expect("resolve test project settings"),
            ),
        };

        let result = package_web_workspace(&workspace, &root.join("dist"), false)
            .expect("wasm-opt validates the release module");

        assert_eq!(result.data["wasm_optimized"], json!(true));
        remove_temp(&root);
    }

    #[test]
    fn fresh_runtime_validation_boots_ticks_renders_and_checks_state() {
        let root = temp_dir("fresh_validation");
        fs::create_dir_all(root.join("src")).expect("src");
        fs::write(
            root.join(MANIFEST_NAME),
            serde_json::to_vec(&ProjectManifest::new("fresh_validation".into())).expect("manifest"),
        )
        .expect("write manifest");
        fs::write(
            root.join("src/main.stasis"),
            "global State { value: i32; rendered: i32; }\nfunction main(): i32 { State.value = 1; State.rendered = 0; return 0; }\nfunction tick(): i32 { State.value += 1; return 0; }\nfunction render(): i32 { State.rendered = 1; return 0; }\n",
        )
        .expect("write source");
        let workspace = load_workspace(Some(&root))
            .expect("workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        let requirements = serde_json::to_string(&vec![
            RuntimeValidationRequirement {
                path: "State.value".into(),
                op: "eq".into(),
                value: json!(3),
            },
            RuntimeValidationRequirement {
                path: "State.rendered".into(),
                op: "eq".into(),
                value: json!(1),
            },
        ])
        .expect("requirements");

        let result =
            validate_fresh_runtime(&workspace, 2, &requirements, "main", "tick", "render", None)
                .expect("validation");

        assert_eq!(result.data["baseline"], "fresh");
        assert_eq!(result.data["requirements_met"], true);
        assert_eq!(result.data["checks"].as_array().expect("checks").len(), 2);
        remove_temp(&root);
    }

    #[test]
    fn workspace_discovery_works_from_nested_directories() {
        let root = temp_dir("discovery");
        create_project(root.clone(), "demo".to_string()).expect("create project");
        let nested = root.join("src/nested");
        fs::create_dir_all(&nested).expect("create nested");
        assert_eq!(find_workspace_root(&nested), Some(root.clone()));
        remove_temp(&root);
    }

    #[cfg(unix)]
    #[test]
    fn workspace_alias_is_resolved_before_compiler_identity_is_created() {
        use std::os::unix::fs::symlink;

        let real_parent = temp_dir("real_workspace_parent");
        let real_root = real_parent.join("project");
        let alias_parent = temp_dir("workspace_alias_parent");
        let alias_root = alias_parent.join("project_alias");
        create_project(real_root.clone(), "alias_project".to_string()).expect("create project");
        fs::create_dir_all(&alias_parent).expect("create alias parent");
        symlink(&real_root, &alias_root).expect("create workspace alias");

        let workspace = load_workspace(Some(&alias_root))
            .expect("load workspace through alias")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        assert_eq!(workspace.root, real_root.canonicalize().expect("real root"));
        let jit = compile_workspace_jit(&workspace).expect("compile aliased workspace");
        let main = jit
            .program_snapshot()
            .expect("program snapshot")
            .functions()
            .iter()
            .find(|function| function.name == "main")
            .expect("main function");
        assert_eq!(
            main.symbol_id.canonical(),
            "v1|function|src/main.stasis|main|()"
        );

        fs::remove_file(&alias_root).expect("remove workspace alias");
        remove_temp(&alias_parent);
        remove_temp(&real_parent);
    }

    #[test]
    fn source_formatter_is_deterministic() {
        let source = "function main(): i32 {  \r\n    return 0;\t\r\n}\r\n\r\n";
        let expected = "function main(): i32 {\r\n    return 0;\r\n}\r\n";
        assert_eq!(format_source(source).expect("format"), expected);
        assert_eq!(format_source(expected).expect("format"), expected);
    }

    #[test]
    fn generated_project_checks_tests_and_runs_through_jit() {
        let root = temp_dir("smoke");
        create_project(root.clone(), "smoke".to_string()).expect("create project");
        let source = fs::read_to_string(root.join("src/main.stasis")).expect("read main source");
        for module in ["stdlib", "graphics", "ui_single_pass"] {
            assert!(
                source.contains(&format!("/vendor/stasis/stdlib/{module}.stasis")),
                "missing default {module} import"
            );
        }
        assert_eq!(source.matches("import \"").count(), 3);
        let workspace = load_workspace(Some(&root))
            .expect("load workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        check_workspace(&workspace).expect("check project");
        test_workspace(&workspace, None).expect("test project");
        let run = run_workspace(&workspace, true, 0, false).expect("run project");
        assert_eq!(run.code, 0);
        remove_temp(&root);
    }

    fn write_data_binding_test_project(root: &Path, data: Option<&str>, metadata: Option<&str>) {
        create_project(root.to_path_buf(), "data_binding_test".to_string())
            .expect("create project");
        fs::write(
            root.join("src/main.stasis"),
            "struct Config { loaded: bool; scalar: i32; values: i32[2]; }\nstruct State { config: Config; }\nglobal state: State;\nfunction main(): i32 { return 0; }\n",
        )
        .expect("write source");
        fs::write(
            root.join("tests/main.test.stasis"),
            "import \"../src/main.stasis\";\ntest `bound data reaches globals`(): bool { return state.config.loaded && state.config.scalar == 17 && state.config.values[0] == 4 && state.config.values[1] == 9; }\n",
        )
        .expect("write test");
        if let Some(data) = data {
            fs::create_dir_all(root.join("data")).expect("data directory");
            fs::write(root.join("data/gameplay.json"), data).expect("write data");
        }
        if let Some(metadata) = metadata {
            fs::create_dir_all(root.join("data")).expect("data directory");
            fs::write(root.join("data/gameplay.struct-meta.json"), metadata)
                .expect("write metadata");
        }
    }

    const DATA_BINDING_META: &str = r#"{
  "version": 1,
  "globalName": "state",
  "totalSize": 0,
  "fields": [
    {"name":"state__config__loaded","jsonPath":"config.loaded","offset":0,"size":1,"type":"bool","arrayCount":1},
    {"name":"state__config__scalar","jsonPath":"config.scalar","offset":4,"size":4,"type":"i32","arrayCount":1},
    {"name":"state__config__values","jsonPath":"config.values","offset":8,"size":8,"type":"i32","arrayCount":2}
  ]
}"#;

    #[test]
    fn workspace_tests_apply_project_json_scalar_and_array_bindings() {
        let root = temp_dir("test_data_binding");
        write_data_binding_test_project(
            &root,
            Some(r#"{"config":{"loaded":true,"scalar":17,"values":[4,9]}}"#),
            Some(DATA_BINDING_META),
        );
        let workspace = load_workspace(Some(&root))
            .expect("workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        test_workspace(&workspace, None).expect("bound test project");
        remove_temp(&root);
    }

    #[test]
    fn workspace_tests_skip_project_bindings_outside_the_test_import_graph() {
        let root = temp_dir("test_data_binding_scoped_imports");
        write_data_binding_test_project(
            &root,
            Some(r#"{"config":{"loaded":true,"scalar":17,"values":[4,9]}}"#),
            Some(DATA_BINDING_META),
        );
        fs::write(
            root.join("tests/independent.test.stasis"),
            "global independent_value: i32;\ntest `independent test omits project globals`(): bool { return independent_value == 0; }\n",
        )
        .expect("write independent test");
        let workspace = load_workspace(Some(&root))
            .expect("workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        let result = test_workspace(&workspace, None).expect("scoped binding test project");
        assert_eq!(result.data["tests_run"], 2);
        assert_eq!(result.data["tests_passed"], 2);
        remove_temp(&root);
    }

    #[test]
    fn workspace_tests_reject_invalid_project_json_binding_deterministically() {
        let root = temp_dir("test_data_binding_invalid");
        write_data_binding_test_project(
            &root,
            Some(r#"{"config":{"loaded":true,"scalar":17,"values":[4,9],"extra":1}}"#),
            Some(DATA_BINDING_META),
        );
        let workspace = load_workspace(Some(&root))
            .expect("workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        let error = test_workspace(&workspace, None).expect_err("extra data property rejected");
        assert!(
            error.contains("binding source property config.extra"),
            "{error}"
        );
        remove_temp(&root);
    }

    #[test]
    fn workspace_tests_reject_malformed_and_missing_project_metadata() {
        let malformed_root = temp_dir("test_data_binding_malformed");
        write_data_binding_test_project(
            &malformed_root,
            Some("{not-json"),
            Some(DATA_BINDING_META),
        );
        let malformed_workspace = load_workspace(Some(&malformed_root))
            .expect("workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        let malformed =
            test_workspace(&malformed_workspace, None).expect_err("malformed data rejected");
        assert!(
            malformed.contains("failed to parse data JSON"),
            "{malformed}"
        );
        remove_temp(&malformed_root);

        let missing_root = temp_dir("test_data_binding_missing_meta");
        write_data_binding_test_project(
            &missing_root,
            Some(r#"{"config":{"loaded":true,"scalar":17,"values":[4,9]}}"#),
            None,
        );
        let missing_workspace = load_workspace(Some(&missing_root))
            .expect("workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        let missing =
            test_workspace(&missing_workspace, None).expect_err("missing metadata rejected");
        assert!(missing.contains("requires matching metadata"), "{missing}");
        remove_temp(&missing_root);
    }
    #[test]
    fn workspace_tests_without_project_data_keep_zero_initialized_globals() {
        let root = temp_dir("test_data_binding_none");
        create_project(root.clone(), "data_binding_none".to_string()).expect("create project");
        fs::write(
            root.join("src/main.stasis"),
            "global value: i32;\nfunction main(): i32 { return 0; }\n",
        )
        .expect("write source");
        fs::write(
            root.join("tests/main.test.stasis"),
            "import \"../src/main.stasis\";\ntest `no data leaves defaults`(): bool { return value == 0; }\n",
        )
        .expect("write test");
        let workspace = load_workspace(Some(&root))
            .expect("workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        test_workspace(&workspace, None).expect("no-data test project");
        remove_temp(&root);
    }
    #[test]
    fn vendor_docs_creation_update_and_missing_directory_repair() {
        let root = temp_dir("vendor_docs");
        create_project(root.clone(), "vendor_docs".to_string()).expect("create project");
        let package = root.join("vendor/stasis");
        let docs = package.join("docs");
        for file in KNOWLEDGE_FILES {
            assert!(docs.join(file).is_file(), "{file}");
        }
        let readme = fs::read_to_string(docs.join("README.md")).expect("read packaged docs README");
        assert!(readme.contains("PROJECT_ARCHITECTURE.md"));
        assert!(readme.contains("practical-examples/pong-score-after-the-ball-crosses-the-goal.md"));
        let source = fs::read(root.join("src/main.stasis")).expect("source");
        let stdlib_hash = vendor_directory_sha256(&package.join("stdlib")).expect("stdlib hash");
        let mut workspace = load_workspace(Some(&root)).expect("workspace");
        let expected = workspace.manifest.vendor.clone();
        assert_eq!(
            expected.as_ref().unwrap().stasis.sha256,
            vendor_directory_sha256(&package).expect("package hash")
        );
        fs::write(docs.join("README.md"), "old docs\n").expect("stale docs");
        workspace.manifest.vendor.as_mut().unwrap().stasis.sha256 =
            vendor_directory_sha256(&package).expect("old hash");
        workspace
            .manifest
            .vendor
            .as_mut()
            .unwrap()
            .stasis
            .release_id = "old-release".into();
        write_manifest(&root.join(MANIFEST_NAME), &workspace.manifest).expect("old manifest");
        vendor_command(&workspace, VendorCommand::Update).expect("explicit docs update");
        let current = load_workspace(Some(&root)).expect("updated workspace");
        assert_eq!(current.manifest.vendor, expected);
        fs::remove_dir_all(&docs).expect("remove docs");
        let repaired = load_workspace(Some(&root)).expect("automatic docs repair");
        assert_eq!(repaired.manifest.vendor, expected);
        assert_eq!(
            vendor_directory_sha256(&package).unwrap(),
            expected.unwrap().stasis.sha256
        );
        assert_eq!(
            vendor_directory_sha256(&package.join("stdlib")).unwrap(),
            stdlib_hash
        );
        assert_eq!(fs::read(root.join("src/main.stasis")).unwrap(), source);
        remove_temp(&root);
    }

    #[test]
    fn vendor_hash_canonicalizes_text_and_keeps_binary_bytes_raw() {
        let root = temp_dir("vendor_hash_eol");
        let files = [
            ("stdlib/module.stasis", b"first\nsecond\n".as_slice()),
            ("docs/readme.md", b"first\nsecond\n".as_slice()),
            ("docs/example.json", b"{\n  \"ok\": true\n}\n".as_slice()),
            ("docs/image.svg", b"<svg>\n</svg>\n".as_slice()),
        ];
        for (relative, bytes) in files {
            let path = root.join(relative);
            fs::create_dir_all(path.parent().unwrap()).expect("create vendor fixture directory");
            fs::write(path, bytes).expect("write LF vendor text");
        }
        let binary = root.join("docs/audio.wav");
        fs::write(&binary, b"RIFF\r\n\xff\x00").expect("write binary vendor fixture");
        let binary_text_extension = root.join("docs/corrupt.svg");
        fs::write(&binary_text_extension, b"\r\n\x00binary")
            .expect("write binary data with a text extension");
        let canonical = vendor_directory_sha256(&root).expect("canonical vendor hash");
        let legacy_raw = legacy_vendor_directory_sha256(&root).expect("legacy raw hash");

        for relative in [
            "stdlib/module.stasis",
            "docs/readme.md",
            "docs/example.json",
            "docs/image.svg",
        ] {
            let path = root.join(relative);
            let text = fs::read_to_string(&path).expect("read text fixture");
            fs::write(&path, text.replace('\n', "\r\n")).expect("write CRLF text");
        }
        assert_eq!(
            vendor_directory_sha256(&root).expect("CRLF vendor hash"),
            canonical,
            "checkout conversion must not change the vendor identity"
        );
        assert_ne!(
            legacy_vendor_directory_sha256(&root).expect("CRLF legacy raw hash"),
            legacy_raw,
            "the v1 raw hash contract must remain byte-sensitive"
        );

        fs::write(root.join("stdlib/module.stasis"), b"first\r\nchanged\r\n")
            .expect("write real Stasis edit");
        assert_ne!(
            vendor_directory_sha256(&root).unwrap(),
            canonical,
            "a semantic text edit must change the vendor identity"
        );
        fs::write(root.join("stdlib/module.stasis"), b"first\r\nsecond\r\n")
            .expect("restore canonical Stasis text");
        fs::write(&binary, b"RIFF\n\xff\x00").expect("change binary bytes");
        assert_ne!(
            vendor_directory_sha256(&root).unwrap(),
            canonical,
            "binary bytes must remain part of the vendor identity"
        );
        fs::write(&binary, b"RIFF\r\n\xff\x00").expect("restore original binary bytes");
        fs::write(&binary_text_extension, b"\n\x00binary").expect("change binary text bytes");
        assert_ne!(
            vendor_directory_sha256(&root).unwrap(),
            canonical,
            "binary payloads are never line-ending normalized, even with a text extension"
        );
        remove_temp(&root);
    }

    #[test]
    fn vendor_hash_is_independent_of_file_enumeration_order_and_includes_paths() {
        let root = temp_dir("vendor_hash_order");
        fs::create_dir_all(&root).expect("create vendor hash root");
        let first = root.join("first.stasis");
        let second = root.join("second.md");
        fs::write(&first, "first\n").expect("write first file");
        fs::write(&second, "second\n").expect("write second file");
        let files = vec![
            (PathBuf::from("stdlib/first.stasis"), first),
            (PathBuf::from("docs/second.md"), second),
        ];
        let forward = vendor_mapped_files_sha256(files.clone()).expect("hash forward order");
        let reverse = vendor_mapped_files_sha256(files.iter().cloned().rev().collect())
            .expect("hash reverse order");
        assert_eq!(forward, reverse);

        let mut renamed = files;
        renamed[0].0 = PathBuf::from("stdlib/renamed.stasis");
        assert_ne!(
            vendor_mapped_files_sha256(renamed).expect("hash renamed path"),
            forward,
            "the logical relative path must remain part of snapshot identity"
        );
        remove_temp(&root);
    }

    #[test]
    fn bundled_projects_record_the_hash_of_their_vendored_library() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut projects = vec![root.join("mobile/android/app/src/main/assets/workshop_sample")];
        for entry in fs::read_dir(root.join("samples")).expect("read samples") {
            projects.push(entry.expect("read sample").path());
        }
        projects.retain(|project| project.join("vendor/stasis").is_dir());
        assert!(
            projects.len() > 1,
            "no bundled project has a vendored library"
        );
        for project in projects {
            let workspace = load_workspace(Some(&project)).expect("load bundled project");
            validate_read_only_vendor(&project, &workspace.manifest).unwrap_or_else(|error| {
                panic!(
                    "run 'stasis vendor update' in {}: {error}",
                    project.display()
                )
            });
        }
    }

    #[test]
    fn vendor_status_is_read_only_and_detects_extra_and_missing_files() {
        let root = temp_dir("vendor_status_eol");
        create_project(root.clone(), "vendor_status_eol".to_string()).expect("create project");
        let workspace = load_workspace(Some(&root)).expect("load pinned project");
        let source = root.join("vendor/stasis/stdlib/stdlib.stasis");
        let text = fs::read_to_string(&source).expect("read vendored source");
        fs::write(&source, text.replace("\r\n", "\n").replace('\n', "\r\n"))
            .expect("convert vendor source to CRLF");
        let crlf_bytes = fs::read(&source).expect("read converted source");
        let manifest_bytes = fs::read(root.join(MANIFEST_NAME)).expect("read pinned manifest");

        let current =
            vendor_command(&workspace, VendorCommand::Status).expect("read vendor status");
        assert_eq!(current.data["current"], true);
        assert_eq!(current.data["local_changes"], false);
        assert_eq!(
            current.data["recorded_hash_version"],
            VENDOR_HASH_VERSION_CANONICAL_LF
        );
        assert_eq!(
            current.data["expected_sha256"],
            workspace.manifest.vendor.as_ref().unwrap().stasis.sha256
        );
        assert_eq!(
            current.data["actual_hash_version"],
            VENDOR_HASH_VERSION_CANONICAL_LF
        );
        assert_eq!(
            current.data["actual_sha256"],
            workspace.manifest.vendor.as_ref().unwrap().stasis.sha256
        );
        validate_read_only_vendor(&root, &workspace.manifest)
            .expect("read-only validation accepts CRLF checkout conversion");
        assert_eq!(fs::read(&source).unwrap(), crlf_bytes);
        assert_eq!(fs::read(root.join(MANIFEST_NAME)).unwrap(), manifest_bytes);

        let extra = root.join("vendor/stasis/local-extra.md");
        fs::write(&extra, "local file\n").expect("write extra vendor file");
        let extra_status =
            vendor_command(&workspace, VendorCommand::Status).expect("inspect extra vendor file");
        assert_eq!(extra_status.data["current"], false);
        assert_eq!(extra_status.data["local_changes"], true);
        assert_eq!(
            extra_status.data["expected_sha256"],
            workspace.manifest.vendor.as_ref().unwrap().stasis.sha256
        );
        assert_ne!(
            extra_status.data["actual_sha256"],
            extra_status.data["expected_sha256"]
        );
        assert!(extra_status
            .human
            .contains("git diff -- vendor/stasis stasis.json"));
        assert!(extra_status
            .human
            .contains("git status --ignored --short -- vendor/stasis"));
        assert!(extra_status.human.contains("stasis vendor update"));
        assert!(extra.is_file(), "status must not remove extra files");
        assert_eq!(fs::read(root.join(MANIFEST_NAME)).unwrap(), manifest_bytes);
        fs::remove_file(&extra).expect("remove test extra file");

        let missing = root.join("vendor/stasis/docs/README.md");
        fs::remove_file(&missing).expect("remove tracked vendor document");
        let missing_status =
            vendor_command(&workspace, VendorCommand::Status).expect("inspect missing vendor file");
        assert_eq!(missing_status.data["current"], false);
        assert_eq!(missing_status.data["local_changes"], true);
        assert_ne!(
            missing_status.data["actual_sha256"],
            missing_status.data["expected_sha256"]
        );
        assert!(missing_status
            .human
            .contains("expected canonical hash version 2 SHA-256"));
        assert!(missing_status.human.contains("actual "));
        assert!(missing_status
            .human
            .contains("git status --ignored --short -- vendor/stasis"));
        assert!(missing_status.human.contains("stasis vendor update"));
        assert!(!missing.exists(), "status must not repair missing files");
        assert_eq!(fs::read(root.join(MANIFEST_NAME)).unwrap(), manifest_bytes);
        remove_temp(&root);
    }

    #[test]
    fn vendor_legacy_pin_uses_trusted_baselines_and_update_migrates_to_v2() {
        let root = temp_dir("vendor_legacy_pin");
        create_project(root.clone(), "vendor_legacy_pin".to_string()).expect("create project");
        let mut workspace = load_workspace(Some(&root)).expect("load pinned project");
        let vendor_dir = root.join("vendor/stasis");
        let vendor = &mut workspace.manifest.vendor.as_mut().unwrap().stasis;
        vendor.release_id = current_release_id().to_string();
        vendor.sha256 = bundled_legacy_vendor_sha256().expect("legacy bundled baseline");
        vendor.hash_version = None;
        write_manifest(&root.join(MANIFEST_NAME), &workspace.manifest)
            .expect("write legacy manifest");
        let workspace = load_workspace_with_vendor_gate(Some(&root), VendorGate::Inspect)
            .expect("inspect legacy project");

        let source = vendor_dir.join("stdlib/stdlib.stasis");
        let original = fs::read_to_string(&source).expect("read vendored source");
        fs::write(
            &source,
            original.replace("\r\n", "\n").replace('\n', "\r\n"),
        )
        .expect("convert vendored text to CRLF");
        let crlf_bytes = fs::read(&source).expect("read converted source");
        let manifest_bytes = fs::read(root.join(MANIFEST_NAME)).expect("read manifest");

        let status = inspect_project_vendor(&root, &workspace.manifest).expect("legacy status");
        assert!(status.pin_verified);
        assert!(!status.legacy_pin_unverified);
        assert!(!status.local_changes);
        assert!(!status.update_available);
        validate_read_only_vendor(&root, &workspace.manifest)
            .expect("trusted legacy pin accepts EOL conversion");

        let result = vendor_command(&workspace, VendorCommand::Status).expect("vendor status");
        assert_eq!(result.data["current"], true);
        assert_eq!(result.data["pin_verified"], true);
        assert_eq!(result.data["legacy_pin_unverified"], false);
        assert_eq!(
            result.data["actual_hash_version"],
            VENDOR_HASH_VERSION_CANONICAL_LF
        );
        assert_eq!(fs::read(&source).unwrap(), crlf_bytes);
        assert_eq!(fs::read(root.join(MANIFEST_NAME)).unwrap(), manifest_bytes);

        let mut reconciled_manifest = workspace.manifest.clone();
        reconcile_project_vendor(&root, &mut reconciled_manifest)
            .expect("ordinary reconcile preserves a clean legacy pin");
        assert_eq!(fs::read(root.join(MANIFEST_NAME)).unwrap(), manifest_bytes);
        assert_eq!(fs::read(&source).unwrap(), crlf_bytes);

        let updated = vendor_command(&workspace, VendorCommand::Update).expect("migrate vendor");
        assert_eq!(updated.data["changed"], true);
        let migrated = load_workspace(Some(&root)).expect("load migrated project");
        let migrated_vendor = &migrated.manifest.vendor.as_ref().unwrap().stasis;
        assert_eq!(
            migrated_vendor.hash_version(),
            VENDOR_HASH_VERSION_CANONICAL_LF
        );
        assert_eq!(
            migrated_vendor.sha256,
            vendor_directory_sha256(&vendor_dir).unwrap()
        );
        let migrated_manifest_bytes = fs::read(root.join(MANIFEST_NAME)).unwrap();

        let mut untrusted = workspace.clone();
        let pin = &mut untrusted.manifest.vendor.as_mut().unwrap().stasis;
        pin.release_id = "unavailable-release".to_string();
        pin.sha256 = "a".repeat(64);
        pin.hash_version = None;
        let untrusted_status =
            inspect_project_vendor(&root, &untrusted.manifest).expect("untrusted legacy status");
        assert!(!untrusted_status.local_changes);
        assert!(untrusted_status.legacy_pin_unverified);
        assert!(untrusted_status.update_available);
        let untrusted_result = vendor_command(&untrusted, VendorCommand::Status)
            .expect("untrusted legacy status result");
        assert_eq!(untrusted_result.data["current"], false);
        assert_eq!(untrusted_result.data["local_changes"], false);
        assert_eq!(untrusted_result.data["legacy_pin_unverified"], true);
        assert_eq!(
            untrusted_result.data["recorded_hash_version"],
            VENDOR_HASH_VERSION_LEGACY_RAW
        );
        assert!(untrusted_result.data["actual_legacy_sha256"].is_string());
        assert!(untrusted_result.data["expected_sha256"].is_null());
        assert!(untrusted_result
            .human
            .contains("cannot be distinguished from real edits"));
        assert!(untrusted_result.human.contains("stasis vendor update"));
        assert!(validate_read_only_vendor(&root, &untrusted.manifest)
            .unwrap_err()
            .contains("cannot be verified against a trusted release baseline"));
        assert_eq!(
            fs::read(root.join(MANIFEST_NAME)).unwrap(),
            migrated_manifest_bytes
        );

        let mut reconciled_untrusted = untrusted.manifest.clone();
        reconcile_project_vendor(&root, &mut reconciled_untrusted)
            .expect("mutating reconcile replaces an unverified legacy pin");
        let reconciled_vendor = &reconciled_untrusted.vendor.as_ref().unwrap().stasis;
        assert_eq!(
            reconciled_vendor.hash_version(),
            VENDOR_HASH_VERSION_CANONICAL_LF
        );
        assert_eq!(
            reconciled_vendor.sha256,
            current_vendor_manifest().unwrap().stasis.sha256
        );
        let reconciled_status = inspect_project_vendor(&root, &reconciled_untrusted)
            .expect("verify auto-synced vendor");
        assert!(reconciled_status.pin_verified);
        assert!(!reconciled_status.legacy_pin_unverified);
        assert!(!reconciled_status.local_changes);
        assert!(!reconciled_status.update_available);
        validate_read_only_vendor(&root, &reconciled_untrusted)
            .expect("read-only use accepts the synchronized v2 snapshot");
        remove_temp(&root);
    }

    #[test]
    fn vendor_337_legacy_alias_is_exactly_scoped_to_the_verified_release_pin() {
        let recorded = StasisVendorManifest {
            release_id: "nightly-20260919-337".to_string(),
            sha256: "08c438cdff0536bf416c0717426dee7a68d986728bb941aee757e01543897af4".to_string(),
            hash_version: None,
        };
        let installed = StasisVendorManifest {
            release_id: "newer-release".to_string(),
            sha256: "b".repeat(64),
            hash_version: Some(VENDOR_HASH_VERSION_CANONICAL_LF),
        };
        assert_eq!(
            verified_legacy_vendor_baseline(&recorded, &installed).unwrap(),
            Some("5c58b2908bcbfe113d942734a5a2a76ffaad98f874f7a5c920ce6fa9a972142d".to_string())
        );
        let mut altered_pin = recorded.clone();
        altered_pin.sha256 = "c".repeat(64);
        assert!(verified_legacy_vendor_baseline(&altered_pin, &installed)
            .unwrap()
            .is_none());
        altered_pin = recorded;
        altered_pin.release_id = "nearby-release".to_string();
        assert!(verified_legacy_vendor_baseline(&altered_pin, &installed)
            .unwrap()
            .is_none());
    }

    #[test]
    fn vendor_docs_rollback_preserves_package_and_in_memory_manifest() {
        let root = temp_dir("vendor_docs_rollback");
        create_project(root.clone(), "vendor_docs_rollback".to_string()).expect("project");
        let mut workspace = load_workspace(Some(&root)).expect("workspace");
        fs::write(root.join("vendor/stasis/docs/README.md"), "old docs\n").unwrap();
        workspace
            .manifest
            .vendor
            .as_mut()
            .unwrap()
            .stasis
            .release_id = "old-release".into();
        let before_manifest = serialized_manifest(&workspace.manifest).unwrap();
        let before_package = vendor_directory_sha256(&root.join("vendor/stasis")).unwrap();
        // Fail manifest publication after the complete vendor package has been replaced.
        fs::remove_file(root.join(MANIFEST_NAME)).unwrap();
        let error = update_vendor_snapshot(&root, &mut workspace.manifest, false).unwrap_err();
        assert!(error.contains("failed to stage stasis.json"), "{error}");
        assert_eq!(
            vendor_directory_sha256(&root.join("vendor/stasis")).unwrap(),
            before_package
        );
        assert_eq!(
            serialized_manifest(&workspace.manifest).unwrap(),
            before_manifest
        );
        remove_temp(&root);
    }

    #[test]
    fn vendor_hash_mismatch_keeps_consumer_tree_and_manifest_unchanged() {
        let root = temp_dir("vendor_hash_mismatch_rollback");
        create_project(root.clone(), "vendor_hash_mismatch_rollback".to_string())
            .expect("create project");
        let mut workspace = load_workspace(Some(&root)).expect("load project");
        let before_package =
            vendor_directory_sha256(&root.join("vendor/stasis")).expect("hash consumer package");
        let before_manifest = fs::read(root.join(MANIFEST_NAME)).expect("read manifest");
        let before_in_memory =
            serialized_manifest(&workspace.manifest).expect("serialize manifest");
        let mut status = inspect_project_vendor(&root, &workspace.manifest)
            .expect("inspect current vendor snapshot");
        status.installed.sha256 = "f".repeat(64);

        let error =
            update_vendor_snapshot_with_status(&root, &mut workspace.manifest, false, status)
                .expect_err("reject a staged package with the wrong release hash");
        assert!(
            error.contains("staged Stasis vendor fingerprint does not match the toolchain"),
            "unexpected update error: {error}"
        );
        assert_eq!(
            vendor_directory_sha256(&root.join("vendor/stasis")).expect("rehash consumer"),
            before_package
        );
        assert_eq!(
            fs::read(root.join(MANIFEST_NAME)).expect("reread manifest"),
            before_manifest
        );
        assert_eq!(
            serialized_manifest(&workspace.manifest).expect("serialize unchanged manifest"),
            before_in_memory
        );
        let vendor_root = root.join("vendor");
        assert!(
            fs::read_dir(&vendor_root)
                .expect("read vendor root")
                .all(|entry| {
                    let name = entry.expect("read vendor entry").file_name();
                    !name.to_string_lossy().starts_with(".stasis.")
                }),
            "hash rejection left staged vendor transaction files"
        );
        remove_temp(&root);
    }

    #[test]
    fn vendor_release_content_must_come_from_one_complete_root() {
        let root = temp_dir("vendor_release_content");
        let installed = root.join("installed");
        let fallback = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        fs::create_dir_all(installed.join("src/stdlib")).unwrap();
        let error = resolve_vendor_directories(&[installed.clone(), fallback.clone()]).unwrap_err();
        assert!(error.contains("incomplete stdlib or documentation"));
        let (stdlib, docs) = resolve_vendor_directories(&[fallback]).unwrap();
        copy_dir_if_exists(&stdlib, &installed.join("src/stdlib")).unwrap();
        assert_eq!(
            fs::read(installed.join("src/stdlib/rig2d.stasis")).unwrap(),
            fs::read(stdlib.join("rig2d.stasis")).unwrap()
        );
        assert_eq!(
            fs::read(installed.join("src/stdlib/math.stasis")).unwrap(),
            fs::read(stdlib.join("math.stasis")).unwrap()
        );
        assert!(resolve_vendor_directories(&[installed.clone()]).is_err());
        copy_dir_if_exists(&docs, &installed.join("docs/knowledge")).unwrap();
        assert_eq!(
            resolve_vendor_directories(&[installed.clone()]).unwrap(),
            (
                installed.join("src/stdlib"),
                installed.join("docs/knowledge")
            )
        );
        fs::remove_file(installed.join("docs/knowledge/README.md")).unwrap();
        assert!(resolve_vendor_directories(&[installed]).is_err());
        remove_temp(&root);
    }

    #[test]
    fn vendor_upgrade_only_rewrites_the_release_when_content_changes() {
        let root = temp_dir("vendor_upgrade");
        create_project(root.clone(), "vendor_upgrade".to_string()).expect("create project");
        let manifest_path = root.join(MANIFEST_NAME);
        let mut manifest: ProjectManifest =
            serde_json::from_slice(&fs::read(&manifest_path).expect("read generated manifest"))
                .expect("parse generated manifest");
        let vendor = manifest.vendor.as_mut().expect("tracked vendor");
        vendor.stasis.release_id = "older-toolchain".to_string();
        write_manifest(&manifest_path, &manifest).expect("record older vendor");
        let unchanged_manifest = fs::read(&manifest_path).expect("read manifest before load");
        let workspace = load_workspace(Some(&root)).expect("load with a new toolchain release");
        assert_eq!(
            workspace
                .manifest
                .vendor
                .expect("tracked vendor")
                .stasis
                .release_id,
            "older-toolchain"
        );
        assert_eq!(
            fs::read(&manifest_path).expect("read manifest after load"),
            unchanged_manifest,
            "a release-only toolchain rebuild must not rewrite the vendor manifest"
        );

        let older_source = root.join("vendor/stasis/stdlib/audio.stasis");
        let mut older_contents = fs::read_to_string(&older_source).expect("read vendor source");
        older_contents.push_str("// older clean snapshot\r\n");
        fs::write(&older_source, older_contents).expect("write older clean snapshot");
        let vendor = manifest.vendor.as_mut().expect("tracked vendor");
        vendor.stasis.sha256 = vendor_directory_sha256(&root.join("vendor/stasis"))
            .expect("hash older clean snapshot");
        write_manifest(&manifest_path, &manifest).expect("record older content hash");
        let workspace = load_workspace(Some(&root)).expect("content-hash update");
        let updated = workspace.manifest.vendor.expect("updated vendor").stasis;
        assert_eq!(updated.release_id, current_release_id());
        assert_eq!(
            updated.sha256,
            vendor_directory_sha256(&root.join("vendor/stasis")).expect("hash updated vendor")
        );
        remove_temp(&root);
    }

    #[test]
    fn vendor_upgrade_flattens_the_legacy_src_directory() {
        let root = temp_dir("vendor_flatten");
        create_project(root.clone(), "vendor_flatten".to_string()).expect("create project");
        let vendor_root = root.join("vendor/stasis");
        let old_contents = root.join("vendor/stasis-old");
        fs::rename(&vendor_root, &old_contents).expect("stage flat vendor contents");
        fs::create_dir_all(&vendor_root).expect("recreate vendor root");
        fs::rename(&old_contents, vendor_root.join("src")).expect("create legacy layout");

        load_workspace(Some(&root)).expect("upgrade legacy vendor layout");

        assert!(vendor_root.join("stdlib/stdlib.stasis").is_file());
        assert!(vendor_root.join("docs/README.md").is_file());
        assert!(!vendor_root.join("src").exists());
        remove_temp(&root);
    }

    #[test]
    fn formatting_preserves_mismatched_vendor_and_manifest() {
        let root = temp_dir("format_preserves_vendor");
        create_project(root.clone(), "format_preserves_vendor".into()).unwrap();
        let manifest_path = root.join(MANIFEST_NAME);
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest["vendor"]["stasis"]["release_id"] = json!("newer-than-this-toolchain");
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(root.join("vendor/stasis/local-marker.txt"), "preserve me").unwrap();
        fs::write(
            root.join("src/main.stasis"),
            "function main(): i32 {return 0;}\n",
        )
        .unwrap();
        let original_manifest = fs::read(&manifest_path).unwrap();
        let original_vendor = vendor_directory_sha256(&root.join("vendor/stasis")).unwrap();
        for check in [false, true] {
            execute(
                ToolchainCommand::Fmt {
                    check,
                    stdin: false,
                    paths: Vec::new(),
                },
                Some(root.clone()),
                false,
            )
            .unwrap();
            assert_eq!(fs::read(&manifest_path).unwrap(), original_manifest);
            assert_eq!(
                vendor_directory_sha256(&root.join("vendor/stasis")).unwrap(),
                original_vendor
            );
        }
        let pre_commit = include_str!("../templates/local-validation/pre-commit.ps1");
        assert!(pre_commit.contains("fmt --check"));
        assert!(pre_commit.contains("$identity.executable format"));
        assert!(!pre_commit.contains("format src tests"));
        remove_temp(&root);
    }

    #[test]
    fn local_validation_preserves_nightly_vendor_pin_and_snapshot() {
        let root = temp_dir("validation_preserves_vendor");
        create_project(root.clone(), "validation_preserves_vendor".into()).expect("create project");
        let manifest_path = root.join(MANIFEST_NAME);
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(&manifest_path).expect("read manifest")).unwrap();
        fs::write(
            root.join("vendor/stasis/docs/README.md"),
            "pinned nightly documentation\n",
        )
        .expect("write pinned vendor documentation");
        manifest["vendor"]["stasis"]["release_id"] = json!("nightly-20260909-299");
        manifest["vendor"]["stasis"]["sha256"] =
            json!(vendor_directory_sha256(&root.join("vendor/stasis")).unwrap());
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).expect("serialize pinned manifest"),
        )
        .expect("write pinned manifest");

        let original_manifest = fs::read(&manifest_path).expect("read pinned manifest");
        let original_vendor = vendor_directory_sha256(&root.join("vendor/stasis")).unwrap();
        let assert_preserved = || {
            assert_eq!(
                fs::read(&manifest_path).expect("read manifest after validation"),
                original_manifest
            );
            assert_eq!(
                vendor_directory_sha256(&root.join("vendor/stasis")).unwrap(),
                original_vendor
            );
        };

        execute(ToolchainCommand::Check, Some(root.clone()), false)
            .expect("check against pinned vendor");
        assert_preserved();

        execute(
            ToolchainCommand::Test { path: None },
            Some(root.clone()),
            false,
        )
        .expect("test against pinned vendor");
        assert_preserved();

        let error = execute(
            ToolchainCommand::Record {
                args: record::RecordArgs {
                    entry: None,
                    output: root.join("recording"),
                    width: 1,
                    height: 1,
                    fps: 0,
                    frames: Some(1),
                    duration: None,
                    input_script: None,
                    before_tick: None,
                    replay: None,
                    record_replay: None,
                    audio_device_profile: None,
                    overwrite: false,
                },
            },
            Some(root.clone()),
            false,
        )
        .expect_err("invalid recording bounds should fail before runtime work");
        assert!(error.contains("--fps must be between"), "{error}");
        assert_preserved();

        remove_temp(&root);
    }

    #[test]
    fn automatic_upgrade_replaces_vendor_edits_owned_by_stasis() {
        let root = temp_dir("vendor_local_edits");
        create_project(root.clone(), "vendor_local_edits".to_string()).expect("create project");
        let edited = root.join("vendor/stasis/stdlib/audio.stasis");
        fs::write(&edited, "// local vendor edit\n").expect("edit vendor source");
        let removed_doc =
            root.join("vendor/stasis/docs/a-little-stasis/03-a-tick-is-an-ordered-recipe.md");
        fs::remove_file(&removed_doc).expect("remove vendor knowledge document");

        let current = load_workspace(Some(&root)).expect("automatic vendor replacement");
        assert_ne!(
            fs::read_to_string(&edited).expect("read restored vendor"),
            "// local vendor edit\n"
        );
        assert!(removed_doc.is_file());
        assert_eq!(
            current
                .manifest
                .vendor
                .expect("tracked vendor")
                .stasis
                .release_id,
            current_release_id()
        );
        remove_temp(&root);
    }

    #[test]
    fn vendor_cli_parses_status_and_update() {
        for args in [
            vec!["stasis", "vendor", "status"],
            vec!["stasis", "vendor", "update"],
        ] {
            ToolchainCli::try_parse_from(args).expect("parse vendor command");
        }
        let parsed =
            ToolchainCli::try_parse_from(["stasis", "prepare"]).expect("parse prepare command");
        assert!(matches!(parsed.command, ToolchainCommand::Prepare));
        assert!(!command_requires_runtime(&ToolchainCommand::Prepare));
        let prepare_args = ["stasis", "prepare"]
            .into_iter()
            .map(OsString::from)
            .collect::<Vec<_>>();
        assert!(should_skip_stale_stasis_cache_cleanup_args(&prepare_args));
    }

    #[test]
    fn symbol_queries_are_the_only_symbol_commands_that_skip_cache_cleanup() {
        for args in [
            vec!["stasis", "--json", "symbol", "list"],
            vec!["stasis", "symbol", "find", "main"],
            vec!["stasis", "symbol", "read", "main"],
            vec!["stasis", "symbol", "references", "state"],
        ] {
            let args = args.into_iter().map(OsString::from).collect::<Vec<_>>();
            assert!(is_read_only_symbol_args(&args));
            assert!(should_skip_stale_stasis_cache_cleanup_args(&args));
        }
        for args in [
            vec!["stasis", "symbol", "add"],
            vec!["stasis", "symbol", "update", "main"],
            vec!["stasis", "symbol", "delete", "main"],
            vec!["stasis", "check"],
        ] {
            let args = args.into_iter().map(OsString::from).collect::<Vec<_>>();
            assert!(!is_read_only_symbol_args(&args));
            assert!(!should_skip_stale_stasis_cache_cleanup_args(&args));
        }
    }

    #[test]
    fn run_accepts_headless_and_watch_modes() {
        let parsed = ToolchainCli::try_parse_from([
            "stasis",
            "--workspace",
            "demo",
            "run",
            "--headless",
            "--watch",
            "--ticks",
            "3",
            "--fast-forward",
        ])
        .expect("parse run flags");
        assert!(matches!(
            parsed.command,
            ToolchainCommand::Run {
                watch: true,
                headless: true,
                ticks: 3,
                fast_forward: true,
                ..
            }
        ));
    }

    #[test]
    fn record_accepts_exact_sixty_fps_and_frame_count() {
        let parsed = ToolchainCli::try_parse_from([
            "stasis",
            "--workspace",
            "demo",
            "record",
            "src/main.stasis",
            "--output",
            "artifacts/frames",
            "--width",
            "640",
            "--height",
            "360",
            "--fps",
            "60",
            "--frames",
            "12",
        ])
        .expect("parse recording command");
        assert!(matches!(
            parsed.command,
            ToolchainCommand::Record { args }
                if args.entry == Some(PathBuf::from("src/main.stasis"))
                    && args.width == 640
                    && args.height == 360
                    && args.fps == 60
                    && args.frames == Some(12)
                    && args.duration.is_none()
        ));
    }

    #[test]
    fn record_requires_one_duration_or_frame_count() {
        assert!(ToolchainCli::try_parse_from([
            "stasis", "record", "--output", "frames", "--width", "1", "--height", "1", "--fps",
            "60"
        ])
        .is_err());
        assert!(ToolchainCli::try_parse_from([
            "stasis",
            "record",
            "--output",
            "frames",
            "--width",
            "1",
            "--height",
            "1",
            "--fps",
            "60",
            "--frames",
            "1",
            "--duration",
            "1"
        ])
        .is_err());
    }

    #[test]
    fn replay_accepts_a_recording_and_optional_entry() {
        let parsed = ToolchainCli::try_parse_from([
            "stasis",
            "--workspace",
            "demo",
            "replay",
            "runs/game.replay.json",
            "--entry",
            "src/alternate.stasis",
            "--tick-sleep-us",
            "0",
        ])
        .expect("parse replay command");
        assert!(matches!(
            parsed.command,
            ToolchainCommand::Replay {
                recording,
                entry: Some(entry),
                tick_sleep_us: 0,
            } if recording == PathBuf::from("runs/game.replay.json")
                && entry == PathBuf::from("src/alternate.stasis")
        ));
    }

    #[test]
    fn live_entry_is_optional_and_accepts_an_override() {
        let manifest_entry = ToolchainCli::try_parse_from(["stasis", "live", "--live-stdio"])
            .expect("parse manifest live transport entry");
        assert!(matches!(
            manifest_entry.command,
            ToolchainCommand::Live { entry: None, .. }
        ));

        let explicit_entry = ToolchainCli::try_parse_from([
            "stasis",
            "live",
            "samples/state_inspection/src/main.stasis",
            "--live-stdio",
        ])
        .expect("parse explicit live transport entry");
        assert!(matches!(
            explicit_entry.command,
            ToolchainCommand::Live {
                entry: Some(ref entry),
                ..
            } if entry == Path::new("samples/state_inspection/src/main.stasis")
        ));
    }

    #[test]
    fn editor_transports_are_explicit_and_mutually_exclusive() {
        let formatted = ToolchainCli::try_parse_from(["stasis", "format", "--stdin"])
            .expect("parse stdin formatter");
        assert!(matches!(
            formatted.command,
            ToolchainCommand::Fmt {
                stdin: true,
                check: false,
                ref paths,
            } if paths.is_empty()
        ));
        assert!(
            ToolchainCli::try_parse_from(["stasis", "format", "--stdin", "src/main.stasis",])
                .is_err()
        );
        assert!(ToolchainCli::try_parse_from(["stasis", "format", "--stdin", "--check"]).is_err());

        let live = ToolchainCli::try_parse_from(["stasis", "live", "--live-stdio"])
            .expect("parse live stdio");
        assert!(matches!(
            live.command,
            ToolchainCommand::Live {
                live_stdio: true,
                live_script: None,
                ..
            }
        ));
        assert!(ToolchainCli::try_parse_from([
            "stasis",
            "live",
            "--live-stdio",
            "--live-script",
            "commands.txt",
        ])
        .is_err());
    }

    #[test]
    fn package_mobile_cli_accepts_entry_override() {
        let parsed = ToolchainCli::try_parse_from([
            "stasis",
            "--workspace",
            "demo",
            "package-mobile",
            "--target",
            "ios-arm64",
            "--entry",
            "src/mobile.stasis",
            "--out",
            "dist/ios",
        ])
        .expect("parse package-mobile flags");
        assert!(matches!(
            parsed.command,
            ToolchainCommand::PackageMobile {
                target: MobilePackageTarget::IosArm64,
                entry: Some(ref entry),
                out: Some(ref out),
                development_build: false,
                ..
            } if entry == Path::new("src/mobile.stasis") && out == Path::new("dist/ios")
        ));
    }

    #[test]
    fn package_mobile_cli_accepts_ios_simulator_development_target() {
        let parsed = ToolchainCli::try_parse_from([
            "stasis",
            "--workspace",
            "samples/generics_collections",
            "package-mobile",
            "--target",
            "ios-simulator-arm64",
            "--entry",
            "src/main.stasis",
            "--out",
            "dist/ios-simulator",
            "--development-build",
        ])
        .expect("parse simulator package-mobile flags");
        assert!(matches!(
            parsed.command,
            ToolchainCommand::PackageMobile {
                target: MobilePackageTarget::IosSimulatorArm64,
                development_build: true,
                ..
            }
        ));
    }

    #[test]
    fn local_release_provenance_keeps_release_behavior_without_claiming_official_status() {
        let provenance = local_provenance(false).expect("local release provenance");
        assert_eq!(provenance["build_class"], "local_release");
        assert_eq!(provenance["development_build"], false);
        assert_eq!(provenance["command_buffer"]["name"], GFX_CMD_NAME);
        assert_eq!(provenance["command_buffer"]["version"], GFX_CMD_VERSION);
        assert!(provenance["release_tag"].is_null());
        assert!(provenance["compiler"]["sha256"].as_str().is_some());

        let root = temp_dir("local_release_provenance");
        fs::create_dir_all(&root).expect("local release header directory");
        write_mobile_provenance_header(&root, &provenance).expect("local release header");
        assert!(fs::read_to_string(root.join("stasis_package_provenance.h"))
            .expect("read local release header")
            .contains("local release"));
        remove_temp(&root);
    }

    #[test]
    fn development_provenance_is_always_marked_dirty() {
        let provenance = local_provenance(true).expect("development provenance");
        assert_eq!(provenance["build_class"], "development");
        assert_eq!(provenance["development_build"], true);
        assert_eq!(provenance["dirty_state"], true);
    }

    #[test]
    fn release_provenance_rejects_substituted_renderer_sources() {
        let root = temp_dir("release_provenance_mismatch");
        let runtime = root.join("runtime");
        fs::create_dir_all(&runtime).expect("create runtime fixture");
        let compiler_name = executable_name("stasis");
        fs::copy(
            env::current_exe().expect("current test executable"),
            root.join(&compiler_name),
        )
        .expect("write compiler fixture");
        let mut runtime_sources = serde_json::Map::new();
        for name in MOBILE_RUNTIME_FILES {
            let path = runtime.join(name);
            fs::write(&path, format!("official {name}\n")).expect("write runtime fixture");
            runtime_sources.insert(
                format!("runtime/{name}"),
                Value::String(sha256_file(&path).expect("hash runtime fixture")),
            );
        }
        let thorvg = runtime.join("third_party/thorvg");
        fs::create_dir_all(&thorvg).expect("create ThorVG fixture");
        let thorvg_license = thorvg.join("LICENSE");
        fs::write(&thorvg_license, b"fixture MIT license\n").expect("write ThorVG fixture");
        runtime_sources.insert(
            "runtime/third_party/thorvg/LICENSE".to_string(),
            Value::String(sha256_file(&thorvg_license).expect("hash ThorVG fixture")),
        );
        let shells = root.join("mobile/shells/common");
        fs::create_dir_all(&shells).expect("create shell fixture");
        fs::write(shells.join("stasis_mobile_main.c"), b"official shell\n")
            .expect("write shell fixture");
        let mobile_shell_sources = content_hashes(&root.join("mobile/shells"), "mobile/shells")
            .expect("hash shell fixture");
        let android_runtime = root.join("mobile/android-runtime/arm64-v8a");
        fs::create_dir_all(&android_runtime).expect("create Android runtime fixture");
        fs::write(
            android_runtime.join("manifest.json"),
            b"fixture Android runtime\n",
        )
        .expect("write Android runtime fixture");
        let android_runtime_artifacts =
            content_hashes(&android_runtime, "mobile/android-runtime/arm64-v8a")
                .expect("hash Android runtime fixture");
        let manifest = json!({
            "schema": "stasis.release_provenance.v1",
            "release_tag": "nightly-20260719-131",
            "source_commit": "0123456789012345678901234567890123456789",
            "dirty_state": false,
            "development_build": false,
            "compiler": {
                "path": compiler_name,
                "sha256": sha256_file(&root.join(executable_name("stasis"))).expect("hash compiler"),
            },
            "runtime_sources": runtime_sources,
            "mobile_shell_sources": mobile_shell_sources,
            "android_runtime_artifacts": android_runtime_artifacts,
            "desktop_network_artifacts": {},
            "command_buffer": {"name": "gfx_cmd", "version": GFX_CMD_VERSION},
            "backends": ["sdl3"],
            "features": ["aot", "jit", "mobile-aot", "shared-renderer"],
            "dependencies": {
                "cargo_lock_sha256": "fixture",
                "cargo_packages": ["fixture 1.0.0 workspace"],
                "sdl3": "3.4.10-static",
                "sdl3_image": "3.4.4-static",
            },
        });
        let manifest_path = root.join(RELEASE_PROVENANCE_NAME);
        write_json_file(&manifest_path, &manifest).expect("write provenance fixture");
        verify_release_provenance(&manifest_path).expect("accept matching release");

        let library = root.join(DESKTOP_NETWORK_ARTIFACTS[0]);
        let runtime_library = root.join(DESKTOP_NETWORK_ARTIFACTS[1]);
        let header = root.join(*DESKTOP_NETWORK_ARTIFACTS.last().unwrap());
        fs::create_dir_all(library.parent().expect("library parent"))
            .expect("create desktop network library directory");
        fs::create_dir_all(header.parent().expect("header parent"))
            .expect("create desktop network include directory");
        let official_library = b"official desktop network library";
        fs::write(&library, official_library).expect("write desktop network library");
        if runtime_library != library {
            fs::write(&runtime_library, b"official desktop network runtime")
                .expect("write desktop network runtime");
        }
        fs::write(&header, b"official desktop network header")
            .expect("write desktop network header");
        let error = authenticate_bundled_desktop_network_artifacts_with_provenance(
            &library,
            Some(&runtime_library),
            &header,
            &manifest_path,
            false,
        )
        .expect_err("reject empty desktop network provenance");
        assert!(error.contains("does not authenticate prebuilt"));
        let mut absent_manifest = manifest.clone();
        absent_manifest
            .as_object_mut()
            .expect("provenance object")
            .remove("desktop_network_artifacts");
        write_json_file(&manifest_path, &absent_manifest)
            .expect("write provenance without desktop network map");
        let error = authenticate_bundled_desktop_network_artifacts_with_provenance(
            &library,
            Some(&runtime_library),
            &header,
            &manifest_path,
            false,
        )
        .expect_err("reject absent desktop network provenance");
        assert!(error.contains("does not authenticate prebuilt"));
        let mut network_manifest = manifest.clone();
        network_manifest["desktop_network_artifacts"] = json!({
            (DESKTOP_NETWORK_ARTIFACTS[0]): sha256_file(&library).expect("hash network library"),
            (DESKTOP_NETWORK_ARTIFACTS[1]): sha256_file(&runtime_library).expect("hash network runtime"),
            (*DESKTOP_NETWORK_ARTIFACTS.last().unwrap()): sha256_file(&header).expect("hash network header"),
        });
        write_json_file(&manifest_path, &network_manifest)
            .expect("write desktop network provenance fixture");
        authenticate_bundled_desktop_network_artifacts_with_provenance(
            &library,
            Some(&runtime_library),
            &header,
            &manifest_path,
            false,
        )
        .expect("authenticate desktop network artifacts");
        let substituted_path = root.join("substituted/stasis_network.lib");
        fs::create_dir_all(substituted_path.parent().expect("substitute parent"))
            .expect("create substitute directory");
        fs::copy(&library, &substituted_path).expect("copy substituted selected library");
        let error = authenticate_bundled_desktop_network_artifacts_with_provenance(
            &substituted_path,
            Some(&runtime_library),
            &header,
            &manifest_path,
            false,
        )
        .expect_err("reject selected artifact outside authenticated path");
        assert!(error.contains("is not the provenance-authenticated"));
        authenticate_bundled_desktop_network_artifacts_with_provenance(
            &library,
            Some(&runtime_library),
            &header,
            &manifest_path,
            true,
        )
        .expect("authenticate official artifacts for a development package");

        let mut development_manifest = network_manifest.clone();
        development_manifest["release_tag"] = json!("development-bootstrap-42");
        development_manifest["development_build"] = json!(true);
        development_manifest["dirty_state"] = json!(true);
        write_json_file(&manifest_path, &development_manifest)
            .expect("write development bootstrap provenance fixture");
        authenticate_bundled_desktop_network_artifacts_with_provenance(
            &library,
            Some(&runtime_library),
            &header,
            &manifest_path,
            true,
        )
        .expect("authenticate development bootstrap artifacts");
        fs::write(&header, b"substituted development network header")
            .expect("substitute development network header");
        let error = authenticate_bundled_desktop_network_artifacts_with_provenance(
            &library,
            Some(&runtime_library),
            &header,
            &manifest_path,
            true,
        )
        .expect_err("reject substituted development bootstrap artifact");
        assert!(error.contains("desktop network artifact hash mismatch"));
        fs::write(&header, b"official desktop network header")
            .expect("restore development network header");
        let error = authenticate_bundled_desktop_network_artifacts_with_provenance(
            &library,
            Some(&runtime_library),
            &header,
            &manifest_path,
            false,
        )
        .expect_err("reject development provenance for release package");
        assert!(error.contains("clean official"));
        write_json_file(&manifest_path, &network_manifest)
            .expect("restore official desktop network provenance fixture");

        fs::write(&library, b"substituted desktop network library")
            .expect("substitute desktop network library");
        let error = verify_release_provenance(&manifest_path)
            .expect_err("reject substituted desktop network library");
        assert!(error.contains("desktop network artifact hash mismatch"));
        fs::write(&library, official_library).expect("restore desktop network library");

        let mut unrecorded_manifest = network_manifest.clone();
        unrecorded_manifest["desktop_network_artifacts"]
            .as_object_mut()
            .expect("artifact map")
            .remove(DESKTOP_NETWORK_ARTIFACTS[1]);
        write_json_file(&manifest_path, &unrecorded_manifest)
            .expect("write incomplete desktop network provenance fixture");
        let error = verify_release_provenance(&manifest_path)
            .expect_err("reject incomplete desktop network provenance");
        assert!(error.contains("artifact set mismatch"));

        write_json_file(&manifest_path, &network_manifest)
            .expect("restore desktop network provenance fixture");
        fs::remove_file(&header).expect("remove desktop network header");
        let error = verify_release_provenance(&manifest_path)
            .expect_err("reject missing desktop network header");
        assert!(error.contains("failed to read provenance input"));
        fs::write(&header, b"official desktop network header")
            .expect("restore desktop network header");
        write_json_file(&manifest_path, &manifest).expect("restore legacy provenance fixture");

        let mut legacy_manifest = manifest.clone();
        legacy_manifest["command_buffer"]["version"] = json!(4);
        write_json_file(&manifest_path, &legacy_manifest).expect("write legacy provenance fixture");
        let error =
            verify_release_provenance(&manifest_path).expect_err("reject legacy render provenance");
        assert!(error.contains("schema 7 build"));

        let mut current_manifest = manifest.clone();
        current_manifest["command_buffer"]["version"] = json!(GFX_CMD_VERSION);
        write_json_file(&manifest_path, &current_manifest)
            .expect("write current provenance fixture");
        verify_release_provenance(&manifest_path).expect("accept current release");

        let mut wrong_family = current_manifest.clone();
        wrong_family["command_buffer"]["name"] = json!("other_cmd");
        write_json_file(&manifest_path, &wrong_family).expect("write wrong-family fixture");
        let error = verify_release_provenance(&manifest_path).expect_err("reject wrong family");
        assert!(error.contains("clean official gfx_cmd schema 7 build"));
        write_json_file(&manifest_path, &current_manifest).expect("restore current provenance");

        fs::write(
            runtime.join("stasis_graphics.c"),
            b"high-DPI worktree renderer\n",
        )
        .expect("substitute renderer");
        let error = verify_release_provenance(&manifest_path).expect_err("reject mismatch");
        assert!(error.contains("runtime hash mismatch for runtime/stasis_graphics.c"));
        fs::write(
            runtime.join("stasis_graphics.c"),
            "official stasis_graphics.c\n",
        )
        .expect("restore renderer");
        fs::write(
            shells.join("stasis_mobile_main.c"),
            b"substituted mobile shell\n",
        )
        .expect("substitute mobile shell");
        let error = verify_release_provenance(&manifest_path).expect_err("reject shell mismatch");
        assert!(error.contains("mobile shell source hashes do not match"));
        remove_temp(&root);
    }

    #[test]
    fn mobile_package_ids_are_valid_for_java_and_apple() {
        assert_eq!(
            mobile_package_id("mobile_game"),
            "com.stasislang.gamemobilex5fgame"
        );
        assert_eq!(
            mobile_package_id("123-game"),
            "com.stasislang.game123x2dgame"
        );
        assert_eq!(
            mobile_package_id("Chess TD"),
            "com.stasislang.gamechessx20td"
        );
        for name in ["mobile_game", "123-game", "Chess TD"] {
            let package_id = mobile_package_id(name);
            let component = package_id.rsplit('.').next().expect("package component");
            assert!(component
                .chars()
                .next()
                .is_some_and(|value| value.is_ascii_alphabetic()));
            assert!(component.chars().all(|value| value.is_ascii_alphanumeric()));
        }
    }

    #[test]
    fn android_prebuilt_runtime_authenticates_variant_and_rejects_drift() {
        let root = temp_dir("android_prebuilt_runtime_authentication");
        fs::create_dir_all(root.join("lib")).expect("create runtime lib directory");
        let runtime = root.join("lib/libstasis_mobile_runtime_host.a");
        fs::write(&runtime, b"host runtime fixture").expect("write runtime fixture");
        let runtime_hash = sha256_file(&runtime).expect("hash runtime fixture");
        let manifest = json!({
            "schema": "stasis.android_runtime.v1",
            "release_id": "nightly-20260929-747",
            "source_commit": "0123456789012345678901234567890123456789",
            "build_fingerprint": "8da401635ed8c6fa0da18e1389ac874c6aeef63f26fab72309852eea0ad49187",
            "target": "android-arm64",
            "abi": "arm64-v8a",
            "android_api": 26,
            "ndk_version": "27.0.12077973",
            "cmake_version": "3.22.1",
            "generator": "Ninja",
            "cxx_runtime": "c++_static",
            "runtime_abi_version": 2,
            "graphics_abi_version": 4,
            "dependencies": {"sdl3": "3.4.10", "sdl3_image": "3.4.4"},
            "compile_contract": {
                "build_type": "Release",
                "position_independent_code": true,
                "runtime_variants": ["offline", "host", "client", "dual"],
                "system_libraries": ["m", "dl", "OpenSLES", "log", "android", "GLESv1_CM", "GLESv2"],
            },
            "source_hashes": {
                "stasis_runtime": "11".repeat(32),
                "sdl3": "22".repeat(32),
                "sdl3_image": "33".repeat(32),
            },
            "runtime_variants": {"host": "lib/libstasis_mobile_runtime_host.a"},
            "files": {"lib/libstasis_mobile_runtime_host.a": runtime_hash},
        });
        write_json_file(&root.join("manifest.json"), &manifest).expect("write runtime manifest");
        let provenance = json!({
            "release_tag": "nightly-20260929-747",
            "source_commit": "0123456789012345678901234567890123456789",
        });
        let identity = validate_android_runtime_kit(&root, &provenance, "host")
            .expect("authenticate host runtime");
        assert_eq!(identity["variant"], "host");
        assert_eq!(identity["runtime_abi_version"], 2);

        fs::write(&runtime, b"substituted runtime fixture").expect("substitute runtime fixture");
        let error = validate_android_runtime_kit(&root, &provenance, "host")
            .expect_err("reject substituted runtime");
        assert!(error.contains("hash mismatch"));
        fs::write(&runtime, b"host runtime fixture").expect("restore runtime fixture");

        let error = validate_android_runtime_kit(&root, &provenance, "client")
            .expect_err("reject absent client variant");
        assert!(error.contains("missing the client variant"));
        remove_temp(&root);
    }

    #[test]
    fn android_prebuilt_runtime_is_limited_to_verified_release_packages() {
        let official = json!({
            "development_build": false,
            "release_tag": "nightly-20260929-747"
        });
        let local_release = json!({
            "development_build": false,
            "release_tag": Value::Null
        });
        let development = json!({
            "development_build": true,
            "release_tag": Value::Null
        });

        assert!(uses_prebuilt_android_runtime(
            PackageTarget::AndroidArm64,
            &official
        ));
        assert!(!uses_prebuilt_android_runtime(
            PackageTarget::AndroidArm64,
            &local_release
        ));
        assert!(!uses_prebuilt_android_runtime(
            PackageTarget::AndroidArm64,
            &development
        ));
        assert!(!uses_prebuilt_android_runtime(
            PackageTarget::AndroidX86_64,
            &official
        ));
    }

    #[test]
    fn native_network_client_package_targets_are_explicit() {
        let mut manifest = ProjectManifest::new("network_client".to_string());
        manifest.manifest_version = 2;
        manifest.capabilities = Some(ProjectCapabilities {
            network_client: true,
            ..ProjectCapabilities::default()
        });

        if cfg!(windows) {
            assert!(validate_network_client_target(&manifest, PackageTarget::Desktop).is_ok());
        } else {
            assert!(validate_network_client_target(&manifest, PackageTarget::Desktop).is_err());
        }
        assert!(validate_network_client_target(&manifest, PackageTarget::AndroidArm64).is_ok());
        assert!(validate_desktop_network_guest_contract(&manifest).is_ok());
        assert!(
            validate_mobile_network_guest_contract(&manifest, PackageTarget::AndroidArm64).is_ok()
        );
        for target in [
            PackageTarget::Web,
            PackageTarget::IosArm64,
            PackageTarget::IosSimulatorArm64,
        ] {
            let error = validate_network_client_target(&manifest, target)
                .expect_err("reject unsupported native client package target");
            assert!(error.contains("capabilities.network_client is not supported"));
            assert!(error.contains(target.as_str()));
        }

        manifest
            .capabilities
            .as_mut()
            .expect("capabilities")
            .network = true;
        let error = manifest
            .validate()
            .expect_err("reject simultaneous network host and client capabilities");
        assert_eq!(
            error,
            "capabilities.network and capabilities.network_client are mutually exclusive"
        );
    }

    #[test]
    fn native_network_client_release_preflight_compiles_release_aot() {
        let root = temp_dir("native_network_client_preflight");
        fs::create_dir_all(root.join("vendor/stasis/stdlib"))
            .expect("create network client vendor directory");
        fs::write(
            root.join(MANIFEST_NAME),
            r#"{"manifest_version":1,"name":"client","entry":"main.stasis","tests":"tests","output":"build","capabilities":{"network_client":true}}"#,
        )
        .expect("write network client manifest");
        fs::write(
            root.join("main.stasis"),
            "import \"/vendor/stasis/stdlib/network_client.stasis\"; function main(): i32 { return network_client_supported(); } function tick(): i32 { return 0; } function render(): i32 { return 0; }\n",
        )
        .expect("write network client entry");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src/stdlib/network_client.stasis"),
            root.join("vendor/stasis/stdlib/network_client.stasis"),
        )
        .expect("vendor network client stdlib");
        let workspace = load_workspace(Some(&root))
            .expect("load network client workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");

        let default_error = match compile_workspace_jit(&workspace) {
            Ok(_) => panic!("ordinary native JIT must not acquire browser mailbox shims"),
            Err(error) => error,
        };
        assert!(default_error.contains("stasis_web_network_supported"));
        let aot = compile_workspace_release_preflight(&workspace)
            .expect("client package release preflight");
        assert_eq!(
            aot.program_snapshot().unwrap().reachability_policy(),
            ReachabilityPolicy::Release
        );
        remove_temp(&root);
    }

    #[test]
    fn project_names_allow_internal_ascii_spaces() {
        assert!(validate_project_name("Chess TD").is_ok());
        for invalid in [" Chess TD", "Chess TD ", "Chess\tTD", "Chess/TD"] {
            assert!(
                validate_project_name(invalid).is_err(),
                "accepted {invalid:?}"
            );
        }
    }

    #[test]
    fn mobile_shells_are_platform_projects_over_one_shared_runtime() {
        let root = temp_dir("mobile_shells");
        let aot = root.join("aot");
        fs::create_dir_all(aot.join("apk_assets/stasis_game/assets"))
            .expect("create Android AOT assets");
        fs::create_dir_all(aot.join("ios_assets/stasis_game/assets"))
            .expect("create iOS AOT assets");
        let mut game = object::write::Object::new(
            object::BinaryFormat::Elf,
            object::Architecture::Aarch64,
            object::Endianness::Little,
        );
        fs::write(aot.join("game.o"), game.write().unwrap()).expect("write object");
        assert!(!android_requires_scene3d(&aot).unwrap());
        fs::write(
            aot.join("apk_assets/stasis_game/assets/manifest.json"),
            "{\"schema\":\"stasis-assets\",\"version\":1,\"assets\":[]}",
        )
        .expect("write Android asset manifest");
        fs::write(
            aot.join("apk_assets/stasis_game/assets/token.txt"),
            "@STASIS_APP_NAME@ @STASIS_PACKAGE_ID@",
        )
        .expect("write Android token asset");
        fs::write(
            aot.join("ios_assets/stasis_game/assets/manifest.json"),
            "{\"schema\":\"stasis-assets\",\"version\":1,\"assets\":[]}",
        )
        .expect("write iOS asset manifest");
        let workspace = Workspace {
            root: root.clone(),
            manifest: ProjectManifest {
                android: Some(AndroidProjectManifest {
                    application_id: "com.example.mobile".to_string(),
                    label: "Mobile Smoke".to_string(),
                    orientation: "fullSensor".to_string(),
                    version_code: 7,
                    version_name: "2.1.0".to_string(),
                    launcher_resources: None,
                }),
                graphics: Some(GraphicsProjectManifest {
                    sprite_atlas_page_size: Some(json!(1024)),
                    shrink_unused_sprites: true,
                }),
                ..ProjectManifest::new("mobile_smoke".to_string())
            },
            resolved_settings: Some(
                project_settings::resolve(None, CanonicalTarget::AndroidArm64, true)
                    .expect("resolve test project settings"),
            ),
        };

        let android = root.join("android-package");
        fs::create_dir_all(&android).expect("create Android staging");
        let provenance = local_provenance(true).expect("development provenance");
        assemble_mobile_shell(
            &workspace,
            PackageTarget::AndroidArm64,
            &aot,
            &android,
            &provenance,
            None,
            None,
        )
        .expect("assemble Android shell");
        let android_cmake =
            fs::read_to_string(android.join("android/app/src/main/cpp/CMakeLists.txt"))
                .expect("read Android CMake");
        assert!(android_cmake.contains("stasis_mobile_runtime"));
        assert!(android_cmake.contains("project(stasis_mobile_android C CXX)"));
        assert!(android_cmake.contains("published_aot_objects.cmake"));
        assert!(android_cmake.contains("STASIS_PUBLISHED_AOT_OBJECTS"));
        assert!(!android_cmake.contains("file(GLOB STASIS_AOT_OBJECTS"));
        assert!(android_cmake.contains("libmain.map"));
        assert!(android_cmake.contains("SDL3::SDL3-static"));
        assert!(android_cmake.contains("SDL3_image::SDL3_image-static"));
        assert!(android_cmake.contains("set_property(TARGET main PROPERTY LINKER_LANGUAGE CXX)"));
        assert!(android_cmake.contains("-Wl,--gc-sections"));
        assert!(android_cmake.contains("-flto"));
        assert!(!android_cmake.contains("stasis_dynload"));
        assert!(android_cmake.contains("STASIS_NETWORK_ENABLED 0"));
        assert!(android_cmake.contains("STASIS_NETWORK_CLIENT_ENABLED 0"));
        let android_gradle = fs::read_to_string(android.join("android/app/build.gradle"))
            .expect("read Android Gradle");
        assert!(android_gradle.contains("applicationId 'com.example.mobile'"));
        assert!(android_gradle.contains("versionCode 7"));
        assert!(android_gradle.contains("versionName '2.1.0'"));
        let android_manifest =
            fs::read_to_string(android.join("android/app/src/main/AndroidManifest.xml"))
                .expect("read Android manifest");
        assert!(android_manifest.contains("android:appCategory=\"game\""));
        assert!(android_manifest.contains("0x00020000"));
        assert!(android_manifest.contains(
            "android:name=\"android.window.PROPERTY_COMPAT_ALLOW_ORIENTATION_OVERRIDE\""
        ));
        assert!(android_manifest.contains(
            "android:name=\"android.window.PROPERTY_COMPAT_ALLOW_USER_ASPECT_RATIO_OVERRIDE\""
        ));
        assert!(android_manifest.contains("android.intent.action.VIEW"));
        assert!(android_manifest.contains("android:mimeType=\"application/json\""));
        assert!(android_manifest.contains("android:mimeType=\"application/octet-stream\""));
        assert!(android_manifest.matches("android:value=\"false\"").count() >= 2);
        assert!(android_manifest.contains("android:label=\"Mobile Smoke\""));
        assert!(!android_manifest.contains("android:icon="));
        assert!(android_manifest.contains("android:screenOrientation=\"fullSensor\""));
        assert!(!android_manifest.contains("android.permission.INTERNET"));
        assert!(!android_manifest.contains("PROVISION_NETWORK_CLIENT"));
        assert!(!android_manifest.contains("<activity-alias"));
        let mobile_main = fs::read_to_string(android.join("common/stasis_mobile_main.c"))
            .expect("read shared mobile main")
            .replace("\r\n", "\n");
        assert!(mobile_main.contains("stasis_mobile_runtime_last_entry_result"));
        assert!(mobile_main.contains("stasis_mobile_runtime_last_entry"));
        assert!(mobile_main.contains("#define STASIS_SPRITE_ATLAS_PAGE_SIZE 1024"));
        assert!(mobile_main.contains("#define STASIS_SHRINK_UNUSED_SPRITES 1"));
        assert!(mobile_main.contains("stasis_gfx_set_shrink_unused_sprites(1)"));
        assert!(mobile_main
            .contains("stasis_gfx_set_sprite_atlas_page_size(STASIS_SPRITE_ATLAS_PAGE_SIZE)"));
        assert!(mobile_main.contains("entry_failure"));
        assert!(mobile_main.contains("Stasis seam:"));
        assert!(mobile_main.contains("seam_state_checksum"));
        assert!(mobile_main.contains("resource_state"));
        assert!(mobile_main.contains("renderer_generation"));
        assert!(mobile_main.contains("restore_failures"));
        assert!(mobile_main.contains("frame == 1"));
        assert!(mobile_main.contains("frame % 30 == 0"));
        assert!(mobile_main.contains("stasis_desktop_network_present_join_card();"));
        assert!(mobile_main.contains(
            "#if defined(__APPLE__) && !defined(__ANDROID__) && defined(STASIS_NETWORK_ENABLED)"
        ));
        assert!(mobile_main.contains("stasis_mobile_network_present_join_url();"));
        assert!(mobile_main.contains("if (seam_test_id != NULL && seam_test_id[0] != '\\0')"));
        assert!(mobile_main.contains("STASIS_ASSET_MANIFEST_SHA256"));
        assert!(mobile_main.contains("audio_queued_before"));
        assert!(mobile_main.contains("audio_nonzero_after_prefix"));
        assert!(mobile_main.contains("audio_replay_matches"));
        assert!(mobile_main.contains("stasis_set_recording_audio_config(1)"));
        assert!(!mobile_main.contains("}\n#if defined(STASIS_ENABLE_SEAM_TESTS)\n    else if"));
        let android_activity = fs::read_to_string(
            android.join("android/app/src/main/java/com/stasislang/game/MainActivity.java"),
        )
        .expect("read Android activity");
        assert_eq!(android_activity.matches("System.loadLibrary").count(), 1);
        assert!(android_activity.contains("System.loadLibrary(\"main\")"));
        assert!(android_activity.contains("stasis.seam_test_id"));
        assert!(android_activity.contains("BuildConfig.STASIS_SEAM_TESTS"));
        assert!(android_activity.contains("nativeSetSeamTestId"));
        assert!(android_activity.contains("nativeSetAssetManifestSha256"));
        assert!(android_activity.contains("getManifestSha256"));
        assert!(android_activity.contains("stageStartupReplay"));
        assert!(android_activity.contains("requestReplayImport"));
        assert!(android_activity.contains("requestReplayExport"));
        assert!(android_activity
            .contains("private static final String STASIS_ANDROID_ORIENTATION = \"fullSensor\";"));
        assert!(!android_activity.contains("@STASIS_ANDROID_ORIENTATION@"));
        assert!(android_activity.contains("public void setOrientationBis"));
        assert!(android_activity.contains("ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE"));
        assert!(android_activity.contains("ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT"));
        assert!(android_activity.contains("ActivityInfo.SCREEN_ORIENTATION_FULL_SENSOR"));
        assert!(
            android_activity.contains("super.setOrientationBis(width, height, resizable, hint);")
        );

        let mut landscape_workspace = workspace.clone();
        landscape_workspace
            .manifest
            .android
            .as_mut()
            .expect("Android manifest")
            .orientation = "sensorLandscape".to_string();
        let android_landscape = root.join("android-landscape-package");
        fs::create_dir_all(&android_landscape).expect("create landscape Android staging");
        assemble_mobile_shell(
            &landscape_workspace,
            PackageTarget::AndroidArm64,
            &aot,
            &android_landscape,
            &provenance,
            None,
            None,
        )
        .expect("assemble landscape Android shell");
        let landscape_activity = fs::read_to_string(
            android_landscape
                .join("android/app/src/main/java/com/stasislang/game/MainActivity.java"),
        )
        .expect("read landscape Android activity");
        assert!(landscape_activity.contains(
            "private static final String STASIS_ANDROID_ORIENTATION = \"sensorLandscape\";"
        ));
        assert!(!landscape_activity.contains("@STASIS_ANDROID_ORIENTATION@"));
        let landscape_manifest =
            fs::read_to_string(android_landscape.join("android/app/src/main/AndroidManifest.xml"))
                .expect("read landscape Android manifest");
        assert!(landscape_manifest.contains("android:screenOrientation=\"sensorLandscape\""));

        let android_jni =
            fs::read_to_string(android.join("android/app/src/main/cpp/stasis_android_assets.c"))
                .expect("read Android JNI bridge");
        assert!(android_jni.contains("STASIS_ENABLE_TEST_INPUT"));
        let android_gradle = fs::read_to_string(android.join("android/app/build.gradle"))
            .expect("read Android Gradle build");
        assert!(android_gradle.contains("stasisSeamTests"));
        let android_cmake =
            fs::read_to_string(android.join("android/app/src/main/cpp/CMakeLists.txt"))
                .expect("read Android CMake project");
        assert!(android_cmake.contains("STASIS_ENABLE_SEAM_TESTS"));
        assert!(android_cmake.contains("stasis_android_external_url.c"));
        assert!(android_jni.contains("STASIS_SEAM_TEST_ID"));
        assert!(android_jni.contains("nativeSetAssetManifestSha256"));
        assert!(android_jni.contains("STASIS_ASSET_MANIFEST_SHA256"));
        assert!(android_jni.contains("nativeSetReplayPath"));
        assert!(android_jni.contains("nativeSetReplayImportError"));
        let replay_saf = fs::read_to_string(
            android.join("android/app/src/main/java/com/stasislang/shell/StasisReplaySaf.java"),
        )
        .expect("read Android replay SAF helper");
        assert!(replay_saf.contains("MAX_REPLAY_BYTES = 256L * 1024L * 1024L"));
        assert!(replay_saf.contains("publishAtomically"));
        assert!(replay_saf.contains("exportReplay"));
        let runtime_header = fs::read_to_string(android.join("runtime/stasis_mobile_runtime.h"))
            .expect("read shared mobile runtime header");
        assert!(runtime_header.contains("typedef int32_t (*StasisMobileI32Entry)(void)"));
        assert!(runtime_header.contains("STASIS_MOBILE_RUNTIME_ABI_VERSION 2"));
        assert!(runtime_header.contains("stasis_mobile_runtime_last_entry(void)"));
        assert!(android.join("runtime/stasis_display_scale.h").is_file());
        assert!(android.join("runtime/stasis_asset_path.h").is_file());
        assert!(android.join("runtime/stasis_platform_storage.c").is_file());
        assert!(android.join("runtime/stasis_platform_storage.h").is_file());
        assert!(android.join("runtime/stasis_platform_services.c").is_file());
        assert!(android.join("runtime/stasis_platform_services.h").is_file());
        assert!(android.join("runtime/stasis_render_contract.h").is_file());
        assert!(android
            .join("runtime/stasis_renderer_lifecycle.h")
            .is_file());
        assert!(android
            .join("runtime/stasis_performance_metrics.h")
            .is_file());
        assert!(android
            .join("android/app/src/main/assets/stasis_game/assets/manifest.json")
            .is_file());
        assert!(android
            .join("android/app/src/main/assets/stasis_game/stasis_asset_base.marker")
            .is_file());
        assert_eq!(
            fs::read_to_string(
                android.join("android/app/src/main/assets/stasis_game/assets/token.txt")
            )
            .expect("read packaged token asset"),
            "@STASIS_APP_NAME@ @STASIS_PACKAGE_ID@"
        );
        let java = fs::read_to_string(
            android.join("android/app/src/main/java/com/stasislang/game/MainActivity.java"),
        )
        .expect("read Android activity");
        let packaged_assets = fs::read_to_string(
            android
                .join("android/app/src/main/java/com/stasislang/shell/StasisPackagedAssets.java"),
        )
        .unwrap();
        assert!(packaged_assets.contains("MARKER_SCHEMA = \"stasis.android.packaged-assets\""));
        assert!(packaged_assets.contains("verifyAssets(manifest)"));
        assert!(packaged_assets.contains("removeExtractedAssets"));
        assert!(!packaged_assets.contains("copyAssetTree"));
        assert!(java.contains("StasisPackagedAssets.Result"));
        assert!(java.contains("packageInfo.lastUpdateTime"));
        assert!(java.contains("INVALID_ASSET_ROOT"));
        assert!(java.contains("Packaged assets mode="));
        assert!(java.contains("event.getPointerCount() >= 3"));
        assert!(java.contains("boolean STASIS_PERFORMANCE_HUD = true;"));
        assert!(java.contains("nativeReadPerformanceMetrics"));
        assert!(java.contains("nativeSetPerformanceMetricsEnabled(show)"));
        assert!(java.contains("nativeReadRuntimeError"));
        assert!(java.contains("guest render"));
        assert!(java.contains("host replay"));
        assert!(java.contains("frame work"));
        assert!(java.contains("appendWorkload"));
        assert!(!java.contains("percentile("));
        assert!(java.contains("performanceHud.setSingleLine(false)"));
        assert!(java.contains("new AndroidAssetSource(getAssets())"));
        assert!(java.contains("Packaged asset verification failed before runtime startup"));
        assert!(java.contains("Intent.ACTION_VIEW"));
        assert!(java.contains("externalUrlHostActive"));
        assert!(java.contains("setOnApplyWindowInsetsListener"));
        let jni =
            fs::read_to_string(android.join("android/app/src/main/cpp/stasis_android_assets.c"))
                .expect("read Android asset bridge");
        assert!(jni.contains("Java_com_example_mobile_MainActivity_nativeSetAssetRoot"));
        assert!(jni.contains("Java_com_example_mobile_MainActivity_nativeReadPerformanceMetrics"));
        assert!(
            jni.contains("Java_com_example_mobile_MainActivity_nativeSetPerformanceMetricsEnabled")
        );
        assert!(jni.contains("Java_com_example_mobile_MainActivity_nativeReadRuntimeError"));
        assert!(jni.contains("stasis_host_get_latest_performance_metrics_v1"));
        assert!(!jni.contains("@STASIS_"));
        let runtime_source = fs::read_to_string(android.join("runtime/stasis_mobile_runtime.c"))
            .expect("read shared mobile runtime source");
        assert!(runtime_source.contains("stasis_host_set_performance_metrics"));

        let ios = root.join("ios-package");
        fs::create_dir_all(&ios).expect("create iOS staging");
        assemble_mobile_shell(
            &workspace,
            PackageTarget::IosArm64,
            &aot,
            &ios,
            &provenance,
            None,
            None,
        )
        .expect("assemble iOS shell");
        let project = fs::read_to_string(ios.join("ios/StasisMobile.xcodeproj/project.pbxproj"))
            .expect("read Xcode project");
        let config =
            fs::read_to_string(ios.join("ios/StasisMobile.xcconfig")).expect("read Xcode config");
        assert!(project
            .contains("HEADER_SEARCH_PATHS = (\"$(inherited)\", \"$(PROJECT_DIR)/../runtime\""));
        assert_eq!(
            project
                .matches("HEADER_SEARCH_PATHS = (\"$(inherited)\", ")
                .count(),
            2
        );
        assert!(project.contains("stasis_mobile_runtime.c in Sources"));
        assert!(project.contains("stasis_platform_services.c in Sources"));
        assert!(project.contains("published_replay_identity.c in Sources"));
        assert!(project.contains("stasis_replay_consumer.c in Sources"));
        assert!(project.contains("cJSON.c in Sources"));
        assert!(!project.contains("stasis_platform_storage.c in Sources"));
        assert!(config.contains("$(PROJECT_DIR)/../aot/game.o"));
        assert!(config.contains("STASIS_SDL_PLATFORM = ios-arm64"));
        assert!(config.contains("SDL3.xcframework/$(STASIS_SDL_PLATFORM)"));
        assert!(config.contains(
            "OTHER_LDFLAGS = $(inherited) -framework UIKit -framework SDL3 -framework SDL3_image"
        ));
        assert!(project.contains("STASIS_SDL_PLATFORM:-ios-arm64"));
        assert!(project.contains(".xcframework/${platform}/"));
        assert!(ios.join("runtime/stasis_display_scale.h").is_file());
        assert!(ios.join("runtime/stasis_asset_path.h").is_file());
        assert!(ios.join("runtime/stasis_render_contract.h").is_file());
        assert!(ios.join("runtime/stasis_renderer_lifecycle.h").is_file());
        assert!(ios.join("runtime/stasis_performance_metrics.h").is_file());
        assert!(ios.join("runtime/stasis_platform_storage.c").is_file());
        assert!(ios.join("runtime/stasis_platform_storage.h").is_file());
        assert!(ios.join("runtime/stasis_platform_services.c").is_file());
        assert!(ios.join("runtime/stasis_platform_services.h").is_file());
        assert!(config.contains("@executable_path/Frameworks"));
        assert!(project.contains("Embed SDL frameworks"));
        assert!(ios
            .join("ios/StasisMobile/stasis_game/assets/manifest.json")
            .is_file());
        assert!(ios
            .join("ios/StasisMobile/stasis_game/stasis_asset_base.marker")
            .is_file());
        let ios_info = fs::read_to_string(ios.join("ios/StasisMobile/Info.plist"))
            .expect("read non-network iOS Info.plist");
        assert!(!ios_info.contains("NSLocalNetworkUsageDescription"));
        assert_eq!(
            ios_info
                .matches("<key>UISupportedInterfaceOrientations</key>")
                .count(),
            1
        );
        assert!(ios_info.contains(
            "<array><string>UIInterfaceOrientationLandscapeLeft</string><string>UIInterfaceOrientationLandscapeRight</string></array>"
        ));
        assert!(!ios_info.contains("UIInterfaceOrientationPortrait"));
        assert!(!config.contains("STASIS_NETWORK_ENABLED"));
        assert!(!config.contains("network/libstasis_network.a"));
        assert!(!project.contains("@STASIS_"));

        let ios_simulator = root.join("ios-simulator-package");
        fs::create_dir_all(&ios_simulator).expect("create iOS simulator staging");
        assemble_mobile_shell(
            &workspace,
            PackageTarget::IosSimulatorArm64,
            &aot,
            &ios_simulator,
            &provenance,
            None,
            None,
        )
        .expect("assemble iOS simulator shell");
        let simulator_config = fs::read_to_string(ios_simulator.join("ios/StasisMobile.xcconfig"))
            .expect("read iOS simulator config");
        assert!(simulator_config.contains("STASIS_SDL_PLATFORM = ios-arm64_x86_64-simulator"));
        assert!(simulator_config.contains("SDKROOT = iphonesimulator"));
        assert!(simulator_config.contains("SUPPORTED_PLATFORMS = iphonesimulator"));

        let mut network_workspace = workspace.clone();
        network_workspace.manifest.manifest_version = 2;
        network_workspace.manifest.capabilities = Some(ProjectCapabilities {
            network: true,
            ..ProjectCapabilities::default()
        });
        network_workspace.manifest.web = Some(WebProjectManifest {
            entry: "src/main.stasis".to_string(),
            replay: false,
            loading_font: None,
            viewport: None,
            atlas_budget_bytes: None,
            portal: None,
        });
        let ios_network = root.join("ios-network-package");
        fs::create_dir_all(ios_network.join("ios/network/include"))
            .expect("create iOS network staging fixture");
        fs::write(
            ios_network.join("ios/network/libstasis_network.a"),
            b"fixture static library",
        )
        .expect("write iOS network library fixture");
        fs::write(
            ios_network.join("ios/network/include/stasis_network.h"),
            b"/* fixture network header */\n",
        )
        .expect("write iOS network header fixture");
        let guest_bundle = root.join("network_guest.bundle");
        fs::write(&guest_bundle, b"fixture guest bundle")
            .expect("write network guest bundle fixture");
        fs::write(
            guest_bundle.with_extension("bundle.json"),
            b"{\"schema\":\"stasis.network_guest_bundle.v1\"}\n",
        )
        .expect("write network guest metadata fixture");
        let mut ios_network_provenance = provenance.clone();
        ios_network_provenance["project_configuration"] = project_settings::provenance_summary(
            &project_settings::resolve(None, CanonicalTarget::IosArm64, true)
                .expect("resolve legacy iOS settings")
                .configuration,
        );
        assemble_mobile_shell(
            &network_workspace,
            PackageTarget::IosArm64,
            &aot,
            &ios_network,
            &ios_network_provenance,
            Some(&guest_bundle),
            Some(&mobile_network_artifact_fixture()),
        )
        .expect("assemble network-enabled iOS shell");
        let network_config = fs::read_to_string(ios_network.join("ios/StasisMobile.xcconfig"))
            .expect("read network iOS config");
        assert!(network_config.contains("STASIS_NETWORK_ENABLED=1"));
        assert!(network_config.contains("$(PROJECT_DIR)/network/include"));
        assert!(network_config.contains("$(PROJECT_DIR)/network/libstasis_network.a"));
        let network_info = fs::read_to_string(ios_network.join("ios/StasisMobile/Info.plist"))
            .expect("read network iOS Info.plist");
        assert!(network_info.contains("NSLocalNetworkUsageDescription"));
        assert!(network_info.contains("mobile_smoke uses your local network"));
        assert!(!network_info.contains("NSBonjourServices"));
        for host in [false, true] {
            let mut local = network_workspace.clone();
            local.manifest.manifest_version = 3;
            local.manifest.capabilities = Some(ProjectCapabilities {
                network: host,
                network_client: true,
                ..ProjectCapabilities::default()
            });
            let features = if host {
                vec!["host", "client"]
            } else {
                vec!["client"]
            };
            local.manifest.libraries = Some(
                serde_json::from_value(json!({
                    "selections": {"stasis.network": {"features": features}}
                }))
                .expect("local play libraries"),
            );
            let local = local
                .resolve_for(CanonicalTarget::IosArm64)
                .expect("resolve iOS roles");
            let mut receipt = ios_network_provenance.clone();
            receipt["project_configuration"] = project_settings::provenance_summary(
                local.project_configuration().expect("local play config"),
            );
            let stage = root.join(if host { "dual-ios" } else { "client-ios" });
            fs::create_dir_all(stage.join("ios/network/include")).unwrap();
            for path in [
                "ios/network/libstasis_network.a",
                "ios/network/include/stasis_network.h",
            ] {
                fs::copy(ios_network.join(path), stage.join(path)).unwrap();
            }
            assemble_mobile_shell(
                &local,
                PackageTarget::IosArm64,
                &aot,
                &stage,
                &receipt,
                host.then_some(guest_bundle.as_path()),
                Some(&mobile_network_artifact_fixture()),
            )
            .expect("assemble local play iOS");
            let config = fs::read_to_string(stage.join("ios/StasisMobile.xcconfig")).unwrap();
            assert_eq!(config.contains("STASIS_NETWORK_ENABLED=1"), host);
            assert!(config.contains("STASIS_NETWORK_CLIENT_ENABLED=1"));
            assert!(config.contains("libstasis_network.a"));
            let info = fs::read_to_string(stage.join("ios/StasisMobile/Info.plist")).unwrap();
            assert!(info.contains("NSLocalNetworkUsageDescription"));
            assert!(info.contains("_stasis._tcp"));

            let android = local
                .resolve_for(CanonicalTarget::AndroidArm64)
                .expect("resolve Android roles");
            receipt["project_configuration"] = project_settings::provenance_summary(
                android
                    .project_configuration()
                    .expect("Android local play config"),
            );
            let stage = root.join(if host {
                "dual-android"
            } else {
                "client-android"
            });
            let cpp = stage.join("android/app/src/main/cpp");
            fs::create_dir_all(cpp.join("network/include")).unwrap();
            fs::write(cpp.join("network/libstasis_network_v1.so"), b"fixture").unwrap();
            fs::write(cpp.join("network/include/stasis_network.h"), b"fixture").unwrap();
            assemble_mobile_shell(
                &android,
                PackageTarget::AndroidArm64,
                &aot,
                &stage,
                &receipt,
                host.then_some(guest_bundle.as_path()),
                Some(&mobile_network_artifact_fixture()),
            )
            .expect("assemble local play Android");
            let manifest =
                fs::read_to_string(stage.join("android/app/src/main/AndroidManifest.xml")).unwrap();
            assert_eq!(manifest.contains("PROVISION_NETWORK_CLIENT"), !host);
            assert_eq!(manifest.contains(".NetworkJoin"), !host);
            let cmake = fs::read_to_string(cpp.join("CMakeLists.txt")).unwrap();
            assert!(cmake.contains("STASIS_NETWORK_CLIENT_ENABLED 1"));
            assert_eq!(cmake.contains("STASIS_NETWORK_ENABLED 1"), host);
            let package: Value = serde_json::from_str(
                &fs::read_to_string(stage.join("stasis_mobile_package.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(
                package["android_runtime"]["variant"],
                if host { "dual" } else { "client" }
            );
        }
        let network_receipt: Value = serde_json::from_str(
            &fs::read_to_string(ios_network.join("stasis_mobile_package.json"))
                .expect("read network iOS package receipt"),
        )
        .expect("parse network iOS package receipt");
        assert_eq!(network_receipt["network"], true);
        assert_eq!(
            network_receipt["network_library"],
            "ios/network/libstasis_network.a"
        );
        assert_eq!(
            network_receipt["network_header"],
            "ios/network/include/stasis_network.h"
        );
        assert_eq!(
            network_receipt["network_guest_bundle"],
            "ios/StasisMobile/stasis_game/network_guest.bundle"
        );
        assert!(network_receipt.get("network_artifact").is_none());
        assert_eq!(
            network_receipt["project_configuration"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([
                "settings".to_string(),
                "settings_sha256".to_string(),
                "target".to_string(),
            ])
        );
        let network_asset_root = ios_network.join("ios/StasisMobile/stasis_game");
        assert!(network_asset_root.join("network_guest.bundle").is_file());
        assert!(network_asset_root
            .join("network_guest.bundle.json")
            .is_file());
        assert!(network_asset_root.join("assets/manifest.json").is_file());
        assert!(ios_network
            .join("ios/network/libstasis_network.a")
            .is_file());
        assert!(ios_network
            .join("ios/network/include/stasis_network.h")
            .is_file());
        let network_main = fs::read_to_string(ios_network.join("ios/StasisMobile/main.m"))
            .expect("read network iOS SDL3 main wrapper");
        assert_eq!(network_main.trim(), "#include <SDL3/SDL_main.h>");
        let network_presenter =
            fs::read_to_string(ios_network.join("ios/StasisMobile/stasis_ios_network.m"))
                .expect("read network iOS native presenter");
        assert!(network_presenter.contains("stasis_mobile_network_present_join_url"));
        assert!(network_presenter.contains("stasis_mobile_network_copy_join_url"));
        assert!(network_presenter.contains("alertControllerWithTitle:@\"mobile_smoke\""));
        assert!(network_presenter.contains("message:joinURL"));
        assert!(!network_presenter.contains("@STASIS_"));
        assert!(!network_presenter.contains("Join Maddox"));
        assert!(!network_presenter.contains("NSLog"));
        assert!(!network_presenter.contains("printf"));
        assert!(
            fs::read_to_string(ios_network.join("ios/StasisMobile.xcodeproj/project.pbxproj"))
                .expect("read network iOS Xcode project")
                .contains("stasis_ios_network.m in Sources")
        );
        let ios_external_url =
            fs::read_to_string(ios_network.join("ios/StasisMobile/stasis_ios_external_url.m"))
                .expect("read iOS external URL adapter");
        assert!(
            ios_external_url.contains("openURL:target options:@{} completionHandler:completion")
        );
        assert!(
            fs::read_to_string(ios_network.join("ios/StasisMobile.xcodeproj/project.pbxproj"))
                .expect("read iOS Xcode project")
                .contains("stasis_ios_external_url.m in Sources")
        );

        game.add_symbol(object::write::Symbol {
            name: b"stasis_jit_scene3d".to_vec(),
            value: 0,
            size: 0,
            kind: object::SymbolKind::Text,
            scope: object::SymbolScope::Unknown,
            weak: false,
            section: object::write::SymbolSection::Undefined,
            flags: object::SymbolFlags::None,
        });
        fs::write(aot.join("game.o"), game.write().unwrap()).unwrap();
        assert!(android_requires_scene3d(&aot).unwrap());
        let android_network = root.join("android-network-package");
        fs::create_dir_all(android_network.join("android/app/src/main/cpp/network/include"))
            .expect("create Android network staging fixture");
        fs::write(
            android_network.join("android/app/src/main/cpp/network/libstasis_network_v1.so"),
            b"fixture Android shared library",
        )
        .expect("write Android network library fixture");
        fs::write(
            android_network.join("android/app/src/main/cpp/network/include/stasis_network.h"),
            b"/* fixture Android network header */\n",
        )
        .expect("write Android network header fixture");
        let mut android_network_provenance = provenance.clone();
        android_network_provenance["project_configuration"] = project_settings::provenance_summary(
            &project_settings::resolve(None, CanonicalTarget::AndroidArm64, true)
                .expect("resolve legacy Android settings")
                .configuration,
        );
        assemble_mobile_shell(
            &network_workspace,
            PackageTarget::AndroidArm64,
            &aot,
            &android_network,
            &android_network_provenance,
            Some(&guest_bundle),
            Some(&mobile_network_artifact_fixture()),
        )
        .expect("assemble network-enabled Android shell");
        let android_network_cmake =
            fs::read_to_string(android_network.join("android/app/src/main/cpp/CMakeLists.txt"))
                .expect("read network Android CMake");
        assert!(android_network_cmake.contains("STASIS_NETWORK_ENABLED 1"));
        assert!(android_network_cmake.contains("network/libstasis_network_v1.so"));
        assert!(android_network_cmake.contains("set(STASIS_NETWORK_LIBRARY_KIND SHARED)"));
        let android_network_manifest =
            fs::read_to_string(android_network.join("android/app/src/main/AndroidManifest.xml"))
                .expect("read network Android manifest");
        assert!(android_network_manifest.contains("android.permission.INTERNET"));
        assert!(android_network_manifest.contains("0x00030000"));
        assert!(!android_network_manifest.contains("PROVISION_NETWORK_CLIENT"));
        let android_network_receipt: Value = serde_json::from_str(
            &fs::read_to_string(android_network.join("stasis_mobile_package.json"))
                .expect("read network Android package receipt"),
        )
        .expect("parse network Android package receipt");
        let legacy_mobile_receipt_keys = BTreeSet::from([
            "schema",
            "target",
            "name",
            "app_name",
            "package_id",
            "android_orientation",
            "android_version_code",
            "android_version_name",
            "android_gles_version",
            "aot_manifest",
            "provenance",
            "project_configuration",
            "development_build",
            "android_launcher_resources",
            "assets",
            "network",
            "network_client",
            "network_library",
            "network_header",
            "network_guest_bundle",
            "android_runtime",
        ]);
        assert_eq!(
            android_network_receipt["schema"],
            "stasis.mobile_package.v2"
        );
        assert_eq!(
            android_network_receipt
                .as_object()
                .expect("legacy mobile receipt object")
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>(),
            legacy_mobile_receipt_keys
        );
        assert_eq!(
            android_network_receipt["network_library"],
            "android/app/src/main/cpp/network/libstasis_network_v1.so"
        );
        assert_eq!(
            android_network_receipt["network_header"],
            "android/app/src/main/cpp/network/include/stasis_network.h"
        );
        assert_eq!(
            android_network_receipt["network_guest_bundle"],
            "android/app/src/main/assets/stasis_game/network_guest.bundle"
        );
        assert!(android_network_receipt.get("network_artifact").is_none());
        assert!(android_network
            .join("android/app/src/main/cpp/network/libstasis_network_v1.so")
            .is_file());
        assert!(!android_network
            .join("android/app/src/main/cpp/network/libstasis_network.a")
            .exists());
        assert!(android_network
            .join("android/app/src/main/assets/stasis_game/network_guest.bundle")
            .is_file());

        let mut client_workspace = workspace.clone();
        client_workspace.manifest.manifest_version = 2;
        client_workspace.manifest.capabilities = Some(ProjectCapabilities {
            network_client: true,
            ..ProjectCapabilities::default()
        });
        let android_client = root.join("android-client-package");
        fs::create_dir_all(android_client.join("android/app/src/main/cpp/network/include"))
            .expect("create Android client network staging fixture");
        fs::write(
            android_client.join("android/app/src/main/cpp/network/libstasis_network_v1.so"),
            b"fixture Android client shared library",
        )
        .expect("write Android client network library fixture");
        fs::write(
            android_client.join("android/app/src/main/cpp/network/include/stasis_network.h"),
            b"/* fixture Android client network header */\n",
        )
        .expect("write Android client network header fixture");
        assemble_mobile_shell(
            &client_workspace,
            PackageTarget::AndroidArm64,
            &aot,
            &android_client,
            &android_network_provenance,
            None,
            Some(&mobile_network_artifact_fixture()),
        )
        .expect("assemble network-client Android shell");
        let client_cmake =
            fs::read_to_string(android_client.join("android/app/src/main/cpp/CMakeLists.txt"))
                .expect("read client Android CMake");
        assert!(client_cmake.contains("STASIS_NETWORK_CLIENT_ENABLED 1"));
        assert!(client_cmake.contains("STASIS_NETWORK_ENABLED 0"));
        assert!(client_cmake.contains("network/include"));
        let client_manifest =
            fs::read_to_string(android_client.join("android/app/src/main/AndroidManifest.xml"))
                .expect("read client Android manifest");
        assert!(client_manifest.contains("android.permission.INTERNET"));
        assert!(client_manifest.contains(
            "<permission android:name=\"com.example.mobile.permission.PROVISION_NETWORK_CLIENT\" android:protectionLevel=\"signature\""
        ));
        assert!(client_manifest.contains("<activity-alias android:name=\".NetworkJoin\""));
        assert!(client_manifest.contains("android:targetActivity=\".MainActivity\""));
        assert!(client_manifest.contains(
            "android:permission=\"com.example.mobile.permission.PROVISION_NETWORK_CLIENT\""
        ));
        let client_activity = fs::read_to_string(
            android_client.join("android/app/src/main/java/com/stasislang/game/MainActivity.java"),
        )
        .expect("read client Android activity");
        assert!(client_activity.contains("stasis.network_join_url"));
        assert!(client_activity.contains("intent.removeExtra"));
        assert!(client_activity.contains("NetworkJoinPolicy.acceptsComponent"));
        assert!(client_activity.contains("trusted ? intent.getStringExtra"));
        assert!(client_activity.contains("nativeProvisionNetworkClient"));
        assert!(client_activity.contains("nativeSetNetworkClientBackground(false)"));
        assert!(client_activity.contains("nativeSetNetworkClientBackground(true)"));
        assert!(client_activity.contains("nativeShutdownNetworkClient"));
        assert!(!client_activity.contains("@STASIS_NETWORK_CLIENT_ENABLED@"));
        let client_receipt: Value = serde_json::from_str(
            &fs::read_to_string(android_client.join("stasis_mobile_package.json"))
                .expect("read client Android package receipt"),
        )
        .expect("parse client Android package receipt");
        assert_eq!(client_receipt["schema"], "stasis.mobile_package.v2");
        assert_eq!(
            client_receipt
                .as_object()
                .expect("legacy client receipt object")
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>(),
            legacy_mobile_receipt_keys
        );
        assert_eq!(client_receipt["network"], false);
        assert_eq!(client_receipt["network_client"], true);
        assert_eq!(
            client_receipt["network_library"],
            "android/app/src/main/cpp/network/libstasis_network_v1.so"
        );
        assert_eq!(
            client_receipt["network_header"],
            "android/app/src/main/cpp/network/include/stasis_network.h"
        );
        assert!(client_receipt["network_guest_bundle"].is_null());
        assert!(client_receipt.get("network_artifact").is_none());
        assert!(!android_client
            .join("android/app/src/main/cpp/network/libstasis_network.a")
            .exists());
        assert!(!android_client
            .join("android/app/src/main/assets/stasis_game/network_guest.bundle")
            .exists());

        remove_temp(&root);
    }

    #[test]
    fn mobile_child_manifest_must_match_parent_target_and_configuration() {
        let configuration = json!({
            "target": "android-arm64",
            "settings_sha256": "0".repeat(64),
            "settings": {"channel": "string"},
        });
        let manifest = json!({
            "schema": "stasis.mobile_aot_bundle.v2",
            "target": "android-arm64",
            "project_configuration": configuration,
        });
        validate_mobile_aot_child_manifest(&manifest, PackageTarget::AndroidArm64, &configuration)
            .expect("matching child receipt");

        let mut wrong_target = manifest.clone();
        wrong_target["target"] = json!("android-x86_64");
        assert!(validate_mobile_aot_child_manifest(
            &wrong_target,
            PackageTarget::AndroidArm64,
            &configuration,
        )
        .unwrap_err()
        .contains("unexpected schema or target"));

        let mut stale_configuration = manifest;
        stale_configuration["project_configuration"]["settings_sha256"] = json!("1".repeat(64));
        assert!(validate_mobile_aot_child_manifest(
            &stale_configuration,
            PackageTarget::AndroidArm64,
            &configuration,
        )
        .unwrap_err()
        .contains("differs from package provenance"));
    }

    #[test]
    fn bundled_network_artifacts_resolve_from_a_relocated_toolchain_root() {
        let root = temp_dir("relocated_network_support");
        let executable = root.join("bin/stasis");
        let support = root.join("mobile/network");
        fs::create_dir_all(support.join("ios-arm64"))
            .expect("create relocated iOS support directory");
        fs::create_dir_all(support.join("ios-simulator-arm64"))
            .expect("create relocated iOS simulator support directory");
        fs::create_dir_all(support.join("include"))
            .expect("create relocated network include directory");
        fs::create_dir_all(executable.parent().expect("executable parent"))
            .expect("create relocated executable directory");
        fs::write(&executable, b"relocated stasis executable").expect("write executable fixture");
        fs::write(
            support.join("ios-arm64/libstasis_network.a"),
            b"relocated iOS network library",
        )
        .expect("write relocated network library");
        fs::write(
            support.join("ios-simulator-arm64/libstasis_network.a"),
            b"relocated iOS simulator network library",
        )
        .expect("write relocated simulator network library");
        fs::write(
            support.join("include/stasis_network.h"),
            b"/* relocated network header */\n",
        )
        .expect("write relocated network header");
        let artifacts =
            bundled_network_artifacts_for_executable(&executable, PackageTarget::IosArm64)
                .expect("resolve relocated network support")
                .expect("relocated support artifacts");
        assert_eq!(
            fs::canonicalize(artifacts.link_library).expect("canonicalize relocated library"),
            fs::canonicalize(support.join("ios-arm64/libstasis_network.a"))
                .expect("canonicalize expected library")
        );
        assert_eq!(
            fs::canonicalize(artifacts.header).expect("canonicalize relocated header"),
            fs::canonicalize(support.join("include/stasis_network.h"))
                .expect("canonicalize expected header")
        );
        let simulator_artifacts =
            bundled_network_artifacts_for_executable(&executable, PackageTarget::IosSimulatorArm64)
                .expect("resolve relocated iOS simulator support")
                .expect("relocated simulator support artifacts");
        assert_eq!(
            fs::canonicalize(simulator_artifacts.link_library)
                .expect("canonicalize relocated simulator library"),
            fs::canonicalize(support.join("ios-simulator-arm64/libstasis_network.a"))
                .expect("canonicalize expected simulator library")
        );
        assert_eq!(
            fs::canonicalize(simulator_artifacts.header)
                .expect("canonicalize relocated simulator header"),
            fs::canonicalize(support.join("include/stasis_network.h"))
                .expect("canonicalize expected simulator header")
        );
        remove_temp(&root);
    }

    #[test]
    fn legacy_android_network_stages_from_shared_only_toolchain_artifacts() {
        let root = temp_dir("legacy_android_shared_network");
        let executable = root.join("bin/stasis.exe");
        let support = root.join("mobile/network");
        fs::create_dir_all(&support).expect("create extracted toolchain support root");
        fs::create_dir_all(executable.parent().expect("executable parent"))
            .expect("create extracted toolchain bin directory");
        fs::create_dir_all(support.join("include"))
            .expect("create extracted toolchain network headers");
        fs::write(&executable, b"extracted stasis executable")
            .expect("write extracted executable fixture");
        fs::write(
            support.join("include/stasis_network.h"),
            b"/* extracted shared network header */\n",
        )
        .expect("write shared network header");

        for (target, target_name) in [
            (PackageTarget::AndroidArm64, "android-arm64"),
            (PackageTarget::AndroidX86_64, "android-x86_64"),
        ] {
            let source_library = support.join(target_name).join("libstasis_network_v1.so");
            fs::create_dir_all(source_library.parent().expect("library parent"))
                .expect("create extracted target library directory");
            fs::write(&source_library, format!("{target_name} shared library"))
                .expect("write shared network library");
            let staged = root.join("packages").join(target.as_str());
            let artifacts =
                stage_legacy_mobile_network_library_from_executable(&staged, target, &executable)
                    .expect("stage legacy Android network library from extracted toolchain");
            let staged_library =
                staged.join("android/app/src/main/cpp/network/libstasis_network_v1.so");
            assert_eq!(artifacts.source, "prebuilt-release");
            assert_eq!(
                fs::canonicalize(artifacts.runtime_library.expect("shared runtime artifact"))
                    .expect("canonicalize resolved Android shared library"),
                fs::canonicalize(&source_library).expect("canonicalize extracted shared library")
            );
            assert_eq!(
                fs::read(&staged_library).expect("read staged Android shared library"),
                fs::read(&source_library).expect("read extracted Android shared library")
            );
            assert!(staged
                .join("android/app/src/main/cpp/network/include/stasis_network.h")
                .is_file());
            assert!(!staged
                .join("android/app/src/main/cpp/network/libstasis_network.a")
                .exists());
        }

        remove_temp(&root);
    }

    #[test]
    fn desktop_network_assets_share_guest_root_outside_macos_app() {
        let requested = Path::new("dist/Game");
        let linked = Path::new("dist/Game.app/Contents/MacOS/Game");
        assert_eq!(
            release_asset_output_directory(requested, linked, true).unwrap(),
            Path::new("dist")
        );
        assert_eq!(
            release_asset_output_directory(requested, linked, false).unwrap(),
            Path::new("dist/Game.app/Contents/MacOS")
        );
        assert_eq!(
            release_asset_output_directory(requested, requested, true).unwrap(),
            Path::new("dist")
        );
        assert_eq!(
            macos_app_bundle_for_executable(linked).unwrap(),
            Path::new("dist/Game.app")
        );
        assert!(macos_app_bundle_for_executable(requested)
            .unwrap_err()
            .contains("not inside an app bundle"));
    }

    #[test]
    fn desktop_network_provenance_rejects_foreign_target_libraries() {
        let root = temp_dir("foreign_desktop_network");
        for library in [
            "desktop/network/windows-arm64/stasis_network.dll",
            "desktop/network/linux-x86_64/libstasis_network.so",
            "desktop/network/linux-arm64/libstasis_network.so",
            "desktop/network/macos-x86_64/libstasis_network.dylib",
            "desktop/network/macos-arm64/libstasis_network.dylib",
        ] {
            if library == DESKTOP_NETWORK_ARTIFACTS[0] {
                continue;
            }
            let provenance = json!({"desktop_network_artifacts": {
                (library): "foreign-library-hash",
                (DESKTOP_NETWORK_ARTIFACTS[0]): "link-library-hash",
                (DESKTOP_NETWORK_ARTIFACTS[1]): "runtime-library-hash",
                (*DESKTOP_NETWORK_ARTIFACTS.last().unwrap()): "header-hash",
            }});
            let error = verify_desktop_network_artifact_hashes(&provenance, &root)
                .expect_err("reject a release built for another platform before linking");
            assert!(error.contains("artifact set mismatch"), "{error}");
        }
        remove_temp(&root);
    }

    #[test]
    fn bundled_desktop_network_artifacts_resolve_beside_the_cli() {
        let root = temp_dir("relocated_desktop_network");
        let executable = root.join("bin/stasis.exe");
        let support = root.join("bin/desktop/network");
        let library_path = root.join("bin").join(DESKTOP_NETWORK_ARTIFACTS[0]);
        let runtime_path = root.join("bin").join(DESKTOP_NETWORK_ARTIFACTS[1]);
        fs::create_dir_all(library_path.parent().unwrap()).expect("create library directory");
        fs::create_dir_all(support.join("include")).expect("create include directory");
        fs::write(&executable, b"relocated stasis executable").expect("write executable fixture");
        fs::write(&library_path, b"relocated desktop network library")
            .expect("write relocated network library");
        fs::write(&runtime_path, b"relocated desktop network runtime")
            .expect("write relocated network runtime");
        fs::write(
            support.join("include/stasis_network.h"),
            b"/* relocated network header */\n",
        )
        .expect("write relocated network header");

        let artifacts =
            bundled_network_artifacts_for_executable(&executable, PackageTarget::Desktop)
                .expect("resolve desktop support")
                .expect("desktop support artifacts");
        assert_eq!(artifacts.link_library, library_path);
        assert_eq!(artifacts.runtime_library, Some(runtime_path));
        assert_eq!(artifacts.header, support.join("include/stasis_network.h"));
        let legacy_static_library_name = if cfg!(windows) {
            "stasis_network.lib"
        } else {
            "libstasis_network.a"
        };
        let legacy_static_library = support
            .join(network_support_target(PackageTarget::Desktop).unwrap())
            .join(legacy_static_library_name);
        assert!(!legacy_static_library.exists());
        remove_temp(&root);
    }

    #[test]
    fn manifest_rejects_paths_that_escape_the_project() {
        let manifest = ProjectManifest {
            output: "../outside".to_string(),
            ..ProjectManifest::new("demo".to_string())
        };
        assert!(manifest.validate().is_err());
    }

    #[test]
    fn manifest_validates_web_viewport_dimensions() {
        let mut manifest = ProjectManifest::new("sheep_herder".to_string());
        manifest.web = Some(WebProjectManifest {
            entry: String::new(),
            replay: false,
            loading_font: None,
            viewport: Some(WebViewportManifest {
                width: 1600,
                height: 900,
            }),
            atlas_budget_bytes: None,
            portal: None,
        });
        assert!(manifest.validate().is_ok());

        for (width, height, expected) in [
            (0, 900, "web.viewport.width must be between 1 and 8192"),
            (1600, 0, "web.viewport.height must be between 1 and 8192"),
            (8193, 900, "web.viewport.width must be between 1 and 8192"),
            (1600, 8193, "web.viewport.height must be between 1 and 8192"),
        ] {
            manifest.web.as_mut().unwrap().viewport = Some(WebViewportManifest { width, height });
            assert_eq!(manifest.validate().unwrap_err(), expected);
        }

        let missing_height = serde_json::from_str::<ProjectManifest>(
            r#"{"manifest_version":1,"name":"sheep_herder","entry":"src/main.stasis","tests":"tests","output":"build","web":{"viewport":{"width":1600}}}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(missing_height.contains("missing field `height`"));
    }

    #[test]
    fn web_portal_manifest_validates_profiles() {
        let parse = |version: u32, portal: Option<Value>| {
            let mut value = serde_json::json!({
                "manifest_version": version,
                "name": "portal_manifest_probe",
                "entry": "src/main.stasis",
                "tests": "tests",
                "output": "build",
                "web": {},
            });
            if let Some(portal) = portal {
                value["web"]["portal"] = portal;
            }
            let bytes = serde_json::to_vec(&value).expect("serialize portal manifest fixture");
            parse_project_manifest(&bytes)
        };

        let valid_profiles = [
            (
                serde_json::json!({ "provider": "none" }),
                WebPortalProvider::None,
                None,
            ),
            (
                serde_json::json!({ "provider": "crazygames" }),
                WebPortalProvider::Crazygames,
                None,
            ),
            (
                serde_json::json!({ "provider": "gamemonetize", "game_id": "gm-public-833" }),
                WebPortalProvider::Gamemonetize,
                Some("gm-public-833"),
            ),
            (
                serde_json::json!({ "provider": "gamedistribution", "game_id": "gd-public-833" }),
                WebPortalProvider::Gamedistribution,
                Some("gd-public-833"),
            ),
            (
                serde_json::json!({ "provider": "poki" }),
                WebPortalProvider::Poki,
                None,
            ),
        ];
        for version in [1, 2, 3] {
            for (portal, provider, game_id) in &valid_profiles {
                let parsed = parse(version, Some(portal.clone())).unwrap_or_else(|error| {
                    panic!("manifest v{version} rejected {portal}: {error}")
                });
                let profile = parsed
                    .web
                    .as_ref()
                    .and_then(|web| web.portal.as_ref())
                    .expect("parsed portal profile");
                assert_eq!(profile.provider, *provider);
                assert_eq!(profile.game_id.as_deref(), *game_id);
            }
        }

        for version in [1, 2, 3] {
            assert!(
                parse(version, None).is_ok(),
                "manifest v{version} without a portal"
            );
        }
        let legacy_extension = serde_json::json!({
            "manifest_version": 1,
            "name": "portal_manifest_probe",
            "entry": "src/main.stasis",
            "tests": "tests",
            "output": "build",
            "legacy_extension": true,
            "web": {},
        });
        assert!(parse_project_manifest(
            &serde_json::to_vec(&legacy_extension).expect("serialize legacy extension")
        )
        .is_ok());

        for portal in [
            serde_json::json!({ "provider": "unknown" }),
            serde_json::json!({ "provider": "gamemonetize" }),
            serde_json::json!({ "provider": "gamedistribution", "game_id": "" }),
            serde_json::json!({ "provider": "gamemonetize", "game_id": "bad/id" }),
            serde_json::json!({ "provider": "crazygames", "game_id": "public-id" }),
            serde_json::json!({ "provider": "none", "game_id": "public-id" }),
            serde_json::json!({ "provider": "poki", "game_id": "public-id" }),
            serde_json::json!({ "provider": "poki", "unexpected": true }),
        ] {
            for version in [1, 2, 3] {
                assert!(
                    parse(version, Some(portal.clone())).is_err(),
                    "manifest v{version} accepted invalid portal {portal}"
                );
            }
        }
    }

    #[test]
    fn web_portal_cli_overrides_are_provider_scoped() {
        let manifest_profile = |json: &str| {
            let parsed = parse_project_manifest(json.as_bytes()).expect("valid profile manifest");
            parsed
                .web
                .and_then(|web| web.portal)
                .expect("manifest portal profile")
        };
        let game_distribution = manifest_profile(
            r#"{"manifest_version":1,"name":"portal_override_probe","entry":"src/main.stasis","tests":"tests","output":"build","web":{"portal":{"provider":"gamedistribution","game_id":"gd-original-833"}}}"#,
        );
        let game_monetize = manifest_profile(
            r#"{"manifest_version":1,"name":"portal_override_probe","entry":"src/main.stasis","tests":"tests","output":"build","web":{"portal":{"provider":"gamemonetize","game_id":"gm-original-833"}}}"#,
        );

        let unchanged =
            resolve_web_portal_profile(PackageTarget::Web, Some(&game_distribution), None, None)
                .expect("use manifest profile");
        assert_eq!(unchanged, game_distribution);
        let matching_provider = resolve_web_portal_profile(
            PackageTarget::Web,
            Some(&game_distribution),
            Some(WebPortalProvider::Gamedistribution),
            None,
        )
        .expect("reuse matching provider ID");
        assert_eq!(matching_provider, game_distribution);
        let switched_provider = resolve_web_portal_profile(
            PackageTarget::Web,
            Some(&game_distribution),
            Some(WebPortalProvider::Gamemonetize),
            Some("gm-new-833"),
        )
        .expect("replace provider and supply its ID");
        assert_eq!(switched_provider.provider, WebPortalProvider::Gamemonetize);
        assert_eq!(switched_provider.game_id.as_deref(), Some("gm-new-833"));
        let replaced_id = resolve_web_portal_profile(
            PackageTarget::Web,
            Some(&game_monetize),
            None,
            Some("gm-override-833"),
        )
        .expect("override matching provider ID");
        assert_eq!(replaced_id.game_id.as_deref(), Some("gm-override-833"));
        let explicitly_cleared = resolve_web_portal_profile(
            PackageTarget::Web,
            Some(&game_distribution),
            Some(WebPortalProvider::None),
            None,
        )
        .expect("clear manifest profile");
        assert_eq!(explicitly_cleared.provider, WebPortalProvider::None);
        assert_eq!(explicitly_cleared.game_id, None);

        for target in [PackageTarget::Desktop, PackageTarget::AndroidArm64] {
            let ignored_manifest_profile =
                resolve_web_portal_profile(target, Some(&game_distribution), None, None)
                    .expect("web-only manifest profile is ignored by non-Web targets");
            assert_eq!(ignored_manifest_profile.provider, WebPortalProvider::None);
        }

        for (target, profile, game_id) in [
            (
                PackageTarget::Web,
                Some(WebPortalProvider::Gamemonetize),
                None,
            ),
            (PackageTarget::Web, None, Some("id-with-space 833")),
            (
                PackageTarget::Desktop,
                Some(WebPortalProvider::Crazygames),
                None,
            ),
            (
                PackageTarget::AndroidArm64,
                Some(WebPortalProvider::Poki),
                None,
            ),
        ] {
            assert!(
                resolve_web_portal_profile(target, Some(&game_distribution), profile, game_id)
                    .is_err(),
                "invalid portal override unexpectedly succeeded"
            );
        }
        assert!(
            resolve_web_portal_profile(PackageTarget::Web, None, None, Some("gm-orphan-833"))
                .is_err()
        );
    }

    #[test]
    fn manifest_validates_web_atlas_budget_as_a_javascript_safe_integer() {
        let mut manifest = ProjectManifest::new("atlas_budget".to_string());
        manifest.graphics = Some(GraphicsProjectManifest {
            sprite_atlas_page_size: Some(json!(1024)),
            ..Default::default()
        });
        manifest.web = Some(WebProjectManifest {
            entry: String::new(),
            replay: false,
            loading_font: None,
            viewport: None,
            atlas_budget_bytes: Some(json!(4_194_304)),
            portal: None,
        });
        assert!(manifest.validate().is_ok());
        manifest.web.as_mut().unwrap().atlas_budget_bytes = Some(json!(MAX_WEB_ATLAS_BUDGET_BYTES));
        assert!(manifest.validate().is_ok());
        for (value, expected) in [(json!(4_194_304.0), 4_194_304), (json!(5e6), 5_000_000)] {
            manifest.web.as_mut().unwrap().atlas_budget_bytes = Some(value);
            assert!(manifest.validate().is_ok());
            assert_eq!(
                validate_web_atlas_budget(
                    manifest.web.as_ref().unwrap().atlas_budget_bytes.as_ref()
                ),
                Ok(Some(expected))
            );
        }

        for value in [
            json!(0),
            json!(-1),
            json!(1.5),
            json!("4096"),
            Value::Null,
            json!(MAX_WEB_ATLAS_BUDGET_BYTES + 1),
        ] {
            manifest.web.as_mut().unwrap().atlas_budget_bytes = Some(value);
            assert_eq!(
                manifest.validate().unwrap_err(),
                "web.atlas_budget_bytes must be a positive JavaScript safe integer"
            );
        }
    }

    #[test]
    fn manifest_reads_graphics_shrink_unused_sprites_and_keeps_it_off_by_default() {
        assert!(!configured_shrink_unused_sprites(None));
        for (json, expected) in [
            (r#"{}"#, false),
            (r#"{"shrink_unused_sprites":false}"#, false),
            (r#"{"shrink_unused_sprites":true}"#, true),
        ] {
            let graphics: GraphicsProjectManifest =
                serde_json::from_str(json).expect("graphics manifest");
            assert_eq!(configured_shrink_unused_sprites(Some(&graphics)), expected);
        }
        for json in [
            r#"{"shrink_unused_sprites":1}"#,
            r#"{"shrink_unused_sprites":"true"}"#,
            r#"{"shrink_unused_sprites":null}"#,
        ] {
            assert!(
                serde_json::from_str::<GraphicsProjectManifest>(json).is_err(),
                "{json}"
            );
        }
    }

    #[test]
    fn manifest_validates_graphics_sprite_atlas_page_size() {
        let mut manifest = ProjectManifest::new("atlas_pages".to_string());
        assert!(manifest.validate().is_ok());
        assert_eq!(configured_sprite_atlas_page_size(None), Ok(2048));

        for size in [256, 512, 1024, 2048, 4096] {
            manifest.graphics = Some(GraphicsProjectManifest {
                sprite_atlas_page_size: Some(json!(size)),
                ..Default::default()
            });
            assert!(manifest.validate().is_ok(), "rejected page size {size}");
            assert_eq!(
                configured_sprite_atlas_page_size(manifest.graphics.as_ref()),
                Ok(size)
            );
        }

        manifest.graphics = None;
        manifest.web = Some(WebProjectManifest {
            entry: String::new(),
            replay: false,
            loading_font: None,
            viewport: None,
            atlas_budget_bytes: Some(json!(16 * 1024 * 1024 - 1)),
            portal: None,
        });
        assert!(manifest
            .validate()
            .unwrap_err()
            .contains("must fit one configured 2048x2048 sprite atlas page"));
        manifest.graphics = Some(GraphicsProjectManifest {
            sprite_atlas_page_size: Some(json!(1024)),
            ..Default::default()
        });
        assert!(manifest.validate().is_ok());

        for value in [
            json!(0),
            json!(128),
            json!(255),
            json!(300),
            json!(8192),
            json!(2048.0),
            json!("2048"),
            Value::Null,
        ] {
            manifest.graphics = Some(GraphicsProjectManifest {
                sprite_atlas_page_size: Some(value),
                ..Default::default()
            });
            assert_eq!(
                manifest.validate().unwrap_err(),
                "graphics.sprite_atlas_page_size must be a power of two between 256 and 4096"
            );
        }

        let mut v1 = ProjectManifest::new("atlas_pages".to_string());
        v1.manifest_version = 1;
        v1.graphics = Some(GraphicsProjectManifest::default());
        assert_eq!(
            v1.validate().unwrap_err(),
            "graphics configuration requires manifest_version 2"
        );
    }

    #[test]
    fn manifest_accepts_only_the_active_toolchain_stdlib() {
        let mut manifest = ProjectManifest::new("demo".to_string());
        manifest.stdlib = Some("toolchain".to_string());
        assert!(manifest.validate().is_ok());
        manifest.stdlib = Some("nightly-20260730-162".to_string());
        assert!(manifest.validate().is_err());
    }

    #[test]
    fn manifest_validates_vendor_identity_and_exclusive_source_mode() {
        let mut manifest = ProjectManifest::new("demo".to_string());
        manifest.vendor = Some(VendorManifest {
            stasis: StasisVendorManifest {
                release_id: "development".to_string(),
                sha256: "a".repeat(64),
                hash_version: None,
            },
        });
        assert!(manifest.validate().is_ok());

        manifest.vendor.as_mut().unwrap().stasis.sha256 = "not-a-hash".to_string();
        assert!(manifest.validate().is_err());
        manifest.vendor.as_mut().unwrap().stasis.sha256 = "a".repeat(64);
        manifest.stdlib = Some("toolchain".to_string());
        assert!(manifest.validate().is_err());
    }

    #[test]
    fn loading_opted_in_workspace_materializes_the_active_toolchain_stdlib() {
        let root = temp_dir("toolchain_stdlib");
        create_project(root.clone(), "demo".to_string()).expect("create project");
        let mut manifest = ProjectManifest::new("demo".to_string());
        manifest.stdlib = Some("toolchain".to_string());
        write_manifest(&root.join(MANIFEST_NAME), &manifest).expect("enable toolchain stdlib");

        load_workspace(Some(&root)).expect("load workspace");
        let cached = root.join(".stasis_cache/toolchain/src/stdlib/storage.stasis");
        assert_eq!(
            fs::read(&cached).expect("read cached stdlib"),
            fs::read(
                bundled_stdlib_dir()
                    .expect("bundled stdlib")
                    .join("storage.stasis")
            )
            .expect("read bundled stdlib")
        );
        assert!(root
            .join(".stasis_cache/toolchain/src/.toolchain-sha256")
            .is_file());
        assert!(root
            .join(".stasis_cache/toolchain/src/stdlib/internal/gfx_cmd.stasis")
            .is_file());
        assert_eq!(
            fs::read(root.join(".stasis_cache/toolchain/src/stdlib/math.stasis")).unwrap(),
            fs::read(
                bundled_stdlib_dir()
                    .expect("bundled stdlib")
                    .join("math.stasis")
            )
            .expect("read bundled math stdlib")
        );
        assert_eq!(
            fs::read(root.join(".stasis_cache/toolchain/src/stdlib/rig2d.stasis")).unwrap(),
            fs::read(
                bundled_stdlib_dir()
                    .expect("bundled stdlib")
                    .join("rig2d.stasis")
            )
            .expect("read bundled rig2d stdlib")
        );

        remove_temp(&root);
    }

    #[test]
    fn android_release_requires_complete_launcher_resources_and_development_can_omit_them() {
        let root = temp_dir("android_launcher_contract");
        fs::create_dir_all(&root).expect("create launcher project root");
        let unbranded = android_test_workspace(&root, None);
        let error =
            stage_android_launcher_resources(&unbranded, &root.join("release-staging"), false)
                .expect_err("release packaging must require launcher resources");
        assert!(error.contains("requires android.launcher_resources"));

        assert_eq!(
            stage_android_launcher_resources(&unbranded, &root.join("development-staging"), true,)
                .expect("iconless development smoke package"),
            None
        );

        let relative = create_android_launcher_resources(&root);
        let branded = android_test_workspace(&root, Some(relative.clone()));
        let staged = root.join("branded-staging");
        let resolved = stage_android_launcher_resources(&branded, &staged, false)
            .expect("complete release resources")
            .expect("configured launcher resources");
        assert_eq!(resolved, relative);
        for density in ANDROID_LAUNCHER_DENSITIES {
            let resource = format!("mipmap-{density}/ic_launcher.png");
            assert!(staged
                .join("android/app/src/main/res")
                .join(&resource)
                .is_file());
        }
        assert!(staged
            .join("android/app/src/main/res")
            .join(ANDROID_LAUNCHER_ADAPTIVE_XML)
            .is_file());
        assert!(staged
            .join("android/app/src/main/res")
            .join(format!(
                "drawable-xxxhdpi/{ANDROID_LAUNCHER_FOREGROUND_NAME}.png"
            ))
            .is_file());

        fs::remove_file(root.join(&relative).join("mipmap-xhdpi/ic_launcher.png"))
            .expect("remove required density icon");
        let missing_density = stage_android_launcher_resources(
            &branded,
            &root.join("missing-density-staging"),
            false,
        )
        .expect_err("missing density icon must fail");
        assert!(missing_density.contains("required Android launcher PNG"));

        remove_temp(&root);
    }

    #[test]
    fn android_launcher_resources_reject_invalid_xml_and_project_escape() {
        let root = temp_dir("android_launcher_invalid");
        fs::create_dir_all(&root).expect("create launcher project root");
        let relative = create_android_launcher_resources(&root);
        let workspace = android_test_workspace(&root, Some(relative.clone()));
        let adaptive = root.join(relative).join(ANDROID_LAUNCHER_ADAPTIVE_XML);
        fs::write(
            &adaptive,
            r#"<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android"><foreground android:drawable="@drawable/wrong_name"/></adaptive-icon>"#,
        )
        .expect("write invalid adaptive icon");
        let error =
            stage_android_launcher_resources(&workspace, &root.join("invalid-staging"), false)
                .expect_err("invalid foreground reference must fail");
        assert!(
            error.contains("Android adaptive launcher foreground @drawable/wrong_name is missing")
        );

        let mut escaping = workspace;
        escaping
            .manifest
            .android
            .as_mut()
            .expect("Android config")
            .launcher_resources = Some("../outside".to_string());
        assert!(escaping.manifest.validate().is_err());

        remove_temp(&root);
    }

    #[cfg(unix)]
    #[test]
    fn android_launcher_resources_reject_symlink_escape() {
        use std::os::unix::fs::symlink;

        let root = temp_dir("android_launcher_symlink");
        fs::create_dir_all(&root).expect("create launcher project root");
        let outside = temp_dir("android_launcher_outside");
        fs::create_dir_all(&outside).expect("create external launcher directory");
        let link = root.join("launcher-link");
        symlink(&outside, &link).expect("create launcher resource symlink");
        let workspace = android_test_workspace(&root, Some("launcher-link".to_string()));
        let error =
            stage_android_launcher_resources(&workspace, &root.join("symlink-staging"), false)
                .expect_err("symlink escape must fail");
        assert!(error.contains("symlinks or reparse points"));
        remove_temp(&root);
        remove_temp(&outside);
    }

    #[test]
    fn android_shell_copies_branded_icons_and_sets_manifest_attributes() {
        let root = temp_dir("android_launcher_assembly");
        let aot = root.join("aot");
        fs::create_dir_all(aot.join("apk_assets/stasis_game/assets"))
            .expect("create Android AOT assets");
        fs::write(
            aot.join("apk_assets/stasis_game/assets/manifest.json"),
            r#"{"schema":"stasis-assets","version":1,"assets":[]}"#,
        )
        .expect("write Android asset manifest");
        let relative = create_android_launcher_resources(&root);
        let workspace = android_test_workspace(&root, Some(relative.clone()));
        let staging = root.join("android-package");
        fs::create_dir_all(&staging).expect("create Android staging");
        let provenance = local_provenance(false).expect("release provenance");
        assemble_mobile_shell(
            &workspace,
            PackageTarget::AndroidArm64,
            &aot,
            &staging,
            &provenance,
            None,
            None,
        )
        .expect("assemble branded Android shell");

        let activity = fs::read_to_string(
            staging.join("android/app/src/main/java/com/stasislang/game/MainActivity.java"),
        )
        .expect("read release Android activity");
        assert!(activity.contains("boolean STASIS_PERFORMANCE_HUD = false;"));

        let manifest = fs::read_to_string(staging.join("android/app/src/main/AndroidManifest.xml"))
            .expect("read assembled Android manifest");
        assert!(manifest.contains("android:icon=\"@mipmap/ic_launcher\""));
        assert!(manifest.contains("android:roundIcon=\"@mipmap/ic_launcher\""));
        assert!(!manifest.contains("\\n"));
        assert!(manifest.contains("android:label=\"Launcher Test\""));
        assert!(manifest.contains("android:screenOrientation=\"sensorLandscape\""));
        assert!(staging
            .join("android/app/src/main/res/mipmap-xxxhdpi/ic_launcher.png")
            .is_file());
        let receipt: Value = serde_json::from_str(
            &fs::read_to_string(staging.join("stasis_mobile_package.json"))
                .expect("read package receipt"),
        )
        .expect("parse package receipt");
        assert_eq!(receipt["android_launcher_resources"], relative);
        assert_eq!(receipt["package_id"], "org.example.launcher");
        assert_eq!(receipt["app_name"], "Launcher Test");

        remove_temp(&root);
    }

    #[test]
    fn prepare_is_a_noop_without_toolchain_stdlib() {
        let root = temp_dir("prepare_noop");
        create_project(root.clone(), "demo".to_string()).expect("create project");
        let workspace = load_workspace(Some(&root)).expect("load workspace");

        let result = prepare_workspace(&workspace).expect("prepare workspace");
        assert_eq!(result.data["prepared"], false);
        assert_eq!(result.data["stdlib"], Value::Null);
        assert!(!root.join(".stasis_cache/toolchain").exists());

        remove_temp(&root);
    }

    #[test]
    fn manifest_validates_android_release_identity() {
        let valid = ProjectManifest {
            android: Some(AndroidProjectManifest {
                application_id: "com.example.game".to_string(),
                label: "Example Game".to_string(),
                orientation: "unspecified".to_string(),
                version_code: 1,
                version_name: "1.0.0".to_string(),
                launcher_resources: None,
            }),
            ..ProjectManifest::new("example_game".to_string())
        };
        assert!(valid.validate().is_ok());

        for orientation in [
            "unspecified",
            "sensorLandscape",
            "sensorPortrait",
            "fullSensor",
        ] {
            let mut oriented = valid.clone();
            oriented.android.as_mut().unwrap().orientation = orientation.to_string();
            assert!(oriented.validate().is_ok(), "rejected {orientation}");
        }

        let mut invalid_orientation = valid.clone();
        invalid_orientation.android.as_mut().unwrap().orientation = "sensor".to_string();
        assert!(invalid_orientation.validate().is_err());

        for application_id in ["game", "com.example.bad-name", "com.1game"] {
            let mut invalid = valid.clone();
            invalid.android.as_mut().unwrap().application_id = application_id.to_string();
            assert!(invalid.validate().is_err(), "accepted {application_id}");
        }

        let mut invalid_label = valid.clone();
        invalid_label.android.as_mut().unwrap().label = "Game & More".to_string();
        assert!(invalid_label.validate().is_err());

        let mut invalid_version = valid;
        invalid_version.android.as_mut().unwrap().version_name = "1.0'debug".to_string();
        assert!(invalid_version.validate().is_err());
    }

    #[test]
    fn manifest_validates_network_guest_entry_contract() {
        let mut manifest = ProjectManifest::new("network_game".to_string());
        manifest.manifest_version = 2;
        manifest.capabilities = Some(ProjectCapabilities {
            network: true,
            ..ProjectCapabilities::default()
        });
        assert!(manifest.validate().is_ok());
        assert!(validate_desktop_network_guest_contract(&manifest).is_err());
        assert!(
            validate_mobile_network_guest_contract(&manifest, PackageTarget::AndroidArm64).is_err()
        );
        assert!(
            validate_mobile_network_guest_contract(&manifest, PackageTarget::IosArm64).is_err()
        );
        assert!(validate_mobile_network_guest_contract(&manifest, PackageTarget::Web).is_ok());
        manifest.web = Some(WebProjectManifest {
            entry: "src/guest_main.stasis".to_string(),
            replay: false,
            loading_font: None,
            viewport: None,
            atlas_budget_bytes: None,
            portal: None,
        });
        assert!(manifest.validate().is_ok());
        assert!(validate_desktop_network_guest_contract(&manifest).is_ok());
        assert!(
            validate_mobile_network_guest_contract(&manifest, PackageTarget::AndroidArm64).is_ok()
        );
        manifest.web.as_mut().unwrap().entry = "../guest.stasis".to_string();
        assert!(manifest.validate().is_err());
    }

    #[test]
    fn desktop_monolith_cmake_links_network_only_when_configured() {
        let cmake = include_str!("../../../runtime/CMakeLists.txt");
        assert!(cmake.contains("STASIS_MONOLITH_NETWORK_LIBRARY"));
        assert!(cmake.contains("STASIS_MONOLITH_NETWORK_INCLUDE_DIR"));
        assert!(cmake.contains("STASIS_MONOLITH_NETWORK_MODE"));
        assert!(cmake.contains("STASIS_MONOLITH_NETWORK_MODE STREQUAL \"host\""));
        assert!(cmake.contains("STASIS_MONOLITH_NETWORK_MODE STREQUAL \"client\""));
        assert!(cmake.contains(
            "target_compile_definitions(stasis_mobile_runtime PRIVATE STASIS_NETWORK_ENABLED=1)"
        ));
        assert!(cmake.contains(
            "target_compile_definitions(stasis_mobile_runtime PRIVATE STASIS_NETWORK_CLIENT_ENABLED=1)"
        ));
        assert!(cmake.contains(
            "target_link_libraries(stasis_monolith PRIVATE \"${STASIS_MONOLITH_NETWORK_LIBRARY}\")"
        ));
    }

    #[test]
    fn init_preflights_reserved_paths_without_partial_writes() {
        let root = temp_dir("preflight");
        fs::create_dir_all(root.join("src")).expect("create source directory");
        fs::write(root.join("src/main.stasis"), "user source\n").expect("write user source");

        let error = create_project(root.clone(), "demo".to_string()).expect_err("reject conflict");
        assert!(error.contains("refusing to overwrite"));
        assert!(!root.join(MANIFEST_NAME).exists());
        assert_eq!(
            fs::read_to_string(root.join("src/main.stasis")).expect("read user source"),
            "user source\n"
        );
        remove_temp(&root);
    }

    #[test]
    fn git_only_projects_generate_local_validation_and_activate_hooks() {
        let root = temp_dir("git_only_local_validation");
        create_project_with_options(root.clone(), "demo".to_string(), true, false, None)
            .expect("generate a Git-only project");

        for path in [
            "tools/local-validation.json",
            "tools/local-validation.ps1",
            "tools/resolve-pinned-stasis.ps1",
            "tools/restore-stasis-release.ps1",
            ".githooks/pre-commit",
            ".githooks/pre-commit.ps1",
            ".githooks/pre-push",
            ".githooks/pre-push.ps1",
        ] {
            assert!(root.join(path).is_file(), "missing generated {path}");
        }
        assert!(root.join(".git").is_dir());
        assert!(!root.join(".github/workflows").exists());
        assert!(fs::read_to_string(root.join("AGENTS.md"))
            .expect("read generated guidance")
            .contains("PowerShell 7 (`pwsh`)"));
        let restore = fs::read_to_string(root.join("tools/restore-stasis-release.ps1"))
            .expect("read generated explicit restore helper");
        for expected in [
            "[Parameter(Mandatory = $true)][string] $ReleaseId",
            "[Parameter(Mandatory = $true)][string] $AssetName",
            "[string] $ProjectRoot = (Get-Location).Path",
            "[string] $Destination = '.stasis/toolchain'",
        ] {
            assert!(
                restore.contains(expected),
                "restore helper missing {expected}"
            );
        }

        let hooks_path = Command::new("git")
            .args(["config", "--local", "--get", "core.hooksPath"])
            .current_dir(&root)
            .output()
            .expect("read generated Git hooksPath");
        assert!(hooks_path.status.success());
        assert_eq!(
            String::from_utf8(hooks_path.stdout)
                .expect("decode generated Git hooksPath")
                .trim(),
            ".githooks"
        );

        #[cfg(unix)]
        for hook in [".githooks/pre-commit", ".githooks/pre-push"] {
            use std::os::unix::fs::PermissionsExt;

            let mode = fs::metadata(root.join(hook))
                .expect("inspect executable hook")
                .permissions()
                .mode();
            assert_ne!(mode & 0o111, 0, "{hook} must be executable");
        }
        remove_temp(&root);
    }

    #[test]
    fn plain_init_projects_do_not_generate_local_validation_or_workflows() {
        let root = temp_dir("plain_init_no_ci");
        create_project(root.clone(), "demo".to_string()).expect("generate plain init project");

        assert!(!root.join("tools/local-validation.json").exists());
        assert!(!root.join("tools/local-validation.ps1").exists());
        assert!(!root.join(".githooks").exists());
        assert!(!root.join(".github/workflows").exists());
        let agent_guide = fs::read_to_string(root.join("AGENTS.md")).expect("read AGENTS.md");
        assert!(!agent_guide.contains("## Local validation"));
        assert!(agent_guide.contains("Runtime-tunable values belong in feature-owned state"));
        remove_temp(&root);
    }

    #[test]
    fn local_validation_preflights_reserved_files_without_partial_writes() {
        for relative in [
            "tools/local-validation.json",
            "tools/local-validation.ps1",
            "tools/restore-stasis-release.ps1",
            ".githooks/pre-push",
            ".githooks/pre-push.ps1",
        ] {
            let root = temp_dir("local_validation_conflict");
            let conflict = root.join(relative);
            fs::create_dir_all(conflict.parent().expect("conflict parent"))
                .expect("create conflict parent");
            fs::write(&conflict, "user-owned file\n").expect("write conflict sentinel");

            let error =
                create_project_with_options(root.clone(), "demo".to_string(), true, false, None)
                    .expect_err("reject local validation path conflict");
            assert!(
                error.contains(relative.rsplit('/').next().unwrap()),
                "{error}"
            );
            assert!(!root.join(MANIFEST_NAME).exists());
            assert!(!root.join("src/main.stasis").exists());
            assert!(!root.join(".git").exists());
            assert_eq!(
                fs::read_to_string(conflict).expect("read preserved conflict"),
                "user-owned file\n"
            );
            remove_temp(&root);
        }
    }

    #[cfg(unix)]
    #[test]
    fn local_validation_rejects_linked_output_directories_without_partial_writes() {
        use std::os::unix::fs::symlink;

        for linked_name in ["tools", ".githooks"] {
            let root = temp_dir("local_validation_linked_directory");
            let outside = temp_dir("local_validation_linked_directory_outside");
            fs::create_dir_all(&root).expect("create project root");
            fs::create_dir_all(&outside).expect("create linked target");
            fs::write(outside.join("sentinel.txt"), "external data\n")
                .expect("write external sentinel");
            symlink(&outside, root.join(linked_name)).expect("link generated output directory");

            let error =
                create_project_with_options(root.clone(), "demo".to_string(), true, false, None)
                    .expect_err("reject linked generated output directory");
            assert!(
                error.contains("refusing to generate local validation tools through")
                    || error.contains("refusing to install Git hooks through")
            );
            assert!(!root.join(MANIFEST_NAME).exists());
            assert_eq!(
                fs::read_dir(&outside)
                    .expect("list external directory")
                    .count(),
                1,
                "generation must not add files through {linked_name}"
            );
            assert_eq!(
                fs::read_to_string(outside.join("sentinel.txt")).expect("read external sentinel"),
                "external data\n"
            );
            remove_temp(&root);
            remove_temp(&outside);
        }
    }

    #[cfg(windows)]
    #[test]
    fn local_validation_rejects_linked_output_directories_without_partial_writes() {
        use std::os::windows::fs::symlink_dir;

        for linked_name in ["tools", ".githooks"] {
            let root = temp_dir("local_validation_linked_directory");
            let outside = temp_dir("local_validation_linked_directory_outside");
            fs::create_dir_all(&root).expect("create project root");
            fs::create_dir_all(&outside).expect("create linked target");
            fs::write(outside.join("sentinel.txt"), "external data\n")
                .expect("write external sentinel");
            if symlink_dir(&outside, root.join(linked_name)).is_err() {
                eprintln!(
                    "SKIP linked output directory fixture for {linked_name}: Windows denied directory symlink creation"
                );
                remove_temp(&root);
                remove_temp(&outside);
                return;
            }

            let error =
                create_project_with_options(root.clone(), "demo".to_string(), true, false, None)
                    .expect_err("reject linked generated output directory");
            assert!(
                error.contains("refusing to generate local validation tools through")
                    || error.contains("refusing to install Git hooks through")
            );
            assert!(!root.join(MANIFEST_NAME).exists());
            assert_eq!(
                fs::read_dir(&outside)
                    .expect("list external directory")
                    .count(),
                1,
                "generation must not add files through {linked_name}"
            );
            assert_eq!(
                fs::read_to_string(outside.join("sentinel.txt")).expect("read external sentinel"),
                "external data\n"
            );
            remove_temp(&root);
            remove_temp(&outside);
        }
    }

    fn workflow_trigger_events(workflow: &str) -> Vec<String> {
        let trigger_map_count = workflow.lines().filter(|line| *line == "on:").count();
        assert_eq!(
            trigger_map_count, 1,
            "workflow must have one top-level on map"
        );
        let mut in_trigger_map = false;
        let mut events = Vec::new();
        for line in workflow.lines() {
            if !in_trigger_map {
                if line == "on:" {
                    in_trigger_map = true;
                }
                continue;
            }
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                continue;
            }
            let indentation = line.len() - line.trim_start().len();
            if indentation == 0 {
                break;
            }
            assert!(indentation >= 2, "invalid event map indentation: {line}");
            if indentation == 2 {
                let event = line.trim().strip_suffix(':').expect("event map key");
                assert!(
                    !event.is_empty() && !event.contains(':'),
                    "invalid event key: {line}"
                );
                events.push(event.to_string());
            }
        }
        assert!(!events.is_empty(), "workflow has an empty on map");
        let unique: std::collections::BTreeSet<_> = events.iter().collect();
        assert_eq!(unique.len(), events.len(), "workflow repeats an event key");
        events
    }

    #[test]
    fn workflow_trigger_map_reader_sees_each_top_level_event() {
        let workflow = "name: sample\non:\n  workflow_dispatch:\n    inputs:\n      flag:\n        default: false\n  schedule:\n    - cron: '0 0 * * *'\njobs:\n  gate:\n    runs-on: ubuntu-latest\n";
        assert_eq!(
            workflow_trigger_events(workflow),
            vec!["workflow_dispatch".to_string(), "schedule".to_string()]
        );
    }

    #[test]
    fn github_actions_templates_are_manual_only_and_match_the_local_first_contract() {
        let root = temp_dir("github_actions_templates");
        let result =
            create_project_with_options(root.clone(), "demo".to_string(), false, true, None)
                .expect("generate GitHub Actions scaffold");
        assert_eq!(result.data["github_actions"], true);

        for path in [
            ".github/workflows/stasis-pr.yml",
            ".github/workflows/stasis-weekly.yml",
            ".github/workflows/stasis-quarterly.yml",
            "tools/restore-stasis-release.ps1",
            "tools/resolve-stasis-nightly.ps1",
            "tools/update-stasis-pin.ps1",
            "tools/validate-before-pr.ps1",
        ] {
            assert!(root.join(path).is_file(), "missing generated {path}");
        }
        assert!(!root.join(".git").exists());
        assert!(!root.join(".githooks").exists());
        assert!(root.join("tools/local-validation.json").is_file());
        assert!(root.join("tools/local-validation.ps1").is_file());

        let manifest: ProjectManifest =
            serde_json::from_slice(&fs::read(root.join(MANIFEST_NAME)).expect("read manifest"))
                .expect("parse generated manifest");
        assert!(
            manifest.android.is_none(),
            "new projects start as desktop projects"
        );
        let pin = manifest
            .vendor
            .as_ref()
            .map(|vendor| &vendor.stasis)
            .expect("generated manifest Stasis pin");
        assert!(!pin.release_id.is_empty());
        assert_eq!(pin.sha256.len(), 64);
        assert!(pin
            .sha256
            .chars()
            .all(|character: char| character.is_ascii_hexdigit()));
        assert!(pin
            .sha256
            .chars()
            .all(|character: char| !character.is_ascii_uppercase()));

        let pr = fs::read_to_string(root.join(".github/workflows/stasis-pr.yml"))
            .expect("read PR workflow");
        assert_eq!(
            workflow_trigger_events(&pr),
            vec!["workflow_dispatch".to_string()]
        );
        for expected in [
            "workflow_dispatch:",
            "pin_only:",
            "default: false",
            "type: boolean",
            "PIN_ONLY: ${{ inputs.pin_only }}",
            "ref: ${{ github.sha }}",
            "if [[ \"${PIN_ONLY:-false}\" == \"true\" ]]",
            "run: stasis fmt --check",
            "run: stasis check",
            "stasis --json vendor status --workspace .",
            "the exact selected ref",
            "manual workflow does not provide an automatic pull-request check",
        ] {
            assert!(
                pr.contains(expected),
                "manual PR workflow missing {expected}"
            );
        }
        assert!(!pr.contains("pull_request:"));
        assert!(!pr.contains("schedule:"));
        assert!(!pr.contains("github.event.pull_request"));
        assert!(!pr.contains("./tools/resolve-stasis-nightly.ps1"));
        for forbidden in [
            "run: stasis test",
            "run: stasis build",
            "run: stasis package",
        ] {
            assert!(
                !pr.contains(forbidden),
                "manual PR workflow contains {forbidden}"
            );
        }

        let weekly = fs::read_to_string(root.join(".github/workflows/stasis-weekly.yml"))
            .expect("read weekly workflow");
        assert_eq!(
            workflow_trigger_events(&weekly),
            vec!["workflow_dispatch".to_string()]
        );
        for expected in [
            "workflow_dispatch:",
            "force_release",
            "default: false",
            "type: boolean",
            "FORCE_RELEASE: ${{ inputs.force_release }}",
            "BUILD-MANIFEST.json",
            "lastReleaseStasis",
            ":(exclude)vendor/stasis/**",
            "stasis-release-*",
            "gameAdvanced",
            "stasisAdvanced",
            "$baselineAvailable = $false",
            "$gameAdvanced = -not $baselineAvailable",
            "$stasisAdvanced = -not $baselineAvailable -or $pinned -ne $lastReleaseStasis",
            "$force = $env:FORCE_RELEASE -eq 'true'",
            "$shouldRelease = $force -or $gameAdvanced -or $stasisAdvanced",
            "True no-op",
            "ubuntu-latest",
            "windows-latest",
            "platform: android-web",
            "platform: win-x64",
            "stasis --json vendor status --workspace .",
            "Restore resolved immutable Stasis release for Linux",
            "Build Windows desktop within 120 seconds",
            "timeout-minutes: 2",
            "budgetSeconds = 120.0",
            "System.Diagnostics.Stopwatch",
            "& $stasisPath --json vendor status --workspace .",
            "& $stasisPath package --target desktop",
            "Get-ChildItem -LiteralPath 'dist' -Directory",
            "dist/stasis-game-win-x64.zip",
            "Vendor gate: {0:N2}s cumulative",
            "ZIP archive: {0:N2}s cumulative",
            "if ($timer.Elapsed.TotalSeconds -gt $budgetSeconds)",
            "Windows package time budget",
            "stasis fmt --check",
            "run: stasis check",
            "run: stasis test",
            "Package Android arm64 and web within 180 seconds",
            "timeout-minutes: 3",
            "readonly budget_ms=180000",
            "record_phase()",
            "elapsed_ms > budget_ms",
            "stasis package --target android-arm64",
            "--out dist/stasis-android",
            "stasis package --target web",
            "--out dist/stasis-web",
            "actions/setup-java@v5",
            "distribution: temurin",
            "java-version: '17'",
            "gradle/actions/setup-gradle@",
            "android-actions/setup-android@",
            "Install Android build components",
            ":app:assembleRelease",
            "app-release-unsigned.apk",
            "stasis-game-android-arm64-unsigned.apk",
            "stasis-game-web.tar.gz",
            "stasis-game-win-x64.zip",
            "cannot be installed or used to upgrade an existing app",
            "Linux Android and web package time budget",
            "wasm-opt -Oz",
            "grep -F",
            "mapfile -t actual",
            "Web archive",
            "actions/upload-artifact@v4",
            "gh release create",
        ] {
            assert!(
                weekly.contains(expected),
                "weekly workflow missing {expected}"
            );
        }
        assert!(!weekly.contains("cron:"));
        assert!(!weekly.contains("pull_request:"));
        assert!(!weekly.contains("$lastTag = $lastTag.Trim()"));
        assert!(!weekly.contains("macos-"));
        assert!(!weekly.contains("osx-arm64"));
        assert!(!weekly.contains("resolve-stasis-nightly.ps1"));
        for forbidden in [
            "package-mobile",
            "stasis package-mobile",
            "stasis-game-linux-x64.tar.gz",
        ] {
            assert!(
                !weekly.contains(forbidden),
                "weekly workflow contains {forbidden}"
            );
        }

        let quarterly = fs::read_to_string(root.join(".github/workflows/stasis-quarterly.yml"))
            .expect("read quarterly workflow");
        assert_eq!(
            workflow_trigger_events(&quarterly),
            vec!["workflow_dispatch".to_string()]
        );
        for expected in [
            "workflow_dispatch:",
            "Resolve newest complete Stasis release once",
            "./tools/update-stasis-pin.ps1",
            "branch=\"automation/stasis-pin-update\"",
            "git branch -f \"$branch\" \"origin/$default_branch\"",
            "git switch \"$branch\"",
            "git add stasis.json vendor/stasis",
            "git push --force-with-lease origin \"$BRANCH\"",
            "gh pr list",
            "gh pr edit",
            "gh pr create",
            "no game compatibility checks",
            "manually dispatch the weekly release workflow",
            "No workflow is dispatched",
            "no PR is merged automatically",
        ] {
            assert!(
                quarterly.contains(expected),
                "quarterly workflow missing {expected}"
            );
        }
        assert!(!quarterly.contains("compatibility:"));
        assert!(!quarterly.contains("package-mobile"));
        assert!(!quarterly.contains("validate-before-pr.ps1"));
        assert!(!quarterly.contains("cron:"));
        assert!(!quarterly.contains("pull_request:"));
        assert!(!quarterly.contains("gh workflow run"));
        assert!(!quarterly.contains("gh run watch"));
        assert!(!quarterly.contains("gh pr merge"));
        assert_eq!(quarterly.matches("resolve-stasis-nightly.ps1").count(), 1);
        assert!(!quarterly.contains("git push origin main"));

        let pin_update = fs::read_to_string(root.join("tools/update-stasis-pin.ps1"))
            .expect("read pin update helper");
        for expected in [
            "stasis vendor update",
            "stasis --json vendor status --workspace .",
            "changed_files = @('stasis.json', 'vendor/stasis')",
            "vendor_sha256",
        ] {
            assert!(
                pin_update.contains(expected),
                "pin update helper missing {expected}"
            );
        }

        let validation = fs::read_to_string(root.join("tools/validate-before-pr.ps1"))
            .expect("read pre-PR validation helper");
        for expected in [
            "stasis-pre-pr-validation",
            "StasisPath",
            "installed.release_id",
            "installed.sha256",
            "@('fmt', '--check')",
            "@('check')",
            "@('test')",
            "package-desktop",
            "@('package', '--target', 'desktop')",
            "output_tail",
            "pre-pr.json",
            "pre-pr.md",
        ] {
            assert!(
                validation.contains(expected),
                "pre-PR validation helper missing {expected}"
            );
        }

        let restore = fs::read_to_string(root.join("tools/restore-stasis-release.ps1"))
            .expect("read restore helper");
        for expected in [
            "GetRelativePath",
            "ReparsePoint",
            "sha256:",
            "Get-FileHash",
            ".stasis-restore-",
            "exactly one Stasis executable",
            "$LASTEXITCODE -ne 0",
            "finally",
            "editor-info",
        ] {
            assert!(
                restore.contains(expected),
                "restore helper missing {expected}"
            );
        }
        let resolver = fs::read_to_string(root.join("tools/resolve-stasis-nightly.ps1"))
            .expect("read resolver helper");
        assert!(restore.contains("'benwmaddox/StasisLang'"));
        assert!(resolver.contains("'benwmaddox/StasisLang'"));
        assert!(resolver.contains("-notmatch '^nightly-[0-9]{8}-[0-9]+$'"));
        assert!(resolver.contains("$release.draft"));
        assert!(resolver.contains("$matches.Count -ne 1"));
        assert!(resolver.contains("$LASTEXITCODE -ne 0"));
        remove_temp(&root);
    }

    #[test]
    fn generated_git_projects_pin_vendor_text_to_lf() {
        let root = temp_dir("generated_project_eol");
        create_new_project(root.clone(), "generated_project_eol".to_string())
            .expect("create generated Git project");
        assert_eq!(
            fs::read_to_string(root.join(".gitattributes")).expect("read generated attributes"),
            PROJECT_GIT_ATTRIBUTES
        );
        assert_eq!(
            fs::read_to_string(root.join(".editorconfig")).expect("read generated editor config"),
            PROJECT_EDITOR_CONFIG
        );
        let attributes = Command::new("git")
            .args([
                "check-attr",
                "--all",
                "--",
                "src/main.stasis",
                "assets/image.png",
                "tools/build.bat",
                "tools/build.cmd",
            ])
            .current_dir(&root)
            .output()
            .expect("inspect generated Git attributes");
        assert!(attributes.status.success());
        let attributes = String::from_utf8(attributes.stdout).expect("decode Git attributes");
        assert!(attributes.contains("src/main.stasis: text: set"));
        assert!(attributes.contains("src/main.stasis: eol: lf"));
        assert!(attributes.contains("assets/image.png: text: unset"));
        assert!(attributes.contains("tools/build.bat: eol: crlf"));
        assert!(attributes.contains("tools/build.cmd: eol: crlf"));
        remove_temp(&root);
    }

    #[test]
    fn github_actions_restore_accepts_only_supported_archive_layouts() {
        let restore = include_str!("../templates/github-actions/restore-stasis-release.ps1");
        for expected in [
            "@('stasis.exe', 'bin/stasis.exe')",
            "@('stasis', 'bin/stasis')",
            "$candidates.Count -eq 0",
            "$topLevel.Count -eq 1 -and $topLevel[0].PSIsContainer",
            "$candidates.Count -ne 1 -or $allExecutables.Count -ne 1",
            "[IO.Path]::GetRelativePath($wrapper, $candidates[0])",
            "Get-ChildItem -LiteralPath $wrapper -Force",
            "Move-Item -LiteralPath $_.FullName -Destination $staging",
            "Remove-Item -LiteralPath $wrapper -Force",
        ] {
            assert!(
                restore.contains(expected),
                "restore helper layout contract missing {expected}"
            );
        }

        let root_candidates = restore
            .find("$candidates = @($candidateNames")
            .expect("root candidate lookup");
        let wrapper_gate = restore
            .find("if ($candidates.Count -eq 0)")
            .expect("wrapper fallback gate");
        let exact_executable_gate = restore
            .find("if ($candidates.Count -ne 1 -or $allExecutables.Count -ne 1)")
            .expect("exact executable gate");
        let strip_wrapper = restore.find("if ($wrapper)").expect("wrapper strip gate");
        assert!(root_candidates < wrapper_gate);
        assert!(wrapper_gate < exact_executable_gate);
        assert!(exact_executable_gate < strip_wrapper);
        assert!(!restore.contains("Get-ChildItem -LiteralPath $staging -Recurse -Directory"));
    }

    #[test]
    fn github_actions_pr_rejects_vendor_drift_from_json_before_checking() {
        let pr = include_str!("../templates/github-actions/stasis-pr.yml");
        let status_command = pr
            .find("stasis --json vendor status --workspace .")
            .expect("JSON vendor status command");
        let command_gate = pr
            .find("if ($LASTEXITCODE -ne 0)")
            .expect("vendor status command gate");
        let json_gate = pr
            .find("if ($status.ok -ne $true -or $status.result.current -ne $true)")
            .expect("vendor status JSON success gate");
        let check = pr.find("run: stasis check").expect("Stasis check step");
        assert!(status_command < command_gate);
        assert!(command_gate < json_gate);
        assert!(json_gate < check);
        assert!(!pr.contains("run: stasis vendor status --workspace ."));
    }

    #[test]
    fn github_actions_restore_uses_platform_path_comparison() {
        let restore = include_str!("../templates/github-actions/restore-stasis-release.ps1");
        for expected in [
            "[Runtime.InteropServices.RuntimeInformation]::IsOSPlatform",
            "[Runtime.InteropServices.OSPlatform]::Windows",
            "[StringComparison]::OrdinalIgnoreCase",
            "else { [StringComparison]::Ordinal }",
            "StartsWith($prefix, $pathComparison)",
        ] {
            assert!(
                restore.contains(expected),
                "restore helper path comparison contract missing {expected}"
            );
        }
        assert!(!restore.contains("StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)"));
    }

    #[test]
    fn github_actions_preflights_conflicts_without_partial_writes() {
        let root = temp_dir("github_actions_conflict");
        fs::create_dir_all(root.join(".github/workflows")).expect("create workflow directory");
        fs::write(
            root.join(".github/workflows/stasis-weekly.yml"),
            "user workflow\n",
        )
        .expect("write workflow conflict");
        let error = create_new_project(root.clone(), "demo".to_string())
            .expect_err("reject workflow conflict");
        assert!(error.contains("stasis-weekly.yml"));
        assert!(!root.join(MANIFEST_NAME).exists());
        assert_eq!(
            fs::read_to_string(root.join(".github/workflows/stasis-weekly.yml"))
                .expect("read preserved workflow"),
            "user workflow\n"
        );
        remove_temp(&root);
    }

    #[cfg(unix)]
    #[test]
    fn github_actions_rejects_broken_directory_symlinks_without_partial_writes() {
        use std::os::unix::fs::symlink;

        let root = temp_dir("github_actions_broken_symlink");
        fs::create_dir_all(&root).expect("create root");
        symlink(root.join("missing"), root.join(".github")).expect("create broken symlink");
        let error = create_new_project(root.clone(), "demo".to_string())
            .expect_err("reject broken symlink");
        assert!(error.contains("refusing to generate GitHub Actions"));
        assert!(!root.join(MANIFEST_NAME).exists());
        remove_temp(&root);
    }

    #[cfg(windows)]
    #[test]
    fn github_actions_rejects_directory_reparse_points_without_partial_writes() {
        use std::os::windows::fs::symlink_dir;

        let root = temp_dir("github_actions_reparse");
        let outside = temp_dir("github_actions_reparse_outside");
        fs::create_dir_all(&root).expect("create root");
        fs::create_dir_all(&outside).expect("create outside directory");
        if symlink_dir(&outside, root.join(".github")).is_err() {
            remove_temp(&root);
            remove_temp(&outside);
            return;
        }
        let error =
            create_new_project(root.clone(), "demo".to_string()).expect_err("reject reparse point");
        assert!(error.contains("refusing to generate GitHub Actions"));
        assert!(!root.join(MANIFEST_NAME).exists());
        remove_temp(&root);
        remove_temp(&outside);
    }

    #[test]
    fn init_preserves_other_vendors_and_preflights_the_stasis_package() {
        let root = temp_dir("vendor_preflight");
        fs::create_dir_all(root.join("vendor/example")).expect("create existing vendor");
        fs::write(root.join("vendor/example/keep.txt"), "keep\n").expect("write existing vendor");

        create_project(root.clone(), "demo".to_string()).expect("create alongside other vendor");
        assert_eq!(
            fs::read_to_string(root.join("vendor/example/keep.txt")).expect("read existing vendor"),
            "keep\n"
        );
        assert!(root.join("vendor/stasis/stdlib/stdlib.stasis").is_file());
        remove_temp(&root);

        let conflict = temp_dir("vendor_conflict");
        fs::create_dir_all(conflict.join("vendor/stasis")).expect("create package conflict");
        fs::write(conflict.join("vendor/stasis/keep.txt"), "keep\n")
            .expect("write package conflict");
        let error = create_project(conflict.clone(), "demo".to_string())
            .expect_err("reject existing stasis package");
        assert!(error.contains("vendor\\stasis") || error.contains("vendor/stasis"));
        assert!(!conflict.join(MANIFEST_NAME).exists());
        assert_eq!(
            fs::read_to_string(conflict.join("vendor/stasis/keep.txt"))
                .expect("read preserved package conflict"),
            "keep\n"
        );
        remove_temp(&conflict);
    }

    #[test]
    fn init_preserves_existing_vscode_settings_without_partial_writes() {
        let root = temp_dir("vscode_preflight");
        fs::create_dir_all(root.join(".vscode")).expect("create VS Code directory");
        fs::write(
            root.join(".vscode/settings.json"),
            "{\"editor.tabSize\": 2}\n",
        )
        .expect("write user editor settings");

        let error = create_project(root.clone(), "demo".to_string()).expect_err("reject conflict");
        assert!(error.contains(".vscode"));
        assert!(!root.join(MANIFEST_NAME).exists());
        assert_eq!(
            fs::read_to_string(root.join(".vscode/settings.json"))
                .expect("read user editor settings"),
            "{\"editor.tabSize\": 2}\n"
        );
        remove_temp(&root);
    }

    #[test]
    fn init_preserves_existing_agent_instructions_without_partial_writes() {
        let root = temp_dir("agent_guide_preflight");
        fs::create_dir_all(&root).expect("create project directory");
        fs::write(root.join("AGENTS.md"), "user guidance\n").expect("write user guide");

        let error = create_project(root.clone(), "demo".to_string()).expect_err("reject conflict");
        assert!(error.contains("AGENTS.md"));
        assert!(!root.join(MANIFEST_NAME).exists());
        assert_eq!(
            fs::read_to_string(root.join("AGENTS.md")).expect("read user guide"),
            "user guidance\n"
        );
        remove_temp(&root);
    }

    #[test]
    fn init_preserves_existing_claude_pointer_without_partial_writes() {
        let root = temp_dir("claude_guide_preflight");
        fs::create_dir_all(&root).expect("create project directory");
        fs::write(root.join("CLAUDE.md"), "user guidance\n").expect("write user guide");

        let error = create_project(root.clone(), "demo".to_string()).expect_err("reject conflict");
        assert!(error.contains("CLAUDE.md"));
        assert!(!root.join(MANIFEST_NAME).exists());
        assert_eq!(
            fs::read_to_string(root.join("CLAUDE.md")).expect("read user guide"),
            "user guidance\n"
        );
        remove_temp(&root);
    }

    #[test]
    fn init_preserves_existing_project_architecture_without_partial_writes() {
        let root = temp_dir("architecture_guide_preflight");
        fs::create_dir_all(&root).expect("create project directory");
        fs::write(root.join(PROJECT_ARCHITECTURE_NAME), "user guidance\n")
            .expect("write project architecture guide");

        let error = create_project(root.clone(), "demo".to_string()).expect_err("reject conflict");
        assert!(error.contains(PROJECT_ARCHITECTURE_NAME));
        assert!(!root.join(MANIFEST_NAME).exists());
        assert_eq!(
            fs::read_to_string(root.join(PROJECT_ARCHITECTURE_NAME))
                .expect("read project architecture guide"),
            "user guidance\n"
        );
        remove_temp(&root);
    }

    #[test]
    fn cli_output_paths_cannot_escape_the_workspace() {
        let root = temp_dir("output_path");
        create_project(root.clone(), "demo".to_string()).expect("create project");
        let workspace = load_workspace(Some(&root)).expect("load workspace");
        assert!(validate_optional_workspace_path(
            &workspace,
            "build output",
            Some(Path::new("../outside"))
        )
        .is_err());
        assert!(validate_optional_workspace_path(
            &workspace,
            "build output",
            Some(Path::new("build/game"))
        )
        .is_ok());
        remove_temp(&root);
    }

    #[test]
    fn compiler_diagnostic_json_preserves_primary_and_related_provenance() {
        let diagnostic = SourceDiagnostic::new(
            "src/main.stasis",
            42,
            50,
            "capacity",
            "explicit generic calls are unsupported",
        )
        .with_code(stasis_compiler::SourceDiagnosticCode::ExplicitGenericCall)
        .with_related(stasis_compiler::SourceDiagnosticRelated {
            path: "src/buffer.stasis".to_string(),
            start: 7,
            end: 61,
            symbol: "capacity".to_string(),
            message: "generic template declared here".to_string(),
        });

        assert_eq!(
            source_diagnostic_json(&diagnostic),
            json!({
                "path": "src/main.stasis",
                "start": 42,
                "end": 50,
                "symbol": "capacity",
                "code": "stasis.explicitGenericCall",
                "message": "explicit generic calls are unsupported",
                "related": [{
                    "path": "src/buffer.stasis",
                    "start": 7,
                    "end": 61,
                    "symbol": "capacity",
                    "message": "generic template declared here",
                }],
            })
        );
    }

    #[test]
    fn desktop_package_aot_artifact_root_is_temp_scoped_and_cleans_up() {
        let artifact_path = {
            let mut artifact_root = DesktopPackageAotArtifactRoot::new()
                .expect("create desktop package AOT artifact root");
            let artifact_path = artifact_root.path().to_path_buf();
            let temp_root = env::temp_dir();
            assert_eq!(
                artifact_path.parent(),
                Some(temp_root.as_path()),
                "package AOT artifacts must live directly below the OS temp directory"
            );
            assert!(
                artifact_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(DESKTOP_PACKAGE_AOT_ARTIFACT_PREFIX)),
                "package AOT artifact root must have a recognizable transaction-scoped name"
            );
            fs::write(artifact_path.join("marker"), "temporary").expect("write marker");
            artifact_root
                .cleanup()
                .expect("clean package AOT artifacts");
            assert!(!artifact_path.exists());
            artifact_path
        };
        assert!(
            !artifact_path.exists(),
            "the package AOT artifact root must stay removed after its guard is dropped"
        );

        let dropped_path = {
            let artifact_root = DesktopPackageAotArtifactRoot::new()
                .expect("create second desktop package AOT artifact root");
            let dropped_path = artifact_root.path().to_path_buf();
            fs::write(dropped_path.join("marker"), "temporary").expect("write drop marker");
            dropped_path
        };
        assert!(
            !dropped_path.exists(),
            "failed package paths must be cleaned when the guard unwinds"
        );
    }

    #[test]
    fn failed_package_does_not_publish_or_leave_staging_output() {
        let root = temp_dir("package_failure");
        create_project(root.clone(), "demo".to_string()).expect("create project");
        fs::write(root.join("src/main.stasis"), "function main(: i32 {\n")
            .expect("write invalid source");
        let workspace = load_workspace(Some(&root)).expect("load workspace");

        assert!(package_workspace(
            &workspace,
            PackageTarget::Desktop,
            Some(Path::new("dist/out")),
            true,
        )
        .is_err());
        assert!(!root.join("dist/out").exists());
        assert!(!root.join("dist/.out.staging").exists());
        remove_temp(&root);
    }

    #[cfg(windows)]
    #[test]
    fn windows_desktop_package_keeps_only_the_launcher_at_root() {
        let root = temp_dir("windows_desktop_payload");
        fs::create_dir_all(root.join("assets")).expect("create staged assets");
        let executable = root.join("demo.exe");
        fs::write(&executable, "launcher").expect("write launcher");
        fs::write(root.join("demo.exe.launch"), "dll=demo.dll").expect("write launch config");
        fs::write(root.join("demo.dll"), "game").expect("write game library");
        fs::write(root.join("stasis_graphics.dll"), "graphics").expect("write graphics runtime");
        fs::write(root.join("network_guest.bundle"), "guest").expect("write guest bundle");
        fs::write(root.join("network_guest.bundle.json"), "{}").expect("write bundle metadata");

        nest_windows_desktop_payload(&root, &executable).expect("nest package payload");

        assert!(executable.is_file());
        assert_eq!(
            fs::read_dir(&root)
                .expect("read package root")
                .map(|entry| entry.expect("root entry").file_name())
                .collect::<BTreeSet<_>>(),
            [OsString::from("app"), OsString::from("demo.exe")]
                .into_iter()
                .collect()
        );
        for relative in [
            "assets",
            "demo.dll",
            "demo.exe.launch",
            "network_guest.bundle",
            "network_guest.bundle.json",
            "stasis_graphics.dll",
        ] {
            assert!(root
                .join(WINDOWS_DESKTOP_PAYLOAD_DIR)
                .join(relative)
                .exists());
        }
        remove_temp(&root);
    }

    #[cfg(windows)]
    #[test]
    fn default_manifest_output_rejects_symlink_escape() {
        use std::os::windows::fs::symlink_dir;

        let root = temp_dir("symlink_output");
        let outside = temp_dir("symlink_outside");
        create_project(root.clone(), "demo".to_string()).expect("create project");
        fs::create_dir_all(&outside).expect("create outside directory");
        if symlink_dir(&outside, root.join("build")).is_err() {
            remove_temp(&root);
            remove_temp(&outside);
            return;
        }
        let workspace = load_workspace(Some(&root))
            .expect("load workspace")
            .resolve_for(CanonicalTarget::host())
            .expect("resolve host settings");
        assert!(build_workspace(&workspace, BuildMode::Dev, None)
            .expect_err("reject escaped default output")
            .contains("outside the workspace"));
        remove_temp(&root);
        remove_temp(&outside);
    }

    #[test]
    fn matching_toolchain_fingerprints_are_accepted() {
        let fingerprint = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        ensure_matching_build_fingerprints(
            fingerprint,
            fingerprint,
            Path::new("stasis_graphics.dll"),
        )
        .expect("matching CLI/runtime identity");
    }

    #[test]
    fn mismatched_toolchain_fingerprints_are_rejected_before_runtime_startup() {
        let expected = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let actual = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        let error =
            ensure_matching_build_fingerprints(expected, actual, Path::new("stasis_graphics.dll"))
                .expect_err("mismatched CLI/runtime identity");
        assert!(
            error.contains("toolchain build fingerprint mismatch"),
            "{error}"
        );
        assert!(error.contains(expected), "{error}");
        assert!(error.contains(actual), "{error}");
    }

    #[test]
    fn unverified_toolchain_fingerprints_are_rejected() {
        let error = ensure_matching_build_fingerprints(
            "development",
            "development",
            Path::new("stasis_graphics.dll"),
        )
        .expect_err("development is not an installed identity");
        assert!(error.contains("invalid build fingerprint"), "{error}");
    }

    #[test]
    fn missing_installed_runtime_is_an_editor_info_error() {
        let error = require_installed_runtime(Path::new("stasis.exe"), None)
            .expect_err("editor-info must reject a missing installed runtime");
        assert!(
            error.contains("graphics runtime is not installed beside"),
            "{error}"
        );
    }

    #[test]
    fn stamped_toolchain_rejects_missing_sibling_runtime() {
        let fingerprint = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let error = verify_installed_toolchain_identity_for(
            Path::new("stasis.exe"),
            None,
            Some(fingerprint),
            "development",
        )
        .expect_err("stamped toolchain must require its sibling runtime");
        assert_eq!(
            error,
            "the Stasis graphics runtime is not installed beside stasis.exe"
        );
    }

    #[test]
    fn unstamped_source_development_allows_missing_sibling_runtime() {
        verify_installed_toolchain_identity_for(Path::new("stasis.exe"), None, None, "development")
            .expect("unstamped source development may run without a sibling runtime");
    }

    #[test]
    fn every_run_mode_checks_installed_toolchain_identity() {
        assert!(command_requires_runtime(&ToolchainCommand::Run {
            watch: false,
            headless: true,
            ticks: 1,
            fast_forward: true,
        }));
        assert!(command_requires_runtime(&ToolchainCommand::Run {
            watch: true,
            headless: false,
            ticks: 0,
            fast_forward: false,
        }));
    }
}
