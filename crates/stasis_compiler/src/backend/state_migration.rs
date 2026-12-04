use super::jit::{JitProcess, JitScalarValue, JitStateLayout};
use super::state_initialization::{ScalarStorageKind, TypedScalarDefault};
use super::state_layout::collection_field_element_count;
pub use super::state_layout::state_layout_version;
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_STATE_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct StateMigrationPreview {
    pub schema_version: u16,
    pub changed_functions: Vec<String>,
    pub state_layout_compatible: bool,
    pub layout_changed: bool,
    pub from_layout_version: String,
    pub to_layout_version: String,
    pub migration_scope: StateMigrationScope,
    pub migration_steps: Vec<StateMigrationStep>,
    pub warnings: Vec<String>,
    pub rejection: Option<String>,
    pub estimated_commit_cost_us: u64,
    pub requires_explicit_apply: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct StateMigrationScope {
    pub kind: &'static str,
    pub path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StateMigrationStepKind {
    Copy,
    Initialize,
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct StateMigrationStep {
    pub kind: StateMigrationStepKind,
    pub path: String,
    pub field: Option<String>,
    pub type_name: String,
    pub elements: u32,
    pub start_index: u32,
    pub from_capacity: Option<u32>,
    pub to_capacity: Option<u32>,
}

#[derive(Debug)]
struct CapturedMigrationState {
    scalars: Vec<(String, JitScalarValue)>,
    collections: Vec<(String, String, CapturedLane)>,
}

#[derive(Debug)]
struct CapturedRuntimeState {
    scalars: Vec<(String, JitScalarValue)>,
    collections: Vec<(String, String, CapturedLane)>,
}

/// One captured array lane, stored at its element width so a snapshot costs
/// what the state costs (a `u8` element is one byte, not a tagged scalar).
#[derive(Debug)]
enum CapturedLane {
    Bool(Vec<bool>),
    U8(Vec<u8>),
    U16(Vec<u16>),
    I32(Vec<i32>),
    U32(Vec<u32>),
    F32(Vec<f32>),
    F64(Vec<f64>),
    /// A lane whose storage type is not a builtin scalar name.
    Tagged(Vec<JitScalarValue>),
}

impl CapturedLane {
    fn for_storage_type(storage_type_name: &str) -> Self {
        match storage_type_name {
            "bool" => Self::Bool(Vec::new()),
            "u8" => Self::U8(Vec::new()),
            "u16" => Self::U16(Vec::new()),
            "i32" => Self::I32(Vec::new()),
            "u32" => Self::U32(Vec::new()),
            "f32" => Self::F32(Vec::new()),
            "f64" => Self::F64(Vec::new()),
            _ => Self::Tagged(Vec::new()),
        }
    }

    fn element_bytes(&self) -> usize {
        match self {
            Self::Bool(_) | Self::U8(_) => 1,
            Self::U16(_) => 2,
            Self::I32(_) | Self::U32(_) | Self::F32(_) => 4,
            Self::F64(_) => 8,
            Self::Tagged(_) => std::mem::size_of::<JitScalarValue>(),
        }
    }

    fn reserve(&mut self, elements: usize) {
        match self {
            Self::Bool(values) => values.reserve_exact(elements),
            Self::U8(values) => values.reserve_exact(elements),
            Self::U16(values) => values.reserve_exact(elements),
            Self::I32(values) => values.reserve_exact(elements),
            Self::U32(values) => values.reserve_exact(elements),
            Self::F32(values) => values.reserve_exact(elements),
            Self::F64(values) => values.reserve_exact(elements),
            Self::Tagged(values) => values.reserve_exact(elements),
        }
    }

    fn push(&mut self, value: JitScalarValue) -> Result<(), String> {
        match (&mut *self, value) {
            (Self::Bool(values), JitScalarValue::Bool(value)) => values.push(value),
            (Self::U8(values), JitScalarValue::U8(value)) => values.push(value),
            (Self::U16(values), JitScalarValue::U16(value)) => values.push(value),
            (Self::I32(values), JitScalarValue::I32(value)) => values.push(value),
            (Self::U32(values), JitScalarValue::U32(value)) => values.push(value),
            (Self::F32(values), JitScalarValue::F32(value)) => values.push(value),
            (Self::F64(values), JitScalarValue::F64(value)) => values.push(value),
            (Self::Tagged(values), value) => values.push(value),
            (lane, value) => {
                return Err(format!(
                    "captured {} value does not match its {}-byte state lane",
                    value.type_name(),
                    lane.element_bytes()
                ))
            }
        }
        Ok(())
    }

    fn len(&self) -> usize {
        match self {
            Self::Bool(values) => values.len(),
            Self::U8(values) => values.len(),
            Self::U16(values) => values.len(),
            Self::I32(values) => values.len(),
            Self::U32(values) => values.len(),
            Self::F32(values) => values.len(),
            Self::F64(values) => values.len(),
            Self::Tagged(values) => values.len(),
        }
    }

    fn value(&self, index: usize) -> JitScalarValue {
        match self {
            Self::Bool(values) => JitScalarValue::Bool(values[index]),
            Self::U8(values) => JitScalarValue::U8(values[index]),
            Self::U16(values) => JitScalarValue::U16(values[index]),
            Self::I32(values) => JitScalarValue::I32(values[index]),
            Self::U32(values) => JitScalarValue::U32(values[index]),
            Self::F32(values) => JitScalarValue::F32(values[index]),
            Self::F64(values) => JitScalarValue::F64(values[index]),
            Self::Tagged(values) => values[index],
        }
    }
}

/// Adds `elements` values of `element_bytes` each to a snapshot size.
fn add_snapshot_bytes(
    total: usize,
    elements: usize,
    element_bytes: usize,
) -> Result<usize, String> {
    elements
        .checked_mul(element_bytes)
        .and_then(|bytes| total.checked_add(bytes))
        .ok_or_else(|| "runtime state snapshot size overflow".to_string())
}

#[derive(Debug, Clone)]
struct CollectionFieldLayout {
    type_name: String,
    storage_type_name: String,
    capacity: u32,
}

pub fn plan_state_migration(
    active: &JitStateLayout,
    incoming: &JitStateLayout,
    mut changed_functions: Vec<String>,
    requires_explicit_apply: bool,
    abi_rejection: Option<String>,
) -> Result<StateMigrationPreview, String> {
    let from_layout_version = state_layout_version(active)?;
    let to_layout_version = state_layout_version(incoming)?;
    let layout_changed = from_layout_version != to_layout_version;
    changed_functions.sort();
    changed_functions.dedup();

    let active_scalars = active
        .scalars
        .iter()
        .map(|entry| {
            (
                entry.path.clone(),
                (
                    entry.type_name.clone(),
                    entry.storage_type_name().to_string(),
                ),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let incoming_scalars = incoming
        .scalars
        .iter()
        .map(|entry| {
            (
                entry.path.clone(),
                (
                    entry.type_name.clone(),
                    entry.storage_type_name().to_string(),
                ),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let active_collections = collection_field_layouts(active)?;
    let incoming_collections = collection_field_layouts(incoming)?;
    let active_collection_layouts = active
        .collections
        .iter()
        .map(|collection| (collection.path.as_str(), collection))
        .collect::<BTreeMap<_, _>>();
    let incoming_collection_layouts = incoming
        .collections
        .iter()
        .map(|collection| (collection.path.as_str(), collection))
        .collect::<BTreeMap<_, _>>();
    let active_opaque = active
        .opaque
        .iter()
        .map(|entry| (entry.path.clone(), entry.type_name.clone()))
        .collect::<BTreeMap<_, _>>();
    let incoming_opaque = incoming
        .opaque
        .iter()
        .map(|entry| (entry.path.clone(), entry.type_name.clone()))
        .collect::<BTreeMap<_, _>>();

    let mut steps = Vec::new();
    let mut warnings = Vec::new();
    let mut rejections = Vec::new();
    let mut affected_roots = BTreeSet::new();

    if layout_changed {
        for (path, incoming_collection) in &incoming_collection_layouts {
            let active_collection = active_collection_layouts.get(path).copied();
            if incoming_collection.fully_migratable
                && active_collection.is_none_or(|collection| collection.fully_migratable)
            {
                continue;
            }
            let detail = active_collection.map_or_else(
                || format!("new shape '{}'", incoming_collection.element_shape),
                |collection| {
                    if collection.element_shape == incoming_collection.element_shape
                        && collection.capacity == incoming_collection.capacity
                    {
                        format!("shape '{}'", incoming_collection.element_shape)
                    } else {
                        format!(
                            "shape '{}' capacity {} -> shape '{}' capacity {}",
                            collection.element_shape,
                            collection.capacity,
                            incoming_collection.element_shape,
                            incoming_collection.capacity
                        )
                    }
                },
            );
            rejections.push(format!(
                "collection state path '{path}' has non-migratable {detail}"
            ));
            affected_roots.insert(migration_root(path));
        }
        for (path, active_collection) in &active_collection_layouts {
            if incoming_collection_layouts.contains_key(path) || active_collection.fully_migratable
            {
                continue;
            }
            rejections.push(format!(
                "removed collection state path '{path}' has non-migratable shape '{}'",
                active_collection.element_shape
            ));
            affected_roots.insert(migration_root(path));
        }
        for (path, (incoming_type, incoming_storage_type)) in &incoming_scalars {
            if path.ends_with(".max_length") {
                continue;
            }
            match active_scalars.get(path) {
                Some((active_type, active_storage_type))
                    if active_type == incoming_type
                        && active_storage_type == incoming_storage_type =>
                {
                    steps.push(scalar_step(
                        StateMigrationStepKind::Copy,
                        path,
                        incoming_storage_type,
                    ));
                }
                Some((active_type, _)) => {
                    rejections.push(format!(
                        "state path '{path}' changed type '{active_type}' -> '{incoming_type}'"
                    ));
                    affected_roots.insert(migration_root(path));
                }
                None => {
                    steps.push(scalar_step(
                        StateMigrationStepKind::Initialize,
                        path,
                        incoming_storage_type,
                    ));
                    affected_roots.insert(migration_root(path));
                }
            }
        }
        for (path, (_, active_storage_type)) in &active_scalars {
            if path.ends_with(".max_length") || incoming_scalars.contains_key(path) {
                continue;
            }
            steps.push(scalar_step(
                StateMigrationStepKind::Remove,
                path,
                active_storage_type,
            ));
            warnings.push(format!("removed state path '{path}' will be discarded"));
            affected_roots.insert(migration_root(path));
        }

        for ((path, field), incoming_field) in &incoming_collections {
            match active_collections.get(&(path.clone(), field.clone())) {
                Some(active_field)
                    if active_field.type_name == incoming_field.type_name
                        && active_field.storage_type_name == incoming_field.storage_type_name =>
                {
                    let elements = active_field.capacity.min(incoming_field.capacity);
                    steps.push(collection_step(
                        StateMigrationStepKind::Copy,
                        path,
                        field,
                        &incoming_field.storage_type_name,
                        0,
                        elements,
                        active_field.capacity,
                        incoming_field.capacity,
                    ));
                    if incoming_field.capacity < active_field.capacity {
                        warnings.push(format!(
                            "collection '{}' shrinks from {} to {}; elements [{}..{}) will be discarded",
                            display_collection_path(path, field),
                            active_field.capacity,
                            incoming_field.capacity,
                            incoming_field.capacity,
                            active_field.capacity,
                        ));
                        affected_roots.insert(migration_root(path));
                    } else if incoming_field.capacity > active_field.capacity {
                        steps.push(collection_step(
                            StateMigrationStepKind::Initialize,
                            path,
                            field,
                            &incoming_field.storage_type_name,
                            active_field.capacity,
                            incoming_field.capacity - active_field.capacity,
                            active_field.capacity,
                            incoming_field.capacity,
                        ));
                        affected_roots.insert(migration_root(path));
                    }
                }
                Some(active_field) => {
                    rejections.push(format!(
                        "collection state path '{}' changed type '{}' -> '{}'",
                        display_collection_path(path, field),
                        active_field.type_name,
                        incoming_field.type_name,
                    ));
                    affected_roots.insert(migration_root(path));
                }
                None => {
                    steps.push(collection_step(
                        StateMigrationStepKind::Initialize,
                        path,
                        field,
                        &incoming_field.storage_type_name,
                        0,
                        incoming_field.capacity,
                        0,
                        incoming_field.capacity,
                    ));
                    affected_roots.insert(migration_root(path));
                }
            }
        }
        for ((path, field), active_field) in &active_collections {
            if incoming_collections.contains_key(&(path.clone(), field.clone())) {
                continue;
            }
            steps.push(collection_step(
                StateMigrationStepKind::Remove,
                path,
                field,
                &active_field.storage_type_name,
                0,
                active_field.capacity,
                active_field.capacity,
                0,
            ));
            warnings.push(format!(
                "removed collection state path '{}' will be discarded",
                display_collection_path(path, field)
            ));
            affected_roots.insert(migration_root(path));
        }
        for (path, incoming_type) in &incoming_opaque {
            match active_opaque.get(path) {
                Some(active_type) if active_type == incoming_type => {}
                Some(active_type) => {
                    rejections.push(format!(
                        "state path '{path}' changed non-migratable type '{active_type}' -> '{incoming_type}'"
                    ));
                    affected_roots.insert(migration_root(path));
                }
                None => {
                    rejections.push(format!(
                        "new state path '{path}' uses non-migratable type '{incoming_type}'"
                    ));
                    affected_roots.insert(migration_root(path));
                }
            }
        }
        for (path, active_type) in &active_opaque {
            if incoming_opaque.contains_key(path) {
                continue;
            }
            rejections.push(format!(
                "removed state path '{path}' uses non-migratable type '{active_type}'"
            ));
            affected_roots.insert(migration_root(path));
        }
    }
    if let Some(rejection) = abi_rejection {
        rejections.push(rejection);
    }

    let state_layout_compatible = rejections.is_empty();
    let rejection = (!state_layout_compatible).then(|| {
        format!(
            "hot reload rejected: {}. Old code and state remain active.",
            rejections.join("; ")
        )
    });
    let migration_scope = if affected_roots.len() == 1 {
        let path = affected_roots
            .into_iter()
            .next()
            .expect("one affected root");
        let top_level_global = active_scalars.contains_key(&path)
            || incoming_scalars.contains_key(&path)
            || active_opaque.contains_key(&path)
            || incoming_opaque.contains_key(&path)
            || active_collections
                .keys()
                .any(|(collection, _)| collection == &path)
            || incoming_collections
                .keys()
                .any(|(collection, _)| collection == &path);
        StateMigrationScope {
            kind: if top_level_global {
                "whole_state"
            } else {
                "struct"
            },
            path: (!top_level_global).then_some(path),
        }
    } else if affected_roots.is_empty() {
        StateMigrationScope {
            kind: "none",
            path: None,
        }
    } else {
        StateMigrationScope {
            kind: "whole_state",
            path: None,
        }
    };
    let state_values = steps
        .iter()
        .filter(|step| step.kind != StateMigrationStepKind::Remove)
        .map(|step| u64::from(step.elements))
        .sum::<u64>();
    let estimated_commit_cost_us = 20u64
        .saturating_add((changed_functions.len() as u64).saturating_mul(5))
        .saturating_add(state_values.saturating_mul(8).div_ceil(256));

    Ok(StateMigrationPreview {
        schema_version: 1,
        changed_functions,
        state_layout_compatible,
        layout_changed,
        from_layout_version,
        to_layout_version,
        migration_scope,
        migration_steps: steps,
        warnings,
        rejection,
        estimated_commit_cost_us,
        requires_explicit_apply,
    })
}

pub fn finalize_runtime_preview(candidate: &JitProcess, preview: &mut StateMigrationPreview) {
    if !preview.state_layout_compatible {
        return;
    }
    if let Err(error) = preflight_collection_growth(candidate, preview) {
        preview.state_layout_compatible = false;
        preview.rejection = Some(format!(
            "hot reload rejected: {error}. Old code and state remain active."
        ));
    }
}

pub fn activate_candidate_transactionally<T>(
    active: Option<&JitProcess>,
    candidate: &JitProcess,
    preview: &StateMigrationPreview,
    hook_may_mutate_state: bool,
    apply: impl FnOnce() -> T,
    accepted: impl FnOnce(&T) -> bool,
) -> Result<T, String> {
    if !preview.state_layout_compatible {
        return Err(preview
            .rejection
            .clone()
            .unwrap_or_else(|| "incoming state layout is incompatible".to_string()));
    }
    preflight_collection_growth(candidate, preview)?;
    let needs_snapshot = preview.layout_changed || hook_may_mutate_state;
    let runtime_state = if needs_snapshot {
        active
            .map(|active| capture_runtime_state(active, candidate, MAX_STATE_SNAPSHOT_BYTES))
            .transpose()?
    } else {
        None
    };
    let migration_state = if preview.layout_changed {
        let active = active.ok_or_else(|| {
            "layout migration requires an active JIT candidate at the safe point".to_string()
        })?;
        Some(capture_migration_state(
            active,
            preview,
            MAX_STATE_SNAPSHOT_BYTES,
        )?)
    } else {
        None
    };

    let transaction = (|| {
        if preview.layout_changed {
            prepare_collection_growth(candidate, preview)?;
        }
        candidate.activate_staged_runtime()?;
        if preview.layout_changed {
            apply_migration_state(
                candidate,
                preview,
                migration_state
                    .as_ref()
                    .expect("layout changes capture migration state"),
            )?;
        }
        Ok(apply())
    })();
    let result = match transaction {
        Ok(result) => result,
        Err(error) => {
            rollback_runtime(active, candidate, runtime_state.as_ref())?;
            return Err(error);
        }
    };
    if !accepted(&result) {
        rollback_runtime(active, candidate, runtime_state.as_ref())?;
    }
    Ok(result)
}

fn rollback_runtime(
    active: Option<&JitProcess>,
    candidate: &JitProcess,
    snapshot: Option<&CapturedRuntimeState>,
) -> Result<(), String> {
    if let Some(active) = active {
        active.activate_staged_runtime().map_err(|error| {
            format!("failed restoring active JIT runtime after rejected candidate: {error}")
        })?;
    }
    if let Some(snapshot) = snapshot {
        let active = active.ok_or_else(|| {
            "cannot restore runtime state without an active JIT generation".to_string()
        })?;
        restore_runtime_state(active, candidate, snapshot)?;
    }
    Ok(())
}

fn capture_runtime_state(
    active: &JitProcess,
    candidate: &JitProcess,
    max_bytes: usize,
) -> Result<CapturedRuntimeState, String> {
    let active_layout = active.state_layout();
    let candidate_layout = candidate.state_layout();
    let mut scalar_paths = BTreeSet::new();
    let mut scalar_sources = Vec::new();
    for (source, layout) in [(active, &active_layout), (candidate, &candidate_layout)] {
        for scalar in &layout.scalars {
            if scalar_paths.insert(scalar.path.clone()) {
                scalar_sources.push((source, scalar.path.clone()));
            }
        }
    }
    let mut collection_keys = BTreeSet::new();
    let mut collection_sources = Vec::new();
    for (source, layout) in [(active, &active_layout), (candidate, &candidate_layout)] {
        for collection in &layout.collections {
            let logical_capacity = u64::try_from(collection.capacity).map_err(|_| {
                format!(
                    "collection '{}' has negative capacity {}",
                    collection.path, collection.capacity
                )
            })?;
            for field in &collection.fields {
                if collection_keys.insert((collection.path.clone(), field.field.clone())) {
                    let capacity = u32::try_from(collection_field_element_count(
                        collection,
                        field,
                        logical_capacity,
                    ))
                    .map_err(|_| {
                        format!(
                            "collection '{}' field '{}' has capacity exceeding u32 runtime index capacity",
                            collection.path, field.field
                        )
                    })?;
                    collection_sources.push((
                        source,
                        collection.path.clone(),
                        field.field.clone(),
                        capacity,
                        CapturedLane::for_storage_type(field.storage_type_name()),
                    ));
                }
            }
        }
    }
    let required_bytes = collection_sources.iter().try_fold(
        add_snapshot_bytes(
            0,
            scalar_sources.len(),
            std::mem::size_of::<JitScalarValue>(),
        )?,
        |total, (_, _, _, capacity, lane)| {
            add_snapshot_bytes(total, *capacity as usize, lane.element_bytes())
        },
    )?;
    if required_bytes > max_bytes {
        return Err(format!(
            "live runtime snapshot requires {required_bytes} bytes; limit is {max_bytes} bytes"
        ));
    }

    let scalars = scalar_sources
        .into_iter()
        .map(|(source, path)| source.read_global_scalar(&path).map(|value| (path, value)))
        .collect::<Result<Vec<_>, _>>()?;
    let mut collections = Vec::new();
    for (source, path, field, capacity, mut values) in collection_sources {
        values.reserve(capacity as usize);
        for index in 0..capacity {
            let index = i32::try_from(index).map_err(|_| {
                format!(
                    "collection '{}.{}' index {index} exceeds i32 range",
                    path, field
                )
            })?;
            values.push(source.read_global_collection_scalar(&path, &field, index)?)?;
        }
        collections.push((path, field, values));
    }
    Ok(CapturedRuntimeState {
        scalars,
        collections,
    })
}

fn restore_runtime_state(
    active: &JitProcess,
    candidate: &JitProcess,
    snapshot: &CapturedRuntimeState,
) -> Result<(), String> {
    for (path, value) in &snapshot.scalars {
        if active.has_global_path(path) {
            active.write_global_scalar(path, *value)?;
        } else {
            candidate.write_global_scalar(path, *value)?;
        }
    }
    for (path, field, values) in &snapshot.collections {
        let target = if active.has_global_collection_field(path, field) {
            active
        } else {
            candidate
        };
        for index in 0..values.len() {
            target.write_global_collection_scalar(
                path,
                field,
                index as i32,
                values.value(index),
            )?;
        }
    }
    Ok(())
}

fn collection_field_layouts(
    layout: &JitStateLayout,
) -> Result<BTreeMap<(String, String), CollectionFieldLayout>, String> {
    let mut fields = BTreeMap::new();
    for collection in &layout.collections {
        let capacity = u32::try_from(collection.capacity).map_err(|_| {
            format!(
                "collection '{}' has negative capacity {}",
                collection.path, collection.capacity
            )
        })?;
        for field in &collection.fields {
            let field_capacity = u32::try_from(collection_field_element_count(
                collection,
                field,
                u64::from(capacity),
            ))
            .map_err(|_| {
                format!(
                    "collection '{}' field '{}' has capacity exceeding u32 migration capacity",
                    collection.path, field.field
                )
            })?;
            fields.insert(
                (collection.path.clone(), field.field.clone()),
                CollectionFieldLayout {
                    type_name: field.type_name.clone(),
                    storage_type_name: field.storage_type_name().to_string(),
                    capacity: field_capacity,
                },
            );
        }
    }
    Ok(fields)
}

fn scalar_step(kind: StateMigrationStepKind, path: &str, type_name: &str) -> StateMigrationStep {
    StateMigrationStep {
        kind,
        path: path.to_string(),
        field: None,
        type_name: type_name.to_string(),
        elements: 1,
        start_index: 0,
        from_capacity: None,
        to_capacity: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn collection_step(
    kind: StateMigrationStepKind,
    path: &str,
    field: &str,
    type_name: &str,
    start_index: u32,
    elements: u32,
    from_capacity: u32,
    to_capacity: u32,
) -> StateMigrationStep {
    StateMigrationStep {
        kind,
        path: path.to_string(),
        field: Some(field.to_string()),
        type_name: type_name.to_string(),
        elements,
        start_index,
        from_capacity: Some(from_capacity),
        to_capacity: Some(to_capacity),
    }
}

fn migration_root(path: &str) -> String {
    path.split('.').next().unwrap_or(path).to_string()
}

fn display_collection_path(path: &str, field: &str) -> String {
    if field.is_empty() {
        format!("{path}[]")
    } else {
        format!("{path}[].{field}")
    }
}

fn capture_migration_state(
    active: &JitProcess,
    preview: &StateMigrationPreview,
    max_bytes: usize,
) -> Result<CapturedMigrationState, String> {
    let required_bytes = preview
        .migration_steps
        .iter()
        .filter(|step| step.kind == StateMigrationStepKind::Copy)
        .try_fold(0usize, |total, step| {
            let element_bytes = match step.field {
                Some(_) => CapturedLane::for_storage_type(&step.type_name).element_bytes(),
                None => std::mem::size_of::<JitScalarValue>(),
            };
            add_snapshot_bytes(total, step.elements as usize, element_bytes)
        })?;
    if required_bytes > max_bytes {
        return Err(format!(
            "state migration requires {required_bytes} bytes, exceeding the {max_bytes}-byte live limit"
        ));
    }

    let mut scalars = Vec::new();
    let mut collections = Vec::new();
    for step in &preview.migration_steps {
        if step.kind != StateMigrationStepKind::Copy {
            continue;
        }
        if let Some(field) = step.field.as_deref() {
            let mut values = CapturedLane::for_storage_type(&step.type_name);
            values.reserve(step.elements as usize);
            for index in step.start_index..step.start_index.saturating_add(step.elements) {
                values.push(active.read_global_collection_scalar(
                    &step.path,
                    field,
                    index as i32,
                )?)?;
            }
            collections.push((step.path.clone(), field.to_string(), values));
        } else {
            scalars.push((step.path.clone(), active.read_global_scalar(&step.path)?));
        }
    }
    Ok(CapturedMigrationState {
        scalars,
        collections,
    })
}

fn apply_migration_state(
    incoming: &JitProcess,
    preview: &StateMigrationPreview,
    captured: &CapturedMigrationState,
) -> Result<(), String> {
    let scalars = captured
        .scalars
        .iter()
        .map(|(path, value)| (path.as_str(), *value))
        .collect::<BTreeMap<_, _>>();
    let collections = captured
        .collections
        .iter()
        .map(|(path, field, values)| ((path.as_str(), field.as_str()), values))
        .collect::<BTreeMap<_, _>>();

    for step in &preview.migration_steps {
        match (step.kind, step.field.as_deref()) {
            (StateMigrationStepKind::Copy, None) => {
                let value = scalars.get(step.path.as_str()).copied().ok_or_else(|| {
                    format!("migration copy source '{}' was not captured", step.path)
                })?;
                incoming.write_global_scalar(&step.path, value)?;
            }
            (StateMigrationStepKind::Initialize, None) => {
                incoming.write_global_scalar(
                    &step.path,
                    migration_default_value(incoming, &step.path, None, &step.type_name)?,
                )?;
            }
            (StateMigrationStepKind::Copy, Some(field)) => {
                let values = collections
                    .get(&(step.path.as_str(), field))
                    .copied()
                    .ok_or_else(|| {
                        format!(
                            "migration copy source '{}' was not captured",
                            display_collection_path(&step.path, field)
                        )
                    })?;
                if values.len() != step.elements as usize {
                    return Err(format!(
                        "migration copy source '{}' expected {} elements, captured {}",
                        display_collection_path(&step.path, field),
                        step.elements,
                        values.len()
                    ));
                }
                for offset in 0..values.len() {
                    incoming.write_global_collection_scalar(
                        &step.path,
                        field,
                        step.start_index as i32 + offset as i32,
                        values.value(offset),
                    )?;
                }
            }
            (StateMigrationStepKind::Initialize, Some(field)) => {
                let value =
                    migration_default_value(incoming, &step.path, Some(field), &step.type_name)?;
                for index in step.start_index..step.start_index.saturating_add(step.elements) {
                    incoming.write_global_collection_scalar(
                        &step.path,
                        field,
                        index as i32,
                        value,
                    )?;
                }
            }
            (StateMigrationStepKind::Remove, _) => {}
        }
    }

    let mut shrunken = BTreeSet::new();
    for step in &preview.migration_steps {
        let (Some(from_capacity), Some(to_capacity)) = (step.from_capacity, step.to_capacity)
        else {
            continue;
        };
        if to_capacity < from_capacity {
            shrunken.insert((step.path.as_str(), to_capacity));
        }
    }
    for (path, capacity) in shrunken {
        normalize_collection_lengths(incoming, path, capacity)?;
    }
    Ok(())
}

fn migration_default_value(
    incoming: &JitProcess,
    path: &str,
    lane: Option<&str>,
    storage_type: &str,
) -> Result<JitScalarValue, String> {
    let default = incoming
        .state_initialization_plan()
        .and_then(|plan| match lane {
            Some(lane) => plan.collection_lane_default(path, lane),
            None => plan.scalar_default(path),
        });
    if let Some(default) = default {
        return jit_scalar_from_typed_default(default);
    }
    default_scalar_value(storage_type)
}

fn jit_scalar_from_typed_default(default: &TypedScalarDefault) -> Result<JitScalarValue, String> {
    let width = default.byte_width();
    if width == 0 || width > 8 || (width < 8 && default.bits >> (width * 8) != 0) {
        return Err(format!(
            "state initialization default for '{}' has invalid {width}-byte value bits",
            default.declared_type.canonical_name
        ));
    }
    if default.storage_kind == ScalarStorageKind::Bool && default.bits > 1 {
        return Err(format!(
            "state initialization default for '{}' has a noncanonical bool value",
            default.declared_type.canonical_name
        ));
    }
    let bytes = default.to_le_bytes();
    if bytes.len() != width {
        return Err(format!(
            "state initialization default for '{}' encoded {} bytes instead of {width}",
            default.declared_type.canonical_name,
            bytes.len()
        ));
    }
    let mut padded = [0u8; 8];
    padded[..width].copy_from_slice(&bytes);
    let bits = u64::from_le_bytes(padded);
    match default.storage_kind {
        ScalarStorageKind::Bool => Ok(JitScalarValue::Bool(bits != 0)),
        ScalarStorageKind::I32 => Ok(JitScalarValue::I32(bits as u32 as i32)),
        ScalarStorageKind::U8 => Ok(JitScalarValue::U8(bits as u8)),
        ScalarStorageKind::U16 => Ok(JitScalarValue::U16(bits as u16)),
        ScalarStorageKind::U32 => Ok(JitScalarValue::U32(bits as u32)),
        ScalarStorageKind::F32 => Ok(JitScalarValue::F32(f32::from_bits(bits as u32))),
        ScalarStorageKind::F64 => Ok(JitScalarValue::F64(f64::from_bits(bits))),
    }
}

fn normalize_collection_lengths(
    incoming: &JitProcess,
    path: &str,
    capacity: u32,
) -> Result<(), String> {
    let capacity = capacity as i32;
    if incoming.global_fixed_text_encoding(path) == Some("utf8") {
        let byte_length = read_i32_header(incoming, path, "length")?
            .or(read_i32_header(incoming, path, "byte_length")?)
            .unwrap_or(0)
            .clamp(0, capacity);
        let mut bytes = Vec::with_capacity(byte_length as usize);
        for index in 0..byte_length {
            let JitScalarValue::U8(value) =
                incoming.read_global_collection_scalar(path, "", index)?
            else {
                return Err(format!("UTF-8 collection '{path}' payload is not u8"));
            };
            bytes.push(value);
        }
        let valid_bytes = std::str::from_utf8(&bytes)
            .map(|_| bytes.len())
            .unwrap_or_else(|error| error.valid_up_to());
        let char_length = std::str::from_utf8(&bytes[..valid_bytes])
            .expect("valid UTF-8 prefix")
            .chars()
            .count() as i32;
        for index in valid_bytes..bytes.len() {
            incoming.write_global_collection_scalar(
                path,
                "",
                index as i32,
                JitScalarValue::U8(0),
            )?;
        }
        write_i32_header(incoming, path, "length", valid_bytes as i32)?;
        write_i32_header(incoming, path, "byte_length", valid_bytes as i32)?;
        write_i32_header(incoming, path, "char_length", char_length)?;
        return Ok(());
    }
    for suffix in ["length", "byte_length", "char_length"] {
        if let Some(length) = read_i32_header(incoming, path, suffix)? {
            write_i32_header(incoming, path, suffix, length.clamp(0, capacity))?;
        }
    }
    Ok(())
}

fn read_i32_header(incoming: &JitProcess, path: &str, suffix: &str) -> Result<Option<i32>, String> {
    let header = format!("{path}.{suffix}");
    if incoming.global_scalar_type(&header) != Some("i32") {
        return Ok(None);
    }
    let JitScalarValue::I32(value) = incoming.read_global_scalar(&header)? else {
        return Err(format!("collection length path '{header}' is not i32"));
    };
    Ok(Some(value))
}

fn write_i32_header(
    incoming: &JitProcess,
    path: &str,
    suffix: &str,
    value: i32,
) -> Result<(), String> {
    let header = format!("{path}.{suffix}");
    if incoming.global_scalar_type(&header) == Some("i32") {
        incoming.write_global_scalar(&header, JitScalarValue::I32(value))?;
    }
    Ok(())
}

fn default_scalar_value(type_name: &str) -> Result<JitScalarValue, String> {
    match type_name {
        "i32" => Ok(JitScalarValue::I32(0)),
        "f32" => Ok(JitScalarValue::F32(0.0)),
        "f64" => Ok(JitScalarValue::F64(0.0)),
        "bool" => Ok(JitScalarValue::Bool(false)),
        "u8" => Ok(JitScalarValue::U8(0)),
        "u16" => Ok(JitScalarValue::U16(0)),
        "u32" => Ok(JitScalarValue::U32(0)),
        _ => Err(format!(
            "state migration cannot initialize unsupported scalar type '{type_name}'"
        )),
    }
}

fn preflight_collection_growth(
    candidate: &JitProcess,
    preview: &StateMigrationPreview,
) -> Result<Vec<(String, String, u32)>, String> {
    let mut prepared = BTreeSet::new();
    let mut total_bytes = 0usize;
    for step in &preview.migration_steps {
        let (Some(field), Some(from_capacity), Some(to_capacity)) =
            (step.field.as_deref(), step.from_capacity, step.to_capacity)
        else {
            continue;
        };
        if to_capacity <= from_capacity
            || !prepared.insert((step.path.clone(), field.to_string(), to_capacity))
        {
            continue;
        }
        let value_bytes = migration_type_bytes(&step.type_name)?;
        total_bytes = total_bytes
            .checked_add(
                (to_capacity as usize)
                    .checked_mul(value_bytes)
                    .ok_or_else(|| "collection growth allocation size overflow".to_string())?,
            )
            .ok_or_else(|| "collection growth allocation size overflow".to_string())?;
        if total_bytes > MAX_STATE_SNAPSHOT_BYTES {
            return Err(format!(
                "collection growth requires {total_bytes} bytes, exceeding the {MAX_STATE_SNAPSHOT_BYTES}-byte live limit"
            ));
        }
    }
    for (path, field, capacity) in &prepared {
        candidate
            .preflight_global_collection_capacity(path, field, *capacity)
            .map_err(|error| {
                format!(
                    "failed preparing collection growth for '{}': {error}",
                    display_collection_path(path, field)
                )
            })?;
    }
    Ok(prepared.into_iter().collect())
}

fn prepare_collection_growth(
    candidate: &JitProcess,
    preview: &StateMigrationPreview,
) -> Result<(), String> {
    for (path, field, capacity) in preflight_collection_growth(candidate, preview)? {
        candidate
            .ensure_global_collection_capacity(&path, &field, capacity)
            .map_err(|error| {
                format!(
                    "failed preparing collection growth for '{}': {error}",
                    display_collection_path(&path, &field)
                )
            })?;
    }
    Ok(())
}

fn migration_type_bytes(type_name: &str) -> Result<usize, String> {
    match type_name {
        "u8" => Ok(1),
        "u16" => Ok(2),
        "u32" | "i32" | "f32" | "bool" => Ok(4),
        "f64" => Ok(8),
        _ => Err(format!(
            "unsupported collection migration type '{type_name}'"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::jit::{JitStateCollectionFieldLayout, JitStateCollectionLayout};

    fn migration_game_source(bonus_default: Option<i32>) -> String {
        let bonus =
            bonus_default.map_or_else(String::new, |value| format!("bonus: i32 = {value}; "));
        format!(
            "struct Game {{ score: i32; {bonus}}}\nglobal game: Game;\nfunction main(): i32 {{ return game.score; }}\n"
        )
    }

    fn initialized_game() -> JitProcess {
        let mut active = JitProcess::new();
        active.upsert_file("migration_defaults.stasis", migration_game_source(None));
        active
            .compile()
            .expect("compile active migration generation");
        active
            .write_global_scalar("game.score", JitScalarValue::I32(42))
            .expect("seed active score");
        active
    }

    fn candidate_game(active: &JitProcess, bonus_default: i32) -> JitProcess {
        let mut candidate = active.staged_candidate();
        candidate.upsert_file(
            "migration_defaults.stasis",
            migration_game_source(Some(bonus_default)),
        );
        candidate
            .compile_staged()
            .expect("compile migration candidate");
        candidate
    }

    fn enum_state_layout(
        type_name: &str,
        include_score: bool,
        include_enemies: bool,
    ) -> JitStateLayout {
        let enum_declaration = if type_name == "i32" {
            String::new()
        } else {
            format!("enum {type_name} {{ Waiting, Playing, }}\n")
        };
        let initializer = if type_name == "i32" {
            "1".to_string()
        } else {
            format!("{type_name}.Playing")
        };
        let score_field = if include_score { "score: i32; " } else { "" };
        let enemy_declaration = if include_enemies {
            format!("struct Enemy {{ phase: {type_name}; hp: i32; }}\n")
        } else {
            String::new()
        };
        let enemies_field = if include_enemies {
            "enemies: Enemy[2]; "
        } else {
            ""
        };
        let enemy_assignment = if include_enemies {
            "game.enemies[0].phase = game.phase; "
        } else {
            ""
        };
        let source = format!(
            "{enum_declaration}\
             {enemy_declaration}\
             struct Game {{ phase: {type_name}; {score_field}{enemies_field}}}\n\
             global game: Game;\n\
             function main(): i32 {{ game.phase = {initializer}; {enemy_assignment}return 0; }}\n"
        );
        let mut jit = JitProcess::new();
        jit.upsert_file("main.stasis", source);
        jit.compile_staged()
            .expect("compile enum migration fixture");
        jit.state_layout()
    }

    #[test]
    fn enum_identity_changes_reject_state_migration() {
        let active = enum_state_layout("Phase", false, true);
        for incoming_type in ["Mode", "i32"] {
            let incoming = enum_state_layout(incoming_type, false, true);
            let preview = plan_state_migration(&active, &incoming, Vec::new(), false, None)
                .expect("plan enum identity rejection");

            assert!(!preview.state_layout_compatible);
            let rejection = preview.rejection.as_deref().expect("enum type rejection");
            assert!(rejection.contains(&format!(
                "state path 'game.phase' changed type 'Phase' -> '{incoming_type}'"
            )));
            assert!(rejection.contains(&format!(
                "collection state path 'game.enemies[].phase' changed type 'Phase' -> '{incoming_type}'"
            )));
        }
    }

    #[test]
    fn unchanged_enum_identity_migrates_through_i32_storage() {
        let active = enum_state_layout("Phase", false, false);
        let incoming = enum_state_layout("Phase", true, false);
        let preview = plan_state_migration(&active, &incoming, Vec::new(), false, None)
            .expect("plan compatible enum migration");

        assert!(
            preview.state_layout_compatible,
            "{}",
            preview.rejection.as_deref().unwrap_or("missing rejection")
        );
        assert!(preview.migration_steps.iter().any(|step| {
            step.kind == StateMigrationStepKind::Copy
                && step.path == "game.phase"
                && step.field.is_none()
                && step.type_name == "i32"
        }));
    }

    #[test]
    fn transactional_snapshot_ignores_unrelated_raw_registrations() {
        let mut active = JitProcess::new();
        active.upsert_file(
            "main.stasis",
            "global score: i32;\nfunction main(): i32 { score = 7; return 0; }\n",
        );
        active.compile_staged().expect("compile active generation");
        active
            .activate_staged_runtime()
            .expect("activate active generation");
        active
            .execute_i32_noarg_by_name("main")
            .expect("initialize active state");

        let mut candidate = active.staged_candidate();
        candidate.upsert_file(
            "main.stasis",
            "global score: i32;\nfunction main(): i32 { score = 8; return 0; }\n",
        );
        candidate
            .compile_staged()
            .expect("compile candidate generation");
        let preview = plan_state_migration(
            &active.state_layout(),
            &candidate.state_layout(),
            vec!["main".to_string()],
            false,
            None,
        )
        .expect("plan body-only swap");

        // This deliberately non-dereferenceable pointer represents an unrelated host bridge
        // registration. A generation-scoped transaction must never inspect or restore it.
        stasis_dynload::register_global_i32_array(
            stasis_dynload::StateName::of("unrelated_host_bridge"),
            stasis_dynload::StateName::NONE,
            1usize as *mut i32,
            2,
        );
        let accepted = activate_candidate_transactionally(
            Some(&active),
            &candidate,
            &preview,
            true,
            || {
                candidate
                    .write_global_scalar("score", JitScalarValue::I32(99))
                    .expect("mutate candidate state");
                false
            },
            |accepted| *accepted,
        )
        .expect("transaction rejects without touching unrelated registration");

        assert!(!accepted);
        assert_eq!(
            active.read_global_scalar("score"),
            Ok(JitScalarValue::I32(7))
        );
    }

    #[test]
    fn migration_initialize_uses_incoming_default_and_preserves_copied_state() {
        let active = initialized_game();
        let candidate = candidate_game(&active, 17);
        let preview = plan_state_migration(
            &active.state_layout(),
            &candidate.state_layout(),
            Vec::new(),
            false,
            None,
        )
        .expect("plan added field migration");

        // A preexisting fallback value is preserved by provisioning. The migration
        // Initialize step must still apply the incoming declaration default.
        stasis_dynload::stasis_jit_global_i32_store(stasis_dynload::StateName::of("game.bonus"), 3);
        let accepted = activate_candidate_transactionally(
            Some(&active),
            &candidate,
            &preview,
            false,
            || {
                candidate.read_global_scalar("game.bonus") == Ok(JitScalarValue::I32(17))
                    && candidate.read_global_scalar("game.score") == Ok(JitScalarValue::I32(42))
            },
            |accepted| *accepted,
        )
        .expect("apply incoming field default");

        assert!(
            accepted,
            "migration did not initialize from its declaration default"
        );
        assert_eq!(
            candidate.read_global_scalar("game.score"),
            Ok(JitScalarValue::I32(42))
        );
        assert_eq!(
            candidate.read_global_scalar("game.bonus"),
            Ok(JitScalarValue::I32(17))
        );
    }

    #[test]
    fn rejected_default_migration_restores_old_code_and_live_state() {
        let active = initialized_game();
        let candidate = candidate_game(&active, 23);
        let preview = plan_state_migration(
            &active.state_layout(),
            &candidate.state_layout(),
            Vec::new(),
            false,
            None,
        )
        .expect("plan added field migration");
        stasis_dynload::stasis_jit_global_i32_store(stasis_dynload::StateName::of("game.bonus"), 5);

        let accepted = activate_candidate_transactionally(
            Some(&active),
            &candidate,
            &preview,
            true,
            || -> Result<(), String> {
                let incoming_default =
                    candidate.read_global_scalar("game.bonus") == Ok(JitScalarValue::I32(23));
                if !incoming_default {
                    return Err("migration did not apply the incoming default".to_string());
                }
                candidate.write_global_scalar("game.score", JitScalarValue::I32(99))?;
                Err("simulated commit hook failure".to_string())
            },
            |result| result.is_ok(),
        )
        .expect("rejected migration rolls back cleanly");

        assert_eq!(accepted, Err("simulated commit hook failure".to_string()));
        assert_eq!(
            active.read_global_scalar("game.score"),
            Ok(JitScalarValue::I32(42))
        );
        assert_eq!(
            active.execute_i32_noarg_by_name("main"),
            Ok(42),
            "candidate code remained active after its migration was rejected"
        );
    }

    #[test]
    fn rejected_collection_default_migration_restores_old_lane_and_candidate_snapshot() {
        fn actor_source(capacity: usize, hp_default: i32, rank_default: Option<i32>) -> String {
            let rank = rank_default
                .map(|value| format!("rank: i32 = {value}; "))
                .unwrap_or_default();
            format!(
                "struct Actor {{ hp: i32 = {hp_default}; {rank}}}\nglobal actors: Actor[{capacity}];\nfunction main(): i32 {{ return actors[0].hp; }}\n"
            )
        }

        let mut active = JitProcess::new();
        active.upsert_file("actors.stasis", actor_source(2, 4, None));
        active
            .compile()
            .expect("compile active collection generation");
        active
            .write_global_collection_scalar("actors", "hp", 0, JitScalarValue::I32(91))
            .expect("seed active first row");
        active
            .write_global_collection_scalar("actors", "hp", 1, JitScalarValue::I32(92))
            .expect("seed active second row");

        let mut candidate = active.staged_candidate();
        candidate.upsert_file("actors.stasis", actor_source(3, 12, Some(31)));
        candidate
            .compile_staged()
            .expect("compile candidate with a defaulted lane and added row");
        let preview = plan_state_migration(
            &active.state_layout(),
            &candidate.state_layout(),
            Vec::new(),
            false,
            None,
        )
        .expect("plan collection default migration");

        assert!(preview.migration_steps.iter().any(|step| {
            step.kind == StateMigrationStepKind::Initialize
                && step.path == "actors"
                && step.field.as_deref() == Some("hp")
                && step.start_index == 2
                && step.elements == 1
        }));
        assert!(preview.migration_steps.iter().any(|step| {
            step.kind == StateMigrationStepKind::Initialize
                && step.path == "actors"
                && step.field.as_deref() == Some("rank")
                && step.start_index == 0
                && step.elements == 3
        }));

        let failure = "simulated collection commit failure".to_string();
        let result = activate_candidate_transactionally(
            Some(&active),
            &candidate,
            &preview,
            true,
            || -> Result<(), String> {
                assert_eq!(
                    candidate.read_global_collection_scalar("actors", "hp", 0),
                    Ok(JitScalarValue::I32(91))
                );
                assert_eq!(
                    candidate.read_global_collection_scalar("actors", "hp", 1),
                    Ok(JitScalarValue::I32(92))
                );
                assert_eq!(
                    candidate.read_global_collection_scalar("actors", "hp", 2),
                    Ok(JitScalarValue::I32(12)),
                    "the new hp row uses the incoming default"
                );
                for index in 0..3 {
                    assert_eq!(
                        candidate.read_global_collection_scalar("actors", "rank", index),
                        Ok(JitScalarValue::I32(31)),
                        "new lane row {index} uses the incoming default"
                    );
                }
                candidate.write_global_collection_scalar(
                    "actors",
                    "rank",
                    0,
                    JitScalarValue::I32(99),
                )?;
                Err(failure.clone())
            },
            |result| result.is_ok(),
        )
        .expect("rollback restores active state and candidate-only lane");

        assert_eq!(result, Err(failure));
        assert_eq!(
            active.execute_i32_noarg_by_name("main"),
            Ok(91),
            "candidate code remains inactive after rollback"
        );
        assert_eq!(
            active.read_global_collection_scalar("actors", "hp", 0),
            Ok(JitScalarValue::I32(91))
        );
        assert_eq!(
            active.read_global_collection_scalar("actors", "hp", 1),
            Ok(JitScalarValue::I32(92))
        );
        assert_eq!(
            candidate.read_global_collection_scalar("actors", "rank", 0),
            Ok(JitScalarValue::I32(0)),
            "rollback restores the candidate-only lane to its pre-activation value"
        );
    }

    #[test]
    fn runtime_snapshot_restore_routes_active_enum_and_candidate_only_lanes() {
        fn source(keep_phase: bool, include_rank: bool) -> String {
            let phase_field = if keep_phase { "phase: Phase; " } else { "" };
            let rank_field = if include_rank { "rank: i32; " } else { "" };
            format!(
                "enum Phase {{ Setup, Playing, }}\nstruct Actor {{ {phase_field}hp: i32; {rank_field}}}\nglobal actors: Actor[1];\nfunction main(): i32 {{ return actors[0].hp; }}\n"
            )
        }

        let mut active = JitProcess::new();
        active.upsert_file("actors.stasis", source(true, false));
        active.compile().expect("compile active enum lane");
        active
            .write_global_collection_scalar("actors", "phase", 0, JitScalarValue::I32(1))
            .expect("seed enum lane");
        active
            .write_global_collection_scalar("actors", "hp", 0, JitScalarValue::I32(17))
            .expect("seed retained lane");
        assert_eq!(
            active.global_collection_field_type("actors", "phase"),
            None,
            "public builtin type reporting does not name enum lanes"
        );
        assert!(active.has_global_collection_field("actors", "phase"));

        let mut candidate = active.staged_candidate();
        candidate.upsert_file("actors.stasis", source(false, true));
        candidate
            .compile_staged()
            .expect("compile candidate without the enum lane and with a new lane");
        let preview = plan_state_migration(
            &active.state_layout(),
            &candidate.state_layout(),
            Vec::new(),
            false,
            None,
        )
        .expect("plan removal of the enum lane");
        assert!(!preview.state_layout_compatible);
        assert!(preview
            .rejection
            .as_deref()
            .is_some_and(|message| message.contains("non-migratable")));
        assert!(!candidate.has_global_collection_field("actors", "phase"));
        assert!(candidate.has_global_collection_field("actors", "rank"));

        // This exercises the runtime snapshot/restore primitive directly. The
        // planner correctly rejects migration of the enum-bearing collection;
        // this does not assert that such a migration can be activated.
        let snapshot = capture_runtime_state(&active, &candidate, MAX_STATE_SNAPSHOT_BYTES)
            .expect("capture active and candidate collection lanes");
        active
            .write_global_collection_scalar("actors", "phase", 0, JitScalarValue::I32(7))
            .expect("mutate active enum lane");
        active
            .write_global_collection_scalar("actors", "hp", 0, JitScalarValue::I32(99))
            .expect("mutate active shared lane");
        candidate
            .write_global_collection_scalar("actors", "rank", 0, JitScalarValue::I32(88))
            .expect("mutate candidate-only lane");

        restore_runtime_state(&active, &candidate, &snapshot)
            .expect("restore enum and candidate-only collection lanes");

        assert_eq!(
            active.read_global_collection_scalar("actors", "phase", 0),
            Ok(JitScalarValue::I32(1)),
            "the removed named lane is restored into the active generation"
        );
        assert_eq!(
            active.read_global_collection_scalar("actors", "hp", 0),
            Ok(JitScalarValue::I32(17))
        );
        assert_eq!(
            candidate.read_global_collection_scalar("actors", "rank", 0),
            Ok(JitScalarValue::I32(0)),
            "the candidate-only lane is restored into the candidate generation"
        );
    }

    fn required_snapshot_bytes(active: &JitProcess, candidate: &JitProcess) -> usize {
        let error = capture_runtime_state(active, candidate, 0)
            .expect_err("a zero-byte limit reports the required size");
        error
            .strip_prefix("live runtime snapshot requires ")
            .and_then(|rest| rest.split(' ').next())
            .and_then(|bytes| bytes.parse().ok())
            .unwrap_or_else(|| panic!("unexpected limit diagnostic: {error}"))
    }

    #[test]
    fn runtime_snapshot_costs_each_array_lane_its_element_width() {
        // Six u8[32768] fields are 196608 bytes of state. Capturing each
        // element as a tagged scalar charged 16 bytes apiece (3.1 MB).
        let lanes = |fields: usize, element: &str| {
            let decl: String = (0..fields)
                .map(|index| format!("lane{index}: {element}[32768]; "))
                .collect();
            let source = format!(
                "struct World {{ {decl}tick: i32; }}
global world: World;
function main(): i32 {{ return world.tick; }}
"
            );
            let mut active = JitProcess::new();
            active.upsert_file("world.stasis", source);
            active.compile().expect("compile array lanes");
            let candidate = active.staged_candidate();
            required_snapshot_bytes(&active, &candidate)
        };
        let base = lanes(0, "u8");
        for (element, width) in [("u8", 1), ("u16", 2), ("i32", 4), ("f32", 4), ("f64", 8)] {
            let per_lane = (lanes(6, element) - base) / 6;
            let overhead = per_lane - 32768 * width;
            assert!(
                overhead <= 64,
                "{element}[32768] lane costs {per_lane} bytes, expected about {}",
                32768 * width
            );
        }
    }

    #[test]
    fn large_u8_state_snapshots_and_restores_within_the_live_limit() {
        // 600000 u8 elements fit the 8 MiB limit many times over, but
        // exceeded it at 16 bytes per element.
        let source = "struct World { cells: u8[600000]; tick: i32; }
global world: World;
function main(): i32 { return world.tick; }
";
        let mut active = JitProcess::new();
        active.upsert_file("world.stasis", source);
        active.compile().expect("compile large u8 state");
        let candidate = active.staged_candidate();
        let probes = [0, 1, 299_999, 599_999];
        for index in probes {
            active
                .write_global_collection_scalar(
                    "world.cells",
                    "",
                    index,
                    JitScalarValue::U8((index % 251) as u8 + 1),
                )
                .expect("seed u8 lane");
        }

        let snapshot = capture_runtime_state(&active, &candidate, MAX_STATE_SNAPSHOT_BYTES)
            .expect("600000 u8 elements fit the live snapshot limit");
        for index in probes {
            active
                .write_global_collection_scalar("world.cells", "", index, JitScalarValue::U8(0))
                .expect("mutate u8 lane");
        }
        restore_runtime_state(&active, &candidate, &snapshot).expect("restore u8 lane");
        for index in probes {
            assert_eq!(
                active.read_global_collection_scalar("world.cells", "", index),
                Ok(JitScalarValue::U8((index % 251) as u8 + 1))
            );
        }
    }

    #[test]
    fn state_really_over_the_live_limit_is_still_refused() {
        let oversized = "struct World { cells: i32[2200000]; }
global world: World;
function main(): i32 { return 0; }
";
        let mut active = JitProcess::new();
        active.upsert_file("world.stasis", oversized);
        active.compile().expect("compile oversized state");
        let candidate = active.staged_candidate();
        let error = capture_runtime_state(&active, &candidate, MAX_STATE_SNAPSHOT_BYTES)
            .expect_err("8.8 MB of i32 state exceeds the live limit");
        assert!(error.contains("limit is 8388608 bytes"), "{error}");
    }

    #[test]
    fn non_migratable_collection_shape_rejects_before_activation() {
        let collection = |capacity| JitStateCollectionLayout {
            path: "rows".to_string(),
            capacity,
            element_shape: "{value:i32,samples:f32[2]}".to_string(),
            fully_migratable: false,
            fields: vec![JitStateCollectionFieldLayout {
                field: "value".to_string(),
                type_name: "i32".to_string(),
                storage_type_name: "i32".to_string(),
                element_count: None,
            }],
        };
        let active = JitStateLayout {
            scalars: Vec::new(),
            collections: vec![collection(4)],
            structs: Vec::new(),
            opaque: Vec::new(),
        };
        let incoming = JitStateLayout {
            scalars: Vec::new(),
            collections: vec![collection(8)],
            structs: Vec::new(),
            opaque: Vec::new(),
        };

        let preview = plan_state_migration(&active, &incoming, Vec::new(), false, None)
            .expect("plan deterministic rejection");

        assert!(!preview.state_layout_compatible);
        assert!(preview
            .rejection
            .as_deref()
            .is_some_and(|message| message.contains("non-migratable")));
    }
}
