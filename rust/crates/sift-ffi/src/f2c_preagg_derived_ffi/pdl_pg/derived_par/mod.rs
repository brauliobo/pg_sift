//! Pure-Rust port of `src/host_pg/f2_derived_pg_par.c` and `src/host_pg/f2_derived_pg_sched.c`:
//! parallel build/refresh workers, DSM/SharedFileSet/BufFile orchestration, and
//! parallel preagg span scheduling.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;

use super::derived_am::{call_ops_prepare, derived_ops_rs, derived_part_id_rs};
use super::derived_bind::derived_base_of_rs;
use super::*;
use crate::f2c_preagg_derived_ffi::derived_abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart,
    SiftPreaggSplitOut,
};
use crate::f2c_preagg_derived_ffi::derived_ledger_api::sift_derived_append;
use crate::f2c_preagg_derived_ffi::derived_par_ffi::sift_derived_order_ledger;
use crate::f2c_preagg_derived_ffi::derived_par_ffi::{
    sift_derived_par_build_bytes, sift_derived_par_build_shape, sift_derived_par_dirty_layout,
    sift_derived_par_dirty_record_cap,
};
use crate::f2c_preagg_derived_ffi::derived_plan_api::par_exec::{
    DerivedParallelC, sift_rs_derived_par_build_dirty_ranges, sift_rs_derived_par_build_parts,
    sift_rs_derived_par_collect_parts, sift_rs_derived_par_collect_ranges,
    sift_rs_derived_par_collect_shared, sift_rs_derived_par_init_shared,
    sift_rs_derived_par_leader_range, sift_rs_derived_par_sh_size, sift_rs_derived_par_worker_exec,
    sift_rs_derived_par_worker_finish, sift_rs_derived_par_zero_ranges,
};
use crate::f2c_preagg_derived_ffi::derived_plan_api::sched_exec::{
    CClaimWindow, CParticipant, CSchedule, sift_rs_derived_sched_dispatch,
    sift_rs_derived_sched_execute_claims, sift_rs_derived_sched_visit_parts,
    sift_rs_derived_sched_window_bytes,
};
use crate::f2c_preagg_derived_ffi::derived_sched_tail_ffi::{
    SiftScheduleRunPlanC, sift_derived_schedule_plan_run,
};
use crate::f2c_preagg_derived_ffi::f2c_phase_visit;
use crate::f2c_preagg_derived_ffi::lookup_host_rs::sift_derived_list_view_end;
use crate::f2c_preagg_derived_ffi::lookup_rdep::{
    sift_derived_list_view_pack_size, sift_derived_list_view_unpack,
};
use crate::f2c_preagg_derived_ffi::preagg_api::abi::{CDerivedBase, CPreaggIndexSpec};
use sift_f2_derived::parallel::SiftDerivedBuildShape;

mod part1;
#[allow(unused_imports)]
pub use self::part1::*;
mod part2;
#[allow(unused_imports)]
pub use self::part2::*;

pub(super) const CLAIM_BYTES: usize = 256 * 1024;
pub(super) const SIFT_BUDGET_MAINT_MEM: u64 = 2;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(super) struct ParCommonHead {
    heapoid: u32,
    indexoid: u32,
    concurrent: bool,
    _pad: [u8; 3],
}

/* ---- 1. Parallel BufFile & spill helpers (formerly f2_derived_pg_par.c) ---- */

pub(crate) unsafe fn sift_host_par_spill_range(
    files: *mut c_void,
    at: c_int,
    data: *const c_void,
    len: usize,
) {
    pg_call(|| {
        let nm = CString::new(format!("granules-{at}")).unwrap_or_default();
        let mut a = SiftPdlArgs::default();
        a.i[0] = 5;
        a.i[1] = 0;
        a.p[0] = files;
        a.p[1] = nm.as_ptr().cast_mut().cast();
        a.p[2] = data.cast_mut();
        a.u[0] = len as u64;
        leaf_c(7, &mut a)
    });
}

pub(crate) unsafe fn sift_host_par_read_range_file(
    files: *mut c_void,
    at: c_int,
    len: usize,
) -> *mut c_void {
    pg_call_val(|| {
        let nm = CString::new(format!("granules-{at}")).unwrap_or_default();
        let a = call_c(
            7,
            &[files, nm.as_ptr().cast_mut().cast()],
            &[len as u64],
            &[5, 1],
        )?;
        Ok(a.p[2])
    })
}

pub(crate) unsafe fn sift_host_par_write_links(
    files: *mut c_void,
    build: *const SiftDerivedBuildPrefix,
) {
    pg_call(|| {
        let wn = qa(1, ptr::null(), ptr::null(), 11) as i32;
        let nm = CString::new(format!("links-{wn}")).unwrap_or_default();
        let rows = unsafe { (*build).base_rows_rescanned };
        let n = unsafe { (*build).ledger.n };
        let recs = unsafe { (*build).ledger.records };
        let mut a = SiftPdlArgs::default();
        a.i[0] = 5;
        a.i[1] = 0;
        a.p[0] = files;
        a.p[1] = nm.as_ptr().cast_mut().cast();
        a.p[2] = (&raw const rows).cast_mut().cast();
        a.u[0] = size_of::<u64>() as u64;
        a.p[3] = (&raw const n).cast_mut().cast();
        a.u[1] = size_of::<c_int>() as u64;
        if n > 0 {
            a.p[4] = recs.cast();
            a.u[2] = ((n as usize) * size_of::<SiftDerivedRecord>()) as u64;
        }
        leaf_c(7, &mut a)
    });
}

pub(crate) unsafe fn sift_host_par_collect_links(
    files: *mut c_void,
    nworkers: c_int,
    part_id: u32,
    build: *mut SiftDerivedBuildPrefix,
) {
    pg_call(|| {
        for i in 0..nworkers {
            let nm = CString::new(format!("links-{i}")).unwrap_or_default();
            let a = call_c(7, &[files, nm.as_ptr().cast_mut().cast()], &[], &[5, 2])?;
            let rows = a.u[0];
            let n = a.i[2] as usize;
            let recs = a.p[2].cast::<SiftDerivedRecord>();
            unsafe { (*build).base_rows_rescanned += rows };
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let guard_ptr = unsafe {
                build
                    .cast::<u8>()
                    .add(size_of::<SiftDerivedBuildPrefix>())
                    .cast::<c_void>()
            };
            let st = unsafe {
                crate::f2c_preagg_derived_ffi::host_try::host_try_unit(&mut eb, || {
                    for j in 0..n {
                        let rec = recs.add(j);
                        sift_derived_append(build.cast(), rec);
                        if (*rec).link.derived_gen != 0 {
                            let mut teb = sift_abi::SiftErrBuf::zeroed();
                            let _ = crate::r3_f2_fm_ffi::fsm_release_guard::sift_rs_uncommitted_guard_track_part(
                                guard_ptr.cast(),
                                (&raw const (*rec).part).cast(),
                                part_id,
                                &mut teb,
                            );
                        }
                    }
                })
            };
            if !recs.is_null() {
                let _ = pfree_pg(recs.cast());
            }
            if st != SiftStatus::Ok {
                return Err(crate::guard::err_from_buf(st, &eb));
            }
        }
        Ok(())
    });
}

pub(super) fn derived_par_abort(index: *mut c_void, ldr: *mut c_void, entered: bool) {
    let _ = call_c(7, &[index], &[], &[5, 27]);
    if entered && !ldr.is_null() {
        let _ = call_c(7, &[ldr], &[], &[5, 9]);
    }
}

pub(super) fn guard_cx_of(build: *mut SiftDerivedBuildPrefix) -> *mut c_void {
    // offsetof(SiftUncommittedGuard, cx) == 8 (`Relation rel` is at 0).
    unsafe {
        *(build
            .cast::<u8>()
            .add(size_of::<SiftDerivedBuildPrefix>() + 8)
            .cast::<*mut c_void>())
    }
}

pub(super) fn worker_open_base(
    w_buf: *mut c_void,
    mut heap: *mut c_void,
    index: *mut c_void,
    refresh_heap: u32,
    base_oid: u32,
) -> Result<(*mut c_void, *mut c_void, CDerivedBase), SiftError> {
    if refresh_heap != 0 {
        heap = rel_open_op(0, refresh_heap, PDL_ACCESS_SHARE_LOCK, false)?;
        qa(2, w_buf, heap, 17);
    }
    let rel = if base_oid == rel_oid(heap) {
        heap
    } else {
        rel_open_op(2, base_oid, PDL_ACCESS_SHARE_LOCK, false)?
    };
    let so = call_a(5, &[rel], &[], &[14])?;
    let base = derived_base_of_rs(heap, index, rel, so.u[0] as *mut c_void)?;
    Ok((heap, rel, base))
}

pub(super) fn par_finish_leader(
    index: *mut c_void,
    ldr: *mut c_void,
    entered: bool,
    run_res: Result<(), SiftError>,
) -> Result<(), SiftError> {
    if let Err(e) = run_res {
        derived_par_abort(index, ldr, entered);
        return Err(e);
    }
    if entered {
        let _ = call_c(7, &[ldr], &[], &[5, 9])?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_derived_build_worker(seg: *mut c_void, toc: *mut c_void) {
    pg_call(|| {
        let w_sz = qa(2, ptr::null(), ptr::null(), 99) as usize;
        let w_buf = palloc_pg(w_sz.max(128), true)?;
        let build = palloc_pg(size_of::<SiftDerivedBuildPrefix>() + 1400, true)?
            .cast::<SiftDerivedBuildPrefix>();
        let sh_sz = unsafe { sift_rs_derived_par_sh_size() };
        let _ = call_c(7, &[w_buf, toc], &[], &[5, 10])?;
        let mut wf = [0u64; 6];
        qa(2, w_buf, wf.as_mut_ptr().cast(), 16);
        let sh = wf[0] as *mut DerivedParallelC;
        let w_parts = wf[1] as *mut c_void;
        let w_index = wf[3] as *mut c_void;
        let w_snap = wf[4] as *mut c_void;
        let w_restored = wf[5] != 0;
        unsafe { (*build).ledger.header.link_mode = (*sh).link_mode };
        let (w_heap, rel, base) = worker_open_base(
            w_buf,
            wf[2] as *mut c_void,
            w_index,
            unsafe { (*sh).refresh_heap },
            unsafe { (*sh).base },
        )?;
        if unsafe { (*sh).has_files } {
            let sa = call_c(
                7,
                &[unsafe { (&raw mut (*sh).files).cast() }, seg],
                &[],
                &[5, 4],
            )?;
        }
        let guard_ptr = unsafe {
            build
                .cast::<u8>()
                .add(size_of::<SiftDerivedBuildPrefix>())
                .cast::<c_void>()
        };
        let gi = call_c(7, &[guard_ptr, w_index], &[], &[6, 20])?;
        let lv_bytes = unsafe { (*sh).lookup_view_bytes };
        if lv_bytes > 0 {
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let lv = unsafe {
                crate::f2c_preagg_derived_ffi::host_try::host_try(&mut eb, || {
                    sift_derived_list_view_unpack(
                        sh.cast::<u8>().add(sh_sz).cast(),
                        lv_bytes,
                        w_snap,
                        guard_cx_of(build),
                    )
                })
            };
            match lv {
                Ok(p) => unsafe { (*build).lookup_view = p.cast() },
                Err(st) => return Err(crate::guard::err_from_buf(st, &eb)),
            }
        }
        let body_res = (|| -> Result<(), SiftError> {
            if w_restored {
                let ps = call_a(6, &[w_snap], &[], &[15, 0])?;
            }
            let part_res = (|| -> Result<(), SiftError> {
                if unsafe { (*sh).has_patched } {
                    let gcx = guard_cx_of(build);
                    let mut eb = sift_abi::SiftErrBuf::zeroed();
                    let st = unsafe {
                        crate::f2c_preagg_derived_ffi::host_try::host_try_unit(&mut eb, || {
                            let mut wplan =
                                crate::f2d_storage_ffi::f2_cache_ffi::sift_plan_cache_get(
                                    base.rel,
                                    gcx.cast(),
                                )
                                .cast::<c_void>();
                            crate::f2_fsm_manifest_ffi::mf_rt_tail::sift_plan_ensure_hydrated(
                                base.rel,
                                (&raw mut wplan).cast(),
                                gcx.cast(),
                            );
                            (*build).plan = wplan;
                        })
                    };
                    if st != SiftStatus::Ok {
                        return Err(crate::guard::err_from_buf(st, &eb));
                    }
                }
                let mut eb = sift_abi::SiftErrBuf::zeroed();
                let st = unsafe {
                    crate::f2c_preagg_derived_ffi::host_try::host_try_unit(&mut eb, || {
                        sift_rs_derived_par_worker_exec(
                            sh,
                            w_parts.cast(),
                            w_heap,
                            w_index,
                            &base,
                            build,
                        );
                    })
                };
                if st != SiftStatus::Ok {
                    return Err(crate::guard::err_from_buf(st, &eb));
                }
                Ok(())
            })();
            if !unsafe { (*build).lookup_view }.is_null() {
                unsafe { sift_derived_list_view_end((*build).lookup_view.cast()) };
                unsafe { (*build).lookup_view = ptr::null_mut() };
            }
            if w_restored {
                let _ = call_a(6, &[], &[], &[15, 1]);
            }
            part_res?;
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let st = unsafe {
                crate::f2c_preagg_derived_ffi::host_try::host_try_unit(&mut eb, || {
                    sift_rs_derived_par_worker_finish(sh, build);
                })
            };
            if st != SiftStatus::Ok {
                return Err(crate::guard::err_from_buf(st, &eb));
            }
            let mut gd = SiftPdlArgs::default();
            gd.i[0] = 6;
            gd.i[1] = 21;
            gd.p[0] = guard_ptr;
            leaf_c(7, &mut gd)
        })();
        if let Err(_e) = body_res {
            let mut gr = SiftPdlArgs::default();
            gr.i[0] = 6;
            gr.i[1] = 22;
            gr.p[0] = guard_ptr;
            gr.u[0] = 0;
            return leaf_c(7, &mut gr);
        }
        if rel != w_heap {
            rel_close_op(3, rel, PDL_ACCESS_SHARE_LOCK)?;
        }
        let mut we = SiftPdlArgs::default();
        we.i[0] = 5;
        we.i[1] = 11;
        we.p[0] = w_buf;
        leaf_c(7, &mut we)
    });
}

pub(crate) unsafe fn sift_derived_refresh_max_workers(
    heap: *mut c_void,
    index: *mut c_void,
) -> c_int {
    let fl = qa(1, ptr::null(), ptr::null(), 21);
    let max_pw = qa(1, ptr::null(), ptr::null(), 22) as i32;
    let max_pmw = qa(1, ptr::null(), ptr::null(), 23) as i32;
    if (fl & (1 | 2 | 4 | 8)) != 0
        || qa(1, ptr::null(), ptr::null(), 9) != 0
        || qa(1, ptr::null(), ptr::null(), 10) != 0
        || qa(0, heap, ptr::null(), 26) != 0
        || qa(0, index, ptr::null(), 26) != 0
        || max_pw <= 0
        || max_pmw <= 0
        || ((fl & 16) != 0 && (fl & 32) == 0)
    {
        return 0;
    }
    let rel_pw = qa(0, heap, ptr::null(), 25) as i32;
    let cap = max_pmw.min(max_pw);
    if rel_pw >= 0 { rel_pw.min(cap) } else { cap }
}

pub(super) fn par_setup_build_ctx(
    ldr: *mut c_void,
    snapshot: *mut c_void,
    view_bytes: usize,
    shared_bytes: u64,
    nworkers: c_int,
) -> Result<Option<[u64; 5]>, SiftError> {
    let sh_sz = (unsafe { sift_rs_derived_par_sh_size() } + view_bytes) as u64;
    let ps = call_c(
        7,
        &[ldr, c"sift_derived_build_worker".as_ptr().cast_mut().cast(), snapshot],
        &[sh_sz, shared_bytes],
        &[5, 6, i64::from(nworkers)],
    )?;
    if ps.u[0] == 0 {
        return Ok(None);
    }
    let mut lf = [0u64; 5];
    qa(2, ldr, lf.as_mut_ptr().cast(), 15);
    Ok(Some(lf))
}

pub(super) fn par_launch_workers(
    ldr: *mut c_void,
    index: *mut c_void,
    nworkers: c_int,
) -> Result<bool, SiftError> {
    let amn = call_a(4, &[], &[u64::from(rel_am(index))], &[20])?;
    let pl = call_c(
        7,
        &[ldr, amn.u[0] as *mut c_void, index],
        &[],
        &[5, 7, i64::from(nworkers)],
    )?;
    Ok(pl.u[0] != 0)
}

pub(crate) unsafe fn sift_derived_parallel_build(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const CDerivedBase,
    info: *const c_void,
    parts: *const SiftDerivedSourcePart,
    n: c_int,
    spec: *const c_void,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    pg_call_val(|| {
        f2c_phase_visit(148);
        let heapoid = rel_oid(heap);
        let indexoid = rel_oid(index);
        let refresh = info.is_null();
        let concurrent = !refresh && qa(2, info, ptr::null(), 5) != 0;
        let ops = derived_ops_rs(index)?;
        let mut nworkers = if refresh {
            unsafe { sift_derived_refresh_max_workers(heap, index) }
        } else {
            qa(2, info, ptr::null(), 6) as i32
        };
        let preagg = if unsafe { (*ops).kind } == PDL_AM_PREAGG {
            spec.cast::<CPreaggIndexSpec>()
        } else {
            ptr::null()
        };
        let lookup_view = unsafe { (*build).lookup_view };
        let mut snapshot = if !lookup_view.is_null() {
            unsafe {
                (*lookup_view
                    .cast::<crate::r3_f2_pc_ffi::lookup_route_ffi::CDerivedListBuildView>())
                .snapshot
            }
        } else {
            ptr::null_mut()
        };
        let mut shape = unsafe { core::mem::zeroed::<SiftDerivedBuildShape>() };
        let ok_shape = qa(1, ptr::null(), ptr::null(), 9) == 0
            && (lookup_view.is_null() || !snapshot.is_null())
            && unsafe {
                sift_derived_par_build_shape(
                    parts,
                    n,
                    nworkers,
                    !preagg.is_null(),
                    !preagg.is_null() && (*preagg).granularity == PDL_PREAGG_GRANULE,
                    !preagg.is_null() && !(*preagg).lookup.decl.is_null(),
                    !preagg.is_null() && !(*preagg).dict_leaves.is_null(),
                    &mut shape,
                )
            };
        if !ok_shape {
            return Ok(false);
        }
        nworkers = shape.nworkers;
        if refresh && snapshot.is_null() {
            let sn = call_b(2, &[], &[], &[2, 2])?;
            snapshot = sn.u[0] as *mut c_void;
        }
        let share = unsafe {
            crate::r3_core_ffi::memtrack::sift_mem_budget_bytes(
                SIFT_BUDGET_MAINT_MEM as c_int,
                nworkers + 1,
                1,
            )
        };
        let mut range_bytes = 0u64;
        let shared_bytes = unsafe {
            sift_derived_par_build_bytes(&shape, n as u32, share as u64, (*build).budget, &mut range_bytes)
        };
        let view_bytes = unsafe { sift_derived_list_view_pack_size(lookup_view.cast()) };
        unsafe { crate::f2d_storage_ffi::f2_journal_ffi::ops::sift_f2_journal_flush() };
        let pe = call_c(7, &[], &[u64::from(concurrent)], &[5, 5])?;
        let ldr = pe.u[0] as *mut c_void;
        let mut entered = true;
        let mut live = false;
        let run_res = (|| -> Result<(), SiftError> {
            let Some(mut lf) = par_setup_build_ctx(ldr, snapshot, view_bytes, shared_bytes, nworkers)? else {
                entered = false;
                return Ok(());
            };
            {
                let sh = lf[0] as *mut DerivedParallelC;
                let ldr_parts = lf[1] as *mut SiftDerivedSourcePart;
                let seg = lf[3] as *mut c_void;
                let records = unsafe { ldr_parts.add(n as usize).cast::<SiftDerivedRecord>() };
                unsafe {
                    ptr::write(
                        sh.cast::<ParCommonHead>(),
                        ParCommonHead {
                            heapoid: if refresh { 0 } else { heapoid },
                            indexoid,
                            concurrent,
                            _pad: [0; 3],
                        },
                    );
                    (*sh).refresh_heap = if refresh { heapoid } else { 0 };
                    (*sh).has_files = shape.record_cap == 0;
                    sift_rs_derived_par_init_shared(
                        sh,
                        rel_oid((*base).rel),
                        n,
                        shape.nranges,
                        0,
                        0,
                        range_bytes as usize,
                        share as u64,
                        shape.record_cap,
                        false,
                        !refresh,
                        ptr::null(),
                        build,
                        lookup_view.cast(),
                        view_bytes,
                    );
                }
                if unsafe { (*sh).has_files } {
                    let _ = call_c(
                        7,
                        &[unsafe { (&raw mut (*sh).files).cast() }, seg],
                        &[],
                        &[5, 3],
                    )?;
                }
                unsafe {
                    ptr::copy_nonoverlapping(parts, ldr_parts, n as usize);
                    sift_rs_derived_par_zero_ranges(sh, ldr_parts);
                }
                entered = false;
                live = par_launch_workers(ldr, index, nworkers)?;
                entered = live;
                if live {
                    let mut eb = sift_abi::SiftErrBuf::zeroed();
                    let st = unsafe {
                        crate::f2c_preagg_derived_ffi::host_try::host_try_unit(&mut eb, || {
                            if shape.nranges > 0 {
                                sift_rs_derived_par_leader_range(
                                    sh, ldr_parts, heap, index, base, preagg, build,
                                );
                            } else {
                                sift_rs_derived_par_build_parts(
                                    sh,
                                    parts,
                                    heap,
                                    index,
                                    base,
                                    spec,
                                    build,
                                    ptr::null_mut(),
                                );
                            }
                        })
                    };
                    if st != SiftStatus::Ok {
                        return Err(crate::guard::err_from_buf(st, &eb));
                    }
                    let _ = call_c(7, &[ldr], &[], &[5, 8])?;
                    qa(2, ldr, lf.as_mut_ptr().cast(), 15);
                    let launched = lf[4] as i32;
                    let pid = derived_part_id_rs(index);
                    let st2 = unsafe {
                        crate::f2c_preagg_derived_ffi::host_try::host_try_unit(&mut eb, || {
                            if shape.nranges > 0 {
                                sift_rs_derived_par_collect_ranges(
                                    sh, ldr_parts, index, preagg, pid, build,
                                );
                            } else {
                                sift_rs_derived_par_collect_parts(
                                    sh, records, launched, pid, build,
                                );
                            }
                        })
                    };
                    if st2 != SiftStatus::Ok {
                        return Err(crate::guard::err_from_buf(st2, &eb));
                    }
                    #[cfg(feature = "testing")]
                    unsafe {
                        crate::f2d_storage_ffi::test_sql::stats::sift_f2_build_set_derived_workers(
                            launched,
                        );
                    }
                }
            }
            Ok(())
        })();
        par_finish_leader(index, ldr, entered, run_res)?;
        if live {
            unsafe { sift_derived_order_ledger(&mut (*build).ledger) };
        }
        Ok(live)
    })
}
