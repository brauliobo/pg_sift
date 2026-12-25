#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use sift_abi::SIFT_RS_BLCKSZ;
use sift_f2_part::{PartHost, SiftExtent};
use sift_granule::{ColIn, CompressTier, GranuleDesc, GranuleIn, encode_granule};
use sift_host::{
    BlockNo, BlockOwnerKind, CommitProof, Host, MemHost, RelHandle, ShadowDisk, SiftError,
    SiftPageValidator, XlogTx,
};

/// Test host wrapping `ShadowDisk` or `MemHost` with deterministic packbits-RLE
/// compression (for LZ4/Zstd) and exact physical block-read tracking.
#[derive(Debug)]
pub struct TrackingCompHost<H> {
    pub inner: H,
    reads: Mutex<BTreeSet<u32>>,
    read_ops: AtomicU64,
    pub compress_enabled: bool,
}

impl TrackingCompHost<ShadowDisk> {
    pub fn shadow() -> Self {
        Self {
            inner: ShadowDisk::new(),
            reads: Mutex::new(BTreeSet::new()),
            read_ops: AtomicU64::new(0),
            compress_enabled: true,
        }
    }
}

impl TrackingCompHost<MemHost> {
    pub fn mem() -> Self {
        Self {
            inner: MemHost::new(),
            reads: Mutex::new(BTreeSet::new()),
            read_ops: AtomicU64::new(0),
            compress_enabled: true,
        }
    }
}

impl<H> TrackingCompHost<H> {
    pub fn read_blocks(&self) -> BTreeSet<u32> {
        self.reads.lock().unwrap().clone()
    }

    pub fn read_ops(&self) -> u64 {
        self.read_ops.load(Ordering::Acquire)
    }

    pub fn reset_reads(&self) {
        self.reads.lock().unwrap().clear();
        self.read_ops.store(0, Ordering::Release);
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

impl<H: Host> PartHost for TrackingCompHost<H> {
    fn read_page(
        &self,
        rel: RelHandle,
        blkno: u32,
        dst: &mut [u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        self.inner.read_page(rel, blkno, dst)?;
        self.reads.lock().unwrap().insert(blkno);
        self.read_ops.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    fn hash_bytes_ext(&self, data: &[u8], seed: u64) -> u64 {
        self.inner.hash_bytes_ext(data, seed)
    }

    fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
        if !self.compress_enabled {
            return Err(SiftError::unsupported("lz4 disabled", "enable lz4"));
        }
        rle_compress(src, dst)
    }

    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        if !self.compress_enabled {
            return Err(SiftError::unsupported("lz4 disabled", "enable lz4"));
        }
        rle_decompress(src, dst)
    }

    fn zstd_compress(&self, src: &[u8], _level: i32, dst: &mut [u8]) -> Result<usize, SiftError> {
        if !self.compress_enabled {
            return Err(SiftError::unsupported("zstd disabled", "enable zstd"));
        }
        rle_compress(src, dst)
    }

    fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        if !self.compress_enabled {
            return Err(SiftError::unsupported("zstd disabled", "enable zstd"));
        }
        rle_decompress(src, dst)
    }

    fn xlog_write_full_pages(
        &self,
        rel: RelHandle,
        pages: &[(u32, [u8; SIFT_RS_BLCKSZ])],
    ) -> Result<Option<CommitProof>, SiftError> {
        let mut last = None;
        for chunk in pages.chunks(sift_host::MAX_GENERIC_XLOG_PAGES) {
            let mut tx = XlogTx::start(&self.inner, rel)?;
            for &(blkno, ref page) in chunk {
                let slot = tx.register_full(BlockNo::new(blkno))?;
                tx.page_mut(slot).copy_from_slice(page);
            }
            last = Some(tx.commit(&SiftPageValidator)?);
        }
        Ok(last)
    }
}

/// Encodes `ngranules` genuine `GRN2` granules, each with `ncols` integer
/// columns of `rows_per_granule` rows, returning `(sec_granule_dir, sec_granules, descs)`.
pub fn build_int_granules(
    ngranules: u32,
    ncols: usize,
    rows_per_granule: usize,
) -> (Vec<u8>, Vec<u8>, Vec<GranuleDesc>) {
    let host = MemHost::new();
    let mut gdir_bytes = Vec::new();
    let mut gran_bytes = Vec::new();
    let mut descs = Vec::new();
    let mut row_base = 0u64;

    for g in 0..ngranules {
        let tids: Vec<u64> = (0..rows_per_granule as u64)
            .map(|r| ((u64::from(g) + 1) << 16) | (r + 1))
            .collect();
        let mut col_data: Vec<Vec<i64>> = Vec::with_capacity(ncols);
        for c in 0..ncols {
            // Mix pseudo-random non-trivial values per column so chunks occupy real pages.
            let vals: Vec<i64> = (0..rows_per_granule)
                .map(|r| {
                    let seed = ((g as u64 + 1) * 0x9E37_79B9)
                        ^ ((c as u64 + 1) * 0xBF58_476D)
                        ^ (r as u64 * 0x94D0_49BB);
                    let mixed = (seed ^ (seed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                    (mixed & 0x7FFF_FFFF) as i64
                })
                .collect();
            col_data.push(vals);
        }
        let cols: Vec<ColIn<'_>> = col_data.iter().map(|vals| ColIn::int(vals, None)).collect();
        let mut gin = GranuleIn::new(&tids, &cols);
        gin.tier = CompressTier::HotL0;
        let mut rec = Vec::new();
        let mut desc = encode_granule(&mut rec, &gin, &host).unwrap();
        // Align each granule to 8 bytes.
        while (gran_bytes.len() & 7) != 0 {
            gran_bytes.push(0);
        }
        desc.data_off = gran_bytes.len() as u64;
        desc.row_base = row_base;
        gran_bytes.extend_from_slice(&rec);
        gdir_bytes.extend_from_slice(&desc.to_bytes());
        descs.push(desc);
        row_base += rows_per_granule as u64;
    }

    (gdir_bytes, gran_bytes, descs)
}

pub fn extents_block_set(extents: &[SiftExtent]) -> BTreeSet<u32> {
    let mut set = BTreeSet::new();
    for e in extents {
        for b in 0..e.nblocks {
            set.insert(e.start + b);
        }
    }
    set
}

pub fn promote_shadow(alloc: sift_f2_part::ShadowAlloc<'_>, proof: &CommitProof, part_gen: u64) {
    alloc.promote_all(proof, BlockOwnerKind::PartData, part_gen);
}
