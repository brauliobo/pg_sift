use crate::c::sift_host_mem_budget_bytes;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC};
use crate::scope::store::abi::CScopeStorageFull;
use crate::scope::store::impact_members::{CScopeMemberArrays, sift_rs_f2b_member_finish};
use crate::scope::store::pg::lin::*;
use crate::scope::store::pg::part_manifest::sift_pg_f2_store_open;
use crate::scope::store::pg::phase_stats::{
    sift_pg_mcxt_create_exact, sift_pg_mcxt_switch, sift_pg_snap_unregister,
    sift_pg_w4_table_close_nolock,
};
use crate::scope::store::pg::{host_try_copy, sift_col_meta_read};
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_pg_base::pg::frame::global as pg_global;
pub(crate) unsafe fn sift_pg_collect_derived_list(
    rel: *mut HostRel,
    preagg: bool,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    *out = ptr::null_mut();
    let v = match unsafe { collect_derived_vec(rel, preagg, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut list: *mut c_void = core::ptr::null_mut();
    for o in v {
        crate::try_status!(unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_lappend_oid(
                (&raw mut list).cast(),
                u64::from(o),
                err,
            )
        });
    }
    *out = list;
    SiftStatus::Ok
}
pub(crate) unsafe fn sift_pg_collect_derived_oids(
    rel: *mut HostRel,
    preagg: bool,
    oids_out: &mut *mut u32,
    n_out: &mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    *oids_out = ptr::null_mut();
    *n_out = 0;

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
pub unsafe extern "C" fn sift_rs_f2b_lin_visit_cb(arg: *mut c_void) {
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
        let mut eb = SiftErrBuf::default();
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    *ok_out = false;
    let mut ctx = LinVisitCtx {
        base: base.cast(),
        oid,
        func,
        arg,
        ok: false,
    };
    let (st, a_u3) =
        unsafe { run_lineage_subxact((&raw mut ctx).cast(), base.cast(), 0, oid, err) };
    if st == SiftStatus::Ok && a_u3 == 0 {
        *ok_out = ctx.ok;
    }
    st
}
pub unsafe extern "C" fn sift_rs_f2b_preagg_floor_cb(arg: *mut c_void) {
    let c = unsafe { &mut *arg.cast::<PreaggFloorCtx>() };
    let mut ix = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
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
        c.hl = (im.common.compat_flags & sift_f2_wire::caps::SIFT_F24_LOGICAL_LINEAGE) != 0;
        c.ok = true;
    }
    unsafe { crate::scope::store::pg::phase_stats::sift_pg_w6b_index_close_share(ix) };
}
pub(crate) struct SiftPgProbePreaggFloorArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) base: *mut sift_abi::HostRel,
    pub(crate) oid: u32,
    pub(crate) sv_out: &'a0 mut u64,
    pub(crate) ack_out: &'a1 mut u64,
    pub(crate) hl_out: &'a2 mut bool,
    pub(crate) q_out: &'a3 mut bool,
    pub(crate) ok_out: &'a4 mut bool,
    pub(crate) err_warn_out: &'a5 mut bool,
    pub(crate) err: &'a6 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_probe_preagg_floor(
    SiftPgProbePreaggFloorArgs {
        base,
        oid,
        sv_out,
        ack_out,
        hl_out,
        q_out,
        ok_out,
        err_warn_out,
        err,
    }: SiftPgProbePreaggFloorArgs<'_, '_, '_, '_, '_, '_, '_>,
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
pub(crate) struct SiftPgKeyMembersRunArgs<'a0> {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) summary: *mut c_void,
    pub(crate) ord: i32,
    pub(crate) snap: *mut HostSnap,
    pub(crate) km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) keys: *const i64,
    pub(crate) nkeys: u32,
    pub(crate) member_type: u32,
    pub(crate) by_key: bool,
    pub(crate) out: *mut CScopeMemberArrays,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_key_members_run(
    SiftPgKeyMembersRunArgs {
        heap,
        index,
        summary,
        ord,
        snap,
        km,
        keys,
        nkeys,
        member_type,
        by_key,
        out,
        err,
    }: SiftPgKeyMembersRunArgs<'_>,
) -> SiftStatus {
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
        let cur_cx = sift_pg_base::pg::mcxt::mcxt_current();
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
        r.rows = sa_p0.cast();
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
        let _ = crate::scope::store::pg::access::sift_f2s_pg_spool_close(r.rows.cast(), err);
        let _ = crate::scope::store::pg::access::sift_f2s_pg_mem_end((&raw mut r.mem).cast(), err);
        let _ = sift_pg_mcxt_switch(old);
        st8
    }
}
pub(crate) unsafe fn sift_pg_cur_delta_and_bloom(
    base: *mut sift_abi::HostRel,
    index: *mut HostRel,
    meta: *const c_void,
    plan: *const sift_abi::handles::Plan,
    delta_only_out: &mut bool,
    bloom_out: &mut u64,
    err: &mut SiftErrBuf,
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
                    base: base.cast(),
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
pub(crate) struct SiftPgCurLineageHandoffExtraArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) base: *mut sift_abi::HostRel,
    pub(crate) meta: *const c_void,
    pub(crate) diff: &'a0 CSiftF2PartDiff,
    pub(crate) bloom: u64,
    pub(crate) ok_out: &'a1 mut bool,
    pub(crate) extra_gens_out: &'a2 mut *mut u64,
    pub(crate) nextra_out: &'a3 mut u32,
    pub(crate) err: &'a4 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_cur_lineage_handoff_extra(
    SiftPgCurLineageHandoffExtraArgs {
        base,
        meta,
        diff,
        bloom,
        ok_out,
        extra_gens_out,
        nextra_out,
        err,
    }: SiftPgCurLineageHandoffExtraArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let (mut ok, mut hplan) = (
            false,
            core::mem::zeroed::<crate::scope::store::handoff_exec_rt::CScopeHandoffPlan>(),
        );
        (*ok_out, *extra_gens_out, *nextra_out) = (false, ptr::null_mut(), 0);
        let st = host_try_copy(err, || {
            ok = crate::scope::store::handoff_exec_rt::sift_f2s_lineage_plan_handoff(
                base.cast(),
                meta.cast(),
                diff,
                bloom,
                true,
                &raw mut hplan,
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
                        &raw mut hplan,
                    );
                    return st;
                }
            };
            for i in 0..n {
                *gens.add(i) = (*hplan.extra_added.add(i)).part_gen;
            }
            *extra_gens_out = gens;
        }
        crate::scope::store::handoff_exec_rt::sift_f2s_lineage_plan_free(&raw mut hplan);
        SiftStatus::Ok
    }
}
pub(crate) struct SiftPgCurLockAndEditsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) index: *mut HostRel,
    pub(crate) meta: *const c_void,
    pub(crate) max_edits: u32,
    pub(crate) busy_out: &'a0 mut bool,
    pub(crate) have_snap_out: &'a1 mut bool,
    pub(crate) ok_out: &'a2 mut bool,
    pub(crate) keys_out: &'a3 mut *mut i64,
    pub(crate) nkeys_out: &'a4 mut u32,
    pub(crate) edits_out: &'a5 mut *mut SiftScopePairMapC,
    pub(crate) err: &'a6 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_cur_lock_and_edits(
    SiftPgCurLockAndEditsArgs {
        index,
        meta,
        max_edits,
        busy_out,
        have_snap_out,
        ok_out,
        keys_out,
        nkeys_out,
        edits_out,
        err,
    }: SiftPgCurLockAndEditsArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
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
                    crate::scope::store::cur_rt::SiftF2sRefreshEditsArgs {
                        rel: index,
                        ord: 0,
                        m: meta.cast(),
                        snap,
                        cap: max_edits,
                        changed: &mut changed,
                        edits: edits_out,
                        allow_write: false,
                        fb: ptr::null_mut(),
                        journal_lagged: ptr::null_mut(),
                    },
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let spec = crate::scope::store::pg::phase_stats::sift_pg_scope_spec_at(rel, ord);
        let mut pairs = ptr::null_mut();
        let mut a = 0i16;
        let mut b = 0i16;
        let mut btree = 0u32;
        crate::try_status!(
            crate::scope::store::pg::part_manifest::sift_pg_w5b_rel_index(
                crate::scope::store::pg::part_manifest::SiftPgW5bRelIndexArgs {
                    heap: rel,
                    index: rel,
                    spec,
                    rel_out: &mut pairs,
                    m_out: &mut a,
                    k_out: &mut b,
                    btree_out: &mut btree,
                    err
                }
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
    base: *mut sift_abi::HostRel,
    floor: u64,
    oid: u32,
    err: &mut SiftErrBuf,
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
