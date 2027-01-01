use sift_pg_sys::pg::UnlockReleaseBuffer;
pub(crate) mod prelude {
    pub(crate) use crate::c::sift_host_free;
    pub(crate) use crate::common::LockedBuf;
    pub(crate) use crate::consts::{SIFT_BLCKSZ, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD};
    pub(crate) use crate::core::dirpart::{sift_dirpart_leave, sift_dirpart_open};
    pub(crate) use crate::core::freelist_profile::{SPACE_EXCLUSIVE, SPACE_LIMIT, sift_rs_free_profile_build};
    pub(crate) use crate::lane::live::seg_read_header_used_rs;
    pub(crate) use crate::lane::ops::segs_have_layout;
    pub(crate) use crate::store::dirchain::{
        fill_c_chain_outputs, load_directory_chain, read_directory_chain, sift_dir_flat_max,
    };
    pub(crate) use crate::store::dirchain_write::sift_rs_f1_dirchain_write;
    pub(crate) use crate::store::eng::dirpart_arrange_rs;
    pub(crate) use crate::store::freelist::CFreePlan;
    pub(crate) use crate::store::freelist_ops::{apply_free, sift_rs_f1_prepare_free};
    pub(crate) use crate::store::host::{
        CSiftXlog, FIRST_DATA_BLKNO, GENERIC_XLOG_FULL_IMAGE, MAX_GENERIC_XLOG_PAGES, META_PAGE_TYPE, PG_BUF_EXCL,
        PG_BUF_SHARE, PG_ELEVEL_ERROR, PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE, SIFT_DIRECTORY_BLKNO,
        SIFT_METAPAGE_BLKNO, SIFT_PT_DATA, SIFT_PT_DIRECTORY, SIFT_PT_FREELIST, SIFT_PT_LIVE, SIFT_PT_SEGHEADER,
        buf_page_info, page_init, page_mut, page_set_used, rel_info, rel_name_string, switch_mcxt,
    };
    pub(crate) use crate::store::host::{
        try_check_page, try_log_pages, try_raise_damage_index, try_raise_ereport, try_raise_store_corrupt,
        try_read_buf, try_read_checked_meta_or_dir, try_rel_nblocks, try_xlog_abort, try_xlog_edit_one,
        try_xlog_finish, try_xlog_register, try_xlog_start,
    };
    pub(crate) use crate::store::space::CFreeStats;
    pub(crate) use crate::store::store::{sift_rs_f1_check_dir_payload, sift_rs_f1_check_meta_payload};
    pub(crate) use crate::store::types::{
        CSiftDirChain, CSiftDirPart, CSiftExtent, CSiftFreeExtent, CSiftSegEntry, ChainRef,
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
    pub(crate) use sift_f1_store::dir_substrate::wire::{
        SIFT_DIR_WIDE_MAX, SIFT_FORMAT_MAJOR, SIFT_FORMAT_MINOR, SIFT_MAGIC,
    };
    pub(crate) use sift_host::SiftError;
    pub(crate) use sift_pg_base::pg::frame::{pg_result, pg_result_out};
    pub(crate) use sift_pg_core::sys::root::range::sift_bound_unpack;
}
pub(crate) use crate::store::abi::{
    f1c_dir_has_page_rs, f1c_err_format_newer_rs, f1c_err_live_corrupt_rs, f1c_err_no_free_below_rs,
    f1c_init_new_pages_rs, f1c_live_rewrite_page_rs, f1c_meta_peek_rs, f1c_meta_set_fl_hwm_rs,
    f1c_meta_upgrade_bm25_f21_rs, f1c_new_gen_rs, f1c_ref_span_rs, f1c_rekey_layout_rs, f1c_write_fl_chain_rs,
    f1c_write_new_pages_rs,
};
#[cfg(feature = "testing")]
pub(crate) use crate::store::directory_exports::f1c_test_sigkill_rs;
pub(crate) use crate::store::directory_exports::{sift_dir_copy, sift_dir_version_peek};
pub use crate::store::directory_exports::{sift_dir_free, sift_store_space_exclusive, sift_wal_flush_inserted};
pub(crate) use crate::store::fl::{
    f1c_apply_free_page, f1c_extend_rs, f1c_lock_meta_rs, f1c_meta_hwm_head, f1c_take_free_rs,
};
pub use crate::store::fl::{freelist_walk_rs, try_store_free_stats};
use crate::store::host::{StoreCallback, StoreWal};
use crate::store::ops::prelude::*;
pub use crate::store::upd_run::try_dir_update;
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
pub(crate) use sift_f1_store::dirchain::SIFT_DIR_CHAINED;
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
pub(crate) fn dir_is_chained(dpage: &[u8]) -> bool {
    (sift_abi::bytes::u16_at(dpage, 6) & SIFT_DIR_CHAINED) != 0
}
#[inline]
pub(crate) fn copy_meta_into(snap: &mut CSiftDirSnapshot, mpage: &sift_abi::bytes::PageBytes, used: u32) {
    snap.meta.copy_from_slice(&mpage[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + SIFT_META_SIZE]);
    if (used as usize) < SIFT_META_SIZE {
        snap.meta[SIFT_META_BASE_SIZE..].fill(0);
    }
}
fn lock_checked_special(
    index: &sift_abi::HostRel,
    blk: u32,
    ptype: u32,
    mode: i32,
    check: impl FnOnce(&sift_abi::bytes::PageBytes, u32) -> Result<(), SiftError>,
) -> Result<i32, SiftError> {
    let (b, p) = try_read_checked_meta_or_dir(index, blk, ptype, mode)?;
    let guard = LockedBuf::new(b, p);
    check(unsafe { &*p.cast() }, buf_page_info(b).used)?;
    Ok(guard.into_raw().0)
}
pub fn try_lock_meta(index: &sift_abi::HostRel, mode: i32) -> Result<i32, SiftError> {
    lock_checked_special(index, SIFT_METAPAGE_BLKNO, META_PAGE_TYPE, mode, |p, used| {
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
}
pub(crate) fn try_lock_dir(index: &sift_abi::HostRel, mode: i32) -> Result<i32, SiftError> {
    lock_checked_special(index, SIFT_DIRECTORY_BLKNO, SIFT_PT_DIRECTORY, mode, |p, used| {
        sift_rs_f1_check_dir_payload(index, p, used)
    })
}
pub(crate) fn try_lock_dir_alone(index: &sift_abi::HostRel, mode: i32) -> Result<i32, SiftError> {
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
            sift_rs_f1_check_dir_payload(index, &*p.cast(), info.used)?;
            return Ok(guard.into_raw().0);
        }
        drop(guard);
        let mb = try_lock_meta(index, PG_BUF_SHARE as i32)?;
        UnlockReleaseBuffer(mb);
        try_lock_dir(index, mode)
    }
}
fn promote_corrupt_index(index: &sift_abi::HostRel, err: SiftError) -> SiftError {
    if let sift_host::SiftErrorKind::CorruptIndex { msg } = err.kind() {
        let det = Some(err.detail()).filter(|detail| !detail.is_empty());
        if let Err(e) = try_raise_damage_index(index, msg, det, None) {
            return e;
        }
    }
    err
}
pub(crate) fn try_dir_read(
    index: &sift_abi::HostRel,
    with_meta: bool,
    keys: Option<&sift_abi::range::SiftKeyRange>,
) -> Result<Directory, SiftError> {
    unsafe {
        let mb = LockedBuf::new(try_lock_meta(index, PG_BUF_SHARE as i32)?, ptr::null_mut());
        let db = LockedBuf::new(try_lock_dir(index, PG_BUF_SHARE as i32)?, ptr::null_mut());
        let m_info = buf_page_info(mb.buf);
        let d_info = buf_page_info(db.buf);
        let d_page = &*d_info.page.cast::<sift_abi::bytes::PageBytes>();
        let data = &d_page[SIFT_PAGE_DATA_OFFSET..];
        let dir = if !dir_is_chained(data) {
            Directory::flat(data)?
        } else {
            let version = sift_abi::bytes::u32_at(data, 0);
            let root = sift_abi::bytes::u32_at(data, 8);
            let result = match keys {
                Some(keys) => read_directory_chain(index, root, u64::from(version), Some(keys)).map(std::rc::Rc::new),
                None => load_directory_chain(index, root, u64::from(version)),
            };
            let chain = match result {
                Ok(chain) => chain,
                Err(e) => {
                    drop(db);
                    drop(mb);
                    return Err(promote_corrupt_index(index, e));
                }
            };
            Directory::from_entries(
                version,
                &chain.segs,
                &chain.blocks,
                keys.is_some() && chain.segs.len() < chain.nall as usize,
            )?
        };
        if with_meta {
            copy_meta_into(&mut *dir.0, &*m_info.page.cast(), m_info.used);
        }
        Ok(dir)
    }
}
pub(crate) struct Directory(*mut CSiftDirSnapshot);
impl Directory {
    pub(crate) fn read(rel: &sift_abi::HostRel) -> Result<Self, SiftError> {
        try_dir_read(rel, true, None)
    }
    pub(crate) fn read_segments(rel: &sift_abi::HostRel) -> Result<Self, SiftError> {
        crate::store::abi::dir_read_segs_rs(rel)
    }
    pub(crate) unsafe fn flat(data: &[u8]) -> Result<Self, SiftError> {
        let version = sift_abi::bytes::u32_at(data, 0);
        let count = usize::from(sift_abi::bytes::u16_at(data, 4));
        let entries = unsafe { crate::guard::opt_slice(data[8..].as_ptr().cast(), count) };
        Self::from_entries(version, entries, &[], false)
    }
    fn from_entries(version: u32, segs: &[CSiftSegEntry], blocks: &[u32], partial: bool) -> Result<Self, SiftError> {
        let size = size_of::<CSiftDirSnapshot>() + core::mem::size_of_val(segs);
        unsafe {
            let raw = crate::common::pg_alloc_aligned(ptr::null_mut(), size, 8, true)?.cast::<CSiftDirSnapshot>();
            let dir = Self(raw);
            (*raw).partial = partial;
            (*raw).version = version;
            (*raw).nsegs = segs.len() as i32;
            sift_pg_base::guard::copy_opt(segs.as_ptr(), raw.add(1).cast(), segs.len());
            if !blocks.is_empty() {
                let chain =
                    crate::common::pg_alloc_aligned(ptr::null_mut(), core::mem::size_of_val(blocks), 4, false)?.cast();
                sift_pg_base::guard::copy_opt(blocks.as_ptr(), chain, blocks.len());
                (*raw).chain = chain;
                (*raw).nchain = blocks.len() as i32;
            }
            Ok(dir)
        }
    }
    pub(crate) fn cached(
        meta: &[u8; SIFT_META_SIZE],
        version: u32,
        segments: &[CSiftSegEntry],
    ) -> Result<Self, SiftError> {
        let dir = Self::from_entries(version, segments, &[], false)?;
        unsafe { (*dir.0).meta = *meta };
        Ok(dir)
    }
    pub(crate) fn header(&self) -> &CSiftDirSnapshot {
        unsafe { &*self.0 }
    }
    pub(crate) fn segments(&self) -> &[CSiftSegEntry] {
        unsafe { crate::guard::opt_slice(self.0.add(1).cast(), self.header().nsegs as usize) }
    }
    pub(crate) fn chain(&self) -> &[u32] {
        let d = self.header();
        unsafe { crate::guard::opt_slice(d.chain, d.nchain as usize) }
    }
    pub(crate) fn as_ptr(&self) -> *mut CSiftDirSnapshot {
        self.0
    }
    pub(crate) fn into_raw(self) -> *mut CSiftDirSnapshot {
        core::mem::ManuallyDrop::new(self).0
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        unsafe { sift_dir_free(self.0) }
    }
}
pub fn read_full_directory(index: &sift_abi::HostRel) -> Result<*mut CSiftDirSnapshot, SiftError> {
    Directory::read(index).map(Directory::into_raw)
}
pub(crate) unsafe fn try_dir_reload(
    index: &sift_abi::HostRel,
    slot: &mut *mut CSiftDirSnapshot,
    cxt: &sift_abi::HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        let cur = *slot;
        let mut same = false;
        if !cur.is_null() {
            let mb = LockedBuf::new(try_lock_meta(index, PG_BUF_SHARE as i32)?, ptr::null_mut());
            let db = LockedBuf::new(try_lock_dir(index, PG_BUF_SHARE as i32)?, ptr::null_mut());
            let d = dir_ptr(buf_page_info(db.buf).page);
            let ver = ptr::read_unaligned(d.cast::<u32>());
            same = ver == (*cur).version;
            if same {
                let mi = buf_page_info(mb.buf);
                copy_meta_into(&mut *cur, &*mi.page.cast(), mi.used);
            }
        }
        if !same {
            let old_cx = switch_mcxt(cxt.as_ptr());
            let res = try_dir_read(index, true, None);
            switch_mcxt(old_cx);
            let fresh = res?.into_raw();
            if !(*fresh).chain.is_null() {
                sift_host_free((*fresh).chain);
            }
            (*fresh).chain = ptr::null_mut();
            (*fresh).nchain = 0;
            if !cur.is_null() {
                sift_dir_free(cur);
            }
            *slot = fresh;
        }
        Ok(())
    }
}
pub unsafe fn try_meta_update(
    index: &sift_abi::HostRel,
    fn_cb: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let mb = LockedBuf::new(try_lock_meta(index, PG_BUF_EXCL as i32)?, ptr::null_mut());
        let mut xs = try_xlog_start(index)?;
        let mp = try_xlog_register(&mut xs, mb.buf, 0)?;
        if buf_page_info(mb.buf).used < SIFT_META_SIZE as u32 {
            sift_pg_base::zero::zero_slice(meta_ptr(mp).add(SIFT_META_BASE_SIZE), SIFT_META_SIZE - SIFT_META_BASE_SIZE);
        }
        let a = match pg_leaf!(StoreCallback; p2: arg, p1: meta_ptr(mp), p0: fn_cb as *mut u8, n1: 0, n0: 10).try_run()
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
            page_set_used(page_mut(mp), SIFT_META_SIZE);
        }
        try_xlog_finish(&mut xs)
    }
}
pub(crate) fn try_inval_mapping(index: &sift_abi::HostRel) -> Result<(), SiftError> {
    unsafe { pg_leaf!(StoreWal; p0: index.as_ptr(), n0: 7, b1: true).try_call() }
}
