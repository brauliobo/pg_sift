use crate::am::utility_ddl::{CAlterIdxScan, CEvTrigInfo};
use crate::am::utility_pg::{CBrinCheckInfo, CUtilityPreInfo};
use crate::common::{INVALID_OID, cstr_str};
use crate::f2::leaf::{
    list_free, sift_am_oid_is_derived, sift_db_has_extension, sift_maint_here_available, sift_tbl_is_table,
};
use crate::host::{
    sift_derived_restore_bases, sift_f2s3_jrnl_check_drop_nn_try, sift_r3_f2_validate_concurrent,
    sift_r3_f2_validation_capture,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, PgList};
use sift_host::SiftError;
use sift_pg_base::abi::consts::RELATION_RELATION_ID;
use sift_pg_base::abi::consts::RELKIND_INDEX;
use sift_pg_base::abi::consts_shared::ACCESS_SHARE;
use sift_pg_base::guard::{call_host, host_out};
use sift_pg_base::pg::ast::{list_iter_oid, list_iter_ptr};
use sift_pg_base::pg::borrow::{PgListRef, PgOidList, PgRef};
use sift_pg_base::pg::{LockMode, OpenRel};
use sift_pg_sys::pg::Node;
use sift_table_am::cache_util_engine::classify_alter_index_opt;
use sift_table_f2::am_util_records::{
    ACCESS_EXCL, AST_ALTER_SCHEMA, AST_ALTER_TABLE, AST_CLUSTER_OR_REPACK, AST_DISCARD, AST_DROP, AST_INDEX,
    AST_REINDEX, AST_RENAME, AST_TRUNCATE, AST_VACUUM, AT_ADD_COL, AT_ALTER_COL_TYPE, AT_REMOVE_COL,
    AT_REMOVE_CONSTRAINT, AT_REMOVE_NOT_NULL, AT_RESET_RELOPTS, AT_SET_AM, AT_SET_RELOPTS, BRIN_AM_OID,
    NAMESPACE_RELATION_ID, RELKIND_PARTITIONED_INDEX, SHARE_UPDATE_EXCL,
};
struct OwnedOids(*mut PgList);
impl OwnedOids {
    fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        unsafe { PgOidList::from_raw(self.0.cast()) }.iter()
    }
    fn any_table(&self) -> Result<bool, SiftError> {
        for id in self.iter() {
            if crate::f2::pg::is_sift_table(id)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
impl Drop for OwnedOids {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { list_free(self.0) };
        }
    }
}
fn owns_idx(oid: u32) -> Result<bool, SiftError> {
    if crate::f2::pg::owner_check(oid, RELATION_RELATION_ID, 0)? {
        return Ok(true);
    }
    let nsp = u64::from(crate::f2::pg::rel_namespace(oid)?);
    Ok(crate::f2::pg::owner_check(nsp as u32, NAMESPACE_RELATION_ID as u32, 0)?)
}
pub fn has_brin_idx(rel: &HostRel) -> Result<bool, SiftError> {
    let ix = OwnedOids(crate::f2::pg::index_list(rel.as_ptr())?);
    for id in ix.iter() {
        if crate::f2::pg::rel_am(id)? == BRIN_AM_OID {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn make_inh_alter(parse: Option<PgRef<'_, Node>>) -> Result<Option<PgRef<'_, Node>>, SiftError> {
    let Some(parse) = parse else {
        return Ok(None);
    };
    if crate::f2::leaf::utility_tag(parse) != AST_ALTER_TABLE {
        return Ok(None);
    }
    let cmds = core::ptr::with_exposed_provenance_mut::<PgList>(crate::f2::ast::alter_commands(parse)? as usize);
    let mut out = ptr::null_mut();
    unsafe {
        for c in PgListRef::<Node>::from_raw(cmds.cast()).iter().flatten() {
            let sub = crate::f2::ast::alter_command(c)?.kind;
            if matches!(sub, AT_ADD_COL | AT_REMOVE_COL | AT_ALTER_COL_TYPE | AT_REMOVE_NOT_NULL | AT_REMOVE_CONSTRAINT)
            {
                out = crate::f2::pg::append(out, c.as_ptr().cast())?;
            }
        }
        if out.is_null() {
            return Ok(None);
        }
        Ok(PgRef::from_raw(crate::f2::pg::copy_alter(parse.as_ptr().cast(), out)?.cast()))
    }
}
fn with_try_heap_index(
    oid: u32,
    idx_lock: i64,
    f: impl FnOnce(&HostRel, &HostRel) -> Result<(), SiftError>,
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
            let r2 = unsafe { f(&*heap, &*ix) };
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
    let eligible = (am == col_am || unsafe { sift_am_oid_is_derived(am) }) && sift_maint_here_available();
    if !eligible {
        return Ok(());
    }
    let rk = crate::f2::pg::rel_kind(oid)?;
    if rk == RELKIND_PARTITIONED_INDEX {
        let ch = OwnedOids(crate::f2::pg::inheritors(oid, 0)?);
        for c in ch.iter() {
            if crate::f2::pg::rel_kind(c)? == RELKIND_INDEX as u8 {
                wake_built_index_leaf(c)?;
            }
        }
        return Ok(());
    }
    with_try_heap_index(oid, ACCESS_SHARE, |_, ix| {
        if am == col_am {
            crate::f2::pg::request_base(ix.as_ptr()).map(|_| ())
        } else if crate::f2::pg::wants_restart(ix.as_ptr())? {
            crate::f2::pg::request_refresh(ix.as_ptr()).map(|_| ())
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
        crate::f2::pg::refresh_index(ix.as_ptr(), heap.as_ptr()).map(|_| ())
    })
}
pub fn rebind_one_leaf(relid: u32, table: u32, nsp: u32, name: &core::ffi::CStr) -> Result<(), SiftError> {
    if crate::f2::pg::relation_exists(relid)? {
        return Ok(());
    }
    let found = crate::f2::pg::relname_oid(name.as_ptr(), nsp)?;
    if found != INVALID_OID
        && crate::f2::pg::rel_kind(found)? == RELKIND_INDEX as u8
        && crate::f2::pg::try_index_relation(found)? == table
    {
        crate::f2::pg::rebind_policy(c"tier_policies".as_ptr(), relid, found)?;
    }
    Ok(())
}
use crate::f2::pg::ValidationBuild;
use crate::f2::tuple::BuildSnapshotRs;
use sift_pg_sys::pg::{TableScanDescData, ValidateIndexState};
pub(crate) fn val_alloc_leaf(scan: Option<PgRef<'_, TableScanDescData>>) -> Result<ValidationBuild, SiftError> {
    let a = crate::f2::pg::validation_build()?;
    if let Some(scan) = scan {
        unsafe {
            let snap = host_out(ptr::null_mut(), |out, eb| {
                sift_r3_f2_validation_capture(scan.as_ptr().cast(), a.context.cast(), out, eb)
            })?;
            (*a.build.cast::<BuildSnapshotRs>()).snapshot = snap.cast();
        }
    }
    Ok(a)
}
pub(crate) fn val_run_scan_leaf(
    heap: &HostRel,
    index: &HostRel,
    info: PgRef<'_, sift_abi::PgIndexInfo>,
    snapshot: &sift_abi::HostSnap,
    state: PgRef<'_, ValidateIndexState>,
    build: ValidationBuild,
) -> Result<(), SiftError> {
    let snap = crate::f2::pg::validation_end(heap.as_ptr(), build.build)?;
    let mut wb = 0u64;
    unsafe {
        if !snap.is_null() {
            call_host(|eb| {
                sift_r3_f2_validate_concurrent(
                    heap,
                    index,
                    info.as_ptr().cast(),
                    snapshot,
                    state.as_ptr().cast(),
                    snap.cast(),
                    &mut wb,
                    eb,
                )
            })?;
        }
        #[cfg(feature = "testing")]
        (&*build.build.cast::<BuildSnapshotRs>()).report(heap, wb)?;
        crate::f2::tuple::delete_build(build)
    }
}
pub extern "C" fn sift_rs_tbl_drop_restore(heap_oid: u32, idx_oid: u32, changed: Option<PgRef<'_, sift_abi::PgList>>) {
    use sift_pg_base::pg::borrow::PgRefOpt as _;
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || {
            let h = crate::f2::pg::try_open_table(heap_oid, SHARE_UPDATE_EXCL as i32)?;
            if !h.is_null() {
                let b = crate::f2::pg::try_open_index(idx_oid, SHARE_UPDATE_EXCL as i32)?;
                if !b.is_null() {
                    sift_derived_restore_bases(&*h, &*b, changed.as_ptr().cast());
                    let _ = crate::f2::pg::close_index(b, 0);
                }
                let _ = crate::f2::pg::close_table(h, 0);
            }
            Ok(())
        });
    }
}
pub fn prepare_drop_indexes_leaf(
    stmt: Option<PgRef<'_, Node>>,
    sess: Option<PgRef<'_, sift_abi::handles::DropIndexSession>>,
) -> Result<(), SiftError> {
    let Some(stmt) = stmt else {
        return Ok(());
    };
    let info = crate::f2::ast::drop_index(stmt)?;
    if info.eligible == 0 {
        return Ok(());
    }
    let concurrent = info.concurrent != 0;
    let objects = info.objects;
    let lock = if concurrent { SHARE_UPDATE_EXCL } else { ACCESS_EXCL };
    let col_am = crate::f2::pg::col_am()?;
    let mut drop_oids: Vec<u32> = Vec::new();
    unsafe {
        for obj in list_iter_ptr::<c_void>(objects.cast()) {
            let rv = crate::f2::pg::make_range(obj.cast())?;
            let oid = crate::f2::pg::range_oid(rv)?;
            if oid == INVALID_OID {
                continue;
            }
            let am = crate::f2::pg::table_am(oid)?;
            if am == INVALID_OID
                || (am != col_am && !sift_am_oid_is_derived(am))
                || !owns_idx(oid)?
                || (concurrent && crate::f2::pg::rel_kind(oid)? != RELKIND_INDEX as u8)
            {
                continue;
            }
            let loid = crate::f2::pg::lock_index_heap(rv, lock as i32, lock as i32)?;
            if loid != INVALID_OID {
                let inh = OwnedOids(crate::f2::pg::inheritors(loid, 0)?);
                for c in inh.iter() {
                    if !drop_oids.contains(&c) {
                        drop_oids.push(c);
                    }
                }
            }
        }
    }
    if drop_oids.is_empty() {
        return Ok(());
    }
    let mut heaps: Vec<u32> = Vec::new();
    for &oid in &drop_oids {
        if crate::f2::pg::rel_kind(oid)? == RELKIND_INDEX as u8 && crate::f2::pg::table_am(oid)? == col_am {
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
    let drop_list = OwnedOids(drop_list);
    for &h in &heaps {
        let hr = crate::f2::pg::try_open_table(h, lock as i32)?;
        if !hr.is_null() {
            let ch = crate::f2::pg::drop_bases(hr, drop_list.0, concurrent)?;
            if !ch.is_null()
                && let Some(sess) = sess
            {
                crate::f2::pg::drop_session(hr, sess.as_ptr(), ch, drop_oids[0])?;
            }
            let _ = crate::f2::pg::close_table(hr, 0);
        }
    }
    crate::f2::pg::command_increment()?;
    Ok(())
}
pub extern "C" fn sift_tbl_prepare_drop_indexes_rs(
    stmt: Option<PgRef<'_, Node>>,
    sess: Option<PgRef<'_, sift_abi::handles::DropIndexSession>>,
) {
    unsafe {
        crate::common::tbl_pg_void(ptr::null_mut(), || prepare_drop_indexes_leaf(stmt, sess));
    }
}
pub fn alter_idx_scan_leaf(stmt: PgRef<'_, Node>) -> Result<CAlterIdxScan, SiftError> {
    let mut out = CAlterIdxScan { tuning: true, ..Default::default() };
    let cmds = core::ptr::with_exposed_provenance_mut::<PgList>(crate::f2::ast::alter_commands(stmt)? as usize);
    let mut opts_list = ptr::null_mut();
    let mut rem_list = ptr::null_mut();
    unsafe {
        for cmd in PgListRef::<Node>::from_raw(cmds.cast()).iter().flatten() {
            let ci = crate::f2::ast::alter_command(cmd)?;
            if ci.kind == AT_SET_RELOPTS || ci.kind == AT_RESET_RELOPTS {
                opts_list = crate::f2::pg::append(opts_list, cmd.as_ptr().cast())?;
                for def in list_iter_ptr::<c_void>(ci.definition.cast()) {
                    let di = crate::f2::pg::maintenance_option(def.cast())?;
                    let name = crate::common::cstr_str(di.name.cast());
                    let value = (!di.value.is_null()).then(|| crate::common::cstr_str(di.value.cast()));
                    let ev = classify_alter_index_opt(name, value, di.ok);
                    if ev.is_maint {
                        continue;
                    }
                    out.tuning = false;
                    out.rebind |= ev.sets_rebind;
                    out.sdef |= ev.sets_def;
                    if ev.track_changes_lock != 0 {
                        out.track_lock = ev.track_changes_lock;
                    }
                }
            } else {
                rem_list = crate::f2::pg::append(rem_list, cmd.as_ptr().cast())?;
            }
        }
        (out.opts_list, out.rem_list, out.has_opts) = (opts_list.cast(), rem_list.cast(), !opts_list.is_null());
        if out.has_opts {
            let rv = core::ptr::with_exposed_provenance_mut::<u8>(crate::f2::ast::alter_relation(stmt)? as usize);
            let oid = crate::f2::pg::range_oid(rv.cast())?;
            out.relid = oid;
            if oid != INVALID_OID {
                let am = crate::f2::pg::table_am(oid)?;
                (out.relam, out.relkind, out.is_derived) =
                    (am, crate::f2::pg::rel_kind(oid)?, sift_am_oid_is_derived(am));
                out.is_col_am = am == crate::f2::pg::col_am()?;
                out.is_scope_am = am == crate::f2::pg::scope_am()?;
                out.owns = crate::f2::pg::owner_check(oid, RELATION_RELATION_ID, 0)?;
            }
        }
    }
    Ok(out)
}
pub fn alter_idx_lock_col_leaf(stmt: PgRef<'_, Node>, lock: c_int) -> Result<(), SiftError> {
    let rv = core::ptr::with_exposed_provenance_mut::<u8>(crate::f2::ast::alter_relation(stmt)? as usize);
    let alock = crate::f2::pg::alter_lock(stmt.as_ptr().cast())? as i64;
    let _ = u64::from(crate::f2::pg::lock_index_heap(rv.cast(), lock, alock as i32)?);
    Ok(())
}
pub fn alter_idx_lock_part_leaf(stmt: PgRef<'_, Node>) -> Result<u32, SiftError> {
    let rv = core::ptr::with_exposed_provenance_mut::<u8>(crate::f2::ast::alter_relation(stmt)? as usize);
    let oid = crate::f2::pg::lock_index_heap(rv.cast(), SHARE_UPDATE_EXCL as i32, SHARE_UPDATE_EXCL as i32)?;
    if oid != INVALID_OID
        && crate::f2::pg::rel_kind(oid)? == RELKIND_PARTITIONED_INDEX
        && unsafe { sift_am_oid_is_derived(crate::f2::pg::table_am(oid)?) }
    {
        Ok(oid)
    } else {
        Ok(INVALID_OID)
    }
}
pub fn alter_idx_leaf_step(oid: u32, before: bool, rebind: bool, tuning: bool) -> Result<(), SiftError> {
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
        let _ = crate::f2::pg::alter_options(heap, idx, u64::from(rebind) | (u64::from(tuning) << 1))?;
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
    stmt: PgRef<'_, Node>,
    cmds: PgListRef<'_, Node>,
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
        let part = crate::f2::pg::set_options(stmt.as_ptr().cast(), idx, cmds.as_ptr().cast(), oid)?;
        if part {
            if rebind {
                crate::f2::pg::sync_parent(idx)?;
            }
            let ch = OwnedOids(crate::f2::pg::children(oid, 0)?);
            children_out.extend(ch.iter());
        } else {
            let he = u64::from(crate::f2::pg::require_relation(h)?);
            let heap = crate::f2::pg::open_table(he as u32, 0)?;
            let r2 = crate::f2::pg::alter_options(heap, idx, u64::from(rebind) | (u64::from(tuning) << 1));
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
pub fn evtrig_info_leaf(fcinfo: &sift_abi::HostCallInfo) -> Result<CEvTrigInfo, SiftError> {
    let a = crate::f2::pg::event_trigger(fcinfo)?;
    if !a.ok {
        return Ok(crate::am::utility_ddl::CEvTrigInfo::default());
    }
    let stmt = a.tree;
    unsafe {
        let (before, stmt_node) = (cstr_str(a.event.cast()) == "ddl_command_start", PgRef::from_raw(stmt.cast()));
        let Some(stmt_node) = stmt_node else {
            return Ok(CEvTrigInfo::default());
        };
        let tag = crate::f2::leaf::utility_tag(stmt_node);
        let mut info = CEvTrigInfo { valid: true, before, stmt, ..Default::default() };
        if tag == AST_DROP {
            info.kind = 1;
            info.concurrent = crate::f2::ast::drop_index(stmt_node)?.concurrent != 0;
        } else if tag == AST_ALTER_TABLE && crate::f2::ast::alter_stmt(stmt_node)?.is_table == 0 {
            info.kind = 2;
        } else if tag == AST_RENAME {
            let o = crate::f2::ast::rename_index(stmt_node)? as u32;
            if o != INVALID_OID || !before {
                info.kind = 3;
                if before {
                    info.rename_oid = o;
                    info.rename_owns_col =
                        o != INVALID_OID && crate::f2::pg::table_am(o)? == crate::f2::pg::col_am()? && owns_idx(o)?;
                }
            } else {
                info.kind = 5;
            }
        } else if tag == AST_INDEX {
            let ia = crate::f2::ast::index_flags(stmt_node)?;
            let am = ia.am as u32;
            info.kind = 4;
            info.concurrent = (ia.flags & 4) != 0;
            info.inh = (ia.flags & 8) != 0;
            info.is_derived = sift_am_oid_is_derived(am);
            info.is_col_am = am == crate::f2::pg::col_am()?;
        } else {
            info.kind = 5;
        }
        Ok(info)
    }
}
pub fn ddl_indexes_leaf(tag: &core::ffi::CStr, out: &mut Vec<u32>) -> Result<(), SiftError> {
    unsafe extern "C" fn push(arg: *mut c_void, oid: u32) {
        unsafe { (&mut *arg.cast::<Vec<u32>>()).push(oid) };
    }
    crate::f2::pg::collect_addresses(tag.as_ptr(), (push as *mut u8).cast(), (out as *mut Vec<u32>).cast())?;
    Ok(())
}
pub fn lock_renamed_index(oid: u32) -> Result<(), SiftError> {
    let heap = crate::f2::pg::index_relation(oid)?;
    crate::f2::pg::lock_relation(heap, SHARE_UPDATE_EXCL as i32)?;
    Ok(())
}
pub fn rename_column_base(oid: u32) -> Result<(), SiftError> {
    if crate::f2::pg::table_am(oid)? == crate::f2::pg::col_am()? {
        let h = crate::f2::pg::require_relation(crate::f2::pg::index_relation(oid)?)?;
        let heap = OpenRel::<HostRel>::open(h, LockMode::NO_LOCK)?;
        crate::f2::pg::renamed_base(heap.as_ptr(), oid)?;
    }
    Ok(())
}
pub fn sync_created_index(oid: u32, derived: bool, inherit: bool) -> Result<bool, SiftError> {
    let part = crate::f2::pg::rel_kind(oid)? == RELKIND_PARTITIONED_INDEX;
    if part && derived {
        if inherit {
            crate::f2::pg::sync_partitions(oid)?;
        } else {
            let idx = crate::f2::pg::open_index(crate::f2::pg::require_relation(oid)?, 0)?;
            let result = crate::f2::pg::sync_parent(idx);
            result.and(crate::f2::pg::close_index(idx, 0))?;
        }
    }
    Ok(part)
}
pub fn brin_check_leaf(parse: Option<PgRef<'_, Node>>) -> Result<CBrinCheckInfo, SiftError> {
    let mut out = crate::am::utility_pg::CBrinCheckInfo::default();
    let Some(parse_node) = parse else {
        return Ok(out);
    };
    if !sift_db_has_extension() {
        return Ok(out);
    }
    let tag = crate::f2::leaf::utility_tag(parse_node);
    if tag == AST_INDEX {
        let a = crate::f2::ast::index_stmt(parse_node)?;
        if a.brin != 0 {
            let id = a.oid as u32;
            if id != INVALID_OID {
                let mut hit = crate::f2::pg::is_sift_table(id)?;
                if !hit && a.inherit != 0 && crate::f2::pg::has_subclass(id)? {
                    let ch = OwnedOids(crate::f2::pg::inheritors(id, 0)?);
                    hit = ch.any_table()?;
                }
                if hit && crate::f2::pg::owned_relation(a.relation.cast(), SHARE_UPDATE_EXCL as i32)? != INVALID_OID {
                    out.violation = 1;
                    out.relname = a.name.cast();
                }
            }
        }
    } else if tag == AST_ALTER_TABLE {
        let info = crate::f2::ast::alter_stmt(parse_node)?;
        if info.is_table != 0 {
            unsafe {
                for cmd in PgListRef::<Node>::from_raw(info.commands.cast()).iter().flatten() {
                    let ci = crate::f2::ast::alter_command(cmd)?;
                    if ci.kind == AT_SET_AM && ci.is_sift != 0 {
                        let locked = crate::f2::pg::owned_relation(info.relation.cast(), ACCESS_EXCL as i32)?;
                        if locked != INVALID_OID {
                            let r = crate::f2::pg::open_relation(locked, 0)?;
                            let brin = has_brin_idx(&*r);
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
    }
    Ok(out)
}
pub fn check_alter_deps_leaf(parse: PgRef<'_, Node>, _named: u32, lock: c_int) -> Result<(), SiftError> {
    if crate::f2::leaf::utility_tag(parse) != AST_ALTER_TABLE {
        return Ok(());
    }
    let info = crate::f2::ast::alter_stmt(parse)?;
    let (mut cols, mut dnn, mut dc) = (Vec::new(), Vec::new(), Vec::new());
    unsafe {
        for cmd in PgListRef::<Node>::from_raw(info.commands.cast()).iter().flatten() {
            let ci = crate::f2::ast::alter_command(cmd)?;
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
            let ch = OwnedOids(crate::f2::pg::inheritors(locked, lock)?);
            tbls.extend(ch.iter());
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
                    call_host(|eb| sift_f2s3_jrnl_check_drop_nn_try(h, att, eb))?;
                }
            }
            for &cn in &dc {
                if !cn.is_null() {
                    let att = crate::f2::pg::constraint_attr(cn.cast(), h)?;
                    if att > 0 {
                        call_host(|eb| sift_f2s3_jrnl_check_drop_nn_try(h, att, eb))?;
                    }
                }
            }
        }
    }
    Ok(())
}
pub fn run_prepare_leaf(parse: Option<PgRef<'_, Node>>) -> Result<CUtilityPreInfo, SiftError> {
    let mut out = crate::am::utility_pg::CUtilityPreInfo::default();
    let Some(parse_node) = parse else {
        return Ok(out);
    };
    let parse = parse_node.as_ptr();
    let tag = crate::f2::leaf::utility_tag(parse_node);
    let (mut lock, mut rv, mut rv_inh, mut has_inh_cmds) = (ACCESS_EXCL, ptr::null_mut(), false, false);
    unsafe {
        if tag == AST_ALTER_TABLE {
            let info = crate::f2::ast::alter_stmt(parse_node)?;
            if info.is_table != 0 {
                lock = info.lock;
                rv = info.relation;
                rv_inh = info.inherit != 0;
                for cmd in PgListRef::<Node>::from_raw(info.commands.cast()).iter().flatten() {
                    let sub = crate::f2::ast::alter_command(cmd)?.kind;
                    if matches!(
                        sub,
                        AT_ADD_COL | AT_REMOVE_COL | AT_ALTER_COL_TYPE | AT_REMOVE_NOT_NULL | AT_REMOVE_CONSTRAINT
                    ) {
                        has_inh_cmds = true;
                        break;
                    }
                }
            }
        } else if tag == AST_ALTER_SCHEMA {
            let info = crate::f2::ast::schema_stmt(parse_node)?;
            if info.is_table != 0 {
                rv = info.relation;
                rv_inh = info.inherit != 0;
            }
        }
        let mut relid = if !rv.is_null() { crate::f2::pg::range_oid(rv.cast())? } else { INVALID_OID };
        out.named = relid;
        let mut relids = ptr::null_mut();
        if relid != INVALID_OID {
            let mut did_inh = false;
            if rv_inh && has_inh_cmds && crate::f2::pg::has_subclass(relid)? {
                let ch = OwnedOids(crate::f2::pg::inheritors(relid, 0)?);
                let any = ch.any_table()?;
                if any {
                    did_inh = true;
                    relid = crate::f2::pg::owned_relation(rv.cast(), lock as i32)?;
                    out.named = relid;
                    if relid != INVALID_OID {
                        let locked_ch = OwnedOids(crate::f2::pg::inheritors(relid, lock as i32)?);
                        for id in locked_ch.iter() {
                            if crate::f2::pg::is_sift_table(id)? {
                                let r = OpenRel::<HostRel>::open(id, LockMode::NO_LOCK)?;
                                if sift_tbl_is_table(r.as_ptr()) {
                                    relids = crate::f2::pg::append_oid(relids, id)?;
                                }
                            }
                        }
                    }
                }
            }
            if !did_inh && crate::f2::pg::is_sift_table(relid)? {
                relid = crate::f2::pg::owned_relation(rv.cast(), lock as i32)?;
                out.named = relid;
                if relid != INVALID_OID {
                    let r = crate::f2::pg::open_relation(relid, 0)?;
                    let ok = sift_tbl_is_table(r);
                    let _ = crate::f2::pg::close_relation(r, 0);
                    if ok {
                        relids = crate::f2::pg::append_oid(relids, relid)?;
                    }
                }
            }
        }
        let mut formats = ptr::null_mut();
        for id in list_iter_oid(relids.cast()) {
            let r = crate::f2::pg::open_relation(id, 0)?;
            let ops = crate::f2::pg::format_ops(r)?;
            let _ = crate::f2::pg::close_relation(r, 0);
            formats = crate::f2::pg::append(formats, ops.cast())?;
        }
        (out.lock, out.relids, out.formats) = (lock as i32, relids.cast(), formats.cast());
        out.rewrites_tables = matches!(tag, AST_ALTER_TABLE | AST_VACUUM | AST_CLUSTER_OR_REPACK);
        out.is_table_rebuild = matches!(tag, AST_TRUNCATE | AST_CLUSTER_OR_REPACK);
        if tag == AST_REINDEX {
            let ra = crate::f2::ast::reindex_stmt(parse_node)?;
            let mut conc = false;
            for de in PgListRef::<Node>::from_raw(ra.params.cast()).iter().flatten() {
                let nm = core::ptr::with_exposed_provenance::<c_char>(crate::f2::ast::def_name(de)? as usize);
                if cstr_str(nm) == "concurrently" {
                    conc = crate::f2::pg::def_bool(de.as_ptr().cast())?;
                }
            }
            out.reindex = conc;
            out.is_table_rebuild = ra.other != 0;
        } else if tag == AST_DROP {
            let da = crate::f2::ast::drop_stmt(parse_node)?;
            out.is_concurrent_drop_index = da.is_index != 0;
            out.is_nonconcurrent_drop = da.immediate != 0;
            out.drop_ptr = parse.cast();
        } else if tag == AST_VACUUM {
            let opts =
                core::ptr::with_exposed_provenance_mut::<PgList>(crate::f2::ast::vacuum_options(parse_node)? as usize);
            for de in PgListRef::<Node>::from_raw(opts.cast()).iter().flatten() {
                let nm = core::ptr::with_exposed_provenance::<c_char>(crate::f2::ast::def_name(de)? as usize);
                match cstr_str(nm) {
                    "full" => out.is_vacuum_full = crate::f2::pg::def_bool(de.as_ptr().cast())?,
                    "parallel" => out.vacuum_parallel = crate::f2::pg::def_int(de.as_ptr().cast())?,
                    _ => {}
                }
            }
            out.is_table_rebuild = out.is_vacuum_full;
        } else if tag == AST_DISCARD {
            out.is_discard_all = crate::f2::ast::discard_all(parse_node)? != 0;
        }
    }
    Ok(out)
}
