//! Rust orchestration replacing the loops and multi-step PG sequences from
//! `f2_scope_pg_lin_leaf.c`, `f2_scope_pg_rel.c`, `f2_scope_pg_w4_leaf.c`,
//! and `f2_scope_pg_w6a_leaf.c`.

#![allow(unused_imports)]
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::{CSiftExtent, CSiftManifestScopeRef};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_mem_budget_bytes};
use crate::f2a_cube_ffi::abi::{SiftScopeMetaC, SiftScopePairMapC};
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::planner_ir_ffi::pl_cte_leaf::{p_list_free, p_list_len, p_list_nth_oid};

use super::super::dims_p1_ffi::CSiftScopeDimPlan;
use super::super::impact_members::{CSiftScopeMembers, sift_rs_f2b_member_finish};
use super::super::lineage_handoff_ffi::CSiftHandoffAffPart;
use super::super::lineage_remap_ffi::{CScopeGenerationRunV3, CSiftHandoffRemap};
use super::super::prebuilt_lineage_ffi::{CSiftLineageFoldBuf, CSiftLineageLog};
use super::super::refresh_budget::CSiftF2PartDiff;
use super::super::store_structs::{CGenMap, CSiftPart};
use super::super::w6_structs::{CDerivedLedger, CExtVec, CScopeHandoffPlan, CScopeStorageFull};
use super::leaves_a::{
    sift_pg_buffile_close, sift_pg_buffile_read_exact, sift_pg_buffile_write,
    sift_pg_mcxt_create_exact, sift_pg_mcxt_switch, sift_pg_rel_is_index, sift_pg_snap_unregister,
    sift_pg_w4_table_close_nolock, sift_pg_w6b_buffile_create_fs, sift_pg_w6b_buffile_open_fs,
};
use super::leaves_b::{sift_pg_f2_store_open, sift_pg_part_blocks, sift_pg_part_open};
use super::{
    F2ScopeArgs, host_try_copy, pg_a, pg_b, pg_err_a, pg_q, pg_q_p, sift_col_meta_read,
    sift_scope_am_pairs,
};

#[allow(unused_imports)]
use super::lin_ops::*;

pub(crate) unsafe fn sift_pg_w4_v3_remap_run(
    old: *const SiftScopeMetaC,
    diff: *const CSiftF2PartDiff,
    log: *const CSiftLineageLog,
    aff: *mut CSiftHandoffAffPart,
    naff: u32,
    naff_runs: u32,
    runs: *mut CScopeGenerationRunV3,
    read_bloom: u64,
    ok_out: *mut bool,
    out: *mut CSiftHandoffRemap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut part_to_aff: CGenMap = unsafe { core::mem::zeroed() };
    let mut retired_set = [0u64; 135]; // SiftU64Set (1080 bytes)
    let mut added_set = [0u64; 135];
    let st = unsafe {
        host_try_copy(
            || {
                super::super::slot_rt::sift_f2s_gen_map_init(&mut part_to_aff, naff.max(4));
                for a in 0..naff {
                    super::super::slot_rt::sift_f2s_gen_map_put(
                        &mut part_to_aff,
                        (*aff.add(a as usize)).part_id + 1,
                        a,
                    );
                }
            },
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let d = unsafe { &*diff };
    let st1 = unsafe {
        super::pg_u64set_op(
            4,
            retired_set.as_mut_ptr().cast(),
            u64::from(d.nretired.max(4)),
            err,
        )
    };
    if st1 != SiftStatus::Ok {
        return st1;
    }
    let st2 = unsafe {
        super::pg_u64set_op(
            4,
            added_set.as_mut_ptr().cast(),
            u64::from(d.nadded.max(4)),
            err,
        )
    };
    if st2 != SiftStatus::Ok {
        return st2;
    }
    for i in 0..d.nretired as usize {
        let st_r = unsafe {
            super::pg_u64set_op(5, retired_set.as_mut_ptr().cast(), *d.retired.add(i), err)
        };
        if st_r != SiftStatus::Ok {
            return st_r;
        }
    }
    for i in 0..d.nadded as usize {
        let mut aa = F2ScopeArgs::default();
        aa.u[0] = 5;
        aa.p[0] = added_set.as_mut_ptr().cast();
        aa.u[1] = unsafe { (*d.added.add(i)).part_gen };
        let st_a = unsafe { pg_b(31, &mut aa, err) };
        if st_a != SiftStatus::Ok {
            return st_a;
        }
    }
    let st3 = unsafe {
        host_try_copy(
            || {
                *ok_out = super::super::scope_lineage_api::sift_f2s_lineage_plan_remap(
                    old.cast(),
                    diff.cast(),
                    log.cast(),
                    aff.cast(),
                    naff,
                    naff_runs,
                    runs.cast(),
                    (&raw const part_to_aff).cast(),
                    retired_set.as_ptr().cast(),
                    added_set.as_ptr().cast(),
                    read_bloom,
                    out.cast(),
                );
            },
            err,
        )
    };
    unsafe {
        if !part_to_aff.gen_arr.is_null() {
            sift_host_free(part_to_aff.gen_arr.cast());
        }
        if !part_to_aff.val_arr.is_null() {
            sift_host_free(part_to_aff.val_arr.cast());
        }
        let mut f1 = F2ScopeArgs::default();
        f1.u[0] = 6;
        f1.p[0] = retired_set.as_mut_ptr().cast();
        let _ = pg_b(31, &mut f1, err);
        let mut f2 = F2ScopeArgs::default();
        f2.u[0] = 6;
        f2.p[0] = added_set.as_mut_ptr().cast();
        let _ = pg_b(31, &mut f2, err);
    }
    st3
}

pub(crate) unsafe fn sift_pg_w4_preagg_candidates(
    heap: *mut c_void,
    oids_out: *mut *mut u32,
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut oids: *mut c_void = ptr::null_mut();
    let st = unsafe {
        host_try_copy(
            || {
                oids = crate::f2e_f2agg_ffi::preagg_core_ffi::source::sift_preagg_stored_candidates(
                    heap,
                    0,
                    ptr::null(),
                );
            },
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let n = p_list_len(oids as usize as u64);
    let arr = if n > 0 {
        let p = unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                n * size_of::<u32>(),
                0,
                false,
                err,
            )
        }
        .cast::<u32>();
        if p.is_null() {
            p_list_free(oids as usize as u64);
            return SiftStatus::ErrOom;
        }
        for i in 0..n {
            unsafe { *p.add(i) = p_list_nth_oid(oids as usize as u64, i) };
        }
        p
    } else {
        ptr::null_mut()
    };
    p_list_free(oids as usize as u64);
    unsafe {
        *oids_out = arr;
        *n_out = n as i32;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_w4_preagg_pred_exact(
    derived: *mut c_void,
    scope_pred: *const c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut pa = F2ScopeArgs::default();
    pa.p[0] = derived;
    let st = unsafe { pg_b(2, &mut pa, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let pp = pa.p[1];
    if scope_pred.is_null() {
        unsafe { *ok_out = pp.is_null() };
        return SiftStatus::Ok;
    }
    if pp.is_null() {
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let mut a1 = F2ScopeArgs::default();
    a1.u[0] = 3;
    a1.p[0] = pp;
    a1.p[1] = scope_pred.cast_mut();
    let st1 = unsafe { pg_b(2, &mut a1, err) };
    if st1 != SiftStatus::Ok || a1.u[1] == 0 {
        unsafe { *ok_out = false };
        return st1;
    }
    let mut a2 = F2ScopeArgs::default();
    a2.u[0] = 3;
    a2.p[0] = scope_pred.cast_mut();
    a2.p[1] = pp;
    let st2 = unsafe { pg_b(2, &mut a2, err) };
    unsafe { *ok_out = st2 == SiftStatus::Ok && a2.u[1] != 0 };
    st2
}

pub(crate) unsafe fn sift_pg_w6a_validate_index_shape(
    index: *mut c_void,
    creating: bool,
    pred_attnos: *mut i16,
    max_attnos: i32,
    nattnos_out: *mut i32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *nattnos_out = 0;
        *ok_out = false;
    }
    let specs = unsafe { pg_q_p(20, 23, index) as usize as *const ScopeSpecsPrefix };
    let mut ea = F2ScopeArgs::default();
    ea.u[0] = 1;
    ea.p[0] = index;
    let st = unsafe { pg_b(2, &mut ea, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let exprs = ea.p[1];
    let mut pa = F2ScopeArgs::default();
    pa.p[0] = index;
    let st2 = unsafe { pg_b(2, &mut pa, err) };
    if st2 != SiftStatus::Ok {
        return st2;
    }
    let pred = pa.p[1];
    let nkey = unsafe { pg_q_p(20, 19, index) as i32 };
    let pairs = unsafe { sift_scope_am_pairs(index) };
    let mut pred_ok = true;
    if !pred.is_null() {
        let mut pok = F2ScopeArgs::default();
        pok.u[0] = 4;
        pok.p[0] = pred;
        let st3 = unsafe { pg_b(2, &mut pok, err) };
        if st3 != SiftStatus::Ok {
            return st3;
        }
        pred_ok = pok.u[1] != 0;
    }
    let reason: Option<&core::ffi::CStr> = if !exprs.is_null() || nkey > 2 {
        Some(c"Specify a member column and optionally a time column.")
    } else if pairs.is_null()
        || specs.is_null()
        || unsafe {
            (*specs).n != 1
                || !(*(*specs).s[0]).cols.is_null()
                || (*(*specs).s[0]).max_multiplicity != 0.0
        }
    {
        Some(c"Specify one pairs declaration.")
    } else if !pred_ok {
        Some(c"The predicate must use immutable built-in functions.")
    } else {
        None
    };
    if let Some(msg) = reason {
        if creating {
            return unsafe { pg_err_a(12, msg.as_ptr().cast(), ptr::null(), 0, 0, 0, err) };
        }
        return SiftStatus::Ok;
    }
    let mut atts: *mut i32 = ptr::null_mut();
    let mut nvars = 0i32;
    let st4 = unsafe { super::pred_ops::sift_pg_pull_var_attnos(pred, &mut atts, &mut nvars, err) };
    if st4 != SiftStatus::Ok {
        return st4;
    }
    let n = nvars.min(max_attnos).max(0) as usize;
    for i in 0..n {
        unsafe { *pred_attnos.add(i) = *atts.add(i) as i16 };
    }
    unsafe {
        *nattnos_out = n as i32;
        *ok_out = true;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_w6a_part_blocks_add(
    index: *mut c_void,
    hdr: u32,
    gen_val: u64,
    vec: *mut CExtVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cp: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_part_open(index, hdr, gen_val, 0, &mut cp, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut cb = 0i32;
    let mut cext: *mut CSiftExtent = ptr::null_mut();
    let st2 = unsafe { sift_pg_part_blocks(cp, &mut cb, &mut cext, err) };
    if st2 != SiftStatus::Ok {
        return st2;
    }
    for k in 0..cb.max(0) as usize {
        let e = unsafe { *cext.add(k) };
        let st3 = unsafe { super::leaves_b::sift_pg_w6a_ext_vec_add(vec, e.start, e.nblocks, err) };
        if st3 != SiftStatus::Ok {
            return st3;
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_w6a_part_blocks_init(
    _index: *mut c_void,
    part: *mut c_void,
    vec: *mut CExtVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut nb = 0i32;
    let mut base: *mut CSiftExtent = ptr::null_mut();
    let st = unsafe { sift_pg_part_blocks(part, &mut nb, &mut base, err) };
    if st == SiftStatus::Ok {
        unsafe {
            (*vec).ext = base.cast();
            (*vec).n = nb;
            (*vec).cap = nb;
        }
    }
    st
}

pub(crate) unsafe fn sift_pg_w6a_bridge_rel_flags(
    rel: *mut c_void,
    is_col_or_tbl_out: *mut bool,
    is_scoped_out: *mut bool,
    has_deps_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ok = unsafe { pg_q_p(20, 7, rel) != 0 };
    unsafe {
        *is_col_or_tbl_out = ok;
        *is_scoped_out = false;
        *has_deps_out = false;
    }
    if !ok {
        return SiftStatus::Ok;
    }
    let scoped = unsafe { pg_q_p(20, 22, rel) != 0 };
    unsafe { *is_scoped_out = scoped };
    if !scoped {
        let mut scopes: *mut c_void = ptr::null_mut();
        let st = unsafe {
            host_try_copy(
                || {
                    scopes = super::super::scope_lineage_api::sift_f2s_scope_dependents(rel);
                },
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe { *has_deps_out = !scopes.is_null() };
        p_list_free(scopes as usize as u64);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_w6a_bridge_part_extents<D>(
    rel: *mut c_void,
    part_id: u64,
    desc: *const D,
    dvext_out: *mut *mut CSiftExtent,
    ndv_out: *mut i32,
    blocks_out: *mut *mut CSiftExtent,
    nblocks_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *dvext_out = ptr::null_mut();
        *blocks_out = ptr::null_mut();
        *nblocks_out = 0;
    }
    let st = unsafe {
        host_try_copy(
            || {
                *ndv_out = crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_extents(
                    rel,
                    desc.cast(),
                    dvext_out.cast(),
                );
            },
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let d = unsafe { &*desc.cast::<CSiftPartDesc>() };
    // SIFT_PART_EXT_REMOTE = 1 << 0 (0x01)
    if (d.ext_flags & 1) == 0 {
        let mut part: *mut c_void = ptr::null_mut();
        let st2 = unsafe {
            super::leaves_b::sift_pg_part_open_desc(
                rel,
                (d as *const CSiftPartDesc).cast(),
                part_id as u32,
                &mut part,
                err,
            )
        };
        if st2 != SiftStatus::Ok {
            return st2;
        }
        if !unsafe { (*(part.cast::<CSiftPart>())).is_packed } {
            return unsafe { sift_pg_part_blocks(part, nblocks_out, blocks_out, err) };
        }
    }
    SiftStatus::Ok
}
