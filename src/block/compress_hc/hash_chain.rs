use crate::block::compress::{count_common_bytes_at, count_same_bytes};
use crate::block::{
    encode_sequence, handle_last_literals, CompressError, LAST_LITERALS, LZ4_MIN_LENGTH, MFLIMIT,
    MINMATCH,
};
use crate::sink::Sink;
use alloc::boxed::Box;
use alloc::vec;
use core::num::NonZeroU16;

use super::MAX_DISTANCE_HC;

const HASHTABLE_SIZE_HC: usize = 1 << 15;
const CHAIN_MASK: usize = MAX_DISTANCE_HC - 1;
const OPTIMAL_MATCH_LENGTH: usize = 32;
const MATCH_LENGTH_MASK: usize = 31;

/// Hash table with chain for LZ4 high compression.
///
/// Uses a two-level structure: `dictionary` maps each hash to the most recent input
/// position, and `chain_table` links older positions with the same hash via
/// stored deltas, forming an implicit linked list per hash bucket.
#[derive(Debug)]
pub(super) struct HashTableHCU32 {
    /// Primary hash table: maps a 15-bit hash of each 4-byte sequence to the
    /// most recent input position (as `u32`) where that hash was seen.
    dictionary: Box<[u32; HASHTABLE_SIZE_HC]>,
    /// Chain table: stores a backward delta (as `u16`) at each position,
    /// pointing to the previous position with the same hash. Indexed by
    /// `pos & CHAIN_MASK`.
    chain_table: Box<[u16; MAX_DISTANCE_HC]>,
    /// Next input position to be inserted into the hash/chain tables.
    /// Positions below this have already been indexed; the compressor
    /// lazily inserts up to the current search offset on demand.
    next_to_update: usize,
    /// Maximum number of chain links to follow per search. Higher values
    /// yield better compression at the cost of more CPU time. Determined
    /// by the chosen compression level.
    max_attempts: usize,
}

/// A single LZ4 back-reference match.
///
/// Packs `start_position` (low 32 bits) and `match_length` (high 32 bits) alongside a
/// `NonZeroU16` offset so `Option<Match>` is a 2-register `ScalarPair` (no `sret` stack slot).
#[derive(Debug, Clone, Copy)]
pub(super) struct Match {
    start_and_length: u64,
    pub(super) offset: NonZeroU16,
}

impl Match {
    #[inline]
    fn new(start_position: usize, match_length: usize, offset: NonZeroU16) -> Self {
        Self {
            start_and_length: (start_position as u32 as u64) | ((match_length as u32 as u64) << 32),
            offset,
        }
    }

    #[inline]
    fn start(&self) -> usize {
        self.start_and_length as u32 as usize
    }

    #[inline]
    pub(super) fn length(&self) -> usize {
        (self.start_and_length >> 32) as usize
    }

    #[inline]
    fn set_length(&mut self, match_length: usize) {
        self.start_and_length =
            (self.start_and_length as u32 as u64) | ((match_length as u32 as u64) << 32);
    }

    #[inline]
    fn end(&self) -> usize {
        self.start() + self.length()
    }

    /// Remove `bytes_to_skip` bytes from the beginning of the match, advancing the
    /// start position forward while shrinking the match length.
    /// Used to resolve overlaps between consecutive matches.
    #[inline]
    fn trim_front(&mut self, bytes_to_skip: usize) {
        *self = Self::new(
            self.start() + bytes_to_skip,
            self.length().saturating_sub(bytes_to_skip),
            self.offset,
        );
    }
}

/// Count how many consecutive bytes starting at `pos` are all the same value
/// (e.g. every byte is `0xAB`). Callers pass that byte **replicated four times**
/// in the low 32 bits: `let b: u8 = ...; let pattern = u32::from_ne_bytes([b, b, b, b])`
/// so `0xAB` becomes `0xABABABAB`. That word is XOR’d against loaded chunks to find
/// where the run ends; it is widened to `usize` for batch comparison on 32/64-bit.
/// Equivalent to C's LZ4HC_countPattern.
#[inline]
fn count_pattern(input: &[u8], pos: usize, limit: usize, pattern: u32) -> usize {
    let mut cur = pos;

    // Extend 32-bit pattern to usize for batch comparison
    let pattern_word: usize = if core::mem::size_of::<usize>() == 8 {
        (pattern as usize) | ((pattern as usize) << 32)
    } else {
        pattern as usize
    };

    const STEP: usize = core::mem::size_of::<usize>();
    while cur + STEP <= limit {
        let batch = crate::block::compress::get_batch_arch(input, cur);
        let diff = batch ^ pattern_word;
        if diff != 0 {
            cur += (diff.trailing_zeros() / 8) as usize;
            return cur - pos;
        }
        cur += STEP;
    }

    let byte_val = pattern as u8;
    while cur < limit && input[cur] == byte_val {
        cur += 1;
    }

    cur - pos
}

/// Like [`count_pattern`], but walks backward toward index 0. `pattern` is one byte repeated
/// four times in a `u32` (same encoding as [`count_pattern`]).
/// Equivalent to C's LZ4HC_reverseCountPattern.
#[inline]
fn reverse_count_pattern(input: &[u8], pos: usize, pattern: u32) -> usize {
    let mut cur = pos;

    while cur >= 4 {
        if crate::block::compress::get_batch(input, cur - 4) != pattern {
            break;
        }
        cur -= 4;
    }

    let byte_val = pattern as u8;
    while cur > 0 && input[cur - 1] == byte_val {
        cur -= 1;
    }

    pos - cur
}

/// Read a u32 from a position that may span the boundary between `primary` and `secondary`.
/// When `pos + 4 > primary.len()`, the remaining bytes are read from `secondary[0..]`.
#[inline]
fn read_u32_from_two_slices(primary: &[u8], pos: usize, secondary: &[u8]) -> u32 {
    let remaining = primary.len() - pos;
    if remaining >= 4 {
        crate::block::compress::get_batch(primary, pos)
    } else {
        let mut buf = [0u8; 4];
        buf[..remaining].copy_from_slice(&primary[pos..]);
        buf[remaining..].copy_from_slice(&secondary[..4 - remaining]);
        u32::from_ne_bytes(buf)
    }
}

#[inline]
fn hash_u32(batch: u32) -> usize {
    (batch.wrapping_mul(2654435761u32) >> 17) as usize
}

/// Read 2 bytes at `pos` as native-endian `u16`.
#[inline]
fn read_u16(input: &[u8], pos: usize) -> u16 {
    #[cfg(not(feature = "safe-encode"))]
    unsafe {
        (input.as_ptr().add(pos) as *const u16).read_unaligned()
    }
    #[cfg(feature = "safe-encode")]
    {
        u16::from_ne_bytes(input[pos..pos + 2].try_into().unwrap())
    }
}

/// Slice `input` starting at `start` for tail-byte comparisons.
/// Under `safe-encode`, fixes the slice length to `cur + 2` so `candidate_relative < cur`
/// eliminates bounds checks on `read_u16` in the chain-walk loop.
#[inline]
fn tail_slice_from(input: &[u8], start: usize, cur: usize) -> &[u8] {
    #[cfg(feature = "safe-encode")]
    {
        &input[start..start + cur + 2]
    }
    #[cfg(not(feature = "safe-encode"))]
    {
        let _ = cur;
        unsafe { input.get_unchecked(start..) }
    }
}

/// Try to match at a candidate position in `ext_dict`.
/// Returns the total match length (>= MINMATCH) if the first 4 bytes match, or 0.
/// Handles boundary-crossing reads when the candidate is near the end of `ext_dict`.
#[inline]
fn try_ext_dict_match(
    input: &[u8],
    cur: usize,
    match_limit: usize,
    ext_dict: &[u8],
    candidate: usize,
) -> usize {
    if read_u32_from_two_slices(ext_dict, candidate, input)
        != crate::block::compress::get_batch(input, cur)
    {
        return 0;
    }
    MINMATCH
        + count_forward_ext_dict(
            input,
            cur + MINMATCH,
            ext_dict,
            candidate + MINMATCH,
            match_limit,
        )
}

/// Count matching bytes forward with the reference starting in `ext_dict` and
/// potentially continuing into `input[0..]` (the prefix) when ext_dict is exhausted.
/// `candidate` may already be past `ext_dict` (when the min-match check crossed the boundary).
#[inline]
fn count_forward_ext_dict(
    input: &[u8],
    cur: usize,
    ext_dict: &[u8],
    candidate: usize,
    match_limit: usize,
) -> usize {
    let mut cur = cur;

    if candidate >= ext_dict.len() {
        let prefix_pos = candidate - ext_dict.len();
        return count_same_bytes(input, &mut cur, input, prefix_pos, match_limit);
    }

    let ext_dict_match_len = count_same_bytes(input, &mut cur, ext_dict, candidate, match_limit);

    if candidate + ext_dict_match_len >= ext_dict.len() && cur < match_limit {
        ext_dict_match_len + count_same_bytes(input, &mut cur, input, 0, match_limit)
    } else {
        ext_dict_match_len
    }
}

/// Count matching bytes backward from `pos1` (bounded by 0) and `pos2` (bounded by `start_limit`).
#[inline]
fn count_common_bytes_backward(
    input: &[u8],
    pos1: usize,
    pos2: usize,
    start_limit: usize,
) -> usize {
    let max_back = pos1.min(pos2 - start_limit);
    let prefix1 = &input[..pos1];
    let prefix2 = &input[..pos2];
    let mut len = 0;

    const STEP_SIZE: usize = core::mem::size_of::<usize>();
    while len + STEP_SIZE <= max_back {
        let diff = crate::block::compress::get_batch_arch(prefix1, pos1 - len - STEP_SIZE)
            ^ crate::block::compress::get_batch_arch(prefix2, pos2 - len - STEP_SIZE);
        if diff != 0 {
            return len + (diff.to_be().trailing_zeros() / 8) as usize;
        }
        len += STEP_SIZE;
    }

    #[cfg(target_pointer_width = "64")]
    if len + 4 <= max_back {
        let diff = crate::block::compress::get_batch(prefix1, pos1 - len - 4)
            ^ crate::block::compress::get_batch(prefix2, pos2 - len - 4);
        if diff != 0 {
            return len + (diff.to_be().trailing_zeros() / 8) as usize;
        }
        len += 4;
    }

    while len < max_back && prefix1[pos1 - len - 1] == prefix2[pos2 - len - 1] {
        len += 1;
    }

    len
}

impl HashTableHCU32 {
    #[cold]
    #[inline(never)]
    pub(super) fn new() -> Self {
        Self {
            dictionary: vec![0u32; HASHTABLE_SIZE_HC]
                .into_boxed_slice()
                .try_into()
                .unwrap(),
            chain_table: vec![u16::MAX; MAX_DISTANCE_HC]
                .into_boxed_slice()
                .try_into()
                .unwrap(),
            next_to_update: 0,
            max_attempts: 0,
        }
    }

    /// Reset the table for a standalone block by advancing past all previously
    /// written positions, only zeroing the dictionary when positions would approach `i32::MAX`.
    /// Always returns a multiple of `MAX_DISTANCE_HC` so relative positions share the same
    /// `chain_table` indices as absolute positions.
    #[inline]
    pub(super) fn reset(&mut self, max_attempts: usize, input_len: usize) -> usize {
        let new_base = self
            .next_to_update
            .saturating_add(MAX_DISTANCE_HC + CHAIN_MASK)
            & !CHAIN_MASK;
        let base = if new_base.saturating_add(input_len) >= (i32::MAX as usize) - MAX_DISTANCE_HC {
            self.dictionary.fill(0);
            MAX_DISTANCE_HC
        } else {
            new_base
        };
        self.next_to_update = base;
        self.max_attempts = max_attempts;
        base
    }

    /// Prepare the table for a new linked block without clearing existing entries.
    #[cfg(feature = "frame")]
    pub(super) fn prepare_linked_block(&mut self, max_attempts: usize, block_start: usize) {
        self.next_to_update = block_start;
        self.max_attempts = max_attempts;
    }

    /// Subtract `delta` from every absolute position stored in the hash table.
    /// Used when `stream_offset` approaches `u32::MAX / 2` to prevent overflow.
    #[cfg(feature = "frame")]
    pub(super) fn reposition(&mut self, delta: usize) {
        let delta32 = delta as u32;
        for entry in self.dictionary.iter_mut() {
            *entry = entry.saturating_sub(delta32);
        }
        self.next_to_update = self.next_to_update.saturating_sub(delta);
    }

    /// Get the raw chain delta at a position (equivalent to C's DELTANEXTU16)
    #[inline]
    fn chain_delta(&self, pos: usize) -> u16 {
        self.chain_table[pos & CHAIN_MASK]
    }

    /// Seed position `0` once before the main loop when `stream_offset == 0` so
    /// `find_hash_chain_match` always sees `cur_absolute > 0`.
    #[inline]
    pub(super) fn insert_zero(&mut self, input: &[u8]) {
        let hash = hash_u32(crate::block::compress::get_batch(input, 0));
        self.chain_table[0] = CHAIN_MASK as u16;
        self.dictionary[hash] = 0;
        self.next_to_update = 1;
    }

    /// Insert `cur_absolute` (> 0) at `hash` and return the previous dictionary entry.
    /// Since `cur_absolute > previous`, the stored chain delta is guaranteed in `1..=CHAIN_MASK`.
    #[inline]
    fn insert_at(&mut self, cur_absolute: usize, hash: usize) -> usize {
        let previous = self.dictionary[hash] as usize;
        let delta = (cur_absolute - previous).min(CHAIN_MASK);
        self.chain_table[cur_absolute & CHAIN_MASK] = delta as u16;
        self.dictionary[hash] = cur_absolute as u32;
        self.next_to_update = cur_absolute + 1;
        previous
    }

    /// Insert hashes for all positions up to the given local offset.
    /// Positions stored in the hash table are absolute (`local_pos + stream_offset`).
    #[inline]
    fn insert(&mut self, cur: usize, input: &[u8], stream_offset: usize) {
        let cur_absolute = cur + stream_offset;
        if self.next_to_update >= cur_absolute {
            return;
        }
        debug_assert!(self.next_to_update > 0);
        let start = self.next_to_update - stream_offset;
        for (absolute_position, bytes) in
            (self.next_to_update..).zip(input[start..cur + 3].windows(4))
        {
            let hash = hash_u32(u32::from_ne_bytes(bytes.try_into().unwrap()));
            let delta = (absolute_position - self.dictionary[hash] as usize).min(CHAIN_MASK);
            self.chain_table[absolute_position & CHAIN_MASK] = delta as u16;
            self.dictionary[hash] = absolute_position as u32;
        }
        self.next_to_update = cur_absolute;
    }

    /// Search along a maximal match for a position with a larger chain delta so the
    /// next chain step skips further back (C's `chainSwap` / `kTrigger` optimization).
    #[inline]
    fn find_best_chain_step(&self, candidate: usize, match_length: usize) -> (usize, u16) {
        const K_TRIGGER: usize = 4;
        let mut distance_to_next = 1u16;
        let mut chain_pos = 0usize;
        let end = match_length - MINMATCH + 1;
        let mut acceleration = 1usize << K_TRIGGER;
        let mut pos = 0usize;
        while pos < end {
            let candidate_dist = self.chain_delta(candidate + pos);
            let step = acceleration >> K_TRIGGER;
            acceleration += 1;
            if candidate_dist > distance_to_next {
                distance_to_next = candidate_dist;
                chain_pos = pos;
                acceleration = 1 << K_TRIGGER;
            }
            pos += step;
        }
        (chain_pos, distance_to_next)
    }

    /// Pattern / repeat chain optimization when `chain_delta(candidate) == 1` and
    /// `chain_pos == 0`. Returns `Some(new_candidate)` to jump directly to a new candidate.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn pattern_chain_action(
        &self,
        input: &[u8],
        cur: usize,
        match_limit: usize,
        cur_absolute: usize,
        stream_offset: usize,
        lowest_candidate: usize,
        candidate: usize,
        pattern: u32,
        source_pattern_length: &mut usize,
        best_len: &mut usize,
        best_offset: &mut u16,
    ) -> Option<isize> {
        if pattern.rotate_right(8) != pattern {
            return None;
        }
        if *source_pattern_length == 0 {
            *source_pattern_length = count_pattern(input, cur + 4, match_limit, pattern) + 4;
        }

        if candidate <= stream_offset {
            return None;
        }

        let match_candidate = candidate - 1;
        if match_candidate < lowest_candidate {
            return None;
        }

        let match_candidate_relative = match_candidate - stream_offset;
        if crate::block::compress::get_batch(input, match_candidate_relative) != pattern {
            return None;
        }

        let forward_pattern_len =
            count_pattern(input, match_candidate_relative + 4, match_limit, pattern) + 4;
        let back_length = reverse_count_pattern(input, match_candidate_relative, pattern);
        let segment_length = back_length + forward_pattern_len;

        if segment_length >= *source_pattern_length && forward_pattern_len <= *source_pattern_length
        {
            let new_ref_abs = match_candidate + forward_pattern_len - *source_pattern_length;
            if new_ref_abs >= lowest_candidate {
                return Some(new_ref_abs as isize);
            }
        } else {
            let new_ref_abs = match_candidate - back_length;
            if new_ref_abs >= lowest_candidate {
                let max_match_length = segment_length.min(*source_pattern_length);
                if max_match_length > *best_len {
                    *best_len = max_match_length;
                    *best_offset = (cur_absolute - new_ref_abs) as u16;
                }
                let dist = self.chain_delta(new_ref_abs) as isize;
                return Some(new_ref_abs as isize - dist);
            }
        }

        None
    }
}

/// Insert positions up to `cur` (and `cur` itself when `INSERT_CUR`), then search the chain
/// for a match longer than `min_match_length`, extending backward to `start_limit` when
/// `LOOK_BACK` is true.
///
/// When `OPTIMAL_SEARCH` is true, enables chain-swap (`K_TRIGGER`) and repeat-pattern
/// skipping (used by levels 10–12).
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn find_hash_chain_match<
    const USE_DICT: bool,
    const INSERT_CUR: bool,
    const LOOK_BACK: bool,
    const OPTIMAL_SEARCH: bool,
>(
    hash_table: &mut HashTableHCU32,
    input: &[u8],
    cur: usize,
    start_limit: usize,
    min_match_length: usize,
    ext_dict: &[u8],
    stream_offset: usize,
) -> Option<Match> {
    hash_table.insert(cur, input, stream_offset);

    let cur_absolute = cur + stream_offset;
    let cur_batch = crate::block::compress::get_batch(input, cur);
    let cur_hash = hash_u32(cur_batch);
    let first_candidate = if INSERT_CUR {
        hash_table.insert_at(cur_absolute, cur_hash)
    } else {
        hash_table.dictionary[cur_hash] as usize
    };

    debug_assert!(USE_DICT || (stream_offset & CHAIN_MASK) == 0);
    let dict_start = stream_offset - if USE_DICT { ext_dict.len() } else { 0 };
    let lowest_candidate_abs = dict_start.max(cur_absolute.saturating_sub(CHAIN_MASK));
    if first_candidate < lowest_candidate_abs || first_candidate >= cur_absolute {
        return None;
    }

    let match_limit = input.len() - LAST_LITERALS;
    // When `!USE_DICT`, `stream_offset` is a multiple of `MAX_DISTANCE_HC`, so tracking
    // candidates relative to `stream_offset` preserves `chain_table` indices while removing
    // `stream_offset` and `cur_absolute` from the hot loop.
    let position_base = if USE_DICT { 0 } else { stream_offset };
    let cur_pos = cur_absolute - position_base;
    let prefix_start = stream_offset - position_base;
    let lowest_candidate = lowest_candidate_abs - position_base;
    let look_back_length = if LOOK_BACK { cur - start_limit } else { 0 };
    let lowest_candidate_signed = lowest_candidate as isize;
    let mut candidate = (first_candidate - position_base) as isize;
    let mut best_match_length = min_match_length;
    let mut best_offset: u16 = 0;
    let mut best_start_position = cur;
    let mut tail_slice = tail_slice_from(input, min_match_length - 1 - look_back_length, cur);
    let mut target_tail = read_u16(tail_slice, cur);
    #[cfg(feature = "safe-encode")]
    let cur_forward = &input[cur + MINMATCH..match_limit];
    #[cfg(not(feature = "safe-encode"))]
    let cur_forward = unsafe { input.get_unchecked(cur + MINMATCH..match_limit) };
    let mut chain_pos = 0usize;
    let mut source_pattern_length = 0usize;
    let mut attempts = hash_table.max_attempts;
    debug_assert!(attempts > 0);

    'chain: loop {
        let candidate_pos = candidate as usize;

        candidate = 'step: {
            if !USE_DICT || candidate_pos >= prefix_start {
                let candidate_relative = candidate_pos - prefix_start;
                #[cfg(feature = "safe-encode")]
                if candidate_relative >= cur {
                    break 'chain;
                }
                if read_u16(tail_slice, candidate_relative) == target_tail
                    && crate::block::compress::get_batch(input, candidate_relative) == cur_batch
                {
                    let forward_length = MINMATCH
                        + count_common_bytes_at(cur_forward, input, candidate_relative + MINMATCH);
                    let backward_length = if LOOK_BACK && look_back_length != 0 {
                        count_common_bytes_backward(input, candidate_relative, cur, start_limit)
                    } else {
                        0
                    };
                    let match_length = backward_length + forward_length;

                    if match_length > best_match_length {
                        best_match_length = match_length;
                        tail_slice =
                            tail_slice_from(input, match_length - 1 - look_back_length, cur);
                        target_tail = read_u16(tail_slice, cur);
                        best_offset = (cur_pos - candidate_pos) as u16;
                        best_start_position = cur - backward_length;
                    }

                    if OPTIMAL_SEARCH
                        && match_length == best_match_length
                        && candidate_pos + best_match_length <= cur_pos
                    {
                        let (new_chain_pos, distance_to_next) =
                            hash_table.find_best_chain_step(candidate_pos, best_match_length);
                        if distance_to_next > 1 {
                            chain_pos = new_chain_pos;
                            break 'step candidate - distance_to_next as isize;
                        }
                    }
                }

                let delta = hash_table.chain_delta(if OPTIMAL_SEARCH {
                    candidate_pos + chain_pos
                } else {
                    candidate_pos
                }) as isize;
                if OPTIMAL_SEARCH && ((delta as usize).wrapping_sub(1) | chain_pos) == 0 {
                    if let Some(new_pos) = hash_table.pattern_chain_action(
                        input,
                        cur,
                        match_limit,
                        cur_pos,
                        prefix_start,
                        lowest_candidate,
                        candidate_pos,
                        cur_batch,
                        &mut source_pattern_length,
                        &mut best_match_length,
                        &mut best_offset,
                    ) {
                        tail_slice =
                            tail_slice_from(input, best_match_length - 1 - look_back_length, cur);
                        target_tail = read_u16(tail_slice, cur);
                        break 'step new_pos;
                    }
                }
                candidate - delta
            } else {
                let candidate_relative = candidate_pos - (prefix_start - ext_dict.len());
                let match_length =
                    try_ext_dict_match(input, cur, match_limit, ext_dict, candidate_relative);
                if match_length > best_match_length {
                    best_match_length = match_length;
                    tail_slice = tail_slice_from(input, match_length - 1 - look_back_length, cur);
                    target_tail = read_u16(tail_slice, cur);
                    best_offset = (cur_pos - candidate_pos) as u16;
                    best_start_position = cur;
                }
                candidate
                    - hash_table.chain_delta(if OPTIMAL_SEARCH {
                        candidate_pos + chain_pos
                    } else {
                        candidate_pos
                    }) as isize
            }
        };

        attempts -= 1;
        if candidate < lowest_candidate_signed || attempts == 0 {
            break 'chain;
        }
    }

    NonZeroU16::new(best_offset)
        .map(|offset| Match::new(best_start_position, best_match_length, offset))
}

#[inline]
fn encode_match_and_advance(
    input: &[u8],
    output: &mut impl Sink,
    found_match: &Match,
    literal_start: &mut usize,
    cur: &mut usize,
) {
    encode_sequence(
        input,
        *literal_start,
        found_match.start() - *literal_start,
        output,
        found_match.offset.get(),
        found_match.length() - MINMATCH,
    );
    *cur = found_match.end();
    *literal_start = *cur;
}

#[inline(never)]
fn find_wider_match_before_end<const USE_DICT: bool>(
    hash_table: &mut HashTableHCU32,
    input: &[u8],
    base_match: Match,
    bytes_before_end: usize,
    ext_dict: &[u8],
    stream_offset: usize,
) -> Option<Match> {
    if base_match.end() > input.len() - MFLIMIT {
        return None;
    }

    find_hash_chain_match::<USE_DICT, false, true, false>(
        hash_table,
        input,
        base_match.end() - bytes_before_end,
        base_match.start(),
        base_match.length(),
        ext_dict,
        stream_offset,
    )
}

#[inline(always)]
fn trim_next_match_for_current_overlap(current_match: &Match, next_match: &mut Match) {
    let start_delta = next_match.start() - current_match.start();
    if start_delta >= OPTIMAL_MATCH_LENGTH {
        return;
    }

    let mut capped_length = current_match.length().min(OPTIMAL_MATCH_LENGTH);
    if current_match.start() + capped_length > next_match.end() - MINMATCH {
        capped_length = start_delta + next_match.length() - MINMATCH;
    }

    if capped_length > start_delta {
        next_match.trim_front(capped_length - start_delta);
    }
}

/// Result of the three-match resolution loop.
enum ResolveAction {
    /// All matches encoded. `cur` and `literal_start` already advanced.
    Done,
    /// `current_match` was encoded. Restart lazy evaluation with the returned matches.
    Restart {
        current_match: Match,
        previous_match: Match,
    },
}

/// Resolve overlapping matches (`current_match`, `next_match`, and potentially `third_match`).
/// Encodes sequences to `output` and advances `cur`/`literal_start`.
#[allow(clippy::too_many_arguments)]
fn resolve_overlapping_matches<const USE_DICT: bool>(
    input: &[u8],
    output: &mut impl Sink,
    hash_table: &mut HashTableHCU32,
    ext_dict: &[u8],
    stream_offset: usize,
    current_match: &mut Match,
    next_match: &mut Match,
    cur: &mut usize,
    literal_start: &mut usize,
) -> ResolveAction {
    loop {
        trim_next_match_for_current_overlap(current_match, next_match);

        let Some(third_match) = find_wider_match_before_end::<USE_DICT>(
            hash_table,
            input,
            *next_match,
            3,
            ext_dict,
            stream_offset,
        ) else {
            if next_match.start() < current_match.end() {
                current_match.set_length(next_match.start() - current_match.start());
            }
            encode_match_and_advance(input, output, current_match, literal_start, cur);
            encode_match_and_advance(input, output, next_match, literal_start, cur);
            return ResolveAction::Done;
        };

        let third_match_starts_near_current_end = third_match.start() < current_match.end() + 3;

        // third_match starts right after current_match — encode current_match, then continue.
        if third_match_starts_near_current_end && third_match.start() >= current_match.end() {
            if next_match.start() < current_match.end() {
                next_match.trim_front(current_match.end() - next_match.start());
                if next_match.length() < MINMATCH {
                    *next_match = third_match;
                }
            }
            encode_match_and_advance(input, output, current_match, literal_start, cur);
            return ResolveAction::Restart {
                current_match: third_match,
                previous_match: *next_match,
            };
        }

        // third_match starts too close to current_match — treat it as the new next_match.
        if third_match_starts_near_current_end {
            *next_match = third_match;
            continue;
        }

        // Resolve overlap between current_match and next_match.
        if next_match.start() < current_match.end() {
            if next_match.start() - current_match.start() < MATCH_LENGTH_MASK {
                let mut trimmed = current_match.length().min(OPTIMAL_MATCH_LENGTH);
                if current_match.start() + trimmed > next_match.end() - MINMATCH {
                    trimmed = next_match.end() - current_match.start() - MINMATCH;
                }
                current_match.set_length(trimmed);
                next_match.trim_front(current_match.end() - next_match.start());
            } else {
                current_match.set_length(next_match.start() - current_match.start());
            }
        }

        // Encode current_match, then continue resolving with next_match and third_match.
        encode_match_and_advance(input, output, current_match, literal_start, cur);
        *current_match = *next_match;
        *next_match = third_match;
    }
}

/// Internal high-compression implementation for the hash-chain strategy.
/// `input_pos` is where the current block starts (positions before it are prefix).
/// `ext_dict` and `stream_offset` support linked block mode.
#[inline(never)]
pub(super) fn compress_hash_chain_internal<const USE_DICT: bool>(
    input: &[u8],
    input_pos: usize,
    output: &mut impl Sink,
    hash_table: &mut HashTableHCU32,
    ext_dict: &[u8],
    stream_offset: usize,
) -> Result<usize, CompressError> {
    let output_start_pos = output.pos();
    if input.len() < input_pos.saturating_add(LZ4_MIN_LENGTH) {
        handle_last_literals(output, &input[input_pos..]);
        return Ok(output.pos() - output_start_pos);
    }

    let input_end = input.len();
    // Inclusive max main-loop cursor: at least `MFLIMIT` bytes from cursor to `input_end`.
    let end_pos_check = input_end - MFLIMIT;

    // Match C's LZ4HC main loop: start at block start and scan through `mflimit` inclusive.
    let mut cur = input_pos;
    let mut literal_start = input_pos;
    if cur == 0 && stream_offset == 0 {
        hash_table.insert_zero(input);
        cur = 1;
    }

    while cur <= end_pos_check {
        let Some(mut current_match) = find_hash_chain_match::<USE_DICT, true, false, false>(
            hash_table,
            input,
            cur,
            cur,
            MINMATCH - 1,
            ext_dict,
            stream_offset,
        ) else {
            cur += 1;
            continue;
        };

        let mut previous_match = current_match;

        // Lazy match evaluation: start from current_match and keep looking slightly ahead.
        loop {
            debug_assert!(current_match.start() >= literal_start);

            let Some(mut next_match) = find_wider_match_before_end::<USE_DICT>(
                hash_table,
                input,
                current_match,
                2,
                ext_dict,
                stream_offset,
            ) else {
                encode_match_and_advance(
                    input,
                    output,
                    &current_match,
                    &mut literal_start,
                    &mut cur,
                );
                break;
            };

            let overlaps_previous = previous_match.start() < current_match.start()
                && next_match.start() < current_match.start() + previous_match.length();
            if overlaps_previous {
                current_match = previous_match;
            }
            debug_assert!(next_match.start() >= current_match.start());

            if next_match.start() - current_match.start() < 3 {
                current_match = next_match;
                continue;
            }

            match resolve_overlapping_matches::<USE_DICT>(
                input,
                output,
                hash_table,
                ext_dict,
                stream_offset,
                &mut current_match,
                &mut next_match,
                &mut cur,
                &mut literal_start,
            ) {
                ResolveAction::Done => break,
                ResolveAction::Restart {
                    current_match: restart_match,
                    previous_match: restart_previous_match,
                } => {
                    current_match = restart_match;
                    previous_match = restart_previous_match;
                }
            }
        }
    }

    handle_last_literals(output, &input[literal_start..input_end]);
    Ok(output.pos() - output_start_pos)
}
