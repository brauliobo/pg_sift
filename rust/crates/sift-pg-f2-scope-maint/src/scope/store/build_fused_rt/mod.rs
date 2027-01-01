use super::absorb_rt::sift_pg_f2_store_open;
use super::build_rt::{sift_f2s_decide, sift_f2s_spec_init, use_l1_meas_only};
use super::ops_api::sift_f2s_mem_open;
use super::pair_pages_rt::{sift_f2s_pair_attach, sift_f2s_pair_share};
use super::pairs_probe::pair_bytes;
use super::pg_leaf::{sift_host_current_mcxt, sift_pg_mcxt_create};
use super::structs::CScopeParts;
use crate::c::sift_host_free;
use crate::cube::out::OutRef;
use crate::f2::cube::abi::SiftScopePairMapC;
use crate::f2::cube::pairmap::sift_spm_cluster_auto;
use crate::scope::store::abi::{
    CBuildSharedCodecs, CF2ScopeFuse, CF2sShapes, CFuseBuilder, CFuseHdr, CFuseScope, CScopeBuildSpec, CScopeDimPlan,
    CScopeLeafShape, SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_L2_ONLY, with_refreshes,
};
use crate::scope::store::cfg::api::sift_f2s_cfg;
use crate::scope::store::cfg::maps::{sift_f2s_bind_maps, sift_f2s_nscopes, sift_f2s_supported};
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull, CScopeMapMeasures, sift_pg_store_is_table};
use crate::scope::store::common::host_palloc;
use crate::scope::store::dims::p1::sift_f2s_dim_plan_pack;
use crate::scope::store::dims::rt::sift_f2s_dims_seed;
use crate::scope::store::dims::{lin_rt::dims_from_p1, p1::unpack_plan};
use crate::scope::store::list::lineage::sift_rs_f2b_fuse_clustering;
use crate::scope::store::list::meas_rt::{sift_f2s_bind_lists, sift_f2s_lists_from_p1};
use crate::scope::store::rt::*;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_scope_store::fuse_plan::{compute_flush_order, fuse_header_layout, plan_dim_pack_layout};
use sift_pg_base::pg::RegisteredSnap;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::pg::{FileSetRef, SharedSpill, SpillFile};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::{FileSet, ParallelContext};
mod fused_build_finish;
pub use self::fused_build_finish::*;
pub(super) use crate::abi::consts::SIFT_SCOPE_MAX;
pub(super) const MAX_ALLOC_HUGE: usize = (usize::MAX >> 1) - 1;
#[repr(C)]
pub(super) struct CodecShapes {
    codecs: *const CBuildSharedCodecs,
    store: *const CF2Store,
}
#[repr(C)]
pub(super) struct PartShapes {
    p: *mut CScopeParts,
    store: *const CF2Store,
}
/// The files of the participants when they are other processes.
unsafe fn shared_files(fz: &CF2ScopeFuse) -> Option<FileSetRef<'static>> {
    // SAFETY: the file set outlives the build that the caller answers for.
    ptr::NonNull::new(fz.fs.cast()).map(|files| unsafe { FileSetRef::from_raw(files) })
}
/// The file of participant `who` for scope `s` when there are no other processes.
unsafe fn local_file(fz: &mut CF2ScopeFuse, s: i32, who: i32) -> &mut Option<SpillFile> {
    // SAFETY: a build without a file set has a place for each scope and participant.
    unsafe { &mut *fz.local.cast::<Option<SpillFile>>().add((s * (*fz.h).max_participants + who) as usize) }
}
#[inline]
pub(crate) unsafe fn dim_plan_bytes(plan: *const CScopeDimPlan) -> usize {
    unsafe {
        if plan.is_null() {
            return 0;
        }
        let plan = &*plan;
        let ndict = plan.ndict;
        if ndict == 0 {
            return 0;
        }
        let lens = plan.dict_len;
        let mut total = 0usize;
        let lens_s = sift_pg_base::guard::opt_slice(lens, ndict as usize);
        for k in 0..ndict as usize {
            total += (lens_s[k]) as usize;
        }
        total
    }
}
#[inline]
pub(super) unsafe fn fuse_scope_ptr(h: *mut CFuseHdr, s: i32) -> *mut CFuseScope {
    unsafe { h.byte_add(size_of::<CFuseHdr>()).cast::<CFuseScope>().add(s as usize) }
}
#[inline]
pub(super) unsafe fn fuse_lens(h: *const CFuseHdr) -> *mut u64 {
    unsafe { h.byte_add((*h).lens_off).cast::<u64>() as *mut u64 }
}
#[inline]
pub(super) unsafe fn fuse_pm_view(h: *mut CFuseHdr, fs: &CFuseScope) -> SiftScopePairMapC {
    unsafe {
        let p = h.byte_add(fs.pairs_off).cast();
        sift_f2s_pair_attach((&raw const fs.pairs).cast(), p)
    }
}
pub(super) unsafe extern "C" fn codec_direct(_arg: *mut c_void, _leaf: i32) -> bool {
    true
}
pub(super) unsafe extern "C" fn codec_shape(arg: *mut c_void, leaf: i32, sh: *mut CScopeLeafShape) {
    sift_pg_base::ffi_catch_or!((), {
        unsafe {
            let cs = &*arg.cast::<CodecShapes>();
            let codecs = &*cs.codecs;
            let total = codecs.total_rows;
            let nn = (*codecs.non_null.add(leaf as usize)).min(total);
            let rise = u64::from((*cs.store).nkey > 0 && i32::from((*cs.store).key_cols[0]) == leaf);
            *sh = CScopeLeafShape { nrows: total, nnull: total - nn, nzones: 1, nrise: rise };
        }
    })
}
pub(super) unsafe fn prepare_scope(
    heap: &HostRel,
    index: &HostRel,
    store: &mut CF2Store,
    ord: i32,
    snap: Option<&sift_abi::HostSnap>,
    cfg: &mut CScopeCfgFull,
    spec: &mut CScopeBuildSpec,
    pm_out: &mut *mut SiftScopePairMapC,
) -> bool {
    unsafe {
        sift_f2s_cfg(index, &*core::ptr::from_mut(&mut *store).cast(), ord, core::ptr::from_mut(cfg).cast());
        cfg.nrings = i32::from(cfg.time_leaf >= 0);
        if !sift_f2s_mem_open(
            heap,
            index,
            core::ptr::from_mut(&mut *store).cast(),
            &*core::ptr::from_ref(cfg).cast(),
            true,
        )
        .is_null()
        {
            return false;
        }
        let mut new_gen = 0u64;
        {
            *pm_out = crate::pg_result_val(Some(index), || {
                super::pair_pages_rt::build_pairs(
                    &*heap.as_ptr(),
                    &*index.as_ptr(),
                    cfg,
                    snap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                )
            });
            crate::pg_result(index.as_ptr(), || sift_pg_w6b_manifest_new_gen(index.as_ptr(), 1, &mut new_gen));
            sift_f2s_spec_init(index, store, cfg, snap, new_gen, spec);
        }
        spec.flags |= SIFT_SMETA_L2_ONLY;
        true
    }
}
unsafe fn fuse_begin_inner(
    heap: &HostRel,
    index: &HostRel,
    nranges: i32,
    max_participants: i32,
) -> Result<*mut CF2ScopeFuse, sift_host::SiftError> {
    unsafe {
        let mut store = ptr::null_mut();
        sift_pg_f2_store_open(Some(index), &mut store)?;
        if sift_pg_store_is_table(store) || nranges < 2 || sift_pg_w6b_temp_file_limit() == 0 {
            return Ok(ptr::null_mut());
        }
        let snap = RegisteredSnap::latest()?.into_raw();
        let max_p = max_participants.max(1);
        let nscope = sift_f2s_nscopes(&*store.cast());
        let mut specs: Vec<CScopeBuildSpec> = vec![FromZeros::new_zeroed(); nscope.max(1) as usize];
        let mut pms: Vec<*mut SiftScopePairMapC> = vec![ptr::null_mut(); nscope.max(1) as usize];
        let mut ords = vec![0i32; nscope.max(1) as usize];
        let mut n = 0usize;
        for s in 0..nscope {
            if !sift_f2s_supported(&*store.cast(), s) {
                continue;
            }
            let mut cfg = CScopeCfgFull::default();
            if prepare_scope(
                heap,
                index,
                &mut *store.cast(),
                s,
                snap.cast::<sift_abi::HostSnap>().as_ref(),
                &mut cfg,
                &mut specs[n],
                &mut pms[n],
            ) {
                ords[n] = s;
                n += 1;
            } else {
                with_refreshes(|r| r.fused_declined += 1);
            }
        }
        if n == 0 {
            sift_pg_w5b_unregister_snapshot(&*snap);
            return Ok(ptr::null_mut());
        }
        let mut pbytes = [0usize; SIFT_SCOPE_MAX];
        let mut poffs = [0usize; SIFT_SCOPE_MAX];
        for i in 0..n {
            pbytes[i] = pair_bytes(&*pms[i].cast());
        }
        let (hdr, scope) = (size_of::<CFuseHdr>(), size_of::<CFuseScope>());
        let Some((offs, lens_off, size)) =
            fuse_header_layout(hdr, scope, n, max_p as usize, &pbytes[..n], MAX_ALLOC_HUGE)
        else {
            for &pm in &pms[..n] {
                spm_free(pm);
            }
            with_refreshes(|r| r.fused_declined += 1);
            sift_pg_w5b_unregister_snapshot(&*snap);
            return Ok(ptr::null_mut());
        };
        poffs[..n].copy_from_slice(&offs);
        drop(offs);
        let mut h_raw = ptr::null_mut();
        sift_pg_w6b_alloc_huge(size, true, &mut h_raw)?;
        let h = h_raw.cast::<CFuseHdr>();
        let h_ref = &mut *h;
        h_ref.nscopes = n as i32;
        h_ref.nranges = nranges;
        h_ref.max_participants = max_p;
        h_ref.nparticipants = 1;
        h_ref.lens_off = lens_off;
        h_ref.merge_parts_dp = 0;
        for i in 0..n {
            let fs = &mut *fuse_scope_ptr(h, i as i32);
            fs.ord = ords[i];
            fs.excl_leaf = -1;
            fs.gen_val = specs[i].meta_epoch;
            fs.spec = specs[i];
            fs.pairs_off = poffs[i];
            let pair_ref = sift_f2s_pair_share(&*pms[i], h.byte_add(poffs[i]).cast());
            sift_pg_base::guard::copy_opt((&raw const pair_ref).cast::<u8>(), fs.pairs.as_mut_ptr(), 80);
            fs.spec.map_meas = ptr::null();
            fs.spec.list_meas = ptr::null();
            fs.spec.output = OutRef::default();
            fs.spec.scratch = ptr::null_mut();
        }
        let owned = host_palloc(n * size_of::<*mut c_void>(), true)?.cast::<*mut SiftScopePairMapC>();
        let owned_s = sift_pg_base::guard::opt_slice_mut(owned, n);
        for i in 0..n {
            owned_s[i] = pms[i];
        }
        let local = host_palloc(n * max_p as usize * size_of::<*mut c_void>(), true)?.cast::<*mut c_void>();
        let fz = host_palloc(size_of::<CF2ScopeFuse>(), true)?.cast::<CF2ScopeFuse>();
        let fz_ref = &mut *fz;
        fz_ref.heap = heap.as_ptr();
        fz_ref.index = index.as_ptr();
        fz_ref.h = h;
        fz_ref.size = size;
        fz_ref.snap = snap;
        fz_ref.snap_owner = sift_pg_w6b_current_resowner().cast();
        fz_ref.cx = sift_host_current_mcxt().cast();
        fz_ref.owned = owned;
        fz_ref.nowned = n as i32;
        fz_ref.local = local.cast();
        Ok(fz)
    }
}
pub unsafe extern "C" fn sift_f2_scope_fuse_begin(
    heap: *mut HostRel,
    index: *mut HostRel,
    nranges: i32,
    max_participants: i32,
) -> *mut CF2ScopeFuse {
    let mut out = ptr::null_mut();
    unsafe {
        crate::pg_result(index, || {
            out = fuse_begin_inner(&*heap, &*index, nranges, max_participants)?;
            Ok(())
        });
    }
    out
}
pub(super) unsafe fn fuse_first_key_cb(
    arg: *const c_void,
    i: u32,
    ord_out: *mut i64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let pm = arg.cast::<SiftScopePairMapC>();
        let span = sift_spm_member_at(&*pm, i);
        *ord_out = if span.first < span.end { i64::from(sift_spm_ordinal_at(&*pm, span.first)) } else { -1 };
        SiftStatus::Ok
    }
}
pub(super) unsafe fn decide_one(
    fz: &mut CF2ScopeFuse,
    store: &mut CF2Store,
    shapes: &CF2sShapes,
    codecs: &CBuildSharedCodecs,
    fs: &mut CFuseScope,
    dim_plan: &mut CScopeDimPlan,
) -> bool {
    unsafe {
        let mut cfg = CScopeCfgFull::default();
        sift_f2s_cfg(&*fz.index, &*core::ptr::from_mut(&mut *store).cast(), fs.ord, (&raw mut cfg).cast());
        cfg.nrings = i32::from(cfg.time_leaf >= 0);
        let mut ok = false;
        crate::pg_try_fn(ptr::null_mut(), || {
            crate::scope::store::cfg::maps::sift_rs_f2b_maps_from_p1(
                &*core::ptr::from_mut(&mut *store).cast(),
                core::ptr::from_ref(codecs).cast(),
                &mut *(&raw mut cfg).cast(),
                &mut fs.maps,
                &mut ok,
            )
        });
        if !ok {
            return false;
        }
        if !(sift_f2s_lists_from_p1(store, Some(codecs), &mut cfg, &mut fs.lists)) {
            return false;
        }
        fs.spec.shape.ndsets = cfg.shape.ndsets;
        fs.spec.dset_filter_meas = cfg.dset_filter_meas as i16;
        let pm = fuse_pm_view(fz.h, fs);
        let mut cl_flags = 0u32;
        crate::pg_result(fz.index, || {
            let store = &*store;
            sift_rs_f2b_fuse_clustering(
                sift_spm_cluster_auto(&pm),
                store.nkey > 0 && i32::from(store.key_cols[0]) == cfg.member_leaf,
                pm.nmembers,
                pm.nkeys,
                codecs.total_rows,
                sift_pg_w6b_limit_granule_rows(),
                fuse_first_key_cb,
                (&raw const pm).cast(),
                &mut cl_flags,
            )
        });
        fs.excl_leaf = i32::from(sift_f2s_decide(shapes, &mut cfg, store, cl_flags, &mut fs.spec));
        close_probe(&pm);
        if !crate::pg_result_val(fz.index.cast::<sift_abi::HostRel>().as_ref(), || {
            dims_from_p1(store, codecs, &mut cfg, fs.excl_leaf, &mut fs.spec, dim_plan)
        }) {
            return false;
        }
        if use_l1_meas_only(&*fz.index, &fs.spec.shape) {
            fs.spec.flags |= SIFT_SMETA_L1_MEAS_ONLY;
        }
        fs.spec.map_meas = ptr::null();
        fs.spec.list_meas = ptr::null();
        fs.spec.output = OutRef::default();
        fs.spec.scratch = ptr::null_mut();
        fs.spec.em_dropped = ptr::null_mut();
        fs.em_dropped = 0;
        fs.nrings = cfg.nrings;
        fs.ring_leaf = cfg.ring_leaf;
        fs.ring_unit = cfg.ring_unit;
        fs.spec.nrows = codecs.total_rows;
        true
    }
}
unsafe fn fuse_decide_inner(
    fz_ptr: &mut CF2ScopeFuse,
    codecs_ptr: &CBuildSharedCodecs,
    nparticipants: i32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (fz, codecs) = (&mut *fz_ptr, &*codecs_ptr);
        let mut store = ptr::null_mut();
        sift_pg_f2_store_open(fz.index.cast::<sift_abi::HostRel>().as_ref(), &mut store)?;
        if codecs.non_null.is_null() || codecs.scope_cols.is_null() || codecs.ncols != (*store.cast::<CF2Store>()).ncols
        {
            with_refreshes(|r| r.fused_declined += 1);
            return Ok(false);
        }
        let mut cs = CodecShapes { codecs: codecs_ptr, store: store.cast() };
        let shapes = CF2sShapes { arg: (&raw mut cs).cast(), direct: Some(codec_direct), shape: Some(codec_shape) };
        let (dcx, old) = crate::f2::scope::store::common::mcxt_create_switch(
            fz.index.cast::<sift_abi::HostRel>().as_ref(),
            c"sift scope fused decide",
            false,
        );
        let n0 = (*fz.h).nscopes.max(1) as usize;
        let mut plans: Vec<CScopeDimPlan> = vec![FromZeros::new_zeroed(); n0];
        let mut s = 0i32;
        while s < (*fz.h).nscopes {
            let fs = &mut *fuse_scope_ptr(fz.h, s);
            if decide_one(fz, &mut *store.cast(), &shapes, codecs, fs, &mut plans[s as usize]) {
                s += 1;
            } else {
                let rem = (*fz.h).nscopes - s - 1;
                if rem > 0 {
                    ptr::copy(fuse_scope_ptr(fz.h, s + 1), fuse_scope_ptr(fz.h, s), rem as usize);
                }
                (*fz.h).nscopes -= 1;
                with_refreshes(|r| r.fused_declined += 1);
            }
        }
        let n = (*fz.h).nscopes;
        let packed = if n > 0 {
            let mut ndicts = [0u32; SIFT_SCOPE_MAX];
            let mut pbytes = [0usize; SIFT_SCOPE_MAX];
            for i in 0..n as usize {
                ndicts[i] = plans[i].ndict;
                pbytes[i] = if plans[i].ndict > 0 { dim_plan_bytes(&plans[i]) } else { 0 };
            }
            let layout = plan_dim_pack_layout(fz.size, &ndicts[..n as usize], &pbytes[..n as usize], MAX_ALLOC_HUGE);
            if let Some((total, offs)) = &layout
                && *total != fz.size
            {
                let mut nh = ptr::null_mut();
                sift_pg_w6b_repalloc_huge(fz.h.cast(), *total, &mut nh)?;
                fz.h = nh.cast();
                for (i, (plan, &(lens_off, data_off))) in plans.iter().zip(offs).enumerate() {
                    let fs = &mut *fuse_scope_ptr(fz.h, i as i32);
                    fs.dict_n = plan.ndict;
                    if plan.ndict == 0 {
                        continue;
                    }
                    fs.dict_lens_off = lens_off;
                    fs.dict_data_off = data_off;
                    let (lens, data) = (fz.h.byte_add(lens_off).cast(), fz.h.byte_add(data_off).cast());
                    sift_f2s_dim_plan_pack(plan, lens, data);
                }
                fz.size = *total;
            }
            layout.is_some()
        } else {
            false
        };
        drop(old);
        host_mcxt_delete(dcx.cast())?;
        if !packed {
            return Ok(false);
        }
        (*fz.h).nparticipants = nparticipants;
        (*fz.h).mem_budget = sift_f2_scope_store::fuse_plan::fuse_builder_budget(
            (*fuse_scope_ptr(fz.h, 0)).spec.mem_budget,
            fz.size,
            nparticipants,
            (*fz.h).nscopes,
            BLCKSZ as u64,
        );
        Ok(true)
    }
}
pub unsafe extern "C" fn sift_f2_scope_fuse_decide(
    fz_ptr: *mut CF2ScopeFuse,
    codecs_ptr: *const CBuildSharedCodecs,
    nparticipants: i32,
) -> bool {
    let mut ok = false;
    unsafe {
        let index = (*fz_ptr).index;
        crate::pg_result(index, || {
            ok = fuse_decide_inner(&mut *fz_ptr, &*codecs_ptr, nparticipants)?;
            Ok(())
        });
    }
    ok
}
pub unsafe fn sift_f2_scope_fuse_size(fz: *const CF2ScopeFuse) -> usize {
    unsafe { (*fz).size }
}
pub unsafe extern "C" fn sift_f2_scope_fuse_share(
    fz_ptr: *mut CF2ScopeFuse,
    at: *mut c_void,
    fs: *mut FileSet,
    pcxt: *mut ParallelContext,
) {
    unsafe {
        let fz = &mut *fz_ptr;
        sift_pg_base::guard::copy_opt(fz.h.cast::<u8>(), at.cast::<u8>(), fz.size);
        sift_host_free(fz.h);
        fz.h = at.cast();
        fz.fs = fs.cast();
        sift_pg_w6b_par_barrier_init((*fz.h).phase3.as_mut_ptr().cast());
        if (*fz.h).nparticipants >= 2 && (*fz.h).nscopes > 0 {
            sift_pg_w6b_par_barrier_join(
                fz.phase3.as_mut_ptr().cast(),
                (*fz.h).phase3.as_mut_ptr().cast(),
                pcxt.cast(),
            );
        }
        (*fz.h).phase3_ready = false;
        (*fz.h).merge_nparts = 0;
        (*fz.h).merge_parts_dp = 0;
        for s in 0..(*fz.h).nscopes {
            let sc = &mut *fuse_scope_ptr(fz.h, s);
            sc.merge_active = false;
            sc.merge_peak_bytes.store(0, core::sync::atomic::Ordering::Relaxed);
        }
    }
}
pub unsafe extern "C" fn sift_f2_scope_fuse_attach(
    heap: *mut HostRel,
    index: *mut HostRel,
    at: *mut c_void,
    fs: *mut FileSet,
    who: i32,
) -> *mut CF2ScopeFuse {
    unsafe {
        let fz = crate::pg_result_val(index.cast::<sift_abi::HostRel>().as_ref(), || {
            host_palloc(size_of::<CF2ScopeFuse>(), true)
        })
        .cast::<CF2ScopeFuse>();
        let snap =
            crate::pg_result_val(index.cast::<sift_abi::HostRel>().as_ref(), || Ok(RegisteredSnap::transaction()?))
                .into_raw();
        let fz = &mut *fz;
        fz.heap = heap;
        fz.index = index;
        fz.h = at.cast();
        fz.fs = fs.cast();
        fz.cx = sift_host_current_mcxt().cast();
        fz.snap = snap;
        fz.snap_owner = sift_pg_w6b_current_resowner().cast();
        fz.who = who;
        fz
    }
}
pub(crate) unsafe fn sift_f2s_fuse_cfg(
    index: &HostRel,
    store: &CF2Store,
    fs_ptr: &CFuseScope,
    maps: &CScopeMapMeasures,
    cfg_ptr: &mut CScopeCfgFull,
) {
    unsafe {
        let (fs, cfg) = (fs_ptr, cfg_ptr);
        sift_f2s_cfg(index, &*core::ptr::from_ref(store).cast(), fs.ord, core::ptr::from_mut(&mut *cfg).cast());
        cfg.nrings = fs.nrings;
        cfg.ring_leaf = fs.ring_leaf;
        cfg.ring_unit = fs.ring_unit;
        let _ = sift_f2s_bind_maps(
            &mut *core::ptr::from_mut(&mut *cfg).cast(),
            &*core::ptr::from_ref(store).cast(),
            &*core::ptr::from_ref(maps).cast(),
        );
        let _ = sift_f2s_bind_lists(cfg, store, &fs.lists);
        cfg.shape.ndims = fs.spec.shape.ndims;
        cfg.shape.nrollups = fs.spec.shape.nrollups;
        cfg.shape.dim_bins = fs.spec.shape.dim_bins;
        cfg.shape.rollup = fs.spec.shape.rollup;
        for d in 0..usize::from(cfg.shape.ndims).min(8) {
            cfg.dim_desc[d] = *(&raw const fs.spec.dim_desc[d]);
            cfg.dim_leaf[d] = i32::from(fs.spec.dim_desc[d].leaf);
        }
    }
}
pub(super) unsafe fn worker_builders_init(
    fz: &mut CF2ScopeFuse,
    store: &mut CF2Store,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (nscopes, budget) = ((*fz.h).nscopes, (*fz.h).mem_budget);
        pg_rs_call(fz.index, |eb| {
            sift_pg_mcxt_create(
                sift_pg_base::pg::context(fz.cx.cast()),
                c"sift scope fused builders".as_ptr(),
                false,
                &mut fz.bcx,
                eb,
            )
        });
        sift_pg_w6b_mem_init_sub(
            &mut fz.mem,
            c"scope_inline".as_ptr(),
            sift_pg_base::pg::context(fz.bcx),
            budget * nscopes as u64,
        );
        let old = sift_pg_base::pg::PgMcxtGuard::switch(fz.bcx);
        let bytes = (size_of::<CFuseBuilder>() + size_of::<i32>()) * nscopes.max(1) as usize;
        fz.wb = host_palloc(bytes, true)?.cast();
        fz.flush_order = fz.wb.add(nscopes as usize).cast::<i32>();
        let mut scope_nkeys = [0u32; SIFT_SCOPE_MAX];
        let wb_s = sift_pg_base::guard::opt_slice_mut(fz.wb, (nscopes) as usize);
        for s in 0..nscopes {
            let (fs, wb) = (&mut *fuse_scope_ptr(fz.h, s), &mut wb_s[s as usize]);
            let mut spec = fs.spec;
            wb.pm = fuse_pm_view(fz.h, fs);
            scope_nkeys[s as usize] = wb.pm.nkeys;
            sift_pg_base::guard::copy_opt(&fs.maps, &mut wb.maps, 1);
            wb.lists = fs.lists;
            sift_f2s_fuse_cfg(&*fz.index, store, &*fs, &wb.maps, &mut wb.cfg);
            if fs.dict_n > 0 {
                unpack_plan(
                    sift_pg_base::guard::opt_slice(fz.h.byte_add(fs.dict_lens_off).cast(), fs.dict_n as usize),
                    fz.h.byte_add(fs.dict_data_off).cast(),
                    &mut wb.dim_plan,
                )?;
            }
            spec.map_meas = &wb.maps;
            spec.list_meas = &wb.lists;
            spec.em_dropped = &mut fs.em_dropped;
            spec.partial = true;
            spec.multi_part_ids = (*fz.h).nranges > 1;
            spec.mem_budget = budget;
            spec.pool_limit = sift_scope_inline_pool_cap(sift_pg_w6b_mem_pool_cap(budget, 8) as u64);
            spec.no_opt_streams = true;
            spec.envelope = (&raw mut fz.mem).cast();
            wb.b = sift_scope_build_begin((&raw const spec).cast(), &mut wb.pm).cast();
            sift_scope_build_ring_order(wb.b.cast(), wb.ring_order.as_mut_ptr().cast());
            sift_f2s_dims_seed(&mut *wb.b.cast(), &wb.dim_plan)?;
        }
        let order = compute_flush_order(&scope_nkeys[..nscopes as usize]);
        sift_pg_base::guard::opt_slice_mut(fz.flush_order, order.len()).copy_from_slice(&order);
        drop(old);
        Ok(())
    }
}
