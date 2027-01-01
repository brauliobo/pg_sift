use super::*;
use crate::cube::out::OutRef;
use crate::f2::scope::store::common::mcxt_create_switch;
use crate::scope::store::refresh::budget::CSiftScopeRefreshBudget;
use crate::scope::store::types::CScopeObjectOutput;
use sift_pg_base::pg::RegisteredSnap;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::zero::FromZeros;
#[cfg(feature = "testing")]
use sift_pg_sys::pg::GetMemoryChunkSpace;
pub(super) unsafe fn build_summary_parts(
    storage: &CScopeStorageFull,
    scan: &mut CScopeCursor,
    cfg: &mut CScopeCfgFull,
    par: *mut CF2ScopePar,
    keep_pairs: bool,
    flags: u32,
    summary: Option<&mut SiftPartDesc>,
    envelope: &mut CMemTracker,
) -> CSiftManifestScopeRef {
    unsafe {
        let rel = storage.summaries;
        let store = scan.store.cast::<CF2Store>();
        let pm = scan.pm;
        let mut maps: CScopeMapMeasures = FromZeros::new_zeroed();
        let mut lists: CSiftScopeListMeasures = FromZeros::new_zeroed();
        let mut spec: CScopeBuildSpec = FromZeros::new_zeroed();
        let mut dim_plan = CScopeDimPlan::default();
        let mut out: CScopeObjectOutput = FromZeros::new_zeroed();
        let started = sift_pg_w6a_maint_step_bytes();
        if !storage.reserve_publication(started) {
            crate::pg_result(scan.rel, || scan.close());
            return FromZeros::new_zeroed();
        }
        let frontier_in = (*scan.input).frontier;
        if !frontier_in.is_null() {
            let mut fscan: CScopeCursor = FromZeros::new_zeroed();
            fscan.input = frontier_in.cast_mut();
            fscan.rel = scan.rel;
            fscan.heap = scan.heap;
            fscan.store = scan.store;
            fscan.cfg = core::ptr::from_mut(cfg).cast();
            fscan.snap = scan.snap;
            fscan.pm = scan.pm;
            {
                let cur = sift_host_current_mcxt();
                pg_rs_call(rel.cast(), |eb| {
                    sift_pg_mcxt_create(
                        sift_pg_base::pg::context(cur),
                        c"sift scope frontier shape".as_ptr(),
                        false,
                        &mut fscan.cx,
                        eb,
                    )
                });
                crate::pg_try_fn(rel.cast(), || {
                    crate::scope::store::cfg::maps::sift_rs_f2b_maps_infer(
                        (&raw mut fscan).cast(),
                        core::ptr::from_mut(cfg).cast(),
                        (&raw mut maps).cast(),
                    )
                });
                crate::pg_result(fscan.rel, || fscan.close());
                crate::pg_result(rel.cast(), || host_mcxt_delete(fscan.cx));
            }
        } else if par.is_null()
            || !sift_f2s_maps_possible(&*store.cast::<crate::scope::store::cfg::structs::CF2Store>(), cfg)
            || !sift_f2s_par_maps(&mut *par, &*store, cfg, &mut maps)
        {
            crate::pg_try_fn(rel.cast(), || {
                crate::scope::store::cfg::maps::sift_rs_f2b_maps_infer(
                    core::ptr::from_mut(scan).cast(),
                    core::ptr::from_mut(cfg).cast(),
                    (&raw mut maps).cast(),
                )
            });
        }
        if sift_pg_w6a_maint_step_lock_waiter() {
            crate::pg_result(scan.rel, || scan.close());
            return FromZeros::new_zeroed();
        }
        sift_f2s_lists_infer(scan, cfg, &mut lists);
        sift_f2s_spec_init(
            &*sift_scope_am_owner(storage).cast::<sift_abi::HostRel>(),
            &*store,
            cfg,
            scan.snap.cast::<sift_abi::HostSnap>().as_ref(),
            0,
            &mut spec,
        );
        spec.flags |= flags | if !cfg.mem.is_null() { SIFT_SMETA_CODED_MEM } else { 0 };
        spec.envelope = core::ptr::from_mut(envelope).cast();
        crate::pg_result(scan.rel, || infer_shapes(scan, &spec));
        #[cfg(feature = "testing")]
        if cfg.report_progress {
            super::super::pg_leaf::debug1_str(&format!(
                "scope summary shapes parts={} windows={} max={} peak={} dir={} zones={} dimensions={}",
                scan.opened,
                scan.windows,
                scan.max_window,
                scan.peak,
                scan.directory_bytes,
                scan.zone_bytes,
                scan.dim_zones
            ));
        }
        let cl = if spec.row_filter {
            0
        } else {
            crate::pg_result_val(rel.cast::<sift_abi::HostRel>().as_ref(), || f2s_clustering(scan, &*pm))
        };
        let excl_leaf = sift_f2s_decide(scan, cfg, &*store, cl, &mut spec);
        crate::pg_result(rel.cast(), || sift_f2s_dims_infer(scan, cfg, &mut spec, &mut dim_plan));
        if use_l1_meas_only(sift_pg_base::pg::held(rel.cast::<sift_abi::HostRel>()), &spec.shape) {
            spec.flags |= SIFT_SMETA_L1_MEAS_ONLY;
        }
        crate::pg_result(scan.rel, || scan.close());
        spec.nrows = (*scan.input).sums.rows;
        spec.source = (&raw const scan.source).cast();
        #[cfg(feature = "testing")]
        if cfg.report_progress {
            use super::super::pg_leaf::{debug1_str, sift_pg_mcxt_allocated};
            {
                let pid = sift_pg_base::pg::externs::MyProcPid;
                let input = GetMemoryChunkSpace(scan.input.cast());
                let leader = input + sift_pg_mcxt_allocated(sift_host_current_mcxt()) as usize;
                let retained = input + GetMemoryChunkSpace(scan.stats) + sift_pg_mcxt_allocated(scan.cx) as usize;
                debug1_str(&format!("scope summary samples={}", scan.samples));
                debug1_str(&format!("scope inference pid={pid} leader={leader} retained={retained}"));
            }
        }
        sift_pg_w6b_progress_build_phase(c"scan".as_ptr(), spec.nrows);
        if cfg.report_progress {
            sift_pg_w6b_scan_progress((*scan.input).sums.pages, spec.nrows);
        }
        if sift_pg_w6a_maint_step_lock_waiter() {
            return FromZeros::new_zeroed();
        }
        let mut budget = CSiftScopeRefreshBudget::new(sift_host_current_mcxt(), spec.mem_budget);
        budget.bind(&mut spec);
        budget.attach(&mut out);
        spec.output = OutRef::new(&mut out.pool);
        let parallel = !par.is_null() && sift_f2s_par_build(par, cfg, i32::from(excl_leaf), &spec, &dim_plan);
        if sift_pg_w6a_maint_step_lock_waiter() {
            out.close();
            return FromZeros::new_zeroed();
        }
        if parallel {
            sift_pg_w6b_scope_note(c"parallel", false);
        } else {
            build_serial(scan, i32::from(excl_leaf), &spec, &dim_plan);
            sift_pg_w6b_scope_note(c"build", true);
        }
        if sift_pg_w6a_maint_step_lock_waiter() {
            out.close();
            return FromZeros::new_zeroed();
        }
        with_refreshes(|r| r.reread_granules += i64::from((*scan.input).sums.granules));
        sift_pg_w6b_progress_build_phase(c"write".as_ptr(), 1);
        let built_ref = crate::pg_result_val(storage.summaries.cast::<sift_abi::HostRel>().as_ref(), || {
            storage.write_object(
                cfg.ord,
                &mut out,
                0,
                (*pm).nkeys,
                spec.flags,
                ptr::null_mut(),
                ptr::null(),
                keep_pairs,
                summary.map_or(ptr::null_mut(), |p| ptr::from_mut(p).cast()),
                started,
            )
        });
        crate::host::sift_progress_build_count(1, 1);
        if parallel && cfg.report_progress {
            sift_pg_w6b_progress_incr_part_done(sift_pg_base::pg::held(scan.heap));
        }
        built_ref
    }
}
impl ScopeBuild<'_> {
    unsafe fn build_storage_summary(
        self,
        storage: &CScopeStorageFull,
        cfg: &mut CScopeCfgFull,
        pairs: Option<&mut SiftScopePairMapC>,
        keep_pairs: bool,
        flags: u32,
        summary: Option<&mut SiftPartDesc>,
    ) -> CSiftManifestScopeRef {
        unsafe {
            let Self { heap, store, mr, snap, .. } = self;
            let mut pairs = pairs.map_or(ptr::null_mut(), ptr::from_mut);
            let owner = sift_scope_am_owner(storage);
            let mut scan: CScopeCursor = FromZeros::new_zeroed();
            scan.rel = storage.base.cast();
            scan.heap = heap;
            scan.store = ptr::from_ref(store).cast_mut().cast();
            scan.cfg = core::ptr::from_mut(cfg).cast();
            scan.snap = snap;
            let mut envelope = CMemTracker::default();
            let load_pairs = pairs.is_null();
            let cur = sift_host_current_mcxt();
            pg_rs_call(storage.base.cast(), |eb| {
                sift_pg_mcxt_create(
                    sift_pg_base::pg::context(cur),
                    c"sift scope scan part".as_ptr(),
                    false,
                    &mut scan.cx,
                    eb,
                )
            });
            sift_pg_w6b_mem_init_sub(
                &mut envelope,
                c"scope_summary",
                sift_pg_base::pg::context(cur),
                sift_f2s_build_mem(cfg),
            );
            if !cfg.explicit_rings {
                cfg.nrings = i32::from(cfg.time_leaf >= 0);
            }
            if load_pairs {
                cfg.mem = sift_f2s_mem_open(
                    sift_pg_base::pg::held(heap),
                    &*owner.cast::<sift_abi::HostRel>(),
                    ptr::from_ref(store).cast(),
                    cfg,
                    true,
                )
                .cast();
                pairs = crate::pg_result_val(owner.cast::<sift_abi::HostRel>().as_ref(), || {
                    super::super::pair_pages_rt::build_pairs(&*heap, &*owner.cast(), cfg, snap)
                });
                (*pairs).from_btree &= !keep_pairs && summary.is_none();
                cfg.mem = sift_f2s_mem_open(
                    &*heap,
                    &*owner.cast::<sift_abi::HostRel>(),
                    ptr::from_ref(store).cast(),
                    cfg,
                    false,
                )
                .cast();
            }
            scan.pm = pairs.cast();
            if !storage.build.is_null() && !(*storage.build).am_state.is_null() {
                scan.input = (*storage.build).am_state.cast();
            } else {
                crate::pg_result(scan.rel, || scan.capture(mr, flags));
            }
            scan.bind_source();
            let sort_bytes =
                if sift_f2s_maps_possible(store, cfg) { (sift_f2s_build_mem(cfg) / 8) as usize } else { 0 };
            let par = sift_f2s_par_begin(
                storage,
                sift_pg_base::pg::held(heap),
                cfg,
                pairs,
                scan.input,
                sift_pg_base::pg::held(snap),
                sort_bytes,
            );
            let built_ref =
                build_summary_parts(storage, &mut scan, cfg, par, keep_pairs, flags, summary, &mut envelope);
            sift_f2s_par_end(par);
            if load_pairs {
                spm_free(pairs);
            }
            crate::pg_result(scan.rel, || scan.close());
            crate::pg_result(storage.base.cast(), || host_mcxt_delete(scan.cx));
            sift_pg_w6b_mem_end(&mut envelope);
            built_ref
        }
    }
    pub(crate) unsafe fn build_separate(
        self,
        storage: &CScopeStorageFull,
        pairs: Option<&mut SiftScopePairMapC>,
        maintenance: Option<(&CF2ScopeRun, bool, &mut SiftPartDesc)>,
    ) -> CSiftManifestScopeRef {
        unsafe {
            let (cx, old) = mcxt_create_switch(
                storage.summaries.cast::<sift_abi::HostRel>().as_ref(),
                c"sift scope summary",
                false,
            );
            let mut mem = CMemTracker::default();
            let mut cfg = ptr::read(self.base);
            let summary = maintenance.map(|(run, report, part)| {
                cfg.run = if run.workers > 0 { ptr::from_ref(run).cast() } else { ptr::null() };
                cfg.report_progress = report;
                part
            });
            let prog = !crate::host::sift_progress_in_build();
            sift_pg_w6b_mem_init_maint(&mut mem, c"scope_build", sift_pg_base::pg::context(cx.cast()));
            if prog {
                sift_pg_w6b_progress_build(&*storage.summaries.cast::<sift_abi::HostRel>(), c"scan");
            }
            let built_ref = self.build_storage_summary(storage, &mut cfg, pairs, false, 0, summary);
            if prog {
                crate::host::sift_progress_build_end();
            }
            let _ = sift_pg_w6b_mem_used(&mut mem);
            sift_pg_w6b_mem_end(&mut mem);
            drop(old);
            sift_pg_w6b_mem_delete_release(sift_pg_base::pg::context(cx.cast()));
            built_ref
        }
    }
}
#[derive(Copy, Clone)]
pub(crate) enum SummaryAction {
    Build,
    Prebuild,
    Validate,
    Refresh(sift_f2_scope_store::refresh::Mode),
}
#[derive(Copy, Clone)]
pub(crate) struct ScopeBuild<'a> {
    pub heap: *mut sift_abi::HostRel,
    pub rel: *mut sift_abi::HostRel,
    pub store: &'a CF2Store,
    pub base: &'a CScopeCfgFull,
    pub mr: &'a CManifestRead,
    pub snap: *mut sift_abi::HostSnap,
}
impl ScopeBuild<'_> {
    pub(crate) fn storage(&self) -> CScopeStorageFull {
        CScopeStorageFull {
            base: self.rel.cast(),
            summaries: self.rel.cast(),
            summary_gen: 0,
            build: ptr::null_mut(),
            publication_cost: 0,
        }
    }
    pub(crate) unsafe fn build(self, prebuild: bool) -> CSiftManifestScopeRef {
        unsafe {
            let mut cfg = ptr::read(self.base);
            self.build_storage_summary(&self.storage(), &mut cfg, None, prebuild, SIFT_SMETA_L2_ONLY, None)
        }
    }
    pub(crate) unsafe fn run(self, action: SummaryAction) -> CSiftManifestScopeRef {
        unsafe {
            let rel = self.rel;
            let (cx, old) = mcxt_create_switch(rel.cast::<sift_abi::HostRel>().as_ref(), c"sift scope summary", false);
            let built = match action {
                SummaryAction::Build => self.build(false),
                SummaryAction::Prebuild => self.build(true),
                SummaryAction::Validate => {
                    crate::pg_result_val(rel.cast::<sift_abi::HostRel>().as_ref(), || self.validate())
                }
                SummaryAction::Refresh(mode) => self.refresh(mode),
            };
            drop(old);
            crate::pg_result(rel, || host_mcxt_delete(cx.cast()));
            crate::host::sift_mem_trim_os();
            built
        }
    }
}
pub(super) unsafe fn load_live_ref(rel: &sift_abi::HostRel, ord: i32, out: &mut CSiftManifestScopeRef) -> bool {
    unsafe {
        let mut meta: SiftColMetaPageData = FromZeros::new_zeroed();
        let mut tlen = 0;
        crate::pg_result(rel.as_ptr(), || {
            sift_pg_col_meta_read_tail(rel, ptr::null_mut(), 0, &mut tlen, (&raw mut meta).cast())
        });
        let refs = crate::pg_result_val(Some(rel), || {
            crate::scope::store::types::sift_pg_manifest_read_scopes(rel, Some(&meta))
        });
        refs.into_iter().find(|r| i32::from(r.scope_ord) == ord && r.flags & SIFT_SCOPEREF_LIVE != 0).is_some_and(|r| {
            *out = r;
            true
        })
    }
}
pub unsafe extern "C" fn sift_f2_scope_pending(rel: *mut sift_abi::HostRel, done: u32) -> bool {
    unsafe {
        let mut store = ptr::null_mut();
        crate::pg_result(rel, || sift_pg_f2_store_open(rel.cast::<sift_abi::HostRel>().as_ref(), &mut store));
        let nscope = sift_f2s_nscopes(&*store.cast());
        for s in 0..nscope {
            if (done & (1u32 << s)) == 0 && sift_f2s_supported(&*store.cast(), s) {
                return true;
            }
        }
        false
    }
}
unsafe fn build_all_inner(
    heap: &sift_abi::HostRel,
    rel: &sift_abi::HostRel,
    action: SummaryAction,
    flags: u8,
    run: &CF2ScopeRun,
    done: u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut store = ptr::null_mut();
        let mut mr: CManifestRead = FromZeros::new_zeroed();
        sift_pg_f2_store_open(Some(rel), &mut store)?;
        sift_pg_w6b_settled_manifest(rel, store.cast(), &mut mr)?;
        let snap = RegisteredSnap::latest()?;
        let nscope = sift_f2s_nscopes(&*store.cast());
        let mut refs: Vec<CSiftManifestScopeRef> = Vec::with_capacity(nscope.max(1) as usize);
        let mut committed = false;
        for s in 0..nscope {
            if (done & (1u32 << s)) != 0 || !sift_f2s_supported(&*store.cast(), s) {
                continue;
            }
            let mut sc = CScopeCfgFull::default();
            sift_f2s_cfg(rel, &*store.cast(), s, &mut sc);
            sc.run = core::ptr::from_ref(run).cast();
            let mut r = ScopeBuild {
                heap: heap.as_ptr(),
                rel: rel.as_ptr(),
                store: &*store.cast(),
                base: &sc,
                mr: &mr,
                snap: snap.as_ptr(),
            }
            .run(action);
            r.flags = flags;
            refs.push(r);
        }
        let replaced = super::super::storage_rt::commit_scopes(rel, &mut refs, Some(&mut committed))?;
        drop(refs);
        drop(snap);
        Ok(replaced)
    }
}
pub(super) unsafe fn build_all(
    heap: &sift_abi::HostRel,
    rel: &sift_abi::HostRel,
    action: SummaryAction,
    flags: u8,
    run: &CF2ScopeRun,
    done: u32,
) -> bool {
    let mut replaced = false;
    unsafe {
        crate::pg_result(rel.as_ptr(), || {
            replaced = build_all_inner(heap, rel, action, flags, run, done)?;
            Ok(())
        });
    }
    replaced
}
pub unsafe extern "C" fn sift_f2_scope_build(heap: *mut sift_abi::HostRel, rel: *mut sift_abi::HostRel, done: u32) {
    let run = CF2ScopeRun { workers: sift_pg_w6b_max_par_maint_workers(), ..Default::default() };
    let _ = unsafe { build_all(&*heap, &*rel, SummaryAction::Build, SIFT_SCOPEREF_ACTIVE, &run, done) };
}
pub unsafe extern "C" fn sift_f2_scope_prebuild(heap: *mut sift_abi::HostRel, rel: *mut sift_abi::HostRel, done: u32) {
    let run = CF2ScopeRun { workers: sift_pg_w6b_max_par_maint_workers(), concurrent: true, ..Default::default() };
    let _ = unsafe { build_all(&*heap, &*rel, SummaryAction::Prebuild, SIFT_SCOPEREF_PREBUILT, &run, done) };
}
pub unsafe extern "C" fn sift_f2_scope_validate(heap: *mut sift_abi::HostRel, rel: *mut sift_abi::HostRel) -> bool {
    let run = CF2ScopeRun {
        workers: sift_pg_w6b_max_par_maint_workers(),
        concurrent: true,
        sort_resident: true,
        maintenance: false,
        _pad: 0,
    };
    unsafe { build_all(&*heap, &*rel, SummaryAction::Validate, SIFT_SCOPEREF_ACTIVE, &run, 0) }
}
unsafe extern "C" fn copy_summary(arg: *mut c_void, off: u64, len: u64, out: *mut c_char) {
    unsafe {
        let copy = &mut *arg.cast::<CScopeCopy>();
        let sec = &*copy.sec;
        crate::pg_result(copy.rel, || {
            sift_pg_part_read_sec_bytes(
                copy.rel.cast::<sift_abi::HostRel>().as_ref(),
                copy.part,
                copy.sec,
                off,
                len,
                out.cast(),
            )
        });
        copy.crc = sift_pg_w6b_crc32c_step(copy.crc, out.cast(), len as usize, false, false);
        if off + len == sec.len {
            copy.crc = sift_pg_w6b_crc32c_step(copy.crc, ptr::null(), 0, false, true);
            if (sec.flags & SIFT_SEC_FLAG_NO_CRC) == 0 && copy.crc != sec.crc32c {
                crate::pg_result(copy.rel, || {
                    sift_pg_w5a_corrupt(copy.rel, c"Scope section checksum mismatch.".as_ptr())
                });
            }
        }
    }
}
pub unsafe extern "C" fn sift_f2_scope_move(rel: *mut sift_abi::HostRel, ord: i32) {
    unsafe {
        let mut expect = CSiftManifestScopeRef::default();
        let (mut moved_ref, mut moved) = (CSiftManifestScopeRef::default(), false);
        crate::pg_result(rel, || sift_pg_w4_horizon_begin(rel));
        if load_live_ref(&*rel, ord, &mut expect) {
            let part = crate::pg_result_val(rel.as_ref(), || {
                crate::scope::store::pg_leaf::sift_pg_part_open(rel.as_ref(), expect.header_blk, expect.meta_gen)
            })
            .as_ptr();
            let mut sec = sift_pg_w5a_part_section(&*part, SEC_SCOPE_HDR);
            if sec.is_null() {
                sec = sift_pg_w5a_part_section(&*part, SEC_SCOPE_ROOT);
            }
            if sec.is_null() {
                sift_pg_w4_horizon_end(rel);
                crate::pg_result(rel, || sift_pg_w5a_corrupt(rel, c"Missing scope section.".as_ptr()));
            }
            let s = &*sec;
            let mut copy = CScopeCopy { rel, part, sec, crc: 0 };
            let mut input =
                crate::shared::CSecInput { tag: s.tag, flags: SIFT_SEC_FLAG_REQUIRED, ..Default::default() };
            if (s.flags & SIFT_SEC_FLAG_INLINE) != 0 {
                let mut data = ptr::null_mut();
                crate::pg_result(rel, || {
                    sift_pg_w6b_part_read_sec_alloc(
                        rel.cast::<sift_abi::HostRel>().as_ref(),
                        part,
                        s.tag,
                        &mut input.len,
                        &mut data,
                    )
                });
                input.data = data.cast();
            } else {
                copy.crc = sift_pg_w6b_crc32c_step(0, ptr::null(), 0, true, false);
                input.len = s.len;
                input.fill = Some(copy_summary);
                input.fill_arg = (&raw mut copy).cast();
            }
            let mut new_gen = 0u64;
            crate::pg_result(rel, || sift_pg_w6b_manifest_new_gen(rel, 1, &mut new_gen));
            let nrows = (*part.cast::<sift_pg_col::host::types::CSiftPart>()).hdr().nrows as u32;
            moved_ref = sift_f2s_write_summary(&*rel, ord, (&raw const input).cast(), new_gen, nrows, ptr::null_mut());
            moved = true;
        }
        sift_pg_w4_horizon_end(rel);
        if moved {
            crate::pg_result_val(rel.cast::<sift_abi::HostRel>().as_ref(), || {
                super::super::storage_rt::commit_scopes_cas(
                    &*rel,
                    core::slice::from_mut(&mut moved_ref),
                    core::slice::from_ref(&expect),
                )
            });
        }
    }
}
pub unsafe extern "C" fn sift_f2_scope_move_tail(
    rel: *mut sift_abi::HostRel,
    ord: i32,
    gen_val: u64,
    header: u32,
    cut: u32,
    to: *const c_void,
    nto: i32,
) -> bool {
    unsafe {
        let mut cur = CSiftManifestScopeRef::default();
        let targets = sift_pg_base::guard::opt_slice(to.cast(), nto.max(0) as usize);
        let mut moved = None;
        crate::pg_result(rel, || sift_pg_w4_horizon_begin(rel));
        if load_live_ref(&*rel, ord, &mut cur) && cur.meta_gen == gen_val && cur.header_blk == header {
            let part = crate::pg_result_val(rel.as_ref(), || {
                crate::scope::store::pg_leaf::sift_pg_part_open(rel.as_ref(), cur.header_blk, cur.meta_gen)
            })
            .as_ptr();
            if !(*part).is_packed && (*part).remote.is_null() {
                sift_f2s_unnamed_written(&*rel);
                moved = Some(crate::pg_result_val(rel.as_ref(), || {
                    crate::scope::store::types::move_part_tail(&*rel, &*part, cut, targets, None)
                }));
            }
        }
        sift_pg_w4_horizon_end(rel);
        let Some(mv) = moved else {
            if !targets.is_empty() {
                crate::pg_result(rel, || crate::scope::store::types::sift_pg_fsm_release(&*rel, targets, 0));
            }
            return false;
        };
        let mut upd = cur;
        upd.header_blk = mv.header_blk;
        let mut applied = false;
        crate::pg_result(rel, || {
            crate::scope::store::types::sift_pg_manifest_commit_scopes(
                &*rel,
                core::slice::from_mut(&mut upd),
                Some(core::slice::from_ref(&cur)),
                sift_pg_base::guard::opt_slice(mv.freed, mv.nfreed as usize),
                Some(&mut applied),
                None,
            )
        });
        if !applied {
            crate::pg_result(rel, || {
                crate::scope::store::types::sift_pg_fsm_release(
                    &*rel,
                    sift_pg_base::guard::opt_slice(mv.made, mv.nmade as usize),
                    0,
                )
            });
        } else if (cur.flags & SIFT_SCOPEREF_LINEAGE) != 0 {
            crate::pg_result(rel, || sift_pg_w6b_transform_repoint(&*rel, &cur, &upd));
        }
        sift_f2s_unnamed_named(rel);
        applied
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_scope_scope_store_build_rt_summary_build: sift_pg_base::FnTable<6> = sift_pg_base::FnTable([
    sift_f2_scope_build as *const (),
    sift_f2_scope_move as *const (),
    sift_f2_scope_move_tail as *const (),
    sift_f2_scope_pending as *const (),
    sift_f2_scope_prebuild as *const (),
    sift_f2_scope_validate as *const (),
]);
