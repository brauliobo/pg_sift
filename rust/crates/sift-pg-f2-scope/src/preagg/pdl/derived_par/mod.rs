//! Pure-Rust port of `src/host_pg/f2_derived_pg_par.c` and `src/host_pg/f2_derived_pg_sched.c`:
//! parallel build/refresh workers, DSM/SharedFileSet/BufFile orchestration, and
//! parallel preagg span scheduling.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;

use crate::f2::preagg::api::abi::{CDerivedBase, CPreaggIndexSpec};
use crate::f2::preagg::common::f2c_phase_visit;
use crate::f2::preagg::derived::abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart,
    SiftPreaggSplitOut,
};
use crate::f2::preagg::derived::par::{
    sift_derived_order_ledger, sift_derived_par_build_bytes, sift_derived_par_build_shape,
    sift_derived_par_dirty_layout, sift_derived_par_dirty_record_cap,
};
use crate::f2::preagg::derived::sched_tail::{
    SiftScheduleRunPlanC, sift_derived_schedule_plan_run,
};
use crate::f2::preagg::derived_ledger_api::sift_derived_append;
use crate::f2::preagg::derived_plan_api::par_exec::{
    DerivedParallelC, sift_rs_derived_par_build_dirty_ranges, sift_rs_derived_par_build_parts,
    sift_rs_derived_par_collect_parts, sift_rs_derived_par_collect_ranges,
    sift_rs_derived_par_collect_shared, sift_rs_derived_par_init_shared,
    sift_rs_derived_par_leader_range, sift_rs_derived_par_sh_size, sift_rs_derived_par_worker_exec,
    sift_rs_derived_par_worker_finish, sift_rs_derived_par_zero_ranges,
};
use crate::f2::preagg::derived_plan_api::sched_exec::{
    CClaimWindow, CParticipant, CSchedule, sift_rs_derived_sched_dispatch,
    sift_rs_derived_sched_execute_claims, sift_rs_derived_sched_visit_parts,
    sift_rs_derived_sched_window_bytes,
};
use crate::f2::preagg::lookup::orch::sift_derived_list_view_end;
use crate::f2::preagg::lookup::rdep::{
    sift_derived_list_view_pack_size, sift_derived_list_view_unpack,
};
use crate::preagg::pdl::derived_am::call_ops_prepare;
use crate::preagg::pdl::derived_am::derived_ops_rs;
use crate::preagg::pdl::derived_am::derived_part_id_rs;
use crate::preagg::pdl::derived_bind::derived_base_of_rs;
use crate::preagg::pdl::*;
use sift_f2_derived::parallel::SiftDerivedBuildShape;

mod barrier;
mod schedule;
pub use crate::preagg::pdl::derived_par::barrier::*;
pub(crate) use crate::preagg::pdl::derived_par::schedule::*;

pub(super) const CLAIM_BYTES: usize = 256 * 1024;

pub(super) use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;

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

        sift_pdl_pg_buf_file_create_file_set(
            files,
            nm.as_ptr().cast_mut().cast(),
            data.cast_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            len as u64,
            0,
            0,
        )
    });
}

pub(crate) unsafe fn sift_host_par_read_range_file(
    files: *mut c_void,
    at: c_int,
    len: usize,
) -> *mut c_void {
    pg_call_val(|| {
        let nm = CString::new(format!("granules-{at}")).unwrap_or_default();
        let a = sift_pdl_pg_read_range(files, nm.as_ptr().cast_mut().cast(), len as u64)?;
        Ok(a)
    })
}

pub(crate) unsafe fn sift_host_par_write_links(
    files: *mut c_void,
    build: *const SiftDerivedBuildPrefix,
) {
    pg_call(|| {
        let wn = sift_pdl_worker_number();
        let nm = CString::new(format!("links-{wn}")).unwrap_or_default();
        let (rows, n, recs) = unsafe {
            (
                (*build).base_rows_rescanned,
                (*build).ledger.n,
                (*build).ledger.records,
            )
        };

        sift_pdl_pg_buf_file_create_file_set(
            files,
            nm.as_ptr().cast_mut().cast(),
            (&raw const rows).cast_mut().cast(),
            (&raw const n).cast_mut().cast(),
            recs.cast(),
            size_of::<u64>() as u64,
            size_of::<c_int>() as u64,
            (n.max(0) as usize * size_of::<SiftDerivedRecord>()) as u64,
        )
    });
}

pub(crate) unsafe fn sift_host_par_collect_links(
    files: *mut c_void,
    nworkers: c_int,
    part_id: u32,
    build: *mut SiftDerivedBuildPrefix,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        pg_call(|| {
            for i in 0..nworkers {
                let nm = CString::new(format!("links-{i}")).unwrap_or_default();
                let a = sift_pdl_pg_read_links(files, nm.as_ptr().cast_mut().cast())?;
                let rows = a.2;
                let n = a.0 as usize;
                let recs = a.1.cast::<SiftDerivedRecord>();
                (*build).base_rows_rescanned += rows;
                let mut eb = sift_abi::SiftErrBuf::zeroed();
                let guard_ptr = build
                    .byte_add(size_of::<SiftDerivedBuildPrefix>())
                    .cast::<c_void>();
                let st = sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
                    for j in 0..n {
                        let rec = recs.add(j);
                        sift_derived_append(build.cast(), rec);
                        if (*rec).link.derived_gen != 0 {
                            let mut teb = sift_abi::SiftErrBuf::zeroed();
                            let _ = crate::host::sift_rs_uncommitted_guard_track_part(
                                guard_ptr.cast(),
                                (&raw const (*rec).part).cast(),
                                part_id,
                                &mut teb,
                            );
                        }
                    }
                });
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
}

pub(super) fn derived_par_abort(index: *mut sift_abi::HostRel, ldr: *mut c_void, entered: bool) {
    let _ = sift_pdl_pg_fsm_note_orphans(index.cast());
    if entered && !ldr.is_null() {
        let _ = sift_pdl_pg_par_end(ldr);
    }
}

pub(super) fn guard_cx_of(build: *mut SiftDerivedBuildPrefix) -> *mut sift_abi::HostMemCtx {
    // offsetof(SiftUncommittedGuard, cx) == 8 (`Relation rel` is at 0).
    unsafe {
        (*(build
            .byte_add(size_of::<SiftDerivedBuildPrefix>() + 8)
            .cast::<*mut c_void>()))
        .cast()
    }
}

pub(super) fn worker_open_base(
    w_buf: *mut c_void,
    mut heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    refresh_heap: u32,
    base_oid: u32,
) -> Result<(*mut c_void, *mut c_void, CDerivedBase), SiftError> {
    if refresh_heap != 0 {
        heap = sift_pdl_pg_table_open(
            u64::from(refresh_heap),
            PDL_ACCESS_SHARE_LOCK,
            u64::from(false),
        )?
        .cast();
        sift_pdl_worker_heap(w_buf, heap.cast());
    }
    let rel = if base_oid == rel_oid(heap.cast()) {
        heap
    } else {
        sift_pdl_pg_index_open(u64::from(base_oid), PDL_ACCESS_SHARE_LOCK, u64::from(false))?.cast()
    };
    let so = sift_pdl_pg_f2_store_open(rel.cast())?;
    let base = derived_base_of_rs(heap, index, rel, so)?;
    Ok((heap.cast(), rel.cast(), base))
}

pub(super) fn par_finish_leader(
    index: *mut sift_abi::HostRel,
    ldr: *mut c_void,
    entered: bool,
    run_res: Result<(), SiftError>,
) -> Result<(), SiftError> {
    if let Err(e) = run_res {
        derived_par_abort(index, ldr, entered);
        return Err(e);
    }
    if entered {
        let _ = sift_pdl_pg_par_end(ldr)?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_derived_build_worker(seg: *mut c_void, toc: *mut c_void) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        pg_call(|| {
            let w_sz = sift_pdl_worker_size();
            let w_buf = palloc_pg(w_sz.max(128), true)?;
            let build = palloc_pg(size_of::<SiftDerivedBuildPrefix>() + 1400, true)?
                .cast::<SiftDerivedBuildPrefix>();
            let sh_sz = { sift_rs_derived_par_sh_size() };
            let _ = sift_pdl_pg_par_worker_begin(w_buf, toc)?;
            let mut wf = [0u64; 6];
            sift_pdl_worker(w_buf, wf.as_mut_ptr().cast());
            let sh = wf[0] as *mut DerivedParallelC;
            let w_parts = wf[1] as *mut c_void;
            let w_index = wf[3] as *mut c_void;
            let w_snap = wf[4] as *mut c_void;
            let w_restored = wf[5] != 0;
            (*build).ledger.header.link_mode = (*sh).link_mode;
            let (w_heap, rel, base) = worker_open_base(
                w_buf,
                wf[2] as *mut sift_abi::HostRel,
                w_index.cast(),
                (*sh).refresh_heap,
                (*sh).base,
            )?;
            if (*sh).has_files {
                sift_pdl_pg_shared_file_set_attach((&raw mut (*sh).files).cast(), seg)?;
            }
            let guard_ptr = build
                .byte_add(size_of::<SiftDerivedBuildPrefix>())
                .cast::<c_void>();
            sift_pdl_pg_uncommitted_guard_init(guard_ptr, w_index)?;
            let lv_bytes = (*sh).lookup_view_bytes;
            if lv_bytes > 0 {
                let mut eb = sift_abi::SiftErrBuf::zeroed();
                let lv = sift_pg_f2_storage::host::try_thunk(&mut eb, || {
                    sift_derived_list_view_unpack(
                        sh.byte_add(sh_sz).cast(),
                        lv_bytes,
                        w_snap,
                        guard_cx_of(build),
                    )
                });
                match lv {
                    Ok(p) => (*build).lookup_view = p.cast(),
                    Err(st) => return Err(crate::guard::err_from_buf(st, &eb)),
                }
            }
            let body_res = (|| -> Result<(), SiftError> {
                if w_restored {
                    sift_pdl_pg_push_active_snapshot(w_snap)?;
                }
                let part_res = (|| -> Result<(), SiftError> {
                    if (*sh).has_patched {
                        let gcx = guard_cx_of(build);
                        let mut eb = sift_abi::SiftErrBuf::zeroed();
                        let st = sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
                            let mut wplan =
                                crate::host::sift_plan_cache_get(base.rel, gcx).cast::<c_void>();
                            crate::host::sift_plan_ensure_hydrated(base.rel, &raw mut wplan, gcx);
                            (*build).plan = wplan;
                        });
                        if st != SiftStatus::Ok {
                            return Err(crate::guard::err_from_buf(st, &eb));
                        }
                    }
                    let mut eb = sift_abi::SiftErrBuf::zeroed();
                    let st = sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
                        sift_rs_derived_par_worker_exec(
                            sh,
                            w_parts,
                            w_heap.cast(),
                            w_index.cast(),
                            &base,
                            build,
                        );
                    });
                    if st != SiftStatus::Ok {
                        return Err(crate::guard::err_from_buf(st, &eb));
                    }
                    Ok(())
                })();
                if !(*build).lookup_view.is_null() {
                    sift_derived_list_view_end((*build).lookup_view.cast());
                    (*build).lookup_view = ptr::null_mut();
                }
                if w_restored {
                    let _ = sift_pdl_pg_pop_active_snapshot();
                }
                part_res?;
                let mut eb = sift_abi::SiftErrBuf::zeroed();
                let st = sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
                    sift_rs_derived_par_worker_finish(sh, build);
                });
                if st != SiftStatus::Ok {
                    return Err(crate::guard::err_from_buf(st, &eb));
                }

                sift_pdl_pg_uncommitted_guard_disarm(guard_ptr)
            })();
            if let Err(_e) = body_res {
                return sift_pdl_pg_uncommitted_guard_rethrow(guard_ptr, 0);
            }
            if rel != w_heap {
                sift_pdl_pg_index_close(rel, PDL_ACCESS_SHARE_LOCK)?;
            }

            sift_pdl_pg_par_worker_end(w_buf)
        });
    }
}

pub(crate) unsafe fn sift_derived_refresh_max_workers(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) -> c_int {
    let fl = sift_pdl_maintenance_flags();
    let max_pw = sift_pdl_max_workers();
    let max_pmw = sift_pdl_max_maintenance_workers();
    if (fl & (1 | 2 | 4 | 8)) != 0
        || sift_pdl_parallel_mode() != 0
        || sift_pdl_parallel_worker() != 0
        || sift_pdl_local(heap.cast()) != 0
        || sift_pdl_local(index.cast()) != 0
        || max_pw <= 0
        || max_pmw <= 0
        || ((fl & 16) != 0 && (fl & 32) == 0)
    {
        return 0;
    }
    let rel_pw = sift_pdl_parallel_workers(heap.cast());
    let cap = max_pmw.min(max_pw);
    if rel_pw >= 0 { rel_pw.min(cap) } else { cap }
}

pub(super) fn par_setup_build_ctx(
    ldr: *mut c_void,
    snapshot: *mut sift_abi::HostSnap,
    view_bytes: usize,
    shared_bytes: u64,
    nworkers: c_int,
) -> Result<Option<[u64; 5]>, SiftError> {
    let sh_sz = ({ sift_rs_derived_par_sh_size() } + view_bytes) as u64;
    let ps = sift_pdl_pg_par_setup(
        i64::from(nworkers),
        ldr,
        c"sift_derived_build_worker".as_ptr().cast_mut().cast(),
        snapshot.cast(),
        sh_sz,
        shared_bytes,
    )?;
    if ps == 0 {
        return Ok(None);
    }
    let mut lf = [0u64; 5];
    sift_pdl_leader(ldr, lf.as_mut_ptr().cast());
    Ok(Some(lf))
}

pub(super) fn par_launch_workers(
    ldr: *mut c_void,
    index: *mut sift_abi::HostRel,
    nworkers: c_int,
) -> Result<bool, SiftError> {
    let amn = sift_pdl_pg_get_am_name(u64::from(rel_am(index.cast())))?;
    let pl = sift_pdl_pg_par_launch(
        i64::from(nworkers),
        ldr,
        amn,
        index.cast(),
        core::ptr::null_mut(),
    )?;
    Ok(pl != 0)
}

pub(crate) unsafe fn sift_derived_parallel_build(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    info: *const c_void,
    parts: *const SiftDerivedSourcePart,
    n: c_int,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        pg_call_val(|| {
            f2c_phase_visit(148);
            let heapoid = rel_oid(heap.cast());
            let indexoid = rel_oid(index.cast());
            let refresh = info.is_null();
            let concurrent = !refresh && sift_pdl_concurrent(info) != 0;
            let ops = derived_ops_rs(index.cast())?;
            let mut nworkers = if refresh {
                sift_derived_refresh_max_workers(heap, index)
            } else {
                sift_pdl_workers(info)
            };
            let preagg = if (*ops).kind == PDL_AM_PREAGG {
                spec
            } else {
                ptr::null()
            };
            let lookup_view = (*build).lookup_view;
            let mut snapshot = if !lookup_view.is_null() {
                (*lookup_view.cast::<crate::shared::CDerivedListBuildView>()).snapshot
            } else {
                ptr::null_mut()
            };
            let mut shape = core::mem::zeroed::<SiftDerivedBuildShape>();
            let ok_shape = sift_pdl_parallel_mode() == 0
                && (lookup_view.is_null() || !snapshot.is_null())
                && sift_derived_par_build_shape(
                    parts,
                    n,
                    nworkers,
                    !preagg.is_null(),
                    !preagg.is_null() && (*preagg).granularity == PDL_PREAGG_GRANULE,
                    !preagg.is_null() && !(*preagg).lookup.decl.is_null(),
                    !preagg.is_null() && !(*preagg).dict_leaves.is_null(),
                    &mut shape,
                );
            if !ok_shape {
                return Ok(false);
            }
            nworkers = shape.nworkers;
            if refresh && snapshot.is_null() {
                let sn = sift_pdl_pg_active_snapshot_set()?;
                snapshot = sn.cast();
            }
            let share =
                { crate::host::sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, nworkers + 1, 1) };
            let mut range_bytes = 0u64;
            let shared_bytes = sift_derived_par_build_bytes(
                &shape,
                n as u32,
                share as u64,
                (*build).budget,
                &mut range_bytes,
            );
            let view_bytes = sift_derived_list_view_pack_size(lookup_view);
            crate::host::sift_f2_journal_flush();
            let pe = sift_pdl_pg_par_enter(u64::from(concurrent))?;
            let ldr = pe;
            let mut entered = true;
            let mut live = false;
            let run_res = (|| -> Result<(), SiftError> {
                let Some(mut lf) =
                    par_setup_build_ctx(ldr, snapshot, view_bytes, shared_bytes, nworkers)?
                else {
                    entered = false;
                    return Ok(());
                };
                {
                    let sh = lf[0] as *mut DerivedParallelC;
                    let ldr_parts = lf[1] as *mut SiftDerivedSourcePart;
                    let seg = lf[3] as *mut c_void;
                    let records = ldr_parts.add(n as usize).cast::<SiftDerivedRecord>();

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
                        rel_oid((*base).rel.cast()),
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
                        lookup_view,
                        view_bytes,
                    );

                    if (*sh).has_files {
                        let _ =
                            sift_pdl_pg_shared_file_set_init((&raw mut (*sh).files).cast(), seg)?;
                    }

                    ptr::copy_nonoverlapping(parts, ldr_parts, n as usize);
                    sift_rs_derived_par_zero_ranges(sh, ldr_parts);

                    entered = false;
                    live = par_launch_workers(ldr, index, nworkers)?;
                    entered = live;
                    if live {
                        let mut eb = sift_abi::SiftErrBuf::zeroed();
                        let st = sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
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
                        });
                        if st != SiftStatus::Ok {
                            return Err(crate::guard::err_from_buf(st, &eb));
                        }
                        let _ = sift_pdl_pg_par_wait(ldr)?;
                        sift_pdl_leader(ldr, lf.as_mut_ptr().cast());
                        let launched = lf[4] as i32;
                        let pid = derived_part_id_rs(index.cast());
                        let st2 = sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
                            if shape.nranges > 0 {
                                sift_rs_derived_par_collect_ranges(
                                    sh, ldr_parts, index, preagg, pid, build,
                                );
                            } else {
                                sift_rs_derived_par_collect_parts(
                                    sh, records, launched, pid, build,
                                );
                            }
                        });
                        if st2 != SiftStatus::Ok {
                            return Err(crate::guard::err_from_buf(st2, &eb));
                        }
                        #[cfg(feature = "testing")]
                        crate::host::sift_f2_build_set_derived_workers(launched);
                    }
                }
                Ok(())
            })();
            par_finish_leader(index, ldr, entered, run_res)?;
            if live {
                sift_derived_order_ledger(&mut (*build).ledger);
            }
            Ok(live)
        })
    }
}
