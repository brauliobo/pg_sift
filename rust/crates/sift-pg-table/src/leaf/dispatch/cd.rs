use crate::leaf::dispatch::*;
use sift_abi::HostSlot;
use sift_f2_wire::page::{PgPageHeader, SiftPageOpaque, page_layout_ok, page_sum_ok, page_used};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::executor::Slot;

pub use sift_table_f2::leaf_dispatch_cd_wire_types::{CdAttrFlags, CdPageInfo, CdPageOpaqueLsn};

#[derive(Debug, Default, Clone, Copy)]
pub struct CdEnvIo {
    pub work_mem: u64,
    pub xact_compl: u64,
    pub xlog_pages: u64,
    pub nest: u32,
    pub holdoff: u32,
    pub serializable: bool,
    pub xmin: i64,
    pub subxid: u32,
    pub max_pages: i64,
}

#[inline]
pub fn cd_env_io() -> Result<CdEnvIo, SiftError> {
    let env = crate::f2::pg::cd_env()?;
    Ok(CdEnvIo {
        work_mem: sift_r3_host_guc_work_mem() as u64,
        xact_compl: env.compl,
        xlog_pages: env.pages,
        nest: env.nest,
        holdoff: env.holdoff,
        serializable: env.serial,
        xmin: env.xmin,
        subxid: sift_pg_base::pg::xact::current_subxact(),
        max_pages: crate::c::limit_of(c"col_delta_max_pages", 16),
    })
}

#[inline]
pub fn cd_visit_id(id: u32) {
    let _ = crate::f2::pg::cd_visit(id);
}

#[derive(Debug)]
pub enum CdError<'a> {
    Corrupt(&'a HostRel),
    Damage,
    Invariant,
    Retry(&'a HostRel),
    Missing,
    DiskFull,
}

impl CdError<'_> {
    fn args(self) -> (u32, *mut HostRel) {
        match self {
            CdError::Corrupt(rel) => (0, rel.as_ptr()),
            CdError::Damage => (1, ptr::null_mut()),
            CdError::Invariant => (2, ptr::null_mut()),
            CdError::Retry(rel) => (3, rel.as_ptr()),
            CdError::Missing => (4, ptr::null_mut()),
            CdError::DiskFull => (5, ptr::null_mut()),
        }
    }

    pub fn raise(self, msg: impl AsRef<core::ffi::CStr>) -> ! {
        let (kind, rel) = self.args();
        let err = crate::f2::pg::cd_error(rel, kind, msg.as_ref().as_ptr())
            .err()
            .unwrap_or_else(|| sift_host::SiftError::invariant(msg.as_ref().to_string_lossy().into_owned()));
        drop(msg);
        let mut eb = sift_abi::SiftErrBuf::zero();
        let status = err.status();
        err.write_text_to_buf(&mut eb);
        unsafe { sift_pg_base::pg::externs::sift_pg_raise_status(ptr::null_mut(), status, &eb) }
    }
}

pub fn cd_report_err(error: CdError<'_>, msg: &core::ffi::CStr) -> Result<(), SiftError> {
    let (b, rel) = error.args();
    crate::f2::pg::cd_error(rel, b, msg.as_ptr())
}

#[inline]
pub fn cd_fail_inject_point() -> Result<(), SiftError> {
    crate::f2::pg::cd_fault()
}

#[inline]
pub fn cd_test_cddir_v2_neg_hit() {
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_cddir_v2_neg_hits += 1;
    }
}

#[inline]
pub fn cd_test_cddir_dsm_hit() {
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_cddir_dsm_hits += 1;
    }
}

#[inline]
pub fn cd_attr_flags(x: &CSiftTblF2ExtraPrefix, attnum: u32) -> CdAttrFlags {
    if attnum == 0 {
        return CdAttrFlags::default();
    }
    unsafe {
        let m = (attnum as i32) + 7;
        CdAttrFlags {
            hot_blocking: sift_pg_base::pg::externs::bms_is_member(m, x.hot_blocking_attrs.cast()),
            summarized: sift_pg_base::pg::externs::bms_is_member(m, x.summarized_attrs.cast()),
            protected: sift_pg_base::pg::externs::bms_is_member(m, x.protected_attrs.cast()),
        }
    }
}

#[inline]
pub fn cd_num64_varlena(val: i64, scale: u8) -> Result<(u64, u16), SiftError> {
    unsafe {
        let d = sift_r3_rs_num64_datum(val, scale)?;
        let p = core::ptr::with_exposed_provenance::<u8>(d as usize);
        let first = *p;
        let size = if first & 1 != 0 { u32::from(first >> 1) } else { p.cast::<u32>().read_unaligned() >> 2 };
        Ok((d, size as u16))
    }
}

#[inline]
pub fn cd_slot_patch_datum(
    rel: &HostRel,
    attnum: u32,
    store: &CSiftF2Store,
    kind: c_int,
    scale: u8,
    patch: &sift_pg_base::abi::sift_types::CSiftColDeltaPatch,
    cx: sift_pg_base::pg::McxtRef<'_>,
) -> Result<usize, SiftError> {
    let att = crate::f2::pg::rel_attr(rel.as_ptr(), attnum as i32)?;
    unsafe { crate::leaf::slot_fetch::patch_datum(store, &*att, kind, scale, patch, cx) }
}

#[inline]
pub fn with_cd_xlog_page(
    rel: &HostRel,
    is_new: bool,
    blk_or_buf: u32,
    write: impl FnOnce(&mut [u8; BLCKSZ]),
) -> Result<(), SiftError> {
    let mut x = CSiftXlog::default();
    unsafe {
        sift_f2_pg_xlog_start_try(Some(rel), &mut x)?;
        let buf = if is_new { blk_new_inner(rel, blk_or_buf)? } else { blk_or_buf as i32 };
        let flags = if is_new { GENERIC_XLOG_FULL_IMAGE } else { 0 };
        let mut pg = ptr::null_mut();
        sift_f2_pg_xlog_register_try(&mut x, buf, flags, &mut pg)?;
        write(&mut *pg.cast());
    }
    xlog_done_inner(&mut x)
}

#[inline]
pub fn cd_page_expect_snap(
    rel: &HostRel,
    pg: &[u8; BLCKSZ],
    blk: u32,
    pt: u16,
    part_id: u32,
    snap_manifest_ver: u64,
) -> Result<(), SiftError> {
    unsafe { sift_mf_pg_page_expect_snap_try(rel, pg.as_ptr(), blk, pt, 0, part_id, snap_manifest_ver) }
}

#[inline]
pub fn cd_page_inspect(page: &[u8; BLCKSZ]) -> CdPageInfo {
    let id = SiftPageOpaque::decode(page);
    CdPageInfo {
        layout_ok: page_layout_ok(page),
        pt: id.page_type,
        fl: id.flags as u8,
        used: page_used(page) as u32,
        sum_ok: page_sum_ok(page),
    }
}

#[inline]
pub fn cd_blk_new(rel: &HostRel, flags: u32) -> Result<i32, SiftError> {
    blk_new_inner(rel, flags)
}

#[inline]
pub fn cd_bump_part_append_counters(rel: &HostRel, part_id: u32) {
    unsafe {
        let loc = crate::leaf::file_locator(rel);
        let c1 = sift_part_append_counter(&loc, part_id);
        let c2 = sift_part_cd_append_counter(&loc, part_id);
        if !c1.is_null() {
            (*c1).fetch_add(1, Ordering::SeqCst);
            (*c2).fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[inline]
pub fn cd_page_opaque_lsn(page: &[u8; BLCKSZ]) -> CdPageOpaqueLsn {
    let SiftPageOpaque { part_id, generation: part_gen, .. } = SiftPageOpaque::decode(page);
    CdPageOpaqueLsn { part_id, part_gen, lsn: PgPageHeader::decode(page).lsn() }
}

#[inline]
pub fn cd_mcxt_allocated(cx: &sift_abi::HostMemCtx) -> usize {
    unsafe { sift_r3_host_mcxt_allocated(cx.as_ptr(), true) }
}

#[inline]
pub fn cd_epq_arm_xact() {
    unsafe { sift_f2_pg_epq_arm_xact() }
}

#[inline]
pub fn cd_test_flag(name: &core::ffi::CStr) -> bool {
    crate::f2::pg::cd_flag(name.as_ptr()).unwrap_or(false)
}

#[inline]
pub fn cd_stage_pack_cell(
    rel: &HostRel,
    slot: &HostSlot,
    cell: &mut sift_pg_base::abi::sift_types::CSiftCell,
    store: &CSiftF2Store,
    attnum: u32,
    fits: bool,
) -> Result<bool, SiftError> {
    crate::f2::pg::cd_pack(rel.as_ptr(), slot.as_ptr(), attnum as i32, core::ptr::from_ref(store).cast(), fits, cell)
}

#[inline]
pub fn cd_has_after_update_triggers(rel: &HostRel) -> Result<bool, SiftError> {
    crate::f2::pg::update_triggers(rel.as_ptr())
}

#[inline]
pub fn cd_note_phase(b: u32) {
    let _ = crate::f2::pg::cd_crash(b);
}

#[inline]
pub fn cd_snap_xid_in(snap: &sift_abi::HostSnap, xid: u32) -> Result<bool, SiftError> {
    crate::f2::pg::xid_in_snapshot(xid, snap.as_ptr())
}

#[inline]
pub fn cd_xid_did_abort(xid: u32) -> Result<bool, SiftError> {
    crate::f2::pg::xid_did_abort(xid)
}

pub fn cd_index_deltas<'a>(
    rel: &HostRel,
    store: &'a crate::types::CSiftF2Store,
    attrs: &[i16],
    include_indexes: bool,
) -> Result<sift_pg_base::pg::borrow::PgSet<'a>, SiftError> {
    let mut s = crate::f2::pg::attr_bitmap(attrs.as_ptr(), attrs.len() as u32)?;
    if include_indexes {
        for oid in rel_index_oids(rel)? {
            s = crate::f2::pg::scope_attrs(rel.as_ptr(), ptr::from_ref(store).cast(), oid, s)?;
        }
    }
    Ok(unsafe { sift_pg_base::pg::borrow::PgSet::from_raw(s.cast()) })
}

pub(crate) struct FlushBag {
    ctx: *mut crate::f2::pg::F2CdFbCtx,
    fetched: SingleSlot,
    virtual_slot: SingleSlot,
}
impl FlushBag {
    pub(crate) fn open(rel: &HostRel) -> Result<Self, SiftError> {
        let fetched = make_single_slot(rel, true)?;
        let virtual_slot = make_single_slot(rel, false)?;
        let ctx = crate::f2::pg::flush_open(rel.as_ptr(), fetched.as_ptr(), virtual_slot.as_ptr())?;
        Ok(Self { ctx, fetched, virtual_slot })
    }
    pub(crate) fn slots(&self) -> (&HostSlot, &HostSlot) {
        (&self.fetched, &self.virtual_slot)
    }
    pub(crate) fn insert_indexes(&self) -> Result<(), SiftError> {
        crate::f2::pg::flush_insert(self.ctx)
    }
    pub(crate) fn flush_indexes(&self) -> Result<(), SiftError> {
        let info = crate::f2::pg::flush_indexes(self.ctx)?;
        let idxs = info.indexes.cast::<*mut HostRel>();
        for &idx in unsafe { opt_slice(idxs, info.count as usize) } {
            if unsafe { sift_stage_has_pending(idx.cast()) } {
                unsafe { sift_r3_stage_flush_with_deletes(sift_pg_base::pg::held(idx.cast::<sift_abi::HostRel>()))? };
            }
        }
        Ok(())
    }
}
impl Drop for FlushBag {
    fn drop(&mut self) {
        let _ = crate::f2::pg::flush_close(self.ctx);
        unsafe { sift_host_free(self.ctx) };
    }
}
pub fn cd_flush_bag_copy_slot(fs: &HostSlot, vs: &HostSlot) -> Result<(), SiftError> {
    let fi = slot_inspect(fs);
    let vi = slot_inspect(vs);
    vs.clear()?;
    let n = fi.natts as usize;
    if n > 0 {
        unsafe {
            sift_pg_base::guard::copy_opt(fi.values, vi.values, n);
            sift_pg_base::guard::copy_opt(fi.isnull, vi.isnull, n);
        }
    }
    slot_store_virtual_tuple(vs)
}

pub fn cd_flush_bag_clear_slots(fs: &HostSlot, vs: &HostSlot) -> Result<(), SiftError> {
    fs.clear()?;
    Ok(vs.clear()?)
}
