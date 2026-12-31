use crate::f2::consts::SIFT_SMETA_L2_ONLY;
use crate::f2::cube::abi::{SiftScopeAbsorbedC, SiftScopeMetaC, SiftScopePartMapEntryC, sift_f2a_scope_part_at};
use crate::f2::cube::absorbed::sift_rs_f2a_scope_absorbed_read;
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::scope::common::SIFT_SMETA_OPEN_LAZY_TOPK;
use crate::f2::scope::store::common::CScopeNewPart;
use crate::f2::scope::store::v3_rt::{CV3DiffPlan, sift_f2b_hook_v3_plan_diff_free, sift_f2b_hook_v3_plan_diff_run};
use crate::scope::store::absorb_rt::{
    sift_f2b_hook_absorbable_rows, sift_f2s_diff_parts, sift_pg_f2_store_open, sift_pg_horizon_u64,
    sift_pg_manifest_read_parts, sift_pg_snap_unregister,
};
use crate::scope::store::cfg::rt::{sift_f2b_hook_cfg_nscopes, sift_f2b_hook_cfg_supported};
use crate::scope::store::dims::lin_rt::sift_pg_gen_map_find;
use crate::scope::store::impact_slice::{InputSliceAccC, sift_rs_f2b_input_slice_accum, sift_rs_f2b_input_slice_take};
pub(crate) use crate::scope::store::pg::{
    sift_pg_maint_request_scope, sift_pg_manifest_read_range, sift_pg_pair_edits_count, sift_pg_register_latest_snap,
    sift_pg_scope_object_open,
};
#[cfg(feature = "testing")]
use crate::scope::store::pg_leaf::sift_pg_debug1;
use crate::scope::store::pg_leaf::{create_temp_mcxt, enter_temp_mcxt, sift_host_current_mcxt, sift_pg_part_open_desc};
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::scan_rt::sift_f2b_hook_capture_run;
use crate::scope::store::types::{
    CGenMap, CManifestRead, CScopeCursor, CScopeInput, CScopeInputPart, sift_pg_bridge_coverage, sift_pg_buffile_close,
    sift_pg_buffile_read_exact, sift_pg_buffile_write, sift_pg_fileset_create_parts, sift_pg_fileset_export_close,
    sift_pg_fileset_open_parts_rd, sift_pg_gen_map_init, sift_pg_gen_map_put, sift_pg_horizon_vac_begin,
    sift_pg_horizon_vac_end, sift_pg_meta_map,
};
use crate::scope::store::{Phase, SIFT_PAGE_PAYLOAD};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftStatus};
use sift_f2_scope_store::hooks_exec2::sort_dedup;
use sift_f2_scope_store::refresh::Tier;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
const _: () = {
    assert!(size_of::<CV3DiffPlan>() == 64);
    assert!(size_of::<CScopeNewPart>() == 32);
};
/// A file of input parts, closed on the error path when it goes out of scope.
struct PartsFile(*mut sift_abi::HostBufFile);
impl PartsFile {
    unsafe fn close(&mut self) -> Result<(), sift_host::SiftError> {
        unsafe { sift_pg_buffile_close(&mut self.0, false) }
    }
}
impl Drop for PartsFile {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = unsafe { sift_pg_buffile_close(&mut self.0, true) };
        }
    }
}
unsafe fn read_input_part(
    inp: &CScopeInput,
    file: &mut PartsFile,
    i: u32,
) -> Result<CScopeInputPart, sift_host::SiftError> {
    unsafe {
        if inp.nparts <= inp.local.len() as u32 {
            return Ok(inp.local[i as usize]);
        }
        if file.0.is_null() {
            let cur = sift_host_current_mcxt();
            sift_pg_fileset_open_parts_rd(cur, inp.files.as_ptr() as *mut _, &mut file.0)?;
        }
        let mut part: CScopeInputPart = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_pg_buffile_read_exact(file.0, (&raw mut part).cast(), size_of::<CScopeInputPart>() as u64)?;
        Ok(part)
    }
}
/// The leading parts of the input that fit in `cap` bytes, null when all of them do.
pub(crate) unsafe fn sift_f2b_hook_input_slice_budget_run(
    rel: *mut HostRel,
    full: *const CScopeInput,
    mr: *const CManifestRead,
    cap: u64,
    partial_out: &mut bool,
    total_out: &mut u32,
) -> Result<*mut CScopeInput, sift_host::SiftError> {
    unsafe {
        (*partial_out, *total_out) = (false, 0);
        if cap == 0 {
            return Ok(ptr::null_mut());
        }
        let mut src = full;
        if src.is_null() && !mr.is_null() && (*mr.cast::<CManifestRead>()).n > 0 {
            let cx = create_temp_mcxt(c"sift scope slice capture".as_ptr())?;
            let mut tmp: CScopeCursor = sift_pg_base::zero::FromZeros::new_zeroed();
            tmp.rel = rel;
            tmp.cx = cx;
            let rs = sift_f2b_hook_capture_run(&raw mut tmp, mr.cast(), 0);
            sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
            rs?;
            src = tmp.input;
        }
        if src.is_null() {
            return Ok(ptr::null_mut());
        }
        let sref = &*src;
        *total_out = sref.nparts;
        if sref.nparts <= 1 {
            return Ok(ptr::null_mut());
        }
        let mut inf = PartsFile(ptr::null_mut());
        let mut nbs = Vec::with_capacity(sref.nparts as usize);
        for i in 0..sref.nparts {
            nbs.push(read_input_part(sref, &mut inf, i)?.d.nbytes);
        }
        inf.close()?;
        let mut bytes = 0u64;
        let take = sift_rs_f2b_input_slice_take(&nbs, BLCKSZ as u64, cap, &mut bytes);
        if take >= sref.nparts {
            return Ok(ptr::null_mut());
        }
        let out_raw = crate::f2::scope::store::common::host_palloc(size_of::<CScopeInput>(), true)?;
        if out_raw.is_null() {
            return Err(crate::err_of(SiftStatus::ErrOom, "out of memory"));
        }
        let out = &mut *out_raw.cast::<CScopeInput>();
        let mut acc = InputSliceAccC::default();
        let mut outf = PartsFile(ptr::null_mut());
        out.has_l0 = sref.has_l0;
        out.frontier = src;
        for i in 0..take {
            let mut pt = read_input_part(sref, &mut inf, i)?;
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
            } else {
                if outf.0.is_null() {
                    sift_pg_fileset_create_parts(out.files.as_mut_ptr().cast(), &mut outf.0)?;
                    let local = out.local.as_ptr().cast();
                    sift_pg_buffile_write(outf.0, local, size_of::<[CScopeInputPart; 12]>() as u64)?;
                    out.local.fill_with(sift_pg_base::zero::FromZeros::new_zeroed);
                }
                sift_pg_buffile_write(outf.0, (&raw const pt).cast(), size_of::<CScopeInputPart>() as u64)?;
            }
            out.nparts += 1;
        }
        out.rows = acc.rows;
        out.pages = acc.pages;
        out.max_gen = acc.max_gen;
        out.granules = acc.granules;
        out.first_part_id = acc.first_part_id;
        out.last_part_id = acc.last_part_id;
        out.ndistinct_parts = acc.ndistinct_parts;
        out.multi_part_ids = acc.multi_part_ids;
        inf.close()?;
        sift_pg_fileset_export_close(&mut outf.0)?;
        *partial_out = true;
        #[cfg(feature = "testing")]
        sift_pg_debug1(c"scope quantum slice".as_ptr());
        Ok(out)
    }
}
/// Asks for maintenance when a scope summary is due; whether nothing stood in the way.
pub(crate) unsafe fn sift_f2b_hook_request_refresh_run(rel: *mut HostRel) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut store = ptr::null_mut();
        sift_pg_f2_store_open(rel, &mut store)?;
        let nscope = sift_f2b_hook_cfg_nscopes(store);
        if nscope <= 0 {
            return Ok(true);
        }
        let (cx, old) = enter_temp_mcxt(c"sift scope refresh due".as_ptr())?;
        let due = with_latest_snapshot(rel, |snap| scopes_tier(rel, store, nscope, snap));
        drop(old);
        sift_pg_base::pg::mcxt::pg_mcxt_delete(cx.cast());
        let (due, mut asked) = (due?, true);
        if due != Tier::Fresh {
            sift_pg_maint_request_scope(rel, due == Tier::Urgent, &mut asked)?;
        }
        Ok(asked)
    }
}
unsafe fn with_latest_snapshot<T>(
    rel: *mut HostRel,
    read: impl FnOnce(*mut sift_abi::HostSnap) -> Result<T, sift_host::SiftError>,
) -> Result<T, sift_host::SiftError> {
    unsafe {
        let mut snap = ptr::null_mut();
        sift_pg_register_latest_snap(&mut snap)?;
        let got = sift_pg_horizon_vac_begin(rel).and_then(|()| {
            let got = read(snap);
            sift_pg_horizon_vac_end(rel);
            got
        });
        if !snap.is_null() {
            sift_pg_snap_unregister(snap);
        }
        got
    }
}
/// How soon the most outdated summary has to be refreshed.
unsafe fn scopes_tier(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    nscope: i32,
    snap: *mut sift_abi::HostSnap,
) -> Result<Tier, sift_host::SiftError> {
    unsafe {
        let mut mr: CManifestRead = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_pg_manifest_read_range(rel, &mut mr)?;
        let mut due = Tier::Fresh;
        for s in 0..nscope {
            if due == Tier::Urgent {
                break;
            }
            if !sift_f2b_hook_cfg_supported(rel.cast(), store, s) {
                continue;
            }
            let mut m: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut opened = false;
            sift_pg_scope_object_open(rel, s, (&raw mut m).cast(), SIFT_SMETA_OPEN_LAZY_TOPK, &mut opened)?;
            if !opened {
                return Ok(Tier::Urgent);
            }
            let mut d = CSiftF2PartDiff::default();
            sift_f2s_diff_parts(rel, &raw const m, (&raw const mr).cast(), &mut d);
            let mut edits = 0u32;
            let counted = if snap.is_null() {
                Ok(())
            } else {
                sift_pg_pair_edits_count(rel, s, (&raw const m).cast(), snap, &mut edits)
            };
            let closed = sift_rs_f2a_scope_meta_close(&mut m);
            counted?;
            closed?;
            due = due.max(d.tier(edits));
        }
        Ok(due)
    }
}
pub(crate) unsafe fn sift_f2b_hook_part_shape_run(
    rel: *mut HostRel,
    d_ptr: *const CSiftPartDesc,
    part_id: u32,
    ng: *mut u32,
    nr: *mut u64,
) -> Result<(), sift_host::SiftError> {
    let d = unsafe { &*d_ptr.cast::<CSiftPartDesc>() };
    unsafe {
        *ng = d.ngranules;
        *nr = d.nrows;
    }
    if d.ngranules == 0 && d.nrows != 0 {
        let (sc, old) = match unsafe { enter_temp_mcxt(c"sift scope part shape".as_ptr()) } {
            Ok(v) => v,
            Err(e) => return Err(e),
        };
        let mut pt = ptr::null_mut();
        let rs = unsafe { sift_pg_part_open_desc(rel, d_ptr.cast(), part_id, &mut pt) };
        if rs.is_ok() {
            let p = unsafe { &*pt };
            unsafe {
                *ng = p.hdr.ngranules;
                *nr = p.hdr.nrows;
            }
        }
        drop(old);
        unsafe { sift_pg_base::pg::mcxt::pg_mcxt_delete(sc.cast()) };
        return rs;
    }
    Ok(())
}
pub(crate) unsafe fn sift_f2b_hook_diff_parts_run(
    rel: *mut HostRel,
    old_ptr: *const crate::cube::abi::SiftScopeMetaC,
    mr_ptr: *const CManifestRead,
    allow_v3_skip: bool,
    d_ptr: *mut CSiftF2PartDiff,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (old, mr, d) = (&*old_ptr, &*mr_ptr.cast::<CManifestRead>(), &mut *d_ptr);
        let mut v3p: CV3DiffPlan = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut v3f = false;
        sift_f2b_hook_v3_plan_diff_run(
            &*old_ptr,
            &*mr_ptr.cast::<CManifestRead>(),
            allow_v3_skip,
            &raw mut v3p,
            d_ptr,
            &mut v3f,
        )?;
        let nman =
            if v3f { v3p.dirty_nman } else { (0..mr.n.max(0) as usize).map(|k| (*mr.entries.add(k)).nparts).sum() };
        let nold = if v3f { v3p.nruns } else { old.hdr.nparts };
        let mut seen = vec![false; (nold as usize).max(1)];
        let [mut named, mut live, mut covered] =
            [CGenMap { gen_arr: ptr::null_mut(), val_arr: ptr::null_mut(), mask: 0, _pad: 0 }; 3];
        let mut added_rows = vec![0u64; (nman as usize).max(1)];
        let mut bu_rows = 0u64;
        let av_on = (old.hdr.flags & SIFT_SMETA_L2_ONLY) == 0;
        let mut av_rows = SiftScopeAbsorbedC::default();
        let mut av_hz = 0u64;
        Phase::DiffPartsWithMode.visit();
        if av_on {
            sift_rs_f2a_scope_absorbed_read((&raw const old.absorbed), &mut av_rows)?;
            sift_pg_horizon_u64(rel, &mut av_hz)?;
        }
        if !v3f {
            sift_pg_meta_map(old_ptr, &mut named)?;
        }
        let np_map: *const CGenMap = if v3f { &raw const v3p.named } else { &raw const named };
        sift_pg_gen_map_init(&mut live, nman.max(1))?;
        sift_pg_gen_map_init(&mut covered, nman.max(1))?;
        d.retired = crate::f2::scope::store::common::host_palloc((nold as usize).max(1) * 8, false)?.cast();
        d.added =
            crate::f2::scope::store::common::host_palloc((nman as usize).max(1) * size_of::<CScopeNewPart>(), false)?
                .cast();
        d.added_bytes = crate::f2::scope::store::common::host_palloc((nman as usize).max(1) * 8, false)?.cast();
        d.absorbing = crate::f2::scope::store::common::host_palloc((nman as usize).max(1) * 8, false)?.cast();
        if d.retired.is_null() || d.added.is_null() || d.added_bytes.is_null() || d.absorbing.is_null() {
            return Err(crate::err_of(SiftStatus::ErrOom, "out of memory"));
        }
        #[cfg(feature = "testing")]
        let mut dirty = 0;
        let mr_dirty_s = sift_pg_base::guard::opt_slice(v3p.mr_dirty, mr.n.max(0) as usize);
        let entries_s = sift_pg_base::guard::opt_slice(mr.entries, mr.n.max(0) as usize);
        for k in 0..mr.n.max(0) as usize {
            if v3f && !mr_dirty_s[k] {
                continue;
            }
            let e = &entries_s[k];
            let pid = e.part_id;
            let (mut parts, mut np) = (ptr::null_mut::<CSiftPartDesc>(), 0i32);
            sift_pg_manifest_read_parts(rel, e, &mut parts, &mut np)?;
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
                let rs =
                    sift_f2b_hook_part_shape_run(rel, core::ptr::from_ref(pd).cast(), pid as u32, &mut ng, &mut nr);
                if rs.is_err() {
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
                    *d.added.add(idx) = CScopeNewPart {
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
                    if ab_r > 0 && (d.nabsorbing == 0 || *d.absorbing.add((d.nabsorbing - 1) as usize) != pid) {
                        *d.absorbing.add(d.nabsorbing as usize) = pid;
                        d.nabsorbing += 1;
                    }
                }
            }
            sift_pg_base::guard::free_opt(parts);
        }
        let runs_s = sift_pg_base::guard::opt_slice(v3p.runs, (nold) as usize);
        for e in 0..nold {
            let gen_id = if v3f {
                runs_s[e as usize].part_gen
            } else {
                let mut pe = SiftScopePartMapEntryC::default();
                sift_f2a_scope_part_at(old_ptr, e, &mut pe)?;
                pe.part_gen
            };
            let mut at = 0u32;
            if gen_id != 0 && !seen[e as usize] && !sift_pg_gen_map_find((&raw const live).cast(), gen_id, &mut at) {
                *d.retired.add(d.nretired as usize) = gen_id;
                d.nretired += 1;
            }
        }
        d.nretired = sort_dedup(sift_pg_base::guard::opt_slice_mut(d.retired, d.nretired as usize)) as u32;
        d.nabsorbing = sort_dedup(sift_pg_base::guard::opt_slice_mut(d.absorbing, d.nabsorbing as usize)) as u32;
        if d.nretired > 0 {
            let mut cov_ok = false;
            sift_pg_bridge_coverage(
                rel.cast(),
                d.retired,
                d.nretired,
                &live,
                np_map,
                &mut covered,
                &mut bu_rows,
                &mut cov_ok,
            )?;
            if cov_ok {
                d.nbridged = d.nretired;
                for i in 0..(d.nadded as usize) {
                    let g = (*d.added.add(i)).part_gen;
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
            sift_f2b_hook_v3_plan_diff_free(&raw mut v3p);
        }
        Ok(())
    }
}
