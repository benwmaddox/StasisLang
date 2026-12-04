# Stasis Language Specification

This document is the language-level specification for Stasis.
It is aligned with:
- `docs/live-compilation-prd.md`
- `docs/build_checklist.md`
- [`docs/deterministic_live_simulation_roadmap.md`](deterministic_live_simulation_roadmap.md) for the cross-cutting deterministic live simulation product promise and capability gates
- `docs/spec_implementation_status.md` (spec section -> Rust implementation status table)
- `docs/android_workshop_prd.md` for Android workshop product/editor requirements

The focus is deterministic simulation/game logic with static memory, in-process incremental compilation, and safe hot swap.

## 1. Overview

Stasis is a statically allocated language with explicit behavior.

Core direction:
- Single process runtime.
- In-process Cranelift JIT for development.
- Cranelift AOT for production builds.
- File-level incremental compilation.
- Symbol-level reachability pruning before lowering (functions + struct metadata).
- Reachability roots: lifecycle entries present in the program (`main`, `tick`, `render`)
  and host-required exported entries. Development compilation additionally roots the
  zero-argument `on_code_swap(): void` callback. Packaged releases neither implicitly
  root nor export this callback; ordinary explicit calls retain their resolved function
  and dependencies. Graphics construction and platform restoration remain host lifecycle work.
- Hot swap only between ticks.
- Rust host/runtime with a Rust-implemented compiler pipeline.

## 2. Core Principles

- Static global memory only.
- No hidden allocation and no hidden copies.
- AoS source syntax lowered to SoA storage.
- Deterministic behavior and deterministic layout.
- Explicit side effects and assignment.
- Receiver-form callable style preferred.
- Tick-based simulation semantics.

## 3. Lexical Structure

### 3.1 Identifiers

```text
[_a-zA-Z][_a-zA-Z0-9_]*
```

### 3.2 Literals

- Integer literal (base 10): `123`
- Float literal: `123.0`, `0.5`
- Boolean literal: `true`, `false`
- String literal: `"text"`
- Backtick literal (test names): `` `name` ``

### 3.3 Keywords

```text
struct enum global function extern test return let if else for foreach in import
```

Additional reserved keywords may be introduced later.

## 4. Types

### 4.1 Primitive Types

```text
u8 u16 u32 i32 i64 f32 f64 bool void
```

`i64` is a signed 64-bit integer lane for values only: locals, parameters,
returns, literals, arithmetic, comparison, bitwise operations and shifts. It
cannot be stored in globals, arrays, struct fields or extern signatures, and it
never mixes implicitly with other lanes. Convert explicitly with `i32_to_i64`,
`u32_to_i64` (widening) and `i64_to_i32` (wrapping to the low 32 bits). An
unsuffixed literal takes the `i64` lane from its context. Division or remainder
by zero, and `i64::MIN / -1`, trap. A shift count is reduced to its low 6 bits;
`>>` is arithmetic. Host exports do not yet accept or return `i64`.

### 4.2 Composite Types

- Fixed-size arrays: `Type[N]`
- Structs: `struct Name { ... }`
- Enums: `enum Name { ... }`
- Strings:
- `utf8[N]`
- `ascii[N]`
- `string` (alias for UTF-8 string type in current runtime conventions)
- `string[N]` (alias form for compatibility)

### 4.2.1 String Layout and Invariants

String-like storage is fixed-layout and deterministic.

`Type[N]` layout:
- header `max_length: i32`
- payload `elements[N]`

A function-local primitive-scalar declaration without an initializer, such as
`let samples: i32[9];`, owns its fixed storage. The supported element types are
`i32`, `bool`, `u8`, `u16`, `u32`, `f32`, and `f64`. Named-struct and other
composite local fixed arrays remain compile errors. The declaration allocates
a new payload for that invocation and zero-initializes every element each time
execution reaches the declaration. Recursive calls, nested calls, and later
invocations therefore cannot alias or retain that storage. The storage lives
until its declaring invocation returns; it is not process-global scratch and
does not escape as a durable address.

Owned local fixed storage is direct-only in this language version. The local
array name cannot be returned, assigned or initialized as another collection,
or passed to a fixed-array or `Type[]` parameter. Such uses are compile errors
on every backend. Use caller-backed global or field storage when a function
must receive a `Type[]` view; fixed-to-view compatibility for that existing
backed storage is unchanged.

This ownership rule does not change borrowed collections. A `Type[]`
parameter or local view continues to refer to caller-provided fixed storage,
and an initialized collection binding retains the source collection's view
semantics. Direct indexing and `foreach` over owned local fixed arrays use the
same fatal bounds contract as global and borrowed fixed storage.

For `array[index] op= rhs`, the index and prior element value are evaluated
exactly once before `rhs`; the resulting value is then stored at that original
index. Side effects in `rhs` cannot retarget the write.

Ordinary arrays expose `.max_length` as their declared capacity. `.length` reads and
writes are rejected for both fixed arrays and array views: logical array lengths
are not supported yet. Programs that track a used prefix must maintain a separate
count explicitly and use `.max_length` for capacity loops. String logical-length
properties remain supported.

Header access:
- Header fields are accessed via built-in properties (e.g. `.max_length`, `.length`, `.char_length`), not by indexing into the header.
- Negative indices are not allowed in source-level collection indexing.
- Access outside a fixed array's declared `0..max_length` range is a fatal runtime error. Reads do
  not synthesize a default value and writes are not silently ignored.
- JIT host backing may be rebound between guest execution windows only when it remains at least as
  large as the compiled fixed-array declaration. Layout changes invalidate dependent compiled
  functions through the normal selective-generation contract before new bounds become active.
- A compiler-proven index range may omit the runtime check. The fatal semantics remain the fallback
  whenever the proof is absent.

`Type[]` call-site compatibility:
- A `Type[]` parameter is a view/reference type and may accept storage values with different fixed capacities (`Type[N]`, `Type[M]`, ...).
- The storage header still carries `max_length` so bounds metadata remains available at runtime.
- Reads of `.max_length` through a statically named fixed collection are compile-time constants. Views
  retain runtime `.max_length` metadata because their capacity belongs to the referenced collection.
- A struct field cannot store `Type[]` or another view type. Fields that own
  collection storage must declare a fixed capacity such as `Type[N]`; borrowed
  views remain parameters or locals.

`ascii[N]` layout:
- header `byte_length: i32`
- header `max_length: i32`
- payload `bytes[N]`

`utf8[N]` layout:
- header `byte_length: i32`
- header `max_length: i32`
- header `char_length: i32`
- payload `bytes[N]`

Rules:
- `ascii[N]` payload bytes must be valid single-byte ASCII.
- `utf8[N]` payload bytes must be valid UTF-8.
- For `utf8[N]`, `char_length` must match decoded character count.
- `ascii[N]` allows direct payload byte writes; written bytes must remain in ASCII range (`0..127`), and header values must remain consistent.
- `utf8[N]` payload mutation must go through checked helper APIs (direct raw-byte mutation is not allowed in source-level semantics).
- Mutations must keep header values synchronized with payload contents.
- Invalid updates that break these invariants are compile-time errors (when statically known) or runtime errors through checked runtime helpers.

The standard library formats numeric values directly into caller-owned text
storage. The overloaded receiver API is `from_i32(dst, value)` for either an
`ascii[]` or `utf8[]` destination, and `from_ascii(utf8_dst, ascii_src, limit)`
for an explicit ASCII-to-UTF-8 copy. The destination type selects the matching
`from_i32` overload; `ascii[]` and `utf8[]` are distinct types for arguments,
typed lets, assignments, and returns. They are not implicitly compatible in
either direction. Use `from_ascii` for ASCII-to-UTF-8 copies.
Use these same names as receiver methods, for example
`ascii_value.from_i32(value)` or `utf8_value.from_ascii(ascii_value, limit)`.
The action-only receiver API rename is source-breaking; the removed prefixed
public names have no compatibility aliases. See
[`receiver_api_migration.md`](receiver_api_migration.md) for the complete
mapping. `ascii_from_i32`, `utf8_from_i32`, and `utf8_from_ascii` are internal
implementation helpers and are not supported source aliases.

The text-buffer helpers also provide:

- The `ascii[]` `from_i32(dst, value)` overload replaces the logical contents with the complete
  decimal `i32`; `append_i32` appends it. `push_i32` remains the
  existing append helper; it delegates to checked append and ignores the
  rejection result.
- The `utf8[]` `from_i32(dst, value)` overload replaces its buffer with the decimal
  `i32`. The emitted bytes are ASCII, so byte and character lengths are equal.
- Both `from_i32` receiver overloads and their function-form calls require
  room for all characters plus a trailing NUL. On rejection they preserve the
  buffer payload and metadata.
- `from_f32_fixed(dst, value, decimals)` and
  `append_f32_fixed` accept every finite binary32 value and a precision
  from `0` through `6`. They emit exactly that many fractional digits, round
  the exact binary32 value halfway away from zero, and normalize a negative
  result that rounds to zero to unsigned zero text.
- `pad_left(dst, width, fill)` prepends an ASCII byte until the requested
  final character count is reached. A width no greater than the current length
  is a successful no-op.

These checked helpers return the resulting logical length on success and `-1`
on rejection. They reject insufficient space for the complete result and its
trailing NUL; fixed formatting also rejects NaN, infinity, and an unsupported
precision; padding rejects a negative width and, when padding is needed, NUL or
non-ASCII fill bytes. Rejection leaves both the header and every payload byte
unchanged. Successful formatting and padding that grows the text write one NUL
at `dst[result_length]` and do not touch later bytes. Padding to a width no
greater than the current length preserves all existing bytes, including the
existing terminator. An `ascii[N]` holds at most `N - 1` formatted characters. The
longest supported formatted value is negative maximum finite `f32` at six
decimal places: 47 characters, requiring `ascii[48]`.

Stasis has no source-level `i64` type, so the standard library exposes no
`i64` text formatter.

#### Bulk byte operations

`memory.stasis` declares operations over the range `data[at]` through
`data[at + count - 1]`, callable in receiver form:

- `data.index_of_byte(at, count, value): i32` is the index of the first byte
  equal to `value`, or `-1`.
- `data.index_of_non_ascii(at, count): i32` is the index of the first byte of
  128 or more, or `-1`.
- `data.fill_bytes(at, count, value): void` sets every byte of the range.
- `data.copy_bytes(at, source, source_at, count): void` copies `count` bytes
  from `source[source_at]` to `data[at]`, as a move when they overlap. Both
  ranges follow the rules below, and both are checked before anything is
  written.

The returned index counts from the start of `data`, not from `at`.

`data` must be global byte storage: a global `u8[N]`, `ascii[N]` or `utf8[N]`,
or such a field of a global struct. The whole range is checked once, before any
byte is read or written. `at < 0`, `count < 0`, a range past the capacity, or a
string literal or other storage is a fatal runtime error. This differs from a
byte loop, which would write the elements before the failing one. An empty
range, including one at the capacity, is valid.

The range is bounded by capacity, not by a text buffer's logical length.
`fill_bytes` is meant for `u8[]`; using it on `ascii` or `utf8` storage does not
maintain their header or encoding invariants.

Native builds call the runtime. Web modules generate each operation inside the
module and import nothing for them. Calling one is how a program opts into a
newer Wasm feature: the two scans require SIMD, and `fill_bytes` and
`copy_bytes` require bulk memory. A program that calls none requires neither.

The lower-level `sys_memcpy_u8` and `sys_memmove_u8`, used by `mem_copy_u8` and
text drawing, are lenient rather than fatal: a source index outside the source
reads as 0, a write outside the destination is dropped, a count of zero or less
copies nothing, and overlapping ranges behave as a move. A string literal may be
the source. Web modules perform this copy themselves with a loop that uses no
newer Wasm feature, so using it, or drawing text, adds no browser requirement.
Use `copy_bytes` to opt into the faster bulk memory copy.

### 4.2.2 Generic Types and Compile-Time Value Parameters

Generic structs declare ordered type and compile-time value parameters. A
function may use those names only when its first parameter is an application of
that generic struct:

```stasis
struct Buffer<T: type, N: i32> {
    count: i32;
    values: T[N];
}

function capacity(self: Buffer<T, N>): i32 {
    return N;
}
```

`T: type` is substituted with a concrete supported type. `N: i32` is a checked,
compile-time signed 32-bit value, not a runtime parameter and not inherently an
array capacity. Value arguments may use literals, named constants (including
qualified group members), enclosing generic values, parentheses, unary signs,
and checked integer `+`, `-`, `*`, `/`, and `%` expressions. They also support
integer bitwise complement `~`, bitwise `&`, `^`, and `|`, and shifts `<<` and
`>>`; these compile-time
expressions use the `i32` value domain. Parenthesize a shift expression inside
a generic application so its closing `>` is unambiguous, for example
`Bits<(1 << 3)>` or `Bits<(8 >> 1)>`. Overflow, division by zero, and an invalid
substituted fixed-array extent are diagnostics. Ordinary runtime parameters
remain runtime values.

Generic applications use angle brackets only in type positions. Function calls
never accept explicit generic arguments. Free and receiver spelling resolve to
the same canonical function:

```stasis
global samples: Buffer<f32, 128>;
let free_size: i32 = capacity(samples);
let receiver_size: i32 = samples.capacity();
```

The concrete first argument binds the generic struct's declared parameters.
Names used only by later parameters, the return type, body, or a raw `T[]` view
are not implicit generics. Function-owned `<...>` declarations and both
`f<T>(...)` and `f::<T>(...)` calls are migration diagnostics. Conflicting or
ambiguous receiver bindings are compile-time errors.

Each specialization has nominal identity based on its defining declaration and
canonical ordered arguments. Equal evaluated value expressions share identity;
different arguments do not. Generic parameter names are alpha-renamed by their
ordered declaration slots, so renaming a parameter and its receiver-bound uses
does not change concrete specialization identity. Equivalent qualified generic-
or ordinary-struct type spellings resolve to the same defining declaration
before identity is computed. Generic structs use the existing concrete layout,
alignment, fixed-array header, SoA field-path, backing, and state-inspection
rules. Generic syntax never adds allocation, resizing, runtime array length, or
implicit deep copies. Struct and element parameters remain caller-backed views.

Operations depending on `T` are checked after substitution by the ordinary
semantic checker. Generics do not add traits, implicit operators, conversions,
memcpy, or field contracts. Generic enums, aliases, generic parameter
defaults, variadic and higher-kinded parameters, runtime value arguments,
non-`i32` value parameters, and arbitrary unsupported composite copies are
deferred.

The current reference coverage and backend boundary are recorded in
[`docs/generics.md`](generics.md). Bounded named-struct arrays use caller-backed
views in JIT, native AOT, and internal Wasm calls. Stored views and named-struct
returns are rejected by the shared frontend; no aggregate is silently copied
or returned across an internal, lifecycle, host, or generated-wrapper boundary.

### 4.2.3 Scalar Struct Field Defaults

Struct and global-block fields may declare a compile-time scalar initializer
after their type, before the terminating semicolon:

```stasis
enum MovementMode {
    Idle = 0,
    Moving = 1,
}

struct AgentSettings {
    health: i32 = 100;
    speed: f32 = 0.1;
    enabled: bool = true;
    mode: MovementMode = MovementMode.Idle;
    retries: i32;
}
```

The initializer is checked against the declared field type. Supported
expressions are numeric and boolean literals, enum variants, visible typed
scalar constants (including qualified scalar group members), and constant-only
arithmetic or bitwise expressions handled by the compile-time scalar evaluator.
Enum defaults must name a member of the field's declared enum. Calls, reads of
mutable runtime state, strings, and side effects are compile-time errors with a
source location. Generic arguments are
substituted before a specialized field default is evaluated. Fixed-array,
view, and named-struct field initializers are outside this scalar feature.

Defaults initialize scalar storage owned by a global struct or by a
struct-backed fixed collection. Nested struct fields are expanded recursively;
each scalar leaf in a struct collection becomes a SoA lane and receives the
field default for every newly provisioned element. A field without an
initializer retains its existing zero initialization. An explicit write after
storage is created replaces the stored value normally. Local named-struct
bindings remain views of owner storage and do not create a second instance or
replay field defaults.

Supported paths include global state reached through nested non-array structs
and fixed arrays of structs with materialized scalar lanes. A fixed array of
structs nested inside an outer struct-backed collection may not have allocated
scalar lanes for its element fields. If an explicit default in that shape would
be dropped (for example, `actors.cells.hp`), `Compiler.check` and JIT
compilation reject it; a defaulted type that is not used through that shape is
still valid. This feature does not create missing nested-array storage.

Field defaults are initialization metadata, not part of `StateLayout` or its
compatibility digest. A new activation or fresh native/Wasm instance uses the
declared defaults. A default-only source edit does not reset existing live
state. During explicit state migration, compatible fields are copied, while a
new field or a newly grown collection lane range uses the incoming declaration
default; fields with no initializer still use zero.

### 4.2.4 Struct Literals

A struct literal writes every field of existing struct storage in one
statement:

```stasis
state.scratch_line = Line { x1: 0.0, y1: 0.0, x2: 1.0, y2: 1.0, r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
state.lines.append(state.scratch_line);
state.agents[i] = AgentSettings { health: 50 };
```

- A literal is only the right side of a plain `=` assignment whose target is
  existing struct storage: a global struct, a struct field of one, or an
  element of a struct array. Struct data lives in global structs, so a literal
  never creates hidden storage. A literal in a `let` initializer, call argument,
  `return`, condition, or compound assignment is a compile-time error.
- Each named field is stored from its expression. Each omitted scalar or enum
  field stores its declared default (section 4.2.3), or zero when it has none.
  An omitted enum field stores the member that has that value; if the enum has
  no such member, the literal must name the field.
  An omitted nested struct field is filled the same way; a nested struct field
  may also be given its own literal (`Segment { from: Point { x: 1 } }`).
- Fields may be named in any order. Naming a field twice, naming a field the
  struct does not declare, or using an unknown struct name is an error.
- Array and text fields cannot be reset by a literal; a literal of a struct with
  such a field must name it.
- A field expression must not read the target being assigned, since fields are
  stored one at a time. Copy the value first when it depends on its own old
  contents.

A literal compiles to one store per field, in declaration order, with no
temporary copy.

### 4.3 Numeric Conversion Semantics

Unsigned integers use exact fixed-width storage: `u8` is 1 byte, `u16` is 2 bytes, and
`u32` is 4 bytes. Function parameters and returns use a zero-extended 32-bit ABI lane.
Arithmetic in a declared unsigned target wraps modulo `2^N`; division, remainder, and
ordering comparisons are unsigned. Integer literals assigned to an unsigned target must
fit its range. `i32` remains signed two's-complement with signed division and remainder.

Numeric conversion helpers use receiver-form methods in two categories:

`from_*` conversions (mutating target):
- Assignment-like operations that write into receiver target.
- Statement-style side-effect operations.
- Example: `f32Value.from_i32(i32Value);`

`to_*` conversions (pure value):
- Pure operations on basic numeric types.
- Expression-safe and can be used in declarations and initializers.
- Example: `let alpha: f32 = ticks_i32.to_f32();`

Example:

```stasis
let ticks_i32: i32;
let alpha: f32;

ticks_i32.from_u32(DebugUI.swapFlashTicks);
alpha.from_i32(ticks_i32);
alpha /= 180.0;
```

Equivalent initializer style:

```stasis
let ticks_i32: i32 = DebugUI.swapFlashTicks.to_i32();
let alpha: f32 = ticks_i32.to_f32();
alpha /= 180.0;
```

### 4.3.1 Deterministic Fixed-Point Intrinsics

Strict cross-target gameplay math uses signed Q16.16 values carried in `i32`. The
following compiler intrinsics emit integer Cranelift operations in both JIT and AOT:

- `fixed32_from_i32(value)` converts an integer by shifting left 16 bits.
- `fixed32_from_ratio(numerator, denominator)` creates a Q16.16 ratio.
- `fixed32_mul(left, right)` multiplies two Q16.16 values.
- `fixed32_div(left, right)` divides two Q16.16 values.
- `fixed32_to_i32(value)` discards the fractional part.

All division and conversion rounding is toward zero. Results wrap to the low 32 bits;
division by zero traps. The representable range is `-32768.0` through
`32767.9999847412109375`, in steps of `1 / 65536`. These rules are independent of host
floating-point modes and are the strict deterministic numeric profile for replayable
simulation.

Ordinary `f32` and `f64`, including `sin_fast` and `cos_fast`, remain the
platform-floating profile. JIT and AOT share lowering and are tested for same-target
parity, but bit-identical results across CPU architectures are not claimed. Code that
requires cross-architecture replay must keep simulation state transitions on integer or
Q16.16 operations and may convert to floating point only at the presentation boundary.

### 4.4 Local Type Inference

Local `let` declarations may omit explicit type annotations when type can be inferred from initializer/context.

Examples:

```stasis
let count = 0;      // inferred as i32
let alpha = 0.5;    // inferred as f32
let hp: u8 = 0;     // explicit narrow type remains supported/required when needed
let enemy = state.enemies[0]; // inferred from indexed expression when unambiguous
```

Rules:
- If type annotation is omitted, initializer is required.
- If type annotation is provided, it is authoritative.
- Local variable bindings must not shadow any already-visible local binding name (including parameters, `for`-init `let` bindings, and `foreach` item/index bindings); shadowing is a compile-time error.
- Narrow integer types should be explicitly annotated when required by layout/ABI (`u8`, `u16`, etc).
- Struct/array element expressions can infer local type when source type is uniquely known.
- Example: `let enemy = state.enemies[0];` infers `Enemy` element view/reference type.
- A binding inferred from an element expression aliases that element; it is not an implicit copy.
- For primitive locals, `let b = a;` copies the primitive value.
- For struct/element references, `let b = a;` binds another alias to the same referenced element.
- If inference has multiple valid candidate types, declaration is rejected with an ambiguity diagnostic and requires explicit annotation.
- Numeric literal defaults are deterministic:
- integer literals infer as `i32` by default
- floating literals infer as `f32` by default

## 5. Operators and Expressions

### 5.1 Arithmetic and Comparison Operators

Arithmetic and comparison are infix only:
- `+ - * / %`
- `< <= > >= == !=`

Method-style arithmetic/comparison forms are not part of the language surface.

`==` and `!=` on text (`string`, `ascii` or `utf8`) compare contents: equal `.length`, then equal bytes.
Text compares only with text, and the ordering operators reject it.

### 5.2 Integer Bitwise and Shift Operators

Integer bitwise operators are `&`, `^`, and `|`; unary `~` complements every
bit in its integer lane. Shifts use `<<` and `>>`. These operators accept only
the builtin integer lanes `u8`, `u16`, `u32`, `i32`, and `i64`; booleans, floating
point values, and named types are not integer lanes.

Bitwise binary operands for `&`, `^`, and `|` must use the same lane, and the
result keeps that lane. An unsuffixed integer literal paired with a typed
bitwise operand takes that operand's lane when it is representable there. When
no typed operand determines an expression's result lane, bare operands of
`&`, `^`, or `|`, a literal operand of unary `~`, and a literal shift's left
operand use an exact surrounding builtin integer result lane when one is
available; otherwise integer literals default to `i32`. A bare shift count
defaults to `i32` and does not inherit the left operand's lane. The result
context lets `~0`, `1 | 2`, and `1 << 8` produce `u8` values when assigned to
`u8`; it propagates through literal-only trees, so `(1 | 2) << 8` also
produces the `u8` value `3`. Out-of-range contextual literals such as `-1` in
a `u8` bitwise operand are errors. Generic compile-time value expressions
remain in the signed `i32` domain.

The left shift operand determines a shift's result lane. The right operand may
be any builtin integer lane, independent of the left lane. Before either shift,
the count is reduced to its low 3, 4, or 5 bits (`count & (width - 1)` for an
8-, 16-, or 32-bit left lane). A negative count uses the low bits of its
two's-complement representation. Left shifts discard bits beyond the result
lane. `>>` is arithmetic for signed `i32` and logical for unsigned lanes.
Narrow-lane bitwise, complement, and shift results are reduced to their
declared width.

Bitwise operators do not have compound-assignment forms. The assignment
operators remain `=`, `+=`, `-=`, `*=`, `/=`, and `%=`.

### 5.3 Logical Operators

Logical operators are:
- `&&`
- `||`
- `!`

Semantics:
- `&&` and `||` are short-circuit operators with left-to-right evaluation.
- `!` is unary logical negation.
- Operands for logical operators must be `bool`.
- Logical operator results are `bool`.

### 5.4 Assignment Operators

Assignment is infix:
- `=`
- `+= -= *= /= %=`

### 5.5 Precedence

Infix operators follow C-like precedence, from tighter to looser:
- unary operators, including `!` and `~`
- multiplicative: `* / %`
- additive: `+ -`
- shifts: `<< >>`
- relational: `< <= > >=`
- equality: `== !=`
- bitwise AND: `&`
- bitwise XOR: `^`
- bitwise OR: `|`
- logical AND: `&&`
- logical OR: `||`
- assignment: `= += -= *= /= %=`

For example, `flags & mask == expected` parses as `flags & (mask == expected)`;
write `(flags & mask) == expected` when the comparison applies to the masked
value.

## 6. Declarations and Statements

### 6.1 Variable Declarations

```stasis
let x: i32;
let y: i32 = 10;
let z = 10;
let t = 0.5;
let enemy = state.enemies[0];
```

Rules:
- `let name: Type;` is allowed.
- `let name: Type = expr;` is allowed.
- `let name = expr;` is allowed and uses inference.
- `let name;` is invalid.

### 6.2 Globals

```stasis
global State {
    score: i32;
}
```

All persistent data lives in global memory.

### 6.3 Assignment

```stasis
State.score = 5;
State.score += 1;
let enemy = state.enemies[0];
enemy.hp -= 1;                  // mutates state.enemies[0]
state.enemies[1] = state.enemies[0]; // explicit struct value copy
```

Rules:
- Assignment is explicit and may perform explicit value copies.
- `let enemy = state.enemies[0];` binds an element view/reference alias.
- Assigning directly to a reference/view local or parameter binding (for example `enemy = state.enemies[1];`) is not allowed.
- To change underlying referenced data, mutate fields/elements through the binding (for example `enemy.hp -= 1;`).
- `state.enemies[1] = state.enemies[0];` copies source struct value into destination struct value.
- For SoA-lowered struct arrays, struct copy assignment lowers to per-field writes at source and destination indices.

### 6.4 Control Flow

```stasis
if (condition) {
    // ...
} else if (otherCondition) {
    // ...
} else {
    // ...
}
```

Rules:
- `else if` is supported as a direct language form.
- `else if` chains are evaluated top-to-bottom; the first `true` branch executes.
- `else` is optional.
- If no branch condition is `true` and no `else` is present, control falls through.

### 6.5 Looping

Stasis includes `for` and `foreach`.

For full-array traversal in ascending index order, prefer `foreach` and access
the current element through its binding. Use the indexed form when the body
also needs the element index. This expresses the array extent directly and
gives the compiler a known iteration range for bounds-check proofs. Actual
check elimination depends on the backend and access path; `foreach` does not
guarantee that every access is emitted without a bounds check.

This is a recommendation, not a language requirement. Use `for` when the
algorithm needs a used prefix, reverse traversal, a stride, or another explicit
range. `foreach` visits the entire declared capacity, so it is not a substitute
for a loop over a separately tracked logical count.

#### 6.5.0 Integer range proofs

The compiler tracks, within one function, the smallest and largest value each
integer local can hold. It follows constants, `.max_length` of statically named
collections, clamping `if`s such as `if (n > 64) { n = 64; }`, `+ - * / %` in
`i32`, and non-negative masks (`x & 63` lies in `0..=63` whatever `x` holds).
A `for` loop is counted when its init sets an integer local, its step adds or
subtracts a positive constant, its condition compares that local with `<`/`<=`
(upward) or `>`/`>=` (downward), the body never writes the index, and the bound
is not written in the loop. Inside the body the index then lies between its
start and the bound. A step that could wrap the index's type makes the loop
uncounted.

A statement that completes has passed every bounds check it always runs, so
after `values[index]` the local `index` lies in `0..values.max_length` until it
is next written. Accesses inside `if` branches and on the right side of `&&` or
`||` do not count, since they may not run. A second access with the same index
to a collection at least as large needs no check.

An index whose proven range lies inside the array omits its bounds check in JIT
and AOT. An unproven index on directly bound storage is checked with one
unsigned comparison: the sign-extended index, read as unsigned, is below the
length only when it is in range. The cost report (section 14.3.2) uses the same count as the loop's
iteration bound. Globals and parameters have no range, because other code can
change them, so a loop to `state.count` keeps its checks and has no bound
unless the function clamps a local copy first. Wasm still checks every
non-literal index.

#### 6.5.1 `for` loop

Canonical form:

```stasis
for (init; condition; step) {
    // body
}
```

Example:

```stasis
for (let i = 0; i < 10; i += 1) {
    total += i;
}
```

Alternative form with explicit narrow type:

```stasis
for (let i: u8 = 0; i < maxSlots; i += 1) {
    slots[i].active = true;
}
```

Rules:
- `init` runs once before the first iteration.
- `init` may be a declaration (`let i = 0` or `let i: i32 = 0`) or an assignment/expression (`i = 0`).
- `condition` is required, evaluated before each iteration, and must be `bool`.
- `step` is required and runs after each body execution.
- A variable declared in `init` is scoped to the loop (condition, step, and body).
- `init` declarations follow the general no-shadowing local binding rule.
- Omitting any of `init`, `condition`, or `step` is a compile-time error.
- `for` lowering is explicit control flow equivalent to:
- run `init`
- branch on `condition`
- execute body
- execute `step`
- repeat

#### 6.5.2 `foreach` loop (value form)

Value-only form:

```stasis
foreach (let enemy in enemies) {
    enemy.hp -= 1;
}
```

Primitive example:

```stasis
foreach (let value in scores) {
    value += 1;
}
```

Rules:
- Iterates left-to-right from index `0` to `N - 1` for fixed-size arrays `Type[N]`.
- `enemy` is an element view for the current index (not a detached copy).
- Writes through the element view mutate the underlying storage.
- Primitive element variables in `foreach` are also writable views; writes are write-through to backing storage.

#### 6.5.3 `foreach` loop (index + value form)

Stasis `foreach` supports an optional index binding alongside the element view.
Use this form when full-array traversal also needs the current index; needing
an index alone is not a reason to switch to `for`. The element binding comes
first and the index binding comes second:

```stasis
foreach (let enemy, i in enemies) {
    if (i == focusIndex) {
        enemy.hp -= 10;
    }
}
```

Rules:
- `i` is the current zero-based element index (type `i32`).
- `enemy` is the element view at `enemies[i]`.
- Iteration order is deterministic: `0 .. N - 1`.

#### 6.5.4 `foreach` lowering model (AoS syntax -> SoA storage)

`foreach` lowers to an index loop over the array extent.

Conceptual desugaring:

```stasis
for (__i = 0; __i < N; __i += 1) {
    // element view bound to array[__i]
    // original foreach body
}
```

For struct arrays lowered to SoA, field access inside `foreach` maps to field arrays at the loop index.

Example source:

```stasis
foreach (let enemy, i in enemies) {
    enemy.hp -= 1;
    enemy.transform.position.x += 2.0;
}
```

Conceptual lowered targets:
- `Enemy_hp[i] -= 1`
- `Enemy_transform_position_x[i] += 2.0`

Nested struct paths are flattened deterministically during lowering, and the current iteration index is applied at the array element dimension.

#### 6.5.5 `continue`

`continue` is supported.

Rules:
- Valid only inside `for` and `foreach` loops.
- Skips the remainder of the current iteration body.
- In `for`, control jumps to the loop `step` segment, then re-evaluates `condition`.
- In `foreach`, control jumps to the loop's index increment, then re-evaluates iteration bounds.

### 6.6 Return

```stasis
return;
return value;
```

### 6.7 Compile-Time Constants

Flat constants keep the form `const NAME: Type = expression;`. Related
constants may be declared in a one-level group:

```stasis
const SCANCODE {
    A: i32 = 4;
    B: i32 = SCANCODE.A + 1;
}
```

Every member has an explicit type and initializer. Member names are only
available through their group, including when one member refers to a sibling.
Members end with semicolons; the closing brace has no trailing semicolon.
Groups cannot contain nested groups. Members use the same supported types and
initializer rules as flat constants: `i32`, `u8`, `u16`, `u32`, `f32`,
`f64`, `bool`, nominal enum values, and string views (`ascii[]`, `utf8[]`,
or the existing `string` alias). String-view members require literal string
initializers; fixed-size string buffers are not constant declarations. Other
members follow the existing compile-time expression rules. Group members are
available wherever named
constants are accepted, subject to each consumer's existing type and
expression limits.

Constants do not create mutable variables. A group is only a compile-time name
namespace; it creates no runtime object, type, layout, storage, or reset state.
Flat constant behavior is unchanged. Duplicate top-level names within one
source file remain errors across groups, enums, structs, and flat constants;
duplicate group members are errors. Separate modules may use the same group
and member names.

Bare flat constants retain local-first visibility, and group members are never
injected into bare-name lookup. Qualified lookup preserves existing
lexical/value-root and module-alias shadowing rules. For a two-part name,
eligible module-qualified flat constants, group members, and enum variants are
considered; one distinct declaration resolves, and multiple distinct
declarations are ambiguous.

A `GROUP.MEMBER` group candidate uses a local group if present, or otherwise
the unique visible dependency owner. Multiple visible dependency owners are
ambiguous. Once a group owner is selected, a missing member is an error and
lookup does not fall back to another owner. `module.GROUP.MEMBER`, when
resolved through an import alias, selects the group in that exact imported
module. A known module or group root with a missing member is an error, not a
runtime-path fallback.

#### Asset folders

`AssetPaths` is a compiler-owned constant type that names every matching file
in one asset folder, so a game can choose an asset at runtime without listing
the files:

```stasis
const STICKERS: AssetPaths = asset_folder("assets/stickers", "*.png");

let n: i32 = STICKERS.count();
stickers[i].load_from(STICKERS.path(i), 128, 128);
```

`asset_folder(folder, pattern)` is allowed only as the initializer of an
`AssetPaths` constant, flat or grouped, with two string literals:

- `folder` is a forward-slash path below `assets/` (`assets/<name>[/<name>]`),
  relative to the project root, spelled with the exact case used on disk. It
  cannot contain `.` or `..` segments, empty segments, backslashes, or `:`.
- `pattern` is a file-name pattern with exactly one `*`. Matching is
  case-sensitive. Subfolders are not searched. Dot-files (such as `.DS_Store`
  and `.gitkeep`), `Thumbs.db`, and `desktop.ini` never match.
- Symbolic links and Windows junctions are not followed: a linked file is
  skipped, and a folder path that goes through a link is a compile error.

The compiler lists the folder at compile time. The result is the byte-ordered
list of `assets/...` paths. No matching file, more than 1024 matching files, a
missing folder, or a compile without a project root or supplied asset listing
is a compile error.

- `NAME.count()` is the number of files. It is an `i32` constant expression in
  function bodies. It is not available in array extents or other constant
  initializers.
- `NAME.path(index)` is a `string` equal to the literal for the file at the
  `i32` `index`. The index is evaluated once. An index outside
  `0 <= index < NAME.count()` is the same fatal bounds trap as an array access.
  The result must be used as a value.

`AssetPaths` has no runtime value. Locals, parameters, returns, struct fields,
globals, arrays, and extern signatures cannot have that type, and the constant
cannot be used except as the receiver of `count` and `path`.

Adding, removing, or renaming a matching file changes the program on the next
compile. Watch mode does not start a compile when files are added to, removed
from, or renamed in a listed folder (a removed file is only dropped from the
staged assets); save a source file afterwards. Changing the contents of a listed
file reloads it like any other asset. `count()` cannot size an array, so declare
arrays with room for the folder: an index past the array is the usual bounds
trap. See
`docs/asset_manifest.md` for packaging.

## 7. Functions and Calls

### Declared host exports

A concrete guest function can declare `@host_export(name)`, for example:

```stasis
function @host_export(set_access) configure(a: i32, b: i32, enabled: bool): void {
    if (enabled) { state.value = a + b; }
}
```

The declaration is a reachability root even when guest code never calls it. ABI v1
supports zero to three `i32`/`bool` parameters and `void`/`i32` returns. Arrays,
views, structs, floats, generic declarations and caller preconditions are rejected.
Extern declarations and fixed lifecycle functions cannot declare host exports.
Names must be ASCII identifiers unique across the complete imported program;
`main`, `tick`, `render`, `on_code_swap` and the `stasis_` prefix are reserved.

Every backend publishes `stasis_host_v1_<name>`. Source function identity and
`aot_fn_*` object symbols remain internal implementation details. Native bindings
use C calling convention and `int32_t` for both parameter types; a bool argument
must be exactly 0 or 1. No pointers or guest storage layouts cross this interface.
Generated `stasis_host_exports.h` and the bundle `host_exports` manifest record
ABI version, typed signature, stable symbol, source path and canonical SymbolId.
The existing lifecycle ABI and collection-view versions do not change.

Call exports after `main` and between ticks on the runtime thread. JIT hosts use
`invoke_host_export` with typed `HostValue` arguments. Android Workshop uses
`invoke_android_workshop_host_export`, which initializes `main` once before the
call. Packaged native/mobile hosts include the generated header and call the
stable symbol. Web hosts can set `window.STASIS_HOST_READY = async host => ...`
before loading the runtime; it runs after `main` and completes before the first
frame. Its `host.invoke(name, ...arguments)` adapter checks JavaScript integer and
boolean types; the same adapter is available as `window.STASIS_HOST` afterward.

Changing a published name or signature is an application ABI change: use a new
name and rebuild hosts/packages together. JIT rejects removal or signature changes
of an accepted export during a live swap, preserving the accepted generation.
Adding exports is allowed. Unknown ABI versions and duplicate or mismatched
manifest targets fail packaging. Stable symbols do not depend on source order,
compiler function IDs, or the source function's spelling.


### 7.1 Function Declaration

```stasis
function name(param: Type): ReturnType {
    // ...
}
```

For struct/element arguments, Stasis uses reference/view passing semantics (pointer-like behavior), not implicit by-value copies.

Reference/view bindings for struct/element parameters are not rebindable inside the callee:
- assigning to fields/elements through the parameter is allowed
- assigning a new reference target to the parameter binding is a compile-time error

#### 7.1.1 Struct View ABI (Lowering Model)

Struct and struct-element parameters lower to an explicit "struct view" ABI of three words:
- `base`, the address of the block that holds the instance (a pointer in native code, a memory
  offset in Wasm)
- `index: i32`
- `len: i32`, the block's element count

Interpretation:
- Single struct view (for example a global `pipe: Pipe` passed as `read_active(pipe)`):
  `base = pipe's address`, `index = 0`, `len = 1`. A whole struct is a block of one element.
- Array element view (for example `enemies[i]` passed as `damage(enemies[i], 5)`):
  `base = enemies' address`, `index = i`, `len = enemies.max_length`.

Field access on a struct view:
- A field is at `base + len * scale + index * row`, where `scale` and `row` are compile-time
  constants of the struct type (`docs/state_blocks.md`). An access is one load or store. Nothing
  is looked up by name or through a table.
- `index` is checked against `len` unless lowering has proven it.
- A fixed-array field `self.items[j]` is checked against the array's fixed length. An
  array-of-structs field `self.items[j].f` is a block inside the instance, addressed the same way.
- An array-of-structs parameter (`all: Enemy[]`) is the array's address and element count.
- A struct type with an instance outside any block, such as one that holds a pool, cannot be
  accessed through a view. That is a compile error.
- Creating an alias to an arbitrarily indexed element of a statically named fixed collection
  performs the fatal bounds check once. Every field load or store through that unchanged alias
  reuses the validated `{base, index, len}` instead of repeating the check. A compiler-proven
  index omits even the alias-creation check.

A host extern's struct parameter is one address per field (`docs/host_extern_arrays.md`).

Rationale:
- One signature accepts either a single global struct or an element of a struct array.
- A layout change re-lowers every function that bakes the changed offsets.

### 7.2 Receiver-Scoped Resolution

Function identity for receiver-scoped names is:
- function name
- parameter 0 type

Example declarations:

```stasis
function damage(self: Enemy, amount: i32): void {
    self.hp -= amount;
}

function damage(self: Hero, amount: i32): void {
    self.hp -= amount;
}
```

### 7.3 Call Forms

Preferred receiver form:

```stasis
enemy.damage(5);
hero.damage(5);
```

The receiver may be any global-backed struct view, including nested fields and
indexed elements:

```stasis
state.ui.aura.draw(24.0, 36.0, 255, 0);
state.enemies[i].damage(5);
meadows[style].gerbil.load_from("assets/gerbil.png", 3, 4, 320, 256);
```

A nested struct field is a struct view wherever its owner is one: a global,
a struct parameter (`self.sky.draw(...)`), an array element, a local view, or a
`foreach` item. Its block is a fixed offset into the owner's block
(`docs/state_blocks.md`) and keeps the owner's element index, so the owner's
bounds check applies.

An array-of-structs field of a struct view (`self.spare`, `self.rig.spare`, a
`foreach` item's field) can be passed to a `T[]` parameter or iterated with
`foreach`. Both reach the member's own storage inside the owner.

A local declared with an array-of-structs type (`let list: Rig[] = self.spare;`)
is another name for that array, not a copy: its address and element count. The
type must be written. The value is a global array of structs, an
array-of-structs field of a global struct or of a struct view, or another
array-of-structs local or parameter.
`foreach` and `.max_length` use the count the name currently holds. Assigning to
such a local or parameter with `=` retargets it, except inside a `foreach` over
that name, which is a compile error.

`target = source` between two struct values of one type (`self.a = self.b`,
`self.a = source`, `all[i].a = single.b`) copies every scalar field, nested
structs included. Both element indices are checked before the first store. Only
`=` applies. A copy into a struct view of a type that holds a fixed array is a
compile error. Assigning to a view local or parameter binding itself is still
not a copy (section 6.3).

Receiver-owned fixed arrays of named structs support scalar field reads and
writes, such as `self.bones[index].parent` and `self.bones[index].local_x`.
The receiver retains its owner's storage identity through nested calls. Indexed
access retains the fixed-array bounds contract in section 4.2.1. Selecting a
whole struct element forms a caller-backed scalar view for typed internal calls
and explicit field-wise indexed copies; it does not materialize a standalone
struct value or cross a host import, export, or return boundary.

Entry files should normally group application-owned mutable state beneath one
root global. Fixed host ABI globals are an explicit exception.

Function form remains supported indefinitely:

```stasis
damage(enemy, 5);
```

### 7.4 Arity Rule

Arity overloading is not supported.
If declarations share a function name and parameter 0 type, they must use the same parameter count.

Receiver-scoped declarations with different parameter 0 types may use their natural different arities. Resolution selects compatible candidates using the full argument count and types, including the receiver type.

### 7.5 Struct and Array Returns

Named-struct returns, including fixed or view arrays whose element is a named
struct, are not supported. This is a shared frontend rule for ordinary and
generic functions, methods, lifecycle functions, extern declarations, and
generated wrappers. Pass caller-backed struct storage as a parameter and return
a scalar or `void`. Struct-typed temporaries are not materialized as standalone
local value objects in Stasis.

### 7.6 Compiled Call Generations

Within one compiled JIT or AOT generation, every resolved Stasis-to-Stasis call is a direct call to
the callee in that generation. This includes recursion and mutually recursive functions. Runtime
lookup by function ID is not part of Stasis call semantics.

Only lifecycle and host-required exports cross the host boundary. Their signatures are stable ABI
contracts. Ordinary internal functions may be added, removed, renamed, or change signature during
a live edit because the compiler rebuilds every reachable caller in the same candidate generation.
The host must not retain any compiled entry address after the execution window that resolved it.

### 7.7 Internal discovery exposure

`@internal` marks a function or extern declaration as implementation-only for user-facing
discovery:

```stasis
function @internal decode_host_frame(): void { return; }
extern function @internal sys_memmove_u8(
    dst: u8[],
    dst_index: i32,
    src: u8[],
    src_index: i32,
    count: i32
): void;
```

Internal declarations compile, link, and resolve like any other declaration. Public wrappers may
call them, and exact definition, hover, and reference navigation remains available from an existing
call site. Completion, auto-import, workspace-symbol lists, palettes, generated public API catalogs,
and default AI symbol enumeration omit them outside their defining file. Files below stdlib
`internal/` and `testing/` directories receive the same discovery exposure by default.

This annotation controls discovery only. It is not source access control, an ABI rule, or a
confidentiality boundary; a caller that knows the declaration may still resolve it. Internal source
may also be present in a vendored project. A future module-access feature would be a separate
language contract.

### 7.8 Opt-in effect contracts

`@effects(...)` is an optional compile-time assertion on a function boundary. It follows the
existing function-attribute grammar:

```stasis
function @effects(state) tick(): i32 { update_game(); return 0; }
function @effects(graphics) render(): i32 { draw_game(); return 0; }
```

Unannotated functions remain valid. Helpers called from an annotated boundary do not need their own
annotations: the contract covers the complete resolved call tree, including imported and receiver-
form calls, overloads, recursion, and mutually recursive groups. Reads and local mutation are always
allowed. Successful compilation adds no runtime check.

Named regions are literal global paths. `state` permits writes anywhere below the global named
`state`; `state.enemies` permits assignment of that collection, its length and element storage, and
nested element fields, while rejecting writes to `state.player` or another global. Multiple regions
compose. Indexed and wildcard contracts such as `state.enemies[0]` and `state.enemies[*]` are invalid
because the named collection region already covers every element.

Host capabilities are `graphics`, `audio`, `storage`, `network`, `nondeterministic`, `platform`,
`memory`, and `code_swap`. Standard-library extern declarations provide authoritative capability
metadata. An extern without metadata is `unknown` and is rejected beneath every restricted
boundary. `graphics` includes writes to the compiler-owned graphics command buffers, and `platform`
includes writes to the compiler-owned window-request mailbox; neither capability permits an
application global with the same name. Parameter-relative writes are substituted at each resolved call
site; if the compiler cannot prove their global root, a restricted boundary rejects them.

Diagnostics identify the annotated boundary, rejected path or host capability, originating host
operation when applicable, and a causal function chain. Contract-only edits revalidate the existing
summary without changing runtime function identity or forcing code generation. Resolved-call, alias,
extern-metadata, and reachable-callee changes invalidate the aggregate before validation. JIT
candidates are checked before publication, so rejection leaves the prior generation active; JIT
and AOT use the same check.

`on_code_swap` is unannotated by default because migration policy is application-specific. When it
is annotated, it must explicitly name every state region and the `code_swap` capability needed to
restore invariants or call `reject_code_swap`. A future read-only refinement may narrow reads, but
reads require no annotation in this version.

## 8. Enums

Enums are named types that lower to integer values.

```stasis
enum State {
    Idle,
    Jump,
    Run,
}
```

Rules:
- Members default to sequential values from `0`.
- Members are separated by commas. The final comma is optional.
- Enum members can be explicitly assigned integer constants.
- Enum comparisons and assignments must be type-correct.
- Enum underlying type is `i32`.
- Explicit enum member values must be within `i32` range; out-of-range values are compile-time errors.
- No implicit enum <-> `i32` conversion is allowed. An enum value is only assigned to, returned
  as, passed as, or compared with its own enum type. Using an enum where an integer is needed
  (an `i32` target, arithmetic or bitwise operator, array index, or comparison with an integer)
  is a compile-time error, and so is storing an integer or another enum into an enum.
- Two values of the same enum compare with `==`, `!=`, `<`, `<=`, `>` and `>=`.
- Enum typed locals are valid and preferred for enum state:
```stasis
let phase: Phase = Phase.Play;
```
- Enum/integer conversion uses explicit conversion calls.
- Conversion surface: `enum_to_i32`, `enum_from_i32` and `enum_has_i32`.
- `enum_to_i32(value: EnumType): i32` returns the member's integer value.
- `enum_to_i32` is a compiler intrinsic with a stable call shape. Its one argument must be an
  enum value; the result is the member's integer value.
- `enum_from_i32(value: i32, fallback: EnumType): EnumType` returns the member of the fallback's
  enum that has integer value `value`, or `fallback` when no member has it. It never produces a
  value outside the enum, so loading a saved integer is safe:
  `phase = enum_from_i32(saved, Phase.Idle);`
- `enum_has_i32(example: EnumType, value: i32): bool` reports whether some member of the example's
  enum has integer value `value`. The example only names the enum:
  `enum_has_i32(Phase.Idle, saved)`.
- Both are compiler intrinsics; arguments are evaluated once, in order.

## 9. Modules and Imports

File is module.

Import syntax:

```stasis
import "relative/path/to/file.stasis";
import "/project/root/path/to/file.stasis";
```

Rules:
- Imports are resolved relative to the importing file.
- Imports beginning with `/` are resolved from the project root. The leading slash is project-root
  syntax, not an operating-system absolute path.
- Project-root imports may not contain empty, `.` or `..` path components and remain confined to
  the project root.
- Imported files are included once.
- Import graphs are compilation graph edges, not textual expansion.
- Import cycles are hard errors.
- Ambiguous references across modules must produce diagnostics.
- Disambiguation is explicit `module.symbol` only.
- `module` is the imported file basename (without extension).
- If multiple imports map to the same basename `module` name, compilation fails with a hard error.
- When a symbol name collides across imports, unqualified use is invalid and must be rewritten as `module.symbol`.

## 10. Testing Construct

Stasis supports language-level tests as specialized parameterless functions.
They use normal function bodies, calls, types, and compile-time checking. Their
display names, tooling discovery, result interpretation, and exclusion from
production builds provide the test-specific behavior:

```stasis
test `enemy takes damage`(): bool {
    return true;
}
```

Rules:
- Tests are discoverable by tooling.
- Tests are excluded from production builds.
- Test execution should be deterministic.
- Tests have no parameters or generic parameters and require a body. Accepted
  result types are `bool` and `string`: `true` or an empty string means success;
  `false` or a non-empty string means failure. A failure string describes the
  first violated expectation.
- Tests use ordinary function attributes after the `test` keyword, for example
  ``test @effects(state.world) `name`(): string``. Effect checking uses the same
  transitive call-tree restrictions as function contracts in section 7.8;
  helper contracts provide additional local restrictions.
- Tooling lowers test syntax to an ordinary function with a generated internal
  symbol and `@test("display name")` metadata, preserving its attributes,
  signature, and body. This metadata is an internal representation, not a
  required alternative source syntax.
- Runtime test discovery modes:
- entry-file mode: discover tests in the entry file only (no cascading import traversal)
- directory mode: discover tests in all `.stasis` files in the target directory (including root)
- Tests run in deterministic sorted natural path order (numeric path segments compare numerically, not lexicographically).
- Tests may call extern/runtime functions.

See [standard testing guidance](testing.md) for setup, normal system actions,
deterministic progression, receiver-form helpers, and behavioral expectations.

### 10.1 Headless Scenario Tests

Tooling may run schema-versioned scenario files beside language-level tests. A scenario uses the
normal JIT compiler and lifecycle entries; it is not a second language execution path.

Rules:
- `main()` establishes fresh state, then an optional saved-state map is applied.
- A bounded runtime snapshot is restored before each explicit property seed.
- `tick()` runs an exact bounded count without wall-clock pacing and without calling `render()`.
- Typed invariants are checked after every tick.
- Replay hashes cover compiler-owned simulation scalars and collections in deterministic path
  order with exact numeric bits.
- Host input snapshots, host request mailboxes, and graphics/audio command buffers are outside the
  simulation hash and cannot mutate gameplay state through the headless host.
- Failure evidence records the scenario, seed, tick, reason, and observed hashes.
- Cross-architecture hash claims require integer or Q16.16 simulation state; ordinary floating
  point remains the platform-floating profile defined in section 4.3.1.

### 10.2 Runtime Record/Replay

The development runtime supports schema-versioned replay sessions through the normal graphical
JIT lifecycle. Recording begins after `main()` and captures a sparse initial simulation snapshot:
only compiler-owned scalar and collection locations whose exact bits differ from the type default
are stored. Every completed tick records only exact-bit HostFrame changes from the prior full
snapshot and one simulation-state hash after `tick()` and `render()`.

Playback reconstructs the complete HostFrame by applying those changes in tick order, publishes it
before `tick()`, then runs `tick()` and `render()` normally. It never applies recorded gameplay
state per tick. The post-render hash must match or playback fails at the first divergent tick.
Graphics output and host/presentation buffers are excluded. Source, layout, toolchain release,
target, and HostFrame identities must match; live code, data, or asset reloads abort the session.
Ordinary floating-point replay retains the same-target profile from section 4.3.1.

## 11. Memory Model

- All persistent data is global.
- No dynamic allocation.
- No hidden copies (no implicit copy temporaries inserted by language semantics).
- Struct arrays lower from AoS syntax to SoA backing storage.
- An array of structs cannot hold a text field (`ascii[N]` or `utf8[N]`, directly or in a nested
  struct); that is a compile error. A single struct may hold text.
- Layout is deterministic and compile-time known.
- Every global struct and every global array of structs is one contiguous block. Its members
  are ordered by alignment, largest first, then by name, so no member needs padding; a struct's
  size rounds up to its alignment. A single
  struct is a packed record. An array of `N` structs keeps each member's values back to back,
  in a lane starting at `N` times the row sizes of the members before it.
- Compiled code reaches a field by address arithmetic from the block's base address, followed by
  one load or store. It never looks storage up by name. `docs/state_blocks.md` gives the rule.
  Status: JIT and AOT state already live in these blocks. Struct parameters still read field
  addresses from descriptor tables (section 7.1.1); `docs/state_blocks.md` lists the remaining
  steps.

Explicit copy operations are still valid.
Example:
- `state.enemies[1] = state.enemies[0];` is an explicit value copy operation.
- Under SoA lowering, this becomes deterministic per-field copy writes.

Illustrative lowering:
- Source: `units[i].hp`
- Lowered target concept: `Unit_hp[i]`

## 12. Runtime Boundary and Extern

### 12.1 Current Runtime Boundary

Compiled Stasis code calls a stable host API using ABI-stable primitive shapes.

Example boundary areas:
- logging
- input state
- rendering commands
- audio events
- entity/system helpers

Extern declarations:

```stasis
extern function print_i32(value: i32): void;
extern function print_string(value: string): void;
```

Console output contract:
- `print_i32(i32)` prints integer text in deterministic decimal form.
- `print_string(string)` prints string data without implicit formatting.
- `print_string` accepts `string`, `ascii[]`, and `utf8[]` call sites in current runtime conventions.
- For `ascii[]`/`utf8[]` call sites, argument passing is by string-view/reference semantics (no implicit full-buffer copy).

### 12.2 Future Direction: Optional Plugin Libraries

This section is intentionally **out of scope** for the current release approach.

Current release approach:
- Development: in-process Cranelift JIT
- Production/release: Cranelift AOT

Optional plugin libraries may be revisited later, but they must not be a dependency for shipping AOT builds or for running the sample games.

Historical note:
Long-term direction could be opt-in runtime libraries/plugins rather than one monolithic host surface.

Intent:
- pull only required host libraries into a build/runtime
- keep ABI boundaries explicit
- avoid hard-coupling every project to every host service

Syntax and packaging details for plugin/library declarations are intentionally deferred for a later spec revision.

## 13. Tick Policy

Stasis-level lifecycle counters are tick-based.

Rules:
- Simulation logic should not depend on `dt`.
- Engine defines `TICKS_PER_SECOND`.
- State progression should be expressed in ticks.

Example:

```stasis
global DebugUI {
    swapFlashTicks: u32;
}

function draw_debug_ui(): void {
    if (DebugUI.swapFlashTicks > 0) {
        let ticks_i32: i32 = DebugUI.swapFlashTicks.to_i32();
        let alpha: f32 = ticks_i32.to_f32();
        alpha /= 180.0;
        draw_swap_icon(alpha);
        DebugUI.swapFlashTicks -= 1;
    }
}
```

## 14. Incremental Compilation and Hot Swap

The compiler/runtime ownership, generation state machine, platform matrix, and performance gates are
defined in `docs/jit_generation_contract.md`.

### 14.1 Granularity

- Invalidation unit: file
- Correctness unit: file
- Analysis/cache unit: function
- Publication unit: one validated selective patch through stable host-entry trampolines

### 14.2 Hashes

- `fnSigHash`: signature/ABI relevant shape
- `fnBodyHash`: behavior

Rules:
- Unchanged `fnBodyHash` can reuse target-independent analysis or lowering inputs.
- Unchanged reachable JIT functions may retain their accepted machine code and addresses.
- Layout-affecting changes invalidate functions whose lowered storage facts changed and their
  reverse direct callers.

### 14.3 Two-Phase Swap

1. Background compile:
- Re-lex, parse, index, and semantic-check changed file.
- Compute per-function semantic hashes.
- Resolve the complete lifecycle/host-export root set and canonical call/type graph.
- Finalize the changed function/SCC plus exact reverse direct callers into a `PendingPatch` off the
  runtime thread.
2. Commit between ticks:
- Wait until the current generation's `tick()` and following `render()` have both returned.
- Revalidate that the candidate is the newest requested revision and its host-export ABI is
  compatible.
- Create isolated candidate storage and migrate compatible struct/global fields.
- Run the candidate `on_code_swap()` against candidate storage if present.
- Complete every fallible preflight, then atomically replace one immutable host-entry table.
- Retain superseded JIT code until process restart; automatic retirement is not required.

Swap is rejected if:
- Global layout changes and state-map migration is missing or incompatible.
- A required host-export signature changes.
- `on_code_swap()` fails.
- The candidate is cancelled or superseded.
- The target cannot provide atomic host-entry-table publication.

Current policy (pre-1.0):
- Layout-affecting semantic edits produce a versioned preview and require explicit apply.
- The preview reports the complete candidate patch, state-layout compatibility, struct or
  whole-state scope, migration steps, capacity-shrink warnings, and estimated commit cost.
- Apply regenerates the preview; any preview/commit mismatch rejects the swap.

On rejection, old code and old data remain active.

Current migration policy (pre-1.0):
- JIT and AOT derive layout identity from the same canonical compiler-owned state-layout model; source text and function bodies are not layout identity inputs.
- Development JIT compilation produces a selective staged runtime patch and never activates
  code, literals, collection headers, or state from the compiler thread.
- Every JIT entry point uses the same migration planner and bounded transactional activation at the runtime safe point. There is no scalar-only runner migration path.
- Layout-changing commits without a staged JIT candidate, including current AOT runtime swaps, reject with a restart-required diagnostic.
- Migration compatibility is path-based: overlapping paths must keep compatible scalar or collection-element type shape.
- Compatible scalar and fixed-collection fields are copied; new fields use their declared scalar default or type zero; removed fields are discarded with an explicit preview warning.
- Fixed-collection growth is storage-ownership preflighted and bounded before allocation, preserves the old prefix, and initializes the expanded tail from each lane's declared default or type zero.
- Field defaults are excluded from layout identity. Changing only a default preserves compatible live values; an incoming default is used when explicit migration adds a field or grows storage.
- Shrink copies the retained prefix, warns about the discarded range, and clamps logical lengths; UTF-8 shrink retains the largest valid code-point prefix and recomputes byte and character counts.
- Incompatible or missing state metadata fails deterministically with an actionable diagnostic.
- Migration or `on_code_swap` failure destroys isolated candidate state; the old active entries
  was never mutated. Partial publication is forbidden.

The migration transaction is a code-swap operation, not a gameplay transaction. Ordinary calls to
`tick()` do not commit pools, normalize gameplay state, or invoke migration lifecycle functions.
When a compiled candidate changes a struct or global layout, the host waits until the current
`tick()` and `render()` have both returned. At that between-ticks safe point it snapshots the active
state into isolated candidate storage, copies compatible fields, initializes new fields, runs
`on_code_swap()` if present, and atomically publishes the one complete candidate generation. The
next `tick()` is the first gameplay call allowed to observe the new generation.

There is one visibility rule: a tick and its following render use one code/layout generation. A
failed migration or swap hook destroys the isolated candidate while the old active generation
remains unchanged; no
candidate field, storage binding, export, or partial value may be visible to the next
tick. The executable fixtures under `samples/between_tick_layout_migration/` cover accepted and
rejected struct growth across this boundary.

### 14.3.1 State memory and development inspection

The canonical compiler state layout also owns development memory reporting and live inspection.
JIT and AOT must describe the same scalar bindings, SoA collection lanes, struct paths, field
types, capacities, and opaque exclusions. `stasis inspect` derives capacity bytes, scalar/lane
alignment, zero intra-allocation padding, struct/field rollups, snapshot size, largest pools,
recognized command buffers, capacity-change projections, and mobile snapshot warnings from that
metadata. A report must label the direct-binding storage model and must not imply an AoS packed
layout when runtime storage is SoA.

The development runtime may read those compiler-indexed bindings at between-tick observation
points. It supports scalar paths, fixed indexes, bounded collection predicates, and scalar
arithmetic/comparisons. Predicate scans and returned matches are bounded and report truncation.
Invalid paths, fields, indexes, types, operators, and expressions fail deterministically. This is
metadata-guided inspection, not general reflection: it exposes no arbitrary memory, lexical stack,
host object, call expression, or release-runtime evaluator. Change-only watches evaluate the same
query contract between ticks.

`samples/state_inspection/` is the representative executable fixture for static reporting, state
tree browsing, indexed/predicate expressions, and change-only watches.

### 14.3.2 Bounded cost, tick budget, and layout reporting

`stasis inspect` exposes schema-versioned structural cost evidence from the same reachable
statement artifacts and state layout used by lowering. Each function reports bounded loops,
zero-based nesting depth, the maximum nested iteration product, conservative field visits and bytes
scanned across enclosing loop boundaries, pools iterated, and reachable host-call names. An unknown loop bound remains explicit and makes the
function's structural bound incomplete; the compiler must not replace it with a guessed value.
A `for` loop's bound is the proven count from section 6.5.0, an upper bound rather than an
estimate.

`function @tick_budget_us(N) tick(): i32` declares a positive runtime budget in microseconds.
The annotation is valid only on `tick`, and duplicates or malformed values fail deterministically.
The development play loop keeps at most 4096 recent samples, reports whole-run average and overrun
count, and calculates p99 from the bounded recent window. Measured wall-clock time is diagnostic
evidence only and is kept separate from compile-time iteration and byte bounds.

Collection layout reports make the compiler's active `soa` choice explicit. They also calculate an
`aos` choice with stride, per-element padding, total bytes, the active singleton field groups, and
the corresponding whole-record AoS group. The recommendation and reason fields expose the
compiler-visible choice without silently changing lowering. `aos_candidate` means the cost model
found a plausible alternative that still requires an explicit future lowering slice; it never
claims the current runtime is AoS. This avoids treating SoA as universally optimal while preserving
the current truthful runtime storage contract.

Mobile estimates report exact Android-arm64 AOT object bytes, exact literal bytes, projected state
and command-buffer capacity, a peak-state recommendation, and a visibly labeled package estimate.
The package estimate is game payload plus a 512 KiB SDL runtime-shell allowance; it is not a claim
about final signed APK/IPA compression or store metadata.

`samples/bounded_performance/` is the representative executable fixture. Its 32 by 16 nested scan,
mixed-width particle fields, capacity, host call, and tick budget provide deterministic acceptance
evidence for the report.

### 14.3.3 Inline expansion

The shared AOT/JIT lowering path can expand a function's body at a call site instead of emitting a
call. The arguments are evaluated once, in order, exactly as for a call; the body then runs with its
own parameter and local names, and each `return` continues after the call site. Any body shape can
be expanded: several statements, early returns, loops, locals, struct receivers and array
parameters. The compiler still emits the real typed function symbol, so host entry points, exports
and calls that stay calls remain valid.

`function @inline helper(...): T` requires the expansion: every call to the function from compiled
Stasis code receives its body, whatever its size. A function that can reach itself through calls,
directly or through other functions, has no finite expansion, so `@inline` on it is a compile
error. It is never kept quietly as a call.

Without the annotation the compiler expands only very small bodies on its own: at most 16 HIR nodes
(roughly a one- or two-statement helper), at most two expansions deep, and at most 256 absorbed
nodes per function. Larger bodies and recursive calls stay direct calls. The limits were chosen from
measurements on shipped games, where they gave most of the speedup for about a fifth more generated
code; wider limits more than doubled it. They are tuning, not language semantics, and a program
must not depend on them. Use `@inline` where expansion is required.

`stasis inspect` reports what expansion does: for every called function its body size in HIR nodes,
its call sites, whether it expands (`always` for `@inline`, `automatic`, or `call`), and the nodes
its copies add. It notes small functions with four or more call sites that stay calls as
candidates for `@inline`, and `@inline` functions whose copies exceed 512 nodes as costly. The report
counts call sites in the source, not calls at run time, so a candidate is worth marking only where it
runs often.

Two build modes keep calls so their reports stay per function: a debug-instrumented build expands
nothing, and a function named for profiling is never expanded into its callers.

Expansion never weakens live-update correctness. An edited callee invalidates its reverse caller
closure before a JIT patch is published, and an AOT object records the body hash of every function
it absorbed and is rebuilt when one of them changes.

The Web backend has its own emitter and applies the same rules and limits: the body runs inside one
Wasm block whose result is the return value, with its own locals, and each `return` branches to the
end of that block.

### 14.4 Development File-Change Boundary Contracts

During development, file-change handling uses explicit role ownership and message boundaries.

Role ownership:
- Runtime/main thread owns tick loop, safe-point gating, and final commit.
- Compiler service thread owns an immutable source snapshot, lex/parse/index/semantic/hash,
  reachability, and complete candidate assembly.
- Codegen service owns shared direct-call backend emission and complete module finalization (JIT for
  dev, AOT for prod artifacts).
- Swap coordinator owns request ordering, supersession, and transactional all-or-nothing commit
  orchestration.

Required high-level message contracts:
- `FileChangeEvent(path, revision, text_source, change_kind)`
- `BuildGeneration(request_id, revision, source_snapshot_id, target, host_set, active_contract)`
- `BuildFinished(request_id, revision, status, diagnostics[], pending_generation?)`
- `CommitGeneration(request_id, pending_generation)`
- `CommitFinished(request_id, status, active_generation_number?, diagnostic?)`
- `CancelBuild(request_id, superseded_by_request_id)`

Rules:
- Compiler/codegen services must not mutate runtime game state directly.
- Runtime must not execute parser/semantic/codegen work on tick path.
- Commit may occur only between ticks and must be all-or-nothing.
- Any failure at compile or commit stage preserves old code and old data.
- An execution window owns one immutable generation reference from before `tick()` until after its
  following `render()` returns.
- Candidates superseded before hook entry never run `on_code_swap()`. If supersession arrives while
  a synchronous hook is already running, the hook may finish only to unwind; all isolated effects
  are discarded and that candidate never publishes.
- Guest fibers, suspended frames, threads, or retained host callback/code pointers are unsupported
  and must fail deterministically.

## 15. Swap Hook

Optional hook:

```stasis
function on_code_swap(): void {
    // adjust invariants or transient state
}
```

Rules:
- Runs at most once after a candidate enters hook execution; the attempt may later reject, trap, or
  become superseded.
- Runs exactly once for every successfully published candidate that defines the hook.
- Runs between ticks.
- Runs before new code executes.
- May mutate only isolated candidate global data.
- May call `reject_code_swap()` to abort; the runtime destroys the candidate, and the old active
  code/state remain unchanged.
- Must not invoke gameplay entrypoints.

## 16. Diagnostics

Diagnostics should:
- point to offending source span
- use actionable, concise wording
- fail compilation for invalid/unsupported constructs

Diagnostics should not silently skip invalid semantics.

## 17. Development Target

- Development backend: in-process Cranelift JIT.
- Production backend: Cranelift AOT.
- Host runtime: Rust (`winit + glutin + glow`).
- C usage: only where unavoidable for platform bindings.
- Compiler implementation: fully Rust (`stasis_compiler` + `stasis_jit` + runtime integration).

### 17.1 Language and Implementation Ownership Boundary

- `.stasis` owns user program source, language surface usage, and gameplay/runtime logic.
- Rust owns compiler implementation end-to-end: lexing/tokenization, parsing (including incremental parse behavior), semantic rules/diagnostics, compile policy (file invalidation and hash-gating decisions), lowering, and Cranelift backend integration.
- Rust also owns host/runtime integration: file watcher/input bridge, cross-thread message transport and swap coordinator, executable memory management, and runtime ABI/extern bridge.

Rules:
- New compiler frontend/backend behavior is implemented in Rust.
- Language semantics remain spec-driven from this document; compiler behavior must conform to it.
- Tick-path runtime must remain free of parser/semantic/codegen work.

### 17.2 Realtime Networking Contract

Realtime control networking is a Rust host contract exposed to Stasis guests
through the `realtime_controls.stasis` wrapper and stable native
`stasis_realtime_*` ABI. `stasis_network::realtime` validates bounded simulation,
presentation, control-sampling, and future-delay rates; carries fixed-size
versioned control transitions through the existing production network message
envelope; and applies persistent per-seat state at exact authoritative ticks.
Submission and tick advancement are separate operations. `advance_tick`
advances one tick without waiting for packets or fails without mutation when
tick space is exhausted. Held controls persist, neutral
release is an ordinary transition, and duplicate/reordered/stale/conflicting,
late, too-far, malformed, and full cases have deterministic outcomes. Pending
conflicts quarantine the shared seat/sequence identity, making opposite
arrival orders converge; post-application conflicts are late/stale and never
rewrite history.

Disconnect, reconnect, pause, focus loss, snapshot recovery, and rematch have
explicit neutral/reset behavior, per-seat connection epochs, and monotonic
snapshot revisions. Host-authoritative sessions correct clients from snapshots.
Deterministic-peer sessions require identical validated
contracts, stable transition ordering, and matching replay hashes. Replays
contain accepted scheduled transitions, quarantine decisions, simulation ticks,
and exactly one caller-supplied authoritative hash per tick. Hashes are
attached only by tick-qualified immediate completion; overflow makes a log
incomplete while simulation continues. Rendering/interpolation remains
presentation-only and cannot mutate simulation state. Deterministic peers must
recover loss before due; host-authoritative clients use snapshot correction
after due. Existing turn-based command networking is unchanged and does not
use this API.

The stable guest ABI exposes bounded RTC1 construction/submission, scalar-array
snapshot correction, hash attachment, resync inspection, lifecycle operations,
and completed-control reads. Rust retains replay callbacks and snapshot game
tokens. Because Stasis integers are signed 32-bit values, guest-driven tick and
epoch domains stop at `i32::MAX` without partial mutation; the Rust-only contract
retains its wider internal tick domain. RTC1 buffers and snapshot arrays are
capacity-checked at the JIT boundary, and authoritative hashes use two unsigned
32-bit lanes so the guest ABI retains the complete 64-bit value.

### External URL host action

`src/stdlib/external_url.stasis` exposes `open_external_url(url: string): i32`
with the `platform` effect. The host accepts bounded HTTP(S) URLs from an
explicit pointer or keyboard activation. Results are `EXTERNAL_URL_RESULT.INVALID`
(-1, replacing the flat `EXTERNAL_URL_INVALID`), `EXTERNAL_URL_RESULT.IGNORED`
(0, replacing `EXTERNAL_URL_IGNORED`), and `EXTERNAL_URL_RESULT.OPENED` (1,
replacing `EXTERNAL_URL_OPENED`). These are typed compile-time `i32` group
members; the old flat names have no aliases. The last result means the platform
accepted the dispatch, not that a page finished loading.
Headless execution and recordings return ignored for valid requests and never
launch a browser. Guests must not make gameplay state depend on browser success.

The UTF-8 payload is limited to 2048 bytes before copying. Unsupported schemes,
control characters, malformed URLs, and credentials are rejected. One input
edge authorizes at most one valid attempt; holding input does not reauthorize
it. Games should call only from an edge-triggered UI action and consume that
action before gameplay input handling. Platform behavior and validation are
specified in [external_url.md](external_url.md).

## 18. Status Note

This document defines the current direction.
Legacy bootstrap/tooling details from prior repository generations are intentionally excluded.
