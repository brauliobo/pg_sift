use crate::am::util::{
    brin_check_leaf, check_alter_deps_leaf, has_brin_idx, make_inh_alter, prepare_drop_indexes_leaf, run_prepare_leaf,
};
use crate::am::utility::{
    defer_derived_begin, defer_derived_drain, rebind_read, rebind_rebuilt, refresh_deferred_derived, wake_built_index,
    wake_reindex_begin, wake_reindex_end,
};
use crate::am::utility_ddl::{check_brin_violation, derived_ddl_dispatch};
use crate::common::{
    INVALID_OID, TABLE_ERR_EVENT_TRIGGER_PROTOCOL, TABLE_ERR_FEATURE_NOT_SUPPORTED, raise_pg_err, tbl_pg_void,
};
use crate::f2::leaf::{sift_cache_discard_all, sift_index_retirement_begin, sift_tbl_is_table};
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_col_api::HostRelId;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::sys::pg::{ParamListInfoData, PlannedStmt, QueryCompletion, QueryEnvironment};
use sift_table_am::utility::resolve_rewrite_source;
#[derive(Copy, Clone, Debug)]
struct UtilityState {
    rewriting: bool,
    vacuum_full_rewrite: bool,
    prepared_drop: *const c_void,
}
impl Default for UtilityState {
    fn default() -> Self {
        Self { rewriting: false, vacuum_full_rewrite: false, prepared_drop: ptr::null() }
    }
}
sift_pg_base::pg_backend_local! {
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
pub fn rewrite_source_impl(rel: &sift_abi::HostRel) -> Result<u32, SiftError> {
    let rewriting = UTIL_STATE.with(|c| c.borrow().rewriting);
    if !rewriting {
        return Ok(INVALID_OID);
    }
    let name = crate::f2::leaf_fast::relation_name(rel);
    let rel_ns = crate::f2::leaf_fast::relation_namespace(rel);
    let Some(HostRelId(cand)) = resolve_rewrite_source(true, name, rel_ns, |HostRelId(id)| {
        let nsp = crate::f2::pg::rel_namespace(id).map(|value| value as u64).ok()? as u32;
        let is_sift = crate::f2::pg::is_sift_table(id).map(|value| value as u64).ok()? != 0;
        Some((nsp, is_sift))
    }) else {
        return Ok(INVALID_OID);
    };
    Ok(cand)
}
pub extern "C" fn sift_check_alter_table_deps(
    parse: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
    named: u32,
    lock: c_int,
) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            if named == INVALID_OID {
                return Ok(());
            }
            let Some(node) = parse else {
                return Ok(());
            };
            check_alter_deps_leaf(node, named, lock)
        })
    };
}
pub extern "C" fn sift_tbl_derived_ddl_entry(fcinfo: Option<&sift_abi::HostCallInfo>) {
    let Some(fcinfo) = fcinfo else { return };
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let prepared_drop = UTIL_STATE.with(|c| c.borrow().prepared_drop);
            let not_evtrig = derived_ddl_dispatch(fcinfo, PgRef::from_raw(prepared_drop.cast()))?;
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
struct UtilityFinallyGuard<'a> {
    prev_workers: c_int,
    prev_state: UtilityState,
    wake_reindex: bool,
    defer_derived: bool,
    deferred_out: &'a mut Vec<u32>,
}
impl Drop for UtilityFinallyGuard<'_> {
    fn drop(&mut self) {
        if self.defer_derived {
            *self.deferred_out = defer_derived_drain();
        }
        if self.wake_reindex {
            wake_reindex_end();
        }
        crate::f2::leaf_fast::set_vacuum_workers(self.prev_workers);
        UTIL_STATE.with(|c| *c.borrow_mut() = self.prev_state);
    }
}
pub extern "C" fn sift_tbl_utility_run_entry(
    pstmt: Option<PgRef<'_, PlannedStmt>>,
    parse: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
    query: Option<PgRef<'_, c_char>>,
    readonly: bool,
    context: c_int,
    params: Option<PgRef<'_, ParamListInfoData>>,
    env: Option<PgRef<'_, QueryEnvironment>>,
    dest: Option<PgRef<'_, sift_abi::PgNode>>,
    qc: Option<PgRef<'_, QueryCompletion>>,
) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let pre = run_prepare_leaf(parse)?;
            let rebuilt = rebind_read(pre.reindex)?;
            let brin = brin_check_leaf(parse)?;
            let relname = (!brin.relname.is_null()).then(|| core::ffi::CStr::from_ptr(brin.relname));
            check_brin_violation(brin.violation, relname)?;
            run_before_leaf(parse, &pre)?;
            let wake_reindex = pre.reindex && wake_reindex_begin();
            let defer_derived = pre.is_table_rebuild && defer_derived_begin();
            let mut deferred_derived: Vec<u32> = Vec::new();
            {
                let prev_workers = crate::f2::leaf_fast::vacuum_workers();
                let prev_state = UTIL_STATE.with(|c| *c.borrow());
                let _guard = UtilityFinallyGuard {
                    prev_workers,
                    prev_state,
                    wake_reindex,
                    defer_derived,
                    deferred_out: &mut deferred_derived,
                };
                crate::f2::leaf_fast::set_vacuum_workers(pre.vacuum_parallel);
                UTIL_STATE.with(|c| {
                    let mut s = c.borrow_mut();
                    s.rewriting = prev_state.rewriting || pre.rewrites_tables;
                    s.prepared_drop = pre.drop_ptr;
                    s.vacuum_full_rewrite = prev_state.vacuum_full_rewrite || pre.is_vacuum_full;
                });
                crate::f2::pg::utility_next(
                    pstmt.as_ptr(),
                    query.as_ptr(),
                    params.as_ptr(),
                    env.as_ptr(),
                    dest.as_ptr().cast(),
                    qc.as_ptr(),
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
pub extern "C" fn sift_tbl_wake_oids(oids: Option<PgRef<'_, u32>>, n: c_int) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            for &oid in crate::guard::opt_slice(oids.as_ptr(), n.max(0) as usize) {
                wake_built_index(oid)?;
            }
            Ok(())
        })
    };
}
fn run_before_leaf(
    parse: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>>,
    pre: &CUtilityPreInfo,
) -> Result<(), SiftError> {
    let parse_ptr = parse.map_or(ptr::null_mut(), |p| p.as_ptr().cast::<c_void>());
    let inh = if !pre.relids.is_null() { make_inh_alter(parse)? } else { None };
    unsafe {
        if pre.reindex || pre.is_concurrent_drop_index {
            sift_index_retirement_begin();
        }
        if let Some(p) = parse
            && pre.named != INVALID_OID
        {
            check_alter_deps_leaf(p, pre.named, pre.lock)?;
        }
        crate::col_am::lock::sift_rs_col_prepare_connect(parse)?;
        for (id, ops) in sift_pg_base::pg::ast::list_iter_oid(pre.relids.cast())
            .zip(sift_pg_base::pg::ast::list_iter_ptr::<c_void>(pre.formats.cast()))
        {
            let s = if id == pre.named { parse_ptr } else { inh.as_ptr().cast() };
            if sift_pg_base::pg::borrow::PgRef::from_raw(s.cast())
                .is_some_and(|node| crate::f2::leaf::utility_tag(node) == 1)
            {
                let r = crate::f2::pg::open_relation(id, 0)?;
                let res = crate::f2::pg::ddl_before(ops.cast(), r, s.cast());
                let _ = crate::f2::pg::close_relation(r, 0);
                res?;
            }
        }
    }
    if pre.is_nonconcurrent_drop {
        prepare_drop_indexes_leaf(parse, None)?;
    }
    Ok(())
}
fn check_part_pub_leaf(child_rv: PgRef<'_, sift_pg_sys::pg::RangeVar>) -> Result<(), SiftError> {
    let cid = crate::f2::pg::range_oid(child_rv.as_ptr().cast())?;
    if cid == INVALID_OID {
        return Ok(());
    }
    let r = crate::f2::pg::open_relation(cid, 0)?;
    let res = (|| -> Result<(), SiftError> {
        unsafe {
            if sift_tbl_is_table(r) {
                if has_brin_idx(&*r)? {
                    let n = crate::f2::leaf_fast::relation_name(&*r);
                    return Err(raise_pg_err(
                        TABLE_ERR_FEATURE_NOT_SUPPORTED,
                        &format!("BRIN indexes are not supported on sift_table \"{n}\""),
                        None,
                        Some("Drop the BRIN index from the partitioned table or use a B-tree index."),
                    ));
                }
                crate::f2::pg::check_publication(r)?;
            }
        }
        Ok(())
    })();
    let _ = crate::f2::pg::close_relation(r, 0);
    res
}
fn run_after_leaf(
    parse: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>>,
    pre: &CUtilityPreInfo,
) -> Result<(), SiftError> {
    let parse_ptr = parse.map_or(ptr::null_mut(), |p| p.as_ptr().cast::<c_void>());
    let inh = if !pre.relids.is_null() { make_inh_alter(parse)? } else { None };
    unsafe {
        if let Some(node) = parse {
            let tag = crate::f2::leaf::utility_tag(node);
            if tag == 3 {
                let cr = core::ptr::with_exposed_provenance_mut::<u8>(crate::f2::ast::create_partition(node)? as usize);
                if let Some(rv) = PgRef::from_raw(cr.cast()) {
                    check_part_pub_leaf(rv)?;
                }
            } else if tag == 1 {
                let info = crate::f2::ast::alter_stmt(node)?;
                for item in sift_pg_base::pg::ast::list_iter_ptr::<sift_pg_sys::pg::Node>(info.commands.cast())
                    .filter_map(|p| sift_pg_base::pg::borrow::PgRef::from_raw(p))
                {
                    let ci = crate::f2::ast::alter_command(item)?;
                    if ci.kind == 9
                        && let Some(rv) = PgRef::from_raw(ci.partition.cast())
                    {
                        check_part_pub_leaf(rv)?;
                    }
                }
            }
        }
        if pre.is_discard_all {
            sift_cache_discard_all();
        }
        for (id, fallback_ops) in sift_pg_base::pg::ast::list_iter_oid(pre.relids.cast())
            .zip(sift_pg_base::pg::ast::list_iter_ptr::<c_void>(pre.formats.cast()))
        {
            let s = if id == pre.named { parse_ptr } else { inh.as_ptr().cast() };
            let r = crate::f2::pg::open_relation(id, 0)?;
            let ops = if sift_tbl_is_table(r) { crate::f2::pg::format_ops(r)? } else { fallback_ops.cast() };
            let res = crate::f2::pg::ddl_after(ops, r, s.cast());
            let _ = crate::f2::pg::close_relation(r, 0);
            res?;
        }
    }
    Ok(())
}
