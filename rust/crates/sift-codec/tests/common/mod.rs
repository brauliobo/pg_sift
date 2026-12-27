#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use core::sync::atomic::{AtomicUsize, Ordering};
use sift_abi::hash::fmix64;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_alloc::{BudgetClass, MemPressure};
use sift_codec::kernels::bit_words;
use sift_codec::{
    CC_HDRLEN, CC_MAGIC, CC_NHDR, CC_TRAILER, CC_VERSION, CcChunk, CcKind, f8_from_key,
};
use sift_host::{Host, MemHost, RelHandle, SiftError, TrackerHandle};

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        fmix64(self.0)
    }

    pub fn below(&mut self, n: u32) -> u32 {
        (((self.next() >> 32) * u64::from(n)) >> 32) as u32
    }

    pub fn unit(&mut self) -> f64 {
        ((self.next() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    pub fn bits(&mut self, b: u32) -> i64 {
        if b >= 64 {
            self.next() as i64
        } else {
            (self.next() >> (64 - b)) as i64
        }
    }
}

/// Deterministic host double implementing a lossless RLE+literal codec for LZ4
/// and Zstd so integration tests exercise `WRAP`, `DELTA_BYTE`, `BSS`,
/// compressed `0xC6` string lists, and compressed `FLOAT_BSS`.
#[derive(Debug)]
pub struct MockCompressHost {
    inner: MemHost,
    lz4_ok: bool,
    zstd_ok: bool,
    compress_calls: AtomicUsize,
}

impl MockCompressHost {
    pub fn new(lz4_ok: bool, zstd_ok: bool) -> Self {
        Self {
            inner: MemHost::new(),
            lz4_ok,
            zstd_ok,
            compress_calls: AtomicUsize::new(0),
        }
    }

    pub fn compress_calls(&self) -> usize {
        self.compress_calls.load(Ordering::Relaxed)
    }

    pub fn reset_compress_calls(&self) {
        self.compress_calls.store(0, Ordering::Relaxed);
    }
}

fn rle_compress_bytes(src: &[u8], dst: &mut [u8], magic: u8) -> Result<usize, SiftError> {
    let mut out = Vec::with_capacity(src.len() + 4);
    out.push(magic);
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
            let lit_start = i;
            let mut lit_len = 0usize;
            while i < src.len() && lit_len < 128 {
                let mut r = 1usize;
                while i + r < src.len() && src[i + r] == src[i] && r < 3 {
                    r += 1;
                }
                if r >= 3 {
                    break;
                }
                i += 1;
                lit_len += 1;
            }
            out.push((lit_len - 1) as u8);
            out.extend_from_slice(&src[lit_start..lit_start + lit_len]);
        }
    }
    if out.len() > dst.len() {
        return Err(SiftError::InvalidParam {
            msg: "dst too small".to_owned(),
        });
    }
    dst[..out.len()].copy_from_slice(&out);
    Ok(out.len())
}

fn rle_decompress_bytes(src: &[u8], dst: &mut [u8], magic: u8) -> Result<(), SiftError> {
    if src.is_empty() || src[0] != magic {
        return Err(SiftError::CorruptData {
            msg: "bad mock stream magic".to_owned(),
            detail: String::new(),
        });
    }
    let mut si = 1usize;
    let mut di = 0usize;
    while si < src.len() {
        let tag = src[si];
        si += 1;
        if (tag & 0x80) != 0 {
            let run = usize::from(tag & 0x7F) + 3;
            if si >= src.len() || di + run > dst.len() {
                return Err(SiftError::CorruptData {
                    msg: "truncated mock run".to_owned(),
                    detail: String::new(),
                });
            }
            let val = src[si];
            si += 1;
            dst[di..di + run].fill(val);
            di += run;
        } else {
            let lit = usize::from(tag) + 1;
            if si + lit > src.len() || di + lit > dst.len() {
                return Err(SiftError::CorruptData {
                    msg: "truncated mock literal".to_owned(),
                    detail: String::new(),
                });
            }
            dst[di..di + lit].copy_from_slice(&src[si..si + lit]);
            si += lit;
            di += lit;
        }
    }
    if di != dst.len() {
        return Err(SiftError::CorruptData {
            msg: "mock decompressed size mismatch".to_owned(),
            detail: String::new(),
        });
    }
    Ok(())
}

impl Host for MockCompressHost {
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
        self.compress_calls.fetch_add(1, Ordering::Relaxed);
        if !self.lz4_ok {
            return Err(SiftError::unsupported("no lz4", "enable lz4"));
        }
        rle_compress_bytes(src, dst, 0x4C)
    }
    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        if !self.lz4_ok {
            return Err(SiftError::unsupported("no lz4", "enable lz4"));
        }
        rle_decompress_bytes(src, dst, 0x4C)
    }
    fn zstd_compress(&self, src: &[u8], _level: i32, dst: &mut [u8]) -> Result<usize, SiftError> {
        self.compress_calls.fetch_add(1, Ordering::Relaxed);
        if !self.zstd_ok {
            return Err(SiftError::unsupported("no zstd", "enable zstd"));
        }
        rle_compress_bytes(src, dst, 0x5A)
    }
    fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        if !self.zstd_ok {
            return Err(SiftError::unsupported("no zstd", "enable zstd"));
        }
        rle_decompress_bytes(src, dst, 0x5A)
    }
    fn log(&self, level: u8, msg: &str) {
        self.inner.log(level, msg);
    }
}
