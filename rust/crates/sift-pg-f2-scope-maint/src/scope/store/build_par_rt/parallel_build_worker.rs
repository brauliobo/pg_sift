use super::*;
use crate::scope::store::Phase;
use sift_pg_base::zero::FromZeros;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_par_worker_exit_cb() {
    let wc = PAR_WORKER_ACTIVE.with(|c| c.replace(ptr::null_mut()));
    if wc.is_null() {
        return;
    }
    unsafe {
        sift_pg_w6a_bridge_cv_cancel();
        if !(*wc).mr.is_null() {
            let mr = (*wc).mr;
            (*wc).mr = ptr::null_mut();
            close_merge_readers(&mut *mr);
        }
        if !(*wc).out.is_null() {
            sift_pg_w6b_buffile_close(&mut (*(*wc).out).file, true);
            (*wc).out = ptr::null_mut();
        }
        if !(*wc).cx.is_null() {
            let cx = (*wc).cx;
            (*wc).cx = ptr::null_mut();
            if !(*wc).parent.is_null() {
                let _ = sift_pg_mcxt_switch((*wc).parent);
            }
            sift_pg_w6b_mem_delete_release(cx);
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_par_worker_entry(
    seg: *mut sift_abi::handles::DsmSegment,
    toc: *mut c_void,
) {
    let mut w: CParWorker = unsafe { core::mem::zeroed() };
    let mut wc = ParWorkerCleanup {
        parent: ptr::null_mut(),
        cx: ptr::null_mut(),
        out: ptr::null_mut(),
        mr: ptr::null_mut(),
    };
    let mut phase = [0u64; 4];
    unsafe {
        sift_pg_w6b_par_worker_begin((&raw mut w).cast(), toc);
        let sh = w.shared.cast::<ParShared>();
        sift_pg_w6b_sfs_attach((*sh).fileset.as_mut_ptr().cast(), seg.cast());
        sift_pg_w6b_par_worker_reg_exit();
        PAR_WORKER_ACTIVE.with(|c| c.set(&raw mut wc));
        sift_pg_w6b_par_barrier_join(
            phase.as_mut_ptr().cast(),
            (*sh).phase.as_mut_ptr().cast(),
            ptr::null_mut(),
        );
        let base_oid = (*sh).base_oid;
        let base = if base_oid == sift_pg_rel_oid(w.index) {
            w.index
        } else if base_oid == sift_pg_rel_oid(w.heap) {
            w.heap
        } else {
            let mut b = ptr::null_mut();
            pg_rs_call(w.index, |eb| {
                crate::status_of(eb, sift_pg_w6b_index_open_share(base_oid, &mut b))
            });
            b
        };
        let storage = CScopeStorageFull {
            base: base.cast(),
            summaries: w.index.cast(),
            summary_gen: 0,
            build: ptr::null_mut(),
            publication_cost: 0,
        };
        let event = sift_pg_w6b_par_barrier_event();
        let who = sift_pg_w6b_par_worker_num() + 1;
        let ready = if (*sh).mode == MODE_MAPS {
            participate(
                &storage,
                w.heap,
                w.snapshot,
                sh,
                w.parts.cast(),
                who,
                &mut wc,
            );
            sift_pg_w6b_par_barrier_arrive(phase.as_mut_ptr().cast(), event)
                && sift_pg_w6b_par_barrier_arrive(phase.as_mut_ptr().cast(), event)
        } else {
            sift_pg_w6b_par_barrier_arrive(phase.as_mut_ptr().cast(), event)
        };
        if ready {
            participate(
                &storage,
                w.heap,
                w.snapshot,
                sh,
                w.parts.cast(),
                who,
                &mut wc,
            );
        }
        if base != w.index && base != w.heap {
            sift_pg_w6b_index_close_share(base);
        }
        if ready
            && sift_pg_w6b_par_barrier_arrive(phase.as_mut_ptr().cast(), event)
            && sift_pg_w6b_par_barrier_arrive(phase.as_mut_ptr().cast(), event)
        {
            sift_pg_w6b_par_barrier_finish(phase.as_mut_ptr().cast());
            if (*sh).merge_active {
                let merge_budget = if (*sh).merge_share > 0 {
                    (*sh).merge_share
                } else {
                    (*sh).spec.mem_budget as usize
                };
                let old = sift_host_current_mcxt();
                let mut mcx = ptr::null_mut();
                pg_rs_call(w.index, |eb| {
                    crate::status_of(
                        eb,
                        sift_pg_w6b_mcxt_exact_create(
                            old,
                            c"sift scope parallel merge worker".as_ptr(),
                            &mut mcx,
                        ),
                    )
                });
                let mut mem = CMemTracker::default();
                let mut pb = SiftScopePoolBudgetC {
                    used: 0,
                    peak: 0,
                    limit: merge_budget as u64,
                    live_cx: mcx,
                };
                let mut wspec = (*sh).spec;
                wspec.mem_budget = merge_budget as u64;
                wspec.pool_limit = sift_f2s_obj_limit().min(merge_budget as u64 / 8);
                wspec.pool_budget = &mut pb;
                sift_pg_w6b_mem_init_sub(
                    &mut mem,
                    c"scope_par_merge".as_ptr(),
                    mcx,
                    merge_budget as u64,
                );
                let mut mr = ParMergeReaders {
                    np: 0,
                    readers: ptr::null_mut(),
                    metas: ptr::null_mut(),
                    src: ptr::null_mut(),
                };
                let wcp = &raw mut wc;
                (*wcp).parent = old;
                (*wcp).cx = mcx;
                (*wcp).mr = &mut mr;
                let _ = sift_pg_mcxt_switch(mcx);
                let mut pm = sift_f2s_pair_attach(
                    (*sh).pairs.as_ptr().cast(),
                    sh.byte_add((*sh).pairs_off).cast(),
                );
                open_merge_readers(sh, w.parts.cast(), (*sh).nparticipants, &mut mr);
                RANGE_DONE_PGSTAT.with(|c| c.set((*sh).merge_plan.report_ranges));
                let mut job = SiftScopeMergeJobC::default();
                job.spec = (&raw mut wspec).cast();
                job.pm = &mut pm;
                job.range_done = (range_done_cb as *const u8).cast();
                job.src = mr.src;
                job.nsrc = (*sh).nparticipants as u32;
                sift_scope_par_merge_worker(
                    &mut job,
                    &mut (*sh).merge_plan,
                    (*sh).fileset.as_mut_ptr().cast(),
                    c"mshard".as_ptr(),
                    merge_handoff_shm(sh),
                );
                let _ = sift_pg_w6b_mem_used(&mut mem);
                close_probe(&pm);
                (*wcp).mr = ptr::null_mut();
                close_merge_readers(&mut mr);
                (*wcp).cx = ptr::null_mut();
                sift_pg_w6b_mem_end(&mut mem);
                let _ = sift_pg_mcxt_switch(old);
                sift_pg_w6b_mem_delete_release(mcx);
            }
        }
        PAR_WORKER_ACTIVE.with(|c| c.set(ptr::null_mut()));
        sift_pg_w6a_bridge_cv_cancel();
        sift_pg_w6b_par_barrier_leave(phase.as_mut_ptr().cast());
        sift_pg_w6b_par_worker_end((&raw mut w).cast());
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_par_pool_detach_cb(pool_raw: *mut c_void) {
    let pool = unsafe { &mut *pool_raw.cast::<ParPool>() };
    unsafe {
        sift_pg_w6b_par_barrier_leave(pool.phase.as_mut_ptr().cast());
        sift_pg_w6b_maint_aux_workers(-(*pool.leader).aux_workers);
        sift_host_free(pool.leader);
        sift_host_free(pool_raw);
    }
}
pub(super) unsafe fn launch(par: &mut CF2ScopePar, hdr: &ParShared) -> bool {
    unsafe {
        let old = sift_pg_mcxt_switch(sift_pg_w6b_top_xact_mcxt());
        let mut ldr_raw = ptr::null_mut();
        pg_rs_call(par.storage.summaries.cast(), |eb| {
            crate::status_of(eb, sift_pg_w6b_par_enter(&mut ldr_raw))
        });
        let ldr = ldr_raw.cast::<CParLeader>();
        let mut header: ParShared = ptr::read(hdr);
        let size = layout_par(par, &mut header);
        let _ = sift_pg_mcxt_switch(old);
        let mut setup_ok = false;
        let parts_sz = size_of::<CHandoffLen>() * (par.nworkers + 1) as usize;
        pg_rs_call(par.storage.summaries.cast(), |eb| {
            crate::status_of(
                eb,
                sift_pg_w6b_par_setup(
                    ldr.cast(),
                    par.nworkers,
                    size,
                    parts_sz,
                    par.snap,
                    &mut setup_ok,
                ),
            )
        });
        if !setup_ok {
            sift_host_free(ldr);
            return false;
        }
        let sh = (*ldr).shared.cast::<ParShared>();
        {
            ptr::copy_nonoverlapping(&header, sh, 1);
            (*sh).input = *par.input;
            (*sh).merge_share = par.merge_share;
            (*sh).em_dropped = 0;
            sift_pg_w6b_atomic_u64_init(&mut (*sh).next_map_part, 0);
            (*sh).nparticipants = 0;
            (*sh).merge_active = false;
            sift_pg_w6b_par_barrier_init((*sh).phase.as_mut_ptr().cast());
            let pair_ref = sift_f2s_pair_share(par.pm, sh.byte_add((*sh).pairs_off).cast());
            #[cfg(feature = "testing")]
            super::super::pg_leaf::debug1_str(&format!(
                "scope pair shared: descriptor={} payload={} layout={size}",
                size_of_val(&pair_ref),
                sift_f2s_pair_bytes(par.pm.cast())
            ));
            ptr::copy_nonoverlapping(
                (&raw const pair_ref).cast::<u8>(),
                (*sh).pairs.as_mut_ptr(),
                80,
            );
            ptr::write_bytes((*ldr).parts.cast::<u8>(), 0, parts_sz);
            sift_pg_w6b_sfs_init((*sh).fileset.as_mut_ptr().cast(), ldr.cast());
        }
        let mut eb = SiftErrBuf::default();
        let pool = sift_host_alloc(
            sift_pg_w6b_top_xact_mcxt(),
            ptr::null_mut(),
            size_of::<ParPool>(),
            8,
            true,
            &mut eb,
        )
        .cast::<ParPool>();
        (*pool).leader = ldr;
        sift_pg_w6b_pool_detach_register(ldr.cast(), pool.cast(), false);
        sift_pg_w6b_par_barrier_join(
            (*pool).phase.as_mut_ptr().cast(),
            (*sh).phase.as_mut_ptr().cast(),
            (*ldr).pcxt.cast(),
        );
        let label = if par.storage.base == par.storage.summaries.cast() {
            c"sift_col scope".as_ptr()
        } else {
            c"sift_scope".as_ptr()
        };
        let (mut launched, mut launch_ok) = (0i32, false);
        pg_rs_call(par.storage.summaries.cast(), |e| {
            crate::status_of(
                e,
                sift_pg_w6b_par_launch(
                    ldr.cast(),
                    label,
                    par.storage.summaries.cast(),
                    par.nworkers,
                    (*pool).phase.as_mut_ptr().cast(),
                    &mut launched,
                    &mut launch_ok,
                ),
            )
        });
        if !launch_ok {
            return false;
        }
        par.pool = pool;
        (*sh).nparticipants = launched + 1;
        sift_pg_w6b_par_barrier_await(
            (*pool).phase.as_mut_ptr().cast(),
            (*sh).nparticipants,
            sift_pg_w6b_par_barrier_event(),
        );
        true
    }
}
pub(super) fn pool_end(par: &mut CF2ScopePar) {
    let pool = par.pool;
    if pool.is_null() {
        return;
    }
    let ldr = unsafe { (*pool).leader };
    unsafe {
        sift_pg_w6b_pool_detach_register(ldr.cast(), pool.cast(), true);
        sift_pg_w6b_par_barrier_leave((*pool).phase.as_mut_ptr().cast());
        sift_pg_w6b_par_end(ldr.cast());
        sift_host_free(ldr);
        sift_host_free(pool);
    }
    par.pool = ptr::null_mut();
}
pub(crate) unsafe fn sift_f2s_par_end(par: *mut CF2ScopePar) {
    if !par.is_null() && !unsafe { (*par).pool }.is_null() {
        unsafe { pool_end(&mut *par) };
    }
}
pub(super) fn make_header(par: &CF2ScopePar, cfg: &CScopeCfgFull, mode: i32) -> ParShared {
    let run = unsafe { &*cfg.run.cast::<CF2ScopeRun>() };
    let maint_lock = if run.maintenance {
        ACCESS_SHARE_LOCK
    } else {
        NO_LOCK
    };
    let mut hdr: ParShared = FromZeros::new_zeroed();
    hdr.common.heaprelid = unsafe { sift_pg_rel_oid(par.heap) };
    hdr.common.indexrelid = unsafe { sift_pg_rel_oid(par.storage.summaries.cast()) };
    hdr.common.isconcurrent = run.concurrent;
    hdr.common.heaplock = maint_lock;
    hdr.common.indexlock = maint_lock;
    hdr.base_oid = unsafe { sift_pg_rel_oid(par.storage.base.cast()) };
    hdr.mode = mode;
    hdr.ord = cfg.ord;
    hdr.excl_leaf = -1;
    hdr.report_progress = cfg.report_progress;
    hdr
}
pub(crate) unsafe fn sift_f2s_par_maps(
    par_ptr: *mut CF2ScopePar,
    store: *const CF2Store,
    cfg: *mut CScopeCfgFull,
    maps: *mut CScopeMapMeasures,
) -> bool {
    let par = unsafe { &mut *par_ptr };
    let mut hdr = unsafe { make_header(par, &*cfg, MODE_MAPS) };
    hdr.spec.mem_budget = par.share as u64;
    if !unsafe { launch(par, &hdr) } {
        par.nworkers = 0;
        return false;
    }
    let ldr = unsafe { (*par.pool).leader };
    let sh = unsafe { (*ldr).shared.cast::<ParShared>() };
    let parts = unsafe { (*ldr).parts.cast::<CHandoffLen>() };
    unsafe {
        participate(
            &par.storage,
            par.heap,
            par.snap,
            sh,
            parts,
            0,
            ptr::null_mut(),
        );
        sift_pg_w6b_par_barrier_lead(
            (*par.pool).phase.as_mut_ptr().cast(),
            sift_pg_w6b_par_barrier_event(),
        );
        let sort = sift_f2s_maps_sort(cfg.cast());
        for who in 0..(*sh).nparticipants {
            let mut r: CHandoffReader = FromZeros::new_zeroed();
            let len = *parts.add(who as usize);
            handoff_open(sh, who, MODE_MAPS, len, &mut r);
            let mut off = 0u64;
            let step = (size_of::<CSiftScopeMapMeasure>() + size_of::<u64>()) as u64;
            while off < len.raw_len {
                let mut m: CSiftScopeMapMeasure = FromZeros::new_zeroed();
                let mut count = 0u64;
                sift_handoff_read(
                    (&raw mut r).cast(),
                    off,
                    size_of::<CSiftScopeMapMeasure>() as u64,
                    (&raw mut m).cast(),
                );
                sift_handoff_read(
                    (&raw mut r).cast(),
                    off + size_of::<CSiftScopeMapMeasure>() as u64,
                    size_of::<u64>() as u64,
                    (&raw mut count).cast(),
                );
                sift_f2s_maps_sort_put(sort.cast(), &raw const m, count);
                off += step;
            }
            sift_handoff_reader_close((&raw mut r).cast());
        }
        sift_f2s_maps_pick(sort, store.cast(), cfg.cast(), maps.cast());
    }
    true
}
unsafe extern "C" fn finish_ranges_cb(job: *const SiftScopeMergeJobC, arg: *mut c_void) {
    let ldr = arg.cast::<CParLeader>();
    let sh = unsafe { (*ldr).shared.cast::<ParShared>() };
    unsafe {
        Phase::FinishRanges.visit();
        sift_scope_par_merge_worker(
            job.cast_mut(),
            &mut (*sh).merge_plan,
            (*sh).fileset.as_mut_ptr().cast(),
            c"mshard".as_ptr(),
            merge_handoff_shm(sh),
        );
        sift_pg_w6b_par_wait(ldr.cast());
        sift_pg_w6b_progress_build_phase(
            c"summaries".as_ptr(),
            u64::from((*sh).merge_plan.active_items),
        );
    }
}
pub(crate) unsafe fn sift_f2s_par_build(
    par_ptr: *mut CF2ScopePar,
    cfg_ptr: *const CScopeCfgFull,
    excl_leaf: i32,
    spec: &CScopeBuildSpec,
    dim_plan: *const CScopeDimPlan,
    out: *mut StringInfoDataC,
) -> bool {
    unsafe {
        let (par, cfg) = (&mut *par_ptr, &*cfg_ptr);
        let mut hdr = make_header(par, cfg, MODE_BUILD);
        if !dim_plan.is_null() && (*dim_plan).ndict > 0 {
            hdr.dict_n = (*dim_plan).ndict;
            hdr.dict_bytes = dim_plan_bytes(dim_plan);
        }
        if par.nworkers == 0 || (par.pool.is_null() && !launch(par, &hdr)) {
            return false;
        }
        let pool = par.pool;
        let ldr = (*pool).leader;
        let sh = &mut *(*ldr).shared.cast::<ParShared>();
        let parts = (*ldr).parts.cast::<CHandoffLen>();
        sh.nrings = cfg.nrings;
        sh.ring_leaf = cfg.ring_leaf;
        sh.ring_unit = cfg.ring_unit;
        sh.excl_leaf = excl_leaf;
        if !cfg.map_meas.is_null() {
            ptr::copy_nonoverlapping(cfg.map_meas, &mut sh.maps, 1);
        }
        if !cfg.list_meas.is_null() {
            sh.lists = *cfg.list_meas.cast::<CSiftScopeListMeasures>();
        }
        sh.spec = *spec;
        sh.spec.multi_part_ids = spec.multi_part_ids
            || (!spec.source.is_null() && {
                let ps = &*spec
                    .source
                    .cast::<crate::scope::store::types::CScopePartSource>();
                ps.write_owners.is_some() && ps.multi_part_ids
            });
        sh.spec.source = ptr::null();
        sh.spec.map_meas = ptr::null();
        sh.spec.list_meas = ptr::null();
        sh.spec.output = ptr::null_mut();
        sh.spec.scratch = ptr::null_mut();
        sh.spec.em_dropped = ptr::null_mut();
        sh.spec.end_peak_bytes = ptr::null_mut();
        sh.spec.envelope = ptr::null_mut();
        sh.spec.pool_budget = ptr::null_mut();
        sh.spec.mem_budget = par.share as u64;
        sh.spec.pool_limit = sift_f2s_obj_limit().min(par.share as u64 / 8);
        if !dim_plan.is_null() && (*dim_plan).ndict > 0 {
            let dbytes = dim_plan_bytes(dim_plan);
            if sh.dict_lens_off != 0 && (*dim_plan).ndict <= sh.dict_n && dbytes <= sh.dict_bytes {
                sift_f2s_dim_plan_pack(
                    dim_plan.cast(),
                    (sh as *mut ParShared).byte_add(sh.dict_lens_off).cast(),
                    (sh as *mut ParShared).byte_add(sh.dict_data_off).cast(),
                );
            } else {
                sift_f2s_dim_plan_write_fs(
                    sh.fileset.as_mut_ptr().cast(),
                    c"pdict".as_ptr(),
                    dim_plan.cast(),
                );
                sh.dict_lens_off = 0;
            }
            sh.dict_n = (*dim_plan).ndict;
            sh.dict_bytes = dbytes;
        }
        sh.mode = MODE_BUILD;
        sift_pg_w6b_atomic_u64_init(&mut sh.granule_visits, 0);
        let key_bytes = sift_scope_build_key_bytes(spec.shape, spec.time_leaf >= 0) as u64;
        if (spec.slice_base != 0 || sift_pg_w6b_temp_file_limit() == 0)
            && u64::from(BUILDER_PART) * u64::from((*par.pm).nkeys) * key_bytes > par.share as u64
        {
            sh.spec.key_shard_n = sh.nparticipants as u32;
        }
        let ev = sift_pg_w6b_par_barrier_event();
        sift_pg_w6b_par_barrier_lead((*pool).phase.as_mut_ptr().cast(), ev);
        participate(
            &par.storage,
            par.heap,
            par.snap,
            sh,
            parts,
            0,
            ptr::null_mut(),
        );
        let aborted = sift_pg_w6a_maint_step_lock_waiter();
        if !aborted {
            Phase::CollectObjects.visit();
            sift_pg_w6b_par_barrier_lead((*pool).phase.as_mut_ptr().cast(), ev);
            if sh.report_progress {
                sift_pg_w6b_progress_phase(SIFT_F2_PHASE_SCOPE);
            }
            let merge_budget = if par.merge_share > 0 {
                par.merge_share
            } else {
                par.share
            };
            let cur = sift_host_current_mcxt();
            let mut mcx = ptr::null_mut();
            pg_rs_call(par.storage.summaries.cast(), |eb| {
                crate::status_of(
                    eb,
                    sift_pg_w6b_mcxt_exact_create(
                        cur,
                        c"sift scope parallel merge".as_ptr(),
                        &mut mcx,
                    ),
                )
            });
            let mut mem = CMemTracker::default();
            sift_pg_w6b_mem_init_sub(
                &mut mem,
                c"scope_par_merge".as_ptr(),
                mcx,
                merge_budget as u64,
            );
            let mut pb = SiftScopePoolBudgetC {
                used: 0,
                peak: 0,
                limit: merge_budget as u64,
                live_cx: mcx,
            };
            let old = sift_pg_mcxt_switch(mcx);
            let mut mr = ParMergeReaders {
                np: 0,
                readers: ptr::null_mut(),
                metas: ptr::null_mut(),
                src: ptr::null_mut(),
            };
            open_merge_readers(sh, parts, sh.nparticipants, &mut mr);
            let mut lspec = *spec;
            lspec.mem_budget = merge_budget as u64;
            lspec.pool_limit = sift_f2s_obj_limit().min(merge_budget as u64 / 8);
            lspec.pool_budget = &mut pb;
            let mut flat_wr = SiftScopeWriteC::default();
            if lspec.output.is_null() && !out.is_null() {
                flat_wr.append = (sift_scope_write_flat as *const u8).cast();
                flat_wr.arg = out.cast();
                flat_wr.len = (*out).len as u64;
                lspec.output = &mut flat_wr;
            }
            let mut peak = 0u64;
            let mut job = SiftScopeMergeJobC::default();
            job.spec = (&raw mut lspec).cast();
            job.pm = par.pm.cast_mut();
            job.src = mr.src;
            job.nsrc = sh.nparticipants as u32;
            job.peak_bytes = &mut peak;
            sh.merge_active =
                sift_scope_par_merge_plan(&mut job, sh.nparticipants, &mut sh.merge_plan);
            if sh.merge_active {
                if sh.merge_handoff_bytes > 0 {
                    sift_scope_par_merge_set_handoff(&mut sh.merge_plan, sh.merge_handoff_bytes);
                }
                sift_pg_w6b_progress_build_phase(
                    c"spill_merge".as_ptr(),
                    u64::from(sh.merge_plan.active_items),
                );
                RANGE_DONE_PGSTAT.with(|c| c.set(false));
                job.range_done = (range_done_cb as *const u8).cast();
            }
            if sh.report_progress {
                let mut is_part = false;
                sift_pg_w6b_progress_set_parts_total(
                    par.heap,
                    2 * i64::from(sh.merge_plan.active_items) + 1,
                    &mut is_part,
                );
                if !is_part {
                    sh.merge_plan.report_ranges = true;
                    RANGE_DONE_PGSTAT.with(|c| c.set(true));
                }
            }
            sift_pg_w6b_par_barrier_lead((*pool).phase.as_mut_ptr().cast(), ev);
            sift_pg_w6b_par_barrier_finish((*pool).phase.as_mut_ptr().cast());
            if sh.merge_active {
                job.await_ranges = (finish_ranges_cb as *const u8).cast();
                job.range_arg = ldr.cast();
                sift_scope_par_merge_finish(
                    &mut job,
                    &mut sh.merge_plan,
                    sh.fileset.as_mut_ptr().cast(),
                    c"mshard".as_ptr(),
                    merge_handoff_shm(sh),
                );
            } else {
                let _ = sift_pg_mcxt_switch(old);
                sift_pg_w6b_par_wait(ldr.cast());
                let _ = sift_pg_mcxt_switch(mcx);
                sift_pg_w6b_progress_build_phase(c"summaries".as_ptr(), u64::from((*job.pm).nkeys));
                sift_scope_merge(
                    &mut job,
                    if lspec.output.is_null() {
                        out.cast()
                    } else {
                        ptr::null_mut()
                    },
                );
            }
            peak = peak.max(sift_pg_w6b_mem_used(&mut mem) as u64);
            close_merge_readers(&mut mr);
            sift_pg_w6b_mem_end(&mut mem);
            let _ = sift_pg_mcxt_switch(old);
            sift_pg_w6b_mem_delete_release(mcx);
            with_refreshes(|r| {
                r.merge_peak_bytes = peak as i64;
                r.par_workers = sh.nparticipants - 1;
            });
            sift_pg_w6b_note_par_workers(sh.nparticipants - 1);
            sift_pg_w6b_note_granule_visits(sift_pg_w6b_atomic_u64_read(&mut sh.granule_visits));
        }
        pool_end(par);
        if aborted {
            return false;
        }
        with_refreshes(|r| r.par_built += 1);
        true
    }
}
