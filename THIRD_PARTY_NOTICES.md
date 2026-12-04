# Third-party notices

Windows Stasis toolchain archives include `clang-cl.exe` from the LLVM Project so the generated
game runtime bridge can be compiled without a separate toolchain installation. LLVM is licensed
under the Apache License v2.0 with LLVM Exceptions. Windows archives include the applicable
license, exception, copyright, and third-party notice text in `RUST-LLVM-COPYRIGHT.html` and
`LLVM-THIRD-PARTY-NOTICES.txt`; the upstream license is also published at
<https://llvm.org/LICENSE.txt>.

The archive also includes `lld-link.exe` from the Rust toolchain distribution. LLVM and Rust
license notices remain applicable to those binaries.

The graphics runtime includes `minimp3` at commit
`ea99364f61c14656440e8d77e9c233ccf3124633` to decode packaged MP3 audio into bounded host memory.
The project is dedicated to the public domain under CC0 1.0; the complete notice is retained in
`runtime/MINIMP3-LICENSE.txt`.

JPEG and WebP sprites use optional decoders that are linked or shipped only with games whose
assets need them. JPEG uses `stb_image` 2.34 (`runtime/stb_image.h`, unmodified from
nothings/stb commit `6b5799bae8a1fe3792691ef4b72ae26434c3e799`), available as public domain or MIT; the license text is at the end of that file.
WebP uses the decoder from libwebp 1.6.0 (Copyright Google Inc.), pinned by SHA-256 in
`runtime/stasis_image_decoders.cmake` and licensed under the BSD 3-Clause license with an
additional patent grant; both are retained in `runtime/LIBWEBP-LICENSE.txt`. A distributed game
that includes the WebP decoder must reproduce that notice in its documentation or other
materials.
