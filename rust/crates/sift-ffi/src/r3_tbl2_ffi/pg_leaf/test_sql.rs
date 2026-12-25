//! Rust implementations for `SIFT_TESTING` Format-2 table SQL test functions.
//! Keeps `table_f2_pg_ext.c` down to thin 3-line `PG_FUNCTION_INFO_V1` shims.

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};

use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::f2_fsm_manifest_ffi::mf_rt_read::collect_range_inner;
use crate::f2_fsm_manifest_ffi::pg_io::sift_f2_pg_col_meta_read_try;
use crate::f2_storage::store::scan::{
    sift_f2_store_morsel_stream, sift_f2_store_scan_close, sift_f2_store_scan_morsel,
    sift_f2_store_scan_open,
};
use crate::f2_storage::store::store_open_impl;
use crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry;
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate::CSiftF2Loc;
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate_ops::locate_checked_packed_res;
use crate::f2d_storage_ffi::f2_root_scan_ffi::par::{
    sift_f2_par_plan_stream, sift_f2_scan_morsel, sift_f2_scan_morsel_begin,
};
use crate::f2d_storage_ffi::f2_tail_ffi::prims::sift_f2s3_chk_mcxt_create_try;
use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_gbuf_unref;
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::l0_ffi::stage_del::sift_stage_find_delete;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset};
use crate::r3_tbl2_ffi::INVALID_BLOCK_NUMBER;
use crate::r3_tbl2_ffi::cd_fold::sift_rs_col_delta_gc;
use crate::r3_tbl2_ffi::cd_gc_orch::sift_tbl_cd_test_classify_entry;
use crate::r3_tbl2_ffi::pg_leaf::dml::sift_tbl_f2_tid_reset;
use crate::r3_tbl2_ffi::pg_leaf::lock::xid_fxid_at;
use crate::r3_tbl2_ffi::pg_leaf::scan::{CSiftScanWork, sift_rs_test_last_scan_work};
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PgIo, c_op, d2_op, sift_f2_pg_gc_op_try, sift_f2_pg_rel_info, sift_f2_pg_vm_op_try,
};
use crate::r3_tbl2_ffi::tbl_f2_api_dml_scan::{
    sift_tbl_f2_parallelscan_estimate, sift_tbl_f2_parallelscan_initialize,
};
use crate::r3_tbl2_ffi::tbl_f2_api_slot_vac::{
    sift_tbl_f2_fetch_filter_page, sift_tbl_f2_index_fetch_begin_rs, sift_tbl_f2_index_fetch_end,
};
use crate::r3_tbl2_ffi::tbl_vm::{CVmOrphanSeen, sift_tbl_vm_vacuum_opts};
use crate::tbc_rest_ffi::shm_tid::sift_rs_shm_tid_lease_floor;

use crate::r3_tbl2_ffi::pg_leaf::SIFT_TBL_OFFMASK_WORDS;

static LAST_PLAN_PEAK: AtomicUsize = AtomicUsize::new(0);
static LAST_PAR_BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" {
    fn sift_r3_host_read_next_fxid() -> u64;
    fn sift_r3_host_mcxt_allocated(cx: *mut c_void, recurse: bool) -> usize;
    fn sift_f2_store_par_stream(
        scan: *mut c_void,
        bytes: usize,
        cb: unsafe extern "C" fn(*mut c_void, *const c_void),
        arg: *mut c_void,
    ) -> usize;
    fn sift_f2_step_budget() -> u64;
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CPdelLookup {
    dead: unsafe extern "C" fn(*mut c_void, u64) -> bool,
    arg: *mut c_void,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_plan_index_run(
    index_rel: *mut c_void,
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
        index: probe_scan,
        table: ptr::null_mut(),
        ref_size,
        last: 0,
        rows: 0,
        refs: 0,
        granules: 0,
        staged: 0,
    };
    let p_ptr = ptr::from_mut(&mut probe).cast();
    let pdel = CPdelLookup {
        dead: sift_rs_test_plan_staged_dead,
        arg: p_ptr,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_maint_budgeted_vm_seed(
    rel: *mut c_void,
    budget: i32,
    oldest_out: *mut u64,
) -> u64 {
    let cap = unsafe { sift_f2_step_budget() };
    let mut old_x = 0u64;
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        sift_f2_pg_vm_op_try(
            rel,
            14,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            &mut old_x,
            ptr::null_mut(),
            &mut eb,
        )
    };
    unsafe { *oldest_out = xid_fxid_at(sift_r3_host_read_next_fxid(), old_x as u32) };
    cap.saturating_sub(cap.min(budget.max(0) as u64))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_plan_table_run(
    rel: *mut c_void,
    snap: *mut c_void,
    bytes: usize,
    ref_size: usize,
    out_buf: *mut c_char,
    cap: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let store = store_open_impl(rel)?;
        let leaf: c_int = 0;
        let mut opts: crate::f2_storage::store::types_scan::CSiftStoreScanOpts =
            unsafe { zeroed() };
        opts.rel = rel;
        opts.store = store.cast();
        opts.snap = snap;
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
        let scan = unsafe { sift_f2_store_scan_open(ptr::from_ref(&opts).cast()) };
        let tbl = unsafe { sift_f2_store_scan_open(ptr::from_ref(&opts).cast()) };
        probe.table = tbl.cast();
        unsafe {
            sift_f2_store_morsel_stream(
                tbl,
                sift_rs_test_plan_staged_dead as *mut c_void,
                ptr::from_mut(&mut probe).cast(),
            );
            let pk = sift_f2_store_par_stream(
                scan.cast(),
                bytes,
                sift_rs_test_plan_probe_page,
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
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_vm_lease_floor(
    oid: u32,
    next_vb: i64,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rel = test_open_rel(oid, 1, false)?;
        let mut cloc = sift_abi::ffi::CRelFileLocator::default();
        unsafe {
            sift_f2_pg_rel_info(
                rel,
                &mut cloc,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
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
    })
}

#[repr(C)]
pub struct CTestPlanProbe {
    pub rel: *mut c_void,
    pub index: *mut c_void,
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

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_test_set_plan_peak(v: usize) {
    LAST_PLAN_PEAK.store(v, Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_filter_pages_run(
    rel: *mut c_void,
    snap: *mut c_void,
    pages: *const usize,
    npages: c_int,
    n: c_int,
    out_growth: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cur = unsafe { sift_r3_mcxt_current() };
        let cx = crate::r3_tbl2_ffi::pg_leaf::alloc_mcxt(cur, c"sift test filter pages")?;
        let old = unsafe { sift_r3_mcxt_switch(cx) };
        let fetch = unsafe { sift_tbl_f2_index_fetch_begin_rs(rel) };
        let before = unsafe { sift_r3_host_mcxt_allocated(cx, true) };
        let np = npages.max(1) as usize;
        for i in 0..n.max(0) as usize {
            let mut mask = [u64::MAX; SIFT_TBL_OFFMASK_WORDS];
            let ip = unsafe { *pages.add(i % np) } as *const u16;
            let vb = unsafe { (u32::from(*ip) << 16) | u32::from(*ip.add(1)) };
            unsafe { sift_tbl_f2_fetch_filter_page(fetch, snap, vb, mask.as_mut_ptr()) };
        }
        let growth = unsafe { sift_r3_host_mcxt_allocated(cx, true) }.saturating_sub(before) as i64;
        unsafe {
            sift_tbl_f2_index_fetch_end(fetch);
            sift_r3_mcxt_switch(old);
            pg_mcxt_delete(cx);
            *out_growth = growth;
        }
        Ok(())
    })
}

fn test_open_rel(oid: u32, lock: u32, req: bool) -> Result<*mut c_void, sift_host::SiftError> {
    let mut io = CSiftF2PgIo {
        a: oid,
        b: lock,
        b0: true,
        b1: req,
        ..Default::default()
    };
    c_op(34, &mut io)?;
    Ok(io.p1)
}

fn test_close_rel(rel: *mut c_void, lock: u32) {
    let _ = c_op(
        35,
        &mut CSiftF2PgIo {
            p1: rel,
            b: lock,
            ..Default::default()
        },
    );
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_maint_budgeted_vm_body(
    rel: *mut c_void,
    oldest: u64,
    removed_out: *mut i64,
    incomplete_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut oio = CSiftF2PgIo {
            p0: rel,
            b0: true,
            ..Default::default()
        };
        d2_op(13, &mut oio)?;
        let nindexes = oio.a as c_int;
        let indexes = oio.p1.cast::<*mut c_void>();
        let stats = oio.p2.cast::<*mut c_void>();
        let fx = CFullTransactionId { value: oldest };
        let seen: CVmOrphanSeen = unsafe { zeroed() };
        let complete = unsafe {
            sift_tbl_vm_vacuum_opts(
                rel,
                fx,
                fx,
                indexes,
                nindexes,
                stats,
                ptr::null_mut(),
                false,
                seen,
                false,
            )
        };
        let mut removed = 0i64;
        for i in 0..nindexes.max(0) as usize {
            let st = unsafe { *stats.add(i) };
            if !st.is_null() {
                let rem = unsafe { *st.cast::<u8>().add(16).cast::<f64>() };
                removed += rem as i64;
            }
        }
        let _ = d2_op(
            13,
            &mut CSiftF2PgIo {
                p0: rel,
                a: nindexes as u32,
                p1: indexes.cast(),
                b0: false,
                ..Default::default()
            },
        );
        unsafe {
            *removed_out = removed;
            *incomplete_out = !complete;
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_plan_staged_dead(arg: *mut c_void, id: u64) -> bool {
    let p = unsafe { &*arg.cast::<CTestPlanProbe>() };
    let (mut xm, mut cm, mut u, mut s) = (0u32, 0u32, false, 0u64);
    unsafe { sift_stage_find_delete(p.rel, id, &mut xm, &mut cm, &mut u, &mut s) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_plan_count_batch(arg: *mut c_void, batch_p: *const c_void) {
    let p = unsafe { &mut *arg.cast::<CTestPlanProbe>() };
    let b = unsafe { &*batch_p.cast::<CF2BatchPrefix>() };
    for r in 0..b.n.max(0) as usize {
        if b.live.is_null() || ((unsafe { *b.live.add(r / 64) } >> (r % 64)) & 1) != 0 {
            p.rows += 1;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_plan_probe_page(arg: *mut c_void, page_p: *const c_void) {
    let p = unsafe { &mut *arg.cast::<CTestPlanProbe>() };
    let page = unsafe { &*page_p.cast::<CParPlanPrefix>() };
    assert!(
        page.ref_bytes == p.ref_size,
        "unexpected scan reference size"
    );
    for i in 0..page.nstaged as usize {
        let id = unsafe { *page.staged_dead.add(i) };
        assert!(
            p.refs == 0 && id > p.last && unsafe { sift_rs_test_plan_staged_dead(arg, id) },
            "invalid order or visibility of staged deletes"
        );
        p.last = id;
        p.staged += 1;
    }
    for i in 0..page.nrefs as usize {
        let rp = unsafe { page.refs.cast::<u8>().add(i * page.ref_bytes) };
        let ng = unsafe { *rp.cast::<u32>() };
        p.refs += 1;
        p.granules += ng;
        if !p.index.is_null() {
            unsafe { sift_f2_scan_morsel(p.index, rp.cast(), 0, ng) };
        } else {
            unsafe {
                sift_f2_store_scan_morsel(
                    p.table.cast(),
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_locate_ref(
    oid: u32,
    tid: u64,
    out_found: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rel = test_open_rel(oid, 1, true)?;
        let res = (|| -> Result<bool, sift_host::SiftError> {
            let store = store_open_impl(rel)?;
            let mut loc: CSiftF2Loc = unsafe { zeroed() };
            let f = unsafe {
                locate_checked_packed_res(
                    rel,
                    store.cast(),
                    tid,
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::from_mut(&mut loc).cast(),
                    ptr::null_mut(),
                )?
            };
            if f {
                unsafe { sift_f2_gbuf_unref(loc.gb.cast()) };
            }
            Ok(f)
        })();
        test_close_rel(rel, 1);
        unsafe { *out_found = res? };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_set_next_vblock(
    oid: u32,
    next_vb: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rel = test_open_rel(oid, 8, false)?;
        let res = (|| -> Result<(), sift_host::SiftError> {
            let mut io = CSiftF2PgIo {
                p0: rel,
                a: 1,
                u0: next_vb,
                ..Default::default()
            };
            d2_op(15, &mut io)?;
            let mut loc = sift_abi::ffi::CRelFileLocator::default();
            unsafe {
                crate::r3_tbl2_ffi::pg_leaf::sift_f2_pg_rel_info(
                    rel,
                    &mut loc,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                crate::tbc_rest_ffi::shm_lease::sift_lease_vblock_forget(
                    ptr::from_ref(&loc).cast(),
                );
            }
            let store = store_open_impl(rel)?;
            unsafe { sift_tbl_f2_tid_reset(store.cast()) };
            Ok(())
        })();
        test_close_rel(rel, 0);
        res
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_delta_maintenance(
    oid: u32,
    do_gc: bool,
    out_bytes: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rel = test_open_rel(oid, 6, true)?;
        let res = (|| -> Result<i64, sift_host::SiftError> {
            let old_x = crate::r3_tbl2_ffi::pg_leaf::vm_oldest_xid(rel)?;
            let horizon = xid_fxid_at(unsafe { sift_r3_host_read_next_fxid() }, old_x as u32);
            let outer = unsafe { sift_r3_mcxt_current() };
            let mut work: *mut c_void = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_f2s3_chk_mcxt_create_try(c"sift delta partition".as_ptr(), &mut work, eb)
            })?;
            let mut meta = SiftColMetaPageData::default();
            host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(rel, &mut meta, eb) })?;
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
                    let ce: CSiftPartitionEntry =
                        unsafe { core::ptr::read(ptr::from_ref(e).cast()) };
                    unsafe { sift_r3_mcxt_switch(work) };
                    if do_gc {
                        let mut gc = crate::r3_tbl2_ffi::cd_fold::CSiftColDeltaGc::default();
                        let r = host_try(|eb| unsafe {
                            sift_rs_col_delta_gc(
                                rel,
                                ce.part_id,
                                ce.key_lo.as_ptr(),
                                horizon,
                                &mut gc,
                                eb,
                            )
                        });
                        unsafe {
                            sift_r3_mcxt_switch(outer);
                            pg_mcxt_reset(work);
                        }
                        r?;
                        bytes += gc.bytes_written as i64;
                    } else {
                        let b = unsafe {
                            sift_tbl_cd_test_classify_entry(
                                rel,
                                ptr::from_ref(&ce).cast(),
                                CFullTransactionId { value: horizon },
                            )
                        };
                        unsafe {
                            sift_r3_mcxt_switch(outer);
                            pg_mcxt_reset(work);
                        }
                        bytes = bytes.max(b);
                    }
                }
                Ok(())
            })();
            unsafe { pg_mcxt_delete(work) };
            run?;
            let _ = SIFT_BOUND_BYTES;
            Ok(bytes)
        })();
        test_close_rel(rel, 6);
        unsafe { *out_bytes = res? };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_tbl_par_scan_run(
    oid: u32,
    step: *const c_char,
    plan_window: i64,
    out_val: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let rel = test_open_rel(oid, 1, false)?;
        let res = (|| -> Result<i64, sift_host::SiftError> {
            let s = unsafe { core::ffi::CStr::from_ptr(step) }
                .to_str()
                .unwrap_or("");
            let mut w = CSiftScanWork::default();
            unsafe { sift_rs_test_last_scan_work(&mut w) };
            let val = match s {
                "estimate" => {
                    let est = unsafe { sift_tbl_f2_parallelscan_estimate(rel) };
                    LAST_PAR_BYTES.store(est, Ordering::Relaxed);
                    est as i64
                }
                "initialize" => {
                    let est = LAST_PAR_BYTES.load(Ordering::Relaxed);
                    let mut buf = vec![0u8; est.max(8)];
                    let got = unsafe {
                        sift_tbl_f2_parallelscan_initialize(rel, buf.as_mut_ptr().cast())
                    };
                    got as i64
                }
                "directory_pages" => w.directory_pages as i64,
                "source_pages" => w.source_pages as i64,
                "peak" => w.peak as i64,
                "plan_window" => plan_window,
                "plan_peak" => LAST_PLAN_PEAK.load(Ordering::Relaxed) as i64,
                _ => {
                    return Err(sift_host::SiftError::InvalidParam {
                        msg: format!("sift._test_tbl_par_scan: unknown step \"{s}\""),
                    });
                }
            };
            Ok(val)
        })();
        test_close_rel(rel, 1);
        unsafe { *out_val = res? };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_scan_work_fmt(buf: *mut c_char, cap: usize) {
    let mut w = CSiftScanWork::default();
    unsafe { sift_rs_test_last_scan_work(&mut w) };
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
pub extern "C" fn sift_rs_test_par_scan_set_bytes(bytes: usize) {
    LAST_PAR_BYTES.store(bytes, Ordering::Relaxed);
}
