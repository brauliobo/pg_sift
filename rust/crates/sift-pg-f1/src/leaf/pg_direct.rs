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
        let td = ptr::from_ref(desc).cast::<sift_pg_sys::pg::TupleDescData>().cast_mut();
        assert!(attno >= 1 && attno <= (*td).natts, "attribute number {attno} out of range (natts={})", (*td).natts);
        CStr::from_ptr((*sift_pg_sys::pg::TupleDescAttr(td, (attno - 1) as usize)).attname.data.as_ptr())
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
    pub(crate) safe a_inval_counter() -> u64 => sift_pg_sys::pg::SharedInvalidMessageCounter;
    pub(crate) safe reader_xmin(src: &HostSnap) -> (u32, i64) => {
        let snap = &*src.as_ptr().cast::<sift_pg_sys::pg::SnapshotData>();
        (snap.xmin, i64::from(snap.snapshot_type.0))
    };
    pub(crate) safe relation_uses_local_buffers(rel: &HostRel) -> bool => pg_sys::pg_pg_class_persistence(pg_sys::pg_relation_class(rel.as_ptr().cast())) == b't';
    #[cfg(feature = "testing")]
    pub(crate) safe scan_get_current_statement_start_timestamp() -> (i64, usize) => { let top = pg_externs::TopMemoryContext; (sift_pg_sys::pg::GetCurrentStatementStartTimestamp(), pg_externs::MemoryContextMemAllocated(top, true)) };
    pub(crate) safe recovery_in_progress() -> u64 => u64::from(pg_externs::RecoveryInProgress());
    pub(crate) safe indisvalid(rel: &HostRel) -> bool => pg_sys::pg_pg_index_isvalid(pg_sys::pg_relation_index(rel.as_ptr().cast()));
    pub(crate) safe get_top_transaction_id_if_any() -> u64 => sift_pg_sys::pg::GetTopTransactionIdIfAny() as u64;
    pub(crate) safe get_current_statement_start_timestamp() -> u64 => sift_pg_sys::pg::GetCurrentStatementStartTimestamp() as u64;

    pub(crate) safe datum_get_int16(ty: u64, datum: u64) -> u64 => match ty as u32 { sift_abi::pg::INT2OID => i64::from(datum as i16) as u64, sift_abi::pg::INT4OID => i64::from(datum as i32) as u64, _ => datum };
}

sift_pg_base::pg_try_res_fns! {
    pub(crate) safe maint_release_buffer(buf:i64) -> () => { if buf as c_int != 0 {sift_pg_sys::pg::ReleaseBuffer(buf as c_int);} };
    pub(crate) safe get_element_type(rtd: u32) -> u32 => sift_pg_sys::pg::get_element_type(rtd);
    pub(crate) safe get_opclass_family(ropc: u32) -> u32 => sift_pg_sys::pg::get_opclass_family(ropc);
    pub(crate) safe get_op_opfamily_strategy(opno: u32, ropf: u32) -> u32 => pg_externs::get_op_opfamily_strategy(opno, ropf) as u32;
    pub(crate) safe progress_increment(param: i32, delta: i64) -> () => sift_pg_sys::pg::pgstat_progress_parallel_incr_param(param, delta);
    pub(crate) safe progress_update(param: i32, value: i64) -> () => sift_pg_sys::pg::pgstat_progress_update_param(param, value);
    pub(crate) safe index_get_relation(indexoid: u64, flag: bool) -> u64 => sift_pg_sys::pg::IndexGetRelation(indexoid as u32, flag) as u64;
    pub(crate) safe col_maint_tick(indexoid: u64, dirty_rows: i64) -> () => crate::store::eng_tbl::sift_col_maint_tick(indexoid as u32, dirty_rows);

    pub(crate) safe col_track_index_live(indexoid: u64) -> u64 => u64::from(sift_pg_col::am::connection_api::sift_col_track_index_live(indexoid as u32));
    pub(crate) safe col_index_oid_engine(value2: u32) -> u32 => u32::from(sift_pg_col::am::index_api::sift_col_index_oid_engine(value2));
    pub(crate) safe col_merge_writer_budget(workers: i32) -> u64 => crate::maint::maintenance_exports::sift_col_merge_writer_budget(workers) as u64;
    pub(crate) safe unlock_release_buffer(buf: i64) -> () => { if (buf as c_int) != 0 { sift_pg_sys::pg::UnlockReleaseBuffer(buf as c_int); } };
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
    pub(crate) safe get_base_type(typid: u64) -> u64 => u64::from(sift_pg_agg_exec::abi::pg_sys::getBaseType(typid as u32));
    pub(crate) safe buffer_schema(index: &HostRel) -> *mut sift_abi::handles::SiftColSchema => (*sift_pg_col::am::index_api::sift_col_rel(index.as_ptr()).cast::<sift_pg_col::am::index_options::CSiftColRel>()).schema.cast();
    pub(crate) sort_datum_put(len: u64, rec: *const core::ffi::c_void, ts: *mut sift_pg_sys::pg::Tuplesortstate) -> () => {
        let (n, hdr) = (len as usize, sift_pg_sys::pg::VARHDRSZ as usize);
        let d = sift_pg_sys::pg::palloc(hdr + n);
        sift_pg_sys::pg::SET_VARSIZE(d, hdr + n);
        if n > 0 && !rec.is_null() {
            sift_pg_base::guard::opt_slice_mut(d.cast::<u8>(), hdr + n)[hdr..hdr + n]
                .copy_from_slice(sift_pg_base::guard::opt_slice(rec.cast::<u8>(), n));
        }
        sift_pg_sys::pg::tuplesort_putdatum(ts, d as usize, false);
        sift_pg_sys::pg::pfree(d);
    };
    pub(crate) safe tuplesort_getdatum(ts: &mut sift_pg_sys::pg::Tuplesortstate) -> (u64, *mut u8, u64) => {
        let (mut d, mut isnull) = (0usize, false);
        if sift_pg_sys::pg::tuplesort_getdatum(ts, true, true, &mut d, &mut isnull, ptr::null_mut()) {
            let rec = d as *mut u8;
            let l = sift_pg_sys::pg::VARSIZE_ANY_EXHDR(rec.cast());
            let copy = sift_pg_sys::pg::palloc(l.max(1)).cast::<u8>();
            if l > 0 { sift_pg_base::guard::copy_opt(sift_pg_sys::pg::VARDATA_ANY(rec.cast()).cast::<u8>(), copy, l); }
            sift_pg_sys::pg::pfree(rec.cast());
            (1, copy, l as u64)
        } else { (0, ptr::null_mut(), 0) }
    };
    pub(crate) safe cbatch_create(cx: &sift_abi::HostMemCtx, schema: &sift_abi::handles::SiftColSchema) -> *mut sift_abi::handles::SiftColBatch => crate::core::batch::sift_cbatch_create(cx.as_ptr(), ptr::from_ref(schema).cast()).cast();
    pub(crate) safe cbatch_reset(ptr: &mut sift_abi::handles::SiftColBatch, sb: u64) -> () => crate::core::batch::sift_cbatch_reset(ptr::from_mut(ptr).cast(), sb as u32);
    pub(crate) safe cbatch_mark_dead(ptr: &mut sift_abi::handles::SiftColBatch, keys: &[u64]) -> () => crate::core::batch_dead::sift_cbatch_mark_dead(ptr::from_mut(ptr).cast::<sift_pg_col::host::types::SiftColBatchC>().as_mut(), keys.first(), keys.len() as c_int);
    pub(crate) safe check_pending_slots() -> () => ();
    pub(crate) safe count_page_rows(heap: &HostRel, blkno: u64, strat: Option<&mut sift_pg_sys::pg::BufferAccessStrategyData>) -> u64 => {
        let buf = sift_pg_sys::pg::ReadBufferExtended(heap.as_ptr().cast(), sift_pg_sys::pg::ForkNumber::MAIN_FORKNUM, blkno as u32, sift_pg_sys::pg::ReadBufferMode::RBM_NORMAL, strat.map_or(ptr::null_mut(), ptr::from_mut));
        sift_pg_sys::pg::LockBuffer(buf, sift_pg_sys::pg::BufferLockMode::BUFFER_LOCK_SHARE);
        let page = sift_pg_sys::pg::BufferGetPage(buf);
        let bytes = sift_pg_base::guard::opt_slice(page.cast::<u8>(), sift_abi::pg::BLCKSZ);
        let hdr = page.cast::<sift_pg_sys::pg::PageHeaderData>();
        let mut rows = 0u64;
        if (*hdr).pd_upper != 0 {
            let maxoff = (usize::from((*hdr).pd_lower).saturating_sub(24) / 4) as u16;
            for off in 1..=maxoff {
                let lp = *sift_pg_sys::pg::PageGetItemId(page, off);
                let lo = lp.lp_off() as usize;
                if lp.lp_flags() == 1 && lo + size_of::<sift_pg_sys::pg::HeapTupleHeaderData>() <= bytes.len() && ((*bytes[lo..].as_ptr().cast::<sift_pg_sys::pg::HeapTupleHeaderData>()).t_infomask & 0x0800) != 0 { rows += 1; }
            }
        }
        sift_pg_sys::pg::UnlockReleaseBuffer(buf);
        rows
    };
    pub(crate) safe batch(fill: &mut sift_abi::handles::SiftColFill, ptr: &mut sift_abi::handles::SiftColBatch) -> () => {
        if let Some(f) = (*ptr::from_mut(fill).cast::<sift_pg_col::host::types::SiftColFillC>()).batch { f(ptr::from_mut(fill).cast(), ptr::from_mut(ptr).cast()); }
    };
    pub(crate) stamp(ptr: *mut core::ffi::c_void, fill: *const sift_abi::handles::SiftColFill, idx: i64) -> *mut sift_abi::ffi::CSiftConnStamp => {
        if let Some(f) = (*fill.cast::<sift_pg_col::host::types::SiftColFillC>()).stamp {
            ptr::write(ptr.cast(), f(fill.cast(), idx as c_int));
        }
        ptr.cast()
    };
    pub(crate) scope_stamp(ptr: *mut core::ffi::c_void, fill: *const sift_abi::handles::SiftColFill, scope: i64, journal: i64) -> *mut sift_abi::ffi::CSiftConnStamp => {
        if let Some(f) = (*fill.cast::<sift_pg_col::host::types::SiftColFillC>()).scope_stamp {
            ptr::write(ptr.cast(), f(fill.cast(), scope as c_int, journal as c_int));
        }
        ptr.cast()
    };
    pub(crate) safe ixscan_next_slot(ix: &mut sift_abi::handles::SiftIxScan) -> *mut core::ffi::c_void => {
        let sl = sift_pg_col::am::tramps::sift_ixscan_next_slot(ptr::from_mut(ix).cast::<sift_pg_col::admin::CSiftIxScan>().as_mut());
        if sift_pg_sys::pg::InterruptPending != 0 { sift_pg_sys::pg::ProcessInterrupts(); }
        sl.cast()
    };
    pub(crate) scan_key_entry_initialize(flag: bool, pr: i64, collation: u64, eq: u64, value: u64, value2: u64, ptr: *mut u64, num: i64, ix: *mut sift_abi::handles::SiftIxScan) -> () => {
        let mut skey = core::mem::MaybeUninit::<sift_pg_sys::pg::ScanKeyData>::zeroed();
        if !flag {
            sift_pg_sys::pg::ScanKeyEntryInitialize(skey.as_mut_ptr(), 0, pr as i16, 3, 0, collation as u32, eq as u32, value as usize);
        } else {
            let (mut len, mut byval, mut align) = (0i16, false, 0 as core::ffi::c_char);
            sift_pg_sys::pg::get_typlenbyvalalign(value2 as u32, &mut len, &mut byval, &mut align);
            let arr = sift_pg_sys::pg::construct_array(ptr.cast(), num as c_int, value2 as u32, c_int::from(len), byval, align);
            sift_pg_sys::pg::ScanKeyEntryInitialize(skey.as_mut_ptr(), 0x0020, pr as i16, 3, value2 as u32, collation as u32, eq as u32, arr as usize);
        }
        sift_pg_col::am::tramps::sift_ixscan_rescan(ix.cast(), skey.as_mut_ptr());
    };
    pub(crate) safe seg_index_open(ptr: &HostRel, btree: u64, key: i64) -> (u64, i64, u64) => {
        let idx = sift_pg_sys::pg::index_open(btree as u32, sift_pg_sys::pg::AccessShareLock as c_int);
        let ind = &*(*idx).rd_index;
        let keys = sift_pg_base::guard::opt_slice(ind.indkey.values.as_ptr(), ind.indnkeyatts.max(0) as usize);
        let pos = keys.iter().rposition(|&k| k == key as i16).map_or(0i64, |j| (j + 1) as i64);
        sift_pg_sys::pg::index_close(idx, sift_pg_sys::pg::NoLock as c_int);
        let parent = ptr.as_ptr().cast::<sift_pg_sys::pg::RelationData>();
        let typid = (*sift_pg_sys::pg::TupleDescAttr((*parent).rd_att, (key - 1) as usize)).atttypid;
        (u64::from(typid), pos, u64::from((*parent).rd_id))
    };
    pub(crate) safe col_test_inval(ptr: &HostRel) -> u64 => {
        #[cfg(feature = "testing")]
        {
            unsafe extern "C" { static sift_test_conn_no_horizon: bool; }
            sift_pg_col::pg_prim::sift_col_test_inval(ptr);
            u64::from(sift_test_conn_no_horizon)
        }
        #[cfg(not(feature = "testing"))]
        { let _ = ptr; 0 }
    };
    pub(crate) safe make_string_info() -> *mut sift_abi::ffi::CStringInfoData => {
        let si = sift_pg_sys::pg::palloc(size_of::<sift_pg_sys::pg::StringInfoData>()).cast::<sift_pg_sys::pg::StringInfoData>();
        sift_pg_sys::pg::initStringInfo(si);
        si.cast()
    };
    pub(crate) safe col_int_datum(typid: u64, datum: u64) -> (u64, i64) => match crate::host::sift_col_int_datum(typid as u32, datum as usize) { Some(v) => (1, v), None => (0, 0) };
    pub(crate) safe get_oldest_non_removable_transaction_id() -> u64 => u64::from(sift_pg_sys::pg::GetOldestNonRemovableTransactionId(ptr::null_mut()));
    pub(crate) safe get_top_transaction_id() -> u64 => u64::from(sift_pg_sys::pg::GetTopTransactionId());
    pub(crate) prevent_command_if_read_only(ptr: *const core::ffi::c_char) -> () => {
        sift_pg_sys::pg::PreventCommandIfReadOnly(ptr);
        sift_pg_sys::pg::PreventCommandDuringRecovery(ptr);
    };
    pub(crate) construct_array(ptr: *const u64, num: i64) -> *mut sift_pg_sys::pg::ArrayType => sift_pg_sys::pg::construct_array(ptr.cast_mut().cast(), num as c_int, 25, -1, false, b'i' as core::ffi::c_char);
    pub(crate) safe table_index_fetch_end(ptr: &mut sift_pg_sys::pg::IndexFetchTableData) -> () => {
        if let Some(f) = (*(*(*ptr).rel).rd_tableam).index_fetch_end { f(ptr); }
    };
    pub(crate) safe repair_gate(num: i64) -> () => {
        #[cfg(feature = "testing")]
        { unsafe extern "C" { static sift_test_repair_gate: bool; } if sift_test_repair_gate { crate::store::upd::sift_test_wait(num as c_int); } }
        #[cfg(not(feature = "testing"))]
        let _ = num;
    };
    pub(crate) safe test_inval(ptr: &HostRel) -> () => {
        #[cfg(feature = "testing")]
        sift_pg_col::pg_prim::sift_col_test_inval(ptr);
        #[cfg(not(feature = "testing"))]
        let _ = ptr;
    };
    pub(crate) safe track_wait() -> () => {
        #[cfg(feature = "testing")]
        { unsafe extern "C" { static sift_test_cleanup_gate: bool; } if sift_test_cleanup_gate { crate::store::upd::sift_test_wait(11); } }
    };
    pub(crate) safe quote_literal_cstr(ptr: &HostRel) -> *mut core::ffi::c_char => sift_pg_sys::pg::quote_literal_cstr(sift_pg_col::am::tramps::sift_col_options_row_key(ptr.as_ptr()));
    pub(crate) safe search_sys_cache_exists1(oid: u64) -> u64 => {
        let t = sift_pg_sys::pg::SearchSysCache1(sift_pg_sys::pg::SysCacheIdentifier::RELOID, oid as usize);
        if t.is_null() { 0 } else { sift_pg_sys::pg::ReleaseSysCache(t); 1 }
    };
    pub(crate) safe xact_lock_table_wait(value: u64) -> () => sift_pg_sys::pg::XactLockTableWait(value as u32, ptr::null_mut(), ptr::null_mut(), sift_pg_sys::pg::XLTW_Oper(0));
    pub(crate) safe reset_latch() -> () => {
        sift_pg_sys::pg::ResetLatch(sift_pg_sys::pg::MyLatch);
        if sift_pg_sys::pg::InterruptPending != 0 { sift_pg_sys::pg::ProcessInterrupts(); }
    };
    pub(crate) safe superuser() -> u64 => u64::from(sift_pg_sys::pg::superuser());
    pub(crate) safe table_close(heap: &HostRel) -> () => pg_externs::table_close(heap.as_ptr(), 0);
    pub(crate) safe command_counter_increment() -> () => sift_pg_sys::pg::CommandCounterIncrement();
    pub(crate) safe pop_snapshot() -> () => sift_pg_sys::pg::PopActiveSnapshot();
    pub(crate) safe unregister_snapshot(src: &HostSnap) -> () => pg_externs::UnregisterSnapshot(src.as_ptr());
    pub(crate) safe commit_transaction_command() -> () => sift_pg_sys::pg::CommitTransactionCommand();
    pub(crate) safe conditional_lock_relation_oid(heapoid: u64, num: i64) -> u64 => u64::from(sift_pg_sys::pg::ConditionalLockRelationOid(heapoid as u32, num as c_int));
    pub(crate) safe set_current_statement_start_timestamp() -> () => {
        sift_pg_sys::pg::SetCurrentStatementStartTimestamp();
        sift_pg_sys::pg::StartTransactionCommand();
    };
    pub(crate) safe active_snapshot_set(flag: bool) -> u64 => {
        if flag && sift_pg_sys::pg::ActiveSnapshotSet() { 0 } else { sift_pg_sys::pg::PushActiveSnapshot(sift_pg_sys::pg::GetTransactionSnapshot()); 1 }
    };
    pub(crate) safe maint_segment_cx() -> *mut sift_abi::HostMemCtx => sift_pg_col::pg_prim::sift_mem_allocset_create(pg_externs::CurrentMemoryContext, c"sift_col maintenance segment".as_ptr());
}

pub(crate) mod raw {
    use super::*;
    sift_pg_base::pg_plain_fns! {
        pub(crate) report(elevel: i64, num: i64, msg: *const core::ffi::c_char, ptr: *const core::ffi::c_char, ptr2: *const core::ffi::c_char, err: *mut SiftErrBuf) -> (SiftStatus, ()) => (sift_pg_col::pg_prim::sift_entry_pg_report(elevel as i32, num as i32, msg.cast_mut().cast(), ptr2.cast_mut().cast(), ptr.cast_mut().cast(), err), ());
    }
    sift_pg_base::pg_try_eb_pair_fns! {
        pub(crate) buffer_get_block_number(num: i64, value: u64, value2: u64, ptr: *mut HostRel) -> ((u64, i64), (0, 0)) => {
            let (mut buf, blk, off) = (num as c_int, value as u32, value2 as u16);
            if buf == 0 || sift_pg_sys::pg::BufferGetBlockNumber(buf) != blk {
                if buf != 0 { sift_pg_sys::pg::ReleaseBuffer(buf); }
                buf = sift_pg_sys::pg::ReadBuffer(ptr.cast(), blk);
            }
            sift_pg_sys::pg::LockBuffer(buf, sift_pg_sys::pg::BufferLockMode::BUFFER_LOCK_SHARE);
            let page = sift_pg_sys::pg::BufferGetPage(buf);
            let hdr = page.cast::<sift_pg_sys::pg::PageHeaderData>();
            let maxoff = if usize::from((*hdr).pd_lower) <= 24 { 0u16 } else { ((usize::from((*hdr).pd_lower) - 24) / 4) as u16 };
            let dead = off <= maxoff && (*sift_pg_sys::pg::PageGetItemId(page, off)).lp_flags() == 3;
            sift_pg_sys::pg::LockBuffer(buf, sift_pg_sys::pg::BufferLockMode::BUFFER_LOCK_UNLOCK);
            (u64::from(dead), i64::from(buf))
        };
    }
}

unsafe extern "C" fn dir_mut_cb(
    m: *mut sift_abi::handles::SiftMetaPageData,
    d: *mut sift_abi::handles::SiftDirectoryData,
    _e: *mut core::ffi::c_void,
    a: *mut core::ffi::c_void,
) {
    // SAFETY: `m`, `d`, and `a` are valid pointers passed by `sift_dir_update`.
    unsafe {
        crate::leaf::maintenance_callbacks::sift_rs_b2_cb_void(
            0,
            PgRef::from_raw(m.cast()),
            PgRef::from_raw(d.cast()),
            PgRef::from_raw(a),
            0,
            0,
        );
    }
}

pub(crate) unsafe fn directory_change(
    ptr: &HostRel,
    ma: *mut core::ffi::c_void,
    ic: *mut sift_abi::ffi::CSiftExtent,
    num: i64,
    num2: i64,
    flag: bool,
) -> Result<(), SiftError> {
    // SAFETY: caller passes an open index, optional callback state, and extent release array.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let chg = crate::store::ops::CSiftDirChange {
                fn_cb: (!ma.is_null()).then_some(dir_mut_cb),
                arg: core::ptr::NonNull::new(ma),
                release: core::ptr::NonNull::new(ic.cast()),
                nrelease: num as c_int,
                nadd: num2 as c_int,
                immediate: flag,
                ..Default::default()
            };
            crate::store::abi::sift_dir_update(ptr.as_ptr(), &chg);
        })
    }
}

#[repr(C)]
struct SiftColOptionsHeadC {
    vl_len_: i32,
    enabled: bool,
    delay: c_int,
    wal_rate: c_int,
    compact_l0_threshold: c_int,
    dead_scale_factor: f64,
    write_buffer_limit: c_int,
}
unsafe extern "C" {
    fn sift_cache_commit() -> bool;
}

sift_pg_base::pg_try_res_fns! {
    pub(crate) safe cache_commit() -> u64 => u64::from(sift_cache_commit());
    pub(crate) safe generation_context_create() -> *mut sift_abi::HostMemCtx => sift_pg_sys::pg::GenerationContextCreate(pg_externs::CurrentMemoryContext.cast(), c"sift col write buffer records".as_ptr(), 8192, 65536, 1_048_576).cast();
    pub(crate) safe relid_by_number(spc: u64, relnum: u64) -> u64 => u64::from(sift_pg_sys::pg::RelidByRelfilenumber(spc as u32, relnum as u32));
    pub(crate) safe arena_relation(indexoid: u64, relnum: u64) -> *mut HostRel => {
        let tup = sift_pg_sys::pg::SearchSysCache1(sift_pg_sys::pg::SysCacheIdentifier::RELOID, indexoid as usize);
        let open = !tup.is_null() && {
            let cls = sift_pg_sys::pg::GETSTRUCT::<sift_pg_sys::pg::FormData_pg_class>(tup);
            let ok = (*cls).relpersistence != b't' as core::ffi::c_char && (*cls).relfilenode == relnum as u32;
            sift_pg_sys::pg::ReleaseSysCache(tup);
            ok
        };
        if !open { ptr::null_mut() } else {
            let idx = sift_pg_sys::pg::try_relation_open(indexoid as u32, sift_pg_sys::pg::AccessShareLock as c_int);
            if idx.is_null() { ptr::null_mut() } else if (*idx).rd_locator.relNumber != relnum as u32 { sift_pg_sys::pg::relation_close(idx, sift_pg_sys::pg::AccessShareLock as c_int); ptr::null_mut() } else { idx.cast() }
        }
    };
    pub(crate) safe arena_try_open(indexoid: u64) -> () => {
        let lock = sift_pg_sys::pg::RowExclusiveLock as c_int;
        let index = sift_pg_sys::pg::try_relation_open(indexoid as u32, lock);
        if !index.is_null() {
            let heapoid = (*(*index).rd_index).indrelid;
            if sift_pg_sys::pg::ConditionalLockRelationOid(heapoid, lock) { crate::maint::maintenance_exports::sift_col_maint_after_seal(&*index.cast::<HostRel>()); sift_pg_sys::pg::UnlockRelationOid(heapoid, lock); }
            sift_pg_sys::pg::relation_close(index, lock);
        }
    };
    pub(crate) safe arena_failure() -> () => {
        let why_c = std::ffi::CString::new(crate::host::sift_dsm_why().into_bytes().into_iter().take(199).collect::<Vec<_>>()).unwrap_or_default();
        if pg_externs::sift_shm_first(c"sift_col_wbuf_arena_4_seg".as_ptr(), why_c.as_ptr()) {
            let _ = sift_pg_sys::pg::errstart(sift_pg_sys::pg::LOG, ptr::null());
            let _ = sift_pg_sys::pg::errmsg_internal(c"sift: the pool of the write buffer references takes no more memory: %s".as_ptr(), why_c.as_ptr());
            sift_pg_sys::pg::errfinish(c"pg_direct.rs".as_ptr(), line!() as i32, c"arena_failure".as_ptr());
        }
    };
}

sift_pg_base::pg_plain_fns! {
    pub(crate) safe cbatch_add(ptr: &mut sift_abi::handles::SiftColBatch, row: &sift_abi::handles::SiftColRow) -> Result<(), SiftError> => crate::core::batch_copy::batch_add_row(&mut *ptr::from_mut(ptr).cast(), &*ptr::from_ref(row).cast(), [0, 0]);
    pub(crate) safe cbatch_add_from(dst: &mut sift_abi::handles::SiftColBatch, src: &sift_abi::handles::SiftColBatch, value: u64) -> Result<(), SiftError> => {
        let rref = crate::core::batch::SiftColRowRefC { b: ptr::from_ref(src).cast(), row: value as u32 };
        sift_pg_base::guard::call_host(|eb| crate::core::batch_copy::sift_rs_cbatch_add_scoped_rows(ptr::from_mut(dst).cast(), &rref, size_of::<crate::core::batch::SiftColRowRefC>(), 1, -1, 0, ptr::null(), eb))
    };
    pub(crate) safe agg_in_vec(ptr: &mut sift_abi::handles::SiftF1Src, num: i64, value: u64) -> () => (*ptr::from_mut(ptr).cast::<crate::abi::src::SiftF1SrcC<'_>>()).set_agg_in_vec(num as usize, value as u16);
    pub(crate) safe str_val(path: Option<&sift_abi::PgList>) -> *mut core::ffi::c_char => PgListRef::<sift_pg_sys::pg::String>::from_raw(path.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()).cast()).iter().last().flatten().map_or(ptr::null_mut(), |l| (*l.as_ptr()).sval);
    pub(crate) safe reader_col_rel(ptr: &HostRel, attno: i64) -> u64 => {
        let rel = &*sift_pg_col::am::index_api::sift_col_rel(ptr.as_ptr()).cast::<sift_pg_col::am::index_options::CSiftColRel>();
        i64::from(sift_pg_base::guard::opt_slice(rel.first, rel.natts.max(0) as usize + 1)[attno as usize]) as u64
    };
    pub(crate) safe ecxt_estate(ptr: &mut sift_abi::handles::SiftStoreQuals, ec: &sift_abi::PgExprContext) -> () => (*ptr::from_mut(ptr).cast::<crate::engine::pg::gorder::SiftStoreQualsC>()).estate = core::ptr::NonNull::new((*ptr::from_ref(ec).cast::<sift_pg_sys::pg::ExprContext>()).ecxt_estate.cast());
    pub(crate) safe estate(ptr2: &sift_abi::handles::SiftStoreQuals) -> (u64, *mut sift_abi::PgList, *mut sift_abi::PgExecutorState) => {
        let q = &*ptr::from_ref(ptr2).cast::<crate::engine::pg::gorder::SiftStoreQualsC>();
        (0, q.clauses.map_or(ptr::null_mut(), core::ptr::NonNull::as_ptr), q.estate.map_or(ptr::null_mut(), core::ptr::NonNull::as_ptr))
    };
    pub(crate) safe reader_parent(cx: &sift_abi::HostMemCtx) -> *mut sift_abi::HostMemCtx => sift_pg_sys::pg::MemoryContextGetParent(cx.as_ptr().cast()).cast();
    pub(crate) safe dv_oldest(src: &HostF1Log) -> u32 => (*src.as_ptr().cast::<crate::tomb::abi::CSiftTombLog>()).dv_oldest;
    pub(crate) safe write_buffer_limit(ptr: &HostRel) -> u64 => (*sift_pg_col::am::relation_access::sift_col_options(ptr.as_ptr()).cast::<SiftColOptionsHeadC>()).write_buffer_limit as u64;
    pub(crate) safe collate_is_c(collid: u64) -> u64 => u64::from(sift_pg_agg_exec::abi::inline::sift_collate_is_c(collid as u32));
    pub safe col_rollup_refresh_sql(call: &sift_pg_base::pg::SqlCall<'_>) -> Result<i32, SiftError> => { let mut n = 0i32; sift_pg_base::guard::call_host(|eb| crate::root::rollup_driver::sift_rs_col_rollup_refresh(call.value::<u32>(0), &mut n, eb))?; Ok(n) };
    pub safe col_rollup_counters_sql(call: &sift_pg_base::pg::SqlCall<'_>) -> Result<i64, SiftError> => { let mut out = 0usize; sift_pg_base::guard::call_host(|eb| crate::leaf::rollup_callbacks::sift_rs_b3_rollup_counters_sql(call.host_call(), &mut out, &mut *eb))?; Ok(out as i64) };
    pub safe col_rollup_queue_sql(call: &sift_pg_base::pg::SqlCall<'_>) -> Result<(), SiftError> => sift_pg_base::guard::call_host(|eb| crate::leaf::rollup_callbacks::sift_rs_b3_rollup_queue_sql(call.host_call(), &mut *eb));
    pub safe col_arena_status_sql(call: &sift_pg_base::pg::SqlCall<'_>) -> Result<i64, SiftError> => { let mut out = 0usize; sift_pg_base::guard::call_host(|eb| crate::leaf::rollup_callbacks::sift_rs_b3_arena_status_sql(call.host_call(), &mut out, &mut *eb))?; Ok(out as i64) };
    pub safe col_stamps_sql(call: &sift_pg_base::pg::SqlCall<'_>) -> Result<(), SiftError> => sift_pg_base::guard::call_host(|eb| crate::leaf::maintenance_callbacks::sift_rs_col_stamps_sql(call.host_call(), &mut *eb));
    pub safe col_track_convert_sql() -> Result<i32, SiftError> => crate::track::orphan_worker::drop_convert_impl();
    pub(crate) safe index_ready(ptr: &HostRel) -> u64 => u64::from((*(*ptr.as_ptr().cast::<sift_pg_sys::pg::RelationData>()).rd_index).indisready);
    pub(crate) safe dvecs(log: &HostF1Log, ch: &mut crate::track::SiftTombChanC) -> (u64, *mut sift_abi::handles::SiftTombChan, u64, u64, u64, bool) => {
        let l = &*log.as_ptr().cast::<crate::tomb::abi::CSiftTombLog>();
        ptr::write(ptr::from_mut(ch).cast(), l.chan);
        (l.dvecs, ptr::from_mut(ch).cast(), l.generation, l.foldable, l.foldable_dv, l.fold_due)
    };
    pub(crate) safe fold_due(log_p: &mut HostF1Log, value: u64, value2: u64, due: bool) -> () => {
        let l = &mut *log_p.as_ptr().cast::<crate::tomb::abi::CSiftTombLog>();
        l.foldable = value;
        l.foldable_dv = value2;
        l.fold_due = due;
    };
    pub(crate) safe maint_atttypid(ptr: &HostRel) -> u64 => {
        let desc = (*ptr.as_ptr().cast::<sift_pg_sys::pg::RelationData>()).rd_att;
        let natts = (*desc).natts.max(0) as usize;
        for i in 0..natts { if (*sift_pg_sys::pg::TupleDescAttr(desc, i)).atttypid == 3802 { return 1; } }
        0
    };
    pub(crate) safe keystore_finish_drops() -> Result<u64, SiftError> => sift_pg_base::pg::pg_try_call(|| u64::from(sift_pg_col::ks_catalog::sift_keystore_finish_drops()));
    pub(crate) safe xact_is_pre_end(event: i64) -> u64 => u64::from(sift_pg_col::ks::sift_ks_xact_is_pre_end(event as i32));
}
pub(crate) fn tuplesort_rescan(ts: &mut sift_pg_sys::pg::Tuplesortstate) -> Result<(), SiftError> {
    // SAFETY: `ts` is a live PostgreSQL tuplesort state.
    unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_sys::pg::tuplesort_rescan(ts)) }
}
pub(crate) fn test_gate() -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    // SAFETY: test-only rebuild gate hook.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            unsafe extern "C" {
                static sift_test_rebuild_gate: bool;
            }
            if sift_test_rebuild_gate {
                crate::store::upd::sift_test_wait(11);
            }
        })
    }
    #[cfg(not(feature = "testing"))]
    Ok(())
}
pub(crate) fn memory_context_switch_to(
    cx: &sift_abi::HostMemCtx,
    si: &mut crate::table::col::gorder::StringInfoDataC,
) -> Result<(), SiftError> {
    // SAFETY: `cx` is a live memory context and `si` is a writable StringInfoData.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let _g = sift_pg_base::pg::PgMcxtGuard::switch_to(cx);
            sift_pg_sys::pg::initStringInfo(ptr::from_mut(si).cast());
        })
    }
}
pub(crate) fn scope_journals(fill: &crate::abi::bm::SiftColFillC, scope: i64) -> Result<u64, SiftError> {
    // SAFETY: `fill` is a live `SiftColFillC` callback table.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            fill.scope_journals.map_or(0, |f| i64::from(f(ptr::from_ref(fill).cast(), scope as c_int)) as u64)
        })
    }
}
sift_pg_base::pg_try_res_fns! {
    pub(crate) safe datum_get_numeric(value: u64) -> u64 => {
        let n = sift_pg_sys::pg::pg_detoast_datum(sift_pg_sys::pg::DatumGetPointer(value as usize)).cast();
        if sift_pg_sys::pg::numeric_is_nan(n) {
            1
        } else if !sift_pg_sys::pg::numeric_is_inf(n) {
            0
        } else if *sift_pg_sys::pg::DatumGetPointer::<core::ffi::c_char>(sift_pg_sys::pg::DirectFunctionCall1Coll(Some(sift_pg_sys::pg::numeric_out), 0, value as usize)) == b'-' as core::ffi::c_char {
            3
        } else {
            2
        }
    };
    pub(crate) lappend(list: *mut sift_abi::PgList, flag: bool, ptr: *const core::ffi::c_char, len: u64) -> *mut sift_abi::PgList => {
        let datum = if flag { sift_pg_sys::pg::makeString(sift_pg_sys::pg::pnstrdup(ptr, len as usize)).cast() } else { ptr.cast_mut().cast() };
        sift_pg_sys::pg::lappend(list.cast(), datum).cast()
    };
    pub(crate) safe get_collation_isdeterministic(collid: u64) -> u64 => u64::from(sift_pg_sys::pg::get_collation_isdeterministic(collid as u32));
    pub(crate) safe datum_get_text_pp(value: u64) -> (*mut core::ffi::c_char, u64) => {
        let t = sift_pg_sys::pg::pg_detoast_datum_packed(sift_pg_sys::pg::DatumGetPointer(value as usize)).cast();
        (sift_pg_sys::pg::VARDATA_ANY(t).cast_mut(), sift_pg_sys::pg::VARSIZE_ANY_EXHDR(t) as u64)
    };
    pub(crate) safe text_datum_get_cstring(value: u64) -> *mut core::ffi::c_char =>
        sift_pg_sys::pg::text_to_cstring(sift_pg_sys::pg::DatumGetPointer(value as usize));
    pub(crate) safe expr_type_info(ptr: &sift_abi::PgNode) -> (u64, i64) => (
        u64::from(sift_pg_sys::pg::getBaseType(sift_pg_sys::pg::exprType(ptr::from_ref(ptr).cast()))),
        i64::from(sift_pg_sys::pg::exprTypmod(ptr::from_ref(ptr).cast())),
    );
    pub(crate) safe get_typtype(typid: u64) -> u64 => u64::from(sift_pg_sys::pg::get_typtype(typid as u32) as u8);
    pub(crate) safe col_or_consts(ptr: Option<&sift_abi::PgNode>) -> (u64, u64, *mut u64, i64, i64, u64) => {
        let (mut opno, mut vals, mut nvals) = (0u32, ptr::null_mut(), 0 as c_int);
        let v = sift_pg_col::am::index_api::sift_col_or_consts(ptr, Some(&mut opno), Some(&mut vals), Some(&mut nvals));
        let (attno, vtype) = if let Some(vr) = v.as_ref() { (i64::from(vr.varattno), u64::from(vr.vartype)) } else { (0, 0) };
        (v.addr() as u64, u64::from(opno), vals.cast(), i64::from(nvals), attno, vtype)
    };
    pub(crate) safe col_shape_op(def: &sift_abi::ffi::CSiftColDef, opno: u64, ptr: &HostRel, col: i64) -> u64 => {
        let rel = &*ptr.as_ptr().cast::<sift_pg_sys::pg::RelationData>();
        let nkey = (*rel.rd_index).indnkeyatts.max(0) as usize;
        let opf = sift_pg_base::guard::opt_slice(rel.rd_opfamily, nkey)[col as usize];
        let strat = pg_externs::get_op_opfamily_strategy(opno as u32, opf) as u16;
        i64::from(sift_pg_table::col_am::preds::sift_col_shape_op(ptr::from_ref(def).cast(), strat)) as u64
    };
    pub(crate) safe bitmap_insert(cx: &sift_abi::HostMemCtx, ptr: Option<&mut sift_abi::PgBitmapset>, num: i64) -> *mut sift_abi::PgBitmapset => {
        let _g = sift_pg_base::pg::PgMcxtGuard::switch_to(cx);
        sift_pg_sys::pg::bms_add_member(ptr.map_or(ptr::null_mut(), ptr::from_mut).cast(), num as c_int).cast()
    };
    pub(crate) safe tuplesort_begin_datum(budget_kb: i64) -> *mut sift_pg_sys::pg::Tuplesortstate =>
        sift_pg_sys::pg::tuplesort_begin_datum(sift_abi::pg::BYTEAOID, sift_pg_sys::pg::ByteaLessOperator, 0, false, budget_kb as c_int, ptr::null_mut(), sift_pg_sys::pg::TUPLESORT_RANDOMACCESS);
}
#[inline]
pub(crate) fn reader_check_for_interrupts() -> Result<(), SiftError> {
    pg_externs::check_interrupts()
}
#[inline]
pub(crate) fn scan_check_for_interrupts() -> Result<(), SiftError> {
    pg_externs::check_interrupts()
}

sift_pg_base::pg_backend_local! {
    static WORKER_TAG: core::cell::Cell<sift_pg_sys::pg::LOCKTAG> = const {
        core::cell::Cell::new(sift_pg_sys::pg::LOCKTAG {
            locktag_field1: 0,
            locktag_field2: 0,
            locktag_field3: 0,
            locktag_field4: 0,
            locktag_type: 0,
            locktag_lockmethodid: 0,
        })
    };
    static TRACK_MEMO: core::cell::Cell<(u64, u64, u32, u32, u32, u32)> = const { core::cell::Cell::new((0, 0, 0, 0, 0, 0)) };
}

fn track_memo_gen() -> u64 {
    let (mut memo_gen, mut seen_inval, mut seen_xid, mut seen_sub, mut seen_cid, slot) = TRACK_MEMO.get();
    // SAFETY: reads backend-local transaction/invalidation counters.
    let (inval, xid, sub, cid) = unsafe {
        let xid = sift_pg_sys::pg::GetTopTransactionIdIfAny();
        let own = xid != 0;
        let sub = if own { sift_pg_sys::pg::GetCurrentSubTransactionId() } else { 0 };
        let cid = if own { sift_pg_sys::pg::GetCurrentCommandId(false) } else { 0 };
        (sift_pg_sys::pg::SharedInvalidMessageCounter, xid, sub, cid)
    };
    if seen_inval != inval || seen_xid != xid || seen_sub != sub || seen_cid != cid {
        memo_gen = memo_gen.wrapping_add(1);
        seen_inval = inval;
        seen_xid = xid;
        seen_sub = sub;
        seen_cid = cid;
        TRACK_MEMO.set((memo_gen, seen_inval, seen_xid, seen_sub, seen_cid, slot));
    }
    memo_gen + 1
}

pub(crate) fn catmemo_begin() -> u64 {
    if sift_pg_sys::pg::IsTransactionState() {
        // SAFETY: safe to accept pending invalidation messages inside a transaction.
        unsafe { sift_pg_sys::pg::AcceptInvalidationMessages() };
    }
    track_memo_gen()
}

pub(crate) fn catmemo_valid(memo_gen: u64) -> u64 {
    u64::from(track_memo_gen() == memo_gen)
}

pub(crate) fn catmemo_slot() -> u64 {
    let (memo_gen, si, sx, ss, sc, slot) = TRACK_MEMO.get();
    TRACK_MEMO.set((memo_gen, si, sx, ss, sc, slot.wrapping_add(1)));
    u64::from(slot & 7)
}

pub(crate) fn test_mutant() -> bool {
    #[cfg(feature = "testing")]
    {
        unsafe extern "C" {
            static sift_test_mutant: c_int;
        }
        // SAFETY: backend-local test GUC.
        unsafe { sift_test_mutant == 3 }
    }
    #[cfg(not(feature = "testing"))]
    false
}

pub(crate) fn cgord_free_cap(is_str: bool) -> u64 {
    const SIFT_CGORD_FREE_MAX: i64 = 65_536;
    let lim = crate::c::limit_of(c"gord_free_rows", SIFT_CGORD_FREE_MAX) as u64;
    lim >> if is_str { 4 } else { 0 }
}

pub(crate) fn cgord_mem_cap(non_c_str: bool, rows: u64) -> u64 {
    const SIFT_CGORD_MEM_ROWS: u64 = 16_384;
    const SIFT_CGORD_MEM_MAX: i64 = 2_097_152;
    if non_c_str {
        SIFT_CGORD_MEM_ROWS.max(rows.saturating_mul(8))
    } else {
        crate::c::limit_of(c"gord_mem_rows", SIFT_CGORD_MEM_MAX) as u64
    }
}

pub(crate) fn lane_room(buf: i64) -> u64 {
    // SAFETY: `buf` is a pinned buffer holding a Sift lane page.
    unsafe {
        let page = sift_pg_sys::pg::BufferGetPage(buf as c_int).cast::<sift_pg_sys::pg::PageHeaderData>();
        let used = u32::from((*page).pd_lower).saturating_sub(crate::consts::SIFT_PAGE_DATA_OFFSET as u32);
        u64::from((crate::consts::SIFT_PAGE_PAYLOAD as u32).saturating_sub(used))
    }
}

pub(crate) fn set_locktag_advisory(flag: bool) -> Result<u64, SiftError> {
    // SAFETY: acquires backend-session advisory lock via PostgreSQL LockAcquire.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let mut tag = sift_pg_sys::pg::LOCKTAG {
                locktag_field1: sift_pg_sys::pg::MyDatabaseId,
                locktag_field2: 0x51F8,
                locktag_field3: 1,
                locktag_field4: 2,
                locktag_type: sift_pg_sys::pg::LOCKTAG_ADVISORY as u8,
                locktag_lockmethodid: 1,
            };
            let res = sift_pg_sys::pg::LockAcquire(&raw mut tag, 7, true, flag);
            WORKER_TAG.set(tag);
            u64::from(res != sift_pg_sys::pg::LockAcquireResult::LOCKACQUIRE_NOT_AVAIL)
        })
    }
}

pub(crate) fn lock_release() -> Result<u64, SiftError> {
    // SAFETY: releases the advisory lock tag saved by `set_locktag_advisory`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let tag = WORKER_TAG.get();
            u64::from(sift_pg_sys::pg::LockRelease(&raw const tag, 7, true))
        })
    }
}

pub(crate) unsafe fn dir_parts_read(
    ptr: *mut core::ffi::c_void,
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
) -> Result<(u64, *mut core::ffi::c_void, *mut core::ffi::c_void), SiftError> {
    // SAFETY: caller passes an open `HostRel` and valid `CSiftDirSnapshot`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let (mut e, mut p) = (ptr::null_mut(), ptr::null_mut());
            let n = crate::store::eng::sift_dir_parts_read(&*ptr.cast(), &*snap, &mut e, &mut p);
            (n as u64, e.cast(), p.cast())
        })
    }
}

pub(crate) fn col_marks_paid(ptr: &HostRel, snap: &HostSnap, value: u64) -> Result<u64, SiftError> {
    // SAFETY: `ptr` is an open index and `snap` is a live metadata pointer.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_col::host::sys::sift_col_marks_paid(ptr.as_ptr(), snap.as_ptr().cast(), value)
        })
    }
}

pub(crate) unsafe fn maint_bulkdelete_tomb(
    ptr: *mut HostRel,
    ptr2: *mut sift_abi::handles::SiftSegEntry,
    ptr3: *mut core::ffi::c_void,
    ptr4: *mut sift_pg_sys::pg::IndexBulkDeleteResult,
) -> Result<(), SiftError> {
    // SAFETY: caller passes an open index, optional segment entry, callback state, and stats.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let cb = (!ptr3.is_null())
                .then(|| {
                    PgRef::from_raw(
                        crate::leaf::maintenance_callbacks::sift_rs_b2_fold_dead_cb as *const core::ffi::c_void,
                    )
                })
                .flatten();
            crate::root::tomblog::maint_bulkdelete_tomb(
                &*ptr,
                ptr2.as_ref(),
                cb,
                PgRef::from_raw(ptr3.cast_const()),
                ptr4.as_mut(),
            );
        })
    }
}

pub(crate) fn col_leaf_stats(ptr: &HostRel) -> Result<u64, SiftError> {
    // SAFETY: `ptr` is an open index relation; `sift_col_leaf_stats` returns `ncols` entries.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let ls = crate::root::rel_cache_api::sift_col_leaf_stats(ptr, false);
            let ncols = (*sift_pg_col::am::index_api::sift_col_index_defs(ptr.as_ptr())).ncols.max(0) as usize;
            let stats = sift_pg_base::guard::opt_slice(ls, ncols);
            u64::from(stats.iter().any(|s| s.has_ovf))
        })
    }
}

pub(crate) fn col_track_made_before(
    snap: &HostSnap,
    own: bool,
    indexoid: u64,
    base_xid: u64,
) -> Result<u64, SiftError> {
    // SAFETY: `snap` is a live PostgreSQL Snapshot.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let layout = pg_sys::pg_layout();
            let is_mvcc = snap.as_ptr().byte_add(layout.snap_type).cast::<i32>().read() == layout.snapshot_mvcc;
            let ok = is_mvcc
                && if own {
                    crate::store::eng_tbl::sift_col_track_made_before(indexoid as u32, snap)
                } else {
                    !sift_pg_sys::pg::XidInMVCCSnapshot(base_xid as u32, snap.as_ptr().cast())
                };
            u64::from(ok)
        })
    }
}
