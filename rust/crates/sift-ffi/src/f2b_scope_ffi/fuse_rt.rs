//! Pure-Rust fused parallel scope build merge runtime orchestration
//! (replaces 100% of `src/host_pg/f2_scope_pg_fuse_h.c`).

use super::pg_host::{
    sift_pg_dsa_alloc_copy, sift_pg_dsa_free_ptr, sift_pg_dsa_get_addr,
    sift_pg_fuse_par_merge_plan, sift_pg_fuse_par_merge_worker, sift_pg_fuse_pm_view,
    sift_pg_fuse_scope_check, sift_pg_mem_delete_release, sift_pg_par_barrier_step,
};
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use std::ffi::CString;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2a_cube_ffi::abi::{SiftScopeMetaC, SiftScopePairMapC, SiftScopeSectionC};
use crate::f2a_cube_ffi::build_run::sift_rs_f2a_scope_inline_pool_cap;
use crate::f2a_cube_ffi::object::{
    sift_rs_f2a_scope_meta_close, sift_rs_f2a_scope_meta_open_range,
};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::absorb_rt::sift_pg_f2_store_open;
use super::pairs_probe_ffi::{
    CSiftScopeMergeSrc, CSiftScopePartMapEntry, sift_rs_f2b_fuse_build_part_map,
    sift_rs_f2b_fuse_parts_gen_map, sift_rs_f2b_fuse_srcs_close, sift_rs_f2b_fuse_srcs_open,
};
use super::pg_leaf::{
    enter_temp_mcxt, sift_host_pg_mcxt_delete, sift_pg_debug1, sift_pg_invariant_fail,
    sift_pg_mcxt_switch,
};
use super::spill_handoff::{
    CSiftScopePoolBudget, sift_rs_f2b_lz4r_close, sift_rs_f2b_lz4r_open, sift_rs_f2b_lz4r_read,
};
use super::store_structs::{
    CGenMap, sift_pg_buffile_close, sift_pg_f2_gate, sift_pg_mcxt_create_exact,
};

const INVALID_DSA_POINTER: u64 = 0;
const SIFT_SCOPE_PAR_MERGE_MAX_SRC: i32 = 64;

/// Exact C ABI mirror of `FuseScope` (35168 bytes).
#[repr(C)]
struct CFuseScope {
    ord: i32,
    _pad0: [u8; 60],
    maps: [u8; 13320],
    _pad1: [u8; 3400],
    spec: [u8; 2688],
    _pad2: [u8; 112],
    merge_active: bool,
    _pad3: [u8; 7],
    merge_peak_bytes: u64,
    merge_plan: [u8; 15568],
}

/// Exact C ABI mirror of `FuseHdr` (104 bytes, flexible `scope[]` follows).
#[repr(C)]
struct CFuseHdr {
    nscopes: i32,
    _pad0: i32,
    max_participants: i32,
    nparticipants: i32,
    mem_budget: u64,
    lens_off: usize,
    phase3: [u8; 56],
    phase3_ready: bool,
    _pad2: [u8; 3],
    merge_nparts: u32,
    merge_parts_dp: u64,
}

/// Exact C ABI mirror of `FuseParSrcs` (56 bytes).
#[repr(C)]
struct CFuseParSrcs {
    files: *mut *mut c_void,
    readers: *mut c_void,
    metas: *mut SiftScopeMetaC,
    src: *mut CSiftScopeMergeSrc,
    reader_open: *mut bool,
    meta_open: *mut bool,
    nsrc: i32,
    owns_files: bool,
    _pad: [u8; 3],
}

/// Exact C ABI mirror of `SiftF2ScopeFuse` (280 bytes).
#[repr(C)]
struct CF2ScopeFuse {
    heap: *mut c_void,
    index: *mut c_void,
    h: *mut CFuseHdr,
    _pad0: [u8; 32],
    sfs: *mut c_void,
    dsa: *mut c_void,
    _pad1: [u8; 152],
    snap: *mut c_void,
    _pad2: [u8; 16],
    phase3: [u8; 32],
}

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

use super::w6_externs::sift_pg_w6b_buffile_open_fs as sift_pg_fuse_open_file;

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
    unsafe { h.cast::<u8>().add((*h).lens_off).cast::<u64>() }
}

unsafe extern "C" fn lz4r_read_cb(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_lz4r_read(arg, off, len, dst, eb)
        });
    }
}

unsafe extern "C" fn close_bf_normal(f: *mut *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_pg_buffile_close(f, false, eb));
    }
}

unsafe extern "C" fn close_bf_unwind(f: *mut *mut c_void) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_pg_buffile_close(f, true, &mut eb) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_fuse_srcs_open_run(
    h_ptr: *const c_void,
    s: i32,
    fs: *mut c_void,
    local: *const *mut c_void,
    parts: *const CSiftScopePartMapEntry,
    nparts: u32,
    gm: *const c_void,
    out_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let h = unsafe { &*h_ptr.cast::<CFuseHdr>() };
    let out = unsafe { &mut *out_ptr.cast::<CFuseParSrcs>() };
    let np = h.nparticipants.max(0) as usize;
    let st_p = h.max_participants as usize;
    let lens = unsafe { fuse_lens_ptr(h) };
    unsafe { ptr::write_bytes(out, 0, 1) };
    let zalloc = |sz: usize| -> *mut c_void {
        unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), sz.max(1), 0, true, err) }
    };
    const LZ4R_BYTES: usize = 1376;
    out.files = zalloc(np * size_of::<*mut c_void>()).cast();
    out.readers = zalloc(np * LZ4R_BYTES);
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
    let scope_ord = unsafe { (*fuse_scopes_ptr(h_ptr.cast_mut().cast()).add(s as usize)).ord };
    for w in 0..np {
        let dl = unsafe { *lens.add((s as usize) * st_p + w) };
        if dl == 0 {
            continue;
        }
        let i = out.nsrc as usize;
        if !fs.is_null() {
            let nm = CString::new(format!("fscope.{scope_ord}.{w}")).unwrap();
            let rs = unsafe { sift_pg_fuse_open_file(fs, nm.as_ptr(), out.files.add(i), err) };
            if rs != SiftStatus::Ok {
                return rs;
            }
        } else {
            unsafe { *out.files.add(i) = *local.add((s as usize) * st_p + w) };
        }
        out.nsrc = (i + 1) as i32;
        let rdr_p = unsafe {
            out.readers
                .cast::<u8>()
                .add(i * LZ4R_BYTES)
                .cast::<c_void>()
        };
        let rs = unsafe { sift_rs_f2b_lz4r_open(rdr_p, (*out.files.add(i)).cast(), dl, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        unsafe { *out.reader_open.add(i) = true };
        let raw_len = unsafe { *(rdr_p.cast::<u8>().add(32).cast::<u64>()) };
        let sec = SiftScopeSectionC {
            p: ptr::null(),
            len: raw_len,
            off: 0,
            read: lz4r_read_cb as *const c_void,
            arg: rdr_p,
        };
        let mut opened = false;
        let rs = unsafe {
            sift_rs_f2a_scope_meta_open_range(out.metas.add(i), &sec, 0, &mut opened, err)
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        if !opened {
            return unsafe {
                sift_pg_invariant_fail(
                    c"scope fused build: participant object does not open".as_ptr(),
                    err,
                )
            };
        }
        unsafe { *out.meta_open.add(i) = true };
        let rs = unsafe {
            sift_rs_f2b_fuse_build_part_map(
                out.metas.add(i).cast(),
                parts,
                nparts,
                gm,
                out.src.add(i),
                err,
            )
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_fuse_srcs_close_run(
    srcs_ptr: *mut c_void,
    close_file: Option<unsafe extern "C" fn(*mut *mut c_void)>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let srcs = unsafe { &mut *srcs_ptr.cast::<CFuseParSrcs>() };
    const LZ4R_BYTES: usize = 1376;
    for i in 0..srcs.nsrc.max(0) as usize {
        if !srcs.src.is_null() {
            let pmap = unsafe { (*srcs.src.add(i)).part_gidx_map };
            if !pmap.is_null() {
                unsafe {
                    sift_host_free(pmap.cast_mut().cast());
                    (*srcs.src.add(i)).part_gidx_map = ptr::null();
                }
            }
        }
        if !srcs.meta_open.is_null() && unsafe { *srcs.meta_open.add(i) } {
            let _ = unsafe { sift_rs_f2a_scope_meta_close(srcs.metas.add(i), err) };
            unsafe { *srcs.meta_open.add(i) = false };
        }
        if !srcs.reader_open.is_null() && unsafe { *srcs.reader_open.add(i) } {
            let rdr_p = unsafe {
                srcs.readers
                    .cast::<u8>()
                    .add(i * LZ4R_BYTES)
                    .cast::<c_void>()
            };
            let _ = unsafe { sift_rs_f2b_lz4r_close(rdr_p, err) };
            unsafe { *srcs.reader_open.add(i) = false };
        }
        if srcs.owns_files && !srcs.files.is_null() {
            if let Some(cf) = close_file {
                unsafe { cf(srcs.files.add(i)) };
            }
        }
    }
    srcs.nsrc = 0;
    SiftStatus::Ok
}

unsafe fn fuse_finish_cx(
    srcs: *mut CFuseParSrcs,
    prev: *mut c_void,
    scx: *mut c_void,
    release_os: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rs = unsafe { sift_rs_f2b_fuse_srcs_close(srcs.cast(), Some(close_bf_normal), err) };
    let _ = unsafe { sift_pg_mcxt_switch(prev) };
    let rs2 = if release_os {
        unsafe { sift_pg_mem_delete_release(scx, err) }
    } else {
        unsafe { sift_host_pg_mcxt_delete(scx.cast(), err) }
    };
    if rs != SiftStatus::Ok { rs } else { rs2 }
}

unsafe fn fuse_run_scopes(
    h_ptr: *mut CFuseHdr,
    sfs: *mut c_void,
    dsa: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let h = unsafe { &*h_ptr };
    if !h.phase3_ready || h.merge_nparts == 0 || h.merge_parts_dp == INVALID_DSA_POINTER {
        return SiftStatus::Ok;
    }
    let (pcx, old) = match unsafe { enter_temp_mcxt(c"sift scope fused par run".as_ptr(), err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let pts =
        unsafe { sift_pg_dsa_get_addr(dsa, h.merge_parts_dp) }.cast::<CSiftScopePartMapEntry>();
    let mut gm = CGenMap {
        gen_arr: ptr::null_mut(),
        val_arr: ptr::null_mut(),
        mask: 0,
        _pad: 0,
    };
    let mut status =
        unsafe { sift_rs_f2b_fuse_parts_gen_map(pts, h.merge_nparts, (&raw mut gm).cast(), err) };
    for s in 0..h.nscopes.max(0) {
        if status != SiftStatus::Ok {
            break;
        }
        let fs = unsafe { &mut *fuse_scopes_ptr(h_ptr).add(s as usize) };
        if !fs.merge_active {
            continue;
        }
        let mut scx: *mut c_void = ptr::null_mut();
        status = unsafe {
            sift_pg_mcxt_create_exact(pcx, c"sift scope fused par worker".as_ptr(), &mut scx, err)
        };
        if status != SiftStatus::Ok {
            break;
        }
        let prev = unsafe { sift_pg_mcxt_switch(scx) };
        let mut srcs: CFuseParSrcs = unsafe { core::mem::zeroed() };
        let mut pk = 0u64;
        let mut spec = fs.spec;
        let maps = fs.maps;
        let mut pm: SiftScopePairMapC = unsafe { core::mem::zeroed() };
        status = unsafe {
            sift_pg_fuse_pm_view(h_ptr.cast(), (fs as *const CFuseScope).cast(), &mut pm, err)
        };
        if status == SiftStatus::Ok {
            status = unsafe {
                sift_rs_f2b_fuse_srcs_open(
                    h_ptr.cast(),
                    s,
                    sfs,
                    ptr::null(),
                    pts,
                    h.merge_nparts,
                    (&raw const gm).cast(),
                    (&raw mut srcs).cast(),
                    err,
                )
            };
        }
        if status == SiftStatus::Ok {
            let mut pb = CSiftScopePoolBudget {
                limit: h.mem_budget,
                live_cx: scx,
                ..unsafe { core::mem::zeroed() }
            };
            // Bind spec.map_meas (@2120), output (@2128=null), mem_budget (@2192), pool_limit (@2200), pool_budget (@2208)
            unsafe {
                ptr::write(
                    spec.as_mut_ptr().add(2120).cast::<*const u8>(),
                    maps.as_ptr(),
                );
                ptr::write(
                    spec.as_mut_ptr().add(2128).cast::<*mut c_void>(),
                    ptr::null_mut(),
                );
                ptr::write(spec.as_mut_ptr().add(2192).cast::<u64>(), h.mem_budget);
                let plim =
                    sift_rs_f2a_scope_inline_pool_cap(sift_pg_mem_pool_cap_div(h.mem_budget, 8));
                ptr::write(spec.as_mut_ptr().add(2200).cast::<u64>(), plim);
                ptr::write(
                    spec.as_mut_ptr()
                        .add(2208)
                        .cast::<*mut CSiftScopePoolBudget>(),
                    &raw mut pb,
                );
            }
            let job = CScopeMergeJob {
                spec: spec.as_ptr().cast(),
                pm: &pm,
                parts: pts,
                part_ids: ptr::null(),
                nparts: h.merge_nparts,
                _pad0: 0,
                src: srcs.src,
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
                    fs.merge_plan.as_mut_ptr().cast(),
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
            let _ = unsafe {
                sift_rs_f2b_fuse_srcs_close((&raw mut srcs).cast(), Some(close_bf_unwind), err)
            };
            let _ = unsafe { sift_pg_mcxt_switch(prev) };
            let _ = unsafe { sift_pg_mem_delete_release(scx, err) };
            break;
        }
        status = unsafe { fuse_finish_cx(&mut srcs, prev, scx, true, err) };
    }
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    let _ = unsafe { sift_host_pg_mcxt_delete(pcx.cast(), err) };
    status
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_fuse_par_leader_run(
    fz_ptr: *mut c_void,
    sfs: *mut c_void,
    dsa: *mut c_void,
    ranges: *const c_void,
    rout: *const c_void,
    nranges: i32,
    conc: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let fz = unsafe { &mut *fz_ptr.cast::<CF2ScopeFuse>() };
    let h = unsafe { &mut *fz.h };
    fz.sfs = sfs;
    fz.dsa = dsa;
    if h.nparticipants < 2 || h.nscopes <= 0 {
        return SiftStatus::Ok;
    }
    let lead = fz.phase3.as_mut_ptr().cast::<c_void>();
    let mut status = unsafe {
        sift_pg_par_barrier_step(
            lead,
            1,
            h.nparticipants,
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        )
    };
    if status == SiftStatus::Ok {
        status =
            unsafe { sift_pg_par_barrier_step(lead, 2, 0, ptr::null_mut(), ptr::null_mut(), err) };
    }
    if status == SiftStatus::Ok {
        status = unsafe { sift_pg_f2_gate(1, err) };
    }
    if status == SiftStatus::Ok {
        let (plcx, old) =
            match unsafe { enter_temp_mcxt(c"sift scope fused par plan".as_ptr(), err) } {
                Ok(v) => v,
                Err(st) => {
                    let _ = unsafe {
                        sift_pg_par_barrier_step(lead, 4, 0, ptr::null_mut(), ptr::null_mut(), err)
                    };
                    return st;
                }
            };
        let mut store: *mut c_void = ptr::null_mut();
        status = unsafe { sift_pg_f2_store_open(fz.index, &mut store, err) };
        let mut pl: *mut CSiftScopePartMapEntry = ptr::null_mut();
        let (mut npl, mut held) = (0u32, 0u32);
        for s in 0..h.nscopes {
            if status != SiftStatus::Ok {
                break;
            }
            let mut one_held = false;
            status = unsafe {
                sift_pg_fuse_scope_check(
                    fz_ptr,
                    store,
                    s,
                    ranges,
                    rout,
                    nranges,
                    conc,
                    &mut one_held,
                    &mut pl,
                    &mut npl,
                    err,
                )
            };
            if one_held {
                held |= 1u32 << s;
            }
        }
        if status == SiftStatus::Ok && npl > 0 {
            let bytes = (npl as usize) * size_of::<CSiftScopePartMapEntry>();
            status = unsafe {
                sift_pg_dsa_alloc_copy(dsa, pl.cast(), bytes, &mut h.merge_parts_dp, err)
            };
            let mut gm = CGenMap {
                gen_arr: ptr::null_mut(),
                val_arr: ptr::null_mut(),
                mask: 0,
                _pad: 0,
            };
            if status == SiftStatus::Ok {
                h.merge_nparts = npl;
                status =
                    unsafe { sift_rs_f2b_fuse_parts_gen_map(pl, npl, (&raw mut gm).cast(), err) };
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
                if (held & (1u32 << s)) == 0 || ne == 0 || ne > SIFT_SCOPE_PAR_MERGE_MAX_SRC {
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
                let maps = fs.maps;
                let mut pm: SiftScopePairMapC = unsafe { core::mem::zeroed() };
                status = unsafe {
                    sift_pg_fuse_pm_view(
                        fz.h.cast(),
                        (fs as *const CFuseScope).cast(),
                        &mut pm,
                        err,
                    )
                };
                if status == SiftStatus::Ok {
                    pm.from_btree &= !conc;
                    status = unsafe {
                        sift_rs_f2b_fuse_srcs_open(
                            fz.h.cast(),
                            s,
                            sfs,
                            ptr::null(),
                            pl,
                            npl,
                            (&raw const gm).cast(),
                            (&raw mut srcs).cast(),
                            err,
                        )
                    };
                }
                if status == SiftStatus::Ok {
                    unsafe {
                        ptr::write(
                            spec.as_mut_ptr().add(2120).cast::<*const u8>(),
                            maps.as_ptr(),
                        );
                        ptr::write(
                            spec.as_mut_ptr().add(2128).cast::<*mut c_void>(),
                            ptr::null_mut(),
                        );
                    }
                    let job = CScopeMergeJob {
                        spec: spec.as_ptr().cast(),
                        pm: &pm,
                        parts: pl,
                        part_ids: ptr::null(),
                        nparts: npl,
                        _pad0: 0,
                        src: srcs.src,
                        nsrc: srcs.nsrc as u32,
                        _pad1: 0,
                        peak_bytes: ptr::null_mut(),
                        range_done: ptr::null(),
                        await_ranges: ptr::null(),
                        range_arg: ptr::null_mut(),
                    };
                    status = unsafe {
                        sift_pg_fuse_par_merge_plan(
                            &job,
                            h.nparticipants,
                            fs.merge_plan.as_mut_ptr().cast(),
                            &mut fs.merge_active,
                            err,
                        )
                    };
                    if !pm.probe.is_null() {
                        let pr = unsafe { &*pm.probe.cast::<super::pair_pages_rt::CPairProbe>() };
                        if let Some(cf) = pr.close {
                            unsafe { cf(pr.arg) };
                        }
                    }
                    if status == SiftStatus::Ok && fs.merge_active {
                        unsafe {
                            sift_pg_debug1(c"sift scope fused parallel merge planned".as_ptr())
                        };
                    }
                }
                if status != SiftStatus::Ok {
                    let _ = unsafe {
                        sift_rs_f2b_fuse_srcs_close(
                            (&raw mut srcs).cast(),
                            Some(close_bf_unwind),
                            err,
                        )
                    };
                    let _ = unsafe { sift_pg_mcxt_switch(prev) };
                    let _ = unsafe { sift_host_pg_mcxt_delete(scx.cast(), err) };
                    break;
                }
                status = unsafe { fuse_finish_cx(&mut srcs, prev, scx, false, err) };
            }
            if status == SiftStatus::Ok {
                h.phase3_ready = true;
            }
        }
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        let _ = unsafe { sift_host_pg_mcxt_delete(plcx.cast(), err) };
    }
    if status == SiftStatus::Ok {
        status =
            unsafe { sift_pg_par_barrier_step(lead, 2, 0, ptr::null_mut(), ptr::null_mut(), err) };
    }
    if status == SiftStatus::Ok {
        status = unsafe { fuse_run_scopes(fz.h, sfs, dsa, err) };
    }
    if status == SiftStatus::Ok {
        status =
            unsafe { sift_pg_par_barrier_step(lead, 2, 0, ptr::null_mut(), ptr::null_mut(), err) };
    }
    if status == SiftStatus::Ok {
        status =
            unsafe { sift_pg_par_barrier_step(lead, 3, 0, ptr::null_mut(), ptr::null_mut(), err) };
    }
    let _ = unsafe { sift_pg_par_barrier_step(lead, 4, 0, ptr::null_mut(), ptr::null_mut(), err) };
    status
}

pub(crate) unsafe fn sift_f2b_hook_fuse_par_worker_run(
    shm: *mut c_void,
    sfs: *mut c_void,
    dsa: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let h = unsafe { &mut *shm.cast::<CFuseHdr>() };
    if h.nparticipants < 2 || h.nscopes <= 0 {
        return SiftStatus::Ok;
    }
    let mut p3 = [0u64; 4];
    let p3_p = p3.as_mut_ptr().cast::<c_void>();
    let mut status = unsafe {
        sift_pg_par_barrier_step(
            p3_p,
            5,
            0,
            h.phase3.as_mut_ptr().cast(),
            ptr::null_mut(),
            err,
        )
    };
    if status == SiftStatus::Ok {
        let (mut ok1, mut ok2) = (false, false);
        status = unsafe { sift_pg_par_barrier_step(p3_p, 6, 0, ptr::null_mut(), &mut ok1, err) };
        if status == SiftStatus::Ok && ok1 {
            status =
                unsafe { sift_pg_par_barrier_step(p3_p, 6, 0, ptr::null_mut(), &mut ok2, err) };
        }
        if status == SiftStatus::Ok && ok1 && ok2 {
            status = unsafe { fuse_run_scopes(shm.cast(), sfs, dsa, err) };
            if status == SiftStatus::Ok {
                let mut _ok3 = false;
                status = unsafe {
                    sift_pg_par_barrier_step(p3_p, 6, 0, ptr::null_mut(), &mut _ok3, err)
                };
            }
        }
        if status == SiftStatus::Ok {
            status = unsafe {
                sift_pg_par_barrier_step(p3_p, 3, 0, ptr::null_mut(), ptr::null_mut(), err)
            };
        }
        let _ =
            unsafe { sift_pg_par_barrier_step(p3_p, 4, 0, ptr::null_mut(), ptr::null_mut(), err) };
    }
    status
}

pub(crate) unsafe fn sift_f2b_hook_fuse_par_cleanup_run(
    shm: *mut c_void,
    dsa: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if shm.is_null() {
        return SiftStatus::Ok;
    }
    let h = unsafe { &mut *shm.cast::<CFuseHdr>() };
    if h.merge_parts_dp != INVALID_DSA_POINTER {
        let rs = unsafe { sift_pg_dsa_free_ptr(dsa, h.merge_parts_dp, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        h.merge_parts_dp = INVALID_DSA_POINTER;
        h.merge_nparts = 0;
    }
    SiftStatus::Ok
}
