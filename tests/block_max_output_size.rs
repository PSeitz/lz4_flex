#![forbid(unsafe_code)]

use lz4_flex::block::{
    compress_into, compress_into_with_dict, compress_into_with_table, decompress_into,
    decompress_into_with_dict, get_maximum_output_size, CompressTable,
};

struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        assert_ne!(seed, 0);
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut buf = vec![0u8; len];
        for chunk in buf.chunks_mut(8) {
            let word = self.next_u64().to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
        buf
    }
}

#[test]
fn max_output_size_matches_lz4_spec_formula() {
    const BOUND_4MB: usize = get_maximum_output_size(4 * 1024 * 1024);
    assert_eq!(BOUND_4MB, 4 * 1024 * 1024 + (4 * 1024 * 1024) / 255 + 16);

    let sizes = [
        0,
        1,
        12,
        13,
        15,
        254,
        255,
        256,
        4096,
        65_536,
        262_144,
        1_048_576,
        4 * 1024 * 1024,
    ];
    for n in sizes {
        assert_eq!(
            get_maximum_output_size(n),
            n + n / 255 + 16,
            "get_maximum_output_size({n}) did not match LZ4 spec formula"
        );
    }
}

#[test]
fn max_output_size_saturates_without_overflow_near_usize_max() {
    assert_eq!(get_maximum_output_size(usize::MAX), usize::MAX);
    assert_eq!(get_maximum_output_size(usize::MAX - 16), usize::MAX);
}

#[test]
fn incompressible_inputs_fit_exact_max_output_size() {
    let mut rng = XorShift64::new(0x9E37_79B9_7F4A_7C15);

    for n in (0..=520).chain([4096, 65_536, 262_144, 4 * 1024 * 1024]) {
        let input = rng.bytes(n);
        let max_len = get_maximum_output_size(n);
        let mut out = vec![0u8; max_len];
        let written = compress_into(&input, &mut out)
            .unwrap_or_else(|e| panic!("compress_into failed for n={n} (max_len={max_len}): {e}"));
        assert!(written <= out.len());

        let mut decompressed = vec![0u8; n];
        let dec_len = decompress_into(&out[..written], &mut decompressed)
            .unwrap_or_else(|e| panic!("decompress_into failed for n={n}: {e}"));
        assert_eq!(dec_len, n);
        assert_eq!(decompressed, input);
    }

    let dict = rng.bytes(64 * 1024);
    let mut table = CompressTable::large();
    for n in [0, 13, 255, 256, 65_536, 262_144] {
        let input = rng.bytes(n);
        let max_len = get_maximum_output_size(n);

        // compress_into_with_dict
        let mut out_dict = vec![0u8; max_len];
        let written_dict =
            compress_into_with_dict(&input, &mut out_dict, &dict).unwrap_or_else(|e| {
                panic!("compress_into_with_dict failed for n={n} (max_len={max_len}): {e}")
            });
        assert!(written_dict <= out_dict.len());
        let mut decompressed = vec![0u8; n];
        let dec_len =
            decompress_into_with_dict(&out_dict[..written_dict], &mut decompressed, &dict)
                .unwrap_or_else(|e| panic!("decompress_into_with_dict failed for n={n}: {e}"));
        assert_eq!(dec_len, n);
        assert_eq!(decompressed, input);

        // compress_into_with_table
        let mut out_table = vec![0u8; max_len];
        let written_table = compress_into_with_table(&input, &mut out_table, &mut table)
            .unwrap_or_else(|e| {
                panic!("compress_into_with_table failed for n={n} (max_len={max_len}): {e}")
            });
        assert!(written_table <= out_table.len());
        decompressed.fill(0);
        let dec_len = decompress_into(&out_table[..written_table], &mut decompressed)
            .unwrap_or_else(|e| panic!("decompress_into (table) failed for n={n}: {e}"));
        assert_eq!(dec_len, n);
        assert_eq!(decompressed, input);
    }
}

fn build_literal_match_chunks(rng: &mut XorShift64, lit_len: usize, chunk_count: usize) -> Vec<u8> {
    const MATCH4: [u8; 4] = [0xA5, 0x5A, 0xC3, 0x3C];
    let mut input = Vec::with_capacity((lit_len + MATCH4.len()) * chunk_count);
    for _ in 0..chunk_count {
        input.extend_from_slice(&rng.bytes(lit_len));
        input.extend_from_slice(&MATCH4);
    }
    input
}

#[test]
fn adversarial_15_literal_4_match_pattern_fits_exact_bound() {
    let mut rng = XorShift64::new(0xD1B5_4A32_D192_ED03);

    let cases = [
        (
            "15_lit_4_match_x20",
            build_literal_match_chunks(&mut rng, 15, 20),
        ),
        (
            "15_lit_4_match_x4000",
            build_literal_match_chunks(&mut rng, 15, 4000),
        ),
        (
            "270_lit_4_match_x200",
            build_literal_match_chunks(&mut rng, 270, 200),
        ),
    ];
    assert_eq!(cases[0].1.len(), 19 * 20);
    assert_eq!(cases[1].1.len(), 19 * 4000);
    assert_eq!(cases[2].1.len(), 274 * 200);

    for (label, input) in cases {
        let max_len = get_maximum_output_size(input.len());
        let mut out = vec![0u8; max_len];
        let written = compress_into(&input, &mut out)
            .unwrap_or_else(|e| panic!("compress_into failed for {label}: {e}"));
        assert!(written <= out.len());

        let mut decompressed = vec![0u8; input.len()];
        let dec_len = decompress_into(&out[..written], &mut decompressed)
            .unwrap_or_else(|e| panic!("decompress_into failed for {label}: {e}"));
        assert_eq!(dec_len, input.len());
        assert_eq!(decompressed, input);
    }

    #[cfg(feature = "frame")]
    {
        use std::io::{Read, Write};

        use lz4_flex::frame::{BlockSize, FrameDecoder, FrameEncoder, FrameInfo};

        let payload = rng.bytes(4 * 1024 * 1024);
        let frame_info = FrameInfo::new().block_size(BlockSize::Max4MB);
        let mut encoder = FrameEncoder::with_frame_info(frame_info, Vec::new());
        encoder.write_all(&payload).unwrap();
        let compressed = encoder.finish().unwrap();

        let mut decoder = FrameDecoder::new(compressed.as_slice());
        let mut decompressed = Vec::with_capacity(payload.len());
        decoder.read_to_end(&mut decompressed).unwrap();
        assert_eq!(decompressed, payload);
    }
}
