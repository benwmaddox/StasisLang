//! Source-derived compiler analysis shared by all target backends.
#![allow(clippy::type_complexity)]

use crate::backend::runtime_exports::is_aot_runtime_export_symbol;
use crate::compiler::{FunctionId, FunctionMeta, SourceFile};
use crate::frontend::asset_folder::ASSET_PATHS_TYPE_NAME;
use crate::frontend::body_parser::*;
use crate::frontend::constant_evaluation::ScalarConstantEvaluator;
use crate::frontend::constant_index::CompileTimeDeclarationIndex;
use crate::frontend::module_graph::ModuleGraph;
use crate::frontend::parser::{
    parse_top_level_extern_functions, parse_top_level_type_layout, ParsedExternFunctionDeclaration,
    ParsedField, ParsedGlobalBlockDefinition, ParsedStructDefinition, ParsedTypeLayout,
};
use crate::frontend::types::{
    SourceTypeOrigin, TypeCategory, TypeId, TypeTable, TypedCollectionDescriptor, TYPE_ID_BOOL,
    TYPE_ID_F32, TYPE_ID_F64, TYPE_ID_I32, TYPE_ID_I64, TYPE_ID_U16, TYPE_ID_U32, TYPE_ID_U8,
    TYPE_ID_VOID,
};
use crate::ir::hir::{
    ComparisonOp, ExternCallIdentity, FunctionHIR, SimpleCondition, SimpleExpr, SimpleStmt,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;

/// `ascii` and `utf8` text, including `string`.
pub(crate) fn is_text_type(type_id: TypeId, type_table: &TypeTable) -> bool {
    type_table.type_info(type_id).is_some_and(|info| {
        matches!(
            info.category,
            TypeCategory::AsciiFixed
                | TypeCategory::AsciiView
                | TypeCategory::Utf8Fixed
                | TypeCategory::Utf8View
        )
    })
}

/// Why a comparison with an array or text on at least one side cannot compile,
/// if it cannot.
pub(crate) fn array_comparison_error(
    op: ComparisonOp,
    lhs: TypeId,
    rhs: TypeId,
    type_table: &TypeTable,
) -> Option<String> {
    if is_text_type(lhs, type_table) && is_text_type(rhs, type_table) {
        return (!matches!(op, ComparisonOp::Eq | ComparisonOp::Ne))
            .then(|| "text can only be compared with '==' or '!='".to_string());
    }
    let name = |type_id: TypeId| {
        type_table
            .type_info(type_id)
            .map_or_else(|| type_id.to_string(), |info| info.name.clone())
    };
    Some(format!(
        "cannot compare {} and {}: text can only be compared with text, and arrays element by element",
        name(lhs),
        name(rhs)
    ))
}

#[derive(Debug, Clone)]
pub(crate) struct CallSignature {
    pub(crate) function_id: Option<FunctionId>,
    pub(crate) extern_symbol: Option<String>,
    pub(crate) extern_identity: Option<ExternCallIdentity>,
    pub(crate) extern_source_path: Option<String>,
    pub(crate) params: Vec<TypeId>,
    pub(crate) return_type: TypeId,
}

#[derive(Debug, Clone)]
pub(crate) struct ExternCallSignature {
    pub(crate) name: String,
    pub(crate) symbol_candidates: Vec<String>,
    pub(crate) declared_params: Vec<String>,
    pub(crate) declared_return_type: String,
    pub(crate) params: Vec<TypeId>,
    pub(crate) return_type: TypeId,
    pub(crate) source_path: String,
    pub(crate) trusted_graphics_source: bool,
    pub(crate) source_start: usize,
    pub(crate) source_end: usize,
}

impl ExternCallSignature {
    pub(crate) fn identity(&self) -> ExternCallIdentity {
        ExternCallIdentity {
            source_path: self.source_path.clone(),
            name: self.name.clone(),
            symbol_candidates: self.symbol_candidates.clone(),
            declared_params: self.declared_params.clone(),
            declared_return_type: self.declared_return_type.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedExternCallSignature {
    pub(crate) identity: ExternCallIdentity,
    pub(crate) name: String,
    pub(crate) symbol: String,
    pub(crate) source_path: String,
    pub(crate) trusted_graphics_source: bool,
    pub(crate) source_start: usize,
    pub(crate) source_end: usize,
    pub(crate) params: Vec<TypeId>,
    pub(crate) return_type: TypeId,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ExternImportKey {
    pub(crate) symbol: String,
    pub(crate) params: Vec<TypeId>,
    pub(crate) return_type: TypeId,
}

pub(crate) type CallSignatureMap = HashMap<String, Vec<CallSignature>>;
pub(crate) type GlobalPathTypeMap = BTreeMap<String, TypeId>;
pub(crate) type ConstantValueMap = BTreeMap<String, ConstantValue>;
pub(crate) type CollectionInfoMap = BTreeMap<String, ForeachCollectionInfo>;
pub(crate) type TypedCollectionInfoMap = BTreeMap<String, TypedCollectionDescriptor>;
pub(crate) type NamedStructFieldTypeMap = BTreeMap<TypeId, BTreeMap<String, TypeId>>;
pub(crate) type ExternSymbolAddressMap = BTreeMap<String, usize>;

#[derive(Debug, Clone)]
pub(crate) struct CompileAnalysisCache {
    #[allow(dead_code)]
    pub(crate) files_fingerprint: u64,
    pub(crate) call_signatures: CallSignatureMap,
    pub(crate) resolved_extern_signatures: Vec<ResolvedExternCallSignature>,
    pub(crate) global_path_types: GlobalPathTypeMap,
    pub(crate) constant_values: ConstantValueMap,
    pub(crate) collection_infos: CollectionInfoMap,
    pub(crate) typed_collection_descriptors: TypedCollectionInfoMap,
    pub(crate) named_struct_field_types: NamedStructFieldTypeMap,
    /// Block layout of every struct type (docs/state_blocks.md).
    pub(crate) struct_block_layouts: crate::backend::state_blocks::StructBlockLayouts,
    pub(crate) extern_symbol_addresses: ExternSymbolAddressMap,
    pub(crate) initialization_plan: crate::backend::state_initialization::StateInitializationPlan,
}

pub(crate) fn compile_time_context_for_files(
    files: &[SourceFile],
) -> Result<(ModuleGraph, CompileTimeDeclarationIndex), String> {
    let sources = files
        .iter()
        .map(|file| (file.path.clone(), file.original_content.clone()))
        .collect::<BTreeMap<_, _>>();
    let (module_graph, _) = ModuleGraph::load(files.iter().map(|file| file.path.clone()), |path| {
        sources
            .get(path)
            .cloned()
            .ok_or_else(|| format!("source file '{path}' is unavailable"))
    })
    .map_err(|diagnostic| diagnostic.message)?;
    let constant_index = CompileTimeDeclarationIndex::build(files).map_err(|(path, message)| {
        format!("failed indexing compile-time declarations in {path}: {message}")
    })?;
    Ok((module_graph, constant_index))
}

fn canonicalize_layout_array_extents(
    layout: &mut ParsedTypeLayout,
    scope_path: &str,
    module_graph: &ModuleGraph,
    constant_index: &CompileTimeDeclarationIndex,
    constant_values: &ConstantValueMap,
) -> Result<(), String> {
    for structure in &mut layout.structs {
        for field in &mut structure.fields {
            field.type_name = canonicalize_source_array_extent(
                &field.type_name,
                scope_path,
                module_graph,
                constant_index,
                constant_values,
            )?;
        }
    }
    for global in &mut layout.globals {
        global.type_name = canonicalize_source_array_extent(
            &global.type_name,
            scope_path,
            module_graph,
            constant_index,
            constant_values,
        )?;
    }
    for block in &mut layout.global_blocks {
        for field in &mut block.fields {
            field.type_name = canonicalize_source_array_extent(
                &field.type_name,
                scope_path,
                module_graph,
                constant_index,
                constant_values,
            )?;
        }
    }
    Ok(())
}

pub(crate) type SourceTypeLayouts = BTreeMap<String, ParsedTypeLayout>;

pub(crate) fn normalized_source_type_layouts(
    files: &[SourceFile],
    module_graph: &ModuleGraph,
    constant_index: &CompileTimeDeclarationIndex,
    constant_values: &ConstantValueMap,
) -> Result<SourceTypeLayouts, String> {
    let mut layouts = BTreeMap::new();
    for file in files {
        let mut layout = parse_top_level_type_layout(&file.content).map_err(|error| {
            format!(
                "failed parsing top-level type layout in {}: {error}",
                file.path
            )
        })?;
        canonicalize_layout_array_extents(
            &mut layout,
            &file.path,
            module_graph,
            constant_index,
            constant_values,
        )?;
        layouts.insert(file.path.clone(), layout);
    }
    Ok(layouts)
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ConstantValue {
    I32 {
        value: i32,
        type_id: TypeId,
    },
    F32(f32),
    F64(f64),
    Bool(bool),
    String {
        value: String,
        type_id: TypeId,
    },
    AssetPaths {
        paths: std::sync::Arc<[String]>,
        type_id: TypeId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ForeachCollectionInfo {
    pub(crate) len: i32,
    pub(crate) element_type: Option<TypeId>,
    pub(crate) field_types: BTreeMap<String, TypeId>,
    pub(crate) element_shape: String,
    pub(crate) fully_migratable: bool,
}

pub(crate) fn fixed_array_lane_type_and_len(
    type_table: &TypeTable,
    type_id: TypeId,
) -> Option<(TypeId, i32)> {
    if type_table.type_info(type_id)?.category != crate::frontend::types::TypeCategory::ArrayFixed {
        return None;
    }
    Some((
        type_table.indexed_element_type_id(type_id)?,
        type_table.fixed_collection_len(type_id)?,
    ))
}

pub(crate) fn is_nested_fixed_array_collection_path(
    path: &str,
    collection_infos: &CollectionInfoMap,
    type_table: &TypeTable,
) -> bool {
    collection_infos
        .iter()
        .any(|(collection_path, collection)| {
            let Some(suffix) = path
                .strip_prefix(collection_path)
                .and_then(|suffix| suffix.strip_prefix('.'))
            else {
                return false;
            };
            collection.field_types.get(suffix).is_some_and(|type_id| {
                fixed_array_lane_type_and_len(type_table, *type_id).is_some()
            })
        })
}

pub(crate) fn collect_supported_call_signatures(
    functions: &[FunctionMeta],
    extern_signatures: &[ResolvedExternCallSignature],
    type_table: &TypeTable,
) -> CallSignatureMap {
    let mut map: CallSignatureMap = HashMap::new();
    for function in functions {
        if !is_supported_call_lane_type(function.return_type, type_table, true) {
            continue;
        }
        if !function
            .params
            .iter()
            .copied()
            .all(|param| is_supported_call_lane_type(param, type_table, false))
        {
            continue;
        }
        map.entry(function.name.clone())
            .or_default()
            .push(CallSignature {
                function_id: Some(function.id),
                extern_symbol: None,
                extern_identity: None,
                extern_source_path: None,
                params: function.params.clone(),
                return_type: function.return_type,
            });
        map.entry(format!("{}.{}", function.module_alias, function.name))
            .or_default()
            .push(CallSignature {
                function_id: Some(function.id),
                extern_symbol: None,
                extern_identity: None,
                extern_source_path: None,
                params: function.params.clone(),
                return_type: function.return_type,
            });
    }
    for signature in extern_signatures {
        if !is_supported_call_lane_type(signature.return_type, type_table, true) {
            continue;
        }
        if !signature
            .params
            .iter()
            .copied()
            .all(|param| is_supported_call_lane_type(param, type_table, false))
        {
            continue;
        }
        map.entry(signature.name.clone())
            .or_default()
            .push(CallSignature {
                function_id: None,
                extern_symbol: Some(signature.symbol.clone()),
                extern_identity: Some(signature.identity.clone()),
                extern_source_path: Some(signature.source_path.clone()),
                params: signature.params.clone(),
                return_type: signature.return_type,
            });
    }
    map
}

pub(crate) fn is_supported_call_lane_type(
    type_id: TypeId,
    type_table: &TypeTable,
    allow_void: bool,
) -> bool {
    if type_table.is_typed_collection_type(type_id) {
        return false;
    }
    if allow_void && type_id == TYPE_ID_VOID {
        return true;
    }
    type_id == TYPE_ID_F32
        || type_id == TYPE_ID_F64
        || type_id == TYPE_ID_I64
        || is_i32_abi_compatible_type(type_id, type_table)
}

pub(crate) fn collect_supported_extern_call_signatures(
    files: &[SourceFile],
    type_table: &mut TypeTable,
) -> Result<Vec<ExternCallSignature>, String> {
    let mut out = Vec::new();
    for file in files {
        let declarations = parse_top_level_extern_functions(&file.content).map_err(|error| {
            format!(
                "failed parsing extern declarations in {}: {error}",
                file.path
            )
        })?;
        for declaration in declarations {
            let mut signature = build_extern_call_signature(type_table, declaration.clone())?;
            signature.source_path = file.path.clone();
            signature.trusted_graphics_source =
                crate::frontend::module_graph::is_recognized_graphics_implementation_source(
                    &file.path,
                    &file.original_content,
                ) || crate::frontend::module_graph::is_explicit_graphics_test_seam_path(&file.path);
            signature.source_start = declaration.name_range.start;
            signature.source_end = declaration.name_range.end;
            reject_i64_in_extern_signatures(std::slice::from_ref(&signature))?;
            out.push(signature);
        }
    }
    Ok(out)
}

pub(crate) fn resolve_extern_call_signatures_with(
    extern_signatures: &[ExternCallSignature],
    resolve_candidate: impl FnMut(&ExternCallSignature, &str) -> Option<usize>,
) -> Result<(Vec<ResolvedExternCallSignature>, ExternSymbolAddressMap), String> {
    resolve_extern_call_signatures_with_index(extern_signatures, resolve_candidate)
        .map_err(|(_, error)| error)
}

pub(crate) fn resolve_extern_call_signatures_with_index(
    extern_signatures: &[ExternCallSignature],
    mut resolve_candidate: impl FnMut(&ExternCallSignature, &str) -> Option<usize>,
) -> Result<(Vec<ResolvedExternCallSignature>, ExternSymbolAddressMap), (usize, String)> {
    let mut resolved = Vec::with_capacity(extern_signatures.len());
    let mut symbol_addresses: ExternSymbolAddressMap = BTreeMap::new();
    for (index, signature) in extern_signatures.iter().enumerate() {
        let mut selected: Option<(String, usize)> = None;
        for candidate in &signature.symbol_candidates {
            if let Some(address) = resolve_candidate(signature, candidate) {
                selected = Some((candidate.clone(), address));
                break;
            }
        }
        let Some((symbol, address)) = selected else {
            return Err((
                index,
                format!(
                    "unresolved extern call target '{}' with candidates {:?}",
                    signature.name, signature.symbol_candidates
                ),
            ));
        };
        symbol_addresses.insert(symbol.clone(), address);
        resolved.push(ResolvedExternCallSignature {
            identity: signature.identity(),
            name: signature.name.clone(),
            symbol,
            source_path: signature.source_path.clone(),
            trusted_graphics_source: signature.trusted_graphics_source,
            source_start: signature.source_start,
            source_end: signature.source_end,
            params: signature.params.clone(),
            return_type: signature.return_type,
        });
    }
    Ok((resolved, symbol_addresses))
}

pub(crate) fn resolve_preferred_extern_call_signatures(
    extern_signatures: &[ExternCallSignature],
) -> Result<(Vec<ResolvedExternCallSignature>, ExternSymbolAddressMap), String> {
    resolve_extern_call_signatures_with(extern_signatures, |signature, candidate| {
        if is_aot_runtime_export_symbol(candidate) || signature.symbol_candidates.len() == 1 {
            Some(0)
        } else {
            None
        }
    })
}

pub(crate) fn build_compile_analysis_cache(
    files: &[SourceFile],
    module_graph: &ModuleGraph,
    functions: &[FunctionMeta],
    type_table: &mut TypeTable,
    files_fingerprint: u64,
    extern_resolver: impl FnOnce(
        &[ExternCallSignature],
    ) -> Result<
        (Vec<ResolvedExternCallSignature>, ExternSymbolAddressMap),
        String,
    >,
) -> Result<CompileAnalysisCache, String> {
    let extern_signatures = collect_supported_extern_call_signatures(files, type_table)?;
    let (resolved_extern_signatures, extern_symbol_addresses) =
        extern_resolver(&extern_signatures)?;
    build_compile_analysis_cache_from_resolved_externs(
        files,
        module_graph,
        functions,
        type_table,
        files_fingerprint,
        resolved_extern_signatures,
        extern_symbol_addresses,
    )
}

pub(crate) fn build_compile_analysis_cache_from_resolved_externs(
    files: &[SourceFile],
    module_graph: &ModuleGraph,
    functions: &[FunctionMeta],
    type_table: &mut TypeTable,
    files_fingerprint: u64,
    resolved_extern_signatures: Vec<ResolvedExternCallSignature>,
    extern_symbol_addresses: ExternSymbolAddressMap,
) -> Result<CompileAnalysisCache, String> {
    let constant_index = CompileTimeDeclarationIndex::build(files).map_err(|(path, message)| {
        format!("failed indexing compile-time declarations in {path}: {message}")
    })?;
    build_compile_analysis_cache_from_resolved_externs_with_index(
        files,
        module_graph,
        functions,
        type_table,
        files_fingerprint,
        resolved_extern_signatures,
        extern_symbol_addresses,
        &constant_index,
    )
}

pub(crate) fn build_compile_analysis_cache_from_resolved_externs_with_index(
    files: &[SourceFile],
    module_graph: &ModuleGraph,
    functions: &[FunctionMeta],
    type_table: &mut TypeTable,
    files_fingerprint: u64,
    resolved_extern_signatures: Vec<ResolvedExternCallSignature>,
    extern_symbol_addresses: ExternSymbolAddressMap,
    constant_index: &CompileTimeDeclarationIndex,
) -> Result<CompileAnalysisCache, String> {
    validate_privileged_graphics_extern_provenance(&resolved_extern_signatures)?;
    let call_signatures =
        collect_supported_call_signatures(functions, &resolved_extern_signatures, type_table);
    let constant_values = collect_top_level_constant_values(files, type_table)?;
    // Validate compiler-owned collection applications first so diagnostics
    // retain the persistent state path and source file instead of surfacing as
    // an unscoped type-interning error from the ordinary global inventory.
    let typed_collection_descriptors = collect_typed_collection_descriptors(files, type_table)?;
    let normalized_layouts =
        normalized_source_type_layouts(files, module_graph, constant_index, &constant_values)?;
    let global_path_types =
        collect_global_path_types_internal(&normalized_layouts, type_table, &constant_values)?;
    let collection_infos = collect_foreach_collection_infos_from_layouts(
        &normalized_layouts,
        type_table,
        &constant_values,
    )?;
    let named_struct_field_types = collect_named_struct_field_types_from_layouts(
        &normalized_layouts,
        type_table,
        &constant_values,
    )?;
    reject_i64_storage(
        &global_path_types,
        &collection_infos,
        &named_struct_field_types,
        type_table,
    )?;
    reject_non_scalar_struct_extern_params(
        &resolved_extern_signatures,
        &struct_definitions(&normalized_layouts)?,
        &named_struct_field_types,
        type_table,
    )?;
    let struct_block_layouts = crate::backend::state_blocks::plan_struct_blocks(
        &struct_definitions(&normalized_layouts)?,
        type_table,
        &constant_values,
    )?;
    let initialization_catalog = collect_scalar_field_initializers(
        files,
        &normalized_layouts,
        module_graph,
        type_table,
        &constant_values,
        constant_index,
    )
    .map_err(|error| format!("{}: {}", error.path, error.message))?;
    let initialization_plan = build_state_initialization_plan(
        files,
        &initialization_catalog,
        module_graph,
        type_table,
        &global_path_types,
        &collection_infos,
    )
    .map_err(|error| format!("{}: {}", error.path, error.message))?;
    Ok(CompileAnalysisCache {
        files_fingerprint,
        call_signatures,
        resolved_extern_signatures,
        global_path_types,
        constant_values,
        collection_infos,
        typed_collection_descriptors,
        named_struct_field_types,
        struct_block_layouts,
        extern_symbol_addresses,
        initialization_plan,
    })
}

const I64_STORAGE_NOTE: &str =
    "i64 is supported only as a local, parameter or return type; storage, constants and extern signatures are not supported yet";

/// `i64` has no storage lane: state layout, replay, hot swap and the host
/// runtimes are 32-bit. Refuse it everywhere it would be stored, so it can never
/// be silently narrowed.
fn reject_i64_storage(
    global_path_types: &GlobalPathTypeMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    types: &TypeTable,
) -> Result<(), String> {
    let is_i64 = |type_id: TypeId| {
        type_id == TYPE_ID_I64 || types.indexed_element_type_id(type_id) == Some(TYPE_ID_I64)
    };
    for (path, type_id) in global_path_types {
        if is_i64(*type_id) {
            return Err(format!("'{path}' has type i64: {I64_STORAGE_NOTE}"));
        }
    }
    for (path, info) in collection_infos {
        if info.element_type.is_some_and(is_i64) || info.field_types.values().any(|ty| is_i64(*ty))
        {
            return Err(format!(
                "collection '{path}' holds i64 values: {I64_STORAGE_NOTE}"
            ));
        }
    }
    for fields in named_struct_field_types.values() {
        if let Some((field, _)) = fields.iter().find(|(_, type_id)| is_i64(**type_id)) {
            return Err(format!(
                "struct field '{field}' has type i64: {I64_STORAGE_NOTE}"
            ));
        }
    }
    Ok(())
}

/// A host extern's struct parameter is passed as one address per field, in
/// field-name order (`docs/host_extern_arrays.md`). Native and Wasm lowering
/// both take the order from here.
pub(crate) fn host_struct_param_fields(
    type_id: TypeId,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> Option<impl Iterator<Item = (&str, TypeId)>> {
    named_struct_field_types
        .get(&type_id)
        .map(|fields| fields.iter().map(|(name, ty)| (name.as_str(), *ty)))
}

/// Field addresses only make sense for scalar fields; a struct with an array
/// or nested struct field has no host ABI and is refused on every backend.
/// The leaf map types an array field by its element, so the declared field
/// types decide: no arrays, no nested structs.
fn reject_non_scalar_struct_extern_params(
    signatures: &[ResolvedExternCallSignature],
    declared_fields: &BTreeMap<String, Vec<ParsedField>>,
    named_struct_field_types: &NamedStructFieldTypeMap,
    types: &TypeTable,
) -> Result<(), String> {
    for signature in signatures {
        for param in &signature.params {
            let Some(leaves) = named_struct_field_types.get(param) else {
                continue;
            };
            let type_name = types
                .type_info(*param)
                .map_or_else(|| param.to_string(), |info| info.name.clone());
            let non_scalar = declared_fields
                .get(&type_name)
                .into_iter()
                .flatten()
                .find(|field| {
                    field.type_name.contains('[')
                        || declared_fields.contains_key(&field.type_name)
                        || !leaves.get(&field.name).is_some_and(|ty| {
                            *ty == TYPE_ID_F32
                                || *ty == TYPE_ID_F64
                                || is_i32_abi_compatible_type(*ty, types)
                        })
                })
                .map(|field| field.name.as_str());
            if let Some(field) = non_scalar {
                return Err(format!(
                    "host extern '{}' cannot take struct type '{type_name}': field '{field}' is not a scalar",
                    signature.name
                ));
            }
        }
    }
    Ok(())
}

fn reject_i64_in_extern_signatures(signatures: &[ExternCallSignature]) -> Result<(), String> {
    for signature in signatures {
        if signature.return_type == TYPE_ID_I64 || signature.params.contains(&TYPE_ID_I64) {
            return Err(format!(
                "extern function '{}' uses i64: {I64_STORAGE_NOTE}",
                signature.name
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_state_field_defaults(
    files: &[SourceFile],
    module_graph: &ModuleGraph,
    type_table: &mut TypeTable,
    constant_index: &CompileTimeDeclarationIndex,
) -> Result<(), crate::backend::state_initialization::StateInitializationError> {
    let constants = collect_top_level_constant_values(files, type_table).map_err(|message| {
        crate::backend::state_initialization::StateInitializationError {
            path: files
                .first()
                .map_or_else(String::new, |file| file.path.clone()),
            range: 0..0,
            symbol: String::new(),
            message,
        }
    })?;
    let normalized_layouts =
        normalized_source_type_layouts(files, module_graph, constant_index, &constants).map_err(
            |message| crate::backend::state_initialization::StateInitializationError {
                path: files
                    .first()
                    .map_or_else(String::new, |file| file.path.clone()),
                range: 0..0,
                symbol: String::new(),
                message,
            },
        )?;
    let catalog = collect_scalar_field_initializers(
        files,
        &normalized_layouts,
        module_graph,
        type_table,
        &constants,
        constant_index,
    )?;
    if !catalog.has_explicit_defaults() {
        return Ok(());
    }

    let global_path_types =
        collect_global_path_types_internal(&normalized_layouts, type_table, &constants).map_err(
            |message| crate::backend::state_initialization::StateInitializationError {
                path: files
                    .first()
                    .map_or_else(String::new, |file| file.path.clone()),
                range: 0..0,
                symbol: String::new(),
                message,
            },
        )?;
    let collection_infos =
        collect_foreach_collection_infos_from_layouts(&normalized_layouts, type_table, &constants)
            .map_err(
                |message| crate::backend::state_initialization::StateInitializationError {
                    path: files
                        .first()
                        .map_or_else(String::new, |file| file.path.clone()),
                    range: 0..0,
                    symbol: String::new(),
                    message,
                },
            )?;
    build_state_initialization_plan(
        files,
        &catalog,
        module_graph,
        type_table,
        &global_path_types,
        &collection_infos,
    )
    .map(|_| ())
}

#[derive(Debug, Clone)]
struct StateStructDefinition {
    path: String,
    source_origin: SourceTypeOrigin,
    definition: ParsedStructDefinition,
}

#[derive(Debug, Clone)]
struct StateGlobalRoot {
    source_path: String,
    name: String,
    type_name: String,
}

#[derive(Debug, Clone)]
struct StateGlobalBlockRoot {
    source_path: String,
    definition: ParsedGlobalBlockDefinition,
}

#[derive(Debug, Clone)]
enum InitializerOwner {
    Struct {
        definition_path: String,
        concrete_name: String,
        source_origin: SourceTypeOrigin,
    },
    GlobalBlock {
        block_name: String,
        source_path: String,
    },
}

#[derive(Debug, Clone)]
struct PendingStateDefault {
    owner: InitializerOwner,
    field: ParsedField,
    expected_type: TypeId,
    scope_path: String,
}

#[derive(Debug, Clone, Default)]
struct StateInitializationCatalog {
    structs: BTreeMap<(String, String), StateStructDefinition>,
    globals: Vec<StateGlobalRoot>,
    global_blocks: Vec<StateGlobalBlockRoot>,
    struct_defaults: BTreeMap<
        (String, String, String),
        crate::backend::state_initialization::TypedScalarDefault,
    >,
    global_block_defaults: BTreeMap<
        (String, String, String),
        crate::backend::state_initialization::TypedScalarDefault,
    >,
}

impl StateInitializationCatalog {
    fn has_explicit_defaults(&self) -> bool {
        !self.struct_defaults.is_empty() || !self.global_block_defaults.is_empty()
    }
}

/// What a struct literal writes for one field it does not name.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum StructLiteralFieldKind {
    /// A scalar or enum lane: the declared default, or zero.
    Scalar(String),
    /// A nested struct, filled field by field the same way.
    Struct(String),
    /// Storage a literal cannot reset field by field (arrays, text buffers);
    /// the literal must name it.
    Unsupported(String),
    /// An enum field whose default value (or zero) is not one of its members;
    /// the literal must name it. Holds the enum name and the value.
    EnumWithoutDefaultMember(String, i32),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StructLiteralField {
    pub(crate) name: String,
    pub(crate) kind: StructLiteralFieldKind,
}

/// Fields of every concrete struct, by name, in declaration order. `None`
/// marks a name declared by more than one module, which a literal cannot use.
pub(crate) type StructLiteralCatalog = BTreeMap<String, Option<Vec<StructLiteralField>>>;

/// The source text an omitted scalar field stores: its evaluated declared
/// default, or zero for its storage type.
fn struct_literal_default_text(
    type_name: &str,
    default: Option<&crate::backend::state_initialization::TypedScalarDefault>,
) -> Result<String, String> {
    use crate::backend::state_initialization::ScalarStorageKind;
    let float_text = |value: f64| {
        if !value.is_finite() {
            return Err(format!(
                "field default {value} of type '{type_name}' cannot be written by a struct literal"
            ));
        }
        let text = value.to_string();
        Ok(if text.contains('.') {
            text
        } else {
            format!("{text}.0")
        })
    };
    let Some(default) = default else {
        return Ok(match type_name {
            "f32" | "f64" => "0.0".to_string(),
            "bool" => "false".to_string(),
            _ => "0".to_string(),
        });
    };
    match default.storage_kind {
        ScalarStorageKind::Bool => Ok((default.bits != 0).to_string()),
        ScalarStorageKind::I32 => Ok((default.bits as u32 as i32).to_string()),
        ScalarStorageKind::U8 | ScalarStorageKind::U16 | ScalarStorageKind::U32 => {
            Ok(default.bits.to_string())
        }
        ScalarStorageKind::F32 => float_text(f64::from(f32::from_bits(default.bits as u32))),
        ScalarStorageKind::F64 => float_text(f64::from_bits(default.bits)),
    }
}

/// Struct literal field plans for every concrete struct (docs/spec.md struct
/// literals). Omitted scalar fields take their evaluated declared defaults.
pub(crate) fn struct_literal_catalog(
    files: &[SourceFile],
    module_graph: &ModuleGraph,
    type_table: &mut TypeTable,
    constant_index: &CompileTimeDeclarationIndex,
) -> Result<StructLiteralCatalog, String> {
    let constants = collect_top_level_constant_values(files, type_table)?;
    let layouts = normalized_source_type_layouts(files, module_graph, constant_index, &constants)?;
    let initializers = collect_scalar_field_initializers(
        files,
        &layouts,
        module_graph,
        type_table,
        &constants,
        constant_index,
    )
    .map_err(|error| error.message)?;
    // Declarations come from the layouts: the initializer catalog only
    // carries them when the program has at least one explicit default.
    let concrete_structs = || {
        files
            .iter()
            .filter_map(|file| Some((&file.path, layouts.get(&file.path)?)))
            .flat_map(|(path, layout)| layout.structs.iter().map(move |s| (path, s)))
            .filter(|(_, structure)| structure.generic_parameters.is_empty())
    };
    let struct_names: BTreeSet<&str> = concrete_structs()
        .map(|(_, structure)| structure.name.as_str())
        .collect();
    let enum_names: BTreeSet<&str> = files
        .iter()
        .filter_map(|file| layouts.get(&file.path))
        .flat_map(|layout| layout.enums.iter().map(|item| item.name.as_str()))
        .collect();
    let mut catalog = StructLiteralCatalog::new();
    for (path, structure) in concrete_structs() {
        let name = &structure.name;
        let mut fields = Vec::new();
        for field in &structure.fields {
            let type_name = field.type_name.trim();
            let bare = type_name.rsplit('.').next().unwrap_or(type_name);
            let kind = if type_name.contains('[') || type_name == "string" {
                StructLiteralFieldKind::Unsupported(type_name.to_string())
            } else if struct_names.contains(bare) {
                StructLiteralFieldKind::Struct(bare.to_string())
            } else if enum_names.contains(bare) {
                // There is no implicit i32 -> enum conversion (docs/spec.md
                // section 8), so an omitted enum field stores the member that
                // has its default value.
                let wanted = initializers
                    .struct_defaults
                    .get(&(path.clone(), name.clone(), field.name.clone()))
                    .map_or(0, |default| default.bits as u32 as i32);
                let prefix = format!("{bare}.");
                let member = constants.iter().find_map(|(constant, value)| {
                    let member = constant.strip_prefix(&prefix)?;
                    matches!(value, ConstantValue::I32 { value, .. } if *value == wanted)
                        .then_some(member)
                });
                match member {
                    Some(member) => StructLiteralFieldKind::Scalar(format!("{type_name}.{member}")),
                    None => {
                        StructLiteralFieldKind::EnumWithoutDefaultMember(bare.to_string(), wanted)
                    }
                }
            } else {
                let default = initializers.struct_defaults.get(&(
                    path.clone(),
                    name.clone(),
                    field.name.clone(),
                ));
                StructLiteralFieldKind::Scalar(struct_literal_default_text(type_name, default)?)
            };
            fields.push(StructLiteralField {
                name: field.name.clone(),
                kind,
            });
        }
        match catalog.get_mut(name) {
            // The same name from two modules is ambiguous in a literal.
            Some(existing) => *existing = None,
            None => {
                catalog.insert(name.clone(), Some(fields));
            }
        }
    }
    Ok(catalog)
}

#[derive(Debug, Clone)]
struct CollectionLaneContext {
    collection_path: String,
    lane_prefix: String,
}

/// Validate and evaluate every explicit concrete scalar field default once.
/// The evaluator is constructed only when the parsed source actually contains
/// a field initializer, and is shared by all defaults in this analysis pass.
fn collect_scalar_field_initializers(
    files: &[SourceFile],
    layouts: &SourceTypeLayouts,
    module_graph: &ModuleGraph,
    type_table: &mut TypeTable,
    constant_values: &ConstantValueMap,
    constant_index: &CompileTimeDeclarationIndex,
) -> Result<
    StateInitializationCatalog,
    crate::backend::state_initialization::StateInitializationError,
> {
    use crate::backend::state_initialization::{
        ScalarStorageKind, StableDeclaredTypeIdentity, StateInitializationError, TypedScalarDefault,
    };

    let mut catalog = StateInitializationCatalog::default();
    let mut pending = Vec::new();

    for file in files {
        let layout = layouts
            .get(&file.path)
            .ok_or_else(|| StateInitializationError {
                path: file.path.clone(),
                range: 0..0,
                symbol: String::new(),
                message: "normalized state declarations are missing".to_string(),
            })?;

        for global in &layout.globals {
            catalog.globals.push(StateGlobalRoot {
                source_path: file.path.clone(),
                name: global.name.clone(),
                type_name: global.type_name.clone(),
            });
        }
        for block in &layout.global_blocks {
            catalog.global_blocks.push(StateGlobalBlockRoot {
                source_path: file.path.clone(),
                definition: block.clone(),
            });
        }

        for structure in &layout.structs {
            let type_id = type_table
                .resolve_or_intern(&structure.name)
                .map_err(|message| StateInitializationError {
                    path: file.path.clone(),
                    range: 0..0,
                    symbol: structure.name.clone(),
                    message,
                })?;
            let origin = type_table
                .source_type_origin(type_id)
                .cloned()
                .unwrap_or_else(|| SourceTypeOrigin {
                    path: file.path.clone(),
                    name: structure.name.clone(),
                });
            let key = (file.path.clone(), structure.name.clone());
            catalog.structs.insert(
                key,
                StateStructDefinition {
                    path: file.path.clone(),
                    source_origin: origin.clone(),
                    definition: structure.clone(),
                },
            );

            // Generic templates can contain unbound type and value parameters.
            // Their generated concrete declarations are present in `content`
            // and are evaluated below after substitution.
            if !structure.generic_parameters.is_empty() {
                continue;
            }
            for field in &structure.fields {
                let Some(initializer) = &field.initializer else {
                    continue;
                };
                let expected_type = resolve_global_path_type_id_with_index(
                    &field.type_name,
                    &file.path,
                    type_table,
                    constant_values,
                    module_graph,
                    constant_index,
                )
                .map_err(|message| {
                    state_field_error(
                        files,
                        &InitializerOwner::Struct {
                            definition_path: file.path.clone(),
                            concrete_name: structure.name.clone(),
                            source_origin: origin.clone(),
                        },
                        field,
                        &initializer.expression_range,
                        message,
                    )
                })?;
                pending.push(PendingStateDefault {
                    owner: InitializerOwner::Struct {
                        definition_path: file.path.clone(),
                        concrete_name: structure.name.clone(),
                        source_origin: origin.clone(),
                    },
                    field: field.clone(),
                    expected_type,
                    scope_path: origin.path.clone(),
                });
            }
        }

        for block in &layout.global_blocks {
            for field in &block.fields {
                let Some(initializer) = &field.initializer else {
                    continue;
                };
                let expected_type = resolve_global_path_type_id_with_index(
                    &field.type_name,
                    &file.path,
                    type_table,
                    constant_values,
                    module_graph,
                    constant_index,
                )
                .map_err(|message| {
                    state_field_error(
                        files,
                        &InitializerOwner::GlobalBlock {
                            block_name: block.name.clone(),
                            source_path: file.path.clone(),
                        },
                        field,
                        &initializer.expression_range,
                        message,
                    )
                })?;
                pending.push(PendingStateDefault {
                    owner: InitializerOwner::GlobalBlock {
                        block_name: block.name.clone(),
                        source_path: file.path.clone(),
                    },
                    field: field.clone(),
                    expected_type,
                    scope_path: file.path.clone(),
                });
            }
        }
    }

    let mut evaluator =
        ScalarConstantEvaluator::new_with_index(files, module_graph, type_table, constant_index)
            .map_err(|message| StateInitializationError {
                path: files
                    .first()
                    .map_or_else(String::new, |file| file.path.clone()),
                range: 0..0,
                symbol: String::new(),
                message,
            })?;
    evaluator
        .validate_all_group_members()
        .map_err(|(id, range, message)| StateInitializationError {
            path: id.source_path,
            range,
            symbol: id.member,
            message,
        })?;

    if pending.is_empty() {
        return Ok(StateInitializationCatalog::default());
    }

    for item in pending {
        let initializer = item
            .field
            .initializer
            .as_ref()
            .expect("pending state defaults always have an initializer");
        let evaluated = evaluator
            .evaluate(
                &item.scope_path,
                &initializer.expression,
                item.expected_type,
            )
            .map_err(|message| {
                state_field_error(
                    files,
                    &item.owner,
                    &item.field,
                    &initializer.expression_range,
                    message,
                )
            })?;
        let type_info = type_table.type_info(item.expected_type).ok_or_else(|| {
            state_field_error(
                files,
                &item.owner,
                &item.field,
                &initializer.expression_range,
                format!("unknown field type {}", item.expected_type),
            )
        })?;
        let storage_kind = match item.expected_type {
            TYPE_ID_BOOL => ScalarStorageKind::Bool,
            TYPE_ID_I32 => ScalarStorageKind::I32,
            TYPE_ID_U8 => ScalarStorageKind::U8,
            TYPE_ID_U16 => ScalarStorageKind::U16,
            TYPE_ID_U32 => ScalarStorageKind::U32,
            TYPE_ID_F32 => ScalarStorageKind::F32,
            TYPE_ID_F64 => ScalarStorageKind::F64,
            _ if type_info.category == TypeCategory::Named
                && evaluated.nominal_origin.is_some() =>
            {
                ScalarStorageKind::I32
            }
            _ => {
                return Err(state_field_error(
                    files,
                    &item.owner,
                    &item.field,
                    &initializer.expression_range,
                    format!(
                        "field default type '{}' has no scalar storage representation",
                        type_info.name
                    ),
                ));
            }
        };
        let typed_default = TypedScalarDefault {
            declared_type: StableDeclaredTypeIdentity {
                canonical_name: type_info.name.clone(),
                origin: evaluated
                    .nominal_origin
                    .clone()
                    .or_else(|| type_table.source_type_origin(item.expected_type).cloned()),
            },
            storage_kind,
            bits: evaluated.bits,
        };
        match item.owner {
            InitializerOwner::Struct {
                definition_path,
                concrete_name,
                ..
            } => {
                catalog.struct_defaults.insert(
                    (definition_path, concrete_name, item.field.name),
                    typed_default,
                );
            }
            InitializerOwner::GlobalBlock {
                block_name,
                source_path,
            } => {
                catalog
                    .global_block_defaults
                    .insert((source_path, block_name, item.field.name), typed_default);
            }
        }
    }

    Ok(catalog)
}

fn build_state_initialization_plan(
    files: &[SourceFile],
    catalog: &StateInitializationCatalog,
    module_graph: &ModuleGraph,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    collection_infos: &CollectionInfoMap,
) -> Result<
    crate::backend::state_initialization::StateInitializationPlan,
    crate::backend::state_initialization::StateInitializationError,
> {
    let mut plan = crate::backend::state_initialization::StateInitializationPlan::default();
    for global in &catalog.globals {
        visit_state_type(
            files,
            catalog,
            module_graph,
            type_table,
            global_path_types,
            collection_infos,
            &global.source_path,
            &global.type_name,
            &global.name,
            None,
            &mut BTreeSet::new(),
            &mut plan,
        )?;
    }
    for block in &catalog.global_blocks {
        for field in &block.definition.fields {
            let state_path = format!("{}.{}", block.definition.name, field.name);
            let key = (
                block.source_path.clone(),
                block.definition.name.clone(),
                field.name.clone(),
            );
            if let Some(value) = catalog.global_block_defaults.get(&key) {
                if !global_path_types.contains_key(&state_path) {
                    return Err(state_field_error(
                        files,
                        &InitializerOwner::GlobalBlock {
                            block_name: block.definition.name.clone(),
                            source_path: block.source_path.clone(),
                        },
                        field,
                        &field
                            .initializer
                            .as_ref()
                            .map(|initializer| initializer.expression_range.clone())
                            .unwrap_or(0..0),
                        format!(
                            "defaulted state path '{state_path}' has no allocated scalar storage"
                        ),
                    ));
                }
                insert_scalar_default(&mut plan.scalar_defaults, state_path.clone(), value.clone())
                    .map_err(|message| state_plan_error(&block.source_path, message))?;
            }
            visit_state_type(
                files,
                catalog,
                module_graph,
                type_table,
                global_path_types,
                collection_infos,
                &block.source_path,
                &field.type_name,
                &state_path,
                None,
                &mut BTreeSet::new(),
                &mut plan,
            )?;
        }
    }
    Ok(plan)
}

#[allow(clippy::too_many_arguments)]
fn visit_state_type(
    files: &[SourceFile],
    catalog: &StateInitializationCatalog,
    module_graph: &ModuleGraph,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    collection_infos: &CollectionInfoMap,
    scope_path: &str,
    type_name: &str,
    state_path: &str,
    collection_lane: Option<CollectionLaneContext>,
    visiting: &mut BTreeSet<(String, String)>,
    plan: &mut crate::backend::state_initialization::StateInitializationPlan,
) -> Result<(), crate::backend::state_initialization::StateInitializationError> {
    if let Some((element_type, _)) = parse_array_type_parts(type_name.trim()) {
        if collection_infos.contains_key(state_path) {
            return visit_state_type(
                files,
                catalog,
                module_graph,
                type_table,
                global_path_types,
                collection_infos,
                scope_path,
                element_type.trim(),
                state_path,
                Some(CollectionLaneContext {
                    collection_path: state_path.to_string(),
                    lane_prefix: String::new(),
                }),
                visiting,
                plan,
            );
        }
        return Ok(());
    }
    let Some(structure) = find_state_struct(catalog, module_graph, scope_path, type_name) else {
        return Ok(());
    };
    let visiting_key = (structure.path.clone(), structure.definition.name.clone());
    if !visiting.insert(visiting_key.clone()) {
        return Err(state_plan_error(
            &structure.path,
            format!(
                "recursive struct defaults are unsupported for '{}'",
                structure.definition.name
            ),
        ));
    }
    let definition_scope_path = structure.path.clone();
    for field in &structure.definition.fields {
        let child_path = format!("{state_path}.{}", field.name);
        let default_key = (
            structure.path.clone(),
            structure.definition.name.clone(),
            field.name.clone(),
        );
        if let Some(value) = catalog.struct_defaults.get(&default_key) {
            let owner = InitializerOwner::Struct {
                definition_path: structure.path.clone(),
                concrete_name: structure.definition.name.clone(),
                source_origin: structure.source_origin.clone(),
            };
            let initializer_range = field
                .initializer
                .as_ref()
                .map(|initializer| initializer.expression_range.clone())
                .unwrap_or(0..0);
            if let Some(lanes) = &collection_lane {
                let lane_path = if lanes.lane_prefix.is_empty() {
                    field.name.clone()
                } else {
                    format!("{}.{}", lanes.lane_prefix, field.name)
                };
                let collection = collection_infos
                    .get(&lanes.collection_path)
                    .ok_or_else(|| {
                        state_plan_error(
                            &structure.path,
                            format!(
                                "missing collection metadata for '{}'",
                                lanes.collection_path
                            ),
                        )
                    })?;
                if collection.field_types.contains_key(&lane_path) {
                    insert_lane_default(
                        &mut plan.collection_lane_defaults,
                        (lanes.collection_path.clone(), lane_path),
                        value.clone(),
                    )
                    .map_err(|message| state_plan_error(&structure.path, message))?;
                } else {
                    return Err(state_field_error(
                        files,
                        &owner,
                        field,
                        &initializer_range,
                        format!(
                            "defaulted state path '{child_path}' has no stored lane '{lane_path}' in owning collection '{}'",
                            lanes.collection_path
                        ),
                    ));
                }
            } else if global_path_types.contains_key(&child_path) {
                insert_scalar_default(&mut plan.scalar_defaults, child_path.clone(), value.clone())
                    .map_err(|message| state_plan_error(&structure.path, message))?;
            } else {
                return Err(state_field_error(
                    files,
                    &owner,
                    field,
                    &initializer_range,
                    format!("defaulted state path '{child_path}' has no allocated scalar storage"),
                ));
            }
        }

        if let Some((element_type, _)) = parse_array_type_parts(field.type_name.trim()) {
            if collection_infos.contains_key(&child_path) {
                let nested_lane = collection_lane
                    .as_ref()
                    .filter(|_| {
                        is_nested_fixed_array_collection_path(
                            &child_path,
                            collection_infos,
                            type_table,
                        )
                    })
                    .map(|lanes| CollectionLaneContext {
                        collection_path: lanes.collection_path.clone(),
                        lane_prefix: if lanes.lane_prefix.is_empty() {
                            field.name.clone()
                        } else {
                            format!("{}.{}", lanes.lane_prefix, field.name)
                        },
                    });
                visit_state_type(
                    files,
                    catalog,
                    module_graph,
                    type_table,
                    global_path_types,
                    collection_infos,
                    &definition_scope_path,
                    element_type.trim(),
                    &child_path,
                    nested_lane.or_else(|| {
                        Some(CollectionLaneContext {
                            collection_path: child_path.clone(),
                            lane_prefix: String::new(),
                        })
                    }),
                    visiting,
                    plan,
                )?;
            } else if let Some(parent_lanes) = &collection_lane {
                let element_type = element_type.trim();
                if find_state_struct(catalog, module_graph, &definition_scope_path, element_type)
                    .is_some()
                    && state_type_has_explicit_default(
                        catalog,
                        module_graph,
                        &definition_scope_path,
                        element_type,
                        &mut BTreeSet::new(),
                    )
                {
                    let lane_prefix = if parent_lanes.lane_prefix.is_empty() {
                        field.name.clone()
                    } else {
                        format!("{}.{}", parent_lanes.lane_prefix, field.name)
                    };
                    visit_state_type(
                        files,
                        catalog,
                        module_graph,
                        type_table,
                        global_path_types,
                        collection_infos,
                        &definition_scope_path,
                        element_type,
                        &child_path,
                        Some(CollectionLaneContext {
                            collection_path: parent_lanes.collection_path.clone(),
                            lane_prefix,
                        }),
                        visiting,
                        plan,
                    )?;
                }
            }
        } else if find_state_struct(
            catalog,
            module_graph,
            &definition_scope_path,
            &field.type_name,
        )
        .is_some()
        {
            let nested_lane = collection_lane.as_ref().map(|lanes| CollectionLaneContext {
                collection_path: lanes.collection_path.clone(),
                lane_prefix: if lanes.lane_prefix.is_empty() {
                    field.name.clone()
                } else {
                    format!("{}.{}", lanes.lane_prefix, field.name)
                },
            });
            visit_state_type(
                files,
                catalog,
                module_graph,
                type_table,
                global_path_types,
                collection_infos,
                &definition_scope_path,
                &field.type_name,
                &child_path,
                nested_lane,
                visiting,
                plan,
            )?;
        }
    }
    visiting.remove(&visiting_key);
    Ok(())
}

fn state_type_has_explicit_default(
    catalog: &StateInitializationCatalog,
    module_graph: &ModuleGraph,
    scope_path: &str,
    type_name: &str,
    visiting: &mut BTreeSet<(String, String)>,
) -> bool {
    if let Some((element_type, _)) = parse_array_type_parts(type_name.trim()) {
        return state_type_has_explicit_default(
            catalog,
            module_graph,
            scope_path,
            element_type.trim(),
            visiting,
        );
    }
    let Some(structure) = find_state_struct(catalog, module_graph, scope_path, type_name) else {
        return false;
    };
    let key = (structure.path.clone(), structure.definition.name.clone());
    if !visiting.insert(key.clone()) {
        return false;
    }
    let has_default = structure.definition.fields.iter().any(|field| {
        catalog.struct_defaults.contains_key(&(
            structure.path.clone(),
            structure.definition.name.clone(),
            field.name.clone(),
        )) || state_type_has_explicit_default(
            catalog,
            module_graph,
            &structure.path,
            &field.type_name,
            visiting,
        )
    });
    visiting.remove(&key);
    has_default
}

fn state_plan_error(
    path: &str,
    message: String,
) -> crate::backend::state_initialization::StateInitializationError {
    crate::backend::state_initialization::StateInitializationError {
        path: path.to_string(),
        range: 0..0,
        symbol: String::new(),
        message,
    }
}

fn find_state_struct<'a>(
    catalog: &'a StateInitializationCatalog,
    module_graph: &ModuleGraph,
    scope_path: &str,
    type_name: &str,
) -> Option<&'a StateStructDefinition> {
    let type_name = type_name.trim();
    let type_name = parse_array_type_parts(type_name)
        .map_or(type_name, |(element_type, _)| element_type.trim());
    if let Some((qualifier, name)) = type_name.rsplit_once('.') {
        if let Some(target) = module_graph.imported_alias_target(scope_path, qualifier) {
            return catalog.structs.get(&(target.to_string(), name.to_string()));
        }
    }
    if let Some(local) = catalog
        .structs
        .get(&(scope_path.to_string(), type_name.to_string()))
    {
        return Some(local);
    }
    let candidates = module_graph
        .dependency_closure(scope_path)
        .into_iter()
        .filter_map(|path| catalog.structs.get(&(path, type_name.to_string())))
        .collect::<Vec<_>>();
    (candidates.len() == 1).then(|| candidates[0])
}

fn insert_scalar_default(
    defaults: &mut BTreeMap<String, crate::backend::state_initialization::TypedScalarDefault>,
    path: String,
    value: crate::backend::state_initialization::TypedScalarDefault,
) -> Result<(), String> {
    if let Some(previous) = defaults.get(&path) {
        if previous != &value {
            return Err(format!("conflicting scalar field defaults for '{path}'"));
        }
    } else {
        defaults.insert(path, value);
    }
    Ok(())
}

fn insert_lane_default(
    defaults: &mut BTreeMap<
        (String, String),
        crate::backend::state_initialization::TypedScalarDefault,
    >,
    path: (String, String),
    value: crate::backend::state_initialization::TypedScalarDefault,
) -> Result<(), String> {
    if let Some(previous) = defaults.get(&path) {
        if previous != &value {
            return Err(format!(
                "conflicting collection lane defaults for '{}.{}'",
                path.0, path.1
            ));
        }
    } else {
        defaults.insert(path, value);
    }
    Ok(())
}

/// Reuse the source declarations as the diagnostic authority. Specialized
/// generic fields can move in expanded source, so their ranges are recovered
/// from the original template declaration by stable source origin.
fn state_default_source_range(
    files: &[SourceFile],
    source_path: &str,
    owner_name: &str,
    field_name: &str,
    is_global_block: bool,
    fallback: &Range<usize>,
) -> Range<usize> {
    let Some(file) = files.iter().find(|file| file.path == source_path) else {
        return fallback.clone();
    };
    let source = if file.original_content.is_empty() {
        &file.content
    } else {
        &file.original_content
    };
    let Ok(layout) = parse_top_level_type_layout(source) else {
        return fallback.clone();
    };
    let initializer = if is_global_block {
        layout
            .global_blocks
            .iter()
            .find(|block| block.name == owner_name)
            .and_then(|block| block.fields.iter().find(|field| field.name == field_name))
    } else {
        layout
            .structs
            .iter()
            .find(|structure| structure.name == owner_name)
            .and_then(|structure| {
                structure
                    .fields
                    .iter()
                    .find(|field| field.name == field_name)
            })
    };
    initializer
        .and_then(|field| field.initializer.as_ref())
        .map(|initializer| initializer.expression_range.clone())
        .unwrap_or_else(|| fallback.clone())
}

fn state_field_error(
    files: &[SourceFile],
    owner: &InitializerOwner,
    field: &ParsedField,
    fallback_range: &Range<usize>,
    detail: String,
) -> crate::backend::state_initialization::StateInitializationError {
    let (source_path, owner_name, is_global_block) = match owner {
        InitializerOwner::Struct { source_origin, .. } => (
            source_origin.path.as_str(),
            source_origin.name.as_str(),
            false,
        ),
        InitializerOwner::GlobalBlock {
            block_name,
            source_path,
        } => (source_path.as_str(), block_name.as_str(), true),
    };
    crate::backend::state_initialization::StateInitializationError {
        path: source_path.to_string(),
        range: state_default_source_range(
            files,
            source_path,
            owner_name,
            &field.name,
            is_global_block,
            fallback_range,
        ),
        symbol: field.name.clone(),
        message: format!("field default for '{owner_name}.{}': {detail}", field.name),
    }
}

fn validate_privileged_graphics_extern_provenance(
    signatures: &[ResolvedExternCallSignature],
) -> Result<(), String> {
    for signature in signatures {
        if crate::frontend::module_graph::is_privileged_graphics_extern(
            &signature.name,
            &signature.symbol,
        ) && !signature.trusted_graphics_source
        {
            return Err(format!(
                "privileged graphics extern '{}' resolved from non-canonical module '{}'",
                signature.symbol, signature.source_path
            ));
        }
    }
    Ok(())
}

pub(crate) fn build_extern_call_signature(
    type_table: &mut TypeTable,
    declaration: ParsedExternFunctionDeclaration,
) -> Result<ExternCallSignature, String> {
    let declared_params = declaration
        .params
        .iter()
        .map(|parameter| {
            crate::frontend::generics::canonical_type_identity_text(&parameter.type_name)
        })
        .collect();
    let declared_return_type =
        crate::frontend::generics::canonical_type_identity_text(&declaration.return_type_name);
    let mut params = Vec::with_capacity(declaration.params.len());
    for param in &declaration.params {
        let type_id = type_table.resolve_or_intern(&param.type_name)?;
        params.push(type_id);
    }
    let return_type = type_table.resolve_or_intern(&declaration.return_type_name)?;
    let symbol_name = match declaration.symbol_name.as_str() {
        // Stasis strings are stable integer IDs. Keep legacy stdlib declarations on the
        // adapter that resolves the ID before entering the native renderer.
        "stasis_gfx_cache_text" => "stasis_jit_gfx_cache_text",
        symbol_name => symbol_name,
    };
    Ok(ExternCallSignature {
        name: declaration.name,
        symbol_candidates: build_extern_symbol_candidates(symbol_name, declaration.explicit_symbol),
        declared_params,
        declared_return_type,
        params,
        return_type,
        source_path: String::new(),
        trusted_graphics_source: false,
        source_start: 0,
        source_end: 0,
    })
}

pub(crate) fn build_extern_symbol_candidates(
    symbol_name: &str,
    explicit_symbol: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    if symbol_name.is_empty() {
        return out;
    }
    out.push(symbol_name.to_string());
    if explicit_symbol {
        return out;
    }
    if !symbol_name.starts_with("stasis_") {
        out.push(format!("stasis_{symbol_name}"));
    }
    if !symbol_name.starts_with("stasis_jit_") {
        out.push(format!("stasis_jit_{symbol_name}"));
    }
    if symbol_name == "time" {
        out.push("stasis_get_time_ms".to_string());
    } else if symbol_name == "time_us" {
        out.push("stasis_get_time_us".to_string());
    }
    out
}

/// Whether `type_id` is a declared enum: a nominal type that owns integer
/// member constants (docs/spec.md section 8).
pub(crate) fn is_enum_type(
    type_id: TypeId,
    type_table: &TypeTable,
    constant_values: &ConstantValueMap,
) -> bool {
    !type_table.is_sealed_sprite_ref(type_id)
        && type_table
            .type_info(type_id)
            .is_some_and(|info| info.category == TypeCategory::Named)
        && constant_values.values().any(|constant| {
            matches!(constant, ConstantValue::I32 { type_id: owner, .. } if *owner == type_id)
        })
}

/// The member values of enum `type_id` as sorted inclusive ranges, so a
/// membership test costs one comparison per run of consecutive values.
pub(crate) fn enum_member_ranges(
    type_id: TypeId,
    constant_values: &ConstantValueMap,
) -> Vec<(i32, i32)> {
    let values: BTreeSet<i32> = constant_values
        .values()
        .filter_map(|constant| match constant {
            ConstantValue::I32 {
                value,
                type_id: owner,
            } if *owner == type_id => Some(*value),
            _ => None,
        })
        .collect();
    let mut ranges: Vec<(i32, i32)> = Vec::new();
    for value in values {
        match ranges.last_mut() {
            Some((_, last)) if last.checked_add(1) == Some(value) => *last = value,
            _ => ranges.push((value, value)),
        }
    }
    ranges
}

pub(crate) fn is_i32_abi_compatible_type(type_id: TypeId, type_table: &TypeTable) -> bool {
    if type_table.is_typed_collection_type(type_id) {
        return false;
    }
    type_table.is_i32_abi_compatible(type_id)
}

pub(crate) fn is_collection_handle_type(type_id: TypeId, type_table: &TypeTable) -> bool {
    let Some(type_info) = type_table.type_info(type_id) else {
        return false;
    };
    matches!(
        type_info.category,
        TypeCategory::ArrayFixed
            | TypeCategory::ArrayView
            | TypeCategory::AsciiFixed
            | TypeCategory::AsciiView
            | TypeCategory::Utf8Fixed
            | TypeCategory::Utf8View
    )
}

pub(crate) fn validate_owned_local_fixed_array_contract(
    hir: &FunctionHIR,
    type_table: &TypeTable,
) -> Result<(), String> {
    fn declaration_modes(
        statements: &[SimpleStmt],
        type_table: &TypeTable,
        modes: &mut BTreeMap<String, (TypeId, bool)>,
    ) -> Result<(), String> {
        for statement in statements {
            match statement {
                SimpleStmt::Let {
                    name,
                    type_id: Some(type_id),
                    expression,
                } if type_table.type_info(*type_id).map(|info| info.category)
                    == Some(TypeCategory::ArrayFixed) =>
                {
                    let owned =
                        matches!(expression, SimpleExpr::DefaultValue(value) if value == type_id);
                    if owned {
                        let element_type = type_table
                            .indexed_element_type_id(*type_id)
                            .ok_or_else(|| {
                                format!(
                                    "owned local fixed array '{name}' has no scalar element type"
                                )
                            })?;
                        if !matches!(
                            element_type,
                            TYPE_ID_I32
                                | TYPE_ID_BOOL
                                | TYPE_ID_U8
                                | TYPE_ID_U16
                                | TYPE_ID_U32
                                | TYPE_ID_F32
                                | TYPE_ID_F64
                        ) {
                            let element_name = type_table.type_info(element_type).map_or_else(
                                || format!("type#{element_type}"),
                                |info| info.name.clone(),
                            );
                            return Err(format!(
                                "owned local fixed array '{name}' requires a primitive scalar element type, found '{element_name}'"
                            ));
                        }
                    }
                    if let Some((_, existing_owned)) = modes.get(name).copied() {
                        if existing_owned != owned {
                            return Err(format!(
                                "local '{name}' cannot mix owned fixed-array and borrowed declarations"
                            ));
                        }
                    } else {
                        modes.insert(name.clone(), (*type_id, owned));
                    }
                }
                SimpleStmt::If {
                    then_statements,
                    else_statements,
                    ..
                } => {
                    declaration_modes(then_statements, type_table, modes)?;
                    if let Some(else_statements) = else_statements {
                        declaration_modes(else_statements, type_table, modes)?;
                    }
                }
                SimpleStmt::For {
                    init,
                    step,
                    body_statements,
                    ..
                } => {
                    declaration_modes(std::slice::from_ref(init.as_ref()), type_table, modes)?;
                    declaration_modes(body_statements, type_table, modes)?;
                    declaration_modes(std::slice::from_ref(step.as_ref()), type_table, modes)?;
                }
                SimpleStmt::Foreach {
                    body_statements, ..
                } => declaration_modes(body_statements, type_table, modes)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn validate_expr(
        expression: &SimpleExpr,
        owned: &std::collections::BTreeSet<String>,
    ) -> Result<(), String> {
        match expression {
            SimpleExpr::Identifier(name) if owned.contains(name) => Err(format!(
                "owned local fixed array '{name}' is non-escaping; index or iterate it directly instead of using it as a value"
            )),
            SimpleExpr::IndexedPath {
                index,
                nested_index,
                ..
            } => {
                validate_expr(index, owned)?;
                if let Some(nested_index) = nested_index {
                    validate_expr(nested_index, owned)?;
                }
                Ok(())
            }
            SimpleExpr::Call { args, .. } => {
                for argument in args {
                    validate_expr(argument, owned)?;
                }
                Ok(())
            }
            SimpleExpr::Unary { operand, .. } => validate_expr(operand, owned),
            SimpleExpr::Binary { lhs, rhs, .. } => {
                validate_expr(lhs, owned)?;
                validate_expr(rhs, owned)
            }
            SimpleExpr::Condition(condition) => validate_condition(condition, owned),
            SimpleExpr::DefaultValue(_)
            | SimpleExpr::Int(_)
            | SimpleExpr::Float(_)
            | SimpleExpr::Bool(_)
            | SimpleExpr::StringLiteral(_)
            | SimpleExpr::Identifier(_)
            | SimpleExpr::ResolvedConstant { .. } => Ok(()),
        }
    }

    fn validate_condition(
        condition: &SimpleCondition,
        owned: &std::collections::BTreeSet<String>,
    ) -> Result<(), String> {
        match condition {
            SimpleCondition::Comparison { lhs, rhs, .. } => {
                validate_expr(lhs, owned)?;
                validate_expr(rhs, owned)
            }
            SimpleCondition::Expr(expression) => validate_expr(expression, owned),
            SimpleCondition::And(lhs, rhs) | SimpleCondition::Or(lhs, rhs) => {
                validate_condition(lhs, owned)?;
                validate_condition(rhs, owned)
            }
            SimpleCondition::Not(inner) => validate_condition(inner, owned),
        }
    }

    fn validate_statements(
        statements: &[SimpleStmt],
        type_table: &TypeTable,
        owned: &mut std::collections::BTreeSet<String>,
    ) -> Result<(), String> {
        for statement in statements {
            match statement {
                SimpleStmt::Let {
                    name,
                    type_id,
                    expression,
                } => {
                    validate_expr(expression, owned)?;
                    if type_id.is_some_and(|type_id| {
                        type_table.type_info(type_id).map(|info| info.category)
                            == Some(TypeCategory::ArrayFixed)
                            && matches!(expression, SimpleExpr::DefaultValue(value) if *value == type_id)
                    }) {
                        owned.insert(name.clone());
                    }
                }
                SimpleStmt::Assign {
                    target, expression, ..
                } => {
                    if let crate::ir::hir::AssignTarget::Local(name) = target {
                        if owned.contains(name) {
                            return Err(format!(
                                "owned local fixed array '{name}' is non-escaping and cannot be rebound"
                            ));
                        }
                    }
                    validate_expr(expression, owned)?;
                    if let crate::ir::hir::AssignTarget::IndexedPath {
                        index,
                        nested_index,
                        ..
                    } = target
                    {
                        validate_expr(index, owned)?;
                        if let Some(nested_index) = nested_index {
                            validate_expr(nested_index, owned)?;
                        }
                    }
                }
                SimpleStmt::Convert { target, source, .. } => {
                    validate_expr(source, owned)?;
                    if let crate::ir::hir::AssignTarget::IndexedPath {
                        index,
                        nested_index,
                        ..
                    } = target
                    {
                        validate_expr(index, owned)?;
                        if let Some(nested_index) = nested_index {
                            validate_expr(nested_index, owned)?;
                        }
                    }
                }
                SimpleStmt::If {
                    condition,
                    then_statements,
                    else_statements,
                } => {
                    validate_condition(condition, owned)?;
                    validate_statements(then_statements, type_table, &mut owned.clone())?;
                    if let Some(else_statements) = else_statements {
                        validate_statements(else_statements, type_table, &mut owned.clone())?;
                    }
                }
                SimpleStmt::For {
                    init,
                    condition,
                    step,
                    body_statements,
                } => {
                    let mut loop_owned = owned.clone();
                    validate_statements(
                        std::slice::from_ref(init.as_ref()),
                        type_table,
                        &mut loop_owned,
                    )?;
                    validate_condition(condition, &loop_owned)?;
                    validate_statements(body_statements, type_table, &mut loop_owned.clone())?;
                    validate_statements(
                        std::slice::from_ref(step.as_ref()),
                        type_table,
                        &mut loop_owned,
                    )?;
                }
                SimpleStmt::Foreach {
                    body_statements, ..
                } => validate_statements(body_statements, type_table, &mut owned.clone())?,
                SimpleStmt::Expr(expression) | SimpleStmt::Return(expression) => {
                    validate_expr(expression, owned)?;
                }
                SimpleStmt::Noop | SimpleStmt::Continue | SimpleStmt::ReturnVoid => {}
            }
        }
        Ok(())
    }

    declaration_modes(&hir.statements, type_table, &mut BTreeMap::new())?;
    validate_statements(
        &hir.statements,
        type_table,
        &mut std::collections::BTreeSet::new(),
    )
}

pub(crate) fn is_i32_scalar_lane_type(type_id: TypeId, type_table: &TypeTable) -> bool {
    type_id != TYPE_ID_BOOL && is_i32_abi_compatible_type(type_id, type_table)
}

pub(crate) fn is_i32_numeric_type(type_id: TypeId, type_table: &TypeTable) -> bool {
    if type_table.is_typed_collection_type(type_id) {
        return false;
    }
    if type_table.is_sealed_sprite_ref(type_id) {
        return false;
    }
    if type_id == TYPE_ID_I64 {
        return false;
    }
    if type_table.is_integer(type_id) {
        return true;
    }
    let Some(type_info) = type_table.type_info(type_id) else {
        return false;
    };
    matches!(type_info.category, TypeCategory::Named)
}
pub(crate) fn compile_analysis_requires_reemit(
    previous: &CompileAnalysisCache,
    next: &CompileAnalysisCache,
) -> bool {
    !resolved_extern_signatures_have_same_semantics(
        &previous.resolved_extern_signatures,
        &next.resolved_extern_signatures,
    ) || previous.extern_symbol_addresses != next.extern_symbol_addresses
        || previous.constant_values != next.constant_values
        || previous.global_path_types != next.global_path_types
        || previous.collection_infos != next.collection_infos
        || previous.typed_collection_descriptors != next.typed_collection_descriptors
        || previous.named_struct_field_types != next.named_struct_field_types
}

fn resolved_extern_signatures_have_same_semantics(
    previous: &[ResolvedExternCallSignature],
    next: &[ResolvedExternCallSignature],
) -> bool {
    previous.len() == next.len()
        && previous.iter().zip(next).all(|(previous, next)| {
            previous.identity == next.identity
                && previous.name == next.name
                && previous.symbol == next.symbol
                && previous.source_path == next.source_path
                && previous.trusted_graphics_source == next.trusted_graphics_source
                && previous.params == next.params
                && previous.return_type == next.return_type
        })
}

pub(crate) fn select_emit_function_ids(
    functions: &[FunctionMeta],
    reachable: &std::collections::BTreeSet<FunctionId>,
    compiled_body_hashes: &HashMap<FunctionId, u64>,
    force_reemit_reachable: bool,
) -> Vec<FunctionId> {
    functions
        .iter()
        .filter(|function| reachable.contains(&function.id))
        .filter(|function| {
            if force_reemit_reachable {
                return true;
            }
            let compiled_body_hash = compiled_body_hashes.get(&function.id).copied();
            let artifact_matches_body_hash = compiled_body_hash == Some(function.body_hash);
            function.dirty || !artifact_matches_body_hash
        })
        .map(|function| function.id)
        .collect()
}

pub(crate) fn compute_files_fingerprint(files: &[SourceFile]) -> u64 {
    let mut entries: Vec<(&str, u64)> = files
        .iter()
        .map(|file| (file.path.as_str(), file.hash))
        .collect();
    entries.sort_by(|left, right| left.0.cmp(right.0));

    let mut hash: u64 = 1469598103934665603;
    for (path, file_hash) in entries {
        for byte in path.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(1099511628211);
        }
        for byte in file_hash.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(1099511628211);
        }
    }
    hash
}

pub(crate) fn collect_global_path_types(
    files: &[SourceFile],
    type_table: &mut TypeTable,
    constant_values: &ConstantValueMap,
) -> Result<GlobalPathTypeMap, String> {
    let (module_graph, constant_index) = compile_time_context_for_files(files)?;
    collect_global_path_types_with_index(
        files,
        type_table,
        constant_values,
        &module_graph,
        &constant_index,
    )
}

pub(crate) fn collect_global_path_types_with_index(
    files: &[SourceFile],
    type_table: &mut TypeTable,
    constant_values: &ConstantValueMap,
    module_graph: &ModuleGraph,
    constant_index: &CompileTimeDeclarationIndex,
) -> Result<GlobalPathTypeMap, String> {
    let layouts =
        normalized_source_type_layouts(files, module_graph, constant_index, constant_values)?;
    collect_global_path_types_internal(&layouts, type_table, constant_values)
}

pub(crate) fn collect_global_path_types_internal(
    layouts: &SourceTypeLayouts,
    type_table: &mut TypeTable,
    constant_values: &ConstantValueMap,
) -> Result<GlobalPathTypeMap, String> {
    let mut struct_fields_by_name: BTreeMap<String, Vec<ParsedField>> = BTreeMap::new();
    let mut typed_globals: BTreeMap<String, String> = BTreeMap::new();
    let mut global_blocks: BTreeMap<String, Vec<ParsedField>> = BTreeMap::new();

    for parsed in layouts.values() {
        for parsed_struct in &parsed.structs {
            let fields = parsed_struct.fields.clone();
            if let Some(existing) = struct_fields_by_name.get(&parsed_struct.name) {
                if existing != &fields {
                    return Err(format!(
                        "conflicting struct definition for '{}'",
                        parsed_struct.name
                    ));
                }
            } else {
                struct_fields_by_name.insert(parsed_struct.name.clone(), fields);
            }
        }
        for global in &parsed.globals {
            if global_blocks.contains_key(&global.name) {
                return Err(format!(
                    "conflicting global declarations for '{}'",
                    global.name
                ));
            }
            if let Some(existing) = typed_globals.get(&global.name) {
                if existing != &global.type_name {
                    return Err(format!(
                        "conflicting global type for '{}': '{}' vs '{}'",
                        global.name, existing, global.type_name
                    ));
                }
            } else {
                typed_globals.insert(global.name.clone(), global.type_name.clone());
            }
        }
        for global_block in &parsed.global_blocks {
            if typed_globals.contains_key(&global_block.name) {
                return Err(format!(
                    "conflicting global declarations for '{}'",
                    global_block.name
                ));
            }
            if let Some(existing) = global_blocks.get(&global_block.name) {
                if existing != &global_block.fields {
                    return Err(format!(
                        "conflicting global block definition for '{}'",
                        global_block.name
                    ));
                }
            } else {
                global_blocks.insert(global_block.name.clone(), global_block.fields.clone());
            }
        }
    }

    let mut out = GlobalPathTypeMap::new();
    for (global_name, type_name) in typed_globals {
        expand_global_type_paths(
            &global_name,
            &type_name,
            &struct_fields_by_name,
            type_table,
            constant_values,
            &mut out,
            &mut Vec::new(),
        )?;
    }
    for (global_name, fields) in global_blocks {
        for field in fields {
            let path = format!("{global_name}.{}", field.name);
            expand_global_type_paths(
                &path,
                &field.type_name,
                &struct_fields_by_name,
                type_table,
                constant_values,
                &mut out,
                &mut Vec::new(),
            )?;
        }
    }
    Ok(out)
}

pub(crate) fn expand_global_type_paths(
    path: &str,
    type_name: &str,
    struct_fields_by_name: &BTreeMap<String, Vec<ParsedField>>,
    type_table: &mut TypeTable,
    constant_values: &ConstantValueMap,
    out: &mut GlobalPathTypeMap,
    visiting_structs: &mut Vec<String>,
) -> Result<(), String> {
    let trimmed = type_name.trim();
    let Some(fields) = struct_fields_by_name.get(trimmed) else {
        let resolved = resolve_global_path_type_id(trimmed, type_table, constant_values)?;
        out.insert(path.to_string(), resolved);
        if let Some(type_info) = type_table.type_info(resolved) {
            match type_info.category {
                TypeCategory::ArrayFixed | TypeCategory::ArrayView => {
                    out.insert(format!("{path}.length"), TYPE_ID_I32);
                    out.insert(format!("{path}.max_length"), TYPE_ID_I32);
                }
                TypeCategory::AsciiFixed | TypeCategory::AsciiView => {
                    out.insert(format!("{path}.length"), TYPE_ID_I32);
                    out.insert(format!("{path}.byte_length"), TYPE_ID_I32);
                    out.insert(format!("{path}.max_length"), TYPE_ID_I32);
                }
                TypeCategory::Utf8Fixed | TypeCategory::Utf8View => {
                    out.insert(format!("{path}.length"), TYPE_ID_I32);
                    out.insert(format!("{path}.byte_length"), TYPE_ID_I32);
                    out.insert(format!("{path}.char_length"), TYPE_ID_I32);
                    out.insert(format!("{path}.max_length"), TYPE_ID_I32);
                }
                _ => {}
            }
        }
        return Ok(());
    };
    if visiting_structs.iter().any(|existing| existing == trimmed) {
        return Err(format!(
            "recursive struct path expansion is unsupported for '{}'",
            trimmed
        ));
    }
    let struct_type_id = type_table.resolve_or_intern(trimmed)?;
    out.insert(path.to_string(), struct_type_id);
    visiting_structs.push(trimmed.to_string());
    for field in fields {
        let child_path = format!("{path}.{}", field.name);
        expand_global_type_paths(
            &child_path,
            &field.type_name,
            struct_fields_by_name,
            type_table,
            constant_values,
            out,
            visiting_structs,
        )?;
    }
    visiting_structs.pop();
    Ok(())
}

pub(crate) fn resolve_global_path_type_id(
    type_name: &str,
    type_table: &mut TypeTable,
    constant_values: &ConstantValueMap,
) -> Result<TypeId, String> {
    let trimmed = type_name.trim();
    if let Some((element_type, extent_text)) = parse_array_type_parts(trimmed) {
        if extent_text.is_empty() || extent_text.bytes().all(|byte| byte.is_ascii_digit()) {
            return type_table.resolve_or_intern(trimmed);
        }
        let resolved_extent =
            resolve_fixed_array_extent(extent_text, constant_values).ok_or_else(|| {
                format!(
                    "unsupported array extent '{}' in type '{}'",
                    extent_text, type_name
                )
            })?;
        if resolved_extent < 0 {
            return Err(format!(
                "negative array extent {} in type '{}'",
                resolved_extent, type_name
            ));
        }
        let canonical = format!("{}[{}]", element_type.trim(), resolved_extent);
        return type_table.resolve_or_intern(&canonical);
    }
    type_table.resolve_or_intern(trimmed)
}

fn resolve_global_path_type_id_with_index(
    type_name: &str,
    scope_path: &str,
    type_table: &mut TypeTable,
    constant_values: &ConstantValueMap,
    module_graph: &ModuleGraph,
    constant_index: &CompileTimeDeclarationIndex,
) -> Result<TypeId, String> {
    let canonical = canonicalize_source_array_extent(
        type_name,
        scope_path,
        module_graph,
        constant_index,
        constant_values,
    )?;
    resolve_global_path_type_id(&canonical, type_table, constant_values)
}

fn canonicalize_source_array_extent(
    type_name: &str,
    scope_path: &str,
    module_graph: &ModuleGraph,
    constant_index: &CompileTimeDeclarationIndex,
    constant_values: &ConstantValueMap,
) -> Result<String, String> {
    let Some((element_type, extent_text)) = parse_array_type_parts(type_name) else {
        return Ok(type_name.to_string());
    };
    let element_type = canonicalize_source_array_extent(
        element_type,
        scope_path,
        module_graph,
        constant_index,
        constant_values,
    )?;
    if extent_text.is_empty() {
        return Ok(format!("{element_type}[]"));
    }
    if extent_text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(format!("{element_type}[{extent_text}]"));
    }
    let extent = if extent_text.starts_with("__stasis_const_") {
        resolve_fixed_array_extent(extent_text, constant_values).ok_or_else(|| {
            format!("unsupported generated array extent '{extent_text}' in type '{type_name}'")
        })?
    } else {
        constant_index
            .evaluate_generic_i32(module_graph, scope_path, extent_text, &BTreeMap::new())
            .map_err(|error| {
                format!("unsupported array extent '{extent_text}' in type '{type_name}': {error}")
            })?
    };
    if extent < 0 {
        return Err(format!(
            "negative array extent {extent} in type '{type_name}'"
        ));
    }
    Ok(format!("{element_type}[{extent}]"))
}

pub(crate) fn is_primitive_scalar_type_id(type_id: TypeId) -> bool {
    matches!(
        type_id,
        TYPE_ID_I32
            | TYPE_ID_F32
            | TYPE_ID_F64
            | TYPE_ID_BOOL
            | TYPE_ID_U8
            | TYPE_ID_U16
            | TYPE_ID_U32
    )
}

pub(crate) fn resolve_primitive_scalar_type_id(
    type_name: &str,
    type_table: &TypeTable,
) -> Option<TypeId> {
    let type_id = type_table.resolve(type_name.trim())?;
    if is_primitive_scalar_type_id(type_id) {
        Some(type_id)
    } else {
        None
    }
}

pub(crate) fn collect_top_level_constant_values(
    files: &[SourceFile],
    type_table: &mut TypeTable,
) -> Result<ConstantValueMap, String> {
    let mut out = ConstantValueMap::new();
    for file in files {
        let parsed = parse_top_level_type_layout(&file.content).map_err(|error| {
            format!(
                "failed parsing top-level constants in {}: {error}",
                file.path
            )
        })?;
        for group in &parsed.const_groups {
            for member in &group.members {
                type_table
                    .resolve_or_intern(&member.type_name)
                    .map_err(|message| {
                        format!(
                            "invalid type '{}' for constant group member '{}.{}': {message}",
                            member.type_name, group.name, member.name
                        )
                    })?;
            }
        }
        for parsed_enum in parsed.enums {
            let enum_type_id = type_table.resolve_or_intern(&parsed_enum.name)?;
            type_table.mark_enum(enum_type_id);
            let mut next_value: i32 = 0;
            for variant in parsed_enum.variants {
                let value = if let Some(explicit) = variant.value {
                    explicit
                } else {
                    next_value
                };
                let path = format!("{}.{}", parsed_enum.name, variant.name);
                let value = ConstantValue::I32 {
                    value,
                    type_id: enum_type_id,
                };
                if let Some(existing) = out.get(&path) {
                    if existing != &value {
                        return Err(format!("conflicting enum variant constant for '{}'", path));
                    }
                } else {
                    out.insert(path, value);
                }
                next_value = next_value.checked_add(1).ok_or_else(|| {
                    format!(
                        "enum '{}' value overflow while assigning discriminants",
                        parsed_enum.name
                    )
                })?;
            }
        }
        for constant in parsed.constants {
            let value = if constant.type_name.trim() == ASSET_PATHS_TYPE_NAME {
                // Listings are resolved by `Compiler` before analysis. Callers
                // that only need state layout build files without them, and an
                // AssetPaths constant contributes nothing to layout.
                let Some(paths) = file.asset_folders.get(&constant.name) else {
                    continue;
                };
                ConstantValue::AssetPaths {
                    paths: paths.clone(),
                    type_id: type_table.resolve_or_intern(ASSET_PATHS_TYPE_NAME)?,
                }
            } else {
                let Some(value) = parse_top_level_constant_literal(
                    &constant.name,
                    &constant.type_name,
                    &constant.value_text,
                    type_table,
                )?
                else {
                    continue;
                };
                value
            };
            if let Some(existing) = out.get(&constant.name) {
                if existing != &value {
                    return Err(format!(
                        "conflicting constant definition for '{}'",
                        constant.name
                    ));
                }
            } else {
                out.insert(constant.name, value);
            }
        }
    }
    Ok(out)
}

pub(crate) fn parse_top_level_constant_literal(
    name: &str,
    type_name: &str,
    value_text: &str,
    type_table: &mut TypeTable,
) -> Result<Option<ConstantValue>, String> {
    let initializer = value_text.trim();
    if initializer.is_empty() {
        return Err(format!("constant '{}' initializer cannot be empty", name));
    }
    let type_name = type_name.trim();
    let type_id = type_table.resolve_or_intern(type_name).map_err(|error| {
        format!(
            "invalid type '{}' for constant '{}': {error}",
            type_name, name
        )
    })?;
    if type_id == TYPE_ID_I64 {
        return Err(format!(
            "constant '{name}' has type i64: {I64_STORAGE_NOTE}"
        ));
    }
    if type_table.is_integer(type_id) {
        let value = parse_integer_initializer(name, initializer, type_id, type_table)?;
        return Ok(Some(ConstantValue::I32 { value, type_id }));
    }
    if type_id == TYPE_ID_F32 {
        let value = initializer
            .parse::<f32>()
            .map_err(|error| format!("invalid f32 initializer for constant '{}': {error}", name))?;
        return Ok(Some(ConstantValue::F32(value)));
    }
    if type_id == TYPE_ID_F64 {
        let value = initializer
            .parse::<f64>()
            .map_err(|error| format!("invalid f64 initializer for constant '{}': {error}", name))?;
        return Ok(Some(ConstantValue::F64(value)));
    }
    if type_id == TYPE_ID_BOOL {
        return match initializer {
            "true" => Ok(Some(ConstantValue::Bool(true))),
            "false" => Ok(Some(ConstantValue::Bool(false))),
            other => Err(format!(
                "invalid bool initializer '{}' for constant '{}'",
                other, name
            )),
        };
    }
    let Some(type_info) = type_table.type_info(type_id) else {
        return Ok(None);
    };
    if matches!(
        type_info.category,
        TypeCategory::AsciiView | TypeCategory::Utf8View
    ) {
        let value = parse_constant_string_initializer(name, initializer)?;
        return Ok(Some(ConstantValue::String { value, type_id }));
    }
    Ok(None)
}

fn parse_integer_initializer(
    name: &str,
    initializer: &str,
    type_id: TypeId,
    type_table: &TypeTable,
) -> Result<i32, String> {
    let Some(bits) = type_table.unsigned_integer_bits(type_id) else {
        return initializer
            .parse::<i32>()
            .map_err(|error| format!("invalid i32 initializer for constant '{}': {error}", name));
    };
    let value = initializer.parse::<u64>().map_err(|error| {
        format!(
            "invalid u{bits} initializer for constant '{}': {error}",
            name
        )
    })?;
    let maximum = if bits == 32 {
        u64::from(u32::MAX)
    } else {
        (1u64 << bits) - 1
    };
    if value > maximum {
        return Err(format!(
            "u{bits} initializer for constant '{}' is outside 0..={maximum}: {value}",
            name
        ));
    }
    Ok(value as u32 as i32)
}

pub(crate) fn parse_constant_string_initializer(
    name: &str,
    initializer: &str,
) -> Result<String, String> {
    let tokens = tokenize_simple_expression(initializer).map_err(|error| {
        format!(
            "invalid string initializer for constant '{}': {error}",
            name
        )
    })?;
    if tokens.len() != 1 {
        return Err(format!(
            "constant '{}' string initializer must be a single literal",
            name
        ));
    }
    match &tokens[0] {
        ExprToken::StringLiteral(value) => Ok(value.clone()),
        _ => Err(format!(
            "constant '{}' string initializer must be a string literal",
            name
        )),
    }
}

/// Inventory compiler-owned typed collection declarations at persistent state
/// paths.  This phase-0 seam intentionally does not alter the existing
/// ordinary global-path or foreach maps; later lowering can consume the same
/// descriptor without teaching each backend to reparse type applications.
pub(crate) fn collect_typed_collection_descriptors(
    files: &[SourceFile],
    type_table: &mut TypeTable,
) -> Result<TypedCollectionInfoMap, String> {
    let mut struct_fields_by_name: BTreeMap<String, Vec<ParsedField>> = BTreeMap::new();
    let mut struct_source_by_name: BTreeMap<String, String> = BTreeMap::new();
    let mut roots: Vec<(String, String, String)> = Vec::new();

    for file in files {
        let parsed = parse_top_level_type_layout(&file.content).map_err(|error| {
            format!(
                "failed parsing top-level type layout in {}: {error}",
                file.path
            )
        })?;
        for parsed_struct in parsed.structs {
            if let Some(existing) = struct_fields_by_name.get(&parsed_struct.name) {
                if existing != &parsed_struct.fields {
                    return Err(format!(
                        "conflicting struct definition for '{}' (source {})",
                        parsed_struct.name, file.path
                    ));
                }
            } else {
                struct_source_by_name.insert(parsed_struct.name.clone(), file.path.clone());
                struct_fields_by_name.insert(parsed_struct.name, parsed_struct.fields);
            }
        }
        for global in parsed.globals {
            roots.push((global.name, global.type_name, file.path.clone()));
        }
        for global_block in parsed.global_blocks {
            for field in global_block.fields {
                roots.push((
                    format!("{}.{}", global_block.name, field.name),
                    field.type_name,
                    file.path.clone(),
                ));
            }
        }
    }

    let mut out = TypedCollectionInfoMap::new();
    for (path, type_name, source_path) in roots {
        collect_typed_collection_descriptors_from_type(
            &path,
            &type_name,
            &source_path,
            &struct_fields_by_name,
            &struct_source_by_name,
            type_table,
            &mut out,
            &mut Vec::new(),
        )?;
    }
    Ok(out)
}

fn collect_typed_collection_descriptors_from_type(
    path: &str,
    type_name: &str,
    source_path: &str,
    struct_fields_by_name: &BTreeMap<String, Vec<ParsedField>>,
    struct_source_by_name: &BTreeMap<String, String>,
    type_table: &mut TypeTable,
    out: &mut TypedCollectionInfoMap,
    visiting_structs: &mut Vec<String>,
) -> Result<(), String> {
    let descriptor = type_table
        .parse_typed_collection_descriptor(type_name)
        .map_err(|error| {
            format!("invalid typed collection state path '{path}': {error} (source {source_path})")
        })?;
    if let Some(descriptor) = descriptor {
        insert_typed_collection_descriptor(out, path, descriptor)?;
        return Ok(());
    }

    let type_name = type_name.trim();
    let Some(fields) = struct_fields_by_name.get(type_name) else {
        return Ok(());
    };
    if visiting_structs.iter().any(|name| name == type_name) {
        return Err(format!(
            "recursive typed collection state path '{path}' is unsupported (source {source_path})"
        ));
    }
    visiting_structs.push(type_name.to_string());
    let result = (|| {
        for field in fields {
            let child_path = format!("{path}.{}", field.name);
            let child_source = struct_source_by_name
                .get(type_name)
                .map(String::as_str)
                .unwrap_or(source_path);
            collect_typed_collection_descriptors_from_type(
                &child_path,
                &field.type_name,
                child_source,
                struct_fields_by_name,
                struct_source_by_name,
                type_table,
                out,
                visiting_structs,
            )?;
        }
        Ok(())
    })();
    visiting_structs.pop();
    result
}

fn insert_typed_collection_descriptor(
    out: &mut TypedCollectionInfoMap,
    path: &str,
    descriptor: TypedCollectionDescriptor,
) -> Result<(), String> {
    if let Some(existing) = out.get(path) {
        if existing != &descriptor {
            return Err(format!(
                "conflicting typed collection descriptor for '{path}'"
            ));
        }
    } else {
        out.insert(path.to_string(), descriptor);
    }
    Ok(())
}

pub(crate) fn collect_foreach_collection_infos(
    files: &[SourceFile],
    type_table: &mut TypeTable,
    constant_values: &ConstantValueMap,
) -> Result<CollectionInfoMap, String> {
    let (module_graph, constant_index) = compile_time_context_for_files(files)?;
    let layouts =
        normalized_source_type_layouts(files, &module_graph, &constant_index, constant_values)?;
    collect_foreach_collection_infos_from_layouts(&layouts, type_table, constant_values)
}

pub(crate) fn collect_foreach_collection_infos_from_layouts(
    layouts: &SourceTypeLayouts,
    type_table: &mut TypeTable,
    constant_values: &ConstantValueMap,
) -> Result<CollectionInfoMap, String> {
    let mut struct_fields_by_name: BTreeMap<String, Vec<ParsedField>> = BTreeMap::new();
    let mut typed_globals: BTreeMap<String, String> = BTreeMap::new();
    let mut global_blocks: BTreeMap<String, Vec<ParsedField>> = BTreeMap::new();

    for parsed in layouts.values() {
        for parsed_struct in &parsed.structs {
            if let Some(existing) = struct_fields_by_name.get(&parsed_struct.name) {
                if existing != &parsed_struct.fields {
                    return Err(format!(
                        "conflicting struct definition for '{}'",
                        parsed_struct.name
                    ));
                }
            } else {
                struct_fields_by_name
                    .insert(parsed_struct.name.clone(), parsed_struct.fields.clone());
            }
        }
        for global in &parsed.globals {
            if global_blocks.contains_key(&global.name) {
                return Err(format!(
                    "conflicting global declarations for '{}'",
                    global.name
                ));
            }
            if let Some(existing) = typed_globals.get(&global.name) {
                if existing != &global.type_name {
                    return Err(format!(
                        "conflicting global type for '{}': '{}' vs '{}'",
                        global.name, existing, global.type_name
                    ));
                }
            } else {
                typed_globals.insert(global.name.clone(), global.type_name.clone());
            }
        }
        for global_block in &parsed.global_blocks {
            if typed_globals.contains_key(&global_block.name) {
                return Err(format!(
                    "conflicting global declarations for '{}'",
                    global_block.name
                ));
            }
            if let Some(existing) = global_blocks.get(&global_block.name) {
                if existing != &global_block.fields {
                    return Err(format!(
                        "conflicting global block definition for '{}'",
                        global_block.name
                    ));
                }
            } else {
                global_blocks.insert(global_block.name.clone(), global_block.fields.clone());
            }
        }
    }

    let mut out = CollectionInfoMap::new();
    for (global_name, type_name) in typed_globals {
        collect_foreach_collections_from_type(
            &global_name,
            &type_name,
            &struct_fields_by_name,
            type_table,
            constant_values,
            &mut out,
            &mut Vec::new(),
        )?;
    }
    for (global_name, fields) in global_blocks {
        for field in fields {
            let path = format!("{global_name}.{}", field.name);
            collect_foreach_collections_from_type(
                &path,
                &field.type_name,
                &struct_fields_by_name,
                type_table,
                constant_values,
                &mut out,
                &mut Vec::new(),
            )?;
        }
    }
    Ok(out)
}

/// Every struct definition by name, rejecting conflicting redefinitions.
pub(crate) fn struct_definitions(
    layouts: &SourceTypeLayouts,
) -> Result<BTreeMap<String, Vec<ParsedField>>, String> {
    let mut struct_fields_by_name: BTreeMap<String, Vec<ParsedField>> = BTreeMap::new();
    for parsed in layouts.values() {
        for parsed_struct in &parsed.structs {
            if let Some(existing) = struct_fields_by_name.get(&parsed_struct.name) {
                if existing != &parsed_struct.fields {
                    return Err(format!(
                        "conflicting struct definition for '{}'",
                        parsed_struct.name
                    ));
                }
            } else {
                struct_fields_by_name
                    .insert(parsed_struct.name.clone(), parsed_struct.fields.clone());
            }
        }
    }
    Ok(struct_fields_by_name)
}

pub(crate) fn collect_named_struct_field_types_from_layouts(
    layouts: &SourceTypeLayouts,
    type_table: &mut TypeTable,
    constant_values: &ConstantValueMap,
) -> Result<NamedStructFieldTypeMap, String> {
    let struct_fields_by_name = struct_definitions(layouts)?;

    let mut out = NamedStructFieldTypeMap::new();
    for struct_name in struct_fields_by_name.keys() {
        let struct_type_id = type_table.resolve_or_intern(struct_name)?;
        let mut field_types = BTreeMap::new();
        collect_struct_primitive_leaf_fields(
            "",
            struct_name,
            &struct_fields_by_name,
            type_table,
            constant_values,
            &mut field_types,
            &mut Vec::new(),
        )?;
        out.insert(struct_type_id, field_types);
    }
    Ok(out)
}

pub(crate) fn collect_foreach_collections_from_type(
    path: &str,
    type_name: &str,
    struct_fields_by_name: &BTreeMap<String, Vec<ParsedField>>,
    type_table: &mut TypeTable,
    constant_values: &ConstantValueMap,
    out: &mut CollectionInfoMap,
    visiting_structs: &mut Vec<String>,
) -> Result<(), String> {
    let trimmed = type_name.trim();
    if let Some((element_type_name, extent_text)) = parse_array_type_parts(trimmed) {
        if extent_text.is_empty() {
            return Ok(());
        }
        let len = resolve_fixed_array_extent(extent_text, constant_values).ok_or_else(|| {
            format!(
                "foreach collection '{}' has unsupported array extent '{}'",
                path, extent_text
            )
        })?;
        if len < 0 {
            return Err(format!(
                "foreach collection '{}' has negative array extent {}",
                path, len
            ));
        }
        let collection = build_collection_info_for_element_type(
            element_type_name,
            struct_fields_by_name,
            type_table,
            constant_values,
            visiting_structs,
        )?;
        let info = ForeachCollectionInfo {
            len,
            element_type: collection.element_type,
            field_types: collection.field_types,
            element_shape: collection.element_shape,
            fully_migratable: collection.fully_migratable,
        };
        if let Some(existing) = out.get(path) {
            if existing != &info {
                return Err(format!(
                    "conflicting foreach collection info for '{}'",
                    path
                ));
            }
        } else {
            out.insert(path.to_string(), info);
        }
        return Ok(());
    }
    if resolve_primitive_scalar_type_id(trimmed, type_table).is_some() {
        return Ok(());
    }
    let Some(fields) = struct_fields_by_name.get(trimmed) else {
        return Ok(());
    };
    if visiting_structs.iter().any(|existing| existing == trimmed) {
        return Err(format!(
            "recursive struct path expansion is unsupported for '{}'",
            trimmed
        ));
    }
    visiting_structs.push(trimmed.to_string());
    for field in fields {
        let child_path = format!("{path}.{}", field.name);
        collect_foreach_collections_from_type(
            &child_path,
            &field.type_name,
            struct_fields_by_name,
            type_table,
            constant_values,
            out,
            visiting_structs,
        )?;
    }
    visiting_structs.pop();
    Ok(())
}

pub(crate) fn build_collection_info_for_element_type(
    element_type_name: &str,
    struct_fields_by_name: &BTreeMap<String, Vec<ParsedField>>,
    type_table: &mut TypeTable,
    constant_values: &ConstantValueMap,
    visiting_structs: &mut Vec<String>,
) -> Result<ForeachCollectionInfo, String> {
    let (element_shape, fully_migratable) = collection_element_shape(
        element_type_name,
        struct_fields_by_name,
        constant_values,
        visiting_structs,
    )?;
    if let Some(type_id) = resolve_primitive_scalar_type_id(element_type_name, type_table) {
        return Ok(ForeachCollectionInfo {
            len: 0,
            element_type: Some(type_id),
            field_types: BTreeMap::new(),
            element_shape,
            fully_migratable,
        });
    }
    if !struct_fields_by_name.contains_key(element_type_name) {
        // Derive the lane through TypeTable's canonical array model. Text
        // arrays are represented by dedicated array keys whose indexed lane
        // is u8, even though their source spelling (ascii/utf8) is not a
        // scalar type. Resolving the bare spelling would invent a Named type.
        let array_type =
            type_table.resolve_or_intern(&format!("{}[1]", element_type_name.trim()))?;
        let element_type = type_table
            .indexed_element_type_id(array_type)
            .ok_or_else(|| {
                format!("collection element type '{element_type_name}' has no indexed lane")
            })?;
        // One element is one value; text has no per-element storage.
        if type_table.is_array_or_text(element_type) {
            return Err(format!(
                "an array cannot hold '{element_type_name}' elements; keep each text in its own global"
            ));
        }
        return Ok(ForeachCollectionInfo {
            len: 0,
            element_type: Some(element_type),
            field_types: BTreeMap::new(),
            element_shape,
            fully_migratable,
        });
    }
    let mut field_types = BTreeMap::new();
    collect_struct_primitive_leaf_fields(
        "",
        element_type_name,
        struct_fields_by_name,
        type_table,
        constant_values,
        &mut field_types,
        visiting_structs,
    )?;
    // An element holds one value per field lane; text has no per-element byte
    // or length storage, so it must not be stored as a stand-in value.
    if let Some(field) = field_types.iter().find_map(|(field, type_id)| {
        type_table
            .type_info(*type_id)
            .is_some_and(|info| {
                matches!(
                    info.category,
                    TypeCategory::AsciiFixed
                        | TypeCategory::AsciiView
                        | TypeCategory::Utf8Fixed
                        | TypeCategory::Utf8View
                )
            })
            .then_some(field)
    }) {
        return Err(format!(
            "an array of '{element_type_name}' cannot hold text field '{field}'; keep the text in its own global, or use a single '{element_type_name}'"
        ));
    }
    Ok(ForeachCollectionInfo {
        len: 0,
        element_type: None,
        field_types,
        element_shape,
        fully_migratable,
    })
}

fn collection_element_shape(
    type_name: &str,
    struct_fields_by_name: &BTreeMap<String, Vec<ParsedField>>,
    constant_values: &ConstantValueMap,
    visiting_structs: &mut Vec<String>,
) -> Result<(String, bool), String> {
    let type_name = type_name.trim();
    if matches!(
        type_name,
        "i32" | "f32" | "f64" | "bool" | "u8" | "u16" | "u32" | "ascii" | "utf8"
    ) {
        return Ok((type_name.to_string(), true));
    }
    let Some(fields) = struct_fields_by_name.get(type_name) else {
        return Ok((type_name.to_string(), false));
    };
    if visiting_structs
        .iter()
        .any(|existing| existing == type_name)
    {
        return Err(format!(
            "recursive collection element shape is unsupported for '{type_name}'"
        ));
    }
    visiting_structs.push(type_name.to_string());
    let mut shape = String::from("{");
    let mut fully_migratable = true;
    for field in fields {
        if shape.len() > 1 {
            shape.push(',');
        }
        shape.push_str(&field.name);
        shape.push(':');
        let field_type = field.type_name.trim();
        if let Some((element, extent)) = parse_array_type_parts(field_type) {
            let (element_shape, _) = collection_element_shape(
                element,
                struct_fields_by_name,
                constant_values,
                visiting_structs,
            )?;
            let extent = resolve_fixed_array_extent(extent, constant_values).ok_or_else(|| {
                format!(
                    "collection element field '{}.{}' has unresolved fixed extent '{}'",
                    type_name, field.name, extent
                )
            })?;
            shape.push_str(&element_shape);
            shape.push('[');
            shape.push_str(&extent.to_string());
            shape.push(']');
            fully_migratable = false;
        } else {
            let (field_shape, field_migratable) = collection_element_shape(
                field_type,
                struct_fields_by_name,
                constant_values,
                visiting_structs,
            )?;
            shape.push_str(&field_shape);
            fully_migratable &= field_migratable;
        }
    }
    shape.push('}');
    visiting_structs.pop();
    Ok((shape, fully_migratable))
}

pub(crate) fn collect_struct_primitive_leaf_fields(
    prefix: &str,
    struct_name: &str,
    struct_fields_by_name: &BTreeMap<String, Vec<ParsedField>>,
    type_table: &mut TypeTable,
    constant_values: &ConstantValueMap,
    out: &mut BTreeMap<String, TypeId>,
    visiting_structs: &mut Vec<String>,
) -> Result<(), String> {
    let Some(fields) = struct_fields_by_name.get(struct_name) else {
        return Ok(());
    };
    if visiting_structs
        .iter()
        .any(|existing| existing == struct_name)
    {
        return Err(format!(
            "recursive struct field expansion is unsupported for '{}'",
            struct_name
        ));
    }
    visiting_structs.push(struct_name.to_string());
    for field in fields {
        let field_path = if prefix.is_empty() {
            field.name.clone()
        } else {
            format!("{prefix}.{}", field.name)
        };
        if let Some(type_id) = resolve_primitive_scalar_type_id(field.type_name.trim(), type_table)
        {
            out.insert(field_path, type_id);
            continue;
        }
        if let Some((element_type_name, extent_text)) = parse_array_type_parts(&field.type_name) {
            if !extent_text.is_empty() {
                let extent =
                    resolve_fixed_array_extent(extent_text, constant_values).ok_or_else(|| {
                        format!(
                            "struct field '{}.{}' has unsupported array extent '{}'",
                            struct_name, field.name, extent_text
                        )
                    })?;
                if extent < 0 {
                    return Err(format!(
                        "struct field '{}.{}' has negative array extent {}",
                        struct_name, field.name, extent
                    ));
                }
                let canonical_type = format!("{}[{extent}]", element_type_name.trim());
                let type_id = type_table.resolve_or_intern(&canonical_type)?;
                out.insert(field_path, type_id);
                continue;
            }
            if resolve_primitive_scalar_type_id(element_type_name, type_table).is_some() {
                continue;
            }
            continue;
        }
        if struct_fields_by_name.contains_key(field.type_name.trim()) {
            collect_struct_primitive_leaf_fields(
                &field_path,
                field.type_name.trim(),
                struct_fields_by_name,
                type_table,
                constant_values,
                out,
                visiting_structs,
            )?;
        } else {
            let type_id = type_table.resolve_or_intern(field.type_name.trim())?;
            out.insert(field_path, type_id);
        }
    }
    visiting_structs.pop();
    Ok(())
}

pub(crate) fn parse_array_type_parts(type_name: &str) -> Option<(&str, &str)> {
    let trimmed = type_name.trim();
    if !trimmed.ends_with(']') {
        return None;
    }
    let open = trimmed.rfind('[')?;
    if open == 0 || open >= trimmed.len() - 1 {
        return None;
    }
    let element = trimmed[..open].trim();
    let extent = trimmed[open + 1..trimmed.len() - 1].trim();
    if element.is_empty() {
        return None;
    }
    Some((element, extent))
}

pub(crate) fn resolve_fixed_array_extent(
    extent_text: &str,
    constant_values: &ConstantValueMap,
) -> Option<i32> {
    if extent_text.is_empty() {
        return None;
    }
    if extent_text.bytes().all(|byte| byte.is_ascii_digit()) {
        return extent_text.parse::<i32>().ok();
    }
    match constant_values.get(extent_text) {
        Some(ConstantValue::I32 { value, .. }) => Some(*value),
        _ => None,
    }
}
/// Whether `path` names a struct nested in `struct_type`. The leaf map holds
/// only the fields below it (`sheet.columns`), never `sheet` itself.
pub(crate) fn is_nested_struct_path(
    struct_type: TypeId,
    path: &str,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> bool {
    let prefix = format!("{path}.");
    named_struct_field_types
        .get(&struct_type)
        .and_then(|fields| fields.range(prefix.clone()..).next())
        .is_some_and(|(field, _)| field.starts_with(&prefix))
}

pub(crate) fn is_struct_view_type(
    type_id: TypeId,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> bool {
    named_struct_field_types.contains_key(&type_id)
}
pub(crate) fn resolve_call_signature<'a>(
    target: &str,
    arg_types: &[TypeId],
    call_signatures: &'a CallSignatureMap,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> Result<&'a CallSignature, String> {
    let Some(candidates) = call_signatures.get(target) else {
        return Err(format!("unknown call target '{}'", target));
    };
    let mut matches = candidates.iter().filter(|candidate| {
        candidate.params.len() == arg_types.len()
            && arg_types
                .iter()
                .zip(candidate.params.iter())
                .all(|(argument, parameter)| {
                    are_call_argument_and_param_compatible(
                        *argument,
                        *parameter,
                        type_table,
                        named_struct_field_types,
                    )
                })
    });
    let Some(first) = matches.next() else {
        return Err(format!(
            "no matching overload for call target '{}' with parameter types {:?}",
            target, arg_types
        ));
    };
    if matches.next().is_some() {
        return Err(format!(
            "ambiguous overload for call target '{}' with parameter types {:?}",
            target, arg_types
        ));
    }
    Ok(first)
}

pub(crate) fn unambiguous_call_params(
    target: &str,
    arg_count: usize,
    call_signatures: &CallSignatureMap,
) -> Option<Vec<TypeId>> {
    let mut candidates = call_signatures
        .get(target)?
        .iter()
        .filter(|signature| signature.params.len() == arg_count);
    let first = candidates.next()?.params.clone();
    candidates
        .all(|candidate| candidate.params == first)
        .then_some(first)
}

pub(crate) fn are_call_argument_and_param_compatible(
    argument: TypeId,
    parameter: TypeId,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> bool {
    if is_struct_view_type(argument, named_struct_field_types)
        || is_struct_view_type(parameter, named_struct_field_types)
    {
        return argument == parameter;
    }
    type_table.is_argument_compatible_with_param(argument, parameter)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extern_identity(
        name: &str,
        symbol: &str,
        source_path: &str,
        declared_params: &[&str],
        declared_return_type: &str,
    ) -> ExternCallIdentity {
        ExternCallIdentity {
            source_path: source_path.to_string(),
            name: name.to_string(),
            symbol_candidates: vec![symbol.to_string()],
            declared_params: declared_params
                .iter()
                .map(|param| param.to_string())
                .collect(),
            declared_return_type: declared_return_type.to_string(),
        }
    }

    #[test]
    fn extern_declaration_identity_ignores_type_table_intern_order() {
        let declaration =
            parse_top_level_extern_functions("extern function consume(values: i32[]): string;")
                .expect("parse array-view extern")
                .into_iter()
                .next()
                .expect("one extern declaration");

        let mut earlier_types = TypeTable::new();
        earlier_types
            .resolve_or_intern("EarlierType")
            .expect("intern preceding type");
        let mut earlier = build_extern_call_signature(&mut earlier_types, declaration.clone())
            .expect("build signature after another type was interned");
        earlier.source_path = "api.stasis".to_string();

        let mut later_types = TypeTable::new();
        let mut later = build_extern_call_signature(&mut later_types, declaration)
            .expect("build signature in a fresh type table");
        later.source_path = "api.stasis".to_string();

        assert_ne!(earlier.params, later.params);
        assert_ne!(earlier.return_type, later.return_type);
        assert_eq!(earlier.identity(), later.identity());
        assert_eq!(earlier.identity().declared_params, ["i32[]"]);
        assert_eq!(earlier.identity().declared_return_type, "string");
    }

    #[test]
    fn resolved_graphics_externs_retain_and_validate_module_provenance() {
        let signature = ResolvedExternCallSignature {
            identity: extern_identity(
                "release_alias",
                "stasis_jit_gfx_release_sprite",
                "game/main.stasis",
                &["i32"],
                "void",
            ),
            name: "release_alias".to_string(),
            symbol: "stasis_jit_gfx_release_sprite".to_string(),
            source_path: "game/main.stasis".to_string(),
            trusted_graphics_source: false,
            source_start: 0,
            source_end: 0,
            params: vec![TYPE_ID_I32],
            return_type: TYPE_ID_VOID,
        };
        let error = validate_privileged_graphics_extern_provenance(&[signature.clone()])
            .expect_err("resolved project extern must be rejected before emission");
        assert!(error.contains("non-canonical module 'game/main.stasis'"));

        let mut canonical = signature;
        canonical.source_path = "src/stdlib/graphics.stasis".to_string();
        canonical.trusted_graphics_source = true;
        validate_privileged_graphics_extern_provenance(&[canonical])
            .expect("compiler-owned graphics extern retains valid provenance");
    }

    #[test]
    fn extern_source_ranges_do_not_change_semantic_signature_identity() {
        let previous = ResolvedExternCallSignature {
            identity: extern_identity(
                "load_from",
                "stasis_jit_sprite_load_path",
                "stdlib/graphics.stasis",
                &["i32"],
                "void",
            ),
            name: "load_from".to_string(),
            symbol: "stasis_jit_sprite_load_path".to_string(),
            source_path: "stdlib/graphics.stasis".to_string(),
            trusted_graphics_source: true,
            source_start: 100,
            source_end: 109,
            params: vec![TYPE_ID_I32],
            return_type: TYPE_ID_VOID,
        };
        let mut moved = previous.clone();
        moved.source_start += 40;
        moved.source_end += 40;
        assert!(resolved_extern_signatures_have_same_semantics(
            &[previous.clone()],
            &[moved.clone()],
        ));

        let mut declaration_changed = moved.clone();
        declaration_changed.identity.symbol_candidates = vec!["new_candidate".to_string()];
        assert!(!resolved_extern_signatures_have_same_semantics(
            &[previous.clone()],
            &[declaration_changed],
        ));

        moved.symbol = "different_host_symbol".to_string();
        assert!(!resolved_extern_signatures_have_same_semantics(
            &[previous],
            &[moved],
        ));
    }

    #[test]
    fn typed_collection_ids_are_not_numeric_or_supported_call_lanes() {
        let mut type_table = TypeTable::new();
        let typed = type_table
            .resolve_or_intern("pool<i32, 2>")
            .expect("typed pool type");

        assert_eq!(
            type_table.type_info(typed).map(|info| info.category),
            Some(TypeCategory::Named),
            "the public category remains source-compatible metadata"
        );
        assert!(!is_i32_abi_compatible_type(typed, &type_table));
        assert!(!is_i32_scalar_lane_type(typed, &type_table));
        assert!(!is_i32_numeric_type(typed, &type_table));
        assert!(!is_supported_call_lane_type(typed, &type_table, false));
        assert!(!is_supported_call_lane_type(typed, &type_table, true));
    }

    #[test]
    fn receiver_overload_resolution_prefers_the_matching_text_buffer_family() {
        let mut type_table = TypeTable::new();
        let ascii_buffer = type_table
            .resolve_or_intern("ascii[12]")
            .expect("fixed ASCII buffer");
        let ascii_view = type_table.resolve_or_intern("ascii[]").expect("ASCII view");
        let utf8_buffer = type_table
            .resolve_or_intern("utf8[12]")
            .expect("fixed UTF8 buffer");
        let utf8_view = type_table.resolve_or_intern("utf8[]").expect("UTF8 view");
        let signatures = HashMap::from([(
            "from_i32".to_string(),
            vec![
                CallSignature {
                    function_id: Some(2),
                    extern_symbol: None,
                    extern_identity: None,
                    extern_source_path: None,
                    params: vec![utf8_view, TYPE_ID_I32],
                    return_type: TYPE_ID_I32,
                },
                CallSignature {
                    function_id: Some(1),
                    extern_symbol: None,
                    extern_identity: None,
                    extern_source_path: None,
                    params: vec![ascii_view, TYPE_ID_I32],
                    return_type: TYPE_ID_I32,
                },
            ],
        )]);
        let fields = NamedStructFieldTypeMap::new();

        assert_eq!(
            resolve_call_signature(
                "from_i32",
                &[ascii_buffer, TYPE_ID_I32],
                &signatures,
                &type_table,
                &fields,
            )
            .expect("ASCII receiver selects ASCII overload")
            .function_id,
            Some(1)
        );
        assert_eq!(
            resolve_call_signature(
                "from_i32",
                &[utf8_buffer, TYPE_ID_I32],
                &signatures,
                &type_table,
                &fields,
            )
            .expect("UTF8 receiver selects UTF8 overload")
            .function_id,
            Some(2)
        );

        let byte_view = type_table.resolve_or_intern("u8[]").expect("byte view");
        let tradeoff_signatures = HashMap::from([(
            "tradeoff".to_string(),
            vec![
                CallSignature {
                    function_id: Some(3),
                    extern_symbol: None,
                    extern_identity: None,
                    extern_source_path: None,
                    params: vec![ascii_view, TYPE_ID_U8],
                    return_type: TYPE_ID_I32,
                },
                CallSignature {
                    function_id: Some(4),
                    extern_symbol: None,
                    extern_identity: None,
                    extern_source_path: None,
                    params: vec![byte_view, TYPE_ID_I32],
                    return_type: TYPE_ID_I32,
                },
            ],
        )]);
        let error = resolve_call_signature(
            "tradeoff",
            &[ascii_buffer, TYPE_ID_I32],
            &tradeoff_signatures,
            &type_table,
            &fields,
        )
        .expect_err("cross-parameter compatibility tradeoff stays ambiguous");
        assert!(error.contains("ambiguous overload"), "{error}");
    }

    #[test]
    fn supported_call_signatures_exclude_typed_collection_params_and_returns() {
        let mut type_table = TypeTable::new();
        let typed = type_table
            .resolve_or_intern("pool<i32, 2>")
            .expect("typed pool type");
        let signatures = vec![
            ResolvedExternCallSignature {
                identity: extern_identity(
                    "typed_param",
                    "typed_param",
                    "tests/typed.stasis",
                    &["pool<i32, 2>"],
                    "void",
                ),
                name: "typed_param".to_string(),
                symbol: "typed_param".to_string(),
                source_path: "tests/typed.stasis".to_string(),
                trusted_graphics_source: false,
                source_start: 0,
                source_end: 0,
                params: vec![typed],
                return_type: TYPE_ID_VOID,
            },
            ResolvedExternCallSignature {
                identity: extern_identity(
                    "typed_return",
                    "typed_return",
                    "tests/typed.stasis",
                    &[],
                    "pool<i32, 2>",
                ),
                name: "typed_return".to_string(),
                symbol: "typed_return".to_string(),
                source_path: "tests/typed.stasis".to_string(),
                trusted_graphics_source: false,
                source_start: 0,
                source_end: 0,
                params: Vec::new(),
                return_type: typed,
            },
        ];

        let supported = collect_supported_call_signatures(&[], &signatures, &type_table);
        assert!(!supported.contains_key("typed_param"));
        assert!(!supported.contains_key("typed_return"));
    }

    #[test]
    fn typed_collection_inventory_reads_global_and_global_block_paths() {
        let files = vec![SourceFile {
            path: "typed_collections.stasis".to_string(),
            content: concat!(
                "struct NestedState { history: ring_buffer<u8, 4>; }\n",
                "struct AppState { pending: queue<i32, 2>; nested: NestedState; }\n",
                "global actors: pool<i32, 2>;\n",
                "global ordinary: Buffer<i32, 2>;\n",
                "global app: AppState;\n",
                "global State {\n",
                "    events: queue<i32, 2>;\n",
                "}\n",
            )
            .to_string(),
            original_content: String::new(),
            hash: 0,
            functions: Vec::new(),
            asset_folders: Default::default(),
        }];
        let mut type_table = TypeTable::new();
        let descriptors = collect_typed_collection_descriptors(&files, &mut type_table)
            .expect("typed collection declarations should parse");

        assert_eq!(descriptors.len(), 4);
        assert_eq!(
            descriptors["actors"].canonical_type_name(&type_table),
            "pool<i32, 2>"
        );
        assert_eq!(descriptors["app.pending"].static_size_bytes, 16);
        assert_eq!(
            descriptors["app.nested.history"].canonical_type_name(&type_table),
            "ring_buffer<u8, 4>"
        );
        assert_eq!(descriptors["State.events"].static_size_bytes, 16);
        assert!(!descriptors.contains_key("ordinary"));
    }

    #[test]
    fn foreach_text_arrays_use_the_canonical_byte_element_type() {
        let files = vec![SourceFile {
            path: "text_arrays.stasis".to_string(),
            content: concat!(
                "global ascii_text: ascii[64];\n",
                "global utf8_text: utf8[48];\n",
                "global numbers: i32[3];\n",
                "global markers: Marker[2];\n",
            )
            .to_string(),
            original_content: String::new(),
            hash: 0,
            functions: Vec::new(),
            asset_folders: Default::default(),
        }];
        let mut type_table = TypeTable::new();
        let collections =
            collect_foreach_collection_infos(&files, &mut type_table, &ConstantValueMap::new())
                .expect("array collection metadata should use canonical element types");

        for (path, expected_len, expected_shape) in
            [("ascii_text", 64, "ascii"), ("utf8_text", 48, "utf8")]
        {
            let info = &collections[path];
            assert_eq!(info.len, expected_len, "{path} keeps its capacity");
            assert_eq!(info.element_type, Some(TYPE_ID_U8), "{path} indexes as u8");
            assert_eq!(info.element_shape, expected_shape);
            assert!(info.fully_migratable);
        }

        let numbers = &collections["numbers"];
        assert_eq!(numbers.len, 3);
        assert_eq!(numbers.element_type, Some(TYPE_ID_I32));
        assert_eq!(numbers.element_shape, "i32");
        assert!(numbers.fully_migratable);

        let markers = &collections["markers"];
        assert_eq!(markers.len, 2);
        assert_eq!(
            markers.element_type,
            Some(type_table.resolve("Marker").expect("canonical Marker type"))
        );
        assert_eq!(markers.element_shape, "Marker");
        assert!(!markers.fully_migratable);
    }

    #[test]
    fn production_cache_contains_typed_collection_descriptors() {
        let files = vec![SourceFile {
            path: "typed_collections.stasis".to_string(),
            content: concat!(
                "struct AppState { pending: queue<i32, 2>; }\n",
                "global actors: pool<i32, 2>;\n",
                "global app: AppState;\n",
            )
            .to_string(),
            original_content: String::new(),
            hash: 0,
            functions: Vec::new(),
            asset_folders: Default::default(),
        }];
        let mut type_table = TypeTable::new();
        let cache = build_compile_analysis_cache_from_resolved_externs(
            &files,
            &ModuleGraph::default(),
            &[],
            &mut type_table,
            1,
            Vec::new(),
            BTreeMap::new(),
        )
        .expect("production cache construction should inventory typed collections");

        assert_eq!(cache.typed_collection_descriptors.len(), 2);
        assert_eq!(
            cache.typed_collection_descriptors["actors"].canonical_type_name(&type_table),
            "pool<i32, 2>"
        );
        assert_eq!(
            cache.typed_collection_descriptors["app.pending"].canonical_type_name(&type_table),
            "queue<i32, 2>"
        );
    }

    #[test]
    fn typed_collection_inventory_rejects_conflicting_state_declarations() {
        let files = vec![
            SourceFile {
                path: "first.stasis".to_string(),
                content: "global actors: pool<i32, 2>;\n".to_string(),
                original_content: String::new(),
                hash: 0,
                functions: Vec::new(),
                asset_folders: Default::default(),
            },
            SourceFile {
                path: "second.stasis".to_string(),
                content: "global actors: pool<i32, 3>;\n".to_string(),
                original_content: String::new(),
                hash: 0,
                functions: Vec::new(),
                asset_folders: Default::default(),
            },
        ];
        let mut type_table = TypeTable::new();
        let error = collect_typed_collection_descriptors(&files, &mut type_table)
            .expect_err("same state path with a different descriptor must fail");
        assert!(
            error.contains("conflicting typed collection descriptor for 'actors'"),
            "{error}"
        );
    }

    #[test]
    fn typed_collection_inventory_attaches_state_path_and_source_to_type_errors() {
        let files = vec![SourceFile {
            path: "bad_collections.stasis".to_string(),
            content: "global State { flags: pool<i32, -1>; }\n".to_string(),
            original_content: String::new(),
            hash: 0,
            functions: Vec::new(),
            asset_folders: Default::default(),
        }];
        let mut type_table = TypeTable::new();
        let error = collect_typed_collection_descriptors(&files, &mut type_table)
            .expect_err("invalid capacity should be a state declaration error");
        assert!(error.contains("State.flags"), "{error}");
        assert!(error.contains("bad_collections.stasis"), "{error}");
        assert!(error.contains("nonnegative decimal"), "{error}");
    }

    #[test]
    fn production_cache_rejects_invalid_typed_collection_descriptors() {
        let files = vec![SourceFile {
            path: "bad_collections.stasis".to_string(),
            content: "global State { flags: bitset<invalid>; }\n".to_string(),
            original_content: String::new(),
            hash: 0,
            functions: Vec::new(),
            asset_folders: Default::default(),
        }];
        let mut type_table = TypeTable::new();
        let error = build_compile_analysis_cache_from_resolved_externs(
            &files,
            &ModuleGraph::default(),
            &[],
            &mut type_table,
            1,
            Vec::new(),
            BTreeMap::new(),
        )
        .expect_err("production cache construction must reject invalid descriptors");

        assert!(error.contains("State.flags"), "{error}");
        assert!(error.contains("nonnegative decimal constant"), "{error}");
    }
}
