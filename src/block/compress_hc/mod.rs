//! High compression algorithm implementation.
//!
//! This module implements the LZ4 high compression algorithm using separate
//! implementations for the two-hash-tables, hash-chain, and optimal parsing strategies.
//!
//! It includes three compression strategies:
//! - `compress_hc`: The shared public entry point
//! - `TwoHashTables`: Explicit two-hash-table compression for levels 0-2
//! - `HashChain` / `Optimal`: Deeper HC parsing for levels 3-12

use crate::block::CompressError;
#[cfg(not(feature = "safe-encode"))]
use crate::sink::PtrSink;
use crate::sink::Sink;
#[cfg(feature = "safe-encode")]
use crate::sink::SliceSink;
use alloc::boxed::Box;
#[allow(unused_imports)]
use alloc::vec;
use alloc::vec::Vec;

mod hash_chain;
mod optimal;
#[cfg(test)]
mod tests;
mod two_hashtables;

use hash_chain::{compress_hash_chain_internal, HashTableHCU32};
use optimal::{alloc_optimal_states, compress_opt_internal, OptimalStateBuffer};
use two_hashtables::{compress_two_hash_tables_internal, TwoHashTables};

const MAX_DISTANCE_HC: usize = 1 << 16;

#[derive(Clone, Copy)]
enum Strategy {
    TwoHashTables,
    HashChain {
        max_attempts: usize,
    },
    Optimal {
        max_attempts: usize,
        sufficient_match_len: usize,
        full_optimal_update: bool,
    },
}

#[inline]
const fn strategy_for_level(level: u8) -> Strategy {
    match level {
        // The C reference (v1.10.0+) remaps level 0 to 9 (default) and only
        // exposes level 2 as the lz4mid entry point (LZ4HC_CLEVEL_MIN = 2).
        // We treat 0–2 uniformly as TwoHashTables for a simpler "0 = fastest" mapping.
        0..=2 => Strategy::TwoHashTables,
        3..=9 => Strategy::HashChain {
            max_attempts: 1usize << (level - 1),
        },
        10 => Strategy::Optimal {
            max_attempts: 96,
            sufficient_match_len: 64,
            full_optimal_update: false,
        },
        11 => Strategy::Optimal {
            max_attempts: 512,
            sufficient_match_len: 128,
            full_optimal_update: false,
        },
        _ => Strategy::Optimal {
            max_attempts: 16384,
            sufficient_match_len: optimal::LZ4_OPT_NUM,
            full_optimal_update: true,
        },
    }
}

/// A reusable compression table for the HC algorithm that avoids re-allocating
/// internal hash tables on every call.
///
/// This is useful when compressing many inputs in a loop (e.g. frame blocks).
/// Create one table and pass it to [`compress_hc_with_table`] repeatedly.
///
/// The table automatically selects the right internal variant (two-hash-tables vs HC)
/// based on the compression level, upgrading transparently when needed.
///
/// # Example
/// ```
/// use lz4_flex::block::{compress_hc_to_vec_with_table, CompressTableHC};
///
/// let mut table = CompressTableHC::new();
/// for input in [b"block one".as_slice(), b"block two".as_slice()] {
///     let compressed = compress_hc_to_vec_with_table(input, 9, &mut table);
/// }
/// ```
pub struct CompressTableHC {
    inner: CompressTableHCInner,
    optimal_states: Option<Box<OptimalStateBuffer>>,
}

enum CompressTableHCInner {
    Empty,
    TwoHashTables(TwoHashTables),
    HC(HashTableHCU32),
}

impl Default for CompressTableHC {
    fn default() -> Self {
        Self::new()
    }
}

impl CompressTableHC {
    /// Create a new table. The internal variant is lazily chosen on first use.
    pub fn new() -> Self {
        CompressTableHC {
            inner: CompressTableHCInner::Empty,
            optimal_states: None,
        }
    }

    fn two_hash_tables(
        &mut self,
        input_len: usize,
        stream_offset: usize,
        linked: bool,
    ) -> (&mut TwoHashTables, usize) {
        if !matches!(self.inner, CompressTableHCInner::TwoHashTables(_)) {
            self.inner = CompressTableHCInner::TwoHashTables(TwoHashTables::new());
        }
        let CompressTableHCInner::TwoHashTables(two_hash_tables) = &mut self.inner else {
            unreachable!()
        };
        let effective_offset = if linked {
            stream_offset
        } else {
            two_hash_tables.reset(input_len)
        };
        (two_hash_tables, effective_offset)
    }

    fn hc(
        &mut self,
        max_attempts: usize,
        input_len: usize,
        #[allow(unused_variables)] input_pos: usize,
        #[allow(unused_variables)] stream_offset: usize,
        #[allow(unused_variables)] linked: bool,
    ) -> (
        &mut HashTableHCU32,
        &mut Option<Box<OptimalStateBuffer>>,
        usize,
    ) {
        if !matches!(self.inner, CompressTableHCInner::HC(_)) {
            self.inner = CompressTableHCInner::HC(HashTableHCU32::new());
        }
        let CompressTableHCInner::HC(hash_table) = &mut self.inner else {
            unreachable!()
        };
        #[cfg(feature = "frame")]
        let effective_offset = if linked {
            hash_table.prepare_linked_block(max_attempts, input_pos + stream_offset);
            stream_offset
        } else {
            hash_table.reset(max_attempts, input_len)
        };
        #[cfg(not(feature = "frame"))]
        let effective_offset = hash_table.reset(max_attempts, input_len);
        (hash_table, &mut self.optimal_states, effective_offset)
    }

    /// Subtract `delta` from all stored positions to prevent overflow.
    #[cfg(feature = "frame")]
    pub(crate) fn reposition(&mut self, delta: usize) {
        match &mut self.inner {
            CompressTableHCInner::HC(hash_table) => hash_table.reposition(delta),
            CompressTableHCInner::TwoHashTables(two_hash_tables) => {
                two_hash_tables.reposition(delta)
            }
            CompressTableHCInner::Empty => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn compress_hc_dispatch<const USE_DICT: bool>(
    input: &[u8],
    input_pos: usize,
    output: &mut impl Sink,
    level: u8,
    table: &mut CompressTableHC,
    ext_dict: &[u8],
    stream_offset: usize,
    linked: bool,
) -> Result<usize, CompressError> {
    match strategy_for_level(level) {
        Strategy::TwoHashTables => {
            let (two_hash_tables, effective_offset) =
                table.two_hash_tables(input.len(), stream_offset, linked);
            compress_two_hash_tables_internal::<USE_DICT>(
                input,
                input_pos,
                output,
                two_hash_tables,
                ext_dict,
                effective_offset,
            )
        }
        Strategy::HashChain { max_attempts } => {
            let (hash_table, _, effective_offset) =
                table.hc(max_attempts, input.len(), input_pos, stream_offset, linked);
            compress_hash_chain_internal::<USE_DICT>(
                input,
                input_pos,
                output,
                hash_table,
                ext_dict,
                effective_offset,
            )
        }
        Strategy::Optimal {
            max_attempts,
            sufficient_match_len,
            full_optimal_update,
        } => {
            let (hash_table, optimal_states, effective_offset) =
                table.hc(max_attempts, input.len(), input_pos, stream_offset, linked);
            let optimal_states = optimal_states.get_or_insert_with(alloc_optimal_states);
            compress_opt_internal::<USE_DICT>(
                input,
                input_pos,
                output,
                sufficient_match_len,
                full_optimal_update,
                hash_table,
                optimal_states,
                ext_dict,
                effective_offset,
            )
        }
    }
}

/// Compress input data using the LZ4 high compression algorithm.
///
/// Allocates a fresh internal table on every call. For repeated compression
/// (e.g. compressing many blocks in a loop), prefer [`compress_hc_with_table`]
/// with a reusable [`CompressTableHC`] to avoid repeated allocation.
///
/// # Compression levels
/// - **Levels 1-2**: two-hash-tables algorithm
/// - **Levels 3-9**: HC hash chain algorithm with increasing search depth
/// - **Levels 10-12**: Optimal parsing (dynamic programming) for maximum compression
///
/// # Example
/// ```ignore
/// use lz4_flex::block::compress_hc;
/// let input = b"Hello, this is some data to compress!";
/// let mut output = vec![0u8; input.len() * 2];
/// let size = compress_hc(input, &mut output, 9).unwrap(); // HC algorithm
/// let size = compress_hc(input, &mut output, 12).unwrap(); // Optimal algorithm
/// ```
pub fn compress_hc(
    input: &[u8],
    output: &mut impl Sink,
    level: u8,
) -> Result<usize, CompressError> {
    compress_hc_with_table(input, output, level, &mut CompressTableHC::new())
}

/// Compress input data using the LZ4 high compression algorithm, reusing a
/// [`CompressTableHC`] to avoid re-allocating internal hash tables.
///
/// The table is automatically reset before each call. If the level changes
/// between calls (e.g. two-hash-tables vs HC), the table is transparently upgraded.
///
/// See [`compress_hc`] for compression level details.
///
/// # Example
/// ```ignore
/// use lz4_flex::block::{compress_hc_with_table, get_maximum_output_size, CompressTableHC};
///
/// let mut table = CompressTableHC::new();
/// let input = b"Hello, this is some data to compress with HC!";
/// let mut output = vec![0u8; get_maximum_output_size(input.len())];
/// let n = compress_hc_with_table(input, &mut output, 9, &mut table).unwrap();
/// ```
pub fn compress_hc_with_table(
    input: &[u8],
    output: &mut impl Sink,
    level: u8,
    table: &mut CompressTableHC,
) -> Result<usize, CompressError> {
    compress_hc_dispatch::<false>(input, 0, output, level, table, &[], 0, false)
}

/// Compress with HC using linked-block mode. Called by the frame encoder.
/// `input` includes the prefix at `[0..input_pos]`, current block at `[input_pos..]`.
#[cfg(feature = "frame")]
pub(crate) fn compress_hc_linked(
    input: &[u8],
    input_pos: usize,
    output: &mut impl Sink,
    level: u8,
    table: &mut CompressTableHC,
    ext_dict: &[u8],
    stream_offset: usize,
) -> Result<usize, CompressError> {
    if ext_dict.is_empty() && (stream_offset & (MAX_DISTANCE_HC - 1)) == 0 {
        compress_hc_dispatch::<false>(
            input,
            input_pos,
            output,
            level,
            table,
            ext_dict,
            stream_offset,
            true,
        )
    } else {
        compress_hc_dispatch::<true>(
            input,
            input_pos,
            output,
            level,
            table,
            ext_dict,
            stream_offset,
            true,
        )
    }
}

/// Compress input data using the LZ4 high compression algorithm, returning a Vec.
///
/// This is a convenience function that allocates the output buffer internally.
/// See [`compress_hc`] for details on the compression algorithm and levels.
///
/// # Arguments
/// * `input` - The input data to compress
/// * `level` - Compression level (1-12), higher means better compression but slower
///
/// # Returns
/// A Vec containing the compressed data
///
/// # Example
/// ```
/// use lz4_flex::block::compress_hc_to_vec;
/// let input = b"Hello, this is some data to compress!";
/// let compressed = compress_hc_to_vec(input, 9); // HC algorithm
/// let compressed = compress_hc_to_vec(input, 12); // Optimal algorithm
/// ```
pub fn compress_hc_to_vec(input: &[u8], level: u8) -> Vec<u8> {
    compress_hc_to_vec_with_table(input, level, &mut CompressTableHC::new())
}

/// Compress input data using the LZ4 high compression algorithm, returning a Vec
/// and reusing a [`CompressTableHC`].
///
/// This is the reusable-table variant of [`compress_hc_to_vec`]. See
/// [`compress_hc_with_table`] for details on table reuse.
///
/// # Example
/// ```
/// use lz4_flex::block::{compress_hc_to_vec_with_table, CompressTableHC};
///
/// let mut table = CompressTableHC::new();
/// let compressed = compress_hc_to_vec_with_table(b"data to compress", 9, &mut table);
/// ```
pub fn compress_hc_to_vec_with_table(
    input: &[u8],
    level: u8,
    table: &mut CompressTableHC,
) -> Vec<u8> {
    let max_size = crate::block::compress::get_maximum_output_size(input.len());
    #[cfg(feature = "safe-encode")]
    {
        let mut output = vec![0u8; max_size];
        let mut sink = SliceSink::new(&mut output, 0);
        let compressed_size = compress_hc_with_table(input, &mut sink, level, table).unwrap();
        output.truncate(compressed_size);
        output
    }
    #[cfg(not(feature = "safe-encode"))]
    {
        let mut output = Vec::with_capacity(max_size);
        let compressed_size =
            compress_hc_with_table(input, &mut PtrSink::from_vec(&mut output, 0), level, table)
                .unwrap();
        unsafe {
            output.set_len(compressed_size);
        }
        output.shrink_to_fit();
        output
    }
}
