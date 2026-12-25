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

pub(crate) unsafe fn sift_pg_collect_derived_list(
    rel: *mut c_void,
    preagg: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = ptr::null_mut() };
    let v = match unsafe { collect_derived_vec(rel, preagg, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut list: *mut c_void = ptr::null_mut();
    for o in v {
        let mut a = F2ScopeArgs::default();
        a.u[0] = 2;
        a.p[0] = (&raw mut list).cast();
        a.u[1] = u64::from(o);
        let st = unsafe { pg_b(3, &mut a, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    unsafe { *out = list };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_collect_derived_oids(
    rel: *mut c_void,
    preagg: bool,
    oids_out: *mut *mut u32,
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *oids_out = ptr::null_mut();
        *n_out = 0;
    }
    let v = match unsafe { collect_derived_vec(rel, preagg, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut nu = 0u32;
    let st = unsafe { super::pg_copy_slice_out(&v, oids_out, &mut nu, err) };
    if st == SiftStatus::Ok && !v.is_empty() {
        unsafe { *n_out = nu as i32 };
    }
    st
}

/// Subxact callback for `sift_pg_visit_derived_summary`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_lin_visit_cb(arg: *mut c_void) {
    let c = unsafe { &mut *arg.cast::<LinVisitCtx>() };
    let mut ix: *mut c_void = ptr::null_mut();
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(c.base, |eb| {
            super::leaves_b::sift_pg_w4_try_index_open(c.oid, &mut ix, eb)
        });
    }
    if ix.is_null() {
        return;
    }
    if !unsafe { super::leaves_a::sift_pg_index_ready_ok(ix) } {
        unsafe { super::leaves_a::sift_pg_w6b_index_close_share(ix) };
        return;
    }
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ix, |eb| {
            super::leaves_a::sift_pg_horizon_vac_begin(ix, eb)
        });
    }
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        host_try_copy(
            || {
                let stg = CScopeStorageFull {
                    base: c.base,
                    summaries: ix,
                    _pad0: 0,
                    build: ptr::null_mut(),
                    publication_cost: 0,
                };
                let mut sm: SiftScopeMetaC = core::mem::zeroed();
                if super::super::scope_storage_api::sift_scope_storage_open(
                    (&raw const stg).cast(),
                    0,
                    (&raw mut sm).cast(),
                    1,
                ) {
                    if let Some(f) = c.func {
                        f((&raw const sm).cast(), c.arg);
                    }
                    crate::f2a_cube_ffi::route_api::object::sift_scope_meta_close(&mut sm);
                }
                c.ok = true;
            },
            &mut eb,
        )
    };
    unsafe {
        let _ = pg_q_p(25, 12, ix);
        super::leaves_a::sift_pg_w6b_index_close_share(ix);
    }
    if st != SiftStatus::Ok {
        unsafe {
            crate::r3_f2_pc_ffi::pg_rs_call(ix, |out| {
                *out = eb;
                st
            })
        };
    }
}

pub(crate) unsafe fn sift_pg_visit_derived_summary(
    base: *mut c_void,
    oid: u32,
    func: Option<unsafe extern "C" fn(*const c_void, *mut c_void)>,
    arg: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ok_out = false };
    let mut ctx = LinVisitCtx {
        base,
        oid,
        func,
        arg,
        ok: false,
    };
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.u[2] = u64::from(oid);
    a.p[0] = (&raw mut ctx).cast();
    a.p[1] = base;
    a.p[2] = c"derived scope index %s failed to report references during cleanup of \"%s\"; retaining bridge and lineage".as_ptr().cast_mut().cast();
    let st = unsafe { pg_b(31, &mut a, err) };
    if st == SiftStatus::Ok && a.u[3] == 0 {
        unsafe { *ok_out = ctx.ok };
    }
    st
}

/// Subxact callback for `sift_pg_probe_preagg_floor`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_preagg_floor_cb(arg: *mut c_void) {
    let c = unsafe { &mut *arg.cast::<PreaggFloorCtx>() };
    let mut ix: *mut c_void = ptr::null_mut();
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            super::leaves_b::sift_pg_w4_try_index_open(c.oid, &mut ix, eb)
        });
    }
    if ix.is_null() {
        return;
    }
    if unsafe { pg_q_p(20, 24, ix) != 0 } {
        c.q = true;
    } else if unsafe { pg_q_p(20, 25, ix) != 0 } {
        let mut ga = F2ScopeArgs::default();
        ga.u[0] = 11;
        ga.p[0] = ix;
        unsafe { crate::r3_f2_pc_ffi::pg_rs_call(ix, |eb| pg_a(30, &mut ga, eb)) };
        let g = ga.u[1] != 0;
        let mut im: SiftColMetaPageData = unsafe { core::mem::zeroed() };
        let mut l: crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedLedger =
            unsafe { core::mem::zeroed() };
        unsafe {
            crate::r3_f2_pc_ffi::pg_rs_call(ix, |eb| {
                host_try_copy(
                    || {
                        im = sift_col_meta_read(ix);
                        crate::f2c_preagg_derived_ffi::derived_ledger_api::epochs::sift_derived_ledger_read(
                            ix,
                            (&raw const im).cast(),
                            (&raw mut l).cast(),
                            true,
                        );
                    },
                    eb,
                )
            });
            let mut ug = F2ScopeArgs::default();
            ug.u[0] = 13;
            ug.p[0] = ix;
            ug.u[1] = u64::from(g);
            let _ = pg_q(25, &mut ug);
        }
        c.sv = l.header.synced_base_manifest_version;
        c.ack = l.corr_ack_seq;
        // SIFT_F24_LOGICAL_LINEAGE = 1 << 9 (0x200) -> check actual value from sift_f2_wire!
        c.hl = (im.common.compat_flags & sift_f2_wire::caps::SIFT_F24_LOGICAL_LINEAGE) != 0;
        c.ok = true;
    }
    unsafe { super::leaves_a::sift_pg_w6b_index_close_share(ix) };
}

pub(crate) unsafe fn sift_pg_probe_preagg_floor(
    base: *mut c_void,
    oid: u32,
    sv_out: *mut u64,
    ack_out: *mut u64,
    hl_out: *mut bool,
    q_out: *mut bool,
    ok_out: *mut bool,
    err_warn_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *sv_out = 0;
        *ack_out = 0;
        *hl_out = false;
        *q_out = false;
        *ok_out = false;
        *err_warn_out = false;
    }
    let mut ctx = PreaggFloorCtx {
        oid,
        sv: 0,
        ack: 0,
        hl: false,
        q: false,
        ok: false,
    };
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.u[1] = 1;
    a.u[2] = u64::from(oid);
    a.p[0] = (&raw mut ctx).cast();
    a.p[1] = base;
    a.p[2] = c"derived index %s failed to report synced version during lineage prune of \"%s\"; holding retention floor".as_ptr().cast_mut().cast();
    let st = unsafe { pg_b(31, &mut a, err) };
    if st == SiftStatus::Ok {
        if a.u[3] != 0 {
            unsafe { *err_warn_out = true };
        } else {
            unsafe {
                *sv_out = ctx.sv;
                *ack_out = ctx.ack;
                *hl_out = ctx.hl;
                *q_out = ctx.q;
                *ok_out = ctx.ok;
            }
        }
    }
    st
}

/* ---- Members / Cur / W4 / W6A Orchestration ---- */

pub(crate) unsafe fn sift_pg_key_members_run(
    heap: *mut c_void,
    index: *mut c_void,
    summary: *mut c_void,
    ord: i32,
    snap: *mut c_void,
    km: *mut c_void,
    keys: *const i64,
    nkeys: u32,
    member_type: u32,
    by_key: bool,
    out: *mut CSiftScopeMembers,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut store: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_f2_store_open(index, &mut store, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let owner = if summary.is_null() { index } else { summary };
    let storage = CScopeStorageFull {
        base: index,
        summaries: owner,
        _pad0: 0,
        build: ptr::null_mut(),
        publication_cost: 0,
    };
    let mut cur = F2ScopeArgs::default();
    cur.u[0] = 18;
    let cur_cx = unsafe {
        pg_q(1, &mut cur);
        cur.p[0]
    };
    let mut cx: *mut c_void = ptr::null_mut();
    let st2 =
        unsafe { sift_pg_mcxt_create_exact(cur_cx, c"sift scope members".as_ptr(), &mut cx, err) };
    if st2 != SiftStatus::Ok {
        return st2;
    }
    let old = unsafe { sift_pg_mcxt_switch(cx) };
    let groups = if by_key { nkeys } else { 1 };
    let share = (unsafe { sift_host_mem_budget_bytes(0, 1, 1) } / 4).max(64 * 1024);
    unsafe { ptr::write_bytes(out, 0, groups as usize) };
    let mut r: MemberReadFull = unsafe { core::mem::zeroed() };
    r.out = out;
    r.keys = keys;
    r.nkeys = nkeys;
    r.by_key = by_key;
    r.limit = (share / (size_of::<usize>() + size_of::<u32>())).min((u32::MAX - 1) as usize) as u32;
    let mut ma = F2ScopeArgs::default();
    ma.u[0] = 4;
    ma.p[0] = (&raw mut r.mem).cast();
    ma.p[1] = c"agg_scope_dedup".as_ptr().cast_mut().cast();
    ma.p[2] = cx;
    ma.u[1] = share as u64;
    let st3 = unsafe { pg_a(11, &mut ma, err) };
    if st3 != SiftStatus::Ok {
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        return st3;
    }
    let mut sa = F2ScopeArgs::default();
    sa.u[0] = 13;
    sa.u[1] = (share / 16) as u64;
    let st4 = unsafe { pg_a(22, &mut sa, err) };
    if st4 != SiftStatus::Ok {
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        return st4;
    }
    r.rows = sa.p[0];
    let mut sc: super::super::cfg_structs::CScopeCfgFull = unsafe { core::mem::zeroed() };
    let st5 = unsafe {
        host_try_copy(
            || {
                super::super::scope_open_rt::sift_f2s_storage_cfg(
                    (&raw const storage).cast(),
                    store.cast(),
                    ord,
                    &mut sc,
                );
                let mem = super::super::scope_ops_api::sift_f2s_mem_open(
                    heap,
                    owner,
                    store.cast(),
                    (&raw const sc).cast(),
                    false,
                );
                r.map = super::super::mem_replace::sift_f2s_mem_map(mem);
            },
            err,
        )
    };
    if st5 != SiftStatus::Ok {
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        return st5;
    }
    if nkeys > 0 {
        let mut scratch: *mut c_void = ptr::null_mut();
        let st6 = unsafe {
            sift_pg_mcxt_create_exact(cx, c"sift member cursor".as_ptr(), &mut scratch, err)
        };
        if st6 != SiftStatus::Ok {
            let _ = unsafe { sift_pg_mcxt_switch(old) };
            return st6;
        }
        let _ = unsafe { sift_pg_mcxt_switch(scratch) };
        let st7 = unsafe {
            host_try_copy(
                || {
                    super::super::twohop_rt::sift_f2s_read_members(
                        (&raw mut r).cast(),
                        heap,
                        owner,
                        sc.spec,
                        snap,
                        km,
                    );
                },
                err,
            )
        };
        let _ = unsafe { sift_pg_mcxt_switch(cx) };
        let mut da = F2ScopeArgs::default();
        da.u[0] = 5;
        da.p[0] = scratch;
        let _ = unsafe { pg_a(10, &mut da, err) };
        if st7 != SiftStatus::Ok {
            let _ = unsafe { sift_pg_mcxt_switch(old) };
            return st7;
        }
    }
    let st8 = unsafe { sift_rs_f2b_member_finish((&raw mut r).cast(), member_type, groups, err) };
    let mut ua = F2ScopeArgs::default();
    ua.u[0] = 5;
    ua.p[0] = (&raw mut r.mem).cast();
    let _ = unsafe { pg_a(11, &mut ua, err) };
    let mut ca = F2ScopeArgs::default();
    ca.u[0] = 14;
    ca.p[0] = r.rows;
    let _ = unsafe { pg_a(22, &mut ca, err) };
    let mut ea = F2ScopeArgs::default();
    ea.u[0] = 6;
    ea.p[0] = (&raw mut r.mem).cast();
    let _ = unsafe { pg_a(11, &mut ea, err) };
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    st8
}

pub(crate) unsafe fn sift_pg_cur_delta_and_bloom(
    base: *mut c_void,
    index: *mut c_void,
    meta: *const c_void,
    plan: *const c_void,
    delta_only_out: *mut bool,
    bloom_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *delta_only_out = false;
        *bloom_out = 0;
        host_try_copy(
            || {
                let d_only = super::super::cur_rt::sift_f2s_delta_only(
                    base,
                    index,
                    meta.cast(),
                    plan.cast(),
                );
                *delta_only_out = d_only;
                if !d_only {
                    let stg = CScopeStorageFull {
                        base,
                        summaries: index,
                        _pad0: 0,
                        build: ptr::null_mut(),
                        publication_cost: 0,
                    };
                    let store = crate::f2_storage::store::sift_f2_store_open(base);
                    let mut cfg: super::super::cfg_structs::CScopeCfgFull = core::mem::zeroed();
                    super::super::scope_open_rt::sift_f2s_storage_cfg(
                        (&raw const stg).cast(),
                        store.cast(),
                        0,
                        &mut cfg,
                    );
                    *bloom_out = super::super::cur_rt::sift_f2s_read_bloom(
                        base,
                        store.cast(),
                        &cfg,
                        ptr::null_mut(),
                    );
                }
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_cur_lineage_handoff_extra(
    base: *mut c_void,
    meta: *const c_void,
    diff: *const CSiftF2PartDiff,
    bloom: u64,
    ok_out: *mut bool,
    extra_gens_out: *mut *mut u64,
    nextra_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (mut ok, mut hplan) = (false, unsafe { core::mem::zeroed::<HandoffPlanPrefix>() });
    unsafe {
        (*ok_out, *extra_gens_out, *nextra_out) = (false, ptr::null_mut(), 0);
    }
    let st = unsafe {
        host_try_copy(
            || {
                ok = super::super::handoff_exec_rt::sift_f2s_lineage_plan_handoff(
                    base,
                    meta.cast(),
                    diff.cast(),
                    bloom,
                    true,
                    (&raw mut hplan).cast(),
                );
            },
            err,
        )
    };
    if st != SiftStatus::Ok || !ok {
        return st;
    }
    unsafe {
        *ok_out = true;
        *nextra_out = hplan.nextra_added;
    }
    if hplan.nextra_added > 0 {
        let n = hplan.nextra_added as usize;
        let gens = match unsafe { super::pg_alloc_raw::<u64>(n, false, err) } {
            Ok(p) => p,
            Err(st) => {
                unsafe {
                    super::super::handoff_exec_rt::sift_f2s_lineage_plan_free(
                        (&raw mut hplan).cast(),
                    )
                };
                return st;
            }
        };
        for i in 0..n {
            unsafe { *gens.add(i) = (*hplan.extra_added.add(i)).part_gen };
        }
        unsafe { *extra_gens_out = gens };
    }
    unsafe { super::super::handoff_exec_rt::sift_f2s_lineage_plan_free((&raw mut hplan).cast()) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_cur_lock_and_edits(
    index: *mut c_void,
    meta: *const c_void,
    max_edits: u32,
    busy_out: *mut bool,
    have_snap_out: *mut bool,
    ok_out: *mut bool,
    keys_out: *mut *mut i64,
    nkeys_out: *mut u32,
    edits_out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *busy_out = false;
        *have_snap_out = false;
        *ok_out = false;
        *keys_out = ptr::null_mut();
        *nkeys_out = 0;
        *edits_out = ptr::null_mut();
    }
    let mut locks: *mut c_void = ptr::null_mut();
    let mut locked = false;
    let st = unsafe {
        super::probe_ops::sift_pg_w5b_scope_tables_lock_nowait(
            index,
            0,
            &mut locks,
            &mut locked,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if !locked {
        unsafe { *busy_out = true };
        return SiftStatus::Ok;
    }
    let mut snap: *mut c_void = ptr::null_mut();
    let st2 = unsafe {
        host_try_copy(
            || {
                snap = super::super::cur_rt::sift_f2s_fresh_snapshot();
            },
            err,
        )
    };
    if st2 != SiftStatus::Ok {
        unsafe { super::probe_ops::sift_pg_w5b_scope_tables_unlock(locks) };
        return st2;
    }
    if !snap.is_null() {
        unsafe { *have_snap_out = true };
        let mut changed: super::super::twohop_rt::CConnKeysFull = unsafe { core::mem::zeroed() };
        let st3 = unsafe {
            host_try_copy(
                || {
                    *ok_out = super::super::cur_rt::sift_f2s_refresh_edits(
                        index,
                        0,
                        meta.cast(),
                        snap,
                        max_edits,
                        &mut changed,
                        edits_out,
                        false,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                },
                err,
            )
        };
        if st3 == SiftStatus::Ok && unsafe { *ok_out } && changed.n > 0 {
            let bytes = (changed.n as usize) * size_of::<i64>();
            let kp =
                unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, false, err) }
                    .cast::<i64>();
            if kp.is_null() {
                unsafe {
                    crate::r3_f1_bm_ffi::conn::sift_conn_keys_free((&raw mut changed).cast());
                    sift_pg_snap_unregister(snap);
                    super::probe_ops::sift_pg_w5b_scope_tables_unlock(locks);
                }
                return SiftStatus::ErrOom;
            }
            unsafe {
                ptr::copy_nonoverlapping(changed.keys, kp, changed.n as usize);
                *keys_out = kp;
                *nkeys_out = changed.n;
            }
        }
        unsafe {
            crate::r3_f1_bm_ffi::conn::sift_conn_keys_free((&raw mut changed).cast());
            sift_pg_snap_unregister(snap);
        }
        if st3 != SiftStatus::Ok {
            unsafe { super::probe_ops::sift_pg_w5b_scope_tables_unlock(locks) };
            return st3;
        }
    }
    unsafe { super::probe_ops::sift_pg_w5b_scope_tables_unlock(locks) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_w4_scope_ready_check(
    rel: *mut c_void,
    ord: i32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let spec = unsafe { super::leaves_a::sift_pg_scope_spec_at(rel, ord) };
    let mut pairs: *mut c_void = ptr::null_mut();
    let mut a = 0i16;
    let mut b = 0i16;
    let mut btree = 0u32;
    let st = unsafe {
        super::leaves_b::sift_pg_w5b_rel_index(
            rel, rel, spec, &mut pairs, &mut a, &mut b, &mut btree, err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut ok = btree != 0;
    if ok {
        let mut qa = F2ScopeArgs::default();
        qa.u[0] = 16;
        qa.p[0] = pairs;
        qa.i[0] = i64::from(a);
        let _ = unsafe { pg_q(20, &mut qa) };
        let ta = qa.u[1] as u32;
        let mut qb = F2ScopeArgs::default();
        qb.u[0] = 16;
        qb.p[0] = pairs;
        qb.i[0] = i64::from(b);
        let _ = unsafe { pg_q(20, &mut qb) };
        let tb = qb.u[1] as u32;
        ok = super::super::pairs_probe_ffi::sift_f2s_int_type(ta)
            && super::super::pairs_probe_ffi::sift_f2s_int_type(tb);
        unsafe { sift_pg_w4_table_close_nolock(pairs) };
    }
    if ok {
        let mut ja = F2ScopeArgs::default();
        ja.u[0] = 11;
        ja.p[0] = rel;
        ja.i[0] = i64::from(ord);
        let st2 = unsafe { pg_b(2, &mut ja, err) };
        if st2 != SiftStatus::Ok {
            return st2;
        }
        ok = ja.u[1] != 0;
    }
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}
