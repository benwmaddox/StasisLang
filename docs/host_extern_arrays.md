# Host extern arrays by address

Compiled Stasis code passes every array or text argument of a host extern (an
`extern function` the host implements) as the array's address words. The host
reads and writes the array in place. It never looks storage up by a name hash
or a string-literal id.

## Words

| Word | Native (JIT, AOT, Android) | Wasm (web) |
|---|---|---|
| `data` | `*mut u8` (i64): element 0 | `i32` memory offset of element 0 |
| `len` | `i32`: capacity in elements (`max_length`) | `i32` |
| `length` | `*mut i32` (i64): the `.length` cell, or null | `i32` offset, or 0 |
| `char_length` | `*mut i32` (i64): the `.char_length` cell, or null | `i32` offset, or 0 |

The four words replace the single `i32` id the parameter used to take, in the
same position. Other parameters are unchanged.

## Struct parameters

A named struct parameter is one address word per field, in field-name order
(not declaration order): a pointer (i64) in native code, an `i32` memory
offset in Wasm. The struct may be a global or an array element; the caller
checks the element index first. The host reads and writes the fields in
place. Every field must be a scalar; a struct with an array or nested struct
field is refused: "host extern 'name' cannot take struct type 'T': field 'f'
is not a scalar".

`TextRun` is the one struct the hosts take. Its words are `font`, `handle`,
`height`, `width`. The web host keeps the `width` and `height` offsets of a
run whose font is still loading and writes the measured size when the font
is ready, if the run's `font` and `handle` cells still match. It drops them
when the code is swapped.

- Text (`string`, `ascii[]`, `utf8[]`): the current text is
  `data[0 .. *length]`. A host rejects the call (returns its failure value)
  when `*length` is outside `0..=len`.
- A string literal arrives the same way: `data` points at its bytes and
  `length` at a constant header `{length, char_length}`. There is no separate
  literal path.
- Numeric arrays (`i32[]`, `f32[]`, ...): `data` points at `len` elements;
  `length` and `char_length` are null/0.
- A host that writes text (an output buffer) writes at most `len` bytes at
  `data`, stores the byte count in `*length`, and stores the character count
  in `*char_length` when that pointer is non-null and differs from `length`.
- For `ascii` text, `char_length == length`.
- Bulk byte and copy operations (`sys_*`) check their range against `len`.
  A string literal is a valid argument: reading it is fine, and a write
  changes only that constant copy.

## Lifetime

Words are valid only during the call. A host copies any text it keeps.
Literal addresses move when code is swapped, so they must not be stored.
