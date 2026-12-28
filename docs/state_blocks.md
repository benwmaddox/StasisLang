# State blocks: base + offset addressing

## Requirement

A field access in compiled Stasis code is index arithmetic on an address the code already holds,
followed by one load or store. No compiled access looks storage up by name, and none goes through
a table. This applies to struct parameters (`self: Frame`, `enemy: Enemy`), array parameters
(`values: i32[]`, `all: Enemy[]`) and direct global access, in JIT, AOT and Wasm.

The first Stasis compiler (C#, December 2025) planned field offsets this way. The Rust rewrite moved
to per-field storage looked up by name hash (struct-view ABI, March 2026). This document restores the
rule and makes it explicit.

## Layout rule

A struct type has direct members: scalars, fixed arrays and nested structs. Each member has:

- an alignment: the width of its scalar elements (1, 2, 4 or 8 bytes);
- a row size: the bytes one struct element needs for it. A scalar's row is its width. A fixed array
  `T[n]` has a row of `n x row(T)`. A nested struct has a row of `size(S)`.

Members are ordered by alignment, largest first, then by name. Every row size is a multiple of its
alignment, and alignments are powers of two, so no member needs padding. A struct's size is
rounded up to its alignment (as in C), so a nested struct's row is a multiple of its alignment too.

An instance of `N` elements of a struct type (N = 1 for a single global struct) is one block of
`N x size(T)` bytes, where `size(T)` is the sum of the row sizes. Member `k` starts at
`N x W_k`, where `W_k` is the sum of the row sizes before it. Element `i`'s value of member `k` is
at:

```
base + N x W_k + i x row_k
```

So:

- a whole struct (N = 1) is a packed record: `frame.ticks` is at `base + W_ticks`;
- an array of N structs is its members' lanes back to back: `enemies[i].hp` is at
  `base + N x W_hp + i x 4`;
- a nested struct member is a sub-block with the same rule. Its base is `base + N x W_k`, with the
  same `N`, and inside it the nested type's own offsets apply;
- an array-of-structs member `p: Pointer[m]` holds, for element `i`, a sub-block of `m` Pointers at
  `base + N x W_k + i x (m x size(Pointer))`;
- an array of numbers `T[n]` is one lane: element `i` is at `base + i x width`.

The block is aligned to 8 bytes.

## Parameters

- A struct view is `{base, index, len}`. `base` is the instance block's address, and `len` is its
  element count N (1 for a whole struct). A field is `base + len x W_k + index x row_k`. For
  callers that pass only whole structs, the compiler knows `len = 1` and `index = 0`, and the
  address is `base + W_k`.
- A nested view (`self.player`, `self.pointers[j]`) is plain arithmetic on the parent's base.
- An array parameter is `{data, len}`: the first element's address and the element count, plus
  the addresses of its `.length` and `.char_length` cells.

## Storage and the runtime

Each block is allocated once from the layout. The existing per-field slots and registry entries
point into the blocks, so host seeding, inspection, replay, Android and migration still reach a
field by name. Only compiled guest code changes.

- **JIT:** the runtime owns one allocation per instance. Each field's slot is set to the address
  inside that allocation. Compiled code does not read the slot: it uses the field's address in the
  block as a constant, so a field access is one load. This holds because a block never moves, a
  block lane never grows in place, and a layout change gives a new block and re-lowers every
  function. A global outside any struct is not in a block and still goes through its slot.
- **AOT:** one data object per instance, initialized with the defaults at their offsets.
  Mobile and monolithic desktop packages reserve zero-filled storage for large, sparse
  blocks and apply the nonzero bytes once at the first runtime binding, before game
  startup or replay restore. Rebinding preserves live state. Hot-reload libraries keep
  static initializers because migration can write state before the first binding.
- **Hot swap:** a layout change allocates new blocks and copies values field by field, as
  migration does now. Every function that bakes an offset or a block address depends on the layout
  digest, so the swap re-lowers it.

Packaged games register nothing at startup and contain no registry. The mobile runtime gets the
globals it uses every frame as addresses, in `StasisHostGlobals`. In development builds, seeding,
migration, inspect, replay and the Android Workshop find a global by its exact name (`StateName`).

## Not in blocks

The following keep their own storage and are not addressable through a struct view:

- storage the host binds (input tables, graphics command buffers);
- typed collections (pools, maps, queues);
- an array of structs whose element type itself holds an array of structs or text bytes
  (`global rows: Row[8]` where `Row` has a `cells: Cell[4]` field).

A struct's text bytes (`hud: ascii[48]`) are a lane of its block, but its `.length` cells are outside
the block. A struct view reaches the bytes (`self.hud[i]`), not the length.

A struct that contains one of these is rejected as a view parameter with a clear diagnostic. There
is no hashed fallback.

An array of structs inside each element of a struct array (`rows: Row[8]` where `Row` holds
`cells: Cell[4]`) also keeps the whole outer array, and any struct holding it, out of blocks. The
layout rule above can address it, but a field of `cells` is then split into one run per row, while
the per-field entries (host seeding, inspection, replay, migration, hot swap) describe one unbroken
lane. Supporting it means giving those entries and every consumer a stride. Until then, using such
a struct as a view is a compile error in JIT, AOT and Wasm that names the field and suggests a
separate global array. Wasm rejects the declaration itself. JIT and AOT still allow direct and
`foreach` access to the other fields; `cells` itself is not reachable on any target.

## Status

1. Done: JIT state blocks. The runtime reserves one block per root instance when compiling and
   activates it with defaults when the generation goes live. A fresh block takes over each field's
   current values, so growth keeps the old rows. Snapshot and rollback copy whole blocks.
   Activation checks that every block field's registry entry and slot point into the block.
   Compiled code uses block addresses as constants.
2. Done: AOT blocks. Each block is one data object (`stasis_state_block_<instance>_<digest>`) holding
   the defaults at their offsets. A covered field binds to `block symbol + offset`. Standalone executables define the blocks in their storage
   object. Bundle and Android builds define them in the generated C storage, from
   `ProgramSnapshot::state_blocks()`, with the same bytes. The replay snapshot bridge reads and
   writes a block-held field at its place inside the block.
3. Done: base + offset lowering. A native view is `{base, index, len}`, and an array-of-structs
   parameter is `{base, len}`. The descriptor tables are deleted. Native and Wasm code take every
   offset from the same layout code (`state_blocks.rs`).
4. Array parameters by address. Done for arrays of `u8`, `u16`, `i32`, `bool`, `u32`, `f32`,
   `f64` and enums (an enum value is an `i32`) and for text (`ascii[]`, `utf8[]`): the parameter is
   `{data, len, length, char_length}`. The callee loads and stores at
   `data + index x width` after one bounds check against `len`, and `.max_length` is `len`.
   `length` and `char_length` are the addresses of the array's `.length` and `.char_length` cells,
   so reading or setting them is one load or store. For text other than `utf8`, `char_length` is
   the `.length` cell. The caller supplies the words from the array's storage, or passes its own
   parameter's words on. Native code carries no name hash for an array.
   Text shares the `u8[]` ABI because text is passed where `u8[]` is expected. A string literal
   has no storage, so it is passed as constant data: a writable copy that starts with its
   `.length` and `.char_length` (two `i32`) and then holds its bytes. The JIT bakes in the address
   of a process-lifetime copy; AOT emits a data object. A write through such a parameter changes
   only that copy.
   A function that returns an array returns nothing and writes its four words to a record the
   caller passes as a hidden last parameter (four values do not fit in return registers). The JIT
   test runner reads a test's returned message from that record. Such
   a function is never expanded inline. Any other array expression is a compile error. The
   emitter no longer imports any runtime helper that finds storage by name hash: a global, array
   element or field without direct storage is a compile error.
   `crates/stasis_compiler/tests/no_name_hash_lookups.rs` checks the AOT objects of the Brickout
   Defense and Swarm Field samples for such calls.
5. Done: Wasm struct views. Wasm lays each root struct instance and struct collection out as a
   block in linear memory (never at offset 0, which hosts read as "none"). A view is
   `{block offset, index, len}` and every field is `base + len x W + index x row`, including
   nested structs and array-of-struct members reached through `self`. The compare chains that
   picked a field's storage by the view's base are gone. A struct type with an instance outside
   any block is a compile error when used as a view. The web host reads view fields at their
   offsets (`collectionViewAbiVersion` 3). Enum fields are `i32` members in every target's blocks.
6. Done: Wasm arrays by address. An array argument is four `i32` words, `{data, len, length,
   char_length}`, and a function that returns an array returns four values. Each string literal
   sits in memory as `{length, char_length}` and then its bytes, so a literal is passed like any
   array (`binding.offset` still points at the bytes). The `.length` and `.char_length` cells of
   top-level text globals are memory cells, and the web host reads them at their offsets. The
   lookups that found an array's storage, length cell or literal bytes by handle are deleted.
7. Done: host externs take arrays by address (`docs/host_extern_arrays.md`). Every array or text
   argument of a host extern is the array's words without the hash: `{data, len, length,
   char_length}`, pointers in native code and memory offsets in Wasm. The native, Android and
   web hosts read and write the array in place; their name-hash and literal-id resolvers are
   deleted. A string literal is a constant copy that any array operation may read, including the
   bulk byte operations, which check the range against `len`.
8. Done: a host extern's struct parameter is one address per field, in field-name order
   (`docs/host_extern_arrays.md`). The native lowering passed the struct's path hash, and the
   hosts looked each field up by name (native) or through a base-to-path table (web); both are
   deleted. Only scalar fields are allowed. Sprites pass a handle back instead of a struct.
