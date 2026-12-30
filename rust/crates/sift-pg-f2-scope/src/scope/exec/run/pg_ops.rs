use super::abi::CSiftScopeStorage;
use crate::f2::scope::common::Datum;
use crate::f2::scope::store::hot_cache::CSiftScopeNeedMask;
use crate::scope::exec::run::pg::{
    EntityOp, base_type, btree_cursor_close, btree_cursor_eval, btree_cursor_matches,
    btree_cursor_open, btree_cursor_probe, close_relation, constant_fields, f2s_pg_entity_op,
    index_store_pointer, open_relation, relation_identity, scan_column_type, slot_step,
    spine_next_group, star_dimension_pointer, storage_read_step, store_result_row,
};
use crate::scope::leaf::call_host_init;
use crate::shared::SiftMeasMaskC;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostRel, HostScope, HostSnap, PgCustomScanState, SiftErrBuf};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_host::SiftError;

#[inline]
pub unsafe fn rel_open(
    oid: u32,
    is_table: bool,
    try_open: bool,
) -> Result<*mut HostRel, SiftError> {
    call_host_init(ptr::null_mut(), |out, err| unsafe {
        open_relation(oid, is_table, try_open, out, err)
    })
    .map(|p| p.cast())
}

#[inline]
pub unsafe fn rel_close(rel: *mut HostRel, is_table: bool, unlock: bool) {
    if !rel.is_null() {
        let _ = unsafe { close_relation(is_table, unlock, rel) };
    }
}

#[inline]
pub unsafe fn rel_info(rel: *mut HostRel) -> (bool, u32) {
    let (mut oid_d, mut is_tbl) = (0usize, 0i64);
    let _ = unsafe { relation_identity(rel, &mut oid_d, &mut is_tbl) };
    (is_tbl != 0, oid_d as u32)
}

#[inline]
pub unsafe fn deconstruct_array_raw(
    arr: Datum,
) -> Result<(u32, *mut Datum, *mut bool, usize), SiftError> {
    let array = call_host_init(
        sift_pg_base::req!(sift_pg_f2_storage::storage::leaf::primitives::DatumGetArrayTypeP; value0: arr as u64),
        |r, err| unsafe { r.call(err) },
    )?;
    Ok((
        array.oid0,
        array.arg0.cast(),
        array.arg1.cast(),
        array.index0 as usize,
    ))
}

#[inline]
pub unsafe fn plan_arm_att_typid(arm_desc: *mut u8, att: i32) -> Result<u32, SiftError> {
    if arm_desc.is_null() || att < 1 {
        return Ok(0);
    }
    let attr = call_host_init(
        sift_pg_f2_storage::storage::leaf::primitives::TupleDescAttr::new(9, att, arm_desc.cast()),
        |r, err| unsafe { r.call(err) },
    )?;
    Ok(attr.oid0)
}

#[inline]
pub unsafe fn scan_col_typid(st_ptr: *mut PgCustomScanState, col: i32) -> u32 {
    let mut typid = 0u32;
    let mut eb = SiftErrBuf::uninit_header();
    let _ = unsafe { scan_column_type(st_ptr, col, &mut typid, eb.as_mut_ptr()) };
    typid
}

#[inline]
pub unsafe fn push_row_raw(
    st_ptr: *mut PgCustomScanState,
    v: &mut [Datum],
    n: &mut [bool],
) -> Result<(), SiftError> {
    unsafe { store_result_row(st_ptr, v.as_mut_ptr(), n.as_mut_ptr()) }
}

#[inline]
pub unsafe fn btree_open(
    oid: u32,
    is_table: bool,
    snap: *mut HostSnap,
    rel: *mut HostRel,
) -> Result<(*mut u8, u32, bool), SiftError> {
    let (mut bctx, mut ktype, mut ok) = (ptr::null_mut(), 0u32, false);
    unsafe {
        btree_cursor_open(
            &mut bctx,
            oid,
            is_table,
            snap,
            rel.cast(),
            &mut ktype,
            &mut ok,
        )
    }?;
    Ok((bctx, ktype, ok))
}

#[inline]
pub unsafe fn btree_eq_col(cd: Datum, slot: *mut u8, att: i32) -> Result<bool, SiftError> {
    let mut eq = false;
    unsafe { btree_cursor_matches(cd, slot, (att as isize as *mut c_void).cast(), &mut eq) }?;
    Ok(eq)
}

#[inline]
pub unsafe fn btree_probe(bctx: &mut *mut u8, kdat: Datum) -> Result<(*mut u8, bool), SiftError> {
    let (mut slot, mut hit) = (ptr::null_mut::<c_void>(), false);
    unsafe { btree_cursor_probe(bctx, kdat, (&raw mut slot).cast(), &mut hit) }?;
    Ok((slot.cast(), hit))
}

#[inline]
pub unsafe fn btree_eval(
    bctx: &mut *mut u8,
    use_slot: bool,
    ec: *mut u8,
    es: *mut u8,
) -> Result<(Datum, bool), SiftError> {
    let (mut val, mut isnull) = (0usize, false);
    unsafe { btree_cursor_eval(bctx, use_slot, ec, es, (&raw mut val).cast(), &mut isnull) }?;
    Ok((val, isnull))
}

#[inline]
pub unsafe fn btree_close(bctx: &mut *mut u8) {
    if !bctx.is_null() {
        let _ = unsafe { btree_cursor_close(bctx) };
    }
}

#[inline]
pub unsafe fn two_slot_op(
    slot: *mut sift_abi::HostSlot,
    i0: i32,
    i1: i32,
    k0: i64,
) -> Result<(), SiftError> {
    unsafe { slot_step(slot.cast(), i0, i1, k0) }
}

#[inline]
pub unsafe fn two_store_of(index: *mut HostRel) -> Result<*mut u8, SiftError> {
    let mut out = ptr::null_mut();
    unsafe { index_store_pointer(index.cast(), &mut out) }?;
    Ok(out)
}

#[inline]
pub unsafe fn two_star_dim(star: *mut u8, d: i32) -> Result<*mut u8, SiftError> {
    let mut out = ptr::null_mut();
    unsafe { star_dimension_pointer(star, d, &mut out) }?;
    Ok(out)
}

#[inline]
pub unsafe fn two_spine_next(spine_hash: *mut u8) -> Result<*mut u8, SiftError> {
    let mut out = ptr::null_mut();
    unsafe { spine_next_group(spine_hash, ptr::null_mut(), 1, &mut out) }?;
    Ok(out)
}

#[inline]
pub unsafe fn two_base_type_ex(oid: u32, elem_mode: i32) -> Result<u32, SiftError> {
    call_host_init(0i64, |base_i, err| unsafe {
        base_type(oid as i32, elem_mode, base_i, err)
    })
    .map(|v| v as u32)
}

#[inline]
pub unsafe fn two_base_type(oid: u32) -> Result<u32, SiftError> {
    unsafe { two_base_type_ex(oid, 0) }
}

#[inline]
pub unsafe fn two_cfg_meta_op(
    cfg: *mut u8,
    store: *mut u8,
    meta: *mut u8,
    subop: i32,
) -> Result<bool, SiftError> {
    let mut ok = false;
    unsafe { storage_read_step(cfg, store, meta, subop, 0, &mut ok) }?;
    Ok(ok)
}

#[inline]
pub unsafe fn two_const_unpack(expr: *const u8) -> Result<(bool, u32, Datum, bool), SiftError> {
    let (mut c_val, mut c_null, mut c_type, mut is_c, mut ke) =
        (0usize, true, 0i64, false, ptr::null_mut());
    unsafe {
        constant_fields(
            expr.cast_mut(),
            (&raw mut c_val).cast(),
            (&raw mut c_null).cast(),
            &mut ke,
            &mut c_type,
            &mut is_c,
        )
    }?;
    Ok((is_c, c_type as u32, c_val, c_null))
}

#[inline]
pub unsafe fn scope_need(sc: *mut HostScope) -> CSiftScopeNeedMask {
    let mut mask = CSiftScopeNeedMask::default();
    let mut eb = SiftErrBuf::uninit_header();
    unsafe {
        let _ = f2s_pg_entity_op(
            sc,
            EntityOp::MeasureMask,
            0,
            0,
            ScopeSpanC::ALL,
            (&raw mut mask).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            eb.as_mut_ptr(),
        );
    }
    mask
}

#[inline]
pub unsafe fn scope_close(sc: *mut HostScope) {
    if !sc.is_null() {
        let mut eb = SiftErrBuf::uninit_header();
        unsafe {
            let _ = f2s_pg_entity_op(
                sc,
                EntityOp::Close,
                0,
                0,
                ScopeSpanC::ALL,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                eb.as_mut_ptr(),
            );
        }
    }
}

#[inline]
unsafe fn scope_open_entity_op(
    op: EntityOp,
    flags: i64,
    nkeys: u32,
    span: ScopeSpanC,
    args: &mut [*mut u8],
    keys: *const i64,
) -> Result<*mut HostScope, SiftError> {
    call_host_init(ptr::null_mut::<u8>(), |out_sc, err| unsafe {
        f2s_pg_entity_op(
            ptr::null_mut(),
            op,
            flags,
            nkeys,
            span,
            args.as_mut_ptr().cast(),
            keys.cast_mut().cast(),
            ptr::from_mut(out_sc).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        )
    })
    .map(|p| p.cast())
}

pub unsafe fn scope_open_plan(
    rel: *mut HostRel,
    sp: *const u8,
    km: *mut u8,
    snap: *mut HostSnap,
    span: ScopeSpanC,
    keys: *const i64,
    nkeys: u32,
    measures: SiftMeasMaskC,
    need_dist: bool,
    want_dim_bins: bool,
) -> Result<*mut HostScope, SiftError> {
    let mut meas = measures;
    let mut args = [
        rel.cast(),
        sp.cast_mut(),
        km,
        snap.cast(),
        (&raw mut meas).cast(),
    ];
    let flags = i64::from(need_dist) | (i64::from(want_dim_bins) << 1);
    unsafe { scope_open_entity_op(EntityOp::Open, flags, nkeys, span, &mut args, keys) }
}

pub unsafe fn scope_open_storage(
    storage: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut HostSnap,
    excl_col: i32,
    keys: &i64,
    nkeys: u32,
    measures: SiftMeasMaskC,
    dim_mask: u32,
    need_dist: bool,
    need_bins: bool,
) -> Result<*mut HostScope, SiftError> {
    let mut meas = measures;
    let mut args = [
        storage.cast_mut().cast::<u8>(),
        snap.cast(),
        (&raw mut meas).cast(),
        dim_mask as usize as *mut u8,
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
        )
    }
}

pub unsafe fn scope_open_summary(
    rel: *mut HostRel,
    sp: *const u8,
    km: *mut u8,
    snap: *mut HostSnap,
    span: ScopeSpanC,
    keys: *const i64,
    nkeys: u32,
) -> Result<*mut HostScope, SiftError> {
    unsafe {
        let (info, aggs) = crate::f2::scope::exec::merge::read_scope_agg_items(sp.cast());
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
        let need_dist = super::abi::SpecView::from_ptr(sp.cast())
            .is_some_and(|v| v.has_agg_kind(true))
            || info.by_member
            || info.has_member_lookup;
        scope_open_plan(
            rel,
            sp,
            km,
            snap,
            span,
            keys,
            nkeys,
            SiftMeasMaskC::from_wire(measures),
            need_dist,
            want_dim_bins,
        )
    }
}
