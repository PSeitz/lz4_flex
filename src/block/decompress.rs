//! The block decompression algorithm.

use crate::block::DecompressError;
use crate::block::MINMATCH;

#[cfg(feature = "alloc")]
#[allow(unused_imports)]
use alloc::vec;
#[cfg(feature = "alloc")]
#[allow(unused_imports)]
use alloc::vec::Vec;

/// Read an integer.
///
/// In LZ4, we encode small integers in a way that we can have an arbitrary number of bytes. In
/// particular, we add the bytes repeatedly until we hit a non-0xFF byte. When we do, we add
/// this byte to our sum and terminate the loop.
///
/// # Example
///
/// ```notest
///     255, 255, 255, 4, 2, 3, 4, 6, 7
/// ```
///
/// is encoded to _255 + 255 + 255 + 4 = 769_. The bytes after the first 4 is ignored, because
/// 4 is the first non-0xFF byte.
#[inline]
pub(super) fn read_integer(input: &mut &[u8]) -> Result<usize, DecompressError> {
    // We start at zero and count upwards.
    let mut n: usize = 0;
    // If this byte takes value 255 (the maximum value it can take), another byte is read
    // and added to the sum. This repeats until a byte lower than 255 is read.
    loop {
        // We add the next byte until we get a byte which we add to the counting variable.
        let extra = *input.first().ok_or(DecompressError::ExpectedAnotherByte)?;
        *input = &input[1..];
        n += extra as usize;

        // We continue if we got 255, break otherwise.
        if extra != 0xFF {
            break;
        }
    }

    // 255, 255, 255, 8
    // 111, 111, 111, 101

    Ok(n)
}

/// Read the match offset as a little-endian 16-bit integer from the input stream.
#[inline]
fn read_match_offset(input: &mut &[u8]) -> Result<usize, DecompressError> {
    // Splitting a 2-byte chunk emits one bounds check and a single 16-bit load.
    let (&offset_bytes, rest) = input
        .split_first_chunk::<2>()
        .ok_or(DecompressError::ExpectedAnotherByte)?;
    *input = rest;
    let offset = u16::from_le_bytes(offset_bytes) as usize;
    if offset == 0 {
        Err(DecompressError::OffsetZero)
    } else {
        Ok(offset)
    }
}

#[cold]
#[inline(never)]
fn cold_err(err: DecompressError) -> DecompressError {
    err
}

#[cold]
#[inline(never)]
fn copy_match_tail_2(output: &mut [u8], output_pos: usize, start: usize) {
    output.copy_within(start + 16..start + 18, output_pos + 16);
}

#[cold]
#[inline(never)]
#[cfg_attr(feature = "nightly", optimize(size))] // to avoid loop unrolling
fn copy_overlapping(output: &mut [u8], pos: usize, start: usize, match_length: usize) {
    let dst = &mut output[start..pos + match_length];
    let offset = pos - start;
    for i in 0..match_length {
        dst[offset + i] = dst[i];
    }
}

/// Decompress all bytes of `input` into `output`, starting at `initial_output_pos`.
///
/// Returns the number of bytes written (decompressed) into `output`.
#[inline]
pub(crate) fn decompress_internal<const USE_DICT: bool>(
    input: &[u8],
    output: &mut [u8],
    initial_output_pos: usize,
    ext_dict: &[u8],
) -> Result<usize, DecompressError> {
    assert!(initial_output_pos <= output.len());
    if USE_DICT && (ext_dict.is_empty() || initial_output_pos >= super::WINDOW_SIZE) {
        return decompress_internal::<false>(input, output, initial_output_pos, b"");
    }

    // Exhaust the decoder by reading and decompressing all blocks until the remaining buffer is
    // empty. A valid LZ4 block always ends after a literal sequence (checked below), so reaching
    // the top of the loop with an empty input is a truncated block error.
    let Some((&first_token, rest)) = input.split_first() else {
        return Err(DecompressError::ExpectedAnotherByte);
    };
    let end_pos = if USE_DICT {
        decompress_loop_dict(rest, output, initial_output_pos, first_token, ext_dict)?
    } else {
        decompress_loop_no_dict(rest, output, initial_output_pos, first_token)?
    };
    Ok(end_pos - initial_output_pos)
}

#[inline(never)]
fn decompress_loop_no_dict(
    input: &[u8],
    output: &mut [u8],
    output_pos: usize,
    token: u8,
) -> Result<usize, DecompressError> {
    decompress_loop::<false>(input, output, output_pos, token, b"")
}

#[inline(never)]
fn decompress_loop_dict(
    input: &[u8],
    output: &mut [u8],
    output_pos: usize,
    token: u8,
    ext_dict: &[u8],
) -> Result<usize, DecompressError> {
    decompress_loop::<true>(input, output, output_pos, token, ext_dict)
}

#[inline(always)]
fn decompress_loop<const USE_DICT: bool>(
    mut input: &[u8],
    output: &mut [u8],
    mut output_pos: usize,
    mut token: u8,
    ext_dict: &[u8],
) -> Result<usize, DecompressError> {
    const SAFE_INPUT_MARGIN: usize = 16 /* literal copy */ + 2 /* u16 match offset */;
    let mut safe_output_margin = 16 /* literal copy */ + 18 /* match copy */;
    if USE_DICT {
        // In the dictionary case the output position is moved by the match length in the dictionary.
        // This may be up to 17 bytes without exiting the loop. So we need to ensure that we have
        // at least additional 17 bytes of space left in the output buffer in the fast loop.
        safe_output_margin += 17;
    }

    loop {
        // The token is divided into two 4-bit fields: the higher nibble is the literal length
        // and the lower nibble is the match length.
        let literal_token = (token >> 4) as usize;
        let match_token = (token & 0xF) as usize;

        // Checking for hot-loop.
        // In most cases the metadata does fit in a single 1byte token (statistically) and we are in
        // a safe-distance to the end. This enables some optimized handling.
        if match_token < 15
            && literal_token < 15
            && input.len() >= SAFE_INPUT_MARGIN
            && output
                .len()
                .checked_sub(output_pos)
                .is_some_and(|rem| rem >= safe_output_margin)
        {
            let literal_length = literal_token;
            let mut match_length = MINMATCH + match_token;

            // Copy the literal (at most 14 bytes). The margin check above ensures we are far
            // enough from the end of input and output to safely copy 16 bytes with no bounds check.
            let in_chunk: &[u8; 16] = input[..16].try_into().unwrap();
            output[output_pos..][..16].copy_from_slice(in_chunk);
            output_pos += literal_length;

            // literal_length <= 14 proves both indices are within the 16-byte chunk.
            let offset =
                u16::from_le_bytes([in_chunk[literal_length], in_chunk[literal_length + 1]])
                    as usize;

            // Load the next token early and advance past it in one step.
            // input.len() >= 18 and literal_length <= 14 guarantee literal_length + 2 <= 16 < 18,
            // so both accesses omit bounds checks and overlap the load with the match copy.
            token = input[literal_length + 2];
            input = &input[literal_length + 3..];

            if USE_DICT && offset > output_pos {
                let copied =
                    copy_from_dict_fast(output, &mut output_pos, ext_dict, offset, match_length)?;
                if copied == match_length {
                    continue;
                }
                // match crosses ext_dict and output, offset is still correct as output pos
                // increased
                match_length -= copied;
            }

            // In this branch match_length is at most 18 (14 + MINMATCH).
            // When offset >= match_length (>= 4), offset is guaranteed non-zero, so the zero
            // check is deferred to the rare overlapping branch below.
            let start = output_pos
                .checked_sub(offset)
                .ok_or_else(|| cold_err(DecompressError::OffsetOutOfBounds))?;
            if offset >= match_length {
                // Re-slicing to output_pos + 16 eliminates both panic bounds checks that
                // copy_within otherwise emits on start + 16 and output_pos. Copying 16 bytes
                // inline and moving the rare 17-18 byte tail to a cold helper emits a single
                // 16-byte SIMD load/store on the common path.
                let copy_end = output_pos + 16;
                debug_assert!(copy_end <= output.len());
                // Always true (safe_output_margin leaves >= 20 bytes), kept to avoid a panic path
                // because LLVM still emits this bounds check.
                if copy_end <= output.len() {
                    output[..copy_end].copy_within(start..start + 16, output_pos);
                }
                if match_length > 16 {
                    copy_match_tail_2(output, output_pos, start);
                }
            } else {
                if offset == 0 {
                    return Err(cold_err(DecompressError::OffsetZero));
                }
                copy_overlapping(output, output_pos, start, match_length);
            }
            output_pos += match_length;

            continue;
        }

        // Once 64 KB of output has been written, no 16-bit offset can reach ext_dict anymore.
        // Hand off the rest of the block to the non-dictionary loop.
        if USE_DICT && output_pos >= super::WINDOW_SIZE {
            return decompress_loop_no_dict(input, output, output_pos, token);
        }

        // Now, we read the literals section.
        // Literal Section
        // If the initial value is 15, it is indicated that another byte will be read and added to
        // it
        let mut literal_length = literal_token;
        if literal_length != 0 {
            if literal_length == 15 {
                // The literal_length length took the maximal value, indicating that there is more
                // than 15 literal_length bytes. We read the extra integer.
                literal_length += read_integer(&mut input)?;
            }

            if literal_length > input.len() {
                return Err(DecompressError::LiteralOutOfBounds);
            }
            let Some(remaining) = output
                .len()
                .checked_sub(output_pos)
                .filter(|&rem| literal_length <= rem)
            else {
                return Err(DecompressError::OutputTooSmall {
                    expected: output_pos + literal_length,
                    actual: output.len(),
                });
            };
            if literal_length <= 16 && input.len() >= 16 && remaining >= 16 {
                let in_chunk: &[u8; 16] = input[..16].try_into().unwrap();
                output[output_pos..][..16].copy_from_slice(in_chunk);
                input = &input[literal_length..];
            } else {
                // literal_length <= input.len() was checked above, so LLVM removes the bounds check.
                let (literals, rest) = input.split_at(literal_length);
                input = rest;
                crate::fastcpy::slice_copy(literals, &mut output[output_pos..][..literal_length]);
            }
            output_pos += literal_length;
        }

        // If the input stream is emptied, we break out of the loop. This is only the case
        // in the end of the stream, since the block is intact otherwise.
        if input.is_empty() {
            break;
        }

        let offset = read_match_offset(&mut input)?;
        // Obtain the initial match length. The match length is the length of the duplicate segment
        // which will later be copied from data previously decompressed into the output buffer. The
        // initial length is derived from the second part of the token (the lower nibble), we read
        // earlier. Since having a match length of less than 4 would mean negative compression
        // ratio, we start at 4 (MINMATCH).

        // The initial match length can maximally be 19. As with the literal length, this indicates
        // that there are more bytes to read.
        let mut match_length = MINMATCH + match_token;
        if match_length == MINMATCH + 15 {
            // The match length took the maximal value, indicating that there is more bytes. We
            // read the extra integer.
            match_length += read_integer(&mut input)?;
        }

        if !output
            .len()
            .checked_sub(output_pos)
            .is_some_and(|rem| match_length <= rem)
        {
            return Err(DecompressError::OutputTooSmall {
                expected: output_pos.saturating_add(match_length),
                actual: output.len(),
            });
        }
        let (&next_token, rest) = input
            .split_first()
            .ok_or_else(|| cold_err(DecompressError::ExpectedAnotherByte))?;
        token = next_token;
        input = rest;

        if USE_DICT && offset > output_pos {
            let copied = copy_from_dict(output, &mut output_pos, ext_dict, offset, match_length)?;
            match_length -= copied;
        }
        if !USE_DICT || match_length != 0 {
            // We now copy from the already decompressed buffer. This allows us for storing
            // duplicates by simply referencing the other location.
            duplicate_slice(output, output_pos, offset, match_length)?;
            output_pos += match_length;
        }
    }
    Ok(output_pos)
}

#[inline(always)]
fn copy_from_dict_fast(
    output: &mut [u8],
    output_pos: &mut usize,
    ext_dict: &[u8],
    offset: usize,
    match_length: usize,
) -> Result<usize, DecompressError> {
    debug_assert!(offset > *output_pos);
    debug_assert!(match_length <= 18);
    let dict_offset = ext_dict
        .len()
        .checked_sub(offset - *output_pos)
        .ok_or_else(|| cold_err(DecompressError::OffsetOutOfBounds))?;
    let dict_rem = ext_dict.len() - dict_offset;
    let pos = *output_pos;
    if dict_rem >= 18 {
        if let Some(dst) = output.get_mut(pos..pos + 18) {
            let src: &[u8; 18] = ext_dict[dict_offset..][..18].try_into().unwrap();
            dst.copy_from_slice(src);
            *output_pos = pos + match_length;
            return Ok(match_length);
        }
    }
    copy_from_dict_slow(output, output_pos, ext_dict, dict_offset, match_length)
}

#[inline]
fn copy_from_dict_slow(
    output: &mut [u8],
    output_pos: &mut usize,
    ext_dict: &[u8],
    dict_offset: usize,
    match_length: usize,
) -> Result<usize, DecompressError> {
    let dict_match_length = match_length.min(ext_dict.len() - dict_offset);
    let ext_match = &ext_dict[dict_offset..dict_offset + dict_match_length];
    crate::fastcpy::slice_copy(
        ext_match,
        &mut output[*output_pos..*output_pos + dict_match_length],
    );
    *output_pos += dict_match_length;
    Ok(dict_match_length)
}

#[inline]
fn copy_from_dict(
    output: &mut [u8],
    output_pos: &mut usize,
    ext_dict: &[u8],
    offset: usize,
    match_length: usize,
) -> Result<usize, DecompressError> {
    // If we're here we know offset > output_pos
    debug_assert!(offset > *output_pos);
    let dict_offset = ext_dict
        .len()
        .checked_sub(offset - *output_pos)
        .ok_or_else(|| cold_err(DecompressError::OffsetOutOfBounds))?;
    copy_from_dict_slow(output, output_pos, ext_dict, dict_offset, match_length)
}

#[cold]
#[inline(never)]
fn duplicate_overlapping(
    output: &mut [u8],
    output_pos: usize,
    start: usize,
    offset: usize,
    match_length: usize,
) {
    if offset == 1 {
        let val = output[start];
        output[output_pos..output_pos + match_length].fill(val);
    } else if offset >= 16 {
        // Copy the already-written match bytes and double the copy size each iteration
        // (offset, 2 * offset, 4 * offset, ...) until match_length bytes are written.
        let mut dest = output_pos;
        let end = output_pos + match_length;
        let mut copy_size = offset;
        while dest < end {
            let step = copy_size.min(end - dest);
            let (source_part, dest_part) = output.split_at_mut(dest);
            dest_part[..step].copy_from_slice(&source_part[start..][..step]);
            dest += step;
            copy_size += step;
        }
    } else {
        copy_overlapping(output, output_pos, start, match_length);
    }
}

/// Extends output by self-referential copies.
///
/// Assumes output_pos + match_length <= output.len() (checked by the caller).
#[inline(always)] // (always) necessary otherwise compiler fails to inline it
fn duplicate_slice(
    output: &mut [u8],
    output_pos: usize,
    offset: usize,
    match_length: usize,
) -> Result<(), DecompressError> {
    // Use checked_sub so LLVM proves start <= output_pos <= output.len().
    let start = output_pos
        .checked_sub(offset)
        .ok_or_else(|| cold_err(DecompressError::OffsetOutOfBounds))?;
    if match_length > offset {
        duplicate_overlapping(output, output_pos, start, offset, match_length);
        return Ok(());
    }
    if let Some(remaining) = output.len().checked_sub(output_pos) {
        // Slicing output[start..] avoids start + 32 / start + 64 overflow and bounds checks.
        if match_length <= 32 && remaining >= 32 {
            output[start..].copy_within(..32, offset);
            return Ok(());
        }
        if match_length <= 64 && remaining >= 64 {
            output[start..].copy_within(..64, offset);
            return Ok(());
        }
        // Non-overlapping match > 64 bytes: split_at_mut lets copy_from_slice call memcpy.
        let (source_part, dest_part) = output.split_at_mut(output_pos);
        dest_part[..match_length].copy_from_slice(&source_part[start..][..match_length]);
    }
    Ok(())
}

/// Decompress all bytes of `input` into `output`.
/// `output` should be preallocated with a size of of the uncompressed data.
#[inline]
pub fn decompress_into(input: &[u8], output: &mut [u8]) -> Result<usize, DecompressError> {
    decompress_internal::<false>(input, output, 0, b"")
}

/// Decompress all bytes of `input` into `output`.
///
/// Returns the number of bytes written (decompressed) into `output`.
#[inline]
pub fn decompress_into_with_dict(
    input: &[u8],
    output: &mut [u8],
    ext_dict: &[u8],
) -> Result<usize, DecompressError> {
    decompress_internal::<true>(input, output, 0, ext_dict)
}

/// Decompress all bytes of `input` into a new vec. The first 4 bytes are the uncompressed size in
/// little endian. Can be used in conjunction with `compress_prepend_size`
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn decompress_size_prepended(input: &[u8]) -> Result<Vec<u8>, DecompressError> {
    let (uncompressed_size, input) = super::uncompressed_size(input)?;
    decompress(input, uncompressed_size)
}

/// Decompress all bytes of `input` into a new vec.
/// The passed parameter `min_uncompressed_size` needs to be equal or larger than the uncompressed size.
///
/// # Panics
/// May panic if the parameter `min_uncompressed_size` is smaller than the
/// uncompressed data.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn decompress(input: &[u8], min_uncompressed_size: usize) -> Result<Vec<u8>, DecompressError> {
    let mut decompressed: Vec<u8> = vec![0; min_uncompressed_size];
    let decomp_len = decompress_internal::<false>(input, &mut decompressed, 0, b"")?;
    decompressed.truncate(decomp_len);
    Ok(decompressed)
}

/// Decompress all bytes of `input` into a new vec. The first 4 bytes are the uncompressed size in
/// little endian. Can be used in conjunction with `compress_prepend_size_with_dict`
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn decompress_size_prepended_with_dict(
    input: &[u8],
    ext_dict: &[u8],
) -> Result<Vec<u8>, DecompressError> {
    let (uncompressed_size, input) = super::uncompressed_size(input)?;
    decompress_with_dict(input, uncompressed_size, ext_dict)
}

/// Decompress all bytes of `input` into a new vec.
/// The passed parameter `min_uncompressed_size` needs to be equal or larger than the uncompressed size.
///
/// # Panics
/// May panic if the parameter `min_uncompressed_size` is smaller than the
/// uncompressed data.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn decompress_with_dict(
    input: &[u8],
    min_uncompressed_size: usize,
    ext_dict: &[u8],
) -> Result<Vec<u8>, DecompressError> {
    let mut decompressed: Vec<u8> = vec![0; min_uncompressed_size];
    let decomp_len = decompress_internal::<true>(input, &mut decompressed, 0, ext_dict)?;
    decompressed.truncate(decomp_len);
    Ok(decompressed)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn all_literal() {
        assert_eq!(decompress(&[0x30, b'a', b'4', b'9'], 3).unwrap(), b"a49");
    }

    #[test]
    fn incomplete_input() {
        assert!(matches!(
            decompress(&[], 255),
            Err(DecompressError::ExpectedAnotherByte)
        ));
        assert!(matches!(
            // incomplete literal len
            decompress(&[0xF0], 255),
            Err(DecompressError::ExpectedAnotherByte)
        ));
        assert!(matches!(
            // incomplete match offset
            decompress(&[0x0F, 0], 255),
            Err(DecompressError::ExpectedAnotherByte)
        ));
        assert!(matches!(
            // incomplete match len
            decompress(&[0x0F, 1, 0], 255),
            Err(DecompressError::ExpectedAnotherByte)
        ));
    }

    #[test]
    fn offset_oob() {
        // incomplete literal
        assert!(matches!(
            decompress(&[0x40, b'a', 1, 0], 4),
            Err(DecompressError::LiteralOutOfBounds)
        ));
        // literal too large for output
        assert!(matches!(
            decompress(&[0x20, b'a', b'a', 1, 0], 1),
            Err(DecompressError::OutputTooSmall {
                expected: 2,
                actual: 1
            })
        ));
        // match too large for output
        assert!(matches!(
            decompress(&[0x10, b'a', 1, 0], 4),
            Err(DecompressError::OutputTooSmall {
                expected: 5,
                actual: 4
            })
        ));

        // out-of-bounds hot-loop
        assert!(matches!(
            decompress(
                &[0x0E, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                256
            ),
            Err(DecompressError::OffsetOutOfBounds)
        ));
        // out-of-bounds for dict
        assert!(matches!(
            decompress_with_dict(
                &[0x0E, 255, 0, 0x70, 0, 0, 0, 0, 0, 0, 0],
                256,
                &[0_u8; 250]
            ),
            Err(DecompressError::OffsetOutOfBounds)
        ));
        // out-of-bounds non-hot-loop overlapping
        assert!(matches!(
            decompress(&[0x0F, 1, 0, 1, 0x70, 0, 0, 0, 0, 0, 0, 0], 256),
            Err(DecompressError::OffsetOutOfBounds)
        ));
        // out-of-bounds non-hot-loop non-overlapping
        assert!(matches!(
            decompress(&[0x40, 0, 0, 0, 0, 255, 0, 0x70, 0, 0, 0, 0, 0, 0, 0], 256),
            Err(DecompressError::OffsetOutOfBounds)
        ));
    }

    #[test]
    fn hot_loop_short_and_boundary_offsets() {
        // Ensure all three hot-loop match paths are exercised with >= 16 remaining input bytes:
        // offset = 6 (< match_length = 8, overlapping), offset = 10 (>= match_length = 6, < 18),
        // and offset = 18 (wild18 boundary).
        let mut input = vec![0x64]; // 6 literals, match_len = 8
        input.extend_from_slice(b"abcdef");
        input.extend_from_slice(&6u16.to_le_bytes());
        input.push(0x02); // 0 literals, match_len = 6
        input.extend_from_slice(&10u16.to_le_bytes());
        input.push(0x43); // 4 literals, match_len = 7
        input.extend_from_slice(b"WXYZ");
        input.extend_from_slice(&18u16.to_le_bytes());
        // Pad with >= 16 trailing literal bytes so all 3 tokens take the hot loop.
        input.push(0xF0);
        input.push(5); // 20 trailing literals
        input.extend_from_slice(b"01234567890123456789");

        let mut expected = Vec::new();
        expected.extend_from_slice(b"abcdef"); // len 6
        for _ in 0..8 {
            let b = expected[expected.len() - 6];
            expected.push(b);
        }
        for _ in 0..6 {
            let b = expected[expected.len() - 10];
            expected.push(b);
        }
        expected.extend_from_slice(b"WXYZ");
        for _ in 0..7 {
            let b = expected[expected.len() - 18];
            expected.push(b);
        }
        expected.extend_from_slice(b"01234567890123456789");

        assert_eq!(decompress(&input, expected.len()).unwrap(), expected);
    }

    #[test]
    fn overlapping_match_offset_16() {
        // 16 literals, then match of length 48 at offset 16 (overlapping periodic copy),
        // followed by 16 trailing literals to exercise the offset >= 16 path in duplicate_overlapping.
        let mut input = vec![0xFF, 1]; // 16 literals, match_len >= 19
        input.extend_from_slice(b"0123456789abcdef");
        input.extend_from_slice(&16u16.to_le_bytes());
        input.push(48 - 19); // match_len = 48
        input.push(0xF0);
        input.push(1); // 16 trailing literals
        input.extend_from_slice(b"ABCDEFGHIJKLMNOP");

        let mut expected = Vec::new();
        for _ in 0..4 {
            expected.extend_from_slice(b"0123456789abcdef");
        }
        expected.extend_from_slice(b"ABCDEFGHIJKLMNOP");

        assert_eq!(decompress(&input, expected.len()).unwrap(), expected);
    }

    #[test]
    fn truncated_after_match() {
        // Valid LZ4 blocks must end after a literal sequence, never right after a match.
        assert!(matches!(
            decompress(&[0x10, b'a', 1, 0], 16),
            Err(DecompressError::ExpectedAnotherByte)
        ));
    }

    #[test]
    fn offset_0() {
        assert!(matches!(
            decompress(&[0x0E, 0, 0, 0x70, 0, 0, 0, 0, 0, 0, 0], 256),
            Err(DecompressError::OffsetZero)
        ));
    }

    #[test]
    fn dict_handoff_with_nonzero_initial_output_pos() {
        let dict: Vec<u8> = (0..64u8).collect();

        // Case 1: initial_output_pos just below WINDOW_SIZE, crosses WINDOW_SIZE,
        // hits the slow-path handoff, and continues decoding in decompress_loop_no_dict.
        let initial_pos = super::super::WINDOW_SIZE - 32;
        let mut input = Vec::new();
        // Seq 1 (fast path): 4 literals + 18-byte match reaching 20 bytes into ext_dict.
        input.push((4 << 4) | (18 - 4));
        input.extend_from_slice(b"ABCD");
        let offset_to_dict = (initial_pos + 4 + 20) as u16;
        input.extend_from_slice(&offset_to_dict.to_le_bytes());
        // Seq 2 (slow path, match_len = 24): pushes output_pos past WINDOW_SIZE (65554).
        input.push((4 << 4) | 15);
        input.extend_from_slice(b"EFGH");
        input.extend_from_slice(&4u16.to_le_bytes());
        input.push(24 - 19);
        // Seq 3 (slow path, match_len = 19): output_pos >= WINDOW_SIZE triggers handoff to no-dict.
        input.push((4 << 4) | 15);
        input.extend_from_slice(b"IJKL");
        input.extend_from_slice(&14u16.to_le_bytes());
        input.push(0);
        // Seq 4 (fast path inside decompress_loop_no_dict): 4 literals + 10-byte prefix match.
        input.push((4 << 4) | (10 - 4));
        input.extend_from_slice(b"MNOP");
        input.extend_from_slice(&12u16.to_le_bytes());
        // Trailing literals.
        input.push(8 << 4);
        input.extend_from_slice(b"01234567");

        let mut output = vec![0xAAu8; initial_pos + 256];
        let written = decompress_internal::<true>(&input, &mut output, initial_pos, &dict).unwrap();

        let mut expected = Vec::new();
        expected.extend_from_slice(b"ABCD");
        expected.extend_from_slice(&dict[dict.len() - 20..dict.len() - 2]);
        expected.extend_from_slice(b"EFGH");
        for _ in 0..6 {
            expected.extend_from_slice(b"EFGH");
        }
        expected.extend_from_slice(b"IJKL");
        let start3 = expected.len() - 14;
        for i in 0..19 {
            expected.push(expected[start3 + i]);
        }
        expected.extend_from_slice(b"MNOP");
        let start4 = expected.len() - 12;
        for i in 0..10 {
            expected.push(expected[start4 + i]);
        }
        expected.extend_from_slice(b"01234567");

        assert_eq!(written, expected.len());
        assert_eq!(&output[initial_pos..initial_pos + written], &expected[..]);

        // Case 2: initial_output_pos >= WINDOW_SIZE takes immediate early dispatch.
        let initial_pos_at_window = super::super::WINDOW_SIZE;
        let mut input2 = Vec::new();
        input2.push((4 << 4) | (8 - 4));
        input2.extend_from_slice(b"WXYZ");
        input2.extend_from_slice(&4u16.to_le_bytes());
        input2.push(5 << 4);
        input2.extend_from_slice(b"12345");

        let mut output2 = vec![0xBBu8; initial_pos_at_window + 64];
        let written2 =
            decompress_internal::<true>(&input2, &mut output2, initial_pos_at_window, &dict)
                .unwrap();
        let expected2 = b"WXYZWXYZWXYZ12345";
        assert_eq!(written2, expected2.len());
        assert_eq!(
            &output2[initial_pos_at_window..initial_pos_at_window + written2],
            &expected2[..]
        );
    }
}
