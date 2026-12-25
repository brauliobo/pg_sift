//! Pure-Rust V3 partition-scoped diff/run-index, lazy slot load, checkpoint
//! diff, and refresh_parts runtime orchestration (replaces part 1 of
//! `src/host_pg/f2_scope_pg_v3.c`).

#![allow(unused_imports)]
use super::super::pg_host::{
    sift_pg_mem_delete_release, sift_pg_partentry_at_watermark, sift_pg_pck2_iter_diff_live,
    sift_pg_phase_visit_v3, sift_pg_reconcile_should_rebuild, sift_pg_v3_checkpoint_changes,
    sift_pg_v3_load_pairs, sift_pg_v3_range_resume_start,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2a_cube_ffi::abi::{
    SiftScopeMetaC, SiftScopePairMapC, SiftScopePartMapEntryC, sift_f2a_scope_part_at,
};
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::absorb_rt::sift_pg_manifest_read_parts;
use super::super::dims_lin_rt::sift_pg_gen_map_find;
use super::super::hooks_exec2_ffi::{
    CScopePartitionV3, V3ManifestItemC, V3ReadBatchC, sift_rs_f2b_v3_scan_plan,
};
use super::super::lineage_remap_ffi::CScopeGenerationRunV3;
use super::super::pg_leaf::{
    sift_f2b_hook_bytes_read, sift_host_current_mcxt, sift_pg_debug1, sift_pg_invariant_fail,
    sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::super::prebuilt_lineage_ffi::{CSiftLineageFoldBuf, sift_rs_f2b_lineage_prepare};
use super::super::query_rt::sift_pg_over_slot_of;
use super::super::refresh_budget::CSiftF2PartDiff;
use super::super::refresh_rt::sift_f2b_hook_part_shape_run;
use super::super::scope_structs::{CScopeParts, CScopeSlot};
use super::super::store_structs::{
    CGenMap, CManifestRead, sift_pg_gen_map_init, sift_pg_gen_map_put, sift_pg_limit_exceeded_err,
    sift_pg_meta_map, sift_pg_scan_parts_add, sift_pg_scan_parts_new,
};

#[allow(unused_imports)]
use super::*;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_v3_attach_lazy_run(
    p_ptr: *mut c_void,
    old: *const c_void,
    mr_ptr: *const c_void,
    md: *mut bool,
    lr: u64,
    scap: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &mut *p_ptr.cast::<CScopeParts>() };
    let mr = unsafe { &*mr_ptr.cast::<CManifestRead>() };
    p.lazy_v3 = true;
    p.lazy_old = old;
    p.lazy_extra_rows = lr;
    p.mr_entries = mr.entries.cast();
    p.mr_n = mr.n;
    p.mr_version = mr.version;
    p.lazy_loaded = md;
    let so = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (scap.max(1) as usize) * 4,
            0,
            false,
            err,
        )
    }
    .cast::<i32>();
    if so.is_null() {
        return SiftStatus::ErrOom;
    }
    p.slot_order = so;
    for i in 0..p.n.max(0) {
        unsafe { *p.slot_order.add(i as usize) = i };
    }
    let rs = unsafe { sift_pg_gen_map_init(&mut p.part_id_map, (mr.n.max(1)) as u32, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    for k in 0..mr.n.max(0) as usize {
        let pid = unsafe { (*mr.entries.add(k)).part_id };
        unsafe { sift_pg_gen_map_put(&mut p.part_id_map, pid + 1, k as u32) };
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_refresh_parts_run(
    h: *mut c_void,
    rel: *mut c_void,
    st: *mut c_void,
    cfg: *const c_void,
    sn: *mut c_void,
    pm: *mut c_void,
    mr_ptr: *const c_void,
    old_ptr: *const c_void,
    diff_ptr: *const CSiftF2PartDiff,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let caller_cx = unsafe { sift_host_current_mcxt() };
    let mut cx: *mut c_void = ptr::null_mut();
    let rs = unsafe {
        sift_pg_mcxt_create(
            caller_cx.cast(),
            c"scope refresh parts".as_ptr(),
            false,
            &mut cx,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let old_cx = unsafe { sift_pg_mcxt_switch(cx) };
    let rs = unsafe {
        refresh_parts_in_cx(
            h, rel, st, cfg, sn, pm, mr_ptr, old_ptr, diff_ptr, out_ptr, err,
        )
    };
    let _ = unsafe { sift_pg_mcxt_switch(old_cx) };
    rs
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn refresh_parts_in_cx(
    h: *mut c_void,
    rel: *mut c_void,
    st: *mut c_void,
    cfg: *const c_void,
    sn: *mut c_void,
    pm: *mut c_void,
    mr_ptr: *const c_void,
    old_ptr: *const c_void,
    diff_ptr: *const CSiftF2PartDiff,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mr = unsafe { &*mr_ptr.cast::<CManifestRead>() };
    let old = unsafe { &*old_ptr.cast::<SiftScopeMetaC>() };
    let mr_parts: u32 = (0..mr.n.max(0) as usize)
        .map(|k| unsafe { (*mr.entries.add(k)).nparts })
        .sum();
    let nadded = if diff_ptr.is_null() {
        0
    } else {
        unsafe { (*diff_ptr).nadded }
    };
    let scap = (mr_parts + old.hdr.nparts + nadded) as i32;
    let mut p_ptr: *mut c_void = ptr::null_mut();
    let rs = unsafe { sift_pg_scan_parts_new(rel, st, h, cfg, sn, pm, scap, &mut p_ptr, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let iv3 = is_native_v3(old);
    let mut named = CGenMap {
        gen_arr: ptr::null_mut(),
        val_arr: ptr::null_mut(),
        mask: 0,
        _pad: 0,
    };
    let mut v3i: CV3RunIndex = unsafe { core::mem::zeroed() };
    let mut md: *mut bool = ptr::null_mut();
    let (mut lr, mut lp, mut zp) = (0u64, mr.n as u32, 0u32);
    if iv3 {
        let mut fp: Vec<u64> = Vec::new();
        if !diff_ptr.is_null() {
            let df = unsafe { &*diff_ptr };
            for i in 0..(df.nadded as usize) {
                fp.push(unsafe { (*df.added.cast::<CScopeNewPart>().add(i)).part_id });
            }
            for i in 0..(df.nabsorbing as usize) {
                fp.push(unsafe { *df.absorbing.add(i) });
            }
            fp.sort_unstable();
            fp.dedup();
        }
        let allow_lazy =
            diff_ptr.is_null() || unsafe { !(*diff_ptr).partial && !(*diff_ptr).no_v3_skip };
        let rs = unsafe {
            sift_f2b_hook_v3_runs_build_run(
                old_ptr,
                mr_ptr,
                if fp.is_empty() {
                    ptr::null()
                } else {
                    fp.as_ptr()
                },
                fp.len() as u32,
                allow_lazy,
                (&raw mut v3i).cast(),
                &mut md,
                &mut lr,
                &mut lp,
                &mut zp,
                err,
            )
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
    } else {
        let rs = unsafe { sift_pg_meta_map(old_ptr, &mut named, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
    }
    let has_add = nadded > 0;
    let mut abase: Vec<u64> = Vec::new();
    let mut anext: Vec<u32> = Vec::new();
    let mut ahead = CGenMap {
        gen_arr: ptr::null_mut(),
        val_arr: ptr::null_mut(),
        mask: 0,
        _pad: 0,
    };
    if has_add {
        let df = unsafe { &*diff_ptr };
        let mut nxt = old.hdr.total_granules;
        abase.resize(nadded as usize, 0);
        anext.resize(nadded as usize, u32::MAX);
        let rs = unsafe { sift_pg_gen_map_init(&mut ahead, nadded.max(1), err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        for i in 0..(nadded as usize) {
            let np = unsafe { *df.added.cast::<CScopeNewPart>().add(i) };
            if nxt > u64::from(u32::MAX) - u64::from(np.ngranules) {
                return unsafe {
                    sift_pg_limit_exceeded_err(
                        c"scope summary granule index exceeds limit".as_ptr(),
                        c"Rebuild the scope summary to compact granule indices.".as_ptr(),
                        err,
                    )
                };
            }
            abase[i] = nxt;
            nxt += u64::from(np.ngranules);
        }
        for i in (0..(nadded as usize)).rev() {
            let pg = unsafe { (*df.added.cast::<CScopeNewPart>().add(i)).part_gen };
            let mut pv = 0u32;
            anext[i] = if unsafe { sift_pg_gen_map_find((&raw const ahead).cast(), pg, &mut pv) } {
                pv
            } else {
                u32::MAX
            };
            unsafe { sift_pg_gen_map_put(&mut ahead, pg, i as u32) };
        }
    }
    unsafe { sift_pg_phase_visit_v3(2) };
    let nm_map: *const CGenMap = if iv3 {
        &raw const v3i.head
    } else {
        &raw const named
    };
    for k in 0..mr.n.max(0) as usize {
        if !md.is_null() && !unsafe { *md.add(k) } {
            continue;
        }
        let e = unsafe { &*mr.entries.add(k) };
        let mut pts: *mut CSiftPartDesc = ptr::null_mut();
        let mut np = 0i32;
        let rs = unsafe { sift_pg_manifest_read_parts(rel, e, &mut pts, &mut np, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        unsafe { sift_pg_phase_visit_v3(3) };
        for j in 0..np.max(0) as usize {
            let pd = unsafe { &*pts.add(j) };
            let at_wm = (old.hdr.flags & SIFT_SMETA_L2_ONLY) == 0 || pd.level >= 2;
            if !at_wm {
                continue;
            }
            let (mut ng, mut nr) = (0u32, 0u64);
            let rs = unsafe {
                sift_f2b_hook_part_shape_run(
                    rel,
                    (pd as *const CSiftPartDesc).cast(),
                    e.part_id as u32,
                    &mut ng,
                    &mut nr,
                    err,
                )
            };
            if rs != SiftStatus::Ok {
                return rs;
            }
            if ng == 0 {
                continue;
            }
            let mut at = 0u32;
            if unsafe { sift_pg_gen_map_find(nm_map.cast(), pd.part_gen, &mut at) } {
                if iv3 {
                    unsafe { sift_pg_phase_visit_v3(4) };
                    let mut r = at;
                    while r != u32::MAX {
                        let rn = unsafe { *v3i.runs.add(r as usize) };
                        let mut sl_ptr: *mut c_void = ptr::null_mut();
                        let rs = unsafe {
                            sift_pg_scan_parts_add(
                                p_ptr,
                                pd,
                                e.part_id,
                                rn.local_base as u32,
                                rn.granule_count,
                                &mut sl_ptr,
                                err,
                            )
                        };
                        if rs != SiftStatus::Ok {
                            return rs;
                        }
                        unsafe { (*sl_ptr.cast::<CScopeSlot>()).phys_first = rn.physical_first };
                        r = unsafe { *v3i.next.add(r as usize) };
                    }
                } else {
                    let mut pe: SiftScopePartMapEntryC = unsafe { core::mem::zeroed() };
                    let rs = unsafe { sift_f2a_scope_part_at(old_ptr, at, &mut pe, err) };
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    let mut sl_ptr: *mut c_void = ptr::null_mut();
                    let rs = unsafe {
                        sift_pg_scan_parts_add(
                            p_ptr,
                            pd,
                            e.part_id,
                            pe.base_granule_idx,
                            ng,
                            &mut sl_ptr,
                            err,
                        )
                    };
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                }
            }
            if has_add
                && unsafe { sift_pg_gen_map_find((&raw const ahead).cast(), pd.part_gen, &mut at) }
            {
                let df = unsafe { &*diff_ptr };
                let mut i = at;
                while i != u32::MAX {
                    let ad = unsafe { *df.added.cast::<CScopeNewPart>().add(i as usize) };
                    let mut sl_ptr: *mut c_void = ptr::null_mut();
                    let rs = unsafe {
                        sift_pg_scan_parts_add(
                            p_ptr,
                            pd,
                            e.part_id,
                            abase[i as usize] as u32,
                            ad.ngranules,
                            &mut sl_ptr,
                            err,
                        )
                    };
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    unsafe { (*sl_ptr.cast::<CScopeSlot>()).phys_first = ad.phys_first };
                    i = anext[i as usize];
                }
            }
        }
        if !pts.is_null() {
            unsafe { sift_host_free(pts.cast()) };
        }
    }
    let p = unsafe { &mut *p_ptr.cast::<CScopeParts>() };
    if p.n > 1 {
        let sl = unsafe { slice::from_raw_parts_mut(p.s, p.n as usize) };
        sl.sort_by_key(|s| s.base);
    }
    if zp > 0 {
        let rs =
            unsafe { sift_f2b_hook_v3_attach_lazy_run(p_ptr, old_ptr, mr_ptr, md, lr, scap, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        md = ptr::null_mut();
    }
    #[cfg(feature = "testing")]
    unsafe {
        sift_pg_debug1(c"scope refresh parts complete".as_ptr());
    }
    unsafe {
        if has_add {
            if !ahead.gen_arr.is_null() {
                sift_host_free(ahead.gen_arr.cast());
            }
            if !ahead.val_arr.is_null() {
                sift_host_free(ahead.val_arr.cast());
            }
        }
        if !md.is_null() {
            sift_host_free(md.cast());
        }
        if iv3 {
            sift_f2b_hook_v3_runs_free((&raw mut v3i).cast());
        }
        *out_ptr = p_ptr;
    }
    SiftStatus::Ok
}
