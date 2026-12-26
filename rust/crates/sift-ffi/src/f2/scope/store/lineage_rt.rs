//! Pure-Rust scope lineage read/prepare/attach/abort/folded/lossless/prune
//! runtime orchestration (replaces 100% of `src/host_pg/f2_scope_pg_lineage.c`).

use super::pg_host::{
    sift_pg_collect_derived_list, sift_pg_collect_derived_oids, sift_pg_lineage_lock_try,
    sift_pg_lineage_unlock, sift_pg_probe_preagg_floor, sift_pg_transform_abort,
    sift_pg_transform_attach_draft, sift_pg_transform_find_lineage_ref,
    sift_pg_transform_has_folded_check, sift_pg_transform_prepare_generic,
    sift_pg_transform_prune_gens, sift_pg_transform_read_part_ev, sift_pg_transform_root_exists,
    sift_pg_transform_to_scope_log, sift_pg_visit_derived_summary,
};
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;
use std::collections::HashSet;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_realloc};
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePartMapEntryC, sift_f2a_scope_part_at};
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::INVALID_BLOCK_NUMBER;
use super::bridge_rt::sift_f2s_lineage_has_consumers;
use super::dims_lin_rt::sift_pg_phase_visit_lin;
use super::hooks_exec::{
    sift_rs_f2b_lineage_eval_folded, sift_rs_f2b_lineage_eval_lossless,
    sift_rs_f2b_lineage_prune_encode,
};
use super::misc_utils::sift_f2s_unnamed_named;
use super::pack_open::{CSiftManifestScopeRef, sift_rs_f2b_scope_open_ref};
use super::pg_leaf::{
    enter_temp_mcxt, sift_host_pg_mcxt_delete, sift_pg_manifest_new_gen, sift_pg_mcxt_switch,
    sift_pg_part_open, sift_pg_part_read_sec,
};
use super::prebuilt_lineage::{
    CSiftLineageFoldBuf, CSiftLineageFoldedRow, CSiftLineageLog, sift_f2s_lineage_free,
    sift_rs_f2b_commit_lineage_cas, sift_rs_f2b_foreach_summary, sift_rs_f2b_lineage_parse_bytes,
    sift_rs_f2b_lineage_prepare, sift_rs_f2b_lineage_read,
};
use super::refresh_budget::CSiftF2PartDiff;
use super::scan_storage::sift_rs_f2b_write_sections;
use super::storage_rt::sift_f2b_hook_release_made_quiet;
use super::store_structs::{
    CSiftExtent, CSiftSecInput, sift_pg_horizon_vac_begin, sift_pg_horizon_vac_end,
    sift_pg_manifest_commit_scopes, sift_pg_manifest_read_scopes, sift_pg_part_blocks,
};
use super::structs::CScopeParts;

const SEC_SCOPE_LINEAGE: u16 = 0x0419;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_LINEAGE_F_FOLDED_DEL;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_LINEAGE_F_FOLDED_DELTA;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_LINEAGE_F_OVERFLOW;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_SCOPE_LINEAGE_ORD;
use crate::f2::scope::common::SIFT_SCOPEREF_ACTIVE;
use crate::f2::scope::common::SIFT_SCOPEREF_LINEAGE;
use crate::f2::scope::common::SIFT_SMETA_OPEN_LAZY_TOPK;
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
    out: *mut *mut CSiftLineageFoldedRow,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = if old.is_null() {
        unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 0, false, err) }
    } else {
        unsafe { sift_host_realloc(old.cast(), ptr::null_mut(), bytes.max(1), err) }
    };
    if p.is_null() {
        return SiftStatus::ErrOom;
    }
    unsafe { *out = p.cast() };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_lineage_read_run(
    rel: *mut c_void,
    log: *mut CSiftLineageLog,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        ptr::write_bytes(log, 0, 1);
        *ok_out = false;
    }
    let mut from_xform = false;
    let rs = unsafe { sift_pg_transform_to_scope_log(rel, log, &mut from_xform, err) };
    if rs != SiftStatus::Ok || from_xform {
        if rs == SiftStatus::Ok {
            unsafe { *ok_out = true };
        }
        return rs;
    }
    let mut sref = CSiftManifestScopeRef::default();
    let mut found = false;
    let rs = unsafe { sift_pg_transform_find_lineage_ref(rel, &mut sref, &mut found, err) };
    if rs != SiftStatus::Ok || !found {
        return rs;
    }
    let mut pt: *mut c_void = ptr::null_mut();
    let rs = unsafe { sift_pg_part_open(rel, sref.header_blk, sref.meta_gen, 0, &mut pt, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let mut len = 0u64;
    let mut raw: *mut c_char = ptr::null_mut();
    let rs = unsafe { sift_pg_part_read_sec(rel, pt, SEC_SCOPE_LINEAGE, &mut len, &mut raw, err) };
    if rs != SiftStatus::Ok || raw.is_null() {
        return rs;
    }
    let mut parsed = false;
    let rs = unsafe { sift_rs_f2b_lineage_parse_bytes(raw.cast(), len, log, &mut parsed, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    if parsed {
        unsafe { *ok_out = true };
    } else {
        unsafe { sift_host_free(raw.cast()) };
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_lineage_prepare_run(
    rel: *mut c_void,
    pid: u64,
    in_p: *const u8,
    st: usize,
    no: i32,
    o: *const c_void,
    nn: i32,
    pgo: bool,
    dd: u64,
    ad: u64,
    fd: bool,
    fb: *const CSiftLineageFoldBuf,
    pr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { ptr::write_bytes(pr.cast::<CLineagePrepared>(), 0, 1) };
    if no <= 0 {
        return SiftStatus::Ok;
    }
    unsafe {
        sift_pg_transform_prepare_generic(
            rel, pid, in_p, st, no, o, nn, pgo, dd, ad, fd, fb, pr, err,
        )
    }
}

unsafe fn attach_prepared_to_edit(
    pr_ptr: *mut c_void,
    ed_ptr: *mut c_void,
    re: *mut *mut c_void,
    nr: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let pr = unsafe { &mut *pr_ptr.cast::<CLineagePrepared>() };
    let ed = unsafe { &mut *ed_ptr.cast::<CManifestEditPartial>() };
    unsafe { sift_pg_phase_visit_lin(3) };
    if !pr.active {
        return SiftStatus::Ok;
    }
    if pr.xform.nold_ext > 0 {
        let cur_n = unsafe { *nr } as usize;
        let add_n = pr.xform.nold_ext as usize;
        let new_bytes = (cur_n + add_n) * size_of::<CSiftExtent>();
        let old_re = unsafe { *re };
        let new_re = if old_re.is_null() {
            unsafe { crate::f2::scope::store::common::host_alloc_cur(new_bytes, false, err) }
        } else {
            unsafe { sift_host_realloc(old_re, ptr::null_mut(), new_bytes, err) }
        };
        if new_re.is_null() {
            return SiftStatus::ErrOom;
        }
        unsafe {
            ptr::copy_nonoverlapping(
                pr.xform.old_ext,
                new_re.cast::<CSiftExtent>().add(cur_n),
                add_n,
            );
            *re = new_re;
            *nr = (cur_n + add_n) as i32;
        }
    }
    ed.update_scopes = &mut pr.xform.sref;
    ed.nupdate_scopes = 1;
    ed.release = unsafe { (*re).cast() };
    ed.nrelease = unsafe { *nr };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_lineage_attach_run(
    rel: *mut c_void,
    pid: u64,
    dr: *mut c_void,
    in_p: *const u8,
    st: usize,
    no: i32,
    o: *const c_void,
    nn: i32,
    pgo: bool,
    dd: u64,
    ad: u64,
    fd: bool,
    fb: *const CSiftLineageFoldBuf,
    pr: *mut c_void,
    ed: *mut c_void,
    re: *mut *mut c_void,
    nr: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_phase_visit_lin(4) };
    let populated = !dr.is_null() && unsafe { *dr.cast::<bool>() };
    let rs = if populated {
        unsafe {
            ptr::write_bytes(pr.cast::<CLineagePrepared>(), 0, 1);
            sift_pg_transform_attach_draft(rel, pid, dr, in_p, st, no, fb, pr, err)
        }
    } else {
        unsafe {
            sift_rs_f2b_lineage_prepare(rel, pid, in_p, st, no, o, nn, pgo, dd, ad, fd, fb, pr, err)
        }
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    unsafe { attach_prepared_to_edit(pr, ed, re, nr, err) }
}

pub(crate) unsafe fn sift_f2b_hook_lineage_abort_run(
    rel: *mut c_void,
    pr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_transform_abort(rel, pr, err) }
}

pub(crate) unsafe fn sift_f2b_hook_lineage_has_folded_run(
    rel: *mut c_void,
    ret: *const u64,
    nret: u32,
    donly: bool,
    rows: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = false };
    let (mut has_root, mut res) = (false, false);
    let rs = unsafe {
        sift_pg_transform_has_folded_check(
            rel,
            ret,
            nret,
            donly,
            rows,
            &mut has_root,
            &mut res,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    if has_root {
        unsafe { *out = res };
        return SiftStatus::Ok;
    }
    let mut log: CSiftLineageLog = unsafe { core::mem::zeroed() };
    let mut got = false;
    let rs = unsafe { sift_rs_f2b_lineage_read(rel, &mut log, &mut got, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    if got {
        let fm = if donly {
            SIFT_LINEAGE_F_FOLDED_DELTA
        } else {
            SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_FOLDED_DELTA | SIFT_LINEAGE_F_OVERFLOW
        };
        let v = unsafe {
            sift_rs_f2b_lineage_eval_folded(
                ret,
                nret,
                log.events,
                log.nevents,
                fm,
                !rows.is_null(),
                rows,
            )
        };
        unsafe {
            *out = v;
            sift_f2s_lineage_free(&mut log);
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_lineage_retired_lossless_run(
    rel: *mut c_void,
    d_ptr: *const CSiftF2PartDiff,
    pts_ptr: *const c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let d = unsafe { &*d_ptr };
    let nadd = d.nadded as usize;
    let mut add_g = Vec::with_capacity(nadd);
    let mut add_set = HashSet::with_capacity(nadd);
    for i in 0..nadd {
        let g = unsafe { (*d.added.add(i)).part_gen };
        add_g.push(g);
        add_set.insert(g);
    }
    let mut xf_fl: Vec<u32> = Vec::new();
    let mut xf_off: Vec<u32> = Vec::new();
    let mut xf_len: Vec<u32> = Vec::new();
    let mut xf_sr: Vec<u64> = Vec::new();
    if !pts_ptr.is_null() {
        let pts = unsafe { &*pts_ptr.cast::<CScopeParts>() };
        for i in 0..((pts.n + pts.nadd).max(0) as usize) {
            let sl = unsafe { &*pts.s.add(i) };
            if !add_set.contains(&sl.part_gen) {
                continue;
            }
            let mut pt = sl.part;
            if pt.is_null() && sl.d.header_blk != INVALID_BLOCK_NUMBER {
                let rs = unsafe {
                    sift_pg_part_open(rel, sl.d.header_blk, sl.d.part_gen, 0, &mut pt, err)
                };
                if rs != SiftStatus::Ok {
                    return rs;
                }
            }
            if pt.is_null() {
                continue;
            }
            let (mut flags, mut nsrc, mut found) = (0u32, 0u32, false);
            let mut srcs: *mut u64 = ptr::null_mut();
            let rs = unsafe {
                sift_pg_transform_read_part_ev(
                    rel, pt, &mut flags, &mut srcs, &mut nsrc, &mut found, err,
                )
            };
            if rs != SiftStatus::Ok {
                return rs;
            }
            if !found {
                continue;
            }
            xf_fl.push(flags);
            xf_off.push(xf_sr.len() as u32);
            xf_len.push(nsrc);
            if nsrc > 0 && !srcs.is_null() {
                xf_sr.extend_from_slice(unsafe { slice::from_raw_parts(srcs, nsrc as usize) });
                unsafe { sift_host_free(srcs.cast()) };
            }
        }
    }
    let mut log: CSiftLineageLog = unsafe { core::mem::zeroed() };
    let mut got_log = false;
    let rs = unsafe { sift_rs_f2b_lineage_read(rel, &mut log, &mut got_log, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let lf = SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_FOLDED_DELTA | SIFT_LINEAGE_F_OVERFLOW;
    let xl = SIFT_XFORM_F_DV_EXCISED | SIFT_XFORM_F_DELTA_FOLDED | SIFT_XFORM_F_ABORTED_REMOVED;
    let ok = unsafe {
        sift_rs_f2b_lineage_eval_lossless(
            d.retired,
            d.nretired,
            add_g.as_ptr(),
            d.nadded,
            xf_fl.as_ptr(),
            xf_off.as_ptr(),
            xf_len.as_ptr(),
            xf_sr.as_ptr(),
            xf_fl.len() as u32,
            xf_sr.len() as u32,
            xl,
            log.events,
            log.nevents,
            lf,
        )
    };
    unsafe {
        sift_f2s_lineage_free(&mut log);
        *ok_out = ok;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_scope_dependents_run(
    rel: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_collect_derived_list(rel, false, out, err) }
}

pub(crate) unsafe fn sift_f2b_hook_foreach_summary_run(
    rel: *mut c_void,
    func: Option<unsafe extern "C" fn(*const c_void, *mut c_void)>,
    arg: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut refs: *mut CSiftManifestScopeRef = ptr::null_mut();
    let mut n = 0i32;
    let rs = unsafe { sift_pg_manifest_read_scopes(rel, &mut refs, &mut n, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let mut status = SiftStatus::Ok;
    for i in 0..(n.max(0) as usize) {
        let r = unsafe { *refs.add(i) };
        if (r.flags & SIFT_SCOPEREF_ACTIVE) == 0 {
            continue;
        }
        let mut sm: SiftScopeMetaC = unsafe { core::mem::zeroed() };
        status = unsafe {
            sift_rs_f2b_scope_open_ref(
                rel,
                &r,
                (&raw mut sm).cast(),
                SIFT_SMETA_OPEN_LAZY_TOPK,
                err,
            )
        };
        if status != SiftStatus::Ok {
            break;
        }
        if let Some(f) = func {
            unsafe { f((&raw const sm).cast(), arg) };
        }
        status = unsafe { sift_rs_f2a_scope_meta_close(&mut sm, err) };
        if status != SiftStatus::Ok {
            break;
        }
    }
    if !refs.is_null() {
        unsafe { sift_host_free(refs.cast()) };
    }
    if status != SiftStatus::Ok {
        return status;
    }
    let mut oids: *mut u32 = ptr::null_mut();
    let mut noids = 0i32;
    let rs = unsafe { sift_pg_collect_derived_oids(rel, false, &mut oids, &mut noids, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let mut ok = true;
    for i in 0..(noids.max(0) as usize) {
        let mut one_ok = false;
        let rs = unsafe {
            sift_pg_visit_derived_summary(rel, *oids.add(i), func, arg, &mut one_ok, err)
        };
        if rs != SiftStatus::Ok {
            if !oids.is_null() {
                unsafe { sift_host_free(oids.cast()) };
            }
            return rs;
        }
        if !one_ok {
            ok = false;
        }
    }
    if !oids.is_null() {
        unsafe { sift_host_free(oids.cast()) };
    }
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_commit_lineage_cas_run(
    rel: *mut c_void,
    nr: *mut CSiftManifestScopeRef,
    or: *const CSiftManifestScopeRef,
    re: *mut c_void,
    nrel: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut app = false;
    let rs = unsafe {
        sift_pg_manifest_commit_scopes(
            rel,
            nr,
            1,
            or,
            re.cast(),
            nrel,
            &mut app,
            ptr::null_mut(),
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    if !app && (unsafe { (*nr).flags } & SIFT_SCOPEREF_LINEAGE) != 0 {
        unsafe { sift_f2b_hook_release_made_quiet(rel, nr, 1) };
    }
    unsafe { sift_f2s_unnamed_named(rel) };
    SiftStatus::Ok
}

unsafe extern "C" fn collect_summary_gens_cb(sm_ptr: *const c_void, arg: *mut c_void) {
    let sm = unsafe { &*sm_ptr.cast::<SiftScopeMetaC>() };
    let set = unsafe { &mut *arg.cast::<HashSet<u64>>() };
    for i in 0..sm.hdr.nparts {
        let mut pe: SiftScopePartMapEntryC = unsafe { core::mem::zeroed() };
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_f2a_scope_part_at(sm_ptr, i, &mut pe, eb)
            });
        }
        if pe.part_gen != 0 {
            set.insert(pe.part_gen);
        }
    }
}

pub(crate) unsafe fn sift_f2b_hook_lineage_prune_run(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if unsafe { sift_f2s_lineage_has_consumers(rel) } {
        return SiftStatus::Ok;
    }
    let mut oref = CSiftManifestScopeRef::default();
    let mut found = false;
    let rs = unsafe { sift_pg_transform_find_lineage_ref(rel, &mut oref, &mut found, err) };
    if rs != SiftStatus::Ok || !found {
        return rs;
    }
    let (cx, ocx) = match unsafe { enter_temp_mcxt(c"sift lineage prune".as_ptr(), err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut locked = false;
    let mut log: CSiftLineageLog = unsafe { core::mem::zeroed() };
    let status = unsafe { lineage_prune_in_cx(rel, &oref, &mut locked, &mut log, err) };
    unsafe {
        sift_f2s_lineage_free(&mut log);
        let _ = sift_pg_mcxt_switch(ocx);
        let _ = sift_host_pg_mcxt_delete(cx.cast(), err);
        if locked {
            sift_pg_lineage_unlock(rel);
        }
    }
    status
}

unsafe fn lineage_prune_in_cx(
    rel: *mut c_void,
    oref: &CSiftManifestScopeRef,
    locked: &mut bool,
    log: &mut CSiftLineageLog,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut mver = u64::MAX;
    let mut mack = u64::MAX;
    let mut has_root = false;
    let rs = unsafe { sift_pg_transform_root_exists(rel, &mut has_root, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    if has_root {
        let mut oids: *mut u32 = ptr::null_mut();
        let mut noids = 0i32;
        let rs = unsafe { sift_pg_collect_derived_oids(rel, true, &mut oids, &mut noids, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        for i in 0..(noids.max(0) as usize) {
            let (mut sv, mut ack) = (0u64, 0u64);
            let (mut hl, mut q, mut ok, mut warn) = (false, false, false, false);
            let rs = unsafe {
                sift_pg_probe_preagg_floor(
                    rel,
                    *oids.add(i),
                    &mut sv,
                    &mut ack,
                    &mut hl,
                    &mut q,
                    &mut ok,
                    &mut warn,
                    err,
                )
            };
            if rs != SiftStatus::Ok {
                if !oids.is_null() {
                    unsafe { sift_host_free(oids.cast()) };
                }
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
        if !oids.is_null() {
            unsafe { sift_host_free(oids.cast()) };
        }
    }
    let mut named: HashSet<u64> = HashSet::with_capacity(64);
    let rs = unsafe { sift_pg_horizon_vac_begin(rel, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let mut aok = false;
    let rs = unsafe {
        sift_rs_f2b_foreach_summary(
            rel,
            Some(collect_summary_gens_cb),
            (&raw mut named).cast(),
            &mut aok,
            err,
        )
    };
    unsafe { sift_pg_horizon_vac_end(rel) };
    if rs != SiftStatus::Ok || !aok {
        return rs;
    }
    if !unsafe { sift_pg_lineage_lock_try(rel) } {
        return SiftStatus::Ok;
    }
    *locked = true;
    if unsafe { sift_f2s_lineage_has_consumers(rel) } {
        return SiftStatus::Ok;
    }
    let mut root_now = false;
    let rs = unsafe { sift_pg_transform_root_exists(rel, &mut root_now, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let narr: Vec<u64> = named.into_iter().collect();
    if root_now {
        return unsafe {
            sift_pg_transform_prune_gens(rel, narr.as_ptr(), narr.len() as u32, mver, mack, err)
        };
    }
    let mut got = false;
    let rs = unsafe { sift_rs_f2b_lineage_read(rel, log, &mut got, err) };
    if rs != SiftStatus::Ok || !got || log.hdr.nevents == 0 {
        return rs;
    }
    let mut buf: *mut u8 = ptr::null_mut();
    let (mut blen, mut nk) = (0u32, 0u32);
    let rs = unsafe {
        sift_rs_f2b_lineage_prune_encode(
            narr.as_ptr(),
            narr.len() as u32,
            &log.hdr,
            log.events,
            u32::from(log.hdr.nevents),
            &mut buf,
            &mut blen,
            &mut nk,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return rs;
    }
    if nk < u32::from(log.hdr.nevents) {
        let (mut opt, mut re, mut nrel) = (ptr::null_mut(), ptr::null_mut(), 0i32);
        let rs =
            unsafe { sift_pg_part_open(rel, oref.header_blk, oref.meta_gen, 0, &mut opt, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let rs = unsafe { sift_pg_part_blocks(opt, &mut nrel, &mut re, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let mut nref = CSiftManifestScopeRef {
            scope_ord: SIFT_SCOPE_LINEAGE_ORD,
            header_blk: INVALID_BLOCK_NUMBER,
            ..CSiftManifestScopeRef::default()
        };
        if nk > 0 && !buf.is_null() {
            let mut gen_id = 0u64;
            let rs = unsafe { sift_pg_manifest_new_gen(rel, 1, &mut gen_id, err) };
            if rs != SiftStatus::Ok {
                return rs;
            }
            let sec = CSiftSecInput::from_bytes(SEC_SCOPE_LINEAGE, buf.cast(), u64::from(blen));
            let rs = unsafe {
                sift_rs_f2b_write_sections(
                    rel,
                    i32::from(SIFT_SCOPE_LINEAGE_ORD),
                    (&raw const sec).cast(),
                    1,
                    gen_id,
                    nk,
                    ptr::null_mut(),
                    &mut nref,
                    err,
                )
            };
            unsafe { sift_host_free(buf.cast()) };
            if rs != SiftStatus::Ok {
                return rs;
            }
            nref.flags = SIFT_SCOPEREF_LINEAGE;
        }
        return unsafe {
            sift_rs_f2b_commit_lineage_cas(rel, &mut nref, oref, re.cast(), nrel, err)
        };
    }
    SiftStatus::Ok
}
