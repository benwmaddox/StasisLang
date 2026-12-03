use std::ffi::{c_int, c_void};

// Keep in sync with guarded_call.c.
const TRAP_NONE: c_int = 0;
const TRAP_DIVIDE: c_int = 1;
const TRAP_INT_OVERFLOW: c_int = 3;

unsafe extern "C" {
    fn stasis_guarded_call(address: usize, argument: *mut c_void, result: *mut u64) -> c_int;
}

/// Calls a guest function with at most one pointer argument. A trap in the guest becomes an error.
///
/// # Safety
/// `address` must be a guest function that takes nothing or a pointer valid as `argument`.
pub(crate) unsafe fn guarded_call(address: usize, argument: *mut c_void) -> Result<u64, String> {
    let mut result = 0;
    // SAFETY: the caller vouches for the function; `result` outlives the call.
    let trap = unsafe { stasis_guarded_call(address, argument, &mut result) };
    let cause = match trap {
        TRAP_NONE => return Ok(result),
        TRAP_DIVIDE if cfg!(windows) => "integer division by zero",
        // Unix reports both causes with the same signal.
        TRAP_DIVIDE => "integer division by zero or overflow",
        TRAP_INT_OVERFLOW => "integer division overflow",
        // Division is checked by the same trap instruction as array bounds here.
        _ if cfg!(target_arch = "aarch64") => "integer division by zero or index out of bounds",
        _ => "runtime check failed, such as an index out of bounds",
    };
    Err(format!("trapped: {cause}"))
}

#[cfg(all(test, target_arch = "x86_64", not(target_vendor = "apple")))]
mod tests {
    use std::arch::{asm, global_asm};

    // Overwrites the registers its caller expects back, then divides by zero, like a guest
    // function that traps between its prologue and epilogue.
    global_asm!(
        ".globl stasis_test_clobber_and_trap",
        "stasis_test_clobber_and_trap:",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "xor r12d, r12d",
        "xor r13d, r13d",
        "xor r14d, r14d",
        "xor r15d, r15d",
        "mov eax, 7",
        "cdq",
        "idiv r12d",
        "ud2",
    );

    unsafe extern "C" {
        fn stasis_test_clobber_and_trap();
    }

    extern "C" fn call_trapping_function() -> u64 {
        let address = stasis_test_clobber_and_trap as *const () as usize;
        // SAFETY: the function takes nothing.
        let result = unsafe { super::guarded_call(address, std::ptr::null_mut()) };
        u64::from(result.is_err_and(|error| error.contains("division by zero")))
    }

    #[test]
    fn a_trap_restores_the_callers_registers() {
        let (trapped, r12, r13, r14, r15): (u64, u64, u64, u64, u64);
        // SAFETY: the 32 bytes are the shadow space the Windows ABI requires.
        unsafe {
            asm!(
                "mov r12, 12",
                "mov r13, 13",
                "mov r14, 14",
                "mov r15, 15",
                "sub rsp, 32",
                "call {call}",
                "add rsp, 32",
                call = sym call_trapping_function,
                out("rax") trapped,
                out("r12") r12,
                out("r13") r13,
                out("r14") r14,
                out("r15") r15,
                clobber_abi("C"),
            );
        }
        assert_eq!((trapped, r12, r13, r14, r15), (1, 12, 13, 14, 15));
    }
}
