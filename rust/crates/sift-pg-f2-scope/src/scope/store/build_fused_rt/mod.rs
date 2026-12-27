//! Pure-Rust fused index-build scope summary orchestration
//! (replaces 100% of `src/col/f2/scope/build_fused.c`).

#![allow(private_interfaces)]

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::c::sift_host_free;
use crate::f2::cube::abi::SiftScopePairMapC;
use crate::f2::cube::pairmap::sift_spm_cluster_auto;
use sift_pg_base::pg::frame::pg_rs_call;

use super::absorb_rt::sift_pg_f2_store_open;
use super::build_rt::{sift_f2s_decide, sift_f2s_spec_init, use_l1_meas_only};
use super::fuse_refresh::{
    sift_rs_f2b_fuse_builder_budget, sift_rs_f2b_fuse_flush_order, sift_rs_f2b_fuse_plan_dim_pack,
    sift_rs_f2b_fuse_plan_header_layout,
};
use super::ops_api::sift_f2s_mem_open;
use super::pair_pages_rt::{sift_f2s_pair_attach, sift_f2s_pair_share};
use super::pairs_probe::sift_f2s_pair_bytes;
use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::storage_api::{sift_f2s_build_pairs, sift_f2s_key_map};
use super::structs::CScopeParts;
use crate::scope::store::abi::CBuildSharedCodecs;
use crate::scope::store::abi::CF2ScopeFuse;
use crate::scope::store::abi::CF2sShapes;
use crate::scope::store::abi::CFuseBuilder;
use crate::scope::store::abi::CFuseHdr;
use crate::scope::store::abi::CFuseScope;
use crate::scope::store::abi::CScopeBuildSpec;
use crate::scope::store::abi::CScopeDimPlan;
use crate::scope::store::abi::CScopeLeafShape;
use crate::scope::store::abi::SIFT_SMETA_L1_MEAS_ONLY;
use crate::scope::store::abi::SIFT_SMETA_L2_ONLY;
use crate::scope::store::abi::with_refreshes;
use crate::scope::store::cfg::api::sift_f2s_cfg;
use crate::scope::store::cfg::api::sift_f2s_maps_from_p1;
use crate::scope::store::cfg::maps::sift_f2s_bind_maps;
use crate::scope::store::cfg::maps::sift_f2s_nscopes;
use crate::scope::store::cfg::maps::sift_f2s_supported;
use crate::scope::store::cfg::structs::CF2Store;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::cfg::structs::CScopeMapMeasures;
use crate::scope::store::cfg::structs::sift_pg_store_is_table;
use crate::scope::store::dims::p1::sift_f2s_dim_plan_pack;
use crate::scope::store::dims::rt::sift_f2s_dims_seed;
use crate::scope::store::lineage::api::sift_f2s_dim_plan_unpack;
use crate::scope::store::lineage::api::sift_f2s_dims_from_p1;
use crate::scope::store::list::lineage::sift_rs_f2b_fuse_clustering;
use crate::scope::store::list::meas_rt::sift_f2s_bind_lists;
use crate::scope::store::list::meas_rt::sift_f2s_lists_from_p1;
use crate::scope::store::rt::*;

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

pub(super) unsafe extern "C" fn buffile_close_normal(f: *mut *mut sift_abi::HostBufFile) {
    unsafe { sift_pg_w6b_buffile_close(f, false) };
}

#[inline]
pub(crate) unsafe fn dim_plan_bytes(plan: *const CScopeDimPlan) -> usize {
    if plan.is_null() {
        return 0;
    }
    let ndict = unsafe { (*plan).ndict };
    if ndict == 0 {
        return 0;
    }
    let lens = unsafe { *(plan.byte_add(16).cast::<*const u32>()) };
    let mut total = 0usize;
    for k in 0..ndict as usize {
        total += unsafe { *lens.add(k) } as usize;
    }
    total
}

#[inline]
pub(super) unsafe fn fuse_scope_ptr(h: *mut CFuseHdr, s: i32) -> *mut CFuseScope {
    unsafe {
        h.byte_add(size_of::<CFuseHdr>())
            .cast::<CFuseScope>()
            .add(s as usize)
    }
}

#[inline]
pub(super) unsafe fn fuse_lens(h: *const CFuseHdr) -> *mut u64 {
    unsafe { h.byte_add((*h).lens_off).cast::<u64>() as *mut u64 }
}

#[inline]
pub(super) unsafe fn fuse_pm_view(h: *mut CFuseHdr, fs: &CFuseScope) -> SiftScopePairMapC {
    unsafe {
        let p = h.byte_add(fs.pairs_off).cast::<c_void>();
        sift_f2s_pair_attach((&raw const fs.pairs).cast(), p)
    }
}

pub(super) unsafe extern "C" fn codec_direct(_arg: *mut c_void, _leaf: i32) -> bool {
    true
}

pub(super) unsafe extern "C" fn codec_shape(arg: *mut c_void, leaf: i32, sh: *mut CScopeLeafShape) {
    let cs = unsafe { &*arg.cast::<CodecShapes>() };
    let codecs = unsafe { &*cs.codecs };
    let total = codecs.total_rows;
    let nn = unsafe { *codecs.non_null.add(leaf as usize) }.min(total);
    let rise =
        u64::from(unsafe { (*cs.store).nkey > 0 && i32::from((*cs.store).key_cols[0]) == leaf });
    unsafe {
        *sh = CScopeLeafShape {
            nrows: total,
            nnull: total - nn,
            nzones: 1,
            nrise: rise,
        }
    };
}

pub(super) unsafe fn prepare_scope(
    heap: *mut HostRel,
    index: *mut HostRel,
    store: *mut CF2Store,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    cfg: &mut CScopeCfgFull,
    spec: &mut CScopeBuildSpec,
    pm_out: &mut *mut SiftScopePairMapC,
) -> bool {
    unsafe { sift_f2s_cfg(index, store.cast(), ord, core::ptr::from_mut(cfg).cast()) };
    cfg.nrings = i32::from(cfg.time_leaf >= 0);
    if !unsafe {
        sift_f2s_mem_open(
            heap,
            index,
            store.cast(),
            core::ptr::from_ref(cfg).cast(),
            true,
        )
    }
    .is_null()
    {
        return false;
    }
    let mut new_gen = 0u64;
    unsafe {
        let km = sift_f2s_key_map(heap, index, cfg.spec.cast(), true);
        *pm_out =
            sift_f2s_build_pairs(heap, index, core::ptr::from_ref(cfg).cast(), snap, km).cast();
        pg_rs_call(index, |eb| {
            sift_pg_w6b_manifest_new_gen(index, 1, &mut new_gen, eb)
        });
        sift_f2s_spec_init(index, store, cfg, snap, new_gen, spec);
    }
    spec.flags |= SIFT_SMETA_L2_ONLY;
    true
}

/// Replaces `sift_f2_scope_fuse_begin` (`src/col/f2/scope/build_fused.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_fuse_begin(
    heap: *mut HostRel,
    index: *mut HostRel,
    nranges: i32,
    max_participants: i32,
) -> *mut CF2ScopeFuse {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut store = ptr::null_mut();
        pg_rs_call(index, |eb| sift_pg_f2_store_open(index, &mut store, eb));
        if sift_pg_store_is_table(store) || nranges < 2 || sift_pg_w6b_temp_file_limit() == 0 {
            return ptr::null_mut();
        }
        let mut snap = ptr::null_mut();
        pg_rs_call(index, |eb| sift_pg_w6b_latest_snapshot(&mut snap, eb));
        let max_p = max_participants.max(1);
        let nscope = sift_f2s_nscopes(store);
        let mut specs: Vec<CScopeBuildSpec> = vec![core::mem::zeroed(); nscope.max(1) as usize];
        let mut pms: Vec<*mut SiftScopePairMapC> = vec![ptr::null_mut(); nscope.max(1) as usize];
        let mut ords = vec![0i32; nscope.max(1) as usize];
        let mut n = 0usize;
        for s in 0..nscope {
            if !sift_f2s_supported(index.cast(), store, s) {
                continue;
            }
            let mut cfg: CScopeCfgFull = core::mem::zeroed();
            if prepare_scope(
                heap,
                index,
                store.cast(),
                s,
                snap,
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
            sift_pg_base::pg::frame::pg_result(index, || {
                sift_pg_w5b_unregister_snapshot(snap);
                Ok(())
            });
            return ptr::null_mut();
        }
        let mut pbytes = [0usize; SIFT_SCOPE_MAX];
        let mut poffs = [0usize; SIFT_SCOPE_MAX];
        let (mut lens_off, mut size) = (0usize, 0usize);
        for i in 0..n {
            pbytes[i] = sift_f2s_pair_bytes(pms[i].cast());
        }
        if !sift_rs_f2b_fuse_plan_header_layout(
            size_of::<CFuseHdr>(),
            size_of::<CFuseScope>(),
            n,
            max_p as usize,
            pbytes.as_ptr(),
            MAX_ALLOC_HUGE,
            poffs.as_mut_ptr(),
            &mut lens_off,
            &mut size,
        ) {
            for &pm in &pms[..n] {
                spm_free(pm);
            }
            with_refreshes(|r| r.fused_declined += 1);

            sift_pg_base::pg::frame::pg_result(index, || {
                sift_pg_w5b_unregister_snapshot(snap);
                Ok(())
            });
            return ptr::null_mut();
        }
        let mut h_raw = ptr::null_mut();

        pg_rs_call(index, |eb| {
            sift_pg_w6b_alloc_huge(size, true, &mut h_raw, eb)
        });
        let h = h_raw.cast::<CFuseHdr>();

        (*h).nscopes = n as i32;
        (*h).nranges = nranges;
        (*h).max_participants = max_p;
        (*h).nparticipants = 1;
        (*h).lens_off = lens_off;
        (*h).merge_parts_dp = 0;
        for i in 0..n {
            let fs = &mut *fuse_scope_ptr(h, i as i32);
            fs.ord = ords[i];
            fs.excl_leaf = -1;
            fs.gen_val = specs[i].meta_epoch;
            fs.spec = specs[i];
            fs.pairs_off = poffs[i];
            let pair_ref = sift_f2s_pair_share(pms[i], h.byte_add(poffs[i]).cast());
            ptr::copy_nonoverlapping(
                (&raw const pair_ref).cast::<u8>(),
                fs.pairs.as_mut_ptr(),
                80,
            );
            fs.spec.map_meas = ptr::null();
            fs.spec.list_meas = ptr::null();
            fs.spec.output = ptr::null_mut();
            fs.spec.scratch = ptr::null_mut();
        }

        let owned =
            crate::f2::scope::store::common::host_alloc_cur_a8(n * size_of::<*mut c_void>(), true)
                .cast::<*mut SiftScopePairMapC>();
        for i in 0..n {
            *owned.add(i) = pms[i];
        }
        let local = crate::f2::scope::store::common::host_alloc_cur_a8(
            n * max_p as usize * size_of::<*mut c_void>(),
            true,
        )
        .cast::<*mut c_void>();
        let fz =
            crate::f2::scope::store::common::host_alloc_cur_a8(size_of::<CF2ScopeFuse>(), true)
                .cast::<CF2ScopeFuse>();

        (*fz).heap = heap;
        (*fz).index = index;
        (*fz).h = h;
        (*fz).size = size;
        (*fz).snap = snap;
        (*fz).snap_owner = sift_pg_w6b_current_resowner();
        (*fz).cx = sift_host_current_mcxt().cast();
        (*fz).owned = owned;
        (*fz).nowned = n as i32;
        (*fz).local = local;

        fz
    }
}

pub(super) unsafe extern "C" fn fuse_first_key_cb(
    arg: *const c_void,
    i: u32,
    ord_out: *mut i64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let pm = arg.cast::<SiftScopePairMapC>();
    let span = unsafe { sift_spm_member_at(pm, i) };
    unsafe {
        *ord_out = if span.first < span.end {
            i64::from(sift_spm_ordinal_at(pm, span.first))
        } else {
            -1
        };
    }
    SiftStatus::Ok
}

pub(super) unsafe fn decide_one(
    fz: &mut CF2ScopeFuse,
    store: *mut CF2Store,
    shapes: &CF2sShapes,
    codecs: &CBuildSharedCodecs,
    fs: &mut CFuseScope,
    dim_plan: &mut CScopeDimPlan,
) -> bool {
    let mut cfg: CScopeCfgFull = unsafe { core::mem::zeroed() };
    unsafe { sift_f2s_cfg(fz.index, store.cast(), fs.ord, (&raw mut cfg).cast()) };
    cfg.nrings = i32::from(cfg.time_leaf >= 0);
    if !unsafe {
        sift_f2s_maps_from_p1(
            store.cast(),
            core::ptr::from_ref(codecs).cast(),
            (&raw mut cfg).cast(),
            (&raw mut fs.maps).cast(),
        )
    } {
        return false;
    }
    if !unsafe {
        sift_f2s_lists_from_p1(
            store,
            codecs as *const CBuildSharedCodecs,
            &mut cfg,
            &mut fs.lists,
        )
    } {
        return false;
    }
    fs.spec.shape.ndsets = cfg.shape.ndsets;
    fs.spec.dset_filter_meas = cfg.dset_filter_meas as i16;
    let pm = unsafe { fuse_pm_view(fz.h, fs) };
    let mut cl_flags = 0u32;
    unsafe {
        crate::pg_result(fz.index, || {
            sift_rs_f2b_fuse_clustering(
                sift_spm_cluster_auto(&pm),
                (*store).nkey > 0 && i32::from((*store).key_cols[0]) == cfg.member_leaf,
                pm.nmembers,
                pm.nkeys,
                codecs.total_rows,
                sift_pg_w6b_limit_granule_rows(),
                fuse_first_key_cb,
                (&raw const pm).cast(),
                &mut cl_flags,
            )
        });
    }
    fs.excl_leaf =
        i32::from(unsafe { sift_f2s_decide(shapes, &mut cfg, store, cl_flags, &mut fs.spec) });
    close_probe(&pm);
    if !unsafe {
        sift_f2s_dims_from_p1(
            store.cast(),
            core::ptr::from_ref(codecs).cast(),
            (&raw mut cfg).cast(),
            fs.excl_leaf,
            (&raw mut fs.spec).cast(),
            core::ptr::from_mut(dim_plan).cast(),
        )
    } {
        return false;
    }
    if unsafe { use_l1_meas_only(fz.index, &fs.spec.shape) } {
        fs.spec.flags |= SIFT_SMETA_L1_MEAS_ONLY;
    }
    fs.spec.map_meas = ptr::null();
    fs.spec.list_meas = ptr::null();
    fs.spec.output = ptr::null_mut();
    fs.spec.scratch = ptr::null_mut();
    fs.spec.em_dropped = ptr::null_mut();
    fs.em_dropped = 0;
    fs.nrings = cfg.nrings;
    fs.ring_leaf = cfg.ring_leaf;
    fs.ring_unit = cfg.ring_unit;
    fs.spec.nrows = codecs.total_rows;
    true
}

/// Replaces `sift_f2_scope_fuse_decide` (`src/col/f2/scope/build_fused.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_fuse_decide(
    fz_ptr: *mut CF2ScopeFuse,
    codecs_ptr: *const CBuildSharedCodecs,
    nparticipants: i32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (fz, codecs) = (&mut *fz_ptr, &*codecs_ptr);
        let mut store = ptr::null_mut();

        pg_rs_call(fz.index, |eb| {
            sift_pg_f2_store_open(fz.index, &mut store, eb)
        });
        if codecs.non_null.is_null()
            || codecs.scope_cols.is_null()
            || codecs.ncols != (*store.cast::<CF2Store>()).ncols
        {
            with_refreshes(|r| r.fused_declined += 1);
            return false;
        }
        let mut cs = CodecShapes {
            codecs: codecs_ptr,
            store: store.cast(),
        };
        let shapes = CF2sShapes {
            arg: (&raw mut cs).cast(),
            direct: Some(codec_direct),
            shape: Some(codec_shape),
        };
        let (dcx, old) = crate::f2::scope::store::common::mcxt_create_switch(
            fz.index,
            c"sift scope fused decide",
            false,
        );
        let n0 = (*fz.h).nscopes.max(1) as usize;
        let mut plans: Vec<CScopeDimPlan> = vec![core::mem::zeroed(); n0];
        let mut s = 0i32;
        while s < (*fz.h).nscopes {
            let fs = &mut *fuse_scope_ptr(fz.h, s);
            if decide_one(
                fz,
                store.cast(),
                &shapes,
                codecs,
                fs,
                &mut plans[s as usize],
            ) {
                s += 1;
            } else {
                let rem = (*fz.h).nscopes - s - 1;
                if rem > 0 {
                    ptr::copy(
                        fuse_scope_ptr(fz.h, s + 1),
                        fuse_scope_ptr(fz.h, s),
                        rem as usize,
                    );
                }
                (*fz.h).nscopes -= 1;
                with_refreshes(|r| r.fused_declined += 1);
            }
        }
        let n = (*fz.h).nscopes;
        let packed = if n > 0 {
            let mut ndicts = [0u32; SIFT_SCOPE_MAX];
            let mut pbytes = [0usize; SIFT_SCOPE_MAX];
            let mut loffs = [0usize; SIFT_SCOPE_MAX];
            let mut doffs = [0usize; SIFT_SCOPE_MAX];
            let mut total = fz.size;
            for i in 0..n as usize {
                ndicts[i] = plans[i].ndict;
                pbytes[i] = if plans[i].ndict > 0 {
                    dim_plan_bytes(&plans[i])
                } else {
                    0
                };
            }
            if !sift_rs_f2b_fuse_plan_dim_pack(
                fz.size,
                n as u32,
                ndicts.as_ptr(),
                pbytes.as_ptr(),
                MAX_ALLOC_HUGE,
                loffs.as_mut_ptr(),
                doffs.as_mut_ptr(),
                &mut total,
            ) {
                false
            } else {
                if total != fz.size {
                    let mut nh = ptr::null_mut();

                    pg_rs_call(fz.index, |eb| {
                        sift_pg_w6b_repalloc_huge(fz.h.cast(), total, &mut nh, eb)
                    });
                    fz.h = nh.cast();
                    for i in 0..n as usize {
                        let fs = &mut *fuse_scope_ptr(fz.h, i as i32);
                        fs.dict_n = plans[i].ndict;
                        if plans[i].ndict == 0 {
                            continue;
                        }
                        fs.dict_lens_off = loffs[i];
                        fs.dict_data_off = doffs[i];

                        sift_f2s_dim_plan_pack(
                            (&raw const plans[i]).cast(),
                            fz.h.byte_add(loffs[i]).cast(),
                            fz.h.byte_add(doffs[i]).cast(),
                        );
                    }
                    fz.size = total;
                }
                true
            }
        } else {
            false
        };

        let _ = sift_pg_mcxt_switch(old);
        pg_rs_call(fz.index, |eb| sift_host_pg_mcxt_delete(dcx.cast(), eb));

        if !packed {
            return false;
        }

        (*fz.h).nparticipants = nparticipants;
        (*fz.h).mem_budget = sift_rs_f2b_fuse_builder_budget(
            (*fuse_scope_ptr(fz.h, 0)).spec.mem_budget,
            fz.size,
            nparticipants,
            (*fz.h).nscopes,
            BLCKSZ as u64,
        );

        true
    }
}

/// Replaces `sift_f2_scope_fuse_size` (`src/col/f2/scope/build_fused.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_fuse_size(fz: *const CF2ScopeFuse) -> usize {
    unsafe { (*fz).size }
}

/// Replaces `sift_f2_scope_fuse_share` (`src/col/f2/scope/build_fused.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_fuse_share(
    fz_ptr: *mut CF2ScopeFuse,
    at: *mut c_void,
    fs: *mut c_void,
    pcxt: *mut c_void,
) {
    let fz = unsafe { &mut *fz_ptr };
    unsafe {
        ptr::copy_nonoverlapping(fz.h.cast::<u8>(), at.cast::<u8>(), fz.size);
        sift_host_free(fz.h);
        fz.h = at.cast();
        fz.fs = fs;
        sift_pg_w6b_par_barrier_init((*fz.h).phase3.as_mut_ptr().cast());
        if (*fz.h).nparticipants >= 2 && (*fz.h).nscopes > 0 {
            sift_pg_w6b_par_barrier_join(
                fz.phase3.as_mut_ptr().cast(),
                (*fz.h).phase3.as_mut_ptr().cast(),
                pcxt,
            );
        }
        (*fz.h).phase3_ready = false;
        (*fz.h).merge_nparts = 0;
        (*fz.h).merge_parts_dp = 0;
        for s in 0..(*fz.h).nscopes {
            let sc = &mut *fuse_scope_ptr(fz.h, s);
            sc.merge_active = false;
            sift_pg_w6b_atomic_u64_init(&mut sc.merge_peak_bytes, 0);
        }
    }
}

/// Replaces `sift_f2_scope_fuse_attach` (`src/col/f2/scope/build_fused.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_fuse_attach(
    heap: *mut HostRel,
    index: *mut HostRel,
    at: *mut c_void,
    fs: *mut c_void,
    who: i32,
) -> *mut CF2ScopeFuse {
    let fz = crate::f2::scope::store::common::host_alloc_cur_a8(size_of::<CF2ScopeFuse>(), true)
        .cast::<CF2ScopeFuse>();
    let mut snap = ptr::null_mut();
    unsafe {
        pg_rs_call(index, |e| sift_pg_w6b_tx_snapshot(&mut snap, e));
        (*fz).heap = heap;
        (*fz).index = index;
        (*fz).h = at.cast();
        (*fz).fs = fs;
        (*fz).cx = sift_host_current_mcxt().cast();
        (*fz).snap = snap;
        (*fz).snap_owner = sift_pg_w6b_current_resowner();
        (*fz).who = who;
    }
    fz
}

/// Replaces `sift_f2s_fuse_cfg` (`src/col/f2/scope/build_fused.c`).
pub(crate) unsafe fn sift_f2s_fuse_cfg(
    index: *mut HostRel,
    store: *const CF2Store,
    fs_ptr: *const CFuseScope,
    maps: *const CScopeMapMeasures,
    cfg_ptr: *mut CScopeCfgFull,
) {
    let (fs, cfg) = unsafe { (&*fs_ptr, &mut *cfg_ptr) };
    unsafe { sift_f2s_cfg(index, store.cast(), fs.ord, cfg_ptr.cast()) };
    cfg.nrings = fs.nrings;
    cfg.ring_leaf = fs.ring_leaf;
    cfg.ring_unit = fs.ring_unit;
    let _ = unsafe { sift_f2s_bind_maps(cfg_ptr.cast(), store.cast(), maps.cast()) };
    let _ = unsafe { sift_f2s_bind_lists(cfg, store, &fs.lists) };
    cfg.shape.ndims = fs.spec.shape.ndims;
    cfg.shape.nrollups = fs.spec.shape.nrollups;
    cfg.shape.dim_bins = fs.spec.shape.dim_bins;
    cfg.shape.rollup = fs.spec.shape.rollup;
    for d in 0..usize::from(cfg.shape.ndims).min(8) {
        cfg.dim_desc[d] = unsafe { *(&raw const fs.spec.dim_desc[d]) };
        cfg.dim_leaf[d] = i32::from(fs.spec.dim_desc[d].leaf);
    }
}

pub(super) unsafe fn worker_builders_init(fz: &mut CF2ScopeFuse, store: *mut CF2Store) {
    let (nscopes, budget) = unsafe { ((*fz.h).nscopes, (*fz.h).mem_budget) };
    unsafe {
        pg_rs_call(fz.index, |eb| {
            sift_pg_mcxt_create(
                fz.cx.cast(),
                c"sift scope fused builders".as_ptr(),
                false,
                &mut fz.bcx,
                eb,
            )
        });
        sift_pg_w6b_mem_init_sub(
            &mut fz.mem,
            c"scope_inline".as_ptr(),
            fz.bcx,
            budget * nscopes as u64,
        );
    }
    let old = unsafe { sift_pg_mcxt_switch(fz.bcx) };
    let bytes = (size_of::<CFuseBuilder>() + size_of::<i32>()) * nscopes.max(1) as usize;
    fz.wb = crate::f2::scope::store::common::host_alloc_cur_a8(bytes, true).cast();
    fz.flush_order = unsafe { fz.wb.add(nscopes as usize).cast::<i32>() };
    let mut scope_nkeys = [0u32; SIFT_SCOPE_MAX];
    for s in 0..nscopes {
        let (fs, wb) = unsafe { (&mut *fuse_scope_ptr(fz.h, s), &mut *fz.wb.add(s as usize)) };
        let mut spec = fs.spec;
        wb.pm = unsafe { fuse_pm_view(fz.h, fs) };
        scope_nkeys[s as usize] = wb.pm.nkeys;
        unsafe {
            ptr::copy_nonoverlapping(&fs.maps, &mut wb.maps, 1);
            wb.lists = fs.lists;
            sift_f2s_fuse_cfg(fz.index, store, fs, &wb.maps, &mut wb.cfg);
            if fs.dict_n > 0 {
                sift_f2s_dim_plan_unpack(
                    fs.dict_n,
                    fz.h.byte_add(fs.dict_lens_off).cast(),
                    fz.h.byte_add(fs.dict_data_off).cast(),
                    (&raw mut wb.dim_plan).cast(),
                );
            }
        }
        spec.map_meas = &wb.maps;
        spec.list_meas = &wb.lists;
        spec.output = &mut wb.out;
        spec.em_dropped = &mut fs.em_dropped;
        spec.partial = true;
        spec.multi_part_ids = unsafe { (*fz.h).nranges > 1 };
        spec.mem_budget = budget;
        spec.pool_limit =
            unsafe { sift_scope_inline_pool_cap(sift_pg_w6b_mem_pool_cap(budget, 8) as u64) };
        spec.no_opt_streams = true;
        spec.envelope = (&raw mut fz.mem).cast();
        unsafe {
            wb.b = sift_scope_build_begin(&spec, &mut wb.pm).cast();
            sift_scope_build_ring_order(wb.b.cast(), wb.ring_order.as_mut_ptr().cast());
            sift_f2s_dims_seed(wb.b.cast(), (&raw const wb.dim_plan).cast());
        }
    }
    unsafe {
        sift_rs_f2b_fuse_flush_order(scope_nkeys.as_ptr(), nscopes as u32, fz.flush_order);
        let _ = sift_pg_mcxt_switch(old);
    }
}
