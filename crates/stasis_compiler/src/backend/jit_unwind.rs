//! Defines JIT functions so Windows can unwind through them.
//!
//! Windows x64 finds a frame's caller through registered unwind data. Without it, exception
//! dispatch treats a JIT frame as a leaf and reads a local slot as the return address, so a
//! bounds trap can end in a stack overflow or access violation instead of its own exit code.

#[cfg(all(windows, target_arch = "x86_64"))]
use cranelift_codegen::isa::unwind::UnwindInst;
use cranelift_codegen::Context;
use cranelift_jit::JITModule;
use cranelift_module::{FuncId, Module, ModuleResult};

/// Where a defined function keeps its `RUNTIME_FUNCTION`, relative to its code address.
#[derive(Clone, Copy)]
#[cfg_attr(not(all(windows, target_arch = "x86_64")), allow(dead_code))]
pub(crate) struct JitUnwindEntry {
    function_id: FuncId,
    table_offset: usize,
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
pub(crate) fn define_jit_function(
    module: &mut impl Module,
    function_id: FuncId,
    context: &mut Context,
) -> ModuleResult<Option<JitUnwindEntry>> {
    module.define_function(function_id, context)?;
    Ok(None)
}

/// Appends the unwind data to the code, because Windows stores it as a 32-bit offset and
/// separate allocations may be further apart.
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) fn define_jit_function(
    module: &mut impl Module,
    function_id: FuncId,
    context: &mut Context,
) -> ModuleResult<Option<JitUnwindEntry>> {
    use cranelift_codegen::control::ControlPlane;

    context.compile(module.isa(), &mut ControlPlane::default())?;
    let code = context.compiled_code().expect("function was just compiled");
    let mut bytes = code.code_buffer().to_vec();
    let code_length = bytes.len();
    bytes.resize(code_length.next_multiple_of(4), 0);
    let info_offset = bytes.len();
    bytes.extend(windows_unwind_info(&code.buffer.unwind_info));
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    let entry = JitUnwindEntry {
        function_id,
        table_offset: bytes.len(),
    };
    // RUNTIME_FUNCTION: begin, end and unwind data, relative to the code address.
    for value in [0, code_length, info_offset] {
        let value = u32::try_from(value).expect("JIT function is smaller than 4 GiB");
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    module.define_function_bytes(
        function_id,
        &context.func,
        u64::from(code.buffer.alignment).max(4),
        &bytes,
        code.buffer.relocs(),
    )?;
    Ok(Some(entry))
}

/// Encodes a prologue as `UNWIND_INFO`. Cranelift's own encoder gives wrong places for saved
/// registers before 0.138; use `create_unwind_info` again from that version.
#[cfg(all(windows, target_arch = "x86_64"))]
fn windows_unwind_info(prologue: &[(u32, UnwindInst)]) -> Vec<u8> {
    const PUSH_NONVOL: u8 = 0;
    const ALLOC_LARGE: u8 = 1;
    const SET_FPREG: u8 = 3;
    const SAVE_NONVOL: u8 = 4;
    const SAVE_XMM128: u8 = 8;
    const RBP: u8 = 5;

    // Cranelift saves at most 224 bytes of registers, in a prologue of less than 256 bytes.
    let byte = |value: u32| u8::try_from(value).expect("prologue fits Windows unwind data");
    let mut prologue_size = 0;
    let mut frame_offset = 0;
    // Each operation is one or two 16-bit slots. Windows reads the last operation first.
    let mut slots = Vec::new();
    for (code_offset, inst) in prologue {
        prologue_size = byte(*code_offset);
        let operation = |code: u8, info: u8| u16::from_le_bytes([prologue_size, info << 4 | code]);
        let operations = match *inst {
            UnwindInst::PushFrameRegs { .. } => vec![operation(PUSH_NONVOL, RBP)],
            // rbp sits above the saved registers, but their offsets count up from below them.
            UnwindInst::DefineNewFrame {
                offset_downward_to_clobbers: size,
                ..
            } => {
                frame_offset = byte(size / 16);
                let size = u16::from(byte(size / 8));
                vec![operation(SET_FPREG, 0), operation(ALLOC_LARGE, 0), size]
            }
            UnwindInst::SaveReg {
                clobber_offset,
                reg,
            } => {
                let (code, scale) = match reg.class() as u8 {
                    0 => (SAVE_NONVOL, 8),
                    _ => (SAVE_XMM128, 16),
                };
                let offset = u16::from(byte(clobber_offset / scale));
                vec![operation(code, reg.hw_enc()), offset]
            }
            _ => unreachable!("not part of an x64 prologue"),
        };
        slots.splice(0..0, operations);
    }
    let mut info = vec![1, prologue_size, slots.len() as u8, frame_offset << 4 | RBP];
    info.extend(slots.into_iter().flat_map(u16::to_le_bytes));
    info
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
pub(crate) fn register_jit_unwind(
    _module: &JITModule,
    _entries: impl IntoIterator<Item = JitUnwindEntry>,
) -> Result<(), String> {
    Ok(())
}

/// Registers finalized functions. They stay registered for the life of the process, like the
/// code itself: cranelift-jit never frees its memory on Windows.
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) fn register_jit_unwind(
    module: &JITModule,
    entries: impl IntoIterator<Item = JitUnwindEntry>,
) -> Result<(), String> {
    for entry in entries {
        let code = module.get_finalized_function(entry.function_id);
        stasis_dynload::register_jit_unwind_table(code as usize, entry.table_offset)?;
    }
    Ok(())
}
