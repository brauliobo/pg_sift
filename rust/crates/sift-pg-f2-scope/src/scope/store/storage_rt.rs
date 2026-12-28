use super::hooks_exec2::sift_rs_f2b_readiness_retired;
use super::io_api::sift_f2s_unnamed_written;
use super::pack_open::{CSiftManifestScopeRef, sift_f2_scope_ref, sift_rs_f2b_scope_open_ref};
use super::pg_leaf::{
    sift_host_pg_mcxt_delete, sift_pg_maint_objects, sift_pg_mcxt_switch, sift_pg_part_open,
};
pub(crate) use super::scan_rt::{
    sift_f2b_hook_capture_run, sift_f2b_hook_cursor_begin_pass_run, sift_f2b_hook_cursor_close_run,
    sift_f2b_hook_cursor_find_run, sift_f2b_hook_cursor_part_run, sift_f2b_hook_cursor_source,
    sift_f2b_hook_scan_run, sift_f2b_hook_snapshot_run,
};
use super::scan_storage::CSiftScopeStorage;
use crate::c::sift_host_free;
use crate::f2::consts::{SEC_SCOPE_ROOT, SIFT_SCOPE_READY, SIFT_SCOPE_STALE, SIFT_SCOPEREF_HELD};
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePartMapEntryC, sift_f2a_scope_part_at};
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::scope::common::{
    SEC_SCOPE_CHUNK, SIFT_DERIVED_STALE, SIFT_SCOPEREF_ACTIVE, SIFT_SMETA_OPEN_LAZY_TOPK,
};
use crate::scope::store::cfg::hooks::{
    F2bScopeRefIdC, sift_rs_f2b_scope_refs_cas_match, sift_rs_f2b_scope_refs_superseded,
};
use crate::scope::store::cow::root::sift_rs_f2b_scope_part_blocks;
use crate::scope::store::types::{
    CGenMap, CSecInput, CSiftExtent, gate_scope, sift_pg_base_readiness_eval,
    sift_pg_bridge_coverage, sift_pg_bulk_run_eligible, sift_pg_fsm_note_orphans,
    sift_pg_fsm_release, sift_pg_gen_map_init, sift_pg_gen_map_put, sift_pg_hold_interrupts,
    sift_pg_horizon_vac_begin, sift_pg_horizon_vac_end, sift_pg_index_ready_ok,
    sift_pg_manifest_commit_scopes, sift_pg_manifest_read_scopes, sift_pg_meta_map,
    sift_pg_part_write_scope, sift_pg_plan_cache_get, sift_pg_plan_cache_get_plan,
    sift_pg_readiness_env, sift_pg_scope_am_owner, sift_pg_scope_am_ref,
    sift_pg_scope_am_ref_header,
};
use crate::scope::store::unnamed::sift_f2s_unnamed_named;
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_f2_wire::caps::SiftDerivedLinkHeader;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
/* ---- 3. Storage / commit / readiness hooks (replaces f2_scope_pg_storage.c part 2) ---- */
pub(crate) unsafe fn sift_f2b_hook_storage_ref_run(
    st_ptr: *const CSiftScopeStorage,
    base: *const c_void,
    ord: i32,
    out: &mut *const CSiftManifestScopeRef,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = &*st_ptr;
        if sift_pg_scope_am_owner(st_ptr) != st.base {
            let r = (crate::f2::scope::store::common::host_alloc_cur(
                size_of::<CSiftManifestScopeRef>(),
                true,
                err,
            ))
            .cast::<CSiftManifestScopeRef>();
            if r.is_null() {
                return SiftStatus::ErrOom;
            }
            let mut found = false;
            crate::try_status!(sift_pg_scope_am_ref(st_ptr, r, &mut found, err));
            *out = if found && (st.summary_gen == 0 || (*r).meta_gen == st.summary_gen) {
                r
            } else {
                ptr::null()
            };
            return SiftStatus::Ok;
        }
        let pl = if st.base == st.summaries && !base.is_null() {
            base
        } else {
            let mut p = ptr::null();
            crate::try_status!(sift_pg_plan_cache_get(st.summaries.cast(), &mut p, err));
            p
        };
        *out = sift_f2_scope_ref(pl, ord);
        SiftStatus::Ok
    }
}
pub(crate) use super::pack_open::sift_rs_f2b_scope_open_ref as sift_f2b_hook_storage_open_ref;
pub(crate) struct SiftF2bHookWriteSectionsRunArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) ord: i32,
    pub(crate) sec: *const CSecInput,
    pub(crate) nsec: i32,
    pub(crate) gen_id: u64,
    pub(crate) nkeys: u32,
    pub(crate) part: *mut CSiftPartDesc,
    pub(crate) out: *mut CSiftManifestScopeRef,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_write_sections_run(
    SiftF2bHookWriteSectionsRunArgs {
        rel,
        ord,
        sec,
        nsec,
        gen_id,
        nkeys,
        part,
        out,
        err,
    }: SiftF2bHookWriteSectionsRunArgs<'_>,
) -> SiftStatus {
    unsafe {
        let sec0 = &*sec;
        let bulk_tail = sift_pg_bulk_run_eligible(rel)
            || (sec0.tag != SEC_SCOPE_ROOT && sec0.tag != SEC_SCOPE_CHUNK);
        sift_f2s_unnamed_written(rel);
        let mut d: CSiftPartDesc = FromZeros::new_zeroed();
        crate::try_status!(sift_pg_part_write_scope(
            crate::scope::store::pg::memory_context::SiftPgPartWriteScopeArgs {
                rel,
                gen_id,
                secs: sec,
                nsec,
                nkeys,
                bulk_tail,
                desc_out: &mut d,
                err
            }
        ));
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
        SiftStatus::Ok
    }
}
pub(crate) use crate::scope::store::types::sift_pg_manifest_read_scopes as sift_f2b_hook_read_manifest_scopes;
unsafe fn refs_extents(
    rel: *mut HostRel,
    refs: &[CSiftManifestScopeRef],
    keep: Option<&[CSiftManifestScopeRef]>,
    err: &mut SiftErrBuf,
) -> Result<Vec<CSiftExtent>, SiftStatus> {
    unsafe {
        let mut out = Vec::new();
        for (i, r) in refs.iter().enumerate() {
            if (r.flags & SIFT_SCOPEREF_HELD) == 0 {
                continue;
            }
            let mut rp = ptr::null_mut();
            crate::check_status(sift_pg_part_open(
                rel,
                r.header_blk,
                r.meta_gen,
                0,
                &mut rp,
                err,
            ))?;
            let kp = if let Some(ks) = keep {
                let mut kptr = ptr::null_mut();
                crate::check_status(sift_pg_part_open(
                    rel,
                    ks[i].header_blk,
                    ks[i].meta_gen,
                    0,
                    &mut kptr,
                    err,
                ))?;
                kptr
            } else {
                ptr::null_mut()
            };
            let (mut e, mut nb) = (ptr::null_mut(), 0i32);
            crate::check_status(sift_rs_f2b_scope_part_blocks(
                rel,
                rp,
                kp,
                keep.is_none(),
                &mut nb,
                &mut e,
                err,
            ))?;
            if nb > 0 {
                out.extend_from_slice(slice::from_raw_parts(e.cast::<CSiftExtent>(), nb as usize));
            }
            if !e.is_null() {
                sift_host_free(e);
            }
        }
        Ok(out)
    }
}
unsafe fn release_made_inner(
    rel: *mut HostRel,
    refs: &mut [CSiftManifestScopeRef],
    _nr: i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sl = refs;
        let made = sift_pg_base::try_status!(value, refs_extents(rel, sl, None, err));
        for r in sl.iter_mut() {
            r.flags = 0;
        }
        if !made.is_empty() {
            return sift_pg_fsm_release(rel, made.as_ptr(), made.len() as i32, 0, err);
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_release_made_quiet(
    rel: *mut HostRel,
    refs: *mut CSiftManifestScopeRef,
    nr: i32,
) {
    unsafe {
        let mut eb = SiftErrBuf::default();
        if release_made_inner(rel, opt_slice_mut(refs, nr as usize), nr, &mut eb) != SiftStatus::Ok
        {
            sift_pg_fsm_note_orphans(rel);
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
pub(crate) unsafe fn sift_f2b_hook_commit_scopes_run(
    rel: *mut HostRel,
    refs: *mut CSiftManifestScopeRef,
    nrefs: i32,
    committed: *mut bool,
    rel_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut old, mut nold) = (ptr::null_mut(), 0i32);
        crate::try_status!(sift_pg_manifest_read_scopes(rel, &mut old, &mut nold, err));
        let mut release: Vec<CSiftExtent> = Vec::new();
        if nold > 0 && nrefs > 0 {
            let osl = slice::from_raw_parts(old, nold as usize);
            let nsl = slice::from_raw_parts(refs, nrefs as usize);
            let oid = to_ref_ids(osl);
            let nid = to_ref_ids(nsl);
            let mut oi = vec![0u32; osl.len()];
            let mut ni = vec![0u32; osl.len()];
            let np = sift_rs_f2b_scope_refs_superseded(
                &oid,
                &nid,
                SIFT_SCOPEREF_HELD,
                oi.as_mut_ptr(),
                ni.as_mut_ptr(),
            );
            for k in 0..(np as usize) {
                let o = osl[oi[k] as usize];
                let n = nsl[ni[k] as usize];
                let (mut op, mut np_p) = (ptr::null_mut(), ptr::null_mut());
                crate::try_status!(sift_pg_part_open(
                    rel,
                    o.header_blk,
                    o.meta_gen,
                    0,
                    &mut op,
                    err
                ));
                crate::try_status!(sift_pg_part_open(
                    rel,
                    n.header_blk,
                    n.meta_gen,
                    0,
                    &mut np_p,
                    err
                ));
                let (mut e, mut nb) = (ptr::null_mut(), 0i32);
                crate::try_status!(sift_rs_f2b_scope_part_blocks(
                    rel, op, np_p, false, &mut nb, &mut e, err
                ));
                if nb > 0 {
                    release.extend_from_slice(slice::from_raw_parts(
                        e.cast::<CSiftExtent>(),
                        nb as usize,
                    ));
                }
                if !e.is_null() {
                    sift_host_free(e);
                }
            }
        }
        crate::try_status!(gate_scope(err));
        crate::try_status!(sift_pg_manifest_commit_scopes(
            crate::scope::store::pg::part_manifest::SiftPgManifestCommitScopesArgs {
                rel,
                upd: refs,
                nupd: nrefs,
                exp: ptr::null(),
                release: release.as_ptr(),
                nrelease: release.len() as i32,
                applied_out: ptr::null_mut(),
                committed_out: committed,
                err
            }
        ));
        sift_f2s_unnamed_named(rel);
        *rel_out = !release.is_empty();
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_commit_scopes_cas_run(
    rel: *mut HostRel,
    refs: *mut CSiftManifestScopeRef,
    expect: *const CSiftManifestScopeRef,
    nrefs: i32,
    app_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut applied, mut committed) = (false, false);
        let st =
            commit_scopes_cas_inner(rel, refs, expect, nrefs, &mut applied, &mut committed, err);
        if st != SiftStatus::Ok {
            sift_pg_hold_interrupts(true);
            if !(committed && applied) {
                sift_f2b_hook_release_made_quiet(rel, refs, nrefs);
                sift_pg_fsm_note_orphans(rel);
            }
            sift_pg_hold_interrupts(false);
            return st;
        }
        sift_f2s_unnamed_named(rel);
        *app_out = applied;
        SiftStatus::Ok
    }
}
unsafe fn commit_scopes_cas_inner(
    rel: *mut HostRel,
    refs: *mut CSiftManifestScopeRef,
    expect: *const CSiftManifestScopeRef,
    nrefs: i32,
    applied: &mut bool,
    committed: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = sift_pg_horizon_vac_begin(rel, err);
        sift_pg_base::try_status!(st);
        let (mut cur, mut ncur) = (ptr::null_mut(), 0i32);
        let mut st = sift_pg_manifest_read_scopes(rel, &mut cur, &mut ncur, err);
        let mut matched = false;
        let mut release: Vec<CSiftExtent> = Vec::new();
        if st == SiftStatus::Ok {
            let opt_s = |p: *const CSiftManifestScopeRef, n: i32| -> &[CSiftManifestScopeRef] {
                if n > 0 && !p.is_null() {
                    slice::from_raw_parts(p, n as usize)
                } else {
                    &[]
                }
            };
            let (csl, esl, rsl) = (opt_s(cur, ncur), opt_s(expect, nrefs), opt_s(refs, nrefs));
            let cid = to_ref_ids(csl);
            let eid = to_ref_ids(esl);
            matched = sift_rs_f2b_scope_refs_cas_match(&cid, &eid);
            sift_pg_base::guard::free_opt(cur);
            if matched {
                match refs_extents(rel, esl, Some(rsl), err) {
                    Ok(v) => release = v,
                    Err(e) => st = e,
                }
            }
        }
        sift_pg_horizon_vac_end(rel);
        sift_pg_base::try_status!(st);
        if matched {
            *applied = true;
            crate::try_status!(gate_scope(err));
            crate::try_status!(sift_pg_manifest_commit_scopes(
                crate::scope::store::pg::part_manifest::SiftPgManifestCommitScopesArgs {
                    rel,
                    upd: refs,
                    nupd: nrefs,
                    exp: expect,
                    release: release.as_ptr(),
                    nrelease: release.len() as i32,
                    applied_out: applied,
                    committed_out: committed,
                    err
                }
            ));
        }
        if !*applied {
            return release_made_inner(rel, opt_slice_mut(refs, nrefs as usize), nrefs, err);
        }
        SiftStatus::Ok
    }
}
pub(crate) struct SiftF2bHookReadinessEnvArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub(crate) base: *mut c_void,
    pub(crate) sum: *mut c_void,
    pub(crate) snap: *mut HostSnap,
    pub(crate) ser: &'a0 mut bool,
    pub(crate) mvcc: &'a1 mut bool,
    pub(crate) hm: &'a2 mut bool,
    pub(crate) ep: &'a3 mut u64,
    pub(crate) bo: &'a4 mut u32,
    pub(crate) so: &'a5 mut u32,
    pub(crate) inv: &'a6 mut u64,
    pub(crate) cid: &'a7 mut u32,
    pub(crate) scid: &'a8 mut u32,
}
pub(crate) unsafe fn sift_f2b_hook_readiness_env(
    SiftF2bHookReadinessEnvArgs {
        base,
        sum,
        snap,
        ser,
        mvcc,
        hm,
        ep,
        bo,
        so,
        inv,
        cid,
        scid,
    }: SiftF2bHookReadinessEnvArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        sift_pg_readiness_env(
            crate::scope::store::pg::store_metadata::SiftPgReadinessEnvArgs {
                base,
                sum,
                snap,
                ser,
                mvcc,
                hm,
                ep,
                bo,
                so,
                inv,
                cid,
                scid,
            },
        )
    };
}
pub(crate) use super::scan_storage::sift_rs_f2b_readiness_memo as sift_f2b_hook_base_readiness;
use super::slot_abi::CPlanSnapshot;
pub(crate) unsafe fn sift_f2b_hook_readiness_eval_uncached(
    base: *mut c_void,
    sum: *mut c_void,
    snap: *mut HostSnap,
    st_out: &mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if sum.is_null() {
            return sift_pg_base_readiness_eval(base, snap, st_out, err);
        }
        if !sift_pg_index_ready_ok(sum.cast()) {
            *st_out = SIFT_SCOPE_STALE;
            return SiftStatus::Ok;
        }
        let storage = CSiftScopeStorage {
            base,
            summaries: sum,
            summary_gen: 0,
            build: core::ptr::null_mut(),
            publication_cost: 0,
        };
        let mut sref = CSiftManifestScopeRef::default();
        let mut hdr = SiftDerivedLinkHeader::default();
        let (mut found, mut has_ref) = (false, false);
        crate::try_status!(sift_pg_scope_am_ref_header(
            &storage,
            &mut sref,
            &mut hdr,
            &mut found,
            &mut has_ref,
            err
        ));
        if !has_ref {
            *st_out = if found && hdr.derived_state == SIFT_DERIVED_STALE {
                SIFT_SCOPE_STALE
            } else {
                SIFT_SCOPE_READY
            };
            return SiftStatus::Ok;
        }
        let mut pl_ptr = ptr::null();
        let st = sift_pg_plan_cache_get_plan(base.cast(), &mut pl_ptr, err);
        sift_pg_base::try_status!(st);
        if pl_ptr.is_null()
            || hdr.synced_base_manifest_version
                == (*pl_ptr.cast::<CPlanSnapshot>()).manifest_version
        {
            *st_out = SIFT_SCOPE_READY;
            return SiftStatus::Ok;
        }
        let pl = &*pl_ptr.cast::<CPlanSnapshot>();
        let (sc, old) = match crate::scope::store::types::enter_temp_mcxt_vac(
            sum.cast(),
            c"sift scope bridge check".as_ptr(),
            err,
        ) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut m: SiftScopeMetaC = FromZeros::new_zeroed();
        let mut ok = true;
        let mut status = sift_rs_f2b_scope_open_ref(
            sum.cast(),
            &sref,
            (&raw mut m).cast(),
            SIFT_SMETA_OPEN_LAZY_TOPK,
            err,
        );
        if status == SiftStatus::Ok {
            if m.hdr.nparts > 0 {
                let nparts_base = pl.npartitions.max(0) as usize;
                let mut lg = Vec::new();
                for list in opt_slice(pl.partlists, nparts_base) {
                    for j in 0..(list.nparts.max(0) as usize) {
                        lg.push((*list.parts.add(j)).part_gen);
                    }
                }
                let mut mg = Vec::with_capacity(m.hdr.nparts as usize);
                for i in 0..m.hdr.nparts {
                    let mut pe = SiftScopePartMapEntryC::default();
                    status = sift_f2a_scope_part_at((&raw const m), i, &mut pe, err);
                    if status != SiftStatus::Ok {
                        break;
                    }
                    mg.push(pe.part_gen);
                }
                if status == SiftStatus::Ok {
                    let mut ret = vec![0u64; m.hdr.nparts as usize];
                    let mut nret = 0u32;
                    let has_ret = sift_rs_f2b_readiness_retired(
                        &lg,
                        opt_slice(mg.as_ptr(), m.hdr.nparts as usize),
                        pl.npartitions,
                        ret.as_mut_ptr(),
                        &mut nret,
                    );
                    if has_ret {
                        let cap = (lg.len() as u32).max(1);
                        let (mut live, mut nm, mut cov) = (
                            CGenMap {
                                gen_arr: ptr::null_mut(),
                                val_arr: ptr::null_mut(),
                                mask: 0,
                                _pad: 0,
                            },
                            FromZeros::new_zeroed(),
                            FromZeros::new_zeroed(),
                        );
                        let mut ur = 0u64;
                        status = sift_pg_gen_map_init(&mut live, cap, err);
                        if status == SiftStatus::Ok {
                            for &g in &lg {
                                sift_pg_gen_map_put(&mut live, g, 0);
                            }
                            status = sift_pg_meta_map((&raw const m), &mut nm, err);
                        }
                        if status == SiftStatus::Ok {
                            status = sift_pg_gen_map_init(&mut cov, cap, err);
                        }
                        if status == SiftStatus::Ok {
                            status = sift_pg_bridge_coverage(
                                crate::scope::store::pg::bridge::scan::SiftPgBridgeCoverageArgs {
                                    base,
                                    ret: ret.as_ptr(),
                                    nret,
                                    live: &live,
                                    nm: &nm,
                                    cov: &mut cov,
                                    ur: &mut ur,
                                    ok_out: &mut ok,
                                    err,
                                },
                            );
                        }
                    }
                }
            }
            let _ = sift_rs_f2a_scope_meta_close(&mut m, err);
        }
        sift_pg_horizon_vac_end(sum.cast());
        let _ = sift_pg_mcxt_switch(old);
        let _ = sift_host_pg_mcxt_delete(sc, err);
        if status == SiftStatus::Ok {
            *st_out = if ok {
                SIFT_SCOPE_READY
            } else {
                SIFT_SCOPE_STALE
            };
        }
        status
    }
}
