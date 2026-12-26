//! Pure-Rust build-scan cursor, storage ref/write/commit, and readiness
//! runtime orchestration (replaces 100% of `src/host_pg/f2_scope_pg_storage.c`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::chunk_cow::sift_f2b_hook_scope_write;
use super::delta_rt::sift_host_pg_mcxt_reset;
use super::impact_slice::{InputSliceAccC, sift_rs_f2b_input_slice_accum};
use super::pack_open::sift_rs_f2b_scope_file_seek;
#[cfg(feature = "testing")]
use super::pg_leaf::sift_pg_debug1;
#[cfg(feature = "testing")]
use super::pg_leaf::sift_pg_mcxt_allocated;
use super::pg_leaf::{
    create_temp_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_switch, sift_pg_mem_used,
    sift_pg_part_open_desc,
};
#[cfg(feature = "testing")]
use super::store_structs::sift_pg_f2_gate;
#[cfg(feature = "testing")]
use super::store_structs::sift_pg_scan_pair_fold;
use super::store_structs::{
    CManifestRead, CScopeCursor, CScopeGranSource, CScopeInput, CScopeInputPart,
    CScopePartMapEntry, CScopePartSource, CSiftPart, CSourcePage, sift_pg_buffile_close,
    sift_pg_buffile_read_exact, sift_pg_buffile_write, sift_pg_fileset_create_parts,
    sift_pg_fileset_export_close, sift_pg_fileset_open_parts_rd, sift_pg_limit_exceeded_err,
    sift_pg_maint_step_lock_waiter, sift_pg_mcxt_create_exact, sift_pg_mcxt_parent,
    sift_pg_phase_visit_store, sift_pg_scan_build_on_granule, sift_pg_scan_build_reports,
    sift_pg_scan_build_try_preagg, sift_pg_scan_granule_done, sift_pg_scan_parts_add,
    sift_pg_scan_parts_new, sift_pg_scan_sibling_preagg_close, sift_pg_scan_sibling_preagg_open,
    sift_pg_scan_source, sift_pg_source_begin, sift_pg_source_next, sift_pg_struct_walk_partitions,
};
use super::structs::{CScopeParts, CScopeSlot};
use super::{INVALID_BLOCK_NUMBER, SIFT_PAGE_PAYLOAD};

#[allow(unused_imports)]
use crate::f2::consts::SIFT_SMETA_L2_ONLY;
const SIFT_SOURCE_CURSOR_BYTES: usize = 2824;

/* ---- 2. Build-scan cursor hooks (replaces f2_scope_pg_storage.c part 1) ---- */

#[inline]
fn part_at_watermark(d: &CSiftPartDesc, flags: u32) -> bool {
    (flags & SIFT_SMETA_L2_ONLY) == 0 || d.level >= 2
}

unsafe fn input_add(
    scan: &mut CScopeCursor,
    d: &CSiftPartDesc,
    part_id: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let inp = unsafe { &mut *scan.input };
    let mut part = CScopeInputPart {
        d: *d,
        part_id,
        base: inp.granules,
        _pad: 0,
    };
    unsafe { sift_pg_phase_visit_store(1) };
    if part.d.ngranules == 0 {
        let old = unsafe { sift_pg_mcxt_switch(scan.cx) };
        let mut pt: *mut c_void = ptr::null_mut();
        let st = unsafe {
            sift_pg_part_open_desc(
                scan.rel,
                (d as *const CSiftPartDesc).cast(),
                part_id as u32,
                &mut pt,
                err,
            )
        };
        if st == SiftStatus::Ok {
            part.d.ngranules = unsafe { (*pt.cast::<CSiftPart>()).hdr.ngranules };
        }
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        let _ = unsafe { sift_host_pg_mcxt_reset(scan.cx.cast(), err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if part.d.ngranules == 0 {
            return SiftStatus::Ok;
        }
    }
    if inp.nparts == u32::MAX || part.d.ngranules > u32::MAX - inp.granules {
        return unsafe {
            sift_pg_limit_exceeded_err(
                c"too many granules for a scope summary".as_ptr(),
                c"A scope summary can address at most 4294967295 granules.".as_ptr(),
                err,
            )
        };
    }
    let local_len = inp.local.len() as u32;
    if inp.nparts < local_len {
        inp.local[inp.nparts as usize] = part;
    } else {
        if scan.file.is_null() {
            let st = unsafe {
                sift_pg_fileset_create_parts(inp.files.as_mut_ptr().cast(), &mut scan.file, err)
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let st = unsafe {
                sift_pg_buffile_write(
                    scan.file,
                    inp.local.as_ptr().cast(),
                    size_of::<[CScopeInputPart; 12]>() as u64,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            unsafe { ptr::write_bytes(inp.local.as_mut_ptr(), 0, inp.local.len()) };
        }
        let st = unsafe {
            sift_pg_buffile_write(
                scan.file,
                (&raw const part).cast(),
                size_of::<CScopeInputPart>() as u64,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let mut acc = InputSliceAccC {
        rows: inp.rows,
        pages: inp.pages,
        max_gen: inp.max_gen,
        granules: inp.granules,
        ndistinct_parts: inp.ndistinct_parts,
        first_part_id: inp.first_part_id,
        last_part_id: inp.last_part_id,
        multi_part_ids: inp.multi_part_ids,
        pad: [0; 7],
    };
    let _ = unsafe {
        sift_rs_f2b_input_slice_accum(
            &mut acc,
            d.part_gen,
            d.nrows,
            d.nbytes,
            part.d.ngranules,
            part_id,
            SIFT_PAGE_PAYLOAD as u64,
        )
    };
    inp.nparts += 1;
    inp.rows = acc.rows;
    inp.pages = acc.pages;
    inp.max_gen = acc.max_gen;
    inp.granules = acc.granules;
    inp.first_part_id = acc.first_part_id;
    inp.last_part_id = acc.last_part_id;
    inp.ndistinct_parts = acc.ndistinct_parts;
    inp.multi_part_ids = acc.multi_part_ids;
    SiftStatus::Ok
}

unsafe fn capture_entry(
    scan: &mut CScopeCursor,
    entry: &CSiftPartitionEntry,
    flags: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c_buf = [0u64; SIFT_SOURCE_CURSOR_BYTES / 8];
    let mut pg: CSourcePage = unsafe { core::mem::zeroed() };
    unsafe {
        sift_pg_phase_visit_store(2);
        sift_pg_source_begin(c_buf.as_mut_ptr().cast(), entry);
    }
    loop {
        let mut has = false;
        let st = unsafe {
            sift_pg_source_next(
                scan.rel,
                entry,
                c_buf.as_mut_ptr().cast(),
                &mut pg,
                &mut has,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        if !has {
            break;
        }
        #[cfg(feature = "testing")]
        {
            scan.descriptors += pg.n;
            scan.max_parts = scan.max_parts.max(pg.n);
        }
        for i in 0..(pg.n as usize) {
            if part_at_watermark(&pg.parts[i], flags) {
                let st = unsafe { input_add(scan, &pg.parts[i], entry.part_id, err) };
                if st != SiftStatus::Ok {
                    return st;
                }
            }
        }
    }
    SiftStatus::Ok
}

unsafe extern "C" fn capture_part_cb(
    _rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    t: *const CSiftPartTailView,
    _v: u64,
    arg: *mut c_void,
) -> bool {
    let s = unsafe { &mut *arg.cast::<CScopeCursor>() };
    unsafe {
        (*s.input).has_l0 |= (*t).l0_head != INVALID_BLOCK_NUMBER;
        pg_rs_call(s.rel, |eb| capture_entry(s, &*e, 0, eb));
    }
    false
}

unsafe fn input_at(
    scan: &mut CScopeCursor,
    i: u32,
    err: *mut SiftErrBuf,
) -> Result<CScopeInputPart, SiftStatus> {
    let inp = unsafe { &mut *scan.input };
    unsafe { sift_pg_phase_visit_store(3) };
    if inp.nparts <= inp.local.len() as u32 {
        return Ok(inp.local[i as usize]);
    }
    if scan.file.is_null() {
        let parent = unsafe { sift_pg_mcxt_parent(scan.cx) };
        let st = unsafe {
            sift_pg_fileset_open_parts_rd(
                parent,
                inp.files.as_mut_ptr().cast(),
                &mut scan.file,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        scan.next = 0;
    }
    if scan.next != i {
        let st = unsafe {
            sift_rs_f2b_scope_file_seek(
                scan.file.cast(),
                u64::from(i) * (size_of::<CScopeInputPart>() as u64),
                err,
            )
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
    }
    let mut part: CScopeInputPart = unsafe { core::mem::zeroed() };
    let st = unsafe {
        sift_pg_buffile_read_exact(
            scan.file,
            (&raw mut part).cast(),
            size_of::<CScopeInputPart>() as u64,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    scan.next = i + 1;
    Ok(part)
}

unsafe extern "C" fn write_parts_cb(arg: *mut c_void, out: *mut c_void) {
    let s = unsafe { &mut *arg.cast::<CScopeCursor>() };
    unsafe {
        sift_pg_phase_visit_store(4);
        pg_rs_call(s.rel, |eb| {
            let n = (*s.input).nparts;
            for i in 0..n {
                let p = match input_at(s, i, eb) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                let e = CScopePartMapEntry {
                    part_gen: p.d.part_gen,
                    base_granule_idx: p.base,
                    ngranules: p.d.ngranules,
                };
                let st = sift_f2b_hook_scope_write(
                    out,
                    (&raw const e).cast(),
                    size_of::<CScopePartMapEntry>() as u64,
                    eb,
                );
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            sift_pg_buffile_close(&mut s.file, false, eb)
        });
    }
}

unsafe extern "C" fn write_owners_cb(arg: *mut c_void, out: *mut c_void) {
    let s = unsafe { &mut *arg.cast::<CScopeCursor>() };
    unsafe {
        sift_pg_phase_visit_store(5);
        pg_rs_call(s.rel, |eb| {
            let n = (*s.input).nparts;
            for i in 0..n {
                let p = match input_at(s, i, eb) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                let st = sift_f2b_hook_scope_write(
                    out,
                    (&raw const p.part_id).cast(),
                    size_of::<u64>() as u64,
                    eb,
                );
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            sift_pg_buffile_close(&mut s.file, false, eb)
        });
    }
}

pub(crate) unsafe fn sift_f2b_hook_snapshot_run(
    rel: *mut c_void,
    version: *mut u64,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_phase_visit_store(6) };
    let inp = unsafe {
        crate::f2::scope::store::common::host_alloc_cur(size_of::<CScopeInput>(), true, err)
    }
    .cast::<CScopeInput>();
    if inp.is_null() {
        return SiftStatus::ErrOom;
    }
    let cx = match unsafe { create_temp_mcxt(c"sift scope manifest".as_ptr(), err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut sc: CScopeCursor = unsafe { core::mem::zeroed() };
    sc.rel = rel;
    sc.input = inp;
    sc.cx = cx;
    let st = unsafe {
        sift_pg_struct_walk_partitions(rel, capture_part_cb, (&raw mut sc).cast(), version, err)
    };
    let _ = unsafe { sift_host_pg_mcxt_delete(cx.cast(), err) };
    if st != SiftStatus::Ok {
        let _ = unsafe { sift_pg_buffile_close(&mut sc.file, true, err) };
        return st;
    }
    let st = unsafe { sift_pg_fileset_export_close(&mut sc.file, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    #[cfg(feature = "testing")]
    unsafe {
        sift_pg_debug1(c"scope summary manifest snapshot complete".as_ptr());
    }
    unsafe { *out_ptr = inp.cast() };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_capture_run(
    scan_ptr: *mut c_void,
    mr_ptr: *const c_void,
    flags: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_phase_visit_store(7) };
    let scan = unsafe { &mut *scan_ptr.cast::<CScopeCursor>() };
    let mr = unsafe { &*mr_ptr.cast::<CManifestRead>() };
    let inp = unsafe {
        crate::f2::scope::store::common::host_alloc_cur(size_of::<CScopeInput>(), true, err)
    }
    .cast::<CScopeInput>();
    if inp.is_null() {
        return SiftStatus::ErrOom;
    }
    scan.input = inp;
    for i in 0..(mr.n.max(0) as usize) {
        let entry = unsafe { &*mr.entries.add(i) };
        let st = unsafe { capture_entry(scan, entry, flags, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    unsafe { sift_pg_fileset_export_close(&mut scan.file, err) }
}

pub(crate) unsafe fn sift_f2b_hook_cursor_source(scan_ptr: *mut c_void) {
    let scan = unsafe { &mut *scan_ptr.cast::<CScopeCursor>() };
    let inp = unsafe { &*scan.input };
    let pa =
        inp.ndistinct_parts <= 8 || u64::from(inp.granules) >= u64::from(inp.ndistinct_parts) * 6;
    scan.source = CScopePartSource {
        nparts: inp.nparts,
        granules: inp.granules,
        max_gen: inp.max_gen,
        active_gen: 0,
        active_part_id: 0,
        multi_part_ids: pa && inp.multi_part_ids,
        _pad: [0; 7],
        arg: scan_ptr,
        write: Some(write_parts_cb),
        write_owners: if pa { Some(write_owners_cb) } else { None },
    };
}

unsafe fn release_cursor_part(s: &mut CScopeCursor, err: *mut SiftErrBuf) -> SiftStatus {
    if !s.part.is_null() {
        #[cfg(feature = "testing")]
        {
            let used = unsafe { sift_pg_mcxt_allocated(s.cx) } as usize;
            s.peak = s.peak.max(used);
        }
        let st = unsafe { sift_host_pg_mcxt_reset(s.cx.cast(), err) };
        s.part = ptr::null_mut();
        return st;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_cursor_close_run(
    s_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s = unsafe { &mut *s_ptr.cast::<CScopeCursor>() };
    let st = unsafe { release_cursor_part(s, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { sift_pg_buffile_close(&mut s.file, false, err) }
}

pub(crate) unsafe fn sift_f2b_hook_cursor_begin_pass_run(
    s_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s = unsafe { &mut *s_ptr.cast::<CScopeCursor>() };
    let st = unsafe { sift_f2b_hook_cursor_close_run(s_ptr, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    s.opened = 0;
    s.windows = 0;
    s.max_window = 0;
    s.directory_bytes = 0;
    s.zone_bytes = 0;
    s.peak = 0;
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_cursor_part_run(
    s_ptr: *mut c_void,
    i: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s = unsafe { &mut *s_ptr.cast::<CScopeCursor>() };
    if !s.part.is_null() && s.index == i {
        unsafe { *out = s.part };
        return SiftStatus::Ok;
    }
    let st = unsafe { sift_host_check_interrupts(err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let st = unsafe { release_cursor_part(s, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let pt = match unsafe { input_at(s, i, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let old = unsafe { sift_pg_mcxt_switch(s.cx) };
    s.index = i;
    let mut part: *mut c_void = ptr::null_mut();
    let mut sl_ptr: *mut c_void = ptr::null_mut();
    let mut st = unsafe {
        sift_pg_scan_parts_new(
            s.rel, s.store, s.heap, s.cfg, s.snap, s.pm, 1, &mut part, err,
        )
    };
    if st == SiftStatus::Ok {
        s.part = part;
        st = unsafe {
            sift_pg_scan_parts_add(
                part,
                &pt.d,
                pt.part_id,
                pt.base,
                pt.d.ngranules,
                &mut sl_ptr,
                err,
            )
        };
    }
    if st == SiftStatus::Ok {
        let sl = unsafe { &mut *sl_ptr.cast::<CScopeSlot>() };
        sl.scan = s_ptr;
        sl.end = sl.ng;
        s.source.active_gen = sl.part_gen;
        s.source.active_part_id = sl.part_id;
        s.opened += 1;
        st = unsafe {
            sift_pg_mcxt_create_exact(
                s.cx,
                c"sift scope metadata window".as_ptr(),
                &mut sl.window,
                err,
            )
        };
    }
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    if st == SiftStatus::Ok {
        unsafe { *out = s.part };
    }
    st
}

pub(crate) unsafe fn sift_f2b_hook_cursor_find_run(
    s_ptr: *mut c_void,
    g: u32,
    idx_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s = unsafe { &mut *s_ptr.cast::<CScopeCursor>() };
    unsafe { sift_pg_phase_visit_store(8) };
    let mut lo = 0u32;
    let mut hi = unsafe { (*s.input).nparts };
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        let part = match unsafe { input_at(s, mid, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if part.base <= g {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    unsafe { *idx_out = lo };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_scan_run(
    scan_ptr: *mut c_void,
    b: *mut c_void,
    excl_leaf: i32,
    dims: *const c_void,
    first: u32,
    end: u32,
    mem: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let scan = unsafe { &mut *scan_ptr.cast::<CScopeCursor>() };
    unsafe { sift_pg_phase_visit_store(9) };
    let st = unsafe { sift_f2b_hook_cursor_begin_pass_run(scan_ptr, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut i = 0u32;
    if first != 0 {
        let st = unsafe { sift_f2b_hook_cursor_find_run(scan_ptr, first, &mut i, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let mut sp: *mut c_void = ptr::null_mut();
    let st = unsafe {
        sift_pg_scan_sibling_preagg_open(
            scan.heap, scan.rel, scan.store, scan.cfg, excl_leaf, &mut sp, err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    #[cfg(feature = "testing")]
    {
        scan.granule_visits = 0;
        unsafe { sift_pg_scan_pair_fold(scan.pm, true) };
    }
    let mut status = SiftStatus::Ok;
    let mut g = first;
    while g < end && status == SiftStatus::Ok {
        let mut p_ptr: *mut c_void = ptr::null_mut();
        status = unsafe { sift_f2b_hook_cursor_part_run(scan_ptr, i, &mut p_ptr, err) };
        if status != SiftStatus::Ok {
            break;
        }
        let p = unsafe { &mut *p_ptr.cast::<CScopeParts>() };
        let s = unsafe { &mut *p.s };
        let mut src = CScopeGranSource { raw: [0; 8] };
        status = unsafe { sift_pg_scan_source(p_ptr, &mut src, err) };
        if status != SiftStatus::Ok {
            break;
        }
        let lim = end.min(s.base + s.ng);
        s.end = lim - s.base;
        p.batch_mem = mem;
        p.build = b;
        p.sibling_preagg = sp;
        p.dim_plan = dims;
        p.excl_leaf = excl_leaf;
        let mut did_preagg = false;
        if !sp.is_null() && lim > g && !unsafe { sift_pg_maint_step_lock_waiter() } {
            status =
                unsafe { sift_pg_scan_build_try_preagg(b, &src, g, lim - g, &mut did_preagg, err) };
            if status != SiftStatus::Ok {
                break;
            }
        }
        if did_preagg {
            for gi in (g - s.base)..(lim - s.base) {
                #[cfg(feature = "testing")]
                {
                    scan.granule_visits += 1;
                }
                if unsafe { sift_pg_scan_build_reports(b, s.base + gi) } {
                    status = unsafe {
                        sift_pg_scan_granule_done(
                            p_ptr,
                            s as *mut CScopeSlot as *mut c_void,
                            gi,
                            err,
                        )
                    };
                    if status != SiftStatus::Ok {
                        break;
                    }
                }
            }
            if status != SiftStatus::Ok {
                break;
            }
            unsafe { sift_pg_mem_used(mem) };
            #[cfg(feature = "testing")]
            if g == first && unsafe { (*p.sc).report_progress } {
                status = unsafe { sift_pg_f2_gate(2, err) };
                if status != SiftStatus::Ok {
                    break;
                }
            }
            g = lim;
            i += 1;
            continue;
        }
        while g < lim {
            status = unsafe { sift_host_check_interrupts(err) };
            if status != SiftStatus::Ok || unsafe { sift_pg_maint_step_lock_waiter() } {
                break;
            }
            status = unsafe { sift_pg_scan_build_on_granule(b, &src, g, err) };
            if status != SiftStatus::Ok {
                break;
            }
            #[cfg(feature = "testing")]
            {
                scan.granule_visits += 1;
            }
            if unsafe { sift_pg_scan_build_reports(b, g) } {
                status = unsafe {
                    sift_pg_scan_granule_done(
                        p_ptr,
                        s as *mut CScopeSlot as *mut c_void,
                        g - s.base,
                        err,
                    )
                };
                if status != SiftStatus::Ok {
                    break;
                }
            }
            unsafe { sift_pg_mem_used(mem) };
            #[cfg(feature = "testing")]
            if g == first && unsafe { (*p.sc).report_progress } {
                status = unsafe { sift_pg_f2_gate(2, err) };
                if status != SiftStatus::Ok {
                    break;
                }
            }
            g += 1;
        }
        if unsafe { sift_pg_maint_step_lock_waiter() } {
            break;
        }
        i += 1;
    }
    unsafe { sift_pg_scan_sibling_preagg_close(sp) };
    if status != SiftStatus::Ok {
        return status;
    }
    #[cfg(feature = "testing")]
    unsafe {
        sift_pg_scan_pair_fold(scan.pm, false);
    }
    let st = unsafe { sift_f2b_hook_cursor_close_run(scan_ptr, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    #[cfg(feature = "testing")]
    if unsafe { (*scan.cfg.cast::<super::structs::CScopeCfg>()).report_progress } {
        unsafe { sift_pg_debug1(c"scope summary fold complete".as_ptr()) };
    }
    SiftStatus::Ok
}
