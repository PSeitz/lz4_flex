#![cfg(feature = "alloc")]

use lz4_flex::block::{
    compress, compress_with_dict, decompress, decompress_with_dict, DecompressError,
};

const SPARE_CAPACITY_LIMIT: usize = 4 * 1024;

fn sample_json_log_line() -> Vec<u8> {
    br#"{"ts":"2026-12-26T21:36:36Z","level":"INFO","service":"ingestor","region":"us-east-1","request_id":"req-0192837465abcdef","status":200,"latency_ms":12,"msg":"accepted batch of events from upstream producer accepted batch of events from upstream producer","bytes":4096}"#.to_vec()
}

fn sample_dict() -> Vec<u8> {
    let mut dict = Vec::with_capacity(4 * 1024);
    let pattern = br#"{"ts":"2026-12-26T21:00:00Z","level":"INFO","service":"ingestor","region":"us-east-1","msg":"accepted batch of events from upstream producer"}"#;
    while dict.len() < 4 * 1024 {
        let remaining = 4 * 1024 - dict.len();
        dict.extend_from_slice(&pattern[..remaining.min(pattern.len())]);
    }
    dict
}

#[test]
fn decompress_with_large_upper_bound_reclaims_spare_capacity() {
    let input = sample_json_log_line();
    let compressed = compress(&input);

    let decompressed = decompress(&compressed, 1_000_000).unwrap();

    assert_eq!(decompressed, input);
    assert!(
        decompressed.capacity() < SPARE_CAPACITY_LIMIT,
        "expected capacity < {SPARE_CAPACITY_LIMIT}, got {}",
        decompressed.capacity()
    );
}

#[test]
fn decompress_with_dict_large_upper_bound_reclaims_spare_capacity() {
    let dict = sample_dict();
    let input = sample_json_log_line();
    let compressed = compress_with_dict(&input, &dict);

    let decompressed = decompress_with_dict(&compressed, 1_000_000, &dict).unwrap();

    assert_eq!(decompressed, input);
    assert!(
        decompressed.capacity() < SPARE_CAPACITY_LIMIT,
        "expected capacity < {SPARE_CAPACITY_LIMIT}, got {}",
        decompressed.capacity()
    );
}

#[test]
fn decompress_does_not_oom_on_huge_upper_bound() {
    let input = sample_json_log_line();
    let dict = sample_dict();
    let compressed = compress(&input);
    let compressed_dict = compress_with_dict(&input, &dict);

    let decompressed = decompress(&compressed, usize::MAX).unwrap();
    assert_eq!(decompressed, input);
    assert!(
        decompressed.capacity() < SPARE_CAPACITY_LIMIT,
        "expected capacity < {SPARE_CAPACITY_LIMIT}, got {}",
        decompressed.capacity()
    );

    let decompressed_dict = decompress_with_dict(&compressed_dict, usize::MAX, &dict).unwrap();
    assert_eq!(decompressed_dict, input);
    assert!(
        decompressed_dict.capacity() < SPARE_CAPACITY_LIMIT,
        "expected capacity < {SPARE_CAPACITY_LIMIT}, got {}",
        decompressed_dict.capacity()
    );
}

#[test]
fn decompress_highly_compressible_zeros_near_255x_bound() {
    let dict = vec![0u8; 4 * 1024];

    for size in [64 * 1024, 256 * 1024] {
        let input = vec![0u8; size];

        let compressed = compress(&input);
        assert_eq!(decompress(&compressed, 1_000_000).unwrap(), input);
        assert_eq!(decompress(&compressed, size).unwrap(), input);

        let compressed_dict = compress_with_dict(&input, &dict);
        assert_eq!(
            decompress_with_dict(&compressed_dict, 1_000_000, &dict).unwrap(),
            input
        );
        assert_eq!(
            decompress_with_dict(&compressed_dict, size, &dict).unwrap(),
            input
        );
    }
}

#[test]
fn decompress_exact_size_and_error_cases_preserved() {
    assert!(matches!(
        decompress(&[], 1_000_000),
        Err(DecompressError::ExpectedAnotherByte)
    ));
    assert!(matches!(
        decompress(&[0x20, b'a', b'a', 1, 0], 1),
        Err(DecompressError::OutputTooSmall {
            expected: 2,
            actual: 1,
        })
    ));

    let input = sample_json_log_line();
    let compressed = compress(&input);
    let decompressed = decompress(&compressed, input.len()).unwrap();
    assert_eq!(decompressed, input);
    assert_eq!(decompressed.capacity(), input.len());
}
