#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::Path;

use stasis_compiler::compiler::Compiler;
use stasis_compiler::frontend::formatter::format_source;
use stasis_compiler::frontend::lexer::{lex, lex_with_diagnostic, Token, TokenKind};
use stasis_compiler::frontend::parser::{
    completion_expected_type, parse_local_declarations, parse_top_level_functions,
    parse_top_level_type_layout,
};
use stasis_compiler::frontend::workshop::{
    find_workshop_generic_parameter_references_at, find_workshop_references,
    organize_workshop_imports, plan_workshop_rename, prepare_workshop_rename,
    workshop_base_type_name, workshop_call_hierarchy, workshop_completion_items,
    workshop_folding_ranges, workshop_inlay_hints, workshop_inlay_hints_from_local_types,
    workshop_linked_edit_ranges, workshop_reachable_files, workshop_selection_ranges,
    workshop_semantic_tokens, workshop_source_items, workshop_symbols, workshop_type_hierarchy,
    WorkshopCallHierarchyEdge, WorkshopCompletionItem, WorkshopCompletionScope,
    WorkshopHierarchyItem, WorkshopInlayHint, WorkshopInlayHintKind, WorkshopSourceFile,
    WorkshopSourceItem, WorkshopSourceItemKind, WorkshopSymbol, WorkshopSymbolKind,
    WorkshopTypeHierarchyEdge,
};
pub use stasis_compiler::frontend::workshop::{
    workshop_source_hash, WorkshopReference, WorkshopReferenceKind,
};
use stasis_compiler::identity::canonical_source_path;
use stasis_compiler::SourceDiagnosticEdit;
pub use stasis_runner::live::{
    CompletionContext, CompletionIndex, CompletionItem, CompletionQuery, CompletionScope,
    LiveSymbolTarget,
};

mod documents;
pub use documents::{
    Document, DocumentChangeError, Position, PositionError, TextChange, WorkspaceDocuments,
    WorkspaceRevision, WorkspaceSnapshot,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Information,
    Hint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub path: String,
    pub range: Range<usize>,
    pub severity: DiagnosticSeverity,
    pub source: &'static str,
    pub code: String,
    pub message: String,
    pub related: Vec<LanguageDiagnosticRelated>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageDiagnosticRelated {
    pub path: String,
    pub range: Range<usize>,
    pub symbol: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticReport {
    pub revision: WorkspaceRevision,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoverInfo {
    pub range: Range<usize>,
    pub symbol: String,
    pub kind: String,
    pub type_name: Option<String>,
    pub owner: Option<String>,
    pub signatures: Vec<String>,
    pub documentation: Option<String>,
    pub live_value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveObservation {
    pub path: String,
    pub type_name: Option<String>,
    pub value: String,
    pub tick: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveObservationBatch {
    pub session_id: String,
    pub generation: u64,
    pub source_hashes: BTreeMap<String, String>,
    pub observations: Vec<LiveObservation>,
    pub indexed_collections: Vec<LiveIndexedCollection>,
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveIndexedCollection {
    pub path: String,
    pub fields: BTreeMap<String, String>,
}

#[derive(Default)]
pub struct LiveSessionBroker {
    latest: Option<LiveObservationBatch>,
}

impl LiveSessionBroker {
    pub fn publish(&mut self, mut batch: LiveObservationBatch) {
        batch.observations.truncate(512);
        self.latest = Some(batch);
    }

    pub fn clear(&mut self) {
        self.latest = None;
    }

    fn compatible_value(
        &self,
        path: &str,
        type_name: Option<&str>,
        owner_file: &str,
        owner_source: &str,
    ) -> Option<String> {
        let batch = self.latest.as_ref()?;
        if !batch.complete {
            return None;
        }
        let accepted_hash = batch.source_hashes.get(owner_file)?;
        if accepted_hash != &workshop_source_hash(owner_source) {
            return None;
        }
        batch
            .observations
            .iter()
            .find(|observation| {
                observation.path == path
                    && observation
                        .type_name
                        .as_deref()
                        .zip(type_name)
                        .is_none_or(|(observed, indexed)| observed == indexed)
            })
            .map(|observation| format!("{} (tick {})", observation.value, observation.tick))
    }

    fn indexed_completion_items(
        &self,
        files: &[WorkshopSourceFile],
        source: &str,
        cursor: usize,
    ) -> Vec<CompletionItem> {
        let Some(batch) = self.latest.as_ref() else {
            return Vec::new();
        };
        if !batch.complete {
            return Vec::new();
        }
        if batch.source_hashes.is_empty()
            || batch.source_hashes.iter().any(|(path, accepted_hash)| {
                if path.starts_with(".stasis_cache/toolchain/") {
                    return false;
                }
                files
                    .iter()
                    .find(|file| file.path == *path)
                    .is_none_or(|file| &workshop_source_hash(&file.source) != accepted_hash)
            })
        {
            return Vec::new();
        }
        let Some((collection_path, receiver)) = indexed_completion_receiver(source, cursor) else {
            return Vec::new();
        };
        let Some(collection) = batch
            .indexed_collections
            .iter()
            .find(|collection| collection.path == collection_path)
        else {
            return Vec::new();
        };
        collection
            .fields
            .iter()
            .map(|(field, type_name)| CompletionItem {
                text: format!("{receiver}{field}"),
                kind: "field".to_string(),
                detail: format!("{type_name} via indexed state collection {collection_path}"),
                type_name: Some(type_name.clone()),
                source: Some("runtime state layout".to_string()),
                selector: None,
                scope: None,
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionTextChange {
    pub path: String,
    pub range: Range<usize>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageCompletionItem {
    pub text: String,
    pub kind: String,
    pub detail: String,
    pub type_name: Option<String>,
    pub signature: Option<String>,
    pub documentation: Option<String>,
    pub insert_text: String,
    pub snippet: bool,
    pub additional_text_edits: Vec<CompletionTextChange>,
    pub resolve_data: Option<CompletionResolveData>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletionResolveData {
    pub revision: WorkspaceRevision,
    pub catalog_index: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageCompletionResolution {
    pub documentation: Option<String>,
    pub additional_text_edits: Vec<CompletionTextChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageCompletion {
    pub replacement_start: usize,
    pub replacement_end: usize,
    pub truncated: bool,
    pub items: Vec<LanguageCompletionItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureParameter {
    pub label: String,
    pub documentation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureInformation {
    pub label: String,
    pub documentation: Option<String>,
    pub parameters: Vec<SignatureParameter>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureHelp {
    pub signatures: Vec<SignatureInformation>,
    pub active_signature: usize,
    pub active_parameter: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageLocation {
    pub path: String,
    pub range: Range<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanguageSymbolKind {
    Struct,
    Function,
    Global,
    Constant,
    Test,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageSymbol {
    pub name: String,
    pub kind: LanguageSymbolKind,
    pub detail: String,
    pub container_name: Option<String>,
    pub location: LanguageLocation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamePreparation {
    pub range: Range<usize>,
    pub placeholder: String,
    pub kind: String,
    pub owner: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameEdit {
    pub path: String,
    pub range: Range<usize>,
    pub new_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamePlan {
    pub revision: WorkspaceRevision,
    pub old_name: String,
    pub new_name: String,
    pub kind: String,
    pub owner: Option<String>,
    pub edits: Vec<RenameEdit>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageDiagnosticOrigin {
    pub path: String,
    pub range: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageCodeAction {
    pub title: String,
    pub kind: String,
    pub preferred: bool,
    pub diagnostic_code: Option<String>,
    pub diagnostic_origin: Option<LanguageDiagnosticOrigin>,
    pub edits: Vec<RenameEdit>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageSemanticToken {
    pub range: Range<usize>,
    pub kind: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanguageInlayHintKind {
    Type,
    Parameter,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageInlayHint {
    pub position: usize,
    pub anchor: Range<usize>,
    pub kind: LanguageInlayHintKind,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageFoldingRange {
    pub range: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageTextEdit {
    pub range: Range<usize>,
    pub new_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanguageHierarchyKind {
    Function,
    Struct,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageHierarchyItem {
    pub symbol_id: String,
    pub name: String,
    pub detail: String,
    pub kind: LanguageHierarchyKind,
    pub location: LanguageLocation,
    pub selection_range: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageCallHierarchyRelation {
    pub item: LanguageHierarchyItem,
    pub from_ranges: Vec<LanguageLocation>,
}

struct LanguageIndex {
    revision: WorkspaceRevision,
    files: Vec<WorkshopSourceFile>,
    source_items: Vec<WorkshopSourceItem>,
    completion: CompletionIndex,
    workshop_items: Vec<WorkshopCompletionItem>,
    symbols: Vec<WorkshopSymbol>,
    definitions: WarmDefinitionIndex,
}

#[derive(Default)]
struct WarmDefinitionIndex {
    simple: BTreeMap<String, Vec<WorkshopReference>>,
    qualified: BTreeMap<String, Vec<WorkshopReference>>,
    scoped_qualified: BTreeMap<(String, String), Vec<WorkshopReference>>,
    root_types: BTreeMap<(String, String), String>,
    root_dependencies: BTreeMap<(String, String), WarmDefinitionDependency>,
    fields: BTreeMap<(String, String), (String, WorkshopReference)>,
    field_dependencies: BTreeMap<(String, String), WarmDefinitionDependency>,
    struct_names: BTreeSet<String>,
}

struct WarmDefinitionResolution {
    references: Vec<WorkshopReference>,
    dependencies: Vec<WarmDefinitionDependency>,
}

#[derive(Clone)]
struct WarmDefinitionDependency {
    file: String,
    source_spans: Vec<stasis_compiler::frontend::workshop::WorkshopSourceSpan>,
}

impl WarmDefinitionIndex {
    fn build(
        files: &[WorkshopSourceFile],
        source_items: &[WorkshopSourceItem],
        completion_items: &[WorkshopCompletionItem],
    ) -> Result<Self, String> {
        let mut index = Self::default();
        let mut field_types = BTreeMap::<(String, String, String), String>::new();
        let mut field_candidates =
            BTreeMap::<(String, String), Vec<(String, WorkshopReference)>>::new();
        let mut method_definitions =
            BTreeMap::<(String, String, String), Vec<WorkshopReference>>::new();
        for item in completion_items {
            match item.kind.as_str() {
                "global" | "constant" => {
                    if let Some(type_name) = item.type_name.as_ref() {
                        index
                            .root_types
                            .entry((item.file.clone(), item.text.clone()))
                            .or_insert_with(|| type_name.clone());
                    }
                }
                "field" => {
                    if let (Some(owner), Some(type_name)) =
                        (item.owner.as_ref(), item.type_name.as_ref())
                    {
                        let owner = workshop_base_type_name(owner)
                            .rsplit('.')
                            .next()
                            .unwrap_or(owner)
                            .to_string();
                        let field = item.text.rsplit('.').next().unwrap_or(&item.text);
                        field_types
                            .entry((item.file.clone(), owner, field.to_string()))
                            .or_insert_with(|| type_name.clone());
                    }
                }
                "struct" => {
                    index.struct_names.insert(item.text.clone());
                }
                _ => {}
            }
        }

        for file in files {
            let tokens = lex_for_language_service(&file.source)?;
            for (token_index, token) in tokens.iter().copied().enumerate() {
                if token.kind != TokenKind::Identifier {
                    continue;
                }
                let name = &file.source[token.start..token.end];
                let containing = source_items
                    .iter()
                    .filter(|item| {
                        item.file == file.path
                            && item.source_spans.iter().any(|span| {
                                span.start as usize <= token.start && token.end <= span.end as usize
                            })
                    })
                    .min_by_key(|item| {
                        item.source_spans
                            .iter()
                            .map(|span| span.end.saturating_sub(span.start))
                            .min()
                            .unwrap_or(u32::MAX)
                    });
                let previous = token_index
                    .checked_sub(1)
                    .and_then(|index| tokens.get(index).copied())
                    .map(|token| &file.source[token.start..token.end]);
                let simple_kind = match previous {
                    Some("function") => Some(WorkshopSourceItemKind::Function),
                    Some("test") => Some(WorkshopSourceItemKind::Test),
                    Some("struct") => Some(WorkshopSourceItemKind::Struct),
                    Some("global" | "const") => Some(WorkshopSourceItemKind::Globals),
                    _ => None,
                };
                let is_const_group_name = previous == Some("const")
                    && tokens
                        .get(token_index + 1)
                        .is_some_and(|next| next.kind == TokenKind::LBrace);
                if let Some(kind) = simple_kind {
                    if let Some(container) = containing.filter(|item| item.kind == kind) {
                        let reference = definition_reference(file, token, container, name)?;
                        if !is_const_group_name {
                            index
                                .simple
                                .entry(name.to_string())
                                .or_default()
                                .push(reference.clone());
                        }
                        if matches!(
                            kind,
                            WorkshopSourceItemKind::Function | WorkshopSourceItemKind::Struct
                        ) {
                            index
                                .qualified
                                .entry(format!(
                                    "{}.{}",
                                    module_alias_for_language_path(&file.path),
                                    name
                                ))
                                .or_default()
                                .push(reference.clone());
                        }
                        if kind == WorkshopSourceItemKind::Function {
                            if let Some(owner) = container.owner.as_ref() {
                                method_definitions
                                    .entry((file.path.clone(), owner.clone(), name.to_string()))
                                    .or_default()
                                    .push(reference.clone());
                            }
                        }
                        if kind == WorkshopSourceItemKind::Globals && !is_const_group_name {
                            index
                                .root_dependencies
                                .entry((file.path.clone(), name.to_string()))
                                .or_insert_with(|| WarmDefinitionDependency {
                                    file: file.path.clone(),
                                    source_spans: container.source_spans.clone(),
                                });
                        }
                    }
                }

                if tokens
                    .get(token_index + 1)
                    .is_some_and(|next| next.kind == TokenKind::Colon)
                {
                    if let Some(container) =
                        containing.filter(|item| item.kind == WorkshopSourceItemKind::Struct)
                    {
                        let owner = container.name.clone();
                        let reference = definition_reference(file, token, container, name)?;
                        if let Some(type_name) =
                            field_types.get(&(file.path.clone(), owner.clone(), name.to_string()))
                        {
                            let alias_owner =
                                format!("{}.{}", module_alias_for_language_path(&file.path), owner);
                            for key in [
                                (owner.clone(), name.to_string()),
                                (alias_owner, name.to_string()),
                            ] {
                                field_candidates
                                    .entry(key)
                                    .or_default()
                                    .push((type_name.clone(), reference.clone()));
                            }
                        }
                    }
                }
            }

            let layout = parse_top_level_type_layout(&file.source)?;
            let group_items = completion_items
                .iter()
                .filter(|item| {
                    item.file == file.path
                        && matches!(
                            item.kind.as_str(),
                            "constant_group" | "constant_group_member"
                        )
                        && item
                            .scope
                            .as_ref()
                            .is_some_and(is_const_group_visibility_scope)
                })
                .collect::<Vec<_>>();
            for item in group_items {
                let group_name = item
                    .owner
                    .as_deref()
                    .unwrap_or_else(|| item.text.rsplit('.').next().unwrap_or(&item.text));
                let Some(group) = layout
                    .const_groups
                    .iter()
                    .find(|group| group.name == group_name)
                else {
                    continue;
                };
                let range = if item.kind == "constant_group" {
                    group.name_range.clone()
                } else {
                    let member_name = item.text.rsplit('.').next().unwrap_or(&item.text);
                    let Some(member) = group
                        .members
                        .iter()
                        .find(|member| member.name == member_name)
                    else {
                        continue;
                    };
                    member.name_range.clone()
                };
                let Some(token) = tokens
                    .iter()
                    .copied()
                    .find(|token| token.start == range.start && token.end == range.end)
                else {
                    continue;
                };
                let Some(container) = source_items.iter().find(|source_item| {
                    source_item.file == file.path
                        && source_item.kind == WorkshopSourceItemKind::Globals
                        && source_item.source_spans.iter().any(|span| {
                            span.start as usize <= range.start && range.end <= span.end as usize
                        })
                }) else {
                    continue;
                };
                let reference = definition_reference(file, token, container, &item.text)?;
                let scope = item.scope.as_ref().expect("scoped constant group item");
                index
                    .scoped_qualified
                    .entry((scope.file.clone(), item.text.clone()))
                    .or_default()
                    .push(reference);
            }
        }
        for (key, candidates) in field_candidates {
            let [(type_name, reference)] = candidates.as_slice() else {
                continue;
            };
            index
                .fields
                .insert(key.clone(), (type_name.clone(), reference.clone()));
            index.field_dependencies.insert(
                key,
                WarmDefinitionDependency {
                    file: reference.file.clone(),
                    source_spans: source_items
                        .iter()
                        .find(|item| {
                            item.file == reference.file
                                && item.name == reference.containing_name
                                && item.kind == reference.containing_kind
                                && item.signature == reference.containing_signature
                        })
                        .map(|item| item.source_spans.clone())
                        .unwrap_or_default(),
                },
            );
        }
        for item in completion_items.iter().filter(|item| {
            item.text.contains('.') && matches!(item.kind.as_str(), "field" | "method")
        }) {
            let name = item.text.rsplit('.').next().unwrap_or(&item.text);
            let reference = if item.kind == "field" {
                let owner = item.owner.as_ref().map(|owner| {
                    workshop_base_type_name(owner)
                        .rsplit('.')
                        .next()
                        .unwrap_or(owner)
                        .to_string()
                });
                owner.and_then(|owner| {
                    let alias_owner =
                        format!("{}.{}", module_alias_for_language_path(&item.file), owner);
                    index
                        .fields
                        .get(&(alias_owner, name.to_string()))
                        .or_else(|| index.fields.get(&(owner, name.to_string())))
                        .map(|(_, reference)| reference.clone())
                })
            } else {
                item.owner.as_ref().and_then(|owner| {
                    let owner = workshop_base_type_name(owner)
                        .rsplit('.')
                        .next()
                        .unwrap_or(owner);
                    method_definitions
                        .get(&(item.file.clone(), owner.to_string(), name.to_string()))
                        .and_then(|references| {
                            (references.len() == 1).then(|| references[0].clone())
                        })
                })
            };
            if let Some(reference) = reference {
                index
                    .qualified
                    .entry(item.text.clone())
                    .or_default()
                    .push(reference);
            }
        }
        Ok(index)
    }

    fn definition(
        &self,
        symbol: &str,
        request_file: &str,
        allow_const_group_route: bool,
    ) -> Option<WarmDefinitionResolution> {
        let segments = symbol.split('.').collect::<Vec<_>>();
        if allow_const_group_route {
            if let Some(references) = self
                .scoped_qualified
                .get(&(request_file.to_string(), symbol.to_string()))
            {
                return Some(WarmDefinitionResolution {
                    references: references.clone(),
                    dependencies: Vec::new(),
                });
            }
        }
        if let Some(references) = self.qualified.get(symbol) {
            let dependencies = segments.first().and_then(|root| {
                self.root_dependencies
                    .get(&(request_file.to_string(), (*root).to_string()))
                    .cloned()
            });
            return Some(WarmDefinitionResolution {
                references: references.clone(),
                dependencies: dependencies.into_iter().collect(),
            });
        }
        if let [name] = segments.as_slice() {
            return Some(WarmDefinitionResolution {
                references: self.simple.get(*name)?.clone(),
                dependencies: Vec::new(),
            });
        }
        let root = *segments.first()?;
        let mut dependencies = Vec::new();
        let root_binding = self
            .root_types
            .get(&(request_file.to_string(), root.to_string()))
            .map(|type_name| {
                (
                    (request_file.to_string(), root.to_string()),
                    type_name.clone(),
                )
            })
            .or_else(|| {
                let mut candidates = self.root_types.iter().filter(|((_, name), _)| name == root);
                let candidate = candidates.next()?;
                candidates
                    .next()
                    .is_none()
                    .then(|| (candidate.0.clone(), candidate.1.clone()))
            });
        let mut type_name = if let Some((root_key, type_name)) = root_binding {
            if let Some(dependency) = self.root_dependencies.get(&root_key) {
                dependencies.push(dependency.clone());
            }
            type_name
        } else if self.struct_names.contains(root) {
            root.to_string()
        } else {
            return None;
        };
        let mut definition = None;
        for field_name in &segments[1..] {
            let owner = workshop_base_type_name(&type_name).to_string();
            let (field_type, reference) = self
                .fields
                .get(&(owner.clone(), (*field_name).to_string()))
                .or_else(|| {
                    let short_owner = owner.rsplit('.').next()?;
                    self.fields
                        .get(&(short_owner.to_string(), (*field_name).to_string()))
                })?;
            type_name = field_type.clone();
            if let Some(dependency) = self
                .field_dependencies
                .get(&(owner, (*field_name).to_string()))
            {
                dependencies.push(dependency.clone());
            }
            definition = Some(reference.clone());
        }
        Some(WarmDefinitionResolution {
            references: vec![definition?],
            dependencies,
        })
    }
}

fn definition_reference(
    file: &WorkshopSourceFile,
    token: Token,
    container: &WorkshopSourceItem,
    symbol: &str,
) -> Result<WorkshopReference, String> {
    Ok(WorkshopReference {
        symbol: symbol.to_string(),
        kind: WorkshopReferenceKind::Definition,
        file: file.path.clone(),
        source_span: stasis_compiler::frontend::workshop::WorkshopSourceSpan {
            start: u32::try_from(token.start)
                .map_err(|_| "definition start exceeds u32".to_string())?,
            end: u32::try_from(token.end).map_err(|_| "definition end exceeds u32".to_string())?,
        },
        containing_kind: container.kind,
        containing_name: container.name.clone(),
        containing_signature: container.signature.clone(),
        containing_source_hash: container.source_hash.clone(),
    })
}

fn module_alias_for_language_path(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let raw = name.strip_suffix(".stasis").unwrap_or(name);
    let mut alias = raw
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || byte == b'_' {
                char::from(byte)
            } else {
                '_'
            }
        })
        .collect::<String>();
    if alias.is_empty() || alias.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        alias.insert(0, '_');
    }
    alias
}

struct LanguageHierarchyIndex {
    revision: WorkspaceRevision,
    files: Vec<WorkshopSourceFile>,
    call_hierarchy_items: Vec<WorkshopHierarchyItem>,
    call_hierarchy_edges: Vec<WorkshopCallHierarchyEdge>,
    type_hierarchy_items: Vec<WorkshopHierarchyItem>,
    type_hierarchy_edges: Vec<WorkshopTypeHierarchyEdge>,
}

struct LanguageInlayIndex {
    revision: WorkspaceRevision,
    files: Vec<WorkshopSourceFile>,
    hints: Vec<WorkshopInlayHint>,
}

#[derive(Clone, Default)]
pub struct LanguageCompletionSnapshot {
    source_items: Vec<WorkshopSourceItem>,
    source_files: Vec<WorkshopSourceFile>,
}

impl LanguageCompletionSnapshot {
    pub fn new(
        source_items: Vec<WorkshopSourceItem>,
        source_files: Vec<WorkshopSourceFile>,
    ) -> Self {
        Self {
            source_items,
            source_files,
        }
    }

    pub fn query_with_index(
        &self,
        mut index: CompletionIndex,
        buffer: &str,
        cursor: usize,
        limit: usize,
        context: &CompletionContext,
    ) -> CompletionQuery {
        let mut effective_context = context.clone();
        if effective_context.expected_type.is_none() {
            effective_context.expected_type =
                completion_expected_type(buffer, cursor).unwrap_or_default();
        }
        let overlay = if effective_context.owner.is_none() {
            overlay_document_completion_items(
                &self.source_items,
                &self.source_files,
                buffer,
                cursor,
                &mut effective_context,
            )
        } else {
            overlay_completion_items(
                &self.source_items,
                &self.source_files,
                buffer,
                &effective_context,
            )
        };
        if let Some(items) = overlay {
            index.retain(|item| !completion_item_belongs_to_context(item, &effective_context));
            index.extend(items.iter().map(shared_completion_item));
        }
        index.query_with_context(buffer, cursor, limit, &effective_context)
    }
}

#[derive(Clone, Default)]
pub struct LanguageNavigationSnapshot {
    files: Vec<WorkshopSourceFile>,
}

impl LanguageNavigationSnapshot {
    pub fn new(files: Vec<WorkshopSourceFile>) -> Self {
        Self { files }
    }

    pub fn references(&self, symbol: &str, limit: usize) -> Result<Vec<WorkshopReference>, String> {
        find_workshop_references(&self.files, symbol, limit)
    }
}

pub struct LanguageService {
    documents: WorkspaceDocuments,
    compiler: Compiler,
    project_root: String,
    language_index: Option<LanguageIndex>,
    language_index_error: Option<(WorkspaceRevision, String)>,
    hierarchy_index: Option<LanguageHierarchyIndex>,
    hierarchy_index_error: Option<(WorkspaceRevision, String)>,
    inlay_index: Option<LanguageInlayIndex>,
    inlay_index_error: Option<(WorkspaceRevision, String)>,
    live: LiveSessionBroker,
}

impl LanguageService {
    pub fn new(project_root: impl Into<String>) -> Result<Self, String> {
        let project_root = project_root.into().replace('\\', "/");
        let mut compiler = Compiler::new();
        compiler.set_project_root(project_root.clone())?;
        Ok(Self {
            documents: WorkspaceDocuments::default(),
            compiler,
            project_root,
            language_index: None,
            language_index_error: None,
            hierarchy_index: None,
            hierarchy_index_error: None,
            inlay_index: None,
            inlay_index_error: None,
            live: LiveSessionBroker::default(),
        })
    }

    pub fn snapshot(&self) -> WorkspaceSnapshot {
        self.documents.snapshot()
    }

    pub fn publish_live_observations(&mut self, batch: LiveObservationBatch) {
        self.live.publish(batch);
    }

    pub fn clear_live_observations(&mut self) {
        self.live.clear();
    }

    pub fn warm_navigation_cache(&mut self) -> Result<(), String> {
        self.language_index().map(|_| ())
    }

    pub fn set_disk_document(&mut self, path: impl Into<String>, text: impl Into<String>) {
        self.documents.set_disk_document(path, text);
    }

    pub fn remove_disk_document(&mut self, path: &str) {
        self.documents.remove_disk_document(path);
    }

    pub fn open_document(
        &mut self,
        path: impl Into<String>,
        version: i64,
        text: impl Into<String>,
    ) {
        self.documents.open_document(path, version, text);
    }

    pub fn change_document(
        &mut self,
        path: &str,
        version: i64,
        changes: &[TextChange],
    ) -> Result<(), DocumentChangeError> {
        self.documents.change_document(path, version, changes)
    }

    pub fn close_document(&mut self, path: &str) {
        self.documents.close_document(path);
    }

    pub fn diagnostics(&mut self) -> DiagnosticReport {
        let snapshot = self.documents.snapshot();
        let paths = snapshot
            .documents()
            .map(|(path, _)| path.to_string())
            .collect::<BTreeSet<_>>();
        self.compiler.retain_files(&paths);
        for (path, document) in snapshot.documents() {
            self.compiler.upsert_file(path, document.text.to_string());
        }

        let diagnostics = match self.compiler.check() {
            Ok(_) => {
                let files = snapshot
                    .documents()
                    .filter_map(|(path, document)| {
                        canonical_source_path(Some(&self.project_root), path)
                            .ok()
                            .map(|path| WorkshopSourceFile {
                                path,
                                source: document.text.to_string(),
                            })
                    })
                    .collect::<Vec<_>>();
                if files.len() == snapshot.documents().len() {
                    if let Ok(locals) = self.compiler.indexed_local_types() {
                        if let Ok(hints) = workshop_inlay_hints_from_local_types(&files, &locals) {
                            self.inlay_index = Some(LanguageInlayIndex {
                                revision: snapshot.revision(),
                                files,
                                hints,
                            });
                            self.inlay_index_error = None;
                        }
                    }
                }
                Vec::new()
            }
            Err(error) => {
                let diagnostic = self.compiler.last_source_diagnostic();
                let path = diagnostic
                    .map(|diagnostic| self.snapshot_path(&paths, &diagnostic.path))
                    .or_else(|| paths.first().cloned())
                    .unwrap_or_default();
                vec![Diagnostic {
                    path,
                    range: diagnostic
                        .map(|diagnostic| diagnostic.start..diagnostic.end)
                        .unwrap_or(0..0),
                    severity: DiagnosticSeverity::Error,
                    source: "stasis",
                    code: diagnostic
                        .map(|diagnostic| diagnostic.code.as_str().to_string())
                        .unwrap_or_else(|| "stasis.generic".to_string()),
                    message: diagnostic
                        .map(|diagnostic| diagnostic.message.clone())
                        .unwrap_or_else(|| format!("{error:?}")),
                    related: diagnostic
                        .map(|diagnostic| {
                            diagnostic
                                .related
                                .iter()
                                .map(|related| LanguageDiagnosticRelated {
                                    path: self.snapshot_path(&paths, &related.path),
                                    range: related.start..related.end,
                                    symbol: related.symbol.clone(),
                                    message: related.message.clone(),
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                }]
            }
        };
        DiagnosticReport {
            revision: snapshot.revision(),
            diagnostics,
        }
    }

    pub fn completion(
        &mut self,
        path: &str,
        byte_offset: usize,
        limit: usize,
    ) -> Result<LanguageCompletion, String> {
        let snapshot = self.documents.snapshot();
        let document = snapshot
            .document(path)
            .ok_or_else(|| format!("completion document is not indexed: '{path}'"))?;
        if byte_offset > document.text.len() || !document.text.is_char_boundary(byte_offset) {
            return Err(format!(
                "completion offset {byte_offset} is invalid for '{path}'"
            ));
        }
        let call = call_context(&document.text, byte_offset)?;
        if call.as_ref().is_some_and(|call| call.explicit_generic) {
            return Ok(LanguageCompletion {
                replacement_start: byte_offset,
                replacement_end: byte_offset,
                truncated: false,
                items: Vec::new(),
            });
        }
        let relative = canonical_source_path(Some(&self.project_root), path)?;
        let context = self.query_context(&relative, byte_offset, &document.text)?;
        let files = self.language_index()?.files.clone();
        let live_items = self
            .live
            .indexed_completion_items(&files, &document.text, byte_offset);
        let source = document.text.clone();
        let index = self.language_index()?;
        let mut completion_index = index.completion.clone();
        completion_index.extend(
            index
                .workshop_items
                .iter()
                .filter(|item| {
                    item.scope.as_ref().is_some_and(|scope| {
                        is_const_group_visibility_scope(scope) && scope.file == relative
                    }) && (item.exposure.is_public() || item.file == relative)
                        && !const_group_member_route_shadowed(
                            &index.workshop_items,
                            &relative,
                            &source,
                            byte_offset,
                            &item.text,
                        )
                })
                .map(shared_completion_item),
        );
        completion_index.extend(
            index
                .workshop_items
                .iter()
                .filter(|item| {
                    !item.exposure.is_public()
                        && item.file == relative
                        && !item
                            .scope
                            .as_ref()
                            .is_some_and(is_const_group_visibility_scope)
                })
                .map(shared_completion_item),
        );
        completion_index.extend(live_items);
        let query = completion_index.query_with_context(&source, byte_offset, limit, &context);
        let items = query
            .items
            .iter()
            .filter_map(|ranked| {
                let Some((catalog_index, catalog)) =
                    matching_workshop_completion(&index.workshop_items, ranked)
                else {
                    return Some(LanguageCompletionItem {
                        text: ranked.text.clone(),
                        kind: ranked.kind.clone(),
                        detail: ranked.detail.clone(),
                        type_name: ranked.type_name.clone(),
                        signature: None,
                        documentation: None,
                        insert_text: ranked.text.clone(),
                        snippet: false,
                        additional_text_edits: Vec::new(),
                        resolve_data: None,
                    });
                };
                let catalog =
                    project_completion_item(catalog, call.as_ref(), &source, index, &context);
                let (insert_text, snippet) =
                    completion_insert_text(&catalog, &source, query.replacement_end);
                Some(LanguageCompletionItem {
                    text: ranked.text.clone(),
                    kind: catalog.kind.clone(),
                    detail: catalog.detail.clone(),
                    type_name: catalog.type_name.clone(),
                    signature: catalog.signature.clone(),
                    documentation: None,
                    insert_text,
                    snippet,
                    additional_text_edits: Vec::new(),
                    resolve_data: Some(CompletionResolveData {
                        revision: index.revision,
                        catalog_index,
                    }),
                })
            })
            .collect();
        Ok(LanguageCompletion {
            replacement_start: query.replacement_start,
            replacement_end: query.replacement_end,
            truncated: query.truncated,
            items,
        })
    }

    pub fn resolve_completion(
        &mut self,
        path: &str,
        data: CompletionResolveData,
    ) -> Result<Option<LanguageCompletionResolution>, String> {
        let relative = canonical_source_path(Some(&self.project_root), path)?;
        let current_revision = self.documents.snapshot().revision();
        let index = self.language_index()?;
        if index.revision != data.revision {
            return Ok(None);
        }
        let Some(item) = index.workshop_items.get(data.catalog_index) else {
            return Ok(None);
        };
        let documentation = documentation_for_completion(index, item);
        let additional_text_edits = if current_revision == index.revision {
            let reachable = workshop_reachable_files(&index.files, Path::new(&relative))
                .map(|files| {
                    files
                        .into_iter()
                        .map(|file| file.path)
                        .collect::<BTreeSet<_>>()
                })
                .unwrap_or_default();
            completion_import_edit(path, &relative, &reachable, item)
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        Ok(Some(LanguageCompletionResolution {
            documentation,
            additional_text_edits,
        }))
    }

    pub fn hover(&mut self, path: &str, byte_offset: usize) -> Result<Option<HoverInfo>, String> {
        let snapshot = self.documents.snapshot();
        let document = snapshot
            .document(path)
            .ok_or_else(|| format!("hover document is not indexed: '{path}'"))?;
        let Some(range) = identifier_path_range(&document.text, byte_offset) else {
            return Ok(None);
        };
        let call = call_context(&document.text, byte_offset)?;
        if call.as_ref().is_some_and(|call| call.explicit_generic) {
            return Ok(None);
        }
        let symbol = document.text[range.clone()].to_string();
        let relative = canonical_source_path(Some(&self.project_root), path)?;
        let context = self.query_context(&relative, byte_offset, &document.text)?;
        let index = self.language_index()?;
        let mut matches = index
            .workshop_items
            .iter()
            .filter(|item| {
                item.text == symbol
                    && workshop_completion_visible(item, &context)
                    && (item.kind != "constant_group_member"
                        || !const_group_member_route_shadowed(
                            &index.workshop_items,
                            &relative,
                            &document.text,
                            byte_offset,
                            &symbol,
                        ))
            })
            .collect::<Vec<_>>();
        matches.sort_by_key(|item| workshop_completion_specificity(item, &context));
        let Some(primary) = matches.first().map(|item| (*item).clone()) else {
            return Ok(None);
        };
        let mut signatures = if let Some(call) = call.as_ref() {
            matches
                .iter()
                .filter_map(|item| {
                    hover_signature(item, Some(call), &document.text, index, &context)
                })
                .collect::<Vec<_>>()
        } else {
            item_signature(&primary).into_iter().collect()
        };
        signatures.sort();
        signatures.dedup();
        let documentation = documentation_for_completion(index, &primary);
        let live_owner = if matches!(primary.kind.as_str(), "global" | "field" | "state_path") {
            index
                .files
                .iter()
                .find(|file| file.path == primary.file)
                .map(|file| (primary.file.clone(), file.source.clone()))
        } else {
            None
        };
        let live_value = live_owner.and_then(|(owner_file, owner_source)| {
            self.live.compatible_value(
                &symbol,
                primary.type_name.as_deref(),
                &owner_file,
                &owner_source,
            )
        });
        Ok(Some(HoverInfo {
            range,
            symbol,
            kind: primary.kind.clone(),
            type_name: primary.type_name.clone(),
            owner: primary.owner.clone(),
            signatures,
            documentation,
            live_value,
        }))
    }

    pub fn signature_help(
        &mut self,
        path: &str,
        byte_offset: usize,
    ) -> Result<Option<SignatureHelp>, String> {
        let snapshot = self.documents.snapshot();
        let document = snapshot
            .document(path)
            .ok_or_else(|| format!("signature document is not indexed: '{path}'"))?;
        let Some(call) = call_context(&document.text, byte_offset)? else {
            return Ok(None);
        };
        if call.explicit_generic {
            return Ok(None);
        }
        let relative = canonical_source_path(Some(&self.project_root), path)?;
        let context = self.query_context(&relative, byte_offset, &document.text)?;
        let index = self.language_index()?;
        let mut signatures = index
            .workshop_items
            .iter()
            .filter(|item| item.text == call.target && workshop_completion_visible(item, &context))
            .filter_map(|item| {
                let signature = signature_for_call(item, &call, &document.text, index, &context)?;
                Some(SignatureInformation {
                    parameters: signature_parameters(&signature),
                    documentation: documentation_for_completion(index, item),
                    label: signature,
                })
            })
            .collect::<Vec<_>>();
        signatures.sort_by(|left, right| left.label.cmp(&right.label));
        signatures.dedup_by(|left, right| left.label == right.label);
        if signatures.is_empty() {
            return Ok(None);
        }
        let active_signature = signatures
            .iter()
            .position(|signature| call.active_parameter < signature.parameters.len())
            .unwrap_or(0);
        Ok(Some(SignatureHelp {
            signatures,
            active_signature,
            active_parameter: call.active_parameter,
        }))
    }

    pub fn definition(
        &mut self,
        path: &str,
        byte_offset: usize,
    ) -> Result<Vec<LanguageLocation>, String> {
        let snapshot = self.documents.snapshot();
        let document = snapshot
            .document(path)
            .ok_or_else(|| format!("navigation document is not indexed: '{path}'"))?;
        let Some(symbol) = reference_symbol_at(&document.text, byte_offset) else {
            return Ok(Vec::new());
        };
        let project_root = self.project_root.clone();
        let relative = canonical_source_path(Some(&self.project_root), path)?;
        let cached_group_route_shadowed = self.language_index.as_ref().is_some_and(|index| {
            const_group_member_route_shadowed(
                &index.workshop_items,
                &relative,
                &document.text,
                byte_offset,
                &symbol,
            )
        });
        let has_scoped_candidate = self.language_index.as_ref().is_some_and(|index| {
            index.workshop_items.iter().any(|item| {
                item.text == symbol
                    && matches!(
                        item.kind.as_str(),
                        "local" | "parameter" | "generic_parameter"
                    )
                    && item
                        .scope
                        .as_ref()
                        .is_some_and(|scope| scope.file == relative)
            })
        });
        if !has_scoped_candidate {
            if let Some(locations) = self.language_index.as_ref().and_then(|index| {
                definition_reference_symbols(&index.workshop_items, &symbol)
                    .into_iter()
                    .find_map(|candidate| {
                        let resolution = index.definitions.definition(
                            &candidate,
                            &relative,
                            !(cached_group_route_shadowed && candidate == symbol),
                        )?;
                        (resolution.references.len() == 1)
                            .then(|| {
                                remap_definition_locations(
                                    &project_root,
                                    &snapshot,
                                    index,
                                    &resolution,
                                )
                            })
                            .flatten()
                    })
            }) {
                return Ok(locations);
            }
        }
        let context = self.query_context(&relative, byte_offset, &document.text)?;
        let call = call_context(&document.text, byte_offset)?;
        let index = self.language_index()?;
        let group_route_shadowed = const_group_member_route_shadowed(
            &index.workshop_items,
            &relative,
            &document.text,
            byte_offset,
            &symbol,
        );
        if let Some(call) = call.as_ref().filter(|call| !call.explicit_generic) {
            let reachable = workshop_reachable_files(&index.files, Path::new(&relative))?
                .into_iter()
                .map(|file| file.path)
                .collect::<BTreeSet<_>>();
            let mut candidates = index
                .workshop_items
                .iter()
                .filter(|item| item.text == call.target)
                .filter(|item| item.file == relative || reachable.contains(&item.file))
                .filter(|item| workshop_completion_visible(item, &context))
                .filter(|item| {
                    signature_for_call(item, call, &document.text, index, &context).is_some()
                })
                .collect::<Vec<_>>();
            candidates.sort_by_key(|item| workshop_completion_specificity(item, &context));
            if let [primary] = candidates.as_slice() {
                let short_name = call.target.rsplit('.').next().unwrap_or(&call.target);
                let references = index
                    .definitions
                    .simple
                    .get(short_name)
                    .into_iter()
                    .flatten()
                    .filter(|reference| reference.file == primary.file)
                    .filter(|reference| {
                        primary
                            .signature
                            .as_deref()
                            .is_none_or(|signature| reference.containing_signature == signature)
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                if !references.is_empty() {
                    let resolution = WarmDefinitionResolution {
                        references,
                        dependencies: Vec::new(),
                    };
                    if let Some(locations) =
                        remap_definition_locations(&project_root, &snapshot, index, &resolution)
                    {
                        return Ok(locations);
                    }
                }
            }
        }
        if !has_scoped_candidate {
            if let Some(locations) = {
                definition_reference_symbols(&index.workshop_items, &symbol)
                    .into_iter()
                    .find_map(|candidate| {
                        if group_route_shadowed && candidate == symbol {
                            return None;
                        }
                        index
                            .definitions
                            .definition(&candidate, &relative, true)
                            .and_then(|resolution| {
                                remap_definition_locations(
                                    &project_root,
                                    &snapshot,
                                    index,
                                    &resolution,
                                )
                            })
                    })
            } {
                return Ok(locations);
            }
        }
        if let Some(location) = scoped_binding_definition(
            &project_root,
            index,
            &relative,
            &document.text,
            byte_offset,
            &symbol,
            &context,
        )? {
            return Ok(vec![location]);
        }
        for candidate in definition_reference_symbols(&index.workshop_items, &symbol) {
            if group_route_shadowed && candidate == symbol {
                continue;
            }
            if let Some(resolution) = index.definitions.definition(&candidate, &relative, true) {
                if let Some(locations) =
                    remap_definition_locations(&project_root, &snapshot, index, &resolution)
                {
                    return Ok(locations);
                }
            }
        }
        let mut locations = Vec::new();
        for candidate in definition_reference_symbols(&index.workshop_items, &symbol) {
            if group_route_shadowed && candidate == symbol {
                continue;
            }
            for reference in find_workshop_references(&index.files, &candidate, 256)? {
                if reference.kind != WorkshopReferenceKind::Definition {
                    continue;
                }
                let location = LanguageLocation {
                    path: absolute_source_path(&project_root, &reference.file),
                    range: reference.source_span.start as usize..reference.source_span.end as usize,
                };
                if !locations.contains(&location) {
                    locations.push(location);
                }
            }
        }
        Ok(locations)
    }

    pub fn references(
        &mut self,
        path: &str,
        byte_offset: usize,
        include_declaration: bool,
    ) -> Result<Vec<LanguageLocation>, String> {
        Ok(self
            .symbol_references(path, byte_offset)?
            .into_iter()
            .filter_map(|(kind, location)| {
                (include_declaration || kind != WorkshopReferenceKind::Definition)
                    .then_some(location)
            })
            .collect())
    }

    pub fn document_symbols(&mut self, path: &str) -> Result<Vec<LanguageSymbol>, String> {
        let relative = canonical_source_path(Some(&self.project_root), path)?;
        let project_root = self.project_root.clone();
        Ok(self
            .language_index()?
            .symbols
            .iter()
            .filter(|symbol| symbol.file == relative)
            .map(|symbol| language_symbol(&project_root, symbol))
            .collect())
    }

    pub fn workspace_symbols(
        &mut self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<LanguageSymbol>, String> {
        let query = query.to_ascii_lowercase();
        let project_root = self.project_root.clone();
        Ok(self
            .language_index()?
            .symbols
            .iter()
            .filter(|symbol| symbol.exposure.is_public())
            .filter(|symbol| {
                query.is_empty()
                    || symbol.name.to_ascii_lowercase().contains(&query)
                    || symbol.signature.to_ascii_lowercase().contains(&query)
            })
            .take(limit.clamp(1, 256))
            .map(|symbol| language_symbol(&project_root, symbol))
            .collect())
    }

    pub fn prepare_rename(
        &mut self,
        path: &str,
        byte_offset: usize,
    ) -> Result<RenamePreparation, String> {
        let relative = canonical_source_path(Some(&self.project_root), path)?;
        let files = self.current_language_index()?.files.clone();
        let prepared = prepare_workshop_rename(&files, &relative, byte_offset)?;
        Ok(RenamePreparation {
            range: prepared.request_span.start as usize..prepared.request_span.end as usize,
            placeholder: prepared.name,
            kind: prepared.kind,
            owner: prepared.owner,
        })
    }

    pub fn rename(
        &mut self,
        path: &str,
        byte_offset: usize,
        new_name: &str,
    ) -> Result<RenamePlan, String> {
        let snapshot = self.documents.snapshot();
        let relative = canonical_source_path(Some(&self.project_root), path)?;
        let index = self.current_language_index()?;
        let files = index.files.clone();
        let workshop_items = index.workshop_items.clone();
        let (mut after, mut plan) = plan_workshop_rename(&files, &relative, byte_offset, new_name)?;
        let mut receiver_edits = Vec::new();
        if matches!(plan.kind.as_str(), "function" | "method") {
            for candidate in receiver_function_reference_symbols(&workshop_items, &plan.old_name) {
                if candidate == plan.old_name {
                    continue;
                }
                for reference in find_workshop_references(&files, &candidate, 256)? {
                    let start = reference
                        .source_span
                        .end
                        .checked_sub(
                            u32::try_from(plan.old_name.len())
                                .map_err(|_| "rename target name length exceeds u32".to_string())?,
                        )
                        .ok_or_else(|| {
                            "receiver rename reference is shorter than its name".to_string()
                        })? as usize;
                    let end = reference.source_span.end as usize;
                    let Some(file) = files.iter().find(|file| file.path == reference.file) else {
                        continue;
                    };
                    if file.source.get(start..end) != Some(plan.old_name.as_str()) {
                        continue;
                    }
                    if plan.edits.iter().any(|edit| {
                        edit.file == reference.file
                            && edit.source_span.start as usize == start
                            && edit.source_span.end as usize == end
                    }) || receiver_edits.iter().any(
                        |edit: &stasis_compiler::frontend::workshop::WorkshopRenameEdit| {
                            edit.file == reference.file
                                && edit.source_span.start as usize == start
                                && edit.source_span.end as usize == end
                        },
                    ) {
                        continue;
                    }
                    receiver_edits.push(stasis_compiler::frontend::workshop::WorkshopRenameEdit {
                        file: reference.file,
                        source_span: stasis_compiler::frontend::workshop::WorkshopSourceSpan {
                            start: u32::try_from(start)
                                .map_err(|_| "receiver rename start exceeds u32".to_string())?,
                            end: u32::try_from(end)
                                .map_err(|_| "receiver rename end exceeds u32".to_string())?,
                        },
                        new_text: plan.new_name.clone(),
                    });
                }
            }
        }
        if !receiver_edits.is_empty() {
            plan.edits.extend(receiver_edits);
            after = apply_workshop_rename_edits(&files, &plan.edits)?;
        }
        let mut validator = Compiler::new();
        validator.set_project_root(self.project_root.clone())?;
        for file in &after {
            validator.upsert_file(file.path.clone(), file.source.clone());
        }
        if let Err(error) = validator.check() {
            let detail = validator
                .last_source_diagnostic()
                .map(|diagnostic| {
                    format!(
                        "{}:{}..{}: {}",
                        diagnostic.path, diagnostic.start, diagnostic.end, diagnostic.message
                    )
                })
                .unwrap_or_else(|| format!("{error:?}"));
            return Err(format!("rename would not compile: {detail}"));
        }
        let mut edits = plan
            .edits
            .into_iter()
            .map(|edit| RenameEdit {
                path: absolute_source_path(&self.project_root, &edit.file),
                range: edit.source_span.start as usize..edit.source_span.end as usize,
                new_text: edit.new_text,
            })
            .collect::<Vec<_>>();
        edits.sort_by_key(|edit| (edit.path.clone(), edit.range.start, edit.range.end));
        Ok(RenamePlan {
            revision: snapshot.revision(),
            old_name: plan.old_name,
            new_name: plan.new_name,
            kind: plan.kind,
            owner: plan.owner,
            edits,
        })
    }

    pub fn code_actions(
        &mut self,
        path: &str,
        requested_kinds: &[String],
    ) -> Result<Vec<LanguageCodeAction>, String> {
        let quick_fix_requested = requested_kinds.is_empty()
            || requested_kinds
                .iter()
                .any(|kind| "quickfix".starts_with(kind));
        let organize_requested = requested_kinds.is_empty()
            || requested_kinds
                .iter()
                .any(|kind| "source.organizeImports".starts_with(kind));
        let mut actions = Vec::new();
        if quick_fix_requested {
            actions.extend(self.diagnostic_quick_fixes(path)?);
        }
        if !organize_requested {
            return Ok(actions);
        }
        let relative = canonical_source_path(Some(&self.project_root), path)?;
        let project_root = self.project_root.clone();
        let files = match self.current_language_index() {
            Ok(index) => index.files.clone(),
            Err(_) => return Ok(actions),
        };
        let Some(change) = organize_workshop_imports(&files, &relative)? else {
            return Ok(actions);
        };
        let mut candidate = files;
        let candidate_file = candidate
            .iter_mut()
            .find(|file| file.path == change.file)
            .expect("organized file remains in language index");
        candidate_file.source = change.after_source.clone();
        let mut validator = Compiler::new();
        validator.set_project_root(project_root.clone())?;
        for file in candidate {
            validator.upsert_file(file.path, file.source);
        }
        if validator.check().is_err() {
            return Ok(actions);
        }
        actions.push(LanguageCodeAction {
            title: "Organize Stasis imports".to_string(),
            kind: "source.organizeImports".to_string(),
            preferred: true,
            diagnostic_code: None,
            diagnostic_origin: None,
            edits: vec![RenameEdit {
                path: absolute_source_path(&project_root, &change.file),
                range: 0..change.before_source.len(),
                new_text: change.after_source,
            }],
        });
        Ok(actions)
    }

    pub fn prepare_call_hierarchy(
        &mut self,
        path: &str,
        byte_offset: usize,
    ) -> Result<Vec<LanguageHierarchyItem>, String> {
        self.prepare_hierarchy(path, byte_offset, LanguageHierarchyKind::Function)
    }

    pub fn incoming_calls(
        &mut self,
        symbol_id: &str,
    ) -> Result<Vec<LanguageCallHierarchyRelation>, String> {
        let snapshot = self.documents.snapshot();
        let project_root = self.project_root.clone();
        let index = self.hierarchy_index()?;
        let mut grouped = BTreeMap::<String, Vec<LanguageLocation>>::new();
        for edge in index
            .call_hierarchy_edges
            .iter()
            .filter(|edge| edge.callee_symbol_id == symbol_id)
        {
            if let Some(location) = remap_hierarchy_span(
                &project_root,
                &snapshot,
                &index.files,
                &index.call_hierarchy_items,
                &edge.caller_symbol_id,
                edge.call_span.start as usize..edge.call_span.end as usize,
            ) {
                grouped
                    .entry(edge.caller_symbol_id.clone())
                    .or_default()
                    .push(location);
            }
        }
        Ok(grouped
            .into_iter()
            .filter_map(|(caller, from_ranges)| {
                let item = index
                    .call_hierarchy_items
                    .iter()
                    .find(|item| item.symbol_id == caller)?;
                Some(LanguageCallHierarchyRelation {
                    item: remap_hierarchy_item(
                        &project_root,
                        &snapshot,
                        &index.files,
                        item,
                        LanguageHierarchyKind::Function,
                    )?,
                    from_ranges,
                })
            })
            .collect())
    }

    pub fn outgoing_calls(
        &mut self,
        symbol_id: &str,
    ) -> Result<Vec<LanguageCallHierarchyRelation>, String> {
        let snapshot = self.documents.snapshot();
        let project_root = self.project_root.clone();
        let index = self.hierarchy_index()?;
        let mut grouped = BTreeMap::<String, Vec<LanguageLocation>>::new();
        for edge in index
            .call_hierarchy_edges
            .iter()
            .filter(|edge| edge.caller_symbol_id == symbol_id)
        {
            if let Some(location) = remap_hierarchy_span(
                &project_root,
                &snapshot,
                &index.files,
                &index.call_hierarchy_items,
                symbol_id,
                edge.call_span.start as usize..edge.call_span.end as usize,
            ) {
                grouped
                    .entry(edge.callee_symbol_id.clone())
                    .or_default()
                    .push(location);
            }
        }
        Ok(grouped
            .into_iter()
            .filter_map(|(callee, from_ranges)| {
                let item = index
                    .call_hierarchy_items
                    .iter()
                    .find(|item| item.symbol_id == callee)?;
                Some(LanguageCallHierarchyRelation {
                    item: remap_hierarchy_item(
                        &project_root,
                        &snapshot,
                        &index.files,
                        item,
                        LanguageHierarchyKind::Function,
                    )?,
                    from_ranges,
                })
            })
            .collect())
    }

    pub fn prepare_type_hierarchy(
        &mut self,
        path: &str,
        byte_offset: usize,
    ) -> Result<Vec<LanguageHierarchyItem>, String> {
        self.prepare_hierarchy(path, byte_offset, LanguageHierarchyKind::Struct)
    }

    /// Stasis has composition, not inheritance. Supertypes are the structs that contain this type.
    pub fn type_supertypes(
        &mut self,
        symbol_id: &str,
    ) -> Result<Vec<LanguageHierarchyItem>, String> {
        self.related_types(symbol_id, true)
    }

    /// Stasis has composition, not inheritance. Subtypes are the component structs this type contains.
    pub fn type_subtypes(&mut self, symbol_id: &str) -> Result<Vec<LanguageHierarchyItem>, String> {
        self.related_types(symbol_id, false)
    }

    fn prepare_hierarchy(
        &mut self,
        path: &str,
        byte_offset: usize,
        kind: LanguageHierarchyKind,
    ) -> Result<Vec<LanguageHierarchyItem>, String> {
        let snapshot = self.documents.snapshot();
        let document = snapshot
            .document(path)
            .ok_or_else(|| format!("hierarchy document is not indexed: '{path}'"))?;
        let Some(symbol) = reference_symbol_at(&document.text, byte_offset) else {
            return Ok(Vec::new());
        };
        let name = symbol.rsplit('.').next().unwrap_or(&symbol);
        let project_root = self.project_root.clone();
        let index = self.hierarchy_index()?;
        let items = match kind {
            LanguageHierarchyKind::Function => &index.call_hierarchy_items,
            LanguageHierarchyKind::Struct => &index.type_hierarchy_items,
        };
        Ok(items
            .iter()
            .filter(|item| item.name == name)
            .filter_map(|item| {
                remap_hierarchy_item(&project_root, &snapshot, &index.files, item, kind)
            })
            .collect())
    }

    fn related_types(
        &mut self,
        symbol_id: &str,
        containers: bool,
    ) -> Result<Vec<LanguageHierarchyItem>, String> {
        let snapshot = self.documents.snapshot();
        let project_root = self.project_root.clone();
        let index = self.hierarchy_index()?;
        let related = index
            .type_hierarchy_edges
            .iter()
            .filter_map(|edge| {
                if containers && edge.component_symbol_id == symbol_id {
                    Some(edge.container_symbol_id.as_str())
                } else if !containers && edge.container_symbol_id == symbol_id {
                    Some(edge.component_symbol_id.as_str())
                } else {
                    None
                }
            })
            .collect::<BTreeSet<_>>();
        Ok(index
            .type_hierarchy_items
            .iter()
            .filter(|item| related.contains(item.symbol_id.as_str()))
            .filter_map(|item| {
                remap_hierarchy_item(
                    &project_root,
                    &snapshot,
                    &index.files,
                    item,
                    LanguageHierarchyKind::Struct,
                )
            })
            .collect())
    }

    fn diagnostic_quick_fixes(&mut self, path: &str) -> Result<Vec<LanguageCodeAction>, String> {
        let report = self.diagnostics();
        let Some(published) = report
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.path == path)
        else {
            return Ok(Vec::new());
        };
        let Some(diagnostic) = self.compiler.last_source_diagnostic().cloned() else {
            return Ok(Vec::new());
        };
        if published.code != diagnostic.code.as_str() || diagnostic.fixes.is_empty() {
            return Ok(Vec::new());
        }

        let snapshot = self.documents.snapshot();
        let project_root = self.project_root.clone();
        let files = snapshot
            .documents()
            .map(|(path, document)| {
                Ok(WorkshopSourceFile {
                    path: canonical_source_path(Some(&project_root), path)?,
                    source: document.text.to_string(),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let mut actions = Vec::new();
        for fix in diagnostic.fixes {
            let Some(candidate) = apply_diagnostic_fix(&files, &fix.edits) else {
                continue;
            };
            let mut validator = Compiler::new();
            validator.set_project_root(project_root.clone())?;
            for file in &candidate {
                validator.upsert_file(file.path.clone(), file.source.clone());
            }
            if validator.check().is_err() {
                continue;
            }
            actions.push(LanguageCodeAction {
                title: fix.title,
                kind: "quickfix".to_string(),
                preferred: true,
                diagnostic_code: Some(diagnostic.code.as_str().to_string()),
                diagnostic_origin: Some(LanguageDiagnosticOrigin {
                    path: published.path.clone(),
                    range: diagnostic.start..diagnostic.end,
                }),
                edits: fix
                    .edits
                    .into_iter()
                    .map(|edit| RenameEdit {
                        path: absolute_source_path(&project_root, &edit.path),
                        range: edit.start..edit.end,
                        new_text: edit.new_text,
                    })
                    .collect(),
            });
        }
        Ok(actions)
    }

    pub fn semantic_tokens(&mut self, path: &str) -> Result<Vec<LanguageSemanticToken>, String> {
        let snapshot = self.documents.snapshot();
        let current = snapshot
            .document(path)
            .ok_or_else(|| format!("semantic-token document is not indexed: '{path}'"))?
            .text
            .clone();
        let relative = canonical_source_path(Some(&self.project_root), path)?;
        let index = self.language_index()?;
        let indexed = index
            .files
            .iter()
            .find(|file| file.path == relative)
            .ok_or_else(|| format!("semantic-token file is not indexed: '{relative}'"))?;
        let tokens = workshop_semantic_tokens(&index.files, &relative)?;
        Ok(remap_semantic_tokens(
            &indexed.source,
            &current,
            tokens.into_iter().map(|token| LanguageSemanticToken {
                range: token.source_span.start as usize..token.source_span.end as usize,
                kind: token.kind,
            }),
        ))
    }

    pub fn inlay_hints(&mut self, path: &str) -> Result<Vec<LanguageInlayHint>, String> {
        let snapshot = self.documents.snapshot();
        let revision = snapshot.revision();
        let current = snapshot
            .document(path)
            .ok_or_else(|| format!("inlay-hint document is not indexed: '{path}'"))?
            .text
            .clone();
        let relative = canonical_source_path(Some(&self.project_root), path)?;
        let needs_rebuild = self
            .inlay_index
            .as_ref()
            .is_none_or(|index| index.revision != revision)
            && self
                .inlay_index_error
                .as_ref()
                .is_none_or(|(failed_revision, _)| *failed_revision != revision);
        if needs_rebuild {
            let files = snapshot
                .documents()
                .map(|(path, document)| {
                    Ok(WorkshopSourceFile {
                        path: canonical_source_path(Some(&self.project_root), path)?,
                        source: document.text.to_string(),
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            match workshop_inlay_hints(Some(&self.project_root), &files) {
                Ok(hints) => {
                    self.inlay_index = Some(LanguageInlayIndex {
                        revision,
                        files,
                        hints,
                    });
                    self.inlay_index_error = None;
                }
                Err(error) => self.inlay_index_error = Some((revision, error)),
            }
        }
        let Some(index) = self.inlay_index.as_ref() else {
            return Ok(Vec::new());
        };
        let Some(indexed) = index.files.iter().find(|file| file.path == relative) else {
            return Ok(Vec::new());
        };
        let regions = UnchangedRegions::new(&indexed.source, &current);
        Ok(index
            .hints
            .iter()
            .filter(|hint| hint.file == relative)
            .filter_map(|hint| {
                let anchor = regions.remap(
                    &indexed.source,
                    &current,
                    hint.source_span.start as usize..hint.source_span.end as usize,
                )?;
                let kind = match hint.kind {
                    WorkshopInlayHintKind::Type => LanguageInlayHintKind::Type,
                    WorkshopInlayHintKind::Parameter => LanguageInlayHintKind::Parameter,
                };
                Some(LanguageInlayHint {
                    position: match kind {
                        LanguageInlayHintKind::Type => anchor.end,
                        LanguageInlayHintKind::Parameter => anchor.start,
                    },
                    anchor,
                    kind,
                    label: hint.label.clone(),
                })
            })
            .collect())
    }

    pub fn folding_ranges(&self, path: &str) -> Result<Vec<LanguageFoldingRange>, String> {
        let snapshot = self.documents.snapshot();
        let document = snapshot
            .document(path)
            .ok_or_else(|| format!("folding document is not indexed: '{path}'"))?;
        Ok(workshop_folding_ranges(&document.text)?
            .into_iter()
            .map(|range| LanguageFoldingRange {
                range: range.source_span.start as usize..range.source_span.end as usize,
            })
            .collect())
    }

    pub fn selection_ranges(
        &self,
        path: &str,
        byte_offsets: &[usize],
    ) -> Result<Vec<Vec<Range<usize>>>, String> {
        let snapshot = self.documents.snapshot();
        let document = snapshot
            .document(path)
            .ok_or_else(|| format!("selection document is not indexed: '{path}'"))?;
        byte_offsets
            .iter()
            .map(|offset| {
                workshop_selection_ranges(&document.text, *offset).map(|ranges| {
                    ranges
                        .into_iter()
                        .map(|range| range.start as usize..range.end as usize)
                        .collect()
                })
            })
            .collect()
    }

    pub fn linked_edit_ranges(
        &mut self,
        path: &str,
        byte_offset: usize,
    ) -> Result<Option<Vec<Range<usize>>>, String> {
        let relative = canonical_source_path(Some(&self.project_root), path)?;
        let files = match self.current_language_index() {
            Ok(index) => index.files.clone(),
            Err(_) => return Ok(None),
        };
        Ok(
            workshop_linked_edit_ranges(&files, &relative, byte_offset)?.map(|ranges| {
                ranges
                    .into_iter()
                    .map(|range| range.start as usize..range.end as usize)
                    .collect()
            }),
        )
    }

    fn symbol_references(
        &mut self,
        path: &str,
        byte_offset: usize,
    ) -> Result<Vec<(WorkshopReferenceKind, LanguageLocation)>, String> {
        let snapshot = self.documents.snapshot();
        let document = snapshot
            .document(path)
            .ok_or_else(|| format!("navigation document is not indexed: '{path}'"))?;
        let symbol = reference_symbol_at(&document.text, byte_offset)
            .ok_or_else(|| "no Stasis symbol at navigation position".to_string())?;
        let relative = canonical_source_path(Some(&self.project_root), path)?;
        let project_root = self.project_root.clone();
        let index = self.language_index()?;
        let mut references = Vec::new();
        if let Some(scoped) = find_workshop_generic_parameter_references_at(
            &index.files,
            &relative,
            byte_offset,
            256,
        )? {
            return Ok(scoped
                .into_iter()
                .map(|reference| {
                    (
                        reference.kind,
                        LanguageLocation {
                            path: absolute_source_path(&project_root, &reference.file),
                            range: reference.source_span.start as usize
                                ..reference.source_span.end as usize,
                        },
                    )
                })
                .collect());
        }
        for candidate in receiver_function_reference_symbols(&index.workshop_items, &symbol) {
            for reference in find_workshop_references(&index.files, &candidate, 256)? {
                let location = LanguageLocation {
                    path: absolute_source_path(&project_root, &reference.file),
                    range: reference.source_span.start as usize..reference.source_span.end as usize,
                };
                if !references
                    .iter()
                    .any(|(kind, existing)| *kind == reference.kind && *existing == location)
                {
                    references.push((reference.kind, location));
                }
            }
        }
        Ok(references)
    }

    fn language_index(&mut self) -> Result<&LanguageIndex, String> {
        let snapshot = self.documents.snapshot();
        let revision = snapshot.revision();
        let needs_rebuild = self
            .language_index
            .as_ref()
            .is_none_or(|index| index.revision != revision)
            && self
                .language_index_error
                .as_ref()
                .is_none_or(|(failed_revision, _)| *failed_revision != revision);
        if needs_rebuild {
            let files = snapshot
                .documents()
                .map(|(path, document)| {
                    Ok(WorkshopSourceFile {
                        path: canonical_source_path(Some(&self.project_root), path)?,
                        source: document.text.to_string(),
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            let rebuilt = (|| {
                let source_items = workshop_source_items(&files)?;
                let symbols = workshop_symbols(&files)?;
                let workshop_items = workshop_completion_items(&files)?;
                let definitions =
                    WarmDefinitionIndex::build(&files, &source_items, &workshop_items)?;
                let completion_items = workshop_items
                    .iter()
                    .filter(|item| {
                        item.exposure.is_public()
                            && !item
                                .scope
                                .as_ref()
                                .is_some_and(is_const_group_visibility_scope)
                    })
                    .map(shared_completion_item)
                    .collect::<Vec<_>>();
                let mut completion = CompletionIndex::default();
                completion.replace(completion_items);
                Ok::<_, String>(LanguageIndex {
                    revision,
                    files,
                    source_items,
                    completion,
                    workshop_items,
                    symbols,
                    definitions,
                })
            })();
            match rebuilt {
                Ok(index) => {
                    self.language_index = Some(index);
                    self.language_index_error = None;
                }
                Err(error) => self.language_index_error = Some((revision, error)),
            }
        }
        if let Some(index) = self.language_index.as_ref() {
            return Ok(index);
        }
        Err(self
            .language_index_error
            .as_ref()
            .map(|(_, error)| format!("language index is unavailable: {error}"))
            .unwrap_or_else(|| "language index was not published".to_string()))
    }

    fn hierarchy_index(&mut self) -> Result<&LanguageHierarchyIndex, String> {
        let snapshot = self.documents.snapshot();
        let revision = snapshot.revision();
        let needs_rebuild = self
            .hierarchy_index
            .as_ref()
            .is_none_or(|index| index.revision != revision)
            && self
                .hierarchy_index_error
                .as_ref()
                .is_none_or(|(failed_revision, _)| *failed_revision != revision);
        if needs_rebuild {
            let files = snapshot
                .documents()
                .map(|(path, document)| {
                    Ok(WorkshopSourceFile {
                        path: canonical_source_path(Some(&self.project_root), path)?,
                        source: document.text.to_string(),
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            let project_root = self.project_root.as_str();
            let rebuilt = (|| {
                let (call_hierarchy_items, call_hierarchy_edges) =
                    workshop_call_hierarchy(Some(project_root), &files)?;
                let (type_hierarchy_items, type_hierarchy_edges) = workshop_type_hierarchy(&files)?;
                Ok::<_, String>(LanguageHierarchyIndex {
                    revision,
                    files,
                    call_hierarchy_items,
                    call_hierarchy_edges,
                    type_hierarchy_items,
                    type_hierarchy_edges,
                })
            })();
            match rebuilt {
                Ok(index) => {
                    self.hierarchy_index = Some(index);
                    self.hierarchy_index_error = None;
                }
                Err(error) => self.hierarchy_index_error = Some((revision, error)),
            }
        }
        if let Some(index) = self.hierarchy_index.as_ref() {
            return Ok(index);
        }
        Err(self
            .hierarchy_index_error
            .as_ref()
            .map(|(_, error)| format!("hierarchy index is unavailable: {error}"))
            .unwrap_or_else(|| "hierarchy index was not published".to_string()))
    }

    fn current_language_index(&mut self) -> Result<&LanguageIndex, String> {
        let revision = self.documents.snapshot().revision();
        let index = self.language_index()?;
        if index.revision != revision {
            return Err(
                "rename is unavailable until the current source can be indexed safely".to_string(),
            );
        }
        Ok(index)
    }

    fn query_context(
        &mut self,
        relative_path: &str,
        byte_offset: usize,
        source: &str,
    ) -> Result<CompletionContext, String> {
        let index = self.language_index()?;
        let owner = index
            .source_items
            .iter()
            .filter(|item| {
                item.file == relative_path && item.kind == WorkshopSourceItemKind::Function
            })
            .filter_map(|item| {
                let span = item.source_spans.first()?;
                ((span.start as usize) <= byte_offset && byte_offset <= span.end as usize)
                    .then_some((span.end.saturating_sub(span.start), item))
            })
            .min_by_key(|(width, _)| *width)
            .map(|(_, item)| item);
        Ok(CompletionContext {
            owner: owner.map(|item| item.name.clone()),
            file: Some(relative_path.to_string()),
            owner_signature: owner.map(|item| item.signature.clone()),
            source_offset: Some(byte_offset),
            expected_type: completion_expected_type(source, byte_offset).unwrap_or_default(),
        })
    }

    pub fn format_document(&self, path: &str) -> Result<Vec<LanguageTextEdit>, String> {
        let snapshot = self.documents.snapshot();
        let document = snapshot
            .document(path)
            .ok_or_else(|| format!("format document is not indexed: '{path}'"))?;
        let formatted = format_source(&document.text)?;
        Ok(minimal_text_edit(&document.text, &formatted)
            .into_iter()
            .collect())
    }

    pub fn format_range(
        &self,
        path: &str,
        requested: Range<usize>,
    ) -> Result<Vec<LanguageTextEdit>, String> {
        let edits = self.format_document(path)?;
        Ok(edits
            .into_iter()
            .filter(|edit| requested.start <= edit.range.start && edit.range.end <= requested.end)
            .collect())
    }

    pub fn format_on_type(
        &self,
        path: &str,
        byte_offset: usize,
        typed: &str,
    ) -> Result<Vec<LanguageTextEdit>, String> {
        if !matches!(typed, ";" | "}") {
            return Ok(Vec::new());
        }
        let snapshot = self.documents.snapshot();
        let document = snapshot
            .document(path)
            .ok_or_else(|| format!("on-type format document is not indexed: '{path}'"))?;
        let selections = workshop_selection_ranges(&document.text, byte_offset)?;
        let Some(block) = selections.into_iter().find(|range| {
            document
                .text
                .get(range.start as usize..range.end as usize)
                .is_some_and(|text| text.starts_with('{') && text.ends_with('}'))
        }) else {
            return Ok(Vec::new());
        };
        self.format_range(path, block.start as usize..block.end as usize)
    }

    fn snapshot_path(&self, paths: &BTreeSet<String>, compiler_path: &str) -> String {
        if paths.contains(compiler_path) {
            return compiler_path.to_string();
        }
        let absolute = Path::new(&self.project_root)
            .join(compiler_path)
            .to_string_lossy()
            .replace('\\', "/");
        paths
            .get(&absolute)
            .cloned()
            .unwrap_or_else(|| compiler_path.to_string())
    }
}

fn remap_semantic_tokens(
    indexed: &str,
    current: &str,
    tokens: impl IntoIterator<Item = LanguageSemanticToken>,
) -> Vec<LanguageSemanticToken> {
    let regions = UnchangedRegions::new(indexed, current);
    tokens
        .into_iter()
        .filter_map(|mut token| {
            token.range = regions.remap(indexed, current, token.range)?;
            Some(token)
        })
        .collect()
}

fn minimal_text_edit(current: &str, formatted: &str) -> Option<LanguageTextEdit> {
    if current == formatted {
        return None;
    }
    let mut prefix = current
        .bytes()
        .zip(formatted.bytes())
        .take_while(|(left, right)| left == right)
        .count();
    while !current.is_char_boundary(prefix) || !formatted.is_char_boundary(prefix) {
        prefix = prefix.saturating_sub(1);
    }
    let maximum_suffix = current.len().min(formatted.len()).saturating_sub(prefix);
    let mut suffix = current
        .as_bytes()
        .iter()
        .rev()
        .zip(formatted.as_bytes().iter().rev())
        .take(maximum_suffix)
        .take_while(|(left, right)| left == right)
        .count();
    while !current.is_char_boundary(current.len() - suffix)
        || !formatted.is_char_boundary(formatted.len() - suffix)
    {
        suffix = suffix.saturating_sub(1);
    }
    Some(LanguageTextEdit {
        range: prefix..current.len() - suffix,
        new_text: formatted[prefix..formatted.len() - suffix].to_string(),
    })
}

struct UnchangedRegions {
    prefix: usize,
    indexed_suffix_start: usize,
    shift: isize,
}

impl UnchangedRegions {
    fn new(indexed: &str, current: &str) -> Self {
        let mut prefix = indexed
            .bytes()
            .zip(current.bytes())
            .take_while(|(left, right)| left == right)
            .count();
        while !indexed.is_char_boundary(prefix) || !current.is_char_boundary(prefix) {
            prefix = prefix.saturating_sub(1);
        }
        let maximum_suffix = indexed.len().min(current.len()).saturating_sub(prefix);
        let mut suffix = indexed
            .as_bytes()
            .iter()
            .rev()
            .zip(current.as_bytes().iter().rev())
            .take(maximum_suffix)
            .take_while(|(left, right)| left == right)
            .count();
        while !indexed.is_char_boundary(indexed.len() - suffix)
            || !current.is_char_boundary(current.len() - suffix)
        {
            suffix = suffix.saturating_sub(1);
        }
        Self {
            prefix,
            indexed_suffix_start: indexed.len() - suffix,
            shift: current.len() as isize - indexed.len() as isize,
        }
    }

    fn remap(
        &self,
        indexed: &str,
        current: &str,
        indexed_range: Range<usize>,
    ) -> Option<Range<usize>> {
        let current_range = if indexed_range.end <= self.prefix {
            indexed_range.clone()
        } else if indexed_range.start >= self.indexed_suffix_start {
            indexed_range.start.checked_add_signed(self.shift)?
                ..indexed_range.end.checked_add_signed(self.shift)?
        } else {
            return None;
        };
        (indexed.get(indexed_range) == current.get(current_range.clone())).then_some(current_range)
    }
}

fn shared_completion_item(item: &WorkshopCompletionItem) -> CompletionItem {
    CompletionItem {
        text: item.text.clone(),
        kind: item.kind.clone(),
        detail: item.detail.clone(),
        type_name: item.type_name.clone(),
        source: Some(item.file.clone()),
        selector: item.signature.as_ref().map(|signature| LiveSymbolTarget {
            name: item.text.clone(),
            kind: Some(item.kind.clone()),
            file: Some(item.file.clone()),
            owner: item.owner.clone(),
            signature: Some(signature.clone()),
        }),
        scope: item
            .scope
            .as_ref()
            .filter(|scope| !is_const_group_visibility_scope(scope))
            .map(shared_completion_scope),
    }
}

fn matching_workshop_completion<'a>(
    items: &'a [WorkshopCompletionItem],
    ranked: &CompletionItem,
) -> Option<(usize, &'a WorkshopCompletionItem)> {
    items.iter().enumerate().find(|(_, item)| {
        item.text == ranked.text
            && item.kind == ranked.kind
            && item.detail == ranked.detail
            && ranked.source.as_deref() == Some(item.file.as_str())
            && item.type_name == ranked.type_name
            && if item
                .scope
                .as_ref()
                .is_some_and(is_const_group_visibility_scope)
            {
                ranked.scope.is_none()
            } else {
                item.scope.as_ref().map(shared_completion_scope) == ranked.scope
            }
    })
}

fn apply_diagnostic_fix(
    files: &[WorkshopSourceFile],
    edits: &[SourceDiagnosticEdit],
) -> Option<Vec<WorkshopSourceFile>> {
    let mut candidate = files.to_vec();
    let mut by_path = BTreeMap::<&str, Vec<&SourceDiagnosticEdit>>::new();
    for edit in edits {
        by_path.entry(&edit.path).or_default().push(edit);
    }
    for (path, mut edits) in by_path {
        let file = candidate.iter_mut().find(|file| file.path == path)?;
        edits.sort_by_key(|edit| (edit.start, edit.end));
        for pair in edits.windows(2) {
            if pair[0].end > pair[1].start {
                return None;
            }
        }
        for edit in edits.into_iter().rev() {
            if edit.start > edit.end
                || edit.end > file.source.len()
                || !file.source.is_char_boundary(edit.start)
                || !file.source.is_char_boundary(edit.end)
            {
                return None;
            }
            file.source
                .replace_range(edit.start..edit.end, &edit.new_text);
        }
    }
    Some(candidate)
}

fn completion_insert_text(
    item: &WorkshopCompletionItem,
    source: &str,
    replacement_end: usize,
) -> (String, bool) {
    if !matches!(item.kind.as_str(), "function" | "method" | "test") {
        return (item.text.clone(), false);
    }
    let follows_existing_call = source.get(replacement_end..).is_some_and(|suffix| {
        let suffix = suffix
            .trim_start_matches(|character: char| character == '_' || character.is_alphanumeric());
        suffix.trim_start().starts_with('(')
    });
    if follows_existing_call {
        return (item.text.clone(), false);
    }
    let Some(signature) = item.signature.as_deref() else {
        return (item.text.clone(), false);
    };
    let parameters = signature_parameters(signature);
    let parameters = if item.kind == "method" && item.text.contains('.') && !parameters.is_empty() {
        &parameters[1..]
    } else {
        &parameters
    };
    let arguments = parameters
        .iter()
        .enumerate()
        .map(|(index, parameter)| {
            let name = parameter
                .label
                .split(':')
                .next()
                .unwrap_or(&parameter.label)
                .trim();
            format!("${{{}:{}}}", index + 1, name)
        })
        .collect::<Vec<_>>()
        .join(", ");
    (format!("{}({arguments})", item.text), true)
}

fn completion_import_edit(
    absolute_path: &str,
    relative_path: &str,
    reachable: &BTreeSet<String>,
    item: &WorkshopCompletionItem,
) -> Option<CompletionTextChange> {
    if item.file == relative_path
        || reachable.contains(&item.file)
        || item.scope.is_some()
        || !matches!(
            item.kind.as_str(),
            "function" | "struct" | "enum" | "global" | "constant"
        )
    {
        return None;
    }
    let import = relative_import_path(relative_path, &item.file)?;
    Some(CompletionTextChange {
        path: absolute_path.to_string(),
        range: 0..0,
        text: format!("import \"{import}\";\n"),
    })
}

fn relative_import_path(from_file: &str, target_file: &str) -> Option<String> {
    let from = Path::new(from_file)
        .parent()?
        .components()
        .collect::<Vec<_>>();
    let target = Path::new(target_file).components().collect::<Vec<_>>();
    let common = from
        .iter()
        .zip(&target)
        .take_while(|(left, right)| left == right)
        .count();
    let mut components = vec!["..".to_string(); from.len().saturating_sub(common)];
    components.extend(
        target[common..]
            .iter()
            .map(|component| component.as_os_str().to_string_lossy().to_string()),
    );
    (!components.is_empty()).then(|| components.join("/"))
}

fn shared_completion_scope(scope: &WorkshopCompletionScope) -> CompletionScope {
    CompletionScope {
        owner: scope.owner.clone(),
        file: scope.file.clone(),
        owner_signature: scope.owner_signature.clone(),
        owner_end: scope.owner_end,
        visible_from: scope.visible_from,
        visible_to: scope.visible_to,
    }
}

fn is_const_group_visibility_scope(scope: &WorkshopCompletionScope) -> bool {
    scope.owner == "__constant_group_visibility__"
}

fn overlay_document_completion_items(
    source_items: &[WorkshopSourceItem],
    source_files: &[WorkshopSourceFile],
    buffer: &str,
    cursor: usize,
    context: &mut CompletionContext,
) -> Option<Vec<WorkshopCompletionItem>> {
    let file = context.file.as_deref()?;
    let mut files = source_files.to_vec();
    let mut cursor = cursor.min(buffer.len());
    while !buffer.is_char_boundary(cursor) {
        cursor = cursor.saturating_sub(1);
    }
    let source_index = files.iter().position(|source| source.path == file)?;
    files[source_index].source = buffer.to_string();
    let owner = workshop_source_items(&files)
        .ok()?
        .into_iter()
        .filter(|item| item.kind == WorkshopSourceItemKind::Function && item.file == file)
        .filter_map(|item| {
            let span = item.source_spans.first()?;
            let start = span.start as usize;
            let end = span.end as usize;
            (start <= cursor && cursor <= end).then_some((end.saturating_sub(start), start, item))
        })
        .min_by_key(|(width, _, _)| *width);
    let (_, dirty_start, dirty_owner) = owner?;
    let accepted_owner = source_items
        .iter()
        .find(|item| {
            item.kind == WorkshopSourceItemKind::Function
                && item.file == file
                && item.name == dirty_owner.name
                && item.signature == dirty_owner.signature
        })
        .or_else(|| {
            let mut matches = source_items.iter().filter(|item| {
                item.kind == WorkshopSourceItemKind::Function
                    && item.file == file
                    && item.name == dirty_owner.name
            });
            let first = matches.next()?;
            matches.next().is_none().then_some(first)
        })?;
    let accepted_start = accepted_owner.source_spans.first()?.start as usize;
    let definition = buffer.get(dirty_start..cursor)?;
    context.owner = Some(accepted_owner.name.clone());
    context.owner_signature = Some(accepted_owner.signature.clone());
    context.source_offset = Some(accepted_start.saturating_add(definition.len()));
    overlay_completion_items(source_items, source_files, definition, context)
}

fn overlay_completion_items(
    source_items: &[WorkshopSourceItem],
    source_files: &[WorkshopSourceFile],
    buffer: &str,
    context: &CompletionContext,
) -> Option<Vec<WorkshopCompletionItem>> {
    let file = context.file.as_deref()?;
    let owner = context.owner.as_deref()?;
    let item = source_items.iter().find(|item| {
        item.file == file
            && item.name == owner
            && context
                .owner_signature
                .as_deref()
                .is_none_or(|signature| item.signature == signature)
    })?;
    let span = item.source_spans.first()?;
    let mut files = source_files.to_vec();
    {
        let source_file = files.iter_mut().find(|source| source.path == file)?;
        let start = span.start as usize;
        let end = span.end as usize;
        if start > end || end > source_file.source.len() {
            return None;
        }
        let overlay = balanced_definition(buffer)?;
        source_file.source.replace_range(start..end, &overlay);
    }
    let mut items = workshop_completion_items(&files).ok()?;
    for completion in &mut items {
        if let Some(scope) = completion
            .scope
            .as_mut()
            .filter(|scope| scope.owner == owner && scope.file == file)
        {
            scope.owner_signature = context.owner_signature.clone();
        }
    }
    let overlay_source = files
        .iter()
        .find(|source| source.path == file)?
        .source
        .as_str();
    let shadowed_group_routes = items
        .iter()
        .filter(|completion| {
            completion.scope.as_ref().is_some_and(|scope| {
                is_const_group_visibility_scope(scope)
                    && scope.file == file
                    && const_group_member_route_shadowed(
                        &items,
                        file,
                        overlay_source,
                        context.source_offset.unwrap_or(0),
                        &completion.text,
                    )
            })
        })
        .map(|completion| completion.text.clone())
        .collect::<BTreeSet<_>>();
    items.retain(|completion| {
        completion.scope.as_ref().is_none_or(|scope| {
            !is_const_group_visibility_scope(scope)
                || (scope.file == file && !shadowed_group_routes.contains(&completion.text))
        })
    });
    Some(items)
}

fn completion_item_belongs_to_context(item: &CompletionItem, context: &CompletionContext) -> bool {
    let Some(scope) = item.scope.as_ref() else {
        return false;
    };
    scope.owner == context.owner.as_deref().unwrap_or_default()
        && scope.file == context.file.as_deref().unwrap_or_default()
        && context
            .owner_signature
            .as_deref()
            .is_none_or(|signature| scope.owner_signature.as_deref() == Some(signature))
}

fn balanced_definition(source: &str) -> Option<String> {
    let tokens = lex(source).ok()?;
    let mut depth = 0usize;
    for token in tokens {
        match token.kind {
            TokenKind::LBrace => depth = depth.saturating_add(1),
            TokenKind::RBrace => depth = depth.checked_sub(1)?,
            _ => {}
        }
    }
    let mut balanced = source.to_string();
    for _ in 0..depth {
        balanced.push('}');
    }
    Some(balanced)
}

fn workshop_completion_visible(item: &WorkshopCompletionItem, context: &CompletionContext) -> bool {
    let Some(scope) = item.scope.as_ref() else {
        return true;
    };
    if is_const_group_visibility_scope(scope) {
        return context.file.as_deref() == Some(scope.file.as_str())
            && context
                .source_offset
                .is_some_and(|offset| scope.visible_from <= offset && offset <= scope.visible_to);
    }
    context.owner.as_deref() == Some(scope.owner.as_str())
        && context.file.as_deref() == Some(scope.file.as_str())
        && context
            .owner_signature
            .as_deref()
            .is_none_or(|signature| scope.owner_signature.as_deref() == Some(signature))
        && context
            .source_offset
            .is_some_and(|offset| scope.visible_from <= offset && offset <= scope.visible_to)
}

fn const_group_member_route_shadowed(
    items: &[WorkshopCompletionItem],
    file: &str,
    source: &str,
    byte_offset: usize,
    symbol: &str,
) -> bool {
    let segments = symbol.split('.').collect::<Vec<_>>();
    let [group_name, _member_name] = segments.as_slice() else {
        return false;
    };
    let has_unqualified_group_route = items.iter().any(|item| {
        item.kind == "constant_group_member"
            && item.text == symbol
            && item
                .scope
                .as_ref()
                .is_some_and(|scope| is_const_group_visibility_scope(scope) && scope.file == file)
    });
    if !has_unqualified_group_route {
        return false;
    }
    let Ok(layout) = parse_top_level_type_layout(source) else {
        return false;
    };
    if layout
        .globals
        .iter()
        .any(|global| global.name == *group_name)
        || layout
            .global_blocks
            .iter()
            .any(|global| global.name == *group_name)
        || layout
            .constants
            .iter()
            .any(|constant| constant.name == *group_name)
    {
        return true;
    }
    let Ok(functions) = parse_top_level_functions(source) else {
        return false;
    };
    let Some(function) = functions.iter().find(|function| {
        function.body_range.start <= byte_offset && byte_offset <= function.body_range.end
    }) else {
        return false;
    };
    if function
        .params
        .iter()
        .any(|parameter| parameter.name == *group_name)
    {
        return true;
    }
    parse_local_declarations(source).is_ok_and(|locals| {
        locals.iter().any(|local| {
            local.function_name == function.name
                && local.name == *group_name
                && local.visibility_range.start <= byte_offset
                && byte_offset <= local.visibility_range.end
        })
    })
}

fn workshop_completion_specificity<'a>(
    item: &'a WorkshopCompletionItem,
    context: &CompletionContext,
) -> (u8, usize, &'a str) {
    match item.scope.as_ref() {
        Some(scope) => (
            0,
            context
                .source_offset
                .unwrap_or(scope.visible_from)
                .saturating_sub(scope.visible_from),
            item.detail.as_str(),
        ),
        None => (1, usize::MAX, item.detail.as_str()),
    }
}

fn scoped_binding_definition(
    project_root: &str,
    index: &LanguageIndex,
    relative_path: &str,
    source: &str,
    byte_offset: usize,
    symbol: &str,
    context: &CompletionContext,
) -> Result<Option<LanguageLocation>, String> {
    let Some(file) = index.files.iter().find(|file| file.path == relative_path) else {
        return Ok(None);
    };
    let mut matches = index
        .workshop_items
        .iter()
        .filter(|item| {
            item.text == symbol
                && matches!(
                    item.kind.as_str(),
                    "local" | "parameter" | "generic_parameter"
                )
                && scoped_completion_owner_matches(item, context)
        })
        .filter_map(|item| {
            let declaration = scoped_binding_declaration_range(&file.source, item).ok()??;
            let visible = item.scope.as_ref().is_some_and(|scope| {
                scope.visible_from <= byte_offset && byte_offset <= scope.visible_to
            });
            let on_declaration = declaration.start <= byte_offset && byte_offset <= declaration.end;
            (visible || on_declaration).then_some((item, declaration))
        })
        .collect::<Vec<_>>();
    matches.sort_by_key(|(item, _)| workshop_completion_specificity(item, context));
    let Some((_, indexed_range)) = matches.first() else {
        return Ok(None);
    };
    let Some(range) = UnchangedRegions::new(&file.source, source).remap(
        &file.source,
        source,
        indexed_range.clone(),
    ) else {
        return Ok(None);
    };
    Ok(Some(LanguageLocation {
        path: absolute_source_path(project_root, relative_path),
        range,
    }))
}

fn scoped_completion_owner_matches(
    item: &WorkshopCompletionItem,
    context: &CompletionContext,
) -> bool {
    let Some(scope) = item.scope.as_ref() else {
        return false;
    };
    context.owner.as_deref() == Some(scope.owner.as_str())
        && context.file.as_deref() == Some(scope.file.as_str())
        && context
            .owner_signature
            .as_deref()
            .is_none_or(|signature| scope.owner_signature.as_deref() == Some(signature))
}

fn scoped_binding_declaration_range(
    source: &str,
    item: &WorkshopCompletionItem,
) -> Result<Option<Range<usize>>, String> {
    let Some(scope) = item.scope.as_ref() else {
        return Ok(None);
    };
    if matches!(item.kind.as_str(), "local" | "generic_parameter") {
        let (Some(start), Some(end)) = (scope.declaration_from, scope.declaration_to) else {
            return Ok(None);
        };
        let range = start..end;
        return Ok((source.get(range.clone()) == Some(item.text.as_str())).then_some(range));
    }
    let Some(owner_end) = scope.owner_end else {
        return Ok(None);
    };
    let Some(function) = parse_top_level_functions(source)?
        .into_iter()
        .find(|function| function.name == scope.owner && function.body_range.end == owner_end)
    else {
        return Ok(None);
    };
    let tokens = lex_for_language_service(source)?;
    Ok(tokens
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, token)| {
            function.signature_range.start <= token.start
                && token.end <= function.signature_range.end
                && token.kind == TokenKind::Identifier
                && token_text(source, *token) == item.text
        })
        .find(|(index, _)| {
            tokens
                .get(index + 1)
                .is_some_and(|next| next.kind == TokenKind::Colon)
        })
        .map(|(_, token)| token.start..token.end))
}

fn item_signature(item: &WorkshopCompletionItem) -> Option<String> {
    item.signature
        .clone()
        .filter(|signature| signature.contains('('))
}

fn signature_for_call(
    item: &WorkshopCompletionItem,
    call: &CallContext,
    source: &str,
    index: &LanguageIndex,
    context: &CompletionContext,
) -> Option<String> {
    let signature = item_signature(item)?;
    if item.generic_parameters.is_empty() {
        return Some(signature);
    }
    let argument_range = call
        .receiver_range
        .as_ref()
        .or(call.first_argument_range.as_ref())?;
    let expression = source.get(argument_range.clone())?.trim();
    let expression = strip_outer_parentheses(expression);
    let actual_type = expression_type(index, expression, context)?;
    let template_type = signature_first_parameter_type(&signature)?;
    let generic_names = item
        .generic_parameters
        .iter()
        .map(|parameter| parameter.name.as_str())
        .collect::<BTreeSet<_>>();
    let mut bindings = BTreeMap::new();
    collect_generic_bindings(template_type, &actual_type, &generic_names, &mut bindings);
    Some(substitute_signature_types(&signature, &bindings))
}

fn project_completion_item(
    item: &WorkshopCompletionItem,
    call: Option<&CallContext>,
    source: &str,
    index: &LanguageIndex,
    context: &CompletionContext,
) -> WorkshopCompletionItem {
    let Some(call) = call else {
        return item.clone();
    };
    let Some(signature) = signature_for_call(item, call, source, index, context) else {
        return item.clone();
    };
    let mut projected = item.clone();
    projected.detail =
        replace_signature_in_detail(&item.detail, item.signature.as_deref(), &signature);
    projected.signature = Some(signature);
    projected
}

fn replace_signature_in_detail(detail: &str, original: Option<&str>, projected: &str) -> String {
    let Some(original) = original else {
        return detail.to_string();
    };
    detail.strip_prefix(original).map_or_else(
        || detail.to_string(),
        |suffix| format!("{projected}{suffix}"),
    )
}

fn expression_type(
    index: &LanguageIndex,
    expression: &str,
    context: &CompletionContext,
) -> Option<String> {
    let mut candidates = index
        .workshop_items
        .iter()
        .filter(|item| item.text == expression && item.type_name.is_some())
        .filter(|item| !matches!(item.kind.as_str(), "function" | "method" | "test"))
        .filter(|item| workshop_completion_visible(item, context))
        .collect::<Vec<_>>();
    candidates.sort_by_key(|item| workshop_completion_specificity(item, context));
    candidates.first().and_then(|item| item.type_name.clone())
}

fn strip_outer_parentheses(mut expression: &str) -> &str {
    loop {
        let trimmed = expression.trim();
        if trimmed.len() < 2 || !trimmed.starts_with('(') || !trimmed.ends_with(')') {
            return trimmed;
        }
        let mut depth = 0usize;
        let mut closes_at_end = false;
        for (index, character) in trimmed.char_indices() {
            match character {
                '(' => depth = depth.saturating_add(1),
                ')' => {
                    depth = depth.checked_sub(1).unwrap_or_default();
                    if depth == 0 {
                        closes_at_end = index + character.len_utf8() == trimmed.len();
                        break;
                    }
                }
                _ => {}
            }
        }
        if !closes_at_end {
            return trimmed;
        }
        expression = &trimmed[1..trimmed.len() - 1];
    }
}

fn signature_first_parameter_type(signature: &str) -> Option<&str> {
    let open = signature.find('(')?;
    let close = signature[open + 1..]
        .find(')')
        .map(|index| open + 1 + index)?;
    let first = split_top_level_commas(&signature[open + 1..close])
        .into_iter()
        .next()?;
    let (_, type_name) = first.split_once(':')?;
    Some(type_name.trim())
}

fn collect_generic_bindings(
    template: &str,
    actual: &str,
    generic_names: &BTreeSet<&str>,
    bindings: &mut BTreeMap<String, String>,
) {
    let template = template.trim();
    let actual = actual.trim();
    if generic_names.contains(template) {
        bindings
            .entry(template.to_string())
            .or_insert_with(|| actual.to_string());
        return;
    }
    if let (Some((template_base, template_args)), Some((actual_base, actual_args))) = (
        split_type_application(template),
        split_type_application(actual),
    ) {
        if type_base_name(&template_base) == type_base_name(&actual_base)
            && template_args.len() == actual_args.len()
        {
            for (template_arg, actual_arg) in template_args.iter().zip(actual_args.iter()) {
                collect_generic_bindings(template_arg, actual_arg, generic_names, bindings);
            }
        }
        return;
    }
    if let (Some((template_element, template_extent)), Some((actual_element, actual_extent))) =
        (split_array_suffix(template), split_array_suffix(actual))
    {
        collect_generic_bindings(template_element, actual_element, generic_names, bindings);
        collect_generic_bindings(template_extent, actual_extent, generic_names, bindings);
    }
}

fn split_type_application(type_name: &str) -> Option<(String, Vec<String>)> {
    let type_name = type_name.trim();
    let open = type_name.find('<')?;
    let mut depth = 0usize;
    let mut close = None;
    for (index, character) in type_name
        .char_indices()
        .skip_while(|(index, _)| *index < open)
    {
        match character {
            '<' => depth = depth.saturating_add(1),
            '>' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    close = Some(index);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    if !type_name[close + 1..].trim().is_empty() {
        return None;
    }
    let base = type_name[..open].trim();
    (!base.is_empty()).then(|| {
        (
            base.to_string(),
            split_top_level_commas(&type_name[open + 1..close])
                .into_iter()
                .map(str::trim)
                .filter(|argument| !argument.is_empty())
                .map(str::to_string)
                .collect(),
        )
    })
}

fn split_array_suffix(type_name: &str) -> Option<(&str, &str)> {
    let type_name = type_name.trim();
    let close = type_name.strip_suffix(']')?.len();
    let open = type_name[..close].rfind('[')?;
    let element = type_name[..open].trim();
    let extent = type_name[open + 1..close].trim();
    (!element.is_empty() && !extent.is_empty()).then_some((element, extent))
}

fn type_base_name(type_name: &str) -> &str {
    type_name.rsplit('.').next().unwrap_or(type_name).trim()
}

fn split_top_level_commas(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut angle_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut paren_depth = 0usize;
    for (index, character) in text.char_indices() {
        match character {
            '<' => angle_depth = angle_depth.saturating_add(1),
            '>' => angle_depth = angle_depth.saturating_sub(1),
            '[' => bracket_depth = bracket_depth.saturating_add(1),
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            '(' => paren_depth = paren_depth.saturating_add(1),
            ')' => paren_depth = paren_depth.saturating_sub(1),
            ',' if angle_depth == 0 && bracket_depth == 0 && paren_depth == 0 => {
                parts.push(&text[start..index]);
                start = index + character.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

fn substitute_signature_types(signature: &str, bindings: &BTreeMap<String, String>) -> String {
    if bindings.is_empty() {
        return signature.to_string();
    }
    let Some(open) = signature.find('(') else {
        return signature.to_string();
    };
    let Some(close) = signature[open + 1..]
        .find(')')
        .map(|index| open + 1 + index)
    else {
        return signature.to_string();
    };
    let parameters = split_top_level_commas(&signature[open + 1..close])
        .into_iter()
        .map(str::trim)
        .map(|parameter| {
            parameter.split_once(':').map_or_else(
                || parameter.to_string(),
                |(name, type_name)| {
                    format!("{}: {}", name.trim(), substitute_type(type_name, bindings))
                },
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{}({}){}",
        &signature[..open],
        parameters,
        substitute_type(&signature[close + 1..], bindings),
    )
}

fn substitute_type(type_name: &str, bindings: &BTreeMap<String, String>) -> String {
    let Ok(tokens) = lex(type_name) else {
        return type_name.trim().to_string();
    };
    let mut result = String::new();
    let mut cursor = 0usize;
    for token in tokens {
        if token.kind == TokenKind::Eof {
            break;
        }
        result.push_str(&type_name[cursor..token.start]);
        if token.kind == TokenKind::Identifier {
            result.push_str(
                bindings
                    .get(token_text(type_name, token))
                    .map(String::as_str)
                    .unwrap_or_else(|| token_text(type_name, token)),
            );
        } else {
            result.push_str(token_text(type_name, token));
        }
        cursor = token.end;
    }
    result.push_str(&type_name[cursor..]);
    result.trim().to_string()
}

fn receiver_function_reference_symbols(
    items: &[WorkshopCompletionItem],
    symbol: &str,
) -> Vec<String> {
    let function_name = symbol.rsplit('.').next().unwrap_or(symbol);
    let has_receiver_function = items.iter().any(|item| {
        item.kind == "function"
            && item.text == function_name
            && item.owner.is_some()
            && item.signature.is_some()
    });
    if !has_receiver_function {
        return vec![symbol.to_string()];
    }

    let mut symbols = BTreeSet::from([function_name.to_string()]);
    symbols.extend(
        items
            .iter()
            .filter(|item| {
                item.kind == "method"
                    && item.text.rsplit('.').next() == Some(function_name)
                    && item.signature.is_some()
            })
            .map(|item| item.text.clone()),
    );
    symbols.into_iter().collect()
}

fn definition_reference_symbols(items: &[WorkshopCompletionItem], symbol: &str) -> Vec<String> {
    let mut candidates = receiver_function_reference_symbols(items, symbol);
    if let Some(position) = candidates.iter().position(|candidate| candidate == symbol) {
        let exact = candidates.remove(position);
        candidates.insert(0, exact);
    }
    candidates
}

fn apply_workshop_rename_edits(
    files: &[WorkshopSourceFile],
    edits: &[stasis_compiler::frontend::workshop::WorkshopRenameEdit],
) -> Result<Vec<WorkshopSourceFile>, String> {
    let mut edits_by_file = BTreeMap::<String, Vec<(usize, usize, String)>>::new();
    for edit in edits {
        edits_by_file.entry(edit.file.clone()).or_default().push((
            edit.source_span.start as usize,
            edit.source_span.end as usize,
            edit.new_text.clone(),
        ));
    }

    let mut after = files.to_vec();
    for file in &mut after {
        let Some(mut file_edits) = edits_by_file.remove(&file.path) else {
            continue;
        };
        file_edits.sort_by_key(|(start, end, _)| (*start, *end));
        let mut next_start = file.source.len();
        for (start, end, new_text) in file_edits.into_iter().rev() {
            if start > end
                || end > file.source.len()
                || !file.source.is_char_boundary(start)
                || !file.source.is_char_boundary(end)
                || end > next_start
            {
                return Err(format!(
                    "rename edits overlap or are outside indexed file '{}'",
                    file.path
                ));
            }
            file.source.replace_range(start..end, &new_text);
            next_start = start;
        }
    }
    if let Some(file) = edits_by_file.keys().next() {
        return Err(format!("rename edit targets unknown indexed file '{file}'"));
    }
    Ok(after)
}

fn hover_signature(
    item: &WorkshopCompletionItem,
    call: Option<&CallContext>,
    source: &str,
    index: &LanguageIndex,
    context: &CompletionContext,
) -> Option<String> {
    call.map_or_else(
        || item_signature(item),
        |call| signature_for_call(item, call, source, index, context),
    )
}

fn documentation_for_completion(
    index: &LanguageIndex,
    item: &WorkshopCompletionItem,
) -> Option<String> {
    let declaration_name = item.text.rsplit('.').next().unwrap_or(&item.text);
    index
        .source_items
        .iter()
        .filter(|source| source.file == item.file && source.name == declaration_name)
        .filter(|source| {
            item.owner
                .as_deref()
                .is_none_or(|owner| source.owner.as_deref() == Some(owner))
        })
        .filter(|source| {
            item.signature
                .as_deref()
                .is_none_or(|signature| source.signature == signature)
        })
        .find_map(|source| leading_documentation(&source.source))
}

fn leading_documentation(source: &str) -> Option<String> {
    let lines = source.lines().collect::<Vec<_>>();
    let first_declaration = lines
        .iter()
        .position(|line| !line.trim().is_empty() && !line.trim_start().starts_with("//"))?;
    let documentation = lines[..first_declaration]
        .iter()
        .filter_map(|line| line.trim_start().strip_prefix("//"))
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n");
    (!documentation.is_empty()).then_some(documentation)
}

fn indexed_completion_receiver(source: &str, cursor: usize) -> Option<(&str, &str)> {
    let prefix = source.get(..cursor.min(source.len()))?;
    let field_separator = prefix.rfind("].")?;
    let indexed_path = prefix.get(..field_separator + 1)?;
    let open = indexed_path.rfind('[')?;
    let index_text = indexed_path.get(open + 1..indexed_path.len() - 1)?;
    if index_text.is_empty() || !index_text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let path_prefix = indexed_path.get(..open)?;
    let path_start = path_prefix
        .char_indices()
        .rev()
        .find(|(_, character)| {
            !(character.is_ascii_alphanumeric() || *character == '_' || *character == '.')
        })
        .map_or(0, |(index, character)| index + character.len_utf8());
    let collection_path = path_prefix.get(path_start..)?;
    let receiver = prefix.get(path_start..field_separator + 2)?;
    collection_path
        .split('.')
        .all(|segment| {
            let mut bytes = segment.bytes();
            bytes
                .next()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
                && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
        .then_some((collection_path, receiver))
}

/// Keep read-only language features usable when an edit introduces a lexer
/// error after the requested position.  The compiler's lexer already reports
/// the first invalid byte, so the language service can reuse every token that
/// precedes that byte without maintaining a second lexer.
fn lex_for_language_service(source: &str) -> Result<Vec<Token>, String> {
    match lex_with_diagnostic(source) {
        Ok(tokens) => Ok(tokens),
        Err(diagnostic) => {
            let prefix = source
                .get(..diagnostic.offset.min(source.len()))
                .ok_or_else(|| diagnostic.message.clone())?;
            lex(prefix).map_err(|_| diagnostic.message)
        }
    }
}

fn identifier_path_range(source: &str, byte_offset: usize) -> Option<Range<usize>> {
    if byte_offset > source.len() || !source.is_char_boundary(byte_offset) {
        return None;
    }
    let tokens = lex_for_language_service(source).ok()?;
    let mut index = tokens.iter().position(|token| {
        token.kind == TokenKind::Identifier
            && (token.start <= byte_offset && byte_offset <= token.end)
    })?;
    let mut right_index = index;
    let mut start = tokens[index].start;
    let mut end = tokens[index].end;
    while index >= 2
        && tokens[index - 1].kind == TokenKind::Other
        && token_text(source, tokens[index - 1]) == "."
        && tokens[index - 2].kind == TokenKind::Identifier
    {
        index -= 2;
        start = tokens[index].start;
    }
    while right_index + 2 < tokens.len()
        && tokens[right_index + 1].kind == TokenKind::Other
        && token_text(source, tokens[right_index + 1]) == "."
        && tokens[right_index + 2].kind == TokenKind::Identifier
    {
        right_index += 2;
        end = tokens[right_index].end;
    }
    Some(start..end)
}

fn reference_symbol_at(source: &str, byte_offset: usize) -> Option<String> {
    if byte_offset > source.len() || !source.is_char_boundary(byte_offset) {
        return None;
    }
    let tokens = lex_for_language_service(source).ok()?;
    let token = tokens.iter().find(|token| {
        token.kind == TokenKind::Identifier
            && token.start <= byte_offset
            && byte_offset <= token.end
    })?;
    let line_start = source[..token.start]
        .rfind('\n')
        .map_or(0, |index| index + 1);
    let prefix = &source[line_start..token.end];
    let mut start = prefix.len();
    let mut bracket_depth = 0usize;
    for (index, character) in prefix.char_indices().rev() {
        match character {
            ']' => bracket_depth = bracket_depth.saturating_add(1),
            '[' if bracket_depth > 0 => bracket_depth -= 1,
            _ if bracket_depth > 0 => {}
            character
                if character.is_ascii_alphanumeric() || character == '_' || character == '.' => {}
            _ => {
                start = index + character.len_utf8();
                break;
            }
        }
        start = index;
    }
    let mut normalized = String::new();
    bracket_depth = 0;
    for character in prefix[start..].chars() {
        match character {
            '[' => bracket_depth = bracket_depth.saturating_add(1),
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            _ if bracket_depth > 0 || character.is_ascii_whitespace() => {}
            _ => normalized.push(character),
        }
    }
    normalized
        .split('.')
        .all(|segment| {
            let mut bytes = segment.bytes();
            bytes
                .next()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
                && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
        .then_some(normalized)
}

fn absolute_source_path(project_root: &str, relative_path: &str) -> String {
    Path::new(project_root)
        .join(relative_path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn remap_hierarchy_item(
    project_root: &str,
    snapshot: &WorkspaceSnapshot,
    files: &[WorkshopSourceFile],
    item: &WorkshopHierarchyItem,
    kind: LanguageHierarchyKind,
) -> Option<LanguageHierarchyItem> {
    let path = absolute_source_path(project_root, &item.file);
    let indexed = files.iter().find(|file| file.path == item.file)?;
    let current = snapshot.document(&path)?;
    let regions = UnchangedRegions::new(&indexed.source, &current.text);
    let selection_range = regions.remap(
        &indexed.source,
        &current.text,
        item.selection_span.start as usize..item.selection_span.end as usize,
    )?;
    let range = regions
        .remap(
            &indexed.source,
            &current.text,
            item.source_span.start as usize..item.source_span.end as usize,
        )
        .unwrap_or_else(|| selection_range.clone());
    Some(LanguageHierarchyItem {
        symbol_id: item.symbol_id.clone(),
        name: item.name.clone(),
        detail: item.detail.clone(),
        kind,
        location: LanguageLocation { path, range },
        selection_range,
    })
}

fn remap_definition_locations(
    project_root: &str,
    snapshot: &WorkspaceSnapshot,
    index: &LanguageIndex,
    resolution: &WarmDefinitionResolution,
) -> Option<Vec<LanguageLocation>> {
    for dependency in &resolution.dependencies {
        let indexed = index
            .files
            .iter()
            .find(|candidate| candidate.path == dependency.file)?;
        let path = absolute_source_path(project_root, &dependency.file);
        let current = snapshot.document(&path)?;
        let regions = UnchangedRegions::new(&indexed.source, &current.text);
        for span in &dependency.source_spans {
            regions.remap(
                &indexed.source,
                &current.text,
                span.start as usize..span.end as usize,
            )?;
        }
    }
    resolution
        .references
        .iter()
        .map(|reference| {
            let path = absolute_source_path(project_root, &reference.file);
            let indexed = index
                .files
                .iter()
                .find(|file| file.path == reference.file)?;
            let current = snapshot.document(&path)?;
            let range = UnchangedRegions::new(&indexed.source, &current.text).remap(
                &indexed.source,
                &current.text,
                reference.source_span.start as usize..reference.source_span.end as usize,
            )?;
            Some(LanguageLocation { path, range })
        })
        .collect()
}

fn remap_hierarchy_span(
    project_root: &str,
    snapshot: &WorkspaceSnapshot,
    files: &[WorkshopSourceFile],
    items: &[WorkshopHierarchyItem],
    owner_symbol_id: &str,
    span: Range<usize>,
) -> Option<LanguageLocation> {
    let owner = items
        .iter()
        .find(|item| item.symbol_id == owner_symbol_id)?;
    let path = absolute_source_path(project_root, &owner.file);
    let indexed = files.iter().find(|file| file.path == owner.file)?;
    let current = snapshot.document(&path)?;
    let range = UnchangedRegions::new(&indexed.source, &current.text).remap(
        &indexed.source,
        &current.text,
        span,
    )?;
    Some(LanguageLocation { path, range })
}

fn language_symbol(project_root: &str, symbol: &WorkshopSymbol) -> LanguageSymbol {
    LanguageSymbol {
        name: symbol.name.clone(),
        kind: match symbol.kind {
            WorkshopSymbolKind::Struct => LanguageSymbolKind::Struct,
            WorkshopSymbolKind::Function => LanguageSymbolKind::Function,
            WorkshopSymbolKind::Global => LanguageSymbolKind::Global,
            WorkshopSymbolKind::Constant => LanguageSymbolKind::Constant,
            WorkshopSymbolKind::Test => LanguageSymbolKind::Test,
        },
        detail: symbol.signature.clone(),
        container_name: symbol.owner.clone(),
        location: LanguageLocation {
            path: absolute_source_path(project_root, &symbol.file),
            range: symbol.source_span.start as usize..symbol.source_span.end as usize,
        },
    }
}

struct CallContext {
    target: String,
    active_parameter: usize,
    open_start: usize,
    first_argument_range: Option<Range<usize>>,
    receiver_range: Option<Range<usize>>,
    explicit_generic: bool,
}

fn call_context(source: &str, byte_offset: usize) -> Result<Option<CallContext>, String> {
    if byte_offset > source.len() || !source.is_char_boundary(byte_offset) {
        return Err(format!("signature offset {byte_offset} is invalid"));
    }
    let tokens = lex_for_language_service(source)?;
    let mut candidates = Vec::new();
    for (open_index, token) in tokens.iter().enumerate() {
        if token.kind != TokenKind::LParen {
            continue;
        }
        let Some(target) = call_target(source, &tokens, open_index) else {
            continue;
        };
        let close_index = matching_call_close(&tokens, open_index);
        let close_end = close_index.and_then(|index| tokens.get(index)).map_or_else(
            || tokens.last().map_or(0, |token| token.end),
            |token| token.end,
        );
        let in_target =
            target.syntax_range.start <= byte_offset && byte_offset <= target.syntax_range.end;
        let in_arguments = token.start <= byte_offset && byte_offset <= close_end;
        if !in_target && !in_arguments {
            continue;
        }
        let active_parameter = call_active_parameter(
            source,
            &tokens,
            open_index,
            close_index.unwrap_or(tokens.len()),
            byte_offset,
        );
        let first_argument_range = call_first_argument_range(
            source,
            &tokens,
            open_index,
            close_index.unwrap_or(tokens.len()),
        );
        candidates.push(CallContext {
            target: source[target.target_range.clone()].to_string(),
            active_parameter,
            open_start: token.start,
            first_argument_range,
            receiver_range: target.receiver_range,
            explicit_generic: target.explicit_generic,
        });
    }
    Ok(candidates.into_iter().max_by_key(|call| call.open_start))
}

struct CallTarget {
    target_range: Range<usize>,
    syntax_range: Range<usize>,
    receiver_range: Option<Range<usize>>,
    explicit_generic: bool,
}

fn call_target(source: &str, tokens: &[Token], open_index: usize) -> Option<CallTarget> {
    let mut target_end_index = open_index.checked_sub(1)?;
    let syntax_end = tokens[target_end_index].end;
    let mut explicit_generic = false;
    if token_text(source, *tokens.get(target_end_index)?) == ">" {
        let generic_start = matching_generic_open(source, tokens, target_end_index)?;
        let legacy_prefix = generic_start >= 2
            && token_text(source, tokens[generic_start - 1]) == ":"
            && token_text(source, tokens[generic_start - 2]) == ":";
        if legacy_prefix {
            if source.get(tokens[generic_start - 2].end..tokens[generic_start - 1].start)? != "" {
                return None;
            }
        } else {
            let previous = tokens.get(generic_start.checked_sub(1)?)?;
            if source.get(previous.end..tokens[generic_start].start)? != "" {
                return None;
            }
        }
        explicit_generic = true;
        target_end_index = if legacy_prefix {
            generic_start.checked_sub(3)?
        } else {
            generic_start.checked_sub(1)?
        };
    }
    if tokens.get(target_end_index)?.kind != TokenKind::Identifier {
        return None;
    }
    let mut target_start_index = target_end_index;
    while target_start_index >= 2
        && tokens[target_start_index - 1].kind == TokenKind::Other
        && token_text(source, tokens[target_start_index - 1]) == "."
        && tokens[target_start_index - 2].kind == TokenKind::Identifier
    {
        target_start_index -= 2;
    }
    if is_function_declaration_target(tokens, target_start_index) {
        return None;
    }
    let target_range = tokens[target_start_index].start..tokens[target_end_index].end;
    let syntax_range = tokens[target_start_index].start..syntax_end;
    let receiver_range = if target_start_index < target_end_index {
        let dot_index = (target_start_index..target_end_index).rev().find(|index| {
            tokens[*index].kind == TokenKind::Other && token_text(source, tokens[*index]) == "."
        })?;
        Some(tokens[target_start_index].start..tokens[dot_index - 1].end)
    } else {
        None
    };
    Some(CallTarget {
        target_range,
        syntax_range,
        receiver_range,
        explicit_generic,
    })
}

fn is_function_declaration_target(tokens: &[Token], target_start_index: usize) -> bool {
    let mut index = target_start_index;
    while let Some(previous) = index.checked_sub(1) {
        index = previous;
        match tokens[index].kind {
            TokenKind::FunctionKw => return true,
            TokenKind::LBrace | TokenKind::RBrace | TokenKind::Semicolon => return false,
            _ => {}
        }
    }
    false
}

fn matching_generic_open(source: &str, tokens: &[Token], close_index: usize) -> Option<usize> {
    let mut depth = 0usize;
    for index in (0..=close_index).rev() {
        match token_text(source, tokens[index]) {
            ">" => depth = depth.saturating_add(1),
            "<" => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

fn matching_call_close(tokens: &[Token], open_index: usize) -> Option<usize> {
    let mut depth = 0usize;
    for index in open_index..tokens.len() {
        match tokens[index].kind {
            TokenKind::LParen => depth = depth.saturating_add(1),
            TokenKind::RParen => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

fn call_active_parameter(
    source: &str,
    tokens: &[Token],
    open_index: usize,
    end_index: usize,
    byte_offset: usize,
) -> usize {
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut active_parameter = 0usize;
    for token in tokens
        .iter()
        .copied()
        .skip(open_index + 1)
        .take(end_index.saturating_sub(open_index + 1))
    {
        if token.start >= byte_offset {
            break;
        }
        match token.kind {
            TokenKind::LParen => paren_depth = paren_depth.saturating_add(1),
            TokenKind::RParen => paren_depth = paren_depth.saturating_sub(1),
            TokenKind::Other => match token_text(source, token) {
                "[" => bracket_depth = bracket_depth.saturating_add(1),
                "]" => bracket_depth = bracket_depth.saturating_sub(1),
                "{" => brace_depth = brace_depth.saturating_add(1),
                "}" => brace_depth = brace_depth.saturating_sub(1),
                _ => {}
            },
            TokenKind::Comma if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 => {
                active_parameter = active_parameter.saturating_add(1)
            }
            _ => {}
        }
    }
    active_parameter
}

fn call_first_argument_range(
    source: &str,
    tokens: &[Token],
    open_index: usize,
    end_index: usize,
) -> Option<Range<usize>> {
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut first_start = None;
    let mut first_end = None;
    for token in tokens
        .iter()
        .copied()
        .skip(open_index + 1)
        .take(end_index.saturating_sub(open_index + 1))
    {
        match token.kind {
            TokenKind::LParen => paren_depth = paren_depth.saturating_add(1),
            TokenKind::RParen => paren_depth = paren_depth.saturating_sub(1),
            TokenKind::Other => match token_text(source, token) {
                "[" => bracket_depth = bracket_depth.saturating_add(1),
                "]" => bracket_depth = bracket_depth.saturating_sub(1),
                "{" => brace_depth = brace_depth.saturating_add(1),
                "}" => brace_depth = brace_depth.saturating_sub(1),
                _ => {}
            },
            TokenKind::Comma if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 => {
                break;
            }
            _ => {
                first_start.get_or_insert(token.start);
                first_end = Some(token.end);
            }
        }
    }
    Some(first_start?..first_end?)
}

fn signature_parameters(signature: &str) -> Vec<SignatureParameter> {
    let Some(start) = signature.find('(') else {
        return Vec::new();
    };
    let Some(end) = signature[start + 1..].find(')').map(|end| start + 1 + end) else {
        return Vec::new();
    };
    signature[start + 1..end]
        .split(',')
        .map(str::trim)
        .filter(|parameter| !parameter.is_empty())
        .map(|parameter| SignatureParameter {
            label: parameter.to_string(),
            documentation: None,
        })
        .collect()
}

fn token_text(source: &str, token: Token) -> &str {
    &source[token.start..token.end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Instant;

    #[test]
    fn open_overlay_shadows_disk_and_close_restores_it() {
        let mut workspace = WorkspaceDocuments::default();
        workspace.set_disk_document("src/main.stasis", "function main(): i32 { return 1; }");
        let disk = workspace.snapshot();
        workspace.open_document("src/main.stasis", 3, "function main(): i32 { return 2; }");
        let dirty = workspace.snapshot();

        assert_eq!(disk.revision().get(), 1);
        assert_eq!(dirty.revision().get(), 2);
        assert_eq!(
            dirty.document("src/main.stasis").unwrap().text.as_ref(),
            "function main(): i32 { return 2; }"
        );
        assert_eq!(
            disk.document("src/main.stasis").unwrap().text.as_ref(),
            "function main(): i32 { return 1; }"
        );

        workspace.close_document("src/main.stasis");
        let closed = workspace.snapshot();
        assert_eq!(closed.revision().get(), 3);
        assert_eq!(
            closed.document("src/main.stasis").unwrap().text.as_ref(),
            "function main(): i32 { return 1; }"
        );
    }

    #[test]
    fn incremental_changes_are_atomic_and_reject_stale_versions() {
        let mut workspace = WorkspaceDocuments::default();
        workspace.open_document("src/main.stasis", 1, "score = 1;");
        workspace
            .change_document(
                "src/main.stasis",
                2,
                &[
                    TextChange::replace(8..9, "20"),
                    TextChange::replace(0..5, "total"),
                ],
            )
            .unwrap();
        let accepted = workspace.snapshot();
        assert_eq!(
            accepted.document("src/main.stasis").unwrap().text.as_ref(),
            "total = 20;"
        );

        let revision = accepted.revision();
        let error = workspace
            .change_document("src/main.stasis", 2, &[TextChange::replace_all("stale")])
            .unwrap_err();
        assert!(matches!(error, DocumentChangeError::StaleVersion { .. }));
        assert_eq!(workspace.snapshot().revision(), revision);

        let error = workspace
            .change_document(
                "src/main.stasis",
                3,
                &[TextChange::replace(0..100, "invalid")],
            )
            .unwrap_err();
        assert!(matches!(error, DocumentChangeError::InvalidRange { .. }));
        assert_eq!(workspace.snapshot().revision(), revision);
        assert_eq!(
            workspace
                .snapshot()
                .document("src/main.stasis")
                .unwrap()
                .text
                .as_ref(),
            "total = 20;"
        );
    }

    #[test]
    fn positions_convert_between_utf8_bytes_and_lsp_utf16() {
        let document = Document::overlay(1, "a\u{1f600}b\n\u{03b2}".to_string());

        assert_eq!(
            document
                .byte_offset(Position {
                    line: 0,
                    utf16_character: 3,
                })
                .unwrap(),
            5
        );
        assert_eq!(
            document.position(5).unwrap(),
            Position {
                line: 0,
                utf16_character: 3,
            }
        );
        assert_eq!(
            document.position(9).unwrap(),
            Position {
                line: 1,
                utf16_character: 1,
            }
        );
        assert_eq!(
            document.byte_offset(Position {
                line: 1,
                utf16_character: 1,
            }),
            Ok(9)
        );
        assert!(matches!(
            document.byte_offset(Position {
                line: 0,
                utf16_character: 2,
            }),
            Err(PositionError::InsideUtf16Character { .. })
        ));
        assert_eq!(
            document.position(2),
            Err(PositionError::InvalidByteOffset(2))
        );
    }

    #[test]
    fn invalid_multibyte_edit_does_not_publish_a_revision() {
        let mut workspace = WorkspaceDocuments::default();
        workspace.open_document("src/main.stasis", 1, "\u{1f600}");
        let revision = workspace.snapshot().revision();

        assert!(matches!(
            workspace.change_document("src/main.stasis", 2, &[TextChange::replace(1..4, "x")],),
            Err(DocumentChangeError::InvalidRange { .. })
        ));
        assert_eq!(workspace.snapshot().revision(), revision);
    }

    #[test]
    fn diagnostics_follow_dirty_overlay_revisions_and_clear_on_close() {
        let root = std::env::temp_dir().join("stasis-language-service-diagnostics");
        let root_text = root.to_string_lossy().replace('\\', "/");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let mut service = LanguageService::new(root_text).expect("language service");
        service.set_disk_document(path_text.clone(), "function main(): i32 { return 0; }\n");
        assert!(service.diagnostics().diagnostics.is_empty());

        service.open_document(
            path_text.clone(),
            1,
            "function main(): i32 { return 0; }\nfunction broken(): i32 { while (true) { return 1; } }\n",
        );
        let dirty_revision = service.snapshot().revision();
        let dirty = service.diagnostics();
        assert_eq!(dirty.revision, dirty_revision);
        assert_eq!(dirty.diagnostics.len(), 1);
        assert_eq!(dirty.diagnostics[0].severity, DiagnosticSeverity::Error);
        assert_eq!(dirty.diagnostics[0].source, "stasis");
        assert_eq!(dirty.diagnostics[0].path, path_text);
        assert!(dirty.diagnostics[0].message.contains("while"));
        assert_eq!(
            &service
                .snapshot()
                .document(&path_text)
                .expect("dirty document")
                .text[dirty.diagnostics[0].range.clone()],
            "{ while (true) { return 1; } }"
        );

        service.close_document(&path_text);
        let restored = service.diagnostics();
        assert!(restored.revision > dirty.revision);
        assert!(restored.diagnostics.is_empty());
    }

    #[test]
    fn vscode_fixture_is_clean_under_full_workspace_check() {
        let root = std::env::temp_dir().join(format!(
            "stasis-language-service-vscode-fixture-{}",
            std::process::id()
        ));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(root.join("src")).expect("fixture source directory");
        fs::write(
            root.join("stasis.json"),
            r#"{
  "manifest_version": 1,
  "name": "vscode_e2e",
  "entry": "src/main.stasis",
  "tests": "tests",
  "output": "build",
  "stdlib": "toolchain"
}"#,
        )
        .expect("fixture manifest");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = include_str!("../../../vscode-stasis/test/fixture/src/main.stasis");
        fs::write(&path, source).expect("fixture source");
        let helper_path = root.join("src/helper.stasis");
        let helper_source = include_str!("../../../vscode-stasis/test/fixture/src/helper.stasis");
        fs::write(&helper_path, helper_source).expect("fixture helper source");
        let unused_path = root.join("src/unused.stasis");
        let unused_source = include_str!("../../../vscode-stasis/test/fixture/src/unused.stasis");
        fs::write(&unused_path, unused_source).expect("fixture unused source");
        // The VS Code formatter opens a workspace-root document before asking
        // for the import quick fix.  Keep the same unrelated global here: it
        // must not shadow the f32 locals/parameters in the materialized stdlib.
        let format_path = root.join(format!("format-input-{}.stasis", std::process::id()));
        let format_path_text = format_path.to_string_lossy().replace('\\', "/");
        let format_source = "global value: i32;\n";
        fs::write(&format_path, format_source).expect("fixture formatter source");
        let toolchain_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src");
        let mut toolchain_documents = Vec::new();
        for directory in ["", "internal", "testing"] {
            let source_directory = toolchain_source.join("stdlib").join(directory);
            let cached_directory = root
                .join(".stasis_cache/toolchain/src/stdlib")
                .join(directory);
            fs::create_dir_all(&cached_directory).expect("toolchain cache directory");
            for entry in std::fs::read_dir(source_directory).expect("toolchain source directory") {
                let entry = entry.expect("toolchain source entry");
                if entry.path().extension().and_then(|value| value.to_str()) != Some("stasis") {
                    continue;
                }
                let cached_path = cached_directory.join(entry.file_name());
                fs::copy(entry.path(), &cached_path).expect("cached toolchain source");
                toolchain_documents.push((
                    cached_path.to_string_lossy().replace('\\', "/"),
                    fs::read_to_string(entry.path()).expect("toolchain source text"),
                ));
            }
        }
        assert!(toolchain_documents.iter().any(|(path, source)| {
            path.ends_with("/stdlib/memory.stasis")
                && source.contains("mem_set_f32(dst, dst_cap, dst_index, 0.0, count)")
        }));
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source);
        service.set_disk_document(
            helper_path.to_string_lossy().replace('\\', "/"),
            helper_source,
        );
        service.set_disk_document(
            unused_path.to_string_lossy().replace('\\', "/"),
            unused_source,
        );
        service.set_disk_document(format_path_text, format_source);
        for (path, source) in toolchain_documents {
            service.set_disk_document(path, source);
        }

        let report = service.diagnostics();
        assert!(
            report.diagnostics.is_empty(),
            "fixture diagnostics: {:?}",
            report.diagnostics
        );

        service.open_document(
            path_text.clone(),
            1,
            format!(
                "{source}\nfunction lsp_diagnostic_probe(): i32 {{ while (true) {{ return 1; }} }}\n"
            ),
        );
        let dirty = service.diagnostics();
        assert!(
            dirty
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("while")),
            "dirty fixture diagnostics: {:?}",
            dirty.diagnostics
        );
        let compiler_diagnostic = dirty
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.message.contains("while"))
            .expect("fixture compiler diagnostic");
        assert_eq!(
            &service
                .snapshot()
                .document(&path_text)
                .expect("dirty fixture document")
                .text[compiler_diagnostic.range.clone()],
            "{ while (true) { return 1; } }"
        );

        service.open_document(
            path_text.clone(),
            2,
            format!("import \"missing.stasis\";\n{source}"),
        );
        let missing = service.diagnostics();
        assert_eq!(missing.diagnostics.len(), 1);
        assert_eq!(missing.diagnostics[0].code, "stasis.missingModule");
        let actions = service
            .code_actions(&path_text, &["quickfix".to_string()])
            .expect("fixture missing-import quick fix");
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].title, "Remove unresolved import 'missing'");
        assert_eq!(
            actions[0]
                .diagnostic_origin
                .as_ref()
                .map(|origin| origin.path.as_str()),
            Some(path_text.as_str())
        );
        assert_eq!(actions[0].edits[0].path, path_text);

        let memory_source = "import \"../.stasis_cache/toolchain/src/stdlib/memory.stasis\";\n\
import \"missing.stasis\";\n\
global memory_probe: f32[1];\n\
function main(): i32 { return mem_zero_f32(memory_probe, 1, 0, 1); }\n";
        service.open_document(path_text.clone(), 3, memory_source);
        let memory_missing = service.diagnostics();
        assert_eq!(memory_missing.diagnostics.len(), 1);
        assert_eq!(memory_missing.diagnostics[0].code, "stasis.missingModule");
        let memory_actions = service
            .code_actions(&path_text, &["quickfix".to_string()])
            .expect("memory-backed missing-import quick fix");
        assert_eq!(memory_actions.len(), 1);
        assert_eq!(
            memory_actions[0].title,
            "Remove unresolved import 'missing'"
        );
        fs::remove_dir_all(root).ok();
    }

    fn intelligence_service() -> (LanguageService, String, String) {
        let root = std::env::temp_dir().join("stasis-language-service-intelligence");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = r#"struct Enemy { hp: i32; }

// Creates an enemy with explicit health.
function spawn_enemy(count: i32, health: i32): i32 {
    let enemy: Enemy;
    enemy.hp = health;
    return enemy.hp;
}

function main(): i32 {
    let foe: Enemy;
    foe.hp = 3;
    spawn_enemy(1, foe.hp);
    return foe.hp;
}
"#
        .to_string();
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source.clone());
        (service, path_text, source)
    }

    #[test]
    fn completion_uses_typed_dirty_snapshot_scope_and_replacement_range() {
        let (mut service, path, source) = intelligence_service();
        let cursor = source.find("foe.hp = 3").expect("field expression") + "foe.h".len();
        let completion = service.completion(&path, cursor, 64).expect("completion");
        let field = completion
            .items
            .iter()
            .find(|item| item.text == "foe.hp")
            .expect("typed field completion");
        assert_eq!(field.kind, "field");
        assert_eq!(field.type_name.as_deref(), Some("i32"));
        assert_eq!(&source[completion.replacement_start..cursor], "foe.h");

        let function_cursor =
            source.find("spawn_enemy(1").expect("function call") + "spawn_e".len();
        let functions = service
            .completion(&path, function_cursor, 64)
            .expect("function completion");
        let function = functions
            .items
            .iter()
            .find(|item| item.text == "spawn_enemy")
            .expect("function completion item");
        assert_eq!(function.insert_text, "spawn_enemy");
        assert!(!function.snippet);
        assert!(function.documentation.is_none());
        let resolution = service
            .resolve_completion(&path, function.resolve_data.expect("resolve data"))
            .expect("completion resolve")
            .expect("current completion resolution");
        assert_eq!(
            resolution.documentation.as_deref(),
            Some("Creates an enemy with explicit health.")
        );

        let snippet_source = source.replace("spawn_enemy(1, foe.hp);", "spawn_e");
        let snippet_cursor = snippet_source.rfind("spawn_e").expect("partial call") + 7;
        service.open_document(path.clone(), 1, snippet_source);
        let snippet = service
            .completion(&path, snippet_cursor, 64)
            .expect("snippet completion");
        let function = snippet
            .items
            .iter()
            .find(|item| item.text == "spawn_enemy")
            .expect("snippet function item");
        assert_eq!(function.insert_text, "spawn_enemy(${1:count}, ${2:health})");
        assert!(function.snippet);
    }

    #[test]
    fn broken_dirty_source_uses_last_good_index_for_read_only_queries() {
        let (mut service, path, source) = intelligence_service();
        let call = source.find("spawn_enemy(1").expect("call") + 2;
        assert_eq!(
            service
                .definition(&path, call)
                .expect("warm definition")
                .len(),
            1
        );

        let broken = format!("{source}\nfunction unfinished(): i32 {{");
        service.open_document(path.clone(), 1, broken);
        let definitions = service
            .definition(&path, call)
            .expect("last-good definition during syntax error");
        assert_eq!(definitions.len(), 1);
        assert_eq!(&source[definitions[0].range.clone()], "spawn_enemy");
        assert!(service
            .completion(&path, call, 64)
            .expect("last-good completion during syntax error")
            .items
            .iter()
            .any(|item| item.text == "spawn_enemy"));
        assert!(service.prepare_rename(&path, call).is_err());
        assert_eq!(service.diagnostics().diagnostics.len(), 1);
    }

    #[test]
    fn semantic_tokens_recover_only_unchanged_regions_of_broken_source() {
        let (mut service, path, source) = intelligence_service();
        let warm = service
            .semantic_tokens(&path)
            .expect("warm semantic tokens");
        assert!(warm.iter().any(|token| token.kind == "function"));
        assert!(warm.iter().any(|token| token.kind == "field"));

        let broken = source.replace("foe.hp = 3;", "foe.");
        service.open_document(path.clone(), 1, broken.clone());
        let recovered = service
            .semantic_tokens(&path)
            .expect("recovered semantic tokens");
        assert!(recovered
            .iter()
            .all(|token| broken.get(token.range.clone()).is_some()));
        assert!(recovered.iter().any(|token| {
            token.kind == "function" && broken.get(token.range.clone()) == Some("spawn_enemy")
        }));
        assert!(recovered.iter().any(|token| {
            token.kind == "field" && broken.get(token.range.clone()) == Some("hp")
        }));
    }

    #[test]
    fn inlay_hints_publish_inferred_types_parameters_and_last_good_recovery() {
        let root = std::env::temp_dir().join("stasis-language-service-inlay-hints");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = "function add(amount: i32, bonus: i32): i32 { return amount + bonus; }\nfunction main(): i32 { let total = add(1, 2); return total; }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source);
        let warm = service.inlay_hints(&path_text).expect("inlay hints");
        assert!(warm.iter().any(|hint| {
            hint.kind == LanguageInlayHintKind::Type
                && hint.label == ": i32"
                && &source[hint.anchor.clone()] == "total"
        }));
        assert!(warm.iter().any(|hint| {
            hint.kind == LanguageInlayHintKind::Parameter
                && hint.label == "amount:"
                && &source[hint.anchor.clone()] == "1"
        }));

        let broken = format!("function unfinished(): i32 {{\n{source}");
        service.open_document(path_text.clone(), 1, broken.clone());
        let recovered = service
            .inlay_hints(&path_text)
            .expect("last-good inlay hints");
        assert!(recovered.iter().any(|hint| {
            hint.kind == LanguageInlayHintKind::Type
                && broken.get(hint.anchor.clone()) == Some("total")
        }));
        assert!(recovered.iter().any(|hint| {
            hint.kind == LanguageInlayHintKind::Parameter
                && broken.get(hint.anchor.clone()) == Some("1")
        }));
    }

    #[test]
    fn incomplete_call_keeps_global_receiver_field_completion() {
        let root = std::env::temp_dir().join("stasis-language-service-recovery-completion");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let good = "struct State { x: i32; }\nglobal state: State;\nfunction a(value: i32): i32 { return value; }\nfunction b(): i32 { return a(state.x); }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), good);
        let warm_cursor = good.find("state.x").expect("warm receiver") + "state.".len();
        assert!(service
            .completion(&path_text, warm_cursor, 64)
            .expect("warm completion")
            .items
            .iter()
            .any(|item| item.text == "state.x"));

        for broken in [
            "struct State { x: i32; }\nglobal state: State;\nfunction a(value: i32): i32 { return value; }\nfunction b(): i32 { a(state.",
            "struct State { x: i32; }\nglobal state: State;\nfunction a(value: i32): i32 { return value; }\nfunction b(): i32 { a(state.\n}\n",
        ] {
            service.open_document(path_text.clone(), 1, broken);
            let completion = service
                .completion(&path_text, broken.find("state.").unwrap() + "state.".len(), 64)
                .expect("recovered field completion");
            assert!(completion.items.iter().any(|item| item.text == "state.x"));
        }
    }

    #[test]
    fn completion_adds_import_for_unreachable_workspace_symbol() {
        let root = std::env::temp_dir().join("stasis-language-service-auto-import");
        let main_path = root.join("src/main.stasis");
        let helper_path = root.join("src/helper.stasis");
        let main_text = main_path.to_string_lossy().replace('\\', "/");
        let source = "function main(): i32 { return hel; }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(main_text.clone(), source);
        service.set_disk_document(
            helper_path.to_string_lossy(),
            "function helper(): i32 { return 1; }\n",
        );

        let cursor = source.find("hel").expect("query") + 3;
        let completion = service
            .completion(&main_text, cursor, 64)
            .expect("completion");
        let helper = completion
            .items
            .iter()
            .find(|item| item.text == "helper")
            .expect("helper completion");
        assert!(helper.additional_text_edits.is_empty());
        assert!(helper.documentation.is_none());
        let resolution = service
            .resolve_completion(&main_text, helper.resolve_data.expect("resolve data"))
            .expect("completion resolve")
            .expect("current completion resolution");
        assert_eq!(resolution.additional_text_edits.len(), 1);
        assert_eq!(resolution.additional_text_edits[0].range, 0..0);
        assert_eq!(
            resolution.additional_text_edits[0].text,
            "import \"helper.stasis\";\n"
        );

        let stale_data = helper.resolve_data.expect("resolve data");
        service.open_document(
            main_text.clone(),
            1,
            format!("{source}function unfinished() {{"),
        );
        let stale = service
            .resolve_completion(&main_text, stale_data)
            .expect("stale completion resolve")
            .expect("last-good documentation resolution");
        assert!(stale.additional_text_edits.is_empty());
    }

    #[test]
    fn organize_imports_code_action_is_current_compiler_validated_edit() {
        let root = std::env::temp_dir().join("stasis-language-service-organize-imports");
        let main_path = root.join("src/main.stasis");
        let main_text = main_path.to_string_lossy().replace('\\', "/");
        let source = "import \"unused.stasis\";\nimport \"helper.stasis\";\nimport \"helper.stasis\";\nfunction main(): i32 { return helper(); }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(main_text.clone(), source);
        service.set_disk_document(
            root.join("src/helper.stasis").to_string_lossy(),
            "function helper(): i32 { return 1; }\n",
        );
        service.set_disk_document(
            root.join("src/unused.stasis").to_string_lossy(),
            "function unrelated(): i32 { return 2; }\n",
        );

        let actions = service
            .code_actions(&main_text, &["source.organizeImports".to_string()])
            .expect("code actions");
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].kind, "source.organizeImports");
        assert!(actions[0].preferred);
        assert!(actions[0].diagnostic_origin.is_none());
        assert_eq!(actions[0].edits[0].range, 0..source.len());
        assert_eq!(
            actions[0].edits[0].new_text,
            "import \"helper.stasis\";\nfunction main(): i32 { return helper(); }\n"
        );

        service.open_document(
            main_text.clone(),
            1,
            format!("{source}function unfinished(): i32 {{"),
        );
        assert!(service
            .code_actions(&main_text, &["source.organizeImports".to_string()])
            .expect("safe broken-source actions")
            .is_empty());
    }

    #[test]
    fn structured_import_quick_fixes_are_compiler_validated() {
        let root = std::env::temp_dir().join("stasis-language-service-quick-fixes");
        let main_path = root.join("src/main.stasis");
        let main_text = main_path.to_string_lossy().replace('\\', "/");
        let source = "import \"missing.stasis\";\nfunction main(): i32 { return 0; }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(main_text.clone(), source);

        let report = service.diagnostics();
        assert_eq!(report.diagnostics.len(), 1);
        assert_eq!(report.diagnostics[0].code, "stasis.missingModule");
        let actions = service
            .code_actions(&main_text, &["quickfix".to_string()])
            .expect("quick fixes");
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].kind, "quickfix");
        assert_eq!(
            actions[0].diagnostic_code.as_deref(),
            Some("stasis.missingModule")
        );
        assert_eq!(
            actions[0].diagnostic_origin,
            Some(LanguageDiagnosticOrigin {
                path: main_text.clone(),
                range: 7..23,
            })
        );
        assert_eq!(
            &source[actions[0].edits[0].range.clone()],
            "import \"missing.stasis\";\n"
        );
        assert!(actions[0].edits[0].new_text.is_empty());
    }

    #[test]
    fn duplicate_import_quick_fix_preserves_the_compiling_import() {
        let root = std::env::temp_dir().join("stasis-language-service-duplicate-import-fix");
        let main_path = root.join("src/main.stasis");
        let main_text = main_path.to_string_lossy().replace('\\', "/");
        let source = "import \"helper.stasis\";\nimport \"helper.stasis\";\nfunction main(): i32 { return helper(); }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(main_text.clone(), source);
        service.set_disk_document(
            root.join("src/helper.stasis").to_string_lossy(),
            "function helper(): i32 { return 1; }\n",
        );

        let actions = service
            .code_actions(&main_text, &["quickfix".to_string()])
            .expect("duplicate import quick fix");
        assert_eq!(actions.len(), 1);
        assert_eq!(
            actions[0].diagnostic_code.as_deref(),
            Some("stasis.duplicateImportAlias")
        );
        assert_eq!(
            &source[actions[0].edits[0].range.clone()],
            "import \"helper.stasis\";\n"
        );
        assert_eq!(
            actions[0].edits[0].range.start,
            source.rfind("import").unwrap()
        );
    }

    #[test]
    fn hover_reports_inferred_type_owner_signature_and_documentation() {
        let (mut service, path, source) = intelligence_service();
        let field_start = source.rfind("foe.hp").expect("field hover");
        let field = service
            .hover(&path, field_start + 5)
            .expect("hover")
            .expect("field information");
        assert_eq!(field.symbol, "foe.hp");
        assert_eq!(field.kind, "field");
        assert_eq!(field.type_name.as_deref(), Some("i32"));
        assert_eq!(field.owner.as_deref(), Some("Enemy"));

        let function_start = source.find("spawn_enemy(1").expect("function call");
        let function = service
            .hover(&path, function_start + 2)
            .expect("hover")
            .expect("function information");
        assert_eq!(
            function.signatures,
            vec!["spawn_enemy(count: i32, health: i32): i32"]
        );
        assert_eq!(
            function.documentation.as_deref(),
            Some("Creates an enemy with explicit health.")
        );
    }

    #[test]
    fn non_call_hover_does_not_borrow_same_named_imported_function_signature() {
        let root = std::env::temp_dir().join("stasis-language-service-hover-identity");
        let main_path = root.join("src/main.stasis");
        let main_text = main_path.to_string_lossy().replace('\\', "/");
        let main_source = "import \"generic.stasis\";\nglobal score: i32;\nfunction main(): i32 { score += 1; return score; }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("service");
        service.set_disk_document(main_text.clone(), main_source);
        service.set_disk_document(
            root.join("src/generic.stasis")
                .to_string_lossy()
                .replace('\\', "/"),
            "struct Box<N: i32> { value: i32; }\nfunction score(self: Box<N>): i32 { return self.value + N; }\n",
        );

        let use_offset = main_source.find("score +=").expect("global score use");
        let hover = service
            .hover(&main_text, use_offset + 2)
            .expect("hover")
            .expect("global hover");

        assert_eq!(hover.kind, "global");
        assert_eq!(hover.type_name.as_deref(), Some("i32"));
        assert!(hover.signatures.is_empty());
    }

    #[test]
    fn receiver_bound_generic_hover_signature_help_and_rename_use_canonical_metadata() {
        let root = std::env::temp_dir().join("stasis-language-service-generics");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = "struct Buffer<N: i32> { values: i32[N]; }\nfunction clear(buffer: Buffer<N>): void { let count: i32 = N; return; }\nglobal samples: Buffer<4>;\nfunction main(): void { clear(samples); samples.clear(); }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("service");
        service.set_disk_document(path_text.clone(), source);

        let free_call = source
            .find("clear(samples)")
            .expect("free receiver-bound call");
        let free_hover = service
            .hover(&path_text, free_call + 2)
            .expect("generic hover")
            .expect("generic hover info");
        assert_eq!(
            free_hover.signatures,
            vec!["clear(buffer: Buffer<4>): void"]
        );

        let dot_call = source
            .find("samples.clear()")
            .expect("dot receiver-bound call");
        let dot_hover = service
            .hover(&path_text, dot_call + "samples.".len() + 2)
            .expect("dot generic hover")
            .expect("dot generic hover info");
        assert_eq!(dot_hover.signatures, free_hover.signatures);

        let free_definition = service
            .definition(&path_text, free_call + 2)
            .expect("free receiver-bound definition");
        let dot_definition = service
            .definition(&path_text, dot_call + "samples.".len() + 2)
            .expect("dot receiver-bound definition");
        assert_eq!(free_definition, dot_definition);

        let free_references = service
            .references(&path_text, free_call + 2, true)
            .expect("free receiver-bound references");
        let dot_references = service
            .references(&path_text, dot_call + "samples.".len() + 2, true)
            .expect("dot receiver-bound references");
        assert_eq!(free_references, dot_references);

        let clear_declaration =
            source.find("function clear").expect("function declaration") + "function ".len();
        let prepared = service
            .prepare_rename(&path_text, clear_declaration)
            .expect("receiver-bound function rename preparation");
        assert_eq!(prepared.kind, "function");
        let renamed = service
            .rename(&path_text, clear_declaration, "reset")
            .expect("receiver-bound function rename");
        assert_eq!(renamed.kind, "function");
        assert!(renamed.edits.len() >= 3);

        for (call, cursor_offset) in [
            (free_call, "clear(".len()),
            (dot_call, "samples.clear(".len()),
        ] {
            let help = service
                .signature_help(&path_text, call + cursor_offset)
                .expect("generic signature help")
                .expect("generic call signature");
            assert_eq!(help.signatures[0].label, "clear(buffer: Buffer<4>): void");
        }

        let parameter = source.find("Buffer<N>").expect("generic use") + "Buffer<".len();
        let prepared = service
            .prepare_rename(&path_text, parameter)
            .expect("generic parameter rename preparation");
        assert_eq!(prepared.kind, "generic_parameter");
        assert_eq!(prepared.placeholder, "N");
        let renamed = service
            .rename(&path_text, parameter, "Count")
            .expect("generic parameter rename");
        assert_eq!(renamed.kind, "generic_parameter");
        assert_eq!(renamed.edits.len(), 2);
    }

    #[test]
    fn legacy_explicit_generic_call_keeps_the_canonical_signature_context() {
        let source = "clear::<4>(samples)";
        let cursor = source.find('(').expect("legacy call open") + 1;
        let call = call_context(source, cursor)
            .expect("legacy call context")
            .expect("legacy call");
        assert_eq!(call.target, "clear");
        assert_eq!(call.active_parameter, 0);
        assert!(call.explicit_generic);
    }

    #[test]
    fn call_context_selects_the_innermost_nested_call_and_ignores_comparisons() {
        let nested = "outer(inner(1))";
        let nested_cursor = nested.find('1').expect("nested argument") + 1;
        assert_eq!(
            call_context(nested, nested_cursor)
                .expect("nested call context")
                .expect("nested call")
                .target,
            "inner"
        );

        let comparison = "a < b > (c)";
        let comparison_cursor = comparison.find('c').expect("comparison argument") + 1;
        assert!(call_context(comparison, comparison_cursor)
            .expect("comparison context")
            .is_none());
    }

    #[test]
    fn declaration_hover_is_not_treated_as_a_call() {
        let root = std::env::temp_dir().join("stasis-language-service-declaration-hover");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = concat!(
            "struct Buffer<N: i32> { values: i32[N]; }\n",
            "function clear(buffer: Buffer<N>): void { return; }\n",
            "global samples: Buffer<4>;\n",
            "function main(): void { clear(samples); }\n",
        );
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source);
        let declaration = source.find("function clear").expect("declaration") + "function ".len();
        let hover = service
            .hover(&path_text, declaration + 2)
            .expect("declaration hover")
            .expect("declaration hover information");
        assert_eq!(hover.signatures, vec!["clear(buffer: Buffer<N>): void"]);
    }

    #[test]
    fn providers_reuse_last_good_tokens_before_a_later_unterminated_string() {
        let root = std::env::temp_dir().join("stasis-language-service-later-lexer-error");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source =
            "function add(value: i32): i32 { return value; }\nfunction main(): i32 { return add(1); }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source);
        let call = source.find("add(1)").expect("call");
        service
            .hover(&path_text, call + 2)
            .expect("warm hover")
            .expect("warm hover info");

        let broken = format!("{source}\n\"unterminated");
        service.open_document(path_text.clone(), 1, broken);
        let hover = service
            .hover(&path_text, call + 2)
            .expect("hover before later lexer error")
            .expect("hover before later lexer error info");
        assert_eq!(hover.symbol, "add");
        let completion = service
            .completion(&path_text, call + 3, 64)
            .expect("completion before later lexer error");
        assert!(completion.items.iter().any(|item| item.text == "add"));
    }

    #[test]
    fn explicit_generic_calls_keep_diagnostics_but_suppress_all_providers() {
        let root = std::env::temp_dir().join("stasis-language-service-explicit-generics");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = "struct Buffer<N: i32> { values: i32[N]; }\nfunction clear(buffer: Buffer<N>): void { return; }\nglobal samples: Buffer<4>;\nfunction main(): void { clear<4>(samples); samples.clear::<4>(); }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source);

        let diagnostics = service.diagnostics();
        assert_eq!(diagnostics.diagnostics.len(), 1);
        assert_eq!(
            diagnostics.diagnostics[0].code,
            "stasis.explicitGenericCall"
        );
        assert_eq!(diagnostics.diagnostics[0].related.len(), 1);
        assert_eq!(diagnostics.diagnostics[0].related[0].symbol, "clear");

        for (needle, offset) in [
            ("clear<4>", 2usize),
            ("samples.clear::<4>", "samples.".len() + 2),
        ] {
            let start = source.find(needle).expect("explicit call") + offset;
            assert!(service
                .hover(&path_text, start)
                .expect("explicit hover")
                .is_none());
            assert!(service
                .signature_help(&path_text, start)
                .expect("explicit signature")
                .is_none());
            assert!(service
                .completion(&path_text, start, 64)
                .expect("explicit completion")
                .items
                .is_empty());
        }
    }

    #[test]
    fn generic_type_and_extent_signatures_project_identically_for_free_and_dot_calls() {
        let root = std::env::temp_dir().join("stasis-language-service-concrete-generics");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = "struct Buffer<T: type, N: i32> { values: T[N]; }\nfunction append(buffer: Buffer<T, N>, value: T): bool { return true; }\nglobal samples: Buffer<i32, 4>;\nfunction main(): void { append(samples, 2); samples.append(3); }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source);

        let free_call = source.find("append(samples").expect("free call");
        let dot_call = source.find("samples.append(").expect("dot call");
        let free_hover = service
            .hover(&path_text, free_call + 2)
            .expect("free hover")
            .expect("free hover info");
        let dot_hover = service
            .hover(&path_text, dot_call + "samples.".len() + 2)
            .expect("dot hover")
            .expect("dot hover info");
        assert_eq!(
            free_hover.signatures,
            vec!["append(buffer: Buffer<i32, 4>, value: i32): bool"]
        );
        assert_eq!(dot_hover.signatures, free_hover.signatures);

        let free_help = service
            .signature_help(&path_text, free_call + "append(samples, ".len())
            .expect("free signature")
            .expect("free signature help");
        let dot_help = service
            .signature_help(&path_text, dot_call + "samples.append(".len())
            .expect("dot signature")
            .expect("dot signature help");
        assert_eq!(free_help.signatures[0].label, dot_help.signatures[0].label);
        assert_eq!(
            free_help.signatures[0].label,
            "append(buffer: Buffer<i32, 4>, value: i32): bool"
        );
    }

    #[test]
    fn canonical_method_completion_omits_the_bound_receiver_argument() {
        let item = WorkshopCompletionItem {
            text: "samples.append".to_string(),
            kind: "method".to_string(),
            detail: "append(buffer: Buffer<T>, value: T): bool".to_string(),
            file: "src/main.stasis".to_string(),
            owner: Some("Buffer<T>".to_string()),
            signature: Some("append(buffer: Buffer<T>, value: T): bool".to_string()),
            type_name: None,
            generic_parameters: Vec::new(),
            scope: None,
            exposure: stasis_compiler::frontend::workshop::WorkshopExposure::Public,
        };
        assert_eq!(
            completion_insert_text(&item, "samples.", "samples.".len()),
            ("samples.append(${1:value})".to_string(), true)
        );
    }

    #[test]
    fn hover_uses_only_hash_and_type_compatible_live_observations() {
        let root = std::env::temp_dir().join("stasis-language-service-live-hover");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = "global score: i32;\nfunction main(): i32 { return score; }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source);
        service.publish_live_observations(LiveObservationBatch {
            session_id: "test-session".into(),
            generation: 4,
            source_hashes: BTreeMap::from([
                ("src/main.stasis".into(), workshop_source_hash(source)),
                (
                    ".stasis_cache/toolchain/src/stdlib/graphics.stasis".into(),
                    "accepted-toolchain-hash".into(),
                ),
            ]),
            observations: vec![LiveObservation {
                path: "score".into(),
                type_name: Some("i32".into()),
                value: "7".into(),
                tick: 12,
            }],
            indexed_collections: Vec::new(),
            complete: true,
        });
        let offset = source.rfind("score").expect("score use") + 2;
        assert_eq!(
            service
                .hover(&path_text, offset)
                .expect("compatible hover")
                .and_then(|hover| hover.live_value),
            Some("7 (tick 12)".into())
        );

        let changed = source.replace("return score", "return score + 0");
        service.open_document(path_text.clone(), 1, changed.clone());
        let changed_offset = changed.rfind("score").expect("changed score") + 2;
        assert_eq!(
            service
                .hover(&path_text, changed_offset)
                .expect("stale hover")
                .and_then(|hover| hover.live_value),
            None
        );
    }

    #[test]
    fn compatible_runtime_layout_completes_indexed_collection_fields() {
        let root = std::env::temp_dir().join("stasis-language-service-indexed-live-completion");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = "struct Enemy { hp: i32; speed: i32; }\nstruct State { enemies: Enemy[2]; }\nglobal state: State;\nfunction main(): i32 { return state.enemies[0].speed; }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source);
        service.publish_live_observations(LiveObservationBatch {
            session_id: "indexed-session".into(),
            generation: 1,
            source_hashes: BTreeMap::from([
                ("src/main.stasis".into(), workshop_source_hash(source)),
                (
                    ".stasis_cache/toolchain/src/stdlib/graphics.stasis".into(),
                    "accepted-toolchain-hash".into(),
                ),
            ]),
            observations: Vec::new(),
            indexed_collections: vec![LiveIndexedCollection {
                path: "state.enemies".into(),
                fields: BTreeMap::from([
                    ("hp".into(), "i32".into()),
                    ("speed".into(), "i32".into()),
                ]),
            }],
            complete: true,
        });
        let cursor =
            source.find("state.enemies[0].").expect("indexed receiver") + "state.enemies[0].".len();
        let completion = service
            .completion(&path_text, cursor, 64)
            .expect("indexed completion");
        assert!(completion
            .items
            .iter()
            .any(|item| item.text == "state.enemies[0].hp"));
        assert!(completion
            .items
            .iter()
            .any(|item| item.text == "state.enemies[0].speed"));
    }

    #[test]
    fn signature_help_tracks_active_parameter() {
        let (mut service, path, source) = intelligence_service();
        let cursor = source.find("spawn_enemy(1, foe").expect("call") + "spawn_enemy(1, ".len();
        let help = service
            .signature_help(&path, cursor)
            .expect("signature help")
            .expect("call signature");
        assert_eq!(help.active_parameter, 1);
        assert_eq!(help.active_signature, 0);
        assert_eq!(
            help.signatures[0].label,
            "spawn_enemy(count: i32, health: i32): i32"
        );
        assert_eq!(help.signatures[0].parameters[1].label, "health: i32");
        assert_eq!(
            help.signatures[0].documentation.as_deref(),
            Some("Creates an enemy with explicit health.")
        );
    }

    #[test]
    fn navigation_and_symbols_share_compiler_owned_spans() {
        let (mut service, path, source) = intelligence_service();
        let punctuation = source.find('{').expect("struct body");
        assert!(service
            .definition(&path, punctuation)
            .expect("definition miss")
            .is_empty());
        let call = source.find("spawn_enemy(1").expect("function call") + 2;
        let definitions = service.definition(&path, call).expect("definition");
        assert_eq!(definitions.len(), 1);
        assert_eq!(definitions[0].path, path);
        assert_eq!(&source[definitions[0].range.clone()], "spawn_enemy");

        let references = service.references(&path, call, true).expect("references");
        assert!(references.len() >= 2);
        assert!(references
            .iter()
            .all(|location| &source[location.range.clone()] == "spawn_enemy"));

        let document = service.document_symbols(&path).expect("document symbols");
        assert!(document
            .iter()
            .any(|symbol| { symbol.name == "Enemy" && symbol.kind == LanguageSymbolKind::Struct }));
        assert!(document.iter().any(|symbol| {
            symbol.name == "spawn_enemy" && symbol.kind == LanguageSymbolKind::Function
        }));
        let workspace = service
            .workspace_symbols("spawn", 64)
            .expect("workspace symbols");
        assert_eq!(workspace.len(), 1);
        assert_eq!(workspace[0].name, "spawn_enemy");
    }

    #[test]
    fn generic_references_are_scoped_by_the_requested_position() {
        let root = std::env::temp_dir().join("stasis-language-service-generic-references");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = concat!(
            "struct Buffer<T: type, N: i32> { values: T[N]; }\n",
            "function first(value: Buffer<T, N>): i32 { return N; }\n",
            "function second(value: Buffer<T, N>): i32 { return N; }",
        );
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source);

        for function in ["first", "second"] {
            let declaration = source
                .find(&format!("function {function}(value: Buffer<T, N>"))
                .expect("generic function")
                + format!("function {function}(value: Buffer<T, ").len();
            let references = service
                .references(&path_text, declaration, true)
                .expect("scoped generic references");
            assert_eq!(references.len(), 2);
            let function_start = source
                .find(&format!("function {function}"))
                .expect("function start");
            let function_end = source[function_start..]
                .find('}')
                .map(|offset| function_start + offset + 1)
                .expect("function end");
            assert!(references.iter().all(|reference| {
                function_start <= reference.range.start && reference.range.end <= function_end
            }));
        }
    }

    #[test]
    fn generic_reference_probe_preserves_non_generic_member_references() {
        let root = std::env::temp_dir().join("stasis-language-service-member-references");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = concat!(
            "struct Enemy { hp: i32; }\n",
            "global foe: Enemy;\n",
            "function main(): i32 { foe . hp = 3; return foe . hp; }",
        );
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source);
        let member = source.rfind("foe . hp").expect("member reference") + "foe . ".len();

        let references = service
            .references(&path_text, member, true)
            .expect("non-generic member references");
        assert!(references.len() >= 3);
        assert!(references.iter().all(|reference| {
            let text = source[reference.range.clone()]
                .chars()
                .filter(|character| !character.is_whitespace())
                .collect::<String>();
            matches!(text.as_str(), "hp" | "foe.hp")
        }));
    }

    #[test]
    fn internal_declarations_are_projected_from_discovery_but_remain_navigable() {
        let root = std::env::temp_dir().join("stasis-language-service-internal-discovery");
        let main_path = root.join("src/main.stasis");
        let api_path = root.join("src/api.stasis");
        let main_path = main_path.to_string_lossy().replace('\\', "/");
        let api_path = api_path.to_string_lossy().replace('\\', "/");
        let main_source = concat!(
            "import \"api.stasis\";\n",
            "function main(): i32 { return raw_helper(); }\n",
        );
        let api_source = concat!(
            "function public_wrapper(): i32 { return raw_helper(); }\n",
            "function @internal raw_helper(): i32 { return 7; }\n",
        );
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(main_path.clone(), main_source);
        service.set_disk_document(api_path.clone(), api_source);

        let external_cursor = main_source.find("raw_helper").expect("external call") + 4;
        let external = service
            .completion(&main_path, external_cursor, 64)
            .expect("external completion");
        assert!(!external.items.iter().any(|item| item.text == "raw_helper"));

        let internal_cursor = api_source.find("raw_helper").expect("internal call") + 4;
        let internal = service
            .completion(&api_path, internal_cursor, 64)
            .expect("internal completion");
        assert!(internal.items.iter().any(|item| item.text == "raw_helper"));

        assert!(service
            .workspace_symbols("raw_helper", 64)
            .expect("workspace symbols")
            .is_empty());
        let definitions = service
            .definition(&main_path, external_cursor)
            .expect("internal definition");
        assert_eq!(definitions.len(), 1);
        assert_eq!(definitions[0].path, api_path);
        let hover = service
            .hover(&main_path, external_cursor)
            .expect("internal hover")
            .expect("internal hover info");
        assert_eq!(hover.symbol, "raw_helper");
        assert_eq!(hover.signatures, vec!["raw_helper(): i32"]);
        let references = service
            .references(&main_path, external_cursor, true)
            .expect("internal references");
        assert!(references.len() >= 3);
    }

    #[test]
    fn same_function_bindings_navigate_to_the_lexically_visible_declaration() {
        let root = std::env::temp_dir().join("stasis-language-service-local-navigation");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = "global value: i32;\nfunction compute(seed: i32): i32 {\n    let value = seed;\n    {\n        let value: i32 = 2;\n        value += 1;\n    }\n    return value;\n}\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source);

        let parameter_use = source.find("= seed").expect("parameter use") + 3;
        let parameter = service
            .definition(&path_text, parameter_use)
            .expect("parameter definition");
        assert_eq!(parameter.len(), 1);
        assert_eq!(&source[parameter[0].range.clone()], "seed");
        assert!(parameter[0].range.start < source.find('{').expect("function body"));

        let inner_use = source.find("value += 1").expect("inner local use") + 2;
        let inner = service
            .definition(&path_text, inner_use)
            .expect("inner local definition");
        assert_eq!(inner.len(), 1);
        assert_eq!(
            inner[0].range.start,
            source.rfind("let value").expect("inner declaration") + "let ".len()
        );

        let outer_use = source.rfind("return value").expect("outer local use") + "return ".len();
        let outer = service
            .definition(&path_text, outer_use)
            .expect("outer local definition");
        assert_eq!(outer.len(), 1);
        assert_eq!(
            outer[0].range.start,
            source.find("let value").expect("outer declaration") + "let ".len()
        );
    }

    #[test]
    fn local_initializer_and_foreach_navigation_respect_binding_lifetimes() {
        let root = std::env::temp_dir().join("stasis-language-service-loop-local-navigation");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = "global value: i32;\nglobal enemy: i32;\nglobal index: i32;\nglobal enemies: i32[2];\nfunction main(): i32 {\n    let value = value + 1;\n    foreach (let enemy, index in enemies) {\n        value += enemy + index;\n    }\n    return value + enemy + index;\n}\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source);

        let initializer_use = source.find("= value").expect("initializer use") + 2;
        let initializer_definition = service
            .definition(&path_text, initializer_use)
            .expect("initializer definition");
        assert_eq!(initializer_definition.len(), 1);
        assert_eq!(
            initializer_definition[0].range.start,
            source.find("global value").expect("global value") + "global ".len()
        );

        for name in ["enemy", "index"] {
            let body_use = source
                .find(&format!("{name} +"))
                .unwrap_or_else(|| source.find("index;").expect("index body use"));
            let body_definition = service
                .definition(&path_text, body_use)
                .expect("foreach definition");
            assert_eq!(body_definition.len(), 1);
            assert_eq!(
                body_definition[0].range.start,
                source.find(&format!("let enemy, {name}")).map_or_else(
                    || source.find("let enemy").expect("enemy declaration") + "let ".len(),
                    |start| start + "let enemy, ".len(),
                )
            );

            let after_use = source.rfind(name).expect("after-loop use");
            let after_definition = service
                .definition(&path_text, after_use)
                .expect("after-loop definition");
            assert_eq!(after_definition.len(), 1);
            assert_eq!(
                after_definition[0].range.start,
                source
                    .find(&format!("global {name}"))
                    .expect("global declaration")
                    + "global ".len()
            );
        }
    }

    #[test]
    fn indexed_reference_symbol_uses_semantic_field_path() {
        let source = "state.enemies[0].speed = 4;";
        let offset = source.find("speed").expect("speed") + 2;
        assert_eq!(
            reference_symbol_at(source, offset).as_deref(),
            Some("state.enemies.speed")
        );
    }

    #[test]
    fn global_receiver_and_owned_field_navigate_to_distinct_definitions() {
        let root = std::env::temp_dir().join("stasis-language-service-global-field-navigation");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = "struct State { x: i32; }\nglobal state: State;\nfunction main(): i32 { state.x = 7; return state.x; }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source);
        let use_start = source.find("state.x =").expect("global field use");

        let global = service
            .definition(&path_text, use_start + 2)
            .expect("global definition");
        assert_eq!(global.len(), 1);
        assert_eq!(&source[global[0].range.clone()], "state");
        assert_eq!(source[..global[0].range.start].matches('\n').count(), 1);

        let field = service
            .definition(&path_text, use_start + "state.".len())
            .expect("field definition");
        assert_eq!(field.len(), 1);
        assert_eq!(&source[field[0].range.clone()], "x");
        assert_eq!(source[..field[0].range.start].matches('\n').count(), 0);

        let warm_revision = service
            .language_index
            .as_ref()
            .expect("warm definition index")
            .revision;
        let shifted = format!("\n{source}");
        service.set_disk_document(path_text.clone(), shifted.clone());
        let shifted_use = shifted.find("state.x =").expect("shifted field use");
        let shifted_field = service
            .definition(&path_text, shifted_use + "state.".len())
            .expect("definition from warm cache after unrelated edit");
        assert_eq!(&shifted[shifted_field[0].range.clone()], "x");
        assert_eq!(
            service
                .language_index
                .as_ref()
                .expect("preserved warm index")
                .revision,
            warm_revision,
            "an unrelated edit remaps the warm declaration without rebuilding the workspace",
        );

        let renamed = shifted.replace(" x:", " y:").replace("state.x", "state.y");
        service.set_disk_document(path_text.clone(), renamed.clone());
        let renamed_use = renamed.find("state.y =").expect("renamed field use");
        let renamed_field = service
            .definition(&path_text, renamed_use + "state.".len())
            .expect("definition after declaration edit");
        assert_eq!(&renamed[renamed_field[0].range.clone()], "y");
        assert_eq!(
            service
                .language_index
                .as_ref()
                .expect("refreshed definition index")
                .revision,
            service.snapshot().revision(),
            "changing a declaration rebuilds the warm cache for the new revision",
        );
    }

    #[test]
    fn constant_group_members_support_module_qualified_hover_and_definition() {
        let root = std::env::temp_dir().join("stasis-language-service-constant-groups");
        let api_path = root.join("src/api.stasis");
        let main_path = root.join("src/main.stasis");
        let api_path_text = api_path.to_string_lossy().replace('\\', "/");
        let main_path_text = main_path.to_string_lossy().replace('\\', "/");
        let api_source = "const LIMITS { SMALL: i32 = 2; LARGE: i32 = 8; }\n";
        let main_source = "import \"api.stasis\";\nfunction main(): i32 { return api.LIMITS.SMALL + LIMITS.SMALL; }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(api_path_text.clone(), api_source);
        service.set_disk_document(main_path_text.clone(), main_source);

        let member_use = main_source.find("api.LIMITS.SMALL").expect("qualified use");
        let hover = service
            .hover(&main_path_text, member_use + "api.LIMITS.".len() + 1)
            .expect("constant-group hover")
            .expect("member hover info");
        assert_eq!(hover.symbol, "api.LIMITS.SMALL");
        assert_eq!(hover.kind, "constant_group_member");
        assert_eq!(hover.type_name.as_deref(), Some("i32"));

        let definitions = service
            .definition(&main_path_text, member_use + "api.LIMITS.".len() + 1)
            .expect("constant-group definition");
        assert_eq!(definitions.len(), 1);
        assert_eq!(definitions[0].path, api_path_text);
        assert_eq!(&api_source[definitions[0].range.clone()], "SMALL");

        let unqualified_use = main_source.rfind("LIMITS.SMALL").expect("unqualified use");
        let unqualified_hover = service
            .hover(&main_path_text, unqualified_use + "LIMITS.".len() + 1)
            .expect("unqualified constant-group hover")
            .expect("unqualified member hover info");
        assert_eq!(unqualified_hover.kind, "constant_group_member");
        let unqualified_definition = service
            .definition(&main_path_text, unqualified_use + "LIMITS.".len() + 1)
            .expect("unqualified constant-group definition");
        assert_eq!(unqualified_definition.len(), 1);
        assert_eq!(unqualified_definition[0].path, api_path_text);
        assert_eq!(
            &api_source[unqualified_definition[0].range.clone()],
            "SMALL"
        );

        let cursor =
            main_source.find("api.LIMITS.").expect("namespace prefix") + "api.LIMITS.".len();
        let completions = service
            .completion(&main_path_text, cursor, 32)
            .expect("constant-group member completion");
        assert!(completions.items.iter().any(|item| {
            item.text == "api.LIMITS.SMALL" && item.type_name.as_deref() == Some("i32")
        }));
        assert!(!service
            .language_index()
            .expect("workshop item index")
            .workshop_items
            .iter()
            .any(|item| item.text == "SMALL"));

        let shadow_path = root.join("src/shadow.stasis");
        let shadow_path_text = shadow_path.to_string_lossy().replace('\\', "/");
        let shadow_source =
            "import \"api.stasis\";\nfunction shadow(LIMITS: i32): i32 { return LIMITS.SMALL; }\n";
        service.set_disk_document(shadow_path_text.clone(), shadow_source);
        let shadow_use = shadow_source.find("LIMITS.SMALL").expect("shadowed use");
        let shadow_cursor = shadow_use + "LIMITS.".len();
        let shadow_completions = service
            .completion(&shadow_path_text, shadow_cursor, 32)
            .expect("shadowed group completion");
        assert!(!shadow_completions
            .items
            .iter()
            .any(|item| item.text == "LIMITS.SMALL"));
        assert!(service
            .hover(&shadow_path_text, shadow_use + "LIMITS.".len() + 1,)
            .expect("shadowed group hover")
            .is_none());
        assert!(service
            .definition(&shadow_path_text, shadow_use + "LIMITS.".len() + 1,)
            .expect("shadowed group definition")
            .is_empty());
    }

    #[test]
    fn warm_field_definition_rebuilds_when_the_global_owner_type_changes() {
        let root = std::env::temp_dir().join("stasis-language-service-global-type-edge");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = "struct Alpha { value: i32; }\nstruct Bravo { value: i32; }\nglobal state: Alpha;\nfunction main(): i32 { return state.value; }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source);
        let use_offset = source.rfind("state.value").expect("field use") + "state.".len();
        let alpha = service
            .definition(&path_text, use_offset)
            .expect("alpha field definition");
        assert_eq!(source[..alpha[0].range.start].matches('\n').count(), 0);

        let changed = source.replace("state: Alpha", "state: Bravo");
        service.set_disk_document(path_text.clone(), changed.clone());
        let changed_use = changed.rfind("state.value").expect("changed field use") + "state.".len();
        let bravo = service
            .definition(&path_text, changed_use)
            .expect("bravo field definition");
        assert_eq!(changed[..bravo[0].range.start].matches('\n').count(), 1);
        assert_eq!(
            service
                .language_index
                .as_ref()
                .expect("rebuilt field index")
                .revision,
            service.snapshot().revision(),
        );
    }

    #[test]
    fn warm_navigation_disambiguates_same_named_imported_modules() {
        let root = std::env::temp_dir().join("stasis-language-service-module-navigation");
        let main_path = root.join("src/main.stasis");
        let one_path = root.join("src/one.stasis");
        let two_path = root.join("src/two.stasis");
        let main_path_text = main_path.to_string_lossy().replace('\\', "/");
        let one_path_text = one_path.to_string_lossy().replace('\\', "/");
        let two_path_text = two_path.to_string_lossy().replace('\\', "/");
        let main_source = concat!(
            "import \"one.stasis\"; import \"two.stasis\";\n",
            "global first: one.Box<4>;\n",
            "global second: two.Box<7>;\n",
            "function main(): i32 { return first.value + second.value + first.score() + second.score(); }\n",
        );
        let module_source =
            "struct Box<N: i32> { value: i32; }\nfunction score(value: Box<N>): i32 { return N + value.value; }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(main_path_text.clone(), main_source);
        service.set_disk_document(one_path_text.clone(), module_source);
        service.set_disk_document(two_path_text.clone(), module_source);

        for (needle, expected_path, receiver_prefix) in [
            ("first.value", one_path_text.as_str(), "first."),
            ("second.value", two_path_text.as_str(), "second."),
            ("first.score", one_path_text.as_str(), "first."),
            ("second.score", two_path_text.as_str(), "second."),
        ] {
            let offset = main_source.find(needle).expect("module member") + receiver_prefix.len();
            let locations = service
                .definition(&main_path_text, offset)
                .expect("module-aware warm definition");
            assert_eq!(locations.len(), 1, "{needle} definition count");
            assert_eq!(locations[0].path, expected_path, "{needle} module identity");
        }
    }

    #[test]
    fn warm_definition_returns_every_overload() {
        let root = std::env::temp_dir().join("stasis-language-service-overload-definition");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = "function select(value: i32): i32 { return value; }\nfunction select(value: f32): f32 { return value; }\nfunction main(): i32 { return select(1); }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("language service");
        service.set_disk_document(path_text.clone(), source);
        let use_offset = source.rfind("select(1)").expect("overload use") + 2;

        let definitions = service
            .definition(&path_text, use_offset)
            .expect("overload definitions");
        assert_eq!(definitions.len(), 2);
        assert!(definitions
            .iter()
            .all(|location| &source[location.range.clone()] == "select"));
    }

    #[test]
    fn rename_is_revisioned_and_compiler_validated() {
        let (mut service, path, source) = intelligence_service();
        let call = source.find("spawn_enemy(1").expect("call") + 2;
        let prepared = service.prepare_rename(&path, call).expect("prepare rename");
        assert_eq!(prepared.placeholder, "spawn_enemy");
        assert_eq!(&source[prepared.range], "spawn_enemy");

        let revision = service.snapshot().revision();
        let plan = service
            .rename(&path, call, "create_enemy")
            .expect("validated rename");
        assert_eq!(plan.revision, revision);
        assert_eq!(plan.kind, "function");
        assert_eq!(plan.edits.len(), 2);
        assert!(plan.edits.iter().all(|edit| {
            edit.path == path
                && &source[edit.range.clone()] == "spawn_enemy"
                && edit.new_text == "create_enemy"
        }));

        let collision = service
            .rename(&path, call, "main")
            .expect_err("rename collision");
        assert!(collision.contains("collide"), "{collision}");
    }

    #[test]
    fn warm_intelligence_queries_meet_local_latency_contract() {
        let (mut service, path, source) = intelligence_service();
        let completion_offset = source.find("spawn_enemy(1").expect("completion") + 7;
        let hover_offset = source.rfind("foe.hp").expect("hover") + 5;
        let signature_offset =
            source.find("spawn_enemy(1, foe").expect("signature") + "spawn_enemy(1, ".len();
        service
            .completion(&path, completion_offset, 64)
            .expect("warm completion");
        service.hover(&path, hover_offset).expect("warm hover");
        service
            .signature_help(&path, signature_offset)
            .expect("warm signature");
        service
            .semantic_tokens(&path)
            .expect("warm semantic tokens");
        service.inlay_hints(&path).expect("warm inlay hints");
        service
            .definition(&path, hover_offset)
            .expect("warm definition");

        let mut completion_micros = Vec::new();
        let mut hover_micros = Vec::new();
        let mut signature_micros = Vec::new();
        let mut semantic_token_micros = Vec::new();
        let mut inlay_hint_micros = Vec::new();
        let mut definition_micros = Vec::new();
        for _ in 0..50 {
            let started = Instant::now();
            service
                .completion(&path, completion_offset, 64)
                .expect("completion");
            completion_micros.push(started.elapsed().as_micros());

            let started = Instant::now();
            service.hover(&path, hover_offset).expect("hover");
            hover_micros.push(started.elapsed().as_micros());

            let started = Instant::now();
            service
                .signature_help(&path, signature_offset)
                .expect("signature");
            signature_micros.push(started.elapsed().as_micros());

            let started = Instant::now();
            service.semantic_tokens(&path).expect("semantic tokens");
            semantic_token_micros.push(started.elapsed().as_micros());

            let started = Instant::now();
            service.inlay_hints(&path).expect("inlay hints");
            inlay_hint_micros.push(started.elapsed().as_micros());

            let started = Instant::now();
            service.definition(&path, hover_offset).expect("definition");
            definition_micros.push(started.elapsed().as_micros());
        }
        completion_micros.sort_unstable();
        hover_micros.sort_unstable();
        signature_micros.sort_unstable();
        semantic_token_micros.sort_unstable();
        inlay_hint_micros.sort_unstable();
        definition_micros.sort_unstable();
        let p95 = |samples: &[u128]| samples[(samples.len() * 95 / 100).min(samples.len() - 1)];
        let completion_p95 = p95(&completion_micros);
        let hover_p95 = p95(&hover_micros);
        let signature_p95 = p95(&signature_micros);
        let semantic_token_p95 = p95(&semantic_token_micros);
        let inlay_hint_p95 = p95(&inlay_hint_micros);
        let definition_p95 = p95(&definition_micros);
        eprintln!(
            "warm p95: completion={completion_p95}us hover={hover_p95}us signature={signature_p95}us semantic_tokens={semantic_token_p95}us inlay_hints={inlay_hint_p95}us definition={definition_p95}us"
        );
        assert!(completion_p95 < 20_000, "completion p95 {completion_p95}us");
        assert!(hover_p95 < 30_000, "hover p95 {hover_p95}us");
        assert!(signature_p95 < 30_000, "signature p95 {signature_p95}us");
        assert!(
            semantic_token_p95 < 30_000,
            "semantic tokens p95 {semantic_token_p95}us"
        );
        assert!(
            inlay_hint_p95 < 30_000,
            "inlay hints p95 {inlay_hint_p95}us"
        );
        assert!(
            definition_p95 < 100_000,
            "definition p95 {definition_p95}us"
        );
    }

    #[test]
    fn hierarchy_recovers_from_incomplete_function_without_stale_call_ranges() {
        let root = std::env::temp_dir().join("stasis-language-service-hierarchy");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let valid = "function a(): i32 { return 1; }\nfunction b(): i32 { return a(); }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("service");
        service.set_disk_document(path_text.clone(), valid);
        let b_offset = valid.find("b():").expect("b") + 1;
        let b = service
            .prepare_call_hierarchy(&path_text, b_offset)
            .expect("prepare b")
            .pop()
            .expect("b item");
        let outgoing = service.outgoing_calls(&b.symbol_id).expect("outgoing");
        assert_eq!(outgoing.len(), 1);
        assert_eq!(outgoing[0].item.name, "a");
        assert_eq!(&valid[outgoing[0].from_ranges[0].range.clone()], "a");

        let broken = "function a(): i32 { return 1; }\nfunction b(): i32 { a(state.";
        service.open_document(path_text.clone(), 1, broken);
        let a_call = broken.rfind("a(state").expect("incomplete call") + 1;
        let prepared = service
            .prepare_call_hierarchy(&path_text, a_call)
            .expect("last-good prepare");
        assert_eq!(prepared.len(), 1);
        assert_eq!(prepared[0].name, "a");
        assert!(service
            .incoming_calls(&prepared[0].symbol_id)
            .expect("incoming")
            .is_empty());
        let broken_b_offset = broken.find("b():").expect("broken b") + 1;
        let broken_b = service
            .prepare_call_hierarchy(&path_text, broken_b_offset)
            .expect("last-good b prepare")
            .pop()
            .expect("b item");
        assert_eq!(broken_b.name, "b");
        assert!(service
            .outgoing_calls(&broken_b.symbol_id)
            .expect("broken outgoing")
            .is_empty());
    }

    #[test]
    fn type_hierarchy_exposes_struct_composition() {
        let root = std::env::temp_dir().join("stasis-language-service-type-hierarchy");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = "struct Position { x: i32; }\nstruct Enemy { position: Position; }\nfunction main(): i32 { return 0; }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("service");
        service.set_disk_document(path_text.clone(), source);
        let offset = source.find("Enemy").expect("Enemy") + 1;
        let enemy = service
            .prepare_type_hierarchy(&path_text, offset)
            .expect("prepare Enemy")
            .pop()
            .expect("Enemy item");
        let components = service.type_subtypes(&enemy.symbol_id).expect("components");
        assert_eq!(components.len(), 1);
        assert_eq!(components[0].name, "Position");
        let containers = service
            .type_supertypes(&components[0].symbol_id)
            .expect("containers");
        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0].name, "Enemy");
    }

    #[test]
    fn folding_and_selection_use_current_incomplete_overlay() {
        let root = std::env::temp_dir().join("stasis-language-service-selection");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = "function a(): i32 { if (true) { return 1; } }\nfunction b(): i32 { a(state.";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("service");
        service.set_disk_document(path_text.clone(), source);
        let folds = service.folding_ranges(&path_text).expect("folds");
        assert_eq!(folds.len(), 2);
        let offset = source.find("return 1").expect("return") + 2;
        let selections = service
            .selection_ranges(&path_text, &[offset])
            .expect("selections");
        assert_eq!(&source[selections[0][0].clone()], "return");
        assert_eq!(
            selections[0].last().expect("file range"),
            &(0..source.len())
        );
    }

    #[test]
    fn linked_edits_use_current_compiler_scopes() {
        let root = std::env::temp_dir().join("stasis-language-service-linked-edit");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = "function add(value: i32): i32 { let copy: i32 = value; copy += value; return copy; }\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("service");
        service.set_disk_document(path_text.clone(), source);
        let offset = source.find("copy: i32").expect("copy") + 1;
        let ranges = service
            .linked_edit_ranges(&path_text, offset)
            .expect("linked edits")
            .expect("ranges");
        assert_eq!(ranges.len(), 3);

        service.open_document(
            path_text.clone(),
            1,
            format!("{source}function broken() {{"),
        );
        assert!(service
            .linked_edit_ranges(&path_text, offset)
            .expect("broken linked edit")
            .is_none());
    }

    #[test]
    fn document_range_and_on_type_formatting_share_canonical_formatter() {
        let root = std::env::temp_dir().join("stasis-language-service-formatting");
        let path = root.join("src/main.stasis");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let source = "function main(): i32 {\r\nreturn 0;\r\n}\r\n";
        let mut service = LanguageService::new(root.to_string_lossy()).expect("service");
        service.set_disk_document(path_text.clone(), source);
        let document = service
            .format_document(&path_text)
            .expect("document format");
        assert_eq!(document.len(), 1);
        let edit = &document[0];
        let mut applied = source.to_string();
        applied.replace_range(edit.range.clone(), &edit.new_text);
        assert_eq!(applied, format_source(source).expect("canonical format"));
        assert_eq!(
            service
                .format_range(&path_text, 0..source.len())
                .expect("range format"),
            document
        );
        let close = source.rfind('}').expect("close") + 1;
        assert_eq!(
            service
                .format_on_type(&path_text, close, "}")
                .expect("on-type format"),
            document
        );
        assert!(service
            .format_on_type(&path_text, close, ",")
            .expect("unregistered type")
            .is_empty());
    }
}
