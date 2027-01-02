//! Shared C-ABI structs and thin PG leaf imports for `f2_journal_ffi`.
use crate::f2::manifest::edit::{Lock, PgBuf, PgXlog};
use crate::f2::manifest::page::Page;
use crate::f2::storage::abi::base::CRelFileLocator;
pub(super) use crate::f2::storage::root::journal::host::JrnlShmView;
pub use crate::f2::storage::root::journal::host::{
    sift_f2s3_jrnl_check_drop_nn_try, sift_f2s3_jrnl_consumer_key_try, sift_f2s3_jrnl_discover_specs_try,
    sift_f2s3_jrnl_sole_unique_cands_try,
};
use core::ffi::{CStr, c_char, c_int};
pub use sift_abi::format::SIFT_F2_FMT_2_1;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::journal::SiftKeyJrnlHeader;
use sift_f2_wire::page::{PageWriter, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_sys::pg::HeapTupleData;
pub const SIFT_KJ_SLOTS: usize = 16;
pub use sift_f2_wire::root_journal_prims_abi_types::{
    CJrnlColRelCache, CJrnlSnapInfo, CJrnlXactInfo, JOURNAL_AGED, JOURNAL_INCOMPLETE, JOURNAL_LINEAGE,
    JOURNAL_SNAPSHOT, JOURNAL_TRIMMED, SIFT_JID_AMBIGUOUS, SIFT_JID_CONFLICT, SIFT_JID_NONE, SIFT_JID_NOT_INTEGER,
    SIFT_JID_OK, SIFT_KJ_ACT_DELETE, SIFT_KJ_ACT_INSERT, SIFT_KJ_ACT_UPDATE, SIFT_KJ_ADD, SIFT_KJ_AGE_MAX, SIFT_KJ_CHG,
    SIFT_KJ_DOM_ENTITY, SIFT_KJ_DOM_MAPPING, SIFT_KJ_DOM_UNKEYED, SIFT_KJ_FL_AFTER, SIFT_KJ_FL_BEFORE,
    SIFT_KJ_FL_COMPLETE, SIFT_KJ_HDR_EMPTY, SIFT_KJ_INS, SIFT_KJ_MAP, SIFT_KJ_MAP_COV,
};
pub const SIFT_KJ_VERSION_LEGACY: u16 = 1;
pub const SIFT_KJ_VERSION_V2: u16 = 2;
pub use crate::abi::consts::SIFT_CONN_OVERFLOW;
pub use crate::abi::consts::{SIFT_CONN_NO_JOURNAL, SIFT_CONN_OK};
pub use crate::f2::consts::SIFT_KJ_MULTI_SPEC;
pub use sift_pg_col::scope::journal::{SiftConnKeysC as CConnKeys, SiftConnStampC as CConnStamp};
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CJournalDirty {
    pub ok: bool,
    pub unchanged: bool,
    pub has_unkeyed_add: bool,
    pub map_exact: bool,
    pub keys: CConnKeys,
    pub map_hashes: CConnKeys,
}
pub use sift_pg_col::host::types::CJournalIdentity;
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CJrnlRelMeta {
    pub relid: u32,
    pub locator: CRelFileLocator,
    pub nblocks: u32,
    pub quarantined: bool,
    pub skip_write: bool,
    pub track_on: bool,
    pub after_trig_pending: bool,
    pub minor: u16,
}
pub(crate) use crate::f2::storage::part::vis::xid_is_normal;
pub(crate) use sift_abi::xid::xid_precedes;
#[inline]
pub const fn kj_hdr_key_att(flags: u32) -> i16 {
    ((flags >> 16) & 0x7FFF) as i16
}
#[inline]
pub const fn kj_hdr_key_flags(att: i16) -> u32 {
    if att > 0 { ((att as u32) & 0x7FFF) << 16 } else { 0 }
}
#[inline]
pub const fn journal_attr_bit(att: i16) -> u64 {
    if att > 0 && att <= 64 { 1u64 << ((att - 1) as u32) } else { u64::MAX }
}
#[inline]
pub const fn age_horizon_from(next_xid: u32) -> u32 {
    let h = next_xid.wrapping_sub(SIFT_KJ_AGE_MAX);
    if xid_is_normal(h) { h } else { u32::MAX }
}
pub fn rel_or_att_name(rel: &HostRel, att: i16) -> Result<String, SiftError> {
    let mut buf = [0u8; 128];
    // SAFETY: `rel` is a valid open relation and `buf` has capacity `buf.len()`.
    unsafe {
        sift_jrnl_attname(rel.as_ptr(), att, buf.as_mut_ptr().cast(), buf.len());
        // SAFETY: NUL-terminated by `strlcpy`.
        Ok(CStr::from_ptr(buf.as_ptr().cast::<c_char>()).to_string_lossy().into_owned())
    }
}
#[inline]
pub(crate) fn jrnl_visit(tag: c_int, count: u32) {
    // SAFETY: increments a testing-only telemetry counter; takes no pointers and cannot raise.
    unsafe { sift_f2s3_jrnl_visit(tag, count) };
}
#[inline]
pub(crate) fn jrnl_xid_info(need_cur: bool, need_top: bool, need_latest: bool) -> Result<CJrnlXactInfo, SiftError> {
    let mut info = CJrnlXactInfo::default();
    unsafe { sift_pg_base::host_result!(sift_f2s3_jrnl_xid_info_try(need_cur, need_top, need_latest, &mut info)) }?;
    Ok(info)
}
#[inline]
pub(crate) fn jrnl_heap_meta(heap: &HostRel) -> Result<CJrnlRelMeta, SiftError> {
    let mut meta = CJrnlRelMeta::default();
    unsafe {
        sift_pg_base::host_result!(sift_f2s3_jrnl_rel_meta_try(heap.as_ptr(), core::ptr::null_mut(), false, &mut meta))
    }?;
    Ok(meta)
}
#[inline]
pub(crate) fn jrnl_index_meta(index: &HostRel, need_minor: bool) -> Result<CJrnlRelMeta, SiftError> {
    let mut meta = CJrnlRelMeta::default();
    unsafe {
        sift_pg_base::host_result!(sift_f2s3_jrnl_rel_meta_try(
            core::ptr::null_mut(),
            index.as_ptr(),
            need_minor,
            &mut meta
        ))
    }?;
    Ok(meta)
}
#[inline]
pub(crate) fn jrnl_pair_meta(heap: &HostRel, index: &HostRel) -> Result<CJrnlRelMeta, SiftError> {
    let mut meta = CJrnlRelMeta::default();
    unsafe {
        sift_pg_base::host_result!(sift_f2s3_jrnl_rel_meta_try(heap.as_ptr(), index.as_ptr(), false, &mut meta))
    }?;
    Ok(meta)
}
#[inline]
pub(crate) fn jrnl_col_rel_get(index: &HostRel, built_only: bool) -> Result<(bool, CJrnlColRelCache), SiftError> {
    let (mut has, mut rc) = (false, CJrnlColRelCache::default());
    unsafe {
        sift_pg_base::host_result!(sift_f2s3_jrnl_col_rel_get_try(index.as_ptr(), built_only, &mut has, &mut rc))
    }?;
    Ok((has, rc))
}
#[inline]
pub(crate) fn jrnl_cache_key(index: &HostRel, lineage: u64, att: i16) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_jrnl_cache_key(index.as_ptr(), lineage, att)) }
}
#[inline]
pub(crate) fn jrnl_forget_key(index: &HostRel) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_jrnl_forget_key(index.as_ptr())) }
}
#[inline]
pub(crate) fn jrnl_reset_hint(index: &HostRel, lineage: u64) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_jrnl_reset_hint(index.as_ptr(), lineage)) }
}
#[inline]
pub(crate) fn jrnl_set_full_mask(index: &HostRel, mask: u16) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_jrnl_set_full_mask(index.as_ptr(), mask)) }
}
#[inline]
pub(crate) fn jrnl_xact_hook() -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_f2s3_jrnl_xact_hook_try()) }
}
#[inline]
pub(crate) fn jrnl_memo_begin(map_specs: bool) -> Result<u64, SiftError> {
    let mut gen_val = 0u64;
    unsafe { sift_pg_base::host_result!(sift_jrnl_memo_begin(map_specs, &mut gen_val)) }?;
    Ok(gen_val)
}
#[inline]
pub(crate) fn jrnl_memo_valid(map_specs: bool, generation: u64) -> bool {
    unsafe { sift_jrnl_memo_valid(map_specs, generation) }
}
#[inline]
pub(crate) fn jrnl_hear_deaf(heap: &HostRel, index: &HostRel) -> Result<bool, SiftError> {
    let mut deaf = true;
    unsafe {
        sift_pg_base::host_result!(sift_f2s3_jrnl_hear_check_try(
            heap.as_ptr(),
            index.as_ptr(),
            &mut deaf,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        ))
    }?;
    Ok(deaf)
}
#[inline]
pub(crate) fn jrnl_hear_witnesses(heap: &HostRel, index: &HostRel) -> Result<([bool; 2], [u32; 2]), SiftError> {
    let mut ok = [false; 2];
    let mut witness = [0u32; 2];
    unsafe {
        sift_pg_base::host_result!(sift_f2s3_jrnl_hear_check_try(
            heap.as_ptr(),
            index.as_ptr(),
            core::ptr::null_mut(),
            ok.as_mut_ptr(),
            witness.as_mut_ptr(),
            core::ptr::null_mut(),
        ))
    }?;
    Ok((ok, witness))
}
#[inline]
pub(crate) fn jrnl_hear_swap_witness(heap: &HostRel, index: &HostRel) -> Result<([u32; 2], bool), SiftError> {
    let mut witness = [0u32; 2];
    let mut swap_ok = false;
    unsafe {
        sift_pg_base::host_result!(sift_f2s3_jrnl_hear_check_try(
            heap.as_ptr(),
            index.as_ptr(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            witness.as_mut_ptr(),
            &mut swap_ok,
        ))
    }?;
    Ok((witness, swap_ok))
}
#[inline]
pub(crate) fn jrnl_send_inval(index: &HostRel, shared: bool) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_f2s3_jrnl_send_inval_try(index.as_ptr(), shared)) }
}
#[inline]
pub(crate) fn jrnl_changed_attrs(heap: &HostRel, old: &HeapTupleData, repl: &HeapTupleData) -> Result<u64, SiftError> {
    let (mut old_head, mut new_head) = (*old, *repl);
    let mut attrs = u64::MAX;
    unsafe {
        sift_pg_base::host_result!(sift_f2s3_jrnl_changed_attrs_try(
            heap.as_ptr(),
            &raw mut old_head,
            &raw mut new_head,
            &mut attrs,
        ))
    }?;
    Ok(attrs)
}
#[inline]
pub(crate) fn jrnl_strong_rand_u64() -> Result<u64, SiftError> {
    let mut val = 0u64;
    unsafe { sift_pg_base::host_result!(sift_f2s3_jrnl_strong_rand_u64_try(&mut val)) }?;
    Ok(val)
}
pub(crate) struct JournalShareLock<'a> {
    index: &'a HostRel,
}
impl<'a> JournalShareLock<'a> {
    pub(crate) fn try_acquire(index: &'a HostRel) -> Result<Option<Self>, SiftError> {
        let mut got = false;
        unsafe { sift_pg_base::host_result!(sift_jrnl_lock(index.as_ptr(), &mut got)) }?;
        Ok(got.then_some(Self { index }))
    }
}
impl Drop for JournalShareLock<'_> {
    fn drop(&mut self) {
        unsafe {
            sift_pg_base::pg::externs::UnlockRelation(self.index.as_ptr(), sift_pg_base::abi::consts::SHARE_LOCK);
        }
    }
}
pub(crate) use crate::f2::storage::root::journal::host::jrnl_test_add_rs as sift_f2s3_jrnl_test_add;
fn jrnl_slot_valid(page: &[u8; sift_f2_wire::page::BLCKSZ], used: usize) -> bool {
    use sift_f2_manifest::journal::{
        SIFT_KJ_CLEAN, SIFT_KJ_EDIT_SIZE, SIFT_KJ_PAGE_HDR_SIZE, SIFT_KJ_REC_SIZE, SIFT_KJ_SUMMARY,
        SIFT_KJ_SUMMARY_SIZE, SIFT_KJ_VER_MASK, SIFT_KJ_VERSION_LEGACY, SIFT_KJ_VERSION_V2, SiftKeyJrnlPageHdr,
    };
    let payload = &page[sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET..];
    let jp = unsafe { payload.as_ptr().cast::<SiftKeyJrnlPageHdr>().read_unaligned() };
    let ver = jp.version & SIFT_KJ_VER_MASK;
    let has = (jp.version & SIFT_KJ_SUMMARY) != 0;
    let rsz = if ver == SIFT_KJ_VERSION_V2 { SIFT_KJ_EDIT_SIZE } else { SIFT_KJ_REC_SIZE };
    let end = SIFT_KJ_PAGE_HDR_SIZE + (jp.nrec as usize) * rsz + if has { SIFT_KJ_SUMMARY_SIZE } else { 0 };
    (ver == SIFT_KJ_VERSION_LEGACY || ver == SIFT_KJ_VERSION_V2)
        && end <= sift_abi::format::SIFT_PAGE_PAYLOAD
        && end == used
        && (has || (jp.version & SIFT_KJ_CLEAN) == 0)
}
/// Reads, locks and checks a page of the key journal.
pub(super) fn lock_journal_page(index: &HostRel, blk: u32, lock: Lock) -> Result<PgBuf, SiftError> {
    use crate::f2::manifest::pg_io::sift_f2_pg_page_expect_try;
    use sift_f2_manifest::journal::{
        SIFT_KJ_HEADER_SIZE, SIFT_KJ_MAGIC, SIFT_KJ_SLOTS as KJ_SLOTS, SIFT_KJ_VER_MASK, SIFT_KJ_VERSION_LEGACY,
        SIFT_KJ_VERSION_V2,
    };
    use sift_f2_wire::page::{PageReader, SiftPageType};
    let buf = PgBuf::read(index, blk, lock)?;
    let page = buf.page();
    // SAFETY: the relation is open and the page locked.
    sift_f2_pg_page_expect_try(index, page, blk, SiftPageType::KeyJrnl as u16, 1, 0)?;
    let (pv, h) = (PageReader::open(page)?, page.journal());
    let ver = h.version & SIFT_KJ_VER_MASK;
    if h.magic != SIFT_KJ_MAGIC || (ver != SIFT_KJ_VERSION_LEGACY && ver != SIFT_KJ_VERSION_V2) || !pv.sum_ok() {
        return Err(SiftError::corrupt_index(format!("Block {blk}: the key journal page is damaged.")));
    }
    let used = pv.payload().len();
    if !((h.nslots as usize) == KJ_SLOTS && used == SIFT_KJ_HEADER_SIZE) && !jrnl_slot_valid(page, used) {
        return Err(SiftError::corrupt_index(format!("Block {blk}: invalid key journal slot length.")));
    }
    Ok(buf)
}
#[inline]
const fn later_xid(a: u32, b: u32) -> u32 {
    if !xid_is_normal(a) {
        b
    } else if !xid_is_normal(b) {
        a
    } else if xid_precedes(a, b) {
        b
    } else {
        a
    }
}
/// Changes the first `used` payload bytes of the page in one WAL record, and releases it.
fn write_journal_page(
    index: &HostRel,
    buf: PgBuf,
    used: usize,
    change: impl FnOnce(&mut Page),
) -> Result<(), SiftError> {
    let mut x = PgXlog::start(index)?;
    let slot = x.register(buf)?;
    let page = x.page_mut(slot);
    change(page);
    let mut pw = PageWriter::from_existing(page)?;
    pw.set_used(used)?;
    let _ = pw.seal();
    x.finish()
}
/// Call it while the page is still locked, so that no reader brings the old copy back.
fn forget_shared_copy(index: &HostRel) {
    JrnlShmView::invalidate(&index.locator());
}
/// Stores `payload` on the page of a slot, and releases it.
pub(super) fn store_slot_page(index: &HostRel, buf: PgBuf, payload: &[u8]) -> Result<(), SiftError> {
    write_journal_page(index, buf, payload.len(), |page| {
        page[SIFT_PAGE_DATA_OFFSET..][..payload.len()].copy_from_slice(payload);
        forget_shared_copy(index);
    })
}
pub fn sift_f2s3_jrnl_create_pages_try(index: &HostRel, h: &mut SiftKeyJrnlHeader) -> Result<(), SiftError> {
    use crate::f2::manifest::fsm::rt_release::{alloc_meta_page_top, release_unpublished_quiet, single_blocks};
    use crate::f2::manifest::journal_pack::sift_f2_journal_init_page;
    use crate::f2::manifest::pg_io::sift_f2_pg_newlog_write;
    use sift_f2_wire::caps::{SIFT_F2_FMT_2_3, SIFT_F23_LOOKUP_JOURNAL_V2};
    use sift_f2_wire::page::BLCKSZ;
    let mut pages = [0u32; 1 + SIFT_KJ_SLOTS];
    let mut nalloc = 0;
    let mut published = false;
    let res: Result<(), SiftError> = (|| {
        for p in &mut pages {
            *p = alloc_meta_page_top(index)?;
            nalloc += 1;
        }
        (*h).slot_blk.copy_from_slice(&pages[1..]);
        let mut imgs = vec![0u8; pages.len() * BLCKSZ];
        for (i, page) in imgs.as_chunks_mut::<BLCKSZ>().0.iter_mut().enumerate() {
            sift_f2_journal_init_page(page, &*h, i == 0);
        }
        sift_f2_pg_newlog_write(index, &pages, &imgs)?;
        let mut x = PgXlog::start(index)?;
        let meta = x.register(PgBuf::lock_meta(index, Lock::Exclusive)?)?;
        x.page_mut(meta).edit_index_meta(|m| {
            m.jrnl_blk = pages[0];
            if h.version == SIFT_KJ_VERSION_V2 {
                m.common.format_minor = m.common.format_minor.max(SIFT_F2_FMT_2_3);
                m.common.compat_flags |= SIFT_F23_LOOKUP_JOURNAL_V2;
            }
        });
        #[cfg(feature = "testing")]
        // SAFETY: the test gate takes nothing.
        unsafe {
            sift_pg_base::host_result!(sift_jrnl_test_make())?;
        }
        x.finish()?;
        published = true;
        Ok(())
    })();
    if !published && nalloc > 0 {
        release_unpublished_quiet(index, &mut single_blocks(&pages[..nalloc]));
    }
    res
}
fn jrnl_meta_blk(index: &HostRel) -> Result<u32, SiftError> {
    let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(index)?;
    Ok(m.jrnl_blk)
}
pub fn write_journal_header(index: &HostRel, h: &SiftKeyJrnlHeader, is_v2: bool) -> Result<(), SiftError> {
    let buf = lock_journal_page(index, jrnl_meta_blk(index)?, Lock::Exclusive)?;
    write_journal_page(index, buf, size_of::<SiftKeyJrnlHeader>(), |page| *page.journal_mut() = *h)?;
    if is_v2 {
        // SAFETY: the relation is open.
        crate::f2::storage::root::rel::prims::sift_f2s3_meta_upgrade_apply_try(
            index,
            sift_f2_wire::caps::SIFT_F2_FMT_2_3,
            sift_f2_wire::caps::SIFT_F23_LOOKUP_JOURNAL_V2,
        )?;
    }
    Ok(())
}
fn edit_journal_header(index: &HostRel, edit: impl FnOnce(&mut SiftKeyJrnlHeader) -> bool) -> Result<(), SiftError> {
    let buf = lock_journal_page(index, jrnl_meta_blk(index)?, Lock::Exclusive)?;
    let mut h = *buf.page().journal();
    if edit(&mut h) {
        write_journal_page(index, buf, size_of::<SiftKeyJrnlHeader>(), |page| {
            *page.journal_mut() = h;
            forget_shared_copy(index);
        })?;
    }
    Ok(())
}
pub fn sift_f2s3_jrnl_raise_trim_try(index: &HostRel, trim: u32) -> Result<(), SiftError> {
    edit_journal_header(index, |hdr| {
        if xid_is_normal(trim) {
            hdr.trim = later_xid(hdr.trim, trim);
        } else {
            hdr.flags &= !SIFT_KJ_HDR_EMPTY;
        }
        true
    })
}
pub fn sift_f2s3_jrnl_restore_empty_try(
    index: &HostRel,
    lineage: u64,
    max_trim: u32,
    restored_out: &mut bool,
) -> Result<(), SiftError> {
    *restored_out = false;
    let mut changed = false;
    edit_journal_header(index, |hdr| {
        if hdr.lineage == lineage && (hdr.flags & SIFT_KJ_HDR_EMPTY) == 0 {
            hdr.trim = later_xid(hdr.trim, max_trim);
            hdr.flags |= SIFT_KJ_HDR_EMPTY;
            changed = true;
            true
        } else {
            false
        }
    })?;
    if changed {
        *restored_out = true;
    }
    Ok(())
}
pub fn sift_f2s3_jrnl_peek_pages_try(
    index: &HostRel,
    blk: u32,
    page_out: &mut [u8; sift_f2_wire::page::BLCKSZ],
) -> Result<(), SiftError> {
    let page = PgBuf::read(index, blk, Lock::Share)?;
    page_out.copy_from_slice(&**page.page());
    Ok(())
}
unsafe extern "C" {
    pub fn sift_f2s3_jrnl_visit(tag: c_int, count: u32);
    #[cfg(feature = "testing")]
    fn sift_jrnl_test_make(err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_jrnl_memo_valid(map_specs: bool, generation: u64) -> bool;
    pub(crate) fn sift_jrnl_attname(rel: *mut HostRel, att: i16, buf: *mut c_char, cap: usize);
}
sift_pg_base::pg_status! {
    pub fn sift_f2s3_jrnl_xid_info_try(need_cur: bool, need_top: bool, need_latest: bool, out: *mut CJrnlXactInfo);
    pub fn sift_f2s3_jrnl_rel_meta_try(heap: *mut HostRel, index: *mut HostRel, need_minor: bool, out: *mut CJrnlRelMeta);
    pub fn sift_f2s3_jrnl_col_rel_get_try(index: *mut HostRel, built_only: bool, has_out: *mut bool, out: *mut CJrnlColRelCache);
    pub(crate) fn sift_jrnl_cache_key(index: *mut HostRel, lineage: u64, att: i16);
    pub(crate) fn sift_jrnl_forget_key(index: *mut HostRel);
    pub(crate) fn sift_jrnl_reset_hint(index: *mut HostRel, lineage: u64);
    pub(crate) fn sift_jrnl_set_full_mask(index: *mut HostRel, mask: u16);
    pub fn sift_f2s3_jrnl_xact_hook_try();
    pub(crate) fn sift_jrnl_index_close(index: *mut HostRel, queue_derived: bool);
    pub(crate) fn sift_jrnl_lock(index: *mut HostRel, got: *mut bool);
    pub(crate) fn sift_jrnl_memo_begin(map_specs: bool, generation: *mut u64);
    pub fn sift_f2s3_jrnl_hear_check_try(heap: *mut HostRel, index: *mut HostRel, deaf_out: *mut bool, ok: *mut bool, witness: *mut u32, swap_ok_out: *mut bool);
    pub fn sift_f2s3_jrnl_send_inval_try(index: *mut HostRel, shared: bool);
    pub fn sift_f2s3_jrnl_changed_attrs_try(heap: *mut HostRel, old: *mut HeapTupleData, repl: *mut HeapTupleData, out: *mut u64);
    pub fn sift_f2s3_jrnl_strong_rand_u64_try(out: *mut u64);
}
#[inline]
pub fn sift_f2s3_jrnl_snap_info_try(snap: &sift_abi::HostSnap, baseline_xid: u32) -> Result<CJrnlSnapInfo, SiftError> {
    let layout = sift_pg_base::sys::pg_layout();
    unsafe {
        sift_pg_base::pg::pg_try_call(|| CJrnlSnapInfo {
            xmin: sift_pg_base::sys::pg_snap_xmin(snap.as_ptr().cast()),
            is_mvcc: snap.as_ptr().byte_add(layout.snap_type).cast::<i32>().read_unaligned() == layout.snapshot_mvcc,
            baseline_in_snap: baseline_xid >= 3
                && (sift_pg_sys::pg::TransactionIdIsCurrentTransactionId(baseline_xid)
                    || sift_pg_base::pg::externs::XidInMVCCSnapshot(baseline_xid, snap.as_ptr())),
        })
    }
}
#[inline]
pub(super) fn with_journal_index(
    oid: u32,
    write: impl FnOnce(&HostRel) -> Result<(), SiftError>,
) -> Result<bool, SiftError> {
    unsafe {
        let raw = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::server::try_index_open(oid, sift_pg_base::abi::consts::ROW_EXCLUSIVE_LOCK)
        })?;
        let Some(index) = raw.as_ref() else { return Ok(false) };
        let result = write(index);
        let mut eb = sift_abi::SiftErrBuf::default();
        let status = sift_jrnl_index_close(raw, result.is_ok(), &mut eb);
        result?;
        sift_pg_base::pg::error::check_status(status, &eb)?;
        Ok(true)
    }
}
