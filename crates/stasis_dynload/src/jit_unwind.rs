#[link(name = "kernel32")]
unsafe extern "system" {
    fn RtlAddFunctionTable(table: *const u8, entry_count: u32, base_address: u64) -> u8;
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
