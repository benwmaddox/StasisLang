# Address-based struct and array parameters

## Goal

A typed parameter lowers to storage addresses fixed at compile time. Compiled guest code never
looks storage up by name. This holds for struct views (`self: Frame`, `enemy: Enemy`) and array
parameters (`values: i32[]`, `enemies: Enemy[]`) in JIT and AOT. Wasm already addresses linear
memory and keeps its own ABI.

Before this change:

- A struct view's `base` was the FNV hash of the global's name. A field access hashed
  `base + ".field"` at run time and called `global_*_load(hash)`; element views called
  `global_*_array_load(collection_hash, field_hash, index)`.
- An array parameter was one word, the collection's name hash. Every element access and every
  `.max_length` was a runtime call that looked the array up by hash.

## Storage slot

Every global scalar and every collection lane already has a slot, `{data: ptr, len: u64}`. In the
JIT this is `JitStorageSlot`, owned by `stasis_dynload`. It has a stable address for the life of the
process and is rebound only between ticks. AOT gains the same record as a static 16-byte data
object: a relocation to the field's data symbol plus its static length.

## Descriptor

There is one descriptor per global struct instance and one per global struct collection. It is
immutable, built from the compiler's state layout, and keyed by instance path and layout identity.

```
desc[-2]  kind      0 = whole struct, 1 = collection of structs
desc[-1]  len       1 for a whole struct, capacity for a collection
desc[ 0.. ] entries one u64 per field of the struct type, in declaration order:
            scalar field         -> its slot (whole struct: the scalar; collection: the lane)
            fixed-array field    -> that array's slot
            nested struct field  -> the nested instance's descriptor
```

The view parameter ABI becomes `{desc: ptr, index: i32, len: i32}`:

- A whole struct passes `{desc, 0, 1}`.
- An element passes `{desc, i, capacity}`.

With state blocks (`docs/state_blocks.md`) every described field lives in a block, and a JIT
descriptor entry then holds the field's data address instead of its slot, which removes the
`.data` load below. AOT entries have always held data addresses.

The two shapes lower the same way. A scalar field `k` of width `w` is at
`load(load(desc + 8k).data) + index * w`, checked by `index <u len`. The runtime AoS/SoA branch
(`index < 0`) disappears, because a whole struct is a collection of one.

A numeric, byte or text array parameter passes `{data, len, length, char_length}`: an
element access is a load at `data + index x width`, `.max_length` is `len`, and `.length` and
`.char_length` are loads through their cell addresses (see `docs/state_blocks.md`, Status 4).

## Host-bound externs

A host extern such as `Sprite.load_from` or `TextRun.replace_from` gets one address per field of
a struct argument: the field's data address for the viewed element, after the same bounds check
(a whole struct is element 0 of one). An array argument passes its four words. The descriptor
holds no name hash.

## Lifetime and hot swap

- **JIT descriptors** live in `stasis_dynload` beside the slots. They are cleared only by
  `clear_registered_global_storage`, so code kept from older generations never holds a freed
  address.
- **AOT descriptors** are static data in the object that defines the storage symbols.
- **Recompilation on layout change.** A callee bakes field positions, so its lowering contract
  includes the field layout of every struct type it accesses through a view. A caller bakes a
  descriptor address, keyed by layout identity. A layout change therefore rebuilds the descriptor
  and re-lowers both callee and caller.

## Not covered

An access shape the compiler cannot lower by address is a compile error with a clear diagnostic.
There is no hashed fallback.

Packaged games register nothing at startup and contain no registry. The mobile runtime gets the
globals it uses every frame as addresses, in `StasisHostGlobals`. In development builds,
seeding, migration, inspect, replay and the Android Workshop find a global by its exact name
(`StateName`). Nothing identifies storage by a hash of its name.
