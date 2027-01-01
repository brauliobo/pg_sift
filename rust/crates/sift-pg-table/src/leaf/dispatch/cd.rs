use crate::leaf::dispatch::*;
use sift_abi::HostSlot;
use sift_f2_wire::page::{PgPageHeader, SiftPageOpaque, page_layout_ok, page_sum_ok, page_used};
use sift_pg_base::guard::opt_slice;

pub use sift_table_f2::leaf_dispatch_cd_wire_types::{CdAttrFlags, CdPageInfo, CdPageOpaqueLsn};

#[inline]
pub fn cd_env_io() -> Result<CSiftF2PgIo, SiftError> {
    let mut io = CSiftF2PgIo::default();
    unsafe {
        pg_call(231, &mut io)?;
        io.u0 = sift_r3_host_guc_work_mem() as u64;
        io.b = sift_pg_base::pg::xact::current_subxact();
        io.i1 = crate::c::limit_of(c"col_delta_max_pages", 16);
    }
    Ok(io)
}

#[inline]
pub fn cd_visit_id(id: u32) {
    let _ = pg_call(232, &mut CSiftF2PgIo { a: 4, b: id, ..Default::default() });
}

#[derive(Debug)]
pub enum CdError<'a> {
    Corrupt(&'a HostRel),
    Damage,
    Retry(&'a HostRel),
    Missing,
    DiskFull,
}

pub fn cd_report_err(error: CdError<'_>, msg: &core::ffi::CStr) -> Result<(), SiftError> {
    let (b, rel) = match error {
        CdError::Corrupt(rel) => (0, rel.as_ptr()),
        CdError::Damage => (1, ptr::null_mut()),
        CdError::Retry(rel) => (3, rel.as_ptr()),
        CdError::Missing => (4, ptr::null_mut()),
        CdError::DiskFull => (5, ptr::null_mut()),
    };
    pg_call(232, &mut CSiftF2PgIo { a: 6, b, p0: rel.cast(), cp0: msg.as_ptr().cast(), ..Default::default() })
}

#[inline]
pub fn cd_fail_inject_point() -> Result<(), SiftError> {
    pg_call(232, &mut CSiftF2PgIo { a: 3, ..Default::default() })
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
pub unsafe fn cd_attr_flags(x: &CSiftTblF2ExtraPrefix, attnum: u32) -> CdAttrFlags {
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
        let mut d = 0u64;
        sift_r3_rs_num64_datum(val, scale, &mut d)?;
        let p = core::ptr::with_exposed_provenance::<u8>(d as usize);
        let first = *p;
        let size = if first & 1 != 0 { u32::from(first >> 1) } else { p.cast::<u32>().read_unaligned() >> 2 };
        Ok((d, size as u16))
    }
}

#[inline]
pub unsafe fn cd_slot_patch_datum(
    rel: &HostRel,
    attnum: u32,
    store: &CSiftF2Store,
    kind: c_int,
    scale: u8,
    patch: &sift_pg_base::abi::sift_types::CSiftColDeltaPatch,
    cx: sift_pg_base::pg::McxtRef<'_>,
) -> Result<usize, SiftError> {
    let mut io = CSiftF2PgIo { p0: rel.as_ptr().cast(), a: attnum, b: 8, ..Default::default() };
    pg_call(203, &mut io)?;
    unsafe { crate::leaf::slot_fetch::patch_datum(store, &*io.p1.cast(), kind, scale, patch, cx) }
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
        sift_f2_pg_xlog_start_try(rel.as_ptr(), &mut x)?;
        let buf = if is_new { blk_new_inner(rel, blk_or_buf)? } else { blk_or_buf as i32 };
        let flags = if is_new { GENERIC_XLOG_FULL_IMAGE } else { 0 };
        let mut pg = ptr::null_mut();
        sift_f2_pg_xlog_register_try(&mut x, buf, flags, &mut pg)?;
        write(&mut *pg.cast());
    }
    xlog_done_inner(&mut x)
}

#[inline]
pub unsafe fn cd_page_expect_snap(
    rel: &HostRel,
    pg: &[u8; BLCKSZ],
    blk: u32,
    pt: u16,
    part_id: u32,
    snap_manifest_ver: u64,
) -> Result<(), SiftError> {
    unsafe { sift_mf_pg_page_expect_snap_try(rel.as_ptr(), pg.as_ptr(), blk, pt, 0, part_id, snap_manifest_ver) }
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
pub unsafe fn cd_bump_part_append_counters(rel: &HostRel, part_id: u32) {
    unsafe {
        let mut loc = CRelFileLocator::default();
        sift_f2_pg_rel_info(rel.as_ptr(), &mut loc, ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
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
    let mut io = CSiftF2PgIo { a: 2, cp0: name.as_ptr().cast(), ..Default::default() };
    let _ = pg_call(232, &mut io);
    io.b0
}

#[inline]
pub unsafe fn cd_stage_pack_cell(
    rel: &HostRel,
    slot: &HostSlot,
    cell: &mut sift_pg_base::abi::sift_types::CSiftCell,
    store: &CSiftF2Store,
    attnum: u32,
    fits: bool,
) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 0,
        p0: rel.as_ptr().cast(),
        p1: slot.as_ptr().cast(),
        p2: core::ptr::from_mut(cell).cast(),
        cp0: core::ptr::from_ref(store).cast(),
        b: attnum,
        b0: fits,
        ..Default::default()
    };
    pg_call(234, &mut io)?;
    Ok(io.b1)
}

#[inline]
pub fn cd_has_after_update_triggers(rel: &HostRel) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo { a: 1, p0: rel.as_ptr().cast(), ..Default::default() };
    pg_call(234, &mut io)?;
    Ok(io.b0)
}

#[inline]
pub fn cd_note_phase(b: u32) {
    let _ = pg_call(232, &mut CSiftF2PgIo { a: 5, b, ..Default::default() });
}

#[inline]
pub fn cd_snap_xid_in(snap: &sift_abi::HostSnap, xid: u32) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo { a: 1, p1: snap.as_ptr().cast(), b: xid, ..Default::default() };
    pg_call(220, &mut io)?;
    Ok(io.b0)
}

#[inline]
pub fn cd_xid_did_abort(xid: u32) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo { a: 2, b: xid, ..Default::default() };
    pg_call(220, &mut io)?;
    Ok(io.b0)
}

pub unsafe fn cd_index_deltas<'a>(
    rel: &HostRel,
    store: &'a crate::types::CSiftF2Store,
    attrs: &[i16],
    include_indexes: bool,
) -> Result<sift_pg_base::pg::borrow::PgSet<'a>, SiftError> {
    let mut bio = CSiftF2PgIo {
        p0: rel.as_ptr().cast(),
        cp1: attrs.as_ptr().cast(),
        a: 6,
        b: attrs.len() as u32,
        ..Default::default()
    };
    pg_call(33, &mut bio)?;
    let mut s = bio.p1;
    if include_indexes {
        for oid in rel_index_oids(rel)? {
            let mut sio = CSiftF2PgIo {
                p0: rel.as_ptr().cast(),
                p1: s,
                cp0: ptr::from_ref(store).cast(),
                a: 5,
                b: oid,
                ..Default::default()
            };
            pg_call(33, &mut sio)?;
            s = sio.p1;
        }
    }
    Ok(unsafe { sift_pg_base::pg::borrow::PgSet::from_raw(s.cast()) })
}

pub(crate) struct FlushBag {
    ctx: *mut core::ffi::c_void,
    fetched: SingleSlot,
    virtual_slot: SingleSlot,
}
impl FlushBag {
    pub(crate) fn open(rel: &HostRel) -> Result<Self, SiftError> {
        let fetched = make_single_slot(rel, true)?;
        let virtual_slot = make_single_slot(rel, false)?;
        let mut sub = CSiftF2PgIo {
            a: 0,
            p0: rel.as_ptr().cast(),
            p2: fetched.as_ptr().cast(),
            p3: virtual_slot.as_ptr().cast(),
            ..Default::default()
        };
        pg_call(236, &mut sub)?;
        Ok(Self { ctx: sub.p1, fetched, virtual_slot })
    }
    pub(crate) fn slots(&self) -> (&HostSlot, &HostSlot) {
        (&self.fetched, &self.virtual_slot)
    }
    pub(crate) fn insert_indexes(&self) -> Result<(), SiftError> {
        pg_call(
            236,
            &mut CSiftF2PgIo { a: 2, p1: self.ctx, p2: self.virtual_slot.as_ptr().cast(), ..Default::default() },
        )
    }
    pub(crate) fn flush_indexes(&self) -> Result<(), SiftError> {
        let mut info = CSiftF2PgIo { a: 4, p1: self.ctx, ..Default::default() };
        pg_call(236, &mut info)?;
        let idxs = info.p2.cast::<*mut HostRel>();
        for &idx in unsafe { opt_slice(idxs, info.b as usize) } {
            if unsafe { sift_stage_has_pending(idx.cast()) } {
                unsafe { sift_r3_stage_flush_with_deletes(idx.cast())? };
            }
        }
        Ok(())
    }
}
impl Drop for FlushBag {
    fn drop(&mut self) {
        let _ = pg_call(236, &mut CSiftF2PgIo { a: 5, p1: self.ctx, ..Default::default() });
        unsafe { sift_host_free(self.ctx) };
    }
}
pub unsafe fn cd_flush_bag_copy_slot(fs: &HostSlot, vs: &HostSlot) -> Result<(), SiftError> {
    let fi = slot_inspect(fs);
    let vi = slot_inspect(vs);
    c_op_dispatch(28, &mut CSiftF2PgIo { p1: vs.as_ptr().cast(), ..Default::default() })?;
    let n = fi.natts as usize;
    if n > 0 {
        unsafe {
            sift_pg_base::guard::copy_opt(fi.values, vi.values, n);
            sift_pg_base::guard::copy_opt(fi.isnull, vi.isnull, n);
        }
    }
    slot_store_virtual_tuple(vs)
}

pub unsafe fn cd_flush_bag_clear_slots(fs: &HostSlot, vs: &HostSlot) -> Result<(), SiftError> {
    c_op_dispatch(28, &mut CSiftF2PgIo { p1: fs.as_ptr().cast(), ..Default::default() })?;
    c_op_dispatch(28, &mut CSiftF2PgIo { p1: vs.as_ptr().cast(), ..Default::default() })
}
