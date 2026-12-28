use crate::c::{sift_host_alloc, sift_host_free, sift_host_realloc};
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePartMapEntryC, sift_f2a_scope_part_at};
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::scope::store::INVALID_BLOCK_NUMBER;
use crate::scope::store::Phase;
use crate::scope::store::bridge_rt::sift_f2s_lineage_has_consumers;
use crate::scope::store::hooks_exec::{
    SiftRsF2bLineageEvalLosslessArgs, SiftRsF2bLineagePruneEncodeArgs,
    sift_rs_f2b_lineage_eval_folded, sift_rs_f2b_lineage_eval_lossless,
    sift_rs_f2b_lineage_prune_encode,
};
use crate::scope::store::pack_open::{CSiftManifestScopeRef, sift_rs_f2b_scope_open_ref};
use crate::scope::store::pg::{
    SiftPgProbePreaggFloorArgs, SiftPgTransformAttachDraftArgs, SiftPgTransformHasFoldedCheckArgs,
    SiftPgTransformPrepareGenericArgs, sift_pg_collect_derived_list, sift_pg_collect_derived_oids,
    sift_pg_lineage_lock_try, sift_pg_lineage_unlock, sift_pg_probe_preagg_floor,
    sift_pg_transform_abort, sift_pg_transform_attach_draft, sift_pg_transform_find_lineage_ref,
    sift_pg_transform_has_folded_check, sift_pg_transform_prepare_generic,
    sift_pg_transform_prune_gens, sift_pg_transform_read_part_ev, sift_pg_transform_root_exists,
    sift_pg_transform_to_scope_log, sift_pg_visit_derived_summary,
};
use crate::scope::store::pg_leaf::{
    enter_temp_mcxt, sift_host_pg_mcxt_delete, sift_pg_manifest_new_gen, sift_pg_mcxt_switch,
    sift_pg_part_open, sift_pg_part_read_sec,
};
use crate::scope::store::prebuilt_lineage::{
    CSiftLineageFoldBuf, CSiftLineageFoldedRow, CSiftLineageLog, sift_f2s_lineage_free,
    sift_rs_f2b_commit_lineage_cas, sift_rs_f2b_foreach_summary, sift_rs_f2b_lineage_parse_bytes,
    sift_rs_f2b_lineage_prepare, sift_rs_f2b_lineage_read,
};
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::scan_storage::sift_rs_f2b_write_sections;
use crate::scope::store::storage_rt::sift_f2b_hook_release_made_quiet;
use crate::scope::store::types::{
    CSecInput, CSiftExtent, SiftPgManifestCommitScopesArgs, sift_pg_horizon_vac_begin,
    sift_pg_horizon_vac_end, sift_pg_manifest_commit_scopes, sift_pg_manifest_read_scopes,
    sift_pg_part_blocks,
};
use crate::scope::store::unnamed::sift_f2s_unnamed_named;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::{ptr, slice};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
use std::collections::HashSet;
const SEC_SCOPE_LINEAGE: u16 = 0x0419;
use crate::f2::consts::{
    SIFT_LINEAGE_F_FOLDED_DEL, SIFT_LINEAGE_F_FOLDED_DELTA, SIFT_LINEAGE_F_OVERFLOW,
    SIFT_SCOPE_LINEAGE_ORD,
};
use crate::f2::scope::common::{
    SIFT_SCOPEREF_ACTIVE, SIFT_SCOPEREF_LINEAGE, SIFT_SMETA_OPEN_LAZY_TOPK,
};
const SIFT_XFORM_F_DV_EXCISED: u32 = 1 << 4;
const SIFT_XFORM_F_DELTA_FOLDED: u32 = 1 << 5;
const SIFT_XFORM_F_ABORTED_REMOVED: u32 = 1 << 7;
/// Exact C ABI mirror of `SiftTransformPrepared` (72 bytes).
#[repr(C)]
struct CTransformPrepared {
    active: bool,
    _pad0: [u8; 7],
    sref: CSiftManifestScopeRef,
    _pad1: [u8; 16],
    old_ext: *mut CSiftExtent,
    nold_ext: i32,
    _pad2: [u8; 20],
}
/// Exact C ABI mirror of `SiftLineagePrepared` (80 bytes).
#[repr(C)]
struct CLineagePrepared {
    active: bool,
    _pad0: [u8; 7],
    xform: CTransformPrepared,
}
/// Exact C ABI mirror of `SiftManifestEdit` scope/release fields (384 bytes).
#[repr(C)]
struct CManifestEditPartial {
    _pad0: [u8; 272],
    release: *mut CSiftExtent,
    nrelease: i32,
    _pad1: [u8; 20],
    update_scopes: *mut CSiftManifestScopeRef,
    nupdate_scopes: i32,
    _pad2: [u8; 68],
}
const _: () = {
    assert!(size_of::<CTransformPrepared>() == 72);
    assert!(offset_of!(CTransformPrepared, sref) == 8);
    assert!(offset_of!(CTransformPrepared, old_ext) == 40);
    assert!(offset_of!(CTransformPrepared, nold_ext) == 48);
    assert!(size_of::<CLineagePrepared>() == 80);
    assert!(size_of::<CManifestEditPartial>() == 384);
    assert!(offset_of!(CManifestEditPartial, release) == 272);
    assert!(offset_of!(CManifestEditPartial, update_scopes) == 304);
};
pub(crate) unsafe fn sift_f2b_hook_fold_buf_grow(
    cx: *mut HostMemCtx,
    old: *mut CSiftLineageFoldedRow,
    bytes: usize,
    out: &mut *mut CSiftLineageFoldedRow,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let p = if old.is_null() {
            sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 0, false, err)
        } else {
            sift_host_realloc(old.cast(), ptr::null_mut(), bytes.max(1), err)
        };
        if p.is_null() {
            return SiftStatus::ErrOom;
        }
        *out = p.cast();
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_lineage_read_run(
    rel: *mut HostRel,
    log: *mut CSiftLineageLog,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        ptr::write_bytes(log, 0, 1);
        *ok_out = false;
        let mut from_xform = false;
        let rs = sift_pg_transform_to_scope_log(rel, log, &mut from_xform, err);
        if rs != SiftStatus::Ok || from_xform {
            if rs == SiftStatus::Ok {
                *ok_out = true;
            }
            return rs;
        }
        let (mut sref, mut found) = (CSiftManifestScopeRef::default(), false);
        let rs = sift_pg_transform_find_lineage_ref(rel, &mut sref, &mut found, err);
        if rs != SiftStatus::Ok || !found {
            return rs;
        }
        let mut pt = ptr::null_mut();
        crate::try_status!(sift_pg_part_open(
            rel,
            sref.header_blk,
            sref.meta_gen,
            0,
            &mut pt,
            err
        ));
        let (mut len, mut raw) = (0u64, ptr::null_mut());
        let rs = sift_pg_part_read_sec(rel, pt, SEC_SCOPE_LINEAGE, &mut len, &mut raw, err);
        if rs != SiftStatus::Ok || raw.is_null() {
            return rs;
        }
        let mut parsed = false;
        crate::try_status!(crate::guard::run_ffi(err, || {
            sift_rs_f2b_lineage_parse_bytes(raw.cast(), len, log, &mut parsed)
        }));
        if parsed {
            *ok_out = true;
        } else {
            sift_host_free(raw);
        }
        SiftStatus::Ok
    }
}
pub(crate) struct SiftF2bHookLineagePrepareRunArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) pid: u64,
    pub(crate) in_p: *const u8,
    pub(crate) st: usize,
    pub(crate) no: i32,
    pub(crate) o: *const c_void,
    pub(crate) nn: i32,
    pub(crate) pgo: bool,
    pub(crate) dd: u64,
    pub(crate) ad: u64,
    pub(crate) fd: bool,
    pub(crate) fb: *const CSiftLineageFoldBuf,
    pub(crate) pr: *mut c_void,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_lineage_prepare_run(
    SiftF2bHookLineagePrepareRunArgs {
        rel,
        pid,
        in_p,
        st,
        no,
        o,
        nn,
        pgo,
        dd,
        ad,
        fd,
        fb,
        pr,
        err,
    }: SiftF2bHookLineagePrepareRunArgs<'_>,
) -> SiftStatus {
    unsafe {
        ptr::write_bytes(pr.cast::<CLineagePrepared>(), 0, 1);
        if no <= 0 {
            return SiftStatus::Ok;
        }
        sift_pg_transform_prepare_generic(SiftPgTransformPrepareGenericArgs {
            rel,
            pid,
            in_p,
            st_sz: st,
            no,
            o,
            nn,
            pgo,
            dd,
            ad,
            fd,
            fb,
            pr: pr.cast(),
            err,
        })
    }
}
unsafe fn attach_prepared_to_edit(
    pr_ptr: *mut CLineagePrepared,
    ed_ptr: *mut CManifestEditPartial,
    re: *mut *mut c_void,
    nr: &mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (pr, ed) = (&mut *pr_ptr, &mut *ed_ptr);
        Phase::AttachPrepared.visit();
        if !pr.active {
            return SiftStatus::Ok;
        }
        if pr.xform.nold_ext > 0 {
            let (cur_n, add_n) = (*nr as usize, pr.xform.nold_ext as usize);
            let new_bytes = (cur_n + add_n) * size_of::<CSiftExtent>();
            let old_re = *re;
            let new_re = if old_re.is_null() {
                crate::f2::scope::store::common::host_alloc_cur(new_bytes, false, err)
            } else {
                sift_host_realloc(old_re, ptr::null_mut(), new_bytes, err)
            };
            if new_re.is_null() {
                return SiftStatus::ErrOom;
            }
            ptr::copy_nonoverlapping(
                pr.xform.old_ext,
                new_re.cast::<CSiftExtent>().add(cur_n),
                add_n,
            );
            *re = new_re;
            *nr = (cur_n + add_n) as i32;
        }
        ed.update_scopes = &mut pr.xform.sref;
        ed.nupdate_scopes = 1;
        ed.release = (*re).cast();
        ed.nrelease = *nr;
        SiftStatus::Ok
    }
}
pub(crate) struct SiftF2bHookLineageAttachRunArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) pid: u64,
    pub(crate) dr: *mut c_void,
    pub(crate) in_p: *const u8,
    pub(crate) st: usize,
    pub(crate) no: i32,
    pub(crate) o: *const c_void,
    pub(crate) nn: i32,
    pub(crate) pgo: bool,
    pub(crate) dd: u64,
    pub(crate) ad: u64,
    pub(crate) fd: bool,
    pub(crate) fb: *const CSiftLineageFoldBuf,
    pub(crate) pr: *mut c_void,
    pub(crate) ed: *mut c_void,
    pub(crate) re: *mut *mut c_void,
    pub(crate) nr: *mut i32,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_lineage_attach_run(
    SiftF2bHookLineageAttachRunArgs {
        rel,
        pid,
        dr,
        in_p,
        st,
        no,
        o,
        nn,
        pgo,
        dd,
        ad,
        fd,
        fb,
        pr,
        ed,
        re,
        nr,
        err,
    }: SiftF2bHookLineageAttachRunArgs<'_>,
) -> SiftStatus {
    unsafe {
        Phase::LineageAttachRun.visit();
        let populated = !dr.is_null() && *dr.cast::<bool>();
        let rs = if populated {
            ptr::write_bytes(pr.cast::<CLineagePrepared>(), 0, 1);
            sift_pg_transform_attach_draft(SiftPgTransformAttachDraftArgs {
                rel,
                pid,
                dr_raw: dr,
                in_p,
                st_sz: st,
                no,
                fb,
                pr: pr.cast(),
                err,
            })
        } else {
            sift_rs_f2b_lineage_prepare(SiftF2bHookLineagePrepareRunArgs {
                rel,
                pid,
                in_p,
                st,
                no,
                o,
                nn,
                pgo,
                dd,
                ad,
                fd,
                fb,
                pr,
                err,
            })
        };
        sift_pg_base::try_status!(rs);
        attach_prepared_to_edit(pr.cast(), ed.cast(), re, &mut *(nr), err)
    }
}
pub(crate) unsafe fn sift_f2b_hook_lineage_abort_run(
    rel: *mut HostRel,
    pr: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_transform_abort(rel, pr.cast(), err) }
}
pub(crate) unsafe fn sift_f2b_hook_lineage_has_folded_run(
    rel: *mut HostRel,
    ret: *const u64,
    nret: u32,
    donly: bool,
    rows: *mut u64,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = false;
        let (mut has_root, mut res) = (false, false);
        crate::try_status!(sift_pg_transform_has_folded_check(
            SiftPgTransformHasFoldedCheckArgs {
                rel,
                ret,
                nret,
                donly,
                rows,
                has_root_out: &mut has_root,
                res_out: &mut res,
                err
            }
        ));
        if has_root {
            *out = res;
            return SiftStatus::Ok;
        }
        let mut log = CSiftLineageLog::default();
        let mut got = false;
        crate::try_status!(crate::guard::run_ffi(err, || sift_rs_f2b_lineage_read(
            rel, &mut log, &mut got
        )));
        if got {
            let fm = if donly {
                SIFT_LINEAGE_F_FOLDED_DELTA
            } else {
                SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_FOLDED_DELTA | SIFT_LINEAGE_F_OVERFLOW
            };
            let v = sift_rs_f2b_lineage_eval_folded(
                opt_slice(ret, nret as usize),
                opt_slice(log.events, log.nevents as usize),
                fm,
                !rows.is_null(),
                rows,
            );
            *out = v;
            sift_f2s_lineage_free(&mut log);
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_lineage_retired_lossless_run(
    rel: *mut HostRel,
    d_ptr: *const CSiftF2PartDiff,
    pts_ptr: *const crate::scope::store::structs::CScopeParts,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let d = &*d_ptr;
        let nadd = d.nadded as usize;
        let mut add_g = Vec::with_capacity(nadd);
        let mut add_set = HashSet::with_capacity(nadd);
        for i in 0..nadd {
            let g = (*d.added.add(i)).part_gen;
            add_g.push(g);
            add_set.insert(g);
        }
        let mut xf_fl: Vec<u32> = Vec::new();
        let mut xf_off: Vec<u32> = Vec::new();
        let mut xf_len: Vec<u32> = Vec::new();
        let mut xf_sr: Vec<u64> = Vec::new();
        if !pts_ptr.is_null() {
            let pts = &*pts_ptr;
            for i in 0..((pts.n + pts.nadd).max(0) as usize) {
                let sl = &*pts.s.add(i);
                if !add_set.contains(&sl.part_gen) {
                    continue;
                }
                let mut pt = sl.part;
                if pt.is_null() && sl.d.header_blk != INVALID_BLOCK_NUMBER {
                    crate::try_status!(sift_pg_part_open(
                        rel,
                        sl.d.header_blk,
                        sl.d.part_gen,
                        0,
                        &mut pt,
                        err
                    ));
                }
                if pt.is_null() {
                    continue;
                }
                let (mut flags, mut nsrc, mut found) = (0u32, 0u32, false);
                let mut srcs = ptr::null_mut();
                crate::try_status!(sift_pg_transform_read_part_ev(
                    rel, pt, &mut flags, &mut srcs, &mut nsrc, &mut found, err,
                ));
                if !found {
                    continue;
                }
                xf_fl.push(flags);
                xf_off.push(xf_sr.len() as u32);
                xf_len.push(nsrc);
                if nsrc > 0 && !srcs.is_null() {
                    xf_sr.extend_from_slice(slice::from_raw_parts(srcs, nsrc as usize));
                    sift_host_free(srcs);
                }
            }
        }
        let mut log = CSiftLineageLog::default();
        let mut got_log = false;
        crate::try_status!(crate::guard::run_ffi(err, || {
            sift_rs_f2b_lineage_read(rel, &mut log, &mut got_log)
        }));
        let lf = SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_FOLDED_DELTA | SIFT_LINEAGE_F_OVERFLOW;
        let xl = SIFT_XFORM_F_DV_EXCISED | SIFT_XFORM_F_DELTA_FOLDED | SIFT_XFORM_F_ABORTED_REMOVED;
        let ok = sift_rs_f2b_lineage_eval_lossless(SiftRsF2bLineageEvalLosslessArgs {
            retired: opt_slice(d.retired, d.nretired as usize),
            added: opt_slice(add_g.as_ptr(), d.nadded as usize),
            xform_flags: &xf_fl,
            xform_src_offs: opt_slice(xf_off.as_ptr(), (xf_fl.len() as u32) as usize),
            xform_src_lens: opt_slice(xf_len.as_ptr(), (xf_fl.len() as u32) as usize),
            xform_srcs: &xf_sr,
            xform_bad_mask: xl,
            legacy_events: opt_slice(log.events, log.nevents as usize),
            legacy_bad_mask: lf,
        });
        sift_f2s_lineage_free(&mut log);
        *ok_out = ok;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_scope_dependents_run(
    rel: *mut HostRel,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_collect_derived_list(rel, false, out, err) }
}
pub(crate) unsafe fn sift_f2b_hook_foreach_summary_run(
    rel: *mut HostRel,
    func: Option<unsafe extern "C" fn(*const crate::cube::abi::SiftScopeMetaC, *mut c_void)>,
    arg: *mut c_void,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut refs, mut n) = (ptr::null_mut(), 0i32);
        crate::try_status!(sift_pg_manifest_read_scopes(rel, &mut refs, &mut n, err));
        let mut status = SiftStatus::Ok;
        for &r in opt_slice(refs, n.max(0) as usize) {
            if (r.flags & SIFT_SCOPEREF_ACTIVE) == 0 {
                continue;
            }
            let mut sm: SiftScopeMetaC = FromZeros::new_zeroed();
            status = sift_rs_f2b_scope_open_ref(
                rel,
                &r,
                (&raw mut sm).cast(),
                SIFT_SMETA_OPEN_LAZY_TOPK,
                err,
            );
            if status != SiftStatus::Ok {
                break;
            }
            if let Some(f) = func {
                f((&raw const sm), arg);
            }
            status = sift_rs_f2a_scope_meta_close(&mut sm, err);
            if status != SiftStatus::Ok {
                break;
            }
        }
        if !refs.is_null() {
            sift_host_free(refs);
        }
        sift_pg_base::try_status!(status);
        let (mut oids, mut noids) = (ptr::null_mut(), 0i32);
        crate::try_status!(sift_pg_collect_derived_oids(
            rel, false, &mut oids, &mut noids, err
        ));
        let mut ok = true;
        for i in 0..(noids.max(0) as usize) {
            let mut one_ok = false;
            let rs = sift_pg_visit_derived_summary(
                rel.cast(),
                *oids.add(i),
                func,
                arg,
                &mut one_ok,
                err,
            );
            if rs != SiftStatus::Ok {
                if !oids.is_null() {
                    sift_host_free(oids);
                }
                return rs;
            }
            if !one_ok {
                ok = false;
            }
        }
        if !oids.is_null() {
            sift_host_free(oids);
        }
        *ok_out = ok;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_commit_lineage_cas_run(
    rel: *mut HostRel,
    nr: *mut CSiftManifestScopeRef,
    or: *const CSiftManifestScopeRef,
    re: *mut c_void,
    nrel: i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut app = false;
        crate::try_status!(sift_pg_manifest_commit_scopes(
            SiftPgManifestCommitScopesArgs {
                rel,
                upd: nr,
                nupd: 1,
                exp: or,
                release: re.cast(),
                nrelease: nrel,
                applied_out: &mut app,
                committed_out: ptr::null_mut(),
                err
            }
        ));
        if !app && ((*nr).flags & SIFT_SCOPEREF_LINEAGE) != 0 {
            sift_f2b_hook_release_made_quiet(rel, nr, 1);
        }
        sift_f2s_unnamed_named(rel);
        SiftStatus::Ok
    }
}
unsafe extern "C" fn collect_summary_gens_cb(
    sm_ptr: *const crate::cube::abi::SiftScopeMetaC,
    arg: *mut c_void,
) {
    unsafe {
        let sm = &*sm_ptr;
        let set = &mut *arg.cast::<HashSet<u64>>();
        for i in 0..sm.hdr.nparts {
            let mut pe = SiftScopePartMapEntryC::default();
            pg_global::call(|eb| sift_f2a_scope_part_at(sm_ptr, i, &mut pe, eb));
            if pe.part_gen != 0 {
                set.insert(pe.part_gen);
            }
        }
    }
}
pub(crate) unsafe fn sift_f2b_hook_lineage_prune_run(
    rel: *mut HostRel,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if sift_f2s_lineage_has_consumers(rel.cast()) {
            return SiftStatus::Ok;
        }
        let (mut oref, mut found) = (CSiftManifestScopeRef::default(), false);
        let rs = sift_pg_transform_find_lineage_ref(rel, &mut oref, &mut found, err);
        if rs != SiftStatus::Ok || !found {
            return rs;
        }
        let (cx, ocx) = match enter_temp_mcxt(c"sift lineage prune".as_ptr(), err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut locked = false;
        let mut log = CSiftLineageLog::default();
        let status = lineage_prune_in_cx(rel, &oref, &mut locked, &mut log, err);
        {
            sift_f2s_lineage_free(&mut log);
            let _ = sift_pg_mcxt_switch(ocx.cast());
            let _ = sift_host_pg_mcxt_delete(cx.cast(), err);
            if locked {
                sift_pg_lineage_unlock(rel);
            }
        }
        status
    }
}
unsafe fn lineage_prune_in_cx(
    rel: *mut HostRel,
    oref: &CSiftManifestScopeRef,
    locked: &mut bool,
    log: &mut CSiftLineageLog,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut mver = u64::MAX;
        let mut mack = u64::MAX;
        let mut has_root = false;
        crate::try_status!(sift_pg_transform_root_exists(rel, &mut has_root, err));
        if has_root {
            let (mut oids, mut noids) = (ptr::null_mut(), 0i32);
            crate::try_status!(sift_pg_collect_derived_oids(
                rel, true, &mut oids, &mut noids, err
            ));
            for i in 0..(noids.max(0) as usize) {
                let (mut sv, mut ack) = (0u64, 0u64);
                let (mut hl, mut q, mut ok, mut warn) = (false, false, false, false);
                let rs = sift_pg_probe_preagg_floor(SiftPgProbePreaggFloorArgs {
                    base: rel.cast(),
                    oid: *oids.add(i),
                    sv_out: &mut sv,
                    ack_out: &mut ack,
                    hl_out: &mut hl,
                    q_out: &mut q,
                    ok_out: &mut ok,
                    err_warn_out: &mut warn,
                    err,
                });
                if rs != SiftStatus::Ok {
                    sift_pg_base::guard::free_opt(oids);
                    return rs;
                }
                if warn {
                    mver = 0;
                    mack = 0;
                } else if !q {
                    if ok {
                        mver = mver.min(sv);
                        if hl {
                            mack = mack.min(ack);
                        }
                    } else {
                        mver = 0;
                        mack = 0;
                    }
                }
            }
            sift_pg_base::guard::free_opt(oids);
        }
        let mut named: HashSet<u64> = HashSet::with_capacity(64);
        crate::try_status!(sift_pg_horizon_vac_begin(rel, err));
        let mut aok = false;
        let rs = sift_rs_f2b_foreach_summary(
            rel,
            Some(collect_summary_gens_cb),
            (&raw mut named).cast(),
            &mut aok,
            err,
        );
        sift_pg_horizon_vac_end(rel);
        if rs != SiftStatus::Ok || !aok {
            return rs;
        }
        if !sift_pg_lineage_lock_try(rel) {
            return SiftStatus::Ok;
        }
        *locked = true;
        if sift_f2s_lineage_has_consumers(rel.cast()) {
            return SiftStatus::Ok;
        }
        let mut root_now = false;
        crate::try_status!(sift_pg_transform_root_exists(rel, &mut root_now, err));
        let narr: Vec<u64> = named.into_iter().collect();
        if root_now {
            return sift_pg_transform_prune_gens(
                rel,
                narr.as_ptr(),
                narr.len() as u32,
                mver,
                mack,
                err,
            );
        }
        let mut got = false;
        let rs = crate::guard::run_ffi(err, || sift_rs_f2b_lineage_read(rel, log, &mut got));
        if rs != SiftStatus::Ok || !got || log.hdr.nevents == 0 {
            return rs;
        }
        let mut buf = ptr::null_mut();
        let (mut blen, mut nk) = (0u32, 0u32);
        crate::try_status!(sift_rs_f2b_lineage_prune_encode(
            SiftRsF2bLineagePruneEncodeArgs {
                named: &narr,
                hdr: &log.hdr,
                events: log.events,
                nev: u32::from(log.hdr.nevents),
                buf_out: &mut buf,
                len_out: &mut blen,
                kept_out: &mut nk,
                err
            }
        ));
        if nk < u32::from(log.hdr.nevents) {
            let (mut opt, mut re, mut nrel) = (ptr::null_mut(), ptr::null_mut(), 0i32);
            let rs = sift_pg_part_open(rel, oref.header_blk, oref.meta_gen, 0, &mut opt, err);
            sift_pg_base::try_status!(rs);
            crate::try_status!(sift_pg_part_blocks(opt, &mut nrel, &mut re, err));
            let mut nref = CSiftManifestScopeRef {
                scope_ord: SIFT_SCOPE_LINEAGE_ORD,
                header_blk: INVALID_BLOCK_NUMBER,
                ..CSiftManifestScopeRef::default()
            };
            if nk > 0 && !buf.is_null() {
                let mut gen_id = 0u64;
                crate::try_status!(sift_pg_manifest_new_gen(rel, 1, &mut gen_id, err));
                let sec = CSecInput::from_bytes(SEC_SCOPE_LINEAGE, buf.cast(), u64::from(blen));
                let rs = sift_rs_f2b_write_sections(
                    crate::scope::store::storage_rt::SiftF2bHookWriteSectionsRunArgs {
                        rel,
                        ord: i32::from(SIFT_SCOPE_LINEAGE_ORD),
                        sec: &raw const sec,
                        nsec: 1,
                        gen_id,
                        nkeys: nk,
                        part: ptr::null_mut(),
                        out: &mut nref,
                        err,
                    },
                );
                sift_host_free(buf);
                sift_pg_base::try_status!(rs);
                nref.flags = SIFT_SCOPEREF_LINEAGE;
            }
            return sift_rs_f2b_commit_lineage_cas(rel, &mut nref, oref, re.cast(), nrel, err);
        }
        SiftStatus::Ok
    }
}
