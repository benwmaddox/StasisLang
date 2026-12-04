// Calls a JIT function and returns to the caller if it traps.
//
// C because recovery resumes a function that already continued, which Rust does not allow.

#include <stdint.h>

// Keep in sync with `TRAP_*` in guarded_call.rs.
enum { TRAP_NONE = 0, TRAP_DIVIDE = 1, TRAP_ILLEGAL_INSTRUCTION = 2, TRAP_INT_OVERFLOW = 3 };

#if defined(_WIN32)
#include <windows.h>

static int trap_kind(DWORD code) {
    switch (code) {
    case EXCEPTION_INT_DIVIDE_BY_ZERO: return TRAP_DIVIDE;
    case EXCEPTION_INT_OVERFLOW: return TRAP_INT_OVERFLOW;
    case EXCEPTION_ILLEGAL_INSTRUCTION: return TRAP_ILLEGAL_INSTRUCTION;
    default: return TRAP_NONE;
    }
}

typedef struct {
    CONTEXT context;
    volatile int trap;
} Guard;

static __declspec(thread) Guard *active_guard;

static LONG CALLBACK on_trap(EXCEPTION_POINTERS *info) {
    int trap = trap_kind(info->ExceptionRecord->ExceptionCode);
    if (!active_guard || trap == TRAP_NONE) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    active_guard->trap = trap;
    *info->ContextRecord = active_guard->context;
    return EXCEPTION_CONTINUE_EXECUTION;
}

// Resumes from a captured context, so recovery does not depend on the guest's unwind data.
__declspec(noinline) int stasis_guarded_call(uint64_t (*function)(void *), void *argument,
                                             uint64_t *result) {
    Guard guard;
    void *handler = AddVectoredExceptionHandler(1, on_trap);
    guard.trap = TRAP_NONE;
    RtlCaptureContext(&guard.context);
    // A trap continues here with `trap` set.
    if (guard.trap == TRAP_NONE) {
        active_guard = &guard;
        *result = function(argument);
    }
    active_guard = NULL;
    RemoveVectoredExceptionHandler(handler);
    return guard.trap;
}

#else
#include <setjmp.h>
#include <signal.h>
#include <string.h>

static __thread sigjmp_buf *active_guard;

static void on_trap(int signal_number) {
    if (active_guard) {
        siglongjmp(*active_guard, signal_number);
    }
    // Another thread trapped: returning repeats the fault with the default action.
    signal(signal_number, SIG_DFL);
}

int stasis_guarded_call(uint64_t (*function)(void *), void *argument, uint64_t *result) {
    sigjmp_buf guard;
    struct sigaction action, old_fpe, old_ill;
    memset(&action, 0, sizeof action);
    action.sa_handler = on_trap;
    sigemptyset(&action.sa_mask);
    sigaction(SIGFPE, &action, &old_fpe);
    sigaction(SIGILL, &action, &old_ill);

    int signal_number = sigsetjmp(guard, 1);
    if (signal_number == 0) {
        active_guard = &guard;
        *result = function(argument);
    }
    active_guard = NULL;

    sigaction(SIGFPE, &old_fpe, NULL);
    sigaction(SIGILL, &old_ill, NULL);
    switch (signal_number) {
    case 0: return TRAP_NONE;
    case SIGFPE: return TRAP_DIVIDE;
    default: return TRAP_ILLEGAL_INSTRUCTION;
    }
}
#endif

#if defined(_WIN32) && defined(_M_X64)
static int save_registers(const CONTEXT *context, uint64_t registers[8]) {
    registers[0] = context->Rsi;
    registers[1] = context->Rdi;
    registers[2] = context->R12;
    registers[3] = context->R13;
    registers[4] = context->R14;
    registers[5] = context->R15;
    registers[6] = context->Xmm6.Low;
    registers[7] = context->Xmm7.Low;
    return EXCEPTION_EXECUTE_HANDLER;
}

// Lets Windows unwind a trapping JIT function. `at_trap` receives its registers.
void stasis_catch_jit_trap_for_test(void (*function)(void), uint64_t at_trap[8]) {
    __try {
        function();
    } __except (save_registers(GetExceptionInformation()->ContextRecord, at_trap)) {
    }
}
#endif
