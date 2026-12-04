//! Values a project's data files give to declared globals.
//!
//! Development runs store these values into the live program. Packaged builds
//! have no loader, so the compiler makes them the program's starting values.

use crate::backend::compile_analysis::{
    CollectionInfoMap, CompileAnalysisCache, GlobalPathTypeMap,
};
use crate::backend::state_initialization::{
    ScalarStorageKind, StableDeclaredTypeIdentity, TypedScalarDefault,
};
use crate::frontend::types::{
    TypeCategory, TypeId, TypeTable, TYPE_ID_BOOL, TYPE_ID_F32, TYPE_ID_F64, TYPE_ID_I32,
    TYPE_ID_U16, TYPE_ID_U32, TYPE_ID_U8,
};

/// One declared scalar, array, text or struct-array lane with its data values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateDataBinding {
    /// The data file, for error messages.
    pub source: String,
    /// The scalar's state path, or the path of the collection holding the lane.
    pub path: String,
    /// `None` for a scalar, `Some("")` for an array's or text's own elements,
    /// and the field name for a lane of an array of structs.
    pub lane: Option<String>,
    /// `bool`, `i32`, `u8`, `u16`, `u32`, `f32`, `f64`, or `string` for text.
    pub type_name: String,
    /// Declared element count; unused for a scalar.
    pub capacity: i32,
    /// Element index and value bits. Floats keep their IEEE-754 bit pattern.
    pub values: Vec<(usize, u64)>,
    /// How many elements the data fills.
    pub length: Option<i32>,
    /// Characters in a text value.
    pub char_length: Option<i32>,
}

pub(crate) fn scalar_type_name(type_id: TypeId) -> Option<&'static str> {
    match type_id {
        TYPE_ID_I32 => Some("i32"),
        TYPE_ID_F32 => Some("f32"),
        TYPE_ID_F64 => Some("f64"),
        TYPE_ID_BOOL => Some("bool"),
        TYPE_ID_U8 => Some("u8"),
        TYPE_ID_U16 => Some("u16"),
        TYPE_ID_U32 => Some("u32"),
        _ => None,
    }
}

/// The type data metadata must name to bind to `path`.
pub(crate) fn binding_type_name(
    global_path_types: &GlobalPathTypeMap,
    types: &TypeTable,
    path: &str,
) -> Option<&'static str> {
    let type_id = *global_path_types.get(path)?;
    if let Some(type_name) = scalar_type_name(type_id) {
        return Some(type_name);
    }
    match types.type_info(type_id)?.category {
        TypeCategory::AsciiFixed
        | TypeCategory::AsciiView
        | TypeCategory::Utf8Fixed
        | TypeCategory::Utf8View => Some("string"),
        TypeCategory::ArrayFixed | TypeCategory::ArrayView => {
            scalar_type_name(types.indexed_element_type_id(type_id)?)
        }
        _ => None,
    }
}

impl StateDataBinding {
    fn storage_kind(&self) -> Result<ScalarStorageKind, String> {
        Ok(match self.type_name.as_str() {
            "bool" => ScalarStorageKind::Bool,
            "i32" => ScalarStorageKind::I32,
            "u8" | "string" => ScalarStorageKind::U8,
            "u16" => ScalarStorageKind::U16,
            "u32" => ScalarStorageKind::U32,
            "f32" => ScalarStorageKind::F32,
            "f64" => ScalarStorageKind::F64,
            other => {
                return Err(format!(
                    "{}: binding target property {} has unsupported data type {other}",
                    self.source, self.path
                ))
            }
        })
    }

    /// The declared type and capacity the program gives this target.
    fn declared(
        &self,
        global_path_types: &GlobalPathTypeMap,
        collections: &CollectionInfoMap,
        types: &TypeTable,
    ) -> Option<(&'static str, Option<i32>)> {
        match self.lane.as_deref() {
            Some(lane) if !lane.is_empty() => {
                let collection = collections.get(&self.path)?;
                let field = collection.field_types.get(lane)?;
                Some((scalar_type_name(*field)?, Some(collection.len)))
            }
            _ => Some((
                binding_type_name(global_path_types, types, &self.path)?,
                types.fixed_collection_len(*global_path_types.get(&self.path)?),
            )),
        }
    }
}

/// Makes `bindings` the program's starting values, over any declared default.
pub(crate) fn apply_state_data(
    analysis: &mut CompileAnalysisCache,
    types: &TypeTable,
    bindings: &[StateDataBinding],
) -> Result<(), String> {
    for binding in bindings {
        let source = &binding.source;
        let described = match binding.lane.as_deref() {
            Some(lane) if !lane.is_empty() => format!("{}[].{lane}", binding.path),
            _ => binding.path.clone(),
        };
        let (declared_type, declared_capacity) = binding
            .declared(
                &analysis.global_path_types,
                &analysis.collection_infos,
                types,
            )
            .ok_or_else(|| {
                format!(
                    "{source}: binding target property {described} does not exist in compiled globals"
                )
            })?;
        if declared_type != binding.type_name {
            return Err(format!(
                "{source}: binding target property {described} has type {declared_type}; metadata requires {}",
                binding.type_name
            ));
        }
        let capacity = binding.lane.is_some().then_some(binding.capacity);
        if declared_capacity != capacity {
            let name = |capacity: Option<i32>| {
                capacity.map_or_else(|| "scalar".to_string(), |capacity| capacity.to_string())
            };
            return Err(format!(
                "{source}: binding target property {described} has capacity {}; metadata requires {}",
                name(declared_capacity),
                name(capacity)
            ));
        }
        let storage_kind = binding.storage_kind()?;
        let typed = |bits| TypedScalarDefault {
            declared_type: StableDeclaredTypeIdentity {
                canonical_name: declared_type.to_string(),
                origin: None,
            },
            storage_kind,
            bits,
        };
        let plan = &mut analysis.initialization_plan;
        let Some(lane) = binding.lane.as_ref() else {
            if let Some((_, bits)) = binding.values.first() {
                plan.scalar_defaults
                    .insert(binding.path.clone(), typed(*bits));
            }
            continue;
        };
        for (index, _) in &binding.values {
            if i32::try_from(*index).map_or(true, |index| index >= binding.capacity) {
                return Err(format!(
                    "{source}: value {index} is outside {described}, which holds {}",
                    binding.capacity
                ));
            }
        }
        plan.lane_values.insert(
            (binding.path.clone(), lane.clone()),
            binding
                .values
                .iter()
                .map(|(index, bits)| (*index, typed(*bits)))
                .collect(),
        );
        for (cell, value) in [
            ("length", binding.length),
            ("char_length", binding.char_length),
        ] {
            let Some(value) = value else { continue };
            let path = format!("{}.{cell}", binding.path);
            if cell == "length" {
                plan.collection_lengths.insert(binding.path.clone(), value);
            }
            plan.scalar_defaults.insert(
                path,
                TypedScalarDefault {
                    declared_type: StableDeclaredTypeIdentity {
                        canonical_name: "i32".to_string(),
                        origin: None,
                    },
                    storage_kind: ScalarStorageKind::I32,
                    bits: u64::from(value as u32),
                },
            );
        }
    }
    Ok(())
}
