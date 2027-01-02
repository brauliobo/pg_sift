use crate::f2::storage::abi::base::{
    CGranuleDesc, PG_MAX_ALLOC_SIZE, SEC_TID_HASH, SIFT_GRANULE_ROWS, pg_free, sift_f2d_alloc_huge,
    sift_f2d_cache_adopt_and_commit, sift_f2d_cache_room, sift_f2d_mcxt_create, sift_f2d_part_read_tids_try,
};
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftRows};
use crate::f2::storage::common::{corrupt_data_err, corrupt_err, unsupported_err};
use crate::storage::abi::{PartSection, PartViewRef, plain::records_as_bytes_mut};
use core::ffi::{c_char, c_int};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::HostRel;
use sift_f2_part::tid::{
    SIFT_TID_HASH_FLAG_RPACK, SIFT_TID_HASH_MAGIC, SIFT_TID_HASH_MIN_ROWS, SIFT_TID_HASH_V2_LOAD, SIFT_TID_HASH_VER_V2,
    SIFT_TID_HASH_VER_V3, TidHashHdr, TidHashSlotV2, TidHashSlotV3, tid_hash_bucket, tid_hash_fp, tid_hash_log2,
};
use sift_pg_base::pg::PgBox;
const GRANULE_BITS: u32 = 16;
const GRANULE_MASK: u64 = (1u64 << GRANULE_BITS) - 1;
const CHECK_CHUNK: usize = 2048;
#[repr(C)]
struct CTidDir {
    n: u64,
    entry: *mut u64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTidHashHit {
    pub row_idx: u32,
    pub granule_id: u32,
}
pub use sift_pg_col::host::types::CTidHashBuild;
static TID_HASH_LOOKUPS: AtomicU64 = AtomicU64::new(0);
static TID_HASH_GRANULES: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
pub fn sift_rs_tid_hash_stats(reset: bool, lookups_out: &mut u64, granules_out: &mut u64) {
    let l = TID_HASH_LOOKUPS.load(Ordering::Relaxed);
    let g = TID_HASH_GRANULES.load(Ordering::Relaxed);
    if reset {
        TID_HASH_LOOKUPS.store(0, Ordering::Relaxed);
        TID_HASH_GRANULES.store(0, Ordering::Relaxed);
    }
    *lookups_out = l;
    *granules_out = g;
}
#[inline]
fn restore_offsets(start: &mut [u32]) {
    start.copy_within(..start.len() - 1, 1);
    start[0] = 0;
}
pub fn sift_tid_hash_slot_bytes(version: u16) -> u64 {
    if version == SIFT_TID_HASH_VER_V3 {
        core::mem::size_of::<TidHashSlotV3>() as u64
    } else {
        core::mem::size_of::<TidHashSlotV2>() as u64
    }
}
fn sift_tid_hash_alloc<'a>(nrows: u64, ng: u32, rpack: bool, len: Option<&mut u64>) -> Option<PgBox<'a, TidHashHdr>> {
    unsafe {
        let log2_buckets = tid_hash_log2(nrows, SIFT_TID_HASH_V2_LOAD).min(30);
        let nb = 1u64 << log2_buckets;
        let start_bytes = (nb + 1) * (core::mem::size_of::<u32>() as u64);
        let v3 = ng > u32::from(u16::MAX) + 1;
        let slot_bytes = if v3 {
            core::mem::size_of::<TidHashSlotV3>() as u64
        } else {
            core::mem::size_of::<TidHashSlotV2>() as u64
        };
        let total = (core::mem::size_of::<TidHashHdr>() as u64) + start_bytes + nrows * slot_bytes;
        if let Some(len) = len {
            *len = total;
        }
        let hdr = sift_f2d_alloc_huge(None, total as usize, false)
            .map(|buf| buf.into_raw().cast::<core::ffi::c_void>())
            .ok()?
            .cast::<TidHashHdr>();
        let h = TidHashHdr {
            magic: SIFT_TID_HASH_MAGIC,
            version: if v3 { SIFT_TID_HASH_VER_V3 } else { SIFT_TID_HASH_VER_V2 },
            flags: if rpack { SIFT_TID_HASH_FLAG_RPACK } else { 0 },
            log2_buckets,
            nrows: nrows as u32,
        };
        ptr::write(hdr, h);
        sift_pg_base::guard::opt_slice_mut(hdr.add(1).cast::<core::mem::MaybeUninit<u32>>(), nb as usize + 1)
            .fill(core::mem::MaybeUninit::new(0));
        PgBox::from_raw(hdr)
    }
}
pub unsafe extern "C" fn sift_tid_hash_build(
    rows: *const sift_abi::handles::SiftRows,
    level: u16,
    gstart: *const c_int,
    ng: c_int,
    rpack: bool,
    len: *mut u64,
) -> *mut c_char {
    unsafe {
        if rows.is_null() || gstart.is_null() || ng <= 0 {
            return ptr::null_mut();
        }
        let r = &*rows.cast::<CSiftRows>();
        let (nrows, tids_ptr, nsort, ncol_ids) = (r.nrows, r.tid, r.nsort, r.ncol_ids);
        if level == 0
            || (nsort == 0 && !rpack)
            || ncol_ids == 0
            || (nrows as u64) < SIFT_TID_HASH_MIN_ROWS
            || (nrows as u64) > u64::from(u32::MAX)
        {
            return ptr::null_mut();
        }
        let Some(buffer) = sift_tid_hash_alloc(nrows as u64, ng as u32, rpack, len.as_mut()) else {
            return ptr::null_mut();
        };
        let hdr = buffer.into_raw();
        let h = *hdr;
        let nb = 1u32 << h.log2_buckets;
        let (start, tids, gs) = (
            hdr.add(1).cast::<u32>(),
            sift_pg_base::guard::opt_slice(tids_ptr, nrows.max(0) as usize),
            sift_pg_base::guard::opt_slice(gstart, (ng + 1).max(0) as usize),
        );
        let slots_base = start.add((nb + 1) as usize).cast::<u8>();
        let start = sift_pg_base::guard::opt_slice_mut(start, nb as usize + 1);
        for &tid in tids {
            let b = tid_hash_bucket(tid, h.log2_buckets) as usize;
            start[b + 1] += 1;
        }
        for b in 0..(nb as usize) {
            start[b + 1] += start[b];
        }
        let mut slots = if h.version == SIFT_TID_HASH_VER_V3 {
            let p = slots_base.cast::<core::mem::MaybeUninit<TidHashSlotV3>>();
            TidSlots::V3(sift_pg_base::guard::opt_slice_mut(p, nrows.max(0) as usize))
        } else {
            let p = slots_base.cast::<core::mem::MaybeUninit<TidHashSlotV2>>();
            TidSlots::V2(sift_pg_base::guard::opt_slice_mut(p, nrows.max(0) as usize))
        };
        for g in 0..(ng as usize) {
            for (r, &tid) in tids.iter().enumerate().take(gs[g + 1] as usize).skip(gs[g] as usize) {
                let b = tid_hash_bucket(tid, h.log2_buckets) as usize;
                push_tid_slot(&mut slots, start, b, r as u32, g as u32, tid_hash_fp(tid));
            }
        }
        restore_offsets(start);
        hdr.cast::<c_char>()
    }
}
enum TidSlots<'a> {
    V2(&'a mut [core::mem::MaybeUninit<TidHashSlotV2>]),
    V3(&'a mut [core::mem::MaybeUninit<TidHashSlotV3>]),
}
const _: () = assert!(core::mem::align_of::<TidHashSlotV2>() <= 4 && core::mem::align_of::<TidHashSlotV3>() <= 4);
#[inline]
fn push_tid_slot(slots: &mut TidSlots<'_>, start: &mut [u32], bucket: usize, row_idx: u32, granule_id: u32, fp16: u16) {
    let pos = start[bucket] as usize;
    start[bucket] = (pos + 1) as u32;
    match slots {
        TidSlots::V3(s) => {
            s[pos].write(TidHashSlotV3 { row_idx, granule_id, fp16, pad: 0 });
        }
        TidSlots::V2(s) => {
            s[pos].write(TidHashSlotV2 { row_idx, fp16, granule_id: granule_id as u16 });
        }
    }
}
pub unsafe extern "C" fn sift_tid_hash_build_begin(b: *mut CTidHashBuild, nrows: u64, ng: u32, len: *mut u64) {
    unsafe {
        let hdr = sift_tid_hash_alloc(nrows, ng, false, len.as_mut()).map_or(ptr::null_mut(), PgBox::into_raw);
        let cap = (nrows.max(1)) as usize;
        let bkt = sift_f2d_alloc_huge(None, cap * core::mem::size_of::<u32>(), false)
            .map(|buf| buf.into_raw().cast::<core::ffi::c_void>())
            .unwrap_or(ptr::null_mut())
            .cast::<u32>();
        let fp = sift_f2d_alloc_huge(None, cap * core::mem::size_of::<u16>(), false)
            .map(|buf| buf.into_raw().cast::<core::ffi::c_void>())
            .unwrap_or(ptr::null_mut())
            .cast::<u16>();
        let builder = &mut *b;
        builder.hdr = hdr;
        builder.bkt = bkt;
        builder.fp = fp;
        builder.pos = 0;
    }
}
pub unsafe extern "C" fn sift_tid_hash_build_add(b: *mut CTidHashBuild, tids: *const u64, n: u32) {
    unsafe {
        if b.is_null() || tids.is_null() || n == 0 {
            return;
        }
        let br = &mut *b;
        let (log2_b, start, ts) =
            ((&*br.hdr).log2_buckets, br.hdr.add(1).cast::<u32>(), sift_pg_base::guard::opt_slice(tids, n as usize));
        let start = sift_pg_base::guard::opt_slice_mut(start, (1usize << log2_b) + 1);
        let bkts = crate::f2::storage::common::raw_slice_mut(br.bkt, br.pos as usize + n as usize);
        let fps = crate::f2::storage::common::raw_slice_mut(br.fp, br.pos as usize + n as usize);
        for &tid in ts {
            let p = br.pos as usize;
            let bkt = tid_hash_bucket(tid, log2_b);
            bkts[p] = bkt;
            fps[p] = tid_hash_fp(tid);
            start[(bkt + 1) as usize] += 1;
            br.pos += 1;
        }
    }
}
pub unsafe extern "C" fn sift_tid_hash_build_end(
    b: *mut CTidHashBuild,
    dir: *const CGranuleDesc,
    ng: u32,
) -> *mut c_char {
    unsafe {
        let br = &mut *b;
        let h = *br.hdr;
        let nb = 1u32 << h.log2_buckets;
        let start = br.hdr.add(1).cast::<u32>();
        let slots_base = start.add((nb + 1) as usize).cast::<u8>();
        let start = sift_pg_base::guard::opt_slice_mut(start, nb as usize + 1);
        for k in 0..(nb as usize) {
            start[k + 1] += start[k];
        }
        let gslice = if ng == 0 { &[] } else { sift_pg_base::guard::opt_slice(dir, ng as usize) };
        let mut slots = if h.version == SIFT_TID_HASH_VER_V3 {
            let p = slots_base.cast::<core::mem::MaybeUninit<TidHashSlotV3>>();
            TidSlots::V3(sift_pg_base::guard::opt_slice_mut(p, h.nrows as usize))
        } else {
            let p = slots_base.cast::<core::mem::MaybeUninit<TidHashSlotV2>>();
            TidSlots::V2(sift_pg_base::guard::opt_slice_mut(p, h.nrows as usize))
        };
        let bkts = sift_pg_base::guard::some_slice(br.bkt, h.nrows as usize).unwrap_or(&[]);
        let fps = sift_pg_base::guard::some_slice(br.fp, h.nrows as usize).unwrap_or(&[]);
        for (g, gd) in gslice.iter().enumerate() {
            for p in gd.row_base..(gd.row_base + u64::from(gd.nrows)) {
                push_tid_slot(&mut slots, start, bkts[p as usize] as usize, p as u32, g as u32, fps[p as usize]);
            }
        }
        pg_free(br.bkt.cast::<u8>());
        pg_free(br.fp.cast::<u8>());
        restore_offsets(start);
        br.hdr.cast::<c_char>()
    }
}
fn hash_section(part: PartViewRef<'_>) -> Result<PartSection<'_>, sift_host::SiftError> {
    part.section(SEC_TID_HASH).ok_or_else(|| corrupt_err("sift: a part lacks its address hash directory"))
}
pub fn sift_rs_tid_hash_read_header(
    rel: &HostRel,
    section: PartSection<'_>,
    nrows: u64,
) -> Result<TidHashHdr, sift_host::SiftError> {
    let mut bytes = [0; TidHashHdr::WIRE_SIZE];
    section.read_at(rel, 0, &mut bytes)?;
    let hdr = TidHashHdr::decode(&bytes)?;
    if hdr.magic == SIFT_TID_HASH_MAGIC && hdr.version == 1 {
        return Err(unsupported_err("sift: TID hash v1 is retired", "REINDEX the index to rebuild it in Format 2.3."));
    }
    let slot_bytes = sift_tid_hash_slot_bytes(hdr.version);
    let expect_len =
        (core::mem::size_of::<TidHashHdr>() as u64) + ((1u64 << hdr.log2_buckets.min(31)) + 1) * 4 + nrows * slot_bytes;
    if hdr.magic != SIFT_TID_HASH_MAGIC
        || (hdr.version != SIFT_TID_HASH_VER_V2 && hdr.version != SIFT_TID_HASH_VER_V3)
        || u64::from(hdr.nrows) != nrows
        || hdr.log2_buckets == 0
        || hdr.log2_buckets > 30
        || section.entry().len != expect_len
    {
        return Err(corrupt_err("sift: an address hash directory is not the size of its part"));
    }
    Ok(hdr)
}
fn decode_slot(bytes: &[u8]) -> TidHashSlotV3 {
    if bytes.len() == TidHashSlotV3::WIRE_SIZE {
        TidHashSlotV3::decode(bytes)
    } else {
        let slot = TidHashSlotV2::decode(bytes);
        TidHashSlotV3 { row_idx: slot.row_idx, granule_id: u32::from(slot.granule_id), fp16: slot.fp16, pad: 0 }
    }
}
pub fn sift_rs_tid_hash_check(rel: &HostRel, part: PartViewRef<'_>, nrows: u64) -> Result<(), sift_host::SiftError> {
    let section = hash_section(part)?;
    let hdr = sift_rs_tid_hash_read_header(rel, section, nrows)?;
    let slot_bytes = sift_tid_hash_slot_bytes(hdr.version);
    let nb = 1u64 << hdr.log2_buckets;
    let hdr_sz = core::mem::size_of::<TidHashHdr>() as u64;
    let entries_at = hdr_sz + (nb + 1) * 4;
    let ngranules = part.ngranules();
    let mut starts = [0u32; CHECK_CHUNK];
    let mut prev = 0u32;
    for at in (0..nb + 1).step_by(CHECK_CHUNK) {
        let n = (CHECK_CHUNK as u64).min(nb + 1 - at);
        section.read_at(rel, hdr_sz + at * 4, records_as_bytes_mut(&mut starts[..n as usize]))?;
        for (i, &cur) in starts.iter().enumerate().take(n as usize) {
            if cur < prev || u64::from(cur) > nrows || (at + (i as u64) == 0 && cur != 0) {
                return Err(corrupt_err("sift: an address hash directory has buckets that do not follow one another"));
            }
            prev = cur;
        }
    }
    if u64::from(prev) != nrows {
        return Err(corrupt_err(format!(
            "sift: an address hash directory holds {prev} entries for the {nrows} rows of its part"
        )));
    }
    let mut raw_buf = vec![0u8; CHECK_CHUNK * core::mem::size_of::<TidHashSlotV3>()];
    for at in (0..nrows).step_by(CHECK_CHUNK) {
        let n = (CHECK_CHUNK as u64).min(nrows - at);
        sift_pg_base::pg::error::check_interrupts()?;
        let bytes = &mut raw_buf[..(n * slot_bytes) as usize];
        section.read_at(rel, entries_at + at * slot_bytes, bytes)?;
        for sl in bytes.chunks_exact(slot_bytes as usize).map(decode_slot) {
            if sl.granule_id >= ngranules || u64::from(sl.row_idx) >= nrows || sl.pad != 0 {
                return Err(corrupt_data_err(
                    "sift: an address hash directory names a row that its part does not have",
                ));
            }
        }
    }
    Ok(())
}
mod hash_probe;
pub use hash_probe::*;
