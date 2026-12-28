pub(crate) mod prelude {
    pub(crate) use crate::c::{sift_host_alloc, sift_host_free};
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
    pub(crate) use crate::store::dirchain_write::{
        SiftRsF1DirchainWriteArgs, sift_rs_f1_dirchain_write,
    };
    pub(crate) use crate::store::eng::dirpart_arrange_rs;
    pub(crate) use crate::store::freelist::{CFreePageView, CFreePlan};
    pub(crate) use crate::store::freelist_ops::{apply_free, sift_rs_f1_prepare_free};
    pub(crate) use crate::store::host::{
        CSiftXlog, FIRST_DATA_BLKNO, GENERIC_XLOG_FULL_IMAGE, MAX_GENERIC_XLOG_PAGES,
        META_PAGE_TYPE, PG_BUF_EXCL, PG_BUF_SHARE, PG_ELEVEL_ERROR,
        PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE, ReadBufOpArgs, SIFT_DIRECTORY_BLKNO,
        SIFT_METAPAGE_BLKNO, SIFT_PT_DATA, SIFT_PT_DIRECTORY, SIFT_PT_FREELIST, SIFT_PT_LIVE,
        SIFT_PT_SEGHEADER, UnlockReleaseBuffer, buf_page_info, check_page_rs, log_pages,
        page_init_img, page_set_used, raise_damage_index, raise_ereport, raise_store_corrupt,
        read_buf_op, rel_info, rel_name_string, rel_nblocks, switch_mcxt, xlog_abort, xlog_finish,
        xlog_register, xlog_start,
    };
    pub(crate) use crate::store::space::CFreeStats;
    pub(crate) use crate::store::store::{
        sift_rs_f1_check_dir_payload, sift_rs_f1_check_meta_payload,
    };
    pub(crate) use crate::store::types::{
        CSiftChainRef, CSiftDirChain, CSiftDirPart, CSiftExtent, CSiftFreeExtent, CSiftSegEntry,
    };
    #[cfg(feature = "testing")]
    pub(crate) use crate::store::upd::sift_rs_f1_dir_test_chain_point;
    #[cfg(feature = "testing")]
    pub(crate) use crate::store::upd::sift_rs_f1_dir_test_leave;
    #[cfg(feature = "testing")]
    pub(crate) use crate::store::upd::sift_rs_f1_dir_test_point;
    pub(crate) use crate::store::upd::{SiftRsF1CheckDirResultArgs, sift_rs_f1_check_dir_result};
    pub(crate) use crate::store::upd::{SiftRsF1SegMinorArgs, sift_rs_f1_seg_minor};
    pub(crate) use core::ffi::{c_int, c_void};
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;
    pub(crate) use core::sync::atomic::Ordering;
    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_abi::{SiftErrBuf, SiftStatus};
    pub(crate) use sift_f1_store::dir_substrate::wire::{
        SIFT_DIR_WIDE_MAX, SIFT_FORMAT_MAJOR, SIFT_FORMAT_MINOR, SIFT_MAGIC,
    };
    pub(crate) use sift_pg_base::pg::frame::pg_rs_call;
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
    index: *mut sift_abi::HostRel,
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
    let (mut b, mut p) = (INVALID_BUFFER, ptr::null_mut());
    crate::try_status!(crate::store::host::read_checked_meta_or_dir(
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
pub fn lock_meta_rs(
    index: *mut sift_abi::HostRel,
    mode: i32,
    buf_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    lock_checked_special(
        index,
        SIFT_METAPAGE_BLKNO,
        META_PAGE_TYPE,
        mode,
        buf_out,
        err,
        |p, used| unsafe {
            crate::guard::run_ffi(err, || {
                sift_rs_f1_check_meta_payload(
                    index,
                    p,
                    used,
                    SIFT_META_FORMAT_SIZE as u32,
                    SIFT_META_BASE_SIZE as u32,
                    SIFT_META_SIZE as u32,
                    SIFT_FORMAT_MINOR,
                )
            })
        },
    )
}
pub(crate) fn lock_dir_rs(
    index: *mut sift_abi::HostRel,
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
        |p, used| unsafe { sift_rs_f1_check_dir_payload(index, p, used, &mut *err) },
    )
}
pub(crate) fn lock_dir_alone_rs(
    index: *mut sift_abi::HostRel,
    mode: i32,
    buf_out: &mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut nblks = 0u32;
        crate::try_status!(rel_nblocks(index, &mut nblks, err));
        if nblks <= SIFT_DIRECTORY_BLKNO {
            let mut mb = INVALID_BUFFER;
            crate::try_status!(lock_meta_rs(index, PG_BUF_SHARE as i32, &mut mb, err));
            UnlockReleaseBuffer(mb);
        }
        let (b, p) = match crate::store::host::read_buf_mode(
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
        let ptype = ptr::read_unaligned(p.add(SIFT_BLCKSZ - 16).cast::<u16>());
        if info.layout_ok && u32::from(ptype) == SIFT_PT_DIRECTORY {
            let st = check_page_rs(index, b, SIFT_PT_DIRECTORY, 0, err);
            if !st.is_ok() {
                UnlockReleaseBuffer(b);
                return st;
            }
            let st = sift_rs_f1_check_dir_payload(index, p, info.used, err);
            if !st.is_ok() {
                UnlockReleaseBuffer(b);
                return st;
            }
            *buf_out = b;
            return SiftStatus::Ok;
        }
        UnlockReleaseBuffer(b);
        let mut mb = INVALID_BUFFER;
        crate::try_status!(lock_meta_rs(index, PG_BUF_SHARE as i32, &mut mb, err));
        UnlockReleaseBuffer(mb);
        lock_dir_rs(index, mode, buf_out, err)
    }
}
fn promote_corrupt_index(
    index: *mut sift_abi::HostRel,
    st: SiftStatus,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    if st != SiftStatus::ErrCorruptIndex {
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
    crate::store::host::raise_damage_index(index, &msg, det, None, err)
}
pub fn dir_read_rs(
    index: *mut sift_abi::HostRel,
    with_meta: bool,
    keys: *const c_void,
    snap_out: &mut *mut CSiftDirSnapshot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut mb, mut db) = (INVALID_BUFFER, INVALID_BUFFER);
        crate::try_status!(lock_meta_rs(index, PG_BUF_SHARE as i32, &mut mb, err));
        let st = lock_dir_rs(index, PG_BUF_SHARE as i32, &mut db, err);
        if !st.is_ok() {
            UnlockReleaseBuffer(mb);
            return st;
        }
        let m_info = buf_page_info(mb);
        let d_info = buf_page_info(db);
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
            {
                let mut segs = ptr::null_mut();
                let mut chain = CSiftDirChain::default();
                let mut n = 0i32;
                let st = crate::guard::run_ffi(err, || {
                    sift_rs_f1_dirchain_read(SiftRsF1DirchainReadArgs {
                        index,
                        root,
                        version: u64::from(version),
                        room: 0,
                        keys,
                        segs_out: &mut segs,
                        chain_out: &mut chain,
                        n_out: &mut n,
                    })
                });
                if !st.is_ok() {
                    UnlockReleaseBuffer(db);
                    UnlockReleaseBuffer(mb);
                    return promote_corrupt_index(index, st, &mut *err);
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
            }
        } else if root != 0 {
            {
                let st = crate::guard::run_ffi(err, || {
                    sift_rs_f1_dirchain_entries(index, root, u64::from(version), &mut ents)
                });
                if !st.is_ok() {
                    UnlockReleaseBuffer(db);
                    UnlockReleaseBuffer(mb);
                    return promote_corrupt_index(index, st, &mut *err);
                }
            }
        }
        let sz = size_of::<CSiftDirSnapshot>()
            + (ents.nsegs.max(0) as usize) * size_of::<CSiftSegEntry>();
        let raw = sift_host_alloc(ptr::null_mut(), ptr::null_mut(), sz, 8, false, err);
        if raw.is_null() {
            sift_dirchain_entries_release(&mut ents);
            UnlockReleaseBuffer(db);
            UnlockReleaseBuffer(mb);
            return SiftStatus::ErrOom;
        }
        {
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
}
pub(crate) fn dir_reload_rs(
    index: *mut sift_abi::HostRel,
    slot: *mut *mut c_void,
    cxt: *mut sift_abi::HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cur = (*slot).cast::<CSiftDirSnapshot>();
        let mut same = false;
        if !cur.is_null() {
            let (mut mb, mut db) = (INVALID_BUFFER, INVALID_BUFFER);
            crate::try_status!(lock_meta_rs(index, PG_BUF_SHARE as i32, &mut mb, err));
            let st = lock_dir_rs(index, PG_BUF_SHARE as i32, &mut db, err);
            if !st.is_ok() {
                UnlockReleaseBuffer(mb);
                return st;
            }
            let d = dir_ptr(buf_page_info(db).page);
            let ver = ptr::read_unaligned(d.cast::<u32>());
            same = ver == (*cur).version;
            if same {
                let mi = buf_page_info(mb);
                copy_meta_into(&mut *cur, mi.page, mi.used);
            }
            UnlockReleaseBuffer(db);
            UnlockReleaseBuffer(mb);
        }
        if !same {
            let old_cx = switch_mcxt(cxt);
            let mut fresh = ptr::null_mut();
            let st = dir_read_rs(index, true, ptr::null(), &mut fresh, err);
            switch_mcxt(old_cx);
            sift_pg_base::try_status!(st);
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
        SiftStatus::Ok
    }
}
pub fn meta_update_rs(
    index: *mut sift_abi::HostRel,
    fn_cb: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut mb = INVALID_BUFFER;
        crate::try_status!(lock_meta_rs(index, PG_BUF_EXCL as i32, &mut mb, err));
        let (mut xs, mut mp) = (CSiftXlog::default(), ptr::null_mut());
        let mut st = xlog_start(index, &mut xs, err);
        if st.is_ok() {
            st = xlog_register(&mut xs, mb, 0, &mut mp, err);
        }
        if !st.is_ok() {
            UnlockReleaseBuffer(mb);
            return st;
        }
        if buf_page_info(mb).used < SIFT_META_SIZE as u32 {
            ptr::write_bytes(
                meta_ptr(mp).add(SIFT_META_BASE_SIZE),
                0,
                SIFT_META_SIZE - SIFT_META_BASE_SIZE,
            );
        }
        let mut a = pg_leaf!(StoreCallback; p2: arg, p1:  meta_ptr(mp) , p0: fn_cb as *mut u8, n1: 0, n0: 10);
        let st = a.call(err);
        if !st.is_ok() {
            let _ = xlog_abort(&mut xs, err);
            UnlockReleaseBuffer(mb);
            return st;
        }
        if !a.b0 {
            let _ = xlog_abort(&mut xs, err);
            UnlockReleaseBuffer(mb);
            return SiftStatus::Ok;
        }
        let meta_bytes = &*(meta_ptr(mp).cast::<[u8; SIFT_META_SIZE]>());
        if meta_extended(meta_bytes) {
            page_set_used(mp, SIFT_META_SIZE as u32);
        }
        let st = xlog_finish(&mut xs, err);
        UnlockReleaseBuffer(mb);
        st
    }
}
pub(crate) fn inval_mapping_rs(index: *mut sift_abi::HostRel, err: &mut SiftErrBuf) -> SiftStatus {
    let mut a = pg_leaf!(StoreWal; p0: index, n0: 7, b1: true);
    unsafe { a.call(err) }
}
