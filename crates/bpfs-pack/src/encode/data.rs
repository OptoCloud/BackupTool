use crate::io::le::WriteLeExt;
use bpfs_core::types::enums::CompressionType;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, Error, ErrorKind, Write};
use std::sync::{mpsc, Arc, Mutex};

/// zstd level for data blocks.
pub const ZSTD_LEVEL: i32 = 6;
/// zstd window (2^26 = 64 MiB) with long-distance matching, so a whole block
/// can reference itself.
const ZSTD_WINDOW_LOG: u32 = 26;
/// Brotli quality and window (2^24 = 16 MiB, the standard maximum).
pub const BROTLI_QUALITY: u32 = 9;
const BROTLI_WINDOW: u32 = 24;

/// Upper bound on memory held by blocks being compressed (raw and compressed
/// copies of each).
const MEMORY_BUDGET: usize = 1024 * 1024 * 1024;

/// Size of the fixed DataSection header.
pub const SECTION_HEADER_SIZE: usize = 4 + 1 + 3 + 4;
/// Size of each block header.
pub const BLOCK_HEADER_SIZE: usize = 4 + 4 + 32;

/// Writes one DataSection (generation-local):
///
/// ```text
/// u32 name_stridx
/// u8  compression
/// u8  padding[3]
/// u32 block_size             // nominal uncompressed size of each block
/// Block blocks[]             // until a block with raw_size == 0
///   u32 raw_size             // uncompressed length, <= block_size
///   u32 stored_size          // on-disk length of data
///   u8  hash[32]             // SHA-256 of data
///   u8  data[stored_size]
/// u32 0, u32 0               // terminator (8 bytes, no hash)
/// ```
///
/// `produce` writes the section's raw bytes to the sink it is given, on the
/// calling thread. Each full block is handed to a worker thread at once, so
/// reading the source overlaps with compressing earlier blocks; finished
/// blocks are written to `out` in order. `on_block_done` is called from the
/// workers with each block's uncompressed size once it is compressed.
pub fn write_section<W: Write>(
    out: &mut W,
    name_stridx: u32,
    compression: CompressionType,
    block_size: u32,
    on_block_done: &(dyn Fn(u64) + Sync),
    produce: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    if !matches!(
        compression,
        CompressionType::None | CompressionType::Brotli | CompressionType::Zstd
    ) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!("CompressionType {compression:?} is not implemented for encoding"),
        ));
    }
    if block_size == 0 {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "block size must be non-zero",
        ));
    }

    out.write_u32_le(name_stridx)?;
    out.write_u8(compression as u8)?;
    out.write_all(&[0u8; 3])?;
    out.write_u32_le(block_size)?;

    let block_size = block_size as usize;
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    // Blocks in flight: enough to keep every worker busy while the next one
    // is filled, within the memory budget.
    let max_in_flight = (MEMORY_BUDGET / (2 * block_size)).clamp(1, threads + 1);
    let workers = max_in_flight.min(threads);

    // Rendezvous: a block is handed over only when a worker is free to take it.
    let (job_tx, job_rx) = mpsc::sync_channel::<(u64, Vec<u8>)>(0);
    // Only the workers hold the receiver, so if they all stop, sending fails
    // instead of waiting forever.
    let job_rx = Arc::new(Mutex::new(job_rx));
    let (done_tx, done_rx) = mpsc::channel::<(u64, io::Result<EncodedBlock>)>();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let (job_rx, done_tx) = (Arc::clone(&job_rx), done_tx.clone());
            scope.spawn(move || {
                let mut compressor = BlockCompressor::new(compression);
                loop {
                    // Take the lock only to receive, so other workers can
                    // pick up jobs while this one compresses.
                    let job = job_rx.lock().unwrap().recv();
                    let Ok((seq, raw)) = job else { break };
                    let result = compressor.encode(raw);
                    if let Ok(block) = &result {
                        on_block_done(block.raw_len as u64);
                    }
                    if done_tx.send((seq, result)).is_err() {
                        break;
                    }
                }
            });
        }
        drop((job_rx, done_tx));

        let mut sink = BlockSink {
            out: &mut *out,
            block_size,
            max_in_flight,
            current: Vec::new(),
            job_tx: Some(job_tx),
            done_rx,
            submitted: 0,
            written: 0,
            finished: BTreeMap::new(),
        };
        produce(&mut sink)?;
        sink.finish()
        // Leaving the scope drops the job sender, which stops the workers.
    })?;

    out.write_u32_le(0)?;
    out.write_u32_le(0)
}

struct EncodedBlock {
    raw_len: usize,
    stored: Vec<u8>,
    hash: [u8; 32],
}

/// Cuts written bytes into blocks, sends them to the workers and writes the
/// compressed results in order.
struct BlockSink<'a, W: Write> {
    out: &'a mut W,
    block_size: usize,
    max_in_flight: usize,
    current: Vec<u8>,
    job_tx: Option<mpsc::SyncSender<(u64, Vec<u8>)>>,
    done_rx: mpsc::Receiver<(u64, io::Result<EncodedBlock>)>,
    submitted: u64,
    written: u64,
    /// Compressed blocks that arrived before an earlier one.
    finished: BTreeMap<u64, EncodedBlock>,
}

impl<W: Write> BlockSink<'_, W> {
    fn submit_current(&mut self) -> io::Result<()> {
        while self.submitted - self.written >= self.max_in_flight as u64 {
            self.write_next_block()?;
        }
        let block = std::mem::take(&mut self.current);
        let sender = self.job_tx.as_ref().expect("not finished");
        sender
            .send((self.submitted, block))
            .map_err(|_| Error::other("compression worker stopped"))?;
        self.submitted += 1;
        Ok(())
    }

    /// Waits for the next block in order and writes it.
    fn write_next_block(&mut self) -> io::Result<()> {
        let block = loop {
            if let Some(block) = self.finished.remove(&self.written) {
                break block;
            }
            let (seq, result) = self
                .done_rx
                .recv()
                .map_err(|_| Error::other("compression worker stopped"))?;
            self.finished.insert(seq, result?);
        };
        let stored_len = u32::try_from(block.stored.len())
            .map_err(|_| Error::new(ErrorKind::InvalidData, "compressed block exceeds 4 GiB"))?;
        self.out.write_u32_le(block.raw_len as u32)?;
        self.out.write_u32_le(stored_len)?;
        self.out.write_all(&block.hash)?;
        self.out.write_all(&block.stored)?;
        self.written += 1;
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        if !self.current.is_empty() {
            self.submit_current()?;
        }
        self.job_tx = None;
        while self.written < self.submitted {
            self.write_next_block()?;
        }
        Ok(())
    }
}

impl<W: Write> Write for BlockSink<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.current.capacity() == 0 {
            self.current.reserve_exact(self.block_size);
        }
        let n = buf.len().min(self.block_size - self.current.len());
        self.current.extend_from_slice(&buf[..n]);
        if self.current.len() == self.block_size {
            self.submit_current()?;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Per-worker compression state. A zstd context with a 64 MiB window is
/// costly to set up, so each worker keeps one for all its blocks.
struct BlockCompressor {
    compression: CompressionType,
    zstd: Option<zstd::bulk::Compressor<'static>>,
}

impl BlockCompressor {
    fn new(compression: CompressionType) -> Self {
        Self {
            compression,
            zstd: None,
        }
    }

    fn encode(&mut self, raw: Vec<u8>) -> io::Result<EncodedBlock> {
        let raw_len = raw.len();
        let stored = self.compress(raw)?;
        let hash = Sha256::digest(&stored).into();
        Ok(EncodedBlock {
            raw_len,
            stored,
            hash,
        })
    }

    fn compress(&mut self, raw: Vec<u8>) -> io::Result<Vec<u8>> {
        match self.compression {
            CompressionType::None => Ok(raw),
            CompressionType::Brotli => {
                let mut writer = brotli::CompressorWriter::new(
                    Vec::with_capacity(raw.len() / 2),
                    64 * 1024,
                    BROTLI_QUALITY,
                    BROTLI_WINDOW,
                );
                writer.write_all(&raw)?;
                writer.flush()?;
                Ok(writer.into_inner())
            }
            CompressionType::Zstd => {
                let compressor = match &mut self.zstd {
                    Some(c) => c,
                    slot => slot.insert(new_zstd_compressor()?),
                };
                compressor.compress(&raw)
            }
            other => Err(Error::new(
                ErrorKind::InvalidInput,
                format!("CompressionType {other:?} is not implemented for encoding"),
            )),
        }
    }
}

fn new_zstd_compressor() -> io::Result<zstd::bulk::Compressor<'static>> {
    use zstd::zstd_safe::CParameter;
    let mut compressor = zstd::bulk::Compressor::new(ZSTD_LEVEL)?;
    compressor.set_parameter(CParameter::EnableLongDistanceMatching(true))?;
    compressor.set_parameter(CParameter::WindowLog(ZSTD_WINDOW_LOG))?;
    Ok(compressor)
}

/// Writes a whole section from an in-memory buffer.
pub fn write_data_section<W: Write>(
    writer: &mut W,
    name_stridx: u32,
    compression: CompressionType,
    block_size: u32,
    raw: &[u8],
) -> io::Result<()> {
    write_section(
        writer,
        name_stridx,
        compression,
        block_size,
        &|_| {},
        |sink| sink.write_all(raw),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block_headers(buf: &[u8]) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        let mut pos = SECTION_HEADER_SIZE;
        loop {
            let raw = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap());
            let stored = u32::from_le_bytes(buf[pos + 4..pos + 8].try_into().unwrap());
            if raw == 0 {
                assert_eq!(pos + 8, buf.len(), "terminator must end the section");
                return out;
            }
            out.push((raw, stored));
            pos += BLOCK_HEADER_SIZE + stored as usize;
        }
    }

    #[test]
    fn stored_section_splits_into_blocks() {
        let raw: Vec<u8> = (0..250u32).map(|i| i as u8).collect();
        let mut buf = Vec::new();
        write_data_section(&mut buf, 0, CompressionType::None, 100, &raw).unwrap();
        assert_eq!(block_headers(&buf), [(100, 100), (100, 100), (50, 50)]);
    }

    #[test]
    fn compressed_sections_shrink_repetitive_data() {
        for compression in [CompressionType::Brotli, CompressionType::Zstd] {
            let raw = vec![b'a'; 10_000];
            let mut buf = Vec::new();
            write_data_section(&mut buf, 0, compression, 4096, &raw).unwrap();
            let blocks = block_headers(&buf);
            assert_eq!(blocks.len(), 3, "{compression:?}");
            assert!(blocks.iter().all(|&(r, s)| s < r), "{compression:?}");
        }
    }

    #[test]
    fn empty_section_is_header_and_terminator() {
        let mut buf = Vec::new();
        write_data_section(&mut buf, 0, CompressionType::Zstd, 1024, b"").unwrap();
        assert_eq!(buf.len(), SECTION_HEADER_SIZE + 8);
    }

    #[test]
    fn reports_each_block() {
        let total = std::sync::atomic::AtomicU64::new(0);
        let on_block = |n| {
            total.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
        };
        let mut buf = Vec::new();
        write_section(&mut buf, 0, CompressionType::Zstd, 64, &on_block, |sink| {
            sink.write_all(&[1u8; 1000])
        })
        .unwrap();
        assert_eq!(total.into_inner(), 1000);
    }

    #[test]
    fn many_blocks_are_written_in_order() {
        // Blocks of different content compress at different speeds, so
        // workers finish out of order.
        let raw: Vec<u8> = (0..200u32)
            .flat_map(|i| {
                let fill = if i % 3 == 0 { i as u8 } else { (i * 7) as u8 };
                std::iter::repeat_n(fill, 1000 + (i as usize % 5) * 50)
            })
            .collect();
        let mut buf = Vec::new();
        write_data_section(&mut buf, 0, CompressionType::Zstd, 777, &raw).unwrap();

        let mut decoded = Vec::new();
        let mut pos = SECTION_HEADER_SIZE;
        for (raw_len, stored) in block_headers(&buf) {
            let data = &buf[pos + BLOCK_HEADER_SIZE..pos + BLOCK_HEADER_SIZE + stored as usize];
            let block = zstd::bulk::decompress(data, raw_len as usize).unwrap();
            assert_eq!(block.len(), raw_len as usize);
            decoded.extend(block);
            pos += BLOCK_HEADER_SIZE + stored as usize;
        }
        assert_eq!(decoded, raw);
    }

    #[test]
    fn producer_errors_stop_the_section() {
        let mut buf = Vec::new();
        let err = write_section(&mut buf, 0, CompressionType::Zstd, 64, &|_| {}, |sink| {
            sink.write_all(&[5u8; 10_000])?; // many blocks already in flight
            Err(Error::other("cancelled"))
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "cancelled");
    }

    #[test]
    fn unsupported_compression_errors() {
        let mut buf = Vec::new();
        let err = write_data_section(&mut buf, 0, CompressionType::Lz4, 1024, b"x").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
    }
}
