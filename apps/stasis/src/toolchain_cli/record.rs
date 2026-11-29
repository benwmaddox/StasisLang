use super::{project_compilation_configuration, CommandResult, Workspace};
use clap::Args;
use image::GenericImageView;
use serde_json::json;
use stasis::{
    run_play_in_process_with_input_script_window_title_profile_capture_and_project_configuration,
    run_play_in_process_with_replay_and_project_configuration, AudioDeviceProfileV1,
    PlayFrameCaptureConfig, PlayReplayConfig,
};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_AUDIO_DEVICE_PROFILE_BYTES: u64 = 32 * 1024;
const MAX_PROFILED_AUDIO_DEVICE_CALLBACKS: u64 = 10_000_000;

const MAX_DIMENSION: u32 = 8192;
const MAX_FPS: u32 = 240;
const MAX_FRAMES: u64 = 999_999;

#[derive(Debug, Args)]
pub(super) struct RecordArgs {
    /// Override the manifest entry with a project-relative .stasis file.
    #[arg(value_name = "ENTRY")]
    pub(super) entry: Option<PathBuf>,
    /// PNG frame directory, a .png final-frame screenshot, or an .mp4/.mp3 file.
    #[arg(long, value_name = "PATH")]
    pub(super) output: PathBuf,
    #[arg(long, value_name = "PIXELS")]
    pub(super) width: u32,
    #[arg(long, value_name = "PIXELS")]
    pub(super) height: u32,
    #[arg(long, value_name = "FPS")]
    pub(super) fps: u32,
    /// Capture exactly this many committed frames; with --replay this is also the exact simulation tick count.
    /// Defaults to the final frame of --input-script when one is given.
    #[arg(
        long,
        visible_alias = "ticks",
        conflicts_with = "duration",
        required_unless_present_any = ["duration", "input_script"]
    )]
    pub(super) frames: Option<u64>,
    /// Capture this many whole seconds (frames = duration * fps).
    #[arg(long, conflicts_with = "frames")]
    pub(super) duration: Option<u64>,
    /// Replace an existing --output (and --record-replay) after the new capture succeeds.
    #[arg(long, visible_alias = "force")]
    pub(super) overwrite: bool,
    /// Apply the existing deterministic pointer input timeline.
    #[arg(long, value_name = "PATH")]
    pub(super) input_script: Option<PathBuf>,
    /// Invoke this guest function once before each tick: function name(frame: i32): i32.
    #[arg(long, value_name = "FUNCTION")]
    pub(super) before_tick: Option<String>,
    /// Replay a compact observed-input session through normal simulation into PNG, audio, or MP4 output.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["input_script", "record_replay"])]
    pub(super) replay: Option<PathBuf>,
    /// Save this run as a replay session while also capturing frames or MP4.
    #[arg(long, value_name = "PATH", conflicts_with = "replay")]
    pub(super) record_replay: Option<PathBuf>,
    /// Simulate a deterministic audio device from a bounded versioned JSON profile.
    #[arg(long, value_name = "PATH")]
    pub(super) audio_device_profile: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputKind {
    PngSequence,
    Png,
    Mp4,
    Mp3,
}

pub(super) fn execute(workspace: &Workspace, args: RecordArgs) -> Result<CommandResult, String> {
    let input_script = args
        .input_script
        .as_deref()
        .map(|path| resolve_workspace_path(workspace, path, "input script"))
        .transpose()?;
    let script_final_frame = input_script
        .as_deref()
        .map(stasis::play_input_script_final_frame)
        .transpose()?
        .flatten();
    let frame_count = validate_args(&args, script_final_frame)?;
    let audio_device_profile = args
        .audio_device_profile
        .as_deref()
        .map(|path| load_audio_device_profile(workspace, path, Some(args.fps)))
        .transpose()?;
    if let Some(profile) = audio_device_profile.as_ref() {
        validate_profiled_record_callback_work(frame_count, args.fps, profile)?;
    }
    let output = absolute_path(&args.output)?;
    let parent = output
        .parent()
        .ok_or_else(|| format!("recording output has no parent: {}", output.display()))?;
    fs::create_dir_all(parent).map_err(|error| {
        format!(
            "recording stage failed: could not create output parent {}: {error}",
            parent.display()
        )
    })?;
    if output.exists() && !args.overwrite {
        return Err(format!(
            "recording output already exists: {} (pass --overwrite to replace it)",
            output.display()
        ));
    }
    let kind = output_kind(&output)?;
    if kind == OutputKind::Mp4 && (args.width % 2 != 0 || args.height % 2 != 0) {
        return Err(format!(
            "MP4 recording requires even dimensions for yuv420p (requested {}x{})",
            args.width, args.height
        ));
    }
    if matches!(kind, OutputKind::Mp4 | OutputKind::Mp3) {
        let audio_frames = frame_count
            .checked_mul(48_000)
            .ok_or_else(|| "recording audio sample schedule overflow".to_string())?
            / u64::from(args.fps);
        let audio_bytes = audio_frames
            .checked_mul(4)
            .ok_or_else(|| "recording WAV size overflow".to_string())?;
        if audio_bytes > u64::from(u32::MAX) - 36 {
            return Err("recording exceeds the bounded 4 GiB WAV staging limit".to_string());
        }
    }
    let entry = resolve_entry(workspace, args.entry.as_deref())?;
    let replay_record_output = args
        .record_replay
        .as_deref()
        .map(absolute_path)
        .transpose()?;
    if let Some(replay_output) = replay_record_output.as_ref() {
        if replay_output == &output {
            return Err("--record-replay must differ from --output".to_string());
        }
        if replay_output.exists() && !args.overwrite {
            return Err(format!(
                "replay recording already exists: {} (pass --overwrite to replace it)",
                replay_output.display()
            ));
        }
        let parent = replay_output.parent().ok_or_else(|| {
            format!(
                "replay recording output has no parent: {}",
                replay_output.display()
            )
        })?;
        fs::create_dir_all(parent).map_err(|error| {
            format!(
                "recording stage failed: could not create replay output parent {}: {error}",
                parent.display()
            )
        })?;
    }
    let stage_root = parent.join(format!(
        ".stasis-recording-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |value| value.as_nanos())
    ));
    let frames_dir = (kind != OutputKind::Mp3).then(|| stage_root.join("frames"));
    let staged_replay = stage_root.join("recording.replay.json");
    let replay = if let Some(path) = args.replay.as_deref() {
        Some(PlayReplayConfig::Replay(absolute_path(path)?))
    } else if replay_record_output.is_some() {
        Some(PlayReplayConfig::Record(staged_replay.clone()))
    } else {
        None
    };
    if let Err(error) = fs::create_dir(&stage_root) {
        return Err(format!(
            "recording stage failed: could not create {}: {error}",
            stage_root.display()
        ));
    }
    if let Some(frames_dir) = frames_dir.as_ref() {
        if let Err(error) = fs::create_dir_all(frames_dir) {
            cleanup_stage(&stage_root);
            return Err(format!(
                "recording stage failed: could not create {}: {error}",
                frames_dir.display()
            ));
        }
    }

    let capture = PlayFrameCaptureConfig {
        output_dir: frames_dir.clone(),
        width: args.width,
        height: args.height,
        fps: args.fps,
        frame_count,
        audio_output: matches!(kind, OutputKind::Mp4 | OutputKind::Mp3)
            .then(|| stage_root.join("audio.wav")),
        before_tick_function: args.before_tick.clone(),
        audio_device_profile,
        audio_health_output: args
            .audio_device_profile
            .as_ref()
            .map(|_| stage_root.join("audio-health.json")),
    };
    let result = if let Some(replay) = replay {
        run_play_in_process_with_replay_and_project_configuration(
            &entry,
            Some(&workspace.root),
            None,
            None,
            input_script.as_deref(),
            0,
            Some(frame_count),
            Some(&workspace.manifest.name),
            None,
            Some(capture),
            replay,
            project_compilation_configuration(workspace)?,
        )
    } else {
        run_play_in_process_with_input_script_window_title_profile_capture_and_project_configuration(
            &entry,
            Some(&workspace.root),
            None,
            None,
            input_script.as_deref(),
            0,
            Some(frame_count),
            Some(&workspace.manifest.name),
            None,
            capture,
            project_compilation_configuration(workspace)?,
        )
    };
    // The run staged its assets privately; leave that directory before removal,
    // and sweep day-old staging left by records that crashed.
    let _ = std::env::set_current_dir(&workspace.root);
    let own_staging = workspace.root.join(stasis::play_asset_staging_dir(true));
    let _ = fs::remove_dir_all(&own_staging);
    if let Some(Ok(entries)) = own_staging.parent().map(fs::read_dir) {
        let stale = std::time::Duration::from_secs(24 * 60 * 60);
        for entry in entries.flatten() {
            let old = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age > stale);
            if old {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
    if let Err(error) = result {
        cleanup_stage(&stage_root);
        return Err(format!(
            "recording play stage failed (recording presentation=hidden-sdl-software, {}x{} at {} fps, entry {}, output {}): {error}",
            args.width,
            args.height,
            args.fps,
            entry.display(),
            output.display()
        ));
    }
    let audio_health = if args.audio_device_profile.is_some() {
        let path = stage_root.join("audio-health.json");
        let bytes = fs::read(&path).map_err(|error| {
            cleanup_stage(&stage_root);
            format!(
                "recording audio health report is unavailable at {}: {error}",
                path.display()
            )
        })?;
        let report: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
            cleanup_stage(&stage_root);
            format!("recording audio health report is invalid JSON: {error}")
        })?;
        Some(report)
    } else {
        None
    };

    if let Some(frames_dir) = frames_dir.as_ref() {
        if let Err(error) = validate_frames(frames_dir, args.width, args.height, frame_count) {
            cleanup_stage(&stage_root);
            return Err(format!(
                "recording validation failed (recording presentation=hidden-sdl-software, {}x{} at {} fps, output {}): {error}",
                args.width,
                args.height,
                args.fps,
                output.display()
            ));
        }
    }
    if matches!(kind, OutputKind::Mp4 | OutputKind::Mp3) {
        let audio_path = stage_root.join("audio.wav");
        if let Err(error) = validate_wav(&audio_path, args.fps, frame_count) {
            cleanup_stage(&stage_root);
            return Err(format!(
                "recording audio validation failed (48 kHz stereo PCM16, output {}): {error}",
                output.display()
            ));
        }
    }

    // --overwrite moves the previous outputs into the stage after frames and audio
    // validate; a failed publish or encode restores them, and cleanup discards them.
    let mut displaced = Vec::new();
    if args.overwrite {
        let targets = std::iter::once(&output).chain(replay_record_output.iter());
        for (index, target) in targets.enumerate() {
            if !target.exists() {
                continue;
            }
            let aside = stage_root.join(format!("previous-output-{index}"));
            if let Err(error) = fs::rename(target, &aside) {
                restore_displaced(&displaced);
                cleanup_stage(&stage_root);
                return Err(format!(
                    "recording could not replace existing {}: {error}",
                    target.display()
                ));
            }
            displaced.push((aside, target.clone()));
        }
    }
    // The stage is complete before this atomic same-volume no-replace rename.
    let publish_result = if output.exists() {
        Err(format!(
            "recording publish refused to replace destination {}",
            output.display()
        ))
    } else {
        match kind {
            OutputKind::Png => stasis_dynload::atomic_rename_no_replace(
                &frames_dir
                    .as_ref()
                    .expect("PNG frame staging")
                    .join(format!("frame-{frame_count:06}.png")),
                &output,
            )
            .map_err(|error| {
                format!(
                    "recording publish failed for PNG screenshot {}: {error}",
                    output.display()
                )
            }),
            OutputKind::PngSequence => stasis_dynload::atomic_rename_no_replace(
                frames_dir.as_ref().expect("PNG frame staging"),
                &output,
            )
            .map_err(|error| {
                format!(
                    "recording publish failed for PNG sequence {}: {error}",
                    output.display()
                )
            }),
            OutputKind::Mp4 => encode_mp4(
                frames_dir.as_ref().expect("MP4 frame staging"),
                &stage_root,
                &output,
                args.fps,
                frame_count,
            ),
            OutputKind::Mp3 => encode_mp3(&stage_root, &output),
        }
    };
    if let Err(error) = publish_result {
        restore_displaced(&displaced);
        cleanup_stage(&stage_root);
        return Err(error);
    }
    if let Some(replay_output) = replay_record_output.as_ref() {
        if let Err(error) = stasis_dynload::atomic_rename_no_replace(&staged_replay, replay_output)
        {
            let rollback = rollback_published_output(&output, kind);
            restore_displaced(&displaced);
            cleanup_stage(&stage_root);
            return Err(format!(
                "recording replay publication failed for {}: {error}{}",
                replay_output.display(),
                rollback
                    .err()
                    .map(|error| format!("; primary output rollback failed: {error}"))
                    .unwrap_or_default()
            ));
        }
    }
    cleanup_stage(&stage_root);

    let format = match kind {
        OutputKind::Png => "png",
        OutputKind::PngSequence => "png-sequence",
        OutputKind::Mp4 => "mp4",
        OutputKind::Mp3 => "mp3",
    };
    let mut data = json!({
        "format": format,
        "output": output,
        "width": args.width,
        "height": args.height,
        "fps": args.fps,
        "frames": frame_count,
        "entry": entry,
        "replay_recording": replay_record_output,
    });
    let mut human = format!(
        "recorded {frame_count} frame(s) at {}x{} and {} fps to {}",
        args.width,
        args.height,
        args.fps,
        output.display()
    );
    if kind == OutputKind::Png {
        human = format!(
            "captured final frame {frame_count} at {}x{} to {}",
            args.width,
            args.height,
            output.display()
        );
    }
    if let Some(health) = audio_health {
        let status = health
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        let warnings = health
            .get("warnings")
            .and_then(serde_json::Value::as_array)
            .map(|warnings| {
                warnings
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .unwrap_or_default();
        if status == "failed" || status == "warning" {
            human.push_str(&format!("; audio health {status}"));
            if !warnings.is_empty() {
                human.push_str(&format!(": {warnings}"));
            }
        }
        data["audio_health"] = health;
    }
    Ok(CommandResult::success(human, data))
}

pub(super) fn load_audio_device_profile(
    workspace: &Workspace,
    path: &Path,
    expected_tick_hz: Option<u32>,
) -> Result<AudioDeviceProfileV1, String> {
    let path = resolve_workspace_path(workspace, path, "audio device profile")?;
    let metadata = fs::metadata(&path).map_err(|error| {
        format!(
            "failed to inspect audio device profile {}: {error}",
            path.display()
        )
    })?;
    if metadata.len() > MAX_AUDIO_DEVICE_PROFILE_BYTES {
        return Err(format!(
            "audio device profile {} exceeds the {} byte limit",
            path.display(),
            MAX_AUDIO_DEVICE_PROFILE_BYTES
        ));
    }
    let bytes = fs::read(&path).map_err(|error| {
        format!(
            "failed to read audio device profile {}: {error}",
            path.display()
        )
    })?;
    let profile: AudioDeviceProfileV1 = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid audio device profile {}: {error}", path.display()))?;
    profile
        .validate()
        .map_err(|error| format!("invalid audio device profile {}: {error}", path.display()))?;
    if let Some(expected_tick_hz) = expected_tick_hz {
        if profile.tick_hz != expected_tick_hz {
            return Err(format!(
                "audio device profile tick_hz {} must match --fps {}",
                profile.tick_hz, expected_tick_hz
            ));
        }
    }
    Ok(profile)
}

fn validate_profiled_record_callback_work(
    frame_count: u64,
    tick_hz: u32,
    profile: &AudioDeviceProfileV1,
) -> Result<(), String> {
    let base_time_us = frame_count
        .checked_mul(1_000_000)
        .ok_or_else(|| "audio device profile recording schedule overflow".to_string())?
        / u64::from(tick_hz);
    let reached_stall_ms = profile
        .producer_stalls
        .iter()
        .filter(|stall| u64::from(stall.after_tick) <= frame_count)
        .try_fold(0u64, |total, stall| {
            total
                .checked_add(u64::from(stall.duration_ms))
                .ok_or_else(|| "audio device profile stall schedule overflow".to_string())
        })?;
    let virtual_time_us = base_time_us
        .checked_add(
            reached_stall_ms
                .checked_mul(1000)
                .ok_or_else(|| "audio device profile stall schedule overflow".to_string())?,
        )
        .ok_or_else(|| "audio device profile recording schedule overflow".to_string())?;
    // The simulation emits callback k while floor(k * 1_000_000 / callback_hz)
    // is at or before the final virtual timestamp. This is the exact count,
    // including the extra time introduced by producer stalls.
    let callback_count = virtual_time_us
        .checked_add(1)
        .and_then(|time| time.checked_mul(u64::from(profile.callback_hz)))
        .and_then(|scaled| scaled.checked_sub(1))
        .ok_or_else(|| "audio device profile callback schedule overflow".to_string())?
        / 1_000_000;
    if callback_count > MAX_PROFILED_AUDIO_DEVICE_CALLBACKS {
        return Err(format!(
            "profiled recording schedules {callback_count} audio device callbacks, exceeding the {MAX_PROFILED_AUDIO_DEVICE_CALLBACKS} callback limit; reduce frames/duration, callback_hz, or producer stalls"
        ));
    }
    Ok(())
}

fn rollback_published_output(output: &Path, kind: OutputKind) -> Result<(), String> {
    let result = match kind {
        OutputKind::PngSequence => fs::remove_dir_all(output),
        OutputKind::Png | OutputKind::Mp4 | OutputKind::Mp3 => fs::remove_file(output),
    };
    result.map_err(|error| format!("could not remove {}: {error}", output.display()))
}

fn cleanup_stage(stage_root: &Path) {
    match fs::remove_dir_all(stage_root) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => eprintln!(
            "recording cleanup warning: could not remove staging directory {}: {error}",
            stage_root.display()
        ),
    }
}

fn restore_displaced(displaced: &[(PathBuf, PathBuf)]) {
    for (aside, target) in displaced {
        if !target.exists() {
            let _ = fs::rename(aside, target);
        }
    }
}

pub(super) fn validate_args(
    args: &RecordArgs,
    script_final_frame: Option<u64>,
) -> Result<u64, String> {
    if args.width == 0 || args.width > MAX_DIMENSION {
        return Err(format!("--width must be between 1 and {MAX_DIMENSION}"));
    }
    if args.height == 0 || args.height > MAX_DIMENSION {
        return Err(format!("--height must be between 1 and {MAX_DIMENSION}"));
    }
    if args.fps == 0 || args.fps > MAX_FPS {
        return Err(format!("--fps must be between 1 and {MAX_FPS}"));
    }
    let frames = match (args.frames, args.duration) {
        (Some(frames), None) => frames,
        (None, Some(duration)) => duration
            .checked_mul(u64::from(args.fps))
            .ok_or_else(|| "--duration * --fps overflows the recording frame count".to_string())?,
        (Some(_), Some(_)) => return Err("--frames cannot be combined with --duration".to_string()),
        (None, None) => script_final_frame.ok_or_else(|| {
            "one of --frames or --duration is required (or an --input-script with frames)"
                .to_string()
        })?,
    };
    if frames == 0 || frames > MAX_FRAMES {
        return Err(format!(
            "recording frame count must be between 1 and {MAX_FRAMES}"
        ));
    }
    if let Some(last) = script_final_frame.filter(|last| *last > frames) {
        return Err(format!(
            "recording stops at frame {frames} but --input-script ends at frame {last}; pass --frames {last} (or omit --frames to use the script length)"
        ));
    }
    Ok(frames)
}

fn output_kind(path: &Path) -> Result<OutputKind, String> {
    match path.extension().and_then(|value| value.to_str()) {
        None => Ok(OutputKind::PngSequence),
        Some(extension) if extension.eq_ignore_ascii_case("png") => Ok(OutputKind::Png),
        Some(extension) if extension.eq_ignore_ascii_case("mp4") => Ok(OutputKind::Mp4),
        Some(extension) if extension.eq_ignore_ascii_case("mp3") => Ok(OutputKind::Mp3),
        Some(extension) => Err(format!(
            "unsupported recording output extension .{extension} for {}; use an extensionless PNG directory, .png, .mp4, or .mp3",
            path.display()
        )),
    }
}

fn absolute_path(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|directory| directory.join(path))
            .map_err(|error| {
                format!(
                    "failed to resolve recording path {}: {error}",
                    path.display()
                )
            })
    }
}

fn resolve_workspace_path(
    workspace: &Workspace,
    path: &Path,
    label: &str,
) -> Result<PathBuf, String> {
    let candidate = if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace.root.join(path)
    };
    let resolved = candidate
        .canonicalize()
        .map_err(|error| format!("failed to resolve {label} {}: {error}", candidate.display()))?;
    if !comparison_path(&resolved).starts_with(comparison_path(&workspace.root)) {
        return Err(format!(
            "{label} {} must stay under workspace {}",
            resolved.display(),
            workspace.root.display()
        ));
    }
    Ok(resolved)
}

fn comparison_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let value = path.to_string_lossy();
        if let Some(value) = value.strip_prefix(r"\\?\") {
            return PathBuf::from(value);
        }
    }
    path.to_path_buf()
}

fn resolve_entry(workspace: &Workspace, entry: Option<&Path>) -> Result<PathBuf, String> {
    let path = entry.unwrap_or_else(|| Path::new(&workspace.manifest.entry));
    let resolved = resolve_workspace_path(workspace, path, "recording entry")?;
    if resolved.extension().and_then(|value| value.to_str()) != Some("stasis") {
        return Err(format!(
            "recording entry must be a .stasis file: {}",
            resolved.display()
        ));
    }
    Ok(resolved)
}

fn validate_frames(
    frames_dir: &Path,
    width: u32,
    height: u32,
    expected: u64,
) -> Result<(), String> {
    let mut paths = fs::read_dir(frames_dir)
        .map_err(|error| format!("failed to inspect staged frames: {error}"))?
        .map(|entry| entry.map(|value| value.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("failed to inspect staged frame entry: {error}"))?;
    paths.sort();
    if paths.len() as u64 != expected {
        return Err(format!(
            "expected {expected} PNG frames, found {}",
            paths.len()
        ));
    }
    for (index, path) in paths.iter().enumerate() {
        let expected_name = format!("frame-{:06}.png", index + 1);
        if path.file_name().and_then(|value| value.to_str()) != Some(expected_name.as_str()) {
            return Err(format!(
                "unexpected frame ordering/name at {}",
                path.display()
            ));
        }
        let image = image::open(path).map_err(|error| {
            format!("failed to decode staged frame {}: {error}", path.display())
        })?;
        if image.dimensions() != (width, height) {
            return Err(format!(
                "frame {} has dimensions {}x{}, expected {}x{}",
                path.display(),
                image.width(),
                image.height(),
                width,
                height
            ));
        }
    }
    Ok(())
}

fn validate_wav(path: &Path, fps: u32, frame_count: u64) -> Result<(), String> {
    let mut file =
        fs::File::open(path).map_err(|error| format!("failed to open staged WAV: {error}"))?;
    let mut header = [0u8; 44];
    file.read_exact(&mut header)
        .map_err(|error| format!("failed to read staged WAV header: {error}"))?;
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return Err("WAV header is missing RIFF/WAVE signatures".to_string());
    }
    if &header[12..16] != b"fmt " || u16::from_le_bytes([header[20], header[21]]) != 1 {
        return Err("WAV is not uncompressed PCM".to_string());
    }
    let channels = u16::from_le_bytes([header[22], header[23]]);
    let sample_rate = u32::from_le_bytes([header[24], header[25], header[26], header[27]]);
    let bits = u16::from_le_bytes([header[34], header[35]]);
    let data_size = u32::from_le_bytes([header[40], header[41], header[42], header[43]]) as u64;
    let file_size = file
        .metadata()
        .map_err(|error| format!("failed to inspect staged WAV: {error}"))?
        .len();
    let expected_frames = frame_count
        .checked_mul(48_000)
        .ok_or_else(|| "WAV sample schedule overflow".to_string())?
        / u64::from(fps);
    let expected_bytes = expected_frames
        .checked_mul(4)
        .ok_or_else(|| "WAV size overflow".to_string())?;
    if channels != 2 || sample_rate != 48_000 || bits != 16 {
        return Err(format!(
            "expected PCM16 48 kHz stereo, got channels={channels} rate={sample_rate} bits={bits}"
        ));
    }
    if data_size != expected_bytes || file_size != 44 + data_size {
        return Err(format!(
            "expected {expected_frames} audio frames ({expected_bytes} bytes), got {} bytes",
            data_size
        ));
    }
    Ok(())
}

fn encode_mp4(
    frames_dir: &Path,
    stage_root: &Path,
    output: &Path,
    fps: u32,
    frame_count: u64,
) -> Result<(), String> {
    let staged_output = stage_root.join("recording.mp4");
    let pattern = frames_dir.join("frame-%06d.png");
    let audio = stage_root.join("audio.wav");
    let command = Command::new("ffmpeg")
        .args(ffmpeg_args(
            &pattern,
            &audio,
            &staged_output,
            fps,
            frame_count,
        ))
        .output()
        .map_err(|error| format!("MP4 encoder failure: could not start ffmpeg: {error}"))?;
    if !command.status.success() {
        let detail = String::from_utf8_lossy(&command.stderr).trim().to_string();
        return Err(format!(
            "MP4 encoder failure: ffmpeg exited with {}{}",
            command.status,
            if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            }
        ));
    }
    let metadata = fs::metadata(&staged_output).map_err(|error| {
        format!(
            "MP4 encoder failure: ffmpeg produced no artifact {}: {error}",
            staged_output.display()
        )
    })?;
    if metadata.len() == 0 {
        return Err(format!(
            "MP4 encoder failure: ffmpeg produced an empty artifact {}",
            staged_output.display()
        ));
    }
    fs::remove_dir_all(frames_dir).map_err(|error| {
        format!(
            "recording cleanup failed before MP4 publication for {}: {error}",
            frames_dir.display()
        )
    })?;
    stasis_dynload::atomic_rename_no_replace(&staged_output, output).map_err(|error| {
        format!(
            "recording publish failed for MP4 {}: {error}",
            output.display()
        )
    })?;
    Ok(())
}

fn encode_mp3(stage_root: &Path, output: &Path) -> Result<(), String> {
    let staged_output = stage_root.join("recording.mp3");
    let audio = stage_root.join("audio.wav");
    let command = Command::new("ffmpeg")
        .args(ffmpeg_mp3_args(&audio, &staged_output))
        .output()
        .map_err(|error| format!("MP3 encoder failure: could not start ffmpeg: {error}"))?;
    if !command.status.success() {
        let detail = String::from_utf8_lossy(&command.stderr).trim().to_string();
        return Err(format!(
            "MP3 encoder failure: ffmpeg exited with {}{}",
            command.status,
            if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            }
        ));
    }
    let metadata = fs::metadata(&staged_output).map_err(|error| {
        format!(
            "MP3 encoder failure: ffmpeg produced no artifact {}: {error}",
            staged_output.display()
        )
    })?;
    if metadata.len() == 0 {
        return Err(format!(
            "MP3 encoder failure: ffmpeg produced an empty artifact {}",
            staged_output.display()
        ));
    }
    stasis_dynload::atomic_rename_no_replace(&staged_output, output).map_err(|error| {
        format!(
            "recording publish failed for MP3 {}: {error}",
            output.display()
        )
    })
}

fn ffmpeg_args(
    pattern: &Path,
    audio: &Path,
    output: &Path,
    fps: u32,
    frame_count: u64,
) -> Vec<String> {
    vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-y".to_string(),
        "-framerate".to_string(),
        fps.to_string(),
        "-i".to_string(),
        pattern.display().to_string(),
        "-i".to_string(),
        audio.display().to_string(),
        "-map".to_string(),
        "0:v:0".to_string(),
        "-map".to_string(),
        "1:a:0".to_string(),
        "-frames:v".to_string(),
        frame_count.to_string(),
        "-c:v".to_string(),
        "libx264".to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        "-c:a".to_string(),
        "aac".to_string(),
        "-ar".to_string(),
        "48000".to_string(),
        "-ac".to_string(),
        "2".to_string(),
        "-r".to_string(),
        fps.to_string(),
        "-shortest".to_string(),
        "-f".to_string(),
        "mp4".to_string(),
        output.display().to_string(),
    ]
}

fn ffmpeg_mp3_args(audio: &Path, output: &Path) -> Vec<String> {
    vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-y".to_string(),
        "-i".to_string(),
        audio.display().to_string(),
        "-vn".to_string(),
        "-map".to_string(),
        "0:a:0".to_string(),
        "-c:a".to_string(),
        "libmp3lame".to_string(),
        "-ar".to_string(),
        "48000".to_string(),
        "-ac".to_string(),
        "2".to_string(),
        "-f".to_string(),
        "mp3".to_string(),
        output.display().to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> RecordArgs {
        RecordArgs {
            entry: None,
            output: PathBuf::from("frames"),
            width: 640,
            height: 360,
            fps: 60,
            frames: Some(3),
            duration: None,
            input_script: None,
            before_tick: None,
            replay: None,
            record_replay: None,
            audio_device_profile: None,
            overwrite: false,
        }
    }

    #[test]
    fn duration_uses_checked_fps_product() {
        let mut value = args();
        value.frames = None;
        value.duration = Some(2);
        assert_eq!(validate_args(&value, None).expect("duration"), 120);
    }

    #[test]
    fn frames_default_to_and_must_reach_the_input_script_length() {
        let mut value = args();
        value.frames = None;
        assert_eq!(validate_args(&value, Some(45)).expect("script length"), 45);
        assert!(validate_args(&value, None).is_err());
        value.frames = Some(30);
        let error = validate_args(&value, Some(45)).expect_err("short capture");
        assert!(
            error.contains("frame 30") && error.contains("--frames 45"),
            "{error}"
        );
        value.frames = Some(60);
        assert_eq!(validate_args(&value, Some(45)).expect("longer capture"), 60);
    }

    #[test]
    fn invalid_bounds_are_rejected_before_staging() {
        let mut value = args();
        value.width = MAX_DIMENSION + 1;
        assert!(validate_args(&value, None).is_err());
        let mut value = args();
        value.fps = MAX_FPS + 1;
        assert!(validate_args(&value, None).is_err());
        let mut value = args();
        value.frames = Some(0);
        assert!(validate_args(&value, None).is_err());
    }

    #[test]
    fn output_extension_contract_is_unambiguous() {
        assert_eq!(
            output_kind(Path::new("frames")),
            Ok(OutputKind::PngSequence)
        );
        assert_eq!(output_kind(Path::new("capture.MP4")), Ok(OutputKind::Mp4));
        assert_eq!(output_kind(Path::new("capture.PNG")), Ok(OutputKind::Png));
        assert_eq!(output_kind(Path::new("capture.mp3")), Ok(OutputKind::Mp3));
        assert!(output_kind(Path::new("capture.mov")).is_err());
    }

    #[test]
    fn profiled_record_callback_budget_includes_reached_stalls() {
        let profile = AudioDeviceProfileV1 {
            schema_version: 1,
            tick_hz: 60,
            callback_hz: 1000,
            refuse_push_for_ms: 0,
            pause_windows: Vec::new(),
            producer_stalls: vec![stasis::AudioDeviceProducerStallV1 {
                after_tick: 599_999,
                duration_ms: 17,
            }],
        };
        assert!(validate_profiled_record_callback_work(599_999, 60, &profile).is_ok());

        let over_budget = AudioDeviceProfileV1 {
            producer_stalls: vec![stasis::AudioDeviceProducerStallV1 {
                after_tick: 599_999,
                duration_ms: 18,
            }],
            ..profile.clone()
        };
        let error = validate_profiled_record_callback_work(599_999, 60, &over_budget)
            .expect_err("one extra millisecond exceeds the exact callback budget");
        assert!(error.contains("audio device callbacks"));
        assert!(error.contains("reduce frames/duration, callback_hz, or producer stalls"));

        let unreachable_stall = AudioDeviceProfileV1 {
            producer_stalls: vec![stasis::AudioDeviceProducerStallV1 {
                after_tick: 600_000,
                duration_ms: 600_000,
            }],
            ..profile
        };
        assert!(validate_profiled_record_callback_work(599_999, 60, &unreachable_stall).is_ok());
    }

    #[test]
    fn published_primary_outputs_can_be_rolled_back() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "stasis-record-publish-rollback-{}-{stamp}",
            std::process::id()
        ));
        let frames = root.join("frames");
        fs::create_dir_all(&frames).expect("create published PNG directory");
        fs::write(frames.join("frame.png"), b"frame").expect("write published PNG");
        rollback_published_output(&frames, OutputKind::PngSequence).expect("rollback PNG output");
        assert!(!frames.exists());

        fs::create_dir_all(&root).expect("recreate test root");
        let png = root.join("screenshot.png");
        fs::write(&png, b"png").expect("write published screenshot");
        rollback_published_output(&png, OutputKind::Png).expect("rollback PNG screenshot");
        assert!(!png.exists());
        let mp4 = root.join("recording.mp4");
        fs::write(&mp4, b"mp4").expect("write published MP4");
        rollback_published_output(&mp4, OutputKind::Mp4).expect("rollback MP4 output");
        assert!(!mp4.exists());

        let mp3 = root.join("recording.mp3");
        fs::write(&mp3, b"mp3").expect("write published MP3");
        rollback_published_output(&mp3, OutputKind::Mp3).expect("rollback MP3 output");
        assert!(!mp3.exists());
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn ffmpeg_contract_preserves_exact_rate_and_count() {
        let args = ffmpeg_args(
            Path::new("frames/frame-%06d.png"),
            Path::new("audio.wav"),
            Path::new("out.mp4"),
            59,
            177,
        );
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-framerate" && pair[1] == "59"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-r" && pair[1] == "59"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-frames:v" && pair[1] == "177"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-pix_fmt" && pair[1] == "yuv420p"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-map" && pair[1] == "0:v:0"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-map" && pair[1] == "1:a:0"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-c:a" && pair[1] == "aac"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-ar" && pair[1] == "48000"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-ac" && pair[1] == "2"));
    }

    #[test]
    fn ffmpeg_mp3_contract_is_audio_only_and_fixed_rate() {
        let args = ffmpeg_mp3_args(Path::new("audio.wav"), Path::new("out.mp3"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-map" && pair[1] == "0:a:0"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-c:a" && pair[1] == "libmp3lame"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-ar" && pair[1] == "48000"));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-ac" && pair[1] == "2"));
        assert!(!args.iter().any(|value| value == "-frames:v"));
    }
}
