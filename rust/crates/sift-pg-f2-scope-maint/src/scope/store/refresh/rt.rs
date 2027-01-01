use crate::cube::object::part_at;
use crate::f2::consts::SIFT_SMETA_L2_ONLY;
use crate::f2::cube::abi::{SiftScopeAbsorbedC, SiftScopeMetaC};
use crate::f2::cube::absorbed::sift_rs_f2a_scope_absorbed_read;
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::scope::common::SIFT_SMETA_OPEN_LAZY_TOPK;
use crate::f2::scope::store::common::CScopeNewPart;
use crate::f2::scope::store::v3_rt::v3_scan;
use crate::scope::store::Phase;
use crate::scope::store::absorb_rt::{
    sift_f2b_hook_absorbable_rows, sift_pg_f2_store_open, sift_pg_horizon_u64, sift_pg_manifest_read_parts,
};
use crate::scope::store::cfg::rt::{sift_f2b_hook_cfg_nscopes, sift_f2b_hook_cfg_supported};
use crate::scope::store::impact_slice::sift_rs_f2b_input_slice_take;
use crate::scope::store::input_parts::InputWriter;
use crate::scope::store::pg::derived_relations::request_scope_refresh;
pub(crate) use crate::scope::store::pg::{
    sift_pg_manifest_read_range, sift_pg_pair_edits_count, sift_pg_scope_object_open,
};
#[cfg(feature = "testing")]
use crate::scope::store::pg_leaf::sift_pg_debug1;
use crate::scope::store::pg_leaf::{create_temp_mcxt, enter_temp_mcxt, sift_pg_part_open_desc};
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::types::{
    CGenMap, CManifestRead, CScopeCursor, CScopeInput, sift_pg_bridge_coverage, sift_pg_gen_map_init,
    sift_pg_horizon_vac_begin, sift_pg_horizon_vac_end, sift_pg_meta_map,
};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostSnap;
use sift_abi::pg::BLCKSZ;
use sift_abi::sorted::sort_dedup;
use sift_abi::{HostRel, SiftStatus};
use sift_f2_scope_store::refresh::Tier;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::pg::RegisteredSnap;
const _: () = {
    assert!(size_of::<CScopeNewPart>() == 32);
};
/// The leading parts of the input that fit in `cap` bytes, null when all of them do.
pub(crate) unsafe fn sift_f2b_hook_input_slice_budget_run(
    rel: Option<&HostRel>,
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
            tmp.rel = rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr());
            tmp.cx = cx;
            let rs = tmp.capture(&*mr, 0);
            sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
            rs?;
            src = tmp.input;
        }
        if src.is_null() {
            return Ok(ptr::null_mut());
        }
        let sref = &*src;
        *total_out = sref.nparts();
        if sref.nparts() <= 1 {
            return Ok(ptr::null_mut());
        }
        let mut nbs = Vec::with_capacity(sref.nparts() as usize);
        sref.each_part(sref.nparts(), |part| {
            nbs.push(part.d.nbytes);
            Ok(())
        })?;
        let mut bytes = 0u64;
        let take = sift_rs_f2b_input_slice_take(&nbs, BLCKSZ as u64, cap, &mut bytes);
        if take >= sref.nparts() {
            return Ok(ptr::null_mut());
        }
        let mut out = InputWriter::new()?;
        out.note(sref.has_l0, src);
        sref.each_part(take, |part| out.put(part.d, part.part_id))?;
        let out = out.finish()?;
        *partial_out = true;
        #[cfg(feature = "testing")]
        sift_pg_debug1(c"scope quantum slice".as_ptr());
        Ok(out)
    }
}
/// Asks for maintenance when a scope summary is due; whether nothing stood in the way.
pub(crate) unsafe fn sift_f2b_hook_request_refresh_run(rel: &HostRel) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut store = ptr::null_mut();
        sift_pg_f2_store_open(Some(rel), &mut store)?;
        let nscope = sift_f2b_hook_cfg_nscopes(&*store.cast());
        if nscope <= 0 {
            return Ok(true);
        }
        let (cx, old) = enter_temp_mcxt(c"sift scope refresh due".as_ptr())?;
        let due = with_latest_snapshot(rel, |snap| scopes_tier(rel, &mut *store, nscope, snap));
        drop(old);
        sift_pg_base::pg::mcxt::pg_mcxt_delete(cx.cast());
        match due? {
            Tier::Fresh => Ok(true),
            due => request_scope_refresh(&*rel.as_ptr(), due == Tier::Urgent),
        }
    }
}
unsafe fn with_latest_snapshot<T>(
    rel: &HostRel,
    read: impl FnOnce(Option<&HostSnap>) -> Result<T, sift_host::SiftError>,
) -> Result<T, sift_host::SiftError> {
    unsafe {
        let snap = RegisteredSnap::fresh()?;
        sift_pg_horizon_vac_begin(rel.as_ptr())?;
        let got = read(snap.as_deref());
        sift_pg_horizon_vac_end(rel.as_ptr());
        got
    }
}
/// How soon the most outdated summary has to be refreshed.
unsafe fn scopes_tier(
    rel: &HostRel,
    store: &mut sift_pg_table::types::CSiftF2Store,
    nscope: i32,
    snap: Option<&HostSnap>,
) -> Result<Tier, sift_host::SiftError> {
    unsafe {
        let mut mr: CManifestRead = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_pg_manifest_read_range(rel.as_ptr(), &mut mr)?;
        let mut due = Tier::Fresh;
        for s in 0..nscope {
            if due == Tier::Urgent {
                break;
            }
            if !sift_f2b_hook_cfg_supported(&*core::ptr::from_mut(store).cast(), s) {
                continue;
            }
            let mut m: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut opened = false;
            sift_pg_scope_object_open(rel, s, (&raw mut m).cast(), SIFT_SMETA_OPEN_LAZY_TOPK, &mut opened)?;
            if !opened {
                return Ok(Tier::Urgent);
            }
            Phase::DiffParts.visit();
            let diff = diff_parts(rel.as_ptr(), &m, &mr, true);
            let mut edits = 0u32;
            let counted = diff.and_then(|d| {
                snap.map_or(Ok(()), |snap| {
                    sift_pg_pair_edits_count(rel, s, (&raw const m).cast(), &*snap.as_ptr(), &mut edits)
                })?;
                Ok::<_, sift_host::SiftError>(d)
            });
            let closed = sift_rs_f2a_scope_meta_close(&mut m);
            let d = counted?;
            closed?;
            due = due.max(d.tier(edits));
        }
        Ok(due)
    }
}
pub(crate) unsafe fn sift_f2b_hook_part_shape_run(
    rel: Option<&HostRel>,
    d_ptr: &CSiftPartDesc,
    part_id: u32,
    ng: &mut u32,
    nr: &mut u64,
) -> Result<(), sift_host::SiftError> {
    let d = unsafe { &*core::ptr::from_ref(d_ptr).cast::<CSiftPartDesc>() };
    *ng = d.ngranules;
    *nr = d.nrows;
    if d.ngranules == 0 && d.nrows != 0 {
        let (sc, old) = match unsafe { enter_temp_mcxt(c"sift scope part shape".as_ptr()) } {
            Ok(v) => v,
            Err(e) => return Err(e),
        };
        let mut pt = ptr::null_mut();
        let rs = unsafe {
            sift_pg_part_open_desc(
                rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                core::ptr::from_ref(d_ptr).cast(),
                part_id,
                &mut pt,
            )
        };
        if rs.is_ok() {
            let p = unsafe { &*pt };
            *ng = p.hdr().ngranules;
            *nr = p.hdr().nrows;
        }
        drop(old);
        unsafe { sift_pg_base::pg::mcxt::pg_mcxt_delete(sc.cast()) };
        return rs;
    }
    Ok(())
}
pub(crate) unsafe fn diff_parts(
    rel: *mut HostRel,
    old: &SiftScopeMetaC,
    mr: &CManifestRead,
    allow_v3_skip: bool,
) -> Result<CSiftF2PartDiff, sift_host::SiftError> {
    unsafe {
        let mut d = CSiftF2PartDiff { no_v3_skip: !allow_v3_skip, ..Default::default() };
        let scan = v3_scan(old, mr, allow_v3_skip, &[])?;
        let entries = sift_pg_base::guard::opt_slice(mr.entries, mr.n.max(0) as usize);
        let (nman, nold) = if let Some(scan) = &scan {
            d.kept_rows += scan.plan.skipped_rows;
            d.nkept += scan.plan.skipped_nparts as u32;
            (scan.plan.dirty_nman, scan.plan.total_runs)
        } else {
            (entries.iter().map(|e| e.nparts).sum(), old.hdr.nparts)
        };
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
            sift_rs_f2a_scope_absorbed_read((*(&raw const old.absorbed)).get(), &mut av_rows)?;
            sift_pg_horizon_u64(rel.cast::<sift_abi::HostRel>().as_ref(), &mut av_hz)?;
        }
        if let Some(scan) = &scan {
            sift_pg_gen_map_init(&mut named, nold.max(1))?;
            for (i, run) in scan.runs.iter().enumerate() {
                if run.part_gen != 0 && named.find(run.part_gen).is_none() {
                    named.insert(run.part_gen, i as u32);
                }
            }
        } else {
            sift_pg_meta_map(old, &mut named)?;
        }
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
        for (k, e) in entries.iter().enumerate() {
            if scan.as_ref().is_some_and(|scan| !scan.plan.mr_dirty[k]) {
                continue;
            }
            let pid = e.part_id;
            let (mut parts, mut np) = (ptr::null_mut::<CSiftPartDesc>(), 0i32);
            sift_pg_manifest_read_parts(rel.cast::<sift_abi::HostRel>().as_ref(), e, &mut parts, &mut np)?;
            Phase::DiffPartitionParts.visit();
            #[cfg(feature = "testing")]
            {
                dirty += 1;
            }
            for j in 0..np.max(0) as usize {
                let pd = &*parts.add(j);
                live.insert(pd.part_gen, 0);
                let at_wm = (old.hdr.flags & SIFT_SMETA_L2_ONLY) == 0 || pd.level >= 2;
                if !at_wm {
                    d.unmerged_rows += pd.nrows.saturating_sub(pd.ndead);
                    continue;
                }
                let (mut ng, mut nr) = (0u32, 0u64);
                let rs = sift_f2b_hook_part_shape_run(
                    rel.cast::<sift_abi::HostRel>().as_ref(),
                    &*core::ptr::from_ref(pd).cast(),
                    pid as u32,
                    &mut ng,
                    &mut nr,
                );
                if let Err(e) = rs {
                    sift_pg_base::guard::free_opt(parts);
                    return Err(e);
                }
                if ng == 0 {
                    continue;
                }
                if let Some(at) = named.find(pd.part_gen) {
                    seen[at as usize] = true;
                    d.kept_rows += nr;
                    d.nkept += 1;
                    let ab_r = if av_on {
                        sift_f2b_hook_absorbable_rows(
                            &*(pd as *const CSiftPartDesc),
                            &*(&raw const av_rows).cast(),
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
                } else {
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
                }
            }
            sift_pg_base::guard::free_opt(parts);
        }
        for e in 0..nold {
            let gen_id =
                if let Some(scan) = &scan { scan.runs[e as usize].part_gen } else { part_at(old, e)?.part_gen };
            if gen_id != 0 && !seen[e as usize] && live.find(gen_id).is_none() {
                *d.retired.add(d.nretired as usize) = gen_id;
                d.nretired += 1;
            }
        }
        d.nretired = sort_dedup(sift_pg_base::guard::opt_slice_mut(d.retired, d.nretired as usize)) as u32;
        d.nabsorbing = sort_dedup(sift_pg_base::guard::opt_slice_mut(d.absorbing, d.nabsorbing as usize)) as u32;
        if d.nretired > 0 {
            let mut cov_ok = false;
            sift_pg_bridge_coverage(
                rel.cast::<sift_abi::HostRel>().as_ref(),
                d.retired,
                d.nretired,
                &live,
                &named,
                &mut covered,
                &mut bu_rows,
                &mut cov_ok,
            )?;
            if cov_ok {
                d.nbridged = d.nretired;
                for i in 0..(d.nadded as usize) {
                    let g = (*d.added.add(i)).part_gen;
                    if covered.find(g).is_some() {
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
        if scan.is_some() {
            crate::scope::store::common::free_nonnull_ptrs(&[named.gen_arr.cast(), named.val_arr.cast()]);
        }
        Ok(d)
    }
}
