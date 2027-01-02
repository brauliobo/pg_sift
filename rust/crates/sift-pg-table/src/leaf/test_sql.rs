use crate::cd::fold::sift_rs_col_delta_gc;
use crate::cd::gc_orch::sift_tbl_cd_test_classify_entry;
use crate::f2::api_dml_scan::{sift_tbl_f2_parallelscan_estimate, sift_tbl_f2_parallelscan_initialize};
use crate::f2::api_slot_vac::{
    sift_tbl_f2_fetch_filter_page, sift_tbl_f2_index_fetch_begin_rs, sift_tbl_f2_index_fetch_end,
};
use crate::f2::vm::vacuum_map;
use crate::host::{
    count_store_morsel_rows, pg_mcxt_delete, pg_mcxt_reset, sift_f2_gbuf_unref, sift_f2_locate_published_if,
    sift_f2_par_plan_stream, sift_f2_scan_morsel, sift_f2_scan_morsel_begin, sift_f2_step_budget,
    sift_f2_store_morsel_stream, sift_f2_store_par_stream, sift_f2_store_scan_close, sift_f2_store_scan_open,
    sift_f2s3_chk_mcxt_create_try, sift_r3_mcxt_current, sift_rs_shm_tid_lease_floor, sift_stage_find_delete,
    store_open_impl,
};
use crate::leaf::SIFT_TBL_OFFMASK_WORDS;
use crate::leaf::dispatch::col_meta_update_raw;
use crate::leaf::dml::sift_tbl_f2_tid_reset;
use crate::leaf::lock::xid_fxid_at;
use crate::leaf::scan::sift_rs_test_last_scan_work;
use crate::types::{CSiftF2Loc, CSiftPartitionEntry};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::externs::{sift_r3_host_mcxt_allocated, sift_r3_host_read_next_fxid};
use sift_pg_base::pg::vacuum::{VacuumIndexes, VacuumRel};
use sift_pg_base::pg::{LockMode, McxtOps, McxtRef, OpenRel};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::common::CFullTransactionId;
use sift_table_am::vm_sweep::{VmOrphanSeen, VmVacuumOpts};
static LAST_PLAN_PEAK: AtomicUsize = AtomicUsize::new(0);
static LAST_PAR_BYTES: AtomicUsize = AtomicUsize::new(0);
fn write_report(dst: &mut [core::mem::MaybeUninit<u8>], text: &str) {
    if !dst.is_empty() {
        let n = text.len().min(dst.len() - 1);
        dst[..n].write_copy_of_slice(&text.as_bytes()[..n]);
        dst[n].write(0);
    }
}
pub extern "C" fn sift_rs_test_plan_index_run(
    index_rel: Option<&mut HostRel>,
    scan: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::handles::SiftAggScan>>,
    probe_scan: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
    bytes: usize,
    ref_size: usize,
    out_buf: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>,
    cap: usize,
) {
    let (Some(index_rel), Some(scan), Some(probe_scan), Some(out_buf)) = (index_rel, scan, probe_scan, out_buf) else {
        return;
    };
    let (scan, probe_scan, out_buf) = (scan.as_ptr(), probe_scan.as_ptr(), out_buf.as_ptr());
    unsafe {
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
        sift_f2_scan_morsel_begin(
            &*probe_scan.cast(),
            (sift_rs_test_plan_count_batch as *const u8).cast(),
            p_ptr,
            &[leaf],
            Some(&*ptr::from_ref(&pdel).cast()),
        );
        let pk = sift_f2_par_plan_stream(scan.cast(), bytes, (sift_rs_test_plan_probe_page as *const u8).cast(), p_ptr);
        LAST_PLAN_PEAK.store(pk, Ordering::Relaxed);
        let s = format!("{} refs {} granules {} staged {} rows", probe.refs, probe.granules, probe.staged, probe.rows);
        write_report(sift_pg_base::guard::opt_slice_mut(out_buf.cast(), cap), &s);
    }
}
pub extern "C" fn sift_rs_test_maint_budgeted_vm_seed(
    rel: Option<&mut HostRel>,
    budget: i32,
    oldest_out: Option<&mut u64>,
) -> u64 {
    let cap = sift_f2_step_budget();
    let rel_ptr = rel.as_deref().map_or(ptr::null_mut(), |r| ptr::from_ref(r).cast_mut());
    let val =
        unsafe { crate::common::tbl_pg_val(rel_ptr.as_ref(), || super::lock::vm_oldest_xmin_fxid(rel.as_deref())) };
    if let Some(out) = oldest_out {
        *out = val;
    }
    cap.saturating_sub(cap.min(budget.max(0) as u64))
}
pub extern "C" fn sift_rs_test_plan_table_run(
    rel: Option<&mut HostRel>,
    snap: Option<&mut sift_abi::HostSnap>,
    bytes: usize,
    ref_size: usize,
    out_buf: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>,
    cap: usize,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let err = err.map_or(ptr::null_mut(), ptr::from_mut);
    let (Some(rel), Some(snap), Some(out_buf)) = (rel, snap, out_buf) else { return SiftStatus::ErrInvalidParam };
    let out_buf = out_buf.as_ptr();
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            let store = store_open_impl(rel)?.as_ptr();
            let leaf: c_int = 0;
            let mut opts = crate::types::CSiftStoreScanOpts::default();
            opts.rel = rel;
            opts.store = store;
            opts.snap = ptr::from_mut(snap).cast();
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
            probe.table = tbl.cast();
            sift_f2_store_morsel_stream(
                tbl,
                (sift_rs_test_plan_staged_dead as *mut u8).cast(),
                ptr::from_mut(&mut probe).cast(),
            );
            let pk = sift_f2_store_par_stream(
                scan.cast(),
                bytes,
                (sift_rs_test_plan_probe_page as *const u8).cast(),
                ptr::from_mut(&mut probe).cast(),
            );
            LAST_PLAN_PEAK.store(pk, Ordering::Relaxed);
            sift_f2_store_scan_close(tbl);
            sift_f2_store_scan_close(scan);
            let s =
                format!("{} refs {} granules {} staged {} rows", probe.refs, probe.granules, probe.staged, probe.rows);
            write_report(sift_pg_base::guard::opt_slice_mut(out_buf.cast(), cap), &s);
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_test_vm_lease_floor(
    oid: u32,
    next_vb: i64,
    out: Option<&mut i64>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let err = err.map_or(ptr::null_mut(), ptr::from_mut);
    let _f = || {
        let rel = test_open_rel(oid, LockMode::ACCESS_SHARE, false)?;
        let cloc = crate::leaf::file_locator(&rel);
        let sloc = sift_shm::RelFileLocator { spc_oid: cloc.spc_oid, db_oid: cloc.db_oid, rel_number: cloc.rel_number };
        let floor = sift_rs_shm_tid_lease_floor(&sloc, next_vb as u64)?;
        if let Some(out) = out {
            *out = floor.map_or(-1, |floor| floor as i64);
        }
        Ok(())
    };
    unsafe { sift_pg_base::guard::run_ffi(err, _f) }
}
#[repr(C)]
#[derive(Debug)]
pub struct CTestPlanProbe {
    pub rel: *mut HostRel,
    pub index: *mut HostRel,
    pub table: *mut sift_abi::HostRel,
    pub ref_size: usize,
    pub last: u64,
    pub rows: u64,
    pub refs: u32,
    pub granules: u32,
    pub staged: u32,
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
pub extern "C" fn sift_rs_test_filter_pages_run(
    rel: Option<&mut HostRel>,
    snap: Option<&mut sift_abi::HostSnap>,
    pages: Option<sift_pg_base::pg::borrow::PgRef<'_, usize>>,
    npages: c_int,
    n: c_int,
    out_growth: Option<&mut i64>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let err = err.map_or(ptr::null_mut(), ptr::from_mut);
    let (Some(rel), Some(snap), Some(out_growth)) = (rel, snap, out_growth) else {
        return SiftStatus::ErrInvalidParam;
    };
    let pages = pages.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            let cur = &*sift_r3_mcxt_current();
            let cx = crate::leaf::alloc_mcxt(cur, c"sift test filter pages")?;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr().cast());
            let fetch = sift_tbl_f2_index_fetch_begin_rs(Some(rel));
            let before = sift_r3_host_mcxt_allocated(cx.as_ptr().cast(), true);
            let np = npages.max(1) as usize;
            let page_ptrs = sift_pg_base::guard::opt_slice(pages, np);
            for i in 0..n.max(0) as usize {
                let mut mask = [u64::MAX; SIFT_TBL_OFFMASK_WORDS];
                let ip = &*(page_ptrs[i % np] as *const [u16; 2]);
                let vb = (u32::from(ip[0]) << 16) | u32::from(ip[1]);
                sift_tbl_f2_fetch_filter_page(fetch.as_ref(), Some(snap), vb, Some(&mut mask));
            }
            let growth = sift_r3_host_mcxt_allocated(cx.as_ptr().cast(), true).saturating_sub(before) as i64;
            sift_tbl_f2_index_fetch_end(fetch);
            drop(_mcxt);
            pg_mcxt_delete(cx.as_ptr().cast());
            *out_growth = growth;
            Ok(())
        })
    }
}
fn test_open_rel(oid: u32, lock: LockMode, req: bool) -> Result<OpenRel, sift_host::SiftError> {
    let rel = crate::f2::pg::test_open(oid, lock.as_raw(), req)?;
    unsafe { OpenRel::from_raw(rel, lock) }.ok_or_else(|| sift_host::SiftError::invariant("missing test relation"))
}
pub extern "C" fn sift_rs_test_maint_budgeted_vm_body(
    rel: Option<&mut HostRel>,
    oldest: u64,
    removed_out: Option<&mut i64>,
    incomplete_out: Option<&mut bool>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let rel = rel.map_or(ptr::null_mut(), ptr::from_mut);
    let err = err.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let _f = || {
            let rel = VacuumRel::new(rel);
            let mut indexes = VacuumIndexes::open(rel, McxtRef::from_raw(ptr::null_mut()))?;
            let opts = VmVacuumOpts {
                oldest,
                freeze: oldest,
                already_swept: false,
                seen: VmOrphanSeen::default(),
                skip_indexes: false,
                keep_dead: false,
            };
            let complete = vacuum_map(rel, &mut indexes, opts)?;
            let removed = indexes.deleted_entries() as i64;
            indexes.close()?;
            if let Some(out) = removed_out {
                *out = removed;
            }
            if let Some(out) = incomplete_out {
                *out = !complete;
            }
            Ok(())
        };
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_rs_test_plan_staged_dead(arg: *mut c_void, id: u64) -> bool {
    unsafe {
        let p = &*arg.cast::<CTestPlanProbe>();
        sift_stage_find_delete(&*p.rel, id).is_some()
    }
}
pub extern "C" fn sift_rs_test_plan_count_batch(arg: Option<&mut CTestPlanProbe>, batch_p: Option<&c_void>) {
    let (Some(p), Some(batch_p)) = (arg, batch_p) else { return };
    unsafe {
        let b = &*ptr::from_ref(batch_p).cast::<CF2BatchPrefix>();
        let nb = b.n.max(0) as usize;
        let live = sift_pg_base::guard::opt_slice(b.live, nb.div_ceil(64));
        for r in 0..nb {
            if live.is_empty() || ((live[r / 64] >> (r % 64)) & 1) != 0 {
                p.rows += 1;
            }
        }
    }
}
pub extern "C" fn sift_rs_test_plan_probe_page(arg: Option<&mut CTestPlanProbe>, page_p: Option<&c_void>) {
    let (Some(p), Some(page_p)) = (arg, page_p) else { return };
    unsafe {
        let arg_ptr = ptr::from_mut(p).cast();
        let page = &*ptr::from_ref(page_p).cast::<sift_pg_base::abi::sift_types::SiftParPlanC>();
        if page.ref_bytes != p.ref_size {
            return;
        }
        for &id in sift_pg_base::guard::opt_slice(page.staged_dead, page.nstaged as usize) {
            if !(p.refs == 0 && id > p.last && sift_rs_test_plan_staged_dead(arg_ptr, id)) {
                return;
            }
            p.last = id;
            p.staged += 1;
        }
        let refs = sift_pg_base::guard::opt_slice(page.refs.cast::<u8>(), (page.nrefs as usize) * page.ref_bytes);
        for i in 0..page.nrefs as usize {
            let rp = refs[i * page.ref_bytes..].as_ptr();
            let ng = rp.cast::<u32>().read_unaligned();
            p.refs += 1;
            p.granules += ng;
            if !p.index.is_null() {
                sift_f2_scan_morsel(&*p.index.cast(), rp.cast(), 0, ng);
            } else {
                p.rows += count_store_morsel_rows(p.table.cast(), rp.cast(), 0, ng);
            }
        }
    }
}
pub extern "C" fn sift_rs_test_locate_ref(
    oid: u32,
    tid: u64,
    out_found: Option<&mut bool>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let err = err.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let f = || {
            let rel = test_open_rel(oid, LockMode::ACCESS_SHARE, true)?;
            let res = (|| -> Result<bool, sift_host::SiftError> {
                let store = store_open_impl(&rel)?.as_ptr();
                let mut loc: CSiftF2Loc = FromZeros::new_zeroed();
                let f = sift_f2_locate_published_if(&*rel, &*store, tid, &mut loc);
                if f {
                    sift_f2_gbuf_unref(&*loc.gb.cast());
                }
                Ok(f)
            })();
            let v = res?;
            if let Some(out) = out_found {
                *out = v;
            }
            Ok(())
        };
        sift_pg_base::guard::run_ffi(err, f)
    }
}
pub extern "C" fn sift_rs_test_set_next_vblock(oid: u32, next_vb: u64, err: Option<&mut SiftErrBuf>) -> SiftStatus {
    let err = err.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let _f = || {
            let rel = test_open_rel(oid, LockMode::ACCESS_EXCLUSIVE, false)?;
            let res = (|| -> Result<(), sift_host::SiftError> {
                col_meta_update_raw(&rel, |m| {
                    m.next_vblock = next_vb;
                    true
                })?;
                let loc = crate::leaf::file_locator(&rel);
                crate::host::sift_lease_vblock_forget(&*ptr::from_ref(&loc).cast())?;
                let store = store_open_impl(&rel)?.as_ptr();
                sift_tbl_f2_tid_reset(&*store);
                Ok(())
            })();
            rel.keep_lock();
            res
        };
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
pub extern "C" fn sift_rs_test_delta_maintenance(
    oid: u32,
    do_gc: bool,
    out_bytes: Option<&mut i64>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let err = err.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let _f = || {
            let rel = test_open_rel(oid, LockMode::SHARE_ROW_EXCLUSIVE, true)?;
            let res = (|| -> Result<i64, sift_host::SiftError> {
                let old_x = crate::leaf::vm_oldest_xid(Some(&rel))?;
                let horizon = xid_fxid_at(sift_r3_host_read_next_fxid(), old_x as u32);
                let work = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    sift_f2s3_chk_mcxt_create_try(c"sift delta partition".as_ptr(), output, eb)
                })?;
                let entries = crate::leaf::partitions(&*rel, None, None)?;
                let mut bytes = 0i64;
                let run = (|| -> Result<(), sift_host::SiftError> {
                    for e in &entries {
                        let ce: CSiftPartitionEntry = core::ptr::read(ptr::from_ref(e).cast());
                        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(work);
                        if do_gc {
                            let r = sift_rs_col_delta_gc(&*rel.as_ptr(), ce.part_id, &ce.key_lo, horizon);
                            drop(_mcxt);
                            pg_mcxt_reset(work);
                            bytes += r?.bytes_written as i64;
                        } else {
                            let b = sift_tbl_cd_test_classify_entry(
                                &*rel.as_ptr(),
                                &ce,
                                CFullTransactionId { value: horizon },
                            );
                            drop(_mcxt);
                            pg_mcxt_reset(work);
                            bytes = bytes.max(b?);
                        }
                    }
                    Ok(())
                })();
                pg_mcxt_delete(work);
                run?;
                let _ = SIFT_BOUND_BYTES;
                Ok(bytes)
            })();
            let v = res?;
            if let Some(out) = out_bytes {
                *out = v;
            }
            Ok(())
        };
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
pub extern "C" fn sift_rs_test_tbl_par_scan_run(
    oid: u32,
    step: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>,
    plan_window: i64,
    out_val: Option<&mut i64>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let err = err.map_or(ptr::null_mut(), ptr::from_mut);
    let Some(out_val) = out_val else { return SiftStatus::ErrInvalidParam };
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            let rel = test_open_rel(oid, LockMode::ACCESS_SHARE, false)?;
            let s = sift_pg_base::guard::cstr_or_empty(step.map_or(ptr::null(), |r| r.as_ptr()));
            let mut w = crate::leaf::scan::CSiftScanWork::default();
            sift_rs_test_last_scan_work(&mut w);
            *out_val = match s {
                "estimate" => {
                    let est = sift_tbl_f2_parallelscan_estimate(Some(&*rel.as_ptr()));
                    LAST_PAR_BYTES.store(est, Ordering::Relaxed);
                    est as i64
                }
                "initialize" => {
                    let est = LAST_PAR_BYTES.load(Ordering::Relaxed);
                    let mut buf = vec![0u8; est.max(8)];
                    sift_tbl_f2_parallelscan_initialize(rel.as_ptr(), buf.as_mut_ptr().cast()) as i64
                }
                "directory_pages" => w.directory_pages as i64,
                "source_pages" => w.source_pages as i64,
                "peak" => w.peak as i64,
                "plan_window" => plan_window,
                "plan_peak" => LAST_PLAN_PEAK.load(Ordering::Relaxed) as i64,
                _ => {
                    return Err(sift_host::SiftError::new(sift_host::SiftErrorKind::InvalidParam {
                        msg: format!("sift._test_tbl_par_scan: unknown step \"{s}\""),
                    }));
                }
            };
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_test_scan_work_fmt(buf: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>, cap: usize) {
    let Some(buf) = buf else { return };
    let mut w = crate::leaf::scan::CSiftScanWork::default();
    sift_rs_test_last_scan_work(&mut w);
    let s = format!(
        "windows={} refs={} units={} claims={} reads={} skipped={} rewinds={} rescans={}",
        w.windows, w.parts, w.units, w.claims, w.reads, w.skipped, w.rewinds, w.rescans
    );
    unsafe { write_report(sift_pg_base::guard::opt_slice_mut(buf.as_ptr().cast(), cap), &s) };
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_1_test_sql: sift_pg_base::FnTable<11> = sift_pg_base::FnTable([
    sift_rs_test_plan_index_run as *const (),
    sift_rs_test_maint_budgeted_vm_seed as *const (),
    sift_rs_test_plan_table_run as *const (),
    sift_rs_test_vm_lease_floor as *const (),
    sift_rs_test_filter_pages_run as *const (),
    sift_rs_test_maint_budgeted_vm_body as *const (),
    sift_rs_test_locate_ref as *const (),
    sift_rs_test_set_next_vblock as *const (),
    sift_rs_test_delta_maintenance as *const (),
    sift_rs_test_tbl_par_scan_run as *const (),
    sift_rs_test_scan_work_fmt as *const (),
]);
