//! Shared thin wrappers over `f2s_pg_*` host leaf primitives (split from `cube_ops.rs`
//! so every call site stays concise and `<= 1000 LOC` with zero duplicated boilerplate).

use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostRel, HostScope, HostSnap, PgCustomScanState, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;

use crate::f2::scope::common::Datum;
use crate::f2::scope::store::hot_cache::CSiftScopeNeedMask;
use crate::shared::SiftMeasMaskC;

use super::abi::CSiftScopeStorage;
use crate::scope::exec::run::pg::f2s_pg_btree_op;
use crate::scope::exec::run::pg::f2s_pg_entity_op;
use crate::scope::exec::run::pg::f2s_pg_rel_op;
use crate::scope::exec::run::pg::f2s_pg_state_op;
use crate::scope::exec::run::pg::f2s_pg_two_op;

#[inline]
pub unsafe fn rel_open(
    oid: u32,
    is_table: bool,
    try_open: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut HostRel, SiftStatus> {
    let mut out = ptr::null_mut();
    let st = unsafe {
        f2s_pg_rel_op(
            0,
            oid,
            is_table,
            try_open,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            0,
            0,
            &mut out,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(out.cast())
    }
}

#[inline]
pub unsafe fn rel_close(rel: *mut HostRel, is_table: bool, unlock: bool) {
    if !rel.is_null() {
        let mut eb = SiftErrBuf::uninit_header();
        let _ = unsafe {
            f2s_pg_rel_op(
                1,
                0,
                is_table,
                unlock,
                rel,
                ptr::null_mut(),
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                eb.as_mut_ptr(),
            )
        };
    }
}

#[inline]
pub unsafe fn rel_info(rel: *mut HostRel) -> (bool, u32) {
    let (mut oid_d, mut is_tbl) = (0usize, 0i64);
    let mut eb = SiftErrBuf::uninit_header();
    let _ = unsafe {
        f2s_pg_rel_op(
            2,
            0,
            false,
            false,
            rel,
            ptr::null_mut(),
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut oid_d,
            &mut is_tbl,
            eb.as_mut_ptr(),
        )
    };
    (is_tbl != 0, oid_d as u32)
}

#[inline]
pub unsafe fn deconstruct_array_raw(
    arr: Datum,
    err: *mut SiftErrBuf,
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
    err: *mut SiftErrBuf,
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
    let _ = unsafe {
        f2s_pg_state_op(
            st_ptr,
            1,
            ptr::null_mut(),
            ptr::null_mut(),
            col,
            false,
            false,
            ptr::null_mut(),
            &mut typid,
            err,
        )
    };
    typid
}

#[inline]
pub unsafe fn push_row_raw(
    st_ptr: *mut PgCustomScanState,
    v: &mut [Datum],
    n: &mut [bool],
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe {
        f2s_pg_state_op(
            st_ptr,
            0,
            v.as_mut_ptr(),
            n.as_mut_ptr(),
            0,
            false,
            false,
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        )
    };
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
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, u32, bool), SiftStatus> {
    let (mut bctx, mut ktype, mut ok) = (ptr::null_mut(), 0u32, false);
    let st = unsafe {
        f2s_pg_btree_op(
            &mut bctx,
            0,
            oid,
            is_table,
            snap,
            0,
            ptr::null_mut(),
            rel.cast(),
            ptr::null_mut(),
            &mut ktype,
            &mut ok,
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok((bctx, ktype, ok))
    }
}

#[inline]
pub unsafe fn btree_eq_col(
    bctx: &mut *mut c_void,
    cd: Datum,
    slot: *mut c_void,
    att: i32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut eq = false;
    let st = unsafe {
        f2s_pg_btree_op(
            bctx,
            3,
            0,
            false,
            ptr::null_mut(),
            cd,
            ptr::null_mut(),
            slot,
            att as isize as *mut c_void,
            ptr::null_mut(),
            &mut eq,
            err,
        )
    };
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
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, bool), SiftStatus> {
    let (mut slot, mut hit) = (ptr::null_mut::<c_void>(), false);
    let st = unsafe {
        f2s_pg_btree_op(
            bctx,
            1,
            0,
            false,
            ptr::null_mut(),
            kdat,
            ptr::null_mut(),
            (&raw mut slot).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut hit,
            err,
        )
    };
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
    err: *mut SiftErrBuf,
) -> Result<(Datum, bool), SiftStatus> {
    let (mut val, mut isnull) = (0usize, false);
    let st = unsafe {
        f2s_pg_btree_op(
            bctx,
            2,
            0,
            use_slot,
            ptr::null_mut(),
            0,
            ec,
            es,
            (&raw mut val).cast(),
            ptr::null_mut(),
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
        let mut eb = SiftErrBuf::uninit_header();
        let _ = unsafe {
            f2s_pg_btree_op(
                bctx,
                4,
                0,
                false,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                eb.as_mut_ptr(),
            )
        };
    }
}

#[inline]
unsafe fn two_op_ptr(
    op: i32,
    a: *mut c_void,
    i0: i32,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut out = ptr::null_mut();
    let st = unsafe {
        f2s_pg_two_op(
            op,
            a,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            i0,
            0,
            0,
            &mut out,
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(out)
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
    let st = unsafe {
        f2s_pg_two_op(
            15,
            slot.cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            i0,
            i1,
            k0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(())
    }
}

#[inline]
pub unsafe fn two_ecxt_op(
    a: *mut c_void,
    i0: i32,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe { two_op_ptr(14, a, i0, err) }
}

#[inline]
pub unsafe fn two_store_of(
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe { two_op_ptr(0, index.cast(), 0, err) }
}

#[inline]
pub unsafe fn two_star_dim(
    star: *mut c_void,
    d: i32,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe { two_op_ptr(6, star, d, err) }
}

#[inline]
pub unsafe fn two_spine_next(
    spine_hash: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe { two_op_ptr(16, spine_hash, 1, err) }
}

#[inline]
pub unsafe fn two_base_type_ex(
    oid: u32,
    elem_mode: i32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let mut base_i = 0i64;
    let st = unsafe {
        f2s_pg_two_op(
            10,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            oid as i32,
            elem_mode,
            0,
            ptr::null_mut(),
            &mut base_i,
            ptr::null_mut(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(base_i as u32)
    }
}

#[inline]
pub unsafe fn two_base_type(oid: u32, err: *mut SiftErrBuf) -> Result<u32, SiftStatus> {
    unsafe { two_base_type_ex(oid, 0, err) }
}

#[inline]
pub unsafe fn two_cfg_meta_op(
    cfg: *mut c_void,
    store: *mut c_void,
    meta: *mut c_void,
    subop: i32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut ok = false;
    let st = unsafe {
        f2s_pg_two_op(
            13,
            cfg,
            store,
            meta,
            ptr::null_mut(),
            subop,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut ok,
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(ok)
    }
}

#[inline]
pub unsafe fn two_const_unpack(
    expr: *const c_void,
    err: *mut SiftErrBuf,
) -> Result<(bool, u32, Datum, bool), SiftStatus> {
    let (mut c_val, mut c_null, mut c_type, mut is_c, mut ke) =
        (0usize, true, 0i64, false, ptr::null_mut());
    let st = unsafe {
        f2s_pg_two_op(
            9,
            expr.cast_mut(),
            (&raw mut c_val).cast(),
            (&raw mut c_null).cast(),
            ptr::null_mut(),
            0,
            0,
            0,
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
        let _ = f2s_pg_entity_op(
            sc,
            13,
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
                12,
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
    op: i32,
    flags: i64,
    nkeys: u32,
    span: ScopeSpanC,
    args: &mut [*mut c_void],
    keys: *const i64,
    err: *mut SiftErrBuf,
) -> Result<*mut HostScope, SiftStatus> {
    let mut out_sc = ptr::null_mut::<c_void>();
    let st = unsafe {
        f2s_pg_entity_op(
            ptr::null_mut(),
            op,
            flags,
            nkeys,
            span,
            args.as_mut_ptr().cast(),
            keys.cast_mut().cast(),
            (&raw mut out_sc).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(out_sc.cast())
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn scope_open_plan(
    rel: *mut HostRel,
    sp: *const c_void,
    km: *mut c_void,
    snap: *mut HostSnap,
    span: ScopeSpanC,
    keys: *const i64,
    nkeys: u32,
    measures: SiftMeasMaskC,
    need_dist: bool,
    want_dim_bins: bool,
    err: *mut SiftErrBuf,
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
    unsafe { scope_open_entity_op(17, flags, nkeys, span, &mut args, keys, err) }
}

#[allow(clippy::too_many_arguments)]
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
    err: *mut SiftErrBuf,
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
    unsafe { scope_open_entity_op(18, packed, nkeys, ScopeSpanC::ALL, &mut args, keys, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn scope_open_summary(
    rel: *mut HostRel,
    sp: *const c_void,
    km: *mut c_void,
    snap: *mut HostSnap,
    span: ScopeSpanC,
    keys: *const i64,
    nkeys: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut HostScope, SiftStatus> {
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
    let need_dist = unsafe { super::abi::spec_has_agg_kind(sp.cast(), true) }
        || info.by_member
        || info.has_member_lookup;
    unsafe {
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
            err,
        )
    }
}
