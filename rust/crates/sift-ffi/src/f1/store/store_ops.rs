//! Format 1 store, directory snapshot/update, meta update, and freelist walk
//! orchestration, replacing `core_f1_store_pg.c`, `core_f1_store_ext_pg.c`, and
//! the freelist section of `f1_pg.c`.

pub(crate) mod prelude {
    #![allow(unused_imports)]
    pub(crate) use core::ffi::{c_int, c_void};
    pub(crate) use core::mem::{offset_of, size_of};
    pub(crate) use core::ptr;
    pub(crate) use core::sync::atomic::Ordering;

    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
    pub(crate) use sift_f1_store::dir_substrate::wire::{
        SIFT_DIR_WIDE_MAX, SIFT_FORMAT_MAJOR, SIFT_FORMAT_MINOR, SIFT_MAGIC,
    };

    pub(crate) use crate::c_host::{sift_host_alloc, sift_host_free};
    pub(crate) use crate::f1::consts::SIFT_BLCKSZ;
    pub(crate) use crate::f1::consts::SIFT_PAGE_DATA_OFFSET;
    pub(crate) use crate::f1::consts::SIFT_PAGE_PAYLOAD;
    pub(crate) use crate::f1::core::dirpart::{sift_dirpart_leave, sift_dirpart_open};
    pub(crate) use crate::f1::core::freelist_profile::{
        sift_rs_free_profile_build, space_exclusive, space_limit,
    };
    pub(crate) use crate::f1::lane::live::seg_read_header_used_rs;
    pub(crate) use crate::f1::lane::ops::segs_have_layout;
    pub(crate) use crate::f1::store::dirchain::{
        CSiftDirEntries, sift_dir_flat_max, sift_dirchain_entries_release,
        sift_rs_f1_dirchain_entries, sift_rs_f1_dirchain_load, sift_rs_f1_dirchain_read,
    };
    pub(crate) use crate::f1::store::dirchain_write::sift_rs_f1_dirchain_write;
    pub(crate) use crate::f1::store::eng::dirpart_arrange_rs;
    pub(crate) use crate::f1::store::freelist::{CFreePageView, CFreePlan};
    pub(crate) use crate::f1::store::freelist_ops::{apply_free, sift_rs_f1_prepare_free};
    pub(crate) use crate::f1::store::host::{
        CSiftXlog, FIRST_DATA_BLKNO, GENERIC_XLOG_FULL_IMAGE, MAX_GENERIC_XLOG_PAGES, PG_BUF_EXCL,
        PG_BUF_SHARE, PG_ELEVEL_ERROR, PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
        SIFT_DIRECTORY_BLKNO, SIFT_METAPAGE_BLKNO, SIFT_PT_DATA, SIFT_PT_DIRECTORY,
        SIFT_PT_FREELIST, SIFT_PT_LIVE, SIFT_PT_META, SIFT_PT_SEGHEADER, SiftF1PgArgs,
        UnlockReleaseBuffer, buf_page_info, check_page_rs, current_mcxt, log_pages, page_init_img,
        page_set_used, pg_op, pg_query, raise_damage_index, raise_ereport, raise_store_corrupt,
        read_buf_op, rel_info, rel_name_string, rel_nblocks, switch_mcxt, xlog_abort, xlog_finish,
        xlog_register, xlog_start,
    };
    pub(crate) use crate::f1::store::space::CFreeStats;
    pub(crate) use crate::f1::store::store::{
        sift_rs_f1_check_dir_payload, sift_rs_f1_check_meta_payload,
    };
    pub(crate) use crate::f1::store::store_upd::{
        sift_rs_f1_check_dir_result, sift_rs_f1_seg_minor,
    };
    #[cfg(feature = "testing")]
    pub(crate) use crate::f1::store::store_upd::{
        sift_rs_f1_dir_test_books, sift_rs_f1_dir_test_chain_point, sift_rs_f1_dir_test_leave,
        sift_rs_f1_dir_test_point,
    };
    pub(crate) use crate::f1::store::types::CSiftChainRef;
    pub(crate) use crate::f1::store::types::CSiftDirChain;
    pub(crate) use crate::f1::store::types::CSiftDirPart;
    pub(crate) use crate::f1::store::types::CSiftExtent;
    pub(crate) use crate::f1::store::types::CSiftFreeExtent;
    pub(crate) use crate::f1::store::types::CSiftSegEntry;
    pub(crate) use crate::flip7_core_root::range::{sift_bound_unpack, sift_range_span};
    pub(crate) use crate::r3_core_ffi::pg_rs_call;
}
#[allow(unused_imports)]
use self::prelude::*;
#[allow(unused_imports)]
pub(crate) use crate::f1::store::fl_ops::{
    f1c_apply_free_page, f1c_extend_rs, f1c_lock_meta_rs, f1c_meta_hwm_head, f1c_take_free_rs,
    freelist_walk_rs, store_free_below_rs, store_free_profile_rs, store_free_stats_rs,
    store_removable_rs,
};
#[cfg(feature = "testing")]
#[allow(unused_imports)]
pub(crate) use crate::f1::store::store_abi2::{f1c_test_fault_error, libc_kill_self};
#[cfg(feature = "testing")]
#[allow(unused_imports)]
pub(crate) use crate::f1::store::store_abi2::{
    f1c_test_sigkill_rs, sift_store_dir_test_books, sift_store_dir_test_chain_point,
    sift_store_dir_test_leave, sift_store_dir_test_point,
};
#[allow(unused_imports)]
pub(crate) use crate::f1::store::store_abi2::{
    invalidate_mapping, sift_dir_alloc, sift_dir_copy, sift_dir_free, sift_dir_pin,
    sift_dir_publish, sift_dir_version_peek, sift_freelist_walk, sift_meta_update,
    sift_store_free_below, sift_store_free_profile, sift_store_free_stats, sift_store_meta_flags,
    sift_store_meta_has_flag, sift_store_removable, sift_store_space_exclusive,
    sift_wal_flush_inserted,
};

#[allow(unused_imports)]
pub(crate) use crate::f1::store::store_abi::{
    F21Arg, dir_read_segs_rs, f1c_bound_of, rekey_cb, stamp_f21_cb,
};
#[allow(unused_imports)]
pub(crate) use crate::f1::store::store_abi::{
    f1c_dir_has_page_rs, f1c_err_format_newer_rs, f1c_err_live_corrupt_rs,
    f1c_err_no_free_below_rs, f1c_fl_walk_rs, f1c_init_new_pages_rs, f1c_live_rewrite_page_rs,
    f1c_meta_peek_rs, f1c_meta_set_fl_hwm_rs, f1c_meta_upgrade_bm25_f21_rs, f1c_new_gen_rs,
    f1c_ref_span_rs, f1c_rekey_layout_rs, f1c_write_fl_chain_rs, f1c_write_new_pages_rs, lock_meta,
    sift_dir_read, sift_dir_read_range, sift_dir_read_segs, sift_dir_update, sift_dir_version,
    store_update,
};
#[allow(unused_imports)]
pub(crate) use crate::f1::store::store_upd_ops::{dir_update_rs, store_update_rs};

pub(crate) const SIFT_META_SIZE: usize = 704;
pub(crate) const SIFT_META_BASE_SIZE: usize = 64;
pub(crate) const SIFT_META_FORMAT_SIZE: usize = 8;
pub(crate) const SIFT_META_OFF_MAGIC: usize = 0;
pub(crate) const SIFT_META_OFF_MINOR: usize = 6;
pub(crate) use crate::f1::consts::SIFT_META_OFF_ANALYZER_HASH;
pub(crate) use crate::f1::consts::SIFT_META_OFF_FLAGS;
pub(crate) const SIFT_META_OFF_NEXT_GEN: usize = 24;
pub(crate) const SIFT_META_OFF_NDOCS: usize = 32;
pub(crate) const SIFT_META_OFF_SUM_DL: usize = 40;
pub(crate) const SIFT_META_OFF_FL_HEAD: usize = 48;
pub(crate) const SIFT_META_OFF_HWM: usize = 52;
pub(crate) const SIFT_DIR_CHAINED: u16 = 0x0001;
pub(crate) const SIFT_DIR_CHAINED_USED: u32 = 12;
pub(crate) const SIFT_FREELIST_CAP: usize = 509;
pub(crate) const SIFT_ALLOC_MAX_LOCKED: usize = 32;
pub(crate) const SIFT_FORMAT_MINOR_DIRCHAIN: u16 = 7;
pub(crate) const SIFT_BM25_SEGFMT_MAX: u16 = 11;
pub(crate) const SIFT_COL_FORMAT_WBUFKEY: u8 = 55;
pub(crate) const SIFT_FORMAT_MINOR_WBUFKEY: u16 = 7;
pub(crate) use crate::f1::consts::SIFT_SEG_VERS;
pub(crate) const SIFT_FORMAT_MINOR_VERS: u16 = 3;
pub(crate) const SIFT_FORMAT_MINOR_BASE: u16 = 2;
pub(crate) const SIFT_COL_FORMAT_MAX_READ: u16 = 55;
pub(crate) const SIFT_COL_FORMAT_WIDE_ROWS: u16 = 11;

/// C-ABI `SiftDirSnapshot` prefix (736 bytes, `src/core/f1/store/store.h`).
#[repr(C)]
pub struct CSiftDirSnapshot {
    pub meta: [u8; SIFT_META_SIZE],
    pub version: u32,
    pub nsegs: c_int,
    pub partial: bool,
    pub _pad0: [u8; 7],
    pub chain: *mut u32,
    pub nchain: c_int,
    pub _pad1: u32,
}
pub(crate) const _: () = assert!(size_of::<CSiftDirSnapshot>() == 736);
pub(crate) const _: () = assert!(offset_of!(CSiftDirSnapshot, version) == 704);
pub(crate) const _: () = assert!(offset_of!(CSiftDirSnapshot, nsegs) == 708);
pub(crate) const _: () = assert!(offset_of!(CSiftDirSnapshot, chain) == 720);
pub(crate) const _: () = assert!(offset_of!(CSiftDirSnapshot, nchain) == 728);

impl CSiftDirSnapshot {
    #[inline]
    pub(crate) unsafe fn segs_ptr(&self) -> *const CSiftSegEntry {
        // SAFETY: flexible array `segs[]` starts immediately after the 736-byte header.
        unsafe {
            ptr::from_ref(self)
                .cast::<u8>()
                .add(size_of::<Self>())
                .cast()
        }
    }

    #[inline]
    pub(crate) unsafe fn segs_mut_ptr(&mut self) -> *mut CSiftSegEntry {
        // SAFETY: flexible array `segs[]` starts immediately after the 736-byte header.
        unsafe {
            ptr::from_mut(self)
                .cast::<u8>()
                .add(size_of::<Self>())
                .cast()
        }
    }

    #[inline]
    pub(crate) unsafe fn segs_slice(&self) -> &[CSiftSegEntry] {
        let n = self.nsegs.max(0) as usize;
        if n == 0 {
            &[]
        } else {
            // SAFETY: caller guarantees `self` was allocated with room for `self.nsegs` entries.
            unsafe { core::slice::from_raw_parts(self.segs_ptr(), n) }
        }
    }

    #[inline]
    pub(crate) fn total_bytes(&self) -> usize {
        size_of::<Self>() + (self.nsegs.max(0) as usize) * size_of::<CSiftSegEntry>()
    }

    #[inline]
    pub(crate) fn meta_u32(&self, off: usize) -> u32 {
        u32::from_ne_bytes(self.meta[off..off + 4].try_into().unwrap_or([0; 4]))
    }

    #[inline]
    pub(crate) fn meta_u64(&self, off: usize) -> u64 {
        u64::from_ne_bytes(self.meta[off..off + 8].try_into().unwrap_or([0; 8]))
    }
}

/// C-ABI `SiftDirChange` (56 bytes, `src/core/f1/store/store.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftDirChange {
    pub fn_cb: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void)>,
    pub arg: *mut c_void,
    pub release: *const CSiftExtent,
    pub nrelease: c_int,
    pub extra: i32,
    pub immediate: bool,
    pub _pad0: [u8; 3],
    pub nadd: c_int,
    pub chain_below: u32,
    pub chain_below_mode: u32,
    pub chain_deferred: *mut bool,
}
pub(crate) const _: () = assert!(size_of::<CSiftDirChange>() == 56);

impl Default for CSiftDirChange {
    fn default() -> Self {
        Self {
            fn_cb: None,
            arg: ptr::null_mut(),
            release: ptr::null(),
            nrelease: 0,
            extra: INVALID_BUFFER,
            immediate: false,
            _pad0: [0; 3],
            nadd: 0,
            chain_below: 0,
            chain_below_mode: 0,
            chain_deferred: ptr::null_mut(),
        }
    }
}

#[repr(C)]
pub(crate) struct CSiftDirParts {
    pub(crate) entries: *mut c_void,
    pub(crate) n: c_int,
    pub(crate) _pad: u32,
}

#[inline]
pub(crate) fn fl_used(n: usize) -> u32 {
    (8 + n * size_of::<CSiftFreeExtent>()) as u32
}

#[inline]
pub(crate) fn dir_used(n: usize) -> usize {
    8 + n * size_of::<CSiftSegEntry>()
}

#[inline]
pub(crate) fn meta_extended(meta: &[u8; SIFT_META_SIZE]) -> bool {
    meta[SIFT_META_BASE_SIZE..].iter().any(|&b| b != 0)
}

#[inline]
pub(crate) unsafe fn meta_ptr(page: *mut u8) -> *mut u8 {
    // SAFETY: `META(page)` is at `SIFT_PAGE_DATA_OFFSET`.
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET) }
}

#[inline]
pub(crate) unsafe fn dir_ptr(page: *mut u8) -> *mut u8 {
    // SAFETY: `DIR(page)` is at `SIFT_PAGE_DATA_OFFSET`.
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET) }
}

#[inline]
pub(crate) unsafe fn dir_is_chained(dpage: *const u8) -> bool {
    // SAFETY: `SiftDirectoryData.reserved` is u16 at offset 6.
    (unsafe { ptr::read_unaligned(dpage.add(6).cast::<u16>()) } & SIFT_DIR_CHAINED) != 0
}

#[inline]
pub(crate) unsafe fn copy_meta_into(snap: &mut CSiftDirSnapshot, mpage: *const u8, used: u32) {
    // SAFETY: `mpage` has `SIFT_META_SIZE` payload bytes.
    unsafe {
        ptr::copy_nonoverlapping(
            mpage.add(SIFT_PAGE_DATA_OFFSET),
            snap.meta.as_mut_ptr(),
            SIFT_META_SIZE,
        )
    };
    if (used as usize) < SIFT_META_SIZE {
        snap.meta[SIFT_META_BASE_SIZE..].fill(0);
    }
}

fn lock_checked_special<F>(
    index: *mut c_void,
    blk: u32,
    ptype: u32,
    mode: i32,
    buf_out: &mut i32,
    err: *mut SiftErrBuf,
    check: F,
) -> SiftStatus
where
    F: FnOnce(*mut u8, u32) -> SiftStatus,
{
    let mut b = INVALID_BUFFER;
    let mut p = ptr::null_mut();
    crate::r3_core_ffi::st_try!(crate::f1::store::host::read_checked_meta_or_dir(
        index, blk, ptype, mode, &mut b, &mut p, err
    ));
    let st = check(p, buf_page_info(b).used);
    if !st.is_ok() {
        unsafe { UnlockReleaseBuffer(b) };
        return st;
    }
    *buf_out = b;
    SiftStatus::Ok
}

pub(crate) fn lock_meta_rs(
    index: *mut c_void,
    mode: i32,
    buf_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    lock_checked_special(
        index,
        SIFT_METAPAGE_BLKNO,
        SIFT_PT_META,
        mode,
        buf_out,
        err,
        |p, used| unsafe {
            sift_rs_f1_check_meta_payload(
                index,
                p,
                used,
                SIFT_META_FORMAT_SIZE as u32,
                SIFT_META_BASE_SIZE as u32,
                SIFT_META_SIZE as u32,
                SIFT_FORMAT_MINOR,
                err,
            )
        },
    )
}

pub(crate) fn lock_dir_rs(
    index: *mut c_void,
    mode: i32,
    buf_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    lock_checked_special(
        index,
        SIFT_DIRECTORY_BLKNO,
        SIFT_PT_DIRECTORY,
        mode,
        buf_out,
        err,
        |p, used| unsafe { sift_rs_f1_check_dir_payload(index, p, used, err) },
    )
}

pub(crate) fn lock_dir_alone_rs(
    index: *mut c_void,
    mode: i32,
    buf_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut nblks = 0u32;
    crate::r3_core_ffi::st_try!(rel_nblocks(index, &mut nblks, err));
    if nblks <= SIFT_DIRECTORY_BLKNO {
        let mut mb = INVALID_BUFFER;
        crate::r3_core_ffi::st_try!(lock_meta_rs(index, PG_BUF_SHARE as i32, &mut mb, err));
        unsafe { UnlockReleaseBuffer(mb) };
    }
    let (b, p) = match crate::f1::store::host::read_buf_mode(
        index,
        SIFT_DIRECTORY_BLKNO,
        1,
        mode as u32,
        err,
    ) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let info = buf_page_info(b);
    let ptype = unsafe { ptr::read_unaligned(p.add(SIFT_BLCKSZ - 16).cast::<u16>()) };
    if info.layout_ok && u32::from(ptype) == SIFT_PT_DIRECTORY {
        let st = check_page_rs(index, b, SIFT_PT_DIRECTORY, 0, err);
        if !st.is_ok() {
            unsafe { UnlockReleaseBuffer(b) };
            return st;
        }
        let st = unsafe { sift_rs_f1_check_dir_payload(index, p, info.used, err) };
        if !st.is_ok() {
            unsafe { UnlockReleaseBuffer(b) };
            return st;
        }
        *buf_out = b;
        return SiftStatus::Ok;
    }
    unsafe { UnlockReleaseBuffer(b) };
    let mut mb = INVALID_BUFFER;
    crate::r3_core_ffi::st_try!(lock_meta_rs(index, PG_BUF_SHARE as i32, &mut mb, err));
    unsafe { UnlockReleaseBuffer(mb) };
    lock_dir_rs(index, mode, buf_out, err)
}

fn promote_corrupt_index(index: *mut c_void, st: SiftStatus, err: *mut SiftErrBuf) -> SiftStatus {
    if st != SiftStatus::ErrCorruptIndex || err.is_null() {
        return st;
    }
    let (msg, detail) = unsafe {
        let eb = &*err;
        let m = core::ffi::CStr::from_ptr(eb.msg.as_ptr().cast())
            .to_string_lossy()
            .into_owned();
        let d = core::ffi::CStr::from_ptr(eb.detail.as_ptr().cast())
            .to_string_lossy()
            .into_owned();
        (m, d)
    };
    let det = if detail.is_empty() {
        None
    } else {
        Some(detail.as_str())
    };
    crate::f1::store::host::raise_damage_index(index, &msg, det, None, err)
}

pub(crate) fn dir_read_rs(
    index: *mut c_void,
    with_meta: bool,
    keys: *const c_void,
    snap_out: &mut *mut CSiftDirSnapshot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut mb = INVALID_BUFFER;
    let mut db = INVALID_BUFFER;
    crate::r3_core_ffi::st_try!(lock_meta_rs(index, PG_BUF_SHARE as i32, &mut mb, err));
    let st = lock_dir_rs(index, PG_BUF_SHARE as i32, &mut db, err);
    if !st.is_ok() {
        unsafe { UnlockReleaseBuffer(mb) };
        return st;
    }
    let m_info = buf_page_info(mb);
    let d_info = buf_page_info(db);
    let d = unsafe { dir_ptr(d_info.page) };
    let version = unsafe { ptr::read_unaligned(d.cast::<u32>()) };
    let d_nsegs = unsafe { ptr::read_unaligned(d.add(4).cast::<u16>()) } as c_int;
    let root = if unsafe { dir_is_chained(d) } {
        unsafe { ptr::read_unaligned(d.add(8).cast::<u32>()) }
    } else {
        0
    };
    let mut ents = CSiftDirEntries {
        segs: unsafe { d.add(8).cast() },
        nsegs: d_nsegs,
        _pad0: 0,
        blocks: ptr::null_mut(),
        nblocks: 0,
        kept: true,
        _pad1: [0; 3],
    };
    let mut partial = false;
    if root != 0 && !keys.is_null() {
        let mut segs = ptr::null_mut();
        let mut chain: CSiftDirChain = unsafe { core::mem::zeroed() };
        let mut n = 0i32;
        let st = unsafe {
            sift_rs_f1_dirchain_read(
                index,
                root,
                u64::from(version),
                0,
                keys,
                &mut segs,
                &mut chain,
                &mut n,
                err,
            )
        };
        if !st.is_ok() {
            unsafe {
                UnlockReleaseBuffer(db);
                UnlockReleaseBuffer(mb);
            }
            return promote_corrupt_index(index, st, err);
        }
        unsafe {
            if !chain.leaf.is_null() {
                sift_host_free(chain.leaf.cast());
            }
            if !chain.inner.is_null() {
                sift_host_free(chain.inner.cast());
            }
        }
        partial = (n as u32) < chain.nall;
        ents = CSiftDirEntries {
            segs,
            nsegs: n,
            _pad0: 0,
            blocks: chain.blocks,
            nblocks: chain.nblocks,
            kept: false,
            _pad1: [0; 3],
        };
    } else if root != 0 {
        let st =
            unsafe { sift_rs_f1_dirchain_entries(index, root, u64::from(version), &mut ents, err) };
        if !st.is_ok() {
            unsafe {
                UnlockReleaseBuffer(db);
                UnlockReleaseBuffer(mb);
            }
            return promote_corrupt_index(index, st, err);
        }
    }
    let sz =
        size_of::<CSiftDirSnapshot>() + (ents.nsegs.max(0) as usize) * size_of::<CSiftSegEntry>();
    let raw = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), sz, 8, false, err) };
    if raw.is_null() {
        unsafe {
            sift_dirchain_entries_release(&mut ents);
            UnlockReleaseBuffer(db);
            UnlockReleaseBuffer(mb);
        }
        return SiftStatus::ErrOom;
    }
    unsafe {
        ptr::write_bytes(raw, 0, size_of::<CSiftDirSnapshot>());
        let snap = &mut *(raw.cast::<CSiftDirSnapshot>());
        if with_meta {
            copy_meta_into(snap, m_info.page, m_info.used);
        }
        snap.version = version;
        snap.nsegs = ents.nsegs;
        snap.partial = partial;
        snap.nchain = ents.nblocks;
        if ents.nblocks > 0 {
            let bsz = ents.nblocks as usize * size_of::<u32>();
            let cp = sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bsz, 4, false, err);
            if cp.is_null() {
                sift_dirchain_entries_release(&mut ents);
                UnlockReleaseBuffer(db);
                UnlockReleaseBuffer(mb);
                return SiftStatus::ErrOom;
            }
            ptr::copy_nonoverlapping(ents.blocks, cp.cast(), ents.nblocks as usize);
            snap.chain = cp.cast();
        }
        if ents.nsegs > 0 {
            ptr::copy_nonoverlapping(ents.segs, snap.segs_mut_ptr(), ents.nsegs as usize);
        }
        sift_dirchain_entries_release(&mut ents);
        UnlockReleaseBuffer(db);
        UnlockReleaseBuffer(mb);
        *snap_out = snap;
    }
    SiftStatus::Ok
}

pub(crate) fn dir_reload_rs(
    index: *mut c_void,
    slot: *mut *mut c_void,
    cxt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cur = unsafe { *slot }.cast::<CSiftDirSnapshot>();
    let mut same = false;
    if !cur.is_null() {
        let mut mb = INVALID_BUFFER;
        let mut db = INVALID_BUFFER;
        crate::r3_core_ffi::st_try!(lock_meta_rs(index, PG_BUF_SHARE as i32, &mut mb, err));
        let st = lock_dir_rs(index, PG_BUF_SHARE as i32, &mut db, err);
        if !st.is_ok() {
            unsafe { UnlockReleaseBuffer(mb) };
            return st;
        }
        let d = unsafe { dir_ptr(buf_page_info(db).page) };
        let ver = unsafe { ptr::read_unaligned(d.cast::<u32>()) };
        same = ver == unsafe { (*cur).version };
        if same {
            let mi = buf_page_info(mb);
            unsafe { copy_meta_into(&mut *cur, mi.page, mi.used) };
        }
        unsafe {
            UnlockReleaseBuffer(db);
            UnlockReleaseBuffer(mb);
        }
    }
    if !same {
        let old_cx = switch_mcxt(cxt);
        let mut fresh = ptr::null_mut();
        let st = dir_read_rs(index, true, ptr::null(), &mut fresh, err);
        switch_mcxt(old_cx);
        if !st.is_ok() {
            return st;
        }
        unsafe {
            if !(*fresh).chain.is_null() {
                sift_host_free((*fresh).chain.cast());
            }
            (*fresh).chain = ptr::null_mut();
            (*fresh).nchain = 0;
            if !cur.is_null() {
                sift_dir_free(cur);
            }
            *slot = fresh.cast();
        }
    }
    SiftStatus::Ok
}

pub(crate) fn meta_update_rs(
    index: *mut c_void,
    fn_cb: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut mb = INVALID_BUFFER;
    crate::r3_core_ffi::st_try!(lock_meta_rs(index, PG_BUF_EXCL as i32, &mut mb, err));
    let mut xs = CSiftXlog::default();
    let mut mp = ptr::null_mut();
    let mut st = xlog_start(index, &mut xs, err);
    if st.is_ok() {
        st = xlog_register(&mut xs, mb, 0, &mut mp, err);
    }
    if !st.is_ok() {
        unsafe { UnlockReleaseBuffer(mb) };
        return st;
    }
    if buf_page_info(mb).used < SIFT_META_SIZE as u32 {
        unsafe {
            ptr::write_bytes(
                meta_ptr(mp).add(SIFT_META_BASE_SIZE),
                0,
                SIFT_META_SIZE - SIFT_META_BASE_SIZE,
            )
        };
    }
    let mut a = SiftF1PgArgs {
        n: [10, 0, 0, 0],
        p: [
            fn_cb as *mut c_void,
            unsafe { meta_ptr(mp) }.cast(),
            arg,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ],
        ..Default::default()
    };
    let st = pg_op(12, &mut a, err);
    if !st.is_ok() {
        let _ = xlog_abort(&mut xs, err);
        unsafe { UnlockReleaseBuffer(mb) };
        return st;
    }
    if !a.b[0] {
        let _ = xlog_abort(&mut xs, err);
        unsafe { UnlockReleaseBuffer(mb) };
        return SiftStatus::Ok;
    }
    let meta_bytes = unsafe { &*(meta_ptr(mp).cast::<[u8; SIFT_META_SIZE]>()) };
    if meta_extended(meta_bytes) {
        page_set_used(mp, SIFT_META_SIZE as u32);
    }
    let st = xlog_finish(&mut xs, err);
    unsafe { UnlockReleaseBuffer(mb) };
    st
}

pub(crate) fn inval_mapping_rs(index: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.p[0] = index;
    a.n[0] = 7;
    a.b[1] = true;
    pg_op(4, &mut a, err)
}
