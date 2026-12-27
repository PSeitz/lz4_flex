1.0.1 (2026-12-27)
==================
### Performance
- Optimize safe block decompression loop with early next-token loading and cold error paths (+9–28% on x86_64, +7–9% on ARM64) [#276](https://github.com/PSeitz/lz4_flex/pull/276)

1.0.0 (2026-12-25)
==================
### Breaking Changes
- Remove all `unsafe` code and enable `#![forbid(unsafe_code)]` crate-wide. Removed the `safe-decode`, `safe-encode`, and `checked-decode` feature flags [#265](https://github.com/PSeitz/lz4_flex/pull/265), [#266](https://github.com/PSeitz/lz4_flex/pull/266)
```
Both block and frame compression and decompression now always run in 100% safe Rust.
Users enabling or disabling `safe-decode`, `safe-encode`, or `checked-decode` in
`Cargo.toml` should remove those feature flags.
```
- Remove crate-root block re-exports deprecated since `0.11.0` (`compress`, `compress_into`, `compress_prepend_size`, `decompress`, `decompress_into`, `decompress_size_prepended`); use `lz4_flex::block::*` instead [#273](https://github.com/PSeitz/lz4_flex/pull/273)
- Mark `BlockSize::Max8MB` as `#[non_exhaustive]` [#234](https://github.com/PSeitz/lz4_flex/pull/234) (thanks @teddytennant)
```
8MB blocks only exist in the legacy frame format, which lz4_flex reads but never
writes. Downstream code can no longer construct `BlockSize::Max8MB`, must match it
as `BlockSize::Max8MB { .. }`, and cannot cast `BlockSize` directly to `u8`.
```
- Reject prepended uncompressed sizes larger than the input can decompress to (`255 * rest.len()`) with `DecompressError::UncompressedSizeTooLarge` [#240](https://github.com/PSeitz/lz4_flex/pull/240) (thanks @mrx8)
```
Prevents `decompress_size_prepended` from attempting up to a 4 GiB allocation on
corrupt or untrusted input. `uncompressed_size` now enforces this bound as well.
```

### Performance
- Optimize safe block decompression and remove the unsafe decoder, matching or beating C `liblz4` (`lzzzz`) on x86_64 and ARM64 [#265](https://github.com/PSeitz/lz4_flex/pull/265), [#269](https://github.com/PSeitz/lz4_flex/pull/269)
- Optimize safe block compression (5-byte hash for 16-bit hash tables, faster match extension, consecutive-match fast path), matching or beating C `liblz4` [#266](https://github.com/PSeitz/lz4_flex/pull/266)
- Optimize `FrameDecoder::read_to_end` to decode directly into the destination buffer, emit `content_size` for single-block frames in `FrameEncoder`, and cap `BlockSize::Auto` at `Max256KB` [#269](https://github.com/PSeitz/lz4_flex/pull/269)
- Optimize `FrameEncoder` compression with lazy buffer allocation, direct full-block writes from caller slices, and faster `Independent` and prefix-only `Linked` compression paths [#271](https://github.com/PSeitz/lz4_flex/pull/271)

### Fixes
- Fix `FrameDecoder::read_to_string` failing on multi-byte UTF-8 sequences split across block boundaries and leaving partial bytes in the buffer on error [#260](https://github.com/PSeitz/lz4_flex/pull/260) (thanks @riha-dev)
- Return `io::ErrorKind::UnexpectedEof` for frames truncated inside the header or at a block boundary before the end mark [#272](https://github.com/PSeitz/lz4_flex/pull/272) (thanks @gyy147852qq-boop), [#274](https://github.com/PSeitz/lz4_flex/pull/274)
- Allow legacy frame blocks up to `LZ4_COMPRESSBOUND` [#243](https://github.com/PSeitz/lz4_flex/pull/243) (thanks @youdie006)
- Reject zero-size uncompressed blocks in `BlockInfo::read` and `BlockInfo::write` [#255](https://github.com/PSeitz/lz4_flex/pull/255) (thanks @riha-dev)
- Fix panic on a second `try_finish` of an empty frame [#237](https://github.com/PSeitz/lz4_flex/pull/237) (thanks @teddytennant)
- Retry `io::ErrorKind::Interrupted` in `FrameDecoder` reads and `read_to_end` [#269](https://github.com/PSeitz/lz4_flex/pull/269)
- Mark `FrameEncoder` open only after writing the frame header succeeds [#269](https://github.com/PSeitz/lz4_flex/pull/269)

### Other
- Update `twox-hash` to `2.1.3` [#235](https://github.com/PSeitz/lz4_flex/pull/235) (thanks @luk1337)
- Remove redundant casts [#231](https://github.com/PSeitz/lz4_flex/pull/231) (thanks @FranciscoTGouveia)

0.14.2 (2026-11-14)
==================
### Fixes
- Fix docs.rs build: remove the `optimize_attribute` feature gate, which is stable since Rust 1.101 [#248](https://github.com/PSeitz/lz4_flex/pull/248)
```
With the `nightly` feature enabled, nightly compilers from 1.101 on rejected the
crate. docs.rs builds with all features on nightly, so the 0.14.1 docs failed to build.
The `nightly` feature now requires a nightly compiler from 1.101 on.
```

0.14.1 (2026-11-14)
==================
### Security Fix
- Fix out-of-bounds pointer arithmetic in the unsafe decoder [GHSA-9pg8-3269-vfrc](https://github.com/PSeitz/lz4_flex/security/advisories/GHSA-9pg8-3269-vfrc) (thanks @kris-gaudel)
```
With `safe-decode` disabled, decompressing an overlapping match that exactly
fills the remaining output computed a pointer two bytes past the end of the
output buffer. This is undefined behavior. The pointer was only compared and
never dereferenced. Default builds (`safe-decode` enabled) are not affected.
Users on 0.14.x should upgrade to 0.14.1.
```

0.13.2 (2026-11-14)
==================
### Security Fix
- Fix out-of-bounds pointer arithmetic in the unsafe decoder [GHSA-9pg8-3269-vfrc](https://github.com/PSeitz/lz4_flex/security/advisories/GHSA-9pg8-3269-vfrc) (thanks @kris-gaudel)
```
With `safe-decode` disabled, decompressing an overlapping match that exactly
fills the remaining output computed a pointer two bytes past the end of the
output buffer. This is undefined behavior. The pointer was only compared and
never dereferenced. Default builds (`safe-decode` enabled) are not affected.
Users on 0.13.x should upgrade to 0.13.2.
```

0.12.3 (2026-11-14)
==================
### Security Fix
- Fix out-of-bounds pointer arithmetic in the unsafe decoder [GHSA-9pg8-3269-vfrc](https://github.com/PSeitz/lz4_flex/security/advisories/GHSA-9pg8-3269-vfrc) (thanks @kris-gaudel)
```
With `safe-decode` disabled, decompressing an overlapping match that exactly
fills the remaining output computed a pointer two bytes past the end of the
output buffer. This is undefined behavior. The pointer was only compared and
never dereferenced. Default builds (`safe-decode` enabled) are not affected.
Users on 0.12.x should upgrade to 0.12.3.
```

0.11.7 (2026-11-14)
==================
### Security Fix
- Fix out-of-bounds pointer arithmetic in the unsafe decoder [GHSA-9pg8-3269-vfrc](https://github.com/PSeitz/lz4_flex/security/advisories/GHSA-9pg8-3269-vfrc) (thanks @kris-gaudel)
```
With `safe-decode` disabled, decompressing an overlapping match that exactly
fills the remaining output computed a pointer two bytes past the end of the
output buffer. This is undefined behavior. The pointer was only compared and
never dereferenced. Default builds (`safe-decode` enabled) are not affected.
Users on 0.11.x should upgrade to 0.11.7.
```

0.14.0 (2026-07-14)
==================
### Features
- Add `alloc` feature to allow `no_std` operation without an allocator. The `std` feature now implies `alloc`. Without `alloc` only the `_into` variants of the block API are available, e.g. `compress_into`; the compression hash table is placed on the stack or can be provided via `compress_into_with_table`.
```
Note: Users with `default-features = false` need to additionally enable the `alloc`
feature to keep the APIs returning `Vec`, e.g. `compress` and `decompress`.
```

0.13.1 (2026-05-09)
==================
### Fixes
- Fix compression with short dictionaries (less than 4 bytes), avoiding a panic/out-of-bounds read [#222](https://github.com/PSeitz/lz4_flex/issues/222) 
```
Compression with dictionaries shorter than the minimum match length of 4 now falls
back to compression without a dictionary instead of panicking or reading past
the dictionary. 

This is a security fix for `unsafe` compression with untrusted dictionaries. 
Users on 0.13.0 should upgrade to 0.13.1.
```
- Fix panic in `From<io::Error>` implementation for `frame::Error` [#221](https://github.com/PSeitz/lz4_flex/issues/221)  (thanks @phoerious)

0.13.0 (2026-03-15)
==================
### Features
- Add option to reuse compression dict [#207](https://github.com/PSeitz/lz4_flex/pull/207)  (thanks @matthewfollegot)

### Fixes
- Fix handling of invalid match offsets during decompression [#055502e](https://github.com/PSeitz/lz4_flex/commit/055502e) (thanks @Marcono1234)
```
Invalid match offsets (offset == 0) during decompression were not properly
handled, which could lead to invalid memory reads. This is a security fix
that was also backported to 0.12.1 and 0.11.6.
```
- Fix `get_maximum_output_size` overflow on 32-bit targets [#205](https://github.com/PSeitz/lz4_flex/pull/205) (thanks @dglittle)
```
Cast input_len to u64 before multiplying by 110, avoiding overflow on
32-bit targets (e.g. wasm32) where input_len * 110 overflows usize
when input_len > ~39MB.
```

0.12.2 (2026-05-09)
==================
### Fixes
- Fix compression with short dictionaries (less than 4 bytes), avoiding a panic/out-of-bounds read [#222](https://github.com/PSeitz/lz4_flex/issues/222) 
```
Compression with dictionaries shorter than the minimum match length of 4 now falls
back to compression without a dictionary instead of panicking or reading past
the dictionary. 

This is a security fix for `unsafe` compression with untrusted dictionaries. 
Users on 0.12.1 should upgrade to 0.12.2.
```

0.12.1 (2026-03-14)
==================
### Security Fix
- Fix handling of invalid match offsets during decompression [#a0b9154](https://github.com/PSeitz/lz4_flex/commit/a0b9154) (thanks @Marcono1234)
```
Invalid match offsets (offset == 0) during decompression were not properly
handled, which could lead to invalid memory reads on untrusted input.
Users on 0.12.x should upgrade to 0.12.1.
```

0.12.0 (2025-11-11)
==================
- Fix integer overflows when decoding large payloads [#192](https://github.com/PSeitz/lz4_flex/pull/192) (thanks @teh-cmc)
```
This fixes an u32 integer overflow when decoding large payloads in the block format.
Note: The block format is not suitable for such large payloads, since it
keeps everything in memory. Consider using the frame format for large data.

This change also removes a unsafe fast-path for write_integer to simplify the code.
The performance impact is on incompressible data, which is already fast enough.
```

0.11.6 (2026-03-14)
==================
### Security Fix
- Fix handling of invalid match offsets during decompression [#84cdafb](https://github.com/PSeitz/lz4_flex/commit/84cdafb) (thanks @Marcono1234)
```
Invalid match offsets (offset == 0) during decompression were not properly
handled, which could lead to invalid memory reads on untrusted input.
Users on 0.11.x should upgrade to 0.11.6.
```

0.11.5 (2025-06-19)
==================
- Fix incorrect rust-version field name in Cargo.toml [#187](https://github.com/PSeitz/lz4_flex/pull/187)

0.11.4 (2025-06-14)
==================
- Upgrade to twox-hash 2.0[#175](https://github.com/PSeitz/lz4_flex/pull/175)
- Better `no_std` compatibility [#180](https://github.com/PSeitz/lz4_flex/pull/180)

0.11.3 (2024-03-30)
==================
- Fix support for `--deny=unsafe_code` compilation [#152](https://github.com/PSeitz/lz4_flex/pull/152)
- make `get_maximum_output_size` const [#153](https://github.com/PSeitz/lz4_flex/pull/153)

0.11.2 (2024-01-11)
==================
- Include license file in the published crate

0.11.1 (2023-06-19)
==================

- [**breaking**] remove `unchecked-decode`
Remove `unchecked-decode` feature-flag, because of feature unification:
https://doc.rust-lang.org/cargo/reference/features.html#feature-unification

0.11.0 (2023-06-18)
==================

### Documentation

- Docs: add decompress block example

### Fixes
- Handle empty input in Frame Format [#120](https://github.com/PSeitz/lz4_flex/pull/120)
```
Empty input was ignored previously and didn't write anything. Now an empty Frame is written. This improves compatibility with the reference implementation and some corner cases.
```

- Fix: Small dict leads to panic [#133](https://github.com/PSeitz/lz4_flex/pull/133)
```
compress_into_with_dict panicked when the dict passed was smaller than 4 bytes. A match has the minimum length of 4 bytes, smaller dicts will be ignored now.
```

### Features

- [**breaking**] invert checked-decode to unchecked-decode [#134](https://github.com/PSeitz/lz4_flex/pull/134)
```
invert `checked-decode` feature flag to `unchecked-decode`
Previously setting `default-features=false` removed the bounds checks from the
`checked-decode` feature flag. `unchecked-decode` inverts this, so it will needs to be
deliberately deactivated.

To migrate, just remove the `checked-decode` feature flag.
```
- Allow to pass buffer larger than size [#78](https://github.com/PSeitz/lz4_flex/pull/78)
```
This removes an unnecessary check in the decompression, when the passed buffer is too big.
```
- Add auto_finish to FrameEncoder [#95](https://github.com/PSeitz/lz4_flex/pull/95) [#100](https://github.com/PSeitz/lz4_flex/pull/100)
```
Empty input was ignored previously and didn't write anything. Now an empty Frame is written. This improves compatibility with the reference implementation and some corner cases.
```
- Autodetect frame blocksize [#81](https://github.com/PSeitz/lz4_flex/pull/81)
```
The default blocksize of FrameInfo is now auto instead of 64kb, it will detect the blocksize
depending of the size of the first write call. This increases
compression ratio and speed for use cases where the data is larger than
64kb.
```
- Add fluent API style construction for FrameInfo [#99](https://github.com/PSeitz/lz4_flex/pull/99) (thanks @CosmicHorrorDev)
```
This adds in fluent API style construction for FrameInfo. Now you can do

let info = FrameInfo::new()
    .block_size(BlockSize::Max1MB)
    .content_checksum(true);
```

### Performance
- Perf: Faster Decompression [#113](https://github.com/PSeitz/lz4_flex/pull/113) [#112](https://github.com/PSeitz/lz4_flex/pull/112)
```
Replace calls to memcpy with custom function
```

- Perf: optimize wildcopy [#109](https://github.com/PSeitz/lz4_flex/pull/109)
```
The initial check in the the 16 byte wild copy is unnecessary, since it is already done before calling the method.
```

- Perf: faster duplicate_overlapping [#114](https://github.com/PSeitz/lz4_flex/pull/114)
```
Replace the aggressive compiler unrolling after the
failed attempt #69 (wrote out of bounds in some cases)

The unrolling is avoided by manually unrolling less aggressive.
Decompression performance is slightly improved by ca 4%, except the
smallest test case.

```
- Perf: simplify extend_from_within_overlapping [#72](https://github.com/PSeitz/lz4_flex/pull/72)
```
extend_from_within_overlapping is used in safe decompression when
overlapping data has been detected. The prev version had unnecessary
assertions/safe guard, since this method is only used in safe code.
Removing the temporary &mut slice also simplified assembly output.

uiCA Code Analyzer

Prev
Tool 	    Skylake	IceLake 	Tiger Lake 	Rocket Lake
uiCA Cycles 28.71 	30.67 		28.71 		27.57

Simplified
Tool 	    Skylake	IceLake 	TigerLake 	Rocket Lake
uiCA Cycles 13.00 	15.00 		13.00 		11.00
```
- Perf: remove unnecessary assertions
```
those assertions are only used in safe code and therefore unnecessary
```
- Perf: improve safe decompression performance 8-18% [#73](https://github.com/PSeitz/lz4_flex/pull/73)
```
Improve safe decompression speed by 8-18%

Reduce multiple slice fetches. every slice access, also nested ones
, carries some overhead. In the hot loop a fixed &[u8;16] is fetched to
operate on. This is purely done to pass that info to the compiler.

Remove error handling that only carries overhead. As we are in safe
mode we can rely on bounds checks if custom error handling only adds overhead.
In normal operation no error should occur.

The strategy to identify improvements was by counting the lines of
assembly. A rough heuristic, but seems effective.
cargo asm --release --example decompress_block decompress_block::main |
wc -l
```
- Perf: improve safe frame compression performance 7-15% [#74](https://github.com/PSeitz/lz4_flex/pull/74)
```
The frame encoding uses a fixed size hashtable.
By creating a special hashtable with a Box<[u32; 4096]> size,
in combination with the bit shift of 4, which is also moved into a constant,
the compiler can remove the bounds checks.
For that to happen, the compiler also needs to recognize the `>> 48` right
shift from the hash algorithm (u64 >> 52 <= 4096), which is the case. Yey

It also means we can use less `unsafe` for the unsafe version
```
- Perf: switch to use only 3 kinds of hashtable [#77](https://github.com/PSeitz/lz4_flex/pull/77)
```
use only hashtables with fixed sizes and bit shifts, that allow to
remove bounds checks.
```

### Refactor

- Refactor: remove VecSink [#71](https://github.com/PSeitz/lz4_flex/pull/71)
```
remove VecSink since it can be fully replaced with a slice
this will reduce code bloat from generics
```
### Testing

- Tests: add proptest roundtrip [#69](https://github.com/PSeitz/lz4_flex/pull/69)

0.10.0 (2023-01-30)
==================
### Features
Add support of decoding legacy frames, used by linux kernel (thanks to @yestyle)
* https://github.com/PSeitz/lz4_flex/pull/66

0.9.5 (2022-09-03)
==================
Add into_inner() to FrameDecoder
* https://github.com/PSeitz/lz4_flex/pull/56 (thanks to @james-rms)

0.9.4 (2022-07-31) 
==================
Change uncompressed_size visibility to pub

0.9.3 (2022-05-23) 
==================
Guard against usize overflows/underflows and raw pointer undefined behavior
* https://github.com/PSeitz/lz4_flex/pull/50

0.9.2 (2021-11-16) 
==================
Fixes imports bug from 0.9.1 for no-default-features
* https://github.com/PSeitz/lz4_flex/pull/25

0.9.1 (2021-11-15) - YANKED
==================
Fix no_std support for safe-decode
* https://github.com/PSeitz/lz4_flex/pull/24

0.9.0 (2021-09-25)
==================
Fix unsoundness in the the api in regards to uninitialized data. (thanks to @arthurprs)
* https://github.com/PSeitz/lz4_flex/pull/22

0.8.0 (2021-05-17)
==================
Support for the lz4 frame format, with a massive amount of improvements. (big thanks to @arthurprs)
~40% faster safe decompression, ~10% faster safe compression.
* PR-13 https://github.com/PSeitz/lz4_flex/pull/13

Added the possibility to compress/decompress into a u8 slice with
for `compress_into` and `decompress_into`. Previously it only accepted
a `Vec` with caused some double allocations for some scenarios. It's 
around 10% faster for compressible data with safe-decoding, which makes sense, since
push has additional overhead to check the capacity which is not required.

* BUG-11 (https://github.com/PSeitz/lz4_flex/issues/11)
	Allow to compress/decompress into a u8 slice


