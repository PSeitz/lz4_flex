#![cfg(feature = "frame")]

use std::io::{Read, Write};

use lz4_flex::frame::{BlockSize, FrameDecoder, FrameEncoder, FrameInfo};

/// Offsets of the end of every data block, plus the offset of the end mark.
fn frame_block_offsets(compressed: &[u8]) -> (Vec<usize>, usize) {
    // Magic number, FLG, BD, optional content size and dictionary id, HC.
    let flg = compressed[4];
    let mut offset = 4 + 2;
    if flg & 0x08 != 0 {
        offset += 8;
    }
    if flg & 0x01 != 0 {
        offset += 4;
    }
    offset += 1;
    let mut block_ends = Vec::new();
    loop {
        let size = u32::from_le_bytes(compressed[offset..offset + 4].try_into().unwrap());
        if size == 0 {
            return (block_ends, offset);
        }
        offset += 4 + (size & 0x7fff_ffff) as usize;
        block_ends.push(offset);
    }
}

#[test]
fn truncated_frame_is_an_error() {
    let data: Vec<u8> = (0..200_000u32)
        .flat_map(|i| format!("line {i}\n").into_bytes())
        .collect();
    let frame_info = FrameInfo::new()
        .block_size(BlockSize::Max64KB)
        .content_checksum(true);
    let mut encoder = FrameEncoder::with_frame_info(frame_info, Vec::new());
    encoder.write_all(&data).unwrap();
    let compressed = encoder.finish().unwrap();
    let (block_ends, end_mark) = frame_block_offsets(&compressed);
    assert!(block_ends.len() > 1);
    assert_eq!(end_mark, *block_ends.last().unwrap());

    // Cut inside the frame header, at a block boundary, one to three bytes into
    // the next block size, and right before the end mark.
    for cut in [
        1,
        2,
        3,
        4,
        5,
        6,
        block_ends[0],
        block_ends[0] + 1,
        block_ends[0] + 2,
        block_ends[0] + 3,
        end_mark,
    ] {
        let truncated = &compressed[..cut];

        let mut dec = FrameDecoder::new(truncated);
        let mut out = Vec::new();
        let err = dec
            .read_to_end(&mut out)
            .expect_err(&format!("read_to_end, cut at {cut}"));
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::UnexpectedEof,
            "read_to_end, cut at {cut}"
        );

        let mut dec = FrameDecoder::new(truncated);
        let mut buf = [0u8; 4096];
        let err = loop {
            match dec.read(&mut buf) {
                Ok(0) => panic!("read returned end of stream for cut at {cut}"),
                Ok(_) => continue,
                Err(err) => break err,
            }
        };
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::UnexpectedEof,
            "read, cut at {cut}"
        );
    }
}
