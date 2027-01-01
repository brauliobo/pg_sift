use core::ptr::NonNull;
pub(crate) mod prelude {
    pub(crate) use crate::c::sift_host_free;
    pub(crate) use crate::common::LockedBuf;
    pub(crate) use crate::consts::{SIFT_BLCKSZ, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD};
    pub(crate) use crate::core::freelist_profile::{FreeProfile, SPACE_EXCLUSIVE, SPACE_LIMIT};
    pub(crate) use crate::lane::live::seg_read_header_used_rs;
    pub(crate) use crate::lane::ops::segs_have_layout;
    pub(crate) use crate::store::dirchain::{load_directory_chain, read_directory_chain, sift_dir_flat_max};
    pub(crate) use crate::store::dirchain_write::write_directory_chain;
    pub(crate) use crate::store::eng::EditParts;
    pub(crate) use crate::store::freelist::CFreePlan;
    pub(crate) use crate::store::freelist_ops::{apply_free, sift_rs_f1_prepare_free};
    pub(in crate::store) use crate::store::host::PendingUpdate;
    pub(crate) use crate::store::host::{
        FIRST_DATA_BLKNO, GENERIC_XLOG_FULL_IMAGE, MAX_GENERIC_XLOG_PAGES, META_PAGE_TYPE, PG_BUF_EXCL, PG_BUF_SHARE,
        PG_ELEVEL_ERROR, PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE, SIFT_DIRECTORY_BLKNO, SIFT_METAPAGE_BLKNO,
        SIFT_PT_DATA, SIFT_PT_DIRECTORY, SIFT_PT_FREELIST, SIFT_PT_LIVE, SIFT_PT_SEGHEADER, buf_page_info, page_init,
        page_set_used, rel_info, rel_name_string,
    };
    pub(crate) use crate::store::host::{
        try_check_page, try_log_pages, try_raise_damage_index, try_raise_ereport, try_raise_store_corrupt,
        try_read_buf, try_rel_nblocks, try_xlog_edit_one, try_xlog_register,
    };
    pub(crate) use crate::store::space::CFreeStats;
    pub(crate) use crate::store::store::{sift_rs_f1_check_dir_payload, sift_rs_f1_check_meta_payload};
    pub(crate) use crate::store::types::{CSiftExtent, CSiftFreeExtent, CSiftSegEntry, ChainRef};
    pub(crate) use crate::store::upd::check_dir_result;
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
use crate::store::host::StoreWal;
use crate::store::ops::prelude::*;
pub use crate::store::upd_run::try_dir_update;
pub(crate) use sift_f1_store::wire::SIFT_META_BASE_SIZE;
pub(crate) use sift_pg_base::abi::engine::SIFT_META_SIZE;
use sift_pg_base::pg_leaf;
pub(crate) const SIFT_META_FORMAT_SIZE: usize = 8;
pub(crate) const SIFT_META_OFF_MAGIC: usize = 0;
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
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDirChange {
    pub fn_cb: Option<
        unsafe extern "C" fn(
            *mut sift_abi::handles::SiftMetaPageData,
            *mut sift_abi::handles::SiftDirectoryData,
            *mut c_void,
            *mut c_void,
        ),
    >,
    pub arg: Option<NonNull<c_void>>,
    pub release: Option<NonNull<CSiftExtent>>,
    pub nrelease: c_int,
    pub extra: i32,
    pub immediate: bool,
    pub _pad0: [u8; 3],
    pub nadd: c_int,
    pub chain_below: u32,
    pub chain_below_mode: u32,
    pub chain_deferred: Option<NonNull<bool>>,
}
const _: () = assert!(size_of::<CSiftDirChange>() == 56);
impl CSiftDirChange {
    pub(super) unsafe fn released(&self) -> &[CSiftExtent] {
        unsafe {
            crate::guard::opt_slice(self.release.map_or(ptr::null(), |p| p.as_ptr()), self.nrelease.max(0) as usize)
        }
    }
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
pub(crate) fn meta_extended(meta: &[u8]) -> bool {
    meta[SIFT_META_BASE_SIZE..].iter().any(|&b| b != 0)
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
) -> Result<LockedBuf, SiftError> {
    let guard = try_read_buf(index, blk, 1, mode as u32)?;
    let b = guard.buf;
    try_check_page(index, b, ptype, 0)?;
    check(guard.bytes(), buf_page_info(b).used)?;
    Ok(guard)
}
pub(crate) fn try_lock_meta(index: &sift_abi::HostRel, mode: i32) -> Result<LockedBuf, SiftError> {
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
pub(crate) fn try_lock_dir(index: &sift_abi::HostRel, mode: i32) -> Result<LockedBuf, SiftError> {
    lock_checked_special(index, SIFT_DIRECTORY_BLKNO, SIFT_PT_DIRECTORY, mode, |p, used| {
        sift_rs_f1_check_dir_payload(index, p, used)
    })
}
pub(crate) fn try_lock_dir_alone(index: &sift_abi::HostRel, mode: i32) -> Result<LockedBuf, SiftError> {
    if try_rel_nblocks(index)? <= SIFT_DIRECTORY_BLKNO {
        drop(try_lock_meta(index, PG_BUF_SHARE as i32)?);
    }
    let guard = try_read_buf(index, SIFT_DIRECTORY_BLKNO, 1, mode as u32)?;
    let b = guard.buf;
    let info = buf_page_info(b);
    let page = guard.bytes();
    if info.layout_ok && u32::from(sift_page::page::SiftPageOpaque::decode(page).page_type) == SIFT_PT_DIRECTORY {
        try_check_page(index, b, SIFT_PT_DIRECTORY, 0)?;
        sift_rs_f1_check_dir_payload(index, page, info.used)?;
        return Ok(guard);
    }
    drop(guard);
    drop(try_lock_meta(index, PG_BUF_SHARE as i32)?);
    try_lock_dir(index, mode)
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
    let mb = try_lock_meta(index, PG_BUF_SHARE as i32)?;
    let db = try_lock_dir(index, PG_BUF_SHARE as i32)?;
    let data = &db.bytes()[SIFT_PAGE_DATA_OFFSET..];
    let mut dir = if !dir_is_chained(data) {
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
        dir.copy_meta(&mb);
    }
    Ok(dir)
}
#[repr(transparent)]
#[derive(Debug)]
pub struct Directory(pub(crate) NonNull<CSiftDirSnapshot>);
impl Directory {
    fn copy_meta(&mut self, mb: &LockedBuf) {
        // SAFETY: this directory owns its snapshot and the guard pins the metadata page.
        unsafe { copy_meta_into(self.0.as_mut(), mb.bytes(), buf_page_info(mb.buf).used) };
    }
    pub fn read(rel: &sift_abi::HostRel) -> Result<Self, SiftError> {
        try_dir_read(rel, true, None)
    }
    pub(crate) fn read_segments(rel: &sift_abi::HostRel) -> Result<Self, SiftError> {
        crate::store::abi::dir_read_segs_rs(rel)
    }
    pub(super) fn flat_entries(data: &[u8]) -> Result<&[CSiftSegEntry], SiftError> {
        let count = usize::from(sift_abi::bytes::u16_at(data, 4));
        // SAFETY: every bit pattern is valid for the integer fields of a segment entry.
        let (prefix, entries, _) = unsafe { data[8..].align_to::<CSiftSegEntry>() };
        if !prefix.is_empty() || count > entries.len() {
            return Err(SiftError::corrupt_index("sift: invalid flat directory layout"));
        }
        Ok(&entries[..count])
    }
    pub(crate) fn flat(data: &[u8]) -> Result<Self, SiftError> {
        Self::from_entries(sift_abi::bytes::u32_at(data, 0), Self::flat_entries(data)?, &[], false)
    }
    fn from_entries(version: u32, segs: &[CSiftSegEntry], blocks: &[u32], partial: bool) -> Result<Self, SiftError> {
        let size = size_of::<CSiftDirSnapshot>() + core::mem::size_of_val(segs);
        unsafe {
            let raw = crate::common::pg_alloc_aligned(None, size, 8, true)?.as_mut_ptr().cast::<CSiftDirSnapshot>();
            let dir = Self(NonNull::new_unchecked(raw));
            (*raw).partial = partial;
            (*raw).version = version;
            (*raw).nsegs = segs.len() as i32;
            sift_pg_base::guard::copy_opt(segs.as_ptr(), raw.add(1).cast(), segs.len());
            if !blocks.is_empty() {
                let chain = crate::common::pg_alloc_aligned(None, core::mem::size_of_val(blocks), 4, false)?
                    .as_mut_ptr()
                    .cast();
                sift_pg_base::guard::copy_opt(blocks.as_ptr(), chain, blocks.len());
                (*raw).chain = chain;
                (*raw).nchain = blocks.len() as i32;
            }
            Ok(dir)
        }
    }
    pub(crate) fn from_segments(
        partial: bool,
        meta: &[u8; SIFT_META_SIZE],
        version: u32,
        segments: &[CSiftSegEntry],
    ) -> Result<Self, SiftError> {
        let mut dir = Self::from_entries(version, segments, &[], partial)?;
        unsafe { dir.0.as_mut().meta = *meta };
        Ok(dir)
    }
    pub(crate) fn header_mut(&mut self) -> &mut CSiftDirSnapshot {
        unsafe { self.0.as_mut() }
    }
    pub fn header(&self) -> &CSiftDirSnapshot {
        unsafe { self.0.as_ref() }
    }
    pub fn segments(&self) -> &[CSiftSegEntry] {
        unsafe { self.header().segs_slice() }
    }
    pub(crate) fn retain_family(&mut self, scope: bool) {
        let n = self.segments().len();
        unsafe {
            let entries = crate::guard::opt_slice_mut::<CSiftSegEntry>(self.0.as_ptr().add(1).cast(), n);
            self.0.as_mut().nsegs = sift_pg_base::guard::retain_prefix(entries, |e| {
                (e.flags & crate::abi::bm::SIFT_SEG_SCOPE != 0) == scope
            }) as i32;
        }
    }
    pub(crate) fn copy_segments(&self) -> Result<Self, SiftError> {
        let h = self.header();
        Self::from_segments(h.partial, &h.meta, h.version, self.segments())
    }
    pub(crate) fn columns(&self) -> &[crate::bm25::SiftSegEntry] {
        unsafe { column_entries(self.header()) }
    }
    pub(crate) fn chain(&self) -> &[u32] {
        let d = self.header();
        unsafe { crate::guard::opt_slice(d.chain, d.nchain as usize) }
    }
}
pub(crate) unsafe fn column_entries(snapshot: &CSiftDirSnapshot) -> &[crate::bm25::SiftSegEntry] {
    unsafe { crate::guard::opt_slice(snapshot.segs_ptr().cast(), snapshot.nsegs.max(0) as usize) }
}
impl Drop for Directory {
    fn drop(&mut self) {
        unsafe { sift_dir_free(self.0.as_ptr()) }
    }
}
pub(crate) fn try_dir_reload(
    index: &sift_abi::HostRel,
    slot: &mut Option<Directory>,
    cxt: &sift_abi::HostMemCtx,
) -> Result<(), SiftError> {
    if let Some(slot) = slot {
        let mb = try_lock_meta(index, PG_BUF_SHARE as i32)?;
        let db = try_lock_dir(index, PG_BUF_SHARE as i32)?;
        let ver = sift_abi::bytes::u32_at(db.bytes(), SIFT_PAGE_DATA_OFFSET);
        if ver == slot.header().version {
            slot.copy_meta(&mb);
            return Ok(());
        }
    }
    let guard = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cxt.as_ptr()) };
    let mut fresh = Directory::read(index)?;
    drop(guard);
    unsafe {
        let header = fresh.0.as_mut();
        if !header.chain.is_null() {
            sift_host_free(header.chain);
            header.chain = ptr::null_mut();
        }
        header.nchain = 0;
    }
    *slot = Some(fresh);
    Ok(())
}
pub fn try_meta_update(
    index: &sift_abi::HostRel,
    change: impl FnOnce(&mut crate::store::types::CSiftF1MetaPage) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let mb = try_lock_meta(index, PG_BUF_EXCL as i32)?;
    let mut update = PendingUpdate::start(index)?;
    let page = try_xlog_register(&mut update.wal, mb.buf, 0)?;
    let bytes = &mut page[SIFT_PAGE_DATA_OFFSET..][..SIFT_META_SIZE];
    if buf_page_info(mb.buf).used < SIFT_META_SIZE as u32 {
        bytes[SIFT_META_BASE_SIZE..].fill(0);
    }
    if !change(unsafe { &mut *bytes.as_mut_ptr().cast() })? {
        return Ok(false);
    }
    if meta_extended(bytes) {
        page_set_used(page, SIFT_META_SIZE);
    }
    update.finish()?;
    Ok(true)
}
pub(crate) fn try_inval_mapping(index: &sift_abi::HostRel) -> Result<(), SiftError> {
    unsafe { pg_leaf!(StoreWal; p0: index.as_ptr(), n0: 7, b1: true).try_call() }
}
