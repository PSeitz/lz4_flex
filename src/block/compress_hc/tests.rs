use super::*;
use crate::block::decompress;
use crate::sink::SliceSink;
use alloc::vec;
use alloc::vec::Vec;

fn roundtrip(input: &[u8], level: u8) -> usize {
    let mut output = vec![0u8; crate::block::compress::get_maximum_output_size(input.len())];
    let mut sink = SliceSink::new(&mut output, 0);
    let compressed_size = compress_hc(input, &mut sink, level).unwrap();
    let decompressed = decompress(&output[..compressed_size], input.len()).unwrap();
    assert_eq!(input, decompressed.as_slice(), "level {level}");
    compressed_size
}

#[test]
fn test_compress_hc_roundtrip_levels() {
    let large_input: Vec<u8> = (0..10_000).map(|i| ((i * 7 + 13) % 256) as u8).collect();
    let inputs: &[&[u8]] = &[
        b"Hi",
        b"Hello, this is a test string that should be compressed!",
        b"AAAAAAAAAAABBBBBAAABBBBBBBAAAAAAA",
        b"The quick brown fox jumps over the lazy dog. The quick brown fox jumps over the lazy dog.",
        &large_input,
    ];

    for input in inputs {
        for level in [0, 1, 2, 3, 9, 10, 11, 12, 17, 20] {
            assert!(roundtrip(input, level) > 0);
        }
    }
}

#[test]
fn test_compress_hc_level_12_better_than_level_9() {
    // Level 12 (optimal) should produce same or smaller output than level 9 (HC)
    let input: Vec<u8> = (0..1000)
        .map(|i| {
            let patterns = [b"ABCD", b"EFGH", b"IJKL", b"MNOP"];
            patterns[(i / 50) % 4][i % 4]
        })
        .collect();

    let hc_size = roundtrip(&input, 9);
    let opt_size = roundtrip(&input, 12);

    assert!(
        opt_size <= hc_size,
        "Level 12 ({opt_size}) should be <= Level 9 ({hc_size})"
    );
}

#[test]
fn test_compress_hc_level_10_all_same() {
    let input = vec![0x42u8; 5000];
    let compressed_size = roundtrip(&input, 10);
    assert!(
        compressed_size < input.len() / 10,
        "Should compress very well"
    );
}

/// Exact compressed sizes for larger structured inputs. These inputs separate
/// the different HC strategies much better than tiny toy strings, so they are
/// useful as a regression net for compression ratio changes.
#[test]
fn test_compressed_sizes_exact() {
    let html_like: Vec<u8> = (0..10_000)
        .flat_map(|i| match i % 7 {
            0 => b"<div class=\"item\">".to_vec(),
            1 => format!("content {i} here ").into_bytes(),
            2 => b"</div>\n".to_vec(),
            3 => b"<span style=\"color:red\">".to_vec(),
            4 => format!("value={i} ").into_bytes(),
            5 => b"</span>".to_vec(),
            _ => b"<br/>\n".to_vec(),
        })
        .collect();

    let json_like: Vec<u8> = (0..2_000)
        .flat_map(|i| {
            format!(
                "{{\"id\":{i},\"name\":\"user_{}\",\"score\":{},\"active\":true}},\n",
                i % 100,
                i * 7 % 1000,
            )
            .into_bytes()
        })
        .collect();

    let code_like: Vec<u8> = (0..3_000)
        .flat_map(|i| match i % 5 {
            0 => format!("    let value_{} = compute(input[{}]);\n", i % 50, i).into_bytes(),
            1 => b"    if value > threshold {\n".to_vec(),
            2 => format!("        result += value_{} * weight;\n", i % 50).into_bytes(),
            3 => b"    }\n".to_vec(),
            _ => format!("    // step {i}\n").into_bytes(),
        })
        .collect();

    // (level, html_like, json_like, code_like)
    let expected: &[(u8, usize, usize, usize)] = &[
        (1, 16_350, 16_183, 6_246),
        (4, 15_642, 16_363, 6_081),
        (9, 15_111, 15_482, 5_984),
        (10, 15_153, 15_102, 5_990),
        (12, 15_100, 15_083, 5_979),
    ];

    for &(level, expected_html_like, expected_json_like, expected_code_like) in expected {
        assert_eq!(
            roundtrip(&html_like, level),
            expected_html_like,
            "html_like @ level {level}"
        );
        assert_eq!(
            roundtrip(&json_like, level),
            expected_json_like,
            "json_like @ level {level}"
        );
        assert_eq!(
            roundtrip(&code_like, level),
            expected_code_like,
            "code_like @ level {level}"
        );
    }
}
