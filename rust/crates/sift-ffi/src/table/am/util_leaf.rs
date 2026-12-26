//! Rust orchestration for ProcessUtility, EventTrigger, DDL, Reindex, Rebind,
//! and Concurrent Validation helpers (replacing `src/host_pg/table_util_pg.c`).

use crate::f2::preagg::pdl_pg::derived_am::sift_derived_restore_bases;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

use crate::f2d_storage_ffi::f2_journal_ffi::prims::sift_f2s3_jrnl_check_drop_nn_try;
#[cfg(feature = "testing")]
use crate::r3_f2_gp_ffi::build_ffi::validate::sift_f2_validation_heap_blocks;
use crate::r3_f2_gp_ffi::build_ffi::validate::{
    sift_r3_f2_validate_concurrent, sift_r3_f2_validation_capture,
};
use crate::table::am::utility_ddl::{CAlterIdxScan, CEvTrigInfo};
use crate::table::am::utility_pg::{CBrinCheckInfo, CUtilityPreInfo};
use crate::table::common::{INVALID_OID, cstr_str};
use crate::table::f2::cache_util::classify_idx_opt_raw;
use crate::table::f2::leaf::{
    OP_AST, OP_CHECK_REQ, OP_DERIVED, OP_OWNER_SQL, OP_UTIL_CONSTRAINT_ATT, OP_UTIL_DROP_SESS,
    OP_UTIL_EVTRIG_SPI, OP_UTIL_REINDEX_READY, OP_UTIL_VAL_OP, Q_UTIL_LIST_LEN,
    Q_UTIL_LIST_NTH_OID, Q_UTIL_LIST_NTH_PTR, Q_UTIL_NODE_TAG, list_free, sift_am_oid_is_derived,
    sift_db_has_extension, sift_maint_here_available, sift_tbl_is_table, syscat, syscat_ptr,
    tbl_call, tbl_q, tbl_q_ptr,
};

use crate::abi::consts::RELKIND_INDEX;
const RELKIND_PARTITIONED_INDEX: u8 = b'I';
const SHARE_UPDATE_EXCL: i64 = 4;
#[allow(unused_imports)]
use crate::abi::consts::ACCESS_SHARE;
const ACCESS_EXCL: i64 = 8;
use crate::abi::consts::RELATION_RELATION_ID;
const NAMESPACE_RELATION_ID: u64 = 2615;
const BRIN_AM_OID: u32 = 3580;

const AST_ALTER_TABLE: u64 = 1;
const AST_ALTER_SCHEMA: u64 = 2;
const AST_DISCARD: u64 = 4;
const AST_DROP: u64 = 5;
const AST_INDEX: u64 = 6;
const AST_REINDEX: u64 = 7;
const AST_VACUUM: u64 = 9;
const AST_RENAME: u64 = 11;

const AT_ADD_COL: u64 = 1;
const AT_DROP_COL: u64 = 2;
const AT_ALTER_COL_TYPE: u64 = 3;
const AT_DROP_NOT_NULL: u64 = 4;
const AT_DROP_CONSTRAINT: u64 = 5;
const AT_SET_RELOPTS: u64 = 6;
const AT_RESET_RELOPTS: u64 = 7;
const AT_SET_AM: u64 = 8;

#[inline]
fn list_len(lst: *mut c_void) -> i64 {
    if lst.is_null() {
        0
    } else {
        tbl_q(Q_UTIL_LIST_LEN, lst, ptr::null(), 0) as i64
    }
}

#[inline]
fn list_nth_oid(lst: *mut c_void, idx: i64) -> u32 {
    tbl_q(Q_UTIL_LIST_NTH_OID, lst, ptr::null(), idx) as u32
}

#[inline]
fn list_nth_ptr(lst: *mut c_void, idx: i64) -> *mut c_void {
    tbl_q_ptr(Q_UTIL_LIST_NTH_PTR, lst, ptr::null(), idx)
}

#[inline]
fn pg_list_free(lst: *mut c_void) {
    if !lst.is_null() {
        // SAFETY: `lst` is a non-null PG `List *`.
        unsafe { list_free(lst) };
    }
}

fn owns_idx(oid: u32) -> Result<bool, SiftError> {
    if syscat(
        15,
        &[],
        &[u64::from(oid), RELATION_RELATION_ID as u64],
        0,
        0,
    )? != 0
    {
        return Ok(true);
    }
    let nsp = syscat(0, &[], &[u64::from(oid)], 0, 0)?;
    Ok(syscat(15, &[], &[nsp, NAMESPACE_RELATION_ID], 0, 0)? != 0)
}

pub(crate) fn has_brin_idx(rel: *mut c_void) -> Result<bool, SiftError> {
    let ix = syscat_ptr(17, &[rel], &[], 0)?;
    let n = list_len(ix);
    let mut found = false;
    for i in 0..n {
        let id = list_nth_oid(ix, i);
        if syscat(2, &[], &[u64::from(id)], 0, 0)? as u32 == BRIN_AM_OID {
            found = true;
            break;
        }
    }
    pg_list_free(ix);
    Ok(found)
}

pub(crate) fn make_inh_alter(parse: *mut c_void) -> Result<*mut c_void, SiftError> {
    if parse.is_null() || tbl_q(Q_UTIL_NODE_TAG, parse, ptr::null(), 0) != AST_ALTER_TABLE {
        return Ok(ptr::null_mut());
    }
    let cmds = tbl_call(OP_AST, &[parse], &[], &[1])?.u[0] as usize as *mut c_void;
    let mut out = ptr::null_mut();
    for i in 0..list_len(cmds) {
        let c = list_nth_ptr(cmds, i);
        let sub = tbl_call(OP_AST, &[c], &[], &[2])?.u[0];
        if matches!(
            sub,
            AT_ADD_COL | AT_DROP_COL | AT_ALTER_COL_TYPE | AT_DROP_NOT_NULL | AT_DROP_CONSTRAINT
        ) {
            out = syscat_ptr(26, &[out, c], &[], 0)?;
        }
    }
    if out.is_null() {
        return Ok(ptr::null_mut());
    }
    Ok(tbl_call(OP_AST, &[parse, out], &[], &[11])?.u[0] as usize as *mut c_void)
}

fn with_try_heap_index(
    oid: u32,
    idx_lock: i64,
    f: impl FnOnce(*mut c_void, *mut c_void) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let h = syscat(3, &[], &[u64::from(oid)], 0, 0)? as u32;
    if h == INVALID_OID {
        return Ok(());
    }
    let heap = syscat_ptr(38, &[], &[u64::from(h)], ACCESS_SHARE)?;
    if heap.is_null() {
        return Ok(());
    }
    let res = (|| -> Result<(), SiftError> {
        let ix = syscat_ptr(39, &[], &[u64::from(oid)], idx_lock)?;
        if !ix.is_null() {
            let r2 = f(heap, ix);
            let _ = syscat(42, &[ix], &[], idx_lock, 0);
            r2?;
        }
        Ok(())
    })();
    let _ = syscat(41, &[heap], &[], ACCESS_SHARE, 0);
    res
}

/// Replaces `sift_pg_util_wake_built_index_try`.
pub(crate) fn wake_built_index_leaf(oid: u32) -> Result<(), SiftError> {
    let am = syscat(7, &[], &[u64::from(oid)], 0, 0)? as u32;
    let col_am = syscat(13, &[], &[], 0, 0)? as u32;
    let eligible =
        (am == col_am || unsafe { sift_am_oid_is_derived(am) }) && sift_maint_here_available();
    if !eligible {
        return Ok(());
    }
    let rk = syscat(1, &[], &[u64::from(oid)], 0, 0)? as u8;
    if rk == RELKIND_PARTITIONED_INDEX {
        let ch = syscat_ptr(24, &[], &[u64::from(oid)], 0)?;
        let n = list_len(ch);
        let mut kids = Vec::with_capacity(n as usize);
        for i in 0..n {
            kids.push(list_nth_oid(ch, i));
        }
        pg_list_free(ch);
        for c in kids {
            if syscat(1, &[], &[u64::from(c)], 0, 0)? as u8 == RELKIND_INDEX as u8 {
                wake_built_index_leaf(c)?;
            }
        }
        return Ok(());
    }
    with_try_heap_index(oid, ACCESS_SHARE, |_, ix| {
        if am == col_am {
            tbl_call(OP_DERIVED, &[ix], &[], &[1]).map(|_| ())
        } else if tbl_call(OP_DERIVED, &[ix], &[], &[2])?.u[0] != 0 {
            tbl_call(OP_DERIVED, &[ix], &[], &[3]).map(|_| ())
        } else {
            Ok(())
        }
    })
}

pub(crate) fn reindex_xid_ready_leaf(oid: u32, xid: u32) -> Result<bool, SiftError> {
    Ok(tbl_call(
        OP_UTIL_REINDEX_READY,
        &[],
        &[u64::from(oid), u64::from(xid)],
        &[],
    )?
    .u[0]
        != 0)
}

pub(crate) fn refresh_deferred_one_leaf(oid: u32) -> Result<(), SiftError> {
    with_try_heap_index(oid, SHARE_UPDATE_EXCL, |heap, ix| {
        tbl_call(OP_DERIVED, &[ix, heap], &[], &[4]).map(|_| ())
    })
}

pub(crate) fn rebind_read_leaf(
    cb: unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const u8),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let _ = tbl_call(
        OP_OWNER_SQL,
        &[
            c"tier_policies".as_ptr().cast_mut().cast(),
            cb as *mut c_void,
            arg,
        ],
        &[],
        &[1],
    )?;
    Ok(())
}

pub(crate) fn rebind_one_leaf(
    relid: u32,
    table: u32,
    nsp: u32,
    name: *const u8,
) -> Result<(), SiftError> {
    if syscat(12, &[], &[u64::from(relid)], 0, 0)? != 0 {
        return Ok(());
    }
    let found = syscat(9, &[name.cast_mut().cast()], &[u64::from(nsp)], 0, 0)? as u32;
    if found != INVALID_OID
        && syscat(1, &[], &[u64::from(found)], 0, 0)? as u8 == RELKIND_INDEX as u8
        && syscat(3, &[], &[u64::from(found)], 0, 0)? as u32 == table
    {
        let _ = tbl_call(
            OP_OWNER_SQL,
            &[c"tier_policies".as_ptr().cast_mut().cast()],
            &[u64::from(relid), u64::from(found)],
            &[2],
        )?;
    }
    Ok(())
}

pub(crate) fn val_alloc_leaf(scan: *mut c_void) -> Result<*mut c_void, SiftError> {
    let a = tbl_call(OP_UTIL_VAL_OP, &[], &[], &[0])?;
    let b = a.p[0];
    let cx = a.p[1];
    if !scan.is_null() {
        let mut snap = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let st = unsafe { sift_r3_f2_validation_capture(scan, cx, &mut snap, &mut eb) };
        if !st.is_ok() {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        let _ = tbl_call(OP_UTIL_VAL_OP, &[b, snap.cast()], &[], &[3])?;
    }
    Ok(b)
}

pub(crate) fn val_arm_leaf(heap: *mut c_void) -> Result<(), SiftError> {
    let _ = tbl_call(OP_UTIL_VAL_OP, &[heap], &[], &[1])?;
    Ok(())
}

pub(crate) fn val_run_scan_leaf(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    snapshot: *mut c_void,
    state: *mut c_void,
    handle: *mut c_void,
) -> Result<(), SiftError> {
    let pre = tbl_call(OP_UTIL_VAL_OP, &[heap, handle], &[], &[2])?;
    let snap = pre.p[0];
    let mut wb = 0u64;
    if !snap.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        let st = unsafe {
            sift_r3_f2_validate_concurrent(
                heap,
                index,
                info,
                snapshot,
                state.cast(),
                snap.cast(),
                &mut wb,
                &mut eb,
            )
        };
        if !st.is_ok() {
            return Err(SiftError::from_err_buf(st, &eb));
        }
    }
    #[cfg(feature = "testing")]
    let end_blocks = wb + unsafe { sift_f2_validation_heap_blocks(heap) };
    #[cfg(not(feature = "testing"))]
    let end_blocks = wb;
    let _ = tbl_call(OP_UTIL_VAL_OP, &[heap, handle], &[end_blocks], &[4])?;
    Ok(())
}

/// Callback invoked from `tbl_utility_ddl` PG_CATCH rollback in `table_f1_pg.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tbl_drop_restore(
    heap_oid: u32,
    idx_oid: u32,
    changed: *mut c_void,
) {
    // SAFETY: restores derived base links after concurrent drop abort.
    unsafe {
        crate::table::common::tbl_pg_void(ptr::null_mut(), || {
            let h = syscat_ptr(38, &[], &[u64::from(heap_oid)], SHARE_UPDATE_EXCL)?;
            if !h.is_null() {
                let b = syscat_ptr(39, &[], &[u64::from(idx_oid)], SHARE_UPDATE_EXCL)?;
                if !b.is_null() {
                    sift_derived_restore_bases(h, b, changed);
                    let _ = syscat(42, &[b], &[], 0, 0);
                }
                let _ = syscat(41, &[h], &[], 0, 0);
            }
            Ok(())
        });
    }
}

pub(crate) fn prepare_drop_indexes_leaf(
    stmt: *const c_void,
    sess: *mut c_void,
) -> Result<(), SiftError> {
    let info = tbl_call(OP_AST, &[stmt.cast_mut()], &[], &[0])?;
    if info.u[0] == 0 {
        return Ok(());
    }
    let concurrent = info.u[1] != 0;
    let objects = info.p[0];
    let lock = if concurrent {
        SHARE_UPDATE_EXCL
    } else {
        ACCESS_EXCL
    };
    let col_am = syscat(13, &[], &[], 0, 0)? as u32;
    let mut drop_oids: Vec<u32> = Vec::new();
    for i in 0..list_len(objects) {
        let rv = syscat_ptr(32, &[list_nth_ptr(objects, i)], &[], 0)?;
        let oid = syscat(29, &[rv], &[], 0, 0)? as u32;
        if oid == INVALID_OID {
            continue;
        }
        let am = syscat(7, &[], &[u64::from(oid)], 0, 0)? as u32;
        if am == INVALID_OID
            || (am != col_am && !unsafe { sift_am_oid_is_derived(am) })
            || !owns_idx(oid)?
            || (concurrent && syscat(1, &[], &[u64::from(oid)], 0, 0)? as u8 != RELKIND_INDEX as u8)
        {
            continue;
        }
        let loid = syscat(31, &[rv], &[], lock, lock)? as u32;
        if loid != INVALID_OID {
            let inh = syscat_ptr(24, &[], &[u64::from(loid)], 0)?;
            for j in 0..list_len(inh) {
                let c = list_nth_oid(inh, j);
                if !drop_oids.contains(&c) {
                    drop_oids.push(c);
                }
            }
            pg_list_free(inh);
        }
    }
    if drop_oids.is_empty() {
        return Ok(());
    }
    let mut heaps: Vec<u32> = Vec::new();
    for &oid in &drop_oids {
        if syscat(1, &[], &[u64::from(oid)], 0, 0)? as u8 == RELKIND_INDEX as u8
            && syscat(7, &[], &[u64::from(oid)], 0, 0)? as u32 == col_am
        {
            let h = syscat(3, &[], &[u64::from(oid)], 0, 0)? as u32;
            if h != INVALID_OID && !heaps.contains(&h) {
                heaps.push(h);
            }
        }
    }
    if heaps.is_empty() {
        return Ok(());
    }
    let mut drop_list = ptr::null_mut();
    for &oid in &drop_oids {
        drop_list = syscat_ptr(27, &[drop_list], &[u64::from(oid)], 0)?;
    }
    let res: Result<(), SiftError> = (|| {
        for &h in &heaps {
            let hr = syscat_ptr(38, &[], &[u64::from(h)], lock)?;
            if !hr.is_null() {
                let ch = tbl_call(OP_DERIVED, &[hr, drop_list], &[u64::from(concurrent)], &[0])?.u
                    [0] as usize as *mut c_void;
                if !ch.is_null() && !sess.is_null() {
                    let _ = tbl_call(
                        OP_UTIL_DROP_SESS,
                        &[hr, sess, ch],
                        &[u64::from(drop_oids[0])],
                        &[],
                    )?;
                }
                let _ = syscat(41, &[hr], &[], 0, 0);
            }
        }
        let _ = syscat(28, &[], &[], 0, 0)?;
        Ok(())
    })();
    pg_list_free(drop_list);
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_prepare_drop_indexes_rs(stmt: *const c_void, sess: *mut c_void) {
    // SAFETY: prepares concurrent drop index session inside `SiftFfiFrame`.
    unsafe {
        crate::table::common::tbl_pg_void(ptr::null_mut(), || {
            prepare_drop_indexes_leaf(stmt, sess)
        });
    }
}

pub(crate) fn alter_idx_scan_leaf(stmt: *mut c_void) -> Result<CAlterIdxScan, SiftError> {
    let mut out = CAlterIdxScan {
        tuning: true,
        ..Default::default()
    };
    let cmds = tbl_call(OP_AST, &[stmt], &[], &[1])?.u[0] as usize as *mut c_void;
    let mut opts_list = ptr::null_mut();
    let mut rem_list = ptr::null_mut();
    for i in 0..list_len(cmds) {
        let cmd = list_nth_ptr(cmds, i);
        let ci = tbl_call(OP_AST, &[cmd], &[], &[2])?;
        if ci.u[0] == AT_SET_RELOPTS || ci.u[0] == AT_RESET_RELOPTS {
            opts_list = syscat_ptr(26, &[opts_list, cmd], &[], 0)?;
            for j in 0..list_len(ci.p[0]) {
                let di = tbl_call(OP_AST, &[list_nth_ptr(ci.p[0], j)], &[], &[3])?;
                let mut tl: c_int = 0;
                unsafe {
                    classify_idx_opt_raw(
                        di.p[0].cast(),
                        di.p[1].cast(),
                        di.u[0] != 0,
                        &mut out.tuning,
                        &mut out.rebind,
                        &mut out.sdef,
                        &mut tl,
                    );
                }
                if tl != 0 {
                    out.track_lock = tl;
                }
            }
        } else {
            rem_list = syscat_ptr(26, &[rem_list, cmd], &[], 0)?;
        }
    }
    out.opts_list = opts_list;
    out.rem_list = rem_list;
    out.has_opts = !opts_list.is_null();
    if out.has_opts {
        let rv = tbl_call(OP_AST, &[stmt], &[], &[18])?.u[0] as usize as *mut c_void;
        let oid = syscat(29, &[rv], &[], 0, 0)? as u32;
        out.relid = oid;
        if oid != INVALID_OID {
            let am = syscat(7, &[], &[u64::from(oid)], 0, 0)? as u32;
            out.relam = am;
            out.relkind = syscat(1, &[], &[u64::from(oid)], 0, 0)? as u8;
            out.is_derived = unsafe { sift_am_oid_is_derived(am) };
            out.is_col_am = am == syscat(13, &[], &[], 0, 0)? as u32;
            out.is_scope_am = am == syscat(14, &[], &[], 0, 0)? as u32;
            out.owns = syscat(
                15,
                &[],
                &[u64::from(oid), RELATION_RELATION_ID as u64],
                0,
                0,
            )? != 0;
        }
    }
    Ok(out)
}

pub(crate) fn alter_idx_lock_col_leaf(stmt: *mut c_void, lock: c_int) -> Result<(), SiftError> {
    let rv = tbl_call(OP_AST, &[stmt], &[], &[18])?.u[0] as usize as *mut c_void;
    let alock = tbl_call(OP_AST, &[stmt], &[], &[17])?.u[0] as i64;
    let _ = syscat(31, &[rv], &[], i64::from(lock), alock)?;
    Ok(())
}

pub(crate) fn alter_idx_lock_part_leaf(stmt: *mut c_void) -> Result<u32, SiftError> {
    let rv = tbl_call(OP_AST, &[stmt], &[], &[18])?.u[0] as usize as *mut c_void;
    let oid = syscat(31, &[rv], &[], SHARE_UPDATE_EXCL, SHARE_UPDATE_EXCL)? as u32;
    if oid != INVALID_OID
        && syscat(1, &[], &[u64::from(oid)], 0, 0)? as u8 == RELKIND_PARTITIONED_INDEX
        && unsafe { sift_am_oid_is_derived(syscat(7, &[], &[u64::from(oid)], 0, 0)? as u32) }
    {
        Ok(oid)
    } else {
        Ok(INVALID_OID)
    }
}

pub(crate) fn alter_idx_leaf_step(
    oid: u32,
    before: bool,
    rebind: bool,
    tuning: bool,
) -> Result<(), SiftError> {
    let h = syscat(4, &[], &[u64::from(oid)], 0, 0)? as u32;
    if before {
        let _ = syscat(23, &[], &[u64::from(h)], SHARE_UPDATE_EXCL, 0)?;
        return Ok(());
    }
    let he = syscat(18, &[], &[u64::from(h)], 0, 0)?;
    let ie = syscat(18, &[], &[u64::from(oid)], 0, 0)?;
    let heap = syscat_ptr(36, &[], &[he], 0)?;
    let idx = syscat_ptr(37, &[], &[ie], 0)?;
    let r = (|| -> Result<(), SiftError> {
        let _ = tbl_call(
            OP_DERIVED,
            &[heap, idx],
            &[u64::from(rebind) | (u64::from(tuning) << 1)],
            &[5],
        )?;
        if rebind {
            let _ = tbl_call(OP_DERIVED, &[idx], &[], &[6])?;
        }
        Ok(())
    })();
    let _ = syscat(42, &[idx], &[], 0, 0);
    let _ = syscat(41, &[heap], &[], 0, 0);
    r
}

pub(crate) fn alter_tree_step_leaf(
    oid: u32,
    stmt: *mut c_void,
    cmds: *mut c_void,
    rebind: bool,
    tuning: bool,
    children_out: &mut Vec<u32>,
) -> Result<(), SiftError> {
    let h = syscat(4, &[], &[u64::from(oid)], 0, 0)? as u32;
    if syscat(
        15,
        &[],
        &[u64::from(oid), RELATION_RELATION_ID as u64],
        0,
        0,
    )? == 0
    {
        let _ = tbl_call(
            OP_CHECK_REQ,
            &[],
            &[u64::from(oid), u64::from(RELKIND_INDEX)],
            &[4, 2],
        )?;
    }
    let _ = syscat(23, &[], &[u64::from(h)], SHARE_UPDATE_EXCL, 0)?;
    let idx = syscat_ptr(37, &[], &[u64::from(oid)], SHARE_UPDATE_EXCL)?;
    let r = (|| -> Result<(), SiftError> {
        let part = tbl_call(OP_DERIVED, &[stmt, idx, cmds], &[u64::from(oid)], &[7])?.u[0] != 0;
        if part {
            if rebind {
                let _ = tbl_call(OP_DERIVED, &[idx], &[], &[8])?;
            }
            let ch = syscat_ptr(25, &[], &[u64::from(oid)], 0)?;
            for i in 0..list_len(ch) {
                children_out.push(list_nth_oid(ch, i));
            }
            pg_list_free(ch);
        } else {
            let he = syscat(18, &[], &[u64::from(h)], 0, 0)?;
            let heap = syscat_ptr(36, &[], &[he], 0)?;
            let r2 = tbl_call(
                OP_DERIVED,
                &[heap, idx],
                &[u64::from(rebind) | (u64::from(tuning) << 1)],
                &[5],
            );
            let _ = syscat(41, &[heap], &[], 0, 0);
            r2?;
        }
        Ok(())
    })();
    let _ = syscat(42, &[idx], &[], 0, 0);
    r
}

pub(crate) fn alter_tree_finish_leaf(oid: u32, rebind: bool) -> Result<(), SiftError> {
    if rebind {
        let idx = syscat_ptr(37, &[], &[u64::from(oid)], 0)?;
        let r = tbl_call(OP_DERIVED, &[idx], &[], &[6]);
        let _ = syscat(42, &[idx], &[], 0, 0);
        r?;
    }
    Ok(())
}

pub(crate) fn evtrig_info_leaf(fcinfo: *mut c_void) -> Result<CEvTrigInfo, SiftError> {
    let a = tbl_call(OP_AST, &[fcinfo], &[], &[16])?;
    if a.u[0] == 0 {
        return Ok(CEvTrigInfo::default());
    }
    let stmt = a.p[0];
    let before = unsafe { cstr_str(a.p[1].cast()) } == "ddl_command_start";
    let tag = tbl_q(Q_UTIL_NODE_TAG, stmt, ptr::null(), 0);
    let mut info = CEvTrigInfo {
        valid: true,
        before,
        stmt,
        ..Default::default()
    };
    if tag == AST_DROP {
        info.kind = 1;
        info.concurrent = tbl_call(OP_AST, &[stmt], &[], &[0])?.u[1] != 0;
    } else if tag == AST_ALTER_TABLE && tbl_call(OP_AST, &[stmt], &[], &[5])?.u[0] == 0 {
        info.kind = 2;
    } else if tag == AST_RENAME {
        let o = tbl_call(OP_AST, &[stmt], &[], &[19])?.u[0] as u32;
        if o != INVALID_OID || !before {
            info.kind = 3;
            if before {
                info.rename_oid = o;
                info.rename_owns_col = o != INVALID_OID
                    && syscat(7, &[], &[u64::from(o)], 0, 0)? as u32
                        == syscat(13, &[], &[], 0, 0)? as u32
                    && owns_idx(o)?;
            }
        } else {
            info.kind = 5;
        }
    } else if tag == AST_INDEX {
        let ia = tbl_call(OP_AST, &[stmt], &[], &[20])?;
        let am = ia.u[1] as u32;
        info.kind = 4;
        info.concurrent = (ia.u[0] & 4) != 0;
        info.inh = (ia.u[0] & 8) != 0;
        info.is_derived = unsafe { sift_am_oid_is_derived(am) };
        info.is_col_am = am == syscat(13, &[], &[], 0, 0)? as u32;
    } else {
        info.kind = 5;
    }
    Ok(info)
}

pub(crate) fn ddl_indexes_leaf(tag: *const c_char, out: &mut Vec<u32>) -> Result<(), SiftError> {
    unsafe extern "C" fn push(arg: *mut c_void, oid: u32) {
        unsafe { (&mut *arg.cast::<Vec<u32>>()).push(oid) };
    }
    let _ = tbl_call(
        OP_UTIL_EVTRIG_SPI,
        &[
            tag.cast_mut().cast(),
            push as *mut c_void,
            (out as *mut Vec<u32>).cast(),
        ],
        &[],
        &[],
    )?;
    Ok(())
}

pub(crate) fn oid_action_leaf(
    op: c_int,
    oid: u32,
    flag: bool,
    ptr_arg: *mut c_void,
) -> Result<bool, SiftError> {
    match op {
        1 => {
            let h = syscat(4, &[], &[u64::from(oid)], 0, 0)?;
            let _ = syscat(23, &[], &[h], SHARE_UPDATE_EXCL, 0)?;
            Ok(false)
        }
        2 => {
            if syscat(7, &[], &[u64::from(oid)], 0, 0)? == syscat(13, &[], &[], 0, 0)? {
                let h = syscat(18, &[], &[syscat(4, &[], &[u64::from(oid)], 0, 0)?], 0, 0)?;
                let hr = syscat_ptr(36, &[], &[h], 0)?;
                let r = tbl_call(OP_DERIVED, &[hr], &[u64::from(oid)], &[9]);
                let _ = syscat(41, &[hr], &[], 0, 0);
                r?;
            }
            Ok(false)
        }
        3 => {
            let part = syscat(1, &[], &[u64::from(oid)], 0, 0)? as u8 == RELKIND_PARTITIONED_INDEX;
            if part && !ptr_arg.is_null() {
                if flag {
                    let _ = tbl_call(OP_DERIVED, &[], &[u64::from(oid)], &[10])?;
                } else {
                    let ie = syscat(18, &[], &[u64::from(oid)], 0, 0)?;
                    let ix = syscat_ptr(37, &[], &[ie], 0)?;
                    let r = tbl_call(OP_DERIVED, &[ix], &[], &[8]);
                    let _ = syscat(42, &[ix], &[], 0, 0);
                    r?;
                }
            }
            Ok(part)
        }
        4 => {
            let _ = tbl_call(OP_DERIVED, &[ptr_arg], &[], &[11])?;
            Ok(false)
        }
        _ => Ok(false),
    }
}

fn any_sift_tbl_in_list(lst: *mut c_void) -> Result<bool, SiftError> {
    for i in 0..list_len(lst) {
        if syscat(6, &[], &[u64::from(list_nth_oid(lst, i))], 0, 0)? != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn ours_of_list(lst: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut out = ptr::null_mut();
    for i in 0..list_len(lst) {
        let id = list_nth_oid(lst, i);
        if syscat(6, &[], &[u64::from(id)], 0, 0)? != 0 {
            let r = syscat_ptr(35, &[], &[u64::from(id)], 0)?;
            let ok = unsafe { sift_tbl_is_table(r) };
            let _ = syscat(40, &[r], &[], 0, 0);
            if ok {
                out = syscat_ptr(27, &[out], &[u64::from(id)], 0)?;
            }
        }
    }
    Ok(out)
}

pub(crate) fn brin_check_leaf(parse: *mut c_void) -> Result<CBrinCheckInfo, SiftError> {
    let mut out = CBrinCheckInfo::default();
    if !unsafe { sift_db_has_extension() } {
        return Ok(out);
    }
    let tag = tbl_q(Q_UTIL_NODE_TAG, parse, ptr::null(), 0);
    if tag == AST_INDEX {
        let a = tbl_call(OP_AST, &[parse], &[], &[4])?;
        if a.u[0] != 0 {
            let id = a.u[1] as u32;
            if id != INVALID_OID {
                let mut hit = syscat(6, &[], &[u64::from(id)], 0, 0)? != 0;
                if !hit && a.u[2] != 0 && syscat(5, &[], &[u64::from(id)], 0, 0)? != 0 {
                    let ch = syscat_ptr(24, &[], &[u64::from(id)], 0)?;
                    hit = any_sift_tbl_in_list(ch)?;
                    pg_list_free(ch);
                }
                if hit && syscat(30, &[a.p[0]], &[], SHARE_UPDATE_EXCL, 0)? as u32 != INVALID_OID {
                    out.violation = 1;
                    out.relname = a.p[1].cast();
                }
            }
        }
    } else if tag == AST_ALTER_TABLE {
        let info = tbl_call(OP_AST, &[parse], &[], &[5])?;
        if info.u[0] != 0 {
            for i in 0..list_len(info.p[2]) {
                let ci = tbl_call(OP_AST, &[list_nth_ptr(info.p[2], i)], &[], &[2])?;
                if ci.u[0] == AT_SET_AM && ci.u[1] != 0 {
                    let locked = syscat(30, &[info.p[0]], &[], ACCESS_EXCL, 0)? as u32;
                    if locked != INVALID_OID {
                        let r = syscat_ptr(35, &[], &[u64::from(locked)], 0)?;
                        let brin = has_brin_idx(r);
                        let _ = syscat(40, &[r], &[], 0, 0);
                        if brin? {
                            out.violation = 2;
                            out.relname = info.p[1].cast();
                        }
                    }
                    break;
                }
            }
        }
    }
    Ok(out)
}

pub(crate) fn check_alter_deps_leaf(
    parse: *mut c_void,
    _named: u32,
    lock: c_int,
) -> Result<(), SiftError> {
    if tbl_q(Q_UTIL_NODE_TAG, parse, ptr::null(), 0) != AST_ALTER_TABLE {
        return Ok(());
    }
    let info = tbl_call(OP_AST, &[parse], &[], &[5])?;
    let (mut cols, mut dnn, mut dc) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..list_len(info.p[2]) {
        let ci = tbl_call(OP_AST, &[list_nth_ptr(info.p[2], i)], &[], &[2])?;
        match ci.u[0] {
            AT_ALTER_COL_TYPE => cols.push(ci.p[1]),
            AT_DROP_NOT_NULL => dnn.push(ci.p[1]),
            AT_DROP_CONSTRAINT => dc.push(ci.p[1]),
            _ => {}
        }
    }
    if cols.is_empty() && dnn.is_empty() && dc.is_empty() {
        return Ok(());
    }
    let locked = syscat(30, &[info.p[0]], &[], i64::from(lock), 0)? as u32;
    if locked == INVALID_OID {
        return Ok(());
    }
    let mut tbls = Vec::new();
    if info.u[1] != 0 {
        let ch = syscat_ptr(24, &[], &[u64::from(locked)], i64::from(lock))?;
        for i in 0..list_len(ch) {
            tbls.push(list_nth_oid(ch, i));
        }
        pg_list_free(ch);
    } else {
        tbls.push(locked);
    }
    for h in tbls {
        for &col in &cols {
            let _ = tbl_call(OP_DERIVED, &[col], &[u64::from(h)], &[13])?;
        }
        for &col in &dnn {
            let att = syscat(16, &[col], &[u64::from(h)], 0, 0)? as i16;
            if att > 0 {
                let mut eb = SiftErrBuf::zeroed();
                let st = unsafe { sift_f2s3_jrnl_check_drop_nn_try(h, att, &mut eb) };
                if !st.is_ok() {
                    return Err(SiftError::from_err_buf(st, &eb));
                }
            }
        }
        for &cn in &dc {
            if !cn.is_null() {
                let att =
                    tbl_call(OP_UTIL_CONSTRAINT_ATT, &[cn], &[u64::from(h)], &[])?.u[0] as i16;
                if att > 0 {
                    let mut eb = SiftErrBuf::zeroed();
                    let st = unsafe { sift_f2s3_jrnl_check_drop_nn_try(h, att, &mut eb) };
                    if !st.is_ok() {
                        return Err(SiftError::from_err_buf(st, &eb));
                    }
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn run_prepare_leaf(parse: *mut c_void) -> Result<CUtilityPreInfo, SiftError> {
    let mut out = CUtilityPreInfo::default();
    let tag = tbl_q(Q_UTIL_NODE_TAG, parse, ptr::null(), 0);
    let (mut lock, mut rv, mut rv_inh, mut has_inh_cmds) =
        (ACCESS_EXCL, ptr::null_mut(), false, false);
    if tag == AST_ALTER_TABLE {
        let info = tbl_call(OP_AST, &[parse], &[], &[5])?;
        if info.u[0] != 0 {
            lock = info.i[0];
            rv = info.p[0];
            rv_inh = info.u[1] != 0;
            for i in 0..list_len(info.p[2]) {
                let sub = tbl_call(OP_AST, &[list_nth_ptr(info.p[2], i)], &[], &[2])?.u[0];
                if matches!(
                    sub,
                    AT_ADD_COL
                        | AT_DROP_COL
                        | AT_ALTER_COL_TYPE
                        | AT_DROP_NOT_NULL
                        | AT_DROP_CONSTRAINT
                ) {
                    has_inh_cmds = true;
                    break;
                }
            }
        }
    } else if tag == AST_ALTER_SCHEMA {
        let info = tbl_call(OP_AST, &[parse], &[], &[6])?;
        if info.u[0] != 0 {
            rv = info.p[0];
            rv_inh = info.u[1] != 0;
        }
    }
    let mut relid = if !rv.is_null() {
        syscat(29, &[rv], &[], 0, 0)? as u32
    } else {
        INVALID_OID
    };
    out.named = relid;
    let mut relids = ptr::null_mut();
    if relid != INVALID_OID {
        let mut did_inh = false;
        if rv_inh && has_inh_cmds && syscat(5, &[], &[u64::from(relid)], 0, 0)? != 0 {
            let ch = syscat_ptr(24, &[], &[u64::from(relid)], 0)?;
            let any = any_sift_tbl_in_list(ch)?;
            pg_list_free(ch);
            if any {
                did_inh = true;
                relid = syscat(30, &[rv], &[], lock, 0)? as u32;
                out.named = relid;
                if relid != INVALID_OID {
                    let locked_ch = syscat_ptr(24, &[], &[u64::from(relid)], lock)?;
                    relids = ours_of_list(locked_ch)?;
                    pg_list_free(locked_ch);
                }
            }
        }
        if !did_inh && syscat(6, &[], &[u64::from(relid)], 0, 0)? != 0 {
            relid = syscat(30, &[rv], &[], lock, 0)? as u32;
            out.named = relid;
            if relid != INVALID_OID {
                let r = syscat_ptr(35, &[], &[u64::from(relid)], 0)?;
                let ok = unsafe { sift_tbl_is_table(r) };
                let _ = syscat(40, &[r], &[], 0, 0);
                if ok {
                    relids = syscat_ptr(27, &[relids], &[u64::from(relid)], 0)?;
                }
            }
        }
    }
    let mut formats = ptr::null_mut();
    for i in 0..list_len(relids) {
        let id = list_nth_oid(relids, i);
        let r = syscat_ptr(35, &[], &[u64::from(id)], 0)?;
        let ops = syscat_ptr(22, &[r], &[], 0)?;
        let _ = syscat(40, &[r], &[], 0, 0);
        formats = syscat_ptr(26, &[formats, ops], &[], 0)?;
    }
    out.lock = lock as c_int;
    out.relids = relids;
    out.formats = formats;
    if tag == AST_REINDEX {
        let ra = tbl_call(OP_AST, &[parse], &[], &[7])?;
        let mut conc = false;
        for i in 0..list_len(ra.p[0]) {
            let de = list_nth_ptr(ra.p[0], i);
            let nm = tbl_call(OP_AST, &[de], &[], &[15])?.u[0] as usize as *const c_char;
            if unsafe { cstr_str(nm) } == "concurrently" {
                conc = tbl_call(OP_AST, &[de], &[], &[13])?.u[0] != 0;
            }
        }
        out.reindex = true;
        let _ = conc;
    } else if tag == AST_DROP {
        let da = tbl_call(OP_AST, &[parse], &[], &[8])?;
        out.is_concurrent_drop_index = da.u[0] != 0;
        out.is_nonconcurrent_drop = da.u[1] != 0;
        out.drop_ptr = parse;
    } else if tag == AST_VACUUM {
        let opts = tbl_call(OP_AST, &[parse], &[], &[9])?.u[0] as usize as *mut c_void;
        for i in 0..list_len(opts) {
            let de = list_nth_ptr(opts, i);
            let nm = tbl_call(OP_AST, &[de], &[], &[15])?.u[0] as usize as *const c_char;
            match unsafe { cstr_str(nm) } {
                "full" => out.is_vacuum_full = tbl_call(OP_AST, &[de], &[], &[13])?.u[0] != 0,
                "parallel" => {
                    out.vacuum_parallel = tbl_call(OP_AST, &[de], &[], &[14])?.u[0] as c_int
                }
                _ => {}
            }
        }
    } else if tag == AST_DISCARD {
        out.is_discard_all = tbl_call(OP_AST, &[parse], &[], &[10])?.u[0] != 0;
    }
    Ok(out)
}
