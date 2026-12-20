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
| lz4_flex             | 2992 MiB/s  | 11230 MiB/s   | 0.2290   	 |
| lzzzz (lz4 1.10.0)   | 2726 MiB/s  | 11051 MiB/s   | 0.2284   	 |
| lz4_fear             | 1321 MiB/s  | 2770 MiB/s    | 0.2284	     |
| snap                 | 2515 MiB/s  | 5399 MiB/s    | 0.2243      |

10 Mb dickens
|    Compressor        | Compression | Decompression | Ratio		 |
|----------------------|-------------|---------------|---------------|
| lz4_flex             | 548 MiB/s   | 4795 MiB/s    | 0.6373 |
| lzzzz (lz4 1.10.0)   | 540 MiB/s   | 4981 MiB/s    | 0.6372 |
| lz4_fear             | 300 MiB/s   | 662 MiB/s     | 0.6372 |
| snap                 | 412 MiB/s   | 1200 MiB/s    | 0.6276 |

AWS Graviton4 (ARM64, Neoverse-V2), rustc 1.100.0, Linux

66Kb JSON
|    Compressor        | Compression | Decompression | Ratio		 |
|----------------------|-------------|---------------|---------------|
| lz4_flex             | 1818 MiB/s  | 7100 MiB/s    | 0.2290   	 |
| lzzzz (lz4 1.10.0)   | 1777 MiB/s  | 6199 MiB/s    | 0.2284   	 |
| lz4_fear             | 650 MiB/s   | 1981 MiB/s    | 0.2284	     |
| snap                 | 1687 MiB/s  | 3690 MiB/s    | 0.2243      |

10 Mb dickens
|    Compressor        | Compression | Decompression | Ratio		 |
|----------------------|-------------|---------------|---------------|
| lz4_flex             | 442 MiB/s   | 2953 MiB/s    | 0.6373 |
| lzzzz (lz4 1.10.0)   | 438 MiB/s   | 3042 MiB/s    | 0.6372 |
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
lz4_flex = { version = "0.15" }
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
The benchmark is run with criterion, the test files are in the benches folder.

Currently 4 implementations are compared, this one, [lz-fear](https://github.com/main--/rust-lz-fear), the [c version via rust bindings](https://crates.io/crates/lzzzz) and [snappy](https://github.com/burntsushi/rust-snappy).

- lz4_cpp: https://crates.io/crates/lzzzz
- lz-fear: https://github.com/main--/rust-lz-fear
- snap: https://github.com/burntsushi/rust-snappy 

Tested on AMD Ryzen 7 5900HX, rustc 1.69.0 (84c898d65 2023-04-16), Manjaro, CPU Boost Disabled, CPU 3GHZ

### Results v0.11.0 02-06-2023 (safe-decode and safe-encode off)
`cargo bench --no-default-features`

![Compress](./compress_bench.svg)

![Decompress](./decompress_bench.svg)

### Results v0.11.0 02-06-2023 (safe-decode and safe-encode on)
`cargo bench`

![Compress](./compress_bench_safe.svg)

![Decompress](./decompress_bench_safe.svg)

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

## Migrate from v0.10 to v0.11.1
To migrate, just remove the `checked-decode` feature flag if you used it.


