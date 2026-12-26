#![cfg(feature = "frame")]

use std::io::{ErrorKind, Read, Write};

use lz4_flex::frame::{BlockMode, BlockSize, FrameDecoder, FrameEncoder, FrameInfo};

#[test]
fn max4mb_streaming_small_block_does_not_allocate_4mib() {
    let input = include_bytes!("../benches/compression_1k.txt");
    let info = FrameInfo::new().block_size(BlockSize::Max4MB);
    let mut enc = FrameEncoder::with_frame_info(info, Vec::new());
    enc.write_all(input).unwrap();
    enc.flush().unwrap();
    let frame = enc.finish().unwrap();

    let mut out = Vec::new();
    let n = FrameDecoder::new(&frame[..]).read_to_end(&mut out).unwrap();
    assert_eq!(n, input.len());
    assert_eq!(out, input);
    assert!(
        out.capacity() < 256 * 1024,
        "expected bounded capacity < 256 KiB, got {}",
        out.capacity()
    );
}

#[test]
fn max4mb_flushed_small_blocks_bounded_capacity() {
    let input = &include_bytes!("../benches/xml_collection.xml")[..50 * 1024];
    for mode in [BlockMode::Independent, BlockMode::Linked] {
        let info = FrameInfo::new()
            .block_size(BlockSize::Max4MB)
            .block_mode(mode);
        let mut enc = FrameEncoder::with_frame_info(info, Vec::new());
        for chunk in input.chunks(1024) {
            enc.write_all(chunk).unwrap();
            enc.flush().unwrap();
        }
        let frame = enc.finish().unwrap();

        let mut out = Vec::new();
        let n = FrameDecoder::new(&frame[..]).read_to_end(&mut out).unwrap();
        assert_eq!(n, input.len(), "mode={mode:?}");
        assert_eq!(out, input, "mode={mode:?}");
        assert!(
            out.capacity() < 512 * 1024,
            "mode={mode:?}: expected bounded capacity < 512 KiB, got {}",
            out.capacity()
        );
    }
}

#[test]
fn forged_content_size_bounded_by_max_expansion() {
    let info = FrameInfo::new()
        .block_size(BlockSize::Max4MB)
        .content_size(Some(4 * 1024 * 1024));
    let mut enc = FrameEncoder::with_frame_info(info, Vec::new());
    enc.write_all(b"hello world! hello world!").unwrap();
    enc.flush().unwrap();
    let mut raw = enc.into_inner();
    raw.extend_from_slice(&0u32.to_le_bytes());

    let mut out = Vec::new();
    let err = FrameDecoder::new(&raw[..])
        .read_to_end(&mut out)
        .expect_err("forged content_size frame must fail");
    assert_eq!(err.kind(), ErrorKind::InvalidData);
    assert!(
        out.capacity() <= 256 * 1024,
        "expected bounded capacity <= 256 KiB, got {}",
        out.capacity()
    );
}

#[test]
fn highly_compressible_zeros_roundtrip_near_max_expansion() {
    let zeros_256k = vec![0u8; 256 * 1024];
    for mode in [BlockMode::Independent, BlockMode::Linked] {
        let info = FrameInfo::new()
            .block_size(BlockSize::Max256KB)
            .block_mode(mode);
        let mut enc = FrameEncoder::with_frame_info(info, Vec::new());
        enc.write_all(&zeros_256k).unwrap();
        enc.flush().unwrap();
        let frame = enc.finish().unwrap();

        let mut out = Vec::new();
        let n = FrameDecoder::new(&frame[..]).read_to_end(&mut out).unwrap();
        assert_eq!(n, zeros_256k.len(), "Max256KB mode={mode:?}");
        assert_eq!(out, zeros_256k, "Max256KB mode={mode:?}");
    }

    let zeros_64k = vec![0u8; 64 * 1024];
    let info = FrameInfo::new().block_size(BlockSize::Max64KB);
    let mut enc = FrameEncoder::with_frame_info(info, Vec::new());
    enc.write_all(&zeros_64k).unwrap();
    enc.flush().unwrap();
    let frame = enc.finish().unwrap();

    let mut out = Vec::new();
    let n = FrameDecoder::new(&frame[..]).read_to_end(&mut out).unwrap();
    assert_eq!(n, zeros_64k.len(), "Max64KB");
    assert_eq!(out, zeros_64k, "Max64KB");
}

#[test]
fn read_to_end_preserves_existing_buf_prefix_linked_and_indep() {
    let payload: Vec<u8> = (0..160 * 1024usize)
        .map(|i| ((i * 31 + i / 257) & 0xff) as u8)
        .collect();
    let prefix = b"prefix:";

    for mode in [BlockMode::Independent, BlockMode::Linked] {
        let info = FrameInfo::new()
            .block_size(BlockSize::Max64KB)
            .block_mode(mode);
        let mut enc = FrameEncoder::with_frame_info(info, Vec::new());
        enc.write_all(&payload).unwrap();
        enc.flush().unwrap();
        let frame = enc.finish().unwrap();

        let mut out = prefix.to_vec();
        let n = FrameDecoder::new(&frame[..]).read_to_end(&mut out).unwrap();
        assert_eq!(n, payload.len(), "mode={mode:?}");
        assert_eq!(&out[..prefix.len()], prefix, "mode={mode:?}");
        assert_eq!(&out[prefix.len()..], &payload[..], "mode={mode:?}");
    }
}
