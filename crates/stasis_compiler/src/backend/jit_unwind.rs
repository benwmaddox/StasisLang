//! Defines JIT functions so Windows can unwind through them.
//!
//! Windows x64 finds a frame's caller through registered unwind data. Without it, exception
//! dispatch treats a JIT frame as a leaf and reads a local slot as the return address, so a
//! bounds trap can end in a stack overflow or access violation instead of its own exit code.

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
    use cranelift_codegen::isa::unwind::UnwindInfo;

    context.compile(module.isa(), &mut ControlPlane::default())?;
    let code = context.compiled_code().expect("function was just compiled");
    let mut bytes = code.code_buffer().to_vec();
    let code_length = bytes.len();
    let mut entry = None;
    if let Some(UnwindInfo::WindowsX64(info)) = code.create_unwind_info(module.isa())? {
        bytes.resize(code_length.next_multiple_of(4), 0);
        let info_offset = bytes.len();
        bytes.resize(info_offset + info.emit_size(), 0);
        info.emit(&mut bytes[info_offset..]);
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        entry = Some(JitUnwindEntry {
            function_id,
            table_offset: bytes.len(),
        });
        // RUNTIME_FUNCTION: begin, end and unwind data, relative to the code address.
        for value in [0, code_length, info_offset] {
            let value = u32::try_from(value).expect("JIT function is smaller than 4 GiB");
            bytes.extend_from_slice(&value.to_le_bytes());
        }
    }
    module.define_function_bytes(
        function_id,
        &context.func,
        u64::from(code.buffer.alignment).max(4),
        &bytes,
        code.buffer.relocs(),
    )?;
    Ok(entry)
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
