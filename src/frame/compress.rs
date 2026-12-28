use std::{
    fmt,
    hash::Hasher,
    io::{self, Write},
};
use twox_hash::XxHash32;

use crate::block::{
    compress::compress_internal,
    hashtable::{HashTable, HashTable4K},
};

use super::Error;
use super::{
    header::{BlockInfo, BlockMode, FrameInfo, BLOCK_INFO_SIZE, MAX_FRAME_INFO_SIZE},
    BlockSize,
};
use crate::block::WINDOW_SIZE;

const MAX_STREAM_OFFSET: usize = u32::MAX as usize / 2;

/// Minimum independent block size where clearing the 16 KiB hash table to run
/// `compress_internal::<_, false>` beats advancing `src_stream_offset` without clearing.
const INDEPENDENT_CLEAR_THRESHOLD: usize = 4 * 1024;

/// Where `compress_and_write_block` reads the next block from.
enum BlockInput<'a> {
    /// Read the block (and any linked prefix / `ext_dict`) from `self.src`.
    InternalBuffer,
    /// Read directly from the caller's `write()` slice (`buf[block_start..]`,
    /// using `buf[..block_start]` as linked prefix).
    CallerSlice { buf: &'a [u8], block_start: usize },
}

/// A writer for compressing a LZ4 stream.
///
/// This `FrameEncoder` wraps any other writer that implements `io::Write`.
/// Bytes written to this writer are compressed using the [LZ4 frame
/// format](https://github.com/lz4/lz4/blob/dev/doc/lz4_Frame_format.md).
///
/// Writes are buffered automatically, so there's no need to wrap the given
/// writer in a `std::io::BufWriter`.
///
/// To ensure a well formed stream the encoder must be finalized by calling
/// either the [`finish()`], [`try_finish()`], or [`auto_finish()`] methods.
///
/// [`finish()`]: Self::finish
/// [`try_finish()`]: Self::try_finish
/// [`auto_finish()`]: Self::auto_finish
///
/// # Example 1
/// Serializing json values into a compressed file.
///
/// ```no_run
/// let compressed_file = std::fs::File::create("datafile").unwrap();
/// let mut compressor = lz4_flex::frame::FrameEncoder::new(compressed_file);
/// serde_json::to_writer(&mut compressor, &serde_json::json!({ "an": "object" })).unwrap();
/// compressor.finish().unwrap();
/// ```
///
/// # Example 2
/// Serializing multiple json values into a compressed file using linked blocks.
///
/// ```no_run
/// let compressed_file = std::fs::File::create("datafile").unwrap();
/// let mut frame_info = lz4_flex::frame::FrameInfo::new();
/// frame_info.block_mode = lz4_flex::frame::BlockMode::Linked;
/// let mut compressor = lz4_flex::frame::FrameEncoder::with_frame_info(frame_info, compressed_file);
/// for i in 0..10u64 {
///     serde_json::to_writer(&mut compressor, &serde_json::json!({ "i": i })).unwrap();
/// }
/// compressor.finish().unwrap();
/// ```
pub struct FrameEncoder<W: io::Write> {
    /// Our buffer of uncompressed bytes.
    src: Vec<u8>,
    /// Index into src: starting point of bytes not yet compressed
    src_start: usize,
    /// Index into src: end point of bytes not not yet compressed
    src_end: usize,
    /// Index into src: starting point of external dictionary (applicable in Linked block mode)
    ext_dict_offset: usize,
    /// Length of external dictionary
    ext_dict_len: usize,
    /// Counter of bytes already compressed to the compression_table
    /// _Not_ the same as `content_len` as this is reset every to 2GB.
    src_stream_offset: usize,
    /// Encoder table
    compression_table: HashTable4K,
    /// The underlying writer.
    w: W,
    /// Xxhash32 used when content checksum is enabled.
    content_hasher: XxHash32,
    /// Number of bytes compressed
    content_len: u64,
    /// The compressed bytes buffer. Bytes are compressed from src (usually)
    /// to dst before being written to w.
    dst: Vec<u8>,
    /// Whether we have an open frame in the output.
    is_frame_open: bool,
    /// Whether we have an frame closed in the output.
    data_to_frame_written: bool,
    /// The frame information to be used in this encoder.
    frame_info: FrameInfo,
}

impl<W: io::Write> FrameEncoder<W> {
    /// Returns a wrapper around `self` that will finish the stream on drop.
    ///
    /// # Note
    /// Errors on drop get silently ignored. If you want to handle errors then use [`finish()`] or
    /// [`try_finish()`] instead.
    ///
    /// [`finish()`]: Self::finish
    /// [`try_finish()`]: Self::try_finish
    pub fn auto_finish(self) -> AutoFinishEncoder<W> {
        AutoFinishEncoder {
            encoder: Some(self),
        }
    }

    /// Creates a new Encoder with the specified FrameInfo.
    pub fn with_frame_info(frame_info: FrameInfo, wtr: W) -> Self {
        FrameEncoder {
            src: Vec::new(),
            w: wtr,
            // 16 KB hash table for matches, same as the reference implementation.
            compression_table: HashTable4K::new(),
            content_hasher: XxHash32::with_seed(0),
            content_len: 0,
            dst: Vec::new(),
            is_frame_open: false,
            data_to_frame_written: false,
            frame_info,
            src_start: 0,
            src_end: 0,
            ext_dict_offset: 0,
            ext_dict_len: 0,
            src_stream_offset: 0,
        }
    }

    /// Creates a new Encoder with the default settings.
    pub fn new(wtr: W) -> Self {
        Self::with_frame_info(Default::default(), wtr)
    }

    /// The frame information used by this Encoder.
    pub fn frame_info(&mut self) -> &FrameInfo {
        &self.frame_info
    }

    /// Consumes this encoder, flushing internal buffer and writing stream terminator.
    pub fn finish(mut self) -> Result<W, Error> {
        self.try_finish()?;
        Ok(self.w)
    }

    /// Attempt to finish this output stream, flushing internal buffer and writing stream
    /// terminator.
    pub fn try_finish(&mut self) -> Result<(), Error> {
        if !self.is_frame_open {
            if self.src_start != self.src_end {
                // Single-block frame: total size is known before emitting the header.
                self.write_header(Some((self.src_end - self.src_start) as u64))?;
            } else if !self.data_to_frame_written {
                // Empty input special case
                // https://github.com/ouch-org/ouch/pull/163#discussion_r1108965151
                self.prepare_frame(0);
                self.write_header(None)?;
            }
        }
        match self.flush() {
            Ok(()) => {
                // Already finished: do not write a second EndMark.
                if self.is_frame_open {
                    self.end_frame()?;
                    self.data_to_frame_written = true;
                }
                Ok(())
            }
            Err(err) => Err(err.into()),
        }
    }

    /// Returns the underlying writer _without_ flushing the stream.
    /// This may leave the output in an unfinished state.
    pub fn into_inner(self) -> W {
        self.w
    }

    /// Gets a reference to the underlying writer in this encoder.
    pub fn get_ref(&self) -> &W {
        &self.w
    }

    /// Gets a reference to the underlying writer in this encoder.
    ///
    /// Note that mutating the output/input state of the stream may corrupt
    /// this encoder, so care must be taken when using this method.
    pub fn get_mut(&mut self) -> &mut W {
        &mut self.w
    }

    /// Closes the frame by writing the end marker.
    fn end_frame(&mut self) -> Result<(), Error> {
        debug_assert!(self.is_frame_open);
        self.is_frame_open = false;
        if let Some(expected) = self.frame_info.content_size {
            if expected != self.content_len {
                return Err(Error::ContentLengthError {
                    expected,
                    actual: self.content_len,
                });
            }
        }

        let mut block_info_buffer = [0u8; BLOCK_INFO_SIZE];
        BlockInfo::EndMark.write(&mut block_info_buffer[..])?;
        self.w.write_all(&block_info_buffer[..])?;
        if self.frame_info.content_checksum {
            let content_checksum = self.content_hasher.finish() as u32;
            self.w.write_all(&content_checksum.to_le_bytes())?;
        }

        Ok(())
    }

    /// Sets up block size and resets per-frame state before buffering a new frame.
    fn prepare_frame(&mut self, buf_len: usize) {
        if self.frame_info.block_size == BlockSize::Auto {
            self.frame_info.block_size = BlockSize::from_buf_length(buf_len);
        }
        if self.content_len != 0 {
            // This is the second or later frame for this Encoder,
            // reset compressor state for the new frame.
            self.content_len = 0;
            self.src_stream_offset = 0;
            self.src.clear();
            self.src_start = 0;
            self.src_end = 0;
            self.ext_dict_len = 0;
            self.content_hasher = XxHash32::with_seed(0);
            self.compression_table.clear();
        }
    }

    /// Writes the frame header and marks the frame open.
    fn write_header(&mut self, content_size: Option<u64>) -> io::Result<()> {
        let mut header_info = self.frame_info.clone();
        header_info.content_size = header_info.content_size.or(content_size);
        let mut frame_info_buffer = [0u8; MAX_FRAME_INFO_SIZE];
        let size = header_info.write(&mut frame_info_buffer)?;
        self.w.write_all(&frame_info_buffer[..size])?;
        self.is_frame_open = true;
        Ok(())
    }

    /// Consumes the src contents between src_start and src_end,
    /// which shouldn't exceed the max block size.
    fn write_block(&mut self) -> io::Result<()> {
        let max_block_size = self.frame_info.block_size.get_size();
        debug_assert!(self.src_end - self.src_start <= max_block_size);

        // Reposition the compression table if we're anywhere near an overflowing hazard
        if self.frame_info.block_mode == BlockMode::Linked
            && self
                .src_stream_offset
                .saturating_add(self.src_end)
                .saturating_add(self.ext_dict_len)
                >= MAX_STREAM_OFFSET
        {
            self.compression_table
                .reposition((self.src_stream_offset - self.ext_dict_len) as _);
            self.src_stream_offset = self.ext_dict_len;
        }

        self.compress_and_write_block(BlockInput::InternalBuffer)?;

        // Buffer and offsets maintenance
        self.src_start = self.src_end;
        debug_assert_eq!(self.src_start, self.src_end);
        if self.frame_info.block_mode == BlockMode::Linked {
            // In linked mode we consume the input (bumping src_start) but leave the
            // beginning of src to be used as a prefix in subsequent blocks.
            // That is at least until we have at least `max_block_size + WINDOW_SIZE`
            // bytes in src, then we setup an ext_dict with the last WINDOW_SIZE bytes
            // and the input goes to the beginning of src again.
            if self.src_start >= max_block_size + WINDOW_SIZE {
                // The ext_dict will become the last WINDOW_SIZE bytes
                self.ext_dict_offset = self.src_end - WINDOW_SIZE;
                self.ext_dict_len = WINDOW_SIZE;
                // Input goes in the beginning of the buffer again.
                self.src_stream_offset += self.src_end;
                self.src_start = 0;
                self.src_end = 0;
            } else if self.src_start + self.ext_dict_len > WINDOW_SIZE {
                // There's more than WINDOW_SIZE bytes of lookback adding the prefix and ext_dict.
                // Since we have a limited buffer we must shrink ext_dict in favor of the prefix,
                // so that we can fit up to max_block_size bytes between dst_start and ext_dict
                // start.
                let delta = self
                    .ext_dict_len
                    .min(self.src_start + self.ext_dict_len - WINDOW_SIZE);
                self.ext_dict_offset += delta;
                self.ext_dict_len -= delta;
                debug_assert!(self.src_start + self.ext_dict_len >= WINDOW_SIZE)
            }
            debug_assert!(
                self.ext_dict_len == 0 || self.src_start + max_block_size <= self.ext_dict_offset
            );
        } else {
            debug_assert_eq!(self.ext_dict_len, 0);
            self.src_start = 0;
            self.src_end = 0;
        }
        debug_assert!(self.src_start <= self.src_end);
        Ok(())
    }

    fn compress_and_write_block(&mut self, block_input: BlockInput<'_>) -> io::Result<()> {
        if !self.is_frame_open {
            self.write_header(None)?;
        }
        let (input, input_pos, ext_dict) = match block_input {
            BlockInput::CallerSlice { buf, block_start } => (buf, block_start, &[][..]),
            BlockInput::InternalBuffer => {
                let ext_dict = if self.ext_dict_len != 0 {
                    debug_assert_eq!(self.frame_info.block_mode, BlockMode::Linked);
                    &self.src[self.ext_dict_offset..self.ext_dict_offset + self.ext_dict_len]
                } else {
                    b""
                };
                (&self.src[..self.src_end], self.src_start, ext_dict)
            }
        };
        let src = &input[input_pos..];
        let dst_required_size = crate::block::compress::get_maximum_output_size(src.len());
        if self.dst.len() < dst_required_size {
            self.dst.resize(dst_required_size, 0);
        }

        let compress_result = if self.frame_info.block_mode == BlockMode::Independent {
            if self.src_stream_offset != 0
                && (src.len() >= INDEPENDENT_CLEAR_THRESHOLD
                    || self.src_stream_offset + src.len() >= MAX_STREAM_OFFSET)
            {
                self.compression_table.clear();
                self.src_stream_offset = 0;
            }
            let result = if self.src_stream_offset == 0 {
                compress_internal::<_, false>(
                    src,
                    0,
                    &mut self.dst,
                    &mut self.compression_table,
                    b"",
                    0,
                )
            } else {
                compress_internal::<_, true>(
                    src,
                    0,
                    &mut self.dst,
                    &mut self.compression_table,
                    b"",
                    self.src_stream_offset,
                )
            };
            self.src_stream_offset += src.len();
            result
        } else if ext_dict.is_empty() && self.src_stream_offset == 0 {
            compress_internal::<_, false>(
                input,
                input_pos,
                &mut self.dst,
                &mut self.compression_table,
                b"",
                0,
            )
        } else {
            compress_internal::<_, true>(
                input,
                input_pos,
                &mut self.dst,
                &mut self.compression_table,
                ext_dict,
                self.src_stream_offset,
            )
        };

        let (block_info, block_data) = match compress_result.map_err(Error::CompressionError)? {
            comp_len if comp_len < src.len() => {
                (BlockInfo::Compressed(comp_len as _), &self.dst[..comp_len])
            }
            _ => (BlockInfo::Uncompressed(src.len() as _), src),
        };

        // Write the (un)compressed block to the writer and the block checksum (if applicable).
        let mut block_info_buffer = [0u8; BLOCK_INFO_SIZE];
        block_info.write(&mut block_info_buffer[..])?;
        self.w.write_all(&block_info_buffer[..])?;
        self.w.write_all(block_data)?;
        if self.frame_info.block_checksums {
            let block_checksum = XxHash32::oneshot(0, block_data);
            self.w.write_all(&block_checksum.to_le_bytes())?;
        }

        // Content checksum, if applicable
        if self.frame_info.content_checksum {
            self.content_hasher.write(src);
        }
        self.content_len += src.len() as u64;
        Ok(())
    }
}

impl<W: io::Write> io::Write for FrameEncoder<W> {
    fn write(&mut self, mut buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if !self.is_frame_open && self.src_start == self.src_end {
            self.prepare_frame(buf.len());
        }
        let buf_len = buf.len();
        let max_block_size = self.frame_info.block_size.get_size();

        // Compress full blocks directly from the caller's slice when the internal buffer is empty.
        if self.src_start == self.src_end && buf.len() > max_block_size {
            if self.frame_info.block_mode == BlockMode::Independent {
                while buf.len() > max_block_size {
                    self.compress_and_write_block(BlockInput::CallerSlice {
                        buf: &buf[..max_block_size],
                        block_start: 0,
                    })?;
                    buf = &buf[max_block_size..];
                }
            } else if self.src_end == 0 && self.ext_dict_len == 0 && self.src_stream_offset == 0 {
                let stream_limit = MAX_STREAM_OFFSET - max_block_size - WINDOW_SIZE;
                let mut written = 0;
                while buf.len() - written > max_block_size && written < stream_limit {
                    self.compress_and_write_block(BlockInput::CallerSlice {
                        buf: &buf[..written + max_block_size],
                        block_start: written,
                    })?;
                    written += max_block_size;
                }
                if written > 0 {
                    // Retain the last WINDOW_SIZE bytes as prefix plus the remaining tail
                    // in one allocation so self.src does not reallocate.
                    let prefix_len = written.min(WINDOW_SIZE);
                    let tail_len = (buf.len() - written).min(max_block_size);
                    self.src.clear();
                    self.src
                        .extend_from_slice(&buf[written - prefix_len..written + tail_len]);
                    self.src_start = prefix_len;
                    self.src_end = prefix_len + tail_len;
                    self.src_stream_offset = written - prefix_len;
                    buf = &buf[written + tail_len..];
                }
            }
        }

        while !buf.is_empty() {
            let src_filled = self.src_end - self.src_start;
            let max_fill_len = max_block_size - src_filled;
            if max_fill_len == 0 {
                // make space by writing next block
                self.write_block()?;
                debug_assert_eq!(self.src_end, self.src_start);
                continue;
            }

            let fill_len = max_fill_len.min(buf.len());
            vec_copy_overwriting(&mut self.src, self.src_end, &buf[..fill_len]);
            buf = &buf[fill_len..];
            self.src_end += fill_len;
        }
        Ok(buf_len)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.src_start != self.src_end {
            self.write_block()?;
        }
        Ok(())
    }
}

/// A wrapper around an [`FrameEncoder<W>`] that finishes the stream on drop.
///
/// This can be created by the [`auto_finish()`] method on the [`FrameEncoder<W>`].
///
/// # Note
/// Errors on drop get silently ignored. If you want to handle errors then use [`finish()`] or
/// [`try_finish()`] instead.
///
/// [`finish()`]: FrameEncoder::finish
/// [`try_finish()`]: FrameEncoder::try_finish
/// [`auto_finish()`]: FrameEncoder::auto_finish
pub struct AutoFinishEncoder<W: Write> {
    // We wrap this in an option to take it during drop.
    encoder: Option<FrameEncoder<W>>,
}

impl<W: fmt::Debug + Write> fmt::Debug for AutoFinishEncoder<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AutoFinishEncoder")
            .field("encoder", &self.encoder)
            .finish()
    }
}

impl<W: io::Write> Drop for AutoFinishEncoder<W> {
    fn drop(&mut self) {
        if let Some(mut encoder) = self.encoder.take() {
            let _ = encoder.try_finish();
        }
    }
}

impl<W: Write> Write for AutoFinishEncoder<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.encoder.as_mut().unwrap().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.encoder.as_mut().unwrap().flush()
    }
}

impl<W: fmt::Debug + io::Write> fmt::Debug for FrameEncoder<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameEncoder")
            .field("w", &self.w)
            .field("frame_info", &self.frame_info)
            .field("is_frame_open", &self.is_frame_open)
            .field("content_hasher", &self.content_hasher)
            .field("content_len", &self.content_len)
            .field("compression_table", &"{ ... }")
            .field("data_to_frame_written", &self.data_to_frame_written)
            .field("dst", &"[...]")
            .field("src", &"[...]")
            .field("src_start", &self.src_start)
            .field("src_end", &self.src_end)
            .field("ext_dict_offset", &self.ext_dict_offset)
            .field("ext_dict_len", &self.ext_dict_len)
            .field("src_stream_offset", &self.src_stream_offset)
            .finish()
    }
}

/// Copy `src` into `target` starting from the `start` index, overwriting existing data if any.
#[inline]
fn vec_copy_overwriting(target: &mut Vec<u8>, target_start: usize, src: &[u8]) {
    // By combining overwriting (copy_from_slice) and extending (extend_from_slice)
    // we can fill the ring buffer without initializing it (eg. filling with 0).
    let overwrite_len = (target.len() - target_start).min(src.len());
    target[target_start..target_start + overwrite_len].copy_from_slice(&src[..overwrite_len]);
    target.extend_from_slice(&src[overwrite_len..]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn patterned_bytes(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| seed.wrapping_add(((i / 16) ^ (i.wrapping_mul(31) >> 3)) as u8))
            .collect()
    }

    fn assert_frame_roundtrip(compressed: &[u8], expected: &[u8]) {
        let mut decoder = crate::frame::FrameDecoder::new(compressed);
        let mut decoded = Vec::new();
        decoder.read_to_end(&mut decoded).unwrap();
        assert_eq!(decoded, expected);

        let mut decoded_ref = Vec::new();
        lzzzz::lz4f::decompress_to_vec(compressed, &mut decoded_ref).unwrap();
        assert_eq!(decoded_ref, expected);
    }

    #[test]
    fn linked_reposition_bounds_total_span_for_32bit_isize_max() {
        let frame_info = FrameInfo::new()
            .block_mode(BlockMode::Linked)
            .block_size(BlockSize::Max64KB)
            .content_checksum(true);
        let mut enc = FrameEncoder::with_frame_info(frame_info, Vec::new());
        let mut expected = Vec::new();

        let block1 = patterned_bytes(65_536, 0x11);
        enc.write_all(&block1).unwrap();
        enc.flush().unwrap();
        expected.extend_from_slice(&block1);
        assert_eq!(enc.src_start, 65_536);

        let block2 = patterned_bytes(32_768, 0x22);
        enc.write_all(&block2).unwrap();
        enc.flush().unwrap();
        expected.extend_from_slice(&block2);
        assert_eq!(enc.src_start, 98_304);
        assert_eq!(enc.ext_dict_len, 0);

        let block3 = patterned_bytes(65_536, 0x33);
        enc.write_all(&block3).unwrap();
        expected.extend_from_slice(&block3);
        assert_eq!(enc.src_end, 163_840);

        // One byte below the old trigger (`max_block_size + WINDOW_SIZE`), yet the full
        // buffer span exceeds MAX_STREAM_OFFSET (32-bit isize::MAX).
        enc.src_stream_offset = MAX_STREAM_OFFSET - 65_536 - WINDOW_SIZE - 1;
        enc.compression_table.clear();
        assert!(enc.src_stream_offset + enc.src_end > MAX_STREAM_OFFSET);

        enc.flush().unwrap();
        assert!(enc.src_stream_offset <= MAX_STREAM_OFFSET);
        assert_eq!(enc.src_stream_offset, 163_840);

        // Reference earlier patterns to confirm linked-mode compression remains valid.
        let mut block4 = block3[..8_192].to_vec();
        block4.extend_from_slice(&block2[..8_192]);
        enc.write_all(&block4).unwrap();
        expected.extend_from_slice(&block4);

        let compressed = enc.finish().unwrap();
        assert_frame_roundtrip(&compressed, &expected);
    }

    #[test]
    fn linked_reposition_with_ext_dict_near_max_stream_offset() {
        let cases = [
            // Two 64 KiB flushes: ext_dict_len == WINDOW_SIZE, src_start == 0, src_end == 65_536.
            (0usize, 65_536usize, 65_536usize),
            // Extra 16 KiB flush: src_start == 16_384, ext_dict_len == 49_152, src_end == 81_920.
            (16_384, 49_152, 81_920),
            // Extra 40_000-byte flush: src_start == 40_000, ext_dict_len == 25_536, src_end == 105_536.
            (40_000, 25_536, 105_536),
        ];

        for (prior_flush_len, expected_ext_dict_len, expected_src_end) in cases {
            let frame_info = FrameInfo::new()
                .block_mode(BlockMode::Linked)
                .block_size(BlockSize::Max64KB)
                .content_checksum(true);
            let mut enc = FrameEncoder::with_frame_info(frame_info, Vec::new());
            let mut expected = Vec::new();

            let block1 = patterned_bytes(65_536, 0x44);
            enc.write_all(&block1).unwrap();
            enc.flush().unwrap();
            expected.extend_from_slice(&block1);

            let block2 = patterned_bytes(65_536, 0x55);
            enc.write_all(&block2).unwrap();
            enc.flush().unwrap();
            expected.extend_from_slice(&block2);
            assert_eq!(enc.ext_dict_len, WINDOW_SIZE);
            assert_eq!(enc.src_start, 0);
            assert_eq!(enc.src_end, 0);

            if prior_flush_len > 0 {
                let prior = patterned_bytes(prior_flush_len, 0x66);
                enc.write_all(&prior).unwrap();
                enc.flush().unwrap();
                expected.extend_from_slice(&prior);
            }
            assert_eq!(enc.src_start, prior_flush_len);
            assert_eq!(enc.ext_dict_len, expected_ext_dict_len);

            let block3 = patterned_bytes(65_536, 0x77);
            enc.write_all(&block3).unwrap();
            expected.extend_from_slice(&block3);
            assert_eq!(enc.src_end, expected_src_end);
            assert_eq!(enc.src_end + enc.ext_dict_len, 65_536 + WINDOW_SIZE);

            enc.src_stream_offset = MAX_STREAM_OFFSET - enc.src_end - enc.ext_dict_len;
            assert_eq!(
                enc.src_stream_offset + enc.src_end + enc.ext_dict_len,
                MAX_STREAM_OFFSET
            );

            enc.flush().unwrap();
            assert_eq!(enc.src_stream_offset, expected_ext_dict_len);
            assert!(enc.src_stream_offset < MAX_STREAM_OFFSET);

            let mut block4 = block3[..8_192].to_vec();
            block4.extend_from_slice(&block2[block2.len() - 8_192..]);
            enc.write_all(&block4).unwrap();
            expected.extend_from_slice(&block4);

            let compressed = enc.finish().unwrap();
            assert_frame_roundtrip(&compressed, &expected);
        }
    }
}
