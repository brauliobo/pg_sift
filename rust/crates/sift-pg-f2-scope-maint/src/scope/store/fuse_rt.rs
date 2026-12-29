use super::absorb_rt::sift_pg_f2_store_open;
use super::pairs_probe::{
    CSiftScopeMergeSrc, CSiftScopePartMapEntry, sift_rs_f2b_fuse_build_part_map,
    sift_rs_f2b_fuse_parts_gen_map, sift_rs_f2b_fuse_srcs_close, sift_rs_f2b_fuse_srcs_open,
};
use super::pg_leaf::{
    debug1_str, enter_temp_mcxt, sift_host_pg_mcxt_delete, sift_pg_invariant_fail,
    sift_pg_mcxt_switch,
};
use super::spill_handoff::{
    CSiftScopePoolBudget, sift_rs_f2b_lz4r_close, sift_rs_f2b_lz4r_open, sift_rs_f2b_lz4r_read,
};
use crate::abi::consts::INVALID_DSA_POINTER;
use crate::c::sift_host_free;
use crate::f2::consts::SIFT_SCOPE_PAR_MERGE_MAX_SRC;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC, SiftScopeSectionC};
use crate::f2::cube::build_run::sift_rs_f2a_scope_inline_pool_cap;
use crate::f2::cube::object::{sift_rs_f2a_scope_meta_close, sift_rs_f2a_scope_meta_open_range};
use crate::f2::scope::store::abi::{CF2ScopeFuse, CFuseHdr, CFuseParSrcs};
use crate::scope::store::abi::CFuseScope;
use crate::scope::store::pg::{
    sift_pg_dsa_alloc_copy, sift_pg_dsa_free_ptr, sift_pg_dsa_get_addr,
    sift_pg_fuse_par_merge_plan, sift_pg_fuse_par_merge_worker, sift_pg_fuse_pm_view,
    sift_pg_fuse_scope_check, sift_pg_mem_delete_release, sift_pg_par_barrier_step,
};
use crate::scope::store::types::{
    CGenMap, gate_scope, sift_pg_buffile_close, sift_pg_mcxt_create_exact,
};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::{HostBufFile, HostMemCtx, PgSharedFileSet, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
use std::ffi::CString;
/// Exact C ABI mirror of `SiftScopeMergeJob` (88 bytes).
#[repr(C)]
struct CScopeMergeJob {
    spec: *const c_void,
    pm: *const SiftScopePairMapC,
    parts: *const CSiftScopePartMapEntry,
    part_ids: *const u64,
    nparts: u32,
    _pad0: u32,
    src: *const CSiftScopeMergeSrc,
    nsrc: u32,
    _pad1: u32,
    peak_bytes: *mut u64,
    range_done: *const c_void,
    await_ranges: *const c_void,
    range_arg: *mut c_void,
}
const _: () = {
    assert!(size_of::<CFuseScope>() == 35168);
    assert!(offset_of!(CFuseScope, maps) == 64);
    assert!(offset_of!(CFuseScope, spec) == 16784);
    assert!(offset_of!(CFuseScope, merge_active) == 19584);
    assert!(offset_of!(CFuseScope, merge_plan) == 19600);
    assert!(size_of::<CFuseHdr>() == 104);
    assert!(offset_of!(CFuseHdr, phase3) == 32);
    assert!(offset_of!(CFuseHdr, phase3_ready) == 88);
    assert!(offset_of!(CFuseHdr, merge_parts_dp) == 96);
    assert!(size_of::<CFuseParSrcs>() == 56);
    assert!(size_of::<CF2ScopeFuse>() == 280);
    assert!(offset_of!(CF2ScopeFuse, sfs) == 56);
    assert!(offset_of!(CF2ScopeFuse, phase3) == 248);
};
use crate::scope::store::rt::sift_pg_w6b_buffile_open_fs as sift_pg_fuse_open_file;
#[inline]
unsafe fn sift_pg_atomic_max_u64(atom: *mut u64, val: u64) {
    let a = unsafe { &*atom.cast::<core::sync::atomic::AtomicU64>() };
    a.fetch_max(val, core::sync::atomic::Ordering::SeqCst);
}
#[inline]
fn sift_pg_mem_pool_cap_div(budget: u64, div: i32) -> u64 {
    let share = budget / (div.max(1) as u64);
    share
        .min(((super::MAX_ALLOC_SIZE / 2) - 1) as u64)
        .max(sift_abi::pg::BLCKSZ as u64)
}
#[inline]
unsafe fn fuse_scopes_ptr(h: *mut CFuseHdr) -> *mut CFuseScope {
    unsafe { h.add(1).cast::<CFuseScope>() }
}
#[inline]
unsafe fn fuse_lens_ptr(h: *const CFuseHdr) -> *const u64 {
    unsafe { h.byte_add((*h).lens_off).cast::<u64>() }
}
unsafe extern "C" fn lz4r_read_cb(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            crate::status_of(eb, sift_rs_f2b_lz4r_read(arg, off, len, dst.cast()))
        });
    }
}
unsafe extern "C" fn close_bf_normal(f: *mut *mut HostBufFile) {
    unsafe {
        pg_global::call(|eb| crate::status_of(eb, sift_pg_buffile_close(f, false)));
    }
}
unsafe extern "C" fn close_bf_unwind(f: *mut *mut HostBufFile) {
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { crate::status_of(&mut eb, sift_pg_buffile_close(f, true)) };
}
pub(crate) unsafe fn sift_f2b_hook_fuse_srcs_open_run(
    h_ptr: *const CFuseHdr,
    s: i32,
    fs: *mut PgSharedFileSet,
    local: *const *mut HostBufFile,
    parts: *const CSiftScopePartMapEntry,
    nparts: u32,
    gm: *const c_void,
    out_ptr: *mut CFuseParSrcs,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let (h, out) = unsafe { (&*h_ptr, &mut *out_ptr) };
        let np = h.nparticipants.max(0) as usize;
        let st_p = h.max_participants as usize;
        let lens = unsafe { fuse_lens_ptr(h) };
        unsafe { ptr::write_bytes(out, 0, 1) };
        let zalloc = |sz: usize| -> *mut u8 {
            unsafe { crate::f2::scope::store::common::host_alloc_cur(sz.max(1), true, err) }
        };
        use crate::f2::consts::LZ4R_BYTES;
        out.files = zalloc(np * size_of::<*mut c_void>()).cast();
        out.readers = zalloc(np * LZ4R_BYTES).cast();
        out.metas = zalloc(np * size_of::<SiftScopeMetaC>()).cast();
        out.src = zalloc(np * size_of::<CSiftScopeMergeSrc>()).cast();
        out.reader_open = zalloc(np).cast();
        out.meta_open = zalloc(np).cast();
        if out.files.is_null()
            || out.readers.is_null()
            || out.metas.is_null()
            || out.src.is_null()
            || out.reader_open.is_null()
            || out.meta_open.is_null()
        {
            return SiftStatus::ErrOom;
        }
        unsafe {
            out.owns_files = !fs.is_null();
            let scope_ord = (*fuse_scopes_ptr(h_ptr.cast_mut().cast()).add(s as usize)).ord;
            for w in 0..np {
                let dl = *lens.add((s as usize) * st_p + w);
                if dl == 0 {
                    continue;
                }
                let i = out.nsrc as usize;
                if !fs.is_null() {
                    let nm = CString::new(format!("fscope.{scope_ord}.{w}")).unwrap();
                    crate::try_status!(crate::status_of(
                        &mut *err,
                        sift_pg_fuse_open_file(fs, nm.as_ptr(), out.files.add(i))
                    ));
                } else {
                    *out.files.add(i) = *local.add((s as usize) * st_p + w);
                }
                out.nsrc = (i + 1) as i32;
                let rdr_p = out.readers.byte_add(i * LZ4R_BYTES).cast::<c_void>();
                crate::try_status!(crate::status_of(
                    &mut *err,
                    sift_rs_f2b_lz4r_open(rdr_p, *out.files.add(i), dl)
                ));
                *out.reader_open.add(i) = true;
                let raw_len = *(rdr_p.byte_add(32).cast::<u64>());
                let sec = SiftScopeSectionC {
                    p: ptr::null(),
                    len: raw_len,
                    off: 0,
                    read: lz4r_read_cb as *const c_void,
                    arg: rdr_p,
                };
                let mut opened = false;
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_scope_meta_open_range(out.metas.add(i), &sec, 0, &mut opened)
                ));
                if !opened {
                    return crate::status_of(
                        &mut *err,
                        sift_pg_invariant_fail(
                            c"scope fused build: participant object does not open".as_ptr(),
                        ),
                    );
                }
                *out.meta_open.add(i) = true;
                crate::try_status!(crate::status_of(
                    &mut *err,
                    sift_rs_f2b_fuse_build_part_map(
                        out.metas.add(i),
                        parts,
                        nparts,
                        gm,
                        out.src.add(i).cast()
                    )
                ));
            }
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_fuse_srcs_close_run(
    srcs_ptr: *mut CFuseParSrcs,
    close_file: Option<unsafe extern "C" fn(*mut *mut HostBufFile)>,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let srcs = &mut *srcs_ptr;
        use crate::f2::consts::LZ4R_BYTES;
        for i in 0..srcs.nsrc.max(0) as usize {
            if !srcs.src.is_null() {
                let pmap = (*srcs.src.add(i)).part_gidx_map;
                if !pmap.is_null() {
                    sift_host_free(pmap.cast_mut());
                    (*srcs.src.add(i)).part_gidx_map = ptr::null();
                }
            }
            if !srcs.meta_open.is_null() && *srcs.meta_open.add(i) {
                let _ = crate::status_of(err, sift_rs_f2a_scope_meta_close(srcs.metas.add(i)));
                *srcs.meta_open.add(i) = false;
            }
            if !srcs.reader_open.is_null() && *srcs.reader_open.add(i) {
                let rdr_p = srcs.readers.byte_add(i * LZ4R_BYTES).cast();
                let _ = crate::status_of(err, sift_rs_f2b_lz4r_close(rdr_p));
                *srcs.reader_open.add(i) = false;
            }
            if srcs.owns_files && !srcs.files.is_null() {
                if let Some(cf) = close_file {
                    cf(srcs.files.add(i));
                }
            }
        }
        srcs.nsrc = 0;
        SiftStatus::Ok
    })
}
unsafe fn fuse_finish_cx(
    srcs: &mut CFuseParSrcs,
    prev: *mut HostMemCtx,
    scx: *mut HostMemCtx,
    release_os: bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let rs = crate::status_of(
            err,
            sift_rs_f2b_fuse_srcs_close(srcs, Some(close_bf_normal)),
        );
        let _ = sift_pg_mcxt_switch(prev);
        let rs2 = if release_os {
            crate::status_of(err, sift_pg_mem_delete_release(scx))
        } else {
            sift_host_pg_mcxt_delete(scx, err)
        };
        if rs != SiftStatus::Ok { rs } else { rs2 }
    })
}
unsafe fn fuse_run_scopes(
    h_ptr: *mut CFuseHdr,
    sfs: *mut PgSharedFileSet,
    dsa: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let h = unsafe { &*h_ptr };
        if !h.phase3_ready || h.merge_nparts == 0 || h.merge_parts_dp == INVALID_DSA_POINTER {
            return SiftStatus::Ok;
        }
        let (pcx, old) = match unsafe { enter_temp_mcxt(c"sift scope fused par run".as_ptr(), err) }
        {
            Ok(v) => v,
            Err(st) => return st,
        };
        let pts = unsafe { sift_pg_dsa_get_addr(dsa.cast(), h.merge_parts_dp) }
            .cast::<CSiftScopePartMapEntry>();
        let mut gm = CGenMap {
            gen_arr: ptr::null_mut(),
            val_arr: ptr::null_mut(),
            mask: 0,
            _pad: 0,
        };
        let mut status = unsafe {
            crate::guard::run_ffi(err, || {
                sift_rs_f2b_fuse_parts_gen_map(pts, h.merge_nparts, (&raw mut gm).cast())
            })
        };
        for s in 0..h.nscopes.max(0) {
            if status != SiftStatus::Ok {
                break;
            }
            let fs = unsafe { &mut *fuse_scopes_ptr(h_ptr).add(s as usize) };
            if !fs.merge_active {
                continue;
            }
            let mut scx = ptr::null_mut();
            status = unsafe {
                crate::status_of(
                    err,
                    sift_pg_mcxt_create_exact(
                        pcx.cast(),
                        c"sift scope fused par worker".as_ptr(),
                        &mut scx,
                    ),
                )
            };
            if status != SiftStatus::Ok {
                break;
            }
            let prev = unsafe { sift_pg_mcxt_switch(scx) };
            let mut srcs = CFuseParSrcs::default();
            let mut pk = 0u64;
            let mut spec = fs.spec;
            let mut pm = SiftScopePairMapC::default();
            status = unsafe {
                crate::status_of(
                    err,
                    sift_pg_fuse_pm_view(h_ptr.cast(), fs as *const CFuseScope, &mut pm),
                )
            };
            if status == SiftStatus::Ok {
                status = unsafe {
                    crate::status_of(
                        err,
                        sift_rs_f2b_fuse_srcs_open(
                            h_ptr.cast(),
                            s,
                            sfs,
                            ptr::null(),
                            pts,
                            h.merge_nparts,
                            (&raw const gm).cast(),
                            &raw mut srcs,
                        ),
                    )
                };
            }
            if status == SiftStatus::Ok {
                let mut pb = CSiftScopePoolBudget {
                    limit: h.mem_budget,
                    live_cx: scx,
                    ..unsafe { core::mem::zeroed() }
                };
                spec.map_meas = &raw const fs.maps;
                spec.list_meas = ptr::null();
                spec.mem_budget = h.mem_budget;
                spec.pool_limit =
                    sift_rs_f2a_scope_inline_pool_cap(sift_pg_mem_pool_cap_div(h.mem_budget, 8));
                spec.pool_budget = (&raw mut pb).cast();
                let job = CScopeMergeJob {
                    spec: (&raw const spec).cast(),
                    pm: &pm,
                    parts: pts,
                    part_ids: ptr::null(),
                    nparts: h.merge_nparts,
                    _pad0: 0,
                    src: srcs.src.cast(),
                    nsrc: srcs.nsrc as u32,
                    _pad1: 0,
                    peak_bytes: &mut pk,
                    range_done: ptr::null(),
                    await_ranges: ptr::null(),
                    range_arg: ptr::null_mut(),
                };
                let pfx = CString::new(format!("fmshard.{}", fs.ord)).unwrap();
                status = unsafe {
                    crate::status_of(
                        err,
                        sift_pg_fuse_par_merge_worker(
                            &job,
                            (&raw mut fs.merge_plan).cast(),
                            sfs,
                            pfx.as_ptr(),
                            scx,
                            h.mem_budget,
                            &mut pk,
                        ),
                    )
                };
                if !pm.probe.is_null() {
                    let probe_arg = unsafe { *pm.probe.cast::<*mut c_void>() };
                    let close_fn = unsafe {
                        *pm.probe
                            .cast::<u8>()
                            .add(56)
                            .cast::<Option<unsafe extern "C" fn(*mut c_void)>>()
                    };
                    if let Some(cf) = close_fn {
                        unsafe { cf(probe_arg) };
                    }
                }
                if status == SiftStatus::Ok {
                    unsafe { sift_pg_atomic_max_u64(&mut fs.merge_peak_bytes, pk) };
                }
            }
            if status != SiftStatus::Ok {
                let _ = unsafe {
                    crate::status_of(
                        err,
                        sift_rs_f2b_fuse_srcs_close(&raw mut srcs, Some(close_bf_unwind)),
                    )
                };
                let _ = unsafe { sift_pg_mcxt_switch(prev) };
                let _ = unsafe { crate::status_of(err, sift_pg_mem_delete_release(scx)) };
                break;
            }
            status = unsafe { crate::status_of(err, fuse_finish_cx(&mut srcs, prev, scx, true)) };
        }
        let _ = unsafe { sift_pg_mcxt_switch(old.cast()) };
        let _ = unsafe { sift_host_pg_mcxt_delete(pcx.cast(), err) };
        status
    })
}
pub(crate) unsafe fn sift_f2b_hook_fuse_par_leader_run(
    fz_ptr: *mut CF2ScopeFuse,
    sfs: *mut PgSharedFileSet,
    dsa: *mut c_void,
    ranges: *const c_void,
    rout: *const c_void,
    nranges: i32,
    conc: bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let fz = unsafe { &mut *fz_ptr };
        let h = unsafe { &mut *fz.h };
        fz.sfs = sfs.cast();
        fz.dsa = dsa.cast();
        if h.nparticipants < 2 || h.nscopes <= 0 {
            return SiftStatus::Ok;
        }
        let lead = fz.phase3.as_mut_ptr().cast();
        let mut status = unsafe {
            crate::status_of(
                err,
                sift_pg_par_barrier_step(
                    lead,
                    1,
                    h.nparticipants,
                    ptr::null_mut(),
                    ptr::null_mut(),
                ),
            )
        };
        if status == SiftStatus::Ok {
            status = unsafe {
                crate::status_of(
                    err,
                    sift_pg_par_barrier_step(lead, 2, 0, ptr::null_mut(), ptr::null_mut()),
                )
            };
        }
        if status == SiftStatus::Ok {
            status = unsafe { crate::status_of(err, gate_scope()) };
        }
        if status == SiftStatus::Ok {
            let (plcx, old) = match unsafe {
                enter_temp_mcxt(c"sift scope fused par plan".as_ptr(), err)
            } {
                Ok(v) => v,
                Err(st) => {
                    let _ = unsafe {
                        crate::status_of(
                            err,
                            sift_pg_par_barrier_step(lead, 4, 0, ptr::null_mut(), ptr::null_mut()),
                        )
                    };
                    return st;
                }
            };
            let mut store = ptr::null_mut();
            status = unsafe { crate::status_of(err, sift_pg_f2_store_open(fz.index, &mut store)) };
            let mut pl = ptr::null_mut();
            let (mut npl, mut held) = (0u32, 0u32);
            for s in 0..h.nscopes {
                if status != SiftStatus::Ok {
                    break;
                }
                let mut one_held = false;
                status = unsafe {
                    crate::status_of(
                        err,
                        sift_pg_fuse_scope_check(
                            fz_ptr,
                            store,
                            s,
                            ranges.cast(),
                            rout.cast(),
                            nranges,
                            conc,
                            &mut one_held,
                            &mut pl,
                            &mut npl,
                        ),
                    )
                };
                if one_held {
                    held |= 1u32 << s;
                }
            }
            if status == SiftStatus::Ok && npl > 0 {
                let bytes = (npl as usize) * size_of::<CSiftScopePartMapEntry>();
                status = unsafe {
                    crate::status_of(
                        err,
                        sift_pg_dsa_alloc_copy(dsa.cast(), pl.cast(), bytes, &mut h.merge_parts_dp),
                    )
                };
                let mut gm = CGenMap {
                    gen_arr: ptr::null_mut(),
                    val_arr: ptr::null_mut(),
                    mask: 0,
                    _pad: 0,
                };
                if status == SiftStatus::Ok {
                    h.merge_nparts = npl;
                    status = unsafe {
                        crate::guard::run_ffi(err, || {
                            sift_rs_f2b_fuse_parts_gen_map(pl, npl, (&raw mut gm).cast())
                        })
                    };
                }
                let lens = unsafe { fuse_lens_ptr(h) };
                for s in 0..h.nscopes {
                    if status != SiftStatus::Ok {
                        break;
                    }
                    let fs = unsafe { &mut *fuse_scopes_ptr(fz.h).add(s as usize) };
                    let ne: i32 = (0..h.nparticipants)
                    .filter(|&w| unsafe { *lens.add((s as usize) * (h.max_participants as usize) + (w as usize)) } > 0)
                    .count() as i32;
                    fs.merge_active = false;
                    if (held & (1u32 << s)) == 0
                        || ne == 0
                        || ne > SIFT_SCOPE_PAR_MERGE_MAX_SRC as i32
                    {
                        continue;
                    }
                    let (scx, prev) = match unsafe {
                        enter_temp_mcxt(c"sift scope fused par plan one".as_ptr(), err)
                    } {
                        Ok(v) => v,
                        Err(st) => {
                            status = st;
                            break;
                        }
                    };
                    let mut srcs: CFuseParSrcs = unsafe { core::mem::zeroed() };
                    let mut spec = fs.spec;
                    let mut pm: SiftScopePairMapC = unsafe { core::mem::zeroed() };
                    status = unsafe {
                        crate::status_of(
                            err,
                            sift_pg_fuse_pm_view(fz.h.cast(), fs as *const CFuseScope, &mut pm),
                        )
                    };
                    if status == SiftStatus::Ok {
                        pm.from_btree &= !conc;
                        status = unsafe {
                            crate::status_of(
                                err,
                                sift_rs_f2b_fuse_srcs_open(
                                    fz.h.cast(),
                                    s,
                                    sfs,
                                    ptr::null(),
                                    pl,
                                    npl,
                                    (&raw const gm).cast(),
                                    &raw mut srcs,
                                ),
                            )
                        };
                    }
                    if status == SiftStatus::Ok {
                        spec.map_meas = &raw const fs.maps;
                        spec.list_meas = ptr::null();
                        let job = CScopeMergeJob {
                            spec: (&raw const spec).cast(),
                            pm: &pm,
                            parts: pl,
                            part_ids: ptr::null(),
                            nparts: npl,
                            _pad0: 0,
                            src: srcs.src.cast(),
                            nsrc: srcs.nsrc as u32,
                            _pad1: 0,
                            peak_bytes: ptr::null_mut(),
                            range_done: ptr::null(),
                            await_ranges: ptr::null(),
                            range_arg: ptr::null_mut(),
                        };
                        status = unsafe {
                            crate::status_of(
                                err,
                                sift_pg_fuse_par_merge_plan(
                                    &job,
                                    h.nparticipants,
                                    (&raw mut fs.merge_plan).cast(),
                                    &mut fs.merge_active,
                                ),
                            )
                        };
                        if !pm.probe.is_null() {
                            let pr =
                                unsafe { &*pm.probe.cast::<super::pair_pages_rt::CPairProbe>() };
                            if let Some(cf) = pr.close {
                                unsafe { cf(pr.arg) };
                            }
                        }
                        if status == SiftStatus::Ok && fs.merge_active {
                            debug1_str(&format!(
                                "sift scope fused parallel merge: scope {}, participants={}, sources={}, items={}",
                                fs.ord, h.nparticipants, srcs.nsrc, fs.merge_plan.nitems
                            ));
                        }
                    }
                    if status != SiftStatus::Ok {
                        let _ = unsafe {
                            crate::status_of(
                                err,
                                sift_rs_f2b_fuse_srcs_close(&raw mut srcs, Some(close_bf_unwind)),
                            )
                        };
                        let _ = unsafe { sift_pg_mcxt_switch(prev.cast()) };
                        let _ = unsafe { sift_host_pg_mcxt_delete(scx.cast(), err) };
                        break;
                    }
                    status = unsafe {
                        crate::status_of(
                            err,
                            fuse_finish_cx(&mut srcs, prev.cast(), scx.cast(), false),
                        )
                    };
                }
                if status == SiftStatus::Ok {
                    h.phase3_ready = true;
                }
            }
            let _ = unsafe { sift_pg_mcxt_switch(old.cast()) };
            let _ = unsafe { sift_host_pg_mcxt_delete(plcx.cast(), err) };
        }
        let step_barrier = |phase: i32, err: &mut SiftErrBuf| unsafe {
            crate::status_of(
                err,
                sift_pg_par_barrier_step(lead, phase, 0, ptr::null_mut(), ptr::null_mut()),
            )
        };
        if status == SiftStatus::Ok {
            status = step_barrier(2, err);
        }
        if status == SiftStatus::Ok {
            status = unsafe { crate::status_of(err, fuse_run_scopes(fz.h, sfs, dsa)) };
        }
        if status == SiftStatus::Ok {
            status = step_barrier(2, err);
        }
        if status == SiftStatus::Ok {
            status = step_barrier(3, err);
        }
        let _ = step_barrier(4, err);
        status
    })
}
pub(crate) unsafe fn sift_f2b_hook_fuse_par_worker_run(
    shm: *mut CFuseHdr,
    sfs: *mut PgSharedFileSet,
    dsa: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let h = &mut *shm;
        if h.nparticipants < 2 || h.nscopes <= 0 {
            return SiftStatus::Ok;
        }
        let mut p3 = [0u64; 4];
        let p3_p = p3.as_mut_ptr().cast();
        let mut status = crate::status_of(
            err,
            sift_pg_par_barrier_step(p3_p, 5, 0, h.phase3.as_mut_ptr().cast(), ptr::null_mut()),
        );
        if status == SiftStatus::Ok {
            let (mut ok1, mut ok2) = (false, false);
            status = crate::status_of(
                err,
                sift_pg_par_barrier_step(p3_p, 6, 0, ptr::null_mut(), &mut ok1),
            );
            if status == SiftStatus::Ok && ok1 {
                status = crate::status_of(
                    err,
                    sift_pg_par_barrier_step(p3_p, 6, 0, ptr::null_mut(), &mut ok2),
                );
            }
            if status == SiftStatus::Ok && ok1 && ok2 {
                status = crate::status_of(err, fuse_run_scopes(shm, sfs, dsa));
                if status == SiftStatus::Ok {
                    let mut _ok3 = false;
                    status = crate::status_of(
                        err,
                        sift_pg_par_barrier_step(p3_p, 6, 0, ptr::null_mut(), &mut _ok3),
                    );
                }
            }
            if status == SiftStatus::Ok {
                status = crate::status_of(
                    err,
                    sift_pg_par_barrier_step(p3_p, 3, 0, ptr::null_mut(), ptr::null_mut()),
                );
            }
            let _ = crate::status_of(
                err,
                sift_pg_par_barrier_step(p3_p, 4, 0, ptr::null_mut(), ptr::null_mut()),
            );
        }
        status
    })
}
pub(crate) unsafe fn sift_f2b_hook_fuse_par_cleanup_run(
    shm: *mut CFuseHdr,
    dsa: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        if shm.is_null() {
            return SiftStatus::Ok;
        }
        let h = &mut *shm;
        if h.merge_parts_dp != INVALID_DSA_POINTER {
            crate::try_status!(crate::status_of(
                err,
                sift_pg_dsa_free_ptr(dsa.cast(), h.merge_parts_dp)
            ));
            h.merge_parts_dp = INVALID_DSA_POINTER;
            h.merge_nparts = 0;
        }
        SiftStatus::Ok
    })
}
