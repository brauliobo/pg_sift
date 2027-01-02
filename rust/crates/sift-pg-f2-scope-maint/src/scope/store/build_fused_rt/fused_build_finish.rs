use super::super::absorb_rt::sift_pg_f2_store_open;
use super::super::build_rt::{sift_f2s_decide, sift_f2s_parts_rows, sift_f2s_spec_init, use_l1_meas_only};
use super::super::ent_cb_rt::sift_f2s_source;
use super::super::ent_rt::{parts_new, sift_f2s_leaf_direct, sift_f2s_leaf_shape};
use super::super::fuse_rt::scope_file_name;
use super::super::fuse_rt::{close_sources, open_sources};
use super::super::pack_open::CSiftManifestScopeRef;
use super::super::pairs_probe::FuseParts;
use super::super::pg_leaf::enter_temp_mcxt;
use super::super::pg_leaf::sift_pg_mcxt_create;
use super::super::slot_meta_rt::sift_f2s_parts_of_manifest;
use super::super::structs::{CScopeParts, CScopeSlot};
use super::*;
use crate::cube::abi::Section;
use crate::f2::cube::abi::{SiftScopeMergeJobC, SiftScopeMetaC, SiftScopePairMapC, SiftScopePartMapEntryC};
use crate::f2::cube::build_end::emit::exports::sift_rs_f2a_scope_build_end;
use crate::f2::cube::build_time::sift_scope_build_abort;
use crate::f2::cube::object::{sift_rs_f2a_scope_meta_close, sift_rs_f2a_scope_meta_open_range};
use crate::f2::cube::pairmap::sift_spm_cluster_auto;
use crate::f2::cube::spill::Spill;
use crate::scope::store::Phase;
use crate::scope::store::abi::{
    CF2ScopeFuse, CFuseParSrcs, CScopeBuildSpec, CScopeLeafShape, CScopeStorageFull, SIFT_SCOPE_PART_ALIGN_GRANS,
    SIFT_SCOPEREF_PREBUILT, SIFT_SMETA_CLUSTERED, SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_L2_ONLY,
    SIFT_SMETA_OPEN_LAZY_TOPK, with_refreshes,
};
use crate::scope::store::cfg::api::sift_f2s_cfg;
use crate::scope::store::cfg::maps::sift_f2s_bind_maps;
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull};
use crate::scope::store::dims::lin_rt::dims_hold;
use crate::scope::store::list::meas_rt::sift_f2s_bind_lists;
use crate::scope::store::types::CManifestRead;
use crate::scope::store::types::CScopeObjectOutput;
use crate::shared::SiftPartDesc;
use core::borrow::Borrow;
use core::mem::size_of;
use core::ptr;
use sift_f2_scope_store::fuse_plan::{
    FuseSpecHoldCheck, fuse_can_use_phase3_shards, fuse_spec_holds, verify_fuse_parts_covered,
};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::zero::FromZeros;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_fuse_part(
    fz_ptr: *mut CF2ScopeFuse,
    range: i32,
    part_id: u64,
    d: *const SiftPartDesc,
) {
    unsafe {
        let fz = &mut *fz_ptr;
        let (cx, old) = crate::f2::scope::store::common::mcxt_create_switch(
            fz.index.cast::<sift_abi::HostRel>().as_ref(),
            c"sift scope fused part",
            false,
        );
        let mut store = ptr::null_mut();
        crate::pg_result(fz.index, || sift_pg_f2_store_open(fz.index.cast::<sift_abi::HostRel>().as_ref(), &mut store));
        let part = crate::pg_result_val(fz.index.as_ref(), || {
            sift_pg_part_open_desc(fz.index.as_ref(), &*d.cast(), part_id as u32)
        })
        .as_ptr();
        let ngranules = (*part.cast::<sift_pg_col::host::types::CSiftPart>()).hdr().ngranules;
        if ngranules > 0 {
            if fz.wb.is_null() {
                crate::pg_result(fz.index, || worker_builders_init(fz, &mut *store.cast()));
            }
            sift_pg_w6b_mcxt_set_parent(sift_pg_base::pg::context(cx.cast()), sift_pg_base::pg::context(fz.bcx));
            for s in 0..(*fz.h).nscopes {
                let (fs, wb) = (
                    &*fuse_scope_ptr(&mut *fz.h, s),
                    &mut sift_pg_base::guard::opt_slice_mut(fz.wb, (*fz.h).nscopes.max(0) as usize)[s as usize],
                );
                let p_raw = parts_new(
                    &*fz.index,
                    &mut *store,
                    sift_pg_base::pg::held(fz.heap),
                    &wb.cfg,
                    sift_pg_base::pg::held(fz.snap),
                    (&raw mut wb.pm).cast(),
                    1,
                );
                let part_align = sift_f2_scope_store::fuse_plan::fuse_part_align(
                    ngranules,
                    SIFT_SCOPE_PART_ALIGN_GRANS,
                    fs.spec.legacy_f2,
                    (*fz.h).nranges,
                );
                let local_base = sift_scope_build_add_part_owned(
                    &mut *wb.b.cast(),
                    (*d).part_gen,
                    ngranules,
                    if part_align { part_id } else { 0 },
                );
                sift_topk_order_add(
                    &mut *wb.ring_order.as_mut_ptr().cast(),
                    sift_pg_base::pg::context(fz.bcx.cast()),
                    local_base,
                    range as u32,
                );
                let slot = CScopeSlot::new(&*d.cast(), part_id, local_base, ngranules, 0);
                crate::pg_result((*p_raw).relation().as_ptr(), || {
                    (*p_raw).add_slot(slot).map(|slot| slot.part.set(part))
                });
                (*p_raw).excl_leaf = fs.excl_leaf;
                (*p_raw).dim_plan.set(&wb.dim_plan);
                (*p_raw).build = wb.b.cast();
                let src = sift_f2s_source(&*p_raw);
                for g in 0..ngranules {
                    sift_scope_build_on_granule(wb.b.cast(), &src, local_base + g);
                }
            }
        }
        drop(old);
        crate::pg_result(fz.index, || host_mcxt_delete(cx.cast()));
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(super) builders_close(fz: &mut CF2ScopeFuse, unwind: bool) => { let (bcx, wb) = (fz.bcx, fz.wb); if bcx.is_null() { return; } fz.bcx = ptr::null_mut(); fz.wb = ptr::null_mut(); fz.flush_order = ptr::null_mut(); if unwind && !wb.is_null() { for w in opt_slice(wb, (*fz.h).nscopes.max(0) as usize) { sift_scope_build_abort(w.b.cast()); } } sift_pg_w6b_mem_end(&mut fz.mem); crate::pg_result(fz.index, || host_mcxt_delete(bcx)); };
}
pub unsafe extern "C" fn sift_f2_scope_fuse_flush(fz_ptr: *mut CF2ScopeFuse) {
    unsafe {
        let fz = &mut *fz_ptr;
        if fz.wb.is_null() {
            return;
        }
        let ns = (*fz.h).nscopes.max(0) as usize;
        for &s in opt_slice(fz.flush_order, ns) {
            if !opt_slice(fz.wb, ns)[s as usize].b.is_null() {
                crate::pg_result(fz.index, || flush_scope(fz, s));
            }
        }
        builders_close(fz, false);
    }
}
crate::scope::store::pg::pg_safe_fns! {
    flush_scope(fz: &mut CF2ScopeFuse, s: i32) -> Result<(), sift_host::SiftError> => {
        let (cx, old) = enter_temp_mcxt(c"sift scope fused flush".as_ptr())?;
        let who = fz.who;
        let disk_len = if let Some(files) = shared_files(fz) {
            let name = scope_file_name((*fuse_scope_ptr(&mut *fz.h, s)).ord, who);
            let (len, file) =
                end_build(fz, s, SharedSpill::create_in(files, &name)?, sift_pg_base::pg::context(cx.cast()))?;
            file.map_or(Ok(()), SharedSpill::finish)?;
            len
        } else {
            let (len, file) = end_build(fz, s, SpillFile::for_query()?, sift_pg_base::pg::context(cx.cast()))?;
            *local_file(fz, s, who) = file;
            len
        };
        let ns = (*fz.h).nscopes.max(0) as usize;
        close_probe(&opt_slice(fz.wb, ns)[s as usize].pm);
        drop(old);
        sift_pg_w6b_write_barrier();
        let stride = (*fz.h).max_participants as usize;
        sift_pg_base::guard::opt_slice_mut(fuse_lens(&*fz.h), ns * stride)[(s as usize) * stride + who as usize] = disk_len;
        host_mcxt_delete(cx.cast())
    };
}
/// Writes the summary of scope `s` to `file`, and gives back its length and the file.
fn end_build<F: Borrow<SpillFile> + 'static>(
    fz: &mut CF2ScopeFuse,
    s: i32,
    file: F,
    cx: &sift_abi::HostMemCtx,
) -> Result<(u64, Option<F>), sift_host::SiftError> {
    unsafe {
        let mut spill = Spill::for_file(file, cx);
        let wb = &mut sift_pg_base::guard::opt_slice_mut(fz.wb, (*fz.h).nscopes.max(0) as usize)[s as usize];
        let build = wb.b.cast::<crate::cube::abi::RustScopeBuild>();
        (*build).spec.output = OutRef::new(&mut spill);
        sift_rs_f2a_scope_build_end(&mut *build, ptr::null_mut())?;
        wb.b = ptr::null_mut();
        spill.finish()
    }
}
crate::scope::store::pg::pg_safe_fns! {
    parts_covered_inner(fz: &mut CF2ScopeFuse, s: i32, p: &CScopeParts) -> Result<bool, sift_host::SiftError> => {
        let (np, stride, ns) = ((*fz.h).nparticipants, (*fz.h).max_participants, (*fz.h).nscopes.max(0) as usize);
        let lens = opt_slice(fuse_lens(&*fz.h), ns * (stride as usize));
        let pn = p.n.get().max(0) as usize;
        let mut mg = vec![0u64; pn.max(1)];
        let mut mn = vec![0u32; pn.max(1)];
        let mut seen = Vec::with_capacity(pn);
        for (i, slot) in p.base_slots().iter().enumerate() {
            (mg[i], mn[i]) = (slot.part_gen, slot.ng);
        }
        let mut ok = true;
        for who in 0..np {
            if !ok {
                break;
            }
            let disk_len = lens[(s * stride + who) as usize];
            if disk_len == 0 {
                continue;
            }
            let file = match shared_files(fz) {
                Some(files) => {
                    Some(SpillFile::open_in(files, &scope_file_name((*fuse_scope_ptr(&mut *fz.h, s)).ord, who))?)
                }
                None => local_file(fz, s, who).take(),
            };
            let file =
                file.ok_or_else(|| sift_host::SiftError::invariant("scope fused build: a participant without a file"))?;
            let mut reader =
                Spill::for_file(file, sift_pg_base::pg::context(sift_pg_base::pg::externs::CurrentMemoryContext));
            let mut m: SiftScopeMetaC = FromZeros::new_zeroed();
            reader.open_finished(disk_len)?;
            let len = reader.raw_len();
            let sec = Section::shared(&mut reader, len);
            let mut meta_open = false;
            if !sift_rs_f2a_scope_meta_open_range(&mut m, sec, SIFT_SMETA_OPEN_LAZY_TOPK)? {
                ok = false;
            } else {
                meta_open = true;
                if m.hdr.nparts as usize > pn.saturating_sub(seen.len()) {
                    ok = false;
                }
                for j in 0..m.hdr.nparts {
                    if !ok {
                        break;
                    }
                    let e = scope_part_at(&m, j);
                    seen.push((e.part_gen, e.ngranules));
                }
            }
            if meta_open {
                sift_rs_f2a_scope_meta_close(&mut m)?;
            }
            let file = reader.take_file();
            reader.close();
            if fz.fs.is_null() {
                *local_file(fz, s, who) = file;
            }
        }
        Ok(ok && verify_fuse_parts_covered(&mg[..pn], &mn[..pn], &seen))
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(super) parts_covered(fz: &mut CF2ScopeFuse, s: i32, p: &CScopeParts) -> bool => { let mut covered = false; { crate::pg_result(fz.index, || { covered = parts_covered_inner(fz, s, p)?; Ok(()) }); } covered };
}
impl crate::scope::store::build_rt::ShapeSource for PartShapes<'_> {
    fn direct(&self, leaf: i32) -> bool {
        sift_f2s_leaf_direct(self.p, leaf)
    }
    crate::scope::store::pg::pg_safe_methods! {
        shape(&self, leaf: i32) -> CScopeLeafShape => {
            let mut raw = [0u64; 4];
            sift_f2s_leaf_shape(self.p, leaf, &mut raw);
            CScopeLeafShape {
                nrows: raw[0],
                nnull: raw[1],
                nzones: 1,
                nrise: u64::from(self.store.nkey > 0 && i32::from(self.store.key_cols[0]) == leaf),
            }
        };
    }
}
pub(crate) fn sift_f2s_fuse_holds(
    fz: &mut CF2ScopeFuse,
    store: &mut CF2Store,
    s: i32,
    p: &mut CScopeParts,
    pm: &mut SiftScopePairMapC,
) -> bool {
    // SAFETY: `fz`, `store`, `p`, and `pm` are exclusively borrowed and initialized for this scope.
    unsafe {
        let fs = &*fuse_scope_ptr(&mut *fz.h, s);
        let fcl = fs.spec.flags & SIFT_SMETA_CLUSTERED;
        if p.n.get() == 0 || (fcl != 0 && fcl != sift_spm_cluster_auto(pm)) {
            return false;
        }
        let mut cfg = CScopeCfgFull::default();
        let mut spec: CScopeBuildSpec = FromZeros::new_zeroed();
        sift_f2s_cfg(sift_pg_base::pg::held(fz.index), &*core::ptr::from_mut(store).cast(), fs.ord, &mut cfg);
        cfg.nrings = i32::from(cfg.time_leaf >= 0);
        if !sift_f2s_bind_maps(&mut cfg, &*core::ptr::from_mut(store).cast(), &*(&raw const fs.maps).cast()) {
            return false;
        }
        if !sift_f2s_bind_lists(&mut cfg, store, &fs.lists) {
            return false;
        }
        sift_f2s_spec_init(
            &*fz.index,
            store,
            &cfg,
            fz.snap.cast::<sift_abi::HostSnap>().as_ref(),
            fs.gen_val,
            &mut spec,
        );
        spec.flags |= SIFT_SMETA_L2_ONLY;
        let shapes = PartShapes { p: &*p, store };
        let excl = sift_f2s_decide(&shapes, &mut cfg, store, fcl, &mut spec);
        p.excl_leaf = i32::from(excl);
        if use_l1_meas_only(&*fz.index, &fs.spec.shape) {
            spec.flags |= SIFT_SMETA_L1_MEAS_ONLY;
        }
        let chk = FuseSpecHoldCheck {
            excl,
            fs_excl: fs.excl_leaf as i16,
            spec_flags: spec.flags,
            fs_flags: fs.spec.flags,
            spec_ntopk_rings: spec.ntopk_rings,
            fs_ntopk_rings: fs.spec.ntopk_rings,
            spec_ndsets: spec.shape.ndsets,
            fs_ndsets: fs.spec.shape.ndsets,
            spec_dset_filter_meas: spec.dset_filter_meas,
            fs_dset_filter_meas: fs.spec.dset_filter_meas,
            spec_extra_leaf: spec.extra_leaf,
            fs_extra_leaf: fs.spec.extra_leaf,
            dims_hold: crate::pg_result_val(p.base_relation(), || dims_hold(p, &cfg, &fs.spec)),
            parts_rows: sift_f2s_parts_rows(p),
            fs_nrows: fs.spec.nrows,
        };
        if !fuse_spec_holds(&chk) {
            return false;
        }
        parts_covered(fz, s, p)
    }
}
crate::scope::store::pg::pg_safe_fns! {
    /// Deletes what the participants wrote for scope `s`.
    objs_drop(fz: &mut CF2ScopeFuse, s: i32) -> Result<(), sift_host::SiftError> => { let ord = (*fuse_scope_ptr(&mut *fz.h, s)).ord; for who in 0..(*fz.h).nparticipants { match shared_files(fz) { Some(files) => files.delete(&scope_file_name(ord, who))?, None => *local_file(fz, s, who) = None, } } Ok(()) };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(super) manifest_parts(fz: &mut CF2ScopeFuse, store: &mut CF2Store, mr: &CManifestRead, s: i32, flags: u8, cfg: &mut CScopeCfgFull, pm: &mut SiftScopePairMapC,) -> *mut CScopeParts => { let fs = &*fuse_scope_ptr(&mut *fz.h, s); *pm = fuse_pm_view(&mut *fz.h, fs); pm.from_btree &= (flags & SIFT_SCOPEREF_PREBUILT) == 0; sift_f2s_fuse_cfg(&*fz.index, store, &*fs, &fs.maps, cfg); let n = mr.part_count() as i32; let p = parts_new( &*fz.index, &mut *core::ptr::from_mut(store).cast(), &*fz.heap, cfg, &*fz.snap, core::ptr::from_mut(pm).cast(), n, ); sift_f2s_parts_of_manifest(&*p, mr, SIFT_SMETA_L2_ONLY); p };
}
crate::scope::store::pg::pg_safe_fns! {
    fuse_finish_inner(fz_ptr: &mut CF2ScopeFuse, flags: u8) -> Result<u32, sift_host::SiftError> => {
        let fz = &mut *fz_ptr;
        sift_f2_scope_fuse_flush(fz);
        let (cx, old) = crate::scope::store::common::mcxt_create_switch(
            fz.index.cast::<sift_abi::HostRel>().as_ref(),
            c"sift scope fused summaries",
            false,
        );
        let mut store = ptr::null_mut();
        let mut mr: CManifestRead = FromZeros::new_zeroed();
        sift_pg_f2_store_open(fz.index.cast::<sift_abi::HostRel>().as_ref(), &mut store)?;
        sift_pg_w6b_settled_manifest(&*fz.index, &*store.cast(), &mut mr)?;
        let nscopes = (*fz.h).nscopes;
        let mut held = 0u32;
        for s in 0..nscopes {
            let (scx, prev) = crate::scope::store::common::mcxt_create_switch(
                fz.index.cast::<sift_abi::HostRel>().as_ref(),
                c"sift scope fused check",
                false,
            );
            let mut cfg = CScopeCfgFull::default();
            let mut pm = SiftScopePairMapC::default();
            if mr.n > 0 {
                let p = manifest_parts(fz, &mut *store.cast(), &mr, s, flags, &mut cfg, &mut pm);
                if sift_f2s_fuse_holds(fz, &mut *store.cast(), s, &mut *p, &mut pm) {
                    held |= 1u32 << s;
                }
                close_probe(&pm);
            }
            drop(prev);
            host_mcxt_delete(scx)?;
            if (held & (1u32 << s)) == 0 {
                objs_drop(fz, s)?;
                with_refreshes(|r| r.fused_declined += 1);
            }
        }
        if held != 0 {
            with_refreshes(|r| {
                r.fused_sources = 0;
                r.merge_peak_bytes = 0;
            });
        }
        let mut refs = Vec::<CSiftManifestScopeRef>::with_capacity(nscopes.max(1) as usize);
        let mut fused = 0u32;
        for s in 0..nscopes {
            if (held & (1u32 << s)) == 0 {
                continue;
            }
            let mut scx = ptr::null_mut();
            let prev = {
                crate::call_host_ptr(|eb| {
                    sift_pg_mcxt_create(
                        sift_pg_base::pg::context(cx),
                        c"sift scope fused one".as_ptr(),
                        false,
                        &mut scx,
                        eb,
                    )
                })?;
                sift_pg_base::pg::PgMcxtGuard::switch(scx)
            };
            let mut cfg = CScopeCfgFull::default();
            let mut pm = SiftScopePairMapC::default();
            let p = manifest_parts(fz, &mut *store.cast(), &mr, s, flags, &mut cfg, &mut pm);
            if !refs.is_empty() {
                crate::scope::store::types::gate_scope_next()?;
            }
            let (fs, pn) = (&mut *fuse_scope_ptr(&mut *fz.h, s), (*p).n.get().max(0) as usize);
            let mut parts: Vec<SiftScopePartMapEntryC> = Vec::with_capacity(pn.max(1));
            let mut part_ids = Vec::<u64>::with_capacity(pn.max(1));
            for sl in (*p).base_slots() {
                parts.push(SiftScopePartMapEntryC {
                    part_gen: sl.part_gen,
                    base_granule_idx: sl.base,
                    ngranules: sl.ng,
                });
                part_ids.push(sl.part_id);
            }

            let mut srcs = CFuseParSrcs::default();
            let mut out: CScopeObjectOutput = FromZeros::new_zeroed();
            let mut spec = fs.spec;
            let maps_ptr = &fs.maps;
            let lists_ptr = &fs.lists;
            spec.map_meas = maps_ptr;
            spec.list_meas = lists_ptr;
            spec.output = OutRef::new(&mut out.pool);
            Phase::MergeScope.visit();
            let indexed = FuseParts::new(&parts)?;
            let nloc = ((*fz.h).nscopes.max(0) as usize) * ((*fz.h).max_participants as usize);
            let local_sl = (!fz.local.is_null()).then(|| sift_pg_base::guard::opt_slice_mut(fz.local.cast(), nloc));
            open_sources(&*fz.h, s, shared_files(fz), local_sl, &indexed, &mut srcs)?;
            out.init(crate::scope::store::cow::root::sift_f2s_obj_limit())?;
            let use_pids =
                parts_allow_part_align(&parts[..(pn as u32) as usize], &part_ids[..(pn as u32) as usize], pn as u32);
            let (mcx, mold) = crate::f2::scope::store::common::mcxt_create_switch(
                fz.index.cast::<sift_abi::HostRel>().as_ref(),
                c"sift scope fused merge",
                false,
            );
            let mut peak = 0u64;
            let mut job = SiftScopeMergeJobC {
                spec: (&raw mut spec).cast(),
                pm: &mut pm,
                parts: parts.as_ptr(),
                ..Default::default()
            };
            job.part_ids = if use_pids { part_ids.as_ptr() } else { ptr::null() };
            job.nparts = pn as u32;
            job.src = srcs.src;
            job.nsrc = srcs.nsrc as u32;
            job.peak_bytes = &mut peak;
            let (h, len) = (&*fz.h, pn * size_of::<SiftScopePartMapEntryC>());
            let planned = !fz.dsa.is_null() && h.merge_parts_dp != 0 && h.merge_nparts == pn as u32;
            let planned_parts = if planned {
                opt_slice(sift_pg_w6b_dsa_get_address(fz.dsa.cast(), h.merge_parts_dp).cast::<u8>(), len)
            } else {
                &[]
            };
            if fuse_can_use_phase3_shards(
                !fz.sfs.is_null(),
                !fz.dsa.is_null(),
                h.phase3_ready,
                fs.merge_active,
                planned,
                h.merge_nparts,
                pn as u32,
                srcs.nsrc,
                fs.merge_plan.nsrc,
                opt_slice(parts.as_ptr().cast(), len),
                planned_parts,
            ) {
                let pfx = sift_pg_base::cstr::cstring_lossy(format!("fmshard.{}", fs.ord));
                sift_scope_par_merge_finish(&job, &mut fs.merge_plan, fz.sfs.cast(), pfx.as_ptr(), ptr::null_mut());
                peak = peak.max(fs.merge_peak_bytes.load(core::sync::atomic::Ordering::Relaxed));
            } else {
                sift_scope_merge(&job);
            }
            peak = peak.max(super::super::pg_leaf::sift_pg_mcxt_allocated(mcx.cast()));
            drop(mold);
            host_mcxt_delete(mcx.cast())?;
            with_refreshes(|r| {
                r.fused_sources = r.fused_sources.max(srcs.nsrc);
                r.merge_peak_bytes = r.merge_peak_bytes.max(peak as i64);
            });
            let st = CScopeStorageFull {
                base: fz.index.cast(),
                summaries: fz.index.cast(),
                summary_gen: 0,
                build: ptr::null_mut(),
                publication_cost: 0,
            };
            let mut built_ref = {
                close_sources(&mut srcs)?;
                objs_drop(fz, s)?;
                st.write_object(
                    fs.ord,
                    &mut out,
                    fs.gen_val,
                    pm.nkeys,
                    fs.spec.flags,
                    ptr::null_mut(),
                    ptr::null(),
                    (flags & SIFT_SCOPEREF_PREBUILT) != 0,
                    None,
                    sift_pg_w6a_maint_step_bytes(),
                )?
            };
            close_probe(&pm);
            built_ref.flags = flags;
            refs.push(built_ref);
            fused |= 1u32 << fs.ord;
            drop(prev);
            host_mcxt_delete(scx)?;
        }
        super::super::storage_rt::commit_scopes(&*fz.index, &mut refs, None)?;
        with_refreshes(|r| r.fused += refs.len() as i32);
        drop(old);
        host_mcxt_delete(cx)?;
        let _ = sift_pg_w6b_fsm_note_orphans;
        Ok(fused)
    };
}
pub unsafe extern "C" fn sift_f2_scope_fuse_finish(fz_ptr: *mut CF2ScopeFuse, flags: u8) -> u32 {
    let mut fused = 0u32;
    unsafe {
        let index = (*fz_ptr).index;
        crate::pg_result(index, || {
            fused = fuse_finish_inner(&mut *fz_ptr, flags)?;
            Ok(())
        });
    }
    fused
}
crate::scope::store::pg::pg_safe_fns! {
    pub(super) fuse_close(fz: &mut CF2ScopeFuse, unwind: bool) => { Phase::FuseClose.visit(); sift_pg_w6b_par_barrier_leave(fz.phase3.as_mut_ptr().cast()); builders_close(fz, unwind); if fz.fs.is_null() { for s in 0..(*fz.h).nscopes { for who in 0..(*fz.h).max_participants { *local_file(fz, s, who) = None; } } } for &own in opt_slice(fz.owned, fz.nowned.max(0) as usize) { spm_free(own); } sift_pg_w6b_unreg_snap_owner(&*fz.snap, fz.snap_owner.cast()); };
}
pub unsafe extern "C" fn sift_f2_scope_fuse_end(fz: *mut CF2ScopeFuse) {
    unsafe { fuse_close(&mut *fz, false) };
}
pub unsafe extern "C" fn sift_f2_scope_fuse_abort(fz: *mut CF2ScopeFuse) {
    unsafe { fuse_close(&mut *fz, true) };
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_scope_scope_store_build_fused_rt_fused_build_finish: sift_pg_base::FnTable<4> =
    sift_pg_base::FnTable([
        sift_f2_scope_fuse_abort as *const (),
        sift_f2_scope_fuse_end as *const (),
        sift_f2_scope_fuse_finish as *const (),
        sift_f2_scope_fuse_flush as *const (),
    ]);
