//! Rust orchestration for `ProcessUtility` / event-trigger DDL hooks (`alter_index_options`,
//! `alter_derived_tree`, `prepare_drop_indexes`, `brin_check`, `check_alter_deps`,
//! `derived_ddl`, `before`/`after` hooks), calling flat PG leaf primitives via `tbl_util_leaf`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::am::util::alter_idx_leaf_step;
use crate::am::util::alter_idx_lock_col_leaf;
use crate::am::util::alter_idx_lock_part_leaf;
use crate::am::util::alter_idx_scan_leaf;
use crate::am::util::alter_tree_finish_leaf;
use crate::am::util::alter_tree_step_leaf;
use crate::am::util::ddl_indexes_leaf;
use crate::am::util::evtrig_info_leaf;
use crate::am::util::oid_action_leaf;
use crate::am::util::prepare_drop_indexes_leaf;
use crate::am::utility::wake_built_index;
use crate::common::{INVALID_OID, TABLE_ERR_FEATURE_NOT_SUPPORTED, cstr_str, raise_pg_err};
use crate::f2::leaf::{Q_UTIL_ALTER_SET_CMDS, tbl_q};

pub const LOCK_SHARE_ROW_EXCL: c_int = 6;
#[allow(unused_imports)]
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
    stmt: *mut c_void,
    cmds: *mut c_void,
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

fn alter_index_options(stmt: *mut c_void, before: bool) -> Result<(), SiftError> {
    let sc = alter_idx_scan_leaf(stmt)?;
    if !sc.has_opts {
        return Ok(());
    }
    if before && sc.track_lock != 0 && sc.relid != INVALID_OID && sc.is_col_am && sc.owns {
        let lock = if sc.track_lock == 2 {
            LOCK_ACCESS_EXCL
        } else {
            LOCK_SHARE_ROW_EXCL
        };
        return alter_idx_lock_col_leaf(stmt, lock);
    }
    if sc.relid == INVALID_OID || !sc.is_derived {
        return Ok(());
    }
    // RELKIND_PARTITIONED_INDEX == b'I'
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
        alter_derived_tree(locked_oid, stmt, sc.opts_list, sc.rebind, sc.tuning)?;
        let _ = tbl_q(Q_UTIL_ALTER_SET_CMDS, stmt, sc.rem_list, 0);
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
    fcinfo: *mut sift_abi::HostCallInfo,
    prepared_drop: *const c_void,
) -> Result<bool, SiftError> {
    let ev = evtrig_info_leaf(fcinfo)?;
    if !ev.valid {
        return Ok(true);
    }
    if ev.kind == 1 && ev.stmt.cast_const() != prepared_drop && !ev.concurrent {
        prepare_drop_indexes_leaf(ev.stmt, ptr::null_mut())?;
    } else if ev.kind == 2 {
        alter_index_options(ev.stmt, ev.before)?;
    } else if ev.kind == 3 {
        if ev.before {
            if ev.rename_oid != INVALID_OID && ev.rename_owns_col {
                let _ = oid_action_leaf(1, ev.rename_oid, false, ptr::null_mut())?;
            }
        } else {
            let mut ix: Vec<u32> = Vec::new();
            ddl_indexes_leaf(c"ALTER INDEX".as_ptr(), &mut ix)?;
            for oid in ix {
                let _ = oid_action_leaf(2, oid, false, ptr::null_mut())?;
            }
        }
    }

    if !ev.before && ev.kind == 4 {
        if ev.is_derived || ev.is_col_am {
            let mut ix: Vec<u32> = Vec::new();
            ddl_indexes_leaf(c"CREATE INDEX".as_ptr(), &mut ix)?;
            for oid in ix {
                let is_part = oid_action_leaf(
                    3,
                    oid,
                    ev.is_derived && ev.inh,
                    usize::from(ev.is_derived) as *mut c_void,
                )?;
                if is_part || ev.concurrent {
                    wake_built_index(oid)?;
                }
            }
        }
    } else if !ev.before {
        let _ = oid_action_leaf(4, INVALID_OID, false, ev.stmt)?;
    }
    Ok(false)
}

pub fn check_brin_violation(violation: c_int, relname: *const c_char) -> Result<(), SiftError> {
    if violation == 1 {
        // SAFETY: `relname` is a valid C string from `RangeVar`.
        let name = unsafe { cstr_str(relname) };
        return Err(raise_pg_err(
            TABLE_ERR_FEATURE_NOT_SUPPORTED,
            &format!("BRIN indexes are not supported on sift_table \"{name}\""),
            None,
            Some("Use a B-tree index instead; sift_table keeps per-granule min/max zones."),
        ));
    }
    if violation == 2 {
        // SAFETY: `relname` is a valid C string from `RangeVar`.
        let name = unsafe { cstr_str(relname) };
        return Err(raise_pg_err(
            TABLE_ERR_FEATURE_NOT_SUPPORTED,
            &format!(
                "cannot set access method of table \"{name}\" to sift_table while it has a BRIN index"
            ),
            None,
            Some("Drop the BRIN index first, or keep the table on heap."),
        ));
    }
    Ok(())
}
