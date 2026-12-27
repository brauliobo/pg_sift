//! Pure-Rust fused index-build scope summary orchestration
//! (replaces 100% of `src/col/f2/scope/build_fused.c`).

#![allow(private_interfaces)]

use crate::scope::store::Phase;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use crate::f2::cube::abi::{
    SiftScopeMergeJobC, SiftScopeMetaC, SiftScopePairMapC, SiftScopePartMapEntryC,
    SiftScopeSectionC, SiftScopeWriteC,
};
use crate::f2::cube::build_time::sift_scope_build_abort;
use crate::f2::cube::pairmap::sift_spm_cluster_auto;
use crate::f2::cube::route_api::object::{sift_scope_meta_close, sift_scope_meta_open_range};
use crate::shared::SiftPartDesc;
use sift_pg_base::pg::frame::pg_rs_call;

use super::super::absorb_rt::sift_pg_f2_store_open;
use super::super::build_rt::{
    sift_f2s_decide, sift_f2s_parts_rows, sift_f2s_spec_init, use_l1_meas_only,
};
use super::super::ent_cb_rt::sift_f2s_source;
use super::super::ent_rt::{
    sift_f2s_leaf_direct, sift_f2s_leaf_shape, sift_f2s_parts_add, sift_f2s_parts_new,
};
use super::super::fuse_refresh::{
    F2bFuseSpecHoldC, sift_rs_f2b_fuse_can_use_phase3, sift_rs_f2b_fuse_part_align,
    sift_rs_f2b_fuse_parts_covered, sift_rs_f2b_fuse_spec_holds,
};
use super::super::pack_open::CSiftManifestScopeRef;
use super::super::pg_leaf::{sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch};
use super::super::slot_abi::CScopeSlotFull;
use super::super::slot_meta_rt::{sift_f2s_parts_in_manifest, sift_f2s_parts_of_manifest};
use super::super::storage_api::{
    sift_f2s_commit_scopes, sift_f2s_fuse_parts_gen_map, sift_f2s_fuse_srcs_close,
    sift_f2s_fuse_srcs_open, sift_f2s_obj_append, sift_f2s_obj_init, sift_f2s_write_object,
};
use super::super::structs::CScopeParts;
use crate::scope::store::abi::CF2ScopeFuse;
use crate::scope::store::abi::CF2sShapes;
use crate::scope::store::abi::CFuseParSrcs;
use crate::scope::store::abi::CLz4Reader;
use crate::scope::store::abi::CScopeBuildSpec;
use crate::scope::store::abi::CScopeLeafShape;
use crate::scope::store::abi::CScopeStorageFull;
use crate::scope::store::abi::SIFT_SCOPE_PART_ALIGN_GRANS;
use crate::scope::store::abi::SIFT_SCOPEREF_PREBUILT;
use crate::scope::store::abi::SIFT_SMETA_CLUSTERED;
use crate::scope::store::abi::SIFT_SMETA_L1_MEAS_ONLY;
use crate::scope::store::abi::SIFT_SMETA_L2_ONLY;
use crate::scope::store::abi::SIFT_SMETA_OPEN_LAZY_TOPK;
use crate::scope::store::abi::with_refreshes;
use crate::scope::store::cfg::api::sift_f2s_cfg;
use crate::scope::store::cfg::maps::sift_f2s_bind_maps;
use crate::scope::store::cfg::structs::CF2Store;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::cow::api::sift_lz4r_read;
use crate::scope::store::cow::api::sift_lz4w_write;
use crate::scope::store::lineage::api::sift_f2s_dims_hold;
use crate::scope::store::list::meas_rt::sift_f2s_bind_lists;
use crate::scope::store::types::CGenMap;
use crate::scope::store::types::CManifestRead;

use super::*;

/// Replaces `sift_f2_scope_fuse_part` (`src/col/f2/scope/build_fused.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_fuse_part(
    fz_ptr: *mut CF2ScopeFuse,
    range: i32,
    part_id: u64,
    d: *const SiftPartDesc,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let fz = &mut *fz_ptr;
        let (cx, old) = crate::f2::scope::store::common::mcxt_create_switch(
            fz.index,
            c"sift scope fused part",
            false,
        );
        let mut store = ptr::null_mut();
        let mut part = ptr::null_mut();

        pg_rs_call(fz.index, |eb| {
            sift_pg_f2_store_open(fz.index, &mut store, eb)
        });
        pg_rs_call(fz.index, |eb| {
            sift_pg_w5a_part_open_desc(fz.index, d.cast(), part_id as u32, &mut part, eb)
        });

        let ngranules = *(part.byte_add(48).cast::<u32>());
        if ngranules > 0 {
            if fz.wb.is_null() {
                worker_builders_init(fz, store.cast());
            }
            sift_pg_w6b_mcxt_set_parent(cx.cast(), fz.bcx);
            for s in 0..(*fz.h).nscopes {
                let (fs, wb) = (&*fuse_scope_ptr(fz.h, s), &mut *fz.wb.add(s as usize));
                let p_raw = sift_f2s_parts_new(
                    fz.index,
                    store,
                    fz.heap,
                    &wb.cfg,
                    fz.snap,
                    (&raw mut wb.pm).cast(),
                    1,
                );
                let p = &mut *p_raw;
                let part_align = sift_rs_f2b_fuse_part_align(
                    ngranules,
                    SIFT_SCOPE_PART_ALIGN_GRANS,
                    fs.spec.legacy_f2,
                    (*fz.h).nranges,
                );
                let local_base = sift_scope_build_add_part_owned(
                    wb.b.cast(),
                    (*d).part_gen,
                    ngranules,
                    if part_align { part_id } else { 0 },
                );

                sift_topk_order_add(
                    wb.ring_order.as_mut_ptr().cast(),
                    fz.bcx.cast(),
                    local_base,
                    range as u32,
                );
                let slot = sift_f2s_parts_add(p, d.cast(), part_id, local_base, ngranules);
                (*slot).part = part;

                p.excl_leaf = fs.excl_leaf;
                p.dim_plan = (&raw const wb.dim_plan).cast();
                p.build = wb.b.cast();
                let src = sift_f2s_source(p);
                for g in 0..ngranules {
                    sift_scope_build_on_granule(
                        wb.b.cast(),
                        (&raw const src).cast(),
                        local_base + g,
                    );
                }
            }
        }

        let _ = sift_pg_mcxt_switch(old);
        pg_rs_call(fz.index, |eb| sift_host_pg_mcxt_delete(cx.cast(), eb));
    }
}

pub(super) fn builders_close(fz: &mut CF2ScopeFuse, unwind: bool) {
    let bcx = fz.bcx;
    let wb = fz.wb;
    if bcx.is_null() {
        return;
    }
    fz.bcx = ptr::null_mut();
    fz.wb = ptr::null_mut();
    fz.flush_order = ptr::null_mut();
    if unwind && !wb.is_null() {
        for s in 0..unsafe { (*fz.h).nscopes } {
            unsafe { sift_scope_build_abort((*wb.add(s as usize)).b.cast()) };
        }
    }
    unsafe {
        sift_pg_w6b_mem_end(&mut fz.mem);
        pg_rs_call(fz.index, |eb| sift_host_pg_mcxt_delete(bcx, eb));
    }
}

/// Replaces `sift_f2_scope_fuse_flush` (`src/col/f2/scope/build_fused.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_fuse_flush(fz_ptr: *mut CF2ScopeFuse) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let fz = &mut *fz_ptr;
        if fz.wb.is_null() {
            return;
        }
        let nscopes = (*fz.h).nscopes;
        for &s in sift_pg_base::guard::opt_slice(fz.flush_order, nscopes.max(0) as usize) {
            let wb = &mut *fz.wb.add(s as usize);
            if wb.b.is_null() {
                continue;
            }
            let (fcx, old) = crate::f2::scope::store::common::mcxt_create_switch(
                fz.index,
                c"sift scope fused flush",
                false,
            );
            let mut f = ptr::null_mut();
            let stride = (*fz.h).max_participants;
            if fz.fs.is_null() {
                let prev = sift_pg_mcxt_switch(fz.cx.cast());
                pg_rs_call(fz.index, |eb| sift_pg_w6b_buffile_create_temp(&mut f, eb));
                {
                    let _ = sift_pg_mcxt_switch(prev);
                    *fz.local.add((s * stride + fz.who) as usize) = f.cast();
                }
            } else {
                let ord = (*fuse_scope_ptr(fz.h, s)).ord;
                let cname = std::ffi::CString::new(format!("fscope.{ord}.{}", fz.who)).unwrap();

                pg_rs_call(fz.index, |eb| {
                    sift_pg_w6b_buffile_create_fs(fz.fs.cast(), cname.as_ptr(), &mut f, eb)
                });
            }
            let mut lz4w = [0u64; 172];
            let mut disk_len = 0u64;
            {
                pg_rs_call(fz.index, |eb| {
                    sift_pg_w6b_lz4w_init(lz4w.as_mut_ptr().cast(), f, fcx.cast(), eb)
                });
                wb.out = core::mem::zeroed();
                wb.out.append = sift_lz4w_write as *const c_void;
                wb.out.arg = lz4w.as_mut_ptr().cast();
                sift_scope_build_end(wb.b.cast(), ptr::null_mut(), ptr::null_mut());
                wb.b = ptr::null_mut();
                close_probe(&wb.pm);
                pg_rs_call(fz.index, |eb| {
                    sift_pg_w6b_lz4w_finish(lz4w.as_mut_ptr().cast(), &mut disk_len, eb)
                });
                let _ = sift_pg_mcxt_switch(old);
                if !fz.fs.is_null() {
                    sift_pg_w6b_buffile_close(&mut f, false);
                }
                sift_pg_w6b_write_barrier();
                *fuse_lens(fz.h).add((s * stride + fz.who) as usize) = disk_len;
                pg_rs_call(fz.index, |eb| sift_host_pg_mcxt_delete(fcx.cast(), eb));
            }
        }
        builders_close(fz, false);
    }
}

pub(super) fn parts_covered(fz: &mut CF2ScopeFuse, s: i32, p: &CScopeParts) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (np, stride) = ((*fz.h).nparticipants, (*fz.h).max_participants);
        let pn = p.n.max(0) as usize;
        let mut mg = vec![0u64; pn.max(1)];
        let mut mn = vec![0u32; pn.max(1)];
        let mut sg = vec![0u64; pn.max(1)];
        let mut sn = vec![0u32; pn.max(1)];
        let slots = p.s.cast::<CScopeSlotFull>();
        for i in 0..pn {
            mg[i] = (*slots.add(i)).part_gen;
            mn[i] = (*slots.add(i)).ng;
        }
        let mut nseen = 0usize;
        let mut ok = true;
        for who in 0..np {
            if !ok {
                break;
            }
            let disk_len = *fuse_lens(fz.h).add((s * stride + who) as usize);
            if disk_len == 0 {
                continue;
            }
            let mut f = if fz.fs.is_null() {
                (*fz.local.add((s * stride + who) as usize)).cast::<sift_abi::HostBufFile>()
            } else {
                let ord = (*fuse_scope_ptr(fz.h, s)).ord;
                let cname = std::ffi::CString::new(format!("fscope.{ord}.{who}")).unwrap();
                let mut fh = ptr::null_mut();

                pg_rs_call(fz.index, |eb| {
                    sift_pg_w6b_buffile_open_fs(fz.fs.cast(), cname.as_ptr(), &mut fh, eb)
                });
                fh
            };
            let mut reader: CLz4Reader = core::mem::zeroed();
            let mut m: SiftScopeMetaC = core::mem::zeroed();

            pg_rs_call(fz.index, |eb| {
                sift_pg_w6b_lz4r_open((&raw mut reader).cast(), f.cast(), disk_len, eb)
            });
            let sec = SiftScopeSectionC {
                p: ptr::null(),
                len: reader.raw_len,
                off: 0,
                read: sift_lz4r_read as *const c_void,
                arg: (&raw mut reader).cast(),
            };
            let mut meta_open = false;
            if !sift_scope_meta_open_range(&mut m, &sec, SIFT_SMETA_OPEN_LAZY_TOPK) {
                ok = false;
            } else {
                meta_open = true;
                if m.hdr.nparts as usize > pn.saturating_sub(nseen) {
                    ok = false;
                }
                for j in 0..m.hdr.nparts {
                    if !ok {
                        break;
                    }
                    let mut pe = SiftScopePartMapEntryC::default();
                    let e = &*scope_part_at(&m, j, &mut pe);
                    sg[nseen] = e.part_gen;
                    sn[nseen] = e.ngranules;
                    nseen += 1;
                }
            }
            if meta_open {
                sift_scope_meta_close(&mut m);
            }
            sift_pg_w6b_lz4r_close((&raw mut reader).cast());
            if !fz.fs.is_null() {
                sift_pg_w6b_buffile_close(&mut f, false);
            }
        }
        ok && sift_rs_f2b_fuse_parts_covered(
            mg.as_ptr(),
            mn.as_ptr(),
            pn as u32,
            sg.as_ptr(),
            sn.as_ptr(),
            nseen as u32,
        )
    }
}

pub(super) unsafe extern "C" fn part_direct_cb(arg: *mut c_void, leaf: i32) -> bool {
    unsafe { sift_f2s_leaf_direct((*arg.cast::<PartShapes>()).p, leaf) }
}

pub(super) unsafe extern "C" fn part_shape_cb(
    arg: *mut c_void,
    leaf: i32,
    sh: *mut CScopeLeafShape,
) {
    let ps = unsafe { &*arg.cast::<PartShapes>() };
    let mut raw = [0u64; 4];
    unsafe {
        sift_f2s_leaf_shape(ps.p, leaf, &mut raw);
        *sh = CScopeLeafShape {
            nrows: raw[0],
            nnull: raw[1],
            nzones: 1,
            nrise: u64::from((*ps.store).nkey > 0 && i32::from((*ps.store).key_cols[0]) == leaf),
        };
    }
}

/// Replaces `sift_f2s_fuse_holds` (`src/col/f2/scope/build_fused.c`).
pub(crate) unsafe fn sift_f2s_fuse_holds(
    fz_ptr: *mut CF2ScopeFuse,
    store: *mut CF2Store,
    s: i32,
    p_ptr: *mut CScopeParts,
    pm: &mut SiftScopePairMapC,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (fz, p) = (&mut *fz_ptr, &mut *p_ptr);
        let fs = &*fuse_scope_ptr(fz.h, s);
        let fcl = fs.spec.flags & SIFT_SMETA_CLUSTERED;
        if p.n == 0 || (fcl != 0 && fcl != sift_spm_cluster_auto(pm)) {
            return false;
        }
        let mut cfg: CScopeCfgFull = core::mem::zeroed();
        let mut spec: CScopeBuildSpec = core::mem::zeroed();
        sift_f2s_cfg(fz.index, store.cast(), fs.ord, (&raw mut cfg).cast());
        cfg.nrings = i32::from(cfg.time_leaf >= 0);
        if !sift_f2s_bind_maps(
            (&raw mut cfg).cast(),
            store.cast(),
            (&raw const fs.maps).cast(),
        ) {
            return false;
        }
        if !sift_f2s_bind_lists(&mut cfg, store, &fs.lists) {
            return false;
        }
        sift_f2s_spec_init(fz.index, store, &cfg, fz.snap, fs.gen_val, &mut spec);
        spec.flags |= SIFT_SMETA_L2_ONLY;
        let mut ps = PartShapes { p: p_ptr, store };
        let shapes = CF2sShapes {
            arg: (&raw mut ps).cast(),
            direct: Some(part_direct_cb),
            shape: Some(part_shape_cb),
        };
        let excl = sift_f2s_decide(&shapes, &mut cfg, store, fcl, &mut spec);
        p.excl_leaf = i32::from(excl);
        if use_l1_meas_only(fz.index, &fs.spec.shape) {
            spec.flags |= SIFT_SMETA_L1_MEAS_ONLY;
        }
        let chk = F2bFuseSpecHoldC {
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
            dims_hold: sift_f2s_dims_hold(
                p_ptr.cast(),
                (&raw const cfg).cast(),
                (&raw const fs.spec).cast(),
            ),
            pad: [0; 7],
            parts_rows: sift_f2s_parts_rows(p_ptr),
            fs_nrows: fs.spec.nrows,
        };
        if !sift_rs_f2b_fuse_spec_holds(&chk) {
            return false;
        }
        parts_covered(fz, s, p)
    }
}

pub(super) fn objs_drop(fz: &mut CF2ScopeFuse, s: i32) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (np, stride, ord) = (
            (*fz.h).nparticipants,
            (*fz.h).max_participants,
            (*fuse_scope_ptr(fz.h, s)).ord,
        );
        for who in 0..np {
            if !fz.fs.is_null() {
                let cname = std::ffi::CString::new(format!("fscope.{ord}.{who}")).unwrap();
                sift_pg_w6b_buffile_delete_fs(fz.fs, cname.as_ptr());
            } else {
                sift_pg_w6b_buffile_close(fz.local.add((s * stride + who) as usize).cast(), false);
            }
        }
    }
}

pub(super) unsafe fn manifest_parts(
    fz: &mut CF2ScopeFuse,
    store: *mut CF2Store,
    mr: &CManifestRead,
    s: i32,
    flags: u8,
    cfg: &mut CScopeCfgFull,
    pm: &mut SiftScopePairMapC,
) -> *mut CScopeParts {
    let fs = unsafe { &*fuse_scope_ptr(fz.h, s) };
    *pm = unsafe { fuse_pm_view(fz.h, fs) };
    pm.from_btree &= (flags & SIFT_SCOPEREF_PREBUILT) == 0;
    unsafe { sift_f2s_fuse_cfg(fz.index, store, fs, &fs.maps, cfg) };
    let n = unsafe { sift_f2s_parts_in_manifest(mr) };
    let p = unsafe {
        sift_f2s_parts_new(
            fz.index,
            store.cast(),
            fz.heap,
            cfg,
            fz.snap,
            core::ptr::from_mut(pm).cast(),
            n,
        )
    };
    unsafe { sift_f2s_parts_of_manifest(p, mr, SIFT_SMETA_L2_ONLY) };
    p
}

/// Replaces `sift_f2_scope_fuse_finish` (`src/col/f2/scope/build_fused.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_fuse_finish(fz_ptr: *mut CF2ScopeFuse, flags: u8) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let fz = &mut *fz_ptr;
        sift_f2_scope_fuse_flush(fz_ptr);
        let (cx, old) = open_temp_mcxt(fz.index, c"sift scope fused summaries".as_ptr());
        let mut store = ptr::null_mut();
        let mut mr: CManifestRead = core::mem::zeroed();

        pg_rs_call(fz.index, |eb| {
            sift_pg_f2_store_open(fz.index, &mut store, eb)
        });
        pg_rs_call(fz.index, |eb| {
            sift_pg_w6b_settled_manifest(fz.index, store.cast(), &mut mr, eb)
        });

        let nscopes = (*fz.h).nscopes;
        let mut held = 0u32;
        for s in 0..nscopes {
            let (scx, prev) = open_temp_mcxt(fz.index, c"sift scope fused check".as_ptr());
            let mut cfg: CScopeCfgFull = core::mem::zeroed();
            let mut pm: SiftScopePairMapC = core::mem::zeroed();
            if mr.n > 0 {
                let p = manifest_parts(fz, store.cast(), &mr, s, flags, &mut cfg, &mut pm);
                if sift_f2s_fuse_holds(fz_ptr, store.cast(), s, p, &mut pm) {
                    held |= 1u32 << s;
                }
                close_probe(&pm);
            }
            {
                let _ = sift_pg_mcxt_switch(prev);
                pg_rs_call(fz.index, |eb| sift_host_pg_mcxt_delete(scx, eb));
            }
            if (held & (1u32 << s)) == 0 {
                objs_drop(fz, s);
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
                pg_rs_call(fz.index, |eb| {
                    sift_pg_mcxt_create(cx, c"sift scope fused one".as_ptr(), false, &mut scx, eb)
                });
                sift_pg_mcxt_switch(scx)
            };
            let mut cfg: CScopeCfgFull = core::mem::zeroed();
            let mut pm: SiftScopePairMapC = core::mem::zeroed();
            let p = manifest_parts(fz, store.cast(), &mr, s, flags, &mut cfg, &mut pm);
            if !refs.is_empty() {
                pg_rs_call(fz.index, |eb| sift_pg_w6b_gate(0, eb));
            }
            let (fs, pn) = (&mut *fuse_scope_ptr(fz.h, s), (*p).n.max(0) as usize);
            let mut parts: Vec<SiftScopePartMapEntryC> = Vec::with_capacity(pn.max(1));
            let mut part_ids = Vec::<u64>::with_capacity(pn.max(1));
            let slots = (*p).s.cast::<CScopeSlotFull>();
            for sl in sift_pg_base::guard::opt_slice(slots, pn) {
                parts.push(SiftScopePartMapEntryC {
                    part_gen: sl.part_gen,
                    base_granule_idx: sl.base,
                    ngranules: sl.ng,
                });
                part_ids.push(sl.part_id);
            }
            let mut gm = CGenMap {
                gen_arr: ptr::null_mut(),
                val_arr: ptr::null_mut(),
                mask: 0,
                _pad: 0,
            };
            let mut srcs: CFuseParSrcs = core::mem::zeroed();
            let mut out = [0u64; 185];
            let mut output: SiftScopeWriteC = core::mem::zeroed();
            output.append = sift_f2s_obj_append as *const c_void;
            output.arg = out.as_mut_ptr().cast();
            let mut spec = fs.spec;
            let maps_ptr = &fs.maps;
            let lists_ptr = &fs.lists;
            spec.map_meas = maps_ptr;
            spec.list_meas = lists_ptr;
            spec.output = &mut output;

            Phase::MergeScope.visit();
            sift_f2s_fuse_parts_gen_map(parts.as_ptr().cast(), pn as u32, (&raw mut gm).cast());
            sift_f2s_fuse_srcs_open(
                fz.h.cast(),
                s,
                fz.fs.cast(),
                fz.local.cast(),
                parts.as_ptr().cast(),
                pn as u32,
                (&raw const gm).cast(),
                (&raw mut srcs).cast(),
            );
            sift_f2s_obj_init(
                out.as_mut_ptr().cast(),
                crate::scope::store::cow::root::sift_f2s_obj_limit(),
            );

            let use_pids = parts_allow_part_align(parts.as_ptr(), part_ids.as_ptr(), pn as u32);
            let (mcx, mold) = crate::f2::scope::store::common::mcxt_create_switch(
                fz.index,
                c"sift scope fused merge",
                false,
            );
            let mut peak = 0u64;
            let mut job: SiftScopeMergeJobC = core::mem::zeroed();
            job.spec = (&raw mut spec).cast();
            job.pm = &mut pm;
            job.parts = parts.as_ptr();
            job.part_ids = if use_pids {
                part_ids.as_ptr()
            } else {
                ptr::null()
            };
            job.nparts = pn as u32;
            job.src = srcs.src;
            job.nsrc = srcs.nsrc as u32;
            job.peak_bytes = &mut peak;
            let dsa_parts = if !fz.dsa.is_null() && (*fz.h).merge_parts_dp != 0 {
                sift_pg_w6b_dsa_get_address(fz.dsa.cast(), (*fz.h).merge_parts_dp).cast::<u8>()
            } else {
                ptr::null()
            };
            if sift_rs_f2b_fuse_can_use_phase3(
                !fz.sfs.is_null(),
                !fz.dsa.is_null(),
                (*fz.h).phase3_ready,
                fs.merge_active,
                (*fz.h).merge_parts_dp != 0,
                (*fz.h).merge_nparts,
                pn as u32,
                srcs.nsrc,
                fs.merge_plan.nsrc,
                parts.as_ptr().cast(),
                dsa_parts,
                pn * size_of::<SiftScopePartMapEntryC>(),
            ) {
                let pfx = std::ffi::CString::new(format!("fmshard.{}", fs.ord)).unwrap();

                sift_scope_par_merge_finish(
                    &mut job,
                    &mut fs.merge_plan,
                    fz.sfs,
                    pfx.as_ptr(),
                    ptr::null_mut(),
                );
                peak = peak.max(sift_pg_w6b_atomic_u64_read(&mut fs.merge_peak_bytes));
            } else {
                sift_scope_merge(&mut job, ptr::null_mut());
            }
            peak = peak.max(super::super::pg_leaf::sift_pg_mcxt_allocated(mcx.cast()));
            {
                let _ = sift_pg_mcxt_switch(mold);
                pg_rs_call(fz.index, |eb| sift_host_pg_mcxt_delete(mcx.cast(), eb));
            }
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
                sift_f2s_fuse_srcs_close((&raw mut srcs).cast(), Some(buffile_close_normal));
                objs_drop(fz, s);
                sift_f2s_write_object(
                    (&raw const st).cast(),
                    fs.ord,
                    out.as_mut_ptr().cast(),
                    fs.gen_val,
                    pm.nkeys,
                    fs.spec.flags,
                    ptr::null_mut(),
                    ptr::null(),
                    (flags & SIFT_SCOPEREF_PREBUILT) != 0,
                    ptr::null_mut(),
                    sift_pg_w6a_maint_step_bytes(),
                )
            };
            close_probe(&pm);
            built_ref.flags = flags;
            refs.push(built_ref);
            fused |= 1u32 << fs.ord;
            {
                let _ = sift_pg_mcxt_switch(prev);
                pg_rs_call(fz.index, |eb| sift_host_pg_mcxt_delete(scx, eb));
            }
        }
        let _ = sift_f2s_commit_scopes(
            fz.index,
            refs.as_mut_ptr(),
            refs.len() as i32,
            ptr::null_mut(),
        );
        with_refreshes(|r| r.fused += refs.len() as i32);
        {
            let _ = sift_pg_mcxt_switch(old);
            pg_rs_call(fz.index, |eb| sift_host_pg_mcxt_delete(cx, eb));
        }
        let _ = sift_pg_w6b_fsm_note_orphans;
        fused
    }
}

pub(super) fn fuse_close(fz: &mut CF2ScopeFuse, unwind: bool) {
    unsafe {
        Phase::FuseClose.visit();
        sift_pg_w6b_par_barrier_leave(fz.phase3.as_mut_ptr().cast());
        builders_close(fz, unwind);
    }
    if fz.fs.is_null() {
        let total = unsafe { (*fz.h).nscopes * (*fz.h).max_participants };
        for i in 0..total.max(0) as usize {
            unsafe { sift_pg_w6b_buffile_close(fz.local.add(i).cast(), unwind) };
        }
    }
    for i in 0..fz.nowned.max(0) as usize {
        unsafe { spm_free(*fz.owned.add(i)) };
    }
    unsafe { sift_pg_w6b_unreg_snap_owner(fz.snap, fz.snap_owner) };
}

/// Replaces `sift_f2_scope_fuse_end` (`src/col/f2/scope/build_fused.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_fuse_end(fz: *mut CF2ScopeFuse) {
    unsafe { fuse_close(&mut *fz, false) };
}

/// Replaces `sift_f2_scope_fuse_abort` (`src/col/f2/scope/build_fused.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_fuse_abort(fz: *mut CF2ScopeFuse) {
    unsafe { fuse_close(&mut *fz, true) };
}
