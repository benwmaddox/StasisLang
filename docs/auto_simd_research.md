# Automatic SIMD: research note (December 2026)

Question: should the Stasis compiler turn ordinary loops into SIMD by itself,
including loops over `u8`, `ascii` and `utf8` data? Nothing here is implemented.

## Starting point

- Neither Cranelift nor the Stasis Wasm emitter vectorizes loops. It would have
  to be a Stasis compiler pass.
- The bulk byte operations (`index_of_byte`, `index_of_non_ascii`,
  `fill_bytes`, spec section 4.2.1) are explicit SIMD kernels. An automatic pass
  would be most simply built as "recognize a loop, replace it with a kernel".

## What the existing code contains

A text scan of the standard library and samples (excluding vendored copies and
tests) found 231 loops, 51 of them in functions that handle bytes or text. The
classification is by pattern matching on source, so treat counts as estimates.

| Shape of the 51 byte/text loops | Count | Can SIMD help? |
|---|---|---|
| Calls a function in the body | 15 | Only after inlining |
| Running total or other carried value | 13 | Mostly not; many format numbers digit by digit |
| Plain per element (copy, fill, map) | 8 | Yes |
| Search that can stop early | 7 | Yes, with care |
| Has an inner loop | 6 | Not as a whole |
| Per element with a condition | 2 | Sometimes |

The clear candidates are few: `mem_set_u8`, `pad_left`, and the searches `cmp`,
`find`, `find_byte`, `find_last_byte`, `starts_with` and `ends_with`. Most work
on short strings, where SIMD gains little.

## Rules a pass would have to keep

1. **Same fatal error, same place.** Vectorize only when the whole range is
   proven in bounds before the loop. Otherwise run the original scalar loop, so
   an out-of-bounds access still fails at the same element after the same
   writes. Counted loops with a clamped bound already get this proof.
2. **No overlap surprises.** A copy or map between two `u8[]` views may name the
   same storage. Vectorize only when the arrays are provably different or the
   accesses are at the same index.
3. **Early exit.** Reading a 16-byte block past the match is harmless only when
   the whole block is inside the array's capacity.
4. **Zero-terminated text.** `find_byte`, `cmp` and `recount` stop at a zero
   byte, so they search for two things at once. They are better rewritten on top
   of a scan kernel than discovered by a general pass.
5. **Floats.** Never reorder floating-point sums; replay depends on bit-exact
   results. Limit reductions to integer and bitwise operations.
6. **Same behavior on JIT, AOT and Web**, with cross-backend tests.

## What it would not do

It would not turn a byte-at-a-time UTF-8 state machine into the table-lookup
algorithm. Each step depends on the previous one, and the fast method is a
different algorithm.

## The local `u8[16]` option

A local array such as `let block: u8[16];` cannot be returned, assigned as a
collection or passed to a function, so the compiler may keep it in a SIMD
register without anyone observing that. Whole-array operations on such arrays
(load, and/or/xor/shift/compare, table lookup, "any set", shifted previous
block) would let Stasis code express the fast algorithm without a new type. It
is explicit SIMD, not automatic, and is not planned here.

## A larger native gain to look at first

In the development JIT, a byte loop over a `u8[]` parameter ran about 160 times
slower than the same loop over the global array (about 20 MB/s against 3.3 GB/s),
because byte views are not passed by address the way `i32`, `f32` and `f64`
arrays are. Vectorizing a loop that looks up each byte through the runtime would
gain nothing until that changes. `ascii` and `utf8` views are not passed by
address either, so the standard library text helpers are likely affected too;
only `u8[]` was timed.

## Recommendation

1. Pass byte arrays by address in native builds.
2. Use the bulk kernels explicitly in the few standard library loops that
   benefit.
3. Revisit automatic recognition only if profiles of real games show hot byte
   loops that those two steps do not reach. Start with fill, copy and
   first-match loops over global arrays.
