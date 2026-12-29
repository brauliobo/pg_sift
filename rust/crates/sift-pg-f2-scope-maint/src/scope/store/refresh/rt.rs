use crate::f2::consts::SIFT_SMETA_L2_ONLY;
use crate::f2::cube::abi::{
    SiftScopeAbsorbedC, SiftScopeMetaC, SiftScopePartMapEntryC, sift_f2a_scope_part_at,
};
use crate::f2::cube::absorbed::sift_rs_f2a_scope_absorbed_read;
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::cube::pool::sift_scpool_attach_budget;
use crate::f2::scope::common::{SIFT_SCOPE_FRESH, SIFT_SCOPE_URGENT, SIFT_SMETA_OPEN_LAZY_TOPK};
use crate::scope::store::absorb_rt::{
    sift_f2b_hook_absorbable_rows, sift_f2s_diff_parts, sift_pg_f2_store_open, sift_pg_horizon_u64,
    sift_pg_manifest_read_parts, sift_pg_snap_unregister,
};
use crate::scope::store::cfg::rt::{sift_f2b_hook_cfg_nscopes, sift_f2b_hook_cfg_supported};
use crate::scope::store::cow::ext_rt::sift_f2b_hook_cow_obj_init;
use crate::scope::store::dims::lin_rt::sift_pg_gen_map_find;
use crate::scope::store::impact_slice::{
    InputSliceAccC, sift_rs_f2b_input_slice_accum, sift_rs_f2b_input_slice_take,
};
pub(crate) use crate::scope::store::pg::{
    sift_pg_maint_request_scope, sift_pg_manifest_read_range, sift_pg_pair_edits_count,
    sift_pg_register_latest_snap, sift_pg_scope_object_open,
};
#[cfg(feature = "testing")]
use crate::scope::store::pg_leaf::sift_pg_debug1;
use crate::scope::store::pg_leaf::{
    create_temp_mcxt, enter_temp_mcxt, sift_host_current_mcxt, sift_host_pg_mcxt_delete,
    sift_pg_mcxt_switch, sift_pg_part_open_desc,
};
use crate::scope::store::refresh::budget::{CSiftF2PartDiff, sift_f2s_due};
use crate::scope::store::refresh::parts::{sift_f2s_v3_plan_diff_free, sift_rs_f2b_v3_plan_diff};
use crate::scope::store::scan_rt::sift_f2b_hook_capture_run;
use crate::scope::store::spill_handoff::CSiftScopePoolBudget;
use crate::scope::store::types::{
    CGenMap, CManifestRead, CScopeCursor, CScopeInput, CScopeInputPart, CScopeObjectOutput,
    sift_pg_bridge_coverage, sift_pg_buffile_close, sift_pg_buffile_read_exact,
    sift_pg_buffile_write, sift_pg_fileset_create_parts, sift_pg_fileset_export_close,
    sift_pg_fileset_open_parts_rd, sift_pg_gen_map_init, sift_pg_gen_map_put,
    sift_pg_horizon_vac_begin, sift_pg_horizon_vac_end, sift_pg_mem_budget_maint, sift_pg_meta_map,
};
use crate::scope::store::{Phase, SIFT_PAGE_PAYLOAD};
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::opt_slice;
/// Exact C ABI mirror of `SiftScopeBuildSpec` budget fields (offsets 2192..2216).
#[repr(C)]
pub(crate) struct BuildSpecBudgetPrefix {
    _pad: [u8; 2192],
    mem_budget: u64,
    pool_limit: u64,
    pool_budget: *mut CSiftScopePoolBudget,
}
use crate::f2::scope::store::common::CScopeNewPart;
use crate::f2::scope::store::v3_rt::CV3DiffPlan;
const _: () = {
    assert!(size_of::<CV3DiffPlan>() == 64);
    assert!(size_of::<CScopeNewPart>() == 32);
};
pub(crate) use crate::scope::store::pg::sift_pg_temp_file_limit as sift_f2b_hook_temp_file_limit;
pub(crate) fn sift_f2b_hook_budget_member_cap_env(out: &mut u64) {
    *out = sift_pg_mem_budget_maint(1, 64);
}
pub(crate) use crate::scope::store::pg::sift_pg_limit_or_refresh_members as sift_f2b_hook_budget_limit_or_members;
pub(crate) fn sift_f2b_hook_budget_pair_cap_base() -> u64 {
    sift_pg_mem_budget_maint(1, 32)
}
pub(crate) unsafe fn sift_f2b_hook_budget_attach(
    obj_ptr: *mut CScopeObjectOutput,
    pl: u64,
    pb: *mut CSiftScopePoolBudget,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_f2b_hook_cow_obj_init(obj_ptr.cast(), pl) }?;
    let obj = unsafe { &mut *obj_ptr.cast::<CScopeObjectOutput>() };
    unsafe { sift_scpool_attach_budget(&mut obj.pool, pb.cast()) };
    Ok(())
}
pub(crate) unsafe fn sift_f2b_hook_budget_bind_spec(
    spec_ptr: *mut BuildSpecBudgetPrefix,
    work: u64,
    pb: *mut CSiftScopePoolBudget,
    pl: u64,
    _tb: u64,
    _res: u64,
) {
    unsafe {
        let spec = &mut *spec_ptr;
        spec.mem_budget = work;
        spec.pool_budget = pb;
        spec.pool_limit = pl;
        #[cfg(feature = "testing")]
        sift_pg_debug1(c"scope refresh budget bound".as_ptr());
    }
}
pub(crate) fn sift_f2b_hook_budget_log_slice(
    _take: u32,
    _total: u32,
    _bytes: u64,
    _cap: u64,
    _is_build: bool,
) {
    #[cfg(feature = "testing")]
    unsafe {
        sift_pg_debug1(c"scope quantum slice".as_ptr())
    };
}
unsafe fn read_input_part(
    inp: &CScopeInput,
    file: &mut *mut sift_abi::HostBufFile,
    i: u32,
    err: &mut SiftErrBuf,
) -> Result<CScopeInputPart, SiftStatus> {
    unsafe {
        if inp.nparts <= inp.local.len() as u32 {
            return Ok(inp.local[i as usize]);
        }
        if file.is_null() {
            let cur = sift_host_current_mcxt();
            crate::check_status(crate::status_of(
                err,
                sift_pg_fileset_open_parts_rd(cur, inp.files.as_ptr().cast_mut().cast(), file),
            ))?;
        }
        let mut part: CScopeInputPart = core::mem::zeroed();
        crate::check_status(crate::status_of(
            err,
            sift_pg_buffile_read_exact(
                *file,
                (&raw mut part).cast(),
                size_of::<CScopeInputPart>() as u64,
            ),
        ))?;
        Ok(part)
    }
}
pub(crate) unsafe fn sift_f2b_hook_input_slice_budget_run(
    rel: *mut HostRel,
    full: *const CScopeInput,
    mr: *const CManifestRead,
    cap: u64,
    partial_out: &mut bool,
    total_out: &mut u32,
    out_ptr: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut src = full.cast::<CScopeInput>();
        if src.is_null() && !mr.is_null() && (*mr.cast::<CManifestRead>()).n > 0 {
            let cx = match create_temp_mcxt(c"sift scope slice capture".as_ptr(), err) {
                Ok(v) => v,
                Err(st) => return st,
            };
            let mut tmp: CScopeCursor = core::mem::zeroed();
            tmp.rel = rel;
            tmp.cx = cx;
            let rs = crate::status_of(err, sift_f2b_hook_capture_run(&raw mut tmp, mr.cast(), 0));
            let _ = sift_host_pg_mcxt_delete(cx, err);
            sift_pg_base::try_status!(rs);
            src = tmp.input;
        }
        if src.is_null() {
            return SiftStatus::Ok;
        }
        let sref = &*src;
        *total_out = sref.nparts;
        if sref.nparts <= 1 {
            return SiftStatus::Ok;
        }
        let mut inf = ptr::null_mut();
        let mut nbs = Vec::with_capacity(sref.nparts as usize);
        for i in 0..sref.nparts {
            let p = match read_input_part(sref, &mut inf, i, err) {
                Ok(v) => v,
                Err(st) => {
                    let _ = crate::status_of(err, sift_pg_buffile_close(&mut inf, true));
                    return st;
                }
            };
            nbs.push(p.d.nbytes);
        }
        crate::try_status!(crate::status_of(
            err,
            sift_pg_buffile_close(&mut inf, false)
        ));
        let mut bytes = 0u64;
        let take = sift_rs_f2b_input_slice_take(
            opt_slice(nbs.as_ptr(), sref.nparts as usize),
            BLCKSZ as u64,
            cap,
            &mut bytes,
        );
        if take >= sref.nparts {
            return SiftStatus::Ok;
        }
        let out_raw =
            crate::f2::scope::store::common::host_alloc_cur(size_of::<CScopeInput>(), true, err);
        if out_raw.is_null() {
            return SiftStatus::ErrOom;
        }
        let out = &mut *out_raw.cast::<CScopeInput>();
        let mut acc = InputSliceAccC::default();
        let mut outf = ptr::null_mut();
        out.has_l0 = sref.has_l0;
        out.frontier = src;
        for i in 0..take {
            let mut pt = match read_input_part(sref, &mut inf, i, err) {
                Ok(v) => v,
                Err(st) => {
                    let _ = crate::status_of(err, sift_pg_buffile_close(&mut inf, true));
                    let _ = crate::status_of(err, sift_pg_buffile_close(&mut outf, true));
                    return st;
                }
            };
            pt.base = sift_rs_f2b_input_slice_accum(
                &mut acc,
                pt.d.part_gen,
                pt.d.nrows,
                pt.d.nbytes,
                pt.d.ngranules,
                pt.part_id,
                SIFT_PAGE_PAYLOAD as u64,
            );
            if (out.nparts as usize) < out.local.len() {
                out.local[out.nparts as usize] = pt;
                out.nparts += 1;
            } else {
                if outf.is_null() {
                    let rs = crate::status_of(
                        err,
                        sift_pg_fileset_create_parts(out.files.as_mut_ptr().cast(), &mut outf),
                    );
                    if rs != SiftStatus::Ok {
                        let _ = crate::status_of(err, sift_pg_buffile_close(&mut inf, true));
                        return rs;
                    }
                    let rs = crate::status_of(
                        err,
                        sift_pg_buffile_write(
                            outf,
                            out.local.as_ptr().cast(),
                            size_of::<[CScopeInputPart; 12]>() as u64,
                        ),
                    );
                    if rs != SiftStatus::Ok {
                        let _ = crate::status_of(err, sift_pg_buffile_close(&mut inf, true));
                        let _ = crate::status_of(err, sift_pg_buffile_close(&mut outf, true));
                        return rs;
                    }
                    ptr::write_bytes(out.local.as_mut_ptr(), 0, out.local.len());
                }
                let rs = crate::status_of(
                    err,
                    sift_pg_buffile_write(
                        outf,
                        (&raw const pt).cast(),
                        size_of::<CScopeInputPart>() as u64,
                    ),
                );
                if rs != SiftStatus::Ok {
                    let _ = crate::status_of(err, sift_pg_buffile_close(&mut inf, true));
                    let _ = crate::status_of(err, sift_pg_buffile_close(&mut outf, true));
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
        crate::try_status!(crate::status_of(
            err,
            sift_pg_buffile_close(&mut inf, false)
        ));
        crate::try_status!(crate::status_of(
            err,
            sift_pg_fileset_export_close(&mut outf)
        ));
        *partial_out = true;
        sift_f2b_hook_budget_log_slice(take, sref.nparts, bytes, cap, true);
        *out_ptr = out_raw.cast();
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_request_refresh_run(
    rel: *mut HostRel,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut store = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            sift_pg_f2_store_open(rel, &mut store)
        ));
        let nscope = sift_f2b_hook_cfg_nscopes(store);
        *ok_out = true;
        if nscope <= 0 {
            return SiftStatus::Ok;
        }
        let (cx, old) = match enter_temp_mcxt(c"sift scope refresh due".as_ptr(), err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut snap = ptr::null_mut();
        let rs = crate::status_of(err, sift_pg_register_latest_snap(&mut snap));
        if rs != SiftStatus::Ok {
            let _ = sift_pg_mcxt_switch(old.cast());
            let _ = sift_host_pg_mcxt_delete(cx.cast(), err);
            return rs;
        }
        let rs = crate::status_of(err, sift_pg_horizon_vac_begin(rel));
        if rs != SiftStatus::Ok {
            if !snap.is_null() {
                sift_pg_snap_unregister(snap);
            }
            let _ = sift_pg_mcxt_switch(old.cast());
            let _ = sift_host_pg_mcxt_delete(cx.cast(), err);
            return rs;
        }
        let mut due = SIFT_SCOPE_FRESH;
        let mut mr: CManifestRead = core::mem::zeroed();
        let mut status = crate::status_of(err, sift_pg_manifest_read_range(rel, &mut mr));
        if status == SiftStatus::Ok {
            for s in 0..nscope {
                if due == SIFT_SCOPE_URGENT {
                    break;
                }
                if !sift_f2b_hook_cfg_supported(rel.cast(), store, s) {
                    continue;
                }
                let mut m: SiftScopeMetaC = core::mem::zeroed();
                let mut opened = false;
                status = crate::status_of(
                    err,
                    sift_pg_scope_object_open(
                        rel,
                        s,
                        (&raw mut m).cast(),
                        SIFT_SMETA_OPEN_LAZY_TOPK,
                        &mut opened,
                    ),
                );
                if status != SiftStatus::Ok {
                    break;
                }
                if !opened {
                    due = SIFT_SCOPE_URGENT;
                    continue;
                }
                let mut d = CSiftF2PartDiff::default();
                sift_f2s_diff_parts(rel, (&raw const m), (&raw const mr).cast(), &mut d);
                let mut pedits = 0u32;
                if !snap.is_null() {
                    status = crate::status_of(
                        err,
                        sift_pg_pair_edits_count(rel, s, (&raw const m).cast(), snap, &mut pedits),
                    );
                }
                let close_st = crate::status_of(err, sift_rs_f2a_scope_meta_close(&mut m));
                if status != SiftStatus::Ok {
                    break;
                }
                if close_st != SiftStatus::Ok {
                    status = close_st;
                    break;
                }
                due = due.max(sift_f2s_due(&d, pedits));
            }
        }
        if !snap.is_null() {
            sift_pg_snap_unregister(snap);
        }
        sift_pg_horizon_vac_end(rel);
        let _ = sift_pg_mcxt_switch(old.cast());
        let _ = sift_host_pg_mcxt_delete(cx.cast(), err);
        sift_pg_base::try_status!(status);
        if due != SIFT_SCOPE_FRESH {
            return crate::status_of(
                err,
                sift_pg_maint_request_scope(rel, due == SIFT_SCOPE_URGENT, ok_out),
            );
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_part_shape_run(
    rel: *mut HostRel,
    d_ptr: *const CSiftPartDesc,
    part_id: u32,
    ng: *mut u32,
    nr: *mut u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let d = unsafe { &*d_ptr.cast::<CSiftPartDesc>() };
        unsafe {
            *ng = d.ngranules;
            *nr = d.nrows;
        }
        if d.ngranules == 0 && d.nrows != 0 {
            let (sc, old) = match unsafe { enter_temp_mcxt(c"sift scope part shape".as_ptr(), err) }
            {
                Ok(v) => v,
                Err(st) => return st,
            };
            let mut pt = ptr::null_mut();
            let rs = unsafe {
                crate::status_of(
                    err,
                    sift_pg_part_open_desc(rel, d_ptr.cast(), part_id, &mut pt),
                )
            };
            if rs == SiftStatus::Ok {
                let p = unsafe { &*pt };
                unsafe {
                    *ng = p.hdr.ngranules;
                    *nr = p.hdr.nrows;
                }
            }
            let _ = unsafe { sift_pg_mcxt_switch(old.cast()) };
            let _ = unsafe { sift_host_pg_mcxt_delete(sc.cast(), err) };
            return rs;
        }
        SiftStatus::Ok
    })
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
    rel: *mut HostRel,
    old_ptr: *const crate::cube::abi::SiftScopeMetaC,
    mr_ptr: *const CManifestRead,
    allow_v3_skip: bool,
    d_ptr: *mut CSiftF2PartDiff,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (old, mr, d) = (&*old_ptr, &*mr_ptr.cast::<CManifestRead>(), &mut *d_ptr);
        let mut v3p: CV3DiffPlan = core::mem::zeroed();
        let mut v3f = false;
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2b_v3_plan_diff(
                &*old_ptr,
                &*mr_ptr.cast::<CManifestRead>(),
                allow_v3_skip,
                &raw mut v3p,
                d_ptr,
                &mut v3f
            )
        ));
        let nman = if v3f {
            v3p.dirty_nman
        } else {
            (0..mr.n.max(0) as usize)
                .map(|k| (*mr.entries.add(k)).nparts)
                .sum()
        };
        let nold = if v3f { v3p.nruns } else { old.hdr.nparts };
        let mut seen = vec![false; (nold as usize).max(1)];
        let [mut named, mut live, mut covered] = [CGenMap {
            gen_arr: ptr::null_mut(),
            val_arr: ptr::null_mut(),
            mask: 0,
            _pad: 0,
        }; 3];
        let mut added_rows = vec![0u64; (nman as usize).max(1)];
        let mut bu_rows = 0u64;
        let av_on = (old.hdr.flags & SIFT_SMETA_L2_ONLY) == 0;
        let mut av_rows = SiftScopeAbsorbedC::default();
        let mut av_hz = 0u64;
        Phase::DiffPartsWithMode.visit();
        if av_on {
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scope_absorbed_read((&raw const old.absorbed), &mut av_rows)
            ));
            crate::try_status!(crate::status_of(err, sift_pg_horizon_u64(rel, &mut av_hz)));
        }
        if !v3f {
            crate::try_status!(crate::status_of(err, sift_pg_meta_map(old_ptr, &mut named)));
        }
        let np_map: *const CGenMap = if v3f {
            &raw const v3p.named
        } else {
            &raw const named
        };
        crate::try_status!(crate::status_of(
            err,
            sift_pg_gen_map_init(&mut live, nman.max(1))
        ));
        crate::try_status!(crate::status_of(
            err,
            sift_pg_gen_map_init(&mut covered, nman.max(1))
        ));
        d.retired =
            crate::f2::scope::store::common::host_alloc_cur((nold as usize).max(1) * 8, false, err)
                .cast();
        d.added = crate::f2::scope::store::common::host_alloc_cur(
            (nman as usize).max(1) * size_of::<CScopeNewPart>(),
            false,
            err,
        )
        .cast();
        d.added_bytes =
            crate::f2::scope::store::common::host_alloc_cur((nman as usize).max(1) * 8, false, err)
                .cast();
        d.absorbing =
            crate::f2::scope::store::common::host_alloc_cur((nman as usize).max(1) * 8, false, err)
                .cast();
        if d.retired.is_null()
            || d.added.is_null()
            || d.added_bytes.is_null()
            || d.absorbing.is_null()
        {
            return SiftStatus::ErrOom;
        }
        #[cfg(feature = "testing")]
        let mut dirty = 0;
        for k in 0..mr.n.max(0) as usize {
            if v3f && !*v3p.mr_dirty.add(k) {
                continue;
            }
            let e = &*mr.entries.add(k);
            let pid = e.part_id;
            let (mut parts, mut np) = (ptr::null_mut::<CSiftPartDesc>(), 0i32);
            crate::try_status!(crate::status_of(
                err,
                sift_pg_manifest_read_parts(rel, e, &mut parts, &mut np)
            ));
            Phase::DiffPartitionParts.visit();
            #[cfg(feature = "testing")]
            {
                dirty += 1;
            }
            for j in 0..np.max(0) as usize {
                let pd = &*parts.add(j);
                sift_pg_gen_map_put(&mut live, pd.part_gen, 0);
                let at_wm = (old.hdr.flags & SIFT_SMETA_L2_ONLY) == 0 || pd.level >= 2;
                if !at_wm {
                    d.unmerged_rows += pd.nrows.saturating_sub(pd.ndead);
                    continue;
                }
                let (mut ng, mut nr) = (0u32, 0u64);
                let rs = crate::status_of(
                    err,
                    sift_f2b_hook_part_shape_run(
                        rel,
                        core::ptr::from_ref(pd).cast(),
                        pid as u32,
                        &mut ng,
                        &mut nr,
                    ),
                );
                if rs != SiftStatus::Ok {
                    sift_pg_base::guard::free_opt(parts);
                    return rs;
                }
                if ng == 0 {
                    continue;
                }
                let mut at = 0u32;
                if !sift_pg_gen_map_find(np_map.cast(), pd.part_gen, &mut at) {
                    let idx = d.nadded as usize;
                    added_rows[idx] = nr;
                    *d.added_bytes.add(idx) = pd.nbytes;
                    *d.added.cast::<CScopeNewPart>().add(idx) = CScopeNewPart {
                        part_gen: pd.part_gen,
                        ngranules: ng,
                        _pad0: 0,
                        part_id: pid,
                        phys_first: 0,
                        _pad1: 0,
                    };
                    d.nadded += 1;
                    d.added_rows += nr;
                } else {
                    seen[at as usize] = true;
                    d.kept_rows += nr;
                    d.nkept += 1;
                    let ab_r = if av_on {
                        sift_f2b_hook_absorbable_rows(
                            &*(pd as *const CSiftPartDesc),
                            (&raw const av_rows).cast(),
                            av_hz,
                        )
                    } else {
                        0
                    };
                    d.absorbable_rows += ab_r;
                    if ab_r > 0
                        && (d.nabsorbing == 0
                            || *d.absorbing.add((d.nabsorbing - 1) as usize) != pid)
                    {
                        *d.absorbing.add(d.nabsorbing as usize) = pid;
                        d.nabsorbing += 1;
                    }
                }
            }
            sift_pg_base::guard::free_opt(parts);
        }
        for e in 0..nold {
            let gen_id = if v3f {
                (*v3p.runs.add(e as usize)).part_gen
            } else {
                let mut pe = SiftScopePartMapEntryC::default();
                crate::try_status!(crate::status_of(
                    err,
                    sift_f2a_scope_part_at(old_ptr, e, &mut pe)
                ));
                pe.part_gen
            };
            let mut at = 0u32;
            if gen_id != 0
                && !seen[e as usize]
                && !sift_pg_gen_map_find((&raw const live).cast(), gen_id, &mut at)
            {
                *d.retired.add(d.nretired as usize) = gen_id;
                d.nretired += 1;
            }
        }
        d.nretired = sort_dedup_u64_in_place(d.retired, d.nretired);
        d.nabsorbing = sort_dedup_u64_in_place(d.absorbing, d.nabsorbing);
        if d.nretired > 0 {
            let mut cov_ok = false;
            crate::try_status!(crate::status_of(
                err,
                sift_pg_bridge_coverage(
                    rel.cast(),
                    d.retired,
                    d.nretired,
                    &live,
                    np_map,
                    &mut covered,
                    &mut bu_rows,
                    &mut cov_ok
                )
            ));
            if cov_ok {
                d.nbridged = d.nretired;
                for i in 0..(d.nadded as usize) {
                    let g = (*d.added.cast::<CScopeNewPart>().add(i)).part_gen;
                    let mut at = 0u32;
                    if sift_pg_gen_map_find((&raw const covered).cast(), g, &mut at) {
                        d.bridged_rows += added_rows[i];
                    }
                }
                d.bridged_rows -= d.bridged_rows.min(bu_rows);
            }
        }
        #[cfg(feature = "testing")]
        crate::scope::store::pg_leaf::debug1_str(&format!(
            "scope diff parts: partitions={} dirty={dirty} skipped={} descriptors={nman} runs={nold}",
            mr.n,
            mr.n - dirty
        ));
        if v3f {
            sift_f2s_v3_plan_diff_free((&raw mut v3p).cast());
        }
        SiftStatus::Ok
    })
}
