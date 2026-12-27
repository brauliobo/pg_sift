//! Rust orchestration replacing the loops and multi-step PG sequences from
//! `f2_scope_pg_lin_leaf.c`, `f2_scope_pg_rel.c`, `f2_scope_pg_w4_leaf.c`,
//! and `f2_scope_pg_w6a_leaf.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::c_host::sift_host_mem_budget_bytes;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC};

use super::super::impact_members::{CScopeMemberArrays, sift_rs_f2b_member_finish};
use super::super::refresh_budget::CSiftF2PartDiff;
use super::super::store_abi::CScopeStorageFull;
use super::part_manifest::sift_pg_f2_store_open;
use super::phase_stats::{
    sift_pg_mcxt_create_exact, sift_pg_mcxt_switch, sift_pg_snap_unregister,
    sift_pg_w4_table_close_nolock,
};
use super::{host_try_copy, sift_col_meta_read};

use super::lin_ops::*;

pub(crate) unsafe fn sift_pg_collect_derived_list(
    rel: *mut HostRel,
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
        crate::try_status!(unsafe {
            super::pg_storage::sift_f2s_pg_lappend_oid((&raw mut list).cast(), u64::from(o), err)
        });
    }
    unsafe { *out = list };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_collect_derived_oids(
    rel: *mut HostRel,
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
    let mut ix: *mut HostRel = ptr::null_mut();
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(c.base.cast(), |eb| {
            super::part_manifest::sift_pg_w4_try_index_open(c.oid, &mut ix, eb)
        });
    }
    if ix.is_null() {
        return;
    }
    if !unsafe { super::phase_stats::sift_pg_index_ready_ok(ix.cast()) } {
        unsafe { super::phase_stats::sift_pg_w6b_index_close_share(ix.cast()) };
        return;
    }
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(ix.cast(), |eb| {
            super::phase_stats::sift_pg_horizon_vac_begin(ix.cast(), eb)
        });
    }
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        host_try_copy(&mut eb, || {
            let stg = CScopeStorageFull {
                base: c.base,
                summaries: ix.cast(),
                summary_gen: 0,
                build: ptr::null_mut(),
                publication_cost: 0,
            };
            let mut sm: SiftScopeMetaC = core::mem::zeroed();
            if super::super::storage_api::sift_scope_storage_open(
                (&raw const stg).cast(),
                0,
                (&raw mut sm).cast(),
                1,
            ) {
                if let Some(f) = c.func {
                    f((&raw const sm).cast(), c.arg);
                }
                crate::f2::cube::route_api::object::sift_scope_meta_close(&mut sm);
            }
            c.ok = true;
        })
    };
    unsafe {
        let _ = super::pg_reads::sift_f2s_pg_horizon_vacuum_read_end(ix.cast());
        super::phase_stats::sift_pg_w6b_index_close_share(ix);
    }
    if st != SiftStatus::Ok {
        unsafe {
            sift_pg_base::pg::frame::pg_rs_call(ix.cast(), |out| {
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
    let (st, a_u3) = unsafe { run_lineage_subxact((&raw mut ctx).cast(), base, 0, oid, err) };
    if st == SiftStatus::Ok && a_u3 == 0 {
        unsafe { *ok_out = ctx.ok };
    }
    st
}

/// Subxact callback for `sift_pg_probe_preagg_floor`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_preagg_floor_cb(arg: *mut c_void) {
    let c = unsafe { &mut *arg.cast::<PreaggFloorCtx>() };
    let mut ix: *mut HostRel = ptr::null_mut();
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            super::part_manifest::sift_pg_w4_try_index_open(c.oid, &mut ix, eb)
        });
    }
    if ix.is_null() {
        return;
    }
    if unsafe { super::pg_reads::sift_f2s_pg_index_quarantined(ix.cast()) != 0 } {
        c.q = true;
    } else if unsafe {
        super::pg_reads::sift_f2s_pg_index_ready_sift_rs_f2b_preagg_floor_cb(ix.cast()) != 0
    } {
        let mut ga_u1: u64 = 0;
        unsafe {
            sift_pg_base::pg::frame::pg_rs_call(ix, |eb| {
                super::pg_access::sift_f2s_pg_horizon_read_guard(ix.cast(), &raw mut ga_u1, eb)
            })
        };
        let g = ga_u1 != 0;
        let mut im: SiftColMetaPageData = unsafe { core::mem::zeroed() };
        let mut l: crate::f2::preagg::derived_abi::SiftDerivedLedger =
            unsafe { core::mem::zeroed() };
        unsafe {
            sift_pg_base::pg::frame::pg_rs_call(ix.cast(), |eb| {
                host_try_copy(eb, || {
                    im = sift_col_meta_read(ix.cast());
                    crate::f2::preagg::derived_ledger_api::epochs::sift_derived_ledger_read(
                        ix.cast(),
                        (&raw const im).cast(),
                        (&raw mut l).cast(),
                        true,
                    );
                })
            });

            let _ = super::pg_reads::sift_f2s_pg_horizon_read_unguard(ix.cast(), u64::from(g));
        }
        c.sv = l.header.synced_base_manifest_version;
        c.ack = l.corr_ack_seq;
        // SIFT_F24_LOGICAL_LINEAGE = 1 << 9 (0x200) -> check actual value from sift_f2_wire!
        c.hl = (im.common.compat_flags & sift_f2_wire::caps::SIFT_F24_LOGICAL_LINEAGE) != 0;
        c.ok = true;
    }
    unsafe { super::phase_stats::sift_pg_w6b_index_close_share(ix.cast()) };
}

pub(crate) unsafe fn sift_pg_probe_preagg_floor(
    base: *mut c_void,
    oid: u32,
    sv_out: &mut u64,
    ack_out: &mut u64,
    hl_out: &mut bool,
    q_out: &mut bool,
    ok_out: &mut bool,
    err_warn_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *sv_out = 0;
    *ack_out = 0;
    *hl_out = false;
    *q_out = false;
    *ok_out = false;
    *err_warn_out = false;
    let mut ctx = PreaggFloorCtx {
        oid,
        sv: 0,
        ack: 0,
        hl: false,
        q: false,
        ok: false,
    };
    let (st, a_u3) = unsafe { run_lineage_subxact((&raw mut ctx).cast(), base, 1, oid, err) };
    if st == SiftStatus::Ok {
        if a_u3 != 0 {
            *err_warn_out = true;
        } else {
            *sv_out = ctx.sv;
            *ack_out = ctx.ack;
            *hl_out = ctx.hl;
            *q_out = ctx.q;
            *ok_out = ctx.ok;
        }
    }
    st
}

/* ---- Members / Cur / W4 / W6A Orchestration ---- */

pub(crate) unsafe fn sift_pg_key_members_run(
    heap: *mut HostRel,
    index: *mut HostRel,
    summary: *mut c_void,
    ord: i32,
    snap: *mut c_void,
    km: *mut c_void,
    keys: *const i64,
    nkeys: u32,
    member_type: u32,
    by_key: bool,
    out: *mut CScopeMemberArrays,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut store: *mut c_void = ptr::null_mut();
    crate::try_status!(unsafe { sift_pg_f2_store_open(index, &mut store, err) });
    let owner = if summary.is_null() {
        index
    } else {
        summary.cast()
    };
    let storage = CScopeStorageFull {
        base: index.cast(),
        summaries: owner.cast(),
        summary_gen: 0,
        build: ptr::null_mut(),
        publication_cost: 0,
    };
    let cur_cx = unsafe { super::pg_reads::sift_f2s_pg_current_memory_context() };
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

    let st3 = unsafe {
        super::pg_access::sift_f2s_pg_mem_init_sub(
            (&raw mut r.mem).cast(),
            c"agg_scope_dedup".as_ptr().cast_mut().cast(),
            cx,
            share as u64,
            err,
        )
    };
    if st3 != SiftStatus::Ok {
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        return st3;
    }
    let mut sa_p0: *mut c_void = core::ptr::null_mut();
    let st4 = unsafe {
        super::pg_access::sift_f2s_pg_spool_budget((share / 16) as u64, &raw mut sa_p0, err)
    };
    if st4 != SiftStatus::Ok {
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        return st4;
    }
    r.rows = sa_p0;
    let mut sc: super::super::cfg_structs::CScopeCfgFull = unsafe { core::mem::zeroed() };
    let st5 = unsafe {
        host_try_copy(err, || {
            super::super::scope_open_rt::sift_f2s_storage_cfg(
                (&raw const storage).cast(),
                store.cast(),
                ord,
                &mut sc,
            );
            let mem = super::super::ops_api::sift_f2s_mem_open(
                heap,
                owner,
                store.cast(),
                (&raw const sc).cast(),
                false,
            );
            r.map = super::super::mem_replace::sift_f2s_mem_map(mem);
        })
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
            host_try_copy(err, || {
                super::super::twohop_rt::sift_f2s_read_members(
                    (&raw mut r).cast(),
                    heap,
                    owner,
                    sc.spec,
                    snap,
                    km,
                );
            })
        };
        let _ = unsafe { sift_pg_mcxt_switch(cx) };

        let _ = unsafe { super::pg_access::sift_f2s_pg_memory_context_delete(scratch, err) };
        if st7 != SiftStatus::Ok {
            let _ = unsafe { sift_pg_mcxt_switch(old) };
            return st7;
        }
    }
    let st8 = unsafe { sift_rs_f2b_member_finish((&raw mut r).cast(), member_type, groups, err) };
    let mut ua_u1: u64 = 0;
    let _ = unsafe {
        super::pg_access::sift_f2s_pg_mem_used_fuse_par_merge_worker(
            (&raw mut r.mem).cast(),
            &raw mut ua_u1,
            err,
        )
    };

    let _ = unsafe { super::pg_access::sift_f2s_pg_spool_close(r.rows, err) };

    let _ = unsafe { super::pg_access::sift_f2s_pg_mem_end((&raw mut r.mem).cast(), err) };
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    st8
}

pub(crate) unsafe fn sift_pg_cur_delta_and_bloom(
    base: *mut c_void,
    index: *mut HostRel,
    meta: *const c_void,
    plan: *const c_void,
    delta_only_out: *mut bool,
    bloom_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *delta_only_out = false;
        *bloom_out = 0;
        host_try_copy(err, || {
            let d_only =
                super::super::cur_rt::sift_f2s_delta_only(base, index, meta.cast(), plan.cast());
            *delta_only_out = d_only;
            if !d_only {
                let stg = CScopeStorageFull {
                    base,
                    summaries: index.cast(),
                    summary_gen: 0,
                    build: ptr::null_mut(),
                    publication_cost: 0,
                };
                let store = crate::host::sift_f2_store_open(base.cast());
                let mut cfg: super::super::cfg_structs::CScopeCfgFull = core::mem::zeroed();
                super::super::scope_open_rt::sift_f2s_storage_cfg(
                    (&raw const stg).cast(),
                    store.cast(),
                    0,
                    &mut cfg,
                );
                *bloom_out = super::super::cur_rt::sift_f2s_read_bloom(
                    base.cast(),
                    store.cast(),
                    &cfg,
                    ptr::null_mut(),
                );
            }
        })
    }
}

pub(crate) unsafe fn sift_pg_cur_lineage_handoff_extra(
    base: *mut c_void,
    meta: *const c_void,
    diff: *const CSiftF2PartDiff,
    bloom: u64,
    ok_out: &mut bool,
    extra_gens_out: *mut *mut u64,
    nextra_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (mut ok, mut hplan) = (false, unsafe { core::mem::zeroed::<HandoffPlanPrefix>() });
    unsafe {
        (*ok_out, *extra_gens_out, *nextra_out) = (false, ptr::null_mut(), 0);
    }
    let st = unsafe {
        host_try_copy(err, || {
            ok = super::super::handoff_exec_rt::sift_f2s_lineage_plan_handoff(
                base.cast(),
                meta.cast(),
                diff.cast(),
                bloom,
                true,
                (&raw mut hplan).cast(),
            );
        })
    };
    if st != SiftStatus::Ok || !ok {
        return st;
    }
    *ok_out = true;
    *nextra_out = hplan.nextra_added;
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
    index: *mut HostRel,
    meta: *const c_void,
    max_edits: u32,
    busy_out: &mut bool,
    have_snap_out: &mut bool,
    ok_out: &mut bool,
    keys_out: *mut *mut i64,
    nkeys_out: &mut u32,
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
    crate::try_status!(unsafe {
        super::probe_ops::sift_pg_w5b_scope_tables_lock_nowait(
            index,
            0,
            &mut locks,
            &mut locked,
            err,
        )
    });
    if !locked {
        *busy_out = true;
        return SiftStatus::Ok;
    }
    let mut snap: *mut c_void = ptr::null_mut();
    let st2 = unsafe {
        host_try_copy(err, || {
            snap = super::super::cur_rt::sift_f2s_fresh_snapshot();
        })
    };
    if st2 != SiftStatus::Ok {
        unsafe { super::probe_ops::sift_pg_w5b_scope_tables_unlock(locks) };
        return st2;
    }
    if !snap.is_null() {
        *have_snap_out = true;
        let mut changed: super::super::twohop_rt::CConnKeysFull = unsafe { core::mem::zeroed() };
        let st3 = unsafe {
            host_try_copy(err, || {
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
                )
            })
        };
        if st3 == SiftStatus::Ok && *ok_out && changed.n > 0 {
            let bytes = (changed.n as usize) * size_of::<i64>();
            let kp = unsafe { crate::f2::scope::store::common::host_alloc_cur(bytes, false, err) }
                .cast::<i64>();
            if kp.is_null() {
                unsafe {
                    crate::host::sift_conn_keys_free((&raw mut changed).cast());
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
            crate::host::sift_conn_keys_free((&raw mut changed).cast());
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
    rel: *mut HostRel,
    ord: i32,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let spec = unsafe { super::phase_stats::sift_pg_scope_spec_at(rel, ord) };
    let mut pairs: *mut HostRel = ptr::null_mut();
    let mut a = 0i16;
    let mut b = 0i16;
    let mut btree = 0u32;
    crate::try_status!(unsafe {
        super::part_manifest::sift_pg_w5b_rel_index(
            rel, rel, spec, &mut pairs, &mut a, &mut b, &mut btree, err,
        )
    });
    let mut ok = btree != 0;
    if ok {
        let ta = unsafe { super::probe_ops::rel_attr_meta(pairs, a) }.typid;
        let tb = unsafe { super::probe_ops::rel_attr_meta(pairs, b) }.typid;
        ok = super::super::pairs_probe::sift_f2s_int_type(ta)
            && super::super::pairs_probe::sift_f2s_int_type(tb);
        unsafe { sift_pg_w4_table_close_nolock(pairs.cast()) };
    }
    if ok {
        let mut ja_u1: u64 = 0;
        crate::try_status!(unsafe {
            super::pg_storage::sift_f2s_pg_scope_has_journal(
                i64::from(ord),
                rel.cast(),
                &raw mut ja_u1,
                err,
            )
        });
        ok = ja_u1 != 0;
    }
    *ok_out = ok;
    SiftStatus::Ok
}

unsafe fn run_lineage_subxact(
    ctx: *mut c_void,
    base: *mut c_void,
    floor: u64,
    oid: u32,
    err: *mut SiftErrBuf,
) -> (SiftStatus, u64) {
    let mut warned = 0;
    let status = unsafe {
        super::pg_storage::sift_f2s_pg_run_in_subxact(
            ctx,
            base,
            floor,
            u64::from(oid),
            &mut warned,
            err,
        )
    };
    (status, warned)
}
