use crate::f2::consts::SIFT_PREAGG_MAGIC;
use crate::f2::storage::abi::base::{
    CBlockedSecStats, CCrcSecInput, CSecDirEntry, PG_MAX_ALLOC_SIZE, SEC_COMPACT_SOURCE_GENS, SEC_DERIVED_LIST,
    SEC_GRANULE_SOURCE_GENS, SEC_LOOKUP_DEPS, SEC_MERGEABLE_STATS, SEC_PREAGG, SEC_PREAGG_CELL_COUNTS,
    SEC_PREAGG_ROLLUP, pg_free, sift_colz_compress, sift_colz_decompress, sift_f2d_colz_available, sift_f2d_colz_bound,
    sift_f2d_format_version, sift_f2d_mcxt_create, sift_f2d_meta_read_f2, sift_f2d_meta_upgrade_minor_try,
};
use crate::f2::storage::abi::structs::{CSiftDerivedListHdr, CSiftPreaggSecHdr};
use crate::f2::storage::abi::{PartSection, PartViewRef};
use crate::f2::storage::common::{corrupt_err, invalid_err, oom_err, unsupported_err};
use core::cell::Cell;
use core::ffi::c_int;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::format::{
    SIFT_CC_ALG_LZ4, SIFT_CC_ALG_NONE, SIFT_CC_ALG_ZSTD, SIFT_F2_FMT_2_0, SIFT_F2_FMT_2_1, SIFT_F2_FMT_2_3,
    SIFT_F2_FMT_2_4, SIFT_F2_FMT_2_5,
};
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_part::sec_comp::{SIFT_SEC_BLK_CACHE_SLOTS, SIFT_SEC_DECOMP_MAX, SiftSecCompression};
use sift_f2_wire::caps::{
    SIFT_F21_COPART_HYBRID, SIFT_F21_DYN_JSONB, SIFT_F21_GRANULE_SOURCES, SIFT_F21_SEC_COMP, SIFT_F21_WIDE_PARTS,
    SIFT_F24_BLOCKED_SECTIONS, SIFT_F24_COMPACT_VERS, SIFT_F24_MERGEABLE_STATS, SIFT_F24_PAG2_COMPACT,
    SIFT_F24_PREAGG_CELL_COUNTS, SIFT_F24_SOA_PAG2, SIFT_F25_PAG2_SEEK,
};
use sift_f2_wire::page::{Crc32cHasher, crc32c};
use sift_f2_wire::tags::{
    SIFT_PART_F21_COPART_HYBRID, SIFT_PART_F21_DYN_JSONB, SIFT_PART_F21_SEC_COMP, SIFT_PART_F21_WIDE,
    SIFT_PART_F24_BLOCKED_SEC, SIFT_PART_F24_COMPACT_VERS, SIFT_PARTHDR_VERSION_2_1, SIFT_PARTHDR_VERSION_2_3,
    SIFT_PARTHDR_VERSION_2_4, SIFT_SEC_BLK_MAGIC, SIFT_SEC_BLK_VER, SIFT_SEC_BLOCK_SIZE, SIFT_SEC_FLAG_BLOCKED,
    SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_NO_CRC, SiftSecBlockDesc, SiftSecBlockHdr, section_allows_blocked,
    section_allows_compress, section_codec_valid, section_flags_allowed, section_known,
};
use sift_pg_base::pg::mem::{alloc_typed_in, context_ptr};
const SIFT_PREAGG_VERSION: u16 = 5;
const SIFT_PREAGG_SOA_VERSION: u16 = 8;
const SIFT_PREAGG_SEEK_VERSION: u16 = 9;
use crate::f2::consts::SIFT_DERIVED_MAGIC;
const SIFT_DERIVED_HDR_SIZE: usize = 168;
const SIFT_PREAGG_HDR_SIZE: usize = 32;
const BLOCK_SCRATCH_SHRINK_THRESHOLD: usize = 64 * 1024;
thread_local! {
    static BLOCK_COMP_SCRATCH: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
}
struct BlockScratchGuard(Vec<u8>);
impl BlockScratchGuard {
    #[inline]
    fn take(len: usize) -> Self {
        let mut buf = BLOCK_COMP_SCRATCH.with(Cell::take);
        if buf.len() < len {
            buf.resize(len, 0);
        }
        Self(buf)
    }
    #[inline]
    fn slice_mut(&mut self, len: usize) -> &mut [u8] {
        &mut self.0[..len]
    }
}
impl Drop for BlockScratchGuard {
    fn drop(&mut self) {
        let mut buf = core::mem::take(&mut self.0);
        if buf.capacity() > BLOCK_SCRATCH_SHRINK_THRESHOLD {
            buf = Vec::new();
        }
        BLOCK_COMP_SCRATCH.with(|slot| slot.set(buf));
    }
}
/// The block directory of a blocked section, with the last blocks that were decoded.
#[derive(Debug)]
pub struct CSecBlockDir {
    cx: *mut HostMemCtx,
    hdr: SiftSecBlockHdr,
    descs: NonNull<SiftSecBlockDesc>,
    cache: [CachedBlock; SIFT_SEC_BLK_CACHE_SLOTS],
    cache_tick: Cell<u32>,
}
#[derive(Debug)]
struct CachedBlock {
    blk: Cell<u32>,
    age: Cell<u32>,
    data: Cell<Option<NonNull<u8>>>,
}
impl CSecBlockDir {
    pub(crate) fn raw_len(&self) -> u64 {
        self.hdr.raw_len
    }
    fn descs(&self) -> &[SiftSecBlockDesc] {
        // SAFETY: `blocked_dir_open` read `hdr.nblocks` descriptors behind the directory.
        unsafe { sift_pg_base::guard::opt_slice(self.descs.as_ptr(), self.hdr.nblocks as usize) }
    }
    fn touch(&self, slot: &CachedBlock) {
        self.cache_tick.set(self.cache_tick.get().wrapping_add(1));
        slot.age.set(self.cache_tick.get());
    }
    fn cached(&self, blk: u32) -> Option<&CachedBlock> {
        self.cache.iter().find(|s| s.blk.get() == blk && s.data.get().is_some())
    }
    /// Hands the decoded bytes of `blk` to `f` if this directory keeps them.
    fn with_cached<T>(&self, blk: u32, f: impl FnOnce(&[u8]) -> T) -> Option<T> {
        let slot = self.cached(blk)?;
        self.touch(slot);
        STAT_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        Some(slot.lend(blk, self.descs()[blk as usize].raw_len as usize, f))
    }
}
impl CachedBlock {
    /// The buffer leaves the slot while `f` uses it, so that no read inside `f` can write to it.
    fn lend<T>(&self, blk: u32, len: usize, f: impl FnOnce(&[u8]) -> T) -> T {
        let data = self.data.replace(None);
        let ptr = data.map_or(ptr::null(), |p| p.as_ptr().cast_const());
        // SAFETY: the slot held the only pointer to a buffer with the block `blk` decoded in it.
        let out = f(unsafe { sift_pg_base::guard::opt_slice(ptr, len) });
        self.blk.set(blk);
        self.data.set(data);
        out
    }
}
static STAT_DIR_OPENS: AtomicU64 = AtomicU64::new(0);
static STAT_BLOCKS_DECODED: AtomicU64 = AtomicU64::new(0);
static STAT_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_BYTES_DECODED: AtomicU64 = AtomicU64::new(0);
static STAT_COMP_BYTES_READ: AtomicU64 = AtomicU64::new(0);
pub fn sift_blocked_sec_stats() -> CBlockedSecStats {
    CBlockedSecStats {
        dir_opens: STAT_DIR_OPENS.load(Ordering::Relaxed),
        blocks_decoded: STAT_BLOCKS_DECODED.load(Ordering::Relaxed),
        cache_hits: STAT_CACHE_HITS.load(Ordering::Relaxed),
        bytes_decoded: STAT_BYTES_DECODED.load(Ordering::Relaxed),
        comp_bytes_read: STAT_COMP_BYTES_READ.load(Ordering::Relaxed),
    }
}
pub fn sift_blocked_sec_stats_reset() {
    STAT_DIR_OPENS.store(0, Ordering::Relaxed);
    STAT_BLOCKS_DECODED.store(0, Ordering::Relaxed);
    STAT_CACHE_HITS.store(0, Ordering::Relaxed);
    STAT_BYTES_DECODED.store(0, Ordering::Relaxed);
    STAT_COMP_BYTES_READ.store(0, Ordering::Relaxed);
}
use sift_abi::bytes::range_within;
#[inline]
const fn alloc_size_valid(sz: u64) -> bool {
    sz <= PG_MAX_ALLOC_SIZE as u64
}
use crate::f2::storage::common::check_interrupts;
fn validate_blocked_hdr(sec: &CSecDirEntry, hdr: &SiftSecBlockHdr) -> Result<(), sift_host::SiftError> {
    if !alloc_size_valid(hdr.raw_len) {
        return Err(corrupt_err(format!("Section 0x{:04x} has an invalid blocked header.", sec.tag)));
    }
    sift_f2_part::sec_comp::validate_blocked_hdr_fields(sec.tag, sec.len, hdr)
}
use sift_pg_base::pg::PgMemCtx;
fn compression_context<'a>(cx: &'a mut Option<PgMemCtx<'_>>) -> Result<&'a HostMemCtx, sift_host::SiftError> {
    let owner = match cx {
        Some(owner) => owner,
        None => cx.insert(sift_f2d_mcxt_create(None, c"sift compressed sections")?),
    };
    Ok(unsafe { &*owner.mcxt().as_ptr() })
}
crate::records! {
    SiftSecBlockHdr { magic, version, alg, block_size, nblocks, raw_len, dir_crc32c, reserved }
    SiftSecBlockDesc { off, comp_len, raw_len, crc32c, alg, flags }
}
fn compress_section_blocked(
    sec: &mut CCrcSecInput,
    alg: c_int,
    cxp: &mut Option<PgMemCtx<'_>>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let blk_sz = SIFT_SEC_BLOCK_SIZE;
        let nblocks = sec.len.div_ceil(u64::from(blk_sz)) as u32;
        let dir_bytes = (core::mem::size_of::<SiftSecBlockHdr>() as u64)
            + u64::from(nblocks) * (core::mem::size_of::<SiftSecBlockDesc>() as u64);
        let max_out = dir_bytes + sec.len;
        let comp_bound = sift_f2d_colz_bound(alg, blk_sz as usize);
        if !alloc_size_valid(max_out) || comp_bound == 0 {
            return Ok(false);
        }
        let out = alloc_typed_in::<u8>(context_ptr(Some(compression_context(cxp)?)), max_out as usize, false)?;
        let out_sl = crate::f2::storage::common::raw_slice_mut(out, max_out as usize);
        let (hdr_bytes, rest) = out_sl.split_at_mut(core::mem::size_of::<SiftSecBlockHdr>());
        let (desc_bytes, payload_sl) = rest.split_at_mut((nblocks as usize) * core::mem::size_of::<SiftSecBlockDesc>());
        let sec_bytes = sift_pg_base::guard::some_slice(sec.data.cast::<u8>(), sec.len as usize).unwrap_or(&[]);
        let mut comp_buf = vec![0u8; comp_bound];
        let mut fill_buf = if sec.fill.is_some() { vec![0u8; blk_sz as usize] } else { Vec::new() };
        let mut pos = dir_bytes;
        for b in 0..nblocks {
            let raw_off = u64::from(b) * u64::from(blk_sz);
            let raw_len = u64::from(blk_sz).min(sec.len - raw_off) as u32;
            let src_sl: &[u8] = if let Some(fill_fn) = sec.fill {
                check_interrupts()?;
                fill_fn(sec.fill_arg, raw_off, u64::from(raw_len), fill_buf.as_mut_ptr().cast());
                &fill_buf[..raw_len as usize]
            } else {
                &sec_bytes[raw_off as usize..raw_off as usize + raw_len as usize]
            };
            let clen = sift_colz_compress(
                c_int::from(alg),
                0,
                src_sl.as_ptr(),
                raw_len as usize,
                comp_buf.as_mut_ptr(),
                comp_bound,
            );
            let pay_at = (pos - dir_bytes) as usize;
            let (store_len, store_alg) = if clen > 0 && clen < (raw_len as usize) {
                payload_sl[pay_at..pay_at + clen].copy_from_slice(&comp_buf[..clen]);
                (clen as u32, alg as u16)
            } else {
                payload_sl[pay_at..pay_at + raw_len as usize].copy_from_slice(src_sl);
                (raw_len, SIFT_CC_ALG_NONE as u16)
            };
            let blk_crc = crc32c(&payload_sl[pay_at..pay_at + store_len as usize]);
            let desc =
                SiftSecBlockDesc { off: pos, comp_len: store_len, raw_len, crc32c: blk_crc, alg: store_alg, flags: 0 };
            let dsz = core::mem::size_of::<SiftSecBlockDesc>();
            desc_bytes[b as usize * dsz..(b as usize + 1) * dsz]
                .copy_from_slice(crate::host::record_bytes(core::slice::from_ref(&desc)));
            pos += u64::from(store_len);
        }
        let mut hdr = SiftSecBlockHdr {
            magic: SIFT_SEC_BLK_MAGIC,
            version: SIFT_SEC_BLK_VER,
            alg: alg as u16,
            block_size: blk_sz,
            nblocks,
            raw_len: sec.len,
            dir_crc32c: 0,
            reserved: 0,
        };
        let mut h = Crc32cHasher::new();
        h.update(crate::host::record_bytes(core::slice::from_ref(&hdr)));
        h.update(desc_bytes);
        hdr.dir_crc32c = h.finalize();
        hdr_bytes.copy_from_slice(crate::host::record_bytes(core::slice::from_ref(&hdr)));
        sec.data = out.cast();
        sec.len = pos;
        sec.fill = None;
        sec.fill_arg = ptr::null_mut();
        sec.flags = (sec.flags & !(SIFT_SEC_FLAG_NO_CRC | SIFT_SEC_FLAG_COMPRESSED)) | SIFT_SEC_FLAG_BLOCKED;
        Ok(true)
    }
}
fn compress_sections_impl<'a>(
    secs: &mut [CCrcSecInput],
    allow_blocked: bool,
    allow_f24_comp: bool,
) -> Result<Option<PgMemCtx<'a>>, sift_host::SiftError> {
    unsafe {
        let alg =
            if sift_f2d_colz_available(c_int::from(SIFT_CC_ALG_ZSTD)) { SIFT_CC_ALG_ZSTD } else { SIFT_CC_ALG_LZ4 };
        if !sift_f2d_colz_available(c_int::from(alg)) {
            return Ok(None);
        }
        let mut cx = None;
        let comp_hdr_sz = core::mem::size_of::<SiftSecCompression>() as u64;
        for sec in secs.iter_mut() {
            if !section_allows_compress(sec.tag)
                || (!allow_f24_comp && sec.tag == SEC_LOOKUP_DEPS)
                || (sec.flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)) != 0
                || sec.len <= comp_hdr_sz
                || !alloc_size_valid(sec.len)
                || sec.len > SIFT_SEC_DECOMP_MAX
            {
                continue;
            }
            if allow_blocked
                && section_allows_blocked(sec.tag)
                && sec.len > u64::from(SIFT_SEC_BLOCK_SIZE)
                && (sec.tag != SEC_LOOKUP_DEPS || sec.fill.is_some())
                && compress_section_blocked(sec, c_int::from(alg), &mut cx)?
            {
                continue;
            }
            if sec.fill.is_some() {
                continue;
            }
            let bound = sift_f2d_colz_bound(c_int::from(alg), sec.len as usize);
            if bound == 0 || !alloc_size_valid((bound as u64) + comp_hdr_sz) {
                continue;
            }
            let data = alloc_typed_in::<u8>(
                context_ptr(Some(compression_context(&mut cx)?)),
                bound + (comp_hdr_sz as usize),
                false,
            )?;
            let clen = sift_colz_compress(
                c_int::from(alg),
                0,
                sec.data.cast::<u8>(),
                sec.len as usize,
                data.add(comp_hdr_sz as usize),
                bound,
            );
            if clen == 0 || (clen as u64) + comp_hdr_sz >= sec.len {
                pg_free(data.cast::<u8>());
                continue;
            }
            let hdr = SiftSecCompression { raw_len: sec.len, alg, reserved: [0; 7] };
            ptr::write_unaligned(data.cast::<SiftSecCompression>(), hdr);
            sec.data = data.cast();
            sec.len = (clen as u64) + comp_hdr_sz;
            sec.flags = (sec.flags & !SIFT_SEC_FLAG_NO_CRC) | SIFT_SEC_FLAG_COMPRESSED;
        }
        Ok(cx)
    }
}
fn decompress(tag: u16, alg: u16, comp: &[u8], dst: &mut [u8]) -> Result<(), sift_host::SiftError> {
    // SAFETY: both slices are borrowed for the call.
    if unsafe { sift_colz_decompress(c_int::from(alg), comp.as_ptr(), comp.len(), dst.as_mut_ptr(), dst.len()) } {
        return Ok(());
    }
    Err(corrupt_err(format!("Section 0x{tag:04x} could not be decompressed.")))
}
/// Decodes the block `blk` into `dst`, which has its decoded length.
fn decode_one_block(
    rel: &HostRel,
    sec: PartSection<'_>,
    dir: &CSecBlockDir,
    blk: u32,
    dst: &mut [u8],
) -> Result<(), sift_host::SiftError> {
    let (bd, tag) = (&dir.descs()[blk as usize], sec.entry().tag);
    let check = |stored: &[u8]| {
        if crc32c(stored) == bd.crc32c {
            return Ok(());
        }
        Err(corrupt_err(format!("Section 0x{tag:04x} block {blk} checksum mismatch.")))
    };
    if bd.alg == u16::from(SIFT_CC_ALG_NONE) {
        sec.read_stored(rel, bd.off, dst)?;
        check(dst)?;
    } else {
        if !sift_f2d_colz_available(c_int::from(bd.alg)) {
            return Err(unsupported_err(
                format!("sift: section 0x{tag:04x} block {blk} uses unavailable compression algorithm {}", bd.alg),
                "Build pg_sift with support for the compression library that wrote the section.",
            ));
        }
        let mut scratch = BlockScratchGuard::take(bd.comp_len as usize);
        let comp = scratch.slice_mut(bd.comp_len as usize);
        sec.read_stored(rel, bd.off, comp)?;
        check(comp)?;
        if decompress(tag, bd.alg, comp, dst).is_err() {
            return Err(corrupt_err(format!("Section 0x{tag:04x} block {blk} could not be decompressed.")));
        }
    }
    STAT_BLOCKS_DECODED.fetch_add(1, Ordering::Relaxed);
    STAT_BYTES_DECODED.fetch_add(u64::from(bd.raw_len), Ordering::Relaxed);
    STAT_COMP_BYTES_READ.fetch_add(u64::from(bd.comp_len), Ordering::Relaxed);
    Ok(())
}
/// Decodes `blk` into the slot of the directory that was not used for the longest time and hands it to `f`.
fn with_decoded_block<T>(
    rel: &HostRel,
    sec: PartSection<'_>,
    dir: &CSecBlockDir,
    blk: u32,
    f: impl FnOnce(&[u8]) -> T,
) -> Result<T, sift_host::SiftError> {
    if let Some(slot) = dir.cached(blk) {
        dir.touch(slot);
        STAT_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        return Ok(slot.lend(blk, dir.descs()[blk as usize].raw_len as usize, f));
    }
    let empty = |s: &&CachedBlock| s.blk.get() == u32::MAX;
    let slot = dir.cache.iter().find(empty).or_else(|| dir.cache.iter().min_by_key(|s| s.age.get()));
    let Some(slot) = slot else { return Err(oom_err()) };
    let raw_len = dir.descs()[blk as usize].raw_len as usize;
    let data = match slot.data.replace(None) {
        Some(d) => d,
        None => {
            // SAFETY: the context of the directory lives as long as the directory.
            NonNull::new(unsafe {
                alloc_typed_in::<u8>(context_ptr(dir.cx.as_ref()), dir.hdr.block_size as usize, false)?
            })
            .ok_or_else(oom_err)?
        }
    };
    slot.blk.set(u32::MAX);
    // SAFETY: the buffer has the size of a block and left its slot, so nothing else names it.
    let decoded =
        decode_one_block(rel, sec, dir, blk, unsafe { sift_pg_base::guard::opt_slice_mut(data.as_ptr(), raw_len) });
    slot.data.set(Some(data));
    decoded?;
    slot.blk.set(blk);
    dir.touch(slot);
    Ok(slot.lend(blk, raw_len, f))
}
fn check_comp_hdr(sec: &CSecDirEntry, hdr: &SiftSecCompression) -> Result<(), sift_host::SiftError> {
    if (sec.flags & SIFT_SEC_FLAG_NO_CRC) != 0
        || sec.len <= (core::mem::size_of::<SiftSecCompression>() as u64)
        || !alloc_size_valid(hdr.raw_len)
        || hdr.raw_len > SIFT_SEC_DECOMP_MAX
        || hdr.raw_len <= sec.len
        || !section_codec_valid(sec.tag, hdr.alg)
        || hdr.reserved != [0; 7]
    {
        return Err(corrupt_err(format!("Section 0x{:04x} has an invalid compression header.", sec.tag)));
    }
    if !sift_f2d_colz_available(c_int::from(hdr.alg)) {
        return Err(unsupported_err(
            format!("sift: section 0x{:04x} uses unavailable compression algorithm {}", sec.tag, hdr.alg),
            "Build pg_sift with support for the compression library that wrote the section.",
        ));
    }
    Ok(())
}
fn preagg_section_compat(sec: &CCrcSecInput) -> u64 {
    unsafe {
        if sec.data.is_null()
            || sec.fill.is_some()
            || (sec.flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)) != 0
        {
            return 0;
        }
        let (raw, raw_len) = if sec.tag == SEC_PREAGG || sec.tag == SEC_PREAGG_ROLLUP {
            (sec.data.cast::<u8>(), sec.len)
        } else if sec.tag == SEC_DERIVED_LIST {
            if (sec.len as usize) < SIFT_DERIVED_HDR_SIZE {
                return 0;
            }
            let dhdr = ptr::read_unaligned(sec.data.cast::<CSiftDerivedListHdr>());
            let (magic, preagg_off, preagg_len) = (dhdr.magic, dhdr.preagg_off, dhdr.preagg_len);
            if magic != SIFT_DERIVED_MAGIC
                || (preagg_len as usize) < SIFT_PREAGG_HDR_SIZE
                || (preagg_off as usize) < SIFT_DERIVED_HDR_SIZE
                || u64::from(preagg_off) + u64::from(preagg_len) > sec.len
            {
                return 0;
            }
            (sec.data.cast::<u8>().add(preagg_off as usize), u64::from(preagg_len))
        } else {
            return 0;
        };
        if (raw_len as usize) < SIFT_PREAGG_HDR_SIZE {
            return 0;
        }
        let phdr = ptr::read_unaligned(raw.cast::<CSiftPreaggSecHdr>());
        if phdr.magic != SIFT_PREAGG_MAGIC {
            return 0;
        }
        if phdr.version >= SIFT_PREAGG_SEEK_VERSION {
            SIFT_F24_PAG2_COMPACT | SIFT_F24_SOA_PAG2 | SIFT_F25_PAG2_SEEK
        } else if phdr.version >= SIFT_PREAGG_SOA_VERSION {
            SIFT_F24_PAG2_COMPACT | SIFT_F24_SOA_PAG2
        } else if phdr.version >= SIFT_PREAGG_VERSION {
            SIFT_F24_PAG2_COMPACT
        } else {
            0
        }
    }
}
fn decode_small_compressed_section(
    rel: &HostRel,
    sec: PartSection<'_>,
    dst: &mut Vec<u8>,
) -> Result<bool, sift_host::SiftError> {
    let sr = sec.entry();
    // Any valid compressed section with raw_len <= 64 KiB has sr.len < raw_len <= 64 KiB.
    if sr.len <= COMP_HDR_SIZE as u64 || sr.len >= u64::from(SIFT_SEC_BLOCK_SIZE) {
        return Ok(false);
    }
    let mut scratch = BlockScratchGuard::take(sr.len as usize);
    let comp = scratch.slice_mut(sr.len as usize);
    sec.read_stored(rel, 0, comp)?;
    sec.check_crc(comp)?;
    let hdr = SiftSecCompression::decode(comp)?;
    check_comp_hdr(sr, &hdr)?;
    if hdr.raw_len == 0 || hdr.raw_len > u64::from(SIFT_SEC_BLOCK_SIZE) {
        return Ok(false);
    }
    dst.resize(hdr.raw_len as usize, 0);
    decompress(sr.tag, u16::from(hdr.alg), &comp[COMP_HDR_SIZE..], dst)?;
    Ok(true)
}
const COMP_HDR_SIZE: usize = SiftSecCompression::WIRE_SIZE;
mod blk_cache;
mod blocked_sections;
pub use blocked_sections::*;
