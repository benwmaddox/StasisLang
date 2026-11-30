# Language quick reference

<!-- tags: syntax, types, views, generics, effects, imports, constants -->

The [example](examples/src/feature_reference.stasis) and
[test](examples/tests/feature_reference.test.stasis) compile with this bundle.

## Storage

- Scalars: `i32`, `u8`, `u16`, `u32`, `f32`, `f64`, `bool`; return type: `void`.
- `Type[N]`, `ascii[N]`, and `utf8[N]` own bounded storage. Track live array
  occupancy with an explicit count.
- `Type[]`, `ascii[]`, `utf8[]`, and `string` are caller-backed views. Struct
  fields cannot retain views; use owned buffers for persistent text.
- Pass a destination for named-struct results; named structs and arrays of
  named structs cannot be returned by value.
- Local primitive scalar arrays are zero-initialized when their declaration
  executes. `global` owns persistent state; `let` is local; `const` is constant.
- Flat constants use `const NAME: Type = expression;`. Grouped constants are
  typed, compile-time-only names with no runtime storage or type. Keep tunable
  runtime settings in globals and struct fields; groups do not replace state.
- Group members require qualification, including sibling references, such as
  `SCANCODE.B` and `SCANCODE.A + 1`.
- Scalar struct fields may use compile-time defaults (`health: i32 = 100;`).
  New global and struct-collection storage uses those values; fields without a
  default remain zero. A local struct binding is a view and does not replay
  defaults.
- A struct literal writes all fields of existing global struct storage in one
  statement: `state.line = Line { x1: 0.0, y1: 1.0 };`. Omitted fields take
  their defaults (or zero); it is only an assignment source, never a `let`
  initializer, argument, or return value. Assign it, then pass the global.

```stasis
const SCANCODE {
    A: i32 = 4;
    B: i32 = SCANCODE.A + 1;
}
```

Groups are one-level compile-time namespaces. See the
[constant group rules](../spec.md#67-compile-time-constants) for supported
types and name resolution.

For keyboard input, import the shared [SDL scancode group](sdl-scancodes.md)
instead of declaring a local numeric table. The example above demonstrates
group declarations and sibling references.

Generic parameters belong to structs; functions infer them from their first
struct parameter. See [bounded collections](bounded-collections.md).

This owns four integer slots; `count` tracks how many are in use:

```stasis
struct ScoreBuffer<T: type, N: i32> {
    count: i32;
    values: T[N];
}

global scores: ScoreBuffer<i32, 4>;
```

Nested global state and struct-backed collections use the same field defaults
for their newly created scalar lanes:

```stasis
struct AgentSettings {
    health: i32 = 100;
    speed: f32 = 0.1;
    enabled: bool = true;
    retries: i32;
}

struct Agent {
    settings: AgentSettings;
}

global player: Agent;
global agents: Agent[8];
```

Defaults cover materialized scalar storage, including nested non-array global
structs and scalar lanes of struct collections. Defaults inside a nested array
of structs under an outer collection are rejected when that layout has no lane
to initialize; an otherwise unused defaulted type remains valid.

Defaults do not reset compatible live state. Explicit migration copies existing
fields and uses incoming defaults only for newly added fields or collection
growth.

## Expressions and calls

Use infix arithmetic, comparison, assignment, and integer `&`, `^`, `|`, `~`,
`<<`, and `>>`. Bitwise operands must share a builtin integer lane (`u8`,
`u16`, `u32`, or `i32`); a shift count may use any integer lane and is masked
to the left operand's width. Right shift is arithmetic for `i32` and logical
for unsigned lanes. Bitwise literals use a typed peer's lane; a literal-only
expression, unary `~` literal, or literal shift-left operand may use an exact
expected result lane. Other bare literals default to `i32`, including a bare
shift count. Expected lanes propagate through literal-only bitwise and shift
trees; contextual literals outside the selected lane are errors. These
operators follow C-like precedence, so parenthesize before comparing:
`(flags & mask) == expected`. Bitwise compound assignments are not supported.
`&&` and `||` short-circuit.
Receiver calls such as `buffer.capacity()` and `capacity(buffer)` select the
same function when resolution agrees. Use `if`/`else`, complete three-part
`for` loops, supported `foreach` sources, `continue`, and `return`.

`to_*` conversions return values; `from_*` conversions mutate the destination.
Unsigned arithmetic wraps. For strict cross-target deterministic math, use
fixed-point intrinsics; ordinary floats have no cross-architecture bit guarantee.

Import project-local modules relatively and public vendor APIs with paths such
as `/vendor/stasis/stdlib/graphics.stasis`. Keep tests in `.test.stasis` files;
see [testing](testing.md) for results and `@effects(...)`. Validate source with
`stasis fmt --check`, `stasis check`, and `stasis test`.
