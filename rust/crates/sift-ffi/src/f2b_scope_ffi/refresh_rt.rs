//! Pure-Rust refresh budget, input slicing, request_refresh, part_shape, and
//! diff_parts runtime orchestration (replaces part 1 of
//! `src/host_pg/f2_scope_pg_refresh.c`).

pub(crate) use super::pg_host::{
    sift_pg_limit_or_refresh_members, sift_pg_maint_request_scope, sift_pg_manifest_read_range,
    sift_pg_pair_edits_count, sift_pg_register_latest_snap, sift_pg_scope_object_open,
    sift_pg_temp_file_limit,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::pg::BLCKSZ;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2a_cube_ffi::abi::{
    SiftScopeAbsorbedC, SiftScopeMetaC, SiftScopePartMapEntryC, sift_f2a_scope_part_at,
};
use crate::f2a_cube_ffi::absorbed::sift_rs_f2a_scope_absorbed_read;
use crate::f2a_cube_ffi::object::sift_rs_f2a_scope_meta_close;
use crate::f2a_cube_ffi::pool::sift_scpool_attach_budget;
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;

use super::SIFT_PAGE_PAYLOAD;
use super::absorb_rt::{
    sift_f2b_hook_absorbable_rows, sift_f2s_diff_parts, sift_pg_f2_store_open, sift_pg_horizon_u64,
    sift_pg_manifest_read_parts, sift_pg_phase_visit_abs, sift_pg_snap_unregister,
};
use super::cfg_rt::{sift_f2b_hook_cfg_nscopes, sift_f2b_hook_cfg_supported};
use super::cow_ext_rt::sift_f2b_hook_cow_obj_init;
use super::dims_lin_rt::sift_pg_gen_map_find;
use super::impact_slice_ffi::{
    InputSliceAccC, sift_rs_f2b_input_slice_accum, sift_rs_f2b_input_slice_take,
};
use super::pg_leaf::{
    create_temp_mcxt, enter_temp_mcxt, sift_host_current_mcxt, sift_host_pg_mcxt_delete,
    sift_pg_debug1, sift_pg_mcxt_switch, sift_pg_part_open_desc,
};
use super::refresh_budget::{CSiftF2PartDiff, sift_f2s_due};
use super::refresh_parts_ffi::{sift_f2s_v3_plan_diff_free, sift_rs_f2b_v3_plan_diff};
use super::scan_rt::sift_f2b_hook_capture_run;
use super::spill_handoff::CSiftScopePoolBudget;
use super::store_structs::{
    CGenMap, CManifestRead, CScopeCursor, CScopeInput, CScopeInputPart, CScopeObjectOutput,
    CSiftPart, sift_pg_bridge_coverage, sift_pg_buffile_close, sift_pg_buffile_read_exact,
    sift_pg_buffile_write, sift_pg_fileset_create_parts, sift_pg_fileset_export_close,
    sift_pg_fileset_open_parts_rd, sift_pg_gen_map_init, sift_pg_gen_map_put,
    sift_pg_horizon_vac_begin, sift_pg_horizon_vac_end, sift_pg_mem_budget_maint, sift_pg_meta_map,
};

const SIFT_SCOPE_FRESH: i32 = 0;
const SIFT_SCOPE_URGENT: i32 = 2;
const SIFT_SMETA_OPEN_LAZY_TOPK: u32 = 1;
const SIFT_SMETA_L2_ONLY: u32 = 1 << 22;

/// Exact C ABI mirror of `SiftScopeBuildSpec` budget fields (offsets 2192..2216).
#[repr(C)]
struct BuildSpecBudgetPrefix {
    _pad: [u8; 2192],
    mem_budget: u64,
    pool_limit: u64,
    pool_budget: *mut CSiftScopePoolBudget,
}

/// Exact C ABI mirror of `SiftV3DiffPlan` (64 bytes).
#[repr(C)]
struct CV3DiffPlan {
    mr_dirty: *mut bool,
    runs: *mut super::lineage_remap_ffi::CScopeGenerationRunV3,
    nruns: u32,
    _pad0: u32,
    named: CGenMap,
    dirty_parts: u32,
    skipped_parts: u32,
    dirty_nman: u32,
    _pad1: u32,
}

/// Exact C ABI mirror of `SiftScopeNewPart` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CScopeNewPart {
    part_gen: u64,
    ngranules: u32,
    _pad0: u32,
    part_id: u64,
    phys_first: u32,
    _pad1: u32,
}

const _: () = {
    assert!(size_of::<CV3DiffPlan>() == 64);
    assert!(size_of::<CScopeNewPart>() == 32);
};

pub(crate) unsafe fn sift_f2b_hook_temp_file_limit() -> i32 {
    unsafe { sift_pg_temp_file_limit() }
}

pub(crate) unsafe fn sift_f2b_hook_budget_member_cap_env(out: *mut u64) {
    unsafe { *out = sift_pg_mem_budget_maint(1, 64) };
}

pub(crate) unsafe fn sift_f2b_hook_budget_limit_or_members(val: u64) -> u64 {
    unsafe { sift_pg_limit_or_refresh_members(val) }
}

pub(crate) unsafe fn sift_f2b_hook_budget_pair_cap_base() -> u64 {
    unsafe { sift_pg_mem_budget_maint(1, 32) }
}

pub(crate) unsafe fn sift_f2b_hook_budget_attach(
    obj_ptr: *mut c_void,
    pl: u64,
    pb: *mut CSiftScopePoolBudget,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rs = unsafe { sift_f2b_hook_cow_obj_init(obj_ptr, pl, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let obj = unsafe { &mut *obj_ptr.cast::<CScopeObjectOutput>() };
    unsafe { sift_scpool_attach_budget(&mut obj.pool, pb.cast()) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_budget_bind_spec(
    spec_ptr: *mut c_void,
    work: u64,
    pb: *mut CSiftScopePoolBudget,
    pl: u64,
    _tb: u64,
    _res: u64,
) {
    let spec = unsafe { &mut *spec_ptr.cast::<BuildSpecBudgetPrefix>() };
    spec.mem_budget = work;
    spec.pool_budget = pb;
    spec.pool_limit = pl;
    #[cfg(feature = "testing")]
    unsafe {
        sift_pg_debug1(c"scope refresh budget bound".as_ptr());
    }
}

pub(crate) unsafe fn sift_f2b_hook_budget_log_slice(
    _take: u32,
    _total: u32,
    _bytes: u64,
    _cap: u64,
    _is_build: bool,
) {
    #[cfg(feature = "testing")]
    unsafe {
        sift_pg_debug1(c"scope quantum slice".as_ptr());
    }
}

unsafe fn read_input_part(
    inp: &CScopeInput,
    file: &mut *mut c_void,
    i: u32,
    err: *mut SiftErrBuf,
) -> Result<CScopeInputPart, SiftStatus> {
    if inp.nparts <= inp.local.len() as u32 {
        return Ok(inp.local[i as usize]);
    }
    if file.is_null() {
        let cur = unsafe { sift_host_current_mcxt() };
        let rs = unsafe {
            sift_pg_fileset_open_parts_rd(
                cur.cast(),
                inp.files.as_ptr().cast_mut().cast(),
                file,
                err,
            )
        };
        if rs != SiftStatus::Ok {
            return Err(rs);
        }
    }
    let mut part: CScopeInputPart = unsafe { core::mem::zeroed() };
    let rs = unsafe {
        sift_pg_buffile_read_exact(
            *file,
            (&raw mut part).cast(),
            size_of::<CScopeInputPart>() as u64,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return Err(rs);
    }
    Ok(part)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_input_slice_budget_run(
    rel: *mut c_void,
    full: *const c_void,
    mr: *const c_void,
    cap: u64,
    partial_out: *mut bool,
    total_out: *mut u32,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut src = full.cast::<CScopeInput>();
    if src.is_null() && !mr.is_null() && unsafe { (*mr.cast::<CManifestRead>()).n } > 0 {
        let cx = match unsafe { create_temp_mcxt(c"sift scope slice capture".as_ptr(), err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut tmp: CScopeCursor = unsafe { core::mem::zeroed() };
        tmp.rel = rel;
        tmp.cx = cx;
        let rs = unsafe { sift_f2b_hook_capture_run((&raw mut tmp).cast(), mr, 0, err) };
        let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast(), err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        src = tmp.input;
    }
    if src.is_null() {
        return SiftStatus::Ok;
    }
    let sref = unsafe { &*src };
    if !total_out.is_null() {
        unsafe { *total_out = sref.nparts };
    }
    if sref.nparts <= 1 {
        return SiftStatus::Ok;
    }
    let mut inf: *mut c_void = ptr::null_mut();
    let mut nbs = Vec::with_capacity(sref.nparts as usize);
    for i in 0..sref.nparts {
        let p = match unsafe { read_input_part(sref, &mut inf, i, err) } {
            Ok(v) => v,
            Err(st) => {
                let _ = unsafe { sift_pg_buffile_close(&mut inf, true, err) };
                return st;
            }
        };
        nbs.push(p.d.nbytes);
    }
    let rs = unsafe { sift_pg_buffile_close(&mut inf, false, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let mut bytes = 0u64;
    let take = unsafe {
        sift_rs_f2b_input_slice_take(nbs.as_ptr(), sref.nparts, BLCKSZ as u64, cap, &mut bytes)
    };
    if take >= sref.nparts {
        return SiftStatus::Ok;
    }
    let out_raw = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            size_of::<CScopeInput>(),
            0,
            true,
            err,
        )
    };
    if out_raw.is_null() {
        return SiftStatus::ErrOom;
    }
    let out = unsafe { &mut *out_raw.cast::<CScopeInput>() };
    let mut acc = InputSliceAccC::default();
    let mut outf: *mut c_void = ptr::null_mut();
    out.has_l0 = sref.has_l0;
    out.frontier = src;
    for i in 0..take {
        let mut pt = match unsafe { read_input_part(sref, &mut inf, i, err) } {
            Ok(v) => v,
            Err(st) => {
                let _ = unsafe { sift_pg_buffile_close(&mut inf, true, err) };
                let _ = unsafe { sift_pg_buffile_close(&mut outf, true, err) };
                return st;
            }
        };
        pt.base = unsafe {
            sift_rs_f2b_input_slice_accum(
                &mut acc,
                pt.d.part_gen,
                pt.d.nrows,
                pt.d.nbytes,
                pt.d.ngranules,
                pt.part_id,
                SIFT_PAGE_PAYLOAD as u64,
            )
        };
        if (out.nparts as usize) < out.local.len() {
            out.local[out.nparts as usize] = pt;
            out.nparts += 1;
        } else {
            if outf.is_null() {
                let rs = unsafe {
                    sift_pg_fileset_create_parts(out.files.as_mut_ptr().cast(), &mut outf, err)
                };
                if rs != SiftStatus::Ok {
                    let _ = unsafe { sift_pg_buffile_close(&mut inf, true, err) };
                    return rs;
                }
                let rs = unsafe {
                    sift_pg_buffile_write(
                        outf,
                        out.local.as_ptr().cast(),
                        size_of::<[CScopeInputPart; 12]>() as u64,
                        err,
                    )
                };
                if rs != SiftStatus::Ok {
                    let _ = unsafe { sift_pg_buffile_close(&mut inf, true, err) };
                    let _ = unsafe { sift_pg_buffile_close(&mut outf, true, err) };
                    return rs;
                }
                unsafe { ptr::write_bytes(out.local.as_mut_ptr(), 0, out.local.len()) };
            }
            let rs = unsafe {
                sift_pg_buffile_write(
                    outf,
                    (&raw const pt).cast(),
                    size_of::<CScopeInputPart>() as u64,
                    err,
                )
            };
            if rs != SiftStatus::Ok {
                let _ = unsafe { sift_pg_buffile_close(&mut inf, true, err) };
                let _ = unsafe { sift_pg_buffile_close(&mut outf, true, err) };
                return rs;
            }
            out.nparts += 1;
        }
    }
    out.rows = acc.rows;
    out.pages = acc.pages;
    out.max_gen = acc.max_gen;
    out.granules = acc.granules;
    out.first_part_id = acc.first_part_id;
    out.last_part_id = acc.last_part_id;
    out.ndistinct_parts = acc.ndistinct_parts;
    out.multi_part_ids = acc.multi_part_ids;
    let rs = unsafe { sift_pg_buffile_close(&mut inf, false, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let rs = unsafe { sift_pg_fileset_export_close(&mut outf, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    unsafe {
        *partial_out = true;
        sift_f2b_hook_budget_log_slice(take, sref.nparts, bytes, cap, true);
        *out_ptr = out_raw;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_request_refresh_run(
    rel: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut store: *mut c_void = ptr::null_mut();
    let rs = unsafe { sift_pg_f2_store_open(rel, &mut store, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let nscope = unsafe { sift_f2b_hook_cfg_nscopes(store) };
    unsafe { *ok_out = true };
    if nscope <= 0 {
        return SiftStatus::Ok;
    }
    let (cx, old) = match unsafe { enter_temp_mcxt(c"sift scope refresh due".as_ptr(), err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut snap: *mut c_void = ptr::null_mut();
    let rs = unsafe { sift_pg_register_latest_snap(&mut snap, err) };
    if rs != SiftStatus::Ok {
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast(), err) };
        return rs;
    }
    let rs = unsafe { sift_pg_horizon_vac_begin(rel, err) };
    if rs != SiftStatus::Ok {
        if !snap.is_null() {
            unsafe { sift_pg_snap_unregister(snap) };
        }
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast(), err) };
        return rs;
    }
    let mut due = SIFT_SCOPE_FRESH;
    let mut mr: CManifestRead = unsafe { core::mem::zeroed() };
    let mut status = unsafe { sift_pg_manifest_read_range(rel, &mut mr, err) };
    if status == SiftStatus::Ok {
        for s in 0..nscope {
            if due == SIFT_SCOPE_URGENT {
                break;
            }
            if !unsafe { sift_f2b_hook_cfg_supported(rel, store, s) } {
                continue;
            }
            let mut m: SiftScopeMetaC = unsafe { core::mem::zeroed() };
            let mut opened = false;
            status = unsafe {
                sift_pg_scope_object_open(
                    rel,
                    s,
                    (&raw mut m).cast(),
                    SIFT_SMETA_OPEN_LAZY_TOPK,
                    &mut opened,
                    err,
                )
            };
            if status != SiftStatus::Ok {
                break;
            }
            if !opened {
                due = SIFT_SCOPE_URGENT;
                continue;
            }
            let mut d: CSiftF2PartDiff = unsafe { core::mem::zeroed() };
            unsafe {
                sift_f2s_diff_parts(rel, (&raw const m).cast(), (&raw const mr).cast(), &mut d)
            };
            let mut pedits = 0u32;
            if !snap.is_null() {
                status = unsafe {
                    sift_pg_pair_edits_count(rel, s, (&raw const m).cast(), snap, &mut pedits, err)
                };
            }
            let close_st = unsafe { sift_rs_f2a_scope_meta_close(&mut m, err) };
            if status != SiftStatus::Ok {
                break;
            }
            if close_st != SiftStatus::Ok {
                status = close_st;
                break;
            }
            due = due.max(unsafe { sift_f2s_due(&d, pedits) });
        }
    }
    if !snap.is_null() {
        unsafe { sift_pg_snap_unregister(snap) };
    }
    unsafe { sift_pg_horizon_vac_end(rel) };
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast(), err) };
    if status != SiftStatus::Ok {
        return status;
    }
    if due != SIFT_SCOPE_FRESH {
        return unsafe { sift_pg_maint_request_scope(rel, due == SIFT_SCOPE_URGENT, ok_out, err) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_part_shape_run(
    rel: *mut c_void,
    d_ptr: *const c_void,
    part_id: u32,
    ng: *mut u32,
    nr: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let d = unsafe { &*d_ptr.cast::<CSiftPartDesc>() };
    unsafe {
        *ng = d.ngranules;
        *nr = d.nrows;
    }
    if d.ngranules == 0 && d.nrows != 0 {
        let (sc, old) = match unsafe { enter_temp_mcxt(c"sift scope part shape".as_ptr(), err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut pt: *mut c_void = ptr::null_mut();
        let rs = unsafe { sift_pg_part_open_desc(rel, d_ptr, part_id, &mut pt, err) };
        if rs == SiftStatus::Ok {
            let p = unsafe { &*pt.cast::<CSiftPart>() };
            unsafe {
                *ng = p.hdr.ngranules;
                *nr = p.hdr.nrows;
            }
        }
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        let _ = unsafe { sift_host_pg_mcxt_delete(sc.cast(), err) };
        return rs;
    }
    SiftStatus::Ok
}

fn sort_dedup_u64_in_place(ptr: *mut u64, n: u32) -> u32 {
    if n <= 1 || ptr.is_null() {
        return n;
    }
    let sl = unsafe { slice::from_raw_parts_mut(ptr, n as usize) };
    sl.sort_unstable();
    let mut w = 0usize;
    for r in 0..sl.len() {
        if w == 0 || sl[r] != sl[w - 1] {
            sl[w] = sl[r];
            w += 1;
        }
    }
    w as u32
}

pub(crate) unsafe fn sift_f2b_hook_diff_parts_run(
    rel: *mut c_void,
    old_ptr: *const c_void,
    mr_ptr: *const c_void,
    allow_v3_skip: bool,
    d_ptr: *mut CSiftF2PartDiff,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = unsafe { &*old_ptr.cast::<SiftScopeMetaC>() };
    let mr = unsafe { &*mr_ptr.cast::<CManifestRead>() };
    let d = unsafe { &mut *d_ptr };
    let mut v3p: CV3DiffPlan = unsafe { core::mem::zeroed() };
    let mut v3f = false;
    let rs = unsafe {
        sift_rs_f2b_v3_plan_diff(
            old_ptr,
            mr_ptr,
            allow_v3_skip,
            (&raw mut v3p).cast(),
            d_ptr,
            &mut v3f,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let nman = if v3f {
        v3p.dirty_nman
    } else {
        (0..mr.n.max(0) as usize)
            .map(|k| unsafe { (*mr.entries.add(k)).nparts })
            .sum()
    };
    let nold = if v3f { v3p.nruns } else { old.hdr.nparts };
    let mut seen = vec![false; (nold as usize).max(1)];
    let mut named = CGenMap {
        gen_arr: ptr::null_mut(),
        val_arr: ptr::null_mut(),
        mask: 0,
        _pad: 0,
    };
    let mut live = CGenMap {
        gen_arr: ptr::null_mut(),
        val_arr: ptr::null_mut(),
        mask: 0,
        _pad: 0,
    };
    let mut covered = CGenMap {
        gen_arr: ptr::null_mut(),
        val_arr: ptr::null_mut(),
        mask: 0,
        _pad: 0,
    };
    let mut added_rows = vec![0u64; (nman as usize).max(1)];
    let mut bu_rows = 0u64;
    let av_on = (old.hdr.flags & SIFT_SMETA_L2_ONLY) == 0;
    let mut av_rows: SiftScopeAbsorbedC = unsafe { core::mem::zeroed() };
    let mut av_hz = 0u64;
    unsafe { sift_pg_phase_visit_abs(18) };
    if av_on {
        let rs = unsafe {
            sift_rs_f2a_scope_absorbed_read((&raw const old.absorbed).cast(), &mut av_rows, err)
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let rs = unsafe { sift_pg_horizon_u64(rel, &mut av_hz, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
    }
    if !v3f {
        let rs = unsafe { sift_pg_meta_map(old_ptr, &mut named, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
    }
    let np_map: *const CGenMap = if v3f {
        &raw const v3p.named
    } else {
        &raw const named
    };
    let rs = unsafe { sift_pg_gen_map_init(&mut live, nman.max(1), err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let rs = unsafe { sift_pg_gen_map_init(&mut covered, nman.max(1), err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    d.retired = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (nold as usize).max(1) * 8,
            0,
            false,
            err,
        )
    }
    .cast();
    d.added = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (nman as usize).max(1) * size_of::<CScopeNewPart>(),
            0,
            false,
            err,
        )
    }
    .cast();
    d.added_bytes = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (nman as usize).max(1) * 8,
            0,
            false,
            err,
        )
    }
    .cast();
    d.absorbing = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            (nman as usize).max(1) * 8,
            0,
            false,
            err,
        )
    }
    .cast();
    if d.retired.is_null() || d.added.is_null() || d.added_bytes.is_null() || d.absorbing.is_null()
    {
        return SiftStatus::ErrOom;
    }
    for k in 0..mr.n.max(0) as usize {
        if v3f && !unsafe { *v3p.mr_dirty.add(k) } {
            continue;
        }
        let e = unsafe { &*mr.entries.add(k) };
        let pid = e.part_id;
        let (mut parts, mut np) = (ptr::null_mut::<CSiftPartDesc>(), 0i32);
        let rs = unsafe { sift_pg_manifest_read_parts(rel, e, &mut parts, &mut np, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        unsafe { sift_pg_phase_visit_abs(19) };
        for j in 0..np.max(0) as usize {
            let pd = unsafe { &*parts.add(j) };
            unsafe { sift_pg_gen_map_put(&mut live, pd.part_gen, 0) };
            let at_wm = (old.hdr.flags & SIFT_SMETA_L2_ONLY) == 0 || pd.level >= 2;
            if !at_wm {
                d.unmerged_rows += pd.nrows.saturating_sub(pd.ndead);
                continue;
            }
            let (mut ng, mut nr) = (0u32, 0u64);
            let rs = unsafe {
                sift_f2b_hook_part_shape_run(
                    rel,
                    (pd as *const CSiftPartDesc).cast(),
                    pid as u32,
                    &mut ng,
                    &mut nr,
                    err,
                )
            };
            if rs != SiftStatus::Ok {
                if !parts.is_null() {
                    unsafe { sift_host_free(parts.cast()) };
                }
                return rs;
            }
            if ng == 0 {
                continue;
            }
            let mut at = 0u32;
            if !unsafe { sift_pg_gen_map_find(np_map.cast(), pd.part_gen, &mut at) } {
                let idx = d.nadded as usize;
                added_rows[idx] = nr;
                unsafe {
                    *d.added_bytes.add(idx) = pd.nbytes;
                    *d.added.cast::<CScopeNewPart>().add(idx) = CScopeNewPart {
                        part_gen: pd.part_gen,
                        ngranules: ng,
                        _pad0: 0,
                        part_id: pid,
                        phys_first: 0,
                        _pad1: 0,
                    };
                }
                d.nadded += 1;
                d.added_rows += nr;
            } else {
                seen[at as usize] = true;
                d.kept_rows += nr;
                d.nkept += 1;
                let ab_r = if av_on {
                    unsafe {
                        sift_f2b_hook_absorbable_rows(
                            (pd as *const CSiftPartDesc).cast(),
                            (&raw const av_rows).cast(),
                            av_hz,
                        )
                    }
                } else {
                    0
                };
                d.absorbable_rows += ab_r;
                if ab_r > 0
                    && (d.nabsorbing == 0
                        || unsafe { *d.absorbing.add((d.nabsorbing - 1) as usize) } != pid)
                {
                    unsafe { *d.absorbing.add(d.nabsorbing as usize) = pid };
                    d.nabsorbing += 1;
                }
            }
        }
        if !parts.is_null() {
            unsafe { sift_host_free(parts.cast()) };
        }
    }
    for e in 0..nold {
        let gen_id = if v3f {
            unsafe { (*v3p.runs.add(e as usize)).part_gen }
        } else {
            let mut pe: SiftScopePartMapEntryC = unsafe { core::mem::zeroed() };
            let rs = unsafe { sift_f2a_scope_part_at(old_ptr, e, &mut pe, err) };
            if rs != SiftStatus::Ok {
                return rs;
            }
            pe.part_gen
        };
        let mut at = 0u32;
        if gen_id != 0
            && !seen[e as usize]
            && !unsafe { sift_pg_gen_map_find((&raw const live).cast(), gen_id, &mut at) }
        {
            unsafe { *d.retired.add(d.nretired as usize) = gen_id };
            d.nretired += 1;
        }
    }
    d.nretired = sort_dedup_u64_in_place(d.retired, d.nretired);
    d.nabsorbing = sort_dedup_u64_in_place(d.absorbing, d.nabsorbing);
    if d.nretired > 0 {
        let mut cov_ok = false;
        let rs = unsafe {
            sift_pg_bridge_coverage(
                rel,
                d.retired,
                d.nretired,
                &live,
                np_map,
                &mut covered,
                &mut bu_rows,
                &mut cov_ok,
                err,
            )
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        if cov_ok {
            d.nbridged = d.nretired;
            for i in 0..(d.nadded as usize) {
                let g = unsafe { (*d.added.cast::<CScopeNewPart>().add(i)).part_gen };
                let mut at = 0u32;
                if unsafe { sift_pg_gen_map_find((&raw const covered).cast(), g, &mut at) } {
                    d.bridged_rows += added_rows[i];
                }
            }
            d.bridged_rows -= d.bridged_rows.min(bu_rows);
        }
    }
    #[cfg(feature = "testing")]
    unsafe {
        sift_pg_debug1(c"scope diff parts complete".as_ptr());
    }
    if v3f {
        unsafe { sift_f2s_v3_plan_diff_free((&raw mut v3p).cast()) };
    }
    SiftStatus::Ok
}
