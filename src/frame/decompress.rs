use std::{
    fmt,
    hash::Hasher,
    io::{self, BufRead, ErrorKind},
    mem::size_of,
};
use twox_hash::XxHash32;

use super::header::{
    BlockInfo, BlockMode, FrameInfo, LZ4F_LEGACY_MAGIC_NUMBER, MAGIC_NUMBER_SIZE,
    MAX_FRAME_INFO_SIZE, MIN_FRAME_INFO_SIZE,
};
use super::Error;
use crate::block::{decompress::decompress_internal, WINDOW_SIZE};

/// A reader for decompressing the LZ4 frame format
///
/// This Decoder wraps any other reader that implements `io::Read`.
/// Bytes read will be decompressed according to the [LZ4 frame format](
/// https://github.com/lz4/lz4/blob/dev/doc/lz4_Frame_format.md).
///
/// # Example 1
/// Deserializing json values out of a compressed file.
///
/// ```no_run
/// let compressed_input = std::fs::File::open("datafile").unwrap();
/// let mut decompressed_input = lz4_flex::frame::FrameDecoder::new(compressed_input);
/// let json: serde_json::Value = serde_json::from_reader(decompressed_input).unwrap();
/// ```
///
/// # Example
/// Deserializing multiple json values out of a compressed file
///
/// ```no_run
/// let compressed_input = std::fs::File::open("datafile").unwrap();
/// let mut decompressed_input = lz4_flex::frame::FrameDecoder::new(compressed_input);
/// loop {
///     match serde_json::from_reader::<_, serde_json::Value>(&mut decompressed_input) {
///         Ok(json) => { println!("json {:?}", json); }
///         Err(e) if e.is_eof() => break,
///         Err(e) => panic!("{}", e),
///     }
/// }
/// ```
pub struct FrameDecoder<R: io::Read> {
    /// The underlying reader.
    r: R,
    /// The FrameInfo of the frame currently being decoded.
    /// It starts as `None` and is filled with the FrameInfo is read from the input.
    /// It's reset to `None` once the frame EndMarker is read from the input.
    current_frame_info: Option<FrameInfo>,
    /// Xxhash32 used when content checksum is enabled.
    content_hasher: XxHash32,
    /// Total length of decompressed output for the current frame.
    content_len: u64,
    /// The compressed bytes buffer, taken from the underlying reader.
    src: Vec<u8>,
    /// The decompressed bytes buffer. Bytes are decompressed from src to dst
    /// before being passed back to the caller.
    dst: Vec<u8>,
    /// Index into dst and length: starting point of bytes previously output
    /// that are still part of the decompressor window.
    ext_dict_offset: usize,
    ext_dict_len: usize,
    /// Index into dst: starting point of bytes not yet read by caller.
    dst_start: usize,
    /// Index into dst: ending point of bytes not yet read by caller.
    dst_end: usize,
}

impl<R: io::Read> FrameDecoder<R> {
    /// Creates a new Decoder for the specified reader.
    pub fn new(rdr: R) -> FrameDecoder<R> {
        FrameDecoder {
            r: rdr,
            src: Default::default(),
            dst: Default::default(),
            ext_dict_offset: 0,
            ext_dict_len: 0,
            dst_start: 0,
            dst_end: 0,
            current_frame_info: None,
            content_hasher: XxHash32::with_seed(0),
            content_len: 0,
        }
    }

    /// Gets a reference to the underlying reader in this decoder.
    pub fn get_ref(&self) -> &R {
        &self.r
    }

    /// Gets a mutable reference to the underlying reader in this decoder.
    ///
    /// Note that mutation of the stream may result in surprising results if
    /// this decoder is continued to be used.
    pub fn get_mut(&mut self) -> &mut R {
        &mut self.r
    }

    /// Consumes the FrameDecoder and returns the underlying reader.
    pub fn into_inner(self) -> R {
        self.r
    }

    fn read_frame_info(&mut self) -> Result<usize, io::Error> {
        let mut buffer = [0u8; MAX_FRAME_INFO_SIZE];

        match read_retry(&mut self.r, &mut buffer[..MAGIC_NUMBER_SIZE])? {
            0 => return Ok(0),
            MAGIC_NUMBER_SIZE => (),
            read => self.r.read_exact(&mut buffer[read..MAGIC_NUMBER_SIZE])?,
        }

        if u32::from_le_bytes(buffer[0..MAGIC_NUMBER_SIZE].try_into().unwrap())
            != LZ4F_LEGACY_MAGIC_NUMBER
        {
            // The magic number is already there, so the input ending inside the
            // rest of the frame header means the frame is truncated.
            self.r
                .read_exact(&mut buffer[MAGIC_NUMBER_SIZE..MIN_FRAME_INFO_SIZE])?;
        }
        let required = FrameInfo::read_size(&buffer[..MIN_FRAME_INFO_SIZE])?;
        if required != MIN_FRAME_INFO_SIZE && required != MAGIC_NUMBER_SIZE {
            self.r
                .read_exact(&mut buffer[MIN_FRAME_INFO_SIZE..required])?;
        }

        let frame_info = FrameInfo::read(&buffer[..required])?;
        if frame_info.dict_id.is_some() {
            // Unsupported right now so it must be None
            return Err(Error::DictionaryNotSupported.into());
        }

        self.src.clear();
        self.dst.clear();
        self.current_frame_info = Some(frame_info);
        self.content_hasher = XxHash32::with_seed(0);
        self.content_len = 0;
        self.ext_dict_len = 0;
        self.dst_start = 0;
        self.dst_end = 0;
        Ok(required)
    }

    fn read_next_block_info(&mut self) -> io::Result<Option<DataBlock>> {
        let mut buffer = [0u8; 4];
        // The input ending here means the frame was cut before its end mark and
        // checksum, so report it as a truncation instead of a clean end of stream.
        // Legacy frames have no end mark: there the end of the input ends the frame.
        let read = read_retry(&mut self.r, &mut buffer)?;
        if read == 0 {
            if self
                .current_frame_info
                .as_ref()
                .is_some_and(|frame_info| frame_info.legacy_frame)
            {
                self.current_frame_info = None;
                return Ok(None);
            }
            return Err(io::Error::new(
                ErrorKind::UnexpectedEof,
                "failed to fill whole buffer",
            ));
        }
        if read < buffer.len() {
            self.r.read_exact(&mut buffer[read..])?;
        }
        match BlockInfo::read(&buffer)? {
            BlockInfo::Uncompressed(len) => Ok(Some(DataBlock {
                len: len as usize,
                is_compressed: false,
            })),
            BlockInfo::Compressed(len) => Ok(Some(DataBlock {
                len: len as usize,
                is_compressed: true,
            })),
            BlockInfo::EndMark => {
                let frame_info = self.current_frame_info.as_ref().unwrap();
                if let Some(expected) = frame_info.content_size {
                    if self.content_len != expected {
                        return Err(Error::ContentLengthError {
                            expected,
                            actual: self.content_len,
                        }
                        .into());
                    }
                }
                if frame_info.content_checksum
                    && read_checksum(&mut self.r)? != self.content_hasher.finish() as u32
                {
                    return Err(Error::ContentChecksumError.into());
                }
                self.current_frame_info = None;
                Ok(None)
            }
        }
    }

    fn read_block(&mut self) -> io::Result<usize> {
        debug_assert_eq!(self.dst_start, self.dst_end);
        let frame_info = self.current_frame_info.as_ref().unwrap();

        // Adjust dst buffer offsets to decompress the next block
        let max_block_size = frame_info.block_size.get_size();
        let is_linked = frame_info.block_mode == BlockMode::Linked;
        let dst_size = if is_linked {
            max_block_size * 2 + WINDOW_SIZE
        } else {
            max_block_size
        };
        if self.dst.capacity() < dst_size {
            self.dst.reserve_exact(dst_size - self.dst.len());
        }
        if is_linked {
            // In linked mode we consume the output (bumping dst_start) but leave the
            // beginning of dst to be used as a prefix in subsequent blocks.
            // That is at least until we have at least `max_block_size + WINDOW_SIZE`
            // bytes in dst, then we setup an ext_dict with the last WINDOW_SIZE bytes
            // and the output goes to the beginning of dst again.
            // Since we always want to be able to write a full block (up to max_block_size)
            // we need a buffer with at least `max_block_size * 2 + WINDOW_SIZE` bytes.
            if self.dst_start + max_block_size > dst_size {
                // Output might not fit in the buffer.
                // The ext_dict will become the last WINDOW_SIZE bytes
                debug_assert!(self.dst_start >= max_block_size + WINDOW_SIZE);
                self.ext_dict_offset = self.dst_start - WINDOW_SIZE;
                self.ext_dict_len = WINDOW_SIZE;
                // Output goes in the beginning of the buffer again.
                self.dst_start = 0;
                self.dst_end = 0;
            } else if self.dst_start + self.ext_dict_len > WINDOW_SIZE {
                // There's more than WINDOW_SIZE bytes of lookback adding the prefix and ext_dict.
                // Since we have a limited buffer we must shrink ext_dict in favor of the prefix,
                // so that we can fit up to max_block_size bytes between dst_start and ext_dict
                // start.
                let delta = self
                    .ext_dict_len
                    .min(self.dst_start + self.ext_dict_len - WINDOW_SIZE);
                self.ext_dict_offset += delta;
                self.ext_dict_len -= delta;
                debug_assert!(self.dst_start + self.ext_dict_len >= WINDOW_SIZE)
            }
        } else {
            debug_assert_eq!(self.ext_dict_len, 0);
            self.dst_start = 0;
            self.dst_end = 0;
        }

        let Some(block) = self.read_next_block_info()? else {
            return Ok(0);
        };
        let frame_info = self.current_frame_info.as_ref().unwrap();
        let (output, ext_dict) = if is_linked && self.ext_dict_len != 0 {
            debug_assert!(self.dst_start + max_block_size <= self.ext_dict_offset);
            let (head, tail) = self.dst.split_at_mut(self.ext_dict_offset);
            debug_assert!(head.len() - self.dst_start >= max_block_size);
            (head, &tail[..self.ext_dict_len])
        } else {
            (
                vec_resize_and_get_mut(&mut self.dst, 0, self.dst_start + max_block_size),
                &[][..],
            )
        };
        let written = decode_block(
            &mut self.r,
            &mut self.src,
            frame_info,
            block,
            output,
            self.dst_start,
            ext_dict,
        )?;

        self.dst_end += written;
        self.content_len += written as u64;
        if frame_info.content_checksum {
            self.content_hasher
                .write(&self.dst[self.dst_start..self.dst_end]);
        }
        Ok(written)
    }

    fn read_more(&mut self) -> io::Result<usize> {
        if self.current_frame_info.is_none() && self.read_frame_info()? == 0 {
            return Ok(0);
        }
        self.read_block()
    }
}

impl<R: io::Read> io::Read for FrameDecoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            // Fill read buffer if there's uncompressed data left
            if self.dst_start < self.dst_end {
                let read_len = std::cmp::min(self.dst_end - self.dst_start, buf.len());
                let dst_read_end = self.dst_start + read_len;
                buf[..read_len].copy_from_slice(&self.dst[self.dst_start..dst_read_end]);
                self.dst_start = dst_read_end;
                return Ok(read_len);
            }
            if self.read_more()? == 0 {
                return Ok(0);
            }
        }
    }

    fn read_to_string(&mut self, buf: &mut String) -> io::Result<usize> {
        let mut written = 0;
        loop {
            match self.fill_buf() {
                Ok([]) => return Ok(written),
                Ok(b) => {
                    let s = std::str::from_utf8(b).map_err(|_| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            "stream did not contain valid UTF-8",
                        )
                    })?;
                    buf.push_str(s);
                    let len = s.len();
                    self.consume(len);
                    written += len;
                }
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }

    fn read_to_end(&mut self, buf: &mut Vec<u8>) -> io::Result<usize> {
        if self.current_frame_info.is_some() {
            let start = buf.len();
            loop {
                match self.fill_buf() {
                    Ok([]) => return Ok(buf.len() - start),
                    Ok(b) => {
                        let len = b.len();
                        buf.extend_from_slice(b);
                        self.consume(len);
                    }
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(err) => return Err(err),
                }
            }
        }
        if self.read_frame_info()? == 0 {
            return Ok(0);
        }

        let frame_info = self.current_frame_info.clone().unwrap();
        let max_block_size = frame_info.block_size.get_size();
        let is_linked = frame_info.block_mode == BlockMode::Linked;
        let frame_start = buf.len();

        while let Some(block) = self.read_next_block_info()? {
            let max_output = if !block.is_compressed {
                block.len.min(max_block_size)
            } else if let Some(size) = frame_info.content_size {
                size.saturating_sub(self.content_len)
                    .min(max_block_size as u64) as usize
            } else {
                max_block_size
            };
            let cur_len = buf.len();
            let prefix_start = if is_linked { frame_start } else { cur_len };
            buf.resize(cur_len + max_output, 0);
            let written = decode_block(
                &mut self.r,
                &mut self.src,
                &frame_info,
                block,
                &mut buf[prefix_start..],
                cur_len - prefix_start,
                b"",
            )
            .inspect_err(|_| buf.truncate(cur_len))?;
            buf.truncate(cur_len + written);
            self.content_len += written as u64;
            if frame_info.content_checksum {
                self.content_hasher.write(&buf[cur_len..cur_len + written]);
            }
        }
        Ok(buf.len() - frame_start)
    }
}

impl<R: io::Read> io::BufRead for FrameDecoder<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.dst_start == self.dst_end {
            self.read_more()?;
        }
        Ok(&self.dst[self.dst_start..self.dst_end])
    }

    fn consume(&mut self, amt: usize) {
        assert!(amt <= self.dst_end - self.dst_start);
        self.dst_start += amt;
    }
}

impl<R: fmt::Debug + io::Read> fmt::Debug for FrameDecoder<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameDecoder")
            .field("r", &self.r)
            .field("content_hasher", &self.content_hasher)
            .field("content_len", &self.content_len)
            .field("src", &"[...]")
            .field("dst", &"[...]")
            .field("dst_start", &self.dst_start)
            .field("dst_end", &self.dst_end)
            .field("ext_dict_offset", &self.ext_dict_offset)
            .field("ext_dict_len", &self.ext_dict_len)
            .field("current_frame_info", &self.current_frame_info)
            .finish()
    }
}

fn read_retry<R: io::Read>(r: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match r.read(buf) {
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            res => return res,
        }
    }
}

#[inline]
fn read_checksum<R: io::Read>(r: &mut R) -> io::Result<u32> {
    let mut checksum_buffer = [0u8; size_of::<u32>()];
    r.read_exact(&mut checksum_buffer[..])?;
    Ok(u32::from_le_bytes(checksum_buffer))
}

struct DataBlock {
    len: usize,
    is_compressed: bool,
}

fn decode_block<R: io::Read>(
    r: &mut R,
    src: &mut Vec<u8>,
    frame_info: &FrameInfo,
    block: DataBlock,
    output: &mut [u8],
    output_pos: usize,
    ext_dict: &[u8],
) -> Result<usize, Error> {
    if block.len > frame_info.block_size.get_size() {
        return Err(Error::BlockTooBig);
    }
    let raw = if block.is_compressed {
        vec_resize_and_get_mut(src, 0, block.len)
    } else {
        &mut output[output_pos..output_pos + block.len]
    };
    r.read_exact(raw)?;
    if frame_info.block_checksums && read_checksum(r)? != XxHash32::oneshot(0, raw) {
        return Err(Error::BlockChecksumError);
    }
    if !block.is_compressed {
        return Ok(block.len);
    }
    if ext_dict.is_empty() {
        decompress_internal::<false>(&src[..block.len], output, output_pos, b"")
    } else {
        decompress_internal::<true>(&src[..block.len], output, output_pos, ext_dict)
    }
    .map_err(Error::DecompressionError)
}

/// Similar to `v.get_mut(start..end) but will adjust the len if needed.
#[inline]
fn vec_resize_and_get_mut(v: &mut Vec<u8>, start: usize, end: usize) -> &mut [u8] {
    if end > v.len() {
        v.resize(end, 0)
    }
    &mut v[start..end]
}
