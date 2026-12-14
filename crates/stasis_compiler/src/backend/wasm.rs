//! Browser WebAssembly emission for the scalar Stasis lane.
//!
//! This intentionally consumes the same parsed HIR as JIT/AOT. Unsupported
//! storage or expression shapes fail at package time instead of receiving a
//! target-specific substitute implementation.

use crate::backend::compile_analysis::{
    are_call_argument_and_param_compatible, array_comparison_error, build_compile_analysis_cache,
    compute_files_fingerprint, enum_member_ranges, fixed_array_lane_type_and_len, is_enum_type,
    is_i32_numeric_type, is_nested_fixed_array_collection_path, is_nested_struct_path,
    resolve_extern_call_signatures_with, ConstantValue,
};
use crate::backend::hash::hash_string_literal;
use crate::backend::program_snapshot::{ProgramSnapshot, ProjectConfiguration};
use crate::backend::reachability::matches_root;
use crate::backend::state_blocks::LeafDefault;
use crate::backend::state_data::{apply_state_data, StateDataBinding};
use crate::backend::state_initialization::{ScalarStorageKind, TypedScalarDefault};
use crate::backend::state_layout::{
    build_state_layout, collection_field_element_count, is_replay_host_or_presentation_path,
    StateCollectionLayout, StateScalarLayout,
};
use crate::backend::ReachabilityPolicy;
use crate::compiler::{
    CompileError, CompileReport, CompileResult, Compiler, FunctionId, FunctionMeta,
};
use crate::frontend::types::{
    TypeCategory, TypeId, TypeTable, TYPE_ID_BOOL, TYPE_ID_F32, TYPE_ID_F64, TYPE_ID_I32,
    TYPE_ID_I64, TYPE_ID_U16, TYPE_ID_U32, TYPE_ID_U8, TYPE_ID_VOID,
};
use crate::ir::hir::FunctionHIR;
use crate::ir::hir::{
    asset_path_call, AssignOp, AssignTarget, ComparisonOp, ExprBinaryOp, ExprUnaryOp,
    ExternCallIdentity, ResolvedCallTarget, ResolvedConstantValue, SimpleCondition, SimpleExpr,
    SimpleStmt,
};
use crate::ir::inline::{
    hir_weight, InlineBodies, InlineBody, INLINE_AUTO_BODY_WEIGHT, INLINE_AUTO_DEPTH,
    INLINE_AUTO_FUNCTION_BUDGET,
};
use crate::ir::ranges::{struct_field_capacity, RangeFacts};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

mod binary;
mod bytes;
mod fixed_copy;

use bytes::{append_target_features_section, encode_byte_op, ByteOp};

use binary::{append_name_section, section, sleb, sleb64, string, uleb, F32, F64, I32, I64};

/// Globals the web host reads every frame. A Wasm-global one is exported under
/// its path in every build; one in linear memory is read at its layout offset.
pub const WEB_HOST_GLOBALS: [&str; 4] = [
    "host_req_seq",
    "host_req_flags",
    "host_req_window_w_px",
    "host_req_window_h_px",
];

pub const COLLECTION_VIEW_ABI_VERSION: i32 = 3;
pub const STRING_LITERAL_TABLE_VERSION: i32 = 1;

/// Physical location of one statically emitted UTF-8 literal in Wasm memory.
///
/// The Web host uses this compact map to decode literals from the module's
/// memory instead of copying their payloads into the generated JavaScript
/// package.  Handles remain the compiler's stable hash values.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct WasmStringLiteralMetadata {
    pub offset: u32,
    pub byte_length: u32,
}

#[derive(Debug, Clone, Default)]
pub struct WasmProcess {
    compiler: Compiler,
    reachability_policy: ReachabilityPolicy,
    required_roots: Vec<String>,
    module: Vec<u8>,
    string_literals: BTreeMap<i32, String>,
    string_literal_metadata: BTreeMap<i32, WasmStringLiteralMetadata>,
    memory_layout: BTreeMap<String, WasmMemoryLayout>,
    debug_symbols: bool,
    global_types: BTreeMap<String, TypeId>,
    imported_symbols: BTreeSet<String>,
    copies_bytes: bool,
    program_snapshot: Option<ProgramSnapshot>,
    project_configuration: Option<ProjectConfiguration>,
    state_data: Vec<StateDataBinding>,
    replay_state_snapshot_supported: bool,
    /// Leave the replay snapshot exports out of the module. They are on by
    /// default because live edit, record/replay and tests use them.
    omit_replay_state_snapshot: bool,
}

impl WasmProcess {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_project_root(&mut self, root: impl Into<String>) -> Result<(), String> {
        self.compiler.set_project_root(root)
    }

    pub fn set_required_emit_roots(&mut self, roots: &[String]) {
        self.required_roots = roots.to_vec();
        self.compiler.set_analysis_required_roots(roots);
    }

    pub fn set_reachability_policy(&mut self, policy: ReachabilityPolicy) {
        self.reachability_policy = policy;
    }

    pub fn set_debug_symbols(&mut self, enabled: bool) {
        self.debug_symbols = enabled;
    }

    /// Whether to emit the `stasis_replay_state_snapshot_*` exports. Exports
    /// stay in the module after wasm-opt, so packages that never snapshot
    /// state can turn them off.
    pub fn set_replay_state_snapshot(&mut self, enabled: bool) {
        self.omit_replay_state_snapshot = !enabled;
    }

    pub fn upsert_file(&mut self, path: impl Into<String>, content: impl Into<String>) {
        self.compiler.upsert_file(path, content);
    }

    pub fn set_project_configuration(&mut self, configuration: ProjectConfiguration) {
        self.compiler
            .set_project_settings_api_enabled(configuration.generated_api_enabled);
        self.project_configuration = Some(configuration);
        self.program_snapshot = None;
    }

    /// Values from the project's data files, which the program starts with.
    pub fn set_state_data(&mut self, state_data: Vec<StateDataBinding>) {
        self.state_data = state_data;
        self.program_snapshot = None;
    }

    pub fn host_exports(&self) -> crate::host_exports::HostExports {
        crate::host_exports::HostExports::from_compiler(&self.compiler)
    }

    pub fn module_bytes(&self) -> &[u8] {
        &self.module
    }

    pub fn string_literals(&self) -> &BTreeMap<i32, String> {
        &self.string_literals
    }

    pub fn string_literal_metadata(&self) -> &BTreeMap<i32, WasmStringLiteralMetadata> {
        &self.string_literal_metadata
    }

    pub fn memory_layout(&self) -> &BTreeMap<String, WasmMemoryLayout> {
        &self.memory_layout
    }

    pub fn global_types(&self) -> &BTreeMap<String, TypeId> {
        &self.global_types
    }

    pub fn imported_symbols(&self) -> &BTreeSet<String> {
        &self.imported_symbols
    }

    /// Whether the module copies bytes between views. The copy is generated in
    /// the module, so it does not appear among the imported symbols, but hosts
    /// that keep layout metadata for byte copies still need to know.
    pub fn copies_bytes(&self) -> bool {
        self.copies_bytes
    }

    pub fn program_snapshot(&self) -> Option<&ProgramSnapshot> {
        self.program_snapshot.as_ref()
    }

    pub fn replay_state_snapshot_supported(&self) -> bool {
        self.replay_state_snapshot_supported
    }

    pub fn last_source_diagnostic(&self) -> Option<&crate::SourceDiagnostic> {
        self.compiler.last_source_diagnostic()
    }

    pub fn compile(&mut self) -> CompileResult<CompileReport> {
        let index = self.compiler.check()?;
        let mut types = self.compiler.types().clone();
        let source_revision = crate::backend::program_snapshot::semantic_revision_with_policy(
            compute_files_fingerprint(self.compiler.files()),
            &self.required_roots,
            self.reachability_policy,
        );
        let mut analysis = build_compile_analysis_cache(
            self.compiler.files(),
            self.compiler.module_graph(),
            self.compiler.functions(),
            &mut types,
            source_revision,
            |signatures| {
                resolve_extern_call_signatures_with(signatures, |_signature, _candidate| Some(0))
            },
        )
        .map_err(CompileError::Backend)?;
        apply_state_data(&mut analysis, &types, &self.state_data).map_err(CompileError::Backend)?;
        *self.compiler.types_mut() = types.clone();

        let reachable = crate::backend::reachability::compute_reachable_function_ids_with_policy(
            self.compiler.functions(),
            &self.required_roots,
            self.reachability_policy,
        );
        let function_ids = self
            .compiler
            .functions()
            .iter()
            .filter(|function| reachable.contains(&function.id))
            .map(|function| function.id)
            .collect::<Vec<_>>();
        let mut lowered = Vec::new();
        let emit = self
            .compiler
            .emit_pass_for_ids_with(&function_ids, &mut |meta, hir, _| {
                lowered.push((meta.clone(), hir.clone()));
                Ok(())
            })?;

        for root in &self.required_roots {
            if root == "on_code_swap" {
                continue;
            }
            if !lowered.iter().any(|(function, _)| &function.name == root) {
                return Err(CompileError::Backend(format!(
                    "web package requires entry function '{root}'"
                )));
            }
        }

        self.string_literals = collect_string_literals(&lowered, &analysis.constant_values)
            .map_err(CompileError::Backend)?;
        let MemoryLayout {
            bindings: memory_bindings,
            ..
        } = build_memory_bindings(&analysis, &types).map_err(CompileError::Backend)?;
        self.memory_layout = memory_bindings
            .into_iter()
            .map(|(path, binding)| {
                let byte_backed =
                    is_byte_backed_memory_path(&path, binding.type_id, &analysis, &types);
                (
                    path,
                    WasmMemoryLayout {
                        offset: binding.offset,
                        type_id: binding.type_id,
                        length: binding.len,
                        stride: binding.stride,
                        byte_backed,
                    },
                )
            })
            .collect();
        self.global_types = analysis.global_path_types.clone();
        (
            self.module,
            self.imported_symbols,
            self.replay_state_snapshot_supported,
            self.string_literal_metadata,
            self.copies_bytes,
        ) = encode_module(
            &lowered,
            &analysis,
            &types,
            &self.string_literals,
            self.debug_symbols,
            self.reachability_policy,
            !self.omit_replay_state_snapshot,
        )
        .map_err(CompileError::Backend)?;
        let function_hirs = self
            .compiler
            .analysis_hirs_with_policy(&self.required_roots, self.reachability_policy)?;
        let source_function_hirs = self
            .compiler
            .source_hirs_with_policy(&self.required_roots, self.reachability_policy)?;
        self.program_snapshot = Some(
            ProgramSnapshot::build(
                self.reachability_policy,
                source_revision,
                self.compiler.files(),
                self.compiler.module_graph(),
                self.compiler.functions(),
                &types,
                self.compiler.data_flow_summaries_shared(),
                &self.required_roots,
                &function_hirs,
                &source_function_hirs,
                analysis,
                self.project_configuration.clone(),
            )
            .map_err(CompileError::Backend)?,
        );
        Ok(CompileReport { index, emit })
    }
}

#[derive(Clone)]
struct Signature {
    params: Vec<TypeId>,
    result: TypeId,
    extern_identity: Option<ExternCallIdentity>,
    /// A host import: arrays cross as their address alone.
    import: bool,
}

type WasmImport = (String, String, Signature);

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct WasmSignature {
    params: Vec<u8>,
    results: Vec<u8>,
}

fn lower_wasm_signature(
    signature: &Signature,
    types: &TypeTable,
    named_structs: &crate::backend::compile_analysis::NamedStructFieldTypeMap,
) -> Result<WasmSignature, String> {
    let mut params = Vec::with_capacity(physical_param_count(
        &signature.params,
        types,
        named_structs,
    ));
    for type_id in &signature.params {
        if let Some(fields) = signature
            .import
            .then(|| {
                crate::backend::compile_analysis::host_struct_param_fields(*type_id, named_structs)
            })
            .flatten()
        {
            // One memory offset per field (`docs/host_extern_arrays.md`).
            params.extend(fields.map(|_| I32));
        } else if is_wasm_struct_view_type(*type_id, types, named_structs) {
            params.extend([I32, I32, I32]);
        } else if is_wasm_array_type(*type_id, types, named_structs) {
            params.extend([I32; ARRAY_WORDS as usize]);
        } else {
            params.push(wasm_value_type(*type_id)?);
        }
    }
    let results = if signature.result == TYPE_ID_VOID {
        Vec::new()
    } else if is_wasm_struct_view_type(signature.result, types, named_structs) {
        return Err("web named-struct array and struct-view returns are unsupported".to_string());
    } else if !signature.import && is_wasm_array_type(signature.result, types, named_structs) {
        vec![I32; ARRAY_WORDS as usize]
    } else {
        vec![wasm_value_type(signature.result)?]
    };
    Ok(WasmSignature { params, results })
}

fn intern_wasm_signature(
    signature: WasmSignature,
    indices: &mut BTreeMap<WasmSignature, u32>,
    signatures: &mut Vec<WasmSignature>,
) -> u32 {
    if let Some(index) = indices.get(&signature) {
        return *index;
    }
    let index = signatures.len() as u32;
    indices.insert(signature.clone(), index);
    signatures.push(signature);
    index
}

fn is_i32_lane(type_id: TypeId) -> bool {
    matches!(
        type_id,
        TYPE_ID_I32 | TYPE_ID_BOOL | TYPE_ID_U8 | TYPE_ID_U16 | TYPE_ID_U32
    )
}

/// The source spelling of a type, for diagnostics.
fn web_type_name(types: &TypeTable, type_id: TypeId) -> String {
    types
        .type_info(type_id)
        .map_or_else(|| type_id.to_string(), |info| info.name.clone())
}

fn is_unsigned_i32_lane(type_id: TypeId) -> bool {
    matches!(type_id, TYPE_ID_U8 | TYPE_ID_U16 | TYPE_ID_U32)
}

fn is_web_index_type(type_id: TypeId, context: &EncodeContext<'_>) -> bool {
    wasm_value_type(type_id).is_ok_and(|value_type| value_type == I32)
        && !is_struct_view_type(type_id, context.named_structs)
        && context.types.indexed_element_type_id(type_id).is_none()
}

const HOST_PRINT_IMPORTS: [&str; 4] = ["print_i32", "print_int", "print_char", "print_string"];

fn wasm_value_type(type_id: TypeId) -> Result<u8, String> {
    if is_i32_lane(type_id) {
        Ok(I32)
    } else if type_id == TYPE_ID_I64 {
        Ok(I64)
    } else if type_id == TYPE_ID_F32 {
        Ok(F32)
    } else if type_id == TYPE_ID_F64 {
        Ok(F64)
    } else if type_id != TYPE_ID_VOID {
        // String/view handles and opaque host handles cross the web ABI as i32.
        Ok(I32)
    } else {
        Err("void is not a WebAssembly value".to_string())
    }
}

fn validate_signature(name: &str, signature: &Signature) -> Result<(), String> {
    for type_id in &signature.params {
        wasm_value_type(*type_id)
            .map_err(|_| format!("web backend does not support parameter type for '{name}'"))?;
    }
    if signature.result != TYPE_ID_VOID {
        wasm_value_type(signature.result)
            .map_err(|_| format!("web backend does not support return type for '{name}'"))?;
    }
    Ok(())
}

fn is_struct_view_type(
    type_id: TypeId,
    named_structs: &crate::backend::compile_analysis::NamedStructFieldTypeMap,
) -> bool {
    named_structs.contains_key(&type_id)
}

fn named_struct_array_element_type(
    type_id: TypeId,
    types: &TypeTable,
    named_structs: &crate::backend::compile_analysis::NamedStructFieldTypeMap,
) -> Option<TypeId> {
    let category = types.type_info(type_id)?.category;
    if !matches!(category, TypeCategory::ArrayFixed | TypeCategory::ArrayView) {
        return None;
    }
    let element_type = types.indexed_element_type_id(type_id)?;
    named_structs
        .contains_key(&element_type)
        .then_some(element_type)
}

fn is_named_struct_array_type(
    type_id: TypeId,
    types: &TypeTable,
    named_structs: &crate::backend::compile_analysis::NamedStructFieldTypeMap,
) -> bool {
    named_struct_array_element_type(type_id, types, named_structs).is_some()
}

fn is_wasm_struct_view_type(
    type_id: TypeId,
    types: &TypeTable,
    named_structs: &crate::backend::compile_analysis::NamedStructFieldTypeMap,
) -> bool {
    is_struct_view_type(type_id, named_structs)
        || is_named_struct_array_type(type_id, types, named_structs)
}

fn physical_param_count(
    params: &[TypeId],
    types: &TypeTable,
    named_structs: &crate::backend::compile_analysis::NamedStructFieldTypeMap,
) -> usize {
    params
        .iter()
        .map(|type_id| param_words(*type_id, types, named_structs) as usize)
        .sum()
}

/// Wasm values an internal function parameter of `type_id` takes.
fn param_words(
    type_id: TypeId,
    types: &TypeTable,
    named_structs: &crate::backend::compile_analysis::NamedStructFieldTypeMap,
) -> u32 {
    if is_wasm_struct_view_type(type_id, types, named_structs) {
        3
    } else if is_wasm_array_type(type_id, types, named_structs) {
        ARRAY_WORDS
    } else {
        1
    }
}

/// An array value is four i32 words, in this order: the address of element 0,
/// its capacity, and the addresses of its `.length` and `.char_length` cells
/// (0 for arrays without them). Host imports take the same words.
const ARRAY_WORDS: u32 = 4;
const ARRAY_DATA: u32 = 0;
const ARRAY_LEN: u32 = 1;
const ARRAY_LENGTH_ADDR: u32 = 2;
const ARRAY_CHAR_LENGTH_ADDR: u32 = 3;

/// Arrays of scalars and text, which travel as [`ARRAY_WORDS`] words.
fn is_wasm_array_type(
    type_id: TypeId,
    types: &TypeTable,
    named_structs: &crate::backend::compile_analysis::NamedStructFieldTypeMap,
) -> bool {
    !is_wasm_struct_view_type(type_id, types, named_structs)
        && types.indexed_element_type_id(type_id).is_some()
        && types.type_info(type_id).is_some_and(|info| {
            matches!(
                info.category,
                TypeCategory::ArrayFixed
                    | TypeCategory::ArrayView
                    | TypeCategory::AsciiFixed
                    | TypeCategory::AsciiView
                    | TypeCategory::Utf8Fixed
                    | TypeCategory::Utf8View
            )
        })
}

fn is_host_export(function: &FunctionMeta, policy: ReachabilityPolicy) -> bool {
    function.host_export.is_some()
        || matches!(
            function.name.as_str(),
            "main" | "render" | "gfx_cmd_construction_reset" | "gfx_cmd_construction_finish"
        )
        || (policy == ReachabilityPolicy::Development && matches_root(function, "on_code_swap"))
        || matches_root(function, "tick")
}

#[derive(Debug, Clone)]
struct MemoryBinding {
    offset: u32,
    type_id: TypeId,
    len: i32,
    width: u32,
    stride: u32,
    scalar: bool,
}

#[derive(Debug, Clone, Copy)]
struct StringLiteralMemoryBinding {
    offset: u32,
    byte_len: i32,
    char_len: i32,
}

#[derive(Debug, Clone)]
struct StructCollectionBinding {
    base: i32,
    collection_type_id: TypeId,
    type_id: TypeId,
    len: i32,
    fields: BTreeMap<String, MemoryBinding>,
}

#[derive(Debug, Clone)]
struct StructScalarBinding {
    base: i32,
    type_id: TypeId,
}

#[derive(Debug, Clone)]
enum ReplayStateSource {
    Global(u32),
    Memory(MemoryBinding),
}

#[derive(Debug, Clone)]
struct ReplayStateWrite {
    offset: u32,
    /// Consecutive elements covered by this write: one for a scalar, the whole
    /// lane for a collection, so generated code does not grow with capacity.
    element_count: u32,
    storage_type: String,
    type_id: TypeId,
    source: ReplayStateSource,
}

#[derive(Debug, Clone, Default)]
struct ReplayStateWritePlan {
    required_bytes: u32,
    writes: Vec<ReplayStateWrite>,
}

fn replay_storage_width(storage_type: &str) -> Option<u32> {
    match storage_type {
        "bool" | "u8" => Some(1),
        "u16" => Some(2),
        "i32" | "u32" | "f32" => Some(4),
        "f64" => Some(8),
        _ => None,
    }
}

fn append_replay_state_write(
    plan: &mut ReplayStateWritePlan,
    offset: &mut u64,
    storage_type: &str,
    type_id: TypeId,
    source: ReplayStateSource,
    element_count: u32,
) -> Result<(), String> {
    let width = replay_storage_width(storage_type).ok_or_else(|| {
        format!("web replay state snapshot does not support storage type '{storage_type}'")
    })?;
    let write_offset = u32::try_from(*offset).map_err(|_| {
        "web replay state snapshot exceeds the 32-bit Wasm output address space".to_string()
    })?;
    plan.writes.push(ReplayStateWrite {
        offset: write_offset,
        element_count,
        storage_type: storage_type.to_string(),
        type_id,
        source,
    });
    *offset = offset
        .checked_add(u64::from(width) * u64::from(element_count))
        .ok_or_else(|| "web replay state snapshot byte size overflow".to_string())?;
    Ok(())
}

fn append_replay_scalar_write(
    plan: &mut ReplayStateWritePlan,
    offset: &mut u64,
    scalar: &StateScalarLayout,
    global_types: &BTreeMap<String, TypeId>,
    global_indices: &BTreeMap<String, u32>,
    memory: &BTreeMap<String, MemoryBinding>,
) -> Result<(), String> {
    let type_id = global_types.get(&scalar.path).copied().ok_or_else(|| {
        format!(
            "web replay state snapshot scalar '{}' is missing its compiler type",
            scalar.path
        )
    })?;
    let source = if let Some(index) = global_indices.get(&scalar.path) {
        // A flattened dotted path can also name a collection lane, such as a
        // struct field called `length`. Scalar collection metadata owns its
        // separate Wasm global when both identities share that spelling.
        ReplayStateSource::Global(*index)
    } else if let Some(binding) = memory.get(&scalar.path) {
        if !binding.scalar {
            return Err(format!(
                "web replay state snapshot scalar '{}' is backed by a collection lane",
                scalar.path
            ));
        }
        ReplayStateSource::Memory(binding.clone())
    } else {
        return Err(format!(
            "web replay state snapshot scalar '{}' has no Wasm storage binding",
            scalar.path
        ));
    };
    append_replay_state_write(plan, offset, scalar.storage_type_name(), type_id, source, 1)
}

fn append_replay_collection_writes(
    plan: &mut ReplayStateWritePlan,
    offset: &mut u64,
    collection: &StateCollectionLayout,
    memory: &BTreeMap<String, MemoryBinding>,
) -> Result<(), String> {
    let logical_capacity = u64::try_from(collection.capacity).map_err(|_| {
        format!(
            "web replay state snapshot collection '{}' has negative capacity {}",
            collection.path, collection.capacity
        )
    })?;
    let mut fields = collection.fields.iter().collect::<Vec<_>>();
    fields.sort_by(|left, right| left.field.cmp(&right.field));
    for field in fields {
        let element_count = collection_field_element_count(collection, field, logical_capacity);
        let binding_path = if field.field.is_empty() {
            collection.path.clone()
        } else {
            format!("{}.{}", collection.path, field.field)
        };
        let binding = memory.get(&binding_path).ok_or_else(|| {
            format!(
                "web replay state snapshot collection lane '{}' has no Wasm storage binding",
                binding_path
            )
        })?;
        if binding.scalar {
            return Err(format!(
                "web replay state snapshot collection lane '{}' is backed by scalar storage",
                binding_path
            ));
        }
        let binding_length = u64::try_from(binding.len).map_err(|_| {
            format!(
                "web replay state snapshot collection lane '{}' has negative storage length {}",
                binding_path, binding.len
            )
        })?;
        if element_count > binding_length {
            return Err(format!(
                "web replay state snapshot collection lane '{}' has {} canonical elements but only {} Wasm elements",
                binding_path, element_count, binding_length
            ));
        }
        if element_count == 0 {
            continue;
        }
        let element_count = u32::try_from(element_count).map_err(|_| {
            format!(
                "web replay state snapshot collection lane '{}' address overflow",
                binding_path
            )
        })?;
        (element_count - 1)
            .checked_mul(binding.stride)
            .and_then(|last| binding.offset.checked_add(last))
            .ok_or_else(|| {
                format!(
                    "web replay state snapshot collection lane '{}' address overflow",
                    binding_path
                )
            })?;
        append_replay_state_write(
            plan,
            offset,
            field.storage_type_name(),
            binding.type_id,
            ReplayStateSource::Memory(binding.clone()),
            element_count,
        )?;
    }
    Ok(())
}

fn build_replay_state_write_plan(
    analysis: &crate::backend::compile_analysis::CompileAnalysisCache,
    types: &TypeTable,
    memory: &BTreeMap<String, MemoryBinding>,
    globals: &[(String, TypeId, Option<i32>)],
) -> Result<Option<ReplayStateWritePlan>, String> {
    let layout = build_state_layout(
        &analysis.global_path_types,
        &analysis.collection_infos,
        &analysis.typed_collection_descriptors,
        types,
    )?;
    for opaque in &layout.opaque {
        if !is_replay_host_or_presentation_path(&analysis.global_path_types, types, &opaque.path) {
            return Ok(None);
        }
    }
    // Compiler-owned typed collections are not lowered into Web storage yet,
    // including their metadata scalars. Omit only this optional ABI while the
    // ordinary package remains valid.
    if !analysis.typed_collection_descriptors.is_empty() {
        return Ok(None);
    }
    let global_indices = globals
        .iter()
        .enumerate()
        .map(|(index, (path, _, _))| (path.clone(), index as u32))
        .collect::<BTreeMap<_, _>>();
    let mut plan = ReplayStateWritePlan::default();
    let mut offset = 0u64;
    let mut scalars = layout.scalars.iter().collect::<Vec<_>>();
    scalars.sort_by(|left, right| left.path.cmp(&right.path));
    for scalar in scalars {
        if is_replay_host_or_presentation_path(&analysis.global_path_types, types, &scalar.path) {
            continue;
        }
        append_replay_scalar_write(
            &mut plan,
            &mut offset,
            scalar,
            &analysis.global_path_types,
            &global_indices,
            memory,
        )?;
    }
    let mut collections = layout.collections.iter().collect::<Vec<_>>();
    collections.sort_by(|left, right| left.path.cmp(&right.path));
    for collection in collections {
        if is_replay_host_or_presentation_path(&analysis.global_path_types, types, &collection.path)
        {
            continue;
        }
        append_replay_collection_writes(&mut plan, &mut offset, collection, memory)?;
    }
    plan.required_bytes = u32::try_from(offset).map_err(|_| {
        "web replay state snapshot exceeds the 32-bit Wasm output address space".to_string()
    })?;
    Ok(Some(plan))
}

fn build_struct_scalars(
    analysis: &crate::backend::compile_analysis::CompileAnalysisCache,
    types: &TypeTable,
    block_offsets: &BTreeMap<String, u32>,
) -> BTreeMap<String, StructScalarBinding> {
    let mut out = BTreeMap::new();
    for (path, type_id) in &analysis.global_path_types {
        if !analysis.named_struct_field_types.contains_key(type_id) {
            continue;
        }
        out.insert(
            path.clone(),
            StructScalarBinding {
                base: struct_view_base(path, block_offsets, analysis, types),
                type_id: *type_id,
            },
        );
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmMemoryLayout {
    pub offset: u32,
    pub type_id: TypeId,
    pub length: i32,
    pub stride: u32,
    pub byte_backed: bool,
}

fn is_byte_backed_type(type_id: TypeId, types: &TypeTable) -> bool {
    if type_id == TYPE_ID_U8 {
        return true;
    }
    matches!(
        types.type_info(type_id).map(|info| info.category),
        Some(
            TypeCategory::AsciiFixed
                | TypeCategory::AsciiView
                | TypeCategory::Utf8Fixed
                | TypeCategory::Utf8View
        )
    )
}

fn is_byte_backed_memory_path(
    path: &str,
    type_id: TypeId,
    analysis: &crate::backend::compile_analysis::CompileAnalysisCache,
    types: &TypeTable,
) -> bool {
    is_byte_backed_type(type_id, types)
        || analysis
            .collection_infos
            .get(path)
            .is_some_and(|collection| matches!(collection.element_shape.as_str(), "ascii" | "utf8"))
}

fn storage_width(
    type_id: TypeId,
    types: &TypeTable,
    named_structs: &crate::backend::compile_analysis::NamedStructFieldTypeMap,
) -> Result<u32, String> {
    match type_id {
        TYPE_ID_U8 => Ok(1),
        // Four bytes, as the native targets and state blocks store it.
        TYPE_ID_BOOL => Ok(4),
        TYPE_ID_U16 => Ok(2),
        TYPE_ID_I32 | TYPE_ID_U32 | TYPE_ID_F32 => Ok(4),
        TYPE_ID_F64 => Ok(8),
        _ if named_structs.contains_key(&type_id) => Err(format!(
            "web memory requires flattened fields for struct type id {type_id}"
        )),
        _ => match types.type_info(type_id).map(|info| info.category) {
            Some(TypeCategory::Named)
            | Some(TypeCategory::ArrayView)
            | Some(TypeCategory::AsciiView)
            | Some(TypeCategory::Utf8View) => Ok(4),
            Some(category) => Err(format!(
                "web memory does not support {category:?} element type id {type_id}"
            )),
            None => Err(format!(
                "web memory found unknown element type id {type_id}"
            )),
        },
    }
}

fn align_up(value: u32, alignment: u32) -> Result<u32, String> {
    value
        .checked_add(alignment - 1)
        .map(|value| value / alignment * alignment)
        .ok_or_else(|| "web memory layout overflow".to_string())
}

fn struct_memory_scalar_paths(
    analysis: &crate::backend::compile_analysis::CompileAnalysisCache,
) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    for (struct_path, type_id) in &analysis.global_path_types {
        let Some(fields) = analysis.named_struct_field_types.get(type_id) else {
            continue;
        };
        paths.extend(
            fields
                .keys()
                .map(|suffix| format!("{struct_path}.{suffix}")),
        );
        let prefix = format!("{struct_path}.");
        for collection_path in analysis
            .collection_infos
            .keys()
            .filter(|path| path.starts_with(&prefix))
        {
            let collection_prefix = format!("{collection_path}.");
            paths.extend(
                analysis
                    .global_path_types
                    .keys()
                    .filter(|path| path.starts_with(&collection_prefix))
                    .cloned(),
            );
        }
    }
    paths
}

fn build_memory_bindings(
    analysis: &crate::backend::compile_analysis::CompileAnalysisCache,
    types: &TypeTable,
) -> Result<MemoryLayout, String> {
    // Offset 0 never holds state: hosts read a zero base as "none".
    let mut offset = 8u32;
    let mut bindings = BTreeMap::new();
    let mut block_offsets = BTreeMap::new();
    // Struct state lives in blocks (docs/state_blocks.md), so a struct view is
    // its block's offset and a field is offset arithmetic on it.
    for block in crate::backend::state_blocks::plan_block_places(
        &analysis.global_path_types,
        &analysis.collection_infos,
        &analysis.struct_block_layouts,
        types,
    ) {
        offset = align_up(offset, 8)?;
        for leaf in &block.leaves {
            let path = match &leaf.default {
                LeafDefault::Scalar(path) => path.clone(),
                LeafDefault::Lane { collection, field } if field.is_empty() => collection.clone(),
                LeafDefault::Lane { collection, field } => format!("{collection}.{field}"),
            };
            let width = block_leaf_width(leaf.element);
            bindings.insert(
                path.clone(),
                MemoryBinding {
                    offset: offset
                        .checked_add(
                            u32::try_from(leaf.offset)
                                .map_err(|_| "web memory layout overflow".to_string())?,
                        )
                        .ok_or_else(|| "web memory layout overflow".to_string())?,
                    type_id: leaf.element,
                    len: i32::try_from(leaf.count)
                        .map_err(|_| format!("web state block lane '{path}' is too long"))?,
                    width,
                    stride: width,
                    scalar: !leaf.is_lane,
                },
            );
        }
        block_offsets.insert(block.path.clone(), offset);
        offset = offset
            .checked_add(
                u32::try_from(block.bytes).map_err(|_| "web memory layout overflow".to_string())?,
            )
            .ok_or_else(|| "web memory layout overflow".to_string())?;
    }
    for (path, collection) in &analysis.collection_infos {
        if is_nested_fixed_array_collection_path(path, &analysis.collection_infos, types) {
            continue;
        }
        if let Some(type_id) = collection
            .element_type
            .filter(|_| !bindings.contains_key(path))
        {
            let width = storage_width(type_id, types, &analysis.named_struct_field_types).map_err(
                |error| format!("web collection '{path}' has unsupported element storage: {error}"),
            )?;
            offset = align_up(offset, width)?;
            bindings.insert(
                path.clone(),
                MemoryBinding {
                    offset,
                    type_id,
                    len: collection.len,
                    width,
                    stride: width,
                    scalar: false,
                },
            );
            offset = offset
                .checked_add(
                    u32::try_from(collection.len)
                        .map_err(|_| format!("negative web collection length for '{path}'"))?
                        .checked_mul(width)
                        .ok_or_else(|| "web memory layout overflow".to_string())?,
                )
                .ok_or_else(|| "web memory layout overflow".to_string())?;
        }
        for (field, declared_type) in &collection.field_types {
            let (type_id, field_len) = fixed_array_lane_type_and_len(types, *declared_type)
                .map(|(element_type, inner_len)| {
                    (
                        element_type,
                        collection.len.checked_mul(inner_len).unwrap_or(-1),
                    )
                })
                .unwrap_or((*declared_type, collection.len));
            if field_len < 0 {
                return Err(format!(
                    "web nested array lane capacity overflow for '{path}.{field}'"
                ));
            }
            let width = storage_width(type_id, types, &analysis.named_struct_field_types).map_err(
                |error| {
                    let reason = crate::backend::state_blocks::nested_struct_array_obstacle(
                        path, analysis, types,
                    )
                    .unwrap_or(error);
                    format!(
                        "web collection '{path}.{field}' has unsupported field storage: {reason}"
                    )
                },
            )?;
            let field_path = format!("{path}.{field}");
            if bindings.contains_key(&field_path) {
                continue;
            }
            offset = align_up(offset, width)?;
            bindings.insert(
                field_path,
                MemoryBinding {
                    offset,
                    type_id,
                    len: field_len,
                    width,
                    stride: width,
                    scalar: false,
                },
            );
            offset = offset
                .checked_add(
                    u32::try_from(field_len)
                        .map_err(|_| format!("negative web collection length for '{path}'"))?
                        .checked_mul(width)
                        .ok_or_else(|| "web memory layout overflow".to_string())?,
                )
                .ok_or_else(|| "web memory layout overflow".to_string())?;
        }
    }
    for path in struct_memory_scalar_paths(analysis) {
        if bindings.contains_key(&path) {
            continue;
        }
        let type_id = analysis.global_path_types[&path];
        if analysis.named_struct_field_types.contains_key(&type_id) {
            continue;
        }
        let Some(info) = types.type_info(type_id) else {
            return Err(format!(
                "web backend found unknown state field type id {type_id}"
            ));
        };
        if matches!(
            info.category,
            TypeCategory::ArrayFixed
                | TypeCategory::ArrayView
                | TypeCategory::AsciiFixed
                | TypeCategory::AsciiView
                | TypeCategory::Utf8Fixed
                | TypeCategory::Utf8View
        ) {
            continue;
        }
        let width =
            storage_width(type_id, types, &analysis.named_struct_field_types).map_err(|error| {
                format!("web state field '{path}' has unsupported storage: {error}")
            })?;
        offset = align_up(offset, width)?;
        bindings.insert(
            path.clone(),
            MemoryBinding {
                offset,
                type_id,
                len: 1,
                width,
                stride: width,
                scalar: true,
            },
        );
        offset = offset
            .checked_add(width)
            .ok_or_else(|| "web memory layout overflow".to_string())?;
    }
    // Every text array's `.length` and `.char_length` live in memory, so an
    // array value can carry their addresses.
    for (path, type_id) in &analysis.global_path_types {
        let is_text = types.type_info(*type_id).is_some_and(|info| {
            matches!(
                info.category,
                TypeCategory::AsciiFixed | TypeCategory::Utf8Fixed
            )
        });
        if !is_text {
            continue;
        }
        for suffix in ["length", "char_length"] {
            let cell = format!("{path}.{suffix}");
            if bindings.contains_key(&cell) || !analysis.global_path_types.contains_key(&cell) {
                continue;
            }
            offset = align_up(offset, 4)?;
            bindings.insert(
                cell,
                MemoryBinding {
                    offset,
                    type_id: TYPE_ID_I32,
                    len: 1,
                    width: 4,
                    stride: 4,
                    scalar: true,
                },
            );
            offset = offset
                .checked_add(4)
                .ok_or_else(|| "web memory layout overflow".to_string())?;
        }
    }
    Ok(MemoryLayout {
        bindings,
        block_offsets,
        bytes: offset,
    })
}

/// The base a struct view of `path` carries: its sub-block's offset in linear
/// memory. Fields of an instance outside any block cannot be reached through a
/// view (`StructBlocks::place` rejects them), so its base is never read.
fn struct_view_base(
    path: &str,
    block_offsets: &BTreeMap<String, u32>,
    analysis: &crate::backend::compile_analysis::CompileAnalysisCache,
    types: &TypeTable,
) -> i32 {
    crate::backend::state_blocks::instance_place(path, block_offsets, analysis, types)
        .map_or(0, |place| (*place.root as u64 + place.offset) as i32)
}

/// Wasm linear memory: every state path's storage, and each struct instance's block.
struct MemoryLayout {
    bindings: BTreeMap<String, MemoryBinding>,
    /// Block offset of each root struct instance or struct collection.
    block_offsets: BTreeMap<String, u32>,
    bytes: u32,
}

/// Bytes a block leaf value takes. Blocks store `bool` in four bytes (as the
/// native targets do); Wasm reads and writes its low byte.
fn block_leaf_width(element: TypeId) -> u32 {
    match element {
        TYPE_ID_U8 => 1,
        TYPE_ID_U16 => 2,
        TYPE_ID_F64 | TYPE_ID_I64 => 8,
        _ => 4,
    }
}

/// Bytes before each string literal's text: its `.length` and `.char_length`.
const STRING_LITERAL_HEADER: u32 = 8;

fn build_string_literal_memory(
    string_literals: &BTreeMap<i32, String>,
    start_offset: u32,
) -> Result<(BTreeMap<i32, StringLiteralMemoryBinding>, u32), String> {
    // Each literal is `{length, char_length}` (two i32) and then its bytes, so
    // it passes as an array whose length cells are that header.
    let mut offset = start_offset;
    let mut bindings = BTreeMap::new();
    for (handle, literal) in string_literals {
        let byte_len = i32::try_from(literal.len())
            .map_err(|_| "web string literal byte length exceeds i32 range".to_string())?;
        let char_len = i32::try_from(literal.chars().count())
            .map_err(|_| "web string literal character length exceeds i32 range".to_string())?;
        let header = align_up(offset, 4)?;
        let bytes = header
            .checked_add(STRING_LITERAL_HEADER)
            .ok_or_else(|| "web string literal memory layout overflow".to_string())?;
        bindings.insert(
            *handle,
            StringLiteralMemoryBinding {
                offset: bytes,
                byte_len,
                char_len,
            },
        );
        offset = bytes
            .checked_add(byte_len as u32)
            .ok_or_else(|| "web string literal memory layout overflow".to_string())?;
    }
    Ok((bindings, offset))
}

fn initial_i32_for_path(
    path: &str,
    analysis: &crate::backend::compile_analysis::CompileAnalysisCache,
) -> Option<i32> {
    [".length", ".max_length"].iter().find_map(|suffix| {
        let collection_path = path.strip_suffix(suffix)?;
        let collection = analysis.collection_infos.get(collection_path)?;
        // Compiler-owned collection metadata and a user SoA lane can share a
        // flattened source path such as `actors.max_length`. They have
        // separate Wasm storage bindings: this global is the metadata value,
        // while the memory binding is the user lane and gets its typed default
        // through `collection_lane_default` below.
        // A data-filled collection starts with the data's length.
        let data_length = (*suffix == ".length")
            .then(|| {
                let plan = &analysis.initialization_plan;
                plan.collection_lengths.get(collection_path).copied()
            })
            .flatten();
        Some(data_length.unwrap_or(collection.len))
    })
}

fn wasm_default_storage_kind(type_id: TypeId, types: &TypeTable) -> Option<ScalarStorageKind> {
    if type_id == TYPE_ID_BOOL {
        Some(ScalarStorageKind::Bool)
    } else if let Some(bits) = types.unsigned_integer_bits(type_id) {
        match bits {
            8 => Some(ScalarStorageKind::U8),
            16 => Some(ScalarStorageKind::U16),
            32 => Some(ScalarStorageKind::U32),
            _ => None,
        }
    } else if type_id == TYPE_ID_F32 {
        Some(ScalarStorageKind::F32)
    } else if type_id == TYPE_ID_F64 {
        Some(ScalarStorageKind::F64)
    } else if is_i32_numeric_type(type_id, types) {
        Some(ScalarStorageKind::I32)
    } else {
        None
    }
}

fn wasm_typed_default_bytes(
    default: &TypedScalarDefault,
    type_id: TypeId,
    types: &TypeTable,
    named_struct_fields: &crate::backend::compile_analysis::NamedStructFieldTypeMap,
    path: &str,
) -> Result<Vec<u8>, String> {
    let width = storage_width(type_id, types, named_struct_fields)? as usize;
    let expected_kind = wasm_default_storage_kind(type_id, types).ok_or_else(|| {
        format!("web state default for '{path}' has unsupported scalar type id {type_id}")
    })?;
    if default.storage_kind != expected_kind {
        return Err(format!(
            "web state default for '{path}' has storage kind {:?}, expected {:?}",
            default.storage_kind, expected_kind
        ));
    }
    let mut bytes = default.to_le_bytes();
    if type_id == TYPE_ID_BOOL {
        // A bool's one byte sits at the low end of its four-byte slot.
        bytes.resize(width, 0);
    }
    if bytes.len() != width {
        return Err(format!(
            "web state default for '{path}' has width {}, expected {width}",
            bytes.len()
        ));
    }
    Ok(bytes)
}

fn append_wasm_global_default(
    default: &TypedScalarDefault,
    type_id: TypeId,
    types: &TypeTable,
    named_struct_fields: &crate::backend::compile_analysis::NamedStructFieldTypeMap,
    path: &str,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let bytes = wasm_typed_default_bytes(default, type_id, types, named_struct_fields, path)?;
    match default.storage_kind {
        ScalarStorageKind::Bool
        | ScalarStorageKind::I32
        | ScalarStorageKind::U8
        | ScalarStorageKind::U16
        | ScalarStorageKind::U32 => {
            if wasm_value_type(type_id)? != I32 {
                return Err(format!(
                    "web state default for '{path}' does not match its i32 global lane"
                ));
            }
            let bits = match bytes.len() {
                1 => u32::from(bytes[0]),
                2 => u32::from(u16::from_le_bytes([bytes[0], bytes[1]])),
                4 => u32::from_le_bytes(bytes.as_slice().try_into().map_err(|_| {
                    format!("web state default for '{path}' has invalid i32 width")
                })?),
                width => {
                    return Err(format!(
                        "web state default for '{path}' has unsupported integer width {width}"
                    ))
                }
            };
            out.push(0x41);
            sleb(bits as i32, out);
        }
        ScalarStorageKind::F32 => {
            if wasm_value_type(type_id)? != F32 {
                return Err(format!(
                    "web state default for '{path}' does not match its f32 global lane"
                ));
            }
            out.push(0x43);
            out.extend_from_slice(&bytes);
        }
        ScalarStorageKind::F64 => {
            if wasm_value_type(type_id)? != F64 {
                return Err(format!(
                    "web state default for '{path}' does not match its f64 global lane"
                ));
            }
            out.push(0x44);
            out.extend_from_slice(&bytes);
        }
    }
    Ok(())
}

fn collection_lane_default_for_path<'a>(
    path: &'a str,
    analysis: &'a crate::backend::compile_analysis::CompileAnalysisCache,
) -> Option<(&'a str, &'a str)> {
    analysis
        .collection_infos
        .iter()
        .filter_map(|(collection_path, collection)| {
            let lane = path
                .strip_prefix(collection_path.as_str())?
                .strip_prefix('.')?;
            collection
                .field_types
                .contains_key(lane)
                .then_some((collection_path.as_str(), lane))
        })
        .max_by_key(|(collection_path, _)| collection_path.len())
}

fn build_struct_collections(
    analysis: &crate::backend::compile_analysis::CompileAnalysisCache,
    types: &TypeTable,
    memory: &BTreeMap<String, MemoryBinding>,
    block_offsets: &BTreeMap<String, u32>,
) -> Result<BTreeMap<String, StructCollectionBinding>, String> {
    let mut out = BTreeMap::new();
    for (path, collection) in &analysis.collection_infos {
        if collection.field_types.is_empty() {
            continue;
        }
        let collection_type = analysis
            .global_path_types
            .get(path)
            .copied()
            .ok_or_else(|| format!("web struct collection '{path}' has no declared type"))?;
        let type_id = types
            .indexed_element_type_id(collection_type)
            .ok_or_else(|| format!("web struct collection '{path}' has no indexed element type"))?;
        if !analysis.named_struct_field_types.contains_key(&type_id) {
            return Err(format!(
                "web struct collection '{path}' element type {type_id} has no field layout"
            ));
        }
        let mut fields = BTreeMap::new();
        for suffix in collection.field_types.keys() {
            let field_path = format!("{path}.{suffix}");
            fields.insert(
                suffix.clone(),
                memory
                    .get(&field_path)
                    .cloned()
                    .ok_or_else(|| format!("missing web SoA field plane '{field_path}'"))?,
            );
        }
        out.insert(
            path.clone(),
            StructCollectionBinding {
                base: struct_view_base(path, block_offsets, analysis, types),
                collection_type_id: collection_type,
                type_id,
                len: collection.len,
                fields,
            },
        );
    }
    Ok(out)
}

fn collect_imports(
    functions: &[(FunctionMeta, FunctionHIR)],
    analysis: &crate::backend::compile_analysis::CompileAnalysisCache,
    types: &TypeTable,
) -> Result<(BTreeSet<String>, BTreeSet<String>, Vec<WasmImport>), String> {
    let mut called = BTreeSet::new();
    let mut resolved_call_names = BTreeSet::new();
    let mut resolved_extern_calls = BTreeSet::new();
    for (_, hir) in functions {
        collect_calls(
            &hir.statements,
            &mut called,
            &mut resolved_call_names,
            &mut resolved_extern_calls,
        );
    }
    let mut imports = Vec::new();
    for signature in &analysis.resolved_extern_signatures {
        let identity = signature.identity.clone();
        if !called.contains(&signature.name) && !resolved_extern_calls.contains(&identity) {
            continue;
        }
        // Generated inside the module instead of imported.
        if ByteOp::from_extern_name(&signature.name).is_some() {
            continue;
        }
        let value = Signature {
            params: signature.params.clone(),
            result: signature.return_type,
            extern_identity: Some(identity),
            import: true,
        };
        validate_signature(&signature.name, &value)?;
        imports.push((signature.name.clone(), signature.symbol.clone(), value));
    }
    for name in ["sin_fast", "cos_fast"] {
        if called.contains(name) {
            imports.push((
                name.to_string(),
                name.to_string(),
                Signature {
                    params: vec![TYPE_ID_F32],
                    result: TYPE_ID_F32,
                    extern_identity: None,
                    import: true,
                },
            ));
        }
    }
    for name in HOST_PRINT_IMPORTS {
        if called.contains(name) {
            // `print_string` takes its text's address words.
            let param = if name == "print_string" {
                types
                    .string_literal_type_id()
                    .ok_or_else(|| "web print_string needs the string type".to_string())?
            } else {
                TYPE_ID_I32
            };
            imports.push((
                name.to_string(),
                name.to_string(),
                Signature {
                    params: vec![param],
                    result: TYPE_ID_VOID,
                    extern_identity: None,
                    import: true,
                },
            ));
        }
    }
    imports.sort_by(|left, right| left.0.cmp(&right.0));
    Ok((called, resolved_call_names, imports))
}

fn encode_module(
    functions: &[(FunctionMeta, FunctionHIR)],
    analysis: &crate::backend::compile_analysis::CompileAnalysisCache,
    types: &TypeTable,
    string_literals: &BTreeMap<i32, String>,
    debug_symbols: bool,
    reachability_policy: ReachabilityPolicy,
    replay_state_snapshot: bool,
) -> Result<
    (
        Vec<u8>,
        BTreeSet<String>,
        bool,
        BTreeMap<i32, WasmStringLiteralMetadata>,
        bool,
    ),
    String,
> {
    let mut internal_by_name: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (index, (function, _)) in functions.iter().enumerate() {
        internal_by_name
            .entry(function.name.clone())
            .or_default()
            .push(index);
        internal_by_name
            .entry(format!("{}.{}", function.module_alias, function.name))
            .or_default()
            .push(index);
    }

    let (called, resolved_call_names, imports) = collect_imports(functions, analysis, types)?;

    for (name, _, signature) in &imports {
        if signature.params.iter().any(|type_id| {
            is_named_struct_array_type(*type_id, types, &analysis.named_struct_field_types)
        }) {
            return Err(format!(
                "web extern '{name}' cannot expose the internal named-struct array-view convention"
            ));
        }
    }
    for (function, _) in functions
        .iter()
        .filter(|(function, _)| is_host_export(function, reachability_policy))
    {
        if function.params.iter().any(|type_id| {
            is_named_struct_array_type(*type_id, types, &analysis.named_struct_field_types)
        }) {
            return Err(format!(
                "web export '{}' cannot expose the internal named-struct array-view convention",
                function.name
            ));
        }
    }

    let imported_names = imports
        .iter()
        .map(|(name, _, _)| name.clone())
        .collect::<BTreeSet<_>>();
    for target in &called {
        if resolved_call_names.contains(target) {
            continue;
        }
        if !internal_by_name.contains_key(target)
            && !imported_names.contains(target)
            && !is_inline_intrinsic(target)
            && ByteOp::from_extern_name(target).is_none()
        {
            return Err(format!("unresolved web call target '{target}'"));
        }
    }

    let mut signatures = imports
        .iter()
        .map(|(_, _, signature)| signature.clone())
        .collect::<Vec<_>>();
    for (function, _) in functions {
        let signature = Signature {
            params: function.params.clone(),
            result: function.return_type,
            extern_identity: None,
            import: false,
        };
        validate_signature(&function.name, &signature)?;
        signatures.push(signature);
    }

    let MemoryLayout {
        bindings: memory_bindings,
        block_offsets,
        bytes: memory_bytes,
    } = build_memory_bindings(analysis, types)?;
    let (string_literal_memory, total_memory_bytes) =
        build_string_literal_memory(string_literals, memory_bytes)?;
    let string_literal_metadata = string_literal_memory
        .iter()
        .map(|(handle, binding)| {
            (
                *handle,
                WasmStringLiteralMetadata {
                    offset: binding.offset,
                    byte_length: u32::try_from(binding.byte_len)
                        .expect("validated web string literal byte length"),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let struct_collections =
        build_struct_collections(analysis, types, &memory_bindings, &block_offsets)?;
    let mut globals = Vec::new();
    for (name, type_id) in &analysis.global_path_types {
        let initial_i32 = initial_i32_for_path(name, analysis);
        if memory_bindings
            .get(name)
            .is_some_and(|binding| binding.scalar || initial_i32.is_none())
        {
            continue;
        }
        let Some(info) = types.type_info(*type_id) else {
            return Err(format!(
                "web backend found unknown global type id {type_id}"
            ));
        };
        if (info.category == TypeCategory::Named
            && analysis.named_struct_field_types.contains_key(type_id))
            || matches!(
                info.category,
                TypeCategory::ArrayFixed
                    | TypeCategory::ArrayView
                    | TypeCategory::AsciiFixed
                    | TypeCategory::AsciiView
                    | TypeCategory::Utf8Fixed
                    | TypeCategory::Utf8View
            )
        {
            continue;
        }
        if wasm_value_type(*type_id).is_err() {
            return Err(format!(
                "web backend does not support global '{name}' with type {}",
                info.name
            ));
        }
        globals.push((name.clone(), *type_id, initial_i32));
    }
    let global_indices = globals
        .iter()
        .enumerate()
        .map(|(index, (name, _, _))| (name.clone(), index as u32))
        .collect::<BTreeMap<_, _>>();
    // The Web backend does not yet lower every compiler-owned state shape. Keep
    // ordinary packages buildable and omit this optional ABI only for an
    // explicitly unsupported shape; layout and binding inconsistencies remain
    // compiler errors instead of being silently swallowed.
    let replay_state_plan = if replay_state_snapshot {
        build_replay_state_write_plan(analysis, types, &memory_bindings, &globals)?
    } else {
        None
    };
    let replay_state_snapshot_supported = replay_state_plan.is_some();
    // Raw ranges share one copy helper placed after the three replay exports.
    let replay_copies = replay_state_plan
        .as_ref()
        .is_some_and(replay_state_has_copies);
    let has_memory = memory_bytes > 0
        || !string_literal_memory.is_empty()
        || replay_state_plan
            .as_ref()
            .is_some_and(|plan| plan.required_bytes > 0);
    let struct_scalars = build_struct_scalars(analysis, types, &block_offsets);
    let struct_blocks =
        crate::backend::state_blocks::StructBlocks::new(analysis, types, &block_offsets);

    let mut wasm_signatures = Vec::new();
    let mut wasm_signature_indices = BTreeMap::new();
    let signature_type_indices = signatures
        .iter()
        .map(|signature| {
            lower_wasm_signature(signature, types, &analysis.named_struct_field_types).map(
                |signature| {
                    intern_wasm_signature(
                        signature,
                        &mut wasm_signature_indices,
                        &mut wasm_signatures,
                    )
                },
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let replay_state_type_indices = replay_state_plan.as_ref().map(|_| {
        let size = intern_wasm_signature(
            WasmSignature {
                params: Vec::new(),
                results: vec![I32],
            },
            &mut wasm_signature_indices,
            &mut wasm_signatures,
        );
        let write = intern_wasm_signature(
            WasmSignature {
                params: vec![I32, I32],
                results: vec![I32],
            },
            &mut wasm_signature_indices,
            &mut wasm_signatures,
        );
        let restore = write;
        let copy = replay_copies.then(|| {
            intern_wasm_signature(
                WasmSignature {
                    params: vec![I32, I32, I32],
                    results: Vec::new(),
                },
                &mut wasm_signature_indices,
                &mut wasm_signatures,
            )
        });
        (size, write, restore, copy)
    });
    let replay_state_function_count =
        u32::from(replay_state_type_indices.is_some()) * 3 + u32::from(replay_copies);
    let replay_copy_function = (imports.len() + functions.len()) as u32 + 3;
    // Bulk byte operations the program calls, in a stable order, placed after
    // every other function.
    let byte_ops = called
        .iter()
        .filter(|name| !internal_by_name.contains_key(*name))
        .filter_map(|name| ByteOp::from_extern_name(name))
        .collect::<BTreeSet<_>>();
    let byte_op_base = (imports.len() + functions.len()) as u32 + replay_state_function_count;
    let byte_op_indices = byte_ops
        .iter()
        .enumerate()
        .map(|(offset, op)| (*op, byte_op_base + offset as u32))
        .collect::<BTreeMap<_, _>>();
    let byte_op_type_indices = byte_ops
        .iter()
        .map(|op| {
            intern_wasm_signature(
                WasmSignature {
                    params: op.wasm_params(),
                    results: if op.returns_index() {
                        vec![I32]
                    } else {
                        Vec::new()
                    },
                },
                &mut wasm_signature_indices,
                &mut wasm_signatures,
            )
        })
        .collect::<Vec<_>>();
    let import_indices = imports
        .iter()
        .enumerate()
        .map(|(index, (name, _, _))| (name.clone(), index as u32))
        .collect::<BTreeMap<_, _>>();
    let resolved_extern_import_indices = imports
        .iter()
        .enumerate()
        .filter_map(|(index, (_, _, signature))| {
            signature
                .extern_identity
                .as_ref()
                .map(|identity| (identity.clone(), index as u32))
        })
        .collect::<BTreeMap<_, _>>();
    let resolved_function_indices = functions
        .iter()
        .enumerate()
        .map(|(index, (function, _))| (function.id, imports.len() as u32 + index as u32))
        .collect::<BTreeMap<_, _>>();
    let mut internal_indices = BTreeMap::new();
    for (index, (function, _)) in functions.iter().enumerate() {
        let function_index = (imports.len() + index) as u32;
        for name in [
            function.name.clone(),
            format!("{}.{}", function.module_alias, function.name),
        ] {
            if internal_by_name
                .get(&name)
                .is_some_and(|candidates| candidates.len() == 1)
            {
                internal_indices.insert(name, function_index);
            }
        }
    }
    let internal_overloads = internal_by_name
        .iter()
        .filter(|(_, candidates)| candidates.len() > 1)
        .map(|(name, candidates)| {
            (
                name.clone(),
                candidates
                    .iter()
                    .map(|index| (imports.len() + index) as u32)
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<BTreeMap<_, _>>();

    let mut module = b"\0asm\x01\0\0\0".to_vec();

    let mut type_section = Vec::new();
    uleb(wasm_signatures.len() as u32, &mut type_section);
    for signature in &wasm_signatures {
        type_section.push(0x60);
        uleb(signature.params.len() as u32, &mut type_section);
        type_section.extend(&signature.params);
        uleb(signature.results.len() as u32, &mut type_section);
        type_section.extend(&signature.results);
    }
    section(1, type_section, &mut module);

    if !imports.is_empty() {
        let mut import_section = Vec::new();
        uleb(imports.len() as u32, &mut import_section);
        for (index, (_, symbol, _)) in imports.iter().enumerate() {
            string("env", &mut import_section);
            string(symbol, &mut import_section);
            import_section.push(0);
            uleb(signature_type_indices[index], &mut import_section);
        }
        section(2, import_section, &mut module);
    }
    let mut function_section = Vec::new();
    uleb(
        functions.len() as u32 + replay_state_function_count + byte_ops.len() as u32,
        &mut function_section,
    );
    for index in 0..functions.len() {
        uleb(
            signature_type_indices[imports.len() + index],
            &mut function_section,
        );
    }
    if let Some((size, write, restore, copy)) = replay_state_type_indices.as_ref() {
        uleb(*size, &mut function_section);
        uleb(*write, &mut function_section);
        uleb(*restore, &mut function_section);
        if let Some(copy) = copy {
            uleb(*copy, &mut function_section);
        }
    }
    for type_index in byte_op_type_indices {
        uleb(type_index, &mut function_section);
    }
    section(3, function_section, &mut module);

    if has_memory {
        let mut memory_section = vec![1, 0];
        uleb(
            total_memory_bytes.div_ceil(65_536).max(1),
            &mut memory_section,
        );
        section(5, memory_section, &mut module);
    }

    let mut global_section = Vec::new();
    uleb(globals.len() as u32 + 1, &mut global_section);
    for (name, type_id, initial_i32) in &globals {
        global_section.extend([wasm_value_type(*type_id)?, 1]);
        if let Some(value) = initial_i32 {
            global_section.push(0x41);
            sleb(*value, &mut global_section);
        } else if let Some(default) = analysis.initialization_plan.scalar_default(name) {
            append_wasm_global_default(
                default,
                *type_id,
                types,
                &analysis.named_struct_field_types,
                name,
                &mut global_section,
            )?;
        } else {
            encode_zero(*type_id, &mut global_section)?;
        }
        global_section.push(0x0b);
    }
    global_section.extend([I32, 0, 0x41]);
    sleb(COLLECTION_VIEW_ABI_VERSION, &mut global_section);
    global_section.push(0x0b);
    section(6, global_section, &mut module);

    let exported_globals = globals
        .iter()
        .enumerate()
        .filter(|(_, (name, _, _))| debug_symbols || WEB_HOST_GLOBALS.contains(&name.as_str()))
        .map(|(index, (name, _, _))| (index as u32, name))
        .collect::<Vec<_>>();
    let mut export_section = Vec::new();
    uleb(
        functions
            .iter()
            .filter(|(function, _)| is_host_export(function, reachability_policy))
            .count() as u32
            + exported_globals.len() as u32
            + u32::from(has_memory)
            + 1
            + u32::from(replay_state_type_indices.is_some()) * 3,
        &mut export_section,
    );
    for (index, (function, _)) in functions.iter().enumerate() {
        if !is_host_export(function, reachability_policy) {
            continue;
        }
        string(&crate::host_exports::symbol(function), &mut export_section);
        export_section.push(0);
        uleb((imports.len() + index) as u32, &mut export_section);
    }
    for (index, name) in &exported_globals {
        string(name, &mut export_section);
        export_section.push(3);
        uleb(*index, &mut export_section);
    }
    if has_memory {
        string("memory", &mut export_section);
        export_section.push(2);
        uleb(0, &mut export_section);
    }
    string("__stasis_collection_view_abi_version", &mut export_section);
    export_section.push(3);
    uleb(globals.len() as u32, &mut export_section);
    if replay_state_type_indices.is_some() {
        let replay_state_base = (imports.len() + functions.len()) as u32;
        for (offset, name) in [
            "stasis_replay_state_snapshot_size",
            "stasis_replay_state_snapshot_write",
            "stasis_replay_state_snapshot_restore",
        ]
        .iter()
        .enumerate()
        {
            string(name, &mut export_section);
            export_section.push(0);
            uleb(replay_state_base + offset as u32, &mut export_section);
        }
    }
    section(7, export_section, &mut module);

    let mut code_section = Vec::new();
    uleb(
        functions.len() as u32 + replay_state_function_count + byte_ops.len() as u32,
        &mut code_section,
    );
    // Bodies the encoder expands at call sites: every `@inline` function and
    // every very small one, as in the native emitter.
    let inline_bodies: InlineBodies = functions
        .iter()
        .filter(|(function, _)| function.requires_contract.is_none())
        // A function that returns an array leaves five words; it is always called.
        .filter(|(function, _)| {
            !is_wasm_array_type(
                function.return_type,
                types,
                &analysis.named_struct_field_types,
            )
        })
        .filter_map(|(function, hir)| {
            let weight = hir_weight(&hir.statements);
            (function.inline || weight <= INLINE_AUTO_BODY_WEIGHT).then(|| {
                (
                    function.id,
                    InlineBody {
                        name: function.name.clone(),
                        param_names: function.param_names.clone(),
                        params: function.params.clone(),
                        return_type: function.return_type,
                        statements: hir.statements.clone(),
                        parameter_storage_kinds: Vec::new(),
                        requested: function.inline,
                        weight,
                    },
                )
            })
        })
        .collect();
    for (function, hir) in functions {
        let body = encode_function(
            function,
            hir,
            &analysis.constant_values,
            &global_indices,
            &analysis.global_path_types,
            &memory_bindings,
            &string_literal_memory,
            &struct_collections,
            &struct_scalars,
            &analysis.named_struct_field_types,
            types,
            &import_indices,
            &resolved_extern_import_indices,
            &internal_indices,
            &internal_overloads,
            &resolved_function_indices,
            &signatures,
            &inline_bodies,
            &byte_op_indices,
            &struct_blocks,
        )?;
        uleb(body.len() as u32, &mut code_section);
        code_section.extend(body);
    }
    if let Some(replay_state_plan) = replay_state_plan {
        let body = {
            let mut body = vec![0, 0x41];
            sleb(replay_state_plan.required_bytes as i32, &mut body);
            body.push(0x0b);
            body
        };
        uleb(body.len() as u32, &mut code_section);
        code_section.extend(body);
        let body = encode_replay_state_writer(&replay_state_plan, replay_copy_function)?;
        uleb(body.len() as u32, &mut code_section);
        code_section.extend(body);
        let body = encode_replay_state_restore(&replay_state_plan, replay_copy_function)?;
        uleb(body.len() as u32, &mut code_section);
        code_section.extend(body);
        if replay_copies {
            let body = encode_replay_copy_function();
            uleb(body.len() as u32, &mut code_section);
            code_section.extend(body);
        }
    }
    for op in &byte_ops {
        let body = encode_byte_op(*op, has_memory);
        uleb(body.len() as u32, &mut code_section);
        code_section.extend(body);
    }
    section(10, code_section, &mut module);
    let mut initial_memory = Vec::<(u32, Vec<u8>)>::new();
    for (path, binding) in &memory_bindings {
        if binding.scalar {
            if let Some(value) = initial_i32_for_path(path, analysis) {
                let bytes = match binding.width {
                    1 => vec![value as u8],
                    2 => (value as u16).to_le_bytes().to_vec(),
                    4 => value.to_le_bytes().to_vec(),
                    width => {
                        return Err(format!(
                            "web state field initializer has unsupported width {width}"
                        ))
                    }
                };
                initial_memory.push((binding.offset, bytes));
                continue;
            }
            if let Some(default) = analysis.initialization_plan.scalar_default(path) {
                let bytes = wasm_typed_default_bytes(
                    default,
                    binding.type_id,
                    types,
                    &analysis.named_struct_field_types,
                    path,
                )?;
                initial_memory.push((binding.offset, bytes));
            }
        } else {
            // A path is a struct array's field lane, or an array's own elements.
            let (collection_path, lane_path) =
                collection_lane_default_for_path(path, analysis).unwrap_or((path.as_str(), ""));
            let count = usize::try_from(binding.len)
                .map_err(|_| format!("negative web memory length for '{path}'"))?;
            if let Some(bytes) = analysis.initialization_plan.lane_bytes(
                collection_path,
                lane_path,
                count,
                binding.width as usize,
                |value| {
                    wasm_typed_default_bytes(
                        value,
                        binding.type_id,
                        types,
                        &analysis.named_struct_field_types,
                        path,
                    )
                },
            )? {
                initial_memory.push((binding.offset, bytes));
            }
        }
    }
    initial_memory.sort_by_key(|(offset, _)| *offset);
    let literal_table = if let Some((_, first_binding)) = string_literal_memory.iter().next() {
        let table_offset = first_binding.offset - STRING_LITERAL_HEADER;
        let mut bytes = Vec::new();
        for (handle, binding) in &string_literal_memory {
            while (table_offset as usize + bytes.len()) % 4 != 0 {
                bytes.push(0);
            }
            let expected_offset = table_offset
                .checked_add(
                    u32::try_from(bytes.len())
                        .map_err(|_| "web string literal table exceeds u32 range".to_string())?,
                )
                .and_then(|offset| offset.checked_add(STRING_LITERAL_HEADER))
                .ok_or_else(|| "web string literal table offset overflow".to_string())?;
            if binding.offset != expected_offset {
                return Err(format!(
                    "web string literal table metadata is not contiguous at handle {handle}"
                ));
            }
            let literal = string_literals
                .get(handle)
                .ok_or_else(|| format!("missing web string literal bytes for handle {handle}"))?;
            bytes.extend_from_slice(&binding.byte_len.to_le_bytes());
            bytes.extend_from_slice(&binding.char_len.to_le_bytes());
            bytes.extend_from_slice(literal.as_bytes());
        }
        Some((table_offset, bytes))
    } else {
        None
    };
    let has_literal_table = literal_table
        .as_ref()
        .is_some_and(|(_, bytes)| !bytes.is_empty());
    if !initial_memory.is_empty() || has_literal_table {
        let mut data_section = Vec::new();
        uleb(
            (initial_memory.len() + usize::from(has_literal_table)) as u32,
            &mut data_section,
        );
        for (offset, bytes) in initial_memory {
            data_section.push(0);
            data_section.push(0x41);
            sleb(offset as i32, &mut data_section);
            data_section.push(0x0b);
            uleb(bytes.len() as u32, &mut data_section);
            data_section.extend(bytes);
        }
        if let Some((offset, bytes)) = literal_table.filter(|(_, bytes)| !bytes.is_empty()) {
            data_section.push(0);
            data_section.push(0x41);
            sleb(offset as i32, &mut data_section);
            data_section.push(0x0b);
            uleb(bytes.len() as u32, &mut data_section);
            data_section.extend(bytes);
        }
        section(11, data_section, &mut module);
    }
    let function_names = if debug_symbols {
        let mut names = imports
            .iter()
            .enumerate()
            .map(|(index, (_, symbol, _))| (index as u32, symbol.clone()))
            .collect::<Vec<_>>();
        names.extend(functions.iter().enumerate().map(|(index, (function, _))| {
            (
                (imports.len() + index) as u32,
                format!("{}.{}", function.module_alias, function.name),
            )
        }));
        names
    } else {
        functions
            .iter()
            .enumerate()
            .filter(|(_, (function, _))| is_host_export(function, reachability_policy))
            .map(|(index, (function, _))| ((imports.len() + index) as u32, function.name.clone()))
            .collect()
    };
    append_name_section(&function_names, &mut module);
    let multivalue = wasm_signatures
        .iter()
        .any(|signature| signature.results.len() > 1);
    append_target_features_section(byte_ops.iter().copied(), multivalue, &mut module);
    let imported_symbols = imports.into_iter().map(|(_, symbol, _)| symbol).collect();
    Ok((
        module,
        imported_symbols,
        replay_state_snapshot_supported,
        string_literal_metadata,
        byte_ops.contains(&ByteOp::Copy),
    ))
}

// Writer and restore keep their two parameters in locals 0 and 1; local 2 is the
// element index shared by every lane loop.
const REPLAY_INDEX_LOCAL: u8 = 2;

/// Emit `element` once for a single value, or inside a counted loop for a lane.
fn encode_replay_elements(
    write: &ReplayStateWrite,
    out: &mut Vec<u8>,
    element: impl FnOnce(&mut Vec<u8>) -> Result<(), String>,
) -> Result<(), String> {
    if write.element_count == 1 {
        return element(out);
    }
    let count = i32::try_from(write.element_count)
        .map_err(|_| "web replay state snapshot lane exceeds the Wasm index range".to_string())?;
    out.extend([0x41, 0, 0x21, REPLAY_INDEX_LOCAL, 0x03, 0x40]); // index = 0; loop
    element(out)?;
    out.extend([
        0x20,
        REPLAY_INDEX_LOCAL,
        0x41,
        1,
        0x6a,
        0x22,
        REPLAY_INDEX_LOCAL,
        0x41,
    ]);
    sleb(count, out);
    out.extend([0x49, 0x0d, 0, 0x0b]); // br_if (++index <u count); end
    Ok(())
}

/// Advance the address on the stack to the current lane element.
fn encode_replay_element_offset(
    write: &ReplayStateWrite,
    stride: u32,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    if write.element_count == 1 {
        return Ok(());
    }
    let stride = i32::try_from(stride)
        .map_err(|_| "web replay state snapshot stride exceeds the Wasm range".to_string())?;
    out.extend([0x20, REPLAY_INDEX_LOCAL, 0x41]);
    sleb(stride, out);
    out.extend([0x6c, 0x6a]);
    Ok(())
}

/// Push the state-memory address of the current element of a lane.
fn encode_replay_state_address(
    write: &ReplayStateWrite,
    binding: &MemoryBinding,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let last =
        u64::from(binding.offset) + u64::from(write.element_count - 1) * u64::from(binding.stride);
    if i32::try_from(last).is_err() {
        return Err(
            "web replay state snapshot source address exceeds the Wasm address space".to_string(),
        );
    }
    out.push(0x41);
    sleb(binding.offset as i32, out);
    encode_replay_element_offset(write, binding.stride, out)
}

/// Push the host-buffer address of the current element in the canonical stream.
fn encode_replay_buffer_address(write: &ReplayStateWrite, out: &mut Vec<u8>) -> Result<(), String> {
    let width = replay_storage_width(&write.storage_type).ok_or_else(|| {
        format!(
            "web replay state snapshot does not support storage type '{}'",
            write.storage_type
        )
    })?;
    out.extend([0x20, 0, 0x41]);
    sleb(write.offset as i32, out);
    out.push(0x6a);
    encode_replay_element_offset(write, width, out)
}

fn encode_replay_state_source_value(
    write: &ReplayStateWrite,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    match &write.source {
        ReplayStateSource::Global(index) => {
            out.push(0x23);
            uleb(*index, out);
        }
        ReplayStateSource::Memory(binding) => {
            encode_replay_state_address(write, binding, out)?;
            encode_memory_load(write.type_id, out)?;
        }
    }
    Ok(())
}

fn encode_replay_state_store(storage_type: &str, out: &mut Vec<u8>) -> Result<(), String> {
    let type_id = match storage_type {
        "bool" => TYPE_ID_BOOL,
        "u8" => TYPE_ID_U8,
        "u16" => TYPE_ID_U16,
        "i32" => TYPE_ID_I32,
        "u32" => TYPE_ID_U32,
        "f32" => TYPE_ID_F32,
        "f64" => TYPE_ID_F64,
        other => {
            return Err(format!(
                "web replay state snapshot does not support storage type '{other}'"
            ))
        }
    };
    encode_memory_store(type_id, out)
}

/// One unit of snapshot code: a byte range whose state memory already holds the
/// canonical little-endian stream, or a write that needs a load/store per value.
enum ReplayStep<'a> {
    Copy {
        buffer_offset: u32,
        state_offset: u32,
        bytes: u32,
    },
    Each(&'a ReplayStateWrite),
}

/// Bytes a write covers when its state memory is laid out exactly like the
/// snapshot stream: packed elements whose load and store widths both equal the
/// canonical width. Bools are excluded because snapshots normalize them to 0/1.
fn replay_raw_bytes(write: &ReplayStateWrite) -> Option<u32> {
    let ReplayStateSource::Memory(binding) = &write.source else {
        return None;
    };
    if write.storage_type == "bool" {
        return None;
    }
    let width = replay_storage_width(&write.storage_type)?;
    let access = match write.type_id {
        TYPE_ID_BOOL | TYPE_ID_U8 => 1,
        TYPE_ID_U16 => 2,
        TYPE_ID_F32 => 4,
        TYPE_ID_F64 => 8,
        // Mirrors `encode_memory_load`: other i32-valued types use 32-bit access.
        _ if wasm_value_type(write.type_id).ok()? == I32 => 4,
        _ => return None,
    };
    if access != width || (write.element_count > 1 && binding.stride != width) {
        return None;
    }
    width.checked_mul(write.element_count)
}

/// Group the plan so neighboring raw ranges that are adjacent in both the
/// stream and state memory become one call to the copy helper. Generated code then grows
/// with the number of discontinuities, not with the number of fields.
fn replay_state_steps(plan: &ReplayStateWritePlan) -> Vec<ReplayStep<'_>> {
    let mut steps = Vec::new();
    for write in &plan.writes {
        let (Some(bytes), ReplayStateSource::Memory(binding)) =
            (replay_raw_bytes(write), &write.source)
        else {
            steps.push(ReplayStep::Each(write));
            continue;
        };
        if let Some(ReplayStep::Copy {
            buffer_offset,
            state_offset,
            bytes: run,
        }) = steps.last_mut()
        {
            if *buffer_offset + *run == write.offset && *state_offset + *run == binding.offset {
                *run += bytes;
                continue;
            }
        }
        steps.push(ReplayStep::Copy {
            buffer_offset: write.offset,
            state_offset: binding.offset,
            bytes,
        });
    }
    steps
}

fn replay_state_has_copies(plan: &ReplayStateWritePlan) -> bool {
    replay_state_steps(plan)
        .iter()
        .any(|step| matches!(step, ReplayStep::Copy { .. }))
}

/// `copy(dst, src, len)`: 8-byte unaligned loads and stores, then single bytes.
/// Like the standard library byte copy, it needs no newer Wasm feature, so a
/// snapshot does not raise the browser requirement the way `memory.copy` would.
fn encode_replay_copy_function() -> Vec<u8> {
    let mut body = vec![0];
    for (width, load, store) in [(8u8, 0x29u8, 0x37u8), (1, 0x2d, 0x3a)] {
        body.extend([0x02, 0x40, 0x03, 0x40]); // block; loop
        body.extend([0x20, 2, 0x41, width, 0x49, 0x0d, 1]); // br_if len <u width
        body.extend([0x20, 0, 0x20, 1, load, 0, 0, store, 0, 0]);
        for (local, op) in [(0u8, 0x6au8), (1, 0x6a), (2, 0x6b)] {
            body.extend([0x20, local, 0x41, width, op, 0x21, local]);
        }
        body.extend([0x0c, 0, 0x0b, 0x0b]); // br loop; end; end
    }
    body.push(0x0b);
    body
}

/// Call the copy helper between the host buffer (local 0) and state memory.
fn encode_replay_copy(
    buffer_offset: u32,
    state_offset: u32,
    bytes: u32,
    to_buffer: bool,
    copy_function: u32,
    out: &mut Vec<u8>,
) {
    let buffer = |out: &mut Vec<u8>| {
        out.extend([0x20, 0, 0x41]);
        sleb(buffer_offset as i32, out);
        out.push(0x6a);
    };
    let state = |out: &mut Vec<u8>| {
        out.push(0x41);
        sleb(state_offset as i32, out);
    };
    if to_buffer {
        buffer(out);
        state(out);
    } else {
        state(out);
        buffer(out);
    }
    out.push(0x41);
    sleb(bytes as i32, out);
    out.push(0x10);
    uleb(copy_function, out);
}

fn encode_replay_state_writer(
    plan: &ReplayStateWritePlan,
    copy_function: u32,
) -> Result<Vec<u8>, String> {
    if plan.required_bytes == 0 {
        return Ok(vec![0, 0x41, 0, 0x0b]);
    }
    let required = i32::try_from(plan.required_bytes).map_err(|_| {
        "web replay state snapshot exceeds the 32-bit Wasm return-value range".to_string()
    })?;
    let failure = -required;
    let mut body = vec![1, 1, I32];

    // Check all preconditions before reading or writing any state.  This keeps a
    // short output buffer and an out-of-bounds destination atomic from the host's
    // point of view: the function returns -required without partial output.
    body.extend([0x20, 1, 0x41]);
    sleb(required, &mut body);
    body.push(0x48); // i32.lt_s: capacity < required
    body.extend([0x04, 0x40, 0x41]);
    sleb(failure, &mut body);
    body.extend([0x0f, 0x0b]);

    body.extend([0x20, 0, 0x41, 0x00, 0x48]); // out_offset < 0
    body.extend([0x04, 0x40, 0x41]);
    sleb(failure, &mut body);
    body.extend([0x0f, 0x0b]);

    body.extend([0x20, 0, 0x41]);
    sleb(required, &mut body);
    body.extend([0x6a, 0x20, 0, 0x49]); // out + required wrapped below out
    body.extend([0x04, 0x40, 0x41]);
    sleb(failure, &mut body);
    body.extend([0x0f, 0x0b]);

    body.extend([0x20, 0, 0x41]);
    sleb(required, &mut body);
    body.extend([0x6a, 0xad, 0x3f, 0x00, 0xad, 0x42, 0x10, 0x86, 0x56]);
    // u64(out + required) > (u64(memory.size()) << 16). Widening before
    // shifting keeps the bound correct at Wasm's 65,536-page limit.
    body.extend([0x04, 0x40, 0x41]);
    sleb(failure, &mut body);
    body.extend([0x0f, 0x0b]);

    for step in replay_state_steps(plan) {
        let write = match step {
            ReplayStep::Copy {
                buffer_offset,
                state_offset,
                bytes,
            } => {
                encode_replay_copy(
                    buffer_offset,
                    state_offset,
                    bytes,
                    true,
                    copy_function,
                    &mut body,
                );
                continue;
            }
            ReplayStep::Each(write) => write,
        };
        encode_replay_elements(write, &mut body, |body| {
            encode_replay_buffer_address(write, body)?;
            encode_replay_state_source_value(write, body)?;
            if write.storage_type == "bool" {
                body.extend([0x41, 0x00, 0x47]); // normalize every non-zero bool to 1
            }
            encode_replay_state_store(&write.storage_type, body)
        })?;
    }
    body.push(0x41);
    sleb(required, &mut body);
    body.push(0x0b);
    Ok(body)
}

fn encode_replay_state_restore_preflight(required: i32, failure: i32, body: &mut Vec<u8>) {
    // A restore consumes an exact snapshot.  Keep every check before the first
    // state store so malformed input is atomic from the host's point of view.
    body.extend([0x20, 1, 0x41]);
    sleb(required, body);
    body.push(0x47); // bytes != required
    body.extend([0x04, 0x40, 0x41]);
    sleb(failure, body);
    body.extend([0x0f, 0x0b]);

    body.extend([0x20, 0, 0x41, 0x00, 0x48]); // input < 0
    body.extend([0x04, 0x40, 0x41]);
    sleb(failure, body);
    body.extend([0x0f, 0x0b]);

    body.extend([0x20, 0, 0x41]);
    sleb(required, body);
    body.extend([0x6a, 0x20, 0, 0x49]); // input + required wrapped below input
    body.extend([0x04, 0x40, 0x41]);
    sleb(failure, body);
    body.extend([0x0f, 0x0b]);

    body.extend([0x20, 0, 0x41]);
    sleb(required, body);
    body.extend([0x6a, 0xad, 0x3f, 0x00, 0xad, 0x42, 0x10, 0x86, 0x56]);
    // u64(input + required) > (u64(memory.size()) << 16).
    body.extend([0x04, 0x40, 0x41]);
    sleb(failure, body);
    body.extend([0x0f, 0x0b]);
}

fn encode_replay_state_input_value(
    write: &ReplayStateWrite,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    encode_replay_buffer_address(write, out)?;
    encode_memory_load(write.type_id, out)?;
    if write.storage_type == "bool" {
        out.extend([0x41, 0x00, 0x47]); // normalize every non-zero bool to 1
    }
    Ok(())
}

fn encode_replay_state_restore(
    plan: &ReplayStateWritePlan,
    copy_function: u32,
) -> Result<Vec<u8>, String> {
    // There is no memory section for a zero-byte state.  Preserve the exact
    // byte-count contract without inspecting an otherwise irrelevant pointer.
    if plan.required_bytes == 0 {
        return Ok(vec![
            0, 0x20, 1, 0x45, 0x04, 0x7f, 0x41, 0, 0x05, 0x41, 0x7f, 0x0b, 0x0b,
        ]);
    }
    let required = i32::try_from(plan.required_bytes).map_err(|_| {
        "web replay state snapshot exceeds the 32-bit Wasm return-value range".to_string()
    })?;
    let failure = -required;
    let mut body = vec![1, 1, I32];
    encode_replay_state_restore_preflight(required, failure, &mut body);

    // Decode the canonical fixed little-endian stream into the original
    // global or memory lane. Every represented value is overwritten, so no
    // clearing pass is needed. Raw ranges copy bytes, which preserves f32/f64
    // bit patterns; only bool is normalized to its canonical 0/1 representation.
    for step in replay_state_steps(plan) {
        let write = match step {
            ReplayStep::Copy {
                buffer_offset,
                state_offset,
                bytes,
            } => {
                encode_replay_copy(
                    buffer_offset,
                    state_offset,
                    bytes,
                    false,
                    copy_function,
                    &mut body,
                );
                continue;
            }
            ReplayStep::Each(write) => write,
        };
        encode_replay_elements(write, &mut body, |body| {
            match &write.source {
                ReplayStateSource::Global(index) => {
                    encode_replay_state_input_value(write, body)?;
                    body.push(0x24);
                    uleb(*index, body);
                }
                ReplayStateSource::Memory(binding) => {
                    encode_replay_state_address(write, binding, body)?;
                    encode_replay_state_input_value(write, body)?;
                    encode_memory_store(write.type_id, body)?;
                }
            }
            Ok(())
        })?;
    }
    body.push(0x41);
    sleb(required, &mut body);
    body.push(0x0b);
    Ok(body)
}

fn collect_calls(
    statements: &[SimpleStmt],
    out: &mut BTreeSet<String>,
    resolved_call_names: &mut BTreeSet<String>,
    resolved_extern_calls: &mut BTreeSet<ExternCallIdentity>,
) {
    fn expression(
        value: &SimpleExpr,
        out: &mut BTreeSet<String>,
        resolved_call_names: &mut BTreeSet<String>,
        resolved_extern_calls: &mut BTreeSet<ExternCallIdentity>,
    ) {
        match value {
            SimpleExpr::Call {
                target,
                args,
                resolved_target,
                ..
            } => {
                if asset_path_call(target, args).is_none() {
                    out.insert(target.clone());
                }
                if resolved_target.is_some() {
                    resolved_call_names.insert(target.clone());
                }
                if let Some(ResolvedCallTarget::Extern(identity)) = resolved_target {
                    resolved_extern_calls.insert(identity.clone());
                }
                for arg in args {
                    expression(arg, out, resolved_call_names, resolved_extern_calls);
                }
            }
            SimpleExpr::Unary { operand, .. } => {
                expression(operand, out, resolved_call_names, resolved_extern_calls)
            }
            SimpleExpr::Binary { lhs, rhs, .. } => {
                expression(lhs, out, resolved_call_names, resolved_extern_calls);
                expression(rhs, out, resolved_call_names, resolved_extern_calls);
            }
            SimpleExpr::Condition(condition) => {
                condition_calls(condition, out, resolved_call_names, resolved_extern_calls)
            }
            SimpleExpr::IndexedPath {
                index,
                nested_index,
                ..
            } => {
                expression(index, out, resolved_call_names, resolved_extern_calls);
                if let Some(nested_index) = nested_index {
                    expression(
                        nested_index,
                        out,
                        resolved_call_names,
                        resolved_extern_calls,
                    );
                }
            }
            _ => {}
        }
    }
    fn condition_calls(
        value: &SimpleCondition,
        out: &mut BTreeSet<String>,
        resolved_call_names: &mut BTreeSet<String>,
        resolved_extern_calls: &mut BTreeSet<ExternCallIdentity>,
    ) {
        match value {
            SimpleCondition::Comparison { lhs, rhs, .. } => {
                expression(lhs, out, resolved_call_names, resolved_extern_calls);
                expression(rhs, out, resolved_call_names, resolved_extern_calls);
            }
            SimpleCondition::Expr(value) => {
                expression(value, out, resolved_call_names, resolved_extern_calls)
            }
            SimpleCondition::And(lhs, rhs) | SimpleCondition::Or(lhs, rhs) => {
                condition_calls(lhs, out, resolved_call_names, resolved_extern_calls);
                condition_calls(rhs, out, resolved_call_names, resolved_extern_calls);
            }
            SimpleCondition::Not(value) => {
                condition_calls(value, out, resolved_call_names, resolved_extern_calls)
            }
        }
    }

    fn target(
        value: &AssignTarget,
        out: &mut BTreeSet<String>,
        resolved_call_names: &mut BTreeSet<String>,
        resolved_extern_calls: &mut BTreeSet<ExternCallIdentity>,
    ) {
        if let AssignTarget::IndexedPath {
            index,
            nested_index,
            ..
        } = value
        {
            expression(index, out, resolved_call_names, resolved_extern_calls);
            if let Some(nested_index) = nested_index {
                expression(
                    nested_index,
                    out,
                    resolved_call_names,
                    resolved_extern_calls,
                );
            }
        }
    }
    for statement in statements {
        match statement {
            SimpleStmt::Let {
                expression: value, ..
            }
            | SimpleStmt::Expr(value)
            | SimpleStmt::Return(value) => {
                expression(value, out, resolved_call_names, resolved_extern_calls)
            }
            SimpleStmt::Assign {
                target: assign_target,
                expression: value,
                ..
            } => {
                target(
                    assign_target,
                    out,
                    resolved_call_names,
                    resolved_extern_calls,
                );
                expression(value, out, resolved_call_names, resolved_extern_calls);
            }
            SimpleStmt::Convert {
                target: assign_target,
                source,
                ..
            } => {
                target(
                    assign_target,
                    out,
                    resolved_call_names,
                    resolved_extern_calls,
                );
                expression(source, out, resolved_call_names, resolved_extern_calls);
            }
            SimpleStmt::If {
                condition,
                then_statements,
                else_statements,
            } => {
                condition_calls(condition, out, resolved_call_names, resolved_extern_calls);
                collect_calls(
                    then_statements,
                    out,
                    resolved_call_names,
                    resolved_extern_calls,
                );
                if let Some(values) = else_statements {
                    collect_calls(values, out, resolved_call_names, resolved_extern_calls);
                }
            }
            SimpleStmt::For {
                init,
                condition,
                step,
                body_statements,
            } => {
                collect_calls(
                    std::slice::from_ref(init),
                    out,
                    resolved_call_names,
                    resolved_extern_calls,
                );
                condition_calls(condition, out, resolved_call_names, resolved_extern_calls);
                collect_calls(
                    std::slice::from_ref(step),
                    out,
                    resolved_call_names,
                    resolved_extern_calls,
                );
                collect_calls(
                    body_statements,
                    out,
                    resolved_call_names,
                    resolved_extern_calls,
                );
            }
            SimpleStmt::Foreach {
                body_statements, ..
            } => collect_calls(
                body_statements,
                out,
                resolved_call_names,
                resolved_extern_calls,
            ),
            SimpleStmt::Noop | SimpleStmt::Continue | SimpleStmt::ReturnVoid => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_function(
    function: &FunctionMeta,
    hir: &FunctionHIR,
    constants: &BTreeMap<String, ConstantValue>,
    globals: &BTreeMap<String, u32>,
    global_types: &BTreeMap<String, TypeId>,
    memory: &BTreeMap<String, MemoryBinding>,
    string_literal_memory: &BTreeMap<i32, StringLiteralMemoryBinding>,
    struct_collections: &BTreeMap<String, StructCollectionBinding>,
    struct_scalars: &BTreeMap<String, StructScalarBinding>,
    named_structs: &crate::backend::compile_analysis::NamedStructFieldTypeMap,
    types: &TypeTable,
    imports: &BTreeMap<String, u32>,
    resolved_extern_import_indices: &BTreeMap<ExternCallIdentity, u32>,
    internals: &BTreeMap<String, u32>,
    internal_overloads: &BTreeMap<String, Vec<u32>>,
    resolved_function_indices: &BTreeMap<FunctionId, u32>,
    signatures: &[Signature],
    inline_bodies: &InlineBodies,
    byte_ops: &BTreeMap<ByteOp, u32>,
    struct_blocks: &crate::backend::state_blocks::StructBlocks,
) -> Result<Vec<u8>, String> {
    crate::backend::compile_analysis::validate_owned_local_fixed_array_contract(hir, types)?;
    let mut local_declarations = Vec::new();
    collect_locals(&hir.statements, &mut local_declarations)?;
    let mut locals = BTreeMap::new();
    let mut declaration_bindings = BTreeMap::new();
    let mut local_types = Vec::new();
    let mut physical_cursor = 0u32;
    for (name, type_id) in function.param_names.iter().zip(function.params.iter()) {
        let struct_view =
            is_wasm_struct_view_type(*type_id, types, named_structs).then_some(StructViewBinding {
                index: physical_cursor + 1,
                len: physical_cursor + 2,
            });
        locals.insert(
            name.clone(),
            LocalBinding {
                index: physical_cursor,
                type_id: *type_id,
                struct_view,
                owned_fixed: None,
            },
        );
        physical_cursor += param_words(*type_id, types, named_structs);
    }
    bind_declared_locals(
        &local_declarations,
        &mut physical_cursor,
        &mut local_types,
        &mut declaration_bindings,
        types,
        named_structs,
    )?;
    let scratch = ScratchLocals::starting_at(physical_cursor);
    local_types.extend(ScratchLocals::TYPES);
    let inline_state = WasmInlineState {
        bodies: inline_bodies,
        first_extra_local: physical_cursor + ScratchLocals::TYPES.len() as u32,
        extra_locals: RefCell::new(Vec::new()),
        remaining_auto_weight: Cell::new(INLINE_AUTO_FUNCTION_BUDGET),
    };
    let range_facts = RangeFacts::analyze(
        &hir.statements,
        function
            .param_names
            .iter()
            .map(String::as_str)
            .zip(function.params.iter().copied()),
        &|name| web_range_named_value(name, constants, memory, struct_collections),
        &|struct_type, field| struct_field_capacity(types, named_structs, struct_type, field),
    );
    let mut code = Vec::new();
    let mut context = EncodeContext {
        struct_blocks,
        locals,
        declaration_bindings: &declaration_bindings,
        globals,
        global_types,
        memory,
        string_literal_memory,
        struct_collections,
        struct_scalars,
        named_structs,
        types,
        constants,
        imports,
        resolved_extern_import_indices,
        internals,
        internal_overloads,
        resolved_function_indices,
        signatures,
        return_type: function.return_type,
        scratch,
        foreach: BTreeMap::new(),
        continue_depth: None,
        return_depth: None,
        inline: &inline_state,
        inline_stack: vec![function.id],
        range_facts: &range_facts,
        byte_ops,
    };
    encode_statements(&hir.statements, &mut context, &mut code)?;
    // Structured statements use void block types, so only a direct return proves that
    // the function end does not need its declared result on the operand stack.
    if function.return_type != TYPE_ID_VOID && !ends_with_explicit_return(&hir.statements) {
        if is_wasm_array_type(function.return_type, types, named_structs) {
            code.extend([0x41, 0].repeat(ARRAY_WORDS as usize));
        } else {
            encode_zero(function.return_type, &mut code)?;
        }
    }
    // Expansions add their locals while the code is encoded, so the local
    // declarations are written once the code is complete.
    local_types.extend(inline_state.extra_locals.borrow().iter().copied());
    let mut body = Vec::new();
    encode_local_declarations(&local_types, &mut body);
    body.extend(code);
    body.push(0x0b);
    Ok(body)
}

/// Gives each declared local its Wasm slots: one for a scalar, three for a
/// struct view, and one per element after the handle for an owned fixed array.
fn bind_declared_locals(
    declarations: &[LocalDeclaration],
    physical_cursor: &mut u32,
    local_types: &mut Vec<u8>,
    bindings: &mut BTreeMap<usize, LocalBinding>,
    types: &TypeTable,
    named_structs: &crate::backend::compile_analysis::NamedStructFieldTypeMap,
) -> Result<(), String> {
    for declaration in declarations {
        let LocalDeclaration {
            key,
            name,
            type_id,
            default_initialized,
        } = declaration;
        let owned_fixed = if *default_initialized
            && types.type_info(*type_id).map(|info| info.category) == Some(TypeCategory::ArrayFixed)
            && !is_wasm_struct_view_type(*type_id, types, named_structs)
        {
            let element_type = types
                .indexed_element_type_id(*type_id)
                .ok_or_else(|| format!("web local fixed array '{name}' has no element type"))?;
            wasm_value_type(element_type)?;
            let len = types.fixed_collection_len(*type_id).ok_or_else(|| {
                format!("web local fixed array '{name}' has no declared capacity")
            })?;
            let len = u32::try_from(len)
                .map_err(|_| format!("web local fixed array '{name}' has invalid capacity"))?;
            Some(OwnedFixedArrayBinding {
                element_start: *physical_cursor + 1,
                element_type,
                len,
            })
        } else {
            None
        };
        let struct_view =
            is_wasm_struct_view_type(*type_id, types, named_structs).then_some(StructViewBinding {
                index: *physical_cursor + 1,
                len: *physical_cursor + 2,
            });
        bindings.insert(
            *key,
            LocalBinding {
                index: *physical_cursor,
                type_id: *type_id,
                struct_view,
                owned_fixed,
            },
        );
        let array_words = owned_fixed.is_none()
            && struct_view.is_none()
            && is_wasm_array_type(*type_id, types, named_structs);
        if struct_view.is_some() {
            local_types.extend([I32, I32, I32]);
        } else if array_words {
            local_types.extend([I32; ARRAY_WORDS as usize]);
        } else {
            local_types.push(wasm_value_type(*type_id)?);
            if let Some(owned) = owned_fixed {
                for _ in 0..owned.len {
                    local_types.push(wasm_value_type(owned.element_type)?);
                }
            }
        }
        *physical_cursor += if struct_view.is_some() {
            3
        } else if array_words {
            ARRAY_WORDS
        } else {
            1
        };
        if let Some(owned) = owned_fixed {
            *physical_cursor = physical_cursor
                .checked_add(owned.len)
                .ok_or_else(|| "web local fixed-array count overflow".to_string())?;
        }
    }
    Ok(())
}

/// Temporaries one body uses while it encodes a single statement or
/// expression. An expanded body gets its own set, so it cannot overwrite a
/// value its caller is holding across the call site.
#[derive(Clone, Copy)]
struct ScratchLocals {
    scratch_index: u32,
    saved_address: u32,
    scratch_i32: u32,
    scratch_i32_b: u32,
    scratch_i32_c: u32,
    scratch_f32: u32,
    scratch_f64: u32,
    saved_view_owner: u32,
    saved_view_start: u32,
    saved_view_len: u32,
    saved_owned_index: u32,
    nested_outer_index: u32,
    nested_inner_index: u32,
    nested_value_i32: u32,
    nested_value_f32: u32,
    nested_value_f64: u32,
    /// Held only between the last argument and the result of an enum intrinsic.
    enum_value: u32,
    enum_fallback: u32,
}

impl ScratchLocals {
    const TYPES: [u8; 18] = [
        I32, I32, I32, I32, I32, F32, F64, I32, I32, I32, I32, I32, I32, I32, F32, F64, I32, I32,
    ];

    fn starting_at(first: u32) -> Self {
        Self {
            scratch_index: first,
            saved_address: first + 1,
            scratch_i32: first + 2,
            scratch_i32_b: first + 3,
            scratch_i32_c: first + 4,
            scratch_f32: first + 5,
            scratch_f64: first + 6,
            saved_view_owner: first + 7,
            saved_view_start: first + 8,
            saved_view_len: first + 9,
            saved_owned_index: first + 10,
            nested_outer_index: first + 11,
            nested_inner_index: first + 12,
            nested_value_i32: first + 13,
            nested_value_f32: first + 14,
            nested_value_f64: first + 15,
            enum_value: first + 16,
            enum_fallback: first + 17,
        }
    }
}

/// What one emitted function shares across its expansions.
struct WasmInlineState<'a> {
    bodies: &'a InlineBodies,
    /// Index of the first local an expansion may add.
    first_extra_local: u32,
    /// Value types of the locals expansions have added so far.
    extra_locals: RefCell<Vec<u8>>,
    remaining_auto_weight: Cell<usize>,
}

impl WasmInlineState<'_> {
    /// Adds locals of the given value types and returns the index of the first.
    fn add_locals(&self, value_types: &[u8]) -> Result<u32, String> {
        let mut extra = self.extra_locals.borrow_mut();
        let first = u32::try_from(extra.len())
            .ok()
            .and_then(|count| self.first_extra_local.checked_add(count))
            .ok_or_else(|| "web local count overflow".to_string())?;
        extra.extend_from_slice(value_types);
        Ok(first)
    }
}

fn encode_local_declarations(types: &[u8], out: &mut Vec<u8>) {
    let mut runs = Vec::new();
    for &value_type in types {
        if let Some((count, previous)) = runs.last_mut() {
            if *previous == value_type {
                *count += 1;
                continue;
            }
        }
        runs.push((1u32, value_type));
    }
    uleb(runs.len() as u32, out);
    for (count, value_type) in runs {
        uleb(count, out);
        out.push(value_type);
    }
}

fn ends_with_explicit_return(statements: &[SimpleStmt]) -> bool {
    matches!(
        statements.last(),
        Some(SimpleStmt::Return(_) | SimpleStmt::ReturnVoid)
    )
}

#[derive(Debug, Clone)]
struct LocalDeclaration {
    key: usize,
    name: String,
    type_id: TypeId,
    default_initialized: bool,
}

// This key identifies an immutable HIR node only while encode_function holds its borrow;
// local slots are assigned from traversal order in LocalDeclaration, never from key order.
fn local_declaration_key(statement: &SimpleStmt) -> usize {
    statement as *const SimpleStmt as usize
}

fn collect_locals(
    statements: &[SimpleStmt],
    out: &mut Vec<LocalDeclaration>,
) -> Result<(), String> {
    for statement in statements {
        match statement {
            SimpleStmt::Let {
                name,
                type_id,
                expression,
            } => {
                let type_id = type_id.ok_or_else(|| {
                    format!("web backend requires an explicit type for local '{name}'")
                })?;
                wasm_value_type(type_id)?;
                let default_initialized =
                    matches!(expression, SimpleExpr::DefaultValue(value) if *value == type_id);
                collect_local(
                    local_declaration_key(statement),
                    name,
                    type_id,
                    default_initialized,
                    out,
                )?;
            }
            SimpleStmt::If {
                then_statements,
                else_statements,
                ..
            } => {
                collect_locals(then_statements, out)?;
                if let Some(values) = else_statements {
                    collect_locals(values, out)?;
                }
            }
            SimpleStmt::For {
                init,
                step,
                body_statements,
                ..
            } => {
                collect_locals(std::slice::from_ref(init), out)?;
                collect_locals(std::slice::from_ref(step), out)?;
                collect_locals(body_statements, out)?;
            }
            SimpleStmt::Foreach {
                item_name,
                index_name,
                body_statements,
                ..
            } => {
                let index_name = foreach_index_name(item_name, index_name.as_deref());
                collect_local(
                    local_declaration_key(statement),
                    &index_name,
                    TYPE_ID_I32,
                    false,
                    out,
                )?;
                collect_locals(body_statements, out)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn collect_local(
    key: usize,
    name: &str,
    type_id: TypeId,
    default_initialized: bool,
    out: &mut Vec<LocalDeclaration>,
) -> Result<(), String> {
    if out.iter().any(|declaration| declaration.key == key) {
        return Err(format!(
            "duplicate Wasm local declaration identity for '{name}'"
        ));
    }
    out.push(LocalDeclaration {
        key,
        name: name.to_string(),
        type_id,
        default_initialized,
    });
    Ok(())
}

#[derive(Clone)]
struct EncodeContext<'a> {
    struct_blocks: &'a crate::backend::state_blocks::StructBlocks,
    /// Function index of each generated bulk byte operation.
    byte_ops: &'a BTreeMap<ByteOp, u32>,
    locals: BTreeMap<String, LocalBinding>,
    declaration_bindings: &'a BTreeMap<usize, LocalBinding>,
    globals: &'a BTreeMap<String, u32>,
    global_types: &'a BTreeMap<String, TypeId>,
    memory: &'a BTreeMap<String, MemoryBinding>,
    string_literal_memory: &'a BTreeMap<i32, StringLiteralMemoryBinding>,
    struct_collections: &'a BTreeMap<String, StructCollectionBinding>,
    struct_scalars: &'a BTreeMap<String, StructScalarBinding>,
    named_structs: &'a crate::backend::compile_analysis::NamedStructFieldTypeMap,
    types: &'a TypeTable,
    constants: &'a BTreeMap<String, ConstantValue>,
    imports: &'a BTreeMap<String, u32>,
    resolved_extern_import_indices: &'a BTreeMap<ExternCallIdentity, u32>,
    internals: &'a BTreeMap<String, u32>,
    internal_overloads: &'a BTreeMap<String, Vec<u32>>,
    resolved_function_indices: &'a BTreeMap<FunctionId, u32>,
    signatures: &'a [Signature],
    return_type: TypeId,
    scratch: ScratchLocals,
    foreach: BTreeMap<String, WebForeachBinding>,
    continue_depth: Option<u32>,
    /// Inside an expanded body: how many blocks a `return` must leave to reach
    /// the end of the expansion. `None` in the function's own body.
    return_depth: Option<u32>,
    inline: &'a WasmInlineState<'a>,
    /// The function being emitted and the bodies being expanded into it.
    inline_stack: Vec<FunctionId>,
    /// Index ranges proven over the body being encoded (the function's own,
    /// or the expanded body's), keyed by HIR node identity.
    range_facts: &'a RangeFacts,
}

impl std::ops::Deref for EncodeContext<'_> {
    type Target = ScratchLocals;

    fn deref(&self) -> &ScratchLocals {
        &self.scratch
    }
}

/// `depth` after entering `blocks` more enclosing Wasm blocks.
fn deeper(depth: Option<u32>, blocks: u32) -> Result<Option<u32>, String> {
    depth
        .map(|depth| {
            depth
                .checked_add(blocks)
                .ok_or_else(|| "web control-flow nesting exceeds branch depth limits".to_string())
        })
        .transpose()
}

fn nested_control_context<'a>(context: &EncodeContext<'a>) -> Result<EncodeContext<'a>, String> {
    let mut nested = context.clone();
    nested.continue_depth = deeper(context.continue_depth, 1)?;
    nested.return_depth = deeper(context.return_depth, 1)?;
    Ok(nested)
}

/// The body of a `for` or `foreach`: inside the exit block, the loop and the
/// block a `continue` leaves.
fn loop_body_context<'a>(context: &EncodeContext<'a>) -> Result<EncodeContext<'a>, String> {
    let mut nested = context.clone();
    nested.continue_depth = Some(0);
    nested.return_depth = deeper(context.return_depth, 3)?;
    Ok(nested)
}

#[derive(Debug, Clone)]
struct WebForeachBinding {
    collection_path: String,
    index_name: String,
}

fn foreach_index_name(item_name: &str, index_name: Option<&str>) -> String {
    index_name
        .map(str::to_string)
        .unwrap_or_else(|| format!("__web_foreach_index_{item_name}"))
}

#[derive(Debug, Clone, Copy)]
struct LocalBinding {
    index: u32,
    type_id: TypeId,
    struct_view: Option<StructViewBinding>,
    owned_fixed: Option<OwnedFixedArrayBinding>,
}

#[derive(Debug, Clone, Copy)]
struct OwnedFixedArrayBinding {
    element_start: u32,
    element_type: TypeId,
    len: u32,
}

#[derive(Debug, Clone, Copy)]
struct StructViewBinding {
    index: u32,
    len: u32,
}

fn set_struct_view_locals(base: u32, view: StructViewBinding, out: &mut Vec<u8>) {
    for index in [view.len, view.index, base] {
        out.push(0x21);
        uleb(index, out);
    }
}

fn require_same_struct_type(expected: TypeId, actual: TypeId, context: &str) -> Result<(), String> {
    if expected == actual {
        Ok(())
    } else {
        Err(format!(
            "web {context} struct type mismatch: expected {expected}, found {actual}"
        ))
    }
}

fn encode_statements(
    statements: &[SimpleStmt],
    context: &mut EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    for statement in statements {
        match statement {
            SimpleStmt::Noop => {}
            SimpleStmt::Let {
                name, expression, ..
            } => {
                let binding = context
                    .declaration_bindings
                    .get(&local_declaration_key(statement))
                    .copied()
                    .ok_or_else(|| format!("web local '{name}' has no allocated declaration"))?;
                if let Some(owned) = binding.owned_fixed {
                    if !matches!(expression, SimpleExpr::DefaultValue(value) if *value == binding.type_id)
                    {
                        return Err(format!(
                            "web owned local fixed array '{name}' requires its default initializer"
                        ));
                    }
                    out.extend([0x41, 0x00, 0x21]);
                    uleb(binding.index, out);
                    for offset in 0..owned.len {
                        encode_zero(owned.element_type, out)?;
                        out.push(0x21);
                        uleb(owned.element_start + offset, out);
                    }
                    context.locals.insert(name.clone(), binding);
                    continue;
                }
                if let Some(view) = binding.struct_view {
                    let value_type = if is_named_struct_array_type(
                        binding.type_id,
                        context.types,
                        context.named_structs,
                    ) {
                        let value_type =
                            encode_named_struct_array_view_expr(expression, context, out)?;
                        if !context
                            .types
                            .is_argument_compatible_with_param(value_type, binding.type_id)
                        {
                            return Err(format!(
                                "web local initializer struct-array type mismatch: expected {}, found {value_type}",
                                binding.type_id
                            ));
                        }
                        value_type
                    } else {
                        encode_struct_view_expr(expression, context, out)?
                    };
                    if !is_named_struct_array_type(
                        binding.type_id,
                        context.types,
                        context.named_structs,
                    ) {
                        require_same_struct_type(binding.type_id, value_type, "local initializer")?;
                    }
                    set_struct_view_locals(binding.index, view, out);
                    context.locals.insert(name.clone(), binding);
                    continue;
                }
                if array_local(&binding, context) {
                    let value_type = encode_array_words(expression, binding.type_id, context, out)?;
                    if !context
                        .types
                        .is_argument_compatible_with_param(value_type, binding.type_id)
                    {
                        return Err(format!(
                            "web local '{name}' array type mismatch: expected {}, found {value_type}",
                            binding.type_id
                        ));
                    }
                    set_array_words(binding.index, out);
                    context.locals.insert(name.clone(), binding);
                    continue;
                }
                let value_type = encode_expr_as(expression, Some(binding.type_id), context, out)?;
                require_same_type(binding.type_id, value_type, "local initializer")?;
                out.push(0x21);
                uleb(binding.index, out);
                context.locals.insert(name.clone(), binding);
            }
            SimpleStmt::Assign {
                target,
                op,
                expression,
            } => {
                if *op == AssignOp::Set {
                    if let AssignTarget::IndexedPath {
                        collection_path,
                        index,
                        suffix,
                        ..
                    } = target
                    {
                        if suffix.is_empty()
                            && context.struct_collections.contains_key(collection_path)
                        {
                            encode_struct_collection_copy(
                                collection_path,
                                index,
                                expression,
                                context,
                                out,
                            )?;
                            continue;
                        }
                        if suffix.is_empty()
                            && local_named_struct_array_binding(context, collection_path)?.is_some()
                        {
                            encode_local_struct_collection_copy(
                                collection_path,
                                index,
                                expression,
                                context,
                                out,
                            )?;
                            continue;
                        }
                        if suffix.is_empty()
                            && receiver_struct_array(collection_path, context)?.is_some()
                        {
                            encode_receiver_struct_collection_copy(
                                collection_path,
                                index,
                                expression,
                                context,
                                out,
                            )?;
                            continue;
                        }
                    }
                }
                if let AssignTarget::Local(name) = target {
                    if *op != AssignOp::Set
                        && context.locals.get(name).is_some_and(|binding| {
                            is_named_struct_array_type(
                                binding.type_id,
                                context.types,
                                context.named_structs,
                            )
                        })
                    {
                        return Err(format!(
                            "array of structs '{name}' only supports '=' assignment"
                        ));
                    }
                }
                if encode_struct_view_copy(target, *op, expression, context, out)? {
                    continue;
                }
                if *op != AssignOp::Set
                    && encode_owned_fixed_array_compound_assignment(
                        target, *op, expression, context, out,
                    )?
                {
                    continue;
                }
                if *op != AssignOp::Set
                    && encode_receiver_array_compound_assignment(
                        target, *op, expression, context, out,
                    )?
                {
                    continue;
                }
                let target_type = target_type(target, context)?;
                if *op == AssignOp::Set
                    && is_wasm_struct_view_type(target_type, context.types, context.named_structs)
                {
                    let AssignTarget::Local(name) = target else {
                        return Err(
                            "web struct views can only be assigned to local bindings".to_string()
                        );
                    };
                    let binding = local_binding(context, name)?;
                    let view = binding.struct_view.ok_or_else(|| {
                        format!("web struct local '{name}' is missing view storage")
                    })?;
                    if is_named_struct_array_type(target_type, context.types, context.named_structs)
                        && context
                            .foreach
                            .values()
                            .any(|walk| walk.collection_path == *name)
                    {
                        return Err(format!(
                            "cannot assign to '{name}' inside a foreach over it"
                        ));
                    }
                    let value_type = if is_named_struct_array_type(
                        target_type,
                        context.types,
                        context.named_structs,
                    ) {
                        let value_type =
                            encode_named_struct_array_view_expr(expression, context, out)?;
                        if !context
                            .types
                            .is_argument_compatible_with_param(value_type, target_type)
                        {
                            return Err(format!(
                                "web assignment struct-array type mismatch: expected {target_type}, found {value_type}"
                            ));
                        }
                        value_type
                    } else {
                        encode_struct_view_expr(expression, context, out)?
                    };
                    if !is_named_struct_array_type(
                        target_type,
                        context.types,
                        context.named_structs,
                    ) {
                        require_same_struct_type(target_type, value_type, "assignment")?;
                    }
                    set_struct_view_locals(binding.index, view, out);
                    continue;
                }
                if let AssignTarget::Local(name) = target {
                    if let Some(binding) = context
                        .locals
                        .get(name)
                        .copied()
                        .filter(|binding| array_local(binding, context))
                    {
                        if *op != AssignOp::Set {
                            return Err(format!("web array '{name}' supports only '='"));
                        }
                        encode_array_words(expression, binding.type_id, context, out)?;
                        set_array_words(binding.index, out);
                        continue;
                    }
                }
                if *op != AssignOp::Set {
                    encode_target_get(target, context, out)?;
                }
                let value_type = encode_expr_as(expression, Some(target_type), context, out)?;
                require_same_type(target_type, value_type, "assignment")?;
                if *op != AssignOp::Set {
                    encode_arithmetic(*op, target_type, context.types, out)?;
                }
                encode_target_set(target, context, out)?;
            }
            SimpleStmt::Expr(expression) => {
                encode_expr(expression, context, out)?;
                if expression_returns_value(expression, context)? {
                    out.push(0x1a);
                }
            }
            SimpleStmt::Return(expression) => {
                if is_wasm_array_type(context.return_type, context.types, context.named_structs) {
                    encode_array_words(expression, context.return_type, context, out)?;
                } else {
                    encode_expr_as(expression, Some(context.return_type), context, out)?;
                }
                encode_return(context, out);
            }
            SimpleStmt::ReturnVoid => encode_return(context, out),
            SimpleStmt::If {
                condition,
                then_statements,
                else_statements,
            } => {
                encode_condition(condition, context, out)?;
                out.extend([0x04, 0x40]);
                let mut then_context = nested_control_context(context)?;
                encode_statements(then_statements, &mut then_context, out)?;
                if let Some(values) = else_statements {
                    out.push(0x05);
                    let mut else_context = nested_control_context(context)?;
                    encode_statements(values, &mut else_context, out)?;
                }
                out.push(0x0b);
            }
            SimpleStmt::For {
                init,
                condition,
                step,
                body_statements,
            } => {
                let mut loop_context = context.clone();
                encode_statements(std::slice::from_ref(init), &mut loop_context, out)?;
                if fixed_copy::emit(statement, &loop_context, out)? {
                    continue;
                }
                out.extend([0x02, 0x40, 0x03, 0x40]);
                encode_condition(condition, &loop_context, out)?;
                out.extend([0x45, 0x0d, 0x01]);
                out.extend([0x02, 0x40]);
                let mut body_context = loop_body_context(&loop_context)?;
                encode_statements(body_statements, &mut body_context, out)?;
                out.push(0x0b);
                encode_statements(std::slice::from_ref(step), &mut loop_context, out)?;
                out.extend([0x0c, 0x00, 0x0b, 0x0b]);
            }
            SimpleStmt::Continue => {
                let depth = context
                    .continue_depth
                    .ok_or_else(|| "continue statement is only valid inside loops".to_string())?;
                out.push(0x0c);
                uleb(depth, out);
            }
            SimpleStmt::Convert { target, source, .. } => {
                let target_type = target_type(target, context)?;
                let source_type = encode_expr(source, context, out)?;
                encode_conversion(source_type, target_type, out)?;
                encode_target_set(target, context, out)?;
            }
            SimpleStmt::Foreach {
                item_name,
                index_name,
                collection_path,
                body_statements,
            } => {
                let index_name = foreach_index_name(item_name, index_name.as_deref());
                let index = context
                    .declaration_bindings
                    .get(&local_declaration_key(statement))
                    .copied()
                    .ok_or_else(|| {
                        format!("web foreach index '{index_name}' has no allocated declaration")
                    })?;
                out.extend([0x41, 0, 0x21]);
                uleb(index.index, out);
                out.extend([0x02, 0x40, 0x03, 0x40, 0x20]);
                uleb(index.index, out);
                if let Some(binding) = local_named_struct_array_binding(context, collection_path)? {
                    let view = binding.local.struct_view.ok_or_else(|| {
                        "web foreach named-struct array is missing view metadata".to_string()
                    })?;
                    out.push(0x20);
                    uleb(view.len, out);
                } else if let Some(len) = receiver_struct_collection_len(collection_path, context)?
                {
                    out.push(0x41);
                    sleb(len, out);
                } else {
                    out.push(0x41);
                    sleb(collection_len(context, collection_path)?, out);
                }
                out.extend([0x4f, 0x0d, 0x01]);
                let mut nested = loop_body_context(context)?;
                nested.locals.insert(index_name.clone(), index);
                nested.foreach.insert(
                    item_name.clone(),
                    WebForeachBinding {
                        collection_path: collection_path.clone(),
                        index_name: index_name.clone(),
                    },
                );
                out.extend([0x02, 0x40]);
                encode_statements(body_statements, &mut nested, out)?;
                out.push(0x0b);
                out.extend([0x20]);
                uleb(index.index, out);
                out.extend([0x41, 1, 0x6a, 0x21]);
                uleb(index.index, out);
                out.extend([0x0c, 0x00, 0x0b, 0x0b]);
            }
        }
    }
    Ok(())
}

/// Leaves the body being encoded: the function itself, or an expansion, whose
/// result (if any) is already on the stack for its enclosing block.
fn encode_return(context: &EncodeContext<'_>, out: &mut Vec<u8>) {
    match context.return_depth {
        Some(depth) => {
            out.push(0x0c);
            uleb(depth, out);
        }
        None => out.push(0x0f),
    }
}

fn encode_owned_fixed_array_compound_assignment(
    target: &AssignTarget,
    op: AssignOp,
    expression: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<bool, String> {
    let AssignTarget::IndexedPath {
        collection_path,
        index,
        suffix,
        nested_index,
    } = target
    else {
        return Ok(false);
    };
    if nested_index.is_some() || !suffix.is_empty() {
        return Ok(false);
    }
    let Some(binding) = context.locals.get(collection_path).copied() else {
        return Ok(false);
    };
    let Some(owned) = binding.owned_fixed else {
        return Ok(false);
    };
    let element_type = encode_local_collection_index(binding, index, context, out)?;
    out.push(0x20);
    uleb(context.scratch_index, out);
    out.push(0x21);
    uleb(context.saved_owned_index, out);
    encode_owned_fixed_array_load_for_index(owned, context.saved_owned_index, context, out)?;
    let rhs_type = encode_expr_as(expression, Some(element_type), context, out)?;
    require_same_type(
        element_type,
        rhs_type,
        "owned fixed-array compound assignment",
    )?;
    encode_arithmetic(op, element_type, context.types, out)?;
    let value_local = scratch_local(context, element_type)?;
    out.push(0x21);
    uleb(value_local, out);
    encode_owned_fixed_array_store_for_index(owned, context.saved_owned_index, value_local, out)?;
    Ok(true)
}

fn encode_receiver_array_compound_assignment(
    target: &AssignTarget,
    op: AssignOp,
    expression: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<bool, String> {
    let AssignTarget::IndexedPath {
        collection_path,
        index,
        suffix,
        nested_index,
    } = target
    else {
        return Ok(false);
    };
    if nested_index.is_some() {
        return Ok(false);
    }
    if let Some(binding) = local_named_struct_array_binding(context, collection_path)? {
        if suffix.is_empty() {
            return Ok(false);
        }
        let field_type = named_struct_array_field_type(&binding, suffix, context)?;
        encode_local_struct_array_address(&binding, suffix, index, context, out)?;
        out.push(0x21);
        uleb(context.saved_address, out);
        out.push(0x20);
        uleb(context.saved_address, out);
        encode_memory_load(field_type, out)?;
        let value_type = encode_expr_as(expression, Some(field_type), context, out)?;
        require_same_type(field_type, value_type, "assignment")?;
        encode_arithmetic(op, field_type, context.types, out)?;
        let value_local = scratch_local(context, field_type)?;
        out.push(0x21);
        uleb(value_local, out);
        out.push(0x20);
        uleb(context.saved_address, out);
        out.push(0x20);
        uleb(value_local, out);
        encode_memory_store(field_type, out)?;
        return Ok(true);
    }
    if let Some(field_type) =
        receiver_struct_collection_field_type(collection_path, suffix, context)?
    {
        encode_receiver_struct_collection_field_address(
            collection_path,
            suffix,
            index,
            context,
            out,
        )?
        .expect("receiver field type implies address metadata");
        out.push(0x21);
        uleb(context.saved_address, out);
        out.push(0x20);
        uleb(context.saved_address, out);
        encode_memory_load(field_type, out)?;
        let value_type = encode_expr_as(expression, Some(field_type), context, out)?;
        require_same_type(field_type, value_type, "assignment")?;
        encode_arithmetic(op, field_type, context.types, out)?;
        let value_local = scratch_local(context, field_type)?;
        out.push(0x21);
        uleb(value_local, out);
        out.push(0x20);
        uleb(context.saved_address, out);
        out.push(0x20);
        uleb(value_local, out);
        encode_memory_store(field_type, out)?;
        return Ok(true);
    }
    let Some(binding) = receiver_array_binding(context, collection_path, suffix)? else {
        return Ok(false);
    };

    encode_receiver_array_address(&binding, index, context, out)?;
    out.push(0x21);
    uleb(context.saved_address, out);
    out.push(0x20);
    uleb(context.saved_address, out);
    encode_memory_load(binding.element_type, out)?;
    let value_type = encode_expr_as(expression, Some(binding.element_type), context, out)?;
    require_same_type(binding.element_type, value_type, "assignment")?;
    encode_arithmetic(op, binding.element_type, context.types, out)?;

    let value_local = scratch_local(context, binding.element_type)?;
    out.push(0x21);
    uleb(value_local, out);
    out.push(0x20);
    uleb(context.saved_address, out);
    out.push(0x20);
    uleb(value_local, out);
    encode_memory_store(binding.element_type, out)?;
    Ok(true)
}

fn encode_conversion(from: TypeId, to: TypeId, out: &mut Vec<u8>) -> Result<(), String> {
    let from = wasm_value_type(from)?;
    let to = wasm_value_type(to)?;
    if from == to {
        return Ok(());
    }
    out.push(match (from, to) {
        (I32, F32) => 0xb2,
        (I32, F64) => 0xb7,
        (F32, I32) => 0xa8,
        (F64, I32) => 0xaa,
        (F32, F64) => 0xbb,
        (F64, F32) => 0xb6,
        _ => return Err("unsupported web conversion".to_string()),
    });
    Ok(())
}

/// Emits the arithmetic opcode, wrapping u8/u16 results modulo 2^N (spec 4.3).
fn encode_arithmetic(
    op: AssignOp,
    type_id: TypeId,
    types: &TypeTable,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    out.push(arithmetic_opcode(op, type_id)?);
    encode_narrow_integer_normalization(type_id, types, out);
    Ok(())
}

fn arithmetic_opcode(op: AssignOp, type_id: TypeId) -> Result<u8, String> {
    match (op, wasm_value_type(type_id)?) {
        (AssignOp::Add, I32) => Ok(0x6a),
        (AssignOp::Sub, I32) => Ok(0x6b),
        (AssignOp::Mul, I32) => Ok(0x6c),
        (AssignOp::Div, I32) if is_unsigned_i32_lane(type_id) => Ok(0x6e),
        (AssignOp::Div, I32) => Ok(0x6d),
        (AssignOp::Mod, I32) if is_unsigned_i32_lane(type_id) => Ok(0x70),
        (AssignOp::Mod, I32) => Ok(0x6f),
        (AssignOp::Add, I64) => Ok(0x7c),
        (AssignOp::Sub, I64) => Ok(0x7d),
        (AssignOp::Mul, I64) => Ok(0x7e),
        (AssignOp::Div, I64) => Ok(0x7f),
        (AssignOp::Mod, I64) => Ok(0x81),
        (AssignOp::Add, F32) => Ok(0x92),
        (AssignOp::Sub, F32) => Ok(0x93),
        (AssignOp::Mul, F32) => Ok(0x94),
        (AssignOp::Div, F32) => Ok(0x95),
        (AssignOp::Add, F64) => Ok(0xa0),
        (AssignOp::Sub, F64) => Ok(0xa1),
        (AssignOp::Mul, F64) => Ok(0xa2),
        (AssignOp::Div, F64) => Ok(0xa3),
        (AssignOp::Mod, F32 | F64) => Err("web float remainder is unsupported".to_string()),
        (AssignOp::Set, _) => Err("set has no arithmetic opcode".to_string()),
        _ => Err("unsupported web arithmetic lane".to_string()),
    }
}

fn encode_target_get(
    target: &AssignTarget,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    match target {
        AssignTarget::Local(name) => {
            if let Some((binding, suffix)) = foreach_path(context, name) {
                encode_foreach_load(binding, suffix, context, out)
            } else if let Some((binding, suffix)) = local_collection_meta(context, name) {
                if let Some(owned) = binding.owned_fixed {
                    if suffix != "max_length" {
                        return Err(format!(
                            "web local fixed array metadata '{suffix}' is unsupported; use '.max_length'"
                        ));
                    }
                    out.push(0x41);
                    sleb(owned.len as i32, out);
                    return Ok(TYPE_ID_I32);
                }
                if is_named_struct_array_type(binding.type_id, context.types, context.named_structs)
                {
                    if suffix != "max_length" {
                        return Err(format!(
                            "web named-struct array metadata '{suffix}' is unsupported"
                        ));
                    }
                    let view = binding.struct_view.ok_or_else(|| {
                        "web named-struct array is missing view metadata".to_string()
                    })?;
                    out.push(0x20);
                    uleb(view.len, out);
                    return Ok(TYPE_ID_I32);
                }
                encode_array_meta_load(binding.index, suffix, out)?;
                Ok(TYPE_ID_I32)
            } else if let Some(len) = receiver_struct_collection_meta_len(name, context)? {
                out.push(0x41);
                sleb(len, out);
                Ok(TYPE_ID_I32)
            } else if let Some(len) = receiver_array_meta_len(name, context)? {
                out.push(0x41);
                sleb(len, out);
                Ok(TYPE_ID_I32)
            } else if let Some((binding, suffix)) = local_struct_path(context, name) {
                encode_struct_field_load(binding, suffix, context, out)
            } else if let Some(binding) = context.locals.get(name) {
                out.push(0x20);
                uleb(binding.index, out);
                Ok(binding.type_id)
            } else if let Some(binding) = scalar_memory_binding(context, name) {
                encode_scalar_memory_load(binding, out)?;
                Ok(binding.type_id)
            } else {
                out.push(0x23);
                uleb(global(context, name)?, out);
                global_type(context, name)
            }
        }
        AssignTarget::GlobalPath(name) => {
            if let Some((binding, suffix)) = foreach_path(context, name) {
                encode_foreach_load(binding, suffix, context, out)
            } else if let Some((binding, suffix)) = local_collection_meta(context, name) {
                if let Some(owned) = binding.owned_fixed {
                    if suffix != "max_length" {
                        return Err(format!(
                            "web local fixed array metadata '{suffix}' is unsupported; use '.max_length'"
                        ));
                    }
                    out.push(0x41);
                    sleb(owned.len as i32, out);
                    return Ok(TYPE_ID_I32);
                }
                encode_array_meta_load(binding.index, suffix, out)?;
                Ok(TYPE_ID_I32)
            } else if let Some(len) = receiver_struct_collection_meta_len(name, context)? {
                out.push(0x41);
                sleb(len, out);
                Ok(TYPE_ID_I32)
            } else if let Some(len) = receiver_array_meta_len(name, context)? {
                out.push(0x41);
                sleb(len, out);
                Ok(TYPE_ID_I32)
            } else if let Some((binding, suffix)) = local_struct_path(context, name) {
                encode_struct_field_load(binding, suffix, context, out)
            } else if let Some(binding) = scalar_memory_binding(context, name) {
                encode_scalar_memory_load(binding, out)?;
                Ok(binding.type_id)
            } else {
                out.push(0x23);
                uleb(global(context, name)?, out);
                global_type(context, name)
            }
        }
        AssignTarget::IndexedPath {
            collection_path,
            index,
            suffix,
            nested_index,
        } => {
            if let Some(nested_index) = nested_index {
                let binding = memory_binding(context, collection_path, suffix)?;
                let (outer_len, inner_len) =
                    nested_array_dimensions(context, collection_path, suffix)?;
                let offset = encode_nested_memory_address(
                    binding,
                    index,
                    nested_index,
                    outer_len,
                    inner_len,
                    context,
                    out,
                )?;
                encode_memory_load_at(binding.type_id, offset, out)?;
                return Ok(binding.type_id);
            }
            if let Some(binding) = local_named_struct_array_binding(context, collection_path)? {
                if suffix.is_empty() {
                    return Err(format!(
                        "web named-struct array element '{collection_path}' requires view context"
                    ));
                }
                let field =
                    encode_local_struct_array_address(&binding, suffix, index, context, out)?;
                encode_memory_load(field.type_id, out)?;
                return Ok(field.type_id);
            }
            if suffix.is_empty() {
                if let Some(local) = context.locals.get(collection_path).copied() {
                    return encode_local_collection_load(local, index, context, out);
                }
            }
            if let Some(field_type) = encode_receiver_struct_collection_field_address(
                collection_path,
                suffix,
                index,
                context,
                out,
            )? {
                encode_memory_load(field_type, out)?;
                return Ok(field_type);
            }
            if let Some(binding) = receiver_array_binding(context, collection_path, suffix)? {
                encode_receiver_array_address(&binding, index, context, out)?;
                encode_memory_load(binding.element_type, out)?;
                return Ok(binding.element_type);
            }
            let binding = memory_binding(context, collection_path, suffix)?;
            let offset = encode_memory_address(binding, index, context, out)?;
            encode_memory_load_at(binding.type_id, offset, out)?;
            Ok(binding.type_id)
        }
    }
}

fn encode_target_set(
    target: &AssignTarget,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    match target {
        AssignTarget::Local(name) => {
            if let Some((binding, suffix)) = foreach_path(context, name) {
                encode_foreach_store(binding, suffix, context, out)
            } else if let Some((binding, suffix)) = local_collection_meta(context, name) {
                if !matches!(suffix, "length" | "char_length") {
                    return Err(format!("web collection {suffix} is read-only"));
                }
                out.push(0x21);
                uleb(context.scratch_i32, out);
                encode_array_meta_store(binding.index, suffix, context.scratch_i32, out)?;
                Ok(())
            } else if let Some((binding, suffix)) = local_struct_path(context, name) {
                let field_type = context.named_structs[&binding.type_id][suffix];
                let temp = scratch_local(context, field_type)?;
                out.push(0x21);
                uleb(temp, out);
                encode_struct_field_store_from_local(binding, suffix, temp, context, out)
            } else if let Some(binding) = context.locals.get(name) {
                out.push(0x21);
                uleb(binding.index, out);
                Ok(())
            } else if let Some(binding) = scalar_memory_binding(context, name) {
                encode_scalar_memory_store_from_stack(binding, context, out)
            } else {
                out.push(0x24);
                uleb(global(context, name)?, out);
                Ok(())
            }
        }
        AssignTarget::GlobalPath(name) => {
            if let Some((binding, suffix)) = foreach_path(context, name) {
                encode_foreach_store(binding, suffix, context, out)
            } else if let Some((binding, suffix)) = local_collection_meta(context, name) {
                if !matches!(suffix, "length" | "char_length") {
                    return Err(format!("web collection {suffix} is read-only"));
                }
                out.push(0x21);
                uleb(context.scratch_i32, out);
                encode_array_meta_store(binding.index, suffix, context.scratch_i32, out)?;
                Ok(())
            } else if let Some((binding, suffix)) = local_struct_path(context, name) {
                let field_type = context.named_structs[&binding.type_id][suffix];
                let temp = scratch_local(context, field_type)?;
                out.push(0x21);
                uleb(temp, out);
                encode_struct_field_store_from_local(binding, suffix, temp, context, out)
            } else if let Some(binding) = scalar_memory_binding(context, name) {
                encode_scalar_memory_store_from_stack(binding, context, out)
            } else {
                out.push(0x24);
                uleb(global(context, name)?, out);
                Ok(())
            }
        }
        AssignTarget::IndexedPath {
            collection_path,
            index,
            suffix,
            nested_index,
        } => {
            if let Some(nested_index) = nested_index {
                let binding = memory_binding(context, collection_path, suffix)?;
                let value_local = nested_assignment_value_local(context, binding.type_id)?;
                out.push(0x21);
                uleb(value_local, out);
                let (outer_len, inner_len) =
                    nested_array_dimensions(context, collection_path, suffix)?;
                let offset = encode_nested_memory_address(
                    binding,
                    index,
                    nested_index,
                    outer_len,
                    inner_len,
                    context,
                    out,
                )?;
                out.push(0x20);
                uleb(value_local, out);
                encode_memory_store_at(binding.type_id, offset, out)?;
                return Ok(());
            }
            if let Some(binding) = local_named_struct_array_binding(context, collection_path)? {
                if suffix.is_empty() {
                    return Err(format!(
                        "web named-struct array element '{collection_path}' requires field-wise assignment"
                    ));
                }
                let field_type = named_struct_array_field_type(&binding, suffix, context)?;
                let temp = scratch_local(context, field_type)?;
                out.push(0x21);
                uleb(temp, out);
                encode_local_struct_array_address(&binding, suffix, index, context, out)?;
                out.push(0x20);
                uleb(temp, out);
                return encode_memory_store(field_type, out);
            }
            if suffix.is_empty() {
                if let Some(local) = context.locals.get(collection_path).copied() {
                    let element_type = context
                        .types
                        .indexed_element_type_id(local.type_id)
                        .ok_or_else(|| {
                            format!("web local type {} is not indexable", local.type_id)
                        })?;
                    let temp = scratch_local(context, element_type)?;
                    out.push(0x21);
                    uleb(temp, out);
                    return encode_local_collection_store(local, index, temp, context, out);
                }
            }
            if let Some(field_type) =
                receiver_struct_collection_field_type(collection_path, suffix, context)?
            {
                let temp = scratch_local(context, field_type)?;
                out.push(0x21);
                uleb(temp, out);
                encode_receiver_struct_collection_field_address(
                    collection_path,
                    suffix,
                    index,
                    context,
                    out,
                )?
                .expect("receiver field type implies address metadata");
                out.push(0x20);
                uleb(temp, out);
                return encode_memory_store(field_type, out);
            }
            if let Some(binding) = receiver_array_binding(context, collection_path, suffix)? {
                let temp = scratch_local(context, binding.element_type)?;
                out.push(0x21);
                uleb(temp, out);
                encode_receiver_array_address(&binding, index, context, out)?;
                out.push(0x20);
                uleb(temp, out);
                return encode_memory_store(binding.element_type, out);
            }
            let binding = memory_binding(context, collection_path, suffix)?;
            let temp_index = scratch_local(context, binding.type_id)?;
            out.push(0x21);
            uleb(temp_index, out);
            let offset = encode_memory_address(binding, index, context, out)?;
            out.push(0x20);
            uleb(temp_index, out);
            encode_memory_store_at(binding.type_id, offset, out)
        }
    }
}

fn scratch_local(context: &EncodeContext<'_>, type_id: TypeId) -> Result<u32, String> {
    match wasm_value_type(type_id)? {
        I32 => Ok(context.scratch_i32),
        F32 => Ok(context.scratch_f32),
        F64 => Ok(context.scratch_f64),
        _ => Err("unsupported web scratch type".to_string()),
    }
}

fn local_binding(context: &EncodeContext<'_>, name: &str) -> Result<LocalBinding, String> {
    context
        .locals
        .get(name)
        .copied()
        .ok_or_else(|| format!("unknown web local '{name}'"))
}

fn global(context: &EncodeContext<'_>, name: &str) -> Result<u32, String> {
    context
        .globals
        .get(name)
        .copied()
        .ok_or_else(|| format!("unknown web global '{name}'"))
}

fn global_type(context: &EncodeContext<'_>, name: &str) -> Result<TypeId, String> {
    context
        .global_types
        .get(name)
        .copied()
        .ok_or_else(|| format!("unknown web global type '{name}'"))
}

fn scalar_memory_binding<'a>(
    context: &'a EncodeContext<'_>,
    name: &str,
) -> Option<&'a MemoryBinding> {
    context.memory.get(name).filter(|binding| binding.scalar)
}

fn encode_scalar_memory_load(binding: &MemoryBinding, out: &mut Vec<u8>) -> Result<(), String> {
    out.push(0x41);
    sleb(binding.offset as i32, out);
    encode_memory_load(binding.type_id, out)
}

fn encode_scalar_memory_store_from_stack(
    binding: &MemoryBinding,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let temp = scratch_local(context, binding.type_id)?;
    out.push(0x21);
    uleb(temp, out);
    out.push(0x41);
    sleb(binding.offset as i32, out);
    out.push(0x20);
    uleb(temp, out);
    encode_memory_store(binding.type_id, out)
}

fn target_type(target: &AssignTarget, context: &EncodeContext<'_>) -> Result<TypeId, String> {
    match target {
        AssignTarget::Local(name) => {
            if let Some((binding, suffix)) = foreach_path(context, name) {
                if let Some(collection) =
                    local_named_struct_array_binding(context, &binding.collection_path)?
                {
                    named_struct_array_field_type(&collection, suffix, context)
                } else if let Some(field_type) = receiver_struct_collection_field_type(
                    &binding.collection_path,
                    suffix,
                    context,
                )? {
                    Ok(field_type)
                } else {
                    Ok(memory_binding(context, &binding.collection_path, suffix)?.type_id)
                }
            } else if local_collection_meta(context, name).is_some() {
                Ok(TYPE_ID_I32)
            } else if let Some((binding, suffix)) = local_struct_path(context, name) {
                context.named_structs[&binding.type_id]
                    .get(suffix)
                    .copied()
                    .ok_or_else(|| {
                        format!("unknown web struct field '{}.{suffix}'", binding.type_id)
                    })
            } else {
                context
                    .locals
                    .get(name)
                    .map(|binding| binding.type_id)
                    .or_else(|| context.global_types.get(name).copied())
                    .ok_or_else(|| format!("unknown web assignment target '{name}'"))
            }
        }
        AssignTarget::GlobalPath(name) => {
            if let Some((binding, suffix)) = foreach_path(context, name) {
                if let Some(collection) =
                    local_named_struct_array_binding(context, &binding.collection_path)?
                {
                    named_struct_array_field_type(&collection, suffix, context)
                } else if let Some(field_type) = receiver_struct_collection_field_type(
                    &binding.collection_path,
                    suffix,
                    context,
                )? {
                    Ok(field_type)
                } else {
                    Ok(memory_binding(context, &binding.collection_path, suffix)?.type_id)
                }
            } else if local_collection_meta(context, name).is_some() {
                Ok(TYPE_ID_I32)
            } else if let Some((binding, suffix)) = local_struct_path(context, name) {
                context.named_structs[&binding.type_id]
                    .get(suffix)
                    .copied()
                    .ok_or_else(|| {
                        format!("unknown web struct field '{}.{suffix}'", binding.type_id)
                    })
            } else {
                global_type(context, name)
            }
        }
        AssignTarget::IndexedPath {
            collection_path,
            suffix,
            ..
        } => {
            if let Some(binding) = local_named_struct_array_binding(context, collection_path)? {
                if suffix.is_empty() {
                    return Ok(binding.element_type);
                }
                return named_struct_array_field_type(&binding, suffix, context);
            }
            if suffix.is_empty() {
                if let Some(local) = context.locals.get(collection_path) {
                    return context
                        .types
                        .indexed_element_type_id(local.type_id)
                        .ok_or_else(|| {
                            format!("web local type {} is not indexable", local.type_id)
                        });
                }
            }
            if let Some(field_type) =
                receiver_struct_collection_field_type(collection_path, suffix, context)?
            {
                return Ok(field_type);
            }
            if let Some(binding) = receiver_array_binding(context, collection_path, suffix)? {
                return Ok(binding.element_type);
            }
            Ok(memory_binding(context, collection_path, suffix)?.type_id)
        }
    }
}

struct LocalNamedStructArrayBinding<'a> {
    local: &'a LocalBinding,
    element_type: TypeId,
}

fn local_named_struct_array_binding<'a>(
    context: &'a EncodeContext<'_>,
    collection_path: &str,
) -> Result<Option<LocalNamedStructArrayBinding<'a>>, String> {
    let Some(local) = context.locals.get(collection_path) else {
        return Ok(None);
    };
    let Some(element_type) =
        named_struct_array_element_type(local.type_id, context.types, context.named_structs)
    else {
        return Ok(None);
    };
    Ok(Some(LocalNamedStructArrayBinding {
        local,
        element_type,
    }))
}

fn named_struct_array_field_type(
    binding: &LocalNamedStructArrayBinding<'_>,
    suffix: &str,
    context: &EncodeContext<'_>,
) -> Result<TypeId, String> {
    context
        .named_structs
        .get(&binding.element_type)
        .and_then(|fields| fields.get(suffix))
        .copied()
        .ok_or_else(|| {
            format!(
                "unknown web named-struct array element field '{}.{suffix}'",
                binding.element_type
            )
        })
}

fn emit_dynamic_index_bounds_check(index_local: u32, len_local: u32, out: &mut Vec<u8>) {
    out.push(0x20);
    uleb(index_local, out);
    out.push(0x20);
    uleb(len_local, out);
    out.extend([0x4f, 0x04, 0x40, 0x00, 0x0b]);
}

fn encode_local_struct_array_address_for_index_local(
    binding: &LocalNamedStructArrayBinding<'_>,
    suffix: &str,
    index_local: u32,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<MemoryBinding, String> {
    let view = binding
        .local
        .struct_view
        .ok_or_else(|| "web named-struct array binding has no view metadata".to_string())?;
    // An array-of-structs view always starts at element 0 of its block, so
    // its length is the block's element count.
    let place = context.struct_blocks.place(binding.element_type, suffix)?;
    emit_view_field_address(
        binding.local.index,
        view.len,
        &[view.index, index_local],
        place,
        out,
    );
    Ok(place_binding(place))
}

fn encode_local_struct_array_address(
    binding: &LocalNamedStructArrayBinding<'_>,
    suffix: &str,
    index: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<MemoryBinding, String> {
    let index_type = encode_expr_as(index, Some(TYPE_ID_I32), context, out)?;
    if !is_web_index_type(index_type, context) {
        return Err(format!(
            "web collection index must be i32-compatible, found type {}",
            web_type_name(context.types, index_type)
        ));
    }
    out.push(0x21);
    uleb(context.scratch_index, out);
    let view = binding
        .local
        .struct_view
        .ok_or_else(|| "web named-struct array binding has no view metadata".to_string())?;
    emit_dynamic_index_bounds_check(context.scratch_index, view.len, out);
    encode_local_struct_array_address_for_index_local(
        binding,
        suffix,
        context.scratch_index,
        context,
        out,
    )
}

struct ReceiverArrayBinding<'a> {
    receiver: &'a LocalBinding,
    element_type: TypeId,
    /// The array member of the receiver's struct type.
    field_name: String,
    /// For an array of structs, the element field accessed.
    suffix: String,
    /// The member's declared element count.
    len: i32,
}

fn receiver_array_binding<'a>(
    context: &'a EncodeContext<'_>,
    collection_path: &str,
    suffix: &str,
) -> Result<Option<ReceiverArrayBinding<'a>>, String> {
    let Some((receiver_name, field_name)) = collection_path.split_once('.') else {
        return Ok(None);
    };
    let Some(receiver) = context
        .locals
        .get(receiver_name)
        .filter(|binding| binding.struct_view.is_some())
    else {
        return Ok(None);
    };
    let struct_name = web_type_name(context.types, receiver.type_id);
    let field_type = context
        .named_structs
        .get(&receiver.type_id)
        .and_then(|fields| fields.get(field_name))
        .copied()
        .ok_or_else(|| {
            format!("web receiver array field '{struct_name}.{field_name}' has no supported layout")
        })?;
    let collection_element_type = context
        .types
        .indexed_element_type_id(field_type)
        .ok_or_else(|| format!("web struct field '{struct_name}.{field_name}' is not indexable"))?;
    let declared_len = context
        .types
        .fixed_collection_len(field_type)
        .ok_or_else(|| {
            format!("web receiver array field '{struct_name}.{field_name}' requires a fixed layout")
        })?;
    if suffix.is_empty() && context.named_structs.contains_key(&collection_element_type) {
        return Err(format!(
            "web receiver struct array '{struct_name}.{field_name}' does not support whole-element access; access a named scalar field"
        ));
    }
    let element_type = if suffix.is_empty() {
        collection_element_type
    } else {
        context
            .named_structs
            .get(&collection_element_type)
            .and_then(|fields| fields.get(suffix))
            .copied()
            .ok_or_else(|| {
                format!(
                    "unknown web receiver array element field '{}.{suffix}'",
                    web_type_name(context.types, collection_element_type)
                )
            })?
    };

    Ok(Some(ReceiverArrayBinding {
        receiver,
        element_type,
        field_name: field_name.to_string(),
        suffix: suffix.to_string(),
        len: declared_len,
    }))
}

/// The range pass narrows an index that passed this check to the field type's
/// declared capacity, so the checked layout length must be exactly that.
fn require_declared_receiver_len(
    binding: &ReceiverArrayBinding<'_>,
    len: u64,
) -> Result<(), String> {
    if u64::try_from(binding.len).ok() != Some(len) {
        return Err(format!(
            "web receiver field '{}' holds {len} elements but its type has capacity {}",
            binding.field_name, binding.len
        ));
    }
    Ok(())
}

fn encode_receiver_array_address(
    binding: &ReceiverArrayBinding<'_>,
    index: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let index_type = encode_expr_as(index, Some(TYPE_ID_I32), context, out)?;
    if !is_web_index_type(index_type, context) {
        return Err(format!(
            "web collection index must be i32-compatible, found type {}",
            web_type_name(context.types, index_type)
        ));
    }
    out.push(0x21);
    uleb(context.scratch_index, out);
    let view = binding
        .receiver
        .struct_view
        .ok_or_else(|| "web receiver array has no view metadata".to_string())?;
    let struct_type = binding.receiver.type_id;
    if binding.suffix.is_empty() {
        let place = context
            .struct_blocks
            .place(struct_type, &binding.field_name)?;
        let len = place.array_len.ok_or_else(|| {
            format!(
                "web receiver field '{struct_type}.{}' is not an array",
                binding.field_name
            )
        })?;
        require_declared_receiver_len(binding, len)?;
        emit_index_bounds_check(context.scratch_index, len as i32, out);
        emit_view_field_address(binding.receiver.index, view.len, &[view.index], place, out);
        out.push(0x20);
        uleb(context.scratch_index, out);
        out.push(0x41);
        sleb(block_leaf_width(place.kind_element) as i32, out);
        out.extend([0x6c, 0x6a]);
        return Ok(());
    }
    let (start, len, element, size) = context
        .struct_blocks
        .struct_array_member(struct_type, &binding.field_name)?
        .ok_or_else(|| {
            format!(
                "web receiver field '{struct_type}.{}' is not an array of structs in a block",
                binding.field_name
            )
        })?;
    let place = context.struct_blocks.place(element, &binding.suffix)?;
    require_declared_receiver_len(binding, len)?;
    emit_index_bounds_check(context.scratch_index, len as i32, out);
    emit_struct_array_member_base(binding.receiver.index, view, start, len, size, out);
    // The member is a block of `len` structs: element `j` of it is at
    // `member_base + len * scale + j * row`.
    out.push(0x41);
    sleb((len * place.scale) as i32, out);
    out.push(0x6a);
    out.push(0x20);
    uleb(context.scratch_index, out);
    out.push(0x41);
    sleb(place.row as i32, out);
    out.extend([0x6c, 0x6a]);
    Ok(())
}

/// Pushes the base of an array-of-structs member that starts at `start`: for
/// element `index` of a block of `len` at `base`, its `count` structs of
/// `size` bytes are at `base + len * start + index * (count * size)`.
fn emit_struct_array_member_base(
    base_local: u32,
    view: StructViewBinding,
    start: u64,
    count: u64,
    size: u64,
    out: &mut Vec<u8>,
) {
    out.push(0x20);
    uleb(base_local, out);
    if start != 0 {
        out.push(0x20);
        uleb(view.len, out);
        out.push(0x41);
        sleb(start as i32, out);
        out.extend([0x6c, 0x6a]);
    }
    out.push(0x20);
    uleb(view.index, out);
    out.push(0x41);
    sleb((count * size) as i32, out);
    out.extend([0x6c, 0x6a]);
}

fn memory_binding<'a>(
    context: &'a EncodeContext<'_>,
    collection_path: &str,
    suffix: &str,
) -> Result<&'a MemoryBinding, String> {
    let path = if suffix.is_empty() {
        collection_path.to_string()
    } else {
        format!("{collection_path}.{suffix}")
    };
    context
        .memory
        .get(&path)
        .ok_or_else(|| format!("unknown web collection storage '{path}'"))
}

fn collection_len(context: &EncodeContext<'_>, collection_path: &str) -> Result<i32, String> {
    if let Some(owned) = context
        .locals
        .get(collection_path)
        .and_then(|binding| binding.owned_fixed)
    {
        return i32::try_from(owned.len)
            .map_err(|_| format!("web local fixed array '{collection_path}' is too large"));
    }
    if let Some(len) = receiver_struct_collection_len(collection_path, context)? {
        return Ok(len);
    }
    if let Some(binding) = receiver_array_binding(context, collection_path, "")? {
        return Ok(binding.len);
    }
    context
        .memory
        .get(collection_path)
        .or_else(|| {
            let prefix = format!("{collection_path}.");
            context
                .memory
                .iter()
                .find_map(|(path, binding)| path.starts_with(&prefix).then_some(binding))
        })
        .map(|binding| binding.len)
        .ok_or_else(|| format!("unknown web foreach collection '{collection_path}'"))
}

fn foreach_path<'a>(
    context: &'a EncodeContext<'_>,
    path: &'a str,
) -> Option<(&'a WebForeachBinding, &'a str)> {
    let (alias, suffix) = path.split_once('.').unwrap_or((path, ""));
    context.foreach.get(alias).map(|binding| (binding, suffix))
}

fn local_struct_path<'a>(
    context: &'a EncodeContext<'_>,
    path: &'a str,
) -> Option<(&'a LocalBinding, &'a str)> {
    let (name, suffix) = path.split_once('.')?;
    let binding = context.locals.get(name)?;
    binding.struct_view.map(|_| (binding, suffix))
}

fn local_collection_meta<'a>(
    context: &'a EncodeContext<'_>,
    path: &'a str,
) -> Option<(&'a LocalBinding, &'a str)> {
    let (name, suffix) = path.split_once('.')?;
    if !matches!(suffix, "length" | "max_length" | "char_length") {
        return None;
    }
    let binding = context.locals.get(name)?;
    context
        .types
        .indexed_element_type_id(binding.type_id)
        .map(|_| (binding, suffix))
}

/// `receiver.field` naming an array of structs inside a struct view: the
/// member's place in the receiver's block, from the receiver's struct layout.
#[derive(Clone, Copy)]
struct ReceiverStructArray<'a> {
    receiver: &'a LocalBinding,
    view: StructViewBinding,
    start: u64,
    len: u64,
    element: TypeId,
    size: u64,
    collection_type_id: TypeId,
}

fn receiver_struct_array<'a>(
    value: &str,
    context: &'a EncodeContext<'_>,
) -> Result<Option<ReceiverStructArray<'a>>, String> {
    let Some((receiver_name, field_path)) = value.split_once('.') else {
        return Ok(None);
    };
    let Some(receiver) = context.locals.get(receiver_name).filter(|binding| {
        binding.struct_view.is_some() && is_struct_view_type(binding.type_id, context.named_structs)
    }) else {
        return Ok(None);
    };
    let Some(view) = receiver.struct_view else {
        return Ok(None);
    };
    let Some((start, len, element, size)) = context
        .struct_blocks
        .struct_array_member(receiver.type_id, field_path)?
    else {
        return Ok(None);
    };
    let element_name = context
        .types
        .type_info(element)
        .map(|info| info.name.clone())
        .ok_or_else(|| format!("web receiver named-struct array '{value}' has no element type"))?;
    let collection_type_id = context
        .types
        .resolve(&format!("{element_name}[{len}]"))
        .ok_or_else(|| {
            format!("web receiver named-struct array '{value}' has no type {element_name}[{len}]")
        })?;
    Ok(Some(ReceiverStructArray {
        receiver,
        view,
        start,
        len,
        element,
        size,
        collection_type_id,
    }))
}

fn receiver_struct_collection_len(
    value: &str,
    context: &EncodeContext<'_>,
) -> Result<Option<i32>, String> {
    receiver_struct_array(value, context)?
        .map(|array| {
            i32::try_from(array.len)
                .map_err(|_| format!("web receiver named-struct array '{value}' is too large"))
        })
        .transpose()
}

fn receiver_struct_collection_meta_len(
    value: &str,
    context: &EncodeContext<'_>,
) -> Result<Option<i32>, String> {
    let Some(collection_path) = value.strip_suffix(".max_length") else {
        return Ok(None);
    };
    receiver_struct_collection_len(collection_path, context)
}

fn receiver_array_meta_len(
    value: &str,
    context: &EncodeContext<'_>,
) -> Result<Option<i32>, String> {
    let Some(collection_path) = value.strip_suffix(".max_length") else {
        return Ok(None);
    };
    Ok(receiver_array_binding(context, collection_path, "")?.map(|binding| binding.len))
}

fn receiver_struct_array_field_type(
    array: &ReceiverStructArray<'_>,
    collection_path: &str,
    suffix: &str,
    context: &EncodeContext<'_>,
) -> Result<TypeId, String> {
    if suffix.is_empty() {
        return Err(format!(
            "web receiver named-struct array '{collection_path}' requires field access"
        ));
    }
    context
        .named_structs
        .get(&array.element)
        .and_then(|fields| fields.get(suffix))
        .copied()
        .ok_or_else(|| {
            format!("unknown web receiver named-struct field '{collection_path}.{suffix}'")
        })
}

fn receiver_struct_collection_field_type(
    collection_path: &str,
    suffix: &str,
    context: &EncodeContext<'_>,
) -> Result<Option<TypeId>, String> {
    let Some(array) = receiver_struct_array(collection_path, context)? else {
        return Ok(None);
    };
    receiver_struct_array_field_type(&array, collection_path, suffix, context).map(Some)
}

fn encode_receiver_struct_collection_field_address(
    collection_path: &str,
    suffix: &str,
    index: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<Option<TypeId>, String> {
    let Some(array) = receiver_struct_array(collection_path, context)? else {
        return Ok(None);
    };
    let index_type = encode_expr_as(index, Some(TYPE_ID_I32), context, out)?;
    if !is_web_index_type(index_type, context) {
        return Err(format!(
            "web collection index must be i32-compatible, found type {}",
            web_type_name(context.types, index_type)
        ));
    }
    out.push(0x21);
    uleb(context.scratch_index, out);

    let field_type = encode_receiver_struct_collection_field_address_for_index_local(
        collection_path,
        &array,
        suffix,
        context.scratch_index,
        context,
        out,
    )?;
    Ok(Some(field_type))
}

/// Pushes the address of field `suffix` of element `index_local` of a
/// receiver's struct-array member: `member + len * scale + index * row`.
fn encode_receiver_struct_collection_field_address_for_index_local(
    collection_path: &str,
    array: &ReceiverStructArray<'_>,
    suffix: &str,
    index_local: u32,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    let field_type = receiver_struct_array_field_type(array, collection_path, suffix, context)?;
    let place = context.struct_blocks.place(array.element, suffix)?;
    let len = i32::try_from(array.len)
        .map_err(|_| format!("web receiver named-struct array '{collection_path}' is too large"))?;
    emit_index_bounds_check(index_local, len, out);
    emit_struct_array_member_base(
        array.receiver.index,
        array.view,
        array.start,
        array.len,
        array.size,
        out,
    );
    if place.scale != 0 {
        out.push(0x41);
        sleb((array.len * place.scale) as i32, out);
        out.push(0x6a);
    }
    out.push(0x20);
    uleb(index_local, out);
    out.push(0x41);
    sleb(place.row as i32, out);
    out.extend([0x6c, 0x6a]);
    Ok(field_type)
}

/// Pushes a receiver struct-array member as an array view:
/// `{member base, 0, len}`.
fn encode_receiver_struct_array_view(array: &ReceiverStructArray<'_>, out: &mut Vec<u8>) {
    emit_struct_array_member_base(
        array.receiver.index,
        array.view,
        array.start,
        array.len,
        array.size,
        out,
    );
    out.extend([0x41, 0, 0x41]);
    sleb(array.len as i32, out);
}

fn encode_named_struct_array_view_expr(
    value: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    let SimpleExpr::Identifier(name) = value else {
        return Err(
            "web named-struct array view must be a collection path or existing view".to_string(),
        );
    };
    if let Some(binding) = context.locals.get(name) {
        if is_named_struct_array_type(binding.type_id, context.types, context.named_structs) {
            let view = binding
                .struct_view
                .ok_or_else(|| format!("web named-struct array '{name}' has no view storage"))?;
            for index in [binding.index, view.index, view.len] {
                out.push(0x20);
                uleb(index, out);
            }
            return Ok(binding.type_id);
        }
    }
    if let Some(collection) = context.struct_collections.get(name) {
        out.push(0x41);
        sleb(collection.base, out);
        out.extend([0x41, 0, 0x41]);
        let len = context
            .types
            .fixed_collection_len(collection.collection_type_id)
            .unwrap_or(collection.len);
        sleb(len, out);
        return Ok(collection.collection_type_id);
    }
    if let Some(array) = receiver_struct_array(name, context)? {
        encode_receiver_struct_array_view(&array, out);
        return Ok(array.collection_type_id);
    }
    Err(format!("unknown web named-struct array view '{name}'"))
}

fn struct_view_source_index_is_prevalidated(
    source: &SimpleExpr,
    context: &EncodeContext<'_>,
) -> Result<bool, String> {
    let SimpleExpr::IndexedPath {
        collection_path,
        suffix,
        ..
    } = source
    else {
        return Ok(false);
    };
    if !suffix.is_empty()
        || local_named_struct_array_binding(context, collection_path)?.is_some()
        || receiver_struct_array(collection_path, context)?.is_some()
    {
        return Ok(false);
    }

    // Mirror encode_struct_view_expr's final source-resolution branch. Its
    // unsigned check against the fixed collection length proves the absolute
    // element index used for every field load. Dynamic local and receiver views
    // may have an unvalidated start, so they deliberately keep field checks.
    Ok(context.struct_collections.contains_key(collection_path))
}

/// `value` split into the struct view that holds a nested struct and the member
/// path to it: `self.sheet` or `meadows[i].sheet`. `None` for anything else.
fn nested_struct_source<'a>(
    value: &'a SimpleExpr,
    context: &EncodeContext<'_>,
) -> Option<(SimpleExpr, &'a str)> {
    let (parent, path) = match value {
        SimpleExpr::Identifier(name) => {
            if context.locals.contains_key(name) || context.foreach.contains_key(name) {
                return None;
            }
            let (head, path) = name.split_once('.')?;
            if !context.locals.contains_key(head) && !context.foreach.contains_key(head) {
                return None;
            }
            (SimpleExpr::Identifier(head.to_string()), path)
        }
        SimpleExpr::IndexedPath {
            collection_path,
            index,
            suffix,
            nested_index: None,
        } if !suffix.is_empty() => (
            SimpleExpr::IndexedPath {
                collection_path: collection_path.clone(),
                index: index.clone(),
                suffix: String::new(),
                nested_index: None,
            },
            suffix.as_str(),
        ),
        _ => return None,
    };
    let parent_type = infer_struct_view_type(&parent, context)?;
    is_nested_struct_path(parent_type, path, context.named_structs).then_some((parent, path))
}

fn encode_struct_view_expr(
    value: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    if let Some((parent, path)) = nested_struct_source(value, context) {
        let parent_type = encode_struct_view_expr(&parent, context, out)?;
        let (start, type_id) = context.struct_blocks.nested_struct(parent_type, path)?;
        // The nested block starts `len * start` bytes into the parent's and
        // has the same element and count: only the base word changes.
        let (index, len) = (context.scratch_i32_b, context.scratch_i32_c);
        for local in [len, index] {
            out.push(0x21);
            uleb(local, out);
        }
        out.push(0x20);
        uleb(len, out);
        out.push(0x41);
        sleb(start as i32, out);
        out.extend([0x6c, 0x6a]);
        for local in [index, len] {
            out.push(0x20);
            uleb(local, out);
        }
        return Ok(type_id);
    }
    match value {
        SimpleExpr::Identifier(name) => {
            if let Some(binding) = context.locals.get(name) {
                let view = binding
                    .struct_view
                    .ok_or_else(|| format!("web value '{name}' is not a struct view"))?;
                for index in [binding.index, view.index, view.len] {
                    out.push(0x20);
                    uleb(index, out);
                }
                return Ok(binding.type_id);
            }
            if let Some(binding) = context.foreach.get(name) {
                if let Some(collection) =
                    local_named_struct_array_binding(context, &binding.collection_path)?
                {
                    let view = collection.local.struct_view.ok_or_else(|| {
                        "web foreach named-struct array is missing view metadata".to_string()
                    })?;
                    out.push(0x20);
                    uleb(collection.local.index, out);
                    out.push(0x20);
                    uleb(view.index, out);
                    let index = local_binding(context, &binding.index_name)?;
                    out.push(0x20);
                    uleb(index.index, out);
                    out.push(0x6a);
                    out.push(0x20);
                    uleb(view.index, out);
                    out.push(0x20);
                    uleb(view.len, out);
                    out.push(0x6a);
                    return Ok(collection.element_type);
                }
                if receiver_struct_array(&binding.collection_path, context)?.is_some() {
                    let collection_type = encode_named_struct_array_view_expr(
                        &SimpleExpr::Identifier(binding.collection_path.clone()),
                        context,
                        out,
                    )?;
                    for local in [context.scratch_i32_c, context.scratch_i32_b] {
                        out.push(0x21);
                        uleb(local, out);
                    }
                    let index = local_binding(context, &binding.index_name)?;
                    out.push(0x20);
                    uleb(context.scratch_i32_b, out);
                    out.push(0x20);
                    uleb(index.index, out);
                    out.push(0x6a);
                    out.push(0x20);
                    uleb(context.scratch_i32_b, out);
                    out.push(0x20);
                    uleb(context.scratch_i32_c, out);
                    out.push(0x6a);
                    return named_struct_array_element_type(
                        collection_type,
                        context.types,
                        context.named_structs,
                    )
                    .ok_or_else(|| {
                        format!(
                            "web receiver collection '{}' has no named-struct element",
                            binding.collection_path
                        )
                    });
                }
                let collection = context
                    .struct_collections
                    .get(&binding.collection_path)
                    .ok_or_else(|| {
                        format!("web foreach '{name}' is not over a struct collection")
                    })?;
                out.push(0x41);
                sleb(collection.base, out);
                let index = local_binding(context, &binding.index_name)?;
                out.push(0x20);
                uleb(index.index, out);
                out.push(0x41);
                sleb(collection.len, out);
                return Ok(collection.type_id);
            }
            if let Some(binding) = context.struct_scalars.get(name) {
                // A whole struct is a block of one element.
                out.push(0x41);
                sleb(binding.base, out);
                out.extend([0x41, 0, 0x41, 1]);
                return Ok(binding.type_id);
            }
            Err(format!("unknown web struct view '{name}'"))
        }
        SimpleExpr::IndexedPath {
            collection_path,
            index,
            suffix,
            ..
        } if suffix.is_empty() => {
            if let Some(binding) = local_named_struct_array_binding(context, collection_path)? {
                let index_type = encode_expr_as(index, Some(TYPE_ID_I32), context, out)?;
                if !is_web_index_type(index_type, context) {
                    return Err("web struct collection index must be i32-compatible".to_string());
                }
                out.push(0x21);
                uleb(context.scratch_index, out);
                let view = binding.local.struct_view.ok_or_else(|| {
                    "web named-struct array binding has no view metadata".to_string()
                })?;
                emit_dynamic_index_bounds_check(context.scratch_index, view.len, out);
                out.push(0x20);
                uleb(binding.local.index, out);
                out.push(0x20);
                uleb(view.index, out);
                out.push(0x20);
                uleb(context.scratch_index, out);
                out.push(0x6a);
                out.push(0x20);
                uleb(view.index, out);
                out.push(0x20);
                uleb(view.len, out);
                out.push(0x6a);
                return Ok(binding.element_type);
            }
            if receiver_struct_array(collection_path, context)?.is_some() {
                let index_type = encode_expr_as(index, Some(TYPE_ID_I32), context, out)?;
                if !is_web_index_type(index_type, context) {
                    return Err("web struct collection index must be i32-compatible".to_string());
                }
                out.push(0x21);
                uleb(context.scratch_index, out);
                let collection_type = encode_named_struct_array_view_expr(
                    &SimpleExpr::Identifier(collection_path.clone()),
                    context,
                    out,
                )?;
                for local in [context.scratch_i32_c, context.scratch_i32_b] {
                    out.push(0x21);
                    uleb(local, out);
                }
                emit_dynamic_index_bounds_check(context.scratch_index, context.scratch_i32_c, out);
                out.push(0x20);
                uleb(context.scratch_i32_b, out);
                out.push(0x20);
                uleb(context.scratch_index, out);
                out.push(0x6a);
                out.push(0x20);
                uleb(context.scratch_i32_b, out);
                out.push(0x20);
                uleb(context.scratch_i32_c, out);
                out.push(0x6a);
                return named_struct_array_element_type(
                    collection_type,
                    context.types,
                    context.named_structs,
                )
                .ok_or_else(|| {
                    format!(
                        "web receiver collection '{collection_path}' has no named-struct element"
                    )
                });
            }
            let collection = context
                .struct_collections
                .get(collection_path)
                .ok_or_else(|| format!("unknown web struct collection '{collection_path}'"))?;
            out.push(0x41);
            sleb(collection.base, out);
            let index_type = encode_expr_as(index, Some(TYPE_ID_I32), context, out)?;
            if !is_web_index_type(index_type, context) {
                return Err("web struct collection index must be i32-compatible".to_string());
            }
            out.push(0x21);
            uleb(context.scratch_index, out);
            if !index_proven_within(context, index, collection.len) {
                emit_index_bounds_check(context.scratch_index, collection.len, out);
            }
            out.push(0x20);
            uleb(context.scratch_index, out);
            out.push(0x41);
            sleb(collection.len, out);
            Ok(collection.type_id)
        }
        _ => Err("web struct value must be a collection element or existing view".to_string()),
    }
}

/// `target = source` for two struct views of one type: a load and a store per
/// scalar field, each at a compile-time offset. Whole-element assignments into
/// a collection are handled before this.
fn encode_struct_view_copy(
    target: &AssignTarget,
    op: AssignOp,
    expression: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<bool, String> {
    let (destination, described) = match target {
        AssignTarget::Local(path) | AssignTarget::GlobalPath(path) => {
            // A view binding itself is not a copy destination.
            if context.locals.contains_key(path) || context.foreach.contains_key(path) {
                return Ok(false);
            }
            (SimpleExpr::Identifier(path.clone()), path.clone())
        }
        AssignTarget::IndexedPath {
            collection_path,
            index,
            suffix,
            nested_index,
        } => {
            let described = if suffix.is_empty() {
                format!("{collection_path}[...]")
            } else {
                format!("{collection_path}[...].{suffix}")
            };
            (
                SimpleExpr::IndexedPath {
                    collection_path: collection_path.clone(),
                    index: Box::new(index.clone()),
                    suffix: suffix.clone(),
                    nested_index: nested_index.clone().map(Box::new),
                },
                described,
            )
        }
    };
    let Some(target_type) = infer_struct_view_type(&destination, context)
        .filter(|type_id| is_struct_view_type(*type_id, context.named_structs))
    else {
        return Ok(false);
    };
    if op != AssignOp::Set {
        return Err(format!(
            "struct copy assignment only supports '=' for '{described}'"
        ));
    }
    if infer_struct_view_type(expression, context) != Some(target_type) {
        return Err(format!(
            "struct copy assignment to '{described}' requires a '{}' value",
            web_type_name(context.types, target_type)
        ));
    }
    let leaves = context.struct_blocks.scalar_leaves(target_type)?;

    encode_struct_view_expr(expression, context, out)?;
    let source = LocalBinding {
        index: context.saved_view_owner,
        type_id: target_type,
        struct_view: Some(StructViewBinding {
            index: context.saved_view_start,
            len: context.saved_view_len,
        }),
        owned_fixed: None,
    };
    set_struct_view_locals(
        source.index,
        StructViewBinding {
            index: context.saved_view_start,
            len: context.saved_view_len,
        },
        out,
    );
    encode_struct_view_expr(&destination, context, out)?;
    let target_view = StructViewBinding {
        index: context.scratch_i32_b,
        len: context.scratch_i32_c,
    };
    set_struct_view_locals(context.scratch_index, target_view, out);
    let target = LocalBinding {
        index: context.scratch_index,
        type_id: target_type,
        struct_view: Some(target_view),
        owned_fixed: None,
    };
    // Each address checks its view's index, so both are checked before the
    // first store.
    for (suffix, _) in &leaves {
        let to = encode_struct_field_address(&target, suffix, context, false, out)?;
        let from = encode_struct_field_address(&source, suffix, context, false, out)?;
        encode_memory_load(from.type_id, out)?;
        encode_memory_store(to.type_id, out)?;
    }
    Ok(true)
}

fn encode_struct_collection_copy(
    collection_path: &str,
    target_index: &SimpleExpr,
    source: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let collection = context
        .struct_collections
        .get(collection_path)
        .ok_or_else(|| format!("unknown web struct collection '{collection_path}'"))?;
    let source_index_is_prevalidated = struct_view_source_index_is_prevalidated(source, context)?;
    let source_type = encode_struct_view_expr(source, context, out)?;
    require_same_struct_type(collection.type_id, source_type, "collection assignment")?;
    for local in [
        context.saved_view_len,
        context.saved_view_start,
        context.saved_view_owner,
    ] {
        out.push(0x21);
        uleb(local, out);
    }
    let target_type = encode_expr_as(target_index, Some(TYPE_ID_I32), context, out)?;
    if !is_web_index_type(target_type, context) {
        return Err("web struct collection index must be i32-compatible".to_string());
    }
    out.push(0x21);
    uleb(context.scratch_index, out);
    emit_index_bounds_check(context.scratch_index, collection.len, out);

    let source_binding = LocalBinding {
        index: context.saved_view_owner,
        type_id: source_type,
        struct_view: Some(StructViewBinding {
            index: context.saved_view_start,
            len: context.saved_view_len,
        }),
        owned_fixed: None,
    };
    for (suffix, target_field) in &collection.fields {
        out.push(0x41);
        sleb(target_field.offset as i32, out);
        out.push(0x20);
        uleb(context.scratch_index, out);
        out.push(0x41);
        sleb(target_field.stride as i32, out);
        out.extend([0x6c, 0x6a]);
        let source_field_type = encode_struct_field_load_with_prevalidated_index(
            &source_binding,
            suffix,
            context,
            source_index_is_prevalidated,
            out,
        )?;
        require_same_type(
            target_field.type_id,
            source_field_type,
            "struct collection field assignment",
        )?;
        encode_memory_store(target_field.type_id, out)?;
    }
    Ok(())
}

fn encode_local_struct_collection_copy(
    collection_path: &str,
    target_index: &SimpleExpr,
    source: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let target = local_named_struct_array_binding(context, collection_path)?
        .ok_or_else(|| format!("unknown web named-struct array view '{collection_path}'"))?;
    let source_index_is_prevalidated = struct_view_source_index_is_prevalidated(source, context)?;
    let source_type = encode_struct_view_expr(source, context, out)?;
    require_same_struct_type(target.element_type, source_type, "collection assignment")?;
    for local in [
        context.saved_view_len,
        context.saved_view_start,
        context.saved_view_owner,
    ] {
        out.push(0x21);
        uleb(local, out);
    }
    let target_type = encode_expr_as(target_index, Some(TYPE_ID_I32), context, out)?;
    if !is_web_index_type(target_type, context) {
        return Err("web struct collection index must be i32-compatible".to_string());
    }
    out.push(0x21);
    uleb(context.scratch_index, out);
    let target_view = target
        .local
        .struct_view
        .ok_or_else(|| "web named-struct array is missing view metadata".to_string())?;
    emit_dynamic_index_bounds_check(context.scratch_index, target_view.len, out);

    let source_binding = LocalBinding {
        index: context.saved_view_owner,
        type_id: source_type,
        struct_view: Some(StructViewBinding {
            index: context.saved_view_start,
            len: context.saved_view_len,
        }),
        owned_fixed: None,
    };
    let fields = context
        .named_structs
        .get(&target.element_type)
        .ok_or_else(|| {
            format!(
                "web named-struct array element {} has no field layout",
                target.element_type
            )
        })?;
    for suffix in fields.keys() {
        let target_field = encode_local_struct_array_address_for_index_local(
            &target,
            suffix,
            context.scratch_index,
            context,
            out,
        )?;
        let source_field_type = encode_struct_field_load_with_prevalidated_index(
            &source_binding,
            suffix,
            context,
            source_index_is_prevalidated,
            out,
        )?;
        require_same_type(
            target_field.type_id,
            source_field_type,
            "struct collection field assignment",
        )?;
        encode_memory_store(target_field.type_id, out)?;
    }
    Ok(())
}

fn encode_receiver_struct_collection_copy(
    collection_path: &str,
    target_index: &SimpleExpr,
    source: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let Some(array) = receiver_struct_array(collection_path, context)? else {
        return Err(format!(
            "unknown web receiver named-struct array '{collection_path}'"
        ));
    };
    let target_type = array.element;
    let source_index_is_prevalidated = struct_view_source_index_is_prevalidated(source, context)?;
    let source_type = encode_struct_view_expr(source, context, out)?;
    require_same_struct_type(target_type, source_type, "collection assignment")?;
    for local in [
        context.saved_view_len,
        context.saved_view_start,
        context.saved_view_owner,
    ] {
        out.push(0x21);
        uleb(local, out);
    }
    let index_type = encode_expr_as(target_index, Some(TYPE_ID_I32), context, out)?;
    if !is_web_index_type(index_type, context) {
        return Err("web struct collection index must be i32-compatible".to_string());
    }
    out.push(0x21);
    uleb(context.scratch_index, out);

    let source_binding = LocalBinding {
        index: context.saved_view_owner,
        type_id: source_type,
        struct_view: Some(StructViewBinding {
            index: context.saved_view_start,
            len: context.saved_view_len,
        }),
        owned_fixed: None,
    };
    let fields = context.named_structs.get(&target_type).ok_or_else(|| {
        format!("web named-struct array element {target_type} has no field layout")
    })?;
    for suffix in fields.keys() {
        let target_field = encode_receiver_struct_collection_field_address_for_index_local(
            collection_path,
            &array,
            suffix,
            context.scratch_index,
            context,
            out,
        )?;
        let source_field_type = encode_struct_field_load_with_prevalidated_index(
            &source_binding,
            suffix,
            context,
            source_index_is_prevalidated,
            out,
        )?;
        require_same_type(
            target_field,
            source_field_type,
            "struct collection field assignment",
        )?;
        encode_memory_store(target_field, out)?;
    }
    Ok(())
}

/// Compile-time names the range pass may read, as in the native emitter: i32
/// constants and the fixed `max_length` of a statically named collection.
fn web_range_named_value(
    name: &str,
    constants: &BTreeMap<String, ConstantValue>,
    memory: &BTreeMap<String, MemoryBinding>,
    struct_collections: &BTreeMap<String, StructCollectionBinding>,
) -> Option<i64> {
    if let Some(collection) = name.strip_suffix(".max_length") {
        return memory
            .get(collection)
            .map(|binding| i64::from(binding.len))
            .or_else(|| {
                struct_collections
                    .get(collection)
                    .map(|collection| i64::from(collection.len))
            });
    }
    match constants.get(name) {
        Some(ConstantValue::I32 { value, type_id }) if *type_id == TYPE_ID_I32 => {
            Some(i64::from(*value))
        }
        _ => None,
    }
}

/// Whether the range pass proved `index` lies in `0..len`, so its bounds
/// check can be left out. A length that is not positive proves nothing.
fn index_proven_within(context: &EncodeContext<'_>, index: &SimpleExpr, len: i32) -> bool {
    usize::try_from(len).is_ok_and(|len| context.range_facts.index_within(index, len))
}

fn emit_index_bounds_check(index_local: u32, len: i32, out: &mut Vec<u8>) {
    out.push(0x20);
    uleb(index_local, out);
    out.push(0x41);
    sleb(len, out);
    out.extend([0x4f, 0x04, 0x40, 0x00, 0x0b]);
}

fn encode_struct_field_address(
    binding: &LocalBinding,
    suffix: &str,
    context: &EncodeContext<'_>,
    view_index_prevalidated: bool,
    out: &mut Vec<u8>,
) -> Result<MemoryBinding, String> {
    let view = binding
        .struct_view
        .ok_or_else(|| "web struct binding has no view metadata".to_string())?;
    if !view_index_prevalidated {
        out.push(0x20);
        uleb(view.index, out);
        out.extend([0x41, 0, 0x48, 0x04, 0x40, 0x00, 0x0b]);
        out.push(0x20);
        uleb(view.index, out);
        out.push(0x20);
        uleb(view.len, out);
        out.extend([0x4e, 0x04, 0x40, 0x00, 0x0b]);
    }
    let place = context.struct_blocks.place(binding.type_id, suffix)?;
    emit_view_field_address(binding.index, view.len, &[view.index], place, out);
    Ok(place_binding(place))
}

/// Pushes the address of a field of element `index` (the sum of
/// `index_locals`) in a block of `len` elements at `base`:
/// `base + len * scale + index * row` (docs/state_blocks.md).
fn emit_view_field_address(
    base_local: u32,
    len_local: u32,
    index_locals: &[u32],
    place: crate::backend::state_blocks::LeafPlace,
    out: &mut Vec<u8>,
) {
    out.push(0x20);
    uleb(base_local, out);
    if place.scale != 0 {
        out.push(0x20);
        uleb(len_local, out);
        out.push(0x41);
        sleb(place.scale as i32, out);
        out.extend([0x6c, 0x6a]);
    }
    for (position, local) in index_locals.iter().enumerate() {
        out.push(0x20);
        uleb(*local, out);
        if position > 0 {
            out.push(0x6a);
        }
    }
    out.push(0x41);
    sleb(place.row as i32, out);
    out.extend([0x6c, 0x6a]);
}

/// The storage shape of a block leaf whose address is on the stack.
fn place_binding(place: crate::backend::state_blocks::LeafPlace) -> MemoryBinding {
    let width = block_leaf_width(place.kind_element);
    MemoryBinding {
        offset: 0,
        type_id: place.kind_element,
        len: place.array_len.map_or(1, |len| len as i32),
        width,
        stride: width,
        scalar: place.array_len.is_none(),
    }
}

fn encode_struct_field_load(
    binding: &LocalBinding,
    suffix: &str,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    encode_struct_field_load_with_prevalidated_index(binding, suffix, context, false, out)
}

fn encode_struct_field_load_with_prevalidated_index(
    binding: &LocalBinding,
    suffix: &str,
    context: &EncodeContext<'_>,
    view_index_prevalidated: bool,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    let field_type = context.named_structs[&binding.type_id][suffix];
    let field =
        encode_struct_field_address(binding, suffix, context, view_index_prevalidated, out)?;
    encode_memory_load(field.type_id, out)?;
    Ok(field_type)
}

fn encode_struct_field_store_from_local(
    binding: &LocalBinding,
    suffix: &str,
    value_local: u32,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let field = encode_struct_field_address(binding, suffix, context, false, out)?;
    out.push(0x20);
    uleb(value_local, out);
    encode_memory_store(field.type_id, out)?;
    Ok(())
}

fn encode_foreach_load(
    binding: &WebForeachBinding,
    suffix: &str,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    if suffix.is_empty() {
        if let Some(local) = context.locals.get(&binding.collection_path).copied() {
            if local.owned_fixed.is_some() {
                return encode_local_collection_load(
                    local,
                    &SimpleExpr::Identifier(binding.index_name.clone()),
                    context,
                    out,
                );
            }
        }
    }
    if let Some(collection) = local_named_struct_array_binding(context, &binding.collection_path)? {
        if suffix.is_empty() {
            return Err("web foreach named-struct element requires field access".to_string());
        }
        let index = local_binding(context, &binding.index_name)?;
        let field = encode_local_struct_array_address_for_index_local(
            &collection,
            suffix,
            index.index,
            context,
            out,
        )?;
        encode_memory_load(field.type_id, out)?;
        return Ok(field.type_id);
    }
    if let Some(field_type) = encode_receiver_struct_collection_field_address(
        &binding.collection_path,
        suffix,
        &SimpleExpr::Identifier(binding.index_name.clone()),
        context,
        out,
    )? {
        encode_memory_load(field_type, out)?;
        return Ok(field_type);
    }
    if let Some(receiver) = receiver_array_binding(context, &binding.collection_path, suffix)? {
        encode_receiver_array_address(
            &receiver,
            &SimpleExpr::Identifier(binding.index_name.clone()),
            context,
            out,
        )?;
        encode_memory_load(receiver.element_type, out)?;
        return Ok(receiver.element_type);
    }
    let memory = memory_binding(context, &binding.collection_path, suffix)?;
    let offset = encode_memory_address(
        memory,
        &SimpleExpr::Identifier(binding.index_name.clone()),
        context,
        out,
    )?;
    encode_memory_load_at(memory.type_id, offset, out)?;
    Ok(memory.type_id)
}

fn encode_foreach_store(
    binding: &WebForeachBinding,
    suffix: &str,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    if suffix.is_empty() {
        if let Some(local) = context.locals.get(&binding.collection_path).copied() {
            if let Some(owned) = local.owned_fixed {
                let value_local = scratch_local(context, owned.element_type)?;
                out.push(0x21);
                uleb(value_local, out);
                return encode_local_collection_store(
                    local,
                    &SimpleExpr::Identifier(binding.index_name.clone()),
                    value_local,
                    context,
                    out,
                );
            }
        }
    }
    if let Some(collection) = local_named_struct_array_binding(context, &binding.collection_path)? {
        if suffix.is_empty() {
            return Err("web foreach named-struct element requires field access".to_string());
        }
        let field_type = named_struct_array_field_type(&collection, suffix, context)?;
        let temp = scratch_local(context, field_type)?;
        out.push(0x21);
        uleb(temp, out);
        let index = local_binding(context, &binding.index_name)?;
        encode_local_struct_array_address_for_index_local(
            &collection,
            suffix,
            index.index,
            context,
            out,
        )?;
        out.push(0x20);
        uleb(temp, out);
        return encode_memory_store(field_type, out);
    }
    if let Some(field_type) =
        receiver_struct_collection_field_type(&binding.collection_path, suffix, context)?
    {
        let temp = scratch_local(context, field_type)?;
        out.push(0x21);
        uleb(temp, out);
        encode_receiver_struct_collection_field_address(
            &binding.collection_path,
            suffix,
            &SimpleExpr::Identifier(binding.index_name.clone()),
            context,
            out,
        )?
        .expect("receiver field type implies address metadata");
        out.push(0x20);
        uleb(temp, out);
        return encode_memory_store(field_type, out);
    }
    if let Some(receiver) = receiver_array_binding(context, &binding.collection_path, suffix)? {
        let temp = scratch_local(context, receiver.element_type)?;
        out.push(0x21);
        uleb(temp, out);
        encode_receiver_array_address(
            &receiver,
            &SimpleExpr::Identifier(binding.index_name.clone()),
            context,
            out,
        )?;
        out.push(0x20);
        uleb(temp, out);
        return encode_memory_store(receiver.element_type, out);
    }
    let memory = memory_binding(context, &binding.collection_path, suffix)?;
    let temp_index = scratch_local(context, memory.type_id)?;
    out.push(0x21);
    uleb(temp_index, out);
    let offset = encode_memory_address(
        memory,
        &SimpleExpr::Identifier(binding.index_name.clone()),
        context,
        out,
    )?;
    out.push(0x20);
    uleb(temp_index, out);
    encode_memory_store_at(memory.type_id, offset, out)
}

// A Wasm memarg adds its offset without wrapping. Keep an explicit
// wrapping add unless the entire checked index range fits in wasm32.
fn encode_scaled_index(
    binding: &MemoryBinding,
    len: Option<i32>,
    index: u32,
    out: &mut Vec<u8>,
) -> u32 {
    out.push(0x20);
    uleb(index, out);
    if binding.width != 1 {
        out.push(0x41);
        sleb(binding.width as i32, out);
        out.push(0x6c);
    }
    if len
        .filter(|&n| n > 0 && n == binding.len)
        .and_then(|n| (n as u32 - 1).checked_mul(binding.width))
        .and_then(|last| last.checked_add(binding.offset))
        .is_some()
    {
        return binding.offset;
    }
    out.push(0x41);
    sleb(binding.offset as i32, out);
    out.push(0x6a);
    0
}

fn encode_memory_address(
    binding: &MemoryBinding,
    index: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<u32, String> {
    let index_type = encode_expr(index, context, out)?;
    if !is_web_index_type(index_type, context) {
        return Err(format!(
            "web collection index must be i32-compatible, found type {}",
            web_type_name(context.types, index_type)
        ));
    }
    out.push(0x21);
    uleb(context.scratch_index, out);
    if !index_proven_within(context, index, binding.len) {
        emit_index_bounds_check(context.scratch_index, binding.len, out);
    }
    Ok(encode_scaled_index(
        binding,
        Some(binding.len),
        context.scratch_index,
        out,
    ))
}

fn nested_array_dimensions(
    context: &EncodeContext<'_>,
    collection_path: &str,
    suffix: &str,
) -> Result<(i32, i32), String> {
    let outer_type = context
        .global_types
        .get(collection_path)
        .copied()
        .or_else(|| {
            context
                .locals
                .get(collection_path)
                .map(|binding| binding.type_id)
        })
        .ok_or_else(|| format!("unknown web nested collection '{collection_path}'"))?;
    let outer_len = context
        .types
        .fixed_collection_len(outer_type)
        .or_else(|| {
            context
                .locals
                .get(collection_path)
                .and_then(|binding| binding.owned_fixed)
                .map(|owned| owned.len as i32)
        })
        .ok_or_else(|| {
            format!("web nested collection '{collection_path}' must have fixed length")
        })?;
    let field_path = format!("{collection_path}.{suffix}");
    let element_type = context.types.indexed_element_type_id(outer_type);
    let field_type = element_type
        .and_then(|element| context.named_structs.get(&element))
        .and_then(|fields| fields.get(suffix))
        .copied()
        .or_else(|| context.global_types.get(&field_path).copied())
        .ok_or_else(|| format!("unknown web nested collection field '{field_path}'"))?;
    let inner_len = context
        .types
        .fixed_collection_len(field_type)
        .ok_or_else(|| {
            format!("web nested collection field '{field_path}' must be a fixed array")
        })?;
    Ok((outer_len, inner_len))
}

fn encode_nested_memory_address(
    binding: &MemoryBinding,
    outer_index: &SimpleExpr,
    inner_index: &SimpleExpr,
    outer_len: i32,
    inner_len: i32,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<u32, String> {
    let outer_type = encode_expr_as(outer_index, Some(TYPE_ID_I32), context, out)?;
    if !is_web_index_type(outer_type, context) {
        return Err(format!(
            "web outer collection index must be i32-compatible, found type {}",
            web_type_name(context.types, outer_type)
        ));
    }

    let inner_type = encode_expr_as(inner_index, Some(TYPE_ID_I32), context, out)?;
    if !is_web_index_type(inner_type, context) {
        return Err(format!(
            "web inner collection index must be i32-compatible, found type {}",
            web_type_name(context.types, inner_type)
        ));
    }
    out.push(0x21);
    uleb(context.nested_inner_index, out);
    // Keep the outer value on the operand stack while evaluating the inner
    // expression. A nested indexed read inside that expression can reuse the
    // function's scratch locals; only commit the parent's indices after the
    // child expression has completed.
    out.push(0x21);
    uleb(context.nested_outer_index, out);
    emit_index_bounds_check(context.nested_outer_index, outer_len, out);
    emit_index_bounds_check(context.nested_inner_index, inner_len, out);

    out.push(0x20);
    uleb(context.nested_outer_index, out);
    out.push(0x41);
    sleb(inner_len, out);
    out.push(0x6c);
    out.push(0x20);
    uleb(context.nested_inner_index, out);
    out.push(0x6a);
    out.push(0x21);
    uleb(context.scratch_index, out);

    Ok(encode_scaled_index(
        binding,
        outer_len.checked_mul(inner_len),
        context.scratch_index,
        out,
    ))
}

fn nested_assignment_value_local(
    context: &EncodeContext<'_>,
    type_id: TypeId,
) -> Result<u32, String> {
    match wasm_value_type(type_id)? {
        I32 => Ok(context.nested_value_i32),
        F32 => Ok(context.nested_value_f32),
        F64 => Ok(context.nested_value_f64),
        _ => Err("unsupported web nested-assignment value type".to_string()),
    }
}

fn is_text_collection_type(type_id: TypeId, types: &TypeTable) -> bool {
    types.type_info(type_id).is_some_and(|info| {
        matches!(
            info.category,
            TypeCategory::AsciiFixed
                | TypeCategory::AsciiView
                | TypeCategory::Utf8Fixed
                | TypeCategory::Utf8View
        )
    })
}

fn encode_local_collection_index(
    binding: LocalBinding,
    index: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    let element_type = context
        .types
        .indexed_element_type_id(binding.type_id)
        .ok_or_else(|| format!("web local type {} is not indexable", binding.type_id))?;
    storage_width(element_type, context.types, context.named_structs)?;
    let index_type = encode_expr_as(index, Some(TYPE_ID_I32), context, out)?;
    if !is_web_index_type(index_type, context) {
        return Err("web local collection index must be i32-compatible".to_string());
    }
    out.push(0x21);
    uleb(context.scratch_index, out);
    Ok(element_type)
}

fn encode_local_collection_store(
    binding: LocalBinding,
    index: &SimpleExpr,
    value_local: u32,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let element_type = encode_local_collection_index(binding, index, context, out)?;
    if let Some(owned) = binding.owned_fixed {
        debug_assert_eq!(owned.element_type, element_type);
        return encode_owned_fixed_array_store_for_index(
            owned,
            context.scratch_index,
            value_local,
            out,
        );
    }
    if !array_local(&binding, context) {
        return Err(format!(
            "web local of type {} is not an array",
            binding.type_id
        ));
    }
    let width = storage_width(element_type, context.types, context.named_structs)?;
    emit_array_element_address(binding.index, context.scratch_index, width, out);
    out.push(0x20);
    uleb(value_local, out);
    encode_memory_store(element_type, out)
}

fn encode_local_collection_load(
    binding: LocalBinding,
    index: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    let element_type = encode_local_collection_index(binding, index, context, out)?;
    if let Some(owned) = binding.owned_fixed {
        debug_assert_eq!(owned.element_type, element_type);
        encode_owned_fixed_array_load_for_index(owned, context.scratch_index, context, out)?;
        return Ok(element_type);
    }
    if !array_local(&binding, context) {
        return Err(format!(
            "web local of type {} is not an array",
            binding.type_id
        ));
    }
    let width = storage_width(element_type, context.types, context.named_structs)?;
    emit_array_element_address(binding.index, context.scratch_index, width, out);
    encode_memory_load(element_type, out)?;
    Ok(element_type)
}

fn encode_owned_fixed_array_store_for_index(
    owned: OwnedFixedArrayBinding,
    index_local: u32,
    value_local: u32,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    emit_index_bounds_check(index_local, owned.len as i32, out);
    for offset in 0..owned.len {
        out.push(0x20);
        uleb(index_local, out);
        out.push(0x41);
        sleb(offset as i32, out);
        out.extend([0x46, 0x04, 0x40, 0x20]);
        uleb(value_local, out);
        match owned.element_type {
            TYPE_ID_U8 => {
                out.push(0x41);
                sleb(0xff, out);
                out.push(0x71);
            }
            TYPE_ID_U16 => {
                out.push(0x41);
                sleb(0xffff, out);
                out.push(0x71);
            }
            _ => {}
        }
        out.push(0x21);
        uleb(owned.element_start + offset, out);
        out.push(0x0b);
    }
    Ok(())
}

fn encode_owned_fixed_array_load_for_index(
    owned: OwnedFixedArrayBinding,
    index_local: u32,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    emit_index_bounds_check(index_local, owned.len as i32, out);
    if owned.len == 0 {
        encode_zero(owned.element_type, out)?;
        return Ok(());
    }
    let value_local = scratch_local(context, owned.element_type)?;
    out.push(0x20);
    uleb(owned.element_start, out);
    out.push(0x21);
    uleb(value_local, out);
    for offset in 1..owned.len {
        out.push(0x20);
        uleb(owned.element_start + offset, out);
        out.push(0x20);
        uleb(value_local, out);
        out.push(0x20);
        uleb(index_local, out);
        out.push(0x41);
        sleb(offset as i32, out);
        out.extend([0x46, 0x1b, 0x21]);
        uleb(value_local, out);
    }
    out.push(0x20);
    uleb(value_local, out);
    Ok(())
}

fn encode_memory_load(type_id: TypeId, out: &mut Vec<u8>) -> Result<(), String> {
    encode_memory_load_at(type_id, 0, out)
}

fn encode_memory_load_at(type_id: TypeId, offset: u32, out: &mut Vec<u8>) -> Result<(), String> {
    let (opcode, align) = match type_id {
        TYPE_ID_BOOL | TYPE_ID_U8 => (0x2d, 0),
        TYPE_ID_U16 => (0x2f, 1),
        TYPE_ID_I32 | TYPE_ID_U32 => (0x28, 2),
        TYPE_ID_F32 => (0x2a, 2),
        TYPE_ID_F64 => (0x2b, 3),
        _ if wasm_value_type(type_id)? == I32 => (0x28, 2),
        _ => return Err(format!("unsupported web memory load type id {type_id}")),
    };
    out.push(opcode);
    uleb(align, out);
    uleb(offset, out);
    Ok(())
}

fn encode_memory_store(type_id: TypeId, out: &mut Vec<u8>) -> Result<(), String> {
    encode_memory_store_at(type_id, 0, out)
}

fn encode_memory_store_at(type_id: TypeId, offset: u32, out: &mut Vec<u8>) -> Result<(), String> {
    let (opcode, align) = match type_id {
        TYPE_ID_BOOL | TYPE_ID_U8 => (0x3a, 0),
        TYPE_ID_U16 => (0x3b, 1),
        TYPE_ID_I32 | TYPE_ID_U32 => (0x36, 2),
        TYPE_ID_F32 => (0x38, 2),
        TYPE_ID_F64 => (0x39, 3),
        _ if wasm_value_type(type_id)? == I32 => (0x36, 2),
        _ => return Err(format!("unsupported web memory store type id {type_id}")),
    };
    out.push(opcode);
    uleb(align, out);
    uleb(offset, out);
    Ok(())
}

/// `i64` never converts implicitly, so mixing it with another lane is an error
/// that names the explicit conversions.
fn mixed_i64_error(context: &str, lhs: TypeId, rhs: TypeId) -> String {
    format!(
        "web {context} mixes i64 with another type (type ids {lhs} and {rhs}); i64 never converts implicitly (use i32_to_i64, u32_to_i64 or i64_to_i32)"
    )
}

fn require_same_type(expected: TypeId, actual: TypeId, context: &str) -> Result<(), String> {
    if (expected == TYPE_ID_I64 || actual == TYPE_ID_I64) && expected != actual {
        return Err(mixed_i64_error(context, expected, actual));
    }
    if wasm_value_type(expected)? == wasm_value_type(actual)? {
        Ok(())
    } else {
        Err(format!(
            "web {context} type mismatch: expected {expected}, found {actual}"
        ))
    }
}

fn integer_binary_result_type(
    expected: Option<TypeId>,
    lhs: TypeId,
    rhs: TypeId,
    types: &TypeTable,
) -> TypeId {
    if let Some(expected) = expected.filter(|type_id| types.is_integer(*type_id)) {
        return expected;
    }
    if lhs == rhs && types.is_integer(lhs) {
        lhs
    } else {
        TYPE_ID_I32
    }
}

fn numeric_binary_result_type(
    expected: Option<TypeId>,
    lhs: TypeId,
    rhs: TypeId,
    types: &TypeTable,
) -> Result<TypeId, String> {
    if lhs == TYPE_ID_I64 || rhs == TYPE_ID_I64 {
        return if lhs == rhs {
            Ok(TYPE_ID_I64)
        } else {
            Err(mixed_i64_error("binary expression", lhs, rhs))
        };
    }
    let lhs_integer = is_i32_numeric_type(lhs, types);
    let rhs_integer = is_i32_numeric_type(rhs, types);
    if lhs_integer && rhs_integer {
        return Ok(integer_binary_result_type(expected, lhs, rhs, types));
    }
    let lhs_float = matches!(lhs, TYPE_ID_F32 | TYPE_ID_F64);
    let rhs_float = matches!(rhs, TYPE_ID_F32 | TYPE_ID_F64);
    if (lhs_integer || lhs_float) && (rhs_integer || rhs_float) {
        return Ok(if lhs == TYPE_ID_F64 || rhs == TYPE_ID_F64 {
            TYPE_ID_F64
        } else {
            TYPE_ID_F32
        });
    }
    Err(format!(
        "web binary expression requires numeric operands, found {lhs} and {rhs}"
    ))
}

fn encode_numeric_promotion(
    from: TypeId,
    to: TypeId,
    types: &TypeTable,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    if wasm_value_type(from)? == wasm_value_type(to)? {
        return Ok(());
    }
    let unsigned = types.unsigned_integer_bits(from).is_some();
    let opcode = match (wasm_value_type(from)?, wasm_value_type(to)?) {
        (I32, F32) if is_i32_numeric_type(from, types) => {
            if unsigned {
                0xb3
            } else {
                0xb2
            }
        }
        (I32, F64) if is_i32_numeric_type(from, types) => {
            if unsigned {
                0xb8
            } else {
                0xb7
            }
        }
        (F32, F64) => 0xbb,
        _ => {
            return Err(format!(
                "unsupported web numeric promotion from type {from} to {to}"
            ))
        }
    };
    out.push(opcode);
    Ok(())
}

fn encode_binary_operands(
    lhs: &SimpleExpr,
    rhs: &SimpleExpr,
    expected: Option<TypeId>,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    let child_expected = match expected {
        Some(TYPE_ID_F32) => Some(TYPE_ID_F32),
        Some(TYPE_ID_F64) => Some(TYPE_ID_F64),
        Some(type_id) if context.types.is_integer(type_id) => Some(type_id),
        _ => None,
    };
    let mut lhs_bytes = Vec::new();
    let mut rhs_bytes = Vec::new();
    let (lhs_type, rhs_type) = if child_expected.is_none() && matches!(lhs, SimpleExpr::Int(_)) {
        let rhs_type = encode_expr_as(rhs, None, context, &mut rhs_bytes)?;
        let lhs_expected = (context.types.unsigned_integer_bits(rhs_type).is_some()
            || rhs_type == TYPE_ID_I64)
            .then_some(rhs_type);
        let lhs_type = encode_expr_as(lhs, lhs_expected, context, &mut lhs_bytes)?;
        (lhs_type, rhs_type)
    } else {
        let lhs_type = encode_expr_as(lhs, child_expected, context, &mut lhs_bytes)?;
        let rhs_expected = child_expected.or_else(|| {
            (context.types.unsigned_integer_bits(lhs_type).is_some() || lhs_type == TYPE_ID_I64)
                .then_some(lhs_type)
        });
        let rhs_type = encode_expr_as(rhs, rhs_expected, context, &mut rhs_bytes)?;
        (lhs_type, rhs_type)
    };
    let result_type = numeric_binary_result_type(expected, lhs_type, rhs_type, context.types)?;
    out.extend(lhs_bytes);
    encode_numeric_promotion(lhs_type, result_type, context.types, out)?;
    out.extend(rhs_bytes);
    encode_numeric_promotion(rhs_type, result_type, context.types, out)?;
    Ok(result_type)
}

fn encode_expr(
    value: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    encode_expr_as(value, None, context, out)
}

/// A local that holds an array's five words (a parameter or `let` of an array
/// type), starting at its handle word.
fn array_local(binding: &LocalBinding, context: &EncodeContext<'_>) -> bool {
    binding.owned_fixed.is_none()
        && binding.struct_view.is_none()
        && is_wasm_array_type(binding.type_id, context.types, context.named_structs)
}

fn push_i32(value: i32, out: &mut Vec<u8>) {
    out.push(0x41);
    sleb(value, out);
}

/// The address of `{path}.{suffix}` when that cell is in memory, else 0.
fn length_cell_address(context: &EncodeContext<'_>, path: &str, suffix: &str) -> i32 {
    context
        .memory
        .get(&format!("{path}.{suffix}"))
        .filter(|binding| binding.scalar)
        .map_or(0, |binding| binding.offset as i32)
}

fn is_utf8_type(type_id: TypeId, types: &TypeTable) -> bool {
    types.type_info(type_id).is_some_and(|info| {
        matches!(
            info.category,
            TypeCategory::Utf8Fixed | TypeCategory::Utf8View
        )
    })
}

/// Pushes the [`ARRAY_WORDS`] words of an array value passed where `expected`
/// (an array type) is wanted, and returns the value's type.
fn encode_array_words(
    value: &SimpleExpr,
    expected: TypeId,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    let element = context
        .types
        .indexed_element_type_id(expected)
        .ok_or_else(|| format!("web array parameter type {expected} has no element type"))?;
    let width = storage_width(element, context.types, context.named_structs)?;
    match value {
        SimpleExpr::StringLiteral(text)
        | SimpleExpr::ResolvedConstant {
            value: ResolvedConstantValue::String(text),
            ..
        } => {
            encode_literal_words(text, expected, context, out)?;
            Ok(expected)
        }
        SimpleExpr::Call {
            target,
            args,
            resolved_target: None,
            ..
        } if asset_path_call(target, args).is_some() => {
            let (paths, index) = asset_path_call(target, args).expect("asset path call");
            encode_asset_path_words(paths, index, expected, context, out)
        }
        SimpleExpr::Call { .. } => {
            let actual = encode_array_call(value, expected, context, out)?;
            Ok(actual)
        }
        SimpleExpr::Identifier(name) => {
            if let Some(binding) = context.locals.get(name) {
                if array_local(binding, context) {
                    for word in 0..ARRAY_WORDS {
                        out.push(0x20);
                        uleb(binding.index + word, out);
                    }
                    return Ok(binding.type_id);
                }
                if binding.owned_fixed.is_some() {
                    return Err(format!(
                        "web local fixed array '{name}' cannot be passed as an array; copy it into state storage"
                    ));
                }
            }
            if !context.locals.contains_key(name) {
                if let Some(ConstantValue::String { value, .. }) = context.constants.get(name) {
                    encode_literal_words(value, expected, context, out)?;
                    return Ok(expected);
                }
            }
            if let Some(binding) = receiver_array_binding(context, name, "")? {
                return encode_receiver_array_words(&binding, name, expected, width, context, out);
            }
            if let Some(binding) = context.memory.get(name).filter(|binding| !binding.scalar) {
                if binding.width != width {
                    return Err(format!(
                        "web array '{name}' stores {}-byte elements where {width}-byte elements are expected",
                        binding.width
                    ));
                }
                let actual = context.global_types.get(name).copied().unwrap_or(expected);
                let length = length_cell_address(context, name, "length");
                let char_length = if is_utf8_type(actual, context.types) {
                    length_cell_address(context, name, "char_length")
                } else {
                    length
                };
                for word in [binding.offset as i32, binding.len, length, char_length] {
                    push_i32(word, out);
                }
                // The checker has matched the argument to the parameter.
                return Ok(expected);
            }
            Err(format!("unknown web array '{name}'"))
        }
        _ => Err(format!(
            "web array argument must be a variable, a string literal or a call, found {value:?}"
        )),
    }
}

fn text_as_value_error() -> String {
    "web text cannot be used as a single value".to_string()
}

/// Pushes a string literal's words: its bytes, length, and header cells.
fn encode_literal_words(
    text: &str,
    expected: TypeId,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let ascii = context.types.type_info(expected).is_some_and(|info| {
        matches!(
            info.category,
            TypeCategory::AsciiFixed | TypeCategory::AsciiView
        )
    });
    if ascii && !text.is_ascii() {
        return Err("non-ASCII string literal cannot initialize an ASCII buffer".to_string());
    }
    let handle = hash_string_literal(text);
    let literal = context
        .string_literal_memory
        .get(&handle)
        .ok_or_else(|| format!("web string literal {handle} has no storage"))?;
    let header = literal.offset as i32 - STRING_LITERAL_HEADER as i32;
    for word in [literal.offset as i32, literal.byte_len, header, header + 4] {
        push_i32(word, out);
    }
    Ok(())
}

/// Pushes a receiver's array member (`self.keys`) as array words.
fn encode_receiver_array_words(
    binding: &ReceiverArrayBinding<'_>,
    name: &str,
    expected: TypeId,
    width: u32,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    if !binding.suffix.is_empty() {
        return Err(format!("web receiver array '{name}' is not a whole array"));
    }
    if is_text_collection_type(
        context
            .named_structs
            .get(&binding.receiver.type_id)
            .and_then(|fields| fields.get(&binding.field_name))
            .copied()
            .unwrap_or(TYPE_ID_I32),
        context.types,
    ) {
        return Err(format!(
            "web receiver text '{name}' cannot be passed yet: its length cells are not in its block"
        ));
    }
    let view = binding
        .receiver
        .struct_view
        .ok_or_else(|| "web receiver array has no view metadata".to_string())?;
    let place = context
        .struct_blocks
        .place(binding.receiver.type_id, &binding.field_name)?;
    let len = place
        .array_len
        .ok_or_else(|| format!("web receiver field '{name}' is not an array"))?;
    if block_leaf_width(place.kind_element) != width {
        return Err(format!(
            "web receiver array '{name}' has a different element width"
        ));
    }
    emit_view_field_address(binding.receiver.index, view.len, &[view.index], place, out);
    push_i32(len as i32, out);
    push_i32(0, out);
    push_i32(0, out);
    Ok(expected)
}

/// Encodes a call that returns an array, leaving all its words.
fn encode_array_call(
    value: &SimpleExpr,
    expected: TypeId,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    let SimpleExpr::Call {
        target,
        args,
        resolved_target,
        ..
    } = value
    else {
        return Err("web array call expected".to_string());
    };
    let (index, encoded_args) = resolve_call(
        target,
        args,
        Some(expected),
        resolved_target.as_ref(),
        context,
    )?;
    let signature = context
        .signatures
        .get(index as usize)
        .ok_or_else(|| format!("missing web signature for '{target}'"))?;
    if signature.import
        || !is_wasm_array_type(signature.result, context.types, context.named_structs)
    {
        return Err(format!(
            "web call '{target}' does not return an array value here"
        ));
    }
    out.extend(encoded_args);
    out.push(0x10);
    uleb(index, out);
    Ok(signature.result)
}

/// Stores the array words on the stack into the five locals from `first`.
fn set_array_words(first: u32, out: &mut Vec<u8>) {
    for word in (0..ARRAY_WORDS).rev() {
        out.push(0x21);
        uleb(first + word, out);
    }
}

/// Pushes element `index_local` of the array whose words start at `first`, or
/// its address: `data + index * width` after one bounds check against `len`.
fn emit_array_element_address(first: u32, index_local: u32, width: u32, out: &mut Vec<u8>) {
    out.push(0x20);
    uleb(index_local, out);
    out.push(0x20);
    uleb(first + ARRAY_LEN, out);
    out.extend([0x4f, 0x04, 0x40, 0x00, 0x0b]);
    out.push(0x20);
    uleb(first + ARRAY_DATA, out);
    out.push(0x20);
    uleb(index_local, out);
    if width != 1 {
        push_i32(width as i32, out);
        out.push(0x6c);
    }
    out.push(0x6a);
}

/// Pushes `.length`, `.char_length` or `.max_length` of an array local.
fn encode_array_meta_load(first: u32, suffix: &str, out: &mut Vec<u8>) -> Result<(), String> {
    let word = match suffix {
        "max_length" => {
            out.push(0x20);
            uleb(first + ARRAY_LEN, out);
            return Ok(());
        }
        "length" => ARRAY_LENGTH_ADDR,
        "char_length" => ARRAY_CHAR_LENGTH_ADDR,
        _ => return Err(format!("unsupported web array metadata '{suffix}'")),
    };
    out.push(0x20);
    uleb(first + word, out);
    encode_memory_load(TYPE_ID_I32, out)
}

/// Stores `value_local` into `.length` or `.char_length` of an array local.
fn encode_array_meta_store(
    first: u32,
    suffix: &str,
    value_local: u32,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let word = match suffix {
        "length" => ARRAY_LENGTH_ADDR,
        "char_length" => ARRAY_CHAR_LENGTH_ADDR,
        _ => return Err(format!("web collection {suffix} is read-only")),
    };
    out.push(0x20);
    uleb(first + word, out);
    out.push(0x20);
    uleb(value_local, out);
    encode_memory_store(TYPE_ID_I32, out)
}

fn encode_call_arguments(
    target: &str,
    args: &[SimpleExpr],
    signature: &Signature,
    context: &EncodeContext<'_>,
) -> Result<Vec<u8>, String> {
    if args.len() != signature.params.len() {
        return Err(format!(
            "web call '{target}' expected {} arguments, found {}",
            signature.params.len(),
            args.len()
        ));
    }
    let mut encoded = Vec::new();
    for (arg, param_type) in args.iter().zip(signature.params.iter()) {
        if !matches!(arg, SimpleExpr::StringLiteral(_)) {
            if let Some(actual) = infer_web_call_argument_type(arg, context) {
                if is_ascii_utf8_buffer_mismatch(actual, *param_type, context.types) {
                    return Err(format!(
                        "web call '{target}' argument type mismatch: expected {param_type}, found {actual}"
                    ));
                }
            }
        }
        if is_named_struct_array_type(*param_type, context.types, context.named_structs) {
            let actual = encode_named_struct_array_view_expr(arg, context, &mut encoded)?;
            if !context
                .types
                .is_argument_compatible_with_param(actual, *param_type)
            {
                return Err(format!(
                    "web call '{target}' argument type mismatch: expected {param_type}, found {actual}"
                ));
            }
        } else if signature.import && is_struct_view_type(*param_type, context.named_structs) {
            let actual = encode_struct_view_expr(arg, context, &mut encoded)?;
            require_same_struct_type(*param_type, actual, "call argument")?;
            encode_host_struct_field_addresses(*param_type, context, &mut encoded)?;
        } else if is_struct_view_type(*param_type, context.named_structs) {
            let actual = encode_struct_view_expr(arg, context, &mut encoded)?;
            require_same_struct_type(*param_type, actual, "call argument")?;
        } else if is_wasm_array_type(*param_type, context.types, context.named_structs) {
            let actual = encode_array_words(arg, *param_type, context, &mut encoded)?;
            if !are_call_argument_and_param_compatible(
                actual,
                *param_type,
                context.types,
                context.named_structs,
            ) {
                return Err(format!(
                    "web call '{target}' argument type mismatch: expected {param_type}, found {actual}"
                ));
            }
        } else {
            let actual = encode_expr_as(arg, Some(*param_type), context, &mut encoded)?;
            if !are_call_argument_and_param_compatible(
                actual,
                *param_type,
                context.types,
                context.named_structs,
            ) {
                return Err(format!(
                    "web call '{target}' argument type mismatch: expected {param_type}, found {actual}"
                ));
            }
        }
    }
    Ok(encoded)
}

/// Replaces the struct view words `{base, index, len}` on the stack with the
/// memory offset of each field, in the host ABI's field order.
fn encode_host_struct_field_addresses(
    type_id: TypeId,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let (base, index, len) = (
        context.scratch_i32,
        context.scratch_i32_b,
        context.scratch_i32_c,
    );
    for local in [len, index, base] {
        out.push(0x21);
        uleb(local, out);
    }
    // Trap on an index outside `0..len`, as a field access through the view does.
    out.push(0x20);
    uleb(index, out);
    out.extend([0x41, 0, 0x48, 0x04, 0x40, 0x00, 0x0b]);
    out.push(0x20);
    uleb(index, out);
    out.push(0x20);
    uleb(len, out);
    out.extend([0x4e, 0x04, 0x40, 0x00, 0x0b]);
    let fields =
        crate::backend::compile_analysis::host_struct_param_fields(type_id, context.named_structs)
            .ok_or_else(|| "web host struct argument has no fields".to_string())?;
    for (suffix, _) in fields {
        let place = context.struct_blocks.place(type_id, suffix)?;
        emit_view_field_address(base, len, &[index], place, out);
    }
    Ok(())
}

fn is_ascii_utf8_buffer_mismatch(argument: TypeId, parameter: TypeId, types: &TypeTable) -> bool {
    let Some(argument_category) = types.type_info(argument).map(|info| info.category) else {
        return false;
    };
    let Some(parameter_category) = types.type_info(parameter).map(|info| info.category) else {
        return false;
    };
    matches!(
        (argument_category, parameter_category),
        (
            TypeCategory::AsciiFixed | TypeCategory::AsciiView,
            TypeCategory::Utf8Fixed | TypeCategory::Utf8View
        ) | (
            TypeCategory::Utf8Fixed | TypeCategory::Utf8View,
            TypeCategory::AsciiFixed | TypeCategory::AsciiView
        )
    )
}

fn infer_web_call_argument_type(value: &SimpleExpr, context: &EncodeContext<'_>) -> Option<TypeId> {
    match value {
        SimpleExpr::DefaultValue(type_id) => Some(*type_id),
        SimpleExpr::ResolvedConstant { type_id, .. } => Some(*type_id),
        SimpleExpr::Int(_) => Some(TYPE_ID_I32),
        SimpleExpr::Float(_) => Some(TYPE_ID_F32),
        SimpleExpr::Bool(_) | SimpleExpr::Condition(_) => Some(TYPE_ID_BOOL),
        SimpleExpr::StringLiteral(_) => context.types.string_literal_type_id(),
        SimpleExpr::Identifier(name) => infer_struct_view_type(value, context)
            .or_else(|| context.locals.get(name).map(|binding| binding.type_id))
            .or_else(|| context.global_types.get(name).copied())
            .or_else(|| context.memory.get(name).map(|binding| binding.type_id))
            .or_else(|| match context.constants.get(name) {
                Some(ConstantValue::I32 { type_id, .. })
                | Some(ConstantValue::String { type_id, .. })
                | Some(ConstantValue::AssetPaths { type_id, .. }) => Some(*type_id),
                Some(ConstantValue::F32(_)) => Some(TYPE_ID_F32),
                Some(ConstantValue::F64(_)) => Some(TYPE_ID_F64),
                Some(ConstantValue::Bool(_)) => Some(TYPE_ID_BOOL),
                None => None,
            }),
        SimpleExpr::IndexedPath {
            collection_path,
            suffix,
            ..
        } => infer_struct_view_type(value, context).or_else(|| {
            memory_binding(context, collection_path, suffix)
                .ok()
                .map(|binding| binding.type_id)
        }),
        SimpleExpr::Unary { operand, .. } => infer_web_call_argument_type(operand, context),
        SimpleExpr::Call { .. } | SimpleExpr::Binary { .. } => None,
    }
}

/// The host print imports take one i32 lane. Like the native backends, they
/// accept any i32-ABI value: integers, and text handles such as a `string`
/// parameter, which the host resolves to its bytes.
fn encode_host_print_argument(
    target: &str,
    args: &[SimpleExpr],
    context: &EncodeContext<'_>,
) -> Result<Vec<u8>, String> {
    let [argument] = args else {
        return Err(format!(
            "host extern '{target}' expects exactly one argument, found {}",
            args.len()
        ));
    };
    let mut encoded = Vec::new();
    if target == "print_string" {
        let text = context
            .types
            .string_literal_type_id()
            .ok_or_else(|| "web print_string needs the string type".to_string())?;
        encode_array_words(argument, text, context, &mut encoded)?;
        return Ok(encoded);
    }
    let actual = encode_expr_as(argument, None, context, &mut encoded)?;
    if !context.types.is_i32_abi_compatible(actual) {
        return Err(format!(
            "host extern '{target}' requires i32-abi-compatible argument, found type {actual}"
        ));
    }
    Ok(encoded)
}

fn resolve_call(
    target: &str,
    args: &[SimpleExpr],
    expected: Option<TypeId>,
    resolved_target: Option<&ResolvedCallTarget>,
    context: &EncodeContext<'_>,
) -> Result<(u32, Vec<u8>), String> {
    if let Some(resolved_target) = resolved_target {
        let index = match resolved_target {
            ResolvedCallTarget::Function(function_id) => context
                .resolved_function_indices
                .get(function_id)
                .copied()
                .ok_or_else(|| {
                    format!(
                        "resolved web call '{target}' references missing function id {function_id}"
                    )
                })?,
            ResolvedCallTarget::Extern(identity) => context
                .resolved_extern_import_indices
                .get(identity)
                .copied()
                .ok_or_else(|| {
                    format!(
                        "resolved web call '{target}' references missing extern declaration '{}'",
                        identity.name
                    )
                })?,
        };
        let signature = context
            .signatures
            .get(index as usize)
            .ok_or_else(|| format!("missing web signature for resolved call '{target}'"))?;
        if let ResolvedCallTarget::Extern(identity) = resolved_target {
            if signature.extern_identity.as_ref() != Some(identity) {
                return Err(format!(
                    "resolved web extern '{target}' is not bound to its exact declaration"
                ));
            }
        }
        if args.len() != signature.params.len() {
            return Err(format!(
                "web call '{target}' expected {} arguments, found {}",
                signature.params.len(),
                args.len()
            ));
        }
        if let Some(expected_type) = expected {
            if !are_call_argument_and_param_compatible(
                signature.result,
                expected_type,
                context.types,
                context.named_structs,
            ) {
                return Err(format!(
                    "resolved web call '{target}' returns type {}, incompatible with expected type {expected_type}",
                    signature.result
                ));
            }
        }
        return Ok((
            index,
            encode_call_arguments(target, args, signature, context)?,
        ));
    }

    if let Some(index) = context
        .imports
        .get(target)
        .or_else(|| context.internals.get(target))
        .copied()
    {
        let signature = context
            .signatures
            .get(index as usize)
            .ok_or_else(|| format!("missing web signature for '{target}'"))?;
        if HOST_PRINT_IMPORTS.contains(&target)
            && context.imports.contains_key(target)
            && signature.extern_identity.is_none()
        {
            return Ok((index, encode_host_print_argument(target, args, context)?));
        }
        return Ok((
            index,
            encode_call_arguments(target, args, signature, context)?,
        ));
    }
    let Some(candidates) = context.internal_overloads.get(target) else {
        return Err(format!("unknown web call '{target}'"));
    };
    let mut argument_types = Vec::with_capacity(args.len());
    for argument in args {
        if let Some(type_id) = infer_web_call_argument_type(argument, context) {
            argument_types.push(type_id);
            continue;
        }
        let type_id = if matches!(argument, SimpleExpr::StringLiteral(_)) {
            context
                .types
                .string_literal_type_id()
                .unwrap_or(TYPE_ID_I32)
        } else {
            encode_expr_as(argument, None, context, &mut Vec::new())?
        };
        argument_types.push(type_id);
    }
    let mut matches = Vec::new();
    for index in candidates {
        let Some(signature) = context.signatures.get(*index as usize) else {
            continue;
        };
        if signature.params.len() != argument_types.len() {
            continue;
        }
        if expected.is_some_and(|expected_type| {
            !are_call_argument_and_param_compatible(
                signature.result,
                expected_type,
                context.types,
                context.named_structs,
            )
        }) {
            continue;
        }
        if argument_types
            .iter()
            .zip(signature.params.iter())
            .all(|(argument, parameter)| {
                are_call_argument_and_param_compatible(
                    *argument,
                    *parameter,
                    context.types,
                    context.named_structs,
                )
            })
        {
            matches.push(*index);
        }
    }
    match matches.len() {
        1 => {
            let index = matches.pop().expect("one web overload match");
            let signature = context
                .signatures
                .get(index as usize)
                .ok_or_else(|| format!("missing web signature for '{target}'"))?;
            Ok((
                index,
                encode_call_arguments(target, args, signature, context)?,
            ))
        }
        0 => Err(format!(
            "web call '{target}' does not match any of {} overloads",
            candidates.len()
        )),
        count => Err(format!(
            "web call '{target}' is ambiguous across {count} overloads"
        )),
    }
}

fn infer_struct_view_type(value: &SimpleExpr, context: &EncodeContext<'_>) -> Option<TypeId> {
    if let Some((parent, path)) = nested_struct_source(value, context) {
        let parent_type = infer_struct_view_type(&parent, context)?;
        return context
            .struct_blocks
            .nested_struct(parent_type, path)
            .ok()
            .map(|(_, type_id)| type_id);
    }
    match value {
        SimpleExpr::Identifier(name) => context
            .locals
            .get(name)
            .filter(|binding| binding.struct_view.is_some())
            .map(|binding| binding.type_id)
            .or_else(|| {
                context
                    .struct_collections
                    .get(name)
                    .map(|binding| binding.collection_type_id)
            })
            .or_else(|| {
                receiver_struct_array(name, context)
                    .ok()
                    .flatten()
                    .map(|array| array.collection_type_id)
            })
            .or_else(|| {
                context.foreach.get(name).and_then(|binding| {
                    context
                        .locals
                        .get(&binding.collection_path)
                        .and_then(|local| {
                            named_struct_array_element_type(
                                local.type_id,
                                context.types,
                                context.named_structs,
                            )
                        })
                        .or_else(|| {
                            receiver_struct_array(&binding.collection_path, context)
                                .ok()
                                .flatten()
                                .map(|array| array.element)
                        })
                        .or_else(|| {
                            context
                                .struct_collections
                                .get(&binding.collection_path)
                                .map(|collection| collection.type_id)
                        })
                })
            })
            .or_else(|| {
                context
                    .struct_scalars
                    .get(name)
                    .map(|binding| binding.type_id)
            }),
        SimpleExpr::IndexedPath {
            collection_path,
            suffix,
            ..
        } if suffix.is_empty() => context
            .locals
            .get(collection_path)
            .and_then(|local| {
                named_struct_array_element_type(local.type_id, context.types, context.named_structs)
            })
            .or_else(|| {
                receiver_struct_array(collection_path, context)
                    .ok()
                    .flatten()
                    .map(|array| array.element)
            })
            .or_else(|| {
                context
                    .struct_collections
                    .get(collection_path)
                    .map(|binding| binding.type_id)
            }),
        _ => None,
    }
}

fn validate_web_bitwise_literal_context(
    expression: &SimpleExpr,
    expected: Option<TypeId>,
    operator: &str,
    side: &str,
    types: &TypeTable,
) -> Result<(), String> {
    let Some(type_id) = expected else {
        return Ok(());
    };
    if let Some(value) = expression.contextual_integer_literal_value() {
        return if types.integer_literal_fits(value, type_id) {
            Ok(())
        } else {
            Err(format!(
                "integer literal {value} does not fit the contextual web '{operator}' {side} type {type_id}"
            ))
        };
    }
    match expression {
        SimpleExpr::Unary { operand, .. } if operand.is_contextual_integer_expression() => {
            validate_web_bitwise_literal_context(operand, expected, operator, side, types)
        }
        SimpleExpr::Binary { lhs, op, rhs } if op.requires_integer_operands() => {
            if lhs.is_contextual_integer_expression() {
                validate_web_bitwise_literal_context(lhs, expected, operator, side, types)?;
            }
            if !op.is_shift() && rhs.is_contextual_integer_expression() {
                validate_web_bitwise_literal_context(rhs, expected, operator, side, types)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn encode_contextual_bitwise_operand(
    expression: &SimpleExpr,
    expected: Option<TypeId>,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    if let (Some(value), Some(type_id)) = (
        expression.contextual_integer_literal_value(),
        expected.filter(|type_id| context.types.integer_width_bits(*type_id).is_some()),
    ) {
        if !context.types.integer_literal_fits(value, type_id) {
            return Err(format!(
                "integer literal {value} does not fit contextual web type {type_id}"
            ));
        }
        if type_id == TYPE_ID_I64 {
            out.push(0x42);
            sleb64(value, out);
            return Ok(type_id);
        }
        out.push(0x41);
        sleb(value as i32, out);
        return Ok(type_id);
    }
    encode_expr_as(expression, expected, context, out)
}

fn encode_narrow_integer_normalization(type_id: TypeId, types: &TypeTable, out: &mut Vec<u8>) {
    let mask = match types.unsigned_integer_bits(type_id) {
        Some(8) => 0xff,
        Some(16) => 0xffff,
        _ => return,
    };
    out.push(0x41);
    sleb(mask, out);
    out.push(0x71);
}

fn bitwise_opcode(op: ExprBinaryOp, result_type: TypeId, types: &TypeTable) -> Result<u8, String> {
    if result_type == TYPE_ID_I64 {
        return match op {
            ExprBinaryOp::BitAnd => Ok(0x83),
            ExprBinaryOp::BitOr => Ok(0x84),
            ExprBinaryOp::BitXor => Ok(0x85),
            ExprBinaryOp::ShiftLeft => Ok(0x86),
            ExprBinaryOp::ShiftRight => Ok(0x87),
            _ => Err(format!("unsupported web i64 operator '{}'", op.spelling())),
        };
    }
    match op {
        ExprBinaryOp::BitAnd => Ok(0x71),
        ExprBinaryOp::BitOr => Ok(0x72),
        ExprBinaryOp::BitXor => Ok(0x73),
        ExprBinaryOp::ShiftLeft => Ok(0x74),
        ExprBinaryOp::ShiftRight if types.unsigned_integer_bits(result_type).is_some() => Ok(0x76),
        ExprBinaryOp::ShiftRight if result_type == TYPE_ID_I32 => Ok(0x75),
        ExprBinaryOp::ShiftRight => Err(format!(
            "unsupported web right-shift result type {result_type}"
        )),
        ExprBinaryOp::Add
        | ExprBinaryOp::Subtract
        | ExprBinaryOp::Multiply
        | ExprBinaryOp::Divide
        | ExprBinaryOp::Remainder => Err(format!(
            "unsupported web integer bitwise operator '{}' for type {result_type}",
            op.spelling(),
        )),
    }
}

fn encode_integer_bitwise_operands(
    lhs: &SimpleExpr,
    op: ExprBinaryOp,
    rhs: &SimpleExpr,
    expected: Option<TypeId>,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    let expected_integer =
        expected.filter(|type_id| context.types.integer_width_bits(*type_id).is_some());
    let mut lhs_bytes = Vec::new();
    let mut rhs_bytes = Vec::new();
    let (lhs_type, rhs_type) = if op.is_shift() {
        let lhs_expected = lhs
            .is_contextual_integer_expression()
            .then_some(Some(expected_integer.unwrap_or(TYPE_ID_I32)))
            .flatten();
        validate_web_bitwise_literal_context(
            lhs,
            lhs_expected,
            op.spelling(),
            "lhs",
            context.types,
        )?;
        let lhs_type =
            encode_contextual_bitwise_operand(lhs, lhs_expected, context, &mut lhs_bytes)?;
        let rhs_expected = rhs
            .is_contextual_integer_expression()
            .then_some(Some(TYPE_ID_I32))
            .flatten();
        validate_web_bitwise_literal_context(
            rhs,
            rhs_expected,
            op.spelling(),
            "rhs",
            context.types,
        )?;
        let rhs_type =
            encode_contextual_bitwise_operand(rhs, rhs_expected, context, &mut rhs_bytes)?;
        (lhs_type, rhs_type)
    } else if lhs.is_contextual_integer_expression() && rhs.is_contextual_integer_expression() {
        let contextual_lane = Some(expected_integer.unwrap_or(TYPE_ID_I32));
        validate_web_bitwise_literal_context(
            lhs,
            contextual_lane,
            op.spelling(),
            "lhs",
            context.types,
        )?;
        validate_web_bitwise_literal_context(
            rhs,
            contextual_lane,
            op.spelling(),
            "rhs",
            context.types,
        )?;
        let lhs_type =
            encode_contextual_bitwise_operand(lhs, contextual_lane, context, &mut lhs_bytes)?;
        let rhs_type =
            encode_contextual_bitwise_operand(rhs, contextual_lane, context, &mut rhs_bytes)?;
        (lhs_type, rhs_type)
    } else if lhs.is_contextual_integer_expression() {
        let rhs_type = encode_contextual_bitwise_operand(rhs, None, context, &mut rhs_bytes)?;
        let lhs_expected = context
            .types
            .integer_width_bits(rhs_type)
            .is_some()
            .then_some(rhs_type);
        validate_web_bitwise_literal_context(
            lhs,
            lhs_expected,
            op.spelling(),
            "lhs",
            context.types,
        )?;
        let lhs_type =
            encode_contextual_bitwise_operand(lhs, lhs_expected, context, &mut lhs_bytes)?;
        (lhs_type, rhs_type)
    } else {
        let lhs_type = encode_contextual_bitwise_operand(lhs, None, context, &mut lhs_bytes)?;
        let rhs_expected = rhs
            .is_contextual_integer_expression()
            .then(|| {
                context
                    .types
                    .integer_width_bits(lhs_type)
                    .is_some()
                    .then_some(lhs_type)
            })
            .flatten();
        validate_web_bitwise_literal_context(
            rhs,
            rhs_expected,
            op.spelling(),
            "rhs",
            context.types,
        )?;
        let rhs_type =
            encode_contextual_bitwise_operand(rhs, rhs_expected, context, &mut rhs_bytes)?;
        (lhs_type, rhs_type)
    };

    let lhs_width = context.types.integer_width_bits(lhs_type).ok_or_else(|| {
        format!(
            "web '{}' requires an exact builtin integer lhs, found type {lhs_type}",
            op.spelling(),
        )
    })?;
    if context.types.integer_width_bits(rhs_type).is_none() {
        return Err(format!(
            "web '{}' requires an exact builtin integer rhs, found type {rhs_type}",
            op.spelling(),
        ));
    }
    if !op.is_shift() && lhs_type != rhs_type {
        return Err(format!(
            "web '{}' requires matching integer lanes, found {lhs_type} and {rhs_type}",
            op.spelling(),
        ));
    }

    out.extend(lhs_bytes);
    out.extend(rhs_bytes);
    if op.is_shift() {
        // A shift count is taken modulo the width of the shifted lane. An
        // `i64` shifts by an `i64` count and any other lane by an `i32` one.
        if lhs_type == TYPE_ID_I64 {
            if rhs_type != TYPE_ID_I64 {
                out.push(0xad); // i64.extend_i32_u
            }
            out.push(0x42);
            sleb64(i64::from(lhs_width - 1), out);
            out.push(0x83); // i64.and
        } else {
            if rhs_type == TYPE_ID_I64 {
                out.push(0xa7); // i32.wrap_i64
            }
            out.push(0x41);
            sleb(i32::from(lhs_width - 1), out);
            out.push(0x71);
        }
    }
    Ok(lhs_type)
}

fn encode_expr_as(
    value: &SimpleExpr,
    expected: Option<TypeId>,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    match value {
        SimpleExpr::DefaultValue(type_id) => {
            match *type_id {
                TYPE_ID_F32 => {
                    out.push(0x43);
                    out.extend(0.0_f32.to_le_bytes());
                }
                TYPE_ID_F64 => {
                    out.push(0x44);
                    out.extend(0.0_f64.to_le_bytes());
                }
                TYPE_ID_I64 => out.extend([0x42, 0x00]),
                _ => out.extend([0x41, 0x00]),
            }
            Ok(*type_id)
        }
        SimpleExpr::Int(value) if expected == Some(TYPE_ID_I64) => {
            out.push(0x42);
            sleb64(*value, out);
            Ok(TYPE_ID_I64)
        }
        SimpleExpr::Int(value) => {
            // A 32-bit lane holds -2^31..=2^32-1; anything wider needs an i64 context.
            if *value < i64::from(i32::MIN) || *value > i64::from(u32::MAX) {
                return Err(format!(
                    "integer literal {value} does not fit a 32-bit lane; use an i64 context"
                ));
            }
            out.push(0x41);
            sleb(*value as i32, out);
            Ok(expected
                .filter(|type_id| is_i32_lane(*type_id))
                .unwrap_or(TYPE_ID_I32))
        }
        SimpleExpr::Float(value) => {
            let type_id = expected
                .filter(|type_id| matches!(*type_id, TYPE_ID_F32 | TYPE_ID_F64))
                .unwrap_or(TYPE_ID_F32);
            if type_id == TYPE_ID_F64 {
                out.push(0x44);
                out.extend(value.to_le_bytes());
            } else {
                out.push(0x43);
                out.extend((*value as f32).to_le_bytes());
            }
            Ok(type_id)
        }
        SimpleExpr::Bool(value) => {
            out.extend([0x41, u8::from(*value)]);
            Ok(TYPE_ID_BOOL)
        }
        SimpleExpr::StringLiteral(_) => Err(text_as_value_error()),
        SimpleExpr::ResolvedConstant {
            id,
            type_id,
            value:
                ResolvedConstantValue::Scalar {
                    bits,
                    nominal_origin,
                },
            ..
        } => {
            if *type_id == TYPE_ID_BOOL {
                let value = match *bits {
                    0 => 0,
                    1 => 1,
                    _ => return Err(format!("resolved bool constant has invalid bits {bits}")),
                };
                out.extend([0x41, value]);
            } else if *type_id == TYPE_ID_F32 {
                out.push(0x43);
                out.extend((*bits as u32).to_le_bytes());
            } else if *type_id == TYPE_ID_F64 {
                out.push(0x44);
                out.extend(bits.to_le_bytes());
            } else if *type_id == TYPE_ID_I32
                || matches!(
                    context.types.unsigned_integer_bits(*type_id),
                    Some(8 | 16 | 32)
                )
                || (nominal_origin.is_some()
                    && context
                        .types
                        .type_info(*type_id)
                        .is_some_and(|info| info.category == TypeCategory::Named))
            {
                out.push(0x41);
                sleb(*bits as u32 as i32, out);
            } else {
                let type_description = context
                    .types
                    .type_info(*type_id)
                    .map(|info| format!("{} ({:?})", info.name, info.category))
                    .unwrap_or_else(|| "unknown type".to_string());
                let origin_description = nominal_origin
                    .as_ref()
                    .map(|origin| format!("{}.{}", origin.path, origin.name))
                    .unwrap_or_else(|| "none".to_string());
                return Err(format!(
                    "resolved constant {id:?} has unsupported scalar type id {type_id} ({type_description}; nominal origin: {origin_description})"
                ));
            }
            Ok(*type_id)
        }
        SimpleExpr::ResolvedConstant {
            value: ResolvedConstantValue::AssetPaths(_),
            ..
        } => Err("AssetPaths has no runtime value; use count() or path(index)".to_string()),
        SimpleExpr::ResolvedConstant {
            value: ResolvedConstantValue::String(_),
            ..
        } => Err(text_as_value_error()),
        SimpleExpr::Identifier(name) => {
            if let Some((binding, suffix)) = foreach_path(context, name) {
                encode_foreach_load(binding, suffix, context, out)
            } else if let Some((binding, suffix)) = local_collection_meta(context, name) {
                if let Some(owned) = binding.owned_fixed {
                    if suffix != "max_length" {
                        return Err(format!(
                            "web local fixed array metadata '{suffix}' is unsupported; use '.max_length'"
                        ));
                    }
                    out.push(0x41);
                    sleb(owned.len as i32, out);
                    return Ok(TYPE_ID_I32);
                }
                if is_named_struct_array_type(binding.type_id, context.types, context.named_structs)
                {
                    if suffix != "max_length" {
                        return Err(format!(
                            "web named-struct array metadata '{suffix}' is unsupported"
                        ));
                    }
                    let view = binding.struct_view.ok_or_else(|| {
                        "web named-struct array is missing view metadata".to_string()
                    })?;
                    out.push(0x20);
                    uleb(view.len, out);
                    return Ok(TYPE_ID_I32);
                }
                encode_array_meta_load(binding.index, suffix, out)?;
                Ok(TYPE_ID_I32)
            } else if let Some(len) = receiver_struct_collection_meta_len(name, context)? {
                out.push(0x41);
                sleb(len, out);
                Ok(TYPE_ID_I32)
            } else if let Some(len) = receiver_array_meta_len(name, context)? {
                out.push(0x41);
                sleb(len, out);
                Ok(TYPE_ID_I32)
            } else if let Some((binding, suffix)) = local_struct_path(context, name) {
                encode_struct_field_load(binding, suffix, context, out)
            } else if let Some(binding) = context.locals.get(name) {
                if binding.struct_view.is_some() {
                    return Err(format!(
                        "web struct view '{name}' requires a struct parameter or field access"
                    ));
                }
                out.push(0x20);
                uleb(binding.index, out);
                Ok(binding.type_id)
            } else if let Some(index) = context.globals.get(name).filter(|_| {
                context
                    .memory
                    .get(name)
                    .is_some_and(|binding| !binding.scalar)
            }) {
                // A collection metadata global and a user SoA lane can share
                // the same flattened path, such as `actors.max_length`. The
                // exact global binding represents the unindexed metadata
                // expression; indexed field access still resolves through
                // its separate memory lane in the IndexedPath branch.
                out.push(0x23);
                uleb(*index, out);
                global_type(context, name)
            } else if let Some(binding) = context.memory.get(name) {
                if binding.scalar {
                    encode_scalar_memory_load(binding, out)?;
                    Ok(binding.type_id)
                } else {
                    Err(format!(
                        "web array '{name}' cannot be used as a single value"
                    ))
                }
            } else if let Some(index) = context.globals.get(name) {
                out.push(0x23);
                uleb(*index, out);
                global_type(context, name)
            } else if let Some(value) = context.constants.get(name) {
                encode_constant(value, out)
            } else {
                Err(format!("unknown web value '{name}'"))
            }
        }
        SimpleExpr::Call {
            target,
            args,
            resolved_target,
            ..
        } => {
            if let Some(op) = byte_op_call(target, resolved_target.as_ref()) {
                return encode_byte_op_call(op, args, context, out);
            }
            if resolved_target.is_none() {
                if asset_path_call(target, args).is_some() {
                    return Err(text_as_value_error());
                }
                if is_inline_intrinsic(target) {
                    return encode_inline_intrinsic(target, args, context, out);
                }
            }
            let (index, encoded_args) =
                resolve_call(target, args, expected, resolved_target.as_ref(), context)?;
            let signature = context
                .signatures
                .get(index as usize)
                .ok_or_else(|| format!("missing web signature for '{target}'"))?;
            out.extend(encoded_args);
            if let Some(ResolvedCallTarget::Function(function_id)) = resolved_target {
                if encode_inlined_call(*function_id, context, out)? {
                    return Ok(signature.result);
                }
            }
            out.push(0x10);
            uleb(index, out);
            if !signature.import
                && is_wasm_array_type(signature.result, context.types, context.named_structs)
            {
                // A single-value use (a discarded result) keeps one word.
                out.extend([0x1a; (ARRAY_WORDS - 1) as usize]);
            }
            Ok(signature.result)
        }
        SimpleExpr::Unary {
            op: ExprUnaryOp::Negate,
            operand,
        } => {
            let negated = SimpleExpr::Unary {
                op: ExprUnaryOp::Negate,
                operand: operand.clone(),
            };
            let wraps_unsigned_literal = matches!(operand.as_ref(), SimpleExpr::Int(_))
                && expected
                    .is_some_and(|type_id| context.types.unsigned_integer_bits(type_id).is_some());
            if let Some(value) = negated
                .contextual_integer_literal_value()
                .filter(|_| !wraps_unsigned_literal)
            {
                let type_id = expected
                    .filter(|type_id| context.types.integer_width_bits(*type_id).is_some())
                    .unwrap_or(TYPE_ID_I32);
                if !context.types.integer_literal_fits(value, type_id) {
                    return Err(format!(
                        "integer literal {value} does not fit contextual web type {type_id}"
                    ));
                }
                if type_id == TYPE_ID_I64 {
                    out.push(0x42);
                    sleb64(value, out);
                    return Ok(type_id);
                }
                out.push(0x41);
                sleb(value as i32, out);
                return Ok(type_id);
            }

            let operand_expected = expected.filter(|type_id| {
                context.types.integer_width_bits(*type_id).is_some()
                    || matches!(*type_id, TYPE_ID_F32 | TYPE_ID_F64)
            });
            let mut operand_bytes = Vec::new();
            let operand_type =
                encode_expr_as(operand, operand_expected, context, &mut operand_bytes)?;
            if operand_type == TYPE_ID_F32 {
                out.extend(operand_bytes);
                out.push(0x8c); // f32.neg
                return Ok(TYPE_ID_F32);
            }
            if operand_type == TYPE_ID_F64 {
                out.extend(operand_bytes);
                out.push(0x9a); // f64.neg
                return Ok(TYPE_ID_F64);
            }
            if operand_type == TYPE_ID_I64 {
                out.extend([0x42, 0x00]);
                out.extend(operand_bytes);
                out.push(0x7d); // i64.sub
                return Ok(TYPE_ID_I64);
            }
            if context.types.integer_width_bits(operand_type).is_some() {
                out.push(0x41);
                sleb(0, out);
                out.extend(operand_bytes);
                out.push(0x6b); // i32.sub
                encode_narrow_integer_normalization(operand_type, context.types, out);
                return Ok(operand_type);
            }
            Err(format!(
                "web '{}' requires a numeric operand, found type {operand_type}",
                ExprUnaryOp::Negate.spelling()
            ))
        }
        SimpleExpr::Unary {
            op: ExprUnaryOp::BitwiseNot,
            operand,
        } => {
            let operand_expected = operand
                .is_contextual_integer_expression()
                .then_some(Some(
                    expected
                        .filter(|type_id| context.types.integer_width_bits(*type_id).is_some())
                        .unwrap_or(TYPE_ID_I32),
                ))
                .flatten();
            validate_web_bitwise_literal_context(
                operand,
                operand_expected,
                ExprUnaryOp::BitwiseNot.spelling(),
                "operand",
                context.types,
            )?;
            let operand_type =
                encode_contextual_bitwise_operand(operand, operand_expected, context, out)?;
            if context.types.integer_width_bits(operand_type).is_none() {
                return Err(format!(
                    "web '{}' requires an exact builtin integer operand, found type {operand_type}",
                    ExprUnaryOp::BitwiseNot.spelling(),
                ));
            }
            if operand_type == TYPE_ID_I64 {
                out.push(0x42);
                sleb64(-1, out);
                out.push(0x85); // i64.xor
                return Ok(TYPE_ID_I64);
            }
            out.push(0x41);
            sleb(-1, out);
            out.push(0x73);
            encode_narrow_integer_normalization(operand_type, context.types, out);
            Ok(operand_type)
        }
        SimpleExpr::Binary { lhs, op, rhs } => {
            if op.requires_integer_operands() {
                let result_type =
                    encode_integer_bitwise_operands(lhs, *op, rhs, expected, context, out)?;
                let opcode = bitwise_opcode(*op, result_type, context.types)?;
                out.push(opcode);
                encode_narrow_integer_normalization(result_type, context.types, out);
                return Ok(result_type);
            }
            let result_type = encode_binary_operands(lhs, rhs, expected, context, out)?;
            let assign_op = match op {
                ExprBinaryOp::Add => AssignOp::Add,
                ExprBinaryOp::Subtract => AssignOp::Sub,
                ExprBinaryOp::Multiply => AssignOp::Mul,
                ExprBinaryOp::Divide => AssignOp::Div,
                ExprBinaryOp::Remainder => AssignOp::Mod,
                ExprBinaryOp::ShiftLeft
                | ExprBinaryOp::ShiftRight
                | ExprBinaryOp::BitAnd
                | ExprBinaryOp::BitXor
                | ExprBinaryOp::BitOr => {
                    unreachable!("integer-only operators returned above")
                }
            };
            encode_arithmetic(assign_op, result_type, context.types, out)?;
            Ok(result_type)
        }
        SimpleExpr::Condition(condition) => {
            encode_condition(condition, context, out)?;
            Ok(TYPE_ID_BOOL)
        }
        SimpleExpr::IndexedPath {
            collection_path,
            index,
            suffix,
            nested_index,
        } => {
            if let Some(nested_index) = nested_index {
                let binding = memory_binding(context, collection_path, suffix)?;
                let (outer_len, inner_len) =
                    nested_array_dimensions(context, collection_path, suffix)?;
                let offset = encode_nested_memory_address(
                    binding,
                    index,
                    nested_index,
                    outer_len,
                    inner_len,
                    context,
                    out,
                )?;
                encode_memory_load_at(binding.type_id, offset, out)?;
                return Ok(binding.type_id);
            }
            if suffix.is_empty()
                && expected.is_some_and(|type_id| {
                    is_wasm_struct_view_type(type_id, context.types, context.named_structs)
                })
            {
                let _ = receiver_array_binding(context, collection_path, suffix)?;
                return Err(format!(
                    "web struct collection element '{collection_path}' requires view context"
                ));
            }
            if let Some(binding) = local_named_struct_array_binding(context, collection_path)? {
                if suffix.is_empty() {
                    return Err(format!(
                        "web named-struct array element '{collection_path}' requires view context"
                    ));
                }
                let field =
                    encode_local_struct_array_address(&binding, suffix, index, context, out)?;
                encode_memory_load(field.type_id, out)?;
                return Ok(field.type_id);
            }
            if suffix.is_empty() {
                if let Some(local) = context.locals.get(collection_path).copied() {
                    return encode_local_collection_load(local, index, context, out);
                }
            }
            if let Some(binding) = receiver_array_binding(context, collection_path, suffix)? {
                encode_receiver_array_address(&binding, index, context, out)?;
                encode_memory_load(binding.element_type, out)?;
                return Ok(binding.element_type);
            }
            let binding = memory_binding(context, collection_path, suffix)?;
            let offset = encode_memory_address(binding, index, context, out)?;
            encode_memory_load_at(binding.type_id, offset, out)?;
            Ok(binding.type_id)
        }
    }
}

/// Expands the callee's body in place when it is `@inline` or small enough.
/// The physical arguments are already on the stack, in order. Returns `false`
/// when the call must stay a call, leaving the stack untouched.
///
/// The body runs inside one block whose result is the callee's return value;
/// a `return` in the body branches to the end of that block.
fn encode_inlined_call(
    function_id: FunctionId,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<bool, String> {
    let state = context.inline;
    let Some(body) = state.bodies.get(&function_id) else {
        return Ok(false);
    };
    if context.inline_stack.contains(&function_id) {
        if body.requested {
            return Err(format!(
                "@inline function '{}' cannot be expanded inside itself",
                body.name
            ));
        }
        return Ok(false);
    }
    if !body.requested {
        // The emitted function itself is the first entry of the stack.
        if context.inline_stack.len() > INLINE_AUTO_DEPTH
            || body.weight > state.remaining_auto_weight.get()
        {
            return Ok(false);
        }
        state
            .remaining_auto_weight
            .set(state.remaining_auto_weight.get() - body.weight);
    }

    // Parameters: the same slots a call would fill, as fresh locals.
    let mut parameter_types = Vec::new();
    let mut parameters = Vec::new();
    for type_id in &body.params {
        let is_view = is_wasm_struct_view_type(*type_id, context.types, context.named_structs);
        parameters.push((parameter_types.len() as u32, *type_id, is_view));
        if is_view {
            parameter_types.extend([I32, I32, I32]);
        } else if is_wasm_array_type(*type_id, context.types, context.named_structs) {
            parameter_types.extend([I32; ARRAY_WORDS as usize]);
        } else {
            parameter_types.push(wasm_value_type(*type_id)?);
        }
    }
    let first_parameter = state.add_locals(&parameter_types)?;
    for offset in (0..parameter_types.len() as u32).rev() {
        out.push(0x21);
        uleb(first_parameter + offset, out);
    }
    let mut locals = BTreeMap::new();
    for (name, (offset, type_id, is_view)) in body.param_names.iter().zip(parameters) {
        let index = first_parameter + offset;
        locals.insert(
            name.clone(),
            LocalBinding {
                index,
                type_id,
                struct_view: is_view.then_some(StructViewBinding {
                    index: index + 1,
                    len: index + 2,
                }),
                owned_fixed: None,
            },
        );
    }

    // The body's own locals and temporaries.
    let mut declarations = Vec::new();
    collect_locals(&body.statements, &mut declarations)?;
    let mut declared_types = Vec::new();
    let mut declaration_bindings = BTreeMap::new();
    let mut cursor = state.add_locals(&[])?;
    bind_declared_locals(
        &declarations,
        &mut cursor,
        &mut declared_types,
        &mut declaration_bindings,
        context.types,
        context.named_structs,
    )?;
    state.add_locals(&declared_types)?;
    let scratch = ScratchLocals::starting_at(state.add_locals(&ScratchLocals::TYPES)?);

    let range_facts = RangeFacts::analyze(
        &body.statements,
        body.param_names
            .iter()
            .map(String::as_str)
            .zip(body.params.iter().copied()),
        &|name| {
            web_range_named_value(
                name,
                context.constants,
                context.memory,
                context.struct_collections,
            )
        },
        &|struct_type, field| {
            struct_field_capacity(context.types, context.named_structs, struct_type, field)
        },
    );
    let mut inner = context.clone();
    inner.range_facts = &range_facts;
    inner.locals = locals;
    inner.declaration_bindings = &declaration_bindings;
    inner.return_type = body.return_type;
    inner.scratch = scratch;
    inner.foreach = BTreeMap::new();
    inner.continue_depth = None;
    inner.return_depth = Some(0);
    inner.inline_stack.push(function_id);

    out.push(0x02);
    out.push(if body.return_type == TYPE_ID_VOID {
        0x40
    } else {
        wasm_value_type(body.return_type)?
    });
    encode_statements(&body.statements, &mut inner, out)?;
    if body.return_type != TYPE_ID_VOID && !ends_with_explicit_return(&body.statements) {
        // Every path returned through a branch; the block still needs a value
        // for the path the validator cannot rule out.
        encode_zero(body.return_type, out)?;
    }
    out.push(0x0b);
    Ok(true)
}

fn is_inline_intrinsic(target: &str) -> bool {
    matches!(
        target,
        "enum_to_i32"
            | "enum_from_i32"
            | "enum_has_i32"
            | "i32_to_f32"
            | "f32_to_i32"
            | "f32_sqrt"
            | "f32_abs"
            | "f32_floor"
            | "f32_ceil"
            | "f64_floor"
            | "f64_ceil"
            | "f32_min"
            | "f32_max"
            | "f64_sqrt"
            | "f64_abs"
            | "f64_min"
            | "f64_max"
            | "f32_to_bits"
            | "i32_to_i64"
            | "u32_to_i64"
            | "i64_to_i32"
            | "fixed32_from_i32"
            | "fixed32_to_i32"
            | "fixed32_mul"
            | "fixed32_div"
            | "fixed32_from_ratio"
    )
}

/// The generated operation a call names, unless it resolved to a program
/// function that happens to share the name.
fn byte_op_call(target: &str, resolved: Option<&ResolvedCallTarget>) -> Option<ByteOp> {
    if matches!(resolved, Some(ResolvedCallTarget::Function(_))) {
        return None;
    }
    ByteOp::from_extern_name(target)
}

/// A call to a generated bulk byte operation: the array handle, then the range.
fn encode_byte_op_call(
    op: ByteOp,
    args: &[SimpleExpr],
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    let index = *context
        .byte_ops
        .get(&op)
        .ok_or_else(|| format!("missing web bulk byte operation {op:?}"))?;
    if args.len() != op.parameter_count() {
        return Err(format!(
            "web bulk byte operation {op:?} expects {} argument(s), found {}",
            op.parameter_count(),
            args.len()
        ));
    }
    for (position, argument) in args.iter().enumerate() {
        match op.argument_type(position) {
            Some(type_id) => {
                encode_expr_as(argument, Some(type_id), context, out)?;
            }
            None => {
                let bytes = context
                    .types
                    .resolve("u8[]")
                    .ok_or_else(|| "web byte operations need the u8[] type".to_string())?;
                encode_array_words(argument, bytes, context, out)?;
            }
        }
    }
    out.push(0x10);
    uleb(index, out);
    Ok(if op.returns_index() {
        TYPE_ID_I32
    } else {
        TYPE_ID_VOID
    })
}

/// `br_table` over `paths` on the index `index_code` pushes, yielding
/// `value(path)`. Any other index, including a negative one, traps.
fn emit_path_select(
    paths: &[String],
    index_code: &[u8],
    value: impl Fn(&str) -> Result<i32, String>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    const BLOCK: u8 = 0x02;
    const VOID: u8 = 0x40;
    const I32_RESULT: u8 = 0x7f;
    const END: u8 = 0x0b;
    let count = u32::try_from(paths.len()).map_err(|_| "too many asset paths".to_string())?;
    // One result block, one trap block, then one block per path.
    out.extend([BLOCK, I32_RESULT, BLOCK, VOID]);
    for _ in 0..count {
        out.extend([BLOCK, VOID]);
    }
    out.extend_from_slice(index_code);
    out.push(0x0e);
    uleb(count, out);
    for label in 0..=count {
        uleb(label, out);
    }
    for (position, path) in (0..count).zip(paths) {
        out.push(END);
        out.push(0x41);
        sleb(value(path)?, out);
        // Skip the remaining path blocks and the trap block.
        out.push(0x0c);
        uleb(count - position, out);
    }
    out.extend([END, 0x00, END]);
    Ok(())
}

/// `PATHS.path(index)` as array words: the selected literal's handle, then its
/// bytes, length and the header cells, all from its header address.
fn encode_asset_path_words(
    paths: &[String],
    index: &SimpleExpr,
    expected: TypeId,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    let index_local = context.inline.add_locals(&[I32, I32])?;
    let header_local = index_local + 1;
    encode_expr_as(index, Some(TYPE_ID_I32), context, out)?;
    out.push(0x21);
    uleb(index_local, out);
    let mut index_code = vec![0x20];
    uleb(index_local, &mut index_code);
    let header = |path: &str| {
        context
            .string_literal_memory
            .get(&hash_string_literal(path))
            .map(|literal| literal.offset as i32 - STRING_LITERAL_HEADER as i32)
            .ok_or_else(|| format!("web asset path '{path}' has no literal storage"))
    };
    emit_path_select(paths, &index_code, header, out)?;
    out.push(0x21);
    uleb(header_local, out);
    let get_header = |out: &mut Vec<u8>| {
        out.push(0x20);
        uleb(header_local, out);
    };
    // data = header + 8; len = the literal's length; then the two cells.
    get_header(out);
    push_i32(STRING_LITERAL_HEADER as i32, out);
    out.push(0x6a);
    get_header(out);
    encode_memory_load(TYPE_ID_I32, out)?;
    get_header(out);
    get_header(out);
    push_i32(4, out);
    out.push(0x6a);
    Ok(expected)
}

fn require_enum_intrinsic_type(
    target: &str,
    type_id: TypeId,
    context: &EncodeContext<'_>,
) -> Result<(), String> {
    if is_enum_type(type_id, context.types, context.constants) {
        Ok(())
    } else {
        Err(format!(
            "compiler intrinsic '{target}' requires an enum, found type {type_id}"
        ))
    }
}

/// Pushes 1 when the i32 in the `enum_value` local is a member of `enum_type`, else 0.
fn encode_enum_membership(enum_type: TypeId, context: &EncodeContext<'_>, out: &mut Vec<u8>) {
    out.extend([0x41, 0]);
    for (low, high) in enum_member_ranges(enum_type, context.constants) {
        out.push(0x20);
        uleb(context.enum_value, out);
        out.push(0x41);
        sleb(low, out);
        out.push(0x6b);
        out.push(0x41);
        sleb(high.wrapping_sub(low), out);
        out.extend([0x4d, 0x72]);
    }
}

fn encode_inline_intrinsic(
    target: &str,
    args: &[SimpleExpr],
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<TypeId, String> {
    let expected = if matches!(
        target,
        "enum_from_i32"
            | "enum_has_i32"
            | "fixed32_mul"
            | "fixed32_div"
            | "fixed32_from_ratio"
            | "f32_min"
            | "f32_max"
            | "f64_min"
            | "f64_max"
    ) {
        2
    } else {
        1
    };
    if args.len() != expected {
        return Err(format!(
            "compiler intrinsic '{target}' expects {expected} argument(s), found {}",
            args.len()
        ));
    }
    match target {
        "enum_to_i32" => {
            // An enum value already is its i32 member value.
            let actual = encode_expr_as(&args[0], None, context, out)?;
            if !is_enum_type(actual, context.types, context.constants) {
                return Err(format!(
                    "compiler intrinsic 'enum_to_i32' requires an enum argument, found type {actual}"
                ));
            }
            Ok(TYPE_ID_I32)
        }
        "enum_from_i32" => {
            // enum_from_i32(value, fallback): select(value, fallback, is_member).
            encode_exact_i32_arg(&args[0], context, out)?;
            let enum_type = encode_expr_as(&args[1], None, context, out)?;
            require_enum_intrinsic_type(target, enum_type, context)?;
            out.push(0x21);
            uleb(context.enum_fallback, out);
            out.push(0x22);
            uleb(context.enum_value, out);
            out.push(0x20);
            uleb(context.enum_fallback, out);
            encode_enum_membership(enum_type, context, out);
            out.push(0x1b);
            Ok(enum_type)
        }
        "enum_has_i32" => {
            // enum_has_i32(example, value): the example only names the enum.
            let enum_type = encode_expr_as(&args[0], None, context, out)?;
            require_enum_intrinsic_type(target, enum_type, context)?;
            out.push(0x1a);
            encode_exact_i32_arg(&args[1], context, out)?;
            out.push(0x21);
            uleb(context.enum_value, out);
            encode_enum_membership(enum_type, context, out);
            Ok(TYPE_ID_BOOL)
        }
        "i32_to_f32" => {
            let actual = encode_expr_as(&args[0], Some(TYPE_ID_I32), context, out)?;
            require_same_type(TYPE_ID_I32, actual, "intrinsic argument")?;
            out.push(0xb2);
            Ok(TYPE_ID_F32)
        }
        "f32_to_i32" => {
            let actual = encode_expr_as(&args[0], Some(TYPE_ID_F32), context, out)?;
            require_same_type(TYPE_ID_F32, actual, "intrinsic argument")?;
            out.push(0xa8);
            Ok(TYPE_ID_I32)
        }
        "f32_sqrt" => {
            let actual = encode_expr_as(&args[0], Some(TYPE_ID_F32), context, out)?;
            require_same_type(TYPE_ID_F32, actual, "intrinsic argument")?;
            out.push(0x91);
            Ok(TYPE_ID_F32)
        }
        "f32_abs" | "f32_floor" | "f32_ceil" | "f32_min" | "f32_max" | "f64_sqrt" | "f64_abs"
        | "f64_floor" | "f64_ceil" | "f64_min" | "f64_max" => {
            // The Wasm instruction for each has the same IEEE 754 result as
            // the native one: NaN-propagating min/max that order -0 below +0.
            let (lane, opcode) = match target {
                "f32_abs" => (TYPE_ID_F32, 0x8b),
                "f32_ceil" => (TYPE_ID_F32, 0x8d),
                "f32_floor" => (TYPE_ID_F32, 0x8e),
                "f64_ceil" => (TYPE_ID_F64, 0x9b),
                "f64_floor" => (TYPE_ID_F64, 0x9c),
                "f32_min" => (TYPE_ID_F32, 0x96),
                "f32_max" => (TYPE_ID_F32, 0x97),
                "f64_abs" => (TYPE_ID_F64, 0x99),
                "f64_sqrt" => (TYPE_ID_F64, 0x9f),
                "f64_min" => (TYPE_ID_F64, 0xa4),
                _ => (TYPE_ID_F64, 0xa5),
            };
            for argument in args {
                let actual = encode_expr_as(argument, Some(lane), context, out)?;
                require_same_type(lane, actual, "intrinsic argument")?;
            }
            out.push(opcode);
            Ok(lane)
        }
        "i32_to_i64" | "u32_to_i64" => {
            let (from, opcode) = if target == "i32_to_i64" {
                (TYPE_ID_I32, 0xac) // i64.extend_i32_s
            } else {
                (TYPE_ID_U32, 0xad) // i64.extend_i32_u
            };
            let actual = encode_expr_as(&args[0], Some(from), context, out)?;
            if actual != from {
                return Err(format!(
                    "web conversion '{target}' requires type {from}, found {actual}"
                ));
            }
            out.push(opcode);
            Ok(TYPE_ID_I64)
        }
        "i64_to_i32" => {
            let actual = encode_expr_as(&args[0], Some(TYPE_ID_I64), context, out)?;
            if actual != TYPE_ID_I64 {
                return Err(format!(
                    "web conversion 'i64_to_i32' requires i64, found type {actual}"
                ));
            }
            out.push(0xa7); // i32.wrap_i64
            Ok(TYPE_ID_I32)
        }
        "f32_to_bits" => {
            let actual = encode_expr_as(&args[0], Some(TYPE_ID_F32), context, out)?;
            require_same_type(TYPE_ID_F32, actual, "intrinsic argument")?;
            out.push(0xbc);
            Ok(TYPE_ID_I32)
        }
        "fixed32_from_i32" => {
            encode_exact_i32_arg(&args[0], context, out)?;
            out.extend([0x41, 16, 0x74]);
            Ok(TYPE_ID_I32)
        }
        "fixed32_to_i32" => {
            encode_exact_i32_arg(&args[0], context, out)?;
            out.push(0x41);
            sleb(65_536, out);
            out.push(0x6d);
            Ok(TYPE_ID_I32)
        }
        "fixed32_mul" => {
            encode_exact_i32_arg(&args[0], context, out)?;
            out.push(0xac);
            encode_exact_i32_arg(&args[1], context, out)?;
            out.extend([0xac, 0x7e, 0x42]);
            sleb64(65_536, out);
            out.extend([0x7f, 0xa7]);
            Ok(TYPE_ID_I32)
        }
        "fixed32_div" | "fixed32_from_ratio" => {
            encode_exact_i32_arg(&args[0], context, out)?;
            out.extend([0xac, 0x42]);
            sleb64(16, out);
            out.push(0x86);
            encode_exact_i32_arg(&args[1], context, out)?;
            out.extend([0xac, 0x7f, 0xa7]);
            Ok(TYPE_ID_I32)
        }
        _ => Err(format!("unknown web intrinsic '{target}'")),
    }
}

fn encode_exact_i32_arg(
    value: &SimpleExpr,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let actual = encode_expr_as(value, Some(TYPE_ID_I32), context, out)?;
    if actual != TYPE_ID_I32 {
        return Err(format!(
            "web deterministic numeric intrinsic requires exact i32 argument, found {actual}"
        ));
    }
    Ok(())
}

fn encode_constant(value: &ConstantValue, out: &mut Vec<u8>) -> Result<TypeId, String> {
    match value {
        ConstantValue::I32 { value, type_id } => {
            out.push(0x41);
            sleb(*value, out);
            Ok(*type_id)
        }
        ConstantValue::Bool(value) => {
            out.extend([0x41, u8::from(*value)]);
            Ok(TYPE_ID_BOOL)
        }
        ConstantValue::F32(value) => {
            out.push(0x43);
            out.extend(value.to_le_bytes());
            Ok(TYPE_ID_F32)
        }
        ConstantValue::F64(value) => {
            out.push(0x44);
            out.extend(value.to_le_bytes());
            Ok(TYPE_ID_F64)
        }
        ConstantValue::String { .. } => Err(text_as_value_error()),
        ConstantValue::AssetPaths { .. } => {
            Err("AssetPaths has no runtime value; use count() or path(index)".to_string())
        }
    }
}

fn encode_condition(
    value: &SimpleCondition,
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    match value {
        SimpleCondition::Comparison { lhs, op, rhs } => {
            let operand_types = [lhs, rhs].map(|operand| comparison_operand_type(operand, context));
            if operand_types
                .iter()
                .flatten()
                .any(|type_id| context.types.is_array_or_text(*type_id))
            {
                let [lhs_type, rhs_type] =
                    operand_types.map(|type_id| type_id.unwrap_or(TYPE_ID_VOID));
                if let Some(error) = array_comparison_error(*op, lhs_type, rhs_type, context.types)
                {
                    return Err(error);
                }
                return encode_text_comparison(
                    *op,
                    [(lhs, lhs_type), (rhs, rhs_type)],
                    context,
                    out,
                );
            }
            if is_wide_literal(lhs) {
                // `4294967296 < value`: the literal takes the `i64` lane of
                // the other side. Both are encoded in order into buffers, so
                // the right side is only probed first when it is an `i64`.
                let mut probe = Vec::new();
                if encode_expr(rhs, context, &mut probe)? == TYPE_ID_I64 {
                    let lhs_type = encode_expr_as(lhs, Some(TYPE_ID_I64), context, out)?;
                    out.extend(probe);
                    out.push(comparison_opcode(*op, lhs_type)?);
                    return Ok(());
                }
            }
            let lhs_type = encode_expr(lhs, context, out)?;
            let rhs_type = encode_expr_as(rhs, Some(lhs_type), context, out)?;
            require_same_type(lhs_type, rhs_type, "comparison")?;
            out.push(comparison_opcode(*op, lhs_type)?);
        }
        SimpleCondition::Expr(value) => {
            encode_expr(value, context, out)?;
        }
        SimpleCondition::And(lhs, rhs) => {
            encode_condition(lhs, context, out)?;
            out.extend([0x04, I32]);
            encode_condition(rhs, context, out)?;
            out.extend([0x05, 0x41, 0, 0x0b]);
        }
        SimpleCondition::Or(lhs, rhs) => {
            encode_condition(lhs, context, out)?;
            out.extend([0x04, I32, 0x41, 1, 0x05]);
            encode_condition(rhs, context, out)?;
            out.push(0x0b);
        }
        SimpleCondition::Not(value) => {
            encode_condition(value, context, out)?;
            out.push(0x45);
        }
    }
    Ok(())
}

/// The type of a comparison operand, when it is known without encoding it.
fn comparison_operand_type(value: &SimpleExpr, context: &EncodeContext<'_>) -> Option<TypeId> {
    let SimpleExpr::Call {
        target,
        args,
        resolved_target,
        ..
    } = value
    else {
        return infer_web_call_argument_type(value, context);
    };
    match resolved_target {
        Some(ResolvedCallTarget::Function(id)) => context
            .resolved_function_indices
            .get(id)
            .and_then(|index| context.signatures.get(*index as usize))
            .map(|signature| signature.result),
        None if asset_path_call(target, args).is_some() => context.types.string_literal_type_id(),
        _ => None,
    }
}

/// `==` or `!=` on two texts: equal `.length`, then byte by byte.
fn encode_text_comparison(
    op: ComparisonOp,
    operands: [(&SimpleExpr, TypeId); 2],
    context: &EncodeContext<'_>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    const BLOCK: u8 = 0x02;
    const LOOP: u8 = 0x03;
    const VOID: u8 = 0x40;
    const END: u8 = 0x0b;
    const BR: u8 = 0x0c;
    const BR_IF: u8 = 0x0d;
    const I32_NE: u8 = 0x47;
    const I32_GT_U: u8 = 0x4b;
    const I32_GE_U: u8 = 0x4f;
    const I32_ADD: u8 = 0x6a;
    let words = context
        .inline
        .add_locals(&[I32; 2 * ARRAY_WORDS as usize + 3])?;
    let sides = [words, words + ARRAY_WORDS];
    let lengths = [words + 2 * ARRAY_WORDS, words + 2 * ARRAY_WORDS + 1];
    let index = words + 2 * ARRAY_WORDS + 2;
    let get = |local: u32, out: &mut Vec<u8>| {
        out.push(0x20);
        uleb(local, out);
    };
    let set = |local: u32, out: &mut Vec<u8>| {
        out.push(0x21);
        uleb(local, out);
    };
    for ((operand, type_id), first) in operands.into_iter().zip(sides) {
        encode_array_words(operand, type_id, context, out)?;
        set_array_words(first, out);
    }
    for (first, length) in sides.into_iter().zip(lengths) {
        encode_array_meta_load(first, "length", out)?;
        set(length, out);
        // `.length` is writable, so it must not reach past the text's storage.
        get(length, out);
        get(first + ARRAY_LEN, out);
        out.extend([I32_GT_U, 0x04, VOID, 0x00, END]);
    }
    // The outer block yields the answer; the inner one is left when they differ.
    let (equal, different) = match op {
        ComparisonOp::Eq => (1, 0),
        _ => (0, 1),
    };
    out.extend([BLOCK, I32, BLOCK, VOID]);
    get(lengths[0], out);
    get(lengths[1], out);
    out.extend([I32_NE, BR_IF, 0]);
    push_i32(0, out);
    set(index, out);
    out.extend([BLOCK, VOID, LOOP, VOID]);
    get(index, out);
    get(lengths[0], out);
    out.extend([I32_GE_U, BR_IF, 1]);
    for first in sides {
        get(first + ARRAY_DATA, out);
        get(index, out);
        out.push(I32_ADD);
        encode_memory_load(TYPE_ID_U8, out)?;
    }
    out.extend([I32_NE, BR_IF, 2]);
    get(index, out);
    push_i32(1, out);
    out.push(I32_ADD);
    set(index, out);
    out.extend([BR, 0, END, END]);
    push_i32(equal, out);
    out.extend([BR, 1, END]);
    push_i32(different, out);
    out.push(END);
    Ok(())
}

/// An integer literal, possibly negated.
fn is_wide_literal(expression: &SimpleExpr) -> bool {
    match expression {
        SimpleExpr::Int(_) => true,
        SimpleExpr::Unary {
            op: ExprUnaryOp::Negate,
            operand,
        } => is_wide_literal(operand),
        _ => false,
    }
}

fn comparison_opcode(op: ComparisonOp, type_id: TypeId) -> Result<u8, String> {
    match (op, wasm_value_type(type_id)?) {
        (ComparisonOp::Eq, I32) => Ok(0x46),
        (ComparisonOp::Ne, I32) => Ok(0x47),
        (ComparisonOp::Lt, I32) if is_unsigned_i32_lane(type_id) => Ok(0x49),
        (ComparisonOp::Lt, I32) => Ok(0x48),
        (ComparisonOp::Gt, I32) if is_unsigned_i32_lane(type_id) => Ok(0x4b),
        (ComparisonOp::Gt, I32) => Ok(0x4a),
        (ComparisonOp::Le, I32) if is_unsigned_i32_lane(type_id) => Ok(0x4d),
        (ComparisonOp::Le, I32) => Ok(0x4c),
        (ComparisonOp::Ge, I32) if is_unsigned_i32_lane(type_id) => Ok(0x4f),
        (ComparisonOp::Ge, I32) => Ok(0x4e),
        (ComparisonOp::Eq, I64) => Ok(0x51),
        (ComparisonOp::Ne, I64) => Ok(0x52),
        (ComparisonOp::Lt, I64) => Ok(0x53),
        (ComparisonOp::Gt, I64) => Ok(0x55),
        (ComparisonOp::Le, I64) => Ok(0x57),
        (ComparisonOp::Ge, I64) => Ok(0x59),
        (ComparisonOp::Eq, F32) => Ok(0x5b),
        (ComparisonOp::Ne, F32) => Ok(0x5c),
        (ComparisonOp::Lt, F32) => Ok(0x5d),
        (ComparisonOp::Gt, F32) => Ok(0x5e),
        (ComparisonOp::Le, F32) => Ok(0x5f),
        (ComparisonOp::Ge, F32) => Ok(0x60),
        (ComparisonOp::Eq, F64) => Ok(0x61),
        (ComparisonOp::Ne, F64) => Ok(0x62),
        (ComparisonOp::Lt, F64) => Ok(0x63),
        (ComparisonOp::Gt, F64) => Ok(0x64),
        (ComparisonOp::Le, F64) => Ok(0x65),
        (ComparisonOp::Ge, F64) => Ok(0x66),
        _ => Err("unsupported web comparison lane".to_string()),
    }
}

fn expression_returns_value(
    value: &SimpleExpr,
    context: &EncodeContext<'_>,
) -> Result<bool, String> {
    if let SimpleExpr::Call {
        target,
        args,
        resolved_target,
        ..
    } = value
    {
        if let Some(op) = byte_op_call(target, resolved_target.as_ref()) {
            return Ok(op.returns_index());
        }
        let (index, _) = resolve_call(target, args, None, resolved_target.as_ref(), context)?;
        return Ok(context.signatures[index as usize].result != TYPE_ID_VOID);
    }
    Ok(true)
}

fn encode_zero(type_id: TypeId, out: &mut Vec<u8>) -> Result<(), String> {
    match wasm_value_type(type_id)? {
        I32 => out.extend([0x41, 0]),
        I64 => out.extend([0x42, 0]),
        F32 => {
            out.push(0x43);
            out.extend(0.0f32.to_le_bytes());
        }
        F64 => {
            out.push(0x44);
            out.extend(0.0f64.to_le_bytes());
        }
        _ => return Err("unsupported web zero value".to_string()),
    }
    Ok(())
}

fn collect_string_literals(
    functions: &[(FunctionMeta, FunctionHIR)],
    constants: &BTreeMap<String, ConstantValue>,
) -> Result<BTreeMap<i32, String>, String> {
    fn insert(out: &mut BTreeMap<i32, String>, value: &str) -> Result<(), String> {
        let handle = hash_string_literal(value);
        if let Some(previous) = out.get(&handle) {
            if previous != value {
                return Err(format!(
                    "web string literal hash collision for handle {handle}: '{previous}' vs '{value}'"
                ));
            }
        } else {
            out.insert(handle, value.to_string());
        }
        Ok(())
    }
    fn expression(
        value: &SimpleExpr,
        constants: &BTreeMap<String, ConstantValue>,
        out: &mut BTreeMap<i32, String>,
    ) -> Result<(), String> {
        match value {
            SimpleExpr::StringLiteral(value) => insert(out, value)?,
            SimpleExpr::ResolvedConstant {
                value: ResolvedConstantValue::String(value),
                ..
            } => insert(out, value)?,
            SimpleExpr::ResolvedConstant {
                value: ResolvedConstantValue::AssetPaths(paths),
                ..
            } => {
                for path in paths.iter() {
                    insert(out, path)?;
                }
            }
            SimpleExpr::Identifier(name) => {
                if let Some(ConstantValue::String { value, .. }) = constants.get(name) {
                    insert(out, value)?;
                }
            }
            SimpleExpr::Condition(value) => condition(value, constants, out)?,
            SimpleExpr::IndexedPath {
                index,
                nested_index,
                ..
            } => {
                expression(index, constants, out)?;
                if let Some(nested_index) = nested_index {
                    expression(nested_index, constants, out)?;
                }
            }
            SimpleExpr::Call { args, .. } => {
                for arg in args {
                    expression(arg, constants, out)?;
                }
            }
            SimpleExpr::Unary { operand, .. } => expression(operand, constants, out)?,
            SimpleExpr::Binary { lhs, rhs, .. } => {
                expression(lhs, constants, out)?;
                expression(rhs, constants, out)?;
            }
            _ => {}
        }
        Ok(())
    }
    fn condition(
        value: &SimpleCondition,
        constants: &BTreeMap<String, ConstantValue>,
        out: &mut BTreeMap<i32, String>,
    ) -> Result<(), String> {
        match value {
            SimpleCondition::Comparison { lhs, rhs, .. } => {
                expression(lhs, constants, out)?;
                expression(rhs, constants, out)?;
            }
            SimpleCondition::Expr(value) => expression(value, constants, out)?,
            SimpleCondition::And(lhs, rhs) | SimpleCondition::Or(lhs, rhs) => {
                condition(lhs, constants, out)?;
                condition(rhs, constants, out)?;
            }
            SimpleCondition::Not(value) => condition(value, constants, out)?,
        }
        Ok(())
    }
    fn target(
        value: &AssignTarget,
        constants: &BTreeMap<String, ConstantValue>,
        out: &mut BTreeMap<i32, String>,
    ) -> Result<(), String> {
        if let AssignTarget::IndexedPath {
            index,
            nested_index,
            ..
        } = value
        {
            expression(index, constants, out)?;
            if let Some(nested_index) = nested_index {
                expression(nested_index, constants, out)?;
            }
        }
        Ok(())
    }
    fn statements(
        values: &[SimpleStmt],
        constants: &BTreeMap<String, ConstantValue>,
        out: &mut BTreeMap<i32, String>,
    ) -> Result<(), String> {
        for value in values {
            match value {
                SimpleStmt::Let {
                    expression: value, ..
                }
                | SimpleStmt::Expr(value)
                | SimpleStmt::Return(value) => expression(value, constants, out)?,
                SimpleStmt::Assign {
                    target: assign_target,
                    expression: value,
                    ..
                } => {
                    target(assign_target, constants, out)?;
                    expression(value, constants, out)?;
                }
                SimpleStmt::Convert {
                    target: assign_target,
                    source,
                    ..
                } => {
                    target(assign_target, constants, out)?;
                    expression(source, constants, out)?;
                }
                SimpleStmt::If {
                    condition: value,
                    then_statements,
                    else_statements,
                } => {
                    condition(value, constants, out)?;
                    statements(then_statements, constants, out)?;
                    if let Some(values) = else_statements {
                        statements(values, constants, out)?;
                    }
                }
                SimpleStmt::For {
                    init,
                    condition: value,
                    step,
                    body_statements,
                } => {
                    statements(std::slice::from_ref(init), constants, out)?;
                    condition(value, constants, out)?;
                    statements(std::slice::from_ref(step), constants, out)?;
                    statements(body_statements, constants, out)?;
                }
                SimpleStmt::Foreach {
                    body_statements, ..
                } => statements(body_statements, constants, out)?,
                SimpleStmt::Noop | SimpleStmt::Continue | SimpleStmt::ReturnVoid => {}
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    for (_, hir) in functions {
        statements(&hir.statements, constants, &mut out)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn read_test_uleb(bytes: &[u8], cursor: &mut usize) -> u32 {
        let mut value = 0;
        let mut shift = 0;
        loop {
            let byte = bytes[*cursor];
            *cursor += 1;
            value |= u32::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return value;
            }
            shift += 7;
        }
    }

    fn section_entry_count(module: &[u8], expected_section_id: u8) -> u32 {
        let mut cursor = 8;
        while cursor < module.len() {
            let section_id = module[cursor];
            cursor += 1;
            let section_len = read_test_uleb(module, &mut cursor) as usize;
            if section_id == expected_section_id {
                return read_test_uleb(module, &mut cursor);
            }
            cursor += section_len;
        }
        0
    }

    fn exported_function_names(module: &[u8]) -> Vec<String> {
        let mut cursor = 8;
        while cursor < module.len() {
            let section_id = module[cursor];
            cursor += 1;
            let section_len = read_test_uleb(module, &mut cursor) as usize;
            let section_end = cursor + section_len;
            if section_id != 7 {
                cursor = section_end;
                continue;
            }
            let count = read_test_uleb(module, &mut cursor);
            let mut names = Vec::new();
            for _ in 0..count {
                let name_len = read_test_uleb(module, &mut cursor) as usize;
                let name = String::from_utf8(module[cursor..cursor + name_len].to_vec())
                    .expect("valid export name");
                cursor += name_len;
                let kind = module[cursor];
                cursor += 1;
                let _index = read_test_uleb(module, &mut cursor);
                if kind == 0 {
                    names.push(name);
                }
            }
            return names;
        }
        Vec::new()
    }

    #[test]
    fn encodes_one_unsigned_bounds_trap_for_both_invalid_regions() {
        let mut bytes = Vec::new();
        emit_index_bounds_check(3, 7, &mut bytes);
        assert_eq!(bytes, [0x20, 3, 0x41, 7, 0x4f, 0x04, 0x40, 0x00, 0x0b]);
        for index in [-1, 0, 6, 7, i32::MAX] {
            assert_eq!(
                (index as u32) >= 7,
                index < 0 || index >= 7,
                "unsigned comparison changed bounds semantics for {index}"
            );
        }
    }

    #[test]
    fn uses_unsigned_wasm_opcodes_for_unsigned_integer_lanes() {
        for type_id in [TYPE_ID_U8, TYPE_ID_U16, TYPE_ID_U32] {
            assert_eq!(arithmetic_opcode(AssignOp::Div, type_id), Ok(0x6e));
            assert_eq!(arithmetic_opcode(AssignOp::Mod, type_id), Ok(0x70));
            assert_eq!(comparison_opcode(ComparisonOp::Lt, type_id), Ok(0x49));
            assert_eq!(comparison_opcode(ComparisonOp::Gt, type_id), Ok(0x4b));
            assert_eq!(comparison_opcode(ComparisonOp::Le, type_id), Ok(0x4d));
            assert_eq!(comparison_opcode(ComparisonOp::Ge, type_id), Ok(0x4f));
        }
        assert_eq!(arithmetic_opcode(AssignOp::Div, TYPE_ID_I32), Ok(0x6d));
        assert_eq!(arithmetic_opcode(AssignOp::Mod, TYPE_ID_I32), Ok(0x6f));
        assert_eq!(comparison_opcode(ComparisonOp::Lt, TYPE_ID_I32), Ok(0x48));
        assert_eq!(comparison_opcode(ComparisonOp::Ge, TYPE_ID_I32), Ok(0x4e));
    }

    #[test]
    fn uses_language_signedness_for_wasm_bitwise_shift_opcodes() {
        let types = TypeTable::new();
        for type_id in [TYPE_ID_I32, TYPE_ID_U8, TYPE_ID_U16, TYPE_ID_U32] {
            assert_eq!(
                bitwise_opcode(ExprBinaryOp::BitAnd, type_id, &types),
                Ok(0x71)
            );
            assert_eq!(
                bitwise_opcode(ExprBinaryOp::BitOr, type_id, &types),
                Ok(0x72)
            );
            assert_eq!(
                bitwise_opcode(ExprBinaryOp::BitXor, type_id, &types),
                Ok(0x73)
            );
            assert_eq!(
                bitwise_opcode(ExprBinaryOp::ShiftLeft, type_id, &types),
                Ok(0x74)
            );
        }
        assert_eq!(
            bitwise_opcode(ExprBinaryOp::ShiftRight, TYPE_ID_I32, &types),
            Ok(0x75)
        );
        for type_id in [TYPE_ID_U8, TYPE_ID_U16, TYPE_ID_U32] {
            assert_eq!(
                bitwise_opcode(ExprBinaryOp::ShiftRight, type_id, &types),
                Ok(0x76)
            );
        }
    }

    #[test]
    fn normalizes_narrow_wasm_bitwise_results_with_lane_masks() {
        let types = TypeTable::new();
        let mut u8_bytes = Vec::new();
        encode_narrow_integer_normalization(TYPE_ID_U8, &types, &mut u8_bytes);
        assert_eq!(u8_bytes, [0x41, 0xff, 0x01, 0x71]);

        let mut u16_bytes = Vec::new();
        encode_narrow_integer_normalization(TYPE_ID_U16, &types, &mut u16_bytes);
        assert_eq!(u16_bytes, [0x41, 0xff, 0xff, 0x03, 0x71]);

        let mut i32_bytes = Vec::new();
        encode_narrow_integer_normalization(TYPE_ID_I32, &types, &mut i32_bytes);
        assert!(i32_bytes.is_empty());
    }

    #[test]
    fn groups_adjacent_wasm_local_types() {
        let mut bytes = Vec::new();
        encode_local_declarations(&[I32, I32, I32, F32, F64, F64], &mut bytes);
        assert_eq!(bytes, [3, 3, I32, 1, F32, 2, F64]);
    }

    #[test]
    fn omits_fallback_only_after_an_explicit_return() {
        let return_zero = SimpleStmt::Return(SimpleExpr::Int(0));
        assert!(ends_with_explicit_return(std::slice::from_ref(
            &return_zero
        )));
        assert!(!ends_with_explicit_return(&[SimpleStmt::If {
            condition: SimpleCondition::Expr(SimpleExpr::Bool(true)),
            then_statements: vec![return_zero.clone()],
            else_statements: Some(vec![return_zero]),
        }]));
        assert!(!ends_with_explicit_return(&[SimpleStmt::If {
            condition: SimpleCondition::Expr(SimpleExpr::Bool(true)),
            then_statements: vec![SimpleStmt::Return(SimpleExpr::Int(0))],
            else_statements: None,
        }]));
    }

    #[test]
    fn emits_valid_wasm_header_and_real_entry_exports() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "web.stasis",
            "global x: i32; function truth(value: bool): i32 { if (value) { return 1; } return 0; } function main(): i32 { print_i32(1); print_int(2); x = 3; return x + truth(true); } function tick(): i32 { x += 1; return x; } function render(): i32 { return x; }",
        );
        process.compile().expect("compile web module");
        assert!(process.module_bytes().starts_with(b"\0asm\x01\0\0\0"));
        assert_eq!(
            section_entry_count(process.module_bytes(), 1),
            4,
            "equivalent import and internal signatures should share Wasm types"
        );
        assert_eq!(
            process
                .program_snapshot()
                .expect("web ProgramSnapshot")
                .global_type_ids()["x"],
            TYPE_ID_I32
        );
        for name in ["main", "tick", "render"] {
            assert!(process
                .module_bytes()
                .windows(name.len())
                .any(|window| window == name.as_bytes()));
        }
    }

    #[test]
    fn emits_and_executes_canonical_replay_snapshot_writer() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "replay_snapshot_writer.stasis",
            r#"
global scalar_bool: bool;
global scalar_u8: u8;
global scalar_u16: u16;
global scalar_i32: i32;
global scalar_u32: u32;
global scalar_f32: f32;
global scalar_f64: f64;
global primitive_values: i32[2];
global host_i32: i32[1];

struct Pair { value: i32; active: bool; }
global pairs: Pair[2];

struct WallRun { length: i32; }
struct MazeWallCache { horizontal: WallRun[2]; }
struct AppState { maze_wall_cache: MazeWallCache; }
global app: AppState;

function main(): i32 {
    scalar_bool = true;
    scalar_u8 = 251;
    scalar_u16 = 60000;
    scalar_i32 = -123456;
    scalar_u32 = -1;
    scalar_f32 = 1.5;
    scalar_f64 = -2.5;
    primitive_values[0] = -7;
    primitive_values[1] = 8;
    pairs[0].value = 42;
    pairs[0].active = true;
    app.maze_wall_cache.horizontal[0].length = 31;
    app.maze_wall_cache.horizontal[1].length = 32;
    host_i32[0] = 99;
    return 0;
}
function tick(): i32 {
    scalar_bool = false;
    scalar_u8 = 7;
    scalar_u16 = 8;
    scalar_i32 = 9;
    scalar_u32 = 10;
    scalar_f32 = 11.5;
    scalar_f64 = 12.5;
    primitive_values[0] = 13;
    primitive_values[1] = 14;
    pairs[0].value = 15;
    pairs[0].active = false;
    app.maze_wall_cache.horizontal[0].length = 13;
    app.maze_wall_cache.horizontal[1].length = 14;
    return 0;
}
function render(): i32 { return 0; }
"#,
        );
        process.compile().expect("compile replay snapshot writer");

        let descriptor = process
            .program_snapshot()
            .expect("replay snapshot program metadata")
            .replay_compatibility()
            .state_snapshot;
        assert!(descriptor.entries.iter().any(|entry| {
            entry.kind == "collection" && entry.path == "primitive_values" && entry.field.is_empty()
        }));
        assert!(descriptor
            .entries
            .iter()
            .any(|entry| entry.kind == "collection"
                && entry.path == "pairs"
                && entry.field == "active"));
        assert!(descriptor.entries.iter().any(|entry| {
            entry.kind == "scalar" && entry.path == "app.maze_wall_cache.horizontal.length"
        }));
        assert!(descriptor.entries.iter().any(|entry| {
            entry.kind == "collection"
                && entry.path == "app.maze_wall_cache.horizontal"
                && entry.field == "length"
        }));
        assert!(descriptor
            .entries
            .iter()
            .any(|entry| entry.kind == "scalar" && entry.path == "scalar_bool"));
        assert!(!descriptor
            .entries
            .iter()
            .any(|entry| entry.path == "host_i32" || entry.path.starts_with("host_i32.")));
        assert!(exported_function_names(process.module_bytes())
            .contains(&"stasis_replay_state_snapshot_size".to_string()));
        assert!(exported_function_names(process.module_bytes())
            .contains(&"stasis_replay_state_snapshot_write".to_string()));
        assert!(exported_function_names(process.module_bytes())
            .contains(&"stasis_replay_state_snapshot_restore".to_string()));

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let wasm_path = std::env::temp_dir().join(format!(
            "stasis_wasm_replay_snapshot_writer_{}_{}.wasm",
            std::process::id(),
            stamp
        ));
        fs::write(&wasm_path, process.module_bytes()).expect("write replay snapshot wasm");
        let script = r#"
const fs = require('node:fs');
const path = process.argv[1];
WebAssembly.instantiate(fs.readFileSync(path), {}).then(({instance}) => {
  const e = instance.exports;
  const required = e.stasis_replay_state_snapshot_size();
  e.main();
  const oldBytes = e.memory.buffer.byteLength;
  e.memory.grow(1);
  const view = new Uint8Array(e.memory.buffer);
  const originalPtr = oldBytes;
  const mutatedPtr = originalPtr + required;
  const checkPtr = mutatedPtr + required;
  const same = (left, right) => left.length === right.length && left.every((value, index) => value === right[index]);
  const write = ptr => {
    const result = e.stasis_replay_state_snapshot_write(ptr, required);
    return {result, bytes: Array.from(view.slice(ptr, ptr + required))};
  };
  const originalWrite = write(originalPtr);
  e.tick();
  const mutatedWrite = write(mutatedPtr);
  const short = e.stasis_replay_state_snapshot_restore(originalPtr, required - 1);
  const shortState = write(checkPtr).bytes;
  const invalid = e.stasis_replay_state_snapshot_restore(-1, required);
  const invalidState = write(checkPtr).bytes;
  const outOfBounds = view.length - required + 1;
  const outOfBoundsResult = e.stasis_replay_state_snapshot_restore(outOfBounds, required);
  const outOfBoundsState = write(checkPtr).bytes;
  const restored = e.stasis_replay_state_snapshot_restore(originalPtr, required);
  const actual = write(checkPtr);
  process.stdout.write(JSON.stringify({
    required,
    originalResult: originalWrite.result,
    mutatedResult: mutatedWrite.result,
    short,
    shortUnchanged: same(shortState, mutatedWrite.bytes),
    invalid,
    invalidUnchanged: same(invalidState, mutatedWrite.bytes),
    outOfBoundsResult,
    outOfBoundsUnchanged: same(outOfBoundsState, mutatedWrite.bytes),
    restored,
    result: actual.result,
    actual: actual.bytes,
  }));
}).catch((error) => { console.error(error); process.exit(1); });
"#;
        let output = Command::new("node")
            .args(["-e", script])
            .arg(&wasm_path)
            .output()
            .expect("run Node replay snapshot writer");
        let _ = fs::remove_file(&wasm_path);
        assert!(
            output.status.success(),
            "Node failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("parse replay snapshot result");
        let expected = vec![
            // Canonical scalars, sorted by path. Collection length metadata is
            // simulation state and therefore precedes the authored scalars.
            2, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0,
            0, // *.length/max_length
            1, // scalar_bool
            0, 0, 0xc0, 0x3f, // scalar_f32 = 1.5
            0, 0, 0, 0, 0, 0, 4, 0xc0, // scalar_f64 = -2.5
            0xc0, 0x1d, 0xfe, 0xff, // scalar_i32 = -123456
            0x60, 0xea, // scalar_u16 = 60000
            0xff, 0xff, 0xff, 0xff, // scalar_u32 = 0xffffffff
            0xfb, // scalar_u8 = 251
            // Canonical collection lanes, sorted by path then field.
            31, 0, 0, 0, 32, 0, 0, 0, // app.maze_wall_cache.horizontal.length
            1, 0, // pairs.active
            42, 0, 0, 0, 0, 0, 0, 0, // pairs.value
            0xf9, 0xff, 0xff, 0xff, 8, 0, 0, 0, // primitive_values
        ];
        assert_eq!(result["required"], descriptor.required_bytes);
        assert_eq!(result["originalResult"], descriptor.required_bytes);
        assert_eq!(result["mutatedResult"], descriptor.required_bytes);
        assert_eq!(result["short"], -(descriptor.required_bytes as i64));
        assert_eq!(result["invalid"], -(descriptor.required_bytes as i64));
        assert_eq!(
            result["outOfBoundsResult"],
            -(descriptor.required_bytes as i64)
        );
        assert_eq!(result["shortUnchanged"], true);
        assert_eq!(result["invalidUnchanged"], true);
        assert_eq!(result["outOfBoundsUnchanged"], true);
        assert_eq!(result["restored"], descriptor.required_bytes);
        assert_eq!(result["result"], descriptor.required_bytes);
        assert_eq!(result["actual"], serde_json::json!(expected));
    }

    #[test]
    fn imported_host_frame_is_excluded_while_same_named_game_state_round_trips() {
        let mut process = WasmProcess::new();
        let project_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .to_string_lossy()
            .into_owned();
        process
            .set_project_root(project_root)
            .expect("set project root");
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "imported_host_frame_snapshot.stasis",
            r#"
import "src/stdlib/graphics.stasis";
import "src/stdlib/host_frame.stasis";
import "src/stdlib/rig2d.stasis";
struct HostFrame { keep: i32; }
struct SnapshotState {
    observed: host_frame.HostFrame;
    user_frame: HostFrame;
    writer: graphics.SpriteRunWriter;
    score: i32;
}
global state: SnapshotState;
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
        process
            .compile()
            .expect("compile imported HostFrame snapshot fixture");

        let snapshot = process
            .program_snapshot()
            .expect("imported HostFrame program snapshot");
        let observed_type = snapshot.analysis.global_path_types["state.observed"];
        let user_frame_type = snapshot.analysis.global_path_types["state.user_frame"];
        let observed_type_name = &snapshot.types().type_info(observed_type).unwrap().name;
        let user_frame_type_name = &snapshot.types().type_info(user_frame_type).unwrap().name;
        assert!(observed_type_name.starts_with("__module_type_"));
        assert!(user_frame_type_name.starts_with("__module_type_"));
        assert_ne!(observed_type_name, user_frame_type_name);
        let descriptor = snapshot.replay_compatibility().state_snapshot;
        assert_eq!(descriptor.required_bytes, 8);
        assert_eq!(
            descriptor
                .entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            vec!["state.score", "state.user_frame.keep"]
        );

        let exports = exported_function_names(process.module_bytes());
        assert!(exports.contains(&"stasis_replay_state_snapshot_size".to_string()));
        assert!(exports.contains(&"stasis_replay_state_snapshot_write".to_string()));
        assert!(exports.contains(&"stasis_replay_state_snapshot_restore".to_string()));

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let wasm_path = std::env::temp_dir().join(format!(
            "stasis_wasm_imported_host_frame_snapshot_{}_{}.wasm",
            std::process::id(),
            stamp
        ));
        fs::write(&wasm_path, process.module_bytes()).expect("write imported HostFrame wasm");
        let script = r#"
const fs = require('node:fs');
const path = process.argv[1];
WebAssembly.instantiate(fs.readFileSync(path), {}).then(({instance}) => {
  const e = instance.exports;
  const required = e.stasis_replay_state_snapshot_size();
  e.main();
  const mainRender = e.render();
  const oldBytes = e.memory.buffer.byteLength;
  e.memory.grow(1);
  const view = new Uint8Array(e.memory.buffer);
  const originalPtr = oldBytes;
  const mutatedPtr = originalPtr + required;
  const restoredPtr = mutatedPtr + required;
  const write = ptr => {
    const result = e.stasis_replay_state_snapshot_write(ptr, required);
    return {result, bytes: Array.from(view.slice(ptr, ptr + required))};
  };
  const original = write(originalPtr);
  e.tick();
  const tickRender = e.render();
  const mutated = write(mutatedPtr);
  const restored = e.stasis_replay_state_snapshot_restore(originalPtr, required);
  const afterRestoreRender = e.render();
  const afterRestore = write(restoredPtr);
  process.stdout.write(JSON.stringify({
    required,
    mainRender,
    tickRender,
    restored,
    afterRestoreRender,
    original,
    mutated,
    afterRestore
  }));
}).catch((error) => { console.error(error); process.exit(1); });
"#;
        let output = Command::new("node")
            .args(["-e", script])
            .arg(&wasm_path)
            .output()
            .expect("run Node imported HostFrame snapshot oracle");
        let _ = fs::remove_file(&wasm_path);
        assert!(
            output.status.success(),
            "Node failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("parse imported HostFrame oracle");
        let expected_original = serde_json::json!([41, 0, 0, 0, 7, 0, 0, 0]);
        let expected_mutated = serde_json::json!([42, 0, 0, 0, 8, 0, 0, 0]);
        assert_eq!(result["required"], descriptor.required_bytes);
        assert_eq!(result["mainRender"], 100_741);
        assert_eq!(result["tickRender"], 200_842);
        assert_eq!(result["restored"], descriptor.required_bytes);
        assert_eq!(result["afterRestoreRender"], 200_741);
        assert_eq!(result["original"]["result"], descriptor.required_bytes);
        assert_eq!(result["original"]["bytes"], expected_original);
        assert_eq!(result["mutated"]["result"], descriptor.required_bytes);
        assert_eq!(result["mutated"]["bytes"], expected_mutated);
        assert_eq!(result["afterRestore"]["result"], descriptor.required_bytes);
        assert_eq!(result["afterRestore"]["bytes"], expected_original);
    }

    fn compile_large_lane_fixture(capacity: u32) -> WasmProcess {
        let last = capacity - 1;
        let source = format!(
            r#"
struct Cell {{ weight: f64; live: bool; }}
struct Row {{ values: u16[3]; }}
global input: u8[{capacity}];
global flags: bool[{capacity}];
global samples: f32[{capacity}];
global cells: Cell[{capacity}];
global rows: Row[{capacity}];
function main(): i32 {{
    input[0] = 11;
    input[{last}] = 251;
    flags[{last}] = true;
    samples[{last}] = 1.5;
    cells[{last}].weight = -2.5;
    cells[{last}].live = true;
    rows[{last}].values[2] = 60000;
    return 0;
}}
function tick(): i32 {{
    input[{last}] = 7;
    flags[{last}] = false;
    samples[0] = 2.5;
    rows[0].values[0] = 9;
    return 0;
}}
function render(): i32 {{ return 0; }}
"#
        );
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file("replay_large_lanes.stasis", source);
        process.compile().expect("compile large replay lanes");
        process
    }

    // Round-trips every element of every lane through the generated writer and
    // restore functions. The descriptor is built independently of the Web write
    // plan, so it is the oracle for where each lane lives in the snapshot.
    fn assert_large_lane_snapshot_round_trip(capacity: u32) {
        let process = compile_large_lane_fixture(capacity);
        let descriptor = process
            .program_snapshot()
            .expect("large lane program metadata")
            .replay_compatibility()
            .state_snapshot;
        let last = u64::from(capacity - 1);
        let element = |path: &str, field: &str, index: u64, bytes: &[u8]| {
            let entry = descriptor
                .entries
                .iter()
                .find(|entry| {
                    entry.kind == "collection" && entry.path == path && entry.field == field
                })
                .unwrap_or_else(|| panic!("missing replay lane {path}.{field}"));
            assert_eq!(usize::from(entry.element_bytes), bytes.len());
            (entry.offset + index * bytes.len() as u64, bytes.to_vec())
        };
        let after_main = vec![
            element("input", "", 0, &[11]),
            element("input", "", last, &[251]),
            element("flags", "", last, &[1]),
            element("samples", "", last, &1.5f32.to_le_bytes()),
            element("cells", "weight", last, &(-2.5f64).to_le_bytes()),
            element("cells", "live", last, &[1]),
            element("rows", "values", last * 3 + 2, &60000u16.to_le_bytes()),
        ];
        let lanes = descriptor
            .entries
            .iter()
            .filter(|entry| entry.kind == "collection")
            .map(|entry| {
                serde_json::json!({
                    "offset": entry.offset,
                    "bytes": entry.element_count * u64::from(entry.element_bytes),
                    "bool": entry.storage_type == "bool",
                })
            })
            .collect::<Vec<_>>();
        let oracle = serde_json::json!({ "afterMain": after_main, "lanes": lanes }).to_string();

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let wasm_path = std::env::temp_dir().join(format!(
            "stasis_wasm_replay_large_lanes_{capacity}_{}_{stamp}.wasm",
            std::process::id(),
        ));
        fs::write(&wasm_path, process.module_bytes()).expect("write large lane wasm");
        let script = r#"
const fs = require('node:fs');
const assert = require('node:assert');
const e = new WebAssembly.Instance(new WebAssembly.Module(fs.readFileSync(process.argv[1])), {}).exports;
const oracle = JSON.parse(process.argv[2]);
const required = e.stasis_replay_state_snapshot_size();
const base = e.memory.buffer.byteLength;
e.memory.grow(Math.ceil((required * 3) / 65536));
const view = new Uint8Array(e.memory.buffer);
const write = ptr => {
  assert.strictEqual(e.stasis_replay_state_snapshot_write(ptr, required), required);
  return Buffer.from(view.slice(ptr, ptr + required));
};
const saved = base;
const input = base + required;
const scratch = base + required * 2;
const same = (left, right, message) => assert.ok(left.equals(right), message);

e.main();
const original = write(saved);
const expected = Buffer.from(original);
for (const lane of oracle.lanes) expected.fill(0, lane.offset, lane.offset + lane.bytes);
for (const [offset, bytes] of oracle.afterMain) expected.set(bytes, offset);
same(original, expected, 'snapshot after main');

e.tick();
const mutated = write(scratch);
assert.ok(!mutated.equals(original), 'tick must change state');
for (const [ptr, bytes] of [[saved, required - 1], [saved, required + 1], [-1, required], [view.length - required + 1, required]]) {
  assert.strictEqual(e.stasis_replay_state_snapshot_restore(ptr, bytes), -required);
  same(write(scratch), mutated, 'rejected restore changed state');
}
assert.strictEqual(e.stasis_replay_state_snapshot_write(scratch, required - 1), -required);
assert.strictEqual(e.stasis_replay_state_snapshot_restore(saved, required), required);
same(write(scratch), original, 'restored snapshot');

const patterned = Buffer.from(original);
for (const lane of oracle.lanes) {
  for (let i = lane.offset; i < lane.offset + lane.bytes; i++) patterned[i] = (i * 7 + (i >>> 8)) & 255;
}
view.set(patterned, input);
assert.strictEqual(e.stasis_replay_state_snapshot_restore(input, required), required);
for (const lane of oracle.lanes.filter(lane => lane.bool)) {
  for (let i = lane.offset; i < lane.offset + lane.bytes; i++) patterned[i] = patterned[i] === 0 ? 0 : 1;
}
same(write(scratch), patterned, 'patterned round trip');
"#;
        let output = Command::new("node")
            .args(["-e", script])
            .arg(&wasm_path)
            .arg(&oracle)
            .output()
            .expect("run Node large lane replay snapshot");
        let _ = fs::remove_file(&wasm_path);
        assert!(
            output.status.success(),
            "Node failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn replay_snapshot_round_trips_every_element_of_moderate_lanes() {
        assert_large_lane_snapshot_round_trip(2048);
    }

    #[test]
    fn replay_snapshot_round_trips_large_lanes_in_a_loadable_module() {
        assert_large_lane_snapshot_round_trip(524_288);
    }

    fn replay_memory_write(
        offset: u32,
        state_offset: u32,
        storage_type: &str,
        type_id: TypeId,
        element_count: u32,
        stride: u32,
    ) -> ReplayStateWrite {
        ReplayStateWrite {
            offset,
            element_count,
            storage_type: storage_type.to_string(),
            type_id,
            source: ReplayStateSource::Memory(MemoryBinding {
                offset: state_offset,
                type_id,
                len: element_count as i32,
                width: stride,
                stride,
                scalar: element_count == 1,
            }),
        }
    }

    #[test]
    fn replay_snapshot_copies_adjacent_raw_state_as_one_range() {
        let plan = ReplayStateWritePlan {
            required_bytes: 31,
            writes: vec![
                ReplayStateWrite {
                    offset: 0,
                    element_count: 1,
                    storage_type: "i32".into(),
                    type_id: TYPE_ID_I32,
                    source: ReplayStateSource::Global(0),
                },
                // Three packed values adjacent in stream and memory: one copy.
                replay_memory_write(4, 100, "i32", TYPE_ID_I32, 1, 4),
                replay_memory_write(8, 104, "f32", TYPE_ID_F32, 1, 4),
                replay_memory_write(12, 108, "u16", TYPE_ID_U16, 4, 2),
                // Bools are normalized one by one.
                replay_memory_write(20, 116, "bool", TYPE_ID_BOOL, 3, 1),
                // A gap in state memory starts a new copy.
                replay_memory_write(23, 200, "f64", TYPE_ID_F64, 1, 8),
            ],
        };
        let steps = replay_state_steps(&plan)
            .into_iter()
            .map(|step| match step {
                ReplayStep::Copy {
                    buffer_offset,
                    state_offset,
                    bytes,
                } => format!("copy {buffer_offset} {state_offset} {bytes}"),
                ReplayStep::Each(write) => format!("each {}", write.offset),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            steps,
            ["each 0", "copy 4 100 16", "each 20", "copy 23 200 8"]
        );

        // A strided lane or a narrower store cannot be copied byte for byte.
        let strided = replay_memory_write(0, 100, "i32", TYPE_ID_I32, 4, 8);
        let narrowed = replay_memory_write(0, 100, "u8", TYPE_ID_I32, 1, 4);
        assert_eq!(replay_raw_bytes(&strided), None);
        assert_eq!(replay_raw_bytes(&narrowed), None);
    }

    #[test]
    fn replay_snapshot_code_does_not_grow_with_packed_struct_fields() {
        let compile = |fields: usize| {
            let declarations = (0..fields)
                .map(|index| format!("field_{index:03}: i32;"))
                .collect::<String>();
            let mut process = WasmProcess::new();
            process.set_required_emit_roots(&["main".into()]);
            process.upsert_file(
                "packed_replay.stasis",
                &format!(
                    "struct Packed {{ {declarations} }}\nglobal packed: Packed;\nfunction main(): i32 {{ packed.field_000 = 1; return 0; }}"
                ),
            );
            process.compile().expect("compile packed replay fixture");
            assert!(process.replay_state_snapshot_supported());
            process.module_bytes().to_vec()
        };
        let small = compile(4);
        let large = compile(128);
        // Snapshots must not raise the browser requirement.
        assert!(
            !large
                .windows(b"target_features".len())
                .any(|window| window == b"target_features"),
            "replay snapshot code must not declare Wasm features"
        );
        assert!(
            large.len().abs_diff(small.len()) < 256,
            "module grew from {} to {} bytes",
            small.len(),
            large.len()
        );
    }

    #[test]
    fn replay_snapshot_module_size_does_not_grow_with_array_length() {
        let small = compile_large_lane_fixture(16).module_bytes().len();
        let large = compile_large_lane_fixture(524_288).module_bytes().len();
        // Only LEB128 widths of addresses and counts may differ.
        assert!(
            large.abs_diff(small) < 256,
            "module grew from {small} to {large} bytes"
        );
    }

    #[test]
    fn unsupported_typed_state_omits_replay_snapshot_exports_without_hiding_compile_errors() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into()]);
        process.upsert_file(
            "typed_replay_snapshot.stasis",
            "global values: map<i32, i32, 2>; function main(): i32 { return 0; }",
        );
        process
            .compile()
            .expect("ordinary Web package with currently unmapped typed state");

        let exports = exported_function_names(process.module_bytes());
        assert!(!exports.contains(&"stasis_replay_state_snapshot_size".to_string()));
        assert!(!exports.contains(&"stasis_replay_state_snapshot_write".to_string()));
        assert!(!exports.contains(&"stasis_replay_state_snapshot_restore".to_string()));
    }

    #[test]
    fn parameterized_tick_is_not_a_wasm_host_export() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "web.stasis",
            "function tick(value: i32): i32 { return value; }\n\
             function tick(): i32 { return 7; }\n\
             function main(): i32 { return tick(1); }\n\
             function render(): i32 { return 0; }\n",
        );
        process.compile().expect("compile overloaded web tick");

        let exports = exported_function_names(process.module_bytes());
        assert_eq!(exports.iter().filter(|name| *name == "tick").count(), 1);
        assert!(exports.iter().any(|name| name == "main"));
        assert!(exports.iter().any(|name| name == "render"));
    }

    #[test]
    fn collects_reachable_string_constants_and_inline_literals() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "string_constants.stasis",
            r#"
const USED_PATH: string = "/assets/used.svg";
const UNUSED_PATH: string = "/assets/unused.svg";
extern function consume(path: string): i32;
function main(): i32 { return consume(USED_PATH); }
function tick(): i32 { return consume("direct literal"); }
function render(): i32 { return 0; }
"#,
        );
        process.compile().expect("compile string constants");

        let strings = process.string_literals();
        assert_eq!(
            strings.get(&hash_string_literal("/assets/used.svg")),
            Some(&"/assets/used.svg".to_string())
        );
        assert_eq!(
            strings.get(&hash_string_literal("direct literal")),
            Some(&"direct literal".to_string())
        );
        assert!(!strings.values().any(|value| value == "/assets/unused.svg"));
    }

    #[test]
    fn publishes_stable_literal_offsets_and_one_utf8_data_table() {
        let source = r#"
extern function consume(value: string): i32;
function main(): i32 { return consume("ascii"); }
function tick(): i32 { return consume("é"); }
function render(): i32 { return consume(""); }
"#;
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file("literal_table.stasis", source);
        process.compile().expect("compile literal table module");

        // State starts at 8: offset 0 is never a state address. Each literal
        // is a 4-byte aligned `{byte_len, char_len}` header, then its bytes.
        let mut next = 8;
        for (handle, value) in process.string_literals() {
            let metadata = process
                .string_literal_metadata()
                .get(handle)
                .expect("metadata for every literal handle");
            let header = (next + 3) & !3;
            assert_eq!(metadata.offset, header + 8);
            assert_eq!(metadata.byte_length, value.len() as u32);
            next = metadata.offset + metadata.byte_length;
        }
        assert_eq!(
            section_entry_count(process.module_bytes(), 11),
            1,
            "all static UTF-8 payloads share one Wasm data segment"
        );

        let mut repeat = WasmProcess::new();
        repeat.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        repeat.upsert_file("literal_table.stasis", source);
        repeat
            .compile()
            .expect("compile repeat literal table module");
        assert_eq!(
            process.string_literal_metadata(),
            repeat.string_literal_metadata(),
            "literal metadata handles and offsets are deterministic"
        );

        let mut empty_with_initial_memory = WasmProcess::new();
        empty_with_initial_memory.set_required_emit_roots(&["main".into()]);
        empty_with_initial_memory.upsert_file(
            "empty_literal_table.stasis",
            "global values: i32[1]; extern function consume(value: string): i32; function main(): i32 { return consume(\"\"); }",
        );
        empty_with_initial_memory
            .compile()
            .expect("empty literals may share a module with initial memory data");
        assert!(empty_with_initial_memory
            .string_literal_metadata()
            .values()
            .any(|metadata| metadata.byte_length == 0));
    }

    #[test]
    fn rejects_continue_outside_a_loop() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "invalid_continue.stasis",
            "function main(): i32 { continue; return 0; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        let error = process.compile().expect_err("reject continue outside loop");
        assert!(
            format!("{error:?}").contains("continue statement is only valid inside loops"),
            "unexpected web continue diagnostic: {error:?}"
        );
    }

    #[test]
    fn reports_only_imports_called_by_reachable_functions() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "imports.stasis",
            "extern function live(): i32; extern function dead(): i32; function main(): i32 { return live(); } function tick(): i32 { return 0; } function render(): i32 { return 0; } function unused(): i32 { return dead(); }",
        );
        process.compile().expect("compile reachable web imports");
        assert_eq!(
            process.imported_symbols(),
            &BTreeSet::from(["live".to_string()])
        );
        assert!(!process
            .module_bytes()
            .windows("dead".len())
            .any(|window| window == b"dead"));
    }

    #[test]
    fn web_module_preserves_external_url_import_and_literal() {
        let mut process = WasmProcess::new();
        process.upsert_file(
            "external_url.stasis",
            "function @extern(\"stasis_jit_open_external_url\") open_external_url_raw(url: string): i32; function open_external_url(url: string): i32 { return open_external_url_raw(url); } function main(): i32 { return open_external_url(\"https://www.maddoxlabs.com/\"); }",
        );
        process.compile().expect("compile web external URL fixture");

        assert_eq!(
            process.imported_symbols(),
            &BTreeSet::from(["stasis_jit_open_external_url".to_string()])
        );
        assert!(process
            .string_literals()
            .values()
            .any(|literal| literal == "https://www.maddoxlabs.com/"));
    }

    #[test]
    fn release_wasm_keeps_internal_global_names_private() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "release.stasis",
            "global internal_score: i32; function main(): i32 { internal_score = 4; return internal_score; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process.compile().expect("compile release web module");
        assert!(!process
            .module_bytes()
            .windows("internal_score".len())
            .any(|window| window == b"internal_score"));
        for exported in ["main", "tick", "render"] {
            assert!(process
                .module_bytes()
                .windows(exported.len())
                .any(|window| window == exported.as_bytes()));
        }
        assert!(!process
            .module_bytes()
            .windows(b"__stasis_global".len())
            .any(|window| window == b"__stasis_global"));
    }

    #[test]
    fn release_wasm_exports_only_web_host_globals() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "release.stasis",
            "global host_req_seq: i32; global host_req_flags: i32; global internal_score: i32; function main(): i32 { host_req_seq = 7; host_req_flags = 4; internal_score = 3; return 0; } function tick(): i32 { return internal_score; } function render(): i32 { return 0; }",
        );
        process.compile().expect("compile release web module");
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let wasm_path = std::env::temp_dir().join(format!(
            "stasis_wasm_host_globals_{}_{}.wasm",
            std::process::id(),
            stamp
        ));
        fs::write(&wasm_path, process.module_bytes()).expect("write host globals wasm");
        let output = Command::new("node")
            .args([
                "-e",
                "const fs=require('node:fs'); WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {}).then(({instance}) => { const e=instance.exports; e.main(); const globals=WebAssembly.Module.exports(new WebAssembly.Module(fs.readFileSync(process.argv[1]))).filter(x=>x.kind==='global').map(x=>x.name).sort(); process.stdout.write(JSON.stringify([globals, e.host_req_seq.value, e.host_req_flags.value])); }).catch((error) => { console.error(error); process.exit(1); });",
            ])
            .arg(&wasm_path)
            .output()
            .expect("run host globals wasm in Node");
        let _ = fs::remove_file(&wasm_path);
        assert!(
            output.status.success(),
            "Node failed:
{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            r#"[["__stasis_collection_view_abi_version","host_req_flags","host_req_seq"],7,4]"#
        );
    }

    #[test]
    fn passes_arrays_to_host_imports() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "audio.stasis",
            "global samples: f32[4]; extern function audio_push_f32_interleaved(values: f32[], frames: i32): i32; function main(): i32 { samples[0] = 0.25; return audio_push_f32_interleaved(samples, 2); } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process.compile().expect("compile web audio view module");
        assert_eq!(process.memory_layout()["samples"].offset, 8);
        assert!(process
            .module_bytes()
            .windows("audio_push_f32_interleaved".len())
            .any(|window| window == b"audio_push_f32_interleaved"));
        assert!(process
            .module_bytes()
            .windows("__stasis_collection_view_abi_version".len())
            .any(|window| window == b"__stasis_collection_view_abi_version"));
    }

    #[test]
    fn zero_extent_collections_use_no_storage_bytes() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into()]);
        process.upsert_file(
            "zero_views.stasis",
            "global first: i32[0]; global second: i32[0]; global values: i32[2]; function inspect(view: i32[]): i32 { return view.max_length; } function main(): i32 { return inspect(first) + inspect(second) + inspect(values); }",
        );
        process.compile().expect("compile zero-extent web views");

        let first = &process.memory_layout()["first"];
        let second = &process.memory_layout()["second"];
        let values = &process.memory_layout()["values"];
        assert_eq!((first.offset, second.offset, values.offset), (8, 8, 8));
        assert_eq!((first.length, second.length, values.length), (0, 0, 2));
    }

    #[test]
    fn zero_extent_only_module_keeps_snapshot_memory() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into()]);
        process.upsert_file(
            "zero_only_views.stasis",
            "global first: i32[0]; global second: i32[0]; extern function capture(view: i32[]): i32; function main(): i32 { return capture(first) + capture(second); }",
        );
        process
            .compile()
            .expect("compile memory-free zero-extent web views");

        assert_eq!(
            section_entry_count(process.module_bytes(), 5),
            1,
            "snapshot output requires an exported memory even when collection lanes are zero-sized"
        );
    }

    #[test]
    fn keeps_named_struct_array_views_off_the_host_abi() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into()]);
        process.upsert_file(
            "struct_view_import.stasis",
            "struct Item { value: i32; } global items: Item[2]; extern function consume(values: Item[]): i32; function main(): i32 { return consume(items); }",
        );
        let error = process
            .compile()
            .expect_err("named-struct views must remain an internal web convention");
        assert!(
            format!("{error:?}").contains(
                "web extern 'consume' cannot expose the internal named-struct array-view convention"
            ),
            "unexpected named-struct host ABI diagnostic: {error:?}"
        );
    }

    #[test]
    fn indexes_and_updates_internal_collection_views() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "views.stasis",
            "global text: ascii[8]; function update(s: ascii[]): i32 { s[0] = 65; s.length = 1; return s[0] + s.length + s.max_length; } function main(): i32 { return update(text); } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process.compile().expect("compile web collection views");
    }

    #[test]
    fn reads_and_updates_utf8_view_char_lengths() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "utf8_views.stasis",
            "global text: utf8[8]; function update(s: utf8[]): i32 { s.char_length = 2; return s.char_length + s.max_length; } function main(): i32 { return update(text); } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process
            .compile()
            .expect("compile mutable UTF-8 view metadata");
    }

    #[test]
    fn rejects_fixed_array_and_view_length_access() {
        let cases = [
            (
                "global read",
                "global values: i32[4]; function main(): i32 { return values.length; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
                "array property 'values.length' is unavailable; use 'values.max_length' for declared capacity",
            ),
            (
                "conversion write",
                "global values: i32[4]; function main(): i32 { values.length.from_f32(2.0); return 0; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
                "array property 'values.length' is unavailable; use 'values.max_length' for declared capacity",
            ),
            (
                "view compound write",
                "global storage: i32[4]; function update(values: i32[]): i32 { values.length += 1; return 0; } function main(): i32 { return update(storage); } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
                "array property 'values.length' is unavailable; use 'values.max_length' for declared capacity",
            ),
            (
                "view read",
                "global storage: i32[4]; function size(values: i32[]): i32 { return values.length; } function main(): i32 { return size(storage); } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
                "array property 'values.length' is unavailable; use 'values.max_length' for declared capacity",
            ),
            (
                "fixed parameter read",
                "global storage: i32[4]; function size(values: i32[4]): i32 { return values.length; } function main(): i32 { return size(storage); } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
                "array property 'values.length' is unavailable; use 'values.max_length' for declared capacity",
            ),
            (
                "nested global write",
                "struct State { values: i32[4]; } global state: State; function main(): i32 { state.values.length = 2; return 0; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
                "array property 'state.values.length' is unavailable; use 'state.values.max_length' for declared capacity",
            ),
        ];

        for (name, source, expected) in cases {
            let mut process = WasmProcess::new();
            process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
            process.upsert_file("array_length.stasis", source);
            let error = process.compile().expect_err(name);
            let diagnostic = format!("{error:?}");
            assert!(
                diagnostic.contains(expected),
                "unexpected {name} diagnostic: {error:?}"
            );
        }
    }

    #[test]
    fn lowers_foreach_over_struct_collection_storage() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "foreach.stasis",
            "struct Item { value: i32; active: bool; } global items: Item[4]; function main(): i32 { items[2].value = 7; items[2].active = true; return 0; } function tick(): i32 { foreach (let item, i in items) { if (item.active) { item.value += i; } } return items[2].value; } function render(): i32 { return 0; }",
        );
        process.compile().expect("compile web foreach module");
        assert_eq!(process.memory_layout()["items.value"].length, 4);
        assert_eq!(process.memory_layout()["items.active"].length, 4);
    }

    #[test]
    fn passes_struct_collection_elements_as_native_shape_views() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "views.stasis",
            "struct Item { value: i32; active: bool; } global items: Item[4]; global chosen: Item; function read(item: Item): i32 { if (item.active) { return item.value; } return 0; } function main(): i32 { chosen.value = 3; chosen.active = true; items[2].value = 7; items[2].active = true; items[1] = items[2]; let selected: Item = items[1]; selected.value += read(chosen); return read(selected); } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process.compile().expect("compile web struct views");
        assert_eq!(process.memory_layout()["items.value"].length, 4);
        assert!(process.module_bytes().starts_with(b"\0asm\x01\0\0\0"));
    }

    #[test]
    fn reads_and_writes_receiver_array_fields_across_struct_instances() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "receiver_arrays.stasis",
            r#"
const CAP: i32 = 4;

struct Batch {
    values: f32[CAP];
}

global first: Batch;
global second: Batch;

function write(self: Batch, index: i32, value: f32): void {
    self.values[index] = value;
    self.values[index] += 0.5;
}

function read(self: Batch, index: i32): f32 {
    return self.values[index];
}

function main(): i32 {
    first.write(1, 2.0);
    second.write(2, 4.0);
    return f32_to_i32(first.read(1) + second.read(2));
}

function tick(): i32 { return 0; }
function render(): i32 { return 0; }
"#,
        );
        process
            .compile()
            .expect("compile receiver array field reads and writes for web");
        assert_eq!(process.memory_layout()["first.values"].length, 4);
        assert_eq!(process.memory_layout()["second.values"].length, 4);
        assert_ne!(
            process.memory_layout()["first.values"].offset,
            process.memory_layout()["second.values"].offset
        );
    }

    #[test]
    fn reads_and_writes_receiver_struct_array_fields_across_instances() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "receiver_struct_arrays.stasis",
            r#"
struct Pointer {
    id: i32;
    active: bool;
    x: f32;
}

struct Frame {
    pointers: Pointer[2];
}

global first: Frame;
global second: Frame;

function write(self: Frame, index: i32, id: i32, active: bool, x: f32): void {
    self.pointers[index].id = id;
    self.pointers[index].active = active;
    self.pointers[index].x = x;
}

function score(self: Frame, index: i32): i32 {
    let result: i32 = self.pointers[index].id + f32_to_i32(self.pointers[index].x * 2.0);
    if (self.pointers[index].active) {
        result += 100;
    }
    return result;
}

function main(): i32 {
    first.write(1, 11, true, 1.5);
    second.write(1, 22, false, 4.5);
    return first.score(1) + second.score(1);
}

function tick(): i32 { return 0; }
function render(): i32 { return 0; }
"#,
        );
        process
            .compile()
            .expect("compile receiver struct array field reads and writes for web");
        for field in ["id", "active", "x"] {
            let first = &process.memory_layout()[&format!("first.pointers.{field}")];
            let second = &process.memory_layout()[&format!("second.pointers.{field}")];
            assert_eq!(first.length, 2);
            assert_eq!(second.length, 2);
            assert_ne!(first.offset, second.offset);
        }

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let wasm_path = std::env::temp_dir().join(format!(
            "stasis_wasm_receiver_struct_array_{}_{}.wasm",
            std::process::id(),
            stamp
        ));
        fs::write(&wasm_path, process.module_bytes()).expect("write receiver struct array wasm");
        let output = Command::new("node")
            .args([
                "-e",
                "const fs=require('node:fs'); WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {}).then(({instance}) => process.stdout.write(String(instance.exports.main()))).catch((error) => { console.error(error); process.exit(1); });",
            ])
            .arg(&wasm_path)
            .output()
            .expect("run Node for receiver struct array wasm");
        let _ = fs::remove_file(&wasm_path);
        assert!(
            output.status.success(),
            "Node failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "145");
    }

    #[test]
    fn executes_receiver_owned_named_struct_arrays_with_bounds_traps() {
        const FIXTURE_PATH: &str = "tests/stasis/seams/receiver_struct_array_probe.stasis";
        const FIXTURE: &str =
            include_str!("../../../../tests/stasis/seams/receiver_struct_array_probe.stasis");

        let mut process = WasmProcess::new();
        process.set_debug_symbols(true);
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            FIXTURE_PATH,
            format!(
                "{FIXTURE}\nglobal receiver_web_index: i32;\nfunction main(): i32 {{ return receiver_struct_array_probe(); }}\nfunction tick(): i32 {{ return receiver_dynamic_parent(receiver_web_index); }}\nfunction render(): i32 {{ return receiver_dynamic_set(receiver_web_index); }}\n"
            ),
        );
        process
            .compile()
            .expect("compile receiver-owned named struct arrays for web");

        for field in [
            "parent",
            "local_x",
            "world_angle",
            "precise",
            "byte_lane",
            "short_lane",
            "wide_lane",
            "active",
        ] {
            let left = &process.memory_layout()[&format!("receiver_left.bones.{field}")];
            let right = &process.memory_layout()[&format!("receiver_right.bones.{field}")];
            assert_eq!(left.length, 24);
            assert_eq!(right.length, 24);
            assert_ne!(left.offset, right.offset, "owners aliased field '{field}'");
        }

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let artifact_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target")
            });
        fs::create_dir_all(&artifact_dir).expect("create receiver array artifact directory");
        let wasm_path = artifact_dir.join(format!(
            "stasis_wasm_receiver_named_struct_array_{}_{}.wasm",
            std::process::id(),
            stamp
        ));
        fs::write(&wasm_path, process.module_bytes()).expect("write receiver array wasm");
        let output = Command::new("node")
            .args([
                "-e",
                "const fs=require('node:fs'); WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {}).then(({instance}) => { const e=instance.exports; const at=(index,operation)=>{e.receiver_web_index.value=index;return operation();}; const read=(index)=>at(index,e.tick); const write=(index)=>at(index,e.render); const trapped=(operation,index)=>{try{operation(index);return false;}catch(error){return error instanceof WebAssembly.RuntimeError;}}; process.stdout.write([e.main(),read(0),write(0),read(0),read(23),write(23),read(23),trapped(read,-1),trapped(read,24),trapped(write,-1),trapped(write,24)].join(',')); }).catch((error) => { console.error(error); process.exit(1); });",
            ])
            .arg(&wasm_path)
            .output()
            .expect("run receiver array wasm in Node");
        let _ = fs::remove_file(&wasm_path);
        assert!(
            output.status.success(),
            "Node failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "0,-1,0,3,22,0,3,true,true,true,true"
        );
    }

    #[test]
    fn forwards_receiver_named_struct_array_views_with_foreach_and_copy() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into()]);
        process.upsert_file(
            "receiver_array_views.stasis",
            r#"
struct ViewItem { value: i32; }
struct ViewBox { items: ViewItem[2]; }
struct ViewOuter { inner: ViewBox; }

global view_left: ViewBox;
global view_right: ViewBox;
global view_nested: ViewOuter;

function view_fill(self: ViewBox, base: i32): void {
    self.items[0].value = base;
    self.items[1].value = base + 1;
}

function view_sum(items: ViewItem[]): i32 {
    let total: i32 = 0;
    foreach (let item in items) {
        total += item.value;
    }
    return total + items.max_length;
}

function view_copy_first(items: ViewItem[]): void {
    items[1] = items[0];
}

function view_copy_receiver(self: ViewBox): void {
    self.items[0] = self.items[1];
}

function view_item_value(item: ViewItem): i32 {
    return item.value;
}

function view_box_score(self: ViewBox): i32 {
    return view_sum(self.items) + view_item_value(self.items[0]);
}

function view_nested_score(self: ViewOuter): i32 {
    return view_sum(self.inner.items) + view_item_value(self.inner.items[0]);
}

function main(): i32 {
    view_left.view_fill(10);
    view_right.view_fill(20);
    view_nested.inner.view_fill(30);
    view_copy_first(view_left.items);
    view_right.view_copy_receiver();
    return view_left.view_box_score() + view_right.view_box_score() + view_nested.view_nested_score();
}
"#,
        );
        process
            .compile()
            .expect("compile forwarded receiver named-struct array views for web");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let wasm_path = std::env::temp_dir().join(format!(
            "stasis_wasm_receiver_array_views_{}_{}.wasm",
            std::process::id(),
            stamp
        ));
        fs::write(&wasm_path, process.module_bytes())
            .expect("write forwarded receiver array-view wasm");
        let output = Command::new("node")
            .args([
                "-e",
                "const fs=require('node:fs'); WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {}).then(({instance}) => process.stdout.write(String(instance.exports.main()))).catch((error) => { console.error(error); process.exit(1); });",
            ])
            .arg(&wasm_path)
            .output()
            .expect("run forwarded receiver array-view wasm in Node");
        let _ = fs::remove_file(&wasm_path);
        assert!(
            output.status.success(),
            "Node failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "190");
    }

    #[test]
    fn rejects_unbacked_receiver_struct_array_views_with_stable_error() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into()]);
        process.upsert_file(
            "receiver_view_layout.stasis",
            "struct Bone { parent: i32; } struct Rig { bones: Bone[]; } global rig: Rig; function inspect(self: Rig, index: i32): i32 { return self.bones[index].parent; } function main(): i32 { return rig.inspect(0); }",
        );
        let error = process
            .compile()
            .expect_err("receiver struct-array views must stay unsupported");
        assert!(
            format!("{error:?}").contains("cannot store view type 'Bone[]'"),
            "unexpected receiver array layout diagnostic: {error:?}"
        );
    }

    #[test]
    fn evaluates_receiver_array_compound_index_once() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "receiver_array_index.stasis",
            r#"
const CAP: i32 = 4;
struct Batch { values: f32[CAP]; }
global batch: Batch;
global calls: i32;

function next_index(): i32 {
    calls += 1;
    return 1;
}

function update(self: Batch): void {
    self.values[next_index()] += self.values[0];
}

function main(): i32 {
    batch.values[0] = 0.5;
    batch.values[1] = 2.0;
    batch.update();
    return calls * 10 + f32_to_i32(batch.values[1] * 2.0);
}

function tick(): i32 { return 0; }
function render(): i32 { return 0; }
"#,
        );
        process
            .compile()
            .expect("compile single-evaluation receiver compound assignment");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let wasm_path = std::env::temp_dir().join(format!(
            "stasis_wasm_receiver_compound_{}_{}.wasm",
            std::process::id(),
            stamp
        ));
        fs::write(&wasm_path, process.module_bytes()).expect("write receiver compound wasm");
        let output = Command::new("node")
            .args([
                "-e",
                "const fs=require('node:fs'); WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {}).then(({instance}) => process.stdout.write(String(instance.exports.main()))).catch((error) => { console.error(error); process.exit(1); });",
            ])
            .arg(&wasm_path)
            .output()
            .expect("run Node for receiver compound wasm");
        let _ = fs::remove_file(&wasm_path);
        assert!(
            output.status.success(),
            "Node failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "15");
    }

    #[test]
    fn resolves_internal_overloads_from_struct_receiver_types() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "overloads.stasis",
            "struct ImageAsset { image_handle: i32; } struct AudioAsset { audio_handle: i32; } global image: ImageAsset; global audio: AudioAsset; function ready(self: ImageAsset): bool { return self.image_handle == 1; } function ready(self: AudioAsset): bool { return self.audio_handle == 2; } function main(): i32 { image.image_handle = 1; audio.audio_handle = 2; if (image.ready() && audio.ready()) { return 0; } return 1; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process
            .compile()
            .expect("compile receiver overloads for web");
    }

    #[test]
    fn resolves_internal_overloads_from_enum_receiver_types() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "enum_overloads.stasis",
            "enum ImageState { None, Ready } enum AudioState { None, Ready } global image: ImageState; global audio: AudioState; function ready(self: ImageState): bool { return self == ImageState.Ready; } function ready(self: AudioState): bool { return self == AudioState.Ready; } function main(): i32 { image = ImageState.Ready; audio = AudioState.Ready; if (image.ready() && audio.ready()) { return 0; } return 1; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process
            .compile()
            .expect("compile enum receiver overloads for web");
    }

    #[test]
    fn resolves_internal_overloads_before_encoding_float_literals() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "float_overloads.stasis",
            "function select(value: f32): i32 { return 1; } function select(value: f64): i32 { return 2; } function main(): i32 { return select(1.0); } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process
            .compile()
            .expect("compile semantic float overload for web");
    }

    #[test]
    fn stores_flattened_struct_state_in_linear_memory() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "linear_state.stasis",
            "struct Inner { value: i32; } struct State { inner: Inner; enabled: bool; values: i32[4]; } global state: State; global standalone: i32; function main(): i32 { state.inner.value = 7; state.enabled = true; standalone = 9; return state.inner.value + state.values.max_length + standalone; } function tick(): i32 { return state.values.max_length; } function render(): i32 { return 0; }",
        );
        process
            .compile()
            .expect("compile linear struct state module");

        for path in [
            "state.inner.value",
            "state.enabled",
            "state.values.length",
            "state.values.max_length",
        ] {
            let binding = &process.memory_layout()[path];
            assert_eq!(binding.length, 1, "{path} should be scalar memory");
        }
        assert_eq!(
            section_entry_count(process.module_bytes(), 6),
            2,
            "only the true top-level scalar and collection-view ABI marker should be Wasm globals"
        );
        assert_eq!(
            section_entry_count(process.module_bytes(), 11),
            2,
            "collection length metadata should receive memory initializers"
        );
    }

    #[test]
    fn collection_extent_global_coexists_with_same_named_soa_lane() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "extent_lane_collision.stasis",
            concat!(
                "struct Actor { length: i32 = 31; max_length: i32 = 37; } ",
                "global actors: Actor[2]; ",
                "function main(): i32 { ",
                "if (actors.max_length != 2) { return 1; } ",
                "if (actors[0].length != 31 || actors[1].length != 31) { return 2; } ",
                "if (actors[0].max_length != 37 || actors[1].max_length != 37) { return 3; } ",
                "return 0; } ",
                "function tick(): i32 { return 0; } ",
                "function render(): i32 { return 0; }",
            ),
        );
        process
            .compile()
            .expect("compile collection extent and colliding user lane");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let wasm_path = std::env::temp_dir().join(format!(
            "stasis_wasm_extent_lane_collision_{}_{}.wasm",
            std::process::id(),
            stamp
        ));
        fs::write(&wasm_path, process.module_bytes()).expect("write extent/lane collision wasm");
        let output = Command::new("node")
            .args([
                "-e",
                "const fs=require('node:fs'); WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {}).then(({instance}) => process.stdout.write(String(instance.exports.main()))).catch((error) => { console.error(error); process.exit(1); });",
            ])
            .arg(&wasm_path)
            .output()
            .expect("run Node for extent/lane collision wasm");
        let _ = fs::remove_file(&wasm_path);
        assert!(
            output.status.success(),
            "Node failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "0");
    }

    #[test]
    fn lowers_numeric_intrinsics_without_fake_host_calls() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "intrinsics.stasis",
            "function main(): i32 { let scaled: i32 = fixed32_mul(fixed32_from_i32(3), fixed32_from_ratio(1, 2)); let value: f32 = i32_to_f32(fixed32_to_i32(scaled)); let root: f32 = f32_sqrt(2.0); if (root < 1.414212 || root > 1.414215) { return 1; } if (f32_to_bits(0.0) != 0 || f32_to_bits(-0.0) != (-2147483647 - 1)) { return 2; } return f32_to_i32(value); } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process.compile().expect("compile web intrinsic module");
        assert!(process.module_bytes().starts_with(b"\0asm\x01\0\0\0"));
        assert!(
            process.module_bytes().contains(&0x91),
            "Wasm f32.sqrt opcode is emitted"
        );
        assert!(
            process.module_bytes().contains(&0xbc),
            "Wasm i32.reinterpret_f32 opcode is emitted"
        );
    }

    #[test]
    fn math_wrappers_normalize_host_provided_negative_zero_in_wasm() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "math.stasis",
            include_str!("../../../../src/stdlib/math.stasis"),
        );
        process.upsert_file(
            "math_signed_zero.stasis",
            "import \"math.stasis\"; function check_signed_zero(value: f32): i32 { if (f32_to_bits(value) != (-2147483647 - 1)) { return 1; } if (f32_to_bits(math_sqrt(value)) != 0) { return 2; } if (f32_to_bits(math_abs(value)) != 0) { return 3; } if (f32_to_bits(math_atan2_degrees(value, 1.0)) != 0) { return 4; } if (math_atan2_degrees(value, -1.0) != 180.0) { return 5; } return 0; } function main(): i32 { return check_signed_zero(0.0 / -1.0); } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process
            .compile()
            .expect("compile math negative-zero oracle");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let wasm_path = std::env::temp_dir().join(format!(
            "stasis_math_signed_zero_{}_{}.wasm",
            std::process::id(),
            stamp
        ));
        fs::write(&wasm_path, process.module_bytes()).expect("write math oracle Wasm");
        let output = Command::new("node")
            .args([
                "-e",
                "const fs=require('node:fs'); WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {}).then(({instance}) => process.stdout.write(String(instance.exports.main()))).catch((error) => { console.error(error); process.exit(1); });",
            ])
            .arg(&wasm_path)
            .output()
            .expect("run Node for math negative-zero oracle");
        let _ = fs::remove_file(&wasm_path);
        assert!(
            output.status.success(),
            "Node failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "0");
    }

    #[test]
    fn unary_negation_preserves_float_zero_and_handles_integer_lanes_in_wasm() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "unary_negation.stasis",
            concat!(
                "const ZERO_F32: f32 = 0.0; ",
                "const ZERO_F64: f64 = 0.0; ",
                "function main(): i32 { ",
                "let negative_f32: f32 = -ZERO_F32; ",
                "if (f32_to_bits(negative_f32) != (-2147483647 - 1)) { return 1; } ",
                "let positive_f32: f32 = 0.0 - ZERO_F32; ",
                "if (f32_to_bits(positive_f32) != 0) { return 2; } ",
                "let negative_f64: f64 = -ZERO_F64; ",
                "if (1.0 / negative_f64 >= 0.0) { return 3; } ",
                "let negative_i32: i32 = -5; ",
                "if (negative_i32 != -5) { return 4; } ",
                "let positive_u8: u8 = 5; let negative_u8: u8 = -positive_u8; ",
                "if (negative_u8 != 251) { return 5; } ",
                "let positive_u16: u16 = 5; let negative_u16: u16 = -positive_u16; ",
                "if (negative_u16 != 65531) { return 6; } ",
                "let minimum_i32: i32 = -2147483648; ",
                "if (minimum_i32 != (-2147483647 - 1)) { return 7; } ",
                "return 0; } ",
                "function tick(): i32 { return 0; } ",
                "function render(): i32 { return 0; }",
            ),
        );
        process
            .compile()
            .expect("compile typed unary negation for WebAssembly");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let wasm_path = std::env::temp_dir().join(format!(
            "stasis_wasm_unary_negation_{}_{}.wasm",
            std::process::id(),
            stamp
        ));
        fs::write(&wasm_path, process.module_bytes()).expect("write unary negation wasm");
        let output = Command::new("node")
            .args([
                "-e",
                "const fs=require('node:fs'); WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {}).then(({instance}) => process.stdout.write(String(instance.exports.main()))).catch((error) => { console.error(error); process.exit(1); });",
            ])
            .arg(&wasm_path)
            .output()
            .expect("run Node for unary negation wasm");
        let _ = fs::remove_file(&wasm_path);
        assert!(
            output.status.success(),
            "Node failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "0");
    }

    #[test]
    fn wasm_rejects_invalid_f32_math_intrinsic_arity_and_types() {
        for (source, expected) in [
            (
                "function main(): f32 { return f32_sqrt(); } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
                "math intrinsic 'f32_sqrt' expects exactly one argument, found 0",
            ),
            (
                "function main(): i32 { return f32_to_bits(1); } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
                "math intrinsic 'f32_to_bits' argument expected f32 expression but found i32",
            ),
            (
                "function unused(): f32 { return f32_sqrt(); } function main(): i32 { return 0; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
                "math intrinsic 'f32_sqrt' expects exactly one argument, found 0",
            ),
            (
                "function unused(): i32 { return f32_to_bits(true); } function main(): i32 { return 0; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
                "math intrinsic 'f32_to_bits' argument expected f32 expression but found bool",
            ),
        ] {
            let mut process = WasmProcess::new();
            process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
            process.upsert_file("invalid_intrinsic.stasis", source);
            match process
                .compile()
                .expect_err("reject invalid math intrinsic call before backend emission")
            {
                crate::compiler::CompileError::Frontend(message) => {
                    assert!(message.contains(expected), "{message}");
                }
                other => panic!("expected shared frontend error, got {other:?}"),
            }
        }
    }

    #[test]
    fn promotes_mixed_numeric_binary_operands_like_the_jit() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "mixed_numeric.stasis",
            "function blend(count: i32, scale: f32): f32 { return count * scale + scale * count; } function main(): i32 { return f32_to_i32(blend(2, 0.5)); } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process
            .compile()
            .expect("compile mixed numeric binary expressions");
        assert!(process.module_bytes().starts_with(b"\0asm\x01\0\0\0"));
    }

    #[test]
    fn uses_signed_and_unsigned_wasm_numeric_promotions() {
        let types = TypeTable::new();
        let mut bytes = Vec::new();
        encode_numeric_promotion(TYPE_ID_I32, TYPE_ID_F32, &types, &mut bytes)
            .expect("promote signed i32 to f32");
        encode_numeric_promotion(TYPE_ID_U32, TYPE_ID_F32, &types, &mut bytes)
            .expect("promote unsigned i32 lane to f32");
        encode_numeric_promotion(TYPE_ID_I32, TYPE_ID_F64, &types, &mut bytes)
            .expect("promote signed i32 to f64");
        encode_numeric_promotion(TYPE_ID_U32, TYPE_ID_F64, &types, &mut bytes)
            .expect("promote unsigned i32 lane to f64");
        encode_numeric_promotion(TYPE_ID_F32, TYPE_ID_F64, &types, &mut bytes)
            .expect("promote f32 to f64");
        assert_eq!(bytes, [0xb2, 0xb3, 0xb7, 0xb8, 0xbb]);
    }

    #[test]
    fn reuses_same_typed_local_names_from_disjoint_scopes() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "scopes.stasis",
            "function main(): i32 { if (true) { let row: i32 = 2; } else { let row: i32 = 3; } if (true) { let row: i32 = 4; return row; } return 0; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process.compile().expect("compile repeated scoped locals");
    }

    #[test]
    fn executes_different_typed_local_names_in_disjoint_scopes() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "scopes.stasis",
            "function main(): i32 { let visible: i32 = 40; let result: i32 = 0; if (true) { let r: f32 = 3.5; if (r > 3.0) { result = result + 5; } } let r: i32 = visible + 2; return result + r; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process
            .compile()
            .expect("compile scoped locals with different types");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let wasm_path = std::env::temp_dir().join(format!(
            "stasis_wasm_scoped_local_types_{}_{}.wasm",
            std::process::id(),
            stamp
        ));
        fs::write(&wasm_path, process.module_bytes()).expect("write scoped-local Wasm module");
        let output = Command::new("node")
            .args([
                "-e",
                "const fs=require('node:fs'); WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {}).then(({instance}) => process.stdout.write(String(instance.exports.main()))).catch((error) => { console.error(error); process.exit(1); });",
            ])
            .arg(&wasm_path)
            .output()
            .expect("run Node for scoped-local Wasm");
        let _ = fs::remove_file(&wasm_path);
        assert!(
            output.status.success(),
            "Node failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "47");
    }

    #[test]
    fn rejects_shadowing_a_visible_local_in_wasm() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "shadowing.stasis",
            "function main(): i32 { let value: i32 = 1; if (true) { let value: i32 = 2; } return value; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );

        let error = process
            .compile()
            .expect_err("reject visible local shadowing");
        assert!(matches!(
            error,
            crate::compiler::CompileError::Frontend(message)
                if message.contains("let binding 'value' shadows existing variable")
        ));
    }

    #[test]
    fn lowers_boolean_conditions_with_native_short_circuit_semantics() {
        let mut process = WasmProcess::new();
        process.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
        process.upsert_file(
            "short_circuit.stasis",
            "global values: i32[2]; function main(): i32 { let index: i32 = -1; if (index >= 0 && values[index] == 0) { return 1; } if (index < 0 || values[index] == 0) { return 2; } return 0; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
        );
        process.compile().expect("compile short-circuit conditions");
    }
}
