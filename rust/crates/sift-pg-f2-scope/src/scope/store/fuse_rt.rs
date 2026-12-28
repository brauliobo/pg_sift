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
/// Exact C ABI mirror of `SiftF2ScopeFuse` (280 bytes).
use crate::f2::scope::store::abi::CF2ScopeFuse;
/// Exact C ABI mirror of `FuseHdr` (104 bytes, flexible `scope[]` follows).
use crate::f2::scope::store::abi::CFuseHdr;
/// Exact C ABI mirror of `FuseParSrcs` (56 bytes).
use crate::f2::scope::store::abi::CFuseParSrcs;
use crate::scope::store::abi::CFuseScope;
use crate::scope::store::pg::{
    SiftPgFuseScopeCheckArgs, sift_pg_dsa_alloc_copy, sift_pg_dsa_free_ptr, sift_pg_dsa_get_addr,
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
use sift_pg_base::zero::FromZeros;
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
            sift_rs_f2b_lz4r_read(arg, off, len, dst, eb)
        });
    }
}
unsafe extern "C" fn close_bf_normal(f: *mut *mut HostBufFile) {
    unsafe {
        pg_global::call(|eb| sift_pg_buffile_close(f, false, eb));
    }
}
unsafe extern "C" fn close_bf_unwind(f: *mut *mut HostBufFile) {
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { sift_pg_buffile_close(f, true, &mut eb) };
}
pub(crate) struct SiftF2bHookFuseSrcsOpenRunArgs {
    pub(crate) h_ptr: *const c_void,
    pub(crate) s: i32,
    pub(crate) fs: *mut PgSharedFileSet,
    pub(crate) local: *const *mut HostBufFile,
    pub(crate) parts: *const CSiftScopePartMapEntry,
    pub(crate) nparts: u32,
    pub(crate) gm: *const c_void,
    pub(crate) out_ptr: *mut CFuseParSrcs,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_fuse_srcs_open_run(
    SiftF2bHookFuseSrcsOpenRunArgs {
        h_ptr,
        s,
        fs,
        local,
        parts,
        nparts,
        gm,
        out_ptr,
        err,
    }: SiftF2bHookFuseSrcsOpenRunArgs,
) -> SiftStatus {
    unsafe {
        let (h, out) = (&*h_ptr.cast::<CFuseHdr>(), &mut *out_ptr);
        let np = h.nparticipants.max(0) as usize;
        let st_p = h.max_participants as usize;
        let lens = fuse_lens_ptr(h);
        ptr::write_bytes(out, 0, 1);
        let zalloc = |sz: usize| -> *mut c_void {
            crate::f2::scope::store::common::host_alloc_cur(sz.max(1), true, err)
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
                crate::try_status!(sift_pg_fuse_open_file(
                    fs,
                    nm.as_ptr(),
                    out.files.add(i),
                    &mut *err
                ));
            } else {
                *out.files.add(i) = *local.add((s as usize) * st_p + w);
            }
            out.nsrc = (i + 1) as i32;
            let rdr_p = out.readers.byte_add(i * LZ4R_BYTES).cast::<c_void>();
            crate::try_status!(sift_rs_f2b_lz4r_open(
                rdr_p,
                *out.files.add(i),
                dl,
                &mut *err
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
            crate::try_status!(sift_rs_f2a_scope_meta_open_range(
                out.metas.add(i),
                &sec,
                0,
                &mut opened,
                err
            ));
            if !opened {
                return sift_pg_invariant_fail(
                    c"scope fused build: participant object does not open".as_ptr(),
                    &mut *err,
                );
            }
            *out.meta_open.add(i) = true;
            crate::try_status!(sift_rs_f2b_fuse_build_part_map(
                out.metas.add(i),
                parts,
                nparts,
                gm,
                out.src.add(i).cast(),
                &mut *err,
            ));
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_hook_fuse_srcs_close_run(
    srcs_ptr: *mut CFuseParSrcs,
    close_file: Option<unsafe extern "C" fn(*mut *mut HostBufFile)>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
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
                let _ = sift_rs_f2a_scope_meta_close(srcs.metas.add(i), err);
                *srcs.meta_open.add(i) = false;
            }
            if !srcs.reader_open.is_null() && *srcs.reader_open.add(i) {
                let rdr_p = srcs.readers.byte_add(i * LZ4R_BYTES).cast::<c_void>();
                let _ = sift_rs_f2b_lz4r_close(rdr_p, err);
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
    }
}
unsafe fn fuse_finish_cx(
    srcs: &mut CFuseParSrcs,
    prev: *mut HostMemCtx,
    scx: *mut HostMemCtx,
    release_os: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rs = sift_rs_f2b_fuse_srcs_close(srcs, Some(close_bf_normal), err);
        let _ = sift_pg_mcxt_switch(prev);
        let rs2 = if release_os {
            sift_pg_mem_delete_release(scx, err)
        } else {
            sift_host_pg_mcxt_delete(scx, err)
        };
        if rs != SiftStatus::Ok { rs } else { rs2 }
    }
}
unsafe fn fuse_run_scopes(
    h_ptr: *mut CFuseHdr,
    sfs: *mut PgSharedFileSet,
    dsa: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let h = unsafe { &*h_ptr };
    if !h.phase3_ready || h.merge_nparts == 0 || h.merge_parts_dp == INVALID_DSA_POINTER {
        return SiftStatus::Ok;
    }
    let (pcx, old) = match unsafe { enter_temp_mcxt(c"sift scope fused par run".as_ptr(), err) } {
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
            sift_pg_mcxt_create_exact(
                pcx.cast(),
                c"sift scope fused par worker".as_ptr(),
                &mut scx,
                err,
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
        status =
            unsafe { sift_pg_fuse_pm_view(h_ptr.cast(), fs as *const CFuseScope, &mut pm, err) };
        if status == SiftStatus::Ok {
            status = unsafe {
                sift_rs_f2b_fuse_srcs_open(SiftF2bHookFuseSrcsOpenRunArgs {
                    h_ptr: h_ptr.cast(),
                    s,
                    fs: sfs,
                    local: ptr::null(),
                    parts: pts,
                    nparts: h.merge_nparts,
                    gm: (&raw const gm).cast(),
                    out_ptr: &raw mut srcs,
                    err,
                })
            };
        }
        if status == SiftStatus::Ok {
            let mut pb = CSiftScopePoolBudget {
                limit: h.mem_budget,
                live_cx: scx,
                ..FromZeros::new_zeroed()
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
                sift_pg_fuse_par_merge_worker(
                    &job,
                    (&raw mut fs.merge_plan).cast(),
                    sfs,
                    pfx.as_ptr(),
                    scx,
                    h.mem_budget,
                    &mut pk,
                    err,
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
            let _ =
                unsafe { sift_rs_f2b_fuse_srcs_close(&raw mut srcs, Some(close_bf_unwind), err) };
            let _ = unsafe { sift_pg_mcxt_switch(prev) };
            let _ = unsafe { sift_pg_mem_delete_release(scx, err) };
            break;
        }
        status = unsafe { fuse_finish_cx(&mut srcs, prev, scx, true, err) };
    }
    let _ = unsafe { sift_pg_mcxt_switch(old.cast()) };
    let _ = unsafe { sift_host_pg_mcxt_delete(pcx.cast(), err) };
    status
}
pub(crate) struct SiftF2bHookFuseParLeaderRunArgs<'a0> {
    pub(crate) fz_ptr: *mut c_void,
    pub(crate) sfs: *mut PgSharedFileSet,
    pub(crate) dsa: *mut c_void,
    pub(crate) ranges: *const c_void,
    pub(crate) rout: *const c_void,
    pub(crate) nranges: i32,
    pub(crate) conc: bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_fuse_par_leader_run(
    SiftF2bHookFuseParLeaderRunArgs {
        fz_ptr,
        sfs,
        dsa,
        ranges,
        rout,
        nranges,
        conc,
        err,
    }: SiftF2bHookFuseParLeaderRunArgs<'_>,
) -> SiftStatus {
    unsafe {
        let fz = &mut *fz_ptr.cast::<CF2ScopeFuse>();
        let h = &mut *fz.h;
        fz.sfs = sfs.cast();
        fz.dsa = dsa;
        if h.nparticipants < 2 || h.nscopes <= 0 {
            return SiftStatus::Ok;
        }
        let lead = fz.phase3.as_mut_ptr().cast::<c_void>();
        let mut status = sift_pg_par_barrier_step(
            lead,
            1,
            h.nparticipants,
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        );
        if status == SiftStatus::Ok {
            status = sift_pg_par_barrier_step(lead, 2, 0, ptr::null_mut(), ptr::null_mut(), err);
        }
        if status == SiftStatus::Ok {
            status = gate_scope(err);
        }
        if status == SiftStatus::Ok {
            let (plcx, old) = match enter_temp_mcxt(c"sift scope fused par plan".as_ptr(), err) {
                Ok(v) => v,
                Err(st) => {
                    let _ =
                        sift_pg_par_barrier_step(lead, 4, 0, ptr::null_mut(), ptr::null_mut(), err);
                    return st;
                }
            };
            let mut store = ptr::null_mut();
            status = sift_pg_f2_store_open(fz.index, &mut store, err);
            let mut pl = ptr::null_mut();
            let (mut npl, mut held) = (0u32, 0u32);
            for s in 0..h.nscopes {
                if status != SiftStatus::Ok {
                    break;
                }
                let mut one_held = false;
                status = sift_pg_fuse_scope_check(SiftPgFuseScopeCheckArgs {
                    fz_raw: fz_ptr.cast(),
                    store,
                    s_idx: s,
                    ranges_raw: ranges.cast(),
                    rout_raw: rout.cast(),
                    nranges,
                    conc,
                    held_out: &mut one_held,
                    pl_io: &mut pl,
                    npl_io: &mut npl,
                    err,
                });
                if one_held {
                    held |= 1u32 << s;
                }
            }
            if status == SiftStatus::Ok && npl > 0 {
                let bytes = (npl as usize) * size_of::<CSiftScopePartMapEntry>();
                status = sift_pg_dsa_alloc_copy(
                    dsa.cast(),
                    pl.cast(),
                    bytes,
                    &mut h.merge_parts_dp,
                    err,
                );
                let mut gm = CGenMap {
                    gen_arr: ptr::null_mut(),
                    val_arr: ptr::null_mut(),
                    mask: 0,
                    _pad: 0,
                };
                if status == SiftStatus::Ok {
                    h.merge_nparts = npl;
                    status = crate::guard::run_ffi(err, || {
                        sift_rs_f2b_fuse_parts_gen_map(pl, npl, (&raw mut gm).cast())
                    });
                }
                let lens = fuse_lens_ptr(h);
                for s in 0..h.nscopes {
                    if status != SiftStatus::Ok {
                        break;
                    }
                    let fs = &mut *fuse_scopes_ptr(fz.h).add(s as usize);
                    let ne: i32 = (0..h.nparticipants)
                    .filter(|&w| { *lens.add((s as usize) * (h.max_participants as usize) + (w as usize)) } > 0)
                    .count() as i32;
                    fs.merge_active = false;
                    if (held & (1u32 << s)) == 0
                        || ne == 0
                        || ne > SIFT_SCOPE_PAR_MERGE_MAX_SRC as i32
                    {
                        continue;
                    }
                    let (scx, prev) =
                        match enter_temp_mcxt(c"sift scope fused par plan one".as_ptr(), err) {
                            Ok(v) => v,
                            Err(st) => {
                                status = st;
                                break;
                            }
                        };
                    let mut srcs = CFuseParSrcs::default();
                    let mut spec = fs.spec;
                    let mut pm = SiftScopePairMapC::default();
                    status =
                        sift_pg_fuse_pm_view(fz.h.cast(), fs as *const CFuseScope, &mut pm, err);
                    if status == SiftStatus::Ok {
                        pm.from_btree &= !conc;
                        status = sift_rs_f2b_fuse_srcs_open(SiftF2bHookFuseSrcsOpenRunArgs {
                            h_ptr: fz.h.cast(),
                            s,
                            fs: sfs,
                            local: ptr::null(),
                            parts: pl,
                            nparts: npl,
                            gm: (&raw const gm).cast(),
                            out_ptr: &raw mut srcs,
                            err,
                        });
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
                        status = sift_pg_fuse_par_merge_plan(
                            &job,
                            h.nparticipants,
                            (&raw mut fs.merge_plan).cast(),
                            &mut fs.merge_active,
                            err,
                        );
                        if !pm.probe.is_null() {
                            let pr = &*pm.probe.cast::<super::pair_pages_rt::CPairProbe>();
                            if let Some(cf) = pr.close {
                                cf(pr.arg);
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
                        let _ =
                            sift_rs_f2b_fuse_srcs_close(&raw mut srcs, Some(close_bf_unwind), err);
                        let _ = sift_pg_mcxt_switch(prev.cast());
                        let _ = sift_host_pg_mcxt_delete(scx.cast(), err);
                        break;
                    }
                    status = fuse_finish_cx(&mut srcs, prev.cast(), scx.cast(), false, err);
                }
                if status == SiftStatus::Ok {
                    h.phase3_ready = true;
                }
            }
            let _ = sift_pg_mcxt_switch(old.cast());
            let _ = sift_host_pg_mcxt_delete(plcx.cast(), err);
        }
        if status == SiftStatus::Ok {
            status = sift_pg_par_barrier_step(lead, 2, 0, ptr::null_mut(), ptr::null_mut(), err);
        }
        if status == SiftStatus::Ok {
            status = fuse_run_scopes(fz.h, sfs, dsa, err);
        }
        if status == SiftStatus::Ok {
            status = sift_pg_par_barrier_step(lead, 2, 0, ptr::null_mut(), ptr::null_mut(), err);
        }
        if status == SiftStatus::Ok {
            status = sift_pg_par_barrier_step(lead, 3, 0, ptr::null_mut(), ptr::null_mut(), err);
        }
        let _ = sift_pg_par_barrier_step(lead, 4, 0, ptr::null_mut(), ptr::null_mut(), err);
        status
    }
}
pub(crate) unsafe fn sift_f2b_hook_fuse_par_worker_run(
    shm: *mut CFuseHdr,
    sfs: *mut PgSharedFileSet,
    dsa: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let h = &mut *shm;
        if h.nparticipants < 2 || h.nscopes <= 0 {
            return SiftStatus::Ok;
        }
        let mut p3 = [0u64; 4];
        let p3_p = p3.as_mut_ptr().cast::<c_void>();
        let mut status = sift_pg_par_barrier_step(
            p3_p,
            5,
            0,
            h.phase3.as_mut_ptr().cast(),
            ptr::null_mut(),
            err,
        );
        if status == SiftStatus::Ok {
            let (mut ok1, mut ok2) = (false, false);
            status = sift_pg_par_barrier_step(p3_p, 6, 0, ptr::null_mut(), &mut ok1, err);
            if status == SiftStatus::Ok && ok1 {
                status = sift_pg_par_barrier_step(p3_p, 6, 0, ptr::null_mut(), &mut ok2, err);
            }
            if status == SiftStatus::Ok && ok1 && ok2 {
                status = fuse_run_scopes(shm, sfs, dsa, err);
                if status == SiftStatus::Ok {
                    let mut _ok3 = false;
                    status = sift_pg_par_barrier_step(p3_p, 6, 0, ptr::null_mut(), &mut _ok3, err);
                }
            }
            if status == SiftStatus::Ok {
                status =
                    sift_pg_par_barrier_step(p3_p, 3, 0, ptr::null_mut(), ptr::null_mut(), err);
            }
            let _ = sift_pg_par_barrier_step(p3_p, 4, 0, ptr::null_mut(), ptr::null_mut(), err);
        }
        status
    }
}
pub(crate) unsafe fn sift_f2b_hook_fuse_par_cleanup_run(
    shm: *mut CFuseHdr,
    dsa: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if shm.is_null() {
            return SiftStatus::Ok;
        }
        let h = &mut *shm;
        if h.merge_parts_dp != INVALID_DSA_POINTER {
            crate::try_status!(sift_pg_dsa_free_ptr(dsa.cast(), h.merge_parts_dp, err));
            h.merge_parts_dp = INVALID_DSA_POINTER;
            h.merge_nparts = 0;
        }
        SiftStatus::Ok
    }
}
