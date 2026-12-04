use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ops::Range;
use std::sync::Arc;

use crate::data_flow::{
    build_function_data_flow_summaries, compiler_local_types, validate_effect_contracts,
    validate_program_semantics_with_index, CompilerLocalType, FunctionDataFlowSummary,
    VisibleCallTarget,
};
use crate::frontend::body_parser::{find_struct_literal, parse_simple_statements_with_debug};
use crate::frontend::indexer::{hash_text, index_file_with_diagnostic, IndexedCallDependency};
use crate::frontend::module_graph::ModuleGraph;
use crate::frontend::types::{
    TypeId, TypeTable, TYPE_ID_I64, TYPE_ID_U16, TYPE_ID_U32, TYPE_ID_U8,
};
use crate::identity::{overload_discriminator, FnId, SymbolId};
use crate::ir::hir::{
    AssignTarget, DebugStatement, FunctionHIR, ParsedSimpleStatements, ResolvedCallTarget,
    SimpleCondition, SimpleExpr, SimpleStmt,
};
use crate::ir::inline::{hir_weight, InlineBodies, InlineBody, INLINE_AUTO_BODY_WEIGHT};

pub type FunctionId = FnId;
pub type FunctionStorageIndex = u32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    pub path: String,
    pub content: String,
    pub original_content: String,
    pub hash: u64,
    pub functions: Vec<FunctionId>,
    /// Resolved `asset_folder` listings declared by this file.
    pub asset_folders: crate::frontend::asset_folder::AssetFolderListings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionMeta {
    pub id: FunctionId,
    pub symbol_id: SymbolId,
    /// Dense compiler-owned storage position. Never serialize or use as identity.
    pub storage_index: FunctionStorageIndex,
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
    /// Requests body substitution at eligible call sites. The real function is still emitted.
    pub inline: bool,
    pub host_export: Option<crate::host_exports::HostExport>,
    /// Optional compile-time assertion over the function's reachable effects.
    pub effect_contract: Option<Vec<String>>,
    /// Caller-owned collection preflights required by this function.
    pub requires_contract: Option<Vec<String>>,
    pub dependencies: Vec<FunctionId>,
    pub dependents: Vec<FunctionId>,
    pub call_sites: Vec<FunctionCallSite>,
    pub dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionCallSite {
    pub callee: FunctionId,
    pub source_range: Range<u32>,
}

/// Parser-owned source item used by hosts that need function ranges/names before
/// choosing a target contract. Hosts must not independently reparse Stasis files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFunctionItem {
    pub path: String,
    pub name: String,
    pub source_range: Range<u32>,
    pub signature_range: Range<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceStructItem {
    pub path: String,
    pub name: String,
    pub definition_range: Range<u32>,
}

/// Parser-owned declaration bundle for editor tooling.  It is intentionally a
/// frontend record, not a semantic compilation result: callers use it for an
/// already-open workspace without inventing a second parser pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceWorkshopItems {
    pub layout: crate::frontend::parser::ParsedTypeLayout,
    pub functions: Vec<crate::frontend::parser::ParsedFunctionSignature>,
    pub typed_local_bindings: Vec<crate::frontend::parser::ParsedLocalBinding>,
    pub structs: Vec<crate::frontend::parser::ParsedStructDefinitionRange>,
}

pub fn source_workshop_items(source: &str) -> Result<SourceWorkshopItems, String> {
    Ok(SourceWorkshopItems {
        layout: crate::frontend::parser::parse_top_level_type_layout(source)?,
        functions: crate::frontend::parser::parse_top_level_functions(source)?,
        typed_local_bindings: crate::frontend::parser::parse_typed_local_bindings(source)?,
        structs: crate::frontend::parser::parse_top_level_struct_definitions(source)?,
    })
}

pub fn source_function_items(
    files: impl IntoIterator<Item = (String, String)>,
) -> Result<Vec<SourceFunctionItem>, String> {
    let mut items = Vec::new();
    for (path, content) in files {
        for item in crate::frontend::indexer::source_function_items(&content)? {
            items.push(SourceFunctionItem {
                path: path.clone(),
                name: item.name,
                source_range: item.source_range,
                signature_range: item.signature_range,
            });
        }
    }
    Ok(items)
}

pub fn source_struct_items(
    source: &str,
    path: impl Into<String>,
) -> Result<Vec<SourceStructItem>, String> {
    let path = path.into();
    crate::frontend::parser::parse_top_level_struct_definitions(source).map(|items| {
        items
            .into_iter()
            .map(|item| SourceStructItem {
                path: path.clone(),
                name: item.name,
                definition_range: item.definition_range.start as u32
                    ..item.definition_range.end as u32,
            })
            .collect()
    })
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SymbolEntry {
    name_hash: u64,
    function_id: FunctionId,
}

fn function_body_text<'a>(file: &'a SourceFile, function: &FunctionMeta) -> Option<&'a str> {
    file.content
        .get(function.source_range.start as usize..function.source_range.end as usize)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct StatementCacheKey {
    path: String,
    module_context_hash: u64,
    name_hash: u64,
    signature_hash: u64,
    body_hash: u64,
    /// Struct literals expand from struct declarations, so a body that uses
    /// one is re-parsed when any struct's fields or defaults change.
    struct_literal_fingerprint: u64,
}

#[derive(Debug, Clone, Default)]
struct ModuleResolutionIndex {
    function_indices_by_name: HashMap<String, Vec<usize>>,
    context_hash_by_path: BTreeMap<String, u64>,
}

impl ModuleResolutionIndex {
    fn build(graph: &ModuleGraph, files: &[SourceFile], functions: &[FunctionMeta]) -> Self {
        let mut function_indices_by_name: HashMap<String, Vec<usize>> = HashMap::new();
        let mut signatures_by_path: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for (index, function) in functions.iter().enumerate() {
            function_indices_by_name
                .entry(function.name.clone())
                .or_default()
                .push(index);
            let path = files[function.file_id as usize].path.as_str();
            signatures_by_path.entry(path).or_default().push(format!(
                "{path}|{}|{}|{}",
                function.module_alias, function.name, function.signature_hash
            ));
        }

        let context_hash_by_path = files
            .iter()
            .map(|file| {
                let visible_paths = graph.dependency_closure(&file.path);
                let mut context = visible_paths.iter().cloned().collect::<Vec<_>>();
                for path in &visible_paths {
                    if let Some(signatures) = signatures_by_path.get(path.as_str()) {
                        context.extend(signatures.iter().cloned());
                    }
                }
                (file.path.clone(), hash_text(&context.join("\n")))
            })
            .collect();

        Self {
            function_indices_by_name,
            context_hash_by_path,
        }
    }

    fn function_indices(&self, name: &str) -> &[usize] {
        self.function_indices_by_name
            .get(name)
            .map_or(&[], Vec::as_slice)
    }

    fn context_hash(&self, path: &str) -> Option<u64> {
        self.context_hash_by_path.get(path).copied()
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub struct SymbolTable {
    slots: Vec<Option<SymbolEntry>>,
    len: usize,
}

#[cfg(test)]
impl SymbolTable {
    const MIN_CAPACITY: usize = 8;
    const LOAD_FACTOR_NUMERATOR: usize = 7;
    const LOAD_FACTOR_DENOMINATOR: usize = 10;

    fn insert(&mut self, name_hash: u64, function_id: FunctionId) {
        self.ensure_capacity_for_insert();
        self.insert_no_resize(name_hash, function_id);
    }

    fn get(&self, name_hash: u64) -> Option<FunctionId> {
        if self.len == 0 || self.slots.is_empty() {
            return None;
        }

        let mut index = self.bucket_index(name_hash);
        loop {
            match self.slots[index] {
                Some(entry) if entry.name_hash == name_hash => return Some(entry.function_id),
                Some(_) => {
                    index = (index + 1) & (self.slots.len() - 1);
                }
                None => return None,
            }
        }
    }

    fn ensure_capacity_for_insert(&mut self) {
        if self.slots.is_empty() {
            self.slots = vec![None; Self::MIN_CAPACITY];
            self.len = 0;
            return;
        }

        let threshold =
            (self.slots.len() * Self::LOAD_FACTOR_NUMERATOR) / Self::LOAD_FACTOR_DENOMINATOR;
        if self.len + 1 <= threshold {
            return;
        }

        self.resize(self.slots.len() * 2);
    }

    fn resize(&mut self, requested_capacity: usize) {
        let mut capacity = requested_capacity.max(Self::MIN_CAPACITY);
        if !capacity.is_power_of_two() {
            capacity = capacity.next_power_of_two();
        }

        let previous_slots = std::mem::replace(&mut self.slots, vec![None; capacity]);
        self.len = 0;
        for entry in previous_slots.into_iter().flatten() {
            self.insert_no_resize(entry.name_hash, entry.function_id);
        }
    }

    fn insert_no_resize(&mut self, name_hash: u64, function_id: FunctionId) {
        let mut index = self.bucket_index(name_hash);
        loop {
            match &mut self.slots[index] {
                Some(entry) if entry.name_hash == name_hash => {
                    entry.function_id = function_id;
                    return;
                }
                Some(_) => {
                    index = (index + 1) & (self.slots.len() - 1);
                }
                slot @ None => {
                    *slot = Some(SymbolEntry {
                        name_hash,
                        function_id,
                    });
                    self.len += 1;
                    return;
                }
            }
        }
    }

    fn bucket_index(&self, name_hash: u64) -> usize {
        (name_hash as usize) & (self.slots.len() - 1)
    }

    #[cfg(test)]
    fn with_test_capacity(capacity: usize) -> Self {
        let mut table = Self::default();
        table.resize(capacity);
        table
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompileError {
    Frontend(String),
    Backend(String),
    Invariant(String),
}

pub type CompileResult<T> = Result<T, CompileError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexPassResult {
    pub parsed_functions: usize,
    pub dirty_functions: usize,
    pub signature_changed_functions: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmitPassResult {
    pub emitted_functions: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileReport {
    pub index: IndexPassResult,
    pub emit: EmitPassResult,
}

#[derive(Debug, Clone, Default)]
pub struct Compiler {
    files: Vec<SourceFile>,
    functions: Vec<FunctionMeta>,
    function_index_by_id: HashMap<FunctionId, usize>,
    types: TypeTable,
    parsed_statements: Vec<Vec<SimpleStmt>>,
    parsed_debug_statements: Vec<Vec<DebugStatement>>,
    parsed_statement_ids: BTreeSet<FunctionId>,
    /// Source body hashes of functions whose `body_hash` also covers the
    /// struct literal fingerprint; change detection compares source hashes.
    struct_literal_source_body_hashes: HashMap<SymbolId, u64>,
    statement_cache: HashMap<StatementCacheKey, ParsedSimpleStatements>,
    analysis_required_roots: Vec<String>,
    data_flow_summaries: Arc<[FunctionDataFlowSummary]>,
    data_flow_context_fingerprint: u64,
    #[cfg(test)]
    statement_parse_count: usize,
    last_source_diagnostic: Option<crate::SourceDiagnostic>,
    project_root: Option<String>,
    pending_path_error: Option<String>,
    module_graph: ModuleGraph,
    constant_declaration_index: crate::frontend::constant_index::CompileTimeDeclarationIndex,
    module_resolution: ModuleResolutionIndex,
    entry_roots: BTreeSet<String>,
    indexed_file_hashes: BTreeMap<String, u64>,
    asset_folder_listing: Option<BTreeSet<String>>,
    project_settings_api_enabled: bool,
}

impl Compiler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn upsert_file(&mut self, path: impl Into<String>, content: impl Into<String>) {
        let path = path.into();
        let normalized_path =
            match crate::identity::canonical_source_path(self.project_root.as_deref(), &path) {
                Ok(path) => path,
                Err(error) => {
                    self.pending_path_error = Some(error);
                    return;
                }
            };
        self.entry_roots.insert(normalized_path.clone());
        let content = content.into();
        self.upsert_loaded_file(normalized_path, content);
    }

    fn upsert_loaded_file(&mut self, normalized_path: String, content: String) {
        let hash = hash_text(&content);
        if let Some(existing) = self
            .files
            .iter_mut()
            .find(|file| file.path == normalized_path)
        {
            existing.content = content;
            existing.original_content = existing.content.clone();
            existing.hash = hash;
            return;
        }
        self.files.push(SourceFile {
            path: normalized_path,
            original_content: content.clone(),
            content,
            hash,
            functions: Vec::new(),
            asset_folders: Default::default(),
        });
    }

    /// Supplies the project's asset files (`assets/...` paths) for
    /// `asset_folder` instead of listing the filesystem under the project root.
    pub fn set_asset_folder_listing(&mut self, paths: impl IntoIterator<Item = String>) {
        self.asset_folder_listing = Some(paths.into_iter().collect());
    }

    /// Lists every declared asset folder again and folds each listing into its
    /// declaring file's hash, so added and removed files invalidate that file.
    fn resolve_asset_folders(&mut self) -> CompileResult<()> {
        for file in &mut self.files {
            let source = crate::frontend::asset_folder::AssetFolderSource {
                injected: self.asset_folder_listing.as_ref(),
                project_root: self.project_root.as_deref(),
            };
            let listings = crate::frontend::asset_folder::validate_no_asset_paths_storage(file)
                .and_then(|()| {
                    crate::frontend::asset_folder::resolve_file_asset_folders(file, source)
                });
            let listings = match listings {
                Ok(listings) => listings,
                Err(error) => {
                    self.last_source_diagnostic = Some(crate::SourceDiagnostic::new(
                        error.path,
                        error.range.start,
                        error.range.end,
                        error.symbol,
                        error.message.clone(),
                    ));
                    return Err(CompileError::Frontend(error.message));
                }
            };
            if !listings.is_empty() {
                file.hash = hash_text(&format!("{}\n{listings:?}", file.content));
            }
            file.asset_folders = listings;
        }
        Ok(())
    }

    pub fn retain_files(&mut self, paths: &BTreeSet<String>) {
        let normalized: BTreeSet<_> = paths
            .iter()
            .filter_map(|path| {
                crate::identity::canonical_source_path(self.project_root.as_deref(), path).ok()
            })
            .collect();
        self.files.retain(|file| normalized.contains(&file.path));
        self.entry_roots.retain(|path| normalized.contains(path));
    }

    pub fn set_project_root(&mut self, root: impl Into<String>) -> Result<(), String> {
        let root = root.into().replace('\\', "/");
        if root.to_ascii_uppercase().starts_with("//?/UNC/") {
            return Err(format!("UNC project roots are not supported: '{root}'"));
        }
        let root = root.strip_prefix("//?/").unwrap_or(&root).to_string();
        if !root.starts_with('/') && root.as_bytes().get(1) != Some(&b':') {
            return Err(format!("project root must be absolute: '{root}'"));
        }
        if root.starts_with("//") {
            return Err(format!("UNC project roots are not supported: '{root}'"));
        }
        self.project_root = Some(root);
        Ok(())
    }

    pub(crate) fn project_root(&self) -> Option<&str> {
        self.project_root.as_deref()
    }

    pub fn module_graph(&self) -> &ModuleGraph {
        &self.module_graph
    }

    pub(crate) fn constant_declaration_index(
        &self,
    ) -> &crate::frontend::constant_index::CompileTimeDeclarationIndex {
        &self.constant_declaration_index
    }

    pub fn refresh_module_graph(&mut self) -> CompileResult<()> {
        if self.entry_roots.is_empty() {
            self.module_graph = ModuleGraph::default();
            return Ok(());
        }
        let available: BTreeMap<String, String> = self
            .files
            .iter()
            .map(|file| (file.path.clone(), file.original_content.clone()))
            .collect();
        let synthetic_import = (self.project_settings_api_enabled
            && available
                .contains_key(crate::frontend::module_graph::GENERATED_PROJECT_SETTINGS_PATH))
        .then_some(crate::frontend::module_graph::GENERATED_PROJECT_SETTINGS_PATH);
        let project_root = self.project_root.clone();
        let mut confined_root = None;
        let allow_graphics_test_seams = cfg!(test)
            || project_root.as_deref().is_some_and(|root| {
                let repository_root =
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
                std::fs::canonicalize(root)
                    .ok()
                    .zip(std::fs::canonicalize(repository_root).ok())
                    .is_some_and(|(root, repository_root)| root == repository_root)
            });
        let result = ModuleGraph::load_with_graphics_test_seams(
            self.entry_roots.iter().cloned(),
            |path| {
                if let Some(source) = available.get(path) {
                    return Ok(source.clone());
                }
                let root = project_root.as_deref().ok_or_else(|| {
                    format!("missing imported module '{path}': compiler project root is not set")
                })?;
                if confined_root.is_none() {
                    confined_root = Some(
                        crate::frontend::module_graph::ConfinedProjectRoot::new(
                            std::path::Path::new(root),
                        )
                        .map_err(|message| {
                            format!("missing imported module '{path}': {message}")
                        })?,
                    );
                }
                confined_root.as_ref().unwrap().read_source(path)
            },
            allow_graphics_test_seams,
            synthetic_import,
        );
        let (mut graph, loaded_sources) = match result {
            Ok(result) => result,
            Err(diagnostic) => {
                let message = diagnostic.message.clone();
                self.last_source_diagnostic = Some(diagnostic);
                return Err(CompileError::Frontend(message));
            }
        };
        let imported: BTreeSet<String> = graph
            .modules()
            .values()
            .flat_map(|module| module.imports.iter().map(|import| import.target.clone()))
            .collect();
        let inferred_roots: BTreeSet<String> =
            self.entry_roots.difference(&imported).cloned().collect();
        if !inferred_roots.is_empty() {
            self.entry_roots = inferred_roots;
            graph.set_roots(self.entry_roots.clone());
        }
        let closure: BTreeSet<String> = graph.modules().keys().cloned().collect();
        self.files.retain(|file| closure.contains(&file.path));
        for (path, source) in loaded_sources {
            self.upsert_loaded_file(path, source);
        }
        self.files.sort_by(|left, right| left.path.cmp(&right.path));
        self.module_graph = graph;
        Ok(())
    }

    pub fn compile_with<F>(&mut self, mut emit_function: F) -> CompileResult<CompileReport>
    where
        F: FnMut(&FunctionMeta, &FunctionHIR, &TypeTable) -> Result<(), String>,
    {
        let index = self.check()?;
        let emit = self.emit_pass_with(&mut emit_function)?;
        Ok(CompileReport { index, emit })
    }

    pub fn index_pass(&mut self) -> CompileResult<IndexPassResult> {
        self.check()
    }

    pub fn check(&mut self) -> CompileResult<IndexPassResult> {
        let index = self.analyze_program()?;
        if let Err(error) = crate::backend::compile_analysis::validate_state_field_defaults(
            &self.files,
            &self.module_graph,
            &mut self.types,
            &self.constant_declaration_index,
        ) {
            let message = error.message.clone();
            self.last_source_diagnostic = Some(error.to_source_diagnostic());
            return Err(CompileError::Frontend(message));
        }
        let functions = self.functions.clone();
        for function in functions {
            let hir = match self.lower_function_to_hir(&function) {
                Ok(hir) => hir,
                Err(error) => {
                    self.record_function_diagnostic(&function, compile_error_message(&error));
                    return Err(error);
                }
            };
            if let Err(message) =
                crate::backend::compile_analysis::validate_owned_local_fixed_array_contract(
                    &hir,
                    &self.types,
                )
            {
                self.record_function_diagnostic(&function, &message);
                return Err(CompileError::Frontend(message));
            }
        }
        Ok(index)
    }

    fn analyze_program(&mut self) -> CompileResult<IndexPassResult> {
        self.last_source_diagnostic = None;
        if let Some(error) = self.pending_path_error.take() {
            return Err(CompileError::Frontend(error));
        }
        self.refresh_module_graph()?;
        if let Err((path, range, symbol, message)) =
            crate::frontend::constant_index::validate_group_declaration_names(&self.files)
        {
            self.last_source_diagnostic = Some(crate::SourceDiagnostic::new(
                path,
                range.start,
                range.end,
                symbol,
                message.clone(),
            ));
            return Err(CompileError::Frontend(message));
        }
        let constant_declaration_index =
            crate::frontend::constant_index::CompileTimeDeclarationIndex::build(&self.files)
                .map_err(|(path, message)| {
                    self.last_source_diagnostic = Some(
                        crate::SourceDiagnostic::new(path, 0, 0, String::new(), message.clone())
                            .with_code(crate::SourceDiagnosticCode::Parse),
                    );
                    CompileError::Frontend(message)
                })?;
        self.constant_declaration_index = constant_declaration_index.clone();
        let source_type_origins = crate::frontend::generics::expand_sources(
            &mut self.files,
            &self.module_graph,
            &constant_declaration_index,
        )
        .map_err(|error| {
            let diagnostic_file = error
                .path
                .as_deref()
                .and_then(|path| self.files.iter().find(|file| file.path == path))
                .or_else(|| self.files.first());
            self.last_source_diagnostic = diagnostic_file.map(|file| {
                let mut diagnostic = crate::SourceDiagnostic::new(
                    file.path.clone(),
                    error.start.min(file.original_content.len()),
                    error.end.min(file.original_content.len()),
                    error.symbol.clone(),
                    error.message.clone(),
                )
                .with_code(error.code.clone());
                diagnostic.related = error.related.clone();
                diagnostic
            });
            CompileError::Frontend(error.message)
        })?;
        self.types.replace_source_type_origins(source_type_origins);
        self.resolve_asset_folders()?;
        let changed_paths: Vec<String> = self
            .files
            .iter()
            .filter(|file| self.indexed_file_hashes.get(&file.path) != Some(&file.hash))
            .map(|file| file.path.clone())
            .collect();
        let mut reverse_invalidated: BTreeSet<String> = changed_paths
            .iter()
            .flat_map(|path| self.module_graph.invalidation_closure(path))
            .filter(|path| !changed_paths.contains(path))
            .collect();
        // A listing change alters no function text, so a changed file that
        // declares asset folders invalidates its own functions with its
        // importers. Comparing against the indexed hash (not the previous
        // listing) keeps this right after a failed analysis.
        let relisted_paths: Vec<&str> = self
            .files
            .iter()
            .filter(|file| !file.asset_folders.is_empty() && changed_paths.contains(&file.path))
            .map(|file| file.path.as_str())
            .collect();
        reverse_invalidated.extend(
            relisted_paths
                .iter()
                .flat_map(|path| self.module_graph.invalidation_closure(path)),
        );
        // The generic pass may remove declarations and append materialized
        // functions, so its `content` offsets are not source coordinates. The
        // budget annotation belongs to the user's declaration; validate it
        // against an original-source view as well.
        let original_files = original_source_files(&self.files);
        let has_tick_budget_annotation = original_files
            .iter()
            .any(|file| file.content.contains("@tick_budget_us"));
        let tick_budget_result = if has_tick_budget_annotation {
            crate::performance::tick_budget_us(&original_files)
        } else {
            Ok(None)
        };
        if let Err(message) = tick_budget_result {
            let file = original_files
                .iter()
                .find(|file| {
                    crate::performance::tick_budget_us(std::slice::from_ref(file)).is_err()
                })
                .or_else(|| {
                    original_files
                        .iter()
                        .filter(|file| file.content.contains("@tick_budget_us"))
                        .nth(1)
                })
                .or_else(|| original_files.first());
            if let Some(file) = file {
                let is_tick_budget_error = message.contains("tick_budget_us");
                let start = is_tick_budget_error
                    .then(|| file.content.find("@tick_budget_us"))
                    .flatten()
                    .unwrap_or(0);
                let end = if is_tick_budget_error {
                    start
                        .saturating_add("@tick_budget_us".len())
                        .min(file.content.len())
                } else {
                    file.content.len()
                };
                let symbol = is_tick_budget_error
                    .then(|| {
                        crate::frontend::parser::parse_top_level_functions(&file.original_content)
                            .ok()
                            .and_then(|functions| {
                                functions.into_iter().find(|function| {
                                    function
                                        .annotations
                                        .iter()
                                        .any(|annotation| annotation.name == "tick_budget_us")
                                })
                            })
                            .map(|function| function.name)
                    })
                    .flatten()
                    .unwrap_or_default();
                self.last_source_diagnostic = Some(crate::SourceDiagnostic::new(
                    file.path.clone(),
                    start,
                    end,
                    symbol,
                    message.clone(),
                ));
            }
            return Err(CompileError::Frontend(message));
        }
        let previous_hashes = self.capture_previous_hashes();
        self.struct_literal_source_body_hashes.clear();
        self.functions.clear();
        self.function_index_by_id.clear();
        self.parsed_statements.clear();
        self.parsed_debug_statements.clear();
        self.parsed_statement_ids.clear();
        let mut dependencies_by_function: Vec<Vec<IndexedCallDependency>> = Vec::new();
        let mut signature_changed_ids: Vec<FunctionId> = Vec::new();
        let mut required_template_changed_ids: Vec<FunctionId> = Vec::new();

        for file_id in 0..self.files.len() {
            let indexed =
                match index_file_with_diagnostic(&self.files[file_id].content, &mut self.types) {
                    Ok(indexed) => indexed,
                    Err(diagnostic) => {
                        let file = &self.files[file_id];
                        let diagnostic = originalize_index_diagnostic(
                            &file.original_content,
                            &file.content,
                            diagnostic,
                        );
                        self.last_source_diagnostic = Some(
                            crate::SourceDiagnostic::new(
                                file.path.clone(),
                                diagnostic.start,
                                diagnostic.end,
                                diagnostic.symbol,
                                diagnostic.message.clone(),
                            )
                            .with_code(crate::SourceDiagnosticCode::Parse),
                        );
                        return Err(CompileError::Frontend(diagnostic.message));
                    }
                };
            self.files[file_id].functions.clear();
            for indexed_function in indexed {
                let storage_index = self.functions.len() as FunctionStorageIndex;
                let source_path = crate::identity::CanonicalSourcePath::project_relative(
                    &self.files[file_id].path,
                )
                .map_err(CompileError::Invariant)?;
                let symbol_id = SymbolId::function(
                    &source_path,
                    &indexed_function.name,
                    &overload_discriminator(&indexed_function.param_type_names),
                );
                let function_id = symbol_id.fn_id();
                if let Some(existing_index) = self.function_index_by_id.get(&function_id).copied() {
                    let existing = &self.functions[existing_index];
                    if existing.symbol_id != symbol_id {
                        return Err(CompileError::Invariant(format!(
                            "FnId collision {function_id:08x}: '{}' and '{}'",
                            existing.symbol_id, symbol_id
                        )));
                    }
                    return Err(CompileError::Frontend(format!(
                        "duplicate declaration identity '{symbol_id}'"
                    )));
                }
                self.function_index_by_id
                    .insert(function_id, storage_index as usize);
                self.files[file_id].functions.push(function_id);
                let previous = previous_hashes.get(&symbol_id).copied();
                let signature_changed = previous
                    .is_none_or(|old| old.signature_hash != indexed_function.signature_hash);
                let body_changed =
                    previous.is_none_or(|old| old.body_hash != indexed_function.body_hash);
                if signature_changed {
                    signature_changed_ids.push(function_id);
                }
                if body_changed
                    && (indexed_function.requires_contract.is_some()
                        || previous.is_some_and(|old| old.requires_contract))
                {
                    required_template_changed_ids.push(function_id);
                }

                dependencies_by_function.push(indexed_function.dependencies);
                self.functions.push(FunctionMeta {
                    id: function_id,
                    symbol_id,
                    storage_index,
                    name: indexed_function.name,
                    module_alias: self
                        .module_graph
                        .module(&self.files[file_id].path)
                        .map_or_else(String::new, |module| module.alias.clone()),
                    name_hash: indexed_function.name_hash,
                    file_id: file_id as u32,
                    source_range: indexed_function.source_range,
                    signature_range: indexed_function.signature_range,
                    signature_hash: indexed_function.signature_hash,
                    body_hash: indexed_function.body_hash,
                    param_names: indexed_function.param_names,
                    params: indexed_function.params,
                    return_type: indexed_function.return_type,
                    inline: indexed_function.inline,
                    host_export: indexed_function.host_export,
                    effect_contract: indexed_function.effect_contract,
                    requires_contract: indexed_function.requires_contract,
                    dependencies: Vec::new(),
                    dependents: Vec::new(),
                    call_sites: Vec::new(),
                    dirty: signature_changed
                        || body_changed
                        || reverse_invalidated.contains(&self.files[file_id].path),
                });
            }
        }
        if self.project_settings_api_enabled {
            let generated_path = crate::frontend::module_graph::GENERATED_PROJECT_SETTINGS_PATH;
            if let Some(function) = self.functions.iter().find(|function| {
                let path = &self.files[function.file_id as usize].path;
                path != generated_path
                    && (function.name == "project_target"
                        || function.name.starts_with("project_setting_"))
            }) {
                let path = self.files[function.file_id as usize].path.clone();
                let message = format!(
                    "function '{}' uses a name reserved by the manifest v2 project settings API",
                    function.name
                );
                self.last_source_diagnostic = Some(crate::SourceDiagnostic::new(
                    path,
                    function.signature_range.start as usize,
                    function.signature_range.end as usize,
                    function.name.clone(),
                    message.clone(),
                ));
                return Err(CompileError::Frontend(message));
            }
        }
        let mut host_names = BTreeSet::new();
        for function in &self.functions {
            if let Some(export) = &function.host_export {
                if !host_names.insert(&export.name) {
                    return Err(CompileError::Frontend(format!(
                        "duplicate host export '{}'",
                        export.name
                    )));
                }
            }
        }
        self.module_resolution =
            ModuleResolutionIndex::build(&self.module_graph, &self.files, &self.functions);

        let mut unique_edges = BTreeSet::new();
        for (caller_index, dependencies) in dependencies_by_function.into_iter().enumerate() {
            let caller = self.functions[caller_index].id;
            let caller_path = &self.files[self.functions[caller_index].file_id as usize].path;
            for dependency in dependencies {
                // Any call with effective arguments can be resolved from its
                // receiver and argument types. Index every visible candidate
                // so semantic selection can later prune this conservative set.
                // This also covers `alias.method(...)`, whose first identifier
                // can be either a namespace alias or a value receiver.
                if dependency.has_arguments {
                    let module_aliases = visible_module_aliases(
                        &dependency.name,
                        caller_path,
                        &self.module_graph,
                        &self.files,
                        &self.functions,
                        &self.module_resolution,
                        None,
                    );
                    for module_alias in module_aliases {
                        let callees = self
                            .module_resolution
                            .function_indices(&dependency.name)
                            .iter()
                            .map(|index| &self.functions[*index])
                            .filter(|function| function.module_alias == module_alias)
                            .map(|function| function.id)
                            .collect::<Vec<_>>();
                        for callee in callees {
                            let base = self.functions[caller_index].source_range.start;
                            self.functions[caller_index]
                                .call_sites
                                .push(FunctionCallSite {
                                    callee,
                                    source_range: base + dependency.name_span.start
                                        ..base + dependency.name_span.end,
                                });
                            if caller != callee {
                                unique_edges.insert((caller, callee));
                            }
                        }
                    }
                    continue;
                }
                let resolution = match resolve_module_call(
                    &dependency.name,
                    caller_path,
                    &self.module_graph,
                    &self.files,
                    &self.functions,
                    &self.module_resolution,
                ) {
                    Ok(resolution) => resolution,
                    Err(error) => {
                        let caller = self.functions[caller_index].clone();
                        let file = &self.files[caller.file_id as usize];
                        let message =
                            module_call_resolution_message(error, &dependency.name, caller_path);
                        let span = original_call_span(
                            &file.original_content,
                            &file.content,
                            &caller,
                            &dependency,
                        )
                        .unwrap_or_else(|| {
                            // Keep the fallback in the canonical source too.
                            // A generated declaration has no exact one-to-one
                            // byte range, but leaking its relative offset into
                            // the original file is worse than selecting the
                            // containing original body.
                            original_function_body_range(
                                &file.original_content,
                                &file.content,
                                &caller,
                            )
                            .unwrap_or(0..0)
                        });
                        self.last_source_diagnostic = Some(crate::SourceDiagnostic::new(
                            caller_path.clone(),
                            span.start,
                            span.end,
                            dependency.name.clone(),
                            message.clone(),
                        ));
                        return Err(CompileError::Frontend(message));
                    }
                };
                let Some(module_alias) = resolution.module_alias else {
                    continue;
                };
                let callees = self
                    .module_resolution
                    .function_indices(&dependency.name)
                    .iter()
                    .map(|index| &self.functions[*index])
                    .filter(|function| function.module_alias == module_alias)
                    .map(|function| function.id)
                    .collect::<Vec<_>>();
                for callee in callees {
                    let base = self.functions[caller_index].source_range.start;
                    self.functions[caller_index]
                        .call_sites
                        .push(FunctionCallSite {
                            callee,
                            source_range: base + dependency.name_span.start
                                ..base + dependency.name_span.end,
                        });
                    if caller != callee {
                        unique_edges.insert((caller, callee));
                    }
                }
            }
        }
        for function in &mut self.functions {
            function
                .call_sites
                .sort_by_key(|site| (site.source_range.start, site.source_range.end, site.callee));
            function.call_sites.dedup();
        }
        for (caller, callee) in unique_edges {
            let caller_index = self.function_index(caller)?;
            let callee_index = self.function_index(callee)?;
            self.functions[caller_index].dependencies.push(callee);
            self.functions[callee_index].dependents.push(caller);
        }

        self.parsed_statements = vec![Vec::new(); self.functions.len()];
        self.parsed_debug_statements = vec![Vec::new(); self.functions.len()];
        let all_functions = self
            .functions
            .iter()
            .map(|function| function.id)
            .collect::<Vec<_>>();
        self.propagate_dirty_from_signature_changes(&signature_changed_ids);
        self.propagate_dirty_from_signature_changes(&required_template_changed_ids);
        self.prepare_statement_artifacts(&all_functions)?;
        let dirty_functions = self
            .functions
            .iter()
            .filter(|function| function.dirty)
            .count();
        self.indexed_file_hashes = self
            .files
            .iter()
            .map(|file| (file.path.clone(), file.hash))
            .collect();
        Ok(IndexPassResult {
            parsed_functions: self.functions.len(),
            dirty_functions,
            signature_changed_functions: signature_changed_ids.len(),
        })
    }

    /// The struct literal catalog and its fingerprint, built only when a body
    /// about to be parsed contains a struct literal.
    fn struct_literal_catalog_for(
        &mut self,
        function_ids: &[FunctionId],
    ) -> CompileResult<Option<(crate::backend::compile_analysis::StructLiteralCatalog, u64)>> {
        let mut needed = false;
        for function_id in function_ids {
            if self.parsed_statement_ids.contains(function_id) {
                continue;
            }
            let function = &self.functions[self.function_index(*function_id)?];
            let file = &self.files[function.file_id as usize];
            if function_body_text(file, function)
                .is_some_and(|body| find_struct_literal(body).is_some())
            {
                needed = true;
                break;
            }
        }
        if !needed {
            return Ok(None);
        }
        let catalog = crate::backend::compile_analysis::struct_literal_catalog(
            &self.files,
            &self.module_graph,
            &mut self.types,
            &self.constant_declaration_index,
        )
        .map_err(CompileError::Frontend)?;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&format!("{catalog:?}"), &mut hasher);
        let fingerprint = std::hash::Hasher::finish(&hasher).max(1);
        Ok(Some((catalog, fingerprint)))
    }

    fn prepare_statement_artifacts(&mut self, function_ids: &[FunctionId]) -> CompileResult<()> {
        if function_ids
            .iter()
            .all(|function_id| self.parsed_statement_ids.contains(function_id))
        {
            return Ok(());
        }
        let mut next_statement_cache = HashMap::with_capacity(function_ids.len());
        let mut changed_function_ids = BTreeSet::new();
        let struct_literals = self.struct_literal_catalog_for(function_ids)?;
        let empty_struct_literals = crate::backend::compile_analysis::StructLiteralCatalog::new();
        for function_id in function_ids {
            if self.parsed_statement_ids.contains(function_id) {
                continue;
            }
            let function_index = self.function_index(*function_id)?;
            let function = &self.functions[function_index];
            let file = &self.files[function.file_id as usize];
            let module_context_hash =
                self.module_resolution
                    .context_hash(&file.path)
                    .ok_or_else(|| {
                        CompileError::Invariant(format!(
                            "missing module resolution context for '{}'",
                            file.path
                        ))
                    })?;
            let uses_struct_literals = function_body_text(file, function)
                .is_some_and(|body| find_struct_literal(body).is_some());
            let key = StatementCacheKey {
                path: file.path.clone(),
                module_context_hash,
                name_hash: function.name_hash,
                signature_hash: function.signature_hash,
                body_hash: function.body_hash,
                struct_literal_fingerprint: match (&struct_literals, uses_struct_literals) {
                    (Some((_, fingerprint)), true) => *fingerprint,
                    _ => 0,
                },
            };
            let artifacts = if let Some(cached) = self.statement_cache.get(&key) {
                cached.clone()
            } else {
                changed_function_ids.insert(*function_id);
                #[cfg(test)]
                {
                    self.statement_parse_count += 1;
                }
                let body = file
                    .content
                    .get(function.source_range.start as usize..function.source_range.end as usize)
                    .ok_or_else(|| {
                        CompileError::Invariant(format!(
                            "function '{}' body range is invalid",
                            function.name
                        ))
                    })?;
                let literals = struct_literals
                    .as_ref()
                    .map_or(&empty_struct_literals, |(catalog, _)| catalog);
                let artifacts =
                    match parse_simple_statements_with_debug(body, &mut self.types, literals) {
                        Ok(artifacts) => artifacts,
                        Err(message) => {
                            let message = self.types.with_declared_type_names(&message);
                            let function = function.clone();
                            self.record_function_diagnostic(&function, &message);
                            if let Some(diagnostic) = self.last_source_diagnostic.as_mut() {
                                diagnostic.code = crate::SourceDiagnosticCode::Parse;
                            }
                            return Err(CompileError::Backend(message));
                        }
                    };
                artifacts
            };
            let struct_literal_fingerprint = key.struct_literal_fingerprint;
            next_statement_cache.insert(key, artifacts.clone());
            self.parsed_statements[function.storage_index as usize] = artifacts.statements;
            self.parsed_debug_statements[function.storage_index as usize] =
                artifacts.debug_statements;
            self.parsed_statement_ids.insert(*function_id);
            if uses_struct_literals {
                // A literal's stores come from struct declarations as well as the
                // body, so its compiled identity includes the struct fingerprint;
                // patch planning re-emits it when a struct edit changes them.
                let function = &mut self.functions[function_index];
                self.struct_literal_source_body_hashes
                    .insert(function.symbol_id.clone(), function.body_hash);
                function.body_hash ^= struct_literal_fingerprint.rotate_left(29);
            }
        }
        self.statement_cache = next_statement_cache;
        let call_targets =
            visible_call_targets_by_function(&self.files, &self.functions, &self.module_graph);
        let semantic_validation_error = validate_program_semantics_with_index(
            &self.files,
            &self.functions,
            &mut self.parsed_statements,
            &mut self.types,
            &self.module_graph,
            &self.constant_declaration_index,
            &call_targets,
        )
        .err();
        if semantic_validation_error.is_none() {
            for function in &mut self.functions {
                let statements = self
                    .parsed_statements
                    .get(function.storage_index as usize)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                prune_call_sites_to_resolved_hir(function, statements);
            }
        }
        let analysis_statements = self.parsed_statements.clone();
        let (summaries, context_fingerprint) = build_function_data_flow_summaries(
            &self.files,
            &self.functions,
            &analysis_statements,
            &self.parsed_statement_ids,
            &changed_function_ids,
            &self.types,
            &self.module_graph,
            &self.constant_declaration_index,
            &self.data_flow_summaries,
            self.data_flow_context_fingerprint,
        )
        .map_err(CompileError::Backend)?;
        if let Some(summaries) = summaries {
            self.data_flow_summaries = summaries.into();
        }
        self.data_flow_context_fingerprint = context_fingerprint;
        self.refresh_resolved_dependency_graph()?;
        if let Some((function, message)) = self.first_recursive_inline_function() {
            self.record_function_diagnostic(&function, &message);
            return Err(CompileError::Frontend(message));
        }
        if let Err(violation) =
            validate_effect_contracts(&self.files, &self.functions, &self.data_flow_summaries)
        {
            let path = violation.file.clone();
            let diagnostic = self
                .files
                .iter()
                .find(|file| file.path == path)
                .and_then(|file| {
                    original_function_signature_for_span(
                        &file.original_content,
                        &file.content,
                        &violation.function,
                        violation.source_start as usize..violation.source_end as usize,
                    )
                    .map(|range| {
                        crate::SourceDiagnostic::new(
                            path.clone(),
                            range.start,
                            range.end,
                            violation.function.clone(),
                            violation.message.clone(),
                        )
                    })
                })
                .unwrap_or_else(|| {
                    // A contract violation is always associated with a source
                    // file. Keep a conservative range in that original file
                    // even if a future generated declaration cannot be matched
                    // to its template.
                    let file = self
                        .files
                        .iter()
                        .find(|file| file.path == path)
                        .or_else(|| self.files.first());
                    let range = file
                        .and_then(|file| {
                            function_signature_ranges(&file.original_content, &violation.function)
                                .into_iter()
                                .next()
                        })
                        .unwrap_or(0..0);
                    crate::SourceDiagnostic::new(
                        path,
                        range.start,
                        range.end,
                        violation.function.clone(),
                        violation.message.clone(),
                    )
                });
            self.last_source_diagnostic = Some(diagnostic);
            return Err(CompileError::Frontend(violation.message));
        }
        if let Some((storage_index, message)) = semantic_validation_error {
            if let Some(function) = self.functions.get(storage_index as usize).cloned() {
                self.record_function_diagnostic(&function, &message);
            }
            return Err(CompileError::Frontend(message));
        }
        Ok(())
    }

    /// `@inline` promises that every call site receives the body. A function
    /// that can reach itself through calls has no finite expansion, so the
    /// promise is rejected rather than quietly kept as a call.
    fn first_recursive_inline_function(&self) -> Option<(FunctionMeta, String)> {
        for function in self.functions.iter().filter(|function| function.inline) {
            if function
                .call_sites
                .iter()
                .any(|site| site.callee == function.id)
            {
                return Some((
                    function.clone(),
                    format!(
                        "@inline function '{}' calls itself, so its body cannot be expanded at a call site; remove @inline or the recursion",
                        function.name
                    ),
                ));
            }
            // Depth-first search for a call path back to the function.
            let mut seen = BTreeSet::new();
            let mut stack: Vec<(FunctionId, Vec<FunctionId>)> = function
                .dependencies
                .iter()
                .map(|callee| (*callee, vec![*callee]))
                .collect();
            while let Some((current, path)) = stack.pop() {
                if current == function.id {
                    let names = path[..path.len() - 1]
                        .iter()
                        .filter_map(|id| self.function_index(*id).ok())
                        .map(|index| format!("'{}'", self.functions[index].name))
                        .collect::<Vec<_>>()
                        .join(" -> ");
                    return Some((
                        function.clone(),
                        format!(
                            "@inline function '{}' calls itself through {names}, so its body cannot be expanded at a call site; remove @inline or the recursion",
                            function.name
                        ),
                    ));
                }
                if !seen.insert(current) {
                    continue;
                }
                let Ok(index) = self.function_index(current) else {
                    continue;
                };
                for callee in &self.functions[index].dependencies {
                    let mut next = path.clone();
                    next.push(*callee);
                    stack.push((*callee, next));
                }
            }
        }
        None
    }

    fn refresh_resolved_dependency_graph(&mut self) -> CompileResult<()> {
        let mut resolved_calls = BTreeSet::new();
        for function in &self.functions {
            let mut lexical_targets_by_span = BTreeMap::<(u32, u32), BTreeSet<FunctionId>>::new();
            for site in &function.call_sites {
                lexical_targets_by_span
                    .entry((site.source_range.start, site.source_range.end))
                    .or_default()
                    .insert(site.callee);
            }
            for targets in lexical_targets_by_span.values() {
                if let Some(callee) = targets
                    .iter()
                    .copied()
                    .next()
                    .filter(|_| targets.len() == 1)
                {
                    resolved_calls.insert((function.id, callee));
                }
            }
        }
        for summary in self.data_flow_summaries.iter() {
            let caller = self
                .functions
                .get(summary.internal_function_id as usize)
                .ok_or_else(|| {
                    CompileError::Invariant(
                        "data-flow summary references missing caller".to_string(),
                    )
                })?
                .id;
            for callee_index in summary.resolved_callee_storage_indices() {
                let callee = self
                    .functions
                    .get(callee_index as usize)
                    .ok_or_else(|| {
                        CompileError::Invariant(
                            "data-flow summary references missing callee".to_string(),
                        )
                    })?
                    .id;
                resolved_calls.insert((caller, callee));
            }
        }

        for function in &mut self.functions {
            function.dependencies.clear();
            function.dependents.clear();
        }
        for function in &mut self.functions {
            let caller = function.id;
            function
                .call_sites
                .retain(|site| resolved_calls.contains(&(caller, site.callee)));
        }
        for (caller, callee) in resolved_calls
            .into_iter()
            .filter(|(caller, callee)| caller != callee)
        {
            let caller_index = self.function_index(caller)?;
            let callee_index = self.function_index(callee)?;
            self.functions[caller_index].dependencies.push(callee);
            self.functions[callee_index].dependents.push(caller);
        }
        Ok(())
    }

    pub fn emit_pass_with<F>(&mut self, emit_function: &mut F) -> CompileResult<EmitPassResult>
    where
        F: FnMut(&FunctionMeta, &FunctionHIR, &TypeTable) -> Result<(), String>,
    {
        let dirty_ids: Vec<FunctionId> = self
            .functions
            .iter()
            .filter(|function| function.dirty)
            .map(|function| function.id)
            .collect();
        self.emit_pass_for_ids_with(&dirty_ids, emit_function)
    }

    pub fn emit_pass_for_ids_with<F>(
        &mut self,
        function_ids: &[FunctionId],
        emit_function: &mut F,
    ) -> CompileResult<EmitPassResult>
    where
        F: FnMut(&FunctionMeta, &FunctionHIR, &TypeTable) -> Result<(), String>,
    {
        self.prepare_statement_artifacts(function_ids)?;
        let mut emitted_functions = 0usize;
        let mut emitted_ids: Vec<FunctionId> = Vec::with_capacity(function_ids.len());
        for function_id in function_ids {
            let snapshot = self
                .function_index_by_id
                .get(function_id)
                .and_then(|index| self.functions.get(*index))
                .ok_or_else(|| {
                    CompileError::Invariant(format!("invalid function id {}", function_id))
                })?
                .clone();
            if snapshot.requires_contract.is_some() {
                // Required helpers exist only as compile-time expansion
                // templates. Never materialize a callable artifact for them.
                emitted_ids.push(*function_id);
                continue;
            }
            let hir = match self.lower_function_to_hir(&snapshot) {
                Ok(hir) => hir,
                Err(error) => {
                    self.record_function_diagnostic(&snapshot, compile_error_message(&error));
                    return Err(error);
                }
            };
            if let Err(message) = emit_function(&snapshot, &hir, &self.types) {
                self.record_function_diagnostic(&snapshot, &message);
                return Err(CompileError::Backend(message));
            }
            emitted_ids.push(*function_id);
            emitted_functions += 1;
        }
        for function_id in emitted_ids {
            let index = self.function_index(function_id)?;
            self.functions[index].dirty = false;
        }
        Ok(EmitPassResult { emitted_functions })
    }

    pub fn files(&self) -> &[SourceFile] {
        &self.files
    }

    pub fn functions(&self) -> &[FunctionMeta] {
        &self.functions
    }

    pub fn function_data_flow_summaries(&self) -> &[FunctionDataFlowSummary] {
        &self.data_flow_summaries
    }

    pub fn local_types(&mut self) -> CompileResult<Vec<CompilerLocalType>> {
        self.check()?;
        self.indexed_local_types()
    }

    pub fn indexed_local_types(&self) -> CompileResult<Vec<CompilerLocalType>> {
        if self.parsed_statement_ids.len() != self.functions.len() {
            return Err(CompileError::Invariant(
                "local types require a completed all-functions compiler check".to_string(),
            ));
        }
        compiler_local_types(
            &self.files,
            &self.functions,
            &self.parsed_statements,
            &self.types,
        )
        .map_err(CompileError::Backend)
    }

    pub(crate) fn data_flow_summaries_shared(&self) -> Arc<[FunctionDataFlowSummary]> {
        Arc::clone(&self.data_flow_summaries)
    }

    pub fn set_analysis_required_roots(&mut self, roots: &[String]) {
        self.analysis_required_roots.clear();
        self.analysis_required_roots.extend_from_slice(roots);
    }

    pub(crate) fn set_project_settings_api_enabled(&mut self, enabled: bool) {
        self.project_settings_api_enabled = enabled;
    }

    pub fn types(&self) -> &TypeTable {
        &self.types
    }

    pub fn types_mut(&mut self) -> &mut TypeTable {
        &mut self.types
    }

    pub fn last_source_diagnostic(&self) -> Option<&crate::SourceDiagnostic> {
        self.last_source_diagnostic.as_ref()
    }

    pub(crate) fn set_external_source_diagnostic(&mut self, diagnostic: crate::SourceDiagnostic) {
        self.last_source_diagnostic = Some(diagnostic);
    }

    fn record_function_diagnostic(&mut self, function: &FunctionMeta, message: &str) {
        let Some(file) = self.files.get(function.file_id as usize) else {
            return;
        };
        let range = original_function_body_range(&file.original_content, &file.content, function)
            .unwrap_or_else(|| {
                function_body_ranges(&file.original_content, &function.name)
                    .into_iter()
                    .next()
                    .unwrap_or(0..0)
            });
        self.last_source_diagnostic = Some(crate::SourceDiagnostic::new(
            file.path.clone(),
            range.start,
            range.end,
            function.name.clone(),
            message,
        ));
    }

    fn capture_previous_hashes(&self) -> HashMap<SymbolId, PreviousFunctionHashes> {
        let mut out = HashMap::new();
        for function in &self.functions {
            out.insert(
                function.symbol_id.clone(),
                PreviousFunctionHashes {
                    signature_hash: function.signature_hash,
                    body_hash: self
                        .struct_literal_source_body_hashes
                        .get(&function.symbol_id)
                        .copied()
                        .unwrap_or(function.body_hash),
                    requires_contract: function.requires_contract.is_some(),
                },
            );
        }
        out
    }

    fn propagate_dirty_from_signature_changes(&mut self, roots: &[FunctionId]) {
        let mut queue = VecDeque::new();
        for root in roots {
            queue.push_back(*root);
        }
        while let Some(function_id) = queue.pop_front() {
            let Some(index) = self.function_index_by_id.get(&function_id).copied() else {
                continue;
            };
            let dependents = self.functions[index].dependents.clone();
            for dependent_id in dependents {
                let Some(dependent_index) = self.function_index_by_id.get(&dependent_id).copied()
                else {
                    continue;
                };
                if !self.functions[dependent_index].dirty {
                    self.functions[dependent_index].dirty = true;
                    queue.push_back(dependent_id);
                }
            }
        }
    }

    fn lower_function_to_hir(&mut self, function: &FunctionMeta) -> CompileResult<FunctionHIR> {
        let mut statements = self
            .parsed_statements
            .get(function.storage_index as usize)
            .cloned()
            .ok_or_else(|| {
                CompileError::Invariant(format!(
                    "function '{}' has no parsed statement artifact",
                    function.name
                ))
            })?;
        let mut inline_candidates = Vec::new();
        for candidate in self
            .functions
            .iter()
            .filter(|candidate| candidate.inline || candidate.requires_contract.is_some())
        {
            let Some(candidate_statements) =
                self.parsed_statements.get(candidate.storage_index as usize)
            else {
                continue;
            };
            let expression = match candidate_statements.as_slice() {
                [SimpleStmt::Return(expression)] => expression,
                [SimpleStmt::Expr(expression)] if candidate.requires_contract.is_some() => {
                    expression
                }
                _ if candidate.requires_contract.is_some() => {
                    return Err(CompileError::Frontend(format!(
                        "@requires function '{}' must contain exactly one action expression or return so it can be expanded at compile time",
                        candidate.name
                    )));
                }
                _ => continue,
            };
            // Substituting the expression drops the call's conversions: an
            // argument takes its own type instead of the parameter's, and the
            // result takes the expression's type instead of the return type.
            // The narrow unsigned lanes convert to and from i32 at a call, so a
            // body such as `return value;` with a `u8` parameter and an `i32`
            // result is not the same expression once it is pasted into the
            // caller. Those functions are expanded by the native emitter, which
            // binds typed parameters, and stay calls here.
            let converts_at_the_call = candidate
                .params
                .iter()
                .chain(std::iter::once(&candidate.return_type))
                .any(|type_id| {
                    matches!(
                        *type_id,
                        TYPE_ID_U8 | TYPE_ID_U16 | TYPE_ID_U32 | TYPE_ID_I64
                    )
                });
            if converts_at_the_call && candidate.requires_contract.is_none() {
                continue;
            }
            let expression = expression.clone();
            let qualified_name = format!("{}.{}", candidate.module_alias, candidate.name);
            let has_same_arity_overload = self.functions.iter().any(|other| {
                other.id != candidate.id
                    && other.module_alias == candidate.module_alias
                    && other.name == candidate.name
                    && other.params.len() == candidate.params.len()
            });
            inline_candidates.push(InlineExpressionCandidate {
                id: candidate.id,
                qualified_name,
                param_names: candidate.param_names.clone(),
                expression,
                has_same_arity_overload,
                mandatory: candidate.requires_contract.is_some(),
            });
        }
        inline_expression_calls(&mut statements, &inline_candidates, function.id);
        if let Some(target) = first_unexpanded_mandatory_call(&statements, &inline_candidates) {
            return Err(CompileError::Frontend(format!(
                "call to @requires function '{target}' could not be expanded at compile time"
            )));
        }
        Ok(FunctionHIR {
            statements,
            debug_statements: self
                .parsed_debug_statements
                .get(function.storage_index as usize)
                .cloned()
                .ok_or_else(|| {
                    CompileError::Invariant(format!(
                        "function '{}' has no debug statement artifact",
                        function.name
                    ))
                })?,
        })
    }

    /// Size and call-site count of every reachable function, for the inline report.
    pub(crate) fn inline_report(
        &mut self,
        required_emit_roots: &[String],
    ) -> CompileResult<crate::performance::InlineReport> {
        let hirs = self.analysis_hirs(required_emit_roots)?;
        let mut call_sites: BTreeMap<FunctionId, usize> = BTreeMap::new();
        for function in &self.functions {
            if hirs.contains_key(&function.id) {
                for site in &function.call_sites {
                    *call_sites.entry(site.callee).or_default() += 1;
                }
            }
        }
        let callees: BTreeMap<FunctionId, Vec<FunctionId>> = self
            .functions
            .iter()
            .map(|function| {
                let mut callees = function.dependencies.clone();
                callees.extend(function.call_sites.iter().map(|site| site.callee));
                (function.id, callees)
            })
            .collect();
        let reaches_itself = |start: FunctionId| {
            let mut seen = BTreeSet::new();
            let mut pending = callees.get(&start).cloned().unwrap_or_default();
            while let Some(next) = pending.pop() {
                if next == start {
                    return true;
                }
                if seen.insert(next) {
                    pending.extend(callees.get(&next).into_iter().flatten().copied());
                }
            }
            false
        };
        let facts = self
            .functions
            .iter()
            .filter_map(|function| {
                let hir = hirs.get(&function.id)?;
                Some(crate::performance::InlineFunctionFacts {
                    function: function.name.clone(),
                    module: function.module_alias.clone(),
                    body_nodes: hir_weight(&hir.statements),
                    call_sites: call_sites.get(&function.id).copied().unwrap_or(0),
                    marked_inline: function.inline,
                    has_preflight_contract: function.requires_contract.is_some(),
                    recursive: reaches_itself(function.id),
                })
            })
            .collect();
        Ok(crate::performance::build_inline_report(
            INLINE_AUTO_BODY_WEIGHT,
            facts,
        ))
    }

    /// Bodies the native emitter may expand while emitting `function_ids`:
    /// every `@inline` function and every small function reachable from them
    /// through calls that can themselves be expanded.
    ///
    /// `excluded_names` keep their calls, so a function measured by name still
    /// has a frame to measure.
    pub(crate) fn inline_bodies_for(
        &mut self,
        function_ids: &[FunctionId],
        summaries: &[FunctionDataFlowSummary],
        excluded_names: &BTreeSet<String>,
    ) -> CompileResult<InlineBodies> {
        let mut bodies = InlineBodies::new();
        let mut seen: BTreeSet<FunctionId> = BTreeSet::new();
        let mut pending: Vec<FunctionId> = Vec::new();
        for function_id in function_ids {
            let index = self.function_index(*function_id)?;
            pending.extend(self.functions[index].dependencies.iter().copied());
        }
        while !pending.is_empty() {
            let batch: Vec<FunctionId> = std::mem::take(&mut pending)
                .into_iter()
                .filter(|function_id| seen.insert(*function_id))
                .collect();
            self.prepare_statement_artifacts(&batch)?;
            for function_id in batch {
                let index = self.function_index(function_id)?;
                let function = self.functions[index].clone();
                if function.requires_contract.is_some() || excluded_names.contains(&function.name) {
                    continue;
                }
                let hir = self.lower_function_to_hir(&function)?;
                let weight = hir_weight(&hir.statements);
                if !function.inline && weight > INLINE_AUTO_BODY_WEIGHT {
                    continue;
                }
                pending.extend(function.dependencies.iter().copied());
                bodies.insert(
                    function_id,
                    InlineBody {
                        name: function.name,
                        param_names: function.param_names,
                        params: function.params,
                        return_type: function.return_type,
                        statements: hir.statements,
                        parameter_storage_kinds: summaries
                            .iter()
                            .find(|summary| summary.internal_function_id == function.storage_index)
                            .map(|summary| summary.parameter_storage_kinds.clone())
                            .unwrap_or_default(),
                        requested: function.inline,
                        weight,
                    },
                );
            }
        }
        Ok(bodies)
    }

    /// Returns the accepted shared HIR keyed by stable function identity for
    /// target-independent whole-program analyses.
    pub(crate) fn analysis_hirs(
        &mut self,
        required_emit_roots: &[String],
    ) -> CompileResult<BTreeMap<FunctionId, FunctionHIR>> {
        self.analysis_hirs_with_policy(
            required_emit_roots,
            crate::backend::ReachabilityPolicy::Development,
        )
    }

    pub(crate) fn analysis_hirs_with_policy(
        &mut self,
        required_emit_roots: &[String],
        policy: crate::backend::ReachabilityPolicy,
    ) -> CompileResult<BTreeMap<FunctionId, FunctionHIR>> {
        let functions = self.functions.clone();
        let reachable = crate::backend::reachability::compute_reachable_function_ids_with_policy(
            &functions,
            required_emit_roots,
            policy,
        );
        functions
            .iter()
            .filter(|function| reachable.contains(&function.id))
            .map(|function| {
                self.lower_function_to_hir(function)
                    .map(|hir| (function.id, hir))
            })
            .collect()
    }

    /// Returns canonical source HIR for whole-program analyses that need
    /// original call locations. Unlike `analysis_hirs_with_policy`, this does
    /// not expand inline expressions, so body-relative spans stay owned by
    /// the function whose source contains the call.
    pub(crate) fn source_hirs_with_policy(
        &self,
        required_emit_roots: &[String],
        policy: crate::backend::ReachabilityPolicy,
    ) -> CompileResult<BTreeMap<FunctionId, FunctionHIR>> {
        let reachable = crate::backend::reachability::compute_reachable_function_ids_with_policy(
            &self.functions,
            required_emit_roots,
            policy,
        );
        self.functions
            .iter()
            .filter(|function| reachable.contains(&function.id))
            .map(|function| {
                if !self.parsed_statement_ids.contains(&function.id) {
                    return Err(CompileError::Invariant(format!(
                        "function '{}' has no canonical source HIR",
                        function.name
                    )));
                }
                let statements = self
                    .parsed_statements
                    .get(function.storage_index as usize)
                    .cloned()
                    .ok_or_else(|| {
                        CompileError::Invariant(format!(
                            "function '{}' has no parsed statement artifact",
                            function.name
                        ))
                    })?;
                let debug_statements = self
                    .parsed_debug_statements
                    .get(function.storage_index as usize)
                    .cloned()
                    .ok_or_else(|| {
                        CompileError::Invariant(format!(
                            "function '{}' has no debug statement artifact",
                            function.name
                        ))
                    })?;
                Ok((
                    function.id,
                    FunctionHIR {
                        statements,
                        debug_statements,
                    },
                ))
            })
            .collect()
    }

    fn function_index(&self, id: FunctionId) -> CompileResult<usize> {
        self.function_index_by_id
            .get(&id)
            .copied()
            .ok_or_else(|| CompileError::Invariant(format!("unknown stable function id {id:08x}")))
    }
}

fn function_body_ranges(source: &str, name: &str) -> Vec<Range<usize>> {
    crate::frontend::parser::parse_top_level_functions(source)
        .map(|functions| {
            functions
                .into_iter()
                .filter(|function| function.name == name)
                .map(|function| function.body_range)
                .collect()
        })
        .unwrap_or_default()
}

fn function_signature_ranges(source: &str, name: &str) -> Vec<Range<usize>> {
    crate::frontend::parser::parse_top_level_functions(source)
        .map(|functions| {
            functions
                .into_iter()
                .filter(|function| function.name == name)
                .map(|function| function.signature_range)
                .collect()
        })
        .unwrap_or_default()
}

fn original_source_files(files: &[SourceFile]) -> Vec<SourceFile> {
    files
        .iter()
        .map(|file| SourceFile {
            path: file.path.clone(),
            content: file.original_content.clone(),
            original_content: file.original_content.clone(),
            hash: hash_text(&file.original_content),
            functions: file.functions.clone(),
            asset_folders: file.asset_folders.clone(),
        })
        .collect()
}

fn original_function_body_range(
    original_source: &str,
    expanded_source: &str,
    function: &FunctionMeta,
) -> Option<Range<usize>> {
    original_function_for_meta(original_source, expanded_source, function)
        .or_else(|| original_generic_template_for_meta(original_source, expanded_source, function))
        .map(|function| function.body_range)
}

fn is_generic_function_template(
    source: &str,
    function: &crate::frontend::parser::ParsedFunctionSignature,
) -> bool {
    let Some(first_parameter) = function.params.first() else {
        return false;
    };
    if !first_parameter.type_name.contains('<') {
        return false;
    }
    let Ok(tokens) = crate::frontend::lexer::lex(&first_parameter.type_name) else {
        return false;
    };
    let layout = crate::frontend::parser::parse_top_level_type_layout(source).ok();
    let generic_names = layout
        .as_ref()
        .into_iter()
        .flat_map(|layout| layout.structs.iter())
        .flat_map(|structure| structure.generic_parameters.iter())
        .map(|parameter| parameter.name.as_str())
        .collect::<BTreeSet<_>>();
    let known_type_names = layout
        .as_ref()
        .into_iter()
        .flat_map(|layout| {
            layout
                .structs
                .iter()
                .map(|structure| structure.name.as_str())
        })
        .chain(layout.as_ref().into_iter().flat_map(|layout| {
            layout
                .enums
                .iter()
                .map(|enumeration| enumeration.name.as_str())
        }))
        .chain(
            [
                "void", "i32", "f32", "bool", "f64", "u8", "u16", "u32", "ascii", "utf8", "string",
            ]
            .into_iter(),
        )
        .collect::<BTreeSet<_>>();
    tokens.iter().any(|token| {
        if token.kind != crate::frontend::lexer::TokenKind::Identifier {
            return false;
        }
        let Some(name) = first_parameter.type_name.get(token.start..token.end) else {
            return false;
        };
        generic_names.contains(name)
            || (!known_type_names.contains(name)
                && name.len() == 1
                && name.as_bytes().first().is_some_and(u8::is_ascii_uppercase))
    })
}

fn original_function_for_meta(
    original_source: &str,
    expanded_source: &str,
    function: &FunctionMeta,
) -> Option<crate::frontend::parser::ParsedFunctionSignature> {
    let functions = crate::frontend::parser::parse_top_level_functions(original_source).ok()?;
    let candidates = functions
        .iter()
        .filter(|candidate| candidate.name == function.name)
        .collect::<Vec<_>>();
    if candidates.is_empty() || function.name.starts_with("__stasis_function_") {
        return None;
    }

    // Stable function identity already contains the overload discriminator.
    // This disambiguates same-name functions even when annotations or generic
    // declarations changed the generated source offsets.
    let discriminator = function.symbol_id.canonical().rsplit('|').next();
    if let Some(candidate) = candidates
        .iter()
        .copied()
        .filter(|candidate| candidate.generic_parameters.is_empty())
        .find(|candidate| {
            discriminator
                == Some(
                    overload_discriminator(
                        &candidate
                            .params
                            .iter()
                            .map(|parameter| parameter.type_name.clone())
                            .collect::<Vec<_>>(),
                    )
                    .as_str(),
                )
        })
    {
        return Some(candidate.clone());
    }

    let ordinary = candidates
        .iter()
        .copied()
        .filter(|candidate| candidate.generic_parameters.is_empty())
        .collect::<Vec<_>>();
    if ordinary.len() == 1 {
        return Some(ordinary[0].clone());
    }
    let ordinal = expanded_function_ordinal(
        expanded_source,
        &function.name,
        function.source_range.clone(),
    )?;
    ordinary.get(ordinal).cloned().cloned()
}

fn original_generic_template_for_meta(
    original_source: &str,
    expanded_source: &str,
    function: &FunctionMeta,
) -> Option<crate::frontend::parser::ParsedFunctionSignature> {
    if !function.name.starts_with("__stasis_function_") {
        return None;
    }
    let original = crate::frontend::parser::parse_top_level_functions(original_source).ok()?;
    let expanded = crate::frontend::parser::parse_top_level_functions(expanded_source).ok()?;
    let expanded_function = expanded.iter().find(|candidate| {
        candidate.name == function.name
            && candidate.body_range.start as u32 == function.source_range.start
            && candidate.body_range.end as u32 == function.source_range.end
    })?;
    let expanded_shape = source_token_shape(expanded_source, expanded_function.body_range.clone())?;
    let expanded_annotations = expanded_function
        .annotations
        .iter()
        .map(|annotation| annotation.name.as_str())
        .collect::<Vec<_>>();
    let candidates = original
        .into_iter()
        .filter(|candidate| is_generic_function_template(original_source, candidate))
        .filter(|candidate| candidate.params.len() == expanded_function.params.len())
        .filter(|candidate| {
            candidate
                .annotations
                .iter()
                .map(|annotation| annotation.name.as_str())
                .eq(expanded_annotations.iter().copied())
        })
        .collect::<Vec<_>>();
    let shape_matches = candidates
        .iter()
        .filter(|candidate| {
            source_token_shape(original_source, candidate.body_range.clone())
                .is_some_and(|shape| shape == expanded_shape)
        })
        .collect::<Vec<_>>();
    if shape_matches.len() == 1 {
        return Some(shape_matches[0].clone());
    }
    // Substitution and inferred-call rewriting can change more than individual
    // atom tokens. When the file contains only one compatible generic template,
    // it is still a deterministic and strictly better provenance target than a
    // generated-source offset or 0..0.
    (candidates.len() == 1)
        .then(|| candidates.into_iter().next())
        .flatten()
}

fn original_function_signature_for_span(
    original_source: &str,
    expanded_source: &str,
    name: &str,
    expanded_range: Range<usize>,
) -> Option<Range<usize>> {
    let original = crate::frontend::parser::parse_top_level_functions(original_source).ok()?;
    let expanded = crate::frontend::parser::parse_top_level_functions(expanded_source).ok()?;
    let expanded_function = expanded.iter().find(|candidate| {
        candidate.name == name
            && candidate.signature_range.start == expanded_range.start
            && candidate.signature_range.end == expanded_range.end
    })?;
    if name.starts_with("__stasis_function_") {
        let expanded_shape =
            source_token_shape(expanded_source, expanded_function.body_range.clone())?;
        let candidates = original
            .into_iter()
            .filter(|candidate| is_generic_function_template(original_source, candidate))
            .filter(|candidate| candidate.params.len() == expanded_function.params.len())
            .filter(|candidate| {
                source_token_shape(original_source, candidate.body_range.clone())
                    .is_some_and(|shape| shape == expanded_shape)
            })
            .collect::<Vec<_>>();
        return (candidates.len() == 1)
            .then(|| {
                candidates
                    .into_iter()
                    .next()
                    .map(|candidate| candidate.signature_range)
            })
            .flatten();
    }
    let ordinal = expanded
        .iter()
        .filter(|candidate| candidate.name == name)
        .position(|candidate| candidate.signature_range == expanded_function.signature_range)?;
    original
        .into_iter()
        .filter(|candidate| candidate.name == name && candidate.generic_parameters.is_empty())
        .nth(ordinal)
        .map(|candidate| candidate.signature_range)
}

fn expanded_function_ordinal(source: &str, name: &str, body_range: Range<u32>) -> Option<usize> {
    crate::frontend::parser::parse_top_level_functions(source)
        .ok()?
        .into_iter()
        .filter(|candidate| candidate.name == name)
        .position(|candidate| {
            candidate.body_range.start as u32 == body_range.start
                && candidate.body_range.end as u32 == body_range.end
        })
}

fn original_call_span(
    original_source: &str,
    expanded_source: &str,
    function: &FunctionMeta,
    dependency: &IndexedCallDependency,
) -> Option<Range<usize>> {
    let original_function = original_function_for_meta(original_source, expanded_source, function)
        .or_else(|| {
            original_generic_template_for_meta(original_source, expanded_source, function)
        })?;
    let expanded_body = function.source_range.start as usize..function.source_range.end as usize;
    let expanded_call_start = expanded_body
        .start
        .checked_add(dependency.name_span.start as usize)?;
    let expanded_calls = call_name_ranges(
        expanded_source,
        expanded_body,
        &dependency.name,
        dependency.qualifier.as_deref(),
    );
    let ordinal = expanded_calls
        .iter()
        .position(|range| range.start == expanded_call_start)?;
    let original_calls = call_name_ranges(
        original_source,
        original_function.body_range,
        &dependency.name,
        dependency.qualifier.as_deref(),
    );
    original_calls.get(ordinal).cloned()
}

fn call_name_ranges(
    source: &str,
    body_range: Range<usize>,
    name: &str,
    qualifier: Option<&str>,
) -> Vec<Range<usize>> {
    let Some(body) = source.get(body_range.clone()) else {
        return Vec::new();
    };
    let Ok(tokens) = crate::frontend::lexer::lex(body) else {
        return Vec::new();
    };
    tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            if token.kind != crate::frontend::lexer::TokenKind::Identifier
                || body.get(token.start..token.end) != Some(name)
                || !tokens
                    .get(index + 1)
                    .is_some_and(|next| next.kind == crate::frontend::lexer::TokenKind::LParen)
            {
                return None;
            }
            let dot = tokens.get(index.wrapping_sub(1)).filter(|previous| {
                previous.kind == crate::frontend::lexer::TokenKind::Other
                    && body.get(previous.start..previous.end) == Some(".")
            });
            let found_qualifier = dot
                .and_then(|_| tokens.get(index.wrapping_sub(2)))
                .and_then(|candidate| {
                    (candidate.kind == crate::frontend::lexer::TokenKind::Identifier)
                        .then(|| body.get(candidate.start..candidate.end))
                        .flatten()
                });
            if qualifier.is_some() != found_qualifier.is_some()
                || qualifier.is_some_and(|expected| Some(expected) != found_qualifier)
            {
                return None;
            }
            Some(body_range.start + token.start..body_range.start + token.end)
        })
        .collect()
}

fn source_token_shape(
    source: &str,
    range: Range<usize>,
) -> Option<Vec<(crate::frontend::lexer::TokenKind, String)>> {
    let text = source.get(range)?;
    let tokens = crate::frontend::lexer::lex(text).ok()?;
    Some(
        tokens
            .into_iter()
            .filter(|token| token.kind != crate::frontend::lexer::TokenKind::Eof)
            .map(|token| {
                // Generic substitutions can change an identifier into an
                // integer/string literal without changing the surrounding
                // syntax. Keep atoms in one shape class so the generated
                // body can still be matched to its original template.
                let kind = match token.kind {
                    crate::frontend::lexer::TokenKind::Identifier
                    | crate::frontend::lexer::TokenKind::Integer
                    | crate::frontend::lexer::TokenKind::StringLiteral
                    | crate::frontend::lexer::TokenKind::BacktickLiteral => {
                        crate::frontend::lexer::TokenKind::Identifier
                    }
                    kind => kind,
                };
                let text = if token.kind == crate::frontend::lexer::TokenKind::Other {
                    text.get(token.start..token.end)
                        .unwrap_or_default()
                        .to_string()
                } else {
                    String::new()
                };
                (kind, text)
            })
            .collect(),
    )
}

fn originalize_index_diagnostic(
    original_source: &str,
    expanded_source: &str,
    diagnostic: crate::frontend::parser::ParserDiagnostic,
) -> crate::frontend::parser::ParserDiagnostic {
    if let Err(original) =
        crate::frontend::parser::parse_top_level_functions_with_diagnostic(original_source)
    {
        // Expansion starts from this source and only succeeds after it has
        // parsed, so a parser diagnostic in the expanded view is always best
        // represented by the canonical parser result when the original view
        // itself cannot be parsed. In particular, never return expanded
        // offsets merely because the symbols differ.
        return original;
    }
    let Some(original_functions) =
        crate::frontend::parser::parse_top_level_functions(original_source).ok()
    else {
        return diagnostic;
    };
    let expanded_functions =
        crate::frontend::parser::parse_top_level_functions(expanded_source).ok();
    let original_candidates = original_functions
        .iter()
        .filter(|function| function.name == diagnostic.symbol)
        .filter(|function| function.generic_parameters.is_empty())
        .collect::<Vec<_>>();
    let expanded_function = expanded_functions.as_ref().and_then(|functions| {
        functions
            .iter()
            .filter(|function| function.name == diagnostic.symbol)
            .find(|function| {
                diagnostic.start >= function.signature_range.start
                    && diagnostic.start <= function.body_range.end
            })
            .or_else(|| {
                functions
                    .iter()
                    .filter(|function| function.name == diagnostic.symbol)
                    .find(|function| function.signature_range.start >= diagnostic.start)
            })
    });
    if diagnostic.symbol.starts_with("__stasis_function_") {
        if let Some(expanded_function) = expanded_function {
            let expanded_annotations = expanded_function
                .annotations
                .iter()
                .map(|annotation| annotation.name.as_str())
                .collect::<Vec<_>>();
            let compatible = original_functions
                .iter()
                .filter(|candidate| is_generic_function_template(original_source, candidate))
                .filter(|candidate| candidate.params.len() == expanded_function.params.len())
                .filter(|candidate| {
                    candidate
                        .annotations
                        .iter()
                        .map(|annotation| annotation.name.as_str())
                        .eq(expanded_annotations.iter().copied())
                })
                .collect::<Vec<_>>();
            let expanded_shape =
                source_token_shape(expanded_source, expanded_function.body_range.clone());
            let shape_matches = compatible
                .iter()
                .copied()
                .filter(|candidate| {
                    expanded_shape.as_ref().is_some_and(|expanded_shape| {
                        source_token_shape(original_source, candidate.body_range.clone())
                            .is_some_and(|shape| &shape == expanded_shape)
                    })
                })
                .collect::<Vec<_>>();
            let template = if shape_matches.len() == 1 {
                shape_matches.first().copied()
            } else if compatible.len() == 1 {
                compatible.first().copied()
            } else {
                None
            };
            if let Some(template) = template {
                let range = if diagnostic.start >= expanded_function.body_range.start {
                    template.body_range.clone()
                } else {
                    template.signature_range.clone()
                };
                return crate::frontend::parser::ParserDiagnostic {
                    message: diagnostic.message,
                    start: range.start,
                    end: range.end.max(range.start + 1).min(original_source.len()),
                    symbol: template.name.clone(),
                };
            }
        }
    }
    let candidate = if let (Some(expanded_functions), Some(expanded_function)) =
        (expanded_functions.as_ref(), expanded_function)
    {
        let ordinal = expanded_functions
            .iter()
            .filter(|function| function.name == diagnostic.symbol)
            .position(|function| function.signature_range == expanded_function.signature_range);
        ordinal.and_then(|ordinal| original_candidates.get(ordinal).copied())
    } else if original_candidates.len() == 1 {
        original_candidates.first().copied()
    } else {
        None
    };
    if let Some(function) = candidate {
        let range = expanded_function
            .filter(|expanded| diagnostic.start >= expanded.body_range.start)
            .map_or_else(
                || function.signature_range.clone(),
                |_| function.body_range.clone(),
            );
        return crate::frontend::parser::ParserDiagnostic {
            message: diagnostic.message,
            start: range.start,
            end: range.end.max(range.start + 1).min(original_source.len()),
            symbol: function.name.clone(),
        };
    }
    // No generated declaration has a one-to-one range in the original source.
    // Preserve the diagnostic text but expose a bounded original-source point
    // rather than leaking an expanded offset to the host.
    crate::frontend::parser::ParserDiagnostic {
        message: diagnostic.message,
        start: 0,
        end: 0,
        symbol: diagnostic.symbol,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModuleCallResolutionError {
    Ambiguous,
    Inaccessible,
}

struct ModuleCallResolution {
    module_alias: Option<String>,
}

fn resolve_module_call(
    name: &str,
    caller_path: &str,
    graph: &ModuleGraph,
    files: &[SourceFile],
    functions: &[FunctionMeta],
    resolution: &ModuleResolutionIndex,
) -> Result<ModuleCallResolution, ModuleCallResolutionError> {
    // This prepass is only used for calls with no effective arguments. Filter
    // by that known arity before declaring an imported-name collision; the
    // semantic pass resolves calls whose visible name exists only at another
    // arity and reports its normal no-match diagnostic.
    let modules = visible_module_aliases(
        name,
        caller_path,
        graph,
        files,
        functions,
        resolution,
        Some(0),
    );
    let visible_modules_at_any_arity =
        visible_module_aliases(name, caller_path, graph, files, functions, resolution, None);
    match modules.len() {
        0 if !visible_modules_at_any_arity.is_empty() => {
            Ok(ModuleCallResolution { module_alias: None })
        }
        0 if !resolution.function_indices(name).is_empty() => {
            Err(ModuleCallResolutionError::Inaccessible)
        }
        0 => Ok(ModuleCallResolution { module_alias: None }),
        1 => Ok(ModuleCallResolution {
            module_alias: modules.into_iter().next(),
        }),
        _ => Err(ModuleCallResolutionError::Ambiguous),
    }
}

fn visible_module_aliases(
    name: &str,
    caller_path: &str,
    graph: &ModuleGraph,
    files: &[SourceFile],
    functions: &[FunctionMeta],
    resolution: &ModuleResolutionIndex,
    required_arity: Option<usize>,
) -> BTreeSet<String> {
    let candidates = resolution.function_indices(name);
    let visible_paths = graph.dependency_closure(caller_path);
    candidates
        .iter()
        .filter_map(|index| {
            let function = &functions[*index];
            if required_arity.is_some_and(|arity| function.params.len() != arity) {
                return None;
            }
            visible_paths
                .contains(&files[function.file_id as usize].path)
                .then(|| function.module_alias.clone())
        })
        .collect()
}

fn visible_call_targets_by_function(
    files: &[SourceFile],
    functions: &[FunctionMeta],
    graph: &ModuleGraph,
) -> BTreeMap<u32, Arc<BTreeMap<String, Vec<VisibleCallTarget>>>> {
    let mut candidates_by_name = BTreeMap::<String, Vec<(String, VisibleCallTarget)>>::new();
    for candidate in functions {
        let method = candidate.name.clone();
        candidates_by_name.entry(method.clone()).or_default().push((
            files[candidate.file_id as usize].path.clone(),
            VisibleCallTarget {
                target: if candidate.module_alias.is_empty() {
                    method
                } else {
                    format!("{}.{}", candidate.module_alias, candidate.name)
                },
                function_id: candidate.id,
                storage_index: candidate.storage_index,
                params: candidate.params.clone(),
                return_type: candidate.return_type,
            },
        ));
    }
    for candidates in candidates_by_name.values_mut() {
        candidates.sort_by_key(|(_, candidate)| (candidate.target.clone(), candidate.function_id));
        candidates.dedup_by_key(|(_, candidate)| candidate.function_id);
    }

    let mut targets_by_function = BTreeMap::new();
    let mut visible_targets_by_path = BTreeMap::new();
    for caller in functions {
        let caller_path = files[caller.file_id as usize].path.clone();
        let methods = visible_targets_by_path
            .entry(caller_path.clone())
            .or_insert_with(|| {
                let visible_paths = graph.dependency_closure(&caller_path);
                let mut methods = BTreeMap::new();
                for (method, candidates) in &candidates_by_name {
                    let targets = candidates
                        .iter()
                        .filter(|(source_path, _)| visible_paths.contains(source_path))
                        .map(|(_, candidate)| candidate.clone())
                        .collect::<Vec<_>>();
                    if !targets.is_empty() {
                        methods.insert(method.clone(), targets);
                    }
                }
                Arc::new(methods)
            });
        if !methods.is_empty() {
            targets_by_function.insert(caller.storage_index, Arc::clone(methods));
        }
    }
    targets_by_function
}

fn module_call_resolution_message(
    error: ModuleCallResolutionError,
    name: &str,
    caller_path: &str,
) -> String {
    match error {
        ModuleCallResolutionError::Ambiguous => format!(
            "ambiguous unqualified call '{}'; qualify it as module.{}",
            name, name
        ),
        ModuleCallResolutionError::Inaccessible => format!(
            "unqualified call '{}' is not visible from '{}'; import its module",
            name, caller_path
        ),
    }
}

fn prune_call_sites_to_resolved_hir(function: &mut FunctionMeta, statements: &[SimpleStmt]) {
    fn expression(
        value: &SimpleExpr,
        targets: &mut BTreeMap<(u32, u32), Option<ResolvedCallTarget>>,
    ) {
        match value {
            SimpleExpr::Call {
                args,
                source_span,
                resolved_target,
                ..
            } => {
                if let Some(span) = source_span {
                    targets.insert((span.start, span.end), resolved_target.clone());
                }
                for argument in args {
                    expression(argument, targets);
                }
            }
            SimpleExpr::Condition(condition) => condition_value(condition, targets),
            SimpleExpr::IndexedPath {
                index,
                nested_index,
                ..
            } => {
                expression(index, targets);
                if let Some(nested_index) = nested_index {
                    expression(nested_index, targets);
                }
            }
            SimpleExpr::Unary { operand, .. } => expression(operand, targets),
            SimpleExpr::Binary { lhs, rhs, .. } => {
                expression(lhs, targets);
                expression(rhs, targets);
            }
            SimpleExpr::DefaultValue(_)
            | SimpleExpr::Int(_)
            | SimpleExpr::Float(_)
            | SimpleExpr::Bool(_)
            | SimpleExpr::StringLiteral(_)
            | SimpleExpr::Identifier(_)
            | SimpleExpr::ResolvedConstant { .. } => {}
        }
    }

    fn condition_value(
        condition: &SimpleCondition,
        targets: &mut BTreeMap<(u32, u32), Option<ResolvedCallTarget>>,
    ) {
        match condition {
            SimpleCondition::Comparison { lhs, rhs, .. } => {
                expression(lhs, targets);
                expression(rhs, targets);
            }
            SimpleCondition::Expr(value) => expression(value, targets),
            SimpleCondition::And(lhs, rhs) | SimpleCondition::Or(lhs, rhs) => {
                condition_value(lhs, targets);
                condition_value(rhs, targets);
            }
            SimpleCondition::Not(inner) => condition_value(inner, targets),
        }
    }

    fn target_expressions(
        target: &AssignTarget,
        targets: &mut BTreeMap<(u32, u32), Option<ResolvedCallTarget>>,
    ) {
        if let AssignTarget::IndexedPath {
            index,
            nested_index,
            ..
        } = target
        {
            expression(index, targets);
            if let Some(nested_index) = nested_index {
                expression(nested_index, targets);
            }
        }
    }

    fn statement(
        value: &SimpleStmt,
        targets: &mut BTreeMap<(u32, u32), Option<ResolvedCallTarget>>,
    ) {
        match value {
            SimpleStmt::Let {
                expression: value, ..
            }
            | SimpleStmt::Expr(value)
            | SimpleStmt::Return(value) => expression(value, targets),
            SimpleStmt::Assign {
                target,
                expression: value,
                ..
            } => {
                target_expressions(target, targets);
                expression(value, targets);
            }
            SimpleStmt::Convert { target, source, .. } => {
                target_expressions(target, targets);
                expression(source, targets);
            }
            SimpleStmt::If {
                condition,
                then_statements,
                else_statements,
            } => {
                condition_value(condition, targets);
                for statement_value in then_statements {
                    statement(statement_value, targets);
                }
                if let Some(else_statements) = else_statements {
                    for statement_value in else_statements {
                        statement(statement_value, targets);
                    }
                }
            }
            SimpleStmt::For {
                init,
                condition,
                step,
                body_statements,
            } => {
                statement(init, targets);
                condition_value(condition, targets);
                statement(step, targets);
                for statement_value in body_statements {
                    statement(statement_value, targets);
                }
            }
            SimpleStmt::Foreach {
                body_statements, ..
            } => {
                for statement_value in body_statements {
                    statement(statement_value, targets);
                }
            }
            SimpleStmt::Noop | SimpleStmt::Continue | SimpleStmt::ReturnVoid => {}
        }
    }

    let mut targets = BTreeMap::new();
    for statement_value in statements {
        statement(statement_value, &mut targets);
    }
    function.call_sites.retain(|site| {
        let Some(relative_start) = site
            .source_range
            .start
            .checked_sub(function.source_range.start)
        else {
            return true;
        };
        let Some(relative_end) = site
            .source_range
            .end
            .checked_sub(function.source_range.start)
        else {
            return true;
        };
        match targets.get(&(relative_start, relative_end)) {
            Some(Some(ResolvedCallTarget::Function(selected))) => site.callee == *selected,
            Some(Some(ResolvedCallTarget::Extern(_))) | Some(None) => false,
            None => true,
        }
    });
}

fn compile_error_message(error: &CompileError) -> &str {
    match error {
        CompileError::Frontend(message)
        | CompileError::Backend(message)
        | CompileError::Invariant(message) => message,
    }
}

#[derive(Debug, Clone, Copy)]
struct PreviousFunctionHashes {
    signature_hash: u64,
    body_hash: u64,
    requires_contract: bool,
}

#[derive(Clone)]
struct InlineExpressionCandidate {
    id: FunctionId,
    qualified_name: String,
    param_names: Vec<String>,
    expression: SimpleExpr,
    has_same_arity_overload: bool,
    mandatory: bool,
}

fn selected_inline_candidate<'a>(
    target: &str,
    argument_count: usize,
    resolved_target: Option<&ResolvedCallTarget>,
    candidates: &'a [InlineExpressionCandidate],
) -> Option<&'a InlineExpressionCandidate> {
    match resolved_target {
        Some(ResolvedCallTarget::Function(function_id)) => candidates.iter().find(|candidate| {
            candidate.id == *function_id && candidate.param_names.len() == argument_count
        }),
        Some(ResolvedCallTarget::Extern(_)) => None,
        None => {
            let mut matches = candidates.iter().filter(|candidate| {
                candidate.qualified_name == target
                    && candidate.param_names.len() == argument_count
                    && !candidate.has_same_arity_overload
            });
            let candidate = matches.next()?;
            matches.next().is_none().then_some(candidate)
        }
    }
}

fn selected_mandatory_inline_call(
    target: &str,
    argument_count: usize,
    resolved_target: Option<&ResolvedCallTarget>,
    candidates: &[InlineExpressionCandidate],
) -> bool {
    match resolved_target {
        Some(ResolvedCallTarget::Function(function_id)) => candidates.iter().any(|candidate| {
            candidate.id == *function_id
                && candidate.mandatory
                && candidate.param_names.len() == argument_count
        }),
        Some(ResolvedCallTarget::Extern(_)) => false,
        None => candidates.iter().any(|candidate| {
            candidate.mandatory
                && candidate.qualified_name == target
                && candidate.param_names.len() == argument_count
        }),
    }
}

fn first_unexpanded_mandatory_call(
    statements: &[SimpleStmt],
    candidates: &[InlineExpressionCandidate],
) -> Option<String> {
    fn expression(value: &SimpleExpr, candidates: &[InlineExpressionCandidate]) -> Option<String> {
        match value {
            SimpleExpr::Call {
                target,
                args,
                resolved_target,
                ..
            } => {
                if selected_mandatory_inline_call(
                    target,
                    args.len(),
                    resolved_target.as_ref(),
                    candidates,
                ) {
                    return Some(target.clone());
                }
                args.iter()
                    .find_map(|argument| expression(argument, candidates))
            }
            SimpleExpr::IndexedPath {
                index,
                nested_index,
                ..
            } => expression(index, candidates).or_else(|| {
                nested_index
                    .as_deref()
                    .and_then(|index| expression(index, candidates))
            }),
            SimpleExpr::Binary { lhs, rhs, .. } => {
                expression(lhs, candidates).or_else(|| expression(rhs, candidates))
            }
            SimpleExpr::Unary { operand, .. } => expression(operand, candidates),
            SimpleExpr::Condition(condition) => condition_value(condition, candidates),
            SimpleExpr::DefaultValue(_)
            | SimpleExpr::Int(_)
            | SimpleExpr::Float(_)
            | SimpleExpr::Bool(_)
            | SimpleExpr::StringLiteral(_)
            | SimpleExpr::Identifier(_)
            | SimpleExpr::ResolvedConstant { .. } => None,
        }
    }

    fn condition_value(
        condition: &SimpleCondition,
        candidates: &[InlineExpressionCandidate],
    ) -> Option<String> {
        match condition {
            SimpleCondition::Comparison { lhs, rhs, .. } => {
                expression(lhs, candidates).or_else(|| expression(rhs, candidates))
            }
            SimpleCondition::Expr(value) => expression(value, candidates),
            SimpleCondition::And(lhs, rhs) | SimpleCondition::Or(lhs, rhs) => {
                condition_value(lhs, candidates).or_else(|| condition_value(rhs, candidates))
            }
            SimpleCondition::Not(inner) => condition_value(inner, candidates),
        }
    }

    fn assign_target(
        target: &AssignTarget,
        candidates: &[InlineExpressionCandidate],
    ) -> Option<String> {
        match target {
            AssignTarget::IndexedPath {
                index,
                nested_index,
                ..
            } => expression(index, candidates).or_else(|| {
                nested_index
                    .as_ref()
                    .and_then(|index| expression(index, candidates))
            }),
            AssignTarget::Local(_) | AssignTarget::GlobalPath(_) => None,
        }
    }

    fn statement(value: &SimpleStmt, candidates: &[InlineExpressionCandidate]) -> Option<String> {
        match value {
            SimpleStmt::Let {
                expression: value, ..
            }
            | SimpleStmt::Expr(value)
            | SimpleStmt::Return(value) => expression(value, candidates),
            SimpleStmt::Assign {
                target,
                expression: rhs,
                ..
            } => assign_target(target, candidates).or_else(|| expression(rhs, candidates)),
            SimpleStmt::Convert { target, source, .. } => {
                assign_target(target, candidates).or_else(|| expression(source, candidates))
            }
            SimpleStmt::If {
                condition,
                then_statements,
                else_statements,
            } => condition_value(condition, candidates)
                .or_else(|| first_unexpanded_mandatory_call(then_statements, candidates))
                .or_else(|| {
                    else_statements.as_ref().and_then(|statements| {
                        first_unexpanded_mandatory_call(statements, candidates)
                    })
                }),
            SimpleStmt::For {
                init,
                condition,
                step,
                body_statements,
            } => statement(init, candidates)
                .or_else(|| condition_value(condition, candidates))
                .or_else(|| statement(step, candidates))
                .or_else(|| first_unexpanded_mandatory_call(body_statements, candidates)),
            SimpleStmt::Foreach {
                body_statements, ..
            } => first_unexpanded_mandatory_call(body_statements, candidates),
            SimpleStmt::Noop | SimpleStmt::Continue | SimpleStmt::ReturnVoid => None,
        }
    }

    statements
        .iter()
        .find_map(|statement_value| statement(statement_value, candidates))
}

fn inline_expression_calls(
    statements: &mut [SimpleStmt],
    candidates: &[InlineExpressionCandidate],
    caller_id: FunctionId,
) {
    fn substitute_identifier(path: &str, arguments: &BTreeMap<String, SimpleExpr>) -> SimpleExpr {
        if let Some(argument) = arguments.get(path) {
            return argument.clone();
        }
        if let Some((root, suffix)) = path.split_once('.') {
            match arguments.get(root) {
                Some(SimpleExpr::Identifier(argument_root)) => {
                    return SimpleExpr::Identifier(format!("{argument_root}.{suffix}"));
                }
                Some(SimpleExpr::IndexedPath {
                    collection_path,
                    index,
                    suffix: argument_suffix,
                    nested_index,
                }) => {
                    if nested_index.is_some() {
                        return SimpleExpr::Identifier(path.to_string());
                    }
                    let combined_suffix = if argument_suffix.is_empty() {
                        suffix.to_string()
                    } else {
                        format!("{argument_suffix}.{suffix}")
                    };
                    return SimpleExpr::IndexedPath {
                        collection_path: collection_path.clone(),
                        index: index.clone(),
                        suffix: combined_suffix,
                        nested_index: None,
                    };
                }
                _ => {}
            }
        }
        SimpleExpr::Identifier(path.to_string())
    }

    fn is_safe_argument(expression: &SimpleExpr) -> bool {
        match expression {
            SimpleExpr::DefaultValue(_)
            | SimpleExpr::Int(_)
            | SimpleExpr::Float(_)
            | SimpleExpr::Bool(_)
            | SimpleExpr::StringLiteral(_)
            | SimpleExpr::Identifier(_)
            | SimpleExpr::ResolvedConstant { .. } => true,
            SimpleExpr::IndexedPath {
                index,
                nested_index,
                ..
            } => is_safe_argument(index) && nested_index.as_deref().is_none_or(is_safe_argument),
            SimpleExpr::Unary { operand, .. } => is_safe_argument(operand),
            SimpleExpr::Binary { lhs, rhs, .. } => is_safe_argument(lhs) && is_safe_argument(rhs),
            SimpleExpr::Condition(condition) => is_safe_condition(condition),
            SimpleExpr::Call { .. } => false,
        }
    }

    fn is_safe_condition(condition: &SimpleCondition) -> bool {
        match condition {
            SimpleCondition::Comparison { lhs, rhs, .. } => {
                is_safe_argument(lhs) && is_safe_argument(rhs)
            }
            SimpleCondition::Expr(expression) => is_safe_argument(expression),
            SimpleCondition::And(lhs, rhs) | SimpleCondition::Or(lhs, rhs) => {
                is_safe_condition(lhs) && is_safe_condition(rhs)
            }
            SimpleCondition::Not(inner) => is_safe_condition(inner),
        }
    }

    fn condition(
        value: &mut SimpleCondition,
        candidates: &[InlineExpressionCandidate],
        caller_id: FunctionId,
        arguments: Option<&BTreeMap<String, SimpleExpr>>,
        stack: &mut Vec<FunctionId>,
    ) {
        match value {
            SimpleCondition::Comparison { lhs, rhs, .. } => {
                expression(lhs, candidates, caller_id, arguments, stack);
                expression(rhs, candidates, caller_id, arguments, stack);
            }
            SimpleCondition::Expr(value) => {
                expression(value, candidates, caller_id, arguments, stack)
            }
            SimpleCondition::And(lhs, rhs) | SimpleCondition::Or(lhs, rhs) => {
                condition(lhs, candidates, caller_id, arguments, stack);
                condition(rhs, candidates, caller_id, arguments, stack);
            }
            SimpleCondition::Not(inner) => {
                condition(inner, candidates, caller_id, arguments, stack)
            }
        }
    }

    fn expression(
        value: &mut SimpleExpr,
        candidates: &[InlineExpressionCandidate],
        caller_id: FunctionId,
        arguments: Option<&BTreeMap<String, SimpleExpr>>,
        stack: &mut Vec<FunctionId>,
    ) {
        match value {
            SimpleExpr::Identifier(path) => {
                if let Some(arguments) = arguments {
                    *value = substitute_identifier(path, arguments);
                }
            }
            SimpleExpr::IndexedPath {
                collection_path,
                index,
                nested_index,
                ..
            } => {
                if let Some(arguments) = arguments {
                    if let Some(SimpleExpr::Identifier(argument_path)) =
                        arguments.get(collection_path)
                    {
                        *collection_path = argument_path.clone();
                    }
                }
                expression(index, candidates, caller_id, arguments, stack);
                if let Some(nested_index) = nested_index {
                    expression(nested_index, candidates, caller_id, arguments, stack);
                }
            }
            SimpleExpr::Call {
                target,
                args,
                resolved_target,
                ..
            } => {
                for argument in args.iter_mut() {
                    expression(argument, candidates, caller_id, arguments, stack);
                }
                let Some(candidate) = selected_inline_candidate(
                    target,
                    args.len(),
                    resolved_target.as_ref(),
                    candidates,
                ) else {
                    return;
                };
                if candidate.id == caller_id
                    || stack.contains(&candidate.id)
                    || !args.iter().all(is_safe_argument)
                {
                    return;
                }
                let replacements = candidate
                    .param_names
                    .iter()
                    .cloned()
                    .zip(args.iter().cloned())
                    .collect::<BTreeMap<_, _>>();
                let mut inlined = candidate.expression.clone();
                stack.push(candidate.id);
                expression(
                    &mut inlined,
                    candidates,
                    caller_id,
                    Some(&replacements),
                    stack,
                );
                stack.pop();
                *value = inlined;
            }
            SimpleExpr::Binary { lhs, rhs, .. } => {
                expression(lhs, candidates, caller_id, arguments, stack);
                expression(rhs, candidates, caller_id, arguments, stack);
            }
            SimpleExpr::Unary { operand, .. } => {
                expression(operand, candidates, caller_id, arguments, stack);
            }
            SimpleExpr::Condition(value) => {
                condition(value, candidates, caller_id, arguments, stack)
            }
            SimpleExpr::DefaultValue(_)
            | SimpleExpr::Int(_)
            | SimpleExpr::Float(_)
            | SimpleExpr::Bool(_)
            | SimpleExpr::StringLiteral(_)
            | SimpleExpr::ResolvedConstant { .. } => {}
        }
    }

    fn assign_target(
        value: &mut AssignTarget,
        candidates: &[InlineExpressionCandidate],
        caller_id: FunctionId,
        stack: &mut Vec<FunctionId>,
    ) {
        if let AssignTarget::IndexedPath {
            index,
            nested_index,
            ..
        } = value
        {
            expression(index, candidates, caller_id, None, stack);
            if let Some(nested_index) = nested_index {
                expression(nested_index, candidates, caller_id, None, stack);
            }
        }
    }

    fn statement(
        value: &mut SimpleStmt,
        candidates: &[InlineExpressionCandidate],
        caller_id: FunctionId,
        stack: &mut Vec<FunctionId>,
    ) {
        match value {
            SimpleStmt::Let {
                expression: value, ..
            }
            | SimpleStmt::Expr(value)
            | SimpleStmt::Return(value) => expression(value, candidates, caller_id, None, stack),
            SimpleStmt::Assign {
                target,
                expression: value,
                ..
            } => {
                assign_target(target, candidates, caller_id, stack);
                expression(value, candidates, caller_id, None, stack);
            }
            SimpleStmt::Convert { target, source, .. } => {
                assign_target(target, candidates, caller_id, stack);
                expression(source, candidates, caller_id, None, stack)
            }
            SimpleStmt::If {
                condition: condition_value,
                then_statements,
                else_statements,
            } => {
                condition(condition_value, candidates, caller_id, None, stack);
                for nested in then_statements {
                    statement(nested, candidates, caller_id, stack);
                }
                if let Some(nested) = else_statements {
                    for statement_value in nested {
                        statement(statement_value, candidates, caller_id, stack);
                    }
                }
            }
            SimpleStmt::For {
                init,
                condition: condition_value,
                step,
                body_statements,
            } => {
                statement(init, candidates, caller_id, stack);
                condition(condition_value, candidates, caller_id, None, stack);
                statement(step, candidates, caller_id, stack);
                for nested in body_statements {
                    statement(nested, candidates, caller_id, stack);
                }
            }
            SimpleStmt::Foreach {
                body_statements, ..
            } => {
                for nested in body_statements {
                    statement(nested, candidates, caller_id, stack);
                }
            }
            SimpleStmt::Noop | SimpleStmt::Continue | SimpleStmt::ReturnVoid => {}
        }
    }

    let mut stack = Vec::new();
    for statement_value in statements {
        statement(statement_value, candidates, caller_id, &mut stack);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flatten_debug_offsets(statements: &[DebugStatement], out: &mut Vec<usize>) {
        for statement in statements {
            out.push(statement.source_offset as usize);
            flatten_debug_offsets(&statement.children, out);
        }
    }

    fn function_by_name<'a>(compiler: &'a Compiler, name: &str) -> &'a FunctionMeta {
        compiler
            .functions()
            .iter()
            .find(|function| function.name == name)
            .expect("missing function by name")
    }

    #[test]
    fn canonical_statement_parser_retains_nested_debug_source_offsets() {
        let source = "function main(): i32 {\n    let value: i32 = 1;\n    if (value > 0) {\n        value += 2;\n    }\n    return value;\n}\n";
        let mut compiler = Compiler::new();
        compiler.upsert_file("src/main.stasis", source);
        compiler.check().expect("compile source");
        let function = function_by_name(&compiler, "main").clone();
        let hir = compiler
            .lower_function_to_hir(&function)
            .expect("lower function");
        let file = &compiler.files()[function.file_id as usize];
        let body =
            &file.content[function.source_range.start as usize..function.source_range.end as usize];
        let mut offsets = Vec::new();
        flatten_debug_offsets(&hir.debug_statements, &mut offsets);
        let starts = offsets
            .into_iter()
            .map(|offset| body[offset..].split_whitespace().next().unwrap_or_default())
            .collect::<Vec<_>>();
        assert_eq!(starts, vec!["let", "if", "value", "return"]);
    }

    #[test]
    fn inline_keeps_same_arity_overload_calls_for_typed_backend_resolution() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "struct Enemy { hp: i32; }\nstruct Player { score: i32; }\nglobal player: Player;\nfunction @inline value(item: Enemy): i32 { return item.hp + 100; }\nfunction value(item: Player): i32 { return item.score; }\nfunction main(): i32 { return value(player); }\n",
        );
        compiler.index_pass().expect("index overload fixture");
        let function = function_by_name(&compiler, "main").clone();
        let hir = compiler
            .lower_function_to_hir(&function)
            .expect("lower overload caller");
        assert!(matches!(
            &hir.statements[0],
            SimpleStmt::Return(SimpleExpr::Call { target, .. }) if target.ends_with(".value")
        ));
    }

    #[test]
    fn inline_overloads_respect_the_selected_function_identity() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            concat!(
                "struct Enemy { hp: i32; } struct Player { score: i32; } ",
                "global enemy: Enemy; global player: Player; ",
                "@inline function score(value: Enemy): i32 { return value.hp + 100; } ",
                "function score(value: Player): i32 { return value.score; } ",
                "function main(): i32 { let ordinary: i32 = score(player); return score(enemy); }",
            ),
        );
        compiler
            .check()
            .expect("typed overload selection must govern optional inline expansion");

        let player_type = compiler.types().resolve("Player").expect("Player type");
        let ordinary = compiler
            .functions()
            .iter()
            .find(|function| function.name == "score" && function.params == [player_type])
            .expect("ordinary Player overload");
        let ordinary_id = ordinary.id;
        let main = function_by_name(&compiler, "main").clone();
        let hir = compiler
            .lower_function_to_hir(&main)
            .expect("lower overload caller");

        let [SimpleStmt::Let {
            expression:
                SimpleExpr::Call {
                    target,
                    resolved_target: Some(ResolvedCallTarget::Function(function_id)),
                    ..
                },
            ..
        }, SimpleStmt::Return(SimpleExpr::Binary { .. })] = hir.statements.as_slice()
        else {
            panic!("Player call should remain a call and Enemy call should inline");
        };
        assert!(target.ends_with(".score"));
        assert_eq!(function_id, &ordinary_id);
    }

    #[test]
    fn inline_composes_indexed_argument_with_callee_field_suffix() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "struct Enemy { hp: i32; }\nglobal enemies: Enemy[2];\nfunction @inline hp(enemy: Enemy): i32 { return enemy.hp; }\nfunction main(): i32 { return hp(enemies[0]); }\n",
        );
        compiler.index_pass().expect("index indexed-view fixture");
        let function = function_by_name(&compiler, "main").clone();
        let hir = compiler
            .lower_function_to_hir(&function)
            .expect("lower indexed-view caller");
        assert!(matches!(
            &hir.statements[0],
            SimpleStmt::Return(SimpleExpr::IndexedPath {
                collection_path,
                index,
                suffix,
                nested_index: None,
            }) if collection_path == "enemies"
                && matches!(index.as_ref(), SimpleExpr::Int(0))
                && suffix == "hp"
        ));
    }

    #[test]
    fn requires_function_is_mandatorily_expanded_and_not_reachable() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "global events: queue<i32, 2>;\n@requires(events.can_push())\nfunction enqueue(value: i32): void { events.push(value); }\nfunction main(): i32 { if (events.can_push()) { enqueue(7); return 1; } else { return 0; } }\n",
        );
        compiler
            .index_pass()
            .expect("index required helper fixture");
        let main = function_by_name(&compiler, "main").clone();
        let hir = compiler
            .lower_function_to_hir(&main)
            .expect("lower required helper caller");
        let SimpleStmt::If {
            then_statements, ..
        } = &hir.statements[0]
        else {
            panic!("expected guarded call");
        };
        assert!(matches!(
            &then_statements[0],
            SimpleStmt::Expr(SimpleExpr::Call { target, args, .. })
                if target == "push"
                    && matches!(&args[0], SimpleExpr::Identifier(path) if path == "events")
                    && matches!(&args[1], SimpleExpr::Int(7))
        ));

        let reachable =
            crate::backend::reachability::compute_reachable_function_ids(compiler.functions(), &[]);
        let enqueue = function_by_name(&compiler, "enqueue");
        assert!(!reachable.contains(&enqueue.id));
        assert!(reachable.contains(&main.id));
    }

    #[test]
    fn requires_guard_substitutes_key_parameters_at_the_call_site() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "global values: map<i32, i32, 2>;\n@requires(values.can_put(key))\nfunction create(key: i32, value: i32): void { values.put(key, value); }\nfunction main(): void { let key: i32 = 7; if (values.can_put(key)) { create(key, 9); } }\n",
        );
        compiler
            .check()
            .expect("caller argument must instantiate the required key proof");
    }

    #[test]
    fn requires_guard_rejects_unguarded_cached_compound_and_consumed_calls() {
        let cases = [
            (
                "function main(): void { enqueue(1); }",
                "requires its exact direct if",
            ),
            (
                "function main(): void { let ok: bool = events.can_push(); if (ok) { enqueue(1); } }",
                "requires its exact direct if",
            ),
            (
                "function main(): void { if (events.can_push() && true) { enqueue(1); } }",
                "requires its exact direct if",
            ),
            (
                "function main(): void { if (!events.can_push()) { enqueue(1); } }",
                "requires its exact direct if",
            ),
            (
                "function main(): void { if (events.can_push()) { events.push(1); enqueue(2); } }",
                "requires its exact direct if",
            ),
            (
                "function main(): void { if (events.can_push()) { for (let i: i32 = 0; i < 1; i += 1) { enqueue(1); } } }",
                "requires its exact direct if",
            ),
        ];
        for (main, expected) in cases {
            let mut compiler = Compiler::new();
            compiler.upsert_file(
                "sample.stasis",
                format!(
                    "global events: queue<i32, 2>;\n@requires(events.can_push())\nfunction enqueue(value: i32): void {{ events.push(value); }}\n{main}\n"
                ),
            );
            let error = compiler
                .check()
                .expect_err("invalid caller proof must be rejected");
            assert!(format!("{error:?}").contains(expected), "{error:?}");
        }
    }

    #[test]
    fn requires_helper_rejects_nested_calls_in_action_arguments() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "global events: queue<i32, 2>;\nfunction next_value(): i32 { return 7; }\n@requires(events.can_push())\nfunction enqueue(): void { events.push(next_value()); }\nfunction main(): void { if (events.can_push()) { enqueue(); } }\n",
        );
        let error = compiler
            .check()
            .expect_err("a nested call could invalidate the required preflight");
        assert!(
            format!("{error:?}").contains("side-effect-free action arguments"),
            "{error:?}"
        );
    }

    #[test]
    fn requires_can_add_rejects_missing_and_mismatched_caller_guards() {
        for main in [
            "function main(): void { add_tag(7); }",
            "function main(): void { if (tags.can_add(6)) { add_tag(7); } }",
        ] {
            let mut compiler = Compiler::new();
            compiler.upsert_file(
                "sample.stasis",
                format!(
                    "global tags: set<i32, 2>;\n@requires(tags.can_add(key))\nfunction add_tag(key: i32): void {{ tags.add(key); }}\n{main}\n"
                ),
            );
            let error = compiler
                .check()
                .expect_err("missing or wrong-key can_add guard must be rejected");
            assert!(
                format!("{error:?}").contains("requires its exact direct if"),
                "{error:?}"
            );
        }

        let mut accepted = Compiler::new();
        accepted.upsert_file(
            "sample.stasis",
            "global tags: set<i32, 2>;\n@requires(tags.can_add(key))\nfunction add_tag(key: i32): void { tags.add(key); }\nfunction main(): void { if (tags.can_add(7)) { add_tag(7); } }\n",
        );
        accepted
            .check()
            .expect("the exact direct can_add guard must authorize one matching add");
    }

    #[test]
    fn guarded_collection_actions_require_one_exact_direct_precheck() {
        let rejected = [
            "global tags: set<i32, 2>;\nfunction main(): void { tags.add(7); }",
            "global values: map<i32, i32, 2>;\nfunction main(): i32 { return values.get(7); }",
            "global events: queue<i32, 2>;\nfunction main(): i32 { if (events.can_peek(0)) { return events.physical_index(1); } return -1; }",
            "global history: ring_buffer<i32, 2>;\nfunction main(): i32 { return history.physical_index(0); }",
            "global events: priority_queue<i32, 2>;\nfunction main(): i32 { return events.peek_priority(); }",
            "global events: queue<i32, 2>;\nfunction main(): void { if (events.can_push()) { events.push(1); events.push(2); } }",
        ];
        for source in rejected {
            let mut compiler = Compiler::new();
            compiler.upsert_file("rejected.stasis", source);
            let error = compiler
                .check()
                .expect_err("missing, mismatched, or consumed precheck must be rejected");
            assert!(
                format!("{error:?}").contains("requires a matching direct if"),
                "{source}: {error:?}"
            );
        }

        let accepted = [
            "global tags: set<i32, 2>;\nfunction main(): void { if (tags.can_add(7)) { tags.add(7); } }",
            "global values: map<i32, i32, 2>;\nfunction main(): i32 { if (values.can_get(7)) { return values.get(7); } return -1; }",
            "global events: queue<i32, 2>;\nfunction main(): i32 { if (events.can_peek(0)) { return events.physical_index(0); } return -1; }",
            "global history: ring_buffer<i32, 2>;\nfunction main(): i32 { if (history.can_peek(0)) { return history.physical_index(0); } return -1; }",
            "global events: priority_queue<i32, 2>;\nfunction main(): i32 { if (events.can_peek()) { return events.peek_priority(); } return -1; }",
        ];
        for source in accepted {
            let mut compiler = Compiler::new();
            compiler.upsert_file("accepted.stasis", source);
            compiler
                .check()
                .expect("one exact direct precheck must authorize one matching action");
        }
    }

    #[test]
    fn guarded_collection_mutators_are_void_not_recoverable_results() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "global events: queue<i32, 2>;\nfunction main(): bool { if (events.can_push()) { return events.push(7); } return false; }\n",
        );
        let error = compiler
            .check()
            .expect_err("a guarded command must not expose a recoverable result");
        assert!(format!("{error:?}").contains("void"), "{error:?}");
    }

    #[test]
    fn overwrite_oldest_is_unguarded_but_zero_capacity_is_rejected() {
        let mut accepted = Compiler::new();
        accepted.upsert_file(
            "accepted.stasis",
            "global events: queue<i32, 2>;\nfunction main(): void { events.overwrite_oldest(1); }\n",
        );
        accepted
            .check()
            .expect("overwrite_oldest must not require a guard");

        let mut rejected = Compiler::new();
        rejected.upsert_file(
            "rejected.stasis",
            "global events: queue<i32, 0>;\nfunction main(): void { events.overwrite_oldest(1); }\n",
        );
        let error = rejected
            .check()
            .expect_err("zero-capacity overwrite must fail at compile time");
        assert!(format!("{error:?}").contains("zero-capacity"), "{error:?}");
    }

    #[test]
    fn symbol_table_resolves_collision_heavy_keys() {
        let mut table = SymbolTable::with_test_capacity(8);
        let colliding_hashes = [1_u64, 9_u64, 17_u64, 25_u64];
        for (offset, hash) in colliding_hashes.iter().enumerate() {
            table.insert(*hash, (offset + 10) as FunctionId);
        }

        for (offset, hash) in colliding_hashes.iter().enumerate() {
            assert_eq!(table.get(*hash), Some((offset + 10) as FunctionId));
        }
    }

    #[test]
    fn symbol_table_last_insert_wins_for_duplicate_hash() {
        let mut table = SymbolTable::with_test_capacity(8);
        table.insert(42, 1);
        table.insert(42, 7);
        assert_eq!(table.get(42), Some(7));
    }

    #[test]
    fn first_index_marks_all_functions_dirty() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "function helper(seed: f32): i32 { return 1; }\nfunction main(): i32 { return helper(1.0); }\n",
        );

        let index = compiler.index_pass().expect("index pass");
        assert_eq!(index.parsed_functions, 2);
        assert_eq!(index.dirty_functions, 2);
        assert_eq!(index.signature_changed_functions, 2);
    }

    #[test]
    fn tick_budget_diagnostic_identifies_the_second_annotated_file() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "first.stasis",
            "function @tick_budget_us(100) tick(): i32 { return 1; }\n",
        );
        compiler.upsert_file(
            "second.stasis",
            "function @tick_budget_us(200) tick(): i32 { return 2; }\n",
        );

        compiler
            .index_pass()
            .expect_err("duplicate budget must fail");
        let diagnostic = compiler
            .last_source_diagnostic()
            .expect("tick budget diagnostic");
        assert_eq!(diagnostic.path, "second.stasis");
        assert_eq!(diagnostic.symbol, "tick");
        assert_eq!(diagnostic.start, "function ".len());
        assert_eq!(
            &compiler.files()[1].content[diagnostic.start..diagnostic.end],
            "@tick_budget_us"
        );
    }

    #[test]
    fn unchanged_source_emits_nothing_after_initial_emit() {
        let mut compiler = Compiler::new();
        compiler.upsert_file("sample.stasis", "function main(): i32 { return 7; }\n");
        let first = compiler
            .compile_with(|_, _, _| Ok(()))
            .expect("first compile");
        assert_eq!(first.emit.emitted_functions, 1);

        let second = compiler
            .compile_with(|_, _, _| Ok(()))
            .expect("second compile");
        assert_eq!(second.index.dirty_functions, 0);
        assert_eq!(second.emit.emitted_functions, 0);
    }

    #[test]
    fn structured_statements_are_cached_by_function_body() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "function helper(): i32 { return 1; }\nfunction main(): i32 { return helper(); }\n",
        );
        compiler.index_pass().expect("first index");
        assert_eq!(compiler.statement_parse_count, 2);

        compiler.index_pass().expect("unchanged index");
        assert_eq!(compiler.statement_parse_count, 2);

        compiler.upsert_file(
            "sample.stasis",
            "function helper(): i32 { return 2; }\nfunction main(): i32 { return helper(); }\n",
        );
        compiler.index_pass().expect("changed index");
        assert_eq!(compiler.statement_parse_count, 3);
    }

    #[test]
    fn default_only_edit_refreshes_plan_without_reparsing_functions_or_changing_layout() {
        fn plan(
            compiler: &Compiler,
        ) -> crate::backend::state_initialization::StateInitializationPlan {
            let mut types = compiler.types.clone();
            crate::backend::compile_analysis::build_compile_analysis_cache_from_resolved_externs(
                &compiler.files,
                &compiler.module_graph,
                &compiler.functions,
                &mut types,
                0,
                Vec::new(),
                BTreeMap::new(),
            )
            .expect("compile analysis cache")
            .initialization_plan
        }

        fn layout_digest(source: &str) -> [u8; 32] {
            crate::backend::program_snapshot::canonical_state_layout_digest_for_files([(
                "main.stasis".to_string(),
                source.to_string(),
            )])
            .expect("canonical state layout digest")
        }

        let original = concat!(
            "global State { rate: f64 = 1.25; }\n",
            "function main(): i32 { return 0; }\n",
        );
        let changed = concat!(
            "global State { rate: f64 = 2.50; }\n",
            "function main(): i32 { return 0; }\n",
        );
        let mut compiler = Compiler::new();
        compiler.upsert_file("main.stasis", original);
        compiler.check().expect("check original defaults");
        let original_function = function_by_name(&compiler, "main").clone();
        let original_hir = compiler
            .lower_function_to_hir(&original_function)
            .expect("lower original function");
        let original_parse_count = compiler.statement_parse_count;
        let original_layout_digest = layout_digest(original);
        let original_default = plan(&compiler)
            .scalar_default("State.rate")
            .expect("original scalar default")
            .bits;

        compiler.upsert_file("main.stasis", changed);
        compiler.check().expect("check default-only edit");
        let changed_function = function_by_name(&compiler, "main").clone();
        let changed_hir = compiler
            .lower_function_to_hir(&changed_function)
            .expect("lower function after default-only edit");
        let changed_default = plan(&compiler)
            .scalar_default("State.rate")
            .expect("refreshed scalar default")
            .bits;

        assert_ne!(original_default, changed_default);
        assert_eq!(
            changed_default,
            2.5_f64.to_bits(),
            "default-only edits must refresh cached initialization data"
        );
        assert_eq!(layout_digest(changed), original_layout_digest);
        assert_eq!(changed_function.id, original_function.id);
        assert_eq!(changed_hir, original_hir);
        assert_eq!(
            compiler.statement_parse_count, original_parse_count,
            "an unchanged function body should reuse its cached parsed HIR"
        );
    }

    #[test]
    fn body_only_change_marks_only_changed_function_dirty() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "function helper(): i32 { return 1; }\nfunction main(): i32 { return helper(); }\n",
        );
        compiler
            .compile_with(|_, _, _| Ok(()))
            .expect("initial compile");

        compiler.upsert_file(
            "sample.stasis",
            "function helper(): i32 { return 2; }\nfunction main(): i32 { return helper(); }\n",
        );
        let index = compiler.index_pass().expect("index pass");
        assert_eq!(index.dirty_functions, 1);
        assert!(function_by_name(&compiler, "helper").dirty);
        assert!(!function_by_name(&compiler, "main").dirty);

        let emit = compiler
            .emit_pass_with(&mut |_, _, _| Ok(()))
            .expect("emit pass");
        assert_eq!(emit.emitted_functions, 1);
    }

    #[test]
    fn mixed_file_body_edit_only_emits_changed_file_function() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "core.stasis",
            "function helper(): i32 { return 1; }\nfunction main(): i32 { return helper(); }\n",
        );
        compiler.upsert_file("extra.stasis", "function utility(): i32 { return 3; }\n");
        compiler
            .compile_with(|_, _, _| Ok(()))
            .expect("initial compile");

        compiler.upsert_file("extra.stasis", "function utility(): i32 { return 4; }\n");
        let index = compiler.index_pass().expect("index pass");
        assert_eq!(index.signature_changed_functions, 0);
        assert_eq!(index.dirty_functions, 1);
        assert!(!function_by_name(&compiler, "helper").dirty);
        assert!(!function_by_name(&compiler, "main").dirty);
        assert!(function_by_name(&compiler, "utility").dirty);

        let mut emitted_names = Vec::new();
        let emit = compiler
            .emit_pass_with(&mut |meta, _, _| {
                emitted_names.push(meta.name.clone());
                Ok(())
            })
            .expect("emit pass");
        assert_eq!(emit.emitted_functions, 1);
        assert_eq!(emitted_names, vec!["utility".to_string()]);
    }

    #[test]
    fn signature_change_propagates_dirty_to_dependents() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "function helper(seed: f32): i32 { return 1; }\nfunction main(): i32 { return helper(1.0); }\n",
        );
        compiler
            .compile_with(|_, _, _| Ok(()))
            .expect("initial compile");

        compiler.upsert_file(
            "sample.stasis",
            "function helper(seed: f64): i32 { return 1; }\nfunction main(): i32 { return helper(1.0); }\n",
        );
        let index = compiler.index_pass().expect("index pass");
        assert_eq!(index.signature_changed_functions, 1);
        assert_eq!(index.dirty_functions, 2);
        assert!(function_by_name(&compiler, "helper").dirty);
        assert!(function_by_name(&compiler, "main").dirty);
    }

    #[test]
    fn signature_equivalent_formatting_edit_does_not_dirty_or_emit() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "function helper(value: i32): i32 { return value; }\nfunction main(): i32 { return helper(7); }\n",
        );
        compiler
            .compile_with(|_, _, _| Ok(()))
            .expect("initial compile");

        compiler.upsert_file(
            "sample.stasis",
            "function helper( value : i32 ) : i32 { return value; }\nfunction main(): i32 { return helper(7); }\n",
        );
        let index = compiler.index_pass().expect("index pass");
        assert_eq!(index.signature_changed_functions, 0);
        assert_eq!(index.dirty_functions, 0);
        assert!(!function_by_name(&compiler, "helper").dirty);
        assert!(!function_by_name(&compiler, "main").dirty);

        let emit = compiler
            .emit_pass_with(&mut |_, _, _| Ok(()))
            .expect("emit pass");
        assert_eq!(emit.emitted_functions, 0);
    }

    #[test]
    fn emit_pass_runs_only_dirty_functions() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "function helper(): i32 { return 1; }\nfunction main(): i32 { return helper(); }\n",
        );
        compiler
            .compile_with(|_, _, _| Ok(()))
            .expect("initial compile");

        compiler.upsert_file(
            "sample.stasis",
            "function helper(): i32 { return 2; }\nfunction main(): i32 { return helper(); }\n",
        );
        let _ = compiler.index_pass().expect("index pass");

        let mut emitted_names = Vec::new();
        let _ = compiler
            .emit_pass_with(&mut |meta, _, _| {
                emitted_names.push(meta.name.clone());
                Ok(())
            })
            .expect("emit pass");
        assert_eq!(emitted_names, vec!["helper".to_string()]);
    }

    #[test]
    fn emit_pass_failure_keeps_dirty_flags_for_retry() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "function main(): i32 { return helper(); }\nfunction helper(): i32 { return 1; }\n",
        );
        let _ = compiler.index_pass().expect("index pass");

        let error = compiler.emit_pass_with(&mut |meta, _, _| {
            if meta.name == "helper" {
                return Err("forced emit failure".to_string());
            }
            Ok(())
        });
        assert!(error.is_err(), "expected emit failure");
        assert!(function_by_name(&compiler, "main").dirty);
        assert!(function_by_name(&compiler, "helper").dirty);
    }

    #[test]
    fn duplicate_name_across_files_resolves_to_last_indexed_function() {
        let mut compiler = Compiler::new();
        compiler.upsert_file("a.stasis", "function shared(): i32 { return 1; }\n");
        compiler.upsert_file(
            "b.stasis",
            "function shared(): i32 { return 2; }\nfunction main(): i32 { return shared(); }\n",
        );

        let index = compiler.index_pass().expect("index pass");
        assert_eq!(index.parsed_functions, 3);

        let main = function_by_name(&compiler, "main");
        assert_eq!(main.dependencies.len(), 1);
        let callee = compiler
            .functions()
            .iter()
            .find(|function| function.id == main.dependencies[0])
            .expect("resolved canonical identity");
        assert_eq!(callee.name, "shared");
        assert_eq!(callee.file_id, 1);
    }

    #[test]
    fn duplicate_name_lookup_is_deterministic_across_repeated_index_passes() {
        let mut compiler = Compiler::new();
        compiler.upsert_file("a.stasis", "function shared(): i32 { return 1; }\n");
        compiler.upsert_file(
            "b.stasis",
            "function shared(): i32 { return 2; }\nfunction main(): i32 { return shared(); }\n",
        );

        let mut resolved_file_ids = Vec::new();
        for _ in 0..2 {
            let _ = compiler.index_pass().expect("index pass");
            let main = function_by_name(&compiler, "main");
            let callee = compiler
                .functions()
                .iter()
                .find(|function| function.id == main.dependencies[0])
                .expect("resolved canonical identity");
            resolved_file_ids.push(callee.file_id);
        }

        assert_eq!(resolved_file_ids, vec![1_u32, 1_u32]);
    }

    #[test]
    fn signature_change_propagates_dirty_to_fan_out_dependents() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "function helper(seed: f32): i32 { return 1; }\nfunction left(): i32 { return helper(1.0); }\nfunction right(): i32 { return helper(1.0); }\n",
        );
        compiler
            .compile_with(|_, _, _| Ok(()))
            .expect("initial compile");

        compiler.upsert_file(
            "sample.stasis",
            "function helper(seed: f64): i32 { return 1; }\nfunction left(): i32 { return helper(1.0); }\nfunction right(): i32 { return helper(1.0); }\n",
        );
        let index = compiler.index_pass().expect("index pass");
        assert_eq!(index.signature_changed_functions, 1);
        assert_eq!(index.dirty_functions, 3);
        assert!(function_by_name(&compiler, "helper").dirty);
        assert!(function_by_name(&compiler, "left").dirty);
        assert!(function_by_name(&compiler, "right").dirty);
    }

    #[test]
    fn body_change_keeps_fan_out_dependents_clean() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "function helper(): i32 { return 1; }\nfunction left(): i32 { return helper(); }\nfunction right(): i32 { return helper(); }\n",
        );
        compiler
            .compile_with(|_, _, _| Ok(()))
            .expect("initial compile");

        compiler.upsert_file(
            "sample.stasis",
            "function helper(): i32 { return 2; }\nfunction left(): i32 { return helper(); }\nfunction right(): i32 { return helper(); }\n",
        );
        let index = compiler.index_pass().expect("index pass");
        assert_eq!(index.signature_changed_functions, 0);
        assert_eq!(index.dirty_functions, 1);
        assert!(function_by_name(&compiler, "helper").dirty);
        assert!(!function_by_name(&compiler, "left").dirty);
        assert!(!function_by_name(&compiler, "right").dirty);
    }

    #[test]
    fn signature_change_propagates_dirty_through_multi_level_chain() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "function leaf(seed: f32): i32 { return 1; }\nfunction mid(): i32 { return leaf(1.0); }\nfunction top(): i32 { return mid(); }\n",
        );
        compiler
            .compile_with(|_, _, _| Ok(()))
            .expect("initial compile");

        compiler.upsert_file(
            "sample.stasis",
            "function leaf(seed: f64): i32 { return 1; }\nfunction mid(): i32 { return leaf(1.0); }\nfunction top(): i32 { return mid(); }\n",
        );
        let index = compiler.index_pass().expect("index pass");
        assert_eq!(index.signature_changed_functions, 1);
        assert_eq!(index.dirty_functions, 3);
        assert!(function_by_name(&compiler, "leaf").dirty);
        assert!(function_by_name(&compiler, "mid").dirty);
        assert!(function_by_name(&compiler, "top").dirty);
    }

    #[test]
    fn emitted_hir_contains_structured_statements() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            "function add_one(value: i32): i32 { let next = value + 1; return next; }\n",
        );

        let mut statement_counts = Vec::new();
        compiler
            .compile_with(|meta, hir, _| {
                if meta.name == "add_one" {
                    statement_counts.push(hir.statements.len());
                }
                Ok(())
            })
            .expect("compile should succeed");

        assert_eq!(statement_counts, vec![2]);
    }

    #[test]
    fn data_flow_summaries_include_field_subsets_nested_calls_and_loop_bounds() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "sample.stasis",
            r#"
struct Enemy { hp: i32; active: bool; }
struct State { score: i32; enemies: Enemy[4]; }
global state: State;
extern function host_emit(value: i32): void;

function damage_all(): void {
    foreach (let enemy in state.enemies) {
        enemy.damage(1);
    }
}

function damage(enemy: Enemy, amount: i32): void {
    enemy.hp -= amount;
}

function damage_view(enemies: Enemy[4]): void {
    foreach (let enemy in enemies) {
        enemy.damage(1);
    }
}

function damage_all_function_form(): void {
    foreach (let enemy in state.enemies) {
        damage(enemy, 1);
    }
}

function tick(): i32 {
    damage_all();
    damage_all_function_form();
    damage_view(state.enemies);
    for (let i: i32 = 0; i < 3; i += 1) {
        state.score += state.enemies[i].hp;
    }
    let score_f32: f32 = i32_to_f32(state.score);
    host_emit(state.score);
    return state.score;
}
"#,
        );

        compiler.index_pass().expect("index pass");
        let summaries = compiler.function_data_flow_summaries();
        let tick = summaries
            .iter()
            .find(|summary| summary.function == "tick")
            .expect("tick summary");

        assert_eq!(
            tick.schema_version,
            crate::data_flow::FUNCTION_DATA_FLOW_SCHEMA_VERSION
        );
        assert_eq!(
            tick.direct.calls,
            vec!["damage_all", "damage_all_function_form", "damage_view"]
        );
        assert_eq!(tick.direct.host_calls, vec!["host_emit"]);
        assert_eq!(
            tick.direct.host_effects,
            vec![crate::data_flow::FunctionHostEffect {
                function: "host_emit".to_string(),
                capability: "unknown".to_string(),
            }]
        );
        assert_eq!(
            tick.direct.reads,
            vec!["state.enemies[*].hp", "state.score"]
        );
        assert_eq!(tick.direct.writes, vec!["state.score"]);
        assert_eq!(tick.direct.bounded_iterations[0].max_iterations, Some(3));
        assert_eq!(
            tick.aggregate.writes,
            vec!["state.enemies[*].hp", "state.score"]
        );
        assert!(tick.aggregate.calls.contains(&"damage_all".to_string()));
        assert!(tick
            .aggregate
            .reads
            .contains(&"state.enemies.max_length".to_string()));
        assert!(!tick
            .aggregate
            .reads
            .contains(&"state.enemies.length".to_string()));
        let damage = summaries
            .iter()
            .find(|summary| summary.function == "damage")
            .expect("damage summary");
        assert_eq!(damage.direct.parameter_reads, vec!["enemy.hp"]);
        assert_eq!(damage.direct.parameter_writes, vec!["enemy.hp"]);
        let damage_view = summaries
            .iter()
            .find(|summary| summary.function == "damage_view")
            .expect("parameter foreach summary");
        assert_eq!(damage_view.direct.bounded_iterations[0].bound, "enemies");
        assert_eq!(
            damage_view.direct.bounded_iterations[0].reads,
            vec!["enemies.max_length"]
        );
        assert_eq!(
            damage_view.direct.bounded_iterations[0].max_iterations,
            Some(4)
        );
        assert_eq!(
            damage_view.aggregate.parameter_writes,
            vec!["enemies[*].hp"]
        );
        assert!(tick.aggregate.bounded_iterations.iter().any(|iteration| {
            iteration.bound == "state.enemies" && iteration.max_iterations == Some(4)
        }));
        for name in ["damage_all", "damage_all_function_form"] {
            let summary = summaries
                .iter()
                .find(|summary| summary.function == name)
                .expect("nested caller summary");
            assert_eq!(summary.aggregate.writes, vec!["state.enemies[*].hp"]);
            assert!(!summary
                .direct
                .reads
                .contains(&"state.enemies[*]".to_string()));
        }
    }

    #[test]
    fn data_flow_does_not_claim_a_bound_when_the_loop_body_writes_its_index() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "loop.stasis",
            r#"
function tick(): i32 {
    for (let i: i32 = 0; i < 3; i += 1) {
        i -= 1;
    }
    return 0;
}
"#,
        );

        compiler.index_pass().expect("index pass");
        let tick = compiler
            .function_data_flow_summaries()
            .iter()
            .find(|summary| summary.function == "tick")
            .expect("tick summary");
        assert_eq!(tick.direct.bounded_iterations[0].max_iterations, None);
    }

    #[test]
    fn data_flow_resolves_receiver_overloads_before_aggregating_effects() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "overloads.stasis",
            r#"
struct Enemy { hp: i32; }
struct Player { score: i32; }
struct State { enemy: Enemy; player: Player; }
global state: State;

function touch(enemy: Enemy): void { enemy.hp += 1; }
function touch(player: Player): void { player.score += 1; }

function @effects(state) tick(): i32 {
    touch(state.enemy);
    touch(state.player);
    return 0;
}
"#,
        );

        compiler.index_pass().expect("index pass");
        let tick = compiler
            .function_data_flow_summaries()
            .iter()
            .find(|summary| summary.function == "tick")
            .expect("tick summary");
        assert_eq!(
            tick.aggregate.writes,
            vec!["state.enemy.hp", "state.player.score"]
        );
    }

    #[test]
    fn effect_contracts_follow_imported_calls() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "helper.stasis",
            "function update(value: State): void { value.score += 1; }",
        );
        compiler.upsert_file(
            "main.stasis",
            "import \"helper.stasis\"; struct State { score: i32; } global state: State; function @effects(state) tick(): i32 { update(state); return state.score; }",
        );
        compiler.check().expect("imported alias write is contained");
    }

    #[test]
    fn effect_contracts_enforce_transitive_alias_aware_global_regions() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            r#"
struct Enemy { hp: i32; }
struct State { enemies: Enemy[2]; player: Enemy; score: i32; }
global state: State;
function damage(enemy: Enemy): void { enemy.hp -= 1; }
function damage_enemies(): void { state.enemies[0].hp = 2; state.enemies[0].damage(); }
function @effects(state.enemies) tick(): void { damage_enemies(); }
"#,
        );
        compiler.check().expect("contained alias write is allowed");

        compiler.upsert_file(
            "effects.stasis",
            r#"
struct Enemy { hp: i32; }
struct State { enemies: Enemy[2]; player: Enemy; score: i32; }
global state: State;
function damage(enemy: Enemy): void { enemy.hp -= 1; }
function damage_enemies(): void { state.player.damage(); }
function @effects(state.enemies) tick(): void { damage_enemies(); }
"#,
        );
        let error = compiler.check().expect_err("neighboring region must fail");
        let message = compile_error_message(&error);
        assert!(message.contains("state.player.hp"), "{message}");
        assert!(
            message.contains("tick -> damage_enemies -> damage"),
            "{message}"
        );
        let diagnostic = compiler.last_source_diagnostic().unwrap();
        assert_eq!(diagnostic.symbol, "tick");
        assert!(diagnostic.message.contains("originating operation"));
    }

    #[test]
    fn effect_contracts_compose_regions_and_host_capabilities() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            r#"
struct State { enemies: i32[2]; projectiles: i32[2]; score: i32; }
global state: State;
extern function @effects(graphics) draw(value: i32): void;
extern function @effects(audio) play(): void;
function render_helpers(): void { draw(state.score); }
function @effects(state.enemies, state.projectiles, graphics) simulate(): void {
    state.enemies[0] += 1;
    state.projectiles[1] += 1;
    render_helpers();
}
"#,
        );
        compiler
            .check()
            .expect("declared regions and graphics pass");

        compiler.upsert_file(
            "effects.stasis",
            r#"
struct State { score: i32; }
global state: State;
extern function @effects(graphics) draw(value: i32): void;
extern function @effects(audio) play(): void;
function helper(): void { play(); }
function @effects(graphics) render(): void { draw(state.score); helper(); }
"#,
        );
        let error = compiler.check().expect_err("audio is not graphics");
        let message = compile_error_message(&error);
        assert!(message.contains("host effect 'audio'"), "{message}");
        assert!(message.contains("render -> helper"), "{message}");
    }

    #[test]
    fn effect_contracts_follow_overloads_called_with_string_literals() {
        // Both overloads stay reachable, so the literal alone cannot pick one;
        // the receiver's type does, and the call is Stasis code, not a host effect.
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            r#"
struct Batch { count: i32; }
struct State { label: ascii[16]; batch: Batch; }
global state: State;
function append(dst: ascii[], src: ascii[]): i32 { dst[0] = src[0]; return 1; }
function append(self: Batch, value: i32): bool { self.count += value; return true; }
function @effects(state.label, state.batch) tick(): i32 { state.label.append("Wave "); state.batch.append(1); return 0; }
"#,
        );
        compiler
            .check()
            .expect("overloaded Stasis call with a literal has no host effect");
    }

    #[test]
    fn effect_contracts_follow_imported_overloads_called_with_string_literals() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "text.stasis",
            r#"
struct Batch { count: i32; }
function append(dst: ascii[], src: ascii[]): i32 { dst[0] = src[0]; return 1; }
function append(self: Batch, value: i32): bool { self.count += value; return true; }
"#,
        );
        compiler.upsert_file(
            "main.stasis",
            r#"
import "text.stasis";
struct State { label: ascii[16]; batch: Batch; }
global state: State;
function hud_update(): void { state.label.append("Wave "); state.batch.append(1); }
function @effects(state.label, state.batch) tick(): i32 { hud_update(); return 0; }
"#,
        );
        compiler
            .check()
            .expect("imported overloaded call with a literal has no host effect");
    }

    #[test]
    fn effect_contracts_resolve_literal_overloads_before_semantic_validation_reaches_them() {
        // A type error in `broken` stops semantic validation before it resolves
        // `hud_update`'s calls. Contracts are still judged, so the analysis must
        // pick the ascii overload from the receiver; then the real error shows.
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            r#"
struct Batch { count: i32; }
struct State { label: ascii[16]; batch: Batch; }
global state: State;
function append(dst: ascii[], src: ascii[]): i32 { dst[0] = src[0]; return 1; }
function append(self: Batch, value: i32): bool { self.count += value; return true; }
function broken(): void { let flag: i32 = true; }
function hud_update(): void { state.label.append("Wave "); state.batch.append(1); }
function @effects(state.label, state.batch) tick(): i32 { broken(); hud_update(); return 0; }
"#,
        );
        let error = compiler.check().expect_err("broken must fail");
        let message = compile_error_message(&error);
        assert!(!message.contains("effect contract"), "{message}");
    }

    #[test]
    fn effect_contract_diagnostic_follows_the_rejected_effect_branch() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            r#"
global allowed: i32;
global first: i32;
global second: i32;
function write_second(): void { second += 1; }
function write_first(): void { first += 1; }
function @effects(allowed) tick(): void { write_second(); write_first(); }
"#,
        );
        let error = compiler.check().expect_err("first is the sorted violation");
        let message = compile_error_message(&error);
        assert!(message.contains("rejects write 'first'"), "{message}");
        assert!(message.contains("tick -> write_first"), "{message}");
        assert!(!message.contains("write_second"), "{message}");
    }

    #[test]
    fn effect_contracts_propagate_generic_view_helper_writes() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            r#"
global allowed: ascii[8];
global forbidden: ascii[8];
function clear(value: ascii[]): void { value[0] = 0; }
function @effects(allowed) tick(): void { clear(forbidden); }
"#,
        );
        let error = compiler
            .check()
            .expect_err("generic view helper write must reach the boundary");
        let message = compile_error_message(&error);
        assert!(message.contains("forbidden[*]"), "{message}");
        assert!(message.contains("tick -> clear"), "{message}");
    }

    #[test]
    fn effect_contracts_reject_unknown_externs_and_unknown_global_regions() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            "extern function mystery(): void; function @effects(graphics) render(): void { mystery(); }",
        );
        let error = compiler
            .check()
            .expect_err("unknown extern is conservative");
        assert!(compile_error_message(&error).contains("host effect 'unknown'"));

        compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            "extern function @effects(graphics) host(value: i32): void; extern function @effects(audio) host(value: f32): void; function @effects(graphics) render(): void { host(1); }",
        );
        let error = compiler
            .check()
            .expect_err("same-name extern overload effects must not overwrite");
        assert!(
            compile_error_message(&error).contains("must declare identical @effects metadata"),
            "{}",
            compile_error_message(&error)
        );

        compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            "struct State { value: i32; } global state: State; extern function @effects(audio) collide(value: f32): void; function collide(value: i32): void { state.value += value; } function @effects(state) tick(): void { collide(missing()); }",
        );
        let error = compiler
            .check()
            .expect_err("ambiguous same-name host effects must remain conservative");
        let message = compile_error_message(&error);
        assert!(message.contains("host effect 'audio'"), "{message}");
        assert!(message.contains("from 'collide'"), "{message}");

        compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            "function @effects() render(): void { missing(); }",
        );
        let error = compiler
            .check()
            .expect_err("unresolved calls cannot pass a restricted boundary");
        let message = compile_error_message(&error);
        assert!(message.contains("host effect 'unknown'"), "{message}");
        assert!(message.contains("from 'missing'"), "{message}");

        compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            "function @effects(state) tick(): void { return; }",
        );
        let error = compiler
            .check()
            .expect_err("literal state global must exist");
        assert!(compile_error_message(&error).contains("unknown global region 'state'"));

        compiler.upsert_file(
            "effects.stasis",
            "struct State { score: i32; } global state: State; function @effects(state.missing) tick(): void { return; }",
        );
        let error = compiler.check().expect_err("named region field must exist");
        assert!(compile_error_message(&error).contains("state.missing"));

        compiler.upsert_file(
            "effects.stasis",
            "global gfx_cmd_i32: i32[2]; function @effects(graphics) render(): void { gfx_cmd_i32[0] = 1; }",
        );
        let error = compiler
            .check()
            .expect_err("application globals cannot impersonate command buffers");
        assert!(compile_error_message(&error).contains("graphics internal identifier"));

        compiler = Compiler::new();
        compiler.upsert_file(
            "vendor/stasis/stdlib/internal/host_window_request.stasis",
            "global host_req_flags: i32; function request_window(): void { host_req_flags = 1; }",
        );
        compiler.upsert_file(
            "effects.stasis",
            "import \"vendor/stasis/stdlib/internal/host_window_request.stasis\"; function @effects(platform) tick(): void { request_window(); }",
        );
        compiler
            .check()
            .expect("platform owns the stdlib window-request mailbox");

        compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            "global host_req_flags: i32; function @effects(platform) tick(): void { host_req_flags = 1; }",
        );
        let error = compiler
            .check()
            .expect_err("application globals cannot impersonate platform mailboxes");
        assert!(compile_error_message(&error).contains("host_req_flags"));

        compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            "struct State { value: i32; } global state: State; function @effects(state) mutate(value: State): void { value.value += 1; }",
        );
        let error = compiler
            .check()
            .expect_err("unbound parameter provenance is conservative");
        assert!(compile_error_message(&error).contains("not proven"));
    }

    #[test]
    fn effect_contract_rechecks_when_only_a_deep_callee_changes() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            "struct State { value: i32; } global state: State; function leaf(): void { return; } function middle(): void { leaf(); } function @effects() render(): void { middle(); }",
        );
        compiler.check().expect("initial pure tree");
        compiler.upsert_file(
            "effects.stasis",
            "struct State { value: i32; } global state: State; function leaf(): void { state.value += 1; } function middle(): void { leaf(); } function @effects() render(): void { middle(); }",
        );
        let error = compiler
            .check()
            .expect_err("deep effect invalidates aggregate");
        let message = compile_error_message(&error);
        assert!(message.contains("state.value"), "{message}");
        assert!(message.contains("render -> middle -> leaf"), "{message}");
    }

    #[test]
    fn effect_contract_only_edit_reuses_statements_and_runtime_identity() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            "struct State { value: i32; } global state: State; function @effects(state) tick(): void { state.value += 1; }",
        );
        compiler.index_pass().expect("initial allowed contract");
        let signature = function_by_name(&compiler, "tick").signature_hash;
        let parses = compiler.statement_parse_count;

        compiler.upsert_file(
            "effects.stasis",
            "struct State { value: i32; } global state: State; function @effects() tick(): void { state.value += 1; }",
        );
        compiler
            .index_pass()
            .expect_err("narrowed contract revalidates cached body");
        assert_eq!(compiler.statement_parse_count, parses);
        assert_eq!(
            function_by_name(&compiler, "tick").signature_hash,
            signature
        );
        assert!(!function_by_name(&compiler, "tick").dirty);
    }

    #[test]
    fn on_code_swap_contract_names_state_and_rejection_capability() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "effects.stasis",
            "struct State { swaps: i32; } global state: State; extern function @effects(code_swap) reject_code_swap(): void; function @effects(state, code_swap) on_code_swap(): void { state.swaps += 1; reject_code_swap(); }",
        );
        compiler.check().expect("explicit swap effects are allowed");
    }

    #[test]
    fn check_rejects_array_length_across_statement_forms() {
        for body in [
            "return values.length;",
            "values.length = 2; return 0;",
            "values.length += 1; return 0;",
            "values.length.from_f32(2.0); return 0;",
            "let size: i32 = 1 + values.length; return size;",
            "if (values.length > 0) { return 1; } return 0;",
            "return consume(values.length);",
        ] {
            for parameter in ["", "values: i32[]", "values: i32[4]"] {
                let mut compiler = Compiler::new();
                compiler.upsert_file("length.stasis", &format!(
                    "global values: i32[4]; function consume(n: i32): i32 {{ return n; }} function main(): i32 {{ return 0; }} function unused({parameter}): i32 {{ {body} }}"
                ));
                let error = compiler
                    .check()
                    .expect_err("array length must fail shared checking");
                assert!(
                    format!("{error:?}").contains("array property 'values.length' is unavailable"),
                    "{body}: {error:?}"
                );
                let diagnostic = compiler
                    .last_source_diagnostic()
                    .expect("source diagnostic");
                assert_eq!(diagnostic.symbol, "unused");
                assert!(diagnostic.message.contains("values.max_length"));
            }
        }
    }

    #[test]
    fn check_rejects_nested_array_length_properties() {
        for source in [
            "const CAP: i32 = 4; global values: i32[CAP]; function main(): i32 { return values.length; }",
            "struct State { values: i32[4]; } global state: State; function main(): i32 { state.values.length.from_f32(2.0); return 0; }",
            "struct State { values: i32[4]; } function unused(state: State): i32 { return state.values.length; } function main(): i32 { return 0; }",
            "struct State { values: i32[4]; } global states: State[2]; function main(): i32 { return states[0].values.length; }",
            "struct State { values: i32[4]; } global states: State[2]; function main(): i32 { states[0].values.length.from_f32(2.0); return 0; }",
            "struct State { values: i32[4]; } global states: State[2]; function main(): i32 { foreach (let state in states) { return state.values.length; } return 0; }",
        ] {
            let mut compiler = Compiler::new();
            compiler.upsert_file("length.stasis", source);
            let error = compiler.check().expect_err("nested array length must fail");
            assert!(
                format!("{error:?}").contains(".max_length' for declared capacity"),
                "{source}: {error:?}"
            );
        }
    }

    #[test]
    fn check_preserves_supported_length_properties() {
        let mut compiler = Compiler::new();
        compiler.upsert_file("length.stasis", "struct Counter { length: i32; } global values: i32[4]; global text: ascii[8]; function size(values: Counter): i32 { values.length.from_f32(2.0); return values.length; } function main(): i32 { text.length = 2; return text.length + values.max_length; }");
        compiler
            .check()
            .expect("strings and struct fields retain length");
    }

    #[test]
    fn check_reports_errors_in_functions_unreachable_from_runtime_roots() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "dead.stasis",
            r#"
function main(): i32 { return 0; }
function unreachable(): i32 { while (true) { return 1; } }
"#,
        );

        compiler
            .check()
            .expect_err("full check must analyze dead code");
        let diagnostic = compiler
            .last_source_diagnostic()
            .expect("structured unreachable-function diagnostic");
        assert_eq!(diagnostic.path, "dead.stasis");
        assert_eq!(diagnostic.symbol, "unreachable");
        assert!(diagnostic.message.contains("while"));
    }

    #[test]
    fn function_diagnostics_map_expanded_offsets_back_to_original_source() {
        let source = r#"
struct Box<N: i32> { value: i32; }
function score(self: Box<N>): i32 { return self.value + N; }
global box: Box<4>;
function main(): i32 { return score(box); }
function broken(): i32 { while (true) { return 1; } }
"#;
        let mut compiler = Compiler::new();
        compiler.upsert_file("main.stasis", source);

        compiler
            .check()
            .expect_err("the invalid ordinary function must fail after expansion");
        let diagnostic = compiler
            .last_source_diagnostic()
            .expect("structured function diagnostic");

        assert_eq!(diagnostic.symbol, "broken");
        assert_eq!(
            &source[diagnostic.start..diagnostic.end],
            "{ while (true) { return 1; } }"
        );
    }

    #[test]
    fn function_diagnostics_map_annotated_body_after_generic_declaration() {
        let source = r#"
struct Box<N: i32> { value: i32; }
global box: Box<4>;
function @internal broken(): i32 { while (true) { return 1; } }
function main(): i32 { return 0; }
"#;
        let mut compiler = Compiler::new();
        compiler.upsert_file("annotated.stasis", source);

        compiler
            .check()
            .expect_err("the annotated function must fail after expansion");
        let diagnostic = compiler
            .last_source_diagnostic()
            .expect("structured annotated-function diagnostic");

        assert_eq!(diagnostic.symbol, "broken");
        assert_eq!(
            &source[diagnostic.start..diagnostic.end],
            "{ while (true) { return 1; } }"
        );
    }

    #[test]
    fn function_diagnostics_map_the_matching_annotated_overload() {
        let source = r#"
struct Box<N: i32> { value: i32; }
global box: Box<4>;
function @internal overload(value: i32): i32 { return value; }
function @internal overload(value: f32): f32 { return true; }
function main(): i32 { return 0; }
"#;
        let mut compiler = Compiler::new();
        compiler.upsert_file("overloaded.stasis", source);

        compiler
            .check()
            .expect_err("the f32 overload must fail type checking");
        let diagnostic = compiler
            .last_source_diagnostic()
            .expect("structured overload diagnostic");

        assert_eq!(diagnostic.symbol, "overload");
        assert_eq!(
            &source[diagnostic.start..diagnostic.end],
            "{ return true; }"
        );
    }

    #[test]
    fn specialization_diagnostics_map_value_substitution_back_to_template_body() {
        let source = r#"
struct Box<N: i32> { value: i32; }
global box: Box<4>;
function invalid(box: Box<N>): bool {
    let wrong: bool = N;
    return wrong;
}
function main(): i32 { invalid(box); return 0; }
"#;
        let mut compiler = Compiler::new();
        compiler.upsert_file("specialized.stasis", source);

        compiler
            .check()
            .expect_err("the materialized value substitution must fail type checking");
        let diagnostic = compiler
            .last_source_diagnostic()
            .expect("specialization body diagnostic");

        assert!(diagnostic.end > diagnostic.start);
        assert_eq!(
            &source[diagnostic.start..diagnostic.end],
            "{\n    let wrong: bool = N;\n    return wrong;\n}"
        );
    }

    #[test]
    fn effect_diagnostics_map_the_matching_annotated_overload() {
        let source = r#"
struct Box<N: i32> { value: i32; }
global box: Box<4>;
global allowed: i32;
global forbidden: i32;
function @effects(allowed) overload(value: i32): void { allowed += value; }
function @effects(allowed) overload(value: f32): void { forbidden += 1; }
function main(): i32 { return 0; }
"#;
        let mut compiler = Compiler::new();
        compiler.upsert_file("effects_overloaded.stasis", source);

        compiler
            .check()
            .expect_err("the f32 overload must violate its effect contract");
        let diagnostic = compiler
            .last_source_diagnostic()
            .expect("structured effect diagnostic");

        assert_eq!(diagnostic.symbol, "overload");
        assert_eq!(
            &source[diagnostic.start..diagnostic.end],
            "function @effects(allowed) overload(value: f32): void "
        );
    }

    #[test]
    fn check_type_checks_functions_unreachable_from_runtime_roots() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "dead.stasis",
            r#"
function main(): i32 { return 0; }
function unfinished(): i32 { let value: i32 = true; return value; }
"#,
        );

        let error = compiler
            .check()
            .expect_err("unreachable body must be type checked");
        assert!(format!("{error:?}").contains("expected i32 expression but found bool"));
        let diagnostic = compiler
            .last_source_diagnostic()
            .expect("structured unreachable-function diagnostic");
        assert_eq!(diagnostic.symbol, "unfinished");
    }

    #[test]
    fn check_validates_control_flow_in_functions_unreachable_from_runtime_roots() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "dead.stasis",
            r#"
function main(): i32 { return 0; }
function unfinished(): void { continue; }
"#,
        );

        let error = compiler
            .check()
            .expect_err("unreachable body must validate loop control");
        assert!(format!("{error:?}").contains("only valid inside loops"));
        let diagnostic = compiler
            .last_source_diagnostic()
            .expect("structured unreachable-function diagnostic");
        assert_eq!(diagnostic.symbol, "unfinished");
    }

    #[test]
    fn body_parse_failure_is_typed_parse_diagnostic_with_function_context() {
        let mut compiler = Compiler::new();
        let source = "function main(): void { let broken = ; }\n";
        compiler.upsert_file("body_parse.stasis", source);

        compiler
            .check()
            .expect_err("malformed body statement must fail parsing");
        let diagnostic = compiler
            .last_source_diagnostic()
            .expect("body parse diagnostic");
        assert_eq!(diagnostic.code, crate::SourceDiagnosticCode::Parse);
        assert_eq!(diagnostic.path, "body_parse.stasis");
        assert_eq!(diagnostic.symbol, "main");
        assert_eq!(
            &source[diagnostic.start..diagnostic.end],
            "{ let broken = ; }"
        );
        assert!(diagnostic.message.contains("expression"));
    }

    #[test]
    fn check_distinguishes_typed_defaults_from_explicit_initializers() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "defaults.stasis",
            r#"
struct Enemy { hp: i32; }
function main(): i32 { return 0; }
function prepare_enemy(): void { let enemy: Enemy; return; }
"#,
        );
        compiler.check().expect("typed default should be valid");

        compiler.upsert_file(
            "defaults.stasis",
            r#"
struct Enemy { hp: i32; }
function main(): i32 { return 0; }
function prepare_enemy(): void { let enemy: Enemy = 0.0; return; }
"#,
        );
        let error = compiler
            .check()
            .expect_err("explicit float initializer should remain invalid");
        assert!(format!("{error:?}").contains("expected Enemy expression but found f32"));
    }

    #[test]
    fn check_rejects_field_defaults_with_a_source_located_type_error() {
        let mut compiler = Compiler::new();
        let source = "struct Settings { score: i32 = true; }\nglobal settings: Settings;\nfunction main(): i32 { return settings.score; }\n";
        compiler.upsert_file("field_default_type.stasis", source);

        let error = compiler
            .check()
            .expect_err("an i32 field must reject a bool field default");
        assert!(format!("{error:?}").contains("field default"));
        let diagnostic = compiler
            .last_source_diagnostic()
            .expect("field default should have a source diagnostic");
        assert_eq!(diagnostic.path, "field_default_type.stasis");
        assert_eq!(
            &source[diagnostic.start..diagnostic.end],
            "true",
            "diagnostic should point at the invalid initializer expression"
        );
    }

    #[test]
    fn field_defaults_require_an_allocated_scalar_or_soa_lane() {
        let source = "struct Cell { hp: i32 = 7; }\nstruct Actor { cells: Cell[2]; }\nglobal actors: Actor[2];\nfunction main(): i32 { return 0; }\n";

        let mut unused = Compiler::new();
        unused.upsert_file(
            "unsupported_nested_default.stasis",
            source.replace("global actors: Actor[2];\n", ""),
        );
        unused
            .check()
            .expect("a default on an uninstantiated type does not allocate state");

        let mut compiler = Compiler::new();
        compiler.upsert_file("unsupported_nested_default.stasis", source);
        let error = compiler
            .check()
            .expect_err("an unrepresented nested SoA default must be rejected");
        assert!(format!("{error:?}").contains("actors.cells.hp"));
        assert!(format!("{error:?}").contains("owning collection 'actors'"));
        let diagnostic = compiler
            .last_source_diagnostic()
            .expect("unsupported default should have a source diagnostic");
        assert_eq!(diagnostic.path, "unsupported_nested_default.stasis");
        assert_eq!(
            &source[diagnostic.start..diagnostic.end],
            "7",
            "diagnostic should point at the unsupported default expression"
        );

        let mut jit = crate::backend::jit::JitProcess::new();
        jit.set_required_emit_roots(&["main".to_string()]);
        jit.upsert_file("unsupported_nested_default.stasis", source);
        let backend_error = jit
            .compile()
            .expect_err("backend compile must reject the same unallocated default");
        assert!(format!("{backend_error:?}").contains("actors.cells.hp"));
    }

    #[test]
    fn data_flow_rebuilds_when_fixed_capacity_metadata_changes() {
        let mut compiler = Compiler::new();
        for capacity in [4, 8] {
            compiler.upsert_file(
                "capacity.stasis",
                format!(
                    "struct Enemy {{ hp: i32; }}\nstruct State {{ enemies: Enemy[{capacity}]; }}\nglobal state: State;\nfunction tick(): i32 {{ foreach (let enemy in state.enemies) {{ enemy.hp += 1; }} return 0; }}\n"
                ),
            );
            compiler.index_pass().expect("index pass");
            let tick = compiler
                .function_data_flow_summaries()
                .iter()
                .find(|summary| summary.function == "tick")
                .expect("tick summary");
            assert_eq!(
                tick.direct.bounded_iterations[0].max_iterations,
                Some(capacity)
            );
        }
    }

    #[test]
    fn data_flow_aggregates_every_member_of_a_mutual_call_cycle() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "cycle.stasis",
            r#"
struct State { left: i32; right: i32; }
global state: State;
function left(view: State): void { view.left += 1; right(view); }
function right(view: State): void { view.right += 1; left(view); }
function @effects(state) tick(): i32 { left(state); return 0; }
"#,
        );

        compiler.index_pass().expect("index pass");
        for name in ["left", "right"] {
            let summary = compiler
                .function_data_flow_summaries()
                .iter()
                .find(|summary| summary.function == name)
                .expect("cycle summary");
            assert_eq!(
                summary.aggregate.parameter_writes,
                vec!["view.left", "view.right"]
            );
        }
        let tick = compiler
            .function_data_flow_summaries()
            .iter()
            .find(|summary| summary.function == "tick")
            .expect("tick summary");
        assert_eq!(tick.aggregate.writes, vec!["state.left", "state.right"]);
    }

    #[test]
    fn local_and_parameter_types_shadow_same_named_globals_in_data_flow_validation() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "shadowing.stasis",
            r#"
global value: i32[2];
global float_values: f32[2];

function parameter_value(value: f32[2]): f32 {
    value[0] = 1.0;
    return value[0] + 1.0;
}

function local_value(): f32 {
    let value: f32[2];
    value[0] = 1.0;
    return value[0];
}

function global_value(): i32 {
    return value[0];
}

function main(): i32 {
    return global_value() + f32_to_i32(parameter_value(float_values) + local_value());
}
"#,
        );

        compiler
            .check()
            .expect("locals and parameters must shadow same-named globals");
    }

    #[test]
    fn data_flow_resolves_overloads_with_nested_intrinsic_arguments() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "nested_overload.stasis",
            r#"
struct State { integer: i32; float: i32; }
global state: State;
function choose(value: i32): void { state.integer += value; }
function choose(value: f32): void { state.float += 1; }
function tick(): i32 { choose(i32_to_f32(state.integer)); return 0; }
"#,
        );

        compiler.index_pass().expect("index pass");
        let tick = compiler
            .function_data_flow_summaries()
            .iter()
            .find(|summary| summary.function == "tick")
            .expect("tick summary");
        assert!(tick.aggregate.writes.contains(&"state.float".to_string()));
        assert!(!tick.aggregate.writes.contains(&"state.integer".to_string()));
    }

    #[test]
    fn data_flow_rebuilds_when_only_a_resolved_call_site_changes() {
        let mut compiler = Compiler::new();
        for (argument, expected) in [
            ("state.enemy", "state.enemy.hp"),
            ("state.pilot", "state.pilot.score"),
        ] {
            compiler.upsert_file(
                "call_site.stasis",
                format!(
                    "struct Enemy {{ hp: i32; }}\nstruct Player {{ score: i32; }}\nstruct State {{ enemy: Enemy; pilot: Player; }}\nglobal state: State;\nfunction touch(value: Enemy): void {{ value.hp += 1; }}\nfunction touch(value: Player): void {{ value.score += 1; }}\nfunction tick(): i32 {{ touch({argument}); return 0; }}\n"
                ),
            );
            compiler.index_pass().expect("index pass");
            let tick = compiler
                .function_data_flow_summaries()
                .iter()
                .find(|summary| summary.function == "tick")
                .expect("tick summary");
            assert_eq!(tick.aggregate.writes, vec![expected]);
        }
    }

    #[test]
    fn data_flow_resolves_overloads_with_nested_fixed32_intrinsics() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "fixed32_overload.stasis",
            r#"
struct State { integer: i32; float: i32; }
global state: State;
function choose(value: i32): void { state.integer += value; }
function choose(value: f32): void { state.float += 1; }
function tick(): i32 { choose(fixed32_mul(1, 2)); return 0; }
"#,
        );

        compiler.index_pass().expect("index pass");
        let tick = compiler
            .function_data_flow_summaries()
            .iter()
            .find(|summary| summary.function == "tick")
            .expect("tick summary");
        assert!(tick.aggregate.writes.contains(&"state.integer".to_string()));
        assert!(!tick.aggregate.writes.contains(&"state.float".to_string()));
    }

    #[test]
    fn data_flow_fast_reuse_distinguishes_nested_call_grouping() {
        let mut compiler = Compiler::new();
        for (expression, expected, rejected) in [
            ("outer(inner(1), 2)", "left", "right"),
            ("outer(inner(1, 2))", "right", "left"),
        ] {
            compiler.upsert_file(
                "grouping.stasis",
                format!(
                    "function left(): void {{ return; }}\nfunction right(): void {{ return; }}\nfunction inner(a: i32): i32 {{ return a; }}\nfunction inner(a: i32, b: i32): i32 {{ return b; }}\nfunction outer(a: i32, b: i32): void {{ left(); }}\nfunction outer(a: i32): void {{ right(); }}\nfunction tick(): i32 {{ {expression}; return 0; }}\n"
                ),
            );
            compiler.index_pass().expect("index pass");
            let tick = compiler
                .function_data_flow_summaries()
                .iter()
                .find(|summary| summary.function == "tick")
                .expect("tick summary");
            assert!(tick.aggregate.calls.contains(&expected.to_string()));
            assert!(!tick.aggregate.calls.contains(&rejected.to_string()));
        }
    }

    #[test]
    fn source_items_preserve_annotation_and_same_line_definition_ranges() {
        let source = "@tick_budget_us(100) function tick(): i32 { return 0; } function helper(): i32 { return 1; } struct State { score: i32; }";
        let functions = source_function_items([("sample.stasis".to_string(), source.to_string())])
            .expect("source functions");
        assert_eq!(
            functions
                .iter()
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>(),
            ["tick", "helper"]
        );
        let tick = functions
            .iter()
            .find(|item| item.name == "tick")
            .expect("tick");
        assert_eq!(
            &source[tick.signature_range.start as usize..tick.signature_range.end as usize],
            "@tick_budget_us(100) function tick(): i32 "
        );
        let structs = source_struct_items(source, "sample.stasis").expect("source structs");
        assert_eq!(structs.len(), 1);
        assert_eq!(
            &source[structs[0].definition_range.start as usize
                ..structs[0].definition_range.end as usize],
            "struct State { score: i32; }"
        );
    }

    #[test]
    fn canonical_function_identity_survives_body_edits_and_declaration_reordering() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "src/main.stasis",
            "function helper(): i32 { return 1; } function main(): i32 { return helper(); }",
        );
        compiler.index_pass().expect("initial index");
        let initial: HashMap<_, _> = compiler
            .functions()
            .iter()
            .map(|function| {
                (
                    function.name.clone(),
                    (function.symbol_id.clone(), function.id),
                )
            })
            .collect();

        compiler.upsert_file(
            "src/main.stasis",
            "function main(): i32 { return helper(); } function inserted(): i32 { return 9; } function helper(): i32 { return 2; }",
        );
        compiler.index_pass().expect("edited index");
        for name in ["helper", "main"] {
            let current = compiler
                .functions()
                .iter()
                .find(|function| function.name == name)
                .expect("retained declaration");
            assert_eq!(&(current.symbol_id.clone(), current.id), &initial[name]);
        }
    }

    #[test]
    fn identity_and_signature_compatibility_are_separate_contracts() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "api.stasis",
            "function value(input: i32): i32 { return input; }",
        );
        compiler.index_pass().expect("initial index");
        let initial = compiler.functions()[0].clone();

        compiler.upsert_file(
            "api.stasis",
            "function value(input: i32): f32 { return i32_to_f32(input); }",
        );
        compiler.index_pass().expect("return edit index");
        let return_edit = compiler.functions()[0].clone();
        assert_eq!(
            return_edit.id, initial.id,
            "return edits retain declaration identity"
        );
        assert_ne!(return_edit.signature_hash, initial.signature_hash);

        compiler.upsert_file(
            "api.stasis",
            "function value(input: f32): f32 { return input; }",
        );
        compiler.index_pass().expect("parameter edit index");
        assert_ne!(
            compiler.functions()[0].id,
            initial.id,
            "overload-selection edits replace identity"
        );
    }

    #[test]
    fn canonical_ids_distinguish_overloads_receivers_files_and_file_order() {
        let files = [
            (
                "src/a.stasis",
                "function act(self: Player): i32 { return 1; } function pick(value: i32): i32 { return value; }",
            ),
            (
                "src/b.stasis",
                "function act(self: Enemy): i32 { return 2; } function pick(value: f32): f32 { return value; }",
            ),
        ];
        let mut left = Compiler::new();
        for (path, source) in files {
            left.upsert_file(path, source);
        }
        left.index_pass().expect("left index");
        let mut right = Compiler::new();
        for (path, source) in files.into_iter().rev() {
            right.upsert_file(path, source);
        }
        right.index_pass().expect("right index");
        let left_ids: BTreeSet<_> = left
            .functions()
            .iter()
            .map(|function| function.id)
            .collect();
        let right_ids: BTreeSet<_> = right
            .functions()
            .iter()
            .map(|function| function.id)
            .collect();
        assert_eq!(left_ids, right_ids);
        assert_eq!(
            left_ids.len(),
            4,
            "no overload, receiver, or file collision"
        );
    }

    #[test]
    fn module_context_reports_ambiguous_bare_calls_with_source_span() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "import \"one.stasis\"; import \"two.stasis\"; function main(): i32 { return one.value() + value(); }",
        );
        compiler.upsert_file("one.stasis", "function value(): i32 { return 1; }");
        compiler.upsert_file("two.stasis", "function value(): i32 { return 2; }");
        let error = compiler.index_pass().unwrap_err();
        assert!(matches!(error, CompileError::Frontend(_)));
        let diagnostic = compiler.last_source_diagnostic().unwrap();
        assert_eq!(diagnostic.path, "main.stasis");
        assert_eq!(diagnostic.symbol, "value");
        let main = compiler
            .files()
            .iter()
            .find(|file| file.path == "main.stasis")
            .unwrap();
        assert_eq!(&main.content[diagnostic.start..diagnostic.end], "value");
        assert_eq!(diagnostic.start, main.content.rfind("value").unwrap());
        assert!(diagnostic
            .message
            .contains("ambiguous unqualified call 'value'"));
    }

    #[test]
    fn zero_argument_local_call_ignores_imported_overload_with_other_arity() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            concat!(
                "import \"draws.stasis\"; ",
                "function draw_frame(): i32 { return 1; } ",
                "function main(): i32 { return draw_frame(); }",
            ),
        );
        compiler.upsert_file(
            "draws.stasis",
            "function draw_frame(self: i32, frame: i32, x: f32, y: f32, alpha: i32, rotation: i32): i32 { return frame; }",
        );

        compiler
            .index_pass()
            .expect("local zero-argument function is selected by arity");
        let local = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "draw_frame"
                    && compiler.files()[function.file_id as usize].path == "main.stasis"
            })
            .expect("local draw_frame declaration");
        let main = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "main"
                    && compiler.files()[function.file_id as usize].path == "main.stasis"
            })
            .expect("main function");
        let [SimpleStmt::Return(SimpleExpr::Call {
            resolved_target: Some(ResolvedCallTarget::Function(selected)),
            args,
            ..
        })] = compiler.parsed_statements[main.storage_index as usize].as_slice()
        else {
            panic!("bare zero-argument call should resolve to a function identity");
        };
        assert_eq!(*selected, local.id);
        assert!(args.is_empty());
    }

    #[test]
    fn imported_zero_argument_call_ignores_same_name_at_other_arity() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            concat!(
                "import \"zero.stasis\"; import \"one.stasis\"; ",
                "function main(): i32 { return status(); }",
            ),
        );
        compiler.upsert_file("zero.stasis", "function status(): i32 { return 1; }");
        compiler.upsert_file(
            "one.stasis",
            "function status(value: i32): i32 { return value; }",
        );

        compiler
            .index_pass()
            .expect("the visible zero-argument declaration is unique");
        let zero_argument = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "status"
                    && compiler.files()[function.file_id as usize].path == "zero.stasis"
            })
            .expect("zero-argument status declaration");
        let main = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "main"
                    && compiler.files()[function.file_id as usize].path == "main.stasis"
            })
            .expect("main function");
        let [SimpleStmt::Return(SimpleExpr::Call {
            resolved_target: Some(ResolvedCallTarget::Function(selected)),
            args,
            ..
        })] = compiler.parsed_statements[main.storage_index as usize].as_slice()
        else {
            panic!("bare zero-argument call should resolve to a function identity");
        };
        assert_eq!(*selected, zero_argument.id);
        assert!(args.is_empty());
    }

    #[test]
    fn loaded_module_alias_does_not_steal_an_ordinary_receiver_call() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "function value(self: i32): i32 { return self + 1; } function main(): i32 { let two: i32 = 1; return two.value(); }",
        );
        compiler.upsert_file("two.stasis", "function value(): i32 { return 99; }");
        compiler.index_pass().expect("ordinary receiver resolution");
        let main = compiler
            .functions()
            .iter()
            .find(|function| function.name == "main")
            .expect("main function");
        let local_value = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "value"
                    && compiler.files()[function.file_id as usize].path == "main.stasis"
            })
            .expect("local receiver function");
        let unrelated_value = compiler
            .files()
            .iter()
            .find(|file| file.path == "two.stasis")
            .and_then(|file| file.functions.first())
            .copied()
            .expect("unrelated module value");
        assert_eq!(main.dependencies, vec![local_value.id]);
        assert_ne!(main.dependencies, vec![unrelated_value]);
    }

    #[test]
    fn indexed_receiver_call_keeps_imported_method_reachable() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "import \"assets.stasis\"; struct State { assets: Asset[2]; } global state: State; function main(): i32 { return state.assets[1].poll(); }",
        );
        compiler.upsert_file(
            "assets.stasis",
            "struct Asset { state: i32; } function poll(self: Asset): i32 { return self.state; }",
        );
        compiler
            .index_pass()
            .expect("indexed receiver dependency resolution");
        let main = compiler
            .functions()
            .iter()
            .find(|function| function.name == "main")
            .expect("main function");
        let poll = compiler
            .functions()
            .iter()
            .find(|function| function.name == "poll")
            .expect("poll method");
        assert_eq!(main.dependencies, vec![poll.id]);
    }

    #[test]
    fn typed_receiver_and_function_calls_select_only_visible_imported_overloads() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            concat!(
                "import \"left.stasis\"; import \"right.stasis\"; ",
                "struct LeftState { value: i32; } struct RightState { value: i32; } ",
                "function main(left: LeftState, right: RightState): i32 { ",
                "return left.reset() + reset(right) + right.reset(); }",
            ),
        );
        compiler.upsert_file(
            "left.stasis",
            "function reset(self: LeftState): i32 { return self.value; }",
        );
        compiler.upsert_file(
            "right.stasis",
            "function reset(self: RightState): i32 { return self.value; }",
        );

        compiler
            .index_pass()
            .expect("typed imported overloads should be resolved by receiver type");
        let main = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "main"
                    && compiler.files()[function.file_id as usize].path == "main.stasis"
            })
            .expect("main function");
        let [SimpleStmt::Return(SimpleExpr::Binary { lhs, rhs, .. })] =
            compiler.parsed_statements[main.storage_index as usize].as_slice()
        else {
            panic!("main body should retain the receiver and function-form calls");
        };
        let (
            SimpleExpr::Binary {
                lhs: left,
                rhs: explicit,
                ..
            },
            SimpleExpr::Call {
                target: right_function,
                ..
            },
        ) = (lhs.as_ref(), rhs.as_ref())
        else {
            panic!("main expression should contain three calls");
        };
        assert!(matches!(
            left.as_ref(),
            SimpleExpr::Call { target, .. } if target == "left.reset"
        ));
        assert!(matches!(
            explicit.as_ref(),
            SimpleExpr::Call { target, .. } if target == "right.reset"
        ));
        assert_eq!(right_function, "right.reset");
    }

    #[test]
    fn value_binding_with_imported_alias_name_stays_a_typed_receiver() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            concat!(
                "import \"state.stasis\"; struct State { value: i32; } ",
                "function main(state: State): i32 { return state.reset(); }",
            ),
        );
        compiler.upsert_file(
            "state.stasis",
            concat!(
                "function reset(): i32 { return 99; } ",
                "function reset(self: State): i32 { return self.value; }",
            ),
        );

        compiler
            .index_pass()
            .expect("local receiver binding must shadow the imported module alias");
        let main = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "main"
                    && compiler.files()[function.file_id as usize].path == "main.stasis"
            })
            .expect("main function");
        let receiver_reset = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "reset"
                    && compiler.files()[function.file_id as usize].path == "state.stasis"
                    && function.params.len() == 1
            })
            .expect("typed receiver overload");
        assert_eq!(main.dependencies, vec![receiver_reset.id]);
        assert!(matches!(
            compiler.parsed_statements[main.storage_index as usize].as_slice(),
            [SimpleStmt::Return(SimpleExpr::Call { target, .. })]
                if target == "state.reset"
        ));
    }

    #[test]
    fn value_binding_cannot_be_consumed_as_imported_namespace_receiver() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            concat!(
                "import \"state.stasis\"; ",
                "function main(state: i32): i32 { return state.reset(); }",
            ),
        );
        compiler.upsert_file("state.stasis", "function reset(): i32 { return 99; }");

        let error = compiler
            .index_pass()
            .expect_err("a local receiver cannot be reinterpreted as a module alias");
        assert!(format!("{error:?}").contains("no matching visible overload"));
    }

    #[test]
    fn explicit_imported_extern_call_resolves_to_its_declaration_identity() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            concat!(
                "import \"asset_loader.stasis\"; ",
                "function main(): i32 { ",
                "asset_loader.print_i32(17); return 0; }",
            ),
        );
        compiler.upsert_file(
            "asset_loader.stasis",
            "extern function print_i32(value: i32): void;",
        );

        compiler
            .index_pass()
            .expect("qualified imported extern call should resolve by declaration identity");
        let main = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "main"
                    && compiler.files()[function.file_id as usize].path == "main.stasis"
            })
            .expect("main function");
        let [SimpleStmt::Expr(SimpleExpr::Call {
            resolved_target: Some(ResolvedCallTarget::Extern(identity)),
            args,
            ..
        }), SimpleStmt::Return(SimpleExpr::Int(0))] =
            compiler.parsed_statements[main.storage_index as usize].as_slice()
        else {
            panic!("qualified extern call should preserve its selected declaration");
        };
        assert_eq!(identity.source_path, "asset_loader.stasis");
        assert_eq!(identity.name, "print_i32");
        assert_eq!(
            identity.symbol_candidates,
            ["print_i32", "stasis_print_i32", "stasis_jit_print_i32"]
        );
        assert_eq!(identity.declared_params, ["i32"]);
        assert_eq!(identity.declared_return_type, "void");
        assert_eq!(args.len(), 1, "namespace alias is consumed from the call");
    }

    #[test]
    fn typed_receiver_resolution_preserves_nominal_enum_arguments() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            concat!(
                "import \"ad_tasks.stasis\"; ",
                "global mobile_ad_task: AdTask; ",
                "function main(): i32 { mobile_ad_task.begin(AdKind.Midgame); return 0; }",
            ),
        );
        compiler.upsert_file(
            "ad_tasks.stasis",
            concat!(
                "enum AdKind { Midgame, Rewarded, } ",
                "struct AdTask { handle: i32; } ",
                "function begin(self: AdTask, kind: AdKind): i32 { return self.handle; }",
            ),
        );

        compiler
            .index_pass()
            .expect("enum-valued receiver overload should resolve by declared type");
        let main = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "main"
                    && compiler.files()[function.file_id as usize].path == "main.stasis"
            })
            .expect("main function");
        let [SimpleStmt::Expr(SimpleExpr::Call {
            target,
            resolved_target: Some(ResolvedCallTarget::Function(selected)),
            ..
        }), SimpleStmt::Return(SimpleExpr::Int(0))] =
            compiler.parsed_statements[main.storage_index as usize].as_slice()
        else {
            panic!("enum receiver call should retain its selected function identity");
        };
        assert_eq!(target, "ad_tasks.begin");
        let begin = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "begin"
                    && compiler.files()[function.file_id as usize].path == "ad_tasks.stasis"
            })
            .expect("imported begin overload");
        assert_eq!(*selected, begin.id);
        assert_eq!(main.dependencies, vec![begin.id]);
    }

    #[test]
    fn receiver_conversions_keep_selected_overload_at_each_source_span() {
        let mut compiler = Compiler::new();
        let main_source = concat!(
            "import \"left.stasis\"; import \"right.stasis\"; ",
            "struct LeftOutput { value: i32; } struct RightOutput { value: i32; } ",
            "function main(left: LeftOutput, right: RightOutput): i32 { ",
            "left.from_i32(1); right.from_i32(2); return 0; }",
        );
        compiler.upsert_file("main.stasis", main_source);
        compiler.upsert_file(
            "left.stasis",
            "function from_i32(self: LeftOutput, value: i32): i32 { return value; }",
        );
        compiler.upsert_file(
            "right.stasis",
            "function from_i32(self: RightOutput, value: i32): i32 { return value; }",
        );

        compiler
            .index_pass()
            .expect("both receiver conversions resolve by receiver type");
        let main = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "main"
                    && compiler.files()[function.file_id as usize].path == "main.stasis"
            })
            .expect("main function");
        let source = &compiler.files()[main.file_id as usize].content;
        let left_target = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "from_i32"
                    && compiler.files()[function.file_id as usize].path == "left.stasis"
            })
            .expect("left conversion");
        let right_target = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "from_i32"
                    && compiler.files()[function.file_id as usize].path == "right.stasis"
            })
            .expect("right conversion");
        let selected = main
            .call_sites
            .iter()
            .map(|site| {
                let call_name =
                    &source[site.source_range.start as usize..site.source_range.end as usize];
                (call_name, site.source_range.start as usize, site.callee)
            })
            .filter(|(call_name, _, _)| *call_name == "from_i32")
            .collect::<Vec<_>>();
        assert_eq!(selected.len(), 2);
        let expected_left_start = source.find("left.from_i32").expect("left call") + 5;
        let expected_right_start = source.find("right.from_i32").expect("right call") + 6;
        assert!(selected.contains(&("from_i32", expected_left_start, left_target.id)));
        assert!(selected.contains(&("from_i32", expected_right_start, right_target.id)));
    }

    #[test]
    fn same_signature_imported_receiver_overloads_remain_ambiguous() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            concat!(
                "import \"left.stasis\"; import \"right.stasis\"; ",
                "struct State { value: i32; } ",
                "function main(state: State): i32 { return state.reset(); }",
            ),
        );
        compiler.upsert_file(
            "left.stasis",
            "function reset(self: State): i32 { return self.value; }",
        );
        compiler.upsert_file(
            "right.stasis",
            "function reset(self: State): i32 { return self.value; }",
        );

        let error = compiler
            .index_pass()
            .expect_err("identical imported receiver signatures are ambiguous");
        assert!(format!("{error:?}").contains("ambiguous visible overload"));
    }

    #[test]
    fn unimported_same_type_receiver_overload_cannot_capture_a_call() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            concat!(
                "import \"visible.stasis\"; struct State { value: i32; } ",
                "function main(state: State): i32 { return state.reset(); }",
            ),
        );
        compiler.upsert_file(
            "visible.stasis",
            "function reset(self: State): i32 { return self.value; }",
        );
        compiler.upsert_file(
            "hidden.stasis",
            "function reset(self: State): i32 { return self.value + 1; }",
        );

        compiler
            .index_pass()
            .expect("unimported same-type functions cannot participate in dispatch");
        let main = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "main"
                    && compiler.files()[function.file_id as usize].path == "main.stasis"
            })
            .expect("main function");
        let visible = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "reset"
                    && compiler.files()[function.file_id as usize].path == "visible.stasis"
            })
            .expect("visible overload");
        assert_eq!(main.dependencies, vec![visible.id]);
        assert!(matches!(
            compiler.parsed_statements[main.storage_index as usize].as_slice(),
            [SimpleStmt::Return(SimpleExpr::Call { target, .. })] if target == "visible.reset"
        ));
    }

    #[test]
    fn hidden_only_receiver_overload_is_not_visible() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "struct State { value: i32; } function main(state: State): i32 { return state.reset(); }",
        );
        compiler.upsert_file(
            "hidden.stasis",
            "function reset(self: State): i32 { return self.value; }",
        );

        let error = compiler
            .index_pass()
            .expect_err("an unimported receiver overload must not bind");
        assert!(format!("{error:?}").contains("not visible"));
    }

    #[test]
    fn typed_collection_receiver_operation_survives_hidden_same_name_function() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            concat!(
                "struct State { values: queue<i32, 4>; } global state: State; ",
                "function main(): i32 { state.values.clear(); return 0; }",
            ),
        );
        compiler.upsert_file(
            "hidden.stasis",
            "function clear(self: i32): i32 { return self; }",
        );

        compiler
            .index_pass()
            .expect("typed collection intrinsic should resolve before hidden user functions");
    }

    #[test]
    fn importer_can_call_directly_imported_child() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "import \"child.stasis\"; function main(): i32 { return child(); }",
        );
        compiler.upsert_file("child.stasis", "function child(): i32 { return 1; }");
        compiler.index_pass().expect("directional graph index");

        let main = compiler
            .functions()
            .iter()
            .find(|function| function.name == "main")
            .unwrap();
        let child = compiler
            .functions()
            .iter()
            .find(|function| function.name == "child")
            .unwrap();
        assert_eq!(main.dependencies, vec![child.id]);
        assert_eq!(
            compiler.module_graph().dependency_closure("child.stasis"),
            BTreeSet::from(["child.stasis".to_string()])
        );
        assert_eq!(
            compiler.module_graph().invalidation_closure("child.stasis"),
            BTreeSet::from(["child.stasis".to_string(), "main.stasis".to_string()])
        );
    }

    #[test]
    fn imported_child_cannot_call_its_importer() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "import \"child.stasis\"; function main(): i32 { return child(); }",
        );
        let child_source = "function child(): i32 { return main(); }";
        compiler.upsert_file("child.stasis", child_source);
        let error = compiler.index_pass().expect_err("importer is not visible");
        assert!(format!("{error:?}").contains("not visible"));
        let diagnostic = compiler.last_source_diagnostic().unwrap();
        assert_eq!(diagnostic.path, "child.stasis");
        assert_eq!(diagnostic.symbol, "main");
        assert_eq!(&child_source[diagnostic.start..diagnostic.end], "main");
    }

    #[test]
    fn imported_child_cannot_call_a_sibling_from_the_importer() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "import \"child.stasis\"; import \"sibling.stasis\"; function main(): i32 { return child(); }",
        );
        let child_source = "function child(): i32 { return sibling(); }";
        compiler.upsert_file("child.stasis", child_source);
        compiler.upsert_file("sibling.stasis", "function sibling(): i32 { return 2; }");
        let error = compiler.index_pass().expect_err("sibling is not visible");
        assert!(format!("{error:?}").contains("not visible"));
        let diagnostic = compiler.last_source_diagnostic().unwrap();
        assert_eq!(diagnostic.path, "child.stasis");
        assert_eq!(diagnostic.symbol, "sibling");
        assert_eq!(&child_source[diagnostic.start..diagnostic.end], "sibling");
    }

    #[test]
    fn transitive_imports_are_visible_for_unqualified_calls() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "import \"child.stasis\"; function main(): i32 { return leaf(); }",
        );
        compiler.upsert_file(
            "child.stasis",
            "import \"leaf.stasis\"; function child(): i32 { return leaf(); }",
        );
        compiler.upsert_file("leaf.stasis", "function leaf(): i32 { return 7; }");
        compiler.index_pass().expect("transitive graph index");

        let main = compiler
            .functions()
            .iter()
            .find(|function| function.name == "main")
            .unwrap();
        let leaf = compiler
            .functions()
            .iter()
            .find(|function| function.name == "leaf")
            .unwrap();
        assert_eq!(main.dependencies, vec![leaf.id]);
    }

    #[test]
    fn imported_upserts_collapse_to_entry_roots_while_unrelated_files_remain_roots() {
        let mut entry = Compiler::new();
        entry.upsert_file("helper.stasis", "function helper(): i32 { return 1; }");
        entry.upsert_file(
            "main.stasis",
            "import \"helper.stasis\"; function main(): i32 { return helper(); }",
        );
        entry.index_pass().expect("entry closure index");
        assert_eq!(
            entry.module_graph().roots(),
            &BTreeSet::from(["main.stasis".to_string()])
        );

        entry.upsert_file("orphan.stasis", "function orphan(): i32 { return 0; }");
        entry.index_pass().expect("directory roots index");
        assert_eq!(
            entry.module_graph().roots(),
            &BTreeSet::from(["main.stasis".to_string(), "orphan.stasis".to_string()])
        );
    }

    #[test]
    fn qualified_dependency_reaches_only_the_selected_module_declaration() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "import \"one.stasis\"; import \"two.stasis\"; function main(): i32 { return one.value(); }",
        );
        compiler.upsert_file("one.stasis", "function value(): i32 { return 1; }");
        compiler.upsert_file("two.stasis", "function value(): i32 { return 2; }");
        compiler.index_pass().unwrap();
        let main = compiler
            .functions()
            .iter()
            .find(|function| function.name == "main")
            .unwrap();
        let selected = compiler
            .functions()
            .iter()
            .find(|function| function.module_alias == "one")
            .unwrap();
        let unselected = compiler
            .functions()
            .iter()
            .find(|function| function.module_alias == "two")
            .unwrap();
        assert_eq!(main.dependencies, vec![selected.id]);
        assert!(unselected.dependents.is_empty());
    }

    #[test]
    fn resolved_overload_identity_drives_reachability() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "function value(input: i32): i32 { return input; } function value(input: f32): i32 { return 2; } function main(): i32 { return value(1); }",
        );
        compiler.check().expect("resolve overload graph");

        let main = function_by_name(&compiler, "main");
        let selected = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "value"
                    && function.params[0] == crate::frontend::types::TYPE_ID_I32
            })
            .expect("selected i32 overload");
        let rejected = compiler
            .functions()
            .iter()
            .find(|function| {
                function.name == "value"
                    && function.params[0] == crate::frontend::types::TYPE_ID_F32
            })
            .expect("unselected f32 overload");

        assert_eq!(main.dependencies, vec![selected.id]);
        let reachable =
            crate::backend::reachability::compute_reachable_function_ids(compiler.functions(), &[]);
        assert!(reachable.contains(&selected.id));
        assert!(!reachable.contains(&rejected.id));
    }

    #[test]
    fn analysis_hirs_only_lowers_reachable_and_required_functions() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "function helper(): i32 { return 1; } function required_preview(): i32 { return 2; } function unused(): i32 { return 3; } function render(): i32 { return helper(); } function main(): i32 { return 0; }",
        );
        compiler.check().expect("accept program");

        let required = vec!["required_preview".to_string()];
        let hirs = compiler
            .analysis_hirs(&required)
            .expect("lower analysis HIRs");
        let id = |name: &str| function_by_name(&compiler, name).id;

        assert!(hirs.contains_key(&id("main")));
        assert!(hirs.contains_key(&id("render")));
        assert!(hirs.contains_key(&id("helper")));
        assert!(hirs.contains_key(&id("required_preview")));
        assert!(!hirs.contains_key(&id("unused")));
    }

    #[test]
    fn graph_refresh_removes_modules_that_leave_the_entry_closure() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "import \"helper.stasis\"; function main(): i32 { return helper(); }",
        );
        compiler.upsert_file("helper.stasis", "function helper(): i32 { return 1; }");
        compiler.index_pass().unwrap();
        assert_eq!(compiler.files().len(), 2);

        compiler.upsert_file("main.stasis", "function main(): i32 { return 1; }");
        compiler.index_pass().unwrap();
        assert_eq!(
            compiler
                .files()
                .iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            vec!["main.stasis"]
        );
    }

    #[test]
    fn imported_file_change_invalidates_reverse_module_dependents() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "import \"helper.stasis\"; function main(): i32 { return helper(); }",
        );
        compiler.upsert_file("helper.stasis", "function helper(): i32 { return 1; }");
        compiler.index_pass().unwrap();
        compiler
            .emit_pass_with(&mut |_, _, _| Ok(()))
            .expect("accept initial functions");

        compiler.upsert_file("helper.stasis", "function helper(): i32 { return 2; }");
        compiler.index_pass().unwrap();
        let dirty: BTreeSet<_> = compiler
            .functions()
            .iter()
            .filter(|function| function.dirty)
            .map(|function| function.name.as_str())
            .collect();
        assert_eq!(dirty, BTreeSet::from(["helper", "main"]));
        assert_eq!(
            compiler
                .module_graph()
                .invalidation_closure("helper.stasis"),
            BTreeSet::from(["helper.stasis".to_string(), "main.stasis".to_string()])
        );
    }

    #[test]
    fn imported_body_edit_preserves_unchanged_dependent_statement_cache() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "import \"helper.stasis\"; function main(): i32 { return helper(); }",
        );
        compiler.upsert_file("helper.stasis", "function helper(): i32 { return 1; }");
        compiler.index_pass().expect("initial index");
        assert_eq!(compiler.statement_parse_count, 2);

        compiler.upsert_file("helper.stasis", "function helper(): i32 { return 2; }");
        compiler.index_pass().expect("body edit index");
        assert_eq!(compiler.statement_parse_count, 3);
        assert!(function_by_name(&compiler, "main").dirty);
    }

    #[test]
    fn local_types_publish_compiler_inference_in_source_order() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "function main(): i32 { let sum = 0; let ready = true; let copy = sum; let exact: f32 = 1.0; return copy; }",
        );
        let locals = compiler.local_types().expect("compiler local types");
        assert_eq!(
            locals
                .iter()
                .map(|local| (
                    local.name.as_str(),
                    local.type_name.as_str(),
                    local.inferred
                ))
                .collect::<Vec<_>>(),
            vec![
                ("sum", "i32", true),
                ("ready", "bool", true),
                ("copy", "i32", true),
                ("exact", "f32", false),
            ]
        );
    }

    #[test]
    fn imported_signature_edit_invalidates_file_context_statement_cache_once() {
        let mut compiler = Compiler::new();
        compiler.upsert_file(
            "main.stasis",
            "import \"helper.stasis\"; function main(): i32 { return helper(); }",
        );
        compiler.upsert_file("helper.stasis", "function helper(): i32 { return 1; }");
        compiler.index_pass().expect("initial index");
        assert_eq!(compiler.statement_parse_count, 2);

        compiler.upsert_file("helper.stasis", "function helper(): u32 { return 1; }");
        compiler.index_pass().expect("signature edit index");
        assert_eq!(compiler.statement_parse_count, 4);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn compiler_disk_import_rejects_directory_link_escape_at_literal_span() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let base = std::env::temp_dir().join(format!("stasis_compiler_link_escape_{stamp}"));
        let root = base.join("project");
        let outside = base.join("outside");
        let escape = root.join("escape");
        std::fs::create_dir_all(&root).expect("project directory");
        std::fs::create_dir_all(&outside).expect("outside directory");
        std::fs::write(
            outside.join("helper.stasis"),
            "function helper(): i32 { return 7; }",
        )
        .expect("outside helper");

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &escape).expect("directory symlink");
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&escape)
                .arg(&outside)
                .status()
                .expect("create directory junction");
            assert!(status.success(), "create directory junction");
        }

        let source = "import \"escape/helper.stasis\"; function main(): i32 { return helper(); }";
        let mut compiler = Compiler::new();
        compiler
            .set_project_root(root.to_string_lossy())
            .expect("set project root");
        compiler.upsert_file(root.join("main.stasis").to_string_lossy(), source);
        let error = compiler
            .index_pass()
            .expect_err("linked import must remain confined");
        assert!(format!("{error:?}").contains("escapes project root"));
        let diagnostic = compiler
            .last_source_diagnostic()
            .expect("source diagnostic");
        assert_eq!(diagnostic.path, "main.stasis");
        assert_eq!(
            &source[diagnostic.start..diagnostic.end],
            "\"escape/helper.stasis\""
        );

        #[cfg(windows)]
        std::fs::remove_dir(&escape).expect("junction cleanup");
        std::fs::remove_dir_all(&base).expect("fixture cleanup");
    }
}
