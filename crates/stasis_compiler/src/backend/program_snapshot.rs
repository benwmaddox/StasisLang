//! Immutable semantic program description shared by every compiler consumer.
//!
//! Code pointers and object paths are deliberately kept in `artifact_mappings`:
//! they describe a target build, not Stasis program semantics or state layout.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::backend::assets::{
    collect_asset_loaders, discover_asset_references, sprite_render_loader_targets, AssetReference,
};
use crate::backend::compile_analysis::{
    build_compile_analysis_cache, compute_files_fingerprint, is_nested_fixed_array_collection_path,
    resolve_preferred_extern_call_signatures, CompileAnalysisCache,
};
use crate::backend::hash::hash_string_literal;
use crate::backend::hot_render::{
    analyze_hot_render_images, HotRenderImageMetadata, HotRenderTransitionAnalysis,
    HotRenderTransitionMetadata,
};
use crate::backend::input_usage::{
    analyze_host_frame_input_usage_with_functions, HostFrameInputField, HostFrameInputUsage,
    HOST_F32_COUNT, HOST_FRAME_SCHEMA_VERSION, HOST_I32_COUNT,
};
use crate::backend::reachability::compute_reachable_function_ids_with_policy;
use crate::backend::state_layout::{
    build_state_layout, collection_field_element_count, is_replay_host_or_presentation_path,
    state_layout_digest, typed_collection_layout_metadata, StateLayout,
};
use crate::backend::text_coverage::{analyze_text_coverage, TextCoverageProof};
use crate::backend::ReachabilityPolicy;
use crate::compiler::{FunctionId, FunctionMeta, SourceFile};
use crate::data_flow::FunctionDataFlowSummary;
use crate::frontend::module_graph::ModuleGraph;
use crate::frontend::types::{TypeId, TypeInfo, TypeTable, TypedCollectionDescriptor};
use crate::frontend::{
    lexer::{lex, TokenKind},
    parser::parse_string_literal_text,
};
use crate::identity::SymbolId;
use crate::ir::hir::FunctionHIR;
use sha2::{Digest, Sha256};
use std::ops::Range;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramArtifactMapping {
    pub function_id: FunctionId,
    pub symbol_id: SymbolId,
    pub symbol: String,
    pub target_path: Option<String>,
    pub code_pointer: Option<u64>,
}

/// Stable semantic description of a function at an accepted compilation boundary.
///
/// Compiler work flags (such as `FunctionMeta::dirty`) are deliberately not retained:
/// they describe cache history, not the program that JIT/AOT consumers agree on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramFunction {
    pub id: FunctionId,
    pub symbol_id: SymbolId,
    pub name: String,
    pub module_alias: String,
    pub name_hash: u64,
    pub file_id: u32,
    pub source_range: Range<u32>,
    pub signature_range: Range<u32>,
    pub signature_hash: u64,
    pub body_hash: u64,
    pub param_names: Vec<String>,
    pub params: Vec<TypeId>,
    pub return_type: TypeId,
    pub dependencies: Vec<FunctionId>,
    pub dependents: Vec<FunctionId>,
}

/// Resolved host import retained for consumers that must audit an exact runtime
/// contract rather than trusting a source-level effect label or function name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramExternImport {
    pub name: String,
    pub symbol: String,
    pub params: Vec<TypeId>,
    pub return_type: TypeId,
    pub returns_void: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProgramReplayInputField {
    pub slot: usize,
    pub index: usize,
    pub path: String,
    pub family: String,
}

impl From<&HostFrameInputField> for ProgramReplayInputField {
    fn from(field: &HostFrameInputField) -> Self {
        Self {
            slot: field.slot,
            index: field.index,
            path: field.path.clone(),
            family: field.family.as_str().to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProgramReplayCompatibility {
    pub schema: String,
    pub support: String,
    pub host_frame_schema_version: u32,
    pub host_i32_count: usize,
    pub host_f32_count: usize,
    pub observed_i32: Vec<ProgramReplayInputField>,
    pub observed_f32: Vec<ProgramReplayInputField>,
    pub input_usage_sha256: String,
    pub state_layout_sha256: String,
    pub compiler_layout_sha256: String,
    pub hash_scope: String,
    pub determinism_profile: String,
    pub state_snapshot: ProgramReplayStateSnapshot,
}

/// Stable compiler-owned description of the byte stream exposed by packaged replay hosts.
///
/// The stream contains only persistent simulation values. It is deliberately not a dump of
/// the host process or a target's native storage layout: entries are sorted by their Stasis
/// path/field identity and each value is encoded with the fixed little-endian width in this
/// descriptor. Native and Wasm generators consume this same descriptor. A target may still
/// produce different floating-point results; this contract does not promise cross-target float
/// identity.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProgramReplayStateSnapshot {
    pub schema: String,
    pub abi_version: u32,
    pub support: String,
    pub byte_order: String,
    pub hash_scope: String,
    pub required_bytes: u64,
    pub entries: Vec<ProgramReplayStateEntry>,
    pub unsupported_paths: Vec<String>,
    pub size_operation: String,
    pub write_operation: String,
    pub restore_operation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProgramReplayStateEntry {
    /// `scalar` for one global value or `collection` for a field lane. This is
    /// explicit because primitive collection lanes legitimately have an empty
    /// `field`, so field emptiness cannot identify a scalar.
    pub kind: String,
    /// The global scalar path, or the owning collection path for a field lane.
    pub path: String,
    /// Empty for a scalar and for primitive collection lanes; otherwise the
    /// collection field/lane name.
    pub field: String,
    pub storage_type: String,
    pub offset: u64,
    pub element_count: u64,
    pub element_bytes: u8,
}

pub const REPLAY_STATE_SNAPSHOT_ABI_VERSION: u32 = 2;
pub const REPLAY_STATE_SNAPSHOT_SCHEMA: &str = "stasis.replay_state_snapshot.v2";
pub const REPLAY_STATE_SNAPSHOT_SIZE_OPERATION: &str = "stasis_replay_state_snapshot_size";
pub const REPLAY_STATE_SNAPSHOT_WRITE_OPERATION: &str = "stasis_replay_state_snapshot_write";
pub const REPLAY_STATE_SNAPSHOT_RESTORE_OPERATION: &str = "stasis_replay_state_snapshot_restore";

impl ProgramReplayStateSnapshot {
    pub fn supported(&self) -> bool {
        self.support == "canonical_bytes" && self.unsupported_paths.is_empty()
    }
}

fn build_replay_state_snapshot(
    layout: &StateLayout,
    global_path_types: &crate::backend::compile_analysis::GlobalPathTypeMap,
    types: &TypeTable,
) -> Result<ProgramReplayStateSnapshot, String> {
    let mut entries = Vec::new();
    let mut unsupported_paths = layout
        .opaque
        .iter()
        .filter(|value| !is_replay_host_or_presentation_path(global_path_types, types, &value.path))
        .map(|value| value.path.clone())
        .collect::<Vec<_>>();
    let mut offset = 0u64;

    let mut scalars = layout.scalars.iter().collect::<Vec<_>>();
    scalars.sort_by(|left, right| left.path.cmp(&right.path));
    for scalar in scalars {
        if is_replay_host_or_presentation_path(global_path_types, types, &scalar.path) {
            continue;
        }
        let Some(element_bytes) = replay_storage_width(scalar.storage_type_name()) else {
            unsupported_paths.push(scalar.path.clone());
            continue;
        };
        entries.push(ProgramReplayStateEntry {
            kind: "scalar".to_string(),
            path: scalar.path.clone(),
            field: String::new(),
            storage_type: scalar.storage_type_name().to_string(),
            offset,
            element_count: 1,
            element_bytes,
        });
        offset = offset
            .checked_add(u64::from(element_bytes))
            .ok_or_else(|| "replay state snapshot byte size overflow".to_string())?;
    }

    let mut collections = layout.collections.iter().collect::<Vec<_>>();
    collections.sort_by(|left, right| left.path.cmp(&right.path));
    for collection in collections {
        if is_replay_host_or_presentation_path(global_path_types, types, &collection.path) {
            continue;
        }
        let mut fields = collection.fields.iter().collect::<Vec<_>>();
        fields.sort_by(|left, right| left.field.cmp(&right.field));
        for field in fields {
            let label = format!("{}.{}", collection.path, field.field);
            let Some(element_bytes) = replay_storage_width(field.storage_type_name()) else {
                unsupported_paths.push(label);
                continue;
            };
            let element_count = collection_field_element_count(
                collection,
                field,
                u64::try_from(collection.capacity).unwrap_or(0),
            );
            entries.push(ProgramReplayStateEntry {
                kind: "collection".to_string(),
                path: collection.path.clone(),
                field: field.field.clone(),
                storage_type: field.storage_type_name().to_string(),
                offset,
                element_count,
                element_bytes,
            });
            offset = offset
                .checked_add(
                    element_count
                        .checked_mul(u64::from(element_bytes))
                        .ok_or_else(|| "replay state snapshot byte size overflow".to_string())?,
                )
                .ok_or_else(|| "replay state snapshot byte size overflow".to_string())?;
        }
    }

    unsupported_paths.sort();
    unsupported_paths.dedup();
    Ok(ProgramReplayStateSnapshot {
        schema: REPLAY_STATE_SNAPSHOT_SCHEMA.to_string(),
        abi_version: REPLAY_STATE_SNAPSHOT_ABI_VERSION,
        // Keep target-neutral metadata conservative until each packaged target
        // confirms that all three canonical operations are exported for this
        // exact layout.
        support: "descriptor_only".to_string(),
        byte_order: "little_endian".to_string(),
        hash_scope: "simulation_after_tick".to_string(),
        required_bytes: offset,
        entries,
        unsupported_paths,
        size_operation: REPLAY_STATE_SNAPSHOT_SIZE_OPERATION.to_string(),
        write_operation: REPLAY_STATE_SNAPSHOT_WRITE_OPERATION.to_string(),
        restore_operation: REPLAY_STATE_SNAPSHOT_RESTORE_OPERATION.to_string(),
    })
}

fn replay_storage_width(type_name: &str) -> Option<u8> {
    match type_name {
        "bool" | "u8" => Some(1),
        "u16" => Some(2),
        "i32" | "f32" | "u32" => Some(4),
        "f64" => Some(8),
        _ => None,
    }
}

impl From<&FunctionMeta> for ProgramFunction {
    fn from(function: &FunctionMeta) -> Self {
        Self {
            id: function.id,
            symbol_id: function.symbol_id.clone(),
            name: function.name.clone(),
            module_alias: function.module_alias.clone(),
            name_hash: function.name_hash,
            file_id: function.file_id,
            source_range: function.source_range.clone(),
            signature_range: function.signature_range.clone(),
            signature_hash: function.signature_hash,
            body_hash: function.body_hash,
            param_names: function.param_names.clone(),
            params: function.params.clone(),
            return_type: function.return_type,
            dependencies: function.dependencies.clone(),
            dependents: function.dependents.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramCollectionMetadata {
    pub path: String,
    pub capacity: i32,
    pub element_type_id: Option<u16>,
    pub field_type_ids: BTreeMap<String, u16>,
    pub element_shape: String,
    pub fully_migratable: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProjectSettingValue {
    String(String),
    Bool(bool),
    Number(f64),
}

impl ProjectSettingValue {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::String(_) => "string",
            Self::Bool(_) => "bool",
            Self::Number(_) => "number",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectConfiguration {
    pub target: String,
    pub settings: BTreeMap<String, ProjectSettingValue>,
    pub digest: [u8; 32],
    pub generated_api_enabled: bool,
    pub libraries: BTreeMap<String, Vec<String>>,
    pub libraries_digest: [u8; 32],
}

/// One AOT state block (docs/state_blocks.md): its data symbol, initial bytes,
/// and the fields stored in it. Generated C storage defines the block and
/// registers each field at its offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateBlockExport {
    pub symbol: String,
    pub bytes: Vec<u8>,
    pub fields: Vec<StateBlockExportField>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateBlockExportField {
    /// A scalar's state path, or a lane's collection path.
    pub path: String,
    /// `Some(field)` for a lane (`""` for an array's element lane).
    pub field: Option<String>,
    pub offset: usize,
}

#[derive(Debug, Clone)]
pub struct ProgramSnapshot {
    reachability_policy: ReachabilityPolicy,
    source_revision: u64,
    files: Vec<SourceFile>,
    module_graph: ModuleGraph,
    functions: Vec<ProgramFunction>,
    reachable_function_ids: BTreeSet<FunctionId>,
    extern_imports: Vec<ProgramExternImport>,
    host_frame_input_usage: HostFrameInputUsage,
    asset_references: Vec<AssetReference>,
    hot_render_images: Vec<HotRenderImageMetadata>,
    hot_render_transitions: Vec<HotRenderTransitionMetadata>,
    hot_render_transition_analysis: HotRenderTransitionAnalysis,
    text_coverage: TextCoverageProof,
    state_layout: StateLayout,
    replay_state_snapshot: ProgramReplayStateSnapshot,
    layout_digest: [u8; 32],
    compiler_layout_digest: [u8; 32],
    data_flow_summaries: Arc<[FunctionDataFlowSummary]>,
    global_type_ids: BTreeMap<String, u16>,
    collections: Vec<ProgramCollectionMetadata>,
    typed_collection_descriptors: BTreeMap<String, TypedCollectionDescriptor>,
    literal_table: BTreeMap<i32, String>,
    struct_field_type_ids: BTreeMap<u16, BTreeMap<String, u16>>,
    project_configuration: Option<ProjectConfiguration>,
    types: TypeTable,
    artifact_mappings: BTreeMap<FunctionId, ProgramArtifactMapping>,
    // Lowering-only detail remains private to the backend. Public consumers use the
    // typed snapshot records above instead of reconstructing parser metadata.
    pub(crate) analysis: CompileAnalysisCache,
}

fn semantic_type_fact(types: &TypeTable, type_id: TypeId) -> String {
    types.type_info(type_id).map_or_else(
        || "unknown".to_string(),
        |info| format!("{}:{:?}:{:?}", info.name, info.category, info.layout),
    )
}

fn compiler_layout_digest(
    analysis: &CompileAnalysisCache,
    functions: &[FunctionMeta],
    types: &TypeTable,
) -> [u8; 32] {
    let mut facts = Vec::new();
    let mut pending_type_ids = Vec::new();
    for (type_id, fields) in &analysis.named_struct_field_types {
        pending_type_ids.push(*type_id);
        pending_type_ids.extend(fields.values().copied());
        let mut fact = format!("struct:{}", semantic_type_fact(types, *type_id));
        for (field, field_type) in fields {
            fact.push_str(&format!(
                ";{field}:{}",
                semantic_type_fact(types, *field_type)
            ));
        }
        facts.push(fact);
    }
    for (path, type_id) in &analysis.global_path_types {
        pending_type_ids.push(*type_id);
        facts.push(format!(
            "global:{path}:{}",
            semantic_type_fact(types, *type_id)
        ));
    }
    for (path, info) in &analysis.collection_infos {
        pending_type_ids.extend(info.element_type);
        pending_type_ids.extend(info.field_types.values().copied());
        let element = info.element_type.map_or_else(
            || "none".to_string(),
            |type_id| semantic_type_fact(types, type_id),
        );
        let mut fact = format!(
            "collection:{path}:{}:{}:{}:{element}",
            info.len, info.element_shape, info.fully_migratable
        );
        for (field, type_id) in &info.field_types {
            fact.push_str(&format!(";{field}:{}", semantic_type_fact(types, *type_id)));
        }
        facts.push(fact);
    }
    for (path, descriptor) in &analysis.typed_collection_descriptors {
        pending_type_ids.extend(descriptor.element_type);
        pending_type_ids.extend(descriptor.key_type);
        pending_type_ids.extend(descriptor.value_type);
        pending_type_ids.extend(descriptor.lanes.iter().map(|lane| lane.type_id));
        facts.push(format!(
            "typed_collection:{path}:{}",
            typed_collection_layout_metadata(descriptor, types)
        ));
    }
    for function in functions {
        pending_type_ids.extend(function.params.iter().copied());
        pending_type_ids.push(function.return_type);
    }
    let mut seen_type_ids = BTreeSet::new();
    let mut semantic_types = BTreeSet::new();
    while let Some(type_id) = pending_type_ids.pop() {
        if !seen_type_ids.insert(type_id) {
            continue;
        }
        if types.type_info(type_id).is_some() {
            semantic_types.insert(format!("type:{}", semantic_type_fact(types, type_id)));
        }
        if let Some(element_type) = types.indexed_element_type_id(type_id) {
            pending_type_ids.push(element_type);
        }
    }
    facts.extend(semantic_types);
    facts.sort();
    let digest = Sha256::digest(facts.join("\n").as_bytes());
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&digest);
    bytes
}

impl ProgramSnapshot {
    pub(crate) fn build(
        reachability_policy: ReachabilityPolicy,
        source_revision: u64,
        files: &[SourceFile],
        module_graph: &ModuleGraph,
        functions: &[FunctionMeta],
        types: &TypeTable,
        data_flow_summaries: Arc<[FunctionDataFlowSummary]>,
        required_emit_roots: &[String],
        function_hirs: &BTreeMap<FunctionId, FunctionHIR>,
        source_function_hirs: &BTreeMap<FunctionId, FunctionHIR>,
        analysis: CompileAnalysisCache,
        project_configuration: Option<ProjectConfiguration>,
    ) -> Result<Self, String> {
        let state_layout = build_state_layout(
            &analysis.global_path_types,
            &analysis.collection_infos,
            &analysis.typed_collection_descriptors,
            types,
        )?;
        let replay_state_snapshot =
            build_replay_state_snapshot(&state_layout, &analysis.global_path_types, types)?;
        let layout_digest = state_layout_digest(&state_layout)?;
        let compiler_layout_digest = compiler_layout_digest(&analysis, functions, types);
        let mut collections: Vec<ProgramCollectionMetadata> = analysis
            .collection_infos
            .iter()
            .filter_map(|(path, info)| {
                if is_nested_fixed_array_collection_path(path, &analysis.collection_infos, types) {
                    return None;
                }
                let layout = state_layout
                    .collections
                    .iter()
                    .find(|collection| collection.path == *path);
                Some(ProgramCollectionMetadata {
                    path: path.clone(),
                    capacity: info.len,
                    element_type_id: info.element_type,
                    field_type_ids: info.field_types.clone(),
                    element_shape: layout
                        .map(|collection| collection.element_shape.clone())
                        .unwrap_or_else(|| info.element_shape.clone()),
                    fully_migratable: layout.is_some_and(|collection| collection.fully_migratable),
                })
            })
            .collect();
        for (path, descriptor) in &analysis.typed_collection_descriptors {
            let layout = state_layout
                .collections
                .iter()
                .find(|collection| collection.path == *path)
                .ok_or_else(|| {
                    format!("typed collection '{path}' is missing from snapshot state layout")
                })?;
            let field_type_ids = layout
                .fields
                .iter()
                .filter_map(|field| {
                    descriptor
                        .lanes
                        .iter()
                        .find(|lane| lane.name == field.field)
                        .map(|lane| (field.field.clone(), lane.type_id))
                })
                .collect();
            collections.push(ProgramCollectionMetadata {
                path: path.clone(),
                capacity: layout.capacity,
                element_type_id: descriptor.element_type,
                field_type_ids,
                element_shape: layout.element_shape.clone(),
                fully_migratable: layout.fully_migratable,
            });
        }
        collections.sort_by(|left, right| left.path.cmp(&right.path));
        let literal_table = collect_program_literals(files)?;
        let reachable_function_ids = compute_reachable_function_ids_with_policy(
            functions,
            required_emit_roots,
            reachability_policy,
        );
        let extern_imports = analysis
            .resolved_extern_signatures
            .iter()
            .map(|signature| ProgramExternImport {
                name: signature.name.clone(),
                symbol: signature.symbol.clone(),
                params: signature.params.clone(),
                return_type: signature.return_type,
                returns_void: signature.return_type == crate::frontend::types::TYPE_ID_VOID,
            })
            .collect();
        let host_frame_input_usage = analyze_host_frame_input_usage_with_functions(
            function_hirs,
            &reachable_function_ids,
            &analysis.constant_values,
            functions,
        );
        let asset_loaders =
            collect_asset_loaders(files, functions, &analysis.resolved_extern_signatures)?;
        let hot_render_loader_targets = sprite_render_loader_targets(
            &asset_loaders,
            files,
            functions,
            types,
            &analysis.resolved_extern_signatures,
        )?;
        let asset_references = discover_asset_references(
            files,
            functions,
            source_function_hirs,
            &asset_loaders,
            &reachable_function_ids,
            &analysis.constant_values,
        )?;
        let collection_capacities = collections
            .iter()
            .map(|collection| (collection.path.clone(), collection.capacity))
            .collect();
        let hot_render = analyze_hot_render_images(
            functions,
            function_hirs,
            source_function_hirs,
            &hot_render_loader_targets,
            &reachable_function_ids,
            &collection_capacities,
            &analysis.constant_values,
        )?;
        let text_coverage = analyze_text_coverage(
            functions,
            function_hirs,
            &reachable_function_ids,
            files,
            &analysis,
            types,
        );
        Ok(Self {
            reachability_policy,
            source_revision,
            files: files.to_vec(),
            module_graph: module_graph.clone(),
            functions: functions.iter().map(ProgramFunction::from).collect(),
            reachable_function_ids,
            extern_imports,
            host_frame_input_usage,
            asset_references,
            hot_render_images: hot_render.images,
            hot_render_transitions: hot_render.transitions,
            hot_render_transition_analysis: hot_render.transition_analysis,
            text_coverage,
            state_layout,
            replay_state_snapshot,
            layout_digest,
            compiler_layout_digest,
            data_flow_summaries,
            global_type_ids: analysis.global_path_types.clone(),
            collections,
            typed_collection_descriptors: analysis.typed_collection_descriptors.clone(),
            literal_table,
            struct_field_type_ids: analysis.named_struct_field_types.clone(),
            project_configuration,
            types: types.clone(),
            artifact_mappings: BTreeMap::new(),
            analysis,
        })
    }

    pub fn reachability_policy(&self) -> ReachabilityPolicy {
        self.reachability_policy
    }

    pub fn source_revision(&self) -> u64 {
        self.source_revision
    }
    pub fn project_configuration(&self) -> Option<&ProjectConfiguration> {
        self.project_configuration.as_ref()
    }
    pub fn files(&self) -> &[SourceFile] {
        &self.files
    }
    /// Canonical identity of the exact source set accepted by this snapshot.
    /// Hosts use this rather than rebuilding a target-specific approximation.
    pub fn replay_source_sha256(&self) -> String {
        let mut files = self.files.iter().collect::<Vec<_>>();
        files.sort_by(|left, right| left.path.cmp(&right.path));
        let mut source = Sha256::new();
        source.update(b"stasis.replay.source.v1\0");
        for file in files {
            source.update((file.path.len() as u64).to_le_bytes());
            source.update(file.path.as_bytes());
            source.update((file.content.len() as u64).to_le_bytes());
            source.update(file.content.as_bytes());
        }
        format!("{:x}", source.finalize())
    }
    pub fn module_graph(&self) -> &ModuleGraph {
        &self.module_graph
    }
    /// Every state block, as AOT storage must define it.
    #[cfg(feature = "native")]
    pub fn state_blocks(&self) -> Result<Vec<StateBlockExport>, String> {
        use crate::backend::state_blocks::LeafDefault;
        crate::backend::state_blocks::plan_instance_blocks(
            &self.analysis.global_path_types,
            &self.analysis.collection_infos,
            &self.analysis.struct_block_layouts,
            &self.types,
        )
        .iter()
        .map(|plan| {
            Ok(StateBlockExport {
                symbol: plan.symbol(),
                bytes: crate::backend::aot::aot_state_block_bytes(
                    plan,
                    &self.state_layout,
                    Some(self.state_initialization_plan()),
                )?,
                fields: plan
                    .leaves
                    .iter()
                    .map(|leaf| match &leaf.default {
                        LeafDefault::Scalar(path) => StateBlockExportField {
                            path: path.clone(),
                            field: None,
                            offset: leaf.field.offset,
                        },
                        LeafDefault::Lane { collection, field } => StateBlockExportField {
                            path: collection.clone(),
                            field: Some(field.clone()),
                            offset: leaf.field.offset,
                        },
                    })
                    .collect(),
            })
        })
        .collect()
    }

    pub(crate) fn state_initialization_plan(
        &self,
    ) -> &crate::backend::state_initialization::StateInitializationPlan {
        &self.analysis.initialization_plan
    }
    /// Canonical bits of a declared field default for packaged state storage.
    /// `lane` selects a collection lane; `None` addresses a scalar state path.
    /// Floats keep their IEEE-754 bit pattern; integers use their storage width.
    pub fn state_default_bits(&self, path: &str, lane: Option<&str>) -> Option<u64> {
        let plan = self.state_initialization_plan();
        match lane {
            Some(lane) => plan.collection_lane_default(path, lane),
            None => plan.scalar_default(path),
        }
        .map(|default| default.bits)
    }
    /// Bits the project's data files give to single elements of a lane.
    pub fn state_lane_value_bits(&self, path: &str, lane: &str) -> Vec<(usize, u64)> {
        self.state_initialization_plan()
            .lane_values(path, lane)
            .iter()
            .map(|(index, value)| (*index, value.bits))
            .collect()
    }
    pub fn functions(&self) -> &[ProgramFunction] {
        &self.functions
    }
    pub fn function_by_id(&self, id: FunctionId) -> Option<&ProgramFunction> {
        self.functions.iter().find(|function| function.id == id)
    }
    pub fn reachable_function_ids(&self) -> &BTreeSet<FunctionId> {
        &self.reachable_function_ids
    }
    pub fn extern_imports(&self) -> &[ProgramExternImport] {
        &self.extern_imports
    }
    /// Raw HostFrame values read by the whole reachable game, including tick,
    /// render, and called helper/wrapper bodies.
    pub fn host_frame_input_usage(&self) -> &HostFrameInputUsage {
        &self.host_frame_input_usage
    }
    pub fn replay_compatibility(&self) -> ProgramReplayCompatibility {
        ProgramReplayCompatibility {
            schema: "stasis.replay_compatibility.v1".to_string(),
            support: "metadata_only".to_string(),
            host_frame_schema_version: HOST_FRAME_SCHEMA_VERSION,
            host_i32_count: HOST_I32_COUNT,
            host_f32_count: HOST_F32_COUNT,
            observed_i32: self
                .host_frame_input_usage
                .i32_fields()
                .iter()
                .map(ProgramReplayInputField::from)
                .collect(),
            observed_f32: self
                .host_frame_input_usage
                .f32_fields()
                .iter()
                .map(ProgramReplayInputField::from)
                .collect(),
            input_usage_sha256: self.host_frame_input_usage.identity_sha256(),
            state_layout_sha256: hex_digest(self.layout_digest),
            compiler_layout_sha256: hex_digest(self.compiler_layout_digest),
            hash_scope: "simulation_after_tick".to_string(),
            determinism_profile: "input_only_no_external_observations".to_string(),
            state_snapshot: self.replay_state_snapshot.clone(),
        }
    }
    pub fn asset_references(&self) -> &[AssetReference] {
        &self.asset_references
    }
    pub fn hot_render_images(&self) -> &[HotRenderImageMetadata] {
        &self.hot_render_images
    }
    pub fn hot_render_transitions(&self) -> &[HotRenderTransitionMetadata] {
        &self.hot_render_transitions
    }
    pub fn hot_render_transition_analysis(&self) -> &HotRenderTransitionAnalysis {
        &self.hot_render_transition_analysis
    }
    /// Conservative compiler proof consumed by later release font tooling.
    /// `Unknown` always means the complete font must be retained.
    pub fn text_coverage(&self) -> &TextCoverageProof {
        &self.text_coverage
    }
    pub fn state_layout(&self) -> &StateLayout {
        &self.state_layout
    }
    pub fn layout_digest(&self) -> [u8; 32] {
        self.layout_digest
    }
    /// Digest of compiler-visible storage and type layouts that may be embedded in machine code.
    /// This is intentionally distinct from `layout_digest`, which versions persistent state and
    /// governs migration compatibility.
    pub fn compiler_layout_digest(&self) -> [u8; 32] {
        self.compiler_layout_digest
    }
    pub fn data_flow_summaries(&self) -> &[FunctionDataFlowSummary] {
        &self.data_flow_summaries
    }
    #[cfg(test)]
    pub(crate) fn data_flow_summaries_shared(&self) -> Arc<[FunctionDataFlowSummary]> {
        Arc::clone(&self.data_flow_summaries)
    }
    pub fn global_type_ids(&self) -> &BTreeMap<String, u16> {
        &self.global_type_ids
    }
    pub fn collections(&self) -> &[ProgramCollectionMetadata] {
        &self.collections
    }
    /// Compiler-owned collection descriptors are retained as immutable snapshot metadata so
    /// storage planning does not need to rediscover typed collection identity from source text.
    pub fn typed_collection_descriptors(&self) -> &BTreeMap<String, TypedCollectionDescriptor> {
        &self.typed_collection_descriptors
    }
    pub fn literal_table(&self) -> &BTreeMap<i32, String> {
        &self.literal_table
    }
    pub fn string_literals(&self) -> Vec<String> {
        self.literal_table.values().cloned().collect()
    }
    pub fn struct_field_type_ids(&self) -> &BTreeMap<u16, BTreeMap<String, u16>> {
        &self.struct_field_type_ids
    }
    pub fn type_info(&self, id: TypeId) -> Option<&TypeInfo> {
        self.types.type_info(id)
    }
    pub fn types(&self) -> &TypeTable {
        &self.types
    }
    pub fn artifact_mappings(&self) -> &BTreeMap<FunctionId, ProgramArtifactMapping> {
        &self.artifact_mappings
    }

    pub(crate) fn set_artifact_mappings(
        &mut self,
        mappings: impl IntoIterator<Item = ProgramArtifactMapping>,
    ) -> Result<(), String> {
        let mut validated = BTreeMap::new();
        for mapping in mappings {
            if mapping.symbol_id.fn_id() != mapping.function_id {
                return Err(format!(
                    "artifact identity invariant failed: '{}' derives {:08x}, mapping carries {:08x}",
                    mapping.symbol_id,
                    mapping.symbol_id.fn_id(),
                    mapping.function_id
                ));
            }
            validated.insert(mapping.function_id, mapping);
        }
        self.artifact_mappings = validated;
        Ok(())
    }

    pub(crate) fn set_artifact_paths(&mut self, paths: &BTreeMap<FunctionId, String>) {
        for (function_id, path) in paths {
            if let Some(mapping) = self.artifact_mappings.get_mut(function_id) {
                mapping.target_path = Some(path.clone());
            }
        }
    }
}

fn hex_digest(digest: [u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn collect_program_literals(files: &[SourceFile]) -> Result<BTreeMap<i32, String>, String> {
    // Literal identity is file-semantic rather than reachability-dependent: tooling and target
    // runtimes see the same immutable table, while lowering decides which entries are referenced.
    let mut literals = BTreeMap::new();
    let mut insert = |value: String| {
        let id = hash_string_literal(&value);
        match literals.insert(id, value.clone()) {
            Some(previous) if previous != value => Err(format!(
                "string literal hash collision for id {id}: '{previous}' vs '{value}'"
            )),
            _ => Ok(()),
        }
    };
    for file in files {
        // `AssetPaths.path(index)` can select any listed file at runtime.
        for path in file.asset_folders.values().flat_map(|paths| paths.iter()) {
            insert(path.clone())?;
        }
        // Most code-only hot edits have no quoted literals. Avoid a second full lexer pass
        // in that common path while retaining all-source (including unreachable) coverage.
        if !file.content.as_bytes().contains(&b'"') {
            continue;
        }
        for token in lex(&file.content)? {
            if token.kind != TokenKind::StringLiteral {
                continue;
            }
            insert(parse_string_literal_text(
                &file.content[token.start..token.end],
            )?)?;
        }
    }
    Ok(literals)
}

pub fn canonical_layout_digest_for_files(
    files: impl IntoIterator<Item = (String, String)>,
) -> Result<[u8; 32], String> {
    canonical_layout_digest_with_root(None, files)
}

fn canonical_layout_digest_with_root(
    project_root: Option<String>,
    files: impl IntoIterator<Item = (String, String)>,
) -> Result<[u8; 32], String> {
    let mut compiler = crate::compiler::Compiler::new();
    if let Some(project_root) = project_root {
        compiler.set_project_root(project_root)?;
    }
    for (path, source) in files {
        compiler.upsert_file(path, source);
    }
    compiler
        .index_pass()
        .map_err(|error| format!("canonical layout index failed: {error:?}"))?;
    compiler.types_mut().ensure_utf8_view_id()?;
    compiler.types_mut().ensure_ascii_view_id()?;
    let mut types = compiler.types().clone();
    let revision = compute_files_fingerprint(compiler.files());
    let analysis = build_compile_analysis_cache(
        compiler.files(),
        compiler.module_graph(),
        compiler.functions(),
        &mut types,
        revision,
        resolve_preferred_extern_call_signatures,
    )?;
    let function_hirs = compiler
        .analysis_hirs(&[])
        .map_err(|error| format!("canonical hot-render HIR failed: {error:?}"))?;
    let source_function_hirs = compiler
        .source_hirs_with_policy(&[], ReachabilityPolicy::Development)
        .map_err(|error| format!("canonical source HIR failed: {error:?}"))?;
    ProgramSnapshot::build(
        ReachabilityPolicy::Development,
        revision,
        compiler.files(),
        compiler.module_graph(),
        compiler.functions(),
        &types,
        compiler.data_flow_summaries_shared(),
        &[],
        &function_hirs,
        &source_function_hirs,
        analysis,
        None,
    )
    .map(|snapshot| snapshot.layout_digest())
}

/// Canonical state-layout identity for legacy/tooling callers.  Unlike a full
/// ProgramSnapshot this intentionally does not resolve call signatures or
/// extern symbols: function bodies cannot affect state layout.
pub fn canonical_state_layout_digest_for_files(
    files: impl IntoIterator<Item = (String, String)>,
) -> Result<[u8; 32], String> {
    let files = files
        .into_iter()
        .map(|(path, content)| crate::compiler::SourceFile {
            hash: crate::frontend::indexer::hash_text(&content),
            path,
            original_content: content.clone(),
            content,
            functions: Vec::new(),
            asset_folders: Default::default(),
        })
        .collect::<Vec<_>>();
    let mut types = TypeTable::new();
    types.ensure_utf8_view_id()?;
    types.ensure_ascii_view_id()?;
    let constants =
        crate::backend::compile_analysis::collect_top_level_constant_values(&files, &mut types)?;
    let typed_collections =
        crate::backend::compile_analysis::collect_typed_collection_descriptors(&files, &mut types)?;
    let globals = crate::backend::compile_analysis::collect_global_path_types(
        &files, &mut types, &constants,
    )?;
    let collections = crate::backend::compile_analysis::collect_foreach_collection_infos(
        &files, &mut types, &constants,
    )?;
    let layout = build_state_layout(&globals, &collections, &typed_collections, &types)?;
    state_layout_digest(&layout)
}

pub fn semantic_revision_with_required_roots(
    files_fingerprint: u64,
    required_roots: &[String],
) -> u64 {
    semantic_revision_with_policy(
        files_fingerprint,
        required_roots,
        ReachabilityPolicy::Development,
    )
}

pub fn semantic_revision_with_policy(
    files_fingerprint: u64,
    required_roots: &[String],
    policy: ReachabilityPolicy,
) -> u64 {
    let mut roots = required_roots.to_vec();
    roots.sort();
    roots.dedup();
    let mut revision = files_fingerprint
        ^ match policy {
            ReachabilityPolicy::Development => 0x5354_4153_4953_524f,
            ReachabilityPolicy::Release => 0x5354_4153_4953_5250,
        };
    revision = revision.wrapping_mul(1_099_511_628_211) ^ roots.len() as u64;
    for root in roots {
        revision = revision.wrapping_mul(1_099_511_628_211);
        revision ^= root.len() as u64;
        for byte in root.bytes() {
            revision ^= u64::from(byte);
            revision = revision.wrapping_mul(1_099_511_628_211);
        }
    }
    revision
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::aot::AotProcess;
    use crate::backend::jit::JitProcess;
    use crate::backend::text_coverage::TextCoverageProof;
    use std::fs;

    const SOURCE: &str = "global score: i32;\nfunction main(): i32 { return score; }\n";

    const HOT_RENDER_PRELUDE: &str = r#"
struct Sprite { handle: i32; width: i32; height: i32; }
global hero: Sprite;
function @asset_path(path) load_from(self: Sprite, path: string, width: i32, height: i32): bool { return width > 0 && height > 0; }
function @extern("stasis_jit_sprite_draw") draw(self: Sprite, x: f32, y: f32, alpha: i32, rotation: i32): void;
"#;

    const TEXT_COVERAGE_EXTERN_PRELUDE: &str = r#"
extern function load_font(path: string, size: i32): i32;
extern function measure_text(font: i32, text: string): f32;
"#;

    fn workspace_project_root() -> String {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .to_string_lossy()
            .into_owned()
    }

    fn compile_text_coverage_pair(source: &str) -> (ProgramSnapshot, ProgramSnapshot) {
        let source = format!("{TEXT_COVERAGE_EXTERN_PRELUDE}\n{source}");
        let path = "tests/stasis/text_coverage_graphics_seam.stasis";
        let mut jit = JitProcess::new();
        jit.upsert_file(path, source.clone());
        jit.compile().expect("compile JIT text coverage fixture");
        let mut aot = AotProcess::new();
        aot.upsert_file(path, source);
        aot.compile().expect("compile AOT text coverage fixture");
        (
            jit.program_snapshot().expect("JIT snapshot").clone(),
            aot.program_snapshot().expect("AOT snapshot").clone(),
        )
    }

    fn compile_unlinked_release_text_coverage(source: &str) -> ProgramSnapshot {
        let mut compiler = crate::compiler::Compiler::new();
        let seam_path = "tests/stasis/text_coverage_graphics_seam.stasis";
        compiler.upsert_file(seam_path, TEXT_COVERAGE_EXTERN_PRELUDE);
        compiler.upsert_file("main.stasis", format!("import \"{seam_path}\";\n{source}"));
        compiler
            .index_pass()
            .expect("index unlinked coverage fixture");
        compiler
            .types_mut()
            .ensure_utf8_view_id()
            .expect("register utf8 view");
        compiler
            .types_mut()
            .ensure_ascii_view_id()
            .expect("register ascii view");
        let mut types = compiler.types().clone();
        let revision = compute_files_fingerprint(compiler.files());
        let analysis = build_compile_analysis_cache(
            compiler.files(),
            compiler.module_graph(),
            compiler.functions(),
            &mut types,
            revision,
            resolve_preferred_extern_call_signatures,
        )
        .expect("analyze unlinked coverage fixture");
        let function_hirs = compiler
            .analysis_hirs(&[])
            .expect("lower unlinked coverage fixture");
        let source_function_hirs = compiler
            .source_hirs_with_policy(&[], ReachabilityPolicy::Release)
            .expect("collect unlinked source HIR");
        ProgramSnapshot::build(
            ReachabilityPolicy::Release,
            revision,
            compiler.files(),
            compiler.module_graph(),
            compiler.functions(),
            &types,
            compiler.data_flow_summaries_shared(),
            &[],
            &function_hirs,
            &source_function_hirs,
            analysis,
            None,
        )
        .expect("build unlinked release snapshot")
    }

    #[test]
    fn text_coverage_proves_literal_constant_and_finite_helper_union_with_backend_parity() {
        let (jit, aot) = compile_text_coverage_pair(
            r#"
const TITLE: string = "Café";
function choose_label(show_symbol: bool, fallback: string): string {
    if (show_symbol) { return "Ω"; }
    return fallback;
}
function main(): i32 {
    let font: i32 = load_font("assets/ui.ttf", 18);
    let label: string = choose_label(true, TITLE);
    let width: f32 = measure_text(font, label);
    return 0;
}
"#,
        );
        assert_eq!(jit.text_coverage(), aot.text_coverage());
        let TextCoverageProof::Finite {
            unicode_scalars,
            fonts,
            sinks,
        } = aot.text_coverage()
        else {
            panic!("expected finite text coverage: {:?}", aot.text_coverage());
        };
        assert_eq!(unicode_scalars, &[67, 97, 102, 233, 937]);
        assert_eq!(fonts.len(), 1);
        assert_eq!(fonts[0].path, "assets/ui.ttf");
        assert_eq!(sinks.len(), 1);
        assert_eq!(sinks[0].sink_identity, "stasis_jit_measure_text");
    }

    #[test]
    fn text_coverage_excludes_unreachable_dynamic_helper_under_release_reachability() {
        let (_, aot) = compile_text_coverage_pair(
            r#"
function recursive_label(): string { return recursive_label(); }
function unused_dynamic(): i32 {
    let font: i32 = load_font("assets/unused.ttf", 18);
    let width: f32 = measure_text(font, recursive_label());
    return 0;
}
function main(): i32 {
    let font: i32 = load_font("assets/ui.ttf", 18);
    let width: f32 = measure_text(font, "READY");
    return 0;
}
"#,
        );
        let TextCoverageProof::Finite {
            unicode_scalars,
            fonts,
            ..
        } = aot.text_coverage()
        else {
            panic!("unreachable dynamic helper must not poison release proof");
        };
        assert_eq!(unicode_scalars, &[65, 68, 69, 82, 89]);
        assert_eq!(fonts.len(), 1);
        assert_eq!(fonts[0].path, "assets/ui.ttf");
    }

    #[test]
    fn text_coverage_reports_sorted_unknown_reasons_for_recursive_text_and_font_handle() {
        let (_, aot) = compile_text_coverage_pair(
            r#"
global external_font: i32;
function recursive_label(): string { return recursive_label(); }
function main(): i32 {
    let width: f32 = measure_text(external_font, recursive_label());
    return 0;
}
"#,
        );
        let TextCoverageProof::Unknown { reasons, .. } = aot.text_coverage() else {
            panic!("expected conservative unknown proof");
        };
        assert_eq!(
            reasons
                .iter()
                .map(|reason| reason.code.as_str())
                .collect::<Vec<_>>(),
            vec!["recursive_call", "unknown_font", "unknown_text_value"]
        );
        assert!(reasons.windows(2).all(|pair| pair[0] <= pair[1]));
    }

    #[test]
    fn text_coverage_forwards_finite_font_and_text_into_sink_helper() {
        let (_, aot) = compile_text_coverage_pair(
            r#"
function label_width(font: i32, text: string): f32 {
    return measure_text(font, text);
}
function main(): i32 {
    let font: i32 = load_font("assets/helper.ttf", 18);
    let width: f32 = label_width(font, "HELP");
    return 0;
}
"#,
        );
        let TextCoverageProof::Finite {
            unicode_scalars,
            fonts,
            sinks,
        } = aot.text_coverage()
        else {
            panic!("finite call-site arguments should flow into the sink helper");
        };
        assert_eq!(unicode_scalars, &[69, 72, 76, 80]);
        assert_eq!(fonts[0].path, "assets/helper.ttf");
        assert_eq!(sinks.len(), 1);
    }

    #[test]
    fn text_coverage_unions_shared_font_text_across_sizes_and_paths() {
        let (_, aot) = compile_text_coverage_pair(
            r#"
function label_width(font: i32): f32 { return measure_text(font, "SMALL"); }
function main(): i32 {
    let small: i32 = load_font("assets/shared.ttf", 12);
    let large: i32 = load_font("assets/shared.ttf", 48);
    let first: f32 = label_width(small);
    let second: f32 = measure_text(large, "LARGE 42");
    return 0;
}
"#,
        );
        let TextCoverageProof::Finite {
            unicode_scalars,
            fonts,
            sinks,
        } = aot.text_coverage()
        else {
            panic!("shared finite font uses should remain finite");
        };
        assert_eq!(unicode_scalars, &[32, 50, 52, 65, 69, 71, 76, 77, 82, 83]);
        assert_eq!(fonts.len(), 1);
        assert_eq!(fonts[0].path, "assets/shared.ttf");
        assert_eq!(sinks.len(), 2);
    }

    #[test]
    fn text_coverage_rejects_custom_external_text_and_dynamic_font_loading() {
        let snapshot = compile_unlinked_release_text_coverage(
            r#"
function @extern("custom_localized_label") localized_label(): string;
function @extern("custom_dynamic_font_path") dynamic_font_path(): string;
function @extern("custom_text_operation") custom_text_operation(value: utf8[]): i32;
global outbound_text: utf8[16];
function main(): i32 {
    if (custom_text_operation(outbound_text) == 1) { return 1; }
    let font: i32 = load_font(dynamic_font_path(), 18);
    let width: f32 = measure_text(font, localized_label());
    return 0;
}
"#,
        );
        let TextCoverageProof::Unknown { reasons, .. } = snapshot.text_coverage() else {
            panic!("custom external text and a dynamic font path must remain unknown");
        };
        let codes = reasons
            .iter()
            .map(|reason| reason.code.as_str())
            .collect::<BTreeSet<_>>();
        assert!(codes.contains("custom_text_extern"), "{codes:?}");
        assert!(codes.contains("unknown_font"));
        assert!(codes.contains("unknown_text_value"));
    }

    #[test]
    fn text_coverage_marks_loop_carried_values_unknown_before_a_sink() {
        let (_, aot) = compile_text_coverage_pair(
            r#"
function main(): i32 {
    let font: i32 = load_font("assets/loop.ttf", 18);
    let label: string = "A";
    for (let i: i32 = 0; i < 2; i += 1) {
        let width: f32 = measure_text(font, label);
        label = "B";
    }
    return 0;
}
"#,
        );
        let TextCoverageProof::Unknown {
            reasons,
            fonts,
            sinks,
        } = aot.text_coverage()
        else {
            panic!("loop-carried text and font state must remain conservative");
        };
        assert!(reasons.iter().any(|reason| reason.code == "unknown_font"));
        assert!(reasons
            .iter()
            .any(|reason| reason.code == "unknown_text_value"));
        assert!(fonts.is_empty());
        assert!(sinks.is_empty());
    }

    #[test]
    fn text_coverage_preserves_font_and_sink_evidence_when_buffer_mutation_is_unknown() {
        let main = r#"
import "src/stdlib/stdlib.stasis";
import "tests/stasis/text_coverage_graphics_seam.stasis";
global score_ascii: ascii[16];
global score_utf8: utf8[16];
global score_run: TextRun;
function scramble(value: ascii[]): void { value[0] = 65; }
function main(): i32 {
    let font: i32 = load_font("assets/score.ttf", 24);
    clear(score_ascii);
    push_i32(score_ascii, 7);
    scramble(score_ascii);
    from_ascii(score_utf8, score_ascii, 16);
    if (!score_run.replace_text_from(font, score_utf8)) { return 1; }
    return 0;
}
"#;
        let seam = r#"
struct TextRun { handle: i32; }
extern function load_font(path: string, size: i32): i32;
function @extern("stasis_jit_text_run_replace") replace_text_from(self: TextRun, font: i32, text: utf8[]): bool;
"#;
        let stdlib = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../src/stdlib/stdlib.stasis"
        ));
        let memory = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../src/stdlib/memory.stasis"
        ));
        let mut aot = AotProcess::new();
        aot.upsert_file("main.stasis", main);
        aot.upsert_file("src/stdlib/stdlib.stasis", stdlib);
        aot.upsert_file("src/stdlib/memory.stasis", memory);
        aot.upsert_file("tests/stasis/text_coverage_graphics_seam.stasis", seam);
        aot.compile().expect("compile buffer mutation fixture");
        let TextCoverageProof::Unknown {
            reasons,
            fonts,
            sinks,
        } = aot.program_snapshot().expect("snapshot").text_coverage()
        else {
            panic!("arbitrary output-buffer mutation must remain unknown");
        };
        assert!(reasons
            .iter()
            .any(|reason| reason.code == "unknown_text_value"));
        assert_eq!(fonts[0].path, "assets/score.ttf");
        assert_eq!(sinks.len(), 1);
    }

    fn compile_text_buffer_snapshot(main: &str) -> ProgramSnapshot {
        let seam = r#"
struct TextRun { handle: i32; }
extern function load_font(path: string, size: i32): i32;
function @extern("stasis_jit_text_run_replace") replace_text_from(self: TextRun, font: i32, text: utf8[]): bool;
"#;
        let stdlib = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../src/stdlib/stdlib.stasis"
        ));
        let memory = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../src/stdlib/memory.stasis"
        ));
        let mut aot = AotProcess::new();
        aot.upsert_file("main.stasis", main);
        aot.upsert_file("src/stdlib/stdlib.stasis", stdlib);
        aot.upsert_file("src/stdlib/memory.stasis", memory);
        aot.upsert_file("tests/stasis/text_coverage_graphics_seam.stasis", seam);
        aot.compile().expect("compile text buffer fixture");
        aot.program_snapshot().expect("snapshot").clone()
    }

    #[test]
    fn text_coverage_poison_globals_across_zero_argument_helpers() {
        let snapshot = compile_text_buffer_snapshot(
            r#"
import "src/stdlib/stdlib.stasis";
import "tests/stasis/text_coverage_graphics_seam.stasis";
global score_ascii: ascii[16];
global score_utf8: utf8[16];
global score_run: TextRun;
function corrupt_score(): void { score_ascii[0] = 65; }
function main(): i32 {
    let font: i32 = load_font("assets/score.ttf", 24);
    clear(score_ascii);
    push_i32(score_ascii, 7);
    corrupt_score();
    from_ascii(score_utf8, score_ascii, 16);
    if (!score_run.replace_text_from(font, score_utf8)) { return 1; }
    return 0;
}
"#,
        );
        let TextCoverageProof::Unknown { reasons, .. } = snapshot.text_coverage() else {
            panic!("zero-argument helper may mutate tracked global text");
        };
        assert!(reasons
            .iter()
            .any(|reason| reason.code == "unknown_text_value"));
    }

    #[test]
    fn text_coverage_rejects_buffer_view_aliases_before_later_mutation() {
        let snapshot = compile_text_buffer_snapshot(
            r#"
import "src/stdlib/stdlib.stasis";
import "tests/stasis/text_coverage_graphics_seam.stasis";
global score_ascii: ascii[16];
global score_utf8: utf8[16];
global score_run: TextRun;
function main(): i32 {
    let font: i32 = load_font("assets/score.ttf", 24);
    clear(score_ascii);
    push_i32(score_ascii, 7);
    let alias: ascii[] = score_ascii;
    score_ascii[0] = 65;
    from_ascii(score_utf8, alias, 16);
    if (!score_run.replace_text_from(font, score_utf8)) { return 1; }
    return 0;
}
"#,
        );
        let TextCoverageProof::Unknown { reasons, .. } = snapshot.text_coverage() else {
            panic!("buffer aliases must not retain stale finite coverage");
        };
        assert!(reasons
            .iter()
            .any(|reason| reason.code == "unknown_text_value"));
    }

    #[test]
    fn text_coverage_never_sees_text_fields_of_struct_array_elements() {
        let seam_path = "tests/stasis/text_coverage_graphics_seam.stasis";
        let seam = r#"
struct TextRun { handle: i32; }
extern function load_font(path: string, size: i32): i32;
function @extern("stasis_jit_text_run_replace") replace_text_from(self: TextRun, font: i32, text: utf8[]): bool;
"#;
        let mut aot = AotProcess::new();
        aot.upsert_file(
            "main.stasis",
            format!(
                r#"
import "{seam_path}";
struct Label {{ value: utf8[16]; }}
global labels: Label[2];
global run: TextRun;
function main(): i32 {{
    let font: i32 = load_font("assets/labels.ttf", 18);
    if (!run.replace_text_from(font, labels[0].value)) {{ return 1; }}
    return 0;
}}
"#
            ),
        );
        aot.upsert_file(seam_path, seam);
        // The element's text has no storage to cover, so compilation stops first.
        let error = aot
            .compile()
            .expect_err("a struct array cannot hold a text field");
        assert!(
            format!("{error:?}").contains("an array of 'Label' cannot hold text field 'value'"),
            "{error:?}"
        );
    }

    #[test]
    fn text_coverage_does_not_accept_a_user_draw_text_name_as_a_sink() {
        let seam_path = "tests/stasis/text_coverage_graphics_seam.stasis";
        let spoof_path = "src/stdlib/graphics.stasis";
        let mut aot = AotProcess::new();
        aot.upsert_file(
            "main.stasis",
            format!(
                r#"
import "{seam_path}";
import "{spoof_path}";
function main(): i32 {{
    let font: i32 = load_font("assets/spoof.ttf", 18);
    draw_text(font, "SPOOF");
    return 0;
}}
"#
            ),
        );
        aot.upsert_file(seam_path, TEXT_COVERAGE_EXTERN_PRELUDE);
        aot.upsert_file(
            spoof_path,
            "function draw_text(font: i32, text: string): void { return; }",
        );
        aot.compile().expect("compile sink spoof fixture");
        let TextCoverageProof::Finite {
            unicode_scalars,
            sinks,
            ..
        } = aot.program_snapshot().expect("snapshot").text_coverage()
        else {
            panic!("a non-sink helper does not create unknown display text");
        };
        assert!(unicode_scalars.is_empty());
        assert!(sinks.is_empty());
    }

    #[test]
    fn text_coverage_serde_contract_is_stable_and_sorted() {
        let proof = TextCoverageProof::Finite {
            unicode_scalars: vec![65, 937],
            fonts: vec![crate::backend::text_coverage::TextCoverageFontEvidence {
                path: "assets/ui.ttf".to_string(),
            }],
            sinks: vec![crate::backend::text_coverage::TextCoverageSinkEvidence {
                caller_function_id: 7,
                sink_identity: "stasis_jit_measure_text".to_string(),
                font_path: "assets/ui.ttf".to_string(),
            }],
        };
        assert_eq!(
            serde_json::to_string(&proof).expect("serialize text coverage proof"),
            r#"{"status":"finite","unicode_scalars":[65,937],"fonts":[{"path":"assets/ui.ttf"}],"sinks":[{"caller_function_id":7,"sink_identity":"stasis_jit_measure_text","font_path":"assets/ui.ttf"}]}"#
        );
    }

    #[test]
    fn text_coverage_recognizes_only_the_compiler_owned_decimal_buffer_chain() {
        let main = r#"
import "src/stdlib/stdlib.stasis";
import "tests/stasis/text_coverage_graphics_seam.stasis";
global score_ascii: ascii[16];
global score_utf8: utf8[16];
global score_run: TextRun;
function main(): i32 {
    let font: i32 = load_font("assets/score.ttf", 24);
    clear(score_ascii);
    push_i32(score_ascii, -42);
    from_ascii(score_utf8, score_ascii, 16);
    if (!score_run.replace_text_from(font, score_utf8)) { return 1; }
    return 0;
}
"#;
        let seam = r#"
struct TextRun { handle: i32; }
extern function load_font(path: string, size: i32): i32;
function @extern("stasis_jit_text_run_replace") replace_text_from(self: TextRun, font: i32, text: utf8[]): bool;
"#;
        let stdlib = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../src/stdlib/stdlib.stasis"
        ));
        let memory = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../src/stdlib/memory.stasis"
        ));
        let mut aot = AotProcess::new();
        aot.upsert_file("main.stasis", main);
        aot.upsert_file("src/stdlib/stdlib.stasis", stdlib);
        aot.upsert_file("src/stdlib/memory.stasis", memory);
        aot.upsert_file("tests/stasis/text_coverage_graphics_seam.stasis", seam);
        aot.compile().expect("compile decimal chain fixture");
        let TextCoverageProof::Finite {
            unicode_scalars,
            fonts,
            ..
        } = aot.program_snapshot().expect("snapshot").text_coverage()
        else {
            panic!("compiler-owned decimal chain should be finite");
        };
        assert_eq!(
            unicode_scalars,
            &[45, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57]
        );
        assert_eq!(fonts[0].path, "assets/score.ttf");
    }

    fn hot_render_snapshot(body: &str) -> ProgramSnapshot {
        let mut aot = AotProcess::new();
        aot.upsert_file(
            "tests/stasis/compiler/hot_render.stasis",
            format!("{HOT_RENDER_PRELUDE}\n{body}"),
        );
        aot.compile().expect("compile hot-render fixture");
        aot.program_snapshot().expect("snapshot").clone()
    }

    #[test]
    fn hot_render_metadata_counts_sequential_and_exclusive_draws() {
        let snapshot = hot_render_snapshot(
            r#"
function main(): void { hero.load_from("assets/hero.png", 32, 24); }
function render(): void {
    hero.draw(1.0, 2.0, 255, 0);
    if (true) { hero.draw(3.0, 4.0, 255, 0); }
    else { hero.draw(5.0, 6.0, 255, 0); }
}
"#,
        );
        let [hero] = snapshot.hot_render_images() else {
            panic!(
                "expected one image record: {:?}",
                snapshot.hot_render_images()
            );
        };
        assert_eq!(hero.identity, "hero");
        assert_eq!(hero.logical_path, "assets/hero.png");
        assert_eq!((hero.logical_width, hero.logical_height), (32, 24));
        assert_eq!(hero.max_renders_per_render, Some(2));
        assert!(!hero.atlas_eligible);
        assert_eq!(
            hero.reason,
            "no repeated distinct-image render transition benefit"
        );
    }

    #[test]
    fn hot_render_metadata_matches_between_jit_and_aot() {
        let source = r#"
struct Sprite { handle: i32; width: i32; height: i32; }
global hero: Sprite;
function @asset_path(path) load_from(self: Sprite, path: string, width: i32, height: i32): bool { return width > 0 && height > 0; }
function draw(self: Sprite, x: f32, y: f32, alpha: i32, rotation: i32): void { return; }
function main(): void { hero.load_from("assets/hero.png", 32, 24); }
function render(): void { hero.draw(1.0, 2.0, 255, 0); hero.draw(3.0, 4.0, 255, 0); }
"#;
        let mut jit = JitProcess::new();
        jit.upsert_file("tests/stasis/compiler/hot_render.stasis", source);
        jit.compile().expect("compile JIT hot-render fixture");
        let mut aot = AotProcess::new();
        aot.upsert_file("tests/stasis/compiler/hot_render.stasis", source);
        aot.compile().expect("compile AOT hot-render fixture");
        let jit_snapshot = jit.program_snapshot().expect("JIT snapshot");
        let aot_snapshot = aot.program_snapshot().expect("AOT snapshot");
        assert_eq!(
            jit_snapshot.hot_render_images(),
            aot_snapshot.hot_render_images()
        );
        assert_eq!(
            jit_snapshot.hot_render_transitions(),
            aot_snapshot.hot_render_transitions()
        );
        assert_eq!(
            jit_snapshot.hot_render_transition_analysis(),
            aot_snapshot.hot_render_transition_analysis()
        );
    }

    #[test]
    fn hot_render_transition_evidence_tracks_order_branches_and_fixed_loops() {
        let snapshot = hot_render_snapshot(
            r#"
global a: Sprite;
global b: Sprite;
function main(): void {
    a.load_from("a.png", 16, 16);
    b.load_from("b.png", 16, 16);
}
function render(): void {
    if (true) {
        a.draw(0.0, 0.0, 255, 0);
        b.draw(0.0, 0.0, 255, 0);
    } else {
        b.draw(0.0, 0.0, 255, 0);
        a.draw(0.0, 0.0, 255, 0);
    }
    for (let i: i32 = 0; i < 3; i += 1) {
        a.draw(0.0, 0.0, 255, 0);
        b.draw(0.0, 0.0, 255, 0);
    }
}
"#,
        );
        let transitions = snapshot.hot_render_transitions();
        let a_to_b = transitions
            .iter()
            .find(|transition| transition.from_identity == "a" && transition.to_identity == "b")
            .expect("a to b edge");
        assert_eq!(a_to_b.max_transitions_per_render, Some(4));
        assert_eq!(
            a_to_b.validity,
            crate::backend::hot_render::HotRenderTransitionValidity::Finite
        );
        assert!(a_to_b
            .provenance
            .contains(&crate::backend::hot_render::HotRenderTransitionProvenance::SequenceJoin));
        assert!(a_to_b
            .provenance
            .contains(&crate::backend::hot_render::HotRenderTransitionProvenance::BranchMaximum));
        assert!(a_to_b.provenance.contains(
            &crate::backend::hot_render::HotRenderTransitionProvenance::FixedRepeatInternal
        ));

        let b_to_a = transitions
            .iter()
            .find(|transition| transition.from_identity == "b" && transition.to_identity == "a")
            .expect("b to a edge");
        assert_eq!(b_to_a.max_transitions_per_render, Some(4));
        assert!(b_to_a
            .provenance
            .contains(&crate::backend::hot_render::HotRenderTransitionProvenance::BranchMaximum));
        assert!(b_to_a.provenance.contains(
            &crate::backend::hot_render::HotRenderTransitionProvenance::FixedRepeatBoundary
        ));
        assert_eq!(
            snapshot.hot_render_transition_analysis().validity,
            crate::backend::hot_render::HotRenderTransitionAnalysisValidity::Complete
        );
    }

    #[test]
    fn hot_render_transitions_respect_non_sprite_barriers_and_jit_aot_parity() {
        let source = r#"
struct Sprite { handle: i32; width: i32; height: i32; }
global a: Sprite;
global b: Sprite;
global c: Sprite;
global d: Sprite;
global enabled: bool;
function @asset_path(path) load_from(self: Sprite, path: string, width: i32, height: i32): bool { return width > 0 && height > 0; }
function draw(self: Sprite, x: f32, y: f32, alpha: i32, rotation: i32): void { return; }
function draw_text(font: i32, text: string, x: f32, y: f32, r: f32, g: f32, b: f32, a: f32): void { return; }
function fill_rect(x: f32, y: f32, w: f32, h: f32, r: f32, g: f32, b: f32, a: f32): void { return; }
function text_barrier(): void { draw_text(0, "", 0.0, 0.0, 1.0, 1.0, 1.0, 1.0); }
function pure_helper(): void { return; }
function main(): void {
    a.load_from("a.png", 16, 16);
    b.load_from("b.png", 16, 16);
    c.load_from("c.png", 16, 16);
    d.load_from("d.png", 16, 16);
}
function render(): void {
    a.draw(0.0, 0.0, 255, 0);
    text_barrier();
    b.draw(0.0, 0.0, 255, 0);
    pure_helper();
    c.draw(0.0, 0.0, 255, 0);
    if (enabled) { fill_rect(0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0); }
    d.draw(0.0, 0.0, 255, 0);
}
"#;
        let mut jit = JitProcess::new();
        jit.upsert_file("tests/stasis/compiler/hot_render_barriers.stasis", source);
        jit.compile().expect("compile JIT barrier fixture");
        let mut aot = AotProcess::new();
        aot.upsert_file("tests/stasis/compiler/hot_render_barriers.stasis", source);
        aot.compile().expect("compile AOT barrier fixture");
        let jit_snapshot = jit.program_snapshot().expect("JIT snapshot");
        let aot_snapshot = aot.program_snapshot().expect("AOT snapshot");

        assert_eq!(
            jit_snapshot.hot_render_images(),
            aot_snapshot.hot_render_images()
        );
        assert_eq!(
            jit_snapshot.hot_render_transitions(),
            aot_snapshot.hot_render_transitions()
        );
        assert_eq!(
            jit_snapshot.hot_render_transition_analysis(),
            aot_snapshot.hot_render_transition_analysis()
        );
        let transitions = aot_snapshot.hot_render_transitions();
        assert!(!transitions
            .iter()
            .any(|edge| { edge.from_identity == "a" && edge.to_identity == "b" }));
        assert!(transitions.iter().any(|edge| {
            edge.from_identity == "b"
                && edge.to_identity == "c"
                && edge.max_transitions_per_render == Some(1)
        }));
        assert!(transitions.iter().any(|edge| {
            edge.from_identity == "c"
                && edge.to_identity == "d"
                && edge.max_transitions_per_render == Some(1)
        }));
    }

    #[test]
    fn hot_render_unknown_graphics_externals_make_transition_evidence_incomplete() {
        let snapshot = hot_render_snapshot(
            r#"
global a: Sprite;
global b: Sprite;
extern function @effects(graphics)@extern("stasis_jit_font_status") custom_renderer(font: i32): i32;
function main(): void {
    a.load_from("a.png", 16, 16);
    b.load_from("b.png", 16, 16);
}
function render(): void {
    a.draw(0.0, 0.0, 255, 0);
    custom_renderer(0);
    b.draw(0.0, 0.0, 255, 0);
}
"#,
        );

        assert!(snapshot.hot_render_transitions().is_empty());
        let analysis = snapshot.hot_render_transition_analysis();
        assert_eq!(
            analysis.validity,
            crate::backend::hot_render::HotRenderTransitionAnalysisValidity::Incomplete
        );
        assert_eq!(analysis.pair_count, None);
        assert!(analysis
            .unknown_causes
            .iter()
            .any(|cause| cause.contains("unresolved call target custom_renderer")));
    }

    #[test]
    fn hot_render_dynamic_index_aliases_chess_td_piece_and_enemy_sets() {
        let mut loads = String::new();
        for index in 0..6 {
            loads.push_str(&format!(
                "pieces[{index}].load_from(\"assets/piece-{index}.png\", {}, {}); enemies[{index}].load_from(\"assets/enemy-{index}.png\", {}, {});",
                32 + index * 2,
                28 + index * 2,
                36 + index * 2,
                30 + index * 2,
            ));
        }
        let source = format!(
            r#"
struct Sprite {{ handle: i32; width: i32; height: i32; }}
global pieces: Sprite[6];
global enemies: Sprite[6];
function @asset_path(path) load_from(self: Sprite, path: string, width: i32, height: i32): bool {{ return width > 0 && height > 0; }}
function @extern("stasis_jit_sprite_draw") draw(self: Sprite, x: f32, y: f32, alpha: i32, rotation: i32): void;
function main(): void {{ {loads} }}
function render(): void {{
    for (let kind: i32 = 0; kind < 4; kind += 1) {{
        pieces[kind].draw(0.0, 0.0, 255, 0);
        enemies[kind].draw(0.0, 0.0, 255, 0);
    }}
}}
"#
        );
        let mut aot = AotProcess::new();
        aot.upsert_file("tests/stasis/compiler/hot_render_aliases.stasis", source);
        aot.compile().expect("compile ChessTD-shaped alias fixture");
        let images = aot
            .program_snapshot()
            .expect("snapshot")
            .hot_render_images();

        assert_eq!(images.len(), 12);
        assert!(images
            .iter()
            .all(|image| image.max_renders_per_render == Some(4)));
        assert!(images.iter().all(|image| image.atlas_eligible));
        assert!(images[0].group_logical_pixel_area < 65_536);
        assert_eq!(images[0].group_member_count, 12);
        assert!(images
            .iter()
            .all(|image| image.grouping_key == images[0].grouping_key));
        assert!(images[0].estimated_distinct_transitions > 2);
    }

    #[test]
    fn hot_render_profitability_distinguishes_contiguous_from_interleaved_order() {
        fn snapshot(draws: &str) -> ProgramSnapshot {
            let source = format!(
                r#"
struct Sprite {{ handle: i32; width: i32; height: i32; }}
global a: Sprite;
global b: Sprite;
function @asset_path(path) load_from(self: Sprite, path: string, width: i32, height: i32): bool {{ return width > 0 && height > 0; }}
function @extern("stasis_jit_sprite_draw") draw(self: Sprite, x: f32, y: f32, alpha: i32, rotation: i32): void;
function main(): void {{ a.load_from("a.png", 256, 256); b.load_from("b.png", 128, 256); }}
function render(): void {{ {draws} }}
"#
            );
            let mut aot = AotProcess::new();
            aot.upsert_file("tests/stasis/compiler/hot_render_order.stasis", source);
            aot.compile().expect("compile ordered render fixture");
            aot.program_snapshot().expect("snapshot").clone()
        }
        let contiguous = snapshot(
            "a.draw(0.0,0.0,255,0); a.draw(0.0,0.0,255,0); a.draw(0.0,0.0,255,0); a.draw(0.0,0.0,255,0); b.draw(0.0,0.0,255,0); b.draw(0.0,0.0,255,0); b.draw(0.0,0.0,255,0); b.draw(0.0,0.0,255,0);",
        );
        assert!(contiguous
            .hot_render_images()
            .iter()
            .all(|image| !image.atlas_eligible));

        let interleaved = snapshot(
            "a.draw(0.0,0.0,255,0); b.draw(0.0,0.0,255,0); a.draw(0.0,0.0,255,0); b.draw(0.0,0.0,255,0); a.draw(0.0,0.0,255,0); b.draw(0.0,0.0,255,0); a.draw(0.0,0.0,255,0); b.draw(0.0,0.0,255,0);",
        );
        assert!(interleaved
            .hot_render_images()
            .iter()
            .all(|image| image.atlas_eligible));
        assert_ne!(
            interleaved.hot_render_images()[0].logical_width,
            interleaved.hot_render_images()[1].logical_width
        );
        assert_eq!(
            interleaved.hot_render_images()[0].grouping_key,
            interleaved.hot_render_images()[1].grouping_key
        );
    }

    #[test]
    fn hot_render_metadata_multiplies_fixed_loops_through_helpers() {
        let snapshot = hot_render_snapshot(
            r#"
function paint(sprite: Sprite): void { sprite.draw(1.0, 2.0, 255, 0); }
function main(): void { hero.load_from("assets/hero.png", 16, 16); }
function render(): void {
    for (let i: i32 = 0; i < 4; i += 1) { paint(hero); }
}
"#,
        );
        let hero = &snapshot.hot_render_images()[0];
        assert_eq!(hero.max_renders_per_render, Some(4));
        assert!(hero.grouping_key.is_empty());
    }

    #[test]
    fn hot_render_metadata_preserves_exact_zero_and_one() {
        let zero = hot_render_snapshot(
            r#"
function main(): void { hero.load_from("assets/hero.png", 16, 16); }
function render(): void { return; }
"#,
        );
        assert_eq!(zero.hot_render_images()[0].max_renders_per_render, Some(0));

        let one = hot_render_snapshot(
            r#"
function main(): void { hero.load_from("assets/hero.png", 16, 16); }
function render(): void { hero.draw(1.0, 2.0, 255, 0); }
"#,
        );
        assert_eq!(one.hot_render_images()[0].max_renders_per_render, Some(1));
        assert!(!one.hot_render_images()[0].atlas_eligible);
    }

    #[test]
    fn hot_render_metadata_substitutes_helper_parameters_and_repeated_calls() {
        let snapshot = hot_render_snapshot(
            r#"
function paint(sprite: Sprite): void { sprite.draw(1.0, 2.0, 255, 0); }
function main(): void { hero.load_from("assets/hero.png", 16, 16); }
function render(): void { paint(hero); paint(hero); paint(hero); }
"#,
        );
        assert_eq!(
            snapshot.hot_render_images()[0].max_renders_per_render,
            Some(3)
        );
    }

    #[test]
    fn hot_render_metadata_multiplies_nested_and_zero_or_one_loops() {
        let nested = hot_render_snapshot(
            r#"
function main(): void { hero.load_from("assets/hero.png", 16, 16); }
function render(): void {
    for (let i: i32 = 0; i < 2; i += 1) {
        for (let j: i32 = 0; j <= 2; j += 1) {
            if (true) { hero.draw(1.0, 2.0, 255, 0); }
        }
    }
}
"#,
        );
        assert_eq!(
            nested.hot_render_images()[0].max_renders_per_render,
            Some(6)
        );

        let zero = hot_render_snapshot(
            r#"
function main(): void { hero.load_from("assets/hero.png", 16, 16); }
function render(): void {
    for (let i: i32 = 1; i < 1; i += 1) { hero.draw(1.0, 2.0, 255, 0); }
}
"#,
        );
        assert_eq!(zero.hot_render_images()[0].max_renders_per_render, Some(0));
    }

    #[test]
    fn hot_render_metadata_marks_recursive_global_draw_unknown() {
        let snapshot = hot_render_snapshot(
            r#"
function recursive_paint(depth: i32): void {
    hero.draw(1.0, 2.0, 255, 0);
    recursive_paint(depth);
}
function main(): void { hero.load_from("assets/hero.png", 16, 16); }
function render(): void { recursive_paint(1); }
"#,
        );
        let hero = &snapshot.hot_render_images()[0];
        assert_eq!(hero.max_renders_per_render, None);
        assert!(hero
            .unknown_cause
            .as_deref()
            .is_some_and(|cause| cause.contains("recursive")));
        assert!(snapshot.hot_render_transitions().is_empty());
        let analysis = snapshot.hot_render_transition_analysis();
        assert_eq!(
            analysis.validity,
            crate::backend::hot_render::HotRenderTransitionAnalysisValidity::Incomplete
        );
        assert_eq!(analysis.pair_count, None);
        assert!(analysis
            .unknown_causes
            .iter()
            .any(|cause| cause.contains("recursive")));
    }

    #[test]
    fn hot_render_metadata_uses_constant_loader_geometry_and_sheet_extent() {
        let source = r#"
struct SpriteSheet { handle: i32; columns: i32; rows: i32; cell_width: i32; cell_height: i32; }
global sheet: SpriteSheet;
const PATH: string = "assets/sheet.png";
const COLUMNS: i32 = 4;
const ROWS: i32 = 2;
const CELL: i32 = 32;
function @asset_path(path) load_from(self: SpriteSheet, path: string, columns: i32, rows: i32, cell_width: i32, cell_height: i32): bool { return columns > 0 && rows > 0 && cell_width > 0 && cell_height > 0; }
function @extern("stasis_jit_sprite_draw_frame") draw_frame(self: SpriteSheet, frame: i32, x: f32, y: f32, alpha: i32, rotation: i32): void;
function main(): void { sheet.load_from(PATH, COLUMNS, ROWS, CELL, CELL); }
function render(): void { sheet.draw_frame(0, 1.0, 2.0, 255, 0); }
"#;
        let mut aot = AotProcess::new();
        aot.upsert_file("tests/stasis/compiler/hot_render_sheet.stasis", source);
        aot.compile().expect("compile sheet fixture");
        let sheet = &aot
            .program_snapshot()
            .expect("snapshot")
            .hot_render_images()[0];
        assert_eq!(sheet.logical_path, "assets/sheet.png");
        assert_eq!((sheet.logical_width, sheet.logical_height), (128, 64));
        assert_eq!(sheet.sheet_columns, Some(4));
        assert_eq!(sheet.sheet_rows, Some(2));
        assert_eq!(sheet.cell_width, Some(32));
        assert_eq!(sheet.cell_height, Some(32));
        assert!(sheet.grouping_key.is_empty());
    }

    #[test]
    fn hot_render_metadata_reports_overflowing_sheet_geometry() {
        let source = r#"
struct SpriteSheet { handle: i32; columns: i32; rows: i32; cell_width: i32; cell_height: i32; }
global sheet: SpriteSheet;
function @asset_path(path) load_from(self: SpriteSheet, path: string, columns: i32, rows: i32, cell_width: i32, cell_height: i32): bool { return columns > 0 && rows > 0 && cell_width > 0 && cell_height > 0; }
function @extern("stasis_jit_sprite_draw_frame") draw_frame(self: SpriteSheet, frame: i32, x: f32, y: f32, alpha: i32, rotation: i32): void;
function main(): void { sheet.load_from("assets/sheet.png", 2147483647, 2, 3, 32); }
function render(): void { sheet.draw_frame(0, 1.0, 2.0, 255, 0); }
"#;
        let mut aot = AotProcess::new();
        aot.upsert_file(
            "tests/stasis/compiler/hot_render_sheet_overflow.stasis",
            source,
        );
        aot.compile().expect("compile overflowing sheet fixture");
        let sheet = &aot
            .program_snapshot()
            .expect("snapshot")
            .hot_render_images()[0];
        assert_eq!(sheet.max_renders_per_render, None);
        assert!(sheet
            .unknown_cause
            .as_deref()
            .is_some_and(|cause| cause.contains("overflowing raster dimensions")));
        assert!(!sheet.atlas_eligible);
    }

    #[test]
    fn hot_render_profitability_requires_compatible_aggregate_value() {
        let source = format!(
            r#"
struct Sprite {{ handle: i32; width: i32; height: i32; }}
global a: Sprite;
global b: Sprite;
function @asset_path(path) load_from(self: Sprite, path: string, width: i32, height: i32): bool {{ return width > 0 && height > 0; }}
function @extern("stasis_jit_sprite_draw") draw(self: Sprite, x: f32, y: f32, alpha: i32, rotation: i32): void;
function main(): void {{ a.load_from("a.png", 256, 256); b.load_from("b.png", 256, 256); }}
function render(): void {{ {draws} }}
"#,
            draws = "a.draw(0.0, 0.0, 255, 0); b.draw(0.0, 0.0, 255, 0); ".repeat(5)
        );
        let mut aot = AotProcess::new();
        aot.upsert_file(
            "tests/stasis/compiler/hot_render_profitability.stasis",
            source,
        );
        aot.compile().expect("compile profitable group fixture");
        let images = aot
            .program_snapshot()
            .expect("snapshot")
            .hot_render_images();
        assert_eq!(images.len(), 2);
        assert!(images.iter().all(|image| image.atlas_eligible));
        assert!(images
            .windows(2)
            .all(|pair| pair[0].identity < pair[1].identity));
    }

    #[test]
    fn hot_render_compiler_microbenchmark() {
        use std::time::Instant;

        fn source(draw_count: usize, interleaved: bool) -> String {
            let globals = (0..8)
                .map(|index| format!("global sprite{index}: Sprite;"))
                .collect::<Vec<_>>()
                .join("\n");
            let loads = (0..8)
                .map(|index| format!("sprite{index}.load_from(\"sprite{index}.png\", 512, 512);"))
                .collect::<Vec<_>>()
                .join("\n");
            let order = if interleaved {
                (0..draw_count).flat_map(|_| 0..8).collect::<Vec<_>>()
            } else {
                (0..8)
                    .flat_map(|index| (0..draw_count).map(move |_| index))
                    .collect::<Vec<_>>()
            };
            let draws = order
                .into_iter()
                .map(|index| format!("sprite{index}.draw(0.0, 0.0, 255, 0);"))
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                r#"
struct Sprite {{ handle: i32; width: i32; height: i32; }}
{globals}
function @asset_path(path) load_from(self: Sprite, path: string, width: i32, height: i32): bool {{ return width > 0 && height > 0; }}
function @extern("stasis_jit_sprite_draw") draw(self: Sprite, x: f32, y: f32, alpha: i32, rotation: i32): void;
function main(): void {{ {loads} }}
function render(): void {{ {draws} }}
"#
            )
        }

        fn median_compile_us(source: &str) -> (u128, usize) {
            let mut samples = Vec::new();
            let mut metadata_bytes = 0;
            for _ in 0..7 {
                let start = Instant::now();
                let mut aot = AotProcess::new();
                aot.upsert_file("tests/stasis/compiler/hot_render_benchmark.stasis", source);
                aot.compile().expect("compile benchmark fixture");
                samples.push(start.elapsed().as_micros());
                metadata_bytes = serde_json::to_vec(
                    aot.program_snapshot()
                        .expect("snapshot")
                        .hot_render_images(),
                )
                .expect("serialize metadata")
                .len();
            }
            samples.sort_unstable();
            (samples[samples.len() / 2], metadata_bytes)
        }

        let (standalone_us, standalone_bytes) = median_compile_us(&source(64, false));
        let (atlas_us, atlas_bytes) = median_compile_us(&source(64, true));
        eprintln!(
            "hot-render benchmark: standalone_compile_us={standalone_us} atlas_compile_us={atlas_us} standalone_metadata_bytes={standalone_bytes} atlas_metadata_bytes={atlas_bytes}"
        );
        assert!(standalone_bytes > 0);
        assert!(atlas_bytes >= standalone_bytes);
    }

    #[test]
    fn hot_render_metadata_uses_capacity_and_rejects_dynamic_loop_bounds() {
        let finite = hot_render_snapshot(
            r#"
global values: i32[3];
function main(): void { hero.load_from("assets/hero.png", 16, 16); }
function render(): void {
    foreach (let value in values) { hero.draw(1.0, 2.0, 255, 0); }
}
"#,
        );
        assert_eq!(
            finite.hot_render_images()[0].max_renders_per_render,
            Some(3)
        );

        let unknown = hot_render_snapshot(
            r#"
global limit: i32;
function main(): void { hero.load_from("assets/hero.png", 16, 16); }
function render(): void {
    for (let i: i32 = 0; i < limit; i += 1) { hero.draw(1.0, 2.0, 255, 0); }
}
"#,
        );
        let hero = &unknown.hot_render_images()[0];
        assert_eq!(hero.max_renders_per_render, None);
        assert_eq!(
            hero.unknown_cause.as_deref(),
            Some("unbounded or dynamic for loop")
        );
        assert!(!hero.atlas_eligible);
    }

    #[test]
    fn jit_and_aot_publish_matching_immutable_semantic_snapshots() {
        let mut jit = JitProcess::new();
        jit.upsert_file("main.stasis", SOURCE);
        jit.compile().expect("compile JIT fixture");
        let jit_snapshot = jit.program_snapshot().expect("JIT snapshot");

        let mut aot = AotProcess::new();
        aot.upsert_file("main.stasis", SOURCE);
        aot.compile().expect("compile AOT fixture");
        let aot_snapshot = aot.program_snapshot().expect("AOT snapshot");

        assert_eq!(jit_snapshot.layout_digest(), aot_snapshot.layout_digest());
        assert_eq!(jit_snapshot.functions(), aot_snapshot.functions());
        assert_eq!(
            jit_snapshot.hot_render_images(),
            aot_snapshot.hot_render_images()
        );
        assert_eq!(
            jit_snapshot.global_type_ids(),
            aot_snapshot.global_type_ids()
        );
        let main_id = jit_snapshot.functions()[0].id;
        assert!(jit_snapshot.artifact_mappings().contains_key(&main_id));
        assert!(aot_snapshot.artifact_mappings().contains_key(&main_id));
    }

    #[test]
    fn typed_pool_snapshot_uses_shared_descriptor_layout_identity() {
        let source = "global actors: pool<i32, 2>;\nfunction main(): i32 { return 0; }\n";
        let snapshot_digest = canonical_layout_digest_for_files(vec![(
            "main.stasis".to_string(),
            source.to_string(),
        )])
        .expect("typed pool program snapshot digest");
        let state_digest = canonical_state_layout_digest_for_files(vec![(
            "main.stasis".to_string(),
            source.to_string(),
        )])
        .expect("typed pool state digest");
        assert_eq!(
            snapshot_digest, state_digest,
            "ProgramSnapshot and the canonical state helper must consume the same descriptor layout"
        );

        let no_payload_digest = canonical_state_layout_digest_for_files(vec![(
            "main.stasis".to_string(),
            "global actors: pool<i32, 0>;\nfunction main(): i32 { return 0; }\n".to_string(),
        )])
        .expect("zero-capacity typed pool state digest");
        assert_ne!(state_digest, no_payload_digest);
    }

    #[test]
    fn typed_pool_snapshot_publishes_collection_inventory() {
        for capacity in [2_u32, 0_u32] {
            let mut aot = AotProcess::new();
            aot.upsert_file(
                "typed_pool_inventory.stasis",
                format!(
                    "global actors: pool<i32, {capacity}>;\nfunction main(): i32 {{ return 0; }}\n"
                ),
            );
            aot.compile().expect("compile typed pool inventory fixture");

            let snapshot = aot.program_snapshot().expect("typed pool snapshot");
            let descriptor = snapshot
                .typed_collection_descriptors()
                .get("actors")
                .expect("typed pool descriptor");
            let collection = snapshot
                .collections()
                .iter()
                .find(|collection| collection.path == "actors")
                .expect("typed pool collection inventory entry");
            let state_collection = snapshot
                .state_layout()
                .collections
                .iter()
                .find(|collection| collection.path == "actors")
                .expect("typed pool state collection layout");

            assert_eq!(collection.capacity, capacity as i32);
            assert_eq!(collection.element_type_id, descriptor.element_type);
            assert_eq!(
                collection.field_type_ids.get("values").copied(),
                descriptor.element_type
            );
            assert!(!collection.field_type_ids.contains_key("count"));
            assert_eq!(collection.element_shape, state_collection.element_shape);
            assert_eq!(
                collection.fully_migratable,
                state_collection.fully_migratable
            );
            assert!(!collection.fully_migratable);
        }
    }

    #[test]
    fn body_only_change_preserves_layout_digest() {
        let mut jit = JitProcess::new();
        jit.upsert_file("main.stasis", SOURCE);
        jit.compile().expect("compile fixture");
        let original = jit.program_snapshot().expect("snapshot").layout_digest();
        jit.upsert_file(
            "main.stasis",
            "global score: i32;\nfunction main(): i32 { return score + 0; }\n",
        );
        jit.compile().expect("compile body-only change");
        assert_eq!(
            original,
            jit.program_snapshot().expect("snapshot").layout_digest()
        );
    }

    #[test]
    fn non_state_struct_change_only_changes_compiler_layout_digest() {
        fn source(extra_field: bool) -> String {
            let fields = if extra_field {
                "value: i32; extra: f32;"
            } else {
                "value: i32;"
            };
            format!(
                "struct LocalOnly {{ {fields} }}\nglobal score: i32;\nfunction main(): i32 {{ return score; }}\n"
            )
        }

        let mut jit = JitProcess::new();
        jit.upsert_file("main.stasis", source(false));
        jit.compile().expect("compile original local layout");
        let original_state = jit.program_snapshot().expect("snapshot").layout_digest();
        let original_compiler = jit
            .program_snapshot()
            .expect("snapshot")
            .compiler_layout_digest();

        jit.upsert_file("main.stasis", source(true));
        jit.compile().expect("compile changed local layout");
        let changed = jit.program_snapshot().expect("snapshot");
        assert_eq!(original_state, changed.layout_digest());
        assert_ne!(original_compiler, changed.compiler_layout_digest());
    }

    #[test]
    fn warm_jit_narrow_edit_matches_fresh_aot_semantic_functions() {
        let original = "function helper(): i32 { return 1; }\nfunction main(): i32 { return helper(); }\nfunction unused(): i32 { return 7; }\n";
        let edited = "function helper(): i32 { return 2; }\nfunction main(): i32 { return helper(); }\nfunction unused(): i32 { return 7; }\n";
        let mut jit = JitProcess::new();
        jit.upsert_file("main.stasis", original);
        jit.compile().expect("warm JIT baseline");
        jit.upsert_file("main.stasis", edited);
        jit.compile().expect("warm JIT narrow edit");

        let mut aot = AotProcess::new();
        aot.upsert_file("main.stasis", edited);
        aot.compile().expect("fresh AOT compile");
        let jit_snapshot = jit.program_snapshot().expect("JIT snapshot");
        let aot_snapshot = aot.program_snapshot().expect("AOT snapshot");
        assert_eq!(jit_snapshot.functions(), aot_snapshot.functions());
        assert_eq!(jit_snapshot.layout_digest(), aot_snapshot.layout_digest());
    }

    #[test]
    fn required_roots_refresh_jit_and_aot_snapshots_without_source_edits() {
        let source = "function main(): i32 { return 1; }\nfunction extra(): i32 { return 2; }\n";
        let roots = vec!["extra".to_string()];
        let mut jit = JitProcess::new();
        let mut aot = AotProcess::new();
        jit.upsert_file("main.stasis", source);
        aot.upsert_file("main.stasis", source);
        jit.compile().expect("baseline JIT");
        aot.compile().expect("baseline AOT");
        let baseline_jit_revision = jit
            .program_snapshot()
            .expect("JIT snapshot")
            .source_revision();
        let baseline_aot_revision = aot
            .program_snapshot()
            .expect("AOT snapshot")
            .source_revision();
        jit.set_required_emit_roots(&roots);
        aot.set_required_emit_roots(&roots);
        jit.compile().expect("rooted JIT");
        aot.compile().expect("rooted AOT");
        for snapshot in [
            jit.program_snapshot().expect("JIT snapshot"),
            aot.program_snapshot().expect("AOT snapshot"),
        ] {
            let extra_id = snapshot
                .functions()
                .iter()
                .find(|function| function.name == "extra")
                .expect("extra function")
                .id;
            assert!(snapshot
                .functions()
                .iter()
                .any(|function| function.name == "extra"));
            assert!(snapshot.reachable_function_ids().contains(&extra_id));
            assert!(snapshot.artifact_mappings().contains_key(&extra_id));
        }
        assert_ne!(
            jit.program_snapshot()
                .expect("JIT snapshot")
                .source_revision(),
            baseline_jit_revision
        );
        assert_ne!(
            aot.program_snapshot()
                .expect("AOT snapshot")
                .source_revision(),
            baseline_aot_revision
        );
        jit.set_required_emit_roots(&[]);
        aot.set_required_emit_roots(&[]);
        jit.compile().expect("unrooted JIT");
        aot.compile().expect("unrooted AOT");
        for snapshot in [
            jit.program_snapshot().expect("JIT snapshot"),
            aot.program_snapshot().expect("AOT snapshot"),
        ] {
            let extra_id = snapshot
                .functions()
                .iter()
                .find(|function| function.name == "extra")
                .expect("extra function")
                .id;
            assert!(!snapshot.artifact_mappings().contains_key(&extra_id));
        }
    }

    #[test]
    fn required_root_revision_is_order_independent_and_boundary_safe() {
        let files = 42;
        assert_eq!(
            semantic_revision_with_required_roots(files, &["b".into(), "a".into(), "a".into()]),
            semantic_revision_with_required_roots(files, &["a".into(), "b".into()])
        );
        assert_ne!(
            semantic_revision_with_required_roots(files, &["ab".into()]),
            semantic_revision_with_required_roots(files, &["a".into(), "b".into()])
        );
    }

    #[test]
    fn comments_whitespace_and_signatures_have_deterministic_snapshot_identity() {
        let mut jit = JitProcess::new();
        jit.upsert_file("main.stasis", SOURCE);
        jit.compile().expect("compile fixture");
        let original = jit.program_snapshot().expect("snapshot").clone();

        jit.upsert_file(
            "main.stasis",
            "\n// formatting only\nglobal score: i32;\nfunction main(): i32 { return score; }\n",
        );
        jit.compile().expect("compile formatting-only change");
        let formatted = jit.program_snapshot().expect("snapshot");
        assert_eq!(original.layout_digest(), formatted.layout_digest());
        assert_eq!(
            original.functions()[0].signature_hash,
            formatted.functions()[0].signature_hash
        );

        jit.upsert_file(
            "main.stasis",
            "global score: i32;\nfunction main(value: i32): i32 { return value + score; }\n",
        );
        jit.compile().expect("compile signature change");
        assert_ne!(
            original.functions()[0].signature_hash,
            jit.program_snapshot().expect("snapshot").functions()[0].signature_hash
        );
    }

    #[test]
    fn state_layout_change_updates_digest_without_artifact_identity() {
        let mut jit = JitProcess::new();
        jit.upsert_file("main.stasis", SOURCE);
        jit.compile().expect("compile fixture");
        let original = jit.program_snapshot().expect("snapshot").layout_digest();
        jit.upsert_file(
            "main.stasis",
            "global score: i32; global lives: i32; function main(): i32 { return score; }\n",
        );
        jit.compile().expect("compile layout change");
        assert_ne!(
            original,
            jit.program_snapshot().expect("snapshot").layout_digest()
        );
    }

    #[test]
    fn multi_file_jit_and_aot_snapshots_match_semantic_metadata() {
        let main = "import \"helper.stasis\"; global score: i32; global values: i32[2]; function main(): i32 { return helper() + score; }";
        let helper = "function helper(): i32 { return values[0]; }";
        let mut jit = JitProcess::new();
        jit.upsert_file("main.stasis", main);
        jit.upsert_file("helper.stasis", helper);
        jit.compile().expect("compile multi-file JIT");
        let mut aot = AotProcess::new();
        aot.upsert_file("main.stasis", main);
        aot.upsert_file("helper.stasis", helper);
        aot.compile().expect("compile multi-file AOT");
        let jit = jit.program_snapshot().expect("JIT snapshot");
        let aot = aot.program_snapshot().expect("AOT snapshot");
        assert_eq!(
            jit.files()
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>(),
            aot.files()
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
        assert_eq!(jit.functions(), aot.functions());
        assert_eq!(jit.reachable_function_ids(), aot.reachable_function_ids());
        assert_eq!(jit.state_layout(), aot.state_layout());
        assert_eq!(jit.layout_digest(), aot.layout_digest());
        assert_eq!(jit.global_type_ids(), aot.global_type_ids());
        assert_eq!(jit.collections(), aot.collections());
        assert_eq!(jit.struct_field_type_ids(), aot.struct_field_type_ids());
        assert_eq!(jit.string_literals(), aot.string_literals());
        assert_eq!(
            jit.replay_source_sha256(),
            aot.replay_source_sha256(),
            "portable replay source identity must be backend-independent"
        );
    }

    #[test]
    fn multi_file_jit_and_wasm_snapshots_share_compiler_layout_identity() {
        let main = r#"
import "model.stasis";
import "helpers.stasis";
global score: i32;
global state: model.State;
global values: i32[4];
function main(): i32 { return helpers.read(score) + values[0]; }
function tick(): i32 { score += 1; return 0; }
function render(): i32 { return 0; }
"#;
        let model = "struct State { value: i32; active: bool; }\n";
        let helpers = r#"
import "model.stasis";
function read(value: i32): i32 { return value; }
"#;
        let roots = ["main".to_string(), "tick".to_string(), "render".to_string()];
        let mut jit = JitProcess::new();
        let mut wasm = crate::backend::wasm::WasmProcess::new();
        for (path, text) in [
            ("main.stasis", main),
            ("model.stasis", model),
            ("helpers.stasis", helpers),
        ] {
            jit.upsert_file(path, text);
            wasm.upsert_file(path, text);
        }
        jit.set_required_emit_roots(&roots);
        wasm.set_required_emit_roots(&roots);
        jit.compile()
            .expect("compile multi-file JIT replay fixture");
        wasm.compile()
            .expect("compile multi-file Web replay fixture");

        let jit = jit.program_snapshot().expect("JIT snapshot");
        let wasm = wasm.program_snapshot().expect("Web snapshot");
        assert_eq!(jit.replay_source_sha256(), wasm.replay_source_sha256());
        assert_eq!(
            jit.compiler_layout_digest(),
            wasm.compiler_layout_digest(),
            "portable compiler layout identity must not depend on the backend",
        );
    }

    #[test]
    fn canonical_imported_host_and_graphics_types_are_excluded_from_replay_snapshot() {
        let mut jit = JitProcess::new();
        jit.set_project_root(workspace_project_root())
            .expect("set project root");
        jit.upsert_file(
            "main.stasis",
            r#"
import "src/stdlib/graphics.stasis";
import "src/stdlib/host_frame.stasis";
global observed: host_frame.HostFrame;
global writer: graphics.SpriteRunWriter;
global score: i32;
function main(): i32 { return score; }
function tick(): i32 { score += 1; return 0; }
function render(): i32 { return 0; }
"#,
        );
        jit.compile().expect("compile canonical host frame fixture");
        let snapshot = jit.program_snapshot().expect("canonical host snapshot");
        let observed_type = snapshot.analysis.global_path_types["observed"];
        let writer_type = snapshot.analysis.global_path_types["writer"];
        assert_eq!(
            snapshot.types().type_info(observed_type).unwrap().name,
            "host_frame.HostFrame",
            "this fixture exercises the ungenerated canonical import spelling"
        );
        assert_eq!(
            snapshot.types().type_info(writer_type).unwrap().name,
            "graphics.SpriteRunWriter",
            "this fixture exercises the ungenerated graphics import spelling"
        );
        let replay_state = snapshot.replay_compatibility().state_snapshot;
        assert_eq!(replay_state.required_bytes, 4);
        assert_eq!(
            replay_state
                .entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            vec!["score"],
            "only canonical game state should enter the portable snapshot"
        );
    }

    #[test]
    fn same_named_user_type_remains_portable_and_native_tick_restore_preserves_host_observation() {
        let mut jit = JitProcess::new();
        jit.set_project_root(workspace_project_root())
            .expect("set project root");
        jit.upsert_file(
            "main.stasis",
            r#"
import "src/stdlib/graphics.stasis";
import "src/stdlib/host_frame.stasis";
import "src/stdlib/rig2d.stasis";
struct HostFrame { keep: i32; }
struct GameState {
    observed: host_frame.HostFrame;
    user_frame: HostFrame;
    writer: graphics.SpriteRunWriter;
    score: i32;
}
global state: GameState;
function main(): i32 {
    state.observed.tick_index = 100;
    state.user_frame.keep = 7;
    state.score = 41;
    return 0;
}
function tick(): i32 {
    state.observed.tick_index = 200;
    state.user_frame.keep = 8;
    state.score = 42;
    return 0;
}
function render(): i32 {
    return state.observed.tick_index * 1000 + state.user_frame.keep * 100 + state.score;
}
"#,
        );
        jit.compile()
            .expect("compile canonical and user HostFrame fixture");
        let snapshot = jit.program_snapshot().expect("generic HostFrame snapshot");
        let observed_type = snapshot.analysis.global_path_types["state.observed"];
        let user_frame_type = snapshot.analysis.global_path_types["state.user_frame"];
        let observed_type_name = &snapshot.types().type_info(observed_type).unwrap().name;
        let user_frame_type_name = &snapshot.types().type_info(user_frame_type).unwrap().name;
        assert!(observed_type_name.starts_with("__module_type_"));
        assert!(user_frame_type_name.starts_with("__module_type_"));
        assert_ne!(observed_type_name, user_frame_type_name);
        let replay_state = snapshot.replay_compatibility().state_snapshot;
        assert_eq!(replay_state.required_bytes, 8);
        assert!(replay_state
            .entries
            .iter()
            .any(|entry| entry.path == "state.user_frame.keep"));
        assert!(replay_state
            .entries
            .iter()
            .any(|entry| entry.path == "state.score"));
        assert!(!replay_state.entries.iter().any(|entry| {
            entry.path.starts_with("state.observed") || entry.path.starts_with("state.writer")
        }));

        #[cfg(windows)]
        {
            use crate::backend::jit::JitScalarValue;

            jit.execute_i32_noarg_by_name("main")
                .expect("execute initial state setup");
            assert_eq!(
                jit.execute_i32_noarg_by_name("render")
                    .expect("render initial state"),
                100_741
            );
            let portable_snapshot = replay_state
                .entries
                .iter()
                .map(|entry| {
                    (
                        entry.path.clone(),
                        jit.read_global_scalar(&entry.path)
                            .expect("read portable scalar"),
                    )
                })
                .collect::<Vec<(String, JitScalarValue)>>();

            jit.execute_i32_noarg_by_name("tick")
                .expect("execute next simulation tick");
            assert_eq!(
                jit.execute_i32_noarg_by_name("render")
                    .expect("render next simulation tick"),
                200_842
            );
            jit.restore_global_scalars(&portable_snapshot)
                .expect("restore portable state");
            assert_eq!(
                jit.execute_i32_noarg_by_name("render")
                    .expect("render after restore"),
                200_741,
                "restore the game fields while preserving the current HostFrame observation"
            );
        }
    }
    #[test]
    fn replay_snapshot_distinguishes_primitive_collections_from_scalars() {
        let mut jit = JitProcess::new();
        jit.upsert_file(
            "main.stasis",
            "global score: i32; global values: i32[2]; function main(): i32 { return score + values[0]; }",
        );
        jit.compile().expect("compile replay descriptor fixture");
        let replay = jit
            .program_snapshot()
            .expect("snapshot")
            .replay_compatibility();
        let score = replay
            .state_snapshot
            .entries
            .iter()
            .find(|entry| entry.path == "score")
            .expect("score descriptor");
        assert_eq!(score.kind, "scalar");
        assert_eq!(score.field, "");
        assert_eq!(score.element_count, 1);
        let values = replay
            .state_snapshot
            .entries
            .iter()
            .find(|entry| entry.path == "values")
            .expect("values descriptor");
        assert_eq!(values.kind, "collection");
        assert_eq!(values.field, "");
        assert_eq!(values.element_count, 2);
    }

    #[test]
    fn artifact_mappings_do_not_change_semantic_identity_and_aot_paths_are_materialized() {
        let mut aot = AotProcess::new();
        aot.upsert_file("main.stasis", SOURCE);
        aot.compile().expect("compile AOT");
        let before = aot.program_snapshot().expect("snapshot").clone();
        let output =
            std::env::temp_dir().join(format!("stasis-snapshot-artifacts-{}", std::process::id()));
        let objects = aot.write_object_files(&output).expect("write objects");
        let after = aot.program_snapshot().expect("snapshot");
        assert_eq!(before.layout_digest(), after.layout_digest());
        assert_eq!(before.functions(), after.functions());
        for mapping in after.artifact_mappings().values() {
            assert!(after
                .functions()
                .iter()
                .any(|function| function.id == mapping.function_id));
            let path = mapping.target_path.as_ref().expect("materialized AOT path");
            assert!(std::path::Path::new(path).is_file());
        }
        assert_eq!(objects.len(), after.artifact_mappings().len());
        let _ = fs::remove_dir_all(output);
    }

    #[test]
    fn artifact_mapping_rejects_symbol_id_mismatch_without_partial_publication() {
        let mut jit = JitProcess::new();
        jit.upsert_file("main.stasis", SOURCE);
        jit.compile().expect("compile JIT fixture");
        let mut snapshot = jit.program_snapshot().expect("snapshot").clone();
        let accepted = snapshot.artifact_mappings().clone();
        let mut mismatched = accepted.values().next().expect("main mapping").clone();
        mismatched.symbol_id = SymbolId::function(
            &crate::identity::CanonicalSourcePath::project_relative("other.stasis")
                .expect("canonical fixture path"),
            "main",
            "()",
        );

        let error = snapshot
            .set_artifact_mappings([mismatched])
            .expect_err("mismatched identity must fail");

        assert!(error.contains("artifact identity invariant failed"));
        assert_eq!(snapshot.artifact_mappings(), &accepted);
    }

    #[test]
    fn literals_are_stable_on_warm_aot_compile_and_match_unreachable_jit_source() {
        let source = "function main(): i32 { print_string(\"live\"); return 0; } function unused(): i32 { print_string(\"unreachable\"); return 0; }";
        let mut jit = JitProcess::new();
        jit.upsert_file("main.stasis", source);
        jit.compile().expect("compile JIT");
        let mut aot = AotProcess::new();
        aot.upsert_file("main.stasis", source);
        aot.compile().expect("compile AOT");
        let first = aot
            .program_snapshot()
            .expect("snapshot")
            .literal_table()
            .clone();
        aot.compile().expect("warm AOT compile");
        assert_eq!(
            first,
            *aot.program_snapshot().expect("snapshot").literal_table()
        );
        assert_eq!(
            jit.program_snapshot().expect("snapshot").literal_table(),
            aot.program_snapshot().expect("snapshot").literal_table()
        );
        assert!(first.values().any(|value| value == "unreachable"));
    }
}
