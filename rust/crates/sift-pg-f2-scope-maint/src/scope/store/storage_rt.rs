use super::io_api::sift_f2s_unnamed_written;
use super::pack_open::{CSiftManifestScopeRef, sift_f2_scope_ref, sift_rs_f2b_scope_open_ref};
use super::pg_leaf::{sift_pg_maint_objects, sift_pg_part_open};
pub(crate) use super::scan_rt::sift_f2b_hook_snapshot_run;
use super::scan_storage::CSiftScopeStorage;
use crate::c::sift_host_free;
use crate::cube::object::part_at;
use crate::f2::consts::{SEC_SCOPE_ROOT, SIFT_SCOPE_READY, SIFT_SCOPE_STALE, SIFT_SCOPEREF_HELD};
use crate::f2::cube::abi::SiftScopeMetaC;
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::scope::common::{SEC_SCOPE_CHUNK, SIFT_DERIVED_STALE, SIFT_SCOPEREF_ACTIVE, SIFT_SMETA_OPEN_LAZY_TOPK};
use crate::scope::store::cfg::hooks::{F2bScopeRefIdC, sift_rs_f2b_scope_refs_cas_match, superseded_pairs};
use crate::scope::store::cow::root::sift_rs_f2b_scope_part_blocks;
use crate::scope::store::pg::derived_relations::base_readiness;
use crate::scope::store::types::{
    CGenMap, CSecInput, CSiftExtent, gate_scope, sift_pg_bridge_coverage, sift_pg_bulk_run_eligible,
    sift_pg_fsm_note_orphans, sift_pg_fsm_release, sift_pg_gen_map_init, sift_pg_hold_interrupts,
    sift_pg_horizon_vac_begin, sift_pg_horizon_vac_end, sift_pg_index_ready_ok, sift_pg_manifest_commit_scopes,
    sift_pg_manifest_read_scopes, sift_pg_meta_map, sift_pg_part_write_scope, sift_pg_plan_cache_get,
    sift_pg_readiness_env, sift_pg_scope_am_owner, sift_pg_scope_am_ref, sift_pg_scope_am_ref_header,
};
use crate::scope::store::unnamed::sift_f2s_unnamed_named;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, HostSnap};
use sift_f2_scope_store::hooks_exec2::classify_readiness_retired;
use sift_f2_wire::caps::SiftDerivedLinkHeader;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::guard;
/* ---- 3. Storage / commit / readiness hooks (replaces f2_scope_pg_storage.c part 2) ---- */
pub(crate) unsafe fn storage_ref(
    st: &CSiftScopeStorage,
    base: *const u8,
    ord: i32,
) -> Result<*const CSiftManifestScopeRef, sift_host::SiftError> {
    if unsafe { sift_pg_scope_am_owner(st) } != st.base.cast() {
        let r = crate::f2::scope::store::common::host_palloc(size_of::<CSiftManifestScopeRef>(), true)?
            .cast::<CSiftManifestScopeRef>();
        let mut found = false;
        unsafe { sift_pg_scope_am_ref(st, r, &mut found) }?;
        unsafe {
            return Ok(if found && (st.summary_gen == 0 || (*r).meta_gen == st.summary_gen) { r } else { ptr::null() });
        }
    }
    let pl = if st.base == st.summaries.cast() && !base.is_null() {
        base
    } else {
        let mut p = ptr::null();
        unsafe { sift_pg_plan_cache_get(st.summaries.cast::<sift_abi::HostRel>().as_ref(), &mut p) }?;
        p
    };
    unsafe { Ok(sift_f2_scope_ref(pl.cast(), ord)) }
}
pub(crate) use super::pack_open::sift_rs_f2b_scope_open_ref as sift_f2b_hook_storage_open_ref;
pub(crate) unsafe fn sift_f2b_hook_write_sections_run(
    rel: &HostRel,
    ord: i32,
    sec: *const CSecInput,
    nsec: i32,
    gen_id: u64,
    nkeys: u32,
    part: *mut CSiftPartDesc,
    out: &mut CSiftManifestScopeRef,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sec0 = &*sec;
        let bulk_tail =
            sift_pg_bulk_run_eligible(rel.as_ptr()) || (sec0.tag != SEC_SCOPE_ROOT && sec0.tag != SEC_SCOPE_CHUNK);
        sift_f2s_unnamed_written(rel);
        let mut d: CSiftPartDesc = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_pg_part_write_scope(rel, gen_id, sec, nsec, nkeys, bulk_tail, &mut d)?;
        if !part.is_null() {
            ptr::write(part, d);
        }
        sift_pg_maint_objects(d.nbytes);
        *out = CSiftManifestScopeRef {
            scope_ord: ord as u16,
            flags: SIFT_SCOPEREF_ACTIVE,
            pad: 0,
            header_blk: d.header_blk,
            meta_gen: gen_id,
        };
        Ok(())
    }
}
pub(crate) use crate::scope::store::types::sift_pg_manifest_read_scopes as sift_f2b_hook_read_manifest_scopes;
unsafe fn refs_extents(
    rel: &HostRel,
    refs: &[CSiftManifestScopeRef],
    keep: Option<&[CSiftManifestScopeRef]>,
) -> Result<Vec<CSiftExtent>, sift_host::SiftError> {
    unsafe {
        let mut out = Vec::new();
        for (i, r) in refs.iter().enumerate() {
            if (r.flags & SIFT_SCOPEREF_HELD) == 0 {
                continue;
            }
            let mut rp = ptr::null_mut();
            sift_pg_part_open(Some(rel), r.header_blk, r.meta_gen, 0, &mut rp)?;
            let kp = if let Some(ks) = keep {
                let mut kptr = ptr::null_mut();
                sift_pg_part_open(Some(rel), ks[i].header_blk, ks[i].meta_gen, 0, &mut kptr)?;
                kptr
            } else {
                ptr::null_mut()
            };
            let (mut e, mut nb) = (ptr::null_mut(), 0i32);
            sift_rs_f2b_scope_part_blocks(rel, &*rp, kp, keep.is_none(), &mut nb, &mut e)?;
            if nb > 0 {
                out.extend_from_slice({
                    let ptr: *const CSiftExtent = e.cast();
                    sift_pg_base::guard::opt_slice(ptr, nb.max(0) as usize)
                });
            }
            if !e.is_null() {
                sift_host_free(e);
            }
        }
        Ok(out)
    }
}
unsafe fn release_made_inner(rel: &HostRel, refs: &mut [CSiftManifestScopeRef]) -> Result<(), sift_host::SiftError> {
    unsafe {
        let made = refs_extents(rel, refs, None)?;
        for r in refs.iter_mut() {
            r.flags = 0;
        }
        if !made.is_empty() {
            return sift_pg_fsm_release(rel.as_ptr(), made.as_ptr(), made.len() as i32, 0);
        }
        Ok(())
    }
}
pub(crate) unsafe fn release_made_quiet(rel: &HostRel, refs: &mut [CSiftManifestScopeRef]) {
    unsafe {
        if release_made_inner(rel, refs).is_err() {
            sift_pg_fsm_note_orphans(rel.as_ptr());
        }
    }
}
fn to_ref_ids(refs: &[CSiftManifestScopeRef]) -> Vec<F2bScopeRefIdC> {
    refs.iter()
        .map(|r| F2bScopeRefIdC {
            scope_ord: r.scope_ord,
            flags: r.flags,
            pad: 0,
            header_blk: r.header_blk,
            meta_gen: r.meta_gen,
        })
        .collect()
}
pub(crate) unsafe fn commit_scopes(
    rel: &HostRel,
    refs: &mut [CSiftManifestScopeRef],
    committed: Option<&mut bool>,
) -> Result<bool, sift_host::SiftError> {
    if refs.is_empty() {
        return Ok(false);
    }
    unsafe {
        let (mut old, mut nold) = (ptr::null_mut(), 0i32);
        sift_pg_manifest_read_scopes(rel, &mut old, &mut nold)?;
        let mut release: Vec<CSiftExtent> = Vec::new();
        if nold > 0 {
            let osl = sift_pg_base::guard::opt_slice(old, nold.max(0) as usize);
            let oid = to_ref_ids(osl);
            let nid = to_ref_ids(refs);
            for (oi, ni) in superseded_pairs(&oid, &nid, SIFT_SCOPEREF_HELD) {
                let o = osl[oi];
                let n = refs[ni];
                let (mut op, mut np_p) = (ptr::null_mut(), ptr::null_mut());
                sift_pg_part_open(Some(rel), o.header_blk, o.meta_gen, 0, &mut op)?;
                sift_pg_part_open(Some(rel), n.header_blk, n.meta_gen, 0, &mut np_p)?;
                let (mut e, mut nb) = (ptr::null_mut(), 0i32);
                sift_rs_f2b_scope_part_blocks(rel, &*op, np_p, false, &mut nb, &mut e)?;
                if nb > 0 {
                    release.extend_from_slice({
                        let ptr: *const CSiftExtent = e.cast();
                        sift_pg_base::guard::opt_slice(ptr, nb.max(0) as usize)
                    });
                }
                if !e.is_null() {
                    sift_host_free(e);
                }
            }
        }
        gate_scope()?;
        sift_pg_manifest_commit_scopes(
            rel,
            refs.as_mut_ptr(),
            refs.len() as i32,
            ptr::null(),
            release.as_ptr(),
            release.len() as i32,
            ptr::null_mut(),
            committed.map_or(ptr::null_mut(), core::ptr::from_mut),
        )?;
        sift_f2s_unnamed_named(rel.as_ptr());
        Ok(!release.is_empty())
    }
}
pub(crate) unsafe fn commit_scopes_cas(
    rel: &HostRel,
    refs: &mut [CSiftManifestScopeRef],
    expect: &[CSiftManifestScopeRef],
) -> Result<bool, sift_host::SiftError> {
    assert_eq!(refs.len(), expect.len());
    if refs.is_empty() {
        return Ok(true);
    }
    unsafe {
        let (mut applied, mut committed) = (false, false);
        if let Err(error) = commit_scopes_cas_inner(rel, refs, expect, &mut applied, &mut committed) {
            sift_pg_hold_interrupts(true);
            if !(committed && applied) {
                release_made_quiet(rel, refs);
                sift_pg_fsm_note_orphans(rel.as_ptr());
            }
            sift_pg_hold_interrupts(false);
            return Err(error);
        }
        sift_f2s_unnamed_named(rel.as_ptr());
        Ok(applied)
    }
}
unsafe fn commit_scopes_cas_inner(
    rel: &HostRel,
    refs: &mut [CSiftManifestScopeRef],
    expect: &[CSiftManifestScopeRef],
    applied: &mut bool,
    committed: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_horizon_vac_begin(rel.as_ptr())?;
        let (mut cur, mut ncur) = (ptr::null_mut(), 0i32);
        let mut matched = false;
        let mut release: Vec<CSiftExtent> = Vec::new();
        let vac_res: Result<(), sift_host::SiftError> = (|| {
            sift_pg_manifest_read_scopes(rel, &mut cur, &mut ncur)?;
            let cid = to_ref_ids(opt_slice(cur, ncur.max(0) as usize));
            let eid = to_ref_ids(expect);
            matched = sift_rs_f2b_scope_refs_cas_match(&cid, &eid);
            sift_pg_base::guard::free_opt(cur);
            if matched {
                release = refs_extents(rel, expect, Some(refs))?;
            }
            Ok(())
        })();
        sift_pg_horizon_vac_end(rel.as_ptr());
        vac_res?;
        if matched {
            *applied = true;
            gate_scope()?;
            sift_pg_manifest_commit_scopes(
                rel,
                refs.as_mut_ptr(),
                refs.len() as i32,
                expect.as_ptr(),
                release.as_ptr(),
                release.len() as i32,
                applied,
                committed,
            )?;
        }
        if !*applied {
            return release_made_inner(rel, refs);
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2b_hook_readiness_env(
    base: &sift_abi::HostRel,
    sum: *mut c_void,
    snap: Option<&HostSnap>,
    ser: &mut bool,
    mvcc: &mut bool,
    hm: &mut bool,
    ep: &mut u64,
    bo: &mut u32,
    so: &mut u32,
    inv: &mut u64,
    cid: &mut u32,
    scid: &mut u32,
) {
    unsafe { sift_pg_readiness_env(base, sum, snap, ser, mvcc, hm, ep, bo, so, inv, cid, scid) };
}
use super::slot_abi::CPlanSnapshot;
pub(crate) unsafe fn sift_f2b_hook_readiness_eval_uncached(
    base: *mut sift_abi::HostRel,
    sum: *mut HostRel,
    snap: *mut HostSnap,
    st_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if sum.is_null() {
            *st_out = base_readiness(&*base, &*snap)?;
            return Ok(());
        }
        if !sift_pg_index_ready_ok(sum.cast()) {
            *st_out = SIFT_SCOPE_STALE;
            return Ok(());
        }
        let storage = CSiftScopeStorage::new(base.cast(), sum.cast());
        let mut sref = CSiftManifestScopeRef::default();
        let mut hdr = SiftDerivedLinkHeader::default();
        let mut found = false;
        let has_ref = sift_pg_scope_am_ref_header(&storage, &mut sref, &mut hdr, &mut found)?;
        if !has_ref {
            *st_out =
                if found && hdr.derived_state == SIFT_DERIVED_STALE { SIFT_SCOPE_STALE } else { SIFT_SCOPE_READY };
            return Ok(());
        }
        let pl_ptr = guard(|| crate::host::sift_plan_cache_get_plan(&*base))?;
        let pl = pl_ptr.map(|p| &*core::ptr::from_ref(p).cast::<CPlanSnapshot>());
        let Some(pl) = pl.filter(|pl| hdr.synced_base_manifest_version != pl.manifest_version) else {
            *st_out = SIFT_SCOPE_READY;
            return Ok(());
        };
        let (sc, old) =
            match crate::scope::store::types::enter_temp_mcxt_vac(&*sum.cast(), c"sift scope bridge check".as_ptr()) {
                Ok(v) => v,
                Err(e) => return Err(e),
            };
        let mut m: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut ok = true;
        let mut status = sift_rs_f2b_scope_open_ref(
            sum.cast::<sift_abi::HostRel>().as_ref(),
            &sref,
            (&raw mut m).cast(),
            SIFT_SMETA_OPEN_LAZY_TOPK,
        );
        if status.is_ok() {
            if m.hdr.nparts > 0 {
                let nparts_base = pl.npartitions();
                let mut lg = Vec::new();
                for i in 0..nparts_base {
                    if let Err(e) = pl.visit_parts(&*base, i, |d| {
                        lg.push(d.part_gen);
                        core::ops::ControlFlow::Continue::<()>(())
                    }) {
                        status = Err(e);
                        break;
                    }
                }
                let gens = status.and_then(|()| {
                    (0..m.hdr.nparts).map(|i| Ok(part_at(&m, i)?.part_gen)).collect::<Result<Vec<_>, _>>()
                });
                status = gens.as_ref().map(drop).map_err(Clone::clone);
                if let Ok(mg) = &gens {
                    let (ret, has_ret) = classify_readiness_retired(&lg, mg, pl.npartitions() as i32);
                    if has_ret {
                        let cap = (lg.len() as u32).max(1);
                        let (mut live, mut nm, mut cov) = (
                            CGenMap { gen_arr: ptr::null_mut(), val_arr: ptr::null_mut(), mask: 0, _pad: 0 },
                            sift_pg_base::zero::FromZeros::new_zeroed(),
                            sift_pg_base::zero::FromZeros::new_zeroed(),
                        );
                        let mut ur = 0u64;
                        status = sift_pg_gen_map_init(&mut live, cap);
                        if status.is_ok() {
                            for &g in &lg {
                                live.insert(g, 0);
                            }
                            status = sift_pg_meta_map((&raw const m), &mut nm);
                        }
                        if status.is_ok() {
                            status = sift_pg_gen_map_init(&mut cov, cap);
                        }
                        if status.is_ok() {
                            status = sift_pg_bridge_coverage(
                                base.cast::<sift_abi::HostRel>().as_ref(),
                                ret.as_ptr(),
                                ret.len() as u32,
                                &live,
                                &nm,
                                &mut cov,
                                &mut ur,
                                &mut ok,
                            );
                        }
                    }
                }
            }
            let _ = sift_rs_f2a_scope_meta_close(&mut m);
        }
        sift_pg_horizon_vac_end(sum.cast());
        drop(old);
        sift_pg_base::pg::mcxt::pg_mcxt_delete((sc).cast());
        if status.is_ok() {
            *st_out = if ok { SIFT_SCOPE_READY } else { SIFT_SCOPE_STALE };
        }
        status
    }
}
