use crate::leaf::dispatch::*;
use sift_abi::HostSlot;
use sift_f2_wire::page::{PgPageHeader, SiftPageOpaque, page_layout_ok, page_sum_ok, page_used};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::hash_bytes_seeded;

pub use sift_table_f2::leaf_dispatch_cd_wire_types::{CdAttrFlags, CdPageInfo, CdPageOpaqueLsn, CdPartMapMeta};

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
pub unsafe fn cd_delta_changes(p: *mut u8, b: u32) -> *const u8 {
    unsafe { sift_cd_pg_delta_changes(p.cast(), b).cast() }
}

#[inline]
pub unsafe fn cd_build_col_remap(store: *const CSiftF2Store, rel: &HostRel, part: *mut u8, mcxt: *mut u8) -> *mut u8 {
    unsafe {
        let host = &*(*store).host;
        let Some(build_col_remap) = host.build_col_remap else {
            return core::ptr::null_mut();
        };
        build_col_remap(store.cast(), rel.as_ptr().cast(), part.cast(), mcxt.cast()).cast_mut().cast()
    }
}

#[inline]
pub unsafe fn cd_attr_flags(extra: *const CSiftTblF2ExtraPrefix, attnum: u32) -> CdAttrFlags {
    if attnum == 0 {
        return CdAttrFlags::default();
    }
    unsafe {
        let x = &*extra;
        let m = (attnum as i32) + 7;
        CdAttrFlags {
            hot_blocking: sift_pg_base::pg::externs::bms_is_member(m, x.hot_blocking_attrs.cast()),
            summarized: sift_pg_base::pg::externs::bms_is_member(m, x.summarized_attrs.cast()),
            protected: sift_pg_base::pg::externs::bms_is_member(m, x.protected_attrs.cast()),
        }
    }
}

#[inline]
pub unsafe fn cd_num64_varlena(val: i64, scale: u8) -> Result<(*const u8, u32), SiftError> {
    unsafe {
        let mut d = 0u64;
        sift_r3_rs_num64_datum(val, scale, &mut d)?;
        let p = core::ptr::with_exposed_provenance::<u8>(d as usize);
        Ok((p.cast(), varlena_size_any(p)))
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
pub unsafe fn cd_xlog_start_reg(
    rel: &HostRel,
    x: *mut CSiftXlog,
    is_new: bool,
    blk_or_buf: u32,
) -> Result<*mut u8, SiftError> {
    unsafe {
        sift_f2_pg_xlog_start_try(rel.as_ptr(), x)?;
        let buf = if is_new { blk_new_inner(rel, blk_or_buf)? } else { blk_or_buf as i32 };
        let flags = if is_new { GENERIC_XLOG_FULL_IMAGE } else { 0 };
        let mut pg = ptr::null_mut();
        sift_f2_pg_xlog_register_try(x, buf, flags, &mut pg)?;
        Ok(pg.cast())
    }
}

#[inline]
pub unsafe fn cd_xlog_done(x: *mut CSiftXlog) -> Result<(), SiftError> {
    unsafe { xlog_done_inner(&mut *x) }
}

#[inline]
pub unsafe fn cd_newlog_catch_release(nl: *mut CSiftNewPageLog, b: u32) {
    unsafe { sift_xlog_catch_release(&mut (*nl).x, b, 0) }
}

#[inline]
pub unsafe fn cd_page_expect_snap(
    rel: &HostRel,
    pg: *mut u8,
    blk: u32,
    pt: u16,
    part_id: u32,
    snap_manifest_ver: u64,
) -> Result<(), SiftError> {
    unsafe { sift_mf_pg_page_expect_snap_try(rel.as_ptr(), pg.cast(), blk, pt, 0, part_id, snap_manifest_ver) }
}

#[inline]
pub unsafe fn cd_page_inspect(pg: *const u8) -> CdPageInfo {
    let page = unsafe { &*pg.cast::<[u8; BLCKSZ]>() };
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
pub unsafe fn cd_newlog_page(nl: *mut CSiftNewPageLog, flags: u32) -> Result<*mut u8, SiftError> {
    unsafe { newlog_page_inner(&mut *nl, flags) }
}

#[inline]
pub unsafe fn cd_newlog_end(nl: *mut CSiftNewPageLog) -> Result<(), SiftError> {
    unsafe { newlog_end_inner(&mut *nl) }
}

#[inline]
pub unsafe fn cd_newlog_init(nl: *mut CSiftNewPageLog, rel: &HostRel) {
    unsafe {
        *nl = CSiftNewPageLog { index: rel.as_ptr(), x: CSiftXlog::default() };
    }
}

#[inline]
pub unsafe fn cd_page_opaque_lsn(pg: *const u8) -> CdPageOpaqueLsn {
    let page = unsafe { &*pg.cast::<[u8; BLCKSZ]>() };
    let SiftPageOpaque { part_id, generation: part_gen, .. } = SiftPageOpaque::decode(page);
    CdPageOpaqueLsn { part_id, part_gen, lsn: PgPageHeader::decode(page).lsn() }
}

#[inline]
pub unsafe fn cd_partmap_meta(pm: *const u8) -> CdPartMapMeta {
    unsafe {
        let pm = pm.cast::<u8>();
        CdPartMapMeta {
            part_gen: pm.add(8).cast::<u64>().read_unaligned(),
            ndirty_granules: pm.add(32).cast::<u32>().read_unaligned(),
            bytes: pm.add(128).cast::<usize>().read_unaligned(),
        }
    }
}

#[inline]
pub fn cd_txn_stage_get_host(ts: &crate::types::CTxnStage) -> *mut u8 {
    ts.host_stage
}

#[inline]
pub fn cd_txn_stage_set_host(
    ts: &mut crate::types::CTxnStage,
    host_stage: *mut u8,
    event: Option<crate::types::StageEventFn>,
    holds_in: Option<crate::types::StageHoldsFn>,
    stage_only: bool,
) {
    ts.host_stage = host_stage;
    if !stage_only {
        ts.host_event = event;
        ts.host_holds_in = holds_in;
    }
}

#[inline]
pub unsafe fn cd_txn_stage_pending_op(ts: *mut u8, mode: u32, val: u32) {
    unsafe {
        let p = &mut (*ts.cast::<crate::types::CTxnStage>()).host_pending;
        *p = if mode == 1 {
            *p + 1
        } else if mode == 2 {
            val
        } else {
            0
        };
    }
}

#[inline]
pub unsafe fn cd_mcxt_allocated(cx: *mut u8) -> usize {
    unsafe { sift_r3_host_mcxt_allocated(cx.cast(), true) }
}

#[inline]
pub unsafe fn cd_mcxt_delete_release(cx: *mut u8) {
    unsafe { sift_mem_delete_release(cx.cast()) }
}

#[inline]
pub fn cd_epq_arm_xact() {
    unsafe { sift_f2_pg_epq_arm_xact() }
}

#[inline]
pub unsafe fn cd_hash_bytes(p: *const u8, len: usize) -> u64 {
    unsafe { hash_bytes_seeded(opt_slice(p.cast(), len), 0) }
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
    slot: *mut u8,
    cell: *mut u8,
    store: *const u8,
    attnum: u32,
    fits: bool,
) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 0,
        p0: rel.as_ptr().cast(),
        p1: slot.cast(),
        p2: cell.cast(),
        cp0: store.cast(),
        b: attnum,
        b0: fits,
        ..Default::default()
    };
    pg_call(234, &mut io)?;
    Ok(io.b1)
}

#[inline]
pub unsafe fn cd_has_after_update_triggers(
    rel: &HostRel,
    extra: *const CSiftTblF2ExtraPrefix,
) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo { a: 1, p0: rel.as_ptr().cast(), p1: extra as *mut _, b: 0, ..Default::default() };
    pg_call(234, &mut io)?;
    Ok(io.b0)
}

#[inline]
pub fn cd_note_phase(b: u32) {
    let _ = pg_call(232, &mut CSiftF2PgIo { a: 5, b, ..Default::default() });
}

#[inline]
pub unsafe fn cd_snap_xid_in(snap: *mut u8, xid: u32) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo { a: 1, p1: snap.cast(), b: xid, ..Default::default() };
    pg_call(220, &mut io)?;
    Ok(io.b0)
}

#[inline]
pub fn cd_xid_did_abort(xid: u32) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo { a: 2, b: xid, ..Default::default() };
    pg_call(220, &mut io)?;
    Ok(io.b0)
}

#[inline]
pub unsafe fn cd_snap_meta(snap: *mut u8) -> Result<CSiftF2PgIo, SiftError> {
    let sio = snap_details(unsafe { &*snap.cast() }, true);
    Ok(CSiftF2PgIo {
        u0: sio.xact_compl,
        b0: sio.suboverflowed,
        b: sio.xcnt,
        c: sio.subxcnt as u32,
        p2: sio.xip.cast(),
        p3: sio.subxip.cast(),
        ..Default::default()
    })
}

pub unsafe fn cd_index_deltas(
    rel: &HostRel,
    cp0: *const u8,
    cp1: *const u8,
    a: u32,
    include_indexes: bool,
) -> Result<*mut u8, SiftError> {
    let mut bio = CSiftF2PgIo { p0: rel.as_ptr().cast(), cp1: cp1.cast(), a: 6, b: a, ..Default::default() };
    pg_call(33, &mut bio)?;
    let mut s = bio.p1;
    if include_indexes {
        for oid in rel_index_oids(rel)? {
            let mut sio =
                CSiftF2PgIo { p0: rel.as_ptr().cast(), p1: s, cp0: cp0.cast(), a: 5, b: oid, ..Default::default() };
            pg_call(33, &mut sio)?;
            s = sio.p1;
        }
    }
    Ok(s.cast())
}

pub unsafe fn cd_flush_bag_open(rel: &HostRel) -> Result<(*mut u8, *mut HostSlot, *mut HostSlot, usize), SiftError> {
    let fs = make_single_slot(rel, true)?;
    let vs = make_single_slot(rel, false)?;
    let mut sub = CSiftF2PgIo { a: 0, p0: rel.as_ptr().cast(), p2: fs.cast(), p3: vs.cast(), ..Default::default() };
    pg_call(236, &mut sub)?;
    let vi = slot_inspect(unsafe { &*vs });
    Ok((sub.p1.cast(), fs, vs, vi.natts as usize))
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

#[inline]
pub unsafe fn cd_flush_bag_insert_indexes(fb_ctx: *mut u8, vs: &HostSlot) -> Result<(), SiftError> {
    pg_call(236, &mut CSiftF2PgIo { a: 2, p1: fb_ctx.cast(), p2: vs.as_ptr().cast(), ..Default::default() })
}

pub unsafe fn cd_flush_bag_clear_slots(fs: &HostSlot, vs: &HostSlot) -> Result<(), SiftError> {
    c_op_dispatch(28, &mut CSiftF2PgIo { p1: fs.as_ptr().cast(), ..Default::default() })?;
    c_op_dispatch(28, &mut CSiftF2PgIo { p1: vs.as_ptr().cast(), ..Default::default() })
}

pub unsafe fn cd_flush_bag_flush_indexes(fb_ctx: *mut u8) -> Result<(), SiftError> {
    let mut info = CSiftF2PgIo { a: 4, p1: fb_ctx.cast(), ..Default::default() };
    pg_call(236, &mut info)?;
    let idxs = info.p2.cast::<*mut u8>();
    for &idx in unsafe { opt_slice(idxs, info.b as usize) } {
        if unsafe { sift_stage_has_pending(idx.cast()) } {
            unsafe { sift_r3_stage_flush_with_deletes(idx.cast())? };
        }
    }
    Ok(())
}

pub unsafe fn cd_flush_bag_close(fb_ctx: *mut u8) {
    let mut sub = CSiftF2PgIo { a: 5, p1: fb_ctx.cast(), ..Default::default() };
    let _ = pg_call(236, &mut sub);
    for p1 in [sub.p2, sub.p3] {
        let _ = c_op_dispatch(11, &mut CSiftF2PgIo { p1, ..Default::default() });
    }
    unsafe { sift_host_free(fb_ctx) };
}
