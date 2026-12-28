use crate::cd::fold::sift_rs_col_delta_gc;
use crate::cd::gc_orch::sift_tbl_cd_test_classify_entry;
use crate::common::INVALID_BLOCK_NUMBER;
use crate::f2::api_dml_scan::{
    sift_tbl_f2_parallelscan_estimate, sift_tbl_f2_parallelscan_initialize,
};
use crate::f2::api_slot_vac::{
    sift_tbl_f2_fetch_filter_page, sift_tbl_f2_index_fetch_begin_rs, sift_tbl_f2_index_fetch_end,
};
use crate::f2::vm::{CVmOrphanSeen, SiftTblVmVacuumOptsArgs, sift_tbl_vm_vacuum_opts};
use crate::host::{
    collect_range_inner, pg_mcxt_delete, pg_mcxt_reset, sift_f2_gbuf_unref,
    sift_f2_locate_published_if, sift_f2_par_plan_stream, sift_f2_scan_morsel,
    sift_f2_scan_morsel_begin, sift_f2_store_morsel_stream, sift_f2_store_scan_close,
    sift_f2_store_scan_morsel, sift_f2_store_scan_open, sift_f2s3_chk_mcxt_create_try,
    sift_r3_mcxt_current, sift_r3_mcxt_switch, sift_rs_shm_tid_lease_floor, sift_stage_find_delete,
    store_open_impl,
};
use crate::host::{sift_f2_step_budget, sift_f2_store_par_stream};
use crate::leaf::SIFT_TBL_OFFMASK_WORDS;
use crate::leaf::dml::sift_tbl_f2_tid_reset;
use crate::leaf::lock::xid_fxid_at;
use crate::leaf::scan::sift_rs_test_last_scan_work;
use crate::leaf::{CSiftF2PgIo, SiftF2PgVmOpTryArgs, c_op, d2_op, sift_f2_pg_vm_op_try};
use crate::types::{CSiftF2Loc, CSiftPartitionEntry};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::externs::{sift_r3_host_mcxt_allocated, sift_r3_host_read_next_fxid};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::common::CFullTransactionId;
static LAST_PLAN_PEAK: AtomicUsize = AtomicUsize::new(0);
static LAST_PAR_BYTES: AtomicUsize = AtomicUsize::new(0);
pub unsafe extern "C" fn sift_rs_test_plan_index_run(
    index_rel: *mut HostRel,
    scan: *mut c_void,
    probe_scan: *mut c_void,
    bytes: usize,
    ref_size: usize,
    out_buf: *mut c_char,
    cap: usize,
) {
    let leaf: c_int = 0;
    let mut probe = CTestPlanProbe {
        rel: index_rel,
        index: probe_scan.cast(),
        table: ptr::null_mut(),
        ref_size,
        last: 0,
        rows: 0,
        refs: 0,
        granules: 0,
        staged: 0,
    };
    let p_ptr = ptr::from_mut(&mut probe).cast();
    let pdel = crate::types::CSiftPendDelIndex {
        tid_min: 0,
        tid_max: u64::MAX,
        blk_bloom: u64::MAX,
        n: 0,
        mask: 0,
        htab: ptr::null(),
        lookup: Some(sift_rs_test_plan_staged_dead),
        arg: p_ptr,
        parent: ptr::null(),
    };
    unsafe {
        sift_f2_scan_morsel_begin(
            probe_scan,
            sift_rs_test_plan_count_batch as *const c_void,
            p_ptr,
            &leaf,
            1,
            ptr::from_ref(&pdel).cast(),
        );
        let pk = sift_f2_par_plan_stream(
            scan,
            bytes,
            sift_rs_test_plan_probe_page as *const c_void,
            p_ptr,
        );
        LAST_PLAN_PEAK.store(pk, Ordering::Relaxed);
    }
    let s = format!(
        "{} refs {} granules {} staged {} rows",
        probe.refs, probe.granules, probe.staged, probe.rows
    );
    write_c_str(out_buf, cap, &s);
}
fn write_c_str(out_buf: *mut c_char, cap: usize, s: &str) {
    let b = s.as_bytes();
    let n = b.len().min(cap.saturating_sub(1));
    unsafe {
        ptr::copy_nonoverlapping(b.as_ptr(), out_buf.cast(), n);
        *out_buf.add(n) = 0;
    }
}
pub unsafe extern "C" fn sift_rs_test_maint_budgeted_vm_seed(
    rel: *mut HostRel,
    budget: i32,
    oldest_out: *mut u64,
) -> u64 {
    unsafe {
        let cap = sift_f2_step_budget();
        let mut old_x = 0u64;
        let mut eb = SiftErrBuf::default();
        let _ = sift_f2_pg_vm_op_try(
            rel,
            14,
            0,
            0,
            0,
            0,
            SiftF2PgVmOpTryArgs {
                p0: ptr::null_mut(),
                p1: ptr::null_mut(),
                cp0: ptr::null(),
                cp1: ptr::null(),
                out_u64: &mut old_x,
                out_b: ptr::null_mut(),
                err: &mut eb,
            },
        );
        *oldest_out = xid_fxid_at(sift_r3_host_read_next_fxid(), old_x as u32);
        cap.saturating_sub(cap.min(budget.max(0) as u64))
    }
}
pub unsafe extern "C" fn sift_rs_test_plan_table_run(
    rel: *mut HostRel,
    snap: *mut c_void,
    bytes: usize,
    ref_size: usize,
    out_buf: *mut c_char,
    cap: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let store = store_open_impl(rel)?;
                let leaf: c_int = 0;
                let mut opts: crate::types::CSiftStoreScanOpts = FromZeros::new_zeroed();
                opts.rel = rel;
                opts.store = store;
                opts.snap = snap.cast();
                opts.leaves = &leaf;
                opts.nleaves = 1;
                let mut probe = CTestPlanProbe {
                    rel,
                    index: ptr::null_mut(),
                    table: ptr::null_mut(),
                    ref_size,
                    last: 0,
                    rows: 0,
                    refs: 0,
                    granules: 0,
                    staged: 0,
                };
                let scan = sift_f2_store_scan_open(ptr::from_ref(&opts));
                let tbl = sift_f2_store_scan_open(ptr::from_ref(&opts));
                probe.table = tbl;
                {
                    sift_f2_store_morsel_stream(
                        tbl,
                        sift_rs_test_plan_staged_dead as *mut c_void,
                        ptr::from_mut(&mut probe).cast(),
                    );
                    let pk = sift_f2_store_par_stream(
                        scan,
                        bytes,
                        sift_rs_test_plan_probe_page as *const c_void,
                        ptr::from_mut(&mut probe).cast(),
                    );
                    LAST_PLAN_PEAK.store(pk, Ordering::Relaxed);
                    sift_f2_store_scan_close(tbl);
                    sift_f2_store_scan_close(scan);
                }
                let s = format!(
                    "{} refs {} granules {} staged {} rows",
                    probe.refs, probe.granules, probe.staged, probe.rows
                );
                write_c_str(out_buf, cap, &s);
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe extern "C" fn sift_rs_test_vm_lease_floor(
    oid: u32,
    next_vb: i64,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let rel = test_open_rel(oid, 1, false)?;
            let cloc = crate::leaf::file_locator(rel);
            let sloc = sift_shm::RelFileLocator {
                spc_oid: cloc.spc_oid,
                db_oid: cloc.db_oid,
                rel_number: cloc.rel_number,
            };
            let mut floor = 0u64;
            let mut interrupted = false;
            let have = unsafe {
                sift_rs_shm_tid_lease_floor(&sloc, next_vb as u64, &mut floor, &mut interrupted)
            };
            test_close_rel(rel, 1);
            unsafe { *out = if have { floor as i64 } else { -1 } };
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}
#[repr(C)]
#[derive(Debug)]
pub struct CTestPlanProbe {
    pub rel: *mut HostRel,
    pub index: *mut HostRel,
    pub table: *mut c_void,
    pub ref_size: usize,
    pub last: u64,
    pub rows: u64,
    pub refs: u32,
    pub granules: u32,
    pub staged: u32,
}
#[repr(C)]
struct CParPlanPrefix {
    refs: *mut c_void,
    ref_bytes: usize,
    nrefs: u32,
    _pad0: u32,
    staged_dead: *mut u64,
    nstaged: u32,
}
#[repr(C)]
struct CF2BatchPrefix {
    _views: *const c_void,
    _tid: *const u64,
    live: *const u64,
    _scores: *const f32,
    _maybe: *const u64,
    _part: *const c_void,
    n: c_int,
}
pub unsafe extern "C" fn sift_rs_test_filter_pages_run(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    pages: *const usize,
    npages: c_int,
    n: c_int,
    out_growth: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let cur = unsafe { sift_r3_mcxt_current() };
            let cx = crate::leaf::alloc_mcxt(cur, c"sift test filter pages")?;
            let old = unsafe { sift_r3_mcxt_switch(cx.cast()) };
            let fetch = unsafe { sift_tbl_f2_index_fetch_begin_rs(rel) };
            let before = unsafe { sift_r3_host_mcxt_allocated(cx.cast(), true) };
            let np = npages.max(1) as usize;
            for i in 0..n.max(0) as usize {
                let mut mask = [u64::MAX; SIFT_TBL_OFFMASK_WORDS];
                let ip = unsafe { *pages.add(i % np) } as *const u16;
                let vb = unsafe { (u32::from(*ip) << 16) | u32::from(*ip.add(1)) };
                unsafe { sift_tbl_f2_fetch_filter_page(fetch, snap, vb, mask.as_mut_ptr()) };
            }
            let growth = unsafe { sift_r3_host_mcxt_allocated(cx.cast(), true) }
                .saturating_sub(before) as i64;
            unsafe {
                sift_tbl_f2_index_fetch_end(fetch);
                sift_r3_mcxt_switch(old);
                pg_mcxt_delete(cx.cast());
                *out_growth = growth;
            }
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}
fn test_open_rel(oid: u32, lock: u32, req: bool) -> Result<*mut HostRel, sift_host::SiftError> {
    let mut io = CSiftF2PgIo {
        a: oid,
        b: lock,
        b0: true,
        b1: req,
        ..Default::default()
    };
    c_op(34, &mut io)?;
    Ok(io.p1.cast())
}
fn test_close_rel(rel: *mut HostRel, lock: u32) {
    let _ = c_op(
        35,
        &mut CSiftF2PgIo {
            p1: rel.cast(),
            b: lock,
            ..Default::default()
        },
    );
}
pub unsafe extern "C" fn sift_rs_test_maint_budgeted_vm_body(
    rel: *mut HostRel,
    oldest: u64,
    removed_out: *mut i64,
    incomplete_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let mut oio = CSiftF2PgIo {
                    p0: rel.cast(),
                    b0: true,
                    ..Default::default()
                };
                d2_op(13, &mut oio)?;
                let nindexes = oio.a as i32;
                let indexes = oio.p1.cast::<*mut c_void>();
                let stats = oio.p2.cast::<*mut c_void>();
                let fx = CFullTransactionId { value: oldest };
                let seen: CVmOrphanSeen = CVmOrphanSeen::default();
                let complete = sift_tbl_vm_vacuum_opts(SiftTblVmVacuumOptsArgs {
                    rel,
                    oldest: fx,
                    freeze: fx,
                    indexes,
                    nindexes,
                    stats,
                    bstrategy: ptr::null_mut(),
                    already_swept: false,
                    seen,
                    skip_indexes: false,
                });
                let mut removed = 0i64;
                for &st in sift_pg_base::guard::opt_slice(stats, nindexes.max(0) as usize) {
                    if !st.is_null() {
                        let rem = *st.byte_add(16).cast::<f64>();
                        removed += rem as i64;
                    }
                }
                let _ = d2_op(
                    13,
                    &mut CSiftF2PgIo {
                        p0: rel.cast(),
                        a: nindexes as u32,
                        p1: indexes.cast(),
                        b0: false,
                        ..Default::default()
                    },
                );
                *removed_out = removed;
                *incomplete_out = !complete;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe extern "C" fn sift_rs_test_plan_staged_dead(arg: *mut c_void, id: u64) -> bool {
    unsafe {
        let p = &*arg.cast::<CTestPlanProbe>();
        let (mut xm, mut cm, mut u, mut s) = (0u32, 0u32, false, 0u64);
        sift_stage_find_delete(p.rel, id, &mut xm, &mut cm, &mut u, &mut s)
    }
}
pub unsafe extern "C" fn sift_rs_test_plan_count_batch(arg: *mut c_void, batch_p: *const c_void) {
    unsafe {
        let p = &mut *arg.cast::<CTestPlanProbe>();
        let b = &*batch_p.cast::<CF2BatchPrefix>();
        for r in 0..b.n.max(0) as usize {
            if b.live.is_null() || ((*b.live.add(r / 64) >> (r % 64)) & 1) != 0 {
                p.rows += 1;
            }
        }
    }
}
pub unsafe extern "C" fn sift_rs_test_plan_probe_page(arg: *mut c_void, page_p: *const c_void) {
    unsafe {
        let p = &mut *arg.cast::<CTestPlanProbe>();
        let page = &*page_p.cast::<CParPlanPrefix>();
        assert!(
            page.ref_bytes == p.ref_size,
            "unexpected scan reference size"
        );
        for &id in sift_pg_base::guard::opt_slice(page.staged_dead, page.nstaged as usize) {
            assert!(
                p.refs == 0 && id > p.last && sift_rs_test_plan_staged_dead(arg, id),
                "invalid order or visibility of staged deletes"
            );
            p.last = id;
            p.staged += 1;
        }
        for i in 0..page.nrefs as usize {
            let rp = page.refs.cast::<u8>().add(i * page.ref_bytes);
            let ng = *rp.cast::<u32>();
            p.refs += 1;
            p.granules += ng;
            if !p.index.is_null() {
                sift_f2_scan_morsel(p.index.cast(), rp.cast(), 0, ng);
            } else {
                sift_f2_store_scan_morsel(
                    p.table,
                    rp.cast(),
                    0,
                    ng,
                    sift_rs_test_plan_count_batch as *mut c_void,
                    arg,
                );
            }
        }
    }
}
pub unsafe extern "C" fn sift_rs_test_locate_ref(
    oid: u32,
    tid: u64,
    out_found: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let f = || {
            let rel = test_open_rel(oid, 1, true)?;
            let res = (|| -> Result<bool, sift_host::SiftError> {
                let store = store_open_impl(rel)?;
                let mut loc: CSiftF2Loc = FromZeros::new_zeroed();
                let f = sift_f2_locate_published_if(
                    rel,
                    store,
                    tid,
                    false,
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::from_mut(&mut loc),
                );
                if f {
                    sift_f2_gbuf_unref(loc.gb);
                }
                Ok(f)
            })();
            test_close_rel(rel, 1);
            *out_found = res?;
            Ok(())
        };
        sift_pg_base::guard::run_ffi(err, f)
    }
}
pub unsafe extern "C" fn sift_rs_test_set_next_vblock(
    oid: u32,
    next_vb: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let rel = test_open_rel(oid, 8, false)?;
            let res = (|| -> Result<(), sift_host::SiftError> {
                let mut io = CSiftF2PgIo {
                    p0: rel.cast(),
                    a: 1,
                    u0: next_vb,
                    ..Default::default()
                };
                d2_op(15, &mut io)?;
                let mut loc = sift_abi::ffi::CRelFileLocator::default();
                unsafe {
                    crate::leaf::sift_f2_pg_rel_info(
                        rel,
                        &mut loc,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                    crate::host::sift_lease_vblock_forget(ptr::from_ref(&loc).cast());
                }
                let store = store_open_impl(rel)?;
                unsafe { sift_tbl_f2_tid_reset(store.cast()) };
                Ok(())
            })();
            test_close_rel(rel, 0);
            res
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}
pub unsafe extern "C" fn sift_rs_test_delta_maintenance(
    oid: u32,
    do_gc: bool,
    out_bytes: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let rel = test_open_rel(oid, 6, true)?;
                let res = (|| -> Result<i64, sift_host::SiftError> {
                    let old_x = crate::leaf::vm_oldest_xid(rel)?;
                    let horizon = xid_fxid_at(sift_r3_host_read_next_fxid(), old_x as u32);
                    let outer = sift_r3_mcxt_current();
                    let work = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                        sift_f2s3_chk_mcxt_create_try(c"sift delta partition".as_ptr(), output, eb)
                    })?;
                    let meta = crate::leaf::read_col_meta(rel)?;
                    let (entries, _) = if meta.partdir_root_blk == INVALID_BLOCK_NUMBER {
                        (Vec::new(), 0)
                    } else {
                        collect_range_inner(
                            rel,
                            meta.partdir_root_blk,
                            meta.partdir_level as u16,
                            None,
                            None,
                            false,
                        )?
                    };
                    let mut bytes = 0i64;
                    let run = (|| -> Result<(), sift_host::SiftError> {
                        for e in &entries {
                            let ce: CSiftPartitionEntry = core::ptr::read(ptr::from_ref(e).cast());
                            sift_r3_mcxt_switch(work);
                            if do_gc {
                                let mut gc = crate::cd::fold::CSiftColDeltaGc::default();
                                let r = sift_rs_col_delta_gc(
                                    rel,
                                    ce.part_id,
                                    ce.key_lo.as_ptr(),
                                    horizon,
                                    &mut gc,
                                );
                                sift_r3_mcxt_switch(outer);
                                pg_mcxt_reset(work);
                                r?;
                                bytes += gc.bytes_written as i64;
                            } else {
                                let b = sift_tbl_cd_test_classify_entry(
                                    rel,
                                    ptr::from_ref(&ce).cast(),
                                    CFullTransactionId { value: horizon },
                                );
                                sift_r3_mcxt_switch(outer);
                                pg_mcxt_reset(work);
                                bytes = bytes.max(b);
                            }
                        }
                        Ok(())
                    })();
                    pg_mcxt_delete(work);
                    run?;
                    let _ = SIFT_BOUND_BYTES;
                    Ok(bytes)
                })();
                test_close_rel(rel, 6);
                *out_bytes = res?;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe extern "C" fn sift_rs_test_tbl_par_scan_run(
    oid: u32,
    step: *const c_char,
    plan_window: i64,
    out_val: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let rel = test_open_rel(oid, 1, false)?;
                let res = (|| -> Result<i64, sift_host::SiftError> {
                    let s = core::ffi::CStr::from_ptr(step).to_str().unwrap_or("");
                    let mut w = crate::leaf::scan::CSiftScanWork::default();
                    sift_rs_test_last_scan_work(&mut w);
                    let val = match s {
                        "estimate" => {
                            let est = sift_tbl_f2_parallelscan_estimate(rel);
                            LAST_PAR_BYTES.store(est, Ordering::Relaxed);
                            est as i64
                        }
                        "initialize" => {
                            let est = LAST_PAR_BYTES.load(Ordering::Relaxed);
                            let mut buf = vec![0u8; est.max(8)];
                            let got =
                                sift_tbl_f2_parallelscan_initialize(rel, buf.as_mut_ptr().cast());
                            got as i64
                        }
                        "directory_pages" => w.directory_pages as i64,
                        "source_pages" => w.source_pages as i64,
                        "peak" => w.peak as i64,
                        "plan_window" => plan_window,
                        "plan_peak" => LAST_PLAN_PEAK.load(Ordering::Relaxed) as i64,
                        _ => {
                            return Err(sift_host::SiftError::new(
                                sift_host::SiftErrorKind::InvalidParam {
                                    msg: format!("sift._test_tbl_par_scan: unknown step \"{s}\""),
                                },
                            ));
                        }
                    };
                    Ok(val)
                })();
                test_close_rel(rel, 1);
                *out_val = res?;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe extern "C" fn sift_rs_test_scan_work_fmt(buf: *mut c_char, cap: usize) {
    let mut w = crate::leaf::scan::CSiftScanWork::default();
    sift_rs_test_last_scan_work(&mut w);
    let s = format!(
        "windows={} refs={} units={} claims={} reads={} skipped={} rewinds={} rescans={}",
        w.windows, w.parts, w.units, w.claims, w.reads, w.skipped, w.rewinds, w.rescans
    );
    let bytes = s.as_bytes();
    let n = bytes.len().min(cap.saturating_sub(1));
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), buf.cast(), n);
        *buf.add(n) = 0;
    }
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_1_test_sql: sift_pg_base::FnTable<11> = sift_pg_base::FnTable([
    sift_rs_test_plan_index_run as *const core::ffi::c_void,
    sift_rs_test_maint_budgeted_vm_seed as *const core::ffi::c_void,
    sift_rs_test_plan_table_run as *const core::ffi::c_void,
    sift_rs_test_vm_lease_floor as *const core::ffi::c_void,
    sift_rs_test_filter_pages_run as *const core::ffi::c_void,
    sift_rs_test_maint_budgeted_vm_body as *const core::ffi::c_void,
    sift_rs_test_locate_ref as *const core::ffi::c_void,
    sift_rs_test_set_next_vblock as *const core::ffi::c_void,
    sift_rs_test_delta_maintenance as *const core::ffi::c_void,
    sift_rs_test_tbl_par_scan_run as *const core::ffi::c_void,
    sift_rs_test_scan_work_fmt as *const core::ffi::c_void,
]);
