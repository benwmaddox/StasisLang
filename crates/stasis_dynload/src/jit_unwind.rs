use std::arch::asm;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn RtlAddFunctionTable(table: *const u8, entry_count: u32, base_address: u64) -> u8;
    fn RtlLookupFunctionEntry(pc: u64, image_base: *mut u64, history: *mut u8) -> *const u32;
}

unsafe extern "C" {
    fn stasis_catch_jit_trap_for_test(function: u64, at_trap: *mut u64);
}

/// Registers the one `RUNTIME_FUNCTION` stored `table_offset` bytes after a JIT function's code.
/// Both must stay mapped for the life of the process.
pub fn register_jit_unwind_table(code: usize, table_offset: usize) -> Result<(), String> {
    let table = (code + table_offset) as *const u8;
    // SAFETY: the JIT backend wrote the entry at this offset of memory it never frees.
    if unsafe { RtlAddFunctionTable(table, 1, code as u64) } == 0 {
        return Err("Windows rejected JIT unwind data".to_string());
    }
    Ok(())
}

#[doc(hidden)]
pub fn has_jit_unwind_data_for_test(code: u64) -> bool {
    let mut base = 0;
    // SAFETY: the lookup only reads registered tables and writes `base`.
    let entry = unsafe { RtlLookupFunctionEntry(code, &mut base, std::ptr::null_mut()) };
    !entry.is_null() && base == code
}

/// Registers a function must preserve: rsi, rdi, r12 to r15, then the low halves of xmm6 and xmm7.
#[doc(hidden)]
pub type PreservedRegisters = [u64; 8];

/// Calls a JIT function that takes nothing and traps, with `registers` loaded, and lets Windows
/// unwind it. Returns the registers at the trap and after the unwind.
#[doc(hidden)]
pub fn unwind_jit_trap_for_test(
    code: u64,
    mut registers: PreservedRegisters,
) -> (PreservedRegisters, PreservedRegisters) {
    let mut at_trap = PreservedRegisters::default();
    // SAFETY: the 32 bytes are the shadow space the Windows ABI requires, and every register the
    // call could leave changed is an output.
    unsafe {
        asm!(
            "sub rsp, 32",
            "call {catch}",
            "add rsp, 32",
            catch = sym stasis_catch_jit_trap_for_test,
            inout("rcx") code => _,
            inout("rdx") at_trap.as_mut_ptr() => _,
            inout("rsi") registers[0],
            inout("rdi") registers[1],
            inout("r12") registers[2],
            inout("r13") registers[3],
            inout("r14") registers[4],
            inout("r15") registers[5],
            inout("xmm6") registers[6],
            inout("xmm7") registers[7],
            clobber_abi("C"),
        );
    }
    (at_trap, registers)
}
