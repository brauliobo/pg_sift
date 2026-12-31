mod apply;
pub mod scan;
pub mod walk;
pub(crate) use self::apply::{note_flush_dir_impl, shard_apply_impl};
pub use self::scan::{
    sift_l0_flush_epoch, sift_l0_flush_pause, sift_l0_flush_resume, sift_l0_hot_claim, sift_l0_hot_find,
    sift_l0_hot_init, sift_l0_hot_unpin, sift_l0_page_is_dir, sift_l0_shm_unload, sift_r3_l0_dir_create,
    sift_r3_l0_dir_promote, sift_r3_l0_dir_read, sift_r3_l0_flush_publish, sift_r3_l0_flush_seal,
    sift_r3_l0_shard_apply, sift_r3_l0_shm_load,
};
use crate::f2::storage::abi::consts::SIFT_L0_DIR_PD_PAGES;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::ops::href::{
    SIFT_L0_HEAPREF_HARD_PAGES, SIFT_L0_REC_PAGES, SIFT_L0_SLAB_NOCRC_OPEN, sift_l0_href_format, sift_l0_href_seal,
    sift_r3_l0h_io_alloc_try, sift_r3_l0h_io_rdlock_try, sift_r3_l0h_io_rdunlock, sift_r3_l0h_io_rec_begin_try,
    sift_r3_l0h_io_rec_done_try, sift_r3_l0h_io_rec_page_try,
};
use crate::f2::storage::l0::ops::{
    CL0Totals, INVALID_BLOCK_NUMBER, SIFT_L0_DIR_HEAPREF, SIFT_L0_FLUSH_NONE, SIFT_L0_SHARD_ABS_MAX,
    SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED, SIFT_L0_SLAB_SHARD_DIR,
    SIFT_PT_L0_SLAB, SIZEOF_L0_SLAB_HDR,
};
use crate::f2::storage::l0::uniq::{CL0ShardDirData, CRelFileLocator};
use crate::f2::storage::part::base::format_abi::{sift_r3_pf_page_data, sift_r3_pf_page_seal};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use sift_abi::SIFT_RS_BLCKSZ;
use sift_f2_l0::l0_wire::L0SlabPageHeader;
use sift_host::SiftError;
const SIFT_L0_HOT_SLOTS: usize = 2048;
const SIFT_L0_HOT_PROBES: usize = 32;
const SIFT_L0_PAGE_DATA_OFFSET: usize = 24;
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
    pub flush_wanted: AtomicU32,
    pub claimed: AtomicU32,
    pub heapref: AtomicU32,
    pub active: AtomicU32,
    pub _pad1: [u32; 10],
}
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
const _: () = assert!(core::mem::size_of::<CL0ShardShm>() == 128);
const _: () = assert!(core::mem::size_of::<CL0Flush>() == 56);
pub(crate) use crate::f2::storage::l0::gc_retire::sift_l0_gc_lock_shards as sift_r3_l0s_gc_lock_shards;
pub(crate) use crate::f2::storage::l0::gc_retire::sift_l0_gc_unlock_shards as sift_r3_l0s_gc_unlock_shards;
#[inline]
pub fn sift_r3_l0s_shm_lock_init(lock: *mut c_void, tranche: c_int) {
    crate::f2::storage::l0::uniq::sift_r3_uniq_lwlock_init(lock, tranche);
}
pub use crate::f2::storage::build::core::build::{
    sift_r3_bld_lwlock_acquire as sift_r3_l0s_shm_lock, sift_r3_bld_lwlock_release as sift_r3_l0s_shm_unlock,
};
#[inline]
pub unsafe fn sift_l0_dir_totals(
    io: *const CL0PageIO,
    anchor: u32,
    dir: CL0ShardDirData,
    follow_draining: bool,
) -> CL0Totals {
    let mut out = CL0Totals::default();
    let _ = unsafe {
        crate::f2::storage::l0::gc_retire::sift_rs_l0_dir_totals(
            io.cast(),
            anchor,
            &dir as *const CL0ShardDirData,
            follow_draining,
            &mut out as *mut CL0Totals,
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::storage::l0::gc_retire::sift_rs_l0_dir_totals(
            io.cast(),
            anchor,
            &dir as *const CL0ShardDirData,
            follow_draining,
            out,
        )
    }
}
pub use crate::f2::storage::l0::ops::pg::l0::sift_r3_l0s_call_anchor_try;
#[repr(C)]
struct CPgPageHdr {
    _lsn: u64,
    _checksum: u16,
    _flags: u16,
    pd_lower: u16,
    _pd_upper: u16,
    pd_special: u16,
}
const _: () = {
    assert!(core::mem::offset_of!(CPgPageHdr, pd_lower) == 12);
    assert!(core::mem::offset_of!(CPgPageHdr, pd_special) == 16);
};
#[inline]
fn page_init_payload(pg: *mut c_char) {
    unsafe {
        let hdr = &mut *pg.cast::<CPgPageHdr>();
        let special = hdr.pd_special as usize;
        sift_pg_base::guard::opt_slice_mut(
            pg.cast::<u8>().add(SIFT_L0_PAGE_DATA_OFFSET),
            special - SIFT_L0_PAGE_DATA_OFFSET,
        )
        .fill(0);
        hdr.pd_lower = SIFT_L0_PAGE_DATA_OFFSET as u16;
    }
}
fn slab_format(pg: *mut c_char, prev: u32, chain_pages: u16, chain_rows: u32) {
    unsafe {
        page_init_payload(pg);
        let sl = sift_r3_pf_page_data(pg).cast::<L0SlabPageHeader>();
        (*pg.cast::<CPgPageHdr>()).pd_lower = (SIFT_L0_PAGE_DATA_OFFSET + SIZEOF_L0_SLAB_HDR as usize) as u16;
        (*sl).magic = SIFT_L0_SLAB_MAGIC;
        (*sl).flags = SIFT_L0_SLAB_REV | SIFT_L0_SLAB_NOCRC_OPEN;
        (*sl).link_blk = prev;
        (*sl).chain_pages = chain_pages;
        (*sl).chain_rows = chain_rows;
        (*sl).min_xid = 0;
        (*sl).max_xid = 0;
    }
}
fn slab_seal(pg: *mut c_char) {
    unsafe {
        let sl = sift_r3_pf_page_data(pg).cast::<L0SlabPageHeader>();
        (*sl).flags = ((*sl).flags | SIFT_L0_SLAB_SEALED) & !SIFT_L0_SLAB_NOCRC_OPEN;
        sift_r3_pf_page_seal(pg);
    }
}
fn dir_format(pg: *mut c_char, d: &CL0ShardDirData, floor: u64) {
    unsafe {
        slab_format(pg, INVALID_BLOCK_NUMBER, 1, 0);
        let sl = sift_r3_pf_page_data(pg).cast::<L0SlabPageHeader>();
        (*sl).flags = SIFT_L0_SLAB_SHARD_DIR;
        (*sl).min_xid = floor;
        (*pg.cast::<CPgPageHdr>()).pd_lower += core::mem::size_of::<CL0ShardDirData>() as u16;
        sift_pg_base::guard::copy_opt(
            core::ptr::from_ref(d).cast::<u8>(),
            sl.add(1).cast::<u8>(),
            core::mem::size_of::<CL0ShardDirData>(),
        );
    }
}
fn dir_fresh(nshards: u32, dir_gen: u64, draining_slab_blk: u32, flags: u16) -> CL0ShardDirData {
    let dir_flags = flags | SIFT_L0_DIR_PD_PAGES;
    CL0ShardDirData { nshards: nshards as u16, dir_flags, dir_gen, draining_slab_blk, ..CL0ShardDirData::default() }
}
fn dir_write(io: *const CL0PageIO, blk: u32, d: &CL0ShardDirData, floor: u64) -> Result<(), SiftError> {
    unsafe {
        sift_r3_l0h_io_rec_begin_try(io)?;
        let pg = sift_r3_l0h_io_rec_page_try(io, blk, SIFT_PT_L0_SLAB, true)?;
        dir_format(pg, d, floor);
        sift_r3_l0h_io_rec_done_try(io)?;
        Ok(())
    }
}
fn alloc_shards(
    io: *const CL0PageIO,
    d: &mut CL0ShardDirData,
    from: usize,
    nshards: usize,
    href: bool,
) -> Result<(), SiftError> {
    unsafe {
        for s in from..nshards {
            sift_r3_l0h_io_alloc_try(io, &mut d.slab_tail[s])?;
            d.slab_pages[s] = 1;
        }
        for i in (from..nshards).step_by(SIFT_L0_REC_PAGES) {
            sift_r3_l0h_io_rec_begin_try(io)?;
            let end = (i + SIFT_L0_REC_PAGES).min(nshards);
            for j in i..end {
                let pg = sift_r3_l0h_io_rec_page_try(io, d.slab_tail[j], SIFT_PT_L0_SLAB, true)?;
                if href {
                    sift_l0_href_format(pg, INVALID_BLOCK_NUMBER, 1, 0);
                } else {
                    slab_format(pg, INVALID_BLOCK_NUMBER, 1, 0);
                }
            }
            sift_r3_l0h_io_rec_done_try(io)?;
        }
        Ok(())
    }
}
fn dir_read_impl(io: *const CL0PageIO, blk: u32) -> Result<CL0ShardDirData, SiftError> {
    unsafe {
        let pg = sift_r3_l0h_io_rdlock_try(io, blk, SIFT_PT_L0_SLAB)?;
        let d = CL0ShardDirData::decode(&*pg.cast::<[u8; SIFT_RS_BLCKSZ]>(), blk);
        sift_r3_l0h_io_rdunlock(io, blk);
        d
    }
}
fn shm_install(shm: &CL0ShardShm, dir_blk: u32, d: &CL0ShardDirData) {
    for s in 0..SIFT_L0_SHARD_ABS_MAX {
        shm.tail[s].store(d.slab_tail[s], Ordering::Relaxed);
    }
    shm.nshards.store(u32::from(d.nshards), Ordering::Relaxed);
    shm.heapref.store(u32::from((d.dir_flags & SIFT_L0_DIR_HEAPREF) != 0), Ordering::Relaxed);
    fence(Ordering::SeqCst);
    shm.dir_blk.store(dir_blk, Ordering::Release);
}
#[inline]
fn key_hash(loc: &CRelFileLocator, part_id: u64) -> u32 {
    let mut h = (((loc.rel_number as u64) << 32) | (loc.db_oid as u64)) ^ part_id.wrapping_mul(0x9e37_79b9_7f4a_7c15);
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
