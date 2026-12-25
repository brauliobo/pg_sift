//! Pure-Rust storage ref/write/commit and readiness runtime orchestration
//! (replaces `src/host_pg/f2_scope_pg_storage.c` part 2).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::caps::SiftDerivedLinkHeader;

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2a_cube_ffi::abi::{SiftScopeMetaC, SiftScopePartMapEntryC, sift_f2a_scope_part_at};
use crate::f2a_cube_ffi::object::sift_rs_f2a_scope_meta_close;

use super::cfg_hooks_ffi::{
    F2bScopeRefIdC, sift_rs_f2b_scope_refs_cas_match, sift_rs_f2b_scope_refs_superseded,
};
use super::cow_root_ffi::sift_rs_f2b_scope_part_blocks;
use super::hooks_exec2_ffi::sift_rs_f2b_readiness_retired;
use super::misc_utils::sift_f2s_unnamed_named;
use super::pack_open::{CSiftManifestScopeRef, sift_f2_scope_ref, sift_rs_f2b_scope_open_ref};
use super::pg_leaf::{
    sift_host_pg_mcxt_delete, sift_pg_maint_objects, sift_pg_mcxt_switch, sift_pg_part_open,
};
use super::scan_storage_ffi::{CSiftScopeStorage, sift_rs_f2b_readiness_memo};
use super::scope_io_api::sift_f2s_unnamed_written;
use super::store_structs::{
    CGenMap, CSiftExtent, CSiftSecInput, sift_pg_base_readiness_eval, sift_pg_bridge_coverage,
    sift_pg_bulk_run_eligible, sift_pg_f2_gate, sift_pg_fsm_note_orphans, sift_pg_fsm_release,
    sift_pg_gen_map_init, sift_pg_gen_map_put, sift_pg_hold_interrupts, sift_pg_horizon_vac_begin,
    sift_pg_horizon_vac_end, sift_pg_index_ready_ok, sift_pg_manifest_commit_scopes,
    sift_pg_manifest_read_scopes, sift_pg_meta_map, sift_pg_part_write_scope,
    sift_pg_plan_cache_get, sift_pg_plan_cache_get_plan, sift_pg_readiness_env,
    sift_pg_scope_am_owner, sift_pg_scope_am_ref, sift_pg_scope_am_ref_header,
};

const SEC_SCOPE_ROOT: u16 = 0x0413;
const SEC_SCOPE_CHUNK: u16 = 0x0414;
const SIFT_SCOPEREF_ACTIVE: u8 = 1;
const SIFT_SCOPEREF_HELD: u8 = 7;
const SIFT_DERIVED_STALE: u8 = 4;
const SIFT_SCOPE_READY: i32 = 0;
const SIFT_SCOPE_STALE: i32 = 1;
const SIFT_SMETA_OPEN_LAZY_TOPK: u32 = 1;

pub(crate) use super::scan_rt::{
    sift_f2b_hook_capture_run, sift_f2b_hook_cursor_begin_pass_run, sift_f2b_hook_cursor_close_run,
    sift_f2b_hook_cursor_find_run, sift_f2b_hook_cursor_part_run, sift_f2b_hook_cursor_source,
    sift_f2b_hook_scan_run, sift_f2b_hook_snapshot_run,
};

/* ---- 3. Storage / commit / readiness hooks (replaces f2_scope_pg_storage.c part 2) ---- */

pub(crate) unsafe fn sift_f2b_hook_storage_ref_run(
    st_ptr: *const CSiftScopeStorage,
    base: *const c_void,
    ord: i32,
    out: *mut *const CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { &*st_ptr };
    if unsafe { sift_pg_scope_am_owner(st_ptr) } != st.base {
        let r = unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                size_of::<CSiftManifestScopeRef>(),
                0,
                true,
                err,
            )
        }
        .cast::<CSiftManifestScopeRef>();
        if r.is_null() {
            return SiftStatus::ErrOom;
        }
        let mut found = false;
        let rs = unsafe { sift_pg_scope_am_ref(st_ptr, r, &mut found, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        unsafe {
            *out = if found && (st.summary_gen == 0 || (*r).meta_gen == st.summary_gen) {
                r
            } else {
                ptr::null()
            };
        }
        return SiftStatus::Ok;
    }
    let pl = if st.base == st.summaries && !base.is_null() {
        base
    } else {
        let mut p: *const c_void = ptr::null();
        let rs = unsafe { sift_pg_plan_cache_get(st.summaries, &mut p, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        p
    };
    unsafe { *out = sift_f2_scope_ref(pl, ord) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_storage_open_ref(
    sum: *mut c_void,
    sref: *const CSiftManifestScopeRef,
    m: *mut c_void,
    f: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_f2b_scope_open_ref(sum, sref, m, f, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_write_sections_run(
    rel: *mut c_void,
    ord: i32,
    sec: *const c_void,
    nsec: i32,
    gen_id: u64,
    nkeys: u32,
    part: *mut c_void,
    out: *mut CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sec0 = unsafe { &*sec.cast::<CSiftSecInput>() };
    let bulk_tail = unsafe { sift_pg_bulk_run_eligible(rel) }
        || (sec0.tag != SEC_SCOPE_ROOT && sec0.tag != SEC_SCOPE_CHUNK);
    unsafe { sift_f2s_unnamed_written(rel) };
    let mut d: CSiftPartDesc = unsafe { core::mem::zeroed() };
    let st = unsafe {
        sift_pg_part_write_scope(rel, gen_id, sec.cast(), nsec, nkeys, bulk_tail, &mut d, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if !part.is_null() {
        unsafe { ptr::write(part.cast::<CSiftPartDesc>(), d) };
    }
    unsafe {
        sift_pg_maint_objects(d.nbytes);
        *out = CSiftManifestScopeRef {
            scope_ord: ord as u16,
            flags: SIFT_SCOPEREF_ACTIVE,
            pad: 0,
            header_blk: d.header_blk,
            meta_gen: gen_id,
        };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_read_manifest_scopes(
    rel: *mut c_void,
    old: *mut *mut CSiftManifestScopeRef,
    n: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_manifest_read_scopes(rel, old, n, err) }
}

unsafe fn refs_extents(
    rel: *mut c_void,
    refs: &[CSiftManifestScopeRef],
    keep: Option<&[CSiftManifestScopeRef]>,
    err: *mut SiftErrBuf,
) -> Result<Vec<CSiftExtent>, SiftStatus> {
    let mut out = Vec::new();
    for (i, r) in refs.iter().enumerate() {
        if (r.flags & SIFT_SCOPEREF_HELD) == 0 {
            continue;
        }
        let mut rp: *mut c_void = ptr::null_mut();
        let st = unsafe { sift_pg_part_open(rel, r.header_blk, r.meta_gen, 0, &mut rp, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let kp = if let Some(ks) = keep {
            let mut kptr: *mut c_void = ptr::null_mut();
            let st = unsafe {
                sift_pg_part_open(rel, ks[i].header_blk, ks[i].meta_gen, 0, &mut kptr, err)
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            kptr
        } else {
            ptr::null_mut()
        };
        let mut e: *mut c_void = ptr::null_mut();
        let mut nb = 0i32;
        let st = unsafe {
            sift_rs_f2b_scope_part_blocks(rel, rp, kp, keep.is_none(), &mut nb, &mut e, err)
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if nb > 0 {
            out.extend_from_slice(unsafe {
                slice::from_raw_parts(e.cast::<CSiftExtent>(), nb as usize)
            });
        }
        if !e.is_null() {
            unsafe { sift_host_free(e) };
        }
    }
    Ok(out)
}

unsafe fn release_made_inner(
    rel: *mut c_void,
    refs: *mut CSiftManifestScopeRef,
    nr: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sl = if nr > 0 && !refs.is_null() {
        unsafe { slice::from_raw_parts_mut(refs, nr as usize) }
    } else {
        &mut []
    };
    let made = match unsafe { refs_extents(rel, sl, None, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    for r in sl.iter_mut() {
        r.flags = 0;
    }
    if !made.is_empty() {
        return unsafe { sift_pg_fsm_release(rel, made.as_ptr(), made.len() as i32, 0, err) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_release_made_quiet(
    rel: *mut c_void,
    refs: *mut CSiftManifestScopeRef,
    nr: i32,
) {
    let mut eb = SiftErrBuf::zeroed();
    if unsafe { release_made_inner(rel, refs, nr, &mut eb) } != SiftStatus::Ok {
        unsafe { sift_pg_fsm_note_orphans(rel) };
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
    rel: *mut c_void,
    refs: *mut CSiftManifestScopeRef,
    nrefs: i32,
    committed: *mut bool,
    rel_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut old: *mut CSiftManifestScopeRef = ptr::null_mut();
    let mut nold = 0i32;
    let st = unsafe { sift_pg_manifest_read_scopes(rel, &mut old, &mut nold, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut release: Vec<CSiftExtent> = Vec::new();
    if nold > 0 && nrefs > 0 {
        let osl = unsafe { slice::from_raw_parts(old, nold as usize) };
        let nsl = unsafe { slice::from_raw_parts(refs, nrefs as usize) };
        let oid = to_ref_ids(osl);
        let nid = to_ref_ids(nsl);
        let mut oi = vec![0u32; osl.len()];
        let mut ni = vec![0u32; osl.len()];
        let np = unsafe {
            sift_rs_f2b_scope_refs_superseded(
                oid.as_ptr(),
                oid.len() as u32,
                nid.as_ptr(),
                nid.len() as u32,
                SIFT_SCOPEREF_HELD,
                oi.as_mut_ptr(),
                ni.as_mut_ptr(),
            )
        };
        for k in 0..(np as usize) {
            let o = osl[oi[k] as usize];
            let n = nsl[ni[k] as usize];
            let (mut op, mut np_p) = (ptr::null_mut(), ptr::null_mut());
            let st = unsafe { sift_pg_part_open(rel, o.header_blk, o.meta_gen, 0, &mut op, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let st = unsafe { sift_pg_part_open(rel, n.header_blk, n.meta_gen, 0, &mut np_p, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut e: *mut c_void = ptr::null_mut();
            let mut nb = 0i32;
            let st = unsafe {
                sift_rs_f2b_scope_part_blocks(rel, op, np_p, false, &mut nb, &mut e, err)
            };
            if st != SiftStatus::Ok {
                return st;
            }
            if nb > 0 {
                release.extend_from_slice(unsafe {
                    slice::from_raw_parts(e.cast::<CSiftExtent>(), nb as usize)
                });
            }
            if !e.is_null() {
                unsafe { sift_host_free(e) };
            }
        }
    }
    let st = unsafe { sift_pg_f2_gate(1, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let st = unsafe {
        sift_pg_manifest_commit_scopes(
            rel,
            refs,
            nrefs,
            ptr::null(),
            release.as_ptr(),
            release.len() as i32,
            ptr::null_mut(),
            committed,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        sift_f2s_unnamed_named(rel);
        *rel_out = !release.is_empty();
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_commit_scopes_cas_run(
    rel: *mut c_void,
    refs: *mut CSiftManifestScopeRef,
    expect: *const CSiftManifestScopeRef,
    nrefs: i32,
    app_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut applied = false;
    let mut committed = false;
    let st = unsafe {
        commit_scopes_cas_inner(rel, refs, expect, nrefs, &mut applied, &mut committed, err)
    };
    if st != SiftStatus::Ok {
        unsafe {
            sift_pg_hold_interrupts(true);
            if !(committed && applied) {
                sift_f2b_hook_release_made_quiet(rel, refs, nrefs);
                sift_pg_fsm_note_orphans(rel);
            }
            sift_pg_hold_interrupts(false);
        }
        return st;
    }
    unsafe {
        sift_f2s_unnamed_named(rel);
        *app_out = applied;
    }
    SiftStatus::Ok
}

unsafe fn commit_scopes_cas_inner(
    rel: *mut c_void,
    refs: *mut CSiftManifestScopeRef,
    expect: *const CSiftManifestScopeRef,
    nrefs: i32,
    applied: &mut bool,
    committed: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { sift_pg_horizon_vac_begin(rel, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut cur: *mut CSiftManifestScopeRef = ptr::null_mut();
    let mut ncur = 0i32;
    let mut st = unsafe { sift_pg_manifest_read_scopes(rel, &mut cur, &mut ncur, err) };
    let mut matched = false;
    let mut release: Vec<CSiftExtent> = Vec::new();
    if st == SiftStatus::Ok {
        let opt_s = |p: *const CSiftManifestScopeRef, n: i32| -> &[CSiftManifestScopeRef] {
            if n > 0 && !p.is_null() {
                unsafe { slice::from_raw_parts(p, n as usize) }
            } else {
                &[]
            }
        };
        let (csl, esl, rsl) = (opt_s(cur, ncur), opt_s(expect, nrefs), opt_s(refs, nrefs));
        let cid = to_ref_ids(csl);
        let eid = to_ref_ids(esl);
        matched = unsafe {
            sift_rs_f2b_scope_refs_cas_match(
                cid.as_ptr(),
                cid.len() as u32,
                eid.as_ptr(),
                eid.len() as u32,
            )
        };
        if !cur.is_null() {
            unsafe { sift_host_free(cur.cast()) };
        }
        if matched {
            match unsafe { refs_extents(rel, esl, Some(rsl), err) } {
                Ok(v) => release = v,
                Err(e) => st = e,
            }
        }
    }
    unsafe { sift_pg_horizon_vac_end(rel) };
    if st != SiftStatus::Ok {
        return st;
    }
    if matched {
        *applied = true;
        let st = unsafe { sift_pg_f2_gate(1, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let st = unsafe {
            sift_pg_manifest_commit_scopes(
                rel,
                refs,
                nrefs,
                expect,
                release.as_ptr(),
                release.len() as i32,
                applied,
                committed,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    if !*applied {
        return unsafe { release_made_inner(rel, refs, nrefs, err) };
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_readiness_env(
    base: *mut c_void,
    sum: *mut c_void,
    snap: *mut c_void,
    ser: *mut bool,
    mvcc: *mut bool,
    hm: *mut bool,
    ep: *mut u64,
    bo: *mut u32,
    so: *mut u32,
    inv: *mut u64,
    cid: *mut u32,
    scid: *mut u32,
) {
    unsafe { sift_pg_readiness_env(base, sum, snap, ser, mvcc, hm, ep, bo, so, inv, cid, scid) };
}

pub(crate) unsafe fn sift_f2b_hook_base_readiness(
    base: *mut c_void,
    snap: *mut c_void,
    st_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_f2b_readiness_memo(base, snap, st_out, err) }
}

use super::w5a_structs::CPlanSnapshot;

pub(crate) unsafe fn sift_f2b_hook_readiness_eval_uncached(
    base: *mut c_void,
    sum: *mut c_void,
    snap: *mut c_void,
    st_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if sum.is_null() {
        return unsafe { sift_pg_base_readiness_eval(base, snap, st_out, err) };
    }
    if !unsafe { sift_pg_index_ready_ok(sum) } {
        unsafe { *st_out = SIFT_SCOPE_STALE };
        return SiftStatus::Ok;
    }
    let storage = CSiftScopeStorage {
        base,
        summaries: sum,
        summary_gen: 0,
        rest: [0; 2],
    };
    let mut sref = CSiftManifestScopeRef::default();
    let mut hdr: SiftDerivedLinkHeader = unsafe { core::mem::zeroed() };
    let (mut found, mut has_ref) = (false, false);
    let st = unsafe {
        sift_pg_scope_am_ref_header(&storage, &mut sref, &mut hdr, &mut found, &mut has_ref, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if !has_ref {
        unsafe {
            *st_out = if found && hdr.derived_state == SIFT_DERIVED_STALE {
                SIFT_SCOPE_STALE
            } else {
                SIFT_SCOPE_READY
            };
        }
        return SiftStatus::Ok;
    }
    let mut pl_ptr: *const c_void = ptr::null();
    let st = unsafe { sift_pg_plan_cache_get_plan(base, &mut pl_ptr, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if pl_ptr.is_null()
        || hdr.synced_base_manifest_version
            == unsafe { (*pl_ptr.cast::<CPlanSnapshot>()).manifest_version }
    {
        unsafe { *st_out = SIFT_SCOPE_READY };
        return SiftStatus::Ok;
    }
    let pl = unsafe { &*pl_ptr.cast::<CPlanSnapshot>() };
    let (sc, old) = match unsafe {
        super::store_structs::enter_temp_mcxt_vac(sum, c"sift scope bridge check".as_ptr(), err)
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut m: SiftScopeMetaC = unsafe { core::mem::zeroed() };
    let mut ok = true;
    let mut status = unsafe {
        sift_rs_f2b_scope_open_ref(
            sum,
            &sref,
            (&raw mut m).cast(),
            SIFT_SMETA_OPEN_LAZY_TOPK,
            err,
        )
    };
    if status == SiftStatus::Ok {
        if m.hdr.nparts > 0 {
            let nparts_base = pl.npartitions.max(0) as usize;
            let mut lg = Vec::new();
            for k in 0..nparts_base {
                let list = unsafe { &*pl.partlists.add(k) };
                for j in 0..(list.nparts.max(0) as usize) {
                    lg.push(unsafe { (*list.parts.add(j)).part_gen });
                }
            }
            let mut mg = Vec::with_capacity(m.hdr.nparts as usize);
            for i in 0..m.hdr.nparts {
                let mut pe: SiftScopePartMapEntryC = unsafe { core::mem::zeroed() };
                status = unsafe { sift_f2a_scope_part_at((&raw const m).cast(), i, &mut pe, err) };
                if status != SiftStatus::Ok {
                    break;
                }
                mg.push(pe.part_gen);
            }
            if status == SiftStatus::Ok {
                let mut ret = vec![0u64; m.hdr.nparts as usize];
                let mut nret = 0u32;
                let has_ret = unsafe {
                    sift_rs_f2b_readiness_retired(
                        lg.as_ptr(),
                        lg.len() as u32,
                        mg.as_ptr(),
                        m.hdr.nparts,
                        pl.npartitions,
                        ret.as_mut_ptr(),
                        &mut nret,
                    )
                };
                if has_ret {
                    let cap = (lg.len() as u32).max(1);
                    let (mut live, mut nm, mut cov) = (
                        CGenMap {
                            gen_arr: ptr::null_mut(),
                            val_arr: ptr::null_mut(),
                            mask: 0,
                            _pad: 0,
                        },
                        CGenMap {
                            gen_arr: ptr::null_mut(),
                            val_arr: ptr::null_mut(),
                            mask: 0,
                            _pad: 0,
                        },
                        CGenMap {
                            gen_arr: ptr::null_mut(),
                            val_arr: ptr::null_mut(),
                            mask: 0,
                            _pad: 0,
                        },
                    );
                    let mut ur = 0u64;
                    status = unsafe { sift_pg_gen_map_init(&mut live, cap, err) };
                    if status == SiftStatus::Ok {
                        for &g in &lg {
                            unsafe { sift_pg_gen_map_put(&mut live, g, 0) };
                        }
                        status = unsafe { sift_pg_meta_map((&raw const m).cast(), &mut nm, err) };
                    }
                    if status == SiftStatus::Ok {
                        status = unsafe { sift_pg_gen_map_init(&mut cov, cap, err) };
                    }
                    if status == SiftStatus::Ok {
                        status = unsafe {
                            sift_pg_bridge_coverage(
                                base,
                                ret.as_ptr(),
                                nret,
                                &live,
                                &nm,
                                &mut cov,
                                &mut ur,
                                &mut ok,
                                err,
                            )
                        };
                    }
                }
            }
        }
        let _ = unsafe { sift_rs_f2a_scope_meta_close(&mut m, err) };
    }
    unsafe { sift_pg_horizon_vac_end(sum) };
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    let _ = unsafe { sift_host_pg_mcxt_delete(sc.cast(), err) };
    if status == SiftStatus::Ok {
        unsafe {
            *st_out = if ok {
                SIFT_SCOPE_READY
            } else {
                SIFT_SCOPE_STALE
            }
        };
    }
    status
}
