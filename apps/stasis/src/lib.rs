#![forbid(unsafe_code)]
#![cfg_attr(not(debug_assertions), deny(warnings))]

mod compiler_backend;
mod events;
mod frame_pacer;
mod host_set_registry;
#[cfg(test)]
mod jit_test_support;
mod live_workspace;
mod mobile_aot_bindings;
mod play_error_toasts;
mod record_replay;
// The CLI binary owns release packaging; the library includes this module for
// its shared asset-validation tests but does not call the packaging entrypoints.
#[allow(dead_code)]
mod release_assets;
mod runtime_exec;
mod stasis_test_runner;
mod watch;
mod webp_encoder;
mod window_config;
pub mod windows_signing;

pub use compiler_backend::build_aot_direct_storage_source;
#[doc(hidden)]
pub use compiler_backend::replay_snapshot_bridge_can_emit;
#[doc(hidden)]
pub use compiler_backend::rewrite_packaged_json_asset_paths;
pub use compiler_backend::run_self_host_aot_cli;
pub use compiler_backend::run_self_host_aot_cli_with_desktop_network;
pub use compiler_backend::run_self_host_aot_cli_with_desktop_network_and_artifact_root;
pub use compiler_backend::run_self_host_aot_cli_with_options;
pub use compiler_backend::run_self_host_aot_cli_with_options_and_artifact_root;
pub use compiler_backend::run_self_host_aot_cli_with_project_configuration;
#[doc(hidden)]
pub use compiler_backend::run_self_host_aot_cli_with_project_configuration_and_release_asset_transforms;
pub use compiler_backend::sign_output_artifact_if_configured;
pub use compiler_backend::{
    DesktopNativeAdapterConfig, DesktopNetworkMode, DesktopSystemLinks, LinuxSystemLibrary,
    MacosSystemFramework, ProjectCompilationConfiguration, WindowsSystemLibrary,
};
pub use events::RunnerEvent;
pub use live_workspace::{
    run_project_tests_bounded, run_project_tests_bounded_with_receipt,
    run_staged_project_tests_bounded, LiveRunConfig,
};
pub use mobile_aot_bindings::{
    audit_mobile_aot_bindings, escape_mobile_c_string_literal, mobile_aot_function_for,
    write_mobile_aot_bindings_source, write_mobile_aot_bindings_source_with_profile,
    write_mobile_aot_bindings_source_with_profile_and_assets,
    write_mobile_aot_bindings_source_with_profile_and_assets_and_snapshot,
    write_mobile_aot_replay_identity,
};
pub use record_replay::{packaged_replay_compatibility, simulation_state_hash, PlayReplayConfig};
pub use stasis_test_runner::{
    natural_path_cmp, run_jit_tests_in_directory,
    run_jit_tests_in_directory_with_project_root_and_session,
    run_jit_tests_in_directory_with_project_root_session_and_validator,
    run_jit_tests_in_directory_with_session, StasisTestRunSession, StasisTestRunSummary,
};
pub use window_config::WindowConfig;
pub use windows_signing::{
    provision_local_certificate, sign_artifacts, signing_required, status as signing_status,
    verify_artifacts, ProvisionResult, SigningOptions, SigningStatus,
};

use compiler_backend::{IncrementalCompilerBackend, PreparedJitSwap};
use frame_pacer::FramePacer;
use live_workspace::LiveWorkspace;
use play_error_toasts::{EmbeddedToastFont, PlayErrorToasts};
use record_replay::{
    compact_observed_fields, validate_compact_replay_contract, CompactReplayMetadata, ReplayPlayer,
    ReplayRecorder,
};
use runtime_exec::RuntimeLauncher;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use stasis_assets::{
    load_project_asset_manifest, prepare_asset_bundle, AssetLimits, DEFAULT_ASSET_MANIFEST_PATH,
};
#[cfg(test)]
use stasis_compiler::backend::development_swap::DevelopmentSwapStatus;
use stasis_compiler::backend::development_swap::{
    commit_development_swap, DevelopmentSwapDescriptor, DevelopmentSwapHost, DevelopmentSwapReceipt,
};
use stasis_compiler::backend::jit::{JitEnginePackage, JitExternProfile, JitProcess};
use stasis_compiler::backend::state_data::StateDataBinding;
use stasis_compiler::backend::state_migration::{
    activate_candidate_transactionally, finalize_runtime_preview, plan_state_migration,
    MAX_STATE_SNAPSHOT_BYTES,
};
use stasis_compiler::backend::EngineEntrypoints;
use stasis_jit::FunctionPointerTable;
use stasis_runner::swap::contracts::{
    AotFunctionSymbol, CompileRequest, CompileResult, CompileStatus, Diagnostic,
    DiagnosticSeverity, FileChangeEvent, FileChangeKind, FnId, FunctionPatch, FunctionPatchSet,
    JitCodePtrOverride, LayoutHash, RequestId, SwapCommitResult, SwapCommitStatus, TargetMode,
    TextSource,
};
use stasis_runner::swap::pipeline::{CompilerBackend, DevHotSwapPipeline};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::Duration;
use std::time::Instant;
use watch::WatchService;

const SWAP_FLASH_TICKS_MAX: u32 = 180;
const TICK_BUDGET_SAMPLE_LIMIT: usize = 4096;
const DESKTOP_FRAME_EVIDENCE_ENV: &str = "STASIS_DESKTOP_FRAME_EVIDENCE";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayProfileConfig {
    pub functions: Vec<String>,
    pub warmup_ticks: u64,
    pub output_path: Option<PathBuf>,
}

/// Deterministic version-one profile for simulating a device-backed audio
/// stream during a headless validation or recording run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioDeviceProfileV1 {
    pub schema_version: u32,
    pub tick_hz: u32,
    pub callback_hz: u32,
    pub refuse_push_for_ms: u32,
    pub pause_windows: Vec<AudioDevicePauseWindowV1>,
    pub producer_stalls: Vec<AudioDeviceProducerStallV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioDevicePauseWindowV1 {
    pub start_ms: u32,
    pub end_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioDeviceProducerStallV1 {
    pub after_tick: u32,
    pub duration_ms: u32,
}

const AUDIO_DEVICE_PROFILE_MAX_TIME_MS: u32 = 600_000;
const AUDIO_DEVICE_PROFILE_MAX_EVENTS: usize = 64;

impl AudioDeviceProfileV1 {
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != 1 {
            return Err(format!(
                "audio device profile schema_version must be 1 (got {})",
                self.schema_version
            ));
        }
        if !(1..=240).contains(&self.tick_hz) {
            return Err("audio device profile tick_hz must be between 1 and 240".to_string());
        }
        if !(1..=1000).contains(&self.callback_hz) {
            return Err("audio device profile callback_hz must be between 1 and 1000".to_string());
        }
        if self.refuse_push_for_ms > AUDIO_DEVICE_PROFILE_MAX_TIME_MS {
            return Err(format!(
                "audio device profile refuse_push_for_ms must not exceed {AUDIO_DEVICE_PROFILE_MAX_TIME_MS}"
            ));
        }
        if self.pause_windows.len() > AUDIO_DEVICE_PROFILE_MAX_EVENTS {
            return Err(format!(
                "audio device profile may contain at most {AUDIO_DEVICE_PROFILE_MAX_EVENTS} pause windows"
            ));
        }
        let mut previous_end = 0;
        for (index, window) in self.pause_windows.iter().enumerate() {
            if window.start_ms >= window.end_ms {
                return Err(format!(
                    "audio device profile pause window {index} must end after it starts"
                ));
            }
            if window.end_ms > AUDIO_DEVICE_PROFILE_MAX_TIME_MS {
                return Err(format!(
                    "audio device profile pause window {index} must end by {AUDIO_DEVICE_PROFILE_MAX_TIME_MS} ms"
                ));
            }
            if index > 0 && window.start_ms < previous_end {
                return Err(
                    "audio device profile pause windows must be sorted and non-overlapping"
                        .to_string(),
                );
            }
            previous_end = window.end_ms;
        }
        if self.producer_stalls.len() > AUDIO_DEVICE_PROFILE_MAX_EVENTS {
            return Err(format!(
                "audio device profile may contain at most {AUDIO_DEVICE_PROFILE_MAX_EVENTS} producer stalls"
            ));
        }
        let mut previous_tick = 0;
        let mut total_stall_ms = 0u32;
        for (index, stall) in self.producer_stalls.iter().enumerate() {
            if stall.after_tick == 0 || stall.after_tick <= previous_tick {
                return Err(
                    "audio device profile producer stalls must use strictly increasing after_tick values starting at 1"
                        .to_string(),
                );
            }
            if stall.duration_ms == 0 || stall.duration_ms > AUDIO_DEVICE_PROFILE_MAX_TIME_MS {
                return Err(format!(
                    "audio device profile producer stall {index} duration_ms must be between 1 and {AUDIO_DEVICE_PROFILE_MAX_TIME_MS}"
                ));
            }
            total_stall_ms = total_stall_ms
                .checked_add(stall.duration_ms)
                .ok_or_else(|| "audio device profile total stall duration overflow".to_string())?;
            if total_stall_ms > AUDIO_DEVICE_PROFILE_MAX_TIME_MS {
                return Err(format!(
                    "audio device profile total producer stall duration must not exceed {AUDIO_DEVICE_PROFILE_MAX_TIME_MS} ms"
                ));
            }
            previous_tick = stall.after_tick;
        }
        Ok(())
    }
}

/// Fixed-rate capture inserted into the existing JIT play loop.
///
/// The runtime owns presentation and PNG encoding; the host only schedules one
/// pre-present capture for each committed rendered frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayFrameCaptureConfig {
    pub output_dir: Option<PathBuf>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frame_count: u64,
    pub audio_output: Option<PathBuf>,
    pub before_tick_function: Option<String>,
    pub audio_device_profile: Option<AudioDeviceProfileV1>,
    pub audio_health_output: Option<PathBuf>,
}

/// Deterministic callback clock shared by profiled headless record and validate.
pub struct RecordingAudioDeviceSimulation<'a> {
    gfx: &'a stasis_dynload::StasisGraphicsApi,
    profile: AudioDeviceProfileV1,
    next_callback: u64,
    stall_offset_us: u64,
    state_time_us: u64,
    state: Option<(bool, bool)>,
    audio_output: Option<RecordingAudioDeviceOutput>,
}

impl<'a> RecordingAudioDeviceSimulation<'a> {
    pub fn new(
        gfx: &'a stasis_dynload::StasisGraphicsApi,
        profile: AudioDeviceProfileV1,
    ) -> Result<Self, String> {
        Self::new_inner(gfx, profile, None)
    }

    fn new_with_audio_output(
        gfx: &'a stasis_dynload::StasisGraphicsApi,
        profile: AudioDeviceProfileV1,
        sink: RecordingAudioSink,
        frame_limit: u64,
    ) -> Result<Self, String> {
        Self::new_inner(
            gfx,
            profile,
            Some(RecordingAudioDeviceOutput { sink, frame_limit }),
        )
    }

    fn new_inner(
        gfx: &'a stasis_dynload::StasisGraphicsApi,
        profile: AudioDeviceProfileV1,
        audio_output: Option<RecordingAudioDeviceOutput>,
    ) -> Result<Self, String> {
        profile.validate()?;
        gfx.configure_recording_audio_device_v1(profile.callback_hz, profile.refuse_push_for_ms)?;
        let mut simulation = Self {
            gfx,
            profile,
            next_callback: 0,
            stall_offset_us: 0,
            state_time_us: 0,
            state: None,
            audio_output,
        };
        simulation.set_state_at(0)?;
        Ok(simulation)
    }

    /// Advance callbacks until the start of a zero-based guest tick.
    pub fn advance_to_tick(&mut self, tick_index: u64) -> Result<(), String> {
        let tick_us = tick_index
            .checked_mul(1_000_000)
            .ok_or_else(|| "audio profile tick schedule overflow".to_string())?
            / u64::from(self.profile.tick_hz);
        let target_us = tick_us
            .checked_add(self.stall_offset_us)
            .ok_or_else(|| "audio profile stalled clock overflow".to_string())?;
        self.advance_to_us(target_us, true)
    }

    /// Advance the device through the interval after a completed one-based tick.
    pub fn finish_tick(&mut self, completed_ticks: u32) -> Result<(), String> {
        let tick_us = u64::from(completed_ticks)
            .checked_mul(1_000_000)
            .ok_or_else(|| "audio profile tick schedule overflow".to_string())?
            / u64::from(self.profile.tick_hz);
        let normal_target_us = tick_us
            .checked_add(self.stall_offset_us)
            .ok_or_else(|| "audio profile stalled clock overflow".to_string())?;
        self.advance_to_us(normal_target_us, true)?;
        if let Some(stall) = self
            .profile
            .producer_stalls
            .iter()
            .find(|stall| stall.after_tick == completed_ticks)
        {
            let stall_us = u64::from(stall.duration_ms)
                .checked_mul(1000)
                .ok_or_else(|| "audio profile stall schedule overflow".to_string())?;
            let stalled_target_us = normal_target_us
                .checked_add(stall_us)
                .ok_or_else(|| "audio profile stalled clock overflow".to_string())?;
            self.advance_to_us(stalled_target_us, false)?;
            self.stall_offset_us = self
                .stall_offset_us
                .checked_add(stall_us)
                .ok_or_else(|| "audio profile stalled clock overflow".to_string())?;
        }
        Ok(())
    }

    pub fn health(&self) -> Result<AudioHealthReportV1, String> {
        self.gfx
            .recording_audio_health_v1()
            .map(audio_health_report_v1)
    }

    fn finish_audio_output(&mut self) -> Result<bool, String> {
        let Some(output) = self.audio_output.take() else {
            return Ok(false);
        };
        output.finish()?;
        Ok(true)
    }

    fn advance_to_us(&mut self, target_us: u64, keep_audio_output: bool) -> Result<(), String> {
        if target_us < self.state_time_us {
            return Err("audio profile device clock moved backward".to_string());
        }
        loop {
            let callback_end_index = self
                .next_callback
                .checked_add(1)
                .ok_or_else(|| "audio profile callback schedule overflow".to_string())?;
            let callback_end = callback_end_index
                .checked_mul(1_000_000)
                .ok_or_else(|| "audio profile callback schedule overflow".to_string())?
                / u64::from(self.profile.callback_hz);
            if callback_end > target_us {
                break;
            }
            // Callback output is observed when the callback completes. Using
            // this event time keeps state transitions monotone across guest
            // tick boundaries when device and tick rates differ.
            self.set_state_at(callback_end)?;
            let first_frame = self
                .next_callback
                .checked_mul(48_000)
                .ok_or_else(|| "audio profile sample schedule overflow".to_string())?
                / u64::from(self.profile.callback_hz);
            let last_frame = callback_end_index
                .checked_mul(48_000)
                .ok_or_else(|| "audio profile sample schedule overflow".to_string())?
                / u64::from(self.profile.callback_hz);
            let frame_count = usize::try_from(last_frame - first_frame)
                .map_err(|_| "audio profile callback is too large".to_string())?;
            let mut output = vec![0.0f32; frame_count.saturating_mul(2)];
            self.gfx
                .advance_recording_audio_device_f32_interleaved(&mut output)?;
            if let Some(audio_output) = self.audio_output.as_mut() {
                audio_output.append_callback(&output, keep_audio_output)?;
            }
            self.next_callback = callback_end_index;
        }
        self.set_state_at(target_us)
    }

    fn set_state_at(&mut self, time_us: u64) -> Result<(), String> {
        if time_us < self.state_time_us {
            return Err("audio profile device state time moved backward".to_string());
        }
        let accepting = time_us >= u64::from(self.profile.refuse_push_for_ms) * 1000;
        let paused = self.profile.pause_windows.iter().any(|window| {
            time_us >= u64::from(window.start_ms) * 1000
                && time_us < u64::from(window.end_ms) * 1000
        });
        if self.state != Some((accepting, paused)) {
            self.gfx
                .set_recording_audio_device_state_v1(accepting, paused)?;
            self.state = Some((accepting, paused));
        }
        self.state_time_us = time_us;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AudioHealthReportV1 {
    pub status: String,
    pub peak: f32,
    pub rms: f32,
    pub first_sound_frame: u32,
    pub longest_silent_run_after_sound: u32,
    pub trailing_silent_frames: u32,
    pub push_attempts: u32,
    pub requested_frames: u32,
    pub accepted_frames: u32,
    pub refused_pushes: u32,
    pub refused_frames: u32,
    pub underruns: u32,
    pub warnings: Vec<String>,
}

pub fn audio_health_report_v1(
    health: stasis_dynload::RecordingAudioHealthV1,
) -> AudioHealthReportV1 {
    let mut warnings = Vec::new();
    let failed = health.push_attempts > 0
        && (health.accepted_frames == 0
            || health.first_sound_frame == u32::MAX
            || health.peak <= f32::EPSILON);
    if failed {
        warnings.push(
            "AudioStream.push() was called but the simulated device produced no audible output"
                .to_string(),
        );
    } else if health.push_attempts > 0 {
        if health.refused_pushes > 0 {
            warnings.push(format!(
                "the simulated device refused {} push attempt(s); the guest accepted {} frame(s)",
                health.refused_pushes, health.accepted_frames
            ));
        }
        if health.underruns > 0 {
            warnings.push(format!(
                "the simulated device had {} underrun(s)",
                health.underruns
            ));
        }
        if health.trailing_silent_frames > 48_000 {
            warnings.push(format!(
                "audio ended with {} trailing silent frame(s) after sound",
                health.trailing_silent_frames
            ));
        }
    }
    let status = if health.push_attempts == 0 {
        "not_exercised"
    } else if failed {
        "failed"
    } else if warnings.is_empty() {
        "healthy"
    } else {
        "warning"
    };
    AudioHealthReportV1 {
        status: status.to_string(),
        peak: health.peak,
        rms: health.rms,
        first_sound_frame: health.first_sound_frame,
        longest_silent_run_after_sound: health.longest_silent_run_after_sound,
        trailing_silent_frames: health.trailing_silent_frames,
        push_attempts: health.push_attempts,
        requested_frames: health.requested_frames,
        accepted_frames: health.accepted_frames,
        refused_pushes: health.refused_pushes,
        refused_frames: health.refused_frames,
        underruns: health.underruns,
        warnings,
    }
}

const RECORDING_AUDIO_SAMPLE_RATE: u64 = 48_000;
const RECORDING_AUDIO_CHANNELS: u16 = 2;

fn recording_audio_target_samples(frame: u64, fps: u32) -> Result<u64, String> {
    if fps == 0 {
        return Err("recording audio stage requires a positive frame rate".to_string());
    }
    frame
        .checked_mul(RECORDING_AUDIO_SAMPLE_RATE)
        .ok_or_else(|| "recording audio stage sample schedule overflow".to_string())
        .map(|samples| samples / u64::from(fps))
}

struct RecordingAudioSink {
    file: fs::File,
    frame_count: u64,
}

struct RecordingAudioDeviceOutput {
    sink: RecordingAudioSink,
    frame_limit: u64,
}

impl RecordingAudioDeviceOutput {
    fn append_callback(&mut self, samples: &[f32], retain: bool) -> Result<(), String> {
        self.sink
            .append_device_callback(samples, self.frame_limit, retain)
    }

    fn finish(self) -> Result<(), String> {
        self.sink.finish_exact(self.frame_limit)
    }
}

struct RecordingAudioTeardown<'a> {
    gfx: &'a stasis_dynload::StasisGraphicsApi,
}

impl Drop for RecordingAudioTeardown<'_> {
    fn drop(&mut self) {
        let _ = self.gfx.set_recording_audio_config(false);
    }
}

impl RecordingAudioSink {
    fn create(path: &Path) -> Result<Self, String> {
        let mut file = fs::File::create(path).map_err(|error| {
            format!(
                "recording audio stage failed to create {}: {error}",
                path.display()
            )
        })?;
        file.write_all(&[0u8; 44]).map_err(|error| {
            format!(
                "recording audio stage failed to reserve WAV header {}: {error}",
                path.display()
            )
        })?;
        Ok(Self {
            file,
            frame_count: 0,
        })
    }

    fn append(&mut self, samples: &[f32]) -> Result<(), String> {
        if samples.len() % usize::from(RECORDING_AUDIO_CHANNELS) != 0 {
            return Err("recording audio mix returned non-stereo sample count".to_string());
        }
        let mut pcm = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            let clamped = sample.clamp(-1.0, 1.0);
            let value = if clamped <= -1.0 {
                i16::MIN
            } else {
                (clamped * f32::from(i16::MAX)).round() as i16
            };
            pcm.extend_from_slice(&value.to_le_bytes());
        }
        self.file.write_all(&pcm).map_err(|error| {
            format!("recording audio stage failed to write WAV samples: {error}")
        })?;
        self.frame_count = self
            .frame_count
            .saturating_add((samples.len() / usize::from(RECORDING_AUDIO_CHANNELS)) as u64);
        Ok(())
    }

    fn append_device_callback(
        &mut self,
        samples: &[f32],
        frame_limit: u64,
        retain: bool,
    ) -> Result<(), String> {
        if samples.len() % usize::from(RECORDING_AUDIO_CHANNELS) != 0 {
            return Err("recording audio callback returned non-stereo samples".to_string());
        }
        if !retain {
            return Ok(());
        }
        let remaining = frame_limit.saturating_sub(self.frame_count);
        let callback_frames = (samples.len() / usize::from(RECORDING_AUDIO_CHANNELS)) as u64;
        let frames_to_append = callback_frames.min(remaining);
        let sample_count = usize::try_from(frames_to_append)
            .ok()
            .and_then(|frames| frames.checked_mul(usize::from(RECORDING_AUDIO_CHANNELS)))
            .ok_or_else(|| "recording audio callback sample count overflow".to_string())?;
        self.append(&samples[..sample_count])
    }

    fn finish_exact(mut self, frame_limit: u64) -> Result<(), String> {
        if self.frame_count > frame_limit {
            return Err(format!(
                "profiled recording produced {} audio frames, exceeding its exact {frame_limit}-frame duration",
                self.frame_count
            ));
        }
        const SILENCE: [f32; 2048] = [0.0; 2048];
        while self.frame_count < frame_limit {
            let remaining = frame_limit - self.frame_count;
            let frames = remaining.min((SILENCE.len() / 2) as u64) as usize;
            self.append(&SILENCE[..frames * 2])?;
        }
        self.finish()
    }

    fn finish(mut self) -> Result<(), String> {
        let data_bytes = self
            .frame_count
            .checked_mul(u64::from(RECORDING_AUDIO_CHANNELS) * 2)
            .ok_or_else(|| "recording audio WAV size overflow".to_string())?;
        let riff_size = 36u64
            .checked_add(data_bytes)
            .ok_or_else(|| "recording audio WAV RIFF size overflow".to_string())?;
        if data_bytes > u64::from(u32::MAX) || riff_size > u64::from(u32::MAX) {
            return Err("recording audio WAV exceeds RIFF size limit".to_string());
        }
        let mut header = Vec::with_capacity(44);
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&(riff_size as u32).to_le_bytes());
        header.extend_from_slice(b"WAVEfmt ");
        header.extend_from_slice(&16u32.to_le_bytes());
        header.extend_from_slice(&1u16.to_le_bytes());
        header.extend_from_slice(&RECORDING_AUDIO_CHANNELS.to_le_bytes());
        header.extend_from_slice(&(RECORDING_AUDIO_SAMPLE_RATE as u32).to_le_bytes());
        header.extend_from_slice(&(RECORDING_AUDIO_SAMPLE_RATE as u32 * 4).to_le_bytes());
        header.extend_from_slice(&4u16.to_le_bytes());
        header.extend_from_slice(&16u16.to_le_bytes());
        header.extend_from_slice(b"data");
        header.extend_from_slice(&(data_bytes as u32).to_le_bytes());
        self.file
            .seek(SeekFrom::Start(0))
            .and_then(|_| self.file.write_all(&header))
            .and_then(|_| self.file.flush())
            .map_err(|error| format!("recording audio stage failed to finalize WAV: {error}"))
    }
}

struct PlayCaptureEnvironment {
    previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
    _lock: MutexGuard<'static, ()>,
}

static PLAY_CAPTURE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

struct PlayCurrentDirectoryGuard {
    path: PathBuf,
}

impl Drop for PlayCurrentDirectoryGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.path);
    }
}

impl PlayCaptureEnvironment {
    fn install(config: &PlayFrameCaptureConfig) -> Result<Self, String> {
        if config.width == 0 || config.height == 0 || config.fps == 0 || config.frame_count == 0 {
            return Err(
                "recording capture requires positive dimensions and frame count".to_string(),
            );
        }
        let lock = PLAY_CAPTURE_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .map_err(|_| "recording capture process lock is poisoned".to_string())?;
        if let Some(output_dir) = config.output_dir.as_ref() {
            fs::create_dir_all(output_dir).map_err(|error| {
                format!(
                    "failed to create recording staging directory {}: {error}",
                    output_dir.display()
                )
            })?;
        }
        let names = [
            "STASIS_RECORDING_WIDTH",
            "STASIS_RECORDING_HEIGHT",
            "STASIS_RECORDING_FPS",
            "STASIS_RECORDING_PRESENTATION",
            "STASIS_WINDOW_HIDDEN",
            "STASIS_GFX_VSYNC",
            "SDL_VIDEODRIVER",
            "SDL_RENDER_DRIVER",
        ];
        let previous = names
            .into_iter()
            .map(|name| (name, std::env::var_os(name)))
            .collect();
        std::env::set_var("STASIS_RECORDING_WIDTH", config.width.to_string());
        std::env::set_var("STASIS_RECORDING_HEIGHT", config.height.to_string());
        std::env::set_var("STASIS_RECORDING_FPS", config.fps.to_string());
        std::env::set_var("STASIS_RECORDING_PRESENTATION", "1");
        std::env::set_var("STASIS_WINDOW_HIDDEN", "1");
        std::env::set_var("STASIS_GFX_VSYNC", "0");
        std::env::set_var("SDL_VIDEODRIVER", "dummy");
        std::env::set_var("SDL_RENDER_DRIVER", "software");
        stasis_dynload::set_recording_clock(config.fps, 0);
        Ok(Self {
            previous,
            _lock: lock,
        })
    }
}

impl Drop for PlayCaptureEnvironment {
    fn drop(&mut self) {
        stasis_dynload::clear_recording_clock();
        for (name, value) in self.previous.drain(..).rev() {
            if let Some(value) = value {
                std::env::set_var(name, value);
            } else {
                std::env::remove_var(name);
            }
        }
    }
}

const PLAY_PROFILE_FRAME_LIMIT: usize = 1200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlayProfileMode {
    CorrelatedHostFrames,
    GuestTicks,
    Unsupported,
}

impl PlayProfileMode {
    fn name(self) -> &'static str {
        match self {
            Self::CorrelatedHostFrames => "metrics_published_submissions",
            Self::GuestTicks => "guest_ticks",
            Self::Unsupported => "unsupported",
        }
    }

    fn function_sample_basis(self) -> &'static str {
        match self {
            Self::CorrelatedHostFrames => "metrics_published_submissions",
            Self::GuestTicks => "committed_guest_ticks",
            Self::Unsupported => "none",
        }
    }
}

#[derive(Debug, Clone)]
struct CollectedPlayProfileSample {
    candidate_id: u64,
    tick_index: u64,
    guest_tick_us: Option<u64>,
    guest_render_us: Option<u64>,
    host_metrics: Option<stasis_dynload::StasisPerformanceMetricsV1>,
    function_samples: Vec<stasis_dynload::JitProfileSample>,
}

#[derive(Debug)]
struct PlayProfileCollector {
    warmup_ticks: u64,
    mode: Option<PlayProfileMode>,
    unavailable_reason: Option<String>,
    last_metrics_rejection: Option<String>,
    collection_stopped: bool,
    samples: Vec<CollectedPlayProfileSample>,
    next_candidate_id: u64,
    candidate_count: u64,
    rejected_metrics_count: u64,
    window_start_tick: Option<u64>,
    window_end_tick: Option<u64>,
    cap_reached: bool,
    truncated_by_cap: bool,
    code_swap_resets: u64,
}

impl PlayProfileCollector {
    fn new(warmup_ticks: u64) -> Self {
        Self {
            warmup_ticks,
            mode: None,
            unavailable_reason: None,
            last_metrics_rejection: None,
            collection_stopped: false,
            samples: Vec::new(),
            next_candidate_id: 1,
            candidate_count: 0,
            rejected_metrics_count: 0,
            window_start_tick: None,
            window_end_tick: None,
            cap_reached: false,
            truncated_by_cap: false,
            code_swap_resets: 0,
        }
    }

    fn warmup_complete(&self, completed_ticks: u64) -> bool {
        self.mode.is_none() && completed_ticks >= self.warmup_ticks
    }

    fn start(&mut self, mode: PlayProfileMode, unavailable_reason: Option<String>) {
        self.mode = Some(mode);
        self.unavailable_reason = unavailable_reason;
    }

    fn accepts_guest_samples(&self) -> bool {
        matches!(
            self.mode,
            Some(PlayProfileMode::CorrelatedHostFrames | PlayProfileMode::GuestTicks)
        ) && !self.collection_stopped
            && self.samples.len() < PLAY_PROFILE_FRAME_LIMIT
    }

    fn begin_candidate(&mut self) -> Option<u64> {
        if !self.accepts_guest_samples() {
            return None;
        }
        let candidate_id = self.next_candidate_id;
        self.next_candidate_id = self.next_candidate_id.saturating_add(1);
        self.candidate_count = self.candidate_count.saturating_add(1);
        Some(candidate_id)
    }

    fn reject_metrics(&mut self, reason: impl Into<String>) {
        self.rejected_metrics_count = self.rejected_metrics_count.saturating_add(1);
        self.last_metrics_rejection = Some(reason.into());
    }

    fn stop_collection(&mut self, reason: impl Into<String>) {
        self.collection_stopped = true;
        self.unavailable_reason = Some(reason.into());
    }

    fn commit_sample(
        &mut self,
        candidate_id: u64,
        tick_index: u64,
        guest_tick_us: Option<u64>,
        guest_render_us: Option<u64>,
        host_metrics: Option<stasis_dynload::StasisPerformanceMetricsV1>,
        function_samples: Vec<stasis_dynload::JitProfileSample>,
    ) {
        debug_assert!(self.accepts_guest_samples());
        if self.samples.is_empty() {
            self.window_start_tick = Some(tick_index);
        }
        self.window_end_tick = Some(tick_index);
        self.samples.push(CollectedPlayProfileSample {
            candidate_id,
            tick_index,
            guest_tick_us,
            guest_render_us,
            host_metrics,
            function_samples,
        });
        if self.samples.len() == PLAY_PROFILE_FRAME_LIMIT {
            self.cap_reached = true;
        }
    }

    fn mark_post_cap_submission(&mut self) {
        if self.cap_reached {
            self.truncated_by_cap = true;
        }
    }

    fn reset_after_code_swap(&mut self) {
        self.samples.clear();
        self.window_start_tick = None;
        self.window_end_tick = None;
        self.candidate_count = 0;
        self.rejected_metrics_count = 0;
        self.last_metrics_rejection = None;
        self.cap_reached = false;
        self.truncated_by_cap = false;
        self.code_swap_resets = self.code_swap_resets.saturating_add(1);
    }

    fn status(&self) -> &'static str {
        if self.mode.is_none() {
            "warmup_not_reached"
        } else if self.mode == Some(PlayProfileMode::Unsupported) {
            "unsupported"
        } else if self.collection_stopped {
            "stopped_unavailable"
        } else if self.cap_reached {
            "cap_reached"
        } else if self.samples.is_empty() {
            "no_accepted_samples"
        } else {
            "collected"
        }
    }
}

#[derive(Debug, Serialize)]
struct PlayProfileGuestTickRow {
    tick_index: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    frame_id: Option<u64>,
    tick_us: Option<u64>,
    guest_render_us: Option<u64>,
}

#[derive(Debug, Serialize)]
struct PlayProfileHostFrameRow {
    frame_id: u64,
    tick_index: u64,
    metrics_publication: &'static str,
    backend: String,
    tick_us: Option<u64>,
    guest_render_us: Option<u64>,
    host_replay_us: Option<u64>,
    render_prep_us: Option<u64>,
    gpu_submit_us: Option<u64>,
    gpu_execution_us: Option<u64>,
    frame_work_us: Option<u64>,
    present_wait_us: Option<u64>,
    commands: Option<u64>,
    lines: Option<u64>,
    rectangles: Option<u64>,
    sprites: Option<u64>,
    text: Option<u64>,
    instances: Option<u64>,
    batches: Option<u64>,
    draw_calls: Option<u64>,
    texture_switches: Option<u64>,
    uploaded_bytes: Option<u64>,
}

#[derive(Debug, Serialize)]
struct ProfilePhaseSummary {
    available_sample_count: usize,
    total_us: Option<u64>,
    median_us: Option<u64>,
    p95_us: Option<u64>,
    max_us: Option<u64>,
}

#[derive(Debug, Serialize)]
struct ProfileFunctionCostSummary {
    sample_basis: &'static str,
    available_sample_count: usize,
    total_ns: Option<u64>,
    median_ns: Option<u64>,
    p95_ns: Option<u64>,
    max_ns: Option<u64>,
}

#[derive(Debug, Serialize)]
struct PlayProfileFunctionRow {
    root: &'static str,
    function_id: u32,
    function: String,
    source: String,
    calls: u64,
    inclusive_ns: u64,
    exclusive_ns: u64,
    average_inclusive_ns: u64,
    max_inclusive_ns: u64,
    inclusive_frame_cost: ProfileFunctionCostSummary,
    exclusive_frame_cost: ProfileFunctionCostSummary,
}

fn profile_metric_value(value: u32) -> Option<u64> {
    (value != stasis_dynload::STASIS_PERF_UNAVAILABLE).then(|| u64::from(value))
}

fn summarize_profile_values(
    mut values: Vec<u64>,
) -> (usize, Option<u64>, Option<u64>, Option<u64>, Option<u64>) {
    if values.is_empty() {
        return (0, None, None, None, None);
    }
    values.sort_unstable();
    let count = values.len();
    let median = if count % 2 == 0 {
        let left = values[count / 2 - 1];
        let right = values[count / 2];
        Some(left / 2 + right / 2 + (left % 2 + right % 2) / 2)
    } else {
        Some(values[count / 2])
    };
    let p95_rank = count.saturating_mul(95).saturating_add(99) / 100;
    let p95 = values[p95_rank.saturating_sub(1)];
    let total = values.iter().copied().fold(0_u64, u64::saturating_add);
    (
        count,
        Some(total),
        median,
        Some(p95),
        values.last().copied(),
    )
}

fn profile_phase_summary(values: Vec<Option<u64>>) -> ProfilePhaseSummary {
    let (available_sample_count, total_us, median_us, p95_us, max_us) =
        summarize_profile_values(values.into_iter().flatten().collect());
    ProfilePhaseSummary {
        available_sample_count,
        total_us,
        median_us,
        p95_us,
        max_us,
    }
}

fn profile_function_cost_summary(
    values: Vec<u64>,
    sample_basis: &'static str,
) -> ProfileFunctionCostSummary {
    let (available_sample_count, total_ns, median_ns, p95_ns, max_ns) =
        summarize_profile_values(values);
    ProfileFunctionCostSummary {
        sample_basis,
        available_sample_count,
        total_ns,
        median_ns,
        p95_ns,
        max_ns,
    }
}

fn profile_root_name(root: stasis_dynload::JitProfileRoot) -> &'static str {
    match root {
        stasis_dynload::JitProfileRoot::Tick => "tick",
        stasis_dynload::JitProfileRoot::Render => "render",
        stasis_dynload::JitProfileRoot::Unscoped => "unscoped",
    }
}

fn profile_function_frame_costs(
    frames: &[CollectedPlayProfileSample],
    root: stasis_dynload::JitProfileRoot,
    function_id: u32,
    exclusive: bool,
) -> Vec<u64> {
    frames
        .iter()
        .map(|frame| {
            frame
                .function_samples
                .iter()
                .find(|sample| sample.root == root && sample.function_id == function_id)
                .map(|sample| {
                    if exclusive {
                        sample.exclusive_ns
                    } else {
                        sample.inclusive_ns
                    }
                })
                .unwrap_or(0)
        })
        .collect()
}

fn aggregate_committed_profile_samples(
    frames: &[CollectedPlayProfileSample],
) -> Vec<stasis_dynload::JitProfileSample> {
    let mut aggregates: BTreeMap<
        (stasis_dynload::JitProfileRoot, u32),
        stasis_dynload::JitProfileSample,
    > = BTreeMap::new();
    for sample in frames.iter().flat_map(|frame| &frame.function_samples) {
        if sample.root == stasis_dynload::JitProfileRoot::Unscoped {
            continue;
        }
        let aggregate = aggregates
            .entry((sample.root, sample.function_id))
            .or_insert(stasis_dynload::JitProfileSample {
                root: sample.root,
                function_id: sample.function_id,
                calls: 0,
                inclusive_ns: 0,
                exclusive_ns: 0,
                max_inclusive_ns: 0,
            });
        aggregate.calls = aggregate.calls.saturating_add(sample.calls);
        aggregate.inclusive_ns = aggregate.inclusive_ns.saturating_add(sample.inclusive_ns);
        aggregate.exclusive_ns = aggregate.exclusive_ns.saturating_add(sample.exclusive_ns);
        aggregate.max_inclusive_ns = aggregate.max_inclusive_ns.max(sample.max_inclusive_ns);
    }
    aggregates.into_values().collect()
}

fn play_profile_guest_tick_row(
    sample: &CollectedPlayProfileSample,
    mode: PlayProfileMode,
) -> PlayProfileGuestTickRow {
    let frame_id = (mode == PlayProfileMode::CorrelatedHostFrames).then_some(sample.candidate_id);
    PlayProfileGuestTickRow {
        tick_index: sample.tick_index,
        frame_id,
        tick_us: sample
            .host_metrics
            .and_then(|metrics| profile_metric_value(metrics.tick_us))
            .or(sample.guest_tick_us),
        guest_render_us: sample
            .host_metrics
            .and_then(|metrics| profile_metric_value(metrics.guest_render_us))
            .or(sample.guest_render_us),
    }
}

fn play_profile_host_frame_row(
    sample: &CollectedPlayProfileSample,
) -> Option<PlayProfileHostFrameRow> {
    let metrics = sample.host_metrics?;
    Some(PlayProfileHostFrameRow {
        frame_id: sample.candidate_id,
        tick_index: sample.tick_index,
        metrics_publication: "published",
        backend: metrics.backend_name(),
        tick_us: profile_metric_value(metrics.tick_us),
        guest_render_us: profile_metric_value(metrics.guest_render_us),
        host_replay_us: profile_metric_value(metrics.host_replay_us),
        render_prep_us: profile_metric_value(metrics.render_prep_us),
        gpu_submit_us: profile_metric_value(metrics.gpu_submit_us),
        gpu_execution_us: profile_metric_value(metrics.gpu_execution_us),
        frame_work_us: profile_metric_value(metrics.frame_work_us),
        present_wait_us: profile_metric_value(metrics.present_wait_us),
        commands: profile_metric_value(metrics.commands),
        lines: profile_metric_value(metrics.lines),
        rectangles: profile_metric_value(metrics.rectangles),
        sprites: profile_metric_value(metrics.sprites),
        text: profile_metric_value(metrics.text),
        instances: profile_metric_value(metrics.instances),
        batches: profile_metric_value(metrics.batches),
        draw_calls: profile_metric_value(metrics.draw_calls),
        texture_switches: profile_metric_value(metrics.texture_switches),
        uploaded_bytes: profile_metric_value(metrics.uploaded_bytes),
    })
}

struct ProfileMetricsToggleGuard<'a> {
    graphics: &'a stasis_dynload::StasisGraphicsApi,
}

impl<'a> ProfileMetricsToggleGuard<'a> {
    fn enable(graphics: &'a stasis_dynload::StasisGraphicsApi) -> Result<Self, String> {
        if !graphics.host_set_performance_metrics_enabled(true) {
            return Err("runtime lacks the performance-metrics enable toggle".to_string());
        }
        match graphics.host_get_latest_performance_metrics_v1() {
            Ok(Some(_)) => Ok(Self { graphics }),
            Ok(None) => {
                graphics.host_set_performance_metrics_enabled(false);
                Err("runtime lacks the v1 performance-metrics snapshot getter".to_string())
            }
            Err(error) => {
                graphics.host_set_performance_metrics_enabled(false);
                Err(error)
            }
        }
    }

    fn rearm(&self) -> Result<(), String> {
        if self.graphics.host_set_performance_metrics_enabled(true) {
            Ok(())
        } else {
            Err("runtime performance-metrics enable toggle became unavailable".to_string())
        }
    }
}

impl Drop for ProfileMetricsToggleGuard<'_> {
    fn drop(&mut self) {
        // This guard owns the profiling request bit. The runtime's HUD flag is
        // independent and continues collecting while the visible HUD is on.
        self.graphics.host_set_performance_metrics_enabled(false);
    }
}

fn play_profile_window_mode(
    graphics: &stasis_dynload::StasisGraphicsApi,
    host_window_initialized: bool,
) -> (
    PlayProfileMode,
    Option<ProfileMetricsToggleGuard<'_>>,
    Option<String>,
) {
    if !host_window_initialized {
        return (PlayProfileMode::GuestTicks, None, None);
    }
    match ProfileMetricsToggleGuard::enable(graphics) {
        Ok(guard) => (PlayProfileMode::CorrelatedHostFrames, Some(guard), None),
        Err(reason) => (
            PlayProfileMode::Unsupported,
            None,
            Some(format!("host metrics unavailable: {reason}")),
        ),
    }
}

fn validate_published_profile_metrics(
    metrics: &stasis_dynload::StasisPerformanceMetricsV1,
) -> Result<(), String> {
    if metrics.frame_work_us == stasis_dynload::STASIS_PERF_UNAVAILABLE {
        return Err(
            "runtime did not publish a new frame-work sample after the metrics reset".to_string(),
        );
    }
    if metrics.backend_name() == "SDL" {
        let required_fields = [
            ("tick_us", metrics.tick_us),
            ("guest_render_us", metrics.guest_render_us),
            ("host_replay_us", metrics.host_replay_us),
            ("commands", metrics.commands),
            ("lines", metrics.lines),
            ("rectangles", metrics.rectangles),
            ("sprites", metrics.sprites),
            ("text", metrics.text),
        ];
        if let Some((name, _)) = required_fields
            .iter()
            .find(|(_, value)| *value == stasis_dynload::STASIS_PERF_UNAVAILABLE)
        {
            return Err(format!(
                "new SDL metrics record has unavailable required field {name}"
            ));
        }
    }
    Ok(())
}

fn build_play_profile_document(
    config: &PlayProfileConfig,
    collector: &PlayProfileCollector,
    functions: Vec<PlayProfileFunctionRow>,
) -> Value {
    let mode = collector.mode.unwrap_or(PlayProfileMode::Unsupported);
    let guest_ticks: Vec<_> = collector
        .samples
        .iter()
        .map(|sample| play_profile_guest_tick_row(sample, mode))
        .collect();
    let host_frames: Vec<_> = collector
        .samples
        .iter()
        .filter_map(play_profile_host_frame_row)
        .collect();
    let phase_values = |value: fn(&CollectedPlayProfileSample) -> Option<u64>| {
        profile_phase_summary(collector.samples.iter().map(value).collect())
    };
    serde_json::json!({
        "schema_version": 2,
        "clock": "native_monotonic",
        "units": {
            "function_costs": "nanoseconds",
            "runtime_phases": "microseconds",
            "command_counts": "commands",
        },
        "warmup_ticks": config.warmup_ticks,
        "profile_functions": config.functions,
        "window": {
            "status": collector.status(),
            "basis": collector.mode.map(PlayProfileMode::name),
            "sample_count": collector.samples.len(),
            "guest_tick_count": guest_ticks.len(),
            "host_frame_count": host_frames.len(),
            "start_tick": collector.window_start_tick,
            "end_tick": collector.window_end_tick,
            "start_frame_id": collector.samples.first().and_then(|sample| {
                (collector.mode == Some(PlayProfileMode::CorrelatedHostFrames))
                    .then_some(sample.candidate_id)
            }),
            "end_frame_id": collector.samples.last().and_then(|sample| {
                (collector.mode == Some(PlayProfileMode::CorrelatedHostFrames))
                    .then_some(sample.candidate_id)
            }),
            "candidate_count": collector.candidate_count,
            "rejected_metrics_count": collector.rejected_metrics_count,
            "frame_limit": PLAY_PROFILE_FRAME_LIMIT,
            "cap_reached": collector.cap_reached,
            "truncated_by_cap": collector.truncated_by_cap,
            "code_swap_resets": collector.code_swap_resets,
            "unavailable_reason": collector.unavailable_reason,
            "last_metrics_rejection": collector.last_metrics_rejection,
        },
        "frame_semantics": {
            "host_rows": "native metrics-published submission attempts; publication does not certify successful presentation",
            "guest_headless_rows": "completed guest tick/render pairs without native host frame identifiers",
            "present_wait_in_frame_work": false,
        },
        "phases": {
            "tick": phase_values(|sample| sample.host_metrics
                .and_then(|metrics| profile_metric_value(metrics.tick_us))
                .or(sample.guest_tick_us)),
            "guest_render": phase_values(|sample| sample.host_metrics
                .and_then(|metrics| profile_metric_value(metrics.guest_render_us))
                .or(sample.guest_render_us)),
            "host_replay": phase_values(|sample| sample.host_metrics
                .and_then(|metrics| profile_metric_value(metrics.host_replay_us))),
            "render_prep": phase_values(|sample| sample.host_metrics
                .and_then(|metrics| profile_metric_value(metrics.render_prep_us))),
            "gpu_submit": phase_values(|sample| sample.host_metrics
                .and_then(|metrics| profile_metric_value(metrics.gpu_submit_us))),
            "gpu_execution": phase_values(|sample| sample.host_metrics
                .and_then(|metrics| profile_metric_value(metrics.gpu_execution_us))),
            "frame_work": phase_values(|sample| sample.host_metrics
                .and_then(|metrics| profile_metric_value(metrics.frame_work_us))),
            "present_wait": phase_values(|sample| sample.host_metrics
                .and_then(|metrics| profile_metric_value(metrics.present_wait_us))),
        },
        "guest_ticks": guest_ticks,
        "host_frames": host_frames,
        "functions": functions,
    })
}

struct JitProfilerGuard;

impl Drop for JitProfilerGuard {
    fn drop(&mut self) {
        stasis_dynload::disable_jit_profiler();
    }
}

fn finish_play_profile(
    jit: &JitProcess,
    config: &PlayProfileConfig,
    collector: &PlayProfileCollector,
) -> Result<(), String> {
    stasis_dynload::disable_jit_profiler();
    let snapshot = jit
        .program_snapshot()
        .ok_or_else(|| "profiled play session has no program snapshot".to_string())?;
    let functions_by_id: BTreeMap<u32, (&str, &str)> = snapshot
        .functions()
        .iter()
        .filter_map(|function| {
            snapshot
                .files()
                .get(function.file_id as usize)
                .map(|file| (function.id, (function.name.as_str(), file.path.as_str())))
        })
        .collect();
    let aggregate_samples = aggregate_committed_profile_samples(&collector.samples);
    let sample_basis = collector
        .mode
        .map(PlayProfileMode::function_sample_basis)
        .unwrap_or("none");
    let mut rows: Vec<PlayProfileFunctionRow> = aggregate_samples
        .into_iter()
        .filter_map(|sample| {
            let (name, source) = functions_by_id.get(&sample.function_id).copied()?;
            Some(PlayProfileFunctionRow {
                root: profile_root_name(sample.root),
                function_id: sample.function_id,
                function: name.to_string(),
                source: source.to_string(),
                calls: sample.calls,
                inclusive_ns: sample.inclusive_ns,
                exclusive_ns: sample.exclusive_ns,
                average_inclusive_ns: sample.inclusive_ns / sample.calls.max(1),
                max_inclusive_ns: sample.max_inclusive_ns,
                inclusive_frame_cost: profile_function_cost_summary(
                    profile_function_frame_costs(
                        &collector.samples,
                        sample.root,
                        sample.function_id,
                        false,
                    ),
                    sample_basis,
                ),
                exclusive_frame_cost: profile_function_cost_summary(
                    profile_function_frame_costs(
                        &collector.samples,
                        sample.root,
                        sample.function_id,
                        true,
                    ),
                    sample_basis,
                ),
            })
        })
        .collect();
    rows.sort_by(|left, right| {
        left.root
            .cmp(right.root)
            .then_with(|| right.exclusive_ns.cmp(&left.exclusive_ns))
            .then_with(|| right.inclusive_ns.cmp(&left.inclusive_ns))
            .then_with(|| left.function.cmp(&right.function))
    });

    println!(
        "PROFILE|root|function|calls|inclusive_us|exclusive_us|avg_inclusive_ns|max_inclusive_ns"
    );
    for row in &rows {
        println!(
            "PROFILE|{}|{}|{}|{}|{}|{}|{}",
            row.root,
            row.function,
            row.calls,
            row.inclusive_ns / 1_000,
            row.exclusive_ns / 1_000,
            row.average_inclusive_ns,
            row.max_inclusive_ns
        );
    }
    for requested in &config.functions {
        if !rows.iter().any(|row| row.function == *requested) {
            eprintln!(
                "PROFILE_WARNING|function={requested}|reason=no completed calls; verify spelling, reachability, warmup, and @inline lowering"
            );
        }
    }
    if let Some(path) = config.output_path.as_ref() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "failed to create profile output directory {}: {error}",
                    parent.display()
                )
            })?;
        }
        let document = build_play_profile_document(config, collector, rows);
        fs::write(
            path,
            serde_json::to_vec_pretty(&document)
                .map_err(|error| format!("failed to encode profile report: {error}"))?,
        )
        .map_err(|error| format!("failed to write profile report {}: {error}", path.display()))?;
        println!("PROFILE_OUTPUT|{}", path.display());
    }
    Ok(())
}

struct DesktopFrameEvidence {
    file: fs::File,
}

impl DesktopFrameEvidence {
    fn from_env() -> Result<Option<Self>, String> {
        let Some(path) = std::env::var_os(DESKTOP_FRAME_EVIDENCE_ENV).map(PathBuf::from) else {
            return Ok(None);
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "failed to create frame evidence directory {}: {error}",
                    parent.display()
                )
            })?;
        }
        let file = fs::File::create(&path).map_err(|error| {
            format!(
                "failed to create frame evidence {}: {error}",
                path.display()
            )
        })?;
        Ok(Some(Self { file }))
    }

    fn record(
        &mut self,
        frame: u64,
        entry_revision: u64,
        guest_trace: u32,
        submission: [i32; 5],
    ) -> Result<(), String> {
        writeln!(
            self.file,
            "{{\"schema\":\"stasis.desktop_frame.v1\",\"frame\":{frame},\"entry_revision\":{entry_revision},\"accepted\":{},\"rejected\":{},\"presented\":{},\"validation\":{},\"guest_trace\":{guest_trace},\"trace\":{}}}",
            submission[0], submission[1], submission[2], submission[3], submission[4] as u32
        )
        .and_then(|_| self.file.flush())
        .map_err(|error| format!("failed to write desktop frame evidence: {error}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TickBudgetDiagnostics {
    generation: u64,
    budget_us: u64,
    sample_count: u64,
    total_us: u128,
    overruns: u64,
    recent_us: VecDeque<u64>,
}

impl TickBudgetDiagnostics {
    fn new(budget_us: u64, generation: u64) -> Self {
        Self {
            generation,
            budget_us,
            sample_count: 0,
            total_us: 0,
            overruns: 0,
            recent_us: VecDeque::with_capacity(TICK_BUDGET_SAMPLE_LIMIT),
        }
    }

    fn record(&mut self, elapsed_us: u64) {
        self.sample_count = self.sample_count.saturating_add(1);
        self.total_us = self.total_us.saturating_add(u128::from(elapsed_us));
        if elapsed_us > self.budget_us {
            self.overruns = self.overruns.saturating_add(1);
        }
        if self.recent_us.len() == TICK_BUDGET_SAMPLE_LIMIT {
            self.recent_us.pop_front();
        }
        self.recent_us.push_back(elapsed_us);
    }

    fn average_us(&self) -> u64 {
        if self.sample_count == 0 {
            return 0;
        }
        u64::try_from(self.total_us / u128::from(self.sample_count)).unwrap_or(u64::MAX)
    }

    fn p99_us(&self) -> u64 {
        let mut samples = self.recent_us.iter().copied().collect::<Vec<_>>();
        if samples.is_empty() {
            return 0;
        }
        samples.sort_unstable();
        let rank = samples.len().saturating_mul(99).div_ceil(100);
        samples[rank.saturating_sub(1)]
    }

    fn report(&self) -> String {
        format!(
            "[tick-budget] generation={} budget_us={} samples={} average_us={} p99_us={} overruns={}",
            self.generation,
            self.budget_us,
            self.sample_count,
            self.average_us(),
            self.p99_us(),
            self.overruns
        )
    }
}

fn update_tick_budget_after_swap(
    current: &mut Option<TickBudgetDiagnostics>,
    generation: &mut u64,
    candidate_budget_us: Option<u64>,
    committed: bool,
) -> Option<String> {
    if !committed {
        return None;
    }
    let completed = current.take().map(|diagnostics| diagnostics.report());
    *generation = generation.saturating_add(1);
    *current =
        candidate_budget_us.map(|budget_us| TickBudgetDiagnostics::new(budget_us, *generation));
    completed
}

#[derive(Debug, Clone, Default)]
struct PendingAotCompileMetadata {
    linked_image_path: Option<PathBuf>,
    linked_image_size_bytes: Option<u64>,
    function_symbols: Option<Vec<AotFunctionSymbol>>,
    hot_render_policy: Option<crate::compiler_backend::HotRenderRuntimePolicy>,
}

fn publish_committed_aot_hot_render_policy(
    target_mode: TargetMode,
    status: &SwapCommitStatus,
    metadata: Option<&PendingAotCompileMetadata>,
) {
    if target_mode != TargetMode::AotProd || *status != SwapCommitStatus::Success {
        return;
    }
    if let Some(policy) = metadata.and_then(|metadata| metadata.hot_render_policy.as_ref()) {
        policy.publish();
    }
}

#[derive(Debug, Clone)]
pub struct RunnerConfig {
    pub max_ticks: u32,
    pub tick_sleep_micros: u64,
    pub window: Option<WindowConfig>,
    pub inject_file_change: Option<PathBuf>,
    pub watch_directory: Option<PathBuf>,
    pub target_mode: TargetMode,
    pub fail_compile: bool,
    pub disable_on_code_swap_hook: bool,
    pub hook_failure_reason: Option<String>,
    pub swap_failure_reason: Option<String>,
    pub runtime_launch: bool,
    pub aot_probe_loadability: bool,
    pub host_set_profile: Option<String>,
    pub host_set_registry_file: Option<PathBuf>,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self {
            max_ticks: 120,
            tick_sleep_micros: 0,
            window: None,
            inject_file_change: None,
            watch_directory: None,
            target_mode: TargetMode::JitDev,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: true,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerSummary {
    pub ticks_executed: u32,
    pub compile_successes: u32,
    pub compile_failures: u32,
    pub compile_diagnostics: Vec<String>,
    pub hook_runs: u32,
    pub hook_failures: u32,
    pub hook_failure_reasons: Vec<String>,
    pub swap_commit_successes: u32,
    pub swap_commit_failures: u32,
    pub swap_failure_reasons: Vec<String>,
    pub swap_indicator_armed_count: u32,
    pub swap_flash_peak_ticks: u32,
    pub swap_flash_ticks_remaining: u32,
    pub last_compile_duration_ms: Option<u64>,
    pub last_commit_duration_ms: Option<u64>,
    pub window: Option<WindowConfig>,
    pub last_swap_status: Option<SwapCommitStatus>,
    pub has_in_flight_work: bool,
    pub events: Vec<RunnerEvent>,
    pub runtime_launches: u32,
    pub runtime_launch_failures: u32,
    pub runtime_launch_failure_reasons: Vec<String>,
    pub aot_linked_image_activations: u32,
    pub active_aot_linked_image_path: Option<PathBuf>,
    pub active_aot_linked_image_size_bytes: Option<u64>,
    pub active_aot_linked_image_generation: Option<u64>,
    pub retired_aot_linked_images: u32,
}

const STASIS_HOST_SET_PROFILE_ENV: &str = "STASIS_HOST_SET_PROFILE";
const STASIS_HOST_SET_REGISTRY_FILE_ENV: &str = "STASIS_HOST_SET_REGISTRY_FILE";

fn infer_host_set_profile_from_target_mode(
    target_mode: TargetMode,
) -> host_set_registry::HostSetProfile {
    match target_mode {
        TargetMode::JitDev => host_set_registry::HostSetProfile::Dev,
        TargetMode::AotProd => host_set_registry::HostSetProfile::Prod,
    }
}

fn resolve_host_set_contract(
    config: &RunnerConfig,
) -> Result<host_set_registry::HostSetContract, String> {
    let profile = if let Some(profile) = config.host_set_profile.as_deref() {
        host_set_registry::HostSetProfile::parse(profile).ok_or_else(|| {
            format!("invalid --host-set-profile '{profile}' (expected dev|test|prod)")
        })?
    } else if let Ok(profile) = std::env::var(STASIS_HOST_SET_PROFILE_ENV) {
        host_set_registry::HostSetProfile::parse(&profile).ok_or_else(|| {
            format!("invalid {STASIS_HOST_SET_PROFILE_ENV}='{profile}' (expected dev|test|prod)")
        })?
    } else {
        infer_host_set_profile_from_target_mode(config.target_mode)
    };

    let registry_file = config
        .host_set_registry_file
        .as_deref()
        .map(|path| path.to_path_buf())
        .or_else(|| {
            std::env::var_os(STASIS_HOST_SET_REGISTRY_FILE_ENV)
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        });

    host_set_registry::resolve_profile_contract(profile, registry_file.as_deref())
}

pub fn run_with_default_backend(config: RunnerConfig) -> RunnerSummary {
    let backend = move |request: CompileRequest| -> CompileResult {
        if config.fail_compile {
            CompileResult::failed(
                request.request_id,
                vec![Diagnostic {
                    severity: DiagnosticSeverity::Error,
                    code: None,
                    message: "simulated compile failure".to_string(),
                    path: request.changed_files.first().cloned(),
                    line: Some(1),
                    column: Some(1),
                }],
            )
        } else {
            let patch_set = FunctionPatchSet {
                functions: vec![FunctionPatch { fn_id: FnId(1) }],
            };
            let hook_symbol = if request.target_mode == TargetMode::JitDev {
                Some("on_code_swap".to_string())
            } else {
                None
            };
            CompileResult::success_with_host_set_metadata(
                request.request_id,
                LayoutHash([1; 32]),
                patch_set,
                request.host_set_id.clone(),
                request.host_set_hash,
                hook_symbol,
                None,
                None,
                None,
                None,
                None,
            )
        }
    };

    run_with_backend(config, backend)
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct PlayStructMetadata {
    version: i32,
    #[serde(rename = "globalName")]
    global_name: String,
    #[serde(default, rename = "csvTable")]
    csv_table: Option<CsvTableMetadata>,
    fields: Vec<PlayStructFieldMetadata>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct CsvTableMetadata {
    #[serde(rename = "rowsPath")]
    pub(crate) rows_path: String,
    #[serde(rename = "rowCountPath")]
    pub(crate) row_count_path: String,
    pub(crate) capacity: usize,
    #[serde(rename = "keyColumns")]
    pub(crate) key_columns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct PlayStructFieldMetadata {
    #[serde(rename = "jsonPath")]
    json_path: String,
    #[serde(default, rename = "csvColumn")]
    csv_column: Option<String>,
    #[serde(rename = "type")]
    type_name: String,
    #[serde(rename = "arrayCount")]
    array_count: i32,
}

#[derive(Debug, Clone)]
pub(crate) struct CsvBindingField {
    pub(crate) path: String,
    pub(crate) csv_column: Option<String>,
    pub(crate) type_name: String,
    pub(crate) array_count: usize,
}

fn csv_column_name<'a>(field: &'a CsvBindingField) -> &'a str {
    field.csv_column.as_deref().unwrap_or(&field.path)
}

fn parse_csv_records(source: &str) -> Result<Vec<Vec<String>>, String> {
    let mut records = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut chars = source.chars().peekable();
    let mut in_quotes = false;
    let mut closed_quote = false;

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                    closed_quote = true;
                }
            } else {
                field.push(ch);
            }
            continue;
        }
        if closed_quote && !matches!(ch, ',' | '\r' | '\n') {
            return Err("unexpected character after closing quote".to_string());
        }
        match ch {
            '"' if field.is_empty() && !closed_quote => in_quotes = true,
            '"' => return Err("quote must begin a CSV field".to_string()),
            ',' => {
                row.push(std::mem::take(&mut field));
                closed_quote = false;
            }
            '\n' => {
                row.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut row));
                closed_quote = false;
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                row.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut row));
                closed_quote = false;
            }
            _ => field.push(ch),
        }
    }
    if in_quotes {
        return Err("unterminated quoted CSV field".to_string());
    }
    if !field.is_empty() || !row.is_empty() || closed_quote {
        row.push(field);
        records.push(row);
    }
    Ok(records)
}

fn parse_csv_cell(value: &str, field: &CsvBindingField) -> Result<Value, String> {
    let trimmed = value.trim();
    match field.type_name.as_str() {
        "string" => Ok(Value::String(value.to_string())),
        "bool" => match trimmed.to_ascii_lowercase().as_str() {
            "true" | "1" => Ok(Value::Bool(true)),
            "false" | "0" => Ok(Value::Bool(false)),
            _ => Err(format!(
                "field {} requires true, false, 1, or 0",
                field.path
            )),
        },
        "i32" => trimmed
            .parse::<i32>()
            .map(|number| Value::Number(number.into()))
            .map_err(|error| format!("field {} requires an i32: {error}", field.path)),
        "u8" => trimmed
            .parse::<u8>()
            .map(|number| Value::Number(number.into()))
            .map_err(|error| format!("field {} requires a u8: {error}", field.path)),
        "u16" => trimmed
            .parse::<u16>()
            .map(|number| Value::Number(number.into()))
            .map_err(|error| format!("field {} requires a u16: {error}", field.path)),
        "u32" => trimmed
            .parse::<u32>()
            .map(|number| Value::Number(number.into()))
            .map_err(|error| format!("field {} requires a u32: {error}", field.path)),
        "f32" | "f64" => {
            let number = trimmed
                .parse::<f64>()
                .map_err(|error| format!("field {} requires a number: {error}", field.path))?;
            let number = serde_json::Number::from_f64(number)
                .ok_or_else(|| format!("field {} must be finite", field.path))?;
            Ok(Value::Number(number))
        }
        other => Err(format!(
            "field {} has unsupported CSV type {other}",
            field.path
        )),
    }
}

pub(crate) fn parse_flat_csv_binding(
    source: &str,
    fields: &[CsvBindingField],
) -> Result<Value, String> {
    let mut metadata_paths = BTreeSet::new();
    for field in fields {
        if field.csv_column.is_some() {
            return Err("csvColumn metadata requires csvTable".to_string());
        }
        if field.path.is_empty() || field.path.contains('.') {
            return Err(format!(
                "CSV metadata path {} must name one flat column",
                field.path
            ));
        }
        if !metadata_paths.insert(field.path.as_str()) {
            return Err(format!("duplicate CSV metadata path {}", field.path));
        }
    }
    let records = parse_csv_records(source)?;
    let Some(headers) = records.first() else {
        return Err("CSV data requires a header row".to_string());
    };
    if records.len() == 1 {
        return Err("CSV data requires at least one data row".to_string());
    }
    let mut header_indices = BTreeMap::new();
    for (index, header) in headers.iter().enumerate() {
        let header = if index == 0 {
            header.strip_prefix('\u{feff}').unwrap_or(header)
        } else {
            header
        };
        if header.is_empty() {
            return Err("CSV headers must not be empty".to_string());
        }
        if header.contains('.') {
            return Err(format!(
                "CSV header {header} cannot contain nested path separators"
            ));
        }
        if !metadata_paths.contains(header) {
            return Err(format!(
                "CSV column {header} does not exist in target metadata"
            ));
        }
        if header_indices.insert(header.to_string(), index).is_some() {
            return Err(format!("duplicate CSV header {header}"));
        }
    }
    for (row_index, row) in records.iter().enumerate().skip(1) {
        if row.len() != headers.len() {
            return Err(format!(
                "CSV row {} has {} columns; expected {}",
                row_index + 1,
                row.len(),
                headers.len()
            ));
        }
    }

    let data_rows = &records[1..];
    let mut object = serde_json::Map::new();
    for field in fields {
        let column = header_indices
            .get(&field.path)
            .copied()
            .ok_or_else(|| format!("CSV is missing metadata column {}", field.path))?;
        let is_array = field.type_name != "string" && field.array_count > 1;
        let value = if is_array {
            if data_rows.len() != field.array_count {
                return Err(format!(
                    "CSV column {} requires {} rows, found {}",
                    field.path,
                    field.array_count,
                    data_rows.len()
                ));
            }
            Value::Array(
                data_rows
                    .iter()
                    .map(|row| parse_csv_cell(&row[column], field))
                    .collect::<Result<Vec<_>, _>>()?,
            )
        } else {
            if data_rows.len() != 1 {
                return Err(format!(
                    "scalar CSV column {} requires exactly one data row",
                    field.path
                ));
            }
            parse_csv_cell(&data_rows[0][column], field)?
        };
        object.insert(field.path.clone(), value);
    }
    Ok(Value::Object(object))
}

pub(crate) fn parse_csv_table_binding(
    source: &str,
    fields: &[CsvBindingField],
    table: &CsvTableMetadata,
) -> Result<Value, String> {
    if table.rows_path.is_empty()
        || table.row_count_path.is_empty()
        || table.rows_path.contains('.')
        || table.row_count_path.contains('.')
    {
        return Err("CSV table rowsPath and rowCountPath must be flat properties".to_string());
    }
    if table.capacity == 0 {
        return Err("CSV table capacity must be greater than zero".to_string());
    }
    if table.key_columns.is_empty() {
        return Err("CSV table requires at least one stable key column".to_string());
    }

    let prefix = format!("{}.", table.rows_path);
    let mut columns = BTreeMap::new();
    for field in fields {
        let suffix = field.path.strip_prefix(&prefix).ok_or_else(|| {
            format!(
                "CSV table target {} must be below rowsPath {}",
                field.path, table.rows_path
            )
        })?;
        if suffix.is_empty() {
            return Err(format!("CSV table target {} has no row field", field.path));
        }
        if suffix.contains('.') {
            return Err(format!(
                "CSV table target {} must name one flat row field",
                field.path
            ));
        }
        if field.array_count != table.capacity {
            return Err(format!(
                "CSV table target {} capacity {} does not match table capacity {}",
                field.path, field.array_count, table.capacity
            ));
        }
        let column = csv_column_name(field);
        if column.is_empty() || column.contains('.') {
            return Err(format!("CSV table column {column} must be a flat header"));
        }
        if columns.insert(column.to_string(), field).is_some() {
            return Err(format!("duplicate CSV table column {column}"));
        }
    }
    let mut key_columns = BTreeSet::new();
    for key in &table.key_columns {
        if !key_columns.insert(key) {
            return Err(format!("duplicate CSV table key column {key}"));
        }
        if !columns.contains_key(key) {
            return Err(format!("CSV table key column {key} has no target field"));
        }
    }

    let records = parse_csv_records(source)?;
    let Some(headers) = records.first() else {
        return Err("CSV table requires a header row".to_string());
    };
    let mut header_indices = BTreeMap::new();
    for (index, raw_header) in headers.iter().enumerate() {
        let header = if index == 0 {
            raw_header.strip_prefix('\u{feff}').unwrap_or(raw_header)
        } else {
            raw_header
        };
        if header.is_empty() || header.contains('.') {
            return Err(format!(
                "CSV table header {header} must be flat and non-empty"
            ));
        }
        if !columns.contains_key(header) {
            return Err(format!(
                "CSV column {header} does not exist in target metadata"
            ));
        }
        if header_indices.insert(header.to_string(), index).is_some() {
            return Err(format!("duplicate CSV header {header}"));
        }
    }
    for column in columns.keys() {
        if !header_indices.contains_key(column) {
            return Err(format!("CSV is missing metadata column {column}"));
        }
    }

    let data_rows = &records[1..];
    if data_rows.len() > table.capacity {
        return Err(format!(
            "CSV table has {} rows; capacity is {}",
            data_rows.len(),
            table.capacity
        ));
    }
    let mut stable_keys = BTreeSet::new();
    for (row_index, row) in data_rows.iter().enumerate() {
        if row.len() != headers.len() {
            return Err(format!(
                "CSV row {} has {} columns; expected {}",
                row_index + 2,
                row.len(),
                headers.len()
            ));
        }
        let mut parts = Vec::new();
        for key in &table.key_columns {
            let raw_value = &row[*header_indices.get(key).expect("key header validated")];
            if raw_value.trim().is_empty() {
                return Err(format!(
                    "CSV table key column {key} is blank on row {}",
                    row_index + 2
                ));
            }
            let field = columns.get(key).expect("key target validated");
            parts.push(parse_csv_cell(raw_value, field)?.to_string());
        }
        let stable_key = parts.join("\u{1f}");
        if !stable_keys.insert(stable_key) {
            return Err(format!("duplicate CSV table key on row {}", row_index + 2));
        }
    }

    let mut rows = serde_json::Map::new();
    for (column, field) in columns {
        let column_index = *header_indices
            .get(&column)
            .expect("column header validated");
        let mut values = data_rows
            .iter()
            .map(|row| parse_csv_cell(&row[column_index], field))
            .collect::<Result<Vec<_>, _>>()?;
        let default = match field.type_name.as_str() {
            "bool" => Value::Bool(false),
            "u8" | "u16" | "u32" | "i32" => Value::Number(0.into()),
            "f32" | "f64" => serde_json::json!(0.0),
            other => {
                return Err(format!(
                    "CSV table target {} has unsupported column type {other}",
                    field.path
                ));
            }
        };
        values.resize(table.capacity, default);
        let suffix = field
            .path
            .strip_prefix(&prefix)
            .expect("field prefix validated");
        rows.insert(suffix.to_string(), Value::Array(values));
    }
    let mut root = serde_json::Map::new();
    root.insert(table.rows_path.clone(), Value::Object(rows));
    root.insert(
        table.row_count_path.clone(),
        Value::Number((data_rows.len() as u64).into()),
    );
    Ok(Value::Object(root))
}

fn resolve_play_sidecar_path(path: &Path, launch_dir: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    launch_dir.join(path)
}

pub fn resolve_play_data_binding_paths(
    watch_file: &Path,
    launch_dir: &Path,
    data_bind_json: Option<&Path>,
    data_bind_struct_meta: Option<&Path>,
) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    match (data_bind_json, data_bind_struct_meta) {
        (Some(json_path), Some(struct_meta_path)) => {
            return Ok(vec![(
                resolve_play_sidecar_path(json_path, launch_dir),
                resolve_play_sidecar_path(struct_meta_path, launch_dir),
            )]);
        }
        (None, None) => {}
        _ => return Err("play data binding requires both json and struct-meta paths".to_string()),
    }

    fn discover_pairs(data_dir: &Path) -> Result<Vec<(PathBuf, PathBuf)>, String> {
        fn collect_data_paths(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
            for entry in fs::read_dir(dir).map_err(|error| {
                format!("failed to read data directory {}: {error}", dir.display())
            })? {
                let entry = entry.map_err(|error| {
                    format!("failed to read data directory {}: {error}", dir.display())
                })?;
                let path = entry.path();
                if path.is_dir() {
                    collect_data_paths(&path, out)?;
                } else if path.is_file()
                    && path.extension().is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("json") || ext.eq_ignore_ascii_case("csv")
                    })
                    && !path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.ends_with(".struct-meta.json"))
                {
                    out.push(path);
                }
            }
            Ok(())
        }

        if !data_dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut data_paths = Vec::new();
        collect_data_paths(data_dir, &mut data_paths)?;
        data_paths.sort();
        let mut out = Vec::new();
        let mut metadata_owners = BTreeMap::new();
        for data_path in data_paths {
            let stem = data_path
                .file_stem()
                .and_then(|value| value.to_str())
                .ok_or_else(|| format!("invalid data file name {}", data_path.display()))?;
            let meta_path = data_path.with_file_name(format!("{stem}.struct-meta.json"));
            if !meta_path.is_file() {
                return Err(format!(
                    "data file {} requires matching metadata {}",
                    data_path.display(),
                    meta_path.display()
                ));
            }
            if let Some(owner) = metadata_owners.insert(meta_path.clone(), data_path.clone()) {
                return Err(format!(
                    "data files {} and {} cannot share metadata {}",
                    owner.display(),
                    data_path.display(),
                    meta_path.display()
                ));
            }
            out.push((data_path, meta_path));
        }
        Ok(out)
    }

    let watch_file_path = resolve_play_sidecar_path(watch_file, launch_dir);
    let mut roots = vec![launch_dir.join("data")];
    let Some(file_stem) = watch_file_path.file_stem() else {
        return Ok(Vec::new());
    };
    let base_dir = watch_file_path.parent().unwrap_or(launch_dir);
    roots.push(base_dir.join(file_stem).join("data"));
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for root in roots {
        for pair in discover_pairs(&root)? {
            let key = normalize_watch_path_for_log(&pair.0);
            if seen.insert(key) {
                out.push(pair);
            }
        }
    }
    Ok(out)
}
fn json_value_by_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    if path.is_empty() {
        return Some(root);
    }

    let mut current = root;
    for segment in path.split('.') {
        current = current.get(segment)?;
    }
    Some(current)
}

fn validate_play_binding_source(root: &Value, metadata: &PlayStructMetadata) -> Result<(), String> {
    let mut paths: Vec<String> = metadata
        .fields
        .iter()
        .map(|field| field.json_path.clone())
        .collect();
    if let Some(table) = &metadata.csv_table {
        paths.push(table.row_count_path.clone());
    }
    validate_binding_source_paths(root, &paths)
}

pub(crate) fn validate_binding_source_paths(root: &Value, paths: &[String]) -> Result<(), String> {
    let mut field_paths = BTreeSet::new();
    for path in paths {
        if path.is_empty() {
            return Err("binding metadata paths must not be empty".to_string());
        }
        if !field_paths.insert(path.as_str()) {
            return Err(format!("duplicate binding metadata path {path}"));
        }
        if json_value_by_path(root, path).is_none() {
            return Err(format!("binding source is missing target property {path}"));
        }
    }

    fn walk(value: &Value, path: &str, field_paths: &BTreeSet<&str>) -> Result<(), String> {
        let Value::Object(properties) = value else {
            return Ok(());
        };
        for (name, child) in properties {
            let child_path = if path.is_empty() {
                name.clone()
            } else {
                format!("{path}.{name}")
            };
            let exact = field_paths.contains(child_path.as_str());
            let prefix = field_paths
                .iter()
                .any(|field| field.starts_with(&format!("{child_path}.")));
            if !exact && !prefix {
                return Err(format!(
                    "binding source property {child_path} does not exist in target metadata"
                ));
            }
            if prefix {
                walk(child, &child_path, field_paths)?;
            }
        }
        Ok(())
    }

    walk(root, "", &field_paths)
}

fn validate_play_binding_targets(
    metadata: &PlayStructMetadata,
    jit: &JitProcess,
) -> Result<(), String> {
    if let Some(table) = &metadata.csv_table {
        let collection_path = format!("{}.{}", metadata.global_name, table.rows_path);
        let capacity = jit
            .global_collection_capacity(&collection_path)
            .ok_or_else(|| {
                format!(
                    "binding target property {collection_path} does not exist in compiled globals"
                )
            })?;
        if usize::try_from(capacity).ok() != Some(table.capacity) {
            return Err(format!(
                "binding target collection {collection_path} has capacity {capacity}; metadata requires {}",
                table.capacity
            ));
        }
        let row_count_path = format!("{}.{}", metadata.global_name, table.row_count_path);
        let row_count_type = jit.global_scalar_type(&row_count_path).ok_or_else(|| {
            format!("binding target property {row_count_path} does not exist in compiled globals")
        })?;
        if row_count_type != "i32" {
            return Err(format!(
                "binding target property {row_count_path} has type {row_count_type}; CSV row count requires i32"
            ));
        }
        let prefix = format!("{}.", table.rows_path);
        for field in &metadata.fields {
            let suffix = field.json_path.strip_prefix(&prefix).ok_or_else(|| {
                format!(
                    "CSV table target {} must be below rowsPath {}",
                    field.json_path, table.rows_path
                )
            })?;
            let target_type = jit
                .global_collection_field_type(&collection_path, suffix)
                .ok_or_else(|| {
                    format!(
                        "binding target property {collection_path}[].{suffix} does not exist in compiled globals"
                    )
                })?;
            if target_type != field.type_name {
                return Err(format!(
                    "binding target property {collection_path}[].{suffix} has type {target_type}; metadata requires {}",
                    field.type_name
                ));
            }
        }
        return Ok(());
    }
    for field in &metadata.fields {
        let full_path = format!("{}.{}", metadata.global_name, field.json_path);
        let target_type = jit.global_binding_type(&full_path).ok_or_else(|| {
            format!("binding target property {full_path} does not exist in compiled globals")
        })?;
        if target_type != field.type_name {
            return Err(format!(
                "binding target property {full_path} has type {target_type}; metadata requires {}",
                field.type_name
            ));
        }
        let metadata_capacity =
            (field.type_name == "string" || field.array_count > 1).then_some(field.array_count);
        let target_capacity = jit.global_binding_capacity(&full_path);
        if target_capacity != metadata_capacity {
            return Err(format!(
                "binding target property {full_path} has capacity {}; metadata requires {}",
                target_capacity
                    .map(|capacity| capacity.to_string())
                    .unwrap_or_else(|| "scalar".to_string()),
                metadata_capacity
                    .map(|capacity| capacity.to_string())
                    .unwrap_or_else(|| "scalar".to_string())
            ));
        }
    }
    Ok(())
}

fn validate_unique_play_binding_targets(
    loaded: &[(PathBuf, Value, PlayStructMetadata)],
) -> Result<(), String> {
    let mut owners = BTreeMap::new();
    for (data_path, _, metadata) in loaded {
        let targets = metadata
            .fields
            .iter()
            .map(|field| &field.json_path)
            .chain(metadata.csv_table.iter().map(|table| &table.row_count_path));
        for target in targets {
            let full_path = format!("{}.{}", metadata.global_name, target);
            if let Some(previous_path) = owners.insert(full_path.clone(), data_path) {
                return Err(format!(
                    "binding target property {full_path} is mapped by both {} and {}",
                    previous_path.display(),
                    data_path.display()
                ));
            }
        }
    }
    Ok(())
}

fn play_integer_bits(value: &Value, type_name: &str) -> Option<i32> {
    match type_name {
        "i32" => value.as_i64().and_then(|number| i32::try_from(number).ok()),
        "u8" => value
            .as_u64()
            .and_then(|number| u8::try_from(number).ok())
            .map(i32::from),
        "u16" => value
            .as_u64()
            .and_then(|number| u16::try_from(number).ok())
            .map(i32::from),
        "u32" => value
            .as_u64()
            .and_then(|number| u32::try_from(number).ok())
            .map(|number| number as i32),
        _ => None,
    }
}

/// A data value's bits, or `None` when it does not fit the declared type.
fn play_value_bits(value: &Value, type_name: &str) -> Option<u64> {
    match type_name {
        "bool" => value.as_bool().map(u64::from),
        "f32" => value
            .as_f64()
            .map(|number| u64::from((number as f32).to_bits())),
        "f64" => value.as_f64().map(f64::to_bits),
        _ => play_integer_bits(value, type_name).map(|number| u64::from(number as u32)),
    }
}

fn play_array_bits(value: &Value, type_name: &str, capacity: usize) -> Vec<(usize, u64)> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .take(capacity)
        .enumerate()
        .filter_map(|(index, item)| Some((index, play_value_bits(item, type_name)?)))
        .collect()
}

fn truncate_utf8_to_capacity(value: &str, max_bytes: usize) -> (Vec<u8>, i32) {
    let mut out = Vec::new();
    let mut chars = 0i32;
    for ch in value.chars() {
        let mut encoded = [0u8; 4];
        let bytes = ch.encode_utf8(&mut encoded).as_bytes();
        if out.len() + bytes.len() > max_bytes {
            break;
        }
        out.extend_from_slice(bytes);
        chars += 1;
    }
    (out, chars)
}

/// The values one data file gives to declared globals. Development runs store
/// them; packaged builds start with them.
fn play_state_data(
    data_path: &Path,
    root: &Value,
    metadata: &PlayStructMetadata,
) -> Result<Vec<StateDataBinding>, String> {
    let source = data_path.display().to_string();
    let scalar = |path: String, type_name: &str, bits: u64| StateDataBinding {
        source: source.clone(),
        path,
        lane: None,
        type_name: type_name.to_string(),
        capacity: 0,
        values: vec![(0, bits)],
        length: None,
        char_length: None,
    };
    let mut bindings = Vec::new();

    if let Some(table) = &metadata.csv_table {
        let collection_path = format!("{}.{}", metadata.global_name, table.rows_path);
        let prefix = format!("{}.", table.rows_path);
        let capacity = i32::try_from(table.capacity)
            .map_err(|_| "CSV table capacity exceeds i32".to_string())?;
        let row_count = json_value_by_path(root, &table.row_count_path)
            .and_then(Value::as_u64)
            .and_then(|value| i32::try_from(value).ok())
            .ok_or_else(|| "CSV table row_count is invalid".to_string())?;
        for field in &metadata.fields {
            let lane = field.json_path.strip_prefix(&prefix).ok_or_else(|| {
                format!(
                    "CSV table target {} must be below rowsPath {}",
                    field.json_path, table.rows_path
                )
            })?;
            let value = json_value_by_path(root, &field.json_path)
                .ok_or_else(|| format!("CSV table is missing target {}", field.json_path))?;
            bindings.push(StateDataBinding {
                source: source.clone(),
                path: collection_path.clone(),
                lane: Some(lane.to_string()),
                type_name: field.type_name.clone(),
                capacity,
                values: play_array_bits(value, &field.type_name, table.capacity),
                length: Some(row_count),
                char_length: None,
            });
        }
        bindings.push(scalar(
            format!("{}.{}", metadata.global_name, table.row_count_path),
            "i32",
            row_count as u64,
        ));
        return Ok(bindings);
    }

    for field in &metadata.fields {
        let Some(value) = json_value_by_path(root, &field.json_path) else {
            continue;
        };
        let path = format!("{}.{}", metadata.global_name, field.json_path);
        let capacity = usize::try_from(field.array_count).unwrap_or(0);
        if field.type_name == "string" {
            let Some(text) = value.as_str().filter(|_| capacity > 0) else {
                continue;
            };
            let (mut bytes, char_count) = truncate_utf8_to_capacity(text, capacity - 1);
            let length = bytes.len() as i32;
            // The rest of the buffer is cleared.
            bytes.resize(capacity, 0);
            bindings.push(StateDataBinding {
                source: source.clone(),
                path,
                lane: Some(String::new()),
                type_name: field.type_name.clone(),
                capacity: field.array_count,
                values: bytes.into_iter().map(u64::from).enumerate().collect(),
                length: Some(length),
                char_length: Some(char_count),
            });
        } else if capacity > 1 {
            let Some(items) = value.as_array() else {
                continue;
            };
            bindings.push(StateDataBinding {
                source: source.clone(),
                path,
                lane: Some(String::new()),
                type_name: field.type_name.clone(),
                capacity: field.array_count,
                values: play_array_bits(value, &field.type_name, capacity),
                length: Some(capacity.min(items.len()) as i32),
                char_length: None,
            });
        } else if let Some(bits) = play_value_bits(value, &field.type_name) {
            bindings.push(scalar(path, &field.type_name, bits));
        }
    }
    Ok(bindings)
}

/// Stores data values into the running program.
fn store_play_state_data(binding: &StateDataBinding) {
    let path = stasis_dynload::StateName::of(&binding.path);
    let Some(lane) = binding.lane.as_deref() else {
        for (_, bits) in &binding.values {
            match binding.type_name.as_str() {
                "f32" => {
                    stasis_dynload::stasis_jit_global_f32_store(path, f32::from_bits(*bits as u32))
                }
                "f64" => stasis_dynload::stasis_jit_global_f64_store(path, f64::from_bits(*bits)),
                _ => stasis_dynload::stasis_jit_global_i32_store(path, *bits as i32),
            }
        }
        return;
    };
    let lane = if lane.is_empty() {
        stasis_dynload::StateName::NONE
    } else {
        stasis_dynload::StateName::of(lane)
    };
    for (index, bits) in &binding.values {
        let index = *index as i32;
        match binding.type_name.as_str() {
            "f32" => stasis_dynload::stasis_jit_global_f32_array_store(
                path,
                lane,
                index,
                f32::from_bits(*bits as u32),
            ),
            "f64" => stasis_dynload::stasis_jit_global_f64_array_store(
                path,
                lane,
                index,
                f64::from_bits(*bits),
            ),
            _ => stasis_dynload::stasis_jit_global_i32_array_store(path, lane, index, *bits as i32),
        }
    }
    let cells = [
        ("length", binding.length),
        ("max_length", Some(binding.capacity)),
        ("char_length", binding.char_length),
    ];
    for (cell, value) in cells {
        if let Some(value) = value {
            stasis_dynload::stasis_jit_global_i32_store(
                stasis_dynload::StateName::of(&format!("{}.{cell}", binding.path)),
                value,
            );
        }
    }
}

/// Rejects text naming an image or data file by its place on this computer.
fn validate_packaged_text(data_path: &Path, value: &Value) -> Result<(), String> {
    match value {
        Value::Object(items) => items
            .values()
            .try_for_each(|item| validate_packaged_text(data_path, item)),
        Value::Array(items) => items
            .iter()
            .try_for_each(|item| validate_packaged_text(data_path, item)),
        Value::String(text)
            if Path::new(text).is_absolute()
                && compiler_backend::is_bundleable_asset_extension(Path::new(text)) =>
        {
            Err(format!(
                "{}: '{text}' is a file path on this computer, which a packaged game cannot use; name the file relative to the project",
                data_path.display()
            ))
        }
        _ => Ok(()),
    }
}

/// The values a packaged game starts with, from the same data files a
/// development run loads.
pub fn load_packaged_state_data(
    project_dir: &Path,
    entry_file: Option<&Path>,
) -> Result<Vec<StateDataBinding>, String> {
    let entry_file = entry_file.unwrap_or_else(|| Path::new("main.stasis"));
    let paths = resolve_play_data_binding_paths(entry_file, project_dir, None, None)?;
    let mut bindings = Vec::new();
    for (data_path, root, metadata) in load_play_data(&paths)? {
        validate_packaged_text(&data_path, &root)?;
        bindings.extend(play_state_data(&data_path, &root, &metadata)?);
    }
    Ok(bindings)
}

pub fn load_and_apply_play_data_bindings(
    paths: &[(PathBuf, PathBuf)],
    jit: Option<&JitProcess>,
) -> Result<(), String> {
    load_and_apply_play_data_bindings_with_scope(paths, jit, false)
}

pub fn load_and_apply_play_data_bindings_for_test(
    paths: &[(PathBuf, PathBuf)],
    jit: &JitProcess,
) -> Result<(), String> {
    load_and_apply_play_data_bindings_with_scope(paths, Some(jit), true)
}

/// Reads and checks a set of data files.
fn load_play_data(
    paths: &[(PathBuf, PathBuf)],
) -> Result<Vec<(PathBuf, Value, PlayStructMetadata)>, String> {
    let mut loaded = Vec::new();
    for (data_path, meta_path) in paths {
        let meta_source = fs::read_to_string(meta_path).map_err(|error| {
            format!(
                "failed to read data-bind struct-meta {}: {error}",
                meta_path.display()
            )
        })?;
        let metadata: PlayStructMetadata = serde_json::from_str(&meta_source).map_err(|error| {
            format!(
                "failed to parse data-bind struct-meta {}: {error}",
                meta_path.display()
            )
        })?;
        let data_source = fs::read_to_string(data_path).map_err(|error| {
            format!("failed to read data file {}: {error}", data_path.display())
        })?;
        let is_csv = data_path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("csv"));
        let data_root = if is_csv {
            let fields: Vec<CsvBindingField> = metadata
                .fields
                .iter()
                .map(|field| CsvBindingField {
                    path: field.json_path.clone(),
                    csv_column: field.csv_column.clone(),
                    type_name: field.type_name.clone(),
                    array_count: usize::try_from(field.array_count.max(0)).unwrap_or(0),
                })
                .collect();
            let parsed = if let Some(table) = &metadata.csv_table {
                parse_csv_table_binding(&data_source, &fields, table)
            } else {
                parse_flat_csv_binding(&data_source, &fields)
            };
            parsed.map_err(|error| {
                format!("failed to parse data CSV {}: {error}", data_path.display())
            })?
        } else {
            if metadata.csv_table.is_some() {
                return Err(format!(
                    "csvTable metadata requires a CSV data file: {}",
                    data_path.display()
                ));
            }
            serde_json::from_str(&data_source).map_err(|error| {
                format!("failed to parse data JSON {}: {error}", data_path.display())
            })?
        };
        loaded.push((data_path.clone(), data_root, metadata));
    }
    for (_, _, metadata) in &loaded {
        if metadata.version != 1 {
            return Err(format!(
                "unsupported struct-meta version {}; expected 1",
                metadata.version
            ));
        }
    }
    validate_unique_play_binding_targets(&loaded)?;
    for (_, data_root, metadata) in &loaded {
        validate_play_binding_source(data_root, metadata)?;
    }
    Ok(loaded)
}

fn load_and_apply_play_data_bindings_with_scope(
    paths: &[(PathBuf, PathBuf)],
    jit: Option<&JitProcess>,
    skip_missing_global_roots: bool,
) -> Result<(), String> {
    let loaded = load_play_data(paths)?;
    for (_, _, metadata) in &loaded {
        if let Some(jit) = jit {
            if skip_missing_global_roots && !jit.has_global_path(&metadata.global_name) {
                continue;
            }
            validate_play_binding_targets(metadata, jit)?;
        }
    }
    let mut bindings = Vec::new();
    for (data_path, json_root, metadata) in loaded {
        if skip_missing_global_roots
            && jit.is_some_and(|jit| !jit.has_global_path(&metadata.global_name))
        {
            continue;
        }
        bindings.extend(play_state_data(&data_path, &json_root, &metadata)?);
    }
    bindings.iter().for_each(store_play_state_data);
    Ok(())
}

fn resolve_play_watch_dir(watch_file: &Path, watch_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = watch_dir {
        if !dir.as_os_str().is_empty() {
            return dir.to_path_buf();
        }
    }

    if let Some(parent) = watch_file.parent() {
        if !parent.as_os_str().is_empty() {
            return parent.to_path_buf();
        }
    }

    // `Path::parent()` can yield an empty path for basename-only inputs (e.g. "game.stasis").
    // Treat that case as "current directory" so we never attempt set_current_dir("").
    PathBuf::from(".")
}

/// Project-relative staging root for prepared play assets. Interactive play
/// shares one root; each `record` process stages privately so captures can run
/// beside play, packaging, or other records without clearing their assets.
pub fn play_asset_staging_dir(capture: bool) -> PathBuf {
    if capture {
        PathBuf::from(".stasis_cache/record-assets").join(std::process::id().to_string())
    } else {
        PathBuf::from(".stasis_cache/play-assets")
    }
}

#[cfg(test)]
fn prepare_play_asset_working_dir(watch_dir: &Path) -> Result<PathBuf, String> {
    prepare_play_asset_working_dir_in(watch_dir, &play_asset_staging_dir(false))
}

fn prepare_play_asset_working_dir_in(
    watch_dir: &Path,
    staging_dir: &Path,
) -> Result<PathBuf, String> {
    let Some(project_root) = watch_dir
        .ancestors()
        .find(|ancestor| ancestor.join(DEFAULT_ASSET_MANIFEST_PATH).is_file())
    else {
        return Ok(watch_dir.to_path_buf());
    };
    let relative_watch_dir = watch_dir.strip_prefix(project_root).map_err(|error| {
        format!(
            "failed to map play directory {} into asset project {}: {error}",
            watch_dir.display(),
            project_root.display()
        )
    })?;
    let prepared_root = project_root.join(staging_dir);
    if prepared_root.exists() {
        fs::remove_dir_all(&prepared_root).map_err(|error| {
            format!(
                "failed to clear prepared play assets {}: {error}",
                prepared_root.display()
            )
        })?;
    }
    let resolved = load_project_asset_manifest(project_root, AssetLimits::default())
        .map_err(|error| format!("failed to resolve play assets: {error}"))?;
    prepare_asset_bundle(
        &resolved,
        &prepared_root,
        project_root.join(".stasis_cache/assets"),
    )
    .map_err(|error| format!("failed to prepare play assets: {error}"))?;
    let prepared_watch_dir = prepared_root.join(relative_watch_dir);
    fs::create_dir_all(&prepared_watch_dir).map_err(|error| {
        format!(
            "failed to create prepared play directory {}: {error}",
            prepared_watch_dir.display()
        )
    })?;
    Ok(prepared_watch_dir)
}

fn prepared_play_asset_root(
    project_root: &Path,
    asset_working_dir: &Path,
    staging_dir: &Path,
) -> Option<PathBuf> {
    let prepared_root = project_root.join(staging_dir);
    asset_working_dir
        .starts_with(&prepared_root)
        .then_some(prepared_root)
}

fn compact_replay_metadata(
    jit: &JitProcess,
    gfx: &stasis_dynload::StasisGraphicsApi,
    renderer_asset_root: &Path,
) -> Result<CompactReplayMetadata, String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("failed to resolve replay toolchain executable: {error}"))?;
    let executable_bytes = fs::read(&executable).map_err(|error| {
        format!(
            "failed to hash replay toolchain executable {}: {error}",
            executable.display()
        )
    })?;
    let runtime_bytes = fs::read(gfx.runtime_path()).map_err(|error| {
        format!(
            "failed to hash replay graphics runtime {}: {error}",
            gfx.runtime_path().display()
        )
    })?;
    let mut runtime = Sha256::new();
    runtime.update(b"stasis.replay.runtime-artifacts.v1\0");
    runtime.update((executable_bytes.len() as u64).to_le_bytes());
    runtime.update(&executable_bytes);
    runtime.update((runtime_bytes.len() as u64).to_le_bytes());
    runtime.update(&runtime_bytes);

    let manifest_path = renderer_asset_root.join(DEFAULT_ASSET_MANIFEST_PATH);
    let asset_manifest_sha256 = if manifest_path.is_file() {
        let bytes = fs::read(&manifest_path).map_err(|error| {
            format!(
                "failed to hash effective replay asset manifest {}: {error}",
                manifest_path.display()
            )
        })?;
        Some(stasis_assets::sha256_bytes(&bytes))
    } else {
        let has_assets = jit
            .program_snapshot()
            .is_some_and(|snapshot| !snapshot.asset_references().is_empty());
        if has_assets {
            return Err(format!(
                "compact replay requires an effective asset manifest at {} for reachable assets",
                manifest_path.display()
            ));
        }
        None
    };

    Ok(CompactReplayMetadata {
        runtime_sha256: format!("{:x}", runtime.finalize()),
        asset_manifest_sha256,
        ..CompactReplayMetadata::default()
    })
}

fn refresh_play_asset_file(
    project_root: &Path,
    prepared_asset_root: Option<&Path>,
    source_path: &Path,
) -> Result<Option<PathBuf>, String> {
    let source_path = normalize_watch_path_for_compare(source_path);
    let project_root_abs = normalize_watch_path_for_compare(project_root);
    let relative = source_path.strip_prefix(&project_root_abs).map_err(|_| {
        format!(
            "asset change is outside project root: {}",
            source_path.display()
        )
    })?;
    let relative_text = relative.to_string_lossy().replace('\\', "/");
    if relative_text != "assets" && !relative_text.starts_with("assets/") {
        return Ok(None);
    }
    let runtime_path = prepared_asset_root
        .map(|root| root.join(relative))
        .unwrap_or_else(|| source_path.clone());
    if source_path.is_file() {
        if let Some(parent) = runtime_path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "failed to create staged asset directory {}: {error}",
                    parent.display()
                )
            })?;
        }
        fs::copy(&source_path, &runtime_path).map_err(|error| {
            format!(
                "failed to stage changed asset {} -> {}: {error}",
                source_path.display(),
                runtime_path.display()
            )
        })?;
    } else if runtime_path.exists() {
        fs::remove_file(&runtime_path).map_err(|error| {
            format!(
                "failed to remove deleted staged asset {}: {error}",
                runtime_path.display()
            )
        })?;
    }
    Ok(Some(runtime_path))
}

fn resolve_play_asset_source_dir(watch_file: &Path, watch_dir: &Path) -> PathBuf {
    watch_file
        .parent()
        .filter(|parent| parent.starts_with(watch_dir))
        .unwrap_or(watch_dir)
        .to_path_buf()
}

const PLAY_INPUT_MAX_FRAMES: usize = 10_000;
const PLAY_INPUT_MAX_POINTERS: usize = 8;
const PLAY_INPUT_MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const HOST_I_POINTER_COUNT: usize = 7;
const HOST_I_DROPPED_POINTERS: usize = 8;
const HOST_I_POINTER_BASE: usize = 544;
const HOST_I_POINTER_STRIDE: usize = 4;
const HOST_F_POINTER_STRIDE: usize = 6;
const HOST_F_LOGICAL_W: usize = 50;
const HOST_F_LOGICAL_H: usize = 51;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlayInputScriptDocument {
    version: u32,
    frames: Vec<PlayInputFrame>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlayInputFrame {
    frame: u64,
    pointers: Vec<PlayInputPointer>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlayInputPointer {
    id: i32,
    is_down: bool,
    went_down: bool,
    went_up: bool,
    x: f32,
    y: f32,
}

#[derive(Debug)]
struct PlayInputTimeline {
    frames: Vec<PlayInputFrame>,
    next_frame: usize,
    pointers: Vec<PlayInputPointer>,
}

fn validate_play_input_script(
    document: PlayInputScriptDocument,
) -> Result<PlayInputTimeline, String> {
    if document.version != 1 {
        return Err(format!(
            "unsupported input-script version {} (expected 1)",
            document.version
        ));
    }
    if document.frames.len() > PLAY_INPUT_MAX_FRAMES {
        return Err(format!(
            "input-script has too many frames (maximum {PLAY_INPUT_MAX_FRAMES})"
        ));
    }
    let mut previous_frame = 0u64;
    for frame in &document.frames {
        if frame.frame == 0 || frame.frame > i32::MAX as u64 {
            return Err("input-script frame must be between 1 and 2147483647".to_string());
        }
        if frame.frame <= previous_frame {
            return Err("input-script frames must be strictly increasing".to_string());
        }
        previous_frame = frame.frame;
        if frame.pointers.len() > PLAY_INPUT_MAX_POINTERS {
            return Err(format!(
                "input-script frame {} has too many pointers (maximum {PLAY_INPUT_MAX_POINTERS})",
                frame.frame
            ));
        }
        let mut ids = BTreeSet::new();
        for pointer in &frame.pointers {
            if pointer.id < 0 {
                return Err(format!(
                    "input-script frame {} pointer id must be non-negative",
                    frame.frame
                ));
            }
            if !ids.insert(pointer.id) {
                return Err(format!(
                    "input-script frame {} contains duplicate pointer id {}",
                    frame.frame, pointer.id
                ));
            }
            if !pointer.x.is_finite()
                || !pointer.y.is_finite()
                || pointer.x < 0.0
                || pointer.y < 0.0
            {
                return Err(format!(
                    "input-script frame {} pointer coordinates must be finite and non-negative",
                    frame.frame
                ));
            }
            if pointer.went_down && pointer.went_up {
                return Err(format!(
                    "input-script frame {} pointer cannot go down and up together",
                    frame.frame
                ));
            }
            if pointer.went_down && !pointer.is_down {
                return Err(format!(
                    "input-script frame {} wentDown requires isDown=true",
                    frame.frame
                ));
            }
            if pointer.went_up && pointer.is_down {
                return Err(format!(
                    "input-script frame {} wentUp requires isDown=false",
                    frame.frame
                ));
            }
        }
    }
    Ok(PlayInputTimeline {
        frames: document.frames,
        next_frame: 0,
        pointers: Vec::new(),
    })
}

fn load_play_input_script(path: &Path, launch_dir: &Path) -> Result<PlayInputTimeline, String> {
    let resolved = resolve_play_sidecar_path(path, launch_dir);
    let metadata = fs::metadata(&resolved).map_err(|error| {
        format!(
            "failed to inspect input-script {}: {error}",
            resolved.display()
        )
    })?;
    validate_play_input_script_size(metadata.len())?;
    let file = fs::File::open(&resolved).map_err(|error| {
        format!(
            "failed to open input-script {}: {error}",
            resolved.display()
        )
    })?;
    let mut source = String::with_capacity(metadata.len() as usize);
    file.take(PLAY_INPUT_MAX_FILE_BYTES + 1)
        .read_to_string(&mut source)
        .map_err(|error| {
            format!(
                "failed to read input-script {}: {error}",
                resolved.display()
            )
        })?;
    validate_play_input_script_size(source.len() as u64)?;
    let document: PlayInputScriptDocument = serde_json::from_str(&source).map_err(|error| {
        format!(
            "failed to parse input-script {}: {error}",
            resolved.display()
        )
    })?;
    validate_play_input_script(document)
}

/// The last scripted frame of an input script, or `None` when it has no frames.
pub fn play_input_script_final_frame(path: &Path) -> Result<Option<u64>, String> {
    let launch_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let timeline = load_play_input_script(path, launch_dir)?;
    Ok(timeline.frames.last().map(|frame| frame.frame))
}

fn validate_play_input_script_size(byte_len: u64) -> Result<(), String> {
    if byte_len > PLAY_INPUT_MAX_FILE_BYTES {
        return Err(format!(
            "input-script is too large ({byte_len} bytes; maximum {PLAY_INPUT_MAX_FILE_BYTES})"
        ));
    }
    Ok(())
}

fn validate_play_input_script_ticks(
    max_ticks: Option<u64>,
    timeline: &PlayInputTimeline,
) -> Result<(), String> {
    if let Some(limit) = max_ticks {
        if let Some(last) = timeline
            .frames
            .last()
            .map(|frame| frame.frame)
            .filter(|last| *last > limit)
        {
            return Err(format!(
                "max_ticks {limit} must reach the final input-script frame {last}"
            ));
        }
    }
    Ok(())
}

fn apply_play_input_frame(
    timeline: &mut PlayInputTimeline,
    frame: u64,
    host_i32: &mut [i32],
    host_f32: &mut [f32],
) -> Result<(), String> {
    if host_i32.len() < HOST_I_POINTER_BASE + PLAY_INPUT_MAX_POINTERS * HOST_I_POINTER_STRIDE
        || host_f32.len() <= HOST_F_LOGICAL_H
    {
        return Err("host frame buffers are too small for input-script pointers".to_string());
    }
    let viewport_w = host_f32[HOST_F_LOGICAL_W];
    let viewport_h = host_f32[HOST_F_LOGICAL_H];
    if viewport_w <= 0.0 || viewport_h <= 0.0 {
        return Err("input-script requires positive host viewport dimensions".to_string());
    }

    let previous = timeline.pointers.clone();
    let scripted = timeline
        .frames
        .get(timeline.next_frame)
        .is_some_and(|event| event.frame == frame);
    if scripted {
        timeline.pointers = timeline.frames[timeline.next_frame].pointers.clone();
        timeline.next_frame += 1;
    } else {
        for pointer in &mut timeline.pointers {
            pointer.went_down = false;
            pointer.went_up = false;
        }
    }

    host_i32[HOST_I_POINTER_COUNT] = timeline.pointers.len() as i32;
    host_i32[HOST_I_DROPPED_POINTERS] = 0;
    for slot in 0..PLAY_INPUT_MAX_POINTERS {
        let i32_base = HOST_I_POINTER_BASE + slot * HOST_I_POINTER_STRIDE;
        let f32_base = slot * HOST_F_POINTER_STRIDE;
        for value in &mut host_i32[i32_base..i32_base + HOST_I_POINTER_STRIDE] {
            *value = 0;
        }
        for value in &mut host_f32[f32_base..f32_base + HOST_F_POINTER_STRIDE] {
            *value = 0.0;
        }
    }
    for (slot, pointer) in timeline.pointers.iter().enumerate() {
        if pointer.x > viewport_w || pointer.y > viewport_h {
            return Err(format!(
                "input-script frame {frame} pointer {} is outside the {}x{} viewport",
                pointer.id, viewport_w, viewport_h
            ));
        }
        let prior = previous.iter().find(|candidate| candidate.id == pointer.id);
        let dx = prior.map_or(0.0, |value| pointer.x - value.x);
        let dy = prior.map_or(0.0, |value| pointer.y - value.y);
        let i32_base = HOST_I_POINTER_BASE + slot * HOST_I_POINTER_STRIDE;
        let f32_base = slot * HOST_F_POINTER_STRIDE;
        host_i32[i32_base] = pointer.id;
        host_i32[i32_base + 1] = i32::from(pointer.is_down);
        host_i32[i32_base + 2] = i32::from(pointer.went_down);
        host_i32[i32_base + 3] = i32::from(pointer.went_up);
        host_f32[f32_base] = pointer.x;
        host_f32[f32_base + 1] = pointer.y;
        host_f32[f32_base + 2] = dx;
        host_f32[f32_base + 3] = dy;
        host_f32[f32_base + 4] = (pointer.x / viewport_w).clamp(0.0, 1.0);
        host_f32[f32_base + 5] = (pointer.y / viewport_h).clamp(0.0, 1.0);
    }
    Ok(())
}

fn run_guest_main_with_initial_host_requests(
    initialize_requests: impl FnOnce() -> Result<(), String>,
    run_main: impl FnOnce() -> Result<i32, String>,
    apply_requests: impl FnOnce() -> Result<(), String>,
) -> Result<i32, String> {
    initialize_requests()?;
    let result = run_main()?;
    if result == 0 {
        apply_requests()?;
    }
    Ok(result)
}

fn resolve_play_window_title(watch_file: &Path, configured_title: Option<&str>) -> String {
    configured_title
        .filter(|title| !title.is_empty())
        .map(str::to_string)
        .or_else(|| {
            watch_file
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
        })
        .unwrap_or_else(|| "stasis".to_string())
}

#[allow(clippy::too_many_arguments)]
pub fn run_play_in_process_with_window_title_and_project_configuration(
    watch_file: &Path,
    watch_dir: Option<&Path>,
    data_bind_json: Option<&Path>,
    data_bind_struct_meta: Option<&Path>,
    tick_sleep_micros: u64,
    max_ticks: Option<u64>,
    window_title: &str,
    project_configuration: ProjectCompilationConfiguration,
) -> Result<(), String> {
    run_play_in_process_inner(
        watch_file,
        watch_dir,
        data_bind_json,
        data_bind_struct_meta,
        None,
        tick_sleep_micros,
        max_ticks,
        Some(window_title),
        None,
        None,
        None,
        None,
        Some(project_configuration),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_play_in_process_with_input_script_and_window_title(
    watch_file: &Path,
    watch_dir: Option<&Path>,
    data_bind_json: Option<&Path>,
    data_bind_struct_meta: Option<&Path>,
    input_script: Option<&Path>,
    tick_sleep_micros: u64,
    max_ticks: Option<u64>,
    window_title: Option<&str>,
) -> Result<(), String> {
    run_play_in_process_with_input_script_window_title_and_profile(
        watch_file,
        watch_dir,
        data_bind_json,
        data_bind_struct_meta,
        input_script,
        tick_sleep_micros,
        max_ticks,
        window_title,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_play_in_process_with_input_script_window_title_profile_capture_and_project_configuration(
    watch_file: &Path,
    watch_dir: Option<&Path>,
    data_bind_json: Option<&Path>,
    data_bind_struct_meta: Option<&Path>,
    input_script: Option<&Path>,
    tick_sleep_micros: u64,
    max_ticks: Option<u64>,
    window_title: Option<&str>,
    profile: Option<PlayProfileConfig>,
    capture: PlayFrameCaptureConfig,
    project_configuration: ProjectCompilationConfiguration,
) -> Result<(), String> {
    run_play_in_process_inner(
        watch_file,
        watch_dir,
        data_bind_json,
        data_bind_struct_meta,
        input_script,
        tick_sleep_micros,
        max_ticks,
        window_title,
        profile,
        None,
        Some(capture),
        None,
        Some(project_configuration),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_play_in_process_with_input_script_window_title_and_profile(
    watch_file: &Path,
    watch_dir: Option<&Path>,
    data_bind_json: Option<&Path>,
    data_bind_struct_meta: Option<&Path>,
    input_script: Option<&Path>,
    tick_sleep_micros: u64,
    max_ticks: Option<u64>,
    window_title: Option<&str>,
    profile: Option<PlayProfileConfig>,
) -> Result<(), String> {
    run_play_in_process_inner(
        watch_file,
        watch_dir,
        data_bind_json,
        data_bind_struct_meta,
        input_script,
        tick_sleep_micros,
        max_ticks,
        window_title,
        profile,
        None,
        None,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_play_in_process_with_input_script_window_title_profile_and_project_configuration(
    watch_file: &Path,
    watch_dir: Option<&Path>,
    data_bind_json: Option<&Path>,
    data_bind_struct_meta: Option<&Path>,
    input_script: Option<&Path>,
    tick_sleep_micros: u64,
    max_ticks: Option<u64>,
    window_title: Option<&str>,
    profile: Option<PlayProfileConfig>,
    project_configuration: ProjectCompilationConfiguration,
) -> Result<(), String> {
    run_play_in_process_inner(
        watch_file,
        watch_dir,
        data_bind_json,
        data_bind_struct_meta,
        input_script,
        tick_sleep_micros,
        max_ticks,
        window_title,
        profile,
        None,
        None,
        None,
        Some(project_configuration),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_play_in_process_with_replay(
    watch_file: &Path,
    watch_dir: Option<&Path>,
    data_bind_json: Option<&Path>,
    data_bind_struct_meta: Option<&Path>,
    input_script: Option<&Path>,
    tick_sleep_micros: u64,
    max_ticks: Option<u64>,
    window_title: Option<&str>,
    profile: Option<PlayProfileConfig>,
    capture: Option<PlayFrameCaptureConfig>,
    replay: PlayReplayConfig,
) -> Result<(), String> {
    run_play_in_process_inner(
        watch_file,
        watch_dir,
        data_bind_json,
        data_bind_struct_meta,
        input_script,
        tick_sleep_micros,
        max_ticks,
        window_title,
        profile,
        None,
        capture,
        Some(replay),
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_play_in_process_with_replay_and_project_configuration(
    watch_file: &Path,
    watch_dir: Option<&Path>,
    data_bind_json: Option<&Path>,
    data_bind_struct_meta: Option<&Path>,
    input_script: Option<&Path>,
    tick_sleep_micros: u64,
    max_ticks: Option<u64>,
    window_title: Option<&str>,
    profile: Option<PlayProfileConfig>,
    capture: Option<PlayFrameCaptureConfig>,
    replay: PlayReplayConfig,
    project_configuration: ProjectCompilationConfiguration,
) -> Result<(), String> {
    run_play_in_process_inner(
        watch_file,
        watch_dir,
        data_bind_json,
        data_bind_struct_meta,
        input_script,
        tick_sleep_micros,
        max_ticks,
        window_title,
        profile,
        None,
        capture,
        Some(replay),
        Some(project_configuration),
    )
}

pub fn run_live_in_process(
    watch_file: &Path,
    watch_dir: Option<&Path>,
    tick_sleep_micros: u64,
    max_ticks: Option<u64>,
    server: stasis_runner::live::LiveSessionServer,
    config: LiveRunConfig,
) -> Result<(), String> {
    run_live_in_process_with_data(
        watch_file,
        watch_dir,
        None,
        None,
        tick_sleep_micros,
        max_ticks,
        server,
        config,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_live_in_process_with_data(
    watch_file: &Path,
    watch_dir: Option<&Path>,
    data_bind_json: Option<&Path>,
    data_bind_struct_meta: Option<&Path>,
    tick_sleep_micros: u64,
    max_ticks: Option<u64>,
    server: stasis_runner::live::LiveSessionServer,
    config: LiveRunConfig,
) -> Result<(), String> {
    run_play_in_process_inner(
        watch_file,
        watch_dir,
        data_bind_json,
        data_bind_struct_meta,
        None,
        tick_sleep_micros,
        max_ticks,
        None,
        None,
        Some((server, config)),
        None,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_live_in_process_with_data_and_project_configuration(
    watch_file: &Path,
    watch_dir: Option<&Path>,
    data_bind_json: Option<&Path>,
    data_bind_struct_meta: Option<&Path>,
    tick_sleep_micros: u64,
    max_ticks: Option<u64>,
    server: stasis_runner::live::LiveSessionServer,
    config: LiveRunConfig,
    project_configuration: ProjectCompilationConfiguration,
) -> Result<(), String> {
    run_play_in_process_inner(
        watch_file,
        watch_dir,
        data_bind_json,
        data_bind_struct_meta,
        None,
        tick_sleep_micros,
        max_ticks,
        None,
        None,
        Some((server, config)),
        None,
        None,
        Some(project_configuration),
    )
}

#[allow(clippy::too_many_arguments)]
fn run_play_in_process_inner(
    watch_file: &Path,
    watch_dir: Option<&Path>,
    data_bind_json: Option<&Path>,
    data_bind_struct_meta: Option<&Path>,
    input_script: Option<&Path>,
    tick_sleep_micros: u64,
    mut max_ticks: Option<u64>,
    window_title: Option<&str>,
    mut profile: Option<PlayProfileConfig>,
    live: Option<(stasis_runner::live::LiveSessionServer, LiveRunConfig)>,
    capture: Option<PlayFrameCaptureConfig>,
    replay: Option<PlayReplayConfig>,
    project_configuration: Option<ProjectCompilationConfiguration>,
) -> Result<(), String> {
    let watch_dir = resolve_play_watch_dir(watch_file, watch_dir);
    let launch_dir = std::env::current_dir()
        .map_err(|error| format!("failed to read current directory before play launch: {error}"))?;
    let _current_directory_guard = PlayCurrentDirectoryGuard {
        path: launch_dir.clone(),
    };
    let replay = replay.map(|mode| match mode {
        PlayReplayConfig::Record(path) => {
            PlayReplayConfig::Record(resolve_play_sidecar_path(&path, &launch_dir))
        }
        PlayReplayConfig::Replay(path) => {
            PlayReplayConfig::Replay(resolve_play_sidecar_path(&path, &launch_dir))
        }
    });
    if input_script.is_some() && matches!(replay, Some(PlayReplayConfig::Replay(_))) {
        return Err("--input-script cannot be combined with replay playback".to_string());
    }
    if live.is_some() && replay.is_some() {
        return Err("live editing cannot be combined with record/replay".to_string());
    }
    let mut replay_player = match replay.as_ref() {
        Some(PlayReplayConfig::Replay(path)) => Some(ReplayPlayer::load(path)?),
        _ => None,
    };
    if let Some(player) = replay_player.as_ref() {
        let frame_count = player.frame_count();
        if max_ticks.is_some_and(|ticks| ticks != frame_count) {
            return Err(format!(
                "replay contains {frame_count} ticks; requested tick count must match"
            ));
        }
        max_ticks = Some(frame_count);
    }
    if let Some(output_path) = profile
        .as_mut()
        .and_then(|profile| profile.output_path.as_mut())
    {
        if output_path.is_relative() {
            *output_path = launch_dir.join(&*output_path);
        }
    }
    let data_binding_paths = resolve_play_data_binding_paths(
        watch_file,
        &launch_dir,
        data_bind_json,
        data_bind_struct_meta,
    )?;
    let mut input_timeline = input_script
        .map(|path| load_play_input_script(path, &launch_dir))
        .transpose()?;
    if let Some(timeline) = input_timeline.as_ref() {
        validate_play_input_script_ticks(max_ticks, timeline)?;
    }

    // Watch the requested project scope, but resolve source-relative assets from the entry
    // module's directory. These differ for root-scoped QA runs whose entry lives under tests/.
    let watch_dir_abs = watch_dir
        .canonicalize()
        .unwrap_or_else(|_| watch_dir.clone());

    let mut watcher = WatchService::start(&watch_dir).map_err(|error| {
        format!(
            "failed to start watch service for {}: {error}",
            watch_dir.display()
        )
    })?;
    let mut data_watchers = Vec::new();
    let mut watched_data_dirs = BTreeSet::new();
    for (json_path, _) in &data_binding_paths {
        let Some(parent) = json_path.parent() else {
            continue;
        };
        let parent_abs = parent
            .canonicalize()
            .unwrap_or_else(|_| parent.to_path_buf());
        if parent_abs.starts_with(&watch_dir_abs) {
            continue;
        }
        let key = normalize_watch_path_for_log(&parent_abs);
        if watched_data_dirs.insert(key) {
            data_watchers.push(WatchService::start(&parent_abs).map_err(|error| {
                format!(
                    "failed to watch data directory {}: {error}",
                    parent_abs.display()
                )
            })?);
        }
    }

    let root_path = watch_file
        .canonicalize()
        .unwrap_or_else(|_| watch_file.to_path_buf());
    let root_path_str = root_path.to_string_lossy().to_string();
    let repository_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let canonical_repository = repository_root
        .canonicalize()
        .unwrap_or_else(|_| repository_root.clone());
    let project_root = if let Some((_, config)) = live.as_ref() {
        resolve_live_play_project_root(&root_path, &config.project_root)?
    } else {
        resolve_play_project_root(&root_path, &watch_dir_abs, &canonical_repository)?
    };

    let asset_source_dir = resolve_play_asset_source_dir(&root_path, &watch_dir_abs);
    let asset_staging_dir = play_asset_staging_dir(capture.is_some());
    let asset_working_dir =
        prepare_play_asset_working_dir_in(&asset_source_dir, &asset_staging_dir)?;
    let prepared_asset_root =
        prepared_play_asset_root(&project_root, &asset_working_dir, &asset_staging_dir);
    std::env::set_current_dir(&asset_working_dir).map_err(|error| {
        format!(
            "failed to set current directory to {}: {error}",
            asset_working_dir.display()
        )
    })?;

    let mut watch_dependency_paths =
        Some(collect_watch_dependency_paths(&project_root, &root_path)?);

    // Allocate and register all global buffers used by HostFrame / gfx_cmd + window requests.
    let mut host_i32: Vec<i32> = vec![0; 768];
    let mut host_f32: Vec<f32> = vec![0.0; 64];
    let mut gfx_cmd_i32: Vec<i32> = vec![0; stasis_dynload::STASIS_RENDER_I32_COUNT];
    let mut gfx_cmd_f32: Vec<f32> = vec![0.0; stasis_dynload::STASIS_RENDER_F32_COUNT];
    let mut gfx_cmd_u8: Vec<u8> = vec![0; 65536];

    let mut host_req_seq: i32 = 0;
    let mut host_req_flags: i32 = 0;
    let mut host_req_window_w_px: i32 = 0;
    let mut host_req_window_h_px: i32 = 0;

    stasis_dynload::register_global_i32_array(
        stasis_dynload::StateName::of("host_i32"),
        stasis_dynload::StateName::NONE,
        host_i32.as_mut_ptr(),
        host_i32.len(),
    );
    stasis_dynload::register_global_f32_array(
        stasis_dynload::StateName::of("host_f32"),
        stasis_dynload::StateName::NONE,
        host_f32.as_mut_ptr(),
        host_f32.len(),
    );
    stasis_dynload::register_global_i32_array(
        stasis_dynload::StateName::of("gfx_cmd_i32"),
        stasis_dynload::StateName::NONE,
        gfx_cmd_i32.as_mut_ptr(),
        gfx_cmd_i32.len(),
    );
    stasis_dynload::register_global_f32_array(
        stasis_dynload::StateName::of("gfx_cmd_f32"),
        stasis_dynload::StateName::NONE,
        gfx_cmd_f32.as_mut_ptr(),
        gfx_cmd_f32.len(),
    );
    stasis_dynload::register_global_u8_array(
        stasis_dynload::StateName::of("gfx_cmd_u8"),
        stasis_dynload::StateName::NONE,
        gfx_cmd_u8.as_mut_ptr(),
        gfx_cmd_u8.len(),
    );

    stasis_dynload::register_global_i32_ptr(
        stasis_dynload::StateName::of("host_req_seq"),
        &mut host_req_seq,
    );
    stasis_dynload::register_global_i32_ptr(
        stasis_dynload::StateName::of("host_req_flags"),
        &mut host_req_flags,
    );
    stasis_dynload::register_global_i32_ptr(
        stasis_dynload::StateName::of("host_req_window_w_px"),
        &mut host_req_window_w_px,
    );
    stasis_dynload::register_global_i32_ptr(
        stasis_dynload::StateName::of("host_req_window_h_px"),
        &mut host_req_window_h_px,
    );

    let _capture_environment = capture
        .as_ref()
        .map(PlayCaptureEnvironment::install)
        .transpose()?;
    let gfx = stasis_dynload::StasisGraphicsApi::load_default()?;
    if let Some(configuration) = project_configuration.as_ref() {
        gfx.set_sprite_atlas_page_size(configuration.sprite_atlas_page_size)?;
        if configuration.shrink_unused_sprites {
            gfx.enable_shrink_unused_sprites()?;
        }
        if configuration.async_sprite_growth {
            gfx.enable_async_sprite_growth()?;
        }
    }
    if let Some(capture) = capture.as_ref() {
        gfx.set_recording_config(capture.width, capture.height, capture.fps)?;
    }
    let _recording_audio_teardown = capture
        .as_ref()
        .filter(|capture| capture.audio_output.is_some() || capture.audio_device_profile.is_some())
        .map(|_| {
            gfx.set_recording_audio_config(true)?;
            Ok::<_, String>(RecordingAudioTeardown { gfx: &gfx })
        })
        .transpose()?;
    let mut recording_audio = capture
        .as_ref()
        .and_then(|capture| capture.audio_output.as_deref())
        .map(RecordingAudioSink::create)
        .transpose()?;
    let profiled_audio_target = capture
        .as_ref()
        .filter(|capture| capture.audio_device_profile.is_some() && capture.audio_output.is_some())
        .map(|capture| recording_audio_target_samples(capture.frame_count, capture.fps))
        .transpose()?;
    let mut audio_device_simulation = match capture
        .as_ref()
        .and_then(|capture| capture.audio_device_profile.clone())
    {
        Some(profile) => {
            if let Some(frame_limit) = profiled_audio_target {
                let sink = recording_audio
                    .take()
                    .ok_or_else(|| "profiled WAV sink was not initialized".to_string())?;
                Some(RecordingAudioDeviceSimulation::new_with_audio_output(
                    &gfx,
                    profile,
                    sink,
                    frame_limit,
                )?)
            } else {
                Some(RecordingAudioDeviceSimulation::new(&gfx, profile)?)
            }
        }
        None => None,
    };
    let renderer_asset_root = prepared_asset_root
        .as_deref()
        .unwrap_or(&project_root)
        .to_path_buf();
    gfx.set_asset_root(&renderer_asset_root)?;
    let mut frame_evidence = DesktopFrameEvidence::from_env()?;
    let configured_title = window_title.or_else(|| {
        live.as_ref()
            .and_then(|(_, config)| config.window_title.as_deref())
    });
    let title = resolve_play_window_title(watch_file, configured_title);
    // Create a small default window up-front so runtime calls (fonts/sprites) succeed during guest main().
    // Guest `init_window(...)` requests will be applied immediately after main returns.
    let host_window_initialized = gfx.init_window(800, 600, &title)?;
    let (toast_font_file, toast_font_handle) = match EmbeddedToastFont::stage(&renderer_asset_root)
        .and_then(|font| {
            gfx.load_font(font.runtime_path(), 16)
                .map(|handle| (font, handle))
        }) {
        Ok((font, handle)) => (Some(font), Some(handle)),
        Err(error) => {
            println!("[toast] disabled: {error}");
            (None, None)
        }
    };
    let _toast_font_file = toast_font_file;
    let mut play_error_toasts = PlayErrorToasts::new(toast_font_handle);

    let mut jit = JitProcess::new();
    if let Some(configuration) = project_configuration.as_ref() {
        jit.set_project_configuration(configuration.configuration.clone());
        if !configuration.generated_source.is_empty() {
            jit.upsert_file(
                configuration.generated_path.clone(),
                configuration.generated_source.clone(),
            );
        }
    }
    if let Some(profile) = profile.as_ref() {
        let mut profile_functions = profile.functions.clone();
        for root in ["tick", "render"] {
            if !profile_functions.iter().any(|name| name == root) {
                profile_functions.push(root.to_string());
            }
        }
        jit.set_profile_functions(profile_functions)?;
    }
    if capture.is_some() {
        jit.set_extern_profile(JitExternProfile::DeterministicOfflineWebNetwork)?;
    }
    jit.set_project_root(project_root.to_string_lossy())?;
    if let Some(function) = capture
        .as_ref()
        .and_then(|capture| capture.before_tick_function.as_deref())
    {
        jit.set_required_emit_roots(&[function.to_string()]);
    }
    let root_source = fs::read_to_string(&root_path)
        .map_err(|error| format!("failed to read {}: {error}", root_path.display()))?;
    jit.upsert_file(root_path_str.clone(), root_source);
    let _ = jit
        .compile()
        .map_err(|error| format!("initial JIT compile failed: {error:?}"))?;
    publish_jit_hot_render_policy(&jit)?;
    if let Some(function) = capture
        .as_ref()
        .and_then(|capture| capture.before_tick_function.as_deref())
    {
        jit.validate_i32_onearg_by_name(function)
            .map_err(|error| format!("before-tick hook '{function}' validation failed: {error}"))?;
    }
    let mut watch_asset_paths = collect_watch_asset_paths(&project_root, jit.program_snapshot());
    let mut tick_budget_generation = 0u64;
    let mut tick_budget = jit
        .tick_budget_us()?
        .map(|budget| TickBudgetDiagnostics::new(budget, tick_budget_generation));
    load_and_apply_play_data_bindings(&data_binding_paths, Some(&jit))?;
    let package = jit
        .build_engine_package(&EngineEntrypoints::runtime_default())
        .map_err(|error| format!("failed to build engine package: {error}"))?;
    let uses_compact_replay = matches!(replay, Some(PlayReplayConfig::Record(_)))
        || replay_player.as_ref().is_some_and(ReplayPlayer::is_compact);
    let replay_metadata = uses_compact_replay
        .then(|| {
            validate_compact_replay_contract(&jit)?;
            compact_replay_metadata(&jit, &gfx, &renderer_asset_root)
        })
        .transpose()?;
    let default_replay_metadata = CompactReplayMetadata::default();

    // Establish the request sequence baseline before guest startup. Otherwise the
    // runtime's first apply call treats main()'s request as its baseline and drops it.
    let main_rc = run_guest_main_with_initial_host_requests(
        || gfx.host_bulk_init(&host_req_seq),
        || {
            jit.execute_i32_noarg_by_name("main")
                .map_err(format_live_main_error)
        },
        || {
            gfx.host_bulk_apply_requests(
                &host_req_seq,
                &host_req_flags,
                &host_req_window_w_px,
                &host_req_window_h_px,
            )
        },
    )?;
    if main_rc != 0 {
        return Err(format!("guest main() returned non-zero status {main_rc}"));
    }
    if let Some(player) = replay_player.as_ref() {
        player.initialize_with_metadata(
            &jit,
            host_i32.len(),
            host_f32.len(),
            replay_metadata.as_ref().unwrap_or(&default_replay_metadata),
        )?;
    }
    let mut replay_recorder = match replay.as_ref() {
        Some(PlayReplayConfig::Record(path)) => {
            let (observed_i32, observed_f32) = compact_observed_fields(&jit)?;
            Some(ReplayRecorder::start_compact(
                path.clone(),
                &jit,
                host_i32.len(),
                host_f32.len(),
                &observed_i32,
                &observed_f32,
                replay_metadata
                    .clone()
                    .ok_or_else(|| "compact replay metadata was not prepared".to_string())?,
            )?)
        }
        _ => None,
    };

    if max_ticks == Some(0) && matches!(replay, Some(PlayReplayConfig::Record(_))) {
        return Err("record/replay requires at least one completed tick".to_string());
    }
    if max_ticks == Some(0) {
        return Ok(());
    }

    let mut profile_collector = profile
        .as_ref()
        .map(|profile| PlayProfileCollector::new(profile.warmup_ticks));
    let mut profiler_guard: Option<JitProfilerGuard> = None;
    let mut metrics_request_guard: Option<ProfileMetricsToggleGuard<'_>> = None;
    if profile.is_some() {
        stasis_dynload::reset_jit_profile();
    }

    stasis_dynload::begin_jit_host_entry_session(package.host_entry_targets(1)?)?;
    let mut tick_code_ptr = stasis_dynload::jit_host_tick_trampoline_ptr() as u64;
    let mut render_code_ptr = stasis_dynload::jit_host_render_trampoline_ptr() as u64;
    let mut requested_watch_revision = 0_u64;
    let mut finished_watch_revision = 0_u64;
    let mut watch_patch_job: Option<WatchPatchJob> = None;
    let mut live = live
        .map(|(server, config)| LiveWorkspace::new(server, config, &jit))
        .transpose()?;

    let get_input_usage = |jit: &JitProcess| {
        jit.program_snapshot().map(|snapshot| {
            let usage = snapshot.host_frame_input_usage();
            (
                usage.keyboard_scancodes().collect::<Vec<_>>(),
                usage.pointer_field_masks(),
            )
        })
    };
    let mut input_usage = get_input_usage(&jit);
    let mut ticks_executed: u64 = 0;
    let mut frame_pacer = FramePacer::from_micros(tick_sleep_micros, Instant::now())?;
    if let Some(live) = live
        .as_mut()
        .filter(|live| live.supervised_host().is_some())
    {
        gfx.host_get_frame(&mut host_i32, &mut host_f32)?;
        live.update_supervised_input_viewport(
            host_f32[HOST_F_LOGICAL_W],
            host_f32[HOST_F_LOGICAL_H],
        );
    }
    if let Some(host) = live.as_ref().and_then(|live| live.supervised_host()) {
        host.publish_readiness()
            .map_err(|_| "supervised live readiness publication failed".to_string())?;
    }
    loop {
        if let Some(collector) = profile_collector.as_mut() {
            if collector.warmup_complete(ticks_executed) {
                let (mode, metrics_guard, unavailable_reason) =
                    play_profile_window_mode(&gfx, host_window_initialized);
                collector.start(mode, unavailable_reason);
                metrics_request_guard = metrics_guard;
                if mode == PlayProfileMode::Unsupported {
                    stasis_dynload::reset_jit_profile();
                } else {
                    stasis_dynload::enable_jit_profiler();
                    profiler_guard = Some(JitProfilerGuard);
                }
            }
        }
        if let Some(simulation) = audio_device_simulation.as_mut() {
            simulation.advance_to_tick(ticks_executed)?;
        }
        if capture.is_some() {
            stasis_dynload::set_recording_clock_frame(ticks_executed);
        }
        let completed_watch =
            watch_patch_job
                .as_ref()
                .and_then(|job| match job.receiver.try_recv() {
                    Ok(result) => Some(result),
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(format!(
                        "watch compile worker {} disconnected",
                        job.revision
                    ))),
                });
        // A swap hook may read input that the currently running game never reads.
        match &input_usage {
            Some((scancodes, pointers)) if live.is_none() && completed_watch.is_none() => {
                gfx.host_get_frame_for_input(&mut host_i32, &mut host_f32, scancodes, pointers)?;
            }
            _ => gfx.host_get_frame(&mut host_i32, &mut host_f32)?,
        }
        if let Some(live) = live.as_mut() {
            live.update_supervised_input_viewport(
                host_f32[HOST_F_LOGICAL_W],
                host_f32[HOST_F_LOGICAL_H],
            );
            live.process_boundary(
                ticks_executed,
                &mut jit,
                &mut tick_code_ptr,
                &mut render_code_ptr,
            );
            if live.should_quit() {
                break;
            }
        }
        if let Some(result) = completed_watch {
            let job = watch_patch_job.take().expect("completed watch job exists");
            let _ = job.worker.join();
            finished_watch_revision = job.revision;
            if job.revision < requested_watch_revision {
                println!(
                    "[watch] discarded superseded revision {} (latest {})",
                    job.revision, requested_watch_revision
                );
            } else {
                match result {
                    Err(error) => {
                        println!("[swap] revision {} rejected: {error}", job.revision);
                        play_error_toasts.enqueue_error(
                            "Live compile failed",
                            &error,
                            Instant::now(),
                        );
                    }
                    Ok(prepared) => {
                        let emitted = prepared
                            .candidate
                            .generation_metadata()
                            .map_or(0, |metadata| metadata.emitted_function_ids.len());
                        let reused = prepared
                            .candidate
                            .generation_metadata()
                            .map_or(0, |metadata| metadata.reused_function_ids.len());
                        let candidate_tick_budget = prepared.candidate.tick_budget_us();
                        let commit_started = Instant::now();
                        let commit_result = commit_play_candidate_between_ticks(
                            &mut jit,
                            prepared.candidate,
                            &prepared.package,
                        );
                        let commit_ms = commit_started.elapsed().as_millis();
                        match commit_result {
                            Err(error) => {
                                println!(
                                    "[swap] revision {} aborted (compile={}ms package={}ms commit={}ms): {error}",
                                    prepared.revision,
                                    prepared.compile_ms,
                                    prepared.package_ms,
                                    commit_ms
                                );
                                play_error_toasts.enqueue_error(
                                    "Live swap failed",
                                    &error,
                                    Instant::now(),
                                );
                            }
                            Ok(entrypoints) => {
                                debug_assert!(entrypoints.swap_receipt.is_some());
                                input_usage = get_input_usage(&jit);
                                tick_code_ptr = entrypoints.tick_code_ptr;
                                render_code_ptr = entrypoints.render_code_ptr;
                                if profiler_guard.is_some() {
                                    stasis_dynload::reset_jit_profile();
                                    if let Some(collector) = profile_collector.as_mut() {
                                        collector.reset_after_code_swap();
                                    }
                                    eprintln!(
                                        "PROFILE_RESET|reason=code_swap|revision={}",
                                        prepared.revision
                                    );
                                }
                                if let Ok(Some(candidate_tick_budget)) = candidate_tick_budget {
                                    if let Some(report) = update_tick_budget_after_swap(
                                        &mut tick_budget,
                                        &mut tick_budget_generation,
                                        Some(candidate_tick_budget),
                                        true,
                                    ) {
                                        println!("{report}");
                                    }
                                }
                                watch_dependency_paths = Some(prepared.dependency_paths);
                                watch_asset_paths = prepared.asset_paths;
                                if let Some(live) = live.as_mut() {
                                    live.refresh_after_external_edit(&jit);
                                }
                                println!(
                                    "[swap] revision {} published re_jit={} reused={} compile={}ms package={}ms commit={}ms",
                                    prepared.revision,
                                    emitted,
                                    reused,
                                    prepared.compile_ms,
                                    prepared.package_ms,
                                    commit_ms
                                );
                            }
                        }
                    }
                }
            }
        }
        if watch_patch_job.is_none() && requested_watch_revision > finished_watch_revision {
            match start_watch_patch_job(
                requested_watch_revision,
                jit.staged_candidate(),
                project_root.clone(),
                root_path.clone(),
                root_path_str.clone(),
            ) {
                Ok(job) => watch_patch_job = Some(job),
                Err(error) => {
                    finished_watch_revision = requested_watch_revision;
                    println!("[watch] failed starting background compile: {error}");
                    play_error_toasts.enqueue_error(
                        "Live compile unavailable",
                        &error,
                        Instant::now(),
                    );
                }
            }
        }
        // Drain file events and recompile at tick boundaries (all-or-nothing).
        let mut needs_recompile = false;
        let mut ignored_changes: u32 = 0;
        let mut triggered_paths: Vec<String> = Vec::new();
        let mut changed_asset_paths: BTreeMap<String, PathBuf> = BTreeMap::new();
        let mut watch_events = watcher.drain_stasis_changes();
        for data_watcher in &mut data_watchers {
            watch_events.extend(data_watcher.drain_stasis_changes());
        }
        let mut needs_data_reload = false;
        for event in watch_events {
            if live
                .as_mut()
                .is_some_and(|workspace| workspace.consumes_self_write(&event.path))
            {
                ignored_changes = ignored_changes.saturating_add(1);
                continue;
            }
            let event_path = normalize_watch_path_for_log(&event.path);
            let is_data_event = data_binding_paths.iter().any(|(json_path, meta_path)| {
                event_path == normalize_watch_path_for_log(json_path)
                    || event_path == normalize_watch_path_for_log(meta_path)
            });
            if is_data_event {
                if replay.is_some() {
                    return Err("record/replay aborted because project data changed".to_string());
                }
                needs_data_reload = true;
                continue;
            }
            if watch_asset_paths.contains(&event_path) {
                if replay.is_some() {
                    return Err("record/replay aborted because a project asset changed".to_string());
                }
                changed_asset_paths.entry(event_path).or_insert(event.path);
                continue;
            }
            let submit = should_submit_watch_event(
                &event,
                Some(&root_path),
                watch_dependency_paths.as_ref(),
            );
            if submit {
                if replay.is_some() {
                    return Err("record/replay aborted because source code changed".to_string());
                }
                needs_recompile = true;
                triggered_paths.push(normalize_watch_path_for_log(&event.path));
            } else {
                ignored_changes = ignored_changes.saturating_add(1);
            }
        }
        for (_, asset_path) in changed_asset_paths {
            match refresh_play_asset_file(
                &project_root,
                prepared_asset_root.as_deref(),
                &asset_path,
            ) {
                Ok(Some(runtime_path)) => match gfx.notify_file_changed(&runtime_path) {
                    Ok(()) => println!(
                        "[asset] refreshed {}",
                        normalize_watch_path_for_log(&asset_path)
                    ),
                    Err(error) => {
                        println!(
                            "[asset] refreshed {}, but runtime notification failed: {error}",
                            normalize_watch_path_for_log(&asset_path)
                        );
                        play_error_toasts.enqueue_error(
                            "Asset reload failed",
                            &error,
                            Instant::now(),
                        );
                    }
                },
                Ok(None) => {}
                Err(error) => {
                    println!(
                        "[asset] refresh rejected {}: {error}",
                        normalize_watch_path_for_log(&asset_path)
                    );
                    play_error_toasts.enqueue_error("Asset refresh failed", &error, Instant::now());
                }
            }
        }
        if needs_data_reload {
            match load_and_apply_play_data_bindings(&data_binding_paths, Some(&jit)) {
                Ok(()) => println!("[data] rebound {} file(s)", data_binding_paths.len()),
                Err(error) => {
                    println!("[data] reload rejected: {error}");
                    play_error_toasts.enqueue_error("Data reload failed", &error, Instant::now());
                }
            }
        }
        // Captures write their own frames beside the workspace; stay quiet.
        if ignored_changes > 0 && !needs_recompile && capture.is_none() {
            println!("[watch] ignored {ignored_changes} change(s) (not in dependency graph)");
        }
        if needs_recompile {
            let latest_watch_path = triggered_paths
                .first()
                .cloned()
                .unwrap_or_else(|| "<unknown>".to_string());
            requested_watch_revision = requested_watch_revision.saturating_add(1);
            println!(
                "[watch] queued revision {} for {}{}",
                requested_watch_revision,
                latest_watch_path,
                if watch_patch_job.is_some() {
                    " (superseding in-flight compile)"
                } else {
                    ""
                }
            );
        }

        let next_tick = ticks_executed.saturating_add(1);
        if let Some(player) = replay_player.as_mut() {
            player.apply_next(next_tick, &mut host_i32, &mut host_f32)?;
        } else {
            if host_i32.get(9).copied().unwrap_or(0) != 0 {
                break;
            }
            if let Some(timeline) = input_timeline.as_mut() {
                apply_play_input_frame(timeline, next_tick, &mut host_i32, &mut host_f32)?;
            }
            if let Some(live) = live.as_mut() {
                live.apply_input_override(&mut host_i32, &mut host_f32)?;
            }
        }
        if let Some(recorder) = replay_recorder.as_mut() {
            recorder.begin_tick(next_tick, &host_i32, &host_f32)?;
        }
        gfx.host_bulk_apply_requests(
            &host_req_seq,
            &host_req_flags,
            &host_req_window_w_px,
            &host_req_window_h_px,
        )?;

        if let Some(function) = capture
            .as_ref()
            .and_then(|capture| capture.before_tick_function.as_deref())
        {
            let frame = i32::try_from(ticks_executed)
                .map_err(|_| format!("before-tick hook '{function}' frame index overflow"))?;
            let result = jit
                .execute_i32_onearg_by_name(function, frame)
                .map_err(|error| {
                    format!(
                        "before-tick hook '{function}' failed at frame {ticks_executed}: {error}"
                    )
                })?;
            if result != 0 {
                return Err(format!(
                    "before-tick hook '{function}' returned non-zero status {result} at frame {ticks_executed}"
                ));
            }
        }

        let run_tick = live.as_ref().is_none_or(LiveWorkspace::should_run_tick);
        let profile_candidate_id = profile_collector
            .as_mut()
            .and_then(PlayProfileCollector::begin_candidate);
        let profile_mode = profile_collector
            .as_ref()
            .and_then(|collector| collector.mode);
        let mut jit_profile_frame =
            profile_candidate_id.map(stasis_dynload::JitProfileFrameGuard::enter);
        let measure_hud = gfx.host_performance_metrics_enabled()?;
        let mut tick_micros = 0;
        let mut profile_tick_us = None;
        if run_tick {
            let measure_tick =
                measure_hud || tick_budget.is_some() || profile_candidate_id.is_some();
            let tick_started = measure_tick.then(Instant::now);
            let tick_rc = if profile_candidate_id.is_some() {
                let _tick_root = stasis_dynload::JitProfileRootGuard::enter(
                    stasis_dynload::JitProfileRoot::Tick,
                );
                stasis_dynload::invoke_noarg_i32(tick_code_ptr as usize)?
            } else {
                stasis_dynload::invoke_noarg_i32(tick_code_ptr as usize)?
            };
            if let Some(tick_started) = tick_started {
                tick_micros = tick_started.elapsed().as_micros().min(u64::MAX as u128) as u64;
                if profile_candidate_id.is_some() {
                    profile_tick_us = Some(tick_micros);
                }
            }
            if let Some(budget) = tick_budget.as_mut() {
                budget.record(tick_micros);
            }
            if tick_rc != 0 {
                if replay_player.is_some() {
                    return Err(format!(
                        "replay diverged at tick {next_tick}: guest tick() exited with status {tick_rc}"
                    ));
                }
                if let Some(recorder) = replay_recorder.as_mut() {
                    recorder.discard_tick(next_tick)?;
                }
                break;
            }
        }
        let render_started = (measure_hud || profile_candidate_id.is_some()).then(Instant::now);
        let render_rc = if profile_candidate_id.is_some() {
            let _render_root =
                stasis_dynload::JitProfileRootGuard::enter(stasis_dynload::JitProfileRoot::Render);
            stasis_dynload::invoke_noarg_i32(render_code_ptr as usize)?
        } else {
            stasis_dynload::invoke_noarg_i32(render_code_ptr as usize)?
        };
        let profile_render_us = render_started
            .map(|started| started.elapsed().as_micros().min(u64::MAX as u128) as u64);
        let render_micros = profile_render_us.unwrap_or(0);
        if render_rc != 0 {
            if replay_player.is_some() {
                return Err(format!(
                    "replay diverged at tick {next_tick}: guest render() exited with status {render_rc}"
                ));
            }
            if let Some(recorder) = replay_recorder.as_mut() {
                recorder.discard_tick(next_tick)?;
            }
            break;
        }
        if let Some(recorder) = replay_recorder.as_mut() {
            recorder.finish_tick(&jit)?;
        }
        if let Some(player) = replay_player.as_mut() {
            player.verify_tick(next_tick, &jit)?;
        }

        let metrics_rearm_result = if profile_candidate_id.is_some()
            && run_tick
            && profile_mode == Some(PlayProfileMode::CorrelatedHostFrames)
        {
            Some(match metrics_request_guard.as_ref() {
                Some(guard) => guard.rearm(),
                None => Err("host metrics request guard is unavailable".to_string()),
            })
        } else {
            None
        };
        if measure_hud || profile_candidate_id.is_some() {
            gfx.host_set_performance_metrics(tick_micros, render_micros)?;
        }
        if let Some(capture) = capture.as_ref() {
            let frame = ticks_executed.saturating_add(1);
            if frame <= capture.frame_count {
                if let Some(output_dir) = capture.output_dir.as_ref() {
                    let path = output_dir.join(format!("frame-{frame:06}.png"));
                    stasis_dynload::schedule_runtime_screenshot(&path).map_err(|error| {
                        format!(
                            "recording capture stage failed for frame {frame} at {} ({}x{}): {error}",
                            path.display(),
                            capture.width,
                            capture.height
                        )
                    })?;
                }
            }
        }
        let guest_trace = frame_evidence
            .as_ref()
            .map(|_| stasis_dynload::current_render_trace(&gfx_cmd_i32, &gfx_cmd_f32, &gfx_cmd_u8));
        play_error_toasts.append_to_buffers(
            &mut gfx_cmd_i32,
            &mut gfx_cmd_f32,
            &mut gfx_cmd_u8,
            Instant::now(),
        );
        let cap_reached_before_submission = profile_collector
            .as_ref()
            .is_some_and(|collector| collector.cap_reached);
        gfx.gfx_submit_u8(&mut gfx_cmd_i32, &gfx_cmd_f32, &gfx_cmd_u8)?;
        if cap_reached_before_submission && run_tick {
            if let Some(collector) = profile_collector.as_mut() {
                collector.mark_post_cap_submission();
            }
        }
        if let Some(candidate_id) = profile_candidate_id.filter(|_| run_tick) {
            let metrics_result = match profile_mode {
                Some(PlayProfileMode::GuestTicks) => Ok(None),
                Some(PlayProfileMode::CorrelatedHostFrames) => match metrics_rearm_result {
                    Some(Ok(())) => match gfx.host_get_latest_performance_metrics_v1() {
                        Ok(Some(metrics)) => {
                            validate_published_profile_metrics(&metrics).map(|()| Some(metrics))
                        }
                        Ok(None) => {
                            Err("runtime lacks the v1 performance-metrics snapshot getter"
                                .to_string())
                        }
                        Err(error) => Err(error),
                    },
                    Some(Err(error)) => Err(error),
                    None => Err("host metrics were not re-armed before submission".to_string()),
                },
                Some(PlayProfileMode::Unsupported) | None => {
                    Err("profile collection mode is unavailable".to_string())
                }
            };
            match metrics_result {
                Ok(host_metrics) => {
                    let function_samples = jit_profile_frame
                        .take()
                        .map(|frame| {
                            frame
                                .commit()
                                .into_iter()
                                .filter(|sample| {
                                    sample.root != stasis_dynload::JitProfileRoot::Unscoped
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    if let Some(collector) = profile_collector.as_mut() {
                        collector.commit_sample(
                            candidate_id,
                            next_tick,
                            profile_tick_us,
                            profile_render_us,
                            host_metrics,
                            function_samples,
                        );
                        if collector.cap_reached {
                            drop(profiler_guard.take());
                            drop(metrics_request_guard.take());
                        }
                    }
                }
                Err(error) => {
                    if let Some(collector) = profile_collector.as_mut() {
                        collector.reject_metrics(error.clone());
                        if error.contains("enable toggle") || error.contains("guard is unavailable")
                        {
                            collector.stop_collection(error);
                            drop(profiler_guard.take());
                            drop(metrics_request_guard.take());
                        } else if error.contains("lacks the v1 performance-metrics snapshot getter")
                        {
                            collector.stop_collection(error);
                            drop(profiler_guard.take());
                            drop(metrics_request_guard.take());
                        }
                    }
                }
            }
        }
        if let (Some(capture), Some(audio)) = (capture.as_ref(), recording_audio.as_mut()) {
            if capture.audio_device_profile.is_none() {
                let frame = ticks_executed.saturating_add(1);
                let target_samples = recording_audio_target_samples(frame, capture.fps)?;
                let delta = target_samples.saturating_sub(audio.frame_count);
                let sample_count = delta
                    .checked_mul(u64::from(RECORDING_AUDIO_CHANNELS))
                    .ok_or_else(|| "recording audio stage buffer size overflow".to_string())?;
                let sample_count = usize::try_from(sample_count)
                    .map_err(|_| "recording audio stage buffer is too large".to_string())?;
                let mut samples = vec![0.0f32; sample_count];
                gfx.pull_recording_audio_f32_interleaved(&mut samples)
                    .map_err(|error| {
                        format!("recording audio mix stage failed at frame {frame}: {error}")
                    })?;
                audio.append(&samples).map_err(|error| {
                    format!("recording audio WAV stage failed at frame {frame}: {error}")
                })?;
            }
        }
        if let Some(simulation) = audio_device_simulation.as_mut() {
            let completed_ticks = ticks_executed.saturating_add(1);
            let completed_ticks = u32::try_from(completed_ticks)
                .map_err(|_| "audio profile tick count exceeds u32".to_string())?;
            simulation.finish_tick(completed_ticks)?;
        }
        if let Some(evidence) = frame_evidence.as_mut() {
            let submission = gfx.test_render_submission_state()?.ok_or_else(|| {
                format!(
                    "{DESKTOP_FRAME_EVIDENCE_ENV} requires a graphics runtime with STASIS_ENABLE_TEST_INPUT=1"
                )
            })?;
            let entry_revision = stasis_dynload::jit_host_entry_targets()
                .map(|targets| targets.revision)
                .ok_or_else(|| "desktop frame has no published JIT entry table".to_string())?;
            evidence.record(
                ticks_executed.saturating_add(1),
                entry_revision,
                guest_trace.expect("frame evidence guest trace must be captured before overlays"),
                submission,
            )?;
        }
        if let Some(frame_pacer) = frame_pacer.as_mut() {
            frame_pacer.wait();
        }
        if let Some(live) = live.as_mut() {
            if run_tick {
                ticks_executed = ticks_executed.saturating_add(1);
                live.after_tick();
            }
            live.publish_watches(ticks_executed, &jit);
        } else {
            ticks_executed = ticks_executed.saturating_add(1);
        }
        if let Some(limit) = max_ticks {
            if ticks_executed >= limit {
                break;
            }
        }
    }

    if let Some(job) = watch_patch_job.take() {
        let _ = job.worker.join();
    }
    if let Some(budget) = tick_budget {
        println!("{}", budget.report());
    }
    if let (Some(profile), Some(collector)) = (profile.as_ref(), profile_collector.as_ref()) {
        finish_play_profile(&jit, profile, collector)?;
    }
    if let (Some(capture), Some(simulation)) = (capture.as_ref(), audio_device_simulation.as_ref())
    {
        let health = simulation.health()?;
        if let Some(path) = capture.audio_health_output.as_ref() {
            let mut encoded = serde_json::to_vec_pretty(&health)
                .map_err(|error| format!("failed to encode audio health report: {error}"))?;
            encoded.push(b'\n');
            fs::write(path, encoded).map_err(|error| {
                format!(
                    "failed to write audio health report {}: {error}",
                    path.display()
                )
            })?;
        }
    }
    let profiled_audio_finished = audio_device_simulation
        .as_mut()
        .map(RecordingAudioDeviceSimulation::finish_audio_output)
        .transpose()?
        .unwrap_or(false);
    if !profiled_audio_finished {
        recording_audio
            .take()
            .map(RecordingAudioSink::finish)
            .transpose()?;
    }
    if let Some(recorder) = replay_recorder {
        let path = recorder.publish()?;
        println!("replay_recording={}", path.display());
    }

    Ok(())
}

#[derive(Clone, Debug)]
struct PlayEntrypoints {
    tick_code_ptr: u64,
    render_code_ptr: u64,
    swap_receipt: Option<DevelopmentSwapReceipt>,
}

struct PlayHostEntryPublication {
    candidate: stasis_dynload::JitHostEntryTargets,
}

fn publish_jit_hot_render_policy(jit: &JitProcess) -> Result<(), String> {
    let snapshot = jit
        .program_snapshot()
        .ok_or_else(|| "accepted JIT program is missing hot-render metadata".to_string())?;
    crate::compiler_backend::snapshot_hot_render_policy(snapshot).publish();
    Ok(())
}

struct StagedPlayHostPublication {
    previous_targets: Option<stasis_dynload::JitHostEntryTargets>,
    previous_hot_render_metadata: stasis_dynload::HotRenderRuntimeMetadata,
    candidate_hot_render_policy: crate::compiler_backend::HotRenderRuntimePolicy,
}

impl DevelopmentSwapHost for PlayHostEntryPublication {
    type Staged = StagedPlayHostPublication;

    fn stage(
        &mut self,
        candidate: &JitProcess,
        _descriptor: &DevelopmentSwapDescriptor,
    ) -> Result<Self::Staged, String> {
        stasis_dynload::validate_jit_host_entry_targets(&self.candidate)?;
        let snapshot = candidate
            .program_snapshot()
            .ok_or_else(|| "candidate is missing hot-render metadata".to_string())?;
        Ok(StagedPlayHostPublication {
            previous_targets: stasis_dynload::jit_host_entry_targets(),
            previous_hot_render_metadata: stasis_dynload::snapshot_hot_render_runtime_metadata(),
            candidate_hot_render_policy: crate::compiler_backend::snapshot_hot_render_policy(
                snapshot,
            ),
        })
    }

    fn publish(&mut self, staged: &mut Self::Staged) -> Result<(), String> {
        stasis_dynload::publish_jit_host_entry_targets(self.candidate)?;
        staged.candidate_hot_render_policy.publish();
        Ok(())
    }

    fn restore(&mut self, staged: Self::Staged) -> Result<(), String> {
        stasis_dynload::replace_hot_render_metadata_v4(
            stasis_dynload::HOT_RENDER_METADATA_VERSION,
            &staged.previous_hot_render_metadata.images,
            &staged.previous_hot_render_metadata.transitions,
            &staged.previous_hot_render_metadata.analysis,
        );
        if let Some(previous) = staged.previous_targets {
            stasis_dynload::begin_jit_host_entry_session(previous)?;
        }
        Ok(())
    }
}

fn commit_play_candidate_between_ticks(
    active: &mut JitProcess,
    candidate: JitProcess,
    package: &JitEnginePackage,
) -> Result<PlayEntrypoints, String> {
    let revision = stasis_dynload::jit_host_entry_targets()
        .map_or(1, |targets| targets.revision.saturating_add(1));
    let targets = package.host_entry_targets(revision)?;
    let mut publication = PlayHostEntryPublication { candidate: targets };
    let descriptor = DevelopmentSwapDescriptor::for_candidate(
        &candidate,
        package.on_code_swap_code_ptr.is_some(),
    );
    let swap_receipt =
        commit_development_swap(active, candidate, descriptor, &mut publication, |_| {
            package.on_code_swap_code_ptr.map_or(Ok(()), |code_ptr| {
                stasis_dynload::invoke_code_swap_hook(code_ptr as usize)
            })
        })
        .map_err(|failure| failure.error)?;
    Ok(PlayEntrypoints {
        tick_code_ptr: stasis_dynload::jit_host_tick_trampoline_ptr() as u64,
        render_code_ptr: stasis_dynload::jit_host_render_trampoline_ptr() as u64,
        swap_receipt: Some(swap_receipt),
    })
}

struct PreparedWatchPatch {
    revision: u64,
    candidate: JitProcess,
    package: JitEnginePackage,
    compile_ms: u128,
    package_ms: u128,
    dependency_paths: BTreeSet<String>,
    asset_paths: BTreeSet<String>,
}

struct WatchPatchJob {
    revision: u64,
    receiver: std::sync::mpsc::Receiver<Result<PreparedWatchPatch, String>>,
    worker: std::thread::JoinHandle<()>,
}

fn start_watch_patch_job(
    revision: u64,
    mut candidate: JitProcess,
    project_root: PathBuf,
    root_path: PathBuf,
    root_path_str: String,
) -> Result<WatchPatchJob, String> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::Builder::new()
        .name(format!("stasis-watch-compile-{revision}"))
        .spawn(move || {
            let result = (|| {
                if let Ok(next_root_source) = fs::read_to_string(&root_path) {
                    candidate.upsert_file(root_path_str.clone(), next_root_source);
                }
                let _ = candidate.refresh_imported_sources_from_disk(&root_path_str);
                let compile_started = Instant::now();
                candidate
                    .compile_staged()
                    .map_err(|error| format!("compile failed: {error:?}"))?;
                let compile_ms = compile_started.elapsed().as_millis();
                let package_started = Instant::now();
                let package = candidate
                    .build_engine_package(&EngineEntrypoints::runtime_default())
                    .map_err(|error| format!("build_engine_package failed: {error}"))?;
                let package_ms = package_started.elapsed().as_millis();
                let dependency_paths = collect_watch_dependency_paths(&project_root, &root_path)?;
                let asset_paths =
                    collect_watch_asset_paths(&project_root, candidate.program_snapshot());
                Ok(PreparedWatchPatch {
                    revision,
                    candidate,
                    package,
                    compile_ms,
                    package_ms,
                    dependency_paths,
                    asset_paths,
                })
            })();
            let _ = sender.send(result);
        })
        .map_err(|error| format!("failed starting watch compile worker: {error}"))?;
    Ok(WatchPatchJob {
        revision,
        receiver,
        worker,
    })
}

fn format_live_main_error(error: String) -> String {
    if error.contains("not i32-returning") || error.contains("not a no-argument function") {
        format!("interactive entry signature mismatch: expected `function main(): i32`; {error}")
    } else {
        format!("guest main() failed: {error}")
    }
}

pub fn run_with_real_backend(mut config: RunnerConfig) -> RunnerSummary {
    let (prepared_tx, prepared_rx) = std::sync::mpsc::sync_channel(1);
    normalize_real_backend_config_paths(&mut config);
    let explicit = config
        .watch_directory
        .as_deref()
        .or(config.inject_file_change.as_deref())
        .unwrap_or_else(|| Path::new("."));
    let mut project_root = explicit
        .canonicalize()
        .unwrap_or_else(|_| explicit.to_path_buf());
    if project_root.is_file() {
        project_root.pop();
    }
    if let Some(repository_root) = project_root.ancestors().find(|ancestor| {
        ancestor.join("Cargo.toml").is_file() && ancestor.join("docs/spec.md").is_file()
    }) {
        project_root = repository_root.to_path_buf();
    }
    let backend = IncrementalCompilerBackend::new_for_project_with_prepared_jit_swaps(
        project_root.clone(),
        prepared_tx,
    )
    .expect("runner compiler project root must be absolute");
    run_with_backend_and_prepared_swaps(config, backend, Some(prepared_rx), Some(project_root))
}

fn resolve_play_project_root(
    root_path: &Path,
    watch_dir: &Path,
    repository_root: &Path,
) -> Result<PathBuf, String> {
    if !root_path.starts_with(watch_dir) {
        return Err(format!(
            "play entry {} is outside watch directory {}",
            root_path.display(),
            watch_dir.display()
        ));
    }
    if let Some(manifest_root) = root_path
        .parent()
        .and_then(|parent| {
            parent
                .ancestors()
                .find(|ancestor| ancestor.join("stasis.json").is_file())
        })
        .map(Path::to_path_buf)
    {
        return manifest_root.canonicalize().map_err(|error| {
            format!(
                "failed to canonicalize play project root {}: {error}",
                manifest_root.display()
            )
        });
    }
    if root_path.starts_with(repository_root) {
        Ok(repository_root.to_path_buf())
    } else {
        Ok(watch_dir.to_path_buf())
    }
}

fn resolve_live_play_project_root(
    root_path: &Path,
    configured_project_root: &Path,
) -> Result<PathBuf, String> {
    let configured = configured_project_root
        .canonicalize()
        .unwrap_or_else(|_| configured_project_root.to_path_buf());
    if !root_path.starts_with(&configured) {
        return Err(format!(
            "live entry {} is outside project root {}",
            root_path.display(),
            configured.display()
        ));
    }
    Ok(configured)
}

fn normalize_real_backend_config_paths(config: &mut RunnerConfig) {
    if let Some(path) = config.inject_file_change.as_mut() {
        *path = normalize_watch_path_for_compare(path);
    }
    if let Some(path) = config.watch_directory.as_mut() {
        *path = normalize_watch_path_for_compare(path);
    }
}

fn is_stasis_source_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("stasis"))
}

fn is_test_stasis_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".test.stasis"))
}

fn contains_entry_function(path: &Path) -> bool {
    let Ok(content) = fs::read_to_string(path) else {
        return false;
    };
    content.contains("function main(")
        || content.contains("function tick(")
        || content.contains("function @inline main(")
        || content.contains("function @inline tick(")
}

fn collect_stasis_sources_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_stasis_sources_recursive(&path, out);
        } else if is_stasis_source_file(&path) {
            out.push(path);
        }
    }
}

fn normalize_watch_path_for_compare(path: &Path) -> PathBuf {
    if path.exists() {
        if let Ok(canonical) = fs::canonicalize(path) {
            return canonical;
        }
    }
    if path.is_absolute() {
        return path.to_path_buf();
    }
    match std::env::current_dir() {
        Ok(cwd) => cwd.join(path),
        Err(_) => path.to_path_buf(),
    }
}

fn normalize_watch_path_for_log(path: &Path) -> String {
    let normalized = normalize_watch_path_for_compare(path);
    let mut text = normalized.to_string_lossy().to_string();
    text = text.replace('\\', "/");
    if let Some(stripped) = text.strip_prefix("//?/") {
        text = stripped.to_string();
    }
    if let Some(stripped) = text.strip_prefix("\\\\?\\") {
        text = stripped.to_string();
    }
    text.to_ascii_lowercase()
}

fn collect_watch_dependency_paths(
    project_root: &Path,
    root_source: &Path,
) -> Result<BTreeSet<String>, String> {
    if !root_source.exists() {
        return Err(format!(
            "watch root source does not exist: {}",
            root_source.display()
        ));
    }
    let (graph, _) = stasis_compiler::frontend::module_graph::load_project_module_graph(
        project_root,
        root_source,
    )
    .map_err(|diagnostic| {
        format!(
            "{}:{}-{}: {}",
            diagnostic.path, diagnostic.start, diagnostic.end, diagnostic.message
        )
    })?;
    Ok(graph
        .modules()
        .keys()
        .map(|path| normalize_watch_path_for_log(&project_root.join(path)))
        .collect())
}

fn collect_watch_asset_paths(
    project_root: &Path,
    snapshot: Option<&stasis_compiler::backend::program_snapshot::ProgramSnapshot>,
) -> BTreeSet<String> {
    let Some(snapshot) = snapshot else {
        return BTreeSet::new();
    };
    let source_base_dirs = snapshot
        .module_graph()
        .roots()
        .iter()
        .filter_map(|root| Path::new(root).parent().map(Path::to_path_buf))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let validation = stasis_compiler::backend::assets::validate_asset_references(
        project_root,
        &source_base_dirs,
        snapshot.asset_references(),
        None,
        &BTreeSet::new(),
    );
    let mut paths = validation
        .references
        .into_iter()
        .map(|reference| normalize_watch_path_for_log(&reference.absolute_path))
        .collect::<BTreeSet<_>>();
    // Static references resolve to concrete paths above. Dynamic @asset_path calls are
    // intentionally bounded by manifest.dynamic_assets, so include that conservative set too.
    // The manifest is read opportunistically: a malformed manifest must not make source watching
    // fail, and the normal compiler/package validation will report that error separately.
    if let Ok(manifest) = load_project_asset_manifest(project_root, AssetLimits::default()) {
        for project_path in manifest.dynamic_assets {
            paths.insert(normalize_watch_path_for_log(
                &project_root.join(project_path),
            ));
        }
    }
    paths
}

fn should_submit_watch_event(
    event: &FileChangeEvent,
    root_source: Option<&Path>,
    dependency_paths: Option<&BTreeSet<String>>,
) -> bool {
    let Some(root_source) = root_source else {
        return true;
    };
    let Some(dependency_paths) = dependency_paths else {
        return true;
    };
    let normalized_event = normalize_watch_path_for_log(&event.path);
    if normalized_event == normalize_watch_path_for_log(root_source) {
        return true;
    }
    dependency_paths.contains(&normalized_event)
}

fn infer_watch_directory_entry_source(watch_directory: &Path) -> Option<PathBuf> {
    if !watch_directory.is_dir() {
        return None;
    }

    for preferred in ["main.stasis", "game.stasis", "app.stasis"] {
        let candidate = watch_directory.join(preferred);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    let mut sources: Vec<PathBuf> = Vec::new();
    collect_stasis_sources_recursive(watch_directory, &mut sources);
    sources.retain(|path| !is_test_stasis_file(path));
    if sources.is_empty() {
        return None;
    }
    if sources.len() == 1 {
        return Some(sources[0].clone());
    }

    let entry_candidates: Vec<PathBuf> = sources
        .iter()
        .filter(|path| contains_entry_function(path))
        .cloned()
        .collect();
    if !entry_candidates.is_empty() {
        return Some(entry_candidates[0].clone());
    }
    Some(sources[0].clone())
}

fn resolve_initial_source_file(config: &RunnerConfig) -> Option<PathBuf> {
    if let Some(explicit) = config.inject_file_change.as_ref() {
        return Some(explicit.clone());
    }
    let watch_directory = config.watch_directory.as_deref()?;
    infer_watch_directory_entry_source(watch_directory)
}

pub fn run_with_backend<B: CompilerBackend>(config: RunnerConfig, backend: B) -> RunnerSummary {
    run_with_backend_and_prepared_swaps(config, backend, None, None)
}

fn run_with_backend_and_prepared_swaps<B: CompilerBackend>(
    config: RunnerConfig,
    backend: B,
    prepared_jit_swap_rx: Option<std::sync::mpsc::Receiver<PreparedJitSwap>>,
    compiler_project_root: Option<PathBuf>,
) -> RunnerSummary {
    let mut watcher = config
        .watch_directory
        .as_deref()
        .and_then(|dir| WatchService::start(dir).ok());
    let initial_source_file = resolve_initial_source_file(&config);
    let watch_project_root = compiler_project_root.or_else(|| {
        config
            .watch_directory
            .as_ref()
            .filter(|path| path.is_dir())
            .cloned()
    });
    let (mut watch_dependency_paths, initial_watch_error) = match (
        watch_project_root.as_deref(),
        initial_source_file.as_deref(),
    ) {
        (Some(project_root), Some(source)) => {
            match collect_watch_dependency_paths(project_root, source) {
                Ok(paths) => (Some(paths), None),
                Err(error) => (None, Some(error)),
            }
        }
        _ => (None, None),
    };
    let window = config.window;

    let host_set_contract = match resolve_host_set_contract(&config) {
        Ok(contract) => contract,
        Err(message) => {
            return RunnerSummary {
                ticks_executed: 0,
                compile_successes: 0,
                compile_failures: 1,
                compile_diagnostics: vec![message],
                hook_runs: 0,
                hook_failures: 0,
                hook_failure_reasons: Vec::new(),
                swap_commit_successes: 0,
                swap_commit_failures: 0,
                swap_failure_reasons: Vec::new(),
                swap_indicator_armed_count: 0,
                swap_flash_peak_ticks: 0,
                swap_flash_ticks_remaining: 0,
                last_compile_duration_ms: None,
                last_commit_duration_ms: None,
                window,
                last_swap_status: None,
                has_in_flight_work: false,
                events: Vec::new(),
                runtime_launches: 0,
                runtime_launch_failures: 0,
                runtime_launch_failure_reasons: Vec::new(),
                aot_linked_image_activations: 0,
                active_aot_linked_image_path: None,
                active_aot_linked_image_size_bytes: None,
                active_aot_linked_image_generation: None,
                retired_aot_linked_images: 0,
            };
        }
    };

    let mut pipeline = DevHotSwapPipeline::with_target_mode(backend, config.target_mode);
    pipeline.set_host_set_contract(
        Some(host_set_contract.host_set_id.clone()),
        Some(host_set_contract.host_set_hash),
    );
    let mut pointer_table = FunctionPointerTable::new();
    let mut hook_runs: u32 = 0;
    let mut hook_failures: u32 = 0;
    let mut hook_failure_reasons: Vec<String> = Vec::new();
    let mut swap_commit_successes: u32 = 0;
    let mut swap_commit_failures: u32 = 0;
    let mut swap_failure_reasons: Vec<String> = Vec::new();
    let mut swap_indicator_armed_count: u32 = 0;
    let mut swap_flash_peak_ticks: u32 = 0;
    let mut swap_flash_ticks_remaining: u32 = 0;
    let mut compile_successes: u32 = 0;
    let mut compile_failures: u32 = u32::from(initial_watch_error.is_some());
    let mut compile_diagnostics: Vec<String> = initial_watch_error.into_iter().collect();
    let mut last_compile_duration_ms: Option<u64> = None;
    let mut last_commit_duration_ms: Option<u64> = None;
    let mut last_seen_compile_id: Option<RequestId> = None;
    let mut last_seen_commit_id: Option<RequestId> = None;
    let mut last_swap_status: Option<SwapCommitStatus> = None;
    let mut events: Vec<RunnerEvent> = Vec::new();
    let mut file_change_sent = false;
    let hook_failure_reason = config.hook_failure_reason.clone();
    let swap_failure_reason = config.swap_failure_reason.clone();
    let mut pending_aot_metadata: BTreeMap<RequestId, PendingAotCompileMetadata> = BTreeMap::new();
    let mut pending_jit_code_ptr_overrides: BTreeMap<RequestId, Vec<JitCodePtrOverride>> =
        BTreeMap::new();
    let requires_prepared_jit = prepared_jit_swap_rx.is_some();
    let mut pending_jit_candidates: BTreeMap<RequestId, JitProcess> = BTreeMap::new();
    let mut active_jit_candidate: Option<JitProcess> = None;
    let mut active_layout_hash: Option<LayoutHash> = None;
    let mut aot_linked_image_activations: u32 = 0;
    let mut active_aot_linked_image_path: Option<PathBuf> = None;
    let mut active_aot_linked_image_size_bytes: Option<u64> = None;
    let mut active_aot_linked_image_generation: Option<u64> = None;
    let mut retired_aot_linked_images: u32 = 0;

    let mut runtime_launcher = config
        .runtime_launch
        .then(|| initial_source_file.clone().map(RuntimeLauncher::new))
        .flatten();
    let mut runtime_launch_failures: u32 = 0;
    let mut runtime_launch_failure_reasons: Vec<String> = Vec::new();
    if config.runtime_launch && runtime_launcher.is_none() {
        runtime_launch_failures = 1;
        runtime_launch_failure_reasons.push(
            "runtime launch requested but no --watch-file source file is configured".to_string(),
        );
    }

    for tick in 0..config.max_ticks {
        if !file_change_sent {
            if let Some(path) = &initial_source_file {
                let event = FileChangeEvent::new(
                    path.clone(),
                    u64::from(tick) + 1,
                    TextSource::FileWatcher,
                    FileChangeKind::Modified,
                );
                pipeline.submit_file_change(event);
                file_change_sent = true;
            }
        }

        if let Some(watch_service) = watcher.as_mut() {
            let mut refresh_dependency_graph = false;
            for event in watch_service.drain_stasis_changes() {
                if should_submit_watch_event(
                    &event,
                    initial_source_file.as_deref(),
                    watch_dependency_paths.as_ref(),
                ) {
                    refresh_dependency_graph = true;
                    pipeline.submit_file_change(event);
                }
            }
            if refresh_dependency_graph {
                if let (Some(project_root), Some(root_source)) = (
                    watch_project_root.as_deref(),
                    initial_source_file.as_deref(),
                ) {
                    match collect_watch_dependency_paths(project_root, root_source) {
                        Ok(next_graph) => watch_dependency_paths = Some(next_graph),
                        Err(error) => {
                            compile_failures = compile_failures.saturating_add(1);
                            compile_diagnostics.push(error);
                        }
                    }
                }
            }
        }

        pipeline.pump_coordinator();
        capture_pending_aot_compile_metadata(&pipeline, &mut pending_aot_metadata);
        capture_pending_jit_compile_metadata(&pipeline, &mut pending_jit_code_ptr_overrides);
        capture_prepared_jit_swaps(prepared_jit_swap_rx.as_ref(), &mut pending_jit_candidates);
        pipeline.process_commits_at_safe_point(|request| {
            let request_id = request.request_id;
            let request_layout_hash = request.layout_hash;
            let hook_may_mutate_state = commit_request_may_execute_runtime_hook(
                &request,
                &config,
                hook_failure_reason.is_some(),
                &pending_aot_metadata,
                &pending_jit_code_ptr_overrides,
            );
            let prepared_candidate = pending_jit_candidates.remove(&request_id);
            let commit = || {
                apply_commit_request(
                    request,
                    &mut pointer_table,
                    &config,
                    &host_set_contract,
                    &mut hook_runs,
                    &mut hook_failures,
                    &mut hook_failure_reasons,
                    &mut swap_commit_successes,
                    &mut swap_commit_failures,
                    &mut swap_failure_reasons,
                    &mut events,
                    hook_failure_reason.as_ref(),
                    swap_failure_reason.as_ref(),
                    &pending_aot_metadata,
                    &pending_jit_code_ptr_overrides,
                )
            };
            let result = if config.target_mode == TargetMode::JitDev
                && (requires_prepared_jit || prepared_candidate.is_some())
            {
                apply_prepared_jit_transaction(
                    request_id,
                    prepared_candidate,
                    &mut active_jit_candidate,
                    hook_may_mutate_state,
                    commit,
                )
            } else {
                apply_runtime_state_transaction(
                    active_layout_hash,
                    request_layout_hash,
                    hook_may_mutate_state,
                    commit,
                )
            };
            let result = match result {
                Ok(result) => result,
                Err(message) => {
                    record_swap_failure(
                        &message,
                        &mut swap_commit_failures,
                        &mut swap_failure_reasons,
                    );
                    return SwapCommitResult::failed(request_id, message);
                }
            };
            if result.status == SwapCommitStatus::Success {
                active_layout_hash = Some(request_layout_hash);
            }
            result
        });

        pipeline.pump_coordinator();
        let new_commit = observe_pipeline_results(
            &pipeline,
            &mut last_seen_compile_id,
            &mut last_seen_commit_id,
            &mut compile_successes,
            &mut compile_failures,
            &mut compile_diagnostics,
            &mut last_compile_duration_ms,
            &mut last_commit_duration_ms,
            &mut last_swap_status,
            &mut events,
        );
        if let Some((request_id, status)) = new_commit {
            let aot_metadata = pending_aot_metadata.remove(&request_id);
            pending_jit_code_ptr_overrides.remove(&request_id);
            publish_committed_aot_hot_render_policy(
                config.target_mode,
                &status,
                aot_metadata.as_ref(),
            );
            if status == SwapCommitStatus::Success {
                swap_indicator_armed_count += 1;
                swap_flash_ticks_remaining = SWAP_FLASH_TICKS_MAX;
                swap_flash_peak_ticks = swap_flash_peak_ticks.max(swap_flash_ticks_remaining);
                events.push(RunnerEvent::SwapIndicatorArmed {
                    request_id: request_id.0,
                    ticks: SWAP_FLASH_TICKS_MAX,
                });
                if config.target_mode == TargetMode::AotProd {
                    if let Some(metadata) = aot_metadata {
                        if let Some(linked_path) = metadata.linked_image_path {
                            if active_aot_linked_image_path
                                .as_ref()
                                .is_some_and(|active| active != &linked_path)
                            {
                                retired_aot_linked_images += 1;
                            }
                            active_aot_linked_image_path = Some(linked_path);
                            active_aot_linked_image_size_bytes = metadata.linked_image_size_bytes;
                            active_aot_linked_image_generation = pipeline
                                .last_commit_result()
                                .and_then(|result| result.new_generation.map(|value| value.0));
                            aot_linked_image_activations += 1;
                        }
                    }
                }
                if config.runtime_launch {
                    if let Some(launcher) = runtime_launcher.as_mut() {
                        launcher.restart();
                    }
                }
            }
        } else if let Some(last_compile) = pipeline.last_compile_result() {
            if last_compile.status == CompileStatus::Failed {
                pending_aot_metadata.remove(&last_compile.request_id);
                pending_jit_code_ptr_overrides.remove(&last_compile.request_id);
            }
        }
        if swap_flash_ticks_remaining > 0 {
            swap_flash_ticks_remaining -= 1;
        }
        thread::yield_now();
        sleep_for_tick(config.tick_sleep_micros);
    }

    let drain_start = std::time::Instant::now();
    while drain_start.elapsed() < Duration::from_secs(30) {
        if !pipeline.has_in_flight_work() && pipeline.pending_commit_requests() == 0 {
            break;
        }

        pipeline.pump_coordinator();
        capture_pending_aot_compile_metadata(&pipeline, &mut pending_aot_metadata);
        capture_pending_jit_compile_metadata(&pipeline, &mut pending_jit_code_ptr_overrides);
        capture_prepared_jit_swaps(prepared_jit_swap_rx.as_ref(), &mut pending_jit_candidates);
        pipeline.process_commits_at_safe_point(|request| {
            let request_id = request.request_id;
            let request_layout_hash = request.layout_hash;
            let hook_may_mutate_state = commit_request_may_execute_runtime_hook(
                &request,
                &config,
                hook_failure_reason.is_some(),
                &pending_aot_metadata,
                &pending_jit_code_ptr_overrides,
            );
            let prepared_candidate = pending_jit_candidates.remove(&request_id);
            let commit = || {
                apply_commit_request(
                    request,
                    &mut pointer_table,
                    &config,
                    &host_set_contract,
                    &mut hook_runs,
                    &mut hook_failures,
                    &mut hook_failure_reasons,
                    &mut swap_commit_successes,
                    &mut swap_commit_failures,
                    &mut swap_failure_reasons,
                    &mut events,
                    hook_failure_reason.as_ref(),
                    swap_failure_reason.as_ref(),
                    &pending_aot_metadata,
                    &pending_jit_code_ptr_overrides,
                )
            };
            let result = if config.target_mode == TargetMode::JitDev
                && (requires_prepared_jit || prepared_candidate.is_some())
            {
                apply_prepared_jit_transaction(
                    request_id,
                    prepared_candidate,
                    &mut active_jit_candidate,
                    hook_may_mutate_state,
                    commit,
                )
            } else {
                apply_runtime_state_transaction(
                    active_layout_hash,
                    request_layout_hash,
                    hook_may_mutate_state,
                    commit,
                )
            };
            let result = match result {
                Ok(result) => result,
                Err(message) => {
                    record_swap_failure(
                        &message,
                        &mut swap_commit_failures,
                        &mut swap_failure_reasons,
                    );
                    return SwapCommitResult::failed(request_id, message);
                }
            };
            if result.status == SwapCommitStatus::Success {
                active_layout_hash = Some(request_layout_hash);
            }
            result
        });
        pipeline.pump_coordinator();
        let new_commit = observe_pipeline_results(
            &pipeline,
            &mut last_seen_compile_id,
            &mut last_seen_commit_id,
            &mut compile_successes,
            &mut compile_failures,
            &mut compile_diagnostics,
            &mut last_compile_duration_ms,
            &mut last_commit_duration_ms,
            &mut last_swap_status,
            &mut events,
        );
        if let Some((request_id, status)) = new_commit {
            let aot_metadata = pending_aot_metadata.remove(&request_id);
            pending_jit_code_ptr_overrides.remove(&request_id);
            publish_committed_aot_hot_render_policy(
                config.target_mode,
                &status,
                aot_metadata.as_ref(),
            );
            if status == SwapCommitStatus::Success {
                swap_indicator_armed_count += 1;
                swap_flash_ticks_remaining = SWAP_FLASH_TICKS_MAX;
                swap_flash_peak_ticks = swap_flash_peak_ticks.max(swap_flash_ticks_remaining);
                events.push(RunnerEvent::SwapIndicatorArmed {
                    request_id: request_id.0,
                    ticks: SWAP_FLASH_TICKS_MAX,
                });
                if config.target_mode == TargetMode::AotProd {
                    if let Some(metadata) = aot_metadata {
                        if let Some(linked_path) = metadata.linked_image_path {
                            if active_aot_linked_image_path
                                .as_ref()
                                .is_some_and(|active| active != &linked_path)
                            {
                                retired_aot_linked_images += 1;
                            }
                            active_aot_linked_image_path = Some(linked_path);
                            active_aot_linked_image_size_bytes = metadata.linked_image_size_bytes;
                            active_aot_linked_image_generation = pipeline
                                .last_commit_result()
                                .and_then(|result| result.new_generation.map(|value| value.0));
                            aot_linked_image_activations += 1;
                        }
                    }
                }
                if config.runtime_launch {
                    if let Some(launcher) = runtime_launcher.as_mut() {
                        launcher.restart();
                    }
                }
            }
        } else if let Some(last_compile) = pipeline.last_compile_result() {
            if last_compile.status == CompileStatus::Failed {
                pending_aot_metadata.remove(&last_compile.request_id);
                pending_jit_code_ptr_overrides.remove(&last_compile.request_id);
            }
        }
        thread::yield_now();
        thread::sleep(Duration::from_millis(1));
    }

    let runtime_launches = runtime_launcher
        .as_ref()
        .map(|launcher| launcher.summary().launches)
        .unwrap_or(0);
    if let Some(launcher) = runtime_launcher.as_ref() {
        runtime_launch_failures += launcher.summary().failures;
        runtime_launch_failure_reasons.extend(launcher.summary().failure_reasons.iter().cloned());
    }

    let has_in_flight_work = pipeline.has_in_flight_work();
    events.push(RunnerEvent::Summary {
        ticks_executed: config.max_ticks,
        compile_successes,
        compile_failures,
        swap_commit_successes,
        swap_commit_failures,
        swap_indicator_armed_count,
        swap_flash_peak_ticks,
        swap_flash_ticks_remaining,
        window_width: window.map(|w| w.width),
        window_height: window.map(|w| w.height),
        has_in_flight_work,
        last_compile_duration_ms,
        last_commit_duration_ms,
    });

    RunnerSummary {
        ticks_executed: config.max_ticks,
        compile_successes,
        compile_failures,
        compile_diagnostics,
        hook_runs,
        hook_failures,
        hook_failure_reasons,
        swap_commit_successes,
        swap_commit_failures,
        swap_failure_reasons,
        swap_indicator_armed_count,
        swap_flash_peak_ticks,
        swap_flash_ticks_remaining,
        last_compile_duration_ms,
        last_commit_duration_ms,
        window,
        last_swap_status,
        has_in_flight_work,
        events,
        runtime_launches,
        runtime_launch_failures,
        runtime_launch_failure_reasons,
        aot_linked_image_activations,
        active_aot_linked_image_path,
        active_aot_linked_image_size_bytes,
        active_aot_linked_image_generation,
        retired_aot_linked_images,
    }
}

fn capture_pending_aot_compile_metadata(
    pipeline: &DevHotSwapPipeline,
    pending_aot_metadata: &mut BTreeMap<RequestId, PendingAotCompileMetadata>,
) {
    let Some(result) = pipeline.last_compile_result() else {
        return;
    };
    if result.status != CompileStatus::Success {
        return;
    }
    pending_aot_metadata
        .entry(result.request_id)
        .or_insert_with(|| PendingAotCompileMetadata {
            linked_image_path: result.aot_linked_image_path.clone(),
            linked_image_size_bytes: result.aot_linked_image_size_bytes,
            function_symbols: result.aot_function_symbols.clone(),
            hot_render_policy: result.aot_linked_image_path.as_deref().and_then(|path| {
                crate::compiler_backend::load_manifest_hot_render_policy(path).ok()
            }),
        });
}

fn capture_pending_jit_compile_metadata(
    pipeline: &DevHotSwapPipeline,
    pending_jit_code_ptr_overrides: &mut BTreeMap<RequestId, Vec<JitCodePtrOverride>>,
) {
    let Some(result) = pipeline.last_compile_result() else {
        return;
    };
    if result.status != CompileStatus::Success {
        return;
    }
    let Some(overrides) = result.jit_code_ptr_overrides.clone() else {
        return;
    };
    pending_jit_code_ptr_overrides
        .entry(result.request_id)
        .or_insert(overrides);
}

fn capture_prepared_jit_swaps(
    receiver: Option<&std::sync::mpsc::Receiver<PreparedJitSwap>>,
    pending: &mut BTreeMap<RequestId, JitProcess>,
) {
    let Some(receiver) = receiver else {
        return;
    };
    while let Ok(prepared) = receiver.try_recv() {
        pending.insert(prepared.request_id, prepared.candidate);
    }
}

fn format_layout_hash_hex(layout_hash: LayoutHash) -> String {
    let mut out = String::with_capacity(64);
    for byte in layout_hash.0 {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn record_swap_failure(
    message: &str,
    swap_commit_failures: &mut u32,
    swap_failure_reasons: &mut Vec<String>,
) {
    *swap_commit_failures += 1;
    swap_failure_reasons.push(message.to_string());
}

fn commit_request_may_execute_runtime_hook(
    request: &stasis_runner::swap::contracts::SwapCommitRequest,
    config: &RunnerConfig,
    has_forced_hook_failure: bool,
    pending_aot_metadata: &BTreeMap<RequestId, PendingAotCompileMetadata>,
    pending_jit_code_ptr_overrides: &BTreeMap<RequestId, Vec<JitCodePtrOverride>>,
) -> bool {
    if config.disable_on_code_swap_hook || has_forced_hook_failure || request.hook_symbol.is_none()
    {
        return false;
    }
    match config.target_mode {
        TargetMode::JitDev => pending_jit_code_ptr_overrides.contains_key(&request.request_id),
        TargetMode::AotProd => {
            pending_aot_metadata.contains_key(&request.request_id)
                && std::env::var("STASIS_AOT_EXECUTE_NATIVE_HOOK")
                    .ok()
                    .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        }
    }
}

fn apply_prepared_jit_transaction(
    request_id: RequestId,
    candidate: Option<JitProcess>,
    active: &mut Option<JitProcess>,
    hook_may_mutate_state: bool,
    apply: impl FnOnce() -> SwapCommitResult,
) -> Result<SwapCommitResult, String> {
    let candidate = candidate.ok_or_else(|| {
        format!(
            "JIT commit {} is missing its staged runtime candidate",
            request_id.0
        )
    })?;
    let incoming_layout = candidate.state_layout();
    let active_layout = active
        .as_ref()
        .map(JitProcess::state_layout)
        .unwrap_or_else(|| incoming_layout.clone());
    let mut preview =
        plan_state_migration(&active_layout, &incoming_layout, Vec::new(), false, None)?;
    finalize_runtime_preview(&candidate, &mut preview);
    let previous_hot_render_metadata = stasis_dynload::snapshot_hot_render_runtime_metadata();
    let candidate_hot_render_policy = candidate
        .program_snapshot()
        .map(crate::compiler_backend::snapshot_hot_render_policy);
    let result = activate_candidate_transactionally(
        active.as_ref(),
        &candidate,
        &preview,
        hook_may_mutate_state,
        || {
            if let Some(policy) = candidate_hot_render_policy.as_ref() {
                policy.publish();
            }
            apply()
        },
        |result| result.status == SwapCommitStatus::Success,
    );
    if !matches!(
        result.as_ref(),
        Ok(result) if result.status == SwapCommitStatus::Success
    ) {
        stasis_dynload::replace_hot_render_metadata_v4(
            stasis_dynload::HOT_RENDER_METADATA_VERSION,
            &previous_hot_render_metadata.images,
            &previous_hot_render_metadata.transitions,
            &previous_hot_render_metadata.analysis,
        );
    }
    let result = result?;
    if result.status == SwapCommitStatus::Success {
        *active = Some(candidate);
    }
    Ok(result)
}

fn apply_runtime_state_transaction(
    active_layout_hash: Option<LayoutHash>,
    request_layout_hash: LayoutHash,
    hook_may_mutate_state: bool,
    apply: impl FnOnce() -> SwapCommitResult,
) -> Result<SwapCommitResult, String> {
    let layout_changed = active_layout_hash.is_some_and(|hash| hash != request_layout_hash);
    if layout_changed {
        return Err(format!(
            "layout-changing commit from {} to {} requires a staged JIT candidate; restart required for this backend",
            format_layout_hash_hex(active_layout_hash.expect("layout change has active hash")),
            format_layout_hash_hex(request_layout_hash)
        ));
    }
    if !hook_may_mutate_state {
        return Ok(apply());
    }
    let snapshot = stasis_dynload::snapshot_jit_runtime_state_bounded(MAX_STATE_SNAPSHOT_BYTES)?;
    let result = apply();
    if result.status != SwapCommitStatus::Success {
        stasis_dynload::restore_jit_runtime_state(&snapshot);
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn apply_commit_request(
    request: stasis_runner::swap::contracts::SwapCommitRequest,
    pointer_table: &mut FunctionPointerTable,
    config: &RunnerConfig,
    expected_host_set: &host_set_registry::HostSetContract,
    hook_runs: &mut u32,
    hook_failures: &mut u32,
    hook_failure_reasons: &mut Vec<String>,
    swap_commit_successes: &mut u32,
    swap_commit_failures: &mut u32,
    swap_failure_reasons: &mut Vec<String>,
    events: &mut Vec<RunnerEvent>,
    hook_failure_reason: Option<&String>,
    swap_failure_reason: Option<&String>,
    pending_aot_metadata: &BTreeMap<RequestId, PendingAotCompileMetadata>,
    pending_jit_code_ptr_overrides: &BTreeMap<RequestId, Vec<JitCodePtrOverride>>,
) -> SwapCommitResult {
    if request.host_set_id.as_deref() != Some(expected_host_set.host_set_id.as_str())
        || request.host_set_hash != Some(expected_host_set.host_set_hash)
    {
        let message = format!(
            "host-set contract mismatch: expected id='{}' hash={:02x?}",
            expected_host_set.host_set_id, expected_host_set.host_set_hash
        );
        *swap_commit_failures += 1;
        swap_failure_reasons.push(message.clone());
        return SwapCommitResult::failed(request.request_id, message);
    }

    if config.target_mode == TargetMode::JitDev && !config.disable_on_code_swap_hook {
        if let Some(hook_symbol) = request.hook_symbol.as_deref() {
            *hook_runs += 1;
            if let Some(reason) = hook_failure_reason {
                *hook_failures += 1;
                hook_failure_reasons.push(reason.clone());
                let hook_error = format!("{hook_symbol} failed: {reason}");
                events.push(RunnerEvent::HookResult {
                    request_id: request.request_id.0,
                    symbol: hook_symbol.to_string(),
                    status: "failed".to_string(),
                    error: Some(hook_error.clone()),
                });
                *swap_commit_failures += 1;
                swap_failure_reasons.push(hook_error.clone());
                return SwapCommitResult::failed(request.request_id, hook_error);
            }

            if pending_jit_code_ptr_overrides.contains_key(&request.request_id) {
                let Some(hook_fn_id) = request.hook_fn_id else {
                    *hook_failures += 1;
                    let hook_error = format!("{hook_symbol} failed: missing hook_fn_id metadata");
                    hook_failure_reasons.push(hook_error.clone());
                    events.push(RunnerEvent::HookResult {
                        request_id: request.request_id.0,
                        symbol: hook_symbol.to_string(),
                        status: "failed".to_string(),
                        error: Some(hook_error.clone()),
                    });
                    *swap_commit_failures += 1;
                    swap_failure_reasons.push(hook_error.clone());
                    return SwapCommitResult::failed(request.request_id, hook_error);
                };

                let overrides = pending_jit_code_ptr_overrides
                    .get(&request.request_id)
                    .expect("request id should exist after contains_key");
                let code_ptr = overrides
                    .iter()
                    .find(|entry| entry.fn_id == hook_fn_id)
                    .map(|entry| entry.code_ptr)
                    .unwrap_or(0);
                if code_ptr == 0 {
                    *hook_failures += 1;
                    let hook_error = format!(
                        "{hook_symbol} failed: missing JIT hook code pointer override for fn_id={}",
                        hook_fn_id.0
                    );
                    hook_failure_reasons.push(hook_error.clone());
                    events.push(RunnerEvent::HookResult {
                        request_id: request.request_id.0,
                        symbol: hook_symbol.to_string(),
                        status: "failed".to_string(),
                        error: Some(hook_error.clone()),
                    });
                    *swap_commit_failures += 1;
                    swap_failure_reasons.push(hook_error.clone());
                    return SwapCommitResult::failed(request.request_id, hook_error);
                }
                if let Err(error) = stasis_dynload::invoke_code_swap_hook(code_ptr as usize) {
                    *hook_failures += 1;
                    let hook_error = format!("{hook_symbol} failed: {error}");
                    hook_failure_reasons.push(hook_error.clone());
                    events.push(RunnerEvent::HookResult {
                        request_id: request.request_id.0,
                        symbol: hook_symbol.to_string(),
                        status: "failed".to_string(),
                        error: Some(hook_error.clone()),
                    });
                    *swap_commit_failures += 1;
                    swap_failure_reasons.push(hook_error.clone());
                    return SwapCommitResult::failed(request.request_id, hook_error);
                }
            }

            events.push(RunnerEvent::HookResult {
                request_id: request.request_id.0,
                symbol: hook_symbol.to_string(),
                status: "success".to_string(),
                error: None,
            });
        }
    }

    if config.target_mode == TargetMode::AotProd
        && !config.disable_on_code_swap_hook
        && std::env::var("STASIS_AOT_EXECUTE_NATIVE_HOOK")
            .ok()
            .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
    {
        if let Some(hook_symbol) = request.hook_symbol.as_deref() {
            *hook_runs += 1;
            if let Some(reason) = hook_failure_reason {
                *hook_failures += 1;
                hook_failure_reasons.push(reason.clone());
                let hook_error = format!("{hook_symbol} failed: {reason}");
                events.push(RunnerEvent::HookResult {
                    request_id: request.request_id.0,
                    symbol: hook_symbol.to_string(),
                    status: "failed".to_string(),
                    error: Some(hook_error.clone()),
                });
                *swap_commit_failures += 1;
                swap_failure_reasons.push(hook_error.clone());
                return SwapCommitResult::failed(request.request_id, hook_error);
            }

            let Some(hook_fn_id) = request.hook_fn_id else {
                *hook_failures += 1;
                let hook_error = format!("{hook_symbol} failed: missing hook_fn_id metadata");
                hook_failure_reasons.push(hook_error.clone());
                events.push(RunnerEvent::HookResult {
                    request_id: request.request_id.0,
                    symbol: hook_symbol.to_string(),
                    status: "failed".to_string(),
                    error: Some(hook_error.clone()),
                });
                *swap_commit_failures += 1;
                swap_failure_reasons.push(hook_error.clone());
                return SwapCommitResult::failed(request.request_id, hook_error);
            };

            let Some(metadata) = pending_aot_metadata.get(&request.request_id) else {
                *hook_failures += 1;
                let hook_error =
                    format!("{hook_symbol} failed: missing AOT compile metadata for request");
                hook_failure_reasons.push(hook_error.clone());
                events.push(RunnerEvent::HookResult {
                    request_id: request.request_id.0,
                    symbol: hook_symbol.to_string(),
                    status: "failed".to_string(),
                    error: Some(hook_error.clone()),
                });
                *swap_commit_failures += 1;
                swap_failure_reasons.push(hook_error.clone());
                return SwapCommitResult::failed(request.request_id, hook_error);
            };

            let Some(linked_image) = metadata.linked_image_path.as_ref() else {
                *hook_failures += 1;
                let hook_error = format!("{hook_symbol} failed: missing linked AOT image path");
                hook_failure_reasons.push(hook_error.clone());
                events.push(RunnerEvent::HookResult {
                    request_id: request.request_id.0,
                    symbol: hook_symbol.to_string(),
                    status: "failed".to_string(),
                    error: Some(hook_error.clone()),
                });
                *swap_commit_failures += 1;
                swap_failure_reasons.push(hook_error.clone());
                return SwapCommitResult::failed(request.request_id, hook_error);
            };

            let Some(symbols) = metadata.function_symbols.as_ref() else {
                *hook_failures += 1;
                let hook_error =
                    format!("{hook_symbol} failed: missing AOT function symbol mapping metadata");
                hook_failure_reasons.push(hook_error.clone());
                events.push(RunnerEvent::HookResult {
                    request_id: request.request_id.0,
                    symbol: hook_symbol.to_string(),
                    status: "failed".to_string(),
                    error: Some(hook_error.clone()),
                });
                *swap_commit_failures += 1;
                swap_failure_reasons.push(hook_error.clone());
                return SwapCommitResult::failed(request.request_id, hook_error);
            };

            let export = symbols
                .iter()
                .find(|entry| entry.fn_id == hook_fn_id)
                .map(|entry| entry.symbol.as_str());
            let Some(export) = export else {
                *hook_failures += 1;
                let hook_error = format!(
                    "{hook_symbol} failed: missing AOT hook symbol for fn_id={}",
                    hook_fn_id.0
                );
                hook_failure_reasons.push(hook_error.clone());
                events.push(RunnerEvent::HookResult {
                    request_id: request.request_id.0,
                    symbol: hook_symbol.to_string(),
                    status: "failed".to_string(),
                    error: Some(hook_error.clone()),
                });
                *swap_commit_failures += 1;
                swap_failure_reasons.push(hook_error.clone());
                return SwapCommitResult::failed(request.request_id, hook_error);
            };

            let lib = match stasis_dynload::Library::load(linked_image) {
                Ok(lib) => lib,
                Err(error) => {
                    *hook_failures += 1;
                    let hook_error = format!("{hook_symbol} failed: {error}");
                    hook_failure_reasons.push(hook_error.clone());
                    events.push(RunnerEvent::HookResult {
                        request_id: request.request_id.0,
                        symbol: hook_symbol.to_string(),
                        status: "failed".to_string(),
                        error: Some(hook_error.clone()),
                    });
                    *swap_commit_failures += 1;
                    swap_failure_reasons.push(hook_error.clone());
                    return SwapCommitResult::failed(request.request_id, hook_error);
                }
            };

            let address = match lib.symbol_address(export) {
                Ok(address) => address,
                Err(error) => {
                    *hook_failures += 1;
                    let hook_error = format!("{hook_symbol} failed: {error}");
                    hook_failure_reasons.push(hook_error.clone());
                    events.push(RunnerEvent::HookResult {
                        request_id: request.request_id.0,
                        symbol: hook_symbol.to_string(),
                        status: "failed".to_string(),
                        error: Some(hook_error.clone()),
                    });
                    *swap_commit_failures += 1;
                    swap_failure_reasons.push(hook_error.clone());
                    return SwapCommitResult::failed(request.request_id, hook_error);
                }
            };

            if let Err(error) = stasis_dynload::invoke_code_swap_hook(address) {
                *hook_failures += 1;
                let hook_error = format!("{hook_symbol} failed: {error}");
                hook_failure_reasons.push(hook_error.clone());
                events.push(RunnerEvent::HookResult {
                    request_id: request.request_id.0,
                    symbol: hook_symbol.to_string(),
                    status: "failed".to_string(),
                    error: Some(hook_error.clone()),
                });
                *swap_commit_failures += 1;
                swap_failure_reasons.push(hook_error.clone());
                return SwapCommitResult::failed(request.request_id, hook_error);
            }

            events.push(RunnerEvent::HookResult {
                request_id: request.request_id.0,
                symbol: hook_symbol.to_string(),
                status: "success".to_string(),
                error: None,
            });
        }
    }

    if let Some(reason) = swap_failure_reason {
        *swap_commit_failures += 1;
        swap_failure_reasons.push(reason.clone());
        return SwapCommitResult::failed(request.request_id, reason.clone());
    }

    if config.target_mode == TargetMode::AotProd && config.aot_probe_loadability {
        let Some(metadata) = pending_aot_metadata.get(&request.request_id) else {
            let message = format!(
                "AOT loadability probe failed for request {}: missing compile metadata",
                request.request_id.0
            );
            *swap_commit_failures += 1;
            swap_failure_reasons.push(message.clone());
            return SwapCommitResult::failed(request.request_id, message);
        };
        let Some(path) = metadata.linked_image_path.as_ref() else {
            let message = format!(
                "AOT loadability probe failed for request {}: missing linked image path",
                request.request_id.0
            );
            *swap_commit_failures += 1;
            swap_failure_reasons.push(message.clone());
            return SwapCommitResult::failed(request.request_id, message);
        };
        if let Err(message) = probe_aot_loadability(path) {
            *swap_commit_failures += 1;
            swap_failure_reasons.push(message.clone());
            return SwapCommitResult::failed(request.request_id, message);
        }
    }

    *swap_commit_successes += 1;
    let outcome = if config.target_mode == TargetMode::JitDev {
        if let Some(overrides) = pending_jit_code_ptr_overrides.get(&request.request_id) {
            pointer_table.commit_patch_set_with_overrides(&request.fn_patch_set, overrides)
        } else {
            pointer_table.commit_patch_set(&request.fn_patch_set)
        }
    } else {
        pointer_table.commit_patch_set(&request.fn_patch_set)
    };
    SwapCommitResult::success(
        request.request_id,
        outcome.swapped_fn_ids,
        outcome.new_generation,
    )
}

fn observe_pipeline_results(
    pipeline: &DevHotSwapPipeline,
    last_seen_compile_id: &mut Option<RequestId>,
    last_seen_commit_id: &mut Option<RequestId>,
    compile_successes: &mut u32,
    compile_failures: &mut u32,
    compile_diagnostics: &mut Vec<String>,
    last_compile_duration_ms: &mut Option<u64>,
    last_commit_duration_ms: &mut Option<u64>,
    last_swap_status: &mut Option<SwapCommitStatus>,
    events: &mut Vec<RunnerEvent>,
) -> Option<(RequestId, SwapCommitStatus)> {
    let mut new_commit: Option<(RequestId, SwapCommitStatus)> = None;
    if let Some(result) = pipeline.last_compile_result() {
        if *last_seen_compile_id != Some(result.request_id) {
            *last_seen_compile_id = Some(result.request_id);
            *last_compile_duration_ms = pipeline.last_compile_duration().map(duration_ms);
            match result.status {
                CompileStatus::Success => {
                    *compile_successes += 1;
                    events.push(RunnerEvent::CompileResult {
                        request_id: result.request_id.0,
                        status: "success".to_string(),
                        diagnostics: Vec::new(),
                        compile_duration_ms: *last_compile_duration_ms,
                    });
                }
                CompileStatus::Failed => {
                    *compile_failures += 1;
                    let mut event_diagnostics = Vec::new();
                    if result.diagnostics.is_empty() {
                        let message = "compile failed with no diagnostics".to_string();
                        compile_diagnostics.push(message.clone());
                        event_diagnostics.push(message);
                    } else {
                        for diagnostic in &result.diagnostics {
                            let formatted = format_diagnostic(diagnostic);
                            compile_diagnostics.push(formatted.clone());
                            event_diagnostics.push(formatted);
                        }
                    }
                    events.push(RunnerEvent::CompileResult {
                        request_id: result.request_id.0,
                        status: "failed".to_string(),
                        diagnostics: event_diagnostics,
                        compile_duration_ms: *last_compile_duration_ms,
                    });
                }
            }
        }
    }

    if let Some(result) = pipeline.last_commit_result() {
        *last_swap_status = Some(result.status.clone());
        if *last_seen_commit_id != Some(result.request_id) {
            *last_seen_commit_id = Some(result.request_id);
            *last_commit_duration_ms = pipeline.last_commit_duration().map(duration_ms);
            new_commit = Some((result.request_id, result.status.clone()));
            let status = match result.status {
                SwapCommitStatus::Success => "success",
                SwapCommitStatus::Failed => "failed",
            };
            let swapped_fn_ids = result.swapped_fn_ids.iter().map(|id| id.0).collect();
            let new_generation = result.new_generation.map(|generation| generation.0);
            events.push(RunnerEvent::SwapCommitResult {
                request_id: result.request_id.0,
                status: status.to_string(),
                swapped_fn_ids,
                new_generation,
                error: result.error.clone(),
                commit_duration_ms: *last_commit_duration_ms,
            });
        }
    }
    new_commit
}

fn duration_ms(duration: Duration) -> u64 {
    let millis = duration.as_millis();
    u64::try_from(millis).unwrap_or(u64::MAX)
}

fn probe_aot_loadability(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!(
            "AOT loadability probe failed: linked image does not exist at {}",
            path.display()
        ));
    }
    stasis_dynload::Library::load(path)
        .map(|_| ())
        .map_err(|error| {
            format!(
                "AOT loadability probe failed for {}: {error}",
                path.display()
            )
        })
}

fn sleep_for_tick(tick_sleep_micros: u64) {
    let micros = if tick_sleep_micros > 0 {
        tick_sleep_micros
    } else {
        // Tiny default pause improves cross-thread determinism for test/runtime loops.
        50
    };
    thread::sleep(Duration::from_micros(micros));
}

fn format_diagnostic(diagnostic: &Diagnostic) -> String {
    let severity = match diagnostic.severity {
        DiagnosticSeverity::Error => "error",
        DiagnosticSeverity::Warning => "warning",
        DiagnosticSeverity::Note => "note",
    };

    let path_part = diagnostic
        .path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<unknown>".to_string());

    let line = diagnostic.line.unwrap_or(0);
    let column = diagnostic.column.unwrap_or(0);
    format!(
        "{severity}:{path_part}:{line}:{column}: {}",
        diagnostic.message
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    const WINDOW_REQUEST_MAILBOX_FIXTURE: &str =
        include_str!("../../../tests/stasis/seams/window_request_mailbox_probe.stasis");

    fn valid_sdl_profile_metrics() -> stasis_dynload::StasisPerformanceMetricsV1 {
        let mut backend = [0; 16];
        backend[..3].copy_from_slice(b"SDL");
        stasis_dynload::StasisPerformanceMetricsV1 {
            version: stasis_dynload::STASIS_PERF_METRICS_VERSION_V1,
            size: 96,
            tick_us: 0,
            guest_render_us: 2,
            host_replay_us: 3,
            render_prep_us: stasis_dynload::STASIS_PERF_UNAVAILABLE,
            gpu_submit_us: stasis_dynload::STASIS_PERF_UNAVAILABLE,
            gpu_execution_us: stasis_dynload::STASIS_PERF_UNAVAILABLE,
            frame_work_us: 5,
            present_wait_us: 0,
            commands: 4,
            lines: 1,
            rectangles: 1,
            sprites: 1,
            text: 1,
            instances: stasis_dynload::STASIS_PERF_UNAVAILABLE,
            batches: stasis_dynload::STASIS_PERF_UNAVAILABLE,
            draw_calls: stasis_dynload::STASIS_PERF_UNAVAILABLE,
            texture_switches: stasis_dynload::STASIS_PERF_UNAVAILABLE,
            uploaded_bytes: stasis_dynload::STASIS_PERF_UNAVAILABLE,
            backend,
        }
    }

    fn profile_test_function_sample(
        root: stasis_dynload::JitProfileRoot,
        function_id: u32,
        inclusive_ns: u64,
    ) -> stasis_dynload::JitProfileSample {
        stasis_dynload::JitProfileSample {
            root,
            function_id,
            calls: 1,
            inclusive_ns,
            exclusive_ns: inclusive_ns,
            max_inclusive_ns: inclusive_ns,
        }
    }

    #[test]
    fn profile_window_starts_after_each_requested_warmup_boundary() {
        assert!(PlayProfileCollector::new(0).warmup_complete(0));
        let one_tick = PlayProfileCollector::new(1);
        assert!(!one_tick.warmup_complete(0));
        assert!(one_tick.warmup_complete(1));
        let default_window = PlayProfileCollector::new(60);
        assert!(!default_window.warmup_complete(59));
        assert!(default_window.warmup_complete(60));
    }

    #[test]
    fn profile_distributions_keep_zero_samples_and_null_unavailable_values() {
        let summary = profile_phase_summary(vec![Some(0), Some(10), Some(20), None]);
        assert_eq!(summary.available_sample_count, 3);
        assert_eq!(summary.total_us, Some(30));
        assert_eq!(summary.median_us, Some(10));
        assert_eq!(summary.p95_us, Some(20));
        assert_eq!(summary.max_us, Some(20));

        let unavailable = profile_phase_summary(vec![None, None]);
        assert_eq!(unavailable.available_sample_count, 0);
        assert_eq!(unavailable.total_us, None);
        assert_eq!(unavailable.median_us, None);
        assert_eq!(unavailable.p95_us, None);
        assert_eq!(unavailable.max_us, None);
    }

    #[test]
    fn profile_frame_cost_distribution_includes_uninvoked_zero_cost_frames() {
        let root = stasis_dynload::JitProfileRoot::Tick;
        let samples = vec![
            CollectedPlayProfileSample {
                candidate_id: 1,
                tick_index: 61,
                guest_tick_us: Some(0),
                guest_render_us: Some(1),
                host_metrics: None,
                function_samples: vec![profile_test_function_sample(root, 77, 9)],
            },
            CollectedPlayProfileSample {
                candidate_id: 2,
                tick_index: 62,
                guest_tick_us: Some(0),
                guest_render_us: Some(1),
                host_metrics: None,
                function_samples: Vec::new(),
            },
        ];
        let costs = profile_function_frame_costs(&samples, root, 77, false);
        assert_eq!(costs, vec![9, 0]);
        let summary = profile_function_cost_summary(costs, "committed_guest_ticks");
        assert_eq!(summary.available_sample_count, 2);
        assert_eq!(summary.total_ns, Some(9));
        assert_eq!(summary.max_ns, Some(9));
    }

    #[test]
    fn profile_function_aggregates_come_only_from_committed_frame_vectors() {
        let tick = stasis_dynload::JitProfileRoot::Tick;
        let unscoped = stasis_dynload::JitProfileRoot::Unscoped;
        let frames = vec![
            CollectedPlayProfileSample {
                candidate_id: 1,
                tick_index: 61,
                guest_tick_us: Some(1),
                guest_render_us: Some(1),
                host_metrics: None,
                function_samples: vec![
                    stasis_dynload::JitProfileSample {
                        root: tick,
                        function_id: 77,
                        calls: 2,
                        inclusive_ns: 10,
                        exclusive_ns: 7,
                        max_inclusive_ns: 6,
                    },
                    profile_test_function_sample(unscoped, 88, 900),
                ],
            },
            CollectedPlayProfileSample {
                candidate_id: 2,
                tick_index: 62,
                guest_tick_us: Some(1),
                guest_render_us: Some(1),
                host_metrics: None,
                function_samples: vec![stasis_dynload::JitProfileSample {
                    root: tick,
                    function_id: 77,
                    calls: 1,
                    inclusive_ns: 4,
                    exclusive_ns: 3,
                    max_inclusive_ns: 4,
                }],
            },
        ];

        let aggregates = aggregate_committed_profile_samples(&frames);
        assert_eq!(aggregates.len(), 1, "unscoped tooling calls are excluded");
        assert_eq!(aggregates[0].root, tick);
        assert_eq!(aggregates[0].function_id, 77);
        assert_eq!(aggregates[0].calls, 3);
        assert_eq!(aggregates[0].inclusive_ns, 14);
        assert_eq!(aggregates[0].exclusive_ns, 10);
        assert_eq!(aggregates[0].max_inclusive_ns, 6);
        let frame_costs = profile_function_frame_costs(&frames, tick, 77, false);
        assert_eq!(frame_costs.iter().sum::<u64>(), aggregates[0].inclusive_ns);
    }

    #[test]
    fn profile_collector_keeps_frame_ids_aligned_and_headless_rows_id_free() {
        let mut desktop = PlayProfileCollector::new(60);
        desktop.start(PlayProfileMode::CorrelatedHostFrames, None);
        let dropped = desktop
            .begin_candidate()
            .expect("candidate before rejected frame");
        assert_eq!(dropped, 1);
        desktop.reject_metrics("frame_work_us unavailable after reset");

        let candidate = desktop
            .begin_candidate()
            .expect("candidate after rejection");
        let metrics = valid_sdl_profile_metrics();
        assert!(validate_published_profile_metrics(&metrics).is_ok());
        desktop.commit_sample(
            candidate,
            62,
            Some(0),
            Some(2),
            Some(metrics),
            vec![profile_test_function_sample(
                stasis_dynload::JitProfileRoot::Tick,
                77,
                4,
            )],
        );
        let sample = desktop.samples.first().expect("committed metrics sample");
        let guest = play_profile_guest_tick_row(sample, PlayProfileMode::CorrelatedHostFrames);
        let host = play_profile_host_frame_row(sample).expect("published host frame");
        assert_eq!(guest.frame_id, Some(candidate));
        assert_eq!(host.frame_id, candidate);
        assert_eq!(guest.tick_index, host.tick_index);
        assert_eq!(host.commands, Some(4));
        assert_eq!(host.present_wait_us, Some(0));
        assert_eq!(host.gpu_submit_us, None);

        let mut headless = PlayProfileCollector::new(0);
        headless.start(PlayProfileMode::GuestTicks, None);
        let tick_candidate = headless.begin_candidate().expect("headless tick candidate");
        headless.commit_sample(
            tick_candidate,
            1,
            Some(3),
            Some(2),
            None,
            vec![profile_test_function_sample(
                stasis_dynload::JitProfileRoot::Tick,
                77,
                5,
            )],
        );
        let guest = play_profile_guest_tick_row(&headless.samples[0], PlayProfileMode::GuestTicks);
        assert_eq!(guest.frame_id, None);
        assert!(play_profile_host_frame_row(&headless.samples[0]).is_none());
        assert!(serde_json::to_value(guest)
            .expect("serialize guest-only tick")
            .get("frame_id")
            .is_none());
    }

    #[test]
    fn profile_collector_stops_both_sample_sets_at_the_shared_cap() {
        let mut collector = PlayProfileCollector::new(0);
        collector.start(PlayProfileMode::GuestTicks, None);
        for tick in 1..=PLAY_PROFILE_FRAME_LIMIT as u64 {
            let candidate = collector.begin_candidate().expect("candidate under cap");
            let function_samples = if tick == 1 {
                vec![profile_test_function_sample(
                    stasis_dynload::JitProfileRoot::Tick,
                    77,
                    7,
                )]
            } else {
                Vec::new()
            };
            collector.commit_sample(candidate, tick, Some(1), Some(1), None, function_samples);
        }
        assert_eq!(collector.samples.len(), PLAY_PROFILE_FRAME_LIMIT);
        assert!(collector.cap_reached);
        assert!(collector.begin_candidate().is_none());
        let frame_costs = profile_function_frame_costs(
            &collector.samples,
            stasis_dynload::JitProfileRoot::Tick,
            77,
            false,
        );
        assert_eq!(frame_costs.len(), PLAY_PROFILE_FRAME_LIMIT);
        assert_eq!(frame_costs[0], 7);
        assert!(frame_costs[1..].iter().all(|cost| *cost == 0));
        collector.mark_post_cap_submission();
        assert!(collector.truncated_by_cap);
    }

    #[test]
    fn profile_schema_v2_serializes_host_unavailable_as_null() {
        let config = PlayProfileConfig {
            functions: vec!["shared_helper".to_string()],
            warmup_ticks: 60,
            output_path: None,
        };
        let mut collector = PlayProfileCollector::new(60);
        collector.start(PlayProfileMode::GuestTicks, None);
        let candidate = collector.begin_candidate().expect("headless candidate");
        collector.commit_sample(candidate, 61, Some(0), Some(1), None, Vec::new());
        let document = build_play_profile_document(&config, &collector, Vec::new());
        assert_eq!(document["schema_version"], 2);
        assert_eq!(document["window"]["basis"], "guest_ticks");
        assert_eq!(document["phases"]["tick"]["available_sample_count"], 1);
        assert_eq!(document["phases"]["tick"]["total_us"], 0);
        assert_eq!(
            document["phases"]["host_replay"]["available_sample_count"],
            0
        );
        assert!(document["phases"]["host_replay"]["total_us"].is_null());
        assert!(document["phases"]["gpu_submit"]["median_us"].is_null());
        assert_eq!(document["host_frames"].as_array().unwrap().len(), 0);
        assert!(document["guest_ticks"][0].get("frame_id").is_none());
        assert_eq!(
            document["frame_semantics"]["present_wait_in_frame_work"],
            false
        );
    }

    #[test]
    fn recording_audio_sample_schedule_has_no_fractional_drift() {
        let targets = (0..60)
            .map(|frame| recording_audio_target_samples(frame, 59).expect("sample target"))
            .collect::<Vec<_>>();
        assert_eq!(targets[0], 0);
        assert_eq!(targets[1], 48_000 / 59);
        assert_eq!(targets[59], 59 * 48_000 / 59);
        assert_eq!(
            recording_audio_target_samples(60, 59).unwrap(),
            60 * 48_000 / 59
        );
        assert!(targets.windows(2).all(|pair| pair[1] >= pair[0]));
    }

    #[test]
    fn audio_device_profile_v1_rejects_unknown_and_unsorted_bounded_events() {
        let valid = r#"{
            "schema_version": 1,
            "tick_hz": 120,
            "callback_hz": 50,
            "refuse_push_for_ms": 17,
            "pause_windows": [{"start_ms": 120, "end_ms": 160}],
            "producer_stalls": [{"after_tick": 5, "duration_ms": 80}]
        }"#;
        let profile: AudioDeviceProfileV1 = serde_json::from_str(valid).expect("profile JSON");
        assert!(profile.validate().is_ok());

        let unknown = valid.replace("\"callback_hz\": 50,", "\"callback_hz\": 50, \"extra\": 1,");
        assert!(serde_json::from_str::<AudioDeviceProfileV1>(&unknown).is_err());
        let duplicate = valid.replace("\"tick_hz\": 120,", "\"tick_hz\": 120, \"tick_hz\": 120,");
        assert!(serde_json::from_str::<AudioDeviceProfileV1>(&duplicate).is_err());

        let mut overlapping = profile.clone();
        overlapping.pause_windows = vec![
            AudioDevicePauseWindowV1 {
                start_ms: 100,
                end_ms: 200,
            },
            AudioDevicePauseWindowV1 {
                start_ms: 150,
                end_ms: 250,
            },
        ];
        assert!(overlapping.validate().is_err());

        let mut unsorted_stalls = profile;
        unsorted_stalls.producer_stalls = vec![
            AudioDeviceProducerStallV1 {
                after_tick: 9,
                duration_ms: 10,
            },
            AudioDeviceProducerStallV1 {
                after_tick: 8,
                duration_ms: 10,
            },
        ];
        assert!(unsorted_stalls.validate().is_err());
    }

    #[test]
    fn audio_health_report_marks_refused_then_abandoned_stream_failed() {
        let report = audio_health_report_v1(stasis_dynload::RecordingAudioHealthV1 {
            push_attempts: 1,
            requested_frames: 800,
            refused_pushes: 1,
            refused_frames: 800,
            ..stasis_dynload::RecordingAudioHealthV1::default()
        });
        assert_eq!(report.status, "failed");
        assert_eq!(report.accepted_frames, 0);
        assert!(!report.warnings.is_empty());

        let not_exercised =
            audio_health_report_v1(stasis_dynload::RecordingAudioHealthV1::default());
        assert_eq!(not_exercised.status, "not_exercised");
        assert!(not_exercised.warnings.is_empty());
    }

    #[test]
    fn recording_audio_sink_writes_pcm16_stereo_wav() {
        let path = std::env::temp_dir().join(format!(
            "stasis-recording-audio-{}-{}.wav",
            std::process::id(),
            UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos()
        ));
        let mut sink = RecordingAudioSink::create(&path).expect("create WAV sink");
        sink.append(&[0.5, -0.5, 0.0, 1.0])
            .expect("write WAV samples");
        sink.finish().expect("finish WAV sink");
        let bytes = fs::read(&path).expect("read WAV sink");
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(u16::from_le_bytes([bytes[22], bytes[23]]), 2);
        assert_eq!(
            u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]),
            48_000
        );
        assert_eq!(u16::from_le_bytes([bytes[34], bytes[35]]), 16);
        assert_eq!(
            u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]),
            8
        );
        assert_eq!(bytes.len(), 52);
        fs::remove_file(path).ok();
    }

    #[test]
    fn profiled_device_wav_keeps_callback_audio_discards_stalls_and_truncates_exactly() {
        let path = std::env::temp_dir().join(format!(
            "stasis-profiled-recording-audio-{}-{}.wav",
            std::process::id(),
            UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos()
        ));
        let mut output = RecordingAudioDeviceOutput {
            sink: RecordingAudioSink::create(&path).expect("create profiled WAV sink"),
            frame_limit: 4,
        };
        output
            .append_callback(&[0.25, -0.25], true)
            .expect("append normal callback");
        output
            .append_callback(&[0.9, -0.9, 0.9, -0.9], false)
            .expect("discard producer-stall callback");
        output
            .append_callback(&[0.5, -0.5, 0.6, -0.6, 0.7, -0.7, 0.8, -0.8], true)
            .expect("append only the callback prefix needed for the exact duration");
        output.finish().expect("finalize exact profiled WAV");

        let bytes = fs::read(&path).expect("read profiled WAV");
        assert_eq!(bytes.len(), 44 + 4 * 4);
        assert_eq!(
            u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]),
            16
        );
        let left_samples = (0..4)
            .map(|frame| {
                let offset = 44 + frame * 4;
                i16::from_le_bytes([bytes[offset], bytes[offset + 1]])
            })
            .collect::<Vec<_>>();
        assert!(left_samples[0] > 0);
        assert!(left_samples[1] > 0);
        assert!(left_samples[2] > 0);
        assert_eq!(left_samples[0], (0.25 * f32::from(i16::MAX)).round() as i16);
        assert_eq!(left_samples[1], (0.5 * f32::from(i16::MAX)).round() as i16);
        assert_eq!(left_samples[2], (0.6 * f32::from(i16::MAX)).round() as i16);
        assert_eq!(left_samples[3], (0.7 * f32::from(i16::MAX)).round() as i16);
        fs::remove_file(path).ok();
    }

    #[test]
    fn profiled_device_wav_pads_discarded_stall_output_to_fixed_duration() {
        let path = std::env::temp_dir().join(format!(
            "stasis-profiled-recording-audio-pad-{}-{}.wav",
            std::process::id(),
            UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos()
        ));
        let mut output = RecordingAudioDeviceOutput {
            sink: RecordingAudioSink::create(&path).expect("create profiled WAV sink"),
            frame_limit: 4,
        };
        output
            .append_callback(&[0.25, -0.25], true)
            .expect("append normal callback");
        output
            .append_callback(&[0.9, -0.9, 0.9, -0.9], false)
            .expect("discard producer-stall callback");
        output
            .finish()
            .expect("pad and finalize exact profiled WAV");

        let bytes = fs::read(&path).expect("read padded profiled WAV");
        assert_eq!(bytes.len(), 44 + 4 * 4);
        assert!(i16::from_le_bytes([bytes[44], bytes[45]]) > 0);
        assert!(bytes[48..].iter().all(|byte| *byte == 0));
        fs::remove_file(path).ok();
    }

    #[test]
    fn recording_audio_sink_uses_exact_cumulative_59fps_length() {
        let path = std::env::temp_dir().join(format!(
            "stasis-recording-audio-59fps-{}-{}.wav",
            std::process::id(),
            UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos()
        ));
        let mut sink = RecordingAudioSink::create(&path).expect("create 59 fps WAV sink");
        let mut written = 0u64;
        for frame in 1..=60 {
            let target = recording_audio_target_samples(frame, 59).unwrap();
            let delta = target - written;
            sink.append(&vec![0.0; delta as usize * 2])
                .expect("write 59 fps samples");
            written = target;
        }
        sink.finish().expect("finish 59 fps WAV sink");
        let bytes = fs::metadata(&path).expect("stat 59 fps WAV").len();
        assert_eq!(written, 60 * 48_000 / 59);
        assert_eq!(bytes, 44 + written * 4);
        fs::remove_file(path).ok();
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct AppliedWindowRequest {
        sequence: i32,
        mode: &'static str,
        width: i32,
        height: i32,
    }

    #[derive(Default)]
    struct RecordingWindowHost {
        last_sequence: i32,
        applications: Vec<AppliedWindowRequest>,
    }

    impl RecordingWindowHost {
        fn establish_baseline(&mut self, jit: &JitProcess) {
            self.last_sequence = jit.read_i32_global_path("host_req_seq");
        }

        fn apply_pending(&mut self, jit: &JitProcess) {
            let sequence = jit.read_i32_global_path("host_req_seq");
            if sequence == self.last_sequence {
                return;
            }
            self.last_sequence = sequence;
            let flags = jit.read_i32_global_path("host_req_flags");
            self.applications.push(AppliedWindowRequest {
                sequence,
                mode: if flags & 1 != 0 {
                    "windowed"
                } else if flags & 2 != 0 {
                    "fullscreen"
                } else {
                    "unknown"
                },
                width: jit.read_i32_global_path("host_req_window_w_px"),
                height: jit.read_i32_global_path("host_req_window_h_px"),
            });
        }
    }

    fn expected_window_requests() -> Vec<AppliedWindowRequest> {
        vec![
            AppliedWindowRequest {
                sequence: 1,
                mode: "windowed",
                width: 960,
                height: 540,
            },
            AppliedWindowRequest {
                sequence: 2,
                mode: "fullscreen",
                width: 960,
                height: 540,
            },
            AppliedWindowRequest {
                sequence: 3,
                mode: "windowed",
                width: 1280,
                height: 720,
            },
            AppliedWindowRequest {
                sequence: 4,
                mode: "windowed",
                width: 1280,
                height: 720,
            },
        ]
    }

    #[test]
    fn tick_budget_diagnostics_report_bounded_average_p99_and_overruns() {
        let mut diagnostics = TickBudgetDiagnostics::new(100, 7);
        for sample in [25, 50, 75, 100, 125] {
            diagnostics.record(sample);
        }
        assert_eq!(diagnostics.average_us(), 75);
        assert_eq!(diagnostics.p99_us(), 125);
        assert_eq!(diagnostics.overruns, 1);
        assert_eq!(
            diagnostics.report(),
            "[tick-budget] generation=7 budget_us=100 samples=5 average_us=75 p99_us=125 overruns=1"
        );

        for sample in 0..(TICK_BUDGET_SAMPLE_LIMIT + 10) {
            diagnostics.record(sample as u64);
        }
        assert_eq!(diagnostics.recent_us.len(), TICK_BUDGET_SAMPLE_LIMIT);
    }

    #[test]
    fn tick_budget_generations_advance_only_after_committed_swaps() {
        let mut generation = 0;
        let mut current = Some(TickBudgetDiagnostics::new(100, generation));
        current.as_mut().expect("generation zero").record(75);

        assert_eq!(
            update_tick_budget_after_swap(&mut current, &mut generation, Some(80), false),
            None
        );
        assert_eq!(generation, 0);
        assert_eq!(
            current.as_ref().expect("preserved generation").sample_count,
            1
        );

        let completed =
            update_tick_budget_after_swap(&mut current, &mut generation, Some(80), true)
                .expect("generation zero report");
        assert!(completed.contains("generation=0 budget_us=100 samples=1"));
        let next = current.as_ref().expect("generation one");
        assert_eq!(generation, 1);
        assert_eq!(next.generation, 1);
        assert_eq!(next.sample_count, 0);
    }

    const STASIS_GRAPHICS_SOURCE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../runtime/stasis_graphics.c"
    ));
    const STASIS_GRAPHICS_EXPORTS: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../runtime/stasis_graphics.def"
    ));
    const STASIS_RUNNER_SOURCE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../runtime/stasis_runner.c"
    ));
    const STASIS_GRAPHICS_STDLIB: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../src/stdlib/graphics.stasis"
    ));
    const STASIS_WINDOW_REQUEST_STDLIB: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../src/stdlib/internal/host_window_request.stasis"
    ));
    const STASIS_MOBILE_RUNTIME_SOURCE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../runtime/stasis_mobile_runtime.c"
    ));
    const STASIS_MOBILE_RUNTIME_HEADER: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../runtime/stasis_mobile_runtime.h"
    ));
    const STASIS_MOBILE_MAIN_SOURCE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../mobile/shells/common/stasis_mobile_main.c"
    ));
    const STASIS_RUNTIME_CMAKE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../runtime/CMakeLists.txt"
    ));
    const STASIS_RUNNER_MANIFEST: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../runtime/stasis_runner.manifest"
    ));
    const STASIS_RUNNER_MACOS_PLIST: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../runtime/stasis_runner_macos.plist.in"
    ));
    const STASIS_RENDER_CONTRACT_HEADER: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../runtime/stasis_render_contract.h"
    ));
    const STASIS_PERFORMANCE_METRICS_HEADER: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../runtime/stasis_performance_metrics.h"
    ));
    const BETWEEN_TICK_LAYOUT_V1: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../samples/between_tick_layout_migration/v1.stasis"
    ));
    const BETWEEN_TICK_LAYOUT_V2: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../samples/between_tick_layout_migration/v2.stasis"
    ));
    const BETWEEN_TICK_LAYOUT_REJECT: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../samples/between_tick_layout_migration/reject.stasis"
    ));

    fn hot_render_test_image(path: &str) -> stasis_dynload::HotRenderRuntimeImage {
        stasis_dynload::HotRenderRuntimeImage {
            identity: path.to_string(),
            logical_path: path.to_string(),
            logical_width: 256,
            logical_height: 256,
            max_renders_per_render: Some(8),
            atlas_eligible: true,
            grouping_key: "batch-v3:test".to_string(),
            estimated_distinct_transitions: 8,
            group_member_count: 2,
            group_logical_pixel_area: 131_072,
            group_max_logical_width: 256,
            group_max_logical_height: 256,
            backend_constraints: "rgba8-premultiplied;linear-filter;runtime-page-limits"
                .to_string(),
        }
    }

    fn hot_render_test_jit(path_a: &str, path_b: &str) -> JitProcess {
        let draws =
            "sprites.a.draw(0.0, 0.0, 255, 0); sprites.b.draw(0.0, 0.0, 255, 0); ".repeat(8);
        let source = format!(
            r#"
import "../../src/stdlib/graphics.stasis";
global sprites {{ a: Sprite; b: Sprite; }}
function main(): i32 {{ sprites.a.load_from("{path_a}", 256, 256); sprites.b.load_from("{path_b}", 256, 256); return 0; }}
function render(): void {{ {draws} return; }}
"#
        );
        let mut jit = JitProcess::new();
        let repository_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        jit.set_project_root(repository_root.to_string_lossy())
            .expect("set hot-render fixture project root");
        jit.upsert_file("tests/stasis/hot_render_policy.stasis", source);
        jit.compile().expect("compile hot-render policy fixture");
        jit
    }

    #[test]
    fn initial_jit_policy_is_published_before_guest_startup() {
        let _global_guard = crate::jit_test_support::lock();
        stasis_dynload::replace_hot_render_metadata(
            stasis_dynload::HOT_RENDER_METADATA_VERSION,
            &[],
        );
        let jit = hot_render_test_jit("assets/initial-a.png", "assets/initial-b.png");

        publish_jit_hot_render_policy(&jit).expect("publish accepted initial policy");

        assert!(stasis_dynload::hot_render_atlas_eligible(
            "assets/initial-a.png",
            256,
            256
        ));
    }

    #[test]
    fn prepared_jit_hook_observes_candidate_policy_and_rejection_restores_previous() {
        let _global_guard = crate::jit_test_support::lock();
        let previous = vec![hot_render_test_image("assets/previous.png")];
        stasis_dynload::replace_hot_render_metadata(
            stasis_dynload::HOT_RENDER_METADATA_VERSION,
            &previous,
        );
        let candidate = hot_render_test_jit("assets/candidate-a.png", "assets/candidate-b.png");
        let mut active = None;

        let result = apply_prepared_jit_transaction(
            RequestId(91),
            Some(candidate),
            &mut active,
            false,
            || {
                assert!(stasis_dynload::hot_render_atlas_eligible(
                    "assets/candidate-a.png",
                    256,
                    256
                ));
                SwapCommitResult::failed(RequestId(91), "reject candidate")
            },
        )
        .expect("transaction returns coordinator rejection");

        assert_eq!(result.status, SwapCommitStatus::Failed);
        assert!(stasis_dynload::hot_render_atlas_eligible(
            "assets/previous.png",
            256,
            256
        ));
        assert!(!stasis_dynload::hot_render_atlas_eligible(
            "assets/candidate-a.png",
            256,
            256
        ));
    }

    #[test]
    fn aot_hot_render_policy_publishes_only_for_successful_commit() {
        let _global_guard = crate::jit_test_support::lock();
        let previous = vec![hot_render_test_image("assets/aot-previous.png")];
        stasis_dynload::replace_hot_render_metadata(
            stasis_dynload::HOT_RENDER_METADATA_VERSION,
            &previous,
        );
        let metadata = PendingAotCompileMetadata {
            hot_render_policy: Some(crate::compiler_backend::HotRenderRuntimePolicy::for_test(
                vec![hot_render_test_image("assets/aot-candidate.png")],
            )),
            ..PendingAotCompileMetadata::default()
        };

        publish_committed_aot_hot_render_policy(
            TargetMode::AotProd,
            &SwapCommitStatus::Failed,
            Some(&metadata),
        );
        assert!(stasis_dynload::hot_render_atlas_eligible(
            "assets/aot-previous.png",
            256,
            256
        ));
        assert!(!stasis_dynload::hot_render_atlas_eligible(
            "assets/aot-candidate.png",
            256,
            256
        ));

        publish_committed_aot_hot_render_policy(
            TargetMode::AotProd,
            &SwapCommitStatus::Success,
            Some(&metadata),
        );
        assert!(stasis_dynload::hot_render_atlas_eligible(
            "assets/aot-candidate.png",
            256,
            256
        ));
        assert!(!stasis_dynload::hot_render_atlas_eligible(
            "assets/aot-previous.png",
            256,
            256
        ));
    }

    static REJECTING_HOOK_GLOBAL: std::sync::Mutex<stasis_dynload::StateName> =
        std::sync::Mutex::new(stasis_dynload::StateName::NONE);

    extern "C" fn mutating_rejecting_hook() {
        let name = *REJECTING_HOOK_GLOBAL.lock().expect("hook global");
        stasis_dynload::stasis_jit_global_i32_store(name, 99);
        stasis_dynload::stasis_jit_reject_code_swap();
    }

    fn process_env_lock() -> &'static std::sync::Mutex<()> {
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(|| std::sync::Mutex::new(()))
    }

    #[test]
    fn performance_hud_uses_additive_snapshot_and_excludes_present_wait() {
        for required in [
            "g_performance_hud_allowed && event.key.key == SDLK_F3",
            "stasis_host_performance_metrics_enabled",
            "stasis_host_set_performance_metrics",
            "g_perf_pending_guest_render_us",
            "stasis_host_get_latest_performance_metrics_v1",
            "frame_work_us",
            "present_wait_us",
            "stasis_perf_finish_render_sample(stasis_perf_elapsed_us(",
            "SDL_RenderDebugText",
            "g_ios_three_finger_latched",
        ] {
            assert!(
                STASIS_GRAPHICS_SOURCE.contains(required),
                "Windows performance HUD contract should contain {required}"
            );
        }
        assert!(STASIS_GRAPHICS_SOURCE.contains("host_started_counter"));
        assert!(STASIS_GRAPHICS_SOURCE.contains("g_perf_render_started_counter, host_finished"));
        let finger_up = STASIS_GRAPHICS_SOURCE
            .split_once("case SDL_EVENT_FINGER_UP:")
            .and_then(|(_, source)| source.split_once("default:").map(|(section, _)| section))
            .expect("finger-up event source section");
        let release_offset = finger_up
            .find("stasis_release_finger_slot(event.tfinger.fingerID)")
            .expect("finger-up should release its slot");
        let reset_offset = finger_up
            .find("stasis_ios_active_finger_count() < 3")
            .expect("finger-up should reset the iOS three-finger latch below three active fingers");
        assert!(
            release_offset < reset_offset,
            "finger-up must release its slot before checking the active-finger latch reset"
        );
        assert!(
            STASIS_GRAPHICS_SOURCE.contains(concat!(
                "if (g_performance_hud_allowed && stasis_ios_active_finger_count() >= 3 &&\n",
                "                        !g_ios_three_finger_latched)"
            )),
            "iOS three-finger latch should check HUD availability and the shared active-finger count"
        );
        assert!(
            !STASIS_GRAPHICS_SOURCE.contains(
                "case SDL_EVENT_FINGER_MOTION:\n                {\n                    int active_fingers"
            ),
            "iOS three-finger latch should not reset from motion events"
        );
        assert!(STASIS_PERFORMANCE_METRICS_HEADER.contains("STASIS_PERF_UNAVAILABLE"));
        assert!(STASIS_PERFORMANCE_METRICS_HEADER.contains("STASIS_PERF_METRICS_VERSION"));
        assert!(STASIS_PERFORMANCE_METRICS_HEADER.contains("size"));
        assert!(!STASIS_GRAPHICS_SOURCE.contains("N/A"));
        assert!(
            STASIS_RUNNER_SOURCE.contains("const int measure_hud = host_performance_metrics_enabled")
                && STASIS_RUNNER_SOURCE.contains("if (measure_hud) QueryPerformanceCounter")
                && STASIS_RUNNER_SOURCE.contains(
                    "if (measure_hud && host_set_performance_metrics)"
                ),
            "Windows AOT runner should only measure tick and render while the shared HUD is visible"
        );
    }

    fn with_env_var_set(key: &str, value: &str, f: impl FnOnce()) {
        let _lock = process_env_lock()
            .lock()
            .expect("process env lock should succeed");
        let old = std::env::var_os(key);
        std::env::set_var(key, value);
        f();
        if let Some(old) = old {
            std::env::set_var(key, old);
        } else {
            std::env::remove_var(key);
        }
    }

    fn input_pointer(
        id: i32,
        is_down: bool,
        went_down: bool,
        went_up: bool,
        x: f32,
        y: f32,
    ) -> PlayInputPointer {
        PlayInputPointer {
            id,
            is_down,
            went_down,
            went_up,
            x,
            y,
        }
    }

    #[test]
    fn initial_host_request_baseline_precedes_guest_main_and_apply() {
        use std::cell::{Cell, RefCell};

        let sequence = Cell::new(0);
        let baseline = Cell::new(-1);
        let phases = RefCell::new(Vec::new());
        let result = run_guest_main_with_initial_host_requests(
            || {
                phases.borrow_mut().push("init");
                baseline.set(sequence.get());
                Ok(())
            },
            || {
                phases.borrow_mut().push("main");
                sequence.set(1);
                Ok(0)
            },
            || {
                phases.borrow_mut().push("apply");
                assert_eq!(baseline.get(), 0);
                assert_eq!(sequence.get(), 1);
                Ok(())
            },
        )
        .expect("startup should succeed");

        assert_eq!(result, 0);
        assert_eq!(&*phases.borrow(), &["init", "main", "apply"]);

        let unix_source = STASIS_RUNNER_SOURCE.replace("\r\n", "\n");
        let baseline = unix_source
            .find("startup_host_bulk_init(startup_host_req_seq);")
            .expect("Unix packaged runner should capture the request baseline");
        let guest_main = unix_source[baseline..]
            .find("int result = entry();")
            .expect("Unix packaged runner should execute guest main")
            + baseline;
        let initial_rebind = unix_source[guest_main..]
            .find("&last_req_seq,\n            0);")
            .expect("initial Unix pointer binding must preserve the pre-main baseline")
            + guest_main;
        let initial_apply = unix_source[initial_rebind..]
            .find("host_bulk_apply_requests(host_req_seq")
            .expect("Unix packaged runner should apply main's request")
            + initial_rebind;
        assert!(
            baseline < guest_main && guest_main < initial_rebind && initial_rebind < initial_apply,
            "Unix packaged AOT must baseline before main and apply after binding"
        );
    }

    fn verify_window_request_log(actual: &[AppliedWindowRequest]) -> Result<(), String> {
        let expected = expected_window_requests();
        if actual == expected {
            Ok(())
        } else {
            Err(format!(
                "window request application order mismatch: expected {expected:?}, actual {actual:?}"
            ))
        }
    }

    fn compile_window_request_fixture(jit: &mut JitProcess) {
        let repository_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        jit.set_project_root(repository_root.to_string_lossy())
            .expect("set mailbox fixture project root");
        jit.upsert_file(
            "tests/stasis/seams/window_request_mailbox_probe.stasis",
            WINDOW_REQUEST_MAILBOX_FIXTURE,
        );
        jit.compile().expect("compile mailbox fixture");
    }

    #[test]
    fn stasis_window_requests_apply_once_after_pre_main_baseline() {
        let _global_guard = crate::jit_test_support::lock();
        use std::cell::RefCell;

        stasis_dynload::clear_registered_global_memory();
        stasis_dynload::clear_jit_i32_global_table();

        let jit = RefCell::new(JitProcess::new());
        compile_window_request_fixture(&mut jit.borrow_mut());
        let host = RefCell::new(RecordingWindowHost::default());

        let main_result = run_guest_main_with_initial_host_requests(
            || {
                host.borrow_mut().establish_baseline(&jit.borrow());
                Ok(())
            },
            || {
                jit.borrow_mut()
                    .execute_i32_noarg_by_name("main")
                    .map_err(|error| error.to_string())
            },
            || {
                host.borrow_mut().apply_pending(&jit.borrow());
                Ok(())
            },
        )
        .expect("run guest main with request boundary");
        assert_eq!(main_result, 0);

        for _ in 0..4 {
            host.borrow_mut().apply_pending(&jit.borrow());
            host.borrow_mut().apply_pending(&jit.borrow());
            assert_eq!(
                jit.borrow_mut()
                    .execute_i32_noarg_by_name("tick")
                    .expect("execute mailbox tick"),
                0
            );
        }
        host.borrow_mut().apply_pending(&jit.borrow());
        host.borrow_mut().apply_pending(&jit.borrow());
        verify_window_request_log(&host.borrow().applications).expect("ordered request log");

        let evidence_path = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))
            .join("seam-tests/it-005-window-request.json");
        fs::create_dir_all(evidence_path.parent().expect("evidence directory"))
            .expect("create evidence directory");
        fs::write(
            &evidence_path,
            format!(
                "{{\"schema\":\"stasis.seam_test.v1\",\"test\":\"IT-005\",\"fixture\":\"window-request-v1\",\"target\":\"{}-{}\",\"backend\":\"jit\",\"baseline\":0,\"events\":[[1,\"windowed\",960,540],[2,\"fullscreen\",960,540],[3,\"windowed\",1280,720],[4,\"windowed\",1280,720]],\"final_sequence\":4,\"final_mode\":\"windowed\",\"final_width\":1280,\"final_height\":720}}\n",
                std::env::consts::OS,
                std::env::consts::ARCH,
            ),
        )
        .expect("write window request evidence");
        drop(jit);
        stasis_dynload::clear_registered_global_memory();
        stasis_dynload::clear_jit_i32_global_table();

        let mut inverted_jit = JitProcess::new();
        compile_window_request_fixture(&mut inverted_jit);
        assert_eq!(
            inverted_jit
                .execute_i32_noarg_by_name("main")
                .expect("execute inverted guest main"),
            0
        );
        let mut inverted_host = RecordingWindowHost::default();
        inverted_host.establish_baseline(&inverted_jit);
        inverted_host.apply_pending(&inverted_jit);
        let inversion = verify_window_request_log(&inverted_host.applications)
            .expect_err("post-main baseline must lose main's request");
        assert!(
            inversion.contains("actual []"),
            "unexpected inversion: {inversion}"
        );
        drop(inverted_jit);
        stasis_dynload::clear_registered_global_memory();
        stasis_dynload::clear_jit_i32_global_table();
    }

    #[test]
    fn live_main_signature_error_names_the_required_signature() {
        let error =
            format_live_main_error("function 'main' is not i32-returning (type id 0)".to_string());
        assert!(error.contains("expected `function main(): i32`"));
        assert!(error.contains("not i32-returning"));
    }

    #[test]
    fn input_script_validates_order_pointer_bounds_and_transitions() {
        let out_of_order = PlayInputScriptDocument {
            version: 1,
            frames: vec![
                PlayInputFrame {
                    frame: 2,
                    pointers: vec![],
                },
                PlayInputFrame {
                    frame: 1,
                    pointers: vec![],
                },
            ],
        };
        assert!(validate_play_input_script(out_of_order)
            .expect_err("order should fail")
            .contains("strictly increasing"));

        let invalid_transition = PlayInputScriptDocument {
            version: 1,
            frames: vec![PlayInputFrame {
                frame: 1,
                pointers: vec![input_pointer(0, false, true, false, 1.0, 1.0)],
            }],
        };
        assert!(validate_play_input_script(invalid_transition)
            .expect_err("transition should fail")
            .contains("wentDown requires isDown=true"));
    }

    #[test]
    fn input_script_parses_documented_camel_case_json() {
        let source = r#"{
            "version": 1,
            "frames": [
                {"frame": 1, "pointers": [
                    {"id": 3, "isDown": true, "wentDown": true, "wentUp": false, "x": 90, "y": 60}
                ]},
                {"frame": 2, "pointers": [
                    {"id": 3, "isDown": false, "wentDown": false, "wentUp": true, "x": 90, "y": 60}
                ]}
            ]
        }"#;
        let document: PlayInputScriptDocument =
            serde_json::from_str(source).expect("documented JSON should parse");
        let timeline = validate_play_input_script(document).expect("document should validate");
        assert_eq!(timeline.frames.len(), 2);
        assert!(timeline.frames[0].pointers[0].is_down);
        assert!(timeline.frames[1].pointers[0].went_up);

        let unknown = r#"{"version": 1, "frames": [], "extra": true}"#;
        assert!(serde_json::from_str::<PlayInputScriptDocument>(unknown).is_err());
    }

    #[test]
    fn input_script_rejects_resource_and_pointer_bounds() {
        assert!(validate_play_input_script_size(PLAY_INPUT_MAX_FILE_BYTES).is_ok());
        assert!(
            validate_play_input_script_size(PLAY_INPUT_MAX_FILE_BYTES + 1)
                .expect_err("oversized script should fail")
                .contains("too large")
        );

        let too_many_frames = PlayInputScriptDocument {
            version: 1,
            frames: vec![
                PlayInputFrame {
                    frame: 1,
                    pointers: vec![],
                };
                PLAY_INPUT_MAX_FRAMES + 1
            ],
        };
        assert!(validate_play_input_script(too_many_frames)
            .expect_err("frame bound should fail")
            .contains("too many frames"));

        let too_many_pointers = PlayInputScriptDocument {
            version: 1,
            frames: vec![PlayInputFrame {
                frame: 1,
                pointers: (0..=PLAY_INPUT_MAX_POINTERS)
                    .map(|id| input_pointer(id as i32, false, false, false, 1.0, 1.0))
                    .collect(),
            }],
        };
        assert!(validate_play_input_script(too_many_pointers)
            .expect_err("pointer bound should fail")
            .contains("too many pointers"));
    }

    #[test]
    fn input_script_rejects_duplicate_ids_bad_coordinates_and_short_tick_limits() {
        let unsupported = PlayInputScriptDocument {
            version: 2,
            frames: vec![],
        };
        assert!(validate_play_input_script(unsupported)
            .expect_err("version should fail")
            .contains("unsupported input-script version"));

        for (name, pointers, expected) in [
            (
                "duplicate",
                vec![
                    input_pointer(2, false, false, false, 1.0, 1.0),
                    input_pointer(2, false, false, false, 2.0, 2.0),
                ],
                "duplicate pointer id",
            ),
            (
                "negative id",
                vec![input_pointer(-1, false, false, false, 1.0, 1.0)],
                "id must be non-negative",
            ),
            (
                "negative",
                vec![input_pointer(2, false, false, false, -1.0, 1.0)],
                "finite and non-negative",
            ),
            (
                "nonfinite",
                vec![input_pointer(2, false, false, false, f32::NAN, 1.0)],
                "finite and non-negative",
            ),
        ] {
            let document = PlayInputScriptDocument {
                version: 1,
                frames: vec![PlayInputFrame { frame: 3, pointers }],
            };
            let error = validate_play_input_script(document).expect_err(name);
            assert!(error.contains(expected), "{name}: {error}");
        }

        let timeline = validate_play_input_script(PlayInputScriptDocument {
            version: 1,
            frames: vec![PlayInputFrame {
                frame: 3,
                pointers: vec![],
            }],
        })
        .expect("timeline should validate");
        assert!(validate_play_input_script_ticks(Some(2), &timeline)
            .expect_err("short max_ticks should fail")
            .contains("max_ticks"));
    }

    #[test]
    fn input_script_rejects_pointer_outside_current_viewport() {
        let document = PlayInputScriptDocument {
            version: 1,
            frames: vec![PlayInputFrame {
                frame: 1,
                pointers: vec![input_pointer(0, false, false, false, 181.0, 60.0)],
            }],
        };
        let mut timeline = validate_play_input_script(document).expect("valid static bounds");
        let mut host_i32 = vec![0; 768];
        let mut host_f32 = vec![0.0; 64];
        host_f32[HOST_F_LOGICAL_W] = 180.0;
        host_f32[HOST_F_LOGICAL_H] = 120.0;
        assert!(
            apply_play_input_frame(&mut timeline, 1, &mut host_i32, &mut host_f32)
                .expect_err("viewport bound should fail")
                .contains("outside the 180x120 viewport")
        );
    }

    #[test]
    fn input_script_uses_logical_dimensions_from_first_snapshot() {
        let document = PlayInputScriptDocument {
            version: 1,
            frames: vec![PlayInputFrame {
                frame: 1,
                pointers: vec![input_pointer(0, true, true, false, 180.0, 360.0)],
            }],
        };
        let mut timeline = validate_play_input_script(document).expect("valid script");
        let mut host_i32 = vec![0; 768];
        let mut host_f32 = vec![0.0; 64];
        host_f32[HOST_F_LOGICAL_W] = 360.0;
        host_f32[HOST_F_LOGICAL_H] = 720.0;

        apply_play_input_frame(&mut timeline, 1, &mut host_i32, &mut host_f32)
            .expect("logical dimensions should accept first-frame input");
        assert_eq!(host_f32[4], 0.5);
        assert_eq!(host_f32[5], 0.5);
    }

    #[test]
    fn input_script_overrides_host_pointer_and_clears_edge_flags() {
        let document = PlayInputScriptDocument {
            version: 1,
            frames: vec![PlayInputFrame {
                frame: 1,
                pointers: vec![input_pointer(7, true, true, false, 90.0, 60.0)],
            }],
        };
        let mut timeline = validate_play_input_script(document).expect("valid script");
        let mut host_i32 = vec![99; 768];
        let mut host_f32 = vec![99.0; 64];
        host_f32[HOST_F_LOGICAL_W] = 180.0;
        host_f32[HOST_F_LOGICAL_H] = 120.0;

        apply_play_input_frame(&mut timeline, 1, &mut host_i32, &mut host_f32).expect("frame one");
        assert_eq!(host_i32[HOST_I_POINTER_COUNT], 1);
        assert_eq!(host_i32[HOST_I_POINTER_BASE], 7);
        assert_eq!(host_i32[HOST_I_POINTER_BASE + 1], 1);
        assert_eq!(host_i32[HOST_I_POINTER_BASE + 2], 1);
        assert_eq!(host_f32[4], 0.5);
        assert_eq!(host_f32[5], 0.5);

        apply_play_input_frame(&mut timeline, 2, &mut host_i32, &mut host_f32)
            .expect("unscripted frame");
        assert_eq!(host_i32[HOST_I_POINTER_BASE + 1], 1);
        assert_eq!(host_i32[HOST_I_POINTER_BASE + 2], 0);
        assert_eq!(host_i32[HOST_I_POINTER_BASE + 3], 0);
        assert_eq!(host_f32[2], 0.0);
        assert_eq!(host_f32[3], 0.0);
    }

    #[test]
    fn sprite_runtime_clamps_initial_sprite_growth_to_configured_limit() {
        assert!(
            STASIS_GRAPHICS_SOURCE.contains("if (min_capacity > limit)")
                && STASIS_GRAPHICS_SOURCE.contains(
                    "clamp_i32(SPRITE_TABLE_INITIAL_CAPACITY, 1, limit)"
                ),
            "runtime sprite allocation should clamp the initial growth step to STASIS_GFX_MAX_SPRITES"
        );
    }

    #[test]
    fn graphics_runtime_presents_asset_free_loading_on_sdl() {
        let graphics_source = STASIS_GRAPHICS_SOURCE.replace("\r\n", "\n");
        for required in [
            "static void stasis_present_gpu_loading(void)",
            "SDL_RenderPresent(g_renderer);",
        ] {
            assert!(
                graphics_source.contains(required),
                "shared graphics loading screen should contain {required}"
            );
        }
        assert_eq!(
            graphics_source
                .matches("stasis_present_gpu_loading();")
                .count(),
            3,
            "loading should be invoked at startup and both real SDL reset events"
        );
        assert!(
            graphics_source.contains("SDL_PumpEvents();\n    stasis_present_gpu_loading();"),
            "the native renderer must pump initial window messages before presenting loading"
        );
        assert!(
            STASIS_GRAPHICS_SOURCE.contains("stasis_graphics_runtime_abi_version(void)"),
            "the graphics DLL must expose an explicit compatibility boundary"
        );
        assert!(
            STASIS_GRAPHICS_SOURCE.contains("stasis_graphics_release_id(void)"),
            "the graphics DLL must expose its immutable toolchain release identity"
        );
        assert!(
            STASIS_RUNNER_SOURCE.contains("stasis_set_asset_root(exe_dir)")
                && STASIS_RUNNER_SOURCE.contains("set_graphics_asset_root(launcher_asset_root)")
                && STASIS_RUNNER_SOURCE.contains("stasis_set_packaged_graphics_path(exe_dir)")
                && STASIS_RUNNER_SOURCE.contains("incompatible stasis_graphics.dll"),
            "generated launchers must anchor packaged assets and reject mismatched graphics DLLs"
        );
        assert!(
            STASIS_RUNNER_SOURCE.contains("\"%s\\\\app\", exe_dir")
                && STASIS_RUNNER_SOURCE.contains("\"%s\\\\%s.launch\", payload_dir, exe_name")
                && STASIS_RUNNER_SOURCE.contains("strncpy(exe_dir, payload_dir")
                && STASIS_RUNNER_SOURCE.contains("\"%s\\\\%s\", exe_dir, dll_out")
                && STASIS_RUNNER_SOURCE.contains("stasis_path_dirname(dll_path, program_dir"),
            "Windows root launchers must resolve and anchor their nested app payload"
        );
        assert!(
            STASIS_RUNNER_SOURCE.contains("strncmp(out, \"\\\\\\\\?\\\\UNC\\\\\", 8)")
                && STASIS_RUNNER_SOURCE.contains("strncmp(out, \"\\\\\\\\?\\\\\", 4)"),
            "Windows launchers must normalize extended drive and UNC paths before asset loading"
        );
    }

    #[test]
    fn sdl_frame_start_clears_the_logical_canvas() {
        let graphics_source = STASIS_GRAPHICS_SOURCE.replace("\r\n", "\n");
        let clear_start = graphics_source
            .find("STASIS_EXPORT void stasis_clear(")
            .expect("SDL frame-start clear helper");
        let clear_body = graphics_source[clear_start..]
            .split_once("\n}\n")
            .map(|(body, _)| body)
            .expect("complete SDL frame-start clear helper");
        assert!(clear_body.contains("SDL_RenderClear(g_renderer)"));
        assert!(clear_body.contains("SDL_RenderFillRect(g_renderer, &logical_canvas)"));
    }

    #[test]
    fn desktop_runtime_uses_physical_drawable_pixels_at_monitor_density() {
        assert!(
            STASIS_GRAPHICS_SOURCE.contains("SDL_WINDOW_HIGH_PIXEL_DENSITY")
                && STASIS_GRAPHICS_SOURCE
                    .contains("SDL_GetRenderOutputSize(g_renderer, &drawable_w, &drawable_h)")
                && !STASIS_GRAPHICS_SOURCE.contains("SDL_GetWindowSizeInPixels("),
            "SDL3 runtime should request high-density windows and sample the renderer output"
        );
        assert!(
            !STASIS_GRAPHICS_SOURCE.contains("stasis_renderer_lifecycle_surface_changed("),
            "SDL3 window metric events must not invalidate renderer-owned textures"
        );
        let graphics_source = STASIS_GRAPHICS_SOURCE.replace("\r\n", "\n");
        let sync_start = graphics_source
            .find("static void stasis_sync_display_metrics(void) {")
            .expect("display metric synchronization helper");
        let sync_end = graphics_source[sync_start..]
            .find("static void stasis_window_to_logical(")
            .expect("display metric synchronization boundary")
            + sync_start;
        let sync_source = &graphics_source[sync_start..sync_end];
        assert!(
            sync_source.contains("SDL_GetRenderOutputSize(g_renderer, &drawable_w, &drawable_h)"),
            "SDL renderer metrics must sample the complete physical backing"
        );
        assert!(
            !sync_source.contains("SDL_GetCurrentRenderOutputSize("),
            "logical-presentation-adjusted output can be stale during a canvas transition"
        );
        let preparation_key = sync_source
            .find("const StasisDisplayPreparationScale next_preparation_scale =")
            .expect("exact resource preparation scale key");
        let density_change = sync_source
            .find("stasis_display_preparation_scale_changed(")
            .expect("exact preparation key comparison");
        let density_dirty = sync_source
            .find("stasis_mark_density_resources_dirty();")
            .expect("density resource invalidation");
        assert!(
            preparation_key < density_change && density_change < density_dirty,
            "the exact bounded preparation key must drive density invalidation"
        );
        let dirty_start = graphics_source
            .find("static void stasis_mark_density_resources_dirty(void) {")
            .expect("density invalidation helper");
        let dirty_end = graphics_source[dirty_start..]
            .find("static int stasis_current_scaled_extent(")
            .expect("density invalidation helper boundary")
            + dirty_start;
        let dirty_source = &graphics_source[dirty_start..dirty_end];
        assert!(
            dirty_source.contains("g_sprites[i].needs_reraster = 1;")
                && dirty_source.contains("g_fonts[i].needs_reraster = 1;"),
            "an exact preparation key change must invalidate existing sprites and fonts"
        );
        assert!(
            STASIS_GRAPHICS_SOURCE.contains(
                "Stasis resource preparation: kind=sprite event=%s status=%s handle=%d path=%s logical=%dx%d required=%dx%d prepared=%dx%d source=%dx%d source_bytes=%llu decoded_bytes=%llu prepared_bytes=%llu density_generation=%d"
            ) && STASIS_GRAPHICS_SOURCE.contains(
                "Stasis resource preparation: kind=font event=%s handle=%d path=%s logical_size=%d raster_size=%d atlas=%dx%d source_bytes=%llu density_generation=%d"
            ),
            "opt-in receipts must expose current sprite and font preparations at one density generation"
        );
        assert!(
            STASIS_GRAPHICS_SOURCE
                .contains("if (!gfx_should_log_sprite_loads() || !entry) return;")
                && STASIS_GRAPHICS_SOURCE
                    .contains("if (!gfx_should_log_sprite_loads() || !font) return;"),
            "resource preparation receipts must remain behind STASIS_GFX_LOG_SPRITES"
        );
        assert!(
            STASIS_GRAPHICS_SOURCE
                .contains("stasis_log_sprite_preparation(e, path, replaces_existing);")
                && STASIS_GRAPHICS_SOURCE
                    .contains("stasis_log_font_preparation(font, replaces_existing);"),
            "successful replacements must publish current preparation receipts"
        );
        assert!(
            STASIS_GRAPHICS_SOURCE.contains("stasis_display_font_scaled_extent_for_backing(")
                && STASIS_GRAPHICS_SOURCE.contains("g_display_metrics.logical_w,")
                && STASIS_GRAPHICS_SOURCE
                    .contains("(int)g_display_metrics.drawable_viewport.w,")
                && STASIS_GRAPHICS_SOURCE
                    .contains("(int)g_display_metrics.drawable_viewport.h);")
                && STASIS_GRAPHICS_SOURCE.contains("stasis_display_font_logical_scale("),
            "font preparation must cover the exact text viewport and normalize the rounded raster extent"
        );
        let capture_start = graphics_source
            .find("static int stasis_gfx_dump_image(")
            .expect("framebuffer capture helper");
        let capture_end = graphics_source[capture_start..]
            .find("STASIS_EXPORT int stasis_gfx_dump_bmp(")
            .expect("framebuffer capture helper boundary")
            + capture_start;
        let capture_source = &graphics_source[capture_start..capture_end];
        assert!(
            capture_source.contains("SDL_RenderReadPixels(g_renderer, NULL)")
                && capture_source.contains("SDL_ConvertSurface(readback, SDL_PIXELFORMAT_BGRA32)")
                && capture_source.contains("int w = bgra ? bgra->w : 0;")
                && capture_source.contains("int h = bgra ? bgra->h : 0;"),
            "ordinary capture dimensions must come from the converted SDL readback surface"
        );
        assert!(
            capture_source.contains("w != g_recording_width || h != g_recording_height")
                && capture_source
                    .contains("recording readback dimensions mismatch: got=%dx%d expected=%dx%d"),
            "fixed recording targets must reject readbacks outside their configured extent"
        );
        assert!(
            STASIS_GRAPHICS_SOURCE
                .contains("display_scale=%.3f display_generation=%d density_generation=%d"),
            "desktop presentation receipts must join display and density generations"
        );
        assert!(
            STASIS_GRAPHICS_SOURCE.contains("SDL_GetWindowDisplayScale(g_window)")
                && STASIS_GRAPHICS_SOURCE.contains("SDL_GetDisplayContentScale(")
                && STASIS_GRAPHICS_SOURCE.contains("SDL_EVENT_WINDOW_DISPLAY_SCALE_CHANGED")
                && STASIS_GRAPHICS_SOURCE.contains("stasis_apply_x11_window_scale(0);")
                && STASIS_GRAPHICS_SOURCE
                    .contains("stasis_display_scaled_window_extent(width, display_scale)"),
            "X11 content scale must size the physical window on the shared desktop path"
        );
        assert!(
            STASIS_RUNTIME_CMAKE
                .contains("target_sources(stasis_runner PRIVATE stasis_runner.manifest)"),
            "the DPI-aware manifest must be embedded in the Windows host executable"
        );
        for required in [
            "<dpiAware xmlns=\"http://schemas.microsoft.com/SMI/2005/WindowsSettings\">true/pm</dpiAware>",
            "<dpiAwareness xmlns=\"http://schemas.microsoft.com/SMI/2016/WindowsSettings\">PerMonitorV2, PerMonitor</dpiAwareness>",
        ] {
            assert!(
                STASIS_RUNNER_MANIFEST.contains(required),
                "Windows runner manifest should contain {required}"
            );
        }
    }

    #[test]
    fn desktop_runtime_starts_maximized_in_the_window_manager_work_area() {
        let graphics_source = STASIS_GRAPHICS_SOURCE.replace("\r\n", "\n");
        let mobile_fullscreen = graphics_source
            .find("window_flags |= SDL_WINDOW_FULLSCREEN;\n#else")
            .expect("mobile window creation should retain its fullscreen policy");
        let desktop_maximized = graphics_source
            .find("window_flags |= SDL_WINDOW_MAXIMIZED;")
            .expect("desktop window creation should request a maximized window");
        let scale_control_guard = graphics_source[..desktop_maximized]
            .rfind("if (!g_recording_presentation && !g_x11_scale_controlled_window) {")
            .expect("desktop maximization should exclude explicit X11 scale control");
        let platform_guard_end = graphics_source[desktop_maximized..]
            .find("#endif")
            .expect("desktop window policy should remain platform guarded")
            + desktop_maximized;

        assert!(
            mobile_fullscreen < desktop_maximized && desktop_maximized < platform_guard_end,
            "desktop maximization must be the non-mobile branch of window creation"
        );
        assert!(
            mobile_fullscreen < scale_control_guard && scale_control_guard < desktop_maximized,
            "ordinary desktop launch should maximize unless explicit X11 scale control owns a windowed backing"
        );
    }

    #[test]
    fn explicit_x11_scale_control_owns_a_windowed_launch() {
        let graphics_source = STASIS_GRAPHICS_SOURCE.replace("\r\n", "\n");
        for required in [
            "SDL_VIDEO_X11_SCALING_FACTOR",
            "stasis_display_scale_control_is_valid(",
            "g_x11_scale_controlled_window = stasis_x11_scale_controlled_launch();",
            "if (!g_recording_presentation && !g_x11_scale_controlled_window)",
            "if (g_x11_scale_controlled_window) {\n        maximized = 0;",
            "stasis_apply_x11_window_scale(1);",
        ] {
            assert!(
                graphics_source.contains(required),
                "scale-controlled X11 launch should contain {required}"
            );
        }
    }

    #[test]
    fn explicit_window_size_request_restores_the_desktop_window() {
        let graphics_source = STASIS_GRAPHICS_SOURCE.replace("\r\n", "\n");
        let resize_start = graphics_source
            .find("STASIS_EXPORT void stasis_set_window_size(int width, int height) {")
            .expect("graphics runtime should expose window resizing");
        let resize_end = graphics_source[resize_start..]
            .find("\nSTASIS_EXPORT int stasis_set_maximized(int maximized) {")
            .expect("window resizing should end before maximized presentation control")
            + resize_start;
        let resize_source = &graphics_source[resize_start..resize_end];
        let restore = resize_source
            .find("if (!SDL_RestoreWindow(g_window)) {")
            .expect("an explicit size should restore a maximized or minimized window");

        let windows_restore_wait = resize_source[restore..]
            .find("if (!stasis_wait_for_window_restore()) {")
            .map(|offset| offset + restore)
            .expect("Windows must wait for the restored state before resizing");
        let windows_extent = resize_source
            .find("if (!stasis_apply_windows_windowed_extent(width, height)) {")
            .expect("Windows must verify the explicit physical window extent");
        let retained_logical_size = resize_source[windows_extent..]
            .find("stasis_set_logical_size(width, height);")
            .map(|offset| offset + windows_extent)
            .expect("successful physical resize should update the retained logical size");

        let windows_extent_start = graphics_source
            .find("static int stasis_apply_windows_windowed_extent(int width, int height) {")
            .expect("Windows physical extent helper");
        let windows_extent_end = graphics_source[windows_extent_start..]
            .find("#endif")
            .expect("Windows physical extent helper boundary")
            + windows_extent_start;
        let windows_extent_source = &graphics_source[windows_extent_start..windows_extent_end];
        assert!(
            windows_extent_source
                .contains("SDL_GetWindowSize(g_window, &actual_width, &actual_height);")
                && windows_extent_source
                    .contains("actual_width == width && actual_height == height"),
            "Windows must read back and verify the requested physical window extent"
        );

        let non_windows_restore_sync = resize_source[restore..]
            .find("#else\n        SDL_SyncWindow(g_window);")
            .map(|offset| offset + restore)
            .expect("non-Windows restore should synchronize before resizing");
        let x11_resize = resize_source
            .find("stasis_apply_x11_window_scale(1);")
            .expect("an explicit size should apply the platform-owned X11 window scale");

        let scaled_resize_start = graphics_source
            .find("static void stasis_apply_x11_window_scale(int explicit_window_request) {")
            .expect("X11 window scale helper");
        let scaled_resize_end = graphics_source[scaled_resize_start..]
            .find("static void stasis_query_available_presentation(")
            .expect("X11 window scale helper boundary")
            + scaled_resize_start;
        let scaled_resize_source = &graphics_source[scaled_resize_start..scaled_resize_end];
        assert!(
            scaled_resize_source.contains("SDL_SetWindowSize(")
                && scaled_resize_source.contains("stasis_display_should_apply_windowed_extent(")
                && scaled_resize_source
                    .contains("stasis_display_scaled_window_extent(g_window_width, scale)")
                && scaled_resize_source
                    .contains("stasis_display_scaled_window_extent(g_window_height, scale)"),
            "platform-owned resize must apply bounded scaled extents to the physical window"
        );

        assert!(
            resize_source.contains("stasis_apply_x11_window_scale(1);")
                && STASIS_GRAPHICS_SOURCE.contains(
                    "stasis_apply_x11_window_scale(0);"
                ),
            "explicit window requests must override stale restored flags without letting display-scale events resize a maximized surface"
        );

        assert!(
            restore < windows_restore_wait
                && windows_restore_wait < windows_extent
                && windows_extent < retained_logical_size,
            "Windows must wait for restore and verify the physical extent before retaining the logical size"
        );
        assert!(
            restore < non_windows_restore_sync && non_windows_restore_sync < x11_resize,
            "non-Windows desktop restore must synchronize before applying an explicit X11 window size"
        );
    }

    #[test]
    fn maximized_request_preserves_logical_canvas_and_uses_distinct_host_mode() {
        assert!(
            STASIS_WINDOW_REQUEST_STDLIB.contains("const HOST_REQ_FLAG_MAXIMIZED: i32 = 4;")
                && STASIS_WINDOW_REQUEST_STDLIB
                    .contains("function host_request_maximized(enabled: i32): void")
                && STASIS_WINDOW_REQUEST_STDLIB.contains(
                    "function host_request_maximized_canvas(width: i32, height: i32): void"
                )
                && STASIS_GRAPHICS_STDLIB.contains("function set_maximized(enabled: i32): i32")
                && STASIS_GRAPHICS_STDLIB
                    .contains("function set_maximized_canvas(width: i32, height: i32): i32"),
            "stdlib should expose a first-class maximized presentation request"
        );

        let maximize_start = STASIS_GRAPHICS_SOURCE
            .find("STASIS_EXPORT int stasis_set_maximized(int maximized) {")
            .expect("graphics runtime should expose maximized presentation");
        let maximize_end = STASIS_GRAPHICS_SOURCE[maximize_start..]
            .find("STASIS_EXPORT int stasis_set_fullscreen(int fullscreen) {")
            .expect("maximized presentation should precede fullscreen control")
            + maximize_start;
        let maximize_source = &STASIS_GRAPHICS_SOURCE[maximize_start..maximize_end];
        assert!(
            maximize_source.contains("SDL_MaximizeWindow(g_window)")
                && maximize_source.contains("SDL_RestoreWindow(g_window)")
                && !maximize_source.contains("SDL_SetWindowSize("),
            "maximizing must change presentation without replacing logical dimensions"
        );

        let apply_start = STASIS_GRAPHICS_SOURCE
            .find("STASIS_EXPORT void stasis_host_bulk_apply_requests(")
            .expect("graphics runtime should apply the shared request mailbox");
        let apply_end = STASIS_GRAPHICS_SOURCE[apply_start..]
            .find("STASIS_EXPORT void stasis_host_set_performance_metrics(")
            .expect("request application should precede performance metrics")
            + apply_start;
        let apply_source = &STASIS_GRAPHICS_SOURCE[apply_start..apply_end];
        assert!(
            apply_source.contains("const int32_t HOST_REQ_FLAG_MAXIMIZED = 4;")
                && STASIS_GRAPHICS_SOURCE.contains(
                    "#if defined(SDL_PLATFORM_IOS) || defined(__IPHONEOS__)"
                )
                && STASIS_GRAPHICS_SOURCE.contains("#define STASIS_PLATFORM_IOS 1")
                && apply_source
                    .contains("#if !defined(__ANDROID__) && !defined(STASIS_PLATFORM_IOS)")
                && apply_source.contains(
                    "stasis_set_logical_size(*host_req_window_w_px, *host_req_window_h_px);"
                )
                && apply_source.contains("(void)stasis_set_maximized(1);"),
            "JIT and AOT bulk hosts should preserve mobile fullscreen and apply one logical-size-preserving maximized mode"
        );
        assert!(
            STASIS_GRAPHICS_EXPORTS.contains("stasis_set_maximized")
                && STASIS_RUNNER_SOURCE.contains("else if ((flags & 4) != 0 && set_maximized)"),
            "exported and fallback runner contracts should recognize maximized mode"
        );
    }

    #[test]
    fn canvas_request_changes_logical_size_without_changing_window_mode() {
        assert!(
            STASIS_WINDOW_REQUEST_STDLIB.contains("const HOST_REQ_FLAG_CANVAS: i32 = 8;")
                && STASIS_WINDOW_REQUEST_STDLIB
                    .contains("function host_request_canvas(width: i32, height: i32): void")
                && STASIS_GRAPHICS_STDLIB
                    .contains("function @inline set_canvas_size(width: i32, height: i32): void")
        );
        let apply_start = STASIS_GRAPHICS_SOURCE
            .find("else if ((flags & HOST_REQ_FLAG_CANVAS) != 0)")
            .expect("canvas-only request should have its own host branch");
        let apply_end = STASIS_GRAPHICS_SOURCE[apply_start..]
            .find("STASIS_EXPORT void stasis_host_set_performance_metrics(")
            .expect("request branch should precede performance metrics")
            + apply_start;
        let canvas_source = &STASIS_GRAPHICS_SOURCE[apply_start..apply_end];
        assert!(
            canvas_source.contains("stasis_set_logical_size(")
                && canvas_source.contains("stasis_sync_display_metrics();")
                && !canvas_source.contains("stasis_set_window_size(")
                && !canvas_source.contains("stasis_set_maximized(")
                && !canvas_source.contains("stasis_set_fullscreen(")
        );
    }

    #[test]
    fn macos_runner_is_packaged_for_retina_drawables() {
        let runner_plist = STASIS_RUNNER_MACOS_PLIST.replace("\r\n", "\n");
        for required in [
            "MACOSX_BUNDLE TRUE",
            "MACOSX_BUNDLE_INFO_PLIST \"${CMAKE_CURRENT_SOURCE_DIR}/stasis_runner_macos.plist.in\"",
        ] {
            assert!(
                STASIS_RUNTIME_CMAKE.contains(required),
                "macOS runner build should contain {required}"
            );
        }
        assert!(
            runner_plist.contains("<key>NSHighResolutionCapable</key>\n    <true/>"),
            "macOS runner bundle must opt into Retina backing pixels"
        );
    }

    #[test]
    fn mobile_runtime_uses_fixed_entries_and_sdl_only_static_target() {
        let graphics_source = STASIS_GRAPHICS_SOURCE.replace("\r\n", "\n");
        for required in [
            "typedef void (*StasisMobileBindEntry)(void)",
            "typedef int32_t (*StasisMobileI32Entry)(void)",
            "StasisMobileBindEntry bind_runtime_entry",
            "StasisMobileI32Entry main_entry",
            "StasisMobileI32Entry tick_entry",
            "StasisMobileI32Entry render_entry",
            "stasis_mobile_runtime_last_entry_result(void)",
            "stasis_mobile_runtime_last_entry(void)",
            "STASIS_MOBILE_RUNTIME_ABI_VERSION 2",
            "STASIS_MOBILE_RUNTIME_ENTRY_MAIN = 1",
            "STASIS_MOBILE_RUNTIME_ENTRY_TICK = 2",
            "STASIS_MOBILE_RUNTIME_ENTRY_RENDER = 3",
        ] {
            assert!(
                STASIS_MOBILE_RUNTIME_HEADER.contains(required),
                "mobile runtime ABI should contain {required}"
            );
        }
        for required in [
            "runtime_state.entries.bind_runtime_entry()",
            "runtime_state.entries.main_entry()",
            "runtime_state.entries.tick_entry()",
            "runtime_state.entries.render_entry()",
            "runtime_state.last_entry = STASIS_MOBILE_RUNTIME_ENTRY_MAIN",
            "runtime_state.last_entry = STASIS_MOBILE_RUNTIME_ENTRY_TICK",
            "runtime_state.last_entry = STASIS_MOBILE_RUNTIME_ENTRY_RENDER",
            "runtime_state.last_entry_result != 0",
            "stasis_should_quit()",
            "stasis_mobile_poll_events()",
            "stasis_mobile_set_paused(runtime_state.paused)",
            "void stasis_mobile_runtime_shutdown(void)",
        ] {
            assert!(
                STASIS_MOBILE_RUNTIME_SOURCE.contains(required),
                "mobile lifecycle should contain {required}"
            );
        }
        assert!(
            STASIS_RUNTIME_CMAKE.contains("${target} STATIC")
                && STASIS_RUNTIME_CMAKE.contains("configure_stasis_target(${target} ON)"),
            "mobile targets should be static and exclude the SDL desktop main shim"
        );
        assert!(
            graphics_source.contains("stasis_storage_load_i32")
                && graphics_source.contains("stasis_storage_save_i32")
                && !STASIS_RUNTIME_CMAKE
                    .contains("stasis_mobile_aot_runtime.c\n        stasis_platform_storage.c")
                && !STASIS_MOBILE_MAIN_SOURCE.contains("stasis_storage_set_root"),
            "graphical mobile packages must use the single SDL preference host"
        );
        assert!(
            graphics_source.contains("#if defined(__ANDROID__)\n    written = snprintf(path, capacity, \"%s%s\", root, scope);")
                && graphics_source.contains("\"%s%s/%s.%s\", root, scope, key, extension"),
            "Android storage must add the validated scope below the app-private SDL preference root"
        );
        assert!(
            !STASIS_MOBILE_RUNTIME_SOURCE.contains("stasis_dynload")
                && !STASIS_MOBILE_RUNTIME_SOURCE.contains("on_code_swap")
                && !STASIS_MOBILE_RUNTIME_SOURCE.contains("stasis_runner"),
            "mobile runtime must not acquire desktop loader or hot-swap dependencies"
        );
        assert!(
            graphics_source.contains("SDL_DestroyRenderer(g_renderer);")
                && graphics_source.contains("g_renderer = NULL;")
                && graphics_source.contains("g_window = NULL;"),
            "mobile lifecycle cleanup should support safe shutdown and initialization retry"
        );
        assert!(
            graphics_source.contains("STASIS_EXPORT int stasis_mobile_poll_events(void)")
                && graphics_source.contains("SDL_PauseAudioStreamDevice(g_audio_stream)"),
            "mobile pause should continue polling events and pause the audio device"
        );
        for required in [
            "static void stasis_present_gpu_loading(void)",
            "Stasis renderer loading screen presented",
            "stasis_renderer_lifecycle_resume(&g_resource_lifecycle);",
        ] {
            assert!(
                graphics_source.contains(required),
                "mobile renderer lifecycle should contain {required}"
            );
        }
        assert!(
            !graphics_source.contains(
                "stasis_renderer_lifecycle_resume(&g_resource_lifecycle);\n                    stasis_invalidate_renderer_resources(0);"
            ),
            "ordinary foreground resume must not invalidate a surviving SDL renderer"
        );
    }

    #[test]
    fn shipping_renderers_share_one_versioned_sdl_command_process() {
        let runtime_cmake = STASIS_RUNTIME_CMAKE.replace("\r\n", "\n");
        for required in [
            "STASIS_RENDER_MAGIC 0x47584631",
            "STASIS_RENDER_VERSION 8",
            "STASIS_RENDER_TRACE_VERSION 8",
            "STASIS_RENDER_I_ORDER_BASE",
            "STASIS_RENDER_I_RECT_COUNT",
            "STASIS_RENDER_MAX_ORDER",
            "STASIS_RENDER_ORDER_RECT",
            "STASIS_RENDER_ORDER_CLIP_PUSH",
            "STASIS_RENDER_ORDER_CLIP_POP",
            "STASIS_RENDER_SPRITE_F32_STRIDE 13",
            "STASIS_RENDER_I32_COUNT",
            "STASIS_RENDER_F32_COUNT",
            "stasis_render_validate",
            "stasis_render_validation_name",
            "stasis_render_is_valid",
            "stasis_render_trace",
        ] {
            assert!(
                STASIS_RENDER_CONTRACT_HEADER.contains(required),
                "shared renderer contract should contain {required}"
            );
        }
        assert!(
            runtime_cmake.contains("Build pinned SDL3 and SDL3_image into the graphics runtime")
                && !runtime_cmake.contains("GLEW")
                && !runtime_cmake.contains("OpenGL"),
            "native runtime configuration should expose only the canonical SDL backend"
        );
        assert!(
            STASIS_GRAPHICS_SOURCE.contains("stasis_render_validate(cmd_i32, cmd_f32)")
                && STASIS_GRAPHICS_SOURCE.contains("STASIS_RENDER_FLAG_PRESENT")
                && STASIS_GRAPHICS_SOURCE.contains("SDL_SetDefaultTextureScaleMode(")
                && STASIS_GRAPHICS_SOURCE.contains("SDL_SetRenderClipRect(g_renderer, NULL)")
                && STASIS_GRAPHICS_SOURCE.contains("if (a < 0) a = 0;")
                && STASIS_GRAPHICS_SOURCE.contains("if (a > 255) a = 255;")
                && STASIS_GRAPHICS_SOURCE.contains("SDL_BLENDMODE_BLEND")
                && STASIS_GRAPHICS_SOURCE.contains("SDL_RenderTextureRotated")
                && STASIS_GRAPHICS_SOURCE.contains("STASIS_PARITY_CAPTURE_STAGE")
                && STASIS_GRAPHICS_SOURCE.contains("Stasis parity capture: stage=%s"),
            "desktop and mobile should enter the shared versioned command interpreter"
        );
        assert!(
            STASIS_MOBILE_RUNTIME_SOURCE.contains("STASIS_RENDER_I32_COUNT")
                && STASIS_MOBILE_RUNTIME_SOURCE.contains("stasis_gfx_submit_u8("),
            "mobile AOT should bind and submit the same command representation"
        );
    }

    #[test]
    fn sdl_cached_text_batches_glyphs_without_crossing_text_run_order() {
        let start = STASIS_GRAPHICS_SOURCE
            .find("static void stasis_draw_cached_text_sdl(")
            .expect("cached SDL text batch helper");
        let end = STASIS_GRAPHICS_SOURCE[start..]
            .find("/* Cache a text run")
            .map(|offset| start + offset)
            .expect("cached text helper boundary");
        let helper = &STASIS_GRAPHICS_SOURCE[start..end];
        assert!(helper.contains("SDL_RenderGeometry("));
        assert!(helper.contains("STASIS_TEXT_GEOMETRY_BATCH_QUADS"));
        assert!(helper.contains("vertices[vertex].color = color;"));
        assert!(!helper.contains("SDL_RenderTexture("));

        let cached_start = STASIS_GRAPHICS_SOURCE
            .find("static void stasis_draw_text_cached_internal(")
            .expect("cached text draw entry");
        let cached_end = STASIS_GRAPHICS_SOURCE[cached_start..]
            .find("STASIS_EXPORT void stasis_gfx_draw_text_cached")
            .map(|offset| cached_start + offset)
            .expect("cached text draw boundary");
        let cached_draw = &STASIS_GRAPHICS_SOURCE[cached_start..cached_end];
        assert!(cached_draw.contains("run, font, x, y, color_r, color_g, color_b, color_a);"));
    }

    #[test]
    fn mixed_solids_sample_one_white_texel_while_sprites_keep_ranged_uvs() {
        let graphics_source = STASIS_GRAPHICS_SOURCE.replace("\r\n", "\n");
        let rect_start = graphics_source
            .find("static void stasis_mixed_add_rect(")
            .expect("mixed solid helper");
        let rect_end = graphics_source[rect_start..]
            .find("static int stasis_mixed_add_sprite(")
            .expect("mixed solid helper boundary")
            + rect_start;
        let rect_source = &graphics_source[rect_start..rect_end];
        assert!(rect_source
            .contains("const float white_u = ((float)page->white_x + 0.5f) / (float)page->width;"));
        assert!(rect_source.contains(
            "const float white_v = ((float)page->white_y + 0.5f) / (float)page->height;"
        ));
        assert!(rect_source.contains("quad, points, color, white_u, white_v, white_u, white_v"));

        let sprite_start = rect_end;
        let sprite_end = graphics_source[sprite_start..]
            .find("static int stasis_draw_mixed_order_span(")
            .expect("mixed sprite helper boundary")
            + sprite_start;
        let sprite_source = &graphics_source[sprite_start..sprite_end];
        assert!(sprite_source.contains("entry->atlas_x + crop.x"));
        assert!(sprite_source.contains("entry->atlas_x + crop.x + crop.w"));
        assert!(sprite_source.contains("entry->atlas_y + crop.y"));
        assert!(sprite_source.contains("entry->atlas_y + crop.y + crop.h"));
    }

    #[test]
    fn live_runtime_exposes_repeatable_pre_present_png_capture() {
        assert!(
            STASIS_GRAPHICS_SOURCE
                .contains("STASIS_EXPORT int stasis_host_schedule_screenshot(const char* path)")
                && STASIS_GRAPHICS_SOURCE
                    .contains("g_screenshot_frame = (int)(g_debug_frame_counter + 1);")
                && STASIS_GRAPHICS_SOURCE.contains("capture_scheduled_screenshot();")
                && STASIS_GRAPHICS_EXPORTS.contains("stasis_host_schedule_screenshot"),
            "Gauntlet captures must arm the existing pre-present screenshot path"
        );
    }

    #[test]
    fn recording_runtime_keeps_fixed_hidden_surface_and_logical_letterbox() {
        for required in [
            "STASIS_RECORDING_PRESENTATION",
            "STASIS_RECORDING_FPS",
            "stasis_set_recording_config",
            "stasis_set_recording_audio_config",
            "stasis_recording_audio_pull_f32_interleaved",
            "SDL_WINDOW_HIDDEN",
            "SDL_SetRenderVSync(g_renderer, g_recording_presentation ? 0 : 1)",
            "SDL_LOGICAL_PRESENTATION_LETTERBOX",
            "if (g_recording_presentation)",
            "stasis_recording_clock_us",
            "micros > (uint64_t)INT_MAX ? INT_MAX",
        ] {
            assert!(
                STASIS_GRAPHICS_SOURCE.contains(required),
                "recording runtime contract should contain {required}"
            );
        }
        let fullscreen = STASIS_GRAPHICS_SOURCE
            .find("STASIS_EXPORT int stasis_set_fullscreen(int fullscreen) {")
            .expect("fullscreen export");
        let fullscreen_body = &STASIS_GRAPHICS_SOURCE[fullscreen..];
        assert!(
            fullscreen_body[..fullscreen_body
                .find("bool result = SDL_SetWindowFullscreen")
                .expect("fullscreen platform call")]
                .contains("if (g_recording_presentation)"),
            "recording fullscreen requests must not touch the hidden surface"
        );
    }

    #[test]
    fn sprite_runtime_uploads_edge_extruded_atlas_padding() {
        let upload_start = STASIS_GRAPHICS_SOURCE
            .find("static int stasis_sprite_atlas_upload_page(")
            .expect("sprite atlas page upload helper");
        let upload_end = STASIS_GRAPHICS_SOURCE[upload_start..]
            .find("static int stasis_sprite_atlas_upload(")
            .expect("sprite atlas page upload helper boundary")
            + upload_start;
        let upload_source = &STASIS_GRAPHICS_SOURCE[upload_start..upload_end];
        let pad_start = STASIS_GRAPHICS_SOURCE
            .find("static unsigned char* stasis_pad_edges_rgba(")
            .expect("edge padding helper");
        let pad_end = STASIS_GRAPHICS_SOURCE[pad_start..]
            .find("static void stasis_asset_task_clear(")
            .expect("edge padding helper boundary")
            + pad_start;
        let pad_source = &STASIS_GRAPHICS_SOURCE[pad_start..pad_end];
        for required in [
            "padded_w < w + 2 || padded_h < h + 2 ||",
            "(size_t)padded_w > SIZE_MAX / (size_t)padded_h / 4u",
            "int sy = py - 1;",
            "int sx = px - 1;",
        ] {
            assert!(
                pad_source.contains(required),
                "atlas padding should edge-extrude one pixel: {required}"
            );
        }
        for required in [
            "const int padded_w = alloc_w;",
            "const int padded_h = alloc_h;",
            "stasis_pad_edges_rgba(pixels, w, h, padded_w, padded_h)",
            "SDL_Rect rect = {x - 1, y - 1, padded_w, padded_h};",
            "SDL_UpdateTexture(page->texture, &rect, padded, padded_w * 4)",
        ] {
            assert!(
                upload_source.contains(required),
                "atlas upload should edge-extrude through the padded upload rectangle: {required}"
            );
        }
        assert!(!upload_source.contains("clear"));
        assert!(!upload_source.contains("mipmap"));
        assert!(STASIS_GRAPHICS_SOURCE.contains(
            "entry, &staged, entry->atlas_x, entry->atlas_y,\n                entry->alloc_w, entry->alloc_h"
        ));
        assert!(
            STASIS_GRAPHICS_SOURCE.contains("e, staged, (int)p->x, (int)p->y, e->w + 2, e->h + 2")
        );
    }

    #[test]
    fn sprite_runtime_uses_grouped_cold_and_dedicated_atlas_pages() {
        for required in [
            "stasis_gfx_set_next_sprite_atlas_policy_v3",
            "stasis_asset_request_sprite_with_policy_v3",
            "task->atlas_policy",
            "stasis_sprite_atlas_shared_page_size",
            "stasis_sprite_atlas_effective_page_size",
            "if (eligible && w + 2 <= shared_page_size",
            "if (!page->texture || page->dedicated || page->planner_layout || page->sealed ||",
            "page->group_id != group_id) continue;",
            "if (!page || page->sealed) return 0;",
            "shared_page_size, shared_page_size, group_id, 0",
            "if (!eligible && stasis_sprite_atlas_fits_cold_page(w, h))",
            "if (!stasis_sprite_atlas_is_cold_page(page) || page->planner_layout || page->sealed) continue;",
            "stasis_sprite_atlas_create_page(width, height, group_id, 1)",
        ] {
            assert!(
                STASIS_GRAPHICS_SOURCE.contains(required),
                "runtime hot-render policy should contain {required}"
            );
        }
        let allocation_start = STASIS_GRAPHICS_SOURCE
            .find("static int stasis_sprite_atlas_allocate(")
            .expect("sprite atlas allocation helper");
        let allocation_end = STASIS_GRAPHICS_SOURCE[allocation_start..]
            .find("static int stasis_sprite_atlas_upload(")
            .expect("sprite atlas allocation helper boundary")
            + allocation_start;
        let allocation_source = &STASIS_GRAPHICS_SOURCE[allocation_start..allocation_end];
        assert!(
            !allocation_source.contains("stasis_sprite_atlas_page_size_v3"),
            "runtime allocation must use the configured exact shared-page size instead of adaptive v3 sizing"
        );
        let eligible_branch = allocation_source
            .find("if (eligible &&")
            .expect("compiler-eligible group allocation");
        let cold_branch = allocation_source
            .find("if (!eligible && stasis_sprite_atlas_fits_cold_page(w, h))")
            .expect("standalone cold-page allocation");
        let dedicated_branch = allocation_source
            .find("stasis_sprite_atlas_create_page(width, height, group_id, 1)")
            .expect("oversized standalone allocation");
        assert!(
            eligible_branch < cold_branch && cold_branch < dedicated_branch,
            "eligible groups and fitting standalone sprites must use configured shared pages before oversized sprites fall back to dedicated pages"
        );
        let publish_start = STASIS_GRAPHICS_SOURCE
            .find("static int sprite_publish_pixels_into_entry(")
            .expect("sprite publication helper");
        let publish_end = STASIS_GRAPHICS_SOURCE[publish_start..]
            .find("/* ---- Background sprite growth ---- */")
            .expect("sprite publication helper boundary")
            + publish_start;
        let publish_source = &STASIS_GRAPHICS_SOURCE[publish_start..publish_end];
        assert!(
            publish_source.contains("stasis_sprite_atlas_is_cold_page("),
            "standalone reloads must retain compatible shared cold or dedicated allocations"
        );
        let failure = publish_source
            .find("if (page_index < 0 ||")
            .expect("atlas allocation/upload failure branch");
        let failure_return = publish_source[failure..]
            .find("return 0;")
            .expect("atlas failure return")
            + failure;
        let publication = publish_source
            .find("sprite_commit_raster(")
            .expect("atlas page publication");
        assert!(
            failure < failure_return && failure_return < publication,
            "atlas allocation or upload failure must return without publishing a different page"
        );
        assert!(
            !publish_source.contains("sprite_upload_standalone")
                && !publish_source.contains("SDL_CreateRenderer")
                && !publish_source.contains("SDL_SetRenderTarget"),
            "atlas failure must not switch resources or renderers"
        );
    }

    #[test]
    fn sprite_runtime_reuses_cached_entry_when_atlas_policy_changes() {
        let lookup = STASIS_GRAPHICS_SOURCE
            .find("const StasisSpriteAtlasPolicyV3 previous_atlas_policy = cached->atlas_policy;")
            .expect("cached policy migration");
        let tail = &STASIS_GRAPHICS_SOURCE[lookup..];
        assert!(tail.contains("cached->atlas_policy = atlas_policy;"));
        assert!(tail.contains("cached->needs_reraster = 1;"));
        assert!(tail.contains("cached->atlas_policy = previous_atlas_policy;"));
        assert!(tail.contains("cached->ref_count++;"));
    }

    #[test]
    fn sprite_runtime_bounds_decode_inputs_before_allocating_pixels() {
        for required in [
            "STASIS_GFX_MAX_SPRITE_DIMENSION",
            "STASIS_GFX_MAX_SPRITE_PIXELS",
            "STASIS_GFX_MAX_SPRITE_FILE_BYTES",
            "sprite_source_within_limits(path, raster_w, raster_h)",
            "sprite_dimensions_exceeded",
            "sprite_pixels_exceeded",
            "sprite_file_too_large",
        ] {
            assert!(
                STASIS_GRAPHICS_SOURCE.contains(required),
                "runtime sprite decode should contain {required}"
            );
        }
        let scaled_extent = STASIS_GRAPHICS_SOURCE
            .find("stasis_sprite_prepared_extent(max_w, max_h, sampling_multiplier, &raster_w, &raster_h)")
            .expect("physical sprite preparation extent");
        let bounds_check = STASIS_GRAPHICS_SOURCE
            .find("sprite_source_within_limits(path, raster_w, raster_h)")
            .expect("scaled sprite bounds check");
        let image_bake = STASIS_GRAPHICS_SOURCE
            .find("path, raster_w, raster_h, &pixels, &w, &h, &source_info)")
            .expect("scaled sprite image bake");
        assert!(
            scaled_extent < bounds_check && bounds_check < image_bake,
            "runtime must scale and validate sprite bounds before image allocation"
        );
    }

    #[test]
    fn sprite_reload_preserves_previous_gpu_resource_until_replacement_succeeds() {
        let publish_start = STASIS_GRAPHICS_SOURCE
            .find("static int sprite_publish_pixels_into_entry(")
            .expect("sprite publication helper");
        let publish_end = STASIS_GRAPHICS_SOURCE[publish_start..]
            .find("/* ---- Background sprite growth ---- */")
            .expect("sprite publication helper boundary")
            + publish_start;
        let publish_source = &STASIS_GRAPHICS_SOURCE[publish_start..publish_end];
        let allocation = publish_source
            .find("page_index = stasis_sprite_atlas_allocate(")
            .expect("atlas allocation");
        let upload = publish_source
            .find("!stasis_sprite_atlas_upload(")
            .expect("atlas upload");
        let failure_return = publish_source[upload..]
            .find("return 0;")
            .expect("failed upload return")
            + upload;
        let page_publication = publish_source
            .find("sprite_commit_raster(")
            .expect("atlas page publication");
        assert!(
            allocation < upload && upload < failure_return && failure_return < page_publication,
            "sprite reload must allocate and upload successfully before publishing entry fields and the page texture"
        );
        let commit_start = STASIS_GRAPHICS_SOURCE
            .find("static void sprite_commit_raster(")
            .expect("sprite commit helper");
        let commit_end = STASIS_GRAPHICS_SOURCE[commit_start..]
            .find("static int sprite_publish_pixels_into_entry(")
            .expect("sprite commit helper boundary")
            + commit_start;
        let commit_source = &STASIS_GRAPHICS_SOURCE[commit_start..commit_end];
        let commit_page = commit_source
            .find("e->page_index = page_index;")
            .expect("atlas page publication");
        let commit_texture = commit_source
            .find("e->sdl_tex = page->texture;")
            .expect("atlas texture publication");
        assert!(
            commit_page < commit_texture,
            "the page is published before the texture"
        );
        assert!(!publish_source[..failure_return].contains("sprite_commit_raster("));
        assert!(!publish_source[..failure_return].contains("e->sdl_tex = page->texture;"));
    }

    #[test]
    fn sprite_release_invalidates_stale_handles_before_slot_reuse() {
        for required in [
            "stasis_gfx_release_sprite",
            "SPRITE_HANDLE_INDEX_BITS",
            "SPRITE_HANDLE_GENERATION_MASK",
            "g_sprites[idx].generation != generation",
            "!g_sprites[i].used && !g_sprites[i].retired",
            "e->retired = next_generation == 0u ? 1 : 0",
        ] {
            assert!(
                STASIS_GRAPHICS_SOURCE.contains(required),
                "sprite lifetime ownership should contain {required}"
            );
        }
    }

    #[test]
    fn font_release_is_generation_safe_and_keeps_unrelated_text_runs() {
        for required in [
            "stasis_gfx_release_font",
            "FONT_HANDLE_INDEX_BITS",
            "FONT_HANDLE_GENERATION_MASK",
            "stasis_font_get(handle)",
            "!g_fonts[i].active && !g_fonts[i].retired",
            "stasis_release_text_runs_for_font(handle)",
            "STASIS_TEXT_RUN_HANDLE_GENERATION_MASK",
            "stasis_text_run_get(run_handle)",
            "SDL_SetTextureScaleMode(texture, SDL_SCALEMODE_LINEAR)",
            "stasis_display_font_logical_scale(",
        ] {
            assert!(
                STASIS_GRAPHICS_SOURCE.contains(required),
                "font lifetime and raster quality should contain {required}"
            );
        }
    }

    #[test]
    fn invalid_sprite_draws_use_the_atlas_page_placeholder() {
        assert!(STASIS_GRAPHICS_SOURCE.contains("static SpriteEntry g_sprite_fallback"));
        assert!(STASIS_GRAPHICS_SOURCE.contains("if (!e) e = sprite_fallback_get()"));
        // Stop at the helper's closing brace regardless of which function follows it.
        let (_, body) = STASIS_GRAPHICS_SOURCE
            .split_once("static SpriteEntry* sprite_fallback_get(void) {")
            .expect("fallback sprite helper");
        let (fallback_source, _) = body
            .split_once("\n}")
            .expect("end of fallback sprite helper");
        for required in [
            "next.atlas_x = page->placeholder_x;",
            "next.atlas_y = page->placeholder_y;",
            "next.u0 = (float)page->placeholder_x / (float)page->width;",
            "next.v0 = (float)page->placeholder_y / (float)page->height;",
            "next.u1 = (float)(page->placeholder_x + 2) / (float)page->width;",
            "next.v1 = (float)(page->placeholder_y + 2) / (float)page->height;",
            "next.sdl_tex = page->texture;",
        ] {
            assert!(
                fallback_source.contains(required),
                "fallback sprite should use the atlas page placeholder: {required}"
            );
        }
        assert!(!fallback_source.contains("SDL_CreateTexture("));
        assert!(!fallback_source.contains("sprite_upload_standalone"));
    }

    fn decode_zero_terminated_utf8(bytes: &[u8]) -> String {
        let end = bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(bytes.len());
        String::from_utf8(bytes[..end].to_vec()).expect("utf8 should decode")
    }

    fn expected_host_set(config: &RunnerConfig) -> host_set_registry::HostSetContract {
        resolve_host_set_contract(config).expect("host-set contract should resolve in tests")
    }

    fn attach_host_set(
        request: &mut stasis_runner::swap::contracts::SwapCommitRequest,
        contract: &host_set_registry::HostSetContract,
    ) {
        request.host_set_id = Some(contract.host_set_id.clone());
        request.host_set_hash = Some(contract.host_set_hash);
    }

    #[test]
    fn apply_play_data_binding_value_populates_registered_scalars_and_strings() {
        let _global_guard = crate::jit_test_support::lock();
        stasis_dynload::clear_registered_global_memory();
        stasis_dynload::clear_jit_i32_global_table();
        stasis_dynload::clear_jit_f32_global_table();
        stasis_dynload::clear_jit_f64_global_table();

        let mut json_loaded = 0i32;
        let mut screen_width = 0i32;
        let mut wide_value = 0i32;
        let mut background_red = 0.0f32;
        let mut font_bytes = vec![0u8; 64];

        let json_loaded_hash = stasis_dynload::StateName::of("state.config.json_loaded");
        let screen_width_hash = stasis_dynload::StateName::of("state.config.screen_width");
        let wide_value_hash = stasis_dynload::StateName::of("state.config.wide_value");
        let background_red_hash = stasis_dynload::StateName::of("state.config.background_red");
        let font_path_hash = stasis_dynload::StateName::of("state.config.font_path");

        stasis_dynload::register_global_i32_ptr(json_loaded_hash, &mut json_loaded);
        stasis_dynload::register_global_i32_ptr(screen_width_hash, &mut screen_width);
        stasis_dynload::register_global_i32_ptr(wide_value_hash, &mut wide_value);
        stasis_dynload::register_global_f32_ptr(background_red_hash, &mut background_red);
        stasis_dynload::register_global_u8_array(
            font_path_hash,
            stasis_dynload::StateName::NONE,
            font_bytes.as_mut_ptr(),
            font_bytes.len(),
        );

        let metadata = PlayStructMetadata {
            version: 1,
            global_name: "state".to_string(),
            csv_table: None,
            fields: vec![
                PlayStructFieldMetadata {
                    json_path: "config.json_loaded".to_string(),
                    csv_column: None,
                    type_name: "bool".to_string(),
                    array_count: 1,
                },
                PlayStructFieldMetadata {
                    json_path: "config.screen_width".to_string(),
                    csv_column: None,
                    type_name: "i32".to_string(),
                    array_count: 1,
                },
                PlayStructFieldMetadata {
                    json_path: "config.background_red".to_string(),
                    csv_column: None,
                    type_name: "f32".to_string(),
                    array_count: 1,
                },
                PlayStructFieldMetadata {
                    json_path: "config.wide_value".to_string(),
                    csv_column: None,
                    type_name: "u32".to_string(),
                    array_count: 1,
                },
                PlayStructFieldMetadata {
                    json_path: "config.font_path".to_string(),
                    csv_column: None,
                    type_name: "string".to_string(),
                    array_count: 64,
                },
            ],
        };
        let root = serde_json::json!({
            "config": {
                "json_loaded": true,
                "screen_width": 800,
                "wide_value": 4294967295_u64,
                "background_red": 0.25,
                "font_path": "C:/Windows/Fonts/consola.ttf"
            }
        });

        play_state_data(Path::new("config.json"), &root, &metadata)
            .expect("binding should succeed")
            .iter()
            .for_each(store_play_state_data);

        assert_eq!(json_loaded, 1);
        assert_eq!(screen_width, 800);
        assert_eq!(wide_value as u32, u32::MAX);
        assert!((background_red - 0.25).abs() < f32::EPSILON);
        assert_eq!(
            decode_zero_terminated_utf8(&font_bytes),
            "C:/Windows/Fonts/consola.ttf"
        );
        assert_eq!(
            stasis_dynload::stasis_jit_global_i32_load(stasis_dynload::StateName::of(
                "state.config.font_path.length"
            )),
            "C:/Windows/Fonts/consola.ttf".len() as i32
        );
        assert_eq!(
            stasis_dynload::stasis_jit_global_i32_load(stasis_dynload::StateName::of(
                "state.config.font_path.char_length"
            )),
            "C:/Windows/Fonts/consola.ttf".chars().count() as i32
        );

        stasis_dynload::clear_registered_global_memory();
        stasis_dynload::clear_jit_i32_global_table();
        stasis_dynload::clear_jit_f32_global_table();
        stasis_dynload::clear_jit_f64_global_table();
    }

    #[test]
    fn load_play_data_rejects_unknown_metadata_version() {
        let root = std::env::temp_dir().join(format!("stasis_bind_version_{}", std::process::id()));
        fs::create_dir_all(&root).expect("create temp root");
        let data_path = root.join("balance.json");
        let meta_path = root.join("balance.struct-meta.json");
        fs::write(&data_path, "{}").expect("write data");
        fs::write(
            &meta_path,
            r#"{"version":2,"globalName":"state","fields":[]}"#,
        )
        .expect("write metadata");
        let error = load_play_data(&[(data_path, meta_path)]).expect_err("binding should fail");
        assert!(error.contains("unsupported struct-meta version"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_flat_csv_binding_supports_scalar_and_columnar_data() {
        let scalar = parse_flat_csv_binding(
            "enabled,label,wide\r\ntrue,\"Fast, tough\",4294967295\r\n",
            &[
                CsvBindingField {
                    path: "enabled".to_string(),
                    csv_column: None,
                    type_name: "bool".to_string(),
                    array_count: 1,
                },
                CsvBindingField {
                    path: "label".to_string(),
                    csv_column: None,
                    type_name: "string".to_string(),
                    array_count: 32,
                },
                CsvBindingField {
                    path: "wide".to_string(),
                    csv_column: None,
                    type_name: "u32".to_string(),
                    array_count: 1,
                },
            ],
        )
        .expect("scalar CSV should parse");
        assert_eq!(
            scalar,
            serde_json::json!({"enabled": true, "label": "Fast, tough", "wide": 4294967295_u64})
        );

        let arrays = parse_flat_csv_binding(
            "hp,speed\n70,1.5\n110,2.25\n85,3\n",
            &[
                CsvBindingField {
                    path: "hp".to_string(),
                    csv_column: None,
                    type_name: "i32".to_string(),
                    array_count: 3,
                },
                CsvBindingField {
                    path: "speed".to_string(),
                    csv_column: None,
                    type_name: "f32".to_string(),
                    array_count: 3,
                },
            ],
        )
        .expect("columnar CSV should parse");
        assert_eq!(
            arrays,
            serde_json::json!({"hp": [70, 110, 85], "speed": [1.5, 2.25, 3.0]})
        );
    }

    #[test]
    fn parse_flat_csv_binding_rejects_nested_metadata_paths() {
        let error = parse_flat_csv_binding(
            "screen_width\n800\n",
            &[CsvBindingField {
                path: "config.screen_width".to_string(),
                csv_column: None,
                type_name: "i32".to_string(),
                array_count: 1,
            }],
        )
        .expect_err("nested CSV metadata should fail");
        assert!(error.contains("flat column"));
    }

    #[test]
    fn parse_flat_csv_binding_rejects_columns_missing_from_target_metadata() {
        let error = parse_flat_csv_binding(
            "hp,typo\n70,99\n",
            &[CsvBindingField {
                path: "hp".to_string(),
                csv_column: None,
                type_name: "i32".to_string(),
                array_count: 1,
            }],
        )
        .expect_err("extra CSV columns should fail");
        assert!(error.contains("column typo does not exist in target metadata"));
    }

    #[test]
    fn parse_csv_table_binding_tracks_count_pads_capacity_and_validates_keys() {
        let fields = vec![
            CsvBindingField {
                path: "rows.id".to_string(),
                csv_column: Some("id".to_string()),
                type_name: "i32".to_string(),
                array_count: 4,
            },
            CsvBindingField {
                path: "rows.hp".to_string(),
                csv_column: Some("health".to_string()),
                type_name: "i32".to_string(),
                array_count: 4,
            },
        ];
        let table = CsvTableMetadata {
            rows_path: "rows".to_string(),
            row_count_path: "row_count".to_string(),
            capacity: 4,
            key_columns: vec!["id".to_string()],
        };
        let parsed = parse_csv_table_binding("id,health\n10,70\n20,110\n", &fields, &table)
            .expect("table should parse");
        assert_eq!(
            parsed,
            serde_json::json!({
                "rows": {"id": [10, 20, 0, 0], "hp": [70, 110, 0, 0]},
                "row_count": 2
            })
        );

        let duplicate = parse_csv_table_binding("id,health\n10,70\n10,110\n", &fields, &table)
            .expect_err("duplicate stable keys should fail");
        assert!(duplicate.contains("duplicate CSV table key"));
    }

    #[test]
    fn load_play_data_bindings_applies_struct_array_csv_table() {
        let _global_guard = crate::jit_test_support::lock();
        stasis_dynload::clear_registered_global_memory();
        stasis_dynload::clear_jit_i32_global_table();
        let collection = stasis_dynload::StateName::of("level.rows");
        let mut ids = [99i32; 4];
        let mut hp = [99i32; 4];
        let mut row_count = 0i32;
        stasis_dynload::register_global_i32_array(
            collection,
            stasis_dynload::StateName::of("id"),
            ids.as_mut_ptr(),
            ids.len(),
        );
        stasis_dynload::register_global_i32_array(
            collection,
            stasis_dynload::StateName::of("hp"),
            hp.as_mut_ptr(),
            hp.len(),
        );
        stasis_dynload::register_global_i32_ptr(
            stasis_dynload::StateName::of("level.row_count"),
            &mut row_count,
        );

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_play_bind_table_{stamp}"));
        fs::create_dir_all(&temp_root).expect("create temp root");
        let data_path = temp_root.join("waves.csv");
        let meta_path = temp_root.join("waves.struct-meta.json");
        fs::write(&data_path, "id,hp\n10,70\n20,110\n").expect("write CSV");
        fs::write(
            &meta_path,
            r#"{"version":1,"globalName":"level","csvTable":{"rowsPath":"rows","rowCountPath":"row_count","capacity":4,"keyColumns":["id"]},"fields":[{"jsonPath":"rows.id","csvColumn":"id","type":"i32","arrayCount":4},{"jsonPath":"rows.hp","csvColumn":"hp","type":"i32","arrayCount":4}]}"#,
        )
        .expect("write metadata");

        load_and_apply_play_data_bindings(&[(data_path, meta_path)], None)
            .expect("CSV table binding should apply");
        assert_eq!(ids, [10, 20, 0, 0]);
        assert_eq!(hp, [70, 110, 0, 0]);
        assert_eq!(row_count, 2);

        stasis_dynload::clear_registered_global_memory();
        stasis_dynload::clear_jit_i32_global_table();
        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn validate_play_binding_source_requires_an_exact_property_set() {
        let metadata = PlayStructMetadata {
            version: 1,
            global_name: "state".to_string(),
            csv_table: None,
            fields: vec![PlayStructFieldMetadata {
                json_path: "config.width".to_string(),
                csv_column: None,
                type_name: "i32".to_string(),
                array_count: 1,
            }],
        };
        validate_play_binding_source(&serde_json::json!({"config": {"width": 800}}), &metadata)
            .expect("exact JSON properties should pass");

        let extra = validate_play_binding_source(
            &serde_json::json!({"config": {"width": 800, "widht": 600}}),
            &metadata,
        )
        .expect_err("extra JSON properties should fail");
        assert!(extra.contains("config.widht does not exist in target metadata"));

        let missing = validate_play_binding_source(&serde_json::json!({"config": {}}), &metadata)
            .expect_err("missing JSON properties should fail");
        assert!(missing.contains("missing target property config.width"));
    }

    #[test]
    fn validate_play_binding_targets_rejects_missing_compiled_global() {
        let _global_guard = crate::jit_test_support::lock();
        let jit = JitProcess::new();
        let metadata = PlayStructMetadata {
            version: 1,
            global_name: "state".to_string(),
            csv_table: None,
            fields: vec![PlayStructFieldMetadata {
                json_path: "typo".to_string(),
                csv_column: None,
                type_name: "i32".to_string(),
                array_count: 1,
            }],
        };
        let error = validate_play_binding_targets(&metadata, &jit)
            .expect_err("missing runtime targets should fail");
        assert!(error.contains("state.typo does not exist in compiled globals"));
    }

    #[test]
    fn validate_play_binding_targets_rejects_wrong_type_and_capacity() {
        let _global_guard = crate::jit_test_support::lock();
        let mut jit = JitProcess::new();
        jit.upsert_file(
            "binding-shape.stasis",
            "global State { speed: f32; values: i32[2]; }\nfunction main(): i32 { return 0; }\n",
        );
        jit.compile().expect("binding shape fixture should compile");

        let wrong_type = PlayStructMetadata {
            version: 1,
            global_name: "State".to_string(),
            csv_table: None,
            fields: vec![PlayStructFieldMetadata {
                json_path: "speed".to_string(),
                csv_column: None,
                type_name: "i32".to_string(),
                array_count: 1,
            }],
        };
        let error = validate_play_binding_targets(&wrong_type, &jit)
            .expect_err("wrong scalar type should fail");
        assert!(error.contains("State.speed has type f32; metadata requires i32"));

        let wrong_capacity = PlayStructMetadata {
            version: 1,
            global_name: "State".to_string(),
            csv_table: None,
            fields: vec![PlayStructFieldMetadata {
                json_path: "values".to_string(),
                csv_column: None,
                type_name: "i32".to_string(),
                array_count: 3,
            }],
        };
        let error = validate_play_binding_targets(&wrong_capacity, &jit)
            .expect_err("wrong array capacity should fail");
        assert!(error.contains("State.values has capacity 2; metadata requires 3"));
    }

    #[test]
    fn load_play_data_bindings_applies_columnar_csv_arrays() {
        let _global_guard = crate::jit_test_support::lock();
        stasis_dynload::clear_registered_global_memory();
        stasis_dynload::clear_jit_i32_global_table();
        let mut hp = [0i32; 3];
        stasis_dynload::register_global_i32_array(
            stasis_dynload::StateName::of("state.hp"),
            stasis_dynload::StateName::NONE,
            hp.as_mut_ptr(),
            hp.len(),
        );

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_play_bind_csv_{stamp}"));
        fs::create_dir_all(&temp_root).expect("create temp root");
        let data_path = temp_root.join("balance.csv");
        let meta_path = temp_root.join("balance.struct-meta.json");
        fs::write(&data_path, "hp\n70\n110\n85\n").expect("write CSV");
        fs::write(
            &meta_path,
            r#"{"version":1,"globalName":"state","fields":[{"jsonPath":"hp","type":"i32","arrayCount":3}]}"#,
        )
        .expect("write metadata");

        load_and_apply_play_data_bindings(&[(data_path, meta_path)], None)
            .expect("CSV binding should apply");
        assert_eq!(hp, [70, 110, 85]);

        stasis_dynload::clear_registered_global_memory();
        stasis_dynload::clear_jit_i32_global_table();
        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn load_play_data_bindings_rejects_set_before_mutating_runtime() {
        let _global_guard = crate::jit_test_support::lock();
        stasis_dynload::clear_registered_global_memory();
        stasis_dynload::clear_jit_i32_global_table();
        let mut value = 5i32;
        stasis_dynload::register_global_i32_ptr(
            stasis_dynload::StateName::of("state.value"),
            &mut value,
        );

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_play_bind_atomic_{stamp}"));
        fs::create_dir_all(&temp_root).expect("create temp root");
        let first_json = temp_root.join("first.json");
        let first_meta = temp_root.join("first.struct-meta.json");
        let second_json = temp_root.join("second.json");
        let second_meta = temp_root.join("second.struct-meta.json");
        fs::write(&first_json, r#"{"value":9}"#).expect("write first json");
        fs::write(
            &first_meta,
            r#"{"version":1,"globalName":"state","fields":[{"jsonPath":"value","type":"i32","arrayCount":1}]}"#,
        )
        .expect("write first metadata");
        fs::write(&second_json, "{invalid").expect("write invalid json");
        fs::write(
            &second_meta,
            r#"{"version":1,"globalName":"other","fields":[]}"#,
        )
        .expect("write second metadata");

        let error = load_and_apply_play_data_bindings(
            &[(first_json, first_meta), (second_json, second_meta)],
            None,
        )
        .expect_err("invalid set should be rejected");
        assert!(error.contains("failed to parse data JSON"));
        assert_eq!(
            value, 5,
            "the earlier valid file must not be partially applied"
        );

        stasis_dynload::clear_registered_global_memory();
        stasis_dynload::clear_jit_i32_global_table();
        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn load_play_data_bindings_rejects_duplicate_targets_before_mutating_runtime() {
        let _global_guard = crate::jit_test_support::lock();
        stasis_dynload::clear_registered_global_memory();
        stasis_dynload::clear_jit_i32_global_table();
        let mut value = 5i32;
        stasis_dynload::register_global_i32_ptr(
            stasis_dynload::StateName::of("state.value"),
            &mut value,
        );

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_play_bind_duplicate_{stamp}"));
        fs::create_dir_all(&temp_root).expect("create temp root");
        let first_json = temp_root.join("first.json");
        let first_meta = temp_root.join("first.struct-meta.json");
        let second_json = temp_root.join("second.json");
        let second_meta = temp_root.join("second.struct-meta.json");
        fs::write(&first_json, r#"{"value":9}"#).expect("write first json");
        fs::write(&second_json, r#"{"value":10}"#).expect("write second json");
        let metadata = r#"{"version":1,"globalName":"state","fields":[{"jsonPath":"value","type":"i32","arrayCount":1}]}"#;
        fs::write(&first_meta, metadata).expect("write first metadata");
        fs::write(&second_meta, metadata).expect("write second metadata");

        let error = load_and_apply_play_data_bindings(
            &[(first_json, first_meta), (second_json, second_meta)],
            None,
        )
        .expect_err("duplicate targets should be rejected");
        assert!(error.contains("binding target property state.value is mapped by both"));
        assert_eq!(value, 5, "duplicate files must not partially apply");

        stasis_dynload::clear_registered_global_memory();
        stasis_dynload::clear_jit_i32_global_table();
        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn resolve_play_data_binding_paths_auto_discovers_bucket_layout() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_play_bind_auto_{stamp}"));
        let sample_dir = temp_root.join("samples");
        let watch_file = sample_dir.join("bucket_catcher.stasis");
        let data_dir = sample_dir.join("bucket_catcher").join("data");
        fs::create_dir_all(&data_dir).expect("create data dir");
        fs::write(&watch_file, "function main(): i32 { return 0; }\n").expect("write watch file");
        fs::write(data_dir.join("config.json"), "{}\n").expect("write json");
        fs::write(data_dir.join("config.struct-meta.json"), "{}\n").expect("write struct meta");

        let resolved = resolve_play_data_binding_paths(&watch_file, &temp_root, None, None)
            .expect("auto discovery should succeed");

        assert_eq!(
            resolved,
            vec![(
                data_dir.join("config.json"),
                data_dir.join("config.struct-meta.json")
            )]
        );

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn resolve_play_data_binding_paths_discovers_all_project_data_in_name_order() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_play_bind_project_{stamp}"));
        let data_dir = temp_root.join("data");
        let watch_file = temp_root.join("src").join("main.stasis");
        fs::create_dir_all(watch_file.parent().expect("source parent")).expect("create src");
        fs::create_dir_all(&data_dir).expect("create data dir");
        fs::write(&watch_file, "function main(): i32 { return 0; }\n").expect("write entry");
        for stem in ["pieces", "enemies"] {
            fs::write(data_dir.join(format!("{stem}.json")), "{}\n").expect("write json");
            fs::write(data_dir.join(format!("{stem}.struct-meta.json")), "{}\n")
                .expect("write metadata");
        }
        let nested_data_dir = data_dir.join("tables");
        fs::create_dir_all(&nested_data_dir).expect("create nested data dir");
        fs::write(nested_data_dir.join("tuning.csv"), "hp\n70\n").expect("write CSV");
        fs::write(nested_data_dir.join("tuning.struct-meta.json"), "{}\n")
            .expect("write CSV metadata");

        let resolved = resolve_play_data_binding_paths(&watch_file, &temp_root, None, None)
            .expect("project data discovery should succeed");

        assert_eq!(
            resolved,
            vec![
                (
                    data_dir.join("enemies.json"),
                    data_dir.join("enemies.struct-meta.json")
                ),
                (
                    data_dir.join("pieces.json"),
                    data_dir.join("pieces.struct-meta.json")
                ),
                (
                    nested_data_dir.join("tuning.csv"),
                    nested_data_dir.join("tuning.struct-meta.json")
                )
            ]
        );

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn resolve_play_data_binding_paths_errors_on_partial_auto_sidecars() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_play_bind_partial_{stamp}"));
        let sample_dir = temp_root.join("samples");
        let watch_file = sample_dir.join("bucket_catcher.stasis");
        let data_dir = sample_dir.join("bucket_catcher").join("data");
        fs::create_dir_all(&data_dir).expect("create data dir");
        fs::write(&watch_file, "function main(): i32 { return 0; }\n").expect("write watch file");
        fs::write(data_dir.join("config.json"), "{}\n").expect("write json");

        let error = resolve_play_data_binding_paths(&watch_file, &temp_root, None, None)
            .expect_err("partial sidecars should fail");
        assert!(error.contains("requires matching metadata"));

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn resolve_play_data_binding_paths_rejects_json_csv_stem_collision() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_play_bind_collision_{stamp}"));
        let data_dir = temp_root.join("data");
        let watch_file = temp_root.join("main.stasis");
        fs::create_dir_all(&data_dir).expect("create data dir");
        fs::write(&watch_file, "function main(): i32 { return 0; }\n").expect("write entry");
        fs::write(data_dir.join("balance.json"), "{}\n").expect("write JSON");
        fs::write(data_dir.join("balance.csv"), "hp\n70\n").expect("write CSV");
        fs::write(data_dir.join("balance.struct-meta.json"), "{}\n").expect("write metadata");

        let error = resolve_play_data_binding_paths(&watch_file, &temp_root, None, None)
            .expect_err("shared JSON/CSV metadata should fail");
        assert!(error.contains("cannot share metadata"));

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn compiler_thread_stages_jit_candidate_without_activating_runtime() {
        let _global_guard = crate::jit_test_support::lock();
        stasis_dynload::clear_jit_i32_global_table();

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_staged_candidate_{stamp}"));
        fs::create_dir_all(&temp_root).expect("create temp root");
        let source = temp_root.join("main.stasis");
        fs::write(
            &source,
            "global values: i32[4];\nfunction main(): i32 { return values.max_length; }\n",
        )
        .expect("write source");

        let max_length_hash = stasis_dynload::StateName::of("values.max_length");
        stasis_dynload::stasis_jit_global_i32_store(max_length_hash, 99);
        let (prepared_tx, prepared_rx) = std::sync::mpsc::sync_channel(1);
        let mut backend = IncrementalCompilerBackend::new_with_prepared_jit_swaps(prepared_tx);
        let result = backend.compile(CompileRequest::new(
            RequestId(89),
            vec![source],
            TargetMode::JitDev,
        ));

        assert_eq!(result.status, CompileStatus::Success);
        assert_eq!(
            stasis_dynload::stasis_jit_global_i32_load(max_length_hash),
            99,
            "background compilation must not seed the active runtime"
        );
        let prepared = prepared_rx
            .try_recv()
            .expect("successful compile should stage a candidate");
        assert_eq!(prepared.request_id, RequestId(89));
        prepared
            .candidate
            .activate_staged_runtime()
            .expect("safe-point activation should succeed");
        assert_eq!(
            stasis_dynload::stasis_jit_global_i32_load(max_length_hash),
            4
        );

        stasis_dynload::clear_jit_i32_global_table();
        fs::remove_dir_all(&temp_root).ok();
    }

    #[test]
    fn runner_collection_growth_uses_shared_migration_transaction() {
        let _global_guard = crate::jit_test_support::lock();
        stasis_dynload::clear_jit_i32_global_table();
        stasis_dynload::clear_jit_i32_array_global_table();

        let mut active = JitProcess::new();
        active.upsert_file(
            "runner_collection.stasis",
            "global values: i32[2]; function main(): i32 { return values[0]; }",
        );
        active.compile().expect("active compile");
        active
            .write_global_collection_scalar(
                "values",
                "",
                0,
                stasis_compiler::backend::jit::JitScalarValue::I32(11),
            )
            .expect("seed first value");
        active
            .write_global_collection_scalar(
                "values",
                "",
                1,
                stasis_compiler::backend::jit::JitScalarValue::I32(22),
            )
            .expect("seed second value");

        let mut candidate = active.staged_candidate();
        candidate.upsert_file(
            "runner_collection.stasis",
            "global values: i32[4]; function main(): i32 { return values[0]; }",
        );
        candidate.compile_staged().expect("candidate compile");
        let mut active_candidate = Some(active);
        let result = apply_prepared_jit_transaction(
            RequestId(90),
            Some(candidate),
            &mut active_candidate,
            false,
            || {
                SwapCommitResult::success(
                    RequestId(90),
                    Vec::new(),
                    stasis_runner::swap::contracts::CodeGeneration(1),
                )
            },
        )
        .expect("shared transaction should apply collection migration");

        assert_eq!(result.status, SwapCommitStatus::Success);
        let active = active_candidate.expect("candidate should become active");
        assert_eq!(
            active.read_global_collection_scalar("values", "", 0),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(11))
        );
        assert_eq!(
            active.read_global_collection_scalar("values", "", 1),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(22))
        );
        assert_eq!(
            active.read_global_collection_scalar("values", "", 2),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(0))
        );

        stasis_dynload::clear_jit_i32_global_table();
        stasis_dynload::clear_jit_i32_array_global_table();
    }

    #[test]
    fn layout_migration_commits_between_ticks_before_new_code_runs() {
        let _global_guard = crate::jit_test_support::lock();
        stasis_dynload::clear_jit_i32_global_table();

        let source_path = "between_tick_layout_migration.stasis";
        let mut active = JitProcess::new();
        active.upsert_file(source_path, BETWEEN_TICK_LAYOUT_V1);
        active.compile().expect("compile v1");
        let active_package = active
            .build_engine_package(&EngineEntrypoints::runtime_default())
            .expect("build v1 package");
        stasis_dynload::begin_jit_host_entry_session(
            active_package
                .host_entry_targets(1)
                .expect("v1 host targets"),
        )
        .expect("publish v1 host targets");
        let active_entrypoints = PlayEntrypoints {
            tick_code_ptr: stasis_dynload::jit_host_tick_trampoline_ptr() as u64,
            render_code_ptr: stasis_dynload::jit_host_render_trampoline_ptr() as u64,
            swap_receipt: None,
        };
        assert_eq!(active.execute_i32_noarg_by_name("main"), Ok(0));
        assert_eq!(
            stasis_dynload::invoke_noarg_i32(active_entrypoints.tick_code_ptr as usize),
            Ok(11)
        );
        assert_eq!(
            stasis_dynload::invoke_noarg_i32(active_entrypoints.render_code_ptr as usize),
            Ok(0)
        );
        assert_eq!(
            active.read_global_scalar("state.rendered_generation"),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(1))
        );

        let mut candidate = active.staged_candidate();
        candidate.upsert_file(source_path, BETWEEN_TICK_LAYOUT_V2);
        candidate.compile_staged().expect("compile staged v2");
        let package = candidate
            .build_engine_package(&EngineEntrypoints::runtime_default())
            .expect("build staged v2 package");
        let published = commit_play_candidate_between_ticks(&mut active, candidate, &package)
            .expect("commit and publish v2 at the production between-tick boundary");
        assert_eq!(
            published
                .swap_receipt
                .as_ref()
                .map(|receipt| receipt.status),
            Some(DevelopmentSwapStatus::Accepted)
        );
        assert_eq!(published.tick_code_ptr, active_entrypoints.tick_code_ptr);
        assert_eq!(
            published.render_code_ptr,
            active_entrypoints.render_code_ptr
        );
        assert_eq!(
            stasis_dynload::jit_host_entry_targets()
                .expect("published v2 targets")
                .revision,
            2
        );

        assert_eq!(
            active.read_global_scalar("state.score"),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(11))
        );
        assert_eq!(
            active.read_global_scalar("state.combo"),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(5))
        );
        assert_eq!(
            stasis_dynload::invoke_noarg_i32(published.tick_code_ptr as usize),
            Ok(16),
            "the first v2 tick must observe migrated state and v2 code together"
        );
        assert_eq!(
            stasis_dynload::invoke_noarg_i32(published.render_code_ptr as usize),
            Ok(0)
        );
        assert_eq!(
            active.read_global_scalar("state.rendered_generation"),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(2)),
            "render must switch to the same accepted generation as tick"
        );

        stasis_dynload::clear_jit_i32_global_table();
    }

    #[test]
    fn background_watch_patch_keeps_old_multi_root_windows_until_atomic_publish() {
        let _global_guard = crate::jit_test_support::lock();
        let root = std::env::temp_dir().join(format!("stasis-watch-patch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create watch patch fixture");
        let source_path = root.join("main.stasis");
        let source_v1 = "function shared(): i32 { return 1; } function main(): i32 { return 0; } function tick(): i32 { return shared(); } function render(): i32 { return shared() + 10; } function on_code_swap(): void { return; }";
        let source_v2 = source_v1.replace("return 1", "return 2");
        fs::write(&source_path, source_v1).expect("write v1");

        let source_path_text = source_path.to_string_lossy().to_string();
        let mut active = JitProcess::new();
        active
            .set_project_root(root.to_string_lossy())
            .expect("set fixture project root");
        active.upsert_file(source_path_text.clone(), source_v1);
        active.compile().expect("compile v1");
        let active_package = active
            .build_engine_package(&EngineEntrypoints::runtime_default())
            .expect("build v1 package");
        stasis_dynload::begin_jit_host_entry_session(
            active_package.host_entry_targets(1).expect("v1 targets"),
        )
        .expect("publish v1 targets");
        let tick_trampoline = stasis_dynload::jit_host_tick_trampoline_ptr();
        let render_trampoline = stasis_dynload::jit_host_render_trampoline_ptr();

        fs::write(&source_path, source_v2).expect("write v2");
        let job = start_watch_patch_job(
            2,
            active.staged_candidate(),
            root.clone(),
            source_path.clone(),
            source_path_text,
        )
        .expect("start background patch");
        assert_eq!(stasis_dynload::invoke_noarg_i32(tick_trampoline), Ok(1));
        assert_eq!(stasis_dynload::invoke_noarg_i32(render_trampoline), Ok(11));
        let prepared = job
            .receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("background result")
            .expect("background compile");
        job.worker.join().expect("join background compile");
        assert_eq!(
            prepared
                .candidate
                .generation_metadata()
                .expect("patch metadata")
                .emitted_function_ids
                .len(),
            3
        );
        assert_eq!(stasis_dynload::invoke_noarg_i32(tick_trampoline), Ok(1));
        assert_eq!(stasis_dynload::invoke_noarg_i32(render_trampoline), Ok(11));
        stasis_dynload::publish_jit_host_entry_targets(
            active_package
                .host_entry_targets(2)
                .expect("intervening live-edit targets"),
        )
        .expect("simulate live edit publishing while watch compile is pending");

        commit_play_candidate_between_ticks(&mut active, prepared.candidate, &prepared.package)
            .expect("publish v2");
        assert_eq!(
            stasis_dynload::jit_host_tick_trampoline_ptr(),
            tick_trampoline
        );
        assert_eq!(
            stasis_dynload::jit_host_render_trampoline_ptr(),
            render_trampoline
        );
        assert_eq!(stasis_dynload::invoke_noarg_i32(tick_trampoline), Ok(2));
        assert_eq!(stasis_dynload::invoke_noarg_i32(render_trampoline), Ok(12));
        assert_eq!(
            stasis_dynload::jit_host_entry_targets()
                .expect("watch targets")
                .revision,
            3,
            "watch publication must advance from the intervening live revision"
        );
        fs::remove_dir_all(root).expect("remove watch patch fixture");
    }

    #[test]
    fn notify_watch_service_reloads_imported_generic_source_through_real_jit_commit() {
        let _global_guard = crate::jit_test_support::lock();
        stasis_dynload::clear_jit_i32_global_table();
        stasis_dynload::clear_jit_i32_array_global_table();

        let stamp = UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos();
        let root = std::env::temp_dir().join(format!(
            "stasis-task590-generic-watch-{}-{stamp}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create generic watch fixture");
        let entry = root.join("main.stasis");
        let imported = root.join("generic.stasis");
        let source = "import \"generic.stasis\";\n\
global world: generic.Nested<2>;\n\
global untouched: i32;\n\
function main(): i32 { world.inner.items[0].value = 7; world.inner.items[1].value = 11; world.inner.items[0].active = true; world.inner.items[1].active = true; untouched = 99; return generic.capacity(world.inner); }\n\
function tick(): i32 { return generic.capacity(world.inner); }\n\
function render(): i32 { return world.inner.items[1].value; }\n\
function on_code_swap(): void { return; }\n";
        let generic_v1 = "struct Item { value: i32; active: bool; }\n\
struct Buffer<N: i32> { items: Item[N]; }\n\
struct Nested<N: i32> { inner: Buffer<N>; }\n\
function capacity(self: Buffer<N>): i32 { return N; }\n";
        let generic_v2 = "struct Item { value: i32; active: bool; }\n\
struct Buffer<N: i32> { items: Item[N]; }\n\
struct Nested<N: i32> { inner: Buffer<N>; }\n\
function capacity(self: Buffer<N>): i32 { return N + 1; }\n";
        fs::write(&entry, source).expect("write generic watch entry");
        fs::write(&imported, generic_v1).expect("write generic watch module");

        let entry_text = entry.to_string_lossy().to_string();
        let imported_text = imported.to_string_lossy().to_string();
        let mut active = JitProcess::new();
        active
            .set_project_root(root.to_string_lossy())
            .expect("set generic watch project root");
        active.set_required_emit_roots(&[
            "main".to_string(),
            "tick".to_string(),
            "render".to_string(),
            "on_code_swap".to_string(),
        ]);
        active.upsert_file(entry_text.clone(), source);
        active.upsert_file(imported_text, generic_v1);
        active.compile().expect("compile generic watch baseline");
        assert_eq!(active.execute_i32_noarg_by_name("main"), Ok(2));
        assert_eq!(
            active.read_global_collection_scalar("world.inner.items", "value", 0),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(7))
        );
        assert_eq!(
            active.read_global_collection_scalar("world.inner.items", "value", 1),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(11))
        );
        assert_eq!(
            active.read_global_collection_scalar("world.inner.items", "active", 0),
            Ok(stasis_compiler::backend::jit::JitScalarValue::Bool(true))
        );

        let active_package = active
            .build_engine_package(&EngineEntrypoints::runtime_default())
            .expect("build generic watch package");
        stasis_dynload::begin_jit_host_entry_session(
            active_package
                .host_entry_targets(1)
                .expect("generic watch host targets"),
        )
        .expect("publish generic watch baseline");
        let tick_trampoline = stasis_dynload::jit_host_tick_trampoline_ptr() as u64;
        let render_trampoline = stasis_dynload::jit_host_render_trampoline_ptr() as u64;
        let imported_canonical = imported.canonicalize().expect("canonical generic module");

        let mut watcher = WatchService::start(&root).expect("start actual notify watcher");
        fs::write(&imported, generic_v2).expect("write changed imported generic module");

        let event_deadline = Instant::now() + Duration::from_secs(10);
        let imported_event = loop {
            let event = watcher.drain_stasis_changes().into_iter().find(|event| {
                event.change_kind == FileChangeKind::Modified
                    && event.text_source == TextSource::FileWatcher
                    && event.path.canonicalize().ok().as_deref()
                        == Some(imported_canonical.as_path())
            });
            if event.is_some() {
                break event;
            }
            assert!(
                Instant::now() < event_deadline,
                "actual notify watcher did not observe imported generic source"
            );
            thread::sleep(Duration::from_millis(5));
        };
        assert!(
            imported_event.is_some(),
            "imported generic event must be physical"
        );

        let job = start_watch_patch_job(
            2,
            active.staged_candidate(),
            root.clone(),
            entry.clone(),
            entry.to_string_lossy().to_string(),
        )
        .expect("start real staged generic watch compile");
        let prepared = job
            .receiver
            .recv_timeout(Duration::from_secs(60))
            .expect("generic watch compile result")
            .expect("generic watch compile");
        job.worker.join().expect("join generic watch compile");
        let metadata = prepared
            .candidate
            .generation_metadata()
            .expect("generic watch patch metadata")
            .clone();
        let emitted = metadata
            .emitted_function_ids
            .iter()
            .filter_map(|id| prepared.candidate.program_snapshot()?.function_by_id(*id))
            .map(|function| function.name.as_str())
            .collect::<BTreeSet<_>>();
        let reused = metadata
            .reused_function_ids
            .iter()
            .filter_map(|id| prepared.candidate.program_snapshot()?.function_by_id(*id))
            .map(|function| function.name.as_str())
            .collect::<BTreeSet<_>>();
        assert!(
            emitted
                .iter()
                .any(|name| name.starts_with("__stasis_function_")),
            "the generated capacity specialization must be re-JITed: {emitted:?}"
        );
        assert!(
            emitted.contains("main"),
            "generic caller main must be re-JITed"
        );
        assert!(
            emitted.contains("tick"),
            "generic caller tick must be re-JITed"
        );
        assert!(reused.contains("render"), "unrelated render must be reused");
        assert!(
            reused.contains("on_code_swap"),
            "unchanged hook must be reused"
        );

        let published =
            commit_play_candidate_between_ticks(&mut active, prepared.candidate, &prepared.package)
                .expect("commit real generic watch candidate");
        assert_eq!(
            published.tick_code_ptr, tick_trampoline,
            "host tick trampoline remains stable across commit"
        );
        assert_eq!(published.render_code_ptr, render_trampoline);
        assert_eq!(
            stasis_dynload::invoke_noarg_i32(published.tick_code_ptr as usize),
            Ok(3),
            "the imported generic source must affect the committed JIT code"
        );
        assert_eq!(
            stasis_dynload::invoke_noarg_i32(published.render_code_ptr as usize),
            Ok(11),
            "nested SoA state must survive the generic code-only swap"
        );
        assert_eq!(
            active.read_global_collection_scalar("world.inner.items", "value", 0),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(7))
        );
        assert_eq!(
            active.read_global_collection_scalar("world.inner.items", "value", 1),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(11))
        );
        assert_eq!(
            active.read_global_collection_scalar("world.inner.items", "active", 1),
            Ok(stasis_compiler::backend::jit::JitScalarValue::Bool(true))
        );
        assert_eq!(
            active.read_global_scalar("untouched"),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(99))
        );

        drop(watcher);
        fs::remove_dir_all(root).expect("remove generic watch fixture");
        stasis_dynload::clear_jit_i32_global_table();
        stasis_dynload::clear_jit_i32_array_global_table();
    }

    #[test]
    fn rejected_between_tick_layout_migration_keeps_old_code_and_state() {
        let _global_guard = crate::jit_test_support::lock();
        stasis_dynload::clear_jit_i32_global_table();

        let source_path = "between_tick_layout_migration.stasis";
        let mut active = JitProcess::new();
        active.upsert_file(source_path, BETWEEN_TICK_LAYOUT_V1);
        active.compile().expect("compile v1");
        let active_package = active
            .build_engine_package(&EngineEntrypoints::runtime_default())
            .expect("build v1 package");
        let active_entrypoints = PlayEntrypoints {
            tick_code_ptr: active_package.tick_code_ptr,
            render_code_ptr: active_package.render_code_ptr,
            swap_receipt: None,
        };
        assert_eq!(active.execute_i32_noarg_by_name("main"), Ok(0));
        assert_eq!(
            stasis_dynload::invoke_noarg_i32(active_entrypoints.tick_code_ptr as usize),
            Ok(11)
        );
        assert_eq!(
            stasis_dynload::invoke_noarg_i32(active_entrypoints.render_code_ptr as usize),
            Ok(0)
        );
        assert_eq!(
            active.read_global_scalar("state.rendered_generation"),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(1))
        );

        let mut candidate = active.staged_candidate();
        candidate.upsert_file(source_path, BETWEEN_TICK_LAYOUT_REJECT);
        candidate
            .compile_staged()
            .expect("compile rejecting candidate");
        let package = candidate
            .build_engine_package(&EngineEntrypoints::runtime_default())
            .expect("build rejecting package");
        let error = commit_play_candidate_between_ticks(&mut active, candidate, &package)
            .expect_err("swap hook must reject at the production boundary");
        assert!(error.contains("rejection"));

        assert_eq!(
            active.read_global_scalar("state.score"),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(11))
        );
        assert_eq!(
            stasis_dynload::invoke_noarg_i32(active_entrypoints.tick_code_ptr as usize),
            Ok(12),
            "the next tick must still execute v1 code against restored v1 state"
        );
        assert_eq!(
            stasis_dynload::invoke_noarg_i32(active_entrypoints.render_code_ptr as usize),
            Ok(0)
        );
        assert_eq!(
            active.read_global_scalar("state.rendered_generation"),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(1)),
            "rejection must restore the v1 render generation with v1 state"
        );

        stasis_dynload::clear_jit_i32_global_table();
    }

    #[test]
    fn runner_rejects_missing_jit_candidate_without_mutating_state() {
        let _global_guard = crate::jit_test_support::lock();
        stasis_dynload::clear_jit_i32_global_table();
        let score_hash = stasis_dynload::StateName::of("score");
        stasis_dynload::stasis_jit_global_i32_store(score_hash, 7);
        let mut active = None;
        let mut applied = false;

        let error = apply_prepared_jit_transaction(RequestId(91), None, &mut active, false, || {
            applied = true;
            SwapCommitResult::success(
                RequestId(91),
                Vec::new(),
                stasis_runner::swap::contracts::CodeGeneration(1),
            )
        })
        .expect_err("missing candidate must reject");

        assert!(error.contains("missing its staged runtime candidate"));
        assert!(!applied, "commit callback must not run");
        assert_eq!(stasis_dynload::stasis_jit_global_i32_load(score_hash), 7);
        stasis_dynload::clear_jit_i32_global_table();
    }

    #[test]
    fn layout_change_without_jit_candidate_requires_restart() {
        let mut applied = false;
        let error = apply_runtime_state_transaction(
            Some(LayoutHash([1; 32])),
            LayoutHash([2; 32]),
            false,
            || {
                applied = true;
                SwapCommitResult::success(
                    RequestId(92),
                    Vec::new(),
                    stasis_runner::swap::contracts::CodeGeneration(1),
                )
            },
        )
        .expect_err("layout-changing fallback backend must reject");

        assert!(error.contains("requires a staged JIT candidate"));
        assert!(!applied, "commit callback must not run");
    }

    #[test]
    fn watched_hook_rejection_restores_mutated_runtime_state() {
        let _global_guard = crate::jit_test_support::lock();
        let mut active = JitProcess::new();
        active.upsert_file(
            "watch_rollback.stasis",
            "global WatchRollback { score: i32; }\nfunction main(): i32 { return 0; }",
        );
        active.compile().expect("active compile");
        let mut candidate = active.staged_candidate();
        candidate.compile_staged().expect("candidate compile");
        stasis_dynload::clear_jit_i32_global_table();
        let name = stasis_dynload::StateName::of("WatchRollback.score");
        *REJECTING_HOOK_GLOBAL.lock().expect("hook global") = name;
        stasis_dynload::stasis_jit_global_i32_store(name, 7);

        let preview = plan_state_migration(
            &active.state_layout(),
            &candidate.state_layout(),
            Vec::new(),
            false,
            None,
        )
        .expect("plan");
        let error = activate_candidate_transactionally(
            Some(&active),
            &candidate,
            &preview,
            true,
            || stasis_dynload::invoke_code_swap_hook(mutating_rejecting_hook as *const () as usize),
            Result::is_ok,
        )
        .expect("runtime transaction should execute")
        .expect_err("hook should reject");

        assert!(error.contains("rejection"));
        assert_eq!(stasis_dynload::stasis_jit_global_i32_load(name), 7);
        stasis_dynload::clear_jit_i32_global_table();
    }

    #[test]
    fn watched_code_only_candidate_bypasses_state_snapshot_limit() {
        let _global_guard = crate::jit_test_support::lock();
        let mut active = JitProcess::new();
        active.upsert_file("watch_large.stasis", "function main(): i32 { return 0; }");
        active.compile().expect("active compile");
        let mut candidate = active.staged_candidate();
        candidate.upsert_file("watch_large.stasis", "function main(): i32 { return 1; }");
        candidate.compile_staged().expect("candidate compile");
        let oversized_len = MAX_STATE_SNAPSHOT_BYTES / std::mem::size_of::<i32>() + 1;
        stasis_dynload::ensure_jit_i32_array_capacity(
            stasis_dynload::StateName::of("test_9002"),
            stasis_dynload::StateName::NONE,
            oversized_len,
        )
        .expect("oversized test storage should allocate");
        assert!(
            stasis_dynload::snapshot_jit_runtime_state_bounded(MAX_STATE_SNAPSHOT_BYTES).is_err()
        );

        let preview = plan_state_migration(
            &active.state_layout(),
            &candidate.state_layout(),
            Vec::new(),
            false,
            None,
        )
        .expect("plan");
        activate_candidate_transactionally(
            Some(&active),
            &candidate,
            &preview,
            false,
            || Ok::<(), String>(()),
            Result::is_ok,
        )
        .expect("hook-free candidate activation should not snapshot state")
        .expect("commit should succeed");

        stasis_dynload::clear_registered_global_memory();
        stasis_dynload::clear_jit_i32_array_global_table();
    }

    #[test]
    fn runner_commit_hook_rejection_restores_migrated_and_hook_state() {
        let _global_guard = crate::jit_test_support::lock();
        stasis_dynload::clear_jit_i32_global_table();
        let mut active = JitProcess::new();
        active.upsert_file(
            "runner_rollback.stasis",
            "global score: i32; function main(): i32 { return score; }",
        );
        active.compile().expect("active compile");
        let mut candidate = active.staged_candidate();
        candidate.upsert_file(
            "runner_rollback.stasis",
            "global score: i32; global added: i32; function main(): i32 { return score + added; }",
        );
        candidate.compile_staged().expect("candidate compile");
        active
            .write_global_scalar(
                "score",
                stasis_compiler::backend::jit::JitScalarValue::I32(7),
            )
            .expect("seed active score");
        let added_hash = stasis_dynload::StateName::of("added");
        stasis_dynload::stasis_jit_global_i32_store(added_hash, 3);
        *REJECTING_HOOK_GLOBAL.lock().expect("hook global") = added_hash;
        let request_id = RequestId(90);
        let hook_fn_id = FnId(2);
        let mut request = stasis_runner::swap::contracts::SwapCommitRequest::new(
            request_id,
            LayoutHash([2; 32]),
            FunctionPatchSet {
                functions: vec![FunctionPatch { fn_id: FnId(1) }],
            },
            Some("on_code_swap".to_string()),
        );
        request.hook_fn_id = Some(hook_fn_id);
        let config = RunnerConfig::default();
        let host_set_contract = expected_host_set(&config);
        attach_host_set(&mut request, &host_set_contract);
        let mut pointer_table = FunctionPointerTable::new();
        let mut hook_runs = 0;
        let mut hook_failures = 0;
        let mut hook_failure_reasons = Vec::new();
        let mut swap_commit_successes = 0;
        let mut swap_commit_failures = 0;
        let mut swap_failure_reasons = Vec::new();
        let mut events = Vec::new();
        let pending_aot_metadata = BTreeMap::new();
        let pending_jit_code_ptr_overrides = BTreeMap::from([(
            request_id,
            vec![JitCodePtrOverride {
                fn_id: hook_fn_id,
                code_ptr: mutating_rejecting_hook as *const () as usize as u64,
            }],
        )]);

        let mut active_candidate = Some(active);
        let result = apply_prepared_jit_transaction(
            request_id,
            Some(candidate),
            &mut active_candidate,
            true,
            || {
                apply_commit_request(
                    request,
                    &mut pointer_table,
                    &config,
                    &host_set_contract,
                    &mut hook_runs,
                    &mut hook_failures,
                    &mut hook_failure_reasons,
                    &mut swap_commit_successes,
                    &mut swap_commit_failures,
                    &mut swap_failure_reasons,
                    &mut events,
                    None,
                    None,
                    &pending_aot_metadata,
                    &pending_jit_code_ptr_overrides,
                )
            },
        )
        .expect("runtime transaction should execute");

        assert_eq!(result.status, SwapCommitStatus::Failed);
        assert_eq!(
            active_candidate
                .as_ref()
                .expect("active candidate retained")
                .read_global_scalar("score"),
            Ok(stasis_compiler::backend::jit::JitScalarValue::I32(7))
        );
        assert_eq!(stasis_dynload::stasis_jit_global_i32_load(added_hash), 3);
        assert_eq!(pointer_table.generation().0, 0);
        assert_eq!(hook_runs, 1);
        assert_eq!(hook_failures, 1);
        assert_eq!(swap_commit_successes, 0);
        assert_eq!(swap_commit_failures, 1);
        stasis_dynload::clear_jit_i32_global_table();
    }

    #[test]
    fn code_only_commit_without_hook_bypasses_state_snapshot_limit() {
        let _global_guard = crate::jit_test_support::lock();
        let _jit = JitProcess::new();
        let oversized_len = MAX_STATE_SNAPSHOT_BYTES / std::mem::size_of::<i32>() + 1;
        stasis_dynload::ensure_jit_i32_array_capacity(
            stasis_dynload::StateName::of("test_9001"),
            stasis_dynload::StateName::NONE,
            oversized_len,
        )
        .expect("oversized test storage should allocate");
        assert!(
            stasis_dynload::snapshot_jit_runtime_state_bounded(MAX_STATE_SNAPSHOT_BYTES).is_err()
        );

        let result = apply_runtime_state_transaction(
            Some(LayoutHash([1; 32])),
            LayoutHash([1; 32]),
            false,
            || {
                SwapCommitResult::success(
                    RequestId(91),
                    Vec::new(),
                    stasis_runner::swap::contracts::CodeGeneration(1),
                )
            },
        )
        .expect("code-only transaction should not snapshot state");

        assert_eq!(result.status, SwapCommitStatus::Success);
        stasis_dynload::clear_registered_global_memory();
        stasis_dynload::clear_jit_i32_array_global_table();
    }

    #[test]
    fn resolve_host_set_contract_prefers_explicit_config_profile_over_env() {
        let config = RunnerConfig {
            target_mode: TargetMode::AotProd,
            host_set_profile: Some("dev".to_string()),
            host_set_registry_file: None,
            ..RunnerConfig::default()
        };
        with_env_var_set(STASIS_HOST_SET_PROFILE_ENV, "prod", || {
            let contract =
                resolve_host_set_contract(&config).expect("host-set contract should resolve");
            assert_eq!(contract.host_set_id, "stasis-dev");
        });
    }

    #[test]
    fn resolve_host_set_contract_prefers_env_profile_over_target_mode_inference() {
        let config = RunnerConfig {
            target_mode: TargetMode::AotProd,
            host_set_profile: None,
            host_set_registry_file: None,
            ..RunnerConfig::default()
        };
        with_env_var_set(STASIS_HOST_SET_PROFILE_ENV, "dev", || {
            let contract =
                resolve_host_set_contract(&config).expect("host-set contract should resolve");
            assert_eq!(contract.host_set_id, "stasis-dev");
        });
    }

    #[test]
    fn resolve_host_set_contract_uses_registry_file_from_env_when_set() {
        let config = RunnerConfig {
            target_mode: TargetMode::JitDev,
            host_set_profile: Some("dev".to_string()),
            host_set_registry_file: None,
            ..RunnerConfig::default()
        };
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let tmp: PathBuf = std::env::temp_dir().join(format!(
            "stasis_host_set_registry_env_resolution_{}.json",
            stamp
        ));
        fs::write(
            &tmp,
            "{\"profiles\":{\"dev\":{\"id\":\"editor-host\",\"hash\":\"000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\"}}}",
        )
        .expect("write registry");

        let tmp_str = tmp.to_string_lossy().to_string();
        with_env_var_set(STASIS_HOST_SET_REGISTRY_FILE_ENV, &tmp_str, || {
            let contract =
                resolve_host_set_contract(&config).expect("host-set contract should resolve");
            assert_eq!(contract.host_set_id, "editor-host");
            assert_eq!(contract.host_set_hash[0], 0);
            assert_eq!(contract.host_set_hash[31], 31);
        });

        fs::remove_file(&tmp).ok();
    }

    #[test]
    fn apply_commit_request_rejects_missing_host_set_contract_metadata() {
        let request_id = RequestId(44);
        let request = stasis_runner::swap::contracts::SwapCommitRequest::new(
            request_id,
            LayoutHash([7; 32]),
            FunctionPatchSet {
                functions: vec![FunctionPatch { fn_id: FnId(9) }],
            },
            None,
        );

        let mut pointer_table = FunctionPointerTable::new();
        let config = RunnerConfig::default();
        let host_set_contract = expected_host_set(&config);
        let mut hook_runs = 0u32;
        let mut hook_failures = 0u32;
        let mut hook_failure_reasons = Vec::new();
        let mut swap_commit_successes = 0u32;
        let mut swap_commit_failures = 0u32;
        let mut swap_failure_reasons = Vec::new();
        let mut events = Vec::new();
        let pending_aot_metadata: BTreeMap<RequestId, PendingAotCompileMetadata> = BTreeMap::new();
        let pending_jit_code_ptr_overrides: BTreeMap<RequestId, Vec<JitCodePtrOverride>> =
            BTreeMap::new();

        let result = apply_commit_request(
            request,
            &mut pointer_table,
            &config,
            &host_set_contract,
            &mut hook_runs,
            &mut hook_failures,
            &mut hook_failure_reasons,
            &mut swap_commit_successes,
            &mut swap_commit_failures,
            &mut swap_failure_reasons,
            &mut events,
            None,
            None,
            &pending_aot_metadata,
            &pending_jit_code_ptr_overrides,
        );

        assert_eq!(result.status, SwapCommitStatus::Failed);
        assert_eq!(hook_runs, 0);
        assert_eq!(hook_failures, 0);
        assert_eq!(swap_commit_successes, 0);
        assert_eq!(swap_commit_failures, 1);
        assert!(
            result
                .error
                .as_deref()
                .is_some_and(|error| error.contains("host-set contract mismatch")),
            "expected host-set contract mismatch error, got {:?}",
            result.error
        );
        assert_eq!(swap_failure_reasons.len(), 1);
        assert!(swap_failure_reasons[0].contains("host-set contract mismatch"));
        assert_eq!(pointer_table.generation().0, 0);
        assert!(pointer_table.code_ptr(FnId(9)).is_none());
        assert!(events.is_empty());
    }

    #[test]
    fn resolve_play_watch_dir_defaults_to_dot_for_basename_entry() {
        let resolved = resolve_play_watch_dir(Path::new("flappy.stasis"), None);
        assert_eq!(resolved, PathBuf::from("."));
    }

    #[test]
    fn resolve_play_window_title_prefers_project_name_and_falls_back_to_entry() {
        let entry = Path::new("src/main.stasis");
        assert_eq!(
            resolve_play_window_title(entry, Some("Chess TD")),
            "Chess TD"
        );
        assert_eq!(resolve_play_window_title(entry, None), "main.stasis");
        assert_eq!(resolve_play_window_title(entry, Some("")), "main.stasis");
    }

    #[test]
    fn resolve_play_watch_dir_ignores_empty_explicit_watch_dir() {
        let resolved = resolve_play_watch_dir(Path::new("flappy.stasis"), Some(Path::new("")));
        assert_eq!(resolved, PathBuf::from("."));
    }

    #[test]
    fn resolve_play_watch_dir_uses_parent_when_present() {
        let resolved = resolve_play_watch_dir(Path::new("samples/game.stasis"), None);
        assert_eq!(resolved, PathBuf::from("samples"));
    }

    #[test]
    fn resolve_play_watch_dir_prefers_explicit_watch_dir() {
        let resolved = resolve_play_watch_dir(
            Path::new("samples/game.stasis"),
            Some(Path::new("override")),
        );
        assert_eq!(resolved, PathBuf::from("override"));
    }

    #[test]
    fn standalone_play_root_supports_entry_imports_in_sibling_directory() {
        let _global_guard = crate::jit_test_support::lock();
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let project = std::env::temp_dir().join(format!("stasis_play_project_{stamp}"));
        let src = project.join("src");
        let lib = project.join("lib");
        fs::create_dir_all(&src).expect("create src");
        fs::create_dir_all(&lib).expect("create lib");
        let entry = src.join("main.stasis");
        fs::write(
            &entry,
            "import \"../lib/helper.stasis\";\nfunction main(): i32 { return helper(); }\n",
        )
        .expect("write entry");
        fs::write(
            lib.join("helper.stasis"),
            "function helper(): i32 { return 7; }\n",
        )
        .expect("write helper");
        let entry = entry.canonicalize().expect("canonical entry");
        let watch_dir = project.canonicalize().expect("canonical project");
        let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("canonical repository");

        let selected =
            resolve_play_project_root(&entry, &watch_dir, &repository).expect("project root");
        assert_eq!(selected, watch_dir);
        let mut jit = JitProcess::new();
        jit.set_project_root(selected.to_string_lossy())
            .expect("set project root");
        jit.upsert_file(
            entry.to_string_lossy().to_string(),
            fs::read_to_string(&entry).expect("read entry"),
        );
        jit.compile().expect("compile standalone project");
        assert_eq!(
            jit.execute_i32_noarg_by_name("main").expect("execute main"),
            7
        );

        fs::remove_dir_all(&project).ok();
    }

    #[test]
    fn play_project_root_prefers_manifest_above_nested_entry_directory() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let project = std::env::temp_dir().join(format!("stasis_play_manifest_root_{stamp}"));
        let source_dir = project.join("src");
        fs::create_dir_all(&source_dir).expect("create source directory");
        fs::write(
            project.join("stasis.json"),
            r#"{"manifest_version":1,"name":"fixture","entry":"src/main.stasis"}"#,
        )
        .expect("write manifest");
        let entry = source_dir.join("main.stasis");
        fs::write(&entry, "function main(): i32 { return 0; }\n").expect("write entry");
        let entry = entry.canonicalize().expect("canonical entry");
        let source_dir = source_dir
            .canonicalize()
            .expect("canonical source directory");
        let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("canonical repository");

        let selected = resolve_play_project_root(&entry, &source_dir, &repository)
            .expect("resolve project root");
        assert_eq!(selected, project.canonicalize().expect("canonical project"));
        fs::remove_dir_all(&project).ok();
    }

    #[test]
    fn live_play_uses_configured_project_root_above_entry_watch_directory() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let project = std::env::temp_dir().join(format!("stasis_live_play_project_{stamp}"));
        let src = project.join("src");
        fs::create_dir_all(&src).expect("create src");
        let entry = src.join("main.stasis");
        fs::write(&entry, "function main(): i32 { return 0; }\n").expect("write entry");
        let entry = entry.canonicalize().expect("canonical entry");
        let project = project.canonicalize().expect("canonical project");

        let selected = resolve_live_play_project_root(&entry, &project).expect("live project root");
        assert_eq!(selected, project);

        fs::remove_dir_all(&project).ok();
    }

    #[test]
    fn play_prepares_manifest_assets_in_a_source_relative_cache_mirror() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("stasis_play_assets_{stamp}"));
        let source_dir = root.join("src");
        let asset_dir = root.join("assets/fonts");
        fs::create_dir_all(&source_dir).expect("create source directory");
        fs::create_dir_all(&asset_dir).expect("create asset directory");
        let font = b"font fixture";
        fs::write(asset_dir.join("ui.ttf"), font).expect("write font");
        let manifest = serde_json::json!({
            "schema": "stasis-assets",
            "version": 2,
            "assets": [{
                "id": "ui",
                "path": "assets/fonts/ui.ttf",
                "content_sha256": stasis_assets::sha256_bytes(font),
                "format": { "kind": "font", "encoding": "ttf" },
                "dependencies": []
            }]
        });
        fs::write(
            root.join(DEFAULT_ASSET_MANIFEST_PATH),
            serde_json::to_vec_pretty(&manifest).expect("encode manifest"),
        )
        .expect("write manifest");

        let working_dir = prepare_play_asset_working_dir(&source_dir).expect("prepare play assets");

        // A record stages privately; preparing it must not clear play's staging.
        let record_staging = play_asset_staging_dir(true);
        let record_dir = prepare_play_asset_working_dir_in(&source_dir, &record_staging)
            .expect("prepare record assets");
        assert_ne!(record_dir, working_dir);
        assert!(record_dir.starts_with(root.join(".stasis_cache/record-assets")));
        assert!(working_dir.join("../assets/fonts/ui.ttf").is_file());
        assert!(record_dir.join("../assets/fonts/ui.ttf").is_file());
        assert_eq!(
            prepared_play_asset_root(&root, &record_dir, &record_staging),
            Some(root.join(&record_staging))
        );

        assert_eq!(working_dir, root.join(".stasis_cache/play-assets/src"));
        assert_eq!(
            fs::read(working_dir.join("../assets/fonts/ui.ttf")).expect("read prepared font"),
            font
        );
        assert!(root.join(".stasis_cache/assets").is_dir());
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn play_asset_source_directory_follows_entry_with_root_scoped_watching() {
        let root = PathBuf::from("project");
        let entry = root.join("tests/qa_scenario.stasis");
        assert_eq!(
            resolve_play_asset_source_dir(&entry, &root),
            root.join("tests")
        );
        assert_eq!(
            resolve_play_asset_source_dir(Path::new("outside/game.stasis"), &root),
            root
        );
    }

    #[test]
    fn apply_commit_request_uses_jit_code_ptr_overrides_when_present() {
        let request_id = RequestId(44);
        let mut request = stasis_runner::swap::contracts::SwapCommitRequest::new(
            request_id,
            LayoutHash([7; 32]),
            FunctionPatchSet {
                functions: vec![FunctionPatch { fn_id: FnId(9) }],
            },
            None,
        );

        let mut pointer_table = FunctionPointerTable::new();
        let config = RunnerConfig::default();
        let host_set_contract = expected_host_set(&config);
        attach_host_set(&mut request, &host_set_contract);
        let mut hook_runs = 0u32;
        let mut hook_failures = 0u32;
        let mut hook_failure_reasons = Vec::new();
        let mut swap_commit_successes = 0u32;
        let mut swap_commit_failures = 0u32;
        let mut swap_failure_reasons = Vec::new();
        let mut events = Vec::new();
        let pending_aot_metadata: BTreeMap<RequestId, PendingAotCompileMetadata> = BTreeMap::new();
        let mut pending_jit_code_ptr_overrides: BTreeMap<RequestId, Vec<JitCodePtrOverride>> =
            BTreeMap::new();
        pending_jit_code_ptr_overrides.insert(
            request_id,
            vec![JitCodePtrOverride {
                fn_id: FnId(9),
                code_ptr: 0x9988,
            }],
        );

        let result = apply_commit_request(
            request,
            &mut pointer_table,
            &config,
            &host_set_contract,
            &mut hook_runs,
            &mut hook_failures,
            &mut hook_failure_reasons,
            &mut swap_commit_successes,
            &mut swap_commit_failures,
            &mut swap_failure_reasons,
            &mut events,
            None,
            None,
            &pending_aot_metadata,
            &pending_jit_code_ptr_overrides,
        );

        assert_eq!(result.status, SwapCommitStatus::Success);
        assert_eq!(swap_commit_successes, 1);
        assert_eq!(
            pointer_table.code_ptr(FnId(9)),
            Some(stasis_jit::CodePtr(0x9988))
        );
    }

    #[test]
    fn apply_commit_request_rejects_jit_hook_missing_hook_fn_id_when_overrides_present() {
        let request_id = RequestId(44);
        let mut request = stasis_runner::swap::contracts::SwapCommitRequest::new(
            request_id,
            LayoutHash([7; 32]),
            FunctionPatchSet {
                functions: vec![FunctionPatch { fn_id: FnId(9) }],
            },
            Some("on_code_swap".to_string()),
        );
        request.hook_fn_id = None;

        let mut pointer_table = FunctionPointerTable::new();
        let config = RunnerConfig {
            runtime_launch: false,
            ..RunnerConfig::default()
        };
        let host_set_contract = expected_host_set(&config);
        attach_host_set(&mut request, &host_set_contract);
        let mut hook_runs = 0u32;
        let mut hook_failures = 0u32;
        let mut hook_failure_reasons = Vec::new();
        let mut swap_commit_successes = 0u32;
        let mut swap_commit_failures = 0u32;
        let mut swap_failure_reasons = Vec::new();
        let mut events = Vec::new();
        let pending_aot_metadata: BTreeMap<RequestId, PendingAotCompileMetadata> = BTreeMap::new();
        let mut pending_jit_code_ptr_overrides: BTreeMap<RequestId, Vec<JitCodePtrOverride>> =
            BTreeMap::new();
        pending_jit_code_ptr_overrides.insert(
            request_id,
            vec![JitCodePtrOverride {
                fn_id: FnId(9),
                code_ptr: 0x9988,
            }],
        );

        let result = apply_commit_request(
            request,
            &mut pointer_table,
            &config,
            &host_set_contract,
            &mut hook_runs,
            &mut hook_failures,
            &mut hook_failure_reasons,
            &mut swap_commit_successes,
            &mut swap_commit_failures,
            &mut swap_failure_reasons,
            &mut events,
            None,
            None,
            &pending_aot_metadata,
            &pending_jit_code_ptr_overrides,
        );

        assert_eq!(result.status, SwapCommitStatus::Failed);
        assert_eq!(hook_runs, 1);
        assert_eq!(hook_failures, 1);
        assert_eq!(swap_commit_successes, 0);
        assert_eq!(swap_commit_failures, 1);
        assert!(
            result
                .error
                .as_deref()
                .is_some_and(|error| error.contains("missing hook_fn_id")),
            "expected missing hook_fn_id error, got {:?}",
            result.error
        );
        assert_eq!(pointer_table.generation().0, 0);
        assert!(pointer_table.code_ptr(FnId(9)).is_none());
    }

    #[test]
    fn apply_commit_request_rejects_jit_hook_missing_code_ptr_override_entry() {
        let request_id = RequestId(44);
        let mut request = stasis_runner::swap::contracts::SwapCommitRequest::new(
            request_id,
            LayoutHash([7; 32]),
            FunctionPatchSet {
                functions: vec![FunctionPatch { fn_id: FnId(9) }],
            },
            Some("on_code_swap".to_string()),
        );
        request.hook_fn_id = Some(FnId(7));

        let mut pointer_table = FunctionPointerTable::new();
        let config = RunnerConfig {
            runtime_launch: false,
            ..RunnerConfig::default()
        };
        let host_set_contract = expected_host_set(&config);
        attach_host_set(&mut request, &host_set_contract);
        let mut hook_runs = 0u32;
        let mut hook_failures = 0u32;
        let mut hook_failure_reasons = Vec::new();
        let mut swap_commit_successes = 0u32;
        let mut swap_commit_failures = 0u32;
        let mut swap_failure_reasons = Vec::new();
        let mut events = Vec::new();
        let pending_aot_metadata: BTreeMap<RequestId, PendingAotCompileMetadata> = BTreeMap::new();
        let mut pending_jit_code_ptr_overrides: BTreeMap<RequestId, Vec<JitCodePtrOverride>> =
            BTreeMap::new();
        // Override exists, but not for hook fn id 7, so hook dispatch is unresolved.
        pending_jit_code_ptr_overrides.insert(
            request_id,
            vec![JitCodePtrOverride {
                fn_id: FnId(9),
                code_ptr: 0x9988,
            }],
        );

        let result = apply_commit_request(
            request,
            &mut pointer_table,
            &config,
            &host_set_contract,
            &mut hook_runs,
            &mut hook_failures,
            &mut hook_failure_reasons,
            &mut swap_commit_successes,
            &mut swap_commit_failures,
            &mut swap_failure_reasons,
            &mut events,
            None,
            None,
            &pending_aot_metadata,
            &pending_jit_code_ptr_overrides,
        );

        assert_eq!(result.status, SwapCommitStatus::Failed);
        assert_eq!(hook_runs, 1);
        assert_eq!(hook_failures, 1);
        assert_eq!(swap_commit_successes, 0);
        assert_eq!(swap_commit_failures, 1);
        assert!(
            result
                .error
                .as_deref()
                .is_some_and(|error| error.contains("missing JIT hook code pointer override")),
            "expected missing hook code ptr override error, got {:?}",
            result.error
        );
        assert_eq!(pointer_table.generation().0, 0);
        assert!(pointer_table.code_ptr(FnId(9)).is_none());
    }

    #[test]
    fn jit_hook_failure_preserves_previous_generation() {
        let mut pointer_table = FunctionPointerTable::new();
        let config = RunnerConfig {
            runtime_launch: false,
            ..RunnerConfig::default()
        };
        let host_set_contract = expected_host_set(&config);
        let pending_aot_metadata: BTreeMap<RequestId, PendingAotCompileMetadata> = BTreeMap::new();
        let pending_jit_code_ptr_overrides: BTreeMap<RequestId, Vec<JitCodePtrOverride>> =
            BTreeMap::new();

        let mut hook_runs = 0u32;
        let mut hook_failures = 0u32;
        let mut hook_failure_reasons = Vec::new();
        let mut swap_commit_successes = 0u32;
        let mut swap_commit_failures = 0u32;
        let mut swap_failure_reasons = Vec::new();
        let mut events = Vec::new();

        let first_request_id = RequestId(44);
        let mut first_request = stasis_runner::swap::contracts::SwapCommitRequest::new(
            first_request_id,
            LayoutHash([7; 32]),
            FunctionPatchSet {
                functions: vec![FunctionPatch { fn_id: FnId(9) }],
            },
            None,
        );
        attach_host_set(&mut first_request, &host_set_contract);
        let first = apply_commit_request(
            first_request,
            &mut pointer_table,
            &config,
            &host_set_contract,
            &mut hook_runs,
            &mut hook_failures,
            &mut hook_failure_reasons,
            &mut swap_commit_successes,
            &mut swap_commit_failures,
            &mut swap_failure_reasons,
            &mut events,
            None,
            None,
            &pending_aot_metadata,
            &pending_jit_code_ptr_overrides,
        );
        assert_eq!(first.status, SwapCommitStatus::Success);
        assert_eq!(pointer_table.generation().0, 1);
        let ptr_after_first = pointer_table.code_ptr(FnId(9));
        assert!(ptr_after_first.is_some());

        let second_request_id = RequestId(45);
        let mut second_request = stasis_runner::swap::contracts::SwapCommitRequest::new(
            second_request_id,
            LayoutHash([7; 32]),
            FunctionPatchSet {
                functions: vec![FunctionPatch { fn_id: FnId(9) }],
            },
            Some("on_code_swap".to_string()),
        );
        attach_host_set(&mut second_request, &host_set_contract);
        second_request.hook_fn_id = Some(FnId(7));
        let mut second_overrides: BTreeMap<RequestId, Vec<JitCodePtrOverride>> = BTreeMap::new();
        // Note: override list doesn't include hook fn id 7, so commit must abort before swap.
        second_overrides.insert(
            second_request_id,
            vec![JitCodePtrOverride {
                fn_id: FnId(9),
                code_ptr: 0x9988,
            }],
        );

        let second = apply_commit_request(
            second_request,
            &mut pointer_table,
            &config,
            &host_set_contract,
            &mut hook_runs,
            &mut hook_failures,
            &mut hook_failure_reasons,
            &mut swap_commit_successes,
            &mut swap_commit_failures,
            &mut swap_failure_reasons,
            &mut events,
            None,
            None,
            &pending_aot_metadata,
            &second_overrides,
        );
        assert_eq!(second.status, SwapCommitStatus::Failed);
        assert_eq!(pointer_table.generation().0, 1);
        assert_eq!(pointer_table.code_ptr(FnId(9)), ptr_after_first);
    }

    #[test]
    fn aot_native_hook_skips_when_disabled() {
        let request_id = RequestId(44);
        let mut request = stasis_runner::swap::contracts::SwapCommitRequest::new(
            request_id,
            LayoutHash([7; 32]),
            FunctionPatchSet {
                functions: vec![FunctionPatch { fn_id: FnId(9) }],
            },
            Some("on_code_swap".to_string()),
        );
        request.hook_fn_id = Some(FnId(7));

        let mut pointer_table = FunctionPointerTable::new();
        let config = RunnerConfig {
            target_mode: TargetMode::AotProd,
            runtime_launch: false,
            ..RunnerConfig::default()
        };
        let host_set_contract = expected_host_set(&config);
        attach_host_set(&mut request, &host_set_contract);
        let mut hook_runs = 0u32;
        let mut hook_failures = 0u32;
        let mut hook_failure_reasons = Vec::new();
        let mut swap_commit_successes = 0u32;
        let mut swap_commit_failures = 0u32;
        let mut swap_failure_reasons = Vec::new();
        let mut events = Vec::new();
        let pending_aot_metadata: BTreeMap<RequestId, PendingAotCompileMetadata> = BTreeMap::new();
        let pending_jit_code_ptr_overrides: BTreeMap<RequestId, Vec<JitCodePtrOverride>> =
            BTreeMap::new();

        let result = apply_commit_request(
            request,
            &mut pointer_table,
            &config,
            &host_set_contract,
            &mut hook_runs,
            &mut hook_failures,
            &mut hook_failure_reasons,
            &mut swap_commit_successes,
            &mut swap_commit_failures,
            &mut swap_failure_reasons,
            &mut events,
            None,
            None,
            &pending_aot_metadata,
            &pending_jit_code_ptr_overrides,
        );

        assert_eq!(result.status, SwapCommitStatus::Success);
        assert_eq!(hook_runs, 0);
        assert_eq!(hook_failures, 0);
        assert_eq!(swap_commit_successes, 1);
        assert_eq!(swap_commit_failures, 0);
        assert_eq!(pointer_table.generation().0, 1);
    }

    #[test]
    fn aot_native_hook_rejects_missing_metadata_when_enabled() {
        with_env_var_set("STASIS_AOT_EXECUTE_NATIVE_HOOK", "1", || {
            let request_id = RequestId(44);
            let mut request = stasis_runner::swap::contracts::SwapCommitRequest::new(
                request_id,
                LayoutHash([7; 32]),
                FunctionPatchSet {
                    functions: vec![FunctionPatch { fn_id: FnId(9) }],
                },
                Some("on_code_swap".to_string()),
            );
            request.hook_fn_id = Some(FnId(7));

            let mut pointer_table = FunctionPointerTable::new();
            let config = RunnerConfig {
                target_mode: TargetMode::AotProd,
                runtime_launch: false,
                ..RunnerConfig::default()
            };
            let host_set_contract = expected_host_set(&config);
            attach_host_set(&mut request, &host_set_contract);
            let mut hook_runs = 0u32;
            let mut hook_failures = 0u32;
            let mut hook_failure_reasons = Vec::new();
            let mut swap_commit_successes = 0u32;
            let mut swap_commit_failures = 0u32;
            let mut swap_failure_reasons = Vec::new();
            let mut events = Vec::new();
            let pending_aot_metadata: BTreeMap<RequestId, PendingAotCompileMetadata> =
                BTreeMap::new();
            let pending_jit_code_ptr_overrides: BTreeMap<RequestId, Vec<JitCodePtrOverride>> =
                BTreeMap::new();

            let result = apply_commit_request(
                request,
                &mut pointer_table,
                &config,
                &host_set_contract,
                &mut hook_runs,
                &mut hook_failures,
                &mut hook_failure_reasons,
                &mut swap_commit_successes,
                &mut swap_commit_failures,
                &mut swap_failure_reasons,
                &mut events,
                None,
                None,
                &pending_aot_metadata,
                &pending_jit_code_ptr_overrides,
            );

            assert_eq!(result.status, SwapCommitStatus::Failed);
            assert_eq!(hook_runs, 1);
            assert_eq!(hook_failures, 1);
            assert_eq!(swap_commit_successes, 0);
            assert_eq!(swap_commit_failures, 1);
            assert!(
                result.error.as_deref().is_some_and(|error| {
                    error.contains("missing AOT compile metadata")
                        || error.contains("missing AOT compile")
                }),
                "expected missing AOT metadata error, got {:?}",
                result.error
            );
            assert_eq!(pointer_table.generation().0, 0);
        });
    }

    #[cfg(windows)]
    #[test]
    fn aot_native_hook_executes_hook_export_and_mutates_state_when_enabled() {
        let _global_guard = crate::jit_test_support::lock();
        fn find_lld_link() -> Option<PathBuf> {
            let candidates = [
                r"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\Llvm\x64\bin\lld-link.exe",
                r"C:\Program Files\Microsoft Visual Studio\2022\BuildTools\VC\Tools\Llvm\x64\bin\lld-link.exe",
            ];
            candidates
                .iter()
                .map(PathBuf::from)
                .find(|path| path.exists())
        }

        let Some(linker_path) = find_lld_link() else {
            return;
        };

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_aot_hook_exec_{stamp}"));
        fs::create_dir_all(&temp_root).expect("create temp root");
        let source = temp_root.join("game.stasis");
        fs::write(
            &source,
            "global State { hook_runs: i32; }\nfunction on_code_swap(): void { State.hook_runs += 1; return; }\nfunction main(): i32 { return State.hook_runs; }\n",
        )
        .expect("write source");

        let compile_config = stasis_jit::AotCompileConfig::default();
        let link_config = stasis_jit::AotLinkConfig {
            linker_path: Some(linker_path),
            runtime_lib_paths: vec![],
            target: stasis_jit::AotTarget::default(),
        };
        let artifact_root = temp_root.join("aot_artifacts");
        let mut backend = IncrementalCompilerBackend::with_aot_compile_and_link_config(
            compile_config,
            link_config,
            artifact_root,
            true,
        );

        let request_id = RequestId(18_700);
        let compiled = backend.compile(CompileRequest::new(
            request_id,
            vec![source],
            TargetMode::AotProd,
        ));
        if compiled.status != CompileStatus::Success {
            fs::remove_dir_all(&temp_root).ok();
            return;
        }

        let linked_image = compiled
            .aot_linked_image_path
            .as_ref()
            .expect("linked image path should exist");
        let hook_fn_id = compiled
            .hook_fn_id
            .expect("hook_fn_id should be populated for on_code_swap");
        let symbols = compiled
            .aot_function_symbols
            .clone()
            .expect("AotProd compile should emit function symbols");
        if symbols.len() != 2 {
            fs::remove_dir_all(&temp_root).ok();
            return;
        }
        let main_export = symbols
            .iter()
            .find(|entry| entry.fn_id != hook_fn_id)
            .map(|entry| entry.symbol.clone())
            .expect("main export should exist");

        // Keep the image loaded so the hook call inside apply_commit_request mutates the same module instance.
        let library = stasis_dynload::Library::load(linked_image).expect("load linked image");
        let main_ptr = library
            .symbol_address(&main_export)
            .expect("resolve main export");
        let before = stasis_dynload::invoke_noarg_i32(main_ptr).expect("invoke main");
        assert_eq!(before, 0);

        let mut pending_aot_metadata: BTreeMap<RequestId, PendingAotCompileMetadata> =
            BTreeMap::new();
        pending_aot_metadata.insert(
            request_id,
            PendingAotCompileMetadata {
                linked_image_path: Some(linked_image.clone()),
                linked_image_size_bytes: compiled.aot_linked_image_size_bytes,
                function_symbols: Some(symbols),
                hot_render_policy: None,
            },
        );
        let pending_jit_code_ptr_overrides: BTreeMap<RequestId, Vec<JitCodePtrOverride>> =
            BTreeMap::new();

        let mut commit_request = stasis_runner::swap::contracts::SwapCommitRequest::new(
            request_id,
            compiled.layout_hash.expect("layout hash should exist"),
            compiled
                .fn_patch_set
                .expect("patch set should exist for successful compile"),
            compiled.hook_symbol.clone(),
        );
        commit_request.hook_fn_id = Some(hook_fn_id);

        let mut pointer_table = FunctionPointerTable::new();
        let config = RunnerConfig {
            target_mode: TargetMode::AotProd,
            runtime_launch: false,
            aot_probe_loadability: false,
            ..RunnerConfig::default()
        };
        let host_set_contract = expected_host_set(&config);
        attach_host_set(&mut commit_request, &host_set_contract);
        let mut hook_runs = 0u32;
        let mut hook_failures = 0u32;
        let mut hook_failure_reasons = Vec::new();
        let mut swap_commit_successes = 0u32;
        let mut swap_commit_failures = 0u32;
        let mut swap_failure_reasons = Vec::new();
        let mut events = Vec::new();

        with_env_var_set("STASIS_AOT_EXECUTE_NATIVE_HOOK", "1", || {
            let result = apply_commit_request(
                commit_request,
                &mut pointer_table,
                &config,
                &host_set_contract,
                &mut hook_runs,
                &mut hook_failures,
                &mut hook_failure_reasons,
                &mut swap_commit_successes,
                &mut swap_commit_failures,
                &mut swap_failure_reasons,
                &mut events,
                None,
                None,
                &pending_aot_metadata,
                &pending_jit_code_ptr_overrides,
            );
            assert_eq!(result.status, SwapCommitStatus::Success);
        });

        let after = stasis_dynload::invoke_noarg_i32(main_ptr).expect("invoke main after hook");
        assert_eq!(after, 1);

        drop(library);
        fs::remove_dir_all(&temp_root).ok();
    }

    #[test]
    fn hook_failure_reason_preserves_previous_generation() {
        let mut pointer_table = FunctionPointerTable::new();
        let config = RunnerConfig {
            runtime_launch: false,
            ..RunnerConfig::default()
        };
        let host_set_contract = expected_host_set(&config);
        let pending_aot_metadata: BTreeMap<RequestId, PendingAotCompileMetadata> = BTreeMap::new();
        let pending_jit_code_ptr_overrides: BTreeMap<RequestId, Vec<JitCodePtrOverride>> =
            BTreeMap::new();

        let mut hook_runs = 0u32;
        let mut hook_failures = 0u32;
        let mut hook_failure_reasons = Vec::new();
        let mut swap_commit_successes = 0u32;
        let mut swap_commit_failures = 0u32;
        let mut swap_failure_reasons = Vec::new();
        let mut events = Vec::new();

        let first_request_id = RequestId(44);
        let mut first_request = stasis_runner::swap::contracts::SwapCommitRequest::new(
            first_request_id,
            LayoutHash([7; 32]),
            FunctionPatchSet {
                functions: vec![FunctionPatch { fn_id: FnId(9) }],
            },
            None,
        );
        attach_host_set(&mut first_request, &host_set_contract);
        let first = apply_commit_request(
            first_request,
            &mut pointer_table,
            &config,
            &host_set_contract,
            &mut hook_runs,
            &mut hook_failures,
            &mut hook_failure_reasons,
            &mut swap_commit_successes,
            &mut swap_commit_failures,
            &mut swap_failure_reasons,
            &mut events,
            None,
            None,
            &pending_aot_metadata,
            &pending_jit_code_ptr_overrides,
        );
        assert_eq!(first.status, SwapCommitStatus::Success);
        assert_eq!(pointer_table.generation().0, 1);
        let ptr_after_first = pointer_table.code_ptr(FnId(9));
        assert!(ptr_after_first.is_some());

        let reason = "state invariant mismatch".to_string();
        let second_request_id = RequestId(45);
        let mut second_request = stasis_runner::swap::contracts::SwapCommitRequest::new(
            second_request_id,
            LayoutHash([7; 32]),
            FunctionPatchSet {
                functions: vec![FunctionPatch { fn_id: FnId(9) }],
            },
            Some("on_code_swap".to_string()),
        );
        attach_host_set(&mut second_request, &host_set_contract);
        let second = apply_commit_request(
            second_request,
            &mut pointer_table,
            &config,
            &host_set_contract,
            &mut hook_runs,
            &mut hook_failures,
            &mut hook_failure_reasons,
            &mut swap_commit_successes,
            &mut swap_commit_failures,
            &mut swap_failure_reasons,
            &mut events,
            Some(&reason),
            None,
            &pending_aot_metadata,
            &pending_jit_code_ptr_overrides,
        );
        assert_eq!(second.status, SwapCommitStatus::Failed);
        assert_eq!(pointer_table.generation().0, 1);
        assert_eq!(pointer_table.code_ptr(FnId(9)), ptr_after_first);
        assert_eq!(swap_commit_successes, 1);
        assert_eq!(swap_commit_failures, 1);
        assert_eq!(hook_failures, 1);
    }

    #[test]
    fn runner_loop_compiles_and_commits_one_change() {
        let config = RunnerConfig {
            max_ticks: 200,
            tick_sleep_micros: 0,
            window: None,
            inject_file_change: Some(PathBuf::from(
                "samples/brickout_revenge/brickout_revenge_v1.stasis",
            )),
            watch_directory: None,
            target_mode: TargetMode::JitDev,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: false,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_default_backend(config);
        assert_eq!(summary.compile_successes, 1);
        assert_eq!(summary.compile_failures, 0);
        assert_eq!(summary.compile_diagnostics.len(), 0);
        assert_eq!(summary.hook_runs, 1);
        assert_eq!(summary.hook_failures, 0);
        assert_eq!(summary.hook_failure_reasons.len(), 0);
        assert_eq!(summary.swap_commit_successes, 1);
        assert_eq!(summary.swap_commit_failures, 0);
        assert_eq!(summary.swap_failure_reasons.len(), 0);
        assert_eq!(summary.swap_indicator_armed_count, 1);
        assert_eq!(summary.swap_flash_peak_ticks, SWAP_FLASH_TICKS_MAX);
        assert!(summary.swap_flash_ticks_remaining < SWAP_FLASH_TICKS_MAX);
        assert!(summary.window.is_none());
        assert_eq!(summary.last_swap_status, Some(SwapCommitStatus::Success));
        assert!(!summary.has_in_flight_work);
        assert_eq!(summary.events.len(), 5);
        assert!(matches!(
            summary.events[4],
            RunnerEvent::Summary {
                compile_successes: 1,
                compile_failures: 0,
                swap_commit_successes: 1,
                swap_commit_failures: 0,
                swap_indicator_armed_count: 1,
                swap_flash_peak_ticks: SWAP_FLASH_TICKS_MAX,
                swap_flash_ticks_remaining: _,
                window_width: None,
                window_height: None,
                ticks_executed: _,
                has_in_flight_work: false,
                ..
            }
        ));
        assert!(summary.events.iter().any(|event| matches!(
            event,
            RunnerEvent::CompileResult {
                ref status,
                request_id: _,
                diagnostics: _,
                ..
            } if status == "success"
        )));
        assert!(summary.events.iter().any(|event| matches!(
            event,
            RunnerEvent::HookResult {
                ref status,
                request_id: _,
                symbol: _,
                error: None
            } if status == "success"
        )));
        assert!(summary.events.iter().any(|event| matches!(
            event,
            RunnerEvent::SwapCommitResult {
                ref status,
                request_id: _,
                swapped_fn_ids: _,
                new_generation: _,
                error: _,
                ..
            } if status == "success"
        )));
        assert!(summary.events.iter().any(|event| matches!(
            event,
            RunnerEvent::SwapIndicatorArmed {
                request_id: _,
                ticks: SWAP_FLASH_TICKS_MAX
            }
        )));
    }

    #[test]
    fn runner_loop_reports_compile_failure_and_skips_commit() {
        let config = RunnerConfig {
            max_ticks: 200,
            tick_sleep_micros: 0,
            window: None,
            inject_file_change: Some(PathBuf::from("samples/invalid.stasis")),
            watch_directory: None,
            target_mode: TargetMode::JitDev,
            fail_compile: true,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: false,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_default_backend(config);
        assert_eq!(summary.compile_successes, 0);
        assert_eq!(summary.compile_failures, 1);
        assert_eq!(summary.hook_runs, 0);
        assert_eq!(summary.hook_failures, 0);
        assert_eq!(summary.hook_failure_reasons.len(), 0);
        assert_eq!(summary.swap_commit_successes, 0);
        assert_eq!(summary.swap_commit_failures, 0);
        assert_eq!(summary.swap_failure_reasons.len(), 0);
        assert_eq!(summary.swap_indicator_armed_count, 0);
        assert_eq!(summary.swap_flash_peak_ticks, 0);
        assert_eq!(summary.swap_flash_ticks_remaining, 0);
        assert!(summary.window.is_none());
        assert_eq!(summary.compile_diagnostics.len(), 1);
        assert!(summary.compile_diagnostics[0].contains("simulated compile failure"));
        assert_eq!(summary.last_swap_status, None);
        assert!(!summary.has_in_flight_work);
        assert_eq!(summary.events.len(), 2);
        assert!(summary.events.iter().any(|event| matches!(
            event,
            RunnerEvent::CompileResult {
                ref status,
                request_id: _,
                ref diagnostics,
                ..
            } if status == "failed" && !diagnostics.is_empty()
        )));
        assert!(matches!(
            summary.events[1],
            RunnerEvent::Summary {
                compile_successes: 0,
                compile_failures: 1,
                swap_commit_successes: 0,
                swap_commit_failures: 0,
                swap_indicator_armed_count: 0,
                swap_flash_peak_ticks: 0,
                swap_flash_ticks_remaining: 0,
                window_width: None,
                window_height: None,
                ticks_executed: _,
                has_in_flight_work: false,
                ..
            }
        ));
    }

    #[test]
    fn runner_loop_surfaces_swap_failure_reason() {
        let config = RunnerConfig {
            max_ticks: 200,
            tick_sleep_micros: 0,
            window: None,
            inject_file_change: Some(PathBuf::from("samples/swap_fail.stasis")),
            watch_directory: None,
            target_mode: TargetMode::JitDev,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: Some("simulated swap rejection: layout mismatch".to_string()),
            runtime_launch: false,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_default_backend(config);
        assert_eq!(summary.compile_successes, 1);
        assert_eq!(summary.compile_failures, 0);
        assert_eq!(summary.hook_runs, 1);
        assert_eq!(summary.hook_failures, 0);
        assert_eq!(summary.hook_failure_reasons.len(), 0);
        assert_eq!(summary.swap_commit_successes, 0);
        assert_eq!(summary.swap_commit_failures, 1);
        assert_eq!(summary.last_swap_status, Some(SwapCommitStatus::Failed));
        assert_eq!(summary.swap_failure_reasons.len(), 1);
        assert!(summary.swap_failure_reasons[0].contains("layout mismatch"));
        assert_eq!(summary.swap_indicator_armed_count, 0);
        assert_eq!(summary.swap_flash_peak_ticks, 0);
        assert_eq!(summary.swap_flash_ticks_remaining, 0);
        assert!(summary.window.is_none());
        assert!(!summary.has_in_flight_work);
        assert_eq!(summary.events.len(), 4);
        assert!(summary.events.iter().any(|event| matches!(
            event,
            RunnerEvent::SwapCommitResult {
                ref status,
                request_id: _,
                swapped_fn_ids: _,
                new_generation: None,
                ref error,
                ..
            } if status == "failed" && error.as_deref() == Some("simulated swap rejection: layout mismatch")
        )));
    }

    #[test]
    fn runner_loop_hook_failure_aborts_swap_and_surfaces_error() {
        let config = RunnerConfig {
            max_ticks: 200,
            tick_sleep_micros: 0,
            window: None,
            inject_file_change: Some(PathBuf::from("samples/hook_fail.stasis")),
            watch_directory: None,
            target_mode: TargetMode::JitDev,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: Some("state invariant mismatch".to_string()),
            swap_failure_reason: None,
            runtime_launch: false,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_default_backend(config);
        assert_eq!(summary.compile_successes, 1);
        assert_eq!(summary.compile_failures, 0);
        assert_eq!(summary.hook_runs, 1);
        assert_eq!(summary.hook_failures, 1);
        assert_eq!(summary.hook_failure_reasons.len(), 1);
        assert!(summary.hook_failure_reasons[0].contains("state invariant mismatch"));
        assert_eq!(summary.swap_commit_successes, 0);
        assert_eq!(summary.swap_commit_failures, 1);
        assert_eq!(summary.last_swap_status, Some(SwapCommitStatus::Failed));
        assert_eq!(summary.swap_failure_reasons.len(), 1);
        assert!(summary.swap_failure_reasons[0].contains("on_code_swap failed"));
        assert_eq!(summary.swap_indicator_armed_count, 0);
        assert_eq!(summary.swap_flash_peak_ticks, 0);
        assert_eq!(summary.swap_flash_ticks_remaining, 0);
        assert!(summary.window.is_none());
        assert!(!summary.has_in_flight_work);
        assert_eq!(summary.events.len(), 4);
        assert!(summary.events.iter().any(|event| matches!(
            event,
            RunnerEvent::HookResult {
                ref status,
                request_id: _,
                symbol: _,
                ref error
            } if status == "failed" && error.as_ref().is_some_and(|e| e.contains("on_code_swap failed"))
        )));
    }

    #[test]
    fn watch_directory_change_triggers_compile_and_swap() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_watch_test_{}", stamp));
        fs::create_dir_all(&temp_root).expect("create temp dir");
        let watch_file = temp_root.join("game.stasis");
        fs::write(&watch_file, "function main(): i32 { return 0; }\n").expect("write initial file");

        let watch_file_for_thread = watch_file.clone();
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            fs::write(
                &watch_file_for_thread,
                "function main(): i32 { return 1; }\n",
            )
            .expect("update watched file");
        });

        let config = RunnerConfig {
            max_ticks: 300,
            tick_sleep_micros: 1000,
            window: None,
            inject_file_change: None,
            watch_directory: Some(temp_root.clone()),
            target_mode: TargetMode::JitDev,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: false,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_default_backend(config);
        writer.join().expect("writer thread join");
        fs::remove_dir_all(&temp_root).expect("cleanup temp dir");

        assert!(summary.compile_successes >= 1);
        assert!(summary.hook_runs >= 1);
        assert_eq!(summary.hook_failures, 0);
        assert!(summary.swap_commit_successes >= 1);
        assert_eq!(summary.swap_commit_failures, 0);
        assert!(summary.swap_indicator_armed_count >= 1);
        assert_eq!(summary.swap_flash_peak_ticks, SWAP_FLASH_TICKS_MAX);
        assert!(summary.swap_flash_ticks_remaining <= SWAP_FLASH_TICKS_MAX);
        assert!(summary.window.is_none());
        assert_eq!(summary.compile_failures, 0);
        assert_eq!(summary.last_swap_status, Some(SwapCommitStatus::Success));
        assert!(!summary.has_in_flight_work);
        assert!(summary.events.len() >= 3);
    }

    #[test]
    fn watch_directory_dependency_change_triggers_recompile() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_watch_dep_change_{}", stamp));
        fs::create_dir_all(&temp_root).expect("create temp dir");
        let root_file = temp_root.join("game.stasis");
        let dep_file = temp_root.join("dep.stasis");
        fs::write(
            &root_file,
            "import \"./dep.stasis\";\nfunction main(): i32 { return dep(); }\n",
        )
        .expect("write root");
        fs::write(&dep_file, "function dep(): i32 { return 0; }\n").expect("write dep");

        let dep_file_for_thread = dep_file.clone();
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            fs::write(&dep_file_for_thread, "function dep(): i32 { return 1; }\n")
                .expect("update dependency file");
        });

        let config = RunnerConfig {
            max_ticks: 300,
            tick_sleep_micros: 1000,
            window: None,
            inject_file_change: Some(root_file),
            watch_directory: Some(temp_root.clone()),
            target_mode: TargetMode::JitDev,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: false,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_default_backend(config);
        writer.join().expect("writer thread join");
        fs::remove_dir_all(&temp_root).expect("cleanup temp dir");

        assert!(summary.compile_successes >= 2);
        assert!(summary.swap_commit_successes >= 2);
        assert_eq!(summary.compile_failures, 0);
    }

    #[test]
    fn watch_directory_ignores_non_dependency_changes() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after epoch")
            .as_nanos();
        let temp_root =
            std::env::temp_dir().join(format!("stasis_watch_ignore_unrelated_{}", stamp));
        fs::create_dir_all(&temp_root).expect("create temp dir");
        let root_file = temp_root.join("game.stasis");
        let dep_file = temp_root.join("dep.stasis");
        let unrelated_file = temp_root.join("unrelated.stasis");
        fs::write(
            &root_file,
            "import \"./dep.stasis\";\nfunction main(): i32 { return dep(); }\n",
        )
        .expect("write root");
        fs::write(&dep_file, "function dep(): i32 { return 0; }\n").expect("write dep");
        fs::write(&unrelated_file, "function helper(): i32 { return 0; }\n")
            .expect("write unrelated");

        let unrelated_file_for_thread = unrelated_file.clone();
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            fs::write(
                &unrelated_file_for_thread,
                "function helper(): i32 { return 1; }\n",
            )
            .expect("update unrelated file");
        });

        let config = RunnerConfig {
            max_ticks: 300,
            tick_sleep_micros: 1000,
            window: None,
            inject_file_change: Some(root_file),
            watch_directory: Some(temp_root.clone()),
            target_mode: TargetMode::JitDev,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: false,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_default_backend(config);
        writer.join().expect("writer thread join");
        fs::remove_dir_all(&temp_root).expect("cleanup temp dir");

        assert_eq!(summary.compile_successes, 1);
        assert_eq!(summary.swap_commit_successes, 1);
        assert_eq!(summary.compile_failures, 0);
    }

    #[test]
    fn runner_dispatches_aot_target_mode_when_configured() {
        use std::sync::{Arc, Mutex};

        let seen_modes: Arc<Mutex<Vec<TargetMode>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_modes_capture = Arc::clone(&seen_modes);
        let backend = move |request: CompileRequest| -> CompileResult {
            seen_modes_capture
                .lock()
                .expect("poisoned")
                .push(request.target_mode);
            let patch_set = FunctionPatchSet {
                functions: vec![FunctionPatch { fn_id: FnId(1) }],
            };
            CompileResult::success_with_host_set_metadata(
                request.request_id,
                LayoutHash([2; 32]),
                patch_set,
                request.host_set_id.clone(),
                request.host_set_hash,
                None,
                None,
                None,
                None,
                None,
                None,
            )
        };

        let config = RunnerConfig {
            max_ticks: 200,
            tick_sleep_micros: 0,
            window: None,
            inject_file_change: Some(PathBuf::from("samples/prod_mode.stasis")),
            watch_directory: None,
            target_mode: TargetMode::AotProd,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: false,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_backend(config, backend);
        assert_eq!(summary.compile_successes, 1);
        assert_eq!(summary.compile_failures, 0);
        assert_eq!(summary.swap_commit_successes, 1);
        assert_eq!(summary.hook_runs, 0);

        let modes = seen_modes.lock().expect("poisoned");
        assert_eq!(modes.as_slice(), &[TargetMode::AotProd]);
    }

    #[test]
    fn runtime_launch_requires_injected_source_file() {
        let config = RunnerConfig {
            max_ticks: 1,
            tick_sleep_micros: 0,
            window: None,
            inject_file_change: None,
            watch_directory: None,
            target_mode: TargetMode::JitDev,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: true,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_default_backend(config);
        assert_eq!(summary.runtime_launches, 0);
        assert_eq!(summary.runtime_launch_failures, 1);
        assert!(summary
            .runtime_launch_failure_reasons
            .iter()
            .any(|reason| reason.contains("no --watch-file source file")));
    }

    #[test]
    fn resolve_initial_source_file_prefers_explicit_watch_file() {
        let config = RunnerConfig {
            max_ticks: 1,
            tick_sleep_micros: 0,
            window: None,
            inject_file_change: Some(PathBuf::from("samples/explicit.stasis")),
            watch_directory: Some(PathBuf::from("samples/brickout_revenge")),
            target_mode: TargetMode::JitDev,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: true,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let resolved = resolve_initial_source_file(&config).expect("resolved source file");
        assert_eq!(resolved, PathBuf::from("samples/explicit.stasis"));
    }

    #[test]
    fn real_backend_normalizes_source_and_root_spelling_together() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_runner_root_{stamp}"));
        let nested = temp_root.join("nested");
        fs::create_dir_all(&nested).expect("create nested directory");
        let source = temp_root.join("engine.stasis");
        fs::write(&source, "function main(): i32 { return 0; }\n").expect("write source");
        let mut config = RunnerConfig {
            inject_file_change: Some(nested.join("..").join("engine.stasis")),
            watch_directory: Some(nested.join("..")),
            ..RunnerConfig::default()
        };

        normalize_real_backend_config_paths(&mut config);

        assert_eq!(
            config.inject_file_change,
            Some(source.canonicalize().expect("canonical source"))
        );
        assert_eq!(
            config.watch_directory,
            Some(temp_root.canonicalize().expect("canonical root"))
        );
        fs::remove_dir_all(&temp_root).ok();
    }

    #[test]
    fn resolve_initial_source_file_infers_entry_from_watch_dir() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_watch_entry_infer_{}", stamp));
        fs::create_dir_all(&temp_root).expect("create temp dir");
        fs::write(
            temp_root.join("helper.stasis"),
            "function util(): i32 { return 1; }\n",
        )
        .expect("write helper");
        fs::write(
            temp_root.join("main.stasis"),
            "function tick(): i32 { return 0; }\nfunction render(): i32 { return 0; }\n",
        )
        .expect("write entry");

        let config = RunnerConfig {
            max_ticks: 1,
            tick_sleep_micros: 0,
            window: None,
            inject_file_change: None,
            watch_directory: Some(temp_root.clone()),
            target_mode: TargetMode::JitDev,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: true,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let resolved = resolve_initial_source_file(&config).expect("resolved source file");
        assert_eq!(resolved, temp_root.join("main.stasis"));

        fs::remove_dir_all(&temp_root).ok();
    }

    #[test]
    fn collect_watch_dependency_paths_includes_nested_imports() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_watch_dep_graph_{}", stamp));
        let sub_dir = temp_root.join("sub");
        fs::create_dir_all(&sub_dir).expect("create temp dirs");
        let root = temp_root.join("main.stasis");
        let dep = temp_root.join("dep.stasis");
        let dep2 = sub_dir.join("dep2.stasis");
        fs::write(
            &root,
            "import \"./dep.stasis\";\nfunction tick(): i32 { return dep(); }\n",
        )
        .expect("write root");
        fs::write(
            &dep,
            "import \"./sub/dep2.stasis\";\nfunction dep(): i32 { return dep2(); }\n",
        )
        .expect("write dep");
        fs::write(&dep2, "function dep2(): i32 { return 1; }\n").expect("write dep2");

        let graph = collect_watch_dependency_paths(&temp_root, &root).expect("dependency graph");
        assert!(graph.contains(&normalize_watch_path_for_log(&root)));
        assert!(graph.contains(&normalize_watch_path_for_log(&dep)));
        assert!(graph.contains(&normalize_watch_path_for_log(&dep2)));

        fs::remove_dir_all(&temp_root).ok();
    }

    #[test]
    fn watch_dependencies_use_the_compiler_project_root_for_nested_entries() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after epoch")
            .as_nanos();
        let project_root = std::env::temp_dir().join(format!("stasis_watch_project_root_{stamp}"));
        let sample_dir = project_root.join("samples/brickout_revenge");
        let stdlib_dir = project_root.join("src/stdlib");
        fs::create_dir_all(&sample_dir).expect("sample directory");
        fs::create_dir_all(&stdlib_dir).expect("stdlib directory");
        let entry = sample_dir.join("main.stasis");
        let dependency = stdlib_dir.join("score.stasis");
        fs::write(
            &entry,
            "import \"../../src/stdlib/score.stasis\"; function main(): i32 { return score(); }",
        )
        .expect("entry source");
        fs::write(&dependency, "function score(): i32 { return 18; }").expect("dependency source");

        let watch_paths =
            collect_watch_dependency_paths(&project_root, &entry).expect("watch dependency graph");
        let (compiler_graph, _) =
            stasis_compiler::frontend::module_graph::load_project_module_graph(
                &project_root,
                &entry,
            )
            .expect("compiler module graph");
        let compiler_paths = compiler_graph
            .modules()
            .keys()
            .map(|path| normalize_watch_path_for_log(&project_root.join(path)))
            .collect::<BTreeSet<_>>();
        assert_eq!(watch_paths, compiler_paths);
        assert!(watch_paths.contains(&normalize_watch_path_for_log(&dependency)));

        fs::remove_dir_all(&project_root).expect("fixture cleanup");
    }

    #[test]
    fn should_submit_watch_event_filters_non_dependency_paths() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_watch_filter_{}", stamp));
        fs::create_dir_all(&temp_root).expect("create temp dir");
        let root = temp_root.join("root.stasis");
        let dep = temp_root.join("dep.stasis");
        let other = temp_root.join("other.stasis");
        fs::write(&root, "function tick(): i32 { return 0; }\n").expect("write root");
        fs::write(&dep, "function dep(): i32 { return 0; }\n").expect("write dep");
        fs::write(&other, "function other(): i32 { return 0; }\n").expect("write other");

        let mut dependency_paths: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        dependency_paths.insert(normalize_watch_path_for_log(&root));
        dependency_paths.insert(normalize_watch_path_for_log(&dep));

        let dep_event = FileChangeEvent::new(
            dep.clone(),
            1,
            TextSource::FileWatcher,
            FileChangeKind::Modified,
        );
        let other_event = FileChangeEvent::new(
            other.clone(),
            2,
            TextSource::FileWatcher,
            FileChangeKind::Modified,
        );
        assert!(should_submit_watch_event(
            &dep_event,
            Some(&root),
            Some(&dependency_paths)
        ));
        assert!(!should_submit_watch_event(
            &other_event,
            Some(&root),
            Some(&dependency_paths)
        ));

        fs::remove_dir_all(&temp_root).ok();
    }

    #[test]
    fn watch_asset_paths_follow_reachable_asset_loader_references() {
        let _global_guard = crate::jit_test_support::lock();
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let project_root = std::env::temp_dir().join(format!("stasis_watch_assets_{stamp}"));
        let source_dir = project_root.join("src");
        let asset_dir = project_root.join("assets");
        fs::create_dir_all(&source_dir).expect("source directory");
        fs::create_dir_all(&asset_dir).expect("asset directory");
        let entry = source_dir.join("main.stasis");
        let used = asset_dir.join("piece.svg");
        let dynamic = asset_dir.join("dynamic.svg");
        let unused = asset_dir.join("unused.svg");
        fs::write(&used, "<svg/>").expect("used asset");
        fs::write(&dynamic, "<svg><circle/></svg>").expect("dynamic asset");
        fs::write(&unused, "<svg/>").expect("unused asset");
        let manifest = serde_json::json!({
            "schema": "stasis-assets",
            "version": 2,
            "dynamic_assets": ["assets/dynamic.svg"],
            "assets": [
                {
                    "id": "piece",
                    "path": "assets/piece.svg",
                    "content_sha256": stasis_assets::sha256_bytes(b"<svg/>"),
                    "format": { "kind": "sprite", "encoding": "svg", "width": 1, "height": 1 },
                    "dependencies": []
                },
                {
                    "id": "dynamic",
                    "path": "assets/dynamic.svg",
                    "content_sha256": stasis_assets::sha256_bytes(b"<svg><circle/></svg>"),
                    "format": { "kind": "sprite", "encoding": "svg", "width": 1, "height": 1 },
                    "dependencies": []
                }
            ]
        });
        fs::write(
            project_root.join(DEFAULT_ASSET_MANIFEST_PATH),
            serde_json::to_vec_pretty(&manifest).expect("encode asset manifest"),
        )
        .expect("asset manifest");
        fs::write(
            &entry,
            "function @asset_path(path) request_sprite(self: i32, path: string, width: i32, height: i32): bool { return true; }\nfunction @asset_path(path) request_dynamic(self: i32, path: string, width: i32, height: i32): bool { return true; }\nfunction use_dynamic(path: string): bool { return request_dynamic(0, path, 32, 32); }\nfunction main(): i32 { if (request_sprite(0, \"../assets/piece.svg\", 32, 32) && use_dynamic(\"../assets/dynamic.svg\")) { return 1; } return 0; }\n",
        )
        .expect("entry source");

        let mut jit = JitProcess::new();
        jit.set_project_root(project_root.to_string_lossy())
            .expect("project root");
        jit.upsert_file(
            entry.to_string_lossy().to_string(),
            fs::read_to_string(&entry).expect("read entry"),
        );
        jit.compile().expect("compile asset watcher fixture");

        let paths = collect_watch_asset_paths(&project_root, jit.program_snapshot());
        assert!(paths.contains(&normalize_watch_path_for_log(&used)));
        assert!(paths.contains(&normalize_watch_path_for_log(&dynamic)));
        assert!(!paths.contains(&normalize_watch_path_for_log(&unused)));

        fs::create_dir_all(project_root.join(".stasis_cache/play-assets/src"))
            .expect("staged source directory");
        fs::create_dir_all(project_root.join(".stasis_cache/play-assets/assets"))
            .expect("staged asset directory");
        let staged = project_root.join(".stasis_cache/play-assets/assets/piece.svg");
        fs::copy(&used, &staged).expect("initial staged asset");
        let staged_loader_path =
            project_root.join(".stasis_cache/play-assets/src/../assets/piece.svg");
        assert_eq!(
            normalize_watch_path_for_log(&staged_loader_path),
            normalize_watch_path_for_log(&staged),
            "staged ../assets loader path must identify the same runtime cache entry"
        );
        fs::write(&used, "<svg><path/></svg>").expect("updated asset");
        let runtime_path = refresh_play_asset_file(
            &project_root,
            Some(&project_root.join(".stasis_cache/play-assets")),
            &used,
        )
        .expect("refresh asset")
        .expect("asset under project root");
        assert_eq!(runtime_path, staged);
        assert_eq!(
            fs::read_to_string(staged).expect("read staged asset"),
            "<svg><path/></svg>"
        );

        fs::remove_dir_all(&project_root).ok();
    }

    #[test]
    fn runtime_asset_notification_forces_native_sprite_cache_invalidation() {
        assert!(STASIS_GRAPHICS_SOURCE.contains("stasis_gfx_notify_file_changed"));
        assert!(STASIS_GRAPHICS_SOURCE.contains("g_asset_watch_force_reload"));
        assert!(STASIS_GRAPHICS_SOURCE
            .contains("if (!force_reload && !path_matches && (!mt || mt <= e->mtime)) continue;"));
        assert!(STASIS_GRAPHICS_SOURCE.contains("_fullpath(canonical, out, sizeof(canonical))"));
        assert!(STASIS_GRAPHICS_SOURCE.contains("conservatively invalidate all entries"));
    }

    #[test]
    fn aot_probe_loadability_rejects_missing_linked_image() {
        let missing_linked_image = std::env::temp_dir().join(format!(
            "stasis_missing_probe_{}.dll",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        if missing_linked_image.exists() {
            fs::remove_file(&missing_linked_image).ok();
        }

        let linked_image_for_backend = missing_linked_image.clone();
        let backend = move |request: CompileRequest| -> CompileResult {
            CompileResult::success_with_host_set_metadata(
                request.request_id,
                LayoutHash([3; 32]),
                FunctionPatchSet {
                    functions: vec![FunctionPatch { fn_id: FnId(1) }],
                },
                request.host_set_id.clone(),
                request.host_set_hash,
                None,
                None,
                Some(linked_image_for_backend.clone()),
                Some(128),
                Some("abc".to_string()),
                None,
            )
        };

        let config = RunnerConfig {
            max_ticks: 200,
            tick_sleep_micros: 0,
            window: None,
            inject_file_change: Some(PathBuf::from("samples/probe_missing.stasis")),
            watch_directory: None,
            target_mode: TargetMode::AotProd,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: false,
            aot_probe_loadability: true,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_backend(config, backend);
        assert_eq!(summary.compile_successes, 1);
        assert_eq!(summary.swap_commit_successes, 0);
        assert_eq!(summary.swap_commit_failures, 1);
        assert!(summary
            .swap_failure_reasons
            .iter()
            .any(|reason| reason.contains("AOT loadability probe failed")));
        assert_eq!(summary.aot_linked_image_activations, 0);
    }

    #[test]
    fn aot_activation_tracks_latest_linked_image_metadata() {
        let linked_image = std::env::temp_dir().join(format!(
            "stasis_activation_probe_{}.dll",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::write(&linked_image, "fake-linked-image").expect("write linked image fixture");

        let linked_image_for_backend = linked_image.clone();
        let backend = move |request: CompileRequest| -> CompileResult {
            CompileResult::success_with_host_set_metadata(
                request.request_id,
                LayoutHash([5; 32]),
                FunctionPatchSet {
                    functions: vec![FunctionPatch { fn_id: FnId(1) }],
                },
                request.host_set_id.clone(),
                request.host_set_hash,
                None,
                None,
                Some(linked_image_for_backend.clone()),
                Some(17),
                Some("abcd".to_string()),
                None,
            )
        };

        let config = RunnerConfig {
            max_ticks: 200,
            tick_sleep_micros: 0,
            window: None,
            inject_file_change: Some(PathBuf::from("samples/prod_activation.stasis")),
            watch_directory: None,
            target_mode: TargetMode::AotProd,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: false,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_backend(config, backend);
        fs::remove_file(&linked_image).ok();
        assert_eq!(summary.compile_successes, 1);
        assert_eq!(summary.swap_commit_successes, 1);
        assert_eq!(summary.aot_linked_image_activations, 1);
        assert_eq!(
            summary.active_aot_linked_image_path,
            Some(linked_image.clone())
        );
        assert_eq!(summary.active_aot_linked_image_size_bytes, Some(17));
        assert_eq!(summary.active_aot_linked_image_generation, Some(1));
        assert_eq!(summary.retired_aot_linked_images, 0);
    }

    #[cfg(windows)]
    #[test]
    fn real_backend_smoke_compiles_and_commits_literal_main() {
        let _global_guard = crate::jit_test_support::lock();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join("stasis")
            .join("rust_native_jit_smoke_main_returns_7.stasis");
        let config = RunnerConfig {
            // Real backend compile can take multiple seconds on busy CI/dev hosts.
            max_ticks: 7000,
            tick_sleep_micros: 1000,
            window: None,
            inject_file_change: Some(fixture),
            watch_directory: None,
            target_mode: TargetMode::JitDev,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: false,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_real_backend(config);
        assert_eq!(summary.compile_successes, 1);
        assert_eq!(summary.compile_failures, 0);
        assert_eq!(summary.swap_commit_successes, 1);
        assert_eq!(summary.swap_commit_failures, 0);
        assert_eq!(summary.last_swap_status, Some(SwapCommitStatus::Success));
        assert!(!summary.has_in_flight_work);
    }

    #[cfg(windows)]
    #[test]
    fn real_backend_smoke_compiles_and_commits_binary_literal_main() {
        let _global_guard = crate::jit_test_support::lock();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join("stasis")
            .join("rust_native_jit_smoke_main_returns_6_binary.stasis");
        let config = RunnerConfig {
            // Real backend compile can take multiple seconds on busy CI/dev hosts.
            max_ticks: 7000,
            tick_sleep_micros: 1000,
            window: None,
            inject_file_change: Some(fixture),
            watch_directory: None,
            target_mode: TargetMode::JitDev,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: false,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_real_backend(config);
        assert_eq!(summary.compile_successes, 1);
        assert_eq!(summary.compile_failures, 0);
        assert_eq!(summary.swap_commit_successes, 1);
        assert_eq!(summary.swap_commit_failures, 0);
        assert_eq!(summary.last_swap_status, Some(SwapCommitStatus::Success));
        assert!(!summary.has_in_flight_work);
    }

    #[cfg(windows)]
    #[test]
    fn real_backend_smoke_compiles_and_commits_void_hook_and_literal_main() {
        let _global_guard = crate::jit_test_support::lock();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join("stasis")
            .join("rust_native_jit_smoke_main_and_hook.stasis");
        let config = RunnerConfig {
            // Real backend compile can take multiple seconds on busy CI/dev hosts.
            max_ticks: 7000,
            tick_sleep_micros: 1000,
            window: None,
            inject_file_change: Some(fixture),
            watch_directory: None,
            target_mode: TargetMode::JitDev,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: false,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_real_backend(config);
        assert_eq!(summary.compile_successes, 1);
        assert_eq!(summary.compile_failures, 0);
        assert_eq!(summary.swap_commit_successes, 1);
        assert_eq!(summary.swap_commit_failures, 0);
        assert_eq!(summary.last_swap_status, Some(SwapCommitStatus::Success));
        assert!(!summary.has_in_flight_work);
    }

    #[cfg(windows)]
    #[test]
    fn real_backend_executes_hook_and_mutates_global_state() {
        let _global_guard = crate::jit_test_support::lock();
        stasis_dynload::clear_jit_i32_global_table();

        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join("stasis")
            .join("rust_native_jit_smoke_hook_mutates_global.stasis");
        let config = RunnerConfig {
            // Real backend compile can take multiple seconds on busy CI/dev hosts.
            max_ticks: 7000,
            tick_sleep_micros: 1000,
            window: None,
            inject_file_change: Some(fixture),
            watch_directory: None,
            target_mode: TargetMode::JitDev,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: false,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_real_backend(config);
        assert_eq!(summary.compile_successes, 1);
        assert_eq!(summary.compile_failures, 0);
        assert_eq!(summary.swap_commit_successes, 1);
        assert_eq!(summary.swap_commit_failures, 0);
        assert_eq!(summary.hook_runs, 1);
        assert_eq!(summary.hook_failures, 0);

        let hook_runs = stasis_dynload::stasis_jit_global_i32_load(stasis_dynload::StateName::of(
            "State.hook_runs",
        ));
        assert_eq!(hook_runs, 1);

        stasis_dynload::clear_jit_i32_global_table();
    }

    #[cfg(windows)]
    #[test]
    fn real_backend_runs_hook_on_subsequent_commits_when_hook_body_unchanged() {
        let _global_guard = crate::jit_test_support::lock();
        stasis_dynload::clear_jit_i32_global_table();
        stasis_dynload::clear_jit_f32_global_table();

        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join("stasis")
            .join("rust_native_jit_smoke_hook_parity_combo.stasis");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after epoch")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_hook_unchanged_{stamp}"));
        fs::create_dir_all(&temp_root).expect("create temp root");
        let game = temp_root.join("game.stasis");
        fs::copy(&fixture, &game).expect("copy hook fixture");

        let (prepared_tx, prepared_rx) = std::sync::mpsc::sync_channel(1);
        let backend = IncrementalCompilerBackend::new_with_prepared_jit_swaps(prepared_tx);
        let mut pipeline = DevHotSwapPipeline::with_target_mode(backend, TargetMode::JitDev);
        let mut pointer_table = FunctionPointerTable::new();
        let config = RunnerConfig {
            target_mode: TargetMode::JitDev,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: false,
            aot_probe_loadability: false,
            ..RunnerConfig::default()
        };
        let host_set_contract = expected_host_set(&config);
        pipeline.set_host_set_contract(
            Some(host_set_contract.host_set_id.clone()),
            Some(host_set_contract.host_set_hash),
        );

        let mut hook_runs = 0u32;
        let mut hook_failures = 0u32;
        let mut hook_failure_reasons = Vec::new();
        let mut swap_commit_successes = 0u32;
        let mut swap_commit_failures = 0u32;
        let mut swap_failure_reasons = Vec::new();
        let mut events = Vec::new();
        let pending_aot_metadata: BTreeMap<RequestId, PendingAotCompileMetadata> = BTreeMap::new();
        let mut pending_jit_code_ptr_overrides: BTreeMap<RequestId, Vec<JitCodePtrOverride>> =
            BTreeMap::new();
        let mut pending_jit_candidates = BTreeMap::new();
        let mut active_jit_candidate = None;

        pipeline.submit_file_change(FileChangeEvent::new(
            game.clone(),
            1,
            TextSource::FileWatcher,
            FileChangeKind::Modified,
        ));

        let timeout = Duration::from_secs(90);
        let start = Instant::now();
        let mut last_commit_seen: Option<RequestId> = None;
        while start.elapsed() < timeout {
            pipeline.pump_coordinator();
            capture_pending_jit_compile_metadata(&pipeline, &mut pending_jit_code_ptr_overrides);
            capture_prepared_jit_swaps(Some(&prepared_rx), &mut pending_jit_candidates);
            pipeline.process_commits_at_safe_point(|request| {
                let request_id = request.request_id;
                let candidate = pending_jit_candidates.remove(&request_id);
                apply_prepared_jit_transaction(
                    request_id,
                    candidate,
                    &mut active_jit_candidate,
                    true,
                    || {
                        apply_commit_request(
                            request,
                            &mut pointer_table,
                            &config,
                            &host_set_contract,
                            &mut hook_runs,
                            &mut hook_failures,
                            &mut hook_failure_reasons,
                            &mut swap_commit_successes,
                            &mut swap_commit_failures,
                            &mut swap_failure_reasons,
                            &mut events,
                            None,
                            None,
                            &pending_aot_metadata,
                            &pending_jit_code_ptr_overrides,
                        )
                    },
                )
                .unwrap_or_else(|error| SwapCommitResult::failed(request_id, error))
            });
            pipeline.pump_coordinator();

            if let Some(result) = pipeline.last_commit_result() {
                if last_commit_seen != Some(result.request_id) {
                    last_commit_seen = Some(result.request_id);
                    if result.status == SwapCommitStatus::Success {
                        break;
                    }
                }
            }

            thread::sleep(Duration::from_millis(1));
        }

        let first_commit_id = pipeline
            .last_commit_result()
            .map(|result| {
                assert_eq!(result.status, SwapCommitStatus::Success);
                result.request_id
            })
            .expect("first commit should exist");

        let contents = fs::read_to_string(&game).expect("read game fixture");
        let updated = contents.replace("return 0;", "return 1;");
        fs::write(&game, updated).expect("write updated game fixture");

        pipeline.submit_file_change(FileChangeEvent::new(
            game,
            2,
            TextSource::FileWatcher,
            FileChangeKind::Modified,
        ));

        let start = Instant::now();
        while start.elapsed() < timeout {
            pipeline.pump_coordinator();
            capture_pending_jit_compile_metadata(&pipeline, &mut pending_jit_code_ptr_overrides);
            capture_prepared_jit_swaps(Some(&prepared_rx), &mut pending_jit_candidates);
            pipeline.process_commits_at_safe_point(|request| {
                let request_id = request.request_id;
                let candidate = pending_jit_candidates.remove(&request_id);
                apply_prepared_jit_transaction(
                    request_id,
                    candidate,
                    &mut active_jit_candidate,
                    true,
                    || {
                        apply_commit_request(
                            request,
                            &mut pointer_table,
                            &config,
                            &host_set_contract,
                            &mut hook_runs,
                            &mut hook_failures,
                            &mut hook_failure_reasons,
                            &mut swap_commit_successes,
                            &mut swap_commit_failures,
                            &mut swap_failure_reasons,
                            &mut events,
                            None,
                            None,
                            &pending_aot_metadata,
                            &pending_jit_code_ptr_overrides,
                        )
                    },
                )
                .unwrap_or_else(|error| SwapCommitResult::failed(request_id, error))
            });
            pipeline.pump_coordinator();

            if let Some(result) = pipeline.last_commit_result() {
                if last_commit_seen != Some(result.request_id) {
                    last_commit_seen = Some(result.request_id);
                    if result.status == SwapCommitStatus::Success {
                        break;
                    }
                }
            }

            thread::sleep(Duration::from_millis(1));
        }

        let second_commit_id = pipeline
            .last_commit_result()
            .map(|result| {
                assert_eq!(result.status, SwapCommitStatus::Success);
                result.request_id
            })
            .expect("second commit should exist");
        assert_ne!(
            second_commit_id, first_commit_id,
            "second commit request id should differ from first"
        );

        assert_eq!(swap_commit_failures, 0);
        assert_eq!(hook_runs, 2);
        assert_eq!(hook_failures, 0);

        let hook_runs = stasis_dynload::stasis_jit_global_i32_load(stasis_dynload::StateName::of(
            "State.hook_runs",
        ));
        assert_eq!(hook_runs, 11);
        let hook_branch = stasis_dynload::stasis_jit_global_i32_load(
            stasis_dynload::StateName::of("State.hook_branch"),
        );
        assert_eq!(hook_branch, 2);
        let hook_sin = stasis_dynload::stasis_jit_global_f32_load(stasis_dynload::StateName::of(
            "State.hook_sin",
        ));
        assert!(
            hook_sin.abs() < 0.0001,
            "expected sin_fast(0.0) to be near 0.0, got {hook_sin}"
        );

        stasis_dynload::clear_jit_i32_global_table();
        stasis_dynload::clear_jit_f32_global_table();
    }

    #[cfg(windows)]
    #[test]
    fn real_backend_smoke_compiles_and_commits_brickout_v1() {
        let _global_guard = crate::jit_test_support::lock();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("samples")
            .join("brickout_revenge")
            .join("brickout_revenge_v1.stasis");
        let config = RunnerConfig {
            max_ticks: 7000,
            tick_sleep_micros: 1000,
            window: None,
            inject_file_change: Some(fixture),
            watch_directory: None,
            target_mode: TargetMode::JitDev,
            fail_compile: false,
            disable_on_code_swap_hook: false,
            hook_failure_reason: None,
            swap_failure_reason: None,
            runtime_launch: false,
            aot_probe_loadability: false,
            host_set_profile: None,
            host_set_registry_file: None,
        };

        let summary = run_with_real_backend(config);
        assert_eq!(summary.compile_successes, 1);
        assert_eq!(summary.compile_failures, 0);
        assert_eq!(summary.swap_commit_successes, 1);
        assert_eq!(summary.swap_commit_failures, 0);
        assert_eq!(summary.last_swap_status, Some(SwapCommitStatus::Success));
        assert!(!summary.has_in_flight_work);
    }
}
