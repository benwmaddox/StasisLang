#![cfg_attr(not(debug_assertions), deny(warnings))]

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::{c_char, CString};
use std::io::Write;
use std::marker::PhantomData;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, Instant};

mod atlas_native_bridge;
mod atlas_placement;
mod dynamic_library;
pub use atlas_native_bridge::*;
pub use atlas_placement::*;
pub use dynamic_library::{atomic_rename_no_replace, Library};

#[cfg(windows)]
mod aot_probe_session;
#[cfg(windows)]
pub use aot_probe_session::{AotProbeSession, AotProbeStorageDescriptor, AotProbeStorageKind};

#[cfg(feature = "cross-atlas-research")]
mod cross_atlas_research;
#[cfg(feature = "cross-atlas-research")]
pub use cross_atlas_research::*;

pub const HOT_RENDER_METADATA_VERSION: u32 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotRenderRuntimeImage {
    pub identity: String,
    pub logical_path: String,
    pub logical_width: u32,
    pub logical_height: u32,
    pub max_renders_per_render: Option<u64>,
    pub atlas_eligible: bool,
    pub grouping_key: String,
    pub estimated_distinct_transitions: u64,
    pub group_member_count: u32,
    pub group_logical_pixel_area: u64,
    pub group_max_logical_width: u32,
    pub group_max_logical_height: u32,
    pub backend_constraints: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotRenderRuntimeTransition {
    pub from_identity: String,
    pub to_identity: String,
    pub max_transitions_per_render: Option<u64>,
    pub validity: String,
    pub unknown_cause: Option<String>,
    pub provenance: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HotRenderRuntimeTransitionAnalysis {
    pub validity: String,
    pub unknown_causes: Vec<String>,
    pub pair_count: Option<u32>,
    pub published_pair_count: u32,
    pub omitted_pair_count: Option<u32>,
    pub pair_limit: u32,
    pub max_pair_weight: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotRenderRuntimeMetadata {
    pub images: Vec<HotRenderRuntimeImage>,
    pub transitions: Vec<HotRenderRuntimeTransition>,
    pub analysis: HotRenderRuntimeTransitionAnalysis,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HotRenderAtlasPolicy {
    pub eligible: bool,
    pub group_id: u64,
    pub member_count: u32,
    pub logical_pixel_area: u64,
    pub max_logical_width: u32,
    pub max_logical_height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealizedHotRenderImage {
    pub image: HotRenderRuntimeImage,
    pub realized_width: u32,
    pub realized_height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotRenderLoadPlan {
    pub groups: Vec<(String, Vec<(String, u32, u32)>)>,
    pub standalone: Vec<(String, u32, u32)>,
}

#[derive(Default)]
struct HotRenderPolicyState {
    source_images: Vec<HotRenderRuntimeImage>,
    images: HashMap<(String, u32, u32), HotRenderRuntimeImage>,
    transitions: Vec<HotRenderRuntimeTransition>,
    analysis: HotRenderRuntimeTransitionAnalysis,
}

fn hot_render_policy_state() -> &'static RwLock<HotRenderPolicyState> {
    static STATE: OnceLock<RwLock<HotRenderPolicyState>> = OnceLock::new();
    STATE.get_or_init(|| RwLock::new(HotRenderPolicyState::default()))
}

fn normalized_asset_key(path: &str, width: u32, height: u32) -> (String, u32, u32) {
    (path.replace('\\', "/"), width, height)
}

/// Atomically replaces the runtime policy table. Unknown contract versions
/// deliberately publish an empty table, preserving standalone-safe behavior.
pub fn replace_hot_render_metadata(version: u32, images: &[HotRenderRuntimeImage]) {
    replace_hot_render_metadata_v4(
        version,
        images,
        &[],
        &HotRenderRuntimeTransitionAnalysis::default(),
    );
}

pub fn replace_hot_render_metadata_v4(
    version: u32,
    images: &[HotRenderRuntimeImage],
    transitions: &[HotRenderRuntimeTransition],
    analysis: &HotRenderRuntimeTransitionAnalysis,
) {
    let mut next = HotRenderPolicyState::default();
    if version == HOT_RENDER_METADATA_VERSION {
        next.source_images = images.to_vec();
        next.source_images
            .sort_by(|left, right| left.identity.cmp(&right.identity));
        for image in &next.source_images {
            next.images.insert(
                normalized_asset_key(
                    &image.logical_path,
                    image.logical_width,
                    image.logical_height,
                ),
                image.clone(),
            );
        }
        let identities = images
            .iter()
            .map(|image| image.identity.as_str())
            .collect::<HashSet<_>>();
        let unique_pairs = transitions
            .iter()
            .map(|edge| (edge.from_identity.as_str(), edge.to_identity.as_str()))
            .collect::<HashSet<_>>();
        let complete = analysis.validity == "complete"
            && analysis.unknown_causes.is_empty()
            && analysis.pair_limit == 4096
            && analysis.max_pair_weight == 1_000_000_000
            && unique_pairs.len() == transitions.len()
            && analysis.omitted_pair_count == Some(0)
            && analysis.published_pair_count as usize == transitions.len()
            && analysis.pair_count == Some(analysis.published_pair_count)
            && identities.len() == images.len()
            && next.images.len() == images.len()
            && transitions.len() <= 4096
            && transitions.iter().all(|edge| {
                edge.validity == "finite"
                    && edge
                        .max_transitions_per_render
                        .is_some_and(|weight| weight <= 1_000_000_000)
                    && identities.contains(edge.from_identity.as_str())
                    && identities.contains(edge.to_identity.as_str())
            });
        if complete {
            next.transitions = transitions.to_vec();
            next.transitions.sort_by(|left, right| {
                (&left.from_identity, &left.to_identity)
                    .cmp(&(&right.from_identity, &right.to_identity))
            });
            next.analysis = analysis.clone();
        }
    }
    *hot_render_policy_state()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = next;
}

pub fn snapshot_hot_render_runtime_metadata() -> HotRenderRuntimeMetadata {
    let state = hot_render_policy_state()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut images = state.source_images.clone();
    images.sort_by(|left, right| {
        (&left.logical_path, left.logical_width, left.logical_height).cmp(&(
            &right.logical_path,
            right.logical_width,
            right.logical_height,
        ))
    });
    HotRenderRuntimeMetadata {
        images,
        transitions: state.transitions.clone(),
        analysis: state.analysis.clone(),
    }
}
/// Missing, stale, unknown, and <=1 records are standalone by default.
pub fn hot_render_atlas_eligible(path: &str, width: u32, height: u32) -> bool {
    hot_render_atlas_policy(path, width, height).eligible
}

fn stable_group_id(key: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in key.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    if hash == 0 {
        1
    } else {
        hash
    }
}

pub fn hot_render_atlas_policy(path: &str, width: u32, height: u32) -> HotRenderAtlasPolicy {
    hot_render_policy_state()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .images
        .get(&normalized_asset_key(path, width, height))
        .filter(|image| {
            image.atlas_eligible
                && image.max_renders_per_render.is_some_and(|count| count > 1)
                && image.group_member_count > 1
                && !image.grouping_key.is_empty()
        })
        .map_or_else(HotRenderAtlasPolicy::default, |image| {
            HotRenderAtlasPolicy {
                eligible: true,
                group_id: stable_group_id(&image.grouping_key),
                member_count: image.group_member_count,
                logical_pixel_area: image.group_logical_pixel_area,
                max_logical_width: image.group_max_logical_width,
                max_logical_height: image.group_max_logical_height,
            }
        })
}

/// Deterministic candidate grouping from compiler metadata. Render backends
/// must refine this with realized dimensions before allocating pages.
pub fn plan_hot_render_groups(
    images: &[HotRenderRuntimeImage],
) -> Vec<(String, Vec<(String, u32, u32)>)> {
    let mut groups = std::collections::BTreeMap::<String, Vec<(String, u32, u32)>>::new();
    for image in images.iter().filter(|image| {
        image.atlas_eligible && image.max_renders_per_render.is_some_and(|count| count > 1)
    }) {
        let compatible_key = format!("{}:{}", image.grouping_key, image.backend_constraints);
        groups
            .entry(compatible_key)
            .or_default()
            .push(normalized_asset_key(
                &image.logical_path,
                image.logical_width,
                image.logical_height,
            ));
    }
    for entries in groups.values_mut() {
        entries.sort();
        entries.dedup();
    }
    groups.into_iter().collect()
}

/// Plans with device-realized raster extents. Logical dimensions in compiler
/// metadata never stand in for decoded/device-scaled dimensions here.
pub fn plan_realized_hot_render_loads(
    images: &[RealizedHotRenderImage],
    page_width: u32,
    page_height: u32,
    max_texture_extent: u32,
) -> HotRenderLoadPlan {
    let mut groups = std::collections::BTreeMap::<String, Vec<(String, u32, u32)>>::new();
    let mut standalone = Vec::new();
    let max_width = page_width.min(max_texture_extent);
    let max_height = page_height.min(max_texture_extent);
    for realized in images {
        let key = normalized_asset_key(
            &realized.image.logical_path,
            realized.realized_width,
            realized.realized_height,
        );
        let required_width = realized.realized_width.checked_add(4);
        let required_height = realized.realized_height.checked_add(4);
        let fits = realized.realized_width > 0
            && realized.realized_height > 0
            && required_width.is_some_and(|width| width <= max_width)
            && required_height.is_some_and(|height| height <= max_height);
        if fits
            && realized.image.atlas_eligible
            && realized
                .image
                .max_renders_per_render
                .is_some_and(|count| count > 1)
        {
            let group = format!(
                "{}:{}",
                realized.image.grouping_key, realized.image.backend_constraints
            );
            groups.entry(group).or_default().push(key);
        } else {
            standalone.push(key);
        }
    }
    for entries in groups.values_mut() {
        entries.sort();
        entries.dedup();
    }
    standalone.sort();
    standalone.dedup();
    HotRenderLoadPlan {
        groups: groups.into_iter().collect(),
        standalone,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JitHostEntryTargets {
    pub revision: u64,
    pub main: usize,
    pub tick: usize,
    pub render: usize,
    pub render_construction_reset: Option<usize>,
    pub render_construction_finish: Option<usize>,
    pub on_code_swap: Option<usize>,
}

static JIT_HOST_ENTRY_TARGETS: AtomicUsize = AtomicUsize::new(0);

static JIT_DEBUG_ENABLED: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "network")]
static NETWORK_HOST_HANDLE: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "network")]
const NETWORK_HOST_RESERVED: usize = usize::MAX;
#[cfg(feature = "network")]
static NETWORK_HOST_OWNER_ID: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "network")]
static NEXT_NETWORK_HOST_OWNER_ID: AtomicU64 = AtomicU64::new(1);
#[cfg(feature = "network")]
static NETWORK_HOST_LIFECYCLE: OnceLock<Mutex<()>> = OnceLock::new();
static JIT_PROFILE_ENABLED: AtomicBool = AtomicBool::new(false);
static JIT_PROFILE_GENERATION: AtomicU64 = AtomicU64::new(1);
static RECORDING_CLOCK_FPS: AtomicU64 = AtomicU64::new(0);
static RECORDING_CLOCK_FRAME: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "network")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisedNetworkHostError {
    AlreadyOwned,
    InvalidBundle,
    StartFailed,
    ReadinessUnavailable,
    ReadinessFailed,
}

#[cfg(feature = "network")]
impl std::fmt::Display for SupervisedNetworkHostError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::AlreadyOwned => "network host is already owned",
            Self::InvalidBundle => "network bundle is invalid",
            Self::StartFailed => "network host could not start",
            Self::ReadinessUnavailable => "network readiness channel is unavailable",
            Self::ReadinessFailed => "network readiness handoff failed",
        })
    }
}

#[cfg(feature = "network")]
impl std::error::Error for SupervisedNetworkHostError {}

#[cfg(feature = "network")]
struct SupervisedNetworkHostInner {
    handle: usize,
    owner_id: u64,
    readiness_attempted: AtomicBool,
}

#[cfg(feature = "network")]
impl Drop for SupervisedNetworkHostInner {
    fn drop(&mut self) {
        let _lifecycle = network_host_lifecycle_lock();
        release_supervised_network_host_locked(self.handle, self.owner_id);
    }
}

/// Owns the process-wide JIT network host slot for one supervised live run.
///
/// Clones share one lease. Guest JIT network calls continue to use its native
/// host through the existing handle, while guest start/stop cannot replace it.
#[cfg(feature = "network")]
#[derive(Clone)]
pub struct SupervisedNetworkHostGuard {
    inner: Arc<SupervisedNetworkHostInner>,
}

#[cfg(feature = "network")]
impl std::fmt::Debug for SupervisedNetworkHostGuard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SupervisedNetworkHostGuard")
            .finish()
    }
}

#[cfg(feature = "network")]
impl SupervisedNetworkHostGuard {
    /// Starts a loopback host on an ephemeral port and claims the shared JIT slot.
    pub fn start(bundle: &[u8]) -> Result<Self, SupervisedNetworkHostError> {
        let (handle, owner_id) = start_supervised_network_host(|| {
            if bundle.len() > stasis_network::MAX_TOTAL_BYTES + 1024 {
                return Err(SupervisedNetworkHostError::InvalidBundle);
            }
            let bundle = stasis_network::StaticBundle::decode(bundle)
                .map_err(|_| SupervisedNetworkHostError::InvalidBundle)?;
            let host = stasis_network::NetworkHost::bind(0, bundle)
                .map_err(|_| SupervisedNetworkHostError::StartFailed)?;
            let port = host.address().port();
            Ok((Box::into_raw(Box::new(host)) as usize, port))
        })?;
        Ok(Self {
            inner: Arc::new(SupervisedNetworkHostInner {
                handle,
                owner_id,
                readiness_attempted: AtomicBool::new(false),
            }),
        })
    }

    /// Sends the private readiness frame once the guest has initialized.
    pub fn publish_readiness(&self) -> Result<(), SupervisedNetworkHostError> {
        let _lifecycle = network_host_lifecycle_lock();
        if !supervised_network_host_is_active_locked(&self.inner) {
            return Err(SupervisedNetworkHostError::ReadinessUnavailable);
        }
        if self.inner.readiness_attempted.swap(true, Ordering::AcqRel) {
            return Err(SupervisedNetworkHostError::ReadinessUnavailable);
        }
        let result = unsafe {
            stasis_network::stasis_network_host_publish_supervision_join_url(
                self.inner.handle as *mut stasis_network::NetworkHost,
            )
        };
        match result {
            1 => Ok(()),
            0 => {
                release_supervised_network_host_locked(self.inner.handle, self.inner.owner_id);
                Err(SupervisedNetworkHostError::ReadinessUnavailable)
            }
            _ => {
                release_supervised_network_host_locked(self.inner.handle, self.inner.owner_id);
                Err(SupervisedNetworkHostError::ReadinessFailed)
            }
        }
    }
}

#[cfg(feature = "network")]
fn network_host_lifecycle_lock() -> std::sync::MutexGuard<'static, ()> {
    NETWORK_HOST_LIFECYCLE
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(feature = "network")]
fn next_network_host_owner_id() -> Option<u64> {
    let mut current = NEXT_NETWORK_HOST_OWNER_ID.load(Ordering::Relaxed);
    loop {
        let next = current.checked_add(1)?;
        match NEXT_NETWORK_HOST_OWNER_ID.compare_exchange_weak(
            current,
            next,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => return Some(current),
            Err(observed) => current = observed,
        }
    }
}

#[cfg(feature = "network")]
struct NetworkHostReservation {
    slot_value: usize,
    committed: bool,
}

#[cfg(feature = "network")]
impl NetworkHostReservation {
    fn claim() -> Result<Self, SupervisedNetworkHostError> {
        let _lifecycle = network_host_lifecycle_lock();
        NETWORK_HOST_HANDLE
            .compare_exchange(
                0,
                NETWORK_HOST_RESERVED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .map_err(|_| SupervisedNetworkHostError::AlreadyOwned)?;
        Ok(Self {
            slot_value: NETWORK_HOST_RESERVED,
            committed: false,
        })
    }

    fn publish(&mut self, handle: usize, owner_id: u64) -> Result<(), SupervisedNetworkHostError> {
        if handle == 0 || handle == NETWORK_HOST_RESERVED {
            return Err(SupervisedNetworkHostError::StartFailed);
        }
        let _lifecycle = network_host_lifecycle_lock();
        NETWORK_HOST_HANDLE
            .compare_exchange(self.slot_value, handle, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| SupervisedNetworkHostError::StartFailed)?;
        self.slot_value = handle;
        NETWORK_HOST_OWNER_ID.store(owner_id, Ordering::Release);
        self.committed = true;
        Ok(())
    }
}

#[cfg(feature = "network")]
impl Drop for NetworkHostReservation {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let _lifecycle = network_host_lifecycle_lock();
        if NETWORK_HOST_HANDLE
            .compare_exchange(self.slot_value, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let was_live_handle = self.slot_value != NETWORK_HOST_RESERVED;
        NETWORK_HOST_OWNER_ID.store(0, Ordering::Release);
        if was_live_handle {
            unsafe {
                stasis_network::stasis_network_host_stop(
                    self.slot_value as *mut stasis_network::NetworkHost,
                );
            }
        }
    }
}

#[cfg(feature = "network")]
fn start_supervised_network_host(
    start: impl FnOnce() -> Result<(usize, u16), SupervisedNetworkHostError>,
) -> Result<(usize, u64), SupervisedNetworkHostError> {
    let mut reservation = NetworkHostReservation::claim()?;
    let owner_id = next_network_host_owner_id().ok_or(SupervisedNetworkHostError::StartFailed)?;
    let (handle, port) = start()?;
    if handle == 0 || handle == NETWORK_HOST_RESERVED {
        return Err(SupervisedNetworkHostError::StartFailed);
    }
    if port == 0 {
        unsafe {
            stasis_network::stasis_network_host_stop(handle as *mut stasis_network::NetworkHost);
        }
        return Err(SupervisedNetworkHostError::StartFailed);
    }
    if reservation.publish(handle, owner_id).is_err() {
        unsafe {
            stasis_network::stasis_network_host_stop(handle as *mut stasis_network::NetworkHost);
        }
        return Err(SupervisedNetworkHostError::StartFailed);
    }
    Ok((handle, owner_id))
}

#[cfg(feature = "network")]
fn supervised_network_host_is_active_locked(inner: &SupervisedNetworkHostInner) -> bool {
    NETWORK_HOST_HANDLE.load(Ordering::Acquire) == inner.handle
        && NETWORK_HOST_OWNER_ID.load(Ordering::Acquire) == inner.owner_id
}

#[cfg(feature = "network")]
fn release_supervised_network_host_locked(handle: usize, owner_id: u64) -> bool {
    if handle == 0
        || handle == NETWORK_HOST_RESERVED
        || NETWORK_HOST_OWNER_ID.load(Ordering::Acquire) != owner_id
        || NETWORK_HOST_HANDLE
            .compare_exchange(handle, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return false;
    }
    NETWORK_HOST_OWNER_ID.store(0, Ordering::Release);
    unsafe {
        stasis_network::stasis_network_host_stop(handle as *mut stasis_network::NetworkHost);
    }
    true
}

#[cfg(feature = "network")]
fn network_host_live_handle_locked() -> Option<usize> {
    match NETWORK_HOST_HANDLE.load(Ordering::Acquire) {
        0 | NETWORK_HOST_RESERVED => None,
        handle => Some(handle),
    }
}

pub fn set_recording_clock(fps: u32, frame: u64) {
    RECORDING_CLOCK_FPS.store(u64::from(fps), Ordering::Release);
    RECORDING_CLOCK_FRAME.store(frame, Ordering::Release);
}

pub fn set_recording_clock_frame(frame: u64) {
    RECORDING_CLOCK_FRAME.store(frame, Ordering::Release);
}

pub fn clear_recording_clock() {
    RECORDING_CLOCK_FPS.store(0, Ordering::Release);
    RECORDING_CLOCK_FRAME.store(0, Ordering::Release);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JitProfileSample {
    pub root: JitProfileRoot,
    pub function_id: u32,
    pub calls: u64,
    pub inclusive_ns: u64,
    pub exclusive_ns: u64,
    pub max_inclusive_ns: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum JitProfileRoot {
    Tick,
    Render,
    Unscoped,
}

/// Restores the current thread's JIT profile root when dropped.
///
/// ```compile_fail
/// fn require_send<T: Send>() {}
/// require_send::<stasis_dynload::JitProfileRootGuard>();
/// ```
pub struct JitProfileRootGuard {
    previous: JitProfileRoot,
    _not_send: PhantomData<Rc<()>>,
}

impl JitProfileRootGuard {
    pub fn enter(root: JitProfileRoot) -> Self {
        let previous = JIT_PROFILE_ROOT.with(|current| current.replace(root));
        Self {
            previous,
            _not_send: PhantomData,
        }
    }
}

impl Drop for JitProfileRootGuard {
    fn drop(&mut self) {
        JIT_PROFILE_ROOT.with(|current| current.set(self.previous));
    }
}

struct JitProfileFrame {
    root: JitProfileRoot,
    function_id: u32,
    generation: u64,
    profile_frame_id: Option<u64>,
    started: Instant,
    child_ns: u64,
}

#[derive(Default)]
struct JitProfilePendingAggregate {
    calls: u64,
    inclusive_ns: u64,
    exclusive_ns: u64,
    max_inclusive_ns: u64,
}

#[derive(Default)]
struct JitProfileAggregate {
    calls: AtomicU64,
    inclusive_ns: AtomicU64,
    exclusive_ns: AtomicU64,
    max_inclusive_ns: AtomicU64,
}

#[derive(Default)]
struct JitProfileState {
    generation: u64,
    frames: Vec<JitProfileFrame>,
    aggregate_cache: HashMap<(JitProfileRoot, u32), Arc<JitProfileAggregate>>,
    pending_frames: HashMap<u64, HashMap<(JitProfileRoot, u32), JitProfilePendingAggregate>>,
}

thread_local! {
    static JIT_PROFILE_STATE: RefCell<JitProfileState> = RefCell::new(JitProfileState::default());
    static JIT_PROFILE_ROOT: Cell<JitProfileRoot> = const { Cell::new(JitProfileRoot::Unscoped) };
    static JIT_PROFILE_CURRENT_FRAME: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Stages one thread's JIT profile costs until this frame is committed or dropped.
///
/// ```compile_fail
/// fn require_send<T: Send>() {}
/// require_send::<stasis_dynload::JitProfileFrameGuard>();
/// ```
pub struct JitProfileFrameGuard {
    frame_id: u64,
    previous: Option<u64>,
    committed: bool,
    _not_send: PhantomData<Rc<()>>,
}

impl JitProfileFrameGuard {
    pub fn enter(frame_id: u64) -> Self {
        let previous = JIT_PROFILE_CURRENT_FRAME.with(|current| current.replace(Some(frame_id)));
        Self {
            frame_id,
            previous,
            committed: false,
            _not_send: PhantomData,
        }
    }

    pub fn commit(mut self) -> Vec<JitProfileSample> {
        if self.committed {
            return Vec::new();
        }
        JIT_PROFILE_CURRENT_FRAME.with(|current| current.set(self.previous));
        self.committed = true;
        let pending = JIT_PROFILE_STATE.with(|state| {
            state
                .borrow_mut()
                .pending_frames
                .remove(&self.frame_id)
                .unwrap_or_default()
        });
        let mut samples = Vec::with_capacity(pending.len());
        if !pending.is_empty() {
            let mut aggregates = jit_profile_aggregates()
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (key, staged) in pending {
                samples.push(JitProfileSample {
                    root: key.0,
                    function_id: key.1,
                    calls: staged.calls,
                    inclusive_ns: staged.inclusive_ns,
                    exclusive_ns: staged.exclusive_ns,
                    max_inclusive_ns: staged.max_inclusive_ns,
                });
                let aggregate = aggregates
                    .entry(key)
                    .or_insert_with(|| Arc::new(JitProfileAggregate::default()));
                aggregate.calls.fetch_add(staged.calls, Ordering::Relaxed);
                aggregate
                    .inclusive_ns
                    .fetch_add(staged.inclusive_ns, Ordering::Relaxed);
                aggregate
                    .exclusive_ns
                    .fetch_add(staged.exclusive_ns, Ordering::Relaxed);
                aggregate
                    .max_inclusive_ns
                    .fetch_max(staged.max_inclusive_ns, Ordering::Relaxed);
            }
        }
        samples.sort_by_key(|sample| (sample.root, sample.function_id));
        samples
    }
}

impl Drop for JitProfileFrameGuard {
    fn drop(&mut self) {
        JIT_PROFILE_CURRENT_FRAME.with(|current| current.set(self.previous));
        if !self.committed {
            JIT_PROFILE_STATE.with(|state| {
                state.borrow_mut().pending_frames.remove(&self.frame_id);
            });
        }
    }
}

fn elapsed_ns(started: Instant) -> u64 {
    started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
}

fn jit_profile_aggregates(
) -> &'static RwLock<HashMap<(JitProfileRoot, u32), Arc<JitProfileAggregate>>> {
    static AGGREGATES: OnceLock<RwLock<HashMap<(JitProfileRoot, u32), Arc<JitProfileAggregate>>>> =
        OnceLock::new();
    AGGREGATES.get_or_init(|| RwLock::new(HashMap::new()))
}

fn sync_jit_profile_generation(state: &mut JitProfileState, generation: u64) {
    if state.generation != generation {
        state.generation = generation;
        state.frames.clear();
        state.aggregate_cache.clear();
        state.pending_frames.clear();
    }
}

pub fn enable_jit_profiler() {
    reset_jit_profile();
    JIT_PROFILE_ENABLED.store(true, Ordering::Release);
}

pub fn disable_jit_profiler() {
    JIT_PROFILE_ENABLED.store(false, Ordering::Release);
    JIT_PROFILE_STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.frames.clear();
        state.pending_frames.clear();
    });
}

pub fn reset_jit_profile() {
    JIT_PROFILE_GENERATION.fetch_add(1, Ordering::AcqRel);
    JIT_PROFILE_STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.frames.clear();
        state.pending_frames.clear();
    });
    let aggregates = jit_profile_aggregates()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for aggregate in aggregates.values() {
        aggregate.calls.store(0, Ordering::Relaxed);
        aggregate.inclusive_ns.store(0, Ordering::Relaxed);
        aggregate.exclusive_ns.store(0, Ordering::Relaxed);
        aggregate.max_inclusive_ns.store(0, Ordering::Relaxed);
    }
}

pub fn jit_profile_snapshot() -> Vec<JitProfileSample> {
    let aggregates = jit_profile_aggregates()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut samples: Vec<JitProfileSample> = aggregates
        .iter()
        .map(|((root, function_id), aggregate)| JitProfileSample {
            root: *root,
            function_id: *function_id,
            calls: aggregate.calls.load(Ordering::Relaxed),
            inclusive_ns: aggregate.inclusive_ns.load(Ordering::Relaxed),
            exclusive_ns: aggregate.exclusive_ns.load(Ordering::Relaxed),
            max_inclusive_ns: aggregate.max_inclusive_ns.load(Ordering::Relaxed),
        })
        .filter(|sample| sample.calls > 0)
        .collect();
    samples.sort_by_key(|sample| (sample.root, sample.function_id));
    samples
}

pub const STASIS_PERF_METRICS_VERSION_V1: u32 = 1;
pub const STASIS_PERF_UNAVAILABLE: u32 = u32::MAX;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StasisPerformanceMetricsV1 {
    pub version: u32,
    pub size: u32,
    pub tick_us: u32,
    pub guest_render_us: u32,
    pub host_replay_us: u32,
    pub render_prep_us: u32,
    pub gpu_submit_us: u32,
    pub gpu_execution_us: u32,
    pub frame_work_us: u32,
    pub present_wait_us: u32,
    pub commands: u32,
    pub lines: u32,
    pub rectangles: u32,
    pub sprites: u32,
    pub text: u32,
    pub instances: u32,
    pub batches: u32,
    pub draw_calls: u32,
    pub texture_switches: u32,
    pub uploaded_bytes: u32,
    pub backend: [u8; 16],
}

impl StasisPerformanceMetricsV1 {
    fn unavailable() -> Self {
        Self {
            version: 0,
            size: 0,
            tick_us: STASIS_PERF_UNAVAILABLE,
            guest_render_us: STASIS_PERF_UNAVAILABLE,
            host_replay_us: STASIS_PERF_UNAVAILABLE,
            render_prep_us: STASIS_PERF_UNAVAILABLE,
            gpu_submit_us: STASIS_PERF_UNAVAILABLE,
            gpu_execution_us: STASIS_PERF_UNAVAILABLE,
            frame_work_us: STASIS_PERF_UNAVAILABLE,
            present_wait_us: STASIS_PERF_UNAVAILABLE,
            commands: STASIS_PERF_UNAVAILABLE,
            lines: STASIS_PERF_UNAVAILABLE,
            rectangles: STASIS_PERF_UNAVAILABLE,
            sprites: STASIS_PERF_UNAVAILABLE,
            text: STASIS_PERF_UNAVAILABLE,
            instances: STASIS_PERF_UNAVAILABLE,
            batches: STASIS_PERF_UNAVAILABLE,
            draw_calls: STASIS_PERF_UNAVAILABLE,
            texture_switches: STASIS_PERF_UNAVAILABLE,
            uploaded_bytes: STASIS_PERF_UNAVAILABLE,
            backend: [0; 16],
        }
    }

    pub fn backend_name(&self) -> String {
        let end = self
            .backend
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(self.backend.len());
        String::from_utf8_lossy(&self.backend[..end]).into_owned()
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_profile_frame_enter(function_id: i32) {
    if !JIT_PROFILE_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let generation = JIT_PROFILE_GENERATION.load(Ordering::Acquire);
    let started = Instant::now();
    JIT_PROFILE_STATE.with(|state| {
        let mut state = state.borrow_mut();
        sync_jit_profile_generation(&mut state, generation);
        state.frames.push(JitProfileFrame {
            root: JIT_PROFILE_ROOT.with(Cell::get),
            function_id: function_id as u32,
            generation,
            profile_frame_id: JIT_PROFILE_CURRENT_FRAME.with(Cell::get),
            started,
            child_ns: 0,
        });
    });
}

#[no_mangle]
pub extern "C" fn stasis_jit_profile_frame_leave(function_id: i32) {
    if !JIT_PROFILE_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let generation = JIT_PROFILE_GENERATION.load(Ordering::Acquire);
    JIT_PROFILE_STATE.with(|state| {
        let mut state = state.borrow_mut();
        sync_jit_profile_generation(&mut state, generation);
        let Some(frame) = state.frames.pop() else {
            return;
        };
        if frame.generation != generation || frame.function_id != function_id as u32 {
            state.frames.clear();
            return;
        }
        let inclusive_ns = elapsed_ns(frame.started);
        let exclusive_ns = inclusive_ns.saturating_sub(frame.child_ns);
        if let Some(parent) = state.frames.last_mut() {
            parent.child_ns = parent.child_ns.saturating_add(inclusive_ns);
        }
        let key = (frame.root, frame.function_id);
        if let Some(frame_id) = frame.profile_frame_id {
            let staged = state
                .pending_frames
                .entry(frame_id)
                .or_default()
                .entry(key)
                .or_default();
            staged.calls = staged.calls.saturating_add(1);
            staged.inclusive_ns = staged.inclusive_ns.saturating_add(inclusive_ns);
            staged.exclusive_ns = staged.exclusive_ns.saturating_add(exclusive_ns);
            staged.max_inclusive_ns = staged.max_inclusive_ns.max(inclusive_ns);
        } else {
            let aggregate = if let Some(aggregate) = state.aggregate_cache.get(&key) {
                Arc::clone(aggregate)
            } else {
                let mut aggregates = jit_profile_aggregates()
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let aggregate = Arc::clone(
                    aggregates
                        .entry(key)
                        .or_insert_with(|| Arc::new(JitProfileAggregate::default())),
                );
                state.aggregate_cache.insert(key, Arc::clone(&aggregate));
                aggregate
            };
            aggregate.calls.fetch_add(1, Ordering::Relaxed);
            aggregate
                .inclusive_ns
                .fetch_add(inclusive_ns, Ordering::Relaxed);
            aggregate
                .exclusive_ns
                .fetch_add(exclusive_ns, Ordering::Relaxed);
            aggregate
                .max_inclusive_ns
                .fetch_max(inclusive_ns, Ordering::Relaxed);
        }
    });
}

fn jit_output_capture() -> &'static Mutex<Option<String>> {
    static CAPTURE: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    CAPTURE.get_or_init(|| Mutex::new(None))
}

pub fn set_jit_output_capture(enabled: bool) {
    *lock_unpoisoned(jit_output_capture()) = enabled.then(String::new);
}

pub fn drain_jit_output() -> String {
    let mut capture = lock_unpoisoned(jit_output_capture());
    capture.as_mut().map(std::mem::take).unwrap_or_default()
}

fn write_jit_output(text: &str) {
    let mut capture = lock_unpoisoned(jit_output_capture());
    if let Some(capture) = capture.as_mut() {
        capture.push_str(text);
    } else {
        print!("{text}");
        let _ = std::io::stdout().flush();
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JitDebugValue {
    I64 { type_tag: i32, value: i64 },
    F64 { type_tag: i32, value: f64 },
}

#[derive(Debug, Clone, PartialEq)]
pub struct JitDebugFrame {
    pub function_id: u32,
    pub site_id: u32,
    pub values: HashMap<u32, JitDebugValue>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JitDebugStop {
    pub sequence: u64,
    pub function_id: u32,
    pub site_id: u32,
    pub frames: Vec<JitDebugFrame>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JitDebugResume {
    Continue,
    StepIn,
    StepOver,
    StepOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JitDebugRunMode {
    Continue,
    StepIn,
    StepOver { depth: usize },
    StepOut { depth: usize },
}

struct JitDebugState {
    enabled: bool,
    breakpoints: HashSet<(u32, u32)>,
    frames: Vec<JitDebugFrame>,
    mode: JitDebugRunMode,
    stopped: Option<JitDebugStop>,
    sequence: u64,
}

impl Default for JitDebugState {
    fn default() -> Self {
        Self {
            enabled: false,
            breakpoints: HashSet::new(),
            frames: Vec::new(),
            mode: JitDebugRunMode::Continue,
            stopped: None,
            sequence: 0,
        }
    }
}

fn jit_debug_controller() -> &'static (Mutex<JitDebugState>, Condvar) {
    static CONTROLLER: OnceLock<(Mutex<JitDebugState>, Condvar)> = OnceLock::new();
    CONTROLLER.get_or_init(|| (Mutex::new(JitDebugState::default()), Condvar::new()))
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn enable_jit_debugger(breakpoints: impl IntoIterator<Item = (u32, u32)>) {
    let (state, wake) = jit_debug_controller();
    let mut state = lock_unpoisoned(state);
    state.enabled = true;
    state.breakpoints = breakpoints.into_iter().collect();
    state.frames.clear();
    state.mode = JitDebugRunMode::Continue;
    state.stopped = None;
    JIT_DEBUG_ENABLED.store(true, Ordering::Release);
    wake.notify_all();
}

pub fn set_jit_debug_breakpoints(breakpoints: impl IntoIterator<Item = (u32, u32)>) {
    let (state, _) = jit_debug_controller();
    lock_unpoisoned(state).breakpoints = breakpoints.into_iter().collect();
}

pub fn disable_jit_debugger() {
    JIT_DEBUG_ENABLED.store(false, Ordering::Release);
    let (state, wake) = jit_debug_controller();
    let mut state = lock_unpoisoned(state);
    state.enabled = false;
    state.frames.clear();
    state.stopped = None;
    state.mode = JitDebugRunMode::Continue;
    wake.notify_all();
}

pub fn jit_debug_stop() -> Option<JitDebugStop> {
    let (state, _) = jit_debug_controller();
    lock_unpoisoned(state).stopped.clone()
}

pub fn wait_for_jit_debug_stop(after_sequence: u64, timeout: Duration) -> Option<JitDebugStop> {
    let (state, wake) = jit_debug_controller();
    let mut state = lock_unpoisoned(state);
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(stop) = state
            .stopped
            .as_ref()
            .filter(|stop| stop.sequence > after_sequence)
        {
            return Some(stop.clone());
        }
        if !state.enabled {
            return None;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let (next, result) = wake
            .wait_timeout(state, remaining)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state = next;
        if result.timed_out() {
            return state
                .stopped
                .as_ref()
                .filter(|stop| stop.sequence > after_sequence)
                .cloned();
        }
    }
}

pub fn resume_jit_debugger(resume: JitDebugResume) -> Result<(), String> {
    let (state, wake) = jit_debug_controller();
    let mut state = lock_unpoisoned(state);
    if !state.enabled {
        return Err("JIT debugger is not enabled".to_string());
    }
    let depth = state.frames.len();
    state.mode = match resume {
        JitDebugResume::Continue => JitDebugRunMode::Continue,
        JitDebugResume::StepIn => JitDebugRunMode::StepIn,
        JitDebugResume::StepOver => JitDebugRunMode::StepOver { depth },
        JitDebugResume::StepOut => JitDebugRunMode::StepOut { depth },
    };
    state.stopped = None;
    wake.notify_all();
    Ok(())
}

pub fn pause_jit_debugger() -> Result<(), String> {
    let (state, _) = jit_debug_controller();
    let mut state = lock_unpoisoned(state);
    if !state.enabled {
        return Err("JIT debugger is not enabled".to_string());
    }
    state.mode = JitDebugRunMode::StepIn;
    Ok(())
}

#[no_mangle]
pub extern "C" fn stasis_jit_debug_frame_enter(function_id: i32) {
    if !JIT_DEBUG_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let (state, _) = jit_debug_controller();
    let mut state = lock_unpoisoned(state);
    if state.enabled {
        state.frames.push(JitDebugFrame {
            function_id: function_id as u32,
            site_id: 0,
            values: HashMap::new(),
        });
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_debug_frame_leave(function_id: i32) {
    if !JIT_DEBUG_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let (state, _) = jit_debug_controller();
    let mut state = lock_unpoisoned(state);
    if !state.enabled {
        return;
    }
    if state
        .frames
        .last()
        .is_some_and(|frame| frame.function_id == function_id as u32)
    {
        state.frames.pop();
    } else {
        state.frames.clear();
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_debug_values_begin() {
    if !JIT_DEBUG_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let (state, _) = jit_debug_controller();
    let mut state = lock_unpoisoned(state);
    if let Some(frame) = state.frames.last_mut() {
        frame.values.clear();
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_debug_value_i64(slot: i32, type_tag: i32, value: i64) {
    if !JIT_DEBUG_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let (state, _) = jit_debug_controller();
    let mut state = lock_unpoisoned(state);
    if let Some(frame) = state.frames.last_mut() {
        frame
            .values
            .insert(slot as u32, JitDebugValue::I64 { type_tag, value });
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_debug_value_f64(slot: i32, type_tag: i32, value: f64) {
    if !JIT_DEBUG_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let (state, _) = jit_debug_controller();
    let mut state = lock_unpoisoned(state);
    if let Some(frame) = state.frames.last_mut() {
        frame
            .values
            .insert(slot as u32, JitDebugValue::F64 { type_tag, value });
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_debug_statement(function_id: i32, site_id: i32) {
    if !JIT_DEBUG_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let (state, wake) = jit_debug_controller();
    let mut state = lock_unpoisoned(state);
    if !state.enabled {
        return;
    }
    let function_id = function_id as u32;
    let site_id = site_id as u32;
    let depth = state.frames.len();
    if let Some(frame) = state.frames.last_mut() {
        frame.site_id = site_id;
    }
    let should_stop = state.breakpoints.contains(&(function_id, site_id))
        || match state.mode {
            JitDebugRunMode::Continue => false,
            JitDebugRunMode::StepIn => true,
            JitDebugRunMode::StepOver { depth: target } => depth <= target,
            JitDebugRunMode::StepOut { depth: target } => depth < target,
        };
    if !should_stop {
        return;
    }
    state.sequence = state.sequence.saturating_add(1);
    state.mode = JitDebugRunMode::Continue;
    state.stopped = Some(JitDebugStop {
        sequence: state.sequence,
        function_id,
        site_id,
        frames: state.frames.clone(),
    });
    wake.notify_all();
    while state.enabled && state.stopped.is_some() {
        state = wake
            .wait(state)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
}

pub fn publish_jit_host_entry_targets(targets: JitHostEntryTargets) -> Result<(), String> {
    validate_jit_host_entry_targets(&targets)?;
    if let Some(active) = jit_host_entry_targets() {
        if targets.revision <= active.revision {
            return Err(format!(
                "stale JIT host-entry revision {} cannot replace active revision {}",
                targets.revision, active.revision
            ));
        }
    }
    install_jit_host_entry_targets(targets);
    Ok(())
}

pub fn begin_jit_host_entry_session(targets: JitHostEntryTargets) -> Result<(), String> {
    validate_jit_host_entry_targets(&targets)?;
    install_jit_host_entry_targets(targets);
    Ok(())
}

fn install_jit_host_entry_targets(targets: JitHostEntryTargets) {
    let published = Box::into_raw(Box::new(targets)) as usize;
    JIT_HOST_ENTRY_TARGETS.store(published, Ordering::Release);
}

pub fn validate_jit_host_entry_targets(targets: &JitHostEntryTargets) -> Result<(), String> {
    if targets.main == 0 || targets.tick == 0 || targets.render == 0 {
        return Err(
            "JIT host-entry publication requires non-zero main, tick, and render targets"
                .to_string(),
        );
    }
    Ok(())
}

pub fn jit_host_entry_targets() -> Option<JitHostEntryTargets> {
    let published = JIT_HOST_ENTRY_TARGETS.load(Ordering::Acquire);
    if published == 0 {
        return None;
    }
    Some(unsafe { *(published as *const JitHostEntryTargets) })
}

pub fn jit_host_main_trampoline_ptr() -> usize {
    stasis_jit_host_main_trampoline as *const () as usize
}

pub fn jit_host_tick_trampoline_ptr() -> usize {
    stasis_jit_host_tick_trampoline as *const () as usize
}

pub fn jit_host_render_trampoline_ptr() -> usize {
    stasis_jit_host_render_trampoline as *const () as usize
}

pub fn jit_host_on_code_swap_trampoline_ptr() -> usize {
    stasis_jit_host_on_code_swap_trampoline as *const () as usize
}

fn active_jit_host_target(select: impl FnOnce(JitHostEntryTargets) -> Option<usize>) -> usize {
    jit_host_entry_targets().and_then(select).unwrap_or(0)
}

extern "C" fn stasis_jit_host_main_trampoline() -> i32 {
    call_jit_host_i32_target(active_jit_host_target(|targets| Some(targets.main)))
}

extern "C" fn stasis_jit_host_tick_trampoline() -> i32 {
    call_jit_host_i32_target(active_jit_host_target(|targets| Some(targets.tick)))
}

extern "C" fn stasis_jit_host_render_trampoline() -> i32 {
    let Some(targets) = jit_host_entry_targets() else {
        return -1;
    };
    match (
        targets.render_construction_reset,
        targets.render_construction_finish,
    ) {
        (Some(reset), Some(finish)) => {
            call_jit_host_void_target(reset);
            let result = call_jit_host_i32_target(targets.render);
            call_jit_host_i32_arg_target(finish, result)
        }
        (None, None) => call_jit_host_i32_target(targets.render),
        _ => -1,
    }
}

extern "C" fn stasis_jit_host_on_code_swap_trampoline() {
    let _external_urls = ExternalUrlSuppression::enter();
    if let Some(target) = jit_host_entry_targets().and_then(|targets| targets.on_code_swap) {
        call_jit_host_void_target(target);
    }
}

fn call_jit_host_i32_target(address: usize) -> i32 {
    if address == 0 {
        return -1;
    }
    #[cfg(windows)]
    let callback: extern "system" fn() -> i32 = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn() -> i32 = unsafe { std::mem::transmute(address) };
    callback()
}

fn call_jit_host_void_target(address: usize) {
    if address == 0 {
        return;
    }
    #[cfg(windows)]
    let callback: extern "system" fn() = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn() = unsafe { std::mem::transmute(address) };
    callback();
}

fn call_jit_host_i32_arg_target(address: usize, value: i32) -> i32 {
    if address == 0 {
        return -1;
    }
    #[cfg(windows)]
    let callback: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(address) };
    callback(value)
}

pub fn invoke_noarg_u64(address: usize) -> Result<u64, String> {
    if address == 0 {
        return Err("cannot invoke null function pointer".to_string());
    }
    let _dispatch_lock = jit_dispatch_lock()
        .lock()
        .expect("jit dispatch lock mutex poisoned");
    let _execution = JitExecutionGuard::enter();
    #[cfg(windows)]
    {
        let callback: extern "system" fn() -> u64 = unsafe { std::mem::transmute(address) };
        return Ok(callback());
    }
    #[cfg(not(windows))]
    {
        let callback: extern "C" fn() -> u64 = unsafe { std::mem::transmute(address) };
        Ok(callback())
    }
}

pub fn invoke_noarg_i32(address: usize) -> Result<i32, String> {
    if address == 0 {
        return Err("cannot invoke null function pointer".to_string());
    }
    let _dispatch_lock = jit_dispatch_lock()
        .lock()
        .expect("jit dispatch lock mutex poisoned");
    let _execution = JitExecutionGuard::enter();
    #[cfg(windows)]
    {
        let callback: extern "system" fn() -> i32 = unsafe { std::mem::transmute(address) };
        return Ok(callback());
    }
    #[cfg(not(windows))]
    {
        let callback: extern "C" fn() -> i32 = unsafe { std::mem::transmute(address) };
        Ok(callback())
    }
}

pub fn invoke_noarg_void(address: usize) -> Result<(), String> {
    if address == 0 {
        return Err("cannot invoke null function pointer".to_string());
    }
    let _dispatch_lock = jit_dispatch_lock()
        .lock()
        .expect("jit dispatch lock mutex poisoned");
    let _execution = JitExecutionGuard::enter();
    #[cfg(windows)]
    {
        let callback: extern "system" fn() = unsafe { std::mem::transmute(address) };
        callback();
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        let callback: extern "C" fn() = unsafe { std::mem::transmute(address) };
        callback();
        Ok(())
    }
}

thread_local! {
    static CODE_SWAP_REJECTION: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub fn invoke_code_swap_hook(address: usize) -> Result<(), String> {
    let _external_urls = ExternalUrlSuppression::enter();
    let _ = CODE_SWAP_REJECTION.with(|rejection| rejection.borrow_mut().take());
    invoke_noarg_void(address)?;
    CODE_SWAP_REJECTION.with(|rejection| rejection.borrow_mut().take().map_or(Ok(()), Err))
}

#[no_mangle]
pub extern "C" fn stasis_jit_reject_code_swap() {
    CODE_SWAP_REJECTION.with(|rejection| {
        *rejection.borrow_mut() = Some("hook requested rejection".to_string());
    });
}

pub fn invoke_i32_to_void(address: usize, arg0: i32) -> Result<(), String> {
    if address == 0 {
        return Err("cannot invoke null function pointer".to_string());
    }
    let _dispatch_lock = jit_dispatch_lock()
        .lock()
        .expect("jit dispatch lock mutex poisoned");
    let _execution = JitExecutionGuard::enter();
    #[cfg(windows)]
    {
        let callback: extern "system" fn(i32) = unsafe { std::mem::transmute(address) };
        callback(arg0);
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        let callback: extern "C" fn(i32) = unsafe { std::mem::transmute(address) };
        callback(arg0);
        Ok(())
    }
}

/// Invoke a guest ABI function with one i32 argument and an i32 result.
///
/// The address is produced by the JIT, so keeping the platform calling
/// convention and the dispatch/execution guards in one helper prevents hosts
/// from accidentally introducing a second callback ABI.
pub fn invoke_i32_to_i32(address: usize, arg0: i32) -> Result<i32, String> {
    if address == 0 {
        return Err("cannot invoke null function pointer".to_string());
    }
    let _dispatch_lock = jit_dispatch_lock()
        .lock()
        .expect("jit dispatch lock mutex poisoned");
    let _execution = JitExecutionGuard::enter();
    #[cfg(windows)]
    {
        let callback: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(address) };
        return Ok(callback(arg0));
    }
    #[cfg(not(windows))]
    {
        let callback: extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(address) };
        Ok(callback(arg0))
    }
}

/// Calls a guest function whose only parameter is a pointer, such as the hidden array return
/// record of a no-argument function that returns an array.
pub fn invoke_ptr_to_i32(address: usize, arg0: usize) -> Result<i32, String> {
    if address == 0 {
        return Err("cannot invoke null function pointer".to_string());
    }
    let _dispatch_lock = jit_dispatch_lock()
        .lock()
        .expect("jit dispatch lock mutex poisoned");
    let _execution = JitExecutionGuard::enter();
    #[cfg(windows)]
    {
        let callback: extern "system" fn(usize) -> i32 = unsafe { std::mem::transmute(address) };
        return Ok(callback(arg0));
    }
    #[cfg(not(windows))]
    {
        let callback: extern "C" fn(usize) -> i32 = unsafe { std::mem::transmute(address) };
        Ok(callback(arg0))
    }
}

pub fn invoke_i32_i32_to_i32(address: usize, left: i32, right: i32) -> Result<i32, String> {
    if address == 0 {
        return Err("cannot invoke null function pointer".to_string());
    }
    let _dispatch_lock = jit_dispatch_lock()
        .lock()
        .expect("jit dispatch lock mutex poisoned");
    let _execution = JitExecutionGuard::enter();
    #[cfg(windows)]
    {
        let callback: extern "system" fn(i32, i32) -> i32 = unsafe { std::mem::transmute(address) };
        return Ok(callback(left, right));
    }
    #[cfg(not(windows))]
    {
        let callback: extern "C" fn(i32, i32) -> i32 = unsafe { std::mem::transmute(address) };
        Ok(callback(left, right))
    }
}

pub fn invoke_i32_i32_i32_to_i32(
    address: usize,
    arg0: i32,
    arg1: i32,
    arg2: i32,
) -> Result<i32, String> {
    if address == 0 {
        return Err("cannot invoke null function pointer".to_string());
    }
    let _dispatch_lock = jit_dispatch_lock()
        .lock()
        .expect("jit dispatch lock mutex poisoned");
    let _execution = JitExecutionGuard::enter();
    #[cfg(windows)]
    {
        let callback: extern "system" fn(i32, i32, i32) -> i32 =
            unsafe { std::mem::transmute(address) };
        return Ok(callback(arg0, arg1, arg2));
    }
    #[cfg(not(windows))]
    {
        let callback: extern "C" fn(i32, i32, i32) -> i32 = unsafe { std::mem::transmute(address) };
        Ok(callback(arg0, arg1, arg2))
    }
}

pub fn invoke_i32_i32_to_void(address: usize, arg0: i32, arg1: i32) -> Result<(), String> {
    if address == 0 {
        return Err("cannot invoke null function pointer".to_string());
    }
    let _dispatch_lock = jit_dispatch_lock()
        .lock()
        .expect("jit dispatch lock mutex poisoned");
    let _execution = JitExecutionGuard::enter();
    #[cfg(windows)]
    let callback: extern "system" fn(i32, i32) = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32, i32) = unsafe { std::mem::transmute(address) };
    callback(arg0, arg1);
    Ok(())
}

pub fn invoke_i32_i32_i32_to_void(
    address: usize,
    arg0: i32,
    arg1: i32,
    arg2: i32,
) -> Result<(), String> {
    if address == 0 {
        return Err("cannot invoke null function pointer".to_string());
    }
    let _dispatch_lock = jit_dispatch_lock()
        .lock()
        .expect("jit dispatch lock mutex poisoned");
    let _execution = JitExecutionGuard::enter();
    #[cfg(windows)]
    let callback: extern "system" fn(i32, i32, i32) = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32, i32, i32) = unsafe { std::mem::transmute(address) };
    callback(arg0, arg1, arg2);
    Ok(())
}

pub fn invoke_i32_i32_i32_i32_to_void(
    address: usize,
    arg0: i32,
    arg1: i32,
    arg2: i32,
    arg3: i32,
) -> Result<(), String> {
    if address == 0 {
        return Err("cannot invoke null function pointer".to_string());
    }
    let _dispatch_lock = jit_dispatch_lock()
        .lock()
        .expect("jit dispatch lock mutex poisoned");
    let _execution = JitExecutionGuard::enter();
    #[cfg(windows)]
    {
        let callback: extern "system" fn(i32, i32, i32, i32) =
            unsafe { std::mem::transmute(address) };
        callback(arg0, arg1, arg2, arg3);
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        let callback: extern "C" fn(i32, i32, i32, i32) = unsafe { std::mem::transmute(address) };
        callback(arg0, arg1, arg2, arg3);
        Ok(())
    }
}

pub fn invoke_i32_i32_i32_f32_to_void(
    address: usize,
    arg0: i32,
    arg1: i32,
    arg2: i32,
    arg3: f32,
) -> Result<(), String> {
    if address == 0 {
        return Err("cannot invoke null function pointer".to_string());
    }
    let _dispatch_lock = jit_dispatch_lock()
        .lock()
        .expect("jit dispatch lock mutex poisoned");
    let _execution = JitExecutionGuard::enter();
    #[cfg(windows)]
    {
        let callback: extern "system" fn(i32, i32, i32, f32) =
            unsafe { std::mem::transmute(address) };
        callback(arg0, arg1, arg2, arg3);
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        let callback: extern "C" fn(i32, i32, i32, f32) = unsafe { std::mem::transmute(address) };
        callback(arg0, arg1, arg2, arg3);
        Ok(())
    }
}

// ============================================================
// stasis_graphics host API (dev in-process runner)
// ============================================================

const STASIS_GRAPHICS_RUNTIME_ABI_VERSION: i32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GameWindowPlacement {
    /// Outer window bounds in SDL's platform-native desktop coordinates.
    pub outer: DesktopRect,
    /// Usable bounds of the monitor containing the game window, in the same coordinates.
    pub usable_monitor: DesktopRect,
    /// Content scale expected for readable UI on the window's current display.
    pub display_scale: f32,
    /// Physical pixels per SDL window coordinate (1.0 on Windows).
    pub pixel_density: f32,
    pub minimized: bool,
    pub maximized: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorPlacement {
    pub usable: DesktopRect,
    pub display_scale: f32,
    pub pixel_density: f32,
}

fn decode_window_placement(
    values: [i32; 10],
    scales: [f32; 2],
) -> Result<GameWindowPlacement, String> {
    let outer = decode_desktop_rect(
        values[..4].try_into().expect("fixed window bounds"),
        "window",
    )?;
    let usable_monitor = decode_desktop_rect(
        values[4..8].try_into().expect("fixed monitor bounds"),
        "monitor",
    )?;
    validate_window_scales(scales)?;
    Ok(GameWindowPlacement {
        outer,
        usable_monitor,
        display_scale: scales[0],
        pixel_density: scales[1],
        minimized: values[8] != 0,
        maximized: values[9] != 0,
    })
}

fn decode_desktop_rect(values: [i32; 4], label: &str) -> Result<DesktopRect, String> {
    if values[2] < 1 || values[3] < 1 {
        return Err(format!(
            "graphics runtime returned invalid native {label} bounds"
        ));
    }
    Ok(DesktopRect {
        x: values[0],
        y: values[1],
        width: values[2],
        height: values[3],
    })
}

fn validate_window_scales(scales: [f32; 2]) -> Result<(), String> {
    if !scales[0].is_finite() || scales[0] <= 0.0 || !scales[1].is_finite() || scales[1] <= 0.0 {
        return Err("graphics runtime returned invalid native window scale".to_string());
    }
    Ok(())
}

fn verify_graphics_runtime_abi(lib: &Library, path: &Path) -> Result<(), String> {
    let address = lib
        .symbol_address("stasis_graphics_runtime_abi_version")
        .map_err(|_| {
            format!(
                "incompatible stasis graphics runtime {}: missing ABI version",
                path.display()
            )
        })?;
    #[cfg(windows)]
    let actual = {
        let version: extern "system" fn() -> i32 = unsafe { std::mem::transmute(address) };
        version()
    };
    #[cfg(not(windows))]
    let actual = {
        let version: extern "C" fn() -> i32 = unsafe { std::mem::transmute(address) };
        version()
    };
    if actual != STASIS_GRAPHICS_RUNTIME_ABI_VERSION {
        return Err(format!(
            "incompatible stasis graphics runtime {}: expected ABI {}, found {}",
            path.display(),
            STASIS_GRAPHICS_RUNTIME_ABI_VERSION,
            actual
        ));
    }
    Ok(())
}

pub fn graphics_runtime_build_fingerprint(path: &Path) -> Result<String, String> {
    let lib = Library::load(path)?;
    verify_graphics_runtime_abi(&lib, path)?;
    read_graphics_runtime_string(
        &lib,
        path,
        "stasis_graphics_build_fingerprint",
        "build fingerprint",
    )
}

pub fn graphics_runtime_identity(path: &Path) -> Result<(String, String), String> {
    let lib = Library::load(path)?;
    verify_graphics_runtime_abi(&lib, path)?;
    let release_id =
        read_graphics_runtime_string(&lib, path, "stasis_graphics_release_id", "release identity")?;
    let fingerprint = read_graphics_runtime_string(
        &lib,
        path,
        "stasis_graphics_build_fingerprint",
        "build fingerprint",
    )?;
    Ok((release_id, fingerprint))
}

pub fn is_verified_build_fingerprint(value: &str) -> bool {
    let value = value.trim();
    value.len() == 64
        && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        && !value.eq_ignore_ascii_case("development")
}

fn verify_graphics_runtime_build_fingerprint_on_library(
    lib: &Library,
    path: &Path,
    expected: &str,
) -> Result<(), String> {
    if !is_verified_build_fingerprint(expected) {
        return Err(
            "stasis CLI has no verified build fingerprint; refusing installed runtime startup"
                .to_string(),
        );
    }
    let actual = read_graphics_runtime_string(
        lib,
        path,
        "stasis_graphics_build_fingerprint",
        "build fingerprint",
    )?;
    if actual != expected {
        return Err(format!(
            "toolchain build fingerprint mismatch: stasis is '{expected}' but {} is '{actual}'",
            path.display()
        ));
    }
    Ok(())
}

fn read_graphics_runtime_string(
    lib: &Library,
    path: &Path,
    symbol: &str,
    label: &str,
) -> Result<String, String> {
    let address = lib.symbol_address(symbol).map_err(|_| {
        format!(
            "incompatible stasis graphics runtime {}: missing {label}",
            path.display()
        )
    })?;
    #[cfg(windows)]
    let value = {
        let identity: extern "system" fn() -> *const c_char =
            unsafe { std::mem::transmute(address) };
        identity()
    };
    #[cfg(not(windows))]
    let value = {
        let identity: extern "C" fn() -> *const c_char = unsafe { std::mem::transmute(address) };
        identity()
    };
    if value.is_null() {
        return Err(format!(
            "incompatible stasis graphics runtime {}: empty {label}",
            path.display(),
        ));
    }
    let value = unsafe { std::ffi::CStr::from_ptr(value) }
        .to_str()
        .map_err(|_| {
            format!(
                "incompatible stasis graphics runtime {}: {label} is not UTF-8",
                path.display(),
            )
        })?;
    if value.trim().is_empty() {
        return Err(format!(
            "incompatible stasis graphics runtime {}: empty {label}",
            path.display()
        ));
    }
    Ok(value.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecordingAudioHealthV1 {
    pub push_attempts: u32,
    pub requested_frames: u32,
    pub accepted_frames: u32,
    pub refused_pushes: u32,
    pub refused_frames: u32,
    pub callbacks: u32,
    pub output_frames: u32,
    pub underruns: u32,
    /// `u32::MAX` means that no frame exceeded the runtime's silence threshold.
    pub first_sound_frame: u32,
    pub longest_silent_run_after_sound: u32,
    pub trailing_silent_frames: u32,
    pub peak: f32,
    pub rms: f32,
}

impl Default for RecordingAudioHealthV1 {
    fn default() -> Self {
        Self {
            push_attempts: 0,
            requested_frames: 0,
            accepted_frames: 0,
            refused_pushes: 0,
            refused_frames: 0,
            callbacks: 0,
            output_frames: 0,
            underruns: 0,
            first_sound_frame: u32::MAX,
            longest_silent_run_after_sound: 0,
            trailing_silent_frames: 0,
            peak: 0.0,
            rms: 0.0,
        }
    }
}

#[repr(C)]
struct RecordingAudioDeviceConfigV1Raw {
    struct_size: u32,
    version: u32,
    callback_hz: u32,
    refuse_push_for_ms: u32,
}

#[repr(C)]
#[derive(Default)]
struct RecordingAudioHealthV1Raw {
    struct_size: u32,
    version: u32,
    push_attempts: u32,
    requested_frames: u32,
    accepted_frames: u32,
    refused_pushes: u32,
    refused_frames: u32,
    callbacks: u32,
    output_frames: u32,
    underruns: u32,
    first_sound_frame: u32,
    longest_silent_run_after_sound: u32,
    trailing_silent_frames: u32,
    peak: f32,
    rms: f32,
}

pub struct StasisGraphicsApi {
    _lib: Library,
    runtime_path: PathBuf,
    stasis_init_window: usize,
    stasis_set_asset_root: usize,
    stasis_host_get_frame: usize,
    stasis_host_bulk_init: usize,
    stasis_host_bulk_apply_requests: usize,
    stasis_host_performance_metrics_enabled: usize,
    stasis_host_set_performance_metrics: usize,
    stasis_host_set_performance_metrics_enabled: Option<usize>,
    stasis_host_get_latest_performance_metrics_v1: Option<usize>,
    stasis_gfx_submit_u8: usize,
    stasis_gfx_set_sprite_atlas_page_size: Option<usize>,
    atlas_query_v1: Option<usize>,
    atlas_stage_v1: Option<usize>,
    atlas_commit_v1: Option<usize>,
    stasis_set_recording_config: Option<usize>,
    stasis_set_recording_audio_config: Option<usize>,
    stasis_recording_audio_pull_f32_interleaved: Option<usize>,
    stasis_recording_audio_configure_device_v1: Option<usize>,
    stasis_recording_audio_set_device_state_v1: Option<usize>,
    stasis_recording_audio_advance_v1: Option<usize>,
    stasis_recording_audio_get_health_v1: Option<usize>,
    stasis_test_get_render_submission_state: Option<usize>,
    stasis_gfx_notify_file_changed: Option<usize>,
    stasis_load_font: Option<usize>,
    stasis_host_get_window_placement: Option<usize>,
    stasis_host_apply_window_placement: Option<usize>,
    stasis_host_focus_window: Option<usize>,
    stasis_host_get_monitor_usable_bounds: Option<usize>,
    stasis_sleep_ms: usize,
}

impl StasisGraphicsApi {
    pub fn load_default() -> Result<Self, String> {
        let mut last_error = None;
        for candidate in runtime_library_candidate_paths() {
            if !candidate.exists() {
                continue;
            }
            match Self::load(&candidate) {
                Ok(api) => return Ok(api),
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            "failed to load stasis_graphics runtime library (set STASIS_RUNTIME_LIBRARY_PATH or build runtime)"
                .to_string()
        }))
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let runtime_path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let lib = Library::load(&runtime_path)?;
        verify_graphics_runtime_abi(&lib, &runtime_path)?;
        if let Some(expected) = option_env!("STASIS_BUILD_FINGERPRINT") {
            verify_graphics_runtime_build_fingerprint_on_library(&lib, &runtime_path, expected)?;
        }
        if let Some(expected) = option_env!("STASIS_RELEASE_ID") {
            let actual = read_graphics_runtime_string(
                &lib,
                &runtime_path,
                "stasis_graphics_release_id",
                "release identity",
            )?;
            if actual != expected {
                return Err(format!(
                    "toolchain release mismatch: stasis is '{expected}' but {} is '{actual}'",
                    runtime_path.display()
                ));
            }
        }
        let stasis_init_window = lib.symbol_address("stasis_init_window")?;
        let stasis_set_asset_root = lib.symbol_address("stasis_set_asset_root")?;
        let stasis_host_get_frame = lib.symbol_address("stasis_host_get_frame")?;
        let stasis_host_bulk_init = lib.symbol_address("stasis_host_bulk_init")?;
        let stasis_host_bulk_apply_requests =
            lib.symbol_address("stasis_host_bulk_apply_requests")?;
        let stasis_host_set_performance_metrics =
            lib.symbol_address("stasis_host_set_performance_metrics")?;
        let stasis_host_performance_metrics_enabled =
            lib.symbol_address("stasis_host_performance_metrics_enabled")?;
        let stasis_host_set_performance_metrics_enabled = lib
            .symbol_address("stasis_host_set_performance_metrics_enabled")
            .ok();
        let stasis_host_get_latest_performance_metrics_v1 = lib
            .symbol_address("stasis_host_get_latest_performance_metrics_v1")
            .ok();
        let stasis_gfx_submit_u8 = lib.symbol_address("stasis_gfx_submit_u8")?;
        let stasis_gfx_set_sprite_atlas_page_size = lib
            .symbol_address("stasis_gfx_set_sprite_atlas_page_size")
            .ok();
        let atlas_query_v1 = lib.symbol_address("stasis_gfx_sprite_atlas_query_v1").ok();
        let atlas_stage_v1 = lib
            .symbol_address("stasis_gfx_sprite_atlas_stage_plan_v1")
            .ok();
        let atlas_commit_v1 = lib
            .symbol_address("stasis_gfx_sprite_atlas_commit_plan_v1")
            .ok();
        let stasis_set_recording_config = lib.symbol_address("stasis_set_recording_config").ok();
        let stasis_set_recording_audio_config =
            lib.symbol_address("stasis_set_recording_audio_config").ok();
        let stasis_recording_audio_pull_f32_interleaved = lib
            .symbol_address("stasis_recording_audio_pull_f32_interleaved")
            .ok();
        let stasis_recording_audio_configure_device_v1 = lib
            .symbol_address("stasis_recording_audio_configure_device_v1")
            .ok();
        let stasis_recording_audio_set_device_state_v1 = lib
            .symbol_address("stasis_recording_audio_set_device_state_v1")
            .ok();
        let stasis_recording_audio_advance_v1 =
            lib.symbol_address("stasis_recording_audio_advance_v1").ok();
        let stasis_recording_audio_get_health_v1 = lib
            .symbol_address("stasis_recording_audio_get_health_v1")
            .ok();
        let stasis_test_get_render_submission_state = lib
            .symbol_address("stasis_test_get_render_submission_state")
            .ok();
        let stasis_gfx_notify_file_changed =
            lib.symbol_address("stasis_gfx_notify_file_changed").ok();
        let stasis_load_font = lib.symbol_address("stasis_load_font").ok();
        // Window placement is additive to graphics ABI 3. Installed older ABI-3
        // runtimes remain loadable and report this feature as unsupported.
        let stasis_host_get_window_placement =
            lib.symbol_address("stasis_host_get_window_placement").ok();
        let stasis_host_apply_window_placement = lib
            .symbol_address("stasis_host_apply_window_placement")
            .ok();
        let stasis_host_focus_window = lib.symbol_address("stasis_host_focus_window").ok();
        let stasis_host_get_monitor_usable_bounds = lib
            .symbol_address("stasis_host_get_monitor_usable_bounds")
            .ok();
        let stasis_sleep_ms = lib.symbol_address("stasis_sleep_ms")?;
        Ok(Self {
            _lib: lib,
            runtime_path,
            stasis_init_window,
            stasis_set_asset_root,
            stasis_host_get_frame,
            stasis_host_bulk_init,
            stasis_host_bulk_apply_requests,
            stasis_host_performance_metrics_enabled,
            stasis_host_set_performance_metrics,
            stasis_host_set_performance_metrics_enabled,
            stasis_host_get_latest_performance_metrics_v1,
            stasis_gfx_submit_u8,
            stasis_gfx_set_sprite_atlas_page_size,
            atlas_query_v1,
            atlas_stage_v1,
            atlas_commit_v1,
            stasis_set_recording_config,
            stasis_set_recording_audio_config,
            stasis_recording_audio_pull_f32_interleaved,
            stasis_recording_audio_configure_device_v1,
            stasis_recording_audio_set_device_state_v1,
            stasis_recording_audio_advance_v1,
            stasis_recording_audio_get_health_v1,
            stasis_test_get_render_submission_state,
            stasis_gfx_notify_file_changed,
            stasis_load_font,
            stasis_host_get_window_placement,
            stasis_host_apply_window_placement,
            stasis_host_focus_window,
            stasis_host_get_monitor_usable_bounds,
            stasis_sleep_ms,
        })
    }

    pub fn atlas_exports_v1(&self) -> Option<NativeAtlasExportsV1> {
        native_atlas_exports_v1(
            self.atlas_query_v1,
            self.atlas_stage_v1,
            self.atlas_commit_v1,
        )
    }

    pub fn runtime_path(&self) -> &Path {
        &self.runtime_path
    }

    pub fn init_window(&self, width: i32, height: i32, title: &str) -> Result<bool, String> {
        #[cfg(windows)]
        {
            let title = CString::new(title)
                .map_err(|_| "window title contains interior NUL byte".to_string())?;
            let callback: extern "system" fn(i32, i32, *const c_char) -> i32 =
                unsafe { std::mem::transmute(self.stasis_init_window) };
            let rc = callback(width, height, title.as_ptr());
            return Ok(rc != 0);
        }
        #[cfg(not(windows))]
        {
            let title = CString::new(title)
                .map_err(|_| "window title contains interior NUL byte".to_string())?;
            let callback: extern "C" fn(i32, i32, *const c_char) -> i32 =
                unsafe { std::mem::transmute(self.stasis_init_window) };
            Ok(callback(width, height, title.as_ptr()) != 0)
        }
    }

    pub fn window_placement(&self) -> Result<GameWindowPlacement, String> {
        let address = self
            .stasis_host_get_window_placement
            .ok_or_else(|| "graphics runtime lacks native window placement support".to_string())?;
        let mut integers = [0_i32; 10];
        let mut floats = [0.0_f32; 2];
        #[cfg(windows)]
        let callback: extern "system" fn(*mut i32, i32, *mut f32, i32) -> i32 =
            unsafe { std::mem::transmute(address) };
        #[cfg(not(windows))]
        let callback: extern "C" fn(*mut i32, i32, *mut f32, i32) -> i32 =
            unsafe { std::mem::transmute(address) };
        if callback(
            integers.as_mut_ptr(),
            integers.len() as i32,
            floats.as_mut_ptr(),
            floats.len() as i32,
        ) == 0
        {
            return Err("graphics runtime could not read native window placement".to_string());
        }
        decode_window_placement(integers, floats)
    }

    /// Restore, position, and resize the native game window between runtime ticks.
    ///
    /// `rect` is an outer window rectangle in SDL's platform-native desktop
    /// coordinate space, matching [`GameWindowPlacement::outer`].
    pub fn apply_window_placement(&self, rect: DesktopRect, raise: bool) -> Result<(), String> {
        if rect.width < 1 || rect.height < 1 {
            return Err("native window placement requires a positive extent".to_string());
        }
        let address = self
            .stasis_host_apply_window_placement
            .ok_or_else(|| "graphics runtime lacks native window placement support".to_string())?;
        #[cfg(windows)]
        let callback: extern "system" fn(i32, i32, i32, i32, i32) -> i32 =
            unsafe { std::mem::transmute(address) };
        #[cfg(not(windows))]
        let callback: extern "C" fn(i32, i32, i32, i32, i32) -> i32 =
            unsafe { std::mem::transmute(address) };
        if callback(
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            if raise { 1 } else { 0 },
        ) == 0
        {
            return Err("graphics runtime rejected native window placement".to_string());
        }
        Ok(())
    }

    /// Restore a minimized game window and request keyboard/mouse focus without
    /// changing its current size, position, maximized state, or fullscreen mode.
    pub fn focus_window(&self) -> Result<(), String> {
        let address = self
            .stasis_host_focus_window
            .ok_or_else(|| "graphics runtime lacks native window focus support".to_string())?;
        #[cfg(windows)]
        let callback: extern "system" fn() -> i32 = unsafe { std::mem::transmute(address) };
        #[cfg(not(windows))]
        let callback: extern "C" fn() -> i32 = unsafe { std::mem::transmute(address) };
        if callback() == 0 {
            return Err("graphics runtime rejected native window focus request".to_string());
        }
        Ok(())
    }

    /// Return the usable bounds and scales for the display containing `(x, y)`.
    /// Disconnected/off-desktop saved coordinates resolve to the primary display.
    pub fn monitor_usable_bounds_at(&self, x: i32, y: i32) -> Result<MonitorPlacement, String> {
        let address = self
            .stasis_host_get_monitor_usable_bounds
            .ok_or_else(|| "graphics runtime lacks native monitor bounds support".to_string())?;
        let mut values = [0_i32; 4];
        let mut scales = [0.0_f32; 2];
        #[cfg(windows)]
        let callback: extern "system" fn(i32, i32, *mut i32, i32, *mut f32, i32) -> i32 =
            unsafe { std::mem::transmute(address) };
        #[cfg(not(windows))]
        let callback: extern "C" fn(i32, i32, *mut i32, i32, *mut f32, i32) -> i32 =
            unsafe { std::mem::transmute(address) };
        if callback(
            x,
            y,
            values.as_mut_ptr(),
            values.len() as i32,
            scales.as_mut_ptr(),
            scales.len() as i32,
        ) == 0
        {
            return Err("graphics runtime could not resolve native monitor bounds".to_string());
        }
        let usable = decode_desktop_rect(values, "monitor")?;
        validate_window_scales(scales)?;
        Ok(MonitorPlacement {
            usable,
            display_scale: scales[0],
            pixel_density: scales[1],
        })
    }

    pub fn set_recording_config(&self, width: u32, height: u32, fps: u32) -> Result<(), String> {
        let symbol = self.stasis_set_recording_config.ok_or_else(|| {
            "graphics runtime lacks typed headless recording configuration support".to_string()
        })?;
        #[cfg(windows)]
        {
            let callback: extern "system" fn(i32, i32, u32) -> i32 =
                unsafe { std::mem::transmute(symbol) };
            if callback(width as i32, height as i32, fps) == 0 {
                return Err("graphics runtime rejected typed recording configuration".to_string());
            }
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let callback: extern "C" fn(i32, i32, u32) -> i32 =
                unsafe { std::mem::transmute(symbol) };
            if callback(width as i32, height as i32, fps) == 0 {
                return Err("graphics runtime rejected typed recording configuration".to_string());
            }
            Ok(())
        }
    }

    pub fn set_recording_audio_config(&self, enabled: bool) -> Result<(), String> {
        let symbol = self.stasis_set_recording_audio_config.ok_or_else(|| {
            "graphics runtime lacks offline recording audio configuration support".to_string()
        })?;
        #[cfg(windows)]
        {
            let callback: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(symbol) };
            if callback(if enabled { 1 } else { 0 }) == 0 {
                return Err(
                    "graphics runtime rejected offline recording audio configuration".to_string(),
                );
            }
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let callback: extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(symbol) };
            if callback(if enabled { 1 } else { 0 }) == 0 {
                return Err(
                    "graphics runtime rejected offline recording audio configuration".to_string(),
                );
            }
            Ok(())
        }
    }

    pub fn pull_recording_audio_f32_interleaved(
        &self,
        output: &mut [f32],
    ) -> Result<usize, String> {
        if output.len() % 2 != 0 {
            return Err("recording audio output must contain stereo samples".to_string());
        }
        let symbol = self
            .stasis_recording_audio_pull_f32_interleaved
            .ok_or_else(|| {
                "graphics runtime lacks offline recording audio pull support".to_string()
            })?;
        let frame_count = output.len() / 2;
        if frame_count > (i32::MAX / 2) as usize {
            return Err("recording audio pull exceeds runtime frame-count bound".to_string());
        }
        #[cfg(windows)]
        let callback: extern "system" fn(*mut f32, i32) -> i32 =
            unsafe { std::mem::transmute(symbol) };
        #[cfg(not(windows))]
        let callback: extern "C" fn(*mut f32, i32) -> i32 = unsafe { std::mem::transmute(symbol) };
        let accepted = callback(output.as_mut_ptr(), frame_count as i32);
        if accepted < 0 || accepted as usize != frame_count {
            return Err(format!(
                "graphics runtime returned {accepted} recording audio frames, expected {frame_count}"
            ));
        }
        Ok(accepted as usize)
    }

    /// Enables the additive, host-clocked recording-device simulation. Call
    /// after offline recording audio is enabled and before guest startup.
    pub fn configure_recording_audio_device_v1(
        &self,
        callback_hz: u32,
        refuse_push_for_ms: u32,
    ) -> Result<(), String> {
        let symbol = self
            .stasis_recording_audio_configure_device_v1
            .ok_or_else(|| {
                "graphics runtime lacks recording audio device simulation v1 support".to_string()
            })?;
        let config = RecordingAudioDeviceConfigV1Raw {
            struct_size: std::mem::size_of::<RecordingAudioDeviceConfigV1Raw>() as u32,
            version: 1,
            callback_hz,
            refuse_push_for_ms,
        };
        #[cfg(windows)]
        let callback: extern "system" fn(*const RecordingAudioDeviceConfigV1Raw) -> i32 =
            unsafe { std::mem::transmute(symbol) };
        #[cfg(not(windows))]
        let callback: extern "C" fn(*const RecordingAudioDeviceConfigV1Raw) -> i32 =
            unsafe { std::mem::transmute(symbol) };
        if callback(&config) == 0 {
            return Err(
                "graphics runtime rejected recording audio device simulation v1 config".to_string(),
            );
        }
        Ok(())
    }

    /// Sets the virtual device state at the current simulated host time.
    /// Pausing flushes queued PCM, matching Android device teardown behavior.
    pub fn set_recording_audio_device_state_v1(
        &self,
        accepting_pushes: bool,
        paused: bool,
    ) -> Result<(), String> {
        let symbol = self
            .stasis_recording_audio_set_device_state_v1
            .ok_or_else(|| {
                "graphics runtime lacks recording audio device state v1 support".to_string()
            })?;
        #[cfg(windows)]
        let callback: extern "system" fn(i32, i32) -> i32 = unsafe { std::mem::transmute(symbol) };
        #[cfg(not(windows))]
        let callback: extern "C" fn(i32, i32) -> i32 = unsafe { std::mem::transmute(symbol) };
        if callback(i32::from(accepting_pushes), i32::from(paused)) == 0 {
            return Err("graphics runtime rejected recording audio device state v1".to_string());
        }
        Ok(())
    }

    /// Advances one virtual device callback and fills exactly the requested
    /// interleaved stereo frame slice, including silence while paused.
    pub fn advance_recording_audio_device_f32_interleaved(
        &self,
        output: &mut [f32],
    ) -> Result<usize, String> {
        if output.is_empty() || output.len() % 2 != 0 {
            return Err("recording audio device output must contain stereo frames".to_string());
        }
        let frame_count = output.len() / 2;
        if frame_count > i32::MAX as usize {
            return Err(
                "recording audio device advance exceeds runtime frame-count bound".to_string(),
            );
        }
        let symbol = self.stasis_recording_audio_advance_v1.ok_or_else(|| {
            "graphics runtime lacks recording audio device advance v1 support".to_string()
        })?;
        #[cfg(windows)]
        let callback: extern "system" fn(*mut f32, i32) -> i32 =
            unsafe { std::mem::transmute(symbol) };
        #[cfg(not(windows))]
        let callback: extern "C" fn(*mut f32, i32) -> i32 = unsafe { std::mem::transmute(symbol) };
        let advanced = callback(output.as_mut_ptr(), frame_count as i32);
        if advanced < 0 || advanced as usize != frame_count {
            return Err(format!(
                "graphics runtime advanced {advanced} virtual recording audio frames, expected {frame_count}"
            ));
        }
        Ok(advanced as usize)
    }

    /// Returns counters and signal measurements from the virtual device.
    pub fn recording_audio_health_v1(&self) -> Result<RecordingAudioHealthV1, String> {
        let symbol = self.stasis_recording_audio_get_health_v1.ok_or_else(|| {
            "graphics runtime lacks recording audio health v1 support".to_string()
        })?;
        let mut raw = RecordingAudioHealthV1Raw {
            struct_size: std::mem::size_of::<RecordingAudioHealthV1Raw>() as u32,
            ..RecordingAudioHealthV1Raw::default()
        };
        #[cfg(windows)]
        let callback: extern "system" fn(*mut RecordingAudioHealthV1Raw) -> i32 =
            unsafe { std::mem::transmute(symbol) };
        #[cfg(not(windows))]
        let callback: extern "C" fn(*mut RecordingAudioHealthV1Raw) -> i32 =
            unsafe { std::mem::transmute(symbol) };
        if callback(&mut raw) == 0
            || raw.version != 1
            || raw.struct_size < std::mem::size_of::<RecordingAudioHealthV1Raw>() as u32
        {
            return Err("graphics runtime could not return recording audio health v1".to_string());
        }
        Ok(RecordingAudioHealthV1 {
            push_attempts: raw.push_attempts,
            requested_frames: raw.requested_frames,
            accepted_frames: raw.accepted_frames,
            refused_pushes: raw.refused_pushes,
            refused_frames: raw.refused_frames,
            callbacks: raw.callbacks,
            output_frames: raw.output_frames,
            underruns: raw.underruns,
            first_sound_frame: raw.first_sound_frame,
            longest_silent_run_after_sound: raw.longest_silent_run_after_sound,
            trailing_silent_frames: raw.trailing_silent_frames,
            peak: raw.peak,
            rms: raw.rms,
        })
    }

    pub fn set_asset_root(&self, path: &Path) -> Result<(), String> {
        let path = CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| "asset root contains an interior NUL byte".to_string())?;
        #[cfg(windows)]
        {
            let callback: extern "system" fn(*const c_char) -> i32 =
                unsafe { std::mem::transmute(self.stasis_set_asset_root) };
            if callback(path.as_ptr()) == 0 {
                return Err(format!(
                    "graphics runtime rejected asset root {}",
                    path.to_string_lossy()
                ));
            }
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let callback: extern "C" fn(*const c_char) -> i32 =
                unsafe { std::mem::transmute(self.stasis_set_asset_root) };
            if callback(path.as_ptr()) == 0 {
                return Err(format!(
                    "graphics runtime rejected asset root {}",
                    path.to_string_lossy()
                ));
            }
            Ok(())
        }
    }

    pub fn set_sprite_atlas_page_size(&self, page_size: u32) -> Result<(), String> {
        let Some(address) = self.stasis_gfx_set_sprite_atlas_page_size else {
            return if page_size == 2048 {
                Ok(())
            } else {
                Err("graphics runtime does not support graphics.sprite_atlas_page_size".to_string())
            };
        };
        #[cfg(windows)]
        {
            let callback: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(address) };
            if callback(page_size as i32) == 0 {
                return Err("graphics runtime rejected graphics.sprite_atlas_page_size".to_string());
            }
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let callback: extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(address) };
            if callback(page_size as i32) == 0 {
                return Err("graphics runtime rejected graphics.sprite_atlas_page_size".to_string());
            }
            Ok(())
        }
    }

    pub fn host_get_frame(&self, out_i32: &mut [i32], out_f32: &mut [f32]) -> Result<(), String> {
        #[cfg(windows)]
        {
            let callback: extern "system" fn(*mut i32, *mut f32) =
                unsafe { std::mem::transmute(self.stasis_host_get_frame) };
            callback(out_i32.as_mut_ptr(), out_f32.as_mut_ptr());
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let callback: extern "C" fn(*mut i32, *mut f32) =
                unsafe { std::mem::transmute(self.stasis_host_get_frame) };
            callback(out_i32.as_mut_ptr(), out_f32.as_mut_ptr());
            Ok(())
        }
    }

    pub fn host_bulk_init(&self, host_req_seq: &i32) -> Result<(), String> {
        #[cfg(windows)]
        {
            let callback: extern "system" fn(*const i32) =
                unsafe { std::mem::transmute(self.stasis_host_bulk_init) };
            callback(host_req_seq as *const i32);
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let callback: extern "C" fn(*const i32) =
                unsafe { std::mem::transmute(self.stasis_host_bulk_init) };
            callback(host_req_seq as *const i32);
            Ok(())
        }
    }

    pub fn host_bulk_apply_requests(
        &self,
        host_req_seq: &i32,
        host_req_flags: &i32,
        host_req_window_w_px: &i32,
        host_req_window_h_px: &i32,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            let callback: extern "system" fn(*const i32, *const i32, *const i32, *const i32) =
                unsafe { std::mem::transmute(self.stasis_host_bulk_apply_requests) };
            callback(
                host_req_seq as *const i32,
                host_req_flags as *const i32,
                host_req_window_w_px as *const i32,
                host_req_window_h_px as *const i32,
            );
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let callback: extern "C" fn(*const i32, *const i32, *const i32, *const i32) =
                unsafe { std::mem::transmute(self.stasis_host_bulk_apply_requests) };
            callback(
                host_req_seq as *const i32,
                host_req_flags as *const i32,
                host_req_window_w_px as *const i32,
                host_req_window_h_px as *const i32,
            );
            Ok(())
        }
    }

    pub fn host_set_performance_metrics(
        &self,
        tick_micros: u64,
        render_micros: u64,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            let callback: extern "system" fn(u64, u64) =
                unsafe { std::mem::transmute(self.stasis_host_set_performance_metrics) };
            callback(tick_micros, render_micros);
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let callback: extern "C" fn(u64, u64) =
                unsafe { std::mem::transmute(self.stasis_host_set_performance_metrics) };
            callback(tick_micros, render_micros);
            Ok(())
        }
    }

    pub fn host_performance_metrics_enabled(&self) -> Result<bool, String> {
        #[cfg(windows)]
        {
            let callback: extern "system" fn() -> i32 =
                unsafe { std::mem::transmute(self.stasis_host_performance_metrics_enabled) };
            return Ok(callback() != 0);
        }
        #[cfg(not(windows))]
        {
            let callback: extern "C" fn() -> i32 =
                unsafe { std::mem::transmute(self.stasis_host_performance_metrics_enabled) };
            Ok(callback() != 0)
        }
    }

    pub fn host_set_performance_metrics_enabled(&self, enabled: bool) -> bool {
        let Some(address) = self.stasis_host_set_performance_metrics_enabled else {
            return false;
        };
        #[cfg(windows)]
        {
            let callback: extern "system" fn(i32) = unsafe { std::mem::transmute(address) };
            callback(i32::from(enabled));
        }
        #[cfg(not(windows))]
        {
            let callback: extern "C" fn(i32) = unsafe { std::mem::transmute(address) };
            callback(i32::from(enabled));
        }
        true
    }

    pub fn host_get_latest_performance_metrics_v1(
        &self,
    ) -> Result<Option<StasisPerformanceMetricsV1>, String> {
        let Some(address) = self.stasis_host_get_latest_performance_metrics_v1 else {
            return Ok(None);
        };
        let mut metrics = StasisPerformanceMetricsV1::unavailable();
        #[cfg(windows)]
        let status = {
            let callback: extern "system" fn(*mut StasisPerformanceMetricsV1, usize) -> i32 =
                unsafe { std::mem::transmute(address) };
            callback(
                &mut metrics,
                std::mem::size_of::<StasisPerformanceMetricsV1>(),
            )
        };
        #[cfg(not(windows))]
        let status = {
            let callback: extern "C" fn(*mut StasisPerformanceMetricsV1, usize) -> i32 =
                unsafe { std::mem::transmute(address) };
            callback(
                &mut metrics,
                std::mem::size_of::<StasisPerformanceMetricsV1>(),
            )
        };
        if status == 0 {
            return Err("runtime rejected the v1 performance metrics snapshot request".to_string());
        }
        let expected_size = std::mem::size_of::<StasisPerformanceMetricsV1>();
        if metrics.version != STASIS_PERF_METRICS_VERSION_V1 {
            return Err(format!(
                "runtime returned performance metrics version {} (expected {})",
                metrics.version, STASIS_PERF_METRICS_VERSION_V1
            ));
        }
        if usize::try_from(metrics.size).unwrap_or(0) < expected_size {
            return Err(format!(
                "runtime returned performance metrics size {} (expected at least {expected_size})",
                metrics.size
            ));
        }
        Ok(Some(metrics))
    }

    pub fn gfx_submit_u8(
        &self,
        cmd_i32: &mut [i32],
        cmd_f32: &[f32],
        cmd_u8: &[u8],
    ) -> Result<(), String> {
        if let Some(exports) = self.atlas_exports_v1() {
            let _ = optimize_native_atlas_v1(exports);
        }
        #[cfg(windows)]
        {
            let callback: extern "system" fn(*mut i32, *const f32, *const u8) =
                unsafe { std::mem::transmute(self.stasis_gfx_submit_u8) };
            callback(cmd_i32.as_mut_ptr(), cmd_f32.as_ptr(), cmd_u8.as_ptr());
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let callback: extern "C" fn(*mut i32, *const f32, *const u8) =
                unsafe { std::mem::transmute(self.stasis_gfx_submit_u8) };
            callback(cmd_i32.as_mut_ptr(), cmd_f32.as_ptr(), cmd_u8.as_ptr());
            Ok(())
        }
    }

    pub fn test_render_submission_state(&self) -> Result<Option<[i32; 5]>, String> {
        let Some(address) = self.stasis_test_get_render_submission_state else {
            return Ok(None);
        };
        let mut state = [0; 5];
        #[cfg(windows)]
        {
            let callback: extern "system" fn(*mut i32, i32) -> i32 =
                unsafe { std::mem::transmute(address) };
            return Ok((callback(state.as_mut_ptr(), state.len() as i32) != 0).then_some(state));
        }
        #[cfg(not(windows))]
        {
            let callback: extern "C" fn(*mut i32, i32) -> i32 =
                unsafe { std::mem::transmute(address) };
            Ok((callback(state.as_mut_ptr(), state.len() as i32) != 0).then_some(state))
        }
    }

    pub fn notify_file_changed(&self, path: &Path) -> Result<(), String> {
        let Some(address) = self.stasis_gfx_notify_file_changed else {
            return Ok(());
        };
        let path = CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| "changed asset path contains interior NUL byte".to_string())?;
        #[cfg(windows)]
        {
            let callback: extern "system" fn(*const c_char) =
                unsafe { std::mem::transmute(address) };
            callback(path.as_ptr());
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let callback: extern "C" fn(*const c_char) = unsafe { std::mem::transmute(address) };
            callback(path.as_ptr());
            Ok(())
        }
    }

    /// Load a font through the existing path-based graphics runtime symbol.
    pub fn load_font(&self, path: &Path, size: i32) -> Result<i32, String> {
        let address = self
            .stasis_load_font
            .ok_or_else(|| "graphics runtime lacks font loading support".to_string())?;
        let path = CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| "font path contains an interior NUL byte".to_string())?;
        #[cfg(windows)]
        let callback: extern "system" fn(*const c_char, i32) -> i32 =
            unsafe { std::mem::transmute(address) };
        #[cfg(not(windows))]
        let callback: extern "C" fn(*const c_char, i32) -> i32 =
            unsafe { std::mem::transmute(address) };
        let handle = callback(path.as_ptr(), size);
        if handle <= 0 {
            return Err(format!(
                "graphics runtime rejected font {}",
                path.to_string_lossy()
            ));
        }
        Ok(handle)
    }

    pub fn sleep_ms(&self, ms: i32) -> Result<(), String> {
        #[cfg(windows)]
        {
            let callback: extern "system" fn(i32) =
                unsafe { std::mem::transmute(self.stasis_sleep_ms) };
            callback(ms);
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let callback: extern "C" fn(i32) = unsafe { std::mem::transmute(self.stasis_sleep_ms) };
            callback(ms);
            Ok(())
        }
    }
}

// ============================================================
// stasis_graphics asset API (JIT extern call bridge)
// ============================================================

struct StasisGraphicsAssetsApi {
    _lib: Library,
    stasis_gfx_load_sprite: usize,
    stasis_gfx_create_sprite_rgba: Option<usize>,
    stasis_gfx_published_generation: Option<usize>,
    stasis_gfx_set_next_sprite_atlas_policy_v3: Option<usize>,
    stasis_asset_request_sprite_with_policy_v3: Option<usize>,
    stasis_asset_request_sprite: Option<usize>,
    stasis_asset_request_audio: Option<usize>,
    stasis_asset_task_poll: Option<usize>,
    stasis_asset_task_take_handle: Option<usize>,
    stasis_asset_task_cancel: Option<usize>,
    stasis_gfx_release_sprite: usize,
    stasis_gfx_release_font: usize,
    stasis_font_status: Option<usize>,
    stasis_gfx_dump_bmp: usize,
    stasis_gfx_dump_png: Option<usize>,
    stasis_host_schedule_screenshot: Option<usize>,
    stasis_host_focus_game_window: Option<usize>,
    stasis_gfx_poll_reload: usize,
    stasis_load_font: usize,
    stasis_measure_text: usize,
    stasis_gfx_cache_text: usize,
    stasis_gfx_replace_text: Option<usize>,
    stasis_gfx_measure_text_cached: usize,
    stasis_gfx_measure_text_cached_height: usize,
    stasis_clipboard_load_ascii: Option<usize>,
    stasis_clipboard_save_ascii: Option<usize>,
    stasis_open_external_url: Option<usize>,
    stasis_audio_init: Option<usize>,
    stasis_audio_shutdown: Option<usize>,
    stasis_audio_is_available: Option<usize>,
    stasis_audio_get_sample_rate: Option<usize>,
    stasis_audio_get_channels: Option<usize>,
    stasis_audio_get_queued_frames: Option<usize>,
    stasis_audio_get_underruns: Option<usize>,
    stasis_audio_push_f32_interleaved: Option<usize>,
    stasis_audio_load_wav: Option<usize>,
    stasis_audio_release: Option<usize>,
    stasis_audio_play: Option<usize>,
    stasis_audio_stop: Option<usize>,
    stasis_audio_voice_is_playing: Option<usize>,
    stasis_audio_voice_set_paused: Option<usize>,
    stasis_audio_voice_set_volume_pan: Option<usize>,
    stasis_audio_load_music: Option<usize>,
    stasis_audio_load_effect: Option<usize>,
    stasis_audio_play_music: Option<usize>,
    stasis_audio_stop_music: Option<usize>,
    stasis_audio_pause_music: Option<usize>,
    stasis_audio_set_music_volume: Option<usize>,
    stasis_audio_play_effect: Option<usize>,
    #[cfg(windows)]
    stasis_storage_load_ascii: Option<usize>,
    #[cfg(windows)]
    stasis_storage_load_i32: Option<usize>,
    #[cfg(windows)]
    stasis_storage_save_ascii: Option<usize>,
    #[cfg(windows)]
    stasis_storage_save_i32: Option<usize>,
}

impl StasisGraphicsAssetsApi {
    fn load_default() -> Result<Self, String> {
        let mut last_error = None;
        for candidate in runtime_library_candidate_paths() {
            if !candidate.exists() {
                continue;
            }
            match Self::load(&candidate) {
                Ok(api) => return Ok(api),
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            "failed to load stasis_graphics runtime library for asset calls".to_string()
        }))
    }

    fn load(path: &Path) -> Result<Self, String> {
        let lib = Library::load(path)?;
        verify_graphics_runtime_abi(&lib, path)?;
        Ok(Self {
            stasis_gfx_load_sprite: lib.symbol_address("stasis_gfx_load_sprite")?,
            stasis_gfx_create_sprite_rgba: lib.symbol_address("stasis_gfx_create_sprite_rgba").ok(),
            stasis_gfx_published_generation: lib
                .symbol_address("stasis_gfx_published_generation")
                .ok(),
            stasis_gfx_set_next_sprite_atlas_policy_v3: lib
                .symbol_address("stasis_gfx_set_next_sprite_atlas_policy_v3")
                .ok(),
            stasis_asset_request_sprite_with_policy_v3: lib
                .symbol_address("stasis_asset_request_sprite_with_policy_v3")
                .ok(),
            stasis_asset_request_sprite: lib.symbol_address("stasis_asset_request_sprite").ok(),
            stasis_asset_request_audio: lib.symbol_address("stasis_asset_request_audio").ok(),
            stasis_asset_task_poll: lib.symbol_address("stasis_asset_task_poll").ok(),
            stasis_asset_task_take_handle: lib.symbol_address("stasis_asset_task_take_handle").ok(),
            stasis_asset_task_cancel: lib.symbol_address("stasis_asset_task_cancel").ok(),
            stasis_gfx_release_sprite: lib.symbol_address("stasis_gfx_release_sprite")?,
            stasis_gfx_release_font: lib.symbol_address("stasis_gfx_release_font")?,
            stasis_font_status: lib.symbol_address("stasis_font_status").ok(),
            stasis_gfx_dump_bmp: lib.symbol_address("stasis_gfx_dump_bmp")?,
            // PNG capture was added after the original asset ABI. Keep older runtimes usable for
            // all pre-existing calls and report PNG as unsupported.
            stasis_gfx_dump_png: lib.symbol_address("stasis_gfx_dump_png").ok(),
            stasis_host_schedule_screenshot: lib
                .symbol_address("stasis_host_schedule_screenshot")
                .ok(),
            stasis_host_focus_game_window: lib.symbol_address("stasis_host_focus_game_window").ok(),
            stasis_gfx_poll_reload: lib.symbol_address("stasis_gfx_poll_reload")?,
            stasis_load_font: lib.symbol_address("stasis_load_font")?,
            stasis_measure_text: lib.symbol_address("stasis_measure_text")?,
            stasis_gfx_cache_text: lib.symbol_address("stasis_gfx_cache_text")?,
            // Replaceable runs are additive to graphics ABI 3. Older runtimes remain usable for
            // immutable TextRuns and report replacement as unsupported.
            stasis_gfx_replace_text: lib.symbol_address("stasis_gfx_replace_text").ok(),
            stasis_gfx_measure_text_cached: lib.symbol_address("stasis_gfx_measure_text_cached")?,
            stasis_gfx_measure_text_cached_height: lib
                .symbol_address("stasis_gfx_measure_text_cached_height")?,
            stasis_clipboard_load_ascii: lib.symbol_address("stasis_clipboard_load_ascii").ok(),
            stasis_clipboard_save_ascii: lib.symbol_address("stasis_clipboard_save_ascii").ok(),
            stasis_open_external_url: lib.symbol_address("stasis_open_external_url").ok(),
            stasis_audio_init: lib.symbol_address("stasis_audio_init").ok(),
            stasis_audio_shutdown: lib.symbol_address("stasis_audio_shutdown").ok(),
            stasis_audio_is_available: lib.symbol_address("stasis_audio_is_available").ok(),
            stasis_audio_get_sample_rate: lib.symbol_address("stasis_audio_get_sample_rate").ok(),
            stasis_audio_get_channels: lib.symbol_address("stasis_audio_get_channels").ok(),
            stasis_audio_get_queued_frames: lib
                .symbol_address("stasis_audio_get_queued_frames")
                .ok(),
            stasis_audio_get_underruns: lib.symbol_address("stasis_audio_get_underruns").ok(),
            stasis_audio_push_f32_interleaved: lib
                .symbol_address("stasis_audio_push_f32_interleaved")
                .ok(),
            stasis_audio_load_wav: lib.symbol_address("stasis_audio_load_wav").ok(),
            stasis_audio_release: lib.symbol_address("stasis_audio_release").ok(),
            stasis_audio_play: lib.symbol_address("stasis_audio_play").ok(),
            stasis_audio_stop: lib.symbol_address("stasis_audio_stop").ok(),
            stasis_audio_voice_is_playing: lib.symbol_address("stasis_audio_voice_is_playing").ok(),
            stasis_audio_voice_set_paused: lib.symbol_address("stasis_audio_voice_set_paused").ok(),
            stasis_audio_voice_set_volume_pan: lib
                .symbol_address("stasis_audio_voice_set_volume_pan")
                .ok(),
            stasis_audio_load_music: lib.symbol_address("stasis_audio_load_music").ok(),
            stasis_audio_load_effect: lib.symbol_address("stasis_audio_load_effect").ok(),
            stasis_audio_play_music: lib.symbol_address("stasis_audio_play_music").ok(),
            stasis_audio_stop_music: lib.symbol_address("stasis_audio_stop_music").ok(),
            stasis_audio_pause_music: lib.symbol_address("stasis_audio_pause_music").ok(),
            stasis_audio_set_music_volume: lib.symbol_address("stasis_audio_set_music_volume").ok(),
            stasis_audio_play_effect: lib.symbol_address("stasis_audio_play_effect").ok(),
            #[cfg(windows)]
            stasis_storage_load_ascii: lib.symbol_address("stasis_storage_load_ascii").ok(),
            #[cfg(windows)]
            stasis_storage_load_i32: lib.symbol_address("stasis_storage_load_i32").ok(),
            #[cfg(windows)]
            stasis_storage_save_ascii: lib.symbol_address("stasis_storage_save_ascii").ok(),
            #[cfg(windows)]
            stasis_storage_save_i32: lib.symbol_address("stasis_storage_save_i32").ok(),
            _lib: lib,
        })
    }
}

pub fn schedule_runtime_screenshot(path: &Path) -> Result<(), String> {
    let api = stasis_graphics_assets_api()?;
    let address = api.stasis_host_schedule_screenshot.ok_or_else(|| {
        "the loaded graphics runtime does not support dynamic screenshots".to_string()
    })?;
    let path = CString::new(path.to_string_lossy().as_bytes())
        .map_err(|_| "screenshot path contains an interior NUL byte".to_string())?;
    #[cfg(windows)]
    let callback: extern "system" fn(*const c_char) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(*const c_char) -> i32 = unsafe { std::mem::transmute(address) };
    if callback(path.as_ptr()) == 0 {
        return Err("graphics runtime rejected the screenshot path".to_string());
    }
    Ok(())
}

/// Requests focus for the existing desktop game window on the caller's thread.
///
/// A successful return means SDL accepted the raise request. The bool only reports whether SDL's
/// input-focus flag was set immediately afterward; window managers may grant focus asynchronously.
pub fn focus_runtime_game_window() -> Result<bool, String> {
    let api = stasis_graphics_assets_api()?;
    let address = api.stasis_host_focus_game_window.ok_or_else(|| {
        "the loaded graphics runtime does not support game-window focus requests".to_string()
    })?;
    #[cfg(windows)]
    let callback: extern "system" fn() -> i32 = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn() -> i32 = unsafe { std::mem::transmute(address) };
    match callback() {
        1 => Ok(false),
        2 => Ok(true),
        _ => Err("graphics runtime rejected the game-window focus request".to_string()),
    }
}

fn stasis_graphics_assets_api() -> Result<&'static StasisGraphicsAssetsApi, String> {
    static API: OnceLock<Result<StasisGraphicsAssetsApi, String>> = OnceLock::new();
    match API.get_or_init(StasisGraphicsAssetsApi::load_default) {
        Ok(api) => Ok(api),
        Err(error) => Err(error.clone()),
    }
}

pub fn runtime_library_candidate_paths() -> Vec<PathBuf> {
    let configured = [
        std::env::var_os("STASIS_RUNTIME_LIBRARY_PATH"),
        // Preserve the original variable as a compatibility alias for existing Windows workflows.
        std::env::var_os("STASIS_RUNTIME_DLL_PATH"),
    ]
    .into_iter()
    .flatten()
    .map(PathBuf::from)
    .collect::<Vec<_>>();
    let executable_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf));
    runtime_library_candidate_paths_for(executable_dir.as_deref(), &configured)
}

fn runtime_library_candidate_paths_for(
    executable_dir: Option<&Path>,
    configured: &[PathBuf],
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(exe_dir) = executable_dir {
        // A release bundle is one unit. Never let an environment override replace its sibling
        // runtime with a different build.
        for file_name in runtime_library_file_names() {
            out.push(exe_dir.join(file_name));
        }
        out.extend(configured.iter().cloned());

        // Dev-friendly default: locate the runtime built under the repo tree by
        // walking a few parents from the executable location.
        for ancestor in exe_dir.ancestors().take(6) {
            for file_name in runtime_library_file_names() {
                for configuration in [None, Some("Release"), Some("Debug")] {
                    let mut candidate = ancestor.join("runtime").join("build").join("bin");
                    if let Some(configuration) = configuration {
                        candidate.push(configuration);
                    }
                    candidate.push(file_name);
                    out.push(candidate);
                }
            }
        }
    } else {
        // If there is no executable directory, the configured path is the only explicit fallback.
        out.extend(configured.iter().cloned());
    }

    // Allow loading from the current working directory too (handy for ad-hoc runs).
    for file_name in runtime_library_file_names() {
        out.push(PathBuf::from(file_name));
    }

    // Dev-friendly fallback: if the runtime exists under this repo checkout, include it.
    // This helps when `CARGO_TARGET_DIR` points outside the workspace (so `current_exe()` ancestry
    // won't include the repo root).
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    for file_name in runtime_library_file_names() {
        for configuration in [None, Some("Release"), Some("Debug")] {
            let mut candidate = repo_root.join("runtime").join("build").join("bin");
            if let Some(configuration) = configuration {
                candidate.push(configuration);
            }
            candidate.push(file_name);
            if candidate.exists() {
                out.push(candidate);
            }
        }
    }
    out
}

#[cfg(windows)]
fn runtime_library_file_names() -> &'static [&'static str] {
    &["stasis_graphics.dll"]
}

#[cfg(target_os = "macos")]
fn runtime_library_file_names() -> &'static [&'static str] {
    &["libstasis_graphics.dylib", "stasis_graphics.dylib"]
}

#[cfg(all(unix, not(target_os = "macos")))]
fn runtime_library_file_names() -> &'static [&'static str] {
    &["libstasis_graphics.so", "stasis_graphics.so"]
}

pub fn clear_jit_string_literal_table() {
    let table = jit_string_literal_table();
    let mut guard = table
        .lock()
        .expect("jit string literal table mutex poisoned");
    #[cfg(windows)]
    if !aot_probe_session::current_thread_owns_session() {
        return;
    }
    guard.clear();
}

pub fn begin_jit_string_literal_staging() -> Result<(), String> {
    JIT_STRING_LITERAL_STAGE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_some() {
            return Err("JIT string literal staging is already active on this thread".to_string());
        }
        *slot = Some(JitStringLiteralStage::default());
        Ok(())
    })
}

pub fn finish_jit_string_literal_staging() -> Result<HashMap<i32, String>, String> {
    JIT_STRING_LITERAL_STAGE.with(|slot| {
        let stage = slot
            .borrow_mut()
            .take()
            .ok_or_else(|| "JIT string literal staging is not active".to_string())?;
        if let Some(error) = stage.collision {
            Err(error)
        } else {
            Ok(stage.literals)
        }
    })
}

pub fn replace_jit_string_literal_table(literals: &HashMap<i32, String>) {
    let table = jit_string_literal_table();
    let mut guard = table
        .lock()
        .expect("jit string literal table mutex poisoned");
    #[cfg(windows)]
    if !aot_probe_session::current_thread_owns_session() {
        return;
    }
    guard.clear();
    guard.extend(literals.iter().map(|(id, value)| (*id, value.clone())));
}

pub fn upsert_jit_string_literal(id: i32, value: &str) {
    let staged = JIT_STRING_LITERAL_STAGE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(stage) = slot.as_mut() else {
            return false;
        };
        if let Some(previous) = stage.literals.get(&id) {
            if previous != value && stage.collision.is_none() {
                stage.collision = Some(format!(
                    "JIT string literal hash collision for id {id}: '{previous}' vs '{value}'"
                ));
            }
        } else {
            stage.literals.insert(id, value.to_string());
        }
        true
    });
    if staged {
        return;
    }
    let table = jit_string_literal_table();
    let mut guard = table
        .lock()
        .expect("jit string literal table mutex poisoned");
    #[cfg(windows)]
    if !aot_probe_session::current_thread_owns_session() {
        return;
    }
    guard.insert(id, value.to_string());
}

/// Stops the process, with a message, on an x86-64 CPU that lacks SSE4.1.
///
/// Ahead-of-time compiled Stasis code for x86-64 uses SSE4.1 instructions
/// (`AOT_X86_64_FEATURES` in the compiler). Every such program registers its
/// state or its string literals with this runtime before it runs guest code,
/// so the first registration is where an unsupported CPU is reported, instead
/// of the program dying later on an illegal instruction.
fn require_aot_cpu_features() {
    #[cfg(target_arch = "x86_64")]
    {
        static CHECKED: std::sync::Once = std::sync::Once::new();
        CHECKED.call_once(|| {
            if !std::arch::is_x86_feature_detected!("sse4.1") {
                eprintln!(
                    "This program needs a CPU with SSE4.1 (Intel from 2008, AMD from 2011). This CPU does not have it."
                );
                std::process::exit(70);
            }
        });
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_clear_string_literal_table() {
    require_aot_cpu_features();
    clear_jit_string_literal_table();
}

#[no_mangle]
pub extern "C" fn stasis_jit_upsert_string_literal(id: i32, value: *const c_char) {
    if value.is_null() {
        return;
    }
    #[cfg(windows)]
    let text = unsafe { std::ffi::CStr::from_ptr(value) };
    #[cfg(not(windows))]
    let text = unsafe { std::ffi::CStr::from_ptr(value) };
    if let Ok(text) = text.to_str() {
        upsert_jit_string_literal(id, text);
    }
}

pub fn jit_string_literal_value(id: i32) -> Option<String> {
    let table = jit_string_literal_table();
    let guard = table
        .lock()
        .expect("jit string literal table mutex poisoned");
    guard.get(&id).cloned()
}

// ============================================================
// Registered global memory (in-process engine)
// ============================================================

type ArrayKey = (i32, i32); // (collection_hash, field_hash)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JitStorageKind {
    I32,
    F32,
    F64,
    U8,
    U16,
}

#[repr(C)]
pub struct JitStorageSlot {
    data: usize,
    len: usize,
}

impl JitStorageSlot {
    pub const DATA_OFFSET: i32 = 0;
    pub const LEN_OFFSET: i32 = std::mem::size_of::<usize>() as i32;
}

// Slot fields are only rebound while no guest execution window is active. Generated code reads
// them directly, so the registry mutex is deliberately absent from the load/store hot path.
unsafe impl Send for JitStorageSlot {}
unsafe impl Sync for JitStorageSlot {}

type StorageKey = (JitStorageKind, i32, i32);

fn direct_storage_slots() -> &'static Mutex<HashMap<StorageKey, Box<JitStorageSlot>>> {
    static TABLE: OnceLock<Mutex<HashMap<StorageKey, Box<JitStorageSlot>>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn direct_array_required_lengths() -> &'static Mutex<HashMap<StorageKey, usize>> {
    static TABLE: OnceLock<Mutex<HashMap<StorageKey, usize>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn accepts_direct_array_rebind(key: StorageKey, len: usize) -> bool {
    direct_array_required_lengths()
        .lock()
        .expect("direct array required-length table mutex poisoned")
        .get(&key)
        .is_none_or(|required| len >= *required)
}

fn guest_execution_count() -> &'static AtomicUsize {
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    &COUNT
}

pub struct JitExecutionGuard;

impl JitExecutionGuard {
    pub fn enter() -> Self {
        guest_execution_count().fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for JitExecutionGuard {
    fn drop(&mut self) {
        guest_execution_count().fetch_sub(1, Ordering::AcqRel);
    }
}

fn ensure_rebind_allowed() -> Result<(), String> {
    #[cfg(windows)]
    if !aot_probe_session::current_thread_owns_session() {
        return Err("the active AOT probe session owns the runtime storage registry".to_string());
    }
    (guest_execution_count().load(Ordering::Acquire) == 0)
        .then_some(())
        .ok_or_else(|| {
            "storage rebinding is only allowed between guest execution windows".to_string()
        })
}

fn acquire_rebind_guard() -> Result<MutexGuard<'static, ()>, String> {
    ensure_rebind_allowed()?;
    let guard = jit_dispatch_lock()
        .lock()
        .expect("jit dispatch lock mutex poisoned");
    ensure_rebind_allowed()?;
    Ok(guard)
}

fn update_direct_storage_slot(key: StorageKey, data: usize, len: usize) {
    if let Some(slot) = direct_storage_slots()
        .lock()
        .expect("direct storage slot table mutex poisoned")
        .get_mut(&key)
    {
        slot.data = data;
        slot.len = len;
    }
}

pub fn direct_scalar_storage_slot_address(
    kind: JitStorageKind,
    path_hash: i32,
) -> Result<usize, String> {
    direct_storage_slot_address(kind, path_hash, 0)
}

pub fn direct_array_storage_slot_address(
    kind: JitStorageKind,
    collection_hash: i32,
    field_hash: i32,
) -> Result<usize, String> {
    direct_storage_slot_address(kind, collection_hash, field_hash)
}

#[doc(hidden)]
pub fn direct_array_storage_slot_len_for_test(
    kind: JitStorageKind,
    collection_hash: i32,
    field_hash: i32,
) -> Option<usize> {
    direct_storage_slots()
        .lock()
        .expect("direct storage slot table mutex poisoned")
        .get(&(kind, collection_hash, field_hash))
        .map(|slot| slot.len)
}

fn direct_storage_slot_address(
    kind: JitStorageKind,
    collection_hash: i32,
    field_hash: i32,
) -> Result<usize, String> {
    let key = (kind, collection_hash, field_hash);
    let current = registered_storage(kind, collection_hash, field_hash);
    let (data, actual_len) = current.unwrap_or((0, 0));
    let mut slots = direct_storage_slots()
        .lock()
        .expect("direct storage slot table mutex poisoned");
    let slot = slots.entry(key).or_insert_with(|| {
        Box::new(JitStorageSlot {
            data,
            len: actual_len,
        })
    });
    Ok(slot.as_ref() as *const JitStorageSlot as usize)
}

/// One field of a state block (docs/state_blocks.md), registered where per-field
/// storage would be: scalars by path hash, lanes and arrays by
/// `(collection_hash, field_hash)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StateBlockField {
    pub kind: JitStorageKind,
    pub collection_hash: i32,
    pub field_hash: i32,
    /// Byte offset of the field's first value in the block.
    pub offset: usize,
    /// `None` for a scalar; `Some(n)` for an array or lane of `n` values.
    pub len: Option<usize>,
}

/// A block is identified by its instance path hash and layout digest, so a layout
/// change gets a new block while code compiled for the old layout keeps its own.
pub type StateBlockKey = (i32, u64);

struct StateBlock {
    words: Box<[u64]>,
    fields: Vec<StateBlockField>,
    initialized: bool,
}

fn state_blocks() -> &'static Mutex<HashMap<StateBlockKey, StateBlock>> {
    static TABLE: OnceLock<Mutex<HashMap<StateBlockKey, StateBlock>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Array keys whose storage is a state block lane. They never grow in place: a
/// capacity change is a layout change and gets a new block.
fn block_lane_keys() -> &'static Mutex<HashSet<(JitStorageKind, i32, i32)>> {
    static TABLE: OnceLock<Mutex<HashSet<(JitStorageKind, i32, i32)>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashSet::new()))
}

/// A `(collection, field)` key names one lane, whatever its element kind.
fn is_block_lane(key: ArrayKey) -> bool {
    block_lane_keys()
        .lock()
        .expect("block lane key table mutex poisoned")
        .iter()
        .any(|(_, collection, field)| (*collection, *field) == key)
}

/// Reserves a zeroed block of `bytes` and returns its base address. Safe while
/// guest code runs: nothing is registered until `activate_state_block`. The same
/// key always returns the same address.
pub fn reserve_state_block(key: StateBlockKey, bytes: usize) -> usize {
    let words = bytes.div_ceil(8).max(1);
    let mut blocks = state_blocks()
        .lock()
        .expect("state block table mutex poisoned");
    let block = blocks.entry(key).or_insert_with(|| StateBlock {
        words: vec![0u64; words].into_boxed_slice(),
        fields: Vec::new(),
        initialized: false,
    });
    block.words.as_ptr() as usize
}

/// Makes a reserved block the storage of its fields. The first activation copies
/// `initial` (the fields' defaults) into it; later activations keep its values.
pub fn activate_state_block(
    key: StateBlockKey,
    initial: &[u8],
    fields: &[StateBlockField],
) -> Result<usize, String> {
    let _rebind = acquire_rebind_guard()?;
    let (fresh, base, block_bytes) = {
        let blocks = state_blocks()
            .lock()
            .expect("state block table mutex poisoned");
        let block = blocks
            .get(&key)
            .ok_or_else(|| format!("state block {key:?} was not reserved"))?;
        (
            !block.initialized,
            block.words.as_ptr() as usize,
            block.words.len() * 8,
        )
    };
    if initial.len() > block_bytes {
        return Err(format!("state block {key:?} is smaller than its defaults"));
    }
    // A block that is not the current storage of its fields takes over each
    // field's current values (from an older block or per-field storage), keeping
    // the overlapping prefix as in-place growth did. Lanes are row-major, so a
    // prefix is whole rows. That covers a new block and one being used again
    // after another layout was active in between.
    let takes_over = fresh || !state_block_is_registered(base, fields);
    let mut bytes = initial.to_vec();
    bytes.resize(block_bytes, 0);
    if takes_over {
        for field in fields {
            let width = state_block_field_width(field.kind);
            let Ok((address, len)) =
                registered_storage(field.kind, field.collection_hash, field.field_hash)
            else {
                continue;
            };
            if address == 0 {
                continue;
            }
            let count = len.min(field.len.unwrap_or(1));
            let end = field.offset + count * width;
            if end > bytes.len() {
                continue;
            }
            // Safety: registered storage stays valid until the registry is cleared,
            // and holds at least `len` values of this field's width.
            let previous =
                unsafe { std::slice::from_raw_parts(address as *const u8, count * width) };
            bytes[field.offset..end].copy_from_slice(previous);
        }
    }
    let base = {
        let mut blocks = state_blocks()
            .lock()
            .expect("state block table mutex poisoned");
        let block = blocks
            .get_mut(&key)
            .ok_or_else(|| format!("state block {key:?} was not reserved"))?;
        if fresh {
            for field in fields.iter().filter(|field| field.len.is_none()) {
                let value = match field.kind {
                    JitStorageKind::I32 => jit_i32_global_table()
                        .lock()
                        .expect("jit i32 global table mutex poisoned")
                        .remove(&field.collection_hash)
                        .map(|value| value.to_le_bytes().to_vec()),
                    JitStorageKind::F32 => jit_f32_global_table()
                        .lock()
                        .expect("jit f32 global table mutex poisoned")
                        .remove(&field.collection_hash)
                        .map(|value| value.to_le_bytes().to_vec()),
                    JitStorageKind::F64 => jit_f64_global_table()
                        .lock()
                        .expect("jit f64 global table mutex poisoned")
                        .remove(&field.collection_hash)
                        .map(|value| value.to_le_bytes().to_vec()),
                    JitStorageKind::U8 | JitStorageKind::U16 => None,
                };
                if let Some(value) = value {
                    let end = field.offset + value.len();
                    if end <= bytes.len() {
                        bytes[field.offset..end].copy_from_slice(&value);
                    }
                }
            }
        }
        if takes_over {
            for (word, chunk) in block.words.iter_mut().zip(bytes.chunks(8)) {
                let mut buffer = [0u8; 8];
                buffer[..chunk.len()].copy_from_slice(chunk);
                *word = u64::from_le_bytes(buffer);
            }
            block.initialized = true;
        }
        block.fields = fields.to_vec();
        block.words.as_ptr() as usize
    };
    for field in fields {
        let width = state_block_field_width(field.kind);
        let end = field.offset + width * field.len.unwrap_or(1);
        if end > block_bytes {
            return Err(format!(
                "state block field {field:?} lies outside its block"
            ));
        }
    }
    register_state_block_fields(base, fields);
    Ok(base)
}

fn state_block_field_width(kind: JitStorageKind) -> usize {
    match kind {
        JitStorageKind::U8 => 1,
        JitStorageKind::U16 => 2,
        JitStorageKind::I32 | JitStorageKind::F32 => 4,
        JitStorageKind::F64 => 8,
    }
}

fn register_state_block_fields(base: usize, fields: &[StateBlockField]) {
    let mut lanes = block_lane_keys()
        .lock()
        .expect("block lane key table mutex poisoned");
    for field in fields {
        let address = base + field.offset;
        let key = (field.collection_hash, field.field_hash);
        match (field.kind, field.len) {
            (JitStorageKind::I32, None) => {
                registered_i32_ptrs()
                    .lock()
                    .expect("registered i32 ptr table mutex poisoned")
                    .insert(field.collection_hash, address);
            }
            (JitStorageKind::F32, None) => {
                registered_f32_ptrs()
                    .lock()
                    .expect("registered f32 ptr table mutex poisoned")
                    .insert(field.collection_hash, address);
            }
            (JitStorageKind::F64, None) => {
                registered_f64_ptrs()
                    .lock()
                    .expect("registered f64 ptr table mutex poisoned")
                    .insert(field.collection_hash, address);
            }
            (kind, len) => {
                // u8 and u16 scalars are one-element arrays.
                let len = len.unwrap_or(1);
                let table = match kind {
                    JitStorageKind::I32 => registered_i32_arrays(),
                    JitStorageKind::F32 => registered_f32_arrays(),
                    JitStorageKind::F64 => registered_f64_arrays(),
                    JitStorageKind::U8 => registered_u8_arrays(),
                    JitStorageKind::U16 => registered_u16_arrays(),
                };
                table
                    .lock()
                    .expect("registered array table mutex poisoned")
                    .insert(key, (address, len));
                lanes.insert((kind, key.0, key.1));
            }
        }
        let slot_key = (field.kind, field.collection_hash, field.field_hash);
        let len = field.len.unwrap_or(1);
        update_direct_storage_slot(slot_key, address, len);
    }
}

/// Checks that every field of an active block is the storage its registry entry
/// and slot name. Per-field provisioning must not have replaced any of them.
pub fn verify_state_block(key: StateBlockKey) -> Result<(), String> {
    let (base, fields) = {
        let blocks = state_blocks()
            .lock()
            .expect("state block table mutex poisoned");
        let block = blocks
            .get(&key)
            .ok_or_else(|| format!("state block {key:?} does not exist"))?;
        (block.words.as_ptr() as usize, block.fields.clone())
    };
    for field in fields {
        let expected = (base + field.offset, field.len.unwrap_or(1));
        let actual = registered_storage(field.kind, field.collection_hash, field.field_hash)?;
        let slot = direct_storage_slots()
            .lock()
            .expect("direct storage slot table mutex poisoned")
            .get(&(field.kind, field.collection_hash, field.field_hash))
            .map(|slot| (slot.data, slot.len));
        if actual.0 != expected.0 || slot.is_some_and(|slot| slot.0 != expected.0) {
            return Err(format!(
                "state block {key:?} field {field:?} is not its registered storage"
            ));
        }
    }
    Ok(())
}

/// Whether the block at `base` is the storage every one of `fields` is registered
/// at. After a layout change the older block stays allocated for code compiled
/// against it, but only the newer one is registered.
fn state_block_is_registered(base: usize, fields: &[StateBlockField]) -> bool {
    !fields.is_empty()
        && fields.iter().all(|field| {
            registered_storage(field.kind, field.collection_hash, field.field_hash)
                .is_ok_and(|(address, _)| address == base + field.offset)
        })
}

/// One block in a runtime snapshot.
#[derive(Debug, Clone)]
struct StateBlockSnapshot {
    words: Box<[u64]>,
    fields: Vec<StateBlockField>,
    /// The block was its fields' registered storage when the snapshot was taken.
    registered: bool,
}

fn snapshot_state_blocks() -> HashMap<StateBlockKey, StateBlockSnapshot> {
    let blocks = state_blocks()
        .lock()
        .expect("state block table mutex poisoned")
        .iter()
        .filter(|(_, block)| block.initialized)
        .map(|(key, block)| {
            (
                *key,
                block.words.as_ptr() as usize,
                block.words.clone(),
                block.fields.clone(),
            )
        })
        .collect::<Vec<_>>();
    blocks
        .into_iter()
        .map(|(key, base, words, fields)| {
            let registered = state_block_is_registered(base, &fields);
            (
                key,
                StateBlockSnapshot {
                    words,
                    fields,
                    registered,
                },
            )
        })
        .collect()
}

/// Copies snapshot values back into the same blocks and registers the fields of
/// the blocks that were registered when the snapshot was taken. Blocks keep their
/// addresses, so compiled code that uses them as constants stays valid: the code
/// live after a restore is the code whose blocks the snapshot had registered. A
/// block first activated after the snapshot goes back to not activated.
fn restore_state_blocks(snapshot: &HashMap<StateBlockKey, StateBlockSnapshot>) {
    let mut registered = Vec::new();
    {
        let mut blocks = state_blocks()
            .lock()
            .expect("state block table mutex poisoned");
        for (key, block) in blocks.iter_mut() {
            let Some(saved) = snapshot.get(key) else {
                block.initialized = false;
                continue;
            };
            if block.words.len() == saved.words.len() {
                block.words.copy_from_slice(&saved.words);
            }
            block.fields = saved.fields.clone();
            block.initialized = true;
            if saved.registered {
                registered.push((block.words.as_ptr() as usize, saved.fields.clone()));
            }
        }
    }
    for (base, fields) in registered {
        register_state_block_fields(base, &fields);
    }
}

fn view_descriptors() -> &'static Mutex<HashMap<Vec<u64>, Box<[u64]>>> {
    static TABLE: OnceLock<Mutex<HashMap<Vec<u64>, Box<[u64]>>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Words a view descriptor keeps before its first field entry: kind, length and
/// the instance's path hash (see docs/view_slot_tables.md).
pub const VIEW_DESCRIPTOR_HEADER_WORDS: usize = 3;

/// Interns an immutable struct-view descriptor and returns the address of its
/// first field entry. Identical words always return the same address, so code
/// compiled for an unchanged layout keeps a valid descriptor; the table is only
/// cleared together with the storage slots its entries point to.
pub fn intern_view_descriptor(words: &[u64]) -> Result<usize, String> {
    if words.len() < VIEW_DESCRIPTOR_HEADER_WORDS {
        return Err("view descriptor is missing its header".to_string());
    }
    let mut table = view_descriptors()
        .lock()
        .expect("view descriptor table mutex poisoned");
    let stored = table
        .entry(words.to_vec())
        .or_insert_with(|| words.to_vec().into_boxed_slice());
    Ok(stored.as_ptr() as usize + VIEW_DESCRIPTOR_HEADER_WORDS * std::mem::size_of::<u64>())
}

/// Provision direct scalar storage, using `default_bits` only when this runtime
/// first creates its owned backing. The bit pattern is interpreted according
/// to `kind`; existing owned, fallback, and externally registered values are
/// preserved.
pub fn provision_direct_scalar_storage_with_default(
    kind: JitStorageKind,
    path_hash: i32,
    default_bits: Option<u64>,
) -> Result<(), String> {
    let _rebind = acquire_rebind_guard()?;
    match kind {
        JitStorageKind::I32 => ensure_owned_i32_scalar_with_initial(
            path_hash,
            default_bits
                .map(|bits| bits as u32 as i32)
                .unwrap_or_default(),
        )?,
        JitStorageKind::F32 => ensure_owned_f32_scalar_with_initial(
            path_hash,
            default_bits
                .map(|bits| f32::from_bits(bits as u32))
                .unwrap_or_default(),
        )?,
        JitStorageKind::F64 => ensure_owned_f64_scalar_with_initial(
            path_hash,
            default_bits.map(f64::from_bits).unwrap_or_default(),
        )?,
        JitStorageKind::U8 => ensure_jit_u8_array_capacity_unlocked_with_initial(
            path_hash,
            0,
            1,
            default_bits.map(|bits| bits as u8).unwrap_or_default(),
        )?,
        JitStorageKind::U16 => ensure_jit_u16_array_capacity_unlocked_with_initial(
            path_hash,
            0,
            1,
            default_bits.map(|bits| bits as u16).unwrap_or_default(),
        )?,
    }
    let (data, len) = registered_storage(kind, path_hash, 0)?;
    update_direct_storage_slot((kind, path_hash, 0), data, len);
    Ok(())
}

pub fn provision_direct_array_storage(
    kind: JitStorageKind,
    collection_hash: i32,
    field_hash: i32,
    len: usize,
) -> Result<(), String> {
    provision_direct_array_storage_with_default(kind, collection_hash, field_hash, len, None)
}

/// Provision a direct array lane, using `default_bits` only for its new
/// backing or the range added by growth. Existing values and external backing
/// remain untouched.
pub fn provision_direct_array_storage_with_default(
    kind: JitStorageKind,
    collection_hash: i32,
    field_hash: i32,
    len: usize,
    default_bits: Option<u64>,
) -> Result<(), String> {
    let _rebind = acquire_rebind_guard()?;
    let key = (kind, collection_hash, field_hash);
    match kind {
        JitStorageKind::I32 => ensure_jit_i32_array_capacity_unlocked_with_initial(
            collection_hash,
            field_hash,
            len,
            default_bits
                .map(|bits| bits as u32 as i32)
                .unwrap_or_default(),
        )?,
        JitStorageKind::F32 => ensure_jit_f32_array_capacity_unlocked_with_initial(
            collection_hash,
            field_hash,
            len,
            default_bits
                .map(|bits| f32::from_bits(bits as u32))
                .unwrap_or_default(),
        )?,
        JitStorageKind::F64 => ensure_jit_f64_array_capacity_unlocked_with_initial(
            collection_hash,
            field_hash,
            len,
            default_bits.map(f64::from_bits).unwrap_or_default(),
        )?,
        JitStorageKind::U8 => ensure_jit_u8_array_capacity_unlocked_with_initial(
            collection_hash,
            field_hash,
            len,
            default_bits.map(|bits| bits as u8).unwrap_or_default(),
        )?,
        JitStorageKind::U16 => ensure_jit_u16_array_capacity_unlocked_with_initial(
            collection_hash,
            field_hash,
            len,
            default_bits.map(|bits| bits as u16).unwrap_or_default(),
        )?,
    }
    let (data, actual_len) = registered_storage(kind, collection_hash, field_hash)?;
    direct_array_required_lengths()
        .lock()
        .expect("direct array required-length table mutex poisoned")
        .insert(key, len);
    update_direct_storage_slot(key, data, actual_len);
    Ok(())
}

fn registered_i32_ptrs() -> &'static Mutex<HashMap<i32, usize>> {
    static TABLE: OnceLock<Mutex<HashMap<i32, usize>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn registered_f32_ptrs() -> &'static Mutex<HashMap<i32, usize>> {
    static TABLE: OnceLock<Mutex<HashMap<i32, usize>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn registered_f64_ptrs() -> &'static Mutex<HashMap<i32, usize>> {
    static TABLE: OnceLock<Mutex<HashMap<i32, usize>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn registered_i32_arrays() -> &'static Mutex<HashMap<ArrayKey, (usize, usize)>> {
    static TABLE: OnceLock<Mutex<HashMap<ArrayKey, (usize, usize)>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn registered_f32_arrays() -> &'static Mutex<HashMap<ArrayKey, (usize, usize)>> {
    static TABLE: OnceLock<Mutex<HashMap<ArrayKey, (usize, usize)>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn registered_f64_arrays() -> &'static Mutex<HashMap<ArrayKey, (usize, usize)>> {
    static TABLE: OnceLock<Mutex<HashMap<ArrayKey, (usize, usize)>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn registered_u8_arrays() -> &'static Mutex<HashMap<ArrayKey, (usize, usize)>> {
    static TABLE: OnceLock<Mutex<HashMap<ArrayKey, (usize, usize)>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn registered_u16_arrays() -> &'static Mutex<HashMap<ArrayKey, (usize, usize)>> {
    static TABLE: OnceLock<Mutex<HashMap<ArrayKey, (usize, usize)>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn owned_f32_arrays() -> &'static Mutex<HashMap<ArrayKey, Vec<f32>>> {
    static TABLE: OnceLock<Mutex<HashMap<ArrayKey, Vec<f32>>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn owned_i32_arrays() -> &'static Mutex<HashMap<ArrayKey, Vec<i32>>> {
    static TABLE: OnceLock<Mutex<HashMap<ArrayKey, Vec<i32>>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn owned_u8_arrays() -> &'static Mutex<HashMap<ArrayKey, Vec<u8>>> {
    static TABLE: OnceLock<Mutex<HashMap<ArrayKey, Vec<u8>>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn owned_u16_arrays() -> &'static Mutex<HashMap<ArrayKey, Vec<u16>>> {
    static TABLE: OnceLock<Mutex<HashMap<ArrayKey, Vec<u16>>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn owned_f64_arrays() -> &'static Mutex<HashMap<ArrayKey, Vec<f64>>> {
    static TABLE: OnceLock<Mutex<HashMap<ArrayKey, Vec<f64>>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn owned_i32_scalars() -> &'static Mutex<HashMap<i32, Box<i32>>> {
    static TABLE: OnceLock<Mutex<HashMap<i32, Box<i32>>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn owned_f32_scalars() -> &'static Mutex<HashMap<i32, Box<f32>>> {
    static TABLE: OnceLock<Mutex<HashMap<i32, Box<f32>>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn owned_f64_scalars() -> &'static Mutex<HashMap<i32, Box<f64>>> {
    static TABLE: OnceLock<Mutex<HashMap<i32, Box<f64>>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn ensure_owned_scalar<T: Copy>(
    path_hash: i32,
    initial: T,
    owned: &Mutex<HashMap<i32, Box<T>>>,
    registered: &Mutex<HashMap<i32, usize>>,
    fallback: &Mutex<HashMap<i32, T>>,
) -> Result<(), String> {
    if registered
        .lock()
        .expect("registered scalar table mutex poisoned")
        .contains_key(&path_hash)
    {
        return Ok(());
    }
    ensure_rebind_allowed()?;
    let initial = fallback
        .lock()
        .expect("fallback scalar table mutex poisoned")
        .remove(&path_hash)
        .unwrap_or(initial);
    let mut owned = owned.lock().expect("owned scalar table mutex poisoned");
    let value = owned.entry(path_hash).or_insert_with(|| Box::new(initial));
    let address = value.as_mut() as *mut T as usize;
    registered
        .lock()
        .expect("registered scalar table mutex poisoned")
        .insert(path_hash, address);
    Ok(())
}

fn ensure_owned_i32_scalar_with_initial(path_hash: i32, initial: i32) -> Result<(), String> {
    ensure_owned_scalar(
        path_hash,
        initial,
        owned_i32_scalars(),
        registered_i32_ptrs(),
        jit_i32_global_table(),
    )
}

fn ensure_owned_f32_scalar_with_initial(path_hash: i32, initial: f32) -> Result<(), String> {
    ensure_owned_scalar(
        path_hash,
        initial,
        owned_f32_scalars(),
        registered_f32_ptrs(),
        jit_f32_global_table(),
    )
}

fn ensure_owned_f64_scalar_with_initial(path_hash: i32, initial: f64) -> Result<(), String> {
    ensure_owned_scalar(
        path_hash,
        initial,
        owned_f64_scalars(),
        registered_f64_ptrs(),
        jit_f64_global_table(),
    )
}

fn registered_storage(
    kind: JitStorageKind,
    collection_hash: i32,
    field_hash: i32,
) -> Result<(usize, usize), String> {
    let value = match kind {
        JitStorageKind::I32 if field_hash == 0 => registered_i32_ptrs()
            .lock()
            .expect("registered i32 ptr table mutex poisoned")
            .get(&collection_hash)
            .copied()
            .map(|ptr| (ptr, 1))
            .or_else(|| {
                registered_i32_arrays()
                    .lock()
                    .expect("registered i32 array table mutex poisoned")
                    .get(&(collection_hash, field_hash))
                    .copied()
            }),
        JitStorageKind::I32 => registered_i32_arrays()
            .lock()
            .expect("registered i32 array table mutex poisoned")
            .get(&(collection_hash, field_hash))
            .copied(),
        JitStorageKind::F32 if field_hash == 0 => registered_f32_ptrs()
            .lock()
            .expect("registered f32 ptr table mutex poisoned")
            .get(&collection_hash)
            .copied()
            .map(|ptr| (ptr, 1))
            .or_else(|| {
                registered_f32_arrays()
                    .lock()
                    .expect("registered f32 array table mutex poisoned")
                    .get(&(collection_hash, field_hash))
                    .copied()
            }),
        JitStorageKind::F32 => registered_f32_arrays()
            .lock()
            .expect("registered f32 array table mutex poisoned")
            .get(&(collection_hash, field_hash))
            .copied(),
        JitStorageKind::F64 if field_hash == 0 => registered_f64_ptrs()
            .lock()
            .expect("registered f64 ptr table mutex poisoned")
            .get(&collection_hash)
            .copied()
            .map(|ptr| (ptr, 1))
            .or_else(|| {
                registered_f64_arrays()
                    .lock()
                    .expect("registered f64 array table mutex poisoned")
                    .get(&(collection_hash, field_hash))
                    .copied()
            }),
        JitStorageKind::F64 => registered_f64_arrays()
            .lock()
            .expect("registered f64 array table mutex poisoned")
            .get(&(collection_hash, field_hash))
            .copied(),
        JitStorageKind::U8 => registered_u8_arrays()
            .lock()
            .expect("registered u8 array table mutex poisoned")
            .get(&(collection_hash, field_hash))
            .copied(),
        JitStorageKind::U16 => registered_u16_arrays()
            .lock()
            .expect("registered u16 array table mutex poisoned")
            .get(&(collection_hash, field_hash))
            .copied(),
    };
    value.ok_or_else(|| "direct storage backing was not provisioned".to_string())
}

fn ensure_owned_array_capacity<T: Copy>(
    key: ArrayKey,
    requested_len: usize,
    default: T,
    owned: &Mutex<HashMap<ArrayKey, Vec<T>>>,
    registered: &Mutex<HashMap<ArrayKey, (usize, usize)>>,
) -> Result<(), String> {
    let mut owned_guard = owned.lock().expect("owned array table mutex poisoned");
    if let Some(array) = owned_guard.get_mut(&key) {
        if let Some((registered_ptr, registered_len)) = registered
            .lock()
            .expect("registered array table mutex poisoned")
            .get(&key)
            .copied()
        {
            if registered_ptr != array.as_mut_ptr() as usize {
                if is_block_lane(key) {
                    return Ok(());
                }
                return (registered_len >= requested_len)
                    .then_some(())
                    .ok_or_else(|| {
                        format!(
                            "cannot grow host-owned collection storage from {registered_len} to {requested_len}"
                        )
                    });
            }
        }
        array.resize(array.len().max(requested_len), default);
        let mut registered_guard = registered
            .lock()
            .expect("registered array table mutex poisoned");
        registered_guard.insert(key, (array.as_mut_ptr() as usize, array.len()));
        return Ok(());
    }
    if let Some((_, registered_len)) = registered
        .lock()
        .expect("registered array table mutex poisoned")
        .get(&key)
        .copied()
    {
        if is_block_lane(key) {
            return Ok(());
        }
        return (registered_len >= requested_len)
            .then_some(())
            .ok_or_else(|| {
                format!(
                "cannot grow host-owned collection storage from {registered_len} to {requested_len}"
            )
            });
    }
    let mut array = vec![default; requested_len];
    let ptr = array.as_mut_ptr() as usize;
    owned_guard.insert(key, array);
    registered
        .lock()
        .expect("registered array table mutex poisoned")
        .insert(key, (ptr, requested_len));
    Ok(())
}

fn preflight_owned_array_capacity<T>(
    key: ArrayKey,
    requested_len: usize,
    owned: &Mutex<HashMap<ArrayKey, Vec<T>>>,
    registered: &Mutex<HashMap<ArrayKey, (usize, usize)>>,
) -> Result<(), String> {
    let owned_guard = owned.lock().expect("owned array table mutex poisoned");
    let registered_entry = registered
        .lock()
        .expect("registered array table mutex poisoned")
        .get(&key)
        .copied();
    if let Some(array) = owned_guard.get(&key) {
        if registered_entry
            .is_none_or(|(registered_ptr, _)| registered_ptr == array.as_ptr() as usize)
        {
            return Ok(());
        }
    }
    if let Some((_, registered_len)) = registered_entry {
        // A block lane's growth is a layout change: activation brings a new block.
        if is_block_lane(key) {
            return Ok(());
        }
        return (registered_len >= requested_len)
            .then_some(())
            .ok_or_else(|| {
                format!(
                    "cannot grow host-owned collection storage from {registered_len} to {requested_len}"
                )
            });
    }
    Ok(())
}

pub fn preflight_jit_i32_array_capacity(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
) -> Result<(), String> {
    preflight_owned_array_capacity(
        (collection_hash, field_hash),
        requested_len,
        owned_i32_arrays(),
        registered_i32_arrays(),
    )
}

/// Returns the registered/owned capacity without growing or mutating a JIT
/// collection. Realtime ABI wrappers use this before every bounded load/store.
pub fn jit_i32_array_capacity(collection_hash: i32, field_hash: i32) -> Option<usize> {
    if let Some((_, len)) = registered_i32_arrays()
        .lock()
        .expect("registered i32 array table mutex poisoned")
        .get(&(collection_hash, field_hash))
        .copied()
    {
        return Some(len);
    }
    if let Some(len) = owned_i32_arrays()
        .lock()
        .expect("owned i32 array table mutex poisoned")
        .get(&(collection_hash, field_hash))
        .map(Vec::len)
    {
        return Some(len);
    }
    let fallback = jit_i32_array_global_table()
        .lock()
        .expect("jit i32 array table mutex poisoned");
    let max_index = fallback
        .keys()
        .filter(|(collection, field, _)| *collection == collection_hash && *field == field_hash)
        .map(|(_, _, index)| *index)
        .max()?;
    usize::try_from(max_index).ok()?.checked_add(1)
}

pub fn preflight_jit_f32_array_capacity(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
) -> Result<(), String> {
    preflight_owned_array_capacity(
        (collection_hash, field_hash),
        requested_len,
        owned_f32_arrays(),
        registered_f32_arrays(),
    )
}

pub fn preflight_jit_f64_array_capacity(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
) -> Result<(), String> {
    preflight_owned_array_capacity(
        (collection_hash, field_hash),
        requested_len,
        owned_f64_arrays(),
        registered_f64_arrays(),
    )
}

fn migrate_fallback_array<T: Copy>(
    key: ArrayKey,
    owned: &Mutex<HashMap<ArrayKey, Vec<T>>>,
    fallback: &Mutex<HashMap<(i32, i32, i32), T>>,
) {
    let mut owned_guard = owned.lock().expect("owned array table mutex poisoned");
    let Some(array) = owned_guard.get_mut(&key) else {
        return;
    };
    let mut fallback = fallback
        .lock()
        .expect("fallback array table mutex poisoned");
    for (index, slot) in array.iter_mut().enumerate() {
        if let Some(value) = fallback.remove(&(key.0, key.1, index as i32)) {
            *slot = value;
        }
    }
}

fn migrate_integer_fallback_array<T: Copy>(
    key: ArrayKey,
    owned: &Mutex<HashMap<ArrayKey, Vec<T>>>,
    fallback: &Mutex<HashMap<(i32, i32, i32), i32>>,
    convert: impl Fn(i32) -> T,
) {
    let mut owned_guard = owned.lock().expect("owned array table mutex poisoned");
    let Some(array) = owned_guard.get_mut(&key) else {
        return;
    };
    let mut fallback = fallback.lock().expect("jit i32 array table mutex poisoned");
    for (index, slot) in array.iter_mut().enumerate() {
        let Ok(index) = i32::try_from(index) else {
            break;
        };
        if let Some(value) = fallback.remove(&(key.0, key.1, index)) {
            *slot = convert(value);
        }
    }
}

fn direct_array_rebind_guard(
    kind: JitStorageKind,
    collection_hash: i32,
    field_hash: i32,
) -> Result<Option<MutexGuard<'static, ()>>, String> {
    let has_direct_slot = direct_storage_slots()
        .lock()
        .expect("direct storage slot table mutex poisoned")
        .contains_key(&(kind, collection_hash, field_hash));
    has_direct_slot.then(acquire_rebind_guard).transpose()
}

pub fn ensure_jit_i32_array_capacity(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
) -> Result<(), String> {
    let _rebind = direct_array_rebind_guard(JitStorageKind::I32, collection_hash, field_hash)?;
    ensure_jit_i32_array_capacity_unlocked(collection_hash, field_hash, requested_len)
}

fn ensure_jit_i32_array_capacity_unlocked(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
) -> Result<(), String> {
    ensure_jit_i32_array_capacity_unlocked_with_initial(
        collection_hash,
        field_hash,
        requested_len,
        0,
    )
}

fn ensure_jit_i32_array_capacity_unlocked_with_initial(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
    initial: i32,
) -> Result<(), String> {
    let key = (collection_hash, field_hash);
    discard_integer_array_lane(key, JitStorageKind::I32);
    ensure_owned_array_capacity(
        key,
        requested_len,
        initial,
        owned_i32_arrays(),
        registered_i32_arrays(),
    )?;
    migrate_fallback_array(key, owned_i32_arrays(), jit_i32_array_global_table());
    if let Some((data, len)) = registered_i32_arrays()
        .lock()
        .expect("registered i32 array table mutex poisoned")
        .get(&key)
        .copied()
    {
        update_direct_storage_slot((JitStorageKind::I32, key.0, key.1), data, len);
    }
    Ok(())
}

pub fn ensure_jit_f32_array_capacity(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
) -> Result<(), String> {
    let _rebind = direct_array_rebind_guard(JitStorageKind::F32, collection_hash, field_hash)?;
    ensure_jit_f32_array_capacity_unlocked(collection_hash, field_hash, requested_len)
}

fn ensure_jit_f32_array_capacity_unlocked(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
) -> Result<(), String> {
    ensure_jit_f32_array_capacity_unlocked_with_initial(
        collection_hash,
        field_hash,
        requested_len,
        0.0,
    )
}

fn ensure_jit_f32_array_capacity_unlocked_with_initial(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
    initial: f32,
) -> Result<(), String> {
    let key = (collection_hash, field_hash);
    ensure_owned_array_capacity(
        key,
        requested_len,
        initial,
        owned_f32_arrays(),
        registered_f32_arrays(),
    )?;
    migrate_fallback_array(key, owned_f32_arrays(), jit_f32_array_global_table());
    if let Some((data, len)) = registered_f32_arrays()
        .lock()
        .expect("registered f32 array table mutex poisoned")
        .get(&key)
        .copied()
    {
        update_direct_storage_slot((JitStorageKind::F32, key.0, key.1), data, len);
    }
    Ok(())
}

pub fn ensure_jit_f64_array_capacity(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
) -> Result<(), String> {
    let _rebind = direct_array_rebind_guard(JitStorageKind::F64, collection_hash, field_hash)?;
    ensure_jit_f64_array_capacity_unlocked(collection_hash, field_hash, requested_len)
}

fn ensure_jit_f64_array_capacity_unlocked(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
) -> Result<(), String> {
    ensure_jit_f64_array_capacity_unlocked_with_initial(
        collection_hash,
        field_hash,
        requested_len,
        0.0,
    )
}

fn ensure_jit_f64_array_capacity_unlocked_with_initial(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
    initial: f64,
) -> Result<(), String> {
    let key = (collection_hash, field_hash);
    ensure_owned_array_capacity(
        key,
        requested_len,
        initial,
        owned_f64_arrays(),
        registered_f64_arrays(),
    )?;
    migrate_fallback_array(key, owned_f64_arrays(), jit_f64_array_global_table());
    if let Some((data, len)) = registered_f64_arrays()
        .lock()
        .expect("registered f64 array table mutex poisoned")
        .get(&key)
        .copied()
    {
        update_direct_storage_slot((JitStorageKind::F64, key.0, key.1), data, len);
    }
    Ok(())
}

pub fn ensure_jit_u8_array_capacity(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
) -> Result<(), String> {
    let _rebind = direct_array_rebind_guard(JitStorageKind::U8, collection_hash, field_hash)?;
    ensure_jit_u8_array_capacity_unlocked(collection_hash, field_hash, requested_len)
}

fn ensure_jit_u8_array_capacity_unlocked(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
) -> Result<(), String> {
    ensure_jit_u8_array_capacity_unlocked_with_initial(
        collection_hash,
        field_hash,
        requested_len,
        0,
    )
}

fn ensure_jit_u8_array_capacity_unlocked_with_initial(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
    initial: u8,
) -> Result<(), String> {
    let key = (collection_hash, field_hash);
    discard_integer_array_lane(key, JitStorageKind::U8);
    ensure_owned_array_capacity(
        key,
        requested_len,
        initial,
        owned_u8_arrays(),
        registered_u8_arrays(),
    )?;
    migrate_integer_fallback_array(
        key,
        owned_u8_arrays(),
        jit_i32_array_global_table(),
        |value| value as u8,
    );
    let (data, len) = registered_u8_arrays()
        .lock()
        .expect("registered u8 array table mutex poisoned")
        .get(&key)
        .copied()
        .ok_or_else(|| "u8 storage was not provisioned".to_string())?;
    update_direct_storage_slot((JitStorageKind::U8, key.0, key.1), data, len);
    Ok(())
}

pub fn preflight_jit_u8_array_capacity(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
) -> Result<(), String> {
    preflight_owned_array_capacity(
        (collection_hash, field_hash),
        requested_len,
        owned_u8_arrays(),
        registered_u8_arrays(),
    )
}

pub fn preflight_jit_u16_array_capacity(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
) -> Result<(), String> {
    preflight_owned_array_capacity(
        (collection_hash, field_hash),
        requested_len,
        owned_u16_arrays(),
        registered_u16_arrays(),
    )
}

pub fn ensure_jit_u16_array_capacity(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
) -> Result<(), String> {
    let _rebind = direct_array_rebind_guard(JitStorageKind::U16, collection_hash, field_hash)?;
    ensure_jit_u16_array_capacity_unlocked(collection_hash, field_hash, requested_len)
}

fn ensure_jit_u16_array_capacity_unlocked(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
) -> Result<(), String> {
    ensure_jit_u16_array_capacity_unlocked_with_initial(
        collection_hash,
        field_hash,
        requested_len,
        0,
    )
}

fn ensure_jit_u16_array_capacity_unlocked_with_initial(
    collection_hash: i32,
    field_hash: i32,
    requested_len: usize,
    initial: u16,
) -> Result<(), String> {
    let key = (collection_hash, field_hash);
    discard_integer_array_lane(key, JitStorageKind::U16);
    ensure_owned_array_capacity(
        key,
        requested_len,
        initial,
        owned_u16_arrays(),
        registered_u16_arrays(),
    )?;
    migrate_integer_fallback_array(
        key,
        owned_u16_arrays(),
        jit_i32_array_global_table(),
        |value| value as u16,
    );
    let (data, len) = registered_u16_arrays()
        .lock()
        .expect("registered u16 array table mutex poisoned")
        .get(&key)
        .copied()
        .ok_or_else(|| "u16 storage was not provisioned".to_string())?;
    update_direct_storage_slot((JitStorageKind::U16, key.0, key.1), data, len);
    Ok(())
}

fn clear_registered_global_storage_unlocked() {
    registered_i32_ptrs()
        .lock()
        .expect("registered i32 ptr table mutex poisoned")
        .clear();
    registered_f32_ptrs()
        .lock()
        .expect("registered f32 ptr table mutex poisoned")
        .clear();
    registered_f64_ptrs()
        .lock()
        .expect("registered f64 ptr table mutex poisoned")
        .clear();
    registered_i32_arrays()
        .lock()
        .expect("registered i32 array table mutex poisoned")
        .clear();
    registered_f32_arrays()
        .lock()
        .expect("registered f32 array table mutex poisoned")
        .clear();
    registered_f64_arrays()
        .lock()
        .expect("registered f64 array table mutex poisoned")
        .clear();
    registered_u8_arrays()
        .lock()
        .expect("registered u8 array table mutex poisoned")
        .clear();
    registered_u16_arrays()
        .lock()
        .expect("registered u16 array table mutex poisoned")
        .clear();

    owned_f32_arrays()
        .lock()
        .expect("owned f32 array table mutex poisoned")
        .clear();
    owned_i32_arrays()
        .lock()
        .expect("owned i32 array table mutex poisoned")
        .clear();
    owned_f64_arrays()
        .lock()
        .expect("owned f64 array table mutex poisoned")
        .clear();
    owned_u8_arrays()
        .lock()
        .expect("owned u8 array table mutex poisoned")
        .clear();
    owned_u16_arrays()
        .lock()
        .expect("owned u16 array table mutex poisoned")
        .clear();
    owned_i32_scalars()
        .lock()
        .expect("owned i32 scalar table mutex poisoned")
        .clear();
    owned_f32_scalars()
        .lock()
        .expect("owned f32 scalar table mutex poisoned")
        .clear();
    owned_f64_scalars()
        .lock()
        .expect("owned f64 scalar table mutex poisoned")
        .clear();
    direct_storage_slots()
        .lock()
        .expect("direct storage slot table mutex poisoned")
        .clear();
    state_blocks()
        .lock()
        .expect("state block table mutex poisoned")
        .clear();
    block_lane_keys()
        .lock()
        .expect("block lane key table mutex poisoned")
        .clear();
    // Descriptors hold slot addresses, so they share the slots' lifetime.
    view_descriptors()
        .lock()
        .expect("view descriptor table mutex poisoned")
        .clear();
    direct_array_required_lengths()
        .lock()
        .expect("direct array required-length table mutex poisoned")
        .clear();
}

pub fn clear_registered_global_memory() {
    let Ok(_rebind) = acquire_rebind_guard() else {
        return;
    };
    clear_registered_global_storage_unlocked();
    unsafe { stasis_platform_service_reset_native() };
}

#[derive(Debug, Clone)]
pub struct JitRuntimeStateSnapshot {
    i32_globals: JitI32GlobalMap,
    f32_globals: JitF32GlobalMap,
    f64_globals: JitF64GlobalMap,
    i32_array_globals: JitI32ArrayGlobalMap,
    f32_array_globals: JitF32ArrayGlobalMap,
    f64_array_globals: JitF64ArrayGlobalMap,
    owned_i32_scalars: HashMap<i32, i32>,
    owned_f32_scalars: HashMap<i32, f32>,
    owned_f64_scalars: HashMap<i32, f64>,
    owned_i32_arrays: HashMap<ArrayKey, Vec<i32>>,
    owned_f32_arrays: HashMap<ArrayKey, Vec<f32>>,
    owned_f64_arrays: HashMap<ArrayKey, Vec<f64>>,
    owned_u8_arrays: HashMap<ArrayKey, Vec<u8>>,
    owned_u16_arrays: HashMap<ArrayKey, Vec<u16>>,
    state_blocks: HashMap<StateBlockKey, StateBlockSnapshot>,
}

/// Captures state owned by the Stasis runtime.
///
/// Host-registered pointers are borrowed FFI memory. They are deliberately excluded: the
/// registry cannot prove that those allocations still exist when a snapshot is restored.
pub fn snapshot_jit_runtime_state() -> JitRuntimeStateSnapshot {
    snapshot_jit_runtime_state_bounded(usize::MAX)
        .expect("unbounded JIT runtime snapshot cannot exceed usize")
}

pub fn snapshot_jit_runtime_state_bounded(
    max_bytes: usize,
) -> Result<JitRuntimeStateSnapshot, String> {
    let snapshot_bytes = runtime_snapshot_bytes()?;
    if snapshot_bytes > max_bytes {
        return Err(format!(
            "live runtime snapshot requires {snapshot_bytes} bytes; limit is {max_bytes} bytes"
        ));
    }
    Ok(JitRuntimeStateSnapshot {
        i32_globals: jit_i32_global_table()
            .lock()
            .expect("jit i32 global table mutex poisoned")
            .clone(),
        f32_globals: jit_f32_global_table()
            .lock()
            .expect("jit f32 global table mutex poisoned")
            .clone(),
        f64_globals: jit_f64_global_table()
            .lock()
            .expect("jit f64 global table mutex poisoned")
            .clone(),
        i32_array_globals: jit_i32_array_global_table()
            .lock()
            .expect("jit i32 array global table mutex poisoned")
            .clone(),
        f32_array_globals: jit_f32_array_global_table()
            .lock()
            .expect("jit f32 array global table mutex poisoned")
            .clone(),
        f64_array_globals: jit_f64_array_global_table()
            .lock()
            .expect("jit f64 array global table mutex poisoned")
            .clone(),
        owned_i32_scalars: snapshot_owned_scalars(owned_i32_scalars(), registered_i32_ptrs()),
        owned_f32_scalars: snapshot_owned_scalars(owned_f32_scalars(), registered_f32_ptrs()),
        owned_f64_scalars: snapshot_owned_scalars(owned_f64_scalars(), registered_f64_ptrs()),
        owned_i32_arrays: snapshot_owned_arrays(owned_i32_arrays()),
        owned_f32_arrays: snapshot_owned_arrays(owned_f32_arrays()),
        owned_f64_arrays: snapshot_owned_arrays(owned_f64_arrays()),
        owned_u8_arrays: snapshot_owned_arrays(owned_u8_arrays()),
        owned_u16_arrays: snapshot_owned_arrays(owned_u16_arrays()),
        state_blocks: snapshot_state_blocks(),
    })
}

fn snapshot_owned_scalars<T: Copy>(
    owned: &Mutex<HashMap<i32, Box<T>>>,
    registered: &Mutex<HashMap<i32, usize>>,
) -> HashMap<i32, T> {
    let owned = owned.lock().expect("owned scalar table mutex poisoned");
    let registered = registered
        .lock()
        .expect("registered scalar table mutex poisoned");
    owned
        .iter()
        .filter(|(key, value)| registered.get(key) == Some(&(value.as_ref() as *const T as usize)))
        .map(|(key, value)| (*key, **value))
        .collect()
}

fn snapshot_owned_arrays<T: Clone>(
    owned: &Mutex<HashMap<ArrayKey, Vec<T>>>,
) -> HashMap<ArrayKey, Vec<T>> {
    owned
        .lock()
        .expect("owned array table mutex poisoned")
        .clone()
}

fn runtime_snapshot_bytes() -> Result<usize, String> {
    let block_bytes = state_blocks()
        .lock()
        .expect("state block table mutex poisoned")
        .values()
        .filter(|block| block.initialized)
        .map(|block| block.words.len() * 8)
        .sum::<usize>();
    let mut bytes = block_bytes;
    let mut add = |count: usize, item_bytes: usize| -> Result<(), String> {
        bytes = bytes
            .checked_add(
                count
                    .checked_mul(item_bytes)
                    .ok_or_else(|| "live runtime snapshot size overflow".to_string())?,
            )
            .ok_or_else(|| "live runtime snapshot size overflow".to_string())?;
        Ok(())
    };
    add(
        jit_i32_global_table()
            .lock()
            .expect("jit i32 global table mutex poisoned")
            .len(),
        std::mem::size_of::<(i32, i32)>(),
    )?;
    add(
        jit_f32_global_table()
            .lock()
            .expect("jit f32 global table mutex poisoned")
            .len(),
        std::mem::size_of::<(i32, f32)>(),
    )?;
    add(
        jit_f64_global_table()
            .lock()
            .expect("jit f64 global table mutex poisoned")
            .len(),
        std::mem::size_of::<(i32, f64)>(),
    )?;
    add(
        jit_i32_array_global_table()
            .lock()
            .expect("jit i32 array global table mutex poisoned")
            .len(),
        std::mem::size_of::<((i32, i32, i32), i32)>(),
    )?;
    add(
        jit_f32_array_global_table()
            .lock()
            .expect("jit f32 array global table mutex poisoned")
            .len(),
        std::mem::size_of::<((i32, i32, i32), f32)>(),
    )?;
    add(
        jit_f64_array_global_table()
            .lock()
            .expect("jit f64 array global table mutex poisoned")
            .len(),
        std::mem::size_of::<((i32, i32, i32), f64)>(),
    )?;
    add_owned_scalar_bytes(&mut add, owned_i32_scalars(), std::mem::size_of::<i32>())?;
    add_owned_scalar_bytes(&mut add, owned_f32_scalars(), std::mem::size_of::<f32>())?;
    add_owned_scalar_bytes(&mut add, owned_f64_scalars(), std::mem::size_of::<f64>())?;
    add_owned_array_bytes(&mut add, owned_i32_arrays(), std::mem::size_of::<i32>())?;
    add_owned_array_bytes(&mut add, owned_f32_arrays(), std::mem::size_of::<f32>())?;
    add_owned_array_bytes(&mut add, owned_f64_arrays(), std::mem::size_of::<f64>())?;
    add_owned_array_bytes(&mut add, owned_u8_arrays(), std::mem::size_of::<u8>())?;
    add_owned_array_bytes(&mut add, owned_u16_arrays(), std::mem::size_of::<u16>())?;
    Ok(bytes)
}

fn add_owned_scalar_bytes<T>(
    add: &mut impl FnMut(usize, usize) -> Result<(), String>,
    table: &Mutex<HashMap<i32, Box<T>>>,
    item_bytes: usize,
) -> Result<(), String> {
    add(
        table
            .lock()
            .expect("owned scalar table mutex poisoned")
            .len(),
        item_bytes,
    )
}

fn add_owned_array_bytes<T>(
    add: &mut impl FnMut(usize, usize) -> Result<(), String>,
    table: &Mutex<HashMap<ArrayKey, Vec<T>>>,
    item_bytes: usize,
) -> Result<(), String> {
    let elements = table
        .lock()
        .expect("owned array table mutex poisoned")
        .values()
        .try_fold(0usize, |total, values| {
            total
                .checked_add(values.len())
                .ok_or_else(|| "live runtime snapshot size overflow".to_string())
        })?;
    add(elements, item_bytes)
}

pub fn restore_jit_runtime_state(snapshot: &JitRuntimeStateSnapshot) {
    let Ok(_rebind) = acquire_rebind_guard() else {
        return;
    };
    *jit_i32_global_table()
        .lock()
        .expect("jit i32 global table mutex poisoned") = snapshot.i32_globals.clone();
    *jit_f32_global_table()
        .lock()
        .expect("jit f32 global table mutex poisoned") = snapshot.f32_globals.clone();
    *jit_f64_global_table()
        .lock()
        .expect("jit f64 global table mutex poisoned") = snapshot.f64_globals.clone();
    *jit_i32_array_global_table()
        .lock()
        .expect("jit i32 array global table mutex poisoned") = snapshot.i32_array_globals.clone();
    *jit_f32_array_global_table()
        .lock()
        .expect("jit f32 array global table mutex poisoned") = snapshot.f32_array_globals.clone();
    *jit_f64_array_global_table()
        .lock()
        .expect("jit f64 array global table mutex poisoned") = snapshot.f64_array_globals.clone();
    restore_owned_scalars(
        &snapshot.owned_i32_scalars,
        owned_i32_scalars(),
        registered_i32_ptrs(),
    );
    restore_owned_scalars(
        &snapshot.owned_f32_scalars,
        owned_f32_scalars(),
        registered_f32_ptrs(),
    );
    restore_owned_scalars(
        &snapshot.owned_f64_scalars,
        owned_f64_scalars(),
        registered_f64_ptrs(),
    );
    restore_owned_arrays(
        &snapshot.owned_i32_arrays,
        owned_i32_arrays(),
        registered_i32_arrays(),
    );
    restore_owned_arrays(
        &snapshot.owned_f32_arrays,
        owned_f32_arrays(),
        registered_f32_arrays(),
    );
    restore_owned_arrays(
        &snapshot.owned_f64_arrays,
        owned_f64_arrays(),
        registered_f64_arrays(),
    );
    restore_owned_arrays(
        &snapshot.owned_u8_arrays,
        owned_u8_arrays(),
        registered_u8_arrays(),
    );
    restore_owned_arrays(
        &snapshot.owned_u16_arrays,
        owned_u16_arrays(),
        registered_u16_arrays(),
    );
    // After owned storage, so a block's fields win over stale owned entries.
    restore_state_blocks(&snapshot.state_blocks);
    refresh_direct_storage_slots();
}

fn refresh_direct_storage_slots() {
    let keys = direct_storage_slots()
        .lock()
        .expect("direct storage slot table mutex poisoned")
        .keys()
        .copied()
        .collect::<Vec<_>>();
    for (kind, collection_hash, field_hash) in keys {
        let (data, len) = registered_storage(kind, collection_hash, field_hash).unwrap_or((0, 0));
        update_direct_storage_slot((kind, collection_hash, field_hash), data, len);
    }
}

fn restore_owned_scalars<T: Copy>(
    snapshot: &HashMap<i32, T>,
    owned: &Mutex<HashMap<i32, Box<T>>>,
    registered: &Mutex<HashMap<i32, usize>>,
) {
    let mut owned = owned.lock().expect("owned scalar table mutex poisoned");
    let previous_addresses = owned
        .iter()
        .map(|(key, value)| (*key, value.as_ref() as *const T as usize))
        .collect::<HashMap<_, _>>();
    owned.retain(|key, _| snapshot.contains_key(key));
    for (key, value) in snapshot {
        **owned.entry(*key).or_insert_with(|| Box::new(*value)) = *value;
    }
    let mut registered = registered
        .lock()
        .expect("registered scalar table mutex poisoned");
    registered.retain(|key, address| {
        snapshot.contains_key(key) || previous_addresses.get(key) != Some(address)
    });
    for (key, value) in owned.iter_mut() {
        registered.insert(*key, value.as_mut() as *mut T as usize);
    }
}

fn restore_owned_arrays<T: Clone>(
    snapshot: &HashMap<ArrayKey, Vec<T>>,
    owned: &Mutex<HashMap<ArrayKey, Vec<T>>>,
    registered: &Mutex<HashMap<ArrayKey, (usize, usize)>>,
) {
    let mut owned = owned.lock().expect("owned array table mutex poisoned");
    let previous_addresses = owned
        .iter()
        .map(|(key, values)| (*key, values.as_ptr() as usize))
        .collect::<HashMap<_, _>>();
    owned.retain(|key, _| snapshot.contains_key(key));
    for (key, values) in snapshot {
        let target = owned.entry(*key).or_default();
        target.clear();
        target.extend_from_slice(values);
    }
    let mut registered = registered
        .lock()
        .expect("registered array table mutex poisoned");
    registered.retain(|key, (address, _)| {
        snapshot.contains_key(key) || previous_addresses.get(key) != Some(address)
    });
    for (key, values) in owned.iter_mut() {
        registered.insert(*key, (values.as_mut_ptr() as usize, values.len()));
    }
}

pub fn register_global_i32_ptr(path_hash: i32, ptr: *mut i32) {
    if ptr.is_null() {
        return;
    }
    let Ok(_rebind) = acquire_rebind_guard() else {
        return;
    };
    remove_replaced_owned_scalar(path_hash, ptr as usize, owned_i32_scalars());
    let table = registered_i32_ptrs();
    let mut guard = table
        .lock()
        .expect("registered i32 ptr table mutex poisoned");
    guard.insert(path_hash, ptr as usize);
    update_direct_storage_slot((JitStorageKind::I32, path_hash, 0), ptr as usize, 1);
}

pub fn register_global_f32_ptr(path_hash: i32, ptr: *mut f32) {
    if ptr.is_null() {
        return;
    }
    let Ok(_rebind) = acquire_rebind_guard() else {
        return;
    };
    remove_replaced_owned_scalar(path_hash, ptr as usize, owned_f32_scalars());
    let table = registered_f32_ptrs();
    let mut guard = table
        .lock()
        .expect("registered f32 ptr table mutex poisoned");
    guard.insert(path_hash, ptr as usize);
    update_direct_storage_slot((JitStorageKind::F32, path_hash, 0), ptr as usize, 1);
}

pub fn register_global_f64_ptr(path_hash: i32, ptr: *mut f64) {
    if ptr.is_null() {
        return;
    }
    let Ok(_rebind) = acquire_rebind_guard() else {
        return;
    };
    remove_replaced_owned_scalar(path_hash, ptr as usize, owned_f64_scalars());
    let table = registered_f64_ptrs();
    let mut guard = table
        .lock()
        .expect("registered f64 ptr table mutex poisoned");
    guard.insert(path_hash, ptr as usize);
    update_direct_storage_slot((JitStorageKind::F64, path_hash, 0), ptr as usize, 1);
}

pub fn register_global_i32_array(collection_hash: i32, field_hash: i32, ptr: *mut i32, len: usize) {
    if ptr.is_null() {
        return;
    }
    let Ok(_rebind) = acquire_rebind_guard() else {
        return;
    };
    if !accepts_direct_array_rebind((JitStorageKind::I32, collection_hash, field_hash), len) {
        return;
    }
    let key = (collection_hash, field_hash);
    discard_integer_array_lane(key, JitStorageKind::I32);
    remove_replaced_owned_array(key, ptr as usize, owned_i32_arrays());
    let table = registered_i32_arrays();
    let mut guard = table
        .lock()
        .expect("registered i32 array table mutex poisoned");
    guard.insert(key, (ptr as usize, len));
    update_direct_storage_slot(
        (JitStorageKind::I32, collection_hash, field_hash),
        ptr as usize,
        len,
    );
}

pub fn fill_registered_global_i32_array(
    collection_hash: i32,
    field_hash: i32,
    start: usize,
    len: usize,
    value: i32,
) -> Result<(), String> {
    let end = start
        .checked_add(len)
        .ok_or_else(|| "registered i32 array range overflowed".to_string())?;
    let table = registered_i32_arrays();
    let guard = table
        .lock()
        .map_err(|_| "registered i32 array table mutex poisoned".to_string())?;
    let (ptr, registered_len) = guard
        .get(&(collection_hash, field_hash))
        .copied()
        .ok_or_else(|| "registered i32 array was not found".to_string())?;
    if end > registered_len {
        return Err(format!(
            "registered i32 array range {start}..{end} exceeds length {registered_len}"
        ));
    }
    // Registration owns the pointer lifetime, and the table lock prevents a
    // rebind while this bounded range is written.
    let values = unsafe { std::slice::from_raw_parts_mut(ptr as *mut i32, registered_len) };
    values[start..end].fill(value);
    Ok(())
}

pub fn register_global_f32_array(collection_hash: i32, field_hash: i32, ptr: *mut f32, len: usize) {
    if ptr.is_null() {
        return;
    }
    let Ok(_rebind) = acquire_rebind_guard() else {
        return;
    };
    if !accepts_direct_array_rebind((JitStorageKind::F32, collection_hash, field_hash), len) {
        return;
    }
    let key = (collection_hash, field_hash);
    remove_replaced_owned_array(key, ptr as usize, owned_f32_arrays());
    let table = registered_f32_arrays();
    let mut guard = table
        .lock()
        .expect("registered f32 array table mutex poisoned");
    guard.insert(key, (ptr as usize, len));
    update_direct_storage_slot(
        (JitStorageKind::F32, collection_hash, field_hash),
        ptr as usize,
        len,
    );
}

pub fn register_global_f64_array(collection_hash: i32, field_hash: i32, ptr: *mut f64, len: usize) {
    if ptr.is_null() {
        return;
    }
    let Ok(_rebind) = acquire_rebind_guard() else {
        return;
    };
    if !accepts_direct_array_rebind((JitStorageKind::F64, collection_hash, field_hash), len) {
        return;
    }
    let key = (collection_hash, field_hash);
    remove_replaced_owned_array(key, ptr as usize, owned_f64_arrays());
    let table = registered_f64_arrays();
    let mut guard = table
        .lock()
        .expect("registered f64 array table mutex poisoned");
    guard.insert(key, (ptr as usize, len));
    update_direct_storage_slot(
        (JitStorageKind::F64, collection_hash, field_hash),
        ptr as usize,
        len,
    );
}

fn remove_replaced_owned_array<T>(
    key: ArrayKey,
    registered_ptr: usize,
    owned: &Mutex<HashMap<ArrayKey, Vec<T>>>,
) {
    let mut guard = owned.lock().expect("owned array table mutex poisoned");
    if guard
        .get(&key)
        .is_some_and(|values| values.as_ptr() as usize != registered_ptr)
    {
        guard.remove(&key);
    }
}

fn remove_replaced_owned_scalar<T>(
    key: i32,
    registered_ptr: usize,
    owned: &Mutex<HashMap<i32, Box<T>>>,
) {
    let mut guard = owned.lock().expect("owned scalar table mutex poisoned");
    if guard
        .get(&key)
        .is_some_and(|value| value.as_ref() as *const T as usize != registered_ptr)
    {
        guard.remove(&key);
    }
}

fn discard_integer_array_lane(key: ArrayKey, retained: JitStorageKind) {
    if retained != JitStorageKind::I32 {
        registered_i32_arrays()
            .lock()
            .expect("registered i32 array table mutex poisoned")
            .remove(&key);
        owned_i32_arrays()
            .lock()
            .expect("owned i32 array table mutex poisoned")
            .remove(&key);
    }
    if retained != JitStorageKind::U8 {
        registered_u8_arrays()
            .lock()
            .expect("registered u8 array table mutex poisoned")
            .remove(&key);
        owned_u8_arrays()
            .lock()
            .expect("owned u8 array table mutex poisoned")
            .remove(&key);
    }
    if retained != JitStorageKind::U16 {
        registered_u16_arrays()
            .lock()
            .expect("registered u16 array table mutex poisoned")
            .remove(&key);
        owned_u16_arrays()
            .lock()
            .expect("owned u16 array table mutex poisoned")
            .remove(&key);
    }
}

pub fn register_global_u16_array(collection_hash: i32, field_hash: i32, ptr: *mut u16, len: usize) {
    if ptr.is_null() {
        return;
    }
    let Ok(_rebind) = acquire_rebind_guard() else {
        return;
    };
    if !accepts_direct_array_rebind((JitStorageKind::U16, collection_hash, field_hash), len) {
        return;
    }
    let key = (collection_hash, field_hash);
    discard_integer_array_lane(key, JitStorageKind::U16);
    remove_replaced_owned_array(key, ptr as usize, owned_u16_arrays());
    registered_u16_arrays()
        .lock()
        .expect("registered u16 array table mutex poisoned")
        .insert(key, (ptr as usize, len));
    update_direct_storage_slot(
        (JitStorageKind::U16, collection_hash, field_hash),
        ptr as usize,
        len,
    );
}

pub fn register_global_u8_array(collection_hash: i32, field_hash: i32, ptr: *mut u8, len: usize) {
    if ptr.is_null() {
        return;
    }
    let Ok(_rebind) = acquire_rebind_guard() else {
        return;
    };
    if !accepts_direct_array_rebind((JitStorageKind::U8, collection_hash, field_hash), len) {
        return;
    }
    let key = (collection_hash, field_hash);
    discard_integer_array_lane(key, JitStorageKind::U8);
    remove_replaced_owned_array(key, ptr as usize, owned_u8_arrays());
    let table = registered_u8_arrays();
    let mut guard = table
        .lock()
        .expect("registered u8 array table mutex poisoned");
    guard.insert(key, (ptr as usize, len));
    update_direct_storage_slot(
        (JitStorageKind::U8, collection_hash, field_hash),
        ptr as usize,
        len,
    );
}

#[no_mangle]
pub extern "C" fn stasis_jit_register_global_i32_ptr(path_hash: i32, ptr: *mut i32) {
    require_aot_cpu_features();
    register_global_i32_ptr(path_hash, ptr);
}

#[no_mangle]
pub extern "C" fn stasis_jit_register_global_f32_ptr(path_hash: i32, ptr: *mut f32) {
    require_aot_cpu_features();
    register_global_f32_ptr(path_hash, ptr);
}

#[no_mangle]
pub extern "C" fn stasis_jit_register_global_f64_ptr(path_hash: i32, ptr: *mut f64) {
    require_aot_cpu_features();
    register_global_f64_ptr(path_hash, ptr);
}

#[no_mangle]
pub extern "C" fn stasis_jit_register_global_i32_array(
    collection_hash: i32,
    field_hash: i32,
    ptr: *mut i32,
    len: i32,
) {
    require_aot_cpu_features();
    if len <= 0 {
        return;
    }
    register_global_i32_array(collection_hash, field_hash, ptr, len as usize);
}

#[no_mangle]
pub extern "C" fn stasis_jit_register_global_f32_array(
    collection_hash: i32,
    field_hash: i32,
    ptr: *mut f32,
    len: i32,
) {
    require_aot_cpu_features();
    if len <= 0 {
        return;
    }
    register_global_f32_array(collection_hash, field_hash, ptr, len as usize);
}

#[no_mangle]
pub extern "C" fn stasis_jit_register_global_f64_array(
    collection_hash: i32,
    field_hash: i32,
    ptr: *mut f64,
    len: i32,
) {
    require_aot_cpu_features();
    if len <= 0 {
        return;
    }
    register_global_f64_array(collection_hash, field_hash, ptr, len as usize);
}

#[no_mangle]
pub extern "C" fn stasis_jit_register_global_u8_array(
    collection_hash: i32,
    field_hash: i32,
    ptr: *mut u8,
    len: i32,
) {
    require_aot_cpu_features();
    if len <= 0 {
        return;
    }
    register_global_u8_array(collection_hash, field_hash, ptr, len as usize);
}

#[no_mangle]
pub extern "C" fn stasis_jit_register_global_u16_array(
    collection_hash: i32,
    field_hash: i32,
    ptr: *mut u16,
    len: i32,
) {
    require_aot_cpu_features();
    if len <= 0 {
        return;
    }
    register_global_u16_array(collection_hash, field_hash, ptr, len as usize);
}

#[no_mangle]
pub extern "C" fn stasis_jit_global_i32_array_ptr(
    collection_hash: i32,
    field_hash: i32,
    len: i32,
) -> *mut i32 {
    if len <= 0 {
        return std::ptr::null_mut();
    }

    let requested_len = len as usize;
    let key = (collection_hash, field_hash);
    if let Some((ptr, registered_len)) = registered_i32_arrays()
        .lock()
        .expect("registered i32 array table mutex poisoned")
        .get(&key)
        .copied()
    {
        if registered_len >= requested_len {
            return ptr as *mut i32;
        }
    }
    if ensure_jit_i32_array_capacity(collection_hash, field_hash, requested_len).is_err() {
        return std::ptr::null_mut();
    }
    registered_i32_arrays()
        .lock()
        .expect("registered i32 array table mutex poisoned")
        .get(&key)
        .map_or(std::ptr::null_mut(), |(ptr, _)| *ptr as *mut i32)
}

#[no_mangle]
pub extern "C" fn stasis_jit_global_f32_array_ptr(
    collection_hash: i32,
    field_hash: i32,
    len: i32,
) -> *mut f32 {
    if len <= 0 {
        return std::ptr::null_mut();
    }

    let requested_len = len as usize;
    let key = (collection_hash, field_hash);
    if let Some((ptr, registered_len)) = registered_f32_arrays()
        .lock()
        .expect("registered f32 array table mutex poisoned")
        .get(&key)
        .copied()
    {
        if registered_len >= requested_len {
            return ptr as *mut f32;
        }
    }
    if ensure_jit_f32_array_capacity(collection_hash, field_hash, requested_len).is_err() {
        return std::ptr::null_mut();
    }
    registered_f32_arrays()
        .lock()
        .expect("registered f32 array table mutex poisoned")
        .get(&key)
        .map_or(std::ptr::null_mut(), |(ptr, _)| *ptr as *mut f32)
}

/// Address of the header of string literal `id`'s process-lifetime writable
/// copy, for code the JIT compiles with that address as a constant: `.length`
/// and `.char_length` as two `i32`, then the bytes and a zero.
pub fn literal_bytes_address(id: i32, value: &str) -> usize {
    literal_text_copy(id, value.to_string()) as usize
}

/// Bytes before a literal copy's text: its `.length` and `.char_length`.
pub const LITERAL_HEADER_BYTES: usize = 8;

fn literal_text_copy(id: i32, text: String) -> *mut u8 {
    static COPIES: OnceLock<Mutex<HashMap<i32, (String, usize)>>> = OnceLock::new();
    let mut copies = COPIES
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .expect("literal byte copy table mutex poisoned");
    if let Some((value, address)) = copies.get(&id) {
        if *value == text {
            return *address as *mut u8;
        }
    }
    let len = i32::try_from(text.len()).unwrap_or(i32::MAX);
    let char_len = i32::try_from(text.chars().count()).unwrap_or(i32::MAX);
    // Words keep the header aligned. Never freed: a pointer handed to compiled
    // code must stay valid even if the literal table is replaced while that
    // code runs.
    let words = (LITERAL_HEADER_BYTES + text.len() + 1).div_ceil(4);
    let storage: &'static mut [u32] = Box::leak(vec![0u32; words].into_boxed_slice());
    let header = storage.as_mut_ptr().cast::<u8>();
    // Safety: `storage` holds the header, the text and its zero.
    unsafe {
        header.cast::<i32>().write(len);
        header.add(4).cast::<i32>().write(char_len);
        std::ptr::copy_nonoverlapping(text.as_ptr(), header.add(LITERAL_HEADER_BYTES), text.len());
    }
    copies.insert(id, (text, header as usize));
    header
}

fn global_u8_array_ptr(collection_hash: i32, field_hash: i32, len: i32) -> *mut u8 {
    if len <= 0 {
        return std::ptr::null_mut();
    }

    let requested_len = len as usize;
    let key = (collection_hash, field_hash);
    if let Some((ptr, registered_len)) = registered_u8_arrays()
        .lock()
        .expect("registered u8 array table mutex poisoned")
        .get(&key)
        .copied()
    {
        if registered_len >= requested_len {
            return ptr as *mut u8;
        }
    }
    if ensure_jit_u8_array_capacity(collection_hash, field_hash, requested_len).is_err() {
        return std::ptr::null_mut();
    }
    registered_u8_arrays()
        .lock()
        .expect("registered u8 array table mutex poisoned")
        .get(&key)
        .map_or(std::ptr::null_mut(), |(ptr, _)| *ptr as *mut u8)
}

#[no_mangle]
pub extern "C" fn stasis_jit_global_f64_array_ptr(
    collection_hash: i32,
    field_hash: i32,
    len: i32,
) -> *mut f64 {
    if len <= 0 {
        return std::ptr::null_mut();
    }

    let requested_len = len as usize;
    let key = (collection_hash, field_hash);
    if let Some((ptr, registered_len)) = registered_f64_arrays()
        .lock()
        .expect("registered f64 array table mutex poisoned")
        .get(&key)
        .copied()
    {
        if registered_len >= requested_len {
            return ptr as *mut f64;
        }
    }
    if ensure_jit_f64_array_capacity(collection_hash, field_hash, requested_len).is_err() {
        return std::ptr::null_mut();
    }
    registered_f64_arrays()
        .lock()
        .expect("registered f64 array table mutex poisoned")
        .get(&key)
        .map_or(std::ptr::null_mut(), |(ptr, _)| *ptr as *mut f64)
}

#[no_mangle]
pub extern "C" fn stasis_jit_print_i32(value: i32) {
    write_jit_output(&value.to_string());
}

/// # Safety
/// The text words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_print_string(
    data: *const u8,
    len: i32,
    length: *const i32,
    _char_length: *const i32,
) {
    // SAFETY: forwarded from this function's contract.
    if let Some(bytes) = unsafe { text_arg(data, len, length) } {
        write_jit_output(&String::from_utf8_lossy(bytes));
    }
}

pub const STASIS_RENDER_I32_COUNT: usize = 67_888;
pub const STASIS_RENDER_F32_COUNT: usize = 146_564;
pub const STASIS_RENDER_U8_COUNT: usize = 65_536;
pub const STASIS_RENDER_MAGIC: i32 = 0x4758_4631;
pub const STASIS_RENDER_VERSION: i32 = 8;
pub const STASIS_RENDER_LEGACY_VERSION: i32 = 7;
const STASIS_RENDER_HEADER_I32_COUNT: usize = 10;
const STASIS_RENDER_ORDER_COUNT_INDEX: usize = 22;
const STASIS_RENDER_ORDER_HEADER_END: usize = 24;
const STASIS_RENDER_RECT_COUNT_INDEX: usize = 24;
const STASIS_RENDER_RECT_HEADER_END: usize = 26;
const STASIS_RENDER_CLIP_COUNT_INDEX: usize = 27;
const STASIS_RENDER_CLIP_HEADER_END: usize = 29;
const STASIS_RENDER_SPRITE_RUN_HEADER_END: usize = 31;
const STASIS_RENDER_F_CLEAR_BASE: usize = 0;
const STASIS_RENDER_F_LINE_BASE: usize = 4;
pub const STASIS_RENDER_ORDER_BASE: usize = 51_232;
const STASIS_RENDER_MAX_CLIPS: usize = 256;
const STASIS_RENDER_MAX_ORDER: usize = 16_656;
const STASIS_RENDER_SPRITE_BASE: usize = 32;
const STASIS_RENDER_MAX_GEOMETRY: usize = 10_000;
const STASIS_RENDER_MAX_LINES: usize = 10_000;
const STASIS_RENDER_GEOMETRY_STRIDE_F32: usize = 8;
const STASIS_RENDER_LINE_STRIDE: usize = 8;
pub const STASIS_RENDER_MAX_SPRITES: usize = 4_096;
const STASIS_RENDER_SPRITE_STRIDE_I32: usize = 3;
const STASIS_RENDER_SPRITE_RUN_COUNT_INDEX: usize = 29;
const STASIS_RENDER_SPRITE_RUN_BASE: usize = 18_464;
const STASIS_RENDER_MAX_SPRITE_RUNS: usize = 4_096;
const STASIS_RENDER_SPRITE_RUN_STRIDE_I32: usize = 8;
const STASIS_RENDER_SPRITE_BASE_F32: usize = 80_004;
pub const STASIS_RENDER_RECT_REVERSE_BASE_F32: usize = 79_996;
const STASIS_RENDER_SPRITE_STRIDE_F32: usize = 13;
pub const STASIS_RENDER_TEXT_BASE_I32: usize = 12_320;
const STASIS_RENDER_TEXT_BASE_F32: usize = 133_252;
const STASIS_RENDER_MAX_TEXT: usize = 2_048;
const STASIS_RENDER_TEXT_STRIDE_I32: usize = 3;
const STASIS_RENDER_TEXT_STRIDE_F32: usize = 6;
const STASIS_RENDER_CLIP_BASE_F32: usize = 145_540;
const STASIS_RENDER_CLIP_STRIDE_F32: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderActiveCounts {
    pub published: bool,
    pub lines: usize,
    pub rects: usize,
    pub sprites: usize,
    pub sprite_runs: usize,
    pub text: usize,
    pub text_bytes: usize,
    pub order: usize,
    pub clips: usize,
}

/// Returns the stable identifier used by JIT global registration and lookup.
pub fn global_path_hash(path: &str) -> i32 {
    let mut hash = 2_166_136_261u32;
    for byte in path.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    hash as i32
}

/// Copies only the active spans of the canonical JIT render buffers.
///
/// The destination retains production offsets so the Android GLES adapter consumes the exact
/// same ABI as the SDL renderer without copying unused command capacity.
pub fn copy_jit_render_active(
    out_i32: &mut [i32],
    out_f32: &mut [f32],
    out_u8: &mut [u8],
) -> Result<RenderActiveCounts, String> {
    if out_i32.len() < STASIS_RENDER_I32_COUNT
        || out_f32.len() < STASIS_RENDER_F32_COUNT
        || out_u8.len() < STASIS_RENDER_U8_COUNT
    {
        return Err("production render destination has the wrong capacity".to_string());
    }
    let i32_id = global_path_hash("gfx_cmd_i32");
    let i32_header_ptr = stasis_jit_global_i32_array_ptr(i32_id, 0, 2);
    if i32_header_ptr.is_null() {
        return Err("production render buffers were not registered by the JIT".to_string());
    }
    let version = unsafe { *i32_header_ptr.add(1) };
    if version != STASIS_RENDER_VERSION && version != STASIS_RENDER_LEGACY_VERSION {
        return Err(format!(
            "JIT frame has unsupported gfx_cmd version {version}; expected {STASIS_RENDER_VERSION}"
        ));
    }
    let i32_ptr = stasis_jit_global_i32_array_ptr(i32_id, 0, STASIS_RENDER_I32_COUNT as i32);
    let f32_ptr = stasis_jit_global_f32_array_ptr(
        global_path_hash("gfx_cmd_f32"),
        0,
        STASIS_RENDER_F32_COUNT as i32,
    );
    let u8_ptr = global_u8_array_ptr(
        global_path_hash("gfx_cmd_u8"),
        0,
        STASIS_RENDER_U8_COUNT as i32,
    );
    if i32_ptr.is_null() || f32_ptr.is_null() || u8_ptr.is_null() {
        return Err("production render buffers were not registered by the JIT".to_string());
    }
    let source_i32 = unsafe { std::slice::from_raw_parts(i32_ptr, STASIS_RENDER_I32_COUNT) };
    let source_f32 = unsafe { std::slice::from_raw_parts(f32_ptr, STASIS_RENDER_F32_COUNT) };
    let source_u8 = unsafe { std::slice::from_raw_parts(u8_ptr, STASIS_RENDER_U8_COUNT) };
    if source_i32[0] != STASIS_RENDER_MAGIC
        || (source_i32[1] != STASIS_RENDER_VERSION && source_i32[1] != STASIS_RENDER_LEGACY_VERSION)
    {
        return Err("JIT frame is not a supported production gfx_cmd frame".to_string());
    }
    if source_i32[1] == STASIS_RENDER_VERSION && source_i32[2] & 2 == 0 {
        return Ok(RenderActiveCounts {
            published: false,
            lines: 0,
            rects: 0,
            sprites: 0,
            sprite_runs: 0,
            text: 0,
            text_bytes: 0,
            order: 0,
            clips: 0,
        });
    }
    if unsafe {
        stasis_render_trace_native(source_i32.as_ptr(), source_f32.as_ptr(), source_u8.as_ptr())
    } == 0
    {
        return Err("JIT frame failed canonical render validation".to_string());
    }

    let lines = source_i32[3].clamp(0, STASIS_RENDER_MAX_LINES as i32) as usize;
    let counts = RenderActiveCounts {
        published: true,
        lines,
        rects: source_i32[STASIS_RENDER_RECT_COUNT_INDEX]
            .clamp(0, (STASIS_RENDER_MAX_GEOMETRY - lines) as i32) as usize,
        sprites: source_i32[4].clamp(0, STASIS_RENDER_MAX_SPRITES as i32) as usize,
        sprite_runs: source_i32[STASIS_RENDER_SPRITE_RUN_COUNT_INDEX]
            .clamp(0, STASIS_RENDER_MAX_SPRITE_RUNS as i32) as usize,
        text: source_i32[7].clamp(0, STASIS_RENDER_MAX_TEXT as i32) as usize,
        text_bytes: source_i32[9].clamp(0, STASIS_RENDER_U8_COUNT as i32) as usize,
        order: source_i32[STASIS_RENDER_ORDER_COUNT_INDEX].clamp(0, STASIS_RENDER_MAX_ORDER as i32)
            as usize,
        clips: source_i32[STASIS_RENDER_CLIP_COUNT_INDEX].clamp(0, STASIS_RENDER_MAX_CLIPS as i32)
            as usize,
    };
    out_i32[..STASIS_RENDER_HEADER_I32_COUNT]
        .copy_from_slice(&source_i32[..STASIS_RENDER_HEADER_I32_COUNT]);
    out_i32[STASIS_RENDER_ORDER_COUNT_INDEX..STASIS_RENDER_ORDER_HEADER_END].fill(0);
    out_i32[STASIS_RENDER_ORDER_COUNT_INDEX] = counts.order as i32;
    out_i32[STASIS_RENDER_RECT_COUNT_INDEX..STASIS_RENDER_RECT_HEADER_END].fill(0);
    out_i32[STASIS_RENDER_RECT_COUNT_INDEX..STASIS_RENDER_RECT_HEADER_END].copy_from_slice(
        &source_i32[STASIS_RENDER_RECT_COUNT_INDEX..STASIS_RENDER_RECT_HEADER_END],
    );
    out_i32[STASIS_RENDER_RECT_COUNT_INDEX] = counts.rects as i32;
    out_i32[STASIS_RENDER_CLIP_COUNT_INDEX..STASIS_RENDER_CLIP_HEADER_END].fill(0);
    out_i32[STASIS_RENDER_CLIP_COUNT_INDEX..STASIS_RENDER_CLIP_HEADER_END].copy_from_slice(
        &source_i32[STASIS_RENDER_CLIP_COUNT_INDEX..STASIS_RENDER_CLIP_HEADER_END],
    );
    out_i32[STASIS_RENDER_CLIP_COUNT_INDEX] = counts.clips as i32;
    out_i32[STASIS_RENDER_SPRITE_RUN_COUNT_INDEX..STASIS_RENDER_SPRITE_RUN_HEADER_END]
        .copy_from_slice(
            &source_i32[STASIS_RENDER_SPRITE_RUN_COUNT_INDEX..STASIS_RENDER_SPRITE_RUN_HEADER_END],
        );
    out_i32[STASIS_RENDER_SPRITE_RUN_COUNT_INDEX] = counts.sprite_runs as i32;
    let sprite_end = STASIS_RENDER_SPRITE_BASE + counts.sprites * STASIS_RENDER_SPRITE_STRIDE_I32;
    out_i32[STASIS_RENDER_SPRITE_BASE..sprite_end]
        .copy_from_slice(&source_i32[STASIS_RENDER_SPRITE_BASE..sprite_end]);
    let text_i32_end = STASIS_RENDER_TEXT_BASE_I32 + counts.text * STASIS_RENDER_TEXT_STRIDE_I32;
    out_i32[STASIS_RENDER_TEXT_BASE_I32..text_i32_end]
        .copy_from_slice(&source_i32[STASIS_RENDER_TEXT_BASE_I32..text_i32_end]);
    let sprite_run_end =
        STASIS_RENDER_SPRITE_RUN_BASE + counts.sprite_runs * STASIS_RENDER_SPRITE_RUN_STRIDE_I32;
    out_i32[STASIS_RENDER_SPRITE_RUN_BASE..sprite_run_end]
        .copy_from_slice(&source_i32[STASIS_RENDER_SPRITE_RUN_BASE..sprite_run_end]);
    let order_end = STASIS_RENDER_ORDER_BASE + counts.order;
    out_i32[STASIS_RENDER_ORDER_BASE..order_end]
        .copy_from_slice(&source_i32[STASIS_RENDER_ORDER_BASE..order_end]);

    out_f32[STASIS_RENDER_F_CLEAR_BASE..STASIS_RENDER_F_LINE_BASE]
        .copy_from_slice(&source_f32[STASIS_RENDER_F_CLEAR_BASE..STASIS_RENDER_F_LINE_BASE]);
    let line_end = STASIS_RENDER_F_LINE_BASE + counts.lines * STASIS_RENDER_LINE_STRIDE;
    out_f32[STASIS_RENDER_F_LINE_BASE..line_end]
        .copy_from_slice(&source_f32[STASIS_RENDER_F_LINE_BASE..line_end]);
    let rect_start = if counts.rects == 0 {
        STASIS_RENDER_SPRITE_BASE_F32
    } else {
        STASIS_RENDER_RECT_REVERSE_BASE_F32 - (counts.rects - 1) * STASIS_RENDER_GEOMETRY_STRIDE_F32
    };
    out_f32[rect_start..STASIS_RENDER_SPRITE_BASE_F32]
        .copy_from_slice(&source_f32[rect_start..STASIS_RENDER_SPRITE_BASE_F32]);
    let sprite_f32_end =
        STASIS_RENDER_SPRITE_BASE_F32 + counts.sprites * STASIS_RENDER_SPRITE_STRIDE_F32;
    out_f32[STASIS_RENDER_SPRITE_BASE_F32..sprite_f32_end]
        .copy_from_slice(&source_f32[STASIS_RENDER_SPRITE_BASE_F32..sprite_f32_end]);
    let source_text_base = STASIS_RENDER_TEXT_BASE_F32;
    let text_values = counts.text * STASIS_RENDER_TEXT_STRIDE_F32;
    out_f32[STASIS_RENDER_TEXT_BASE_F32..STASIS_RENDER_TEXT_BASE_F32 + text_values]
        .copy_from_slice(&source_f32[source_text_base..source_text_base + text_values]);
    if counts.clips > 0 {
        let clip_values = counts.clips * STASIS_RENDER_CLIP_STRIDE_F32;
        out_f32[STASIS_RENDER_CLIP_BASE_F32..STASIS_RENDER_CLIP_BASE_F32 + clip_values]
            .copy_from_slice(
                &source_f32[STASIS_RENDER_CLIP_BASE_F32..STASIS_RENDER_CLIP_BASE_F32 + clip_values],
            );
    }
    out_u8[..counts.text_bytes].copy_from_slice(&source_u8[..counts.text_bytes]);
    Ok(counts)
}

unsafe extern "C" {
    fn stasis_external_url_validate(value: *const c_char, length: i32) -> i32;
    fn stasis_render_trace_native(
        cmd_i32: *const i32,
        cmd_f32: *const f32,
        cmd_u8: *const u8,
    ) -> u32;

    #[link_name = "stasis_platform_service_submit"]
    fn stasis_platform_service_submit_native(
        service: i32,
        action: i32,
        request_id: i32,
        key: *const c_char,
        key_length: i32,
    ) -> i32;
    #[link_name = "stasis_platform_service_poll"]
    fn stasis_platform_service_poll_native(
        response: *mut NativePlatformServiceResponse,
        text_capacity: i32,
    ) -> i32;
    #[link_name = "stasis_platform_service_reset"]
    fn stasis_platform_service_reset_native();
}

#[repr(C)]
struct NativePlatformServiceResponse {
    service: i32,
    action: i32,
    request_id: i32,
    status: i32,
    value: i32,
    text_length: i32,
    text_char_length: i32,
    text: [c_char; 513],
}

/// Computes the command trace for the current render ABI from host-owned buffers.
///
/// This is an internal current-build seam: inputs with non-canonical capacities,
/// magic, or version are rejected rather than interpreted as an older layout.
pub fn current_render_trace(cmd_i32: &[i32], cmd_f32: &[f32], cmd_u8: &[u8]) -> u32 {
    if cmd_i32.len() != STASIS_RENDER_I32_COUNT
        || cmd_f32.len() != STASIS_RENDER_F32_COUNT
        || cmd_u8.len() != STASIS_RENDER_U8_COUNT
        || cmd_i32.first().copied() != Some(STASIS_RENDER_MAGIC)
        || !matches!(
            cmd_i32.get(1).copied(),
            Some(STASIS_RENDER_VERSION) | Some(STASIS_RENDER_LEGACY_VERSION)
        )
    {
        return 0;
    }
    unsafe { stasis_render_trace_native(cmd_i32.as_ptr(), cmd_f32.as_ptr(), cmd_u8.as_ptr()) }
}

/// Computes the render command trace over the three command arrays, read in place.
///
/// # Safety
/// Each array must satisfy the host extern array contract (`docs/host_extern_arrays.md`) for
/// the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_render_trace(
    cmd_i32_data: *const u8,
    cmd_i32_cap: i32,
    _cmd_i32_length: *const i32,
    _cmd_i32_char_length: *const i32,
    cmd_i32_len: i32,
    cmd_f32_data: *const u8,
    cmd_f32_cap: i32,
    _cmd_f32_length: *const i32,
    _cmd_f32_char_length: *const i32,
    cmd_f32_len: i32,
    cmd_u8_data: *const u8,
    cmd_u8_cap: i32,
    _cmd_u8_length: *const i32,
    _cmd_u8_char_length: *const i32,
    cmd_u8_len: i32,
) -> i32 {
    if cmd_i32_len as usize != STASIS_RENDER_I32_COUNT
        || cmd_f32_len as usize != STASIS_RENDER_F32_COUNT
        || cmd_u8_len != STASIS_RENDER_U8_COUNT as i32
        || cmd_i32_cap < cmd_i32_len
        || cmd_f32_cap < cmd_f32_len
        || cmd_u8_cap < cmd_u8_len
    {
        return 0;
    }
    // SAFETY: forwarded from this function's contract; the capacities were checked above.
    let (Some(cmd_i32), Some(cmd_f32), Some(cmd_u8)) = (unsafe {
        (
            array_arg::<i32>(cmd_i32_data, cmd_i32_len),
            array_arg::<f32>(cmd_f32_data, cmd_f32_len),
            array_arg::<u8>(cmd_u8_data, cmd_u8_len),
        )
    }) else {
        return 0;
    };
    let magic = cmd_i32[0];
    let version = cmd_i32[1];
    if magic != STASIS_RENDER_MAGIC
        || (version != STASIS_RENDER_VERSION && version != STASIS_RENDER_LEGACY_VERSION)
    {
        return 0;
    }
    // SAFETY: the slices have the exact canonical lengths the native tracer reads.
    unsafe {
        stasis_render_trace_native(cmd_i32.as_ptr(), cmd_f32.as_ptr(), cmd_u8.as_ptr()) as i32
    }
}
fn jit_text_buffer_is_registered(value_id: i32) -> bool {
    if jit_collection_runtime_metadata_is_registered(value_id) {
        return true;
    }
    if registered_u8_arrays()
        .lock()
        .expect("registered u8 array table mutex poisoned")
        .contains_key(&(value_id, 0))
    {
        return true;
    }
    if registered_i32_arrays()
        .lock()
        .expect("registered i32 array table mutex poisoned")
        .contains_key(&(value_id, 0))
    {
        return true;
    }
    jit_i32_array_global_table()
        .lock()
        .expect("jit i32 array global table mutex poisoned")
        .keys()
        .any(|(collection_hash, field_hash, _)| *collection_hash == value_id && *field_hash == 0)
}

// ---------------------------------------------------------------------------
// Host extern array words (docs/host_extern_arrays.md)
//
// Compiled code passes every array or text argument of a host extern as four
// words `(data, len, length, char_length)`. The helpers below turn those words
// into checked slices. Every host extern that takes such words is an
// `unsafe extern "C" fn` whose contract is: the words describe live guest
// storage (`data` points at `len` elements, `length`/`char_length` are null or
// point at aligned i32 cells) for the duration of the call, and no other
// reference to that storage is used while the host holds the slice.
// ---------------------------------------------------------------------------

/// The text `data[..*length]`, or `None` when the words do not describe valid
/// text (negative or oversized length, null `length`, null `data` for a
/// non-empty text, or a misaligned `length` cell).
///
/// # Safety
/// `data` points at `len` readable bytes and `length` is null or points at a
/// readable i32, for the lifetime `'a` chosen by the caller (the call).
unsafe fn text_arg<'a>(data: *const u8, len: i32, length: *const i32) -> Option<&'a [u8]> {
    if length.is_null() || !length.is_aligned() || len < 0 {
        return None;
    }
    // SAFETY: `length` is non-null and aligned; the caller guarantees it is readable.
    let count = usize::try_from(unsafe { *length }).ok()?;
    if count > len as usize || (count > 0 && data.is_null()) {
        return None;
    }
    if count == 0 {
        return Some(&[]);
    }
    // SAFETY: `count <= len` readable bytes at the non-null `data`.
    Some(unsafe { std::slice::from_raw_parts(data, count) })
}

/// Like [`text_arg`], rejecting text longer than `limit` bytes.
///
/// # Safety
/// Same as [`text_arg`].
unsafe fn bounded_text_arg<'a>(
    data: *const u8,
    len: i32,
    length: *const i32,
    limit: usize,
) -> Option<&'a [u8]> {
    // SAFETY: forwarded from this function's contract.
    unsafe { text_arg(data, len, length) }.filter(|text| text.len() <= limit)
}

/// Like [`text_arg`], rejecting text that is not valid UTF-8.
///
/// # Safety
/// Same as [`text_arg`].
unsafe fn utf8_text_arg<'a>(data: *const u8, len: i32, length: *const i32) -> Option<&'a [u8]> {
    // SAFETY: forwarded from this function's contract.
    unsafe { text_arg(data, len, length) }.filter(|text| std::str::from_utf8(text).is_ok())
}

/// The bytes of an input buffer that is text (`length` non-null: `data[..*length]`) or a
/// plain `u8[]` (`length` null: all `len` bytes).
///
/// # Safety
/// Same as [`text_arg`].
#[cfg(feature = "network")]
unsafe fn byte_buffer_arg<'a>(data: *const u8, len: i32, length: *const i32) -> Option<&'a [u8]> {
    if length.is_null() {
        // SAFETY: forwarded from this function's contract.
        unsafe { array_arg::<u8>(data, len) }
    } else {
        // SAFETY: forwarded from this function's contract.
        unsafe { text_arg(data, len, length) }
    }
}

/// The `len` elements of a numeric array, or `None` for a negative length, a null
/// non-empty array, or a misaligned address.
///
/// # Safety
/// `data` points at `len` readable elements of `T` for the lifetime `'a`.
unsafe fn array_arg<'a, T>(data: *const u8, len: i32) -> Option<&'a [T]> {
    let count = usize::try_from(len).ok()?;
    if count == 0 {
        return Some(&[]);
    }
    let data = data.cast::<T>();
    if data.is_null() || !data.is_aligned() {
        return None;
    }
    // SAFETY: non-null, aligned, and the caller guarantees `count` readable elements.
    Some(unsafe { std::slice::from_raw_parts(data, count) })
}

/// Mutable form of [`array_arg`].
///
/// # Safety
/// `data` points at `len` writable elements of `T`, with no other live reference.
unsafe fn array_arg_mut<'a, T>(data: *mut u8, len: i32) -> Option<&'a mut [T]> {
    let count = usize::try_from(len).ok()?;
    if count == 0 {
        return Some(&mut []);
    }
    let data = data.cast::<T>();
    if data.is_null() || !data.is_aligned() {
        return None;
    }
    // SAFETY: non-null, aligned, and the caller guarantees `count` writable elements.
    Some(unsafe { std::slice::from_raw_parts_mut(data, count) })
}

/// Writes `bytes` at `data` and records the count in `*length` (and `chars` in
/// `*char_length` when that cell exists and is distinct). False, writing nothing,
/// when the text does not fit in `len` or the length cell is missing.
///
/// # Safety
/// `data` points at `len` writable bytes; `length` and `char_length` are null or
/// point at writable, aligned i32 cells.
unsafe fn write_text_out(
    data: *mut u8,
    len: i32,
    length: *mut i32,
    char_length: *mut i32,
    bytes: &[u8],
    chars: usize,
) -> bool {
    if length.is_null()
        || !length.is_aligned()
        || len < 0
        || bytes.len() > len as usize
        || (!bytes.is_empty() && data.is_null())
        || (!char_length.is_null() && !char_length.is_aligned())
    {
        return false;
    }
    if !bytes.is_empty() {
        // SAFETY: `data` is non-null with `len >= bytes.len()` writable bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len()) };
    }
    // SAFETY: `length` is non-null and aligned; `char_length` is checked below.
    unsafe {
        *length = bytes.len() as i32;
        if !char_length.is_null() && char_length != length {
            *char_length = chars as i32;
        }
    }
    true
}

fn bytes_to_cstring(bytes: &[u8]) -> Result<CString, String> {
    CString::new(bytes)
        .map_err(|_| "string contains interior NUL byte; cannot pass to C runtime".to_string())
}

#[no_mangle]
pub extern "C" fn stasis_jit_network_supported() -> i32 {
    #[cfg(feature = "network")]
    {
        return stasis_network::stasis_network_supported();
    }
    #[cfg(not(feature = "network"))]
    {
        0
    }
}

// The browser network-client ABI is intentionally unavailable to ordinary
// native JIT sessions. Deterministic recording opts into these inert bridges
// so a guest may import the shared stdlib without opening sockets, creating
// credentials, reading storage, or mutating a payload buffer.
const OFFLINE_WEB_NETWORK_MAX_MESSAGE_BYTES: i32 = 64 * 1024;

#[no_mangle]
pub extern "C" fn stasis_jit_offline_web_network_supported() -> i32 {
    0
}

#[no_mangle]
pub extern "C" fn stasis_jit_offline_web_network_connect() -> i32 {
    -4
}

#[no_mangle]
pub extern "C" fn stasis_jit_offline_web_network_status() -> i32 {
    -4
}

#[no_mangle]
pub extern "C" fn stasis_jit_offline_web_network_poll(
    _out_data: *mut u8,
    _out_len: i32,
    _out_length: *mut i32,
    _out_char_length: *mut i32,
    capacity: i32,
) -> i32 {
    if !(0..=OFFLINE_WEB_NETWORK_MAX_MESSAGE_BYTES).contains(&capacity) {
        return -1;
    }
    -4
}

#[no_mangle]
pub extern "C" fn stasis_jit_offline_web_network_send(
    _payload_data: *const u8,
    _payload_len: i32,
    _payload_length: *const i32,
    _payload_char_length: *const i32,
    length: i32,
) -> i32 {
    if !(0..=OFFLINE_WEB_NETWORK_MAX_MESSAGE_BYTES).contains(&length) {
        return -1;
    }
    -4
}

#[no_mangle]
pub extern "C" fn stasis_jit_offline_web_network_resume_seat() -> i32 {
    -1
}

#[no_mangle]
pub extern "C" fn stasis_jit_offline_web_network_last_sequence() -> i32 {
    0
}

#[no_mangle]
pub extern "C" fn stasis_jit_offline_web_network_checkpoint(seat: i32, last_sequence: i32) -> i32 {
    if !(-1..8).contains(&seat) || last_sequence < 0 {
        return -1;
    }
    -4
}

#[no_mangle]
pub extern "C" fn stasis_jit_network_host_random_seed() -> i32 {
    #[cfg(feature = "network")]
    {
        return stasis_network::stasis_network_random_seed();
    }
    #[cfg(not(feature = "network"))]
    {
        0
    }
}

/// # Safety
/// The content words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_network_host_start(
    data: *const u8,
    len: i32,
    length: *const i32,
    char_length: *const i32,
    content_length: i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    unsafe {
        stasis_jit_network_host_start_bind(
            data,
            len,
            length,
            char_length,
            content_length,
            0x7f000001,
        )
    }
}

/// # Safety
/// The content words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_network_host_start_bind(
    data: *const u8,
    len: i32,
    length: *const i32,
    _char_length: *const i32,
    content_length: i32,
    bind_ipv4: i32,
) -> i32 {
    if content_length <= 0 || content_length as usize > 32 * 1024 * 1024 {
        return -1;
    }
    #[cfg(not(feature = "network"))]
    {
        let _ = (data, len, length, bind_ipv4);
        return -4;
    }
    #[cfg(feature = "network")]
    {
        let Ok(mut reservation) = NetworkHostReservation::claim() else {
            return -2;
        };
        // SAFETY: forwarded from this function's contract.
        let Some(content) = (unsafe { byte_buffer_arg(data, len, length) }) else {
            return -1;
        };
        let length = content_length as usize;
        if length > content.len() {
            return -1;
        }
        let mut port = 0_u16;
        let handle = stasis_network::stasis_network_host_start_bind(
            0,
            bind_ipv4 as u32,
            content[..length].as_ptr(),
            length,
            &mut port,
        );
        if handle.is_null() {
            return -3;
        }
        if reservation.publish(handle as usize, 0).is_err() {
            unsafe {
                stasis_network::stasis_network_host_stop(handle);
            }
            return -3;
        }
        i32::from(port)
    }
}

/// # Safety
/// The content words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_network_host_start_text(
    data: *const u8,
    len: i32,
    length: *const i32,
    char_length: *const i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    unsafe { stasis_jit_network_host_start_bind_text(data, len, length, char_length, 0x7f000001) }
}

/// # Safety
/// The content words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_network_host_start_bind_text(
    data: *const u8,
    len: i32,
    length: *const i32,
    char_length: *const i32,
    bind_ipv4: i32,
) -> i32 {
    #[cfg(not(feature = "network"))]
    {
        let _ = (data, len, length, char_length, bind_ipv4);
        -4
    }
    #[cfg(feature = "network")]
    {
        // SAFETY: forwarded from this function's contract.
        let Some(content) = (unsafe { text_arg(data, len, length) }) else {
            return -1;
        };
        // SAFETY: forwarded from this function's contract.
        unsafe {
            stasis_jit_network_host_start_bind(
                data,
                len,
                length,
                char_length,
                content.len() as i32,
                bind_ipv4,
            )
        }
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_network_host_status() -> i32 {
    #[cfg(feature = "network")]
    {
        let _lifecycle = network_host_lifecycle_lock();
        if let Some(handle) = network_host_live_handle_locked() {
            unsafe {
                stasis_network::stasis_network_host_status(
                    handle as *mut stasis_network::NetworkHost,
                )
            }
        } else {
            0
        }
    }
    #[cfg(not(feature = "network"))]
    {
        0
    }
}
#[no_mangle]
pub extern "C" fn stasis_jit_network_host_overflow_count() -> i32 {
    #[cfg(feature = "network")]
    {
        let _lifecycle = network_host_lifecycle_lock();
        if let Some(handle) = network_host_live_handle_locked() {
            unsafe {
                stasis_network::stasis_network_host_overflow_count(
                    handle as *mut stasis_network::NetworkHost,
                ) as i32
            }
        } else {
            0
        }
    }
    #[cfg(not(feature = "network"))]
    {
        0
    }
}
#[no_mangle]
pub extern "C" fn stasis_jit_network_host_port() -> i32 {
    #[cfg(feature = "network")]
    {
        let _lifecycle = network_host_lifecycle_lock();
        if let Some(handle) = network_host_live_handle_locked() {
            unsafe {
                stasis_network::stasis_network_host_port(handle as *mut stasis_network::NetworkHost)
                    as i32
            }
        } else {
            0
        }
    }
    #[cfg(not(feature = "network"))]
    {
        0
    }
}
/// # Safety
/// Both i32 arrays must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_network_host_poll(
    fields_data: *mut u8,
    fields_len: i32,
    _fields_length: *mut i32,
    _fields_char_length: *mut i32,
    out_field_capacity: i32,
    payload_data: *mut u8,
    payload_len: i32,
    _payload_length: *mut i32,
    _payload_char_length: *mut i32,
    out_payload_capacity: i32,
) -> i32 {
    if out_field_capacity < 3
        || out_payload_capacity < 0
        || fields_len < out_field_capacity
        || payload_len < out_payload_capacity
    {
        return -1;
    }
    #[cfg(not(feature = "network"))]
    {
        let _ = (fields_data, payload_data);
        return -4;
    }
    #[cfg(feature = "network")]
    {
        let mut event = stasis_network::StasisNetworkEvent {
            kind: 0,
            connection: 0,
            length: 0,
            payload: [0; stasis_network::MAX_MESSAGE_BYTES],
        };
        let result = {
            let _lifecycle = network_host_lifecycle_lock();
            let Some(handle) = network_host_live_handle_locked() else {
                return -3;
            };
            unsafe {
                stasis_network::stasis_network_host_poll(
                    handle as *mut stasis_network::NetworkHost,
                    &mut event,
                )
            }
        };
        if result <= 0 {
            return result;
        }
        if event.length as usize > out_payload_capacity as usize {
            return -1;
        }
        // One slice is live at a time, so aliasing outputs stay sound.
        // SAFETY: forwarded from this function's contract.
        let Some(fields) = (unsafe { array_arg_mut::<i32>(fields_data, fields_len) }) else {
            return -1;
        };
        fields[..3].copy_from_slice(&[
            event.kind as i32,
            event.connection as i32,
            event.length as i32,
        ]);
        // SAFETY: forwarded from this function's contract.
        let Some(payload) = (unsafe { array_arg_mut::<i32>(payload_data, payload_len) }) else {
            return -1;
        };
        for (slot, byte) in payload
            .iter_mut()
            .zip(&event.payload[..event.length as usize])
        {
            *slot = i32::from(*byte);
        }
        result
    }
}

/// # Safety
/// The payload array must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_network_host_send(
    connection: i32,
    payload_data: *const u8,
    payload_len: i32,
    _payload_length: *const i32,
    _payload_char_length: *const i32,
    payload_length: i32,
) -> i32 {
    if connection <= 0 || payload_length < 0 || payload_length as usize > 64 * 1024 {
        return -1;
    }
    #[cfg(not(feature = "network"))]
    {
        let _ = (payload_data, payload_len);
        return -4;
    }
    #[cfg(feature = "network")]
    {
        // SAFETY: forwarded from this function's contract.
        let Some(values) = (unsafe { array_arg::<i32>(payload_data, payload_len) }) else {
            return -1;
        };
        let Some(values) = values.get(..payload_length as usize) else {
            return -1;
        };
        let mut payload = Vec::with_capacity(values.len());
        for (index, value) in values.iter().enumerate() {
            let Ok(value) = u8::try_from(*value) else {
                return -30 - index as i32;
            };
            payload.push(value);
        }
        let _lifecycle = network_host_lifecycle_lock();
        let Some(handle) = network_host_live_handle_locked() else {
            return -3;
        };
        unsafe {
            stasis_network::stasis_network_host_send(
                handle as *mut stasis_network::NetworkHost,
                connection as u32,
                payload.as_ptr(),
                payload.len(),
            )
        }
    }
}
#[no_mangle]
pub extern "C" fn stasis_jit_network_host_stop() {
    #[cfg(feature = "network")]
    {
        let _lifecycle = network_host_lifecycle_lock();
        if NETWORK_HOST_OWNER_ID.load(Ordering::Acquire) != 0 {
            return;
        }
        let Some(handle) = network_host_live_handle_locked() else {
            return;
        };
        if NETWORK_HOST_HANDLE
            .compare_exchange(handle, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            NETWORK_HOST_OWNER_ID.store(0, Ordering::Release);
            unsafe {
                stasis_network::stasis_network_host_stop(
                    handle as *mut stasis_network::NetworkHost,
                );
            }
        }
    }
}

// Bounded realtime controls use the same Rust scheduler for native and JIT
// guests.  These wrappers intentionally expose only scalar operations; game
// state and rendering remain owned by the guest.
fn stasis_network_payload_limit() -> usize {
    #[cfg(feature = "network")]
    {
        stasis_network::REALTIME_NATIVE_MAX_PAYLOAD
    }
    #[cfg(not(feature = "network"))]
    {
        0
    }
}

const REALTIME_GUEST_MAX_TICK: u64 = i32::MAX as u64;
const REALTIME_GUEST_MAX_EPOCH: i32 = i32::MAX;

#[no_mangle]
pub extern "C" fn stasis_jit_realtime_start(
    simulation_hz: i32,
    presentation_hz: i32,
    control_hz: i32,
    input_delay_ticks: i32,
    seats: i32,
) -> i32 {
    #[cfg(feature = "network")]
    {
        if simulation_hz < 0
            || presentation_hz < 0
            || control_hz < 0
            || input_delay_ticks < 0
            || seats < 0
        {
            return -1;
        }
        return stasis_network::stasis_realtime_start(
            simulation_hz,
            presentation_hz,
            control_hz,
            input_delay_ticks,
            seats,
        );
    }
    #[cfg(not(feature = "network"))]
    {
        let _ = (
            simulation_hz,
            presentation_hz,
            control_hz,
            input_delay_ticks,
            seats,
        );
        -4
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_realtime_stop() -> i32 {
    #[cfg(feature = "network")]
    {
        return stasis_network::stasis_realtime_stop();
    }
    #[cfg(not(feature = "network"))]
    {
        -4
    }
}

/// # Safety
/// The payload array must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_realtime_submit_payload(
    payload_data: *const u8,
    payload_len: i32,
    _payload_length: *const i32,
    _payload_char_length: *const i32,
    payload_length: i32,
) -> i32 {
    if payload_length < 0 || payload_length as usize > stasis_network_payload_limit() {
        return -1;
    }
    if payload_len < payload_length {
        return -11;
    }
    #[cfg(feature = "network")]
    {
        // SAFETY: forwarded from this function's contract.
        let Some(values) = (unsafe { array_arg::<i32>(payload_data, payload_len) }) else {
            return -11;
        };
        let mut payload = Vec::with_capacity(payload_length as usize);
        for value in &values[..payload_length as usize] {
            let Ok(value) = u8::try_from(*value) else {
                return -1;
            };
            payload.push(value);
        }
        return stasis_network::submit_realtime_payload_bytes(&payload);
    }
    #[cfg(not(feature = "network"))]
    {
        let _ = payload_data;
        -4
    }
}

/// # Safety
/// The output array must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_realtime_build_payload(
    out_data: *mut u8,
    out_len: i32,
    _out_length: *mut i32,
    _out_char_length: *mut i32,
    capacity: i32,
    seat: i32,
    epoch: i32,
    sequence: i32,
    apply_tick: i32,
    buttons: i32,
    axis_x: i32,
    axis_y: i32,
) -> i32 {
    if seat < 0
        || seat >= 8
        || epoch <= 0
        || sequence <= 0
        || apply_tick < 0
        || apply_tick as u64 > REALTIME_GUEST_MAX_TICK
        || epoch > REALTIME_GUEST_MAX_EPOCH
        || buttons < 0
        || buttons > i32::from(u16::MAX)
        || !(-128..=127).contains(&axis_x)
        || !(-128..=127).contains(&axis_y)
        || capacity < 0
        || capacity as usize > stasis_network_payload_limit()
    {
        return -1;
    }
    #[cfg(feature = "network")]
    {
        if out_len < capacity {
            return -11;
        }
        let mut payload = vec![0_i32; capacity as usize];
        let length = unsafe {
            stasis_network::stasis_realtime_build_payload(
                payload.as_mut_ptr(),
                capacity,
                seat,
                epoch,
                sequence,
                apply_tick,
                buttons,
                axis_x,
                axis_y,
            )
        };
        if length < 0 {
            return length;
        }
        // SAFETY: forwarded from this function's contract.
        let Some(out) = (unsafe { array_arg_mut::<i32>(out_data, out_len) }) else {
            return -11;
        };
        out[..length as usize].copy_from_slice(&payload[..length as usize]);
        return length;
    }
    #[cfg(not(feature = "network"))]
    {
        let _ = (out_data, out_len);
        -4
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_realtime_resync_required() -> i32 {
    #[cfg(feature = "network")]
    {
        return stasis_network::stasis_realtime_resync_required();
    }
    #[cfg(not(feature = "network"))]
    {
        -1
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_realtime_record_hash(tick: i32, hash_low: i32, hash_high: i32) -> i32 {
    #[cfg(feature = "network")]
    {
        return stasis_network::stasis_realtime_record_hash(tick, hash_low, hash_high);
    }
    #[cfg(not(feature = "network"))]
    {
        let _ = (tick, hash_low, hash_high);
        -4
    }
}

/// # Safety
/// Every array must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_realtime_apply_snapshot(
    revision: i32,
    tick: i32,
    seat_count: i32,
    buttons_data: *const u8,
    buttons_len: i32,
    _buttons_length: *const i32,
    _buttons_char_length: *const i32,
    axis_x_data: *const u8,
    axis_x_len: i32,
    _axis_x_length: *const i32,
    _axis_x_char_length: *const i32,
    axis_y_data: *const u8,
    axis_y_len: i32,
    _axis_y_length: *const i32,
    _axis_y_char_length: *const i32,
    sequences_data: *const u8,
    sequences_len: i32,
    _sequences_length: *const i32,
    _sequences_char_length: *const i32,
    epochs_data: *const u8,
    epochs_len: i32,
    _epochs_length: *const i32,
    _epochs_char_length: *const i32,
    active_data: *const u8,
    active_len: i32,
    _active_length: *const i32,
    _active_char_length: *const i32,
) -> i32 {
    if revision <= 0 || tick < 0 || seat_count <= 0 || seat_count > 8 {
        return -1;
    }
    let count = seat_count as usize;
    if [
        buttons_len,
        axis_x_len,
        axis_y_len,
        sequences_len,
        epochs_len,
        active_len,
    ]
    .into_iter()
    .any(|len| len < seat_count)
    {
        return -11;
    }
    #[cfg(feature = "network")]
    {
        // SAFETY: forwarded from this function's contract; each array has at
        // least `count` elements (checked above) and is only read.
        let arrays = unsafe {
            [
                array_arg::<i32>(buttons_data, buttons_len),
                array_arg::<i32>(axis_x_data, axis_x_len),
                array_arg::<i32>(axis_y_data, axis_y_len),
                array_arg::<i32>(sequences_data, sequences_len),
                array_arg::<i32>(epochs_data, epochs_len),
                array_arg::<i32>(active_data, active_len),
            ]
        };
        let [Some(buttons_in), Some(axis_x_in), Some(axis_y_in), Some(sequences_in), Some(epochs_in), Some(active_in)] =
            arrays
        else {
            return -11;
        };
        let mut buttons = Vec::<i32>::with_capacity(count);
        let mut axis_x = Vec::<i32>::with_capacity(count);
        let mut axis_y = Vec::<i32>::with_capacity(count);
        let mut sequences = Vec::<i32>::with_capacity(count);
        let mut epochs = Vec::<i32>::with_capacity(count);
        let mut active = Vec::<i32>::with_capacity(count);
        for index in 0..count {
            let button = buttons_in[index];
            let x = axis_x_in[index];
            let y = axis_y_in[index];
            let sequence = sequences_in[index];
            let epoch = epochs_in[index];
            let is_active = active_in[index];
            if button < 0
                || button > i32::from(u16::MAX)
                || !(-128..=127).contains(&x)
                || !(-128..=127).contains(&y)
                || sequence < 0
                || epoch <= 0
                || epoch > REALTIME_GUEST_MAX_EPOCH
                || !matches!(is_active, 0 | 1)
            {
                return -1;
            }
            buttons.push(button);
            axis_x.push(x);
            axis_y.push(y);
            sequences.push(sequence);
            epochs.push(epoch);
            active.push(is_active);
        }
        return unsafe {
            stasis_network::stasis_realtime_apply_snapshot(
                revision,
                tick,
                seat_count,
                buttons.as_ptr(),
                axis_x.as_ptr(),
                axis_y.as_ptr(),
                sequences.as_ptr(),
                epochs.as_ptr(),
                active.as_ptr(),
            )
        };
    }
    #[cfg(not(feature = "network"))]
    {
        let _ = (
            count,
            buttons_data,
            axis_x_data,
            axis_y_data,
            sequences_data,
            epochs_data,
            active_data,
        );
        -4
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_realtime_current_tick() -> i32 {
    #[cfg(feature = "network")]
    {
        return stasis_network::stasis_realtime_current_tick();
    }
    #[cfg(not(feature = "network"))]
    {
        -1
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_realtime_current_epoch(seat: i32) -> i32 {
    #[cfg(feature = "network")]
    {
        return if seat < 0 {
            -1
        } else {
            stasis_network::stasis_realtime_current_epoch(seat)
        };
    }
    #[cfg(not(feature = "network"))]
    {
        let _ = seat;
        -1
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_realtime_schedule(
    seat: i32,
    epoch: i32,
    sequence: i32,
    apply_tick: i32,
    buttons: i32,
    axis_x: i32,
    axis_y: i32,
) -> i32 {
    #[cfg(feature = "network")]
    {
        if seat < 0 || epoch < 0 || sequence < 0 || buttons < 0 {
            return -1;
        }
        return stasis_network::stasis_realtime_schedule(
            seat, epoch, sequence, apply_tick, buttons, axis_x, axis_y,
        );
    }
    #[cfg(not(feature = "network"))]
    {
        let _ = (seat, epoch, sequence, apply_tick, buttons, axis_x, axis_y);
        -4
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_realtime_advance() -> i32 {
    #[cfg(feature = "network")]
    {
        return stasis_network::stasis_realtime_advance();
    }
    #[cfg(not(feature = "network"))]
    {
        -4
    }
}

/// # Safety
/// The three output arrays must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_realtime_read_control(
    seat: i32,
    buttons_data: *mut u8,
    buttons_len: i32,
    _buttons_length: *mut i32,
    _buttons_char_length: *mut i32,
    axis_x_data: *mut u8,
    axis_x_len: i32,
    _axis_x_length: *mut i32,
    _axis_x_char_length: *mut i32,
    axis_y_data: *mut u8,
    axis_y_len: i32,
    _axis_y_length: *mut i32,
    _axis_y_char_length: *mut i32,
) -> i32 {
    if seat < 0 {
        return -1;
    }
    if buttons_len < 1 || axis_x_len < 1 || axis_y_len < 1 {
        return -11;
    }
    #[cfg(feature = "network")]
    {
        let mut buttons = 0_i32;
        let mut axis_x = 0_i32;
        let mut axis_y = 0_i32;
        let result = unsafe {
            stasis_network::stasis_realtime_read_control(
                seat,
                &mut buttons,
                &mut axis_x,
                &mut axis_y,
            )
        };
        if result == 0 {
            // One slice is live at a time, so aliasing outputs stay sound.
            for (data, len, value) in [
                (buttons_data, buttons_len, buttons),
                (axis_x_data, axis_x_len, axis_x),
                (axis_y_data, axis_y_len, axis_y),
            ] {
                // SAFETY: forwarded from this function's contract.
                let Some(out) = (unsafe { array_arg_mut::<i32>(data, len) }) else {
                    return -11;
                };
                out[0] = value;
            }
        }
        return result;
    }
    #[cfg(not(feature = "network"))]
    {
        let _ = (buttons_data, axis_x_data, axis_y_data);
        -4
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_realtime_disconnect(seat: i32) -> i32 {
    #[cfg(feature = "network")]
    {
        return if seat < 0 {
            -1
        } else {
            stasis_network::stasis_realtime_disconnect(seat)
        };
    }
    #[cfg(not(feature = "network"))]
    {
        let _ = seat;
        -4
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_realtime_reconnect(seat: i32) -> i32 {
    #[cfg(feature = "network")]
    {
        return if seat < 0 {
            -1
        } else {
            stasis_network::stasis_realtime_reconnect(seat)
        };
    }
    #[cfg(not(feature = "network"))]
    {
        let _ = seat;
        -4
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_realtime_pause() -> i32 {
    #[cfg(feature = "network")]
    {
        return stasis_network::stasis_realtime_pause();
    }
    #[cfg(not(feature = "network"))]
    {
        -4
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_realtime_focus_lost() -> i32 {
    #[cfg(feature = "network")]
    {
        return stasis_network::stasis_realtime_focus_lost();
    }
    #[cfg(not(feature = "network"))]
    {
        -4
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_realtime_rematch() -> i32 {
    #[cfg(feature = "network")]
    {
        return stasis_network::stasis_realtime_rematch();
    }
    #[cfg(not(feature = "network"))]
    {
        -4
    }
}

// Check the guest length before allocating or copying any text.
fn bounded_jit_text_arg_bytes(value_id: i32, limit: usize) -> Option<Vec<u8>> {
    if jit_text_buffer_is_registered(value_id) {
        let length = usize::try_from(stasis_jit_collection_i32_load(value_id, 1)).ok()?;
        if length > limit {
            return None;
        }
        let mut bytes = Vec::with_capacity(length);
        for index in 0..length {
            bytes.push(
                u8::try_from(stasis_jit_global_i32_array_load(value_id, 0, index as i32)).ok()?,
            );
        }
        return Some(bytes);
    }
    let guard = jit_string_literal_table()
        .lock()
        .expect("jit string literal table mutex poisoned");
    let text = guard.get(&value_id)?;
    (text.len() <= limit).then(|| text.as_bytes().to_vec())
}

/// Copy a guest string handle into owned UTF-8 text while the runtime is active.
pub fn jit_string_value(value_id: i32) -> Result<String, String> {
    let bytes = bounded_jit_text_arg_bytes(value_id, 1_048_576)
        .ok_or_else(|| format!("invalid or oversized JIT string handle {value_id}"))?;
    String::from_utf8(bytes)
        .map_err(|_| format!("JIT string handle {value_id} contains invalid UTF-8"))
}

thread_local! {
    static EXTERNAL_URL_HOST: std::cell::Cell<Option<fn(&[u8]) -> i32>> =
        const { std::cell::Cell::new(None) };
    static EXTERNAL_URL_SUPPRESSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct ExternalUrlSuppression(bool);

impl ExternalUrlSuppression {
    fn enter() -> Self {
        Self(EXTERNAL_URL_SUPPRESSED.with(|slot| slot.replace(true)))
    }
}

impl Drop for ExternalUrlSuppression {
    fn drop(&mut self) {
        EXTERNAL_URL_SUPPRESSED.with(|slot| slot.set(self.0));
    }
}

/// Embedded adapters must enforce a real input edge and deterministic-run suppression.
pub fn set_external_url_host(host: Option<fn(&[u8]) -> i32>) {
    EXTERNAL_URL_HOST.with(|slot| slot.set(host));
}

/// # Safety
/// The URL words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_open_external_url(
    data: *const u8,
    len: i32,
    length: *const i32,
    _char_length: *const i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let Some(value) = (unsafe { bounded_text_arg(data, len, length, 2048) }) else {
        return -1;
    };
    if unsafe { stasis_external_url_validate(value.as_ptr().cast(), value.len() as i32) } == 0 {
        return -1;
    }
    if EXTERNAL_URL_SUPPRESSED.with(|slot| slot.get()) {
        return 0;
    }
    if let Some(host) = EXTERNAL_URL_HOST.with(|slot| slot.get()) {
        return host(value);
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_open_external_url else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(*const c_char, i32) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(*const c_char, i32) -> i32 =
        unsafe { std::mem::transmute(address) };
    callback(value.as_ptr().cast(), value.len() as i32)
}

#[no_mangle]
pub extern "C" fn stasis_jit_ad_request(_kind: i32) -> i32 {
    0
}

#[no_mangle]
pub extern "C" fn stasis_jit_ad_poll(_handle: i32) -> i32 {
    4
}

#[no_mangle]
pub extern "C" fn stasis_jit_ad_gameplay_blocked() -> i32 {
    0
}

#[no_mangle]
pub extern "C" fn stasis_jit_ad_take_reward(_handle: i32) -> i32 {
    0
}

#[no_mangle]
pub extern "C" fn stasis_jit_ad_release(_handle: i32) {}

#[no_mangle]
pub extern "C" fn stasis_jit_portal_lifecycle(_event: i32) {}

#[derive(Clone, Copy)]
pub struct EmbeddedGraphicsHost {
    pub load_sprite: fn(&[u8], i32, i32) -> i32,
    /// Creates a sprite from straight-alpha RGBA bytes (width x height).
    pub create_sprite_rgba: fn(&[u8], i32, i32) -> i32,
    /// Changes when published sprites lost their pixels and must be
    /// published again.
    pub published_generation: fn() -> i32,
    pub release_sprite: fn(i32),
    pub load_font: fn(&[u8], i32) -> i32,
    pub font_status: fn(i32) -> i32,
    pub release_font: fn(i32),
    pub measure_text: fn(i32, &[u8]) -> f32,
    pub cache_text: fn(i32, &[u8]) -> i32,
    pub replace_text: fn(i32, i32, &[u8]) -> i32,
    pub measure_text_cached: fn(i32) -> f32,
    pub measure_text_cached_height: fn(i32) -> f32,
    pub poll_reload: fn(i32) -> i32,
}

pub const ASSET_EXTERN_SEAM_EVIDENCE_ENV: &str = "STASIS_ASSET_EXTERN_SEAM_EVIDENCE";

fn asset_extern_seam_evidence_path() -> Option<PathBuf> {
    std::env::var_os(ASSET_EXTERN_SEAM_EVIDENCE_ENV).map(PathBuf::from)
}

fn asset_extern_seam_text_hex(text: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(text.len() * 2);
    for byte in text {
        encoded.push(char::from(HEX[usize::from(byte >> 4)]));
        encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    encoded
}

fn record_asset_extern_seam_call(kind: &str, fields: &[String]) -> Option<bool> {
    let path = asset_extern_seam_evidence_path()?;
    let mut file = match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) => {
            eprintln!(
                "asset extern seam recorder failed to open {}: {error}",
                path.display()
            );
            return Some(false);
        }
    };
    let mut line = format!("stasis.asset_extern.v1\t{kind}");
    for field in fields {
        line.push('\t');
        line.push_str(field);
    }
    Some(writeln!(file, "{line}").is_ok())
}

thread_local! {
    static EMBEDDED_GRAPHICS_HOST: std::cell::Cell<Option<EmbeddedGraphicsHost>> =
        const { std::cell::Cell::new(None) };
}

pub fn set_embedded_graphics_host(host: Option<EmbeddedGraphicsHost>) {
    EMBEDDED_GRAPHICS_HOST.with(|slot| slot.set(host));
}

fn embedded_graphics_host() -> Option<EmbeddedGraphicsHost> {
    EMBEDDED_GRAPHICS_HOST.with(|slot| slot.get())
}

// JIT string->C bridge for startup/asset extern calls.
// Compiled code passes `string` as its address words; the host reads the text in place and
// copies it into a NUL-terminated `const char*` for the C runtime.
/// # Safety
/// The path words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_gfx_load_sprite(
    data: *const u8,
    len: i32,
    length: *const i32,
    _char_length: *const i32,
    max_w: i32,
    max_h: i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let Some(path) = (unsafe { text_arg(data, len, length) }) else {
        eprintln!("gfx_load_sprite failed: invalid path text");
        return 0;
    };
    gfx_load_sprite_bytes(path, max_w, max_h)
}

fn gfx_load_sprite_bytes(path: &[u8], max_w: i32, max_h: i32) -> i32 {
    if asset_extern_seam_evidence_path().is_some() {
        return if record_asset_extern_seam_call(
            "load_sprite",
            &[
                asset_extern_seam_text_hex(path),
                max_w.to_string(),
                max_h.to_string(),
                "101".to_string(),
            ],
        ) == Some(true)
        {
            101
        } else {
            0
        };
    }
    let atlas_policy = {
        let path_text = String::from_utf8_lossy(path);
        u32::try_from(max_w)
            .ok()
            .zip(u32::try_from(max_h).ok())
            .map_or_else(HotRenderAtlasPolicy::default, |(width, height)| {
                hot_render_atlas_policy(&path_text, width, height)
            })
    };
    if let Some(host) = embedded_graphics_host() {
        return (host.load_sprite)(path, max_w, max_h);
    }
    let Ok(path) = bytes_to_cstring(path) else {
        eprintln!("gfx_load_sprite failed: path contains an interior NUL byte");
        return 0;
    };
    let api = match stasis_graphics_assets_api() {
        Ok(api) => api,
        Err(error) => {
            eprintln!("gfx_load_sprite failed: {error}");
            return 0;
        }
    };
    if let Some(address) = api.stasis_gfx_set_next_sprite_atlas_policy_v3 {
        #[cfg(windows)]
        let set_policy: extern "system" fn(i32, u64, u32, u64, u32, u32) =
            unsafe { std::mem::transmute(address) };
        #[cfg(not(windows))]
        let set_policy: extern "C" fn(i32, u64, u32, u64, u32, u32) =
            unsafe { std::mem::transmute(address) };
        set_policy(
            i32::from(atlas_policy.eligible),
            atlas_policy.group_id,
            atlas_policy.member_count,
            atlas_policy.logical_pixel_area,
            atlas_policy.max_logical_width,
            atlas_policy.max_logical_height,
        );
    }
    #[cfg(windows)]
    let callback: extern "system" fn(*const c_char, i32, i32) -> i32 =
        unsafe { std::mem::transmute(api.stasis_gfx_load_sprite) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(*const c_char, i32, i32) -> i32 =
        unsafe { std::mem::transmute(api.stasis_gfx_load_sprite) };
    let handle = callback(path.as_ptr(), max_w, max_h);
    if handle == 0 {
        eprintln!("gfx_load_sprite failed for {}", path.to_string_lossy());
    }
    handle
}

/// # Safety
/// The path words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_asset_request_sprite(
    data: *const u8,
    len: i32,
    length: *const i32,
    _char_length: *const i32,
    max_w: i32,
    max_h: i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let Some(path_bytes) = (unsafe { text_arg(data, len, length) }) else {
        return 0;
    };
    let atlas_policy = {
        let path_text = String::from_utf8_lossy(path_bytes);
        u32::try_from(max_w)
            .ok()
            .zip(u32::try_from(max_h).ok())
            .map_or_else(HotRenderAtlasPolicy::default, |(width, height)| {
                hot_render_atlas_policy(&path_text, width, height)
            })
    };
    let Ok(path) = bytes_to_cstring(path_bytes) else {
        return 0;
    };
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    if let Some(address) = api.stasis_asset_request_sprite_with_policy_v3 {
        #[cfg(windows)]
        let callback: extern "system" fn(
            *const c_char,
            i32,
            i32,
            i32,
            u64,
            u32,
            u64,
            u32,
            u32,
        ) -> i32 = unsafe { std::mem::transmute(address) };
        #[cfg(not(windows))]
        let callback: extern "C" fn(
            *const c_char,
            i32,
            i32,
            i32,
            u64,
            u32,
            u64,
            u32,
            u32,
        ) -> i32 = unsafe { std::mem::transmute(address) };
        return callback(
            path.as_ptr(),
            max_w,
            max_h,
            i32::from(atlas_policy.eligible),
            atlas_policy.group_id,
            atlas_policy.member_count,
            atlas_policy.logical_pixel_area,
            atlas_policy.max_logical_width,
            atlas_policy.max_logical_height,
        );
    }
    let Some(address) = api.stasis_asset_request_sprite else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(*const c_char, i32, i32) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(*const c_char, i32, i32) -> i32 =
        unsafe { std::mem::transmute(address) };
    callback(path.as_ptr(), max_w, max_h)
}

/// # Safety
/// The path words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_asset_request_audio(
    data: *const u8,
    len: i32,
    length: *const i32,
    _char_length: *const i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let Some(path) = (unsafe { text_arg(data, len, length) }) else {
        return 0;
    };
    let Ok(path) = bytes_to_cstring(path) else {
        return 0;
    };
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_asset_request_audio else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(*const c_char) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(*const c_char) -> i32 = unsafe { std::mem::transmute(address) };
    callback(path.as_ptr())
}

#[no_mangle]
pub extern "C" fn stasis_jit_asset_task_poll(task: i32) -> i32 {
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_asset_task_poll else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(address) };
    callback(task)
}

#[no_mangle]
pub extern "C" fn stasis_jit_asset_task_take_handle(task: i32) -> i32 {
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_asset_task_take_handle else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(address) };
    callback(task)
}

#[no_mangle]
pub extern "C" fn stasis_jit_asset_task_cancel(task: i32) {
    let Ok(api) = stasis_graphics_assets_api() else {
        return;
    };
    let Some(address) = api.stasis_asset_task_cancel else {
        return;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32) = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32) = unsafe { std::mem::transmute(address) };
    callback(task);
}

#[no_mangle]
pub extern "C" fn stasis_jit_gfx_release_sprite(handle: i32) {
    if let Some(host) = embedded_graphics_host() {
        (host.release_sprite)(handle);
        return;
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32) =
        unsafe { std::mem::transmute(api.stasis_gfx_release_sprite) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32) =
        unsafe { std::mem::transmute(api.stasis_gfx_release_sprite) };
    callback(handle);
}

#[no_mangle]
pub extern "C" fn stasis_jit_gfx_release_font(handle: i32) {
    if let Some(host) = embedded_graphics_host() {
        (host.release_font)(handle);
        return;
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32) =
        unsafe { std::mem::transmute(api.stasis_gfx_release_font) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32) = unsafe { std::mem::transmute(api.stasis_gfx_release_font) };
    callback(handle);
}

#[no_mangle]
pub extern "C" fn stasis_jit_font_status(handle: i32) -> i32 {
    const ASSET_STATE_NONE: i32 = 0;
    const ASSET_STATE_LOADED: i32 = 3;
    if asset_extern_seam_evidence_path().is_some() {
        let state = if handle > 0 {
            ASSET_STATE_LOADED
        } else {
            ASSET_STATE_NONE
        };
        return if record_asset_extern_seam_call(
            "font_status",
            &[handle.to_string(), state.to_string()],
        ) == Some(true)
        {
            state
        } else {
            ASSET_STATE_NONE
        };
    }
    if let Some(host) = embedded_graphics_host() {
        return (host.font_status)(handle);
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return unavailable_font_status(handle);
    };
    let Some(address) = api.stasis_font_status else {
        // The native load path is synchronous, but older runtime libraries do
        // not expose the status symbol. Report an explicit terminal state so a
        // consumer waiting for Loaded cannot stall forever on that ABI.
        return unavailable_font_status(handle);
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(address) };
    callback(handle)
}

fn unavailable_font_status(handle: i32) -> i32 {
    if handle > 0 {
        4
    } else {
        0
    }
}

fn configured_preference_storage_root() -> &'static Mutex<Option<PathBuf>> {
    static ROOT: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
    ROOT.get_or_init(|| Mutex::new(None))
}

#[cfg(not(windows))]
fn preference_storage_root() -> Option<PathBuf> {
    if let Some(root) = configured_preference_storage_root()
        .lock()
        .expect("preference storage root mutex poisoned")
        .clone()
    {
        return Some(root);
    }
    if let Some(root) = std::env::var_os("STASIS_STORAGE_DIR").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(root));
    }
    #[cfg(target_os = "macos")]
    {
        return std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .map(|root| root.join("Library/Application Support/StasisLang"));
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(root) = std::env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
            return Some(PathBuf::from(root).join("StasisLang"));
        }
        std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .map(|root| root.join(".local/share/StasisLang"))
    }
}

pub fn set_preference_storage_root(root: Option<PathBuf>) {
    *configured_preference_storage_root()
        .lock()
        .expect("preference storage root mutex poisoned") = root;
}

#[cfg(not(windows))]
fn preference_component_valid(value: &[u8]) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

#[cfg(not(windows))]
fn preference_path(scope: &[u8], key: &[u8], extension: &str) -> Option<PathBuf> {
    if !preference_component_valid(scope) || !preference_component_valid(key) {
        return None;
    }
    let scope = std::str::from_utf8(scope).ok()?;
    let key = std::str::from_utf8(key).ok()?;
    Some(
        preference_storage_root()?
            .join(scope)
            .join(format!("{key}.{extension}")),
    )
}

#[cfg(not(windows))]
fn portable_storage_load_i32(scope: &[u8], key: &[u8], fallback: i32) -> i32 {
    let Some(path) = preference_path(scope, key, "i32") else {
        return fallback;
    };
    let Ok(bytes) = std::fs::read(path) else {
        return fallback;
    };
    if bytes.len() > 63 {
        return fallback;
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return fallback;
    };
    text.trim().parse::<i32>().unwrap_or(fallback)
}

#[cfg(not(windows))]
fn portable_storage_save_i32(scope: &[u8], key: &[u8], value: i32) -> bool {
    let Some(path) = preference_path(scope, key, "i32") else {
        return false;
    };
    let Some(directory) = path.parent() else {
        return false;
    };
    if std::fs::create_dir_all(directory).is_err() {
        return false;
    }
    let temporary = path.with_extension("i32.tmp");
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&temporary)?;
        writeln!(file, "{value}")?;
        file.sync_all()?;
        std::fs::rename(&temporary, &path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
        return false;
    }
    true
}

fn printable_ascii(bytes: &[u8]) -> bool {
    bytes.iter().all(|byte| (32..=126).contains(byte))
}

/// Copies printable ASCII `bytes` into the output text buffer. The guest sets `.length`
/// from the returned count, so only the bytes are written.
///
/// # Safety
/// `data` points at `len` writable bytes.
unsafe fn write_jit_ascii_buffer(data: *mut u8, len: i32, capacity: i32, bytes: &[u8]) -> i32 {
    let Ok(capacity) = usize::try_from(capacity) else {
        return -1;
    };
    if bytes.len() > capacity
        || capacity > len as usize
        || !printable_ascii(bytes)
        || (!bytes.is_empty() && data.is_null())
    {
        return -1;
    }
    if !bytes.is_empty() {
        // SAFETY: `data` is non-null with `len >= bytes.len()` writable bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len()) };
    }
    bytes.len() as i32
}

/// # Safety
/// Every text or array argument must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_platform_service_submit(
    service: i32,
    action: i32,
    request_id: i32,
    key_data: *const u8,
    key_len: i32,
    key_length: *const i32,
    _key_char_length: *const i32,
    explicit_length: i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let Some(key) = (unsafe { text_arg(key_data, key_len, key_length) }) else {
        return -1;
    };
    let Ok(key_length_usize) = usize::try_from(explicit_length) else {
        return -1;
    };
    if key_length_usize == 0
        || key_length_usize > key.len()
        || !printable_ascii(&key[..key_length_usize])
    {
        return -1;
    }
    unsafe {
        stasis_platform_service_submit_native(
            service,
            action,
            request_id,
            key.as_ptr().cast::<c_char>(),
            explicit_length,
        )
    }
}

/// # Safety
/// Both output arrays must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_platform_service_poll(
    fields_data: *mut u8,
    fields_len: i32,
    _fields_length: *mut i32,
    _fields_char_length: *mut i32,
    out_field_capacity: i32,
    text_data: *mut u8,
    text_len: i32,
    text_length: *mut i32,
    text_char_length: *mut i32,
    out_text_capacity: i32,
) -> i32 {
    if out_field_capacity < 5
        || out_text_capacity <= 0
        || fields_len < out_field_capacity
        || text_len < out_text_capacity
    {
        return -1;
    }
    // SAFETY: forwarded from this function's contract.
    if !unsafe { write_text_out(text_data, text_len, text_length, text_char_length, &[], 0) } {
        return -1;
    }
    let mut response: NativePlatformServiceResponse = unsafe { std::mem::zeroed() };
    let result = unsafe { stasis_platform_service_poll_native(&mut response, out_text_capacity) };
    if result != 1 {
        return result;
    }
    // SAFETY: forwarded from this function's contract.
    let Some(fields) = (unsafe { array_arg_mut::<i32>(fields_data, fields_len) }) else {
        return -1;
    };
    fields[..5].copy_from_slice(&[
        response.service,
        response.action,
        response.request_id,
        response.status,
        response.value,
    ]);
    let text_bytes: Vec<u8> = response.text[..response.text_length.clamp(0, 512) as usize]
        .iter()
        .map(|byte| *byte as u8)
        .collect();
    // SAFETY: forwarded from this function's contract.
    if !unsafe {
        write_text_out(
            text_data,
            text_len,
            text_length,
            text_char_length,
            &text_bytes,
            response.text_char_length.max(0) as usize,
        )
    } {
        return -1;
    }
    1
}

#[cfg(not(windows))]
fn portable_storage_load_ascii(scope: &[u8], key: &[u8], capacity: i32) -> Option<Vec<u8>> {
    let path = preference_path(scope, key, "ascii")?;
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() > usize::try_from(capacity).ok()? || !printable_ascii(&bytes) {
        return None;
    }
    Some(bytes)
}

#[cfg(not(windows))]
fn portable_storage_save_ascii(scope: &[u8], key: &[u8], value: &[u8]) -> bool {
    if !printable_ascii(value) {
        return false;
    }
    let Some(path) = preference_path(scope, key, "ascii") else {
        return false;
    };
    let Some(directory) = path.parent() else {
        return false;
    };
    if std::fs::create_dir_all(directory).is_err() {
        return false;
    }
    let temporary = path.with_extension("ascii.tmp");
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(value)?;
        file.sync_all()?;
        std::fs::rename(&temporary, &path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
        return false;
    }
    true
}

/// # Safety
/// Every text or array argument must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_storage_load_ascii(
    scope_data: *const u8,
    scope_len: i32,
    scope_length: *const i32,
    _scope_char_length: *const i32,
    key_data: *const u8,
    key_len: i32,
    key_length: *const i32,
    _key_char_length: *const i32,
    out_data: *mut u8,
    out_len: i32,
    _out_length: *mut i32,
    _out_char_length: *mut i32,
    capacity: i32,
) -> i32 {
    if capacity <= 0 {
        return -1;
    }
    #[cfg(windows)]
    {
        // SAFETY: forwarded from this function's contract.
        let Some(scope) = (unsafe { text_arg(scope_data, scope_len, scope_length) }) else {
            return -1;
        };
        // SAFETY: forwarded from this function's contract.
        let Some(key) = (unsafe { text_arg(key_data, key_len, key_length) }) else {
            return -1;
        };
        let (Ok(scope), Ok(key)) = (bytes_to_cstring(scope), bytes_to_cstring(key)) else {
            return -1;
        };
        let Ok(api) = stasis_graphics_assets_api() else {
            return -1;
        };
        let Some(address) = api.stasis_storage_load_ascii else {
            return -1;
        };
        let mut bytes = vec![0_u8; capacity as usize];
        let callback: extern "system" fn(*const c_char, *const c_char, *mut c_char, i32) -> i32 =
            unsafe { std::mem::transmute(address) };
        let loaded = callback(
            scope.as_ptr(),
            key.as_ptr(),
            bytes.as_mut_ptr().cast::<c_char>(),
            capacity,
        );
        if loaded < 0 || loaded > capacity {
            return -1;
        }
        // SAFETY: forwarded from this function's contract.
        return unsafe {
            write_jit_ascii_buffer(out_data, out_len, capacity, &bytes[..loaded as usize])
        };
    }
    #[cfg(not(windows))]
    {
        // SAFETY: forwarded from this function's contract.
        let Some(scope) = (unsafe { text_arg(scope_data, scope_len, scope_length) }) else {
            return -1;
        };
        // SAFETY: forwarded from this function's contract.
        let Some(key) = (unsafe { text_arg(key_data, key_len, key_length) }) else {
            return -1;
        };
        let Some(bytes) = portable_storage_load_ascii(scope, key, capacity) else {
            return -1;
        };
        // SAFETY: forwarded from this function's contract.
        unsafe { write_jit_ascii_buffer(out_data, out_len, capacity, &bytes) }
    }
}

/// # Safety
/// Every text or array argument must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_storage_save_ascii(
    scope_data: *const u8,
    scope_len: i32,
    scope_length: *const i32,
    _scope_char_length: *const i32,
    key_data: *const u8,
    key_len: i32,
    key_length: *const i32,
    _key_char_length: *const i32,
    value_data: *const u8,
    value_len: i32,
    value_length: *const i32,
    _value_char_length: *const i32,
    length: i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let (Some(scope), Some(key), Some(value)) = (unsafe {
        (
            text_arg(scope_data, scope_len, scope_length),
            text_arg(key_data, key_len, key_length),
            text_arg(value_data, value_len, value_length),
        )
    }) else {
        return 0;
    };
    let Ok(length) = usize::try_from(length) else {
        return 0;
    };
    if length > value.len() || !printable_ascii(&value[..length]) {
        return 0;
    }
    #[cfg(windows)]
    {
        let (Ok(scope), Ok(key)) = (bytes_to_cstring(scope), bytes_to_cstring(key)) else {
            return 0;
        };
        let Ok(api) = stasis_graphics_assets_api() else {
            return 0;
        };
        let Some(address) = api.stasis_storage_save_ascii else {
            return 0;
        };
        let callback: extern "system" fn(*const c_char, *const c_char, *const c_char, i32) -> i32 =
            unsafe { std::mem::transmute(address) };
        return callback(
            scope.as_ptr(),
            key.as_ptr(),
            value.as_ptr().cast::<c_char>(),
            length as i32,
        );
    }
    #[cfg(not(windows))]
    {
        portable_storage_save_ascii(scope, key, &value[..length]) as i32
    }
}

/// # Safety
/// Every text or array argument must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_clipboard_load_ascii(
    out_data: *mut u8,
    out_len: i32,
    _out_length: *mut i32,
    _out_char_length: *mut i32,
    capacity: i32,
) -> i32 {
    if capacity <= 0 {
        return -1;
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return -1;
    };
    let Some(address) = api.stasis_clipboard_load_ascii else {
        return -1;
    };
    let mut bytes = vec![0_u8; capacity as usize];
    #[cfg(windows)]
    let callback: extern "system" fn(*mut c_char, i32) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(*mut c_char, i32) -> i32 = unsafe { std::mem::transmute(address) };
    let loaded = callback(bytes.as_mut_ptr().cast::<c_char>(), capacity);
    if loaded < 0 || loaded > capacity {
        return -1;
    }
    // SAFETY: forwarded from this function's contract.
    unsafe { write_jit_ascii_buffer(out_data, out_len, capacity, &bytes[..loaded as usize]) }
}

/// # Safety
/// Every text or array argument must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_clipboard_save_ascii(
    value_data: *const u8,
    value_len: i32,
    value_length: *const i32,
    _value_char_length: *const i32,
    length: i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let Some(value) = (unsafe { text_arg(value_data, value_len, value_length) }) else {
        return 0;
    };
    let Ok(length) = usize::try_from(length) else {
        return 0;
    };
    if length > value.len() || !printable_ascii(&value[..length]) {
        return 0;
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_clipboard_save_ascii else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(*const c_char, i32) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(*const c_char, i32) -> i32 =
        unsafe { std::mem::transmute(address) };
    callback(value.as_ptr().cast::<c_char>(), length as i32)
}

/// # Safety
/// Every text or array argument must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_storage_load_i32(
    scope_data: *const u8,
    scope_len: i32,
    scope_length: *const i32,
    _scope_char_length: *const i32,
    key_data: *const u8,
    key_len: i32,
    key_length: *const i32,
    _key_char_length: *const i32,
    fallback: i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let (Some(scope), Some(key)) = (unsafe {
        (
            text_arg(scope_data, scope_len, scope_length),
            text_arg(key_data, key_len, key_length),
        )
    }) else {
        return fallback;
    };
    #[cfg(windows)]
    {
        let (Ok(scope), Ok(key)) = (bytes_to_cstring(scope), bytes_to_cstring(key)) else {
            return fallback;
        };
        let Ok(api) = stasis_graphics_assets_api() else {
            return fallback;
        };
        let Some(address) = api.stasis_storage_load_i32 else {
            return fallback;
        };
        let callback: extern "system" fn(*const c_char, *const c_char, i32) -> i32 =
            unsafe { std::mem::transmute(address) };
        return callback(scope.as_ptr(), key.as_ptr(), fallback);
    }
    #[cfg(not(windows))]
    {
        portable_storage_load_i32(scope, key, fallback)
    }
}

/// # Safety
/// Every text or array argument must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_storage_save_i32(
    scope_data: *const u8,
    scope_len: i32,
    scope_length: *const i32,
    _scope_char_length: *const i32,
    key_data: *const u8,
    key_len: i32,
    key_length: *const i32,
    _key_char_length: *const i32,
    value: i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let (Some(scope), Some(key)) = (unsafe {
        (
            text_arg(scope_data, scope_len, scope_length),
            text_arg(key_data, key_len, key_length),
        )
    }) else {
        return 0;
    };
    #[cfg(windows)]
    {
        let (Ok(scope), Ok(key)) = (bytes_to_cstring(scope), bytes_to_cstring(key)) else {
            return 0;
        };
        let Ok(api) = stasis_graphics_assets_api() else {
            return 0;
        };
        let Some(address) = api.stasis_storage_save_i32 else {
            return 0;
        };
        let callback: extern "system" fn(*const c_char, *const c_char, i32) -> i32 =
            unsafe { std::mem::transmute(address) };
        return callback(scope.as_ptr(), key.as_ptr(), value);
    }
    #[cfg(not(windows))]
    {
        portable_storage_save_i32(scope, key, value) as i32
    }
}

/// # Safety
/// The text words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_gfx_dump_bmp(
    data: *const u8,
    len: i32,
    length: *const i32,
    _char_length: *const i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let Some(path) = (unsafe { text_arg(data, len, length) }) else {
        return 0;
    };
    if asset_extern_seam_evidence_path().is_some() {
        return if record_asset_extern_seam_call(
            "dump_bmp",
            &[asset_extern_seam_text_hex(path), "11".to_string()],
        ) == Some(true)
        {
            11
        } else {
            0
        };
    }
    let Ok(path) = bytes_to_cstring(path) else {
        return 0;
    };
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(*const c_char) -> i32 =
        unsafe { std::mem::transmute(api.stasis_gfx_dump_bmp) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(*const c_char) -> i32 =
        unsafe { std::mem::transmute(api.stasis_gfx_dump_bmp) };
    callback(path.as_ptr())
}

/// # Safety
/// The text words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_gfx_dump_png(
    data: *const u8,
    len: i32,
    length: *const i32,
    _char_length: *const i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let Some(path) = (unsafe { text_arg(data, len, length) }) else {
        return 0;
    };
    if asset_extern_seam_evidence_path().is_some() {
        return if record_asset_extern_seam_call(
            "dump_png",
            &[asset_extern_seam_text_hex(path), "12".to_string()],
        ) == Some(true)
        {
            12
        } else {
            0
        };
    }
    let Ok(path) = bytes_to_cstring(path) else {
        return 0;
    };
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_gfx_dump_png else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(*const c_char) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(*const c_char) -> i32 = unsafe { std::mem::transmute(address) };
    callback(path.as_ptr())
}

/// # Safety
/// The text words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_load_font(
    data: *const u8,
    len: i32,
    length: *const i32,
    _char_length: *const i32,
    size: i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let Some(path) = (unsafe { text_arg(data, len, length) }) else {
        return 0;
    };
    if asset_extern_seam_evidence_path().is_some() {
        return if record_asset_extern_seam_call(
            "load_font",
            &[
                asset_extern_seam_text_hex(path),
                size.to_string(),
                "202".to_string(),
            ],
        ) == Some(true)
        {
            202
        } else {
            0
        };
    }
    if let Some(host) = embedded_graphics_host() {
        return (host.load_font)(path, size);
    }
    let Ok(path) = bytes_to_cstring(path) else {
        return 0;
    };
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(*const c_char, i32) -> i32 =
        unsafe { std::mem::transmute(api.stasis_load_font) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(*const c_char, i32) -> i32 =
        unsafe { std::mem::transmute(api.stasis_load_font) };
    callback(path.as_ptr(), size)
}

/// # Safety
/// The text words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_measure_text(
    font: i32,
    data: *const u8,
    len: i32,
    length: *const i32,
    _char_length: *const i32,
) -> f32 {
    // SAFETY: forwarded from this function's contract.
    let Some(text) = (unsafe { text_arg(data, len, length) }) else {
        return 0.0;
    };
    if asset_extern_seam_evidence_path().is_some() {
        return if record_asset_extern_seam_call(
            "measure_text",
            &[
                font.to_string(),
                asset_extern_seam_text_hex(text),
                18.75_f32.to_bits().to_string(),
            ],
        ) == Some(true)
        {
            18.75
        } else {
            0.0
        };
    }
    if let Some(host) = embedded_graphics_host() {
        return (host.measure_text)(font, text);
    }
    let Ok(text) = bytes_to_cstring(text) else {
        return 0.0;
    };
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0.0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32, *const c_char) -> f32 =
        unsafe { std::mem::transmute(api.stasis_measure_text) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32, *const c_char) -> f32 =
        unsafe { std::mem::transmute(api.stasis_measure_text) };
    callback(font, text.as_ptr())
}

/// # Safety
/// The text words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_gfx_cache_text(
    font: i32,
    data: *const u8,
    len: i32,
    length: *const i32,
    _char_length: *const i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let Some(text) = (unsafe { utf8_text_arg(data, len, length) }) else {
        return 0;
    };
    cache_text_bytes(font, text)
}

fn cache_text_bytes(font: i32, text: &[u8]) -> i32 {
    if asset_extern_seam_evidence_path().is_some() {
        return if record_asset_extern_seam_call(
            "cache_text",
            &[
                font.to_string(),
                asset_extern_seam_text_hex(text),
                "303".to_string(),
            ],
        ) == Some(true)
        {
            303
        } else {
            0
        };
    }
    if let Some(host) = embedded_graphics_host() {
        return (host.cache_text)(font, text);
    }
    let Ok(text) = bytes_to_cstring(text) else {
        return 0;
    };
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32, *const c_char) -> i32 =
        unsafe { std::mem::transmute(api.stasis_gfx_cache_text) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32, *const c_char) -> i32 =
        unsafe { std::mem::transmute(api.stasis_gfx_cache_text) };
    callback(font, text.as_ptr())
}

fn replace_cached_text(run_handle: i32, font: i32, text: &[u8]) -> i32 {
    if asset_extern_seam_evidence_path().is_some() {
        let result = if std::str::from_utf8(text).is_ok() {
            404
        } else {
            0
        };
        return if record_asset_extern_seam_call(
            "replace_text",
            &[
                run_handle.to_string(),
                font.to_string(),
                asset_extern_seam_text_hex(text),
                result.to_string(),
            ],
        ) == Some(true)
        {
            result
        } else {
            0
        };
    }
    if let Some(host) = embedded_graphics_host() {
        return (host.replace_text)(run_handle, font, text);
    }
    let Ok(text) = bytes_to_cstring(text) else {
        return 0;
    };
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_gfx_replace_text else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32, i32, *const c_char) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32, i32, *const c_char) -> i32 =
        unsafe { std::mem::transmute(address) };
    callback(run_handle, font, text.as_ptr())
}

#[no_mangle]
pub extern "C" fn stasis_jit_gfx_poll_reload(handle: i32) -> i32 {
    if asset_extern_seam_evidence_path().is_some() {
        let result = i32::from(handle == 101);
        return if record_asset_extern_seam_call(
            "poll_reload",
            &[handle.to_string(), result.to_string()],
        ) == Some(true)
        {
            result
        } else {
            0
        };
    }
    if let Some(host) = embedded_graphics_host() {
        return (host.poll_reload)(handle);
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32) -> i32 =
        unsafe { std::mem::transmute(api.stasis_gfx_poll_reload) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32) -> i32 =
        unsafe { std::mem::transmute(api.stasis_gfx_poll_reload) };
    callback(handle)
}

#[no_mangle]
pub extern "C" fn stasis_jit_gfx_measure_text_cached(run_handle: i32) -> f32 {
    if asset_extern_seam_evidence_path().is_some() {
        return if record_asset_extern_seam_call(
            "measure_text_cached",
            &[run_handle.to_string(), 44.5_f32.to_bits().to_string()],
        ) == Some(true)
        {
            44.5
        } else {
            0.0
        };
    }
    if let Some(host) = embedded_graphics_host() {
        return (host.measure_text_cached)(run_handle);
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0.0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32) -> f32 =
        unsafe { std::mem::transmute(api.stasis_gfx_measure_text_cached) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32) -> f32 =
        unsafe { std::mem::transmute(api.stasis_gfx_measure_text_cached) };
    callback(run_handle)
}

#[no_mangle]
pub extern "C" fn stasis_jit_gfx_measure_text_cached_height(run_handle: i32) -> f32 {
    if asset_extern_seam_evidence_path().is_some() {
        return if record_asset_extern_seam_call(
            "measure_text_cached_height",
            &[run_handle.to_string(), 12.25_f32.to_bits().to_string()],
        ) == Some(true)
        {
            12.25
        } else {
            0.0
        };
    }
    if let Some(host) = embedded_graphics_host() {
        return (host.measure_text_cached_height)(run_handle);
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0.0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32) -> f32 =
        unsafe { std::mem::transmute(api.stasis_gfx_measure_text_cached_height) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32) -> f32 =
        unsafe { std::mem::transmute(api.stasis_gfx_measure_text_cached_height) };
    callback(run_handle)
}

fn struct_field_path_hash(base_hash: i32, suffix: &str) -> i32 {
    let mut hash = base_hash as u32;
    hash ^= u32::from(b'.');
    hash = hash.wrapping_mul(16_777_619);
    for byte in suffix.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    hash as i32
}

fn struct_view_i32_load(base: i32, index: i32, suffix: &str) -> i32 {
    if index < 0 {
        stasis_jit_global_i32_load(struct_field_path_hash(base, suffix))
    } else {
        stasis_jit_global_i32_array_load(base, global_path_hash(suffix), index)
    }
}

fn struct_view_i32_store(base: i32, index: i32, len: i32, suffix: &str, value: i32) {
    if index < 0 {
        stasis_jit_global_i32_store(struct_field_path_hash(base, suffix), value);
    } else if index < len {
        stasis_jit_global_i32_array_store(base, global_path_hash(suffix), index, value);
    }
}

fn struct_view_f32_store(base: i32, index: i32, len: i32, suffix: &str, value: f32) {
    if index < 0 {
        stasis_jit_global_f32_store(struct_field_path_hash(base, suffix), value);
    } else if index < len {
        stasis_jit_global_f32_array_store(base, global_path_hash(suffix), index, value);
    }
}

/// # Safety
/// The path words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_sprite_load_from(
    base: i32,
    index: i32,
    len: i32,
    path_data: *const u8,
    path_len: i32,
    path_length: *const i32,
    _path_char_length: *const i32,
    width: i32,
    height: i32,
) -> i32 {
    if width <= 0 || height <= 0 || (index >= 0 && index >= len) {
        return 0;
    }
    // SAFETY: forwarded from this function's contract.
    let Some(path) = (unsafe { text_arg(path_data, path_len, path_length) }) else {
        return 0;
    };
    let loaded_handle = gfx_load_sprite_bytes(path, width, height);
    if loaded_handle == 0 {
        return 0;
    }
    let old_handle = struct_view_i32_load(base, index, "sprite_ref");
    struct_view_i32_store(base, index, len, "sprite_ref", loaded_handle);
    struct_view_i32_store(base, index, len, "width", width);
    struct_view_i32_store(base, index, len, "height", height);
    if old_handle != 0 {
        stasis_jit_gfx_release_sprite(old_handle);
    }
    1
}

// ============================================================
// Sprites published from guest-painted pixels
// ============================================================

/// Pixel count of a publishable image, or None for an empty or oversized one.
fn published_pixel_count(width: i32, height: i32) -> Option<usize> {
    if width <= 0 || height <= 0 {
        return None;
    }
    usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)
}

/// Appends one packed 0xRRGGBBAA color as straight-alpha RGBA bytes.
fn push_packed_rgba(out: &mut Vec<u8>, color: i32) {
    out.extend_from_slice(&(color as u32).to_be_bytes());
}

/// Expands `width * height` palette indices from `indices[at..]` through
/// `palette` (packed 0xRRGGBBAA). Any index outside the palette fails the
/// whole image rather than guessing a color.
fn indexed_pixels_to_rgba(
    indices: &[u8],
    at: i32,
    width: i32,
    height: i32,
    palette: &[i32],
) -> Result<Vec<u8>, String> {
    let count = published_pixel_count(width, height)
        .ok_or_else(|| format!("image size {width}x{height} is not publishable"))?;
    let indices = usize::try_from(at)
        .ok()
        .and_then(|start| indices.get(start..start.checked_add(count)?))
        .ok_or_else(|| format!("indices need {count} bytes from index {at} inside the u8 array"))?;
    let mut rgba = Vec::with_capacity(count * 4);
    for &index in indices {
        let color = palette.get(usize::from(index)).ok_or_else(|| {
            format!(
                "palette index {index} is outside the {}-entry palette",
                palette.len()
            )
        })?;
        push_packed_rgba(&mut rgba, *color);
    }
    Ok(rgba)
}

fn packed_pixels_to_rgba(
    pixels: &[i32],
    at: i32,
    width: i32,
    height: i32,
) -> Result<Vec<u8>, String> {
    let count = published_pixel_count(width, height)
        .ok_or_else(|| format!("image size {width}x{height} is not publishable"))?;
    let pixels = usize::try_from(at)
        .ok()
        .and_then(|start| pixels.get(start..start.checked_add(count)?))
        .ok_or_else(|| {
            format!("pixels need {count} values from index {at} inside the i32 array")
        })?;
    let mut rgba = Vec::with_capacity(count * 4);
    for color in pixels {
        push_packed_rgba(&mut rgba, *color);
    }
    Ok(rgba)
}

fn create_sprite_rgba(rgba: &[u8], width: i32, height: i32) -> i32 {
    if let Some(host) = embedded_graphics_host() {
        return (host.create_sprite_rgba)(rgba, width, height);
    }
    let api = match stasis_graphics_assets_api() {
        Ok(api) => api,
        Err(error) => {
            eprintln!("sprite publish failed: {error}");
            return 0;
        }
    };
    let Some(address) = api.stasis_gfx_create_sprite_rgba else {
        eprintln!(
            "sprite publish failed: the graphics runtime has no stasis_gfx_create_sprite_rgba"
        );
        return 0;
    };
    #[cfg(windows)]
    let create: extern "system" fn(*const u8, i32, i32) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let create: extern "C" fn(*const u8, i32, i32) -> i32 = unsafe { std::mem::transmute(address) };
    create(rgba.as_ptr(), width, height)
}

/// Publishes RGBA bytes into the Sprite view, releasing the sprite it held.
fn publish_sprite_rgba(
    base: i32,
    index: i32,
    len: i32,
    rgba: Result<Vec<u8>, String>,
    width: i32,
    height: i32,
) -> i32 {
    if index >= 0 && index >= len {
        return 0;
    }
    let rgba = match rgba {
        Ok(rgba) => rgba,
        Err(error) => {
            eprintln!("sprite publish failed: {error}");
            return 0;
        }
    };
    let handle = create_sprite_rgba(&rgba, width, height);
    if handle == 0 {
        return 0;
    }
    let old_handle = struct_view_i32_load(base, index, "sprite_ref");
    struct_view_i32_store(base, index, len, "sprite_ref", handle);
    struct_view_i32_store(base, index, len, "width", width);
    struct_view_i32_store(base, index, len, "height", height);
    if old_handle != 0 {
        stasis_jit_gfx_release_sprite(old_handle);
    }
    1
}

/// Changes when the host lost the pixels of published sprites (it keeps no
/// copy), so the guest knows to publish them again. Hosts that never lose
/// them report a constant.
#[no_mangle]
pub extern "C" fn stasis_jit_gfx_published_generation() -> i32 {
    if let Some(host) = embedded_graphics_host() {
        return (host.published_generation)();
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 1;
    };
    let Some(address) = api.stasis_gfx_published_generation else {
        return 1;
    };
    #[cfg(windows)]
    let generation: extern "system" fn() -> i32 = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let generation: extern "C" fn() -> i32 = unsafe { std::mem::transmute(address) };
    generation()
}

/// # Safety
/// Every text or array argument must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_sprite_publish_indexed(
    base: i32,
    index: i32,
    len: i32,
    indices_data: *const u8,
    indices_len: i32,
    _indices_length: *const i32,
    _indices_char_length: *const i32,
    at: i32,
    width: i32,
    height: i32,
    palette_data: *const u8,
    palette_len: i32,
    _palette_length: *const i32,
    _palette_char_length: *const i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let (Some(indices), Some(palette)) = (unsafe {
        (
            array_arg::<u8>(indices_data, indices_len),
            array_arg::<i32>(palette_data, palette_len),
        )
    }) else {
        return 0;
    };
    let rgba = indexed_pixels_to_rgba(indices, at, width, height, palette);
    publish_sprite_rgba(base, index, len, rgba, width, height)
}

/// # Safety
/// Every text or array argument must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_sprite_publish_rgba(
    base: i32,
    index: i32,
    len: i32,
    pixels_data: *const u8,
    pixels_len: i32,
    _pixels_length: *const i32,
    _pixels_char_length: *const i32,
    at: i32,
    width: i32,
    height: i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let Some(pixels) = (unsafe { array_arg::<i32>(pixels_data, pixels_len) }) else {
        return 0;
    };
    let rgba = packed_pixels_to_rgba(pixels, at, width, height);
    publish_sprite_rgba(base, index, len, rgba, width, height)
}

/// # Safety
/// The text words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_text_run_load_from(
    base: i32,
    index: i32,
    len: i32,
    font: i32,
    text_data: *const u8,
    text_len: i32,
    text_length: *const i32,
    _text_char_length: *const i32,
) -> i32 {
    if font <= 0 || (index >= 0 && index >= len) {
        return 0;
    }
    // SAFETY: forwarded from this function's contract.
    let Some(text) = (unsafe { utf8_text_arg(text_data, text_len, text_length) }) else {
        return 0;
    };
    let loaded_handle = cache_text_bytes(font, text);
    if loaded_handle <= 0 {
        return 0;
    }
    struct_view_i32_store(base, index, len, "font", font);
    struct_view_i32_store(base, index, len, "handle", loaded_handle);
    struct_view_f32_store(
        base,
        index,
        len,
        "width",
        stasis_jit_gfx_measure_text_cached(loaded_handle),
    );
    struct_view_f32_store(
        base,
        index,
        len,
        "height",
        stasis_jit_gfx_measure_text_cached_height(loaded_handle),
    );
    1
}

/// # Safety
/// The text words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_text_run_replace_from(
    base: i32,
    index: i32,
    len: i32,
    font: i32,
    text_data: *const u8,
    text_len: i32,
    text_length: *const i32,
    _text_char_length: *const i32,
) -> i32 {
    if font <= 0 || (index >= 0 && index >= len) {
        return 0;
    }
    // SAFETY: forwarded from this function's contract.
    let Some(text) = (unsafe { text_arg(text_data, text_len, text_length) }) else {
        return 0;
    };
    let old_handle = struct_view_i32_load(base, index, "handle");
    let loaded_handle = replace_cached_text(old_handle, font, text);
    if loaded_handle <= 0 {
        return 0;
    }
    let width = stasis_jit_gfx_measure_text_cached(loaded_handle);
    let height = stasis_jit_gfx_measure_text_cached_height(loaded_handle);
    struct_view_i32_store(base, index, len, "font", font);
    struct_view_i32_store(base, index, len, "handle", loaded_handle);
    struct_view_f32_store(base, index, len, "width", width);
    struct_view_f32_store(base, index, len, "height", height);
    1
}

// AOT engine bundles may be linked and executed headlessly; keep this as a no-op so tests don't
// block on sleeps during deterministic quality-gate runs.
#[no_mangle]
pub extern "C" fn stasis_jit_sleep_ms(ms: i32) {
    let _ = ms;
}

// Runtime-compatible time APIs used by `extern function time()`/`time_us()` expansion.
fn recording_clock_us() -> Option<u64> {
    let fps = RECORDING_CLOCK_FPS.load(Ordering::Acquire);
    (fps != 0).then(|| {
        RECORDING_CLOCK_FRAME
            .load(Ordering::Acquire)
            .saturating_mul(1_000_000)
            / fps
    })
}

#[no_mangle]
pub extern "C" fn stasis_get_time_ms() -> i32 {
    if let Some(micros) = recording_clock_us() {
        return (micros / 1_000).min(i32::MAX as u64) as i32;
    }

    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => duration.as_millis() as i32,
        Err(_) => 0,
    }
}

#[no_mangle]
pub extern "C" fn stasis_get_time_us() -> i32 {
    if let Some(micros) = recording_clock_us() {
        return micros.min(i32::MAX as u64) as i32;
    }
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => duration.as_micros() as i32,
        Err(_) => 0,
    }
}

// Some stdlib externs use explicit `stasis_gfx_*` symbol names. Provide aliases so AOT bundles can
// link against the same shim layer used by the JIT runner.
/// # Safety
/// The text words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_gfx_cache_text(
    font: i32,
    data: *const u8,
    len: i32,
    length: *const i32,
    _char_length: *const i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    unsafe { stasis_jit_gfx_cache_text(font, data, len, length, _char_length) }
}

#[no_mangle]
pub extern "C" fn stasis_gfx_release_font(handle: i32) {
    stasis_jit_gfx_release_font(handle);
}

#[no_mangle]
pub extern "C" fn stasis_gfx_measure_text_cached(run_handle: i32) -> f32 {
    stasis_jit_gfx_measure_text_cached(run_handle)
}

#[no_mangle]
pub extern "C" fn stasis_gfx_measure_text_cached_height(run_handle: i32) -> f32 {
    stasis_jit_gfx_measure_text_cached_height(run_handle)
}

#[no_mangle]
pub extern "C" fn stasis_gfx_poll_reload(handle: i32) -> i32 {
    stasis_jit_gfx_poll_reload(handle)
}

#[no_mangle]
pub extern "C" fn stasis_jit_sin_fast(value: f32) -> f32 {
    value.sin()
}

#[no_mangle]
pub extern "C" fn stasis_jit_cos_fast(value: f32) -> f32 {
    value.cos()
}

fn jit_dispatch_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[no_mangle]
pub extern "C" fn stasis_jit_global_i32_load(path_hash: i32) -> i32 {
    {
        let table = registered_i32_ptrs();
        let guard = table
            .lock()
            .expect("registered i32 ptr table mutex poisoned");
        if let Some(ptr) = guard.get(&path_hash).copied() {
            // Safety: caller owns lifetime; this is a process-global registration.
            return unsafe { *(ptr as *mut i32) };
        }
    }
    let table = jit_i32_global_table();
    let guard = table.lock().expect("jit global table mutex poisoned");
    guard.get(&path_hash).copied().unwrap_or_default()
}

#[no_mangle]
pub extern "C" fn stasis_jit_global_i32_store(path_hash: i32, value: i32) {
    {
        let table = registered_i32_ptrs();
        let guard = table
            .lock()
            .expect("registered i32 ptr table mutex poisoned");
        if let Some(ptr) = guard.get(&path_hash).copied() {
            // Safety: caller owns lifetime; this is a process-global registration.
            unsafe { *(ptr as *mut i32) = value };
            return;
        }
    }
    let table = jit_i32_global_table();
    let mut guard = table.lock().expect("jit global table mutex poisoned");
    guard.insert(path_hash, value);
}

fn fnv1a_extend_u32(mut hash: u32, suffix: &[u8]) -> u32 {
    for byte in suffix {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16777619);
    }
    hash
}

fn jit_i32_slot_is_registered(path_hash: i32) -> bool {
    if registered_i32_ptrs()
        .lock()
        .expect("registered i32 ptr table mutex poisoned")
        .contains_key(&path_hash)
    {
        return true;
    }
    jit_i32_global_table()
        .lock()
        .expect("jit global table mutex poisoned")
        .contains_key(&path_hash)
}

fn jit_collection_runtime_metadata_is_registered(collection_hash: i32) -> bool {
    let max_length_hash = fnv1a_extend_u32(collection_hash as u32, b".max_length") as i32;
    jit_i32_slot_is_registered(max_length_hash)
}

fn stasis_meta_suffix_bytes(meta_kind: i32) -> Option<&'static [u8]> {
    // NOTE: These are intentionally hardcoded so Stasis can access collection header-like
    // fields (length/max_length/char_length) via a simple i32 handle (the base path hash)
    // without exposing negative indexing in Stasis source.
    match meta_kind {
        1 => Some(b".length"),
        2 => Some(b".max_length"),
        3 => Some(b".char_length"),
        _ => None,
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_collection_i32_load(collection_hash: i32, meta_kind: i32) -> i32 {
    let Some(suffix) = stasis_meta_suffix_bytes(meta_kind) else {
        return 0;
    };
    let derived = fnv1a_extend_u32(collection_hash as u32, suffix) as i32;
    if jit_i32_slot_is_registered(derived) {
        return stasis_jit_global_i32_load(derived);
    }
    let table = jit_string_literal_table();
    let guard = table
        .lock()
        .expect("jit string literal table mutex poisoned");
    let Some(text) = guard.get(&collection_hash) else {
        return 0;
    };
    match meta_kind {
        1 | 2 => i32::try_from(text.len()).unwrap_or(i32::MAX),
        3 => i32::try_from(text.chars().count()).unwrap_or(i32::MAX),
        _ => 0,
    }
}

#[no_mangle]
pub extern "C" fn stasis_jit_collection_i32_store(
    collection_hash: i32,
    meta_kind: i32,
    value: i32,
) {
    let Some(suffix) = stasis_meta_suffix_bytes(meta_kind) else {
        return;
    };
    let derived = fnv1a_extend_u32(collection_hash as u32, suffix) as i32;
    stasis_jit_global_i32_store(derived, value);
}

#[no_mangle]
pub extern "C" fn stasis_jit_global_f32_load(path_hash: i32) -> f32 {
    {
        let table = registered_f32_ptrs();
        let guard = table
            .lock()
            .expect("registered f32 ptr table mutex poisoned");
        if let Some(ptr) = guard.get(&path_hash).copied() {
            // Safety: caller owns lifetime; this is a process-global registration.
            return unsafe { *(ptr as *mut f32) };
        }
    }
    let table = jit_f32_global_table();
    let guard = table.lock().expect("jit global table mutex poisoned");
    guard.get(&path_hash).copied().unwrap_or_default()
}

#[no_mangle]
pub extern "C" fn stasis_jit_global_f32_store(path_hash: i32, value: f32) {
    {
        let table = registered_f32_ptrs();
        let guard = table
            .lock()
            .expect("registered f32 ptr table mutex poisoned");
        if let Some(ptr) = guard.get(&path_hash).copied() {
            // Safety: caller owns lifetime; this is a process-global registration.
            unsafe { *(ptr as *mut f32) = value };
            return;
        }
    }
    let table = jit_f32_global_table();
    let mut guard = table.lock().expect("jit global table mutex poisoned");
    guard.insert(path_hash, value);
}

#[no_mangle]
pub extern "C" fn stasis_jit_global_f64_load(path_hash: i32) -> f64 {
    {
        let table = registered_f64_ptrs();
        let guard = table
            .lock()
            .expect("registered f64 ptr table mutex poisoned");
        if let Some(ptr) = guard.get(&path_hash).copied() {
            // Safety: caller owns lifetime; this is a process-global registration.
            return unsafe { *(ptr as *mut f64) };
        }
    }
    let table = jit_f64_global_table();
    let guard = table.lock().expect("jit global table mutex poisoned");
    guard.get(&path_hash).copied().unwrap_or_default()
}

#[no_mangle]
pub extern "C" fn stasis_jit_global_f64_store(path_hash: i32, value: f64) {
    {
        let table = registered_f64_ptrs();
        let guard = table
            .lock()
            .expect("registered f64 ptr table mutex poisoned");
        if let Some(ptr) = guard.get(&path_hash).copied() {
            // Safety: caller owns lifetime; this is a process-global registration.
            unsafe { *(ptr as *mut f64) = value };
            return;
        }
    }
    let table = jit_f64_global_table();
    let mut guard = table.lock().expect("jit global table mutex poisoned");
    guard.insert(path_hash, value);
}

#[no_mangle]
pub extern "C" fn stasis_jit_global_i32_array_load(
    collection_hash: i32,
    field_hash: i32,
    index: i32,
) -> i32 {
    if index < 0 {
        return 0;
    }

    let idx = index as usize;
    {
        let table = registered_i32_arrays();
        let guard = table
            .lock()
            .expect("registered i32 array table mutex poisoned");
        if let Some((ptr, len)) = guard.get(&(collection_hash, field_hash)).copied() {
            if idx < len {
                // Safety: caller owns lifetime; this is a process-global registration.
                return unsafe { *((ptr as *mut i32).add(idx)) };
            }
            return 0;
        }
    }
    {
        let table = registered_u8_arrays();
        let guard = table
            .lock()
            .expect("registered u8 array table mutex poisoned");
        if let Some((ptr, len)) = guard.get(&(collection_hash, field_hash)).copied() {
            if idx < len {
                // Safety: caller owns lifetime; this is a process-global registration.
                return i32::from(unsafe { *((ptr as *mut u8).add(idx)) });
            }
            return 0;
        }
    }
    {
        let table = registered_u16_arrays();
        let guard = table
            .lock()
            .expect("registered u16 array table mutex poisoned");
        if let Some((ptr, len)) = guard.get(&(collection_hash, field_hash)).copied() {
            if idx < len {
                return i32::from(unsafe { *((ptr as *mut u16).add(idx)) });
            }
            return 0;
        }
    }
    let (runtime_value, runtime_array_exists) = {
        let table = jit_i32_array_global_table();
        let guard = table.lock().expect("jit global table mutex poisoned");
        (
            guard.get(&(collection_hash, field_hash, index)).copied(),
            guard.keys().any(|(collection, field, _)| {
                *collection == collection_hash && *field == field_hash
            }),
        )
    };
    if let Some(value) = runtime_value {
        return value;
    }
    if runtime_array_exists {
        return 0;
    }

    // A string literal is represented by its hash while lowering text-view
    // indexing. Registered/dynamic runtime arrays above must win when they
    // use the same hash; only an unbound byte view can fall back to the
    // literal table.
    if field_hash != 0 {
        return 0;
    }
    let table = jit_string_literal_table();
    let guard = table
        .lock()
        .expect("jit string literal table mutex poisoned");
    guard
        .get(&collection_hash)
        .and_then(|text| text.as_bytes().get(idx))
        .map(|byte| i32::from(*byte))
        .unwrap_or_default()
}

#[no_mangle]
pub extern "C" fn stasis_jit_global_i32_array_store(
    collection_hash: i32,
    field_hash: i32,
    index: i32,
    value: i32,
) {
    if index < 0 {
        return;
    }

    let idx = index as usize;
    {
        let table = registered_i32_arrays();
        let guard = table
            .lock()
            .expect("registered i32 array table mutex poisoned");
        if let Some((ptr, len)) = guard.get(&(collection_hash, field_hash)).copied() {
            if idx < len {
                // Safety: caller owns lifetime; this is a process-global registration.
                unsafe { *((ptr as *mut i32).add(idx)) = value };
            }
            return;
        }
    }
    {
        let table = registered_u8_arrays();
        let guard = table
            .lock()
            .expect("registered u8 array table mutex poisoned");
        if let Some((ptr, len)) = guard.get(&(collection_hash, field_hash)).copied() {
            if idx < len {
                // Safety: caller owns lifetime; this is a process-global registration.
                unsafe { *((ptr as *mut u8).add(idx)) = value as u8 };
            }
            return;
        }
    }
    {
        let table = registered_u16_arrays();
        let guard = table
            .lock()
            .expect("registered u16 array table mutex poisoned");
        if let Some((ptr, len)) = guard.get(&(collection_hash, field_hash)).copied() {
            if idx < len {
                unsafe { *((ptr as *mut u16).add(idx)) = value as u16 };
            }
            return;
        }
    }
    let table = jit_i32_array_global_table();
    let mut guard = table.lock().expect("jit global table mutex poisoned");
    guard.insert((collection_hash, field_hash, index), value);
}

#[no_mangle]
pub extern "C" fn stasis_jit_global_f32_array_load(
    collection_hash: i32,
    field_hash: i32,
    index: i32,
) -> f32 {
    if index < 0 {
        return 0.0;
    }

    let idx = index as usize;
    {
        let table = registered_f32_arrays();
        let guard = table
            .lock()
            .expect("registered f32 array table mutex poisoned");
        if let Some((ptr, len)) = guard.get(&(collection_hash, field_hash)).copied() {
            if idx < len {
                // Safety: caller owns lifetime; this is a process-global registration.
                return unsafe { *((ptr as *mut f32).add(idx)) };
            }
            return 0.0;
        }
    }
    let table = jit_f32_array_global_table();
    let guard = table.lock().expect("jit global table mutex poisoned");
    guard
        .get(&(collection_hash, field_hash, index))
        .copied()
        .unwrap_or_default()
}

#[no_mangle]
pub extern "C" fn stasis_jit_global_f32_array_store(
    collection_hash: i32,
    field_hash: i32,
    index: i32,
    value: f32,
) {
    if index < 0 {
        return;
    }

    let idx = index as usize;
    {
        let table = registered_f32_arrays();
        let guard = table
            .lock()
            .expect("registered f32 array table mutex poisoned");
        if let Some((ptr, len)) = guard.get(&(collection_hash, field_hash)).copied() {
            if idx < len {
                // Safety: caller owns lifetime; this is a process-global registration.
                unsafe { *((ptr as *mut f32).add(idx)) = value };
            }
            return;
        }
    }
    let table = jit_f32_array_global_table();
    let mut guard = table.lock().expect("jit global table mutex poisoned");
    guard.insert((collection_hash, field_hash, index), value);
}

#[no_mangle]
pub extern "C" fn stasis_jit_global_f64_array_load(
    collection_hash: i32,
    field_hash: i32,
    index: i32,
) -> f64 {
    if index < 0 {
        return 0.0;
    }

    let idx = index as usize;
    {
        let table = registered_f64_arrays();
        let guard = table
            .lock()
            .expect("registered f64 array table mutex poisoned");
        if let Some((ptr, len)) = guard.get(&(collection_hash, field_hash)).copied() {
            if idx < len {
                // Safety: caller owns lifetime; this is a process-global registration.
                return unsafe { *((ptr as *mut f64).add(idx)) };
            }
            return 0.0;
        }
    }
    let table = jit_f64_array_global_table();
    let guard = table.lock().expect("jit global table mutex poisoned");
    guard
        .get(&(collection_hash, field_hash, index))
        .copied()
        .unwrap_or_default()
}

#[no_mangle]
pub extern "C" fn stasis_jit_global_f64_array_store(
    collection_hash: i32,
    field_hash: i32,
    index: i32,
    value: f64,
) {
    if index < 0 {
        return;
    }

    let idx = index as usize;
    {
        let table = registered_f64_arrays();
        let guard = table
            .lock()
            .expect("registered f64 array table mutex poisoned");
        if let Some((ptr, len)) = guard.get(&(collection_hash, field_hash)).copied() {
            if idx < len {
                // Safety: caller owns lifetime; this is a process-global registration.
                unsafe { *((ptr as *mut f64).add(idx)) = value };
            }
            return;
        }
    }
    let table = jit_f64_array_global_table();
    let mut guard = table.lock().expect("jit global table mutex poisoned");
    guard.insert((collection_hash, field_hash, index), value);
}

pub fn clear_jit_i32_global_table() {
    let table = jit_i32_global_table();
    let mut guard = table.lock().expect("jit global table mutex poisoned");
    guard.clear();
    for value in owned_i32_scalars()
        .lock()
        .expect("owned i32 scalar table mutex poisoned")
        .values_mut()
    {
        **value = 0;
    }
}

pub fn clear_jit_f32_global_table() {
    let table = jit_f32_global_table();
    let mut guard = table.lock().expect("jit global table mutex poisoned");
    guard.clear();
    for value in owned_f32_scalars()
        .lock()
        .expect("owned f32 scalar table mutex poisoned")
        .values_mut()
    {
        **value = 0.0;
    }
}

pub fn clear_jit_f64_global_table() {
    let table = jit_f64_global_table();
    let mut guard = table.lock().expect("jit global table mutex poisoned");
    guard.clear();
    for value in owned_f64_scalars()
        .lock()
        .expect("owned f64 scalar table mutex poisoned")
        .values_mut()
    {
        **value = 0.0;
    }
}

pub fn clear_jit_i32_array_global_table() {
    let table = jit_i32_array_global_table();
    let mut guard = table.lock().expect("jit global table mutex poisoned");
    guard.clear();
    for values in owned_i32_arrays()
        .lock()
        .expect("owned i32 array table mutex poisoned")
        .values_mut()
    {
        values.fill(0);
    }
}

pub fn clear_jit_f32_array_global_table() {
    let table = jit_f32_array_global_table();
    let mut guard = table.lock().expect("jit global table mutex poisoned");
    guard.clear();
    for values in owned_f32_arrays()
        .lock()
        .expect("owned f32 array table mutex poisoned")
        .values_mut()
    {
        values.fill(0.0);
    }
}

pub fn clear_jit_f64_array_global_table() {
    let table = jit_f64_array_global_table();
    let mut guard = table.lock().expect("jit global table mutex poisoned");
    guard.clear();
    for values in owned_f64_arrays()
        .lock()
        .expect("owned f64 array table mutex poisoned")
        .values_mut()
    {
        values.fill(0.0);
    }
}

/// Copies `count` elements of `src[src_index..]` to `dst[dst_index..]`. Reads past the source
/// yield zero and writes past the destination are dropped; the copy is overlap-safe.
///
/// # Safety
/// `src` points at `src_len` readable and `dst` at `dst_len` writable elements of `T`.
unsafe fn copy_array_elements<T: Copy + Default>(
    dst_data: *mut u8,
    dst_len: i32,
    dst_index: i32,
    src_data: *const u8,
    src_len: i32,
    src_index: i32,
    count: i32,
) {
    if count <= 0 || dst_len <= 0 {
        return;
    }
    let dst = dst_data.cast::<T>();
    let src = src_data.cast::<T>();
    if dst.is_null() || !dst.is_aligned() {
        return;
    }
    let (count, dst_index, src_index) =
        (i64::from(count), i64::from(dst_index), i64::from(src_index));
    // Offsets `k` in `0..count` whose destination exists, and of those, whose source exists.
    let write_low = (-dst_index).max(0);
    let write_high = count.min(i64::from(dst_len) - dst_index);
    if write_low >= write_high {
        return;
    }
    let source_ok = src_len > 0 && !src.is_null() && src.is_aligned();
    let (read_low, read_high) = if source_ok {
        (
            write_low.max(-src_index),
            write_high.min(i64::from(src_len) - src_index),
        )
    } else {
        (0, 0)
    };
    // The bounds above keep every index inside its array, so these casts cannot wrap.
    let at = |base: i64, offset: i64| (base + offset) as usize;
    if read_low < read_high {
        // SAFETY: both ranges lie inside the arrays the caller guarantees; `copy` allows overlap.
        unsafe {
            std::ptr::copy(
                src.add(at(src_index, read_low)),
                dst.add(at(dst_index, read_low)),
                (read_high - read_low) as usize,
            );
        }
    }
    for offset in
        (write_low..write_high).filter(|offset| *offset < read_low || *offset >= read_high)
    {
        // SAFETY: `offset` is inside the destination range computed above.
        unsafe { dst.add(at(dst_index, offset)).write(T::default()) };
    }
}

/// # Safety
/// Both arrays must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_sys_memcpy_u8(
    dst_data: *mut u8,
    dst_len: i32,
    _dst_length: *mut i32,
    _dst_char_length: *mut i32,
    dst_index: i32,
    src_data: *const u8,
    src_len: i32,
    _src_length: *const i32,
    _src_char_length: *const i32,
    src_index: i32,
    count: i32,
) {
    // SAFETY: forwarded from this function's contract.
    unsafe {
        copy_array_elements::<u8>(
            dst_data, dst_len, dst_index, src_data, src_len, src_index, count,
        )
    }
}

/// # Safety
/// Both arrays must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_sys_memcpy_i32(
    dst_data: *mut u8,
    dst_len: i32,
    _dst_length: *mut i32,
    _dst_char_length: *mut i32,
    dst_index: i32,
    src_data: *const u8,
    src_len: i32,
    _src_length: *const i32,
    _src_char_length: *const i32,
    src_index: i32,
    count: i32,
) {
    // SAFETY: forwarded from this function's contract.
    unsafe {
        copy_array_elements::<i32>(
            dst_data, dst_len, dst_index, src_data, src_len, src_index, count,
        )
    }
}

/// # Safety
/// Both arrays must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_sys_memcpy_f32(
    dst_data: *mut u8,
    dst_len: i32,
    _dst_length: *mut i32,
    _dst_char_length: *mut i32,
    dst_index: i32,
    src_data: *const u8,
    src_len: i32,
    _src_length: *const i32,
    _src_char_length: *const i32,
    src_index: i32,
    count: i32,
) {
    // SAFETY: forwarded from this function's contract.
    unsafe {
        copy_array_elements::<f32>(
            dst_data, dst_len, dst_index, src_data, src_len, src_index, count,
        )
    }
}

/// # Safety
/// Both arrays must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_sys_memmove_u8(
    dst_data: *mut u8,
    dst_len: i32,
    dst_length: *mut i32,
    dst_char_length: *mut i32,
    dst_index: i32,
    src_data: *const u8,
    src_len: i32,
    src_length: *const i32,
    src_char_length: *const i32,
    src_index: i32,
    count: i32,
) {
    // SAFETY: forwarded from this function's contract.
    unsafe {
        stasis_jit_sys_memcpy_u8(
            dst_data,
            dst_len,
            dst_length,
            dst_char_length,
            dst_index,
            src_data,
            src_len,
            src_length,
            src_char_length,
            src_index,
            count,
        )
    }
}

/// # Safety
/// Both arrays must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_sys_memmove_i32(
    dst_data: *mut u8,
    dst_len: i32,
    dst_length: *mut i32,
    dst_char_length: *mut i32,
    dst_index: i32,
    src_data: *const u8,
    src_len: i32,
    src_length: *const i32,
    src_char_length: *const i32,
    src_index: i32,
    count: i32,
) {
    // SAFETY: forwarded from this function's contract.
    unsafe {
        stasis_jit_sys_memcpy_i32(
            dst_data,
            dst_len,
            dst_length,
            dst_char_length,
            dst_index,
            src_data,
            src_len,
            src_length,
            src_char_length,
            src_index,
            count,
        )
    }
}

/// # Safety
/// Both arrays must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_sys_memmove_f32(
    dst_data: *mut u8,
    dst_len: i32,
    dst_length: *mut i32,
    dst_char_length: *mut i32,
    dst_index: i32,
    src_data: *const u8,
    src_len: i32,
    src_length: *const i32,
    src_char_length: *const i32,
    src_index: i32,
    count: i32,
) {
    // SAFETY: forwarded from this function's contract.
    unsafe {
        stasis_jit_sys_memcpy_f32(
            dst_data,
            dst_len,
            dst_length,
            dst_char_length,
            dst_index,
            src_data,
            src_len,
            src_length,
            src_char_length,
            src_index,
            count,
        )
    }
}

// ============================================================
// Bulk byte operations over `u8` arrays
// ============================================================

/// The address of `data[at..at + count]` inside a `len`-byte array. A range outside the array
/// is fatal before any byte is touched.
fn byte_range(data: *mut u8, len: i32, at: i32, count: i32) -> (*mut u8, usize) {
    let range = (|| {
        let start = usize::try_from(at).ok()?;
        let count = usize::try_from(count).ok()?;
        let fits = start.checked_add(count)? <= usize::try_from(len).ok()?;
        (fits && (count == 0 || !data.is_null())).then_some((start, count))
    })();
    let Some((start, count)) = range else {
        eprintln!(
            "stasis: fatal: bulk byte operation needs a range inside a byte array (index {at}, count {count})"
        );
        std::process::abort();
    };
    // SAFETY: `start <= len` was checked, so the offset stays inside (or one past) the array.
    (unsafe { data.add(start) }, count)
}

fn with_byte_range<R>(
    data: *mut u8,
    len: i32,
    at: i32,
    count: i32,
    operation: impl FnOnce(&mut [u8]) -> R,
) -> R {
    let (start, count) = byte_range(data, len, at, count);
    // SAFETY: the range was checked against the array and the caller guarantees the array is
    // live and unaliased for the call.
    let bytes = unsafe { std::slice::from_raw_parts_mut(start, count) };
    operation(bytes)
}

/// Absolute index of a position found inside a checked range, or -1.
fn global_byte_index(at: i32, position: Option<usize>) -> i32 {
    position.map_or(-1, |offset| at + offset as i32)
}

/// # Safety
/// The array must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_sys_index_of_u8(
    data: *mut u8,
    len: i32,
    _length: *mut i32,
    _char_length: *mut i32,
    at: i32,
    count: i32,
    value: i32,
) -> i32 {
    with_byte_range(data, len, at, count, |bytes| {
        // A plain `position` stops at the first match one byte at a time, so
        // skip whole blocks that hold no match first.
        let needle = value as u8;
        let skipped = bytes
            .chunks_exact(32)
            .take_while(|block| block.iter().fold(true, |none, &b| none & (b != needle)))
            .count()
            * 32;
        let position = bytes[skipped..].iter().position(|&b| b == needle);
        global_byte_index(at, position.map(|offset| skipped + offset))
    })
}

/// # Safety
/// The array must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_sys_index_of_non_ascii_u8(
    data: *mut u8,
    len: i32,
    _length: *mut i32,
    _char_length: *mut i32,
    at: i32,
    count: i32,
) -> i32 {
    with_byte_range(data, len, at, count, |bytes| {
        let skipped = bytes
            .chunks_exact(32)
            .take_while(|block| block.iter().fold(0, |all, &b| all | b) < 128)
            .count()
            * 32;
        let position = bytes[skipped..].iter().position(|&b| b >= 128);
        global_byte_index(at, position.map(|offset| skipped + offset))
    })
}

/// # Safety
/// Both arrays must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_sys_copy_u8(
    dst_data: *mut u8,
    dst_len: i32,
    _dst_length: *mut i32,
    _dst_char_length: *mut i32,
    at: i32,
    src_data: *const u8,
    src_len: i32,
    _src_length: *const i32,
    _src_char_length: *const i32,
    src_at: i32,
    count: i32,
) {
    // Both ranges are checked before anything is written.
    let (to, length) = byte_range(dst_data, dst_len, at, count);
    let (from, _) = byte_range(src_data.cast_mut(), src_len, src_at, count);
    // SAFETY: both ranges were checked; `ptr::copy` allows them to overlap.
    unsafe { std::ptr::copy(from, to, length) };
}

/// # Safety
/// The array must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_sys_fill_u8(
    data: *mut u8,
    len: i32,
    _length: *mut i32,
    _char_length: *mut i32,
    at: i32,
    count: i32,
    value: i32,
) {
    with_byte_range(data, len, at, count, |bytes| bytes.fill(value as u8));
}

// ============================================================
// Audio host API (JIT extern call bridge)
// ============================================================

#[repr(C)]
#[derive(Clone, Copy)]
pub struct StasisAudioHostApi {
    pub init: Option<extern "C" fn(i32, i32, i32) -> i32>,
    pub shutdown: Option<extern "C" fn()>,
    pub is_available: Option<extern "C" fn() -> i32>,
    pub get_sample_rate: Option<extern "C" fn() -> i32>,
    pub get_channels: Option<extern "C" fn() -> i32>,
    pub get_queued_frames: Option<extern "C" fn() -> i32>,
    pub get_underruns: Option<extern "C" fn() -> i32>,
    pub push_f32_interleaved: Option<extern "C" fn(*const f32, i32) -> i32>,
    pub load_wav: Option<extern "C" fn(*const c_char) -> i32>,
    pub release: Option<extern "C" fn(i32)>,
    pub play: Option<extern "C" fn(i32, i32, f32, f32) -> i32>,
    pub stop: Option<extern "C" fn(i32)>,
    pub voice_is_playing: Option<extern "C" fn(i32) -> i32>,
    pub voice_set_paused: Option<extern "C" fn(i32, i32)>,
    pub voice_set_volume_pan: Option<extern "C" fn(i32, f32, f32)>,
    pub load_music: Option<extern "C" fn(*const c_char) -> i32>,
    pub load_effect: Option<extern "C" fn(*const c_char) -> i32>,
    pub play_music: Option<extern "C" fn(i32, i32, f32) -> i32>,
    pub stop_music: Option<extern "C" fn(i32)>,
    pub pause_music: Option<extern "C" fn(i32, i32)>,
    pub set_music_volume: Option<extern "C" fn(i32, f32)>,
    pub play_effect: Option<extern "C" fn(i32, f32) -> i32>,
}

static AUDIO_HOST_API: OnceLock<Mutex<Option<StasisAudioHostApi>>> = OnceLock::new();

fn current_audio_host_api() -> Option<StasisAudioHostApi> {
    *AUDIO_HOST_API
        .get_or_init(|| Mutex::new(None))
        .lock()
        .expect("audio host API mutex poisoned")
}

pub fn install_audio_host_api(api: Option<StasisAudioHostApi>) {
    *AUDIO_HOST_API
        .get_or_init(|| Mutex::new(None))
        .lock()
        .expect("audio host API mutex poisoned") = api;
}

fn invoke_audio_host_path(
    path: &[u8],
    callback: Option<extern "C" fn(*const c_char) -> i32>,
) -> Option<i32> {
    let callback = callback?;
    let Ok(path) = bytes_to_cstring(path) else {
        return Some(0);
    };
    Some(callback(path.as_ptr()))
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_init(
    sample_rate: i32,
    channels: i32,
    target_latency_frames: i32,
) -> i32 {
    if let Some(init) = current_audio_host_api().and_then(|api| api.init) {
        return init(sample_rate, channels, target_latency_frames);
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_audio_init else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32, i32, i32) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32, i32, i32) -> i32 = unsafe { std::mem::transmute(address) };
    callback(sample_rate, channels, target_latency_frames)
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_shutdown() {
    if let Some(shutdown) = current_audio_host_api().and_then(|api| api.shutdown) {
        shutdown();
        return;
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return;
    };
    let Some(address) = api.stasis_audio_shutdown else {
        return;
    };
    #[cfg(windows)]
    let callback: extern "system" fn() = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn() = unsafe { std::mem::transmute(address) };
    callback();
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_is_available() -> i32 {
    if let Some(available) = current_audio_host_api().and_then(|api| api.is_available) {
        return available();
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_audio_is_available else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn() -> i32 = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn() -> i32 = unsafe { std::mem::transmute(address) };
    callback()
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_get_sample_rate() -> i32 {
    if let Some(get) = current_audio_host_api().and_then(|api| api.get_sample_rate) {
        return get();
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_audio_get_sample_rate else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn() -> i32 = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn() -> i32 = unsafe { std::mem::transmute(address) };
    callback()
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_get_channels() -> i32 {
    if let Some(get) = current_audio_host_api().and_then(|api| api.get_channels) {
        return get();
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_audio_get_channels else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn() -> i32 = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn() -> i32 = unsafe { std::mem::transmute(address) };
    callback()
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_get_queued_frames() -> i32 {
    if let Some(get) = current_audio_host_api().and_then(|api| api.get_queued_frames) {
        return get();
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_audio_get_queued_frames else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn() -> i32 = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn() -> i32 = unsafe { std::mem::transmute(address) };
    callback()
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_get_underruns() -> i32 {
    if let Some(get) = current_audio_host_api().and_then(|api| api.get_underruns) {
        return get();
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_audio_get_underruns else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn() -> i32 = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn() -> i32 = unsafe { std::mem::transmute(address) };
    callback()
}

fn with_jit_audio_f32_interleaved(
    samples: &[f32],
    frame_count: i32,
    channels: i32,
    push: impl FnOnce(*const f32, i32) -> i32,
) -> i32 {
    if frame_count <= 0 || channels <= 0 {
        return 0;
    }
    let Some(sample_count) = frame_count.checked_mul(channels) else {
        return 0;
    };
    if samples.len() < sample_count as usize {
        return 0;
    }
    push(samples.as_ptr(), frame_count)
}

/// # Safety
/// The sample array must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_audio_push_f32_interleaved(
    samples_data: *const u8,
    samples_len: i32,
    _samples_length: *const i32,
    _samples_char_length: *const i32,
    frame_count: i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let Some(samples) = (unsafe { array_arg::<f32>(samples_data, samples_len) }) else {
        return 0;
    };
    if let Some(host) = current_audio_host_api() {
        let Some(push) = host.push_f32_interleaved else {
            return 0;
        };
        let channels = host.get_channels.map(|get| get()).unwrap_or(0);
        return with_jit_audio_f32_interleaved(samples, frame_count, channels, |values, frames| {
            push(values, frames)
        });
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_audio_push_f32_interleaved else {
        return 0;
    };
    let channels = stasis_jit_audio_get_channels();
    #[cfg(windows)]
    let callback: extern "system" fn(*const f32, i32) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(*const f32, i32) -> i32 = unsafe { std::mem::transmute(address) };
    with_jit_audio_f32_interleaved(samples, frame_count, channels, |values, frames| {
        callback(values, frames)
    })
}

/// # Safety
/// The path words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_audio_load_wav(
    data: *const u8,
    len: i32,
    length: *const i32,
    _char_length: *const i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let Some(path) = (unsafe { text_arg(data, len, length) }) else {
        return 0;
    };
    if let Some(result) =
        invoke_audio_host_path(path, current_audio_host_api().and_then(|api| api.load_wav))
    {
        return result;
    }
    let Ok(path) = bytes_to_cstring(path) else {
        return 0;
    };
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_audio_load_wav else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(*const c_char) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(*const c_char) -> i32 = unsafe { std::mem::transmute(address) };
    callback(path.as_ptr())
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_release(asset_handle: i32) {
    if let Some(release) = current_audio_host_api().and_then(|api| api.release) {
        release(asset_handle);
        return;
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return;
    };
    let Some(address) = api.stasis_audio_release else {
        return;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32) = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32) = unsafe { std::mem::transmute(address) };
    callback(asset_handle);
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_play(
    asset_handle: i32,
    looped: i32,
    volume: f32,
    pan: f32,
) -> i32 {
    if let Some(play) = current_audio_host_api().and_then(|api| api.play) {
        return play(asset_handle, looped, volume, pan);
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_audio_play else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32, i32, f32, f32) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32, i32, f32, f32) -> i32 =
        unsafe { std::mem::transmute(address) };
    callback(asset_handle, looped, volume, pan)
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_stop(voice_handle: i32) {
    if let Some(stop) = current_audio_host_api().and_then(|api| api.stop) {
        stop(voice_handle);
        return;
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return;
    };
    let Some(address) = api.stasis_audio_stop else {
        return;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32) = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32) = unsafe { std::mem::transmute(address) };
    callback(voice_handle);
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_voice_is_playing(voice_handle: i32) -> i32 {
    if let Some(is_playing) = current_audio_host_api().and_then(|api| api.voice_is_playing) {
        return is_playing(voice_handle);
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_audio_voice_is_playing else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(address) };
    callback(voice_handle)
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_voice_set_paused(voice_handle: i32, paused: i32) {
    if let Some(set_paused) = current_audio_host_api().and_then(|api| api.voice_set_paused) {
        set_paused(voice_handle, paused);
        return;
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return;
    };
    let Some(address) = api.stasis_audio_voice_set_paused else {
        return;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32, i32) = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32, i32) = unsafe { std::mem::transmute(address) };
    callback(voice_handle, paused);
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_voice_set_volume_pan(voice_handle: i32, volume: f32, pan: f32) {
    if let Some(set_volume_pan) = current_audio_host_api().and_then(|api| api.voice_set_volume_pan)
    {
        set_volume_pan(voice_handle, volume, pan);
        return;
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return;
    };
    let Some(address) = api.stasis_audio_voice_set_volume_pan else {
        return;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32, f32, f32) = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32, f32, f32) = unsafe { std::mem::transmute(address) };
    callback(voice_handle, volume, pan);
}

/// # Safety
/// The path words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_audio_load_music(
    data: *const u8,
    len: i32,
    length: *const i32,
    _char_length: *const i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let Some(path) = (unsafe { text_arg(data, len, length) }) else {
        return 0;
    };
    if let Some(result) = invoke_audio_host_path(
        path,
        current_audio_host_api().and_then(|api| api.load_music),
    ) {
        return result;
    }
    let Ok(path) = bytes_to_cstring(path) else {
        return 0;
    };
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_audio_load_music else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(*const c_char) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(*const c_char) -> i32 = unsafe { std::mem::transmute(address) };
    callback(path.as_ptr())
}

/// # Safety
/// The path words must satisfy the host extern array contract
/// (`docs/host_extern_arrays.md`) for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn stasis_jit_audio_load_effect(
    data: *const u8,
    len: i32,
    length: *const i32,
    _char_length: *const i32,
) -> i32 {
    // SAFETY: forwarded from this function's contract.
    let Some(path) = (unsafe { text_arg(data, len, length) }) else {
        return 0;
    };
    if let Some(result) = invoke_audio_host_path(
        path,
        current_audio_host_api().and_then(|api| api.load_effect),
    ) {
        return result;
    }
    let Ok(path) = bytes_to_cstring(path) else {
        return 0;
    };
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_audio_load_effect else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(*const c_char) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(*const c_char) -> i32 = unsafe { std::mem::transmute(address) };
    callback(path.as_ptr())
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_play_music(asset_handle: i32, looped: i32, volume: f32) -> i32 {
    if let Some(play_music) = current_audio_host_api().and_then(|api| api.play_music) {
        return play_music(asset_handle, looped, volume);
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_audio_play_music else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32, i32, f32) -> i32 =
        unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32, i32, f32) -> i32 = unsafe { std::mem::transmute(address) };
    callback(asset_handle, looped, volume)
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_stop_music(asset_handle: i32) {
    if let Some(stop_music) = current_audio_host_api().and_then(|api| api.stop_music) {
        stop_music(asset_handle);
        return;
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return;
    };
    let Some(address) = api.stasis_audio_stop_music else {
        return;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32) = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32) = unsafe { std::mem::transmute(address) };
    callback(asset_handle);
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_pause_music(asset_handle: i32, paused: i32) {
    if let Some(pause_music) = current_audio_host_api().and_then(|api| api.pause_music) {
        pause_music(asset_handle, paused);
        return;
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return;
    };
    let Some(address) = api.stasis_audio_pause_music else {
        return;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32, i32) = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32, i32) = unsafe { std::mem::transmute(address) };
    callback(asset_handle, paused);
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_set_music_volume(asset_handle: i32, volume: f32) {
    if let Some(set_music_volume) = current_audio_host_api().and_then(|api| api.set_music_volume) {
        set_music_volume(asset_handle, volume);
        return;
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return;
    };
    let Some(address) = api.stasis_audio_set_music_volume else {
        return;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32, f32) = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32, f32) = unsafe { std::mem::transmute(address) };
    callback(asset_handle, volume);
}

#[no_mangle]
pub extern "C" fn stasis_jit_audio_play_effect(asset_handle: i32, volume: f32) -> i32 {
    if let Some(play_effect) = current_audio_host_api().and_then(|api| api.play_effect) {
        return play_effect(asset_handle, volume);
    }
    let Ok(api) = stasis_graphics_assets_api() else {
        return 0;
    };
    let Some(address) = api.stasis_audio_play_effect else {
        return 0;
    };
    #[cfg(windows)]
    let callback: extern "system" fn(i32, f32) -> i32 = unsafe { std::mem::transmute(address) };
    #[cfg(not(windows))]
    let callback: extern "C" fn(i32, f32) -> i32 = unsafe { std::mem::transmute(address) };
    callback(asset_handle, volume)
}

type JitI32GlobalMap = std::collections::HashMap<i32, i32>;
type JitF32GlobalMap = std::collections::HashMap<i32, f32>;
type JitF64GlobalMap = std::collections::HashMap<i32, f64>;
type JitI32ArrayGlobalMap = std::collections::HashMap<(i32, i32, i32), i32>;
type JitF32ArrayGlobalMap = std::collections::HashMap<(i32, i32, i32), f32>;
type JitF64ArrayGlobalMap = std::collections::HashMap<(i32, i32, i32), f64>;
type JitStringLiteralMap = std::collections::HashMap<i32, String>;

#[derive(Default)]
struct JitStringLiteralStage {
    literals: JitStringLiteralMap,
    collision: Option<String>,
}

thread_local! {
    static JIT_STRING_LITERAL_STAGE: RefCell<Option<JitStringLiteralStage>> = const { RefCell::new(None) };
}

fn jit_i32_global_table() -> &'static Mutex<JitI32GlobalMap> {
    static TABLE: OnceLock<Mutex<JitI32GlobalMap>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn jit_f32_global_table() -> &'static Mutex<JitF32GlobalMap> {
    static TABLE: OnceLock<Mutex<JitF32GlobalMap>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn jit_f64_global_table() -> &'static Mutex<JitF64GlobalMap> {
    static TABLE: OnceLock<Mutex<JitF64GlobalMap>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn jit_i32_array_global_table() -> &'static Mutex<JitI32ArrayGlobalMap> {
    static TABLE: OnceLock<Mutex<JitI32ArrayGlobalMap>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn jit_f32_array_global_table() -> &'static Mutex<JitF32ArrayGlobalMap> {
    static TABLE: OnceLock<Mutex<JitF32ArrayGlobalMap>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn jit_f64_array_global_table() -> &'static Mutex<JitF64ArrayGlobalMap> {
    static TABLE: OnceLock<Mutex<JitF64ArrayGlobalMap>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn jit_string_literal_table() -> &'static Mutex<JitStringLiteralMap> {
    static TABLE: OnceLock<Mutex<JitStringLiteralMap>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

#[cfg(test)]
mod tests {
    /// Spins past the clock's resolution (100 ns on Windows) so a profiled
    /// region always measures a nonzero time.
    fn spend_one_clock_tick() {
        let started = Instant::now();
        while started.elapsed() < Duration::from_micros(2) {
            std::hint::spin_loop();
        }
    }

    use super::*;
    use std::sync::MutexGuard;

    /// Text as compiled code passes it: the bytes, their capacity, and the `.length` and
    /// `.char_length` cells.
    struct TextWords {
        bytes: Vec<u8>,
        length: i32,
        char_length: i32,
    }

    impl TextWords {
        fn new(text: &str) -> Self {
            Self {
                bytes: text.as_bytes().to_vec(),
                length: text.len() as i32,
                char_length: text.chars().count() as i32,
            }
        }

        fn empty(capacity: usize) -> Self {
            Self {
                bytes: vec![0; capacity],
                length: 0,
                char_length: 0,
            }
        }

        /// `(data, len, length, char_length)` for one extern argument.
        fn words(&mut self) -> (*mut u8, i32, *mut i32, *mut i32) {
            (
                self.bytes.as_mut_ptr(),
                self.bytes.len() as i32,
                &mut self.length,
                &mut self.char_length,
            )
        }

        fn text(&self) -> &[u8] {
            &self.bytes[..self.length as usize]
        }
    }

    /// A numeric array as compiled code passes it: no length cells.
    fn array_words<T>(values: &mut [T]) -> (*mut u8, i32, *mut i32, *mut i32) {
        (
            values.as_mut_ptr().cast(),
            values.len() as i32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    }

    #[test]
    fn text_arg_reads_only_valid_text_words() {
        let mut path = TextWords::new("hello");
        path.bytes.extend_from_slice(b"....");
        let (data, len, length, _) = path.words();
        // SAFETY: the words describe the live buffer above.
        unsafe {
            assert_eq!(text_arg(data, len, length), Some(&b"hello"[..]));
            assert_eq!(bounded_text_arg(data, len, length, 5), Some(&b"hello"[..]));
            assert_eq!(bounded_text_arg(data, len, length, 4), None);
            assert_eq!(text_arg(data, len, std::ptr::null()), None);
        }
        for bad_length in [-1, 10] {
            let mut cell = bad_length;
            // SAFETY: `cell` is a live i32; the data words are the live buffer above.
            assert_eq!(unsafe { text_arg(data, len, &mut cell) }, None);
        }
        let mut zero = 0;
        // SAFETY: an empty text never reads `data`.
        assert_eq!(
            unsafe { text_arg(std::ptr::null(), 0, &mut zero) },
            Some(&b""[..])
        );
        let mut one = 1;
        // SAFETY: a non-empty text with null data must be rejected without a read.
        assert_eq!(unsafe { text_arg(std::ptr::null(), 4, &mut one) }, None);
    }

    #[test]
    fn utf8_text_arg_accepts_localized_price_and_rejects_malformed_text() {
        let mut price = TextWords::new("\u{20ac}2.99");
        let (data, len, length, _) = price.words();
        // SAFETY: the words describe the live buffer above.
        assert_eq!(
            unsafe { utf8_text_arg(data, len, length) },
            Some("\u{20ac}2.99".as_bytes())
        );
        let mut malformed = TextWords::new("ab");
        malformed.bytes = vec![0xc3, 0x28];
        let (data, len, length, _) = malformed.words();
        // SAFETY: the words describe the live buffer above.
        assert_eq!(unsafe { utf8_text_arg(data, len, length) }, None);
    }

    #[test]
    fn write_text_out_sets_length_and_char_length_only_when_it_fits() {
        let mut out = TextWords::empty(4);
        let (data, len, length, chars) = out.words();
        // SAFETY: the words describe the live buffer above.
        unsafe {
            assert!(write_text_out(
                data,
                len,
                length,
                chars,
                "\u{e9}a".as_bytes(),
                2
            ));
            assert!(!write_text_out(data, len, length, chars, b"too long", 8));
            assert!(!write_text_out(
                data,
                len,
                std::ptr::null_mut(),
                chars,
                b"a",
                1
            ));
        }
        assert_eq!(out.text(), "\u{e9}a".as_bytes());
        assert_eq!((out.length, out.char_length), (3, 2));
    }

    #[test]
    fn native_ad_bridges_report_unavailable() {
        assert_eq!(stasis_jit_ad_request(0), 0);
        assert_eq!(stasis_jit_ad_poll(0), 4);
        assert_eq!(stasis_jit_ad_poll(-1), 4);
        assert_eq!(stasis_jit_ad_gameplay_blocked(), 0);
        assert_eq!(stasis_jit_ad_take_reward(1), 0);
        stasis_jit_ad_release(1);
        stasis_jit_ad_release(-1);
        stasis_jit_portal_lifecycle(0);
        stasis_jit_portal_lifecycle(1);
        stasis_jit_portal_lifecycle(i32::MAX);
    }

    #[test]
    fn window_placement_decodes_signed_desktop_coordinates_and_scales() {
        let placement = decode_window_placement(
            [-1920, 24, 960, 1056, -1920, 0, 1920, 1080, 1, 0],
            [1.5, 1.0],
        )
        .expect("valid placement");

        assert_eq!(
            placement.outer,
            DesktopRect {
                x: -1920,
                y: 24,
                width: 960,
                height: 1056,
            }
        );
        assert_eq!(placement.usable_monitor.x, -1920);
        assert_eq!(placement.display_scale, 1.5);
        assert_eq!(placement.pixel_density, 1.0);
        assert!(placement.minimized);
        assert!(!placement.maximized);
    }

    #[test]
    fn window_placement_rejects_invalid_runtime_values() {
        assert!(
            decode_window_placement([0, 0, 0, 600, 0, 0, 1920, 1040, 0, 0], [1.0, 1.0],).is_err()
        );
        assert!(
            decode_window_placement([0, 0, 800, 600, 0, 0, 1920, 1040, 0, 0], [f32::NAN, 1.0],)
                .is_err()
        );
    }

    fn hot_image(path: &str, count: Option<u64>, eligible: bool) -> HotRenderRuntimeImage {
        HotRenderRuntimeImage {
            identity: path.to_string(),
            logical_path: path.to_string(),
            logical_width: 32,
            logical_height: 24,
            max_renders_per_render: count,
            atlas_eligible: eligible,
            grouping_key: "batch-v3:test".to_string(),
            estimated_distinct_transitions: 8,
            group_member_count: 2,
            group_logical_pixel_area: 131_072,
            group_max_logical_width: 32,
            group_max_logical_height: 24,
            backend_constraints: "desktop-gl".to_string(),
        }
    }

    #[test]
    fn hot_render_policy_falls_back_for_missing_stale_and_cold_metadata() {
        let _guard = test_lock();
        replace_hot_render_metadata(
            HOT_RENDER_METADATA_VERSION,
            &[
                hot_image("assets/hot.png", Some(2), true),
                hot_image("assets/cold.png", Some(1), false),
                hot_image("assets/unknown.png", None, true),
            ],
        );
        assert!(hot_render_atlas_eligible("assets\\hot.png", 32, 24));
        let policy = hot_render_atlas_policy("assets/hot.png", 32, 24);
        assert!(policy.eligible);
        assert_ne!(policy.group_id, 0);
        assert_eq!(policy.member_count, 2);
        assert_eq!(policy.logical_pixel_area, 131_072);
        assert_eq!(
            (policy.max_logical_width, policy.max_logical_height),
            (32, 24)
        );
        assert!(!hot_render_atlas_eligible("assets/cold.png", 32, 24));
        assert!(!hot_render_atlas_eligible("assets/unknown.png", 32, 24));
        assert!(!hot_render_atlas_eligible("assets/missing.png", 32, 24));
        assert!(!hot_render_atlas_eligible("assets/hot.png", 33, 24));
        replace_hot_render_metadata(
            HOT_RENDER_METADATA_VERSION + 1,
            &[hot_image("assets/hot.png", Some(2), true)],
        );
        assert!(!hot_render_atlas_eligible("assets/hot.png", 32, 24));
    }

    #[test]
    fn hot_render_v4_pairs_publish_atomically_and_unknown_flow_falls_back() {
        let _guard = test_lock();
        let images = [
            hot_image("assets/a.png", Some(3), true),
            hot_image("assets/b.png", Some(3), true),
        ];
        let pairs = [HotRenderRuntimeTransition {
            from_identity: "assets/a.png".to_string(),
            to_identity: "assets/b.png".to_string(),
            max_transitions_per_render: Some(4),
            validity: "finite".to_string(),
            unknown_cause: None,
            provenance: vec!["sequence_join".to_string()],
        }];
        let complete = HotRenderRuntimeTransitionAnalysis {
            validity: "complete".to_string(),
            unknown_causes: vec![],
            pair_count: Some(1),
            published_pair_count: 1,
            omitted_pair_count: Some(0),
            pair_limit: 4096,
            max_pair_weight: 1_000_000_000,
        };
        replace_hot_render_metadata_v4(HOT_RENDER_METADATA_VERSION, &images, &pairs, &complete);
        let saved = snapshot_hot_render_runtime_metadata();
        assert_eq!(saved.images.len(), 2);
        assert_eq!(saved.transitions, pairs);
        assert_eq!(saved.analysis, complete);
        let incomplete = HotRenderRuntimeTransitionAnalysis {
            validity: "incomplete".to_string(),
            unknown_causes: vec!["dynamic_identity".to_string()],
            pair_count: None,
            published_pair_count: 0,
            omitted_pair_count: None,
            ..complete.clone()
        };
        replace_hot_render_metadata_v4(HOT_RENDER_METADATA_VERSION, &images, &pairs, &incomplete);
        let unknown = snapshot_hot_render_runtime_metadata();
        assert_eq!(unknown.images.len(), 2);
        assert!(unknown.transitions.is_empty());
        let mut duplicate_summary = complete.clone();
        duplicate_summary.pair_count = Some(2);
        duplicate_summary.published_pair_count = 2;
        replace_hot_render_metadata_v4(
            HOT_RENDER_METADATA_VERSION,
            &images,
            &[pairs[0].clone(), pairs[0].clone()],
            &duplicate_summary,
        );
        assert!(snapshot_hot_render_runtime_metadata()
            .transitions
            .is_empty());
        replace_hot_render_metadata_v4(
            HOT_RENDER_METADATA_VERSION,
            &saved.images,
            &saved.transitions,
            &saved.analysis,
        );
        assert_eq!(snapshot_hot_render_runtime_metadata(), saved);
    }
    #[test]
    fn hot_render_groups_are_deterministic_by_compiler_group_identity() {
        let images = vec![
            hot_image("z.png", Some(4), true),
            hot_image("a.png", Some(2), true),
            hot_image("cold.png", Some(1), false),
        ];
        let groups = plan_hot_render_groups(&images);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].1[0].0, "a.png");
        assert_eq!(groups[0].1[1].0, "z.png");
    }

    #[test]
    fn realized_hot_render_planner_allows_mixed_sizes_and_uses_limit_fallback() {
        let realized = vec![
            RealizedHotRenderImage {
                image: hot_image("b-2k.png", Some(8), true),
                realized_width: 2048,
                realized_height: 2048,
            },
            RealizedHotRenderImage {
                image: hot_image("a-2k.png", Some(8), true),
                realized_width: 2048,
                realized_height: 2048,
            },
            RealizedHotRenderImage {
                image: hot_image("4k.png", Some(8), true),
                realized_width: 4096,
                realized_height: 4096,
            },
        ];

        let plan_8k = plan_realized_hot_render_loads(&realized, 8192, 8192, 8192);
        assert_eq!(plan_8k.groups.len(), 1);
        assert!(plan_8k.standalone.is_empty());
        assert_eq!(plan_8k.groups[0].1[0].0, "4k.png");
        assert_eq!(plan_8k.groups[0].1[1].0, "a-2k.png");
        assert_eq!(plan_8k.groups[0].1[2].0, "b-2k.png");

        let plan_4k = plan_realized_hot_render_loads(&realized, 4096, 4096, 4096);
        assert_eq!(plan_4k.groups.len(), 1);
        assert_eq!(plan_4k.standalone, vec![("4k.png".to_string(), 4096, 4096)]);

        let plan_2k = plan_realized_hot_render_loads(&realized, 2048, 2048, 2048);
        assert!(plan_2k.groups.is_empty());
        assert_eq!(plan_2k.standalone.len(), 3);
    }

    #[test]
    fn hot_render_planner_microbenchmark() {
        let realized = (0..8)
            .map(|index| RealizedHotRenderImage {
                image: hot_image(&format!("sprite{index}.png"), Some(64), true),
                realized_width: 512,
                realized_height: 512,
            })
            .collect::<Vec<_>>();
        let iterations = 10_000_u128;
        let start = std::time::Instant::now();
        let mut last = None;
        for _ in 0..iterations {
            last = Some(plan_realized_hot_render_loads(&realized, 2048, 2048, 4096));
        }
        let elapsed_ns = start.elapsed().as_nanos();
        let plan = last.expect("load plan");
        let standalone_bytes = 8_u64 * 512 * 512 * 4;
        let atlas_bytes = 2048_u64 * 2048 * 4;
        let live_bytes = standalone_bytes;
        eprintln!(
            "hot-render planner benchmark: iterations={iterations} mean_ns={} standalone_bytes={standalone_bytes} atlas_bytes={atlas_bytes} occupancy_percent={} standalone_binds=512 atlas_binds=1",
            elapsed_ns / iterations,
            live_bytes * 100 / atlas_bytes
        );
        assert_eq!(plan.groups.len(), 1);
        assert!(plan.standalone.is_empty());
    }

    #[test]
    fn recording_clock_uses_frame_index_without_accumulated_rounding() {
        let _guard = test_lock();
        set_recording_clock(60, 0);
        assert_eq!(stasis_get_time_ms(), 0);
        assert_eq!(stasis_get_time_us(), 0);
        set_recording_clock_frame(1);
        assert_eq!(stasis_get_time_us(), 16_666);
        set_recording_clock_frame(3);
        assert_eq!(stasis_get_time_us(), 50_000);
        set_recording_clock(59, 59);
        assert_eq!(stasis_get_time_us(), (59_u64 * 1_000_000 / 59) as i32);
        set_recording_clock(1, u64::MAX);
        assert_eq!(stasis_get_time_ms(), i32::MAX);
        assert_eq!(stasis_get_time_us(), i32::MAX);
        clear_recording_clock();
    }

    #[test]
    fn atomic_rename_no_replace_refuses_existing_destination() {
        let _guard = test_lock();
        let root = std::env::temp_dir().join(format!(
            "stasis-atomic-rename-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("create atomic rename test directory");
        let source = root.join("source");
        let destination = root.join("destination");
        std::fs::write(&source, b"source").expect("write source");
        std::fs::write(&destination, b"destination").expect("write destination");
        assert!(atomic_rename_no_replace(&source, &destination).is_err());
        assert_eq!(std::fs::read(&source).expect("read source"), b"source");
        assert_eq!(
            std::fs::read(&destination).expect("read destination"),
            b"destination"
        );
        std::fs::remove_dir_all(root).expect("remove atomic rename test directory");
    }

    static TEST_SPRITE_RELEASES: AtomicUsize = AtomicUsize::new(0);
    static TEST_AUDIO_CALLBACKS: AtomicUsize = AtomicUsize::new(0);
    static TEST_AUDIO_PATH_CALLS: AtomicUsize = AtomicUsize::new(0);

    fn test_sprite_load(_: &[u8], _: i32, _: i32) -> i32 {
        77
    }

    fn test_sprite_release(handle: i32) {
        if handle == 77 {
            TEST_SPRITE_RELEASES.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn test_font_load(_: &[u8], _: i32) -> i32 {
        1
    }

    fn test_font_status(handle: i32) -> i32 {
        if handle > 0 {
            3
        } else {
            0
        }
    }

    fn test_font_release(_: i32) {}

    fn test_measure_text(_: i32, _: &[u8]) -> f32 {
        1.0
    }

    fn test_cache_text(_: i32, _: &[u8]) -> i32 {
        1
    }

    fn test_replace_text(handle: i32, _: i32, _: &[u8]) -> i32 {
        if handle <= 1 {
            2
        } else {
            handle
        }
    }

    fn test_measure_cached(_: i32) -> f32 {
        1.0
    }

    fn test_poll_reload(_: i32) -> i32 {
        0
    }

    extern "C" fn test_audio_load(path: *const c_char) -> i32 {
        TEST_AUDIO_CALLBACKS.fetch_add(1, Ordering::SeqCst);
        if !path.is_null() {
            let path = unsafe { std::ffi::CStr::from_ptr(path) };
            if path.to_bytes().starts_with(b"assets/") {
                TEST_AUDIO_PATH_CALLS.fetch_add(1, Ordering::SeqCst);
            }
        }
        101
    }

    extern "C" fn test_audio_release(_: i32) {
        TEST_AUDIO_CALLBACKS.fetch_add(1, Ordering::SeqCst);
    }

    extern "C" fn test_audio_play(_: i32, _: i32, _: f32, _: f32) -> i32 {
        TEST_AUDIO_CALLBACKS.fetch_add(1, Ordering::SeqCst);
        202
    }

    extern "C" fn test_audio_stop(_: i32) {
        TEST_AUDIO_CALLBACKS.fetch_add(1, Ordering::SeqCst);
    }

    extern "C" fn test_audio_voice_is_playing(_: i32) -> i32 {
        TEST_AUDIO_CALLBACKS.fetch_add(1, Ordering::SeqCst);
        1
    }

    extern "C" fn test_audio_voice_set_paused(_: i32, _: i32) {
        TEST_AUDIO_CALLBACKS.fetch_add(1, Ordering::SeqCst);
    }

    extern "C" fn test_audio_voice_set_volume_pan(_: i32, _: f32, _: f32) {
        TEST_AUDIO_CALLBACKS.fetch_add(1, Ordering::SeqCst);
    }

    extern "C" fn test_audio_play_music(_: i32, _: i32, _: f32) -> i32 {
        TEST_AUDIO_CALLBACKS.fetch_add(1, Ordering::SeqCst);
        303
    }

    extern "C" fn test_audio_stop_music(_: i32) {
        TEST_AUDIO_CALLBACKS.fetch_add(1, Ordering::SeqCst);
    }

    extern "C" fn test_audio_pause_music(_: i32, _: i32) {
        TEST_AUDIO_CALLBACKS.fetch_add(1, Ordering::SeqCst);
    }

    extern "C" fn test_audio_set_music_volume(_: i32, _: f32) {
        TEST_AUDIO_CALLBACKS.fetch_add(1, Ordering::SeqCst);
    }

    extern "C" fn test_audio_play_effect(_: i32, _: f32) -> i32 {
        TEST_AUDIO_CALLBACKS.fetch_add(1, Ordering::SeqCst);
        404
    }

    struct AudioHostReset;

    impl Drop for AudioHostReset {
        fn drop(&mut self) {
            install_audio_host_api(None);
            clear_jit_string_literal_table();
        }
    }

    fn test_lock() -> MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .expect("dynload test lock mutex poisoned")
    }

    #[test]
    fn audio_asset_bridges_dispatch_through_installed_host_api() {
        let _guard = test_lock();
        let _host_reset = AudioHostReset;
        TEST_AUDIO_CALLBACKS.store(0, Ordering::SeqCst);
        TEST_AUDIO_PATH_CALLS.store(0, Ordering::SeqCst);

        install_audio_host_api(Some(StasisAudioHostApi {
            init: None,
            shutdown: None,
            is_available: None,
            get_sample_rate: None,
            get_channels: None,
            get_queued_frames: None,
            get_underruns: None,
            push_f32_interleaved: None,
            load_wav: Some(test_audio_load),
            release: Some(test_audio_release),
            play: Some(test_audio_play),
            stop: Some(test_audio_stop),
            voice_is_playing: Some(test_audio_voice_is_playing),
            voice_set_paused: Some(test_audio_voice_set_paused),
            voice_set_volume_pan: Some(test_audio_voice_set_volume_pan),
            load_music: Some(test_audio_load),
            load_effect: Some(test_audio_load),
            play_music: Some(test_audio_play_music),
            stop_music: Some(test_audio_stop_music),
            pause_music: Some(test_audio_pause_music),
            set_music_volume: Some(test_audio_set_music_volume),
            play_effect: Some(test_audio_play_effect),
        }));

        let mut music = TextWords::new("assets/music.mp3");
        let mut effect = TextWords::new("assets/effect.wav");
        let (md, ml, mn, mc) = music.words();
        let (ed, el, en, ec) = effect.words();
        // SAFETY: the words describe the live buffers above.
        unsafe {
            assert_eq!(stasis_jit_audio_load_wav(ed, el, en, ec), 101);
            assert_eq!(stasis_jit_audio_load_music(md, ml, mn, mc), 101);
            assert_eq!(stasis_jit_audio_load_effect(ed, el, en, ec), 101);
        }
        stasis_jit_audio_release(101);
        assert_eq!(stasis_jit_audio_play(101, 1, 0.5, -0.25), 202);
        stasis_jit_audio_stop(202);
        assert_eq!(stasis_jit_audio_voice_is_playing(202), 1);
        stasis_jit_audio_voice_set_paused(202, 1);
        stasis_jit_audio_voice_set_volume_pan(202, 0.25, 0.5);
        assert_eq!(stasis_jit_audio_play_music(101, 1, 0.4), 303);
        stasis_jit_audio_stop_music(303);
        stasis_jit_audio_pause_music(101, 1);
        stasis_jit_audio_set_music_volume(101, 0.2);
        assert_eq!(stasis_jit_audio_play_effect(101, 0.3), 404);
        assert_eq!(TEST_AUDIO_PATH_CALLS.load(Ordering::SeqCst), 3);
        assert_eq!(TEST_AUDIO_CALLBACKS.load(Ordering::SeqCst), 14);
    }

    #[test]
    fn offline_web_network_bridges_are_inert_and_contractual() {
        assert_eq!(stasis_jit_offline_web_network_supported(), 0);
        assert_eq!(stasis_jit_offline_web_network_connect(), -4);
        assert_eq!(stasis_jit_offline_web_network_status(), -4);
        let null_out = (
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        let poll = |capacity| {
            stasis_jit_offline_web_network_poll(
                null_out.0, null_out.1, null_out.2, null_out.3, capacity,
            )
        };
        let send = |length| {
            stasis_jit_offline_web_network_send(
                null_out.0, null_out.1, null_out.2, null_out.3, length,
            )
        };
        assert_eq!(poll(0), -4);
        assert_eq!(send(0), -4);
        assert_eq!(stasis_jit_offline_web_network_resume_seat(), -1);
        assert_eq!(stasis_jit_offline_web_network_last_sequence(), 0);
        assert_eq!(stasis_jit_offline_web_network_checkpoint(-1, 0), -4);

        assert_eq!(poll(-1), -1, "poll rejects negative capacity");
        assert_eq!(
            poll(OFFLINE_WEB_NETWORK_MAX_MESSAGE_BYTES + 1),
            -1,
            "poll rejects oversized capacity"
        );
        assert_eq!(send(-1), -1, "send rejects negative length");
        assert_eq!(
            send(OFFLINE_WEB_NETWORK_MAX_MESSAGE_BYTES + 1),
            -1,
            "send rejects oversized length"
        );
        assert_eq!(
            stasis_jit_offline_web_network_checkpoint(-2, 0),
            -1,
            "checkpoint rejects invalid seat"
        );
        assert_eq!(
            stasis_jit_offline_web_network_checkpoint(0, -1),
            -1,
            "checkpoint rejects invalid sequence"
        );
        assert_eq!(
            stasis_jit_offline_web_network_checkpoint(8, 0),
            -1,
            "checkpoint rejects out-of-range seat"
        );
    }

    #[test]
    fn network_seed_bridge_is_capability_gated() {
        #[cfg(feature = "network")]
        {
            assert_eq!(stasis_jit_network_supported(), 1);
            let seed = stasis_jit_network_host_random_seed();
            assert!(seed > 0 && seed <= i32::MAX);
        }
        #[cfg(not(feature = "network"))]
        {
            assert_eq!(stasis_jit_network_supported(), 0);
            assert_eq!(stasis_jit_network_host_random_seed(), 0);
        }
    }

    struct EmbeddedHostReset;

    impl Drop for EmbeddedHostReset {
        fn drop(&mut self) {
            set_embedded_graphics_host(None);
        }
    }

    #[test]
    fn jit_font_status_dispatches_embedded_host_and_rejects_invalid_handles() {
        let _guard = test_lock();
        let _host_reset = EmbeddedHostReset;
        set_embedded_graphics_host(Some(EmbeddedGraphicsHost {
            load_sprite: test_sprite_load,
            create_sprite_rgba: |_, _, _| 0,
            published_generation: || 1,
            release_sprite: test_sprite_release,
            load_font: test_font_load,
            font_status: test_font_status,
            release_font: test_font_release,
            measure_text: test_measure_text,
            cache_text: test_cache_text,
            replace_text: test_replace_text,
            measure_text_cached: test_measure_cached,
            measure_text_cached_height: test_measure_cached,
            poll_reload: test_poll_reload,
        }));

        assert_eq!(stasis_jit_font_status(19), 3);
        assert_eq!(stasis_jit_font_status(0), 0);
        assert_eq!(stasis_jit_font_status(-1), 0);
    }

    #[test]
    fn missing_font_status_export_is_terminal_for_positive_handles() {
        assert_eq!(unavailable_font_status(19), 4);
        assert_eq!(unavailable_font_status(0), 0);
        assert_eq!(unavailable_font_status(-1), 0);
    }

    #[test]
    fn jit_sprite_same_handle_replacement_releases_prior_acquisition() {
        let _guard = test_lock();
        clear_registered_global_memory();
        clear_jit_i32_global_table();
        clear_jit_i32_array_global_table();
        clear_jit_string_literal_table();
        TEST_SPRITE_RELEASES.store(0, Ordering::SeqCst);
        let _host_reset = EmbeddedHostReset;
        set_embedded_graphics_host(Some(EmbeddedGraphicsHost {
            load_sprite: test_sprite_load,
            create_sprite_rgba: |_, _, _| 0,
            published_generation: || 1,
            release_sprite: test_sprite_release,
            load_font: test_font_load,
            font_status: test_font_status,
            release_font: test_font_release,
            measure_text: test_measure_text,
            cache_text: test_cache_text,
            replace_text: test_replace_text,
            measure_text_cached: test_measure_cached,
            measure_text_cached_height: test_measure_cached,
            poll_reload: test_poll_reload,
        }));
        let mut sprite_refs = [0_i32];
        let mut widths = [0_i32];
        let mut heights = [0_i32];
        register_global_i32_array(
            100,
            global_path_hash("sprite_ref"),
            sprite_refs.as_mut_ptr(),
            1,
        );
        register_global_i32_array(100, global_path_hash("width"), widths.as_mut_ptr(), 1);
        register_global_i32_array(100, global_path_hash("height"), heights.as_mut_ptr(), 1);
        let mut path = TextWords::new("assets/sprite.svg");
        let (pd, pl, pn, pc) = path.words();
        // SAFETY: the words describe the live buffer above.
        unsafe {
            assert_eq!(
                stasis_jit_sprite_load_from(100, 0, 1, pd, pl, pn, pc, 32, 24),
                1
            );
            assert_eq!(
                stasis_jit_sprite_load_from(100, 0, 1, pd, pl, pn, pc, 32, 24),
                1
            );
        }
        assert_eq!(sprite_refs[0], 77);
        assert_eq!(TEST_SPRITE_RELEASES.load(Ordering::SeqCst), 1);
        clear_registered_global_memory();
        clear_jit_i32_global_table();
        clear_jit_i32_array_global_table();
        clear_jit_string_literal_table();
    }

    #[test]
    fn jit_text_run_replacement_publishes_only_after_host_success() {
        let _guard = test_lock();
        clear_registered_global_memory();
        clear_jit_string_literal_table();
        let _host_reset = EmbeddedHostReset;
        set_embedded_graphics_host(Some(EmbeddedGraphicsHost {
            load_sprite: test_sprite_load,
            create_sprite_rgba: |_, _, _| 0,
            published_generation: || 1,
            release_sprite: test_sprite_release,
            load_font: test_font_load,
            font_status: test_font_status,
            release_font: test_font_release,
            measure_text: test_measure_text,
            cache_text: test_cache_text,
            replace_text: test_replace_text,
            measure_text_cached: test_measure_cached,
            measure_text_cached_height: test_measure_cached,
            poll_reload: test_poll_reload,
        }));
        let mut fonts = [1_i32];
        let mut handles = [1_i32];
        let mut widths = [7.0_f32];
        let mut heights = [8.0_f32];
        register_global_i32_array(200, global_path_hash("font"), fonts.as_mut_ptr(), 1);
        register_global_i32_array(200, global_path_hash("handle"), handles.as_mut_ptr(), 1);
        register_global_f32_array(200, global_path_hash("width"), widths.as_mut_ptr(), 1);
        register_global_f32_array(200, global_path_hash("height"), heights.as_mut_ptr(), 1);
        let mut text = TextWords::new("score 1");
        let (td, tl, tn, tc) = text.words();
        // SAFETY: the words describe the live buffer above (`text` outlives every call).
        let replace =
            |font| unsafe { stasis_jit_text_run_replace_from(200, 0, 1, font, td, tl, tn, tc) };
        assert_eq!(replace(1), 1);
        assert_eq!(
            (fonts[0], handles[0], widths[0], heights[0]),
            (1, 2, 1.0, 1.0)
        );
        assert_eq!(replace(1), 1);
        assert_eq!(handles[0], 2);
        let before = (fonts[0], handles[0], widths[0], heights[0]);
        assert_eq!(replace(0), 0);
        assert_eq!((fonts[0], handles[0], widths[0], heights[0]), before);
        clear_registered_global_memory();
        clear_jit_string_literal_table();
    }

    #[test]
    fn bundled_graphics_runtime_is_default_candidate() {
        let executable = std::env::current_exe().expect("current test executable");
        let candidates = runtime_library_candidate_paths();
        let expected = executable
            .parent()
            .expect("test executable directory")
            .join(runtime_library_file_names()[0]);
        assert_eq!(candidates.first(), Some(&expected));
    }

    #[test]
    fn build_fingerprint_contract_accepts_only_sha256_hex() {
        let valid = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert!(is_verified_build_fingerprint(valid));
        assert!(is_verified_build_fingerprint(&valid.to_ascii_uppercase()));
        assert!(!is_verified_build_fingerprint("development"));
        assert!(!is_verified_build_fingerprint(""));
        assert!(!is_verified_build_fingerprint("not-a-sha256"));
    }

    #[test]
    fn configured_runtime_is_fallback_without_executable_directory() {
        let configured = PathBuf::from("configured/stasis_graphics.dll");
        let candidates =
            runtime_library_candidate_paths_for(None, std::slice::from_ref(&configured));
        assert_eq!(candidates.first(), Some(&configured));
    }

    #[cfg(not(windows))]
    #[test]
    fn portable_preferences_persist_and_fail_closed() {
        let _guard = test_lock();
        let root = std::env::temp_dir().join(format!(
            "stasis_dynload_preferences_{}_{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let _ = std::fs::remove_dir_all(&root);
        set_preference_storage_root(Some(root.clone()));

        assert_eq!(portable_storage_load_i32(b"game", b"tier", 1), 1);
        assert!(portable_storage_save_i32(b"game", b"tier", 4));
        assert_eq!(portable_storage_load_i32(b"game", b"tier", 1), 4);
        assert!(!portable_storage_save_i32(b"../game", b"tier", 5));
        let mut scope = TextWords::new("game");
        let mut key = TextWords::new("tier");
        let (sd, sl, sn, sc) = scope.words();
        let (kd, kl, kn, kc) = key.words();
        // SAFETY: the words describe the live buffers above.
        unsafe {
            assert_eq!(
                stasis_jit_storage_save_i32(sd, sl, sn, sc, kd, kl, kn, kc, 6),
                1
            );
            assert_eq!(
                stasis_jit_storage_load_i32(sd, sl, sn, sc, kd, kl, kn, kc, 1),
                6
            );
        }
        std::fs::write(root.join("game/tier.i32"), "surprise\n").expect("write corrupt value");
        assert_eq!(portable_storage_load_i32(b"game", b"tier", 2), 2);

        set_preference_storage_root(None);
        std::fs::remove_dir_all(root).expect("remove preference fixture");
    }

    #[cfg(windows)]
    #[test]
    fn can_load_kernel32_and_resolve_export() {
        let library = Library::load(Path::new("kernel32.dll")).expect("load kernel32");
        let address = library
            .symbol_address("GetTickCount")
            .expect("resolve GetTickCount");
        assert_ne!(address, 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn can_load_linux_libc_and_resolve_export() {
        let library = Library::load(Path::new("libc.so.6")).expect("load libc");
        let address = library.symbol_address("malloc").expect("resolve malloc");
        assert_ne!(address, 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn can_load_macos_libsystem_and_resolve_export() {
        let library =
            Library::load(Path::new("/usr/lib/libSystem.B.dylib")).expect("load libSystem");
        let address = library.symbol_address("malloc").expect("resolve malloc");
        assert_ne!(address, 0);
    }

    #[cfg(windows)]
    #[test]
    fn can_invoke_get_tick_count_export() {
        let library = Library::load(Path::new("kernel32.dll")).expect("load kernel32");
        let address = library
            .symbol_address("GetTickCount")
            .expect("resolve GetTickCount");
        let value = invoke_noarg_u64(address).expect("invoke GetTickCount");
        assert!(value <= u64::from(u32::MAX));
    }

    #[test]
    fn jit_debugger_blocks_on_breakpoints_and_preserves_real_nested_frames() {
        let _lock = test_lock();
        disable_jit_debugger();
        enable_jit_debugger([(2, 20)]);
        let worker = std::thread::spawn(|| {
            stasis_jit_debug_frame_enter(1);
            stasis_jit_debug_value_i64(0, 1, 7);
            stasis_jit_debug_statement(1, 10);
            stasis_jit_debug_frame_enter(2);
            stasis_jit_debug_value_f64(0, 2, 1.5);
            stasis_jit_debug_statement(2, 20);
            stasis_jit_debug_frame_enter(3);
            stasis_jit_debug_statement(3, 30);
            stasis_jit_debug_frame_leave(3);
            stasis_jit_debug_statement(2, 21);
            stasis_jit_debug_frame_leave(2);
            stasis_jit_debug_statement(1, 11);
            stasis_jit_debug_frame_leave(1);
        });

        let first = wait_for_jit_debug_stop(0, Duration::from_secs(2)).expect("breakpoint stop");
        assert_eq!((first.function_id, first.site_id), (2, 20));
        assert_eq!(first.frames.len(), 2);
        assert_eq!(
            first.frames[0].values.get(&0),
            Some(&JitDebugValue::I64 {
                type_tag: 1,
                value: 7
            })
        );
        assert_eq!(
            first.frames[1].values.get(&0),
            Some(&JitDebugValue::F64 {
                type_tag: 2,
                value: 1.5
            })
        );

        resume_jit_debugger(JitDebugResume::StepIn).expect("step in");
        let second =
            wait_for_jit_debug_stop(first.sequence, Duration::from_secs(2)).expect("step-in stop");
        assert_eq!((second.function_id, second.site_id), (3, 30));
        assert_eq!(second.frames.len(), 3);

        resume_jit_debugger(JitDebugResume::StepOut).expect("step out");
        let third = wait_for_jit_debug_stop(second.sequence, Duration::from_secs(2))
            .expect("step-out stop");
        assert_eq!((third.function_id, third.site_id), (2, 21));
        assert_eq!(third.frames.len(), 2);

        resume_jit_debugger(JitDebugResume::StepOut).expect("step out to caller");
        let fourth = wait_for_jit_debug_stop(third.sequence, Duration::from_secs(2))
            .expect("caller step-out stop");
        assert_eq!((fourth.function_id, fourth.site_id), (1, 11));
        assert_eq!(fourth.frames.len(), 1);

        resume_jit_debugger(JitDebugResume::Continue).expect("continue");
        worker.join().expect("debug worker");
        disable_jit_debugger();
        assert!(jit_debug_stop().is_none());
    }

    #[test]
    fn i32_array_ptr_migrates_fallback_values_and_supports_direct_access() {
        let _lock = test_lock();
        clear_registered_global_memory();
        clear_jit_i32_array_global_table();

        let collection_hash = 0x1357_2468i32;
        let field_hash = 0x2468_1357i32;
        stasis_jit_global_i32_array_store(collection_hash, field_hash, 0, 11);
        stasis_jit_global_i32_array_store(collection_hash, field_hash, 1, 22);
        stasis_jit_global_i32_array_store(collection_hash, field_hash, 2, 33);

        let ptr = stasis_jit_global_i32_array_ptr(collection_hash, field_hash, 4);
        assert!(!ptr.is_null());

        assert_eq!(
            stasis_jit_global_i32_array_load(collection_hash, field_hash, 0),
            11
        );
        assert_eq!(
            stasis_jit_global_i32_array_load(collection_hash, field_hash, 1),
            22
        );
        assert_eq!(
            stasis_jit_global_i32_array_load(collection_hash, field_hash, 2),
            33
        );

        // Safety: pointer comes from dynload-owned registration table for this test process.
        unsafe {
            *ptr.add(3) = 44;
        }
        assert_eq!(
            stasis_jit_global_i32_array_load(collection_hash, field_hash, 3),
            44
        );

        let ptr2 = stasis_jit_global_i32_array_ptr(collection_hash, field_hash, 4);
        assert_eq!(ptr, ptr2);
    }

    #[test]
    fn registered_i32_array_fill_is_bounded_and_does_not_partially_write() {
        let _lock = test_lock();
        clear_registered_global_memory();
        let key = 0x2468_1357i32;
        let mut values = [1, 2, 3, 4, 5, 6];
        register_global_i32_array(key, 0, values.as_mut_ptr(), values.len());

        fill_registered_global_i32_array(key, 0, 2, 3, 0).expect("fill registered range");
        assert_eq!(values, [1, 2, 0, 0, 0, 6]);

        let before_rejection = values;
        assert!(fill_registered_global_i32_array(key, 0, 5, 2, 9)
            .expect_err("reject out-of-bounds fill")
            .contains("exceeds length"));
        assert_eq!(values, before_rejection);
        clear_registered_global_memory();
    }

    /// Calls `stasis_jit_render_trace` with the three canonical arrays and the given declared
    /// lengths.
    fn render_trace_words(
        i32s: &mut [i32],
        i32_len: i32,
        f32s: &mut [f32],
        f32_len: i32,
        u8s: &mut [u8],
        u8_len: i32,
    ) -> i32 {
        let (i32_data, i32_cap, i32_length, i32_chars) = array_words(i32s);
        let (f32_data, f32_cap, f32_length, f32_chars) = array_words(f32s);
        let (u8_data, u8_cap, u8_length, u8_chars) = array_words(u8s);
        // SAFETY: the words describe live arrays owned by the caller.
        unsafe {
            stasis_jit_render_trace(
                i32_data, i32_cap, i32_length, i32_chars, i32_len, f32_data, f32_cap, f32_length,
                f32_chars, f32_len, u8_data, u8_cap, u8_length, u8_chars, u8_len,
            )
        }
    }

    #[test]
    fn render_trace_rejects_non_contract_lengths_before_reading_any_array() {
        // SAFETY: invalid lengths must be rejected before any pointer is read, so null is fine.
        let trace = unsafe {
            stasis_jit_render_trace(
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
                i32::MAX,
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
                STASIS_RENDER_F32_COUNT as i32,
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
                STASIS_RENDER_U8_COUNT as i32,
            )
        };
        assert_eq!(trace, 0);
    }

    #[test]
    fn render_trace_preserves_cross_category_order() {
        let mut i32s = vec![0i32; STASIS_RENDER_I32_COUNT];
        let mut f32s = vec![0.0f32; STASIS_RENDER_F32_COUNT];
        let u8s = vec![0u8; STASIS_RENDER_U8_COUNT];
        i32s[0] = STASIS_RENDER_MAGIC;
        i32s[1] = STASIS_RENDER_VERSION;
        i32s[3] = 1;
        i32s[4] = 1;
        i32s[STASIS_RENDER_SPRITE_BASE] = 17;
        i32s[STASIS_RENDER_SPRITE_BASE + 1] = -1;
        // Whole-image instance flag; the source lanes below are all zero.
        i32s[STASIS_RENDER_SPRITE_BASE + 2] = 1;
        f32s[4..12].copy_from_slice(&[1.0, 2.0, 3.0, 4.0, 0.5, 0.6, 0.7, 0.8]);
        f32s[STASIS_RENDER_SPRITE_BASE_F32..STASIS_RENDER_SPRITE_BASE_F32 + 13].copy_from_slice(&[
            10.0, 20.0, 30.0, 40.0, 0.0, 0.0, 0.0, 0.0, 15.0, 20.0, 1.0, 1.0, 0.0,
        ]);
        i32s[STASIS_RENDER_SPRITE_RUN_COUNT_INDEX] = 1;
        i32s[STASIS_RENDER_SPRITE_RUN_BASE] = 0;
        i32s[STASIS_RENDER_SPRITE_RUN_BASE + 1] = 1;
        i32s[STASIS_RENDER_SPRITE_RUN_BASE + 2] = -1;
        i32s[STASIS_RENDER_ORDER_COUNT_INDEX] = 2;
        i32s[STASIS_RENDER_ORDER_BASE] = 2 * 16_384;
        i32s[STASIS_RENDER_ORDER_BASE + 1] = 16_384;

        let sprite_then_line =
            unsafe { stasis_render_trace_native(i32s.as_ptr(), f32s.as_ptr(), u8s.as_ptr()) };
        i32s[STASIS_RENDER_ORDER_BASE] = 16_384;
        i32s[STASIS_RENDER_ORDER_BASE + 1] = 2 * 16_384;
        let line_then_sprite =
            unsafe { stasis_render_trace_native(i32s.as_ptr(), f32s.as_ptr(), u8s.as_ptr()) };
        i32s[STASIS_RENDER_ORDER_COUNT_INDEX] = 0;
        let fallback_without_order =
            unsafe { stasis_render_trace_native(i32s.as_ptr(), f32s.as_ptr(), u8s.as_ptr()) };

        assert_ne!(sprite_then_line, 0);
        assert_ne!(sprite_then_line, line_then_sprite);
        assert_eq!(line_then_sprite, fallback_without_order);
    }

    #[test]
    fn current_render_trace_accepts_only_the_current_canonical_buffers() {
        let mut i32s = vec![0i32; STASIS_RENDER_I32_COUNT];
        let mut f32s = vec![0.0f32; STASIS_RENDER_F32_COUNT];
        let u8s = vec![0u8; STASIS_RENDER_U8_COUNT];
        i32s[0] = STASIS_RENDER_MAGIC;
        i32s[1] = STASIS_RENDER_VERSION;
        i32s[3] = 1;
        f32s[4..12].copy_from_slice(&[1.0, 2.0, 3.0, 4.0, 0.5, 0.6, 0.7, 0.8]);

        assert_ne!(current_render_trace(&i32s, &f32s, &u8s), 0);
        assert_eq!(
            current_render_trace(&i32s[..i32s.len() - 1], &f32s, &u8s),
            0
        );
        assert_eq!(
            current_render_trace(&i32s, &f32s[..f32s.len() - 1], &u8s),
            0
        );
        assert_eq!(current_render_trace(&i32s, &f32s, &u8s[..u8s.len() - 1]), 0);

        i32s[1] = STASIS_RENDER_LEGACY_VERSION;
        assert_ne!(current_render_trace(&i32s, &f32s, &u8s), 0);
        i32s[1] = STASIS_RENDER_LEGACY_VERSION - 1;
        assert_eq!(current_render_trace(&i32s, &f32s, &u8s), 0);
        i32s[1] = STASIS_RENDER_VERSION;
        i32s[0] ^= 1;
        assert_eq!(current_render_trace(&i32s, &f32s, &u8s), 0);
    }

    #[test]
    fn render_trace_rejects_legacy_versions_and_non_current_lengths() {
        let mut i32s = vec![0i32; STASIS_RENDER_I32_COUNT];
        let mut f32s = vec![0.0f32; STASIS_RENDER_F32_COUNT];
        let mut u8s = vec![0u8; STASIS_RENDER_U8_COUNT];
        i32s[0] = STASIS_RENDER_MAGIC;
        i32s[1] = STASIS_RENDER_VERSION;
        i32s[3] = 1;
        f32s[4..12].copy_from_slice(&[1.0, 2.0, 3.0, 4.0, 0.5, 0.6, 0.7, 0.8]);

        let expected =
            unsafe { stasis_render_trace_native(i32s.as_ptr(), f32s.as_ptr(), u8s.as_ptr()) }
                as i32;
        assert_ne!(expected, 0);
        let (i32_n, f32_n, u8_n) = (
            STASIS_RENDER_I32_COUNT as i32,
            STASIS_RENDER_F32_COUNT as i32,
            STASIS_RENDER_U8_COUNT as i32,
        );
        let current = render_trace_words(&mut i32s, i32_n, &mut f32s, f32_n, &mut u8s, u8_n);
        assert_eq!(current, expected);
        for legacy_version in 2..=5 {
            i32s[1] = legacy_version;
            let rejected = render_trace_words(&mut i32s, i32_n, &mut f32s, f32_n, &mut u8s, u8_n);
            assert_eq!(
                rejected, 0,
                "legacy render version {legacy_version} must be rejected"
            );
        }
        i32s[1] = STASIS_RENDER_VERSION;
        let wrong_i32_length =
            render_trace_words(&mut i32s, i32_n - 1, &mut f32s, f32_n, &mut u8s, u8_n);
        assert_eq!(wrong_i32_length, 0);
        let wrong_f32_length =
            render_trace_words(&mut i32s, i32_n, &mut f32s, f32_n - 1, &mut u8s, u8_n);
        assert_eq!(wrong_f32_length, 0);
        // A declared length larger than the array's capacity is rejected, never read.
        let short_capacity = render_trace_words(
            &mut i32s[..STASIS_RENDER_I32_COUNT - 1],
            i32_n,
            &mut f32s,
            f32_n,
            &mut u8s,
            u8_n,
        );
        assert_eq!(short_capacity, 0);
    }

    #[test]
    fn active_render_copy_preserves_reverse_rectangles() {
        let _lock = test_lock();
        clear_registered_global_memory();

        let mut i32s = vec![0i32; STASIS_RENDER_I32_COUNT];
        let mut f32s = vec![0.0f32; STASIS_RENDER_F32_COUNT];
        let mut u8s = vec![0u8; STASIS_RENDER_U8_COUNT];
        i32s[0] = STASIS_RENDER_MAGIC;
        i32s[1] = STASIS_RENDER_VERSION;
        i32s[2] = 2;
        i32s[3] = 1;
        i32s[STASIS_RENDER_RECT_COUNT_INDEX] = 2;
        i32s[STASIS_RENDER_ORDER_COUNT_INDEX] = 3;
        i32s[STASIS_RENDER_ORDER_BASE] = 16_384;
        i32s[STASIS_RENDER_ORDER_BASE + 1] = 4 * 16_384;
        i32s[STASIS_RENDER_ORDER_BASE + 2] = 4 * 16_384 + 1;
        f32s[4..12].copy_from_slice(&[1.0, 2.0, 3.0, 4.0, 0.1, 0.2, 0.3, 0.4]);
        let rect_start = STASIS_RENDER_SPRITE_BASE_F32 - 2 * STASIS_RENDER_LINE_STRIDE;
        f32s[rect_start..STASIS_RENDER_SPRITE_BASE_F32].copy_from_slice(&[
            9.0, 10.0, 11.0, 12.0, 0.5, 0.6, 0.7, 0.8, 1.0, 2.0, 3.0, 4.0, 0.2, 0.3, 0.4, 0.5,
        ]);

        let i32_id = global_path_hash("gfx_cmd_i32");
        register_global_i32_array(i32_id, 0, i32s.as_mut_ptr(), i32s.len());
        register_global_f32_array(
            global_path_hash("gfx_cmd_f32"),
            0,
            f32s.as_mut_ptr(),
            f32s.len(),
        );
        register_global_u8_array(
            global_path_hash("gfx_cmd_u8"),
            0,
            u8s.as_mut_ptr(),
            u8s.len(),
        );

        let mut out_i32 = vec![0i32; STASIS_RENDER_I32_COUNT];
        let mut out_f32 = vec![0.0f32; STASIS_RENDER_F32_COUNT];
        let mut out_u8 = vec![0u8; STASIS_RENDER_U8_COUNT];
        let counts = copy_jit_render_active(&mut out_i32, &mut out_f32, &mut out_u8)
            .expect("copy current buffer");

        assert!(counts.published);
        assert_eq!(counts.lines, 1);
        assert_eq!(counts.rects, 2);
        assert_eq!(counts.order, 3);
        assert_eq!(out_i32[STASIS_RENDER_RECT_COUNT_INDEX], 2);
        assert_eq!(
            &out_f32[rect_start..STASIS_RENDER_SPRITE_BASE_F32],
            &f32s[rect_start..STASIS_RENDER_SPRITE_BASE_F32]
        );

        clear_registered_global_memory();
    }

    #[test]
    fn active_render_copy_leaves_accepted_storage_unchanged_without_publication() {
        let _lock = test_lock();
        clear_registered_global_memory();

        let mut i32s = vec![0i32; STASIS_RENDER_I32_COUNT];
        let mut f32s = vec![0.0f32; STASIS_RENDER_F32_COUNT];
        let mut u8s = vec![0u8; STASIS_RENDER_U8_COUNT];
        i32s[0] = STASIS_RENDER_MAGIC;
        i32s[1] = STASIS_RENDER_VERSION;
        i32s[3] = 1;
        register_global_i32_array(
            global_path_hash("gfx_cmd_i32"),
            0,
            i32s.as_mut_ptr(),
            i32s.len(),
        );
        register_global_f32_array(
            global_path_hash("gfx_cmd_f32"),
            0,
            f32s.as_mut_ptr(),
            f32s.len(),
        );
        register_global_u8_array(
            global_path_hash("gfx_cmd_u8"),
            0,
            u8s.as_mut_ptr(),
            u8s.len(),
        );

        let mut out_i32 = vec![41i32; STASIS_RENDER_I32_COUNT];
        let mut out_f32 = vec![42.0f32; STASIS_RENDER_F32_COUNT];
        let mut out_u8 = vec![43u8; STASIS_RENDER_U8_COUNT];
        let counts = copy_jit_render_active(&mut out_i32, &mut out_f32, &mut out_u8)
            .expect("reject unpublished working buffer without mutating accepted storage");

        assert!(!counts.published);
        assert_eq!(counts.lines, 0);
        assert!(out_i32.iter().all(|value| *value == 41));
        assert!(out_f32.iter().all(|value| *value == 42.0));
        assert!(out_u8.iter().all(|value| *value == 43));

        clear_registered_global_memory();
    }

    #[test]
    fn audio_push_bridge_forwards_interleaved_samples_in_place() {
        let samples = vec![0.25f32, -0.25, 0.5, -0.5];
        let expected = samples.clone();

        let accepted = with_jit_audio_f32_interleaved(&samples, 2, 2, |values, frames| {
            assert_eq!(frames, 2);
            assert_eq!(unsafe { std::slice::from_raw_parts(values, 4) }, expected);
            frames
        });
        assert_eq!(accepted, 2);
        for (frames, channels) in [(i32::MAX, 2), (3, 2)] {
            assert_eq!(
                with_jit_audio_f32_interleaved(&samples, frames, channels, |_, _| {
                    panic!("an overflowing or oversized sample count must not reach the runtime")
                }),
                0
            );
        }
    }

    #[test]
    fn runtime_state_snapshot_restores_owned_memory_without_reading_borrowed_memory() {
        let _lock = test_lock();
        clear_registered_global_memory();
        clear_jit_i32_global_table();
        clear_jit_f32_global_table();
        clear_jit_f64_global_table();
        clear_jit_i32_array_global_table();
        clear_jit_f32_array_global_table();
        clear_jit_f64_array_global_table();

        register_global_i32_ptr(1, std::ptr::null_mut());
        register_global_u8_array(2, 0, std::ptr::null_mut(), 4);
        let mut scalar = 7i32;
        let mut bytes = vec![1u8, 2, 3, 4];
        register_global_i32_ptr(10, &mut scalar);
        register_global_u8_array(20, 0, bytes.as_mut_ptr(), bytes.len());
        register_global_i32_array(21, 0, 1usize as *mut i32, 4);
        stasis_jit_global_i32_store(30, 9);
        stasis_jit_global_f32_array_store(40, 2, 0, 1.5);
        assert!(snapshot_jit_runtime_state_bounded(1)
            .expect_err("snapshot should be bounded")
            .contains("limit"));
        let snapshot = snapshot_jit_runtime_state();

        scalar = 70;
        bytes.copy_from_slice(&[9, 9, 9, 9]);
        stasis_jit_global_i32_store(30, 90);
        stasis_jit_global_i32_store(31, 100);
        stasis_jit_global_f32_array_store(40, 2, 0, 8.5);
        restore_jit_runtime_state(&snapshot);

        assert_eq!(scalar, 70);
        assert_eq!(bytes, vec![9, 9, 9, 9]);
        assert_eq!(stasis_jit_global_i32_load(30), 9);
        assert_eq!(stasis_jit_global_i32_load(31), 0);
        assert_eq!(stasis_jit_global_f32_array_load(40, 2, 0), 1.5);
    }

    #[test]
    fn runtime_state_snapshot_does_not_reclaim_scalar_replaced_by_host_memory() {
        let _lock = test_lock();
        clear_registered_global_memory();
        let key = 76;
        ensure_owned_i32_scalar_with_initial(key, 0).expect("provision owned scalar");
        stasis_jit_global_i32_store(key, 7);

        let mut borrowed = 11;
        register_global_i32_ptr(key, &mut borrowed);
        let snapshot = snapshot_jit_runtime_state();
        borrowed = 13;
        restore_jit_runtime_state(&snapshot);

        assert_eq!(borrowed, 13);
        assert_eq!(stasis_jit_global_i32_load(key), 13);
        clear_registered_global_memory();
    }

    #[test]
    fn direct_storage_defaults_only_fill_new_owned_slots() {
        let _lock = test_lock();
        clear_registered_global_memory();

        let bool_path = 0x6400_0001;
        provision_direct_scalar_storage_with_default(JitStorageKind::I32, bool_path, Some(1))
            .expect("provision bool-backed scalar with true default");
        assert_eq!(stasis_jit_global_i32_load(bool_path), 1);
        stasis_jit_global_i32_store(bool_path, 0);
        provision_direct_scalar_storage_with_default(JitStorageKind::I32, bool_path, Some(1))
            .expect("reprovision existing bool-backed scalar");
        assert_eq!(stasis_jit_global_i32_load(bool_path), 0);

        let fallback_path = 0x6400_0006;
        stasis_jit_global_i32_store(fallback_path, 37);
        provision_direct_scalar_storage_with_default(JitStorageKind::I32, fallback_path, Some(19))
            .expect("provision scalar with fallback value");
        assert_eq!(
            stasis_jit_global_i32_load(fallback_path),
            37,
            "a preexisting fallback value must take precedence over a declaration default"
        );

        let byte_path = 0x6400_0002;
        provision_direct_scalar_storage_with_default(JitStorageKind::U8, byte_path, Some(0xa5))
            .expect("provision u8 scalar with default");
        assert_eq!(
            owned_u8_arrays()
                .lock()
                .expect("owned u8 array table")
                .get(&(byte_path, 0))
                .cloned(),
            Some(vec![0xa5])
        );

        let short_path = 0x6400_0003;
        provision_direct_scalar_storage_with_default(JitStorageKind::U16, short_path, Some(0x1234))
            .expect("provision u16 scalar with default");
        assert_eq!(
            owned_u16_arrays()
                .lock()
                .expect("owned u16 array table")
                .get(&(short_path, 0))
                .cloned(),
            Some(vec![0x1234])
        );

        let collection = 0x6400_0004;
        let lane = 0x64;
        provision_direct_array_storage_with_default(
            JitStorageKind::U8,
            collection,
            lane,
            2,
            Some(0x31),
        )
        .expect("allocate u8 SoA lane with field default");
        owned_u8_arrays()
            .lock()
            .expect("owned u8 array table")
            .get_mut(&(collection, lane))
            .expect("new u8 lane")
            .copy_from_slice(&[0x11, 0x22]);
        provision_direct_array_storage_with_default(
            JitStorageKind::U8,
            collection,
            lane,
            4,
            Some(0x77),
        )
        .expect("grow u8 SoA lane with field default");
        assert_eq!(
            owned_u8_arrays()
                .lock()
                .expect("owned u8 array table")
                .get(&(collection, lane))
                .cloned(),
            Some(vec![0x11, 0x22, 0x77, 0x77])
        );

        let float_path = 0x6400_0005;
        let float_bits = 0x3dcccccd;
        provision_direct_scalar_storage_with_default(
            JitStorageKind::F32,
            float_path,
            Some(float_bits),
        )
        .expect("provision f32 scalar from exact bits");
        assert_eq!(
            stasis_jit_global_f32_load(float_path).to_bits(),
            float_bits as u32
        );

        clear_registered_global_memory();
    }

    #[test]
    fn direct_storage_defaults_preserve_integer_fallback_values() {
        let _lock = test_lock();
        clear_registered_global_memory();

        let byte_path = 0x6500_0001;
        stasis_jit_global_i32_array_store(byte_path, 0, 0, 0x1a5);
        provision_direct_scalar_storage_with_default(JitStorageKind::U8, byte_path, Some(0x22))
            .expect("provision u8 scalar over an existing i32 fallback");
        assert_eq!(stasis_jit_global_i32_array_load(byte_path, 0, 0), 0xa5);
        assert_eq!(stasis_jit_global_i32_array_load(byte_path, 0, -1), 0);

        let short_path = 0x6500_0002;
        stasis_jit_global_i32_array_store(short_path, 0, 0, 0x1_2345);
        provision_direct_scalar_storage_with_default(JitStorageKind::U16, short_path, Some(0x22))
            .expect("provision u16 scalar over an existing i32 fallback");
        assert_eq!(stasis_jit_global_i32_array_load(short_path, 0, 0), 0x2345);
        assert_eq!(stasis_jit_global_i32_array_load(short_path, 0, 1), 0);

        let byte_collection = 0x6500_0003;
        let byte_lane = 0x65;
        stasis_jit_global_i32_array_store(byte_collection, byte_lane, 0, 0x111);
        stasis_jit_global_i32_array_store(byte_collection, byte_lane, 1, 0x222);
        stasis_jit_global_i32_array_store(byte_collection, byte_lane, 3, 0x444);
        stasis_jit_global_i32_array_store(byte_collection, byte_lane, -1, 0x555);
        provision_direct_array_storage_with_default(
            JitStorageKind::U8,
            byte_collection,
            byte_lane,
            2,
            Some(0x31),
        )
        .expect("provision u8 lane over existing fallback entries");
        assert_eq!(
            stasis_jit_global_i32_array_load(byte_collection, byte_lane, 0),
            0x11
        );
        assert_eq!(
            stasis_jit_global_i32_array_load(byte_collection, byte_lane, 1),
            0x22
        );
        assert_eq!(
            stasis_jit_global_i32_array_load(byte_collection, byte_lane, 2),
            0,
            "out-of-range loads stay zero before the lane grows"
        );
        assert_eq!(
            stasis_jit_global_i32_array_load(byte_collection, byte_lane, -1),
            0,
            "negative indices stay guarded"
        );
        provision_direct_array_storage_with_default(
            JitStorageKind::U8,
            byte_collection,
            byte_lane,
            4,
            Some(0x77),
        )
        .expect("grow u8 lane and apply a new default only to the tail");
        assert_eq!(
            (0..4)
                .map(|index| stasis_jit_global_i32_array_load(byte_collection, byte_lane, index))
                .collect::<Vec<_>>(),
            vec![0x11, 0x22, 0x77, 0x44]
        );

        let short_collection = 0x6500_0004;
        let short_lane = 0x66;
        stasis_jit_global_i32_array_store(short_collection, short_lane, 0, 0x1_0001);
        stasis_jit_global_i32_array_store(short_collection, short_lane, 2, 0x2_0003);
        stasis_jit_global_i32_array_store(short_collection, short_lane, 4, 0x4_0005);
        stasis_jit_global_i32_array_store(short_collection, short_lane, -1, 0x6_0007);
        provision_direct_array_storage_with_default(
            JitStorageKind::U16,
            short_collection,
            short_lane,
            3,
            Some(0x51),
        )
        .expect("provision u16 lane over existing fallback entries");
        assert_eq!(
            stasis_jit_global_i32_array_load(short_collection, short_lane, 3),
            0,
            "u16 lane out-of-range loads stay zero"
        );
        assert_eq!(
            stasis_jit_global_i32_array_load(short_collection, short_lane, -1),
            0,
            "u16 lane negative indices stay guarded"
        );
        provision_direct_array_storage_with_default(
            JitStorageKind::U16,
            short_collection,
            short_lane,
            5,
            Some(0x77),
        )
        .expect("grow u16 lane and migrate newly in-range fallback values");
        assert_eq!(
            (0..5)
                .map(|index| stasis_jit_global_i32_array_load(short_collection, short_lane, index))
                .collect::<Vec<_>>(),
            vec![1, 0x51, 3, 0x77, 5]
        );

        clear_registered_global_memory();
    }

    #[test]
    fn runtime_state_rollback_leaves_borrowed_storage_descriptor_unchanged() {
        let _lock = test_lock();
        clear_registered_global_memory();
        let key = 77;
        let mut original = [3, 5];
        register_global_i32_array(key, 0, original.as_mut_ptr(), original.len());
        let slot_address = direct_array_storage_slot_address(JitStorageKind::I32, key, 0)
            .expect("reserve direct slot");
        let snapshot = snapshot_jit_runtime_state();

        let mut replacement = [9, 8, 7, 6];
        register_global_i32_array(key, 0, replacement.as_mut_ptr(), replacement.len());
        let slot = unsafe { &*(slot_address as *const JitStorageSlot) };
        assert_eq!(slot.data, replacement.as_ptr() as usize);
        assert_eq!(slot.len, replacement.len());

        restore_jit_runtime_state(&snapshot);
        let slot = unsafe { &*(slot_address as *const JitStorageSlot) };
        assert_eq!(slot.data, replacement.as_ptr() as usize);
        assert_eq!(slot.len, replacement.len());
        assert_eq!(unsafe { *(slot.data as *const i32).add(1) }, 8);
        clear_registered_global_memory();
    }

    #[test]
    fn direct_array_growth_is_rejected_during_guest_execution() {
        let _lock = test_lock();
        clear_registered_global_memory();
        let key = 78;
        let mut values = [3, 5];
        register_global_i32_array(key, 0, values.as_mut_ptr(), values.len());
        let slot_address = direct_array_storage_slot_address(JitStorageKind::I32, key, 0)
            .expect("reserve direct slot");

        {
            let _execution = JitExecutionGuard::enter();
            let error = ensure_jit_i32_array_capacity(key, 0, 4)
                .expect_err("growth must not rebind direct storage during guest execution");
            assert!(error.contains("between guest execution windows"));
            assert!(stasis_jit_global_i32_array_ptr(key, 0, 4).is_null());
        }

        let slot = unsafe { &*(slot_address as *const JitStorageSlot) };
        assert_eq!(slot.data, values.as_ptr() as usize);
        assert_eq!(slot.len, values.len());
        assert_eq!(values, [3, 5]);
        clear_registered_global_memory();
    }

    #[test]
    fn jit_collection_meta_load_reads_string_literal_lengths() {
        let _lock = test_lock();
        clear_registered_global_memory();
        clear_jit_i32_global_table();
        clear_jit_i32_array_global_table();
        clear_jit_string_literal_table();

        upsert_jit_string_literal(1234, "hello");

        assert_eq!(stasis_jit_collection_i32_load(1234, 1), 5);
        assert_eq!(stasis_jit_collection_i32_load(1234, 2), 5);
        assert_eq!(stasis_jit_collection_i32_load(1234, 3), 5);
    }

    #[test]
    fn external_url_validates_before_host_dispatch_and_bounds_guest_copy() {
        let _lock = test_lock();
        // A deterministic embedded host never launches a browser.
        set_external_url_host(Some(|url| {
            assert_eq!(url, b"https://www.maddoxlabs.com/");
            0
        }));
        let open = |url: &str| {
            let mut text = TextWords::new(url);
            let (data, len, length, chars) = text.words();
            // SAFETY: the words describe the live buffer above.
            unsafe { stasis_jit_open_external_url(data, len, length, chars) }
        };
        assert_eq!(open("https://www.maddoxlabs.com/"), 0);
        for invalid in [
            "javascript:alert(1)",
            "https://example.com/\n",
            "https://",
            "https://user@example.com/",
        ] {
            assert_eq!(open(invalid), -1, "{invalid:?}");
        }
        assert_eq!(
            open(&format!("https://example.com/{}", "a".repeat(2048))),
            -1
        );
        // A length cell beyond the capacity is rejected, never read.
        let mut text = TextWords::new("https://www.maddoxlabs.com/");
        text.length = i32::MAX;
        let (data, len, length, chars) = text.words();
        // SAFETY: the words describe the live buffer; the oversized length is rejected.
        assert_eq!(
            unsafe { stasis_jit_open_external_url(data, len, length, chars) },
            -1
        );
        assert_eq!(
            unsafe {
                stasis_jit_open_external_url(
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            },
            -1
        );
        set_external_url_host(None);
    }

    #[test]
    fn jit_global_i32_array_load_reads_string_literal_bytes_with_safe_bounds() {
        let _lock = test_lock();
        clear_registered_global_memory();
        clear_jit_i32_global_table();
        clear_jit_i32_array_global_table();
        clear_jit_string_literal_table();

        let literal_id = 0x1357_2468i32;
        upsert_jit_string_literal(literal_id, "52%");

        assert_eq!(
            stasis_jit_global_i32_array_load(literal_id, 0, 0),
            i32::from(b'5')
        );
        assert_eq!(
            stasis_jit_global_i32_array_load(literal_id, 0, 1),
            i32::from(b'2')
        );
        assert_eq!(
            stasis_jit_global_i32_array_load(literal_id, 0, 2),
            i32::from(b'%')
        );
        assert_eq!(stasis_jit_global_i32_array_load(literal_id, 0, 3), 0);
        assert_eq!(stasis_jit_global_i32_array_load(literal_id, 0, -1), 0);

        clear_jit_string_literal_table();
    }

    #[test]
    fn jit_global_i32_array_load_prefers_runtime_arrays_over_literal_hash_collisions() {
        let _lock = test_lock();
        clear_registered_global_memory();
        clear_jit_i32_global_table();
        clear_jit_i32_array_global_table();
        clear_jit_string_literal_table();

        let shared_id = 0x2468_1357i32;
        upsert_jit_string_literal(shared_id, "literal");

        stasis_jit_global_i32_array_store(shared_id, 0, 0, 81);
        let mut registered = [91i32, 92];
        register_global_i32_array(shared_id, 0, registered.as_mut_ptr(), registered.len());

        assert_eq!(stasis_jit_global_i32_array_load(shared_id, 0, 0), 91);
        assert_eq!(stasis_jit_global_i32_array_load(shared_id, 0, 1), 92);

        clear_registered_global_memory();
        assert_eq!(stasis_jit_global_i32_array_load(shared_id, 0, 0), 81);
        assert_eq!(stasis_jit_global_i32_array_load(shared_id, 0, 1), 0);

        clear_jit_i32_array_global_table();
        clear_jit_string_literal_table();
    }

    #[test]
    fn jit_memcpy_u8_copies_text_bytes_and_clamps_to_both_arrays() {
        let mut source = TextWords::new("field");
        let mut bytes = [0u8; 8];
        let (sd, sl, sn, sc) = source.words();
        let (dd, dl, dn, dc) = array_words(&mut bytes);
        // SAFETY: the words describe the live buffers above.
        unsafe { stasis_jit_sys_memcpy_u8(dd, dl, dn, dc, 1, sd, sl, sn, sc, 1, 3) };
        assert_eq!(&bytes, b"\0iel\0\0\0\0");
        // Reads past the source yield zero; writes past the destination are dropped.
        // SAFETY: as above.
        unsafe { stasis_jit_sys_memcpy_u8(dd, dl, dn, dc, 6, sd, sl, sn, sc, 3, 5) };
        assert_eq!(&bytes, b"\0iel\0\0ld");
    }

    #[test]
    fn jit_memmove_i32_and_f32_copy_overlapping_ranges() {
        let mut ints = [1, 2, 3, 4, 5];
        let (d, l, n, c) = array_words(&mut ints);
        // SAFETY: the words describe the live array; source and destination are the same array.
        unsafe { stasis_jit_sys_memmove_i32(d, l, n, c, 1, d, l, n, c, 0, 4) };
        assert_eq!(ints, [1, 1, 2, 3, 4]);
        let mut floats = [1.0f32, 2.0, 3.0];
        let (d, l, n, c) = array_words(&mut floats);
        // SAFETY: as above.
        unsafe { stasis_jit_sys_memcpy_f32(d, l, n, c, 0, d, l, n, c, 1, 2) };
        assert_eq!(floats, [2.0, 3.0, 3.0]);
    }

    #[test]
    fn byte_operations_use_the_array_in_place() {
        let mut text = TextWords::new("ab\u{e9}d");
        let (d, l, n, c) = text.words();
        // SAFETY: the words describe the live buffer above.
        unsafe {
            assert_eq!(
                stasis_jit_sys_index_of_u8(d, l, n, c, 0, 5, i32::from(b'd')),
                4
            );
            assert_eq!(
                stasis_jit_sys_index_of_u8(d, l, n, c, 0, 5, i32::from(b'z')),
                -1
            );
            assert_eq!(stasis_jit_sys_index_of_non_ascii_u8(d, l, n, c, 0, 5), 2);
            assert_eq!(stasis_jit_sys_index_of_non_ascii_u8(d, l, n, c, 0, 2), -1);
        }
        let mut bytes = [9u8; 6];
        let mut source = *b"xyz";
        let (bd, bl, bn, bc) = array_words(&mut bytes);
        let (sd, sl, sn, sc) = array_words(&mut source);
        // SAFETY: the words describe the live arrays above.
        unsafe {
            stasis_jit_sys_fill_u8(bd, bl, bn, bc, 1, 2, 0);
            stasis_jit_sys_copy_u8(bd, bl, bn, bc, 3, sd, sl, sn, sc, 0, 3);
        }
        assert_eq!(&bytes, b"\x09\0\0xyz");
    }

    #[test]
    fn published_indexed_pixels_expand_through_the_palette() {
        let indices = [9u8, 0, 1, 2, 1];
        let palette = [0x0b0a_12ffu32 as i32, 0xf5b0_43ffu32 as i32, 0];

        let rgba = indexed_pixels_to_rgba(&indices, 1, 2, 2, &palette).expect("valid image");
        assert_eq!(
            rgba,
            [0x0b, 0x0a, 0x12, 0xff, 0xf5, 0xb0, 0x43, 0xff, 0, 0, 0, 0, 0xf5, 0xb0, 0x43, 0xff,]
        );
        // Index 9 is outside the palette.
        assert!(indexed_pixels_to_rgba(&indices, 0, 2, 2, &palette).is_err());
        // The range runs past the end of the indices, and an empty image is rejected.
        assert!(indexed_pixels_to_rgba(&indices, 2, 2, 2, &palette).is_err());
        assert!(indexed_pixels_to_rgba(&indices, 0, 0, 1, &palette).is_err());
        let packed = packed_pixels_to_rgba(&palette, 1, 2, 1).expect("valid pixels");
        assert_eq!(packed, [0xf5, 0xb0, 0x43, 0xff, 0, 0, 0, 0]);
        assert!(packed_pixels_to_rgba(&palette, 2, 2, 1).is_err());
    }

    #[test]
    fn staged_string_literals_do_not_mutate_live_table_before_publish() {
        let _lock = test_lock();
        clear_jit_string_literal_table();
        upsert_jit_string_literal(1, "live");

        begin_jit_string_literal_staging().expect("begin staging");
        upsert_jit_string_literal(2, "candidate");
        assert_eq!(jit_string_literal_value(1).as_deref(), Some("live"));
        assert_eq!(jit_string_literal_value(2), None);
        let staged = finish_jit_string_literal_staging().expect("finish staging");

        replace_jit_string_literal_table(&staged);
        assert_eq!(jit_string_literal_value(1), None);
        assert_eq!(jit_string_literal_value(2).as_deref(), Some("candidate"));

        begin_jit_string_literal_staging().expect("begin collision staging");
        upsert_jit_string_literal(3, "first");
        upsert_jit_string_literal(3, "second");
        assert!(finish_jit_string_literal_staging()
            .expect_err("hash collision")
            .contains("collision"));
        assert_eq!(jit_string_literal_value(3), None);
    }

    #[test]
    fn jit_string_value_copies_handles_and_rejects_invalid_utf8_and_lengths() {
        let _lock = test_lock();
        clear_registered_global_memory();
        clear_jit_i32_global_table();
        clear_jit_i32_array_global_table();
        clear_jit_string_literal_table();
        let handle = 0x44556677;
        upsert_jit_string_literal(handle, "literal");
        assert_eq!(jit_string_value(handle).unwrap(), "literal");
        assert!(jit_string_value(handle + 1).is_err());
        stasis_jit_collection_i32_store(handle, 1, 2);
        stasis_jit_global_i32_array_store(handle, 0, 0, 195);
        stasis_jit_global_i32_array_store(handle, 0, 1, 169);
        assert_eq!(jit_string_value(handle).unwrap(), "é");
        stasis_jit_global_i32_array_store(handle, 0, 0, 255);
        assert!(jit_string_value(handle).unwrap_err().contains("UTF-8"));
        stasis_jit_collection_i32_store(handle, 1, -1);
        assert!(jit_string_value(handle).is_err());
        stasis_jit_collection_i32_store(handle, 1, 1_048_577);
        assert!(jit_string_value(handle).is_err());
        clear_jit_i32_global_table();
        clear_jit_i32_array_global_table();
        clear_jit_string_literal_table();
    }

    #[test]
    fn platform_service_jit_bridge_reports_unsupported_without_an_adapter() {
        let _lock = test_lock();
        let mut key = TextWords::new("power_up");
        let mut fields = [0i32; 5];
        let mut text = TextWords::empty(32);
        text.length = 7;
        text.char_length = 7;
        let (kd, kl, kn, kc) = key.words();
        let (fd, fl, fnn, fc) = array_words(&mut fields);
        let (td, tl, tn, tc) = text.words();

        // SAFETY: the words describe the live buffers above.
        unsafe {
            assert_eq!(
                stasis_jit_platform_service_submit(1, 2, 77, kd, kl, kn, kc, 8),
                1
            );
            assert_eq!(
                stasis_jit_platform_service_poll(fd, fl, fnn, fc, 5, td, tl, tn, tc, 32),
                1
            );
        }
        assert_eq!(fields, [1, 2, 77, 4, 0]);
        assert_eq!((text.length, text.char_length), (0, 0));
        let (fd, fl, fnn, fc) = array_words(&mut fields);
        let (td, tl, tn, tc) = text.words();
        // SAFETY: as above.
        assert_eq!(
            unsafe { stasis_jit_platform_service_poll(fd, fl, fnn, fc, 5, td, tl, tn, tc, 32) },
            0
        );
    }

    #[test]
    fn jit_profiler_aggregates_nested_inclusive_and_exclusive_time() {
        let _lock = test_lock();
        enable_jit_profiler();
        stasis_jit_profile_frame_enter(11);
        stasis_jit_profile_frame_enter(22);
        let mut value = 0_u64;
        for i in 0..10_000_u64 {
            value = std::hint::black_box(value.wrapping_add(i));
        }
        stasis_jit_profile_frame_leave(22);
        stasis_jit_profile_frame_leave(11);
        std::hint::black_box(value);
        disable_jit_profiler();

        let samples = jit_profile_snapshot();
        let parent = samples
            .iter()
            .find(|sample| sample.function_id == 11)
            .expect("parent sample");
        let child = samples
            .iter()
            .find(|sample| sample.function_id == 22)
            .expect("child sample");
        assert_eq!(parent.calls, 1);
        assert_eq!(child.calls, 1);
        assert!(parent.inclusive_ns >= child.inclusive_ns);
        assert!(parent.inclusive_ns >= parent.exclusive_ns);
        assert!(child.inclusive_ns >= child.exclusive_ns);
        assert_eq!(parent.max_inclusive_ns, parent.inclusive_ns);

        reset_jit_profile();
        assert!(jit_profile_snapshot().is_empty());
    }

    #[test]
    fn jit_profiler_keeps_tick_and_render_roots_separate_and_restores_scope() {
        let _lock = test_lock();
        enable_jit_profiler();
        {
            let frame = JitProfileFrameGuard::enter(1);
            let _tick = JitProfileRootGuard::enter(JitProfileRoot::Tick);
            for _ in 0..2 {
                stasis_jit_profile_frame_enter(44);
                spend_one_clock_tick();
                stasis_jit_profile_frame_leave(44);
            }
            drop(_tick);
            let frame_samples = frame.commit();
            assert_eq!(frame_samples.len(), 1);
            assert_eq!(frame_samples[0].root, JitProfileRoot::Tick);
            assert_eq!(frame_samples[0].calls, 2);
            assert!(frame_samples[0].inclusive_ns > 0);
        }
        assert_eq!(JIT_PROFILE_ROOT.with(Cell::get), JitProfileRoot::Unscoped);
        {
            let frame = JitProfileFrameGuard::enter(2);
            let _render = JitProfileRootGuard::enter(JitProfileRoot::Render);
            stasis_jit_profile_frame_enter(44);
            spend_one_clock_tick();
            stasis_jit_profile_frame_leave(44);
            drop(_render);
            let frame_samples = frame.commit();
            assert_eq!(frame_samples.len(), 1);
            assert_eq!(frame_samples[0].root, JitProfileRoot::Render);
            assert_eq!(frame_samples[0].calls, 1);
            assert!(frame_samples[0].inclusive_ns > 0);
        }
        disable_jit_profiler();

        let samples = jit_profile_snapshot();
        let tick = samples
            .iter()
            .find(|sample| sample.root == JitProfileRoot::Tick && sample.function_id == 44)
            .expect("tick helper sample");
        let render = samples
            .iter()
            .find(|sample| sample.root == JitProfileRoot::Render && sample.function_id == 44)
            .expect("render helper sample");
        assert_eq!(tick.calls, 2);
        assert_eq!(render.calls, 1);
        assert!(tick.inclusive_ns > 0);
        assert!(render.inclusive_ns > 0);
        reset_jit_profile();
    }

    #[test]
    fn jit_profiler_discards_function_costs_for_uncommitted_frame() {
        let _lock = test_lock();
        enable_jit_profiler();
        {
            let _frame = JitProfileFrameGuard::enter(7);
            let _root = JitProfileRootGuard::enter(JitProfileRoot::Tick);
            stasis_jit_profile_frame_enter(55);
            std::hint::black_box(55);
            stasis_jit_profile_frame_leave(55);
        }
        assert!(jit_profile_snapshot().is_empty());

        {
            let frame = JitProfileFrameGuard::enter(8);
            let _root = JitProfileRootGuard::enter(JitProfileRoot::Render);
            stasis_jit_profile_frame_enter(55);
            spend_one_clock_tick();
            stasis_jit_profile_frame_leave(55);
            let frame_samples = frame.commit();
            assert_eq!(frame_samples.len(), 1);
            assert_eq!(frame_samples[0].root, JitProfileRoot::Render);
        }
        disable_jit_profiler();
        let samples = jit_profile_snapshot();
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].root, JitProfileRoot::Render);
        assert_eq!(samples[0].function_id, 55);
        assert_eq!(samples[0].calls, 1);
        assert!(samples[0].inclusive_ns > 0);
        reset_jit_profile();
    }

    #[test]
    fn committing_inner_profile_frame_restores_outer_frame_scope() {
        let _lock = test_lock();
        enable_jit_profiler();
        let outer = JitProfileFrameGuard::enter(100);
        let _root = JitProfileRootGuard::enter(JitProfileRoot::Tick);
        let inner = JitProfileFrameGuard::enter(101);
        stasis_jit_profile_frame_enter(60);
        std::hint::black_box(60);
        stasis_jit_profile_frame_leave(60);
        let inner_samples = inner.commit();
        assert_eq!(inner_samples.len(), 1);
        assert_eq!(
            JIT_PROFILE_CURRENT_FRAME.with(Cell::get),
            Some(100),
            "commit must restore the enclosing staged frame before returning"
        );

        stasis_jit_profile_frame_enter(61);
        std::hint::black_box(61);
        stasis_jit_profile_frame_leave(61);
        let outer_samples = outer.commit();
        assert_eq!(outer_samples.len(), 1);
        assert_eq!(outer_samples[0].function_id, 61);
        assert!(JIT_PROFILE_STATE.with(|state| state.borrow().pending_frames.is_empty()));
        disable_jit_profiler();
        let samples = jit_profile_snapshot();
        assert_eq!(samples.len(), 2);
        assert!(samples.iter().any(|sample| sample.function_id == 60));
        assert!(samples.iter().any(|sample| sample.function_id == 61));
        reset_jit_profile();
    }

    #[test]
    fn performance_metrics_v1_rust_layout_matches_native_header_contract() {
        use std::mem::{offset_of, size_of};

        assert_eq!(STASIS_PERF_METRICS_VERSION_V1, 1);
        assert_eq!(STASIS_PERF_UNAVAILABLE, u32::MAX);
        assert_eq!(size_of::<StasisPerformanceMetricsV1>(), 96);
        assert_eq!(
            [
                offset_of!(StasisPerformanceMetricsV1, version),
                offset_of!(StasisPerformanceMetricsV1, size),
                offset_of!(StasisPerformanceMetricsV1, tick_us),
                offset_of!(StasisPerformanceMetricsV1, guest_render_us),
                offset_of!(StasisPerformanceMetricsV1, host_replay_us),
                offset_of!(StasisPerformanceMetricsV1, render_prep_us),
                offset_of!(StasisPerformanceMetricsV1, gpu_submit_us),
                offset_of!(StasisPerformanceMetricsV1, gpu_execution_us),
                offset_of!(StasisPerformanceMetricsV1, frame_work_us),
                offset_of!(StasisPerformanceMetricsV1, present_wait_us),
                offset_of!(StasisPerformanceMetricsV1, commands),
                offset_of!(StasisPerformanceMetricsV1, lines),
                offset_of!(StasisPerformanceMetricsV1, rectangles),
                offset_of!(StasisPerformanceMetricsV1, sprites),
                offset_of!(StasisPerformanceMetricsV1, text),
                offset_of!(StasisPerformanceMetricsV1, instances),
                offset_of!(StasisPerformanceMetricsV1, batches),
                offset_of!(StasisPerformanceMetricsV1, draw_calls),
                offset_of!(StasisPerformanceMetricsV1, texture_switches),
                offset_of!(StasisPerformanceMetricsV1, uploaded_bytes),
                offset_of!(StasisPerformanceMetricsV1, backend),
            ],
            [0, 4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 44, 48, 52, 56, 60, 64, 68, 72, 76, 80]
        );
        let header = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../runtime/stasis_performance_metrics.h"
        ));
        assert!(header.contains("#define STASIS_PERF_METRICS_VERSION 1u"));
        assert!(header.contains("#define STASIS_PERF_UNAVAILABLE UINT32_MAX"));
        assert!(header.contains("char backend[STASIS_PERF_BACKEND_MAX];"));
    }

    #[test]
    fn jit_profiler_merges_samples_from_multiple_threads() {
        let _lock = test_lock();
        enable_jit_profiler();
        let workers: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    for _ in 0..25 {
                        stasis_jit_profile_frame_enter(33);
                        spend_one_clock_tick();
                        stasis_jit_profile_frame_leave(33);
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().expect("profile worker");
        }
        disable_jit_profiler();

        let samples = jit_profile_snapshot();
        let sample = samples
            .iter()
            .find(|sample| sample.function_id == 33)
            .expect("cross-thread sample");
        assert_eq!(sample.calls, 100);
        assert!(sample.inclusive_ns >= sample.exclusive_ns);
        assert!(sample.max_inclusive_ns > 0);
    }

    extern "C" fn host_entry_one() -> i32 {
        1
    }

    extern "C" fn host_entry_two() -> i32 {
        2
    }

    extern "C" fn add_frame(frame: i32) -> i32 {
        frame.saturating_add(7)
    }

    #[test]
    fn invokes_single_i32_to_i32_guest_abi() {
        let address = add_frame as *const () as usize;
        assert_eq!(invoke_i32_to_i32(address, 35), Ok(42));
        assert!(invoke_i32_to_i32(0, 0)
            .expect_err("null invocation must fail")
            .contains("null function pointer"));
    }

    #[cfg(windows)]
    #[test]
    fn native_focus_request_targets_live_game_window_without_stopping_frames() {
        type InitWindow = extern "system" fn(i32, i32, *const c_char) -> i32;
        type FrameBoundary = extern "system" fn();
        type ShouldQuit = extern "system" fn() -> i32;

        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("canonical repository root");
        let runtime = std::env::var_os("STASIS_RUNTIME_DLL_PATH")
            .map(PathBuf::from)
            .filter(|path| path.is_file())
            .or_else(|| {
                [
                    root.join("runtime/build/bin/stasis_graphics.dll"),
                    root.join("runtime/build/bin/Release/stasis_graphics.dll"),
                ]
                .into_iter()
                .find(|path| path.is_file())
            });
        let Some(runtime) = runtime else {
            eprintln!("native game-focus integration skipped: graphics runtime is unavailable");
            return;
        };
        let _guard = test_lock();
        let library = Library::load(&runtime).expect("load graphics runtime");
        let init_window: InitWindow = unsafe {
            std::mem::transmute(
                library
                    .symbol_address("stasis_init_window")
                    .expect("resolve stasis_init_window"),
            )
        };
        let begin_frame: FrameBoundary = unsafe {
            std::mem::transmute(
                library
                    .symbol_address("stasis_begin_frame")
                    .expect("resolve stasis_begin_frame"),
            )
        };
        let end_frame: FrameBoundary = unsafe {
            std::mem::transmute(
                library
                    .symbol_address("stasis_end_frame")
                    .expect("resolve stasis_end_frame"),
            )
        };
        let should_quit: ShouldQuit = unsafe {
            std::mem::transmute(
                library
                    .symbol_address("stasis_should_quit")
                    .expect("resolve stasis_should_quit"),
            )
        };

        assert_eq!(
            focus_runtime_game_window().expect_err("focus before game window"),
            "graphics runtime rejected the game-window focus request"
        );
        let title = CString::new("Stasis native focus integration").expect("window title");
        assert_eq!(
            init_window(320, 180, title.as_ptr()),
            1,
            "initialize window"
        );

        begin_frame();
        end_frame();
        let _focused_immediately =
            focus_runtime_game_window().expect("live window must accept focus request");
        begin_frame();
        end_frame();
        assert_eq!(
            should_quit(),
            0,
            "focus transfer must not interrupt the game frame loop"
        );
    }

    #[test]
    fn host_entry_trampolines_publish_one_immutable_target_table() {
        let _lock = test_lock();
        let tick_trampoline = jit_host_tick_trampoline_ptr();
        let render_trampoline = jit_host_render_trampoline_ptr();
        begin_jit_host_entry_session(JitHostEntryTargets {
            revision: 41,
            main: host_entry_one as *const () as usize,
            tick: host_entry_one as *const () as usize,
            render: host_entry_one as *const () as usize,
            render_construction_reset: None,
            render_construction_finish: None,
            on_code_swap: None,
        })
        .expect("publish first host-entry table");
        assert_eq!(invoke_noarg_i32(tick_trampoline), Ok(1));
        assert_eq!(invoke_noarg_i32(render_trampoline), Ok(1));

        publish_jit_host_entry_targets(JitHostEntryTargets {
            revision: 42,
            main: host_entry_two as *const () as usize,
            tick: host_entry_two as *const () as usize,
            render: host_entry_two as *const () as usize,
            render_construction_reset: None,
            render_construction_finish: None,
            on_code_swap: None,
        })
        .expect("publish second host-entry table");
        assert_eq!(jit_host_tick_trampoline_ptr(), tick_trampoline);
        assert_eq!(jit_host_render_trampoline_ptr(), render_trampoline);
        assert_eq!(invoke_noarg_i32(tick_trampoline), Ok(2));
        assert_eq!(invoke_noarg_i32(render_trampoline), Ok(2));
        assert_eq!(jit_host_entry_targets().unwrap().revision, 42);
        assert!(publish_jit_host_entry_targets(JitHostEntryTargets {
            revision: 41,
            main: host_entry_one as *const () as usize,
            tick: host_entry_one as *const () as usize,
            render: host_entry_one as *const () as usize,
            render_construction_reset: None,
            render_construction_finish: None,
            on_code_swap: None,
        })
        .expect_err("stale publication")
        .contains("stale JIT host-entry revision"));
        assert_eq!(invoke_noarg_i32(tick_trampoline), Ok(2));
    }

    #[cfg(feature = "network")]
    fn supervised_network_test_bundle() -> Vec<u8> {
        stasis_network::StaticBundle::new(vec![stasis_network::BundleFile {
            path: "index.html".to_string(),
            mime: "text/html".to_string(),
            bytes: b"<!doctype html><title>test</title>".to_vec(),
        }])
        .expect("valid test bundle")
        .encode()
        .expect("encode test bundle")
    }

    #[cfg(feature = "network")]
    #[test]
    fn supervised_network_host_guard_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<SupervisedNetworkHostGuard>();
    }

    #[cfg(feature = "network")]
    fn supervised_network_host_join_url() -> String {
        let _lifecycle = network_host_lifecycle_lock();
        let handle = network_host_live_handle_locked().expect("active network host");
        let mut url = [0 as c_char; 513];
        let mut length = 0usize;
        let copied = unsafe {
            stasis_network::stasis_network_host_copy_join_url(
                handle as *mut stasis_network::NetworkHost,
                url.as_mut_ptr(),
                url.len(),
                &mut length,
            )
        };
        assert_eq!(copied, 0, "copy active test host invite");
        assert!(
            (1..=512).contains(&length),
            "test invite has a bounded size"
        );
        let bytes = unsafe { std::slice::from_raw_parts(url.as_ptr().cast::<u8>(), length) };
        String::from_utf8(bytes.to_vec()).unwrap_or_else(|_| panic!("test invite is UTF-8"))
    }

    #[cfg(feature = "network")]
    fn poll_network_host(fields: &mut [i32; 3], payload: &mut [i32]) -> i32 {
        let (fd, fl, fnn, fc) = array_words(fields);
        let (pd, pl, pn, pc) = array_words(payload);
        let capacity = payload.len() as i32;
        // SAFETY: the words describe the live arrays above.
        unsafe { stasis_jit_network_host_poll(fd, fl, fnn, fc, 3, pd, pl, pn, pc, capacity) }
    }

    #[cfg(feature = "network")]
    fn poll_supervised_network_host_message(
        fields: &mut [i32; 3],
        payload: &mut [i32],
    ) -> (i32, Vec<u8>) {
        for _ in 0..500 {
            if poll_network_host(fields, payload) > 0 {
                let [kind, connection, length] = *fields;
                if kind == stasis_network::EventKind::Message as i32 {
                    let bytes = payload[..length as usize]
                        .iter()
                        .map(|value| *value as u8)
                        .collect();
                    return (connection, bytes);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for a JIT network message")
    }

    #[cfg(feature = "network")]
    struct RestoreSupervisionHandle(Option<std::ffi::OsString>);

    #[cfg(feature = "network")]
    impl RestoreSupervisionHandle {
        fn capture() -> Self {
            Self(std::env::var_os(stasis_network::SUPERVISION_HANDLE_ENV))
        }
    }

    #[cfg(feature = "network")]
    impl Drop for RestoreSupervisionHandle {
        fn drop(&mut self) {
            if let Some(value) = self.0.take() {
                std::env::set_var(stasis_network::SUPERVISION_HANDLE_ENV, value);
            } else {
                std::env::remove_var(stasis_network::SUPERVISION_HANDLE_ENV);
            }
        }
    }

    #[cfg(feature = "network")]
    #[test]
    fn supervised_network_host_guard_uses_the_existing_jit_handle_for_live_traffic() {
        let _guard = test_lock();
        let bundle = supervised_network_test_bundle();
        let host = SupervisedNetworkHostGuard::start(&bundle).expect("start supervised host");
        let retained_host = host.clone();
        let port = stasis_jit_network_host_port();
        assert!(port > 0);
        assert_eq!(stasis_jit_network_host_status(), 1);

        let mut busy = TextWords::new("x");
        let (bd, bl, bn, bc) = busy.words();
        assert_eq!(
            // SAFETY: the words describe the live buffer above.
            unsafe { stasis_jit_network_host_start_bind(bd, bl, bn, bc, 1, 0x7f000001) },
            -2,
            "guest start is busy while the guard owns the slot"
        );
        stasis_jit_network_host_stop();
        assert_eq!(stasis_jit_network_host_status(), 1);
        assert_eq!(stasis_jit_network_host_port(), port);

        let join_url = supervised_network_host_join_url();
        let client = stasis_network::client::NetworkClient::new(&join_url)
            .expect("create test peer from the live host invite");
        assert_eq!(client.connect(), 0);
        let mut fields = [0i32; 3];
        let mut payload = vec![0i32; 1024];
        let mut joined_connection = None;
        for _ in 0..500 {
            // The host advances only when the JIT poll path is called, which
            // services the peer handshake as well as queued message events.
            if poll_network_host(&mut fields, &mut payload) > 0
                && fields[0] == stasis_network::EventKind::Connected as i32
            {
                joined_connection = Some(fields[1]);
            }
            if client.status() == stasis_network::client::STATUS_CONNECTED
                && joined_connection.is_some()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(client.status(), stasis_network::client::STATUS_CONNECTED);
        let joined_connection = joined_connection.expect("preserve the JIT Connected event");
        assert_eq!(client.send(b"jit-to-host"), 0);

        let (connection, received) =
            poll_supervised_network_host_message(&mut fields, &mut payload);
        assert!(connection > 0);
        assert_eq!(connection, joined_connection);
        assert_eq!(received.as_slice(), b"jit-to-host");

        let reply = b"host-to-jit";
        let mut reply_values: Vec<i32> = reply.iter().map(|byte| i32::from(*byte)).collect();
        let (rd, rl, rn, rc) = array_words(&mut reply_values);
        assert_eq!(
            // SAFETY: the words describe the live array above.
            unsafe { stasis_jit_network_host_send(connection, rd, rl, rn, rc, reply.len() as i32) },
            0
        );
        let mut peer_payload = [0; 64];
        let mut peer_length = 0;
        for _ in 0..500 {
            let length = client.poll(&mut peer_payload);
            if length > 0 {
                peer_length = length as usize;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(&peer_payload[..peer_length], reply);

        drop(client);
        drop(host);
        assert_eq!(stasis_jit_network_host_status(), 1);
        assert_eq!(stasis_jit_network_host_port(), port);
        drop(retained_host);
        assert_eq!(stasis_jit_network_host_status(), 0);
        assert_eq!(stasis_jit_network_host_port(), 0);
        assert_eq!(NETWORK_HOST_HANDLE.load(Ordering::Acquire), 0);
    }

    #[cfg(feature = "network")]
    #[test]
    fn supervised_network_host_guard_leaves_an_existing_guest_host_running() {
        let _guard = test_lock();
        let bundle = supervised_network_test_bundle();
        let mut bundle_bytes = bundle.clone();
        let (cd, cl, cn, cc) = array_words(&mut bundle_bytes);
        let cleanup = GuestNetworkHostCleanup;
        // SAFETY: the words describe the live array above (a plain `u8[]`: no length cells).
        let guest_port = unsafe {
            stasis_jit_network_host_start_bind(cd, cl, cn, cc, bundle.len() as i32, 0x7f000001)
        };
        assert!(guest_port > 0);

        assert_eq!(
            SupervisedNetworkHostGuard::start(&bundle)
                .expect_err("a running guest host owns the slot"),
            SupervisedNetworkHostError::AlreadyOwned
        );
        assert_eq!(
            SupervisedNetworkHostGuard::start(b"invalid bundle")
                .expect_err("an occupied slot is rejected before parsing a second bundle"),
            SupervisedNetworkHostError::AlreadyOwned
        );
        assert_eq!(stasis_jit_network_host_status(), 1);
        assert_eq!(stasis_jit_network_host_port(), guest_port);

        stasis_jit_network_host_stop();
        assert_eq!(stasis_jit_network_host_status(), 0);
        drop(cleanup);
    }

    #[cfg(feature = "network")]
    struct GuestNetworkHostCleanup;

    #[cfg(feature = "network")]
    impl Drop for GuestNetworkHostCleanup {
        fn drop(&mut self) {
            stasis_jit_network_host_stop();
        }
    }

    #[cfg(feature = "network")]
    #[test]
    fn supervised_network_host_guard_releases_a_failed_start_reservation() {
        let _guard = test_lock();
        let started = AtomicBool::new(false);
        let result = start_supervised_network_host(|| {
            started.store(true, Ordering::Release);
            Err(SupervisedNetworkHostError::StartFailed)
        });
        assert_eq!(result, Err(SupervisedNetworkHostError::StartFailed));
        assert!(started.load(Ordering::Acquire));
        assert_eq!(NETWORK_HOST_HANDLE.load(Ordering::Acquire), 0);
        assert_eq!(NETWORK_HOST_OWNER_ID.load(Ordering::Acquire), 0);

        assert_eq!(
            SupervisedNetworkHostGuard::start(b"invalid bundle")
                .expect_err("reject invalid bundle bytes"),
            SupervisedNetworkHostError::InvalidBundle
        );
        assert_eq!(NETWORK_HOST_HANDLE.load(Ordering::Acquire), 0);
    }

    #[cfg(feature = "network")]
    #[test]
    fn supervised_network_host_guard_cleans_readiness_failure_without_stopping_a_new_owner() {
        let _guard = test_lock();
        let _restore = RestoreSupervisionHandle::capture();
        std::env::remove_var(stasis_network::SUPERVISION_HANDLE_ENV);
        let bundle = supervised_network_test_bundle();
        let failed = SupervisedNetworkHostGuard::start(&bundle).expect("start first host");
        let stale = failed.clone();
        let stale_owner_id = failed.inner.owner_id;
        assert_eq!(
            failed.publish_readiness(),
            Err(SupervisedNetworkHostError::ReadinessUnavailable)
        );
        assert_eq!(stasis_jit_network_host_status(), 0);
        drop(failed);

        let current = SupervisedNetworkHostGuard::start(&bundle).expect("start replacement host");
        let current_port = stasis_jit_network_host_port();
        assert!(current_port > 0);
        assert_ne!(stale_owner_id, current.inner.owner_id);
        {
            let _lifecycle = network_host_lifecycle_lock();
            assert!(
                !release_supervised_network_host_locked(current.inner.handle, stale_owner_id),
                "a stale owner token cannot release a reused pointer"
            );
        }
        drop(stale);
        assert_eq!(stasis_jit_network_host_status(), 1);
        assert_eq!(stasis_jit_network_host_port(), current_port);
        drop(current);
        assert_eq!(stasis_jit_network_host_status(), 0);
    }

    #[cfg(all(feature = "network", windows))]
    #[test]
    fn supervised_network_host_guard_publishes_readiness_once() {
        use std::io::Read;

        let _guard = test_lock();
        let _restore = RestoreSupervisionHandle::capture();
        let bundle = supervised_network_test_bundle();
        let host = SupervisedNetworkHostGuard::start(&bundle).expect("start supervised host");
        let port = stasis_jit_network_host_port();
        let (mut frame_reader, frame_writer) = stasis_network::supervision_windows::pipe_to_child()
            .expect("create private readiness pipe");
        let raw_handle = stasis_network::supervision_windows::raw_handle(&frame_writer).to_string();
        std::env::set_var(stasis_network::SUPERVISION_HANDLE_ENV, raw_handle);
        std::mem::forget(frame_writer);

        host.publish_readiness()
            .expect("publish the private readiness frame");
        assert!(std::env::var_os(stasis_network::SUPERVISION_HANDLE_ENV).is_none());
        let mut prefix = vec![0; stasis_network::SUPERVISION_FRAME_MAGIC.len() + 4];
        frame_reader
            .read_exact(&mut prefix)
            .expect("read readiness frame header");
        assert_eq!(
            &prefix[..stasis_network::SUPERVISION_FRAME_MAGIC.len()],
            stasis_network::SUPERVISION_FRAME_MAGIC
        );
        let length = u32::from_be_bytes(
            prefix[stasis_network::SUPERVISION_FRAME_MAGIC.len()..]
                .try_into()
                .expect("frame length field"),
        ) as usize;
        assert!(
            (1..=512).contains(&length),
            "private invite has a bounded size"
        );
        let mut invite = vec![0; length];
        frame_reader
            .read_exact(&mut invite)
            .expect("read complete private invite");
        assert!(
            invite.starts_with(b"http://127.0.0.1:"),
            "invite is loopback-only"
        );
        invite.fill(0);

        assert_eq!(
            host.publish_readiness(),
            Err(SupervisedNetworkHostError::ReadinessUnavailable)
        );
        assert_eq!(stasis_jit_network_host_status(), 1);
        assert_eq!(stasis_jit_network_host_port(), port);
        drop(host);
        assert_eq!(stasis_jit_network_host_status(), 0);
    }

    #[cfg(all(feature = "network", windows))]
    #[test]
    fn supervised_network_host_guard_cleans_a_failed_private_readiness_write() {
        let _guard = test_lock();
        let _restore = RestoreSupervisionHandle::capture();
        let (reader, writer) = stasis_network::supervision_windows::pipe_to_child()
            .expect("create private readiness pipe");
        let raw_handle = stasis_network::supervision_windows::raw_handle(&writer).to_string();
        std::env::set_var(stasis_network::SUPERVISION_HANDLE_ENV, raw_handle);
        std::mem::forget(writer);
        drop(reader);

        let bundle = supervised_network_test_bundle();
        let host = SupervisedNetworkHostGuard::start(&bundle).expect("start supervised host");
        assert_eq!(
            host.publish_readiness(),
            Err(SupervisedNetworkHostError::ReadinessFailed)
        );
        assert!(std::env::var_os(stasis_network::SUPERVISION_HANDLE_ENV).is_none());
        assert_eq!(stasis_jit_network_host_status(), 0);
        drop(host);
        assert_eq!(stasis_jit_network_host_port(), 0);
    }

    #[cfg(feature = "network")]
    #[test]
    fn supervised_network_host_guard_drop_races_status_poll_and_guest_stop_safely() {
        let _guard = test_lock();
        let bundle = supervised_network_test_bundle();
        let host = SupervisedNetworkHostGuard::start(&bundle).expect("start supervised host");
        let running = Arc::new(AtomicBool::new(true));
        let mut workers = Vec::new();
        for _ in 0..3 {
            let running = Arc::clone(&running);
            workers.push(std::thread::spawn(move || {
                while running.load(Ordering::Acquire) {
                    let status = stasis_jit_network_host_status();
                    assert!(matches!(status, 0 | 1));
                    let mut fields = [0i32; 3];
                    let mut payload = [0i32; 16];
                    let poll = poll_network_host(&mut fields, &mut payload);
                    assert!(matches!(poll, 0 | -3));
                    stasis_jit_network_host_stop();
                    std::thread::yield_now();
                }
            }));
        }
        std::thread::sleep(Duration::from_millis(20));
        drop(host);
        running.store(false, Ordering::Release);
        for worker in workers {
            worker.join().expect("network host access race worker");
        }
        assert_eq!(stasis_jit_network_host_status(), 0);
        assert_eq!(stasis_jit_network_host_port(), 0);
        assert_eq!(NETWORK_HOST_HANDLE.load(Ordering::Acquire), 0);
    }
}
