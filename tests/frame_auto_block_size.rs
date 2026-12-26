#![cfg(feature = "frame")]

use std::io::{Read, Write};

use lz4_flex::frame::{BlockMode, BlockSize, FrameDecoder, FrameEncoder, FrameInfo};

const BD_MAX_64KB: u8 = 4;
const BD_MAX_256KB: u8 = 5;
const BD_MAX_1MB: u8 = 6;
const LARGE_PAYLOAD_LEN: usize = 512 * 1024;

fn frame_bd_block_size(frame_bytes: &[u8]) -> u8 {
    assert!(
        frame_bytes.len() >= 7,
        "frame shorter than minimum LZ4 frame header: {} bytes",
        frame_bytes.len()
    );
    assert_eq!(
        &frame_bytes[..4],
        &[0x04, 0x22, 0x4D, 0x18],
        "expected LZ4 frame magic bytes"
    );
    (frame_bytes[5] >> 4) & 0x7
}

fn large_payload() -> Vec<u8> {
    (0..LARGE_PAYLOAD_LEN)
        .map(|i| ((i % 251) ^ ((i / 1024) % 251)) as u8)
        .collect()
}

fn assert_round_trip(compressed_stream: &[u8], frames: &[(&[u8], &[u8])]) {
    let mut decoder = FrameDecoder::new(compressed_stream);
    for (idx, &(_, expected)) in frames.iter().enumerate() {
        let mut decoded = Vec::new();
        decoder
            .read_to_end(&mut decoded)
            .unwrap_or_else(|e| panic!("FrameDecoder failed on frame {idx}: {e}"));
        assert_eq!(
            decoded.as_slice(),
            expected,
            "FrameDecoder mismatch on frame {idx}"
        );
    }
    let mut trailing = Vec::new();
    let trailing_bytes = decoder.read_to_end(&mut trailing).unwrap();
    assert_eq!(trailing_bytes, 0, "unexpected trailing frame data");

    for (idx, &(frame_bytes, expected)) in frames.iter().enumerate() {
        let mut decoded_c90 = Vec::new();
        lzzzz::lz4f::decompress_to_vec(frame_bytes, &mut decoded_c90)
            .unwrap_or_else(|e| panic!("lzzzz failed to decompress frame {idx}: {e}"));
        assert_eq!(
            decoded_c90.as_slice(),
            expected,
            "lzzzz round-trip mismatch on frame {idx}"
        );
    }
}

#[test]
fn auto_block_size_recomputes_from_small_to_large_frame() {
    let small = [0x11u8; 4];
    let large = large_payload();

    let mut enc = FrameEncoder::new(Vec::new());
    enc.write_all(&small).unwrap();
    enc.try_finish().unwrap();
    let frame1_len = enc.get_ref().len();

    assert_eq!(enc.frame_info().block_size, BlockSize::Auto);

    enc.write_all(&large).unwrap();
    let stream = enc.finish().unwrap();

    assert_eq!(frame_bd_block_size(&stream[..frame1_len]), BD_MAX_64KB);
    assert_eq!(frame_bd_block_size(&stream[frame1_len..]), BD_MAX_256KB);
    assert_round_trip(
        &stream,
        &[
            (&stream[..frame1_len], &small),
            (&stream[frame1_len..], &large),
        ],
    );
}

#[test]
fn auto_block_size_recomputes_from_large_to_small_frame() {
    let large = large_payload();
    let small = [0x22u8; 4];

    let mut enc = FrameEncoder::new(Vec::new());
    enc.write_all(&large).unwrap();
    enc.try_finish().unwrap();
    let frame1_len = enc.get_ref().len();

    enc.write_all(&small).unwrap();
    let stream = enc.finish().unwrap();

    assert_eq!(frame_bd_block_size(&stream[..frame1_len]), BD_MAX_256KB);
    assert_eq!(frame_bd_block_size(&stream[frame1_len..]), BD_MAX_64KB);
    assert_round_trip(
        &stream,
        &[
            (&stream[..frame1_len], &large),
            (&stream[frame1_len..], &small),
        ],
    );
}

#[test]
fn auto_block_size_after_empty_first_frame() {
    let large = large_payload();

    let mut enc = FrameEncoder::new(Vec::new());
    enc.try_finish().unwrap();
    let frame1_len = enc.get_ref().len();

    enc.write_all(&large).unwrap();
    let stream = enc.finish().unwrap();

    assert_eq!(frame_bd_block_size(&stream[..frame1_len]), BD_MAX_64KB);
    assert_eq!(frame_bd_block_size(&stream[frame1_len..]), BD_MAX_256KB);
    assert_round_trip(
        &stream,
        &[
            (&stream[..frame1_len], &[]),
            (&stream[frame1_len..], &large),
        ],
    );
}

#[test]
fn auto_block_size_stays_fixed_within_multi_write_single_frame() {
    let part1 = [0x33u8; 4];
    let part2 = vec![0x44u8; LARGE_PAYLOAD_LEN];

    let mut enc = FrameEncoder::new(Vec::new());
    enc.write_all(&part1).unwrap();
    enc.write_all(&part2).unwrap();
    let stream = enc.finish().unwrap();

    assert_eq!(frame_bd_block_size(&stream), BD_MAX_64KB);

    let mut expected = Vec::with_capacity(part1.len() + part2.len());
    expected.extend_from_slice(&part1);
    expected.extend_from_slice(&part2);
    assert_round_trip(&stream, &[(&stream, &expected)]);
}

#[test]
fn explicit_block_size_preserved_across_frames() {
    let small = [0x55u8; 4];
    let large = large_payload();

    let frame_info = FrameInfo::new().block_size(BlockSize::Max1MB);
    let mut enc = FrameEncoder::with_frame_info(frame_info, Vec::new());
    enc.write_all(&small).unwrap();
    enc.try_finish().unwrap();
    let frame1_len = enc.get_ref().len();

    enc.write_all(&large).unwrap();
    let stream = enc.finish().unwrap();

    assert_eq!(frame_bd_block_size(&stream[..frame1_len]), BD_MAX_1MB);
    assert_eq!(frame_bd_block_size(&stream[frame1_len..]), BD_MAX_1MB);
    assert_round_trip(
        &stream,
        &[
            (&stream[..frame1_len], &small),
            (&stream[frame1_len..], &large),
        ],
    );
}

#[test]
fn auto_block_size_recomputes_in_linked_mode() {
    let small = [0x66u8; 4];
    let large = large_payload();

    let frame_info = FrameInfo::new()
        .block_mode(BlockMode::Linked)
        .content_checksum(true);
    assert_eq!(frame_info.block_size, BlockSize::Auto);

    let mut enc = FrameEncoder::with_frame_info(frame_info, Vec::new());
    enc.write_all(&small).unwrap();
    enc.try_finish().unwrap();
    let frame1_len = enc.get_ref().len();

    enc.write_all(&large).unwrap();
    let stream = enc.finish().unwrap();

    assert_eq!(frame_bd_block_size(&stream[..frame1_len]), BD_MAX_64KB);
    assert_eq!(frame_bd_block_size(&stream[frame1_len..]), BD_MAX_256KB);
    assert_round_trip(
        &stream,
        &[
            (&stream[..frame1_len], &small),
            (&stream[frame1_len..], &large),
        ],
    );
}
