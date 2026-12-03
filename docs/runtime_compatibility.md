# Runtime compatibility

Stasis source-language behavior, the standard library, and compiler-facing APIs are the game developer compatibility surface.

Generated command buffers, host bindings, renderer internals, packaged provenance, and other post-compilation artifacts are evergreen and current-only while Stasis is in alpha. They must be rebuilt and shipped together from the same toolchain revision. The render command header keeps an explicit version field so a mixed build fails immediately with an actionable incompatible-version diagnostic; it is not a backward-compatibility switch.

Command trace values and generated evidence schemas or values are current-build diagnostics, not cross-release compatibility promises. Tests may assert structural semantic relationships within one build, such as nonzero traces, stable traces for an unchanged scene, or changed traces after a semantic input change; they must not freeze generated numeric evidence across releases.

Downstream hosts accept only the canonical current render version and exact canonical buffer capacities. When the render contract changes, update the compiler, generated artifacts, native/Web/Android hosts, fixtures, and package provenance in lockstep. Do not add compatibility branches for older downstream render schemas.

WebAssembly collection views use ABI version 2. A scalar view argument or result is
an opaque compiler-issued handle, never a linear-memory byte offset. Web packages
publish `collectionViewAbiVersion`, modules export
`__stasis_collection_view_abi_version`, and the browser requires both values to
match its runtime before calling guest code. This deliberate fail-fast check means
an older module, package config, or JavaScript host must be rebuilt as one unit;
mixed v1/v2 artifacts are unsupported.

## CPU requirements of ahead-of-time builds

Ahead-of-time builds for x86-64 (desktop release builds and the Android x86-64 target) use a fixed
instruction-set level: the x86-64 baseline plus SSE3, SSSE3 and SSE4.1. That means Intel CPUs from
2008 (Penryn and later) and AMD CPUs from 2011 (Bulldozer and later). The level is set by the
compiler (`AOT_X86_64_FEATURES`), not detected from the machine that runs the build, so the same
source produces the same requirement everywhere.

On desktop, startup code checks for SSE4.1 before any guest code runs, and stops with a message on
stderr if the CPU lacks it. Registering global state makes the check, and a program that uses string
literals calls `stasis_aot_require_cpu`. A program with no global state and no string literals is not
checked. The Android x86-64 ABI already guarantees a higher level, so that target has no check.

ARM64 builds use the base ARMv8-A instruction set. The development JIT compiles for the machine it
runs on and is not covered by this section.
