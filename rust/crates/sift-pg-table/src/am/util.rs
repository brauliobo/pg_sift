use crate::am::utility_ddl::{CAlterIdxScan, CEvTrigInfo};
use crate::am::utility_pg::{CBrinCheckInfo, CUtilityPreInfo};
use crate::common::{INVALID_OID, cstr_str};
use crate::f2::leaf::{
    Q_UTIL_NODE_TAG, list_free, sift_am_oid_is_derived, sift_db_has_extension,
    sift_maint_here_available, sift_tbl_is_table, tbl_q,
};
use crate::f2::pend_probe::classify_idx_opt_raw;
use crate::host::{
    sift_derived_restore_bases, sift_f2s3_jrnl_check_drop_nn_try, sift_r3_f2_validate_concurrent,
    sift_r3_f2_validation_capture,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::DropStmt;
use sift_abi::{HostRel, PgList};
use sift_host::SiftError;
use sift_pg_base::abi::consts::RELATION_RELATION_ID;
use sift_pg_base::abi::consts::RELKIND_INDEX;
use sift_pg_base::abi::consts_shared::ACCESS_SHARE;
use sift_pg_base::guard::{call_host, host_out};
use sift_pg_base::pg::ast::{list_iter_oid, list_iter_ptr};
use sift_table_f2::am_util_records::{
    ACCESS_EXCL, AST_ALTER_SCHEMA, AST_ALTER_TABLE, AST_CLUSTER_OR_REPACK, AST_DISCARD, AST_DROP,
    AST_INDEX, AST_REINDEX, AST_RENAME, AST_TRUNCATE, AST_VACUUM, AT_ADD_COL, AT_ALTER_COL_TYPE,
    AT_REMOVE_COL, AT_REMOVE_CONSTRAINT, AT_REMOVE_NOT_NULL, AT_RESET_RELOPTS, AT_SET_AM,
    AT_SET_RELOPTS, BRIN_AM_OID, NAMESPACE_RELATION_ID, RELKIND_PARTITIONED_INDEX,
    SHARE_UPDATE_EXCL,
};
#[inline]
fn pg_list_free(lst: *mut PgList) {
    if !lst.is_null() {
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
pub fn has_brin_idx(rel: *mut HostRel) -> Result<bool, SiftError> {
    let ix = crate::f2::pg::index_list(rel)?;
    let mut found = false;
    for id in unsafe { list_iter_oid(ix.cast()) } {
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
    let cmds = core::ptr::with_exposed_provenance_mut::<PgList>(crate::f2::ast::alter_commands(
        parse.cast(),
    )? as usize);
    let mut out = ptr::null_mut();
    for c in unsafe { list_iter_ptr::<c_void>(cmds.cast()) } {
        let sub = crate::f2::ast::alter_command(c.cast())?.kind;
        if matches!(
            sub,
            AT_ADD_COL
                | AT_REMOVE_COL
                | AT_ALTER_COL_TYPE
                | AT_REMOVE_NOT_NULL
                | AT_REMOVE_CONSTRAINT
        ) {
            out = crate::f2::pg::append(out, c)?;
        }
    }
    if out.is_null() {
        return Ok(ptr::null_mut());
    }
    Ok(crate::f2::pg::copy_alter(parse.cast(), out)?.cast())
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
            let _ = crate::f2::pg::close_index(ix, idx_lock as i32);
            r2?;
        }
        Ok(())
    })();
    let _ = crate::f2::pg::close_table(heap, ACCESS_SHARE as i32);
    res
}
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
        let kids: Vec<u32> = unsafe { list_iter_oid(ch.cast()) }.collect();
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
    crate::f2::pg::read_policies(c"tier_policies".as_ptr(), (cb as *mut u8).cast(), arg)?;
    Ok(())
}
pub fn rebind_one_leaf(relid: u32, table: u32, nsp: u32, name: *const u8) -> Result<(), SiftError> {
    if crate::f2::pg::relation_exists(relid)? {
        return Ok(());
    }
    let found = crate::f2::pg::relname_oid(name.cast(), nsp)?;
    if found != INVALID_OID
        && crate::f2::pg::rel_kind(found)? == RELKIND_INDEX as u8
        && crate::f2::pg::try_index_relation(found)? == table
    {
        crate::f2::pg::rebind_policy(c"tier_policies".as_ptr(), relid, found)?;
    }
    Ok(())
}
pub fn val_alloc_leaf(scan: *mut sift_abi::HostIndexScan) -> Result<*mut c_void, SiftError> {
    let a = crate::f2::pg::validation_build()?;
    let b = a.build;
    let cx = a.context;
    if !scan.is_null() {
        let snap = host_out(ptr::null_mut(), |out, eb| unsafe {
            sift_r3_f2_validation_capture(scan.cast(), cx.cast(), out, eb)
        })?;
        crate::f2::tuple::set_snapshot(b.cast(), snap)?;
    }
    Ok(b.cast())
}
pub fn val_arm_leaf(heap: *mut HostRel) -> Result<(), SiftError> {
    crate::f2::pg::validation_begin(heap)?;
    Ok(())
}
pub fn val_run_scan_leaf(
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    snapshot: *mut sift_abi::HostSnap,
    state: *mut c_void,
    handle: *mut c_void,
) -> Result<(), SiftError> {
    let pre = crate::f2::pg::validation_end(heap, handle.cast())?;
    let snap = pre;
    let mut wb = 0u64;
    if !snap.is_null() {
        call_host(|eb| unsafe {
            sift_r3_f2_validate_concurrent(
                heap,
                index,
                info.cast(),
                snapshot,
                state,
                snap.cast(),
                &mut wb,
                eb,
            )
        })?;
    }
    #[cfg(feature = "testing")]
    unsafe {
        crate::f2::tuple::report_validation(heap, handle.cast(), wb)
    };
    crate::f2::tuple::delete_build(handle.cast())?;
    Ok(())
}
pub unsafe extern "C" fn sift_rs_tbl_drop_restore(
    heap_oid: u32,
    idx_oid: u32,
    changed: *mut sift_abi::PgList,
) {
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || {
            let h = crate::f2::pg::try_open_table(heap_oid, SHARE_UPDATE_EXCL as i32)?;
            if !h.is_null() {
                let b = crate::f2::pg::try_open_index(idx_oid, SHARE_UPDATE_EXCL as i32)?;
                if !b.is_null() {
                    sift_derived_restore_bases(h, b.cast(), changed.cast());
                    let _ = crate::f2::pg::close_index(b, 0);
                }
                let _ = crate::f2::pg::close_table(h, 0);
            }
            Ok(())
        });
    }
}
pub fn prepare_drop_indexes_leaf(stmt: *const c_void, sess: *mut c_void) -> Result<(), SiftError> {
    let info = crate::f2::ast::drop_index(stmt as *mut _)?;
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
    for obj in unsafe { list_iter_ptr::<c_void>(objects.cast()) } {
        let rv = crate::f2::pg::make_range(obj.cast())?;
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
            for c in unsafe { list_iter_oid(inh.cast()) } {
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
                let ch = crate::f2::pg::drop_bases(hr, drop_list, concurrent)?;
                if !ch.is_null() && !sess.is_null() {
                    crate::f2::pg::drop_session(hr, sess.cast(), ch, drop_oids[0])?;
                }
                let _ = crate::f2::pg::close_table(hr, 0);
            }
        }
        crate::f2::pg::command_increment()?;
        Ok(())
    })();
    pg_list_free(drop_list);
    res
}
pub unsafe extern "C" fn sift_tbl_prepare_drop_indexes_rs(
    stmt: *const DropStmt,
    sess: *mut c_void,
) {
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || {
            prepare_drop_indexes_leaf(stmt.cast(), sess)
        });
    }
}
pub fn alter_idx_scan_leaf(stmt: *mut c_void) -> Result<CAlterIdxScan, SiftError> {
    let mut out = CAlterIdxScan {
        tuning: true,
        ..Default::default()
    };
    let cmds = core::ptr::with_exposed_provenance_mut::<PgList>(crate::f2::ast::alter_commands(
        stmt.cast(),
    )? as usize);
    let mut opts_list = ptr::null_mut();
    let mut rem_list = ptr::null_mut();
    for cmd in unsafe { list_iter_ptr::<c_void>(cmds.cast()) } {
        let ci = crate::f2::ast::alter_command(cmd.cast())?;
        if ci.kind == AT_SET_RELOPTS || ci.kind == AT_RESET_RELOPTS {
            opts_list = crate::f2::pg::append(opts_list, cmd)?;
            for def in unsafe { list_iter_ptr::<c_void>(ci.definition.cast()) } {
                let di = crate::f2::pg::maintenance_option(def.cast())?;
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
    out.opts_list = opts_list.cast();
    out.rem_list = rem_list.cast();
    out.has_opts = !opts_list.is_null();
    if out.has_opts {
        let rv = core::ptr::with_exposed_provenance_mut::<u8>(crate::f2::ast::alter_relation(
            stmt.cast(),
        )? as usize);
        let oid = crate::f2::pg::range_oid(rv.cast())?;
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
    let rv = core::ptr::with_exposed_provenance_mut::<u8>(crate::f2::ast::alter_relation(
        stmt.cast(),
    )? as usize);
    let alock = crate::f2::pg::alter_lock(stmt.cast())? as i64;
    let _ = u64::from(crate::f2::pg::lock_index_heap(
        rv.cast(),
        lock,
        alock as i32,
    )?);
    Ok(())
}
pub fn alter_idx_lock_part_leaf(stmt: *mut c_void) -> Result<u32, SiftError> {
    let rv = core::ptr::with_exposed_provenance_mut::<u8>(crate::f2::ast::alter_relation(
        stmt.cast(),
    )? as usize);
    let oid = crate::f2::pg::lock_index_heap(
        rv.cast(),
        SHARE_UPDATE_EXCL as i32,
        SHARE_UPDATE_EXCL as i32,
    )?;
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
        let _ =
            crate::f2::pg::alter_options(heap, idx, u64::from(rebind) | (u64::from(tuning) << 1))?;
        if rebind {
            crate::f2::pg::localize_base(idx)?;
        }
        Ok(())
    })();
    let _ = crate::f2::pg::close_index(idx, 0);
    let _ = crate::f2::pg::close_table(heap, 0);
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
        let part = crate::f2::pg::set_options(stmt.cast(), idx, cmds.cast(), oid)?;
        if part {
            if rebind {
                crate::f2::pg::sync_parent(idx)?;
            }
            let ch = crate::f2::pg::children(oid, 0)?;
            children_out.extend(unsafe { list_iter_oid(ch.cast()) });
            pg_list_free(ch);
        } else {
            let he = u64::from(crate::f2::pg::require_relation(h)?);
            let heap = crate::f2::pg::open_table(he as u32, 0)?;
            let r2 = crate::f2::pg::alter_options(
                heap,
                idx,
                u64::from(rebind) | (u64::from(tuning) << 1),
            );
            let _ = crate::f2::pg::close_table(heap, 0);
            r2?;
        }
        Ok(())
    })();
    let _ = crate::f2::pg::close_index(idx, 0);
    r
}
pub fn alter_tree_finish_leaf(oid: u32, rebind: bool) -> Result<(), SiftError> {
    if rebind {
        let idx = crate::f2::pg::open_index(oid, 0)?;
        let r = crate::f2::pg::localize_base(idx);
        let _ = crate::f2::pg::close_index(idx, 0);
        r?;
    }
    Ok(())
}
pub fn evtrig_info_leaf(fcinfo: *mut sift_abi::HostCallInfo) -> Result<CEvTrigInfo, SiftError> {
    let a = crate::f2::pg::event_trigger(fcinfo)?;
    if !a.ok {
        return Ok(crate::am::utility_ddl::CEvTrigInfo::default());
    }
    let stmt = a.tree;
    let before = unsafe { cstr_str(a.event.cast()) } == "ddl_command_start";
    let tag = tbl_q(Q_UTIL_NODE_TAG, stmt.cast(), ptr::null(), 0);
    let mut info = CEvTrigInfo {
        valid: true,
        before,
        stmt,
        ..Default::default()
    };
    if tag == AST_DROP {
        info.kind = 1;
        info.concurrent = crate::f2::ast::drop_index(stmt.cast())?.concurrent != 0;
    } else if tag == AST_ALTER_TABLE && crate::f2::ast::alter_stmt(stmt.cast())?.is_table == 0 {
        info.kind = 2;
    } else if tag == AST_RENAME {
        let o = crate::f2::ast::rename_index(stmt.cast())? as u32;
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
        let ia = crate::f2::ast::index_flags(stmt.cast())?;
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
    crate::f2::pg::collect_addresses(tag, (push as *mut u8).cast(), (out as *mut Vec<u32>).cast())?;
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
                let r = crate::f2::pg::renamed_base(hr, oid);
                let _ = crate::f2::pg::close_table(hr, 0);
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
                    let r = crate::f2::pg::sync_parent(ix);
                    let _ = crate::f2::pg::close_index(ix, 0);
                    r?;
                }
            }
            Ok(part)
        }
        4 => {
            crate::f2::pg::partition_ddl(ptr_arg.cast())?;
            Ok(false)
        }
        _ => Ok(false),
    }
}
fn any_sift_tbl_in_list(lst: *mut PgList) -> Result<bool, SiftError> {
    for id in unsafe { list_iter_oid(lst.cast()) } {
        if crate::f2::pg::is_sift_table(id)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn ours_of_list(lst: *mut PgList) -> Result<*mut PgList, SiftError> {
    let mut out = ptr::null_mut();
    for id in unsafe { list_iter_oid(lst.cast()) } {
        if crate::f2::pg::is_sift_table(id)? {
            let r = crate::f2::pg::open_relation(id, 0)?;
            let ok = unsafe { sift_tbl_is_table(r) };
            let _ = crate::f2::pg::close_relation(r, 0);
            if ok {
                out = crate::f2::pg::append_oid(out, id)?;
            }
        }
    }
    Ok(out)
}
pub fn brin_check_leaf(parse: *mut c_void) -> Result<CBrinCheckInfo, SiftError> {
    let mut out = crate::am::utility_pg::CBrinCheckInfo::default();
    if !sift_db_has_extension() {
        return Ok(out);
    }
    let tag = tbl_q(Q_UTIL_NODE_TAG, parse, ptr::null(), 0);
    if tag == AST_INDEX {
        let a = crate::f2::ast::index_stmt(parse.cast())?;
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
                    && crate::f2::pg::owned_relation(a.relation.cast(), SHARE_UPDATE_EXCL as i32)?
                        != INVALID_OID
                {
                    out.violation = 1;
                    out.relname = a.name.cast();
                }
            }
        }
    } else if tag == AST_ALTER_TABLE {
        let info = crate::f2::ast::alter_stmt(parse.cast())?;
        if info.is_table != 0 {
            for cmd in unsafe { list_iter_ptr::<c_void>(info.commands.cast()) } {
                let ci = crate::f2::ast::alter_command(cmd.cast())?;
                if ci.kind == AT_SET_AM && ci.is_sift != 0 {
                    let locked =
                        crate::f2::pg::owned_relation(info.relation.cast(), ACCESS_EXCL as i32)?;
                    if locked != INVALID_OID {
                        let r = crate::f2::pg::open_relation(locked, 0)?;
                        let brin = has_brin_idx(r);
                        let _ = crate::f2::pg::close_relation(r, 0);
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
    let info = crate::f2::ast::alter_stmt(parse.cast())?;
    let (mut cols, mut dnn, mut dc) = (Vec::new(), Vec::new(), Vec::new());
    for cmd in unsafe { list_iter_ptr::<c_void>(info.commands.cast()) } {
        let ci = crate::f2::ast::alter_command(cmd.cast())?;
        match ci.kind {
            AT_ALTER_COL_TYPE => cols.push(ci.name),
            AT_REMOVE_NOT_NULL => dnn.push(ci.name),
            AT_REMOVE_CONSTRAINT => dc.push(ci.name),
            _ => {}
        }
    }
    if cols.is_empty() && dnn.is_empty() && dc.is_empty() {
        return Ok(());
    }
    let locked = crate::f2::pg::owned_relation(info.relation.cast(), lock)?;
    if locked == INVALID_OID {
        return Ok(());
    }
    let mut tbls = Vec::new();
    if info.inherit != 0 {
        let ch = crate::f2::pg::inheritors(locked, lock)?;
        tbls.extend(unsafe { list_iter_oid(ch.cast()) });
        pg_list_free(ch);
    } else {
        tbls.push(locked);
    }
    for h in tbls {
        for &col in &cols {
            crate::f2::pg::check_lookup_type(col.cast(), h)?;
        }
        for &col in &dnn {
            let att = crate::f2::pg::attnum(col.cast(), h)?;
            if att > 0 {
                call_host(|eb| unsafe { sift_f2s3_jrnl_check_drop_nn_try(h, att, eb) })?;
            }
        }
        for &cn in &dc {
            if !cn.is_null() {
                let att = crate::f2::pg::constraint_attr(cn.cast(), h)?;
                if att > 0 {
                    call_host(|eb| unsafe { sift_f2s3_jrnl_check_drop_nn_try(h, att, eb) })?;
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
        let info = crate::f2::ast::alter_stmt(parse.cast())?;
        if info.is_table != 0 {
            lock = info.lock;
            rv = info.relation;
            rv_inh = info.inherit != 0;
            for cmd in unsafe { list_iter_ptr::<c_void>(info.commands.cast()) } {
                let sub = crate::f2::ast::alter_command(cmd.cast())?.kind;
                if matches!(
                    sub,
                    AT_ADD_COL
                        | AT_REMOVE_COL
                        | AT_ALTER_COL_TYPE
                        | AT_REMOVE_NOT_NULL
                        | AT_REMOVE_CONSTRAINT
                ) {
                    has_inh_cmds = true;
                    break;
                }
            }
        }
    } else if tag == AST_ALTER_SCHEMA {
        let info = crate::f2::ast::schema_stmt(parse.cast())?;
        if info.is_table != 0 {
            rv = info.relation;
            rv_inh = info.inherit != 0;
        }
    }
    let mut relid = if !rv.is_null() {
        crate::f2::pg::range_oid(rv.cast())?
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
                relid = crate::f2::pg::owned_relation(rv.cast(), lock as i32)?;
                out.named = relid;
                if relid != INVALID_OID {
                    let locked_ch = crate::f2::pg::inheritors(relid, lock as i32)?;
                    relids = ours_of_list(locked_ch)?;
                    pg_list_free(locked_ch);
                }
            }
        }
        if !did_inh && crate::f2::pg::is_sift_table(relid)? {
            relid = crate::f2::pg::owned_relation(rv.cast(), lock as i32)?;
            out.named = relid;
            if relid != INVALID_OID {
                let r = crate::f2::pg::open_relation(relid, 0)?;
                let ok = unsafe { sift_tbl_is_table(r) };
                let _ = crate::f2::pg::close_relation(r, 0);
                if ok {
                    relids = crate::f2::pg::append_oid(relids, relid)?;
                }
            }
        }
    }
    let mut formats = ptr::null_mut();
    for id in unsafe { list_iter_oid(relids.cast()) } {
        let r = crate::f2::pg::open_relation(id, 0)?;
        let ops = crate::f2::pg::format_ops(r)?;
        let _ = crate::f2::pg::close_relation(r, 0);
        formats = crate::f2::pg::append(formats, ops.cast())?;
    }
    out.lock = lock as i32;
    out.relids = relids.cast();
    out.formats = formats.cast();
    out.rewrites_tables = matches!(tag, AST_ALTER_TABLE | AST_VACUUM | AST_CLUSTER_OR_REPACK);
    out.is_table_rebuild = matches!(tag, AST_TRUNCATE | AST_CLUSTER_OR_REPACK);
    if tag == AST_REINDEX {
        let ra = crate::f2::ast::reindex_stmt(parse.cast())?;
        let mut conc = false;
        for de in unsafe { list_iter_ptr::<c_void>(ra.params.cast()) } {
            let nm = core::ptr::with_exposed_provenance::<c_char>(crate::f2::ast::def_name(
                de.cast(),
            )? as usize);
            if unsafe { cstr_str(nm) } == "concurrently" {
                conc = crate::f2::pg::def_bool(de.cast())?;
            }
        }
        out.reindex = conc;
        out.is_table_rebuild = ra.other != 0;
    } else if tag == AST_DROP {
        let da = crate::f2::ast::drop_stmt(parse.cast())?;
        out.is_concurrent_drop_index = da.is_index != 0;
        out.is_nonconcurrent_drop = da.immediate != 0;
        out.drop_ptr = parse.cast();
    } else if tag == AST_VACUUM {
        let opts = core::ptr::with_exposed_provenance_mut::<PgList>(
            crate::f2::ast::vacuum_options(parse.cast())? as usize,
        );
        for de in unsafe { list_iter_ptr::<c_void>(opts.cast()) } {
            let nm = core::ptr::with_exposed_provenance::<c_char>(crate::f2::ast::def_name(
                de.cast(),
            )? as usize);
            match unsafe { cstr_str(nm) } {
                "full" => out.is_vacuum_full = crate::f2::pg::def_bool(de.cast())?,
                "parallel" => out.vacuum_parallel = crate::f2::pg::def_int(de.cast())?,
                _ => {}
            }
        }
        out.is_table_rebuild = out.is_vacuum_full;
    } else if tag == AST_DISCARD {
        out.is_discard_all = crate::f2::ast::discard_all(parse.cast())? != 0;
    }
    Ok(out)
}
