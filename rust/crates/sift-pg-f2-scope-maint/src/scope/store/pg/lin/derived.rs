use crate::c::sift_host_mem_budget_bytes;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC};
use crate::scope::store::abi::CScopeStorageFull;
use crate::scope::store::impact_members::{CScopeMemberArrays, sift_rs_f2b_member_finish};
use crate::scope::store::pg::lin::*;
use crate::scope::store::pg::part_manifest::sift_pg_f2_store_open;
use crate::scope::store::pg::phase_stats::sift_pg_mcxt_create_exact;
use crate::scope::store::pg::probe::AttrMeta;
use crate::scope::store::pg::probe::input_locks::InputLocks;
use crate::scope::store::pg::{host_try_copy, sift_col_meta_read};
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_pg_base::pg::{LockMode, OpenRel, RegisteredSnap};
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_pg_collect_derived_list(rel: &HostRel, preagg: bool, out: &mut *mut c_void,) -> Result<(), sift_host::SiftError> => { *out = ptr::null_mut(); let v = { collect_derived_vec(rel, preagg)? }; let mut list: *mut c_void = core::ptr::null_mut(); for o in v { sift_pg_base::guard::call_host(|err| { crate::scope::store::pg::storage::sift_f2s_pg_lappend_oid((&raw mut list).cast(), u64::from(o), err) })?; } *out = list; Ok(()) };
}
pub(crate) fn sift_pg_collect_derived_oids(
    rel: &HostRel,
    preagg: bool,
    oids_out: &mut *mut u32,
) -> Result<i32, sift_host::SiftError> {
    let mut n = 0;
    *oids_out = ptr::null_mut();

    let v = { collect_derived_vec(rel, preagg)? };
    let mut nu = 0u32;
    crate::scope::store::pg::pg_copy_slice_out(&v, oids_out, &mut nu)?;
    if !v.is_empty() {
        n = nu as i32;
    }
    Ok(n)
}
pub extern "C" fn sift_rs_f2b_lin_visit_cb(arg: Option<&mut c_void>) {
    let Some(arg) = arg else {
        return;
    };
    unsafe {
        let c = &mut *ptr::from_mut(arg).cast::<LinVisitCtx<'_>>();
        let open = || Ok(OpenRel::<sift_pg_base::pg::IndexRel>::existing(c.oid, LockMode::ACCESS_SHARE)?);
        let Some(index) = crate::pg_result_val(c.base.cast::<sift_abi::HostRel>().as_ref(), open) else {
            return;
        };
        let ix = index.as_ptr();
        if !crate::scope::store::pg::phase_stats::sift_pg_index_ready_ok(ix) {
            return;
        }
        crate::pg_result(ix, || crate::scope::store::pg::phase_stats::sift_pg_horizon_vac_begin(ix));
        let mut eb = SiftErrBuf::default();
        let st = host_try_copy(&mut eb, || {
            let stg = CScopeStorageFull {
                base: c.base,
                summaries: ix.cast(),
                summary_gen: 0,
                build: ptr::null_mut(),
                publication_cost: 0,
            };
            let mut sm: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
            if crate::scope::store::storage_api::sift_scope_storage_open(
                (&raw const stg).cast(),
                0,
                (&raw mut sm).cast(),
                1,
            ) {
                (c.visit)(&sm);
                crate::f2::cube::route_api::object::sift_scope_meta_close(&mut sm);
            }
            c.ok = true;
        });
        let _ = crate::scope::store::pg::reads::sift_f2s_pg_horizon_vacuum_read_end(ix.cast());
        drop(index);
        if st != SiftStatus::Ok {
            sift_pg_base::pg::frame::pg_rs_call(c.base.cast(), |out| {
                *out = eb;
                st
            });
        }
    }
}
pub(crate) fn sift_pg_visit_derived_summary(
    base: &HostRel,
    oid: u32,
    visit: &mut dyn FnMut(&SiftScopeMetaC),
) -> Result<bool, sift_host::SiftError> {
    let mut ctx = LinVisitCtx { base: base.as_ptr().cast(), oid, visit, ok: false };
    let warned = { run_lineage_subxact(&mut ctx, base, false, oid)? };
    Ok(!warned && ctx.ok)
}
pub extern "C" fn sift_rs_f2b_preagg_floor_cb(arg: Option<&mut c_void>) {
    let Some(arg) = arg else {
        return;
    };
    unsafe {
        let c = &mut *ptr::from_mut(arg).cast::<PreaggFloorCtx>();
        let open = || Ok(OpenRel::<sift_pg_base::pg::IndexRel>::existing(c.oid, LockMode::ACCESS_SHARE)?);
        let Some(index) = crate::pg_result_val(None, open) else {
            return;
        };
        let ix = index.as_ptr();
        if crate::scope::store::pg::reads::sift_f2s_pg_index_quarantined(ix.cast()) != 0 {
            c.q = true;
        } else if crate::scope::store::pg::reads::sift_f2s_pg_index_ready_sift_rs_f2b_preagg_floor_cb(ix.cast()) != 0 {
            let mut ga_u1: u64 = 0;
            sift_pg_base::pg::frame::pg_rs_call(ix, |eb| {
                crate::scope::store::pg::access::sift_f2s_pg_horizon_read_guard(ix.cast(), &raw mut ga_u1, eb)
            });
            let g = ga_u1 != 0;
            let mut im: SiftColMetaPageData = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut l: crate::f2::preagg::derived::abi::SiftDerivedLedger = sift_pg_base::zero::FromZeros::new_zeroed();
            sift_pg_base::pg::frame::pg_rs_call(ix, |eb| {
                host_try_copy(&mut *eb, || {
                    im = sift_col_meta_read(ix);
                    crate::f2::preagg::derived_ledger_api::epochs::sift_derived_ledger_read(
                        ix,
                        (&raw const im).cast(),
                        &raw mut l,
                        true,
                    );
                })
            });
            let _ = crate::scope::store::pg::reads::sift_f2s_pg_horizon_read_unguard(ix.cast(), u64::from(g));
            c.sv = l.header.synced_base_manifest_version;
            c.ack = l.corr_ack_seq;
            c.hl = (im.common.compat_flags & sift_f2_wire::caps::SIFT_F24_LOGICAL_LINEAGE) != 0;
            c.ok = true;
        }
    }
}
pub(crate) fn sift_pg_probe_preagg_floor(
    base: &sift_abi::HostRel,
    oid: u32,
    sv_out: &mut u64,
    ack_out: &mut u64,
    hl_out: &mut bool,
    q_out: &mut bool,
    ok_out: &mut bool,
    err_warn_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *sv_out = 0;
    *ack_out = 0;
    *hl_out = false;
    *q_out = false;
    *ok_out = false;
    *err_warn_out = false;
    let mut ctx = PreaggFloorCtx { oid, sv: 0, ack: 0, hl: false, q: false, ok: false };
    *err_warn_out = run_lineage_subxact(&mut ctx, base, true, oid)?;
    if !*err_warn_out {
        *sv_out = ctx.sv;
        *ack_out = ctx.ack;
        *hl_out = ctx.hl;
        *q_out = ctx.q;
        *ok_out = ctx.ok;
    }
    Ok(())
}
/* ---- Members / Cur / W4 / W6A Orchestration ---- */
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_pg_key_members_run(
    heap: &HostRel,
    index: &HostRel,
    summary: Option<&HostRel>,
    ord: i32,
    snap: &HostSnap,
    km: Option<&mut sift_pg_base::abi::engine::CSiftKeyMap>,
    keys: &[i64],
    member_type: u32,
    by_key: bool,
    out: &mut [CScopeMemberArrays],
) -> Result<(), sift_host::SiftError> => {
        let mut store = ptr::null_mut();
        sift_pg_f2_store_open(Some(index), &mut store)?;
        let owner = summary.map_or(index.as_ptr(), HostRel::as_ptr);
        let storage = CScopeStorageFull {
            base: index.as_ptr().cast(),
            summaries: owner.cast(),
            summary_gen: 0,
            build: ptr::null_mut(),
            publication_cost: 0,
        };
        let cur_cx = sift_pg_base::pg::mcxt::mcxt_current();
        let mut cx = ptr::null_mut();
        sift_pg_mcxt_create_exact(sift_pg_base::pg::context(cur_cx), c"sift scope members".as_ptr(), &mut cx)?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let nkeys = keys.len() as u32;
        let groups = if by_key { nkeys } else { 1 };
        let share = (sift_host_mem_budget_bytes(0, 1, 1) / 4).max(64 * 1024);
        out[..groups as usize].fill(sift_pg_base::abi::agg_types::CScopeMemberArrays {
            n: 0,
            member: ptr::null_mut(),
            nkeys: ptr::null_mut(),
        });
        let mut r: crate::scope::store::impact_members::CSiftF2MemberRead = sift_pg_base::zero::FromZeros::new_zeroed();
        r.out = out.as_mut_ptr();
        r.keys = keys.as_ptr();
        r.nkeys = nkeys;
        r.by_key = by_key;
        r.limit = (share / (size_of::<usize>() + size_of::<u32>())).min((u32::MAX - 1) as usize) as u32;
        let km_p = km.map_or(ptr::null_mut(), ptr::from_mut);
        let run_res: Result<(), sift_host::SiftError> = (|| {
            sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::access::sift_f2s_pg_mem_init_sub(
                    (&raw mut r.mem).cast(),
                    c"agg_scope_dedup".as_ptr().cast(),
                    cx,
                    share as u64,
                    err,
                )
            })?;
            let mut sa_p0 = core::ptr::null_mut();
            sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::access::sift_f2s_pg_spool_budget((share / 16) as u64, &raw mut sa_p0, err)
            })?;
            r.rows = sa_p0.cast();
            let mut sc: crate::scope::store::cfg::structs::CScopeCfgFull = sift_pg_base::zero::FromZeros::new_zeroed();
            crate::scope::store::pg::pg_try_copy(|| {
                crate::scope::store::open::sift_f2s_storage_cfg(
                    &*(&raw const storage).cast(),
                    &*store.cast(),
                    ord,
                    &mut sc,
                );
                let mem = crate::scope::store::ops_api::sift_f2s_mem_open(heap, &*owner, store, &sc, false);
                r.map = crate::scope::store::mem_replace::sift_f2s_mem_map(mem.as_ref());
            })?;
            if nkeys > 0 {
                let mut scratch = ptr::null_mut();
                sift_pg_mcxt_create_exact(sift_pg_base::pg::context(cx), c"sift member cursor".as_ptr(), &mut scratch)?;
                let _scratch_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch);
                let read_res = crate::scope::store::twohop_rt::read_members(
                    &mut r,
                    &*heap.as_ptr(),
                    &*owner,
                    &*sc.spec,
                    snap,
                    km_p.as_mut(),
                );
                drop(_scratch_mcxt);
                let del_res = sift_pg_base::guard::call_host(|err| {
                    crate::scope::store::pg::access::sift_f2s_pg_memory_context_delete(scratch, err)
                });
                read_res.and(del_res)?;
            }
            let fin_res = sift_pg_base::guard::call_host(|err| {
                crate::guard::run_ffi(err, || sift_rs_f2b_member_finish(&mut r, member_type, groups))
            });
            let mut ua_u1: u64 = 0;
            let used_res = sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::access::sift_f2s_pg_mem_used_fuse_par_merge_worker(
                    (&raw mut r.mem).cast(),
                    &raw mut ua_u1,
                    err,
                )
            });
            let close_res = sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::access::sift_f2s_pg_spool_close(r.rows.cast(), err)
            });
            let end_res = sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::access::sift_f2s_pg_mem_end((&raw mut r.mem).cast(), err)
            });
            fin_res.and(used_res).and(close_res).and(end_res)
        })();
        drop(_mcxt);
        run_res
    };
}
pub(crate) fn sift_pg_cur_delta_and_bloom(
    base: &sift_abi::HostRel,
    index: &HostRel,
    meta: Option<&SiftScopeMetaC>,
    plan: &sift_pg_sys::pg::Plan,
    delta_only_out: &mut bool,
) -> Result<u64, sift_host::SiftError> {
    let mut bloom = 0;
    unsafe {
        *delta_only_out = false;
        crate::scope::store::pg::pg_try_copy(|| {
            let d_only =
                crate::scope::store::cur_rt::sift_f2s_delta_only(base, index, meta, &*ptr::from_ref(plan).cast());
            *delta_only_out = d_only;
            if !d_only {
                let stg = CScopeStorageFull {
                    base: base.as_ptr().cast(),
                    summaries: index.as_ptr().cast(),
                    summary_gen: 0,
                    build: ptr::null_mut(),
                    publication_cost: 0,
                };
                let store = crate::host::sift_f2_store_open(base.as_ptr().cast());
                let mut cfg: crate::scope::store::cfg::structs::CScopeCfgFull =
                    sift_pg_base::zero::FromZeros::new_zeroed();
                crate::scope::store::open::sift_f2s_storage_cfg(&*(&raw const stg).cast(), &*store.cast(), 0, &mut cfg);
                bloom = crate::scope::store::cur_rt::sift_f2s_read_bloom(Some(base), &*store.cast(), &cfg, None);
            }
        })
    }?;
    Ok(bloom)
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_pg_cur_lineage_handoff_extra(
    base: &sift_abi::HostRel,
    meta: &SiftScopeMetaC,
    diff: &CSiftF2PartDiff,
    bloom: u64,
    ok_out: &mut bool,
    extra_gens_out: &mut *mut u64,
    nextra_out: &mut u32,
) -> Result<(), sift_host::SiftError> => {
        let mut hplan = sift_pg_base::zero::FromZeros::new_zeroed();
        (*ok_out, *extra_gens_out, *nextra_out) = (false, ptr::null_mut(), 0);
        let ok = crate::scope::store::pg::pg_try_copy(|| {
            crate::scope::store::handoff_exec_rt::sift_f2s_lineage_plan_handoff(
                base,
                &*ptr::from_ref(meta).cast(),
                diff,
                bloom,
                true,
                &mut hplan,
            )
        })??;
        if !ok {
            return Ok(());
        }
        *ok_out = true;
        *nextra_out = hplan.layout.nextra_added;
        if hplan.layout.nextra_added > 0 {
            let n = hplan.layout.nextra_added as usize;
            let gens = match crate::scope::store::pg::pg_alloc_raw::<u64>(n, false) {
                Ok(p) => p,
                Err(e) => {
                    crate::scope::store::handoff_exec_rt::sift_f2s_lineage_plan_free(&mut hplan);
                    return Err(e);
                }
            };
            let gens_s = sift_pg_base::guard::opt_slice_mut(gens, n);
            let extra_added_s = sift_pg_base::guard::opt_slice(hplan.layout.extra_added, n);
            for i in 0..n {
                gens_s[i] = extra_added_s[i].part_gen;
            }
            *extra_gens_out = gens;
        }
        crate::scope::store::handoff_exec_rt::sift_f2s_lineage_plan_free(&mut hplan);
        Ok(())
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_pg_cur_lock_and_edits(
    index: &HostRel,
    meta: &SiftScopeMetaC,
    max_edits: u32,
    busy_out: &mut bool,
    have_snap_out: &mut bool,
    ok_out: &mut bool,
    keys_out: &mut *mut i64,
    nkeys_out: &mut u32,
    edits_out: &mut *mut SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> => {
        *busy_out = false;
        *have_snap_out = false;
        *ok_out = false;
        *keys_out = ptr::null_mut();
        *nkeys_out = 0;
        *edits_out = ptr::null_mut();
        let Some(_locks) = InputLocks::of_scope(&*index.as_ptr(), 0)? else {
            *busy_out = true;
            return Ok(());
        };
        if let Some(snap) = RegisteredSnap::fresh()? {
            *have_snap_out = true;
            let mut changed = crate::shared::SiftConnKeysC::default();
            let edits_res: Result<(), sift_host::SiftError> = (|| {
                crate::scope::store::pg::pg_try_copy(|| {
                    let journal = crate::scope::store::cur_rt::PairJournal::new(
                        &*index.as_ptr(),
                        0,
                        &*ptr::from_ref(meta).cast(),
                        &snap,
                    );
                    let (read, _) = journal.refresh_edits(max_edits, false);
                    *ok_out = read.known();
                    changed = read.changed;
                    *edits_out = read.edits;
                })?;
                if *ok_out && changed.n > 0 {
                    let bytes = (changed.n as usize) * size_of::<i64>();
                    let kp = crate::f2::scope::store::common::host_palloc(bytes, false)?.cast::<i64>();
                    sift_pg_base::guard::copy_opt(changed.keys, kp, changed.n as usize);
                    *keys_out = kp;
                    *nkeys_out = changed.n;
                }
                Ok(())
            })();
            crate::host::sift_conn_keys_free(&mut changed);
            edits_res?;
        }
        Ok(())
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_pg_w4_scope_ready_check(rel: &HostRel, ord: i32) -> Result<bool, sift_host::SiftError> => {
        let spec = crate::scope::store::pg::phase_stats::sift_pg_scope_spec_at(rel, ord);
        let Some(pairs) = crate::scope::store::pg::probe::PairRel::find(&*rel.as_ptr(), &*rel.as_ptr(), spec, 0)?
        else {
            return Ok(false);
        };
        let mut ok = crate::scope::store::pairs_probe::sift_f2s_int_type(AttrMeta::of(&pairs.rel, pairs.a)?.typid)
            && crate::scope::store::pairs_probe::sift_f2s_int_type(AttrMeta::of(&pairs.rel, pairs.b)?.typid);
        if ok {
            let mut ja_u1: u64 = 0;
            sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::storage::sift_f2s_pg_scope_has_journal(
                    i64::from(ord),
                    rel.as_ptr().cast(),
                    &raw mut ja_u1,
                    err,
                )
            })?;
            ok = ja_u1 != 0;
        }
        Ok(ok)
    };
}
crate::scope::store::pg::pg_safe_fns! {
    run_lineage_subxact<T>(ctx: &mut T, base: &sift_abi::HostRel, floor: bool, oid: u32,) -> Result<bool, sift_host::SiftError> => { let warned = crate::scope::store::pg::call_host_out(0, |warned, err| { crate::scope::store::pg::storage::sift_f2s_pg_run_in_subxact( core::ptr::from_mut(ctx).cast(), base.as_ptr(), u64::from(floor), u64::from(oid), warned, err, ) })?; Ok(warned != 0) };
}
