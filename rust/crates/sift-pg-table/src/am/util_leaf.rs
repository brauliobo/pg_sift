//! Rust orchestration for ProcessUtility, EventTrigger, DDL, Reindex, Rebind,
//! and Concurrent Validation helpers (replacing `src/host_pg/table_util_pg.c`).

use crate::host::sift_derived_restore_bases;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;

use crate::am::utility_ddl::{CAlterIdxScan, CEvTrigInfo};
use crate::am::utility_pg::{CBrinCheckInfo, CUtilityPreInfo};
use crate::common::{INVALID_OID, cstr_str};
use crate::f2::cache_util::classify_idx_opt_raw;
use crate::f2::leaf::{
    Q_UTIL_LIST_LEN, Q_UTIL_LIST_NTH_OID, Q_UTIL_LIST_NTH_PTR, Q_UTIL_NODE_TAG, list_free,
    sift_am_oid_is_derived, sift_db_has_extension, sift_maint_here_available, sift_tbl_is_table,
    tbl_q, tbl_q_ptr,
};
use crate::host::sift_f2s3_jrnl_check_drop_nn_try;
use crate::host::{sift_r3_f2_validate_concurrent, sift_r3_f2_validation_capture};

use sift_pg_base::abi::consts::RELKIND_INDEX;
const RELKIND_PARTITIONED_INDEX: u8 = b'I';
const SHARE_UPDATE_EXCL: i64 = 4;
#[allow(unused_imports)]
use sift_pg_base::abi::consts_shared::ACCESS_SHARE;
const ACCESS_EXCL: i64 = 8;
use sift_pg_base::abi::consts::RELATION_RELATION_ID;
const NAMESPACE_RELATION_ID: u64 = 2615;
const BRIN_AM_OID: u32 = 3580;

const AST_ALTER_TABLE: u64 = 1;
const AST_ALTER_SCHEMA: u64 = 2;
const AST_DISCARD: u64 = 4;
const AST_DROP: u64 = 5;
const AST_INDEX: u64 = 6;
const AST_REINDEX: u64 = 7;
const AST_TRUNCATE: u64 = 8;
const AST_VACUUM: u64 = 9;
const AST_CLUSTER_OR_REPACK: u64 = 10;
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
    if crate::f2::pg::owner_check(oid, RELATION_RELATION_ID, 0)? {
        return Ok(true);
    }
    let nsp = u64::from(crate::f2::pg::rel_namespace(oid)?);
    Ok(crate::f2::pg::owner_check(
        nsp as u32,
        NAMESPACE_RELATION_ID as u32,
        0,
    )?)
}

pub fn has_brin_idx(rel: *mut sift_abi::HostRel) -> Result<bool, SiftError> {
    let ix = crate::f2::pg::index_list(rel)?;
    let n = list_len(ix);
    let mut found = false;
    for i in 0..n {
        let id = list_nth_oid(ix, i);
        if crate::f2::pg::rel_am(id)? == BRIN_AM_OID {
            found = true;
            break;
        }
    }
    pg_list_free(ix);
    Ok(found)
}

pub fn make_inh_alter(parse: *mut c_void) -> Result<*mut c_void, SiftError> {
    if parse.is_null() || tbl_q(Q_UTIL_NODE_TAG, parse, ptr::null(), 0) != AST_ALTER_TABLE {
        return Ok(ptr::null_mut());
    }
    let cmds = crate::f2::ast::alter_commands(parse)? as usize as *mut c_void;
    let mut out = ptr::null_mut();
    for i in 0..list_len(cmds) {
        let c = list_nth_ptr(cmds, i);
        let sub = crate::f2::ast::alter_command(c)?.kind;
        if matches!(
            sub,
            AT_ADD_COL | AT_DROP_COL | AT_ALTER_COL_TYPE | AT_DROP_NOT_NULL | AT_DROP_CONSTRAINT
        ) {
            out = crate::f2::pg::append(out, c)?;
        }
    }
    if out.is_null() {
        return Ok(ptr::null_mut());
    }
    Ok(crate::f2::pg::copy_alter(parse, out)?)
}

fn with_try_heap_index(
    oid: u32,
    idx_lock: i64,
    f: impl FnOnce(*mut c_void, *mut c_void) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let h = crate::f2::pg::try_index_relation(oid)?;
    if h == INVALID_OID {
        return Ok(());
    }
    let heap = crate::f2::pg::try_open_table(h, ACCESS_SHARE as i32)?;
    if heap.is_null() {
        return Ok(());
    }
    let res = (|| -> Result<(), SiftError> {
        let ix = crate::f2::pg::try_open_index(oid, idx_lock as i32)?;
        if !ix.is_null() {
            let r2 = f(heap.cast(), ix.cast());
            let _ = crate::f2::pg::close_index(ix.cast(), idx_lock as i32);
            r2?;
        }
        Ok(())
    })();
    let _ = crate::f2::pg::close_table(heap.cast(), ACCESS_SHARE as i32);
    res
}

/// Replaces `sift_pg_util_wake_built_index_try`.
pub fn wake_built_index_leaf(oid: u32) -> Result<(), SiftError> {
    let am = crate::f2::pg::table_am(oid)?;
    let col_am = crate::f2::pg::col_am()?;
    let eligible =
        (am == col_am || unsafe { sift_am_oid_is_derived(am) }) && sift_maint_here_available();
    if !eligible {
        return Ok(());
    }
    let rk = crate::f2::pg::rel_kind(oid)?;
    if rk == RELKIND_PARTITIONED_INDEX {
        let ch = crate::f2::pg::inheritors(oid, 0)?;
        let n = list_len(ch);
        let mut kids = Vec::with_capacity(n as usize);
        for i in 0..n {
            kids.push(list_nth_oid(ch, i));
        }
        pg_list_free(ch);
        for c in kids {
            if crate::f2::pg::rel_kind(c)? == RELKIND_INDEX as u8 {
                wake_built_index_leaf(c)?;
            }
        }
        return Ok(());
    }
    with_try_heap_index(oid, ACCESS_SHARE, |_, ix| {
        if am == col_am {
            crate::f2::pg::request_base(ix.cast()).map(|_| ())
        } else if crate::f2::pg::wants_restart(ix.cast())? {
            crate::f2::pg::request_refresh(ix.cast()).map(|_| ())
        } else {
            Ok(())
        }
    })
}

pub fn reindex_xid_ready_leaf(oid: u32, xid: u32) -> Result<bool, SiftError> {
    Ok(crate::f2::pg::reindex_ready(oid, xid)?)
}

pub fn refresh_deferred_one_leaf(oid: u32) -> Result<(), SiftError> {
    with_try_heap_index(oid, SHARE_UPDATE_EXCL, |heap, ix| {
        crate::f2::pg::refresh_index(ix.cast(), heap.cast()).map(|_| ())
    })
}

pub fn rebind_read_leaf(
    cb: unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const u8),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    crate::f2::pg::read_policies(
        c"tier_policies".as_ptr().cast_mut().cast(),
        cb as *mut c_void,
        arg,
    )?;
    Ok(())
}

pub fn rebind_one_leaf(relid: u32, table: u32, nsp: u32, name: *const u8) -> Result<(), SiftError> {
    if crate::f2::pg::relation_exists(relid)? {
        return Ok(());
    }
    let found = crate::f2::pg::relname_oid(name.cast_mut().cast(), nsp)?;
    if found != INVALID_OID
        && crate::f2::pg::rel_kind(found)? == RELKIND_INDEX as u8
        && crate::f2::pg::try_index_relation(found)? == table
    {
        crate::f2::pg::rebind_policy(c"tier_policies".as_ptr().cast_mut().cast(), relid, found)?;
    }
    Ok(())
}

pub fn val_alloc_leaf(scan: *mut c_void) -> Result<*mut c_void, SiftError> {
    let a = crate::f2::pg::validation_build()?;
    let b = a.build;
    let cx = a.context;
    if !scan.is_null() {
        let mut snap = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let st = unsafe { sift_r3_f2_validation_capture(scan, cx, &mut snap, &mut eb) };
        if !st.is_ok() {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        crate::f2::tuple_ops::set_snapshot(b, snap.cast())?;
    }
    Ok(b)
}

pub fn val_arm_leaf(heap: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    crate::f2::pg::validation_begin(heap)?;
    Ok(())
}

pub fn val_run_scan_leaf(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut c_void,
    snapshot: *mut c_void,
    state: *mut c_void,
    handle: *mut c_void,
) -> Result<(), SiftError> {
    let pre = crate::f2::pg::validation_end(heap, handle)?;
    let snap = pre;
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
    crate::f2::tuple_ops::delete_build(handle)?;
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
        crate::common::tbl_pg_void(ptr::null_mut(), || {
            let h = crate::f2::pg::try_open_table(heap_oid, SHARE_UPDATE_EXCL as i32)?;
            if !h.is_null() {
                let b = crate::f2::pg::try_open_index(idx_oid, SHARE_UPDATE_EXCL as i32)?;
                if !b.is_null() {
                    sift_derived_restore_bases(h.cast(), b.cast(), changed);
                    let _ = crate::f2::pg::close_index(b.cast(), 0);
                }
                let _ = crate::f2::pg::close_table(h.cast(), 0);
            }
            Ok(())
        });
    }
}

pub fn prepare_drop_indexes_leaf(stmt: *const c_void, sess: *mut c_void) -> Result<(), SiftError> {
    let info = crate::f2::ast::drop_index(stmt.cast_mut())?;
    if info.eligible == 0 {
        return Ok(());
    }
    let concurrent = info.concurrent != 0;
    let objects = info.objects;
    let lock = if concurrent {
        SHARE_UPDATE_EXCL
    } else {
        ACCESS_EXCL
    };
    let col_am = crate::f2::pg::col_am()?;
    let mut drop_oids: Vec<u32> = Vec::new();
    for i in 0..list_len(objects) {
        let rv = crate::f2::pg::make_range(list_nth_ptr(objects, i))?;
        let oid = crate::f2::pg::range_oid(rv)?;
        if oid == INVALID_OID {
            continue;
        }
        let am = crate::f2::pg::table_am(oid)?;
        if am == INVALID_OID
            || (am != col_am && !unsafe { sift_am_oid_is_derived(am) })
            || !owns_idx(oid)?
            || (concurrent && crate::f2::pg::rel_kind(oid)? != RELKIND_INDEX as u8)
        {
            continue;
        }
        let loid = crate::f2::pg::lock_index_heap(rv, lock as i32, lock as i32)?;
        if loid != INVALID_OID {
            let inh = crate::f2::pg::inheritors(loid, 0)?;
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
        if crate::f2::pg::rel_kind(oid)? == RELKIND_INDEX as u8
            && crate::f2::pg::table_am(oid)? == col_am
        {
            let h = crate::f2::pg::try_index_relation(oid)?;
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
        drop_list = crate::f2::pg::append_oid(drop_list, oid)?;
    }
    let res: Result<(), SiftError> = (|| {
        for &h in &heaps {
            let hr = crate::f2::pg::try_open_table(h, lock as i32)?;
            if !hr.is_null() {
                let ch = crate::f2::pg::drop_bases(hr.cast(), drop_list, concurrent)?;
                if !ch.is_null() && !sess.is_null() {
                    crate::f2::pg::drop_session(hr.cast(), sess, ch, drop_oids[0])?;
                }
                let _ = crate::f2::pg::close_table(hr.cast(), 0);
            }
        }
        crate::f2::pg::command_increment()?;
        Ok(())
    })();
    pg_list_free(drop_list);
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_prepare_drop_indexes_rs(stmt: *const c_void, sess: *mut c_void) {
    // SAFETY: prepares concurrent drop index session inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || prepare_drop_indexes_leaf(stmt, sess));
    }
}

pub fn alter_idx_scan_leaf(stmt: *mut c_void) -> Result<CAlterIdxScan, SiftError> {
    let mut out = CAlterIdxScan {
        tuning: true,
        ..Default::default()
    };
    let cmds = crate::f2::ast::alter_commands(stmt)? as usize as *mut c_void;
    let mut opts_list = ptr::null_mut();
    let mut rem_list = ptr::null_mut();
    for i in 0..list_len(cmds) {
        let cmd = list_nth_ptr(cmds, i);
        let ci = crate::f2::ast::alter_command(cmd)?;
        if ci.kind == AT_SET_RELOPTS || ci.kind == AT_RESET_RELOPTS {
            opts_list = crate::f2::pg::append(opts_list, cmd)?;
            for j in 0..list_len(ci.definition) {
                let di = crate::f2::pg::maintenance_option(list_nth_ptr(ci.definition, j))?;
                let mut tl: c_int = 0;
                unsafe {
                    classify_idx_opt_raw(
                        di.name.cast(),
                        di.value.cast(),
                        di.ok,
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
            rem_list = crate::f2::pg::append(rem_list, cmd)?;
        }
    }
    out.opts_list = opts_list;
    out.rem_list = rem_list;
    out.has_opts = !opts_list.is_null();
    if out.has_opts {
        let rv = crate::f2::ast::alter_relation(stmt)? as usize as *mut c_void;
        let oid = crate::f2::pg::range_oid(rv)?;
        out.relid = oid;
        if oid != INVALID_OID {
            let am = crate::f2::pg::table_am(oid)?;
            out.relam = am;
            out.relkind = crate::f2::pg::rel_kind(oid)?;
            out.is_derived = unsafe { sift_am_oid_is_derived(am) };
            out.is_col_am = am == crate::f2::pg::col_am()?;
            out.is_scope_am = am == crate::f2::pg::scope_am()?;
            out.owns = crate::f2::pg::owner_check(oid, RELATION_RELATION_ID, 0)?;
        }
    }
    Ok(out)
}

pub fn alter_idx_lock_col_leaf(stmt: *mut c_void, lock: c_int) -> Result<(), SiftError> {
    let rv = crate::f2::ast::alter_relation(stmt)? as usize as *mut c_void;
    let alock = crate::f2::pg::alter_lock(stmt)? as i64;
    let _ = u64::from(crate::f2::pg::lock_index_heap(rv, lock, alock as i32)?);
    Ok(())
}

pub fn alter_idx_lock_part_leaf(stmt: *mut c_void) -> Result<u32, SiftError> {
    let rv = crate::f2::ast::alter_relation(stmt)? as usize as *mut c_void;
    let oid =
        crate::f2::pg::lock_index_heap(rv, SHARE_UPDATE_EXCL as i32, SHARE_UPDATE_EXCL as i32)?;
    if oid != INVALID_OID
        && crate::f2::pg::rel_kind(oid)? == RELKIND_PARTITIONED_INDEX
        && unsafe { sift_am_oid_is_derived(crate::f2::pg::table_am(oid)?) }
    {
        Ok(oid)
    } else {
        Ok(INVALID_OID)
    }
}

pub fn alter_idx_leaf_step(
    oid: u32,
    before: bool,
    rebind: bool,
    tuning: bool,
) -> Result<(), SiftError> {
    let h = crate::f2::pg::index_relation(oid)?;
    if before {
        crate::f2::pg::lock_relation(h, SHARE_UPDATE_EXCL as i32)?;
        return Ok(());
    }
    let he = u64::from(crate::f2::pg::require_relation(h)?);
    let ie = u64::from(crate::f2::pg::require_relation(oid)?);
    let heap = crate::f2::pg::open_table(he as u32, 0)?;
    let idx = crate::f2::pg::open_index(ie as u32, 0)?;
    let r = (|| -> Result<(), SiftError> {
        let _ = crate::f2::pg::alter_options(
            heap.cast(),
            idx.cast(),
            u64::from(rebind) | (u64::from(tuning) << 1),
        )?;
        if rebind {
            crate::f2::pg::localize_base(idx.cast())?;
        }
        Ok(())
    })();
    let _ = crate::f2::pg::close_index(idx.cast(), 0);
    let _ = crate::f2::pg::close_table(heap.cast(), 0);
    r
}

pub fn alter_tree_step_leaf(
    oid: u32,
    stmt: *mut c_void,
    cmds: *mut c_void,
    rebind: bool,
    tuning: bool,
    children_out: &mut Vec<u32>,
) -> Result<(), SiftError> {
    let h = crate::f2::pg::index_relation(oid)?;
    if !crate::f2::pg::owner_check(oid, RELATION_RELATION_ID, 0)? {
        let _ = crate::f2::pg::acl_error(core::ptr::null_mut(), oid, RELKIND_INDEX as i8, 2)?;
    }
    crate::f2::pg::lock_relation(h, SHARE_UPDATE_EXCL as i32)?;
    let idx = crate::f2::pg::open_index(oid, SHARE_UPDATE_EXCL as i32)?;
    let r = (|| -> Result<(), SiftError> {
        let part = crate::f2::pg::set_options(stmt, idx.cast(), cmds, oid)?;
        if part {
            if rebind {
                crate::f2::pg::sync_parent(idx.cast())?;
            }
            let ch = crate::f2::pg::children(oid, 0)?;
            for i in 0..list_len(ch) {
                children_out.push(list_nth_oid(ch, i));
            }
            pg_list_free(ch);
        } else {
            let he = u64::from(crate::f2::pg::require_relation(h)?);
            let heap = crate::f2::pg::open_table(he as u32, 0)?;
            let r2 = crate::f2::pg::alter_options(
                heap.cast(),
                idx.cast(),
                u64::from(rebind) | (u64::from(tuning) << 1),
            );
            let _ = crate::f2::pg::close_table(heap.cast(), 0);
            r2?;
        }
        Ok(())
    })();
    let _ = crate::f2::pg::close_index(idx.cast(), 0);
    r
}

pub fn alter_tree_finish_leaf(oid: u32, rebind: bool) -> Result<(), SiftError> {
    if rebind {
        let idx = crate::f2::pg::open_index(oid, 0)?;
        let r = crate::f2::pg::localize_base(idx.cast());
        let _ = crate::f2::pg::close_index(idx.cast(), 0);
        r?;
    }
    Ok(())
}

pub fn evtrig_info_leaf(fcinfo: *mut sift_abi::HostCallInfo) -> Result<CEvTrigInfo, SiftError> {
    let a = crate::f2::pg::event_trigger(fcinfo.cast())?;
    if !a.ok {
        return Ok(crate::am::utility_ddl::CEvTrigInfo::default());
    }
    let stmt = a.tree;
    let before = unsafe { cstr_str(a.event.cast()) } == "ddl_command_start";
    let tag = tbl_q(Q_UTIL_NODE_TAG, stmt, ptr::null(), 0);
    let mut info = CEvTrigInfo {
        valid: true,
        before,
        stmt,
        ..Default::default()
    };
    if tag == AST_DROP {
        info.kind = 1;
        info.concurrent = crate::f2::ast::drop_index(stmt)?.concurrent != 0;
    } else if tag == AST_ALTER_TABLE && crate::f2::ast::alter_stmt(stmt)?.is_table == 0 {
        info.kind = 2;
    } else if tag == AST_RENAME {
        let o = crate::f2::ast::rename_index(stmt)? as u32;
        if o != INVALID_OID || !before {
            info.kind = 3;
            if before {
                info.rename_oid = o;
                info.rename_owns_col = o != INVALID_OID
                    && crate::f2::pg::table_am(o)? == crate::f2::pg::col_am()?
                    && owns_idx(o)?;
            }
        } else {
            info.kind = 5;
        }
    } else if tag == AST_INDEX {
        let ia = crate::f2::ast::index_flags(stmt)?;
        let am = ia.am as u32;
        info.kind = 4;
        info.concurrent = (ia.flags & 4) != 0;
        info.inh = (ia.flags & 8) != 0;
        info.is_derived = unsafe { sift_am_oid_is_derived(am) };
        info.is_col_am = am == crate::f2::pg::col_am()?;
    } else {
        info.kind = 5;
    }
    Ok(info)
}

pub fn ddl_indexes_leaf(tag: *const c_char, out: &mut Vec<u32>) -> Result<(), SiftError> {
    unsafe extern "C" fn push(arg: *mut c_void, oid: u32) {
        unsafe { (&mut *arg.cast::<Vec<u32>>()).push(oid) };
    }
    crate::f2::pg::collect_addresses(
        tag.cast_mut().cast(),
        push as *mut c_void,
        (out as *mut Vec<u32>).cast(),
    )?;
    Ok(())
}

pub fn oid_action_leaf(
    op: c_int,
    oid: u32,
    flag: bool,
    ptr_arg: *mut c_void,
) -> Result<bool, SiftError> {
    match op {
        1 => {
            let h = u64::from(crate::f2::pg::index_relation(oid)?);
            crate::f2::pg::lock_relation(h as u32, SHARE_UPDATE_EXCL as i32)?;
            Ok(false)
        }
        2 => {
            if u64::from(crate::f2::pg::table_am(oid)?) == u64::from(crate::f2::pg::col_am()?) {
                let h = u64::from(crate::f2::pg::require_relation(
                    (crate::f2::pg::index_relation(oid).map(|value| value as u64)?) as u32,
                )?);
                let hr = crate::f2::pg::open_table(h as u32, 0)?;
                let r = crate::f2::pg::renamed_base(hr.cast(), oid);
                let _ = crate::f2::pg::close_table(hr.cast(), 0);
                r?;
            }
            Ok(false)
        }
        3 => {
            let part = crate::f2::pg::rel_kind(oid)? == RELKIND_PARTITIONED_INDEX;
            if part && !ptr_arg.is_null() {
                if flag {
                    crate::f2::pg::sync_partitions(oid)?;
                } else {
                    let ie = u64::from(crate::f2::pg::require_relation(oid)?);
                    let ix = crate::f2::pg::open_index(ie as u32, 0)?;
                    let r = crate::f2::pg::sync_parent(ix.cast());
                    let _ = crate::f2::pg::close_index(ix.cast(), 0);
                    r?;
                }
            }
            Ok(part)
        }
        4 => {
            crate::f2::pg::partition_ddl(ptr_arg)?;
            Ok(false)
        }
        _ => Ok(false),
    }
}

fn any_sift_tbl_in_list(lst: *mut c_void) -> Result<bool, SiftError> {
    for i in 0..list_len(lst) {
        if crate::f2::pg::is_sift_table(list_nth_oid(lst, i))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn ours_of_list(lst: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut out = ptr::null_mut();
    for i in 0..list_len(lst) {
        let id = list_nth_oid(lst, i);
        if crate::f2::pg::is_sift_table(id)? {
            let r = crate::f2::pg::open_relation(id, 0)?;
            let ok = unsafe { sift_tbl_is_table(r.cast()) };
            let _ = crate::f2::pg::close_relation(r.cast(), 0);
            if ok {
                out = crate::f2::pg::append_oid(out, id)?;
            }
        }
    }
    Ok(out)
}

pub fn brin_check_leaf(parse: *mut c_void) -> Result<CBrinCheckInfo, SiftError> {
    let mut out = crate::am::utility_pg::CBrinCheckInfo::default();
    if !unsafe { sift_db_has_extension() } {
        return Ok(out);
    }
    let tag = tbl_q(Q_UTIL_NODE_TAG, parse, ptr::null(), 0);
    if tag == AST_INDEX {
        let a = crate::f2::ast::index_stmt(parse)?;
        if a.brin != 0 {
            let id = a.oid as u32;
            if id != INVALID_OID {
                let mut hit = crate::f2::pg::is_sift_table(id)?;
                if !hit && a.inherit != 0 && crate::f2::pg::has_subclass(id)? {
                    let ch = crate::f2::pg::inheritors(id, 0)?;
                    hit = any_sift_tbl_in_list(ch)?;
                    pg_list_free(ch);
                }
                if hit
                    && crate::f2::pg::owned_relation(a.relation, SHARE_UPDATE_EXCL as i32)?
                        != INVALID_OID
                {
                    out.violation = 1;
                    out.relname = a.name.cast();
                }
            }
        }
    } else if tag == AST_ALTER_TABLE {
        let info = crate::f2::ast::alter_stmt(parse)?;
        if info.is_table != 0 {
            for i in 0..list_len(info.commands) {
                let ci = crate::f2::ast::alter_command(list_nth_ptr(info.commands, i))?;
                if ci.kind == AT_SET_AM && ci.is_sift != 0 {
                    let locked = crate::f2::pg::owned_relation(info.relation, ACCESS_EXCL as i32)?;
                    if locked != INVALID_OID {
                        let r = crate::f2::pg::open_relation(locked, 0)?;
                        let brin = has_brin_idx(r.cast());
                        let _ = crate::f2::pg::close_relation(r.cast(), 0);
                        if brin? {
                            out.violation = 2;
                            out.relname = info.name.cast();
                        }
                    }
                    break;
                }
            }
        }
    }
    Ok(out)
}

pub fn check_alter_deps_leaf(
    parse: *mut c_void,
    _named: u32,
    lock: c_int,
) -> Result<(), SiftError> {
    if tbl_q(Q_UTIL_NODE_TAG, parse, ptr::null(), 0) != AST_ALTER_TABLE {
        return Ok(());
    }
    let info = crate::f2::ast::alter_stmt(parse)?;
    let (mut cols, mut dnn, mut dc) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..list_len(info.commands) {
        let ci = crate::f2::ast::alter_command(list_nth_ptr(info.commands, i))?;
        match ci.kind {
            AT_ALTER_COL_TYPE => cols.push(ci.name),
            AT_DROP_NOT_NULL => dnn.push(ci.name),
            AT_DROP_CONSTRAINT => dc.push(ci.name),
            _ => {}
        }
    }
    if cols.is_empty() && dnn.is_empty() && dc.is_empty() {
        return Ok(());
    }
    let locked = crate::f2::pg::owned_relation(info.relation, lock)?;
    if locked == INVALID_OID {
        return Ok(());
    }
    let mut tbls = Vec::new();
    if info.inherit != 0 {
        let ch = crate::f2::pg::inheritors(locked, lock)?;
        for i in 0..list_len(ch) {
            tbls.push(list_nth_oid(ch, i));
        }
        pg_list_free(ch);
    } else {
        tbls.push(locked);
    }
    for h in tbls {
        for &col in &cols {
            crate::f2::pg::check_lookup_type(col, h)?;
        }
        for &col in &dnn {
            let att = crate::f2::pg::attnum(col, h)?;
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
                let att = crate::f2::pg::constraint_attr(cn, h)?;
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

pub fn run_prepare_leaf(parse: *mut c_void) -> Result<CUtilityPreInfo, SiftError> {
    let mut out = crate::am::utility_pg::CUtilityPreInfo::default();
    let tag = tbl_q(Q_UTIL_NODE_TAG, parse, ptr::null(), 0);
    let (mut lock, mut rv, mut rv_inh, mut has_inh_cmds) =
        (ACCESS_EXCL, ptr::null_mut(), false, false);
    if tag == AST_ALTER_TABLE {
        let info = crate::f2::ast::alter_stmt(parse)?;
        if info.is_table != 0 {
            lock = info.lock;
            rv = info.relation;
            rv_inh = info.inherit != 0;
            for i in 0..list_len(info.commands) {
                let sub = crate::f2::ast::alter_command(list_nth_ptr(info.commands, i))?.kind;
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
        let info = crate::f2::ast::schema_stmt(parse)?;
        if info.is_table != 0 {
            rv = info.relation;
            rv_inh = info.inherit != 0;
        }
    }
    let mut relid = if !rv.is_null() {
        crate::f2::pg::range_oid(rv)?
    } else {
        INVALID_OID
    };
    out.named = relid;
    let mut relids = ptr::null_mut();
    if relid != INVALID_OID {
        let mut did_inh = false;
        if rv_inh && has_inh_cmds && crate::f2::pg::has_subclass(relid)? {
            let ch = crate::f2::pg::inheritors(relid, 0)?;
            let any = any_sift_tbl_in_list(ch)?;
            pg_list_free(ch);
            if any {
                did_inh = true;
                relid = crate::f2::pg::owned_relation(rv, lock as i32)?;
                out.named = relid;
                if relid != INVALID_OID {
                    let locked_ch = crate::f2::pg::inheritors(relid, lock as i32)?;
                    relids = ours_of_list(locked_ch)?;
                    pg_list_free(locked_ch);
                }
            }
        }
        if !did_inh && crate::f2::pg::is_sift_table(relid)? {
            relid = crate::f2::pg::owned_relation(rv, lock as i32)?;
            out.named = relid;
            if relid != INVALID_OID {
                let r = crate::f2::pg::open_relation(relid, 0)?;
                let ok = unsafe { sift_tbl_is_table(r.cast()) };
                let _ = crate::f2::pg::close_relation(r.cast(), 0);
                if ok {
                    relids = crate::f2::pg::append_oid(relids, relid)?;
                }
            }
        }
    }
    let mut formats = ptr::null_mut();
    for i in 0..list_len(relids) {
        let id = list_nth_oid(relids, i);
        let r = crate::f2::pg::open_relation(id, 0)?;
        let ops = crate::f2::pg::format_ops(r.cast())?;
        let _ = crate::f2::pg::close_relation(r.cast(), 0);
        formats = crate::f2::pg::append(formats, ops)?;
    }
    out.lock = lock as c_int;
    out.relids = relids;
    out.formats = formats;
    out.rewrites_tables = matches!(tag, AST_ALTER_TABLE | AST_VACUUM | AST_CLUSTER_OR_REPACK);
    out.is_table_rebuild = matches!(tag, AST_TRUNCATE | AST_CLUSTER_OR_REPACK);
    if tag == AST_REINDEX {
        let ra = crate::f2::ast::reindex_stmt(parse)?;
        let mut conc = false;
        for i in 0..list_len(ra.params) {
            let de = list_nth_ptr(ra.params, i);
            let nm = crate::f2::ast::def_name(de)? as usize as *const c_char;
            if unsafe { cstr_str(nm) } == "concurrently" {
                conc = crate::f2::pg::def_bool(de)?;
            }
        }
        out.reindex = conc;
        out.is_table_rebuild = ra.other != 0;
    } else if tag == AST_DROP {
        let da = crate::f2::ast::drop_stmt(parse)?;
        out.is_concurrent_drop_index = da.is_index != 0;
        out.is_nonconcurrent_drop = da.immediate != 0;
        out.drop_ptr = parse;
    } else if tag == AST_VACUUM {
        let opts = crate::f2::ast::vacuum_options(parse)? as usize as *mut c_void;
        for i in 0..list_len(opts) {
            let de = list_nth_ptr(opts, i);
            let nm = crate::f2::ast::def_name(de)? as usize as *const c_char;
            match unsafe { cstr_str(nm) } {
                "full" => out.is_vacuum_full = crate::f2::pg::def_bool(de)?,
                "parallel" => out.vacuum_parallel = crate::f2::pg::def_int(de)?,
                _ => {}
            }
        }
        out.is_table_rebuild = out.is_vacuum_full;
    } else if tag == AST_DISCARD {
        out.is_discard_all = crate::f2::ast::discard_all(parse)? != 0;
    }
    Ok(out)
}
