use crate::block::{
    encode_sequence, handle_last_literals, CompressError, LZ4_MIN_LENGTH, MFLIMIT, MINMATCH,
};
use crate::sink::Sink;
use alloc::boxed::Box;
use alloc::vec;

use super::hash_chain::{find_hash_chain_match, HashTableHCU32, Match};

/// Size of the optimal parsing buffer
pub(super) const LZ4_OPT_NUM: usize = 1 << 12; // 4096

/// Number of trailing literals to consider after last match
const TRAILING_LITERALS: usize = 3;

/// Fixed-size optimal parsing DP buffer (`LZ4_OPT_NUM + TRAILING_LITERALS` entries).
pub(super) type OptimalStateBuffer = [OptimalState; LZ4_OPT_NUM + TRAILING_LITERALS];

/// Allocate a zeroed optimal parsing DP buffer on the heap.
#[cold]
#[inline(never)]
pub(super) fn alloc_optimal_states() -> Box<OptimalStateBuffer> {
    vec![OptimalState::default(); LZ4_OPT_NUM + TRAILING_LITERALS]
        .into_boxed_slice()
        .try_into()
        .unwrap()
}

/// Run mask for literal/match length encoding
const RUN_MASK: i32 = 15;

/// Optimal parsing state for a single position.
/// Matches C's LZ4HC_optimal_t layout (4x i32 = 16 bytes).
/// Using i32 for match offset/length instead of u16 avoids costly widening conversions
/// on every access in the hot optimal-parsing loop (15-20% regression with u16).
/// The 4099-entry optimal-parsing buffer is ~64KB.
#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub(super) struct OptimalState {
    /// Best known encoded size (byte-cost model) to reach this position.
    path_cost: i32,
    /// Length of the literal run immediately before this state (optimal-parse bookkeeping).
    lit_len: i32,
    /// Copy offset for the sequence ending here; `0` means literal step.
    match_offset: i32,
    /// Match length for this step; `1` means a single literal byte.
    match_len: i32,
}

/// Calculate the cost in bytes of encoding literals
#[inline]
fn literals_price(lit_len: i32) -> i32 {
    if lit_len >= RUN_MASK {
        lit_len + 1 + (lit_len - RUN_MASK) / 255
    } else {
        lit_len
    }
}

/// Walk backward from `start_state_index` to reverse the optimal parse path, then emit
/// LZ4 sequences forward over `optimal_states[0..end_state_index)`.
/// `match_len == 1` means a single literal byte.
#[allow(clippy::too_many_arguments)]
#[inline]
fn reverse_and_encode_path(
    optimal_states: &mut OptimalStateBuffer,
    start_state_index: usize,
    mut match_length: i32,
    mut match_offset: i32,
    end_state_index: usize,
    input: &[u8],
    literal_start: &mut usize,
    cur: &mut usize,
    output: &mut impl Sink,
) {
    let mut optimal_state_index = start_state_index;
    loop {
        let state = &mut optimal_states[optimal_state_index];
        let next_match_length = core::mem::replace(&mut state.match_len, match_length);
        let next_match_offset = core::mem::replace(&mut state.match_offset, match_offset);
        match_length = next_match_length;
        match_offset = next_match_offset;
        if (next_match_length as usize) > optimal_state_index {
            break;
        }
        optimal_state_index -= next_match_length as usize;
    }

    let mut optimal_state_index = 0usize;
    while optimal_state_index < end_state_index {
        let match_length = optimal_states[optimal_state_index].match_len as usize;
        let match_offset = optimal_states[optimal_state_index].match_offset as u16;

        if match_length == 1 {
            *cur += 1;
            optimal_state_index += 1;
            continue;
        }

        encode_sequence(
            input,
            *literal_start,
            *cur - *literal_start,
            output,
            match_offset,
            match_length - MINMATCH,
        );

        *cur += match_length;
        *literal_start = *cur;
        optimal_state_index += match_length;
    }
}

#[inline]
fn fill_trailing_literal_states(
    optimal_states: &mut OptimalStateBuffer,
    last_match_state_index: usize,
) {
    let base_path_cost = optimal_states[last_match_state_index].path_cost;
    for (step, state) in optimal_states
        [last_match_state_index + 1..=last_match_state_index + TRAILING_LITERALS]
        .iter_mut()
        .enumerate()
    {
        let trailing_literal_length = (step + 1) as i32;
        *state = OptimalState {
            path_cost: base_path_cost + trailing_literal_length,
            lit_len: trailing_literal_length,
            match_offset: 0,
            match_len: 1,
        };
    }
}

#[inline]
fn should_skip_optimal_search(
    optimal_states: &OptimalStateBuffer,
    scan_offset: usize,
    full_optimal_update: bool,
) -> bool {
    if optimal_states[scan_offset + 1].path_cost > optimal_states[scan_offset].path_cost {
        return false;
    }
    !full_optimal_update
        || optimal_states[scan_offset + MINMATCH].path_cost
            < optimal_states[scan_offset].path_cost + 3
}

/// Cost added when extending a literal run to `lit_len` bytes.
#[inline]
fn literal_step_cost(lit_len: i32) -> i32 {
    if lit_len < RUN_MASK {
        1
    } else if lit_len == RUN_MASK || (lit_len - RUN_MASK) % 255 == 0 {
        2
    } else {
        1
    }
}

#[inline]
fn update_literal_states_before_match(optimal_states: &mut OptimalStateBuffer, scan_offset: usize) {
    let base = optimal_states[scan_offset];
    let mut lit_len = base.lit_len;
    let mut path_cost = base.path_cost;

    for state in &mut optimal_states[scan_offset + 1..scan_offset + MINMATCH] {
        lit_len += 1;
        path_cost += literal_step_cost(lit_len);
        if path_cost < state.path_cost {
            *state = OptimalState {
                path_cost,
                lit_len,
                match_offset: 0,
                match_len: 1,
            };
        }
    }
}

#[inline]
fn update_match_states_from_position(
    optimal_states: &mut OptimalStateBuffer,
    scan_offset: usize,
    new_match_length: usize,
    new_match_offset: u16,
    last_match_state_index: &mut usize,
) {
    let scan_state = optimal_states[scan_offset];
    let (literal_prefix_length, mut path_cost) = if scan_state.match_len == 1 {
        let literal_length = scan_state.lit_len;
        let previous_cost = if scan_offset > literal_length as usize {
            optimal_states[scan_offset - literal_length as usize].path_cost
        } else {
            0
        };
        (
            literal_length,
            previous_cost + 3 + literals_price(literal_length),
        )
    } else {
        (0, scan_state.path_cost + 3)
    };

    let max_initialized = *last_match_state_index + TRAILING_LITERALS;
    let end = scan_offset + new_match_length;
    let mut next_cost_bump = MINMATCH + RUN_MASK as usize;
    let mut updated_last = false;
    for (offset, state) in optimal_states[scan_offset + MINMATCH..=end]
        .iter_mut()
        .enumerate()
    {
        let match_length = MINMATCH + offset;
        if match_length == next_cost_bump {
            path_cost += 1;
            next_cost_bump += 255;
        }
        if scan_offset + match_length > max_initialized || path_cost <= state.path_cost {
            updated_last = true;
            *state = OptimalState {
                path_cost,
                lit_len: literal_prefix_length,
                match_offset: new_match_offset as i32,
                match_len: match_length as i32,
            };
        } else {
            updated_last = false;
        }
    }
    if updated_last && end > *last_match_state_index {
        *last_match_state_index = end;
    }
    if end >= *last_match_state_index {
        fill_trailing_literal_states(optimal_states, *last_match_state_index);
    }
}

/// Out-of-line match search for the inner optimal-parsing DP loop so `compress_opt_internal`
/// keeps only one inline copy (for the outer loop's fast-miss path) without spilling registers.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn find_optimal_dp_match<const USE_DICT: bool>(
    hash_table: &mut HashTableHCU32,
    input: &[u8],
    cur: usize,
    min_match_length: usize,
    ext_dict: &[u8],
    stream_offset: usize,
) -> Option<Match> {
    find_hash_chain_match::<USE_DICT, true, false, true>(
        hash_table,
        input,
        cur,
        cur,
        min_match_length,
        ext_dict,
        stream_offset,
    )
}

/// Internal optimal parsing compression implementation
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn compress_opt_internal<const USE_DICT: bool>(
    input: &[u8],
    input_pos: usize,
    output: &mut impl Sink,
    sufficient_match_len: usize,
    full_optimal_update: bool,
    hash_table: &mut HashTableHCU32,
    optimal_states: &mut OptimalStateBuffer,
    ext_dict: &[u8],
    stream_offset: usize,
) -> Result<usize, CompressError> {
    let output_start_pos = output.pos();

    if input.len() < input_pos.saturating_add(LZ4_MIN_LENGTH) {
        handle_last_literals(output, &input[input_pos..]);
        return Ok(output.pos() - output_start_pos);
    }

    let input_end = input.len();
    // Inclusive max main-loop `cur`: at least `MFLIMIT` bytes remain from `cur` to `input_end`.
    let end_pos_check = input_end - MFLIMIT;

    let mut literal_start = input_pos;
    let mut cur = input_pos;
    if cur == 0 && stream_offset == 0 {
        hash_table.insert_zero(input);
        cur = 1;
    }
    let sufficient_match_len = sufficient_match_len.min(LZ4_OPT_NUM - 1);

    'outer: while cur <= end_pos_check {
        let literal_length = (cur - literal_start) as i32;

        let Some(first_match) = find_hash_chain_match::<USE_DICT, true, false, true>(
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
        let first_match_length = first_match.length();
        let first_match_offset = first_match.offset.get();

        if first_match_length >= sufficient_match_len {
            encode_sequence(
                input,
                literal_start,
                cur - literal_start,
                output,
                first_match_offset,
                first_match_length - MINMATCH,
            );
            cur += first_match_length;
            literal_start = cur;
            continue;
        }

        let initial_literal_cost = literals_price(literal_length);
        let mut lit_len = literal_length;
        let mut lit_cost = initial_literal_cost;
        for state in &mut optimal_states[..MINMATCH] {
            *state = OptimalState {
                path_cost: lit_cost,
                lit_len,
                match_offset: 0,
                match_len: 1,
            };
            lit_len += 1;
            lit_cost += literal_step_cost(lit_len);
        }
        let mut first_match_cost = 3 + initial_literal_cost;
        let mut next_cost_bump = MINMATCH + RUN_MASK as usize;
        for (offset, state) in optimal_states[MINMATCH..=first_match_length]
            .iter_mut()
            .enumerate()
        {
            let match_length = MINMATCH + offset;
            if match_length == next_cost_bump {
                first_match_cost += 1;
                next_cost_bump += 255;
            }
            *state = OptimalState {
                path_cost: first_match_cost,
                lit_len: literal_length,
                match_offset: first_match_offset as i32,
                match_len: match_length as i32,
            };
        }

        let mut last_match_state_index = first_match_length;
        fill_trailing_literal_states(optimal_states, last_match_state_index);

        let mut scan_offset = 1usize;
        while scan_offset < last_match_state_index {
            let scan_pos = cur + scan_offset;
            if scan_pos > end_pos_check {
                break;
            }

            if should_skip_optimal_search(optimal_states, scan_offset, full_optimal_update) {
                scan_offset += 1;
                continue;
            }

            let minimum_match_length = if full_optimal_update {
                MINMATCH - 1
            } else {
                last_match_state_index - scan_offset
            };
            let Some(new_match) = find_optimal_dp_match::<USE_DICT>(
                hash_table,
                input,
                scan_pos,
                minimum_match_length,
                ext_dict,
                stream_offset,
            ) else {
                scan_offset += 1;
                continue;
            };
            let new_match_length = new_match.length();
            let new_match_offset = new_match.offset.get();

            if new_match_length >= sufficient_match_len
                || new_match_length + scan_offset >= LZ4_OPT_NUM
            {
                reverse_and_encode_path(
                    optimal_states,
                    scan_offset,
                    new_match_length as i32,
                    new_match_offset as i32,
                    scan_offset + 1,
                    input,
                    &mut literal_start,
                    &mut cur,
                    output,
                );
                continue 'outer;
            }

            update_literal_states_before_match(optimal_states, scan_offset);
            update_match_states_from_position(
                optimal_states,
                scan_offset,
                new_match_length,
                new_match_offset,
                &mut last_match_state_index,
            );
            scan_offset += 1;
        }

        let last_state = optimal_states[last_match_state_index];
        reverse_and_encode_path(
            optimal_states,
            last_match_state_index - last_state.match_len as usize,
            last_state.match_len,
            last_state.match_offset,
            last_match_state_index,
            input,
            &mut literal_start,
            &mut cur,
            output,
        );

        // No optimal-state reset needed (matches C behavior).
    }

    handle_last_literals(output, &input[literal_start..input_end]);
    Ok(output.pos() - output_start_pos)
}
