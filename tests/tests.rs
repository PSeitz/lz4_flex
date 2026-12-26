//! Tests.

#[macro_use]
extern crate more_asserts;

use std::iter;

use lz4_compress::compress as lz4_rust_compress;
use lz4_flex::block::{
    compress as compress_block, compress_prepend_size, decompress, decompress_size_prepended,
    decompress_size_prepended_with_dict,
};
#[cfg(feature = "frame")]
use lz4_flex::frame::BlockMode;

const COMPRESSION1K: &[u8] = include_bytes!("../benches/compression_1k.txt");
const COMPRESSION34K: &[u8] = include_bytes!("../benches/compression_34k.txt");
const COMPRESSION65: &[u8] = include_bytes!("../benches/compression_65k.txt");
const COMPRESSION66JSON: &[u8] = include_bytes!("../benches/compression_66k_JSON.txt");
const COMPRESSION10MB: &[u8] = include_bytes!("../benches/dickens.txt");

fn lz4_cpp_block_compress(input: &[u8]) -> Result<Vec<u8>, lzzzz::Error> {
    let mut out = Vec::new();
    lzzzz::lz4::compress_to_vec(input, &mut out, lzzzz::lz4::ACC_LEVEL_DEFAULT).unwrap();
    Ok(out)
}

fn lz4_cpp_block_decompress(input: &[u8], decomp_len: usize) -> Result<Vec<u8>, lzzzz::Error> {
    let mut out = vec![0u8; decomp_len];
    lzzzz::lz4::decompress(input, &mut out)?;
    Ok(out)
}

#[cfg(feature = "frame")]
fn lz4_cpp_frame_compress(input: &[u8], independent: bool) -> Result<Vec<u8>, lzzzz::Error> {
    let pref = lzzzz::lz4f::PreferencesBuilder::new()
        .block_mode(if independent {
            lzzzz::lz4f::BlockMode::Independent
        } else {
            lzzzz::lz4f::BlockMode::Linked
        })
        .build();
    let mut out = Vec::new();
    lzzzz::lz4f::compress_to_vec(input, &mut out, &pref).unwrap();
    Ok(out)
}

#[cfg(feature = "frame")]
fn lz4_cpp_frame_decompress(input: &[u8]) -> Result<Vec<u8>, lzzzz::lz4f::Error> {
    let mut out = Vec::new();
    lzzzz::lz4f::decompress_to_vec(input, &mut out)?;
    Ok(out)
}

#[cfg(feature = "frame")]
pub fn lz4_flex_frame_compress_with(
    frame_info: lz4_flex::frame::FrameInfo,
    input: &[u8],
) -> Result<Vec<u8>, std::io::Error> {
    let buffer = Vec::new();
    let mut enc = lz4_flex::frame::FrameEncoder::with_frame_info(frame_info, buffer);
    std::io::Write::write_all(&mut enc, input)?;
    Ok(enc.finish()?)
}

#[cfg(feature = "frame")]
pub fn lz4_flex_frame_decompress(input: &[u8]) -> Result<Vec<u8>, lz4_flex::frame::Error> {
    let mut de = lz4_flex::frame::FrameDecoder::new(input);
    let mut out = Vec::new();
    std::io::Read::read_to_end(&mut de, &mut out)?;
    Ok(out)
}

/// Test that the compressed string decompresses to the original string.
fn test_roundtrip(bytes: impl AsRef<[u8]>) {
    let bytes = bytes.as_ref();
    // compress with rust, decompress with rust
    let compressed_flex = compress_block(bytes);
    let decompressed = decompress(&compressed_flex, bytes.len()).unwrap();
    assert_eq!(decompressed, bytes);

    // compress with rust, decompress with rust, prepend size
    let compressed_flex = compress_prepend_size(bytes);
    let decompressed = decompress_size_prepended(&compressed_flex).unwrap();
    assert_eq!(decompressed, bytes);

    // Frame format
    // compress with rust, decompress with rust
    #[cfg(feature = "frame")]
    for bm in &[BlockMode::Independent, BlockMode::Linked] {
        let mut frame_info = lz4_flex::frame::FrameInfo::new();
        frame_info.block_mode = *bm;
        let compressed_flex = lz4_flex_frame_compress_with(frame_info, bytes).unwrap();
        let decompressed = lz4_flex_frame_decompress(&compressed_flex).unwrap();
        assert_eq!(decompressed, bytes);
    }

    lz4_cpp_compatibility(bytes);
}

fn lz4_cpp_compatibility(bytes: &[u8]) {
    // compress with lz4 cpp, decompress with rust
    if !bytes.is_empty() {
        // lz4_cpp_block_compress will return empty output for empty input but
        // that's in the bindings and not the linked library.
        let compressed = lz4_cpp_block_compress(bytes).unwrap();
        let decompressed = decompress(&compressed, bytes.len()).unwrap();
        assert_eq!(decompressed, bytes);
    }

    // compress with rust, decompress with lz4 cpp
    let compressed_flex = compress_block(bytes);
    let decompressed = lz4_cpp_block_decompress(&compressed_flex, bytes.len()).unwrap();
    assert_eq!(decompressed, bytes);

    // Frame format
    #[cfg(feature = "frame")]
    {
        // compress with lz4 cpp, decompress with rust
        let compressed = lz4_cpp_frame_compress(bytes, true).unwrap();
        let decompressed = lz4_flex_frame_decompress(&compressed).unwrap();
        assert_eq!(decompressed, bytes);
        let compressed = lz4_cpp_frame_compress(bytes, false).unwrap();
        let decompressed = lz4_flex_frame_decompress(&compressed).unwrap();
        assert_eq!(decompressed, bytes);

        // compress with rust, decompress with lz4 cpp
        //if !bytes.is_empty() {
        // compress_frame won't write a header if nothing is written to it
        // which is more in line with io::Write interface?
        for bm in &[BlockMode::Independent, BlockMode::Linked] {
            let mut frame_info = lz4_flex::frame::FrameInfo::new();
            frame_info.block_mode = *bm;
            let compressed_flex = lz4_flex_frame_compress_with(frame_info, bytes).unwrap();
            let decompressed = lz4_cpp_frame_decompress(&compressed_flex).unwrap();
            assert_eq!(decompressed, bytes);
        }
    }
}

#[test]
fn compare_compression() {
    print_compression_ration(COMPRESSION1K, "1k");
    print_compression_ration(COMPRESSION34K, "34k");
    print_compression_ration(COMPRESSION66JSON, "66k JSON");
    print_compression_ration(COMPRESSION10MB, "10mb");
}

#[test]
fn test_minimum_compression_ratio_block() {
    let compressed = compress_block(COMPRESSION34K);
    let ratio = compressed.len() as f64 / COMPRESSION34K.len() as f64;
    assert_lt!(ratio, 0.585); // TODO check why compression is not deterministic (fails in ci for
                              // 0.58)
    let compressed = compress_block(COMPRESSION65);
    let ratio = compressed.len() as f64 / COMPRESSION65.len() as f64;
    assert_lt!(ratio, 0.574);

    let compressed = compress_block(COMPRESSION66JSON);
    let ratio = compressed.len() as f64 / COMPRESSION66JSON.len() as f64;
    assert_lt!(ratio, 0.229);
}

#[cfg(feature = "frame")]
#[test]
fn test_minimum_compression_ratio_frame() {
    use lz4_flex::frame::FrameInfo;

    let get_ratio = |input| {
        let compressed = lz4_flex_frame_compress_with(FrameInfo::new(), input).unwrap();

        compressed.len() as f64 / input.len() as f64
    };

    let ratio = get_ratio(COMPRESSION34K);
    assert_lt!(ratio, 0.585);

    let ratio = get_ratio(COMPRESSION65);
    assert_lt!(ratio, 0.574);

    let ratio = get_ratio(COMPRESSION66JSON);
    assert_lt!(ratio, 0.235);
}

#[cfg(feature = "frame")]
#[test]
fn test_frame_zero_size_uncompressed_block_is_rejected() {
    use lz4_flex::frame::{Error, FrameInfo};

    let mut frame_info = FrameInfo::new();
    frame_info.content_size = Some(COMPRESSION1K.len() as u64);
    let compressed = lz4_flex_frame_compress_with(frame_info, COMPRESSION1K).unwrap();

    // Keep the 7 byte frame descriptor plus the 8 byte content size, then replace the first
    // block header with an uncompressed block of size 0.
    let mut tampered = compressed[..15].to_vec();
    tampered.extend_from_slice(&0x8000_0000_u32.to_le_bytes());

    // Before, the zero size parsed as an uncompressed block of length 0, which made the
    // decoder report a clean end of stream: an empty but successful read, with the declared
    // content size never checked.
    assert!(matches!(
        lz4_flex_frame_decompress(&tampered),
        Err(Error::InvalidBlockInfo)
    ));
}

use lz_fear::raw::compress2;
use lz_fear::raw::U16Table;
use lz_fear::raw::U32Table;

fn compress_lz4_fear(input: &[u8]) -> Vec<u8> {
    let mut buf = Vec::new();
    if input.len() <= 0xFFFF {
        compress2(input, 0, &mut U16Table::default(), &mut buf).unwrap();
    } else {
        compress2(input, 0, &mut U32Table::default(), &mut buf).unwrap();
    }
    buf
}

fn print_compression_ration(input: &'static [u8], name: &str) {
    println!("\nComparing for {name}");
    let name = "";
    let compressed = compress_block(input);
    // println!("{:?}", compressed);
    println!(
        "lz4_flex block Compression Ratio {:?} {:?}",
        name,
        compressed.len() as f64 / input.len() as f64
    );
    let decompressed = decompress(&compressed, input.len()).unwrap();
    assert_eq!(decompressed, input);

    let compressed = lz4_cpp_block_compress(input).unwrap();
    // println!("{:?}", compressed);
    println!(
        "Lz4 Cpp block Compression Ratio {:?} {:?}",
        name,
        compressed.len() as f64 / input.len() as f64
    );
    let decompressed = decompress(&compressed, input.len()).unwrap();

    assert_eq!(decompressed, input);
    let compressed = lz4_rust_compress(input);
    println!(
        "lz4_rust_compress block Compression Ratio {:?} {:?}",
        name,
        compressed.len() as f64 / input.len() as f64
    );

    assert_eq!(decompressed, input);
    let compressed = compress_lz4_fear(input);
    println!(
        "lz4_fear_compress block Compression Ratio {:?} {:?}",
        name,
        compressed.len() as f64 / input.len() as f64
    );

    let compressed = snap::raw::Encoder::new().compress_vec(input).unwrap();
    println!(
        "snap Compression Ratio {:?} {:?}",
        name,
        compressed.len() as f64 / input.len() as f64
    );

    #[cfg(feature = "frame")]
    {
        let mut frame_info = lz4_flex::frame::FrameInfo::new();
        frame_info.block_mode = BlockMode::Independent;
        //frame_info.block_size = lz4_flex::frame::BlockSize::Max4MB;
        let compressed = lz4_flex_frame_compress_with(frame_info, input).unwrap();
        println!(
            "lz4_flex frame indep Compression Ratio {:?} {:?}",
            name,
            compressed.len() as f64 / input.len() as f64
        );

        let mut frame_info = lz4_flex::frame::FrameInfo::new();
        frame_info.block_mode = BlockMode::Linked;
        let compressed = lz4_flex_frame_compress_with(frame_info, input).unwrap();
        println!(
            "lz4_flex frame linked Compression Ratio {:?} {:?}",
            name,
            compressed.len() as f64 / input.len() as f64
        );

        let compressed = lz4_cpp_frame_compress(input, true).unwrap();
        println!(
            "lz4 cpp frame indep Compression Ratio {:?} {:?}",
            name,
            compressed.len() as f64 / input.len() as f64
        );

        let compressed = lz4_cpp_frame_compress(input, false).unwrap();
        println!(
            "lz4 cpp frame linked Compression Ratio {:?} {:?}",
            name,
            compressed.len() as f64 / input.len() as f64
        );
    }
}

// #[test]
// fn test_ratio() {
//     const COMPRESSION66K: &'static [u8] = include_bytes!("../benches/compression_65k.txt");
//     let compressed = compress(COMPRESSION66K);
//     println!("Compression Ratio 66K {:?}", compressed.len() as f64/ COMPRESSION66K.len()  as
// f64);     let _decompressed = decompress(&compressed).unwrap();

//     let mut vec = Vec::with_capacity(10 + (COMPRESSION66K.len() as f64 * 1.1) as usize);
//     let input = COMPRESSION66K;

//     let bytes_written = compress_into_2(input, &mut vec, 256, 8).unwrap();
//     println!("dict size 256 {:?}", bytes_written as f64/ COMPRESSION66K.len()  as f64);
//     let bytes_written = compress_into_2(input, &mut vec, 512, 7).unwrap();
//     println!("dict size 512 {:?}", bytes_written as f64/ COMPRESSION66K.len()  as f64);
//     let bytes_written = compress_into_2(input, &mut vec, 1024, 6).unwrap();
//     println!("dict size 1024 {:?}", bytes_written as f64/ COMPRESSION66K.len()  as f64);
//     let bytes_written = compress_into_2(input, &mut vec, 2048, 5).unwrap();
//     println!("dict size 2048 {:?}", bytes_written as f64/ COMPRESSION66K.len()  as f64);
//     let bytes_written = compress_into_2(input, &mut vec, 4096, 4).unwrap();
//     println!("dict size 4096 {:?}", bytes_written as f64/ COMPRESSION66K.len()  as f64);
//     let bytes_written = compress_into_2(input, &mut vec, 8192, 3).unwrap();
//     println!("dict size 8192 {:?}", bytes_written as f64/ COMPRESSION66K.len()  as f64);
//     let bytes_written = compress_into_2(input, &mut vec, 16384, 2).unwrap();
//     println!("dict size 16384 {:?}", bytes_written as f64/ COMPRESSION66K.len()  as f64);
//     let bytes_written = compress_into_2(input, &mut vec, 32768, 1).unwrap();
//     println!("dict size 32768 {:?}", bytes_written as f64/ COMPRESSION66K.len()  as f64);

//     // let bytes_written = compress_into_2(input, &mut vec).unwrap();

// }

#[cfg(test)]
mod decompress_error {
    use super::*;

    #[test]
    fn error_case_1() {
        let _err = decompress_size_prepended(&[122, 1, 0, 1, 0, 10, 1, 0]);
    }
    #[test]
    fn error_case_2() {
        let _err = decompress_size_prepended(&[
            44, 251, 49, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0, 0,
        ]);
    }
    #[test]
    fn error_case_3() {
        let _err = decompress_size_prepended(&[
            7, 0, 0, 0, 0, 0, 0, 11, 0, 0, 7, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 1, 0, 0,
        ]);
    }

    #[test]
    fn error_case_4() {
        let _err = decompress_size_prepended(&[0, 61, 0, 0, 0, 7, 0]);
    }

    #[test]
    fn error_case_5() {
        let _err = decompress_size_prepended(&[8, 0, 0, 0, 4, 0, 0, 0]);
    }
}

#[cfg(test)]
mod size_prepended_bound {
    use lz4_flex::block::DecompressError;

    use super::*;

    fn assert_too_large(res: Result<Vec<u8>, DecompressError>, declared: usize, max: usize) {
        match res {
            Err(DecompressError::UncompressedSizeTooLarge {
                declared: d,
                max: m,
            }) => assert_eq!((d, m), (declared, max)),
            other => panic!("expected UncompressedSizeTooLarge, got {other:?}"),
        }
    }

    #[test]
    fn rejects_size_larger_than_input_can_decompress_to() {
        // 5 bytes must not request a 4 GiB allocation
        assert_too_large(
            decompress_size_prepended(&[0xFF, 0xFF, 0xFF, 0xFF, 0x00]),
            u32::MAX as usize,
            255,
        );
        assert_too_large(
            decompress_size_prepended_with_dict(&[0xFF, 0xFF, 0xFF, 0xFF, 0x00], b"dict"),
            u32::MAX as usize,
            255,
        );
    }

    #[test]
    #[cfg(feature = "frame")]
    fn rejects_lz4_frame() {
        // A frame passed to the block API: its magic number 04 22 4D 18 reads as
        // a size of 407,708,164 bytes
        use std::io::Write;
        let mut enc = lz4_flex::frame::FrameEncoder::new(Vec::new());
        enc.write_all(&b"hello world ".repeat(200)).unwrap();
        let frame = enc.finish().unwrap();
        assert_too_large(
            decompress_size_prepended(&frame),
            0x184D2204,
            (frame.len() - 4) * 255,
        );
    }

    #[test]
    fn size_at_bound_is_accepted() {
        // the token alone decodes to 0 bytes, the size check must still let 255 through
        assert_eq!(
            decompress_size_prepended(&[255, 0, 0, 0, 0x00]).unwrap(),
            b""
        );
        assert_too_large(decompress_size_prepended(&[0, 1, 0, 0, 0x00]), 256, 255);
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn highly_compressible_input_roundtrips() {
        let input = vec![0u8; 16 * 1024 * 1024];
        let compressed = compress_prepend_size(&input);
        let ratio = input.len() / (compressed.len() - 4);
        assert_ge!(ratio, 250);
        assert_eq!(decompress_size_prepended(&compressed).unwrap(), input);
        assert_eq!(
            decompress_size_prepended_with_dict(&compressed, b"").unwrap(),
            input
        );
    }
}

#[test]
fn test_end_offset() {
    // the last 5 bytes need to be literals, so the last match block is not allowed to match to the
    // end
    test_roundtrip("AAAAAAAAAAAAAAAAAAAAAAAAaAAAAAAAAAAAAAAAAAAAAAAAA");
    test_roundtrip("AAAAAAAAAAAAAAAAAAAAAAAABBBBBBBBBaAAAAAAAAAAAAAAAAAAAAAAAA");
}
#[test]
fn small_compressible_1() {
    test_roundtrip("AAAAAAAAAAAAAAAAAAAAAAAABBBBBBBBBaAAAAAAAAAAAAAAAAAAAAAAAABBBBBBBBBa");
}
#[test]
fn small_compressible_2() {
    test_roundtrip("AAAAAAAAAAAZZZZZZZZAAAAAAAA");
}

#[test]
fn small_compressible_3() {
    test_roundtrip("AAAAAAAAAAAZZZZZZZZAAAAAAAA");
}

#[test]
fn shakespear1() {
    test_roundtrip("to live or not to live");
}
#[test]
fn shakespear2() {
    test_roundtrip("Love is a wonderful terrible thing");
}
#[test]
fn shakespear3() {
    test_roundtrip("There is nothing either good or bad, but thinking makes it so.");
}
#[test]
fn shakespear4() {
    test_roundtrip("I burn, I pine, I perish.");
}

#[test]
fn text_text() {
    test_roundtrip("Save water, it doesn't grow on trees.");
    test_roundtrip("The panda bear has an amazing black-and-white fur.");
    test_roundtrip("The average panda eats as much as 9 to 14 kg of bamboo shoots a day.");
    test_roundtrip("You are 60% water. Save 60% of yourself!");
    test_roundtrip("To cute to die! Save the red panda!");
}

#[test]
fn not_compressible() {
    test_roundtrip("as6yhol.;jrew5tyuikbfewedfyjltre22459ba");
    test_roundtrip("jhflkdjshaf9p8u89ybkvjsdbfkhvg4ut08yfrr");
}
#[test]
fn short_1() {
    test_roundtrip("ahhd");
    test_roundtrip("ahd");
    test_roundtrip("x-29");
    test_roundtrip("x");
    test_roundtrip("k");
    test_roundtrip(".");
    test_roundtrip("ajsdh");
    test_roundtrip("aaaaaa");
}

#[test]
fn short_2() {
    test_roundtrip("aaaaaabcbcbcbc");
}

#[test]
fn empty_string() {
    test_roundtrip("");
}

#[test]
fn nulls() {
    test_roundtrip("\0\0\0\0\0\0\0\0\0\0\0\0\0");
}

#[test]
fn bug_fuzz() {
    let data = &[
        8, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 46, 0, 0, 8, 0, 138,
    ];
    test_roundtrip(data);
}
#[test]
fn bug_fuzz_2() {
    let data = &[
        122, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 65, 0, 0, 128, 10, 1, 10, 1, 0, 122,
    ];
    test_roundtrip(data);
}
#[test]
fn bug_fuzz_3() {
    let data = &[
        36, 16, 0, 0, 79, 177, 176, 176, 171, 1, 0, 255, 207, 79, 79, 79, 79, 79, 1, 1, 49, 0, 16,
        0, 79, 79, 79, 79, 79, 1, 0, 255, 36, 79, 79, 79, 79, 79, 1, 0, 255, 207, 79, 79, 79, 79,
        79, 1, 0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 8, 207, 1, 207, 207, 79, 199,
        79, 79, 40, 79, 1, 1, 1, 1, 1, 1, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15,
        15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 79, 15, 15, 14, 15, 15, 15, 15, 15, 15,
        15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 61, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 0,
        48, 45, 0, 1, 0, 0, 1, 0,
    ];
    test_roundtrip(data);
}
#[test]
fn bug_fuzz_4() {
    let data = &[147];
    test_roundtrip(data);
}
#[test]
fn buf_fuzz_5() {
    let data = &[
        255, 255, 255, 255, 253, 235, 156, 140, 8, 0, 140, 45, 169, 0, 27, 128, 48, 0, 140, 0, 0,
        255, 255, 255, 253, 235, 156, 140, 8, 61, 255, 255, 255, 255, 65, 239, 254,
    ];

    test_roundtrip(data);
}

#[test]
fn bug_fuzz_6() {
    let data = &[
        181, 181, 181, 181, 181, 147, 147, 147, 0, 0, 255, 218, 44, 0, 177, 44, 0, 233, 177, 74,
        85, 47, 95, 146, 189, 177, 1, 0, 255, 2, 109, 180, 255, 255, 0, 0, 0, 181, 181, 181, 147,
        147, 147, 0, 0, 255, 218, 146, 146, 181, 0, 0, 181,
    ];

    test_roundtrip(data);
}

fn test_decomp(data: &[u8]) {
    let size = u32::from_le_bytes(data[0..4].try_into().unwrap());
    if size > 20_000_000 {
        return;
    }
    // should not panic
    let _ = decompress_size_prepended(data);
    let _ = decompress_size_prepended_with_dict(data, data);
}

#[test]
fn bug_fuzz_7() {
    let data = &[
        39, 0, 0, 0, 0, 0, 0, 237, 0, 0, 0, 0, 0, 0, 16, 0, 0, 4, 0, 0, 0, 39, 32, 0, 2, 0, 162, 5,
        36, 0, 0, 0, 0, 7, 0,
    ];

    test_decomp(data);
}

#[test]
fn bug_fuzz_8() {
    let data = &[
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 10, 0, 0, 10,
    ];

    test_decomp(data);
}

#[test]
fn test_so_many_zeros() {
    let data: Vec<u8> = iter::repeat(0).take(30_000).collect();
    test_roundtrip(data);
}

#[test]
fn compression_works() {
    let s = r#"An iterator that knows its exact length.
        Many Iterators don't know how many times they will iterate, but some do. If an iterator knows how many times it can iterate, providing access to that information can be useful. For example, if you want to iterate backwards, a good start is to know where the end is.
        When implementing an ExactSizeIterator, you must also implement Iterator. When doing so, the implementation of size_hint must return the exact size of the iterator.
        The len method has a default implementation, so you usually shouldn't implement it. However, you may be able to provide a more performant implementation than the default, so overriding it in this case makes sense."#;

    test_roundtrip(s);
    assert!(compress_block(s.as_bytes()).len() < s.len());
}

// #[test]
// fn multi_compress() {
//     let s1 = r#"An iterator that knows its exact length.performant implementation than the
// default, so overriding it in this case makes sense."#;     let s2 = r#"An iterator that knows its
// exact length.performant implementation than the default, so overriding it in this case makes
// sense."#;     let mut out = vec![];
//     compress_into()
//     inverse(s);
//     assert!(compress(s.as_bytes()).len() < s.len());
// }

#[ignore]
#[test]
fn big_compression() {
    let mut s = Vec::with_capacity(80_000_000);

    for n in 0..80_000_000 {
        s.push((n as u8).wrapping_mul(0xA).wrapping_add(33) ^ 0xA2);
    }

    test_roundtrip(s);
}

#[test]
fn test_text_10mb() {
    test_roundtrip(COMPRESSION10MB);
}
#[test]
fn test_json_66k() {
    test_roundtrip(COMPRESSION66JSON);
}
#[test]
fn test_text_65k() {
    test_roundtrip(COMPRESSION65);
}
#[test]
fn test_text_34k() {
    test_roundtrip(COMPRESSION34K);
}

#[test]
fn test_text_1k() {
    test_roundtrip(COMPRESSION1K);
}

use proptest::{prelude::*, test_runner::FileFailurePersistence};

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("regressions"))),
        ..Default::default()
    })]

    #[test]
    fn proptest_roundtrip(v in vec_of_vec()) {
        let data: Vec<u8>  = v.iter().flat_map(|v|v.iter()).cloned().collect::<Vec<_>>();
        test_roundtrip(data);  // sum of the sum of all vectors.
    }

}

fn vec_of_vec() -> impl Strategy<Value = Vec<Vec<u8>>> {
    const N: u8 = 200;

    let length = 0..N;
    length.prop_flat_map(vec_from_length)
}

fn vec_from_length(length: u8) -> impl Strategy<Value = Vec<Vec<u8>>> {
    const K: usize = u8::MAX as usize;
    let mut result = vec![];
    for index in 1..length {
        let inner = proptest::collection::vec(0..index, 0..K);
        result.push(inner);
    }
    result
}

mod proptest_decompress {
    use super::*;
    use lz4_flex::block::{decompress_into, decompress_into_with_dict, DecompressError};

    #[derive(Debug, Clone)]
    enum OffsetChoice {
        One,
        Overlap(u16),
        ExactMatchLength,
        Boundary(u16),
        WindowStart,
        DictOnly(u16),
        DictCrossing(u16),
        Arbitrary(u16),
    }

    #[derive(Debug, Clone)]
    struct SequenceSpec {
        literal_length: usize,
        match_length: usize,
        offset_choice: OffsetChoice,
        seed: u8,
    }

    fn literal_length_strategy() -> impl Strategy<Value = usize> {
        prop_oneof![
            3 => Just(0usize),
            4 => 1usize..=14,
            3 => Just(14usize),
            2 => Just(15usize),
            2 => Just(16usize),
            2 => 17usize..=32,
            1 => 33usize..=280,
        ]
    }

    fn match_length_strategy() -> impl Strategy<Value = usize> {
        prop_oneof![
            3 => Just(4usize),
            4 => 5usize..=15,
            4 => Just(16usize),
            4 => Just(17usize),
            4 => Just(18usize),
            3 => Just(19usize),
            2 => 20usize..=32,
            2 => 33usize..=64,
            1 => 65usize..=280,
        ]
    }

    fn offset_choice_strategy(allow_dict: bool) -> impl Strategy<Value = OffsetChoice> {
        if allow_dict {
            prop_oneof![
                2 => Just(OffsetChoice::One),
                3 => (1u16..=64).prop_map(OffsetChoice::Overlap),
                4 => Just(OffsetChoice::ExactMatchLength),
                3 => prop::sample::select(vec![15u16, 16, 17, 18]).prop_map(OffsetChoice::Boundary),
                2 => Just(OffsetChoice::WindowStart),
                3 => (0u16..=256).prop_map(OffsetChoice::DictOnly),
                4 => (1u16..=18).prop_map(OffsetChoice::DictCrossing),
                2 => (1u16..=2048).prop_map(OffsetChoice::Arbitrary),
            ]
            .boxed()
        } else {
            prop_oneof![
                2 => Just(OffsetChoice::One),
                4 => (1u16..=64).prop_map(OffsetChoice::Overlap),
                5 => Just(OffsetChoice::ExactMatchLength),
                4 => prop::sample::select(vec![15u16, 16, 17, 18]).prop_map(OffsetChoice::Boundary),
                2 => Just(OffsetChoice::WindowStart),
                3 => (1u16..=2048).prop_map(OffsetChoice::Arbitrary),
            ]
            .boxed()
        }
    }

    fn sequence_strategy(allow_dict: bool) -> impl Strategy<Value = SequenceSpec> {
        (
            literal_length_strategy(),
            match_length_strategy(),
            offset_choice_strategy(allow_dict),
            any::<u8>(),
        )
            .prop_map(
                |(literal_length, match_length, offset_choice, seed)| SequenceSpec {
                    literal_length,
                    match_length,
                    offset_choice,
                    seed,
                },
            )
    }

    fn trailing_literals_strategy() -> impl Strategy<Value = usize> {
        prop_oneof![
            3 => Just(0usize),
            4 => 1usize..=14,
            4 => 15usize..=22,
            4 => 23usize..=40,
            3 => 41usize..=72,
        ]
    }

    fn push_extra_length(block: &mut Vec<u8>, mut extra: usize) {
        while extra >= 255 {
            block.push(255);
            extra -= 255;
        }
        block.push(extra as u8);
    }

    fn resolve_offset(
        choice: &OffsetChoice,
        match_length: usize,
        output_len: usize,
        dict_len: usize,
    ) -> usize {
        let max_offset = (output_len + dict_len).min(u16::MAX as usize);
        let raw = match *choice {
            OffsetChoice::One => 1,
            OffsetChoice::Overlap(v) => {
                if match_length <= 1 {
                    1
                } else {
                    1 + (v as usize % (match_length - 1))
                }
            }
            OffsetChoice::ExactMatchLength => match_length,
            OffsetChoice::Boundary(b) => b as usize,
            OffsetChoice::WindowStart => max_offset,
            OffsetChoice::DictOnly(v) => {
                if dict_len >= match_length {
                    let extra = dict_len - match_length;
                    output_len + match_length + (v as usize % (extra + 1))
                } else {
                    max_offset
                }
            }
            OffsetChoice::DictCrossing(v) => {
                if dict_len > 0 && match_length > 1 {
                    let from_dict = 1 + (v as usize % dict_len.min(match_length - 1));
                    output_len + from_dict
                } else {
                    max_offset
                }
            }
            OffsetChoice::Arbitrary(v) => 1 + (v as usize % max_offset),
        };
        raw.clamp(1, max_offset)
    }

    fn encode_sequences(
        dict: &[u8],
        sequences: &[SequenceSpec],
        trailing_literals: usize,
        trailing_seed: u8,
    ) -> (Vec<u8>, Vec<u8>) {
        let mut block = Vec::new();
        let mut expected = Vec::new();

        for (step_idx, seq) in sequences.iter().enumerate() {
            let mut literal_length = seq.literal_length;
            if expected.is_empty() && dict.is_empty() && literal_length == 0 {
                literal_length = 1;
            }
            let literal_token = literal_length.min(15);
            let match_token = (seq.match_length - 4).min(15);
            block.push(((literal_token << 4) | match_token) as u8);

            if literal_length >= 15 {
                push_extra_length(&mut block, literal_length - 15);
            }
            for i in 0..literal_length {
                let byte = seq
                    .seed
                    .wrapping_add((step_idx as u8).wrapping_mul(31))
                    .wrapping_add(i as u8);
                block.push(byte);
                expected.push(byte);
            }

            let offset = resolve_offset(
                &seq.offset_choice,
                seq.match_length,
                expected.len(),
                dict.len(),
            );
            block.extend_from_slice(&(offset as u16).to_le_bytes());

            if seq.match_length >= 19 {
                push_extra_length(&mut block, seq.match_length - 19);
            }

            for _ in 0..seq.match_length {
                let byte = if offset > expected.len() {
                    let dict_offset = offset - expected.len();
                    dict[dict.len() - dict_offset]
                } else {
                    expected[expected.len() - offset]
                };
                expected.push(byte);
            }
        }

        // Final literal-only sequence.
        let literal_token = trailing_literals.min(15);
        block.push((literal_token << 4) as u8);
        if trailing_literals >= 15 {
            push_extra_length(&mut block, trailing_literals - 15);
        }
        for i in 0..trailing_literals {
            let byte = trailing_seed.wrapping_add(i as u8);
            block.push(byte);
            expected.push(byte);
        }

        (block, expected)
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 512,
            failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("regressions"))),
            ..Default::default()
        })]

        #[test]
        fn block_sequences(
            sequences in prop::collection::vec(sequence_strategy(false), 1..=16),
            trailing_literals in trailing_literals_strategy(),
            trailing_seed in any::<u8>(),
            output_slack in 0usize..=64,
        ) {
            let (block, expected) =
                encode_sequences(&[], &sequences, trailing_literals, trailing_seed);

            // Exact-size buffer exercises the safety-margin boundary directly.
            let mut exact = vec![0xAA; expected.len()];
            let written = decompress_into(&block, &mut exact).unwrap();
            prop_assert_eq!(written, expected.len());
            prop_assert_eq!(&exact, &expected);

            // Oversized buffer checks that extra slack keeps the hot loop active and returns the exact length.
            let mut padded = vec![0x55; expected.len() + output_slack];
            let written_padded = decompress_into(&block, &mut padded).unwrap();
            prop_assert_eq!(written_padded, expected.len());
            prop_assert_eq!(&padded[..expected.len()], &expected[..]);

            // Cross-check spec-compliant blocks (LZ4 requires >= 5 trailing literals and
            // >= 12 bytes from the start of the last match to the end of the block) against C90.
            let last_match_len = sequences.last().map_or(0, |s| s.match_length);
            if trailing_literals >= 5 && last_match_len + trailing_literals >= 12 {
                let mut c90_out = vec![0u8; expected.len()];
                let c90_written = lzzzz::lz4::decompress(&block, &mut c90_out).unwrap();
                prop_assert_eq!(c90_written, expected.len());
                prop_assert_eq!(&c90_out, &expected);
            }

            // One byte short must report OutputTooSmall.
            if !expected.is_empty() {
                let mut too_small = vec![0u8; expected.len() - 1];
                let res = decompress_into(&block, &mut too_small);
                prop_assert!(
                    matches!(res, Err(DecompressError::OutputTooSmall { .. })),
                    "expected OutputTooSmall, got {:?}",
                    res
                );
            }
        }

        #[test]
        fn block_sequences_with_dict(
            dict_len in prop_oneof![1usize..=20, 21usize..=64, 65usize..=256],
            dict_seed in any::<u8>(),
            sequences in prop::collection::vec(sequence_strategy(true), 1..=12),
            trailing_literals in trailing_literals_strategy(),
            trailing_seed in any::<u8>(),
            output_slack in 0usize..=64,
        ) {
            let dict: Vec<u8> = (0..dict_len)
                .map(|i| dict_seed.wrapping_add((i as u8).wrapping_mul(17)))
                .collect();
            let (block, expected) =
                encode_sequences(&dict, &sequences, trailing_literals, trailing_seed);

            let mut exact = vec![0xAA; expected.len()];
            let written = decompress_into_with_dict(&block, &mut exact, &dict).unwrap();
            prop_assert_eq!(written, expected.len());
            prop_assert_eq!(&exact, &expected);

            let mut padded = vec![0x55; expected.len() + output_slack];
            let written_padded = decompress_into_with_dict(&block, &mut padded, &dict).unwrap();
            prop_assert_eq!(written_padded, expected.len());
            prop_assert_eq!(&padded[..expected.len()], &expected[..]);

            let last_match_len = sequences.last().map_or(0, |s| s.match_length);
            if trailing_literals >= 5 && last_match_len + trailing_literals >= 12 {
                let mut c90_out = vec![0u8; expected.len()];
                let c90_written =
                    lzzzz::lz4::decompress_with_dict(&block, &mut c90_out, &dict).unwrap();
                prop_assert_eq!(c90_written, expected.len());
                prop_assert_eq!(&c90_out, &expected);
            }
        }

        #[test]
        fn invalid_offsets_hot_and_slow(
            dict_len in prop_oneof![Just(0usize), 1usize..=32],
            literal_length in prop_oneof![0usize..=14, 15usize..=24],
            match_length in prop_oneof![4usize..=18, 19usize..=32],
            trailing_literals in prop_oneof![0usize..=10, 16usize..=48],
            zero_offset in any::<bool>(),
            extra_oob in 1usize..=64,
        ) {
            let dict: Vec<u8> = (0..dict_len).map(|i| i as u8).collect();
            let available = literal_length + dict_len;
            let bad_offset = if zero_offset {
                0usize
            } else {
                (available + extra_oob).min(u16::MAX as usize)
            };
            prop_assume!(zero_offset || bad_offset > available);

            let mut block = Vec::new();
            let literal_token = literal_length.min(15);
            let match_token = (match_length - 4).min(15);
            block.push(((literal_token << 4) | match_token) as u8);
            if literal_length >= 15 {
                push_extra_length(&mut block, literal_length - 15);
            }
            block.resize(block.len() + literal_length, b'x');
            block.extend_from_slice(&(bad_offset as u16).to_le_bytes());
            if match_length >= 19 {
                push_extra_length(&mut block, match_length - 19);
            }
            let trailing_token = trailing_literals.min(15);
            block.push((trailing_token << 4) as u8);
            if trailing_literals >= 15 {
                push_extra_length(&mut block, trailing_literals - 15);
            }
            block.resize(block.len() + trailing_literals, b'y');

            let mut out = vec![0u8; literal_length + match_length + trailing_literals + 64];
            let result = if dict.is_empty() {
                decompress_into(&block, &mut out)
            } else {
                decompress_into_with_dict(&block, &mut out, &dict)
            };

            if zero_offset {
                prop_assert!(
                    matches!(result, Err(DecompressError::OffsetZero)),
                    "expected OffsetZero, got {:?}",
                    result
                );
            } else {
                prop_assert!(
                    matches!(result, Err(DecompressError::OffsetOutOfBounds)),
                    "expected OffsetOutOfBounds, got {:?}",
                    result
                );
            }
        }

        #[test]
        fn arbitrary_bytes_never_panic(
            input in prop::collection::vec(any::<u8>(), 0..=256),
            dict in prop::collection::vec(any::<u8>(), 0..=64),
            output_len in 0usize..=512,
        ) {
            let mut out = vec![0u8; output_len];
            if let Ok(written) = decompress_into(&input, &mut out) {
                prop_assert!(written <= output_len);
                let mut c90_out = vec![0u8; output_len];
                if let Ok(c90_written) = lzzzz::lz4::decompress(&input, &mut c90_out) {
                    prop_assert_eq!(written, c90_written);
                    prop_assert_eq!(&out[..written], &c90_out[..c90_written]);
                }
            }

            let mut dict_out = vec![0u8; output_len];
            if let Ok(written) = decompress_into_with_dict(&input, &mut dict_out, &dict) {
                prop_assert!(written <= output_len);
                let mut c90_out = vec![0u8; output_len];
                if let Ok(c90_written) =
                    lzzzz::lz4::decompress_with_dict(&input, &mut c90_out, &dict)
                {
                    prop_assert_eq!(written, c90_written);
                    prop_assert_eq!(&dict_out[..written], &c90_out[..c90_written]);
                }
            }
        }
    }
}

#[cfg(feature = "frame")]
mod frame {
    use lz4_flex::frame::{BlockSize, Error, FrameEncoder, FrameInfo};

    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn concatenated() {
        let mut enc = lz4_flex::frame::FrameEncoder::new(Vec::new());
        enc.write_all(COMPRESSION1K).unwrap();
        enc.try_finish().unwrap();
        enc.write_all(COMPRESSION34K).unwrap();
        let compressed = enc.finish().unwrap();

        let mut dec = lz4_flex::frame::FrameDecoder::new(&*compressed);
        let mut uncompressed = Vec::new();
        dec.read_to_end(&mut uncompressed).unwrap();
        assert_eq!(&*uncompressed, COMPRESSION1K);
        uncompressed.clear();
        dec.read_to_end(&mut uncompressed).unwrap();
        assert_eq!(&*uncompressed, COMPRESSION34K);
    }

    #[test]
    fn try_finish_empty_twice() {
        let mut enc = lz4_flex::frame::FrameEncoder::new(Vec::new());
        enc.write_all(b"").unwrap();
        enc.try_finish().unwrap();
        let after_first = enc.get_ref().len();
        enc.try_finish().unwrap();
        assert_eq!(enc.get_ref().len(), after_first);

        let compressed = enc.finish().unwrap();
        let mut dec = lz4_flex::frame::FrameDecoder::new(&*compressed);
        let mut uncompressed = Vec::new();
        dec.read_to_end(&mut uncompressed).unwrap();
        assert_eq!(&*uncompressed, b"");
    }

    #[test]
    fn read_to_string_character_across_blocks() {
        // The two bytes of 'é' end up in different blocks.
        let mut enc = lz4_flex::frame::FrameEncoder::new(Vec::new());
        enc.write_all(b"abc").unwrap();
        enc.flush().unwrap();
        enc.write_all(&[0xC3]).unwrap();
        enc.flush().unwrap();
        enc.write_all(&[0xA9]).unwrap();
        enc.write_all(b"def").unwrap();
        let compressed = enc.finish().unwrap();

        let mut text = String::new();
        let read = lz4_flex::frame::FrameDecoder::new(&*compressed)
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "abc\u{e9}def");
        assert_eq!(read, text.len());
    }

    #[test]
    fn read_to_string_keeps_buf_on_invalid_utf8() {
        let mut enc = lz4_flex::frame::FrameEncoder::new(Vec::new());
        enc.write_all(b"abc").unwrap();
        enc.flush().unwrap();
        enc.write_all(&[0xFF]).unwrap();
        let compressed = enc.finish().unwrap();

        let mut text = String::from("kept");
        let err = lz4_flex::frame::FrameDecoder::new(&*compressed)
            .read_to_string(&mut text)
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(text, "kept");
    }

    #[test]
    fn checksums() {
        for &input in &[COMPRESSION34K, COMPRESSION66JSON] {
            // Block checksum
            let mut frame_info = lz4_flex::frame::FrameInfo::new();
            frame_info.block_checksums = true;
            let mut compressed = lz4_flex_frame_compress_with(frame_info, input).unwrap();
            // roundtrip
            let uncompressed = lz4_flex_frame_decompress(&compressed).unwrap();
            assert_eq!(uncompressed, input);
            // corrupt last block checksum, which is at 8th to 4th last bytes of the compressed
            // output
            let compressed_len = compressed.len();
            compressed[compressed_len - 5] ^= 0xFF;
            match lz4_flex_frame_decompress(&compressed) {
                Err(lz4_flex::frame::Error::BlockChecksumError) => (),
                r => panic!("{:?}", r),
            }

            // Content checksum
            let mut frame_info = lz4_flex::frame::FrameInfo::new();
            frame_info.content_checksum = true;
            let mut compressed = lz4_flex_frame_compress_with(frame_info, input).unwrap();
            // roundtrip
            let uncompressed = lz4_flex_frame_decompress(&compressed).unwrap();
            assert_eq!(uncompressed, input);

            // corrupt content checksum, which is the last 4 bytes of the compressed output
            let compressed_len = compressed.len();
            compressed[compressed_len - 1] ^= 0xFF;
            match lz4_flex_frame_decompress(&compressed) {
                Err(lz4_flex::frame::Error::ContentChecksumError) => (),
                r => panic!("{:?}", r),
            }
        }
    }

    #[test]
    fn block_size() {
        let mut last_compressed_len = usize::MAX;
        for block_size in &[
            BlockSize::Max64KB,
            BlockSize::Max256KB,
            BlockSize::Max1MB,
            BlockSize::Max4MB,
        ] {
            let mut frame_info = lz4_flex::frame::FrameInfo::new();
            frame_info.block_size = *block_size;
            let compressed = lz4_flex_frame_compress_with(frame_info, COMPRESSION10MB).unwrap();

            // roundtrip
            let uncompressed = lz4_flex_frame_decompress(&compressed).unwrap();
            assert_eq!(uncompressed, COMPRESSION10MB);

            // For a large enough input (eg. the 10MB input) we should get strictly
            // better compression by increasing the block size.
            assert!(compressed.len() < last_compressed_len);
            last_compressed_len = compressed.len();
        }
    }

    #[test]
    // `Max8MB` is missing on purpose: it's `#[non_exhaustive]`, so it can't be named from outside
    // the crate. That it can't be encoded is asserted by a unit test in `src/frame/header.rs`.
    fn block_size_roundtrip() {
        for &block_size in &[
            BlockSize::Auto,
            BlockSize::Max64KB,
            BlockSize::Max256KB,
            BlockSize::Max1MB,
            BlockSize::Max4MB,
        ] {
            let mut frame_info = lz4_flex::frame::FrameInfo::new();
            frame_info.block_size = block_size;
            let compressed = lz4_flex_frame_compress_with(frame_info, COMPRESSION1K)
                .expect("compression failed");
            let uncompressed = lz4_flex_frame_decompress(&compressed).unwrap();
            assert_eq!(uncompressed, COMPRESSION1K, "{:?}", block_size);
        }
    }

    #[test]
    fn content_size() {
        let mut frame_info = lz4_flex::frame::FrameInfo::new();
        frame_info.content_size = Some(COMPRESSION1K.len() as u64);
        let mut compressed = lz4_flex_frame_compress_with(frame_info, COMPRESSION1K).unwrap();

        // roundtrip
        let uncompressed = lz4_flex_frame_decompress(&compressed).unwrap();
        assert_eq!(uncompressed, COMPRESSION1K);

        // Corrupt content_size to be smaller than the block: fails without over-allocating.
        {
            let mut frame_info = lz4_flex::frame::FrameInfo::new();
            frame_info.content_size = Some(3);
            let dummy_compressed = lz4_flex_frame_compress_with(frame_info, b"123").unwrap();
            compressed[..15].copy_from_slice(&dummy_compressed[..15]);
        }
        assert!(matches!(
            lz4_flex_frame_decompress(&compressed),
            Err(lz4_flex::frame::Error::DecompressionError(
                lz4_flex::block::DecompressError::OutputTooSmall { .. }
            ))
        ));

        // Corrupt content_size to be larger than actual output: fails with ContentLengthError.
        {
            let mut frame_info = lz4_flex::frame::FrameInfo::new();
            frame_info.content_size = Some(1000);
            let dummy_compressed = lz4_flex_frame_compress_with(frame_info, &[0u8; 1000]).unwrap();
            compressed[..15].copy_from_slice(&dummy_compressed[..15]);
        }
        match lz4_flex_frame_decompress(&compressed) {
            Err(lz4_flex::frame::Error::ContentLengthError { expected, actual }) => {
                assert_eq!(expected, 1000);
                assert_eq!(actual, 725);
            }
            r => panic!("{:?}", r),
        }
    }

    #[test]
    fn legacy_frame() {
        const DECOMPRESSION10MB_LEGACY: &[u8] = include_bytes!("../benches/dickens.lz4");
        let uncompressed = lz4_flex_frame_decompress(DECOMPRESSION10MB_LEGACY).unwrap();
        assert_eq!(uncompressed, COMPRESSION10MB);
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn legacy_frame_incompressible_block() {
        // Legacy frames have no uncompressed blocks, so `lz4 -l` writes blocks past 8MB.
        let mut x = 0x9E37_79B9u32;
        let input: Vec<u8> = (0..8 << 20)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        let block = lz4_flex::block::compress(&input);
        assert!(block.len() > input.len());
        let legacy = |len: u32, block: &[u8]| {
            let mut frame = 0x184C2102u32.to_le_bytes().to_vec();
            frame.extend_from_slice(&len.to_le_bytes());
            frame.extend_from_slice(block);
            frame
        };
        let uncompressed = lz4_flex_frame_decompress(&legacy(block.len() as u32, &block)).unwrap();
        assert_eq!(uncompressed, input);

        // A block of LZ4_COMPRESSBOUND(8MB) reaches the block decoder; one byte more does not.
        let bound = (8 << 20) + (8 << 20) / 255 + 16;
        let zeros = vec![0; bound as usize];
        assert!(matches!(
            lz4_flex_frame_decompress(&legacy(bound, &zeros)),
            Err(lz4_flex::frame::Error::DecompressionError(_))
        ));
        assert!(matches!(
            lz4_flex_frame_decompress(&legacy(bound + 1, &[])),
            Err(lz4_flex::frame::Error::BlockTooBig)
        ));
        // With the uncompressed bit set, the limit stays at the 8MB of output space.
        assert!(matches!(
            lz4_flex_frame_decompress(&legacy(bound | 1 << 31, &zeros)),
            Err(lz4_flex::frame::Error::BlockTooBig)
        ));
    }

    #[test]
    fn compressed_block_too_big() {
        let frame_info = lz4_flex::frame::FrameInfo::new()
            .block_size(BlockSize::Max64KB)
            .content_size(Some(COMPRESSION1K.len() as u64));
        let mut compressed = lz4_flex_frame_compress_with(frame_info, COMPRESSION1K).unwrap();
        // The first block header follows the 15-byte frame header.
        compressed[15..19].copy_from_slice(&(64 * 1024 + 1u32).to_le_bytes());
        assert!(matches!(
            lz4_flex_frame_decompress(&compressed),
            Err(lz4_flex::frame::Error::BlockTooBig)
        ));
    }

    #[test]
    fn frame_read_and_read_to_end_paths() {
        // Multi-block payload (> 4 x 64 KiB) mixing compressible and incompressible segments.
        let mut payload = Vec::with_capacity(300_000);
        payload.extend_from_slice(COMPRESSION66JSON);
        payload.extend_from_slice(COMPRESSION66JSON);
        // Incompressible pseudo-random chunk to exercise uncompressed block path too.
        let mut state: u32 = 0x1234_5678;
        for _ in 0..70_000 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            payload.push((state >> 24) as u8);
        }
        payload.extend_from_slice(COMPRESSION66JSON);

        for mode in [BlockMode::Independent, BlockMode::Linked] {
            for checksums in [false, true] {
                let mut info = lz4_flex::frame::FrameInfo::new();
                info.block_mode = mode;
                info.block_checksums = checksums;
                info.content_checksum = checksums;
                if checksums {
                    info.content_size = Some(payload.len() as u64);
                }
                let compressed = lz4_flex_frame_compress_with(info, &payload).unwrap();

                // 1. Multi-block read_exact into a caller buffer.
                let mut out = vec![0xAA; payload.len()];
                let mut dec = lz4_flex::frame::FrameDecoder::new(&*compressed);
                dec.read_exact(&mut out).unwrap();
                assert_eq!(out, payload);

                // 2. read_to_end appending to a non-empty Vec preserves prefix.
                let prefix = b"existing-prefix-bytes";
                let mut appended = prefix.to_vec();
                let mut dec = lz4_flex::frame::FrameDecoder::new(&*compressed);
                let n = dec.read_to_end(&mut appended).unwrap();
                assert_eq!(n, payload.len());
                assert_eq!(&appended[..prefix.len()], prefix);
                assert_eq!(&appended[prefix.len()..], &payload[..]);

                // 3. Partial small read followed by read_to_end (mid-stream linked fallback).
                let mut dec = lz4_flex::frame::FrameDecoder::new(&*compressed);
                let mut head = [0u8; 100];
                dec.read_exact(&mut head).unwrap();
                let mut rest = Vec::new();
                dec.read_to_end(&mut rest).unwrap();
                assert_eq!(&head[..], &payload[..100]);
                assert_eq!(&rest[..], &payload[100..]);

                // 4. Corrupt block truncates buf cleanly on error (no zero-padding left behind).
                let mut corrupt = compressed.clone();
                let mid = corrupt.len() / 2;
                corrupt[mid] ^= 0xFF;
                let mut out_err = prefix.to_vec();
                let mut dec = lz4_flex::frame::FrameDecoder::new(&*corrupt);
                let err = dec.read_to_end(&mut out_err);
                if err.is_err() {
                    // Any bytes already decoded before the failing block are valid; no trailing
                    // 64 KiB scratch region remains.
                    assert!(out_err.len() <= prefix.len() + payload.len());
                }
            }
        }
    }

    #[test]
    fn single_block_auto_content_size() {
        // Single-block frame automatically sets content_size (FLG bit 3 = 0x08).
        let compressed =
            lz4_flex_frame_compress_with(lz4_flex::frame::FrameInfo::new(), COMPRESSION66JSON)
                .unwrap();
        assert_ne!(compressed[4] & 0x08, 0);
        let decoded_flex = lz4_flex_frame_decompress(&compressed).unwrap();
        assert_eq!(decoded_flex, COMPRESSION66JSON);
        let mut decoded_c90 = Vec::new();
        lzzzz::lz4f::decompress_to_vec(&compressed, &mut decoded_c90).unwrap();
        assert_eq!(decoded_c90, COMPRESSION66JSON);

        // Explicit flush before finish leaves content_size unset.
        let mut enc = lz4_flex::frame::FrameEncoder::new(Vec::new());
        enc.write_all(COMPRESSION1K).unwrap();
        enc.flush().unwrap();
        enc.write_all(COMPRESSION1K).unwrap();
        let flushed = enc.finish().unwrap();
        assert_eq!(flushed[4] & 0x08, 0);
        let mut expected = Vec::new();
        expected.extend_from_slice(COMPRESSION1K);
        expected.extend_from_slice(COMPRESSION1K);
        assert_eq!(lz4_flex_frame_decompress(&flushed).unwrap(), expected);

        // Concatenated single-block and multi-block frames in both block modes.
        for mode in [BlockMode::Independent, BlockMode::Linked] {
            let mut info = lz4_flex::frame::FrameInfo::new();
            info.block_mode = mode;
            info.block_size = BlockSize::Max64KB;
            let mut enc = lz4_flex::frame::FrameEncoder::with_frame_info(info, Vec::new());
            enc.write_all(COMPRESSION1K).unwrap();
            enc.try_finish().unwrap();
            enc.write_all(COMPRESSION66JSON).unwrap(); // > 64 KiB -> multi-block
            enc.try_finish().unwrap();
            enc.write_all(COMPRESSION34K).unwrap(); // single-block again
            let stream = enc.finish().unwrap();

            let mut dec = lz4_flex::frame::FrameDecoder::new(&*stream);
            let mut out = Vec::new();
            dec.read_to_end(&mut out).unwrap();
            assert_eq!(out, COMPRESSION1K);
            out.clear();
            dec.read_to_end(&mut out).unwrap();
            assert_eq!(out, COMPRESSION66JSON);
            out.clear();
            dec.read_to_end(&mut out).unwrap();
            assert_eq!(out, COMPRESSION34K);
        }
    }

    #[test]
    fn frame_encoder_direct_and_mixed_writes() {
        // Direct write(&[]) on a fresh encoder (BlockSize::Auto) must return Ok(0), not panic.
        let mut empty_enc = lz4_flex::frame::FrameEncoder::new(Vec::new());
        assert_eq!(empty_enc.write(&[]).unwrap(), 0);
        assert_eq!(
            lz4_flex_frame_decompress(&empty_enc.finish().unwrap()).unwrap(),
            b""
        );

        let mut payload = Vec::with_capacity(260_000);
        payload.extend_from_slice(COMPRESSION66JSON);
        payload.extend_from_slice(COMPRESSION66JSON);
        let mut state: u32 = 0xCAFE_BABE;
        for _ in 0..70_000 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            payload.push((state >> 24) as u8);
        }
        payload.extend_from_slice(COMPRESSION66JSON);

        let verify = |compressed: &[u8], expected: &[u8]| {
            assert_eq!(lz4_flex_frame_decompress(compressed).unwrap(), expected);
            let mut decoded_c90 = Vec::new();
            lzzzz::lz4f::decompress_to_vec(compressed, &mut decoded_c90).unwrap();
            assert_eq!(decoded_c90, expected);
        };

        for mode in [BlockMode::Independent, BlockMode::Linked] {
            let mut info = lz4_flex::frame::FrameInfo::new();
            info.block_mode = mode;
            info.block_size = BlockSize::Max64KB;
            info.block_checksums = true;
            info.content_checksum = true;

            // Exact multiples and short tails (< LZ4_MIN_LENGTH and == LZ4_MIN_LENGTH).
            for len in [65_536, 131_072, 196_613, 196_621, payload.len()] {
                let slice = &payload[..len];
                let compressed = lz4_flex_frame_compress_with(info.clone(), slice).unwrap();
                verify(&compressed, slice);
            }

            // Direct write -> flush -> small write -> large write (exercises prefix + ext_dict wrap).
            let mut enc = lz4_flex::frame::FrameEncoder::with_frame_info(info.clone(), Vec::new());
            enc.write_all(&payload[..140_000]).unwrap();
            enc.flush().unwrap();
            enc.write_all(&payload[140_000..150_000]).unwrap();
            enc.write_all(&payload[150_000..]).unwrap();
            let compressed = enc.finish().unwrap();
            verify(&compressed, &payload);

            // Repeated small and mixed-size flushes (below and above the Independent clear threshold).
            let mut enc = lz4_flex::frame::FrameEncoder::with_frame_info(info.clone(), Vec::new());
            let mut offset = 0;
            for chunk_len in [5, 128, 256, 512, 1024, 4096, 8192, 128, 256, 4095, 4096, 64] {
                enc.write_all(&payload[offset..offset + chunk_len]).unwrap();
                enc.flush().unwrap();
                offset += chunk_len;
            }
            let compressed = enc.finish().unwrap();
            verify(&compressed, &payload[..offset]);

            // Concatenated multi-block frames on one encoder.
            let mut enc = lz4_flex::frame::FrameEncoder::with_frame_info(info.clone(), Vec::new());
            enc.write_all(&payload[..150_000]).unwrap();
            enc.try_finish().unwrap();
            enc.write_all(&payload[100_000..]).unwrap();
            let stream = enc.finish().unwrap();
            let mut dec = lz4_flex::frame::FrameDecoder::new(&*stream);
            let mut out = Vec::new();
            dec.read_to_end(&mut out).unwrap();
            assert_eq!(out, &payload[..150_000]);
            out.clear();
            dec.read_to_end(&mut out).unwrap();
            assert_eq!(out, &payload[100_000..]);
        }
    }

    /// Accept short writes up to an absolute byte offset, then block until the limit is raised.
    struct LimitedWriter {
        out: Vec<u8>,
        limit: usize,
    }

    impl Write for LimitedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let n = buf.len().min(self.limit - self.out.len());
            if n == 0 {
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            self.out.extend_from_slice(&buf[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn retry_after_writer_error() {
        let info = FrameInfo::new()
            .block_checksums(true)
            .content_checksum(true);
        for data in [b"".as_slice(), b"hello", &[42; 1024]] {
            let expected = lz4_flex_frame_compress_with(info.clone(), data).unwrap();
            // Stop at every byte of the header, raw/compressed block, checksums and end mark.
            for limit in 0..expected.len() {
                let writer = LimitedWriter {
                    out: Vec::new(),
                    limit,
                };
                let mut enc = FrameEncoder::with_frame_info(info.clone(), writer);
                enc.write_all(data).unwrap();
                for stop in [limit, (limit + 1).min(expected.len() - 1)] {
                    enc.get_mut().limit = stop;
                    assert!(matches!(
                        enc.try_finish(),
                        Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::WouldBlock
                    ));
                    assert_eq!(enc.get_ref().out, expected[..stop]);
                }
                enc.get_mut().limit = usize::MAX;
                enc.try_finish().unwrap();
                assert_eq!(enc.finish().unwrap().out, expected);
            }
        }
    }

    #[test]
    fn write_after_failed_finish_starts_a_new_frame() {
        let first = lz4_flex_frame_compress_with(FrameInfo::new(), b"first").unwrap();
        let second = lz4_flex_frame_compress_with(FrameInfo::new(), b"second").unwrap();
        for limit in 0..first.len() {
            let writer = LimitedWriter {
                out: Vec::new(),
                limit,
            };
            let mut enc = FrameEncoder::new(writer);
            enc.write_all(b"first").unwrap();
            assert!(enc.try_finish().is_err());
            enc.get_mut().limit = usize::MAX;
            if limit % 2 == 0 {
                enc.flush().unwrap();
            }
            enc.write_all(b"second").unwrap();
            assert_eq!(
                enc.finish().unwrap().out,
                [first.as_slice(), &second].concat()
            );
        }
    }

    #[test]
    fn retry_direct_and_buffered_blocks() {
        const BLOCK: usize = 64 * 1024;
        let mut state = 1u32;
        let mut data = Vec::new();
        for _ in 0..BLOCK {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            data.push((state >> 24) as u8);
        }
        data.extend_from_slice(&[42; BLOCK]);
        data.extend_from_slice(&[42; 5000]);
        for mode in [BlockMode::Independent, BlockMode::Linked] {
            let info = FrameInfo::new()
                .block_mode(mode)
                .block_size(BlockSize::Max64KB)
                .block_checksums(true)
                .content_checksum(true);
            // Stop inside the frame header, first raw block, its checksum, or second block.
            let first_end = 7 + 4 + BLOCK;
            for limit in [3, 9, 100, first_end + 2, first_end + 4 + 8] {
                for buffered in [0, 123] {
                    let writer = LimitedWriter {
                        out: Vec::new(),
                        limit,
                    };
                    let mut enc = FrameEncoder::with_frame_info(info.clone(), writer);
                    enc.write_all(&data[..buffered]).unwrap();
                    let n = match enc.write(&data[buffered..]) {
                        Ok(n) => n,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => 0,
                        Err(e) => panic!("{e}"),
                    };
                    let consumed = buffered + n;
                    assert!(consumed < data.len());
                    assert_eq!(consumed % BLOCK, 0);
                    assert_eq!(enc.get_ref().out.len(), limit);
                    assert_eq!(
                        enc.write(&data[consumed..]).unwrap_err().kind(),
                        std::io::ErrorKind::WouldBlock
                    );
                    enc.get_mut().limit = usize::MAX;
                    enc.write_all(&data[consumed..]).unwrap();
                    let out = enc.finish().unwrap().out;
                    assert_eq!(lz4_flex_frame_decompress(&out).unwrap(), data);
                    assert_eq!(lz4_cpp_frame_decompress(&out).unwrap(), data);
                }
            }
        }
    }

    #[test]
    fn content_length_error_is_repeatable() {
        let info = FrameInfo::new().content_size(Some(10));
        let mut enc = FrameEncoder::with_frame_info(info, Vec::new());
        enc.write_all(b"hello").unwrap();
        for _ in 0..3 {
            assert!(matches!(
                enc.try_finish(),
                Err(Error::ContentLengthError {
                    expected: 10,
                    actual: 5
                })
            ));
            assert_eq!(enc.get_ref().len(), 15 + 4 + 5);
        }
        enc.write_all(b"world").unwrap();
        assert_eq!(
            lz4_flex_frame_decompress(&enc.finish().unwrap()).unwrap(),
            b"helloworld"
        );
    }
}

#[cfg(test)]
mod test_compression {
    use super::*;

    fn print_ratio(text: &str, val1: usize, val2: usize) {
        println!(
            "{:?} {:.3} {} -> {}",
            text,
            val1 as f32 / val2 as f32,
            val1,
            val2
        );
    }

    #[test]
    fn test_comp_flex() {
        print_ratio(
            "Ratio 1k flex",
            COMPRESSION1K.len(),
            compress_block(COMPRESSION1K).len(),
        );
        print_ratio(
            "Ratio 34k flex",
            COMPRESSION34K.len(),
            compress_block(COMPRESSION34K).len(),
        );
    }

    mod lz4_linked {
        use super::*;
        fn get_compressed_size(input: &[u8]) -> usize {
            let output = lz4_cpp_block_compress(input).unwrap();
            output.len()
        }

        #[test]
        fn test_comp_lz4_linked() {
            print_ratio(
                "Ratio 1k C",
                COMPRESSION1K.len(),
                get_compressed_size(COMPRESSION1K),
            );
            print_ratio(
                "Ratio 34k C",
                COMPRESSION34K.len(),
                get_compressed_size(COMPRESSION34K),
            );
        }
    }
}
