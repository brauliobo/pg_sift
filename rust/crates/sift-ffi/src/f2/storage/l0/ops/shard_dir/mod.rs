//! Live C-ABI cutover replacing `src/col/f2/l0/shard_dir.c`.

mod apply;
pub(crate) mod scan;
pub(crate) use self::apply::{note_flush_dir_impl, shard_apply_impl};
pub(crate) use self::scan::l0_scan_impl;
pub use self::scan::{
    sift_l0_flush_epoch, sift_l0_flush_pause, sift_l0_flush_resume, sift_l0_hot_claim,
    sift_l0_hot_find, sift_l0_hot_init, sift_l0_hot_unpin, sift_l0_page_is_dir, sift_l0_shm_unload,
    sift_r3_l0_dir_create, sift_r3_l0_dir_promote, sift_r3_l0_dir_read, sift_r3_l0_flush_publish,
    sift_r3_l0_flush_seal, sift_r3_l0_scan, sift_r3_l0_shard_apply, sift_r3_l0_shm_load,
};

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::{sift_r3_pf_page_data, sift_r3_pf_page_seal};
use crate::r3_f2_gp_ffi::l0_ffi::href::{
    SIFT_L0_HEAPREF_HARD_PAGES, SIFT_L0_REC_PAGES, SIFT_L0_SLAB_NOCRC_OPEN, sift_l0_href_format,
    sift_l0_href_seal, sift_r3_l0h_io_alloc_try, sift_r3_l0h_io_rdlock_try,
    sift_r3_l0h_io_rdunlock, sift_r3_l0h_io_rec_begin_try, sift_r3_l0h_io_rec_done_try,
    sift_r3_l0h_io_rec_page_try,
};
use crate::r3_f2_gp_ffi::l0_ffi::{
    CL0Totals, INVALID_BLOCK_NUMBER, SIFT_L0_COMPACT_HDR, SIFT_L0_DIR_HEAPREF, SIFT_L0_FLUSH_NONE,
    SIFT_L0_SHARD_ABS_MAX, SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_REV,
    SIFT_L0_SLAB_SEALED, SIFT_L0_SLAB_SHARD_DIR, SIFT_PT_L0_SLAB, SIFT_PT_PEND_DEL,
    SIZEOF_L0_SLAB_HDR,
};
use crate::r3_f2_gp_ffi::uniq_ffi::{CL0HeapRef, CL0ShardDirData, CRelFileLocator};
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf};

const SIFT_L0_SHARD_DIR_MAGIC: u32 = 0x4C30_5344;
use crate::f2::storage::abi::consts::SIFT_L0_DIR_PD_PAGES;
const SIFT_L0_HOT_SLOTS: usize = 2048;
const SIFT_L0_HOT_PROBES: usize = 32;
const SIFT_L0_PAGE_DATA_OFFSET: usize = 24;
use crate::f2::storage::abi::consts::SIFT_L0_BATCH_ROW_COMPACT;
const SIFT_PEND_DEL_CAP: u16 = 507;
use crate::f2::storage::abi::consts::SIFT_PEND_DEL_SEALED;
const CHAIN_PAGES_MAX: u32 = u16::MAX as u32 + 1;

/// C-ABI mirror of `SiftL0PageIO` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CL0PageIO {
    pub ctx: *mut c_void,
    pub alloc: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    pub alloc_pooled: Option<unsafe extern "C" fn(*mut c_void, *mut u32, c_int) -> bool>,
    pub release: Option<unsafe extern "C" fn(*mut c_void, *const u32, c_int)>,
    pub record_begin: Option<unsafe extern "C" fn(*mut c_void)>,
    pub record_page: Option<unsafe extern "C" fn(*mut c_void, u32, u16, bool) -> *mut c_char>,
    pub record_done: Option<unsafe extern "C" fn(*mut c_void)>,
    pub record_abort: Option<unsafe extern "C" fn(*mut c_void)>,
    pub read_lock: Option<unsafe extern "C" fn(*mut c_void, u32, u16) -> *const c_char>,
    pub read_unlock: Option<unsafe extern "C" fn(*mut c_void, u32)>,
}

/// C-ABI mirror of `SiftL0ScanVisitor` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CL0ScanVisitor {
    pub batch: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
    pub dels: Option<unsafe extern "C" fn(*mut c_void, *const c_void, u16)>,
    pub refs: Option<unsafe extern "C" fn(*mut c_void, *const CL0HeapRef, u32)>,
    pub page: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_char)>,
    pub after_page: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    pub slab: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    pub stop: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub ctx: *mut c_void,
}

impl Default for CL0ScanVisitor {
    fn default() -> Self {
        Self {
            batch: None,
            dels: None,
            refs: None,
            page: None,
            after_page: None,
            slab: None,
            stop: None,
            ctx: ptr::null_mut(),
        }
    }
}

/// C-ABI mirror of `SiftL0ShardShm` (128 bytes).
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CL0ShardShm {
    pub locator: CRelFileLocator,
    pub _pad0: u32,
    pub part_id: u64,
    pub write_epoch: AtomicU64,
    pub dir_blk: AtomicU32,
    pub nshards: AtomicU32,
    pub tail: [AtomicU32; 8],
    pub pd_tail: [AtomicU32; 8],
    pub flush_wanted: AtomicU32,
    pub claimed: AtomicU32,
    pub heapref: AtomicU32,
    pub active: AtomicU32,
    pub _pad1: [u32; 2],
}

/// C-ABI mirror of `SiftL0Flush` (56 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CL0Flush {
    pub io: *const CL0PageIO,
    pub gc: *mut c_void,
    pub shm: *mut CL0ShardShm,
    pub old_dir: u32,
    pub active_dir: u32,
    pub replacement: u32,
    pub _pad0: u32,
    pub floor: u64,
    pub flush_now_pages: u32,
    pub _pad1: u32,
}

const _: () = assert!(core::mem::size_of::<CL0PageIO>() == 80);
const _: () = assert!(core::mem::size_of::<CL0ScanVisitor>() == 64);
const _: () = assert!(core::mem::size_of::<CL0ShardShm>() == 128);
const _: () = assert!(core::mem::size_of::<CL0Flush>() == 56);

#[inline]
pub(crate) unsafe fn sift_r3_l0s_gc_lock_shards(
    gc: *mut c_void,
    loc: *const CRelFileLocator,
    part_id: u64,
    nshards: u32,
    held: *mut u32,
) -> u32 {
    // SAFETY: forwards directly to Rust `sift_l0_gc_lock_shards`.
    unsafe {
        crate::f2d_storage_ffi::l0_gc_retire_ffi::sift_l0_gc_lock_shards(
            gc,
            loc.cast(),
            part_id,
            nshards,
            held,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_l0s_gc_unlock_shards(gc: *mut c_void, held: *const u32, nheld: u32) {
    // SAFETY: forwards directly to Rust `sift_l0_gc_unlock_shards`.
    unsafe { crate::f2d_storage_ffi::l0_gc_retire_ffi::sift_l0_gc_unlock_shards(gc, held, nheld) }
}

#[inline]
pub unsafe fn sift_r3_l0s_shm_lock_init(lock: *mut c_void, tranche: c_int) {
    unsafe { crate::r3_f2_gp_ffi::uniq_ffi::sift_r3_uniq_lwlock_init(lock, tranche) };
}
#[inline]
pub unsafe fn sift_r3_l0s_shm_lock(lock: *mut c_void) {
    unsafe { crate::r3_f2_gp_ffi::uniq_ffi::sift_r3_uniq_lwlock_acq(lock, true) };
}
#[inline]
pub unsafe fn sift_r3_l0s_shm_unlock(lock: *mut c_void) {
    unsafe { crate::r3_f2_gp_ffi::uniq_ffi::sift_r3_uniq_lwlock_rel(lock) };
}

#[inline]
pub unsafe fn sift_l0_dir_totals(
    io: *const CL0PageIO,
    anchor: u32,
    dir: CL0ShardDirData,
    follow_draining: bool,
) -> CL0Totals {
    let mut out = CL0Totals::default();
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        crate::f2d_storage_ffi::l0_gc_retire_ffi::sift_rs_l0_dir_totals(
            io.cast(),
            anchor,
            (&dir as *const CL0ShardDirData).cast(),
            follow_draining,
            (&mut out as *mut CL0Totals).cast(),
            &mut eb,
        )
    };
    out
}
#[inline]
pub unsafe fn sift_r3_l0s_dir_totals_try(
    io: *const CL0PageIO,
    anchor: u32,
    dir: CL0ShardDirData,
    follow_draining: bool,
    out: *mut CL0Totals,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2d_storage_ffi::l0_gc_retire_ffi::sift_rs_l0_dir_totals(
            io.cast(),
            anchor,
            (&dir as *const CL0ShardDirData).cast(),
            follow_draining,
            out.cast(),
            err,
        )
    }
}

pub use crate::r3_f2_gp_ffi::l0_ffi::pg_l0::{
    sift_r3_l0s_call_anchor_try, sift_r3_l0s_visit_after_try, sift_r3_l0s_visit_batch_try,
    sift_r3_l0s_visit_dels_try, sift_r3_l0s_visit_page_try, sift_r3_l0s_visit_refs_try,
    sift_r3_l0s_visit_slab_try, sift_r3_l0s_visit_stop_try,
};

#[inline]
fn page_init_payload(pg: *mut c_char) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let special = *pg.cast::<u8>().add(16).cast::<u16>() as usize;
        ptr::write_bytes(
            pg.cast::<u8>().add(SIFT_L0_PAGE_DATA_OFFSET),
            0,
            special - SIFT_L0_PAGE_DATA_OFFSET,
        );
        *pg.cast::<u8>().add(12).cast::<u16>() = SIFT_L0_PAGE_DATA_OFFSET as u16;
    }
}

fn slab_format(pg: *mut c_char, prev: u32, chain_pages: u16, chain_rows: u32) {
    page_init_payload(pg);
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let sl = unsafe { sift_r3_pf_page_data(pg).cast::<u8>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *pg.cast::<u8>().add(12).cast::<u16>() =
            (SIFT_L0_PAGE_DATA_OFFSET + SIZEOF_L0_SLAB_HDR as usize) as u16;
        *sl.cast::<u32>() = SIFT_L0_SLAB_MAGIC;
        *sl.add(4).cast::<u16>() = SIFT_L0_SLAB_REV | SIFT_L0_SLAB_NOCRC_OPEN;
        *sl.add(12).cast::<u32>() = prev;
        *sl.add(18).cast::<u16>() = chain_pages;
        *sl.add(20).cast::<u32>() = chain_rows;
        *sl.add(24).cast::<u64>() = 0;
        *sl.add(32).cast::<u64>() = 0;
    }
}

fn slab_seal(pg: *mut c_char) {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let sl = unsafe { sift_r3_pf_page_data(pg).cast::<u8>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let fp = sl.add(4).cast::<u16>();
        *fp = (*fp | SIFT_L0_SLAB_SEALED) & !SIFT_L0_SLAB_NOCRC_OPEN;
        sift_r3_pf_page_seal(pg);
    }
}

fn dir_format(pg: *mut c_char, d: &CL0ShardDirData, floor: u64) {
    slab_format(pg, INVALID_BLOCK_NUMBER, 1, 0);
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let sl = unsafe { sift_r3_pf_page_data(pg).cast::<u8>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *sl.add(4).cast::<u16>() = SIFT_L0_SLAB_SHARD_DIR;
        *sl.add(24).cast::<u64>() = floor;
        *pg.cast::<u8>().add(12).cast::<u16>() += core::mem::size_of::<CL0ShardDirData>() as u16;
        ptr::copy_nonoverlapping(
            (d as *const CL0ShardDirData).cast::<u8>(),
            sl.add(SIZEOF_L0_SLAB_HDR as usize),
            core::mem::size_of::<CL0ShardDirData>(),
        );
    }
}

fn dir_fresh(nshards: u32, dgen: u64, draining: u32, dir_flags: u16) -> CL0ShardDirData {
    let mut d = CL0ShardDirData {
        dir_magic: SIFT_L0_SHARD_DIR_MAGIC,
        nshards: nshards as u16,
        ..CL0ShardDirData::default()
    };
    let dp = (&raw mut d).cast::<u8>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *dp.add(6).cast::<u16>() = dir_flags | SIFT_L0_DIR_PD_PAGES;
        d.dir_gen = dgen;
        d.draining_slab_blk = draining;
        for s in 0..8usize {
            d.slab_tail[s] = INVALID_BLOCK_NUMBER;
            *dp.add(104 + s * 4).cast::<u32>() = INVALID_BLOCK_NUMBER; // pd_tail[s]
        }
    }
    d
}

fn dir_write(
    io: *const CL0PageIO,
    blk: u32,
    d: &CL0ShardDirData,
    floor: u64,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_l0h_io_rec_begin_try(io, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    let mut pg = ptr::null_mut();
    let rc =
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_l0h_io_rec_page_try(io, blk, SIFT_PT_L0_SLAB, true, &mut pg, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    dir_format(pg, d, floor);
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_l0h_io_rec_done_try(io, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    Ok(())
}

fn alloc_shards(
    io: *const CL0PageIO,
    d: &mut CL0ShardDirData,
    from: usize,
    nshards: usize,
    href: bool,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let dp = (d as *mut CL0ShardDirData).cast::<u8>();
    for s in from..nshards {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0h_io_alloc_try(io, &mut d.slab_tail[s], &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *dp.add(56 + s * 2).cast::<u16>() = 1 }; // slab_pages[s]
    }
    let mut i = from;
    while i < nshards {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0h_io_rec_begin_try(io, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        let end = (i + SIFT_L0_REC_PAGES).min(nshards);
        for j in i..end {
            let mut pg = ptr::null_mut();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_l0h_io_rec_page_try(
                    io,
                    d.slab_tail[j],
                    SIFT_PT_L0_SLAB,
                    true,
                    &mut pg,
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            if href {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_l0_href_format(pg, INVALID_BLOCK_NUMBER, 1, 0) };
            } else {
                slab_format(pg, INVALID_BLOCK_NUMBER, 1, 0);
            }
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0h_io_rec_done_try(io, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        i += SIFT_L0_REC_PAGES;
    }
    Ok(())
}

fn dir_read_impl(io: *const CL0PageIO, blk: u32) -> Result<CL0ShardDirData, SiftError> {
    let mut pg = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_l0h_io_rdlock_try(io, blk, SIFT_PT_L0_SLAB, &mut pg, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let sl = unsafe { sift_r3_pf_page_data(pg.cast_mut()).cast::<u8>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let d = unsafe {
        ptr::read_unaligned(
            sl.add(SIZEOF_L0_SLAB_HDR as usize)
                .cast::<CL0ShardDirData>(),
        )
    };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_l0h_io_rdunlock(io, blk) };
    if (d.nshards as u32) > SIFT_L0_SHARD_ABS_MAX {
        return Err(corrupt_err(format!(
            "sift: the L0 directory at block {blk} names {} shards, past the {SIFT_L0_SHARD_ABS_MAX} a directory holds",
            d.nshards
        )));
    }
    Ok(d)
}

fn shm_install(shm: &CL0ShardShm, dir_blk: u32, d: &CL0ShardDirData) {
    let dp = (d as *const CL0ShardDirData).cast::<u8>();
    for s in 0..8usize {
        shm.tail[s].store(d.slab_tail[s], Ordering::Relaxed);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pd_t = unsafe { *dp.add(104 + s * 4).cast::<u32>() };
        shm.pd_tail[s].store(pd_t, Ordering::Relaxed);
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dflags = unsafe { *dp.add(6).cast::<u16>() };
    shm.nshards.store(d.nshards as u32, Ordering::Relaxed);
    shm.heapref.store(
        u32::from((dflags & SIFT_L0_DIR_HEAPREF) != 0),
        Ordering::Relaxed,
    );
    fence(Ordering::SeqCst);
    shm.dir_blk.store(dir_blk, Ordering::Release);
}

#[inline]
fn key_hash(loc: &CRelFileLocator, part_id: u64) -> u32 {
    let mut h = (((loc.rel_number as u64) << 32) | (loc.db_oid as u64))
        ^ part_id.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h as u32
}

#[inline]
fn pin_at(e: &CL0ShardShm, g: u32) -> bool {
    e.active.fetch_add(1, Ordering::SeqCst);
    if e.claimed.load(Ordering::SeqCst) == g {
        return true;
    }
    e.active.fetch_sub(1, Ordering::SeqCst);
    false
}

fn key_take(e: &mut CL0ShardShm, loc: &CRelFileLocator, part_id: u64) -> bool {
    let g = e.claimed.load(Ordering::Relaxed);
    e.claimed.store(g | 1, Ordering::SeqCst);
    if e.active.load(Ordering::SeqCst) != 0 {
        e.claimed.store(g, Ordering::Release);
        return false;
    }
    e.dir_blk.store(INVALID_BLOCK_NUMBER, Ordering::Relaxed);
    e.flush_wanted.store(SIFT_L0_FLUSH_NONE, Ordering::Relaxed);
    e.locator = *loc;
    e.part_id = part_id;
    fence(Ordering::Release);
    e.claimed.store(g.wrapping_add(2).max(2), Ordering::Release);
    true
}

fn chain_step(walked: &mut u32, blk: u32) -> Result<(), SiftError> {
    *walked += 1;
    if *walked > CHAIN_PAGES_MAX {
        return Err(corrupt_err(format!(
            "sift: the L0 chain through block {blk} is longer than {CHAIN_PAGES_MAX} pages"
        )));
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_host_check_interrupts(&mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    Ok(())
}

fn scan_unlock(io: *const CL0PageIO, v: &CL0ScanVisitor, blk: u32) -> Result<(), SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_l0h_io_rdunlock(io, blk) };
    if v.after_page.is_some() {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0s_visit_after_try(v, blk, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
    }
    Ok(())
}

fn visit_stop(v: &CL0ScanVisitor) -> Result<bool, SiftError> {
    if v.stop.is_none() {
        return Ok(false);
    }
    let mut st = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_l0s_visit_stop_try(v, &mut st, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    Ok(st)
}

fn scan_batches(pg: *const c_char, v: &CL0ScanVisitor) -> Result<bool, SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let lower = unsafe { *pg.cast::<u8>().add(12).cast::<u16>() } as usize;
    let first = SIFT_L0_PAGE_DATA_OFFSET + SIZEOF_L0_SLAB_HDR as usize;
    if lower < first || lower > 8192 {
        return Err(corrupt_err("sift: L0 slab page pd_lower out of range"));
    }
    let mut off = first;
    let mut eb = SiftErrBuf::zeroed();
    while off < lower {
        if lower - off < SIFT_L0_COMPACT_HDR as usize {
            return Err(corrupt_err("sift: truncated L0 batch header"));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rec = unsafe { pg.cast::<u8>().add(off) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let bytes = unsafe { *rec.add(4).cast::<u32>() } as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let flags = unsafe { *rec.add(2).cast::<u16>() };
        let hdr = if (flags & SIFT_L0_BATCH_ROW_COMPACT) != 0 {
            SIFT_L0_COMPACT_HDR as usize
        } else {
            96
        };
        if bytes <= hdr || !bytes.is_multiple_of(8) || bytes > lower - off {
            return Err(corrupt_err(format!(
                "sift: an L0 batch record of {bytes} bytes is not one (its header takes {hdr}, and a record is a multiple of 8 bytes)"
            )));
        }
        if v.batch.is_some() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_l0s_visit_batch_try(v, rec.cast(), &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        if visit_stop(v)? {
            return Ok(false);
        }
        off += bytes;
    }
    Ok(true)
}

fn scan_slab_chain(
    io: *const CL0PageIO,
    tail: u32,
    v: &CL0ScanVisitor,
    first_pg: *const c_char,
) -> Result<bool, SiftError> {
    let mut walked = 0u32;
    let mut blk = tail;
    let mut eb = SiftErrBuf::zeroed();
    while blk != INVALID_BLOCK_NUMBER {
        let pg = if !first_pg.is_null() && walked == 0 {
            first_pg
        } else {
            let mut p = ptr::null();
            let rc =
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_l0h_io_rdlock_try(io, blk, SIFT_PT_L0_SLAB, &mut p, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            p
        };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let sl = unsafe { sift_r3_pf_page_data(pg.cast_mut()).cast::<u8>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let flags = unsafe { *sl.add(4).cast::<u16>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let prev = unsafe { *sl.add(12).cast::<u32>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let prows = unsafe { *sl.add(16).cast::<u16>() } as u32;
        if v.page.is_some() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_l0s_visit_page_try(v, blk, pg, &mut eb) };
            if rc != SiftStatus::Ok {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_l0h_io_rdunlock(io, blk) };
                return Err(err_from_buf(rc, &eb));
            }
        }
        if (flags & SIFT_L0_SLAB_HEAPREF) != 0 {
            let need =
                SIFT_L0_PAGE_DATA_OFFSET + SIZEOF_L0_SLAB_HDR as usize + (prows as usize) * 12;
            if need > 8192 {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_l0h_io_rdunlock(io, blk) };
                return Err(corrupt_err(
                    "sift: heapref slab page row count exceeds page",
                ));
            }
            if v.refs.is_some() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rptr = unsafe { sl.add(SIZEOF_L0_SLAB_HDR as usize).cast::<CL0HeapRef>() };
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let rc = unsafe { sift_r3_l0s_visit_refs_try(v, rptr, prows, &mut eb) };
                if rc != SiftStatus::Ok {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_l0h_io_rdunlock(io, blk) };
                    return Err(err_from_buf(rc, &eb));
                }
            }
        } else {
            match scan_batches(pg, v) {
                Ok(true) => {}
                Ok(false) => {
                    scan_unlock(io, v, blk)?;
                    return Ok(false);
                }
                Err(e) => {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_l0h_io_rdunlock(io, blk) };
                    return Err(e);
                }
            }
        }
        scan_unlock(io, v, blk)?;
        blk = prev;
        if blk != INVALID_BLOCK_NUMBER {
            chain_step(&mut walked, blk)?;
        }
    }
    Ok(true)
}

fn scan_pd_chain(io: *const CL0PageIO, tail: u32, v: &CL0ScanVisitor) -> Result<(), SiftError> {
    let mut walked = 0u32;
    let mut blk = tail;
    let mut eb = SiftErrBuf::zeroed();
    while blk != INVALID_BLOCK_NUMBER {
        let mut pg = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_l0h_io_rdlock_try(io, blk, SIFT_PT_PEND_DEL, &mut pg, eb) }
        })?;
        // SAFETY: reads pending-delete page header fields from locked page.
        let (pd, nrecs, prev) = unsafe {
            let pd = sift_r3_pf_page_data(pg.cast_mut()).cast::<u8>();
            (*pd.add(6).cast::<u16>(), *pd.add(12).cast::<u32>(), pd)
        };
        let (nrecs, prev, pd) = (pd, nrecs, prev);
        if nrecs > SIFT_PEND_DEL_CAP {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_l0h_io_rdunlock(io, blk) };
            return Err(corrupt_err(
                "sift: pending delete records exceed page capacity",
            ));
        }
        if v.page.is_some() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_l0s_visit_page_try(v, blk, pg, &mut eb) };
            if rc != SiftStatus::Ok {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_l0h_io_rdunlock(io, blk) };
                return Err(err_from_buf(rc, &eb));
            }
        }
        if v.dels.is_some() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_l0s_visit_dels_try(v, pd.add(32).cast(), nrecs, &mut eb) };
            if rc != SiftStatus::Ok {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_l0h_io_rdunlock(io, blk) };
                return Err(err_from_buf(rc, &eb));
            }
        }
        scan_unlock(io, v, blk)?;
        blk = prev;
        if blk != INVALID_BLOCK_NUMBER {
            chain_step(&mut walked, blk)?;
        }
    }
    Ok(())
}
