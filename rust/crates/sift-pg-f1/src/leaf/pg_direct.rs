//! Direct `sift-pg-sys` and `sift-pg-base::pg` implementations replacing C leaf wrappers
//! for `sift-pg-f1`.

use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::{HostF1Log, HostIndexOptInfo, HostPlannerInfo, HostRel, HostSnap, PgTupleDesc, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgRef, PgSet};
use sift_pg_base::pg::externs as pg_externs;
use sift_pg_base::sys as pg_sys;
use sift_pg_sys::pg::{Expr, IndexPath, Node, RestrictInfo, TargetEntry};
pub(crate) fn reader_attname(desc: &PgTupleDesc, attno: i32) -> &CStr {
    unsafe {
        let natts = pg_sys::pg_tupdesc_natts(ptr::from_ref(desc).cast());
        assert!(attno >= 1 && attno <= natts, "attribute number {attno} out of range (natts={natts})");
        let attr = pg_sys::pg_tupdesc_full_attr(ptr::from_ref(desc).cast(), (attno - 1) as usize);
        let name = &*attr.byte_add(pg_sys::pg_layout().att_name).cast::<sift_pg_sys::pg::NameData>();
        CStr::from_ptr(name.data.as_ptr())
    }
}
pub(crate) fn attname(rel: &HostRel, attno: i16) -> &CStr {
    reader_attname(unsafe { &*pg_sys::pg_relation_desc(rel.as_ptr().cast()).cast() }, i32::from(attno))
}
pub(crate) fn pseudoconstant(ri: &RestrictInfo) -> (Option<PgRef<'_, Expr>>, PgSet<'_>, bool) {
    unsafe {
        let ri = ptr::from_ref(ri).cast();
        (
            PgRef::from_raw(pg_sys::pg_rinfo_clause(ri).cast()),
            PgSet::from_raw(pg_sys::pg_rinfo_required_relids(ri).cast()),
            pg_sys::pg_rinfo_pseudoconstant(ri),
        )
    }
}
pub(crate) fn resname(te: &TargetEntry) -> (Option<PgRef<'_, Expr>>, Option<&CStr>) {
    unsafe {
        let te = ptr::from_ref(te).cast();
        let name = pg_sys::pg_tle_resname(te);
        (PgRef::from_raw(pg_sys::pg_tle_expr(te).cast()), (!name.is_null()).then(|| CStr::from_ptr(name.cast())))
    }
}
pub(crate) fn tomb_append_many(
    rel: &HostRel,
    log: &HostF1Log,
    ents: &[crate::track::SiftTombC],
) -> Result<(), SiftError> {
    let n = i32::try_from(ents.len()).map_err(|_| SiftError::invariant("too many tombstone entries"))?;
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::tomb::page_access::sift_tomb_append_many(
                rel,
                &mut *log.as_ptr().cast(),
                sift_pg_base::pg::borrow::PgRef::from_raw(ents.as_ptr()),
                n,
            )
        })
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) a_inval_counter() -> u64 => sift_pg_sys::pg::SharedInvalidMessageCounter;
    pub(crate) reader_xmin(src: &HostSnap) -> (u32, i64) => (pg_sys::pg_snap_xmin(src.as_ptr().cast()), src.as_ptr().byte_add(pg_sys::pg_layout().snap_type).cast::<i32>().read() as i64);
    pub(crate) relation_uses_local_buffers(rel: &HostRel) -> bool => pg_sys::pg_pg_class_persistence(pg_sys::pg_relation_class(rel.as_ptr().cast())) == b't';
    #[cfg(feature = "testing")]
    pub(crate) scan_get_current_statement_start_timestamp() -> (i64, usize) => { let top = pg_externs::TopMemoryContext; (sift_pg_sys::pg::GetCurrentStatementStartTimestamp(), pg_externs::MemoryContextMemAllocated(top, true)) };
    pub(crate) recovery_in_progress() -> u64 => u64::from(pg_externs::RecoveryInProgress());
    pub(crate) indisvalid(rel: &HostRel) -> bool => pg_sys::pg_pg_index_isvalid(pg_sys::pg_relation_index(rel.as_ptr().cast()));
    pub(crate) get_top_transaction_id_if_any() -> u64 => sift_pg_sys::pg::GetTopTransactionIdIfAny() as u64;
    pub(crate) get_current_statement_start_timestamp() -> u64 => sift_pg_sys::pg::GetCurrentStatementStartTimestamp() as u64;

    pub(crate) datum_get_int16(ty: u64, datum: u64) -> u64 => match ty as u32 { sift_abi::pg::INT2OID => i64::from(datum as i16) as u64, sift_abi::pg::INT4OID => i64::from(datum as i32) as u64, _ => datum };
}

sift_pg_base::pg_try_res_fns! {
    pub(crate) maint_release_buffer(buf:i64) -> () => { if buf as c_int != 0 {sift_pg_sys::pg::ReleaseBuffer(buf as c_int);} };
    pub(crate) get_element_type(rtd: u32) -> u32 => sift_pg_sys::pg::get_element_type(rtd);
    pub(crate) get_opclass_family(ropc: u32) -> u32 => sift_pg_sys::pg::get_opclass_family(ropc);
    pub(crate) get_op_opfamily_strategy(opno: u32, ropf: u32) -> u32 => pg_externs::get_op_opfamily_strategy(opno, ropf) as u32;
    pub(crate) progress_increment(param: i32, delta: i64) -> () => sift_pg_sys::pg::pgstat_progress_parallel_incr_param(param, delta);
    pub(crate) progress_update(param: i32, value: i64) -> () => sift_pg_sys::pg::pgstat_progress_update_param(param, value);
    pub(crate) index_get_relation(indexoid: u64, flag: bool) -> u64 => sift_pg_sys::pg::IndexGetRelation(indexoid as u32, flag) as u64;
    pub(crate) col_maint_tick(indexoid: u64, dirty_rows: i64) -> () => crate::store::eng_tbl::sift_col_maint_tick(indexoid as u32, dirty_rows);

    pub(crate) col_track_index_live(indexoid: u64) -> u64 => u64::from(sift_pg_col::am::connection_api::sift_col_track_index_live(indexoid as u32));
    pub(crate) col_index_oid_engine(value2: u32) -> u32 => u32::from(sift_pg_col::am::index_api::sift_col_index_oid_engine(value2));
    pub(crate) col_merge_writer_budget(workers: i32) -> u64 => crate::maint::maintenance_exports::sift_col_merge_writer_budget(workers) as u64;
    pub(crate) unlock_release_buffer(buf: i64) -> () => { if (buf as c_int) != 0 { sift_pg_sys::pg::UnlockReleaseBuffer(buf as c_int); } };
}

#[derive(Clone, Copy, Default)]
pub(crate) struct NodeInfo<'a>(
    pub i32,
    pub u32,
    pub u32,
    pub Option<PgRef<'a, Node>>,
    pub bool,
    pub bool,
    pub u64,
    pub i32,
    pub i32,
    pub i32,
);
impl<'a> NodeInfo<'a> {
    pub fn args(self) -> PgListRef<'a, Node> {
        self.3.and_then(PgRef::list).unwrap_or(PgListRef::NIL)
    }
}
pub(crate) fn inspect_node(node: Option<PgRef<'_, Node>>) -> Result<NodeInfo<'_>, SiftError> {
    unsafe {
        let Some(node) = node else { return Ok(Default::default()) };
        let ptr = node.as_ptr();
        let l = pg_sys::pg_layout();
        let tag = sift_pg_base::pg::ast::node_tag(ptr.cast());
        let kind = match tag {
            t if t == l.t_opexpr => 1,
            t if t == l.t_scalararrayopexpr => 2,
            t if t == l.t_nulltest => 3,
            t if t == l.t_const => 4,
            t if t == l.t_var => 5,
            t if t == l.t_relabeltype => 6,
            t if t == l.t_boolexpr => 7,
            t if t == l.t_list => 8,
            t if t == l.t_indexpath => 9,
            t if t == l.t_restrictinfo => 10,
            t if t == l.t_param => 11,
            _ => -1,
        };
        let (mut v1, mut v2, mut p2, mut f1, mut f2, mut v3, mut n2, mut n3, mut n4) =
            (0u32, 0u32, ptr::null_mut::<Node>(), false, false, 0u64, 0i32, 0i32, 0i32);
        match kind {
            1 | 2 => {
                v1 = if kind == 1 { pg_sys::pg_op_no(ptr.cast()) } else { pg_sys::pg_saop_opno(ptr.cast()) };
                v2 = if kind == 1 {
                    pg_sys::pg_op_inputcollid(ptr.cast())
                } else {
                    pg_sys::pg_saop_inputcollid(ptr.cast())
                };
                p2 = if kind == 1 {
                    pg_sys::pg_op_args(ptr.cast()).cast()
                } else {
                    pg_sys::pg_saop_args(ptr.cast()).cast()
                };
                f1 = kind == 2 && pg_sys::pg_saop_use_or(ptr.cast());
                if v2 != 0 {
                    let mut eb = SiftErrBuf::default();
                    let det = pg_externs::sift_f2e_pg_collation_deterministic(v2, &mut eb);
                    if eb.status != 0 {
                        return Err(crate::common::err_from_buf(SiftStatus::from_u32(eb.status), &eb));
                    }
                    f2 = det;
                }
            }
            3 => {
                p2 = pg_sys::pg_null_arg(ptr.cast()).cast();
                f1 = pg_sys::pg_null_row(ptr.cast());
                f2 = pg_sys::pg_null_test(ptr.cast()) == l.is_null;
            }
            4 => {
                v1 = pg_sys::pg_const_type(ptr.cast());
                v3 = pg_sys::pg_const_value(ptr.cast()) as u64;
                f1 = pg_sys::pg_const_isnull(ptr.cast());
            }
            5 => {
                n2 = pg_sys::pg_var_no(ptr.cast());
                n3 = pg_sys::pg_var_attno(ptr.cast()) as i32;
                n4 = pg_sys::pg_var_levelsup(ptr.cast()) as i32;
                v1 = pg_sys::pg_var_type(ptr.cast());
            }
            6 | 7 | 10 => {
                p2 = match kind {
                    6 => pg_sys::pg_relabel_arg(ptr.cast()).cast(),
                    7 => pg_sys::pg_bool_args(ptr.cast()).cast(),
                    _ => pg_sys::pg_rinfo_clause(ptr.cast()).cast(),
                };
                v1 = if kind == 6 { pg_sys::pg_relabel_resulttype(ptr.cast()) } else { 0 };
                f1 = kind == 7 && pg_sys::pg_bool_op(ptr.cast()) == l.and_expr;
                f2 = kind == 7 && pg_sys::pg_bool_op(ptr.cast()) == l.or_expr;
            }
            _ => {}
        }

        Ok(NodeInfo(kind, v1, v2, PgRef::from_raw(p2), f1, f2, v3, n2, n3, n4))
    }
}

pub(crate) struct F1PathInfo<'a> {
    pub index: &'a HostIndexOptInfo,
    pub clauses: PgListRef<'a, Node>,
    pub order: PgListRef<'a, Node>,
    pub columns: PgIntList<'a>,
    pub keys: PgListRef<'a, Node>,
    pub outer: PgSet<'a>,
    pub scan: bool,
    pub only: bool,
    pub direction: i32,
    pub total: f64,
}
pub(crate) fn path_info(path: &IndexPath) -> F1PathInfo<'_> {
    unsafe {
        let ptr = ptr::from_ref(path);
        let l = pg_sys::pg_layout();
        let (ip, path) = (ptr.cast::<pg_sys::IndexPath>(), ptr.cast::<pg_sys::Path>());
        let param = pg_sys::pg_path_param(path);
        let req_outer = if param.is_null() { ptr::null_mut() } else { pg_sys::pg_param_outer(param).cast() };
        let ptype = pg_sys::pg_path_type(path);
        F1PathInfo {
            index: &*pg_sys::pg_idxpath_indexinfo(ip).cast(),
            clauses: PgListRef::from_raw(pg_sys::pg_idxpath_indexclauses(ip).cast()),
            order: PgListRef::from_raw(pg_sys::pg_idxpath_indexorderbys(ip).cast()),
            columns: PgIntList::from_raw(pg_sys::pg_idxpath_indexorderbycols(ip).cast()),
            keys: PgListRef::from_raw(pg_sys::pg_path_keys(path).cast()),
            outer: PgSet::from_raw(req_outer),
            scan: ptype == l.t_indexscan,
            only: ptype == l.t_indexonlyscan,
            direction: pg_sys::pg_idxpath_indexscandir(ip),
            total: pg_sys::pg_path_total(path),
        }
    }
}
pub(crate) struct F1PlannerInfo<'a> {
    pub targets: PgListRef<'a, Node>,
    pub join: Option<PgRef<'a, Node>>,
    pub having: Option<PgRef<'a, Node>>,
    pub quals: Option<PgRef<'a, Node>>,
    pub from: PgListRef<'a, Node>,
    pub unplanned_parent: bool,
    pub aggregates: bool,
    pub simple_order: bool,
    pub topn: bool,
    pub subquery_or_rls: bool,
}
pub(crate) fn query_info(planner: &HostPlannerInfo) -> F1PlannerInfo<'_> {
    unsafe {
        let root = ptr::from_ref(planner).cast::<pg_sys::PlannerInfo>();
        let q = pg_sys::pg_planner_parse(root);
        let parent = pg_sys::pg_planner_parent(root);
        let jt = pg_sys::pg_query_jointree(q);
        let (jt_quals, jt_from) = if jt.is_null() {
            (ptr::null_mut(), ptr::null_mut())
        } else {
            (pg_sys::pg_from_quals(jt).cast(), pg_sys::pg_from_list(jt).cast())
        };
        let (group, gsets, dist, sort) = (
            pg_sys::pg_query_group_clause(q),
            pg_sys::pg_query_grouping_sets(q),
            pg_sys::pg_query_distinct_clause(q),
            pg_sys::pg_query_sort_clause(q),
        );
        let has_wf = pg_sys::pg_query_has_window_funcs(q);
        let has_agg_like =
            pg_sys::pg_query_has_aggs(q) || !group.is_null() || !gsets.is_null() || !dist.is_null() || has_wf;
        let simple_order = group.is_null() && gsets.is_null() && dist.is_null() && !has_wf && sort.is_null();
        let has_topn = !sort.is_null()
            && (!pg_sys::pg_query_limit_count(q).is_null() || !pg_sys::pg_query_limit_offset(q).is_null());
        let has_sub_or_rls = pg_sys::pg_query_has_sub_links(q) || pg_sys::pg_query_has_row_security(q);
        F1PlannerInfo {
            targets: PgListRef::from_raw(pg_sys::pg_query_target_list(q).cast()),
            join: PgRef::from_raw(jt.cast()),
            having: PgRef::from_raw(pg_sys::pg_query_having_qual(q).cast()),
            quals: PgRef::from_raw(jt_quals),
            from: PgListRef::from_raw(jt_from),
            unplanned_parent: !parent.is_null() && pg_sys::pg_planner_rels(parent).is_null(),
            aggregates: has_agg_like,
            simple_order,
            topn: has_topn,
            subquery_or_rls: has_sub_or_rls,
        }
    }
}
sift_pg_base::pg_try_res_fns! {
    pub(crate) get_base_type(typid: u64) -> u64 => u64::from(sift_pg_agg_exec::abi::pg_sys::getBaseType(typid as u32));
}
