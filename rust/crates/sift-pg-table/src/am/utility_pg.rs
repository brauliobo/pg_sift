//! Live C-ABI table ProcessUtility & DDL hook orchestration, backed by `sift-table-am::utility`.

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_col_api::HostRelId;
use sift_host::SiftError;
use sift_table_am::utility::resolve_rewrite_source;

use crate::am::util::brin_check_leaf;
use crate::am::util::check_alter_deps_leaf;
use crate::am::util::has_brin_idx;
use crate::am::util::make_inh_alter;
use crate::am::util::prepare_drop_indexes_leaf;
use crate::am::util::run_prepare_leaf;
use crate::am::utility::{
    defer_derived_begin, defer_derived_drain, rebind_read, rebind_rebuilt,
    refresh_deferred_derived, wake_built_index, wake_reindex_begin, wake_reindex_end,
};
use crate::am::utility_ddl::{check_brin_violation, derived_ddl_dispatch};
use crate::common::{
    INVALID_OID, TABLE_ERR_EVENT_TRIGGER_PROTOCOL, TABLE_ERR_FEATURE_NOT_SUPPORTED, cstr_str,
    raise_pg_err, tbl_pg_val, tbl_pg_void,
};
use crate::f2::leaf::{
    Q_REL_NAME, Q_REL_NS, Q_UTIL_GET_VAC_WK, Q_UTIL_LIST_LEN, Q_UTIL_LIST_NTH_OID,
    Q_UTIL_LIST_NTH_PTR, Q_UTIL_NODE_TAG, Q_UTIL_SET_VAC_WK, sift_cache_discard_all,
    sift_index_retirement_begin, sift_tbl_is_table, tbl_q, tbl_q_cstr,
};

#[derive(Copy, Clone, Debug)]
struct UtilityState {
    rewriting: bool,
    vacuum_full_rewrite: bool,
    prepared_drop: *const c_void,
}

impl Default for UtilityState {
    fn default() -> Self {
        Self {
            rewriting: false,
            vacuum_full_rewrite: false,
            prepared_drop: ptr::null(),
        }
    }
}

thread_local! {
    static UTIL_STATE: RefCell<UtilityState> = RefCell::new(UtilityState::default());
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CBrinCheckInfo {
    pub violation: c_int,
    pub relname: *const c_char,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CUtilityPreInfo {
    pub relids: *mut sift_abi::PgBitmapset,
    pub formats: *mut c_void,
    pub named: u32,
    pub lock: c_int,
    pub reindex: bool,
    pub is_concurrent_drop_index: bool,
    pub is_nonconcurrent_drop: bool,
    pub is_table_rebuild: bool,
    pub rewrites_tables: bool,
    pub is_vacuum_full: bool,
    pub vacuum_parallel: c_int,
    pub is_discard_all: bool,
    pub drop_ptr: *const c_void,
}

pub fn rewrite_source_impl(rel: *mut sift_abi::HostRel) -> Result<u32, SiftError> {
    let rewriting = UTIL_STATE.with(|c| c.borrow().rewriting);
    if !rewriting {
        return Ok(INVALID_OID);
    }
    // SAFETY: reads relation name and namespace OID via non-throwing queries.
    let name = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0)) };
    let rel_ns = tbl_q(Q_REL_NS, rel.cast(), ptr::null(), 0) as u32;
    let Some(HostRelId(cand)) = resolve_rewrite_source(true, name, rel_ns, |HostRelId(id)| {
        let nsp = crate::f2::pg::rel_namespace(id)
            .map(|value| value as u64)
            .ok()? as u32;
        let is_sift = crate::f2::pg::is_sift_table(id)
            .map(|value| value as u64)
            .ok()?
            != 0;
        Some((nsp, is_sift))
    }) else {
        return Ok(INVALID_OID);
    };
    Ok(cand)
}

/// Direct C-ABI entrypoint `sift_tbl_rewrite_source`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
pub unsafe fn sift_tbl_rewrite_source(rel: *mut sift_abi::HostRel) -> u32 {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { tbl_pg_val(rel, || rewrite_source_impl(rel)) }
}

/// Direct C-ABI entrypoint `sift_check_alter_table_deps`.
///
/// # Safety
/// `parse` must be a valid PG `Node *` (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_check_alter_table_deps(parse: *mut c_void, named: u32, lock: c_int) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            if named == INVALID_OID || parse.is_null() {
                return Ok(());
            }
            check_alter_deps_leaf(parse, named, lock)
        })
    };
}

/// Event trigger entrypoint called by `PG_FUNCTION_INFO_V1(sift_derived_ddl)`.
///
/// # Safety
/// `fcinfo` must be a valid `FunctionCallInfo`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_derived_ddl_entry(fcinfo: *mut sift_abi::HostCallInfo) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let prepared_drop = UTIL_STATE.with(|c| c.borrow().prepared_drop);
            let not_evtrig = derived_ddl_dispatch(fcinfo, prepared_drop)?;
            if not_evtrig {
                return Err(raise_pg_err(
                    TABLE_ERR_EVENT_TRIGGER_PROTOCOL,
                    "not fired by the event trigger manager",
                    None,
                    None,
                ));
            }
            Ok(())
        })
    };
}

struct UtilityFinallyGuard {
    prev_workers: c_int,
    prev_state: UtilityState,
    wake_reindex: bool,
    defer_derived: bool,
    deferred_out: *mut Vec<u32>,
}

impl Drop for UtilityFinallyGuard {
    fn drop(&mut self) {
        if self.defer_derived {
            let list = defer_derived_drain();
            if !self.deferred_out.is_null() {
                // SAFETY: caller's local Vec is valid while guard is alive.
                unsafe { *self.deferred_out = list };
            }
        }
        if self.wake_reindex {
            wake_reindex_end();
        }
        let _ = tbl_q(
            Q_UTIL_SET_VAC_WK,
            ptr::null(),
            ptr::null(),
            i64::from(self.prev_workers),
        );
        UTIL_STATE.with(|c| *c.borrow_mut() = self.prev_state);
    }
}

/// ProcessUtility runner invoked by `tbl_utility_ddl`.
///
/// # Safety
/// All PostgreSQL `ProcessUtility` arguments must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_tbl_utility_run_entry(
    pstmt: *mut c_void,
    parse: *mut c_void,
    query: *const c_char,
    readonly: bool,
    context: c_int,
    params: *mut c_void,
    env: *mut c_void,
    dest: *mut c_void,
    qc: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let pre = run_prepare_leaf(parse)?;
            let rebuilt = rebind_read(pre.reindex)?;
            let brin = brin_check_leaf(parse)?;
            check_brin_violation(brin.violation, brin.relname)?;

            run_before_leaf(parse, &pre)?;
            let wake_reindex = pre.reindex && wake_reindex_begin();
            let defer_derived = pre.is_table_rebuild && defer_derived_begin();

            let mut deferred_derived: Vec<u32> = Vec::new();
            {
                let prev_workers = tbl_q(Q_UTIL_GET_VAC_WK, ptr::null(), ptr::null(), 0) as c_int;
                let prev_state = UTIL_STATE.with(|c| *c.borrow());
                let _guard = UtilityFinallyGuard {
                    prev_workers,
                    prev_state,
                    wake_reindex,
                    defer_derived,
                    deferred_out: &raw mut deferred_derived,
                };
                let _ = tbl_q(
                    Q_UTIL_SET_VAC_WK,
                    ptr::null(),
                    ptr::null(),
                    i64::from(pre.vacuum_parallel),
                );
                UTIL_STATE.with(|c| {
                    let mut s = c.borrow_mut();
                    s.rewriting = prev_state.rewriting || pre.rewrites_tables;
                    s.prepared_drop = pre.drop_ptr;
                    s.vacuum_full_rewrite = prev_state.vacuum_full_rewrite || pre.is_vacuum_full;
                });
                crate::f2::pg::utility_next(
                    pstmt,
                    query.cast_mut().cast(),
                    params,
                    env,
                    dest,
                    qc,
                    readonly,
                    context,
                )?;
            }

            rebind_rebuilt(&rebuilt)?;
            refresh_deferred_derived(&deferred_derived)?;
            run_after_leaf(parse, &pre)
        })
    };
}

/// Wakes a slice of derived index OIDs after `DROP INDEX CONCURRENTLY`.
///
/// # Safety
/// `oids` must be readable for `n` elements when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_wake_oids(oids: *const u32, n: c_int) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let slice = crate::guard::opt_slice(oids, n.max(0) as usize);
            for &oid in slice {
                wake_built_index(oid)?;
            }
            Ok(())
        })
    };
}

fn run_before_leaf(parse: *mut c_void, pre: &CUtilityPreInfo) -> Result<(), SiftError> {
    let inh = if !pre.relids.is_null() {
        make_inh_alter(parse)?
    } else {
        ptr::null_mut()
    };
    if pre.reindex || pre.is_concurrent_drop_index {
        unsafe { sift_index_retirement_begin() };
    }
    if pre.named != INVALID_OID && !parse.is_null() {
        check_alter_deps_leaf(parse, pre.named, pre.lock)?;
    }
    crate::f2::tuple::prepare_connect(parse)?;
    let n = tbl_q(Q_UTIL_LIST_LEN, pre.relids.cast(), ptr::null(), 0) as i64;
    for i in 0..n {
        let id = tbl_q(Q_UTIL_LIST_NTH_OID, pre.relids.cast(), ptr::null(), i) as u32;
        let ops = tbl_q(Q_UTIL_LIST_NTH_PTR, pre.formats, ptr::null(), i) as usize as *mut c_void;
        let s = if id == pre.named { parse } else { inh };
        if !s.is_null() && tbl_q(Q_UTIL_NODE_TAG, s, ptr::null(), 0) == 1 {
            let r = crate::f2::pg::open_relation(id, 0)?;
            let res = crate::f2::pg::ddl_before(ops, r, s);
            let _ = crate::f2::pg::close_relation(r, 0);
            res?;
        }
    }
    if pre.is_nonconcurrent_drop {
        prepare_drop_indexes_leaf(pre.drop_ptr, ptr::null_mut())?;
    }
    Ok(())
}

fn check_part_pub_leaf(child_rv: *mut c_void) -> Result<(), SiftError> {
    let cid = crate::f2::pg::range_oid(child_rv)?;
    if cid == INVALID_OID {
        return Ok(());
    }
    let r = crate::f2::pg::open_relation(cid, 0)?;
    let res = (|| -> Result<(), SiftError> {
        if unsafe { sift_tbl_is_table(r) } {
            if has_brin_idx(r)? {
                let n = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, r.cast(), ptr::null(), 0)) };
                return Err(raise_pg_err(
                    TABLE_ERR_FEATURE_NOT_SUPPORTED,
                    &format!("BRIN indexes are not supported on sift_table \"{n}\""),
                    None,
                    Some("Drop the BRIN index from the partitioned table or use a B-tree index."),
                ));
            }
            crate::f2::pg::check_publication(r)?;
        }
        Ok(())
    })();
    let _ = crate::f2::pg::close_relation(r, 0);
    res
}

fn run_after_leaf(parse: *mut c_void, pre: &CUtilityPreInfo) -> Result<(), SiftError> {
    let inh = if !pre.relids.is_null() {
        make_inh_alter(parse)?
    } else {
        ptr::null_mut()
    };
    let tag = tbl_q(Q_UTIL_NODE_TAG, parse, ptr::null(), 0);
    if tag == 3 {
        let cr = crate::f2::ast::create_partition(parse)? as usize as *mut c_void;
        if !cr.is_null() {
            check_part_pub_leaf(cr)?;
        }
    } else if tag == 1 {
        let info = crate::f2::ast::alter_stmt(parse)?;
        let nc = tbl_q(Q_UTIL_LIST_LEN, info.commands.cast(), ptr::null(), 0) as i64;
        for i in 0..nc {
            let item = tbl_q(Q_UTIL_LIST_NTH_PTR, info.commands.cast(), ptr::null(), i) as usize
                as *mut c_void;
            let ci = crate::f2::ast::alter_command(item)?;
            if ci.kind == 9 && !ci.partition.is_null() {
                check_part_pub_leaf(ci.partition)?;
            }
        }
    }
    if pre.is_discard_all {
        unsafe { sift_cache_discard_all() };
    }
    let n = tbl_q(Q_UTIL_LIST_LEN, pre.relids.cast(), ptr::null(), 0) as i64;
    for i in 0..n {
        let id = tbl_q(Q_UTIL_LIST_NTH_OID, pre.relids.cast(), ptr::null(), i) as u32;
        let fallback_ops =
            tbl_q(Q_UTIL_LIST_NTH_PTR, pre.formats, ptr::null(), i) as usize as *mut c_void;
        let s = if id == pre.named { parse } else { inh };
        let r = crate::f2::pg::open_relation(id, 0)?;
        let ops = if unsafe { sift_tbl_is_table(r) } {
            crate::f2::pg::format_ops(r)?
        } else {
            fallback_ops
        };
        let res = crate::f2::pg::ddl_after(ops, r, s);
        let _ = crate::f2::pg::close_relation(r, 0);
        res?;
    }
    Ok(())
}
