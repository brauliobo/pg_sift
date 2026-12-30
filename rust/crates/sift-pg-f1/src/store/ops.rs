pub(crate) mod prelude {
    pub(crate) use crate::c::sift_host_free;
    pub(crate) use crate::common::LockedBuf;
    pub(crate) use crate::consts::{SIFT_BLCKSZ, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD};
    pub(crate) use crate::core::dirpart::{sift_dirpart_leave, sift_dirpart_open};
    pub(crate) use crate::core::freelist_profile::{
        SPACE_EXCLUSIVE, SPACE_LIMIT, sift_rs_free_profile_build,
    };
    pub(crate) use crate::lane::live::seg_read_header_used_rs;
    pub(crate) use crate::lane::ops::segs_have_layout;
    pub(crate) use crate::store::dirchain::{
        CSiftDirEntries, SiftRsF1DirchainReadArgs, sift_dir_flat_max,
        sift_dirchain_entries_release, sift_rs_f1_dirchain_entries, sift_rs_f1_dirchain_load,
        sift_rs_f1_dirchain_read,
    };
    pub(crate) use crate::store::dirchain_write::sift_rs_f1_dirchain_write;
    pub(crate) use crate::store::eng::dirpart_arrange_rs;
    pub(crate) use crate::store::freelist::{CFreePageView, CFreePlan};
    pub(crate) use crate::store::freelist_ops::{apply_free, sift_rs_f1_prepare_free};
    pub(crate) use crate::store::host::{
        CSiftXlog, FIRST_DATA_BLKNO, GENERIC_XLOG_FULL_IMAGE, MAX_GENERIC_XLOG_PAGES,
        META_PAGE_TYPE, PG_BUF_EXCL, PG_BUF_SHARE, PG_ELEVEL_ERROR,
        PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE, SIFT_DIRECTORY_BLKNO, SIFT_METAPAGE_BLKNO,
        SIFT_PT_DATA, SIFT_PT_DIRECTORY, SIFT_PT_FREELIST, SIFT_PT_LIVE, SIFT_PT_SEGHEADER,
        UnlockReleaseBuffer, buf_page_info, page_init_img, page_set_used, rel_info,
        rel_name_string, switch_mcxt,
    };
    pub(crate) use crate::store::host::{
        try_check_page, try_log_pages, try_raise_damage_index, try_raise_ereport,
        try_raise_store_corrupt, try_read_buf, try_read_checked_meta_or_dir, try_rel_nblocks,
        try_xlog_abort, try_xlog_edit_one, try_xlog_finish, try_xlog_register, try_xlog_start,
    };
    pub(crate) use crate::store::space::CFreeStats;
    pub(crate) use crate::store::store::{
        sift_rs_f1_check_dir_payload, sift_rs_f1_check_meta_payload,
    };
    pub(crate) use crate::store::types::{
        CSiftChainRef, CSiftDirChain, CSiftDirPart, CSiftExtent, CSiftFreeExtent, CSiftSegEntry,
    };
    pub(crate) use crate::store::upd::sift_rs_f1_check_dir_result;
    #[cfg(feature = "testing")]
    pub(crate) use crate::store::upd::sift_rs_f1_dir_test_chain_point;
    #[cfg(feature = "testing")]
    pub(crate) use crate::store::upd::sift_rs_f1_dir_test_leave;
    #[cfg(feature = "testing")]
    pub(crate) use crate::store::upd::sift_rs_f1_dir_test_point;
    pub(crate) use crate::store::upd::sift_rs_f1_seg_minor;
    pub(crate) use core::ffi::{c_int, c_void};
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;
    pub(crate) use core::sync::atomic::Ordering;
    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{SiftErrBuf, SiftStatus};
    pub(crate) use sift_f1_store::dir_substrate::wire::{
        SIFT_DIR_WIDE_MAX, SIFT_FORMAT_MAJOR, SIFT_FORMAT_MINOR, SIFT_MAGIC,
    };
    pub(crate) use sift_host::SiftError;
    pub(crate) use sift_pg_base::pg::frame::{pg_result, pg_result_out};
    pub(crate) use sift_pg_core::sys::root::range::{sift_bound_unpack, sift_range_span};
}
pub(crate) use crate::store::abi::{
    f1c_dir_has_page_rs, f1c_err_format_newer_rs, f1c_err_live_corrupt_rs,
    f1c_err_no_free_below_rs, f1c_fl_walk_rs, f1c_init_new_pages_rs, f1c_live_rewrite_page_rs,
    f1c_meta_peek_rs, f1c_meta_set_fl_hwm_rs, f1c_meta_upgrade_bm25_f21_rs, f1c_new_gen_rs,
    f1c_ref_span_rs, f1c_rekey_layout_rs, f1c_write_fl_chain_rs, f1c_write_new_pages_rs,
};
#[cfg(feature = "testing")]
pub(crate) use crate::store::directory_exports::f1c_test_sigkill_rs;
pub(crate) use crate::store::directory_exports::{sift_dir_copy, sift_dir_version_peek};
pub use crate::store::directory_exports::{
    sift_dir_free, sift_store_space_exclusive, sift_wal_flush_inserted,
};
pub(crate) use crate::store::fl::{
    f1c_apply_free_page, f1c_extend_rs, f1c_lock_meta_rs, f1c_meta_hwm_head, f1c_take_free_rs,
    store_free_below_rs, store_free_profile_rs,
};
pub use crate::store::fl::{freelist_walk_rs, store_free_stats_rs};
use crate::store::host::{StoreCallback, StoreWal};
use crate::store::ops::prelude::*;
pub use crate::store::upd_run::dir_update_rs;
pub(crate) use sift_f1_store::wire::SIFT_META_BASE_SIZE;
pub(crate) use sift_pg_base::abi::engine::SIFT_META_SIZE;
use sift_pg_base::pg_leaf;
pub(crate) const SIFT_META_FORMAT_SIZE: usize = 8;
pub(crate) const SIFT_META_OFF_MAGIC: usize = 0;
pub(crate) const SIFT_META_OFF_MINOR: usize = 6;
pub(crate) use crate::consts::{SIFT_META_OFF_ANALYZER_HASH, SIFT_META_OFF_FLAGS};
pub(crate) const SIFT_META_OFF_NEXT_GEN: usize = 24;
pub(crate) const SIFT_META_OFF_FL_HEAD: usize = 48;
pub(crate) const SIFT_META_OFF_HWM: usize = 52;
pub(crate) const SIFT_DIR_CHAINED: u16 = 0x0001;
pub(crate) const SIFT_DIR_CHAINED_USED: u32 = 12;
pub(crate) const SIFT_FREELIST_CAP: usize = 509;
pub(crate) use crate::store::freelist_ops::MAX_LOCKED_ALLOCATION_BLOCKS;
pub(crate) const SIFT_FORMAT_MINOR_DIRCHAIN: u16 = 7;
pub(crate) use crate::bm25::seg_abi::SIFT_BM25_SEGFMT_MAX;
pub(crate) const SIFT_COL_FORMAT_WBUFKEY: u8 = 55;
pub(crate) const SIFT_FORMAT_MINOR_WBUFKEY: u16 = 7;
pub(crate) use crate::consts::SIFT_SEG_VERS;
pub(crate) const SIFT_FORMAT_MINOR_VERS: u16 = 3;
pub(crate) const SIFT_FORMAT_MINOR_BASE: u16 = 2;
pub(crate) use crate::abi::consts_shared::SIFT_COL_FORMAT_MAX_READ;
pub(crate) use crate::dml::leaf::SIFT_COL_FORMAT_WIDE_ROWS;
pub use sift_pg_base::abi::engine::CSiftDirSnapshot;
/// C-ABI `SiftDirChange` (56 bytes, `src/core/f1/page.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDirChange {
    pub fn_cb: Option<
        unsafe extern "C" fn(
            *mut sift_abi::handles::SiftMetaPageData,
            *mut sift_abi::handles::SiftDirectoryData,
            *mut c_void,
            *mut c_void,
        ),
    >,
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
const _: () = assert!(size_of::<CSiftDirChange>() == 56);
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
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET) }
}
#[inline]
pub(crate) unsafe fn dir_ptr(page: *mut u8) -> *mut u8 {
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET) }
}
#[inline]
pub(crate) unsafe fn dir_is_chained(dpage: *const u8) -> bool {
    (unsafe { ptr::read_unaligned(dpage.add(6).cast::<u16>()) } & SIFT_DIR_CHAINED) != 0
}
#[inline]
pub(crate) unsafe fn copy_meta_into(snap: &mut CSiftDirSnapshot, mpage: *const u8, used: u32) {
    unsafe {
        sift_pg_base::guard::copy_opt(
            mpage.add(SIFT_PAGE_DATA_OFFSET),
            snap.meta.as_mut_ptr(),
            SIFT_META_SIZE,
        )
    };
    if (used as usize) < SIFT_META_SIZE {
        snap.meta[SIFT_META_BASE_SIZE..].fill(0);
    }
}
fn lock_checked_special(
    index: *mut sift_abi::HostRel,
    blk: u32,
    ptype: u32,
    mode: i32,
    check: impl FnOnce(*mut u8, u32) -> Result<(), SiftError>,
) -> Result<i32, SiftError> {
    let (b, p) = try_read_checked_meta_or_dir(index, blk, ptype, mode)?;
    let guard = LockedBuf::new(b, p);
    check(p, buf_page_info(b).used)?;
    Ok(guard.into_raw().0)
}
pub(crate) fn try_lock_meta(index: *mut sift_abi::HostRel, mode: i32) -> Result<i32, SiftError> {
    lock_checked_special(
        index,
        SIFT_METAPAGE_BLKNO,
        META_PAGE_TYPE,
        mode,
        |p, used| unsafe {
            sift_rs_f1_check_meta_payload(
                index,
                p,
                used,
                SIFT_META_FORMAT_SIZE as u32,
                SIFT_META_BASE_SIZE as u32,
                SIFT_META_SIZE as u32,
                SIFT_FORMAT_MINOR,
            )
        },
    )
}
pub fn lock_meta_rs(
    index: *mut sift_abi::HostRel,
    mode: i32,
    buf_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *buf_out = try_lock_meta(index, mode)?;
            Ok(())
        })
    }
}
pub(crate) fn try_lock_dir(index: *mut sift_abi::HostRel, mode: i32) -> Result<i32, SiftError> {
    lock_checked_special(
        index,
        SIFT_DIRECTORY_BLKNO,
        SIFT_PT_DIRECTORY,
        mode,
        |p, used| unsafe { sift_rs_f1_check_dir_payload(index, p, used) },
    )
}
pub(crate) fn try_lock_dir_alone(
    index: *mut sift_abi::HostRel,
    mode: i32,
) -> Result<i32, SiftError> {
    unsafe {
        let nblks = try_rel_nblocks(index)?;
        if nblks <= SIFT_DIRECTORY_BLKNO {
            let mb = try_lock_meta(index, PG_BUF_SHARE as i32)?;
            UnlockReleaseBuffer(mb);
        }
        let (b, p) = try_read_buf(index, SIFT_DIRECTORY_BLKNO, 1, mode as u32)?;
        let guard = LockedBuf::new(b, p);
        let info = buf_page_info(b);
        let ptype = ptr::read_unaligned(p.add(SIFT_BLCKSZ - 16).cast::<u16>());
        if info.layout_ok && u32::from(ptype) == SIFT_PT_DIRECTORY {
            try_check_page(index, b, SIFT_PT_DIRECTORY, 0)?;
            sift_rs_f1_check_dir_payload(index, p, info.used)?;
            return Ok(guard.into_raw().0);
        }
        drop(guard);
        let mb = try_lock_meta(index, PG_BUF_SHARE as i32)?;
        UnlockReleaseBuffer(mb);
        try_lock_dir(index, mode)
    }
}
fn promote_corrupt_index(index: *mut sift_abi::HostRel, err: SiftError) -> SiftError {
    if let sift_host::SiftErrorKind::CorruptIndex {
        ref msg,
        ref detail,
    } = *err
    {
        let det = if detail.is_empty() {
            None
        } else {
            Some(detail.as_str())
        };
        if let Err(e) = try_raise_damage_index(index, msg, det, None) {
            return e;
        }
    }
    err
}
pub(crate) fn try_dir_read(
    index: *mut sift_abi::HostRel,
    with_meta: bool,
    keys: *const c_void,
) -> Result<*mut CSiftDirSnapshot, SiftError> {
    unsafe {
        let mb = LockedBuf::new(try_lock_meta(index, PG_BUF_SHARE as i32)?, ptr::null_mut());
        let db = LockedBuf::new(try_lock_dir(index, PG_BUF_SHARE as i32)?, ptr::null_mut());
        let m_info = buf_page_info(mb.buf);
        let d_info = buf_page_info(db.buf);
        let d = dir_ptr(d_info.page);
        let version = ptr::read_unaligned(d.cast::<u32>());
        let d_nsegs = i32::from(ptr::read_unaligned(d.add(4).cast::<u16>()));
        let root = if dir_is_chained(d) {
            ptr::read_unaligned(d.add(8).cast::<u32>())
        } else {
            0
        };
        let mut ents = CSiftDirEntries {
            segs: d.add(8).cast(),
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
            let mut chain = CSiftDirChain::default();
            let mut n = 0i32;
            if let Err(e) = sift_rs_f1_dirchain_read(SiftRsF1DirchainReadArgs {
                index,
                root,
                version: u64::from(version),
                room: 0,
                keys,
                segs_out: &mut segs,
                chain_out: &mut chain,
                n_out: &mut n,
            }) {
                drop(db);
                drop(mb);
                return Err(promote_corrupt_index(index, e));
            }
            if !chain.leaf.is_null() {
                sift_host_free(chain.leaf);
            }
            if !chain.inner.is_null() {
                sift_host_free(chain.inner);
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
        } else if root != 0
            && let Err(e) = sift_rs_f1_dirchain_entries(index, root, u64::from(version), &mut ents)
        {
            drop(db);
            drop(mb);
            return Err(promote_corrupt_index(index, e));
        }
        let sz = size_of::<CSiftDirSnapshot>()
            + (ents.nsegs.max(0) as usize) * size_of::<CSiftSegEntry>();
        let raw = match crate::common::pg_alloc_aligned(ptr::null_mut(), sz, 8, false) {
            Ok(p) => p,
            Err(e) => {
                sift_dirchain_entries_release(&mut ents);
                return Err(e);
            }
        };
        sift_pg_base::zero::zero_slice(raw, size_of::<CSiftDirSnapshot>());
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
            let cp = match crate::common::pg_alloc_aligned(ptr::null_mut(), bsz, 4, false) {
                Ok(p) => p,
                Err(e) => {
                    sift_dirchain_entries_release(&mut ents);
                    return Err(e);
                }
            };
            sift_pg_base::guard::copy_opt(ents.blocks, cp.cast(), ents.nblocks.max(0) as usize);
            snap.chain = cp.cast();
        }
        if ents.nsegs > 0 {
            sift_pg_base::guard::copy_opt(
                ents.segs,
                snap.segs_mut_ptr(),
                ents.nsegs.max(0) as usize,
            );
        }
        sift_dirchain_entries_release(&mut ents);
        Ok(snap)
    }
}
pub fn dir_read_rs(
    index: *mut sift_abi::HostRel,
    with_meta: bool,
    keys: *const c_void,
    snap_out: &mut *mut CSiftDirSnapshot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *snap_out = try_dir_read(index, with_meta, keys)?;
            Ok(())
        })
    }
}
pub(crate) fn try_dir_reload(
    index: *mut sift_abi::HostRel,
    slot: *mut *mut c_void,
    cxt: *mut sift_abi::HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        let cur = (*slot).cast::<CSiftDirSnapshot>();
        let mut same = false;
        if !cur.is_null() {
            let mb = LockedBuf::new(try_lock_meta(index, PG_BUF_SHARE as i32)?, ptr::null_mut());
            let db = LockedBuf::new(try_lock_dir(index, PG_BUF_SHARE as i32)?, ptr::null_mut());
            let d = dir_ptr(buf_page_info(db.buf).page);
            let ver = ptr::read_unaligned(d.cast::<u32>());
            same = ver == (*cur).version;
            if same {
                let mi = buf_page_info(mb.buf);
                copy_meta_into(&mut *cur, mi.page, mi.used);
            }
        }
        if !same {
            let old_cx = switch_mcxt(cxt);
            let res = try_dir_read(index, true, ptr::null());
            switch_mcxt(old_cx);
            let fresh = res?;
            if !(*fresh).chain.is_null() {
                sift_host_free((*fresh).chain);
            }
            (*fresh).chain = ptr::null_mut();
            (*fresh).nchain = 0;
            if !cur.is_null() {
                sift_dir_free(cur);
            }
            *slot = fresh.cast();
        }
        Ok(())
    }
}
pub(crate) fn try_meta_update(
    index: *mut sift_abi::HostRel,
    fn_cb: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let mb = LockedBuf::new(try_lock_meta(index, PG_BUF_EXCL as i32)?, ptr::null_mut());
        let mut xs = try_xlog_start(index)?;
        let mp = try_xlog_register(&mut xs, mb.buf, 0)?;
        if buf_page_info(mb.buf).used < SIFT_META_SIZE as u32 {
            sift_pg_base::zero::zero_slice(
                meta_ptr(mp).add(SIFT_META_BASE_SIZE),
                SIFT_META_SIZE - SIFT_META_BASE_SIZE,
            );
        }
        let a = match pg_leaf!(StoreCallback; p2: arg, p1: meta_ptr(mp), p0: fn_cb as *mut u8, n1: 0, n0: 10)
            .try_run()
        {
            Ok(a) => a,
            Err(e) => {
                let _ = try_xlog_abort(&mut xs);
                return Err(e);
            }
        };
        if !a.b0 {
            let _ = try_xlog_abort(&mut xs);
            return Ok(());
        }
        let meta_bytes = &*(meta_ptr(mp).cast::<[u8; SIFT_META_SIZE]>());
        if meta_extended(meta_bytes) {
            page_set_used(mp, SIFT_META_SIZE as u32);
        }
        try_xlog_finish(&mut xs)
    }
}
pub fn meta_update_rs(
    index: *mut sift_abi::HostRel,
    fn_cb: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || try_meta_update(index, fn_cb, arg)) }
}
pub(crate) fn try_inval_mapping(index: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    unsafe { pg_leaf!(StoreWal; p0: index, n0: 7, b1: true).try_call() }
}
