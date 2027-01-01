use crate::am::util::{
    alter_idx_leaf_step, alter_idx_lock_col_leaf, alter_idx_lock_part_leaf, alter_idx_scan_leaf,
    alter_tree_finish_leaf, alter_tree_step_leaf, ddl_indexes_leaf, evtrig_info_leaf, lock_renamed_index,
    prepare_drop_indexes_leaf, rename_column_base, sync_created_index,
};
use crate::am::utility::wake_built_index;
use crate::common::{INVALID_OID, TABLE_ERR_FEATURE_NOT_SUPPORTED, raise_pg_err};
use core::ffi::{c_int, c_void};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg::Node;
pub const LOCK_SHARE_ROW_EXCL: c_int = 6;
pub use sift_pg_base::abi::consts_shared::LOCK_ACCESS_EXCL;
#[derive(Copy, Clone, Debug, Default)]
pub struct CAlterIdxScan {
    pub has_opts: bool,
    pub tuning: bool,
    pub rebind: bool,
    pub sdef: bool,
    pub track_lock: c_int,
    pub relid: u32,
    pub relam: u32,
    pub relkind: u8,
    pub is_derived: bool,
    pub is_col_am: bool,
    pub is_scope_am: bool,
    pub owns: bool,
    pub opts_list: *mut c_void,
    pub rem_list: *mut c_void,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CEvTrigInfo {
    pub valid: bool,
    pub before: bool,
    pub kind: c_int, // 1=Drop, 2=AlterIdx, 3=RenameIdx, 4=CreateIdx, 5=Other
    pub stmt: *mut c_void,
    pub concurrent: bool,
    pub inh: bool,
    pub is_derived: bool,
    pub is_col_am: bool,
    pub rename_oid: u32,
    pub rename_owns_col: bool,
}
fn alter_derived_tree(
    oid: u32,
    stmt: PgRef<'_, Node>,
    cmds: PgListRef<'_, Node>,
    rebind: bool,
    tuning: bool,
) -> Result<(), SiftError> {
    let mut children: Vec<u32> = Vec::new();
    alter_tree_step_leaf(oid, stmt, cmds, rebind, tuning, &mut children)?;
    for child in children {
        alter_derived_tree(child, stmt, cmds, rebind, tuning)?;
    }
    alter_tree_finish_leaf(oid, rebind)
}
fn alter_index_options(
    stmt: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
    before: bool,
) -> Result<(), SiftError> {
    let sc = alter_idx_scan_leaf(stmt)?;
    if !sc.has_opts {
        return Ok(());
    }
    if before && sc.track_lock != 0 && sc.relid != INVALID_OID && sc.is_col_am && sc.owns {
        let lock = if sc.track_lock == 2 { LOCK_ACCESS_EXCL } else { LOCK_SHARE_ROW_EXCL };
        return alter_idx_lock_col_leaf(stmt, lock);
    }
    if sc.relid == INVALID_OID || !sc.is_derived {
        return Ok(());
    }
    if sc.relkind == b'I' {
        if !before || !sc.owns {
            return Ok(());
        }
        let locked_oid = alter_idx_lock_part_leaf(stmt)?;
        if locked_oid == INVALID_OID {
            return Ok(());
        }
        if sc.sdef {
            return Err(raise_pg_err(
                TABLE_ERR_FEATURE_NOT_SUPPORTED,
                "cannot change the definition of a partitioned derived index",
                None,
                Some("Create a new derived index with the desired definition."),
            ));
        }
        alter_derived_tree(
            locked_oid,
            stmt,
            unsafe { PgListRef::from_raw(sc.opts_list.cast()) },
            sc.rebind,
            sc.tuning,
        )?;
        unsafe { (*stmt.as_ptr().cast::<sift_pg_sys::pg::AlterTableStmt>()).cmds = sc.rem_list.cast() };
        return Ok(());
    }
    if before {
        if sc.owns {
            if sc.sdef && sc.is_scope_am {
                return Err(raise_pg_err(
                    TABLE_ERR_FEATURE_NOT_SUPPORTED,
                    "cannot change the definition of a sift_scope index",
                    None,
                    Some("Create a new scope index with the desired definition."),
                ));
            }
            alter_idx_leaf_step(sc.relid, true, sc.rebind, sc.tuning)?;
        }
        return Ok(());
    }
    alter_idx_leaf_step(sc.relid, false, sc.rebind, sc.tuning)
}
pub fn derived_ddl_dispatch(
    fcinfo: &sift_abi::HostCallInfo,
    prepared_drop: Option<PgRef<'_, Node>>,
) -> Result<bool, SiftError> {
    let ev = evtrig_info_leaf(fcinfo)?;
    if !ev.valid {
        return Ok(true);
    }
    let ev_stmt = unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(ev.stmt.cast()) };
    if ev.kind == 1 && ev_stmt != prepared_drop && !ev.concurrent {
        prepare_drop_indexes_leaf(ev_stmt, None)?;
    } else if ev.kind == 2 {
        if let Some(stmt) = ev_stmt {
            alter_index_options(stmt, ev.before)?;
        }
    } else if ev.kind == 3 {
        if ev.before {
            if ev.rename_oid != INVALID_OID && ev.rename_owns_col {
                lock_renamed_index(ev.rename_oid)?;
            }
        } else {
            let mut ix: Vec<u32> = Vec::new();
            ddl_indexes_leaf(c"ALTER INDEX", &mut ix)?;
            for oid in ix {
                rename_column_base(oid)?;
            }
        }
    }
    if !ev.before && ev.kind == 4 {
        if ev.is_derived || ev.is_col_am {
            let mut ix: Vec<u32> = Vec::new();
            ddl_indexes_leaf(c"CREATE INDEX", &mut ix)?;
            for oid in ix {
                let is_part = sync_created_index(oid, ev.is_derived, ev.inh)?;
                if is_part || ev.concurrent {
                    wake_built_index(oid)?;
                }
            }
        }
    } else if !ev.before {
        crate::f2::pg::partition_ddl(ev.stmt.cast())?;
    }
    Ok(false)
}
pub fn check_brin_violation(violation: c_int, relname: Option<&core::ffi::CStr>) -> Result<(), SiftError> {
    let name = relname.and_then(|s| s.to_str().ok()).unwrap_or("");
    if violation == 1 {
        return Err(raise_pg_err(
            TABLE_ERR_FEATURE_NOT_SUPPORTED,
            &format!("BRIN indexes are not supported on sift_table \"{name}\""),
            None,
            Some("Use a B-tree index instead; sift_table keeps per-granule min/max zones."),
        ));
    }
    if violation == 2 {
        return Err(raise_pg_err(
            TABLE_ERR_FEATURE_NOT_SUPPORTED,
            &format!("cannot set access method of table \"{name}\" to sift_table while it has a BRIN index"),
            None,
            Some("Drop the BRIN index first, or keep the table on heap."),
        ));
    }
    Ok(())
}
