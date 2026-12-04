//! Block layout of struct state (docs/state_blocks.md).
//!
//! An instance of `N` elements of a struct type is one block. Each direct member
//! has a row size (bytes per element) and an alignment; members are ordered by
//! alignment, largest first, then by name, so no member needs padding. A struct's
//! size rounds up to its alignment. Member `k`
//! starts at `N * start_k`, and element `i`'s value is `i * row_k` further on.
//! A single struct is N = 1: a packed record.

use std::collections::BTreeMap;

use crate::backend::compile_analysis::{
    parse_array_type_parts, resolve_fixed_array_extent, resolve_primitive_scalar_type_id,
    ConstantValueMap,
};
use crate::frontend::parser::ParsedField;
use crate::frontend::types::{
    TypeCategory, TypeId, TypeTable, TYPE_ID_BOOL, TYPE_ID_F32, TYPE_ID_F64, TYPE_ID_I32,
    TYPE_ID_U16, TYPE_ID_U32, TYPE_ID_U8,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MemberKind {
    Scalar(TypeId),
    /// `T[len]` of scalars.
    Array {
        element: TypeId,
        len: u64,
    },
    /// A nested struct: a sub-block with the same element count.
    Struct(TypeId),
    /// `S[len]` of structs: each element holds a sub-block of `len` structs.
    StructArray {
        element: TypeId,
        len: u64,
    },
    /// `ascii[len]` / `utf8[len]` text bytes. Its length cells live outside the
    /// block, so a struct view reaches only its bytes.
    Text {
        element: TypeId,
        len: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlockMember {
    pub(crate) name: String,
    /// Bytes before this member, per element: it starts at `N * start`.
    pub(crate) start: u64,
    /// Bytes this member takes per element.
    pub(crate) row: u64,
    pub(crate) align: u64,
    pub(crate) kind: MemberKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StructBlockLayout {
    /// Bytes per element.
    pub(crate) size: u64,
    pub(crate) align: u64,
    pub(crate) members: Vec<BlockMember>,
}

impl StructBlockLayout {
    pub(crate) fn member(&self, name: &str) -> Option<&BlockMember> {
        self.members.iter().find(|member| member.name == name)
    }
}

/// Layout per struct type, or the reason the type cannot live in a block.
pub(crate) type StructBlockLayouts = BTreeMap<TypeId, Result<StructBlockLayout, String>>;

/// Where a leaf field (`hp`, `pos.x`, `slots`) sits in a block of `N` elements:
/// at `N * scale + i * row`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LeafPlace {
    pub(crate) scale: u64,
    pub(crate) row: u64,
    pub(crate) kind_element: TypeId,
    /// `Some(len)` for a scalar array leaf, `None` for a scalar.
    pub(crate) array_len: Option<u64>,
}

/// Resolves a dotted leaf path through nested struct members.
pub(crate) fn leaf_place(
    layouts: &StructBlockLayouts,
    struct_type: TypeId,
    path: &str,
) -> Result<LeafPlace, String> {
    let mut layout = layouts
        .get(&struct_type)
        .ok_or_else(|| format!("type {struct_type} has no block layout"))?
        .as_ref()
        .map_err(Clone::clone)?;
    let mut scale = 0u64;
    let mut segments = path.split('.').peekable();
    while let Some(segment) = segments.next() {
        let member = layout
            .member(segment)
            .ok_or_else(|| format!("struct has no member '{segment}' (in '{path}')"))?;
        scale = scale
            .checked_add(member.start)
            .ok_or_else(|| "struct block is too large".to_string())?;
        let last = segments.peek().is_none();
        match (&member.kind, last) {
            (MemberKind::Scalar(element), true) => {
                return Ok(LeafPlace {
                    scale,
                    row: member.row,
                    kind_element: *element,
                    array_len: None,
                })
            }
            (MemberKind::Array { element, len } | MemberKind::Text { element, len }, true) => {
                return Ok(LeafPlace {
                    scale,
                    row: member.row,
                    kind_element: *element,
                    array_len: Some(*len),
                })
            }
            (MemberKind::Struct(inner), false) => {
                layout = layouts
                    .get(inner)
                    .ok_or_else(|| format!("type {inner} has no block layout"))?
                    .as_ref()
                    .map_err(Clone::clone)?;
            }
            _ => return Err(format!("'{path}' does not name a scalar or array field")),
        }
    }
    Err(format!("empty field path '{path}'"))
}

/// Where a struct instance sits: in which root block, at what offset, and with
/// how many elements.
#[derive(Debug, Clone)]
pub(crate) struct InstancePlace<'a, Root> {
    pub(crate) root: &'a Root,
    pub(crate) offset: u64,
    pub(crate) count: u64,
}

/// Finds `path` in the blocks of `roots`. A member `k` of a block of `N`
/// elements starts at `N * start_k`; an array of `m` structs inside a single
/// struct is a sub-block of `m` elements.
pub(crate) fn instance_place<'a, Root>(
    path: &str,
    roots: &'a BTreeMap<String, Root>,
    analysis: &crate::backend::compile_analysis::CompileAnalysisCache,
    types: &TypeTable,
) -> Option<InstancePlace<'a, Root>> {
    // Roots do not nest, so at most one prefix of the path is a root.
    let (end, root) = path
        .match_indices('.')
        .map(|(end, _)| end)
        .chain([path.len()])
        .find_map(|end| roots.get(&path[..end]).map(|root| (end, root)))?;
    let root_type = *analysis.global_path_types.get(&path[..end])?;
    let (mut count, mut element) = match analysis.collection_infos.get(&path[..end]) {
        Some(info) => (
            u64::try_from(info.len).ok()?,
            types.indexed_element_type_id(root_type)?,
        ),
        None => (1, root_type),
    };
    let mut offset = 0u64;
    for segment in path[end..].split('.').filter(|segment| !segment.is_empty()) {
        let layout = analysis.struct_block_layouts.get(&element)?.as_ref().ok()?;
        let member = layout.member(segment)?;
        offset += count * member.start;
        match member.kind {
            MemberKind::Struct(inner) => element = inner,
            MemberKind::StructArray {
                element: inner,
                len,
            } if count == 1 => {
                element = inner;
                count = len;
            }
            _ => return None,
        }
    }
    Some(InstancePlace {
        root,
        offset,
        count,
    })
}

/// Why the struct instance at `path` has no block: an array of structs inside
/// each element of a struct array. Its fields would be spread across the
/// elements, and the per-field storage entries describe one unbroken lane.
/// Names the field and how to restructure it.
pub(crate) fn nested_struct_array_obstacle(
    path: &str,
    analysis: &crate::backend::compile_analysis::CompileAnalysisCache,
    types: &TypeTable,
) -> Option<String> {
    // Roots do not nest, so the shortest struct prefix of the path is its root.
    let (root, root_type) = path
        .match_indices('.')
        .map(|(end, _)| end)
        .chain([path.len()])
        .find_map(|end| {
            let root = &path[..end];
            let type_id = *analysis.global_path_types.get(root)?;
            (analysis.collection_infos.contains_key(root)
                || analysis.struct_block_layouts.contains_key(&type_id))
            .then_some((root, type_id))
        })?;
    match analysis.collection_infos.get(root) {
        Some(info) => find_nested_struct_array(
            &analysis.struct_block_layouts,
            types,
            types.indexed_element_type_id(root_type)?,
            root,
            Some((root, u64::try_from(info.len).ok()?)),
        ),
        None => {
            find_nested_struct_array(&analysis.struct_block_layouts, types, root_type, root, None)
        }
    }
}

/// `array` is the enclosing struct array and its length, once inside one.
fn find_nested_struct_array(
    layouts: &StructBlockLayouts,
    types: &TypeTable,
    struct_type: TypeId,
    path: &str,
    array: Option<(&str, u64)>,
) -> Option<String> {
    let layout = layouts.get(&struct_type)?.as_ref().ok()?;
    let name = |type_id| {
        types
            .type_info(type_id)
            .map_or("?", |info| info.name.as_str())
    };
    layout.members.iter().find_map(|member| {
        let member_path = format!("{path}.{}", member.name);
        match member.kind {
            MemberKind::Struct(inner) => {
                find_nested_struct_array(layouts, types, inner, &member_path, array)
            }
            MemberKind::StructArray { element, len } => match array {
                None => find_nested_struct_array(
                    layouts,
                    types,
                    element,
                    &member_path,
                    Some((&member_path, len)),
                ),
                Some((array, count)) => {
                    let (field, owner, element) =
                        (&member.name, name(struct_type), name(element));
                    let total = count.saturating_mul(len);
                    Some(format!(
                        "struct '{owner}' field '{field}' is an array of '{element}' inside each element of global array '{array}', which state blocks cannot store; move '{field}' out of '{owner}' into its own global array '{element}[{total}]' and index it with i * {len} + j, where i indexes '{array}' and j indexes '{field}'"
                    ))
                }
            },
            _ => None,
        }
    })
}

/// Struct block layouts, for addressing struct views by offset.
#[derive(Debug, Clone, Default)]
pub(crate) struct StructBlocks {
    layouts: StructBlockLayouts,
    /// Each struct type with an instance outside any block, and why it cannot be viewed.
    unplaced: BTreeMap<TypeId, String>,
    /// Struct instances kept out of blocks by a nested struct array, by path.
    obstacles: BTreeMap<String, String>,
}

impl StructBlocks {
    pub(crate) fn new<Root>(
        analysis: &crate::backend::compile_analysis::CompileAnalysisCache,
        types: &TypeTable,
        roots: &BTreeMap<String, Root>,
    ) -> Self {
        let mut unplaced = BTreeMap::new();
        let mut obstacles = BTreeMap::new();
        for (path, type_id) in &analysis.global_path_types {
            let struct_type = if analysis.named_struct_field_types.contains_key(type_id) {
                *type_id
            } else if let Some(element) = types
                .indexed_element_type_id(*type_id)
                .filter(|element| analysis.named_struct_field_types.contains_key(element))
            {
                element
            } else {
                continue;
            };
            if instance_place(path, roots, analysis, types).is_none() {
                let obstacle = nested_struct_array_obstacle(path, analysis, types);
                if let Some(obstacle) = &obstacle {
                    obstacles.insert(path.clone(), obstacle.clone());
                }
                unplaced.entry(struct_type).or_insert_with(|| {
                    let name = types
                        .type_info(struct_type)
                        .map_or("?", |info| info.name.as_str());
                    let reason = match analysis.struct_block_layouts.get(&struct_type) {
                        Some(Err(reason)) => reason.clone(),
                        _ => obstacle
                            .unwrap_or_else(|| format!("'{path}' is not in a state block")),
                    };
                    format!("fields of struct '{name}' cannot be reached through a parameter or local: {reason}")
                });
            }
        }
        Self {
            layouts: analysis.struct_block_layouts.clone(),
            unplaced,
            obstacles,
        }
    }

    /// Why the instance at `path` cannot be used as a struct view.
    pub(crate) fn unplaced_instance(&self, path: &str) -> String {
        let reason = self
            .obstacles
            .get(path)
            .map_or("it is not in a state block", String::as_str);
        format!("'{path}' cannot be used as a struct view: {reason}")
    }

    fn require_placed(&self, struct_type: TypeId) -> Result<(), String> {
        match self.unplaced.get(&struct_type) {
            Some(reason) => Err(reason.clone()),
            None => Ok(()),
        }
    }

    /// Where `suffix` (a field path) sits in a view of `struct_type`.
    pub(crate) fn place(&self, struct_type: TypeId, suffix: &str) -> Result<LeafPlace, String> {
        self.require_placed(struct_type)?;
        leaf_place(&self.layouts, struct_type, suffix)
    }

    /// The struct nested at the dotted member path `path` of `struct_type`: the
    /// bytes per element before its sub-block, and its type.
    pub(crate) fn nested_struct(
        &self,
        struct_type: TypeId,
        path: &str,
    ) -> Result<(u64, TypeId), String> {
        self.require_placed(struct_type)?;
        let mut current = struct_type;
        let mut start = 0u64;
        for segment in path.split('.') {
            let layout = self
                .layouts
                .get(&current)
                .ok_or_else(|| format!("type {current} has no block layout"))?
                .as_ref()
                .map_err(Clone::clone)?;
            let member = layout
                .member(segment)
                .ok_or_else(|| format!("struct has no member '{segment}' (in '{path}')"))?;
            let MemberKind::Struct(inner) = member.kind else {
                return Err(format!("'{path}' does not name a nested struct"));
            };
            start += member.start;
            current = inner;
        }
        Ok((start, current))
    }

    /// Every scalar of `struct_type`, nested structs included, by field path:
    /// what a whole-struct copy between two views moves.
    pub(crate) fn scalar_leaves(
        &self,
        struct_type: TypeId,
    ) -> Result<Vec<(String, LeafPlace)>, String> {
        self.require_placed(struct_type)?;
        let mut leaves = Vec::new();
        self.collect_scalar_leaves(struct_type, "", 0, &mut leaves)?;
        Ok(leaves)
    }

    fn collect_scalar_leaves(
        &self,
        struct_type: TypeId,
        prefix: &str,
        start: u64,
        leaves: &mut Vec<(String, LeafPlace)>,
    ) -> Result<(), String> {
        let layout = self
            .layouts
            .get(&struct_type)
            .ok_or_else(|| format!("type {struct_type} has no block layout"))?
            .as_ref()
            .map_err(Clone::clone)?;
        for member in &layout.members {
            let path = format!("{prefix}{}", member.name);
            let scale = start + member.start;
            match member.kind {
                MemberKind::Scalar(kind_element) => leaves.push((
                    path,
                    LeafPlace {
                        scale,
                        row: member.row,
                        kind_element,
                        array_len: None,
                    },
                )),
                MemberKind::Struct(inner) => {
                    self.collect_scalar_leaves(inner, &format!("{path}."), scale, leaves)?;
                }
                _ => {
                    return Err(format!(
                        "struct copy assignment supports scalar and nested struct fields only; field '{path}' is an array"
                    ))
                }
            }
        }
        Ok(())
    }

    /// An array of `len` structs that is member `field` of `struct_type`:
    /// the member's start, `len`, the element type and its size.
    pub(crate) fn struct_array_member(
        &self,
        struct_type: TypeId,
        field: &str,
    ) -> Result<Option<(u64, u64, TypeId, u64)>, String> {
        let Some(Ok(mut layout)) = self.layouts.get(&struct_type).map(|layout| layout.as_ref())
        else {
            return Ok(None);
        };
        let mut start = 0u64;
        let mut segments = field.split('.').peekable();
        while let Some(segment) = segments.next() {
            let Some(member) = layout.member(segment) else {
                return Ok(None);
            };
            start += member.start;
            match (&member.kind, segments.peek().is_none()) {
                (MemberKind::StructArray { element, len }, true) => {
                    self.require_placed(struct_type)?;
                    let size = match self.layouts.get(element) {
                        Some(Ok(inner)) => inner.size,
                        _ => return Ok(None),
                    };
                    return Ok(Some((start, *len, *element, size)));
                }
                (MemberKind::Struct(inner), false) => match self.layouts.get(inner) {
                    Some(Ok(inner)) => layout = inner,
                    _ => return Ok(None),
                },
                _ => return Ok(None),
            }
        }
        Ok(None)
    }
}

/// A primitive scalar or enum type named `type_name`: a block stores either as one value.
fn resolve_block_scalar(type_name: &str, type_table: &TypeTable) -> Option<TypeId> {
    resolve_primitive_scalar_type_id(type_name, type_table).or_else(|| {
        type_table
            .resolve(type_name.trim())
            .filter(|type_id| type_table.is_enum(*type_id))
    })
}

fn scalar_width(type_id: TypeId, type_table: &TypeTable) -> Option<u64> {
    match type_id {
        TYPE_ID_U8 => Some(1),
        TYPE_ID_U16 => Some(2),
        TYPE_ID_I32 | TYPE_ID_U32 | TYPE_ID_F32 | TYPE_ID_BOOL => Some(4),
        TYPE_ID_F64 => Some(8),
        _ => {
            // Enums and other named scalars are stored as i32.
            let info = type_table.type_info(type_id)?;
            (info.category == TypeCategory::Named).then_some(4)
        }
    }
}

/// Plans every struct type in `struct_fields_by_name`.
pub(crate) fn plan_struct_blocks(
    struct_fields_by_name: &BTreeMap<String, Vec<ParsedField>>,
    type_table: &mut TypeTable,
    constant_values: &ConstantValueMap,
) -> Result<StructBlockLayouts, String> {
    let mut out = StructBlockLayouts::new();
    for name in struct_fields_by_name.keys() {
        plan_struct(
            name,
            struct_fields_by_name,
            type_table,
            constant_values,
            &mut out,
            &mut Vec::new(),
        )?;
    }
    Ok(out)
}

fn plan_struct(
    name: &str,
    struct_fields_by_name: &BTreeMap<String, Vec<ParsedField>>,
    type_table: &mut TypeTable,
    constant_values: &ConstantValueMap,
    out: &mut StructBlockLayouts,
    visiting: &mut Vec<String>,
) -> Result<TypeId, String> {
    let type_id = type_table.resolve_or_intern(name)?;
    if out.contains_key(&type_id) {
        return Ok(type_id);
    }
    if visiting.iter().any(|seen| seen == name) {
        return Err(format!("recursive struct '{name}' has no finite layout"));
    }
    visiting.push(name.to_string());
    let fields = struct_fields_by_name
        .get(name)
        .ok_or_else(|| format!("unknown struct '{name}'"))?;
    let mut members = Vec::with_capacity(fields.len());
    let mut problem = None;
    for field in fields {
        let type_name = field.type_name.trim();
        let member = if let Some(element) = resolve_block_scalar(type_name, type_table)
            .filter(|element| scalar_width(*element, type_table).is_some())
        {
            let width = scalar_width(element, type_table).unwrap_or(4);
            Some((width, width, MemberKind::Scalar(element)))
        } else if let Some((element_name, extent_text)) = parse_array_type_parts(type_name) {
            let element_name = element_name.trim();
            let len = resolve_fixed_array_extent(extent_text, constant_values)
                .filter(|extent| *extent >= 0)
                .map(|extent| extent as u64);
            match len {
                None => {
                    problem.get_or_insert(format!(
                        "field '{name}.{}' is not a fixed-length array",
                        field.name
                    ));
                    None
                }
                Some(len) => {
                    let text_element = matches!(element_name, "ascii" | "utf8")
                        .then(|| type_table.resolve_or_intern(type_name).ok())
                        .flatten()
                        .and_then(|text| type_table.indexed_element_type_id(text))
                        .filter(|element| scalar_width(*element, type_table) == Some(1));
                    if let Some(element) = text_element {
                        Some((len, 1, MemberKind::Text { element, len }))
                    } else if struct_fields_by_name.contains_key(element_name) {
                        let element = plan_struct(
                            element_name,
                            struct_fields_by_name,
                            type_table,
                            constant_values,
                            out,
                            visiting,
                        )?;
                        match out.get(&element) {
                            Some(Ok(inner)) => Some((
                                inner.size * len,
                                inner.align,
                                MemberKind::StructArray { element, len },
                            )),
                            Some(Err(reason)) => {
                                problem.get_or_insert(reason.clone());
                                None
                            }
                            None => None,
                        }
                    } else if let Some(element) = resolve_block_scalar(element_name, type_table)
                        .filter(|element| scalar_width(*element, type_table).is_some())
                    {
                        let width = scalar_width(element, type_table).unwrap_or(4);
                        Some((width * len, width, MemberKind::Array { element, len }))
                    } else {
                        problem.get_or_insert(format!(
                            "field '{name}.{}' has type '{type_name}', which has no block layout",
                            field.name
                        ));
                        None
                    }
                }
            }
        } else if struct_fields_by_name.contains_key(type_name) {
            let inner = plan_struct(
                type_name,
                struct_fields_by_name,
                type_table,
                constant_values,
                out,
                visiting,
            )?;
            match out.get(&inner) {
                Some(Ok(layout)) => Some((layout.size, layout.align, MemberKind::Struct(inner))),
                Some(Err(reason)) => {
                    problem.get_or_insert(reason.clone());
                    None
                }
                None => None,
            }
        } else {
            problem.get_or_insert(format!(
                "field '{name}.{}' has type '{type_name}', which has no block layout",
                field.name
            ));
            None
        };
        if let Some((row, align, kind)) = member {
            members.push(BlockMember {
                name: field.name.clone(),
                start: 0,
                row,
                align,
                kind,
            });
        }
    }
    visiting.pop();
    let layout = match problem {
        Some(reason) => Err(reason),
        None => {
            members.sort_by(|a, b| b.align.cmp(&a.align).then_with(|| a.name.cmp(&b.name)));
            let mut start = 0u64;
            for member in &mut members {
                member.start = start;
                start = start
                    .checked_add(member.row)
                    .ok_or_else(|| format!("struct '{name}' is too large"))?;
            }
            // The size rounds up to the alignment, so a nested struct's row and
            // the next element's values stay aligned.
            let align = members.first().map_or(1, |member| member.align);
            Ok(StructBlockLayout {
                size: start.div_ceil(align) * align,
                align,
                members,
            })
        }
    };
    out.insert(type_id, layout);
    Ok(type_id)
}

/// Where a block field's default comes from in the state initialization plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LeafDefault {
    Scalar(String),
    Lane { collection: String, field: String },
}

/// One leaf field of a planned block, for any target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannedLeaf {
    pub(crate) default: LeafDefault,
    /// Bytes from the start of the block.
    pub(crate) offset: u64,
    pub(crate) element: TypeId,
    /// Values the leaf holds: 1 for a scalar, the lane length otherwise.
    pub(crate) count: u64,
    /// An array or collection lane rather than one scalar.
    pub(crate) is_lane: bool,
}

/// One root instance's block: a global struct (N = 1) or global array of structs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannedBlock {
    pub(crate) path: String,
    /// Elements in the block: 1 for a single struct.
    pub(crate) count: u64,
    pub(crate) bytes: u64,
    pub(crate) leaves: Vec<PlannedLeaf>,
}

/// Plans a block for every root struct instance and struct collection whose type
/// has a block layout. Leaf keys match the per-field registry keys.
pub(crate) fn plan_block_places(
    global_path_types: &crate::backend::compile_analysis::GlobalPathTypeMap,
    collection_infos: &crate::backend::compile_analysis::CollectionInfoMap,
    layouts: &StructBlockLayouts,
    type_table: &TypeTable,
) -> Vec<PlannedBlock> {
    let is_struct = |type_id: &TypeId| layouts.contains_key(type_id);
    // A root has no ancestor path that is itself a struct global.
    let is_root = |path: &str| {
        let mut prefix = String::new();
        for segment in path
            .split('.')
            .take(path.split('.').count().saturating_sub(1))
        {
            if !prefix.is_empty() {
                prefix.push('.');
            }
            prefix.push_str(segment);
            if global_path_types.get(&prefix).is_some_and(|t| is_struct(t))
                || collection_infos.contains_key(&prefix)
            {
                return false;
            }
        }
        true
    };

    fn walk_whole(
        layouts: &StructBlockLayouts,
        layout: &StructBlockLayout,
        prefix: &str,
        base: u64,
        leaves: &mut Vec<PlannedLeaf>,
        collection_infos: &crate::backend::compile_analysis::CollectionInfoMap,
    ) -> Option<()> {
        for member in &layout.members {
            let path = format!("{prefix}.{}", member.name);
            let offset = base + member.start;
            match &member.kind {
                MemberKind::Scalar(element) => leaves.push(PlannedLeaf {
                    default: LeafDefault::Scalar(path),
                    offset,
                    element: *element,
                    count: 1,
                    is_lane: false,
                }),
                MemberKind::Array { element, len } => leaves.push(PlannedLeaf {
                    default: LeafDefault::Lane {
                        collection: path,
                        field: String::new(),
                    },
                    offset,
                    element: *element,
                    count: *len,
                    is_lane: true,
                }),
                MemberKind::Text { element, len } => leaves.push(PlannedLeaf {
                    default: LeafDefault::Lane {
                        collection: path,
                        field: String::new(),
                    },
                    offset,
                    element: *element,
                    count: *len,
                    is_lane: true,
                }),
                MemberKind::Struct(inner) => {
                    let inner = layouts.get(inner)?.as_ref().ok()?;
                    walk_whole(layouts, inner, &path, offset, leaves, collection_infos)?;
                }
                MemberKind::StructArray { element, len } => {
                    if !collection_infos.contains_key(&path) {
                        return None;
                    }
                    let inner = layouts.get(element)?.as_ref().ok()?;
                    walk_lanes(layouts, inner, &path, "", offset, *len, leaves)?;
                }
            }
        }
        Some(())
    }

    fn walk_lanes(
        layouts: &StructBlockLayouts,
        layout: &StructBlockLayout,
        collection: &str,
        field_prefix: &str,
        base: u64,
        count: u64,
        leaves: &mut Vec<PlannedLeaf>,
    ) -> Option<()> {
        for member in &layout.members {
            let field = if field_prefix.is_empty() {
                member.name.clone()
            } else {
                format!("{field_prefix}.{}", member.name)
            };
            let offset = base + count * member.start;
            let (element, values) = match &member.kind {
                MemberKind::Scalar(element) => (*element, count),
                MemberKind::Array { element, len } => (*element, count * len),
                MemberKind::Struct(inner) => {
                    let inner = layouts.get(inner)?.as_ref().ok()?;
                    walk_lanes(layouts, inner, collection, &field, offset, count, leaves)?;
                    continue;
                }
                // Arrays of structs inside collection elements have no lane storage.
                MemberKind::StructArray { .. } | MemberKind::Text { .. } => return None,
            };
            leaves.push(PlannedLeaf {
                default: LeafDefault::Lane {
                    collection: collection.to_string(),
                    field,
                },
                offset,
                element,
                count: values,
                is_lane: true,
            });
        }
        Some(())
    }

    let mut blocks = Vec::new();
    for (path, type_id) in global_path_types {
        if !is_root(path) {
            continue;
        }
        let mut leaves = Vec::new();
        let (count, element_type) = if let Some(info) = collection_infos.get(path) {
            let Some(element) = type_table.indexed_element_type_id(*type_id) else {
                continue;
            };
            (u64::try_from(info.len).unwrap_or(0), element)
        } else {
            (1, *type_id)
        };
        let Some(Ok(layout)) = layouts.get(&element_type) else {
            continue;
        };
        let planned = if collection_infos.contains_key(path) {
            walk_lanes(layouts, layout, path, "", 0, count, &mut leaves)
        } else {
            walk_whole(layouts, layout, path, 0, &mut leaves, collection_infos)
        };
        if planned.is_none() || leaves.is_empty() {
            continue;
        }
        blocks.push(PlannedBlock {
            path: path.clone(),
            count,
            bytes: layout.size * count,
            leaves,
        });
    }
    blocks
}

#[cfg(feature = "native")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlockLeaf {
    pub(crate) field: stasis_dynload::StateBlockField,
    pub(crate) default: LeafDefault,
    /// Values the default fills: one for a scalar, the lane length otherwise.
    pub(crate) count: usize,
    pub(crate) width: usize,
}

#[cfg(feature = "native")]
/// One root instance's block, keyed for the native runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstanceBlockPlan {
    pub(crate) path: String,
    pub(crate) key: stasis_dynload::StateBlockKey,
    pub(crate) bytes: usize,
    pub(crate) leaves: Vec<BlockLeaf>,
}

#[cfg(feature = "native")]
impl InstanceBlockPlan {
    /// The AOT data symbol holding this block.
    pub(crate) fn symbol(&self) -> String {
        format!(
            "stasis_state_block_{}_{:016x}",
            self.path.replace('.', "__"),
            self.key.1
        )
    }

    /// The block's bytes before any code runs: every field's default, repeated
    /// over its values. `value_bytes` turns a default into one value's bytes.
    pub(crate) fn initial_bytes(
        &self,
        plan: &crate::backend::state_initialization::StateInitializationPlan,
        value_bytes: impl Fn(
            &BlockLeaf,
            &crate::backend::state_initialization::TypedScalarDefault,
            &str,
        ) -> Result<Vec<u8>, String>,
    ) -> Result<Vec<u8>, String> {
        let mut bytes = vec![0u8; self.bytes];
        for leaf in &self.leaves {
            let (values, described) = match &leaf.default {
                LeafDefault::Scalar(path) => (
                    plan.scalar_default(path)
                        .map(|default| value_bytes(leaf, default, path))
                        .transpose()?,
                    path.clone(),
                ),
                LeafDefault::Lane { collection, field } => {
                    let described = format!("{collection}.{field}");
                    let values =
                        plan.lane_bytes(collection, field, leaf.count, leaf.width, |value| {
                            value_bytes(leaf, value, &described)
                        })?;
                    (values, described)
                }
            };
            let Some(values) = values else {
                continue;
            };
            if values.len() != leaf.count * leaf.width {
                return Err(format!("default for '{described}' has the wrong width"));
            }
            let start = leaf.field.offset;
            bytes
                .get_mut(start..start + values.len())
                .ok_or_else(|| format!("'{described}' lies outside its state block"))?
                .copy_from_slice(&values);
        }
        Ok(bytes)
    }
}

/// Every leaf's binding key in `DirectStorageBindings`, with its block and offset.
#[cfg(feature = "native")]
pub(crate) fn block_binding_keys(
    plans: &[InstanceBlockPlan],
) -> Vec<(LeafDefault, &InstanceBlockPlan, usize)> {
    plans
        .iter()
        .flat_map(|plan| {
            plan.leaves
                .iter()
                .map(move |leaf| (leaf.default.clone(), plan, leaf.field.offset))
        })
        .collect()
}

#[cfg(feature = "native")]
fn storage_kind(element: TypeId) -> (stasis_dynload::JitStorageKind, usize) {
    use stasis_dynload::JitStorageKind;
    match element {
        TYPE_ID_U8 => (JitStorageKind::U8, 1),
        TYPE_ID_U16 => (JitStorageKind::U16, 2),
        TYPE_ID_F32 => (JitStorageKind::F32, 4),
        TYPE_ID_F64 => (JitStorageKind::F64, 8),
        _ => (JitStorageKind::I32, 4),
    }
}

#[cfg(feature = "native")]
fn fnv(hash: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

#[cfg(feature = "native")]
/// The blocks of `plan_block_places`, keyed for the native runtime.
pub(crate) fn plan_instance_blocks(
    global_path_types: &crate::backend::compile_analysis::GlobalPathTypeMap,
    collection_infos: &crate::backend::compile_analysis::CollectionInfoMap,
    layouts: &StructBlockLayouts,
    type_table: &TypeTable,
) -> Vec<InstanceBlockPlan> {
    plan_block_places(global_path_types, collection_infos, layouts, type_table)
        .into_iter()
        .map(|block| {
            let mut digest = 0xcbf2_9ce4_8422_2325u64;
            fnv(&mut digest, block.path.as_bytes());
            fnv(&mut digest, &block.count.to_le_bytes());
            let leaves = block
                .leaves
                .into_iter()
                .map(|leaf| {
                    let (kind, width) = storage_kind(leaf.element);
                    let (collection, field) = match &leaf.default {
                        LeafDefault::Scalar(path) => (path.as_str(), ""),
                        LeafDefault::Lane { collection, field } => {
                            (collection.as_str(), field.as_str())
                        }
                    };
                    for name in [collection, field] {
                        fnv(&mut digest, name.as_bytes());
                        fnv(&mut digest, &[0]);
                    }
                    BlockLeaf {
                        field: stasis_dynload::StateBlockField {
                            kind,
                            collection: stasis_dynload::StateName::of(collection),
                            field: stasis_dynload::StateName::of(field),
                            offset: leaf.offset as usize,
                            len: leaf.is_lane.then_some(leaf.count as usize),
                        },
                        default: leaf.default,
                        count: leaf.count as usize,
                        width,
                    }
                })
                .collect::<Vec<_>>();
            for leaf in &leaves {
                let field = &leaf.field;
                fnv(&mut digest, &[field.kind as u8]);
                fnv(&mut digest, &field.offset.to_le_bytes());
                fnv(&mut digest, &field.len.unwrap_or(0).to_le_bytes());
            }
            InstanceBlockPlan {
                key: (stasis_dynload::StateName::of(&block.path), digest),
                path: block.path,
                bytes: block.bytes as usize,
                leaves,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(name: &str, type_name: &str) -> ParsedField {
        ParsedField {
            name: name.to_string(),
            type_name: type_name.to_string(),
            initializer: None,
        }
    }

    fn plan(structs: &[(&str, Vec<ParsedField>)]) -> (StructBlockLayouts, TypeTable) {
        let mut types = TypeTable::new();
        let definitions = structs
            .iter()
            .map(|(name, fields)| (name.to_string(), fields.clone()))
            .collect();
        let layouts = plan_struct_blocks(&definitions, &mut types, &ConstantValueMap::new())
            .expect("plan structs");
        (layouts, types)
    }

    #[test]
    fn members_pack_by_alignment_without_padding() {
        let (layouts, mut types) = plan(&[(
            "Enemy",
            vec![
                field("alive", "u8"),
                field("hp", "i32"),
                field("speed", "f64"),
                field("kind", "u16"),
            ],
        )]);
        let enemy = types.resolve_or_intern("Enemy").unwrap();
        let layout = layouts[&enemy].as_ref().unwrap();
        let starts: Vec<(&str, u64)> = layout
            .members
            .iter()
            .map(|member| (member.name.as_str(), member.start))
            .collect();
        assert_eq!(
            starts,
            vec![("speed", 0), ("hp", 8), ("kind", 12), ("alive", 14)]
        );
        // 15 bytes of members, padded to the 8-byte alignment.
        assert_eq!((layout.size, layout.align), (16, 8));
        // In a block of 10 enemies, hp's lane starts at 10 * 8.
        assert_eq!(leaf_place(&layouts, enemy, "hp").unwrap().scale * 10, 80);
    }

    #[test]
    fn nested_structs_and_arrays_are_sub_blocks() {
        let (layouts, mut types) = plan(&[
            ("Vec2", vec![field("x", "f32"), field("y", "f32")]),
            ("Pointer", vec![field("id", "i32"), field("down", "bool")]),
            (
                "Body",
                vec![
                    field("pos", "Vec2"),
                    field("slots", "u8[4]"),
                    field("pointers", "Pointer[3]"),
                ],
            ),
        ]);
        let body = types.resolve_or_intern("Body").unwrap();
        let layout = layouts[&body].as_ref().unwrap();
        // pointers (align 4, row 3 * 8 = 24), pos (align 4, row 8), slots (align 1, row 4).
        let starts: Vec<(&str, u64, u64)> = layout
            .members
            .iter()
            .map(|member| (member.name.as_str(), member.start, member.row))
            .collect();
        assert_eq!(
            starts,
            vec![("pointers", 0, 24), ("pos", 24, 8), ("slots", 32, 4)]
        );
        let pos_y = leaf_place(&layouts, body, "pos.y").unwrap();
        assert_eq!((pos_y.scale, pos_y.row), (24 + 4, 4));
        let slots = leaf_place(&layouts, body, "slots").unwrap();
        assert_eq!((slots.scale, slots.row, slots.array_len), (32, 4, Some(4)));
        assert!(leaf_place(&layouts, body, "pointers").is_err());
    }

    #[test]
    fn members_after_a_padded_nested_struct_stay_aligned() {
        let (layouts, mut types) = plan(&[
            ("Inner", vec![field("a", "i32"), field("b", "u8")]),
            ("Outer", vec![field("inner", "Inner"), field("c", "i32")]),
        ]);
        let inner = types.resolve_or_intern("Inner").unwrap();
        let outer = types.resolve_or_intern("Outer").unwrap();
        assert_eq!(layouts[&inner].as_ref().unwrap().size, 8);
        let c = leaf_place(&layouts, outer, "c").unwrap();
        assert_eq!(c.scale % 4, 0, "c starts at {}", c.scale);
        // In a block of 3 Outers every lane starts aligned too.
        for leaf in ["inner.a", "inner.b", "c"] {
            let place = leaf_place(&layouts, outer, leaf).unwrap();
            let width = place.row;
            assert_eq!((3 * place.scale) % width, 0, "{leaf}");
        }
    }

    #[test]
    fn text_fields_are_block_lanes() {
        let (layouts, mut types) = plan(&[(
            "Label",
            vec![field("width", "i32"), field("text", "ascii[16]")],
        )]);
        let label = types.resolve_or_intern("Label").unwrap();
        let layout = layouts[&label].as_ref().expect("text has a block layout");
        assert!(matches!(
            layout.member("text").map(|member| &member.kind),
            Some(MemberKind::Text { len: 16, .. })
        ));
        let globals = BTreeMap::from([("label".to_string(), label)]);
        let collections = BTreeMap::new();
        let places = plan_block_places(&globals, &collections, &layouts, &types);
        assert_eq!(places.len(), 1);
        assert!(places[0]
            .leaves
            .iter()
            .any(|leaf| leaf.element == TYPE_ID_U8 && leaf.count == 16));
    }
}
