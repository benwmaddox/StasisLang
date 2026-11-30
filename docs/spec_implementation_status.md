# Spec Implementation Status (Rust Compiler)

Last updated: 2026-10-17

This document tracks how much of `docs/spec.md` is implemented in the Rust compiler/runtime pipeline.
It is intended to be concrete and release-oriented (JIT + AOT).

Status legend:
- **Implemented**: supported end-to-end in the Rust compiler/runtime.
- **Partial**: implemented for some shapes/modes (often JIT-first) or with known gaps.
- **Missing**: specified, but not implemented in the Rust compiler/runtime yet.
- **Deferred (Out of Scope)**: intentionally not being built for the current release approach.
- **Paused**: intentionally not being worked right now.

## Spec Section -> Rust Implementation Status

| Spec section | Status | Notes (JIT vs AOT, gaps, links) |
| --- | --- | --- |
| 1. Overview | Partial | Direction matches current approach (Rust compiler, JIT dev + AOT prod). Specific implementation details vary and are tracked per-section. |
| 2. Core Principles | Partial | Static global memory + deterministic tick model are core. "No hidden allocation/copies" is a goal; some lowering paths still enforce this by restrictions rather than rich analysis. |
| 3. Lexical Structure | Partial | Identifiers/keywords/integer literals are stable. Float literals are supported (defaulting to `f32`, producing `f64` when context expects it). Backtick literals exist for tests. |
| 4. Types (overall) | Partial | Primitive scalar types are compiler-owned builtins with explicit layouts. Remaining gaps are in richer composite/type-analysis coverage rather than primitive identity or storage width. |
| 4.1 Primitive Types | Implemented | `i32`, `u8`, `u16`, `u32`, `f32`, `f64`, `bool`, and `void` have compiler-owned identities. Unsigned state storage uses true 1/2/4-byte layouts with a zero-extended 32-bit call lane. |
| 4.2 Composite Types | Implemented | Fixed arrays `Type[N]`, views `Type[]`, structs, enums, and string buffer forms (`ascii[N]`, `ascii[]`, `utf8[N]`, `utf8[]`) are implemented enough to run samples (including Brickout Revenge). |
| 4.2.2 Generic Types and Compile-Time Value Parameters | Partial | Generic structs/functions with `T: type` and `N: i32` specialize through the ordinary fixed-storage/JIT/AOT/Wasm paths. The bounded contract, packaging lane, and current Wasm receiver-owned `Entity[]` boundary are recorded in [`docs/generics.md`](generics.md). |
| 4.3 Numeric Conversion Semantics | Implemented (bounded profile) | `from_*`/`to_*` conversions cover `i32`/`f32`/`f64`; unsigned arithmetic is modular and uses unsigned division/comparison. Strict replay math is Q16.16 through compiler-lowered `fixed32_*` intrinsics with wrapping overflow and toward-zero rounding. Ordinary floats remain explicitly outside cross-architecture bit-determinism guarantees. |
| 4.4 Local Type Inference | Implemented | Local inference for `let name = <expr>` is supported; typed `let name: Type = ...` is supported. |
| 5. Operators and Expressions | Partial | Implemented for `i32`/`f32`/`f64`/`bool` forms required by current samples/tests. |
| 6. Declarations and Statements | Partial | `let`, `global`, assignment, `if/else`, `for`, `foreach`, `return`, `continue` are supported in the Rust pipeline. Unsupported shapes fail deterministically; no target substitutes or fallback bodies are emitted. |
| 6.5.1 `for` loop (required init/condition/step) | Implemented | Omitting any of the three `for` header segments is rejected (init is required, condition is required, step is required). |
| 6.5.5 `continue` | Implemented | Supported and enforced as loop-only. |
| 6.7 Compile-Time Constants | Implemented (bounded profile) | Flat constants and one-level typed groups share source-aware resolution. Qualified members work in existing constant contexts across JIT/AOT/Wasm; groups create no runtime storage. Strings retain literal view initializers. Formatter, highlighting, completion, hover, references, and rename support groups. `AssetPaths` asset-folder constants provide `count()` and `path(index)` across JIT/AOT/Wasm; the browser playground supplies no asset listing, so it cannot compile them. |
| 7. Functions and Calls | Partial | Function declarations and calls are stable; receiver-form and overload resolution produce exact function-identity graph edges shared by reachability and patch planning. |
| 8. Enums | Implemented | Enums are used by samples and supported by Rust lowering. |
| 9. Modules and Imports | Implemented | `import` and project-local module resolution are implemented. |
| 10. Testing Construct | Implemented (JIT test/replay profile) | `.test.stasis` discovery/execution and schema-v1 saved-state headless scenarios run through the normal JIT compiler. Runtime replay stores a sparse non-default initial simulation snapshot, exact-bit HostFrame diffs, and post-render state hashes, then rebuilds input and verifies normal tick/render execution. AOT test execution parity is not a current priority. |
| 11. Memory Model | Partial | Static globals and deterministic layout are central. Remaining gaps are mostly around richer compile-time enforcement and diagnostics, not basic execution. |
| 12. Runtime Boundary and Extern | Partial | Host-set profile/registry plumbing exists. Required-host extraction/diagnostics are tracked separately (not complete). |
| 12.2 Optional Plugin Libraries | Deferred (Out of Scope) | Plugin libraries are explicitly out of scope for the current release approach; do not plan features around them right now. |
| 13. Tick Policy | Implemented | Tick-based semantics are supported and used by the runtime loop. |
| 14. Incremental Compilation and Hot Swap | Partial | Development hot-swap is implemented (JIT). Production AOT is the release approach; it should run the same games as JIT, but "AOT parity" is still being hardened and is explicitly tracked as a release goal. |
| 15. Swap Hook | Implemented | `on_code_swap()` exists and is invoked on successful commits. |
| 16. Diagnostics | Partial | Diagnostics exist but need continued hardening for determinism and coverage. |
| 17. Development Target | Partial | JIT dev is solid. AOT prod exists and is the release path, but still needs parity hardening and explicit speed/size optimization work for shippable builds. |
| 18. Status Note | Implemented | Current direction is accurately represented. |

## Release-Oriented Notes (JIT vs AOT)

- **Release approach**: Cranelift AOT is the production/release backend; JIT is for development/watch/hot-swap.
- **AOT parity requirement**: AOT must run the same sample games as JIT (notably `samples/brickout_revenge/brickout_revenge_v1.stasis`).
- **Quality gate**: Brickout Revenge v1 compiles through the production AOT engine-bundle path in the default test suite; unsupported lowering is a compile error.
- **Not in scope**: optional plugin libraries and alternate compiler tracks outside the Rust pipeline.
