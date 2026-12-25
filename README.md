![Rust](https://github.com/PSeitz/lz4_flex/workflows/Rust/badge.svg)
[![Docs](https://img.shields.io/docsrs/lz4_flex)](https://docs.rs/lz4_flex)
[![Crates.io](https://img.shields.io/crates/v/lz4_flex.svg)](https://crates.io/crates/lz4_flex)

# lz4_flex

![lz4_flex_logo](https://raw.githubusercontent.com/PSeitz/lz4_flex/master/logo.jpg)

Fastest LZ4 implementation in Rust. Originally based on [redox-os' lz4 compression](https://crates.io/crates/lz4-compress), but now a complete rewrite.
The results in the table are from a benchmark in this project (66Kb JSON, 10MB dickens) with the block format. 

AMD EPYC 9R45 (x86_64, Zen 5), rustc 1.100.0, Linux

66Kb JSON
|    Compressor        | Compression | Decompression | Ratio		 |
|----------------------|-------------|---------------|---------------|
| lz4_flex             | 2992 MiB/s  | 11483 MiB/s   | 0.2290   	 |
| lzzzz (lz4 1.10.0)   | 2726 MiB/s  | 11099 MiB/s   | 0.2284   	 |
| lz4_fear             | 1321 MiB/s  | 2770 MiB/s    | 0.2284	     |
| snap                 | 2515 MiB/s  | 5399 MiB/s    | 0.2243      |

10 Mb dickens
|    Compressor        | Compression | Decompression | Ratio		 |
|----------------------|-------------|---------------|---------------|
| lz4_flex             | 548 MiB/s   | 5045 MiB/s    | 0.6373 |
| lzzzz (lz4 1.10.0)   | 540 MiB/s   | 5003 MiB/s    | 0.6372 |
| lz4_fear             | 300 MiB/s   | 662 MiB/s     | 0.6372 |
| snap                 | 412 MiB/s   | 1200 MiB/s    | 0.6276 |

AWS Graviton4 (ARM64, Neoverse-V2), rustc 1.100.0, Linux

66Kb JSON
|    Compressor        | Compression | Decompression | Ratio		 |
|----------------------|-------------|---------------|---------------|
| lz4_flex             | 1818 MiB/s  | 7518 MiB/s    | 0.2290   	 |
| lzzzz (lz4 1.10.0)   | 1777 MiB/s  | 6222 MiB/s    | 0.2284   	 |
| lz4_fear             | 650 MiB/s   | 1981 MiB/s    | 0.2284	     |
| snap                 | 1687 MiB/s  | 3690 MiB/s    | 0.2243      |

10 Mb dickens
|    Compressor        | Compression | Decompression | Ratio		 |
|----------------------|-------------|---------------|---------------|
| lz4_flex             | 442 MiB/s   | 3226 MiB/s    | 0.6373 |
| lzzzz (lz4 1.10.0)   | 438 MiB/s   | 3047 MiB/s    | 0.6372 |
| lz4_fear             | 227 MiB/s   | 612 MiB/s     | 0.6372 |
| snap                 | 362 MiB/s   | 987 MiB/s     | 0.6276 |

## Features
- Very good logo
- LZ4 Block format
- LZ4 Frame format (thanks @arthurprs)
- High performance
- 1,5s clean release build time
- 100% safe Rust (`#![forbid(unsafe_code)]`)
- no-std support with block format (thanks @coolreader18)
- 32-bit support

## Usage: 
Both compression and decompression always use safe Rust.

```toml
lz4_flex = { version = "1.0" }
```

### Block Format
The block format is only valid for smaller data chunks as block is de/compressed in memory.
For larger data use the frame format, which consists of multiple blocks.

```rust
use lz4_flex::block::{compress_prepend_size, decompress_size_prepended};

fn main(){
    let input: &[u8] = b"Hello people, what's up?";
    let compressed = compress_prepend_size(input);
    let uncompressed = decompress_size_prepended(&compressed).unwrap();
    assert_eq!(input, uncompressed);
}
```


## no_std support

no_std support is currently only for the block format, since the frame format uses `std::io::Write`, which is not available in core.

For environments without an allocator, additionally disable the `alloc` feature. The `_into` variants
(`compress_into`, `decompress_into`, ...) operate on user-provided slices, the compression hash table is
either placed on the stack (8-16KB depending on input size) or provided by the caller via
`compress_into_with_table`.

## Benchmarks
The benchmark is run with [binggan](https://crates.io/crates/binggan) (`cargo bench --bench binggan_bench`), and the test files are in the `benches` folder.

Currently 4 implementations are compared: this crate, [lz-fear](https://github.com/main--/rust-lz-fear), the [C version via Rust bindings](https://crates.io/crates/lzzzz), and [snappy](https://github.com/burntsushi/rust-snappy).

- lz4_cpp: https://crates.io/crates/lzzzz
- lz-fear: https://github.com/main--/rust-lz-fear
- snap: https://github.com/burntsushi/rust-snappy

### Frame Format (default block sizes, median, rustc 1.100.0, lzzzz 2.0.0, Linux)

AMD EPYC 9R45 (x86_64, Zen 5)

| Dataset | lz4_flex indep (comp / decomp) | lzzzz indep (comp / decomp) | lz4_flex linked (comp / decomp) | lzzzz linked (comp / decomp) |
|---|---|---|---|---|
| 1k | 0.86 GB/s / 4.71 GB/s | 0.67 GB/s / 0.86 GB/s | 0.86 GB/s / 4.68 GB/s | 0.62 GB/s / 0.89 GB/s |
| dickens | 0.54 GB/s / 1.80 GB/s | 0.41 GB/s / 1.58 GB/s | 0.53 GB/s / 1.80 GB/s | 0.50 GB/s / 1.76 GB/s |
| hdfs | 2.31 GB/s / 3.60 GB/s | 2.91 GB/s / 3.44 GB/s | 2.13 GB/s / 3.60 GB/s | 2.17 GB/s / 3.43 GB/s |
| reymont | 0.52 GB/s / 2.35 GB/s | 0.61 GB/s / 2.15 GB/s | 0.52 GB/s / 2.34 GB/s | 0.53 GB/s / 2.39 GB/s |
| xml | 1.13 GB/s / 2.48 GB/s | 1.13 GB/s / 2.51 GB/s | 1.11 GB/s / 2.49 GB/s | 1.11 GB/s / 2.56 GB/s |

AWS Graviton4 (ARM64, Neoverse-V2)

| Dataset | lz4_flex indep (comp / decomp) | lzzzz indep (comp / decomp) | lz4_flex linked (comp / decomp) | lzzzz linked (comp / decomp) |
|---|---|---|---|---|
| 1k | 0.56 GB/s / 2.88 GB/s | 0.46 GB/s / 0.57 GB/s | 0.56 GB/s / 2.88 GB/s | 0.46 GB/s / 0.59 GB/s |
| dickens | 0.42 GB/s / 1.10 GB/s | 0.31 GB/s / 0.89 GB/s | 0.42 GB/s / 1.10 GB/s | 0.38 GB/s / 1.02 GB/s |
| hdfs | 1.89 GB/s / 2.53 GB/s | 2.27 GB/s / 2.23 GB/s | 1.76 GB/s / 2.55 GB/s | 1.88 GB/s / 2.22 GB/s |
| reymont | 0.43 GB/s / 1.50 GB/s | 0.46 GB/s / 1.21 GB/s | 0.43 GB/s / 1.50 GB/s | 0.44 GB/s / 1.36 GB/s |
| xml | 0.94 GB/s / 1.75 GB/s | 0.90 GB/s / 1.58 GB/s | 0.92 GB/s / 1.75 GB/s | 0.94 GB/s / 1.66 GB/s |

## Fuzzer
This fuzz target generates corrupted data for the decompressor:\
`cargo +nightly fuzz run fuzz_decomp_corrupt_block` and `cargo +nightly fuzz run fuzz_decomp_corrupt_frame`

This fuzz target asserts that the decompressor does not leak previous data when reusing an output buffer:\
`cargo +nightly fuzz run fuzz_decomp_no_output_leak`

This fuzz target asserts that a compression and decompression roundtrip returns the original input:\
`cargo +nightly fuzz run fuzz_roundtrip` and `cargo +nightly fuzz run fuzz_roundtrip_frame`

This fuzz target asserts compression with cpp and decompression with lz4_flex returns the original input:\
`cargo +nightly fuzz run fuzz_roundtrip_cpp_compress`

## Bindings in other languages
 - Node.js: [lz4-napi](https://github.com/antoniomuso/lz4-napi) 
 - Wasm: [lz4-wasm](https://github.com/PSeitz/lz4-wasm)
 - Python: [safelz4](https://github.com/LVivona/safelz4)

## TODO
- High compression

## Migrate from 0.14 to 1.0
- Remove the `safe-decode`, `safe-encode`, and `checked-decode` feature flags if you specified them in `Cargo.toml` (the crate now forbids `unsafe` code unconditionally).
- Replace crate-root block imports (`lz4_flex::compress`, `lz4_flex::decompress`, etc., deprecated since `0.11.0`) with `lz4_flex::block::*`.
- If you match on `frame::BlockSize`, update `BlockSize::Max8MB` patterns to `BlockSize::Max8MB { .. }` (it is now `#[non_exhaustive]`).
- `block::uncompressed_size` and `block::decompress_size_prepended*` now return `DecompressError::UncompressedSizeTooLarge` if the 4-byte size prefix exceeds `255 * rest.len()`.

## Migrate from v0.10 to v0.11.1
To migrate, just remove the `checked-decode` feature flag if you used it.


