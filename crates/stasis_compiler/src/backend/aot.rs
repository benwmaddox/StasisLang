use crate::backend::compile_analysis::{
    build_compile_analysis_cache, compile_analysis_requires_reemit, compute_files_fingerprint,
    fixed_array_lane_type_and_len, is_i32_abi_compatible_type,
    is_nested_fixed_array_collection_path, resolve_preferred_extern_call_signatures,
    select_emit_function_ids, CallSignatureMap, CollectionInfoMap, ConstantValue, ConstantValueMap,
    GlobalPathTypeMap, NamedStructFieldTypeMap, TypedCollectionInfoMap,
};
use crate::backend::emit::*;
use crate::backend::hot_render::{
    HotRenderImageMetadata, HotRenderTransitionAnalysis, HotRenderTransitionAnalysisValidity,
    HotRenderTransitionMetadata,
};
use crate::backend::program_snapshot::{
    ProgramArtifactMapping, ProgramFunction, ProgramReplayCompatibility, ProgramSnapshot,
    ProjectConfiguration,
};
use crate::backend::reachability::matches_root;
use crate::backend::state_initialization::{ScalarStorageKind, TypedScalarDefault};
use crate::backend::state_layout::{
    aot_storage_symbol, collection_field_element_count, is_named_scalar_state_path,
    AotStorageSymbolKind, StateLayout,
};
use crate::backend::{AotOptimizationProfile, EngineEntrypoints, ReachabilityPolicy};
use crate::compiler::{CompileReport, CompileResult, Compiler, FunctionId, FunctionMeta};
use crate::frontend::types::{
    TypeCategory, TypeId, TypeTable, TYPE_ID_F32, TYPE_ID_F64, TYPE_ID_I32,
};
use crate::identity::SymbolId;
use crate::ir::hir::{
    AssignTarget, FunctionHIR, ResolvedConstantValue, SimpleCondition, SimpleExpr, SimpleStmt,
};
use cranelift_codegen::ir::{types, AbiParam, InstBuilder};
use cranelift_codegen::settings;
use cranelift_codegen::settings::Configurable;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{default_libcall_names, DataDescription, DataId, Linkage, Module};
use cranelift_object::{ObjectBuilder, ObjectModule};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
#[cfg(test)]
use std::sync::{Mutex, OnceLock};
use target_lexicon::Triple;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AotArtifact {
    pub function_id: FunctionId,
    pub symbol_id: SymbolId,
    pub object_index: u32,
    pub body_hash: u64,
    /// Functions whose bodies this object contains, with the body hash that
    /// was expanded. A change to any of them makes this object stale.
    pub expanded_body_hashes: Vec<(FunctionId, u64)>,
    pub symbol_name: String,
    pub object_bytes_len: usize,
}

#[derive(Debug, Clone, Default)]
pub struct AotProcess {
    compiler: Compiler,
    reachability_policy: ReachabilityPolicy,
    optimization_profile: AotOptimizationProfile,
    target: stasis_jit::AotTarget,
    next_object_index: u32,
    artifacts: Vec<AotArtifact>,
    object_bytes: Vec<Vec<u8>>,
    string_literals: BTreeMap<i32, String>,
    referenced_string_literals: BTreeMap<FunctionId, BTreeSet<i32>>,
    collection_max_lengths: BTreeMap<String, i32>,
    program_snapshot: Option<ProgramSnapshot>,
    project_configuration: Option<ProjectConfiguration>,
    last_failed_source_diagnostic: Option<crate::SourceDiagnostic>,
    required_emit_roots: Vec<String>,
    profile_function_names: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AotEngineBundle {
    pub output_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub object_paths_by_function: BTreeMap<String, PathBuf>,
    pub object_paths_by_function_id: BTreeMap<FunctionId, PathBuf>,
    pub optimization_profile: AotOptimizationProfile,
}

impl AotEngineBundle {
    /// Enumerates every emitted object by its canonical function identity.
    ///
    /// `object_paths_by_function` is only a convenience lookup for unique source
    /// names. Ambiguous overload names are intentionally absent from that map, so
    /// whole-bundle link and package paths must enumerate this FnId-backed map.
    pub fn object_paths(&self) -> impl ExactSizeIterator<Item = &PathBuf> {
        self.object_paths_by_function_id.values()
    }
}

impl AotProcess {
    pub fn new() -> Self {
        Self::with_optimization_profile(AotOptimizationProfile::Speed)
    }

    pub fn set_project_root(&mut self, root: impl Into<String>) -> Result<(), String> {
        self.compiler.set_project_root(root)
    }

    pub fn with_optimization_profile(optimization_profile: AotOptimizationProfile) -> Self {
        Self {
            compiler: Compiler::new(),
            reachability_policy: ReachabilityPolicy::Development,
            optimization_profile,
            target: stasis_jit::AotTarget::default(),
            next_object_index: 0,
            artifacts: Vec::new(),
            object_bytes: Vec::new(),
            string_literals: BTreeMap::new(),
            referenced_string_literals: BTreeMap::new(),
            collection_max_lengths: BTreeMap::new(),
            program_snapshot: None,
            project_configuration: None,
            last_failed_source_diagnostic: None,
            required_emit_roots: Vec::new(),
            profile_function_names: BTreeSet::new(),
        }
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

    pub fn set_import_base_dir(&mut self, path: impl Into<PathBuf>) {
        let path = path.into();
        let path = fs::canonicalize(&path).unwrap_or(path);
        let _ = self
            .compiler
            .set_project_root(path.to_string_lossy().to_string());
    }

    pub fn set_target(&mut self, target: stasis_jit::AotTarget) {
        self.target = target;
    }

    pub fn set_reachability_policy(&mut self, policy: ReachabilityPolicy) {
        self.reachability_policy = policy;
    }

    pub fn set_required_emit_roots(&mut self, roots: &[String]) {
        self.required_emit_roots.clear();
        self.required_emit_roots.extend_from_slice(roots);
        self.compiler.set_analysis_required_roots(roots);
    }

    pub fn set_profile_functions(
        &mut self,
        names: impl IntoIterator<Item = String>,
    ) -> Result<(), String> {
        if self.program_snapshot.is_some() || !self.artifacts.is_empty() {
            return Err(
                "AOT function profiling must be configured before the first compilation"
                    .to_string(),
            );
        }
        self.profile_function_names = names
            .into_iter()
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .collect();
        Ok(())
    }

    pub fn compile(&mut self) -> CompileResult<CompileReport> {
        // Keep accepted object buffers in place.  A full `self.clone()` duplicates every
        // object blob before we know whether a candidate will be rejected.
        let accepted_compiler = self.compiler.clone();
        let accepted_next_object_index = self.next_object_index;
        let accepted_artifacts = self.artifacts.clone();
        let accepted_object_bytes_len = self.object_bytes.len();
        let accepted_string_literals = self.string_literals.clone();
        let accepted_referenced_string_literals = self.referenced_string_literals.clone();
        let accepted_collection_max_lengths = self.collection_max_lengths.clone();
        let accepted_program_snapshot = self.program_snapshot.clone();
        match self.compile_internal() {
            Ok(report) => {
                self.last_failed_source_diagnostic = None;
                Ok(report)
            }
            Err(error) => {
                let diagnostic = self.compiler.last_source_diagnostic().cloned();
                self.compiler = accepted_compiler;
                self.next_object_index = accepted_next_object_index;
                self.artifacts = accepted_artifacts;
                self.object_bytes.truncate(accepted_object_bytes_len);
                self.string_literals = accepted_string_literals;
                self.referenced_string_literals = accepted_referenced_string_literals;
                self.collection_max_lengths = accepted_collection_max_lengths;
                self.program_snapshot = accepted_program_snapshot;
                self.last_failed_source_diagnostic = diagnostic;
                Err(error)
            }
        }
    }

    fn compile_internal(&mut self) -> CompileResult<CompileReport> {
        // Keep release compilation on the same whole-program validity contract as JIT, tooling,
        // and the language service. Reachability controls emission only.
        let index = self.compiler.check()?;
        self.validate_host_aliases()
            .map_err(crate::compiler::CompileError::Backend)?;
        self.compiler
            .types_mut()
            .ensure_utf8_view_id()
            .map_err(crate::compiler::CompileError::Backend)?;
        self.compiler
            .types_mut()
            .ensure_ascii_view_id()
            .map_err(crate::compiler::CompileError::Backend)?;
        let mut analysis_type_table = self.compiler.types().clone();
        let files_fingerprint = compute_files_fingerprint(self.compiler.files());
        let snapshot_revision = crate::backend::program_snapshot::semantic_revision_with_policy(
            files_fingerprint,
            &self.required_emit_roots,
            self.reachability_policy,
        );
        let snapshot_miss = self
            .program_snapshot
            .as_ref()
            .is_none_or(|snapshot| snapshot.source_revision() != snapshot_revision);
        let mut force_reemit_reachable = false;
        if snapshot_miss {
            let function_hirs = self
                .compiler
                .analysis_hirs_with_policy(&self.required_emit_roots, self.reachability_policy)?;
            let source_function_hirs = self
                .compiler
                .source_hirs_with_policy(&self.required_emit_roots, self.reachability_policy)?;
            let next_cache = build_compile_analysis_cache(
                self.compiler.files(),
                self.compiler.module_graph(),
                self.compiler.functions(),
                &mut analysis_type_table,
                snapshot_revision,
                resolve_preferred_extern_call_signatures,
            )
            .map_err(crate::compiler::CompileError::Backend)?;
            if let Some(previous_snapshot) = self.program_snapshot.as_ref() {
                force_reemit_reachable =
                    compile_analysis_requires_reemit(&previous_snapshot.analysis, &next_cache);
            }
            self.program_snapshot = Some(
                ProgramSnapshot::build(
                    self.reachability_policy,
                    snapshot_revision,
                    self.compiler.files(),
                    self.compiler.module_graph(),
                    self.compiler.functions(),
                    &analysis_type_table,
                    self.compiler.data_flow_summaries_shared(),
                    &self.required_emit_roots,
                    &function_hirs,
                    &source_function_hirs,
                    next_cache,
                    self.project_configuration.clone(),
                )
                .map_err(crate::compiler::CompileError::Backend)?,
            );
        }
        *self.compiler.types_mut() = analysis_type_table.clone();
        let snapshot = self.program_snapshot.as_ref().ok_or_else(|| {
            crate::compiler::CompileError::Invariant(
                "aot program snapshot missing after refresh".to_string(),
            )
        })?;
        let analysis = &snapshot.analysis;
        let data_flow_summaries = snapshot.data_flow_summaries();
        self.string_literals = snapshot.literal_table().clone();
        self.collection_max_lengths =
            collect_fixed_collection_max_lengths(&analysis.global_path_types, &analysis_type_table)
                .map_err(crate::compiler::CompileError::Backend)?;
        let mut direct_storage = build_aot_direct_storage_bindings(
            &analysis.global_path_types,
            &analysis.collection_infos,
            snapshot.typed_collection_descriptors(),
            &analysis_type_table,
        )
        .map_err(crate::compiler::CompileError::Backend)?;
        let block_plans = crate::backend::state_blocks::plan_instance_blocks(
            &analysis.global_path_types,
            &analysis.collection_infos,
            &analysis.struct_block_layouts,
            &analysis_type_table,
        );
        bind_aot_fields_to_blocks(&mut direct_storage, &block_plans)
            .map_err(crate::compiler::CompileError::Backend)?;
        crate::backend::emit::attach_view_descriptor_plans(
            &mut direct_storage,
            &analysis.global_path_types,
            &analysis.collection_infos,
            &analysis.named_struct_field_types,
            &analysis_type_table,
        );
        let compiled_body_hashes: HashMap<FunctionId, u64> = self
            .artifacts
            .iter()
            .map(|artifact| (artifact.function_id, artifact.body_hash))
            .collect();
        let mut emit_function_ids = select_emit_function_ids(
            self.compiler.functions(),
            snapshot.reachable_function_ids(),
            &compiled_body_hashes,
            force_reemit_reachable,
        );
        // An object that contains another function's body follows that body.
        let current_body_hashes: HashMap<FunctionId, u64> = self
            .compiler
            .functions()
            .iter()
            .map(|function| (function.id, function.body_hash))
            .collect();
        for artifact in &self.artifacts {
            let stale = artifact
                .expanded_body_hashes
                .iter()
                .any(|(callee, hash)| current_body_hashes.get(callee) != Some(hash));
            if stale
                && snapshot
                    .reachable_function_ids()
                    .contains(&artifact.function_id)
                && !emit_function_ids.contains(&artifact.function_id)
            {
                emit_function_ids.push(artifact.function_id);
            }
        }

        let (
            compiler,
            next_object_index,
            artifacts,
            object_bytes,
            optimization_profile,
            referenced_string_literals,
            target,
            profile_function_names,
        ) = (
            &mut self.compiler,
            &mut self.next_object_index,
            &mut self.artifacts,
            &mut self.object_bytes,
            self.optimization_profile,
            &mut self.referenced_string_literals,
            self.target.clone(),
            self.profile_function_names.clone(),
        );
        let inline_bodies = compiler.inline_bodies_for(
            &emit_function_ids,
            data_flow_summaries,
            &profile_function_names,
        )?;
        // A one-expression `@inline` body is substituted while lowering to HIR,
        // before the emitter can record it, so those callees are followed here.
        let requested_inline_callees: HashMap<FunctionId, Vec<FunctionId>> = compiler
            .functions()
            .iter()
            .map(|function| {
                let requested = function
                    .dependencies
                    .iter()
                    .copied()
                    .filter(|callee| {
                        compiler
                            .functions()
                            .iter()
                            .any(|candidate| candidate.id == *callee && candidate.inline)
                    })
                    .collect();
                (function.id, requested)
            })
            .collect();
        let emit = compiler.emit_pass_for_ids_with(
            &emit_function_ids,
            &mut |meta, hir, lowered_types| {
                // Stable per-function symbols are required so AOT objects can reference each other
                // directly without forcing recompilation of callers on every body change.
                let symbol = format!("aot_fn_{}", meta.id);
                let mut type_table = lowered_types.clone();
                type_table.ensure_utf8_view_id()?;
                type_table.ensure_ascii_view_id()?;
                let mut function_string_literals = BTreeMap::new();
                let profile_instrumentation = profile_function_names.contains(&meta.name);
                let data_flow_summary = data_flow_summaries
                    .iter()
                    .find(|summary| summary.internal_function_id == meta.storage_index);
                let mut expanded_functions = BTreeSet::new();
                let bytes = compile_function_to_object_bytes(
                    meta,
                    hir,
                    &symbol,
                    optimization_profile,
                    &analysis.call_signatures,
                    &mut type_table,
                    &analysis.global_path_types,
                    &analysis.constant_values,
                    &mut function_string_literals,
                    &target,
                    &analysis.collection_infos,
                    &analysis.named_struct_field_types,
                    data_flow_summary,
                    &inline_bodies,
                    &mut expanded_functions,
                    &direct_storage,
                    profile_instrumentation,
                )?;
                let mut pending = vec![meta.id];
                while let Some(function_id) = pending.pop() {
                    for callee in requested_inline_callees
                        .get(&function_id)
                        .into_iter()
                        .flatten()
                    {
                        if expanded_functions.insert(*callee) {
                            pending.push(*callee);
                        }
                    }
                }
                referenced_string_literals
                    .insert(meta.id, function_string_literals.keys().copied().collect());
                let object_index = *next_object_index;
                *next_object_index = next_object_index.saturating_add(1);
                object_bytes.push(bytes);
                let object_bytes_len = object_bytes.last().map_or(0usize, std::vec::Vec::len);
                artifacts.retain(|artifact| artifact.function_id != meta.id);
                artifacts.push(AotArtifact {
                    function_id: meta.id,
                    symbol_id: meta.symbol_id.clone(),
                    object_index,
                    body_hash: meta.body_hash,
                    expanded_body_hashes: expanded_functions
                        .into_iter()
                        .filter_map(|callee| {
                            current_body_hashes.get(&callee).map(|hash| (callee, *hash))
                        })
                        .collect(),
                    symbol_name: symbol,
                    object_bytes_len,
                });
                Ok(())
            },
        )?;

        let reachable = snapshot.reachable_function_ids().clone();
        artifacts.retain(|artifact| reachable.contains(&artifact.function_id));
        referenced_string_literals.retain(|function_id, _| reachable.contains(function_id));
        if self.reachability_policy == ReachabilityPolicy::Release {
            let literal_ids: BTreeSet<i32> = referenced_string_literals
                .values()
                .flatten()
                .copied()
                .collect();
            self.string_literals
                .retain(|id, _| literal_ids.contains(id));
        }
        compact_active_artifact_storage(artifacts, object_bytes);
        self.next_object_index = u32::try_from(self.object_bytes.len()).unwrap_or(u32::MAX);
        if let Some(snapshot) = self.program_snapshot.as_mut() {
            snapshot
                .set_artifact_mappings(self.artifacts.iter().map(|artifact| {
                    ProgramArtifactMapping {
                        function_id: artifact.function_id,
                        symbol_id: artifact.symbol_id.clone(),
                        symbol: artifact.symbol_name.clone(),
                        target_path: None,
                        code_pointer: None,
                    }
                }))
                .map_err(crate::compiler::CompileError::Invariant)?;
        }
        Ok(CompileReport { index, emit })
    }

    pub fn state_layout(&self) -> StateLayout {
        self.program_snapshot
            .as_ref()
            .map_or_else(StateLayout::default, |snapshot| {
                snapshot.state_layout().clone()
            })
    }

    pub fn program_snapshot(&self) -> Option<&ProgramSnapshot> {
        self.program_snapshot.as_ref()
    }

    pub fn last_source_diagnostic(&self) -> Option<&crate::SourceDiagnostic> {
        self.last_failed_source_diagnostic
            .as_ref()
            .or_else(|| self.compiler.last_source_diagnostic())
    }

    pub fn artifacts(&self) -> &[AotArtifact] {
        &self.artifacts
    }

    pub fn string_literals(&self) -> &BTreeMap<i32, String> {
        &self.string_literals
    }

    pub fn collection_max_lengths(&self) -> &BTreeMap<String, i32> {
        &self.collection_max_lengths
    }

    pub fn optimization_profile(&self) -> AotOptimizationProfile {
        self.optimization_profile
    }

    pub fn link_executable_for_i32_noarg_function(
        &self,
        name: &str,
        output_executable: &Path,
        link_config: &stasis_jit::AotLinkConfig,
    ) -> Result<PathBuf, String> {
        let function = self.unique_function_by_name(name)?;
        if function.return_type != TYPE_ID_I32 {
            return Err(format!(
                "function '{name}' is not i32-returning (type id {})",
                function.return_type
            ));
        }
        if !function.params.is_empty() {
            return Err(format!(
                "function '{name}' has {} parameters; expected 0 for executable entry smoke",
                function.params.len()
            ));
        }
        let entry_artifact = self
            .artifacts
            .iter()
            .find(|artifact| artifact.function_id == function.id)
            .ok_or_else(|| format!("compiled artifact missing for function '{name}'"))?;

        let stem = output_executable
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("stasis_aot_exe");
        let object_dir = output_executable
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(format!("{stem}_objects"));
        fs::create_dir_all(&object_dir).map_err(|error| {
            format!(
                "failed to create output object directory {}: {error}",
                object_dir.display()
            )
        })?;

        let mut object_paths: Vec<PathBuf> = Vec::new();
        let mut entry_object_path: Option<PathBuf> = None;
        for artifact in &self.artifacts {
            let artifact_function = self
                .compiler
                .functions()
                .iter()
                .find(|function| function.id == artifact.function_id)
                .ok_or_else(|| {
                    format!(
                        "compiled function metadata missing for id {}",
                        artifact.function_id
                    )
                })?;
            let object_bytes = self
                .object_bytes
                .get(artifact.object_index as usize)
                .ok_or_else(|| {
                    format!(
                        "object bytes missing for function '{}' at index {}",
                        artifact_function.name, artifact.object_index
                    )
                })?;
            let object_path = object_dir.join(format!(
                "{}_fn{}_{}.obj",
                sanitize_file_token(&artifact_function.name),
                artifact_function.id,
                artifact.object_index
            ));
            fs::write(&object_path, object_bytes).map_err(|error| {
                format!(
                    "failed to write object file {}: {error}",
                    object_path.display()
                )
            })?;
            if artifact.function_id == function.id {
                entry_object_path = Some(object_path.clone());
            }
            object_paths.push(object_path);
        }
        let entry_object_path = entry_object_path
            .ok_or_else(|| format!("entry object path missing for function '{name}'"))?;

        let mut link_entry = entry_artifact.symbol_name.clone();
        if let Some((storage_bytes, wrapper_symbol)) =
            self.compile_standalone_storage_object(&entry_artifact.symbol_name)?
        {
            let storage_path = object_dir.join("direct_storage.obj");
            fs::write(&storage_path, storage_bytes).map_err(|error| {
                format!(
                    "failed to write direct storage object {}: {error}",
                    storage_path.display()
                )
            })?;
            object_paths.push(storage_path);
            link_entry = wrapper_symbol;
        }

        stasis_jit::link_objects_to_executable(
            &object_paths,
            output_executable,
            &link_entry,
            link_config,
        )?;
        Ok(entry_object_path)
    }

    fn validate_host_aliases(&self) -> Result<(), String> {
        let required: BTreeSet<&str> = ["main", "tick", "render", "on_code_swap"]
            .into_iter()
            .chain(self.required_emit_roots.iter().map(String::as_str))
            .collect();
        for name in required {
            if self.reachability_policy == ReachabilityPolicy::Release && name == "on_code_swap" {
                continue;
            }
            let count = self
                .compiler
                .functions()
                .iter()
                .filter(|function| {
                    function.requires_contract.is_none() && matches_root(function, name)
                })
                .count();
            if count > 1 {
                return Err(format!(
                    "host ABI alias '{name}' requires exactly one canonical identity (found {count})"
                ));
            }
        }
        Ok(())
    }

    fn unique_function_by_name(&self, name: &str) -> Result<&ProgramFunction, String> {
        let mut matches = self
            .program_snapshot
            .as_ref()
            .ok_or_else(|| "program has not compiled successfully".to_string())?
            .functions()
            .iter()
            .filter(|function| {
                function.name == name && (name != "tick" || function.params.is_empty())
            });
        let function = matches
            .next()
            .ok_or_else(|| format!("function '{name}' not found"))?;
        if matches.next().is_some() {
            return Err(format!("function alias '{name}' is ambiguous"));
        }
        Ok(function)
    }

    /// Builds the storage definitions and entry wrapper required when a
    /// standalone executable references program globals directly. Native
    /// Windows executables always use the wrapper so their Stasis result is
    /// passed to ExitProcess instead of returning from the raw PE entry point.
    pub fn compile_standalone_storage_object(
        &self,
        entry_symbol: &str,
    ) -> Result<Option<(Vec<u8>, String)>, String> {
        fn storage_width(type_name: &str) -> Result<usize, String> {
            match type_name {
                "u8" => Ok(1),
                "u16" => Ok(2),
                "bool" | "u32" | "i32" | "f32" => Ok(4),
                "f64" => Ok(8),
                other => Err(format!("unsupported standalone AOT storage type '{other}'")),
            }
        }

        let standalone_literal_ids: BTreeSet<i32> = self
            .referenced_string_literals
            .values()
            .flat_map(|ids| ids.iter().copied())
            .collect();
        let layout = self.state_layout();
        let initialization_plan = self
            .program_snapshot
            .as_ref()
            .map(|snapshot| snapshot.state_initialization_plan());
        let exits_windows_process =
            cfg!(windows) && matches!(self.target, stasis_jit::AotTarget::Native);
        if layout.scalars.is_empty()
            && layout.collections.is_empty()
            && standalone_literal_ids.is_empty()
            && !exits_windows_process
        {
            return Ok(None);
        }
        let mut flag_builder = settings::builder();
        flag_builder
            .set(
                "opt_level",
                self.optimization_profile.as_cranelift_opt_level(),
            )
            .map_err(|error| format!("failed to configure Cranelift opt level: {error}"))?;
        if self.target.requires_position_independent_code() {
            flag_builder.set("is_pic", "true").map_err(|error| {
                format!("failed to configure position-independent AOT: {error}")
            })?;
        }
        let flags = settings::Flags::new(flag_builder);
        let isa_builder = aot_isa_builder(&self.target)?;
        let isa = isa_builder
            .finish(flags)
            .map_err(|error| format!("failed to finalize native ISA: {error}"))?;
        let builder = ObjectBuilder::new(
            isa,
            "stasis_aot_standalone_storage".to_string(),
            default_libcall_names(),
        )
        .map_err(|error| format!("failed to construct storage object builder: {error}"))?;
        let mut module = ObjectModule::new(builder);
        let pointer_type = module.target_config().pointer_type();
        let mut registrations = Vec::new();
        let mut literal_registrations = Vec::new();

        for id in standalone_literal_ids {
            let value = self.string_literals.get(&id).ok_or_else(|| {
                format!("standalone AOT string literal {id} is missing from the program table")
            })?;
            let mut bytes = value.as_bytes().to_vec();
            bytes.push(0);
            let symbol = format!("__stasis_string_literal_{:08x}", id as u32);
            let data_id = define_standalone_storage_data(&mut module, &symbol, bytes, 1)?;
            literal_registrations.push((data_id, id));
        }

        // Every field a state block covers lives inside that block's data object.
        let block_plans = self
            .program_snapshot
            .as_ref()
            .map(|snapshot| {
                crate::backend::state_blocks::plan_instance_blocks(
                    &snapshot.analysis.global_path_types,
                    &snapshot.analysis.collection_infos,
                    &snapshot.analysis.struct_block_layouts,
                    self.compiler.types(),
                )
            })
            .unwrap_or_default();
        let mut covered: BTreeMap<(String, String), (DataId, usize)> = BTreeMap::new();
        for plan in &block_plans {
            let bytes = aot_state_block_bytes(plan, &layout, initialization_plan)?;
            let data_id = define_standalone_storage_data(&mut module, &plan.symbol(), bytes, 8)?;
            for leaf in &plan.leaves {
                let key = match &leaf.default {
                    crate::backend::state_blocks::LeafDefault::Scalar(path) => {
                        (path.clone(), String::new())
                    }
                    crate::backend::state_blocks::LeafDefault::Lane { collection, field } => {
                        (collection.clone(), field.clone())
                    }
                };
                covered.insert(key, (data_id, leaf.field.offset));
            }
        }

        for scalar in &layout.scalars {
            let storage_type_name = scalar.storage_type_name();
            if let Some((data_id, offset)) =
                covered.get(&(scalar.path.clone(), String::new())).copied()
            {
                registrations.push((
                    data_id,
                    offset,
                    storage_type_name.to_string(),
                    hash_global_path(&scalar.path),
                    0,
                    matches!(storage_type_name, "u8" | "u16").then_some(1),
                ));
                continue;
            }
            let width = storage_width(storage_type_name)?;
            let mut bytes = vec![0; width];
            if let Some(collection_path) = scalar.path.strip_suffix(".max_length") {
                if let Some(collection) = layout
                    .collections
                    .iter()
                    .find(|collection| collection.path == collection_path)
                {
                    bytes[..4].copy_from_slice(&collection.capacity.to_le_bytes());
                } else if let Some(default) =
                    initialization_plan.and_then(|plan| plan.scalar_default(&scalar.path))
                {
                    bytes =
                        aot_typed_default_bytes(default, storage_type_name, width, &scalar.path)?;
                }
            } else if let Some(default) =
                initialization_plan.and_then(|plan| plan.scalar_default(&scalar.path))
            {
                bytes = aot_typed_default_bytes(default, storage_type_name, width, &scalar.path)?;
            }
            let symbol = aot_storage_symbol(AotStorageSymbolKind::Scalar, &scalar.path, "");
            let data_id =
                define_standalone_storage_data(&mut module, &symbol, bytes, width as u64)?;
            registrations.push((
                data_id,
                0,
                storage_type_name.to_string(),
                hash_global_path(&scalar.path),
                0,
                matches!(storage_type_name, "u8" | "u16").then_some(1),
            ));
        }
        for collection in &layout.collections {
            let collection_len = usize::try_from(collection.capacity).map_err(|_| {
                format!(
                    "negative standalone AOT collection capacity for '{}'",
                    collection.path
                )
            })?;
            for field in &collection.fields {
                let element_count = collection_field_element_count(
                    collection,
                    field,
                    u64::try_from(collection_len).unwrap_or(u64::MAX),
                );
                let len = usize::try_from(element_count).map_err(|_| {
                    format!(
                        "standalone AOT field element count {} for '{}.{}' does not fit usize",
                        element_count, collection.path, field.field
                    )
                })?;
                let storage_type_name = field.storage_type_name();
                if let Some((data_id, offset)) = covered
                    .get(&(collection.path.clone(), field.field.clone()))
                    .copied()
                {
                    registrations.push((
                        data_id,
                        offset,
                        storage_type_name.to_string(),
                        hash_global_path(&collection.path),
                        hash_foreach_field_suffix(&field.field),
                        Some(i32::try_from(element_count).map_err(|_| {
                            format!(
                                "standalone AOT field element count {element_count} for '{}.{}' exceeds i32",
                                collection.path, field.field
                            )
                        })?),
                    ));
                    continue;
                }
                let width = storage_width(storage_type_name)?;
                let size = len.checked_mul(width).ok_or_else(|| {
                    format!(
                        "standalone AOT storage size overflow for '{}.{}'",
                        collection.path, field.field
                    )
                })?;
                let symbol =
                    aot_storage_symbol(AotStorageSymbolKind::Array, &collection.path, &field.field);
                let mut initial_bytes = vec![0; size];
                if let Some(default) = initialization_plan
                    .and_then(|plan| plan.collection_lane_default(&collection.path, &field.field))
                {
                    let value = aot_typed_default_bytes(
                        default,
                        storage_type_name,
                        width,
                        &format!("{}.{}", collection.path, field.field),
                    )?;
                    for element in initial_bytes.chunks_exact_mut(width) {
                        element.copy_from_slice(&value);
                    }
                }
                let data_id = define_standalone_storage_data(
                    &mut module,
                    &symbol,
                    initial_bytes,
                    width as u64,
                )?;
                registrations.push((
                    data_id,
                    0,
                    storage_type_name.to_string(),
                    hash_global_path(&collection.path),
                    hash_foreach_field_suffix(&field.field),
                    Some(i32::try_from(element_count).map_err(|_| {
                        format!(
                            "standalone AOT field element count {element_count} for '{}.{}' exceeds i32",
                            collection.path, field.field
                        )
                    })?),
                ));
            }
        }

        let mut entry_signature = module.make_signature();
        entry_signature.returns.push(AbiParam::new(types::I32));
        let entry_id = module
            .declare_function(entry_symbol, Linkage::Import, &entry_signature)
            .map_err(|error| format!("failed to declare standalone entry: {error}"))?;
        let exit_process_id = if exits_windows_process {
            let mut signature = module.make_signature();
            signature.params.push(AbiParam::new(types::I32));
            Some(
                module
                    .declare_function("ExitProcess", Linkage::Import, &signature)
                    .map_err(|error| format!("failed to declare ExitProcess: {error}"))?,
            )
        } else {
            None
        };
        let (clear_literals_id, upsert_literal_id) = if literal_registrations.is_empty() {
            (None, None)
        } else {
            let clear_signature = module.make_signature();
            let clear_id = module
                .declare_function(
                    "stasis_jit_clear_string_literal_table",
                    Linkage::Import,
                    &clear_signature,
                )
                .map_err(|error| format!("failed to declare literal-table reset: {error}"))?;
            let mut upsert_signature = module.make_signature();
            upsert_signature.params.push(AbiParam::new(types::I32));
            upsert_signature.params.push(AbiParam::new(pointer_type));
            let upsert_id = module
                .declare_function(
                    "stasis_jit_upsert_string_literal",
                    Linkage::Import,
                    &upsert_signature,
                )
                .map_err(|error| {
                    format!("failed to declare literal-table registration: {error}")
                })?;
            (Some(clear_id), Some(upsert_id))
        };
        let wrapper_symbol = "stasis_aot_standalone_entry".to_string();
        let wrapper_id = module
            .declare_function(&wrapper_symbol, Linkage::Export, &entry_signature)
            .map_err(|error| format!("failed to declare standalone wrapper: {error}"))?;

        let mut register_functions = BTreeMap::new();
        for (_, _, type_name, _, _, len) in &registrations {
            let lane = if type_name == "f32" {
                "f32"
            } else if type_name == "f64" {
                "f64"
            } else if type_name == "u8" {
                "u8"
            } else if type_name == "u16" {
                "u16"
            } else {
                "i32"
            };
            let key = (lane, len.is_some());
            if register_functions.contains_key(&key) {
                continue;
            }
            let symbol = if len.is_some() {
                format!("stasis_jit_register_global_{lane}_array")
            } else {
                format!("stasis_jit_register_global_{lane}_ptr")
            };
            let mut signature = module.make_signature();
            signature.params.push(AbiParam::new(types::I32));
            if len.is_some() {
                signature.params.push(AbiParam::new(types::I32));
            }
            signature.params.push(AbiParam::new(pointer_type));
            if len.is_some() {
                signature.params.push(AbiParam::new(types::I32));
            }
            let function_id = module
                .declare_function(&symbol, Linkage::Import, &signature)
                .map_err(|error| format!("failed to declare '{symbol}': {error}"))?;
            register_functions.insert(key, function_id);
        }

        let mut context = module.make_context();
        context.func.signature = entry_signature;
        let entry_ref = module.declare_func_in_func(entry_id, &mut context.func);
        let exit_process_ref =
            exit_process_id.map(|id| module.declare_func_in_func(id, &mut context.func));
        let clear_literals_ref =
            clear_literals_id.map(|id| module.declare_func_in_func(id, &mut context.func));
        let upsert_literal_ref =
            upsert_literal_id.map(|id| module.declare_func_in_func(id, &mut context.func));
        let register_refs: BTreeMap<_, _> = register_functions
            .into_iter()
            .map(|(key, id)| (key, module.declare_func_in_func(id, &mut context.func)))
            .collect();
        let registration_refs: Vec<_> = registrations
            .into_iter()
            .map(|(data_id, offset, type_name, path_hash, field_hash, len)| {
                (
                    module.declare_data_in_func(data_id, &mut context.func),
                    offset,
                    type_name,
                    path_hash,
                    field_hash,
                    len,
                )
            })
            .collect();
        let literal_registration_refs: Vec<_> = literal_registrations
            .into_iter()
            .map(|(data_id, id)| (module.declare_data_in_func(data_id, &mut context.func), id))
            .collect();
        let mut builder_context = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut context.func, &mut builder_context);
            let block = builder.create_block();
            builder.switch_to_block(block);
            builder.seal_block(block);
            if let (Some(clear_ref), Some(upsert_ref)) = (clear_literals_ref, upsert_literal_ref) {
                builder.ins().call(clear_ref, &[]);
                for (data, id) in literal_registration_refs {
                    let literal_id = builder.ins().iconst(types::I32, i64::from(id));
                    let pointer = builder.ins().global_value(pointer_type, data);
                    builder.ins().call(upsert_ref, &[literal_id, pointer]);
                }
            }
            for (data, offset, type_name, path_hash, field_hash, len) in registration_refs {
                let lane = if type_name == "f32" {
                    "f32"
                } else if type_name == "f64" {
                    "f64"
                } else if type_name == "u8" {
                    "u8"
                } else if type_name == "u16" {
                    "u16"
                } else {
                    "i32"
                };
                let function_ref = register_refs[&(lane, len.is_some())];
                let path = builder.ins().iconst(types::I32, i64::from(path_hash));
                let base = builder.ins().global_value(pointer_type, data);
                // A state block field registers at its offset inside the block.
                let pointer = if offset == 0 {
                    base
                } else {
                    builder.ins().iadd_imm(base, offset as i64)
                };
                if let Some(len) = len {
                    let field = builder.ins().iconst(types::I32, i64::from(field_hash));
                    let length = builder.ins().iconst(types::I32, i64::from(len));
                    builder
                        .ins()
                        .call(function_ref, &[path, field, pointer, length]);
                } else {
                    builder.ins().call(function_ref, &[path, pointer]);
                }
            }
            let call = builder.ins().call(entry_ref, &[]);
            let result = builder.inst_results(call)[0];
            if let Some(exit_process_ref) = exit_process_ref {
                builder.ins().call(exit_process_ref, &[result]);
            }
            builder.ins().return_(&[result]);
            builder.finalize();
        }
        module
            .define_function(wrapper_id, &mut context)
            .map_err(|error| format!("failed to define standalone wrapper: {error}"))?;
        module.clear_context(&mut context);
        let bytes = module
            .finish()
            .emit()
            .map_err(|error| format!("failed to emit standalone AOT storage object: {error}"))?;
        Ok(Some((bytes, wrapper_symbol)))
    }

    pub fn write_engine_bundle(
        &mut self,
        entrypoints: &EngineEntrypoints,
        output_dir: &Path,
    ) -> Result<AotEngineBundle, String> {
        fs::create_dir_all(output_dir).map_err(|error| {
            format!(
                "failed to create AOT engine bundle directory {}: {error}",
                output_dir.display()
            )
        })?;

        let mut object_paths_by_function: BTreeMap<String, PathBuf> = BTreeMap::new();
        let mut ambiguous_aliases = BTreeSet::new();
        let mut object_paths_by_function_id = BTreeMap::new();
        let mut manifest_rows: Vec<(FunctionId, String, String, String, String, u16, usize)> =
            Vec::new();
        for artifact in &self.artifacts {
            let function = self
                .compiler
                .functions()
                .iter()
                .find(|function| function.id == artifact.function_id)
                .ok_or_else(|| {
                    format!(
                        "function metadata missing for artifact function id {}",
                        artifact.function_id
                    )
                })?;
            let bytes = self
                .object_bytes
                .get(artifact.object_index as usize)
                .ok_or_else(|| {
                    format!(
                        "object bytes missing for function '{}' at object index {}",
                        function.name, artifact.object_index
                    )
                })?;
            let object_file_name = format!(
                "{}_fn{}_{}.{}",
                sanitize_file_token(&function.name),
                function.id,
                artifact.object_index,
                object_file_extension(&self.target)
            );
            let object_path = output_dir.join(&object_file_name);
            fs::write(&object_path, bytes).map_err(|error| {
                format!(
                    "failed to write object file {}: {error}",
                    object_path.display()
                )
            })?;
            object_paths_by_function_id.insert(function.id, object_path.clone());
            if function.name != "tick" || function.params.is_empty() {
                if object_paths_by_function.contains_key(&function.name) {
                    object_paths_by_function.remove(&function.name);
                    ambiguous_aliases.insert(function.name.clone());
                } else if !ambiguous_aliases.contains(&function.name) {
                    object_paths_by_function.insert(function.name.clone(), object_path);
                }
            }
            manifest_rows.push((
                function.id,
                function.symbol_id.to_string(),
                function.name.clone(),
                artifact.symbol_name.clone(),
                object_file_name,
                function.return_type,
                function.params.len(),
            ));
        }

        // Enforce required runtime entrypoints for engine integration.
        ensure_function_in_bundle(&object_paths_by_function, &entrypoints.tick)?;
        ensure_function_in_bundle(&object_paths_by_function, &entrypoints.render)?;
        if let Some(on_code_swap) = entrypoints.on_code_swap.as_ref() {
            ensure_function_in_bundle(&object_paths_by_function, on_code_swap)?;
        }

        let manifest_path = output_dir.join("engine_bundle_manifest.json");
        let replay_compatibility = self
            .program_snapshot
            .as_ref()
            .map(ProgramSnapshot::replay_compatibility);
        let empty_transition_analysis = HotRenderTransitionAnalysis {
            validity: HotRenderTransitionAnalysisValidity::Complete,
            unknown_causes: Vec::new(),
            pair_count: Some(0),
            published_pair_count: 0,
            omitted_pair_count: Some(0),
            pair_limit: 4096,
            max_pair_weight: 1_000_000_000,
        };
        let manifest = build_engine_bundle_manifest(
            self.optimization_profile,
            entrypoints,
            &manifest_rows,
            &self.string_literals,
            &self.collection_max_lengths,
            replay_compatibility.as_ref(),
            self.program_snapshot
                .as_ref()
                .map_or(&[], |snapshot| snapshot.hot_render_images()),
            self.program_snapshot
                .as_ref()
                .map_or(&[], |snapshot| snapshot.hot_render_transitions()),
            self.program_snapshot
                .as_ref()
                .map_or(&empty_transition_analysis, |snapshot| {
                    snapshot.hot_render_transition_analysis()
                }),
        )?;
        let exports = crate::host_exports::HostExports::from_compiler(&self.compiler);
        let export_json = serde_json::to_string(&exports).map_err(|error| error.to_string())?;
        let manifest =
            manifest.replacen('{', &format!("{{\n  \"host_exports\": {export_json},"), 1);
        fs::write(output_dir.join("stasis_host_exports.h"), exports.header()?)
            .map_err(|error| error.to_string())?;
        fs::write(&manifest_path, manifest).map_err(|error| {
            format!(
                "failed to write engine bundle manifest {}: {error}",
                manifest_path.display()
            )
        })?;

        if let Some(snapshot) = self.program_snapshot.as_mut() {
            let paths = self
                .artifacts
                .iter()
                .filter_map(|artifact| {
                    let function = self
                        .compiler
                        .functions()
                        .iter()
                        .find(|function| function.id == artifact.function_id)?;
                    let path = object_paths_by_function_id.get(&function.id)?;
                    Some((artifact.function_id, path.display().to_string()))
                })
                .collect();
            snapshot.set_artifact_paths(&paths);
        }
        Ok(AotEngineBundle {
            output_dir: output_dir.to_path_buf(),
            manifest_path,
            object_paths_by_function,
            object_paths_by_function_id,
            optimization_profile: self.optimization_profile,
        })
    }

    pub fn write_object_files(
        &mut self,
        output_dir: &Path,
    ) -> Result<BTreeMap<String, (String, PathBuf)>, String> {
        let canonical = self.write_object_files_by_id(output_dir)?;
        let mut aliases = BTreeMap::new();
        for function in self.compiler.functions() {
            let Some(artifact) = canonical.get(&function.id) else {
                continue;
            };
            if aliases
                .insert(function.name.clone(), artifact.clone())
                .is_some()
            {
                return Err(format!(
                    "AOT name alias '{}' is ambiguous; use canonical FnId",
                    function.name
                ));
            }
        }
        Ok(aliases)
    }

    pub fn write_object_files_by_id(
        &mut self,
        output_dir: &Path,
    ) -> Result<BTreeMap<FunctionId, (String, PathBuf)>, String> {
        fs::create_dir_all(output_dir).map_err(|error| {
            format!(
                "failed to create AOT object output directory {}: {error}",
                output_dir.display()
            )
        })?;

        let mut out = BTreeMap::new();
        for artifact in &self.artifacts {
            let function = self
                .compiler
                .functions()
                .iter()
                .find(|function| function.id == artifact.function_id)
                .ok_or_else(|| {
                    format!(
                        "function metadata missing for artifact function id {}",
                        artifact.function_id
                    )
                })?;
            let bytes = self
                .object_bytes
                .get(artifact.object_index as usize)
                .ok_or_else(|| {
                    format!(
                        "object bytes missing for function '{}' at object index {}",
                        function.name, artifact.object_index
                    )
                })?;

            let object_file_name = format!(
                "{}_fn{}_{}.{}",
                sanitize_file_token(&function.name),
                function.id,
                artifact.object_index,
                object_file_extension(&self.target)
            );
            let object_path = output_dir.join(object_file_name);
            fs::write(&object_path, bytes).map_err(|error| {
                format!(
                    "failed to write object file {}: {error}",
                    object_path.display()
                )
            })?;
            out.insert(function.id, (artifact.symbol_name.clone(), object_path));
        }
        if let Some(snapshot) = self.program_snapshot.as_mut() {
            let paths = self
                .artifacts
                .iter()
                .filter_map(|artifact| {
                    let function = self
                        .compiler
                        .functions()
                        .iter()
                        .find(|function| function.id == artifact.function_id)?;
                    let (_, path) = out.get(&function.id)?;
                    Some((artifact.function_id, path.display().to_string()))
                })
                .collect();
            snapshot.set_artifact_paths(&paths);
        }
        Ok(out)
    }
}

fn compact_active_artifact_storage(artifacts: &mut [AotArtifact], object_bytes: &mut Vec<Vec<u8>>) {
    let mut remapped_indices: BTreeMap<u32, u32> = BTreeMap::new();
    let mut compacted: Vec<Vec<u8>> = Vec::with_capacity(artifacts.len());
    for artifact in artifacts {
        let original_index = artifact.object_index;
        let next_index = if let Some(index) = remapped_indices.get(&original_index).copied() {
            index
        } else {
            let Some(bytes) = object_bytes.get(original_index as usize).cloned() else {
                continue;
            };
            let index = u32::try_from(compacted.len()).unwrap_or(u32::MAX);
            compacted.push(bytes);
            remapped_indices.insert(original_index, index);
            index
        };
        artifact.object_index = next_index;
    }
    *object_bytes = compacted;
}

fn object_file_extension(target: &stasis_jit::AotTarget) -> &'static str {
    if matches!(target, stasis_jit::AotTarget::Native) && cfg!(windows) {
        "obj"
    } else {
        "o"
    }
}

fn aot_scalar_lane(type_id: TypeId, type_table: &TypeTable) -> Option<&'static str> {
    if type_table.unsigned_integer_bits(type_id) == Some(8) {
        Some("u8")
    } else if type_table.unsigned_integer_bits(type_id) == Some(16) {
        Some("u16")
    } else if is_i32_abi_compatible_type(type_id, type_table) {
        Some("i32")
    } else if type_id == TYPE_ID_F32 {
        Some("f32")
    } else if type_id == TYPE_ID_F64 {
        Some("f64")
    } else {
        None
    }
}

fn aot_array_lane(
    path: &str,
    type_id: TypeId,
    global_path_types: &GlobalPathTypeMap,
    type_table: &TypeTable,
) -> Option<&'static str> {
    let text_storage = global_path_types
        .get(path)
        .and_then(|global_type| type_table.type_info(*global_type))
        .is_some_and(|info| {
            matches!(
                info.category,
                TypeCategory::AsciiFixed | TypeCategory::Utf8Fixed
            )
        });
    if text_storage || path == "gfx_cmd_u8" {
        Some("u8")
    } else {
        aot_scalar_lane(type_id, type_table)
    }
}

fn define_standalone_storage_data(
    module: &mut ObjectModule,
    symbol: &str,
    bytes: Vec<u8>,
    alignment: u64,
) -> Result<DataId, String> {
    let data_id = module
        .declare_data(symbol, Linkage::Export, true, false)
        .map_err(|error| format!("failed to declare standalone storage '{symbol}': {error}"))?;
    let mut description = DataDescription::new();
    description.define(bytes.into_boxed_slice());
    description.set_align(alignment);
    module
        .define_data(data_id, &description)
        .map_err(|error| format!("failed to define standalone storage '{symbol}': {error}"))?;
    Ok(data_id)
}

/// A state block's initial bytes, with each default encoded as AOT storage
/// encodes it (`aot_typed_default_bytes`, by the field's storage type name).
pub(crate) fn aot_state_block_bytes(
    plan: &crate::backend::state_blocks::InstanceBlockPlan,
    layout: &StateLayout,
    initialization: Option<&crate::backend::state_initialization::StateInitializationPlan>,
) -> Result<Vec<u8>, String> {
    use crate::backend::state_blocks::LeafDefault;
    let Some(initialization) = initialization else {
        return Ok(vec![0; plan.bytes]);
    };
    let storage_names: BTreeMap<(String, String), &str> = layout
        .scalars
        .iter()
        .map(|scalar| {
            (
                (scalar.path.clone(), String::new()),
                scalar.storage_type_name(),
            )
        })
        .chain(layout.collections.iter().flat_map(|collection| {
            collection.fields.iter().map(|field| {
                (
                    (collection.path.clone(), field.field.clone()),
                    field.storage_type_name(),
                )
            })
        }))
        .collect();
    plan.initial_bytes(initialization, |leaf, default, described| {
        let key = match &leaf.default {
            LeafDefault::Scalar(path) => (path.clone(), String::new()),
            LeafDefault::Lane { collection, field } => (collection.clone(), field.clone()),
        };
        let storage_type_name = storage_names
            .get(&key)
            .ok_or_else(|| format!("state block field '{described}' has no storage type"))?;
        aot_typed_default_bytes(default, storage_type_name, leaf.width, described)
    })
}

fn aot_typed_default_bytes(
    default: &TypedScalarDefault,
    storage_type_name: &str,
    expected_width: usize,
    path: &str,
) -> Result<Vec<u8>, String> {
    let expected_kind = match storage_type_name {
        "bool" => ScalarStorageKind::Bool,
        "i32" => ScalarStorageKind::I32,
        "u8" => ScalarStorageKind::U8,
        "u16" => ScalarStorageKind::U16,
        "u32" => ScalarStorageKind::U32,
        "f32" => ScalarStorageKind::F32,
        "f64" => ScalarStorageKind::F64,
        other => {
            return Err(format!(
                "standalone AOT default for '{path}' has unsupported storage type '{other}'"
            ))
        }
    };
    if default.storage_kind != expected_kind {
        return Err(format!(
            "standalone AOT default for '{path}' has storage kind {:?}, expected {:?}",
            default.storage_kind, expected_kind
        ));
    }
    let mut bytes = default.to_le_bytes();
    if bytes.len() != expected_kind.byte_width()
        || default.byte_width() != expected_kind.byte_width()
    {
        return Err(format!(
            "standalone AOT default for '{path}' has inconsistent scalar encoding width {}",
            bytes.len()
        ));
    }
    if default.storage_kind == ScalarStorageKind::Bool && expected_width == 4 && bytes.len() == 1 {
        bytes.resize(4, 0);
    }
    if bytes.len() != expected_width {
        return Err(format!(
            "standalone AOT default for '{path}' has width {}, expected {expected_width}",
            bytes.len()
        ));
    }
    Ok(bytes)
}

/// Points every field a state block covers at `block symbol + offset`.
fn bind_aot_fields_to_blocks(
    bindings: &mut DirectStorageBindings,
    plans: &[crate::backend::state_blocks::InstanceBlockPlan],
) -> Result<(), String> {
    use crate::backend::state_blocks::LeafDefault;
    for (default, plan, offset) in crate::backend::state_blocks::block_binding_keys(plans) {
        let binding = DirectStorageBinding::SymbolOffset(plan.symbol(), offset);
        match default {
            LeafDefault::Scalar(path) => {
                let slot = bindings.scalars.get_mut(&path).ok_or_else(|| {
                    format!(
                        "state block for '{}' has no storage for '{path}'",
                        plan.path
                    )
                })?;
                *slot = binding;
            }
            LeafDefault::Lane { collection, field } => {
                let lane = bindings
                    .arrays
                    .get_mut(&(collection.clone(), field.clone()))
                    .ok_or_else(|| {
                        format!(
                            "state block for '{}' has no storage for '{collection}.{field}'",
                            plan.path
                        )
                    })?;
                lane.slot = binding;
            }
        }
    }
    Ok(())
}

fn build_aot_direct_storage_bindings(
    global_path_types: &GlobalPathTypeMap,
    collection_infos: &CollectionInfoMap,
    typed_collection_descriptors: &TypedCollectionInfoMap,
    type_table: &TypeTable,
) -> Result<DirectStorageBindings, String> {
    let mut bindings = DirectStorageBindings::default();
    let mut claimed_symbols = BTreeMap::new();
    for (path, type_id) in global_path_types {
        if collection_infos.contains_key(path) {
            continue;
        }
        if type_table
            .type_info(*type_id)
            .is_some_and(|info| info.category == TypeCategory::Named)
            && !is_named_scalar_state_path(path, *type_id, global_path_types, type_table)
        {
            continue;
        }
        if aot_scalar_lane(*type_id, type_table).is_some() {
            let symbol = aot_storage_symbol(AotStorageSymbolKind::Scalar, path, "");
            claim_aot_storage_symbol(
                &mut claimed_symbols,
                &symbol,
                &format!("scalar path '{path}'"),
            )?;
            bindings
                .scalars
                .insert(path.clone(), DirectStorageBinding::Symbol(symbol));
        }
    }
    for (path, info) in collection_infos {
        if is_nested_fixed_array_collection_path(path, collection_infos, type_table) {
            continue;
        }
        if let Some(type_id) = info.element_type {
            let lane =
                aot_array_lane(path, type_id, global_path_types, type_table).ok_or_else(|| {
                    format!("unsupported AOT direct storage element type {type_id} for '{path}'")
                })?;
            let symbol = aot_storage_symbol(AotStorageSymbolKind::Array, path, "");
            claim_aot_storage_symbol(
                &mut claimed_symbols,
                &symbol,
                &format!("array path '{path}'"),
            )?;
            bindings.arrays.insert(
                (path.clone(), String::new()),
                crate::backend::emit::DirectArrayStorageBinding {
                    slot: DirectStorageBinding::Symbol(symbol),
                    storage_bytes: aot_lane_bytes(lane),
                    static_len: Some(info.len as usize),
                },
            );
        }
        for (field, type_id) in &info.field_types {
            let (lane_type, lane_len) = fixed_array_lane_type_and_len(type_table, *type_id)
                .map(|(element_type, inner_len)| {
                    (element_type, info.len.checked_mul(inner_len).unwrap_or(-1))
                })
                .unwrap_or((*type_id, info.len));
            if lane_len < 0 {
                return Err(format!(
                    "AOT nested array lane capacity overflow for '{path}.{field}'"
                ));
            }
            let lane = aot_array_lane(path, lane_type, global_path_types, type_table).ok_or_else(
                || {
                    format!(
                        "unsupported AOT direct storage field type {type_id} for '{path}.{field}'"
                    )
                },
            )?;
            let symbol = aot_storage_symbol(AotStorageSymbolKind::Array, path, field);
            claim_aot_storage_symbol(
                &mut claimed_symbols,
                &symbol,
                &format!("array lane '{path}.{field}'"),
            )?;
            bindings.arrays.insert(
                (path.clone(), field.clone()),
                crate::backend::emit::DirectArrayStorageBinding {
                    slot: DirectStorageBinding::Symbol(symbol),
                    storage_bytes: aot_lane_bytes(lane),
                    static_len: Some(lane_len as usize),
                },
            );
        }
    }
    for (path, descriptor) in typed_collection_descriptors {
        for lane in &descriptor.lanes {
            let lane_path = format!("{path}.{}", lane.name);
            let semantic_lane = format!("typed collection lane '{lane_path}'");
            if matches!(lane.name.as_str(), "count" | "head" | "next_order") {
                let symbol = aot_storage_symbol(AotStorageSymbolKind::Scalar, &lane_path, "");
                claim_aot_storage_symbol(&mut claimed_symbols, &symbol, &semantic_lane)?;
                if bindings.scalars.contains_key(&lane_path) {
                    return Err(format!(
                        "AOT direct storage scalar binding collision for '{lane_path}'"
                    ));
                }
                bindings
                    .scalars
                    .insert(lane_path, DirectStorageBinding::Symbol(symbol));
            } else {
                let lane_name = aot_array_lane(path, lane.type_id, global_path_types, type_table)
                    .ok_or_else(|| {
                    format!(
                        "unsupported AOT direct storage lane type {} for '{lane_path}'",
                        lane.type_id
                    )
                })?;
                let length = usize::try_from(lane.element_count).map_err(|_| {
                    format!(
                        "typed collection '{path}' lane '{}' element count {} does not fit usize",
                        lane.name, lane.element_count
                    )
                })?;
                let symbol = aot_storage_symbol(AotStorageSymbolKind::Array, path, &lane.name);
                claim_aot_storage_symbol(&mut claimed_symbols, &symbol, &semantic_lane)?;
                let key = (path.clone(), lane.name.clone());
                if bindings.arrays.contains_key(&key) {
                    return Err(format!(
                        "AOT direct storage array binding collision for '{}.{}'",
                        key.0, key.1
                    ));
                }
                bindings.arrays.insert(
                    key,
                    crate::backend::emit::DirectArrayStorageBinding {
                        slot: DirectStorageBinding::Symbol(symbol),
                        storage_bytes: aot_lane_bytes(lane_name),
                        static_len: Some(length),
                    },
                );
            }
        }
    }
    Ok(bindings)
}

fn claim_aot_storage_symbol(
    claimed_symbols: &mut BTreeMap<String, String>,
    symbol: &str,
    semantic_lane: &str,
) -> Result<(), String> {
    if let Some(previous_lane) = claimed_symbols.get(symbol) {
        if previous_lane != semantic_lane {
            return Err(format!(
                "AOT direct storage symbol collision for '{symbol}': semantic lanes '{previous_lane}' and '{semantic_lane}'"
            ));
        }
    } else {
        claimed_symbols.insert(symbol.to_string(), semantic_lane.to_string());
    }
    Ok(())
}

fn aot_lane_bytes(lane: &str) -> u8 {
    match lane {
        "u8" => 1,
        "u16" => 2,
        "f64" => 8,
        _ => 4,
    }
}

/// x86-64 instruction-set features every AOT build may use, and therefore
/// requires of the CPU it runs on. SSE4.1 (Intel 2008, AMD 2011) provides the
/// float rounding instructions. Nothing newer is enabled, so a release does
/// not depend on what the build machine happens to support.
pub(crate) const AOT_X86_64_FEATURES: &[&str] = &["has_sse3", "has_ssse3", "has_sse41"];

/// The Cranelift target for AOT code. x86-64 gets the fixed feature set above,
/// whether it is this machine's architecture or a cross target; other
/// architectures keep their baseline (or, for a native build, what Cranelift
/// detects, which on ARM64 is ABI details and not optional instructions).
fn aot_isa_builder(
    target: &stasis_jit::AotTarget,
) -> Result<cranelift_codegen::isa::Builder, String> {
    let triple = match target.object_triple() {
        Some(triple_text) => Triple::from_str(triple_text)
            .map_err(|error| format!("failed to parse AOT target triple {triple_text}: {error}"))?,
        None => Triple::host(),
    };
    if triple.architecture != target_lexicon::Architecture::X86_64 {
        if target.object_triple().is_none() {
            return cranelift_native::builder()
                .map_err(|error| format!("failed to construct native ISA builder: {error}"));
        }
        let triple_display = triple.to_string();
        return cranelift_codegen::isa::lookup(triple).map_err(|error| {
            format!("failed to construct ISA builder for {triple_display}: {error}")
        });
    }
    let triple_display = triple.to_string();
    let mut builder = cranelift_codegen::isa::lookup(triple).map_err(|error| {
        format!("failed to construct ISA builder for {triple_display}: {error}")
    })?;
    for feature in AOT_X86_64_FEATURES {
        builder
            .enable(feature)
            .map_err(|error| format!("failed to enable x86-64 feature {feature}: {error}"))?;
    }
    Ok(builder)
}

fn compile_function_to_object_bytes(
    meta: &FunctionMeta,
    hir: &FunctionHIR,
    symbol: &str,
    optimization_profile: AotOptimizationProfile,
    call_signatures: &CallSignatureMap,
    type_table: &mut TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    referenced_string_literals: &mut BTreeMap<i32, String>,
    target: &stasis_jit::AotTarget,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    data_flow_summary: Option<&crate::data_flow::FunctionDataFlowSummary>,
    inline_bodies: &crate::ir::inline::InlineBodies,
    expanded_functions: &mut BTreeSet<FunctionId>,
    direct_storage: &DirectStorageBindings,
    profile_instrumentation: bool,
) -> Result<Vec<u8>, String> {
    let mut flag_builder = settings::builder();
    flag_builder
        .set("opt_level", optimization_profile.as_cranelift_opt_level())
        .map_err(|error| format!("failed to configure Cranelift opt level: {error}"))?;
    if target.requires_position_independent_code() {
        flag_builder
            .set("is_pic", "true")
            .map_err(|error| format!("failed to configure position-independent AOT: {error}"))?;
    }
    let flags = settings::Flags::new(flag_builder);
    let isa_builder = aot_isa_builder(target)?;
    let isa = isa_builder
        .finish(flags)
        .map_err(|error| format!("failed to finalize native ISA: {error}"))?;

    let builder = ObjectBuilder::new(
        isa,
        "stasis_aot_module".to_string(),
        default_libcall_names(),
    )
    .map_err(|error| format!("failed to construct object builder: {error}"))?;
    compile_function_with_module(
        ObjectModule::new(builder),
        meta,
        hir,
        symbol,
        RuntimeHelperLinkage::Imported,
        SharedCompileBackendMode::AotDirect,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        data_flow_summary,
        Some(inline_bodies),
        Some(expanded_functions),
        Some(direct_storage),
        None,
        false,
        profile_instrumentation,
        |statement| {
            record_string_literals_in_stmt(statement, constant_values, referenced_string_literals)
        },
        |_meta, _func| {
            #[cfg(test)]
            maybe_invoke_clif_dump_hook(_meta, _func);
        },
        |mut module, function_id, mut context| {
            module
                .define_function(function_id, &mut context)
                .map_err(|error| {
                    format!(
                        "failed to define AOT function {symbol} ({name}): {error:?}",
                        name = meta.name
                    )
                })?;
            module.clear_context(&mut context);
            module
                .finish()
                .emit()
                .map_err(|error| format!("failed to emit AOT object bytes: {error}"))
        },
    )
}

#[cfg(test)]
type ClifDumpHook =
    Box<dyn Fn(&FunctionMeta, &cranelift_codegen::ir::Function) + Send + Sync + 'static>;

#[cfg(test)]
static CLIF_DUMP_HOOK: OnceLock<Mutex<Option<ClifDumpHook>>> = OnceLock::new();

#[cfg(test)]
static CLIF_CAPTURE_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
#[path = "aot/simd_characterization.rs"]
mod simd_characterization;

#[cfg(test)]
fn clif_dump_hook() -> &'static Mutex<Option<ClifDumpHook>> {
    CLIF_DUMP_HOOK.get_or_init(|| Mutex::new(None))
}

#[cfg(test)]
fn set_clif_dump_hook(hook: Option<ClifDumpHook>) {
    *clif_dump_hook().lock().expect("lock clif dump hook") = hook;
}

#[cfg(test)]
fn maybe_invoke_clif_dump_hook(meta: &FunctionMeta, func: &cranelift_codegen::ir::Function) {
    let guard = clif_dump_hook().lock().expect("lock clif dump hook");
    let Some(hook) = guard.as_ref() else {
        return;
    };
    hook(meta, func);
}

fn record_string_literal(out: &mut BTreeMap<i32, String>, value: &str) -> Result<(), String> {
    let id = hash_string_literal(value);
    if let Some(existing) = out.get(&id) {
        if existing != value {
            return Err(format!(
                "string literal hash collision for id={id}: existing={existing:?} new={value:?}"
            ));
        }
        return Ok(());
    }
    out.insert(id, value.to_string());
    Ok(())
}

fn collect_fixed_collection_max_lengths(
    global_path_types: &GlobalPathTypeMap,
    type_table: &TypeTable,
) -> Result<BTreeMap<String, i32>, String> {
    let mut out: BTreeMap<String, i32> = BTreeMap::new();
    for (path, type_id) in global_path_types {
        let Some(type_info) = type_table.type_info(*type_id) else {
            continue;
        };
        match type_info.category {
            TypeCategory::AsciiFixed | TypeCategory::Utf8Fixed => {
                let Some(payload_bytes) = type_info.layout.payload_size_bytes else {
                    continue;
                };
                let max_length = i32::try_from(payload_bytes).map_err(|_| {
                    format!(
                        "collection max_length overflow for '{}' (payload bytes {})",
                        path, payload_bytes
                    )
                })?;
                out.insert(path.clone(), max_length);
            }
            TypeCategory::ArrayFixed => {
                let Some(max_length) = type_table.fixed_collection_len(*type_id) else {
                    continue;
                };
                out.insert(path.clone(), max_length);
            }
            _ => {}
        }
    }
    Ok(out)
}

fn record_string_literals_in_assign_target(
    target: &AssignTarget,
    constant_values: &ConstantValueMap,
    out: &mut BTreeMap<i32, String>,
) -> Result<(), String> {
    match target {
        AssignTarget::Local(_) | AssignTarget::GlobalPath(_) => Ok(()),
        AssignTarget::IndexedPath {
            index,
            nested_index,
            ..
        } => {
            record_string_literals_in_expr(index, constant_values, out)?;
            if let Some(nested_index) = nested_index {
                record_string_literals_in_expr(nested_index, constant_values, out)?;
            }
            Ok(())
        }
    }
}

fn record_string_literals_in_condition(
    condition: &SimpleCondition,
    constant_values: &ConstantValueMap,
    out: &mut BTreeMap<i32, String>,
) -> Result<(), String> {
    match condition {
        SimpleCondition::Comparison { lhs, rhs, .. } => {
            record_string_literals_in_expr(lhs, constant_values, out)?;
            record_string_literals_in_expr(rhs, constant_values, out)?;
            Ok(())
        }
        SimpleCondition::Expr(expr) => record_string_literals_in_expr(expr, constant_values, out),
        SimpleCondition::And(lhs, rhs) | SimpleCondition::Or(lhs, rhs) => {
            record_string_literals_in_condition(lhs, constant_values, out)?;
            record_string_literals_in_condition(rhs, constant_values, out)?;
            Ok(())
        }
        SimpleCondition::Not(inner) => {
            record_string_literals_in_condition(inner, constant_values, out)
        }
    }
}

fn record_string_literals_in_expr(
    expression: &SimpleExpr,
    constant_values: &ConstantValueMap,
    out: &mut BTreeMap<i32, String>,
) -> Result<(), String> {
    match expression {
        SimpleExpr::DefaultValue(_)
        | SimpleExpr::Int(_)
        | SimpleExpr::Float(_)
        | SimpleExpr::Bool(_) => Ok(()),
        SimpleExpr::ResolvedConstant {
            value: ResolvedConstantValue::Scalar { .. },
            ..
        } => Ok(()),
        SimpleExpr::ResolvedConstant {
            value: ResolvedConstantValue::String(value),
            ..
        } => record_string_literal(out, value),
        SimpleExpr::ResolvedConstant {
            value: ResolvedConstantValue::AssetPaths(paths),
            ..
        } => {
            for path in paths.iter() {
                record_string_literal(out, path)?;
            }
            Ok(())
        }
        SimpleExpr::Identifier(name) => match constant_values.get(name) {
            Some(ConstantValue::String { value, .. }) => record_string_literal(out, value),
            _ => Ok(()),
        },
        SimpleExpr::StringLiteral(value) => record_string_literal(out, value),
        SimpleExpr::Condition(condition) => {
            record_string_literals_in_condition(condition, constant_values, out)
        }
        SimpleExpr::IndexedPath {
            index,
            nested_index,
            ..
        } => {
            record_string_literals_in_expr(index, constant_values, out)?;
            if let Some(nested_index) = nested_index {
                record_string_literals_in_expr(nested_index, constant_values, out)?;
            }
            Ok(())
        }
        SimpleExpr::Call { args, .. } => {
            for arg in args {
                record_string_literals_in_expr(arg, constant_values, out)?;
            }
            Ok(())
        }
        SimpleExpr::Unary { operand, .. } => {
            record_string_literals_in_expr(operand, constant_values, out)
        }
        SimpleExpr::Binary { lhs, rhs, .. } => {
            record_string_literals_in_expr(lhs, constant_values, out)?;
            record_string_literals_in_expr(rhs, constant_values, out)?;
            Ok(())
        }
    }
}

fn record_string_literals_in_stmt(
    statement: &SimpleStmt,
    constant_values: &ConstantValueMap,
    out: &mut BTreeMap<i32, String>,
) -> Result<(), String> {
    match statement {
        SimpleStmt::Noop | SimpleStmt::Continue | SimpleStmt::ReturnVoid => Ok(()),
        SimpleStmt::Let { expression, .. } => {
            record_string_literals_in_expr(expression, constant_values, out)
        }
        SimpleStmt::Assign {
            target, expression, ..
        } => {
            record_string_literals_in_assign_target(target, constant_values, out)?;
            record_string_literals_in_expr(expression, constant_values, out)?;
            Ok(())
        }
        SimpleStmt::Convert { target, source, .. } => {
            record_string_literals_in_assign_target(target, constant_values, out)?;
            record_string_literals_in_expr(source, constant_values, out)?;
            Ok(())
        }
        SimpleStmt::If {
            condition,
            then_statements,
            else_statements,
        } => {
            record_string_literals_in_condition(condition, constant_values, out)?;
            for stmt in then_statements {
                record_string_literals_in_stmt(stmt, constant_values, out)?;
            }
            if let Some(else_statements) = else_statements {
                for stmt in else_statements {
                    record_string_literals_in_stmt(stmt, constant_values, out)?;
                }
            }
            Ok(())
        }
        SimpleStmt::For {
            init,
            condition,
            step,
            body_statements,
        } => {
            record_string_literals_in_stmt(init, constant_values, out)?;
            record_string_literals_in_condition(condition, constant_values, out)?;
            record_string_literals_in_stmt(step, constant_values, out)?;
            for stmt in body_statements {
                record_string_literals_in_stmt(stmt, constant_values, out)?;
            }
            Ok(())
        }
        SimpleStmt::Foreach {
            body_statements, ..
        } => {
            for stmt in body_statements {
                record_string_literals_in_stmt(stmt, constant_values, out)?;
            }
            Ok(())
        }
        SimpleStmt::Expr(expression) | SimpleStmt::Return(expression) => {
            record_string_literals_in_expr(expression, constant_values, out)
        }
    }
}

fn ensure_function_in_bundle(
    object_paths_by_function: &BTreeMap<String, PathBuf>,
    function_name: &str,
) -> Result<(), String> {
    if object_paths_by_function.contains_key(function_name) {
        Ok(())
    } else {
        Err(format!(
            "required engine entrypoint '{}' missing from AOT bundle",
            function_name
        ))
    }
}

fn sanitize_file_token(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "fn".to_string()
    } else {
        out
    }
}

fn json_escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn build_engine_bundle_manifest(
    optimization_profile: AotOptimizationProfile,
    entrypoints: &EngineEntrypoints,
    rows: &[(FunctionId, String, String, String, String, u16, usize)],
    string_literals: &BTreeMap<i32, String>,
    collection_max_lengths: &BTreeMap<String, i32>,
    replay_compatibility: Option<&ProgramReplayCompatibility>,
    hot_render_images: &[HotRenderImageMetadata],
    hot_render_transitions: &[HotRenderTransitionMetadata],
    hot_render_transition_analysis: &HotRenderTransitionAnalysis,
) -> Result<String, String> {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&format!(
        "  \"optimization_profile\": \"{}\",\n",
        optimization_profile.as_str()
    ));
    let reset_rows = rows
        .iter()
        .filter(|(_, _, name, _, _, _, _)| name == "gfx_cmd_construction_reset")
        .collect::<Vec<_>>();
    let finish_rows = rows
        .iter()
        .filter(|(_, _, name, _, _, _, _)| name == "gfx_cmd_construction_finish")
        .collect::<Vec<_>>();
    if reset_rows.len() != finish_rows.len() {
        return Err(
            "AOT render construction lifecycle requires both reset and finish helpers".to_string(),
        );
    }
    if reset_rows.len() > 1 {
        return Err(
            "AOT render construction lifecycle requires exactly one reset and finish helper"
                .to_string(),
        );
    }
    if let Some((_, _, _, _, _, return_type, parameter_count)) = reset_rows.first() {
        if *return_type != 0 || *parameter_count != 0 {
            return Err("AOT gfx_cmd_construction_reset must have signature void()".to_string());
        }
    }
    if let Some((_, _, _, _, _, return_type, parameter_count)) = finish_rows.first() {
        if *return_type != 1 || *parameter_count != 1 {
            return Err("AOT gfx_cmd_construction_finish must have signature i32(i32)".to_string());
        }
    }
    let lifecycle_version = if reset_rows.is_empty() { 0 } else { 1 };
    out.push_str(&format!(
        "  \"render_construction_lifecycle_version\": {lifecycle_version},\n"
    ));
    out.push_str("  \"entrypoints\": {\n");
    out.push_str(&format!(
        "    \"tick\": \"{}\",\n",
        json_escape(&entrypoints.tick)
    ));
    out.push_str(&format!(
        "    \"render\": \"{}\"",
        json_escape(&entrypoints.render)
    ));
    if let Some(on_code_swap) = entrypoints.on_code_swap.as_ref() {
        out.push_str(&format!(
            ",\n    \"on_code_swap\": \"{}\"\n",
            json_escape(on_code_swap)
        ));
    } else {
        out.push('\n');
    }
    out.push_str("  },\n");
    out.push_str("  \"functions\": [\n");
    for (
        index,
        (function_id, symbol_id, name, symbol, object_file, return_type, parameter_count),
    ) in rows.iter().enumerate()
    {
        let comma = if index + 1 < rows.len() { "," } else { "" };
        out.push_str(&format!(
            "    {{\"function_id\":{},\"symbol_id\":\"{}\",\"name\":\"{}\",\"symbol\":\"{}\",\"object\":\"{}\",\"return_type\":{},\"parameter_count\":{}}}{}\n",
            function_id,
            json_escape(symbol_id),
            json_escape(name),
            json_escape(symbol),
            json_escape(object_file),
            return_type,
            parameter_count,
            comma
        ));
    }
    out.push_str("  ],\n");
    out.push_str("  \"string_literals\": [\n");
    let literals_len = string_literals.len();
    for (index, (id, value)) in string_literals.iter().enumerate() {
        let comma = if index + 1 < literals_len { "," } else { "" };
        out.push_str(&format!(
            "    {{\"id\":{},\"value\":\"{}\"}}{}\n",
            id,
            json_escape(value),
            comma
        ));
    }
    out.push_str("  ],\n");
    out.push_str("  \"collection_max_lengths\": [\n");
    let collections_len = collection_max_lengths.len();
    for (index, (path, max_length)) in collection_max_lengths.iter().enumerate() {
        let comma = if index + 1 < collections_len { "," } else { "" };
        out.push_str(&format!(
            "    {{\"path\":\"{}\",\"max_length\":{}}}{}\n",
            json_escape(path),
            max_length,
            comma
        ));
    }
    out.push_str("  ],\n");
    out.push_str("  \"replay_compatibility\": ");
    out.push_str(
        &serde_json::to_string(&replay_compatibility)
            .expect("replay compatibility contains only serializable compiler values"),
    );
    out.push_str(",\n");
    out.push_str(&format!(
        "  \"hot_render_metadata_version\": {},\n",
        crate::backend::hot_render::HOT_RENDER_METADATA_VERSION
    ));
    out.push_str("  \"hot_render_images\": ");
    out.push_str(
        &serde_json::to_string(hot_render_images)
            .expect("hot-render metadata contains only serializable compiler values"),
    );
    out.push_str(",\n  \"hot_render_transitions\": ");
    out.push_str(
        &serde_json::to_string(hot_render_transitions)
            .expect("hot-render transitions contain only serializable compiler values"),
    );
    out.push_str(",\n  \"hot_render_transition_analysis\": ");
    out.push_str(
        &serde_json::to_string(hot_render_transition_analysis)
            .expect("hot-render transition analysis is serializable"),
    );
    out.push('\n');
    out.push_str("}\n");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::types::TYPE_ID_VOID;

    fn manifest_for_lifecycle_rows(
        rows: &[(FunctionId, String, String, String, String, u16, usize)],
    ) -> Result<String, String> {
        build_engine_bundle_manifest(
            AotOptimizationProfile::None,
            &EngineEntrypoints::default(),
            rows,
            &BTreeMap::new(),
            &BTreeMap::new(),
            None,
            &[],
            &[],
            &HotRenderTransitionAnalysis {
                validity: HotRenderTransitionAnalysisValidity::Complete,
                unknown_causes: Vec::new(),
                pair_count: Some(0),
                published_pair_count: 0,
                omitted_pair_count: Some(0),
                pair_limit: 4096,
                max_pair_weight: 1_000_000_000,
            },
        )
    }

    fn lifecycle_row(
        id: FunctionId,
        name: &str,
        return_type: u16,
        parameter_count: usize,
    ) -> (FunctionId, String, String, String, String, u16, usize) {
        (
            id,
            format!("symbol-id-{id}"),
            name.to_string(),
            format!("aot_{name}_{id}"),
            format!("{name}_{id}.o"),
            return_type,
            parameter_count,
        )
    }

    #[test]
    fn aot_manifest_requires_one_well_typed_render_lifecycle_pair() {
        let reset = lifecycle_row(1, "gfx_cmd_construction_reset", 0, 0);
        let finish = lifecycle_row(2, "gfx_cmd_construction_finish", 1, 1);
        let manifest = manifest_for_lifecycle_rows(&[reset.clone(), finish.clone()])
            .expect("valid lifecycle manifest");
        assert!(manifest.contains("\"render_construction_lifecycle_version\": 1"));

        let missing_finish =
            manifest_for_lifecycle_rows(&[reset.clone()]).expect_err("partial lifecycle must fail");
        assert!(missing_finish.contains("requires both reset and finish helpers"));

        let duplicate = manifest_for_lifecycle_rows(&[
            reset.clone(),
            lifecycle_row(3, "gfx_cmd_construction_reset", 0, 0),
            finish.clone(),
            lifecycle_row(4, "gfx_cmd_construction_finish", 1, 1),
        ])
        .expect_err("duplicate lifecycle helpers must fail");
        assert!(duplicate.contains("requires exactly one reset and finish helper"));

        let wrong_reset = manifest_for_lifecycle_rows(&[
            lifecycle_row(1, "gfx_cmd_construction_reset", 1, 0),
            finish.clone(),
        ])
        .expect_err("wrong reset result must fail");
        assert!(wrong_reset.contains("must have signature void()"));

        let wrong_finish = manifest_for_lifecycle_rows(&[
            reset,
            lifecycle_row(2, "gfx_cmd_construction_finish", 1, 0),
        ])
        .expect_err("wrong finish parameters must fail");
        assert!(wrong_finish.contains("must have signature i32(i32)"));

        let legacy = manifest_for_lifecycle_rows(&[]).expect("legacy lifecycle manifest");
        assert!(legacy.contains("\"render_construction_lifecycle_version\": 0"));
    }

    #[test]
    fn aot_rejects_invalid_unreachable_function_body() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "dead.stasis",
            "function main(): i32 { return 0; }\nfunction unfinished(): i32 { while (true) { return 1; } }\n",
        );

        let error = process
            .compile()
            .expect_err("whole-program validation must reject invalid dead code");
        assert!(
            format!("{error:?}").contains("while"),
            "unexpected diagnostic: {error:?}"
        );
        assert!(process.program_snapshot().is_none());
        assert!(process.artifacts().is_empty());
    }

    #[test]
    fn aot_enforces_the_same_effect_contracts_as_jit() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "effects.stasis",
            "struct State { value: i32; } global state: State; function helper(value: State): void { value.value += 1; } function @effects(state) tick(): i32 { helper(state); return state.value; } function main(): i32 { state.value = 4; return tick(); }",
        );
        process.compile().expect("compliant AOT contract");

        process.upsert_file(
            "effects.stasis",
            "struct State { value: i32; } global state: State; global other: i32; function helper(): void { other += 1; } function @effects(state) tick(): i32 { helper(); return state.value; } function main(): i32 { return tick(); }",
        );
        let error = process.compile().expect_err("AOT contract violation");
        assert!(format!("{error:?}").contains("tick -> helper"));
    }
    use crate::backend::jit::{JitProcess, JitScalarValue};
    use crate::backend::EngineEntrypoints;
    use object::{
        Architecture, BinaryFormat, File, Object, ObjectSection, ObjectSymbol, RelocationKind,
    };
    #[cfg(windows)]
    use std::process::Command;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    const STRUCT_FIELD_DEFAULTS_FIXTURE: &str =
        include_str!("../../../../tests/stasis/seams/struct_field_defaults_cross_backend.stasis");

    const STRUCT_LENGTH_FIELDS_FIXTURE: &str = "struct WallRun { x: i32; length: i32; }\n\
         struct WallCache<N: i32> { runs: WallRun[N]; }\n\
         global fixed_walls: WallRun[2];\n\
         global generic_walls: WallCache<2>;\n\
         function main(): i32 {\n\
             fixed_walls[0].length = 3;\n\
             generic_walls.runs[0].length = 4;\n\
             return fixed_walls[0].length + generic_walls.runs[0].length\n\
                 + fixed_walls.max_length + generic_walls.runs.max_length;\n\
         }\n";

    /// The state block that holds `(path, field)` (field `""` for a scalar),
    /// with the field's byte offset inside it.
    fn state_block_place(
        process: &AotProcess,
        path: &str,
        field: &str,
    ) -> Option<(String, usize, usize)> {
        use crate::backend::state_blocks::LeafDefault;
        let snapshot = process.program_snapshot()?;
        let plans = crate::backend::state_blocks::plan_instance_blocks(
            &snapshot.analysis.global_path_types,
            &snapshot.analysis.collection_infos,
            &snapshot.analysis.struct_block_layouts,
            process.compiler.types(),
        );
        plans.iter().find_map(|plan| {
            plan.leaves.iter().find_map(|leaf| {
                let matches = match &leaf.default {
                    LeafDefault::Scalar(scalar) => field.is_empty() && scalar == path,
                    LeafDefault::Lane {
                        collection,
                        field: lane,
                    } => collection == path && lane == field,
                };
                matches.then(|| (plan.symbol(), plan.bytes, leaf.field.offset))
            })
        })
    }

    /// A field's initial bytes, read from its state block when one holds it.
    fn standalone_field_bytes(
        process: &AotProcess,
        object: &File<'_>,
        kind: AotStorageSymbolKind,
        path: &str,
        field: &str,
        expected_len: usize,
    ) -> Vec<u8> {
        match state_block_place(process, path, field) {
            Some((symbol, block_bytes, offset)) => {
                standalone_storage_symbol_bytes(object, &symbol, block_bytes)
                    [offset..offset + expected_len]
                    .to_vec()
            }
            None => standalone_storage_symbol_bytes(
                object,
                &aot_storage_symbol(kind, path, field),
                expected_len,
            ),
        }
    }

    fn standalone_storage_symbol_bytes(
        object: &File<'_>,
        name: &str,
        expected_len: usize,
    ) -> Vec<u8> {
        let symbol = object
            .symbols()
            .find(|symbol| symbol.name().ok() == Some(name))
            .unwrap_or_else(|| panic!("missing standalone storage symbol '{name}'"));
        let section = object
            .section_by_index(symbol.section_index().expect("storage symbol section"))
            .expect("storage symbol section contents");
        let section_bytes = section.data().expect("storage symbol bytes");
        let format = object.format();
        let reported_size = symbol.size();
        let symbol_address = symbol.address();
        let section_address = section.address();
        let offset = symbol_address
            .checked_sub(section_address)
            .unwrap_or_else(|| {
                panic!(
                    "standalone storage symbol '{name}' in {format:?} starts before its section: symbol address {symbol_address}, section address {section_address}, reported size {reported_size}, expected {expected_len} bytes, section length {}",
                    section_bytes.len()
                )
            });
        let start = usize::try_from(offset).unwrap_or_else(|_| {
            panic!(
                "standalone storage symbol '{name}' in {format:?} offset {offset} does not fit usize: reported size {reported_size}, expected {expected_len} bytes, section length {}",
                section_bytes.len()
            )
        });
        let expected_size = u64::try_from(expected_len).expect("expected symbol size fits u64");
        assert!(
            expected_len > 0
                && (reported_size == expected_size
                    || (reported_size == 0
                        && matches!(format, BinaryFormat::Coff | BinaryFormat::MachO))),
            "standalone storage symbol '{name}' in {format:?} reports size {reported_size}, expected {expected_len} bytes (section length {}, offset {start})",
            section_bytes.len()
        );
        let end = start.checked_add(expected_len).unwrap_or_else(|| {
            panic!(
                "standalone storage symbol '{name}' in {format:?} range overflows: offset {start}, expected {expected_len} bytes, reported size {reported_size}, section length {}",
                section_bytes.len()
            )
        });
        section_bytes
            .get(start..end)
            .unwrap_or_else(|| {
                panic!(
                    "standalone storage symbol '{name}' in {format:?} is out of section bounds: offset {start}, expected {expected_len} bytes, reported size {reported_size}, section length {}",
                    section_bytes.len()
                )
            })
            .to_vec()
    }

    #[cfg(windows)]
    fn sign_test_executable(path: &Path) {
        sign_test_artifact(path);
    }

    #[cfg(windows)]
    fn sign_test_artifact(path: &Path) {
        try_sign_test_artifact(path).unwrap_or_else(|message| panic!("{message}"));
    }

    #[cfg(windows)]
    fn try_sign_test_artifact(path: &Path) -> Result<(), String> {
        if !test_signing_configured() {
            return unconfigured_aot_signing_result(signed_execution_required());
        }

        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/windows/stasis-signing.ps1");
        if !script.is_file() {
            return Err(format!(
                "Windows signing policy script is missing at {}; restore tools/windows/stasis-signing.ps1",
                script.display()
            ));
        }
        let output = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&script)
            .arg("sign")
            .arg("-Artifact")
            .arg(path)
            .output()
            .map_err(|error| {
                format!(
                    "failed to launch Windows signing policy {} for {}: {error}",
                    script.display(),
                    path.display()
                )
            })?;
        if !output.status.success() {
            return Err(format!(
                "Windows signing policy failed for {} with status {}: {}",
                path.display(),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(())
    }

    #[cfg(windows)]
    fn test_signing_configured() -> bool {
        [
            "STASIS_AOT_SIGN_TOOL",
            "STASIS_SIGNING_CERTIFICATE",
            "STASIS_SIGNING_CERT_THUMBPRINT",
        ]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
            || local_development_signing_record().is_some_and(|path| path.is_file())
    }

    #[cfg(windows)]
    fn local_development_signing_record() -> Option<PathBuf> {
        if std::env::var("STASIS_SIGNING_MODE")
            .ok()
            .is_some_and(|value| value.eq_ignore_ascii_case("production"))
            || std::env::var("STASIS_SIGNING_PROFILE")
                .ok()
                .is_some_and(|value| value.eq_ignore_ascii_case("production"))
        {
            return None;
        }
        std::env::var_os("STASIS_SIGNING_LOCAL_RECORD")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("LOCALAPPDATA")
                    .map(PathBuf::from)
                    .map(|root| root.join("Stasis/signing/development-thumbprint.txt"))
            })
    }

    #[cfg(windows)]
    fn signed_execution_required() -> bool {
        signed_execution_required_for(
            std::env::var_os("STASIS_REQUIRE_SIGNED_EXECUTION").as_deref(),
            std::env::var_os("STASIS_SIGNING_MODE").as_deref(),
        )
    }

    #[cfg(windows)]
    fn signed_execution_required_for(
        explicit: Option<&std::ffi::OsStr>,
        mode: Option<&std::ffi::OsStr>,
    ) -> bool {
        explicit == Some(std::ffi::OsStr::new("1"))
            || mode.is_some_and(|value| value.to_string_lossy().eq_ignore_ascii_case("required"))
    }

    #[cfg(windows)]
    fn unconfigured_aot_signing_result(required: bool) -> Result<(), String> {
        if required {
            Err("signed execution is required but no Windows signing certificate or legacy hook is configured".to_string())
        } else {
            Ok(())
        }
    }

    #[cfg(windows)]
    #[test]
    fn required_signing_modes_reject_unconfigured_aot_execution() {
        for mode in ["required", "REQUIRED", "ReQuIrEd"] {
            let required = signed_execution_required_for(None, Some(std::ffi::OsStr::new(mode)));
            assert!(unconfigured_aot_signing_result(required).is_err());
        }
        let explicitly_required =
            signed_execution_required_for(Some(std::ffi::OsStr::new("1")), None);
        assert!(unconfigured_aot_signing_result(explicitly_required).is_err());

        let optional = signed_execution_required_for(None, Some(std::ffi::OsStr::new("optional")));
        assert!(unconfigured_aot_signing_result(optional).is_ok());
    }

    #[cfg(windows)]
    fn run_signed_test_executable(
        path: &Path,
        environment: &[(&str, &Path)],
    ) -> std::process::ExitStatus {
        let launch = || {
            Command::new(path)
                .envs(environment.iter().map(|(name, value)| (*name, *value)))
                .status()
        };
        sign_test_executable(path);
        launch().unwrap_or_else(|error| panic!("failed to run {}: {error}", path.display()))
    }

    #[cfg(windows)]
    struct TempFixtureCleanup(PathBuf);

    #[cfg(windows)]
    impl Drop for TempFixtureCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(windows)]
    fn validate_configured_signer(source: &Path) {
        if !test_signing_configured() {
            return;
        }
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_aot_sign_probe_{stamp}"));
        fs::create_dir_all(&temp_root).expect("create signer probe directory");
        let _cleanup = TempFixtureCleanup(temp_root.clone());
        let probe = temp_root.join("sign_probe.dll");
        fs::copy(source, &probe).expect("copy signer probe artifact");
        try_sign_test_artifact(&probe).unwrap_or_else(|message| panic!("{message}"));
    }

    const GFX_CAPACITY_FIXTURE: &str =
        include_str!("../../../../tests/stasis/seams/gfx_cmd_capacity_probe.stasis");
    const ASSET_EXTERN_FIXTURE: &str =
        include_str!("../../../../tests/stasis/seams/asset_extern_abi_probe.stasis");
    const GFX_CMD_SOURCE: &str = include_str!("../../../../src/stdlib/internal/gfx_cmd.stasis");
    const GFX_CAPACITY_TRACE_ROOTS: [&str; 10] = [
        "trace_geometry_capacity",
        "trace_sprite_capacity",
        "trace_cached_text_capacity",
        "probe_raw_text_source",
        "probe_direct_memcpy_destination",
        "probe_parameter_memcpy_destination",
        "probe_raw_text_metadata",
        "probe_raw_text_destination",
        "trace_raw_text_capacity",
        "trace_text_capacity",
    ];

    struct GfxCapacityResult {
        trace: i32,
        i32s: Vec<i32>,
        f32s: Vec<f32>,
        u8s: Vec<u8>,
        canaries_intact: bool,
        stage_traces: Vec<i32>,
    }

    fn run_gfx_capacity_jit(gfx_source: &str) -> GfxCapacityResult {
        const I32_COUNT: usize = 67_888;
        const F32_COUNT: usize = 146_564;
        const U8_COUNT: usize = 65_536;
        let project_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut jit = JitProcess::new();
        jit.set_required_emit_roots(&GFX_CAPACITY_TRACE_ROOTS.map(str::to_string));
        jit.set_project_root(project_root.to_string_lossy())
            .expect("set project root");
        let probe_source = GFX_CAPACITY_FIXTURE.replace(
            "import \"../../../src/stdlib/internal/gfx_cmd.stasis\";",
            "import \"../internal/gfx_cmd.stasis\";",
        );
        let gfx_source = gfx_source
            .replace(
                "import \"../stdlib.stasis\";",
                "import \"/src/stdlib/stdlib.stasis\";",
            )
            .replace(
                "import \"../asset_tasks.stasis\";",
                "import \"/src/stdlib/asset_tasks.stasis\";",
            )
            .replace("function @effects(graphics) gfx_", "function gfx_");
        jit.upsert_file(
            "tests/stasis/seams/gfx_cmd_capacity_probe.stasis",
            &probe_source,
        );
        jit.upsert_file("tests/stasis/internal/gfx_cmd.stasis", &gfx_source);
        jit.compile().expect("compile gfx capacity JIT fixture");

        let mut i32_storage = vec![0; I32_COUNT + 2];
        i32_storage[0] = 0x1357_2468;
        i32_storage[I32_COUNT + 1] = 0x1357_2468;
        let i32s = Box::leak(i32_storage.into_boxed_slice());
        let mut f32_storage = vec![0.0; F32_COUNT + 2];
        f32_storage[0] = f32::from_bits(0x4a55_aa55);
        f32_storage[F32_COUNT + 1] = f32::from_bits(0x4a55_aa55);
        let f32s = Box::leak(f32_storage.into_boxed_slice());
        let mut u8_storage = vec![0; U8_COUNT + 2];
        u8_storage[0] = 0xa5;
        u8_storage[U8_COUNT + 1] = 0xa5;
        let u8s = Box::leak(u8_storage.into_boxed_slice());
        stasis_dynload::register_global_i32_array(
            stasis_dynload::global_path_hash("gfx_cmd_i32"),
            0,
            i32s[1..=I32_COUNT].as_mut_ptr(),
            I32_COUNT,
        );
        stasis_dynload::register_global_f32_array(
            stasis_dynload::global_path_hash("gfx_cmd_f32"),
            0,
            f32s[1..=F32_COUNT].as_mut_ptr(),
            F32_COUNT,
        );
        stasis_dynload::register_global_u8_array(
            stasis_dynload::global_path_hash("gfx_cmd_u8"),
            0,
            u8s[1..=U8_COUNT].as_mut_ptr(),
            U8_COUNT,
        );
        let trace = jit
            .execute_i32_noarg_by_name("main")
            .expect("execute gfx capacity JIT fixture");
        let result_i32s = i32s[1..=I32_COUNT].to_vec();
        let result_f32s = f32s[1..=F32_COUNT].to_vec();
        let result_u8s = u8s[1..=U8_COUNT].to_vec();
        let stage_traces = GFX_CAPACITY_TRACE_ROOTS
            .iter()
            .map(|name| {
                jit.execute_i32_noarg_by_name(name)
                    .unwrap_or_else(|error| panic!("execute {name}: {error}"))
            })
            .collect();
        let canaries_intact = i32s[0] == 0x1357_2468
            && i32s[I32_COUNT + 1] == 0x1357_2468
            && f32s[0].to_bits() == 0x4a55_aa55
            && f32s[F32_COUNT + 1].to_bits() == 0x4a55_aa55
            && u8s[0] == 0xa5
            && u8s[U8_COUNT + 1] == 0xa5;
        GfxCapacityResult {
            trace,
            i32s: result_i32s,
            f32s: result_f32s,
            u8s: result_u8s,
            canaries_intact,
            stage_traces,
        }
    }

    fn verify_gfx_capacity(result: &GfxCapacityResult) -> Result<(), String> {
        let checks = [
            ("line_count", 3, 5_000),
            ("dropped_lines", 5, 1),
            ("sprite_count", 4, 4_096),
            ("dropped_sprites", 6, 1),
            ("text_count", 7, 2_048),
            ("dropped_text", 8, 2),
            ("text_bytes_used", 9, 65_536),
            ("order_count", 22, 16_656),
            ("dropped_order", 23, 1),
            ("rect_count", 24, 5_000),
            ("dropped_rects", 25, 1),
            ("clip_count", 27, 256),
            ("dropped_clips", 28, 1),
            ("sprite_run_count", 29, 4_096),
            ("dropped_sprite_runs", 30, 1),
        ];
        for (field, index, expected) in checks {
            let actual = result.i32s[index];
            if actual != expected {
                return Err(format!("gfx capacity mismatch: producer=gfx_cmd.stasis consumer=native_render_trace field={field} expected={expected} actual={actual}"));
            }
        }
        if !result.canaries_intact {
            return Err("gfx capacity mismatch: producer=gfx_cmd.stasis consumer=host_buffers field=canaries expected=intact actual=modified".to_string());
        }
        if result.f32s[40_003].to_bits() != 1.0f32.to_bits()
            || result.f32s[40_004].to_bits() != 5.0f32.to_bits()
        {
            return Err("gfx capacity mismatch: producer=gfx_cmd.stasis consumer=native_render_trace field=geometry_arena_boundary expected=adjacent actual=overlap".to_string());
        }
        if result.i32s[67_887] != 98_304
            || result.f32s[146_563].to_bits() != 4.0f32.to_bits()
            || result.u8s[65_535] != 0
        {
            return Err("gfx capacity mismatch: producer=gfx_cmd.stasis consumer=native_render_trace field=terminal_entries expected=written actual=missing".to_string());
        }
        if result.trace == 0 {
            return Err(format!("gfx capacity mismatch: producer=gfx_cmd.stasis consumer=native_render_trace field=trace expected=nonzero actual=0 stages={:?}", result.stage_traces));
        }
        Ok(())
    }

    fn gfx_capacity_evidence_path() -> PathBuf {
        std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../..")
                    .join("target")
            })
            .join("seam-tests/it-003-gfx-capacity.json")
    }

    #[test]
    fn gfx_cmd_capacity_overflow_matches_jit_and_linked_aot_trace() {
        use sha2::{Digest, Sha256};

        let jit_result = run_gfx_capacity_jit(GFX_CMD_SOURCE);
        verify_gfx_capacity(&jit_result).expect("canonical gfx capacity probe");

        let mutated = GFX_CMD_SOURCE.replacen(
            "const GFX_MAX_SPRITES: i32 = 4096;",
            "const GFX_MAX_SPRITES: i32 = 4095;",
            1,
        );
        assert_ne!(mutated, GFX_CMD_SOURCE, "capacity mutation must apply");
        let mutation_error = verify_gfx_capacity(&run_gfx_capacity_jit(&mutated))
            .expect_err("capacity drift must fail");
        assert_eq!(
            mutation_error,
            "gfx capacity mismatch: producer=gfx_cmd.stasis consumer=native_render_trace field=sprite_count expected=4096 actual=4095"
        );

        let project_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut aot = AotProcess::new();
        aot.set_required_emit_roots(&GFX_CAPACITY_TRACE_ROOTS.map(str::to_string));
        aot.set_project_root(project_root.to_string_lossy())
            .expect("set AOT project root");
        let probe_source = GFX_CAPACITY_FIXTURE.replace(
            "import \"../../../src/stdlib/internal/gfx_cmd.stasis\";",
            "import \"../internal/gfx_cmd.stasis\";",
        );
        let gfx_source = GFX_CMD_SOURCE
            .replace(
                "import \"../stdlib.stasis\";",
                "import \"/src/stdlib/stdlib.stasis\";",
            )
            .replace(
                "import \"../asset_tasks.stasis\";",
                "import \"/src/stdlib/asset_tasks.stasis\";",
            )
            .replace("function @effects(graphics) gfx_", "function gfx_");
        aot.upsert_file(
            "tests/stasis/seams/gfx_cmd_capacity_probe.stasis",
            &probe_source,
        );
        aot.upsert_file("tests/stasis/internal/gfx_cmd.stasis", &gfx_source);
        aot.compile().expect("compile gfx capacity AOT fixture");
        let state_layout = aot.state_layout();
        for (path, expected) in [("full_text", 1_024), ("tail_text", 960)] {
            let collection = state_layout
                .collections
                .iter()
                .find(|collection| collection.path == path)
                .unwrap_or_else(|| panic!("missing fixed-text storage layout for {path}"));
            assert_eq!(
                collection.capacity, expected,
                "fixed-text storage capacity drift for {path}"
            );
            assert_eq!(
                collection.fields[0].storage_type_name, "u8",
                "fixed-text standalone storage lane drift for {path}"
            );
        }

        #[allow(unused_mut)]
        let mut linked_aot_checks = 0usize;
        #[cfg(windows)]
        if let Some(link_config) = resolve_link_config_for_smoke() {
            for (index, name) in GFX_CAPACITY_TRACE_ROOTS.iter().enumerate() {
                if let Some(aot_trace) =
                    run_linked_i32_noarg_fixture(&aot, name, name, &link_config)
                {
                    assert_eq!(
                        aot_trace, jit_result.stage_traces[index],
                        "JIT/AOT native trace drift in {name}"
                    );
                    linked_aot_checks += 1;
                }
            }
            if let Some(aot_trace) =
                run_linked_i32_noarg_fixture(&aot, "main", "gfx_capacity", &link_config)
            {
                assert_eq!(aot_trace, jit_result.trace, "JIT/AOT native trace drift");
                linked_aot_checks += 1;
            }
        }

        let stage_traces: BTreeMap<_, _> = GFX_CAPACITY_TRACE_ROOTS
            .iter()
            .copied()
            .zip(jit_result.stage_traces.iter().copied())
            .collect();
        let fixture_revision = format!(
            "{:x}",
            Sha256::digest([GFX_CMD_SOURCE, GFX_CAPACITY_FIXTURE].concat())
        );
        let evidence = serde_json::json!({
            "schema": "stasis.seam_test.v1",
            "test_id": "IT-003",
            "status": "passed",
            "target": "jit+aot+native-trace",
            "fixture_revision": fixture_revision,
            "checks": 22 + linked_aot_checks,
            "linked_aot_checks": linked_aot_checks,
            "oracle": {
                "line_count": 5000,
                "rect_count": 5000,
                "sprite_count": 4096,
                "text_count": 2048,
                "text_bytes_used": 65536,
                "order_count": 16656,
                "clip_count": 256,
                "dropped": {
                    "lines": 1,
                    "rects": 1,
                    "sprites": 1,
                    "text": 2,
                    "clips": 1,
                    "order": 1
                },
                "native_trace": jit_result.trace,
                "stage_traces": stage_traces,
                "canaries": "intact",
                "mutation_diagnostic": mutation_error
            }
        });
        let path = gfx_capacity_evidence_path();
        fs::create_dir_all(path.parent().expect("evidence directory"))
            .expect("create evidence directory");
        fs::write(
            path,
            serde_json::to_vec_pretty(&evidence).expect("serialize evidence"),
        )
        .expect("write evidence");
    }

    #[test]
    fn aot_failed_candidate_preserves_accepted_snapshot_and_artifacts() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "main.stasis",
            "global score: i32; function main(): i32 { return score; }",
        );
        process.compile().expect("initial compile");
        let snapshot = process
            .program_snapshot()
            .expect("accepted snapshot")
            .clone();
        let artifacts = process.artifacts.clone();
        let object_bytes = process.object_bytes.clone();

        process.upsert_file(
            "main.stasis",
            "global score: i32; function main(): i32 { return missing(); }",
        );
        process.compile().expect_err("candidate must fail");

        let accepted = process.program_snapshot().expect("preserved snapshot");
        assert_eq!(accepted.source_revision(), snapshot.source_revision());
        assert_eq!(accepted.functions(), snapshot.functions());
        assert_eq!(accepted.layout_digest(), snapshot.layout_digest());
        assert_eq!(accepted.artifact_mappings(), snapshot.artifact_mappings());
        assert_eq!(process.artifacts, artifacts);
        assert_eq!(process.object_bytes, object_bytes);
    }

    #[test]
    fn duplicate_host_alias_rejects_candidate_and_preserves_active_aot_identity() {
        let mut process = AotProcess::new();
        process.upsert_file("src/main.stasis", "function main(): i32 { return 17; }\n");
        process.compile().expect("compile accepted generation");
        let accepted_snapshot = process.program_snapshot().expect("snapshot").clone();
        let accepted_artifacts = process.artifacts().to_vec();

        process.upsert_file(
            "src/duplicate.stasis",
            "function main(): i32 { return 99; }\n",
        );
        let error = process
            .compile()
            .expect_err("duplicate host alias must fail");

        assert!(matches!(
            error,
            crate::compiler::CompileError::Backend(message)
                if message.contains("host ABI alias 'main' requires exactly one canonical identity")
        ));
        assert_eq!(
            process
                .program_snapshot()
                .expect("active snapshot")
                .functions(),
            accepted_snapshot.functions()
        );
        assert_eq!(process.artifacts(), accepted_artifacts);
    }

    #[test]
    fn aot_transaction_restores_accepted_object_buffers_without_cloning() {
        let mut process = AotProcess::new();
        process.upsert_file("main.stasis", "function main(): i32 { return 1; }");
        process.compile().expect("initial compile");
        let addresses = process
            .object_bytes
            .iter()
            .map(|bytes| bytes.as_ptr())
            .collect::<Vec<_>>();
        process.upsert_file("main.stasis", "function main(): i32 { return missing(); }");
        process.compile().expect_err("reject candidate");
        assert_eq!(
            process
                .object_bytes
                .iter()
                .map(|bytes| bytes.as_ptr())
                .collect::<Vec<_>>(),
            addresses,
            "rejected AOT candidates must restore the original object buffers by move, not clone"
        );
    }

    #[derive(Clone, Copy)]
    enum ParityExpectedResult {
        Exact(i32),
        Nonzero,
    }

    struct ParityCorpusCase {
        label: &'static str,
        source: &'static str,
        expected_result: ParityExpectedResult,
        expected_extern_symbols: &'static [(&'static str, &'static str)],
        expected_string_literals: &'static [&'static str],
        expected_collection_max_lengths: &'static [(&'static str, i32)],
        expected_clif_markers: &'static [(&'static str, &'static [&'static str])],
    }

    const RENDER_TRACE_FIXTURE: &str =
        include_str!("../../../../samples/render_parity/trace.stasis");

    /// The Cargo profile directory (`<target>/debug` or `<target>/release`) for
    /// a test executable's directory. Older Cargo runs tests from
    /// `<profile>/deps`; Cargo 1.100 runs them from
    /// `<profile>/build/<package>/<hash>/out` (see tests/support/cargo_layout.rs).
    #[cfg(windows)]
    fn cargo_profile_dir(executable_dir: &Path) -> PathBuf {
        if executable_dir
            .file_name()
            .is_some_and(|name| name == "deps")
        {
            return executable_dir
                .parent()
                .expect("Cargo profile directory")
                .to_path_buf();
        }
        executable_dir
            .ancestors()
            .find(|ancestor| ancestor.file_name().is_some_and(|name| name == "build"))
            .and_then(Path::parent)
            .expect("Cargo profile directory above the build directory")
            .to_path_buf()
    }

    #[cfg(windows)]
    fn ensure_test_dynload_artifacts(deps_dir: &Path) -> (PathBuf, PathBuf) {
        let profile_dir = cargo_profile_dir(deps_dir);
        let find_artifacts = || {
            // Cargo 1.100 leaves a dependency's library in its own build directory.
            let dependency_outputs =
                std::fs::read_dir(profile_dir.join("build").join("stasis_dynload"))
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|entry| entry.path().join("out"));
            [deps_dir.to_path_buf(), profile_dir.clone()]
                .into_iter()
                .chain(dependency_outputs)
                .filter_map(|directory| {
                    let import_library = directory.join("stasis_dynload.dll.lib");
                    let runtime_dll = directory.join("stasis_dynload.dll");
                    let modified = fs::metadata(&runtime_dll).ok()?.modified().ok()?;
                    import_library
                        .is_file()
                        .then_some((modified, (import_library, runtime_dll)))
                })
                .max_by_key(|(modified, _)| *modified)
                .map(|(_, artifacts)| artifacts)
        };
        if let Some(artifacts) = find_artifacts() {
            return artifacts;
        }

        let profile_dir = profile_dir.as_path();
        let target_dir = profile_dir.parent().expect("Cargo target directory");
        let mut command = Command::new("cargo");
        command.arg("build").arg("-p").arg("stasis_dynload");
        if profile_dir.file_name().and_then(|name| name.to_str()) == Some("release") {
            command.arg("--release");
        }
        let output = command
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .env("CARGO_TARGET_DIR", target_dir)
            .output()
            .expect("build stasis_dynload test runtime");
        assert!(
            output.status.success(),
            "failed to build stasis_dynload test runtime\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        find_artifacts().expect("stasis_dynload build did not produce DLL and import library")
    }

    #[cfg(windows)]
    fn run_linked_i32_noarg_fixture(
        process: &AotProcess,
        function_name: &str,
        label: &str,
        link_config: &stasis_jit::AotLinkConfig,
    ) -> Option<i32> {
        run_linked_i32_noarg_fixture_with_env(process, function_name, label, link_config, &[])
    }

    struct AssetExternRecorderReset;

    impl Drop for AssetExternRecorderReset {
        fn drop(&mut self) {
            std::env::remove_var(stasis_dynload::ASSET_EXTERN_SEAM_EVIDENCE_ENV);
        }
    }

    fn text_hex(text: &str) -> String {
        text.as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn expected_asset_extern_calls() -> Vec<String> {
        vec![
            format!(
                "stasis.asset_extern.v1\tload_sprite\t{}\t47\t29\t101",
                text_hex("assets/球.png")
            ),
            format!(
                "stasis.asset_extern.v1\tload_font\t{}\t19\t202",
                text_hex("fonts/Ångström.ttf")
            ),
            "stasis.asset_extern.v1\tfont_status\t202\t3".to_string(),
            format!(
                "stasis.asset_extern.v1\tmeasure_text\t202\t{}\t{}",
                text_hex("héllo 世界"),
                18.75_f32.to_bits()
            ),
            format!(
                "stasis.asset_extern.v1\tcache_text\t202\t{}\t303",
                text_hex("cached ✓")
            ),
            format!(
                "stasis.asset_extern.v1\tmeasure_text_cached\t303\t{}",
                44.5_f32.to_bits()
            ),
            format!(
                "stasis.asset_extern.v1\tmeasure_text_cached_height\t303\t{}",
                12.25_f32.to_bits()
            ),
            format!(
                "stasis.asset_extern.v1\treplace_text\t303\t202\t{}\t404",
                text_hex("A1")
            ),
            format!(
                "stasis.asset_extern.v1\tmeasure_text_cached\t404\t{}",
                44.5_f32.to_bits()
            ),
            format!(
                "stasis.asset_extern.v1\tmeasure_text_cached_height\t404\t{}",
                12.25_f32.to_bits()
            ),
            format!(
                "stasis.asset_extern.v1\treplace_text\t404\t202\t{}\t404",
                text_hex("B2")
            ),
            format!(
                "stasis.asset_extern.v1\tmeasure_text_cached\t404\t{}",
                44.5_f32.to_bits()
            ),
            format!(
                "stasis.asset_extern.v1\tmeasure_text_cached_height\t404\t{}",
                12.25_f32.to_bits()
            ),
            "stasis.asset_extern.v1\treplace_text\t404\t202\tc328\t0".to_string(),
            "stasis.asset_extern.v1\tpoll_reload\t101\t1".to_string(),
            format!(
                "stasis.asset_extern.v1\tdump_bmp\t{}\t11",
                text_hex("captures/帧.bmp")
            ),
            format!(
                "stasis.asset_extern.v1\tdump_png\t{}\t12",
                text_hex("captures/帧.png")
            ),
        ]
    }

    fn read_asset_extern_calls(path: &Path) -> Vec<String> {
        fs::read_to_string(path)
            .unwrap_or_else(|error| {
                panic!("read asset extern evidence {}: {error}", path.display())
            })
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn seam_evidence_path(name: &str) -> PathBuf {
        std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../..")
                    .join("target")
            })
            .join("seam-tests")
            .join(name)
    }

    fn assert_asset_extern_diagnostic(source: &str, expected_fragment: &str) {
        let mut jit = JitProcess::new();
        jit.upsert_file("asset_extern_diagnostic.stasis", source);
        let jit_error = jit.compile().expect_err("invalid JIT extern must fail");

        let mut aot = AotProcess::new();
        aot.upsert_file("asset_extern_diagnostic.stasis", source);
        let aot_error = aot.compile().expect_err("invalid AOT extern must fail");

        assert_eq!(jit_error, aot_error, "JIT/AOT extern diagnostic parity");
        let diagnostic = format!("{jit_error:?}");
        assert!(
            diagnostic.contains(expected_fragment),
            "diagnostic {diagnostic:?} must contain {expected_fragment:?}"
        );
    }

    #[test]
    fn startup_asset_externs_match_jit_and_linked_aot_recording_host() {
        let evidence_root = seam_evidence_path("it-004-asset-extern.json")
            .parent()
            .expect("evidence directory")
            .to_path_buf();
        fs::create_dir_all(&evidence_root).expect("create seam evidence directory");
        let jit_calls_path = evidence_root.join("it-004-jit.calls");
        let aot_calls_path = evidence_root.join("it-004-aot.calls");
        let _ = fs::remove_file(&jit_calls_path);
        let _ = fs::remove_file(&aot_calls_path);

        let _reset = AssetExternRecorderReset;
        std::env::set_var(
            stasis_dynload::ASSET_EXTERN_SEAM_EVIDENCE_ENV,
            &jit_calls_path,
        );
        let project_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut jit = JitProcess::new();
        jit.set_project_root(project_root.to_string_lossy())
            .expect("set asset extern JIT project root");
        jit.upsert_file(
            "tests/stasis/seams/asset_extern_abi_probe.stasis",
            ASSET_EXTERN_FIXTURE,
        );
        jit.compile().expect("compile asset extern JIT fixture");
        let mut gfx_i32 = vec![0; 67_888];
        let mut gfx_f32 = vec![0.0; 146_564];
        let mut gfx_u8 = vec![0; 65_536];
        stasis_dynload::register_global_i32_array(
            stasis_dynload::global_path_hash("gfx_cmd_i32"),
            0,
            gfx_i32.as_mut_ptr(),
            gfx_i32.len(),
        );
        stasis_dynload::register_global_f32_array(
            stasis_dynload::global_path_hash("gfx_cmd_f32"),
            0,
            gfx_f32.as_mut_ptr(),
            gfx_f32.len(),
        );
        stasis_dynload::register_global_u8_array(
            stasis_dynload::global_path_hash("gfx_cmd_u8"),
            0,
            gfx_u8.as_mut_ptr(),
            gfx_u8.len(),
        );
        let jit_exit = jit
            .execute_i32_noarg_by_name("main")
            .expect("execute asset extern JIT fixture");
        std::env::remove_var(stasis_dynload::ASSET_EXTERN_SEAM_EVIDENCE_ENV);
        assert_eq!(jit_exit, 79, "JIT asset extern fixture result");
        let expected_calls = expected_asset_extern_calls();
        assert_eq!(read_asset_extern_calls(&jit_calls_path), expected_calls);
        drop(jit);

        let mut aot = AotProcess::new();
        aot.set_project_root(project_root.to_string_lossy())
            .expect("set asset extern AOT project root");
        aot.upsert_file(
            "tests/stasis/seams/asset_extern_abi_probe.stasis",
            ASSET_EXTERN_FIXTURE,
        );
        aot.compile().expect("compile asset extern AOT fixture");
        let resolved: BTreeMap<_, _> = aot
            .program_snapshot()
            .expect("asset extern AOT snapshot")
            .analysis
            .resolved_extern_signatures
            .iter()
            .map(|signature| (signature.name.as_str(), signature.symbol.as_str()))
            .collect();
        for (name, symbol) in [
            ("gfx_poll_reload", "stasis_gfx_poll_reload"),
            ("gfx_dump_bmp", "stasis_jit_gfx_dump_bmp"),
            ("gfx_dump_png", "stasis_jit_gfx_dump_png"),
            ("load_font", "stasis_jit_load_font"),
            ("gfx_font_status", "stasis_jit_font_status"),
            ("measure_text", "stasis_jit_measure_text"),
            ("sprite_load_path", "stasis_jit_sprite_load_path"),
            ("load_text_from", "stasis_jit_text_run_load"),
            ("replace_text_from", "stasis_jit_text_run_replace"),
        ] {
            assert_eq!(resolved.get(name).copied(), Some(symbol));
        }

        #[allow(unused_mut)]
        let mut linked_aot = false;
        #[cfg(windows)]
        if let Some(link_config) = resolve_link_config_for_smoke() {
            let aot_exit = run_linked_i32_noarg_fixture_with_env(
                &aot,
                "main",
                "asset_extern_abi",
                &link_config,
                &[(
                    stasis_dynload::ASSET_EXTERN_SEAM_EVIDENCE_ENV,
                    aot_calls_path.as_path(),
                )],
            )
            .expect("linked asset extern AOT fixture");
            assert_eq!(aot_exit, jit_exit, "asset extern JIT/AOT result parity");
            assert_eq!(read_asset_extern_calls(&aot_calls_path), expected_calls);
            linked_aot = true;
        }

        let evidence_path = seam_evidence_path("it-004-asset-extern.json");
        fs::write(
            &evidence_path,
            format!(
                "{{\"schema\":\"stasis.seam_test.v1\",\"test\":\"IT-004\",\"jit_exit\":{jit_exit},\"recorded_calls\":{},\"linked_aot\":{linked_aot}}}\n",
                expected_calls.len()
            ),
        )
        .expect("write asset extern seam evidence");

        const ASSET_EXTERN_DIAGNOSTIC_FIXTURE: &str =
            "extern function load_font(path: string, size: i32): i32;\nfunction main(): i32 { return load_font(\"font.ttf\", 16); }\n";
        let missing_declaration = ASSET_EXTERN_DIAGNOSTIC_FIXTURE.replace(
            "extern function load_font(path: string, size: i32): i32;",
            "",
        );
        assert_ne!(missing_declaration, ASSET_EXTERN_DIAGNOSTIC_FIXTURE);
        assert_asset_extern_diagnostic(&missing_declaration, "load_font");
        let wrong_signature = ASSET_EXTERN_DIAGNOSTIC_FIXTURE.replace(
            "extern function load_font(path: string, size: i32): i32;",
            "extern function load_font(path: string, size: f32): i32;",
        );
        assert_asset_extern_diagnostic(&wrong_signature, "load_font");
    }

    #[cfg(windows)]
    fn run_linked_i32_noarg_fixture_with_env(
        process: &AotProcess,
        function_name: &str,
        label: &str,
        link_config: &stasis_jit::AotLinkConfig,
        environment: &[(&str, &Path)],
    ) -> Option<i32> {
        let status = run_linked_i32_noarg_fixture_status(
            process,
            function_name,
            label,
            link_config,
            environment,
        )?;
        let code = status.code().expect("expected process exit code");
        Some(code)
    }

    #[cfg(windows)]
    fn run_linked_i32_noarg_fixture_status(
        process: &AotProcess,
        function_name: &str,
        label: &str,
        link_config: &stasis_jit::AotLinkConfig,
        environment: &[(&str, &Path)],
    ) -> Option<std::process::ExitStatus> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_aot_fixture_{label}_{stamp}"));
        fs::create_dir_all(&temp_root).expect("create temp root");
        let _cleanup = TempFixtureCleanup(temp_root.clone());
        let exe_path = temp_root.join(format!("{function_name}_{label}.exe"));
        let mut effective_config = link_config.clone();
        let deps_dir = std::env::current_exe()
            .expect("current test executable")
            .parent()
            .expect("Cargo deps directory")
            .to_path_buf();
        let (import_library, runtime_dll) = ensure_test_dynload_artifacts(&deps_dir);
        effective_config.runtime_lib_paths.push(import_library);
        let copied_runtime_dll = temp_root.join("stasis_dynload.dll");
        fs::copy(&runtime_dll, &copied_runtime_dll).expect("copy AOT test runtime");
        sign_test_executable(&copied_runtime_dll);
        let link_result = process.link_executable_for_i32_noarg_function(
            function_name,
            &exe_path,
            &effective_config,
        );
        if let Err(ref message) = link_result {
            if message.contains("undefined symbol") {
                eprintln!(
                    "skipping AOT parity fixture '{label}': runtime symbols not available at link time"
                );
                return None;
            }
        }
        link_result.expect("link executable");

        Some(run_signed_test_executable(&exe_path, environment))
    }

    fn capture_aot_clif_by_function(process: &mut AotProcess) -> BTreeMap<String, String> {
        let _capture_lock = CLIF_CAPTURE_LOCK.lock().expect("lock CLIF capture");
        let captured: Arc<Mutex<BTreeMap<String, String>>> = Arc::new(Mutex::new(BTreeMap::new()));
        let captured_hook = Arc::clone(&captured);
        set_clif_dump_hook(Some(Box::new(move |meta, func| {
            captured_hook
                .lock()
                .expect("lock clif capture")
                .insert(meta.name.clone(), format!("{}", func.display()));
        })));
        let compile_result = process.compile();
        set_clif_dump_hook(None);
        compile_result.expect("aot compile");
        let captured = captured.lock().expect("lock clif capture").clone();
        captured
    }

    fn parity_corpus_cases() -> &'static [ParityCorpusCase] {
        &[
            ParityCorpusCase {
                label: "extern_and_string_literal",
                source: "extern function print_string(value: string): void;\nfunction main(): i32 { print_string(\"alpha; beta {x}\"); return 1; }\n",
                expected_result: ParityExpectedResult::Exact(1),
                expected_extern_symbols: &[("print_string", "stasis_jit_print_string")],
                expected_string_literals: &["alpha; beta {x}"],
                expected_collection_max_lengths: &[],
                expected_clif_markers: &[("main", &["call fn"])],
            },
            ParityCorpusCase {
                label: "globals_and_collection_view",
                source: "const COUNT: i32 = 3;\nglobal nums: i32[COUNT];\nfunction main(): i32 {\n    nums[1] = 9;\n    nums[2] = 11;\n    return nums[1] + nums[2];\n}\n",
                expected_result: ParityExpectedResult::Exact(20),
                expected_extern_symbols: &[],
                expected_string_literals: &[],
                expected_collection_max_lengths: &[("nums", 3)],
                expected_clif_markers: &[("main", &["load.i32", "store", "iadd"])],
            },
            ParityCorpusCase {
                label: "renderer_command_trace",
                source: RENDER_TRACE_FIXTURE,
                expected_result: ParityExpectedResult::Nonzero,
                expected_extern_symbols: &[(
                    "native_render_trace",
                    "stasis_jit_render_trace",
                )],
                expected_string_literals: &[],
                expected_collection_max_lengths: &[
                    ("cmd_i32", 67_888),
                    ("cmd_f32", 146_564),
                    ("cmd_u8", 65_536),
                ],
                expected_clif_markers: &[("main", &["call fn"])],
            },
            ParityCorpusCase {
                label: "control_flow_branching",
                source: "function main(): i32 {\n    let sum: i32 = 0;\n    for (let i: i32 = 0; i < 3; i += 1) {\n        sum += i;\n    }\n    if (sum == 3) {\n        return 1;\n    }\n    return 0;\n}\n",
                expected_result: ParityExpectedResult::Exact(1),
                expected_extern_symbols: &[],
                expected_string_literals: &[],
                expected_collection_max_lengths: &[],
                expected_clif_markers: &[("main", &["brif", "jump"])],
            },
            ParityCorpusCase {
                label: "deterministic_numerics",
                source: include_str!("../../../../samples/deterministic_numerics/main.stasis"),
                expected_result: ParityExpectedResult::Exact(0),
                expected_extern_symbols: &[],
                expected_string_literals: &[],
                expected_collection_max_lengths: &[],
                expected_clif_markers: &[("main", &["icmp", "sdiv"])],
            },
            ParityCorpusCase {
                label: "struct_view_abi",
                source: "const COUNT: i32 = 3;\nstruct Enemy { hp: i32; }\nglobal enemies: Enemy[COUNT];\nfunction mutate(arr: Enemy[], idx: i32): i32 {\n    arr[idx].hp = 10;\n    arr[idx + 1].hp = arr[idx].hp + 4;\n    let unused: i32 = 0;\n    for (let i: i32 = 0; i < 3; i += 1) {\n        unused += arr[i].hp * 0;\n    }\n    return arr[idx + 1].hp + unused;\n}\nfunction main(): i32 { return mutate(enemies, 0); }\n",
                expected_result: ParityExpectedResult::Exact(14),
                expected_extern_symbols: &[],
                expected_string_literals: &[],
                expected_collection_max_lengths: &[("enemies", 3)],
                // `mutate` is large enough to stay a real call, so main still
                // passes the struct array through the call ABI.
                expected_clif_markers: &[
                    ("main", &["call fn"]),
                    // Struct-array parameters read their collection descriptor; no runtime call.
                    ("mutate", &["load.i64", "iadd"]),
                ],
            },
            ParityCorpusCase {
                label: "known_soa_struct_helper_chain",
                source: "struct Sample { value: i32; }\nglobal items: Sample[1];\nfunction leaf(value: Sample): i32 { let weighted: i32 = 0; for (let i: i32 = 0; i < 4; i += 1) { weighted += value.value * i; } return value.value + weighted - value.value * 6; }\nfunction middle(value: Sample): i32 { return leaf(value); }\nfunction main(): i32 { items[0].value = 7; return middle(items[0]); }\n",
                expected_result: ParityExpectedResult::Exact(7),
                expected_extern_symbols: &[],
                expected_string_literals: &[],
                expected_collection_max_lengths: &[("items", 1)],
                // `middle` is expanded into main. `leaf` is large enough to stay a
                // real call and reads its field through the view's descriptor.
                expected_clif_markers: &[("main", &["call fn"]), ("leaf", &["load.i64"])],
            },
        ]
    }

    #[test]
    fn aot_eliminates_storage_dispatch_through_known_soa_helper_chain() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "struct Sample { value: i32; }\nglobal items: Sample[1];\nfunction leaf(value: Sample): i32 { return value.value; }\nfunction middle(value: Sample): i32 { return leaf(value); }\nfunction main(): i32 { items[0].value = 7; return middle(items[0]); }\n",
        );
        let captured = capture_aot_clif_by_function(&mut process);
        for function in ["leaf", "middle"] {
            let clif = captured.get(function).expect("helper CLIF");
            assert!(
                !clif.contains("brif"),
                "known SoA provenance retained storage dispatch in {function}:\n{clif}"
            );
        }
    }

    fn run_parity_corpus_case(case: &ParityCorpusCase) {
        let mut jit = JitProcess::new();
        jit.upsert_file("sample.stasis", case.source);
        jit.compile()
            .unwrap_or_else(|error| panic!("jit compile {}: {:?}", case.label, error));
        let jit_result = jit
            .execute_i32_noarg_by_name("main")
            .unwrap_or_else(|error| panic!("jit execute {}: {error}", case.label));
        match case.expected_result {
            ParityExpectedResult::Exact(expected) => assert_eq!(
                jit_result, expected,
                "unexpected JIT result for parity fixture '{}'",
                case.label
            ),
            ParityExpectedResult::Nonzero => assert_ne!(
                jit_result, 0,
                "parity fixture '{}' must produce a semantic nonzero result",
                case.label
            ),
        }

        let mut aot = AotProcess::new();
        aot.upsert_file("sample.stasis", case.source);
        let captured_clif = capture_aot_clif_by_function(&mut aot);

        let analysis = &aot
            .program_snapshot
            .as_ref()
            .expect("program snapshot")
            .analysis;
        let resolved_externs: BTreeMap<_, _> = analysis
            .resolved_extern_signatures
            .iter()
            .map(|signature| (signature.name.as_str(), signature.symbol.as_str()))
            .collect();
        for (name, expected_symbol) in case.expected_extern_symbols {
            assert_eq!(
                resolved_externs.get(name).copied(),
                Some(*expected_symbol),
                "unexpected extern symbol mapping for fixture '{}'",
                case.label
            );
        }

        for expected_literal in case.expected_string_literals {
            assert!(
                aot.string_literals()
                    .values()
                    .any(|value| value == expected_literal),
                "missing string literal {:?} in fixture '{}'",
                expected_literal,
                case.label
            );
        }

        for (path, expected_max_length) in case.expected_collection_max_lengths {
            assert_eq!(
                aot.collection_max_lengths().get(*path).copied(),
                Some(*expected_max_length),
                "unexpected collection max_length for fixture '{}'",
                case.label
            );
        }

        for (function_name, markers) in case.expected_clif_markers {
            let clif = captured_clif.get(*function_name).unwrap_or_else(|| {
                panic!("missing captured CLIF for function '{}'", function_name)
            });
            for marker in *markers {
                assert!(
                    clif.contains(marker),
                    "missing CLIF marker '{}' in fixture '{}' function '{}':\n{}",
                    marker,
                    case.label,
                    function_name,
                    clif
                );
            }
        }

        #[cfg(windows)]
        {
            let Some(link_config) = resolve_link_config_for_smoke() else {
                return;
            };
            let Some(aot_result) =
                run_linked_i32_noarg_fixture(&aot, "main", case.label, &link_config)
            else {
                return;
            };
            assert_eq!(
                aot_result, jit_result,
                "AOT/JIT mismatch for parity fixture '{}'",
                case.label
            );
        }
    }

    #[test]
    fn aot_lowers_core_global_storage_without_runtime_calls() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "direct_storage.stasis",
            "struct Enemy { hp: i32; speed: f32; }\nglobal count: i32;\nglobal ratio: f32;\nglobal precise: f64;\nglobal ints: i32[2];\nglobal floats: f32[2];\nglobal doubles: f64[2];\nglobal bytes: u8[3];\nglobal enemies: Enemy[1];\nglobal label: ascii[4];\nfunction write_globals(): void {\n    count = 7;\n    ratio = 1.5;\n    precise = 2.5;\n    ints[0] = 11;\n    floats[1] = 3.5;\n    doubles[0] = 4.5;\n    bytes[2] = 250;\n    foreach (let byte in bytes) { byte += 1; }\n    enemies[0].hp = 13;\n    enemies[0].speed = 6.5;\n    label[0] = 65;\n}\nfunction read_globals(): i32 {\n    if (enemies[0].speed < 6.4) { return 2; }\n    return count + ints[0] + bytes[2] + enemies[0].hp + label[0] + label.max_length;\n}\nfunction main(): i32 { write_globals(); return read_globals(); }\n",
        );
        let captured = capture_aot_clif_by_function(&mut process);
        let writer = captured.get("write_globals").expect("writer CLIF");
        let reader = captured.get("read_globals").expect("reader CLIF");
        assert!(
            reader.contains("load.i32"),
            "expected direct loads:\n{reader}"
        );
        assert!(
            reader.contains("load.i8"),
            "expected direct byte loads:\n{reader}"
        );
        assert!(
            writer.contains("store"),
            "expected direct stores:\n{writer}"
        );
        assert!(
            writer.contains("ireduce.i8"),
            "expected byte-width direct stores:\n{writer}"
        );
        for (name, clif) in [("writer", writer), ("reader", reader)] {
            let has_call_instruction = clif.lines().any(|line| {
                let line = line.trim_start();
                line.starts_with("call ") || line.contains(" = call ")
            });
            assert!(
                !has_call_instruction,
                "core AOT global storage emitted a runtime call in {name}:\n{clif}"
            );
        }
    }

    #[test]
    fn aot_elides_static_array_checks_only_for_in_bounds_literals() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "literal_bounds.stasis",
            "global values: i32[4];\nfunction valid(): i32 { values[0] = 3; return values[1 + 2]; }\nfunction invalid(): i32 { return values[2 * 2]; }\nfunction main(): i32 { if (valid() < 0) { return invalid(); } return 0; }\n",
        );
        let captured = capture_aot_clif_by_function(&mut process);
        let valid = captured.get("valid").expect("valid CLIF");
        let invalid = captured.get("invalid").expect("invalid CLIF");
        assert!(
            !valid.contains("trapz"),
            "in-bounds AOT literal retained bounds trap:\n{valid}"
        );
        assert!(
            invalid.contains("trapz"),
            "out-of-bounds AOT literal omitted fatal check:\n{invalid}"
        );
    }

    #[test]
    fn aot_arrays_pass_four_address_words_and_no_hash() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "array_words.stasis",
            "global values: i32[4];
function total(xs: i32[], extra: i32): i32 { let sum: i32 = extra; for (let i: i32 = 0; i < xs.max_length; i += 1) { sum += xs[i]; } return sum; }
function label(): string { return \"ok\"; }
function main(): i32 { values[0] = 2; let text: string = label(); return total(values, text.length); }
",
        );
        let captured = capture_aot_clif_by_function(&mut process);
        let header = |name: &str| {
            let clif = captured.get(name).expect("captured CLIF");
            clif.lines().next().unwrap_or_default().to_string()
        };
        // `{data, len, length, char_length}`, then the i32 parameter.
        let total = header("total");
        assert!(
            total.contains("(i64, i32, i64, i64, i32) -> i32"),
            "array parameter is not four address words: {total}"
        );
        // An array return is only the caller's record: no returned value.
        let label = header("label");
        assert!(
            label.contains("(i64)") && !label.contains("->"),
            "array return still returns a value: {label}"
        );
    }

    #[test]
    fn aot_struct_views_reach_storage_by_address() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "views.stasis",
            "struct Frame { ticks: i32; time_ms: i32; }\nstruct Enemy { hp: i32; slots: i32[4]; }\nstruct Pointer { id: i32; }\nstruct Input { pointers: Pointer[3]; }\nglobal frame: Frame;\nglobal enemies: Enemy[3];\nglobal input: Input;\nfunction bump(self: Frame): void { self.ticks += 1; self.time_ms = self.time_ms + 16; }\nfunction fill(self: Enemy, base: i32): void { for (let i: i32 = 0; i < 4; i += 1) { self.slots[i] = base + i; } }\nfunction press(self: Input, slot: i32, id: i32): void { self.pointers[slot].id = id; }\nfunction strongest(all: Enemy[3]): i32 { let best: i32 = 0; foreach (let enemy in all) { if (enemy.hp > best) { best = enemy.hp; } } return best; }\nfunction main(): i32 { frame.bump(); frame.bump(); enemies[1].fill(100); enemies[2].hp = 9; input.press(1, 4); return frame.ticks + frame.time_ms * 10 + enemies[1].slots[2] * 1000 + input.pointers[1].id * 1000000 + strongest(enemies) * 10000000; }\n",
        );
        let captured = capture_aot_clif_by_function(&mut process);
        for function in ["bump", "fill", "press", "strongest"] {
            let clif = captured.get(function).expect("view callee CLIF");
            assert!(
                !clif.contains("bxor") && !clif.contains("call fn"),
                "{function} still looks storage up by name in AOT:\n{clif}"
            );
        }

        #[cfg(windows)]
        if let Some(link_config) = resolve_link_config_for_smoke() {
            assert_eq!(
                run_linked_i32_noarg_fixture(&process, "main", "view_addresses", &link_config),
                Some(2 + 320 + 102000 + 4000000 + 90000000)
            );
        }
    }

    #[test]
    fn aot_range_facts_elide_clamped_loop_checks_only() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "ranges.stasis",
            "struct Batch { count: i32; x: i32[8]; }\nglobal batch: Batch;\nfunction clamped(): i32 { let total: i32 = 0; let n: i32 = batch.count; if (n < 0) { n = 0; } if (n > 8) { n = 8; } for (let i: i32 = 0; i < n; i += 1) { total += batch.x[i]; } return total; }\nfunction unclamped(): i32 { let total: i32 = 0; let n: i32 = batch.count; if (n < 0) { n = 0; } for (let i: i32 = 0; i < n; i += 1) { total += batch.x[i]; } return total; }\nfunction main(): i32 { return clamped() + unclamped(); }\n",
        );
        let captured = capture_aot_clif_by_function(&mut process);
        let clamped = captured.get("clamped").expect("clamped CLIF");
        let unclamped = captured.get("unclamped").expect("unclamped CLIF");
        assert!(
            !clamped.contains("trapz"),
            "clamped AOT loop retained bounds trap:\n{clamped}"
        );
        assert!(
            unclamped.contains("trapz"),
            "unclamped AOT loop omitted fatal check:\n{unclamped}"
        );
    }

    #[test]
    fn aot_direct_array_single_comparison_still_rejects_both_ends() {
        for (label, index) in [
            ("negative_direct_index", "0 - 1"),
            ("capacity_direct_index", "8"),
        ] {
            let mut process = AotProcess::new();
            process.upsert_file(
                "direct_bounds.stasis",
                format!("global values: i32[8];\nfunction read(index: i32): i32 {{ return values[index]; }}\nfunction main(): i32 {{ return read({index}); }}\n"),
            );
            let captured = capture_aot_clif_by_function(&mut process);
            let clif = captured.get("read").expect("read CLIF");
            assert_eq!(clif.matches("icmp").count(), 1, "{label}:\n{clif}");
            assert!(clif.contains("icmp ult"), "{label}:\n{clif}");

            #[cfg(windows)]
            if let Some(link_config) = resolve_link_config_for_smoke() {
                let status =
                    run_linked_i32_noarg_fixture_status(&process, "main", label, &link_config, &[])
                        .expect("link direct-index AOT fixture");
                assert!(
                    !status.success(),
                    "{label}: out-of-range runtime index completed in AOT executable"
                );
            }
        }
    }

    #[test]
    fn aot_static_struct_view_uses_one_unsigned_bounds_comparison() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "bounds.stasis",
            "struct Draw { x: f32; y: f32; opacity: i32; }\nglobal draws: Draw[4];\nfunction write(index: i32): i32 {\n    let draw: Draw = draws[index];\n    draw.x = 1.0;\n    draw.y = 2.0;\n    draw.opacity = 255;\n    return draw.opacity;\n}\nfunction main(): i32 { return write(0 - 1); }\n",
        );
        let captured = capture_aot_clif_by_function(&mut process);
        let clif = captured.get("write").expect("write CLIF");
        assert_eq!(
            clif.matches("trapz").count(),
            1,
            "static struct view did not consolidate AOT bounds checks:\n{clif}"
        );
        assert_eq!(
            clif.matches("icmp").count(),
            1,
            "known non-negative static length retained a redundant signed AOT comparison:\n{clif}"
        );
        assert!(
            clif.contains("icmp ult"),
            "static struct view AOT bounds check must retain the unsigned upper-bound comparison:\n{clif}"
        );

        #[cfg(windows)]
        if let Some(link_config) = resolve_link_config_for_smoke() {
            let status = run_linked_i32_noarg_fixture_status(
                &process,
                "main",
                "negative_static_struct_index",
                &link_config,
                &[],
            )
            .expect("link negative-index AOT fixture");
            assert!(
                !status.success(),
                "negative runtime index unexpectedly completed in AOT executable"
            );
        }
    }

    #[test]
    fn aot_dynamic_global_array_index_needs_no_hash_helper() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "dynamic_global_array.stasis",
            "global values: i32[2];\nfunction read(index: i32, a: i32, b: i32, c: i32): i32 { return values[index]; }\nfunction main(): i32 { values[1] = 9; return read(1, 0, 0, 0); }\n",
        );

        process
            .compile()
            .expect("compile dynamic global array AOT fixture");
        // A dynamic index reads the array at its address after a bounds
        // check; no helper that finds storage by name hash is even declared.
        let hashed = undefined_runtime_symbols(&process)
            .into_iter()
            .filter(|name| {
                name.starts_with("stasis_jit_global_") || name == "stasis_jit_collection_i32_load"
            })
            .collect::<Vec<_>>();
        assert!(
            hashed.is_empty(),
            "name-hash helpers referenced: {hashed:?}"
        );
    }

    fn undefined_runtime_symbols(process: &AotProcess) -> BTreeSet<String> {
        process
            .object_bytes
            .iter()
            .flat_map(|bytes| {
                let object = File::parse(bytes.as_slice()).expect("parse AOT object");
                object
                    .symbols()
                    .filter(|symbol| symbol.is_undefined())
                    .filter_map(|symbol| symbol.name().ok().map(str::to_string))
                    .filter(|name| name.starts_with("stasis_jit_"))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[test]
    fn pure_aot_function_exposes_no_runtime_helper_symbols() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "pure.stasis",
            "function main(): i32 { let x: f32 = 10.0 + 2.5; if (x == 12.5) { return 0; } return 1; }\n",
        );
        process.compile().expect("compile pure AOT fixture");

        assert_eq!(undefined_runtime_symbols(&process), BTreeSet::new());
    }

    #[test]
    fn print_aot_function_exposes_only_referenced_runtime_helper_symbol() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "print.stasis",
            "function main(): i32 { print_int(7); return 0; }\n",
        );
        process.compile().expect("compile print AOT fixture");

        assert_eq!(
            undefined_runtime_symbols(&process),
            BTreeSet::from(["stasis_jit_print_i32".to_string()])
        );
    }

    #[test]
    fn selectively_profiled_aot_exposes_hooks_only_for_named_function() {
        let mut process = AotProcess::new();
        process
            .set_profile_functions(["helper".to_string()])
            .expect("configure AOT profiler");
        process.upsert_file(
            "profile.stasis",
            "function helper(): i32 { return 7; }\nfunction main(): i32 { return helper(); }\n",
        );
        process.compile().expect("compile profiled AOT fixture");

        assert_eq!(
            undefined_runtime_symbols(&process),
            BTreeSet::from([
                "stasis_jit_profile_frame_enter".to_string(),
                "stasis_jit_profile_frame_leave".to_string(),
            ])
        );
    }

    #[test]
    fn standalone_aot_storage_defines_and_registers_direct_symbols() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "storage.stasis",
            "global count: i32;\nglobal ints: i32[2];\nglobal bytes: u8[3];\nfunction main(): i32 { count = 1; ints[0] = 2; bytes[0] = 3; return 0; }\n",
        );
        process.compile().expect("compile");
        let (bytes, wrapper) = process
            .compile_standalone_storage_object("aot_fn_0")
            .expect("storage object")
            .expect("storage required");
        let object = File::parse(bytes.as_slice()).expect("parse storage object");
        let symbols: BTreeSet<String> = object
            .symbols()
            .filter_map(|symbol| symbol.name().ok().map(str::to_string))
            .collect();

        assert_eq!(wrapper, "stasis_aot_standalone_entry");
        for expected in [
            "stasis_state_scalar__count",
            "stasis_state_array__ints",
            "stasis_state_array__bytes",
            "stasis_aot_standalone_entry",
            "stasis_jit_register_global_i32_ptr",
            "stasis_jit_register_global_i32_array",
            "stasis_jit_register_global_u8_array",
            "aot_fn_0",
        ] {
            assert!(
                symbols.contains(expected),
                "standalone storage object missing symbol '{expected}': {symbols:?}"
            );
        }
        #[cfg(windows)]
        assert!(
            symbols.contains("ExitProcess"),
            "native Windows wrapper must terminate with the Stasis result: {symbols:?}"
        );
    }

    #[test]
    fn standalone_aot_storage_encodes_typed_defaults_and_refreshes_without_layout_change() {
        let mut process = AotProcess::new();
        process.set_required_emit_roots(&["main".to_string()]);
        process.upsert_file("field_defaults.stasis", STRUCT_FIELD_DEFAULTS_FIXTURE);
        process
            .compile()
            .expect("compile field-default AOT fixture");
        let initial_layout_digest = process
            .program_snapshot()
            .expect("initial field-default snapshot")
            .layout_digest();

        let (bytes, _) = process
            .compile_standalone_storage_object("aot_fn_0")
            .expect("standalone storage object")
            .expect("field defaults require standalone storage");
        let object = File::parse(bytes.as_slice()).expect("parse field-default storage object");
        // Struct fields live in their instance's state block.
        let scalar = |path: &str, expected_len: usize| {
            standalone_field_bytes(
                &process,
                &object,
                AotStorageSymbolKind::Scalar,
                path,
                "",
                expected_len,
            )
        };
        let lane = |field: &str, expected_len: usize| {
            standalone_field_bytes(
                &process,
                &object,
                AotStorageSymbolKind::Array,
                "actors",
                field,
                expected_len,
            )
        };

        assert_eq!(scalar("world.tuning.health", 4), 11_i32.to_le_bytes());
        assert_eq!(
            scalar("world.tuning.rate_f32", 4),
            0x3dcccccd_u32.to_le_bytes()
        );
        assert_eq!(
            scalar("world.tuning.rate_f64", 8),
            0x3fb999999999999a_u64.to_le_bytes()
        );
        assert_eq!(
            scalar("world.tuning.negative_zero_f32", 4),
            0x80000000_u32.to_le_bytes()
        );
        assert_eq!(
            scalar("world.tuning.negative_zero_f64", 8),
            0x8000000000000000_u64.to_le_bytes()
        );
        assert_eq!(scalar("world.tuning.enabled", 4), [1, 0, 0, 0]);
        assert_eq!(scalar("world.mode", 4), 9_i32.to_le_bytes());
        assert_eq!(scalar("world.tuning.length", 4), 23_i32.to_le_bytes());
        assert_eq!(scalar("world.tuning.max_length", 4), 29_i32.to_le_bytes());
        assert_eq!(scalar("actors.max_length", 4), 2_i32.to_le_bytes());
        assert_eq!(scalar("world.tuning.no_default", 4), [0, 0, 0, 0]);
        assert_eq!(lane("tuning.health", 8), [7, 0, 0, 0, 7, 0, 0, 0]);
        assert_eq!(
            lane("tuning.rate_f32", 8),
            [0xcd, 0xcc, 0xcc, 0x3d, 0xcd, 0xcc, 0xcc, 0x3d]
        );
        assert_eq!(
            lane("tuning.rate_f64", 16),
            [
                0x9a, 0x99, 0x99, 0x99, 0x99, 0x99, 0xb9, 0x3f, 0x9a, 0x99, 0x99, 0x99, 0x99, 0x99,
                0xb9, 0x3f,
            ]
        );
        assert_eq!(
            lane("tuning.negative_zero_f32", 8),
            [0, 0, 0, 0x80, 0, 0, 0, 0x80]
        );
        assert_eq!(
            lane("tuning.negative_zero_f64", 16),
            [0, 0, 0, 0, 0, 0, 0, 0x80, 0, 0, 0, 0, 0, 0, 0, 0x80]
        );
        assert_eq!(lane("tuning.enabled", 8), [1, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(lane("tuning.length", 8), [23, 0, 0, 0, 23, 0, 0, 0]);
        assert_eq!(lane("tuning.max_length", 8), [29, 0, 0, 0, 29, 0, 0, 0]);
        assert_eq!(lane("length", 8), [31, 0, 0, 0, 31, 0, 0, 0]);
        assert_eq!(lane("max_length", 8), [37, 0, 0, 0, 37, 0, 0, 0]);
        assert_eq!(lane("tuning.byte", 2), [17, 17]);
        assert_eq!(
            lane("tuning.flags", 8),
            [0x40, 0xe2, 0x01, 0, 0x40, 0xe2, 0x01, 0]
        );
        assert_eq!(lane("tuning.no_default", 8), [0; 8]);
        assert_eq!(lane("armor", 4), [1, 2, 1, 2]);

        let changed_default =
            STRUCT_FIELD_DEFAULTS_FIXTURE.replace("health: i32 = N;", "health: i32 = N + 10;");
        process.upsert_file("field_defaults.stasis", changed_default);
        process
            .compile()
            .expect("refresh default-only AOT compilation");
        assert_eq!(
            process
                .program_snapshot()
                .expect("refreshed field-default snapshot")
                .layout_digest(),
            initial_layout_digest,
            "declaration defaults do not change persistent state layout"
        );
        let (bytes, _) = process
            .compile_standalone_storage_object("aot_fn_0")
            .expect("refreshed standalone storage object")
            .expect("field defaults require standalone storage");
        let object = File::parse(bytes.as_slice()).expect("parse refreshed storage object");
        assert_eq!(
            standalone_field_bytes(
                &process,
                &object,
                AotStorageSymbolKind::Scalar,
                "world.tuning.health",
                "",
                4,
            ),
            21_i32.to_le_bytes(),
            "fresh standalone storage reflects the refreshed declaration default"
        );
        assert_eq!(
            standalone_field_bytes(
                &process,
                &object,
                AotStorageSymbolKind::Array,
                "actors",
                "tuning.health",
                8,
            ),
            [17, 0, 0, 0, 17, 0, 0, 0],
            "fresh SoA storage reflects the refreshed generic default"
        );
    }

    #[test]
    fn typed_grid_and_bitset_aot_storage_matches_jit_lane_lengths() {
        for (path, type_name, field, logical_capacity, expected_len) in [
            (
                "grid_storage_147",
                "grid<i32, 2, 3>",
                "values",
                6_i32,
                6_usize,
            ),
            ("bitset_storage_147", "bitset<33>", "words", 33_i32, 2_usize),
        ] {
            let source =
                format!("global {path}: {type_name};\nfunction main(): i32 {{ return 0; }}\n");
            let mut jit = JitProcess::new();
            jit.upsert_file("typed_grid_bitset_storage.stasis", source.clone());
            jit.compile().expect("typed grid/bitset JIT compile");

            let mut aot = AotProcess::new();
            aot.upsert_file("typed_grid_bitset_storage.stasis", source);
            aot.compile().expect("typed grid/bitset AOT compile");

            let jit_layout = jit.state_layout();
            let jit_collection = jit_layout
                .collections
                .iter()
                .find(|collection| collection.path == path)
                .expect("JIT typed collection layout");
            let jit_field = jit_collection
                .fields
                .iter()
                .find(|field_layout| field_layout.field == field)
                .expect("JIT typed lane layout");
            assert_eq!(jit_collection.capacity, logical_capacity);
            assert_eq!(jit_field.element_count, Some(expected_len as u64));

            let aot_layout = aot.state_layout();
            let aot_collection = aot_layout
                .collections
                .iter()
                .find(|collection| collection.path == path)
                .expect("AOT typed collection layout");
            assert_eq!(
                aot_collection, jit_collection,
                "JIT/AOT layout parity for {path}"
            );

            let snapshot = aot.program_snapshot().expect("typed collection snapshot");
            let bindings = build_aot_direct_storage_bindings(
                &snapshot.analysis.global_path_types,
                &snapshot.analysis.collection_infos,
                snapshot.typed_collection_descriptors(),
                snapshot.types(),
            )
            .expect("typed grid/bitset AOT direct storage plan");
            let binding = bindings
                .arrays
                .get(&(path.to_string(), field.to_string()))
                .expect("typed lane AOT direct storage binding");
            assert_eq!(binding.static_len, Some(expected_len));
            assert_eq!(binding.storage_bytes, 4);

            let (bytes, _) = aot
                .compile_standalone_storage_object("aot_fn_0")
                .expect("standalone typed grid/bitset storage object")
                .expect("typed grid/bitset storage required");
            let object = File::parse(bytes.as_slice()).expect("parse typed storage object");
            let symbol_name = aot_storage_symbol(AotStorageSymbolKind::Array, path, field);
            let symbol = object
                .symbols()
                .find(|symbol| symbol.name().ok() == Some(symbol_name.as_str()))
                .unwrap_or_else(|| panic!("missing standalone storage symbol '{symbol_name}'"));
            let section_index = symbol
                .section_index()
                .expect("typed storage symbol section");
            let section = object
                .section_by_index(section_index)
                .expect("typed storage symbol section data");
            assert_eq!(
                section.size(),
                u64::try_from(expected_len * 4).expect("typed storage size"),
                "standalone AOT storage section must use {path}.{field} lane length"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn linked_aot_matches_jit_for_grid_and_bitset_operations() {
        let source = "global grid_aot_147: grid<i32, 2, 3>;\n\
                      global bits_aot_147: bitset<33>;\n\
                      function main(): i32 {\n\
                          grid_aot_147.clear();\n\
                          let result: i32 = grid_aot_147.capacity();\n\
                          if (grid_aot_147.can_access(1, 2)) { grid_aot_147.set(1, 2, 41); }\n\
                          if (grid_aot_147.can_access(1, 2)) { result += grid_aot_147.get(1, 2); }\n\
                          grid_aot_147.clear();\n\
                          if (grid_aot_147.can_access(1, 2)) { result += grid_aot_147.get(1, 2); }\n\
                          bits_aot_147.clear();\n\
                          result += bits_aot_147.capacity();\n\
                          if (bits_aot_147.can_access(0)) { bits_aot_147.set(0, true); }\n\
                          if (bits_aot_147.can_access(31)) { bits_aot_147.set(31, true); }\n\
                          if (bits_aot_147.can_access(32)) { bits_aot_147.set(32, true); }\n\
                          if (bits_aot_147.can_access(0)) { if (bits_aot_147.test(0)) { result += 1; } }\n\
                          if (bits_aot_147.can_access(31)) { if (bits_aot_147.test(31)) { result += 10; } }\n\
                          if (bits_aot_147.can_access(32)) { if (bits_aot_147.test(32)) { result += 100; } }\n\
                          if (bits_aot_147.can_access(-1)) { result += 1000; }\n\
                          if (bits_aot_147.can_access(33)) { result += 2000; }\n\
                          bits_aot_147.clear();\n\
                          if (bits_aot_147.can_access(0)) { if (bits_aot_147.test(0)) { result += 4000; } }\n\
                          return result;\n\
                      }\n";
        let mut jit = JitProcess::new();
        jit.upsert_file("typed_grid_bitset_linked.stasis", source);
        jit.compile().expect("typed grid/bitset JIT compile");
        let jit_result = jit
            .execute_i32_noarg_by_name("main")
            .expect("typed grid/bitset JIT execution");
        assert_eq!(jit_result, 191);

        let mut aot = AotProcess::new();
        aot.upsert_file("typed_grid_bitset_linked.stasis", source);
        aot.compile().expect("typed grid/bitset AOT compile");
        let Some(link_config) = resolve_link_config_for_smoke() else {
            eprintln!("skipping linked typed grid/bitset fixture: no Windows linker found");
            return;
        };
        let Some(aot_result) = run_linked_i32_noarg_fixture(
            &aot,
            "main",
            "typed_grid_bitset_operations",
            &link_config,
        ) else {
            return;
        };
        assert_eq!(aot_result, jit_result, "linked AOT/JIT operation parity");
    }

    #[test]
    fn typed_pool_aot_storage_plan_and_symbols_match_jit_lanes() {
        for capacity in [2_u32, 0_u32] {
            let mut process = AotProcess::new();
            process.upsert_file(
                "typed_pool_storage.stasis",
                format!(
                    "global actors: pool<i32, {capacity}>;\nfunction main(): i32 {{ return 0; }}\n"
                ),
            );
            process.compile().expect("typed pool AOT compile");

            let snapshot = process.program_snapshot().expect("typed pool snapshot");
            let descriptor = snapshot
                .typed_collection_descriptors()
                .get("actors")
                .expect("typed pool descriptor");
            assert_eq!(descriptor.capacity, capacity);
            assert_eq!(
                descriptor.canonical_type_name(snapshot.types()),
                format!("pool<i32, {capacity}>")
            );

            let bindings = build_aot_direct_storage_bindings(
                &snapshot.analysis.global_path_types,
                &snapshot.analysis.collection_infos,
                snapshot.typed_collection_descriptors(),
                snapshot.types(),
            )
            .expect("typed pool AOT direct storage plan");
            assert!(matches!(
                bindings.scalars.get("actors.count"),
                Some(DirectStorageBinding::Symbol(symbol))
                    if symbol == &aot_storage_symbol(
                        AotStorageSymbolKind::Scalar,
                        "actors.count",
                        "",
                    )
            ));
            assert!(!bindings.scalars.contains_key("actors"));
            let values = bindings
                .arrays
                .get(&(String::from("actors"), String::from("values")))
                .expect("typed pool values array binding");
            match &values.slot {
                DirectStorageBinding::Symbol(symbol) => assert_eq!(
                    symbol,
                    &aot_storage_symbol(AotStorageSymbolKind::Array, "actors", "values")
                ),
                DirectStorageBinding::Absolute(_) | DirectStorageBinding::SymbolOffset(..) => {
                    panic!("AOT typed pool values lane must use its own symbol binding")
                }
            }
            assert_eq!(values.static_len, Some(capacity as usize));
            assert_eq!(values.storage_bytes, 4);
            assert_eq!(bindings.arrays.len(), 1);

            let (bytes, _) = process
                .compile_standalone_storage_object("aot_fn_0")
                .expect("standalone typed pool storage object")
                .expect("typed pool storage required");
            let object = File::parse(bytes.as_slice()).expect("parse typed pool storage object");
            let symbols: BTreeSet<String> = object
                .symbols()
                .filter_map(|symbol| symbol.name().ok().map(str::to_string))
                .collect();
            for expected in [
                aot_storage_symbol(AotStorageSymbolKind::Scalar, "actors.count", ""),
                aot_storage_symbol(AotStorageSymbolKind::Array, "actors", "values"),
                "stasis_jit_register_global_i32_ptr".to_string(),
                "stasis_jit_register_global_i32_array".to_string(),
            ] {
                assert!(
                    symbols.contains(&expected),
                    "typed pool storage object missing '{expected}' for capacity {capacity}: {symbols:?}"
                );
            }
            assert!(
                !symbols.contains(&aot_storage_symbol(
                    AotStorageSymbolKind::Scalar,
                    "actors",
                    ""
                )),
                "typed pool root must not be emitted as a scalar storage symbol"
            );
        }
    }

    #[test]
    fn typed_stable_pool_aot_storage_plan_and_symbols_match_jit_lanes() {
        for _ in [()] {
            for capacity in [2_u32, 0_u32] {
                let mut process = AotProcess::new();
                process.upsert_file(
                    "typed_stable_pool_storage.stasis",
                    format!(
                        "global actors: stable_pool<i32, {capacity}>;\nfunction main(): i32 {{ return 0; }}\n"
                    ),
                );
                process.compile().expect("typed stable-pool AOT compile");

                let snapshot = process
                    .program_snapshot()
                    .expect("typed stable-pool snapshot");
                let descriptor = snapshot
                    .typed_collection_descriptors()
                    .get("actors")
                    .expect("typed stable-pool descriptor");
                assert_eq!(
                    descriptor.canonical_type_name(snapshot.types()),
                    format!("stable_pool<i32, {capacity}>")
                );
                let bindings = build_aot_direct_storage_bindings(
                    &snapshot.analysis.global_path_types,
                    &snapshot.analysis.collection_infos,
                    snapshot.typed_collection_descriptors(),
                    snapshot.types(),
                )
                .expect("typed stable-pool AOT direct storage plan");
                assert!(matches!(
                    bindings.scalars.get("actors.count"),
                    Some(DirectStorageBinding::Symbol(symbol))
                        if symbol == &aot_storage_symbol(
                            AotStorageSymbolKind::Scalar,
                            "actors.count",
                            "",
                        )
                ));
                assert!(!bindings.scalars.contains_key("actors"));
                assert_eq!(bindings.scalars.len(), 1);
                let occupied = bindings
                    .arrays
                    .get(&(String::from("actors"), String::from("occupied")))
                    .expect("typed stable-pool occupied array binding");
                assert!(matches!(
                    &occupied.slot,
                    DirectStorageBinding::Symbol(symbol)
                        if symbol == &aot_storage_symbol(
                            AotStorageSymbolKind::Array,
                            "actors",
                            "occupied",
                        )
                ));
                assert_eq!(occupied.static_len, Some(capacity as usize));
                assert_eq!(occupied.storage_bytes, 1);
                let values = bindings
                    .arrays
                    .get(&(String::from("actors"), String::from("values")))
                    .expect("typed stable-pool values array binding");
                assert!(matches!(
                    &values.slot,
                    DirectStorageBinding::Symbol(symbol)
                        if symbol == &aot_storage_symbol(
                            AotStorageSymbolKind::Array,
                            "actors",
                            "values",
                        )
                ));
                assert_eq!(values.static_len, Some(capacity as usize));
                assert_eq!(values.storage_bytes, 4);
                assert_eq!(bindings.arrays.len(), 2);

                let (bytes, _) = process
                    .compile_standalone_storage_object("aot_fn_0")
                    .expect("standalone typed stable-pool storage object")
                    .expect("typed stable-pool storage required");
                let object =
                    File::parse(bytes.as_slice()).expect("parse typed stable-pool storage object");
                let symbols: BTreeSet<String> = object
                    .symbols()
                    .filter_map(|symbol| symbol.name().ok().map(str::to_string))
                    .collect();
                for expected in [
                    aot_storage_symbol(AotStorageSymbolKind::Scalar, "actors.count", ""),
                    aot_storage_symbol(AotStorageSymbolKind::Array, "actors", "occupied"),
                    aot_storage_symbol(AotStorageSymbolKind::Array, "actors", "values"),
                ] {
                    assert!(
                        symbols.contains(&expected),
                        "typed stable-pool storage object missing '{expected}' capacity {capacity}: {symbols:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn typed_map_and_set_aot_storage_plan_and_symbols_match_jit_lanes() {
        for kind in ["map", "set"] {
            for _ in [()] {
                for capacity in [3_u32, 0_u32] {
                    let mut process = AotProcess::new();
                    let declaration = match kind {
                        "map" => format!("global collection: map<i32, i32, {capacity}>;"),
                        "set" => format!("global collection: set<i32, {capacity}>;"),
                        _ => unreachable!(),
                    };
                    process.upsert_file(
                        "typed_map_set_storage.stasis",
                        format!("{declaration}\nfunction main(): i32 {{ return 0; }}\n"),
                    );
                    process.compile().expect("typed map/set AOT compile");

                    let snapshot = process
                        .program_snapshot()
                        .expect("typed map/set AOT snapshot");
                    let descriptor = snapshot
                        .typed_collection_descriptors()
                        .get("collection")
                        .expect("typed map/set descriptor");
                    assert_eq!(
                        descriptor.canonical_type_name(snapshot.types()),
                        match kind {
                            "map" => format!("map<i32, i32, {capacity}>"),
                            "set" => format!("set<i32, {capacity}>"),
                            _ => unreachable!(),
                        }
                    );

                    let bindings = build_aot_direct_storage_bindings(
                        &snapshot.analysis.global_path_types,
                        &snapshot.analysis.collection_infos,
                        snapshot.typed_collection_descriptors(),
                        snapshot.types(),
                    )
                    .expect("typed map/set AOT direct storage plan");
                    assert!(matches!(
                        bindings.scalars.get("collection.count"),
                        Some(DirectStorageBinding::Symbol(symbol))
                            if symbol == &aot_storage_symbol(
                                AotStorageSymbolKind::Scalar,
                                "collection.count",
                                "",
                            )
                    ));
                    assert_eq!(bindings.scalars.len(), 1);

                    let expected_arrays: &[(&str, u8)] = match kind {
                        "map" => &[("occupied", 1), ("keys", 4), ("values", 4)],
                        "set" => &[("occupied", 1), ("keys", 4)],
                        _ => unreachable!(),
                    };
                    assert_eq!(bindings.arrays.len(), expected_arrays.len());
                    for (field, storage_bytes) in expected_arrays {
                        let lane = bindings
                            .arrays
                            .get(&(String::from("collection"), String::from(*field)))
                            .unwrap_or_else(|| panic!("missing {kind} {field} lane"));
                        assert!(matches!(
                            &lane.slot,
                            DirectStorageBinding::Symbol(symbol)
                                if symbol == &aot_storage_symbol(
                                    AotStorageSymbolKind::Array,
                                    "collection",
                                    field,
                                )
                        ));
                        assert_eq!(lane.static_len, Some(capacity as usize));
                        assert_eq!(lane.storage_bytes, *storage_bytes);
                    }

                    let (bytes, _) = process
                        .compile_standalone_storage_object("aot_fn_0")
                        .expect("standalone typed map/set storage object")
                        .expect("typed map/set storage required");
                    let object =
                        File::parse(bytes.as_slice()).expect("parse typed map/set storage object");
                    let symbols: BTreeSet<String> = object
                        .symbols()
                        .filter_map(|symbol| symbol.name().ok().map(str::to_string))
                        .collect();
                    assert!(
                        symbols.contains(&aot_storage_symbol(
                            AotStorageSymbolKind::Scalar,
                            "collection.count",
                            "",
                        )),
                        "typed {kind} count symbol missing capacity {capacity}: {symbols:?}"
                    );
                    for (field, _) in expected_arrays {
                        assert!(
                            symbols.contains(&aot_storage_symbol(
                                AotStorageSymbolKind::Array,
                                "collection",
                                field,
                            )),
                            "typed {kind} {field} symbol missing capacity {capacity}: {symbols:?}"
                        );
                    }
                    assert!(
                        symbols.contains("stasis_jit_register_global_u8_array"),
                        "typed {kind} occupancy registration symbol missing: {symbols:?}"
                    );
                    assert!(
                        symbols.contains("stasis_jit_register_global_i32_array"),
                        "typed {kind} i32 array registration symbol missing: {symbols:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn typed_queue_aot_storage_plan_and_symbols_match_jit_lanes() {
        for _ in [()] {
            for capacity in [2_u32, 0_u32] {
                let mut process = AotProcess::new();
                process.upsert_file(
                    "typed_queue_storage.stasis",
                    format!(
                        "global actors: queue<i32, {capacity}>;\nfunction main(): i32 {{ return 0; }}\n"
                    ),
                );
                process.compile().expect("typed queue AOT compile");

                let snapshot = process.program_snapshot().expect("typed queue snapshot");
                let descriptor = snapshot
                    .typed_collection_descriptors()
                    .get("actors")
                    .expect("typed queue descriptor");
                assert_eq!(descriptor.capacity, capacity);
                assert_eq!(
                    descriptor.canonical_type_name(snapshot.types()),
                    format!("queue<i32, {capacity}>")
                );
                let bindings = build_aot_direct_storage_bindings(
                    &snapshot.analysis.global_path_types,
                    &snapshot.analysis.collection_infos,
                    snapshot.typed_collection_descriptors(),
                    snapshot.types(),
                )
                .expect("typed queue AOT direct storage plan");
                for metadata in ["count", "head"] {
                    let path = format!("actors.{metadata}");
                    assert!(matches!(
                        bindings.scalars.get(&path),
                        Some(DirectStorageBinding::Symbol(symbol))
                            if symbol == &aot_storage_symbol(
                                AotStorageSymbolKind::Scalar,
                                &path,
                                "",
                            )
                    ));
                }
                assert!(!bindings.scalars.contains_key("actors"));
                assert_eq!(bindings.scalars.len(), 2);
                let values = bindings
                    .arrays
                    .get(&(String::from("actors"), String::from("values")))
                    .expect("typed queue values array binding");
                assert!(matches!(
                    &values.slot,
                    DirectStorageBinding::Symbol(symbol)
                        if symbol == &aot_storage_symbol(
                            AotStorageSymbolKind::Array,
                            "actors",
                            "values",
                        )
                ));
                assert_eq!(values.static_len, Some(capacity as usize));
                assert_eq!(values.storage_bytes, 4);
                assert_eq!(bindings.arrays.len(), 1);

                let (bytes, _) = process
                    .compile_standalone_storage_object("aot_fn_0")
                    .expect("standalone typed queue storage object")
                    .expect("typed queue storage required");
                let object =
                    File::parse(bytes.as_slice()).expect("parse typed queue storage object");
                let symbols: BTreeSet<String> = object
                    .symbols()
                    .filter_map(|symbol| symbol.name().ok().map(str::to_string))
                    .collect();
                for expected in [
                    aot_storage_symbol(AotStorageSymbolKind::Scalar, "actors.count", ""),
                    aot_storage_symbol(AotStorageSymbolKind::Scalar, "actors.head", ""),
                    aot_storage_symbol(AotStorageSymbolKind::Array, "actors", "values"),
                ] {
                    assert!(
                        symbols.contains(&expected),
                        "typed queue storage object missing '{expected}' capacity {capacity}: {symbols:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn typed_priority_queue_aot_storage_plan_and_symbols_match_jit_lanes() {
        for _ in [()] {
            for capacity in [3_u32, 0_u32] {
                let mut process = AotProcess::new();
                process.upsert_file(
                    "typed_priority_queue_storage.stasis",
                    format!(
                        "global actors: priority_queue<i32, {capacity}>;\nfunction main(): i32 {{ return 0; }}\n"
                    ),
                );
                process.compile().expect("typed priority-queue AOT compile");

                let snapshot = process
                    .program_snapshot()
                    .expect("typed priority-queue AOT snapshot");
                let descriptor = snapshot
                    .typed_collection_descriptors()
                    .get("actors")
                    .expect("typed priority-queue descriptor");
                assert_eq!(descriptor.capacity, capacity);
                assert_eq!(
                    descriptor.canonical_type_name(snapshot.types()),
                    format!("priority_queue<i32, {capacity}>")
                );
                let bindings = build_aot_direct_storage_bindings(
                    &snapshot.analysis.global_path_types,
                    &snapshot.analysis.collection_infos,
                    snapshot.typed_collection_descriptors(),
                    snapshot.types(),
                )
                .expect("typed priority-queue AOT direct storage plan");
                for metadata in ["count", "next_order"] {
                    let path = format!("actors.{metadata}");
                    assert!(matches!(
                        bindings.scalars.get(&path),
                        Some(DirectStorageBinding::Symbol(symbol))
                            if symbol == &aot_storage_symbol(
                                AotStorageSymbolKind::Scalar,
                                &path,
                                "",
                            )
                    ));
                }
                assert_eq!(bindings.scalars.len(), 2);
                for field in ["priority", "order", "values"] {
                    let lane = bindings
                        .arrays
                        .get(&(String::from("actors"), String::from(field)))
                        .unwrap_or_else(|| panic!("missing priority-queue {field} lane"));
                    assert!(matches!(
                        &lane.slot,
                        DirectStorageBinding::Symbol(symbol)
                            if symbol == &aot_storage_symbol(
                                AotStorageSymbolKind::Array,
                                "actors",
                                field,
                            )
                    ));
                    assert_eq!(lane.static_len, Some(capacity as usize));
                    assert_eq!(lane.storage_bytes, 4);
                }
                assert_eq!(bindings.arrays.len(), 3);

                let (bytes, _) = process
                    .compile_standalone_storage_object("aot_fn_0")
                    .expect("standalone typed priority-queue storage object")
                    .expect("typed priority-queue storage required");
                let object = File::parse(bytes.as_slice())
                    .expect("parse typed priority-queue storage object");
                let symbols: BTreeSet<String> = object
                    .symbols()
                    .filter_map(|symbol| symbol.name().ok().map(str::to_string))
                    .collect();
                for expected in [
                    aot_storage_symbol(AotStorageSymbolKind::Scalar, "actors.count", ""),
                    aot_storage_symbol(AotStorageSymbolKind::Scalar, "actors.next_order", ""),
                    aot_storage_symbol(AotStorageSymbolKind::Array, "actors", "priority"),
                    aot_storage_symbol(AotStorageSymbolKind::Array, "actors", "order"),
                    aot_storage_symbol(AotStorageSymbolKind::Array, "actors", "values"),
                ] {
                    assert!(
                        symbols.contains(&expected),
                        "typed priority-queue storage object missing '{expected}' capacity {capacity}: {symbols:?}"
                    );
                }
                assert!(
                    symbols.contains("stasis_jit_register_global_i32_array"),
                    "typed priority-queue i32 array registration symbol missing: {symbols:?}"
                );
            }
        }
    }

    #[test]
    fn typed_ring_buffer_aot_storage_plan_and_symbols_match_jit_lanes() {
        for _ in [()] {
            for capacity in [2_u32, 0_u32] {
                let mut process = AotProcess::new();
                process.upsert_file(
                    "typed_ring_buffer_storage.stasis",
                    format!(
                        "global actors: ring_buffer<i32, {capacity}>;\nfunction main(): i32 {{ return 0; }}\n"
                    ),
                );
                process.compile().expect("typed ring-buffer AOT compile");

                let snapshot = process
                    .program_snapshot()
                    .expect("typed ring-buffer snapshot");
                let descriptor = snapshot
                    .typed_collection_descriptors()
                    .get("actors")
                    .expect("typed ring-buffer descriptor");
                assert_eq!(
                    descriptor.canonical_type_name(snapshot.types()),
                    format!("ring_buffer<i32, {capacity}>")
                );
                let bindings = build_aot_direct_storage_bindings(
                    &snapshot.analysis.global_path_types,
                    &snapshot.analysis.collection_infos,
                    snapshot.typed_collection_descriptors(),
                    snapshot.types(),
                )
                .expect("typed ring-buffer AOT direct storage plan");
                for metadata in ["count", "head"] {
                    let path = format!("actors.{metadata}");
                    assert!(matches!(
                        bindings.scalars.get(&path),
                        Some(DirectStorageBinding::Symbol(symbol))
                            if symbol == &aot_storage_symbol(
                                AotStorageSymbolKind::Scalar,
                                &path,
                                "",
                            )
                    ));
                }
                assert!(!bindings.scalars.contains_key("actors"));
                assert_eq!(bindings.scalars.len(), 2);
                let values = bindings
                    .arrays
                    .get(&(String::from("actors"), String::from("values")))
                    .expect("typed ring-buffer values array binding");
                assert!(matches!(
                    &values.slot,
                    DirectStorageBinding::Symbol(symbol)
                        if symbol == &aot_storage_symbol(
                            AotStorageSymbolKind::Array,
                            "actors",
                            "values",
                        )
                ));
                assert_eq!(values.static_len, Some(capacity as usize));
                assert_eq!(values.storage_bytes, 4);
                assert_eq!(bindings.arrays.len(), 1);

                let (bytes, _) = process
                    .compile_standalone_storage_object("aot_fn_0")
                    .expect("standalone typed ring-buffer storage object")
                    .expect("typed ring-buffer storage required");
                let object =
                    File::parse(bytes.as_slice()).expect("parse typed ring-buffer storage object");
                let symbols: BTreeSet<String> = object
                    .symbols()
                    .filter_map(|symbol| symbol.name().ok().map(str::to_string))
                    .collect();
                for expected in [
                    aot_storage_symbol(AotStorageSymbolKind::Scalar, "actors.count", ""),
                    aot_storage_symbol(AotStorageSymbolKind::Scalar, "actors.head", ""),
                    aot_storage_symbol(AotStorageSymbolKind::Array, "actors", "values"),
                ] {
                    assert!(
                        symbols.contains(&expected),
                        "typed ring-buffer storage object missing '{expected}' capacity {capacity}: {symbols:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn typed_queue_aot_head_storage_symbol_collision_is_rejected() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "typed_queue_head_collision.stasis",
            "global actors: queue<i32, 2>;\n\
             global actors__head: i32;\n\
             function main(): i32 { return 0; }\n",
        );

        let error = process
            .compile()
            .expect_err("queue head storage symbol collision must fail");
        match error {
            crate::compiler::CompileError::Backend(message) => {
                assert!(
                    message.contains("AOT direct storage symbol collision"),
                    "unexpected collision diagnostic: {message}"
                );
                assert!(
                    message.contains("stasis_state_scalar__actors__head"),
                    "collision diagnostic omitted head symbol: {message}"
                );
                assert!(
                    message.contains("actors.head"),
                    "missing queue lane: {message}"
                );
                assert!(
                    message.contains("actors__head"),
                    "missing colliding path: {message}"
                );
            }
            other => panic!("expected backend collision error, got {other:?}"),
        }
    }

    #[test]
    fn typed_pool_aot_storage_symbol_collisions_are_rejected() {
        for (fixture_name, extra_global, expected_symbol, expected_lanes) in [
            (
                "typed_pool_count_collision.stasis",
                "global actors__count: i32;",
                aot_storage_symbol(AotStorageSymbolKind::Scalar, "actors.count", ""),
                ["actors.count", "actors__count"],
            ),
            (
                "typed_pool_values_collision.stasis",
                "global actors__values: i32[2];",
                aot_storage_symbol(AotStorageSymbolKind::Array, "actors", "values"),
                ["actors.values", "actors__values"],
            ),
        ] {
            let mut process = AotProcess::new();
            process.upsert_file(
                fixture_name,
                format!(
                    "global actors: pool<i32, 2>;\n{extra_global}\nfunction main(): i32 {{ return 0; }}\n"
                ),
            );

            let error = process
                .compile()
                .expect_err("storage symbol collision must fail");
            match error {
                crate::compiler::CompileError::Backend(message) => {
                    assert!(
                        message.contains("AOT direct storage symbol collision"),
                        "unexpected collision diagnostic: {message}"
                    );
                    assert!(
                        message.contains(&expected_symbol),
                        "collision diagnostic omitted symbol {expected_symbol}: {message}"
                    );
                    for lane in expected_lanes {
                        assert!(
                            message.contains(lane),
                            "collision diagnostic omitted semantic lane {lane}: {message}"
                        );
                    }
                }
                other => panic!("expected backend collision error, got {other:?}"),
            }
        }
    }

    #[test]
    fn typed_pool_linked_aot_matches_jit_operation_sequence() {
        const SOURCE: &str = r#"global typed_pool_parity_147: pool<i32, 2>;
global typed_pool_lanes_147: pool<i32, 2>;
global typed_pool_zero_147: pool<i32, 0>;
function main(): i32 {
    let first: i32 = -1;
    if (typed_pool_parity_147.can_push()) { typed_pool_parity_147.push(10); first = 0; }
    let second: i32 = -1;
    if (typed_pool_parity_147.can_push()) { typed_pool_parity_147.push(20); second = 1; }
    let rejected: i32 = -1;
    if (typed_pool_parity_147.can_push()) { typed_pool_parity_147.push(30); rejected = 2; }
    let count_before: i32 = typed_pool_parity_147.count();
    let capacity: i32 = typed_pool_parity_147.capacity();
    let removed_code: i32 = 0;
    if (typed_pool_parity_147.can_remove(0)) { typed_pool_parity_147.remove(0); removed_code = 1; }
    let invalid_code: i32 = 0;
    if (typed_pool_parity_147.can_remove(9)) { typed_pool_parity_147.remove(9); invalid_code = 1; }
    let count_after: i32 = typed_pool_parity_147.count();
    typed_pool_parity_147.clear();
    let count_cleared: i32 = typed_pool_parity_147.count();
    return first * 1000000 + second * 100000 + rejected * 10000
        + count_before * 1000 + capacity * 100 + removed_code * 10
        + invalid_code * 2 + count_after + count_cleared;
}
function fill_lanes(): i32 {
    let first: i32 = -1;
    if (typed_pool_lanes_147.can_push()) { typed_pool_lanes_147.push(10); first = 0; }
    let second: i32 = -1;
    if (typed_pool_lanes_147.can_push()) { typed_pool_lanes_147.push(20); second = 1; }
    let rejected: i32 = -1;
    if (typed_pool_lanes_147.can_push()) { typed_pool_lanes_147.push(30); rejected = 2; }
    return first * 100 + second * 10 + rejected;
}
function remove_lanes(): i32 {
    if (typed_pool_lanes_147.can_remove(0)) { typed_pool_lanes_147.remove(0); return 1; }
    return 0;
}
function remove_invalid_lanes(): i32 {
    if (typed_pool_lanes_147.can_remove(9)) { typed_pool_lanes_147.remove(9); return 1; }
    return 0;
}
function clear_lanes(): i32 {
    typed_pool_lanes_147.clear();
    return typed_pool_lanes_147.count();
}
function zero_capacity(): i32 {
    let pushed: i32 = -1;
    if (typed_pool_zero_147.can_push()) { typed_pool_zero_147.push(7); pushed = 0; }
    let rejected_code: i32 = 0;
    if (pushed == -1) { rejected_code = 1; }
    let removed_code: i32 = 0;
    if (typed_pool_zero_147.can_remove(0)) { typed_pool_zero_147.remove(0); removed_code = 1; }
    typed_pool_zero_147.clear();
    return rejected_code * 1000 + removed_code * 100
        + typed_pool_zero_147.count() * 10
        + typed_pool_zero_147.capacity();
}
"#;
        const EXPECTED_MAIN: i32 = 92211;
        const EXPECTED_ZERO: i32 = 1000;

        let roots = [
            "main",
            "fill_lanes",
            "remove_lanes",
            "remove_invalid_lanes",
            "clear_lanes",
            "zero_capacity",
        ];
        let mut jit = JitProcess::new();
        jit.set_required_emit_roots(&roots.map(str::to_string));
        jit.upsert_file("typed_pool_parity_147.stasis", SOURCE);
        jit.compile().expect("typed pool JIT parity compile");

        assert_eq!(
            jit.execute_i32_noarg_by_name("main")
                .expect("typed pool JIT main"),
            EXPECTED_MAIN
        );
        assert_eq!(
            jit.read_i32_global_path("typed_pool_parity_147.count"),
            0,
            "main must clear the parity pool"
        );
        assert_eq!(
            jit.execute_i32_noarg_by_name("zero_capacity")
                .expect("typed pool JIT zero-capacity probe"),
            EXPECTED_ZERO
        );

        assert_eq!(
            jit.execute_i32_noarg_by_name("fill_lanes")
                .expect("typed pool JIT fill"),
            9
        );
        assert_eq!(jit.read_i32_global_path("typed_pool_lanes_147.count"), 2);
        assert_eq!(
            jit.read_global_collection_scalar("typed_pool_lanes_147", "values", 0)
                .expect("read first filled lane"),
            JitScalarValue::I32(10)
        );
        assert_eq!(
            jit.read_global_collection_scalar("typed_pool_lanes_147", "values", 1)
                .expect("read second filled lane"),
            JitScalarValue::I32(20)
        );
        assert_eq!(
            jit.execute_i32_noarg_by_name("remove_lanes")
                .expect("typed pool JIT swap-remove"),
            1
        );
        assert_eq!(jit.read_i32_global_path("typed_pool_lanes_147.count"), 1);
        assert_eq!(
            jit.read_global_collection_scalar("typed_pool_lanes_147", "values", 0)
                .expect("read swapped lane"),
            JitScalarValue::I32(20)
        );
        assert_eq!(
            jit.read_global_collection_scalar("typed_pool_lanes_147", "values", 1)
                .expect("read released lane"),
            JitScalarValue::I32(0)
        );
        assert_eq!(
            jit.execute_i32_noarg_by_name("remove_invalid_lanes")
                .expect("typed pool JIT invalid remove"),
            0
        );
        assert_eq!(
            jit.execute_i32_noarg_by_name("clear_lanes")
                .expect("typed pool JIT clear"),
            0
        );
        assert_eq!(jit.read_i32_global_path("typed_pool_lanes_147.count"), 0);
        for index in 0..2 {
            assert_eq!(
                jit.read_global_collection_scalar("typed_pool_lanes_147", "values", index)
                    .expect("read cleared lane"),
                JitScalarValue::I32(0)
            );
        }

        #[cfg(windows)]
        {
            let Some(link_config) = resolve_link_config_for_smoke() else {
                return;
            };
            let mut aot = AotProcess::new();
            aot.set_required_emit_roots(&roots.map(str::to_string));
            aot.upsert_file("typed_pool_parity_147.stasis", SOURCE);
            aot.compile().expect("typed pool AOT parity compile");

            let linked_main = run_linked_i32_noarg_fixture(
                &aot,
                "main",
                "typed_pool_operation_parity",
                &link_config,
            )
            .expect("linked typed pool main fixture");
            assert_eq!(
                linked_main, EXPECTED_MAIN,
                "linked AOT/JIT typed pool operation parity"
            );

            let linked_zero = run_linked_i32_noarg_fixture(
                &aot,
                "zero_capacity",
                "typed_pool_zero_capacity_parity",
                &link_config,
            )
            .expect("linked typed pool zero-capacity fixture");
            assert_eq!(
                linked_zero, EXPECTED_ZERO,
                "linked AOT/JIT zero-capacity typed pool parity"
            );
        }
    }

    #[test]
    fn typed_stable_pool_linked_aot_matches_jit_operation_sequence() {
        const SOURCE: &str = r#"global typed_stable_error_parity_147: stable_pool<i32, 3>;
global typed_stable_drop_parity_147: stable_pool<i32, 2>;
global typed_stable_zero_parity_147: stable_pool<i32, 0>;
function stable_error_sequence(): i32 {
    typed_stable_error_parity_147.clear();
    let first: i32 = -1;
    if (typed_stable_error_parity_147.can_insert()) { typed_stable_error_parity_147.insert(10); first = 0; }
    let second: i32 = -1;
    if (typed_stable_error_parity_147.can_insert()) { typed_stable_error_parity_147.insert(20); second = 1; }
    let third: i32 = -1;
    if (typed_stable_error_parity_147.can_insert()) { typed_stable_error_parity_147.insert(30); third = 2; }
    let full: i32 = -1;
    if (typed_stable_error_parity_147.can_insert()) { typed_stable_error_parity_147.insert(40); full = 3; }
    let removed: i32 = 0;
    if (typed_stable_error_parity_147.can_remove(1)) { typed_stable_error_parity_147.remove(1); removed = 1; }
    let invalid: i32 = 0;
    if (typed_stable_error_parity_147.can_remove(1)) { typed_stable_error_parity_147.remove(1); invalid += 100; }
    if (typed_stable_error_parity_147.can_remove(9)) { typed_stable_error_parity_147.remove(9); invalid += 10; }
    let reused: i32 = -1;
    if (typed_stable_error_parity_147.can_insert()) { typed_stable_error_parity_147.insert(40); reused = 1; }
    let count_after: i32 = typed_stable_error_parity_147.count();
    let capacity: i32 = typed_stable_error_parity_147.capacity();
    typed_stable_error_parity_147.clear();
    let cleared: i32 = typed_stable_error_parity_147.count();
    return first * 1000000 + second * 100000 + third * 10000 + full * 1000
        + removed * 100 + invalid + reused + count_after * 10 + capacity + cleared;
}
function stable_drop_sequence(): i32 {
    typed_stable_drop_parity_147.clear();
    let first: i32 = -1;
    if (typed_stable_drop_parity_147.can_insert()) { typed_stable_drop_parity_147.insert(1); first = 0; }
    let second: i32 = -1;
    if (typed_stable_drop_parity_147.can_insert()) { typed_stable_drop_parity_147.insert(2); second = 1; }
    let rejected: i32 = -1;
    if (typed_stable_drop_parity_147.can_insert()) { typed_stable_drop_parity_147.insert(3); rejected = 2; }
    let count: i32 = typed_stable_drop_parity_147.count();
    let capacity: i32 = typed_stable_drop_parity_147.capacity();
    typed_stable_drop_parity_147.clear();
    let cleared: i32 = typed_stable_drop_parity_147.count();
    return first * 1000000 + second * 100000 + rejected * 10000
        + count * 100 + capacity * 10 + cleared;
}
function stable_zero_capacity(): i32 {
    typed_stable_zero_parity_147.clear();
    let inserted: i32 = -1;
    if (typed_stable_zero_parity_147.can_insert()) { typed_stable_zero_parity_147.insert(7); inserted = 0; }
    let removed: i32 = 0;
    if (typed_stable_zero_parity_147.can_remove(0)) { typed_stable_zero_parity_147.remove(0); removed = 1; }
    let count: i32 = typed_stable_zero_parity_147.count();
    let capacity: i32 = typed_stable_zero_parity_147.capacity();
    typed_stable_zero_parity_147.clear();
    let cleared: i32 = typed_stable_zero_parity_147.count();
    return inserted + removed * 10 + count * 100 + capacity * 1000 + cleared;
}
"#;
        const ROOTS: [&str; 3] = [
            "stable_error_sequence",
            "stable_drop_sequence",
            "stable_zero_capacity",
        ];
        const EXPECTED: [i32; 3] = [119_134, 90_220, -1];

        let mut jit = JitProcess::new();
        jit.set_required_emit_roots(&ROOTS.map(str::to_string));
        jit.upsert_file("typed_stable_pool_parity_147.stasis", SOURCE);
        jit.compile().expect("typed stable-pool JIT parity compile");
        for (root, expected) in ROOTS.into_iter().zip(EXPECTED) {
            assert_eq!(
                jit.execute_i32_noarg_by_name(root)
                    .unwrap_or_else(|_| panic!("typed stable-pool JIT root {root}")),
                expected,
                "typed stable-pool JIT operation oracle for {root}"
            );
        }

        #[cfg(windows)]
        {
            let Some(link_config) = resolve_link_config_for_smoke() else {
                return;
            };
            let mut aot = AotProcess::new();
            aot.set_required_emit_roots(&ROOTS.map(str::to_string));
            aot.upsert_file("typed_stable_pool_parity_147.stasis", SOURCE);
            aot.compile().expect("typed stable-pool AOT parity compile");

            for (root, expected) in ROOTS.into_iter().zip(EXPECTED) {
                let linked = run_linked_i32_noarg_fixture(
                    &aot,
                    root,
                    &format!("typed_stable_pool_{root}_parity"),
                    &link_config,
                )
                .unwrap_or_else(|| panic!("linked typed stable-pool root {root}"));
                assert_eq!(
                    linked, expected,
                    "linked AOT/JIT typed stable-pool operation parity for {root}"
                );
            }
        }
    }

    #[test]
    fn typed_map_and_set_linked_aot_matches_jit_operation_sequence() {
        const SOURCE: &str = r#"global typed_map_error_parity_147: map<i32, i32, 3>;
global typed_map_drop_parity_147: map<i32, i32, 3>;
global typed_map_zero_parity_147: map<i32, i32, 0>;
global typed_set_error_parity_147: set<i32, 3>;
global typed_set_drop_parity_147: set<i32, 3>;
global typed_set_zero_parity_147: set<i32, 0>;
function map_sequence(): i32 {
    if (typed_map_error_parity_147.can_put(1)) { typed_map_error_parity_147.put(1, 10); }
    if (typed_map_error_parity_147.can_put(2)) { typed_map_error_parity_147.put(2, 20); }
    if (typed_map_error_parity_147.can_put(3)) { typed_map_error_parity_147.put(3, 30); }
    let before_update: i32 = 0;
    if (typed_map_error_parity_147.can_get(2)) { before_update = typed_map_error_parity_147.get(2); }
    if (typed_map_error_parity_147.can_put(2)) { typed_map_error_parity_147.put(2, 25); }
    let after_update: i32 = 0;
    if (typed_map_error_parity_147.can_get(2)) { after_update = typed_map_error_parity_147.get(2); }
    if (typed_map_error_parity_147.can_put(4)) { typed_map_error_parity_147.put(4, 40); }
    let full_contains: i32 = 0;
    if (typed_map_error_parity_147.contains(4)) { full_contains = 1; }
    let removed: i32 = 0;
    if (typed_map_error_parity_147.can_remove(2)) { typed_map_error_parity_147.remove(2); removed = 1; }
    let missing_after_remove: i32 = 0;
    if (typed_map_error_parity_147.can_get(2)) { missing_after_remove = typed_map_error_parity_147.get(2); }
    if (typed_map_error_parity_147.can_put(4)) { typed_map_error_parity_147.put(4, 40); }
    let reused: i32 = 0;
    if (typed_map_error_parity_147.can_get(4)) { reused = typed_map_error_parity_147.get(4); }
    return before_update * 1000000 + after_update * 10000
        + full_contains * 1000 + removed * 100
        + missing_after_remove * 10 + reused;
}
function map_drop_sequence(): i32 {
    if (typed_map_drop_parity_147.can_put(1)) { typed_map_drop_parity_147.put(1, 10); }
    if (typed_map_drop_parity_147.can_put(2)) { typed_map_drop_parity_147.put(2, 20); }
    if (typed_map_drop_parity_147.can_put(3)) { typed_map_drop_parity_147.put(3, 30); }
    if (typed_map_drop_parity_147.can_put(2)) { typed_map_drop_parity_147.put(2, 25); }
    if (typed_map_drop_parity_147.can_put(4)) { typed_map_drop_parity_147.put(4, 40); }
    let existing: i32 = 0;
    if (typed_map_drop_parity_147.can_get(2)) { existing = typed_map_drop_parity_147.get(2); }
    let rejected: i32 = 0;
    if (typed_map_drop_parity_147.can_get(4)) { rejected = typed_map_drop_parity_147.get(4); }
    return existing * 100 + rejected;
}
function map_zero_capacity(): i32 {
    if (typed_map_zero_parity_147.can_put(1)) { typed_map_zero_parity_147.put(1, 7); }
    let result: i32 = 0;
    if (typed_map_zero_parity_147.can_get(1)) { result = typed_map_zero_parity_147.get(1); }
    if (typed_map_zero_parity_147.contains(1)) { result += 100; }
    if (typed_map_zero_parity_147.can_remove(1)) { typed_map_zero_parity_147.remove(1); result += 10; }
    return result;
}
function set_sequence(): i32 {
    if (typed_set_error_parity_147.can_add(1)) { typed_set_error_parity_147.add(1); }
    if (typed_set_error_parity_147.can_add(2)) { typed_set_error_parity_147.add(2); }
    if (typed_set_error_parity_147.can_add(3)) { typed_set_error_parity_147.add(3); }
    if (typed_set_error_parity_147.can_add(2)) { typed_set_error_parity_147.add(2); }
    let duplicate_present: i32 = 0;
    if (typed_set_error_parity_147.contains(2)) { duplicate_present = 1; }
    if (typed_set_error_parity_147.can_add(4)) { typed_set_error_parity_147.add(4); }
    let full_present: i32 = 0;
    if (typed_set_error_parity_147.contains(4)) { full_present = 1; }
    if (typed_set_error_parity_147.can_remove(2)) { typed_set_error_parity_147.remove(2); }
    let removed_present: i32 = 0;
    if (typed_set_error_parity_147.contains(2)) { removed_present = 1; }
    if (typed_set_error_parity_147.can_add(4)) { typed_set_error_parity_147.add(4); }
    let reused_present: i32 = 0;
    if (typed_set_error_parity_147.contains(4)) { reused_present = 1; }
    return duplicate_present * 1000 + full_present * 100
        + removed_present * 10 + reused_present;
}
function set_drop_sequence(): i32 {
    if (typed_set_drop_parity_147.can_add(1)) { typed_set_drop_parity_147.add(1); }
    if (typed_set_drop_parity_147.can_add(2)) { typed_set_drop_parity_147.add(2); }
    if (typed_set_drop_parity_147.can_add(3)) { typed_set_drop_parity_147.add(3); }
    if (typed_set_drop_parity_147.can_add(4)) { typed_set_drop_parity_147.add(4); }
    if (typed_set_drop_parity_147.contains(4)) { return 1; }
    return 0;
}
function set_zero_capacity(): i32 {
    if (typed_set_zero_parity_147.can_add(1)) { typed_set_zero_parity_147.add(1); }
    if (typed_set_zero_parity_147.can_remove(1)) { typed_set_zero_parity_147.remove(1); }
    if (typed_set_zero_parity_147.contains(1)) { return 100; }
    return 0;
}
"#;
        const ROOTS: [&str; 6] = [
            "map_sequence",
            "map_drop_sequence",
            "map_zero_capacity",
            "set_sequence",
            "set_drop_sequence",
            "set_zero_capacity",
        ];
        const EXPECTED: [i32; 6] = [20_250_140, 2_500, 0, 1_001, 0, 0];

        let mut jit = JitProcess::new();
        jit.set_required_emit_roots(&ROOTS.map(str::to_string));
        jit.upsert_file("typed_map_set_parity_147.stasis", SOURCE);
        jit.compile().expect("typed map/set JIT parity compile");
        for (root, expected) in ROOTS.into_iter().zip(EXPECTED) {
            assert_eq!(
                jit.execute_i32_noarg_by_name(root)
                    .unwrap_or_else(|_| panic!("typed map/set JIT root {root}")),
                expected,
                "typed map/set JIT operation oracle for {root}"
            );
        }

        #[cfg(windows)]
        {
            let Some(link_config) = resolve_link_config_for_smoke() else {
                return;
            };
            let mut aot = AotProcess::new();
            aot.set_required_emit_roots(&ROOTS.map(str::to_string));
            aot.upsert_file("typed_map_set_parity_147.stasis", SOURCE);
            aot.compile().expect("typed map/set AOT parity compile");

            for (root, expected) in ROOTS.into_iter().zip(EXPECTED) {
                let linked = run_linked_i32_noarg_fixture(
                    &aot,
                    root,
                    &format!("typed_map_set_{root}_parity"),
                    &link_config,
                )
                .unwrap_or_else(|| panic!("linked typed map/set root {root}"));
                assert_eq!(
                    linked, expected,
                    "linked AOT/JIT typed map/set operation parity for {root}"
                );
            }
        }
    }

    #[test]
    fn typed_queue_linked_aot_matches_jit_operation_sequence() {
        const SOURCE: &str = r#"global typed_queue_error_parity_147: queue<i32, 3>;
global typed_queue_drop_parity_147: queue<i32, 2>;
global typed_queue_overwrite_parity_147: queue<i32, 2>;
global typed_queue_zero_parity_147: queue<i32, 0>;
function error_wraparound(): i32 {
    typed_queue_error_parity_147.clear();
    let accepted: i32 = 0;
    if (typed_queue_error_parity_147.can_push()) { typed_queue_error_parity_147.push(10); accepted += 1; }
    if (typed_queue_error_parity_147.can_push()) { typed_queue_error_parity_147.push(20); accepted += 1; }
    if (typed_queue_error_parity_147.can_push()) { typed_queue_error_parity_147.push(30); accepted += 1; }
    let rejected: i32 = 0;
    if (typed_queue_error_parity_147.can_push()) { typed_queue_error_parity_147.push(40); rejected = 1; }
    let before_peek_zero: i32 = -1;
    if (typed_queue_error_parity_147.can_peek(0)) { before_peek_zero = typed_queue_error_parity_147.peek(0); }
    let before_peek_two: i32 = -1;
    if (typed_queue_error_parity_147.can_peek(2)) { before_peek_two = typed_queue_error_parity_147.peek(2); }
    let before_physical_zero: i32 = -1;
    if (typed_queue_error_parity_147.can_peek(0)) { before_physical_zero = typed_queue_error_parity_147.physical_index(0); }
    let before_physical_two: i32 = -1;
    if (typed_queue_error_parity_147.can_peek(2)) { before_physical_two = typed_queue_error_parity_147.physical_index(2); }
    let before: i32 = typed_queue_error_parity_147.count() * 100000
        + typed_queue_error_parity_147.capacity() * 10000
        + before_peek_zero * 1000
        + before_peek_two * 100
        + before_physical_zero * 10
        + before_physical_two;
    let invalid_peek: i32 = 0;
    if (typed_queue_error_parity_147.can_peek(9)) { invalid_peek = typed_queue_error_parity_147.peek(9); }
    let invalid_physical: i32 = -1;
    if (typed_queue_error_parity_147.can_peek(-1)) { invalid_physical = typed_queue_error_parity_147.physical_index(-1); }
    let popped: i32 = 0;
    if (typed_queue_error_parity_147.can_pop()) { typed_queue_error_parity_147.pop(); popped = 1; }
    let wrapped: i32 = 0;
    if (typed_queue_error_parity_147.can_push()) { typed_queue_error_parity_147.push(40); wrapped = 1; }
    let after_wrap_peek_zero: i32 = -1;
    if (typed_queue_error_parity_147.can_peek(0)) { after_wrap_peek_zero = typed_queue_error_parity_147.peek(0); }
    let after_wrap_peek_two: i32 = -1;
    if (typed_queue_error_parity_147.can_peek(2)) { after_wrap_peek_two = typed_queue_error_parity_147.peek(2); }
    let after_wrap_physical_zero: i32 = -1;
    if (typed_queue_error_parity_147.can_peek(0)) { after_wrap_physical_zero = typed_queue_error_parity_147.physical_index(0); }
    let after_wrap_physical_two: i32 = -1;
    if (typed_queue_error_parity_147.can_peek(2)) { after_wrap_physical_two = typed_queue_error_parity_147.physical_index(2); }
    let after_wrap: i32 = typed_queue_error_parity_147.count() * 100000
        + typed_queue_error_parity_147.capacity() * 10000
        + after_wrap_peek_zero * 1000
        + after_wrap_peek_two * 100
        + after_wrap_physical_zero * 10
        + after_wrap_physical_two;
    let popped_again: i32 = 0;
    if (typed_queue_error_parity_147.can_pop()) { typed_queue_error_parity_147.pop(); popped_again = 1; }
    let wrapped_again: i32 = 0;
    if (typed_queue_error_parity_147.can_push()) { typed_queue_error_parity_147.push(50); wrapped_again = 1; }
    let after_second_wrap_peek_zero: i32 = -1;
    if (typed_queue_error_parity_147.can_peek(0)) { after_second_wrap_peek_zero = typed_queue_error_parity_147.peek(0); }
    let after_second_wrap_peek_two: i32 = -1;
    if (typed_queue_error_parity_147.can_peek(2)) { after_second_wrap_peek_two = typed_queue_error_parity_147.peek(2); }
    let after_second_wrap_physical_zero: i32 = -1;
    if (typed_queue_error_parity_147.can_peek(0)) { after_second_wrap_physical_zero = typed_queue_error_parity_147.physical_index(0); }
    let after_second_wrap_physical_two: i32 = -1;
    if (typed_queue_error_parity_147.can_peek(2)) { after_second_wrap_physical_two = typed_queue_error_parity_147.physical_index(2); }
    let after_second_wrap: i32 = typed_queue_error_parity_147.count() * 100000
        + typed_queue_error_parity_147.capacity() * 10000
        + after_second_wrap_peek_zero * 1000
        + after_second_wrap_peek_two * 100
        + after_second_wrap_physical_zero * 10
        + after_second_wrap_physical_two;
    typed_queue_error_parity_147.clear();
    return accepted * 1000000 + rejected * 100000 + before
        + invalid_peek * 10000 + invalid_physical * 1000
        + popped * 100 + wrapped * 10 + after_wrap
        + popped_again * 1000000 + wrapped_again * 100000
        + after_second_wrap + typed_queue_error_parity_147.count();
}
function drop_rejection(): i32 {
    typed_queue_drop_parity_147.clear();
    let first: i32 = 0;
    if (typed_queue_drop_parity_147.can_push()) { typed_queue_drop_parity_147.push(1); first = 1; }
    let second: i32 = 0;
    if (typed_queue_drop_parity_147.can_push()) { typed_queue_drop_parity_147.push(2); second = 1; }
    let rejected: i32 = 0;
    if (typed_queue_drop_parity_147.can_push()) { typed_queue_drop_parity_147.push(3); rejected = 1; }
    let observed_peek_zero: i32 = -1;
    if (typed_queue_drop_parity_147.can_peek(0)) { observed_peek_zero = typed_queue_drop_parity_147.peek(0); }
    let observed_peek_one: i32 = -1;
    if (typed_queue_drop_parity_147.can_peek(1)) { observed_peek_one = typed_queue_drop_parity_147.peek(1); }
    let observed: i32 = typed_queue_drop_parity_147.count() * 100
        + typed_queue_drop_parity_147.capacity() * 10
        + observed_peek_zero
        + observed_peek_one;
    typed_queue_drop_parity_147.clear();
    return first * 1000000 + second * 100000 + rejected * 10000
        + observed * 100 + typed_queue_drop_parity_147.count();
}
function overwrite_replace(): i32 {
    typed_queue_overwrite_parity_147.clear();
    let accepted: i32 = 0;
    if (typed_queue_overwrite_parity_147.can_push()) { typed_queue_overwrite_parity_147.push(1); accepted += 1; }
    if (typed_queue_overwrite_parity_147.can_push()) { typed_queue_overwrite_parity_147.push(2); accepted += 1; }
    typed_queue_overwrite_parity_147.overwrite_oldest(3); accepted += 1;
    let before_pop_peek_zero: i32 = -1;
    if (typed_queue_overwrite_parity_147.can_peek(0)) { before_pop_peek_zero = typed_queue_overwrite_parity_147.peek(0); }
    let before_pop_peek_one: i32 = -1;
    if (typed_queue_overwrite_parity_147.can_peek(1)) { before_pop_peek_one = typed_queue_overwrite_parity_147.peek(1); }
    let before_pop_physical_zero: i32 = -1;
    if (typed_queue_overwrite_parity_147.can_peek(0)) { before_pop_physical_zero = typed_queue_overwrite_parity_147.physical_index(0); }
    let before_pop_physical_one: i32 = -1;
    if (typed_queue_overwrite_parity_147.can_peek(1)) { before_pop_physical_one = typed_queue_overwrite_parity_147.physical_index(1); }
    let before_pop: i32 = typed_queue_overwrite_parity_147.count() * 100000
        + typed_queue_overwrite_parity_147.capacity() * 10000
        + before_pop_peek_zero * 1000
        + before_pop_peek_one * 100
        + before_pop_physical_zero * 10
        + before_pop_physical_one;
    let popped: i32 = 0;
    if (typed_queue_overwrite_parity_147.can_pop()) { typed_queue_overwrite_parity_147.pop(); popped = 1; }
    let after_pop_peek_zero: i32 = -1;
    if (typed_queue_overwrite_parity_147.can_peek(0)) { after_pop_peek_zero = typed_queue_overwrite_parity_147.peek(0); }
    let after_pop_physical_zero: i32 = -1;
    if (typed_queue_overwrite_parity_147.can_peek(0)) { after_pop_physical_zero = typed_queue_overwrite_parity_147.physical_index(0); }
    let after_pop: i32 = typed_queue_overwrite_parity_147.count() * 100
        + after_pop_physical_zero * 10
        + after_pop_peek_zero;
    typed_queue_overwrite_parity_147.clear();
    return accepted * 1000000 + before_pop + popped * 1000 + after_pop
        + typed_queue_overwrite_parity_147.count();
}
function zero_capacity(): i32 {
    typed_queue_zero_parity_147.clear();
    let pushed: i32 = 0;
    if (typed_queue_zero_parity_147.can_push()) { typed_queue_zero_parity_147.push(7); pushed = 1; }
    let popped: i32 = 0;
    if (typed_queue_zero_parity_147.can_pop()) { typed_queue_zero_parity_147.pop(); popped = 1; }
    let peeked: i32 = 0;
    if (typed_queue_zero_parity_147.can_peek(0)) { peeked = typed_queue_zero_parity_147.peek(0); }
    let physical: i32 = -1;
    if (typed_queue_zero_parity_147.can_peek(0)) { physical = typed_queue_zero_parity_147.physical_index(0); }
    return pushed * 100000 + popped * 10000
        + typed_queue_zero_parity_147.count() * 1000
        + typed_queue_zero_parity_147.capacity() * 100
        + peeked * 10
        + physical;
}
"#;
        const ROOTS: [&str; 4] = [
            "error_wraparound",
            "drop_rejection",
            "overwrite_replace",
            "zero_capacity",
        ];
        const EXPECTED: [i32; 4] = [5_161_143, 1_122_300, 3_223_413, -1];

        let mut jit = JitProcess::new();
        jit.set_required_emit_roots(&ROOTS.map(str::to_string));
        jit.upsert_file("typed_queue_parity_147.stasis", SOURCE);
        jit.compile().expect("typed queue JIT parity compile");
        for (root, expected) in ROOTS.into_iter().zip(EXPECTED) {
            assert_eq!(
                jit.execute_i32_noarg_by_name(root)
                    .unwrap_or_else(|_| panic!("typed queue JIT root {root}")),
                expected,
                "typed queue JIT operation oracle for {root}"
            );
        }

        #[cfg(windows)]
        {
            let Some(link_config) = resolve_link_config_for_smoke() else {
                return;
            };
            let mut aot = AotProcess::new();
            aot.set_required_emit_roots(&ROOTS.map(str::to_string));
            aot.upsert_file("typed_queue_parity_147.stasis", SOURCE);
            aot.compile().expect("typed queue AOT parity compile");

            for (root, expected) in ROOTS.into_iter().zip(EXPECTED) {
                let linked = run_linked_i32_noarg_fixture(
                    &aot,
                    root,
                    &format!("typed_queue_{root}_parity"),
                    &link_config,
                )
                .unwrap_or_else(|| panic!("linked typed queue root {root}"));
                assert_eq!(
                    linked, expected,
                    "linked AOT/JIT typed queue operation parity for {root}"
                );
            }
        }
    }

    #[test]
    fn typed_priority_queue_linked_aot_matches_jit_operation_sequence() {
        const SOURCE: &str = r#"global typed_priority_queue_error_parity_147: priority_queue<i32, 5>;
global typed_priority_queue_drop_parity_147: priority_queue<i32, 2>;
global typed_priority_queue_zero_parity_147: priority_queue<i32, 0>;
function signed_order(): i32 {
    typed_priority_queue_error_parity_147.clear();
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(7, 70); }
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(-2, 20); }
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(7, 71); }
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(0, 0); }
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(-2, 21); }
    let first: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_peek()) { first = typed_priority_queue_error_parity_147.peek(); }
    if (typed_priority_queue_error_parity_147.can_pop()) { typed_priority_queue_error_parity_147.pop(); }
    let second: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_peek()) { second = typed_priority_queue_error_parity_147.peek(); }
    if (typed_priority_queue_error_parity_147.can_pop()) { typed_priority_queue_error_parity_147.pop(); }
    let third: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_peek()) { third = typed_priority_queue_error_parity_147.peek(); }
    if (typed_priority_queue_error_parity_147.can_pop()) { typed_priority_queue_error_parity_147.pop(); }
    let fourth: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_peek()) { fourth = typed_priority_queue_error_parity_147.peek(); }
    if (typed_priority_queue_error_parity_147.can_pop()) { typed_priority_queue_error_parity_147.pop(); }
    let fifth: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_peek()) { fifth = typed_priority_queue_error_parity_147.peek(); }
    if (typed_priority_queue_error_parity_147.can_pop()) { typed_priority_queue_error_parity_147.pop(); }
    return first * 1000000 + second * 10000 + third * 100 + fourth * 10 + fifth
        + typed_priority_queue_error_parity_147.count() * 100000000;
}
function full_error(): i32 {
    typed_priority_queue_error_parity_147.clear();
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(3, 30); }
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(1, 10); }
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(2, 20); }
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(0, 40); }
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(-1, 50); }
    let accepted: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(-9, 90); accepted = 1; }
    let peeked: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_peek()) { peeked = typed_priority_queue_error_parity_147.peek(); }
    return accepted * 1000 + typed_priority_queue_error_parity_147.count() * 100
        + peeked;
}
function full_drop(): i32 {
    typed_priority_queue_drop_parity_147.clear();
    if (typed_priority_queue_drop_parity_147.can_push()) { typed_priority_queue_drop_parity_147.push(3, 30); }
    if (typed_priority_queue_drop_parity_147.can_push()) { typed_priority_queue_drop_parity_147.push(1, 10); }
    let accepted: i32 = 0;
    if (typed_priority_queue_drop_parity_147.can_push()) { typed_priority_queue_drop_parity_147.push(-9, 90); accepted = 1; }
    let peeked: i32 = 0;
    if (typed_priority_queue_drop_parity_147.can_peek()) { peeked = typed_priority_queue_drop_parity_147.peek(); }
    return accepted * 1000 + typed_priority_queue_drop_parity_147.count() * 100
        + peeked;
}
function zero_capacity(): i32 {
    typed_priority_queue_zero_parity_147.clear();
    let pushed: i32 = 0;
    if (typed_priority_queue_zero_parity_147.can_push()) { typed_priority_queue_zero_parity_147.push(-1, 7); pushed = 1; }
    let popped: i32 = 0;
    if (typed_priority_queue_zero_parity_147.can_pop()) { typed_priority_queue_zero_parity_147.pop(); popped = 1; }
    let peeked: i32 = 0;
    if (typed_priority_queue_zero_parity_147.can_peek()) { peeked = typed_priority_queue_zero_parity_147.peek(); }
    return pushed * 1000 + popped * 100 + typed_priority_queue_zero_parity_147.count() * 10
        + peeked
        + typed_priority_queue_zero_parity_147.capacity();
}
function clear_reset(): i32 {
    typed_priority_queue_error_parity_147.clear();
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(-1, 9); }
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(1, 8); }
    typed_priority_queue_error_parity_147.clear();
    let popped: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_pop()) { typed_priority_queue_error_parity_147.pop(); popped = 1; }
    let peeked: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_peek()) { peeked = typed_priority_queue_error_parity_147.peek(); }
    return typed_priority_queue_error_parity_147.count() * 100
        + peeked * 10 + popped;
}
function preflight_empty(): i32 {
    typed_priority_queue_error_parity_147.clear();
    let can_push: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_push()) { can_push = 1; }
    let can_pop: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_pop()) { can_pop = 1; }
    let can_peek: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_peek()) { can_peek = 1; }
    let popped: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_pop()) { typed_priority_queue_error_parity_147.pop(); popped = 1; }
    let peeked: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_peek()) { peeked = typed_priority_queue_error_parity_147.peek(); }
    return can_push * 100 + can_pop * 10 + can_peek + popped * 1000
        + peeked;
}
function preflight_full(): i32 {
    typed_priority_queue_error_parity_147.clear();
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(3, 30); }
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(1, 10); }
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(2, 20); }
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(0, 40); }
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(-1, 50); }
    let can_push: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_push()) { can_push = 1; }
    let can_pop: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_pop()) { can_pop = 1; }
    let can_peek: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_peek()) { can_peek = 1; }
    let accepted: i32 = 0;
    if (typed_priority_queue_error_parity_147.can_push()) { typed_priority_queue_error_parity_147.push(-9, 90); accepted = 1; }
    return can_push * 100 + can_pop * 10 + can_peek + accepted * 1000;
}
function preflight_zero(): i32 {
    typed_priority_queue_zero_parity_147.clear();
    let can_push: i32 = 0;
    if (typed_priority_queue_zero_parity_147.can_push()) { can_push = 1; }
    let can_pop: i32 = 0;
    if (typed_priority_queue_zero_parity_147.can_pop()) { can_pop = 1; }
    let can_peek: i32 = 0;
    if (typed_priority_queue_zero_parity_147.can_peek()) { can_peek = 1; }
    let accepted: i32 = 0;
    if (typed_priority_queue_zero_parity_147.can_push()) { typed_priority_queue_zero_parity_147.push(-9, 90); accepted = 1; }
    return can_push * 100 + can_pop * 10 + can_peek + accepted * 1000;
}
"#;
        const ROOTS: [&str; 8] = [
            "signed_order",
            "full_error",
            "full_drop",
            "zero_capacity",
            "clear_reset",
            "preflight_empty",
            "preflight_full",
            "preflight_zero",
        ];
        const EXPECTED: [i32; 8] = [20_210_771, 550, 210, 0, 0, 100, 11, 0];

        let mut jit = JitProcess::new();
        jit.set_required_emit_roots(&ROOTS.map(str::to_string));
        jit.upsert_file("typed_priority_queue_parity_147.stasis", SOURCE);
        jit.compile()
            .expect("typed priority-queue JIT parity compile");
        for (root, expected) in ROOTS.into_iter().zip(EXPECTED) {
            assert_eq!(
                jit.execute_i32_noarg_by_name(root)
                    .unwrap_or_else(|_| panic!("typed priority-queue JIT root {root}")),
                expected,
                "typed priority-queue JIT operation oracle for {root}"
            );
        }

        #[cfg(windows)]
        {
            let Some(link_config) = resolve_link_config_for_smoke() else {
                return;
            };
            let mut aot = AotProcess::new();
            aot.set_required_emit_roots(&ROOTS.map(str::to_string));
            aot.upsert_file("typed_priority_queue_parity_147.stasis", SOURCE);
            aot.compile()
                .expect("typed priority-queue AOT parity compile");

            for (root, expected) in ROOTS.into_iter().zip(EXPECTED) {
                let linked = run_linked_i32_noarg_fixture(
                    &aot,
                    root,
                    &format!("typed_priority_queue_{root}_parity"),
                    &link_config,
                )
                .unwrap_or_else(|| panic!("linked typed priority-queue root {root}"));
                assert_eq!(
                    linked, expected,
                    "linked AOT/JIT typed priority-queue operation parity for {root}"
                );
            }
        }
    }

    #[test]
    fn typed_ring_buffer_linked_aot_matches_jit_operation_sequence() {
        const SOURCE: &str = r#"global typed_ring_error_parity_147: ring_buffer<i32, 3>;
global typed_ring_drop_parity_147: ring_buffer<i32, 2>;
global typed_ring_overwrite_parity_147: ring_buffer<i32, 2>;
global typed_ring_zero_parity_147: ring_buffer<i32, 0>;
function error_wraparound(): i32 {
    typed_ring_error_parity_147.clear();
    let accepted: i32 = 0;
    if (typed_ring_error_parity_147.can_push()) { typed_ring_error_parity_147.push(10); accepted += 1; }
    if (typed_ring_error_parity_147.can_push()) { typed_ring_error_parity_147.push(20); accepted += 1; }
    if (typed_ring_error_parity_147.can_push()) { typed_ring_error_parity_147.push(30); accepted += 1; }
    let rejected: i32 = 0;
    if (typed_ring_error_parity_147.can_push()) { typed_ring_error_parity_147.push(40); rejected = 1; }
    let before_peek_zero: i32 = -1;
    if (typed_ring_error_parity_147.can_peek(0)) { before_peek_zero = typed_ring_error_parity_147.peek(0); }
    let before_peek_two: i32 = -1;
    if (typed_ring_error_parity_147.can_peek(2)) { before_peek_two = typed_ring_error_parity_147.peek(2); }
    let before_physical_zero: i32 = -1;
    if (typed_ring_error_parity_147.can_peek(0)) { before_physical_zero = typed_ring_error_parity_147.physical_index(0); }
    let before_physical_two: i32 = -1;
    if (typed_ring_error_parity_147.can_peek(2)) { before_physical_two = typed_ring_error_parity_147.physical_index(2); }
    let before: i32 = typed_ring_error_parity_147.count() * 100000
        + typed_ring_error_parity_147.capacity() * 10000
        + before_peek_zero * 1000
        + before_peek_two * 100
        + before_physical_zero * 10
        + before_physical_two;
    let popped: i32 = 0;
    if (typed_ring_error_parity_147.can_pop()) { typed_ring_error_parity_147.pop(); popped = 1; }
    let wrapped: i32 = 0;
    if (typed_ring_error_parity_147.can_push()) { typed_ring_error_parity_147.push(40); wrapped = 1; }
    let after_wrap_peek_zero: i32 = -1;
    if (typed_ring_error_parity_147.can_peek(0)) { after_wrap_peek_zero = typed_ring_error_parity_147.peek(0); }
    let after_wrap_peek_two: i32 = -1;
    if (typed_ring_error_parity_147.can_peek(2)) { after_wrap_peek_two = typed_ring_error_parity_147.peek(2); }
    let after_wrap_physical_zero: i32 = -1;
    if (typed_ring_error_parity_147.can_peek(0)) { after_wrap_physical_zero = typed_ring_error_parity_147.physical_index(0); }
    let after_wrap_physical_two: i32 = -1;
    if (typed_ring_error_parity_147.can_peek(2)) { after_wrap_physical_two = typed_ring_error_parity_147.physical_index(2); }
    let after_wrap: i32 = typed_ring_error_parity_147.count() * 100000
        + typed_ring_error_parity_147.capacity() * 10000
        + after_wrap_peek_zero * 1000
        + after_wrap_peek_two * 100
        + after_wrap_physical_zero * 10
        + after_wrap_physical_two;
    typed_ring_error_parity_147.clear();
    return accepted * 1000000 + rejected * 100000 + before
        + popped * 100 + wrapped * 10 + after_wrap
        + typed_ring_error_parity_147.count();
}
function drop_rejection(): i32 {
    typed_ring_drop_parity_147.clear();
    let first: i32 = 0;
    if (typed_ring_drop_parity_147.can_push()) { typed_ring_drop_parity_147.push(1); first = 1; }
    let second: i32 = 0;
    if (typed_ring_drop_parity_147.can_push()) { typed_ring_drop_parity_147.push(2); second = 1; }
    let rejected: i32 = 0;
    if (typed_ring_drop_parity_147.can_push()) { typed_ring_drop_parity_147.push(3); rejected = 1; }
    let observed_peek_zero: i32 = -1;
    if (typed_ring_drop_parity_147.can_peek(0)) { observed_peek_zero = typed_ring_drop_parity_147.peek(0); }
    let observed_peek_one: i32 = -1;
    if (typed_ring_drop_parity_147.can_peek(1)) { observed_peek_one = typed_ring_drop_parity_147.peek(1); }
    let observed: i32 = typed_ring_drop_parity_147.count() * 100
        + typed_ring_drop_parity_147.capacity() * 10
        + observed_peek_zero
        + observed_peek_one;
    typed_ring_drop_parity_147.clear();
    return first * 1000000 + second * 100000 + rejected * 10000
        + observed * 100 + typed_ring_drop_parity_147.count();
}
function overwrite_replace(): i32 {
    typed_ring_overwrite_parity_147.clear();
    let accepted: i32 = 0;
    if (typed_ring_overwrite_parity_147.can_push()) { typed_ring_overwrite_parity_147.push(1); accepted += 1; }
    if (typed_ring_overwrite_parity_147.can_push()) { typed_ring_overwrite_parity_147.push(2); accepted += 1; }
    typed_ring_overwrite_parity_147.overwrite_oldest(3); accepted += 1;
    let before_pop_peek_zero: i32 = -1;
    if (typed_ring_overwrite_parity_147.can_peek(0)) { before_pop_peek_zero = typed_ring_overwrite_parity_147.peek(0); }
    let before_pop_peek_one: i32 = -1;
    if (typed_ring_overwrite_parity_147.can_peek(1)) { before_pop_peek_one = typed_ring_overwrite_parity_147.peek(1); }
    let before_pop_physical_zero: i32 = -1;
    if (typed_ring_overwrite_parity_147.can_peek(0)) { before_pop_physical_zero = typed_ring_overwrite_parity_147.physical_index(0); }
    let before_pop_physical_one: i32 = -1;
    if (typed_ring_overwrite_parity_147.can_peek(1)) { before_pop_physical_one = typed_ring_overwrite_parity_147.physical_index(1); }
    let before_pop: i32 = typed_ring_overwrite_parity_147.count() * 100000
        + typed_ring_overwrite_parity_147.capacity() * 10000
        + before_pop_peek_zero * 1000
        + before_pop_peek_one * 100
        + before_pop_physical_zero * 10
        + before_pop_physical_one;
    let popped: i32 = 0;
    if (typed_ring_overwrite_parity_147.can_pop()) { typed_ring_overwrite_parity_147.pop(); popped = 1; }
    let after_pop_peek_zero: i32 = -1;
    if (typed_ring_overwrite_parity_147.can_peek(0)) { after_pop_peek_zero = typed_ring_overwrite_parity_147.peek(0); }
    let after_pop_physical_zero: i32 = -1;
    if (typed_ring_overwrite_parity_147.can_peek(0)) { after_pop_physical_zero = typed_ring_overwrite_parity_147.physical_index(0); }
    let after_pop: i32 = typed_ring_overwrite_parity_147.count() * 100
        + after_pop_physical_zero * 10
        + after_pop_peek_zero;
    typed_ring_overwrite_parity_147.clear();
    return accepted * 1000000 + before_pop + popped * 1000 + after_pop
        + typed_ring_overwrite_parity_147.count();
}
function zero_capacity(): i32 {
    typed_ring_zero_parity_147.clear();
    let pushed: i32 = 0;
    if (typed_ring_zero_parity_147.can_push()) { typed_ring_zero_parity_147.push(7); pushed = 1; }
    let popped: i32 = 0;
    if (typed_ring_zero_parity_147.can_pop()) { typed_ring_zero_parity_147.pop(); popped = 1; }
    let peeked: i32 = 0;
    if (typed_ring_zero_parity_147.can_peek(0)) { peeked = typed_ring_zero_parity_147.peek(0); }
    let physical: i32 = -1;
    if (typed_ring_zero_parity_147.can_peek(0)) { physical = typed_ring_zero_parity_147.physical_index(0); }
    return pushed * 100000 + popped * 10000
        + typed_ring_zero_parity_147.count() * 1000
        + typed_ring_zero_parity_147.capacity() * 100
        + peeked * 10
        + physical;
}
"#;
        const ROOTS: [&str; 4] = [
            "error_wraparound",
            "drop_rejection",
            "overwrite_replace",
            "zero_capacity",
        ];
        const EXPECTED: [i32; 4] = [3_697_122, 1_122_300, 3_223_413, -1];

        let mut jit = JitProcess::new();
        jit.set_required_emit_roots(&ROOTS.map(str::to_string));
        jit.upsert_file("typed_ring_buffer_parity_147.stasis", SOURCE);
        jit.compile().expect("typed ring-buffer JIT parity compile");
        for (root, expected) in ROOTS.into_iter().zip(EXPECTED) {
            assert_eq!(
                jit.execute_i32_noarg_by_name(root)
                    .unwrap_or_else(|_| panic!("typed ring-buffer JIT root {root}")),
                expected,
                "typed ring-buffer JIT operation oracle for {root}"
            );
        }

        #[cfg(windows)]
        {
            let Some(link_config) = resolve_link_config_for_smoke() else {
                return;
            };
            let mut aot = AotProcess::new();
            aot.set_required_emit_roots(&ROOTS.map(str::to_string));
            aot.upsert_file("typed_ring_buffer_parity_147.stasis", SOURCE);
            aot.compile().expect("typed ring-buffer AOT parity compile");

            for (root, expected) in ROOTS.into_iter().zip(EXPECTED) {
                let linked = run_linked_i32_noarg_fixture(
                    &aot,
                    root,
                    &format!("typed_ring_buffer_{root}_parity"),
                    &link_config,
                )
                .unwrap_or_else(|| panic!("linked typed ring-buffer root {root}"));
                assert_eq!(
                    linked, expected,
                    "linked AOT/JIT typed ring-buffer operation parity for {root}"
                );
            }
        }
    }

    #[test]
    fn standalone_aot_storage_separates_struct_length_fields_from_metadata() {
        let mut process = AotProcess::new();
        process.upsert_file("length_fields.stasis", STRUCT_LENGTH_FIELDS_FIXTURE);
        process.compile().expect("compile struct length fixture");
        let function_object = File::parse(
            process
                .object_bytes
                .first()
                .expect("compiled function object")
                .as_slice(),
        )
        .expect("parse function object");
        let imported_symbols: BTreeSet<String> = function_object
            .symbols()
            .filter(|symbol| symbol.is_undefined())
            .filter_map(|symbol| symbol.name().ok().map(str::to_string))
            .collect();
        let (bytes, _) = process
            .compile_standalone_storage_object("aot_fn_0")
            .expect("storage object")
            .expect("storage required");
        let object = File::parse(bytes.as_slice()).expect("parse storage object");
        let symbols: BTreeSet<String> = object
            .symbols()
            .filter_map(|symbol| symbol.name().ok().map(str::to_string))
            .collect();

        // Collection metadata keeps its own symbols; a struct field named `length`
        // lives in its collection's state block, so the two never share storage.
        let field_storage = |path: &str| {
            state_block_place(&process, path, "length")
                .map(|(symbol, _, _)| symbol)
                .unwrap_or_else(|| aot_storage_symbol(AotStorageSymbolKind::Array, path, "length"))
        };
        for expected in [
            aot_storage_symbol(AotStorageSymbolKind::Scalar, "fixed_walls.length", ""),
            aot_storage_symbol(AotStorageSymbolKind::Scalar, "fixed_walls.max_length", ""),
            field_storage("fixed_walls"),
            aot_storage_symbol(
                AotStorageSymbolKind::Scalar,
                "generic_walls.runs.length",
                "",
            ),
            aot_storage_symbol(
                AotStorageSymbolKind::Scalar,
                "generic_walls.runs.max_length",
                "",
            ),
            field_storage("generic_walls.runs"),
        ] {
            assert!(
                imported_symbols.contains(&expected),
                "function object missing namespaced storage import '{expected}': {imported_symbols:?}"
            );
            assert!(
                symbols.contains(&expected),
                "storage object missing namespaced symbol '{expected}': {symbols:?}"
            );
        }
        assert!(
            !symbols.contains("fixed_walls__length"),
            "legacy flattened name must not be emitted"
        );
    }

    #[cfg(windows)]
    #[test]
    fn standalone_aot_struct_length_fields_link_and_execute() {
        let mut process = AotProcess::new();
        process.upsert_file("length_fields.stasis", STRUCT_LENGTH_FIELDS_FIXTURE);
        process.compile().expect("compile struct length fixture");
        let Some(link_config) = resolve_link_config_for_smoke() else {
            eprintln!("skipping linked struct length fixture: no Windows linker found");
            return;
        };
        let result =
            run_linked_i32_noarg_fixture(&process, "main", "struct_length_fields", &link_config)
                .expect("linked struct length fixture");
        assert_eq!(result, 11, "fixed and generic struct length field result");
    }

    #[cfg(windows)]
    #[test]
    fn standalone_windows_entry_wraps_stateless_programs() {
        let mut process = AotProcess::new();
        process.upsert_file("main.stasis", "function main(): i32 { return 14; }\n");
        process.compile().expect("compile stateless program");

        let (bytes, wrapper) = process
            .compile_standalone_storage_object("aot_fn_0")
            .expect("standalone entry object")
            .expect("native Windows entry wrapper required");
        let object = File::parse(bytes.as_slice()).expect("parse entry object");
        let symbols: BTreeSet<String> = object
            .symbols()
            .filter_map(|symbol| symbol.name().ok().map(str::to_string))
            .collect();

        assert_eq!(wrapper, "stasis_aot_standalone_entry");
        assert!(symbols.contains("aot_fn_0"), "missing Stasis entry import");
        assert!(
            symbols.contains("ExitProcess"),
            "missing deterministic Windows process termination import"
        );
    }

    #[test]
    fn aot_process_runs_full_compile_and_records_objects() {
        let mut process = AotProcess::new();
        process.upsert_file("sample.stasis", "function main(): i32 { return 7; }\n");
        let report = process.compile().expect("aot compile");
        assert_eq!(report.index.parsed_functions, 1);
        assert_eq!(report.emit.emitted_functions, 1);
        assert_eq!(process.artifacts().len(), 1);
        assert!(process.artifacts()[0].object_bytes_len > 0);
    }

    #[test]
    fn aot_process_supports_local_annotation_only_type_during_emit() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "function main(): i32 { let token: local_only = 7; return token; }\n",
        );
        let report = process.compile().expect("aot compile");
        assert_eq!(report.emit.emitted_functions, 1);
        assert_eq!(process.artifacts().len(), 1);
    }

    #[test]
    fn aot_process_rejects_undefined_call_target() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "function main(): i32 { return helper(); }\n",
        );
        let error = process.compile().expect_err("expected compile error");
        match error {
            crate::compiler::CompileError::Frontend(message) => {
                assert!(
                    message.contains("cannot resolve call 'helper'"),
                    "unexpected message: {message}"
                );
            }
            other => panic!("expected frontend semantic error, got {other:?}"),
        }
    }

    #[test]
    fn aot_rejects_new_f32_math_intrinsics_before_reachability_pruning() {
        for (source, expected) in [
            (
                "function main(): f32 { return f32_sqrt(); }\n",
                "math intrinsic 'f32_sqrt' expects exactly one argument, found 0",
            ),
            (
                "function main(): i32 { return f32_to_bits(1); }\n",
                "math intrinsic 'f32_to_bits' argument expected f32 expression but found i32",
            ),
            (
                "function unused(): f32 { return f32_sqrt(); } function main(): i32 { return 0; }\n",
                "math intrinsic 'f32_sqrt' expects exactly one argument, found 0",
            ),
            (
                "function unused(): i32 { return f32_to_bits(true); } function main(): i32 { return 0; }\n",
                "math intrinsic 'f32_to_bits' argument expected f32 expression but found bool",
            ),
        ] {
            let mut process = AotProcess::new();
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
            assert!(process.artifacts().is_empty());
        }
    }

    #[test]
    fn aot_process_rejects_removed_public_graphics_frame_calls_in_frontend() {
        let project_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for removed_name in ["begin_frame", "end_frame"] {
            for mode in ["direct", "helper"] {
                let source = if mode == "direct" {
                    format!(
                        "import \"src/stdlib/graphics.stasis\";\nfunction main(): i32 {{ {removed_name}(); return 0; }}\n"
                    )
                } else {
                    format!(
                        "import \"src/stdlib/graphics.stasis\";\nfunction helper(): void {{ {removed_name}(); }}\nfunction main(): i32 {{ helper(); return 0; }}\n"
                    )
                };
                let mut process = AotProcess::new();
                process
                    .set_project_root(project_root.to_string_lossy())
                    .expect("set graphics API project root");
                process.upsert_file(format!("removed_{removed_name}_{mode}.stasis"), source);
                let error = process
                    .compile()
                    .expect_err("removed public frame API must fail in the frontend");
                match error {
                    crate::compiler::CompileError::Frontend(message) => {
                        assert!(
                            message.starts_with(&format!("cannot resolve call '{removed_name}'")),
                            "unexpected diagnostic for {removed_name} {mode}: {message}"
                        );
                        assert!(
                            message.contains("host owns the entire frame lifecycle")
                                && message.contains("remove this call")
                                && message.contains("publishes or aborts the frame"),
                            "missing migration guidance for {removed_name} {mode}: {message}"
                        );
                    }
                    other => {
                        panic!("removed public frame API must be a frontend error, got {other:?}")
                    }
                }
                assert!(
                    process.artifacts().is_empty(),
                    "frontend rejection for {removed_name} {mode} must emit no artifacts"
                );
            }
        }

        let mut process = AotProcess::new();
        process.upsert_file(
            "unknown_helper.stasis",
            "function main(): i32 { missing_frame_helper(); return 0; }\n",
        );
        let error = process
            .compile()
            .expect_err("unknown helper must fail in the frontend");
        match error {
            crate::compiler::CompileError::Frontend(message) => assert_eq!(
                message, "cannot resolve call 'missing_frame_helper'",
                "unknown helper diagnostic changed: {message}"
            ),
            other => panic!("unknown helper must be a frontend error, got {other:?}"),
        }
        assert!(
            process.artifacts().is_empty(),
            "unknown helper rejection must emit no artifacts"
        );
    }

    #[test]
    fn aot_process_incremental_compile_emits_only_changed_function() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "function helper(): i32 { return 1; }\nfunction main(): i32 { return 2; }\n",
        );
        let first = process.compile().expect("first compile");
        assert_eq!(first.emit.emitted_functions, 1);
        assert_eq!(process.artifacts().len(), 1);

        process.upsert_file(
            "sample.stasis",
            "function helper(): i32 { return 3; }\nfunction main(): i32 { return 2; }\n",
        );
        let second = process.compile().expect("second compile");
        assert_eq!(second.emit.emitted_functions, 0);
        assert_eq!(process.artifacts().len(), 1);
    }

    #[test]
    fn aot_process_compacts_retained_object_bytes_after_recompile() {
        let mut process = AotProcess::new();
        process.upsert_file("sample.stasis", "function main(): i32 { return 1; }\n");
        process.compile().expect("first compile");
        assert_eq!(process.object_bytes.len(), 1);
        assert_eq!(process.artifacts().len(), 1);
        assert_eq!(process.artifacts()[0].object_index, 0);

        process.upsert_file("sample.stasis", "function main(): i32 { return 9; }\n");
        process.compile().expect("second compile");
        assert_eq!(process.object_bytes.len(), 1);
        assert_eq!(process.artifacts().len(), 1);
        assert_eq!(process.artifacts()[0].object_index, 0);
    }

    #[test]
    fn aot_process_rebuilds_string_literal_table_each_compile() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "function main(): i32 { print_string(\"first\"); return 0; }\n",
        );
        process.compile().expect("first compile");
        assert_eq!(process.string_literals().len(), 1);

        process.upsert_file(
            "sample.stasis",
            "function main(): i32 { print_string(\"second\"); return 0; }\n",
        );
        process.compile().expect("second compile");
        assert_eq!(process.string_literals().len(), 1);
        assert!(process
            .string_literals()
            .values()
            .any(|value| value == "second"));
    }

    #[test]
    fn release_aot_keeps_reachable_const_string_paths() {
        let mut process = AotProcess::new();
        process.set_reachability_policy(ReachabilityPolicy::Release);
        process.upsert_file(
            "asset_paths.stasis",
            "const FONT_PATH: string = \"/assets/font.ttf\";\n\
             const RELOAD_PATH: string = \"/assets/reload-only.ttf\";\n\
             function main(): i32 { print_string(FONT_PATH); print_string(\"inline\"); return 0; }\n\
             function on_code_swap(): void { print_string(RELOAD_PATH); }\n",
        );

        process
            .compile()
            .expect("compile release AOT asset path fixture");
        let literals = process.string_literals().values().collect::<BTreeSet<_>>();
        assert!(literals.contains(&"/assets/font.ttf".to_string()));
        assert!(literals.contains(&"inline".to_string()));
        assert!(!literals.contains(&"/assets/reload-only.ttf".to_string()));
    }

    #[test]
    fn aot_process_prefers_known_runtime_extern_symbol_over_source_alias() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "extern function print_i32(value: i32): void;\nfunction main(): i32 { print_i32(7); return 0; }\n",
        );

        process.compile().expect("compile");
        let analysis = &process
            .program_snapshot
            .as_ref()
            .expect("program snapshot")
            .analysis;
        assert_eq!(analysis.resolved_extern_signatures.len(), 1);
        assert_eq!(
            analysis.resolved_extern_signatures[0].symbol,
            "stasis_jit_print_i32"
        );
    }

    #[test]
    fn aot_process_accepts_explicit_single_symbol_extern() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "function @extern(\"custom_symbol\") custom(value: i32): i32;\nfunction main(): i32 { return custom(7); }\n",
        );

        process.compile().expect("compile");
        let analysis = &process
            .program_snapshot
            .as_ref()
            .expect("program snapshot")
            .analysis;
        assert_eq!(analysis.resolved_extern_signatures.len(), 1);
        assert_eq!(
            analysis.resolved_extern_signatures[0].symbol,
            "custom_symbol"
        );
    }

    #[test]
    fn aot_process_resolves_native_network_client_mailbox_contract() {
        let network_client = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../src/stdlib/network_client.stasis"
        ));
        let mut process = AotProcess::new();
        process.upsert_file(
            "vendor/stasis/stdlib/network_client.stasis",
            format!(
                "{network_client}\nfunction main(): i32 {{ return network_client_supported(); }}\n"
            ),
        );

        process
            .compile()
            .expect("compile native network client AOT");
        let signatures = &process
            .program_snapshot
            .as_ref()
            .expect("program snapshot")
            .analysis
            .resolved_extern_signatures;
        let actual = signatures
            .iter()
            .map(|signature| signature.symbol.as_str())
            .collect::<BTreeSet<_>>();
        let expected = [
            "stasis_web_network_supported",
            "stasis_web_network_connect",
            "stasis_web_network_status",
            "stasis_web_network_poll",
            "stasis_web_network_send",
            "stasis_web_network_resume_seat",
            "stasis_web_network_last_sequence",
            "stasis_web_network_checkpoint",
        ]
        .into_iter()
        .collect::<BTreeSet<_>>();
        assert_eq!(actual, expected);
    }

    #[test]
    fn ad_extern_and_aot_export_contract() {
        let expected = [
            "stasis_jit_ad_request",
            "stasis_jit_ad_poll",
            "stasis_jit_ad_gameplay_blocked",
            "stasis_jit_ad_take_reward",
            "stasis_jit_ad_release",
            "stasis_jit_portal_lifecycle",
        ]
        .into_iter()
        .collect::<BTreeSet<_>>();
        for symbol in &expected {
            assert!(
                super::super::runtime_exports::is_aot_runtime_export_symbol(symbol),
                "missing AOT runtime export {symbol}"
            );
        }

        let mut process = AotProcess::new();
        let source = format!(
            "import \"stdlib/ad_tasks.stasis\";\nimport \"stdlib/portal_lifecycle.stasis\";\n{}",
            include_str!("../../../../tests/stasis/seams/native_ad_unavailable.stasis.fixture")
        );
        process.upsert_file(
            "stdlib/ad_tasks.stasis",
            include_str!("../../../../src/stdlib/ad_tasks.stasis"),
        );
        process.upsert_file(
            "stdlib/portal_lifecycle.stasis",
            include_str!("../../../../src/stdlib/portal_lifecycle.stasis"),
        );
        process.upsert_file("native_ad_unavailable.stasis", source);
        process
            .compile()
            .expect("compile native stdlib unavailable ad fixture");
        let signatures = &process
            .program_snapshot
            .as_ref()
            .expect("AOT program snapshot")
            .analysis
            .resolved_extern_signatures;
        let actual = signatures
            .iter()
            .map(|signature| (signature.symbol.as_str(), signature))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(actual.len(), expected.len());
        for (symbol, parameters, return_type) in [
            ("stasis_jit_ad_request", vec![TYPE_ID_I32], TYPE_ID_I32),
            ("stasis_jit_ad_poll", vec![TYPE_ID_I32], TYPE_ID_I32),
            ("stasis_jit_ad_gameplay_blocked", Vec::new(), TYPE_ID_I32),
            ("stasis_jit_ad_take_reward", vec![TYPE_ID_I32], TYPE_ID_I32),
            ("stasis_jit_ad_release", vec![TYPE_ID_I32], TYPE_ID_VOID),
            (
                "stasis_jit_portal_lifecycle",
                vec![TYPE_ID_I32],
                TYPE_ID_VOID,
            ),
        ] {
            let signature = actual
                .get(symbol)
                .unwrap_or_else(|| panic!("missing {symbol}"));
            assert_eq!(signature.params, parameters, "parameter ABI for {symbol}");
            assert_eq!(
                signature.return_type, return_type,
                "return ABI for {symbol}"
            );
        }

        #[cfg(windows)]
        {
            let link_config =
                resolve_link_config_for_smoke().expect("configured Windows AOT linker");
            let result = run_linked_i32_noarg_fixture(
                &process,
                "main",
                "native_ad_unavailable",
                &link_config,
            )
            .expect("link and execute native ad ABI AOT fixture");
            assert_eq!(result, 0);
        }
    }

    #[test]
    fn aot_emits_external_url_call_and_retains_its_string_literal() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "external_url.stasis",
            "function @extern(\"stasis_jit_open_external_url\") open_external_url_raw(url: string): i32; function open_external_url(url: string): i32 { return open_external_url_raw(url); } function main(): i32 { return open_external_url(\"https://www.maddoxlabs.com/\"); }",
        );
        let clif = capture_aot_clif_by_function(&mut process);

        assert!(
            clif.get("open_external_url")
                .expect("external URL wrapper CLIF")
                .contains("call"),
            "AOT wrapper must emit the host call"
        );
        assert!(process
            .string_literals()
            .values()
            .any(|literal| literal == "https://www.maddoxlabs.com/"));
    }

    #[cfg(windows)]
    #[test]
    fn aot_links_and_executes_external_url_headless_contract() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };
        let deps_dir = std::env::current_exe()
            .expect("current test executable")
            .parent()
            .expect("Cargo deps directory")
            .to_path_buf();
        let (_, runtime_dll) = ensure_test_dynload_artifacts(&deps_dir);
        if !test_signing_configured() && !signed_execution_required() {
            return;
        }
        validate_configured_signer(&runtime_dll);
        let mut process = AotProcess::new();
        process.upsert_file(
            "external_url.stasis",
            "function @extern(\"stasis_jit_open_external_url\") open_external_url_raw(url: string): i32; function open_external_url(url: string): i32 { return open_external_url_raw(url); } function main(): i32 { return 10 + open_external_url(\"https://www.maddoxlabs.com/\"); }",
        );
        process.compile().expect("compile external URL AOT fixture");

        let Some(result) =
            run_linked_i32_noarg_fixture(&process, "main", "external_url_headless", &link_config)
        else {
            return;
        };
        assert_eq!(result, 10, "headless AOT execution must ignore the request");
    }

    #[test]
    fn aot_process_accepts_known_runtime_shim_families() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "extern function sleep_ms(ms: i32): void;\nextern function audio_init(sample_rate: i32, channels: i32, target_latency_frames: i32): bool;\nfunction main(): i32 { sleep_ms(1); if (audio_init(48000, 2, 512)) { return 1; } return 0; }\n",
        );

        process.compile().expect("compile");
        let analysis = &process
            .program_snapshot
            .as_ref()
            .expect("program snapshot")
            .analysis;
        assert_eq!(analysis.resolved_extern_signatures.len(), 2);
        assert_eq!(
            analysis.resolved_extern_signatures[0].symbol,
            "stasis_jit_sleep_ms"
        );
        assert_eq!(
            analysis.resolved_extern_signatures[1].symbol,
            "stasis_jit_audio_init"
        );
    }

    #[test]
    fn aot_process_accepts_brickout_compatible_audio_asset_api() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "audio_asset_api.stasis",
            "function @extern(\"stasis_jit_audio_load_music\") audio_load_music(path: string): i32;\nfunction @extern(\"stasis_jit_audio_load_effect\") audio_load_effect(path: string): i32;\nfunction @extern(\"stasis_jit_audio_play_music\") audio_play_music(handle: i32, loop: bool, volume: f32): bool;\nfunction @extern(\"stasis_jit_audio_pause_music\") audio_pause_music(handle: i32, paused: bool): void;\nfunction @extern(\"stasis_jit_audio_set_music_volume\") audio_set_music_volume(handle: i32, volume: f32): void;\nfunction @extern(\"stasis_jit_audio_stop_music\") audio_stop_music(handle: i32): void;\nfunction @extern(\"stasis_jit_audio_play_effect\") audio_play_effect(handle: i32, volume: f32): bool;\nfunction main(): i32 { let music: i32 = audio_load_music(\"music.wav\"); let effect: i32 = audio_load_effect(\"effect.wav\"); audio_play_music(music, true, 0.4); audio_pause_music(music, true); audio_set_music_volume(music, 0.2); audio_stop_music(music); audio_play_effect(effect, 0.5); return music + effect; }\n",
        );
        process.compile().expect("aot compile audio asset API");
        let signatures = &process
            .program_snapshot
            .as_ref()
            .expect("program snapshot")
            .analysis
            .resolved_extern_signatures;
        assert_eq!(signatures.len(), 7);
        for symbol in [
            "stasis_jit_audio_load_music",
            "stasis_jit_audio_load_effect",
            "stasis_jit_audio_play_music",
            "stasis_jit_audio_pause_music",
            "stasis_jit_audio_set_music_volume",
            "stasis_jit_audio_stop_music",
            "stasis_jit_audio_play_effect",
        ] {
            assert!(signatures
                .iter()
                .any(|signature| signature.symbol == symbol));
        }
    }

    #[test]
    fn aot_process_compiles_audio_asset_playback_sample() {
        let sample = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../samples/audio_asset_playback/audio_asset_playback.stasis"
        ));
        // This unit flattens the sample and stdlib into one synthetic module, so
        // preserve the receiver call while dropping its real module qualifier.
        let source = sample
            .replace("import \"/vendor/stasis/src/stdlib/audio.stasis\";", "")
            .replace("import \"/vendor/stasis/src/stdlib/graphics.stasis\";", "")
            .replace("audio.refresh(audio_stream);", "audio_stream.refresh();");
        let asset_tasks = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../src/stdlib/asset_tasks.stasis"
        ));
        let audio = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../src/stdlib/audio.stasis"
        ))
        .replace("import \"graphics.stasis\";", "");
        let declarations = r#"
function init_window(width: i32, height: i32, title: string): bool { return true; }
function clear(r: f32, g: f32, b: f32, a: f32): void { return; }
"#;
        let mut process = AotProcess::new();
        process.upsert_file(
            "tests/stasis/compiler/audio_asset_playback.stasis",
            format!("{declarations}\n{asset_tasks}\n{audio}\n{source}"),
        );
        process.compile().expect("aot compile playback sample");
        let signatures = &process
            .program_snapshot
            .as_ref()
            .expect("program snapshot")
            .analysis
            .resolved_extern_signatures;
        for symbol in [
            "stasis_jit_audio_init",
            "stasis_jit_audio_shutdown",
            "stasis_jit_audio_is_available",
            "stasis_jit_audio_get_sample_rate",
            "stasis_jit_audio_get_channels",
            "stasis_jit_audio_get_queued_frames",
            "stasis_jit_audio_get_underruns",
            "stasis_jit_audio_push_f32_interleaved",
            "stasis_jit_audio_play",
            "stasis_jit_audio_stop",
            "stasis_jit_audio_voice_is_playing",
            "stasis_jit_audio_voice_set_paused",
            "stasis_jit_audio_voice_set_volume_pan",
        ] {
            assert!(
                signatures
                    .iter()
                    .any(|signature| signature.symbol == symbol),
                "missing canonical audio extern {symbol}"
            );
        }
        assert!(
            signatures
                .iter()
                .all(|signature| !signature.symbol.starts_with("audio_")),
            "legacy raw audio extern leaked into AOT analysis: {signatures:?}"
        );
    }

    #[test]
    fn aot_process_rejects_nonexplicit_unknown_extern_without_known_runtime_symbol() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "extern function totally_unknown(value: i32): i32;\nfunction main(): i32 { return totally_unknown(7); }\n",
        );

        let error = process.compile().expect_err("compile should fail");
        match error {
            crate::compiler::CompileError::Backend(message) => {
                assert!(
                    message.contains("unresolved extern call target 'totally_unknown'"),
                    "unexpected message: {message}"
                );
            }
            other => panic!("expected backend error, got {other:?}"),
        }
    }

    #[test]
    fn aot_process_rejects_fake_runtime_prefix_extern_without_export_contract_entry() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "tests/stasis/compiler/fake_graphics_extern.stasis",
            "extern function gfx_totally_missing(path: string, max_w: i32, max_h: i32): i32;\nfunction main(): i32 { return gfx_totally_missing(\"sprite.bmp\", 8, 8); }\n",
        );

        let error = process.compile().expect_err("compile should fail");
        match error {
            crate::compiler::CompileError::Backend(message) => {
                assert!(
                    message.contains("unresolved extern call target 'gfx_totally_missing'"),
                    "unexpected message: {message}"
                );
            }
            other => panic!("expected backend error, got {other:?}"),
        }
    }

    #[test]
    fn aot_process_reemits_reachable_functions_when_imported_constant_changes() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "main.stasis",
            "import \"constants.stasis\";\nfunction main(): i32 { return VALUE; }\n",
        );
        process.upsert_file("constants.stasis", "const VALUE: i32 = 11;\n");

        let first = process.compile().expect("first compile");
        assert_eq!(first.emit.emitted_functions, 1);
        assert_eq!(process.artifacts().len(), 1);

        process.upsert_file("constants.stasis", "const VALUE: i32 = 27;\n");
        let second = process.compile().expect("second compile");
        assert_eq!(
            second.emit.emitted_functions, 1,
            "main should be re-emitted when imported constants change"
        );
        assert_eq!(process.artifacts().len(), 1);
    }

    #[test]
    fn aot_process_rejects_unreachable_unresolved_call() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "function bad(): i32 { return missing(); }\nfunction tick(): i32 { return 1; }\n",
        );
        let error = process
            .compile()
            .expect_err("whole-program validation must reject unreachable unresolved calls");
        assert!(format!("{error:?}").contains("cannot resolve call 'missing'"));
        assert!(process.artifacts().is_empty());
    }

    #[test]
    fn aot_process_supports_binary_literal_return_expression() {
        let mut process = AotProcess::new();
        process.upsert_file("sample.stasis", "function main(): i32 { return 4 + 5; }\n");
        let report = process.compile().expect("aot compile");
        assert_eq!(report.index.parsed_functions, 1);
        assert_eq!(report.emit.emitted_functions, 1);
        assert!(process.artifacts()[0].object_bytes_len > 0);
    }

    #[test]
    fn aot_process_supports_f64_global_field_set_and_read() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "struct Layout { width: f64; }\nglobal state: Layout;\nfunction main(): i32 { state.width = 3.5; let w: f64 = state.width; if (w > 3.0) { return 1; } return 0; }\n",
        );
        let report = process.compile().expect("aot compile");
        assert_eq!(report.index.parsed_functions, 1);
        assert_eq!(report.emit.emitted_functions, 1);
        assert!(process.artifacts()[0].object_bytes_len > 0);
    }

    #[test]
    fn aot_process_supports_void_return_functions() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "function on_code_swap(): void { return; }\n",
        );
        let report = process.compile().expect("aot compile");
        assert_eq!(report.index.parsed_functions, 1);
        assert_eq!(report.emit.emitted_functions, 1);
        assert_eq!(process.artifacts().len(), 1);
        assert!(process.artifacts()[0].object_bytes_len > 0);
    }

    #[test]
    fn aot_process_defaults_to_speed_optimization_profile() {
        let process = AotProcess::new();
        assert_eq!(
            process.optimization_profile(),
            AotOptimizationProfile::Speed
        );
    }

    #[test]
    fn aot_process_emits_android_arm64_elf_objects_when_target_is_configured() {
        let mut process = AotProcess::new();
        process.set_target(stasis_jit::AotTarget::android_arm64_default());
        process.upsert_file(
            "sample.stasis",
            "global State { value: i32; }\nfunction helper(): i32 { return State.value; }\nfunction main(): i32 { State.value = 7; return helper(); }\n",
        );
        process.compile().expect("android aot compile");

        let mut relocation_count = 0;
        for bytes in &process.object_bytes {
            let object = File::parse(bytes.as_slice()).expect("parse emitted object");
            assert_eq!(object.format(), BinaryFormat::Elf);
            assert_eq!(object.architecture(), Architecture::Aarch64);
            for section in object.sections() {
                for (_, relocation) in section.relocations() {
                    relocation_count += 1;
                    assert_ne!(
                        relocation.kind(),
                        RelocationKind::Absolute,
                        "Android AOT objects must be position independent"
                    );
                }
            }
        }
        assert!(
            relocation_count > 0,
            "fixture should exercise AOT relocations"
        );
    }

    #[test]
    fn aot_process_emits_ios_arm64_macho_objects_when_target_is_configured() {
        let mut process = AotProcess::new();
        process.set_target(stasis_jit::AotTarget::ios_arm64_default());
        process.upsert_file(
            "sample.stasis",
            "global State { value: i32; }\nfunction helper(): i32 { return State.value; }\nfunction main(): i32 { State.value = 7; return helper(); }\n",
        );
        process.compile().expect("ios aot compile");

        for bytes in &process.object_bytes {
            let object = File::parse(bytes.as_slice()).expect("parse emitted object");
            assert_eq!(object.format(), BinaryFormat::MachO);
            assert_eq!(object.architecture(), Architecture::Aarch64);
        }
    }

    #[test]
    fn aot_engine_bundle_writes_manifest_and_required_entrypoints() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "global host_i32: i32[768];\n\
             global observed_key: i32;\n\
             function tick(): void { observed_key = host_i32[32]; return; }\n\
             function render(): void { return; }\n\
             function on_code_swap(): void { return; }\n",
        );
        process.compile().expect("compile");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let bundle_dir = std::env::temp_dir().join(format!("stasis_aot_bundle_{stamp}"));
        let bundle = process
            .write_engine_bundle(&EngineEntrypoints::runtime_default(), &bundle_dir)
            .expect("write bundle");
        assert!(bundle.manifest_path.exists(), "manifest should exist");
        assert_eq!(
            bundle.object_paths_by_function.contains_key("tick"),
            true,
            "expected tick object path"
        );
        let expected_extension = if cfg!(windows) { "obj" } else { "o" };
        assert!(
            bundle
                .object_paths_by_function
                .values()
                .all(|path| path.extension().and_then(|value| value.to_str())
                    == Some(expected_extension)),
            "native engine bundle should keep host object suffixes"
        );
        assert_eq!(
            bundle.object_paths_by_function.contains_key("render"),
            true,
            "expected render object path"
        );
        let manifest = fs::read_to_string(&bundle.manifest_path).expect("read manifest");
        assert!(
            manifest.contains("\"optimization_profile\": \"speed\""),
            "manifest should include speed optimization profile"
        );
        assert!(
            manifest.contains("\"tick\": \"tick\"") && manifest.contains("\"render\": \"render\""),
            "manifest should include required entrypoints"
        );
        let manifest_json: serde_json::Value =
            serde_json::from_str(&manifest).expect("valid manifest JSON");
        let replay = &manifest_json["replay_compatibility"];
        assert_eq!(replay["schema"], "stasis.replay_compatibility.v1");
        assert_eq!(replay["support"], "metadata_only");
        assert_eq!(replay["host_frame_schema_version"], 4);
        assert_eq!(replay["host_i32_count"], 768);
        assert_eq!(replay["host_f32_count"], 64);
        assert_eq!(replay["observed_i32"][0]["slot"], 0);
        assert_eq!(replay["observed_i32"][0]["index"], 32);
        assert_eq!(replay["observed_i32"][0]["path"], "keys[0]");
        assert_eq!(replay["observed_i32"][0]["family"], "keyboard");
        assert_eq!(replay["observed_f32"], serde_json::json!([]));
        assert_eq!(replay["input_usage_sha256"].as_str().unwrap().len(), 64);
        assert_eq!(replay["state_layout_sha256"].as_str().unwrap().len(), 64);
        assert_eq!(replay["compiler_layout_sha256"].as_str().unwrap().len(), 64);
        let state_snapshot = &replay["state_snapshot"];
        assert_eq!(state_snapshot["schema"], "stasis.replay_state_snapshot.v2");
        assert_eq!(state_snapshot["abi_version"], 2);
        assert_eq!(state_snapshot["support"], "descriptor_only");
        assert_eq!(state_snapshot["byte_order"], "little_endian");
        assert_eq!(state_snapshot["required_bytes"], 4);
        assert_eq!(state_snapshot["entries"].as_array().unwrap().len(), 1);
        assert_eq!(state_snapshot["entries"][0]["kind"], "scalar");
        assert_eq!(state_snapshot["entries"][0]["path"], "observed_key");
        assert_eq!(state_snapshot["entries"][0]["storage_type"], "i32");
        assert_eq!(state_snapshot["entries"][0]["offset"], 0);
        assert_eq!(
            state_snapshot["restore_operation"],
            "stasis_replay_state_snapshot_restore"
        );
        assert_eq!(state_snapshot["unsupported_paths"], serde_json::json!([]));

        let _ = fs::remove_dir_all(&bundle_dir);
    }

    #[test]
    fn aot_engine_bundle_reserves_only_zero_argument_tick() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "function tick(value: i32): i32 { return value; }\n\
             function tick(): i32 { return 7; }\n\
             function main(): i32 { return tick(4); }\n\
             function render(): i32 { return 0; }\n\
             function on_code_swap(): void { return; }\n",
        );
        process.compile().expect("compile overloaded tick bundle");

        let zero_argument_tick = process
            .program_snapshot()
            .expect("program snapshot")
            .functions()
            .iter()
            .find(|function| function.name == "tick" && function.params.is_empty())
            .expect("zero-argument tick");
        let zero_argument_tick_id = zero_argument_tick.id;
        let parameterized_tick = process
            .program_snapshot()
            .expect("program snapshot")
            .functions()
            .iter()
            .find(|function| function.name == "tick" && !function.params.is_empty())
            .expect("parameterized tick");
        let parameterized_tick_id = parameterized_tick.id;
        let zero_argument_tick_symbol = process
            .artifacts()
            .iter()
            .find(|artifact| artifact.function_id == zero_argument_tick_id)
            .expect("zero-argument tick artifact")
            .symbol_name
            .clone();

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let bundle_dir = std::env::temp_dir().join(format!("stasis_aot_bundle_tick_arity_{stamp}"));
        let bundle = process
            .write_engine_bundle(&EngineEntrypoints::runtime_default(), &bundle_dir)
            .expect("write overloaded tick bundle");

        assert_eq!(
            bundle.object_paths_by_function.get("tick"),
            bundle
                .object_paths_by_function_id
                .get(&zero_argument_tick_id),
            "the host tick alias must point to tick()"
        );
        assert!(bundle
            .object_paths_by_function_id
            .contains_key(&parameterized_tick_id));
        let manifest = fs::read_to_string(&bundle.manifest_path).expect("read manifest");
        assert!(manifest.contains(&format!(
            "\"name\":\"tick\",\"symbol\":\"{}\",\"object\"",
            zero_argument_tick_symbol
        )));
        assert!(manifest.contains("\"parameter_count\":0"));
        assert!(manifest.contains("\"parameter_count\":1"));

        let _ = fs::remove_dir_all(&bundle_dir);
    }

    #[test]
    fn aot_engine_bundle_preserves_objects_for_overloaded_function_names() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "struct Sprite { handle: i32; }\nstruct TextRun { handle: i32; }\nglobal sprite: Sprite;\nglobal text: TextRun;\nfunction draw(self: Sprite, value: i32): void { self.handle = value; }\nfunction draw(self: TextRun, value: i32): void { self.handle = value + 7; }\nfunction main(): i32 { sprite.draw(30); text.draw(5); return sprite.handle + text.handle; }\nfunction tick(): void { return; }\nfunction render(): void { return; }\nfunction on_code_swap(): void { return; }\n",
        );
        process.compile().expect("compile overload bundle");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let bundle_dir = std::env::temp_dir().join(format!("stasis_aot_bundle_overloads_{stamp}"));
        let bundle = process
            .write_engine_bundle(&EngineEntrypoints::runtime_default(), &bundle_dir)
            .expect("write overload bundle");
        assert_eq!(
            bundle.object_paths_by_function_id.len(),
            process.artifacts().len(),
            "both draw overload objects must remain in the bundle"
        );
        assert!(!bundle.object_paths_by_function.contains_key("draw"));
        assert_eq!(bundle.object_paths().len(), process.artifacts().len());
        let draw_objects = bundle
            .object_paths()
            .filter_map(|path| path.file_name().and_then(|name| name.to_str()))
            .filter(|name| name.starts_with("draw_fn"))
            .collect::<Vec<_>>();
        assert_eq!(draw_objects.len(), 2);
        assert_ne!(draw_objects[0], draw_objects[1]);

        let _ = fs::remove_dir_all(&bundle_dir);
    }

    #[cfg(windows)]
    #[test]
    fn aot_engine_bundle_links_and_executes_same_named_receiver_methods() {
        let Some(mut link_config) = resolve_link_config_for_smoke() else {
            return;
        };
        let source = "function draw(self: i32, value: i32): i32 { return value; }\nfunction draw(self: f32, value: i32): i32 { return value + 7; }\nfunction main(): i32 { let sprite: i32 = 1; let text: f32 = 1.0; return sprite.draw(30) + text.draw(5); }\nfunction tick(): void { return; }\nfunction render(): void { return; }\nfunction on_code_swap(): void { return; }\n";
        let mut process = AotProcess::new();
        process.upsert_file("sample.stasis", source);
        process.compile().expect("compile receiver overload bundle");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_aot_receiver_bundle_{stamp}"));
        let bundle = process
            .write_engine_bundle(&EngineEntrypoints::runtime_default(), &temp_root)
            .expect("write receiver overload bundle");
        let main_id = process
            .compiler
            .functions()
            .iter()
            .find(|function| function.name == "main")
            .expect("main function")
            .id;
        let main_symbol = process
            .artifacts()
            .iter()
            .find(|artifact| artifact.function_id == main_id)
            .expect("main artifact")
            .symbol_name
            .clone();

        let deps_dir = std::env::current_exe()
            .expect("current test executable")
            .parent()
            .expect("Cargo deps directory")
            .to_path_buf();
        let (import_library, runtime_dll) = ensure_test_dynload_artifacts(&deps_dir);
        link_config.runtime_lib_paths.push(import_library);
        let copied_runtime_dll = temp_root.join("stasis_dynload.dll");
        fs::copy(&runtime_dll, &copied_runtime_dll).expect("copy AOT test runtime");
        sign_test_executable(&copied_runtime_dll);
        let executable = temp_root.join("receiver_bundle.exe");
        let object_paths = bundle.object_paths().cloned().collect::<Vec<_>>();
        stasis_jit::link_objects_to_executable(
            &object_paths,
            &executable,
            &main_symbol,
            &link_config,
        )
        .expect("link every receiver overload object");
        sign_test_executable(&executable);
        let status = Command::new(&executable)
            .status()
            .unwrap_or_else(|error| panic!("failed to run {}: {error}", executable.display()));
        assert_eq!(status.code(), Some(42));

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn aot_engine_bundle_manifest_includes_string_literals() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "function tick(): void { print_string(\"hello\\n\"); return; }\nfunction render(): void { return; }\nfunction on_code_swap(): void { return; }\n",
        );
        process.compile().expect("compile");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let bundle_dir = std::env::temp_dir().join(format!("stasis_aot_bundle_literals_{stamp}"));
        let bundle = process
            .write_engine_bundle(&EngineEntrypoints::runtime_default(), &bundle_dir)
            .expect("write bundle");

        let manifest = fs::read_to_string(&bundle.manifest_path).expect("read manifest");
        let literal_id = crate::backend::emit::hash_string_literal("hello\n");
        assert!(
            manifest.contains("\"string_literals\""),
            "manifest should include string_literals field"
        );
        assert!(
            manifest.contains(&format!("\"id\":{literal_id}")),
            "manifest should include expected literal id"
        );
        assert!(
            manifest.contains("\"value\":\"hello\\n\""),
            "manifest should include escaped literal value"
        );

        let _ = fs::remove_dir_all(&bundle_dir);
    }

    #[test]
    fn aot_process_prefers_runtime_string_shims_for_host_string_externs() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "tests/stasis/compiler/runtime_string_shims.stasis",
            "extern function gfx_load_sprite(path: string, max_w: i32, max_h: i32): i32;\nextern function gfx_release_sprite(handle: i32): void;\nfunction @extern(\"stasis_jit_gfx_release_font\") gfx_release_font(handle: i32): void;\nextern function load_font(path: string, size: i32): i32;\nextern function measure_text(font: i32, text: string): f32;\nfunction @extern(\"stasis_gfx_cache_text\") gfx_cache_text(font: i32, text: string): i32;\nextern function storage_load_i32(scope: string, key: string, fallback: i32): i32;\nextern function storage_save_i32(scope: string, key: string, value: i32): bool;\nfunction @extern(\"stasis_jit_storage_load_ascii\") storage_load_ascii(scope: string, key: string, out: ascii[], capacity: i32): i32;\nfunction @extern(\"stasis_jit_storage_save_ascii\") storage_save_ascii(scope: string, key: string, value: ascii[], length: i32): i32;\nfunction @extern(\"stasis_jit_clipboard_load_ascii\") clipboard_load_ascii(out: ascii[], capacity: i32): i32;\nfunction @extern(\"stasis_jit_clipboard_save_ascii\") clipboard_save_ascii(value: ascii[], length: i32): i32;\nfunction main(): i32 { gfx_release_sprite(0); gfx_release_font(0); return 0; }\n",
        );
        process.compile().expect("compile");

        let analysis = &process
            .program_snapshot
            .as_ref()
            .expect("program snapshot")
            .analysis;
        let resolved: BTreeMap<_, _> = analysis
            .resolved_extern_signatures
            .iter()
            .map(|signature| (signature.name.as_str(), signature.symbol.as_str()))
            .collect();

        assert_eq!(
            resolved.get("gfx_load_sprite").copied(),
            Some("stasis_jit_gfx_load_sprite")
        );
        assert_eq!(
            resolved.get("gfx_release_sprite").copied(),
            Some("stasis_jit_gfx_release_sprite")
        );
        assert_eq!(
            resolved.get("gfx_release_font").copied(),
            Some("stasis_jit_gfx_release_font")
        );
        assert_eq!(
            resolved.get("load_font").copied(),
            Some("stasis_jit_load_font")
        );
        assert_eq!(
            resolved.get("measure_text").copied(),
            Some("stasis_jit_measure_text")
        );
        assert_eq!(
            resolved.get("gfx_cache_text").copied(),
            Some("stasis_jit_gfx_cache_text")
        );
        assert_eq!(
            resolved.get("storage_load_i32").copied(),
            Some("stasis_jit_storage_load_i32")
        );
        assert_eq!(
            resolved.get("storage_save_i32").copied(),
            Some("stasis_jit_storage_save_i32")
        );
        assert_eq!(
            resolved.get("storage_load_ascii").copied(),
            Some("stasis_jit_storage_load_ascii")
        );
        assert_eq!(
            resolved.get("storage_save_ascii").copied(),
            Some("stasis_jit_storage_save_ascii")
        );
        assert_eq!(
            resolved.get("clipboard_load_ascii").copied(),
            Some("stasis_jit_clipboard_load_ascii")
        );
        assert_eq!(
            resolved.get("clipboard_save_ascii").copied(),
            Some("stasis_jit_clipboard_save_ascii")
        );
    }

    #[test]
    fn aot_process_resolves_font_status_runtime_shim() {
        let project_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut process = AotProcess::new();
        process
            .set_project_root(project_root.to_string_lossy())
            .expect("set asset extern AOT project root");
        process.upsert_file(
            "tests/stasis/seams/asset_extern_abi_probe.stasis",
            ASSET_EXTERN_FIXTURE,
        );
        process.compile().expect("compile asset extern AOT fixture");

        let analysis = &process
            .program_snapshot
            .as_ref()
            .expect("program snapshot")
            .analysis;
        let resolved: BTreeMap<_, _> = analysis
            .resolved_extern_signatures
            .iter()
            .map(|signature| (signature.name.as_str(), signature.symbol.as_str()))
            .collect();
        assert_eq!(
            resolved.get("gfx_font_status").copied(),
            Some("stasis_jit_font_status")
        );
    }

    #[test]
    fn aot_engine_bundle_manifest_includes_collection_max_lengths() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "global values: i32[12];\nfunction tick(): void { return; }\nfunction render(): void { return; }\nfunction on_code_swap(): void { return; }\n",
        );
        process.compile().expect("compile");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let bundle_dir =
            std::env::temp_dir().join(format!("stasis_aot_bundle_collections_{stamp}"));
        let bundle = process
            .write_engine_bundle(&EngineEntrypoints::runtime_default(), &bundle_dir)
            .expect("write bundle");

        let manifest = fs::read_to_string(&bundle.manifest_path).expect("read manifest");
        assert!(
            manifest.contains("\"collection_max_lengths\""),
            "manifest should include collection_max_lengths field"
        );
        assert!(
            manifest.contains("\"path\":\"values\"") && manifest.contains("\"max_length\":12"),
            "manifest should include seeded max_length row"
        );

        let _ = fs::remove_dir_all(&bundle_dir);
    }

    #[test]
    fn aot_engine_bundle_manifest_includes_hot_render_policy_without_pixels() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "tests/stasis/compiler/hot_render_manifest.stasis",
            r#"struct Sprite { handle: i32; width: i32; height: i32; }
global hero: Sprite;
function @asset_path(path) load_from(self: Sprite, path: string, width: i32, height: i32): bool { return width > 0 && height > 0; }
function draw(self: Sprite, x: f32, y: f32, alpha: i32, rotation: i32): void { return; }
function main(): void { hero.load_from("assets/hero.png", 32, 24); }
function tick(): void { return; }
function render(): void { hero.draw(0.0, 0.0, 255, 0); hero.draw(1.0, 1.0, 255, 0); }
function on_code_swap(): void { return; }
"#,
        );
        process.compile().expect("compile");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let bundle_dir = std::env::temp_dir().join(format!("stasis_aot_bundle_hot_{stamp}"));
        let bundle = process
            .write_engine_bundle(&EngineEntrypoints::runtime_default(), &bundle_dir)
            .expect("write bundle");
        let manifest = fs::read_to_string(&bundle.manifest_path).expect("read manifest");
        let json: serde_json::Value = serde_json::from_str(&manifest).expect("valid manifest JSON");
        assert_eq!(
            json["hot_render_metadata_version"],
            crate::backend::hot_render::HOT_RENDER_METADATA_VERSION
        );
        assert_eq!(
            json["hot_render_images"][0]["logical_path"],
            "assets/hero.png"
        );
        assert_eq!(json["hot_render_images"][0]["identity"], "hero");
        assert_eq!(json["hot_render_images"][0]["max_renders_per_render"], 2);
        assert_eq!(json["hot_render_images"][0]["atlas_eligible"], false);
        assert_eq!(json["hot_render_images"][0]["grouping_key"], "");
        assert_eq!(json["hot_render_transitions"].as_array().unwrap().len(), 1);
        assert_eq!(json["hot_render_transitions"][0]["from_identity"], "hero");
        assert_eq!(json["hot_render_transitions"][0]["to_identity"], "hero");
        assert_eq!(
            json["hot_render_transitions"][0]["max_transitions_per_render"],
            1
        );
        assert_eq!(json["hot_render_transitions"][0]["validity"], "finite");
        assert_eq!(
            json["hot_render_transitions"][0]["provenance"][0],
            "sequence_join"
        );
        assert_eq!(
            json["hot_render_transition_analysis"]["validity"],
            "complete"
        );
        assert_eq!(json["hot_render_transition_analysis"]["pair_count"], 1);
        assert_eq!(
            json["hot_render_transition_analysis"]["published_pair_count"],
            1
        );
        assert_eq!(
            json["hot_render_transition_analysis"]["omitted_pair_count"],
            0
        );
        assert!(json.get("atlas_pixels").is_none());

        let _ = fs::remove_dir_all(&bundle_dir);
    }

    #[test]
    fn aot_engine_bundle_errors_when_required_entrypoint_missing() {
        let mut process = AotProcess::new();
        process.upsert_file("sample.stasis", "function tick(): void { return; }\n");
        process.compile().expect("compile");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let bundle_dir = std::env::temp_dir().join(format!("stasis_aot_bundle_missing_{stamp}"));
        let error = process
            .write_engine_bundle(&EngineEntrypoints::runtime_default(), &bundle_dir)
            .expect_err("missing render should fail");
        assert!(
            error.contains("required engine entrypoint 'render' missing"),
            "unexpected message: {error}"
        );
        let _ = fs::remove_dir_all(&bundle_dir);
    }

    #[cfg(windows)]
    #[test]
    fn program_snapshot_multifile_jit_and_aot_executable_parity() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };
        let main = include_str!("../../../../tests/program_snapshot_parity_main.stasis");
        let helper = include_str!("../../../../tests/program_snapshot_parity_helper.stasis");
        let mut jit = crate::backend::jit::JitProcess::new();
        jit.upsert_file("main.stasis", main);
        jit.upsert_file("helper.stasis", helper);
        jit.compile().expect("compile JIT fixture");
        assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(7));

        let mut aot = AotProcess::new();
        aot.upsert_file("main.stasis", main);
        aot.upsert_file("helper.stasis", helper);
        aot.compile().expect("compile AOT fixture");
        assert_eq!(
            jit.program_snapshot().expect("JIT snapshot").functions(),
            aot.program_snapshot().expect("AOT snapshot").functions()
        );
        assert_eq!(
            jit.program_snapshot()
                .expect("JIT snapshot")
                .layout_digest(),
            aot.program_snapshot()
                .expect("AOT snapshot")
                .layout_digest()
        );
        if let Some(exit_code) =
            run_linked_i32_noarg_fixture(&aot, "main", "snapshot_parity", &link_config)
        {
            assert_eq!(exit_code, 7);
        }
    }

    #[test]
    fn qualified_same_name_calls_use_identical_jit_and_aot_module_graphs() {
        let main = include_str!("../../../../tests/module_graph/main.stasis");
        let one = include_str!("../../../../tests/module_graph/one.stasis");
        let two = include_str!("../../../../tests/module_graph/two.stasis");
        let files = [
            ("tests/module_graph/main.stasis", main),
            ("tests/module_graph/one.stasis", one),
            ("tests/module_graph/two.stasis", two),
        ];

        let mut jit = crate::backend::jit::JitProcess::new();
        for (path, source) in files {
            jit.upsert_file(path, source);
        }
        jit.compile().expect("qualified JIT compile");
        assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(18));

        let mut aot = AotProcess::new();
        for (path, source) in files {
            aot.upsert_file(path, source);
        }
        aot.compile().expect("qualified AOT compile");
        assert_eq!(
            jit.program_snapshot().unwrap().module_graph(),
            aot.program_snapshot().unwrap().module_graph()
        );

        #[cfg(windows)]
        {
            let link_config = resolve_link_config_for_smoke()
                .expect("qualified module graph acceptance requires a Windows linker");
            let result =
                run_linked_i32_noarg_fixture(&aot, "main", "qualified_module_graph", &link_config)
                    .expect("qualified module graph acceptance requires a linked executable");
            assert_eq!(result, 18);
        }
    }

    #[cfg(windows)]
    #[test]
    fn symbol_identity_multifile_jit_aot_is_root_relative_stable_and_executable() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };
        let main = include_str!("../../../../tests/symbol_identity_main.stasis");
        let helper = include_str!("../../../../tests/symbol_identity_helper.stasis");

        let mut jit = JitProcess::new();
        jit.set_project_root("C:/workspace/game")
            .expect("set JIT project root");
        jit.upsert_file("C:/workspace/game/src/main.stasis", main);
        jit.upsert_file("C:/workspace/game/src/helper.stasis", helper);
        jit.compile().expect("compile rooted JIT fixture");
        assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(11));

        let mut aot = AotProcess::new();
        aot.upsert_file("src/helper.stasis", helper);
        aot.upsert_file("src/main.stasis", main);
        aot.compile().expect("compile relative AOT fixture");
        let jit_ids = jit
            .program_snapshot()
            .expect("JIT snapshot")
            .functions()
            .iter()
            .map(|function| {
                (
                    function.name.clone(),
                    function.id,
                    function.symbol_id.clone(),
                )
            })
            .collect::<BTreeSet<_>>();
        let aot_ids = aot
            .program_snapshot()
            .expect("AOT snapshot")
            .functions()
            .iter()
            .map(|function| {
                (
                    function.name.clone(),
                    function.id,
                    function.symbol_id.clone(),
                )
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(jit_ids, aot_ids);

        let before_edit = jit_ids;
        jit.upsert_file(
            "C:/workspace/game/src/helper.stasis",
            "function helper(): i32 { return 8; }\n",
        );
        jit.compile().expect("compile helper body edit");
        assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(13));
        let after_edit = jit
            .program_snapshot()
            .expect("edited JIT snapshot")
            .functions()
            .iter()
            .map(|function| {
                (
                    function.name.clone(),
                    function.id,
                    function.symbol_id.clone(),
                )
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(before_edit, after_edit);

        if let Some(exit_code) =
            run_linked_i32_noarg_fixture(&aot, "main", "symbol_identity", &link_config)
        {
            assert_eq!(exit_code, 11);
        }
    }

    #[cfg(windows)]
    #[test]
    fn aot_process_links_and_executes_executable_smoke() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };

        let mut process = AotProcess::new();
        process.upsert_file("sample.stasis", "function main(): i32 { return 27; }\n");
        process.compile().expect("compile");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_aot_exe_smoke_{stamp}"));
        fs::create_dir_all(&temp_root).expect("create temp root");
        let exe_path = temp_root.join("main_smoke.exe");
        let link_result =
            process.link_executable_for_i32_noarg_function("main", &exe_path, &link_config);
        if let Err(ref message) = link_result {
            if message.contains("undefined symbol") {
                let _ = fs::remove_dir_all(&temp_root);
                return;
            }
        }
        link_result.expect("link executable");

        let status = run_signed_test_executable(&exe_path, &[]);
        assert_eq!(
            status.code(),
            Some(27),
            "expected executable to return exit code 27"
        );
        let _ = fs::remove_dir_all(&temp_root);
    }

    #[cfg(windows)]
    #[test]
    fn finite_text_coverage_snapshot_survives_linked_aot_execution() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };
        let mut process = AotProcess::new();
        process.upsert_file(
            "tests/stasis/text_coverage_linked_aot.stasis",
            r#"
extern function load_font(path: string, size: i32): i32;
extern function measure_text(font: i32, text: string): f32;
function main(): i32 {
    if (false) {
        let font: i32 = load_font("assets/linked.ttf", 18);
        let width: f32 = measure_text(font, "LINKED");
    }
    return 23;
}
"#,
        );
        process
            .compile()
            .expect("compile linked text coverage fixture");
        let crate::backend::text_coverage::TextCoverageProof::Finite {
            unicode_scalars,
            fonts,
            sinks,
        } = process
            .program_snapshot()
            .expect("linked text coverage snapshot")
            .text_coverage()
        else {
            panic!("linked AOT fixture must retain a finite proof");
        };
        assert_eq!(unicode_scalars, &[68, 69, 73, 75, 76, 78]);
        assert_eq!(fonts[0].path, "assets/linked.ttf");
        assert_eq!(sinks.len(), 1);
        let exit_code =
            run_linked_i32_noarg_fixture(&process, "main", "text_coverage", &link_config)
                .expect("linked text coverage AOT fixture");
        assert_eq!(exit_code, 23);
    }

    #[cfg(windows)]
    #[test]
    fn aot_fixed_and_view_max_length_link_and_execute() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };

        let source = "global storage: i32[4];\nfunction capacity(values: i32[]): i32 { return values.max_length; }\nfunction main(): i32 { return storage.max_length * 10 + capacity(storage); }\n";
        let mut process = AotProcess::new();
        process.upsert_file("max_length.stasis", source);
        process.compile().expect("compile max_length fixture");
        if let Some(exit_code) =
            run_linked_i32_noarg_fixture(&process, "main", "max_length", &link_config)
        {
            assert_eq!(exit_code, 44);
        }
    }

    #[test]
    fn aot_rejects_fixed_array_and_view_length_access() {
        let cases = [
            (
                "global read",
                "global values: i32[4]; function main(): i32 { return values.length; }",
                "array property 'values.length' is unavailable; use 'values.max_length' for declared capacity",
            ),
            (
                "conversion write",
                "global values: i32[4]; function main(): i32 { values.length.from_f32(2.0); return 0; }",
                "array property 'values.length' is unavailable; use 'values.max_length' for declared capacity",
            ),
            (
                "view compound write",
                "global storage: i32[4]; function update(values: i32[]): i32 { values.length += 1; return 0; } function main(): i32 { return update(storage); }",
                "array property 'values.length' is unavailable; use 'values.max_length' for declared capacity",
            ),
            (
                "view read",
                "global storage: i32[4]; function size(values: i32[]): i32 { return values.length; } function main(): i32 { return size(storage); }",
                "array property 'values.length' is unavailable; use 'values.max_length' for declared capacity",
            ),
            (
                "fixed parameter read",
                "global storage: i32[4]; function size(values: i32[4]): i32 { return values.length; } function main(): i32 { return size(storage); }",
                "array property 'values.length' is unavailable; use 'values.max_length' for declared capacity",
            ),
            (
                "nested global write",
                "struct State { values: i32[4]; } global state: State; function main(): i32 { state.values.length = 2; return 0; }",
                "array property 'state.values.length' is unavailable; use 'state.values.max_length' for declared capacity",
            ),
        ];

        for (name, source, expected) in cases {
            let mut process = AotProcess::new();
            process.upsert_file("array_length.stasis", source);
            let error = process.compile().expect_err(name);
            let diagnostic = format!("{error:?}");
            assert!(
                diagnostic.contains(expected),
                "unexpected {name} diagnostic: {error:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn aot_and_jit_execute_receiver_overloads_with_different_arities() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };
        let source = "function draw(self: i32, x: f32, alpha: i32): i32 { return self + alpha; }\nfunction draw(self: f32, x: f32, r: f32, g: f32, b: f32, a: f32): i32 { return 7; }\nfunction main(): i32 { let sprite: i32 = 5; let text: f32 = 2.0; return sprite.draw(1.0, 30) + text.draw(2.0, 1.0, 1.0, 1.0, 1.0); }\n";

        let mut jit = JitProcess::new();
        jit.upsert_file("sample.stasis", source);
        jit.compile().expect("JIT compile");
        let jit_result = jit.execute_i32_noarg_by_name("main").expect("JIT execute");

        let mut aot = AotProcess::new();
        aot.upsert_file("sample.stasis", source);
        aot.compile().expect("AOT compile");
        let Some(aot_result) = run_linked_i32_noarg_fixture(
            &aot,
            "main",
            "receiver_overloads_different_arities",
            &link_config,
        ) else {
            return;
        };

        assert_eq!(jit_result, 42);
        assert_eq!(aot_result, jit_result);
    }

    #[test]
    fn aot_process_compiles_nested_struct_receiver_call() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "struct Sprite { handle: i32; }\nstruct GameState { aura: Sprite; sprites: Sprite[2]; }\nglobal state: GameState;\nfunction set_handle(self: Sprite, value: i32): void { self.handle = value; }\nfunction main(): i32 { state.aura.set_handle(37); state.sprites[1].set_handle(5); return state.aura.handle + state.sprites[1].handle; }\n",
        );
        let report = process.compile().expect("AOT compile nested receiver");
        assert!(report.emit.emitted_functions >= 2);
    }

    #[test]
    fn aot_process_compiles_compound_assignment_to_receiver_array_fields() {
        let mut process = AotProcess::new();
        process.upsert_file(
            "receiver_array_compound.stasis",
            crate::backend::jit::RECEIVER_ARRAY_COMPOUND_TEST_SOURCE,
        );
        let report = process
            .compile()
            .expect("AOT compile receiver array compound assignment");
        assert!(report.emit.emitted_functions >= 2);
        assert!(process
            .artifacts()
            .iter()
            .all(|artifact| artifact.object_bytes_len > 0));
        #[cfg(windows)]
        {
            let deps_dir = std::env::current_exe()
                .expect("current test executable")
                .parent()
                .expect("Cargo deps directory")
                .to_path_buf();
            let (_, runtime_dll) = ensure_test_dynload_artifacts(&deps_dir);
            validate_configured_signer(&runtime_dll);
            let Some(link_config) = resolve_link_config_for_smoke() else {
                return;
            };
            let result = run_linked_i32_noarg_fixture(
                &process,
                "main",
                "receiver_array_compound",
                &link_config,
            )
            .expect("receiver-array AOT fixture must link and execute");
            assert_eq!(result, 29);
        }
    }

    #[cfg(windows)]
    #[test]
    fn aot_process_links_and_executes_nested_struct_receiver_call() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };
        let source = "struct Sprite { handle: i32; }\nstruct GameState { aura: Sprite; sprites: Sprite[2]; }\nglobal state: GameState;\nfunction set_handle(self: Sprite, value: i32): void { self.handle = value; }\nfunction main(): i32 { state.aura.set_handle(37); state.sprites[1].set_handle(5); return state.aura.handle + state.sprites[1].handle; }\n";
        let mut process = AotProcess::new();
        process.upsert_file("sample.stasis", source);
        process.compile().expect("AOT compile nested receiver");
        let result =
            run_linked_i32_noarg_fixture(&process, "main", "nested_struct_receiver", &link_config)
                .expect("nested receiver fixture must link and execute");
        assert_eq!(result, 42);
    }

    #[cfg(windows)]
    #[test]
    fn aot_process_links_and_executes_immediate_axis_layout_sample() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };

        let mut process = AotProcess::new();
        process.set_import_base_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."));
        process.upsert_file(
            "src/stdlib/ui_axis_layout.stasis",
            include_str!("../../../../src/stdlib/ui_axis_layout.stasis"),
        );
        process.upsert_file(
            "src/stdlib/testing/ui_layout_audit.stasis",
            include_str!("../../../../src/stdlib/testing/ui_layout_audit.stasis"),
        );
        process.upsert_file(
            "samples/immediate_axis_layout/placement.stasis",
            include_str!("../../../../samples/immediate_axis_layout/placement.stasis"),
        );
        process.upsert_file(
            "samples/immediate_axis_layout/verify.stasis",
            include_str!("../../../../samples/immediate_axis_layout/verify.stasis"),
        );
        process
            .compile()
            .expect("compile immediate axis layout sample");
        assert!(
            process.state_layout().scalars.is_empty(),
            "pure AOT placement fixture must not require runtime storage registration"
        );

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_immediate_axis_layout_{stamp}"));
        fs::create_dir_all(&temp_root).expect("create temp root");
        let exe_path = temp_root.join("immediate_axis_layout.exe");
        process
            .link_executable_for_i32_noarg_function("main", &exe_path, &link_config)
            .expect("link immediate axis layout without runtime library");

        let status = run_signed_test_executable(&exe_path, &[]);
        assert_eq!(
            status.code(),
            Some(0),
            "axis layout sample assertions failed"
        );
        let _ = fs::remove_dir_all(&temp_root);
    }

    #[cfg(windows)]
    #[test]
    fn aot_process_links_and_executes_internal_i32_call() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };

        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "function helper(): i32 { return 9; }\nfunction main(): i32 { return helper() + 1; }\n",
        );
        process.compile().expect("compile");
        assert_eq!(
            process.artifacts().len(),
            2,
            "expected both functions emitted"
        );

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_aot_exe_smoke_call_{stamp}"));
        fs::create_dir_all(&temp_root).expect("create temp root");
        let exe_path = temp_root.join("main_smoke_call.exe");
        let link_result =
            process.link_executable_for_i32_noarg_function("main", &exe_path, &link_config);
        if let Err(ref message) = link_result {
            if message.contains("undefined symbol") {
                eprintln!(
                    "skipping AOT internal-call smoke: runtime symbols not available at link time"
                );
                let _ = fs::remove_dir_all(&temp_root);
                return;
            }
        }
        link_result.expect("link executable");

        let status = run_signed_test_executable(&exe_path, &[]);
        assert_eq!(
            status.code(),
            Some(10),
            "expected executable to return exit code 10"
        );
        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn aot_inlines_eligible_expression_and_keeps_real_function_object() {
        // The CLIF hook sees every AOT compile in this test process, so the
        // fixture's function names are its own.
        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "function @inline inline_object_helper(value: i32): i32 { return value + 1; }\nfunction inline_object_main(): i32 { return inline_object_helper(9); }\n",
        );
        let captured = capture_aot_clif_by_function(&mut process);
        let main = captured.get("inline_object_main").expect("caller CLIF");
        assert!(
            !main.lines().any(|line| line.contains("call fn")),
            "eligible @inline call remained in AOT CLIF:\n{main}"
        );
        assert!(captured.contains_key("inline_object_helper"));
        assert_eq!(
            process.artifacts().len(),
            2,
            "AOT must retain a real object for an inline function"
        );
    }

    #[cfg(windows)]
    #[test]
    fn aot_and_jit_match_internal_call_fixture_results() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };

        let cases = [
            (
                "value_call",
                "function helper(): i32 { return 9; }\nfunction main(): i32 { return helper() + 1; }\n",
            ),
            (
                "void_call_statement",
                "function helper(): void { return; }\nfunction main(): i32 { helper(); return 7; }\n",
            ),
        ];

        for (label, source) in cases {
            let mut jit = JitProcess::new();
            jit.upsert_file("sample.stasis", source);
            jit.compile().expect("jit compile");
            let jit_result = jit
                .execute_i32_noarg_by_name("main")
                .unwrap_or_else(|error| panic!("jit execute {label}: {error}"));

            let mut aot = AotProcess::new();
            aot.upsert_file("sample.stasis", source);
            aot.compile().expect("aot compile");
            let Some(aot_result) = run_linked_i32_noarg_fixture(&aot, "main", label, &link_config)
            else {
                return;
            };

            assert_eq!(
                aot_result, jit_result,
                "AOT/JIT mismatch for internal call fixture '{label}'"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn direct_call_generation_sample_matches_jit_and_linked_aot() {
        let main_source = include_str!("../../../../samples/direct_call_generation/main.stasis");
        let math_source = include_str!("../../../../samples/direct_call_generation/math.stasis");
        let fixture_root = Path::new("direct_call_generation_fixture");

        let mut jit = JitProcess::new();
        jit.upsert_file(
            fixture_root.join("main.stasis").to_string_lossy(),
            main_source,
        );
        jit.upsert_file(
            fixture_root.join("math.stasis").to_string_lossy(),
            math_source,
        );
        jit.compile().expect("JIT sample compile");
        let jit_result = jit
            .execute_i32_noarg_by_name("main")
            .expect("JIT sample run");

        let mut aot = AotProcess::new();
        aot.upsert_file(
            fixture_root.join("main.stasis").to_string_lossy(),
            main_source,
        );
        aot.upsert_file(
            fixture_root.join("math.stasis").to_string_lossy(),
            math_source,
        );
        aot.compile().expect("AOT sample compile");
        assert_eq!(aot.artifacts().len(), 9);
        assert_eq!(jit_result, 17);
        let Some(link_config) = resolve_link_config_for_smoke() else {
            eprintln!("skipping linked AOT execution: no Windows linker found");
            return;
        };
        let Some(aot_result) =
            run_linked_i32_noarg_fixture(&aot, "main", "direct_call_generation", &link_config)
        else {
            return;
        };

        assert_eq!(aot_result, jit_result);
    }

    #[cfg(windows)]
    #[test]
    fn selective_jit_revision_sequence_matches_full_aot_builds() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };
        let revisions = [
            "function helper(): i32 { return 1; } function main(): i32 { return helper() + 1; }",
            "function helper(): i32 { return 2; } function main(): i32 { return helper() + 1; }",
        ];
        let mut jit = JitProcess::new();
        for (index, source) in revisions.iter().enumerate() {
            if index == 0 {
                jit.upsert_file("revision.stasis", *source);
                jit.compile().expect("initial JIT revision");
            } else {
                let mut candidate = jit.staged_candidate();
                candidate.upsert_file("revision.stasis", *source);
                candidate.compile_staged().expect("selective JIT revision");
                assert_eq!(
                    candidate
                        .generation_metadata()
                        .expect("selective metadata")
                        .emitted_function_ids
                        .len(),
                    2
                );
                jit = candidate;
            }
            let jit_result = jit
                .execute_i32_noarg_by_name("main")
                .expect("execute JIT revision");

            let mut aot = AotProcess::new();
            aot.upsert_file("revision.stasis", *source);
            aot.compile().expect("full AOT revision");
            let Some(aot_result) = run_linked_i32_noarg_fixture(
                &aot,
                "main",
                &format!("selective_revision_{index}"),
                &link_config,
            ) else {
                return;
            };
            assert_eq!(jit_result, (index as i32) + 2);
            assert_eq!(aot_result, jit_result);
        }
    }

    #[cfg(windows)]
    #[test]
    fn aot_and_jit_execute_deterministic_numeric_sample() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };
        let source = include_str!("../../../../samples/deterministic_numerics/main.stasis");
        let mut jit = JitProcess::new();
        jit.upsert_file("main.stasis", source);
        jit.compile().expect("JIT compile");
        let jit_result = jit.execute_i32_noarg_by_name("main").expect("JIT execute");

        let mut aot = AotProcess::new();
        aot.upsert_file("main.stasis", source);
        aot.compile().expect("AOT compile");
        let Some(aot_result) =
            run_linked_i32_noarg_fixture(&aot, "main", "deterministic_numerics", &link_config)
        else {
            return;
        };

        assert_eq!(jit_result, 0);
        assert_eq!(aot_result, jit_result);
    }

    #[test]
    fn parity_corpus_covers_shared_lowering_shapes() {
        for case in parity_corpus_cases() {
            run_parity_corpus_case(case);
        }
    }

    #[test]
    fn deterministic_numeric_lowering_is_width_explicit_on_arm64_targets() {
        let source =
            include_str!("../../../../samples/deterministic_numerics/main.stasis").replacen(
                "function main(): i32",
                "function deterministic_numeric_probe(): i32",
                1,
            ) + "\nfunction main(): i32 { return deterministic_numeric_probe(); }\n";
        for target in [
            stasis_jit::AotTarget::android_arm64_default(),
            stasis_jit::AotTarget::ios_arm64_default(),
        ] {
            let mut process = AotProcess::new();
            process.set_target(target);
            process.upsert_file("main.stasis", source.clone());
            let clif = capture_aot_clif_by_function(&mut process);
            let main = clif
                .get("deterministic_numeric_probe")
                .expect("deterministic numeric probe CLIF");
            for marker in ["load.i8", "load.i16", "ireduce.i8", "ireduce.i16", "sdiv"] {
                assert!(main.contains(marker), "missing {marker} in:\n{main}");
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn aot_process_links_and_executes_internal_void_call_statement() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };

        let mut process = AotProcess::new();
        process.upsert_file(
            "sample.stasis",
            "function helper(): void { return; }\nfunction main(): i32 { helper(); return 7; }\n",
        );
        process.compile().expect("compile");
        assert_eq!(
            process.artifacts().len(),
            2,
            "expected both functions emitted"
        );

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_aot_exe_smoke_voidcall_{stamp}"));
        fs::create_dir_all(&temp_root).expect("create temp root");
        let exe_path = temp_root.join("main_smoke_voidcall.exe");
        let link_result =
            process.link_executable_for_i32_noarg_function("main", &exe_path, &link_config);
        if let Err(ref message) = link_result {
            if message.contains("undefined symbol") {
                eprintln!(
                    "skipping AOT internal-void-call smoke: runtime symbols not available at link time"
                );
                let _ = fs::remove_dir_all(&temp_root);
                return;
            }
        }
        link_result.expect("link executable");

        let status = run_signed_test_executable(&exe_path, &[]);
        assert_eq!(
            status.code(),
            Some(7),
            "expected executable to return exit code 7"
        );
        let _ = fs::remove_dir_all(&temp_root);
    }

    #[cfg(windows)]
    #[test]
    fn aot_process_executable_smoke_reflects_incremental_recompile() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };

        let mut process = AotProcess::new();
        process.upsert_file("sample.stasis", "function main(): i32 { return 5; }\n");
        process.compile().expect("first compile");

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let temp_root = std::env::temp_dir().join(format!("stasis_aot_exe_smoke_inc_{stamp}"));
        fs::create_dir_all(&temp_root).expect("create temp root");

        let exe_first = temp_root.join("main_first.exe");
        let link_result =
            process.link_executable_for_i32_noarg_function("main", &exe_first, &link_config);
        if let Err(ref message) = link_result {
            if message.contains("undefined symbol") {
                eprintln!(
                    "skipping AOT executable incremental smoke: runtime symbols not available"
                );
                let _ = fs::remove_dir_all(&temp_root);
                return;
            }
        }
        link_result.expect("link first executable");
        let first_status = run_signed_test_executable(&exe_first, &[]);
        assert_eq!(first_status.code(), Some(5));

        process.upsert_file("sample.stasis", "function main(): i32 { return 9; }\n");
        process.compile().expect("second compile");
        let exe_second = temp_root.join("main_second.exe");
        process
            .link_executable_for_i32_noarg_function("main", &exe_second, &link_config)
            .expect("link second executable");
        let second_status = run_signed_test_executable(&exe_second, &[]);
        assert_eq!(second_status.code(), Some(9));

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[cfg(windows)]
    #[test]
    fn aot_expands_whole_bodies_and_rebuilds_callers_of_an_edited_callee() {
        let Some(link_config) = resolve_link_config_for_smoke() else {
            return;
        };
        fn source(bonus: i32) -> String {
            format!(
                "struct Enemy {{ hp: i32; armor: i32; }}
                 global enemies: Enemy[4];
                 function inline_fixture_small(value: i32): i32 {{ if (value < 0) {{ return 0 - value; }} return value + {bonus}; }}
                 function @inline inline_fixture_damage(self: Enemy, amount: i32): void {{
                     if (self.hp <= 0) {{ return; }}
                     let value: i32 = inline_fixture_small(amount - self.armor);
                     self.hp -= value;
                 }}
                 function inline_fixture_main(): i32 {{
                     foreach (let enemy, i in enemies) {{ enemy.hp = 20 + i; enemy.armor = i; }}
                     foreach (let enemy, i in enemies) {{ enemy.inline_fixture_damage(5); }}
                     return enemies[0].hp + enemies[3].hp + inline_fixture_small(-2);
                 }}
"
            )
        }

        // The CLIF hook sees every AOT compile in this test process, so the
        // fixture's function names are its own.
        let captured = Arc::new(Mutex::new(BTreeMap::<String, String>::new()));
        let _capture_guard = CLIF_CAPTURE_LOCK.lock().expect("lock CLIF capture");
        let sink = Arc::clone(&captured);
        set_clif_dump_hook(Some(Box::new(move |meta, func| {
            sink.lock()
                .expect("lock captured CLIF")
                .insert(meta.name.clone(), func.display().to_string());
        })));

        let mut process = AotProcess::new();
        process.upsert_file("sample.stasis", source(0));
        process.compile().expect("first compile");
        let main = captured
            .lock()
            .expect("lock captured CLIF")
            .get("inline_fixture_main")
            .cloned()
            .expect("main CLIF");
        assert!(
            !main.contains("call fn"),
            "AOT entry kept a call to an expandable body:
{main}"
        );

        // enemies[0]: 20 - 5 = 15. enemies[3]: 23 - 2 = 21. The last call returns 2.
        assert_eq!(
            run_linked_i32_noarg_fixture(
                &process,
                "inline_fixture_main",
                "inline_first",
                &link_config
            )
            .expect("first inline fixture must link and execute"),
            38
        );

        // Only the small helper changes. The entry holds two copies of it, one of them
        // through the damage receiver, so its object must be rebuilt as well.
        captured.lock().expect("lock captured CLIF").clear();
        process.upsert_file("sample.stasis", source(1));
        process.compile().expect("second compile");
        set_clif_dump_hook(None);
        assert!(
            captured
                .lock()
                .expect("lock captured CLIF")
                .contains_key("inline_fixture_main"),
            "editing an expanded callee did not rebuild its caller"
        );
        // Each hit is one stronger: 14 + 20 + 2.
        assert_eq!(
            run_linked_i32_noarg_fixture(
                &process,
                "inline_fixture_main",
                "inline_second",
                &link_config
            )
            .expect("second inline fixture must link and execute"),
            36
        );
    }

    #[cfg(windows)]
    fn resolve_link_config_for_smoke() -> Option<stasis_jit::AotLinkConfig> {
        if let Some(explicit) = std::env::var_os("STASIS_AOT_LINKER") {
            let explicit = PathBuf::from(explicit);
            eprintln!("AOT smoke linker: {}", explicit.display());
            return Some(stasis_jit::AotLinkConfig {
                linker_path: Some(explicit),
                runtime_lib_paths: vec![],
                target: stasis_jit::AotTarget::default(),
            });
        }
        for candidate in ["link.exe", "lld-link.exe"] {
            if let Some(linker_path) = resolve_windows_linker_path(candidate) {
                eprintln!("AOT smoke linker: {}", linker_path.display());
                return Some(stasis_jit::AotLinkConfig {
                    linker_path: Some(linker_path),
                    runtime_lib_paths: vec![],
                    target: stasis_jit::AotTarget::default(),
                });
            }
        }
        eprintln!("skipping AOT executable smoke test: no Windows linker found");
        None
    }

    #[cfg(windows)]
    fn resolve_windows_linker_path(candidate: &str) -> Option<PathBuf> {
        let output = Command::new("where").arg(candidate).output().ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .find(|path| path.is_absolute() && path.is_file())
    }

    #[cfg(windows)]
    #[test]
    fn aot_smoke_linker_prefers_absolute_msvc_path() {
        if std::env::var_os("STASIS_AOT_LINKER").is_some() {
            return;
        }
        let Some(expected_msvc) = resolve_windows_linker_path("link.exe") else {
            return;
        };
        let config = resolve_link_config_for_smoke().expect("MSVC linker config");
        assert_eq!(config.linker_path.as_deref(), Some(expected_msvc.as_path()));
        assert!(expected_msvc.is_absolute());
    }
}
