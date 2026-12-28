use super::abi::CSiftScopeStorage;
use crate::f2::scope::common::Datum;
use crate::f2::scope::store::hot_cache::CSiftScopeNeedMask;
use crate::scope::exec::run::pg::{
    EntityOp, base_type, btree_cursor_close, btree_cursor_eval, btree_cursor_matches,
    btree_cursor_open, btree_cursor_probe, close_relation, constant_fields, f2s_pg_entity_op,
    index_store_pointer, open_relation, relation_identity, scan_column_type, slot_step,
    spine_next_group, star_dimension_pointer, storage_read_step, store_result_row,
};
use crate::shared::SiftMeasMaskC;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostRel, HostScope, HostSnap, PgCustomScanState, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
#[inline]
pub unsafe fn rel_open(
    oid: u32,
    is_table: bool,
    try_open: bool,
    err: &mut SiftErrBuf,
) -> Result<*mut HostRel, SiftStatus> {
    let mut out = ptr::null_mut();
    let st = unsafe { open_relation(oid, is_table, try_open, &mut out, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(out.cast())
    }
}
#[inline]
pub unsafe fn rel_close(rel: *mut HostRel, is_table: bool, unlock: bool) {
    if !rel.is_null() {
        SiftErrBuf::uninit_header();
        let _ = unsafe { close_relation(is_table, unlock, rel) };
    }
}
#[inline]
pub unsafe fn rel_info(rel: *mut HostRel) -> (bool, u32) {
    let (mut oid_d, mut is_tbl) = (0usize, 0i64);
    SiftErrBuf::uninit_header();
    let _ = unsafe { relation_identity(rel, &mut oid_d, &mut is_tbl) };
    (is_tbl != 0, oid_d as u32)
}
#[inline]
pub unsafe fn deconstruct_array_raw(
    arr: Datum,
    err: &mut SiftErrBuf,
) -> Result<(u32, *mut Datum, *mut bool, usize), SiftStatus> {
    let args = crate::shared::F2AggLeafArgs::default().us_arr([arr as u64]);
    let (status, array) = unsafe { args.run_a(crate::shared::A_ARRAY_OP, err) };
    crate::check_status(status)?;
    Ok((
        array.w[0],
        array.p[0].cast(),
        array.p[1].cast(),
        array.s[0] as usize,
    ))
}
#[inline]
pub unsafe fn plan_arm_att_typid(
    arm_desc: *mut c_void,
    att: i32,
    err: &mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    if arm_desc.is_null() || att < 1 {
        return Ok(0);
    }
    let args = crate::shared::F2AggLeafArgs::ws(9, att).ptrs((arm_desc,));
    let (status, attr) = unsafe { args.run_a(crate::shared::A_REL_META, err) };
    crate::check_status(status)?;
    Ok(attr.w[0])
}
#[inline]
pub unsafe fn scan_col_typid(
    st_ptr: *mut PgCustomScanState,
    col: i32,
    err: *mut SiftErrBuf,
) -> u32 {
    let mut typid = 0u32;
    let _ = unsafe { scan_column_type(st_ptr, col, &mut typid, err) };
    typid
}
#[inline]
pub unsafe fn push_row_raw(
    st_ptr: *mut PgCustomScanState,
    v: &mut [Datum],
    n: &mut [bool],
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { store_result_row(st_ptr, v.as_mut_ptr(), n.as_mut_ptr(), err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(())
    }
}
#[inline]
pub unsafe fn btree_open(
    oid: u32,
    is_table: bool,
    snap: *mut HostSnap,
    rel: *mut HostRel,
    err: &mut SiftErrBuf,
) -> Result<(*mut c_void, u32, bool), SiftStatus> {
    let (mut bctx, mut ktype, mut ok) = (ptr::null_mut(), 0u32, false);
    let st = unsafe {
        btree_cursor_open(crate::scope::leaf::entity_probe::BtreeCursorOpenArgs {
            ctx_io: &mut bctx,
            uix_oid: oid,
            f0: is_table,
            snap,
            p0: rel.cast(),
            oid_out: &mut ktype,
            b_out: &mut ok,
            err,
        })
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok((bctx, ktype, ok))
    }
}
#[inline]
pub unsafe fn btree_eq_col(
    cd: Datum,
    slot: *mut c_void,
    att: i32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut eq = false;
    let st = unsafe { btree_cursor_matches(cd, slot, att as isize as *mut c_void, &mut eq, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(eq)
    }
}
#[inline]
pub unsafe fn btree_probe(
    bctx: &mut *mut c_void,
    kdat: Datum,
    err: &mut SiftErrBuf,
) -> Result<(*mut c_void, bool), SiftStatus> {
    let (mut slot, mut hit) = (ptr::null_mut::<c_void>(), false);
    let st = unsafe { btree_cursor_probe(bctx, kdat, (&raw mut slot).cast(), &mut hit, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok((slot, hit))
    }
}
#[inline]
pub unsafe fn btree_eval(
    bctx: &mut *mut c_void,
    use_slot: bool,
    ec: *mut c_void,
    es: *mut c_void,
    err: &mut SiftErrBuf,
) -> Result<(Datum, bool), SiftStatus> {
    let (mut val, mut isnull) = (0usize, false);
    let st = unsafe {
        btree_cursor_eval(
            bctx,
            use_slot,
            ec,
            es,
            (&raw mut val).cast(),
            &mut isnull,
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok((val, isnull))
    }
}
#[inline]
pub unsafe fn btree_close(bctx: &mut *mut c_void) {
    if !bctx.is_null() {
        SiftErrBuf::uninit_header();
        let _ = unsafe { btree_cursor_close(bctx) };
    }
}
#[inline]
pub fn out_pointer(
    read: impl FnOnce(*mut *mut c_void) -> SiftStatus,
) -> Result<*mut c_void, SiftStatus> {
    let mut out = ptr::null_mut();
    match read(&raw mut out) {
        SiftStatus::Ok => Ok(out),
        st => Err(st),
    }
}
#[inline]
pub unsafe fn two_slot_op(
    slot: *mut sift_abi::HostSlot,
    i0: i32,
    i1: i32,
    k0: i64,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { slot_step(slot.cast(), i0, i1, k0, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(())
    }
}
#[inline]
pub unsafe fn two_store_of(
    index: *mut HostRel,
    err: &mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe { out_pointer(|out| index_store_pointer(index.cast(), out, err)) }
}
#[inline]
pub unsafe fn two_star_dim(
    star: *mut c_void,
    d: i32,
    err: &mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe { out_pointer(|out| star_dimension_pointer(star, d, out, err)) }
}
#[inline]
pub unsafe fn two_spine_next(
    spine_hash: *mut c_void,
    err: &mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe { out_pointer(|out| spine_next_group(spine_hash, ptr::null_mut(), 1, out, err)) }
}
#[inline]
pub unsafe fn two_base_type_ex(
    oid: u32,
    elem_mode: i32,
    err: &mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let mut base_i = 0i64;
    let st = unsafe { base_type(oid as i32, elem_mode, &mut base_i, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(base_i as u32)
    }
}
#[inline]
pub unsafe fn two_base_type(oid: u32, err: &mut SiftErrBuf) -> Result<u32, SiftStatus> {
    unsafe { two_base_type_ex(oid, 0, err) }
}
#[inline]
pub unsafe fn two_cfg_meta_op(
    cfg: *mut c_void,
    store: *mut c_void,
    meta: *mut c_void,
    subop: i32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut ok = false;
    let st = unsafe { storage_read_step(cfg, store, meta, subop, 0, &mut ok, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(ok)
    }
}
#[inline]
pub unsafe fn two_const_unpack(
    expr: *const c_void,
    err: &mut SiftErrBuf,
) -> Result<(bool, u32, Datum, bool), SiftStatus> {
    let (mut c_val, mut c_null, mut c_type, mut is_c, mut ke) =
        (0usize, true, 0i64, false, ptr::null_mut());
    let st = unsafe {
        constant_fields(
            expr.cast_mut(),
            (&raw mut c_val).cast(),
            (&raw mut c_null).cast(),
            &mut ke,
            &mut c_type,
            &mut is_c,
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok((is_c, c_type as u32, c_val, c_null))
    }
}
#[inline]
pub unsafe fn scope_need(sc: *mut HostScope) -> CSiftScopeNeedMask {
    let mut mask = CSiftScopeNeedMask::default();
    let mut eb = SiftErrBuf::uninit_header();
    unsafe {
        let _ = f2s_pg_entity_op(crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
            sc,
            op: EntityOp::MeasureMask,
            a0: 0,
            a1: 0,
            span: ScopeSpanC::ALL,
            p0: (&raw mut mask).cast(),
            p1: ptr::null_mut(),
            p2: ptr::null_mut(),
            u_out: ptr::null_mut(),
            b_out: ptr::null_mut(),
            err: eb.as_mut_ptr(),
        });
    }
    mask
}
#[inline]
pub unsafe fn scope_close(sc: *mut HostScope) {
    if !sc.is_null() {
        let mut eb = SiftErrBuf::uninit_header();
        unsafe {
            let _ = f2s_pg_entity_op(crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
                sc,
                op: EntityOp::Close,
                a0: 0,
                a1: 0,
                span: ScopeSpanC::ALL,
                p0: ptr::null_mut(),
                p1: ptr::null_mut(),
                p2: ptr::null_mut(),
                u_out: ptr::null_mut(),
                b_out: ptr::null_mut(),
                err: eb.as_mut_ptr(),
            });
        }
    }
}
#[inline]
unsafe fn scope_open_entity_op(
    op: EntityOp,
    flags: i64,
    nkeys: u32,
    span: ScopeSpanC,
    args: &mut [*mut c_void],
    keys: *const i64,
    err: &mut SiftErrBuf,
) -> Result<*mut HostScope, SiftStatus> {
    let mut out_sc = ptr::null_mut::<c_void>();
    let st = unsafe {
        f2s_pg_entity_op(crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
            sc: ptr::null_mut(),
            op,
            a0: flags,
            a1: nkeys,
            span,
            p0: args.as_mut_ptr().cast(),
            p1: keys.cast_mut().cast(),
            p2: (&raw mut out_sc).cast(),
            u_out: ptr::null_mut(),
            b_out: ptr::null_mut(),
            err,
        })
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(out_sc.cast())
    }
}
#[derive(Debug)]
pub struct ScopeOpenPlanArgs<'a0> {
    pub rel: *mut HostRel,
    pub sp: *const c_void,
    pub km: *mut c_void,
    pub snap: *mut HostSnap,
    pub span: ScopeSpanC,
    pub keys: *const i64,
    pub nkeys: u32,
    pub measures: SiftMeasMaskC,
    pub need_dist: bool,
    pub want_dim_bins: bool,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn scope_open_plan(
    ScopeOpenPlanArgs {
        rel,
        sp,
        km,
        snap,
        span,
        keys,
        nkeys,
        measures,
        need_dist,
        want_dim_bins,
        err,
    }: ScopeOpenPlanArgs<'_>,
) -> Result<*mut HostScope, SiftStatus> {
    let mut meas = measures;
    let mut args = [
        rel.cast(),
        sp.cast_mut(),
        km,
        snap.cast(),
        (&raw mut meas).cast(),
    ];
    let flags = i64::from(need_dist) | (i64::from(want_dim_bins) << 1);
    unsafe { scope_open_entity_op(EntityOp::Open, flags, nkeys, span, &mut args, keys, err) }
}
#[derive(Debug)]
pub struct ScopeOpenStorageArgs<'a0, 'a1> {
    pub storage: *const CSiftScopeStorage,
    pub ord: i32,
    pub snap: *mut HostSnap,
    pub excl_col: i32,
    pub keys: &'a0 i64,
    pub nkeys: u32,
    pub measures: SiftMeasMaskC,
    pub dim_mask: u32,
    pub need_dist: bool,
    pub need_bins: bool,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn scope_open_storage(
    ScopeOpenStorageArgs {
        storage,
        ord,
        snap,
        excl_col,
        keys,
        nkeys,
        measures,
        dim_mask,
        need_dist,
        need_bins,
        err,
    }: ScopeOpenStorageArgs<'_, '_>,
) -> Result<*mut HostScope, SiftStatus> {
    let mut meas = measures;
    let mut args = [
        storage.cast_mut().cast::<c_void>(),
        snap.cast(),
        (&raw mut meas).cast(),
        dim_mask as usize as *mut c_void,
    ];
    let packed = ((ord as i64) << 32)
        | (((excl_col as i64) & 0xFFFF) << 8)
        | i64::from(need_dist)
        | (i64::from(need_bins) << 1);
    unsafe {
        scope_open_entity_op(
            EntityOp::OpenStorage,
            packed,
            nkeys,
            ScopeSpanC::ALL,
            &mut args,
            keys,
            err,
        )
    }
}
#[derive(Debug)]
pub struct ScopeOpenSummaryArgs<'a0> {
    pub rel: *mut HostRel,
    pub sp: *const c_void,
    pub km: *mut c_void,
    pub snap: *mut HostSnap,
    pub span: ScopeSpanC,
    pub keys: *const i64,
    pub nkeys: u32,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn scope_open_summary(
    ScopeOpenSummaryArgs {
        rel,
        sp,
        km,
        snap,
        span,
        keys,
        nkeys,
        err,
    }: ScopeOpenSummaryArgs<'_>,
) -> Result<*mut HostScope, SiftStatus> {
    unsafe {
        let (info, aggs) = crate::f2::scope::exec::merge::read_scope_agg_items(sp);
        let nmap = if info.map_each {
            (info.nmap_active.max(1) as usize).min(info.map_slots.len())
        } else {
            0
        };
        let (measures, want_dim_bins) = sift_f2_agg::scope::merge_lookup::plan_scope_open_measures(
            info.map_each,
            &info.map_slots[..nmap],
            info.nbin_bands,
            info.bin_band_meas,
            info.has_dim_usage,
            &aggs,
        );
        let need_dist = super::abi::spec_has_agg_kind(sp.cast(), true)
            || info.by_member
            || info.has_member_lookup;
        scope_open_plan(ScopeOpenPlanArgs {
            rel,
            sp,
            km,
            snap,
            span,
            keys,
            nkeys,
            measures: SiftMeasMaskC::from_wire(measures),
            need_dist,
            want_dim_bins,
            err,
        })
    }
}
