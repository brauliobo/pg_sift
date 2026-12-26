//! Split submodule of `am_host_a`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use super::am_host_a::{
    ACCESS_SHARE_LOCK, NO_LOCK, ROW_EXCLUSIVE_LOCK, SHARE_LOCK, cm_op, cm_q, cm_rel_info,
    sift_cpg_get_attnum, sift_cpg_index_close, sift_cpg_index_open, sift_cpg_mcxt_current,
    sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_close,
};
use crate::r3_col_ffi::col_admin::{CR3CacheRow, CR3ShmNote, CSiftIxScan};
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_f1_bm_ffi::abi::SiftConnStampC;
use crate::r3_f1_bm_ffi::conn::SiftConnSpecsC;
use crate::r3_f1_bm_ffi::conn::decl::{sift_conn_parse, sift_conn_specs_free};
use crate::r3_tbl2_ffi::col_am_conn::{
    CJrnlCoversInfo, CServingCandInfo, CSiftConnSpec, CSiftConnSpecs,
};
use crate::r3_tbl2_ffi::col_am_lock::{CParentKey, CVxidConflict};
use crate::r3_tbl2_ffi::col_am_router::{sift_rs_col_ops_for_build, sift_rs_col_ops_of_major};
use sift_abi::{SiftErrBuf, SiftStatus};

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_col_aminsert_run_try(
    index: *mut c_void,
    values: *mut c_void,
    isnull: *mut bool,
    heap_tid: *mut c_void,
    heap: *mut c_void,
    check_unique: c_int,
    index_unchanged: bool,
    index_info: *mut c_void,
    out_inserted: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 6)
        .p(0, index)
        .p(1, values)
        .p(2, isnull.cast())
        .p(3, heap_tid)
        .p(4, heap)
        .i(1, check_unique as i64)
        .b(1, index_unchanged)
        .p(5, index_info);
    let st = unsafe { cm_op(11, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_inserted = c.b[0] };
    }
    st
}

pub(crate) unsafe fn sift_r3_col_vacuum_stats_try(
    stats: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !stats.is_null() {
        unsafe { *out = stats };
        return SiftStatus::Ok;
    }
    unsafe { sift_cpg_palloc(sift_cpg_mcxt_current(), 128, true, out, err) }
}

pub(crate) unsafe fn sift_r3_col_ambulkdelete_run_try(
    info: *mut c_void,
    stats: *mut c_void,
    cb: *mut c_void,
    cb_state: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 8)
        .p(0, info)
        .p(1, stats)
        .p(2, cb)
        .p(3, cb_state);
    let st = unsafe { cm_op(11, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[4] };
    }
    st
}

pub(crate) unsafe fn sift_r3_col_amvacuumcleanup_run_try(
    info: *mut c_void,
    stats: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 9).p(0, info).p(1, stats);
    let st = unsafe { cm_op(11, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[2] };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_col_amcostestimate_run_try(
    root: *mut c_void,
    path: *mut c_void,
    loop_count: f64,
    startup: *mut f64,
    total: *mut f64,
    selectivity: *mut f64,
    correlation: *mut f64,
    pages: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 10).p(0, root).p(1, path);
    c.d[0] = loop_count;
    c.p[2] = startup.cast();
    c.p[3] = total.cast();
    c.p[4] = selectivity.cast();
    c.p[5] = correlation.cast();
    c.u[0] = pages as usize as u64;
    unsafe { cm_op(11, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_col_ops_first_build_phase(ops: *const c_void) -> i64 {
    let mut c = CpgCall::default();
    c.p[0] = ops as *mut c_void;
    unsafe { cm_q(4, &mut c) };
    c.i[0]
}

pub(crate) unsafe fn sift_r3_col_ops_buildphasename_try(
    ops: *const c_void,
    phase: i64,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 11)
        .p(0, ops as *mut c_void)
        .i(1, phase);
    let st = unsafe { cm_op(11, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[1].cast() };
    }
    st
}

pub(crate) unsafe fn sift_r3_col_ambeginscan_run_try(
    index: *mut c_void,
    nkeys: c_int,
    norderbys: c_int,
    quar_flag: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 12)
        .p(0, index)
        .i(1, nkeys as i64)
        .i(2, norderbys as i64)
        .u(0, quar_flag as u64);
    let st = unsafe { cm_op(11, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[1] };
    }
    st
}

pub(crate) unsafe fn sift_r3_col_amcanreturn_run_try(
    index: *mut c_void,
    attno: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 13).p(0, index).i(1, attno as i64);
    let st = unsafe { cm_op(11, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.b[0] };
    }
    st
}

pub(crate) unsafe fn sift_r3_col_default_opclass_present_try(
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 14;
    let st = unsafe { cm_op(11, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.b[0] };
    }
    st
}

// ---- col_am_lock.rs host helpers ----

pub(crate) unsafe fn sift_r3_lock_ordinary_col_index(parse: *mut c_void) -> *mut c_void {
    let mut c = CpgCall::default();
    c.p[0] = parse;
    unsafe { cm_q(5, &mut c) };
    c.p[1]
}

pub(crate) unsafe fn sift_r3_lock_db_has_extension_try(
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    let st = unsafe { cm_op(12, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.b[0] };
    }
    st
}

pub(crate) unsafe fn sift_r3_lock_build_option_try(
    stmt: *const c_void,
    name: *const c_char,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 1)
        .p(0, stmt as *mut c_void)
        .p(1, name as *mut c_void);
    let st = unsafe { cm_op(12, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[2].cast() };
    }
    st
}

pub(crate) unsafe fn sift_r3_lock_build_ops_info_try(
    has_journal_ready: *mut bool,
    tracks_addresses: *mut bool,
    ops_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ops = ptr::null();
    let st = unsafe { sift_rs_col_ops_for_build(&mut ops, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut c = CpgCall::default();
    c.p[0] = ops as *mut c_void;
    unsafe { cm_q(4, &mut c) };
    unsafe {
        *has_journal_ready = c.b[0];
        *tracks_addresses = c.b[1];
        *ops_out = ops;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_lock_stmt_idxname(stmt: *const c_void) -> *const c_char {
    let mut c = CpgCall::default();
    c.p[0] = stmt as *mut c_void;
    unsafe { cm_q(5, &mut c) };
    c.p[2].cast()
}

pub(crate) unsafe fn sift_r3_lock_child_relid_try(
    stmt: *mut c_void,
    mode: c_int,
    out_oid: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 2).p(0, stmt).i(1, mode as i64);
    let st = unsafe { cm_op(12, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_oid = c.u[0] as u32 };
    }
    st
}

pub(crate) unsafe fn sift_r3_lock_is_plain_heap_am_try(
    oid: u32,
    out_is_heap: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 3).u(0, oid as u64);
    let st = unsafe { cm_op(12, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_is_heap = c.u[1] == 2 }; // HEAP_TABLE_AM_OID = 2
    }
    st
}

pub(crate) unsafe fn sift_r3_lock_is_plain_heap_try(
    oid: u32,
    out_plain: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 4).u(0, oid as u64);
    let st = unsafe { cm_op(12, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_plain = c.b[0] };
    }
    st
}

pub(crate) unsafe fn sift_r3_lock_held_by_me(oid: u32, mode: c_int) -> bool {
    let mut c = CpgCall::default().u(0, oid as u64).i(1, mode as i64);
    unsafe { cm_q(2, &mut c) };
    c.b[2]
}

pub(crate) unsafe fn sift_r3_lock_conditional_oid_try(
    oid: u32,
    mode: c_int,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 5)
        .i(2, 0)
        .u(0, oid as u64)
        .i(1, mode as i64);
    let st = unsafe { cm_op(12, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_ok = c.b[0] };
    }
    st
}

pub(crate) unsafe fn sift_r3_lock_unlock_oid_try(
    oid: u32,
    mode: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 5)
        .i(2, 2)
        .u(0, oid as u64)
        .i(1, mode as i64);
    unsafe { cm_op(12, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_lock_rel_name_try(
    oid: u32,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 5).i(2, 5).u(0, oid as u64);
    let st = unsafe { cm_op(12, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[0].cast() };
    }
    st
}

pub(crate) unsafe fn sift_r3_lock_collect_auto_parents_try(
    child: u32,
    stmt: *mut c_void,
    out_keys: *mut *mut CParentKey,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 9).u(0, child as u64).p(0, stmt);
    let st = unsafe { cm_op(12, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let n = c.i[1] as usize;
    if n == 0 {
        unsafe {
            *out_keys = ptr::null_mut();
            *out_n = 0;
        }
        return SiftStatus::Ok;
    }
    let packed = c.p[1].cast::<u64>();
    let dst = match unsafe { crate::r3_col_ffi::pg_prim::palloc_cur::<CParentKey>(n, false, err) } {
        Ok(p) => p,
        Err(st) => {
            unsafe { sift_cpg_pfree(packed.cast()) };
            return st;
        }
    };
    for i in 0..n {
        let v = unsafe { *packed.add(i) };
        unsafe {
            *dst.add(i) = CParentKey {
                table: (v >> 16) as u32,
                att: (v & 0xffff) as u16 as i16,
            };
        }
    }
    unsafe {
        sift_cpg_pfree(packed.cast());
        *out_keys = dst;
        *out_n = n as c_int;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_lock_collect_named_parents_try(
    child: u32,
    text: *const c_char,
    out_keys: *mut *mut CParentKey,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut perr: *const c_char = ptr::null();
    let specs: *mut SiftConnSpecsC = unsafe { sift_conn_parse(text, &mut perr) };
    if specs.is_null() {
        unsafe {
            *out_keys = ptr::null_mut();
            *out_n = 0;
        }
        return SiftStatus::Ok;
    }
    let cap = (unsafe { (*specs).n }).max(1) as usize;
    let dst = match unsafe { crate::r3_col_ffi::pg_prim::palloc_cur::<CParentKey>(cap, false, err) }
    {
        Ok(p) => p,
        Err(st) => {
            unsafe { sift_conn_specs_free(specs) };
            return st;
        }
    };
    let mut n = 0usize;
    let sn = unsafe { (*specs).n } as usize;
    for i in 0..sn {
        let s = unsafe { (*specs).c[i] };
        let mut c = CpgCall::default()
            .i(0, 18)
            .u(0, child as u64)
            .p(0, unsafe { (*s).parent_schema }.cast())
            .p(1, unsafe { (*s).parent_table }.cast())
            .i(1, NO_LOCK as i64)
            .b(0, true);
        let st = unsafe { cm_op(12, &mut c, err) };
        if st != SiftStatus::Ok {
            unsafe { sift_conn_specs_free(specs) };
            return st;
        }
        let p = c.u[1] as u32;
        if p == 0 || p == child {
            continue;
        }
        let a = unsafe { sift_cpg_get_attnum(p, (*s).parent_key) };
        if a != 0 {
            unsafe { *dst.add(n) = CParentKey { table: p, att: a } };
            n += 1;
        }
    }
    unsafe {
        sift_conn_specs_free(specs);
        *out_keys = dst;
        *out_n = n as c_int;
    }
    SiftStatus::Ok
}

pub(super) unsafe fn parent_held_strong(
    relid: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut c = CpgCall::default()
        .i(0, 10)
        .u(0, relid as u64)
        .i(1, ROW_EXCLUSIVE_LOCK as i64);
    let st = unsafe { cm_op(12, &mut c, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if !c.p[0].is_null() {
        unsafe { sift_cpg_pfree(c.p[0]) };
    }
    Ok(c.i[2] > 0)
}

pub(crate) unsafe fn sift_r3_lock_prelock_parent_try(
    table: u32,
    att: i16,
    ops: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if unsafe { sift_r3_lock_held_by_me(table, SHARE_LOCK) } {
        return SiftStatus::Ok;
    }
    match unsafe { parent_held_strong(table, err) } {
        Ok(true) => return SiftStatus::Ok,
        Err(st) => return st,
        Ok(false) => {}
    }
    let mut c = CpgCall::default()
        .i(0, 15)
        .u(0, table as u64)
        .i(1, ACCESS_SHARE_LOCK as i64);
    let st = unsafe { cm_op(12, &mut c, err) };
    if st != SiftStatus::Ok || c.p[1].is_null() {
        return st;
    }
    let parent = c.p[1];
    let pinfo = unsafe { cm_rel_info(parent) };
    if pinfo.b[0] {
        let mut op_q = CpgCall::default();
        op_q.p[0] = ops as *mut c_void;
        unsafe { cm_q(4, &mut op_q) };
        let major = op_q.u[0] as u16;
        let mut pidx = 0u32;
        let st = unsafe {
            crate::r3_tbl2_ffi::col_am_conn::sift_rs_conn_serving_index(
                parent, att, major, &mut pidx, err,
            )
        };
        if st != SiftStatus::Ok {
            unsafe { sift_cpg_rel_close(parent, ACCESS_SHARE_LOCK) };
            return st;
        }
        if pidx != 0 {
            let mut idx = ptr::null_mut();
            let st = unsafe { sift_cpg_index_open(pidx, ACCESS_SHARE_LOCK, &mut idx, err) };
            if st != SiftStatus::Ok {
                unsafe { sift_cpg_rel_close(parent, ACCESS_SHARE_LOCK) };
                return st;
            }
            let mut rc = CpgCall::default()
                .i(0, 15)
                .p(0, ops as *mut c_void)
                .p(1, parent)
                .p(2, idx);
            let st = unsafe { cm_op(11, &mut rc, err) };
            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
            if st != SiftStatus::Ok {
                unsafe { sift_cpg_rel_close(parent, ACCESS_SHARE_LOCK) };
                return st;
            }
            if !rc.b[0] {
                let held = match unsafe { parent_held_strong(table, err) } {
                    Ok(v) => v,
                    Err(st) => {
                        unsafe { sift_cpg_rel_close(parent, ACCESS_SHARE_LOCK) };
                        return st;
                    }
                };
                if !held {
                    let mut lc = CpgCall::default()
                        .i(0, 5)
                        .i(2, 3)
                        .p(0, parent)
                        .i(1, SHARE_LOCK as i64);
                    let st = unsafe { cm_op(12, &mut lc, err) };
                    if st != SiftStatus::Ok {
                        unsafe { sift_cpg_rel_close(parent, ACCESS_SHARE_LOCK) };
                        return st;
                    }
                    if !lc.b[0] {
                        let held2 = match unsafe { parent_held_strong(table, err) } {
                            Ok(v) => v,
                            Err(st) => {
                                unsafe { sift_cpg_rel_close(parent, ACCESS_SHARE_LOCK) };
                                return st;
                            }
                        };
                        if !held2 {
                            lc.i[2] = 4;
                            let st = unsafe { cm_op(12, &mut lc, err) };
                            if st != SiftStatus::Ok {
                                unsafe { sift_cpg_rel_close(parent, ACCESS_SHARE_LOCK) };
                                return st;
                            }
                        }
                    }
                }
            }
        }
    }
    unsafe { sift_cpg_rel_close(parent, ACCESS_SHARE_LOCK) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_lock_get_conflicts_try(
    relid: u32,
    mode: c_int,
    out_items: *mut *mut CVxidConflict,
    out_count: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 10)
        .u(0, relid as u64)
        .i(1, mode as i64);
    let st = unsafe { cm_op(12, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let count = c.i[2] as usize;
    #[repr(C)]
    #[derive(Copy, Clone)]
    struct RawVxid {
        proc_number: c_int,
        local_xid: u32,
    }
    let raw = c.p[0].cast::<RawVxid>();
    if count == 0 {
        if !raw.is_null() {
            unsafe { sift_cpg_pfree(raw.cast()) };
        }
        unsafe {
            *out_items = ptr::null_mut();
            *out_count = 0;
        }
        return SiftStatus::Ok;
    }
    let mut arr = ptr::null_mut();
    let st = unsafe {
        sift_cpg_palloc(
            sift_cpg_mcxt_current(),
            count * core::mem::size_of::<CVxidConflict>(),
            false,
            &mut arr,
            err,
        )
    };
    if st != SiftStatus::Ok {
        unsafe { sift_cpg_pfree(raw.cast()) };
        return st;
    }
    let dst = arr.cast::<CVxidConflict>();
    for i in 0..count {
        let v = unsafe { *raw.add(i) };
        let mut pq = CpgCall::default();
        pq.i[0] = v.proc_number as i64;
        unsafe { cm_q(21, &mut pq) };
        unsafe {
            *dst.add(i) = CVxidConflict {
                pid: pq.i[1] as c_int,
                proc_number: v.proc_number,
                local_xid: v.local_xid,
            };
        }
    }
    unsafe {
        sift_cpg_pfree(raw.cast());
        *out_items = dst;
        *out_count = count as c_int;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_lock_log_waiting_try(
    relid: u32,
    count: c_int,
    detail: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 11)
        .u(0, relid as u64)
        .i(1, count as i64)
        .p(0, detail as *mut c_void);
    unsafe { cm_op(12, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_lock_wait_for_lockers_try(
    relid: u32,
    mode: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 12)
        .u(0, relid as u64)
        .i(1, mode as i64);
    unsafe { cm_op(12, &mut c, err) }
}

pub(crate) unsafe fn sift_r3_lock_evtrig_parsetree(
    fcinfo: *mut c_void,
    out_ok: *mut bool,
) -> *mut c_void {
    let mut c = CpgCall::default();
    c.p[0] = fcinfo;
    unsafe { cm_q(8, &mut c) };
    unsafe { *out_ok = c.b[0] };
    c.p[1]
}

// ---- col_am_conn.rs host helpers ----

pub(crate) unsafe fn cm_peek_format(
    idx: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(u64, u16, u64), SiftStatus> {
    let mut c = CpgCall::default().i(0, 0).p(0, idx);
    let st = unsafe { cm_op(17, &mut c, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok((c.u[0], c.u[1] as u16, c.u[2]))
}
