//! Rust interception for BM25 SQL/verify/maint-tx leaf ops (`op 11..=16, 30, 32`),
//! eliminating ~220 C LOC from `src/host_pg/bm25_pg_d.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

use crate::flip1_bm25::caches_api::sift_merge_irreducible;
use crate::flip1_bm25::merge::SiftMergeQueue;
use crate::maint_pg_ffi::core_ops::maint_lock_mode;
use crate::maint_pg_ffi::core_ops_req::sift_try_open_index;
use crate::maint_pg_ffi::pacer::sift_maint_worker_options;
use crate::r3_ajsp_ffi::maint_orch::CSiftMaintInputs;
use crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_maint_inputs;
use crate::r3_ajsp_ffi::quar_pg_ops::sift_damage_caught;
use crate::r3_bm25_ffi::host::{r3_host_mcxt_current, r3_host_mcxt_switch};
use crate::r3_bm25_ffi::host_ops::live_ops::r3_host_dir_segs;
use crate::r3_bm25_ffi::pg_a::build_ranges::ranges_worker_impl;
use crate::r3_bm25_ffi::pg_a::doc::{sift_bm25_doc_keys, sift_doctext_open};
use crate::r3_bm25_ffi::pg_a::host_a::{Bm25aIndexInfo, bm25a_ereport_try, bm25a_index_info};
use crate::r3_bm25_ffi::pg_a::ranges_exec::check_st;
use crate::r3_bm25_ffi::pg_b::pg_syms::{
    ACCESS_SHARE_LOCK, AllocSetContextCreateInternal, BuildIndexInfo, CommitTransactionCommand,
    ConditionalLockPage, EXCLUSIVE_LOCK, GetAccessStrategy, GetCurrentTimestamp, IndexGetRelation,
    InitMaterializedSRF, MemoryContextDelete, ROW_EXCLUSIVE_LOCK, RecoveryInProgress,
    RelationGetNumberOfBlocksInFork, SIFT_SEG_WBUF_SEALED, SetCurrentStatementStartTimestamp,
    SharedFileSetAttach, StartTransactionCommand, get_rel_name, index_close, index_open, palloc0,
    pg_try, pg_verifymbstr, relation_close, sift_rel_must_exist, sift_vacuum_delay_point,
    table_close, table_open, try_relation_open, unpack_sql_state,
};
use crate::r3_bm25_ffi::pg_b::exports_plan::sift_maintenance_busy;
use crate::r3_bm25_ffi::pg_b::{Bm25PgCall, sift_bm25_pg_op};
use crate::r3_core_ffi::crt::io_meta::{sift_meta_peek_format, sift_store_verify};
use crate::r3_core_ffi::crt::io_stream::{sift_wt_charge, sift_wt_expect, sift_wt_pace_worker};
use crate::r3_core_ffi::crt::pg_syms::{sift_col_is_index, sift_col_is_index_oid};
use crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create;
use crate::r3_core_ffi::crt::sql_misc::sift_inspect_expect;
use crate::r3_core_ffi::crt::worker_par::{
    sift_check_maintain, sift_par_worker_begin, sift_par_worker_end,
};
use crate::r3_core_ffi::memtrack::{
    sift_mem_budget_bytes, sift_mem_init_sub, sift_mem_maint_kb, sift_mem_trim_if_free,
};
use crate::r3_core_ffi::worker::sift_job_name;
use crate::r3_f1_ct_ffi::core_f1_store_abi::sift_dir_read;
use crate::r3_f1_ct_ffi::core_f1_store_abi2::sift_store_free_stats;
use crate::r3_f1_ct_ffi::f1_store_entry_ffi::sift_store_meta_upgrade_bm25_f21;
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::{sift_lane_extents, sift_lane_flag_sealed};

const ALLOCSET_SMALL_MIN: usize = 0;
const ALLOCSET_SMALL_INIT: usize = 1024;
const ALLOCSET_SMALL_MAX: usize = 8192;
const BAS_BULKREAD: c_int = 1;
const SIFT_FORMAT_MAJOR: u16 = 2;
const RELKIND_INDEX: u8 = b'i';
const RELKIND_PARTITIONED_INDEX: u8 = b'I';

#[inline]
unsafe fn c_sql(op: i32, sub: i64, fill: impl FnOnce(&mut Bm25PgCall)) -> Bm25PgCall {
    let mut x = Bm25PgCall::zeroed();
    x.i[0] = sub;
    fill(&mut x);
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_bm25_pg_op` wraps PG calls in `SIFT_HOST_TRY`.
    let st = unsafe { sift_bm25_pg_op(op, &raw mut x, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_st(st, &eb) };
    x
}

unsafe fn open_bm25_rel_rs(relid: u32, col_fn: *const c_char) -> Result<*mut c_void, SiftError> {
    let mut info = Bm25aIndexInfo::default();
    let idx = pg_try(|| unsafe { index_open(sift_rel_must_exist(relid), ACCESS_SHARE_LOCK) })?;
    // SAFETY: `idx` is an open valid `Relation`.
    unsafe { bm25a_index_info(idx, &mut info) };
    if info.is_sift_am {
        return Ok(idx);
    }
    let is_col = pg_try(|| unsafe {
        let ic = !col_fn.is_null() && sift_col_is_index(idx);
        index_close(idx, ACCESS_SHARE_LOCK);
        ic
    })?;
    let rname = pg_try(|| unsafe { get_rel_name(relid) })?;
    let name_s = if rname.is_null() {
        "?"
    } else {
        unsafe { CStr::from_ptr(rname) }.to_str().unwrap_or("?")
    };
    if is_col {
        let cfn = unsafe { CStr::from_ptr(col_fn) }.to_str().unwrap_or("");
        let msg = std::ffi::CString::new(format!(
            "\"{name_s}\" is a sift_col index, not a sift BM25 index"
        ))
        .unwrap_or_default();
        let hint = std::ffi::CString::new(format!("Use sift.{cfn}() for sift_col indexes."))
            .unwrap_or_default();
        crate::guard::host_try(|eb| unsafe {
            bm25a_ereport_try(6, msg.as_ptr(), ptr::null(), hint.as_ptr(), eb)
        })?;
    } else {
        let msg = std::ffi::CString::new(format!("\"{name_s}\" is not a sift index"))
            .unwrap_or_default();
        crate::guard::host_try(|eb| unsafe {
            bm25a_ereport_try(6, msg.as_ptr(), ptr::null(), ptr::null(), eb)
        })?;
    }
    Ok(ptr::null_mut())
}

pub(crate) fn try_sql_ext_op(op: i32, c: &mut Bm25PgCall) -> Option<Result<(), SiftError>> {
    let sub = c.i[0];
    match (op, sub) {
        (11, 0) => Some(pg_try(|| unsafe {
            let oid = c.u[0] as u32;
            let blk = c.u[1] as u32;
            SetCurrentStatementStartTimestamp();
            StartTransactionCommand();
            let cx = sift_mem_allocset_create(
                r3_host_mcxt_current(),
                c"sift maintenance step".as_ptr(),
            );
            let old = r3_host_mcxt_switch(cx);
            let bud = sift_mem_budget_bytes(1, 1, 1);
            let mt = c_sql(11, 9, |x| {
                x.p[0] = cx;
                x.u[0] = bud as u64;
            })
            .p[1];
            let idx = sift_try_open_index(oid, ROW_EXCLUSIVE_LOCK);
            let mut is_bm = false;
            if !idx.is_null() {
                let mut info = Bm25aIndexInfo::default();
                bm25a_index_info(idx, &mut info);
                is_bm = info.is_sift_am;
            }
            let ok = is_bm
                && sift_maint_worker_options(idx)
                && ConditionalLockPage(idx, blk, EXCLUSIVE_LOCK)
                && maint_lock_mode(idx, false, ROW_EXCLUSIVE_LOCK);
            *c = Bm25PgCall::zeroed();
            c.p = [cx, old, mt, idx, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut()];
            c.i[1] = GetCurrentTimestamp();
            c.b[0] = ok;
            c.b[1] = is_bm;
        })),
        (11, 6) => Some(pg_try(|| unsafe {
            SetCurrentStatementStartTimestamp();
            StartTransactionCommand();
            let idx = sift_try_open_index(c.u[0] as u32, ROW_EXCLUSIVE_LOCK);
            let mut ok = false;
            if !idx.is_null() {
                let mut info = Bm25aIndexInfo::default();
                bm25a_index_info(idx, &mut info);
                ok = info.is_sift_am && sift_maint_worker_options(idx);
            }
            *c = Bm25PgCall::zeroed();
            c.p[0] = idx;
            c.b[0] = ok;
        })),
        (12, 2) => Some(pg_try(|| unsafe {
            let err_ptr = c.p[0];
            let oid = c.u[0] as u32;
            SetCurrentStatementStartTimestamp();
            StartTransactionCommand();
            let idx = sift_try_open_index(oid, ROW_EXCLUSIVE_LOCK);
            if !idx.is_null() {
                if sift_meta_peek_format(idx).major == SIFT_FORMAT_MAJOR {
                    let _ = c_sql(12, 0, |x| {
                        x.p[0] = idx;
                        x.p[1] = err_ptr;
                    });
                }
                index_close(idx, ROW_EXCLUSIVE_LOCK);
            }
            CommitTransactionCommand();
        })),
        (13, 3) => Some(pg_try(|| unsafe {
            if c.b[0] {
                let cx = if c.b[1] {
                    AllocSetContextCreateInternal(
                        r3_host_mcxt_current(),
                        c"sift segment merge".as_ptr(),
                        ALLOCSET_SMALL_MIN,
                        ALLOCSET_SMALL_INIT,
                        ALLOCSET_SMALL_MAX,
                    )
                } else {
                    sift_mem_allocset_create(
                        r3_host_mcxt_current(),
                        c"sift segment stream merge".as_ptr(),
                    )
                };
                let old = r3_host_mcxt_switch(cx);
                let bud = sift_mem_budget_bytes(1, 1, 1);
                let mt = c_sql(13, 14, |x| {
                    x.p[0] = cx;
                    x.u[0] = bud as u64;
                })
                .p[1];
                let strat = if c.b[1] {
                    GetAccessStrategy(BAS_BULKREAD)
                } else {
                    ptr::null_mut()
                };
                *c = Bm25PgCall::zeroed();
                c.p = [cx, old, mt, strat, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut()];
                c.u[0] = bud as u64;
            } else {
                #[cfg(feature = "testing")]
                crate::r3_core_ffi::core_test::mem_leak::sift_mem_assert_within(c.p[2]);
                let _ = r3_host_mcxt_switch(c.p[1]);
                MemoryContextDelete(c.p[0]);
                sift_mem_trim_if_free(c.u[0] as usize);
            }
        })),
        (13, 6) => Some(pg_try(|| unsafe {
            let cx = AllocSetContextCreateInternal(
                r3_host_mcxt_current(),
                c"sift segment merge".as_ptr(),
                ALLOCSET_SMALL_MIN,
                ALLOCSET_SMALL_INIT,
                ALLOCSET_SMALL_MAX,
            );
            let _ = c_sql(13, 13, |x| x.p[0] = cx);
            let old = r3_host_mcxt_switch(cx);
            c.p[1] = GetAccessStrategy(BAS_BULKREAD);
            let _ = r3_host_mcxt_switch(old);
            c.p[0] = cx;
        })),
        (14, 5) => Some(pg_try(|| unsafe {
            let (idx, wt, seg) = (c.p[0], c.p[1], c.p[2]);
            let cx = sift_mem_allocset_create(r3_host_mcxt_current(), c"sift promote".as_ptr());
            let old = r3_host_mcxt_switch(cx);
            let bud = sift_mem_budget_bytes(1, 1, 1);
            let aux = c_sql(14, 11, |x| {
                x.p[0] = cx;
                x.u[0] = bud as u64;
            });
            sift_vacuum_delay_point();
            sift_lane_flag_sealed(idx, seg.cast());
            let mut npages = 0 as c_int;
            let pages = sift_lane_extents(idx, seg.cast(), &mut npages);
            let mut bytes = 0u64;
            for i in 0..(npages.max(0) as usize) {
                bytes += u64::from((*pages.add(i)).nblocks) * 8192;
            }
            sift_wt_expect(wt, bytes);
            *c = Bm25PgCall::zeroed();
            c.p = [
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                cx,
                old,
                aux.p[1],
                pages.cast(),
                ptr::null_mut(),
            ];
            c.i = [0, i64::from(npages), GetCurrentTimestamp(), aux.i[1], 0, 0, 0, 0];
            c.u = [bytes, (sift_mem_maint_kb() as u64) * 1024, 0, 0, 0, 0, 0, 0];
            c.b[0] = aux.b[0];
        })),
        (15, 7) => Some(pg_try(|| unsafe {
            let (idx, wt, in_segs, n, need_dt) = (c.p[0], c.p[1], c.p[2], c.i[1] as c_int, c.b[0]);
            let cx = sift_mem_allocset_create(r3_host_mcxt_current(), c"sift merge".as_ptr());
            let old = r3_host_mcxt_switch(cx);
            let bud = sift_mem_budget_bytes(1, 1, 1);
            let aux = c_sql(15, 13, |x| {
                x.p[0] = idx;
                x.p[1] = cx;
                x.u[0] = bud as u64;
            });
            let mi_ptr = aux.p[2].cast::<CSiftMaintInputs>();
            *mi_ptr = sift_maint_inputs(idx, in_segs.cast(), n);
            sift_wt_expect(wt, (*mi_ptr).bytes);
            sift_wt_pace_worker(wt);
            let segs = in_segs.cast::<crate::flip1_bm25::SiftSegEntry>();
            for i in 0..(n.max(0) as usize) {
                sift_vacuum_delay_point();
                sift_wt_charge(wt, (*segs.add(i)).bytes / 8192);
            }
            let dt = if need_dt {
                sift_doctext_open(idx, false, false)
            } else {
                ptr::null_mut()
            };
            *c = Bm25PgCall::zeroed();
            c.p = [
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                cx,
                old,
                aux.p[1],
                mi_ptr.cast(),
                dt,
            ];
            c.i[2] = GetCurrentTimestamp();
            c.f[0] = aux.f[0];
            c.f[1] = aux.f[1];
        })),
        (30, 0) => Some(exec_sql_open(c)),
        (30, 5) => Some(exec_worker_dir_sql(c)),
        (30, 7) if !c.b[1] => Some(exec_verify_run(c)),
        (30, 8) => Some(pg_try(|| unsafe {
            let (idx, snap, mcxt, rs_ctx) = (c.p[0], c.p[1], c.p[2], c.p[3]);
            let mut info = Bm25aIndexInfo::default();
            bm25a_index_info(idx, &mut info);
            let heap = table_open(IndexGetRelation(info.relid, false), ACCESS_SHARE_LOCK);
            let ii = BuildIndexInfo(idx);
            let rowcx = sift_mem_allocset_create(mcxt, c"sift verify heap row".as_ptr());
            let _ = c_sql(30, 13, |x| {
                x.p = [idx, heap, ii, snap, rowcx, rs_ctx, mcxt, ptr::null_mut()];
            });
            MemoryContextDelete(rowcx);
            table_close(heap, ACCESS_SHARE_LOCK);
        })),
        #[cfg(feature = "testing")]
        (32, 0) if c.i[1] == 1 => Some(exec_test_upgrade_f21(c)),
        _ => None,
    }
}

fn exec_sql_open(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let (fcinfo, col_fn, init_srf, want_free) = (c.p[0], c.p[1].cast::<c_char>(), c.b[0], c.b[1]);
    if init_srf {
        pg_try(|| unsafe { InitMaterializedSRF(fcinfo, 0) })?;
    }
    let relid = pg_try(|| unsafe { c_sql(30, 10, |x| x.p[0] = fcinfo).u[0] as u32 })?;
    let idx = unsafe { open_bm25_rel_rs(relid, col_fn)? };
    pg_try(|| unsafe {
        let snap = sift_dir_read(idx);
        let fs = if want_free {
            sift_store_free_stats(idx)
        } else {
            core::mem::zeroed()
        };
        let meta = c_sql(30, 11, |x| x.p[0] = snap.cast());
        let nblks = if want_free {
            u64::from(RelationGetNumberOfBlocksInFork(idx, 0))
        } else {
            0
        };
        let cx = sift_mem_allocset_create(r3_host_mcxt_current(), c"sift sql".as_ptr());
        *c = Bm25PgCall::zeroed();
        c.p = [fcinfo, idx, snap.cast(), cx, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut()];
        c.u = [
            meta.u[0],
            nblks,
            meta.u[1],
            fs.blocks as u64,
            fs.reusable as u64,
            fs.records as u64,
            meta.u[2],
            meta.u[3],
        ];
        c.b[0] = want_free && RecoveryInProgress();
    })
}

fn exec_verify_run(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let (chk, rs_vctx, oid, heap) = (c.p[0], c.p[1], c.u[0] as u32, c.b[0]);
    pg_try(|| unsafe {
        sift_inspect_expect(sift_rel_must_exist(oid), c"sift".as_ptr(), ptr::null());
        sift_check_maintain(oid);
    })?;
    let idx = unsafe { open_bm25_rel_rs(oid, ptr::null())? };
    pg_try(|| unsafe {
        sift_check_maintain(oid);
        let _ = c_sql(30, 12, |x| {
            x.p[0] = chk;
            x.p[1] = idx;
            x.p[2] = rs_vctx;
            x.b[0] = heap;
        });
        index_close(idx, ACCESS_SHARE_LOCK);
    })
}

#[cfg(feature = "testing")]
fn exec_test_upgrade_f21(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let fcinfo = c.p[0];
    let oid = pg_try(|| unsafe { c_sql(30, 10, |x| x.p[0] = fcinfo).u[0] as u32 })?;
    let idx = pg_try(|| unsafe { index_open(sift_rel_must_exist(oid), ROW_EXCLUSIVE_LOCK) })?;
    let mut info = Bm25aIndexInfo::default();
    unsafe { bm25a_index_info(idx, &mut info) };
    if !info.is_sift_am {
        let rname = pg_try(|| unsafe {
            let rn = get_rel_name(oid);
            index_close(idx, ROW_EXCLUSIVE_LOCK);
            rn
        })?;
        let name_s = if rname.is_null() {
            "?"
        } else {
            unsafe { CStr::from_ptr(rname) }.to_str().unwrap_or("?")
        };
        let msg = std::ffi::CString::new(format!("\"{name_s}\" is not a sift BM25 index"))
            .unwrap_or_default();
        crate::guard::host_try(|eb| unsafe {
            bm25a_ereport_try(6, msg.as_ptr(), ptr::null(), ptr::null(), eb)
        })?;
    }
    pg_try(|| unsafe {
        let upgraded = sift_store_meta_upgrade_bm25_f21(idx);
        *c = Bm25PgCall::zeroed();
        c.p[0] = fcinfo;
        c.p[1] = idx;
        c.b[0] = upgraded;
    })
}

unsafe fn worker_open_rs(relid: u32) -> Result<*mut c_void, SiftError> {
    let idx = pg_try(|| unsafe {
        sift_inspect_expect(relid, ptr::null(), ptr::null());
        try_relation_open(relid, ACCESS_SHARE_LOCK)
    })?;
    if idx.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut info = Bm25aIndexInfo::default();
    unsafe { bm25a_index_info(idx, &mut info) };
    if info.relkind != RELKIND_INDEX && info.relkind != RELKIND_PARTITIONED_INDEX {
        let rname = pg_try(|| unsafe {
            relation_close(idx, ACCESS_SHARE_LOCK);
            get_rel_name(relid)
        })?;
        let name_s = if rname.is_null() {
            "?"
        } else {
            unsafe { CStr::from_ptr(rname) }.to_str().unwrap_or("?")
        };
        let msg = std::ffi::CString::new(format!("\"{name_s}\" is not an index")).unwrap_or_default();
        crate::guard::host_try(|eb| unsafe {
            bm25a_ereport_try(6, msg.as_ptr(), ptr::null(), ptr::null(), eb)
        })?;
    }
    let is_ok = info.is_sift_am || pg_try(|| unsafe { sift_col_is_index(idx) })?;
    if !is_ok {
        let rname = pg_try(|| unsafe {
            relation_close(idx, ACCESS_SHARE_LOCK);
            get_rel_name(relid)
        })?;
        let name_s = if rname.is_null() {
            "?"
        } else {
            unsafe { CStr::from_ptr(rname) }.to_str().unwrap_or("?")
        };
        let msg = std::ffi::CString::new(format!("\"{name_s}\" is not a sift or sift_col index"))
            .unwrap_or_default();
        crate::guard::host_try(|eb| unsafe {
            bm25a_ereport_try(6, msg.as_ptr(), ptr::null(), ptr::null(), eb)
        })?;
    }
    Ok(idx)
}

fn exec_worker_dir_sql(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let (fcinfo, is_hist) = (c.p[0], c.b[0]);
    let oid = pg_try(|| unsafe { c_sql(30, 10, |x| x.p[0] = fcinfo).u[0] as u32 })?;
    let idx = unsafe { worker_open_rs(oid)? };
    if idx.is_null() {
        *c = Bm25PgCall::zeroed();
        c.b[0] = true;
        return Ok(());
    }
    let mut info = Bm25aIndexInfo::default();
    unsafe { bm25a_index_info(idx, &mut info) };
    if is_hist {
        if info.relkind != RELKIND_INDEX {
            pg_try(|| unsafe { relation_close(idx, ACCESS_SHARE_LOCK) })?;
            *c = Bm25PgCall::zeroed();
            c.b[1] = true;
            return Ok(());
        }
        return pg_try(|| unsafe {
            let snap = sift_dir_read(idx);
            let m = c_sql(30, 14, |x| {
                x.p[0] = snap.cast();
                x.b[0] = true;
            });
            let jname = sift_job_name(m.i[3] as i32);
            relation_close(idx, ACCESS_SHARE_LOCK);
            *c = Bm25PgCall::zeroed();
            c.p[0] = fcinfo;
            c.p[1] = if jname.is_null() { c"".as_ptr() } else { jname }.cast_mut().cast();
            c.i[1] = m.i[1];
            c.i[2] = m.i[2];
            c.u[0] = m.u[0];
        });
    }
    pg_try(|| unsafe {
        let in_rec = RecoveryInProgress();
        let busy = !in_rec && sift_maintenance_busy(idx);
        let snap = sift_dir_read(idx);
        let mut nsegs = 0 as c_int;
        let segs = r3_host_dir_segs(snap.cast(), &mut nsegs);
        let mut sealed = 0u64;
        for i in 0..(nsegs.max(0) as usize) {
            if (*segs.add(i)).kind == SIFT_SEG_WBUF_SEALED {
                sealed += 1;
            }
        }
        let m = c_sql(30, 14, |x| {
            x.p[0] = snap.cast();
            x.b[0] = false;
        });
        let sqlst = unpack_sql_state(m.i[1] as c_int);
        let msg_p = m.p[1].cast::<c_char>();
        let ok_utf8 = !msg_p.is_null()
            && pg_verifymbstr(msg_p, CStr::from_ptr(msg_p).to_bytes().len() as c_int, true);
        relation_close(idx, ACCESS_SHARE_LOCK);
        *c = Bm25PgCall::zeroed();
        c.p[0] = fcinfo;
        c.p[1] = sqlst.cast();
        c.p[2] = if ok_utf8 { msg_p } else { c"(unreadable)".as_ptr() }.cast_mut().cast();
        c.i[2] = m.i[2];
        c.i[3] = m.i[3];
        c.u = [nsegs as u64, sealed, m.u[0], 0, 0, 0, 0, 0];
        c.b = [false, in_rec, busy, false];
    })
}

/// # Safety
/// `seg` and `toc` must be valid PostgreSQL parallel worker DSM handles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25_merge_worker(seg: *mut c_void, toc: *mut c_void) {
    crate::r3_bm25_ffi::pg_a::pg_call(ptr::null_mut(), || {
        pg_try(|| unsafe {
            let mut w = [0usize; 16];
            let wp = w.as_mut_ptr().cast::<c_void>();
            let info = c_sql(13, 15, |x| {
                x.p[0] = wp;
                x.p[1] = toc;
                x.p[2] = seg;
            });
            #[cfg(feature = "testing")]
            {
                let cx = AllocSetContextCreateInternal(
                    r3_host_mcxt_current(),
                    c"sift merge worker".as_ptr(),
                    ALLOCSET_SMALL_MIN,
                    ALLOCSET_SMALL_INIT,
                    ALLOCSET_SMALL_MAX,
                );
                let _ = c_sql(13, 13, |x| x.p[0] = cx);
            }
            let _ = ranges_worker_impl(info.p[3], ptr::null_mut(), info.p[4], seg);
            sift_par_worker_end(wp);
        })
    });
}
