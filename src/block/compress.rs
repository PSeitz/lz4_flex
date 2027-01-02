//! The compression algorithm.
//!
//! We make use of hash tables to find duplicates. This gives a reasonable compression ratio with a
//! high performance. It has fixed memory usage, which contrary to other approaches, makes it less
//! memory hungry.

use crate::block::hashtable::HashTable;
use crate::block::END_OFFSET;
use crate::block::LZ4_MIN_LENGTH;
use crate::block::MAX_DISTANCE;
use crate::block::MFLIMIT;
use crate::block::MINMATCH;
#[cfg(feature = "alloc")]
#[allow(unused_imports)]
use alloc::vec;

#[cfg(feature = "alloc")]
#[allow(unused_imports)]
use alloc::vec::Vec;

pub(crate) use super::hashtable::HashTable4K;
pub(crate) use super::hashtable::HashTable4KU16;
use super::{CompressError, WINDOW_SIZE};

/// Increase step size after 1<<INCREASE_STEPSIZE_BITSHIFT non matches
const INCREASE_STEPSIZE_BITSHIFT: usize = 5;

/// Read a 4-byte "batch" from some position.
///
/// This will read a native-endian 4-byte integer from some position.
#[inline]
pub(super) fn get_batch(input: &[u8], n: usize) -> u32 {
    u32::from_ne_bytes(input[n..][..4].try_into().unwrap())
}

/// Read an usize sized "batch" from some position.
///
/// This will read a native-endian usize from some position.
#[inline]
#[allow(dead_code)]
pub(super) fn get_batch_arch(input: &[u8], n: usize) -> usize {
    const USIZE_SIZE: usize = core::mem::size_of::<usize>();
    let arr: &[u8; USIZE_SIZE] = input[n..][..USIZE_SIZE].try_into().unwrap();
    usize::from_ne_bytes(*arr)
}

#[inline]
fn token_from_literal(lit_len: usize) -> u8 {
    if lit_len < 0xF {
        // Since we can fit the literals length into it, there is no need for saturation.
        (lit_len as u8) << 4
    } else {
        // We were unable to fit the literals into it, so we saturate to 0xF. We will later
        // write the extensional value.
        0xF0
    }
}

#[inline]
fn token_from_literal_and_match_length(lit_len: usize, duplicate_length: usize) -> u8 {
    let mut token = if lit_len < 0xF {
        // Since we can fit the literals length into it, there is no need for saturation.
        (lit_len as u8) << 4
    } else {
        // We were unable to fit the literals into it, so we saturate to 0xF. We will later
        // write the extensional value.
        0xF0
    };

    token |= if duplicate_length < 0xF {
        // We could fit it in.
        duplicate_length as u8
    } else {
        // We were unable to fit it in, so we default to 0xF, which will later be extended.
        0xF
    };

    token
}

/// Counts the number of same bytes in two byte streams.
/// `input` is the complete input
/// `cur` is the current position in the input. it will be incremented by the number of matched
/// bytes `source` either the same as input or an external slice
/// `candidate` is the candidate position in `source`
///
/// The function ignores the last END_OFFSET bytes in input as those should be literals.
#[inline(always)]
fn count_same_bytes(input: &[u8], cur: &mut usize, source: &[u8], candidate: usize) -> usize {
    const STEP: usize = core::mem::size_of::<usize>();
    let a = &input[*cur..input.len() - END_OFFSET];
    let b = &source[candidate..];
    let len = a.len().min(b.len());
    let a = &a[..len];
    let b = &b[..len];
    let mut matched = 0;
    while len - matched >= STEP {
        let x = usize::from_ne_bytes(a[matched..][..STEP].try_into().unwrap());
        let y = usize::from_ne_bytes(b[matched..][..STEP].try_into().unwrap());
        let diff = x ^ y;
        if diff != 0 {
            let total = matched + (diff.to_le().trailing_zeros() / 8) as usize;
            *cur += total;
            return total;
        }
        matched += STEP;
    }
    let total = matched + count_same_bytes_tail(a, b, matched);
    *cur += total;
    total
}

#[cold]
#[inline(never)]
fn count_same_bytes_tail(a: &[u8], b: &[u8], matched: usize) -> usize {
    a[matched..]
        .iter()
        .zip(&b[matched..])
        .take_while(|(x, y)| x == y)
        .count()
}

/// Writes a length value to output at output_pos and returns the new output_pos.
/// The common case (< 255) is a single byte and stays inline.
#[inline]
pub(super) fn write_integer(output: &mut [u8], output_pos: usize, n: usize) -> usize {
    if n < 0xFF {
        output[output_pos] = n as u8;
        output_pos + 1
    } else {
        write_integer_long(output, output_pos, n)
    }
}

#[cold]
#[inline(never)]
fn write_integer_long(output: &mut [u8], output_pos: usize, mut n: usize) -> usize {
    let count = n / 0xFF;
    n -= count * 0xFF;
    let out = &mut output[output_pos..];
    out[..count].fill(0xFF);
    out[count] = n as u8;
    output_pos + count + 1
}

/// Writes literals and a match when there are >= 15 literals or near the end of input/output.
#[inline(never)]
fn write_literals_and_match_long(
    output: &mut [u8],
    literals: &[u8],
    offset: u16,
    duplicate_length: usize,
) -> usize {
    let lit_len = literals.len();
    output[0] = token_from_literal_and_match_length(lit_len, duplicate_length);
    let mut written = 1;
    if lit_len >= 0xF {
        written = write_integer(output, written, lit_len - 0xF);
    }
    output[written..][..lit_len].copy_from_slice(literals);
    written += lit_len;
    output[written..][..2].copy_from_slice(&offset.to_le_bytes());
    written += 2;
    if duplicate_length >= 0xF {
        written = write_integer(output, written, duplicate_length - 0xF);
    }
    written
}

fn literal_cost(len: usize) -> usize {
    1 + len + if len < 15 { 0 } else { (len - 15) / 255 + 1 }
}

fn fitting_literals(capacity: usize, remaining: usize) -> usize {
    let mut len = remaining.min(capacity.saturating_sub(1));
    while literal_cost(len) > capacity && len != 0 {
        len = len.saturating_sub(literal_cost(len) - capacity);
    }
    len
}

/// Write the last literals and return the input and output end positions.
#[cold]
fn handle_last_literals<const LIMITED: bool>(
    output: &mut [u8],
    mut output_pos: usize,
    input: &[u8],
    start: usize,
) -> (usize, usize) {
    let end = if LIMITED {
        start + fitting_literals(output.len() - output_pos, input.len() - start)
    } else {
        input.len()
    };
    let lit_len = end - start;

    let token = token_from_literal(lit_len);
    output[output_pos] = token;
    output_pos += 1;
    if lit_len >= 0xF {
        output_pos = write_integer(output, output_pos, lit_len - 0xF);
    }
    // Now, write the actual literals.
    output[output_pos..][..lit_len].copy_from_slice(&input[start..end]);
    (end, output_pos + lit_len)
}

/// Moves the cursors back as long as the bytes match, to find additional bytes in a duplicate
#[inline]
fn backtrack_match(
    input: &[u8],
    cur: &mut usize,
    literal_start: usize,
    source: &[u8],
    candidate: &mut usize,
) {
    // Note: Even if iterator version of this loop has less branches inside the loop it has more
    // branches before the loop. That in practice seems to make it slower than the while version
    // bellow. TODO: It should be possible remove all bounds checks, since we are walking
    // backwards
    while *candidate > 0 && *cur > literal_start && input[*cur - 1] == source[*candidate - 1] {
        *cur -= 1;
        *candidate -= 1;
    }
}

/// Writes a match with 0 literals (token has 0 in the upper 4 bits, followed directly by
/// the 2-byte offset and match length if >= 15) and returns the number of bytes written.
#[inline(always)]
fn write_only_match(output: &mut [u8], offset: u16, duplicate_length: usize) -> usize {
    if output.len() < 4 {
        return write_literals_and_match_long(output, b"", offset, duplicate_length);
    }
    output[0] = duplicate_length.min(0xF) as u8;
    output[1..3].copy_from_slice(&offset.to_le_bytes());
    if duplicate_length >= 0xF {
        write_integer(output, 3, duplicate_length - 0xF)
    } else {
        3
    }
}

/// Compress all bytes of `input[input_pos..]` into `output`.
///
/// Bytes in `input[..input_pos]` are treated as a preamble and can be used for lookback.
/// This part is known as the compressor "prefix".
/// Bytes in `ext_dict` logically precede the bytes in `input` and can also be used for lookback.
///
/// `input_stream_offset` is the logical position of the first byte of `input`. This allows same
/// `dict` to be used for many calls to `compress_internal` as we can "readdress" the first byte of
/// `input` to be something other than 0.
///
/// `dict` is the dictionary of previously encoded sequences.
///
/// This is used to find duplicates in the stream so they are not written multiple times.
///
/// Every four bytes are hashed, and in the resulting slot their position in the input buffer
/// is placed in the dict. This way we can easily look up a candidate to back references.
///
/// Returns the number of bytes written (compressed) into `output`.
///
/// # Const parameters
/// - `USE_DICT`: When true, supports external dictionaries, prefixes, and streaming blocks
///   (non-zero `input_pos` or `input_stream_offset`). When false, compiles a simpler loop
///   for compressing a single block.
#[inline]
pub(crate) fn compress_internal<T: HashTable, const USE_DICT: bool>(
    input: &[u8],
    input_pos: usize,
    output: &mut [u8],
    dict: &mut T,
    ext_dict: &[u8],
    input_stream_offset: usize,
) -> Result<usize, CompressError> {
    compress_internal_bounded::<T, USE_DICT, false>(
        input,
        input_pos,
        output,
        dict,
        ext_dict,
        input_stream_offset,
    )
    .map(|(_, written)| written)
}

// Intentionally avoid inlining.
// Empirical tests revealed it to be rarely better but often significantly detrimental.
#[inline(never)]
fn compress_internal_bounded<T: HashTable, const USE_DICT: bool, const LIMITED: bool>(
    input: &[u8],
    input_pos: usize,
    output: &mut [u8],
    dict: &mut T,
    ext_dict: &[u8],
    input_stream_offset: usize,
) -> Result<(usize, usize), CompressError> {
    if LIMITED {
        assert!(!USE_DICT && input_pos == 0 && input_stream_offset == 0);
    }
    let input_stream_offset = if USE_DICT { input_stream_offset } else { 0 };
    debug_assert!(USE_DICT || input.len() <= T::MAX_POS);
    assert!(input_pos <= input.len());
    if USE_DICT {
        assert!(ext_dict.len() <= super::WINDOW_SIZE);
        assert!(ext_dict.len() <= input_stream_offset);
        // Check for overflow hazard when using ext_dict
        assert!(input_stream_offset
            .checked_add(input.len())
            .and_then(|i| i.checked_add(ext_dict.len()))
            .is_some_and(|i| i <= isize::MAX as usize));
    } else {
        assert!(ext_dict.is_empty());
    }
    if output.is_empty()
        || (!LIMITED && output.len() < get_maximum_output_size(input.len() - input_pos))
    {
        return Err(CompressError::OutputTooSmall);
    }

    let mut output_pos = 0usize;
    if input.len() - input_pos < LZ4_MIN_LENGTH {
        return Ok(handle_last_literals::<LIMITED>(
            output, output_pos, input, input_pos,
        ));
    }

    let ext_dict_stream_offset = input_stream_offset - ext_dict.len();
    let end_pos_check = input.len() - MFLIMIT;
    let mut literal_start = input_pos;
    let mut cur = input_pos;

    if cur == 0 && input_stream_offset == 0 {
        // According to the spec we can't start with a match,
        // except when referencing another block.
        let hash = T::get_hash_at(input, 0);
        dict.put_at(hash, 0);
        cur = 1;
    }

    // Kept outside the loop so the consecutive-match loop can start the next search after one
    // failed check.
    let mut non_match_count = 1 << INCREASE_STEPSIZE_BITSHIFT;
    'search: loop {
        let end_pos_check = if LIMITED {
            end_pos_check.min(literal_start + (output.len() - output_pos).saturating_sub(8))
        } else {
            end_pos_check
        };
        // Read the next block into two sections, the literals and the duplicates.
        let mut step_size;
        let mut candidate;
        let mut candidate_source;
        let mut offset;
        // The number of bytes before our cursor, where the duplicate starts.
        let mut next_cur = cur;

        // In this loop we search for duplicates via the hashtable. 4bytes or 8bytes are hashed and
        // compared.
        loop {
            step_size = non_match_count >> INCREASE_STEPSIZE_BITSHIFT;
            non_match_count += 1;

            cur = next_cur;
            next_cur += step_size;

            // Same as cur + MFLIMIT > input.len()
            if cur > end_pos_check {
                break 'search;
            }
            // Find a candidate in the dictionary with the hash of the current bytes.
            // Bounds check is eliminated because cur <= input.len() - MFLIMIT.
            let hash = T::get_hash_at(input, cur);
            candidate = dict.get_at(hash);
            dict.put_at(hash, cur + input_stream_offset);

            // Sanity check: Matches can't be ahead of `cur`.
            debug_assert!(candidate <= input_stream_offset + cur);

            // Two requirements to the candidate exists:
            // - We should not return a position which is merely a hash collision, so that the
            //   candidate actually matches what we search for.
            // - We can address up to 16-bit offset, hence we are only able to address the candidate
            //   if its offset is less than or equals to 0xFFFF.
            // checked_sub proves candidate <= cur, eliminating bounds checks on candidate below.
            let Some(distance) = (input_stream_offset + cur).checked_sub(candidate) else {
                continue;
            };
            // 16-bit tables are only used for inputs < 64 KB, so distance always fits in
            // MAX_DISTANCE.
            if (USE_DICT || T::MAX_POS > MAX_DISTANCE) && distance > MAX_DISTANCE {
                continue;
            }

            if candidate >= input_stream_offset {
                // match within input
                offset = distance as u16;
                candidate -= input_stream_offset;
                candidate_source = input;
            } else if USE_DICT && candidate >= ext_dict_stream_offset {
                // match within ext dict
                offset = distance as u16;
                candidate -= ext_dict_stream_offset;
                candidate_source = ext_dict;
            } else {
                // Match is not reachable anymore
                // eg. compressing an independent block frame w/o clearing
                // the matches tables, only increasing input_stream_offset.
                continue;
            }
            let cand_bytes: u32 = get_batch(candidate_source, candidate);
            // Bounds check is eliminated (reuses the load from get_hash_at above).
            let curr_bytes: u32 = get_batch(input, cur);

            if cand_bytes == curr_bytes {
                break;
            }
        }

        // Extend the match backwards if we can
        backtrack_match(
            input,
            &mut cur,
            literal_start,
            candidate_source,
            &mut candidate,
        );

        // The length (in bytes) of the literals section.
        let literals = &input[literal_start..cur];
        let input_from_literals = &input[literal_start..];

        // Generate the higher half of the token.
        cur += MINMATCH;
        candidate += MINMATCH;
        if LIMITED {
            let remaining = output.len() - output_pos;
            // Reserve the offset, final token, and at least five final literals.
            let cost = literal_cost(literals.len()) + 2 + 1;
            let Some(extra) = remaining.checked_sub(cost + super::LAST_LITERALS) else {
                break;
            };
            let max_duplicate_length = extra.saturating_mul(255).saturating_add(14);
            // count_same_bytes excludes END_OFFSET bytes from its input.
            let scan_end = cur
                .saturating_add(max_duplicate_length)
                .saturating_add(END_OFFSET)
                .min(input.len());
            let duplicate_length =
                count_same_bytes(&input[..scan_end], &mut cur, candidate_source, candidate);
            // Short matches must start at least 12 bytes before the block end.
            let tail = (MFLIMIT - MINMATCH)
                .saturating_sub(duplicate_length)
                .max(super::LAST_LITERALS);
            if cost + tail > remaining {
                break;
            }

            // The fast 16-byte copy can touch bytes beyond the returned length.
            output_pos += write_literals_and_match_long(
                &mut output[output_pos..],
                literals,
                offset,
                duplicate_length,
            );
            literal_start = cur;
            if duplicate_length == max_duplicate_length {
                break;
            }

            // Recheck the budget even for a consecutive match with no literals.
            dict.put_at(T::get_hash_at(input, cur - 2), cur - 2);
            non_match_count = 1 << INCREASE_STEPSIZE_BITSHIFT;
            continue;
        }
        let duplicate_length = count_same_bytes(input, &mut cur, candidate_source, candidate);

        // Write token, literals, offset, and match length.
        // Fast path for short literals (< 15): one bounds check covers token (1) + literals (<= 14)
        // + offset (2) + 1-byte match length (1) = 18 bytes.
        let out = &mut output[output_pos..];
        let lit_len = literals.len();
        if lit_len < 0xF && out.len() >= 18 && input_from_literals.len() >= 16 {
            // Write the token.
            out[0] = token_from_literal_and_match_length(lit_len, duplicate_length);
            // Copy 16 bytes at once instead of a variable-length copy. Any extra bytes past
            // lit_len are overwritten by the offset and subsequent writes.
            out[1..17].copy_from_slice(&input_from_literals[..16]);
            let mut written = 1 + lit_len;
            // Write the offset in little endian.
            out[written..][..2].copy_from_slice(&offset.to_le_bytes());
            written += 2;
            // If we were unable to fit the duplicates length into the token, write the extensional
            // part.
            if duplicate_length >= 0xF {
                written = write_integer(out, written, duplicate_length - 0xF);
            }
            output_pos += written;
        } else {
            output_pos += write_literals_and_match_long(out, literals, offset, duplicate_length);
        }
        literal_start = cur;

        // Fast path when another match starts right after this one (0 literals in between).
        // Because lit_len is 0 and cur == literal_start, we can skip the search loop,
        // backtracking, and literal copy, writing just [token, offset] directly.
        // Hashing cur - 2 and cur together also lets the CPU overlap both loads and hashes.
        let checked_cur = loop {
            if cur > end_pos_check {
                break 'search;
            }
            // saturating_sub lets the compiler see prev <= cur and skip bounds checks.
            let prev = cur.saturating_sub(2);
            let hash_prev = T::get_hash_at(input, prev);
            let hash_cur = T::get_hash_at(input, cur);
            dict.put_at(hash_prev, prev + input_stream_offset);
            let candidate = dict.get_at(hash_cur);
            let Some(candidate) = candidate.checked_sub(input_stream_offset) else {
                if candidate >= ext_dict_stream_offset {
                    // Candidate points into ext_dict; let the main search loop handle it at cur.
                    break false;
                }
                dict.put_at(hash_cur, cur + input_stream_offset);
                break true;
            };
            dict.put_at(hash_cur, cur + input_stream_offset);

            // checked_sub proves candidate <= cur, eliminating bounds checks on candidate below.
            let Some(distance) = cur.checked_sub(candidate) else {
                break true;
            };
            if T::MAX_POS > MAX_DISTANCE && distance > MAX_DISTANCE {
                break true;
            }
            if get_batch(input, candidate) != get_batch(input, cur) {
                break true;
            }

            cur += MINMATCH;
            let duplicate_length = count_same_bytes(input, &mut cur, input, candidate + MINMATCH);
            literal_start = cur;
            output_pos +=
                write_only_match(&mut output[output_pos..], distance as u16, duplicate_length);
        };
        if checked_cur {
            // We already checked cur and found no match, so continue at cur + 1.
            cur += 1;
            non_match_count = (1 << INCREASE_STEPSIZE_BITSHIFT) + 1;
        } else {
            non_match_count = 1 << INCREASE_STEPSIZE_BITSHIFT;
        }
    }
    Ok(handle_last_literals::<LIMITED>(
        output,
        output_pos,
        input,
        literal_start,
    ))
}

/// Compress all bytes of `input` into `output`.
/// The method chooses an appropriate hashtable to lookup duplicates.
/// output should be preallocated with a size of
/// `get_maximum_output_size`.
///
/// Returns the number of bytes written (compressed) into `output`.
#[inline]
pub(crate) fn compress_into_with_dict_internal<const USE_DICT: bool>(
    input: &[u8],
    output: &mut [u8],
    mut dict_data: &[u8],
) -> Result<usize, CompressError> {
    if USE_DICT && dict_data.len() < MINMATCH {
        return compress_into_without_dict(input, output);
    }

    if dict_data.len() + input.len() < u16::MAX as usize {
        let mut dict = HashTable4KU16::new();
        init_dict(&mut dict, &mut dict_data);
        compress_internal::<_, USE_DICT>(input, 0, output, &mut dict, dict_data, dict_data.len())
    } else {
        let mut dict = HashTable4K::new();
        init_dict(&mut dict, &mut dict_data);
        compress_internal::<_, USE_DICT>(input, 0, output, &mut dict, dict_data, dict_data.len())
    }
}

/// Slow fallback for when the dictionary is too small to be useful. This avoids the overhead of
/// inlining.
#[cold]
#[inline(never)]
fn compress_into_without_dict(input: &[u8], output: &mut [u8]) -> Result<usize, CompressError> {
    compress_into_with_dict_internal::<false>(input, output, b"")
}

#[inline]
fn init_dict<T: HashTable>(dict: &mut T, dict_data: &mut &[u8]) {
    if dict_data.len() > WINDOW_SIZE {
        *dict_data = &dict_data[dict_data.len() - WINDOW_SIZE..];
    }
    let mut i = 0usize;
    while i + core::mem::size_of::<usize>() <= dict_data.len() {
        let hash = T::get_hash_at(dict_data, i);
        dict.put_at(hash, i);
        // Note: The 3 byte step was copied from the reference implementation, it could be
        // arbitrary.
        i += 3;
    }
}

/// Returns the maximum output size of the compressed data.
/// Can be used to preallocate capacity on the output vector
#[inline]
pub const fn get_maximum_output_size(input_len: usize) -> usize {
    16 + 4 + (input_len as u64 * 110 / 100) as usize
}

/// Compress all bytes of `input` into `output`.
/// The method chooses an appropriate hashtable to lookup duplicates.
/// output should be preallocated with a size of
/// `get_maximum_output_size`.
///
/// Returns the number of bytes written (compressed) into `output`.
#[inline]
pub fn compress_into(input: &[u8], output: &mut [u8]) -> Result<usize, CompressError> {
    compress_into_with_dict_internal::<false>(input, output, b"")
}

/// Compress all bytes of `input` into `output`.
/// The method chooses an appropriate hashtable to lookup duplicates.
/// output should be preallocated with a size of
/// `get_maximum_output_size`.
///
/// Returns the number of bytes written (compressed) into `output`.
#[inline]
pub fn compress_into_with_dict(
    input: &[u8],
    output: &mut [u8],
    dict_data: &[u8],
) -> Result<usize, CompressError> {
    compress_into_with_dict_internal::<true>(input, output, dict_data)
}

#[cfg(feature = "alloc")]
#[inline]
fn compress_into_vec_with_dict<const USE_DICT: bool>(
    input: &[u8],
    prepend_size: bool,
    dict_data: &[u8],
) -> Vec<u8> {
    let prepend_size_num_bytes = if prepend_size { 4 } else { 0 };
    let max_compressed_size = get_maximum_output_size(input.len()) + prepend_size_num_bytes;
    if USE_DICT && dict_data.len() < MINMATCH {
        return compress_into_vec_without_dict(input, prepend_size);
    }
    let mut compressed: Vec<u8> = vec![0u8; max_compressed_size];
    let out = if prepend_size {
        compressed[..4].copy_from_slice(&(input.len() as u32).to_le_bytes());
        &mut compressed[4..]
    } else {
        &mut compressed
    };
    let compressed_len =
        compress_into_with_dict_internal::<USE_DICT>(input, out, dict_data).unwrap();

    compressed.truncate(prepend_size_num_bytes + compressed_len);
    compressed.shrink_to_fit();
    compressed
}

#[cfg(feature = "alloc")]
#[cold]
#[inline(never)]
fn compress_into_vec_without_dict(input: &[u8], prepend_size: bool) -> Vec<u8> {
    compress_into_vec_with_dict::<false>(input, prepend_size, b"")
}

/// Compress all bytes of `input` into `output`. The uncompressed size will be prepended as a little
/// endian u32. Can be used in conjunction with `decompress_size_prepended`
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn compress_prepend_size(input: &[u8]) -> Vec<u8> {
    compress_into_vec_with_dict::<false>(input, true, b"")
}

/// Compress all bytes of `input`.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn compress(input: &[u8]) -> Vec<u8> {
    compress_into_vec_with_dict::<false>(input, false, b"")
}

/// Compress all bytes of `input` with an external dictionary.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn compress_with_dict(input: &[u8], ext_dict: &[u8]) -> Vec<u8> {
    compress_into_vec_with_dict::<true>(input, false, ext_dict)
}

/// Compress all bytes of `input` into `output`. The uncompressed size will be prepended as a little
/// endian u32. Can be used in conjunction with `decompress_size_prepended_with_dict`
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn compress_prepend_size_with_dict(input: &[u8], ext_dict: &[u8]) -> Vec<u8> {
    compress_into_vec_with_dict::<true>(input, true, ext_dict)
}

/// A reusable compression table that avoids re-allocating the internal hash table on every call.
///
/// This is useful when compressing many small inputs in a loop. Create one table and pass it
/// to [`compress_into_with_table`] repeatedly.
///
/// # Example
/// ```
/// use lz4_flex::block::{compress_into_with_table, get_maximum_output_size, CompressTable};
///
/// let mut table = CompressTable::default();
/// let input = b"hello world, hello world, hello!";
/// let mut output = vec![0u8; get_maximum_output_size(input.len())];
/// let compressed_len = compress_into_with_table(input, &mut output, &mut table).unwrap();
/// ```
#[derive(Debug)]
pub enum CompressTable {
    /// Table using 16-bit entries, suitable for inputs where `input.len() < u16::MAX`.
    Small(HashTable4KU16),
    /// Table using 32-bit entries, suitable for any input size.
    Large(HashTable4K),
}

impl Default for CompressTable {
    fn default() -> Self {
        CompressTable::Small(HashTable4KU16::new())
    }
}

impl CompressTable {
    /// Create a small table (16-bit entries). More memory efficient, but only usable when the
    /// total input size is less than 65535 bytes.
    #[cfg(feature = "alloc")]
    pub fn small() -> Self {
        CompressTable::Small(HashTable4KU16::new())
    }

    /// Create a small table (16-bit entries). More memory efficient, but only usable when the
    /// total input size is less than 65535 bytes.
    #[cfg(not(feature = "alloc"))]
    pub const fn small() -> Self {
        CompressTable::Small(HashTable4KU16::new())
    }

    /// Create a large table (32-bit entries). Works for any input size.
    #[cfg(feature = "alloc")]
    pub fn large() -> Self {
        CompressTable::Large(HashTable4K::new())
    }

    /// Create a large table (32-bit entries). Works for any input size.
    #[cfg(not(feature = "alloc"))]
    pub const fn large() -> Self {
        CompressTable::Large(HashTable4K::new())
    }
}

/// Compress all bytes of `input` into `output`, reusing a [`CompressTable`] to avoid
/// re-allocating the internal hash table.
///
/// `output` should be preallocated with a size of [`get_maximum_output_size`].
///
/// Returns the number of bytes written (compressed) into `output`.
///
/// **Note:** If the table variant doesn't match the input size (e.g. a `Small` table is used
/// with input >= 64KB), the table will be transparently upgraded. However, it won't be
/// downgraded automatically. Without the `alloc` feature the upgrade constructs the new table
/// on the stack, use [`CompressTable::large`] upfront to avoid this.
#[inline]
pub fn compress_into_with_table(
    input: &[u8],
    output: &mut [u8],
    table: &mut CompressTable,
) -> Result<usize, CompressError> {
    compress_with_table_internal::<false>(input, output, table).map(|(_, written)| written)
}

/// Encodes an independent prefix into a bounded output, returning (consumed, written).
///
/// Clears table history on every call while reusing its storage.
/// Small tables are upgraded for large inputs as in [`compress_into_with_table`],
/// and are not downgraded automatically.
/// Zero consumed bytes are possible if only the empty block fits.
/// An empty output returns [`CompressError::OutputTooSmall`].
#[inline]
pub fn compress_prefix_into_with_table(
    input: &[u8],
    output: &mut [u8],
    table: &mut CompressTable,
) -> Result<(usize, usize), CompressError> {
    compress_with_table_internal::<true>(input, output, table)
}

#[inline]
fn compress_with_table_internal<const LIMITED: bool>(
    input: &[u8],
    output: &mut [u8],
    table: &mut CompressTable,
) -> Result<(usize, usize), CompressError> {
    if input.len() >= u16::MAX as usize && matches!(table, CompressTable::Small(_)) {
        *table = CompressTable::Large(HashTable4K::new());
    }

    match table {
        CompressTable::Small(dict) => {
            dict.clear();
            compress_internal_bounded::<_, false, LIMITED>(input, 0, output, dict, b"", 0)
        }
        CompressTable::Large(dict) => {
            dict.clear();
            compress_internal_bounded::<_, false, LIMITED>(input, 0, output, dict, b"", 0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_match_budget_boundaries() {
        let mut table = CompressTable::small();
        // Zero, one, and two match-length extension bytes.
        for (capacity, match_end) in [(10, 19), (11, 274), (12, 529)] {
            for mismatch in [match_end - 1, match_end, match_end + 1] {
                let mut input = vec![b'a'; match_end + 8];
                input[mismatch] = b'b';
                let mut output = vec![0; capacity];
                let (used, written) =
                    compress_prefix_into_with_table(&input, &mut output, &mut table).unwrap();
                assert_eq!((used, written), (mismatch.min(match_end) + 5, capacity));
                assert_eq!(output[0] >> 4, 1);
                assert!(used > MFLIMIT);
                assert_eq!(output[written - 6], 0x50);
                assert_eq!(
                    crate::block::decompress(&output[..written], used).unwrap(),
                    input[..used]
                );
            }
        }
    }

    #[test]
    fn prefix_roundtrips_and_reuses_tables() {
        let mut seed = 7u32;
        let random: Vec<_> = (0..(1 << 20))
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect();
        let repeated: Vec<_> = (0..(1 << 20)).map(|i| (i % 251) as u8).collect();
        let zeros = vec![0; 1 << 20];
        let mut mixed = random.clone();
        for chunk in mixed.chunks_mut(8192) {
            chunk.copy_within(..4096, 4096);
        }
        for large in [false, true] {
            let mut table = if large {
                CompressTable::large()
            } else {
                CompressTable::small()
            };
            for input in [
                &random[..0],
                &random[..1],
                &zeros[..12],
                &zeros[..13],
                &zeros[..14],
                &zeros[..32],
                b"abcde12345abcdeabcdeabcdeabcdeabcde", // consecutive matches
                &random[..65534],
                &random[..65535],
                &random[..65536],
                &random[..65537],
                &random[..],
                &mixed[..],
                &repeated[..],
                &zeros[..],
                &mixed[..4096],
                &repeated[..4096],
            ] {
                for capacity in [
                    1,
                    2,
                    9,
                    10,
                    11,
                    15,
                    16,
                    17,
                    21,
                    22,
                    269,
                    270,
                    271,
                    4096,
                    65536,
                    131072,
                    get_maximum_output_size(input.len()),
                ] {
                    let mut output = vec![0xa5; capacity + 1];
                    let expected_large = matches!(table, CompressTable::Large(_))
                        || input.len() >= u16::MAX as usize;
                    let result =
                        compress_prefix_into_with_table(input, &mut output[..capacity], &mut table)
                            .unwrap();
                    let (used, written) = result;
                    assert_eq!(matches!(table, CompressTable::Large(_)), expected_large);
                    assert!(used <= input.len() && written <= capacity);
                    if capacity >= get_maximum_output_size(input.len()) {
                        assert_eq!(used, input.len());
                    }
                    assert!(output[written..].iter().all(|&byte| byte == 0xa5));
                    if capacity == 1 {
                        assert_eq!(result, (0, 1));
                    }
                    assert_eq!(
                        crate::block::decompress(&output[..written], used).unwrap(),
                        input[..used],
                    );
                    #[cfg(not(miri))]
                    {
                        let mut decoded = vec![0; used];
                        assert_eq!(
                            lzzzz::lz4::decompress(&output[..written], &mut decoded).unwrap(),
                            used,
                        );
                        assert_eq!(decoded, input[..used]);
                    }
                    let mut fresh = if expected_large {
                        CompressTable::large()
                    } else {
                        CompressTable::small()
                    };
                    let mut expected = vec![0; capacity];
                    assert_eq!(
                        compress_prefix_into_with_table(input, &mut expected, &mut fresh).unwrap(),
                        result,
                    );
                    assert_eq!(&output[..written], &expected[..written]);
                }
            }
        }
    }

    #[test]
    fn prefix_rejects_empty_output_without_writing() {
        for mut table in [CompressTable::small(), CompressTable::large()] {
            let mut output = [0xa5; 16];
            assert!(matches!(
                compress_prefix_into_with_table(b"prefix", &mut output[..0], &mut table),
                Err(CompressError::OutputTooSmall),
            ));
            assert_eq!(output, [0xa5; 16]);
            assert_eq!(
                compress_prefix_into_with_table(&[], &mut output, &mut table).unwrap(),
                (0, 1),
            );
            assert_eq!(output[0], 0);
        }
    }

    #[test]
    fn prefix_literal_cost_boundaries() {
        for capacity in 1..=512 {
            for remaining in [0, 1, 14, 15, 16, 269, 270, 271, 65536] {
                let len = fitting_literals(capacity, remaining);
                assert!(len <= remaining && literal_cost(len) <= capacity);
                assert!(len > 0 || remaining == 0 || capacity == 1);
            }
        }
    }

    #[test]
    fn test_count_same_bytes() {
        // 8byte aligned block, zeros and ones are added because the end/offset
        let first: &[u8] = &[
            1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let second: &[u8] = &[
            1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
        ];
        assert_eq!(count_same_bytes(first, &mut 0, second, 0), 16);

        // 4byte aligned block
        let first: &[u8] = &[
            1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0,
        ];
        let second: &[u8] = &[
            1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 1, 1, 1, 1, 1, 1, 1, 1,
            1, 1, 1,
        ];
        assert_eq!(count_same_bytes(first, &mut 0, second, 0), 20);

        // 2byte aligned block
        let first: &[u8] = &[
            1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 3, 4, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0,
        ];
        let second: &[u8] = &[
            1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 3, 4, 1, 1, 1, 1, 1, 1, 1,
            1, 1, 1, 1, 1,
        ];
        assert_eq!(count_same_bytes(first, &mut 0, second, 0), 22);

        // 1byte aligned block
        let first: &[u8] = &[
            1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 3, 4, 5, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0,
        ];
        let second: &[u8] = &[
            1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 3, 4, 5, 1, 1, 1, 1, 1, 1,
            1, 1, 1, 1, 1, 1,
        ];
        assert_eq!(count_same_bytes(first, &mut 0, second, 0), 23);

        // 1byte aligned block - last byte different
        let first: &[u8] = &[
            1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 3, 4, 5, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0,
        ];
        let second: &[u8] = &[
            1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 3, 4, 6, 1, 1, 1, 1, 1, 1,
            1, 1, 1, 1, 1, 1,
        ];
        assert_eq!(count_same_bytes(first, &mut 0, second, 0), 22);

        // 1byte aligned block
        let first: &[u8] = &[
            1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 3, 9, 5, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0,
        ];
        let second: &[u8] = &[
            1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 3, 4, 6, 1, 1, 1, 1, 1, 1,
            1, 1, 1, 1, 1, 1,
        ];
        assert_eq!(count_same_bytes(first, &mut 0, second, 0), 21);

        for diff_idx in 8..100 {
            let first: Vec<u8> = (0u8..255).cycle().take(100 + 12).collect();
            let mut second = first.clone();
            second[diff_idx] = 255;
            for start in 0..=diff_idx {
                let same_bytes = count_same_bytes(&first, &mut start.clone(), &second, start);
                assert_eq!(same_bytes, diff_idx - start);
            }
        }
    }

    #[test]
    fn test_bug() {
        let input: &[u8] = &[
            10, 12, 14, 16, 18, 10, 12, 14, 16, 18, 10, 12, 14, 16, 18, 10, 12, 14, 16, 18,
        ];
        let _out = compress(input);
    }

    #[test]
    fn test_dict() {
        let input: &[u8] = &[
            10, 12, 14, 16, 18, 10, 12, 14, 16, 18, 10, 12, 14, 16, 18, 10, 12, 14, 16, 18,
        ];
        let dict = input;
        let compressed = compress_with_dict(input, dict);
        assert_lt!(compressed.len(), compress(input).len());

        assert!(compressed.len() < compress(input).len());
        let mut uncompressed = vec![0u8; input.len()];
        let uncomp_size = crate::block::decompress::decompress_into_with_dict(
            &compressed,
            &mut uncompressed,
            dict,
        )
        .unwrap();
        uncompressed.truncate(uncomp_size);
        assert_eq!(input, uncompressed);
    }

    #[test]
    fn test_dict_no_panic() {
        let input: &[u8] = &[
            10, 12, 14, 16, 18, 10, 12, 14, 16, 18, 10, 12, 14, 16, 18, 10, 12, 14, 16, 18,
        ];
        let dict = &[10, 12, 14];
        let _compressed = compress_with_dict(input, dict);
    }

    #[test]
    fn compress_into_with_short_dict_does_not_panic() {
        let input = [0u8; 13];

        for dict_len in 0..MINMATCH {
            let dict = vec![0u8; dict_len];
            let mut output = vec![0u8; get_maximum_output_size(input.len())];
            let compressed_len = compress_into_with_dict(&input, &mut output, &dict).unwrap();

            let mut uncompressed = vec![0u8; input.len()];
            let uncompressed_len = crate::block::decompress::decompress_into_with_dict(
                &output[..compressed_len],
                &mut uncompressed,
                &dict,
            )
            .unwrap();
            uncompressed.truncate(uncompressed_len);
            assert_eq!(uncompressed, input);
        }
    }

    #[test]
    fn test_dict_match_crossing() {
        let input: &[u8] = &[
            10, 12, 14, 16, 18, 10, 12, 14, 16, 18, 10, 12, 14, 16, 18, 10, 12, 14, 16, 18,
        ];
        let dict = input;
        let compressed = compress_with_dict(input, dict);
        assert_lt!(compressed.len(), compress(input).len());

        let mut uncompressed = vec![0u8; input.len() * 2];
        // copy first half of the input into output
        let dict_cutoff = dict.len() / 2;
        let output_start = dict.len() - dict_cutoff;
        uncompressed[..output_start].copy_from_slice(&dict[dict_cutoff..]);
        let uncomp_len = crate::block::decompress::decompress_internal::<true>(
            &compressed,
            &mut uncompressed[..],
            output_start,
            &dict[..dict_cutoff],
        )
        .unwrap();
        assert_eq!(input.len(), uncomp_len);
        assert_eq!(
            input,
            &uncompressed[output_start..output_start + uncomp_len]
        );
    }

    #[test]
    fn test_conformant_last_block() {
        // From the spec:
        // The last match must start at least 12 bytes before the end of block.
        // The last match is part of the penultimate sequence. It is followed by the last sequence,
        // which contains only literals. Note that, as a consequence, an independent block <
        // 13 bytes cannot be compressed, because the match must copy "something",
        // so it needs at least one prior byte.
        // When a block can reference data from another block, it can start immediately with a match
        // and no literal, so a block of 12 bytes can be compressed.
        let aaas: &[u8] = b"aaaaaaaaaaaaaaa";

        // incompressible
        let out = compress(&aaas[..12]);
        assert_gt!(out.len(), 12);
        // compressible
        let out = compress(&aaas[..13]);
        assert_le!(out.len(), 13);
        let out = compress(&aaas[..14]);
        assert_le!(out.len(), 14);
        let out = compress(&aaas[..15]);
        assert_le!(out.len(), 15);

        // dict incompressible
        let out = compress_with_dict(&aaas[..11], aaas);
        assert_gt!(out.len(), 11);
        // compressible
        let out = compress_with_dict(&aaas[..12], aaas);
        // According to the spec this _could_ compress, but it doesn't in this lib
        // as it aborts compression for any input len < LZ4_MIN_LENGTH
        assert_gt!(out.len(), 12);
        let out = compress_with_dict(&aaas[..13], aaas);
        assert_le!(out.len(), 13);
        let out = compress_with_dict(&aaas[..14], aaas);
        assert_le!(out.len(), 14);
        let out = compress_with_dict(&aaas[..15], aaas);
        assert_le!(out.len(), 15);
    }

    #[test]
    fn test_dict_size() {
        let dict = vec![b'a'; 1024 * 1024];
        let input = &b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaa"[..];
        let compressed = compress_prepend_size_with_dict(input, &dict);
        let decompressed =
            crate::block::decompress_size_prepended_with_dict(&compressed, &dict).unwrap();
        assert_eq!(decompressed, input);
    }
}
