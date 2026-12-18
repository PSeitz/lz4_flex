//! Two-hash-tables compression (levels 1-2)
//! Uses two hash tables (4-byte and 8-byte) for better compression than the fast algorithm while being faster than HC.
//!
use super::MAX_DISTANCE_HC;
use crate::block::compress::{backtrack_match, count_common_bytes_at, count_same_bytes};
use crate::block::{
    encode_sequence, handle_last_literals, CompressError, END_OFFSET, LZ4_MIN_LENGTH, MAX_DISTANCE,
    MFLIMIT, MINMATCH,
};
use crate::sink::Sink;
use alloc::boxed::Box;
use alloc::vec;

const TWO_HASH_TABLES_HASH_LOG: usize = 15;
const TWO_HASH_TABLES_HASHTABLE_SIZE: usize = 1 << TWO_HASH_TABLES_HASH_LOG;

/// Two hash tables (`tables[0]` for 4-byte, `tables[1]` for 8-byte) in a single allocation.
pub(super) struct TwoHashTables {
    tables: Box<[[u32; TWO_HASH_TABLES_HASHTABLE_SIZE]; 2]>,
    next_base: usize,
}

impl TwoHashTables {
    #[cold]
    #[inline(never)]
    pub(super) fn new() -> Self {
        TwoHashTables {
            tables: vec![[0u32; TWO_HASH_TABLES_HASHTABLE_SIZE]; 2]
                .into_boxed_slice()
                .try_into()
                .unwrap(),
            next_base: MAX_DISTANCE_HC,
        }
    }

    /// Return a fresh `stream_offset` for a standalone block, advancing past all
    /// previously written positions without zeroing the tables unless `u32` would wrap.
    #[inline]
    pub(super) fn reset(&mut self, input_len: usize) -> usize {
        let base =
            if self.next_base.saturating_add(input_len) >= (u32::MAX as usize) - MAX_DISTANCE_HC {
                for table in self.tables.iter_mut() {
                    table.fill(0);
                }
                MAX_DISTANCE_HC
            } else {
                self.next_base
            };
        self.next_base = base
            .saturating_add(input_len)
            .saturating_add(MAX_DISTANCE_HC);
        base
    }

    /// Subtract `delta` from every absolute position stored in both hash tables.
    #[cfg(feature = "frame")]
    pub(super) fn reposition(&mut self, delta: usize) {
        let delta32 = delta as u32;
        for entry in self.tables.as_flattened_mut() {
            *entry = entry.saturating_sub(delta32);
        }
    }

    /// Insert hashes near both ends of a just-encoded match so future searches can
    /// find overlapping sequences.
    #[inline(always)]
    fn insert_match_hashes(
        &mut self,
        input: &[u8],
        match_start: usize,
        match_end: usize,
        stream_offset: usize,
    ) {
        // Guard matches C's `pos_m2 < ilimitIdx`: skip near the end of input where
        // an 8-byte read at `match_end - 2` would cross `input.len()`.
        if match_end + 6 > input.len() {
            return;
        }
        let window = &input[..match_end + 5];
        let [table_4byte, table_8byte] = &mut *self.tables;
        let start_absolute = (match_start + stream_offset) as u32;
        let end_absolute = (match_end + stream_offset) as u32;

        // Near match start: `hash8` uses only the low 7 bytes, so one 8-byte load covers
        // both `match_start + 1` and `match_start + 2`.
        let start_sequence = read_u64_little_endian(window, match_start + 1);
        table_8byte[hash8(start_sequence)] = start_absolute + 1;
        table_4byte[hash4((start_sequence as u32).to_le())] = start_absolute + 1;
        table_8byte[hash8(start_sequence >> 8)] = start_absolute + 2;

        // Near match end: one 8-byte load at `match_end - 3` covers `-3`, `-2`, and `-1`.
        if match_end >= 5 {
            table_8byte[hash8(read_u64_little_endian(window, match_end - 5))] = end_absolute - 5;
        }
        let end_sequence = read_u64_little_endian(window, match_end - 3);
        table_8byte[hash8(end_sequence)] = end_absolute - 3;
        table_8byte[hash8(end_sequence >> 8)] = end_absolute - 2;
        table_4byte[hash4(((end_sequence >> 8) as u32).to_le())] = end_absolute - 2;
        table_4byte[hash4(((end_sequence >> 16) as u32).to_le())] = end_absolute - 1;
    }
}

/// 4-byte hash for the two-hash-tables strategy (same multiplier as the fast algorithm)
#[inline]
fn hash4(sequence: u32) -> usize {
    (sequence.wrapping_mul(2654435761) >> (32 - TWO_HASH_TABLES_HASH_LOG)) as usize
}

/// Read 8 bytes as a little-endian `u64`.
#[inline]
fn read_u64_little_endian(input: &[u8], pos: usize) -> u64 {
    #[cfg(target_pointer_width = "64")]
    {
        (crate::block::compress::get_batch_arch(input, pos) as u64).to_le()
    }
    #[cfg(not(target_pointer_width = "64"))]
    {
        u64::from_le_bytes(input[pos..pos + 8].try_into().unwrap())
    }
}

/// 8-byte hash for the two-hash-tables strategy (hashes the lower 56 bits of a little-endian 8-byte read)
#[inline]
fn hash8(sequence: u64) -> usize {
    let lower_56_bits = sequence << 8;
    ((lower_56_bits.wrapping_mul(58295818150454627)) >> (64 - TWO_HASH_TABLES_HASH_LOG)) as usize
}

struct MatchCandidate {
    cur: usize,
    candidate: usize,
    match_length: usize,
    offset: u16,
    in_ext_dict: bool,
}

struct TwoHashTablesMatchFinder<'a, const USE_DICT: bool> {
    input: &'a [u8],
    ext_dict: &'a [u8],
    table: &'a mut TwoHashTables,
    stream_offset: usize,
}

impl<'a, const USE_DICT: bool> TwoHashTablesMatchFinder<'a, USE_DICT> {
    #[inline(always)]
    fn probe_candidate(
        &self,
        cur: usize,
        cur_absolute: usize,
        cur_batch: u32,
        candidate: usize,
    ) -> Option<MatchCandidate> {
        debug_assert!(candidate < cur_absolute);
        let distance = cur_absolute - candidate;
        if distance > MAX_DISTANCE {
            return None;
        }
        let offset = distance as u16;

        let in_ext_dict = USE_DICT && candidate < self.stream_offset;
        let (source, candidate_position) = if in_ext_dict {
            let ext_dict_start = self.stream_offset - self.ext_dict.len();
            if candidate < ext_dict_start {
                return None;
            }
            let pos = candidate - ext_dict_start;
            if pos + MINMATCH > self.ext_dict.len() {
                return None;
            }
            (self.ext_dict, pos)
        } else {
            debug_assert!(candidate >= self.stream_offset);
            let pos = candidate - self.stream_offset;
            #[cfg(feature = "safe-encode")]
            if pos >= cur {
                return None;
            }
            (self.input, pos)
        };
        if crate::block::compress::get_batch(source, candidate_position) != cur_batch {
            return None;
        }
        let match_limit = self.input.len() - END_OFFSET;
        let match_length = MINMATCH
            + if in_ext_dict {
                let mut match_end = cur + MINMATCH;
                count_same_bytes(
                    self.input,
                    &mut match_end,
                    source,
                    candidate_position + MINMATCH,
                    match_limit,
                )
            } else {
                count_common_bytes_at(
                    &self.input[cur + MINMATCH..match_limit],
                    self.input,
                    candidate_position + MINMATCH,
                )
            };
        Some(MatchCandidate {
            cur,
            candidate: candidate_position,
            match_length,
            offset,
            in_ext_dict,
        })
    }

    #[inline]
    fn upgrade_with_8byte_lookahead(
        &mut self,
        cur: usize,
        cur_absolute: usize,
        cur_sequence: u64,
        end_pos_check: usize,
        match_candidate: &mut MatchCandidate,
    ) {
        if cur >= end_pos_check {
            return;
        }

        let lookahead_cur = cur + 1;
        let lookahead_absolute = cur_absolute + 1;
        let lookahead_sequence = cur_sequence >> 8;
        let lookahead_hash = hash8(lookahead_sequence);
        let lookahead_candidate = self.table.tables[1][lookahead_hash] as usize;
        let Some(lookahead_match) = self.probe_candidate(
            lookahead_cur,
            lookahead_absolute,
            (lookahead_sequence as u32).to_le(),
            lookahead_candidate,
        ) else {
            return;
        };

        if lookahead_match.match_length <= match_candidate.match_length {
            return;
        }

        self.table.tables[1][lookahead_hash] = lookahead_absolute as u32;
        *match_candidate = lookahead_match;
    }

    #[inline(always)]
    fn encode_match(
        &mut self,
        output: &mut impl Sink,
        literal_start: usize,
        match_candidate: MatchCandidate,
    ) -> usize {
        let mut match_start = match_candidate.cur;
        let mut candidate = match_candidate.candidate;
        let source = if USE_DICT && match_candidate.in_ext_dict {
            self.ext_dict
        } else {
            self.input
        };
        backtrack_match(
            self.input,
            &mut match_start,
            literal_start,
            source,
            &mut candidate,
        );

        // probe_candidate already counted forward; backtracking only extends backwards.
        let match_end = match_candidate.cur + match_candidate.match_length;

        self.table
            .insert_match_hashes(self.input, match_start, match_end, self.stream_offset);
        encode_sequence(
            self.input,
            literal_start,
            match_start - literal_start,
            output,
            match_candidate.offset,
            match_end - match_start - MINMATCH,
        );
        match_end
    }
}

/// Internal two-hash-tables compression.
/// `input_pos` is where the current block starts (positions before it are prefix).
/// `ext_dict` and `stream_offset` support linked block mode.
pub(super) fn compress_two_hash_tables_internal<const USE_DICT: bool>(
    input: &[u8],
    input_pos: usize,
    output: &mut impl Sink,
    two_hash_tables: &mut TwoHashTables,
    ext_dict: &[u8],
    stream_offset: usize,
) -> Result<usize, CompressError> {
    let output_start = output.pos();

    if input.len() < input_pos.saturating_add(LZ4_MIN_LENGTH) {
        handle_last_literals(output, &input[input_pos..]);
        return Ok(output.pos() - output_start);
    }

    debug_assert!(!USE_DICT || ext_dict.len() <= stream_offset);
    debug_assert!(USE_DICT || ext_dict.is_empty());

    let mut cur = input_pos;
    let mut literal_start = input_pos;
    // Inclusive max main-loop `cur`: at least `MFLIMIT` bytes remain from `cur` to `input.len()`.
    let end_pos_check = input.len() - MFLIMIT;

    if cur == 0 && stream_offset == 0 {
        let initial_sequence = read_u64_little_endian(input, 0);
        two_hash_tables.tables[1][hash8(initial_sequence)] = 0;
        two_hash_tables.tables[0][hash4((initial_sequence as u32).to_le())] = 0;
        cur = 1;
    }

    let mut match_finder = TwoHashTablesMatchFinder::<USE_DICT> {
        input,
        ext_dict,
        table: two_hash_tables,
        stream_offset,
    };

    while cur <= end_pos_check {
        let cur_sequence = read_u64_little_endian(input, cur);
        let cur_batch = (cur_sequence as u32).to_le();
        let cur_absolute = cur + stream_offset;

        let hash_8 = hash8(cur_sequence);
        let candidate_8 = match_finder.table.tables[1][hash_8] as usize;
        match_finder.table.tables[1][hash_8] = cur_absolute as u32;
        if let Some(match_candidate) =
            match_finder.probe_candidate(cur, cur_absolute, cur_batch, candidate_8)
        {
            cur = match_finder.encode_match(output, literal_start, match_candidate);
            literal_start = cur;
            continue;
        }

        // Try 4-byte hash, then look one byte ahead in the 8-byte table for a better match.
        let hash_4 = hash4(cur_batch);
        let candidate_4 = match_finder.table.tables[0][hash_4] as usize;
        match_finder.table.tables[0][hash_4] = cur_absolute as u32;
        if let Some(mut match_candidate) =
            match_finder.probe_candidate(cur, cur_absolute, cur_batch, candidate_4)
        {
            match_finder.upgrade_with_8byte_lookahead(
                cur,
                cur_absolute,
                cur_sequence,
                end_pos_check,
                &mut match_candidate,
            );
            cur = match_finder.encode_match(output, literal_start, match_candidate);
            literal_start = cur;
            continue;
        }

        // No match - skip with acceleration
        cur += 1 + ((cur - literal_start) >> 9);
    }

    handle_last_literals(output, &input[literal_start..]);
    Ok(output.pos() - output_start)
}
