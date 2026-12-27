//! Rust orchestration replacing the loops and multi-step PG sequences from
//! `f2_scope_pg_lin_leaf.c`, `f2_scope_pg_rel.c`, `f2_scope_pg_w4_leaf.c`,
//! and `f2_scope_pg_w6a_leaf.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::c::sift_host_mem_budget_bytes;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC};

use crate::scope::store::abi::CScopeStorageFull;
use crate::scope::store::impact_members::CScopeMemberArrays;
use crate::scope::store::impact_members::sift_rs_f2b_member_finish;
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::pg::part_manifest::sift_pg_f2_store_open;
use crate::scope::store::pg::phase_stats::sift_pg_mcxt_create_exact;
use crate::scope::store::pg::phase_stats::sift_pg_mcxt_switch;
use crate::scope::store::pg::phase_stats::sift_pg_snap_unregister;
use crate::scope::store::pg::phase_stats::sift_pg_w4_table_close_nolock;
use crate::scope::store::pg::sift_col_meta_read;
use crate::scope::store::refresh::budget::CSiftF2PartDiff;

use crate::scope::store::pg::lin::*;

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
            crate::scope::store::pg::storage::sift_f2s_pg_lappend_oid(
                (&raw mut list).cast(),
                u64::from(o),
                err,
            )
        });
    }
    unsafe { *out = list };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_collect_derived_oids(
    rel: *mut HostRel,
    preagg: bool,
    oids_out: *mut *mut u32,
    n_out: &mut i32,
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
    let st = unsafe { crate::scope::store::pg::pg_copy_slice_out(&v, oids_out, &mut nu, err) };
    if st == SiftStatus::Ok && !v.is_empty() {
        *n_out = nu as i32;
    }
    st
}

/// Subxact callback for `sift_pg_visit_derived_summary`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_lin_visit_cb(arg: *mut c_void) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let c = &mut *arg.cast::<LinVisitCtx>();
        let mut ix = ptr::null_mut();

        sift_pg_base::pg::frame::pg_rs_call(c.base.cast(), |eb| {
            crate::scope::store::pg::part_manifest::sift_pg_w4_try_index_open(c.oid, &mut ix, eb)
        });

        if ix.is_null() {
            return;
        }
        if !crate::scope::store::pg::phase_stats::sift_pg_index_ready_ok(ix) {
            crate::scope::store::pg::phase_stats::sift_pg_w6b_index_close_share(ix);
            return;
        }

        sift_pg_base::pg::frame::pg_rs_call(ix, |eb| {
            crate::scope::store::pg::phase_stats::sift_pg_horizon_vac_begin(ix, eb)
        });

        let mut eb = SiftErrBuf::zeroed();
        let st = host_try_copy(&mut eb, || {
            let stg = CScopeStorageFull {
                base: c.base,
                summaries: ix.cast(),
                summary_gen: 0,
                build: ptr::null_mut(),
                publication_cost: 0,
            };
            let mut sm: SiftScopeMetaC = core::mem::zeroed();
            if crate::scope::store::storage_api::sift_scope_storage_open(
                (&raw const stg).cast(),
                0,
                (&raw mut sm).cast(),
                1,
            ) {
                if let Some(f) = c.func {
                    f((&raw const sm), c.arg);
                }
                crate::f2::cube::route_api::object::sift_scope_meta_close(&mut sm);
            }
            c.ok = true;
        });

        let _ = crate::scope::store::pg::reads::sift_f2s_pg_horizon_vacuum_read_end(ix.cast());
        crate::scope::store::pg::phase_stats::sift_pg_w6b_index_close_share(ix);

        if st != SiftStatus::Ok {
            sift_pg_base::pg::frame::pg_rs_call(ix, |out| {
                *out = eb;
                st
            });
        }
    }
}

pub(crate) unsafe fn sift_pg_visit_derived_summary(
    base: *mut c_void,
    oid: u32,
    func: Option<unsafe extern "C" fn(*const crate::cube::abi::SiftScopeMetaC, *mut c_void)>,
    arg: *mut c_void,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *ok_out = false;
    let mut ctx = LinVisitCtx {
        base,
        oid,
        func,
        arg,
        ok: false,
    };
    let (st, a_u3) = unsafe { run_lineage_subxact((&raw mut ctx).cast(), base, 0, oid, err) };
    if st == SiftStatus::Ok && a_u3 == 0 {
        *ok_out = ctx.ok;
    }
    st
}

/// Subxact callback for `sift_pg_probe_preagg_floor`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_preagg_floor_cb(arg: *mut c_void) {
    let c = unsafe { &mut *arg.cast::<PreaggFloorCtx>() };
    let mut ix = ptr::null_mut();
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            crate::scope::store::pg::part_manifest::sift_pg_w4_try_index_open(c.oid, &mut ix, eb)
        });
    }
    if ix.is_null() {
        return;
    }
    if unsafe { crate::scope::store::pg::reads::sift_f2s_pg_index_quarantined(ix.cast()) != 0 } {
        c.q = true;
    } else if unsafe {
        crate::scope::store::pg::reads::sift_f2s_pg_index_ready_sift_rs_f2b_preagg_floor_cb(
            ix.cast(),
        ) != 0
    } {
        let mut ga_u1: u64 = 0;
        unsafe {
            sift_pg_base::pg::frame::pg_rs_call(ix, |eb| {
                crate::scope::store::pg::access::sift_f2s_pg_horizon_read_guard(
                    ix.cast(),
                    &raw mut ga_u1,
                    eb,
                )
            })
        };
        let g = ga_u1 != 0;
        let mut im: SiftColMetaPageData = unsafe { core::mem::zeroed() };
        let mut l: crate::f2::preagg::derived::abi::SiftDerivedLedger =
            unsafe { core::mem::zeroed() };
        unsafe {
            sift_pg_base::pg::frame::pg_rs_call(ix, |eb| {
                host_try_copy(eb, || {
                    im = sift_col_meta_read(ix);
                    crate::f2::preagg::derived_ledger_api::epochs::sift_derived_ledger_read(
                        ix,
                        (&raw const im).cast(),
                        &raw mut l,
                        true,
                    );
                })
            });

            let _ = crate::scope::store::pg::reads::sift_f2s_pg_horizon_read_unguard(
                ix.cast(),
                u64::from(g),
            );
        }
        c.sv = l.header.synced_base_manifest_version;
        c.ack = l.corr_ack_seq;
        // SIFT_F24_LOGICAL_LINEAGE = 1 << 9 (0x200) -> check actual value from sift_f2_wire!
        c.hl = (im.common.compat_flags & sift_f2_wire::caps::SIFT_F24_LOGICAL_LINEAGE) != 0;
        c.ok = true;
    }
    unsafe { crate::scope::store::pg::phase_stats::sift_pg_w6b_index_close_share(ix) };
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
    snap: *mut HostSnap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    keys: *const i64,
    nkeys: u32,
    member_type: u32,
    by_key: bool,
    out: *mut CScopeMemberArrays,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut store = ptr::null_mut();
        crate::try_status!(sift_pg_f2_store_open(index, &mut store, err));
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
        let cur_cx = crate::scope::store::pg::reads::sift_f2s_pg_current_memory_context();
        let mut cx = ptr::null_mut();
        let st2 = sift_pg_mcxt_create_exact(cur_cx, c"sift scope members".as_ptr(), &mut cx, err);
        sift_pg_base::try_status!(st2);
        let old = sift_pg_mcxt_switch(cx);
        let groups = if by_key { nkeys } else { 1 };
        let share = (sift_host_mem_budget_bytes(0, 1, 1) / 4).max(64 * 1024);
        ptr::write_bytes(out, 0, groups as usize);
        let mut r: MemberReadFull = core::mem::zeroed();
        r.out = out;
        r.keys = keys;
        r.nkeys = nkeys;
        r.by_key = by_key;
        r.limit =
            (share / (size_of::<usize>() + size_of::<u32>())).min((u32::MAX - 1) as usize) as u32;

        let st3 = crate::scope::store::pg::access::sift_f2s_pg_mem_init_sub(
            (&raw mut r.mem).cast(),
            c"agg_scope_dedup".as_ptr().cast_mut().cast(),
            cx,
            share as u64,
            err,
        );
        if st3 != SiftStatus::Ok {
            let _ = sift_pg_mcxt_switch(old);
            return st3;
        }
        let mut sa_p0 = core::ptr::null_mut();
        let st4 = crate::scope::store::pg::access::sift_f2s_pg_spool_budget(
            (share / 16) as u64,
            &raw mut sa_p0,
            err,
        );
        if st4 != SiftStatus::Ok {
            let _ = sift_pg_mcxt_switch(old);
            return st4;
        }
        r.rows = sa_p0;
        let mut sc: crate::scope::store::cfg::structs::CScopeCfgFull = core::mem::zeroed();
        let st5 = host_try_copy(err, || {
            crate::scope::store::scope_open_rt::sift_f2s_storage_cfg(
                (&raw const storage).cast(),
                store.cast(),
                ord,
                &mut sc,
            );
            let mem = crate::scope::store::ops_api::sift_f2s_mem_open(
                heap,
                owner,
                store,
                (&raw const sc).cast(),
                false,
            );
            r.map = crate::scope::store::mem_replace::sift_f2s_mem_map(mem);
        });
        if st5 != SiftStatus::Ok {
            let _ = sift_pg_mcxt_switch(old);
            return st5;
        }
        if nkeys > 0 {
            let mut scratch = ptr::null_mut();
            let st6 =
                sift_pg_mcxt_create_exact(cx, c"sift member cursor".as_ptr(), &mut scratch, err);
            if st6 != SiftStatus::Ok {
                let _ = sift_pg_mcxt_switch(old);
                return st6;
            }
            let _ = sift_pg_mcxt_switch(scratch);
            let st7 = host_try_copy(err, || {
                crate::scope::store::twohop_rt::sift_f2s_read_members(
                    (&raw mut r).cast(),
                    heap,
                    owner,
                    sc.spec,
                    snap,
                    km,
                );
            });
            let _ = sift_pg_mcxt_switch(cx);

            let _ =
                crate::scope::store::pg::access::sift_f2s_pg_memory_context_delete(scratch, err);
            if st7 != SiftStatus::Ok {
                let _ = sift_pg_mcxt_switch(old);
                return st7;
            }
        }
        let st8 = crate::guard::run_ffi(err, || {
            sift_rs_f2b_member_finish((&raw mut r).cast(), member_type, groups)
        });
        let mut ua_u1: u64 = 0;
        let _ = crate::scope::store::pg::access::sift_f2s_pg_mem_used_fuse_par_merge_worker(
            (&raw mut r.mem).cast(),
            &raw mut ua_u1,
            err,
        );

        let _ = crate::scope::store::pg::access::sift_f2s_pg_spool_close(r.rows, err);

        let _ = crate::scope::store::pg::access::sift_f2s_pg_mem_end((&raw mut r.mem).cast(), err);
        let _ = sift_pg_mcxt_switch(old);
        st8
    }
}

pub(crate) unsafe fn sift_pg_cur_delta_and_bloom(
    base: *mut c_void,
    index: *mut HostRel,
    meta: *const c_void,
    plan: *const c_void,
    delta_only_out: &mut bool,
    bloom_out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *delta_only_out = false;
        *bloom_out = 0;
        host_try_copy(err, || {
            let d_only = crate::scope::store::cur_rt::sift_f2s_delta_only(
                base,
                index,
                meta.cast(),
                plan.cast(),
            );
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
                let mut cfg: crate::scope::store::cfg::structs::CScopeCfgFull = core::mem::zeroed();
                crate::scope::store::scope_open_rt::sift_f2s_storage_cfg(
                    (&raw const stg).cast(),
                    store.cast(),
                    0,
                    &mut cfg,
                );
                *bloom_out = crate::scope::store::cur_rt::sift_f2s_read_bloom(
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
    diff: &CSiftF2PartDiff,
    bloom: u64,
    ok_out: &mut bool,
    extra_gens_out: &mut *mut u64,
    nextra_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (mut ok, mut hplan) = (false, core::mem::zeroed::<HandoffPlanPrefix>());
        (*ok_out, *extra_gens_out, *nextra_out) = (false, ptr::null_mut(), 0);
        let st = host_try_copy(err, || {
            ok = crate::scope::store::handoff_exec_rt::sift_f2s_lineage_plan_handoff(
                base.cast(),
                meta.cast(),
                diff,
                bloom,
                true,
                (&raw mut hplan).cast(),
            );
        });
        if st != SiftStatus::Ok || !ok {
            return st;
        }
        *ok_out = true;
        *nextra_out = hplan.nextra_added;
        if hplan.nextra_added > 0 {
            let n = hplan.nextra_added as usize;
            let gens = match crate::scope::store::pg::pg_alloc_raw::<u64>(n, false, err) {
                Ok(p) => p,
                Err(st) => {
                    crate::scope::store::handoff_exec_rt::sift_f2s_lineage_plan_free(
                        (&raw mut hplan).cast(),
                    );
                    return st;
                }
            };
            for i in 0..n {
                *gens.add(i) = (*hplan.extra_added.add(i)).part_gen;
            }
            *extra_gens_out = gens;
        }
        crate::scope::store::handoff_exec_rt::sift_f2s_lineage_plan_free((&raw mut hplan).cast());
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_pg_cur_lock_and_edits(
    index: *mut HostRel,
    meta: *const c_void,
    max_edits: u32,
    busy_out: &mut bool,
    have_snap_out: &mut bool,
    ok_out: &mut bool,
    keys_out: &mut *mut i64,
    nkeys_out: &mut u32,
    edits_out: &mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *busy_out = false;
        *have_snap_out = false;
        *ok_out = false;
        *keys_out = ptr::null_mut();
        *nkeys_out = 0;
        *edits_out = ptr::null_mut();
        let mut locks = ptr::null_mut();
        let mut locked = false;
        crate::try_status!(
            crate::scope::store::pg::probe::sift_pg_w5b_scope_tables_lock_nowait(
                index,
                0,
                &mut locks,
                &mut locked,
                err,
            )
        );
        if !locked {
            *busy_out = true;
            return SiftStatus::Ok;
        }
        let mut snap: *mut HostSnap = ptr::null_mut();
        let st2 = host_try_copy(err, || {
            snap = crate::scope::store::cur_rt::sift_f2s_fresh_snapshot();
        });
        if st2 != SiftStatus::Ok {
            crate::scope::store::pg::probe::sift_pg_w5b_scope_tables_unlock(locks);
            return st2;
        }
        if !snap.is_null() {
            *have_snap_out = true;
            let mut changed: crate::scope::store::twohop_rt::CConnKeysFull = core::mem::zeroed();
            let st3 = host_try_copy(err, || {
                *ok_out = crate::scope::store::cur_rt::sift_f2s_refresh_edits(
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
            });
            if st3 == SiftStatus::Ok && *ok_out && changed.n > 0 {
                let bytes = (changed.n as usize) * size_of::<i64>();
                let kp = crate::f2::scope::store::common::host_alloc_cur(bytes, false, err)
                    .cast::<i64>();
                if kp.is_null() {
                    crate::host::sift_conn_keys_free((&raw mut changed).cast());
                    sift_pg_snap_unregister(snap);
                    crate::scope::store::pg::probe::sift_pg_w5b_scope_tables_unlock(locks);

                    return SiftStatus::ErrOom;
                }

                ptr::copy_nonoverlapping(changed.keys, kp, changed.n as usize);
                *keys_out = kp;
                *nkeys_out = changed.n;
            }

            crate::host::sift_conn_keys_free((&raw mut changed).cast());
            sift_pg_snap_unregister(snap);

            if st3 != SiftStatus::Ok {
                crate::scope::store::pg::probe::sift_pg_w5b_scope_tables_unlock(locks);
                return st3;
            }
        }
        crate::scope::store::pg::probe::sift_pg_w5b_scope_tables_unlock(locks);
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_pg_w4_scope_ready_check(
    rel: *mut HostRel,
    ord: i32,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let spec = crate::scope::store::pg::phase_stats::sift_pg_scope_spec_at(rel, ord);
        let mut pairs = ptr::null_mut();
        let mut a = 0i16;
        let mut b = 0i16;
        let mut btree = 0u32;
        crate::try_status!(
            crate::scope::store::pg::part_manifest::sift_pg_w5b_rel_index(
                rel, rel, spec, &mut pairs, &mut a, &mut b, &mut btree, err,
            )
        );
        let mut ok = btree != 0;
        if ok {
            let ta = crate::scope::store::pg::probe::rel_attr_meta(pairs, a).typid;
            let tb = crate::scope::store::pg::probe::rel_attr_meta(pairs, b).typid;
            ok = crate::scope::store::pairs_probe::sift_f2s_int_type(ta)
                && crate::scope::store::pairs_probe::sift_f2s_int_type(tb);
            sift_pg_w4_table_close_nolock(pairs);
        }
        if ok {
            let mut ja_u1: u64 = 0;
            crate::try_status!(
                crate::scope::store::pg::storage::sift_f2s_pg_scope_has_journal(
                    i64::from(ord),
                    rel.cast(),
                    &raw mut ja_u1,
                    err,
                )
            );
            ok = ja_u1 != 0;
        }
        *ok_out = ok;
        SiftStatus::Ok
    }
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
        crate::scope::store::pg::storage::sift_f2s_pg_run_in_subxact(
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
