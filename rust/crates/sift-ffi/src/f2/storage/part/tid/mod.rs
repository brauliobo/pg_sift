//! Live C-ABI cutover for `src/col/f2/tid/dir.c` and `src/col/f2/tid/hash.c`,
//! backed by `sift_f2_part::tid`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::tid::{
    SIFT_TID_HASH_FLAG_RPACK, SIFT_TID_HASH_MAGIC, SIFT_TID_HASH_MIN_ROWS, SIFT_TID_HASH_V2_LOAD,
    SIFT_TID_HASH_VER_V2, SIFT_TID_HASH_VER_V3, TidHashHdr, TidHashSlotV2, TidHashSlotV3,
    tid_hash_bucket, tid_hash_fp, tid_hash_log2,
};

use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::abi::{
    CGranuleDesc, CSecDirEntry, PG_MAX_ALLOC_SIZE, SEC_TID_HASH, SIFT_GRANULE_ROWS, pg_alloc,
    pg_free, sift_f2d_alloc_huge, sift_f2d_cache_adopt_and_commit, sift_f2d_cache_room,
    sift_f2d_mcxt_create, sift_f2d_mcxt_delete, sift_f2d_mcxt_reset, sift_f2d_mcxt_switch,
    sift_f2d_part_read_sec_bytes_try, sift_f2d_part_read_tids_try, sift_f2d_part_section,
    sift_f2d_pin_granule_tids_try,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftF2PartPin, CSiftPart, CSiftRows};
use crate::f2d_storage_ffi::{
    corrupt_data_err, corrupt_err, err_from_buf, oom_err, unsupported_err,
};
use crate::ffi_guard;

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

#[repr(C)]
#[derive(Debug)]
pub struct CTidHashBuild {
    pub hdr: *mut TidHashHdr,
    pub bkt: *mut u32,
    pub fp: *mut u16,
    pub pos: u64,
}

#[repr(C)]
#[derive(Debug)]
pub struct CTidHashProbe {
    pub hdr: TidHashHdr,
    pub granule: u32,
    pub tids: *mut u64,
}

pub type CTidHashMatchFn = unsafe extern "C" fn(arg: *mut c_void, granule: u32, row: u16);

static TID_HASH_LOOKUPS: AtomicU64 = AtomicU64::new(0);
static TID_HASH_GRANULES: AtomicU64 = AtomicU64::new(0);

/// Reads and optionally resets TID hash lookup stats for `sift_test_f2_tid_hash_stats`.
///
/// # Safety
/// `lookups_out` and `granules_out` must be writable.
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_rs_tid_hash_stats(
    reset: bool,
    lookups_out: *mut u64,
    granules_out: *mut u64,
) {
    let l = TID_HASH_LOOKUPS.load(Ordering::Relaxed);
    let g = TID_HASH_GRANULES.load(Ordering::Relaxed);
    if reset {
        TID_HASH_LOOKUPS.store(0, Ordering::Relaxed);
        TID_HASH_GRANULES.store(0, Ordering::Relaxed);
    }
    // SAFETY: caller guarantees output pointers are writable.
    unsafe {
        *lookups_out = l;
        *granules_out = g;
    }
}

#[inline]
unsafe fn restore_offsets(start: *mut u32, nb: u32) {
    // SAFETY: `start` has `nb + 1` u32 entries.
    unsafe {
        ptr::copy(start, start.add(1), nb as usize);
        *start = 0;
    }
}

/// Returns byte size of one TID hash slot for `version`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tid_hash_slot_bytes(version: u16) -> u64 {
    if version == SIFT_TID_HASH_VER_V3 {
        core::mem::size_of::<TidHashSlotV3>() as u64
    } else {
        core::mem::size_of::<TidHashSlotV2>() as u64
    }
}

/// # Safety
/// `len` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tid_hash_alloc(
    nrows: u64,
    ng: u32,
    rpack: bool,
    len: *mut u64,
) -> *mut TidHashHdr {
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
    if !len.is_null() {
        // SAFETY: `len` is writable.
        unsafe { *len = total };
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates in CurrentMemoryContext via SIFT_HOST_TRY.
    let hdr = unsafe { sift_f2d_alloc_huge(ptr::null_mut(), total as usize, false, &mut eb) }
        .cast::<TidHashHdr>();
    if hdr.is_null() {
        return ptr::null_mut();
    }
    let h = TidHashHdr {
        magic: SIFT_TID_HASH_MAGIC,
        version: if v3 {
            SIFT_TID_HASH_VER_V3
        } else {
            SIFT_TID_HASH_VER_V2
        },
        flags: if rpack { SIFT_TID_HASH_FLAG_RPACK } else { 0 },
        log2_buckets,
        nrows: nrows as u32,
    };
    // SAFETY: writes header and zeros bucket start array.
    unsafe {
        ptr::write(hdr, h);
        ptr::write_bytes(hdr.add(1).cast::<u8>(), 0, start_bytes as usize);
    }
    hdr
}

/// # Safety
/// `rows`, `gstart`, and `len` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tid_hash_build(
    rows: *const c_void,
    level: u16,
    gstart: *const c_int,
    ng: c_int,
    rpack: bool,
    len: *mut u64,
) -> *mut c_char {
    if rows.is_null() || gstart.is_null() || ng <= 0 {
        return ptr::null_mut();
    }
    // SAFETY: `rows` points to a valid `SiftRows`.
    let r = unsafe { &*rows.cast::<CSiftRows>() };
    let nrows = r.nrows;
    let tids_ptr = r.tid;
    let nsort = r.nsort;
    let ncol_ids = r.ncol_ids;
    if level == 0
        || (nsort == 0 && !rpack)
        || ncol_ids == 0
        || (nrows as u64) < SIFT_TID_HASH_MIN_ROWS
        || (nrows as u64) > u64::from(u32::MAX)
    {
        return ptr::null_mut();
    }
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let hdr = unsafe { sift_tid_hash_alloc(nrows as u64, ng as u32, rpack, len) };
    if hdr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let h = unsafe { *hdr };
    let nb = 1u32 << h.log2_buckets;
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let start = unsafe { hdr.add(1).cast::<u32>() };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let tids = unsafe { slice::from_raw_parts(tids_ptr, nrows as usize) };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let gs = unsafe { slice::from_raw_parts(gstart, (ng + 1) as usize) };
    for &tid in tids {
        let b = tid_hash_bucket(tid, h.log2_buckets) as usize;
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *start.add(b + 1) += 1 };
    }
    for b in 0..(nb as usize) {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *start.add(b + 1) += *start.add(b) };
    }
    let is_v3 = h.version == SIFT_TID_HASH_VER_V3;
    // SAFETY: `slots_base` points right past `nb + 1` bucket start offsets.
    let slots_base = unsafe { start.add((nb + 1) as usize).cast::<u8>() };
    for g in 0..(ng as usize) {
        for (r, &tid) in tids
            .iter()
            .enumerate()
            .take(gs[g + 1] as usize)
            .skip(gs[g] as usize)
        {
            let b = tid_hash_bucket(tid, h.log2_buckets) as usize;
            // SAFETY: writes slot at bucket cursor `b`.
            unsafe {
                push_tid_slot(
                    is_v3,
                    start,
                    slots_base,
                    b,
                    r as u32,
                    g as u32,
                    tid_hash_fp(tid),
                );
            }
        }
    }
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    unsafe { restore_offsets(start, nb) };
    hdr.cast::<c_char>()
}

#[inline]
unsafe fn push_tid_slot(
    is_v3: bool,
    start: *mut u32,
    slots_base: *mut u8,
    bucket: usize,
    row_idx: u32,
    granule_id: u32,
    fp16: u16,
) {
    // SAFETY: `bucket < nb` and `pos < total_rows`; `slots_base` is aligned to `TidHashSlotV{2,3}`.
    unsafe {
        let pos = *start.add(bucket) as usize;
        *start.add(bucket) = (pos + 1) as u32;
        if is_v3 {
            ptr::write(
                slots_base.cast::<TidHashSlotV3>().add(pos),
                TidHashSlotV3 {
                    row_idx,
                    granule_id,
                    fp16,
                    pad: 0,
                },
            );
        } else {
            ptr::write(
                slots_base.cast::<TidHashSlotV2>().add(pos),
                TidHashSlotV2 {
                    row_idx,
                    fp16,
                    granule_id: granule_id as u16,
                },
            );
        }
    }
}

/// # Safety
/// `b` and `len` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tid_hash_build_begin(
    b: *mut CTidHashBuild,
    nrows: u64,
    ng: u32,
    len: *mut u64,
) {
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let hdr = unsafe { sift_tid_hash_alloc(nrows, ng, false, len) };
    let cap = (nrows.max(1)) as usize;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let bkt = unsafe {
        sift_f2d_alloc_huge(
            ptr::null_mut(),
            cap * core::mem::size_of::<u32>(),
            false,
            &mut eb,
        )
    }
    .cast::<u32>();
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let fp = unsafe {
        sift_f2d_alloc_huge(
            ptr::null_mut(),
            cap * core::mem::size_of::<u16>(),
            false,
            &mut eb,
        )
    }
    .cast::<u16>();
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    unsafe {
        (*b).hdr = hdr;
        (*b).bkt = bkt;
        (*b).fp = fp;
        (*b).pos = 0;
    }
}

/// # Safety
/// `b` is initialized and `tids` holds `n` readable u64s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tid_hash_build_add(b: *mut CTidHashBuild, tids: *const u64, n: u32) {
    if b.is_null() || tids.is_null() || n == 0 {
        return;
    }
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let br = unsafe { &mut *b };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let log2_b = unsafe { (*br.hdr).log2_buckets };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let start = unsafe { br.hdr.add(1).cast::<u32>() };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let ts = unsafe { slice::from_raw_parts(tids, n as usize) };
    for &tid in ts {
        let p = br.pos as usize;
        let bkt = tid_hash_bucket(tid, log2_b);
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe {
            *br.bkt.add(p) = bkt;
            *br.fp.add(p) = tid_hash_fp(tid);
            *start.add((bkt + 1) as usize) += 1;
        }
        br.pos += 1;
    }
}

/// # Safety
/// `b` is initialized and `dir` holds `ng` readable `SiftGranuleDesc`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tid_hash_build_end(
    b: *mut CTidHashBuild,
    dir: *const CGranuleDesc,
    ng: u32,
) -> *mut c_char {
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let br = unsafe { &mut *b };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let h = unsafe { *br.hdr };
    let nb = 1u32 << h.log2_buckets;
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let start = unsafe { br.hdr.add(1).cast::<u32>() };
    for k in 0..(nb as usize) {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *start.add(k + 1) += *start.add(k) };
    }
    let gslice = if ng == 0 {
        &[]
    } else {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { slice::from_raw_parts(dir, ng as usize) }
    };
    let is_v3 = h.version == SIFT_TID_HASH_VER_V3;
    // SAFETY: `slots_base` points right past `nb + 1` bucket start offsets.
    let slots_base = unsafe { start.add((nb + 1) as usize).cast::<u8>() };
    for (g, gd) in gslice.iter().enumerate() {
        for p in gd.row_base..(gd.row_base + u64::from(gd.nrows)) {
            // SAFETY: `p` is within `br.bkt` and `br.fp`.
            let (bk, fp) = unsafe { (*br.bkt.add(p as usize) as usize, *br.fp.add(p as usize)) };
            // SAFETY: writes slot at bucket cursor `bk`.
            unsafe {
                push_tid_slot(is_v3, start, slots_base, bk, p as u32, g as u32, fp);
            }
        }
    }
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    unsafe {
        pg_free(br.bkt.cast::<c_void>());
        pg_free(br.fp.cast::<c_void>());
        restore_offsets(start, nb);
    }
    br.hdr.cast::<c_char>()
}

unsafe fn read_hdr_impl(
    rel: *mut c_void,
    part: *const c_void,
    se: *const CSecDirEntry,
    nrows: u64,
) -> Result<TidHashHdr, sift_host::SiftError> {
    if se.is_null() {
        return Err(corrupt_err("sift: a part lacks its address hash directory"));
    }
    let mut hdr = TidHashHdr::default();
    crate::guard::host_try(|eb| {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe {
            sift_f2d_part_read_sec_bytes_try(
                rel,
                part,
                se,
                0,
                core::mem::size_of::<TidHashHdr>() as u64,
                (&raw mut hdr).cast::<c_void>(),
                eb,
            )
        }
    })?;
    if hdr.magic == SIFT_TID_HASH_MAGIC && hdr.version == 1 {
        return Err(unsupported_err(
            "sift: TID hash v1 is retired",
            "REINDEX the index to rebuild it in Format 2.3.",
        ));
    }
    let slot_bytes = sift_tid_hash_slot_bytes(hdr.version);
    let expect_len = (core::mem::size_of::<TidHashHdr>() as u64)
        + ((1u64 << hdr.log2_buckets.min(31)) + 1) * 4
        + nrows * slot_bytes;
    if hdr.magic != SIFT_TID_HASH_MAGIC
        || (hdr.version != SIFT_TID_HASH_VER_V2 && hdr.version != SIFT_TID_HASH_VER_V3)
        || u64::from(hdr.nrows) != nrows
        || hdr.log2_buckets == 0
        || hdr.log2_buckets > 30
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        || unsafe { (*se).len } != expect_len
    {
        return Err(corrupt_err(
            "sift: an address hash directory is not the size of its part",
        ));
    }
    Ok(hdr)
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_tid_hash_read_header`.
pub unsafe extern "C" fn sift_rs_tid_hash_read_header(
    rel: *mut c_void,
    part: *const c_void,
    se: *const CSecDirEntry,
    nrows: u64,
    hdr_out: *mut TidHashHdr,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let hdr = unsafe { read_hdr_impl(rel, part, se, nrows)? };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *hdr_out = hdr };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_tid_hash_check`.
pub unsafe extern "C" fn sift_rs_tid_hash_check(
    rel: *mut c_void,
    part: *const c_void,
    nrows: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let se = unsafe { sift_f2d_part_section(part, SEC_TID_HASH) };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let hdr = unsafe { read_hdr_impl(rel, part, se, nrows)? };
        let slot_bytes = sift_tid_hash_slot_bytes(hdr.version);
        let nb = 1u64 << hdr.log2_buckets;
        let hdr_sz = core::mem::size_of::<TidHashHdr>() as u64;
        let entries_at = hdr_sz + (nb + 1) * 4;
        // SAFETY: `part` points to a valid `SiftPart`.
        let ngranules = unsafe { (*part.cast::<CSiftPart>()).hdr.ngranules };

        let mut starts = [0u32; CHECK_CHUNK];
        let mut prev = 0u32;
        let mut at = 0u64;
        while at < nb + 1 {
            let n = (CHECK_CHUNK as u64).min(nb + 1 - at);
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe {
                    sift_f2d_part_read_sec_bytes_try(
                        rel,
                        part,
                        se,
                        hdr_sz + at * 4,
                        n * 4,
                        starts.as_mut_ptr().cast::<c_void>(),
                        eb,
                    )
                }
            })?;
            for (i, &cur) in starts.iter().enumerate().take(n as usize) {
                if cur < prev || u64::from(cur) > nrows || (at + (i as u64) == 0 && cur != 0) {
                    return Err(corrupt_err(
                        "sift: an address hash directory has buckets that do not follow one another",
                    ));
                }
                prev = cur;
            }
            at += n;
        }
        if u64::from(prev) != nrows {
            return Err(corrupt_err(format!(
                "sift: an address hash directory holds {prev} entries for the {nrows} rows of its part"
            )));
        }

        let mut raw_buf = vec![0u8; CHECK_CHUNK * core::mem::size_of::<TidHashSlotV3>()];
        at = 0;
        while at < nrows {
            let n = (CHECK_CHUNK as u64).min(nrows - at);
            let mut ieb = SiftErrBuf::zeroed();
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            let ist = unsafe { sift_host_check_interrupts(&mut ieb) };
            if ist != SiftStatus::Ok {
                return Err(err_from_buf(ist, &ieb));
            }
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                unsafe {
                    sift_f2d_part_read_sec_bytes_try(
                        rel,
                        part,
                        se,
                        entries_at + at * slot_bytes,
                        n * slot_bytes,
                        raw_buf.as_mut_ptr().cast::<c_void>(),
                        eb,
                    )
                }
            })?;
            for i in 0..(n as usize) {
                if hdr.version == SIFT_TID_HASH_VER_V3 {
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    let sl = unsafe {
                        ptr::read_unaligned(raw_buf.as_ptr().cast::<TidHashSlotV3>().add(i))
                    };
                    if sl.granule_id >= ngranules || u64::from(sl.row_idx) >= nrows || sl.pad != 0 {
                        return Err(corrupt_data_err(
                            "sift: an address hash directory names a row that its part does not have",
                        ));
                    }
                } else {
                    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
                    let sl = unsafe {
                        ptr::read_unaligned(raw_buf.as_ptr().cast::<TidHashSlotV2>().add(i))
                    };
                    if u32::from(sl.granule_id) >= ngranules || u64::from(sl.row_idx) >= nrows {
                        return Err(corrupt_data_err(
                            "sift: an address hash directory names a row that its part does not have",
                        ));
                    }
                }
            }
            at += n;
        }
        Ok(())
    })
}

mod ext;
pub use ext::*;
