use crate::backend::compile_analysis::{
    are_call_argument_and_param_compatible, enum_member_ranges, fixed_array_lane_type_and_len,
    host_struct_param_fields, is_collection_handle_type, is_enum_type, is_i32_abi_compatible_type, is_i32_numeric_type,
    is_i32_scalar_lane_type, is_struct_view_type, resolve_call_signature, unambiguous_call_params,
    validate_owned_local_fixed_array_contract, CallSignature, CallSignatureMap, CollectionInfoMap,
    ConstantValue, ConstantValueMap, ExternImportKey, ForeachCollectionInfo, GlobalPathTypeMap,
    NamedStructFieldTypeMap,
};
pub(crate) use crate::backend::hash::{hash_global_path, hash_string_literal};
use crate::compiler::{FunctionId, FunctionMeta};
use crate::data_flow::{FunctionDataFlowSummary, ParameterStorageKind};
use crate::frontend::types::{
    TypeCategory, TypeId, TypeTable, TypedCollectionDescriptor, TypedCollectionKind, TYPE_ID_BOOL,
    TYPE_ID_F32, TYPE_ID_F64, TYPE_ID_I32, TYPE_ID_I64, TYPE_ID_U16, TYPE_ID_U32, TYPE_ID_U8,
    TYPE_ID_VOID,
};
use crate::ir::hir::{
    asset_path_call, eval_const_i64, AssignOp, AssignTarget, ComparisonOp, CompileTimeValueId,
    ConversionKind, DebugStatement, ExprBinaryOp, ExprUnaryOp, FunctionHIR, ResolvedCallTarget,
    ResolvedConstantValue, SimpleCondition, SimpleExpr, SimpleStmt,
};
use crate::ir::inline::{
    walk_hir, HirNode, InlineBodies, INLINE_AUTO_DEPTH, INLINE_AUTO_FUNCTION_BUDGET,
};
use crate::ir::ranges::RangeFacts;
use cranelift_codegen::ir::{
    condcodes::{FloatCC, IntCC},
    immediates::{Ieee32, Ieee64},
    types, AbiParam, Block, FuncRef, InstBuilder, MemFlags, StackSlot, StackSlotData,
    StackSlotKind, TrapCode, Type, Value,
};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{FuncId, Linkage, Module};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(test)]
static RUNTIME_HELPER_TRAMPOLINES_DEFINED: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn reset_runtime_helper_trampoline_count_for_test() {
    RUNTIME_HELPER_TRAMPOLINES_DEFINED.store(0, Ordering::SeqCst);
}

#[cfg(test)]
pub(crate) fn runtime_helper_trampoline_count_for_test() -> usize {
    RUNTIME_HELPER_TRAMPOLINES_DEFINED.load(Ordering::SeqCst)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ForeachBinding {
    pub(crate) collection_handle: ForeachCollectionHandle,
    pub(crate) index_var: Variable,
    pub(crate) len: i32,
    pub(crate) element_type: Option<TypeId>,
    pub(crate) struct_type_id: Option<TypeId>,
    pub(crate) field_types: BTreeMap<String, TypeId>,
    pub(crate) cached_field_vars: BTreeMap<String, Variable>,
    pub(crate) initialized_cached_fields: Rc<RefCell<BTreeSet<String>>>,
    pub(crate) u8_array_base_ptrs: BTreeMap<String, Value>,
    pub(crate) u16_array_base_ptrs: BTreeMap<String, Value>,
    pub(crate) i32_array_base_ptrs: BTreeMap<String, Value>,
    pub(crate) f32_array_base_ptrs: BTreeMap<String, Value>,
    pub(crate) f64_array_base_ptrs: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ForeachCollectionHandle {
    PathHash(i32),
    LocalVar(Variable),
}

pub(crate) type ForeachBindingMap = BTreeMap<String, ForeachBinding>;

fn normalize_unsigned_value(
    builder: &mut FunctionBuilder<'_>,
    value: Value,
    type_id: TypeId,
    type_table: &TypeTable,
) -> Value {
    match type_table.unsigned_integer_bits(type_id) {
        Some(8) => builder.ins().band_imm(value, 0xff),
        Some(16) => builder.ins().band_imm(value, 0xffff),
        _ => value,
    }
}

fn integer_binary_result_type(
    expected_type: Option<TypeId>,
    lhs: TypeId,
    rhs: TypeId,
    type_table: &TypeTable,
) -> TypeId {
    if let Some(expected) = expected_type.filter(|id| type_table.is_integer(*id)) {
        return expected;
    }
    if lhs == rhs && type_table.is_integer(lhs) {
        lhs
    } else {
        TYPE_ID_I32
    }
}

/// Which result of a division a caller wants.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DivisionResult {
    Quotient,
    Remainder,
}

/// Divides an i32 lane by a compile-time constant without a divide
/// instruction, which is among the slowest a CPU has. Returns `None` when the
/// divisor is not covered, and the caller emits the ordinary division.
///
/// Every sequence gives exactly the result of the division it replaces. A
/// constant divisor of at least 2 can neither be zero nor overflow, so the
/// traps of the divide instruction cannot occur either.
///
/// - Power of two, value known non-negative or lane unsigned: one shift, or
///   one mask for the remainder.
/// - Power of two, signed: the same after adding `divisor - 1` to negative
///   values, because signed division rounds toward zero and a shift rounds
///   down.
/// - Any other signed divisor: multiply by a precomputed reciprocal in 64 bits
///   and shift. With `l = ceil(log2 d)` and `m = ceil(2^(31+l) / d)`, the
///   product `x * m >> (31 + l)` is `floor(x / d)` for `0 <= x < 2^31`, and one
///   less than the truncated quotient for every negative i32.
fn emit_division_by_constant(
    builder: &mut FunctionBuilder<'_>,
    wanted: DivisionResult,
    unsigned: bool,
    dividend_non_negative: bool,
    dividend: Value,
    divisor: i64,
) -> Option<Value> {
    if !(2..=i64::from(i32::MAX)).contains(&divisor)
        || builder.func.dfg.value_type(dividend) != types::I32
    {
        return None;
    }
    if divisor & (divisor - 1) == 0 {
        let shift = divisor.trailing_zeros() as i64;
        if unsigned || dividend_non_negative {
            return Some(match wanted {
                DivisionResult::Quotient => builder.ins().ushr_imm(dividend, shift),
                DivisionResult::Remainder => builder.ins().band_imm(dividend, divisor - 1),
            });
        }
        // `bias` is `divisor - 1` for a negative dividend and 0 otherwise.
        let sign = builder.ins().sshr_imm(dividend, 31);
        let bias = builder.ins().ushr_imm(sign, 32 - shift);
        let biased = builder.ins().iadd(dividend, bias);
        return Some(match wanted {
            DivisionResult::Quotient => builder.ins().sshr_imm(biased, shift),
            DivisionResult::Remainder => {
                let multiple = builder.ins().band_imm(biased, -divisor);
                builder.ins().isub(dividend, multiple)
            }
        });
    }
    if unsigned {
        // A full-width unsigned dividend needs a 65-bit product; left as a divide.
        return None;
    }
    let bits = 64 - (divisor - 1).leading_zeros();
    let shift = 31 + i64::from(bits);
    let multiplier = (1u128 << shift).div_ceil(divisor as u128);
    let multiplier = i64::try_from(multiplier).ok()?;
    let wide = builder.ins().sextend(types::I64, dividend);
    let product = builder.ins().imul_imm(wide, multiplier);
    let floored = builder.ins().sshr_imm(product, shift);
    let floored = builder.ins().ireduce(types::I32, floored);
    let quotient = if dividend_non_negative {
        floored
    } else {
        let negative = builder.ins().ushr_imm(dividend, 31);
        builder.ins().iadd(floored, negative)
    };
    Some(match wanted {
        DivisionResult::Quotient => quotient,
        DivisionResult::Remainder => {
            let multiple = builder.ins().imul_imm(quotient, divisor);
            builder.ins().isub(dividend, multiple)
        }
    })
}

fn emit_integer_assignment_value(
    builder: &mut FunctionBuilder<'_>,
    lhs: Option<Value>,
    rhs: Value,
    op: AssignOp,
    type_table: &TypeTable,
    type_id: TypeId,
) -> Value {
    let unsigned = type_table.unsigned_integer_bits(type_id).is_some();
    let value = match op {
        AssignOp::Set => rhs,
        AssignOp::Add => builder
            .ins()
            .iadd(lhs.expect("compound assignment lhs"), rhs),
        AssignOp::Sub => builder
            .ins()
            .isub(lhs.expect("compound assignment lhs"), rhs),
        AssignOp::Mul => builder
            .ins()
            .imul(lhs.expect("compound assignment lhs"), rhs),
        AssignOp::Div if unsigned => builder
            .ins()
            .udiv(lhs.expect("compound assignment lhs"), rhs),
        AssignOp::Mod if unsigned => builder
            .ins()
            .urem(lhs.expect("compound assignment lhs"), rhs),
        AssignOp::Div => builder
            .ins()
            .sdiv(lhs.expect("compound assignment lhs"), rhs),
        AssignOp::Mod => builder
            .ins()
            .srem(lhs.expect("compound assignment lhs"), rhs),
    };
    normalize_unsigned_value(builder, value, type_id, type_table)
}

pub(crate) fn are_assignment_types_compatible(
    target_type: TypeId,
    expression_type: TypeId,
    type_table: &TypeTable,
) -> bool {
    type_table.assignment_types_are_compatible(target_type, expression_type)
}

pub(crate) struct RuntimeCallImportIds {
    pub(crate) print_i32: FuncId,
    pub(crate) print_string: FuncId,
    pub(crate) sin_fast: FuncId,
    pub(crate) cos_fast: FuncId,
    pub(crate) global_i32_load: FuncId,
    pub(crate) global_i32_store: FuncId,
    pub(crate) global_f32_load: FuncId,
    pub(crate) global_f32_store: FuncId,
    pub(crate) global_f64_load: FuncId,
    pub(crate) global_f64_store: FuncId,
    pub(crate) global_i32_array_load: FuncId,
    pub(crate) global_i32_array_store: FuncId,
    pub(crate) global_i32_array_ptr: FuncId,
    pub(crate) global_f32_array_load: FuncId,
    pub(crate) global_f32_array_store: FuncId,
    pub(crate) global_f32_array_ptr: FuncId,
    pub(crate) global_f64_array_load: FuncId,
    pub(crate) global_f64_array_store: FuncId,
    pub(crate) global_f64_array_ptr: FuncId,
    pub(crate) collection_i32_load: FuncId,
    pub(crate) debug_frame_enter: Option<FuncId>,
    pub(crate) debug_frame_leave: Option<FuncId>,
    pub(crate) debug_statement: Option<FuncId>,
    pub(crate) debug_values_begin: Option<FuncId>,
    pub(crate) debug_value_i64: Option<FuncId>,
    pub(crate) debug_value_f64: Option<FuncId>,
    pub(crate) profile_frame_enter: Option<FuncId>,
    pub(crate) profile_frame_leave: Option<FuncId>,
    pub(crate) extern_calls: BTreeMap<ExternImportKey, FuncId>,
}

pub(crate) struct RuntimeCallRefs {
    pub(crate) print_i32: FuncRef,
    pub(crate) print_string: FuncRef,
    pub(crate) sin_fast: FuncRef,
    pub(crate) cos_fast: FuncRef,
    pub(crate) global_i32_load: FuncRef,
    pub(crate) global_i32_store: FuncRef,
    pub(crate) global_f32_load: FuncRef,
    pub(crate) global_f32_store: FuncRef,
    pub(crate) global_f64_load: FuncRef,
    pub(crate) global_f64_store: FuncRef,
    pub(crate) global_i32_array_load: FuncRef,
    pub(crate) global_i32_array_store: FuncRef,
    pub(crate) global_i32_array_ptr: FuncRef,
    pub(crate) global_f32_array_load: FuncRef,
    pub(crate) global_f32_array_store: FuncRef,
    pub(crate) global_f32_array_ptr: FuncRef,
    pub(crate) global_f64_array_load: FuncRef,
    pub(crate) global_f64_array_store: FuncRef,
    pub(crate) global_f64_array_ptr: FuncRef,
    pub(crate) collection_i32_load: FuncRef,
    pub(crate) debug: Option<DebugRuntimeRefs>,
    pub(crate) profile: Option<ProfileRuntimeRefs>,
    pub(crate) extern_calls: BTreeMap<ExternImportKey, FuncRef>,
    pub(crate) direct_storage: Option<DirectStorageRefs>,
}

#[derive(Debug, Clone)]
pub(crate) enum DirectStorageBinding {
    Absolute(usize),
    Symbol(String),
    /// AOT: `offset` bytes into a state block's data symbol.
    SymbolOffset(String, usize),
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DirectStorageBindings {
    pub(crate) scalars: BTreeMap<String, DirectStorageBinding>,
    pub(crate) arrays: BTreeMap<(String, String), DirectArrayStorageBinding>,
    /// Struct-view descriptor plans by instance path (docs/view_slot_tables.md).
    pub(crate) view_descriptors: BTreeMap<String, ViewDescriptorPlan>,
    /// JIT only: each plan interned in the runtime, as the address of its first entry.
    pub(crate) view_descriptor_addresses: BTreeMap<String, usize>,
    /// JIT only: slot address to data address, for every field held in a state
    /// block. A block never moves, so code may use the data address as a constant
    /// (docs/state_blocks.md).
    pub(crate) block_data_addresses: BTreeMap<usize, usize>,
    /// JIT only: descriptor entries hold data addresses instead of slot addresses.
    pub(crate) view_entries_are_data: bool,
}

/// One global struct instance (`collection == false`, `len == 1`) or struct
/// collection. `entries[k]` describes the struct type's k-th leaf field in sorted
/// order.
#[derive(Debug, Clone)]
pub(crate) struct ViewDescriptorPlan {
    pub(crate) collection: bool,
    pub(crate) len: u64,
    pub(crate) hash: i32,
    pub(crate) entries: Vec<ViewDescriptorEntry>,
}

#[derive(Debug, Clone)]
pub(crate) enum ViewDescriptorEntry {
    /// Scalar or array storage: a JIT slot address, or an AOT data symbol.
    Storage(DirectStorageBinding),
    /// An array of structs inside a whole struct: that collection's descriptor.
    Child(String),
    /// No direct storage. Stored as 0; lowering never reads it as an address.
    Missing,
}

pub(crate) const VIEW_DESCRIPTOR_HEADER_BYTES: i32 =
    (stasis_dynload::VIEW_DESCRIPTOR_HEADER_WORDS * 8) as i32;

/// Builds a descriptor plan for every global struct instance and struct collection.
pub(crate) fn attach_view_descriptor_plans(
    bindings: &mut DirectStorageBindings,
    global_path_types: &GlobalPathTypeMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    type_table: &TypeTable,
) {
    let mut plans = BTreeMap::new();
    for (path, type_id) in global_path_types {
        let (collection, len, fields) = if let Some(info) = collection_infos.get(path) {
            let Some(fields) = type_table
                .indexed_element_type_id(*type_id)
                .and_then(|element| named_struct_field_types.get(&element))
            else {
                continue;
            };
            (true, u64::try_from(info.len).unwrap_or(0), fields)
        } else if let Some(fields) = named_struct_field_types.get(type_id) {
            (false, 1, fields)
        } else {
            continue;
        };
        let entries = fields
            .iter()
            .map(|(leaf, leaf_type)| {
                let storage = if collection {
                    bindings
                        .arrays
                        .get(&(path.clone(), leaf.clone()))
                        .map(|array| array.slot.clone())
                } else {
                    let leaf_path = format!("{path}.{leaf}");
                    if struct_collection_element(*leaf_type, type_table, named_struct_field_types)
                        .is_some()
                        && collection_infos.contains_key(&leaf_path)
                    {
                        return ViewDescriptorEntry::Child(leaf_path);
                    }
                    bindings.scalars.get(&leaf_path).cloned().or_else(|| {
                        bindings
                            .arrays
                            .get(&(leaf_path, String::new()))
                            .map(|array| array.slot.clone())
                    })
                };
                storage.map_or(ViewDescriptorEntry::Missing, ViewDescriptorEntry::Storage)
            })
            .collect();
        plans.insert(
            path.clone(),
            ViewDescriptorPlan {
                collection,
                len,
                hash: hash_global_path(path),
                entries,
            },
        );
    }
    bindings.view_descriptors = plans;
}

/// AOT: the data object for `path`'s descriptor in the current function's object,
/// defining it (and any child descriptors) on first use.
fn aot_view_descriptor_data(
    mode: &mut DirectCallMode<'_>,
    path: &str,
    plans: &BTreeMap<String, ViewDescriptorPlan>,
    depth: usize,
) -> Result<cranelift_module::DataId, String> {
    if let Some(data_id) = mode.aot_view_descriptor_data.get(path) {
        return Ok(*data_id);
    }
    if depth > 16 {
        return Err(format!("view descriptor for '{path}' nests too deeply"));
    }
    let plan = plans
        .get(path)
        .ok_or_else(|| format!("no struct view descriptor for '{path}'"))?;
    let name = format!(
        "stasis_view_desc_{}_{}_{:08x}",
        mode.self_function_id,
        mode.aot_view_descriptor_data.len(),
        plan.hash as u32
    );
    let data_id = mode
        .module
        .declare_data(&name, Linkage::Local, false, false)
        .map_err(|error| format!("failed to declare view descriptor for '{path}': {error}"))?;
    mode.aot_view_descriptor_data
        .insert(path.to_string(), data_id);
    let words = 3 + plan.entries.len();
    let mut bytes = Vec::with_capacity(words * 8);
    bytes.extend_from_slice(&u64::from(plan.collection).to_le_bytes());
    bytes.extend_from_slice(&plan.len.to_le_bytes());
    bytes.extend_from_slice(&u64::from(plan.hash as u32).to_le_bytes());
    bytes.resize(words * 8, 0);
    let mut description = cranelift_module::DataDescription::new();
    description.define(bytes.into_boxed_slice());
    description.set_align(8);
    for (entry, binding) in plan.entries.iter().enumerate() {
        let offset = u32::try_from((3 + entry) * 8)
            .map_err(|_| format!("view descriptor for '{path}' is too large"))?;
        match binding {
            ViewDescriptorEntry::Storage(DirectStorageBinding::Symbol(symbol)) => {
                let target = mode
                    .module
                    .declare_data(symbol, Linkage::Import, true, false)
                    .map_err(|error| {
                        format!("failed to declare storage symbol '{symbol}': {error}")
                    })?;
                let global = mode.module.declare_data_in_data(target, &mut description);
                description.write_data_addr(offset, global, 0);
            }
            ViewDescriptorEntry::Storage(DirectStorageBinding::SymbolOffset(
                symbol,
                field_offset,
            )) => {
                let target = mode
                    .module
                    .declare_data(symbol, Linkage::Import, true, false)
                    .map_err(|error| {
                        format!("failed to declare state block symbol '{symbol}': {error}")
                    })?;
                let global = mode.module.declare_data_in_data(target, &mut description);
                let addend = i64::try_from(*field_offset)
                    .map_err(|_| format!("state block offset in '{symbol}' is too large"))?;
                description.write_data_addr(offset, global, addend);
            }
            ViewDescriptorEntry::Child(child) => {
                let target = aot_view_descriptor_data(mode, child, plans, depth + 1)?;
                let global = mode.module.declare_data_in_data(target, &mut description);
                description.write_data_addr(
                    offset,
                    global,
                    i64::from(VIEW_DESCRIPTOR_HEADER_BYTES),
                );
            }
            ViewDescriptorEntry::Storage(DirectStorageBinding::Absolute(_)) => {
                return Err(format!(
                    "AOT view descriptor for '{path}' cannot use a JIT slot address"
                ))
            }
            ViewDescriptorEntry::Missing => {}
        }
    }
    mode.module
        .define_data(data_id, &description)
        .map_err(|error| format!("failed to define view descriptor for '{path}': {error}"))?;
    Ok(data_id)
}

/// Address of `path`'s view descriptor (its first entry), as an i64.
pub(crate) fn emit_view_descriptor(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    path: &str,
) -> Result<Value, String> {
    let storage = runtime_call_refs
        .direct_storage
        .as_ref()
        .ok_or_else(|| format!("struct view of '{path}' requires direct storage"))?;
    if let Some(address) = storage.view_descriptor_addresses.get(path) {
        return Ok(builder.ins().iconst(types::I64, *address as i64));
    }
    if !storage.view_descriptors.contains_key(path) {
        return Err(format!("no struct view descriptor for '{path}'"));
    }
    let global =
        internal_calls.aot_view_descriptor(builder.func, path, &storage.view_descriptors)?;
    let start = builder.ins().global_value(types::I64, global);
    Ok(builder
        .ins()
        .iadd_imm(start, i64::from(VIEW_DESCRIPTOR_HEADER_BYTES)))
}

/// Descriptor of the struct collection or instance whose path hashes to `hash`.
pub(crate) fn emit_view_descriptor_for_hash(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    hash: i32,
) -> Result<Value, String> {
    let path = runtime_call_refs
        .direct_storage
        .as_ref()
        .and_then(|storage| {
            storage
                .view_descriptors
                .iter()
                .find(|(_, plan)| plan.hash == hash)
                .map(|(path, _)| path.clone())
        })
        .ok_or_else(|| format!("no struct view descriptor for collection hash {hash}"))?;
    emit_view_descriptor(builder, runtime_call_refs, internal_calls, &path)
}

/// The element count a descriptor records (`desc[-2]`), as an i32.
pub(crate) fn emit_view_descriptor_len(builder: &mut FunctionBuilder<'_>, desc: Value) -> Value {
    let len = builder.ins().load(
        types::I64,
        MemFlags::trusted().with_readonly(),
        desc,
        -2 * 8,
    );
    builder.ins().ireduce(types::I32, len)
}

/// Interns every plan in the JIT runtime. Entries hold data addresses when every
/// described field lives in a state block, and slot addresses otherwise.
pub(crate) fn materialize_jit_view_descriptors(
    bindings: &mut DirectStorageBindings,
) -> Result<(), String> {
    fn intern(
        path: &str,
        plans: &BTreeMap<String, ViewDescriptorPlan>,
        data_addresses: Option<&BTreeMap<usize, usize>>,
        addresses: &mut BTreeMap<String, usize>,
        depth: usize,
    ) -> Result<usize, String> {
        if let Some(address) = addresses.get(path) {
            return Ok(*address);
        }
        if depth > 16 {
            return Err(format!("view descriptor for '{path}' nests too deeply"));
        }
        let plan = plans
            .get(path)
            .ok_or_else(|| format!("no view descriptor plan for '{path}'"))?;
        let mut words = vec![
            u64::from(plan.collection),
            plan.len,
            u64::from(plan.hash as u32),
        ];
        for entry in &plan.entries {
            words.push(match entry {
                ViewDescriptorEntry::Storage(DirectStorageBinding::Absolute(address)) => {
                    data_addresses.map_or(*address, |data| data[address]) as u64
                }
                ViewDescriptorEntry::Child(child) => {
                    intern(child, plans, data_addresses, addresses, depth + 1)? as u64
                }
                ViewDescriptorEntry::Missing => 0,
                ViewDescriptorEntry::Storage(
                    DirectStorageBinding::Symbol(symbol)
                    | DirectStorageBinding::SymbolOffset(symbol, _),
                ) => {
                    return Err(format!(
                        "JIT view descriptor for '{path}' cannot use AOT symbol '{symbol}'"
                    ))
                }
            });
        }
        let address = stasis_dynload::intern_view_descriptor(&words)?;
        addresses.insert(path.to_string(), address);
        Ok(address)
    }

    let all_in_blocks = bindings.view_descriptors.values().all(|plan| {
        plan.entries.iter().all(|entry| match entry {
            ViewDescriptorEntry::Storage(DirectStorageBinding::Absolute(slot)) => {
                bindings.block_data_addresses.contains_key(slot)
            }
            _ => true,
        })
    });
    let data_addresses = all_in_blocks.then_some(&bindings.block_data_addresses);
    let mut addresses = BTreeMap::new();
    for path in bindings.view_descriptors.keys() {
        intern(
            path,
            &bindings.view_descriptors,
            data_addresses,
            &mut addresses,
            0,
        )?;
    }
    bindings.view_descriptor_addresses = addresses;
    bindings.view_entries_are_data = all_in_blocks;
    Ok(())
}

#[derive(Debug, Clone)]
pub(crate) struct DirectArrayStorageBinding {
    pub(crate) slot: DirectStorageBinding,
    pub(crate) storage_bytes: u8,
    pub(crate) static_len: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum DirectStorageRef {
    Absolute(usize),
    /// JIT: a slot whose data lives in a state block, at a fixed address.
    Block {
        slot: usize,
        data: usize,
    },
    Symbol(cranelift_codegen::ir::GlobalValue),
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DirectStorageRefs {
    pub(crate) scalars: BTreeMap<String, DirectStorageRef>,
    pub(crate) arrays: BTreeMap<(String, String), DirectArrayStorageRef>,
    pub(crate) view_descriptors: BTreeMap<String, ViewDescriptorPlan>,
    pub(crate) view_descriptor_addresses: BTreeMap<String, usize>,
    /// JIT descriptor entries point at `{data, len}` slots unless every described
    /// field lives in a state block; those and AOT entries point at data.
    pub(crate) view_entries_are_slots: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DirectArrayStorageRef {
    pub(crate) slot: DirectStorageRef,
    pub(crate) storage_bytes: u8,
    pub(crate) static_len: Option<usize>,
}

pub(crate) struct DirectCallMode<'a> {
    pub(crate) module: &'a mut dyn Module,
    pub(crate) self_function_id: FunctionId,
    pub(crate) self_clif_func_id: FuncId,
    pub(crate) imported_function_ids: HashMap<FunctionId, FuncId>,
    pub(crate) symbol_prefix: &'static str,
    pub(crate) force_far_nonself_calls: bool,
    /// A direct `if (receiver.can_*())` preflight is emitted before its then
    /// arm.  The proof lives only in the compiler while lowering that arm;
    /// it is never materialized as an ABI value or a runtime helper object.
    typed_collection_guard_capture: Option<TypedCollectionGuardCapture>,
    typed_collection_guard_proofs: Vec<TypedCollectionGuardProof>,
    /// AOT: view descriptors this function's object defines, by instance path.
    aot_view_descriptors: HashMap<String, cranelift_codegen::ir::GlobalValue>,
    aot_view_descriptor_data: HashMap<String, cranelift_module::DataId>,
    /// AOT: this function's writable copies of string literal bytes, by literal id.
    aot_literal_bytes: HashMap<i32, cranelift_codegen::ir::GlobalValue>,
    /// The address words a call returned with each array value it returned.
    returned_array_words: HashMap<Value, ArrayViewWords>,
    /// The caller's `ArrayReturnRecord` when this function returns an array.
    array_return_record: Option<Value>,
    backend_mode: SharedCompileBackendMode,
    /// Integer ranges proven over this function's HIR and over every body
    /// inlined into it, keyed by node identity.
    range_facts: RangeFacts,
    /// Bodies that may replace a direct call, and the expansions in progress.
    inline: Option<InlineState<'a>>,
}

struct InlineState<'a> {
    bodies: &'a InlineBodies,
    next_variable: &'a Cell<u32>,
    native_pointer_type: Type,
    frames: Vec<InlineFrame>,
    remaining_auto_weight: usize,
    /// Every function whose body this function now contains.
    expanded: BTreeSet<FunctionId>,
}

/// An expansion in progress: where its `return` statements go.
#[derive(Clone, Copy)]
struct InlineFrame {
    function_id: FunctionId,
    exit_block: cranelift_codegen::ir::Block,
    result: Option<Variable>,
}

pub(crate) enum InternalCallMode<'a> {
    Direct(DirectCallMode<'a>),
}

#[derive(Clone)]
struct TypedCollectionGuardCapture {
    target: String,
    args: Vec<SimpleExpr>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TypedCollectionGuardAction {
    PoolPush,
    PoolRemove,
    StablePoolInsert,
    StablePoolRemove,
    MapPut,
    MapGet,
    MapRemove,
    SetAdd,
    SetRemove,
    QueuePush,
    QueuePop,
    QueuePeek,
    RingBufferPush,
    RingBufferPop,
    RingBufferPeek,
    PriorityQueuePush,
    PriorityQueuePop,
    PriorityQueuePeek,
    GridAccess,
    BitsetAccess,
}

#[derive(Clone, Copy)]
enum TypedCollectionGuardState {
    Pool {
        count: Value,
        index: Option<Value>,
    },
    StablePool {
        count: Value,
        index_or_first_free: Value,
    },
    Keyed {
        count: Value,
        existing: Value,
        first_free: Value,
    },
    Circular {
        count: Value,
        head: Value,
        physical: Option<Value>,
    },
    PriorityQueue {
        count: Value,
        next_order: Option<Value>,
    },
    Indexed {
        index: Value,
    },
}

#[derive(Clone)]
struct TypedCollectionGuardProof {
    action: TypedCollectionGuardAction,
    receiver: SimpleExpr,
    key_args: Vec<SimpleExpr>,
    state: TypedCollectionGuardState,
}

impl InternalCallMode<'_> {
    /// AOT: defines `path`'s descriptor once in this function's object (private
    /// linkage; every object that needs it keeps its own immutable copy).
    fn aot_view_descriptor(
        &mut self,
        func: &mut cranelift_codegen::ir::Function,
        path: &str,
        plans: &BTreeMap<String, ViewDescriptorPlan>,
    ) -> Result<cranelift_codegen::ir::GlobalValue, String> {
        let Self::Direct(mode) = self;
        if let Some(global) = mode.aot_view_descriptors.get(path) {
            return Ok(*global);
        }
        let data_id = aot_view_descriptor_data(mode, path, plans, 0)?;
        let global = mode.module.declare_data_in_func(data_id, func);
        mode.aot_view_descriptors.insert(path.to_string(), global);
        Ok(global)
    }

    /// Address of a writable copy of a string literal's bytes, so a literal
    /// argument needs no runtime lookup. JIT: the runtime's process-lifetime
    /// copy. AOT: a private data object in this function's object.
    fn literal_bytes_address(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        value: &str,
    ) -> Result<Value, String> {
        let Self::Direct(mode) = self;
        let id = hash_string_literal(value);
        if mode.backend_mode == SharedCompileBackendMode::JitDirect {
            let address = stasis_dynload::literal_bytes_address(id, value);
            return Ok(builder.ins().iconst(types::I64, address as i64));
        }
        let global = match mode.aot_literal_bytes.get(&id) {
            Some(global) => *global,
            None => {
                let name = format!(
                    "stasis_literal_bytes_{}_{:08x}",
                    mode.self_function_id, id as u32
                );
                let data_id = mode
                    .module
                    .declare_data(&name, Linkage::Local, true, false)
                    .map_err(|error| format!("failed to declare literal bytes: {error}"))?;
                let len = i32::try_from(value.len())
                    .map_err(|_| "string literal is too long to pass by address".to_string())?;
                let char_len = i32::try_from(value.chars().count())
                    .map_err(|_| "string literal is too long to pass by address".to_string())?;
                let mut bytes = Vec::with_capacity(value.len() + 9);
                bytes.extend(len.to_le_bytes());
                bytes.extend(char_len.to_le_bytes());
                bytes.extend(value.as_bytes());
                bytes.push(0);
                let mut description = cranelift_module::DataDescription::new();
                description.set_align(4);
                description.define(bytes.into_boxed_slice());
                mode.module
                    .define_data(data_id, &description)
                    .map_err(|error| format!("failed to define literal bytes: {error}"))?;
                let global = mode.module.declare_data_in_func(data_id, builder.func);
                mode.aot_literal_bytes.insert(id, global);
                global
            }
        };
        Ok(builder.ins().global_value(types::I64, global))
    }

    fn array_return_record(&self) -> Option<Value> {
        let Self::Direct(mode) = self;
        mode.array_return_record
    }

    fn record_array_words(&mut self, value: Value, words: ArrayViewWords) {
        let Self::Direct(mode) = self;
        mode.returned_array_words.insert(value, words);
    }

    fn returned_array_words(&self, value: Value) -> Option<ArrayViewWords> {
        let Self::Direct(mode) = self;
        mode.returned_array_words.get(&value).copied()
    }

    fn range_facts(&self) -> &RangeFacts {
        match self {
            Self::Direct(mode) => &mode.range_facts,
        }
    }

    /// The innermost inline expansion being emitted, if any.
    fn inline_frame(&self) -> Option<InlineFrame> {
        let Self::Direct(mode) = self;
        mode.inline.as_ref()?.frames.last().copied()
    }

    fn begin_typed_collection_guard_capture(&mut self, target: &str, args: &[SimpleExpr]) {
        let InternalCallMode::Direct(mode) = self;
        mode.typed_collection_guard_capture = Some(TypedCollectionGuardCapture {
            target: target.to_string(),
            args: args.to_vec(),
        });
    }

    fn clear_typed_collection_guard(&mut self) {
        let InternalCallMode::Direct(mode) = self;
        mode.typed_collection_guard_capture = None;
        mode.typed_collection_guard_proofs.clear();
    }

    fn capture_typed_collection_guard_proof(
        &mut self,
        can_target: &str,
        action: TypedCollectionGuardAction,
        args: &[SimpleExpr],
        state: TypedCollectionGuardState,
    ) {
        let InternalCallMode::Direct(mode) = self;
        let Some(capture) = mode.typed_collection_guard_capture.as_ref() else {
            return;
        };
        if capture.target != can_target || capture.args != args {
            return;
        }
        let Some(receiver) = args.first().cloned() else {
            return;
        };
        let key_args = args.iter().skip(1).cloned().collect();
        mode.typed_collection_guard_proofs
            .push(TypedCollectionGuardProof {
                action,
                receiver,
                key_args,
                state,
            });
        mode.typed_collection_guard_capture = None;
    }

    fn take_typed_collection_guard_proof(
        &mut self,
        action: TypedCollectionGuardAction,
        args: &[SimpleExpr],
    ) -> Option<TypedCollectionGuardProof> {
        let InternalCallMode::Direct(mode) = self;
        let key_indices: &[usize] = match action {
            TypedCollectionGuardAction::PoolRemove
            | TypedCollectionGuardAction::StablePoolRemove
            | TypedCollectionGuardAction::MapPut
            | TypedCollectionGuardAction::MapGet
            | TypedCollectionGuardAction::MapRemove
            | TypedCollectionGuardAction::SetAdd
            | TypedCollectionGuardAction::SetRemove
            | TypedCollectionGuardAction::QueuePeek
            | TypedCollectionGuardAction::RingBufferPeek
            | TypedCollectionGuardAction::BitsetAccess => &[1],
            TypedCollectionGuardAction::GridAccess => &[1, 2],
            TypedCollectionGuardAction::PoolPush
            | TypedCollectionGuardAction::StablePoolInsert
            | TypedCollectionGuardAction::QueuePush
            | TypedCollectionGuardAction::QueuePop
            | TypedCollectionGuardAction::RingBufferPush
            | TypedCollectionGuardAction::RingBufferPop
            | TypedCollectionGuardAction::PriorityQueuePush
            | TypedCollectionGuardAction::PriorityQueuePop
            | TypedCollectionGuardAction::PriorityQueuePeek => &[],
        };
        let action_key_args = key_indices
            .iter()
            .map(|index| args.get(*index).cloned())
            .collect::<Option<Vec<_>>>()?;
        let receiver = args.first().cloned()?;
        let index = mode
            .typed_collection_guard_proofs
            .iter()
            .rposition(|proof| {
                proof.action == action
                    && proof.receiver == receiver
                    && proof.key_args == action_key_args
            })?;
        Some(mode.typed_collection_guard_proofs.remove(index))
    }

    fn take_typed_collection_guard_state(
        &mut self,
        action: TypedCollectionGuardAction,
        args: &[SimpleExpr],
    ) -> Option<TypedCollectionGuardState> {
        self.take_typed_collection_guard_proof(action, args)
            .map(|proof| proof.state)
    }

    fn typed_collection_guard_proofs(&self) -> Vec<TypedCollectionGuardProof> {
        let InternalCallMode::Direct(mode) = self;
        mode.typed_collection_guard_proofs.clone()
    }

    fn restore_typed_collection_guard_proofs(&mut self, proofs: Vec<TypedCollectionGuardProof>) {
        let InternalCallMode::Direct(mode) = self;
        mode.typed_collection_guard_capture = None;
        mode.typed_collection_guard_proofs = proofs;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SharedCompileBackendMode {
    JitDirect,
    AotDirect,
}

#[derive(Clone, Copy)]
pub(crate) enum RuntimeHelperLinkage<'a> {
    Imported,
    LocalTrampolines(&'a BTreeMap<String, usize>),
}

fn emit_direct_call_for_signature(
    builder: &mut FunctionBuilder<'_>,
    mode: &mut DirectCallMode<'_>,
    signature: &CallSignature,
    arg_values: &[Value],
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> Result<Option<Value>, String> {
    if signature.extern_symbol.is_some() {
        return Err("direct call emission requested for extern signature".to_string());
    }
    let function_id = signature
        .function_id
        .ok_or_else(|| "direct call emission requested for missing function id".to_string())?;

    let callee_func_id = if function_id == mode.self_function_id {
        mode.self_clif_func_id
    } else if let Some(existing) = mode.imported_function_ids.get(&function_id).copied() {
        existing
    } else {
        let symbol = format!("{}{function_id}", mode.symbol_prefix);
        let mut import_signature = mode.module.make_signature();
        for param_type in &signature.params {
            append_abi_params_for_type_id(
                &mut import_signature.params,
                *param_type,
                type_table,
                named_struct_field_types,
            )?;
        }
        append_abi_returns_for_type_id(&mut import_signature, signature.return_type, type_table)?;
        let func_id = mode
            .module
            .declare_function(&symbol, Linkage::Import, &import_signature)
            .map_err(|error| format!("failed to declare AOT import {symbol}: {error}"))?;
        mode.imported_function_ids.insert(function_id, func_id);
        func_id
    };

    let func_ref = mode
        .module
        .declare_func_in_func(callee_func_id, builder.func);
    if mode.force_far_nonself_calls && function_id != mode.self_function_id {
        builder.func.dfg.ext_funcs[func_ref].colocated = false;
    }
    let record = is_address_array_type(signature.return_type, type_table).then(|| {
        let slot = builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            ArrayReturnRecord::BYTES,
            3,
        ));
        builder.ins().stack_addr(types::I64, slot, 0)
    });
    let call = match record {
        Some(record) => {
            let mut args = arg_values.to_vec();
            args.push(record);
            builder.ins().call(func_ref, &args)
        }
        None => builder.ins().call(func_ref, arg_values),
    };
    if signature.return_type == TYPE_ID_VOID {
        Ok(None)
    } else {
        let value = builder
            .inst_results(call)
            .first()
            .copied()
            .ok_or_else(|| "direct call expected value result but produced none".to_string())?;
        if let Some(record) = record {
            let words = ArrayReturnRecord::load(builder, record);
            mode.returned_array_words.insert(value, words);
        }
        Ok(Some(value))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ValueBinding {
    pub(crate) value: Value,
    pub(crate) type_id: TypeId,
}

#[derive(Clone, Copy)]
pub(crate) struct StructViewValue {
    pub(crate) type_id: TypeId,
    pub(crate) base: Value,
    pub(crate) index: Value,
    pub(crate) len: Value,
    pub(crate) len_non_negative: bool,
    pub(crate) storage_kind: StructViewStorageKind,
    pub(crate) bounds_proven: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StructViewStorageKind {
    Dynamic,
    Aos,
    Soa,
}

#[derive(Clone, Copy)]
pub(crate) struct LocalBinding {
    pub(crate) var: Variable,
    pub(crate) type_id: TypeId,
    pub(crate) struct_view: Option<StructViewBinding>,
    pub(crate) owned_fixed: Option<OwnedFixedArrayBinding>,
    /// A numeric array reached by address. `var` still holds its name hash,
    /// which only host externs use.
    pub(crate) array_view: Option<ArrayViewBinding>,
    pub(crate) proven_index_upper: Option<usize>,
}

/// The address and element count of an array held in a local, and the
/// addresses of its `.length` and `.char_length` cells.
#[derive(Clone, Copy)]
pub(crate) struct ArrayViewBinding {
    pub(crate) data_var: Variable,
    pub(crate) len_var: Variable,
    pub(crate) length_var: Variable,
    pub(crate) char_length_var: Variable,
}

/// The words a caller passes for an address array after its hash.
#[derive(Clone, Copy)]
pub(crate) struct ArrayViewWords {
    pub(crate) data: Value,
    pub(crate) len: Value,
    pub(crate) length: Value,
    pub(crate) char_length: Value,
}

impl ArrayViewWords {
    fn values(self) -> [Value; 4] {
        [self.data, self.len, self.length, self.char_length]
    }
}

/// Guest ABI words of an address array:
/// `{hash: i32, data: i64, len: i32, length: i64, char_length: i64}`.
/// `len` is the array's `max_length`. `length` and `char_length` are the
/// addresses of the array's `.length` and `.char_length` cells, so reading or
/// setting them is one load or store.
pub(crate) const ARRAY_VIEW_ABI_WORDS: usize = 5;

/// A string literal's copy holds `.length` and `.char_length` (two `i32`)
/// before its bytes.
pub(crate) const LITERAL_HEADER_BYTES: i64 = 8;

fn declare_array_view_binding(
    builder: &mut FunctionBuilder<'_>,
    next_variable: &Cell<u32>,
    words: ArrayViewWords,
    type_table: &TypeTable,
) -> Result<ArrayViewBinding, String> {
    Ok(ArrayViewBinding {
        data_var: declare_new_pointer_variable(builder, next_variable, words.data)?,
        len_var: declare_new_variable(builder, next_variable, words.len, TYPE_ID_I32, type_table)?,
        length_var: declare_new_pointer_variable(builder, next_variable, words.length)?,
        char_length_var: declare_new_pointer_variable(builder, next_variable, words.char_length)?,
    })
}

fn define_array_view_binding(
    builder: &mut FunctionBuilder<'_>,
    view: ArrayViewBinding,
    words: ArrayViewWords,
) {
    builder.def_var(view.data_var, words.data);
    builder.def_var(view.len_var, words.len);
    builder.def_var(view.length_var, words.length);
    builder.def_var(view.char_length_var, words.char_length);
}

fn use_array_view_words(
    builder: &mut FunctionBuilder<'_>,
    view: ArrayViewBinding,
) -> ArrayViewWords {
    ArrayViewWords {
        data: builder.use_var(view.data_var),
        len: builder.use_var(view.len_var),
        length: builder.use_var(view.length_var),
        char_length: builder.use_var(view.char_length_var),
    }
}

/// The address of an array view's `.length` or `.char_length` cell.
fn array_view_meta_cell(
    builder: &mut FunctionBuilder<'_>,
    view: ArrayViewBinding,
    kind: CollectionMetaKind,
) -> Option<Value> {
    match kind {
        CollectionMetaKind::Length => Some(builder.use_var(view.length_var)),
        CollectionMetaKind::CharLength => Some(builder.use_var(view.char_length_var)),
        CollectionMetaKind::MaxLength => None,
    }
}

/// Arrays compiled code reaches by address: `T[]` and `T[N]` of bytes or of
/// 4- or 8-byte numbers, and `ascii`/`utf8` text, which shares the `u8[]` ABI
/// because text is accepted where a `u8[]` is expected.
pub(crate) fn is_address_array_type(type_id: TypeId, type_table: &TypeTable) -> bool {
    let Some(info) = type_table.type_info(type_id) else {
        return false;
    };
    match info.category {
        TypeCategory::AsciiFixed
        | TypeCategory::AsciiView
        | TypeCategory::Utf8Fixed
        | TypeCategory::Utf8View => true,
        TypeCategory::ArrayView | TypeCategory::ArrayFixed => {
            match type_table.indexed_element_type_id(type_id) {
                Some(TYPE_ID_I32 | TYPE_ID_BOOL | TYPE_ID_U32 | TYPE_ID_F32 | TYPE_ID_F64) => true,
                Some(element) => {
                    matches!(type_table.unsigned_integer_bits(element), Some(8 | 16))
                        || type_table.is_enum(element)
                }
                None => false,
            }
        }
        _ => false,
    }
}

/// Bytes one element of an address array occupies. Text is always bytes,
/// whatever element type the table resolves for it.
fn address_array_element_bytes(type_id: TypeId, type_table: &TypeTable) -> u8 {
    let text = type_table.type_info(type_id).is_some_and(|info| {
        matches!(
            info.category,
            TypeCategory::AsciiFixed
                | TypeCategory::AsciiView
                | TypeCategory::Utf8Fixed
                | TypeCategory::Utf8View
        )
    });
    if text {
        return 1;
    }
    match type_table.indexed_element_type_id(type_id) {
        Some(TYPE_ID_F64) => 8,
        Some(element) if type_table.unsigned_integer_bits(element) == Some(8) => 1,
        Some(element) if type_table.unsigned_integer_bits(element) == Some(16) => 2,
        _ => 4,
    }
}

/// Adds an array argument's address words. A host extern takes only the hash,
/// so an argument with no address is an error only for a guest callee: the
/// caller checks `unaddressable` once it knows the callee.
fn push_array_argument_words(
    builder: &mut FunctionBuilder<'_>,
    words: Result<ArrayViewWords, String>,
    arg_values: &mut Vec<Value>,
    unaddressable: &mut Option<String>,
) {
    let words = words.unwrap_or_else(|error| {
        unaddressable.get_or_insert(error);
        let null = builder.ins().iconst(types::I64, 0);
        ArrayViewWords {
            data: null,
            len: builder.ins().iconst(types::I32, 0),
            length: null,
            char_length: null,
        }
    });
    arg_values.extend(words.values());
}

/// The words of the array a call argument or initializer names. A string
/// literal, a local array and a global with direct storage give them without a
/// lookup; any other array expression is a compile error.
#[allow(clippy::too_many_arguments)]
fn emit_array_view_words(
    builder: &mut FunctionBuilder<'_>,
    expression: &SimpleExpr,
    array_type: TypeId,
    handle: Value,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    constant_values: &ConstantValueMap,
    type_table: &TypeTable,
) -> Result<ArrayViewWords, String> {
    let literal = match expression {
        SimpleExpr::StringLiteral(value)
        | SimpleExpr::ResolvedConstant {
            value: ResolvedConstantValue::String(value),
            ..
        } => Some(value),
        SimpleExpr::Identifier(name) if !values_by_name.contains_key(name) => {
            match constant_values.get(name) {
                Some(ConstantValue::String { value, .. }) => Some(value),
                _ => None,
            }
        }
        _ => None,
    };
    if let Some(value) = literal {
        // The literal's copy starts with its `.length` and `.char_length`.
        let header = internal_calls.literal_bytes_address(builder, value)?;
        let len = i32::try_from(value.len())
            .map_err(|_| "string literal is too long to pass by address".to_string())?;
        return Ok(ArrayViewWords {
            data: builder.ins().iadd_imm(header, LITERAL_HEADER_BYTES),
            len: builder.ins().iconst(types::I32, i64::from(len)),
            length: header,
            char_length: builder.ins().iadd_imm(header, 4),
        });
    }
    if let SimpleExpr::Identifier(name) = expression {
        if let Some(local) = values_by_name.get(name) {
            if let Some(view) = local.array_view {
                return Ok(use_array_view_words(builder, view));
            }
        } else if let Some(direct_storage) = runtime_call_refs.direct_storage.as_ref() {
            if let Some(direct) = direct_storage
                .arrays
                .get(&(name.clone(), String::new()))
                .copied()
                .filter(|direct| {
                    direct.storage_bytes == address_array_element_bytes(array_type, type_table)
                })
            {
                let data = emit_direct_slot_data_ptr(builder, direct.slot);
                // Text storage may hold more bytes than its `max_length`, so a
                // byte array's bound is its declared length.
                let static_len = if direct.storage_bytes == 1 {
                    type_table
                        .fixed_collection_len(array_type)
                        .and_then(|len| usize::try_from(len).ok())
                } else {
                    direct.static_len
                };
                let len = match static_len.and_then(|len| i32::try_from(len).ok()) {
                    Some(len) => builder.ins().iconst(types::I32, i64::from(len)),
                    None => {
                        let slot = emit_direct_slot_address(builder, direct.slot);
                        let len = builder.ins().load(
                            types::I64,
                            MemFlags::new(),
                            slot,
                            stasis_dynload::JitStorageSlot::LEN_OFFSET,
                        );
                        builder.ins().ireduce(types::I32, len)
                    }
                };
                let cell = |builder: &mut FunctionBuilder<'_>, suffix: &str| {
                    direct_storage
                        .scalars
                        .get(&format!("{name}.{suffix}"))
                        .map(|slot| emit_direct_slot_data_ptr(builder, *slot))
                };
                let length = cell(builder, "length").ok_or_else(|| {
                    format!("array '{name}' has no '.length' storage to pass by address")
                })?;
                // Only `utf8` text counts characters apart from bytes.
                let char_length = cell(builder, "char_length").unwrap_or(length);
                return Ok(ArrayViewWords {
                    data,
                    len,
                    length,
                    char_length,
                });
            }
        }
    }
    if let Some(words) = internal_calls.returned_array_words(handle) {
        return Ok(words);
    }
    Err(format!(
        "array expression {expression:?} cannot be passed by address; pass a named array or a string literal"
    ))
}

/// The address of element `index` of a local address array, after its bounds check.
fn emit_array_view_element_address(
    builder: &mut FunctionBuilder<'_>,
    view: ArrayViewBinding,
    array_type: TypeId,
    index: Value,
    type_table: &TypeTable,
) -> Value {
    let data = builder.use_var(view.data_var);
    let len = builder.use_var(view.len_var);
    emit_array_bounds_trap(builder, index, len, false);
    let index = builder.ins().uextend(types::I64, index);
    let offset = match address_array_element_bytes(array_type, type_table) {
        1 => index,
        2 => builder.ins().ishl_imm(index, 1),
        8 => builder.ins().ishl_imm(index, 3),
        _ => builder.ins().ishl_imm(index, 2),
    };
    builder.ins().iadd(data, offset)
}

/// Stores one element of a local array: at its address when the array is
/// reached by address, otherwise through the runtime by name hash.
fn emit_local_array_element_store(
    builder: &mut FunctionBuilder<'_>,
    element_address: Option<Value>,
    element_bytes: u8,
    store: FuncRef,
    handle_args: &[Value],
) {
    match element_address {
        Some(address) => {
            let value = handle_args[handle_args.len() - 1];
            if element_bytes == 1 {
                builder.ins().istore8(MemFlags::new(), value, address, 0);
            } else if element_bytes == 2 {
                builder.ins().istore16(MemFlags::new(), value, address, 0);
            } else {
                builder.ins().store(MemFlags::new(), value, address, 0);
            }
        }
        None => {
            builder.ins().call(store, handle_args);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct OwnedFixedArrayBinding {
    pub(crate) slot: StackSlot,
    pub(crate) element_type: TypeId,
    pub(crate) len: i32,
    pub(crate) stride: i32,
    pub(crate) pointer_type: Type,
}

#[derive(Clone, Copy)]
pub(crate) struct StructViewBinding {
    pub(crate) index_var: Variable,
    pub(crate) len_var: Variable,
    pub(crate) len_non_negative: bool,
    pub(crate) storage_kind: StructViewStorageKind,
    pub(crate) bounds_proven: bool,
}

/// Float built-ins that lower to a single machine instruction: the operand
/// lane and the argument count. `f32_sqrt` predates this table.
fn float_instruction_intrinsic(target: &str) -> Option<(TypeId, usize)> {
    match target {
        "f32_abs" | "f32_floor" | "f32_ceil" => Some((TYPE_ID_F32, 1)),
        "f64_abs" | "f64_sqrt" | "f64_floor" | "f64_ceil" => Some((TYPE_ID_F64, 1)),
        "f32_min" | "f32_max" => Some((TYPE_ID_F32, 2)),
        "f64_min" | "f64_max" => Some((TYPE_ID_F64, 2)),
        _ => None,
    }
}

/// Compile-time names the range pass may read: i32 constants and the fixed
/// `max_length` of a statically named collection.
fn range_named_value(
    name: &str,
    collection_infos: &CollectionInfoMap,
    constant_values: &ConstantValueMap,
) -> Option<i64> {
    if let Some(collection) = name.strip_suffix(".max_length") {
        return collection_infos
            .get(collection)
            .map(|info| i64::from(info.len));
    }
    match constant_values.get(name) {
        // Only i32 constants: arithmetic is followed in i32.
        Some(ConstantValue::I32 { value, type_id }) if *type_id == TYPE_ID_I32 => {
            Some(i64::from(*value))
        }
        _ => None,
    }
}

/// Binds a function's parameters to their ABI values: the entry block's
/// parameters for the function being emitted, or the argument values at a call
/// site whose callee is expanded in place.
#[allow(clippy::too_many_arguments)]
fn bind_parameters(
    builder: &mut FunctionBuilder<'_>,
    function_name: &str,
    param_names: &[String],
    params: &[TypeId],
    abi_values: &[Value],
    storage_kinds: &[ParameterStorageKind],
    next_variable: &Cell<u32>,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> Result<BTreeMap<String, LocalBinding>, String> {
    if param_names.len() != params.len() {
        return Err(format!(
            "parameter metadata mismatch for function '{}' ({} names, {} types)",
            function_name,
            param_names.len(),
            params.len()
        ));
    }
    let mut values_by_name: BTreeMap<String, LocalBinding> = BTreeMap::new();
    let mut cursor = 0usize;
    let next_value = |cursor: &mut usize, what: &str| {
        let value = abi_values.get(*cursor).copied().ok_or_else(|| {
            format!("missing {what} parameter {cursor} for function '{function_name}'")
        });
        *cursor += 1;
        value
    };
    for (index, name) in param_names.iter().enumerate() {
        let param_type = params[index];
        let (variable, struct_view) = if is_struct_view_type(param_type, named_struct_field_types) {
            let base_value = next_value(&mut cursor, "struct view base")?;
            let index_value = next_value(&mut cursor, "struct view index")?;
            let len_value = next_value(&mut cursor, "struct view len")?;
            let base_var = declare_new_pointer_variable(builder, next_variable, base_value)?;
            let index_var =
                declare_new_variable(builder, next_variable, index_value, TYPE_ID_I32, type_table)?;
            let len_var =
                declare_new_variable(builder, next_variable, len_value, TYPE_ID_I32, type_table)?;
            (
                base_var,
                Some(StructViewBinding {
                    index_var,
                    len_var,
                    storage_kind: storage_kinds.get(index).map_or(
                        StructViewStorageKind::Dynamic,
                        |kind| match kind {
                            ParameterStorageKind::Dynamic => StructViewStorageKind::Dynamic,
                            ParameterStorageKind::Aos => StructViewStorageKind::Aos,
                            ParameterStorageKind::Soa => StructViewStorageKind::Soa,
                        },
                    ),
                    len_non_negative: false,
                    bounds_proven: false,
                }),
            )
        } else {
            let value = next_value(&mut cursor, "block")?;
            let variable =
                if struct_collection_element(param_type, type_table, named_struct_field_types)
                    .is_some()
                {
                    declare_new_pointer_variable(builder, next_variable, value)?
                } else {
                    declare_new_variable(builder, next_variable, value, param_type, type_table)?
                };
            (variable, None)
        };
        let array_view = if is_address_array_type(param_type, type_table) {
            let words = ArrayViewWords {
                data: next_value(&mut cursor, "array data")?,
                len: next_value(&mut cursor, "array max length")?,
                length: next_value(&mut cursor, "array length cell")?,
                char_length: next_value(&mut cursor, "array char length cell")?,
            };
            Some(declare_array_view_binding(
                builder,
                next_variable,
                words,
                type_table,
            )?)
        } else {
            None
        };
        if values_by_name.contains_key(name) {
            return Err(format!("parameter '{}' shadows existing variable", name));
        }
        values_by_name.insert(
            name.clone(),
            LocalBinding {
                var: variable,
                type_id: param_type,
                struct_view,
                owned_fixed: None,
                array_view,
                proven_index_upper: None,
            },
        );
    }
    if cursor != abi_values.len() {
        return Err(format!(
            "block parameter count mismatch for function '{}' (consumed {}, found {})",
            function_name,
            cursor,
            abi_values.len()
        ));
    }
    Ok(values_by_name)
}

/// Expands the callee's body at the call site when it is an inline body this
/// function may absorb. Returns `None` when the call must stay a call.
///
/// Arguments are already evaluated, in order, exactly as for a call. The body
/// runs with its own names: parameters bound to those values, and a `return`
/// stores the result and jumps to the block after the expansion.
#[allow(clippy::too_many_arguments)]
fn try_emit_inlined_call(
    builder: &mut FunctionBuilder<'_>,
    signature: &CallSignature,
    arg_values: &[Value],
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> Result<Option<Option<Value>>, String> {
    let Some(function_id) = signature.function_id else {
        return Ok(None);
    };
    let InternalCallMode::Direct(mode) = internal_calls;
    let caller_id = mode.self_function_id;
    let Some(inline) = mode.inline.as_mut() else {
        return Ok(None);
    };
    let bodies = inline.bodies;
    let Some(body) = bodies.get(&function_id) else {
        return Ok(None);
    };
    let recursive = function_id == caller_id
        || inline
            .frames
            .iter()
            .any(|frame| frame.function_id == function_id);
    if recursive {
        if body.requested {
            return Err(format!(
                "@inline function '{}' cannot be expanded inside itself",
                body.name
            ));
        }
        return Ok(None);
    }
    // An inline frame holds one result value, not an array's address words.
    if is_address_array_type(signature.return_type, type_table) {
        if body.requested {
            return Err(format!(
                "@inline function '{}' returns an array and cannot be expanded",
                body.name
            ));
        }
        return Ok(None);
    }
    if !body.requested {
        if inline.frames.len() >= INLINE_AUTO_DEPTH || body.weight > inline.remaining_auto_weight {
            return Ok(None);
        }
        inline.remaining_auto_weight -= body.weight;
    }
    let next_variable = inline.next_variable;
    let native_pointer_type = inline.native_pointer_type;
    if inline.expanded.insert(function_id) {
        mode.range_facts.extend(RangeFacts::analyze(
            &body.statements,
            body.param_names
                .iter()
                .map(String::as_str)
                .zip(body.params.iter().copied()),
            &|name| range_named_value(name, collection_infos, constant_values),
        ));
    }

    let mut values_by_name = bind_parameters(
        builder,
        &body.name,
        &body.param_names,
        &body.params,
        arg_values,
        &body.parameter_storage_kinds,
        next_variable,
        type_table,
        named_struct_field_types,
    )?;
    let exit_block = builder.create_block();
    let result = if body.return_type == TYPE_ID_VOID {
        None
    } else {
        let variable = next_variable_index(next_variable)?;
        builder.declare_var(
            variable,
            clif_type_for_type_id(body.return_type, type_table)?,
        );
        Some(variable)
    };

    // Collection preflight proofs are matched by source spelling, and the
    // body's names are not the caller's: the body starts with none and the
    // caller's come back afterwards, as they do across a call.
    let caller_guard_capture = mode.typed_collection_guard_capture.take();
    let caller_guard_proofs = std::mem::take(&mut mode.typed_collection_guard_proofs);
    mode.inline
        .as_mut()
        .expect("inline state was checked above")
        .frames
        .push(InlineFrame {
            function_id,
            exit_block,
            result,
        });
    let terminated = emit_simple_statements(
        builder,
        &body.statements,
        None,
        None,
        caller_id,
        &mut values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        native_pointer_type,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        &ForeachBindingMap::new(),
        None,
        body.return_type,
        next_variable,
    )?;
    let InternalCallMode::Direct(mode) = internal_calls;
    mode.inline
        .as_mut()
        .expect("inline state outlives its expansions")
        .frames
        .pop();
    mode.typed_collection_guard_capture = caller_guard_capture;
    mode.typed_collection_guard_proofs = caller_guard_proofs;

    if !terminated {
        if body.return_type != TYPE_ID_VOID {
            return Err(format!(
                "non-void function '{}' must end with a return statement",
                body.name
            ));
        }
        builder.ins().jump(exit_block, &[]);
    }
    builder.switch_to_block(exit_block);
    builder.seal_block(exit_block);
    Ok(Some(result.map(|variable| builder.use_var(variable))))
}

pub(crate) fn compile_function_with_module<M, T, BeforeStatement, OnFunctionBuilt, Finalize>(
    mut module: M,
    meta: &FunctionMeta,
    hir: &FunctionHIR,
    symbol: &str,
    runtime_helper_linkage: RuntimeHelperLinkage<'_>,
    backend_mode: SharedCompileBackendMode,
    call_signatures: &CallSignatureMap,
    type_table: &mut TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    data_flow_summary: Option<&FunctionDataFlowSummary>,
    inline_bodies: Option<&InlineBodies>,
    expanded_functions: Option<&mut BTreeSet<FunctionId>>,
    direct_storage: Option<&DirectStorageBindings>,
    defined_runtime_helper_trampolines: Option<&mut BTreeSet<String>>,
    debug_instrumentation: bool,
    profile_instrumentation: bool,
    mut before_statement: BeforeStatement,
    on_function_built: OnFunctionBuilt,
    finalize: Finalize,
) -> Result<T, String>
where
    M: Module,
    BeforeStatement: FnMut(&SimpleStmt) -> Result<(), String>,
    OnFunctionBuilt: FnOnce(&FunctionMeta, &cranelift_codegen::ir::Function),
    Finalize: FnOnce(M, FuncId, cranelift_codegen::Context) -> Result<T, String>,
{
    validate_owned_local_fixed_array_contract(hir, type_table)?;
    let native_pointer_type = module.target_config().pointer_type();
    let mut context = module.make_context();
    context.func.signature = module.make_signature();
    for param_type in &meta.params {
        append_abi_params_for_type_id(
            &mut context.func.signature.params,
            *param_type,
            type_table,
            named_struct_field_types,
        )?;
    }
    append_abi_returns_for_type_id(&mut context.func.signature, meta.return_type, type_table)
        .map_err(|_| {
            format!(
                "unsupported return type id {} for function {}",
                meta.return_type, meta.name
            )
        })?;

    let function_id = module
        .declare_function(symbol, Linkage::Export, &context.func.signature)
        .map_err(|error| format!("failed to declare function {symbol}: {error}"))?;
    // Debug builds report every source function's frames and statements, so
    // they keep every call a call.
    let inline_bodies = inline_bodies.filter(|_| !debug_instrumentation);
    let referenced_call_targets = collect_call_targets_with_inlined(&hir.statements, inline_bodies);
    let has_struct_view_param = meta
        .params
        .iter()
        .any(|type_id| is_struct_view_type(*type_id, named_struct_field_types));
    let uses_runtime_storage = backend_mode == SharedCompileBackendMode::JitDirect
        || !global_path_types.is_empty()
        || has_struct_view_param;
    let uses_collection_runtime = backend_mode == SharedCompileBackendMode::JitDirect
        || !collection_infos.is_empty()
        || has_struct_view_param;
    let runtime_call_imports = match backend_mode {
        SharedCompileBackendMode::JitDirect | SharedCompileBackendMode::AotDirect => {
            build_direct_runtime_call_import_ids(
                &mut module,
                function_id,
                runtime_helper_linkage,
                uses_runtime_storage,
                uses_collection_runtime,
                &referenced_call_targets,
                call_signatures,
                type_table,
                named_struct_field_types,
                debug_instrumentation,
                profile_instrumentation,
            )?
        }
    };

    let mut function_builder_context = FunctionBuilderContext::new();
    {
        let mut builder = FunctionBuilder::new(&mut context.func, &mut function_builder_context);
        let runtime_call_refs = build_runtime_call_refs(
            &mut module,
            &runtime_call_imports,
            builder.func,
            direct_storage,
        )?;
        let entry = builder.create_block();
        for param_type in &meta.params {
            if is_struct_view_type(*param_type, named_struct_field_types) {
                builder.append_block_param(entry, types::I64);
                builder.append_block_param(entry, types::I32);
                builder.append_block_param(entry, types::I32);
            } else if struct_collection_element(*param_type, type_table, named_struct_field_types)
                .is_some()
            {
                builder.append_block_param(entry, types::I64);
            } else if is_address_array_type(*param_type, type_table) {
                builder.append_block_param(entry, types::I32);
                builder.append_block_param(entry, types::I64);
                builder.append_block_param(entry, types::I32);
                builder.append_block_param(entry, types::I64);
                builder.append_block_param(entry, types::I64);
            } else {
                builder.append_block_param(entry, clif_type_for_type_id(*param_type, type_table)?);
            }
        }
        let array_return_record = is_address_array_type(meta.return_type, type_table)
            .then(|| builder.append_block_param(entry, types::I64));
        builder.switch_to_block(entry);
        builder.seal_block(entry);

        let next_variable = Cell::new(0u32);
        let mut block_params: Vec<Value> = builder.block_params(entry).to_vec();
        if array_return_record.is_some() {
            block_params.pop();
        }
        let own_storage_kinds = data_flow_summary
            .map(|summary| summary.parameter_storage_kinds.as_slice())
            .unwrap_or_default();
        let mut values_by_name = bind_parameters(
            &mut builder,
            &meta.name,
            &meta.param_names,
            &meta.params,
            &block_params,
            own_storage_kinds,
            &next_variable,
            type_table,
            named_struct_field_types,
        )?;

        let empty_foreach_bindings = ForeachBindingMap::new();
        let symbol_prefix = match backend_mode {
            SharedCompileBackendMode::JitDirect => "jit_fn_",
            SharedCompileBackendMode::AotDirect => "aot_fn_",
        };
        // Cranelift's JIT allocator maps functions independently, so no architecture's
        // range-limited direct-call relocation can assume that functions are colocated.
        let force_far_nonself_calls = backend_mode == SharedCompileBackendMode::JitDirect;
        let mut internal_calls = InternalCallMode::Direct(DirectCallMode {
            module: &mut module,
            self_function_id: meta.id,
            self_clif_func_id: function_id,
            imported_function_ids: HashMap::new(),
            symbol_prefix,
            force_far_nonself_calls,
            typed_collection_guard_capture: None,
            typed_collection_guard_proofs: Vec::new(),
            aot_view_descriptors: HashMap::new(),
            aot_view_descriptor_data: HashMap::new(),
            aot_literal_bytes: HashMap::new(),
            returned_array_words: HashMap::new(),
            array_return_record,
            backend_mode,
            range_facts: RangeFacts::analyze(
                &hir.statements,
                meta.param_names
                    .iter()
                    .map(String::as_str)
                    .zip(meta.params.iter().copied()),
                &|name| range_named_value(name, collection_infos, constant_values),
            ),
            inline: inline_bodies.map(|bodies| InlineState {
                bodies,
                next_variable: &next_variable,
                native_pointer_type,
                frames: Vec::new(),
                remaining_auto_weight: INLINE_AUTO_FUNCTION_BUDGET,
                expanded: BTreeSet::new(),
            }),
        });
        if let Some(debug) = runtime_call_refs.debug.as_ref() {
            if hir.debug_statements.len() != hir.statements.len() {
                return Err(format!(
                    "debug statement metadata mismatch for function '{}'",
                    meta.name
                ));
            }
            emit_debug_frame_boundary(&mut builder, debug.frame_enter, meta.id);
        }
        if let Some(profile) = runtime_call_refs.profile.as_ref() {
            emit_function_frame_boundary(&mut builder, profile.frame_enter, meta.id);
        }
        let mut terminated = false;
        for (index, statement) in hir.statements.iter().enumerate() {
            if terminated {
                break;
            }
            before_statement(statement)?;
            terminated = emit_simple_statements(
                &mut builder,
                std::slice::from_ref(statement),
                runtime_call_refs
                    .debug
                    .as_ref()
                    .map(|_| std::slice::from_ref(&hir.debug_statements[index])),
                runtime_call_refs.debug.as_ref(),
                meta.id,
                &mut values_by_name,
                &runtime_call_refs,
                &mut internal_calls,
                call_signatures,
                type_table,
                native_pointer_type,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                &empty_foreach_bindings,
                None,
                meta.return_type,
                &next_variable,
            )?;
        }
        if !terminated {
            if meta.return_type == TYPE_ID_VOID {
                if let Some(debug) = runtime_call_refs.debug.as_ref() {
                    emit_debug_frame_boundary(&mut builder, debug.frame_leave, meta.id);
                }
                if let Some(profile) = runtime_call_refs.profile.as_ref() {
                    emit_function_frame_boundary(&mut builder, profile.frame_leave, meta.id);
                }
                builder.ins().return_(&[]);
            } else {
                return Err(format!(
                    "non-void function '{}' must end with a return statement",
                    meta.name
                ));
            }
        }
        let InternalCallMode::Direct(mode) = internal_calls;
        if let (Some(expanded), Some(inline)) = (expanded_functions, mode.inline) {
            *expanded = inline.expanded;
        }
        builder.finalize();
    }
    reject_name_hash_lookups(
        &context.func,
        &runtime_call_imports,
        function_id,
        &meta.name,
    )?;

    define_referenced_runtime_helper_trampolines(
        &mut module,
        runtime_helper_linkage,
        &context.func,
        defined_runtime_helper_trampolines,
    )?;

    on_function_built(meta, &context.func);
    finalize(module, function_id, context)
}

/// Compiled code reaches every value by address. A call to a runtime helper
/// that finds storage by its name hash is a compile error, not a slow path.
fn reject_name_hash_lookups(
    func: &cranelift_codegen::ir::Function,
    imports: &RuntimeCallImportIds,
    self_id: FuncId,
    function_name: &str,
) -> Result<(), String> {
    let hashed = [
        (imports.global_i32_load, "stasis_jit_global_i32_load"),
        (imports.global_i32_store, "stasis_jit_global_i32_store"),
        (imports.global_f32_load, "stasis_jit_global_f32_load"),
        (imports.global_f32_store, "stasis_jit_global_f32_store"),
        (imports.global_f64_load, "stasis_jit_global_f64_load"),
        (imports.global_f64_store, "stasis_jit_global_f64_store"),
        (
            imports.global_i32_array_load,
            "stasis_jit_global_i32_array_load",
        ),
        (
            imports.global_i32_array_store,
            "stasis_jit_global_i32_array_store",
        ),
        (
            imports.global_i32_array_ptr,
            "stasis_jit_global_i32_array_ptr",
        ),
        (
            imports.global_f32_array_load,
            "stasis_jit_global_f32_array_load",
        ),
        (
            imports.global_f32_array_store,
            "stasis_jit_global_f32_array_store",
        ),
        (
            imports.global_f32_array_ptr,
            "stasis_jit_global_f32_array_ptr",
        ),
        (
            imports.global_f64_array_load,
            "stasis_jit_global_f64_array_load",
        ),
        (
            imports.global_f64_array_store,
            "stasis_jit_global_f64_array_store",
        ),
        (
            imports.global_f64_array_ptr,
            "stasis_jit_global_f64_array_ptr",
        ),
        (
            imports.collection_i32_load,
            "stasis_jit_collection_i32_load",
        ),
    ];
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            let cranelift_codegen::ir::InstructionData::Call { func_ref, .. } =
                func.dfg.insts[inst]
            else {
                continue;
            };
            let cranelift_codegen::ir::ExternalName::User(name) =
                &func.dfg.ext_funcs[func_ref].name
            else {
                continue;
            };
            let callee = &func.params.user_named_funcs()[*name];
            // Unused helpers alias the function itself, so a self call is not one.
            if let Some((_, helper)) = hashed.iter().find(|(id, _)| {
                *id != self_id && callee.namespace == 0 && callee.index == id.as_u32()
            }) {
                return Err(format!(
                    "function '{function_name}' would find storage by name hash ({helper}); every access must lower to an address"
                ));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CollectionMetaKind {
    Length = 1,
    MaxLength = 2,
    CharLength = 3,
}

pub(crate) fn collection_meta_kind_from_suffix(suffix: &str) -> Option<CollectionMetaKind> {
    match suffix {
        "length" => Some(CollectionMetaKind::Length),
        "max_length" => Some(CollectionMetaKind::MaxLength),
        "char_length" => Some(CollectionMetaKind::CharLength),
        // Alias: treat byte_length as length (read-only in source-level semantics for now).
        "byte_length" => Some(CollectionMetaKind::Length),
        _ => None,
    }
}

pub(crate) fn declare_runtime_helper(
    module: &mut impl Module,
    symbol: &str,
    signature: cranelift_codegen::ir::Signature,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    match linkage {
        RuntimeHelperLinkage::Imported => module
            .declare_function(symbol, Linkage::Import, &signature)
            .map_err(|error| format!("failed to declare JIT import {symbol}: {error}")),
        RuntimeHelperLinkage::LocalTrampolines(addresses) => {
            if !addresses.contains_key(symbol) {
                return Err(format!("missing runtime helper address for {symbol}"));
            }
            let local_symbol = format!("__stasis_runtime_helper_{symbol}");
            // Preemptible deliberately marks the helper as non-colocated. On AArch64,
            // Cranelift then emits an address load plus an indirect call instead of a
            // range-limited BL relocation. The helper is still defined in this private
            // JIT module; the linkage only controls the generated call sequence.
            module
                .declare_function(&local_symbol, Linkage::Preemptible, &signature)
                .map_err(|error| {
                    format!("failed to declare runtime helper trampoline {symbol}: {error}")
                })
        }
    }
}

fn define_referenced_runtime_helper_trampolines(
    module: &mut impl Module,
    linkage: RuntimeHelperLinkage<'_>,
    function: &cranelift_codegen::ir::Function,
    mut defined: Option<&mut BTreeSet<String>>,
) -> Result<(), String> {
    let RuntimeHelperLinkage::LocalTrampolines(addresses) = linkage else {
        return Ok(());
    };
    let mut referenced = BTreeSet::new();
    for block in function.layout.blocks() {
        for instruction in function.layout.block_insts(block) {
            let cranelift_codegen::ir::InstructionData::Call { func_ref, .. } =
                &function.dfg.insts[instruction]
            else {
                continue;
            };
            let cranelift_codegen::ir::ExternalName::User(name_ref) =
                &function.dfg.ext_funcs[*func_ref].name
            else {
                continue;
            };
            let name = &function.params.user_named_funcs()[*name_ref];
            if name.namespace == 0 {
                referenced.insert(FuncId::from_u32(name.index));
            }
        }
    }

    let mut trampolines = Vec::new();
    for func_id in referenced {
        let declaration = module.declarations().get_function_decl(func_id);
        let Some(symbol) = declaration
            .name
            .as_deref()
            .and_then(|name| name.strip_prefix("__stasis_runtime_helper_"))
        else {
            continue;
        };
        let address = addresses
            .get(symbol)
            .copied()
            .ok_or_else(|| format!("missing runtime helper address for {symbol}"))?;
        trampolines.push((
            func_id,
            symbol.to_string(),
            declaration.signature.clone(),
            address,
        ));
    }
    for (func_id, symbol, signature, address) in trampolines {
        if defined
            .as_deref_mut()
            .is_some_and(|defined| !defined.insert(symbol.clone()))
        {
            continue;
        }
        define_runtime_helper_trampoline(module, func_id, &symbol, signature, address)?;
    }
    Ok(())
}

fn define_runtime_helper_trampoline(
    module: &mut impl Module,
    func_id: FuncId,
    symbol: &str,
    signature: cranelift_codegen::ir::Signature,
    address: usize,
) -> Result<(), String> {
    let pointer_type = module.target_config().pointer_type();
    let pointer_bits = pointer_type.bits();
    if pointer_bits < usize::BITS && address > u32::MAX as usize {
        return Err(format!(
            "runtime helper address for {symbol} does not fit target pointer type"
        ));
    }
    let mut context = module.make_context();
    context.func.signature = signature.clone();
    let mut builder_context = FunctionBuilderContext::new();
    {
        let mut builder = FunctionBuilder::new(&mut context.func, &mut builder_context);
        let entry = builder.create_block();
        for param in &signature.params {
            builder.append_block_param(entry, param.value_type);
        }
        builder.switch_to_block(entry);
        builder.seal_block(entry);
        let args = builder.block_params(entry).to_vec();
        let address_value = builder.ins().iconst(pointer_type, address as i64);
        let signature_ref = builder.func.import_signature(signature);
        let call = builder
            .ins()
            .call_indirect(signature_ref, address_value, &args);
        let results = builder.inst_results(call).to_vec();
        builder.ins().return_(&results);
        builder.finalize();
    }
    module
        .define_function(func_id, &mut context)
        .map_err(|error| format!("failed to define runtime helper trampoline {symbol}: {error}"))?;
    module.clear_context(&mut context);
    #[cfg(test)]
    RUNTIME_HELPER_TRAMPOLINES_DEFINED.fetch_add(1, Ordering::SeqCst);
    Ok(())
}
pub(crate) fn declare_i32_call_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
    param_count: usize,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    for _ in 0..param_count {
        signature.params.push(AbiParam::new(types::I32));
    }
    signature.returns.push(AbiParam::new(types::I32));
    declare_runtime_helper(module, symbol, signature, linkage)
}

pub(crate) fn declare_direct_f32_unary_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::F32));
    signature.returns.push(AbiParam::new(types::F32));
    declare_runtime_helper(module, symbol, signature, linkage)
}

pub(crate) fn declare_void_call_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
    param_count: usize,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    for _ in 0..param_count {
        signature.params.push(AbiParam::new(types::I32));
    }
    declare_runtime_helper(module, symbol, signature, linkage)
}

fn declare_debug_value_i64_import(
    module: &mut impl Module,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I64));
    declare_runtime_helper(module, "stasis_jit_debug_value_i64", signature, linkage)
}

fn declare_debug_value_f64_import(
    module: &mut impl Module,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::F64));
    declare_runtime_helper(module, "stasis_jit_debug_value_f64", signature, linkage)
}

pub(crate) fn declare_f32_global_load_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::I32));
    signature.returns.push(AbiParam::new(types::F32));
    declare_runtime_helper(module, symbol, signature, linkage)
}

pub(crate) fn declare_f32_global_store_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::F32));
    declare_runtime_helper(module, symbol, signature, linkage)
}

pub(crate) fn declare_f64_global_load_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::I32));
    signature.returns.push(AbiParam::new(types::F64));
    declare_runtime_helper(module, symbol, signature, linkage)
}

pub(crate) fn declare_f64_global_store_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::F64));
    declare_runtime_helper(module, symbol, signature, linkage)
}

pub(crate) fn declare_i32_array_load_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.returns.push(AbiParam::new(types::I32));
    declare_runtime_helper(module, symbol, signature, linkage)
}

pub(crate) fn declare_i32_array_store_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    declare_runtime_helper(module, symbol, signature, linkage)
}

pub(crate) fn declare_i32_array_ptr_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.returns.push(AbiParam::new(types::I64));
    declare_runtime_helper(module, symbol, signature, linkage)
}

pub(crate) fn declare_f32_array_load_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.returns.push(AbiParam::new(types::F32));
    declare_runtime_helper(module, symbol, signature, linkage)
}

pub(crate) fn declare_f32_array_store_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::F32));
    declare_runtime_helper(module, symbol, signature, linkage)
}

pub(crate) fn declare_f32_array_ptr_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.returns.push(AbiParam::new(types::I64));
    declare_runtime_helper(module, symbol, signature, linkage)
}

pub(crate) fn declare_f64_array_load_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.returns.push(AbiParam::new(types::F64));
    declare_runtime_helper(module, symbol, signature, linkage)
}

pub(crate) fn declare_f64_array_store_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::F64));
    declare_runtime_helper(module, symbol, signature, linkage)
}

pub(crate) fn declare_f64_array_ptr_import(
    module: &mut impl Module,
    symbol: &str,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<FuncId, String> {
    let mut signature = module.make_signature();
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.params.push(AbiParam::new(types::I32));
    signature.returns.push(AbiParam::new(types::I64));
    declare_runtime_helper(module, symbol, signature, linkage)
}

pub(crate) fn declare_extern_call_imports(
    module: &mut impl Module,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
    linkage: RuntimeHelperLinkage<'_>,
) -> Result<BTreeMap<ExternImportKey, FuncId>, String> {
    let mut out = BTreeMap::new();
    for signatures in call_signatures.values() {
        for signature in signatures {
            let Some(symbol) = signature.extern_symbol.as_ref() else {
                continue;
            };
            let key = ExternImportKey {
                symbol: symbol.clone(),
                params: signature.params.clone(),
                return_type: signature.return_type,
            };
            if out.contains_key(&key) {
                continue;
            }
            let mut clif_signature = module.make_signature();
            for param in &signature.params {
                append_host_abi_params_for_type_id(
                    &mut clif_signature.params,
                    *param,
                    type_table,
                    named_struct_field_types,
                )?;
            }
            if signature.return_type != TYPE_ID_VOID {
                clif_signature
                    .returns
                    .push(AbiParam::new(clif_type_for_type_id(
                        signature.return_type,
                        type_table,
                    )?));
            }
            let func_id = declare_runtime_helper(module, symbol, clif_signature, linkage).map_err(
                |error| {
                    format!(
                        "failed to declare extern import '{}' with params {:?} return {}: {}",
                        symbol, signature.params, signature.return_type, error
                    )
                },
            )?;
            out.insert(key, func_id);
        }
    }
    Ok(out)
}

/// Takes the next unused Cranelift variable index. One counter serves a whole
/// emitted function, including every body inlined into it.
fn next_variable_index(next_variable: &Cell<u32>) -> Result<Variable, String> {
    let next = next_variable.get();
    next_variable.set(
        next.checked_add(1)
            .ok_or_else(|| "too many local variables".to_string())?,
    );
    Ok(Variable::from_u32(next))
}

/// A local holding a struct view's descriptor address.
pub(crate) fn declare_new_pointer_variable(
    builder: &mut FunctionBuilder<'_>,
    next_variable: &Cell<u32>,
    initial_value: Value,
) -> Result<Variable, String> {
    let variable = next_variable_index(next_variable)?;
    builder.declare_var(variable, types::I64);
    builder.def_var(variable, initial_value);
    Ok(variable)
}

pub(crate) fn declare_new_variable(
    builder: &mut FunctionBuilder<'_>,
    next_variable: &Cell<u32>,
    initial_value: Value,
    type_id: TypeId,
    type_table: &TypeTable,
) -> Result<Variable, String> {
    let variable = next_variable_index(next_variable)?;
    builder.declare_var(variable, clif_type_for_type_id(type_id, type_table)?);
    let initial_value = normalize_unsigned_value(builder, initial_value, type_id, type_table);
    builder.def_var(variable, initial_value);
    Ok(variable)
}

pub(crate) const STRUCT_VIEW_ABI_WORDS: usize = 3;

/// Guest ABI: a struct view is `{descriptor: i64, index: i32, len: i32}`.
pub(crate) fn append_abi_params_for_type_id(
    params: &mut Vec<AbiParam>,
    type_id: TypeId,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> Result<(), String> {
    if is_struct_view_type(type_id, named_struct_field_types) {
        params.push(AbiParam::new(types::I64));
        params.push(AbiParam::new(types::I32));
        params.push(AbiParam::new(types::I32));
        Ok(())
    } else if struct_collection_element(type_id, type_table, named_struct_field_types).is_some() {
        params.push(AbiParam::new(types::I64));
        Ok(())
    } else if is_address_array_type(type_id, type_table) {
        params.push(AbiParam::new(types::I32));
        params.push(AbiParam::new(types::I64));
        params.push(AbiParam::new(types::I32));
        params.push(AbiParam::new(types::I64));
        params.push(AbiParam::new(types::I64));
        Ok(())
    } else {
        params.push(AbiParam::new(clif_type_for_type_id(type_id, type_table)?));
        Ok(())
    }
}

/// A guest function that returns an array returns its hash and writes its
/// address words to a record the caller passes as a hidden last parameter
/// (`ArrayReturnRecord`). Five return values do not fit in registers.
fn append_abi_returns_for_type_id(
    signature: &mut cranelift_codegen::ir::Signature,
    type_id: TypeId,
    type_table: &TypeTable,
) -> Result<(), String> {
    if type_id == TYPE_ID_VOID {
        return Ok(());
    }
    signature
        .returns
        .push(AbiParam::new(clif_type_for_type_id(type_id, type_table)?));
    if is_address_array_type(type_id, type_table) {
        signature.params.push(AbiParam::new(types::I64));
    }
    Ok(())
}

/// Offsets in the record an array-returning function fills.
struct ArrayReturnRecord;

impl ArrayReturnRecord {
    const DATA: i32 = 0;
    const LENGTH: i32 = 8;
    const CHAR_LENGTH: i32 = 16;
    const LEN: i32 = 24;
    const BYTES: u32 = 32;

    fn store(builder: &mut FunctionBuilder<'_>, record: Value, words: ArrayViewWords) {
        let flags = MemFlags::trusted();
        builder.ins().store(flags, words.data, record, Self::DATA);
        builder
            .ins()
            .store(flags, words.length, record, Self::LENGTH);
        builder
            .ins()
            .store(flags, words.char_length, record, Self::CHAR_LENGTH);
        builder.ins().store(flags, words.len, record, Self::LEN);
    }

    fn load(builder: &mut FunctionBuilder<'_>, record: Value) -> ArrayViewWords {
        let flags = MemFlags::trusted();
        ArrayViewWords {
            data: builder.ins().load(types::I64, flags, record, Self::DATA),
            length: builder.ins().load(types::I64, flags, record, Self::LENGTH),
            char_length: builder
                .ins()
                .load(types::I64, flags, record, Self::CHAR_LENGTH),
            len: builder.ins().load(types::I32, flags, record, Self::LEN),
        }
    }
}

/// The struct element type of an array of structs (`Enemy[4]`, `Enemy[]`).
/// Such an array is passed as its collection descriptor's address.
pub(crate) fn struct_collection_element(
    type_id: TypeId,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> Option<TypeId> {
    let info = type_table.type_info(type_id)?;
    if !matches!(
        info.category,
        TypeCategory::ArrayFixed | TypeCategory::ArrayView
    ) {
        return None;
    }
    type_table
        .indexed_element_type_id(type_id)
        .filter(|element| named_struct_field_types.contains_key(element))
}

/// Host-bound extern ABI. Struct parameters are refused during analysis.
pub(crate) fn append_host_abi_params_for_type_id(
    params: &mut Vec<AbiParam>,
    type_id: TypeId,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> Result<(), String> {
    if let Some(fields) = host_struct_param_fields(type_id, named_struct_field_types) {
        // One address per field (`docs/host_extern_arrays.md`).
        params.extend(fields.map(|_| AbiParam::new(types::I64)));
        Ok(())
    } else if is_address_array_type(type_id, type_table) {
        // `{data, len, length, char_length}`: the array's words without its hash.
        for word in [types::I64, types::I32, types::I64, types::I64] {
            params.push(AbiParam::new(word));
        }
        Ok(())
    } else {
        params.push(AbiParam::new(clif_type_for_type_id(type_id, type_table)?));
        Ok(())
    }
}

pub(crate) fn clif_type_for_type_id(
    type_id: TypeId,
    type_table: &TypeTable,
) -> Result<cranelift_codegen::ir::Type, String> {
    match type_id {
        TYPE_ID_I32 => Ok(types::I32),
        TYPE_ID_F32 => Ok(types::F32),
        TYPE_ID_F64 => Ok(types::F64),
        TYPE_ID_I64 => Ok(types::I64),
        TYPE_ID_BOOL | TYPE_ID_U8 | TYPE_ID_U16 | TYPE_ID_U32 => Ok(types::I32),
        TYPE_ID_VOID => Err("void is not a value type".to_string()),
        other => {
            let Some(info) = type_table.type_info(other) else {
                return Err(format!("unsupported type id {other} in current jit path"));
            };
            match info.category {
                TypeCategory::Builtin => {
                    Err(format!("unsupported type id {other} in current jit path"))
                }
                TypeCategory::Named
                | TypeCategory::ArrayFixed
                | TypeCategory::ArrayView
                | TypeCategory::AsciiFixed
                | TypeCategory::AsciiView
                | TypeCategory::Utf8Fixed
                | TypeCategory::Utf8View => Ok(types::I32),
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LoopControlContext {
    pub(crate) continue_block: Block,
}

#[derive(Clone, Copy)]
pub(crate) struct DebugRuntimeRefs {
    pub(crate) frame_enter: FuncRef,
    pub(crate) frame_leave: FuncRef,
    pub(crate) statement: FuncRef,
    pub(crate) values_begin: FuncRef,
    pub(crate) value_i64: FuncRef,
    pub(crate) value_f64: FuncRef,
}

#[derive(Clone, Copy)]
pub(crate) struct ProfileRuntimeRefs {
    pub(crate) frame_enter: FuncRef,
    pub(crate) frame_leave: FuncRef,
}

pub(crate) fn emit_host_print_call_statement(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    type_table: &TypeTable,
    target: &str,
    args: &[SimpleExpr],
    values_by_name: &BTreeMap<String, LocalBinding>,
    call_signatures: &CallSignatureMap,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<bool, String> {
    if target != "print_i32"
        && target != "print_string"
        && target != "print_int"
        && target != "print_char"
    {
        return Ok(false);
    }
    if args.len() != 1 {
        return Err(format!(
            "host extern '{}' expects exactly one argument, found {}",
            target,
            args.len()
        ));
    }
    let argument = emit_simple_expression(
        builder,
        &args[0],
        None,
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    if target == "print_string" {
        // The host reads the text at its address, like any extern argument.
        let words = emit_array_view_words(
            builder,
            &args[0],
            argument.type_id,
            argument.value,
            values_by_name,
            runtime_call_refs,
            internal_calls,
            constant_values,
            type_table,
        )?;
        builder
            .ins()
            .call(runtime_call_refs.print_string, &words.values());
        return Ok(true);
    }
    if !is_i32_abi_compatible_type(argument.type_id, type_table) {
        return Err(format!(
            "host extern '{}' requires i32-abi-compatible argument, found type {}",
            target, argument.type_id
        ));
    }
    builder
        .ins()
        .call(runtime_call_refs.print_i32, &[argument.value]);
    Ok(true)
}

pub(crate) fn emit_extern_call_for_signature(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    signature: &CallSignature,
    arg_values: &[Value],
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> Result<Option<Value>, String> {
    let Some(symbol) = signature.extern_symbol.as_ref() else {
        return Err("extern dispatch requested for internal call signature".to_string());
    };
    let host_args = host_extern_arguments(
        builder,
        runtime_call_refs,
        signature,
        arg_values,
        type_table,
        named_struct_field_types,
    )?;
    let arg_values = host_args.as_slice();
    let key = ExternImportKey {
        symbol: symbol.clone(),
        params: signature.params.clone(),
        return_type: signature.return_type,
    };
    let Some(func_ref) = runtime_call_refs.extern_calls.get(&key).copied() else {
        return Err(format!(
            "missing extern import binding for symbol '{}' with params {:?} return {}",
            symbol, signature.params, signature.return_type
        ));
    };
    let call = builder.ins().call(func_ref, arg_values);
    if signature.return_type == TYPE_ID_VOID {
        Ok(None)
    } else {
        let value = builder.inst_results(call).first().copied().ok_or_else(|| {
            format!(
                "extern call to '{}' expected value result but produced none",
                symbol
            )
        })?;
        Ok(Some(value))
    }
}

/// Host-bound extern arguments: arrays pass their address words without the
/// leading hash; a struct passes the address of each of its fields.
fn host_extern_arguments(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    signature: &CallSignature,
    arg_values: &[Value],
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> Result<Vec<Value>, String> {
    let mut out = Vec::with_capacity(arg_values.len());
    let mut cursor = 0usize;
    for param in &signature.params {
        if let Some(fields) = host_struct_param_fields(*param, named_struct_field_types) {
            let [desc, index, len] = arg_values
                .get(cursor..cursor + STRUCT_VIEW_ABI_WORDS)
                .and_then(|words| <[Value; 3]>::try_from(words).ok())
                .ok_or_else(|| "struct extern argument is missing view words".to_string())?;
            cursor += STRUCT_VIEW_ABI_WORDS;
            // A whole struct (descriptor kind 0) is element 0 of one; an
            // element view indexes each field's lane.
            let kind = builder.ins().load(
                types::I64,
                MemFlags::trusted().with_readonly(),
                desc,
                -3 * 8,
            );
            let whole = builder.ins().icmp_imm(IntCC::Equal, kind, 0);
            let zero = builder.ins().iconst(types::I32, 0);
            let one = builder.ins().iconst(types::I32, 1);
            let index = builder.ins().select(whole, zero, index);
            let len = builder.ins().select(whole, one, len);
            emit_array_bounds_trap(builder, index, len, false);
            let element = builder.ins().sextend(types::I64, index);
            for (entry, (_, field_type)) in fields.enumerate() {
                let data = emit_view_field_data(builder, runtime_call_refs, desc, entry)?;
                let offset = builder
                    .ins()
                    .imul_imm(element, view_field_width(field_type, type_table)?);
                out.push(builder.ins().iadd(data, offset));
            }
        } else if is_address_array_type(*param, type_table) {
            // The host reads and writes the array at its address: every word
            // but the leading hash.
            let words = arg_values
                .get(cursor + 1..cursor + ARRAY_VIEW_ABI_WORDS)
                .ok_or_else(|| "array extern argument is missing ABI words".to_string())?;
            out.extend_from_slice(words);
            cursor += ARRAY_VIEW_ABI_WORDS;
        } else {
            out.push(
                *arg_values
                    .get(cursor)
                    .ok_or_else(|| "extern argument count mismatch".to_string())?,
            );
            cursor += 1;
        }
    }
    if cursor != arg_values.len() {
        return Err("extern argument count mismatch".to_string());
    }
    Ok(out)
}

pub(crate) fn emit_internal_call_for_signature(
    builder: &mut FunctionBuilder<'_>,
    _runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    signature: &CallSignature,
    arg_values: &[Value],
    _arg_types: &[TypeId],
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
    _target: &str,
) -> Result<Option<Value>, String> {
    if signature.extern_symbol.is_some() {
        return Err("internal direct call requested for extern signature".to_string());
    }
    let InternalCallMode::Direct(mode) = internal_calls;
    emit_direct_call_for_signature(
        builder,
        mode,
        signature,
        arg_values,
        type_table,
        named_struct_field_types,
    )
}
pub(crate) fn ensure_no_variable_shadowing(
    name: &str,
    values_by_name: &BTreeMap<String, LocalBinding>,
    foreach_bindings: &ForeachBindingMap,
    binding_kind: &str,
) -> Result<(), String> {
    if values_by_name.contains_key(name) || foreach_bindings.contains_key(name) {
        return Err(format!(
            "{} '{}' shadows existing variable",
            binding_kind, name
        ));
    }
    Ok(())
}

pub(crate) fn try_emit_indexed_struct_copy_assignment(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    type_table: &TypeTable,
    target: &AssignTarget,
    op: AssignOp,
    expression: &SimpleExpr,
    values_by_name: &BTreeMap<String, LocalBinding>,
    call_signatures: &CallSignatureMap,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<bool, String> {
    let AssignTarget::IndexedPath {
        collection_path: target_collection,
        index: target_index,
        suffix: target_suffix,
        ..
    } = target
    else {
        return Ok(false);
    };
    if !target_suffix.is_empty() {
        return Ok(false);
    }
    let SimpleExpr::IndexedPath {
        collection_path: source_collection,
        index: source_index,
        suffix: source_suffix,
        ..
    } = expression
    else {
        return Ok(false);
    };
    if !source_suffix.is_empty() {
        return Ok(false);
    }

    if op != AssignOp::Set {
        return Err(format!(
            "struct indexed copy assignment only supports '=' for '{}[...]'",
            target_collection
        ));
    }

    let target_index_binding = emit_simple_expression(
        builder,
        target_index,
        None,
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    let source_index_binding = emit_simple_expression(
        builder,
        source_index,
        None,
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;

    let local_target = values_by_name.get(target_collection).copied();
    let local_source = values_by_name.get(source_collection).copied();
    if let (Some(target_local), Some(source_local)) = (local_target, local_source) {
        let Some(target_element_type) = type_table.indexed_element_type_id(target_local.type_id)
        else {
            return Ok(false);
        };
        let Some(source_element_type) = type_table.indexed_element_type_id(source_local.type_id)
        else {
            return Ok(false);
        };
        let Some(target_fields) = named_struct_field_types.get(&target_element_type) else {
            return Ok(false);
        };
        let Some(source_fields) = named_struct_field_types.get(&source_element_type) else {
            return Ok(false);
        };
        if target_fields != source_fields {
            return Err(format!(
                "struct indexed copy assignment requires matching field layout for '{}[...]' and '{}[...]'",
                target_collection, source_collection
            ));
        }
        for field_name in target_fields.keys() {
            let source_value = emit_local_indexed_collection_load(
                builder,
                runtime_call_refs,
                type_table,
                named_struct_field_types,
                source_collection,
                source_local,
                field_name,
                source_index_binding,
            )?;
            emit_local_indexed_collection_assignment(
                builder,
                runtime_call_refs,
                type_table,
                named_struct_field_types,
                target_collection,
                target_local,
                field_name,
                target_index_binding,
                AssignOp::Set,
                source_value,
            )?;
        }
        return Ok(true);
    }

    if local_target.is_some() || local_source.is_some() {
        return Ok(false);
    }

    let Some(target_info) = collection_infos.get(target_collection) else {
        return Ok(false);
    };
    let Some(source_info) = collection_infos.get(source_collection) else {
        return Ok(false);
    };
    if target_info.field_types.is_empty() || source_info.field_types.is_empty() {
        return Ok(false);
    }
    if target_info.field_types != source_info.field_types {
        return Err(format!(
            "struct indexed copy assignment requires matching field layout for '{}[...]' and '{}[...]'",
            target_collection, source_collection
        ));
    }
    let source_bounds_proven = static_index_bounds_proven(
        source_index,
        source_info.len as usize,
        values_by_name,
        internal_calls.range_facts(),
    );
    let target_bounds_proven = static_index_bounds_proven(
        target_index,
        target_info.len as usize,
        values_by_name,
        internal_calls.range_facts(),
    );

    for field_name in target_info.field_types.keys() {
        let source_value = emit_indexed_collection_load(
            builder,
            runtime_call_refs,
            type_table,
            source_collection,
            source_info,
            field_name,
            source_index_binding,
            source_bounds_proven,
        )?;
        emit_indexed_collection_assignment(
            builder,
            runtime_call_refs,
            type_table,
            target_collection,
            target_info,
            field_name,
            target_index_binding,
            target_bounds_proven,
            AssignOp::Set,
            source_value,
        )?;
    }
    Ok(true)
}

pub(crate) fn try_emit_global_struct_copy_assignment(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    target: &AssignTarget,
    op: AssignOp,
    expression: &SimpleExpr,
    values_by_name: &BTreeMap<String, LocalBinding>,
    global_path_types: &GlobalPathTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<bool, String> {
    let target_path = match target {
        AssignTarget::GlobalPath(path) => path.as_str(),
        AssignTarget::Local(path) => {
            if values_by_name.contains_key(path) || foreach_bindings.contains_key(path) {
                return Ok(false);
            }
            path.as_str()
        }
        AssignTarget::IndexedPath { .. } => return Ok(false),
    };
    let SimpleExpr::Identifier(source_path) = expression else {
        return Ok(false);
    };
    if values_by_name.contains_key(source_path) || foreach_bindings.contains_key(source_path) {
        return Ok(false);
    }
    if let Some(type_id) = global_path_types.get(target_path).copied() {
        let is_named_struct = type_table
            .type_info(type_id)
            .is_some_and(|info| info.category == TypeCategory::Named);
        if !is_named_struct {
            return Ok(false);
        }
    }
    if let Some(type_id) = global_path_types.get(source_path).copied() {
        let is_named_struct = type_table
            .type_info(type_id)
            .is_some_and(|info| info.category == TypeCategory::Named);
        if !is_named_struct {
            return Ok(false);
        }
    }

    let target_prefix = format!("{target_path}.");
    let source_prefix = format!("{source_path}.");
    let mut fields: Vec<(String, TypeId)> = global_path_types
        .iter()
        .filter_map(|(path, type_id)| {
            path.strip_prefix(&target_prefix)
                .map(|suffix| (suffix.to_string(), *type_id))
        })
        .collect();
    if fields.is_empty() {
        return Ok(false);
    }
    if op != AssignOp::Set {
        return Err(format!(
            "struct path copy assignment only supports '=' for '{}'",
            target_path
        ));
    }
    fields.sort_by(|left, right| left.0.cmp(&right.0));
    // A nested struct is copied through its leaf fields; its own path holds no value.
    let parents: BTreeSet<String> = fields
        .iter()
        .filter_map(|(suffix, _)| {
            suffix
                .rsplit_once('.')
                .map(|(parent, _)| parent.to_string())
        })
        .flat_map(|parent| {
            let mut prefixes = Vec::new();
            let mut rest = parent.as_str();
            loop {
                prefixes.push(rest.to_string());
                match rest.rsplit_once('.') {
                    Some((head, _)) => rest = head,
                    None => break,
                }
            }
            prefixes
        })
        .collect();
    fields.retain(|(suffix, type_id)| {
        !parents.contains(suffix) || is_collection_handle_type(*type_id, type_table)
    });

    for (suffix, target_type) in &fields {
        if is_collection_handle_type(*target_type, type_table) {
            return Err(format!(
                "struct path copy assignment currently supports scalar fields only for '{}'",
                target_path
            ));
        }
        let source_field = format!("{source_prefix}{suffix}");
        let Some(source_type) = global_path_types.get(&source_field).copied() else {
            return Err(format!(
                "struct path copy assignment requires matching field path '{}'",
                source_field
            ));
        };
        if source_type != *target_type {
            return Err(format!(
                "struct path copy assignment type mismatch at field '{}': target {} source {}",
                suffix, target_type, source_type
            ));
        }
    }

    for (suffix, field_type) in fields {
        let source_field = format!("{source_prefix}{suffix}");
        let target_field = format!("{target_prefix}{suffix}");
        let source_value = emit_global_load(
            builder,
            runtime_call_refs,
            type_table,
            &source_field,
            field_type,
        )?;
        emit_global_assignment(
            builder,
            runtime_call_refs,
            type_table,
            &target_field,
            field_type,
            AssignOp::Set,
            source_value,
        )?;
    }
    Ok(true)
}

pub(crate) fn try_emit_struct_copy_from_indexed_to_global(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    type_table: &TypeTable,
    target: &AssignTarget,
    op: AssignOp,
    expression: &SimpleExpr,
    values_by_name: &BTreeMap<String, LocalBinding>,
    call_signatures: &CallSignatureMap,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<bool, String> {
    let target_path = match target {
        AssignTarget::GlobalPath(path) => path.as_str(),
        AssignTarget::Local(path) => {
            if values_by_name.contains_key(path) || foreach_bindings.contains_key(path) {
                return Ok(false);
            }
            path.as_str()
        }
        AssignTarget::IndexedPath { .. } => return Ok(false),
    };
    let SimpleExpr::IndexedPath {
        collection_path: source_collection,
        index: source_index,
        suffix: source_suffix,
        ..
    } = expression
    else {
        return Ok(false);
    };
    if !source_suffix.is_empty() {
        return Ok(false);
    }
    if values_by_name.contains_key(source_collection)
        || foreach_bindings.contains_key(source_collection)
    {
        return Ok(false);
    }
    let Some(source_info) = collection_infos.get(source_collection) else {
        return Ok(false);
    };
    if source_info.field_types.is_empty() {
        return Ok(false);
    }
    if op != AssignOp::Set {
        return Err(format!(
            "struct copy assignment from indexed source only supports '=' for '{}'",
            target_path
        ));
    }
    let target_prefix = format!("{target_path}.");
    let target_fields: BTreeMap<String, TypeId> = global_path_types
        .iter()
        .filter_map(|(path, type_id)| {
            path.strip_prefix(&target_prefix)
                .map(|suffix| (suffix.to_string(), *type_id))
        })
        .collect();
    if target_fields.is_empty() {
        return Ok(false);
    }
    if target_fields != source_info.field_types {
        return Err(format!(
            "struct copy assignment from indexed source requires matching field layout for '{}' and '{}[...]'",
            target_path, source_collection
        ));
    }
    for type_id in target_fields.values() {
        if is_collection_handle_type(*type_id, type_table) {
            return Err(format!(
                "struct copy assignment from indexed source currently supports scalar fields only for '{}'",
                target_path
            ));
        }
    }

    let source_index_binding = emit_simple_expression(
        builder,
        source_index,
        None,
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    let source_bounds_proven = static_index_bounds_proven(
        source_index,
        source_info.len as usize,
        values_by_name,
        internal_calls.range_facts(),
    );
    for (field_name, field_type) in &source_info.field_types {
        let source_value = emit_indexed_collection_load(
            builder,
            runtime_call_refs,
            type_table,
            source_collection,
            source_info,
            field_name,
            source_index_binding,
            source_bounds_proven,
        )?;
        let target_field = format!("{target_prefix}{field_name}");
        emit_global_assignment(
            builder,
            runtime_call_refs,
            type_table,
            &target_field,
            *field_type,
            AssignOp::Set,
            source_value,
        )?;
    }
    Ok(true)
}

pub(crate) fn try_emit_struct_copy_from_global_to_indexed(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    type_table: &TypeTable,
    target: &AssignTarget,
    op: AssignOp,
    expression: &SimpleExpr,
    values_by_name: &BTreeMap<String, LocalBinding>,
    call_signatures: &CallSignatureMap,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<bool, String> {
    let AssignTarget::IndexedPath {
        collection_path: target_collection,
        index: target_index,
        suffix: target_suffix,
        ..
    } = target
    else {
        return Ok(false);
    };
    if !target_suffix.is_empty() {
        return Ok(false);
    }
    if values_by_name.contains_key(target_collection)
        || foreach_bindings.contains_key(target_collection)
    {
        return Ok(false);
    }
    let SimpleExpr::Identifier(source_path) = expression else {
        return Ok(false);
    };
    if values_by_name.contains_key(source_path) || foreach_bindings.contains_key(source_path) {
        return Ok(false);
    }
    let Some(target_info) = collection_infos.get(target_collection) else {
        return Ok(false);
    };
    if target_info.field_types.is_empty() {
        return Ok(false);
    }
    if op != AssignOp::Set {
        return Err(format!(
            "struct copy assignment to indexed target only supports '=' for '{}[...]'",
            target_collection
        ));
    }
    let source_prefix = format!("{source_path}.");
    let source_fields: BTreeMap<String, TypeId> = global_path_types
        .iter()
        .filter_map(|(path, type_id)| {
            path.strip_prefix(&source_prefix)
                .map(|suffix| (suffix.to_string(), *type_id))
        })
        .collect();
    if source_fields.is_empty() {
        return Ok(false);
    }
    if source_fields != target_info.field_types {
        return Err(format!(
            "struct copy assignment to indexed target requires matching field layout for '{}[...]' and '{}'",
            target_collection, source_path
        ));
    }
    for type_id in source_fields.values() {
        if is_collection_handle_type(*type_id, type_table) {
            return Err(format!(
                "struct copy assignment to indexed target currently supports scalar fields only for '{}[...]'",
                target_collection
            ));
        }
    }

    let target_index_binding = emit_simple_expression(
        builder,
        target_index,
        None,
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    let target_bounds_proven = static_index_bounds_proven(
        target_index,
        target_info.len as usize,
        values_by_name,
        internal_calls.range_facts(),
    );
    for (field_name, field_type) in &target_info.field_types {
        let source_field = format!("{source_prefix}{field_name}");
        let source_value = emit_global_load(
            builder,
            runtime_call_refs,
            type_table,
            &source_field,
            *field_type,
        )?;
        emit_indexed_collection_assignment(
            builder,
            runtime_call_refs,
            type_table,
            target_collection,
            target_info,
            field_name,
            target_index_binding,
            target_bounds_proven,
            AssignOp::Set,
            source_value,
        )?;
    }
    Ok(true)
}

pub(crate) fn debug_variable_slot(name: &str) -> u32 {
    let mut hash = 0x811c_9dc5u32;
    for byte in name.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

fn emit_function_frame_boundary(
    builder: &mut FunctionBuilder<'_>,
    function: FuncRef,
    function_id: FunctionId,
) {
    let function_id = builder.ins().iconst(types::I32, i64::from(function_id));
    builder.ins().call(function, &[function_id]);
}

fn emit_debug_frame_boundary(
    builder: &mut FunctionBuilder<'_>,
    function: FuncRef,
    function_id: FunctionId,
) {
    emit_function_frame_boundary(builder, function, function_id);
}

fn emit_debug_statement(
    builder: &mut FunctionBuilder<'_>,
    debug: &DebugRuntimeRefs,
    function_id: FunctionId,
    site_id: u32,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    foreach_bindings: &ForeachBindingMap,
) -> Result<(), String> {
    builder.ins().call(debug.values_begin, &[]);
    let mut slots = HashMap::<u32, &str>::new();
    for (name, binding) in values_by_name {
        let slot = debug_variable_slot(name);
        if let Some(existing) = slots.insert(slot, name) {
            return Err(format!(
                "debug variable slot collision between '{existing}' and '{name}'"
            ));
        }
        let value = builder.use_var(binding.var);
        emit_debug_value(
            builder,
            debug,
            name,
            slot,
            binding.type_id,
            value,
            type_table,
        )?;
    }
    for (name, binding) in foreach_bindings {
        if binding.element_type.is_none() {
            continue;
        }
        let slot = debug_variable_slot(name);
        if let Some(existing) = slots.insert(slot, name) {
            return Err(format!(
                "debug variable slot collision between '{existing}' and '{name}'"
            ));
        }
        let value = emit_foreach_binding_load(builder, runtime_call_refs, type_table, binding, "")?;
        emit_debug_value(
            builder,
            debug,
            name,
            slot,
            value.type_id,
            value.value,
            type_table,
        )?;
    }
    let function_id = builder.ins().iconst(types::I32, i64::from(function_id));
    let site_id = builder.ins().iconst(types::I32, i64::from(site_id as i32));
    builder.ins().call(debug.statement, &[function_id, site_id]);
    Ok(())
}

fn emit_debug_value(
    builder: &mut FunctionBuilder<'_>,
    debug: &DebugRuntimeRefs,
    name: &str,
    slot: u32,
    type_id: TypeId,
    value: Value,
    type_table: &TypeTable,
) -> Result<(), String> {
    let slot_value = builder.ins().iconst(types::I32, i64::from(slot as i32));
    let type_value = builder.ins().iconst(types::I32, i64::from(type_id));
    match type_id {
        TYPE_ID_F32 => {
            let value = builder.ins().fpromote(types::F64, value);
            builder
                .ins()
                .call(debug.value_f64, &[slot_value, type_value, value]);
        }
        TYPE_ID_F64 => {
            builder
                .ins()
                .call(debug.value_f64, &[slot_value, type_value, value]);
        }
        _ => {
            let clif_type = clif_type_for_type_id(type_id, type_table)?;
            if clif_type != types::I32 {
                return Err(format!(
                    "unsupported debug value type id {type_id} for '{name}'"
                ));
            }
            let value = if type_id == TYPE_ID_I32 {
                builder.ins().sextend(types::I64, value)
            } else {
                builder.ins().uextend(types::I64, value)
            };
            builder
                .ins()
                .call(debug.value_i64, &[slot_value, type_value, value]);
        }
    }
    Ok(())
}

pub(crate) fn emit_simple_statements(
    builder: &mut FunctionBuilder<'_>,
    statements: &[SimpleStmt],
    debug_statements: Option<&[DebugStatement]>,
    debug_refs: Option<&DebugRuntimeRefs>,
    function_id: FunctionId,
    values_by_name: &mut BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    native_pointer_type: Type,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
    loop_control: Option<&LoopControlContext>,
    expected_return_type: TypeId,
    next_variable: &Cell<u32>,
) -> Result<bool, String> {
    if debug_refs.is_some() && debug_statements.is_none_or(|debug| debug.len() != statements.len())
    {
        return Err("debug statement metadata does not match lowered statements".to_string());
    }
    for (index, statement) in statements.iter().enumerate() {
        if let Some(debug_refs) = debug_refs {
            let debug = &debug_statements.expect("debug metadata was validated")[index];
            emit_debug_statement(
                builder,
                debug_refs,
                function_id,
                debug.source_offset,
                values_by_name,
                runtime_call_refs,
                type_table,
                foreach_bindings,
            )?;
        }
        match statement {
            SimpleStmt::Noop => {}
            SimpleStmt::Let {
                name,
                type_id,
                expression,
            } => {
                ensure_no_variable_shadowing(
                    name,
                    values_by_name,
                    foreach_bindings,
                    "let binding",
                )?;

                if let (Some(declared_type), SimpleExpr::DefaultValue(default_type)) =
                    (*type_id, expression)
                {
                    if declared_type == *default_type {
                        if let Some((element_type, len, stride, lane_type)) =
                            owned_fixed_array_layout(declared_type, type_table)?
                        {
                            let byte_size = u32::try_from(len)
                                .ok()
                                .and_then(|len| len.checked_mul(stride as u32))
                                .ok_or_else(|| {
                                    format!(
                                        "local fixed array '{name}' storage size exceeds native limits"
                                    )
                                })?
                                .max(stride as u32);
                            let align_shift = (stride as u32).trailing_zeros() as u8;
                            let slot = builder.create_sized_stack_slot(StackSlotData::new(
                                StackSlotKind::ExplicitSlot,
                                byte_size,
                                align_shift,
                            ));
                            let zero = match lane_type {
                                types::F32 => builder.ins().f32const(Ieee32::with_float(0.0)),
                                types::F64 => builder.ins().f64const(Ieee64::with_float(0.0)),
                                _ => builder.ins().iconst(types::I32, 0),
                            };
                            for index in 0..len {
                                builder.ins().stack_store(zero, slot, index * stride);
                            }
                            let placeholder = builder.ins().iconst(types::I32, 0);
                            let variable = declare_new_variable(
                                builder,
                                next_variable,
                                placeholder,
                                declared_type,
                                type_table,
                            )?;
                            values_by_name.insert(
                                name.clone(),
                                LocalBinding {
                                    var: variable,
                                    type_id: declared_type,
                                    struct_view: None,
                                    owned_fixed: Some(OwnedFixedArrayBinding {
                                        slot,
                                        element_type,
                                        len,
                                        stride,
                                        pointer_type: native_pointer_type,
                                    }),
                                    array_view: None,
                                    proven_index_upper: None,
                                },
                            );
                            continue;
                        }
                    }
                }

                if let Some(struct_view) = try_emit_struct_view_value(
                    builder,
                    expression,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )? {
                    let local_type_id = type_id.unwrap_or(struct_view.type_id);
                    if local_type_id != struct_view.type_id {
                        return Err(format!(
                            "let binding '{}' expected type {} view expression but found {}",
                            name, local_type_id, struct_view.type_id
                        ));
                    }
                    let mut view_bounds_proven = struct_view.bounds_proven;
                    // A struct-array view with an arbitrary index must still fail fatally. The
                    // check belongs to creation of the alias rather than every field access
                    // through that alias. This applies to both fixed globals and array-view
                    // parameters; the latter carry their runtime length alongside the handle.
                    // Once validated, all loads and stores from the same {base,index,len} view
                    // may reuse the fact.
                    if !view_bounds_proven && struct_view.storage_kind == StructViewStorageKind::Soa
                    {
                        emit_array_bounds_trap(
                            builder,
                            struct_view.index,
                            struct_view.len,
                            struct_view.len_non_negative,
                        );
                        view_bounds_proven = true;
                    }
                    let variable =
                        declare_new_pointer_variable(builder, next_variable, struct_view.base)?;
                    let index_var = declare_new_variable(
                        builder,
                        next_variable,
                        struct_view.index,
                        TYPE_ID_I32,
                        type_table,
                    )?;
                    let len_var = declare_new_variable(
                        builder,
                        next_variable,
                        struct_view.len,
                        TYPE_ID_I32,
                        type_table,
                    )?;
                    values_by_name.insert(
                        name.clone(),
                        LocalBinding {
                            var: variable,
                            type_id: local_type_id,
                            struct_view: Some(StructViewBinding {
                                index_var,
                                len_var,
                                len_non_negative: struct_view.len_non_negative,
                                storage_kind: struct_view.storage_kind,
                                bounds_proven: view_bounds_proven,
                            }),
                            owned_fixed: None,
                            array_view: None,
                            proven_index_upper: None,
                        },
                    );
                    continue;
                } else if type_id
                    .is_some_and(|type_id| is_struct_view_type(type_id, named_struct_field_types))
                {
                    return Err(format!(
                        "let binding '{}' requires view initializer for struct type {}",
                        name,
                        type_id.unwrap_or(TYPE_ID_VOID)
                    ));
                }

                let binding = emit_simple_expression(
                    builder,
                    expression,
                    *type_id,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                let local_type_id = if let Some(declared_type_id) = *type_id {
                    if !are_assignment_types_compatible(
                        declared_type_id,
                        binding.type_id,
                        type_table,
                    ) {
                        let expected = type_table
                            .type_info(declared_type_id)
                            .map_or_else(|| declared_type_id.to_string(), |info| info.name.clone());
                        let found = type_table
                            .type_info(binding.type_id)
                            .map_or_else(|| binding.type_id.to_string(), |info| info.name.clone());
                        return Err(format!(
                            "let binding '{name}' expected {expected} expression but found {found}"
                        ));
                    }
                    declared_type_id
                } else {
                    binding.type_id
                };
                let variable = declare_new_variable(
                    builder,
                    next_variable,
                    binding.value,
                    local_type_id,
                    type_table,
                )?;
                let array_view = if is_address_array_type(local_type_id, type_table) {
                    let words = emit_array_view_words(
                        builder,
                        expression,
                        local_type_id,
                        binding.value,
                        values_by_name,
                        runtime_call_refs,
                        internal_calls,
                        constant_values,
                        type_table,
                    )?;
                    Some(declare_array_view_binding(
                        builder,
                        next_variable,
                        words,
                        type_table,
                    )?)
                } else {
                    None
                };
                values_by_name.insert(
                    name.clone(),
                    LocalBinding {
                        var: variable,
                        type_id: local_type_id,
                        struct_view: None,
                        owned_fixed: None,
                        array_view,
                        proven_index_upper: None,
                    },
                );
            }
            SimpleStmt::Assign {
                target,
                op,
                expression,
            } => {
                if try_emit_indexed_struct_copy_assignment(
                    builder,
                    runtime_call_refs,
                    internal_calls,
                    type_table,
                    target,
                    *op,
                    expression,
                    values_by_name,
                    call_signatures,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )? {
                    continue;
                }
                if try_emit_global_struct_copy_assignment(
                    builder,
                    runtime_call_refs,
                    type_table,
                    target,
                    *op,
                    expression,
                    values_by_name,
                    global_path_types,
                    foreach_bindings,
                )? {
                    continue;
                }
                if try_emit_struct_copy_from_indexed_to_global(
                    builder,
                    runtime_call_refs,
                    internal_calls,
                    type_table,
                    target,
                    *op,
                    expression,
                    values_by_name,
                    call_signatures,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )? {
                    continue;
                }
                if try_emit_struct_copy_from_global_to_indexed(
                    builder,
                    runtime_call_refs,
                    internal_calls,
                    type_table,
                    target,
                    *op,
                    expression,
                    values_by_name,
                    call_signatures,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )? {
                    continue;
                }
                if try_emit_owned_fixed_array_compound_assignment(
                    builder,
                    runtime_call_refs,
                    internal_calls,
                    type_table,
                    target,
                    *op,
                    expression,
                    values_by_name,
                    call_signatures,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )? {
                    continue;
                }
                let expected_rhs_type = match target {
                    AssignTarget::Local(name) => values_by_name
                        .get(name)
                        .map(|binding| binding.type_id)
                        .or_else(|| global_path_types.get(name).copied()),
                    AssignTarget::GlobalPath(path) => {
                        global_path_types.get(path).copied().or_else(|| {
                            let (base, suffix) = path.split_once('.')?;
                            let local = values_by_name.get(base)?;
                            let field_types = named_struct_field_types.get(&local.type_id)?;
                            field_types.get(suffix).copied()
                        })
                    }
                    AssignTarget::IndexedPath {
                        collection_path,
                        suffix,
                        ..
                    } => {
                        if let Some(local_collection) = values_by_name.get(collection_path).copied()
                        {
                            Some(resolve_local_collection_value_type(
                                local_collection.type_id,
                                suffix,
                                type_table,
                                named_struct_field_types,
                            )?)
                        } else if let Some((base, field)) = collection_path.split_once('.') {
                            let collection_type = values_by_name
                                .get(base)
                                .and_then(|local| named_struct_field_types.get(&local.type_id))
                                .and_then(|fields| fields.get(field))
                                .copied();
                            if let Some(collection_type) = collection_type {
                                Some(resolve_local_collection_value_type(
                                    collection_type,
                                    suffix,
                                    type_table,
                                    named_struct_field_types,
                                )?)
                            } else if let Some(collection_info) =
                                collection_infos.get(collection_path)
                            {
                                Some(resolve_collection_value_type(collection_info, suffix)?)
                            } else {
                                None
                            }
                        } else if let Some(collection_info) = collection_infos.get(collection_path)
                        {
                            Some(resolve_collection_value_type(collection_info, suffix)?)
                        } else {
                            None
                        }
                    }
                };
                let rhs = emit_simple_expression(
                    builder,
                    expression,
                    expected_rhs_type,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                match target {
                    AssignTarget::Local(name) => {
                        if let Some(local) = values_by_name.get(name).copied() {
                            if is_struct_view_type(local.type_id, named_struct_field_types) {
                                return Err(format!(
                                    "assignment target '{}' is a view binding and is not rebindable in current jit path",
                                    name
                                ));
                            }
                            if !are_assignment_types_compatible(
                                local.type_id,
                                rhs.type_id,
                                type_table,
                            ) {
                                return Err(format!(
                                    "assignment type mismatch for '{}': target type {}, expression type {}",
                                    name, local.type_id, rhs.type_id
                                ));
                            }
                            let value = if is_collection_handle_type(local.type_id, type_table) {
                                if *op != AssignOp::Set {
                                    return Err(format!(
                                        "collection handle assignment only supports '=' in current jit path for '{}'",
                                        name
                                    ));
                                }
                                if let Some(view) = local.array_view {
                                    let words = emit_array_view_words(
                                        builder,
                                        expression,
                                        local.type_id,
                                        rhs.value,
                                        values_by_name,
                                        runtime_call_refs,
                                        internal_calls,
                                        constant_values,
                                        type_table,
                                    )?;
                                    define_array_view_binding(builder, view, words);
                                }
                                rhs.value
                            } else if is_i32_scalar_lane_type(local.type_id, type_table) {
                                let unsigned =
                                    type_table.unsigned_integer_bits(local.type_id).is_some();
                                let value = match op {
                                    AssignOp::Set => rhs.value,
                                    AssignOp::Add => {
                                        let lhs = builder.use_var(local.var);
                                        builder.ins().iadd(lhs, rhs.value)
                                    }
                                    AssignOp::Sub => {
                                        let lhs = builder.use_var(local.var);
                                        builder.ins().isub(lhs, rhs.value)
                                    }
                                    AssignOp::Mul => {
                                        let lhs = builder.use_var(local.var);
                                        builder.ins().imul(lhs, rhs.value)
                                    }
                                    AssignOp::Div if unsigned => {
                                        let lhs = builder.use_var(local.var);
                                        builder.ins().udiv(lhs, rhs.value)
                                    }
                                    AssignOp::Mod if unsigned => {
                                        let lhs = builder.use_var(local.var);
                                        builder.ins().urem(lhs, rhs.value)
                                    }
                                    AssignOp::Div => {
                                        let lhs = builder.use_var(local.var);
                                        builder.ins().sdiv(lhs, rhs.value)
                                    }
                                    AssignOp::Mod => {
                                        let lhs = builder.use_var(local.var);
                                        builder.ins().srem(lhs, rhs.value)
                                    }
                                };
                                normalize_unsigned_value(builder, value, local.type_id, type_table)
                            } else if local.type_id == TYPE_ID_I64 {
                                let lhs = builder.use_var(local.var);
                                match op {
                                    AssignOp::Set => rhs.value,
                                    AssignOp::Add => builder.ins().iadd(lhs, rhs.value),
                                    AssignOp::Sub => builder.ins().isub(lhs, rhs.value),
                                    AssignOp::Mul => builder.ins().imul(lhs, rhs.value),
                                    AssignOp::Div => builder.ins().sdiv(lhs, rhs.value),
                                    AssignOp::Mod => builder.ins().srem(lhs, rhs.value),
                                }
                            } else if local.type_id == TYPE_ID_F32 {
                                match op {
                                    AssignOp::Set => rhs.value,
                                    AssignOp::Add => {
                                        let lhs = builder.use_var(local.var);
                                        builder.ins().fadd(lhs, rhs.value)
                                    }
                                    AssignOp::Sub => {
                                        let lhs = builder.use_var(local.var);
                                        builder.ins().fsub(lhs, rhs.value)
                                    }
                                    AssignOp::Mul => {
                                        let lhs = builder.use_var(local.var);
                                        builder.ins().fmul(lhs, rhs.value)
                                    }
                                    AssignOp::Div => {
                                        let lhs = builder.use_var(local.var);
                                        builder.ins().fdiv(lhs, rhs.value)
                                    }
                                    AssignOp::Mod => {
                                        return Err(format!(
                                            "'%=' requires i32 target in current jit path for '{}'",
                                            name
                                        ));
                                    }
                                }
                            } else if local.type_id == TYPE_ID_F64 {
                                match op {
                                    AssignOp::Set => rhs.value,
                                    AssignOp::Add => {
                                        let lhs = builder.use_var(local.var);
                                        builder.ins().fadd(lhs, rhs.value)
                                    }
                                    AssignOp::Sub => {
                                        let lhs = builder.use_var(local.var);
                                        builder.ins().fsub(lhs, rhs.value)
                                    }
                                    AssignOp::Mul => {
                                        let lhs = builder.use_var(local.var);
                                        builder.ins().fmul(lhs, rhs.value)
                                    }
                                    AssignOp::Div => {
                                        let lhs = builder.use_var(local.var);
                                        builder.ins().fdiv(lhs, rhs.value)
                                    }
                                    AssignOp::Mod => {
                                        return Err(format!(
                                            "'%=' requires i32 target in current jit path for '{}'",
                                            name
                                        ));
                                    }
                                }
                            } else if local.type_id == TYPE_ID_BOOL {
                                if *op != AssignOp::Set {
                                    return Err(format!(
                                        "bool assignment only supports '=' in current jit path for '{}'",
                                        name
                                    ));
                                }
                                rhs.value
                            } else {
                                return Err(format!(
                                    "unsupported local assignment type {} for '{}'",
                                    local.type_id, name
                                ));
                            };
                            builder.def_var(local.var, value);
                        } else {
                            if let Some((binding, suffix)) =
                                resolve_foreach_binding_for_path(name, foreach_bindings)
                            {
                                emit_foreach_binding_assignment(
                                    builder,
                                    runtime_call_refs,
                                    type_table,
                                    binding,
                                    &suffix,
                                    *op,
                                    rhs,
                                )?;
                                continue;
                            }
                            let Some(path_type) = global_path_types.get(name).copied() else {
                                return Err(format!(
                                    "unknown assignment target '{}' in current jit path",
                                    name
                                ));
                            };
                            emit_global_assignment(
                                builder,
                                runtime_call_refs,
                                type_table,
                                name,
                                path_type,
                                *op,
                                rhs,
                            )?;
                        }
                    }
                    AssignTarget::GlobalPath(path) => {
                        if let Some((binding, suffix)) =
                            resolve_foreach_binding_for_path(path, foreach_bindings)
                        {
                            emit_foreach_binding_assignment(
                                builder,
                                runtime_call_refs,
                                type_table,
                                binding,
                                &suffix,
                                *op,
                                rhs,
                            )?;
                            continue;
                        }
                        if let Some((base, suffix)) = path.split_once('.') {
                            if let Some(local) = values_by_name.get(base).copied() {
                                if let Some(kind) = collection_meta_kind_from_suffix(suffix) {
                                    if suffix == "max_length" {
                                        return Err(format!(
                                            "assignment target '{}.{}' is read-only in current jit path",
                                            base, suffix
                                        ));
                                    }
                                    if suffix == "byte_length" {
                                        return Err(format!(
                                            "assignment target '{}.{}' is read-only (assign to '{}.length') in current jit path",
                                            base, suffix, base
                                        ));
                                    }
                                    if !is_collection_handle_type(local.type_id, type_table) {
                                        return Err(format!(
                                            "assignment target '{}.{}' requires collection handle base in current jit path",
                                            base, suffix
                                        ));
                                    }
                                    if rhs.type_id != TYPE_ID_I32 {
                                        return Err(format!(
                                            "assignment type mismatch for '{}.{}': expected i32 expression but found {}",
                                            base, suffix, rhs.type_id
                                        ));
                                    }

                                    let Some(cell) = local
                                        .array_view
                                        .and_then(|view| array_view_meta_cell(builder, view, kind))
                                    else {
                                        return Err(format!(
                                            "assignment target '{}.{}' has no storage reachable by address",
                                            base, suffix
                                        ));
                                    };

                                    let value = match op {
                                        AssignOp::Set => rhs.value,
                                        AssignOp::Add
                                        | AssignOp::Sub
                                        | AssignOp::Mul
                                        | AssignOp::Div
                                        | AssignOp::Mod => {
                                            let current_value = builder.ins().load(
                                                types::I32,
                                                MemFlags::new(),
                                                cell,
                                                0,
                                            );
                                            match op {
                                                AssignOp::Add => {
                                                    builder.ins().iadd(current_value, rhs.value)
                                                }
                                                AssignOp::Sub => {
                                                    builder.ins().isub(current_value, rhs.value)
                                                }
                                                AssignOp::Mul => {
                                                    builder.ins().imul(current_value, rhs.value)
                                                }
                                                AssignOp::Div => {
                                                    builder.ins().sdiv(current_value, rhs.value)
                                                }
                                                AssignOp::Mod => {
                                                    builder.ins().srem(current_value, rhs.value)
                                                }
                                                AssignOp::Set => unreachable!(),
                                            }
                                        }
                                    };

                                    builder.ins().store(MemFlags::new(), value, cell, 0);
                                    continue;
                                }
                                if let Some(field_types) =
                                    named_struct_field_types.get(&local.type_id)
                                {
                                    let Some(field_type) = field_types.get(suffix).copied() else {
                                        return Err(format!(
                                            "unknown local struct field path '{}.{}' in current jit path",
                                            base, suffix
                                        ));
                                    };
                                    if is_collection_handle_type(field_type, type_table) {
                                        return Err(format!(
                                            "local struct field assignment to collection handle '{}.{}' is unsupported in current jit path",
                                            base, suffix
                                        ));
                                    }
                                    if !are_assignment_types_compatible(
                                        field_type,
                                        rhs.type_id,
                                        type_table,
                                    ) {
                                        return Err(format!(
                                            "assignment type mismatch for local struct field '{}.{}': target type {}, expression type {}",
                                            base, suffix, field_type, rhs.type_id
                                        ));
                                    }

                                    let base_hash = builder.use_var(local.var);
                                    if let Some(struct_view) = local.struct_view {
                                        emit_struct_view_field_assignment(
                                            builder,
                                            runtime_call_refs,
                                            type_table,
                                            named_struct_field_types,
                                            local.type_id,
                                            struct_view,
                                            base_hash,
                                            suffix,
                                            field_type,
                                            *op,
                                            rhs,
                                        )?;
                                        continue;
                                    }

                                    return Err(format!(
                                        "struct local '{base}' is missing struct view metadata in current jit path"
                                    ));
                                }
                            }
                        }
                        let Some(path_type) = global_path_types.get(path).copied() else {
                            return Err(format!(
                                "unknown global path '{}' in current jit path",
                                path
                            ));
                        };
                        emit_global_assignment(
                            builder,
                            runtime_call_refs,
                            type_table,
                            path,
                            path_type,
                            *op,
                            rhs,
                        )?;
                    }
                    AssignTarget::IndexedPath {
                        collection_path,
                        index,
                        suffix,
                        nested_index,
                    } => {
                        if let Some(nested_index) = nested_index {
                            let Some(collection_info) = collection_infos.get(collection_path)
                            else {
                                return Err(format!(
                                    "unknown nested indexed assignment collection '{}' in current jit path",
                                    collection_path
                                ));
                            };
                            let (flat_info, _element_type, inner_len) =
                                nested_fixed_lane_info(collection_info, suffix, type_table)?;
                            let flat_index = emit_nested_index_offset(
                                builder,
                                index,
                                nested_index,
                                collection_info.len,
                                inner_len,
                                collection_path,
                                values_by_name,
                                runtime_call_refs,
                                internal_calls,
                                call_signatures,
                                type_table,
                                global_path_types,
                                constant_values,
                                collection_infos,
                                named_struct_field_types,
                                foreach_bindings,
                            )?;
                            emit_indexed_collection_assignment(
                                builder,
                                runtime_call_refs,
                                type_table,
                                collection_path,
                                &flat_info,
                                suffix,
                                flat_index,
                                true,
                                *op,
                                rhs,
                            )?;
                            continue;
                        }
                        if let Some(local_collection) = values_by_name.get(collection_path).copied()
                        {
                            let index_binding = emit_simple_expression(
                                builder,
                                index,
                                Some(TYPE_ID_I32),
                                values_by_name,
                                runtime_call_refs,
                                internal_calls,
                                call_signatures,
                                type_table,
                                global_path_types,
                                constant_values,
                                collection_infos,
                                named_struct_field_types,
                                foreach_bindings,
                            )?;
                            emit_local_indexed_collection_assignment(
                                builder,
                                runtime_call_refs,
                                type_table,
                                named_struct_field_types,
                                collection_path,
                                local_collection,
                                suffix,
                                index_binding,
                                *op,
                                rhs,
                            )?;
                            continue;
                        }
                        if let Some((base, field)) = collection_path.split_once('.') {
                            if let Some(local) = values_by_name.get(base).copied() {
                                if let Some(collection_type) = named_struct_field_types
                                    .get(&local.type_id)
                                    .and_then(|fields| fields.get(field))
                                    .copied()
                                {
                                    if let Some(element_type) =
                                        type_table.indexed_element_type_id(collection_type)
                                    {
                                        if suffix.is_empty()
                                            && element_type == TYPE_ID_F32
                                            && *op == AssignOp::Mod
                                        {
                                            return Err(format!(
                                                "'%=' is unsupported for f32 indexed receiver assignment '{}[...]'",
                                                collection_path
                                            ));
                                        }
                                        let index_binding = emit_simple_expression(
                                            builder,
                                            index,
                                            Some(TYPE_ID_I32),
                                            values_by_name,
                                            runtime_call_refs,
                                            internal_calls,
                                            call_signatures,
                                            type_table,
                                            global_path_types,
                                            constant_values,
                                            collection_infos,
                                            named_struct_field_types,
                                            foreach_bindings,
                                        )?;
                                        let index_binding =
                                            normalize_index_binding(index_binding, type_table)?;
                                        emit_fixed_collection_bounds_trap(
                                            builder,
                                            index_binding.value,
                                            collection_type,
                                            collection_path,
                                            type_table,
                                        )?;
                                        let Some(struct_view) = local.struct_view else {
                                            return Err(format!(
                                                "struct local '{base}' is missing struct view metadata in current jit path"
                                            ));
                                        };
                                        let desc = builder.use_var(local.var);
                                        let (address, element_type) =
                                            emit_view_field_array_address(
                                                builder,
                                                runtime_call_refs,
                                                named_struct_field_types,
                                                type_table,
                                                local.type_id,
                                                struct_view,
                                                desc,
                                                field,
                                                collection_type,
                                                index_binding.value,
                                                suffix,
                                            )?;
                                        emit_assignment_at(
                                            builder,
                                            address,
                                            element_type,
                                            *op,
                                            rhs,
                                            type_table,
                                            collection_path,
                                        )?;
                                        continue;
                                    }
                                }
                            }
                        }
                        let Some(collection_info) = collection_infos.get(collection_path) else {
                            return Err(format!(
                                "unknown indexed assignment collection '{}' in current jit path",
                                collection_path
                            ));
                        };
                        let index_binding = emit_simple_expression(
                            builder,
                            index,
                            Some(TYPE_ID_I32),
                            values_by_name,
                            runtime_call_refs,
                            internal_calls,
                            call_signatures,
                            type_table,
                            global_path_types,
                            constant_values,
                            collection_infos,
                            named_struct_field_types,
                            foreach_bindings,
                        )?;
                        let bounds_proven = static_index_bounds_proven(
                            index,
                            collection_info.len as usize,
                            values_by_name,
                            internal_calls.range_facts(),
                        );
                        emit_indexed_collection_assignment(
                            builder,
                            runtime_call_refs,
                            type_table,
                            collection_path,
                            collection_info,
                            suffix,
                            index_binding,
                            bounds_proven,
                            *op,
                            rhs,
                        )?;
                    }
                }
            }
            SimpleStmt::Convert {
                target,
                kind,
                source,
                ..
            } => {
                let expected_source_type = match kind {
                    ConversionKind::FromI32 => Some(TYPE_ID_I32),
                    ConversionKind::FromF32 => Some(TYPE_ID_F32),
                    ConversionKind::FromF64 => Some(TYPE_ID_F64),
                };
                let source_binding = emit_simple_expression(
                    builder,
                    source,
                    expected_source_type,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                match target {
                    AssignTarget::Local(name) => {
                        let Some(local) = values_by_name.get(name).copied() else {
                            return Err(format!(
                                "conversion target '{}' is not a local binding",
                                name
                            ));
                        };
                        let converted = emit_conversion_assignment_value(
                            builder,
                            *kind,
                            source_binding,
                            local.type_id,
                            name,
                        )?;
                        builder.def_var(local.var, converted.value);
                    }
                    AssignTarget::GlobalPath(path) => {
                        let Some(path_type) = global_path_types.get(path).copied() else {
                            return Err(format!(
                                "unknown global path '{}' in current jit path",
                                path
                            ));
                        };
                        let converted = emit_conversion_assignment_value(
                            builder,
                            *kind,
                            source_binding,
                            path_type,
                            path,
                        )?;
                        emit_global_assignment(
                            builder,
                            runtime_call_refs,
                            type_table,
                            path,
                            path_type,
                            AssignOp::Set,
                            converted,
                        )?;
                    }
                    AssignTarget::IndexedPath {
                        collection_path,
                        index,
                        suffix,
                        nested_index,
                    } => {
                        let Some(collection_info) = collection_infos.get(collection_path) else {
                            return Err(format!(
                                "unknown indexed conversion collection '{}' in current jit path",
                                collection_path
                            ));
                        };
                        let (target_type, flat_info, index_binding) =
                            if let Some(nested_index) = nested_index {
                                let (flat_info, target_type, inner_len) =
                                    nested_fixed_lane_info(collection_info, suffix, type_table)?;
                                let flat_index = emit_nested_index_offset(
                                    builder,
                                    index,
                                    nested_index,
                                    collection_info.len,
                                    inner_len,
                                    collection_path,
                                    values_by_name,
                                    runtime_call_refs,
                                    internal_calls,
                                    call_signatures,
                                    type_table,
                                    global_path_types,
                                    constant_values,
                                    collection_infos,
                                    named_struct_field_types,
                                    foreach_bindings,
                                )?;
                                (target_type, flat_info, flat_index)
                            } else {
                                let target_type =
                                    resolve_collection_value_type(collection_info, suffix)?;
                                let index_binding = emit_simple_expression(
                                    builder,
                                    index,
                                    Some(TYPE_ID_I32),
                                    values_by_name,
                                    runtime_call_refs,
                                    internal_calls,
                                    call_signatures,
                                    type_table,
                                    global_path_types,
                                    constant_values,
                                    collection_infos,
                                    named_struct_field_types,
                                    foreach_bindings,
                                )?;
                                (target_type, collection_info.clone(), index_binding)
                            };
                        let target_name = format!("{collection_path}[...].{suffix}");
                        let converted = emit_conversion_assignment_value(
                            builder,
                            *kind,
                            source_binding,
                            target_type,
                            &target_name,
                        )?;
                        let bounds_proven = nested_index.is_some()
                            || static_index_bounds_proven(
                                index,
                                collection_info.len as usize,
                                values_by_name,
                                internal_calls.range_facts(),
                            );
                        emit_indexed_collection_assignment(
                            builder,
                            runtime_call_refs,
                            type_table,
                            collection_path,
                            &flat_info,
                            suffix,
                            index_binding,
                            bounds_proven,
                            AssignOp::Set,
                            converted,
                        )?;
                    }
                }
            }
            SimpleStmt::Expr(expression) => {
                if let SimpleExpr::Call {
                    target,
                    args,
                    resolved_target,
                    ..
                } = expression
                {
                    if let Some(resolved_target) = resolved_target {
                        let _ = emit_resolved_call(
                            builder,
                            target,
                            args,
                            resolved_target,
                            None,
                            values_by_name,
                            runtime_call_refs,
                            internal_calls,
                            call_signatures,
                            type_table,
                            global_path_types,
                            constant_values,
                            collection_infos,
                            named_struct_field_types,
                            foreach_bindings,
                        )?;
                        continue;
                    }
                    let handled = emit_host_print_call_statement(
                        builder,
                        runtime_call_refs,
                        internal_calls,
                        type_table,
                        target,
                        args,
                        values_by_name,
                        call_signatures,
                        global_path_types,
                        constant_values,
                        collection_infos,
                        named_struct_field_types,
                        foreach_bindings,
                    )?;
                    if handled {
                        continue;
                    }
                    if try_emit_typed_pool_call(
                        builder,
                        target,
                        args,
                        values_by_name,
                        runtime_call_refs,
                        internal_calls,
                        call_signatures,
                        type_table,
                        global_path_types,
                        constant_values,
                        collection_infos,
                        named_struct_field_types,
                        foreach_bindings,
                    )?
                    .is_some()
                    {
                        continue;
                    }
                    if try_emit_typed_queue_call(
                        builder,
                        target,
                        args,
                        values_by_name,
                        runtime_call_refs,
                        internal_calls,
                        call_signatures,
                        type_table,
                        global_path_types,
                        constant_values,
                        collection_infos,
                        named_struct_field_types,
                        foreach_bindings,
                    )?
                    .is_some()
                    {
                        continue;
                    }
                    if try_emit_typed_priority_queue_call(
                        builder,
                        target,
                        args,
                        values_by_name,
                        runtime_call_refs,
                        internal_calls,
                        call_signatures,
                        type_table,
                        global_path_types,
                        constant_values,
                        collection_infos,
                        named_struct_field_types,
                        foreach_bindings,
                    )?
                    .is_some()
                    {
                        continue;
                    }
                    if try_emit_typed_ring_buffer_call(
                        builder,
                        target,
                        args,
                        values_by_name,
                        runtime_call_refs,
                        internal_calls,
                        call_signatures,
                        type_table,
                        global_path_types,
                        constant_values,
                        collection_infos,
                        named_struct_field_types,
                        foreach_bindings,
                    )?
                    .is_some()
                    {
                        continue;
                    }
                    if try_emit_typed_stable_pool_call(
                        builder,
                        target,
                        args,
                        values_by_name,
                        runtime_call_refs,
                        internal_calls,
                        call_signatures,
                        type_table,
                        global_path_types,
                        constant_values,
                        collection_infos,
                        named_struct_field_types,
                        foreach_bindings,
                    )?
                    .is_some()
                    {
                        continue;
                    }
                    if try_emit_typed_map_call(
                        builder,
                        target,
                        args,
                        values_by_name,
                        runtime_call_refs,
                        internal_calls,
                        call_signatures,
                        type_table,
                        global_path_types,
                        constant_values,
                        collection_infos,
                        named_struct_field_types,
                        foreach_bindings,
                    )?
                    .is_some()
                    {
                        continue;
                    }
                    if try_emit_typed_set_call(
                        builder,
                        target,
                        args,
                        values_by_name,
                        runtime_call_refs,
                        internal_calls,
                        call_signatures,
                        type_table,
                        global_path_types,
                        constant_values,
                        collection_infos,
                        named_struct_field_types,
                        foreach_bindings,
                    )?
                    .is_some()
                    {
                        continue;
                    }
                    if try_emit_typed_grid_call(
                        builder,
                        target,
                        args,
                        values_by_name,
                        runtime_call_refs,
                        internal_calls,
                        call_signatures,
                        type_table,
                        global_path_types,
                        constant_values,
                        collection_infos,
                        named_struct_field_types,
                        foreach_bindings,
                    )?
                    .is_some()
                    {
                        continue;
                    }
                    if try_emit_typed_bitset_call(
                        builder,
                        target,
                        args,
                        values_by_name,
                        runtime_call_refs,
                        internal_calls,
                        call_signatures,
                        type_table,
                        global_path_types,
                        constant_values,
                        collection_infos,
                        named_struct_field_types,
                        foreach_bindings,
                    )?
                    .is_some()
                    {
                        continue;
                    }
                    let mut arg_values: Vec<Value> = Vec::with_capacity(args.len());
                    let mut unaddressable_array_argument: Option<String> = None;
                    let mut arg_types: Vec<TypeId> = Vec::with_capacity(args.len());
                    let expected_params =
                        unambiguous_call_params(target, args.len(), call_signatures);
                    for (arg_index, arg) in args.iter().enumerate() {
                        if let Some(struct_view) = try_emit_struct_view_value(
                            builder,
                            arg,
                            values_by_name,
                            runtime_call_refs,
                            internal_calls,
                            call_signatures,
                            type_table,
                            global_path_types,
                            constant_values,
                            collection_infos,
                            named_struct_field_types,
                            foreach_bindings,
                        )? {
                            arg_values.push(struct_view.base);
                            arg_values.push(struct_view.index);
                            arg_values.push(struct_view.len);
                            arg_types.push(struct_view.type_id);
                            continue;
                        }
                        if let Some((value, type_id)) = try_emit_struct_collection_value(
                            builder,
                            arg,
                            values_by_name,
                            runtime_call_refs,
                            internal_calls,
                            global_path_types,
                            type_table,
                            named_struct_field_types,
                        )? {
                            arg_values.push(value);
                            arg_types.push(type_id);
                            continue;
                        }
                        let binding = emit_simple_expression(
                            builder,
                            arg,
                            expected_params
                                .as_ref()
                                .and_then(|params| params.get(arg_index).copied()),
                            values_by_name,
                            runtime_call_refs,
                            internal_calls,
                            call_signatures,
                            type_table,
                            global_path_types,
                            constant_values,
                            collection_infos,
                            named_struct_field_types,
                            foreach_bindings,
                        )?;
                        arg_values.push(binding.value);
                        if is_address_array_type(binding.type_id, type_table) {
                            let words = emit_array_view_words(
                                builder,
                                arg,
                                binding.type_id,
                                binding.value,
                                values_by_name,
                                runtime_call_refs,
                                internal_calls,
                                constant_values,
                                type_table,
                            );
                            push_array_argument_words(
                                builder,
                                words,
                                &mut arg_values,
                                &mut unaddressable_array_argument,
                            );
                        }
                        arg_types.push(binding.type_id);
                    }
                    let signature = resolve_call_signature(
                        target,
                        &arg_types,
                        call_signatures,
                        type_table,
                        named_struct_field_types,
                    )?;
                    if signature.return_type == TYPE_ID_VOID {
                        if signature.extern_symbol.is_some() {
                            let _ = emit_extern_call_for_signature(
                                builder,
                                runtime_call_refs,
                                signature,
                                &arg_values,
                                type_table,
                                named_struct_field_types,
                            )?;
                        } else {
                            if let Some(error) = unaddressable_array_argument {
                                return Err(error);
                            }
                            let _ = emit_internal_call_for_signature(
                                builder,
                                runtime_call_refs,
                                internal_calls,
                                signature,
                                &arg_values,
                                &arg_types,
                                type_table,
                                named_struct_field_types,
                                target,
                            )?;
                        }
                        continue;
                    }
                }
                let _ = emit_simple_expression(
                    builder,
                    expression,
                    None,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
            }
            SimpleStmt::Continue => {
                let Some(loop_control) = loop_control else {
                    return Err("continue statement is only valid inside loops".to_string());
                };
                builder.ins().jump(loop_control.continue_block, &[]);
                return Ok(true);
            }
            SimpleStmt::Return(expression) => {
                let binding = emit_simple_expression(
                    builder,
                    expression,
                    Some(expected_return_type),
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                if !are_assignment_types_compatible(
                    expected_return_type,
                    binding.type_id,
                    type_table,
                ) {
                    let expected = type_table.type_info(expected_return_type).map_or_else(
                        || expected_return_type.to_string(),
                        |info| info.name.clone(),
                    );
                    let found = type_table
                        .type_info(binding.type_id)
                        .map_or_else(|| binding.type_id.to_string(), |info| info.name.clone());
                    return Err(format!(
                        "return expression expected {expected} but found {found}"
                    ));
                }
                let value = normalize_unsigned_value(
                    builder,
                    binding.value,
                    expected_return_type,
                    type_table,
                );
                if let Some(frame) = internal_calls.inline_frame() {
                    let result = frame
                        .result
                        .ok_or_else(|| "inlined void function returned a value".to_string())?;
                    builder.def_var(result, value);
                    builder.ins().jump(frame.exit_block, &[]);
                    return Ok(true);
                }
                if let Some(debug) = debug_refs {
                    emit_debug_frame_boundary(builder, debug.frame_leave, function_id);
                }
                if let Some(profile) = runtime_call_refs.profile.as_ref() {
                    emit_function_frame_boundary(builder, profile.frame_leave, function_id);
                }
                if is_address_array_type(expected_return_type, type_table) {
                    let words = emit_array_view_words(
                        builder,
                        expression,
                        binding.type_id,
                        binding.value,
                        values_by_name,
                        runtime_call_refs,
                        internal_calls,
                        constant_values,
                        type_table,
                    )?;
                    let record = internal_calls
                        .array_return_record()
                        .ok_or_else(|| "array return without a caller record".to_string())?;
                    ArrayReturnRecord::store(builder, record, words);
                    builder.ins().return_(&[value]);
                    return Ok(true);
                }
                builder.ins().return_(&[value]);
                return Ok(true);
            }
            SimpleStmt::ReturnVoid => {
                if expected_return_type == TYPE_ID_VOID {
                    if let Some(frame) = internal_calls.inline_frame() {
                        builder.ins().jump(frame.exit_block, &[]);
                        return Ok(true);
                    }
                    if let Some(debug) = debug_refs {
                        emit_debug_frame_boundary(builder, debug.frame_leave, function_id);
                    }
                    if let Some(profile) = runtime_call_refs.profile.as_ref() {
                        emit_function_frame_boundary(builder, profile.frame_leave, function_id);
                    }
                    builder.ins().return_(&[]);
                    return Ok(true);
                }
                return Err("void return statement is not allowed in non-void function".to_string());
            }
            SimpleStmt::If {
                condition,
                then_statements,
                else_statements,
            } => {
                // Only a direct positive receiver preflight can establish a
                // typed-collection proof.  The proof is an emitter-local
                // Cranelift value bundle; it is consumed by one matching
                // action in the then arm and never reaches the runtime ABI.
                let incoming_guard_proofs = internal_calls.typed_collection_guard_proofs();
                if let SimpleCondition::Expr(SimpleExpr::Call {
                    target,
                    args,
                    resolved_target,
                    ..
                }) = condition
                {
                    if resolved_target.is_none() && target.starts_with("can_") {
                        internal_calls.begin_typed_collection_guard_capture(target, args);
                    }
                }
                let condition_value = emit_simple_condition(
                    builder,
                    condition,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                let then_block = builder.create_block();
                let else_block = builder.create_block();
                let continue_block = builder.create_block();
                builder
                    .ins()
                    .brif(condition_value, then_block, &[], else_block, &[]);
                builder.seal_block(then_block);
                builder.switch_to_block(then_block);

                let expected_children = then_statements.len()
                    + else_statements
                        .as_ref()
                        .map_or(0, |statements| statements.len());
                let nested_debug = debug_statements.map(|debug| debug[index].children.as_slice());
                if nested_debug.is_some_and(|debug| debug.len() != expected_children) {
                    return Err("if debug metadata does not match branch statements".to_string());
                }
                let then_debug = nested_debug.map(|debug| &debug[..then_statements.len()]);
                let else_debug = nested_debug.map(|debug| &debug[then_statements.len()..]);

                let mut then_values = values_by_name.clone();
                let then_terminated = emit_simple_statements(
                    builder,
                    then_statements,
                    then_debug,
                    debug_refs,
                    function_id,
                    &mut then_values,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    native_pointer_type,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                    loop_control,
                    expected_return_type,
                    next_variable,
                )?;
                if !then_terminated {
                    builder.ins().jump(continue_block, &[]);
                }

                // A proof is scoped to the guarded then arm.  In particular,
                // the else arm must never inherit values computed by the
                // preflight.
                internal_calls.restore_typed_collection_guard_proofs(incoming_guard_proofs);
                builder.seal_block(else_block);
                builder.switch_to_block(else_block);
                let else_terminated = if let Some(else_statements) = else_statements {
                    let mut else_values = values_by_name.clone();
                    emit_simple_statements(
                        builder,
                        else_statements,
                        else_debug,
                        debug_refs,
                        function_id,
                        &mut else_values,
                        runtime_call_refs,
                        internal_calls,
                        call_signatures,
                        type_table,
                        native_pointer_type,
                        global_path_types,
                        constant_values,
                        collection_infos,
                        named_struct_field_types,
                        foreach_bindings,
                        loop_control,
                        expected_return_type,
                        next_variable,
                    )?
                } else {
                    false
                };
                if !else_terminated {
                    builder.ins().jump(continue_block, &[]);
                }
                if then_terminated && else_terminated {
                    internal_calls.clear_typed_collection_guard();
                    return Ok(true);
                }

                builder.seal_block(continue_block);
                builder.switch_to_block(continue_block);
                internal_calls.clear_typed_collection_guard();
            }
            SimpleStmt::For {
                init,
                condition,
                step,
                body_statements,
            } => {
                // A pre-loop proof cannot authorize a repeated action. Each
                // iteration must establish its own direct can_* guard.
                internal_calls.clear_typed_collection_guard();
                let mut loop_values = values_by_name.clone();
                emit_for_control_statement(
                    builder,
                    init.as_ref(),
                    function_id,
                    &mut loop_values,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    native_pointer_type,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                    expected_return_type,
                    next_variable,
                )?;

                // The condition is tested once before the loop and again after
                // each step, so an iteration ends in one conditional branch back
                // to the body instead of a jump to a test at the top. It is
                // evaluated exactly as often, and in the same order, as a test
                // at the top would be.
                let body_block = builder.create_block();
                let step_block = builder.create_block();
                let exit_block = builder.create_block();
                let loop_control = LoopControlContext {
                    continue_block: step_block,
                };

                let enter_loop = emit_simple_condition(
                    builder,
                    condition,
                    &loop_values,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                builder
                    .ins()
                    .brif(enter_loop, body_block, &[], exit_block, &[]);

                builder.switch_to_block(body_block);
                let body_terminated = emit_simple_statements(
                    builder,
                    body_statements,
                    debug_statements.map(|debug| debug[index].children.as_slice()),
                    debug_refs,
                    function_id,
                    &mut loop_values,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    native_pointer_type,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                    Some(&loop_control),
                    expected_return_type,
                    next_variable,
                )?;
                if !body_terminated {
                    builder.ins().jump(step_block, &[]);
                }

                builder.seal_block(step_block);
                builder.switch_to_block(step_block);
                emit_for_control_statement(
                    builder,
                    step.as_ref(),
                    function_id,
                    &mut loop_values,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    native_pointer_type,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                    expected_return_type,
                    next_variable,
                )?;
                let repeat_loop = emit_simple_condition(
                    builder,
                    condition,
                    &loop_values,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                builder
                    .ins()
                    .brif(repeat_loop, body_block, &[], exit_block, &[]);
                builder.seal_block(body_block);

                builder.seal_block(exit_block);
                builder.switch_to_block(exit_block);
            }
            SimpleStmt::Foreach {
                item_name,
                index_name,
                collection_path,
                body_statements,
            } => {
                // Foreach bodies repeat, so caller-owned proofs must be
                // established inside the body for each action.
                internal_calls.clear_typed_collection_guard();
                ensure_no_variable_shadowing(
                    item_name,
                    values_by_name,
                    foreach_bindings,
                    "foreach item binding",
                )?;
                if let Some(index_name) = index_name {
                    if index_name == item_name {
                        return Err(format!(
                            "foreach index binding '{}' shadows existing variable",
                            index_name
                        ));
                    }
                    ensure_no_variable_shadowing(
                        index_name,
                        values_by_name,
                        foreach_bindings,
                        "foreach index binding",
                    )?;
                }
                let (collection_info, collection_handle, collection_struct_type_id, owned_fixed) =
                    if let Some(local_collection) = values_by_name.get(collection_path).copied() {
                        let info = build_local_foreach_collection_info(
                            collection_path,
                            local_collection.type_id,
                            type_table,
                            named_struct_field_types,
                        )?;
                        let element_type =
                            type_table.indexed_element_type_id(local_collection.type_id);
                        let struct_type_id = element_type
                            .filter(|type_id| named_struct_field_types.contains_key(type_id));
                        (
                            info,
                            ForeachCollectionHandle::LocalVar(local_collection.var),
                            struct_type_id,
                            local_collection.owned_fixed,
                        )
                    } else {
                        let Some(collection_info) = collection_infos.get(collection_path) else {
                            return Err(format!(
                                "unknown foreach collection '{}' in current jit path",
                                collection_path
                            ));
                        };
                        let collection_type = global_path_types
                            .get(collection_path)
                            .copied()
                            .ok_or_else(|| {
                                format!(
                                    "unknown foreach collection '{}' in current jit path",
                                    collection_path
                                )
                            })?;
                        let element_type = type_table.indexed_element_type_id(collection_type);
                        let struct_type_id = element_type
                            .filter(|type_id| named_struct_field_types.contains_key(type_id));
                        (
                            collection_info.clone(),
                            ForeachCollectionHandle::PathHash(hash_global_path(collection_path)),
                            struct_type_id,
                            None,
                        )
                    };
                let initial_index_value = builder.ins().iconst(types::I32, 0);
                let index_var = declare_new_variable(
                    builder,
                    next_variable,
                    initial_index_value,
                    TYPE_ID_I32,
                    type_table,
                )?;

                // Cache collection field pointers once per foreach loop, so hot inner loops can
                // use direct loads/stores instead of calling runtime helpers on every iteration.
                let collection_hash_value =
                    emit_foreach_collection_handle_value(builder, collection_handle);
                let len_value = builder
                    .ins()
                    .iconst(types::I32, i64::from(collection_info.len));
                let mut loop_len_value = len_value;
                let mut i32_array_base_ptrs: BTreeMap<String, Value> = BTreeMap::new();
                let mut u8_array_base_ptrs: BTreeMap<String, Value> = BTreeMap::new();
                let mut u16_array_base_ptrs: BTreeMap<String, Value> = BTreeMap::new();
                let mut f32_array_base_ptrs: BTreeMap<String, Value> = BTreeMap::new();
                let mut f64_array_base_ptrs: BTreeMap<String, Value> = BTreeMap::new();
                // An array parameter or local view brings its own address and length.
                let local_array_view = values_by_name
                    .get(collection_path)
                    .and_then(|local| local.array_view);
                if let Some(view) = local_array_view {
                    loop_len_value = builder.use_var(view.len_var);
                    let data = builder.use_var(view.data_var);
                    let bases = match collection_info.element_type {
                        Some(TYPE_ID_F32) => &mut f32_array_base_ptrs,
                        Some(TYPE_ID_F64) => &mut f64_array_base_ptrs,
                        Some(TYPE_ID_U16) => &mut u16_array_base_ptrs,
                        Some(type_id) if is_u8_lane(type_table, type_id) => &mut u8_array_base_ptrs,
                        _ => &mut i32_array_base_ptrs,
                    };
                    bases.insert(String::new(), data);
                }
                if local_array_view.is_none()
                    && collection_info.element_type.is_some_and(|type_id| {
                        is_i32_abi_compatible_type(type_id, type_table)
                            && (owned_fixed.is_some()
                                || (!is_u8_lane(type_table, type_id) && type_id != TYPE_ID_U16))
                    })
                {
                    let direct = matches!(collection_handle, ForeachCollectionHandle::PathHash(_))
                        .then(|| runtime_call_refs.direct_storage.as_ref())
                        .flatten()
                        .and_then(|bindings| {
                            bindings
                                .arrays
                                .get(&(collection_path.clone(), String::new()))
                        })
                        .copied();
                    let base = if let Some(owned) = owned_fixed {
                        builder.ins().stack_addr(owned.pointer_type, owned.slot, 0)
                    } else if let Some(direct) = direct {
                        loop_len_value =
                            emit_bounded_direct_array_len(builder, direct, loop_len_value);
                        emit_direct_slot_data_ptr(builder, direct.slot)
                    } else {
                        let field_hash_value = builder.ins().iconst(types::I32, 0);
                        let call = builder.ins().call(
                            runtime_call_refs.global_i32_array_ptr,
                            &[collection_hash_value, field_hash_value, len_value],
                        );
                        builder.inst_results(call)[0]
                    };
                    i32_array_base_ptrs.insert(String::new(), base);
                }
                if local_array_view.is_none()
                    && collection_info
                        .element_type
                        .is_some_and(|type_id| is_u8_lane(type_table, type_id))
                {
                    if let Some(direct) =
                        matches!(collection_handle, ForeachCollectionHandle::PathHash(_))
                            .then(|| runtime_call_refs.direct_storage.as_ref())
                            .flatten()
                            .and_then(|bindings| {
                                bindings
                                    .arrays
                                    .get(&(collection_path.clone(), String::new()))
                            })
                            .copied()
                    {
                        loop_len_value =
                            emit_bounded_direct_array_len(builder, direct, loop_len_value);
                        u8_array_base_ptrs.insert(
                            String::new(),
                            emit_direct_slot_data_ptr(builder, direct.slot),
                        );
                    }
                }
                if local_array_view.is_none() && collection_info.element_type == Some(TYPE_ID_U16) {
                    if let Some(direct) =
                        matches!(collection_handle, ForeachCollectionHandle::PathHash(_))
                            .then(|| runtime_call_refs.direct_storage.as_ref())
                            .flatten()
                            .and_then(|bindings| {
                                bindings
                                    .arrays
                                    .get(&(collection_path.clone(), String::new()))
                            })
                            .copied()
                    {
                        loop_len_value =
                            emit_bounded_direct_array_len(builder, direct, loop_len_value);
                        u16_array_base_ptrs.insert(
                            String::new(),
                            emit_direct_slot_data_ptr(builder, direct.slot),
                        );
                    }
                }
                if local_array_view.is_none() && collection_info.element_type == Some(TYPE_ID_F32) {
                    let direct = matches!(collection_handle, ForeachCollectionHandle::PathHash(_))
                        .then(|| runtime_call_refs.direct_storage.as_ref())
                        .flatten()
                        .and_then(|bindings| {
                            bindings
                                .arrays
                                .get(&(collection_path.clone(), String::new()))
                        })
                        .copied();
                    let base = if let Some(owned) = owned_fixed {
                        builder.ins().stack_addr(owned.pointer_type, owned.slot, 0)
                    } else if let Some(direct) = direct {
                        loop_len_value =
                            emit_bounded_direct_array_len(builder, direct, loop_len_value);
                        emit_direct_slot_data_ptr(builder, direct.slot)
                    } else {
                        let field_hash_value = builder.ins().iconst(types::I32, 0);
                        let call = builder.ins().call(
                            runtime_call_refs.global_f32_array_ptr,
                            &[collection_hash_value, field_hash_value, len_value],
                        );
                        builder.inst_results(call)[0]
                    };
                    f32_array_base_ptrs.insert(String::new(), base);
                }
                if local_array_view.is_none() && collection_info.element_type == Some(TYPE_ID_F64) {
                    let direct = matches!(collection_handle, ForeachCollectionHandle::PathHash(_))
                        .then(|| runtime_call_refs.direct_storage.as_ref())
                        .flatten()
                        .and_then(|bindings| {
                            bindings
                                .arrays
                                .get(&(collection_path.clone(), String::new()))
                        })
                        .copied();
                    let base = if let Some(owned) = owned_fixed {
                        builder.ins().stack_addr(owned.pointer_type, owned.slot, 0)
                    } else if let Some(direct) = direct {
                        loop_len_value =
                            emit_bounded_direct_array_len(builder, direct, loop_len_value);
                        emit_direct_slot_data_ptr(builder, direct.slot)
                    } else {
                        let field_hash_value = builder.ins().iconst(types::I32, 0);
                        let call = builder.ins().call(
                            runtime_call_refs.global_f64_array_ptr,
                            &[collection_hash_value, field_hash_value, len_value],
                        );
                        builder.inst_results(call)[0]
                    };
                    f64_array_base_ptrs.insert(String::new(), base);
                }
                for (suffix, type_id) in &collection_info.field_types {
                    // A struct-array parameter's lanes come from its descriptor.
                    if let (ForeachCollectionHandle::LocalVar(var), Some(struct_type)) =
                        (collection_handle, collection_struct_type_id)
                    {
                        let entry =
                            view_field_entry(named_struct_field_types, struct_type, suffix)?;
                        let desc = builder.use_var(var);
                        let base = emit_view_field_data(builder, runtime_call_refs, desc, entry)?;
                        if is_u8_lane(type_table, *type_id) {
                            u8_array_base_ptrs.insert(suffix.clone(), base);
                        } else if *type_id == TYPE_ID_U16 {
                            u16_array_base_ptrs.insert(suffix.clone(), base);
                        } else if *type_id == TYPE_ID_F32 {
                            f32_array_base_ptrs.insert(suffix.clone(), base);
                        } else if *type_id == TYPE_ID_F64 {
                            f64_array_base_ptrs.insert(suffix.clone(), base);
                        } else if is_i32_abi_compatible_type(*type_id, type_table) {
                            i32_array_base_ptrs.insert(suffix.clone(), base);
                        } else {
                            return Err(format!(
                                "foreach over '{collection_path}' cannot address field '{suffix}'"
                            ));
                        }
                        continue;
                    }
                    let field_hash = hash_foreach_field_suffix(suffix);
                    let field_hash_value = builder.ins().iconst(types::I32, i64::from(field_hash));
                    let direct = matches!(collection_handle, ForeachCollectionHandle::PathHash(_))
                        .then(|| runtime_call_refs.direct_storage.as_ref())
                        .flatten()
                        .and_then(|bindings| {
                            bindings
                                .arrays
                                .get(&(collection_path.clone(), suffix.clone()))
                        })
                        .copied();
                    if is_i32_abi_compatible_type(*type_id, type_table)
                        && !is_u8_lane(type_table, *type_id)
                        && *type_id != TYPE_ID_U16
                    {
                        let base = if let Some(direct) = direct {
                            loop_len_value =
                                emit_bounded_direct_array_len(builder, direct, loop_len_value);
                            emit_direct_slot_data_ptr(builder, direct.slot)
                        } else {
                            let call = builder.ins().call(
                                runtime_call_refs.global_i32_array_ptr,
                                &[collection_hash_value, field_hash_value, len_value],
                            );
                            builder.inst_results(call)[0]
                        };
                        i32_array_base_ptrs.insert(suffix.clone(), base);
                    } else if is_u8_lane(type_table, *type_id) {
                        if let Some(direct) = direct {
                            loop_len_value =
                                emit_bounded_direct_array_len(builder, direct, loop_len_value);
                            u8_array_base_ptrs.insert(
                                suffix.clone(),
                                emit_direct_slot_data_ptr(builder, direct.slot),
                            );
                        }
                    } else if *type_id == TYPE_ID_U16 {
                        if let Some(direct) = direct {
                            loop_len_value =
                                emit_bounded_direct_array_len(builder, direct, loop_len_value);
                            u16_array_base_ptrs.insert(
                                suffix.clone(),
                                emit_direct_slot_data_ptr(builder, direct.slot),
                            );
                        }
                    } else if *type_id == TYPE_ID_F32 {
                        let base = if let Some(direct) = direct {
                            loop_len_value =
                                emit_bounded_direct_array_len(builder, direct, loop_len_value);
                            emit_direct_slot_data_ptr(builder, direct.slot)
                        } else {
                            let call = builder.ins().call(
                                runtime_call_refs.global_f32_array_ptr,
                                &[collection_hash_value, field_hash_value, len_value],
                            );
                            builder.inst_results(call)[0]
                        };
                        f32_array_base_ptrs.insert(suffix.clone(), base);
                    } else if *type_id == TYPE_ID_F64 {
                        let base = if let Some(direct) = direct {
                            loop_len_value =
                                emit_bounded_direct_array_len(builder, direct, loop_len_value);
                            emit_direct_slot_data_ptr(builder, direct.slot)
                        } else {
                            let call = builder.ins().call(
                                runtime_call_refs.global_f64_array_ptr,
                                &[collection_hash_value, field_hash_value, len_value],
                            );
                            builder.inst_results(call)[0]
                        };
                        f64_array_base_ptrs.insert(suffix.clone(), base);
                    }
                }

                let mut loop_values = values_by_name.clone();
                if let Some(index_name) = index_name {
                    loop_values.insert(
                        index_name.clone(),
                        LocalBinding {
                            var: index_var,
                            type_id: TYPE_ID_I32,
                            struct_view: None,
                            owned_fixed: None,
                            array_view: None,
                            proven_index_upper: Some(collection_info.len as usize),
                        },
                    );
                }
                let cache_fields = if debug_refs.is_none()
                    && runtime_call_refs.profile.is_none()
                    && collection_info.element_type.is_none()
                {
                    collect_safe_foreach_field_reads(
                        body_statements,
                        item_name,
                        index_name.as_deref(),
                        collection_path,
                        &collection_info.field_types,
                        &loop_values,
                        global_path_types,
                        type_table,
                        named_struct_field_types,
                    )
                } else {
                    None
                };
                let mut cached_field_vars = BTreeMap::new();
                if let Some(cache_fields) = cache_fields {
                    for field in cache_fields {
                        let field_type = collection_info
                            .field_types
                            .get(&field)
                            .copied()
                            .ok_or_else(|| {
                                format!("missing foreach field type for cache field '{field}'")
                            })?;
                        let variable = next_variable_index(next_variable)?;
                        builder
                            .declare_var(variable, clif_type_for_type_id(field_type, type_table)?);
                        cached_field_vars.insert(field, variable);
                    }
                }
                let mut loop_foreach_bindings = foreach_bindings.clone();
                loop_foreach_bindings.insert(
                    item_name.clone(),
                    ForeachBinding {
                        collection_handle,
                        index_var,
                        len: collection_info.len,
                        element_type: collection_info.element_type,
                        struct_type_id: collection_struct_type_id,
                        field_types: collection_info.field_types.clone(),
                        cached_field_vars,
                        initialized_cached_fields: Rc::new(RefCell::new(BTreeSet::new())),
                        u8_array_base_ptrs,
                        u16_array_base_ptrs,
                        i32_array_base_ptrs,
                        f32_array_base_ptrs,
                        f64_array_base_ptrs,
                    },
                );

                // Tested once before the loop and again after each increment,
                // as for `for` loops above.
                let body_block = builder.create_block();
                let step_block = builder.create_block();
                let exit_block = builder.create_block();
                let loop_control = LoopControlContext {
                    continue_block: step_block,
                };

                let index_value = builder.use_var(index_var);
                let enter_loop =
                    builder
                        .ins()
                        .icmp(IntCC::SignedLessThan, index_value, loop_len_value);
                builder
                    .ins()
                    .brif(enter_loop, body_block, &[], exit_block, &[]);

                builder.switch_to_block(body_block);
                let body_terminated = emit_simple_statements(
                    builder,
                    body_statements,
                    debug_statements.map(|debug| debug[index].children.as_slice()),
                    debug_refs,
                    function_id,
                    &mut loop_values,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    native_pointer_type,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    &loop_foreach_bindings,
                    Some(&loop_control),
                    expected_return_type,
                    next_variable,
                )?;
                if !body_terminated {
                    builder.ins().jump(step_block, &[]);
                }

                builder.seal_block(step_block);
                builder.switch_to_block(step_block);
                let current_index = builder.use_var(index_var);
                let next_index = builder.ins().iadd_imm(current_index, 1);
                builder.def_var(index_var, next_index);
                let repeat_loop =
                    builder
                        .ins()
                        .icmp(IntCC::SignedLessThan, next_index, loop_len_value);
                builder
                    .ins()
                    .brif(repeat_loop, body_block, &[], exit_block, &[]);
                builder.seal_block(body_block);

                builder.seal_block(exit_block);
                builder.switch_to_block(exit_block);
            }
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn try_emit_owned_fixed_array_compound_assignment(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    type_table: &TypeTable,
    target: &AssignTarget,
    op: AssignOp,
    expression: &SimpleExpr,
    values_by_name: &BTreeMap<String, LocalBinding>,
    call_signatures: &CallSignatureMap,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<bool, String> {
    if op == AssignOp::Set {
        return Ok(false);
    }
    let AssignTarget::IndexedPath {
        collection_path,
        index,
        suffix,
        ..
    } = target
    else {
        return Ok(false);
    };
    if !suffix.is_empty() {
        return Ok(false);
    }
    let Some(owned) = values_by_name
        .get(collection_path)
        .and_then(|binding| binding.owned_fixed)
    else {
        return Ok(false);
    };

    // Compound assignment evaluates the target index and old element exactly
    // once before evaluating the right-hand side on every backend.
    let index_binding = emit_simple_expression(
        builder,
        index,
        Some(TYPE_ID_I32),
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    let index_binding = normalize_index_binding(index_binding, type_table)?;
    let address = emit_owned_fixed_array_address(builder, owned, index_binding.value);
    let lane_type = clif_type_for_type_id(owned.element_type, type_table)?;
    let lhs = builder.ins().load(lane_type, MemFlags::new(), address, 0);
    let rhs = emit_simple_expression(
        builder,
        expression,
        Some(owned.element_type),
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    if !are_assignment_types_compatible(owned.element_type, rhs.type_id, type_table) {
        return Err(format!(
            "local fixed-array assignment type mismatch for '{collection_path}[...]': target type {}, expression type {}",
            owned.element_type, rhs.type_id
        ));
    }
    let value = if owned.element_type == TYPE_ID_BOOL {
        return Err(format!(
            "bool local fixed-array element '{collection_path}[...]' only supports '=' assignment"
        ));
    } else if type_table.is_integer(owned.element_type) {
        emit_integer_assignment_value(
            builder,
            Some(lhs),
            rhs.value,
            op,
            type_table,
            owned.element_type,
        )
    } else if owned.element_type == TYPE_ID_F32 || owned.element_type == TYPE_ID_F64 {
        match op {
            AssignOp::Add => builder.ins().fadd(lhs, rhs.value),
            AssignOp::Sub => builder.ins().fsub(lhs, rhs.value),
            AssignOp::Mul => builder.ins().fmul(lhs, rhs.value),
            AssignOp::Div => builder.ins().fdiv(lhs, rhs.value),
            AssignOp::Mod => {
                return Err(format!(
                    "'%=' is unsupported for local fixed-array element '{collection_path}[...]'"
                ));
            }
            AssignOp::Set => unreachable!("set was handled before target evaluation"),
        }
    } else {
        return Err(format!(
            "unsupported local fixed-array element type {} for compound assignment",
            owned.element_type
        ));
    };
    builder.ins().store(MemFlags::new(), value, address, 0);
    Ok(true)
}

fn owned_fixed_array_layout(
    type_id: TypeId,
    type_table: &TypeTable,
) -> Result<Option<(TypeId, i32, i32, Type)>, String> {
    if type_table.type_info(type_id).map(|info| info.category) != Some(TypeCategory::ArrayFixed) {
        return Ok(None);
    }
    let Some(element_type) = type_table.indexed_element_type_id(type_id) else {
        return Ok(None);
    };
    let Some(len) = type_table.fixed_collection_len(type_id) else {
        return Ok(None);
    };
    let lane_type = clif_type_for_type_id(element_type, type_table)?;
    if !matches!(lane_type, types::I32 | types::F32 | types::F64) {
        return Err(format!(
            "local fixed array element type {element_type} has unsupported native lane {lane_type}"
        ));
    }
    let stride = i32::try_from(lane_type.bytes())
        .map_err(|_| format!("local fixed array element type {element_type} is too wide"))?;
    Ok(Some((element_type, len, stride, lane_type)))
}

pub(crate) fn emit_conversion_assignment_value(
    builder: &mut FunctionBuilder<'_>,
    kind: ConversionKind,
    source: ValueBinding,
    target_type: TypeId,
    target_name: &str,
) -> Result<ValueBinding, String> {
    match kind {
        ConversionKind::FromI32 => {
            if source.type_id != TYPE_ID_I32 {
                return Err("from_i32 source expression must be i32".to_string());
            }
            if target_type == TYPE_ID_F32 {
                return Ok(ValueBinding {
                    value: builder.ins().fcvt_from_sint(types::F32, source.value),
                    type_id: TYPE_ID_F32,
                });
            }
            if target_type == TYPE_ID_F64 {
                return Ok(ValueBinding {
                    value: builder.ins().fcvt_from_sint(types::F64, source.value),
                    type_id: TYPE_ID_F64,
                });
            }
            Err(format!(
                "from_i32 target '{}' must be f32 or f64",
                target_name
            ))
        }
        ConversionKind::FromF32 => {
            if source.type_id != TYPE_ID_F32 {
                return Err("from_f32 source expression must be f32".to_string());
            }
            if target_type == TYPE_ID_I32 {
                return Ok(ValueBinding {
                    value: builder.ins().fcvt_to_sint(types::I32, source.value),
                    type_id: TYPE_ID_I32,
                });
            }
            if target_type == TYPE_ID_F64 {
                return Ok(ValueBinding {
                    value: builder.ins().fpromote(types::F64, source.value),
                    type_id: TYPE_ID_F64,
                });
            }
            Err(format!(
                "from_f32 target '{}' must be i32 or f64",
                target_name
            ))
        }
        ConversionKind::FromF64 => {
            if source.type_id != TYPE_ID_F64 {
                return Err("from_f64 source expression must be f64".to_string());
            }
            if target_type == TYPE_ID_I32 {
                return Ok(ValueBinding {
                    value: builder.ins().fcvt_to_sint(types::I32, source.value),
                    type_id: TYPE_ID_I32,
                });
            }
            if target_type == TYPE_ID_F32 {
                return Ok(ValueBinding {
                    value: builder.ins().fdemote(types::F32, source.value),
                    type_id: TYPE_ID_F32,
                });
            }
            Err(format!(
                "from_f64 target '{}' must be i32 or f32",
                target_name
            ))
        }
    }
}

pub(crate) fn emit_for_control_statement(
    builder: &mut FunctionBuilder<'_>,
    statement: &SimpleStmt,
    function_id: FunctionId,
    values_by_name: &mut BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    native_pointer_type: Type,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
    expected_return_type: TypeId,
    next_variable: &Cell<u32>,
) -> Result<(), String> {
    match statement {
        SimpleStmt::Noop => Ok(()),
        SimpleStmt::Let { .. }
        | SimpleStmt::Assign { .. }
        | SimpleStmt::Convert { .. }
        | SimpleStmt::Expr(_) => {
            let terminated = emit_simple_statements(
                builder,
                std::slice::from_ref(statement),
                None,
                None,
                function_id,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                native_pointer_type,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
                None,
                expected_return_type,
                next_variable,
            )?;
            if terminated {
                return Err("for-loop control statement cannot terminate function".to_string());
            }
            Ok(())
        }
        other => Err(format!(
            "unsupported for-loop control statement in current jit path: {:?}",
            other
        )),
    }
}

fn collect_call_targets(statements: &[SimpleStmt], targets: &mut BTreeSet<String>) {
    walk_hir(statements, &mut |node| {
        if let HirNode::Expression(SimpleExpr::Call { target, .. }) = node {
            targets.insert(target.clone());
        }
    });
}

/// Call targets of `statements` and of every body that can be inlined into
/// them, so the function imports each helper an expansion may reference.
fn collect_call_targets_with_inlined(
    statements: &[SimpleStmt],
    inline_bodies: Option<&InlineBodies>,
) -> BTreeSet<String> {
    let mut targets = BTreeSet::new();
    collect_call_targets(statements, &mut targets);
    let Some(bodies) = inline_bodies else {
        return targets;
    };
    let mut seen = HashSet::new();
    let mut pending = Vec::new();
    let mut callees = |statements: &[SimpleStmt], pending: &mut Vec<FunctionId>| {
        walk_hir(statements, &mut |node| {
            if let HirNode::Expression(SimpleExpr::Call {
                resolved_target: Some(ResolvedCallTarget::Function(function_id)),
                ..
            }) = node
            {
                if bodies.contains_key(function_id) && seen.insert(*function_id) {
                    pending.push(*function_id);
                }
            }
        });
    };
    callees(statements, &mut pending);
    while let Some(function_id) = pending.pop() {
        let body = &bodies[&function_id];
        collect_call_targets(&body.statements, &mut targets);
        callees(&body.statements, &mut pending);
    }
    targets
}

/// An array of structs used as a value (a call argument): its collection
/// descriptor. A global array names its own; a parameter already holds one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_emit_struct_collection_value(
    builder: &mut FunctionBuilder<'_>,
    expression: &SimpleExpr,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    global_path_types: &GlobalPathTypeMap,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> Result<Option<(Value, TypeId)>, String> {
    let SimpleExpr::Identifier(name) = expression else {
        return Ok(None);
    };
    if let Some(local) = values_by_name.get(name) {
        return Ok(
            struct_collection_element(local.type_id, type_table, named_struct_field_types)
                .map(|_| (builder.use_var(local.var), local.type_id)),
        );
    }
    let Some(type_id) = global_path_types.get(name).copied() else {
        return Ok(None);
    };
    if struct_collection_element(type_id, type_table, named_struct_field_types).is_none() {
        return Ok(None);
    }
    let desc = emit_view_descriptor(builder, runtime_call_refs, internal_calls, name)?;
    Ok(Some((desc, type_id)))
}

/// Address of `collection[index].suffix` for an array-of-structs value held as a
/// descriptor, with the index checked against the descriptor's length.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_struct_collection_element_address(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    named_struct_field_types: &NamedStructFieldTypeMap,
    type_table: &TypeTable,
    element_type: TypeId,
    desc: Value,
    index: Value,
    suffix: &str,
) -> Result<(Value, TypeId), String> {
    if suffix.is_empty() {
        return Err(
            "local indexed collection access requires field path for struct elements".to_string(),
        );
    }
    let field_type = named_struct_field_types
        .get(&element_type)
        .and_then(|fields| fields.get(suffix))
        .copied()
        .ok_or_else(|| format!("unknown local indexed collection field path '{suffix}'"))?;
    let width = view_field_width(field_type, type_table)?;
    let entry = view_field_entry(named_struct_field_types, element_type, suffix)?;
    let len = emit_view_descriptor_len(builder, desc);
    emit_array_bounds_trap(builder, index, len, true);
    let data = emit_view_field_data(builder, runtime_call_refs, desc, entry)?;
    let index = builder.ins().sextend(types::I64, index);
    let offset = builder.ins().imul_imm(index, width);
    Ok((builder.ins().iadd(data, offset), field_type))
}

pub(crate) fn try_emit_struct_view_value(
    builder: &mut FunctionBuilder<'_>,
    expression: &SimpleExpr,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<Option<StructViewValue>, String> {
    match expression {
        SimpleExpr::Identifier(name) => {
            if let Some(local) = values_by_name.get(name).copied() {
                if is_struct_view_type(local.type_id, named_struct_field_types) {
                    let Some(struct_view) = local.struct_view else {
                        return Err(format!(
                            "struct local '{}' is missing struct view metadata in current jit path",
                            name
                        ));
                    };
                    return Ok(Some(StructViewValue {
                        type_id: local.type_id,
                        base: builder.use_var(local.var),
                        index: builder.use_var(struct_view.index_var),
                        len: builder.use_var(struct_view.len_var),
                        len_non_negative: struct_view.len_non_negative,
                        storage_kind: struct_view.storage_kind,
                        bounds_proven: struct_view.bounds_proven,
                    }));
                }
            }
            if let Some(binding) = foreach_bindings.get(name) {
                if let Some(struct_type_id) = binding.struct_type_id {
                    let base = match binding.collection_handle {
                        ForeachCollectionHandle::PathHash(hash) => emit_view_descriptor_for_hash(
                            builder,
                            runtime_call_refs,
                            internal_calls,
                            hash,
                        )?,
                        // A struct-array parameter already holds its collection descriptor.
                        ForeachCollectionHandle::LocalVar(var) => builder.use_var(var),
                    };
                    let index = builder.use_var(binding.index_var);
                    let len = builder.ins().iconst(types::I32, i64::from(binding.len));
                    return Ok(Some(StructViewValue {
                        type_id: struct_type_id,
                        base,
                        index,
                        len,
                        len_non_negative: true,
                        storage_kind: StructViewStorageKind::Soa,
                        bounds_proven: true,
                    }));
                }
            }
            if let Some(path_type) = global_path_types.get(name).copied() {
                if is_struct_view_type(path_type, named_struct_field_types) {
                    let base =
                        emit_view_descriptor(builder, runtime_call_refs, internal_calls, name)?;
                    // A whole struct is a collection of one element.
                    let index = builder.ins().iconst(types::I32, 0);
                    let len = builder.ins().iconst(types::I32, 1);
                    return Ok(Some(StructViewValue {
                        type_id: path_type,
                        base,
                        index,
                        len,
                        len_non_negative: true,
                        storage_kind: StructViewStorageKind::Aos,
                        bounds_proven: true,
                    }));
                }
            }
            Ok(None)
        }
        SimpleExpr::IndexedPath {
            collection_path,
            index,
            suffix,
            ..
        } => {
            if !suffix.is_empty() {
                return Ok(None);
            }

            let (collection_handle, collection_type_id, known_len) =
                if let Some(local_collection) = values_by_name.get(collection_path).copied() {
                    let len = type_table.fixed_collection_len(local_collection.type_id);
                    (
                        Some(builder.use_var(local_collection.var)),
                        local_collection.type_id,
                        len,
                    )
                } else {
                    let Some(collection_type_id) = global_path_types.get(collection_path).copied()
                    else {
                        return Ok(None);
                    };
                    let len = collection_infos
                        .get(collection_path)
                        .map(|info| info.len)
                        .or_else(|| type_table.fixed_collection_len(collection_type_id));
                    (None, collection_type_id, len)
                };

            let Some(element_type_id) = type_table.indexed_element_type_id(collection_type_id)
            else {
                return Ok(None);
            };
            if !is_struct_view_type(element_type_id, named_struct_field_types) {
                return Ok(None);
            }
            let collection_handle = match collection_handle {
                Some(handle) => handle,
                None => emit_view_descriptor(
                    builder,
                    runtime_call_refs,
                    internal_calls,
                    collection_path,
                )?,
            };

            let index_binding = emit_simple_expression(
                builder,
                index,
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            let index_binding = normalize_index_binding(index_binding, type_table)?;

            let len_value = if let Some(known_len) = known_len {
                builder.ins().iconst(types::I32, i64::from(known_len))
            } else {
                emit_view_descriptor_len(builder, collection_handle)
            };

            Ok(Some(StructViewValue {
                type_id: element_type_id,
                base: collection_handle,
                index: index_binding.value,
                len: len_value,
                len_non_negative: known_len.is_some(),
                storage_kind: StructViewStorageKind::Soa,
                bounds_proven: known_len.is_some_and(|len| {
                    static_index_bounds_proven(
                        index,
                        len as usize,
                        values_by_name,
                        internal_calls.range_facts(),
                    )
                }),
            }))
        }
        _ => Ok(None),
    }
}

#[derive(Clone, Copy)]
enum TypedPoolCallResult {
    Value(ValueBinding),
    Void,
}

#[derive(Clone, Copy)]
enum TypedPoolCallKind {
    Push,
    Remove,
    Count,
    Capacity,
    Clear,
    CanPush,
    CanRemove,
}

impl TypedPoolCallKind {
    fn from_target(target: &str) -> Option<Self> {
        match target {
            "push" => Some(Self::Push),
            "remove" => Some(Self::Remove),
            "count" => Some(Self::Count),
            "capacity" => Some(Self::Capacity),
            "clear" => Some(Self::Clear),
            "can_push" => Some(Self::CanPush),
            "can_remove" => Some(Self::CanRemove),
            _ => None,
        }
    }

    fn expected_arity(self) -> usize {
        match self {
            Self::Push => 2,
            Self::Remove | Self::CanRemove => 2,
            Self::Count | Self::Capacity | Self::Clear | Self::CanPush => 1,
        }
    }
}

fn is_typed_collection_receiver(
    args: &[SimpleExpr],
    values_by_name: &BTreeMap<String, LocalBinding>,
    global_path_types: &GlobalPathTypeMap,
    type_table: &TypeTable,
    expected_kind: TypedCollectionKind,
) -> Result<bool, String> {
    let Some(SimpleExpr::Identifier(path)) = args.first() else {
        return Ok(false);
    };
    let root = path.split('.').next().unwrap_or(path);
    if values_by_name.contains_key(root) {
        return Ok(false);
    }
    let Some(type_id) = global_path_types.get(path).copied() else {
        return Ok(false);
    };
    if !type_table.is_typed_collection_type(type_id) {
        return Ok(false);
    }
    let Some(type_name) = type_table.type_info(type_id).map(|info| info.name.as_str()) else {
        return Ok(false);
    };
    Ok(type_table
        .parse_typed_collection_descriptor(type_name)?
        .is_some_and(|descriptor| descriptor.kind == expected_kind))
}

fn typed_pool_storage_bindings(
    target: &str,
    args: &[SimpleExpr],
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    global_path_types: &GlobalPathTypeMap,
    type_table: &TypeTable,
) -> Result<(String, usize, DirectStorageRef, DirectArrayStorageRef), String> {
    let Some(SimpleExpr::Identifier(path)) = args.first() else {
        return Err(format!(
            "{target} first argument must be an exact persistent typed collection path"
        ));
    };
    let root = path.split('.').next().unwrap_or(path);
    if values_by_name.contains_key(root) {
        return Err(format!(
            "{target} first argument must be an exact persistent typed collection path"
        ));
    }
    let type_id = global_path_types.get(path).copied().ok_or_else(|| {
        format!(
            "{target} first argument '{}' is not a persistent typed collection path",
            path
        )
    })?;
    if !type_table.is_typed_collection_type(type_id) {
        return Err(format!(
            "{target} requires persistent pool path '{}', found non-typed state type {}",
            path, type_id
        ));
    }
    let type_name = type_table
        .type_info(type_id)
        .map(|info| info.name.as_str())
        .ok_or_else(|| format!("{target} path '{}' has unknown type {}", path, type_id))?;
    let descriptor = type_table
        .parse_typed_collection_descriptor(type_name)?
        .ok_or_else(|| {
            format!(
                "{target} path '{}' has no compiler-owned typed collection descriptor",
                path
            )
        })?;
    if descriptor.kind != TypedCollectionKind::Pool {
        return Err(format!(
            "{target} requires persistent pool path '{}', found {}",
            path,
            descriptor.kind_name()
        ));
    }
    if descriptor.element_type != Some(TYPE_ID_I32) {
        return Err(format!(
            "{target} requires pool path '{}' with i32 payload",
            path
        ));
    }
    let capacity = usize::try_from(descriptor.capacity).map_err(|_| {
        format!(
            "{target} pool path '{}' capacity {} does not fit the target index type",
            path, descriptor.capacity
        )
    })?;
    let direct_storage = runtime_call_refs.direct_storage.as_ref().ok_or_else(|| {
        format!(
            "{target} for typed pool '{}' requires direct storage bindings",
            path
        )
    })?;
    let count_path = format!("{path}.count");
    let count = direct_storage
        .scalars
        .get(&count_path)
        .copied()
        .ok_or_else(|| {
            format!(
                "{target} for typed pool '{}' is missing direct scalar binding '{}.count'",
                path, path
            )
        })?;
    let values = direct_storage
        .arrays
        .get(&(path.to_string(), String::from("values")))
        .copied()
        .ok_or_else(|| {
            format!(
                "{target} for typed pool '{}' is missing direct array binding '{}.values'",
                path, path
            )
        })?;
    if values.storage_bytes != 4 || values.static_len != Some(capacity) {
        return Err(format!(
            "{target} for typed pool '{}' requires an i32 values binding with static length {}, found {} bytes and length {:?}",
            path, capacity, values.storage_bytes, values.static_len
        ));
    }
    Ok((path.clone(), capacity, count, values))
}

fn emit_direct_i32_store(
    builder: &mut FunctionBuilder<'_>,
    slot_ref: DirectStorageRef,
    value: Value,
) {
    let data = emit_direct_slot_data_ptr(builder, slot_ref);
    builder.ins().store(MemFlags::new(), value, data, 0);
}

fn emit_typed_pool_push_fast(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    values_ref: DirectArrayStorageRef,
    count: Value,
    value: Value,
) -> Result<ValueBinding, String> {
    emit_direct_array_store(
        builder,
        values_ref.slot,
        count,
        value,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let next_count = builder.ins().iadd_imm(count, 1);
    emit_direct_i32_store(builder, count_ref, next_count);
    Ok(ValueBinding {
        value: count,
        type_id: TYPE_ID_I32,
    })
}

fn emit_typed_pool_remove_fast(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    values_ref: DirectArrayStorageRef,
    count: Value,
    index: Value,
    type_table: &TypeTable,
) -> Result<(), String> {
    let last_index = builder.ins().iadd_imm(count, -1);
    let removing_last = builder.ins().icmp(IntCC::Equal, index, last_index);
    let zero_last_block = builder.create_block();
    let move_last_block = builder.create_block();
    let merge_block = builder.create_block();
    builder
        .ins()
        .brif(removing_last, zero_last_block, &[], move_last_block, &[]);

    builder.seal_block(move_last_block);
    builder.switch_to_block(move_last_block);
    let moved_value = emit_direct_array_load(
        builder,
        values_ref.slot,
        last_index,
        TYPE_ID_I32,
        type_table,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        values_ref.slot,
        index,
        moved_value,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    builder.ins().jump(zero_last_block, &[]);

    builder.seal_block(zero_last_block);
    builder.switch_to_block(zero_last_block);
    let zero = builder.ins().iconst(types::I32, 0);
    emit_direct_array_store(
        builder,
        values_ref.slot,
        last_index,
        zero,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    emit_direct_i32_store(builder, count_ref, last_index);
    builder.ins().jump(merge_block, &[]);

    builder.seal_block(merge_block);
    builder.switch_to_block(merge_block);
    Ok(())
}

fn emit_typed_pool_clear(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    values_ref: DirectArrayStorageRef,
    capacity: usize,
) -> Result<(), String> {
    let zero = builder.ins().iconst(types::I32, 0);
    emit_direct_i32_store(builder, count_ref, zero);
    if capacity == 0 {
        return Ok(());
    }
    let capacity_i32 = i32::try_from(capacity)
        .map_err(|_| format!("typed pool capacity {capacity} exceeds i32 operation range"))?;
    let condition_block = builder.create_block();
    let body_block = builder.create_block();
    let exit_block = builder.create_block();
    builder.append_block_param(condition_block, types::I32);
    builder.ins().jump(condition_block, &[zero]);

    builder.switch_to_block(condition_block);
    let index = builder.block_params(condition_block)[0];
    let more = builder
        .ins()
        .icmp_imm(IntCC::SignedLessThan, index, i64::from(capacity_i32));
    builder.ins().brif(more, body_block, &[], exit_block, &[]);

    builder.seal_block(body_block);
    builder.switch_to_block(body_block);
    emit_direct_array_store(
        builder,
        values_ref.slot,
        index,
        zero,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let next = builder.ins().iadd_imm(index, 1);
    builder.ins().jump(condition_block, &[next]);
    builder.seal_block(condition_block);

    builder.seal_block(exit_block);
    builder.switch_to_block(exit_block);
    Ok(())
}

#[derive(Clone, Copy)]
enum TypedCircularCallResult {
    Value(ValueBinding),
    Void,
}

#[derive(Clone, Copy)]
enum TypedQueueCallKind {
    Push,
    Pop,
    Peek,
    PhysicalIndex,
    CanPush,
    CanPop,
    CanPeek,
    Count,
    Capacity,
    Clear,
    OverwriteOldest,
}

impl TypedQueueCallKind {
    fn from_target(target: &str) -> Option<Self> {
        match target {
            "push" => Some(Self::Push),
            "pop" => Some(Self::Pop),
            "peek" => Some(Self::Peek),
            "physical_index" => Some(Self::PhysicalIndex),
            "can_push" => Some(Self::CanPush),
            "can_pop" => Some(Self::CanPop),
            "can_peek" => Some(Self::CanPeek),
            "count" => Some(Self::Count),
            "capacity" => Some(Self::Capacity),
            "clear" => Some(Self::Clear),
            "overwrite_oldest" => Some(Self::OverwriteOldest),
            _ => None,
        }
    }

    fn expected_arity(self) -> usize {
        match self {
            Self::Push
            | Self::Peek
            | Self::PhysicalIndex
            | Self::CanPeek
            | Self::OverwriteOldest => 2,
            Self::Pop
            | Self::CanPush
            | Self::CanPop
            | Self::Count
            | Self::Capacity
            | Self::Clear => 1,
        }
    }
}

fn typed_circular_storage_bindings(
    target: &str,
    args: &[SimpleExpr],
    expected_kind: TypedCollectionKind,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    global_path_types: &GlobalPathTypeMap,
    type_table: &TypeTable,
) -> Result<
    (
        String,
        usize,
        DirectStorageRef,
        DirectStorageRef,
        DirectArrayStorageRef,
    ),
    String,
> {
    let Some(SimpleExpr::Identifier(path)) = args.first() else {
        return Err(format!(
            "{target} first argument must be an exact persistent typed collection path"
        ));
    };
    let root = path.split('.').next().unwrap_or(path);
    if values_by_name.contains_key(root) {
        return Err(format!(
            "{target} first argument must be an exact persistent typed collection path"
        ));
    }
    let type_id = global_path_types.get(path).copied().ok_or_else(|| {
        format!(
            "{target} first argument '{}' is not a persistent typed collection path",
            path
        )
    })?;
    if !type_table.is_typed_collection_type(type_id) {
        return Err(format!(
            "{target} requires persistent {} path '{}', found non-typed state type {}",
            expected_kind.as_str(),
            path,
            type_id
        ));
    }
    let type_name = type_table
        .type_info(type_id)
        .map(|info| info.name.as_str())
        .ok_or_else(|| format!("{target} path '{}' has unknown type {}", path, type_id))?;
    let descriptor = type_table
        .parse_typed_collection_descriptor(type_name)?
        .ok_or_else(|| {
            format!(
                "{target} path '{}' has no compiler-owned typed collection descriptor",
                path
            )
        })?;
    if descriptor.kind != expected_kind {
        return Err(format!(
            "{target} requires persistent {} path '{}', found {}",
            expected_kind.as_str(),
            path,
            descriptor.kind_name()
        ));
    }
    if descriptor.element_type != Some(TYPE_ID_I32) {
        return Err(format!(
            "{target} requires {} path '{}' with i32 payload",
            expected_kind.as_str(),
            path
        ));
    }
    let capacity = usize::try_from(descriptor.capacity).map_err(|_| {
        format!(
            "{target} {} path '{}' capacity {} does not fit the target index type",
            expected_kind.as_str(),
            path,
            descriptor.capacity
        )
    })?;
    let direct_storage = runtime_call_refs.direct_storage.as_ref().ok_or_else(|| {
        format!(
            "{target} for typed {} '{}' requires direct storage bindings",
            expected_kind.as_str(),
            path
        )
    })?;
    let count_path = format!("{path}.count");
    let count = direct_storage
        .scalars
        .get(&count_path)
        .copied()
        .ok_or_else(|| {
            format!(
                "{target} for typed {} '{}' is missing direct scalar binding '{}.count'",
                expected_kind.as_str(),
                path,
                path
            )
        })?;
    let head_path = format!("{path}.head");
    let head = direct_storage
        .scalars
        .get(&head_path)
        .copied()
        .ok_or_else(|| {
            format!(
                "{target} for typed {} '{}' is missing direct scalar binding '{}.head'",
                expected_kind.as_str(),
                path,
                path
            )
        })?;
    let values = direct_storage
        .arrays
        .get(&(path.to_string(), String::from("values")))
        .copied()
        .ok_or_else(|| {
            format!(
                "{target} for typed {} '{}' is missing direct array binding '{}.values'",
                expected_kind.as_str(),
                path,
                path
            )
        })?;
    if values.storage_bytes != 4 || values.static_len != Some(capacity) {
        return Err(format!(
            "{target} for typed {} '{}' requires an i32 values binding with static length {}, found {} bytes and length {:?}",
            expected_kind.as_str(),
            path,
            capacity,
            values.storage_bytes,
            values.static_len
        ));
    }
    Ok((path.clone(), capacity, count, head, values))
}

fn emit_typed_circular_metadata_valid(
    builder: &mut FunctionBuilder<'_>,
    count: Value,
    head: Value,
    capacity: i32,
) -> Value {
    let count_non_negative = builder
        .ins()
        .icmp_imm(IntCC::SignedGreaterThanOrEqual, count, 0);
    let count_within_capacity =
        builder
            .ins()
            .icmp_imm(IntCC::SignedLessThanOrEqual, count, i64::from(capacity));
    let head_non_negative = builder
        .ins()
        .icmp_imm(IntCC::SignedGreaterThanOrEqual, head, 0);
    let head_below_capacity =
        builder
            .ins()
            .icmp_imm(IntCC::SignedLessThan, head, i64::from(capacity));
    let count_valid = builder
        .ins()
        .band(count_non_negative, count_within_capacity);
    let head_valid = builder.ins().band(head_non_negative, head_below_capacity);
    builder.ins().band(count_valid, head_valid)
}

fn emit_typed_circular_physical_index(
    builder: &mut FunctionBuilder<'_>,
    head: Value,
    logical_index: Value,
    capacity: i32,
) -> Value {
    // Keep the addition and modulo in i64 even though the public ABI is i32.
    // Metadata and logical-index validation happens before this value is used
    // for a bounds-proven storage access.
    let head_i64 = builder.ins().sextend(types::I64, head);
    let logical_i64 = builder.ins().sextend(types::I64, logical_index);
    let offset = builder.ins().iadd(head_i64, logical_i64);
    let capacity_i64 = builder.ins().iconst(types::I64, i64::from(capacity));
    let remainder = builder.ins().urem(offset, capacity_i64);
    builder.ins().ireduce(types::I32, remainder)
}

fn emit_typed_circular_overwrite_oldest(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    head_ref: DirectStorageRef,
    values_ref: DirectArrayStorageRef,
    capacity: usize,
    value: Value,
    type_table: &TypeTable,
) -> Result<(), String> {
    let capacity_i32 = i32::try_from(capacity).map_err(|_| {
        format!("typed circular collection capacity {capacity} exceeds i32 operation range")
    })?;
    if capacity_i32 == 0 {
        return Err("overwrite_oldest requires positive capacity".to_string());
    }

    let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
    let head = emit_direct_scalar_load(builder, head_ref, TYPE_ID_I32, type_table)?;
    let metadata_valid = emit_typed_circular_metadata_valid(builder, count, head, capacity_i32);
    emit_typed_collection_metadata_trap(builder, metadata_valid);
    let full = builder
        .ins()
        .icmp_imm(IntCC::Equal, count, i64::from(capacity_i32));
    let full_block = builder.create_block();
    let nonfull_block = builder.create_block();
    let merge_block = builder.create_block();
    builder
        .ins()
        .brif(full, full_block, &[], nonfull_block, &[]);

    builder.seal_block(nonfull_block);
    builder.switch_to_block(nonfull_block);
    let physical = emit_typed_circular_physical_index(builder, head, count, capacity_i32);
    emit_direct_array_store(
        builder,
        values_ref.slot,
        physical,
        value,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let next_count = builder.ins().iadd_imm(count, 1);
    emit_direct_i32_store(builder, count_ref, next_count);
    builder.ins().jump(merge_block, &[]);

    builder.seal_block(full_block);
    builder.switch_to_block(full_block);
    emit_direct_array_store(
        builder,
        values_ref.slot,
        head,
        value,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let one = builder.ins().iconst(types::I32, 1);
    let next_head = emit_typed_circular_physical_index(builder, head, one, capacity_i32);
    emit_direct_i32_store(builder, head_ref, next_head);
    builder.ins().jump(merge_block, &[]);

    builder.seal_block(merge_block);
    builder.switch_to_block(merge_block);
    Ok(())
}

fn emit_typed_circular_guard_state(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    head_ref: DirectStorageRef,
    capacity: usize,
    mode: TypedCollectionGuardAction,
    logical_index: Option<Value>,
    type_table: &TypeTable,
) -> Result<(ValueBinding, Option<TypedCollectionGuardState>), String> {
    let capacity_i32 = i32::try_from(capacity).map_err(|_| {
        format!("typed circular collection capacity {capacity} exceeds i32 operation range")
    })?;
    if capacity_i32 <= 0 {
        let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
        let head = emit_direct_scalar_load(builder, head_ref, TYPE_ID_I32, type_table)?;
        let count_zero = builder.ins().icmp_imm(IntCC::Equal, count, 0);
        let head_zero = builder.ins().icmp_imm(IntCC::Equal, head, 0);
        let metadata_valid = builder.ins().band(count_zero, head_zero);
        emit_typed_collection_metadata_trap(builder, metadata_valid);
        let physical = logical_index.map(|_| builder.ins().iconst(types::I32, 0));
        return Ok((
            ValueBinding {
                value: builder.ins().iconst(types::I32, 0),
                type_id: TYPE_ID_BOOL,
            },
            Some(TypedCollectionGuardState::Circular {
                count,
                head,
                physical,
            }),
        ));
    }
    let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
    let head = emit_direct_scalar_load(builder, head_ref, TYPE_ID_I32, type_table)?;
    let metadata_valid = emit_typed_circular_metadata_valid(builder, count, head, capacity_i32);
    emit_typed_collection_metadata_trap(builder, metadata_valid);
    let (valid, physical) = if let Some(logical_index) = logical_index {
        let logical_non_negative =
            builder
                .ins()
                .icmp_imm(IntCC::SignedGreaterThanOrEqual, logical_index, 0);
        let logical_below_count = builder
            .ins()
            .icmp(IntCC::SignedLessThan, logical_index, count);
        let logical_below_capacity = builder.ins().icmp_imm(
            IntCC::SignedLessThan,
            logical_index,
            i64::from(capacity_i32),
        );
        let logical_valid = builder
            .ins()
            .band(logical_non_negative, logical_below_count);
        let logical_valid = builder.ins().band(logical_valid, logical_below_capacity);
        let physical =
            emit_typed_circular_physical_index(builder, head, logical_index, capacity_i32);
        (
            builder.ins().band(metadata_valid, logical_valid),
            Some(physical),
        )
    } else {
        let predicate = match mode {
            TypedCollectionGuardAction::QueuePop | TypedCollectionGuardAction::RingBufferPop => {
                builder.ins().icmp_imm(IntCC::SignedGreaterThan, count, 0)
            }
            TypedCollectionGuardAction::QueuePush | TypedCollectionGuardAction::RingBufferPush => {
                builder
                    .ins()
                    .icmp_imm(IntCC::SignedLessThan, count, i64::from(capacity_i32))
            }
            _ => builder.ins().iconst(types::I32, 0),
        };
        (builder.ins().band(metadata_valid, predicate), None)
    };
    let state = TypedCollectionGuardState::Circular {
        count,
        head,
        physical,
    };
    Ok((
        ValueBinding {
            value: valid,
            type_id: TYPE_ID_BOOL,
        },
        Some(state),
    ))
}

fn emit_typed_circular_push_fast(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    values_ref: DirectArrayStorageRef,
    capacity: usize,
    count: Value,
    head: Value,
    value: Value,
) -> Result<(), String> {
    let capacity_i32 = i32::try_from(capacity).map_err(|_| {
        format!("typed circular collection capacity {capacity} exceeds i32 operation range")
    })?;
    let physical = emit_typed_circular_physical_index(builder, head, count, capacity_i32);
    emit_direct_array_store(
        builder,
        values_ref.slot,
        physical,
        value,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let next_count = builder.ins().iadd_imm(count, 1);
    emit_direct_i32_store(builder, count_ref, next_count);
    Ok(())
}

fn emit_typed_circular_pop_fast(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    head_ref: DirectStorageRef,
    values_ref: DirectArrayStorageRef,
    capacity: usize,
    count: Value,
    head: Value,
) -> Result<(), String> {
    let capacity_i32 = i32::try_from(capacity).map_err(|_| {
        format!("typed circular collection capacity {capacity} exceeds i32 operation range")
    })?;
    let zero = builder.ins().iconst(types::I32, 0);
    emit_direct_array_store(
        builder,
        values_ref.slot,
        head,
        zero,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let next_count = builder.ins().iadd_imm(count, -1);
    emit_direct_i32_store(builder, count_ref, next_count);
    let now_empty = builder.ins().icmp_imm(IntCC::Equal, next_count, 0);
    let reset_head_block = builder.create_block();
    let advance_head_block = builder.create_block();
    let merge_block = builder.create_block();
    builder
        .ins()
        .brif(now_empty, reset_head_block, &[], advance_head_block, &[]);

    builder.seal_block(reset_head_block);
    builder.switch_to_block(reset_head_block);
    emit_direct_i32_store(builder, head_ref, zero);
    builder.ins().jump(merge_block, &[]);

    builder.seal_block(advance_head_block);
    builder.switch_to_block(advance_head_block);
    let one = builder.ins().iconst(types::I32, 1);
    let next_head = emit_typed_circular_physical_index(builder, head, one, capacity_i32);
    emit_direct_i32_store(builder, head_ref, next_head);
    builder.ins().jump(merge_block, &[]);

    builder.seal_block(merge_block);
    builder.switch_to_block(merge_block);
    Ok(())
}

fn emit_typed_circular_peek_fast(
    builder: &mut FunctionBuilder<'_>,
    values_ref: DirectArrayStorageRef,
    physical: Value,
    type_table: &TypeTable,
) -> Result<ValueBinding, String> {
    Ok(ValueBinding {
        value: emit_direct_array_load(
            builder,
            values_ref.slot,
            physical,
            TYPE_ID_I32,
            type_table,
            values_ref.storage_bytes,
            values_ref.static_len,
            true,
        )?,
        type_id: TYPE_ID_I32,
    })
}

fn emit_typed_circular_clear(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    head_ref: DirectStorageRef,
    values_ref: DirectArrayStorageRef,
    capacity: usize,
) -> Result<(), String> {
    let zero = builder.ins().iconst(types::I32, 0);
    emit_direct_i32_store(builder, count_ref, zero);
    emit_direct_i32_store(builder, head_ref, zero);
    if capacity == 0 {
        return Ok(());
    }
    let capacity_i32 = i32::try_from(capacity).map_err(|_| {
        format!("typed circular collection capacity {capacity} exceeds i32 operation range")
    })?;
    let condition_block = builder.create_block();
    let body_block = builder.create_block();
    let exit_block = builder.create_block();
    builder.append_block_param(condition_block, types::I32);
    builder.ins().jump(condition_block, &[zero]);

    builder.switch_to_block(condition_block);
    let index = builder.block_params(condition_block)[0];
    let more = builder
        .ins()
        .icmp_imm(IntCC::SignedLessThan, index, i64::from(capacity_i32));
    builder.ins().brif(more, body_block, &[], exit_block, &[]);

    builder.seal_block(body_block);
    builder.switch_to_block(body_block);
    emit_direct_array_store(
        builder,
        values_ref.slot,
        index,
        zero,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let next = builder.ins().iadd_imm(index, 1);
    builder.ins().jump(condition_block, &[next]);
    builder.seal_block(condition_block);

    builder.seal_block(exit_block);
    builder.switch_to_block(exit_block);
    Ok(())
}

fn emit_typed_circular_count(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    head_ref: DirectStorageRef,
    capacity: usize,
    type_table: &TypeTable,
) -> Result<ValueBinding, String> {
    let capacity_i32 = i32::try_from(capacity).map_err(|_| {
        format!("typed circular collection capacity {capacity} exceeds i32 operation range")
    })?;
    let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
    let head = emit_direct_scalar_load(builder, head_ref, TYPE_ID_I32, type_table)?;
    let valid = if capacity_i32 == 0 {
        let count_zero = builder.ins().icmp_imm(IntCC::Equal, count, 0);
        let head_zero = builder.ins().icmp_imm(IntCC::Equal, head, 0);
        builder.ins().band(count_zero, head_zero)
    } else {
        emit_typed_circular_metadata_valid(builder, count, head, capacity_i32)
    };
    emit_typed_collection_metadata_trap(builder, valid);
    Ok(ValueBinding {
        value: count,
        type_id: TYPE_ID_I32,
    })
}

fn try_emit_typed_queue_call(
    builder: &mut FunctionBuilder<'_>,
    target: &str,
    args: &[SimpleExpr],
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<Option<TypedCircularCallResult>, String> {
    let Some(kind) = TypedQueueCallKind::from_target(target) else {
        return Ok(None);
    };
    if !is_typed_collection_receiver(
        args,
        values_by_name,
        global_path_types,
        type_table,
        TypedCollectionKind::Queue,
    )? {
        return Ok(None);
    }
    let expected_arity = kind.expected_arity();
    if args.len() != expected_arity {
        return Err(format!(
            "{target} expects {expected_arity} argument(s), found {}",
            args.len()
        ));
    }
    let (path, capacity, count_ref, head_ref, values_ref) = typed_circular_storage_bindings(
        target,
        args,
        TypedCollectionKind::Queue,
        values_by_name,
        runtime_call_refs,
        global_path_types,
        type_table,
    )?;
    match kind {
        TypedQueueCallKind::Push => {
            let value = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if value.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} value argument must have exact i32 type, found {}",
                    value.type_id
                ));
            }
            match internal_calls
                .take_typed_collection_guard_state(TypedCollectionGuardAction::QueuePush, args)
            {
                Some(TypedCollectionGuardState::Circular {
                    count,
                    head,
                    physical: None,
                }) => emit_typed_circular_push_fast(
                    builder,
                    count_ref,
                    values_ref,
                    capacity,
                    count,
                    head,
                    value.value,
                )?,
                Some(_) => {
                    return Err(format!(
                        "{target} for queue path '{path}' received an invalid can_push proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for queue path '{path}' requires its exact direct can_push guard"
                    ));
                }
            }
            Ok(Some(TypedCircularCallResult::Void))
        }
        TypedQueueCallKind::OverwriteOldest => {
            if capacity == 0 {
                return Err(format!(
                    "{target} cannot be called on zero-capacity queue path '{path}'"
                ));
            }
            let value = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if value.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} value argument must have exact i32 type, found {}",
                    value.type_id
                ));
            }
            emit_typed_circular_overwrite_oldest(
                builder,
                count_ref,
                head_ref,
                values_ref,
                capacity,
                value.value,
                type_table,
            )?;
            Ok(Some(TypedCircularCallResult::Void))
        }
        TypedQueueCallKind::CanPush => {
            let (value, state) = emit_typed_circular_guard_state(
                builder,
                count_ref,
                head_ref,
                capacity,
                TypedCollectionGuardAction::QueuePush,
                None,
                type_table,
            )?;
            if let Some(state) = state {
                internal_calls.capture_typed_collection_guard_proof(
                    target,
                    TypedCollectionGuardAction::QueuePush,
                    args,
                    state,
                );
            }
            Ok(Some(TypedCircularCallResult::Value(value)))
        }
        TypedQueueCallKind::CanPop => {
            let (value, state) = emit_typed_circular_guard_state(
                builder,
                count_ref,
                head_ref,
                capacity,
                TypedCollectionGuardAction::QueuePop,
                None,
                type_table,
            )?;
            if let Some(state) = state {
                internal_calls.capture_typed_collection_guard_proof(
                    target,
                    TypedCollectionGuardAction::QueuePop,
                    args,
                    state,
                );
            }
            Ok(Some(TypedCircularCallResult::Value(value)))
        }
        TypedQueueCallKind::CanPeek => {
            let logical_index = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if logical_index.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} logical index argument must have exact i32 type, found {}",
                    logical_index.type_id
                ));
            }
            let (value, state) = emit_typed_circular_guard_state(
                builder,
                count_ref,
                head_ref,
                capacity,
                TypedCollectionGuardAction::QueuePeek,
                Some(logical_index.value),
                type_table,
            )?;
            if let Some(state) = state {
                internal_calls.capture_typed_collection_guard_proof(
                    target,
                    TypedCollectionGuardAction::QueuePeek,
                    args,
                    state,
                );
            }
            Ok(Some(TypedCircularCallResult::Value(value)))
        }
        TypedQueueCallKind::Pop => {
            match internal_calls
                .take_typed_collection_guard_state(TypedCollectionGuardAction::QueuePop, args)
            {
                Some(TypedCollectionGuardState::Circular {
                    count,
                    head,
                    physical: None,
                }) => emit_typed_circular_pop_fast(
                    builder, count_ref, head_ref, values_ref, capacity, count, head,
                )?,
                Some(_) => {
                    return Err(format!(
                        "{target} for queue path '{path}' received an invalid can_pop proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for queue path '{path}' requires its exact direct can_pop guard"
                    ));
                }
            }
            Ok(Some(TypedCircularCallResult::Void))
        }
        TypedQueueCallKind::Peek => {
            let logical_index = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if logical_index.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} logical index argument must have exact i32 type, found {}",
                    logical_index.type_id
                ));
            }
            let result = match internal_calls
                .take_typed_collection_guard_state(TypedCollectionGuardAction::QueuePeek, args)
            {
                Some(TypedCollectionGuardState::Circular {
                    physical: Some(physical),
                    ..
                }) => emit_typed_circular_peek_fast(builder, values_ref, physical, type_table)?,
                Some(_) => {
                    return Err(format!(
                        "{target} for queue path '{path}' received an invalid can_peek proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for queue path '{path}' requires its exact direct can_peek guard"
                    ));
                }
            };
            Ok(Some(TypedCircularCallResult::Value(result)))
        }
        TypedQueueCallKind::PhysicalIndex => {
            let logical_index = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if logical_index.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} logical index argument must have exact i32 type, found {}",
                    logical_index.type_id
                ));
            }
            let physical = match internal_calls
                .take_typed_collection_guard_state(TypedCollectionGuardAction::QueuePeek, args)
            {
                Some(TypedCollectionGuardState::Circular {
                    physical: Some(physical),
                    ..
                }) => physical,
                Some(_) => {
                    return Err(format!(
                        "{target} for queue path '{path}' received an invalid can_peek proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for queue path '{path}' requires its exact direct can_peek guard"
                    ));
                }
            };
            Ok(Some(TypedCircularCallResult::Value(ValueBinding {
                value: physical,
                type_id: TYPE_ID_I32,
            })))
        }
        TypedQueueCallKind::Count => Ok(Some(TypedCircularCallResult::Value(
            emit_typed_circular_count(builder, count_ref, head_ref, capacity, type_table)?,
        ))),
        TypedQueueCallKind::Capacity => {
            let capacity = i32::try_from(capacity).map_err(|_| {
                format!("{target} queue path '{path}' capacity exceeds i32 operation range")
            })?;
            Ok(Some(TypedCircularCallResult::Value(ValueBinding {
                value: builder.ins().iconst(types::I32, i64::from(capacity)),
                type_id: TYPE_ID_I32,
            })))
        }
        TypedQueueCallKind::Clear => {
            emit_typed_circular_clear(builder, count_ref, head_ref, values_ref, capacity)?;
            Ok(Some(TypedCircularCallResult::Void))
        }
    }
}

#[derive(Clone, Copy)]
enum TypedPriorityQueueCallResult {
    Value(ValueBinding),
    Void,
}

#[derive(Clone, Copy)]
enum TypedPriorityQueueCallKind {
    Push,
    Pop,
    Peek,
    PeekPriority,
    Count,
    Capacity,
    Clear,
    CanPush,
    CanPop,
    CanPeek,
}

impl TypedPriorityQueueCallKind {
    fn from_target(target: &str) -> Option<Self> {
        match target {
            "push" => Some(Self::Push),
            "pop" => Some(Self::Pop),
            "peek" => Some(Self::Peek),
            "peek_priority" => Some(Self::PeekPriority),
            "count" => Some(Self::Count),
            "capacity" => Some(Self::Capacity),
            "clear" => Some(Self::Clear),
            "can_push" => Some(Self::CanPush),
            "can_pop" => Some(Self::CanPop),
            "can_peek" => Some(Self::CanPeek),
            _ => None,
        }
    }

    fn expected_arity(self) -> usize {
        match self {
            Self::Push => 3,
            Self::Pop
            | Self::Peek
            | Self::PeekPriority
            | Self::Count
            | Self::Capacity
            | Self::Clear
            | Self::CanPush
            | Self::CanPop
            | Self::CanPeek => 1,
        }
    }
}

fn typed_priority_queue_storage_bindings(
    target: &str,
    args: &[SimpleExpr],
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    global_path_types: &GlobalPathTypeMap,
    type_table: &TypeTable,
) -> Result<
    (
        String,
        usize,
        DirectStorageRef,
        DirectStorageRef,
        DirectArrayStorageRef,
        DirectArrayStorageRef,
        DirectArrayStorageRef,
    ),
    String,
> {
    let Some(SimpleExpr::Identifier(path)) = args.first() else {
        return Err(format!(
            "{target} first argument must be an exact persistent typed collection path"
        ));
    };
    let root = path.split('.').next().unwrap_or(path);
    if values_by_name.contains_key(root) {
        return Err(format!(
            "{target} first argument must be an exact persistent typed collection path"
        ));
    }
    let type_id = global_path_types.get(path).copied().ok_or_else(|| {
        format!(
            "{target} first argument '{}' is not a persistent typed collection path",
            path
        )
    })?;
    if !type_table.is_typed_collection_type(type_id) {
        return Err(format!(
            "{target} requires persistent priority_queue path '{}', found non-typed state type {}",
            path, type_id
        ));
    }
    let type_name = type_table
        .type_info(type_id)
        .map(|info| info.name.as_str())
        .ok_or_else(|| format!("{target} path '{}' has unknown type {}", path, type_id))?;
    let descriptor = type_table
        .parse_typed_collection_descriptor(type_name)?
        .ok_or_else(|| {
            format!(
                "{target} path '{}' has no compiler-owned typed collection descriptor",
                path
            )
        })?;
    if descriptor.kind != TypedCollectionKind::PriorityQueue {
        return Err(format!(
            "{target} requires persistent priority_queue path '{}', found {}",
            path,
            descriptor.kind_name()
        ));
    }
    if descriptor.element_type != Some(TYPE_ID_I32) {
        return Err(format!(
            "{target} requires priority_queue path '{}' with i32 payload",
            path
        ));
    }
    let capacity = usize::try_from(descriptor.capacity).map_err(|_| {
        format!(
            "{target} priority_queue path '{}' capacity {} does not fit the target index type",
            path, descriptor.capacity
        )
    })?;
    let lanes_match = descriptor.lanes.len() == 5
        && descriptor.lanes[0].name == "count"
        && descriptor.lanes[0].type_id == TYPE_ID_I32
        && descriptor.lanes[0].element_count == 1
        && descriptor.lanes[1].name == "next_order"
        && descriptor.lanes[1].type_id == TYPE_ID_U32
        && descriptor.lanes[1].element_count == 1
        && descriptor.lanes[2].name == "priority"
        && descriptor.lanes[2].type_id == TYPE_ID_I32
        && descriptor.lanes[2].element_count == u64::from(descriptor.capacity)
        && descriptor.lanes[3].name == "order"
        && descriptor.lanes[3].type_id == TYPE_ID_U32
        && descriptor.lanes[3].element_count == u64::from(descriptor.capacity)
        && descriptor.lanes[4].name == "values"
        && descriptor.lanes[4].type_id == TYPE_ID_I32
        && descriptor.lanes[4].element_count == u64::from(descriptor.capacity);
    if !lanes_match {
        return Err(format!(
            "{target} priority_queue path '{}' requires exact count:i32, next_order:u32, priority:i32[N], order:u32[N], and values:i32[N] lanes",
            path
        ));
    }
    let direct_storage = runtime_call_refs.direct_storage.as_ref().ok_or_else(|| {
        format!(
            "{target} for typed priority_queue '{}' requires direct storage bindings",
            path
        )
    })?;
    let scalar = |name: &str| {
        let lane_path = format!("{path}.{name}");
        direct_storage
            .scalars
            .get(&lane_path)
            .copied()
            .ok_or_else(|| {
                format!(
                "{target} for typed priority_queue '{}' is missing direct scalar binding '{}.{}'",
                path, path, name
            )
            })
    };
    let array = |name: &str, type_name: &str| {
        let binding = direct_storage
            .arrays
            .get(&(path.to_string(), name.to_string()))
            .copied()
            .ok_or_else(|| {
                format!(
                    "{target} for typed priority_queue '{}' is missing direct array binding '{}.{}'",
                    path, path, name
                )
            })?;
        if binding.storage_bytes != 4 || binding.static_len != Some(capacity) {
            return Err(format!(
                "{target} for typed priority_queue '{}' requires a {} binding with static length {}, found {} bytes and length {:?}",
                path,
                type_name,
                capacity,
                binding.storage_bytes,
                binding.static_len
            ));
        }
        Ok(binding)
    };
    Ok((
        path.clone(),
        capacity,
        scalar("count")?,
        scalar("next_order")?,
        array("priority", "i32")?,
        array("order", "u32")?,
        array("values", "i32")?,
    ))
}

fn is_priority_queue_receiver(
    args: &[SimpleExpr],
    values_by_name: &BTreeMap<String, LocalBinding>,
    global_path_types: &GlobalPathTypeMap,
    type_table: &TypeTable,
) -> Result<bool, String> {
    let Some(SimpleExpr::Identifier(path)) = args.first() else {
        return Ok(false);
    };
    let root = path.split('.').next().unwrap_or(path);
    if values_by_name.contains_key(root) {
        return Ok(false);
    }
    let Some(type_id) = global_path_types.get(path).copied() else {
        return Ok(false);
    };
    if !type_table.is_typed_collection_type(type_id) {
        return Ok(false);
    }
    let Some(type_name) = type_table.type_info(type_id).map(|info| info.name.as_str()) else {
        return Ok(false);
    };
    Ok(type_table
        .parse_typed_collection_descriptor(type_name)?
        .is_some_and(|descriptor| descriptor.kind == TypedCollectionKind::PriorityQueue))
}

fn emit_typed_priority_queue_metadata_valid(
    builder: &mut FunctionBuilder<'_>,
    count: Value,
    capacity: i32,
) -> Value {
    let count_non_negative = builder
        .ins()
        .icmp_imm(IntCC::SignedGreaterThanOrEqual, count, 0);
    let count_within_capacity =
        builder
            .ins()
            .icmp_imm(IntCC::SignedLessThanOrEqual, count, i64::from(capacity));
    builder
        .ins()
        .band(count_non_negative, count_within_capacity)
}

fn emit_typed_priority_queue_before(
    builder: &mut FunctionBuilder<'_>,
    priority: Value,
    order: Value,
    other_priority: Value,
    other_order: Value,
) -> Value {
    let priority_less = builder
        .ins()
        .icmp(IntCC::SignedLessThan, priority, other_priority);
    let priority_equal = builder.ins().icmp(IntCC::Equal, priority, other_priority);
    let order_less = builder
        .ins()
        .icmp(IntCC::UnsignedLessThan, order, other_order);
    let tie_less = builder.ins().band(priority_equal, order_less);
    builder.ins().bor(priority_less, tie_less)
}

fn emit_typed_priority_queue_sift_up(
    builder: &mut FunctionBuilder<'_>,
    index: Value,
    priority_ref: DirectArrayStorageRef,
    order_ref: DirectArrayStorageRef,
    values_ref: DirectArrayStorageRef,
    type_table: &TypeTable,
) -> Result<(), String> {
    let condition_block = builder.create_block();
    builder.append_block_param(condition_block, types::I32);
    let body_block = builder.create_block();
    builder.append_block_param(body_block, types::I32);
    let swap_block = builder.create_block();
    for _ in 0..8 {
        builder.append_block_param(swap_block, types::I32);
    }
    let exit_block = builder.create_block();

    builder.ins().jump(condition_block, &[index]);

    builder.switch_to_block(condition_block);
    let current_index = builder.block_params(condition_block)[0];
    let has_parent = builder
        .ins()
        .icmp_imm(IntCC::SignedGreaterThan, current_index, 0);
    builder
        .ins()
        .brif(has_parent, body_block, &[current_index], exit_block, &[]);

    builder.seal_block(body_block);
    builder.switch_to_block(body_block);
    let current_index = builder.block_params(body_block)[0];
    let parent_minus_one = builder.ins().iadd_imm(current_index, -1);
    let two = builder.ins().iconst(types::I32, 2);
    let parent = builder.ins().udiv(parent_minus_one, two);
    let current_priority = emit_direct_array_load(
        builder,
        priority_ref.slot,
        current_index,
        TYPE_ID_I32,
        type_table,
        priority_ref.storage_bytes,
        priority_ref.static_len,
        true,
    )?;
    let current_order = emit_direct_array_load(
        builder,
        order_ref.slot,
        current_index,
        TYPE_ID_U32,
        type_table,
        order_ref.storage_bytes,
        order_ref.static_len,
        true,
    )?;
    let current_value = emit_direct_array_load(
        builder,
        values_ref.slot,
        current_index,
        TYPE_ID_I32,
        type_table,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let parent_priority = emit_direct_array_load(
        builder,
        priority_ref.slot,
        parent,
        TYPE_ID_I32,
        type_table,
        priority_ref.storage_bytes,
        priority_ref.static_len,
        true,
    )?;
    let parent_order = emit_direct_array_load(
        builder,
        order_ref.slot,
        parent,
        TYPE_ID_U32,
        type_table,
        order_ref.storage_bytes,
        order_ref.static_len,
        true,
    )?;
    let parent_value = emit_direct_array_load(
        builder,
        values_ref.slot,
        parent,
        TYPE_ID_I32,
        type_table,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let should_swap = emit_typed_priority_queue_before(
        builder,
        current_priority,
        current_order,
        parent_priority,
        parent_order,
    );
    builder.ins().brif(
        should_swap,
        swap_block,
        &[
            current_index,
            parent,
            current_priority,
            current_order,
            current_value,
            parent_priority,
            parent_order,
            parent_value,
        ],
        exit_block,
        &[],
    );

    builder.seal_block(swap_block);
    builder.switch_to_block(swap_block);
    let params = builder.block_params(swap_block).to_vec();
    let current_index = params[0];
    let parent = params[1];
    let current_priority = params[2];
    let current_order = params[3];
    let current_value = params[4];
    let parent_priority = params[5];
    let parent_order = params[6];
    let parent_value = params[7];
    emit_direct_array_store(
        builder,
        priority_ref.slot,
        parent,
        current_priority,
        TYPE_ID_I32,
        priority_ref.storage_bytes,
        priority_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        order_ref.slot,
        parent,
        current_order,
        TYPE_ID_U32,
        order_ref.storage_bytes,
        order_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        values_ref.slot,
        parent,
        current_value,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        priority_ref.slot,
        current_index,
        parent_priority,
        TYPE_ID_I32,
        priority_ref.storage_bytes,
        priority_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        order_ref.slot,
        current_index,
        parent_order,
        TYPE_ID_U32,
        order_ref.storage_bytes,
        order_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        values_ref.slot,
        current_index,
        parent_value,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    builder.ins().jump(condition_block, &[parent]);

    builder.seal_block(condition_block);
    builder.seal_block(exit_block);
    builder.switch_to_block(exit_block);
    Ok(())
}

fn emit_typed_priority_queue_sift_down(
    builder: &mut FunctionBuilder<'_>,
    index: Value,
    limit: Value,
    priority_ref: DirectArrayStorageRef,
    order_ref: DirectArrayStorageRef,
    values_ref: DirectArrayStorageRef,
    type_table: &TypeTable,
) -> Result<(), String> {
    let condition_block = builder.create_block();
    builder.append_block_param(condition_block, types::I32);
    builder.append_block_param(condition_block, types::I32);
    let body_block = builder.create_block();
    builder.append_block_param(body_block, types::I32);
    builder.append_block_param(body_block, types::I32);
    let children_block = builder.create_block();
    for _ in 0..6 {
        builder.append_block_param(children_block, types::I32);
    }
    let choose_block = builder.create_block();
    for _ in 0..9 {
        builder.append_block_param(choose_block, types::I32);
    }
    let right_block = builder.create_block();
    for _ in 0..9 {
        builder.append_block_param(right_block, types::I32);
    }
    let swap_block = builder.create_block();
    for _ in 0..9 {
        builder.append_block_param(swap_block, types::I32);
    }
    let exit_block = builder.create_block();

    builder.ins().jump(condition_block, &[index, limit]);

    builder.switch_to_block(condition_block);
    let current_index = builder.block_params(condition_block)[0];
    let current_limit = builder.block_params(condition_block)[1];
    let has_current = builder
        .ins()
        .icmp(IntCC::SignedLessThan, current_index, current_limit);
    builder.ins().brif(
        has_current,
        body_block,
        &[current_index, current_limit],
        exit_block,
        &[],
    );

    builder.seal_block(body_block);
    builder.switch_to_block(body_block);
    let current_index = builder.block_params(body_block)[0];
    let current_limit = builder.block_params(body_block)[1];
    let current_priority = emit_direct_array_load(
        builder,
        priority_ref.slot,
        current_index,
        TYPE_ID_I32,
        type_table,
        priority_ref.storage_bytes,
        priority_ref.static_len,
        true,
    )?;
    let current_order = emit_direct_array_load(
        builder,
        order_ref.slot,
        current_index,
        TYPE_ID_U32,
        type_table,
        order_ref.storage_bytes,
        order_ref.static_len,
        true,
    )?;
    let current_value = emit_direct_array_load(
        builder,
        values_ref.slot,
        current_index,
        TYPE_ID_I32,
        type_table,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let current_index_i64 = builder.ins().sextend(types::I64, current_index);
    let shifted_index = builder.ins().ishl_imm(current_index_i64, 1);
    let left_i64 = builder.ins().iadd_imm(shifted_index, 1);
    let limit_i64 = builder.ins().sextend(types::I64, current_limit);
    let has_left = builder
        .ins()
        .icmp(IntCC::UnsignedLessThan, left_i64, limit_i64);
    let left = builder.ins().ireduce(types::I32, left_i64);
    builder.ins().brif(
        has_left,
        children_block,
        &[
            current_index,
            current_limit,
            left,
            current_priority,
            current_order,
            current_value,
        ],
        exit_block,
        &[],
    );

    builder.seal_block(children_block);
    builder.switch_to_block(children_block);
    let children_args = builder.block_params(children_block).to_vec();
    let current_index = children_args[0];
    let current_limit = children_args[1];
    let left = children_args[2];
    let current_priority = children_args[3];
    let current_order = children_args[4];
    let current_value = children_args[5];
    let right = builder.ins().iadd_imm(left, 1);
    let has_right = builder
        .ins()
        .icmp(IntCC::SignedLessThan, right, current_limit);
    let left_priority = emit_direct_array_load(
        builder,
        priority_ref.slot,
        left,
        TYPE_ID_I32,
        type_table,
        priority_ref.storage_bytes,
        priority_ref.static_len,
        true,
    )?;
    let left_order = emit_direct_array_load(
        builder,
        order_ref.slot,
        left,
        TYPE_ID_U32,
        type_table,
        order_ref.storage_bytes,
        order_ref.static_len,
        true,
    )?;
    let left_value = emit_direct_array_load(
        builder,
        values_ref.slot,
        left,
        TYPE_ID_I32,
        type_table,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let child_args = [
        current_index,
        current_limit,
        left,
        current_priority,
        current_order,
        current_value,
        left_priority,
        left_order,
        left_value,
    ];
    builder.ins().brif(
        has_right,
        right_block,
        &child_args,
        choose_block,
        &child_args,
    );

    builder.seal_block(right_block);
    builder.switch_to_block(right_block);
    let right_args = builder.block_params(right_block).to_vec();
    let current_index = right_args[0];
    let current_limit = right_args[1];
    let left = right_args[2];
    let current_priority = right_args[3];
    let current_order = right_args[4];
    let current_value = right_args[5];
    let left_priority = right_args[6];
    let left_order = right_args[7];
    let left_value = right_args[8];
    let right = builder.ins().iadd_imm(left, 1);
    let right_priority = emit_direct_array_load(
        builder,
        priority_ref.slot,
        right,
        TYPE_ID_I32,
        type_table,
        priority_ref.storage_bytes,
        priority_ref.static_len,
        true,
    )?;
    let right_order = emit_direct_array_load(
        builder,
        order_ref.slot,
        right,
        TYPE_ID_U32,
        type_table,
        order_ref.storage_bytes,
        order_ref.static_len,
        true,
    )?;
    let right_value = emit_direct_array_load(
        builder,
        values_ref.slot,
        right,
        TYPE_ID_I32,
        type_table,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let right_before_left = emit_typed_priority_queue_before(
        builder,
        right_priority,
        right_order,
        left_priority,
        left_order,
    );
    let child_index = builder.ins().select(right_before_left, right, left);
    let child_priority = builder
        .ins()
        .select(right_before_left, right_priority, left_priority);
    let child_order = builder
        .ins()
        .select(right_before_left, right_order, left_order);
    let child_value = builder
        .ins()
        .select(right_before_left, right_value, left_value);
    builder.ins().jump(
        choose_block,
        &[
            current_index,
            current_limit,
            child_index,
            current_priority,
            current_order,
            current_value,
            child_priority,
            child_order,
            child_value,
        ],
    );

    builder.seal_block(choose_block);
    builder.switch_to_block(choose_block);
    let choose_args = builder.block_params(choose_block).to_vec();
    let current_index = choose_args[0];
    let current_limit = choose_args[1];
    let child_index = choose_args[2];
    let current_priority = choose_args[3];
    let current_order = choose_args[4];
    let current_value = choose_args[5];
    let child_priority = choose_args[6];
    let child_order = choose_args[7];
    let child_value = choose_args[8];
    let should_swap = emit_typed_priority_queue_before(
        builder,
        child_priority,
        child_order,
        current_priority,
        current_order,
    );
    builder.ins().brif(
        should_swap,
        swap_block,
        &[
            current_index,
            current_limit,
            child_index,
            current_priority,
            current_order,
            current_value,
            child_priority,
            child_order,
            child_value,
        ],
        exit_block,
        &[],
    );

    builder.seal_block(swap_block);
    builder.switch_to_block(swap_block);
    let swap_args = builder.block_params(swap_block).to_vec();
    let current_index = swap_args[0];
    let current_limit = swap_args[1];
    let child_index = swap_args[2];
    let current_priority = swap_args[3];
    let current_order = swap_args[4];
    let current_value = swap_args[5];
    let child_priority = swap_args[6];
    let child_order = swap_args[7];
    let child_value = swap_args[8];
    emit_direct_array_store(
        builder,
        priority_ref.slot,
        current_index,
        child_priority,
        TYPE_ID_I32,
        priority_ref.storage_bytes,
        priority_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        order_ref.slot,
        current_index,
        child_order,
        TYPE_ID_U32,
        order_ref.storage_bytes,
        order_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        values_ref.slot,
        current_index,
        child_value,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        priority_ref.slot,
        child_index,
        current_priority,
        TYPE_ID_I32,
        priority_ref.storage_bytes,
        priority_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        order_ref.slot,
        child_index,
        current_order,
        TYPE_ID_U32,
        order_ref.storage_bytes,
        order_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        values_ref.slot,
        child_index,
        current_value,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    builder
        .ins()
        .jump(condition_block, &[child_index, current_limit]);

    builder.seal_block(condition_block);
    builder.seal_block(exit_block);
    builder.switch_to_block(exit_block);
    Ok(())
}

fn emit_typed_priority_queue_push_fast(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    next_order_ref: DirectStorageRef,
    priority_ref: DirectArrayStorageRef,
    order_ref: DirectArrayStorageRef,
    values_ref: DirectArrayStorageRef,
    count: Value,
    next_order: Value,
    priority: Value,
    value: Value,
    type_table: &TypeTable,
) -> Result<(), String> {
    emit_direct_array_store(
        builder,
        priority_ref.slot,
        count,
        priority,
        TYPE_ID_I32,
        priority_ref.storage_bytes,
        priority_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        order_ref.slot,
        count,
        next_order,
        TYPE_ID_U32,
        order_ref.storage_bytes,
        order_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        values_ref.slot,
        count,
        value,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    emit_typed_priority_queue_sift_up(
        builder,
        count,
        priority_ref,
        order_ref,
        values_ref,
        type_table,
    )?;
    let next_count = builder.ins().iadd_imm(count, 1);
    let next_sequence = builder.ins().iadd_imm(next_order, 1);
    emit_direct_i32_store(builder, count_ref, next_count);
    emit_direct_i32_store(builder, next_order_ref, next_sequence);
    Ok(())
}

fn emit_typed_priority_queue_pop_fast(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    priority_ref: DirectArrayStorageRef,
    order_ref: DirectArrayStorageRef,
    values_ref: DirectArrayStorageRef,
    count: Value,
    type_table: &TypeTable,
) -> Result<(), String> {
    let last_index = builder.ins().iadd_imm(count, -1);
    let zero = builder.ins().iconst(types::I32, 0);
    let single = builder.ins().icmp_imm(IntCC::Equal, count, 1);
    let single_block = builder.create_block();
    let multi_block = builder.create_block();
    let merge_block = builder.create_block();
    builder
        .ins()
        .brif(single, single_block, &[], multi_block, &[]);

    builder.seal_block(single_block);
    builder.switch_to_block(single_block);
    emit_direct_array_store(
        builder,
        priority_ref.slot,
        last_index,
        zero,
        TYPE_ID_I32,
        priority_ref.storage_bytes,
        priority_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        order_ref.slot,
        last_index,
        zero,
        TYPE_ID_U32,
        order_ref.storage_bytes,
        order_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        values_ref.slot,
        last_index,
        zero,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    emit_direct_i32_store(builder, count_ref, zero);
    builder.ins().jump(merge_block, &[]);

    builder.seal_block(multi_block);
    builder.switch_to_block(multi_block);
    let last_priority = emit_direct_array_load(
        builder,
        priority_ref.slot,
        last_index,
        TYPE_ID_I32,
        type_table,
        priority_ref.storage_bytes,
        priority_ref.static_len,
        true,
    )?;
    let last_order = emit_direct_array_load(
        builder,
        order_ref.slot,
        last_index,
        TYPE_ID_U32,
        type_table,
        order_ref.storage_bytes,
        order_ref.static_len,
        true,
    )?;
    let last_value = emit_direct_array_load(
        builder,
        values_ref.slot,
        last_index,
        TYPE_ID_I32,
        type_table,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        priority_ref.slot,
        zero,
        last_priority,
        TYPE_ID_I32,
        priority_ref.storage_bytes,
        priority_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        order_ref.slot,
        zero,
        last_order,
        TYPE_ID_U32,
        order_ref.storage_bytes,
        order_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        values_ref.slot,
        zero,
        last_value,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        priority_ref.slot,
        last_index,
        zero,
        TYPE_ID_I32,
        priority_ref.storage_bytes,
        priority_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        order_ref.slot,
        last_index,
        zero,
        TYPE_ID_U32,
        order_ref.storage_bytes,
        order_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        values_ref.slot,
        last_index,
        zero,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let next_count = builder.ins().iadd_imm(count, -1);
    emit_direct_i32_store(builder, count_ref, next_count);
    emit_typed_priority_queue_sift_down(
        builder,
        zero,
        next_count,
        priority_ref,
        order_ref,
        values_ref,
        type_table,
    )?;
    builder.ins().jump(merge_block, &[]);

    builder.seal_block(merge_block);
    builder.switch_to_block(merge_block);
    Ok(())
}

fn emit_typed_priority_queue_peek_fast(
    builder: &mut FunctionBuilder<'_>,
    values_ref: DirectArrayStorageRef,
    type_table: &TypeTable,
) -> Result<ValueBinding, String> {
    let root = builder.ins().iconst(types::I32, 0);
    Ok(ValueBinding {
        value: emit_direct_array_load(
            builder,
            values_ref.slot,
            root,
            TYPE_ID_I32,
            type_table,
            values_ref.storage_bytes,
            values_ref.static_len,
            true,
        )?,
        type_id: TYPE_ID_I32,
    })
}

fn emit_typed_priority_queue_peek_priority_fast(
    builder: &mut FunctionBuilder<'_>,
    priority_ref: DirectArrayStorageRef,
    type_table: &TypeTable,
) -> Result<ValueBinding, String> {
    let root = builder.ins().iconst(types::I32, 0);
    Ok(ValueBinding {
        value: emit_direct_array_load(
            builder,
            priority_ref.slot,
            root,
            TYPE_ID_I32,
            type_table,
            priority_ref.storage_bytes,
            priority_ref.static_len,
            true,
        )?,
        type_id: TYPE_ID_I32,
    })
}

fn emit_typed_priority_queue_guard_state(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    next_order_ref: DirectStorageRef,
    capacity: usize,
    mode: TypedCollectionGuardAction,
    type_table: &TypeTable,
) -> Result<(ValueBinding, Option<TypedCollectionGuardState>), String> {
    let capacity_i32 = i32::try_from(capacity).map_err(|_| {
        format!("typed priority_queue capacity {capacity} exceeds i32 operation range")
    })?;
    if capacity_i32 <= 0 {
        let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
        let metadata_valid = builder.ins().icmp_imm(IntCC::Equal, count, 0);
        emit_typed_collection_metadata_trap(builder, metadata_valid);
        let next_order = if mode == TypedCollectionGuardAction::PriorityQueuePush {
            Some(emit_direct_scalar_load(
                builder,
                next_order_ref,
                TYPE_ID_U32,
                type_table,
            )?)
        } else {
            None
        };
        return Ok((
            ValueBinding {
                value: builder.ins().iconst(types::I32, 0),
                type_id: TYPE_ID_BOOL,
            },
            Some(TypedCollectionGuardState::PriorityQueue { count, next_order }),
        ));
    }
    let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
    let metadata_valid = emit_typed_priority_queue_metadata_valid(builder, count, capacity_i32);
    emit_typed_collection_metadata_trap(builder, metadata_valid);
    let (value, next_order) = match mode {
        TypedCollectionGuardAction::PriorityQueuePush => {
            let next_order =
                emit_direct_scalar_load(builder, next_order_ref, TYPE_ID_U32, type_table)?;
            let has_room =
                builder
                    .ins()
                    .icmp_imm(IntCC::SignedLessThan, count, i64::from(capacity_i32));
            let order_available = builder.ins().icmp_imm(IntCC::NotEqual, next_order, -1);
            let can_push = builder.ins().band(metadata_valid, has_room);
            (
                builder.ins().band(can_push, order_available),
                Some(next_order),
            )
        }
        TypedCollectionGuardAction::PriorityQueuePop
        | TypedCollectionGuardAction::PriorityQueuePeek => {
            let nonempty = builder.ins().icmp_imm(IntCC::SignedGreaterThan, count, 0);
            (builder.ins().band(metadata_valid, nonempty), None)
        }
        _ => (builder.ins().iconst(types::I32, 0), None),
    };
    Ok((
        ValueBinding {
            value,
            type_id: TYPE_ID_BOOL,
        },
        Some(TypedCollectionGuardState::PriorityQueue { count, next_order }),
    ))
}

fn emit_typed_priority_queue_count(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    capacity: usize,
    type_table: &TypeTable,
) -> Result<ValueBinding, String> {
    let capacity_i32 = i32::try_from(capacity).map_err(|_| {
        format!("typed priority_queue capacity {capacity} exceeds i32 operation range")
    })?;
    let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
    let valid = if capacity_i32 == 0 {
        builder.ins().icmp_imm(IntCC::Equal, count, 0)
    } else {
        emit_typed_priority_queue_metadata_valid(builder, count, capacity_i32)
    };
    emit_typed_collection_metadata_trap(builder, valid);
    Ok(ValueBinding {
        value: count,
        type_id: TYPE_ID_I32,
    })
}

fn emit_typed_priority_queue_clear(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    next_order_ref: DirectStorageRef,
    priority_ref: DirectArrayStorageRef,
    order_ref: DirectArrayStorageRef,
    values_ref: DirectArrayStorageRef,
    capacity: usize,
) -> Result<(), String> {
    let zero = builder.ins().iconst(types::I32, 0);
    emit_direct_i32_store(builder, count_ref, zero);
    emit_direct_i32_store(builder, next_order_ref, zero);
    if capacity == 0 {
        return Ok(());
    }
    let capacity_i32 = i32::try_from(capacity).map_err(|_| {
        format!("typed priority_queue capacity {capacity} exceeds i32 operation range")
    })?;
    let condition_block = builder.create_block();
    builder.append_block_param(condition_block, types::I32);
    let body_block = builder.create_block();
    let exit_block = builder.create_block();
    builder.ins().jump(condition_block, &[zero]);

    builder.switch_to_block(condition_block);
    let index = builder.block_params(condition_block)[0];
    let more = builder
        .ins()
        .icmp_imm(IntCC::SignedLessThan, index, i64::from(capacity_i32));
    builder.ins().brif(more, body_block, &[], exit_block, &[]);

    builder.seal_block(body_block);
    builder.switch_to_block(body_block);
    emit_direct_array_store(
        builder,
        priority_ref.slot,
        index,
        zero,
        TYPE_ID_I32,
        priority_ref.storage_bytes,
        priority_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        order_ref.slot,
        index,
        zero,
        TYPE_ID_U32,
        order_ref.storage_bytes,
        order_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        values_ref.slot,
        index,
        zero,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let next = builder.ins().iadd_imm(index, 1);
    builder.ins().jump(condition_block, &[next]);

    builder.seal_block(condition_block);
    builder.seal_block(exit_block);
    builder.switch_to_block(exit_block);
    Ok(())
}

fn try_emit_typed_priority_queue_call(
    builder: &mut FunctionBuilder<'_>,
    target: &str,
    args: &[SimpleExpr],
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<Option<TypedPriorityQueueCallResult>, String> {
    let Some(kind) = TypedPriorityQueueCallKind::from_target(target) else {
        return Ok(None);
    };
    if !is_priority_queue_receiver(args, values_by_name, global_path_types, type_table)? {
        return Ok(None);
    }
    let expected_arity = kind.expected_arity();
    if args.len() != expected_arity {
        return Err(format!(
            "{target} expects {expected_arity} argument(s), found {}",
            args.len()
        ));
    }
    let (path, capacity, count_ref, next_order_ref, priority_ref, order_ref, values_ref) =
        typed_priority_queue_storage_bindings(
            target,
            args,
            values_by_name,
            runtime_call_refs,
            global_path_types,
            type_table,
        )?;
    match kind {
        TypedPriorityQueueCallKind::Push => {
            let priority = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if priority.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} priority argument must have exact i32 type, found {}",
                    priority.type_id
                ));
            }
            let value = emit_simple_expression(
                builder,
                &args[2],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if value.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} value argument must have exact i32 type, found {}",
                    value.type_id
                ));
            }
            match internal_calls.take_typed_collection_guard_state(
                TypedCollectionGuardAction::PriorityQueuePush,
                args,
            ) {
                Some(TypedCollectionGuardState::PriorityQueue {
                    count,
                    next_order: Some(next_order),
                }) => emit_typed_priority_queue_push_fast(
                    builder,
                    count_ref,
                    next_order_ref,
                    priority_ref,
                    order_ref,
                    values_ref,
                    count,
                    next_order,
                    priority.value,
                    value.value,
                    type_table,
                )?,
                Some(_) => {
                    return Err(format!(
                        "{target} for priority_queue path '{path}' received an invalid can_push proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for priority_queue path '{path}' requires its exact direct can_push guard"
                    ));
                }
            }
            Ok(Some(TypedPriorityQueueCallResult::Void))
        }
        TypedPriorityQueueCallKind::Pop => {
            match internal_calls.take_typed_collection_guard_state(
                TypedCollectionGuardAction::PriorityQueuePop,
                args,
            ) {
                Some(TypedCollectionGuardState::PriorityQueue {
                    count,
                    next_order: None,
                }) => emit_typed_priority_queue_pop_fast(
                    builder,
                    count_ref,
                    priority_ref,
                    order_ref,
                    values_ref,
                    count,
                    type_table,
                )?,
                Some(_) => {
                    return Err(format!(
                        "{target} for priority_queue path '{path}' received an invalid can_pop proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for priority_queue path '{path}' requires its exact direct can_pop guard"
                    ));
                }
            }
            Ok(Some(TypedPriorityQueueCallResult::Void))
        }
        TypedPriorityQueueCallKind::Peek => {
            let result = match internal_calls.take_typed_collection_guard_state(
                TypedCollectionGuardAction::PriorityQueuePeek,
                args,
            ) {
                Some(TypedCollectionGuardState::PriorityQueue {
                    next_order: None, ..
                }) => emit_typed_priority_queue_peek_fast(builder, values_ref, type_table)?,
                Some(_) => {
                    return Err(format!(
                        "{target} for priority_queue path '{path}' received an invalid can_peek proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for priority_queue path '{path}' requires its exact direct can_peek guard"
                    ));
                }
            };
            Ok(Some(TypedPriorityQueueCallResult::Value(result)))
        }
        TypedPriorityQueueCallKind::PeekPriority => {
            let result = match internal_calls.take_typed_collection_guard_state(
                TypedCollectionGuardAction::PriorityQueuePeek,
                args,
            ) {
                Some(TypedCollectionGuardState::PriorityQueue {
                    next_order: None, ..
                }) => {
                    emit_typed_priority_queue_peek_priority_fast(builder, priority_ref, type_table)?
                }
                Some(_) => {
                    return Err(format!(
                        "{target} for priority_queue path '{path}' received an invalid can_peek proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for priority_queue path '{path}' requires its exact direct can_peek guard"
                    ));
                }
            };
            Ok(Some(TypedPriorityQueueCallResult::Value(result)))
        }
        TypedPriorityQueueCallKind::Count => Ok(Some(TypedPriorityQueueCallResult::Value(
            emit_typed_priority_queue_count(builder, count_ref, capacity, type_table)?,
        ))),
        TypedPriorityQueueCallKind::Capacity => {
            let capacity = i32::try_from(capacity).map_err(|_| {
                format!(
                    "{target} priority_queue path '{path}' capacity exceeds i32 operation range"
                )
            })?;
            Ok(Some(TypedPriorityQueueCallResult::Value(ValueBinding {
                value: builder.ins().iconst(types::I32, i64::from(capacity)),
                type_id: TYPE_ID_I32,
            })))
        }
        TypedPriorityQueueCallKind::Clear => {
            emit_typed_priority_queue_clear(
                builder,
                count_ref,
                next_order_ref,
                priority_ref,
                order_ref,
                values_ref,
                capacity,
            )?;
            Ok(Some(TypedPriorityQueueCallResult::Void))
        }
        TypedPriorityQueueCallKind::CanPush => {
            let (value, state) = emit_typed_priority_queue_guard_state(
                builder,
                count_ref,
                next_order_ref,
                capacity,
                TypedCollectionGuardAction::PriorityQueuePush,
                type_table,
            )?;
            if let Some(state) = state {
                internal_calls.capture_typed_collection_guard_proof(
                    target,
                    TypedCollectionGuardAction::PriorityQueuePush,
                    args,
                    state,
                );
            }
            Ok(Some(TypedPriorityQueueCallResult::Value(value)))
        }
        TypedPriorityQueueCallKind::CanPop | TypedPriorityQueueCallKind::CanPeek => {
            let action = if matches!(kind, TypedPriorityQueueCallKind::CanPop) {
                TypedCollectionGuardAction::PriorityQueuePop
            } else {
                TypedCollectionGuardAction::PriorityQueuePeek
            };
            let (value, state) = emit_typed_priority_queue_guard_state(
                builder,
                count_ref,
                next_order_ref,
                capacity,
                action,
                type_table,
            )?;
            if let Some(state) = state {
                internal_calls.capture_typed_collection_guard_proof(target, action, args, state);
            }
            Ok(Some(TypedPriorityQueueCallResult::Value(value)))
        }
    }
}

#[derive(Clone, Copy)]
enum TypedRingBufferCallKind {
    Push,
    Pop,
    Peek,
    PhysicalIndex,
    CanPush,
    CanPop,
    CanPeek,
    Count,
    Capacity,
    Clear,
    OverwriteOldest,
}

impl TypedRingBufferCallKind {
    fn from_target(target: &str) -> Option<Self> {
        match target {
            "push" => Some(Self::Push),
            "pop" => Some(Self::Pop),
            "peek" => Some(Self::Peek),
            "physical_index" => Some(Self::PhysicalIndex),
            "can_push" => Some(Self::CanPush),
            "can_pop" => Some(Self::CanPop),
            "can_peek" => Some(Self::CanPeek),
            "count" => Some(Self::Count),
            "capacity" => Some(Self::Capacity),
            "clear" => Some(Self::Clear),
            "overwrite_oldest" => Some(Self::OverwriteOldest),
            _ => None,
        }
    }

    fn expected_arity(self) -> usize {
        match self {
            Self::Push
            | Self::Peek
            | Self::PhysicalIndex
            | Self::CanPeek
            | Self::OverwriteOldest => 2,
            Self::Pop
            | Self::CanPush
            | Self::CanPop
            | Self::Count
            | Self::Capacity
            | Self::Clear => 1,
        }
    }
}

fn try_emit_typed_ring_buffer_call(
    builder: &mut FunctionBuilder<'_>,
    target: &str,
    args: &[SimpleExpr],
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<Option<TypedCircularCallResult>, String> {
    let Some(kind) = TypedRingBufferCallKind::from_target(target) else {
        return Ok(None);
    };
    if !is_typed_collection_receiver(
        args,
        values_by_name,
        global_path_types,
        type_table,
        TypedCollectionKind::RingBuffer,
    )? {
        return Ok(None);
    }
    let expected_arity = kind.expected_arity();
    if args.len() != expected_arity {
        return Err(format!(
            "{target} expects {expected_arity} argument(s), found {}",
            args.len()
        ));
    }
    let (path, capacity, count_ref, head_ref, values_ref) = typed_circular_storage_bindings(
        target,
        args,
        TypedCollectionKind::RingBuffer,
        values_by_name,
        runtime_call_refs,
        global_path_types,
        type_table,
    )?;
    match kind {
        TypedRingBufferCallKind::Push => {
            let value = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if value.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} value argument must have exact i32 type, found {}",
                    value.type_id
                ));
            }
            match internal_calls
                .take_typed_collection_guard_state(TypedCollectionGuardAction::RingBufferPush, args)
            {
                Some(TypedCollectionGuardState::Circular {
                    count,
                    head,
                    physical: None,
                }) => emit_typed_circular_push_fast(
                    builder,
                    count_ref,
                    values_ref,
                    capacity,
                    count,
                    head,
                    value.value,
                )?,
                Some(_) => {
                    return Err(format!(
                        "{target} for ring_buffer path '{path}' received an invalid can_push proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for ring_buffer path '{path}' requires its exact direct can_push guard"
                    ));
                }
            }
            Ok(Some(TypedCircularCallResult::Void))
        }
        TypedRingBufferCallKind::OverwriteOldest => {
            if capacity == 0 {
                return Err(format!(
                    "{target} cannot be called on zero-capacity ring_buffer path '{path}'"
                ));
            }
            let value = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if value.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} value argument must have exact i32 type, found {}",
                    value.type_id
                ));
            }
            emit_typed_circular_overwrite_oldest(
                builder,
                count_ref,
                head_ref,
                values_ref,
                capacity,
                value.value,
                type_table,
            )?;
            Ok(Some(TypedCircularCallResult::Void))
        }
        TypedRingBufferCallKind::CanPush => {
            let (value, state) = emit_typed_circular_guard_state(
                builder,
                count_ref,
                head_ref,
                capacity,
                TypedCollectionGuardAction::RingBufferPush,
                None,
                type_table,
            )?;
            if let Some(state) = state {
                internal_calls.capture_typed_collection_guard_proof(
                    target,
                    TypedCollectionGuardAction::RingBufferPush,
                    args,
                    state,
                );
            }
            Ok(Some(TypedCircularCallResult::Value(value)))
        }
        TypedRingBufferCallKind::CanPop => {
            let (value, state) = emit_typed_circular_guard_state(
                builder,
                count_ref,
                head_ref,
                capacity,
                TypedCollectionGuardAction::RingBufferPop,
                None,
                type_table,
            )?;
            if let Some(state) = state {
                internal_calls.capture_typed_collection_guard_proof(
                    target,
                    TypedCollectionGuardAction::RingBufferPop,
                    args,
                    state,
                );
            }
            Ok(Some(TypedCircularCallResult::Value(value)))
        }
        TypedRingBufferCallKind::CanPeek => {
            let logical_index = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if logical_index.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} logical index argument must have exact i32 type, found {}",
                    logical_index.type_id
                ));
            }
            let (value, state) = emit_typed_circular_guard_state(
                builder,
                count_ref,
                head_ref,
                capacity,
                TypedCollectionGuardAction::RingBufferPeek,
                Some(logical_index.value),
                type_table,
            )?;
            if let Some(state) = state {
                internal_calls.capture_typed_collection_guard_proof(
                    target,
                    TypedCollectionGuardAction::RingBufferPeek,
                    args,
                    state,
                );
            }
            Ok(Some(TypedCircularCallResult::Value(value)))
        }
        TypedRingBufferCallKind::Pop => {
            match internal_calls
                .take_typed_collection_guard_state(TypedCollectionGuardAction::RingBufferPop, args)
            {
                Some(TypedCollectionGuardState::Circular {
                    count,
                    head,
                    physical: None,
                }) => emit_typed_circular_pop_fast(
                    builder, count_ref, head_ref, values_ref, capacity, count, head,
                )?,
                Some(_) => {
                    return Err(format!(
                        "{target} for ring_buffer path '{path}' received an invalid can_pop proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for ring_buffer path '{path}' requires its exact direct can_pop guard"
                    ));
                }
            }
            Ok(Some(TypedCircularCallResult::Void))
        }
        TypedRingBufferCallKind::Peek => {
            let logical_index = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if logical_index.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} logical index argument must have exact i32 type, found {}",
                    logical_index.type_id
                ));
            }
            let result = match internal_calls
                .take_typed_collection_guard_state(TypedCollectionGuardAction::RingBufferPeek, args)
            {
                Some(TypedCollectionGuardState::Circular {
                    physical: Some(physical),
                    ..
                }) => emit_typed_circular_peek_fast(builder, values_ref, physical, type_table)?,
                Some(_) => {
                    return Err(format!(
                        "{target} for ring_buffer path '{path}' received an invalid can_peek proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for ring_buffer path '{path}' requires its exact direct can_peek guard"
                    ));
                }
            };
            Ok(Some(TypedCircularCallResult::Value(result)))
        }
        TypedRingBufferCallKind::PhysicalIndex => {
            let logical_index = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if logical_index.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} logical index argument must have exact i32 type, found {}",
                    logical_index.type_id
                ));
            }
            let physical = match internal_calls
                .take_typed_collection_guard_state(TypedCollectionGuardAction::RingBufferPeek, args)
            {
                Some(TypedCollectionGuardState::Circular {
                    physical: Some(physical),
                    ..
                }) => physical,
                Some(_) => {
                    return Err(format!(
                        "{target} for ring_buffer path '{path}' received an invalid can_peek proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for ring_buffer path '{path}' requires its exact direct can_peek guard"
                    ));
                }
            };
            Ok(Some(TypedCircularCallResult::Value(ValueBinding {
                value: physical,
                type_id: TYPE_ID_I32,
            })))
        }
        TypedRingBufferCallKind::Count => Ok(Some(TypedCircularCallResult::Value(
            emit_typed_circular_count(builder, count_ref, head_ref, capacity, type_table)?,
        ))),
        TypedRingBufferCallKind::Capacity => {
            let capacity = i32::try_from(capacity).map_err(|_| {
                format!("{target} ring_buffer path '{path}' capacity exceeds i32 operation range")
            })?;
            Ok(Some(TypedCircularCallResult::Value(ValueBinding {
                value: builder.ins().iconst(types::I32, i64::from(capacity)),
                type_id: TYPE_ID_I32,
            })))
        }
        TypedRingBufferCallKind::Clear => {
            emit_typed_circular_clear(builder, count_ref, head_ref, values_ref, capacity)?;
            Ok(Some(TypedCircularCallResult::Void))
        }
    }
}

#[derive(Clone, Copy)]
enum TypedStablePoolCallResult {
    Value(ValueBinding),
    Void,
}

#[derive(Clone, Copy)]
enum TypedStablePoolCallKind {
    Insert,
    Remove,
    CanInsert,
    CanRemove,
    Count,
    Capacity,
    Clear,
}

impl TypedStablePoolCallKind {
    fn from_target(target: &str) -> Option<Self> {
        match target {
            "insert" => Some(Self::Insert),
            "remove" => Some(Self::Remove),
            "can_insert" => Some(Self::CanInsert),
            "can_remove" => Some(Self::CanRemove),
            "count" => Some(Self::Count),
            "capacity" => Some(Self::Capacity),
            "clear" => Some(Self::Clear),
            _ => None,
        }
    }

    fn expected_arity(self) -> usize {
        match self {
            Self::Insert | Self::Remove | Self::CanRemove => 2,
            Self::CanInsert | Self::Count | Self::Capacity | Self::Clear => 1,
        }
    }
}

fn typed_stable_pool_storage_bindings(
    target: &str,
    args: &[SimpleExpr],
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    global_path_types: &GlobalPathTypeMap,
    type_table: &TypeTable,
) -> Result<
    (
        String,
        usize,
        DirectStorageRef,
        DirectArrayStorageRef,
        DirectArrayStorageRef,
    ),
    String,
> {
    let Some(SimpleExpr::Identifier(path)) = args.first() else {
        return Err(format!(
            "{target} first argument must be an exact persistent typed collection path"
        ));
    };
    let root = path.split('.').next().unwrap_or(path);
    if values_by_name.contains_key(root) {
        return Err(format!(
            "{target} first argument must be an exact persistent typed collection path"
        ));
    }
    let type_id = global_path_types.get(path).copied().ok_or_else(|| {
        format!(
            "{target} first argument '{}' is not a persistent typed collection path",
            path
        )
    })?;
    if !type_table.is_typed_collection_type(type_id) {
        return Err(format!(
            "{target} requires persistent stable_pool path '{}', found non-typed state type {}",
            path, type_id
        ));
    }
    let type_name = type_table
        .type_info(type_id)
        .map(|info| info.name.as_str())
        .ok_or_else(|| format!("{target} path '{}' has unknown type {}", path, type_id))?;
    let descriptor = type_table
        .parse_typed_collection_descriptor(type_name)?
        .ok_or_else(|| {
            format!(
                "{target} path '{}' has no compiler-owned typed collection descriptor",
                path
            )
        })?;
    if descriptor.kind != TypedCollectionKind::StablePool {
        return Err(format!(
            "{target} requires persistent stable_pool path '{}', found {}",
            path,
            descriptor.kind_name()
        ));
    }
    if descriptor.element_type != Some(TYPE_ID_I32) {
        return Err(format!(
            "{target} requires stable_pool path '{}' with i32 payload",
            path
        ));
    }
    let capacity = usize::try_from(descriptor.capacity).map_err(|_| {
        format!(
            "{target} stable_pool path '{}' capacity {} does not fit the target index type",
            path, descriptor.capacity
        )
    })?;
    let direct_storage = runtime_call_refs.direct_storage.as_ref().ok_or_else(|| {
        format!(
            "{target} for typed stable_pool '{}' requires direct storage bindings",
            path
        )
    })?;
    let count_path = format!("{path}.count");
    let count = direct_storage
        .scalars
        .get(&count_path)
        .copied()
        .ok_or_else(|| {
            format!(
                "{target} for typed stable_pool '{}' is missing direct scalar binding '{}.count'",
                path, path
            )
        })?;
    let occupied = direct_storage
        .arrays
        .get(&(path.to_string(), String::from("occupied")))
        .copied()
        .ok_or_else(|| {
            format!(
                "{target} for typed stable_pool '{}' is missing direct array binding '{}.occupied'",
                path, path
            )
        })?;
    if occupied.storage_bytes != 1 || occupied.static_len != Some(capacity) {
        return Err(format!(
            "{target} for typed stable_pool '{}' requires a u8 occupied binding with static length {}, found {} bytes and length {:?}",
            path,
            capacity,
            occupied.storage_bytes,
            occupied.static_len
        ));
    }
    let values = direct_storage
        .arrays
        .get(&(path.to_string(), String::from("values")))
        .copied()
        .ok_or_else(|| {
            format!(
                "{target} for typed stable_pool '{}' is missing direct array binding '{}.values'",
                path, path
            )
        })?;
    if values.storage_bytes != 4 || values.static_len != Some(capacity) {
        return Err(format!(
            "{target} for typed stable_pool '{}' requires an i32 values binding with static length {}, found {} bytes and length {:?}",
            path,
            capacity,
            values.storage_bytes,
            values.static_len
        ));
    }
    Ok((path.clone(), capacity, count, occupied, values))
}

fn emit_typed_stable_pool_scan(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    occupied_ref: DirectArrayStorageRef,
    capacity: usize,
    type_table: &TypeTable,
) -> Result<(Value, Value, Value), String> {
    let capacity_i32 = i32::try_from(capacity).map_err(|_| {
        format!("typed stable_pool capacity {capacity} exceeds i32 operation range")
    })?;
    if capacity_i32 <= 0 {
        return Err("typed stable_pool metadata scan requires positive capacity".to_string());
    }
    let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
    let count_non_negative = builder
        .ins()
        .icmp_imm(IntCC::SignedGreaterThanOrEqual, count, 0);
    let count_within_capacity =
        builder
            .ins()
            .icmp_imm(IntCC::SignedLessThanOrEqual, count, i64::from(capacity_i32));
    let count_valid = builder
        .ins()
        .band(count_non_negative, count_within_capacity);

    let scan_block = builder.create_block();
    builder.append_block_param(scan_block, types::I32);
    builder.append_block_param(scan_block, types::I32);
    builder.append_block_param(scan_block, types::I32);
    let body_block = builder.create_block();
    builder.append_block_param(body_block, types::I32);
    builder.append_block_param(body_block, types::I32);
    builder.append_block_param(body_block, types::I32);
    let invalid_count_block = builder.create_block();
    let invalid_occupied_block = builder.create_block();
    let result_block = builder.create_block();
    builder.append_block_param(result_block, types::I32);
    builder.append_block_param(result_block, types::I32);
    builder.append_block_param(result_block, types::I8);
    let initial_index = builder.ins().iconst(types::I32, 0);
    let initial_total = builder.ins().iconst(types::I32, 0);
    let initial_first_free = builder.ins().iconst(types::I32, -1);
    builder.ins().brif(
        count_valid,
        scan_block,
        &[initial_index, initial_total, initial_first_free],
        invalid_count_block,
        &[],
    );

    builder.seal_block(invalid_count_block);
    builder.switch_to_block(invalid_count_block);
    let zero = builder.ins().iconst(types::I32, 0);
    let invalid_first_free = builder.ins().iconst(types::I32, -1);
    let invalid = builder.ins().iconst(types::I8, 0);
    builder
        .ins()
        .jump(result_block, &[zero, invalid_first_free, invalid]);

    builder.switch_to_block(scan_block);
    let index = builder.block_params(scan_block)[0];
    let occupied_total = builder.block_params(scan_block)[1];
    let first_free = builder.block_params(scan_block)[2];
    let more = builder
        .ins()
        .icmp_imm(IntCC::SignedLessThan, index, i64::from(capacity_i32));
    let scan_valid = builder.ins().iconst(types::I8, 1);
    builder.ins().brif(
        more,
        body_block,
        &[index, occupied_total, first_free],
        result_block,
        &[occupied_total, first_free, scan_valid],
    );

    builder.switch_to_block(body_block);
    let body_index = builder.block_params(body_block)[0];
    let body_total = builder.block_params(body_block)[1];
    let body_first_free = builder.block_params(body_block)[2];
    let occupied_value = emit_direct_array_load(
        builder,
        occupied_ref.slot,
        body_index,
        TYPE_ID_U8,
        type_table,
        occupied_ref.storage_bytes,
        occupied_ref.static_len,
        true,
    )?;
    let is_zero = builder.ins().icmp_imm(IntCC::Equal, occupied_value, 0);
    let is_one = builder.ins().icmp_imm(IntCC::Equal, occupied_value, 1);
    let occupied_valid = builder.ins().bor(is_zero, is_one);
    let next_index = builder.ins().iadd_imm(body_index, 1);
    let next_total = builder.ins().iadd(body_total, occupied_value);
    let no_free_recorded = builder.ins().icmp_imm(IntCC::Equal, body_first_free, -1);
    let record_free = builder.ins().band(no_free_recorded, is_zero);
    let next_first_free = builder
        .ins()
        .select(record_free, body_index, body_first_free);
    builder.ins().brif(
        occupied_valid,
        scan_block,
        &[next_index, next_total, next_first_free],
        invalid_occupied_block,
        &[],
    );

    builder.seal_block(invalid_occupied_block);
    builder.switch_to_block(invalid_occupied_block);
    let zero = builder.ins().iconst(types::I32, 0);
    let invalid_first_free = builder.ins().iconst(types::I32, -1);
    let invalid = builder.ins().iconst(types::I8, 0);
    builder
        .ins()
        .jump(result_block, &[zero, invalid_first_free, invalid]);

    builder.seal_block(scan_block);
    builder.seal_block(body_block);
    builder.seal_block(result_block);
    builder.switch_to_block(result_block);
    let scanned_total = builder.block_params(result_block)[0];
    let scanned_first_free = builder.block_params(result_block)[1];
    let scanned_valid = builder.block_params(result_block)[2];
    let count_matches = builder.ins().icmp(IntCC::Equal, scanned_total, count);
    let metadata_valid = builder.ins().band(scanned_valid, count_matches);
    Ok((count, scanned_first_free, metadata_valid))
}

fn emit_typed_stable_pool_insert_fast(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    occupied_ref: DirectArrayStorageRef,
    values_ref: DirectArrayStorageRef,
    count: Value,
    first_free: Value,
    value: Value,
) -> Result<ValueBinding, String> {
    let occupied_one = builder.ins().iconst(types::I32, 1);
    emit_direct_array_store(
        builder,
        occupied_ref.slot,
        first_free,
        occupied_one,
        TYPE_ID_U8,
        occupied_ref.storage_bytes,
        occupied_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        values_ref.slot,
        first_free,
        value,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let next_count = builder.ins().iadd_imm(count, 1);
    emit_direct_i32_store(builder, count_ref, next_count);
    Ok(ValueBinding {
        value: first_free,
        type_id: TYPE_ID_I32,
    })
}

fn emit_typed_stable_pool_remove_fast(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    occupied_ref: DirectArrayStorageRef,
    values_ref: DirectArrayStorageRef,
    count: Value,
    index: Value,
) -> Result<(), String> {
    let zero = builder.ins().iconst(types::I32, 0);
    emit_direct_array_store(
        builder,
        occupied_ref.slot,
        index,
        zero,
        TYPE_ID_U8,
        occupied_ref.storage_bytes,
        occupied_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        values_ref.slot,
        index,
        zero,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let next_count = builder.ins().iadd_imm(count, -1);
    emit_direct_i32_store(builder, count_ref, next_count);
    Ok(())
}

fn emit_typed_stable_pool_clear(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    occupied_ref: DirectArrayStorageRef,
    values_ref: DirectArrayStorageRef,
    capacity: usize,
) -> Result<(), String> {
    let zero = builder.ins().iconst(types::I32, 0);
    emit_direct_i32_store(builder, count_ref, zero);
    if capacity == 0 {
        return Ok(());
    }
    let capacity_i32 = i32::try_from(capacity).map_err(|_| {
        format!("typed stable_pool capacity {capacity} exceeds i32 operation range")
    })?;
    let condition_block = builder.create_block();
    let body_block = builder.create_block();
    let exit_block = builder.create_block();
    builder.append_block_param(condition_block, types::I32);
    builder.ins().jump(condition_block, &[zero]);

    builder.switch_to_block(condition_block);
    let index = builder.block_params(condition_block)[0];
    let more = builder
        .ins()
        .icmp_imm(IntCC::SignedLessThan, index, i64::from(capacity_i32));
    builder.ins().brif(more, body_block, &[], exit_block, &[]);

    builder.seal_block(body_block);
    builder.switch_to_block(body_block);
    emit_direct_array_store(
        builder,
        occupied_ref.slot,
        index,
        zero,
        TYPE_ID_U8,
        occupied_ref.storage_bytes,
        occupied_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        values_ref.slot,
        index,
        zero,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let next = builder.ins().iadd_imm(index, 1);
    builder.ins().jump(condition_block, &[next]);
    builder.seal_block(condition_block);

    builder.seal_block(exit_block);
    builder.switch_to_block(exit_block);
    Ok(())
}

fn emit_typed_stable_pool_count(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    occupied_ref: DirectArrayStorageRef,
    capacity: usize,
    type_table: &TypeTable,
) -> Result<ValueBinding, String> {
    let (count, metadata_valid) = if capacity == 0 {
        let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
        let valid = builder.ins().icmp_imm(IntCC::Equal, count, 0);
        (count, valid)
    } else {
        let (count, _first_free, valid) =
            emit_typed_stable_pool_scan(builder, count_ref, occupied_ref, capacity, type_table)?;
        (count, valid)
    };
    emit_typed_collection_metadata_trap(builder, metadata_valid);
    Ok(ValueBinding {
        value: count,
        type_id: TYPE_ID_I32,
    })
}

fn try_emit_typed_stable_pool_call(
    builder: &mut FunctionBuilder<'_>,
    target: &str,
    args: &[SimpleExpr],
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<Option<TypedStablePoolCallResult>, String> {
    let Some(kind) = TypedStablePoolCallKind::from_target(target) else {
        return Ok(None);
    };
    if !is_typed_collection_receiver(
        args,
        values_by_name,
        global_path_types,
        type_table,
        TypedCollectionKind::StablePool,
    )? {
        return Ok(None);
    }
    let expected_arity = kind.expected_arity();
    if args.len() != expected_arity {
        return Err(format!(
            "{target} expects {expected_arity} argument(s), found {}",
            args.len()
        ));
    }
    let (path, capacity, count_ref, occupied_ref, values_ref) = typed_stable_pool_storage_bindings(
        target,
        args,
        values_by_name,
        runtime_call_refs,
        global_path_types,
        type_table,
    )?;
    match kind {
        TypedStablePoolCallKind::Insert => {
            let value = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if value.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} value argument must have exact i32 type, found {}",
                    value.type_id
                ));
            }
            let result = match internal_calls.take_typed_collection_guard_state(
                TypedCollectionGuardAction::StablePoolInsert,
                args,
            ) {
                Some(TypedCollectionGuardState::StablePool {
                    count,
                    index_or_first_free,
                }) => emit_typed_stable_pool_insert_fast(
                    builder,
                    count_ref,
                    occupied_ref,
                    values_ref,
                    count,
                    index_or_first_free,
                    value.value,
                )?,
                Some(_) => {
                    return Err(format!(
                        "{target} for stable_pool path '{path}' received an invalid can_insert proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for stable_pool path '{path}' requires its exact direct can_insert guard"
                    ));
                }
            };
            Ok(Some(TypedStablePoolCallResult::Value(result)))
        }
        TypedStablePoolCallKind::Remove => {
            let index = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if index.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} index argument must have exact i32 type, found {}",
                    index.type_id
                ));
            }
            match internal_calls.take_typed_collection_guard_state(
                TypedCollectionGuardAction::StablePoolRemove,
                args,
            ) {
                Some(TypedCollectionGuardState::StablePool {
                    count,
                    index_or_first_free,
                }) => emit_typed_stable_pool_remove_fast(
                    builder,
                    count_ref,
                    occupied_ref,
                    values_ref,
                    count,
                    index_or_first_free,
                )?,
                Some(_) => {
                    return Err(format!(
                        "{target} for stable_pool path '{path}' received an invalid can_remove proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for stable_pool path '{path}' requires its exact direct can_remove guard"
                    ));
                }
            }
            Ok(Some(TypedStablePoolCallResult::Void))
        }
        TypedStablePoolCallKind::Count => Ok(Some(TypedStablePoolCallResult::Value(
            emit_typed_stable_pool_count(builder, count_ref, occupied_ref, capacity, type_table)?,
        ))),
        TypedStablePoolCallKind::Capacity => {
            let capacity = i32::try_from(capacity).map_err(|_| {
                format!("{target} stable_pool path '{path}' capacity exceeds i32 operation range")
            })?;
            Ok(Some(TypedStablePoolCallResult::Value(ValueBinding {
                value: builder.ins().iconst(types::I32, i64::from(capacity)),
                type_id: TYPE_ID_I32,
            })))
        }
        TypedStablePoolCallKind::Clear => {
            emit_typed_stable_pool_clear(builder, count_ref, occupied_ref, values_ref, capacity)?;
            Ok(Some(TypedStablePoolCallResult::Void))
        }
        TypedStablePoolCallKind::CanInsert => {
            let (valid, proof_state) = if capacity == 0 {
                emit_typed_zero_capacity_count_trap(builder, count_ref, type_table)?;
                let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
                let first_free = builder.ins().iconst(types::I32, -1);
                (
                    builder.ins().iconst(types::I32, 0),
                    Some(TypedCollectionGuardState::StablePool {
                        count,
                        index_or_first_free: first_free,
                    }),
                )
            } else {
                let (count, first_free, metadata_valid) = emit_typed_stable_pool_scan(
                    builder,
                    count_ref,
                    occupied_ref,
                    capacity,
                    type_table,
                )?;
                emit_typed_collection_metadata_trap(builder, metadata_valid);
                let has_free =
                    builder
                        .ins()
                        .icmp_imm(IntCC::SignedGreaterThanOrEqual, first_free, 0);
                let count_has_capacity = builder.ins().icmp_imm(
                    IntCC::SignedLessThan,
                    count,
                    i64::try_from(capacity).unwrap_or(i64::MAX),
                );
                let can_insert = builder.ins().band(has_free, count_has_capacity);
                (
                    builder.ins().band(metadata_valid, can_insert),
                    Some(TypedCollectionGuardState::StablePool {
                        count,
                        index_or_first_free: first_free,
                    }),
                )
            };
            if let Some(state) = proof_state {
                internal_calls.capture_typed_collection_guard_proof(
                    target,
                    TypedCollectionGuardAction::StablePoolInsert,
                    args,
                    state,
                );
            }
            Ok(Some(TypedStablePoolCallResult::Value(ValueBinding {
                value: valid,
                type_id: TYPE_ID_BOOL,
            })))
        }
        TypedStablePoolCallKind::CanRemove => {
            let index = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if index.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} index argument must have exact i32 type, found {}",
                    index.type_id
                ));
            }
            let (valid, proof_state) = if capacity == 0 {
                emit_typed_zero_capacity_count_trap(builder, count_ref, type_table)?;
                let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
                (
                    builder.ins().iconst(types::I32, 0),
                    Some(TypedCollectionGuardState::StablePool {
                        count,
                        index_or_first_free: index.value,
                    }),
                )
            } else {
                let (count, _first_free, metadata_valid) = emit_typed_stable_pool_scan(
                    builder,
                    count_ref,
                    occupied_ref,
                    capacity,
                    type_table,
                )?;
                emit_typed_collection_metadata_trap(builder, metadata_valid);
                let index_non_negative =
                    builder
                        .ins()
                        .icmp_imm(IntCC::SignedGreaterThanOrEqual, index.value, 0);
                let index_below_capacity = builder.ins().icmp_imm(
                    IntCC::SignedLessThan,
                    index.value,
                    i64::try_from(capacity).unwrap_or(i64::MAX),
                );
                let index_valid = builder.ins().band(index_non_negative, index_below_capacity);
                let candidate = builder.ins().band(metadata_valid, index_valid);
                let load_block = builder.create_block();
                let reject_block = builder.create_block();
                let merge_block = builder.create_block();
                builder.append_block_param(merge_block, types::I32);
                builder
                    .ins()
                    .brif(candidate, load_block, &[], reject_block, &[]);
                builder.seal_block(load_block);
                builder.switch_to_block(load_block);
                let occupied = emit_direct_array_load(
                    builder,
                    occupied_ref.slot,
                    index.value,
                    TYPE_ID_U8,
                    type_table,
                    occupied_ref.storage_bytes,
                    occupied_ref.static_len,
                    true,
                )?;
                let occupied = builder.ins().icmp_imm(IntCC::Equal, occupied, 1);
                let occupied = builder.ins().uextend(types::I32, occupied);
                builder.ins().jump(merge_block, &[occupied]);
                builder.seal_block(reject_block);
                builder.switch_to_block(reject_block);
                let false_value = builder.ins().iconst(types::I32, 0);
                builder.ins().jump(merge_block, &[false_value]);
                builder.seal_block(merge_block);
                builder.switch_to_block(merge_block);
                (
                    builder.block_params(merge_block)[0],
                    Some(TypedCollectionGuardState::StablePool {
                        count,
                        index_or_first_free: index.value,
                    }),
                )
            };
            if let Some(state) = proof_state {
                internal_calls.capture_typed_collection_guard_proof(
                    target,
                    TypedCollectionGuardAction::StablePoolRemove,
                    args,
                    state,
                );
            }
            Ok(Some(TypedStablePoolCallResult::Value(ValueBinding {
                value: valid,
                type_id: TYPE_ID_BOOL,
            })))
        }
    }
}

#[derive(Clone, Copy)]
enum TypedKeyedCallResult {
    Value(ValueBinding),
    Void,
}

#[derive(Clone, Copy)]
enum TypedMapCallKind {
    Put,
    Get,
    Contains,
    Remove,
    CanPut,
    CanGet,
    CanRemove,
}

impl TypedMapCallKind {
    fn from_target(target: &str) -> Option<Self> {
        match target {
            "put" => Some(Self::Put),
            "get" => Some(Self::Get),
            "contains" => Some(Self::Contains),
            "remove" => Some(Self::Remove),
            "can_put" => Some(Self::CanPut),
            "can_get" => Some(Self::CanGet),
            "can_remove" => Some(Self::CanRemove),
            _ => None,
        }
    }

    fn expected_arity(self) -> usize {
        match self {
            Self::Put => 3,
            Self::Get
            | Self::Contains
            | Self::Remove
            | Self::CanGet
            | Self::CanRemove
            | Self::CanPut => 2,
        }
    }
}

#[derive(Clone, Copy)]
enum TypedSetCallKind {
    Add,
    Contains,
    Remove,
    CanAdd,
    CanRemove,
}

impl TypedSetCallKind {
    fn from_target(target: &str) -> Option<Self> {
        match target {
            "add" => Some(Self::Add),
            "contains" => Some(Self::Contains),
            "remove" => Some(Self::Remove),
            "can_add" => Some(Self::CanAdd),
            "can_remove" => Some(Self::CanRemove),
            _ => None,
        }
    }
}

fn typed_keyed_storage_bindings(
    target: &str,
    args: &[SimpleExpr],
    expected_kind: TypedCollectionKind,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    global_path_types: &GlobalPathTypeMap,
    type_table: &TypeTable,
) -> Result<
    (
        String,
        usize,
        DirectStorageRef,
        DirectArrayStorageRef,
        DirectArrayStorageRef,
        Option<DirectArrayStorageRef>,
    ),
    String,
> {
    let Some(SimpleExpr::Identifier(path)) = args.first() else {
        return Err(format!(
            "{target} first argument must be an exact persistent typed collection path"
        ));
    };
    let root = path.split('.').next().unwrap_or(path);
    if values_by_name.contains_key(root) {
        return Err(format!(
            "{target} first argument must be an exact persistent typed collection path"
        ));
    }
    let type_id = global_path_types.get(path).copied().ok_or_else(|| {
        format!(
            "{target} first argument '{}' is not a persistent typed collection path",
            path
        )
    })?;
    if !type_table.is_typed_collection_type(type_id) {
        return Err(format!(
            "{target} requires persistent {} path '{}', found non-typed state type {}",
            expected_kind.as_str(),
            path,
            type_id
        ));
    }
    let type_name = type_table
        .type_info(type_id)
        .map(|info| info.name.as_str())
        .ok_or_else(|| format!("{target} path '{}' has unknown type {}", path, type_id))?;
    let descriptor = type_table
        .parse_typed_collection_descriptor(type_name)?
        .ok_or_else(|| {
            format!(
                "{target} path '{}' has no compiler-owned typed collection descriptor",
                path
            )
        })?;
    if descriptor.kind != expected_kind {
        return Err(format!(
            "{target} requires persistent {} path '{}', found {}",
            expected_kind.as_str(),
            path,
            descriptor.kind_name()
        ));
    }
    if descriptor.key_type != Some(TYPE_ID_I32) {
        return Err(format!(
            "{target} requires {} path '{}' with i32 keys",
            expected_kind.as_str(),
            path
        ));
    }
    if expected_kind == TypedCollectionKind::Map && descriptor.value_type != Some(TYPE_ID_I32) {
        return Err(format!(
            "{target} requires map path '{}' with i32 values",
            path
        ));
    }
    let capacity = usize::try_from(descriptor.capacity).map_err(|_| {
        format!(
            "{target} {} path '{}' capacity {} does not fit the target index type",
            expected_kind.as_str(),
            path,
            descriptor.capacity
        )
    })?;
    let direct_storage = runtime_call_refs.direct_storage.as_ref().ok_or_else(|| {
        format!(
            "{target} for typed {} '{}' requires direct storage bindings",
            expected_kind.as_str(),
            path
        )
    })?;
    let count_path = format!("{path}.count");
    let count = direct_storage
        .scalars
        .get(&count_path)
        .copied()
        .ok_or_else(|| {
            format!(
                "{target} for typed {} '{}' is missing direct scalar binding '{}.count'",
                expected_kind.as_str(),
                path,
                path
            )
        })?;
    let occupied = direct_storage
        .arrays
        .get(&(path.to_string(), String::from("occupied")))
        .copied()
        .ok_or_else(|| {
            format!(
                "{target} for typed {} '{}' is missing direct array binding '{}.occupied'",
                expected_kind.as_str(),
                path,
                path
            )
        })?;
    if occupied.storage_bytes != 1 || occupied.static_len != Some(capacity) {
        return Err(format!(
            "{target} for typed {} '{}' requires a u8 occupied binding with static length {}, found {} bytes and length {:?}",
            expected_kind.as_str(),
            path,
            capacity,
            occupied.storage_bytes,
            occupied.static_len
        ));
    }
    let keys = direct_storage
        .arrays
        .get(&(path.to_string(), String::from("keys")))
        .copied()
        .ok_or_else(|| {
            format!(
                "{target} for typed {} '{}' is missing direct array binding '{}.keys'",
                expected_kind.as_str(),
                path,
                path
            )
        })?;
    if keys.storage_bytes != 4 || keys.static_len != Some(capacity) {
        return Err(format!(
            "{target} for typed {} '{}' requires an i32 keys binding with static length {}, found {} bytes and length {:?}",
            expected_kind.as_str(),
            path,
            capacity,
            keys.storage_bytes,
            keys.static_len
        ));
    }
    let values = if expected_kind == TypedCollectionKind::Map {
        let values = direct_storage
            .arrays
            .get(&(path.to_string(), String::from("values")))
            .copied()
            .ok_or_else(|| {
                format!(
                    "{target} for typed map '{}' is missing direct array binding '{}.values'",
                    path, path
                )
            })?;
        if values.storage_bytes != 4 || values.static_len != Some(capacity) {
            return Err(format!(
                "{target} for typed map '{}' requires an i32 values binding with static length {}, found {} bytes and length {:?}",
                path,
                capacity,
                values.storage_bytes,
                values.static_len
            ));
        }
        Some(values)
    } else {
        None
    };
    Ok((path.clone(), capacity, count, occupied, keys, values))
}

fn emit_typed_keyed_scan(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    occupied_ref: DirectArrayStorageRef,
    keys_ref: DirectArrayStorageRef,
    capacity: usize,
    target_key: Value,
    type_table: &TypeTable,
) -> Result<(Value, Value, Value, Value), String> {
    let capacity_i32 = i32::try_from(capacity)
        .map_err(|_| format!("typed keyed collection capacity {capacity} exceeds i32 range"))?;
    if capacity_i32 <= 0 {
        return Err("typed keyed collection scan requires positive capacity".to_string());
    }
    let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
    let count_non_negative = builder
        .ins()
        .icmp_imm(IntCC::SignedGreaterThanOrEqual, count, 0);
    let count_within_capacity =
        builder
            .ins()
            .icmp_imm(IntCC::SignedLessThanOrEqual, count, i64::from(capacity_i32));
    let count_valid = builder
        .ins()
        .band(count_non_negative, count_within_capacity);

    let scan_block = builder.create_block();
    builder.append_block_param(scan_block, types::I32);
    builder.append_block_param(scan_block, types::I32);
    builder.append_block_param(scan_block, types::I32);
    builder.append_block_param(scan_block, types::I32);
    let body_block = builder.create_block();
    builder.append_block_param(body_block, types::I32);
    builder.append_block_param(body_block, types::I32);
    builder.append_block_param(body_block, types::I32);
    builder.append_block_param(body_block, types::I32);
    let invalid_count_block = builder.create_block();
    let invalid_occupied_block = builder.create_block();
    let result_block = builder.create_block();
    builder.append_block_param(result_block, types::I32);
    builder.append_block_param(result_block, types::I32);
    builder.append_block_param(result_block, types::I32);
    builder.append_block_param(result_block, types::I8);

    let initial_index = builder.ins().iconst(types::I32, 0);
    let initial_total = builder.ins().iconst(types::I32, 0);
    let initial_existing = builder.ins().iconst(types::I32, -1);
    let initial_free = builder.ins().iconst(types::I32, -1);
    builder.ins().brif(
        count_valid,
        scan_block,
        &[initial_index, initial_total, initial_existing, initial_free],
        invalid_count_block,
        &[],
    );

    builder.seal_block(invalid_count_block);
    builder.switch_to_block(invalid_count_block);
    let zero = builder.ins().iconst(types::I32, 0);
    let invalid_index = builder.ins().iconst(types::I32, -1);
    let invalid = builder.ins().iconst(types::I8, 0);
    builder
        .ins()
        .jump(result_block, &[zero, invalid_index, invalid_index, invalid]);

    builder.switch_to_block(scan_block);
    let index = builder.block_params(scan_block)[0];
    let occupied_total = builder.block_params(scan_block)[1];
    let existing = builder.block_params(scan_block)[2];
    let first_free = builder.block_params(scan_block)[3];
    let more = builder
        .ins()
        .icmp_imm(IntCC::SignedLessThan, index, i64::from(capacity_i32));
    let scan_valid = builder.ins().iconst(types::I8, 1);
    builder.ins().brif(
        more,
        body_block,
        &[index, occupied_total, existing, first_free],
        result_block,
        &[occupied_total, existing, first_free, scan_valid],
    );

    builder.switch_to_block(body_block);
    let body_index = builder.block_params(body_block)[0];
    let body_total = builder.block_params(body_block)[1];
    let body_existing = builder.block_params(body_block)[2];
    let body_first_free = builder.block_params(body_block)[3];
    let occupied_value = emit_direct_array_load(
        builder,
        occupied_ref.slot,
        body_index,
        TYPE_ID_U8,
        type_table,
        occupied_ref.storage_bytes,
        occupied_ref.static_len,
        true,
    )?;
    let key_value = emit_direct_array_load(
        builder,
        keys_ref.slot,
        body_index,
        TYPE_ID_I32,
        type_table,
        keys_ref.storage_bytes,
        keys_ref.static_len,
        true,
    )?;
    let is_zero = builder.ins().icmp_imm(IntCC::Equal, occupied_value, 0);
    let is_one = builder.ins().icmp_imm(IntCC::Equal, occupied_value, 1);
    let occupied_valid = builder.ins().bor(is_zero, is_one);
    let key_matches = builder.ins().icmp(IntCC::Equal, key_value, target_key);
    let is_existing = builder.ins().band(is_one, key_matches);
    let no_existing_recorded = builder.ins().icmp_imm(IntCC::Equal, body_existing, -1);
    let record_existing = builder.ins().band(no_existing_recorded, is_existing);
    let next_existing = builder
        .ins()
        .select(record_existing, body_index, body_existing);
    let no_free_recorded = builder.ins().icmp_imm(IntCC::Equal, body_first_free, -1);
    let record_free = builder.ins().band(no_free_recorded, is_zero);
    let next_first_free = builder
        .ins()
        .select(record_free, body_index, body_first_free);
    let next_index = builder.ins().iadd_imm(body_index, 1);
    let next_total = builder.ins().iadd(body_total, occupied_value);
    builder.ins().brif(
        occupied_valid,
        scan_block,
        &[next_index, next_total, next_existing, next_first_free],
        invalid_occupied_block,
        &[],
    );

    builder.seal_block(invalid_occupied_block);
    builder.switch_to_block(invalid_occupied_block);
    let zero = builder.ins().iconst(types::I32, 0);
    let invalid_index = builder.ins().iconst(types::I32, -1);
    let invalid = builder.ins().iconst(types::I8, 0);
    builder
        .ins()
        .jump(result_block, &[zero, invalid_index, invalid_index, invalid]);

    builder.seal_block(scan_block);
    builder.seal_block(body_block);
    builder.seal_block(result_block);
    builder.switch_to_block(result_block);
    let scanned_total = builder.block_params(result_block)[0];
    let scanned_existing = builder.block_params(result_block)[1];
    let scanned_first_free = builder.block_params(result_block)[2];
    let scanned_valid = builder.block_params(result_block)[3];
    let count_matches = builder.ins().icmp(IntCC::Equal, scanned_total, count);
    let metadata_valid = builder.ins().band(scanned_valid, count_matches);
    Ok((count, scanned_existing, scanned_first_free, metadata_valid))
}

fn emit_typed_keyed_unique(
    builder: &mut FunctionBuilder<'_>,
    occupied_ref: DirectArrayStorageRef,
    keys_ref: DirectArrayStorageRef,
    capacity: usize,
    type_table: &TypeTable,
) -> Result<Value, String> {
    let capacity_i32 = i32::try_from(capacity)
        .map_err(|_| format!("typed keyed collection capacity {capacity} exceeds i32 range"))?;
    if capacity_i32 <= 0 {
        return Err(
            "typed keyed collection uniqueness scan requires positive capacity".to_string(),
        );
    }
    let outer_block = builder.create_block();
    builder.append_block_param(outer_block, types::I32);
    builder.append_block_param(outer_block, types::I8);
    let outer_body = builder.create_block();
    builder.append_block_param(outer_body, types::I32);
    builder.append_block_param(outer_body, types::I8);
    let inner_block = builder.create_block();
    builder.append_block_param(inner_block, types::I32);
    builder.append_block_param(inner_block, types::I8);
    builder.append_block_param(inner_block, types::I32);
    builder.append_block_param(inner_block, types::I32);
    let inner_body = builder.create_block();
    builder.append_block_param(inner_body, types::I32);
    builder.append_block_param(inner_body, types::I8);
    builder.append_block_param(inner_body, types::I32);
    builder.append_block_param(inner_body, types::I32);
    let result_block = builder.create_block();
    builder.append_block_param(result_block, types::I8);

    let zero = builder.ins().iconst(types::I32, 0);
    let one = builder.ins().iconst(types::I8, 1);
    builder.ins().jump(outer_block, &[zero, one]);

    builder.switch_to_block(outer_block);
    let outer_index = builder.block_params(outer_block)[0];
    let outer_valid = builder.block_params(outer_block)[1];
    let outer_more =
        builder
            .ins()
            .icmp_imm(IntCC::SignedLessThan, outer_index, i64::from(capacity_i32));
    builder.ins().brif(
        outer_more,
        outer_body,
        &[outer_index, outer_valid],
        result_block,
        &[outer_valid],
    );

    builder.switch_to_block(outer_body);
    let body_index = builder.block_params(outer_body)[0];
    let body_valid = builder.block_params(outer_body)[1];
    let occupied_value = emit_direct_array_load(
        builder,
        occupied_ref.slot,
        body_index,
        TYPE_ID_U8,
        type_table,
        occupied_ref.storage_bytes,
        occupied_ref.static_len,
        true,
    )?;
    let key_value = emit_direct_array_load(
        builder,
        keys_ref.slot,
        body_index,
        TYPE_ID_I32,
        type_table,
        keys_ref.storage_bytes,
        keys_ref.static_len,
        true,
    )?;
    let occupied = builder.ins().icmp_imm(IntCC::Equal, occupied_value, 1);
    let next_outer_index = builder.ins().iadd_imm(body_index, 1);
    let inner_zero = builder.ins().iconst(types::I32, 0);
    let inner_one = builder.ins().iconst(types::I8, 1);
    builder.ins().brif(
        occupied,
        inner_block,
        &[inner_zero, inner_one, key_value, body_index],
        outer_block,
        &[next_outer_index, body_valid],
    );

    builder.switch_to_block(inner_block);
    let inner_index = builder.block_params(inner_block)[0];
    let inner_valid = builder.block_params(inner_block)[1];
    let current_key = builder.block_params(inner_block)[2];
    let current_outer_index = builder.block_params(inner_block)[3];
    let prior_exists = builder
        .ins()
        .icmp(IntCC::SignedLessThan, inner_index, current_outer_index);
    let after_inner_valid = builder.ins().band(body_valid, inner_valid);
    builder.ins().brif(
        prior_exists,
        inner_body,
        &[
            inner_index,
            after_inner_valid,
            current_key,
            current_outer_index,
        ],
        outer_block,
        &[next_outer_index, after_inner_valid],
    );

    builder.switch_to_block(inner_body);
    let prior_index = builder.block_params(inner_body)[0];
    let prior_valid = builder.block_params(inner_body)[1];
    let current_key = builder.block_params(inner_body)[2];
    let current_outer_index = builder.block_params(inner_body)[3];
    let prior_occupied_value = emit_direct_array_load(
        builder,
        occupied_ref.slot,
        prior_index,
        TYPE_ID_U8,
        type_table,
        occupied_ref.storage_bytes,
        occupied_ref.static_len,
        true,
    )?;
    let prior_key = emit_direct_array_load(
        builder,
        keys_ref.slot,
        prior_index,
        TYPE_ID_I32,
        type_table,
        keys_ref.storage_bytes,
        keys_ref.static_len,
        true,
    )?;
    let prior_occupied = builder
        .ins()
        .icmp_imm(IntCC::Equal, prior_occupied_value, 1);
    let same_key = builder.ins().icmp(IntCC::Equal, prior_key, current_key);
    let duplicate = builder.ins().band(prior_occupied, same_key);
    let not_duplicate = builder.ins().icmp_imm(IntCC::Equal, duplicate, 0);
    let next_valid = builder.ins().band(prior_valid, not_duplicate);
    let next_index = builder.ins().iadd_imm(prior_index, 1);
    builder.ins().jump(
        inner_block,
        &[next_index, next_valid, current_key, current_outer_index],
    );

    builder.seal_block(outer_block);
    builder.seal_block(outer_body);
    builder.seal_block(inner_block);
    builder.seal_block(inner_body);
    builder.seal_block(result_block);
    builder.switch_to_block(result_block);
    Ok(builder.block_params(result_block)[0])
}

fn emit_typed_keyed_state(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    occupied_ref: DirectArrayStorageRef,
    keys_ref: DirectArrayStorageRef,
    capacity: usize,
    target_key: Value,
    type_table: &TypeTable,
) -> Result<(Value, Value, Value, Value), String> {
    let (count, existing, first_free, metadata_valid) = emit_typed_keyed_scan(
        builder,
        count_ref,
        occupied_ref,
        keys_ref,
        capacity,
        target_key,
        type_table,
    )?;
    let valid_block = builder.create_block();
    let invalid_block = builder.create_block();
    let merge_block = builder.create_block();
    builder.append_block_param(merge_block, types::I32);
    builder.append_block_param(merge_block, types::I32);
    builder.append_block_param(merge_block, types::I32);
    builder.append_block_param(merge_block, types::I8);
    builder
        .ins()
        .brif(metadata_valid, valid_block, &[], invalid_block, &[]);
    builder.seal_block(invalid_block);
    builder.switch_to_block(invalid_block);
    let invalid = builder.ins().iconst(types::I8, 0);
    builder
        .ins()
        .jump(merge_block, &[count, existing, first_free, invalid]);

    builder.switch_to_block(valid_block);
    let unique_valid =
        emit_typed_keyed_unique(builder, occupied_ref, keys_ref, capacity, type_table)?;
    builder
        .ins()
        .jump(merge_block, &[count, existing, first_free, unique_valid]);

    builder.seal_block(valid_block);
    builder.seal_block(merge_block);
    builder.switch_to_block(merge_block);
    let metadata_valid = builder.block_params(merge_block)[3];
    emit_typed_collection_metadata_trap(builder, metadata_valid);
    Ok((
        builder.block_params(merge_block)[0],
        builder.block_params(merge_block)[1],
        builder.block_params(merge_block)[2],
        metadata_valid,
    ))
}

fn emit_typed_map_contains(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    occupied_ref: DirectArrayStorageRef,
    keys_ref: DirectArrayStorageRef,
    capacity: usize,
    key: Value,
    type_table: &TypeTable,
) -> Result<ValueBinding, String> {
    if capacity == 0 {
        emit_typed_zero_capacity_count_trap(builder, count_ref, type_table)?;
        return Ok(ValueBinding {
            value: builder.ins().iconst(types::I32, 0),
            type_id: TYPE_ID_BOOL,
        });
    }
    let (_count, existing, _first_free, metadata_valid) = emit_typed_keyed_state(
        builder,
        count_ref,
        occupied_ref,
        keys_ref,
        capacity,
        key,
        type_table,
    )?;
    let has_existing = builder
        .ins()
        .icmp_imm(IntCC::SignedGreaterThanOrEqual, existing, 0);
    let result_value = builder.ins().band(metadata_valid, has_existing);
    Ok(ValueBinding {
        value: result_value,
        type_id: TYPE_ID_BOOL,
    })
}

fn emit_typed_set_contains(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    occupied_ref: DirectArrayStorageRef,
    keys_ref: DirectArrayStorageRef,
    capacity: usize,
    key: Value,
    type_table: &TypeTable,
) -> Result<ValueBinding, String> {
    if capacity == 0 {
        emit_typed_zero_capacity_count_trap(builder, count_ref, type_table)?;
        return Ok(ValueBinding {
            value: builder.ins().iconst(types::I32, 0),
            type_id: TYPE_ID_BOOL,
        });
    }
    let (_count, existing, _first_free, metadata_valid) = emit_typed_keyed_state(
        builder,
        count_ref,
        occupied_ref,
        keys_ref,
        capacity,
        key,
        type_table,
    )?;
    let has_existing = builder
        .ins()
        .icmp_imm(IntCC::SignedGreaterThanOrEqual, existing, 0);
    let result_value = builder.ins().band(metadata_valid, has_existing);
    Ok(ValueBinding {
        value: result_value,
        type_id: TYPE_ID_BOOL,
    })
}

fn emit_typed_map_put_fast(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    occupied_ref: DirectArrayStorageRef,
    keys_ref: DirectArrayStorageRef,
    values_ref: DirectArrayStorageRef,
    count: Value,
    existing: Value,
    first_free: Value,
    key: Value,
    value: Value,
) -> Result<(), String> {
    let has_existing = builder
        .ins()
        .icmp_imm(IntCC::SignedGreaterThanOrEqual, existing, 0);
    let existing_block = builder.create_block();
    let insert_block = builder.create_block();
    let merge_block = builder.create_block();
    builder
        .ins()
        .brif(has_existing, existing_block, &[], insert_block, &[]);

    builder.seal_block(existing_block);
    builder.switch_to_block(existing_block);
    emit_direct_array_store(
        builder,
        values_ref.slot,
        existing,
        value,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    builder.ins().jump(merge_block, &[]);

    builder.seal_block(insert_block);
    builder.switch_to_block(insert_block);
    let occupied_one = builder.ins().iconst(types::I32, 1);
    emit_direct_array_store(
        builder,
        occupied_ref.slot,
        first_free,
        occupied_one,
        TYPE_ID_U8,
        occupied_ref.storage_bytes,
        occupied_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        keys_ref.slot,
        first_free,
        key,
        TYPE_ID_I32,
        keys_ref.storage_bytes,
        keys_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        values_ref.slot,
        first_free,
        value,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    let next_count = builder.ins().iadd_imm(count, 1);
    emit_direct_i32_store(builder, count_ref, next_count);
    builder.ins().jump(merge_block, &[]);

    builder.seal_block(merge_block);
    builder.switch_to_block(merge_block);
    Ok(())
}

fn emit_typed_map_get_fast(
    builder: &mut FunctionBuilder<'_>,
    values_ref: DirectArrayStorageRef,
    existing: Value,
    type_table: &TypeTable,
) -> Result<ValueBinding, String> {
    Ok(ValueBinding {
        value: emit_direct_array_load(
            builder,
            values_ref.slot,
            existing,
            TYPE_ID_I32,
            type_table,
            values_ref.storage_bytes,
            values_ref.static_len,
            true,
        )?,
        type_id: TYPE_ID_I32,
    })
}

fn emit_typed_keyed_remove_fast(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    occupied_ref: DirectArrayStorageRef,
    keys_ref: DirectArrayStorageRef,
    values_ref: Option<DirectArrayStorageRef>,
    count: Value,
    existing: Value,
) -> Result<(), String> {
    let zero = builder.ins().iconst(types::I32, 0);
    emit_direct_array_store(
        builder,
        occupied_ref.slot,
        existing,
        zero,
        TYPE_ID_U8,
        occupied_ref.storage_bytes,
        occupied_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        keys_ref.slot,
        existing,
        zero,
        TYPE_ID_I32,
        keys_ref.storage_bytes,
        keys_ref.static_len,
        true,
    )?;
    if let Some(values_ref) = values_ref {
        emit_direct_array_store(
            builder,
            values_ref.slot,
            existing,
            zero,
            TYPE_ID_I32,
            values_ref.storage_bytes,
            values_ref.static_len,
            true,
        )?;
    }
    let next_count = builder.ins().iadd_imm(count, -1);
    emit_direct_i32_store(builder, count_ref, next_count);
    Ok(())
}

fn emit_typed_set_add_fast(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    occupied_ref: DirectArrayStorageRef,
    keys_ref: DirectArrayStorageRef,
    count: Value,
    existing: Value,
    first_free: Value,
    key: Value,
) -> Result<(), String> {
    let has_existing = builder
        .ins()
        .icmp_imm(IntCC::SignedGreaterThanOrEqual, existing, 0);
    let existing_block = builder.create_block();
    let insert_block = builder.create_block();
    let merge_block = builder.create_block();
    builder
        .ins()
        .brif(has_existing, existing_block, &[], insert_block, &[]);
    builder.seal_block(existing_block);
    builder.switch_to_block(existing_block);
    builder.ins().jump(merge_block, &[]);
    builder.seal_block(insert_block);
    builder.switch_to_block(insert_block);
    let occupied_one = builder.ins().iconst(types::I32, 1);
    emit_direct_array_store(
        builder,
        occupied_ref.slot,
        first_free,
        occupied_one,
        TYPE_ID_U8,
        occupied_ref.storage_bytes,
        occupied_ref.static_len,
        true,
    )?;
    emit_direct_array_store(
        builder,
        keys_ref.slot,
        first_free,
        key,
        TYPE_ID_I32,
        keys_ref.storage_bytes,
        keys_ref.static_len,
        true,
    )?;
    let next_count = builder.ins().iadd_imm(count, 1);
    emit_direct_i32_store(builder, count_ref, next_count);
    builder.ins().jump(merge_block, &[]);
    builder.seal_block(merge_block);
    builder.switch_to_block(merge_block);
    Ok(())
}

fn try_emit_typed_map_call(
    builder: &mut FunctionBuilder<'_>,
    target: &str,
    args: &[SimpleExpr],
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<Option<TypedKeyedCallResult>, String> {
    let Some(kind) = TypedMapCallKind::from_target(target) else {
        return Ok(None);
    };
    if !is_typed_collection_receiver(
        args,
        values_by_name,
        global_path_types,
        type_table,
        TypedCollectionKind::Map,
    )? {
        return Ok(None);
    }
    let expected_arity = kind.expected_arity();
    if args.len() != expected_arity {
        return Err(format!(
            "{target} expects {expected_arity} argument(s), found {}",
            args.len()
        ));
    }
    let (path, capacity, count_ref, occupied_ref, keys_ref, values_ref) =
        typed_keyed_storage_bindings(
            target,
            args,
            TypedCollectionKind::Map,
            values_by_name,
            runtime_call_refs,
            global_path_types,
            type_table,
        )?;
    let values_ref = values_ref.ok_or_else(|| {
        format!(
            "{target} map path '{}' has no compiler-owned values lane",
            path
        )
    })?;
    let key = emit_simple_expression(
        builder,
        &args[1],
        Some(TYPE_ID_I32),
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    if key.type_id != TYPE_ID_I32 {
        return Err(format!(
            "{target} key argument must have exact i32 type, found {}",
            key.type_id
        ));
    }
    match kind {
        TypedMapCallKind::Put => {
            let value = emit_simple_expression(
                builder,
                &args[2],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if value.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} value argument must have exact i32 type, found {}",
                    value.type_id
                ));
            }
            match internal_calls
                .take_typed_collection_guard_state(TypedCollectionGuardAction::MapPut, args)
            {
                Some(TypedCollectionGuardState::Keyed {
                    count,
                    existing,
                    first_free,
                }) => emit_typed_map_put_fast(
                    builder,
                    count_ref,
                    occupied_ref,
                    keys_ref,
                    values_ref,
                    count,
                    existing,
                    first_free,
                    key.value,
                    value.value,
                )?,
                Some(_) => {
                    return Err(format!(
                        "{target} for map path '{path}' received an invalid can_put proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for map path '{path}' requires its exact direct can_put guard"
                    ));
                }
            }
            Ok(Some(TypedKeyedCallResult::Void))
        }
        TypedMapCallKind::Get => {
            let result = match internal_calls
                .take_typed_collection_guard_state(TypedCollectionGuardAction::MapGet, args)
            {
                Some(TypedCollectionGuardState::Keyed { existing, .. }) => {
                    emit_typed_map_get_fast(builder, values_ref, existing, type_table)?
                }
                Some(_) => {
                    return Err(format!(
                        "{target} for map path '{path}' received an invalid can_get proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for map path '{path}' requires its exact direct can_get guard"
                    ));
                }
            };
            Ok(Some(TypedKeyedCallResult::Value(result)))
        }
        TypedMapCallKind::Contains => {
            Ok(Some(TypedKeyedCallResult::Value(emit_typed_map_contains(
                builder,
                count_ref,
                occupied_ref,
                keys_ref,
                capacity,
                key.value,
                type_table,
            )?)))
        }
        TypedMapCallKind::Remove => {
            match internal_calls
                .take_typed_collection_guard_state(TypedCollectionGuardAction::MapRemove, args)
            {
                Some(TypedCollectionGuardState::Keyed {
                    count, existing, ..
                }) => emit_typed_keyed_remove_fast(
                    builder,
                    count_ref,
                    occupied_ref,
                    keys_ref,
                    Some(values_ref),
                    count,
                    existing,
                )?,
                Some(_) => {
                    return Err(format!(
                        "{target} for map path '{path}' received an invalid can_remove proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for map path '{path}' requires its exact direct can_remove guard"
                    ));
                }
            }
            Ok(Some(TypedKeyedCallResult::Void))
        }
        TypedMapCallKind::CanPut => {
            let (valid, state) = if capacity == 0 {
                emit_typed_zero_capacity_count_trap(builder, count_ref, type_table)?;
                let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
                let missing = builder.ins().iconst(types::I32, -1);
                (
                    builder.ins().iconst(types::I32, 0),
                    Some(TypedCollectionGuardState::Keyed {
                        count,
                        existing: missing,
                        first_free: missing,
                    }),
                )
            } else {
                let (count, existing, first_free, metadata_valid) = emit_typed_keyed_state(
                    builder,
                    count_ref,
                    occupied_ref,
                    keys_ref,
                    capacity,
                    key.value,
                    type_table,
                )?;
                let has_existing =
                    builder
                        .ins()
                        .icmp_imm(IntCC::SignedGreaterThanOrEqual, existing, 0);
                let has_free =
                    builder
                        .ins()
                        .icmp_imm(IntCC::SignedGreaterThanOrEqual, first_free, 0);
                let has_capacity = builder.ins().icmp_imm(
                    IntCC::SignedLessThan,
                    count,
                    i64::try_from(capacity).unwrap_or(i64::MAX),
                );
                let can_insert = builder.ins().band(has_free, has_capacity);
                let can_put = builder.ins().bor(has_existing, can_insert);
                (
                    builder.ins().band(metadata_valid, can_put),
                    Some(TypedCollectionGuardState::Keyed {
                        count,
                        existing,
                        first_free,
                    }),
                )
            };
            if let Some(state) = state {
                internal_calls.capture_typed_collection_guard_proof(
                    target,
                    TypedCollectionGuardAction::MapPut,
                    args,
                    state,
                );
            }
            Ok(Some(TypedKeyedCallResult::Value(ValueBinding {
                value: valid,
                type_id: TYPE_ID_BOOL,
            })))
        }
        TypedMapCallKind::CanGet => {
            let (valid, state) = if capacity == 0 {
                emit_typed_zero_capacity_count_trap(builder, count_ref, type_table)?;
                let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
                let missing = builder.ins().iconst(types::I32, -1);
                (
                    builder.ins().iconst(types::I32, 0),
                    Some(TypedCollectionGuardState::Keyed {
                        count,
                        existing: missing,
                        first_free: missing,
                    }),
                )
            } else {
                let (count, existing, first_free, metadata_valid) = emit_typed_keyed_state(
                    builder,
                    count_ref,
                    occupied_ref,
                    keys_ref,
                    capacity,
                    key.value,
                    type_table,
                )?;
                let has_existing =
                    builder
                        .ins()
                        .icmp_imm(IntCC::SignedGreaterThanOrEqual, existing, 0);
                (
                    builder.ins().band(metadata_valid, has_existing),
                    Some(TypedCollectionGuardState::Keyed {
                        count,
                        existing,
                        first_free,
                    }),
                )
            };
            if let Some(state) = state {
                internal_calls.capture_typed_collection_guard_proof(
                    target,
                    TypedCollectionGuardAction::MapGet,
                    args,
                    state,
                );
            }
            Ok(Some(TypedKeyedCallResult::Value(ValueBinding {
                value: valid,
                type_id: TYPE_ID_BOOL,
            })))
        }
        TypedMapCallKind::CanRemove => {
            let (valid, state) = if capacity == 0 {
                emit_typed_zero_capacity_count_trap(builder, count_ref, type_table)?;
                let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
                let missing = builder.ins().iconst(types::I32, -1);
                (
                    builder.ins().iconst(types::I32, 0),
                    Some(TypedCollectionGuardState::Keyed {
                        count,
                        existing: missing,
                        first_free: missing,
                    }),
                )
            } else {
                let (count, existing, first_free, metadata_valid) = emit_typed_keyed_state(
                    builder,
                    count_ref,
                    occupied_ref,
                    keys_ref,
                    capacity,
                    key.value,
                    type_table,
                )?;
                let has_existing =
                    builder
                        .ins()
                        .icmp_imm(IntCC::SignedGreaterThanOrEqual, existing, 0);
                (
                    builder.ins().band(metadata_valid, has_existing),
                    Some(TypedCollectionGuardState::Keyed {
                        count,
                        existing,
                        first_free,
                    }),
                )
            };
            if let Some(state) = state {
                internal_calls.capture_typed_collection_guard_proof(
                    target,
                    TypedCollectionGuardAction::MapRemove,
                    args,
                    state,
                );
            }
            Ok(Some(TypedKeyedCallResult::Value(ValueBinding {
                value: valid,
                type_id: TYPE_ID_BOOL,
            })))
        }
    }
}

fn try_emit_typed_set_call(
    builder: &mut FunctionBuilder<'_>,
    target: &str,
    args: &[SimpleExpr],
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<Option<TypedKeyedCallResult>, String> {
    let Some(kind) = TypedSetCallKind::from_target(target) else {
        return Ok(None);
    };
    if !is_typed_collection_receiver(
        args,
        values_by_name,
        global_path_types,
        type_table,
        TypedCollectionKind::Set,
    )? {
        return Ok(None);
    }
    if args.len() != 2 {
        return Err(format!(
            "{target} expects 2 argument(s), found {}",
            args.len()
        ));
    }
    let (path, capacity, count_ref, occupied_ref, keys_ref, _values_ref) =
        typed_keyed_storage_bindings(
            target,
            args,
            TypedCollectionKind::Set,
            values_by_name,
            runtime_call_refs,
            global_path_types,
            type_table,
        )?;
    let key = emit_simple_expression(
        builder,
        &args[1],
        Some(TYPE_ID_I32),
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    if key.type_id != TYPE_ID_I32 {
        return Err(format!(
            "{target} key argument must have exact i32 type, found {}",
            key.type_id
        ));
    }
    match kind {
        TypedSetCallKind::Add => {
            match internal_calls
                .take_typed_collection_guard_state(TypedCollectionGuardAction::SetAdd, args)
            {
                Some(TypedCollectionGuardState::Keyed {
                    count,
                    existing,
                    first_free,
                }) => emit_typed_set_add_fast(
                    builder,
                    count_ref,
                    occupied_ref,
                    keys_ref,
                    count,
                    existing,
                    first_free,
                    key.value,
                )?,
                Some(_) => {
                    return Err(format!(
                        "{target} for set path '{path}' received an invalid can_add proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for set path '{path}' requires its exact direct can_add guard"
                    ));
                }
            }
            Ok(Some(TypedKeyedCallResult::Void))
        }
        TypedSetCallKind::Contains => {
            Ok(Some(TypedKeyedCallResult::Value(emit_typed_set_contains(
                builder,
                count_ref,
                occupied_ref,
                keys_ref,
                capacity,
                key.value,
                type_table,
            )?)))
        }
        TypedSetCallKind::Remove => {
            match internal_calls
                .take_typed_collection_guard_state(TypedCollectionGuardAction::SetRemove, args)
            {
                Some(TypedCollectionGuardState::Keyed {
                    count, existing, ..
                }) => emit_typed_keyed_remove_fast(
                    builder,
                    count_ref,
                    occupied_ref,
                    keys_ref,
                    None,
                    count,
                    existing,
                )?,
                Some(_) => {
                    return Err(format!(
                        "{target} for set path '{path}' received an invalid can_remove proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for set path '{path}' requires its exact direct can_remove guard"
                    ));
                }
            }
            Ok(Some(TypedKeyedCallResult::Void))
        }
        TypedSetCallKind::CanAdd => {
            let (valid, state) = if capacity == 0 {
                emit_typed_zero_capacity_count_trap(builder, count_ref, type_table)?;
                let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
                let missing = builder.ins().iconst(types::I32, -1);
                (
                    builder.ins().iconst(types::I32, 0),
                    Some(TypedCollectionGuardState::Keyed {
                        count,
                        existing: missing,
                        first_free: missing,
                    }),
                )
            } else {
                let (count, existing, first_free, metadata_valid) = emit_typed_keyed_state(
                    builder,
                    count_ref,
                    occupied_ref,
                    keys_ref,
                    capacity,
                    key.value,
                    type_table,
                )?;
                let has_existing =
                    builder
                        .ins()
                        .icmp_imm(IntCC::SignedGreaterThanOrEqual, existing, 0);
                let has_free =
                    builder
                        .ins()
                        .icmp_imm(IntCC::SignedGreaterThanOrEqual, first_free, 0);
                let has_capacity = builder.ins().icmp_imm(
                    IntCC::SignedLessThan,
                    count,
                    i64::try_from(capacity).unwrap_or(i64::MAX),
                );
                let can_insert = builder.ins().band(has_free, has_capacity);
                let can_add = builder.ins().bor(has_existing, can_insert);
                (
                    builder.ins().band(metadata_valid, can_add),
                    Some(TypedCollectionGuardState::Keyed {
                        count,
                        existing,
                        first_free,
                    }),
                )
            };
            if let Some(state) = state {
                internal_calls.capture_typed_collection_guard_proof(
                    target,
                    TypedCollectionGuardAction::SetAdd,
                    args,
                    state,
                );
            }
            Ok(Some(TypedKeyedCallResult::Value(ValueBinding {
                value: valid,
                type_id: TYPE_ID_BOOL,
            })))
        }
        TypedSetCallKind::CanRemove => {
            let (valid, state) = if capacity == 0 {
                emit_typed_zero_capacity_count_trap(builder, count_ref, type_table)?;
                let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
                let missing = builder.ins().iconst(types::I32, -1);
                (
                    builder.ins().iconst(types::I32, 0),
                    Some(TypedCollectionGuardState::Keyed {
                        count,
                        existing: missing,
                        first_free: missing,
                    }),
                )
            } else {
                let (count, existing, first_free, metadata_valid) = emit_typed_keyed_state(
                    builder,
                    count_ref,
                    occupied_ref,
                    keys_ref,
                    capacity,
                    key.value,
                    type_table,
                )?;
                let has_existing =
                    builder
                        .ins()
                        .icmp_imm(IntCC::SignedGreaterThanOrEqual, existing, 0);
                (
                    builder.ins().band(metadata_valid, has_existing),
                    Some(TypedCollectionGuardState::Keyed {
                        count,
                        existing,
                        first_free,
                    }),
                )
            };
            if let Some(state) = state {
                internal_calls.capture_typed_collection_guard_proof(
                    target,
                    TypedCollectionGuardAction::SetRemove,
                    args,
                    state,
                );
            }
            Ok(Some(TypedKeyedCallResult::Value(ValueBinding {
                value: valid,
                type_id: TYPE_ID_BOOL,
            })))
        }
    }
}

#[derive(Clone, Copy)]
enum TypedLinearCallResult {
    Value(ValueBinding),
    Void,
}

fn typed_linear_storage_binding(
    target: &str,
    args: &[SimpleExpr],
    expected_kind: TypedCollectionKind,
    expected_lane: &str,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    global_path_types: &GlobalPathTypeMap,
    type_table: &TypeTable,
) -> Result<
    (
        String,
        usize,
        TypedCollectionDescriptor,
        DirectArrayStorageRef,
    ),
    String,
> {
    let Some(SimpleExpr::Identifier(path)) = args.first() else {
        return Err(format!(
            "{target} first argument must be an exact persistent typed collection path"
        ));
    };
    let root = path.split('.').next().unwrap_or(path);
    if values_by_name.contains_key(root) {
        return Err(format!(
            "{target} first argument must be an exact persistent typed collection path"
        ));
    }
    let type_id = global_path_types.get(path).copied().ok_or_else(|| {
        format!(
            "{target} first argument '{}' is not a persistent typed collection path",
            path
        )
    })?;
    let type_name = type_table
        .type_info(type_id)
        .map(|info| info.name.as_str())
        .ok_or_else(|| format!("{target} path '{}' has unknown type {}", path, type_id))?;
    let descriptor = type_table
        .parse_typed_collection_descriptor(type_name)?
        .ok_or_else(|| {
            format!(
                "{target} path '{}' has no compiler-owned typed collection descriptor",
                path
            )
        })?;
    if descriptor.kind != expected_kind {
        return Err(format!(
            "{target} requires persistent {} path '{}', found {}",
            expected_kind.as_str(),
            path,
            descriptor.kind_name()
        ));
    }
    let capacity = usize::try_from(descriptor.capacity).map_err(|_| {
        format!(
            "{target} {} path '{}' capacity {} does not fit the target index type",
            expected_kind.as_str(),
            path,
            descriptor.capacity
        )
    })?;
    let direct_storage = runtime_call_refs.direct_storage.as_ref().ok_or_else(|| {
        format!(
            "{target} for typed {} '{}' requires direct storage bindings",
            expected_kind.as_str(),
            path
        )
    })?;
    let lane = descriptor
        .lanes
        .iter()
        .find(|lane| lane.name == expected_lane)
        .ok_or_else(|| {
            format!(
                "{target} for typed {} '{}' is missing descriptor lane '{}'",
                expected_kind.as_str(),
                path,
                expected_lane
            )
        })?;
    let expected_len = usize::try_from(lane.element_count).map_err(|_| {
        format!(
            "{target} for typed {} '{}' lane '{}' length does not fit the target index type",
            expected_kind.as_str(),
            path,
            expected_lane
        )
    })?;
    let storage = direct_storage
        .arrays
        .get(&(path.to_string(), expected_lane.to_string()))
        .copied()
        .ok_or_else(|| {
            format!(
                "{target} for typed {} '{}' is missing direct array binding '{}.{}'",
                expected_kind.as_str(),
                path,
                path,
                expected_lane
            )
        })?;
    if storage.static_len != Some(expected_len) {
        return Err(format!(
            "{target} for typed {} '{}' lane '{}' requires static length {}, found {:?}",
            expected_kind.as_str(),
            path,
            expected_lane,
            expected_len,
            storage.static_len
        ));
    }
    Ok((path.clone(), capacity, descriptor, storage))
}

#[allow(clippy::too_many_arguments)]
fn emit_typed_i32_argument(
    builder: &mut FunctionBuilder<'_>,
    target: &str,
    role: &str,
    expression: &SimpleExpr,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<ValueBinding, String> {
    let value = emit_simple_expression(
        builder,
        expression,
        Some(TYPE_ID_I32),
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    if value.type_id != TYPE_ID_I32 {
        return Err(format!(
            "{target} {role} argument must have exact i32 type, found {}",
            value.type_id
        ));
    }
    Ok(value)
}

fn emit_typed_linear_clear(
    builder: &mut FunctionBuilder<'_>,
    storage: DirectArrayStorageRef,
    len: usize,
    type_id: TypeId,
) -> Result<(), String> {
    if len == 0 {
        return Ok(());
    }
    let len_i32 = i32::try_from(len)
        .map_err(|_| format!("typed collection lane length {len} exceeds i32 range"))?;
    let zero = builder.ins().iconst(types::I32, 0);
    let condition_block = builder.create_block();
    let body_block = builder.create_block();
    let exit_block = builder.create_block();
    builder.append_block_param(condition_block, types::I32);
    builder.ins().jump(condition_block, &[zero]);
    builder.switch_to_block(condition_block);
    let index = builder.block_params(condition_block)[0];
    let more = builder
        .ins()
        .icmp_imm(IntCC::SignedLessThan, index, i64::from(len_i32));
    builder.ins().brif(more, body_block, &[], exit_block, &[]);
    builder.seal_block(body_block);
    builder.switch_to_block(body_block);
    emit_direct_array_store(
        builder,
        storage.slot,
        index,
        zero,
        type_id,
        storage.storage_bytes,
        storage.static_len,
        true,
    )?;
    let next = builder.ins().iadd_imm(index, 1);
    builder.ins().jump(condition_block, &[next]);
    builder.seal_block(condition_block);
    builder.seal_block(exit_block);
    builder.switch_to_block(exit_block);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn try_emit_typed_grid_call(
    builder: &mut FunctionBuilder<'_>,
    target: &str,
    args: &[SimpleExpr],
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<Option<TypedLinearCallResult>, String> {
    let expected_arity = match target {
        "can_access" | "get" => 3,
        "set" => 4,
        "capacity" | "clear" => 1,
        _ => return Ok(None),
    };
    if !is_typed_collection_receiver(
        args,
        values_by_name,
        global_path_types,
        type_table,
        TypedCollectionKind::Grid,
    )? {
        return Ok(None);
    }
    if args.len() != expected_arity {
        return Err(format!(
            "{target} expects {expected_arity} argument(s), found {}",
            args.len()
        ));
    }
    let (path, capacity, descriptor, values_ref) = typed_linear_storage_binding(
        target,
        args,
        TypedCollectionKind::Grid,
        "values",
        values_by_name,
        runtime_call_refs,
        global_path_types,
        type_table,
    )?;
    if descriptor.element_type != Some(TYPE_ID_I32) || values_ref.storage_bytes != 4 {
        return Err(format!(
            "{target} requires grid path '{}' with i32 values",
            path
        ));
    }
    if target == "capacity" {
        let capacity = i32::try_from(capacity)
            .map_err(|_| format!("{target} grid path '{path}' capacity exceeds i32 range"))?;
        return Ok(Some(TypedLinearCallResult::Value(ValueBinding {
            value: builder.ins().iconst(types::I32, i64::from(capacity)),
            type_id: TYPE_ID_I32,
        })));
    }
    if target == "clear" {
        emit_typed_linear_clear(builder, values_ref, capacity, TYPE_ID_I32)?;
        return Ok(Some(TypedLinearCallResult::Void));
    }
    let x = emit_typed_i32_argument(
        builder,
        target,
        "x",
        &args[1],
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    let y = emit_typed_i32_argument(
        builder,
        target,
        "y",
        &args[2],
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    let width = descriptor.width.unwrap_or_default();
    let height = descriptor.height.unwrap_or_default();
    if target == "can_access" {
        let x_non_negative = builder
            .ins()
            .icmp_imm(IntCC::SignedGreaterThanOrEqual, x.value, 0);
        let x_below = builder
            .ins()
            .icmp_imm(IntCC::SignedLessThan, x.value, i64::from(width));
        let y_non_negative = builder
            .ins()
            .icmp_imm(IntCC::SignedGreaterThanOrEqual, y.value, 0);
        let y_below = builder
            .ins()
            .icmp_imm(IntCC::SignedLessThan, y.value, i64::from(height));
        let valid_x = builder.ins().band(x_non_negative, x_below);
        let valid_y = builder.ins().band(y_non_negative, y_below);
        let valid = builder.ins().band(valid_x, valid_y);
        let row = builder.ins().imul_imm(y.value, i64::from(width));
        let index = builder.ins().iadd(row, x.value);
        internal_calls.capture_typed_collection_guard_proof(
            target,
            TypedCollectionGuardAction::GridAccess,
            args,
            TypedCollectionGuardState::Indexed { index },
        );
        return Ok(Some(TypedLinearCallResult::Value(ValueBinding {
            value: valid,
            type_id: TYPE_ID_BOOL,
        })));
    }
    let Some(TypedCollectionGuardState::Indexed { index }) = internal_calls
        .take_typed_collection_guard_state(TypedCollectionGuardAction::GridAccess, args)
    else {
        return Err(format!(
            "{target} for grid path '{path}' requires its exact direct can_access guard"
        ));
    };
    if target == "get" {
        let value = emit_direct_array_load(
            builder,
            values_ref.slot,
            index,
            TYPE_ID_I32,
            type_table,
            values_ref.storage_bytes,
            values_ref.static_len,
            true,
        )?;
        return Ok(Some(TypedLinearCallResult::Value(ValueBinding {
            value,
            type_id: TYPE_ID_I32,
        })));
    }
    let value = emit_simple_expression(
        builder,
        &args[3],
        Some(TYPE_ID_I32),
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    if value.type_id != TYPE_ID_I32 {
        return Err(format!(
            "{target} value argument must have exact i32 type, found {}",
            value.type_id
        ));
    }
    emit_direct_array_store(
        builder,
        values_ref.slot,
        index,
        value.value,
        TYPE_ID_I32,
        values_ref.storage_bytes,
        values_ref.static_len,
        true,
    )?;
    Ok(Some(TypedLinearCallResult::Void))
}

#[allow(clippy::too_many_arguments)]
fn try_emit_typed_bitset_call(
    builder: &mut FunctionBuilder<'_>,
    target: &str,
    args: &[SimpleExpr],
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<Option<TypedLinearCallResult>, String> {
    let expected_arity = match target {
        "can_access" | "test" => 2,
        "set" => 3,
        "capacity" | "clear" => 1,
        _ => return Ok(None),
    };
    if !is_typed_collection_receiver(
        args,
        values_by_name,
        global_path_types,
        type_table,
        TypedCollectionKind::Bitset,
    )? {
        return Ok(None);
    }
    if args.len() != expected_arity {
        return Err(format!(
            "{target} expects {expected_arity} argument(s), found {}",
            args.len()
        ));
    }
    let (path, capacity, descriptor, words_ref) = typed_linear_storage_binding(
        target,
        args,
        TypedCollectionKind::Bitset,
        "words",
        values_by_name,
        runtime_call_refs,
        global_path_types,
        type_table,
    )?;
    if words_ref.storage_bytes != 4 {
        return Err(format!(
            "{target} for bitset path '{path}' requires u32 word storage"
        ));
    }
    if target == "capacity" {
        let capacity = i32::try_from(capacity)
            .map_err(|_| format!("{target} bitset path '{path}' capacity exceeds i32 range"))?;
        return Ok(Some(TypedLinearCallResult::Value(ValueBinding {
            value: builder.ins().iconst(types::I32, i64::from(capacity)),
            type_id: TYPE_ID_I32,
        })));
    }
    if target == "clear" {
        let word_count = descriptor
            .lanes
            .iter()
            .find(|lane| lane.name == "words")
            .and_then(|lane| usize::try_from(lane.element_count).ok())
            .ok_or_else(|| format!("{target} bitset path '{path}' has invalid word count"))?;
        emit_typed_linear_clear(builder, words_ref, word_count, TYPE_ID_U32)?;
        return Ok(Some(TypedLinearCallResult::Void));
    }
    let index = emit_typed_i32_argument(
        builder,
        target,
        "index",
        &args[1],
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    if target == "can_access" {
        let non_negative = builder
            .ins()
            .icmp_imm(IntCC::SignedGreaterThanOrEqual, index.value, 0);
        let below = builder
            .ins()
            .icmp_imm(IntCC::SignedLessThan, index.value, capacity as i64);
        let valid = builder.ins().band(non_negative, below);
        internal_calls.capture_typed_collection_guard_proof(
            target,
            TypedCollectionGuardAction::BitsetAccess,
            args,
            TypedCollectionGuardState::Indexed { index: index.value },
        );
        return Ok(Some(TypedLinearCallResult::Value(ValueBinding {
            value: valid,
            type_id: TYPE_ID_BOOL,
        })));
    }
    let Some(TypedCollectionGuardState::Indexed { index }) = internal_calls
        .take_typed_collection_guard_state(TypedCollectionGuardAction::BitsetAccess, args)
    else {
        return Err(format!(
            "{target} for bitset path '{path}' requires its exact direct can_access guard"
        ));
    };
    let word_index = builder.ins().ushr_imm(index, 5);
    let bit_index = builder.ins().band_imm(index, 31);
    let one = builder.ins().iconst(types::I32, 1);
    let mask = builder.ins().ishl(one, bit_index);
    let word = emit_direct_array_load(
        builder,
        words_ref.slot,
        word_index,
        TYPE_ID_U32,
        type_table,
        words_ref.storage_bytes,
        words_ref.static_len,
        true,
    )?;
    if target == "test" {
        let selected = builder.ins().band(word, mask);
        let value = builder.ins().icmp_imm(IntCC::NotEqual, selected, 0);
        return Ok(Some(TypedLinearCallResult::Value(ValueBinding {
            value,
            type_id: TYPE_ID_BOOL,
        })));
    }
    let value = emit_simple_expression(
        builder,
        &args[2],
        Some(TYPE_ID_BOOL),
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    if value.type_id != TYPE_ID_BOOL {
        return Err(format!(
            "{target} value argument must have exact bool type, found {}",
            value.type_id
        ));
    }
    let value_is_true = builder.ins().icmp_imm(IntCC::NotEqual, value.value, 0);
    let cleared = builder.ins().band_not(word, mask);
    let zero = builder.ins().iconst(types::I32, 0);
    let selected = builder.ins().select(value_is_true, mask, zero);
    let updated = builder.ins().bor(cleared, selected);
    let tail_bits = capacity % 32;
    let updated = if tail_bits == 0 {
        updated
    } else {
        let tail_mask = (1_i64 << tail_bits) - 1;
        let masked = builder.ins().band_imm(updated, tail_mask);
        let last_word = words_ref
            .static_len
            .and_then(|len| len.checked_sub(1))
            .ok_or_else(|| format!("set bitset path '{path}' has no physical word storage"))?;
        let is_last_word = builder
            .ins()
            .icmp_imm(IntCC::Equal, word_index, last_word as i64);
        builder.ins().select(is_last_word, masked, updated)
    };
    emit_direct_array_store(
        builder,
        words_ref.slot,
        word_index,
        updated,
        TYPE_ID_U32,
        words_ref.storage_bytes,
        words_ref.static_len,
        true,
    )?;
    Ok(Some(TypedLinearCallResult::Void))
}

fn try_emit_typed_pool_call(
    builder: &mut FunctionBuilder<'_>,
    target: &str,
    args: &[SimpleExpr],
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<Option<TypedPoolCallResult>, String> {
    let Some(kind) = TypedPoolCallKind::from_target(target) else {
        return Ok(None);
    };
    if !is_typed_collection_receiver(
        args,
        values_by_name,
        global_path_types,
        type_table,
        TypedCollectionKind::Pool,
    )? {
        return Ok(None);
    }
    let expected_arity = kind.expected_arity();
    if args.len() != expected_arity {
        return Err(format!(
            "{target} expects {expected_arity} argument(s), found {}",
            args.len()
        ));
    }
    let (path, capacity, count_ref, values_ref) = typed_pool_storage_bindings(
        target,
        args,
        values_by_name,
        runtime_call_refs,
        global_path_types,
        type_table,
    )?;
    match kind {
        TypedPoolCallKind::Push => {
            let value = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if value.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} value argument must have exact i32 type, found {}",
                    value.type_id
                ));
            }
            let result = match internal_calls
                .take_typed_collection_guard_state(TypedCollectionGuardAction::PoolPush, args)
            {
                Some(TypedCollectionGuardState::Pool { count, index: None }) => {
                    emit_typed_pool_push_fast(builder, count_ref, values_ref, count, value.value)?
                }
                Some(_) => {
                    return Err(format!(
                        "{target} for pool path '{path}' received an invalid can_push proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for pool path '{path}' requires its exact direct can_push guard"
                    ));
                }
            };
            Ok(Some(TypedPoolCallResult::Value(result)))
        }
        TypedPoolCallKind::Remove => {
            let index = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if index.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} index argument must have exact i32 type, found {}",
                    index.type_id
                ));
            }
            match internal_calls
                .take_typed_collection_guard_state(TypedCollectionGuardAction::PoolRemove, args)
            {
                Some(TypedCollectionGuardState::Pool {
                    count,
                    index: Some(proven_index),
                }) => emit_typed_pool_remove_fast(
                    builder,
                    count_ref,
                    values_ref,
                    count,
                    proven_index,
                    type_table,
                )?,
                Some(_) => {
                    return Err(format!(
                        "{target} for pool path '{path}' received an invalid can_remove proof"
                    ));
                }
                None => {
                    return Err(format!(
                        "{target} for pool path '{path}' requires its exact direct can_remove guard"
                    ));
                }
            }
            Ok(Some(TypedPoolCallResult::Void))
        }
        TypedPoolCallKind::Count => {
            let value = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
            let capacity_i32 = i32::try_from(capacity).map_err(|_| {
                format!("{target} pool path '{path}' capacity exceeds i32 operation range")
            })?;
            let non_negative = builder
                .ins()
                .icmp_imm(IntCC::SignedGreaterThanOrEqual, value, 0);
            let within_capacity = builder.ins().icmp_imm(
                IntCC::SignedLessThanOrEqual,
                value,
                i64::from(capacity_i32),
            );
            let metadata_valid = builder.ins().band(non_negative, within_capacity);
            emit_typed_collection_metadata_trap(builder, metadata_valid);
            Ok(Some(TypedPoolCallResult::Value(ValueBinding {
                value,
                type_id: TYPE_ID_I32,
            })))
        }
        TypedPoolCallKind::Capacity => {
            let capacity = i32::try_from(capacity).map_err(|_| {
                format!("{target} pool path '{path}' capacity exceeds i32 operation range")
            })?;
            Ok(Some(TypedPoolCallResult::Value(ValueBinding {
                value: builder.ins().iconst(types::I32, i64::from(capacity)),
                type_id: TYPE_ID_I32,
            })))
        }
        TypedPoolCallKind::Clear => {
            emit_typed_pool_clear(builder, count_ref, values_ref, capacity)?;
            Ok(Some(TypedPoolCallResult::Void))
        }
        TypedPoolCallKind::CanPush => {
            let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
            let capacity_i32 = i32::try_from(capacity).map_err(|_| {
                format!("{target} pool path '{path}' capacity exceeds i32 operation range")
            })?;
            let non_negative = builder
                .ins()
                .icmp_imm(IntCC::SignedGreaterThanOrEqual, count, 0);
            let within_capacity = builder.ins().icmp_imm(
                IntCC::SignedLessThanOrEqual,
                count,
                i64::from(capacity_i32),
            );
            let metadata_valid = builder.ins().band(non_negative, within_capacity);
            emit_typed_collection_metadata_trap(builder, metadata_valid);
            let valid =
                builder
                    .ins()
                    .icmp_imm(IntCC::SignedLessThan, count, i64::from(capacity_i32));
            internal_calls.capture_typed_collection_guard_proof(
                target,
                TypedCollectionGuardAction::PoolPush,
                args,
                TypedCollectionGuardState::Pool { count, index: None },
            );
            Ok(Some(TypedPoolCallResult::Value(ValueBinding {
                value: valid,
                type_id: TYPE_ID_BOOL,
            })))
        }
        TypedPoolCallKind::CanRemove => {
            let index = emit_simple_expression(
                builder,
                &args[1],
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if index.type_id != TYPE_ID_I32 {
                return Err(format!(
                    "{target} index argument must have exact i32 type, found {}",
                    index.type_id
                ));
            }
            let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
            let capacity_i32 = i32::try_from(capacity).map_err(|_| {
                format!("{target} pool path '{path}' capacity exceeds i32 operation range")
            })?;
            let count_non_negative =
                builder
                    .ins()
                    .icmp_imm(IntCC::SignedGreaterThanOrEqual, count, 0);
            let count_within_capacity = builder.ins().icmp_imm(
                IntCC::SignedLessThanOrEqual,
                count,
                i64::from(capacity_i32),
            );
            let count_valid = builder
                .ins()
                .band(count_non_negative, count_within_capacity);
            emit_typed_collection_metadata_trap(builder, count_valid);
            let valid = if capacity_i32 <= 0 {
                builder.ins().iconst(types::I32, 0)
            } else {
                let index_non_negative =
                    builder
                        .ins()
                        .icmp_imm(IntCC::SignedGreaterThanOrEqual, index.value, 0);
                let index_below_count =
                    builder
                        .ins()
                        .icmp(IntCC::SignedLessThan, index.value, count);
                let index_below_capacity = builder.ins().icmp_imm(
                    IntCC::SignedLessThan,
                    index.value,
                    i64::from(capacity_i32),
                );
                let index_valid = builder.ins().band(index_non_negative, index_below_count);
                let index_valid = builder.ins().band(index_valid, index_below_capacity);
                index_valid
            };
            internal_calls.capture_typed_collection_guard_proof(
                target,
                TypedCollectionGuardAction::PoolRemove,
                args,
                TypedCollectionGuardState::Pool {
                    count,
                    index: Some(index.value),
                },
            );
            Ok(Some(TypedPoolCallResult::Value(ValueBinding {
                value: valid,
                type_id: TYPE_ID_BOOL,
            })))
        }
    }
}

fn call_signature_for_resolved_target<'a>(
    target: &str,
    resolved_target: &ResolvedCallTarget,
    call_signatures: &'a CallSignatureMap,
) -> Result<&'a CallSignature, String> {
    let is_exact_target = |signature: &&CallSignature| match resolved_target {
        ResolvedCallTarget::Function(function_id) => signature.function_id == Some(*function_id),
        ResolvedCallTarget::Extern(identity) => {
            signature.function_id.is_none() && signature.extern_identity.as_ref() == Some(identity)
        }
    };

    // The target text is useful as a fast path, but source normalization can
    // leave a resolved call keyed under a qualified spelling. Identity remains
    // authoritative, so search the complete signature set if that fast path
    // misses. Repeated aliases of one exact identity are equivalent here.
    let candidates = call_signatures.get(target).or_else(|| {
        target
            .rsplit_once('.')
            .and_then(|(_, leaf)| call_signatures.get(leaf))
    });
    if let Some(signature) = candidates
        .into_iter()
        .flatten()
        .find(|signature| is_exact_target(signature))
    {
        return Ok(signature);
    }
    if let Some((_, leaf)) = target.rsplit_once('.') {
        if let Some(signature) = call_signatures
            .get(leaf)
            .into_iter()
            .flatten()
            .find(|signature| is_exact_target(signature))
        {
            return Ok(signature);
        }
    }
    call_signatures
        .values()
        .flatten()
        .find(|signature| is_exact_target(signature))
        .ok_or_else(|| {
            format!("resolved call target '{target}' is missing its exact backend signature")
        })
}

fn validate_resolved_call_arguments(
    target: &str,
    signature: &CallSignature,
    arg_types: &[TypeId],
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> Result<(), String> {
    if signature.params.len() != arg_types.len()
        || !arg_types
            .iter()
            .zip(&signature.params)
            .all(|(argument, parameter)| {
                are_call_argument_and_param_compatible(
                    *argument,
                    *parameter,
                    type_table,
                    named_struct_field_types,
                )
            })
    {
        return Err(format!(
            "resolved call target '{target}' with parameter types {:?} does not match emitted argument types {:?}",
            signature.params, arg_types
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_resolved_call(
    builder: &mut FunctionBuilder<'_>,
    target: &str,
    args: &[SimpleExpr],
    resolved_target: &ResolvedCallTarget,
    expected_type: Option<TypeId>,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<Option<ValueBinding>, String> {
    let signature = call_signature_for_resolved_target(target, resolved_target, call_signatures)?;
    if let Some(expected_type) = expected_type {
        if !are_call_argument_and_param_compatible(
            signature.return_type,
            expected_type,
            type_table,
            named_struct_field_types,
        ) {
            return Err(format!(
                "resolved call target '{target}' returns type {}, incompatible with expected type {expected_type}",
                signature.return_type
            ));
        }
    }
    let mut arg_values = Vec::with_capacity(args.len());
    let mut unaddressable_array_argument: Option<String> = None;
    let mut arg_types = Vec::with_capacity(args.len());
    for (arg_index, arg) in args.iter().enumerate() {
        if let Some(struct_view) = try_emit_struct_view_value(
            builder,
            arg,
            values_by_name,
            runtime_call_refs,
            internal_calls,
            call_signatures,
            type_table,
            global_path_types,
            constant_values,
            collection_infos,
            named_struct_field_types,
            foreach_bindings,
        )? {
            arg_values.push(struct_view.base);
            arg_values.push(struct_view.index);
            arg_values.push(struct_view.len);
            arg_types.push(struct_view.type_id);
            continue;
        }
        if let Some((value, type_id)) = try_emit_struct_collection_value(
            builder,
            arg,
            values_by_name,
            runtime_call_refs,
            internal_calls,
            global_path_types,
            type_table,
            named_struct_field_types,
        )? {
            arg_values.push(value);
            arg_types.push(type_id);
            continue;
        }
        let binding = emit_simple_expression(
            builder,
            arg,
            signature.params.get(arg_index).copied(),
            values_by_name,
            runtime_call_refs,
            internal_calls,
            call_signatures,
            type_table,
            global_path_types,
            constant_values,
            collection_infos,
            named_struct_field_types,
            foreach_bindings,
        )?;
        arg_values.push(binding.value);
        if is_address_array_type(binding.type_id, type_table) {
            let words = emit_array_view_words(
                builder,
                arg,
                binding.type_id,
                binding.value,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                constant_values,
                type_table,
            );
            push_array_argument_words(
                builder,
                words,
                &mut arg_values,
                &mut unaddressable_array_argument,
            );
        }
        arg_types.push(binding.type_id);
    }
    validate_resolved_call_arguments(
        target,
        signature,
        &arg_types,
        type_table,
        named_struct_field_types,
    )?;

    if signature.extern_symbol.is_none() {
        if let Some(error) = unaddressable_array_argument {
            return Err(error);
        }
    }
    let result = if signature.extern_symbol.is_some() {
        emit_extern_call_for_signature(
            builder,
            runtime_call_refs,
            signature,
            &arg_values,
            type_table,
            named_struct_field_types,
        )?
    } else if let Some(inlined) = try_emit_inlined_call(
        builder,
        signature,
        &arg_values,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
    )? {
        inlined
    } else {
        emit_internal_call_for_signature(
            builder,
            runtime_call_refs,
            internal_calls,
            signature,
            &arg_values,
            &arg_types,
            type_table,
            named_struct_field_types,
            target,
        )?
    };
    Ok(result.map(|value| ValueBinding {
        value,
        type_id: signature.return_type,
    }))
}

pub(crate) fn emit_simple_expression(
    builder: &mut FunctionBuilder<'_>,
    expression: &SimpleExpr,
    expected_type: Option<TypeId>,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<ValueBinding, String> {
    match expression {
        SimpleExpr::DefaultValue(type_id) => {
            let value = match *type_id {
                TYPE_ID_F32 => builder.ins().f32const(Ieee32::with_float(0.0)),
                TYPE_ID_F64 => builder.ins().f64const(Ieee64::with_float(0.0)),
                TYPE_ID_I64 => builder.ins().iconst(types::I64, 0),
                _ => builder.ins().iconst(types::I32, 0),
            };
            Ok(ValueBinding {
                value,
                type_id: *type_id,
            })
        }
        SimpleExpr::Int(value) => {
            let literal_type = expected_type
                .filter(|type_id| type_table.is_integer(*type_id))
                .unwrap_or(TYPE_ID_I32);
            if literal_type == TYPE_ID_I64 {
                return Ok(ValueBinding {
                    value: builder.ins().iconst(types::I64, *value),
                    type_id: TYPE_ID_I64,
                });
            }
            let bits = type_table.unsigned_integer_bits(literal_type);
            let value = match bits {
                Some(bits) => {
                    let maximum = if bits == 32 {
                        i64::from(u32::MAX)
                    } else {
                        (1i64 << bits) - 1
                    };
                    if *value < 0 || *value > maximum {
                        return Err(format!(
                            "integer literal {value} is outside u{bits} range 0..={maximum}"
                        ));
                    }
                    *value as u32 as i32
                }
                None => i32::try_from(*value).map_err(|_| {
                    format!("integer literal out of i32 range in expression: {value}")
                })?,
            };
            Ok(ValueBinding {
                value: builder.ins().iconst(types::I32, i64::from(value)),
                type_id: literal_type,
            })
        }
        SimpleExpr::Float(value) => {
            if expected_type == Some(TYPE_ID_F64) {
                Ok(ValueBinding {
                    value: builder.ins().f64const(Ieee64::with_float(*value)),
                    type_id: TYPE_ID_F64,
                })
            } else {
                Ok(ValueBinding {
                    value: builder.ins().f32const(Ieee32::with_float(*value as f32)),
                    type_id: TYPE_ID_F32,
                })
            }
        }
        SimpleExpr::Bool(value) => Ok(ValueBinding {
            value: builder
                .ins()
                .iconst(types::I32, if *value { 1_i64 } else { 0_i64 }),
            type_id: TYPE_ID_BOOL,
        }),
        SimpleExpr::StringLiteral(value) => {
            let literal_id = hash_string_literal(value);
            stasis_dynload::upsert_jit_string_literal(literal_id, value);
            let string_type_id = if let Some(expected) = expected_type.filter(|expected| {
                type_table.type_info(*expected).is_some_and(|info| {
                    matches!(
                        info.category,
                        TypeCategory::AsciiFixed | TypeCategory::AsciiView
                    )
                })
            }) {
                if !value.is_ascii() {
                    return Err(
                        "non-ASCII string literal cannot initialize an ASCII buffer".to_string()
                    );
                }
                expected
            } else {
                type_table.string_literal_type_id().unwrap_or(TYPE_ID_I32)
            };
            Ok(ValueBinding {
                value: builder.ins().iconst(types::I32, i64::from(literal_id)),
                type_id: string_type_id,
            })
        }
        SimpleExpr::ResolvedConstant { id, type_id, value } => {
            let constant = resolved_constant_value(id, *type_id, value, type_table)?;
            emit_constant_value(builder, &constant)
        }
        SimpleExpr::Condition(condition) => {
            let bool_value = emit_simple_condition(
                builder,
                condition,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            let one = builder.ins().iconst(types::I32, 1_i64);
            let zero = builder.ins().iconst(types::I32, 0_i64);
            let value = builder.ins().select(bool_value, one, zero);
            Ok(ValueBinding {
                value,
                type_id: TYPE_ID_BOOL,
            })
        }
        SimpleExpr::Identifier(name) => {
            if let Some((base, suffix)) = name.split_once('.') {
                if let Some(local) = values_by_name.get(base).copied() {
                    if let Some(kind) = collection_meta_kind_from_suffix(suffix) {
                        if let Some(owned) = local.owned_fixed {
                            if kind != CollectionMetaKind::MaxLength {
                                return Err(format!(
                                    "local fixed array metadata '{suffix}' is unsupported; use '.max_length'"
                                ));
                            }
                            return Ok(ValueBinding {
                                value: builder.ins().iconst(types::I32, i64::from(owned.len)),
                                type_id: TYPE_ID_I32,
                            });
                        }
                        if let Some(view) = local.array_view {
                            let value = match array_view_meta_cell(builder, view, kind) {
                                Some(cell) => {
                                    builder.ins().load(types::I32, MemFlags::new(), cell, 0)
                                }
                                None => builder.use_var(view.len_var),
                            };
                            return Ok(ValueBinding {
                                value,
                                type_id: TYPE_ID_I32,
                            });
                        }
                        if kind == CollectionMetaKind::MaxLength
                            && struct_collection_element(
                                local.type_id,
                                type_table,
                                named_struct_field_types,
                            )
                            .is_some()
                        {
                            let desc = builder.use_var(local.var);
                            return Ok(ValueBinding {
                                value: emit_view_descriptor_len(builder, desc),
                                type_id: TYPE_ID_I32,
                            });
                        }
                        if is_collection_handle_type(local.type_id, type_table) {
                            let base_value = builder.use_var(local.var);
                            let kind_value =
                                builder.ins().iconst(types::I32, i64::from(kind as i32));
                            let call = builder.ins().call(
                                runtime_call_refs.collection_i32_load,
                                &[base_value, kind_value],
                            );
                            return Ok(ValueBinding {
                                value: builder.inst_results(call)[0],
                                type_id: TYPE_ID_I32,
                            });
                        }
                    }
                    if let Some(field_types) = named_struct_field_types.get(&local.type_id) {
                        let Some(field_type) = field_types.get(suffix).copied() else {
                            return Err(format!(
                                "unknown local struct field path '{}.{}' in current jit path",
                                base, suffix
                            ));
                        };
                        let base_hash = builder.use_var(local.var);
                        if let Some(struct_view) = local.struct_view {
                            return emit_struct_view_field_load(
                                builder,
                                runtime_call_refs,
                                type_table,
                                named_struct_field_types,
                                local.type_id,
                                struct_view,
                                base_hash,
                                suffix,
                                field_type,
                            );
                        }

                        return Err(format!(
                            "struct local '{base}' is missing struct view metadata in current jit path"
                        ));
                    }
                }
            }
            if let Some(local) = values_by_name.get(name).copied() {
                Ok(ValueBinding {
                    value: builder.use_var(local.var),
                    type_id: local.type_id,
                })
            } else if let Some((binding, suffix)) =
                resolve_foreach_binding_for_path(name, foreach_bindings)
            {
                emit_foreach_binding_load(builder, runtime_call_refs, type_table, binding, &suffix)
            } else if let Some(constant) = constant_values.get(name) {
                emit_constant_value(builder, constant)
            } else {
                if let Some(collection_path) = name.strip_suffix(".max_length") {
                    if let Some(max_length) = global_path_types
                        .get(collection_path)
                        .and_then(|type_id| type_table.fixed_collection_len(*type_id))
                    {
                        return Ok(ValueBinding {
                            value: builder.ins().iconst(types::I32, i64::from(max_length)),
                            type_id: TYPE_ID_I32,
                        });
                    }
                }
                let Some(path_type) = global_path_types.get(name).copied() else {
                    return Err(format!("unknown identifier '{}' in current jit path", name));
                };
                if named_struct_field_types.contains_key(&path_type) {
                    return Ok(ValueBinding {
                        value: builder
                            .ins()
                            .iconst(types::I32, i64::from(hash_global_path(name))),
                        type_id: path_type,
                    });
                }
                emit_global_load(builder, runtime_call_refs, type_table, name, path_type)
            }
        }
        SimpleExpr::IndexedPath {
            collection_path,
            index,
            suffix,
            nested_index,
        } => {
            if let Some(nested_index) = nested_index {
                let Some(collection_info) = collection_infos.get(collection_path) else {
                    return Err(format!(
                        "unknown nested indexed collection '{}' in current jit path",
                        collection_path
                    ));
                };
                let (flat_info, _element_type, inner_len) =
                    nested_fixed_lane_info(collection_info, suffix, type_table)?;
                let flat_index = emit_nested_index_offset(
                    builder,
                    index,
                    nested_index,
                    collection_info.len,
                    inner_len,
                    collection_path,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                return emit_indexed_collection_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    collection_path,
                    &flat_info,
                    suffix,
                    flat_index,
                    true,
                );
            }
            if let Some(local_collection) = values_by_name.get(collection_path).copied() {
                let index_binding = emit_simple_expression(
                    builder,
                    index,
                    Some(TYPE_ID_I32),
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                return emit_local_indexed_collection_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    named_struct_field_types,
                    collection_path,
                    local_collection,
                    suffix,
                    index_binding,
                );
            }
            if let Some((base, field)) = collection_path.split_once('.') {
                if let Some(local) = values_by_name.get(base).copied() {
                    if let Some(collection_type) = named_struct_field_types
                        .get(&local.type_id)
                        .and_then(|fields| fields.get(field))
                        .copied()
                    {
                        if type_table
                            .indexed_element_type_id(collection_type)
                            .is_some()
                        {
                            let index_binding = emit_simple_expression(
                                builder,
                                index,
                                Some(TYPE_ID_I32),
                                values_by_name,
                                runtime_call_refs,
                                internal_calls,
                                call_signatures,
                                type_table,
                                global_path_types,
                                constant_values,
                                collection_infos,
                                named_struct_field_types,
                                foreach_bindings,
                            )?;
                            let index_binding = normalize_index_binding(index_binding, type_table)?;
                            emit_fixed_collection_bounds_trap(
                                builder,
                                index_binding.value,
                                collection_type,
                                collection_path,
                                type_table,
                            )?;
                            let Some(struct_view) = local.struct_view else {
                                return Err(format!(
                                    "struct local '{base}' is missing struct view metadata in current jit path"
                                ));
                            };
                            let desc = builder.use_var(local.var);
                            let (address, element_type) = emit_view_field_array_address(
                                builder,
                                runtime_call_refs,
                                named_struct_field_types,
                                type_table,
                                local.type_id,
                                struct_view,
                                desc,
                                field,
                                collection_type,
                                index_binding.value,
                                suffix,
                            )?;
                            return Ok(ValueBinding {
                                value: emit_load_at(builder, address, element_type, type_table)?,
                                type_id: element_type,
                            });
                        }
                    }
                }
            }
            let Some(collection_info) = collection_infos.get(collection_path) else {
                return Err(format!(
                    "unknown indexed collection '{}' in current jit path",
                    collection_path
                ));
            };
            let index_binding = emit_simple_expression(
                builder,
                index,
                Some(TYPE_ID_I32),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            let bounds_proven = static_index_bounds_proven(
                index,
                collection_info.len as usize,
                values_by_name,
                internal_calls.range_facts(),
            );
            emit_indexed_collection_load(
                builder,
                runtime_call_refs,
                type_table,
                collection_path,
                collection_info,
                suffix,
                index_binding,
                bounds_proven,
            )
        }
        SimpleExpr::Call {
            target,
            args,
            resolved_target,
            ..
        } => {
            if let Some(resolved_target) = resolved_target {
                return emit_resolved_call(
                    builder,
                    target,
                    args,
                    resolved_target,
                    expected_type,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?
                .ok_or_else(|| {
                    format!(
                        "void call target '{}' cannot be used in value expression",
                        target
                    )
                });
            }
            if let Some((paths, index)) = asset_path_call(target, args) {
                let index = emit_simple_expression(
                    builder,
                    index,
                    Some(TYPE_ID_I32),
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                return emit_asset_path_select(builder, internal_calls, paths, index, type_table);
            }
            if let Some(result) = try_emit_typed_pool_call(
                builder,
                target,
                args,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )? {
                return match result {
                    TypedPoolCallResult::Value(value) => Ok(value),
                    TypedPoolCallResult::Void => Err(format!(
                        "void call target '{}' cannot be used in value expression",
                        target
                    )),
                };
            }
            if let Some(result) = try_emit_typed_queue_call(
                builder,
                target,
                args,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )? {
                return match result {
                    TypedCircularCallResult::Value(value) => Ok(value),
                    TypedCircularCallResult::Void => Err(format!(
                        "void call target '{}' cannot be used in value expression",
                        target
                    )),
                };
            }
            if let Some(result) = try_emit_typed_priority_queue_call(
                builder,
                target,
                args,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )? {
                return match result {
                    TypedPriorityQueueCallResult::Value(value) => Ok(value),
                    TypedPriorityQueueCallResult::Void => Err(format!(
                        "void call target '{}' cannot be used in value expression",
                        target
                    )),
                };
            }
            if let Some(result) = try_emit_typed_ring_buffer_call(
                builder,
                target,
                args,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )? {
                return match result {
                    TypedCircularCallResult::Value(value) => Ok(value),
                    TypedCircularCallResult::Void => Err(format!(
                        "void call target '{}' cannot be used in value expression",
                        target
                    )),
                };
            }
            if let Some(result) = try_emit_typed_stable_pool_call(
                builder,
                target,
                args,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )? {
                return match result {
                    TypedStablePoolCallResult::Value(value) => Ok(value),
                    TypedStablePoolCallResult::Void => Err(format!(
                        "void call target '{}' cannot be used in value expression",
                        target
                    )),
                };
            }
            if let Some(result) = try_emit_typed_map_call(
                builder,
                target,
                args,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )? {
                return match result {
                    TypedKeyedCallResult::Value(value) => Ok(value),
                    TypedKeyedCallResult::Void => Err(format!(
                        "void call target '{}' cannot be used in value expression",
                        target
                    )),
                };
            }
            if let Some(result) = try_emit_typed_set_call(
                builder,
                target,
                args,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )? {
                return match result {
                    TypedKeyedCallResult::Value(value) => Ok(value),
                    TypedKeyedCallResult::Void => Err(format!(
                        "void call target '{}' cannot be used in value expression",
                        target
                    )),
                };
            }
            if let Some(result) = try_emit_typed_grid_call(
                builder,
                target,
                args,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )? {
                return match result {
                    TypedLinearCallResult::Value(value) => Ok(value),
                    TypedLinearCallResult::Void => Err(format!(
                        "void call target '{}' cannot be used in value expression",
                        target
                    )),
                };
            }
            if let Some(result) = try_emit_typed_bitset_call(
                builder,
                target,
                args,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )? {
                return match result {
                    TypedLinearCallResult::Value(value) => Ok(value),
                    TypedLinearCallResult::Void => Err(format!(
                        "void call target '{}' cannot be used in value expression",
                        target
                    )),
                };
            }
            let mut arg_values: Vec<Value> = Vec::with_capacity(args.len());
            let mut unaddressable_array_argument: Option<String> = None;
            let mut arg_types: Vec<TypeId> = Vec::with_capacity(args.len());
            let expected_params = unambiguous_call_params(target, args.len(), call_signatures);
            for (arg_index, arg) in args.iter().enumerate() {
                if let Some(struct_view) = try_emit_struct_view_value(
                    builder,
                    arg,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )? {
                    arg_values.push(struct_view.base);
                    arg_values.push(struct_view.index);
                    arg_values.push(struct_view.len);
                    arg_types.push(struct_view.type_id);
                    continue;
                }
                if let Some((value, type_id)) = try_emit_struct_collection_value(
                    builder,
                    arg,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    global_path_types,
                    type_table,
                    named_struct_field_types,
                )? {
                    arg_values.push(value);
                    arg_types.push(type_id);
                    continue;
                }

                let binding = emit_simple_expression(
                    builder,
                    arg,
                    expected_params
                        .as_ref()
                        .and_then(|params| params.get(arg_index).copied()),
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                arg_values.push(binding.value);
                if is_address_array_type(binding.type_id, type_table) {
                    let words = emit_array_view_words(
                        builder,
                        arg,
                        binding.type_id,
                        binding.value,
                        values_by_name,
                        runtime_call_refs,
                        internal_calls,
                        constant_values,
                        type_table,
                    );
                    push_array_argument_words(
                        builder,
                        words,
                        &mut arg_values,
                        &mut unaddressable_array_argument,
                    );
                }
                arg_types.push(binding.type_id);
            }
            if matches!(
                target.as_str(),
                "fixed32_from_i32"
                    | "fixed32_to_i32"
                    | "fixed32_mul"
                    | "fixed32_div"
                    | "fixed32_from_ratio"
            ) {
                let expected_arity = if target == "fixed32_from_i32" || target == "fixed32_to_i32" {
                    1
                } else {
                    2
                };
                if arg_values.len() != expected_arity {
                    return Err(format!(
                        "deterministic numeric intrinsic '{target}' expects {expected_arity} argument(s), found {}",
                        arg_values.len()
                    ));
                }
                if let Some(type_id) = arg_types
                    .iter()
                    .copied()
                    .find(|type_id| *type_id != TYPE_ID_I32)
                {
                    return Err(format!(
                        "deterministic numeric intrinsic '{target}' requires exact i32 arguments, found type {type_id}"
                    ));
                }
                let value = match target.as_str() {
                    "fixed32_from_i32" => builder.ins().ishl_imm(arg_values[0], 16),
                    "fixed32_to_i32" => {
                        let scale = builder.ins().iconst(types::I32, 65_536);
                        builder.ins().sdiv(arg_values[0], scale)
                    }
                    "fixed32_mul" => {
                        let lhs = builder.ins().sextend(types::I64, arg_values[0]);
                        let rhs = builder.ins().sextend(types::I64, arg_values[1]);
                        let product = builder.ins().imul(lhs, rhs);
                        let scale = builder.ins().iconst(types::I64, 65_536);
                        let scaled = builder.ins().sdiv(product, scale);
                        builder.ins().ireduce(types::I32, scaled)
                    }
                    "fixed32_div" | "fixed32_from_ratio" => {
                        let lhs = builder.ins().sextend(types::I64, arg_values[0]);
                        let numerator = builder.ins().ishl_imm(lhs, 16);
                        let denominator = builder.ins().sextend(types::I64, arg_values[1]);
                        let quotient = builder.ins().sdiv(numerator, denominator);
                        builder.ins().ireduce(types::I32, quotient)
                    }
                    _ => unreachable!(),
                };
                return Ok(ValueBinding {
                    value,
                    type_id: TYPE_ID_I32,
                });
            }
            if target == "enum_to_i32" {
                if args.len() != 1 {
                    return Err(format!(
                        "compiler intrinsic 'enum_to_i32' expects 1 argument(s), found {}",
                        args.len()
                    ));
                }
                if !is_enum_type(arg_types[0], type_table, constant_values) {
                    return Err(format!(
                        "compiler intrinsic 'enum_to_i32' requires an enum argument, found type {}",
                        arg_types[0]
                    ));
                }
                // An enum value already is its i32 member value.
                return Ok(ValueBinding {
                    value: arg_values[0],
                    type_id: TYPE_ID_I32,
                });
            }
            if target == "enum_from_i32" || target == "enum_has_i32" {
                // enum_from_i32(value, fallback) / enum_has_i32(example, value).
                let (value_index, enum_index) = if target == "enum_from_i32" {
                    (0, 1)
                } else {
                    (1, 0)
                };
                if args.len() != 2 || arg_values.len() != 2 {
                    return Err(format!(
                        "compiler intrinsic '{target}' expects 2 argument(s), found {}",
                        args.len()
                    ));
                }
                let enum_type = arg_types[enum_index];
                if !is_enum_type(enum_type, type_table, constant_values)
                    || arg_types[value_index] != TYPE_ID_I32
                {
                    return Err(format!(
                        "compiler intrinsic '{target}' requires an i32 value and an enum, found types {} and {}",
                        arg_types[value_index], enum_type
                    ));
                }
                let value = arg_values[value_index];
                let mut is_member = builder.ins().iconst(types::I8, 0);
                for (low, high) in enum_member_ranges(enum_type, constant_values) {
                    let offset = builder.ins().iadd_imm(value, -i64::from(low));
                    let span = i64::from(high.wrapping_sub(low) as u32);
                    let in_range =
                        builder
                            .ins()
                            .icmp_imm(IntCC::UnsignedLessThanOrEqual, offset, span);
                    is_member = builder.ins().bor(is_member, in_range);
                }
                return Ok(if target == "enum_from_i32" {
                    ValueBinding {
                        value: builder
                            .ins()
                            .select(is_member, value, arg_values[enum_index]),
                        type_id: enum_type,
                    }
                } else {
                    ValueBinding {
                        value: builder.ins().uextend(types::I32, is_member),
                        type_id: TYPE_ID_BOOL,
                    }
                });
            }
            if target == "i32_to_f32" {
                if arg_values.len() != 1 {
                    return Err(format!(
                        "math intrinsic 'i32_to_f32' expects exactly one argument, found {}",
                        arg_values.len()
                    ));
                }
                if arg_types[0] != TYPE_ID_I32 {
                    return Err(format!(
                        "math intrinsic 'i32_to_f32' requires exact i32 argument, found type {}",
                        arg_types[0]
                    ));
                }
                return Ok(ValueBinding {
                    value: builder.ins().fcvt_from_sint(types::F32, arg_values[0]),
                    type_id: TYPE_ID_F32,
                });
            }
            if target == "f32_to_i32" {
                if arg_values.len() != 1 {
                    return Err(format!(
                        "math intrinsic 'f32_to_i32' expects exactly one argument, found {}",
                        arg_values.len()
                    ));
                }
                if arg_types[0] != TYPE_ID_F32 {
                    return Err(format!(
                        "math intrinsic 'f32_to_i32' requires f32 argument, found type {}",
                        arg_types[0]
                    ));
                }
                return Ok(ValueBinding {
                    value: builder.ins().fcvt_to_sint(types::I32, arg_values[0]),
                    type_id: TYPE_ID_I32,
                });
            }
            if target == "f32_sqrt" {
                if arg_values.len() != 1 {
                    return Err(format!(
                        "math intrinsic 'f32_sqrt' expects exactly one argument, found {}",
                        arg_values.len()
                    ));
                }
                if arg_types[0] != TYPE_ID_F32 {
                    return Err(format!(
                        "math intrinsic 'f32_sqrt' requires f32 argument, found type {}",
                        arg_types[0]
                    ));
                }
                return Ok(ValueBinding {
                    value: builder.ins().sqrt(arg_values[0]),
                    type_id: TYPE_ID_F32,
                });
            }
            if let Some((lane, arity)) = float_instruction_intrinsic(target) {
                if arg_values.len() != arity {
                    return Err(format!(
                        "math intrinsic '{target}' expects {arity} argument(s), found {}",
                        arg_values.len()
                    ));
                }
                if let Some(found) = arg_types.iter().copied().find(|found| *found != lane) {
                    return Err(format!(
                        "math intrinsic '{target}' requires type {lane} arguments, found type {found}"
                    ));
                }
                // Each is one IEEE 754 operation: `abs` clears the sign bit, `sqrt`
                // is correctly rounded, and `min`/`max` return NaN for a NaN
                // operand and order negative zero below positive zero.
                let value = match &target[4..] {
                    "abs" => builder.ins().fabs(arg_values[0]),
                    "sqrt" => builder.ins().sqrt(arg_values[0]),
                    // Unchanged for NaN, infinities and signed zero.
                    "floor" => builder.ins().floor(arg_values[0]),
                    "ceil" => builder.ins().ceil(arg_values[0]),
                    "min" => builder.ins().fmin(arg_values[0], arg_values[1]),
                    _ => builder.ins().fmax(arg_values[0], arg_values[1]),
                };
                return Ok(ValueBinding {
                    value,
                    type_id: lane,
                });
            }
            if matches!(target.as_str(), "i32_to_i64" | "u32_to_i64" | "i64_to_i32") {
                let (from, from_name) = match target.as_str() {
                    "i32_to_i64" => (TYPE_ID_I32, "i32"),
                    "u32_to_i64" => (TYPE_ID_U32, "u32"),
                    _ => (TYPE_ID_I64, "i64"),
                };
                if arg_values.len() != 1 {
                    return Err(format!(
                        "conversion '{target}' expects exactly one argument, found {}",
                        arg_values.len()
                    ));
                }
                if arg_types[0] != from {
                    return Err(format!(
                        "conversion '{target}' requires a {from_name} argument, found type {}",
                        arg_types[0]
                    ));
                }
                // Sign extension, zero extension, and keeping the low 32 bits.
                return Ok(match target.as_str() {
                    "i32_to_i64" => ValueBinding {
                        value: builder.ins().sextend(types::I64, arg_values[0]),
                        type_id: TYPE_ID_I64,
                    },
                    "u32_to_i64" => ValueBinding {
                        value: builder.ins().uextend(types::I64, arg_values[0]),
                        type_id: TYPE_ID_I64,
                    },
                    _ => ValueBinding {
                        value: builder.ins().ireduce(types::I32, arg_values[0]),
                        type_id: TYPE_ID_I32,
                    },
                });
            }
            if target == "f32_to_bits" {
                if arg_values.len() != 1 {
                    return Err(format!(
                        "math intrinsic 'f32_to_bits' expects exactly one argument, found {}",
                        arg_values.len()
                    ));
                }
                if arg_types[0] != TYPE_ID_F32 {
                    return Err(format!(
                        "math intrinsic 'f32_to_bits' requires f32 argument, found type {}",
                        arg_types[0]
                    ));
                }
                return Ok(ValueBinding {
                    value: builder.ins().bitcast(
                        types::I32,
                        cranelift_codegen::ir::MemFlags::new(),
                        arg_values[0],
                    ),
                    type_id: TYPE_ID_I32,
                });
            }
            if (target == "sin_fast" || target == "cos_fast") && arg_values.len() != 1 {
                return Err(format!(
                    "math intrinsic '{}' expects exactly one argument, found {}",
                    target,
                    arg_values.len()
                ));
            }
            if (target == "sin_fast" || target == "cos_fast") && arg_values.len() == 1 {
                if arg_types[0] != TYPE_ID_F32 {
                    return Err(format!(
                        "math intrinsic '{}' requires f32 argument, found type {}",
                        target, arg_types[0]
                    ));
                }
                let call = if target == "sin_fast" {
                    builder
                        .ins()
                        .call(runtime_call_refs.sin_fast, &[arg_values[0]])
                } else {
                    builder
                        .ins()
                        .call(runtime_call_refs.cos_fast, &[arg_values[0]])
                };
                return Ok(ValueBinding {
                    value: builder.inst_results(call)[0],
                    type_id: TYPE_ID_F32,
                });
            }
            let signature = resolve_call_signature(
                target,
                &arg_types,
                call_signatures,
                type_table,
                named_struct_field_types,
            )?;
            if signature.extern_symbol.is_some() {
                let result = emit_extern_call_for_signature(
                    builder,
                    runtime_call_refs,
                    signature,
                    &arg_values,
                    type_table,
                    named_struct_field_types,
                )?;
                let value = result.ok_or_else(|| {
                    format!(
                        "void call target '{}' cannot be used in value expression",
                        target
                    )
                })?;
                return Ok(ValueBinding {
                    value,
                    type_id: signature.return_type,
                });
            }
            if let Some(error) = unaddressable_array_argument {
                return Err(error);
            }
            let value = emit_internal_call_for_signature(
                builder,
                runtime_call_refs,
                internal_calls,
                signature,
                &arg_values,
                &arg_types,
                type_table,
                named_struct_field_types,
                target,
            )?
            .ok_or_else(|| {
                format!(
                    "void call target '{}' cannot be used in value expression",
                    target
                )
            })?;
            Ok(ValueBinding {
                value,
                type_id: signature.return_type,
            })
        }
        SimpleExpr::Unary {
            op: ExprUnaryOp::Negate,
            operand,
        } => emit_negate_expression(
            builder,
            expression,
            operand,
            expected_type,
            values_by_name,
            runtime_call_refs,
            internal_calls,
            call_signatures,
            type_table,
            global_path_types,
            constant_values,
            collection_infos,
            named_struct_field_types,
            foreach_bindings,
        ),
        SimpleExpr::Unary {
            op: ExprUnaryOp::BitwiseNot,
            operand,
        } => emit_bitwise_not_expression(
            builder,
            operand,
            expected_type,
            values_by_name,
            runtime_call_refs,
            internal_calls,
            call_signatures,
            type_table,
            global_path_types,
            constant_values,
            collection_infos,
            named_struct_field_types,
            foreach_bindings,
        ),
        SimpleExpr::Binary { lhs, op, rhs } => {
            if op.requires_integer_operands() {
                return emit_integer_bitwise_expression(
                    builder,
                    lhs,
                    *op,
                    rhs,
                    expected_type,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                );
            }
            let child_expected = match expected_type {
                Some(TYPE_ID_F32) => Some(TYPE_ID_F32),
                Some(TYPE_ID_F64) => Some(TYPE_ID_F64),
                Some(type_id) if type_table.is_integer(type_id) => Some(type_id),
                _ => None,
            };
            let (lhs_value, rhs_value) = if child_expected.is_none()
                && (matches!(lhs.as_ref(), SimpleExpr::Int(_)) || is_negated_int_literal(lhs))
            {
                let rhs_value = emit_simple_expression(
                    builder,
                    rhs,
                    None,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                let lhs_expected = (rhs_value.type_id == TYPE_ID_I64
                    || (matches!(lhs.as_ref(), SimpleExpr::Int(_))
                        && type_table
                            .unsigned_integer_bits(rhs_value.type_id)
                            .is_some()))
                .then_some(rhs_value.type_id);
                let lhs_value = emit_simple_expression(
                    builder,
                    lhs,
                    lhs_expected,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                (lhs_value, rhs_value)
            } else {
                let lhs_value = emit_simple_expression(
                    builder,
                    lhs,
                    child_expected,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                let rhs_expected = child_expected.or_else(|| {
                    (type_table
                        .unsigned_integer_bits(lhs_value.type_id)
                        .is_some()
                        || lhs_value.type_id == TYPE_ID_I64)
                        .then_some(lhs_value.type_id)
                });
                let rhs_value = emit_simple_expression(
                    builder,
                    rhs,
                    rhs_expected,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                (lhs_value, rhs_value)
            };
            if lhs_value.type_id == TYPE_ID_I64 || rhs_value.type_id == TYPE_ID_I64 {
                return emit_i64_arithmetic(builder, *op, lhs_value, rhs_value, type_table);
            }
            if is_i32_numeric_type(lhs_value.type_id, type_table)
                && is_i32_numeric_type(rhs_value.type_id, type_table)
            {
                let result_type = integer_binary_result_type(
                    expected_type,
                    lhs_value.type_id,
                    rhs_value.type_id,
                    type_table,
                );
                let unsigned = type_table.unsigned_integer_bits(result_type).is_some();
                let by_constant = match op {
                    ExprBinaryOp::Divide => Some(DivisionResult::Quotient),
                    ExprBinaryOp::Remainder => Some(DivisionResult::Remainder),
                    _ => None,
                }
                .and_then(|wanted| {
                    emit_division_by_constant(
                        builder,
                        wanted,
                        unsigned,
                        internal_calls.range_facts().non_negative(lhs),
                        lhs_value.value,
                        eval_const_i64(rhs).or_else(|| match rhs.as_ref() {
                            // A named i32 constant, unless a local hides it.
                            SimpleExpr::Identifier(name)
                                if !values_by_name.contains_key(name)
                                    && !foreach_bindings.contains_key(name) =>
                            {
                                match constant_values.get(name) {
                                    Some(ConstantValue::I32 { value, .. }) => {
                                        Some(i64::from(*value))
                                    }
                                    _ => None,
                                }
                            }
                            _ => None,
                        })?,
                    )
                });
                let value = match op {
                    _ if by_constant.is_some() => by_constant.expect("checked above"),
                    ExprBinaryOp::Add => builder.ins().iadd(lhs_value.value, rhs_value.value),
                    ExprBinaryOp::Subtract => builder.ins().isub(lhs_value.value, rhs_value.value),
                    ExprBinaryOp::Multiply => builder.ins().imul(lhs_value.value, rhs_value.value),
                    ExprBinaryOp::Divide if unsigned => {
                        builder.ins().udiv(lhs_value.value, rhs_value.value)
                    }
                    ExprBinaryOp::Remainder if unsigned => {
                        builder.ins().urem(lhs_value.value, rhs_value.value)
                    }
                    ExprBinaryOp::Divide => builder.ins().sdiv(lhs_value.value, rhs_value.value),
                    ExprBinaryOp::Remainder => builder.ins().srem(lhs_value.value, rhs_value.value),
                    ExprBinaryOp::ShiftLeft
                    | ExprBinaryOp::ShiftRight
                    | ExprBinaryOp::BitAnd
                    | ExprBinaryOp::BitXor
                    | ExprBinaryOp::BitOr => {
                        unreachable!("integer-only operators returned above")
                    }
                };
                return Ok(ValueBinding {
                    value: normalize_unsigned_value(builder, value, result_type, type_table),
                    type_id: result_type,
                });
            }

            if lhs_value.type_id == TYPE_ID_F64 || rhs_value.type_id == TYPE_ID_F64 {
                let (lhs_f64, rhs_f64) = coerce_numeric_operands_to_f64(
                    builder,
                    lhs_value,
                    rhs_value,
                    op.spelling(),
                    type_table,
                )?;
                let value = match op {
                    ExprBinaryOp::Add => builder.ins().fadd(lhs_f64, rhs_f64),
                    ExprBinaryOp::Subtract => builder.ins().fsub(lhs_f64, rhs_f64),
                    ExprBinaryOp::Multiply => builder.ins().fmul(lhs_f64, rhs_f64),
                    ExprBinaryOp::Divide => builder.ins().fdiv(lhs_f64, rhs_f64),
                    ExprBinaryOp::Remainder => {
                        return Err(
                            "unsupported '%' operator for f64 expression in current jit path"
                                .to_string(),
                        )
                    }
                    ExprBinaryOp::ShiftLeft
                    | ExprBinaryOp::ShiftRight
                    | ExprBinaryOp::BitAnd
                    | ExprBinaryOp::BitXor
                    | ExprBinaryOp::BitOr => {
                        unreachable!("integer-only operators returned above")
                    }
                };
                return Ok(ValueBinding {
                    value,
                    type_id: TYPE_ID_F64,
                });
            }

            let (lhs_f32, rhs_f32) = coerce_numeric_operands_to_f32(
                builder,
                lhs_value,
                rhs_value,
                op.spelling(),
                type_table,
            )?;
            let value = match op {
                ExprBinaryOp::Add => builder.ins().fadd(lhs_f32, rhs_f32),
                ExprBinaryOp::Subtract => builder.ins().fsub(lhs_f32, rhs_f32),
                ExprBinaryOp::Multiply => builder.ins().fmul(lhs_f32, rhs_f32),
                ExprBinaryOp::Divide => builder.ins().fdiv(lhs_f32, rhs_f32),
                ExprBinaryOp::Remainder => {
                    return Err(
                        "unsupported '%' operator for f32 expression in current jit path"
                            .to_string(),
                    )
                }
                ExprBinaryOp::ShiftLeft
                | ExprBinaryOp::ShiftRight
                | ExprBinaryOp::BitAnd
                | ExprBinaryOp::BitXor
                | ExprBinaryOp::BitOr => {
                    unreachable!("integer-only operators returned above")
                }
            };
            Ok(ValueBinding {
                value,
                type_id: TYPE_ID_F32,
            })
        }
    }
}

/// `-5`: an integer literal under one negation.
fn is_negated_int_literal(expression: &SimpleExpr) -> bool {
    matches!(
        expression,
        SimpleExpr::Unary {
            op: ExprUnaryOp::Negate,
            operand,
        } if matches!(operand.as_ref(), SimpleExpr::Int(_))
    )
}

/// `+ - * / %` on `i64`. Both operands must already be `i64`: nothing converts
/// implicitly. Cranelift's integer operations are lane-generic, and division
/// by a constant keeps the ordinary (trapping) divide instruction.
fn emit_i64_arithmetic(
    builder: &mut FunctionBuilder<'_>,
    op: ExprBinaryOp,
    lhs: ValueBinding,
    rhs: ValueBinding,
    type_table: &TypeTable,
) -> Result<ValueBinding, String> {
    if lhs.type_id != TYPE_ID_I64 || rhs.type_id != TYPE_ID_I64 {
        return Err(mixed_i64_operands_error(
            op.spelling(),
            lhs.type_id,
            rhs.type_id,
            type_table,
        ));
    }
    let value = match op {
        ExprBinaryOp::Add => builder.ins().iadd(lhs.value, rhs.value),
        ExprBinaryOp::Subtract => builder.ins().isub(lhs.value, rhs.value),
        ExprBinaryOp::Multiply => builder.ins().imul(lhs.value, rhs.value),
        ExprBinaryOp::Divide => builder.ins().sdiv(lhs.value, rhs.value),
        ExprBinaryOp::Remainder => builder.ins().srem(lhs.value, rhs.value),
        ExprBinaryOp::ShiftLeft
        | ExprBinaryOp::ShiftRight
        | ExprBinaryOp::BitAnd
        | ExprBinaryOp::BitXor
        | ExprBinaryOp::BitOr => unreachable!("integer-only operators returned above"),
    };
    Ok(ValueBinding {
        value,
        type_id: TYPE_ID_I64,
    })
}

fn mixed_i64_operands_error(
    operator: &str,
    lhs: TypeId,
    rhs: TypeId,
    type_table: &TypeTable,
) -> String {
    let name = |type_id: TypeId| {
        type_table
            .type_info(type_id)
            .map_or_else(|| type_id.to_string(), |info| info.name.clone())
    };
    format!(
        "operator '{operator}' needs operands of the same type, found {} and {}; i64 never converts implicitly (use i32_to_i64, u32_to_i64 or i64_to_i32)",
        name(lhs),
        name(rhs)
    )
}

fn validate_bitwise_literal_context(
    expression: &SimpleExpr,
    expected_type: Option<TypeId>,
    operator: &str,
    side: &str,
    type_table: &TypeTable,
) -> Result<(), String> {
    let Some(type_id) = expected_type else {
        return Ok(());
    };
    if let Some(value) = expression.contextual_integer_literal_value() {
        return if type_table.integer_literal_fits(value, type_id) {
            Ok(())
        } else {
            Err(format!(
                "integer literal {value} does not fit the contextual '{operator}' {side} type {type_id}"
            ))
        };
    }
    match expression {
        SimpleExpr::Unary { operand, .. } if operand.is_contextual_integer_expression() => {
            validate_bitwise_literal_context(operand, expected_type, operator, side, type_table)
        }
        SimpleExpr::Binary { lhs, op, rhs } if op.requires_integer_operands() => {
            if lhs.is_contextual_integer_expression() {
                validate_bitwise_literal_context(lhs, expected_type, operator, side, type_table)?;
            }
            if !op.is_shift() && rhs.is_contextual_integer_expression() {
                validate_bitwise_literal_context(rhs, expected_type, operator, side, type_table)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_contextual_bitwise_operand(
    builder: &mut FunctionBuilder<'_>,
    expression: &SimpleExpr,
    expected_type: Option<TypeId>,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<ValueBinding, String> {
    if let (Some(value), Some(type_id)) = (
        expression.contextual_integer_literal_value(),
        expected_type.filter(|type_id| type_table.integer_width_bits(*type_id).is_some()),
    ) {
        if !type_table.integer_literal_fits(value, type_id) {
            return Err(format!(
                "integer literal {value} does not fit contextual type {type_id}"
            ));
        }
        if type_id == TYPE_ID_I64 {
            return Ok(ValueBinding {
                value: builder.ins().iconst(types::I64, value),
                type_id,
            });
        }
        let value = if type_table.unsigned_integer_bits(type_id).is_some() {
            value as u32 as i32
        } else {
            i32::try_from(value).map_err(|_| {
                format!("integer literal out of i32 range in bitwise expression: {value}")
            })?
        };
        return Ok(ValueBinding {
            value: builder.ins().iconst(types::I32, i64::from(value)),
            type_id,
        });
    }
    emit_simple_expression(
        builder,
        expression,
        expected_type,
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )
}

#[allow(clippy::too_many_arguments)]
fn emit_negate_expression(
    builder: &mut FunctionBuilder<'_>,
    expression: &SimpleExpr,
    operand: &SimpleExpr,
    expected_type: Option<TypeId>,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<ValueBinding, String> {
    let operand_expected = if operand.is_contextual_integer_expression() {
        Some(
            expected_type
                .filter(|type_id| type_table.integer_width_bits(*type_id).is_some())
                .unwrap_or(TYPE_ID_I32),
        )
    } else {
        expected_type.filter(|type_id| {
            type_table.integer_width_bits(*type_id).is_some()
                || matches!(*type_id, TYPE_ID_F32 | TYPE_ID_F64)
        })
    };

    // The positive spelling of i32::MIN cannot be represented as an i32
    // operand, even though its negation is valid. Emit that one folded signed
    // result directly; other literals still use the same width-aware operand
    // checks and Cranelift negation as runtime values.
    if let (Some(value), Some(operand_value), Some(TYPE_ID_I32)) = (
        expression.contextual_integer_literal_value(),
        operand.contextual_integer_literal_value(),
        operand_expected,
    ) {
        if i32::try_from(value).is_ok() && i32::try_from(operand_value).is_err() {
            return Ok(ValueBinding {
                value: builder.ins().iconst(types::I32, value),
                type_id: TYPE_ID_I32,
            });
        }
    }

    let operand_value = emit_simple_expression(
        builder,
        operand,
        operand_expected,
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    let value = if operand_value.type_id == TYPE_ID_F32 {
        builder.ins().fneg(operand_value.value)
    } else if operand_value.type_id == TYPE_ID_F64 {
        builder.ins().fneg(operand_value.value)
    } else if type_table
        .integer_width_bits(operand_value.type_id)
        .is_some()
    {
        let negated = builder.ins().ineg(operand_value.value);
        normalize_unsigned_value(builder, negated, operand_value.type_id, type_table)
    } else {
        return Err(format!(
            "'{}' requires a numeric operand, found type {}",
            ExprUnaryOp::Negate.spelling(),
            operand_value.type_id,
        ));
    };
    Ok(ValueBinding {
        value,
        type_id: operand_value.type_id,
    })
}

#[allow(clippy::too_many_arguments)]
fn emit_bitwise_not_expression(
    builder: &mut FunctionBuilder<'_>,
    operand: &SimpleExpr,
    expected_type: Option<TypeId>,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<ValueBinding, String> {
    let operand_expected = operand
        .is_contextual_integer_expression()
        .then_some(Some(
            expected_type
                .filter(|type_id| type_table.integer_width_bits(*type_id).is_some())
                .unwrap_or(TYPE_ID_I32),
        ))
        .flatten();
    validate_bitwise_literal_context(
        operand,
        operand_expected,
        ExprUnaryOp::BitwiseNot.spelling(),
        "operand",
        type_table,
    )?;
    let operand = emit_contextual_bitwise_operand(
        builder,
        operand,
        operand_expected,
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    if type_table.integer_width_bits(operand.type_id).is_none() {
        return Err(format!(
            "'{}' requires an exact builtin integer operand, found type {}",
            ExprUnaryOp::BitwiseNot.spelling(),
            operand.type_id,
        ));
    }
    let value = builder.ins().bnot(operand.value);
    Ok(ValueBinding {
        value: normalize_unsigned_value(builder, value, operand.type_id, type_table),
        type_id: operand.type_id,
    })
}

#[allow(clippy::too_many_arguments)]
fn emit_integer_bitwise_expression(
    builder: &mut FunctionBuilder<'_>,
    lhs: &SimpleExpr,
    op: ExprBinaryOp,
    rhs: &SimpleExpr,
    expected_type: Option<TypeId>,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<ValueBinding, String> {
    let expected_integer =
        expected_type.filter(|type_id| type_table.integer_width_bits(*type_id).is_some());
    let (lhs_value, rhs_value) = if op.is_shift() {
        let lhs_expected = lhs
            .is_contextual_integer_expression()
            .then_some(Some(expected_integer.unwrap_or(TYPE_ID_I32)))
            .flatten();
        validate_bitwise_literal_context(lhs, lhs_expected, op.spelling(), "lhs", type_table)?;
        let lhs_value = emit_contextual_bitwise_operand(
            builder,
            lhs,
            lhs_expected,
            values_by_name,
            runtime_call_refs,
            internal_calls,
            call_signatures,
            type_table,
            global_path_types,
            constant_values,
            collection_infos,
            named_struct_field_types,
            foreach_bindings,
        )?;
        let rhs_expected = rhs
            .is_contextual_integer_expression()
            .then_some(Some(TYPE_ID_I32))
            .flatten();
        validate_bitwise_literal_context(rhs, rhs_expected, op.spelling(), "rhs", type_table)?;
        let rhs_value = emit_contextual_bitwise_operand(
            builder,
            rhs,
            rhs_expected,
            values_by_name,
            runtime_call_refs,
            internal_calls,
            call_signatures,
            type_table,
            global_path_types,
            constant_values,
            collection_infos,
            named_struct_field_types,
            foreach_bindings,
        )?;
        (lhs_value, rhs_value)
    } else if lhs.is_contextual_integer_expression() && rhs.is_contextual_integer_expression() {
        let contextual_lane = Some(expected_integer.unwrap_or(TYPE_ID_I32));
        validate_bitwise_literal_context(lhs, contextual_lane, op.spelling(), "lhs", type_table)?;
        validate_bitwise_literal_context(rhs, contextual_lane, op.spelling(), "rhs", type_table)?;
        let lhs_value = emit_contextual_bitwise_operand(
            builder,
            lhs,
            contextual_lane,
            values_by_name,
            runtime_call_refs,
            internal_calls,
            call_signatures,
            type_table,
            global_path_types,
            constant_values,
            collection_infos,
            named_struct_field_types,
            foreach_bindings,
        )?;
        let rhs_value = emit_contextual_bitwise_operand(
            builder,
            rhs,
            contextual_lane,
            values_by_name,
            runtime_call_refs,
            internal_calls,
            call_signatures,
            type_table,
            global_path_types,
            constant_values,
            collection_infos,
            named_struct_field_types,
            foreach_bindings,
        )?;
        (lhs_value, rhs_value)
    } else if lhs.is_contextual_integer_expression() {
        let rhs_value = emit_contextual_bitwise_operand(
            builder,
            rhs,
            None,
            values_by_name,
            runtime_call_refs,
            internal_calls,
            call_signatures,
            type_table,
            global_path_types,
            constant_values,
            collection_infos,
            named_struct_field_types,
            foreach_bindings,
        )?;
        let lhs_expected = type_table
            .integer_width_bits(rhs_value.type_id)
            .is_some()
            .then_some(rhs_value.type_id);
        validate_bitwise_literal_context(lhs, lhs_expected, op.spelling(), "lhs", type_table)?;
        let lhs_value = emit_contextual_bitwise_operand(
            builder,
            lhs,
            lhs_expected,
            values_by_name,
            runtime_call_refs,
            internal_calls,
            call_signatures,
            type_table,
            global_path_types,
            constant_values,
            collection_infos,
            named_struct_field_types,
            foreach_bindings,
        )?;
        (lhs_value, rhs_value)
    } else {
        let lhs_value = emit_contextual_bitwise_operand(
            builder,
            lhs,
            None,
            values_by_name,
            runtime_call_refs,
            internal_calls,
            call_signatures,
            type_table,
            global_path_types,
            constant_values,
            collection_infos,
            named_struct_field_types,
            foreach_bindings,
        )?;
        let rhs_expected = rhs
            .is_contextual_integer_expression()
            .then(|| {
                type_table
                    .integer_width_bits(lhs_value.type_id)
                    .is_some()
                    .then_some(lhs_value.type_id)
            })
            .flatten();
        validate_bitwise_literal_context(rhs, rhs_expected, op.spelling(), "rhs", type_table)?;
        let rhs_value = emit_contextual_bitwise_operand(
            builder,
            rhs,
            rhs_expected,
            values_by_name,
            runtime_call_refs,
            internal_calls,
            call_signatures,
            type_table,
            global_path_types,
            constant_values,
            collection_infos,
            named_struct_field_types,
            foreach_bindings,
        )?;
        (lhs_value, rhs_value)
    };

    let lhs_width = type_table
        .integer_width_bits(lhs_value.type_id)
        .ok_or_else(|| {
            format!(
                "'{}' requires an exact builtin integer lhs, found type {}",
                op.spelling(),
                lhs_value.type_id,
            )
        })?;
    if type_table.integer_width_bits(rhs_value.type_id).is_none() {
        return Err(format!(
            "'{}' requires an exact builtin integer rhs, found type {}",
            op.spelling(),
            rhs_value.type_id,
        ));
    }
    if !op.is_shift() && lhs_value.type_id != rhs_value.type_id {
        return Err(format!(
            "'{}' requires matching integer lanes, found {} and {}",
            op.spelling(),
            lhs_value.type_id,
            rhs_value.type_id,
        ));
    }
    let shift_count = if op.is_shift() {
        builder
            .ins()
            .band_imm(rhs_value.value, i64::from(lhs_width - 1))
    } else {
        rhs_value.value
    };
    let value = match op {
        ExprBinaryOp::BitAnd => builder.ins().band(lhs_value.value, rhs_value.value),
        ExprBinaryOp::BitXor => builder.ins().bxor(lhs_value.value, rhs_value.value),
        ExprBinaryOp::BitOr => builder.ins().bor(lhs_value.value, rhs_value.value),
        ExprBinaryOp::ShiftLeft => builder.ins().ishl(lhs_value.value, shift_count),
        ExprBinaryOp::ShiftRight
            if type_table
                .unsigned_integer_bits(lhs_value.type_id)
                .is_some() =>
        {
            builder.ins().ushr(lhs_value.value, shift_count)
        }
        ExprBinaryOp::ShiftRight => builder.ins().sshr(lhs_value.value, shift_count),
        ExprBinaryOp::Add
        | ExprBinaryOp::Subtract
        | ExprBinaryOp::Multiply
        | ExprBinaryOp::Divide
        | ExprBinaryOp::Remainder => {
            unreachable!("integer bitwise lowering received an arithmetic operator")
        }
    };
    Ok(ValueBinding {
        value: normalize_unsigned_value(builder, value, lhs_value.type_id, type_table),
        type_id: lhs_value.type_id,
    })
}

fn nested_fixed_lane_info(
    collection_info: &ForeachCollectionInfo,
    suffix: &str,
    type_table: &TypeTable,
) -> Result<(ForeachCollectionInfo, TypeId, i32), String> {
    let field_type = resolve_collection_value_type(collection_info, suffix)?;
    let (element_type, inner_len) = fixed_array_lane_type_and_len(type_table, field_type)
        .ok_or_else(|| {
            format!(
                "nested indexed collection field '{}.{}' must be a fixed array",
                collection_info.element_shape, suffix
            )
        })?;
    let flattened_len = collection_info
        .len
        .checked_mul(inner_len)
        .ok_or_else(|| "nested fixed-array lane capacity overflow".to_string())?;
    let mut flattened = collection_info.clone();
    flattened.len = flattened_len;
    flattened
        .field_types
        .insert(suffix.to_string(), element_type);
    Ok((flattened, element_type, inner_len))
}

#[allow(clippy::too_many_arguments)]
fn emit_nested_index_offset(
    builder: &mut FunctionBuilder<'_>,
    outer_index: &SimpleExpr,
    inner_index: &SimpleExpr,
    outer_len: i32,
    inner_len: i32,
    collection_path: &str,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<ValueBinding, String> {
    let outer = emit_simple_expression(
        builder,
        outer_index,
        Some(TYPE_ID_I32),
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    let outer = normalize_index_binding(outer, type_table)?;
    let outer_limit = builder.ins().iconst(types::I32, i64::from(outer_len));
    emit_array_bounds_trap(builder, outer.value, outer_limit, true);

    let inner = emit_simple_expression(
        builder,
        inner_index,
        Some(TYPE_ID_I32),
        values_by_name,
        runtime_call_refs,
        internal_calls,
        call_signatures,
        type_table,
        global_path_types,
        constant_values,
        collection_infos,
        named_struct_field_types,
        foreach_bindings,
    )?;
    let inner = normalize_index_binding(inner, type_table)?;
    let inner_limit = builder.ins().iconst(types::I32, i64::from(inner_len));
    emit_array_bounds_trap(builder, inner.value, inner_limit, true);

    let flat = builder.ins().imul_imm(outer.value, i64::from(inner_len));
    let flat = builder.ins().iadd(flat, inner.value);
    let _ = collection_path;
    Ok(ValueBinding {
        value: flat,
        type_id: TYPE_ID_I32,
    })
}

pub(crate) fn coerce_numeric_operands_to_f32(
    builder: &mut FunctionBuilder<'_>,
    lhs: ValueBinding,
    rhs: ValueBinding,
    op: &str,
    type_table: &TypeTable,
) -> Result<(Value, Value), String> {
    let lhs_value = if lhs.type_id == TYPE_ID_F32 {
        lhs.value
    } else if is_i32_numeric_type(lhs.type_id, type_table) {
        if type_table.unsigned_integer_bits(lhs.type_id).is_some() {
            builder.ins().fcvt_from_uint(types::F32, lhs.value)
        } else {
            builder.ins().fcvt_from_sint(types::F32, lhs.value)
        }
    } else {
        return Err(format!(
            "unsupported lhs type {} for '{}' expression",
            lhs.type_id, op
        ));
    };
    let rhs_value = if rhs.type_id == TYPE_ID_F32 {
        rhs.value
    } else if is_i32_numeric_type(rhs.type_id, type_table) {
        if type_table.unsigned_integer_bits(rhs.type_id).is_some() {
            builder.ins().fcvt_from_uint(types::F32, rhs.value)
        } else {
            builder.ins().fcvt_from_sint(types::F32, rhs.value)
        }
    } else {
        return Err(format!(
            "unsupported rhs type {} for '{}' expression",
            rhs.type_id, op
        ));
    };
    Ok((lhs_value, rhs_value))
}

pub(crate) fn coerce_numeric_operands_to_f64(
    builder: &mut FunctionBuilder<'_>,
    lhs: ValueBinding,
    rhs: ValueBinding,
    op: &str,
    type_table: &TypeTable,
) -> Result<(Value, Value), String> {
    let lhs_value = if lhs.type_id == TYPE_ID_F64 {
        lhs.value
    } else if lhs.type_id == TYPE_ID_F32 {
        builder.ins().fpromote(types::F64, lhs.value)
    } else if is_i32_numeric_type(lhs.type_id, type_table) {
        if type_table.unsigned_integer_bits(lhs.type_id).is_some() {
            builder.ins().fcvt_from_uint(types::F64, lhs.value)
        } else {
            builder.ins().fcvt_from_sint(types::F64, lhs.value)
        }
    } else {
        return Err(format!(
            "unsupported lhs type {} for '{}' expression",
            lhs.type_id, op
        ));
    };
    let rhs_value = if rhs.type_id == TYPE_ID_F64 {
        rhs.value
    } else if rhs.type_id == TYPE_ID_F32 {
        builder.ins().fpromote(types::F64, rhs.value)
    } else if is_i32_numeric_type(rhs.type_id, type_table) {
        if type_table.unsigned_integer_bits(rhs.type_id).is_some() {
            builder.ins().fcvt_from_uint(types::F64, rhs.value)
        } else {
            builder.ins().fcvt_from_sint(types::F64, rhs.value)
        }
    } else {
        return Err(format!(
            "unsupported rhs type {} for '{}' expression",
            rhs.type_id, op
        ));
    };
    Ok((lhs_value, rhs_value))
}

pub(crate) fn emit_constant_value(
    builder: &mut FunctionBuilder<'_>,
    constant: &ConstantValue,
) -> Result<ValueBinding, String> {
    match constant {
        ConstantValue::I32 { value, type_id } => Ok(ValueBinding {
            value: builder.ins().iconst(types::I32, i64::from(*value)),
            type_id: *type_id,
        }),
        ConstantValue::F32(value) => Ok(ValueBinding {
            value: builder.ins().f32const(Ieee32::with_float(*value)),
            type_id: TYPE_ID_F32,
        }),
        ConstantValue::F64(value) => Ok(ValueBinding {
            value: builder.ins().f64const(Ieee64::with_float(*value)),
            type_id: TYPE_ID_F64,
        }),
        ConstantValue::Bool(value) => Ok(ValueBinding {
            value: builder
                .ins()
                .iconst(types::I32, if *value { 1_i64 } else { 0_i64 }),
            type_id: TYPE_ID_BOOL,
        }),
        ConstantValue::String { value, type_id } => {
            let literal_id = hash_string_literal(value);
            stasis_dynload::upsert_jit_string_literal(literal_id, value);
            Ok(ValueBinding {
                value: builder.ins().iconst(types::I32, i64::from(literal_id)),
                type_id: *type_id,
            })
        }
        ConstantValue::AssetPaths { .. } => {
            Err("AssetPaths has no runtime value; use count() or path(index)".to_string())
        }
    }
}

fn resolved_constant_value(
    id: &CompileTimeValueId,
    type_id: TypeId,
    value: &ResolvedConstantValue,
    type_table: &TypeTable,
) -> Result<ConstantValue, String> {
    match value {
        ResolvedConstantValue::Scalar {
            bits,
            nominal_origin,
        } => {
            if type_id == TYPE_ID_BOOL {
                match *bits {
                    0 => Ok(ConstantValue::Bool(false)),
                    1 => Ok(ConstantValue::Bool(true)),
                    _ => Err(format!("resolved bool constant has invalid bits {bits}")),
                }
            } else if type_id == TYPE_ID_F32 {
                Ok(ConstantValue::F32(f32::from_bits(*bits as u32)))
            } else if type_id == TYPE_ID_F64 {
                Ok(ConstantValue::F64(f64::from_bits(*bits)))
            } else if type_id == TYPE_ID_I32 {
                Ok(ConstantValue::I32 {
                    value: *bits as u32 as i32,
                    type_id,
                })
            } else if let Some(width) = type_table.unsigned_integer_bits(type_id) {
                let value = match width {
                    8 => *bits as u8 as i32,
                    16 => *bits as u16 as i32,
                    32 => *bits as u32 as i32,
                    _ => {
                        return Err(format!(
                            "resolved constant uses unsupported unsigned width u{width}"
                        ));
                    }
                };
                Ok(ConstantValue::I32 { value, type_id })
            } else if nominal_origin.is_some()
                && type_table
                    .type_info(type_id)
                    .is_some_and(|info| info.category == TypeCategory::Named)
            {
                Ok(ConstantValue::I32 {
                    value: *bits as u32 as i32,
                    type_id,
                })
            } else {
                let type_description = type_table
                    .type_info(type_id)
                    .map(|info| format!("{} ({:?})", info.name, info.category))
                    .unwrap_or_else(|| "unknown type".to_string());
                let origin_description = nominal_origin
                    .as_ref()
                    .map(|origin| format!("{}.{}", origin.path, origin.name))
                    .unwrap_or_else(|| "none".to_string());
                Err(format!(
                    "resolved constant {id:?} has unsupported scalar type id {type_id} ({type_description}; nominal origin: {origin_description})"
                ))
            }
        }
        ResolvedConstantValue::AssetPaths(_) => Err(format!(
            "AssetPaths constant {id:?} has no runtime value; use count() or path(index)"
        )),
        ResolvedConstantValue::String(value) => {
            let info = type_table
                .type_info(type_id)
                .ok_or_else(|| format!("resolved string constant has unknown type id {type_id}"))?;
            if !matches!(
                info.category,
                TypeCategory::AsciiFixed
                    | TypeCategory::AsciiView
                    | TypeCategory::Utf8Fixed
                    | TypeCategory::Utf8View
            ) {
                return Err(format!(
                    "resolved string constant has unsupported type '{}'",
                    info.name
                ));
            }
            if matches!(
                info.category,
                TypeCategory::AsciiFixed | TypeCategory::AsciiView
            ) && !value.is_ascii()
            {
                return Err("non-ASCII string constant cannot initialize an ASCII buffer".into());
            }
            Ok(ConstantValue::String {
                value: value.clone(),
                type_id,
            })
        }
    }
}

pub(crate) fn resolve_foreach_binding_for_path<'a>(
    path: &str,
    foreach_bindings: &'a ForeachBindingMap,
) -> Option<(&'a ForeachBinding, String)> {
    let mut segments = path.splitn(2, '.');
    let alias = segments.next()?;
    let suffix = segments.next().unwrap_or("").to_string();
    let binding = foreach_bindings.get(alias)?;
    Some((binding, suffix))
}

fn is_cacheable_foreach_field_type(type_id: TypeId, type_table: &TypeTable) -> bool {
    type_id == TYPE_ID_BOOL
        || type_id == TYPE_ID_F32
        || type_id == TYPE_ID_F64
        || is_i32_abi_compatible_type(type_id, type_table)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ForeachFieldAccess {
    Read,
    Set,
}

#[derive(Default)]
struct ForeachFieldAccesses {
    first: Option<(ForeachFieldAccess, bool)>,
    reads: usize,
}

struct ForeachCacheScanner<'a> {
    item_name: &'a str,
    index_name: Option<&'a str>,
    collection_path: &'a str,
    fields: &'a BTreeMap<String, TypeId>,
    global_paths: &'a GlobalPathTypeMap,
    type_table: &'a TypeTable,
    named_struct_fields: &'a NamedStructFieldTypeMap,
    accesses: BTreeMap<String, ForeachFieldAccesses>,
}

impl ForeachCacheScanner<'_> {
    fn record(&mut self, field: &str, access: ForeachFieldAccess, dominates: bool) {
        let use_info = self.accesses.entry(field.to_string()).or_default();
        use_info.first.get_or_insert((access, dominates));
        if access == ForeachFieldAccess::Read {
            use_info.reads += 1;
        }
    }

    fn expression(
        &mut self,
        expression: &SimpleExpr,
        dominates: bool,
        locals: &BTreeMap<String, Option<TypeId>>,
    ) -> bool {
        match expression {
            SimpleExpr::Unary { operand, .. } => self.expression(operand, dominates, locals),
            SimpleExpr::Identifier(name) => {
                if name == self.item_name {
                    return false;
                }
                if let Some(field) = name.strip_prefix(&format!("{}.", self.item_name)) {
                    if self.fields.get(field).is_some_and(|type_id| {
                        is_cacheable_foreach_field_type(*type_id, self.type_table)
                    }) {
                        self.record(field, ForeachFieldAccess::Read, dominates);
                        return true;
                    }
                    return false;
                }
                if name.contains('.') || self.global_paths.contains_key(name) {
                    return false;
                }
                locals.get(name).is_some_and(|type_id| {
                    type_id.is_none_or(|type_id| {
                        !self.named_struct_fields.contains_key(&type_id)
                            && !is_collection_handle_type(type_id, self.type_table)
                    })
                })
            }
            SimpleExpr::Condition(condition) => self.condition(condition, dominates, locals),
            SimpleExpr::Binary { lhs, rhs, .. } => {
                self.expression(lhs, dominates, locals) && self.expression(rhs, dominates, locals)
            }
            SimpleExpr::DefaultValue(type_id) => {
                !self.named_struct_fields.contains_key(type_id)
                    && !is_collection_handle_type(*type_id, self.type_table)
            }
            SimpleExpr::IndexedPath { .. } | SimpleExpr::Call { .. } => false,
            SimpleExpr::Int(_)
            | SimpleExpr::Float(_)
            | SimpleExpr::Bool(_)
            | SimpleExpr::StringLiteral(_)
            | SimpleExpr::ResolvedConstant { .. } => true,
        }
    }

    fn condition(
        &mut self,
        condition: &SimpleCondition,
        dominates: bool,
        locals: &BTreeMap<String, Option<TypeId>>,
    ) -> bool {
        match condition {
            SimpleCondition::Comparison { lhs, rhs, .. } => {
                self.expression(lhs, dominates, locals) && self.expression(rhs, dominates, locals)
            }
            SimpleCondition::Expr(expression) => self.expression(expression, dominates, locals),
            SimpleCondition::Not(inner) => self.condition(inner, dominates, locals),
            SimpleCondition::And(lhs, rhs) | SimpleCondition::Or(lhs, rhs) => {
                self.condition(lhs, dominates, locals) && self.condition(rhs, false, locals)
            }
        }
    }

    fn local_target_is_safe(&self, name: &str, locals: &BTreeMap<String, Option<TypeId>>) -> bool {
        name != self.item_name
            && Some(name) != self.index_name
            && name != self.collection_path
            && !self.global_paths.contains_key(name)
            && locals.get(name).is_some_and(|type_id| {
                type_id.is_none_or(|type_id| {
                    !self.named_struct_fields.contains_key(&type_id)
                        && !is_collection_handle_type(type_id, self.type_table)
                })
            })
    }

    fn item_field_target(&self, name: &str) -> Option<String> {
        let field = name.strip_prefix(&format!("{}.", self.item_name))?;
        self.fields
            .get(field)
            .copied()
            .filter(|type_id| is_cacheable_foreach_field_type(*type_id, self.type_table))
            .map(|_| field.to_string())
    }

    fn target(
        &mut self,
        target: &AssignTarget,
        op: AssignOp,
        dominates: bool,
        locals: &BTreeMap<String, Option<TypeId>>,
    ) -> bool {
        let path = match target {
            AssignTarget::Local(name) | AssignTarget::GlobalPath(name) => name,
            AssignTarget::IndexedPath { .. } => return false,
        };
        if let Some(field) = self.item_field_target(path) {
            self.record(
                &field,
                if op == AssignOp::Set {
                    ForeachFieldAccess::Set
                } else {
                    ForeachFieldAccess::Read
                },
                dominates,
            );
            return true;
        }
        matches!(target, AssignTarget::Local(_)) && self.local_target_is_safe(path, locals)
    }

    fn statement(
        &mut self,
        statement: &SimpleStmt,
        dominates: bool,
        locals: &mut BTreeMap<String, Option<TypeId>>,
    ) -> bool {
        match statement {
            SimpleStmt::Noop | SimpleStmt::Continue | SimpleStmt::ReturnVoid => true,
            SimpleStmt::Let {
                name,
                type_id,
                expression,
            } => {
                if name == self.item_name
                    || Some(name.as_str()) == self.index_name
                    || name == self.collection_path
                    || self.global_paths.contains_key(name)
                    || type_id.is_some_and(|type_id| {
                        self.named_struct_fields.contains_key(&type_id)
                            || is_collection_handle_type(type_id, self.type_table)
                    })
                    || !self.expression(expression, dominates, locals)
                {
                    return false;
                }
                locals.insert(name.clone(), *type_id);
                true
            }
            SimpleStmt::Assign {
                target,
                op,
                expression,
            } => {
                self.expression(expression, dominates, locals)
                    && self.target(target, *op, dominates, locals)
            }
            SimpleStmt::Convert { target, source, .. } => {
                self.expression(source, dominates, locals)
                    && matches!(target, AssignTarget::Local(name) if self.local_target_is_safe(name, locals))
            }
            SimpleStmt::If {
                condition,
                then_statements,
                else_statements,
            } => {
                if !self.condition(condition, dominates, locals) {
                    return false;
                }
                let mut then_locals = locals.clone();
                if !self.statements(then_statements, false, &mut then_locals) {
                    return false;
                }
                let mut else_locals = locals.clone();
                else_statements
                    .as_ref()
                    .is_none_or(|statements| self.statements(statements, false, &mut else_locals))
            }
            SimpleStmt::For {
                init,
                condition,
                step,
                body_statements,
            } => {
                let mut loop_locals = locals.clone();
                self.statement(init, false, &mut loop_locals)
                    && self.condition(condition, false, &loop_locals)
                    && self.statement(step, false, &mut loop_locals)
                    && self.statements(body_statements, false, &mut loop_locals)
            }
            SimpleStmt::Foreach { .. } => false,
            SimpleStmt::Expr(expression) | SimpleStmt::Return(expression) => {
                self.expression(expression, dominates, locals)
            }
        }
    }

    fn statements(
        &mut self,
        statements: &[SimpleStmt],
        dominates: bool,
        locals: &mut BTreeMap<String, Option<TypeId>>,
    ) -> bool {
        statements
            .iter()
            .all(|statement| self.statement(statement, dominates, locals))
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_safe_foreach_field_reads(
    statements: &[SimpleStmt],
    item_name: &str,
    index_name: Option<&str>,
    collection_path: &str,
    field_types: &BTreeMap<String, TypeId>,
    values_by_name: &BTreeMap<String, LocalBinding>,
    global_path_types: &GlobalPathTypeMap,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> Option<BTreeSet<String>> {
    let mut scanner = ForeachCacheScanner {
        item_name,
        index_name,
        collection_path,
        fields: field_types,
        global_paths: global_path_types,
        type_table,
        named_struct_fields: named_struct_field_types,
        accesses: BTreeMap::new(),
    };
    let mut locals: BTreeMap<_, _> = values_by_name
        .iter()
        .filter(|(_, binding)| {
            binding.struct_view.is_none()
                && binding.owned_fixed.is_none()
                && !named_struct_field_types.contains_key(&binding.type_id)
                && !is_collection_handle_type(binding.type_id, type_table)
        })
        .map(|(name, binding)| (name.clone(), Some(binding.type_id)))
        .collect();
    if !scanner.statements(statements, true, &mut locals) {
        return None;
    }
    Some(
        scanner
            .accesses
            .into_iter()
            .filter_map(|(field, uses)| {
                let (first_access, dominates) = uses.first?;
                let worthwhile =
                    uses.reads >= 2 || (first_access == ForeachFieldAccess::Set && uses.reads >= 1);
                (dominates && worthwhile).then_some(field)
            })
            .collect(),
    )
}

pub(crate) fn build_local_foreach_collection_info(
    collection_path: &str,
    collection_type: TypeId,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> Result<ForeachCollectionInfo, String> {
    let len = type_table
        .fixed_collection_len(collection_type)
        .ok_or_else(|| {
            format!(
                "local foreach collection '{}' requires fixed-length array type",
                collection_path
            )
        })?;
    let element_type = type_table
        .indexed_element_type_id(collection_type)
        .ok_or_else(|| {
            format!(
                "local foreach collection '{}' has unsupported type {}",
                collection_path, collection_type
            )
        })?;
    if let Some(field_types) = named_struct_field_types.get(&element_type) {
        return Ok(ForeachCollectionInfo {
            len,
            element_type: None,
            field_types: field_types.clone(),
            element_shape: type_table
                .type_info(element_type)
                .map_or_else(|| format!("type#{element_type}"), |info| info.name.clone()),
            fully_migratable: true,
        });
    }
    Ok(ForeachCollectionInfo {
        len,
        element_type: Some(element_type),
        field_types: BTreeMap::new(),
        element_shape: type_table
            .type_info(element_type)
            .map_or_else(|| format!("type#{element_type}"), |info| info.name.clone()),
        fully_migratable: true,
    })
}

pub(crate) fn emit_foreach_binding_load(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    binding: &ForeachBinding,
    suffix: &str,
) -> Result<ValueBinding, String> {
    let resolved = resolve_foreach_binding_value_type(binding, suffix)?;
    if let Some(variable) = binding.cached_field_vars.get(suffix).copied() {
        if binding.initialized_cached_fields.borrow().contains(suffix) {
            return Ok(ValueBinding {
                value: builder.use_var(variable),
                type_id: resolved,
            });
        }
        let loaded = emit_foreach_binding_load_uncached(
            builder,
            runtime_call_refs,
            type_table,
            binding,
            suffix,
        )?;
        let value = normalize_unsigned_value(builder, loaded.value, resolved, type_table);
        builder.def_var(variable, value);
        binding
            .initialized_cached_fields
            .borrow_mut()
            .insert(suffix.to_string());
        return Ok(ValueBinding {
            value: builder.use_var(variable),
            type_id: resolved,
        });
    }
    emit_foreach_binding_load_uncached(builder, runtime_call_refs, type_table, binding, suffix)
}

fn emit_foreach_binding_load_uncached(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    binding: &ForeachBinding,
    suffix: &str,
) -> Result<ValueBinding, String> {
    let resolved = resolve_foreach_binding_value_type(binding, suffix)?;
    let index_value = builder.use_var(binding.index_var);
    if is_u8_lane(type_table, resolved) {
        if let Some(base_ptr) = binding.u8_array_base_ptrs.get(suffix).copied() {
            let index_i64 = builder.ins().uextend(types::I64, index_value);
            let address = builder.ins().iadd(base_ptr, index_i64);
            let byte = builder.ins().load(types::I8, MemFlags::new(), address, 0);
            return Ok(ValueBinding {
                value: builder.ins().uextend(types::I32, byte),
                type_id: resolved,
            });
        }
    }
    if resolved == TYPE_ID_U16 {
        if let Some(base_ptr) = binding.u16_array_base_ptrs.get(suffix).copied() {
            let index_i64 = builder.ins().uextend(types::I64, index_value);
            let byte_offset = builder.ins().ishl_imm(index_i64, 1);
            let address = builder.ins().iadd(base_ptr, byte_offset);
            let word = builder.ins().load(types::I16, MemFlags::new(), address, 0);
            return Ok(ValueBinding {
                value: builder.ins().uextend(types::I32, word),
                type_id: resolved,
            });
        }
    }
    if is_i32_abi_compatible_type(resolved, type_table) {
        if let Some(base_ptr) = binding.i32_array_base_ptrs.get(suffix).copied() {
            let index_i64 = builder.ins().uextend(types::I64, index_value);
            let byte_offset = builder.ins().ishl_imm(index_i64, 2);
            let addr = builder.ins().iadd(base_ptr, byte_offset);
            let value = builder.ins().load(types::I32, MemFlags::new(), addr, 0);
            return Ok(ValueBinding {
                value,
                type_id: resolved,
            });
        }

        let field_hash = hash_foreach_field_suffix(suffix);
        let collection_hash =
            emit_foreach_collection_handle_value(builder, binding.collection_handle);
        let field_hash_value = builder.ins().iconst(types::I32, i64::from(field_hash));
        let call = builder.ins().call(
            runtime_call_refs.global_i32_array_load,
            &[collection_hash, field_hash_value, index_value],
        );
        return Ok(ValueBinding {
            value: builder.inst_results(call)[0],
            type_id: resolved,
        });
    }
    if resolved == TYPE_ID_F32 {
        if let Some(base_ptr) = binding.f32_array_base_ptrs.get(suffix).copied() {
            let index_i64 = builder.ins().uextend(types::I64, index_value);
            let byte_offset = builder.ins().ishl_imm(index_i64, 2);
            let addr = builder.ins().iadd(base_ptr, byte_offset);
            let value = builder.ins().load(types::F32, MemFlags::new(), addr, 0);
            return Ok(ValueBinding {
                value,
                type_id: TYPE_ID_F32,
            });
        }

        let field_hash = hash_foreach_field_suffix(suffix);
        let collection_hash =
            emit_foreach_collection_handle_value(builder, binding.collection_handle);
        let field_hash_value = builder.ins().iconst(types::I32, i64::from(field_hash));
        let call = builder.ins().call(
            runtime_call_refs.global_f32_array_load,
            &[collection_hash, field_hash_value, index_value],
        );
        return Ok(ValueBinding {
            value: builder.inst_results(call)[0],
            type_id: TYPE_ID_F32,
        });
    }
    if resolved == TYPE_ID_F64 {
        if let Some(base_ptr) = binding.f64_array_base_ptrs.get(suffix).copied() {
            let index_i64 = builder.ins().uextend(types::I64, index_value);
            let byte_offset = builder.ins().ishl_imm(index_i64, 3);
            let addr = builder.ins().iadd(base_ptr, byte_offset);
            let value = builder.ins().load(types::F64, MemFlags::new(), addr, 0);
            return Ok(ValueBinding {
                value,
                type_id: TYPE_ID_F64,
            });
        }

        let field_hash = hash_foreach_field_suffix(suffix);
        let collection_hash =
            emit_foreach_collection_handle_value(builder, binding.collection_handle);
        let field_hash_value = builder.ins().iconst(types::I32, i64::from(field_hash));
        let call = builder.ins().call(
            runtime_call_refs.global_f64_array_load,
            &[collection_hash, field_hash_value, index_value],
        );
        return Ok(ValueBinding {
            value: builder.inst_results(call)[0],
            type_id: TYPE_ID_F64,
        });
    }
    Err(format!(
        "unsupported foreach binding load type {} for suffix '{}'",
        resolved, suffix
    ))
}

fn update_foreach_cached_field(
    builder: &mut FunctionBuilder<'_>,
    type_table: &TypeTable,
    binding: &ForeachBinding,
    suffix: &str,
    type_id: TypeId,
    value: Value,
) {
    if let Some(variable) = binding.cached_field_vars.get(suffix).copied() {
        let value = normalize_unsigned_value(builder, value, type_id, type_table);
        builder.def_var(variable, value);
        binding
            .initialized_cached_fields
            .borrow_mut()
            .insert(suffix.to_string());
    }
}

pub(crate) fn emit_foreach_binding_assignment(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    binding: &ForeachBinding,
    suffix: &str,
    op: AssignOp,
    rhs: ValueBinding,
) -> Result<(), String> {
    let path_type = resolve_foreach_binding_value_type(binding, suffix)?;
    if !are_assignment_types_compatible(path_type, rhs.type_id, type_table) {
        return Err(format!(
            "assignment type mismatch for foreach binding '{}': target type {}, expression type {}",
            suffix, path_type, rhs.type_id
        ));
    }
    let field_hash = hash_foreach_field_suffix(suffix);
    let collection_hash = emit_foreach_collection_handle_value(builder, binding.collection_handle);
    let field_hash_value = builder.ins().iconst(types::I32, i64::from(field_hash));
    let index_value = builder.use_var(binding.index_var);

    if is_i32_scalar_lane_type(path_type, type_table) {
        let lhs = if op == AssignOp::Set {
            None
        } else {
            Some(
                emit_foreach_binding_load(builder, runtime_call_refs, type_table, binding, suffix)?
                    .value,
            )
        };
        let value =
            emit_integer_assignment_value(builder, lhs, rhs.value, op, type_table, path_type);
        if let Some(base_ptr) = binding.u8_array_base_ptrs.get(suffix).copied() {
            let index_i64 = builder.ins().uextend(types::I64, index_value);
            let addr = builder.ins().iadd(base_ptr, index_i64);
            let byte = builder.ins().ireduce(types::I8, value);
            builder.ins().store(MemFlags::new(), byte, addr, 0);
        } else if let Some(base_ptr) = binding.u16_array_base_ptrs.get(suffix).copied() {
            let index_i64 = builder.ins().uextend(types::I64, index_value);
            let byte_offset = builder.ins().ishl_imm(index_i64, 1);
            let addr = builder.ins().iadd(base_ptr, byte_offset);
            let word = builder.ins().ireduce(types::I16, value);
            builder.ins().store(MemFlags::new(), word, addr, 0);
        } else if let Some(base_ptr) = binding.i32_array_base_ptrs.get(suffix).copied() {
            let index_i64 = builder.ins().uextend(types::I64, index_value);
            let byte_offset = builder.ins().ishl_imm(index_i64, 2);
            let addr = builder.ins().iadd(base_ptr, byte_offset);
            builder.ins().store(MemFlags::new(), value, addr, 0);
        } else {
            builder.ins().call(
                runtime_call_refs.global_i32_array_store,
                &[collection_hash, field_hash_value, index_value, value],
            );
        }
        update_foreach_cached_field(builder, type_table, binding, suffix, path_type, value);
        return Ok(());
    }
    if path_type == TYPE_ID_BOOL {
        if op != AssignOp::Set {
            return Err(format!(
                "bool foreach binding '{}' only supports '=' assignment",
                suffix
            ));
        }
        if let Some(base_ptr) = binding.i32_array_base_ptrs.get(suffix).copied() {
            let index_i64 = builder.ins().uextend(types::I64, index_value);
            let byte_offset = builder.ins().ishl_imm(index_i64, 2);
            let addr = builder.ins().iadd(base_ptr, byte_offset);
            builder.ins().store(MemFlags::new(), rhs.value, addr, 0);
        } else {
            builder.ins().call(
                runtime_call_refs.global_i32_array_store,
                &[collection_hash, field_hash_value, index_value, rhs.value],
            );
        }
        update_foreach_cached_field(builder, type_table, binding, suffix, path_type, rhs.value);
        return Ok(());
    }
    if path_type == TYPE_ID_F32 {
        let value = match op {
            AssignOp::Set => rhs.value,
            AssignOp::Add => {
                let lhs = emit_foreach_binding_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    binding,
                    suffix,
                )?
                .value;
                builder.ins().fadd(lhs, rhs.value)
            }
            AssignOp::Sub => {
                let lhs = emit_foreach_binding_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    binding,
                    suffix,
                )?
                .value;
                builder.ins().fsub(lhs, rhs.value)
            }
            AssignOp::Mul => {
                let lhs = emit_foreach_binding_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    binding,
                    suffix,
                )?
                .value;
                builder.ins().fmul(lhs, rhs.value)
            }
            AssignOp::Div => {
                let lhs = emit_foreach_binding_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    binding,
                    suffix,
                )?
                .value;
                builder.ins().fdiv(lhs, rhs.value)
            }
            AssignOp::Mod => {
                return Err(format!(
                    "'%=' is unsupported for f32 foreach binding '{}'",
                    suffix
                ))
            }
        };
        if let Some(base_ptr) = binding.f32_array_base_ptrs.get(suffix).copied() {
            let index_i64 = builder.ins().uextend(types::I64, index_value);
            let byte_offset = builder.ins().ishl_imm(index_i64, 2);
            let addr = builder.ins().iadd(base_ptr, byte_offset);
            builder.ins().store(MemFlags::new(), value, addr, 0);
        } else {
            builder.ins().call(
                runtime_call_refs.global_f32_array_store,
                &[collection_hash, field_hash_value, index_value, value],
            );
        }
        update_foreach_cached_field(builder, type_table, binding, suffix, path_type, value);
        return Ok(());
    }
    if path_type == TYPE_ID_F64 {
        let value = match op {
            AssignOp::Set => rhs.value,
            AssignOp::Add => {
                let lhs = emit_foreach_binding_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    binding,
                    suffix,
                )?
                .value;
                builder.ins().fadd(lhs, rhs.value)
            }
            AssignOp::Sub => {
                let lhs = emit_foreach_binding_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    binding,
                    suffix,
                )?
                .value;
                builder.ins().fsub(lhs, rhs.value)
            }
            AssignOp::Mul => {
                let lhs = emit_foreach_binding_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    binding,
                    suffix,
                )?
                .value;
                builder.ins().fmul(lhs, rhs.value)
            }
            AssignOp::Div => {
                let lhs = emit_foreach_binding_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    binding,
                    suffix,
                )?
                .value;
                builder.ins().fdiv(lhs, rhs.value)
            }
            AssignOp::Mod => {
                return Err(format!(
                    "'%=' is unsupported for f64 foreach binding '{}'",
                    suffix
                ))
            }
        };
        if let Some(base_ptr) = binding.f64_array_base_ptrs.get(suffix).copied() {
            let index_i64 = builder.ins().uextend(types::I64, index_value);
            let byte_offset = builder.ins().ishl_imm(index_i64, 3);
            let addr = builder.ins().iadd(base_ptr, byte_offset);
            builder.ins().store(MemFlags::new(), value, addr, 0);
        } else {
            builder.ins().call(
                runtime_call_refs.global_f64_array_store,
                &[collection_hash, field_hash_value, index_value, value],
            );
        }
        update_foreach_cached_field(builder, type_table, binding, suffix, path_type, value);
        return Ok(());
    }
    Err(format!(
        "unsupported foreach binding assignment type {} for suffix '{}'",
        path_type, suffix
    ))
}

pub(crate) fn resolve_foreach_binding_value_type(
    binding: &ForeachBinding,
    suffix: &str,
) -> Result<TypeId, String> {
    if suffix.is_empty() {
        if let Some(type_id) = binding.element_type {
            return Ok(type_id);
        }
        return Err("foreach binding requires field access for struct element".to_string());
    }
    binding
        .field_types
        .get(suffix)
        .copied()
        .ok_or_else(|| format!("unknown foreach field path '{}'", suffix))
}

pub(crate) fn hash_foreach_field_suffix(suffix: &str) -> i32 {
    if suffix.is_empty() {
        0
    } else {
        hash_global_path(suffix)
    }
}

/// Position of `suffix` among the struct type's sorted leaf fields: its entry in a
/// view descriptor.
pub(crate) fn view_field_entry(
    named_struct_field_types: &NamedStructFieldTypeMap,
    view_type: TypeId,
    suffix: &str,
) -> Result<usize, String> {
    named_struct_field_types
        .get(&view_type)
        .and_then(|fields| fields.keys().position(|leaf| leaf == suffix))
        .ok_or_else(|| format!("unknown struct view field '{suffix}' for type {view_type}"))
}

/// Bytes one value of a scalar field occupies in its storage lane.
pub(crate) fn view_field_width(field_type: TypeId, type_table: &TypeTable) -> Result<i64, String> {
    match type_table.unsigned_integer_bits(field_type) {
        Some(8) => Ok(1),
        Some(16) => Ok(2),
        _ if field_type == TYPE_ID_F64 => Ok(8),
        _ if field_type == TYPE_ID_F32 || is_i32_abi_compatible_type(field_type, type_table) => {
            Ok(4)
        }
        _ => Err(format!("unsupported struct view field type {field_type}")),
    }
}

/// Data pointer of descriptor entry `entry`: through the slot in JIT, directly in AOT.
fn emit_view_field_data(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    desc: Value,
    entry: usize,
) -> Result<Value, String> {
    let storage = runtime_call_refs
        .direct_storage
        .as_ref()
        .ok_or_else(|| "struct view access requires direct storage".to_string())?;
    let offset = i32::try_from(entry * 8).map_err(|_| "struct has too many fields".to_string())?;
    // Descriptors never change after they are built.
    let entry_value = builder.ins().load(
        types::I64,
        MemFlags::trusted().with_readonly(),
        desc,
        offset,
    );
    Ok(if storage.view_entries_are_slots {
        builder.ins().load(
            types::I64,
            MemFlags::trusted(),
            entry_value,
            stasis_dynload::JitStorageSlot::DATA_OFFSET,
        )
    } else {
        entry_value
    })
}

/// Address of the viewed element's `suffix` value, plus `inner` elements further
/// along the lane (field arrays). Checks the view's index unless it is proven.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_view_field_address(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    named_struct_field_types: &NamedStructFieldTypeMap,
    view_type: TypeId,
    binding: StructViewBinding,
    desc: Value,
    suffix: &str,
    width: i64,
    inner: Option<(Value, i64)>,
) -> Result<Value, String> {
    let entry = view_field_entry(named_struct_field_types, view_type, suffix)?;
    let data = emit_view_field_data(builder, runtime_call_refs, desc, entry)?;
    // A whole struct is a collection of one: index 0, so only elements add an offset.
    let element = if binding.storage_kind == StructViewStorageKind::Aos {
        None
    } else {
        let index = builder.use_var(binding.index_var);
        if !binding.bounds_proven {
            let len = builder.use_var(binding.len_var);
            emit_array_bounds_trap(builder, index, len, binding.len_non_negative);
        }
        Some(index)
    };
    let slots = match (element, inner) {
        (None, None) => return Ok(data),
        (Some(index), None) => builder.ins().sextend(types::I64, index),
        (None, Some((position, _))) => builder.ins().sextend(types::I64, position),
        (Some(index), Some((position, inner_len))) => {
            let index = builder.ins().sextend(types::I64, index);
            let position = builder.ins().sextend(types::I64, position);
            let row = builder.ins().imul_imm(index, inner_len);
            builder.ins().iadd(row, position)
        }
    };
    let offset = builder.ins().imul_imm(slots, width);
    Ok(builder.ins().iadd(data, offset))
}

/// Address of `field[position]` in the viewed element, for a fixed-array field.
/// Each element's array occupies one row of the field's lane.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_view_field_array_address(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    named_struct_field_types: &NamedStructFieldTypeMap,
    type_table: &TypeTable,
    view_type: TypeId,
    binding: StructViewBinding,
    desc: Value,
    field: &str,
    collection_type: TypeId,
    position: Value,
    suffix: &str,
) -> Result<(Value, TypeId), String> {
    if let Some(element_type) =
        struct_collection_element(collection_type, type_table, named_struct_field_types)
    {
        if binding.storage_kind != StructViewStorageKind::Aos {
            return Err(format!(
                "array-of-structs field '{field}' is only addressable through a whole-struct view"
            ));
        }
        let entry = view_field_entry(named_struct_field_types, view_type, field)?;
        let offset =
            i32::try_from(entry * 8).map_err(|_| "struct has too many fields".to_string())?;
        let child = builder.ins().load(
            types::I64,
            MemFlags::trusted().with_readonly(),
            desc,
            offset,
        );
        return emit_struct_collection_element_address(
            builder,
            runtime_call_refs,
            named_struct_field_types,
            type_table,
            element_type,
            child,
            position,
            suffix,
        );
    }
    if !suffix.is_empty() {
        return Err(format!(
            "struct elements of array field '{field}' are not addressable through a struct view ('{field}[...].{suffix}')"
        ));
    }
    let element_type = type_table
        .indexed_element_type_id(collection_type)
        .ok_or_else(|| format!("struct view field '{field}' is not an array"))?;
    let inner_len = type_table
        .fixed_collection_len(collection_type)
        .ok_or_else(|| format!("struct view array field '{field}' has no fixed length"))?;
    let width = view_field_width(element_type, type_table)?;
    let address = emit_view_field_address(
        builder,
        runtime_call_refs,
        named_struct_field_types,
        view_type,
        binding,
        desc,
        field,
        width,
        Some((position, i64::from(inner_len))),
    )?;
    Ok((address, element_type))
}

/// `*address op= rhs` for a scalar of `field_type`.
pub(crate) fn emit_assignment_at(
    builder: &mut FunctionBuilder<'_>,
    address: Value,
    field_type: TypeId,
    op: AssignOp,
    rhs: ValueBinding,
    type_table: &TypeTable,
    described: &str,
) -> Result<(), String> {
    if !are_assignment_types_compatible(field_type, rhs.type_id, type_table) {
        return Err(format!(
            "assignment type mismatch for '{}': target type {}, expression type {}",
            described, field_type, rhs.type_id
        ));
    }
    let float = field_type == TYPE_ID_F32 || field_type == TYPE_ID_F64;
    if float && op == AssignOp::Mod {
        return Err(format!(
            "'%=' is unsupported for floating-point '{described}'"
        ));
    }
    if field_type == TYPE_ID_BOOL && op != AssignOp::Set {
        return Err(format!(
            "bool assignment only supports '=' for '{described}'"
        ));
    }
    let lhs = if op == AssignOp::Set {
        None
    } else {
        Some(emit_load_at(builder, address, field_type, type_table)?)
    };
    let value = if float {
        let lhs = lhs.unwrap_or(rhs.value);
        match op {
            AssignOp::Set => rhs.value,
            AssignOp::Add => builder.ins().fadd(lhs, rhs.value),
            AssignOp::Sub => builder.ins().fsub(lhs, rhs.value),
            AssignOp::Mul => builder.ins().fmul(lhs, rhs.value),
            AssignOp::Div => builder.ins().fdiv(lhs, rhs.value),
            AssignOp::Mod => unreachable!("rejected above"),
        }
    } else {
        emit_integer_assignment_value(builder, lhs, rhs.value, op, type_table, field_type)
    };
    emit_store_at(builder, address, value, field_type, type_table);
    Ok(())
}

pub(crate) fn emit_load_at(
    builder: &mut FunctionBuilder<'_>,
    address: Value,
    field_type: TypeId,
    type_table: &TypeTable,
) -> Result<Value, String> {
    Ok(match type_table.unsigned_integer_bits(field_type) {
        Some(8) => {
            let byte = builder.ins().load(types::I8, MemFlags::new(), address, 0);
            builder.ins().uextend(types::I32, byte)
        }
        Some(16) => {
            let word = builder.ins().load(types::I16, MemFlags::new(), address, 0);
            builder.ins().uextend(types::I32, word)
        }
        _ => builder.ins().load(
            clif_type_for_type_id(field_type, type_table)?,
            MemFlags::new(),
            address,
            0,
        ),
    })
}

pub(crate) fn emit_store_at(
    builder: &mut FunctionBuilder<'_>,
    address: Value,
    value: Value,
    field_type: TypeId,
    type_table: &TypeTable,
) {
    let value = match type_table.unsigned_integer_bits(field_type) {
        Some(8) => builder.ins().ireduce(types::I8, value),
        Some(16) => builder.ins().ireduce(types::I16, value),
        _ => value,
    };
    builder.ins().store(MemFlags::new(), value, address, 0);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_struct_view_field_load(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
    view_type: TypeId,
    binding: StructViewBinding,
    desc: Value,
    suffix: &str,
    field_type: TypeId,
) -> Result<ValueBinding, String> {
    if is_collection_handle_type(field_type, type_table) {
        return Err(format!(
            "struct view field '{}' resolves to collection handle type {} which is unsupported in current jit path",
            suffix, field_type
        ));
    }
    let width = view_field_width(field_type, type_table).map_err(|_| {
        format!(
            "unsupported struct view field type {} for suffix '{}'",
            field_type, suffix
        )
    })?;
    let address = emit_view_field_address(
        builder,
        runtime_call_refs,
        named_struct_field_types,
        view_type,
        binding,
        desc,
        suffix,
        width,
        None,
    )?;
    Ok(ValueBinding {
        value: emit_load_at(builder, address, field_type, type_table)?,
        type_id: field_type,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_struct_view_field_assignment(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
    view_type: TypeId,
    binding: StructViewBinding,
    desc: Value,
    suffix: &str,
    field_type: TypeId,
    op: AssignOp,
    rhs: ValueBinding,
) -> Result<(), String> {
    if is_collection_handle_type(field_type, type_table) {
        return Err(format!(
            "struct view field '{}' resolves to collection handle type {} which is unsupported in current jit path",
            suffix, field_type
        ));
    }
    if !are_assignment_types_compatible(field_type, rhs.type_id, type_table) {
        return Err(format!(
            "assignment type mismatch for struct view field '{}': target type {}, expression type {}",
            suffix, field_type, rhs.type_id
        ));
    }
    if field_type == TYPE_ID_BOOL && op != AssignOp::Set {
        return Err(format!(
            "bool assignment only supports '=' in current jit path for struct view field '{}'",
            suffix
        ));
    }
    if op == AssignOp::Mod && (field_type == TYPE_ID_F32 || field_type == TYPE_ID_F64) {
        let name = if field_type == TYPE_ID_F32 {
            "f32"
        } else {
            "f64"
        };
        return Err(format!(
            "'%=' is unsupported for {name} struct view field '{}'",
            suffix
        ));
    }
    let width = view_field_width(field_type, type_table).map_err(|_| {
        format!(
            "unsupported struct view field type {} for suffix '{}'",
            field_type, suffix
        )
    })?;
    let address = emit_view_field_address(
        builder,
        runtime_call_refs,
        named_struct_field_types,
        view_type,
        binding,
        desc,
        suffix,
        width,
        None,
    )?;
    emit_assignment_at(builder, address, field_type, op, rhs, type_table, suffix)
}

pub(crate) fn emit_foreach_collection_handle_value(
    builder: &mut FunctionBuilder<'_>,
    handle: ForeachCollectionHandle,
) -> Value {
    match handle {
        ForeachCollectionHandle::PathHash(hash) => {
            builder.ins().iconst(types::I32, i64::from(hash))
        }
        ForeachCollectionHandle::LocalVar(var) => builder.use_var(var),
    }
}

pub(crate) fn resolve_collection_value_type(
    collection_info: &ForeachCollectionInfo,
    suffix: &str,
) -> Result<TypeId, String> {
    if suffix.is_empty() {
        if let Some(type_id) = collection_info.element_type {
            return Ok(type_id);
        }
        return Err(
            "indexed collection access requires field path for struct elements".to_string(),
        );
    }
    collection_info
        .field_types
        .get(suffix)
        .copied()
        .ok_or_else(|| format!("unknown indexed collection field path '{}'", suffix))
}

pub(crate) fn normalize_index_binding(
    index: ValueBinding,
    type_table: &TypeTable,
) -> Result<ValueBinding, String> {
    if is_i32_abi_compatible_type(index.type_id, type_table) {
        Ok(index)
    } else {
        let found = type_table
            .type_info(index.type_id)
            .map_or_else(|| index.type_id.to_string(), |info| info.name.clone());
        Err(format!(
            "indexed collection access requires i32 index, found type {found}"
        ))
    }
}

pub(crate) fn resolve_local_collection_value_type(
    collection_type: TypeId,
    suffix: &str,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
) -> Result<TypeId, String> {
    let element_type = type_table
        .indexed_element_type_id(collection_type)
        .ok_or_else(|| {
            format!(
                "local indexed collection access is unsupported for type {}",
                collection_type
            )
        })?;
    if suffix.is_empty() {
        if named_struct_field_types.contains_key(&element_type) {
            return Err(
                "local indexed collection access requires field path for struct elements"
                    .to_string(),
            );
        }
        return Ok(element_type);
    }
    let Some(field_types) = named_struct_field_types.get(&element_type) else {
        return Err(format!(
            "local indexed collection access does not support field path '{}'",
            suffix
        ));
    };
    let field_type = field_types
        .get(suffix)
        .copied()
        .ok_or_else(|| format!("unknown local indexed collection field path '{}'", suffix))?;
    if named_struct_field_types.contains_key(&field_type)
        || type_table.indexed_element_type_id(field_type).is_some()
    {
        return Err(format!(
            "local indexed collection field path '{}' resolves to unsupported non-scalar type {}",
            suffix, field_type
        ));
    }
    Ok(field_type)
}

pub(crate) fn emit_local_indexed_collection_load(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
    collection_name: &str,
    collection_binding: LocalBinding,
    suffix: &str,
    index_binding: ValueBinding,
) -> Result<ValueBinding, String> {
    if let Some(owned) = collection_binding.owned_fixed {
        if !suffix.is_empty() {
            return Err(format!(
                "local fixed array '{collection_name}' does not support element field path '{suffix}'"
            ));
        }
        let index_binding = normalize_index_binding(index_binding, type_table)?;
        let address = emit_owned_fixed_array_address(builder, owned, index_binding.value);
        let lane_type = clif_type_for_type_id(owned.element_type, type_table)?;
        let value = builder.ins().load(lane_type, MemFlags::new(), address, 0);
        return Ok(ValueBinding {
            value,
            type_id: owned.element_type,
        });
    }
    if let Some(element_type) = struct_collection_element(
        collection_binding.type_id,
        type_table,
        named_struct_field_types,
    ) {
        let index_binding = normalize_index_binding(index_binding, type_table)?;
        let desc = builder.use_var(collection_binding.var);
        let (address, field_type) = emit_struct_collection_element_address(
            builder,
            runtime_call_refs,
            named_struct_field_types,
            type_table,
            element_type,
            desc,
            index_binding.value,
            suffix,
        )?;
        return Ok(ValueBinding {
            value: emit_load_at(builder, address, field_type, type_table)?,
            type_id: field_type,
        });
    }
    let collection_handle = builder.use_var(collection_binding.var);
    let index_binding = normalize_index_binding(index_binding, type_table)?;
    if let Some(view) = collection_binding.struct_view {
        if !view.bounds_proven {
            let len = builder.use_var(view.len_var);
            emit_array_bounds_trap(builder, index_binding.value, len, view.len_non_negative);
        }
    }
    let element_address = match collection_binding.array_view {
        Some(view) if suffix.is_empty() => Some(emit_array_view_element_address(
            builder,
            view,
            collection_binding.type_id,
            index_binding.value,
            type_table,
        )),
        _ => None,
    };
    emit_local_indexed_collection_load_for_handle(
        builder,
        runtime_call_refs,
        type_table,
        named_struct_field_types,
        collection_name,
        collection_binding.type_id,
        collection_handle,
        suffix,
        index_binding,
        collection_binding.struct_view.is_some(),
        element_address,
    )
}

fn emit_collection_handle_bounds_trap(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    collection_handle: Value,
    index: Value,
) {
    let max_length_kind = builder
        .ins()
        .iconst(types::I32, i64::from(CollectionMetaKind::MaxLength as i32));
    let call = builder.ins().call(
        runtime_call_refs.collection_i32_load,
        &[collection_handle, max_length_kind],
    );
    let len = builder.inst_results(call)[0];
    emit_array_bounds_trap(builder, index, len, false);
}

#[allow(clippy::too_many_arguments)]
fn emit_local_indexed_collection_load_for_handle(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
    collection_name: &str,
    collection_type: TypeId,
    collection_handle: Value,
    suffix: &str,
    index_binding: ValueBinding,
    bounds_proven: bool,
    element_address: Option<Value>,
) -> Result<ValueBinding, String> {
    let resolved = resolve_local_collection_value_type(
        collection_type,
        suffix,
        type_table,
        named_struct_field_types,
    )?;
    let index_binding = normalize_index_binding(index_binding, type_table)?;
    if let Some(address) = element_address {
        // Reached by address: the caller has already checked the bounds.
        let value = match address_array_element_bytes(collection_type, type_table) {
            1 => builder
                .ins()
                .uload8(types::I32, MemFlags::new(), address, 0),
            2 => builder
                .ins()
                .uload16(types::I32, MemFlags::new(), address, 0),
            _ => emit_load_at(builder, address, resolved, type_table)?,
        };
        return Ok(ValueBinding {
            value,
            type_id: resolved,
        });
    }
    if !bounds_proven {
        emit_collection_handle_bounds_trap(
            builder,
            runtime_call_refs,
            collection_handle,
            index_binding.value,
        );
    }
    let field_hash = builder
        .ins()
        .iconst(types::I32, i64::from(hash_foreach_field_suffix(suffix)));
    if is_i32_abi_compatible_type(resolved, type_table) {
        let call = builder.ins().call(
            runtime_call_refs.global_i32_array_load,
            &[collection_handle, field_hash, index_binding.value],
        );
        return Ok(ValueBinding {
            value: builder.inst_results(call)[0],
            type_id: resolved,
        });
    }
    if resolved == TYPE_ID_F32 {
        let call = builder.ins().call(
            runtime_call_refs.global_f32_array_load,
            &[collection_handle, field_hash, index_binding.value],
        );
        return Ok(ValueBinding {
            value: builder.inst_results(call)[0],
            type_id: TYPE_ID_F32,
        });
    }
    if resolved == TYPE_ID_F64 {
        let call = builder.ins().call(
            runtime_call_refs.global_f64_array_load,
            &[collection_handle, field_hash, index_binding.value],
        );
        return Ok(ValueBinding {
            value: builder.inst_results(call)[0],
            type_id: TYPE_ID_F64,
        });
    }
    Err(format!(
        "unsupported local indexed collection load type {} for '{}[...].{}'",
        resolved, collection_name, suffix
    ))
}

pub(crate) fn emit_local_indexed_collection_assignment(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
    collection_name: &str,
    collection_binding: LocalBinding,
    suffix: &str,
    index_binding: ValueBinding,
    op: AssignOp,
    rhs: ValueBinding,
) -> Result<(), String> {
    if let Some(element_type) = struct_collection_element(
        collection_binding.type_id,
        type_table,
        named_struct_field_types,
    ) {
        let index_binding = normalize_index_binding(index_binding, type_table)?;
        let desc = builder.use_var(collection_binding.var);
        let (address, field_type) = emit_struct_collection_element_address(
            builder,
            runtime_call_refs,
            named_struct_field_types,
            type_table,
            element_type,
            desc,
            index_binding.value,
            suffix,
        )?;
        let described = format!("{collection_name}[...].{suffix}");
        return emit_assignment_at(
            builder, address, field_type, op, rhs, type_table, &described,
        );
    }
    if let Some(owned) = collection_binding.owned_fixed {
        if !suffix.is_empty() {
            return Err(format!(
                "local fixed array '{collection_name}' does not support element field path '{suffix}'"
            ));
        }
        if !are_assignment_types_compatible(owned.element_type, rhs.type_id, type_table) {
            return Err(format!(
                "local fixed-array assignment type mismatch for '{collection_name}[...]': target type {}, expression type {}",
                owned.element_type, rhs.type_id
            ));
        }
        let index_binding = normalize_index_binding(index_binding, type_table)?;
        let address = emit_owned_fixed_array_address(builder, owned, index_binding.value);
        let lane_type = clif_type_for_type_id(owned.element_type, type_table)?;
        let lhs = (op != AssignOp::Set)
            .then(|| builder.ins().load(lane_type, MemFlags::new(), address, 0));
        let value = if owned.element_type == TYPE_ID_BOOL {
            if op != AssignOp::Set {
                return Err(format!(
                    "bool local fixed-array element '{collection_name}[...]' only supports '=' assignment"
                ));
            }
            rhs.value
        } else if type_table.is_integer(owned.element_type) {
            emit_integer_assignment_value(
                builder,
                lhs,
                rhs.value,
                op,
                type_table,
                owned.element_type,
            )
        } else if owned.element_type == TYPE_ID_F32 || owned.element_type == TYPE_ID_F64 {
            match op {
                AssignOp::Set => rhs.value,
                AssignOp::Add => builder.ins().fadd(lhs.expect("compound lhs"), rhs.value),
                AssignOp::Sub => builder.ins().fsub(lhs.expect("compound lhs"), rhs.value),
                AssignOp::Mul => builder.ins().fmul(lhs.expect("compound lhs"), rhs.value),
                AssignOp::Div => builder.ins().fdiv(lhs.expect("compound lhs"), rhs.value),
                AssignOp::Mod => {
                    return Err(format!(
                        "'%=' is unsupported for local fixed-array element '{collection_name}[...]'"
                    ))
                }
            }
        } else {
            return Err(format!(
                "unsupported local fixed-array element type {} for '{collection_name}'",
                owned.element_type
            ));
        };
        builder.ins().store(MemFlags::new(), value, address, 0);
        return Ok(());
    }
    let collection_handle = builder.use_var(collection_binding.var);
    let index_binding = normalize_index_binding(index_binding, type_table)?;
    if let Some(view) = collection_binding.struct_view {
        if !view.bounds_proven {
            let len = builder.use_var(view.len_var);
            emit_array_bounds_trap(builder, index_binding.value, len, view.len_non_negative);
        }
    }
    let element_address = match collection_binding.array_view {
        Some(view) if suffix.is_empty() => Some(emit_array_view_element_address(
            builder,
            view,
            collection_binding.type_id,
            index_binding.value,
            type_table,
        )),
        _ => None,
    };
    emit_local_indexed_collection_assignment_for_handle(
        builder,
        runtime_call_refs,
        type_table,
        named_struct_field_types,
        collection_name,
        collection_binding.type_id,
        collection_handle,
        suffix,
        index_binding,
        op,
        rhs,
        collection_binding.struct_view.is_some(),
        element_address,
    )
}

fn emit_owned_fixed_array_address(
    builder: &mut FunctionBuilder<'_>,
    owned: OwnedFixedArrayBinding,
    index: Value,
) -> Value {
    let len = builder.ins().iconst(types::I32, i64::from(owned.len));
    emit_array_bounds_trap(builder, index, len, true);
    let base = builder.ins().stack_addr(owned.pointer_type, owned.slot, 0);
    let index = if owned.pointer_type == types::I32 {
        index
    } else {
        builder.ins().uextend(owned.pointer_type, index)
    };
    let offset = builder.ins().imul_imm(index, i64::from(owned.stride));
    builder.ins().iadd(base, offset)
}

#[allow(clippy::too_many_arguments)]
fn emit_local_indexed_collection_assignment_for_handle(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
    collection_name: &str,
    collection_type: TypeId,
    collection_handle: Value,
    suffix: &str,
    index_binding: ValueBinding,
    op: AssignOp,
    rhs: ValueBinding,
    bounds_proven: bool,
    element_address: Option<Value>,
) -> Result<(), String> {
    let path_type = resolve_local_collection_value_type(
        collection_type,
        suffix,
        type_table,
        named_struct_field_types,
    )?;
    let index_binding = normalize_index_binding(index_binding, type_table)?;
    if !bounds_proven && element_address.is_none() {
        emit_collection_handle_bounds_trap(
            builder,
            runtime_call_refs,
            collection_handle,
            index_binding.value,
        );
    }
    if !are_assignment_types_compatible(path_type, rhs.type_id, type_table) {
        return Err(format!(
            "local indexed assignment type mismatch for '{}[...].{}': target type {}, expression type {}",
            collection_name, suffix, path_type, rhs.type_id
        ));
    }
    let field_hash = builder
        .ins()
        .iconst(types::I32, i64::from(hash_foreach_field_suffix(suffix)));

    if is_i32_scalar_lane_type(path_type, type_table) {
        let lhs = if op == AssignOp::Set {
            None
        } else {
            Some(
                emit_local_indexed_collection_load_for_handle(
                    builder,
                    runtime_call_refs,
                    type_table,
                    named_struct_field_types,
                    collection_name,
                    collection_type,
                    collection_handle,
                    suffix,
                    index_binding,
                    true,
                    element_address,
                )?
                .value,
            )
        };
        let value =
            emit_integer_assignment_value(builder, lhs, rhs.value, op, type_table, path_type);
        emit_local_array_element_store(
            builder,
            element_address,
            address_array_element_bytes(collection_type, type_table),
            runtime_call_refs.global_i32_array_store,
            &[collection_handle, field_hash, index_binding.value, value],
        );
        return Ok(());
    }
    if path_type == TYPE_ID_BOOL {
        if op != AssignOp::Set {
            return Err(format!(
                "bool local indexed assignment only supports '=' for '{}[...].{}'",
                collection_name, suffix
            ));
        }
        emit_local_array_element_store(
            builder,
            element_address,
            address_array_element_bytes(collection_type, type_table),
            runtime_call_refs.global_i32_array_store,
            &[
                collection_handle,
                field_hash,
                index_binding.value,
                rhs.value,
            ],
        );
        return Ok(());
    }
    if path_type == TYPE_ID_F32 {
        let value = match op {
            AssignOp::Set => rhs.value,
            AssignOp::Add => {
                let lhs = emit_local_indexed_collection_load_for_handle(
                    builder,
                    runtime_call_refs,
                    type_table,
                    named_struct_field_types,
                    collection_name,
                    collection_type,
                    collection_handle,
                    suffix,
                    index_binding,
                    true,
                    element_address,
                )?
                .value;
                builder.ins().fadd(lhs, rhs.value)
            }
            AssignOp::Sub => {
                let lhs = emit_local_indexed_collection_load_for_handle(
                    builder,
                    runtime_call_refs,
                    type_table,
                    named_struct_field_types,
                    collection_name,
                    collection_type,
                    collection_handle,
                    suffix,
                    index_binding,
                    true,
                    element_address,
                )?
                .value;
                builder.ins().fsub(lhs, rhs.value)
            }
            AssignOp::Mul => {
                let lhs = emit_local_indexed_collection_load_for_handle(
                    builder,
                    runtime_call_refs,
                    type_table,
                    named_struct_field_types,
                    collection_name,
                    collection_type,
                    collection_handle,
                    suffix,
                    index_binding,
                    true,
                    element_address,
                )?
                .value;
                builder.ins().fmul(lhs, rhs.value)
            }
            AssignOp::Div => {
                let lhs = emit_local_indexed_collection_load_for_handle(
                    builder,
                    runtime_call_refs,
                    type_table,
                    named_struct_field_types,
                    collection_name,
                    collection_type,
                    collection_handle,
                    suffix,
                    index_binding,
                    true,
                    element_address,
                )?
                .value;
                builder.ins().fdiv(lhs, rhs.value)
            }
            AssignOp::Mod => {
                return Err(format!(
                    "'%=' is unsupported for f32 local indexed assignment '{}[...].{}'",
                    collection_name, suffix
                ));
            }
        };
        emit_local_array_element_store(
            builder,
            element_address,
            address_array_element_bytes(collection_type, type_table),
            runtime_call_refs.global_f32_array_store,
            &[collection_handle, field_hash, index_binding.value, value],
        );
        return Ok(());
    }
    if path_type == TYPE_ID_F64 {
        let value = match op {
            AssignOp::Set => rhs.value,
            AssignOp::Add => {
                let lhs = emit_local_indexed_collection_load_for_handle(
                    builder,
                    runtime_call_refs,
                    type_table,
                    named_struct_field_types,
                    collection_name,
                    collection_type,
                    collection_handle,
                    suffix,
                    index_binding,
                    true,
                    element_address,
                )?
                .value;
                builder.ins().fadd(lhs, rhs.value)
            }
            AssignOp::Sub => {
                let lhs = emit_local_indexed_collection_load_for_handle(
                    builder,
                    runtime_call_refs,
                    type_table,
                    named_struct_field_types,
                    collection_name,
                    collection_type,
                    collection_handle,
                    suffix,
                    index_binding,
                    true,
                    element_address,
                )?
                .value;
                builder.ins().fsub(lhs, rhs.value)
            }
            AssignOp::Mul => {
                let lhs = emit_local_indexed_collection_load_for_handle(
                    builder,
                    runtime_call_refs,
                    type_table,
                    named_struct_field_types,
                    collection_name,
                    collection_type,
                    collection_handle,
                    suffix,
                    index_binding,
                    true,
                    element_address,
                )?
                .value;
                builder.ins().fmul(lhs, rhs.value)
            }
            AssignOp::Div => {
                let lhs = emit_local_indexed_collection_load_for_handle(
                    builder,
                    runtime_call_refs,
                    type_table,
                    named_struct_field_types,
                    collection_name,
                    collection_type,
                    collection_handle,
                    suffix,
                    index_binding,
                    true,
                    element_address,
                )?
                .value;
                builder.ins().fdiv(lhs, rhs.value)
            }
            AssignOp::Mod => {
                return Err(format!(
                    "'%=' is unsupported for f64 local indexed assignment '{}[...].{}'",
                    collection_name, suffix
                ));
            }
        };
        emit_local_array_element_store(
            builder,
            element_address,
            address_array_element_bytes(collection_type, type_table),
            runtime_call_refs.global_f64_array_store,
            &[collection_handle, field_hash, index_binding.value, value],
        );
        return Ok(());
    }
    Err(format!(
        "unsupported local indexed collection assignment type {} for '{}[...].{}'",
        path_type, collection_name, suffix
    ))
}

fn is_u8_lane(type_table: &TypeTable, type_id: TypeId) -> bool {
    type_table
        .type_info(type_id)
        .is_some_and(|info| info.name == "u8")
}

fn emit_direct_array_load(
    builder: &mut FunctionBuilder<'_>,
    slot_ref: DirectStorageRef,
    index: Value,
    type_id: TypeId,
    type_table: &TypeTable,
    storage_bytes: u8,
    static_len: Option<usize>,
    bounds_proven: bool,
) -> Result<Value, String> {
    let data = emit_direct_slot_data_ptr(builder, slot_ref);
    let len = if let Some(len) = static_len {
        builder.ins().iconst(types::I64, len as i64)
    } else {
        let slot = emit_direct_slot_address(builder, slot_ref);
        builder.ins().load(
            types::I64,
            MemFlags::new(),
            slot,
            stasis_dynload::JitStorageSlot::LEN_OFFSET,
        )
    };
    let index_i64 = builder.ins().sextend(types::I64, index);
    let result_type = if is_i32_abi_compatible_type(type_id, type_table) {
        types::I32
    } else if type_id == TYPE_ID_F32 {
        types::F32
    } else if type_id == TYPE_ID_F64 {
        types::F64
    } else {
        return Err(format!("unsupported direct array load type {type_id}"));
    };
    if !bounds_proven {
        // A slot length is a usize, so a negative index, sign-extended, is never
        // below it unsigned: one comparison checks both ends.
        let below_len = builder.ins().icmp(IntCC::UnsignedLessThan, index_i64, len);
        builder.ins().trapz(below_len, TrapCode::HEAP_OUT_OF_BOUNDS);
    }
    let shift = match storage_bytes {
        1 => 0,
        2 => 1,
        4 => 2,
        8 => 3,
        other => return Err(format!("unsupported direct array element width {other}")),
    };
    let byte_offset = if shift == 0 {
        index_i64
    } else {
        builder.ins().ishl_imm(index_i64, shift)
    };
    let address = builder.ins().iadd(data, byte_offset);
    let value = if storage_bytes == 1 {
        let byte = builder.ins().load(types::I8, MemFlags::new(), address, 0);
        builder.ins().uextend(types::I32, byte)
    } else if storage_bytes == 2 {
        let word = builder.ins().load(types::I16, MemFlags::new(), address, 0);
        builder.ins().uextend(types::I32, word)
    } else {
        builder.ins().load(result_type, MemFlags::new(), address, 0)
    };
    Ok(value)
}

fn emit_direct_array_store(
    builder: &mut FunctionBuilder<'_>,
    slot_ref: DirectStorageRef,
    index: Value,
    value: Value,
    _type_id: TypeId,
    storage_bytes: u8,
    static_len: Option<usize>,
    bounds_proven: bool,
) -> Result<(), String> {
    let data = emit_direct_slot_data_ptr(builder, slot_ref);
    let len = if let Some(len) = static_len {
        builder.ins().iconst(types::I64, len as i64)
    } else {
        let slot = emit_direct_slot_address(builder, slot_ref);
        builder.ins().load(
            types::I64,
            MemFlags::new(),
            slot,
            stasis_dynload::JitStorageSlot::LEN_OFFSET,
        )
    };
    let index_i64 = builder.ins().sextend(types::I64, index);
    if !bounds_proven {
        // A slot length is a usize, so a negative index, sign-extended, is never
        // below it unsigned: one comparison checks both ends.
        let below_len = builder.ins().icmp(IntCC::UnsignedLessThan, index_i64, len);
        builder.ins().trapz(below_len, TrapCode::HEAP_OUT_OF_BOUNDS);
    }
    let shift = match storage_bytes {
        1 => 0,
        2 => 1,
        4 => 2,
        8 => 3,
        other => return Err(format!("unsupported direct array element width {other}")),
    };
    let byte_offset = if shift == 0 {
        index_i64
    } else {
        builder.ins().ishl_imm(index_i64, shift)
    };
    let address = builder.ins().iadd(data, byte_offset);
    let stored = if storage_bytes == 1 {
        builder.ins().ireduce(types::I8, value)
    } else if storage_bytes == 2 {
        builder.ins().ireduce(types::I16, value)
    } else {
        value
    };
    builder.ins().store(MemFlags::new(), stored, address, 0);
    Ok(())
}

/// `PATHS.path(index)`: trap like an array access, then select the literal
/// string handle of the indexed path.
fn emit_asset_path_select(
    builder: &mut FunctionBuilder<'_>,
    internal_calls: &mut InternalCallMode<'_>,
    paths: &[String],
    index: ValueBinding,
    type_table: &TypeTable,
) -> Result<ValueBinding, String> {
    let index = normalize_index_binding(index, type_table)?.value;
    let len = builder.ins().iconst(types::I32, paths.len() as i64);
    emit_array_bounds_trap(builder, index, len, true);
    let (first, rest) = paths
        .split_first()
        .ok_or_else(|| "AssetPaths constant has no paths".to_string())?;
    // The selected path's handle, and its literal copy's header and length, so
    // the path can be passed on by address.
    let mut selected = builder
        .ins()
        .iconst(types::I32, i64::from(hash_string_literal(first)));
    let mut header = internal_calls.literal_bytes_address(builder, first)?;
    let mut byte_len = builder.ins().iconst(types::I32, first.len() as i64);
    for (position, path) in rest.iter().enumerate() {
        let matches = builder
            .ins()
            .icmp_imm(IntCC::Equal, index, position as i64 + 1);
        let handle = builder
            .ins()
            .iconst(types::I32, i64::from(hash_string_literal(path)));
        selected = builder.ins().select(matches, handle, selected);
        let path_header = internal_calls.literal_bytes_address(builder, path)?;
        header = builder.ins().select(matches, path_header, header);
        let path_len = builder.ins().iconst(types::I32, path.len() as i64);
        byte_len = builder.ins().select(matches, path_len, byte_len);
    }
    let data = builder.ins().iadd_imm(header, LITERAL_HEADER_BYTES);
    let char_length = builder.ins().iadd_imm(header, 4);
    internal_calls.record_array_words(
        selected,
        ArrayViewWords {
            data,
            len: byte_len,
            length: header,
            char_length,
        },
    );
    Ok(ValueBinding {
        value: selected,
        type_id: type_table.string_literal_type_id().unwrap_or(TYPE_ID_I32),
    })
}

fn emit_array_bounds_trap(
    builder: &mut FunctionBuilder<'_>,
    index: Value,
    len: Value,
    len_non_negative: bool,
) {
    let below_len = builder.ins().icmp(IntCC::UnsignedLessThan, index, len);
    let valid = if len_non_negative {
        // With a non-negative i32 length, every negative index is greater than
        // or equal to the length when both are interpreted as unsigned. The
        // unsigned comparison therefore proves both halves of 0 <= index < len.
        below_len
    } else {
        let non_negative = builder
            .ins()
            .icmp_imm(IntCC::SignedGreaterThanOrEqual, index, 0);
        builder.ins().band(non_negative, below_len)
    };
    builder.ins().trapz(valid, TrapCode::HEAP_OUT_OF_BOUNDS);
}

/// A typed collection's persistent metadata is part of the game state, not an
/// expected operation result.  `can_*` predicates may report an unavailable
/// operation, but they must not turn impossible metadata into a recoverable
/// false value.  Reuse the normal fatal bounds trap used by direct storage
/// accesses so corrupt metadata terminates the game execution path.
fn emit_typed_collection_metadata_trap(builder: &mut FunctionBuilder<'_>, metadata_valid: Value) {
    builder
        .ins()
        .trapz(metadata_valid, TrapCode::HEAP_OUT_OF_BOUNDS);
}

fn emit_typed_zero_capacity_count_trap(
    builder: &mut FunctionBuilder<'_>,
    count_ref: DirectStorageRef,
    type_table: &TypeTable,
) -> Result<(), String> {
    let count = emit_direct_scalar_load(builder, count_ref, TYPE_ID_I32, type_table)?;
    let metadata_valid = builder.ins().icmp_imm(IntCC::Equal, count, 0);
    emit_typed_collection_metadata_trap(builder, metadata_valid);
    Ok(())
}

fn emit_fixed_collection_bounds_trap(
    builder: &mut FunctionBuilder<'_>,
    index: Value,
    collection_type: TypeId,
    collection_path: &str,
    type_table: &TypeTable,
) -> Result<(), String> {
    let collection_len = type_table
        .fixed_collection_len(collection_type)
        .ok_or_else(|| {
            format!(
                "indexed receiver field '{}' has no fixed capacity",
                collection_path
            )
        })?;
    let collection_len = builder.ins().iconst(types::I32, collection_len as i64);
    emit_array_bounds_trap(builder, index, collection_len, true);
    Ok(())
}

fn static_index_bounds_proven(
    index: &SimpleExpr,
    collection_len: usize,
    values_by_name: &BTreeMap<String, LocalBinding>,
    range_facts: &RangeFacts,
) -> bool {
    if let Some(value) = eval_const_i64(index) {
        return usize::try_from(value).is_ok_and(|value| value < collection_len);
    }
    let foreach_index = match index {
        SimpleExpr::Identifier(name) => {
            values_by_name
                .get(name)
                .and_then(|binding| binding.proven_index_upper)
                == Some(collection_len)
        }
        _ => false,
    };
    foreach_index || range_facts.index_within(index, collection_len)
}

pub(crate) fn emit_indexed_collection_load(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    collection_path: &str,
    collection_info: &ForeachCollectionInfo,
    suffix: &str,
    index_binding: ValueBinding,
    bounds_proven: bool,
) -> Result<ValueBinding, String> {
    let resolved = resolve_collection_value_type(collection_info, suffix)?;
    let index_binding = normalize_index_binding(index_binding, type_table)?;
    if let Some(direct) = runtime_call_refs
        .direct_storage
        .as_ref()
        .and_then(|bindings| {
            bindings
                .arrays
                .get(&(collection_path.to_string(), suffix.to_string()))
        })
        .copied()
    {
        return Ok(ValueBinding {
            value: emit_direct_array_load(
                builder,
                direct.slot,
                index_binding.value,
                resolved,
                type_table,
                direct.storage_bytes,
                direct.static_len,
                bounds_proven && direct.static_len == Some(collection_info.len as usize),
            )?,
            type_id: resolved,
        });
    }
    let collection_hash = builder
        .ins()
        .iconst(types::I32, i64::from(hash_global_path(collection_path)));
    let field_hash = builder
        .ins()
        .iconst(types::I32, i64::from(hash_foreach_field_suffix(suffix)));
    if is_i32_abi_compatible_type(resolved, type_table) {
        let call = builder.ins().call(
            runtime_call_refs.global_i32_array_load,
            &[collection_hash, field_hash, index_binding.value],
        );
        return Ok(ValueBinding {
            value: builder.inst_results(call)[0],
            type_id: resolved,
        });
    }
    if resolved == TYPE_ID_F32 {
        let call = builder.ins().call(
            runtime_call_refs.global_f32_array_load,
            &[collection_hash, field_hash, index_binding.value],
        );
        return Ok(ValueBinding {
            value: builder.inst_results(call)[0],
            type_id: TYPE_ID_F32,
        });
    }
    if resolved == TYPE_ID_F64 {
        let call = builder.ins().call(
            runtime_call_refs.global_f64_array_load,
            &[collection_hash, field_hash, index_binding.value],
        );
        return Ok(ValueBinding {
            value: builder.inst_results(call)[0],
            type_id: TYPE_ID_F64,
        });
    }
    Err(format!(
        "unsupported indexed collection load type {} for '{}[...].{}'",
        resolved, collection_path, suffix
    ))
}

pub(crate) fn emit_indexed_collection_assignment(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    collection_path: &str,
    collection_info: &ForeachCollectionInfo,
    suffix: &str,
    index_binding: ValueBinding,
    bounds_proven: bool,
    op: AssignOp,
    rhs: ValueBinding,
) -> Result<(), String> {
    let path_type = resolve_collection_value_type(collection_info, suffix)?;
    let index_binding = normalize_index_binding(index_binding, type_table)?;
    if !are_assignment_types_compatible(path_type, rhs.type_id, type_table) {
        return Err(format!(
            "indexed assignment type mismatch for '{}[...].{}': target type {}, expression type {}",
            collection_path, suffix, path_type, rhs.type_id
        ));
    }
    let direct_slot = runtime_call_refs
        .direct_storage
        .as_ref()
        .and_then(|bindings| {
            bindings
                .arrays
                .get(&(collection_path.to_string(), suffix.to_string()))
        })
        .copied();
    let collection_hash = builder
        .ins()
        .iconst(types::I32, i64::from(hash_global_path(collection_path)));
    let field_hash = builder
        .ins()
        .iconst(types::I32, i64::from(hash_foreach_field_suffix(suffix)));

    if is_i32_scalar_lane_type(path_type, type_table) {
        let lhs = if op == AssignOp::Set {
            None
        } else {
            Some(
                emit_indexed_collection_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    collection_path,
                    collection_info,
                    suffix,
                    index_binding,
                    false,
                )?
                .value,
            )
        };
        let value =
            emit_integer_assignment_value(builder, lhs, rhs.value, op, type_table, path_type);
        if let Some(direct) = direct_slot {
            emit_direct_array_store(
                builder,
                direct.slot,
                index_binding.value,
                value,
                path_type,
                direct.storage_bytes,
                direct.static_len,
                bounds_proven,
            )?;
        } else {
            builder.ins().call(
                runtime_call_refs.global_i32_array_store,
                &[collection_hash, field_hash, index_binding.value, value],
            );
        }
        return Ok(());
    }
    if path_type == TYPE_ID_BOOL {
        if op != AssignOp::Set {
            return Err(format!(
                "bool indexed assignment only supports '=' for '{}[...].{}'",
                collection_path, suffix
            ));
        }
        if let Some(direct) = direct_slot {
            emit_direct_array_store(
                builder,
                direct.slot,
                index_binding.value,
                rhs.value,
                path_type,
                direct.storage_bytes,
                direct.static_len,
                bounds_proven,
            )?;
        } else {
            builder.ins().call(
                runtime_call_refs.global_i32_array_store,
                &[collection_hash, field_hash, index_binding.value, rhs.value],
            );
        }
        return Ok(());
    }
    if path_type == TYPE_ID_F32 {
        let value = match op {
            AssignOp::Set => rhs.value,
            AssignOp::Add => {
                let lhs = emit_indexed_collection_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    collection_path,
                    collection_info,
                    suffix,
                    index_binding,
                    false,
                )?
                .value;
                builder.ins().fadd(lhs, rhs.value)
            }
            AssignOp::Sub => {
                let lhs = emit_indexed_collection_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    collection_path,
                    collection_info,
                    suffix,
                    index_binding,
                    false,
                )?
                .value;
                builder.ins().fsub(lhs, rhs.value)
            }
            AssignOp::Mul => {
                let lhs = emit_indexed_collection_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    collection_path,
                    collection_info,
                    suffix,
                    index_binding,
                    false,
                )?
                .value;
                builder.ins().fmul(lhs, rhs.value)
            }
            AssignOp::Div => {
                let lhs = emit_indexed_collection_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    collection_path,
                    collection_info,
                    suffix,
                    index_binding,
                    false,
                )?
                .value;
                builder.ins().fdiv(lhs, rhs.value)
            }
            AssignOp::Mod => {
                return Err(format!(
                    "'%=' is unsupported for f32 indexed assignment '{}[...].{}'",
                    collection_path, suffix
                ))
            }
        };
        if let Some(direct) = direct_slot {
            emit_direct_array_store(
                builder,
                direct.slot,
                index_binding.value,
                value,
                path_type,
                direct.storage_bytes,
                direct.static_len,
                bounds_proven,
            )?;
        } else {
            builder.ins().call(
                runtime_call_refs.global_f32_array_store,
                &[collection_hash, field_hash, index_binding.value, value],
            );
        }
        return Ok(());
    }
    if path_type == TYPE_ID_F64 {
        let value = match op {
            AssignOp::Set => rhs.value,
            AssignOp::Add => {
                let lhs = emit_indexed_collection_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    collection_path,
                    collection_info,
                    suffix,
                    index_binding,
                    false,
                )?
                .value;
                builder.ins().fadd(lhs, rhs.value)
            }
            AssignOp::Sub => {
                let lhs = emit_indexed_collection_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    collection_path,
                    collection_info,
                    suffix,
                    index_binding,
                    false,
                )?
                .value;
                builder.ins().fsub(lhs, rhs.value)
            }
            AssignOp::Mul => {
                let lhs = emit_indexed_collection_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    collection_path,
                    collection_info,
                    suffix,
                    index_binding,
                    false,
                )?
                .value;
                builder.ins().fmul(lhs, rhs.value)
            }
            AssignOp::Div => {
                let lhs = emit_indexed_collection_load(
                    builder,
                    runtime_call_refs,
                    type_table,
                    collection_path,
                    collection_info,
                    suffix,
                    index_binding,
                    false,
                )?
                .value;
                builder.ins().fdiv(lhs, rhs.value)
            }
            AssignOp::Mod => {
                return Err(format!(
                    "'%=' is unsupported for f64 indexed assignment '{}[...].{}'",
                    collection_path, suffix
                ))
            }
        };
        if let Some(direct) = direct_slot {
            emit_direct_array_store(
                builder,
                direct.slot,
                index_binding.value,
                value,
                path_type,
                direct.storage_bytes,
                direct.static_len,
                bounds_proven,
            )?;
        } else {
            builder.ins().call(
                runtime_call_refs.global_f64_array_store,
                &[collection_hash, field_hash, index_binding.value, value],
            );
        }
        return Ok(());
    }
    Err(format!(
        "unsupported indexed collection assignment type {} for '{}[...].{}'",
        path_type, collection_path, suffix
    ))
}

pub(crate) fn emit_global_load(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    path: &str,
    path_type: TypeId,
) -> Result<ValueBinding, String> {
    if let Some(slot_address) = runtime_call_refs
        .direct_storage
        .as_ref()
        .and_then(|bindings| bindings.scalars.get(path))
        .copied()
    {
        return Ok(ValueBinding {
            value: emit_direct_scalar_load(builder, slot_address, path_type, type_table)?,
            type_id: path_type,
        });
    }
    let path_hash = builder
        .ins()
        .iconst(types::I32, i64::from(hash_global_path(path)));
    if is_collection_handle_type(path_type, type_table) {
        return Ok(ValueBinding {
            value: path_hash,
            type_id: path_type,
        });
    }
    if is_i32_abi_compatible_type(path_type, type_table) {
        let call = builder
            .ins()
            .call(runtime_call_refs.global_i32_load, &[path_hash]);
        return Ok(ValueBinding {
            value: builder.inst_results(call)[0],
            type_id: path_type,
        });
    }
    if path_type == TYPE_ID_F32 {
        let call = builder
            .ins()
            .call(runtime_call_refs.global_f32_load, &[path_hash]);
        return Ok(ValueBinding {
            value: builder.inst_results(call)[0],
            type_id: TYPE_ID_F32,
        });
    }
    if path_type == TYPE_ID_F64 {
        let call = builder
            .ins()
            .call(runtime_call_refs.global_f64_load, &[path_hash]);
        return Ok(ValueBinding {
            value: builder.inst_results(call)[0],
            type_id: TYPE_ID_F64,
        });
    }
    Err(format!(
        "unsupported global path type {} for '{}'",
        path_type, path
    ))
}

pub(crate) fn emit_global_assignment(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    path: &str,
    path_type: TypeId,
    op: AssignOp,
    rhs: ValueBinding,
) -> Result<(), String> {
    if !are_assignment_types_compatible(path_type, rhs.type_id, type_table) {
        return Err(format!(
            "assignment type mismatch for global path '{}': target type {}, expression type {}",
            path, path_type, rhs.type_id
        ));
    }
    if is_collection_handle_type(path_type, type_table) {
        return Err(format!(
            "direct assignment to collection path '{}' is unsupported",
            path
        ));
    }
    if is_i32_scalar_lane_type(path_type, type_table) {
        let unsigned = type_table.unsigned_integer_bits(path_type).is_some();
        let value = match op {
            AssignOp::Set => rhs.value,
            AssignOp::Add => {
                let lhs =
                    emit_global_load(builder, runtime_call_refs, type_table, path, path_type)?
                        .value;
                builder.ins().iadd(lhs, rhs.value)
            }
            AssignOp::Sub => {
                let lhs =
                    emit_global_load(builder, runtime_call_refs, type_table, path, path_type)?
                        .value;
                builder.ins().isub(lhs, rhs.value)
            }
            AssignOp::Mul => {
                let lhs =
                    emit_global_load(builder, runtime_call_refs, type_table, path, path_type)?
                        .value;
                builder.ins().imul(lhs, rhs.value)
            }
            AssignOp::Div if unsigned => {
                let lhs =
                    emit_global_load(builder, runtime_call_refs, type_table, path, path_type)?
                        .value;
                builder.ins().udiv(lhs, rhs.value)
            }
            AssignOp::Mod if unsigned => {
                let lhs =
                    emit_global_load(builder, runtime_call_refs, type_table, path, path_type)?
                        .value;
                builder.ins().urem(lhs, rhs.value)
            }
            AssignOp::Div => {
                let lhs =
                    emit_global_load(builder, runtime_call_refs, type_table, path, path_type)?
                        .value;
                builder.ins().sdiv(lhs, rhs.value)
            }
            AssignOp::Mod => {
                let lhs =
                    emit_global_load(builder, runtime_call_refs, type_table, path, path_type)?
                        .value;
                builder.ins().srem(lhs, rhs.value)
            }
        };
        emit_global_scalar_store(
            builder,
            runtime_call_refs,
            type_table,
            path,
            path_type,
            value,
        )?;
        return Ok(());
    }
    if path_type == TYPE_ID_BOOL {
        if op != AssignOp::Set {
            return Err(format!(
                "bool global path '{}' only supports '=' assignment",
                path
            ));
        }
        emit_global_scalar_store(
            builder,
            runtime_call_refs,
            type_table,
            path,
            path_type,
            rhs.value,
        )?;
        return Ok(());
    }
    if path_type == TYPE_ID_F32 {
        let value = match op {
            AssignOp::Set => rhs.value,
            AssignOp::Add => {
                let lhs =
                    emit_global_load(builder, runtime_call_refs, type_table, path, path_type)?
                        .value;
                builder.ins().fadd(lhs, rhs.value)
            }
            AssignOp::Sub => {
                let lhs =
                    emit_global_load(builder, runtime_call_refs, type_table, path, path_type)?
                        .value;
                builder.ins().fsub(lhs, rhs.value)
            }
            AssignOp::Mul => {
                let lhs =
                    emit_global_load(builder, runtime_call_refs, type_table, path, path_type)?
                        .value;
                builder.ins().fmul(lhs, rhs.value)
            }
            AssignOp::Div => {
                let lhs =
                    emit_global_load(builder, runtime_call_refs, type_table, path, path_type)?
                        .value;
                builder.ins().fdiv(lhs, rhs.value)
            }
            AssignOp::Mod => {
                return Err(format!(
                    "'%=' is unsupported for f32 global path '{}'",
                    path
                ))
            }
        };
        emit_global_scalar_store(
            builder,
            runtime_call_refs,
            type_table,
            path,
            path_type,
            value,
        )?;
        return Ok(());
    }
    if path_type == TYPE_ID_F64 {
        let value = match op {
            AssignOp::Set => rhs.value,
            AssignOp::Add => {
                let lhs =
                    emit_global_load(builder, runtime_call_refs, type_table, path, path_type)?
                        .value;
                builder.ins().fadd(lhs, rhs.value)
            }
            AssignOp::Sub => {
                let lhs =
                    emit_global_load(builder, runtime_call_refs, type_table, path, path_type)?
                        .value;
                builder.ins().fsub(lhs, rhs.value)
            }
            AssignOp::Mul => {
                let lhs =
                    emit_global_load(builder, runtime_call_refs, type_table, path, path_type)?
                        .value;
                builder.ins().fmul(lhs, rhs.value)
            }
            AssignOp::Div => {
                let lhs =
                    emit_global_load(builder, runtime_call_refs, type_table, path, path_type)?
                        .value;
                builder.ins().fdiv(lhs, rhs.value)
            }
            AssignOp::Mod => {
                return Err(format!(
                    "'%=' is unsupported for f64 global path '{}'",
                    path
                ))
            }
        };
        emit_global_scalar_store(
            builder,
            runtime_call_refs,
            type_table,
            path,
            path_type,
            value,
        )?;
        return Ok(());
    }
    Err(format!(
        "unsupported global path type {} for '{}'",
        path_type, path
    ))
}

fn emit_direct_slot_address(
    builder: &mut FunctionBuilder<'_>,
    slot_ref: DirectStorageRef,
) -> Value {
    match slot_ref {
        DirectStorageRef::Absolute(address) | DirectStorageRef::Block { slot: address, .. } => {
            builder.ins().iconst(types::I64, address as i64)
        }
        DirectStorageRef::Symbol(symbol) => builder.ins().global_value(types::I64, symbol),
    }
}

fn emit_direct_slot_data_ptr(
    builder: &mut FunctionBuilder<'_>,
    slot_ref: DirectStorageRef,
) -> Value {
    match slot_ref {
        DirectStorageRef::Absolute(_) => {
            let slot = emit_direct_slot_address(builder, slot_ref);
            builder.ins().load(
                types::I64,
                MemFlags::new(),
                slot,
                stasis_dynload::JitStorageSlot::DATA_OFFSET,
            )
        }
        DirectStorageRef::Block { data, .. } => builder.ins().iconst(types::I64, data as i64),
        DirectStorageRef::Symbol(symbol) => builder.ins().global_value(types::I64, symbol),
    }
}

fn emit_bounded_direct_array_len(
    builder: &mut FunctionBuilder<'_>,
    direct: DirectArrayStorageRef,
    current_len: Value,
) -> Value {
    if direct.static_len.is_some() {
        return current_len;
    }
    let slot = emit_direct_slot_address(builder, direct.slot);
    let direct_len = builder.ins().load(
        types::I64,
        MemFlags::new(),
        slot,
        stasis_dynload::JitStorageSlot::LEN_OFFSET,
    );
    let current_len_i64 = builder.ins().uextend(types::I64, current_len);
    let direct_is_shorter =
        builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, direct_len, current_len_i64);
    let bounded_len = builder
        .ins()
        .select(direct_is_shorter, direct_len, current_len_i64);
    builder.ins().ireduce(types::I32, bounded_len)
}

fn emit_direct_scalar_load(
    builder: &mut FunctionBuilder<'_>,
    slot_ref: DirectStorageRef,
    type_id: TypeId,
    type_table: &TypeTable,
) -> Result<Value, String> {
    let data = emit_direct_slot_data_ptr(builder, slot_ref);
    if type_table.unsigned_integer_bits(type_id) == Some(8) {
        let value = builder.ins().load(types::I8, MemFlags::new(), data, 0);
        return Ok(builder.ins().uextend(types::I32, value));
    }
    if type_table.unsigned_integer_bits(type_id) == Some(16) {
        let value = builder.ins().load(types::I16, MemFlags::new(), data, 0);
        return Ok(builder.ins().uextend(types::I32, value));
    }
    let clif_type = if is_i32_abi_compatible_type(type_id, type_table) {
        types::I32
    } else if type_id == TYPE_ID_F32 {
        types::F32
    } else if type_id == TYPE_ID_F64 {
        types::F64
    } else {
        return Err(format!("unsupported direct scalar load type {type_id}"));
    };
    Ok(builder.ins().load(clif_type, MemFlags::new(), data, 0))
}

fn emit_global_scalar_store(
    builder: &mut FunctionBuilder<'_>,
    runtime_call_refs: &RuntimeCallRefs,
    type_table: &TypeTable,
    path: &str,
    type_id: TypeId,
    value: Value,
) -> Result<(), String> {
    if let Some(slot_ref) = runtime_call_refs
        .direct_storage
        .as_ref()
        .and_then(|bindings| bindings.scalars.get(path))
        .copied()
    {
        let data = emit_direct_slot_data_ptr(builder, slot_ref);
        let value = match type_table.unsigned_integer_bits(type_id) {
            Some(8) => builder.ins().ireduce(types::I8, value),
            Some(16) => builder.ins().ireduce(types::I16, value),
            _ => value,
        };
        builder.ins().store(MemFlags::new(), value, data, 0);
        return Ok(());
    }
    let path_hash = builder
        .ins()
        .iconst(types::I32, i64::from(hash_global_path(path)));
    let helper = if is_i32_abi_compatible_type(type_id, type_table) {
        runtime_call_refs.global_i32_store
    } else if type_id == TYPE_ID_F32 {
        runtime_call_refs.global_f32_store
    } else if type_id == TYPE_ID_F64 {
        runtime_call_refs.global_f64_store
    } else {
        return Err(format!("unsupported global scalar store type {type_id}"));
    };
    builder.ins().call(helper, &[path_hash, value]);
    Ok(())
}

pub(crate) fn emit_simple_condition(
    builder: &mut FunctionBuilder<'_>,
    condition: &SimpleCondition,
    values_by_name: &BTreeMap<String, LocalBinding>,
    runtime_call_refs: &RuntimeCallRefs,
    internal_calls: &mut InternalCallMode<'_>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    global_path_types: &GlobalPathTypeMap,
    constant_values: &ConstantValueMap,
    collection_infos: &CollectionInfoMap,
    named_struct_field_types: &NamedStructFieldTypeMap,
    foreach_bindings: &ForeachBindingMap,
) -> Result<Value, String> {
    match condition {
        SimpleCondition::Comparison { lhs, op, rhs } => {
            let (lhs, rhs) = if matches!(lhs, SimpleExpr::Int(_)) || is_negated_int_literal(lhs) {
                let rhs_value = emit_simple_expression(
                    builder,
                    rhs,
                    None,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                // A negated literal keeps its `i32` lane unless the other side
                // is an `i64`.
                let lhs_expected = (rhs_value.type_id == TYPE_ID_I64
                    || (matches!(lhs, SimpleExpr::Int(_))
                        && type_table
                            .unsigned_integer_bits(rhs_value.type_id)
                            .is_some()))
                .then_some(rhs_value.type_id);
                let lhs_value = emit_simple_expression(
                    builder,
                    lhs,
                    lhs_expected,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                (lhs_value, rhs_value)
            } else {
                let lhs_value = emit_simple_expression(
                    builder,
                    lhs,
                    None,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                let rhs_expected = (type_table
                    .unsigned_integer_bits(lhs_value.type_id)
                    .is_some()
                    || lhs_value.type_id == TYPE_ID_I64)
                    .then_some(lhs_value.type_id);
                let rhs_value = emit_simple_expression(
                    builder,
                    rhs,
                    rhs_expected,
                    values_by_name,
                    runtime_call_refs,
                    internal_calls,
                    call_signatures,
                    type_table,
                    global_path_types,
                    constant_values,
                    collection_infos,
                    named_struct_field_types,
                    foreach_bindings,
                )?;
                (lhs_value, rhs_value)
            };
            if lhs.type_id == TYPE_ID_I64 || rhs.type_id == TYPE_ID_I64 {
                if lhs.type_id != rhs.type_id {
                    return Err(mixed_i64_operands_error(
                        "comparison",
                        lhs.type_id,
                        rhs.type_id,
                        type_table,
                    ));
                }
                let intcc = match op {
                    ComparisonOp::Eq => IntCC::Equal,
                    ComparisonOp::Ne => IntCC::NotEqual,
                    ComparisonOp::Lt => IntCC::SignedLessThan,
                    ComparisonOp::Le => IntCC::SignedLessThanOrEqual,
                    ComparisonOp::Gt => IntCC::SignedGreaterThan,
                    ComparisonOp::Ge => IntCC::SignedGreaterThanOrEqual,
                };
                return Ok(builder.ins().icmp(intcc, lhs.value, rhs.value));
            }
            if is_i32_abi_compatible_type(lhs.type_id, type_table)
                && is_i32_abi_compatible_type(rhs.type_id, type_table)
            {
                let unsigned = type_table.unsigned_integer_bits(lhs.type_id).is_some()
                    || type_table.unsigned_integer_bits(rhs.type_id).is_some();
                let intcc = match op {
                    ComparisonOp::Eq => IntCC::Equal,
                    ComparisonOp::Ne => IntCC::NotEqual,
                    ComparisonOp::Lt if unsigned => IntCC::UnsignedLessThan,
                    ComparisonOp::Le if unsigned => IntCC::UnsignedLessThanOrEqual,
                    ComparisonOp::Gt if unsigned => IntCC::UnsignedGreaterThan,
                    ComparisonOp::Ge if unsigned => IntCC::UnsignedGreaterThanOrEqual,
                    ComparisonOp::Lt => IntCC::SignedLessThan,
                    ComparisonOp::Le => IntCC::SignedLessThanOrEqual,
                    ComparisonOp::Gt => IntCC::SignedGreaterThan,
                    ComparisonOp::Ge => IntCC::SignedGreaterThanOrEqual,
                };
                return Ok(builder.ins().icmp(intcc, lhs.value, rhs.value));
            }

            let floatcc = match op {
                ComparisonOp::Eq => FloatCC::Equal,
                ComparisonOp::Ne => FloatCC::NotEqual,
                ComparisonOp::Lt => FloatCC::LessThan,
                ComparisonOp::Le => FloatCC::LessThanOrEqual,
                ComparisonOp::Gt => FloatCC::GreaterThan,
                ComparisonOp::Ge => FloatCC::GreaterThanOrEqual,
            };

            if lhs.type_id == TYPE_ID_F64 || rhs.type_id == TYPE_ID_F64 {
                let (lhs_f64, rhs_f64) =
                    coerce_numeric_operands_to_f64(builder, lhs, rhs, "?", type_table)?;
                return Ok(builder.ins().fcmp(floatcc, lhs_f64, rhs_f64));
            }

            let (lhs_f32, rhs_f32) =
                coerce_numeric_operands_to_f32(builder, lhs, rhs, "?", type_table)?;
            Ok(builder.ins().fcmp(floatcc, lhs_f32, rhs_f32))
        }
        SimpleCondition::Expr(expression) => {
            let binding = emit_simple_expression(
                builder,
                expression,
                Some(TYPE_ID_BOOL),
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            if binding.type_id == TYPE_ID_BOOL {
                return Ok(builder.ins().icmp_imm(IntCC::NotEqual, binding.value, 0));
            }
            Err(format!(
                "condition expression must be bool in current jit path; found type {} for expression {:?}",
                binding.type_id, expression
            ))
        }
        SimpleCondition::And(lhs, rhs) => {
            let lhs_value = emit_simple_condition(
                builder,
                lhs,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            let rhs_block = builder.create_block();
            let false_block = builder.create_block();
            let merge_block = builder.create_block();
            let bool_type = builder.func.dfg.value_type(lhs_value);
            builder.append_block_param(merge_block, bool_type);
            builder
                .ins()
                .brif(lhs_value, rhs_block, &[], false_block, &[]);

            builder.seal_block(rhs_block);
            builder.switch_to_block(rhs_block);
            let rhs_value = emit_simple_condition(
                builder,
                rhs,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            builder.ins().jump(merge_block, &[rhs_value]);

            builder.seal_block(false_block);
            builder.switch_to_block(false_block);
            builder.ins().jump(merge_block, &[lhs_value]);

            builder.seal_block(merge_block);
            builder.switch_to_block(merge_block);
            Ok(builder.block_params(merge_block)[0])
        }
        SimpleCondition::Or(lhs, rhs) => {
            let lhs_value = emit_simple_condition(
                builder,
                lhs,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            let true_block = builder.create_block();
            let rhs_block = builder.create_block();
            let merge_block = builder.create_block();
            let bool_type = builder.func.dfg.value_type(lhs_value);
            builder.append_block_param(merge_block, bool_type);
            builder
                .ins()
                .brif(lhs_value, true_block, &[], rhs_block, &[]);

            builder.seal_block(true_block);
            builder.switch_to_block(true_block);
            builder.ins().jump(merge_block, &[lhs_value]);

            builder.seal_block(rhs_block);
            builder.switch_to_block(rhs_block);
            let rhs_value = emit_simple_condition(
                builder,
                rhs,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            builder.ins().jump(merge_block, &[rhs_value]);

            builder.seal_block(merge_block);
            builder.switch_to_block(merge_block);
            Ok(builder.block_params(merge_block)[0])
        }
        SimpleCondition::Not(inner) => {
            let inner_value = emit_simple_condition(
                builder,
                inner,
                values_by_name,
                runtime_call_refs,
                internal_calls,
                call_signatures,
                type_table,
                global_path_types,
                constant_values,
                collection_infos,
                named_struct_field_types,
                foreach_bindings,
            )?;
            let true_block = builder.create_block();
            let false_block = builder.create_block();
            let merge_block = builder.create_block();
            let bool_type = builder.func.dfg.value_type(inner_value);
            builder.append_block_param(merge_block, bool_type);
            builder
                .ins()
                .brif(inner_value, true_block, &[], false_block, &[]);

            builder.seal_block(true_block);
            builder.switch_to_block(true_block);
            let false_value = emit_bool_constant(builder, false);
            builder.ins().jump(merge_block, &[false_value]);

            builder.seal_block(false_block);
            builder.switch_to_block(false_block);
            let true_value = emit_bool_constant(builder, true);
            builder.ins().jump(merge_block, &[true_value]);

            builder.seal_block(merge_block);
            builder.switch_to_block(merge_block);
            Ok(builder.block_params(merge_block)[0])
        }
    }
}

pub(crate) fn emit_bool_constant(builder: &mut FunctionBuilder<'_>, value: bool) -> Value {
    let literal = if value { 1 } else { 0 };
    let i32_value = builder.ins().iconst(types::I32, literal);
    builder.ins().icmp_imm(IntCC::NotEqual, i32_value, 0)
}

fn build_direct_runtime_call_import_ids(
    module: &mut impl Module,
    fallback: FuncId,
    linkage: RuntimeHelperLinkage<'_>,
    uses_runtime_storage: bool,
    uses_collection_runtime: bool,
    referenced_call_targets: &BTreeSet<String>,
    call_signatures: &CallSignatureMap,
    type_table: &TypeTable,
    named_struct_field_types: &NamedStructFieldTypeMap,
    debug_instrumentation: bool,
    profile_instrumentation: bool,
) -> Result<RuntimeCallImportIds, String> {
    let print_i32 = if referenced_call_targets
        .iter()
        .any(|target| matches!(target.as_str(), "print_i32" | "print_int" | "print_char"))
    {
        declare_void_call_import(module, "stasis_jit_print_i32", linkage, 1)?
    } else {
        fallback
    };
    let print_string = if referenced_call_targets.contains("print_string") {
        // `{data, len, length, char_length}` of the text.
        let mut signature = module.make_signature();
        for word in [types::I64, types::I32, types::I64, types::I64] {
            signature.params.push(AbiParam::new(word));
        }
        declare_runtime_helper(module, "stasis_jit_print_string", signature, linkage)?
    } else {
        fallback
    };
    let sin_fast = if referenced_call_targets.contains("sin_fast") {
        declare_direct_f32_unary_import(module, "stasis_jit_sin_fast", linkage)?
    } else {
        fallback
    };
    let cos_fast = if referenced_call_targets.contains("cos_fast") {
        declare_direct_f32_unary_import(module, "stasis_jit_cos_fast", linkage)?
    } else {
        fallback
    };
    let referenced_extern_signatures: CallSignatureMap = call_signatures
        .iter()
        .filter(|(target, _)| referenced_call_targets.contains(*target))
        .map(|(target, signatures)| (target.clone(), signatures.clone()))
        .collect();
    macro_rules! storage_import {
        ($used:expr, $declaration:expr) => {
            if $used {
                $declaration?
            } else {
                fallback
            }
        };
    }
    Ok(RuntimeCallImportIds {
        print_i32,
        print_string,
        sin_fast,
        cos_fast,
        // Direct storage handles known standalone globals, but dynamic paths and
        // bounds fallbacks still use the runtime registry. Never alias a runtime
        // helper to the current function: their ABIs are unrelated.
        global_i32_load: storage_import!(
            uses_runtime_storage,
            declare_i32_call_import(module, "stasis_jit_global_i32_load", linkage, 1)
        ),
        global_i32_store: storage_import!(
            uses_runtime_storage,
            declare_void_call_import(module, "stasis_jit_global_i32_store", linkage, 2,)
        ),
        global_f32_load: storage_import!(
            uses_runtime_storage,
            declare_f32_global_load_import(module, "stasis_jit_global_f32_load", linkage,)
        ),
        global_f32_store: storage_import!(
            uses_runtime_storage,
            declare_f32_global_store_import(module, "stasis_jit_global_f32_store", linkage,)
        ),
        global_f64_load: storage_import!(
            uses_runtime_storage,
            declare_f64_global_load_import(module, "stasis_jit_global_f64_load", linkage,)
        ),
        global_f64_store: storage_import!(
            uses_runtime_storage,
            declare_f64_global_store_import(module, "stasis_jit_global_f64_store", linkage,)
        ),
        global_i32_array_load: storage_import!(
            uses_collection_runtime,
            declare_i32_array_load_import(module, "stasis_jit_global_i32_array_load", linkage,)
        ),
        global_i32_array_store: storage_import!(
            uses_collection_runtime,
            declare_i32_array_store_import(module, "stasis_jit_global_i32_array_store", linkage,)
        ),
        global_i32_array_ptr: storage_import!(
            uses_collection_runtime,
            declare_i32_array_ptr_import(module, "stasis_jit_global_i32_array_ptr", linkage,)
        ),
        global_f32_array_load: storage_import!(
            uses_collection_runtime,
            declare_f32_array_load_import(module, "stasis_jit_global_f32_array_load", linkage,)
        ),
        global_f32_array_store: storage_import!(
            uses_collection_runtime,
            declare_f32_array_store_import(module, "stasis_jit_global_f32_array_store", linkage,)
        ),
        global_f32_array_ptr: storage_import!(
            uses_collection_runtime,
            declare_f32_array_ptr_import(module, "stasis_jit_global_f32_array_ptr", linkage,)
        ),
        global_f64_array_load: storage_import!(
            uses_collection_runtime,
            declare_f64_array_load_import(module, "stasis_jit_global_f64_array_load", linkage,)
        ),
        global_f64_array_store: storage_import!(
            uses_collection_runtime,
            declare_f64_array_store_import(module, "stasis_jit_global_f64_array_store", linkage,)
        ),
        global_f64_array_ptr: storage_import!(
            uses_collection_runtime,
            declare_f64_array_ptr_import(module, "stasis_jit_global_f64_array_ptr", linkage,)
        ),
        collection_i32_load: storage_import!(
            uses_collection_runtime,
            declare_i32_call_import(module, "stasis_jit_collection_i32_load", linkage, 2,)
        ),
        debug_frame_enter: debug_instrumentation
            .then(|| declare_void_call_import(module, "stasis_jit_debug_frame_enter", linkage, 1))
            .transpose()?,
        debug_frame_leave: debug_instrumentation
            .then(|| declare_void_call_import(module, "stasis_jit_debug_frame_leave", linkage, 1))
            .transpose()?,
        debug_statement: debug_instrumentation
            .then(|| declare_void_call_import(module, "stasis_jit_debug_statement", linkage, 2))
            .transpose()?,
        debug_values_begin: debug_instrumentation
            .then(|| declare_void_call_import(module, "stasis_jit_debug_values_begin", linkage, 0))
            .transpose()?,
        debug_value_i64: debug_instrumentation
            .then(|| declare_debug_value_i64_import(module, linkage))
            .transpose()?,
        debug_value_f64: debug_instrumentation
            .then(|| declare_debug_value_f64_import(module, linkage))
            .transpose()?,
        profile_frame_enter: profile_instrumentation
            .then(|| declare_void_call_import(module, "stasis_jit_profile_frame_enter", linkage, 1))
            .transpose()?,
        profile_frame_leave: profile_instrumentation
            .then(|| declare_void_call_import(module, "stasis_jit_profile_frame_leave", linkage, 1))
            .transpose()?,
        extern_calls: declare_extern_call_imports(
            module,
            &referenced_extern_signatures,
            type_table,
            named_struct_field_types,
            linkage,
        )?,
    })
}

pub(crate) fn build_runtime_call_refs(
    module: &mut impl Module,
    imports: &RuntimeCallImportIds,
    func: &mut cranelift_codegen::ir::Function,
    direct_storage: Option<&DirectStorageBindings>,
) -> Result<RuntimeCallRefs, String> {
    let direct_storage = direct_storage
        .map(|bindings| resolve_direct_storage_refs(module, func, bindings))
        .transpose()?;
    let debug = imports
        .debug_frame_enter
        .zip(imports.debug_frame_leave)
        .zip(imports.debug_statement)
        .zip(imports.debug_values_begin)
        .zip(imports.debug_value_i64)
        .zip(imports.debug_value_f64)
        .map(
            |(((((frame_enter, frame_leave), statement), values_begin), value_i64), value_f64)| {
                DebugRuntimeRefs {
                    frame_enter: module.declare_func_in_func(frame_enter, func),
                    frame_leave: module.declare_func_in_func(frame_leave, func),
                    statement: module.declare_func_in_func(statement, func),
                    values_begin: module.declare_func_in_func(values_begin, func),
                    value_i64: module.declare_func_in_func(value_i64, func),
                    value_f64: module.declare_func_in_func(value_f64, func),
                }
            },
        );
    let profile = imports
        .profile_frame_enter
        .zip(imports.profile_frame_leave)
        .map(|(frame_enter, frame_leave)| ProfileRuntimeRefs {
            frame_enter: module.declare_func_in_func(frame_enter, func),
            frame_leave: module.declare_func_in_func(frame_leave, func),
        });
    Ok(RuntimeCallRefs {
        print_i32: module.declare_func_in_func(imports.print_i32, func),
        print_string: module.declare_func_in_func(imports.print_string, func),
        sin_fast: module.declare_func_in_func(imports.sin_fast, func),
        cos_fast: module.declare_func_in_func(imports.cos_fast, func),
        global_i32_load: module.declare_func_in_func(imports.global_i32_load, func),
        global_i32_store: module.declare_func_in_func(imports.global_i32_store, func),
        global_f32_load: module.declare_func_in_func(imports.global_f32_load, func),
        global_f32_store: module.declare_func_in_func(imports.global_f32_store, func),
        global_f64_load: module.declare_func_in_func(imports.global_f64_load, func),
        global_f64_store: module.declare_func_in_func(imports.global_f64_store, func),
        global_i32_array_load: module.declare_func_in_func(imports.global_i32_array_load, func),
        global_i32_array_store: module.declare_func_in_func(imports.global_i32_array_store, func),
        global_i32_array_ptr: module.declare_func_in_func(imports.global_i32_array_ptr, func),
        global_f32_array_load: module.declare_func_in_func(imports.global_f32_array_load, func),
        global_f32_array_store: module.declare_func_in_func(imports.global_f32_array_store, func),
        global_f32_array_ptr: module.declare_func_in_func(imports.global_f32_array_ptr, func),
        global_f64_array_load: module.declare_func_in_func(imports.global_f64_array_load, func),
        global_f64_array_store: module.declare_func_in_func(imports.global_f64_array_store, func),
        global_f64_array_ptr: module.declare_func_in_func(imports.global_f64_array_ptr, func),
        collection_i32_load: module.declare_func_in_func(imports.collection_i32_load, func),
        debug,
        profile,
        extern_calls: imports
            .extern_calls
            .iter()
            .map(|(key, id)| (key.clone(), module.declare_func_in_func(*id, func)))
            .collect(),
        direct_storage,
    })
}

fn resolve_direct_storage_refs(
    module: &mut impl Module,
    func: &mut cranelift_codegen::ir::Function,
    bindings: &DirectStorageBindings,
) -> Result<DirectStorageRefs, String> {
    fn resolve(
        module: &mut impl Module,
        func: &mut cranelift_codegen::ir::Function,
        binding: &DirectStorageBinding,
        block_data: &BTreeMap<usize, usize>,
    ) -> Result<DirectStorageRef, String> {
        match binding {
            DirectStorageBinding::Absolute(slot) => Ok(match block_data.get(slot) {
                Some(data) => DirectStorageRef::Block {
                    slot: *slot,
                    data: *data,
                },
                None => DirectStorageRef::Absolute(*slot),
            }),
            DirectStorageBinding::Symbol(symbol) => {
                let data_id = module
                    .declare_data(symbol, Linkage::Import, true, false)
                    .map_err(|error| {
                        format!("failed to declare direct storage symbol '{symbol}': {error}")
                    })?;
                Ok(DirectStorageRef::Symbol(
                    module.declare_data_in_func(data_id, func),
                ))
            }
            DirectStorageBinding::SymbolOffset(symbol, offset) => {
                let data_id = module
                    .declare_data(symbol, Linkage::Import, true, false)
                    .map_err(|error| {
                        format!("failed to declare state block symbol '{symbol}': {error}")
                    })?;
                let base = module.declare_data_in_func(data_id, func);
                let offset = i64::try_from(*offset)
                    .map_err(|_| format!("state block offset in '{symbol}' is too large"))?;
                Ok(DirectStorageRef::Symbol(func.create_global_value(
                    cranelift_codegen::ir::GlobalValueData::IAddImm {
                        base,
                        offset: offset.into(),
                        global_type: types::I64,
                    },
                )))
            }
        }
    }

    Ok(DirectStorageRefs {
        scalars: bindings
            .scalars
            .iter()
            .map(|(path, binding)| {
                Ok((
                    path.clone(),
                    resolve(module, func, binding, &bindings.block_data_addresses)?,
                ))
            })
            .collect::<Result<_, String>>()?,
        arrays: bindings
            .arrays
            .iter()
            .map(|(key, binding)| {
                Ok((
                    key.clone(),
                    DirectArrayStorageRef {
                        slot: resolve(module, func, &binding.slot, &bindings.block_data_addresses)?,
                        storage_bytes: binding.storage_bytes,
                        static_len: binding.static_len,
                    },
                ))
            })
            .collect::<Result<_, String>>()?,
        view_descriptors: bindings.view_descriptors.clone(),
        view_descriptor_addresses: bindings.view_descriptor_addresses.clone(),
        view_entries_are_slots: !bindings.view_entries_are_data
            && bindings
                .scalars
                .values()
                .chain(bindings.arrays.values().map(|array| &array.slot))
                .any(|binding| matches!(binding, DirectStorageBinding::Absolute(_))),
    })
}
