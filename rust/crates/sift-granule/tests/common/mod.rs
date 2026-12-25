#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use sift_abi::SIFT_RS_BLCKSZ;
use sift_alloc::{BudgetClass, MemPressure};
use sift_host::{Host, MemHost, RelHandle, SiftError, TrackerHandle};

/// Pure-Rust test host wrapping `MemHost` with deterministic lossless
/// packbits-RLE compression for LZ4 and Zstd so every compressed code path
/// (`CHUNK_COMPRESSED`, `WRAP`, `DELTA_BYTE`, `BSS`, framed `FLOAT_BSS`)
/// runs end-to-end offline without external C libraries.
#[derive(Debug, Default)]
pub struct TestCompHost {
    inner: MemHost,
}

impl TestCompHost {
    pub fn new() -> Self {
        Self {
            inner: MemHost::new(),
        }
    }
}

fn rle_compress(src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0usize;
    while i < src.len() {
        let mut run = 1usize;
        while i + run < src.len() && src[i + run] == src[i] && run < 130 {
            run += 1;
        }
        if run >= 3 {
            out.push(0x80 | ((run - 3) as u8));
            out.push(src[i]);
            i += run;
        } else {
            let start = i;
            let mut lit = 0usize;
            while i < src.len() && lit < 128 {
                let mut r = 1usize;
                while i + r < src.len() && src[i + r] == src[i] && r < 3 {
                    r += 1;
                }
                if r >= 3 {
                    break;
                }
                i += 1;
                lit += 1;
            }
            out.push((lit - 1) as u8);
            out.extend_from_slice(&src[start..start + lit]);
        }
    }
    if out.len() > dst.len() {
        return Ok(0);
    }
    dst[..out.len()].copy_from_slice(&out);
    Ok(out.len())
}

fn rle_decompress(src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
    let mut i = 0usize;
    let mut o = 0usize;
    while i < src.len() {
        let ctrl = src[i];
        i += 1;
        if (ctrl & 0x80) != 0 {
            let run = usize::from(ctrl & 0x7F) + 3;
            let byte = *src.get(i).ok_or_else(|| SiftError::CorruptData {
                msg: "truncated rle run".to_owned(),
                detail: String::new(),
            })?;
            i += 1;
            if o + run > dst.len() {
                return Err(SiftError::CorruptData {
                    msg: "rle output overflow".to_owned(),
                    detail: String::new(),
                });
            }
            dst[o..o + run].fill(byte);
            o += run;
        } else {
            let lit = usize::from(ctrl) + 1;
            if i + lit > src.len() || o + lit > dst.len() {
                return Err(SiftError::CorruptData {
                    msg: "rle literal out of bounds".to_owned(),
                    detail: String::new(),
                });
            }
            dst[o..o + lit].copy_from_slice(&src[i..i + lit]);
            i += lit;
            o += lit;
        }
    }
    if o != dst.len() {
        return Err(SiftError::CorruptData {
            msg: "rle output length mismatch".to_owned(),
            detail: String::new(),
        });
    }
    Ok(())
}

impl Host for TestCompHost {
    fn interrupt_pending(&self) -> bool {
        self.inner.interrupt_pending()
    }

    fn check_interrupts_slow(&self) -> Result<(), SiftError> {
        self.inner.check_interrupts_slow()
    }

    fn mem_pressure(&self, tracker: Option<TrackerHandle>, exact: bool) -> MemPressure {
        self.inner.mem_pressure(tracker, exact)
    }

    fn mem_budget_bytes(&self, class: BudgetClass, npart: i32, nops: i32) -> usize {
        self.inner.mem_budget_bytes(class, npart, nops)
    }

    fn pin_heap(&self) {
        self.inner.pin_heap();
    }

    fn read_page(
        &self,
        rel: RelHandle,
        blkno: u32,
        dst: &mut [u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        self.inner.read_page(rel, blkno, dst)
    }

    fn hash_bytes_ext(&self, data: &[u8], seed: u64) -> u64 {
        self.inner.hash_bytes_ext(data, seed)
    }

    fn hash_u32_ext(&self, k: u32, seed: u64) -> u64 {
        self.inner.hash_u32_ext(k, seed)
    }

    fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
        rle_compress(src, dst)
    }

    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        rle_decompress(src, dst)
    }

    fn zstd_compress(&self, src: &[u8], _level: i32, dst: &mut [u8]) -> Result<usize, SiftError> {
        rle_compress(src, dst)
    }

    fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        rle_decompress(src, dst)
    }

    fn log(&self, level: u8, msg: &str) {
        self.inner.log(level, msg);
    }
}

pub fn make_tids(n: usize, blk_base: u64) -> Vec<u64> {
    (0..n as u64)
        .map(|i| ((blk_base + i / 100) << 16) | ((i % 100) + 1))
        .collect()
}
