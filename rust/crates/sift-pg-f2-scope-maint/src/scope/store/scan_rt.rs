use super::impact_slice::{InputSliceAccC, sift_rs_f2b_input_slice_accum};
use super::pack_open::sift_rs_f2b_scope_file_seek;
use super::pg_leaf::{
    create_temp_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_switch, sift_pg_mem_used,
    sift_pg_part_open_desc,
};
#[cfg(feature = "testing")]
use super::pg_leaf::{debug1_str, sift_pg_mcxt_allocated};
use super::structs::CScopeSlot;
use super::{INVALID_BLOCK_NUMBER, SIFT_PAGE_PAYLOAD};
use crate::c::sift_host_check_interrupts;
use crate::scope::store::Phase;
use crate::scope::store::chunk::cow::sift_f2b_hook_scope_write;
use crate::scope::store::delta::rt::sift_host_pg_mcxt_reset;
use crate::scope::store::types::{
    CManifestRead, CScopeCursor, CScopeGranSource, CScopeInput, CScopeInputPart,
    CScopePartMapEntry, CScopePartSource, CSourcePage, sift_pg_buffile_close,
    sift_pg_buffile_read_exact, sift_pg_buffile_write, sift_pg_fileset_create_parts,
    sift_pg_fileset_export_close, sift_pg_fileset_open_parts_rd, sift_pg_limit_exceeded_err,
    sift_pg_maint_step_lock_waiter, sift_pg_mcxt_create_exact, sift_pg_mcxt_parent,
    sift_pg_scan_build_on_granule, sift_pg_scan_build_reports, sift_pg_scan_build_try_preagg,
    sift_pg_scan_granule_done, sift_pg_scan_parts_add, sift_pg_scan_parts_new,
    sift_pg_scan_sibling_preagg_close, sift_pg_scan_sibling_preagg_open, sift_pg_scan_source,
    sift_pg_source_begin, sift_pg_source_next, sift_pg_struct_walk_partitions,
};
#[cfg(feature = "testing")]
use crate::scope::store::types::{gate_scope_lookup, sift_pg_scan_pair_fold};
use crate::shared::{CSiftPartTailView, CSiftPartitionEntry};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::pg::frame::pg_rs_call;
const SIFT_SOURCE_CURSOR_BYTES: usize = 2824;
/* ---- 2. Build-scan cursor hooks (replaces f2_scope_pg_storage.c part 1) ---- */
use crate::f2::scope::store::absorb_rt::part_at_wm as part_at_watermark;
unsafe fn input_add(
    scan: &mut CScopeCursor,
    d: &CSiftPartDesc,
    part_id: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let inp = &mut *scan.input;
        let mut part = CScopeInputPart {
            d: *d,
            part_id,
            base: inp.granules,
            _pad: 0,
        };
        Phase::InputAdd.visit();
        if part.d.ngranules == 0 {
            let old = sift_pg_mcxt_switch(scan.cx);
            let mut pt = ptr::null_mut();
            let st = crate::status_of(
                err,
                sift_pg_part_open_desc(
                    scan.rel,
                    core::ptr::from_ref(d).cast(),
                    part_id as u32,
                    &mut pt,
                ),
            );
            if st == SiftStatus::Ok {
                part.d.ngranules = (*pt).hdr.ngranules;
            }
            let _ = sift_pg_mcxt_switch(old);
            let _ = sift_host_pg_mcxt_reset(scan.cx, err);
            if st != SiftStatus::Ok {
                return st;
            }
            if part.d.ngranules == 0 {
                return SiftStatus::Ok;
            }
        }
        if inp.nparts == u32::MAX || part.d.ngranules > u32::MAX - inp.granules {
            return crate::status_of(
                err,
                sift_pg_limit_exceeded_err(
                    c"too many granules for a scope summary".as_ptr(),
                    c"A scope summary can address at most 4294967295 granules.".as_ptr(),
                ),
            );
        }
        let local_len = inp.local.len() as u32;
        if inp.nparts < local_len {
            inp.local[inp.nparts as usize] = part;
        } else {
            if scan.file.is_null() {
                crate::try_status!(crate::status_of(
                    err,
                    sift_pg_fileset_create_parts(inp.files.as_mut_ptr().cast(), &mut scan.file)
                ));
                crate::try_status!(crate::status_of(
                    err,
                    sift_pg_buffile_write(
                        scan.file,
                        inp.local.as_ptr().cast(),
                        size_of::<[CScopeInputPart; 12]>() as u64
                    )
                ));
                ptr::write_bytes(inp.local.as_mut_ptr(), 0, inp.local.len());
            }
            crate::try_status!(crate::status_of(
                err,
                sift_pg_buffile_write(
                    scan.file,
                    (&raw const part).cast(),
                    size_of::<CScopeInputPart>() as u64
                )
            ));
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
        let _ = sift_rs_f2b_input_slice_accum(
            &mut acc,
            d.part_gen,
            d.nrows,
            d.nbytes,
            part.d.ngranules,
            part_id,
            SIFT_PAGE_PAYLOAD as u64,
        );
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
}
unsafe fn capture_entry(
    scan: &mut CScopeCursor,
    entry: &CSiftPartitionEntry,
    flags: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut c_buf = [0u64; SIFT_SOURCE_CURSOR_BYTES / 8];
        let mut pg: CSourcePage = core::mem::zeroed();
        Phase::CaptureEntry.visit();
        sift_pg_source_begin(c_buf.as_mut_ptr().cast(), entry);
        loop {
            let mut has = false;
            crate::try_status!(crate::status_of(
                err,
                sift_pg_source_next(
                    scan.rel,
                    entry,
                    c_buf.as_mut_ptr().cast(),
                    &mut pg,
                    &mut has
                )
            ));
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
                    crate::try_status!(input_add(scan, &pg.parts[i], entry.part_id, err));
                }
            }
        }
        SiftStatus::Ok
    }
}
unsafe extern "C" fn capture_part_cb(
    _rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    t: *const CSiftPartTailView,
    _v: u64,
    arg: *mut c_void,
) -> bool {
    unsafe {
        let s = &mut *arg.cast::<CScopeCursor>();
        (*s.input).has_l0 |= (*t).l0_head != INVALID_BLOCK_NUMBER;
        pg_rs_call(s.rel, |eb| capture_entry(s, &*e, 0, eb));
        false
    }
}
unsafe fn input_at(
    scan: &mut CScopeCursor,
    i: u32,
    err: &mut SiftErrBuf,
) -> Result<CScopeInputPart, SiftStatus> {
    unsafe {
        let inp = &mut *scan.input;
        Phase::InputAt.visit();
        if inp.nparts <= inp.local.len() as u32 {
            return Ok(inp.local[i as usize]);
        }
        if scan.file.is_null() {
            let parent = sift_pg_mcxt_parent(scan.cx);
            crate::check_status(crate::status_of(
                err,
                sift_pg_fileset_open_parts_rd(
                    parent,
                    inp.files.as_mut_ptr().cast(),
                    &mut scan.file,
                ),
            ))?;
            scan.next = 0;
        }
        if scan.next != i {
            crate::check_status(crate::status_of(
                err,
                sift_rs_f2b_scope_file_seek(
                    scan.file,
                    u64::from(i) * (size_of::<CScopeInputPart>() as u64),
                ),
            ))?;
        }
        let mut part: CScopeInputPart = core::mem::zeroed();
        crate::check_status(crate::status_of(
            err,
            sift_pg_buffile_read_exact(
                scan.file,
                (&raw mut part).cast(),
                size_of::<CScopeInputPart>() as u64,
            ),
        ))?;
        scan.next = i + 1;
        Ok(part)
    }
}
unsafe extern "C" fn write_parts_cb(arg: *mut c_void, out: *mut c_void) {
    unsafe {
        let s = &mut *arg.cast::<CScopeCursor>();
        Phase::WriteParts.visit();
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
                crate::try_status!(crate::status_of(
                    eb,
                    sift_f2b_hook_scope_write(
                        out.cast(),
                        (&raw const e).cast(),
                        size_of::<CScopePartMapEntry>() as u64
                    )
                ));
            }
            crate::status_of(eb, sift_pg_buffile_close(&mut s.file, false))
        });
    }
}
unsafe extern "C" fn write_owners_cb(arg: *mut c_void, out: *mut c_void) {
    unsafe {
        let s = &mut *arg.cast::<CScopeCursor>();
        Phase::WriteOwners.visit();
        pg_rs_call(s.rel, |eb| {
            let n = (*s.input).nparts;
            for i in 0..n {
                let p = match input_at(s, i, eb) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                crate::try_status!(crate::status_of(
                    eb,
                    sift_f2b_hook_scope_write(
                        out.cast(),
                        (&raw const p.part_id).cast(),
                        size_of::<u64>() as u64
                    )
                ));
            }
            crate::status_of(eb, sift_pg_buffile_close(&mut s.file, false))
        });
    }
}
pub(crate) unsafe fn sift_f2b_hook_snapshot_run(
    rel: *mut HostRel,
    version: &mut u64,
    out_ptr: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        Phase::Snapshot.visit();
        let inp =
            (crate::f2::scope::store::common::host_alloc_cur(size_of::<CScopeInput>(), true, err))
                .cast::<CScopeInput>();
        if inp.is_null() {
            return SiftStatus::ErrOom;
        }
        let cx = match create_temp_mcxt(c"sift scope manifest".as_ptr(), err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut sc: CScopeCursor = core::mem::zeroed();
        sc.rel = rel;
        sc.input = inp;
        sc.cx = cx;
        let st = crate::status_of(
            err,
            sift_pg_struct_walk_partitions(rel, capture_part_cb, (&raw mut sc).cast(), version),
        );
        let _ = sift_host_pg_mcxt_delete(cx, err);
        if st != SiftStatus::Ok {
            let _ = crate::status_of(err, sift_pg_buffile_close(&mut sc.file, true));
            return st;
        }
        crate::try_status!(crate::status_of(
            err,
            sift_pg_fileset_export_close(&mut sc.file)
        ));
        #[cfg(feature = "testing")]
        debug1_str(&format!(
            "scope summary manifest parts={} max={}",
            sc.descriptors, sc.max_parts
        ));
        *out_ptr = inp.cast();
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_capture_run(
    scan_ptr: *mut CScopeCursor,
    mr_ptr: *const CManifestRead,
    flags: u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        Phase::Capture.visit();
        let (scan, mr) = (&mut *scan_ptr, &*mr_ptr);
        let inp =
            (crate::f2::scope::store::common::host_alloc_cur(size_of::<CScopeInput>(), true, err))
                .cast::<CScopeInput>();
        if inp.is_null() {
            return SiftStatus::ErrOom;
        }
        scan.input = inp;
        for entry in sift_pg_base::guard::opt_slice(mr.entries, mr.n.max(0) as usize) {
            crate::try_status!(capture_entry(scan, entry, flags, err));
        }
        crate::status_of(err, sift_pg_fileset_export_close(&mut scan.file))
    })
}
pub(crate) unsafe fn sift_f2b_hook_cursor_source(scan_ptr: *mut CScopeCursor) {
    let scan = unsafe { &mut *scan_ptr };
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
        arg: scan_ptr.cast(),
        write: Some(write_parts_cb),
        write_owners: if pa { Some(write_owners_cb) } else { None },
    };
}
unsafe fn release_cursor_part(s: &mut CScopeCursor) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        if !s.part.is_null() {
            #[cfg(feature = "testing")]
            {
                let used = sift_pg_mcxt_allocated(s.cx) as usize;
                s.peak = s.peak.max(used);
            }
            let st = sift_host_pg_mcxt_reset(s.cx, err);
            s.part = ptr::null_mut();
            return st;
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_cursor_close_run(
    s_ptr: *mut CScopeCursor,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &mut *s_ptr;
        release_cursor_part(s)?;
        sift_pg_buffile_close(&mut s.file, false)
    }
}
pub(crate) unsafe fn sift_f2b_hook_cursor_begin_pass_run(
    s_ptr: *mut CScopeCursor,
) -> Result<(), sift_host::SiftError> {
    let s = unsafe { &mut *s_ptr };
    unsafe { sift_f2b_hook_cursor_close_run(s_ptr) }?;
    s.opened = 0;
    s.windows = 0;
    s.max_window = 0;
    s.directory_bytes = 0;
    s.zone_bytes = 0;
    s.peak = 0;
    Ok(())
}
pub(crate) unsafe fn sift_f2b_hook_cursor_part_run(
    s_ptr: *mut CScopeCursor,
    i: u32,
    out: &mut *mut crate::scope::store::structs::CScopeParts,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let s = unsafe { &mut *s_ptr };
        if !s.part.is_null() && s.index == i {
            *out = s.part;
            return SiftStatus::Ok;
        }
        crate::try_status!(unsafe { sift_host_check_interrupts(err) });
        let st = unsafe { crate::status_of(err, release_cursor_part(s)) };
        if st != SiftStatus::Ok {
            return st;
        }
        let pt = match unsafe { input_at(s, i, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let old = unsafe { sift_pg_mcxt_switch(s.cx) };
        s.index = i;
        let mut part = ptr::null_mut();
        let mut sl_ptr = ptr::null_mut();
        let mut st = unsafe {
            crate::status_of(
                err,
                sift_pg_scan_parts_new(s.rel, s.store, s.heap, s.cfg, s.snap, s.pm, 1, &mut part),
            )
        };
        if st == SiftStatus::Ok {
            s.part = part;
            st = unsafe {
                crate::status_of(
                    err,
                    sift_pg_scan_parts_add(
                        part,
                        &pt.d,
                        pt.part_id,
                        pt.base,
                        pt.d.ngranules,
                        &mut sl_ptr,
                    ),
                )
            };
        }
        if st == SiftStatus::Ok {
            let sl = unsafe { &mut *sl_ptr.cast::<CScopeSlot>() };
            sl.scan = s_ptr.cast();
            sl.end = sl.ng;
            s.source.active_gen = sl.part_gen;
            s.source.active_part_id = sl.part_id;
            s.opened += 1;
            st = unsafe {
                crate::status_of(
                    err,
                    sift_pg_mcxt_create_exact(
                        s.cx,
                        c"sift scope metadata window".as_ptr(),
                        &mut sl.window,
                    ),
                )
            };
        }
        let _ = unsafe { sift_pg_mcxt_switch(old) };
        if st == SiftStatus::Ok {
            *out = s.part;
        }
        st
    })
}
pub(crate) unsafe fn sift_f2b_hook_cursor_find_run(
    s_ptr: *mut CScopeCursor,
    g: u32,
    idx_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let s = &mut *s_ptr;
        Phase::CursorFind.visit();
        let (mut lo, mut hi) = (0u32, (*s.input).nparts);
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            let part = match input_at(s, mid, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
            if part.base <= g {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        *idx_out = lo;
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_scan_run(
    scan_ptr: *mut CScopeCursor,
    b: *mut crate::cube::abi::RustScopeBuild,
    excl_leaf: i32,
    dims: *const c_void,
    first: u32,
    end: u32,
    mem: *mut u8,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let scan = unsafe { &mut *scan_ptr };
        Phase::Scan.visit();
        crate::try_status!(unsafe {
            crate::status_of(err, sift_f2b_hook_cursor_begin_pass_run(scan_ptr))
        });
        let mut i = 0u32;
        if first != 0 {
            crate::try_status!(unsafe {
                crate::status_of(err, sift_f2b_hook_cursor_find_run(scan_ptr, first, &mut i))
            });
        }
        let mut sp = ptr::null_mut();
        crate::try_status!(unsafe {
            crate::status_of(
                err,
                sift_pg_scan_sibling_preagg_open(
                    scan.heap, scan.rel, scan.store, scan.cfg, excl_leaf, &mut sp,
                ),
            )
        });
        #[cfg(feature = "testing")]
        {
            scan.granule_visits = 0;
            unsafe { sift_pg_scan_pair_fold(scan.pm, true) };
        }
        let mut status = SiftStatus::Ok;
        let mut g = first;
        while g < end && status == SiftStatus::Ok {
            let mut p_ptr = ptr::null_mut();
            status = unsafe {
                crate::status_of(err, sift_f2b_hook_cursor_part_run(scan_ptr, i, &mut p_ptr))
            };
            if status != SiftStatus::Ok {
                break;
            }
            let p = unsafe { &mut *p_ptr };
            let s = unsafe { &mut *p.s };
            let mut src = CScopeGranSource { raw: [0; 8] };
            status = unsafe { crate::status_of(err, sift_pg_scan_source(p_ptr, &mut src)) };
            if status != SiftStatus::Ok {
                break;
            }
            let lim = end.min(s.base + s.ng);
            s.end = lim - s.base;
            #[cfg(feature = "testing")]
            super::pg_leaf::span(&format!(
                "claim {} {} {} {}",
                unsafe { sift_pg_base::pg::externs::MyProcPid },
                s.part_gen,
                g - s.base,
                s.end
            ));
            p.batch_mem = mem.cast();
            p.build = b;
            p.sibling_preagg = sp;
            p.dim_plan = dims;
            p.excl_leaf = excl_leaf;
            let mut did_preagg = false;
            if !sp.is_null() && lim > g && !sift_pg_maint_step_lock_waiter() {
                status = unsafe {
                    crate::status_of(
                        err,
                        sift_pg_scan_build_try_preagg(b, &src, g, lim - g, &mut did_preagg),
                    )
                };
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
                            crate::status_of(
                                err,
                                sift_pg_scan_granule_done(
                                    p_ptr,
                                    (s as *mut CScopeSlot as *mut u8).cast(),
                                    gi,
                                ),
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
                    status = unsafe { crate::status_of(err, gate_scope_lookup()) };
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
                if status != SiftStatus::Ok || sift_pg_maint_step_lock_waiter() {
                    break;
                }
                status =
                    unsafe { crate::status_of(err, sift_pg_scan_build_on_granule(b, &src, g)) };
                if status != SiftStatus::Ok {
                    break;
                }
                #[cfg(feature = "testing")]
                {
                    scan.granule_visits += 1;
                }
                if unsafe { sift_pg_scan_build_reports(b, g) } {
                    status = unsafe {
                        crate::status_of(
                            err,
                            sift_pg_scan_granule_done(
                                p_ptr,
                                (s as *mut CScopeSlot as *mut u8).cast(),
                                g - s.base,
                            ),
                        )
                    };
                    if status != SiftStatus::Ok {
                        break;
                    }
                }
                unsafe { sift_pg_mem_used(mem) };
                #[cfg(feature = "testing")]
                if g == first && unsafe { (*p.sc).report_progress } {
                    status = unsafe { crate::status_of(err, gate_scope_lookup()) };
                    if status != SiftStatus::Ok {
                        break;
                    }
                }
                g += 1;
            }
            if sift_pg_maint_step_lock_waiter() {
                break;
            }
            i += 1;
        }
        unsafe { sift_pg_scan_sibling_preagg_close(sp.cast()) };
        if status != SiftStatus::Ok {
            return status;
        }
        #[cfg(feature = "testing")]
        unsafe {
            sift_pg_scan_pair_fold(scan.pm, false);
        }
        crate::try_status!(unsafe {
            crate::status_of(err, sift_f2b_hook_cursor_close_run(scan_ptr))
        });
        #[cfg(feature = "testing")]
        if unsafe { (*scan.cfg.cast::<super::structs::CScopeCfg>()).report_progress } {
            let pid = unsafe { sift_pg_base::pg::externs::MyProcPid };
            debug1_str(&format!(
                "scope summary fold pid={pid} first={first} end={end} spans={} windows={} max={} peak={} dir={} zones={}",
                scan.opened,
                scan.windows,
                scan.max_window,
                scan.peak,
                scan.directory_bytes,
                scan.zone_bytes
            ));
        }
        SiftStatus::Ok
    })
}
