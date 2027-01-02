//! Planner, btree, and executor leaves ported from `postgres/exec/scan/index.c`.

use super::scan_build_pg::{item_id_flags, item_id_off, page_max_offset, tid_block, tid_key};
use crate::build::pg::ops::sift_rs_f1a1_cb;
use crate::core::xstamp::SiftXStampC;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftSegEntry;
use sift_abi::{
    HostIndexOptInfo, HostIndexScan, HostPlannerInfo, HostRel, HostRelOptInfo, HostSlot, HostSnap, PgBitmapset,
    PgExecutorState, PgExprContext, PgIndexInfo, PgList, PgNode,
};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg::{
    _bt_get_endpoint, AccessShareLock, Anum_pg_class_oid, ArrayGetNItems, ArrayType, BT_IS_POSTING, BT_OFFSET_MASK,
    BTEqualStrategyNumber, BTGreaterEqualStrategyNumber, BTLessStrategyNumber, BTORDER_PROC, BTP_DELETED,
    BTP_HALF_DEAD, BTP_LEAF, BTPageOpaqueData, BTREE_AM_OID, BitmapHeapPath, Buffer, BufferAccessStrategyData,
    BufferAccessStrategyType, BufferGetPage, BufferLockMode, ClassOidIndexId, CreateExecutorState, CreateExprContext,
    Datum, EState, ExecClearTuple, ExecStorePinnedBufferHeapTuple, Expr, ExprContext, F_OIDEQ, FmgrInfo, ForkNumber,
    FormData_pg_class, FormIndexDatum, FreeAccessStrategy, GenericCosts, GetAccessStrategy, GetDefaultOpClass,
    HeapTupleData, HeapTupleHeaderGetXmin, INDEX_ALT_TID_MASK, INDEX_NULL_MASK, IncrBufferRefCount, IndexClause,
    IndexOptInfo, IndexPath, IndexTuple, IndexTupleData, InvalidOid, ItemPointerData, JoinType, LP_DEAD, List,
    LockBuffer, MyDatabaseId, MyDatabaseTableSpace, Node, NodeTag, P_FIRSTKEY, P_HIKEY, P_NONE, PageGetItemId,
    PageHeaderData, Param, ParamKind, Path, PlannerInfo, PlannerParamItem, ReScanExprContext, ReadBufferExtended,
    ReadBufferMode, ReindexIsProcessingIndex, RelOptInfo, RelationData, RelationGetIndexPredicate, RelationRelationId,
    RestrictInfo, SK_ISNULL, SK_SEARCHNULL, ScanDirection, ScanKeyData, ScanKeyEntryInitialize, ScanKeyInit,
    SnapshotAnyData, TargetEntry, TransactionIdPrecedes, TransactionXmin, VARDATA_ANY, VARSIZE, VARSIZE_ANY_EXHDR,
    build_expression_pathkey as pg_build_expression_pathkey, clause_selectivity as pg_clause_selectivity,
    create_bitmap_heap_path, create_index_path, datumEstimateSpace, datumRestore, datumSerialize, deconstruct_array,
    estimate_array_length, estimate_expression_value as pg_estimate_expression_value, estimate_num_groups,
    expression_tree_walker_impl, flatCopyTargetEntry, genericcostestimate as pg_genericcostestimate, get_opcode,
    get_opfamily_member as pg_get_opfamily_member, get_typlenbyvalalign, getBaseType,
    has_useful_pathkeys as pg_has_useful_pathkeys, heap_hot_search_buffer, index_beginscan_compat,
    index_getprocinfo as pg_index_getprocinfo, index_rescan, lappend, list_make1_impl, nocache_index_getattr, palloc0,
    pg_detoast_datum, pg_detoast_datum_packed, pstrdup, pull_varattnos as pg_pull_varattnos, systable_beginscan,
    systable_endscan, systable_getnext, table_close, table_open, truncate_useless_pathkeys,
};

pub(crate) fn genericcostestimate(
    root: &HostPlannerInfo,
    path: &mut IndexPath,
    loop_count: f64,
) -> Result<(f64, f64, f64), SiftError> {
    // SAFETY: `root` and `path` are live planner structures.
    unsafe {
        pg_try_call(|| {
            let mut gc: GenericCosts = core::mem::zeroed();
            pg_genericcostestimate(ptr::from_ref(root).cast_mut().cast(), path, loop_count, &mut gc);
            (gc.numIndexTuples, gc.indexSelectivity, gc.num_sa_scans)
        })
    }
}

pub(crate) fn clause_selectivity(root: &HostPlannerInfo, clause: &PgNode, relid: u32) -> Result<f64, SiftError> {
    // SAFETY: `root` and `clause` are live planner nodes.
    unsafe {
        pg_try_call(|| {
            pg_clause_selectivity(
                ptr::from_ref(root).cast_mut().cast(),
                ptr::from_ref(clause).cast_mut().cast(),
                relid as c_int,
                JoinType::JOIN_INNER,
                ptr::null_mut(),
            )
        })
    }
}

pub(crate) fn array_length(root: &HostPlannerInfo, expr: Option<&PgNode>) -> Result<f64, SiftError> {
    // SAFETY: `root` and optional `expr` are live planner nodes.
    unsafe {
        pg_try_call(|| {
            estimate_array_length(
                ptr::from_ref(root).cast_mut().cast(),
                expr.map_or(ptr::null_mut(), |e| ptr::from_ref(e).cast_mut().cast()),
            )
        })
    }
}

pub(crate) fn group_count(root: &HostPlannerInfo, expr: Option<&PgNode>, rows: f64) -> Result<f64, SiftError> {
    // SAFETY: `root` and optional `expr` are live planner nodes.
    unsafe {
        pg_try_call(|| {
            let cell = sift_pg_sys::pg::ListCell {
                ptr_value: expr.map_or(ptr::null_mut(), |e| ptr::from_ref(e).cast_mut().cast()),
            };
            let lst = list_make1_impl(NodeTag::T_List, cell);
            estimate_num_groups(ptr::from_ref(root).cast_mut().cast(), lst, rows, ptr::null_mut(), ptr::null_mut())
        })
    }
}

pub(crate) fn has_useful_pathkeys(ptr: &HostPlannerInfo, ptr2: &HostRelOptInfo) -> Result<bool, SiftError> {
    // SAFETY: `ptr` and `ptr2` are live planner structures.
    unsafe {
        pg_try_call(|| {
            pg_has_useful_pathkeys(ptr::from_ref(ptr).cast_mut().cast(), ptr::from_ref(ptr2).cast_mut().cast())
        })
    }
}

pub(crate) fn agg_rel_security_ok(ptr: &HostPlannerInfo, ptr2: &HostRelOptInfo) -> Result<bool, SiftError> {
    // SAFETY: `ptr` and `ptr2` are live planner structures.
    unsafe {
        pg_try_call(|| {
            crate::host::agg_rel_security_ok(
                PgRef::from_raw(ptr::from_ref(ptr).cast_mut().cast()),
                PgRef::from_raw(ptr::from_ref(ptr2).cast_mut().cast()),
            )
        })
    }
}

pub(crate) fn agg_unplanned_node_may_raise(ptr: Option<&PgNode>) -> Result<bool, SiftError> {
    // SAFETY: `ptr` is null or a live planner `Node`.
    unsafe {
        pg_try_call(|| {
            crate::host::agg_unplanned_node_may_raise(
                ptr.and_then(|p| PgRef::from_raw(ptr::from_ref(p).cast_mut().cast())),
            )
        })
    }
}

unsafe extern "C-unwind" fn exec_param_of_parent_walker(n: *mut Node, ctx: *mut c_void) -> bool {
    if n.is_null() {
        return false;
    }
    // SAFETY: `n` is a PostgreSQL `Node` and `ctx` is a live `PlannerInfo`.
    unsafe {
        if (*n).type_ == NodeTag::T_Param {
            let p = n.cast::<Param>();
            if (*p).paramkind == ParamKind::PARAM_EXEC {
                let mut up = (*ctx.cast::<PlannerInfo>()).parent_root;
                while !up.is_null() {
                    for ppi in PgListRef::<PlannerParamItem>::from_raw((*up).plan_params).iter().flatten() {
                        if (*ppi.as_ptr()).paramId == (*p).paramid {
                            return true;
                        }
                    }
                    up = (*up).parent_root;
                }
                return false;
            }
        }
        expression_tree_walker_impl(n, Some(exec_param_of_parent_walker), ctx)
    }
}

pub(crate) fn f1a1_exec_param_of_parent(ptr: Option<&PgNode>, ptr2: &HostPlannerInfo) -> Result<bool, SiftError> {
    // SAFETY: `ptr` and `ptr2` are live planner nodes.
    unsafe {
        pg_try_call(|| {
            exec_param_of_parent_walker(
                ptr.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut().cast()),
                ptr::from_ref(ptr2).cast_mut().cast(),
            )
        })
    }
}

pub(crate) fn scan_default_btree_opclass(var_type: u32) -> Result<u32, SiftError> {
    pg_try_call(|| crate::host::sift_default_btree_opclass(var_type))
}

pub(crate) fn get_opfamily_member(value2: u32, value3: u32, num: i32) -> Result<u32, SiftError> {
    // SAFETY: PostgreSQL catalog lookup guarded by `pg_try_call`.
    unsafe { pg_try_call(|| pg_get_opfamily_member(value2, value3, value3, num as i16)) }
}

pub(crate) fn estimate_expression_value(
    root: &HostPlannerInfo,
    expr: Option<&PgNode>,
) -> Result<*mut PgNode, SiftError> {
    // SAFETY: `root` and optional `expr` are live planner nodes.
    unsafe {
        pg_try_call(|| {
            pg_estimate_expression_value(
                ptr::from_ref(root).cast_mut().cast(),
                expr.map_or(ptr::null_mut(), |e| ptr::from_ref(e).cast_mut().cast()),
            )
            .cast()
        })
    }
}

pub(crate) fn xtime_pair(
    ltype: u32,
    rtype: u32,
    flag2: bool,
    cval: u64,
    strat: i32,
) -> Result<(bool, i32, i32, i64), SiftError> {
    // SAFETY: calls `xtime_pair` and `xtime_bound` under `pg_try_call`.
    unsafe {
        pg_try_call(|| {
            let ok = sift_pg_table::col_am::preds::xtime_pair(ltype, rtype);
            let mut out_strat = strat;
            let mut out_num2 = 0i64;
            let out_num = if flag2 {
                sift_pg_col::am::connection_api::xtime_bound(ltype, rtype, cval as usize, &mut out_strat, &mut out_num2)
            } else {
                0
            };
            (ok, out_num, out_strat, out_num2)
        })
    }
}

pub(crate) fn index_info(
    ptr: &HostIndexOptInfo,
    flag3: bool,
    flag4: bool,
) -> (
    *mut HostRelOptInfo,
    *mut PgList,
    *mut u32,
    *mut i32,
    *mut u32,
    *mut bool,
    *mut u32,
    u32,
    u32,
    i32,
    i32,
    f64,
    bool,
    bool,
) {
    // SAFETY: `ptr` is a live `IndexOptInfo` owned by the planner.
    unsafe {
        let ii = ptr::from_ref(ptr).cast_mut().cast::<IndexOptInfo>();
        let out = (
            (*ii).rel.cast(),
            (*ii).indextlist.cast(),
            (*ii).opfamily,
            (*ii).indexkeys,
            (*ii).indexcollations,
            (*ii).canreturn,
            (*ii).opcintype,
            (*ii).indexoid,
            (*ii).relam,
            (*ii).nkeycolumns,
            (*ii).ncolumns,
            f64::from((*ii).pages),
            (*ii).hypothetical,
            !(*ii).indpred.is_null(),
        );
        if flag3 {
            (*ii).amhasgetbitmap = false;
        }
        if flag4 {
            (*ii).amhasgettuple = false;
        }
        out
    }
}

pub(crate) fn scan_relation_info(
    ptr: &HostRelOptInfo,
    flag: bool,
    list: Option<&PgList>,
) -> (*mut PgList, *mut PgList, *mut PgList, *mut PgList, *mut PgBitmapset, *mut PgBitmapset, u32, i32, f64, f64, f64) {
    // SAFETY: `ptr` is a live `RelOptInfo` owned by the planner.
    unsafe {
        let rel = ptr::from_ref(ptr).cast_mut().cast::<RelOptInfo>();
        if flag {
            (*rel).indexlist = list.map_or(ptr::null_mut(), |l| ptr::from_ref(l).cast_mut().cast());
        }
        let target_exprs = if (*rel).reltarget.is_null() { ptr::null_mut() } else { (*(*rel).reltarget).exprs };
        (
            target_exprs.cast(),
            (*rel).baserestrictinfo.cast(),
            (*rel).indexlist.cast(),
            (*rel).pathlist.cast(),
            (*rel).relids.cast(),
            (*rel).lateral_relids.cast(),
            (*rel).relid,
            (*rel).reloptkind.0 as i32,
            f64::from((*rel).pages),
            (*rel).tuples,
            (*rel).rows,
        )
    }
}

pub(crate) fn indexquals(ic: &PgNode) -> (i32, *mut PgList) {
    // SAFETY: caller guarantees `ic` is an `IndexClause`.
    unsafe {
        let c = ptr::from_ref(ic).cast::<IndexClause>();
        (i32::from((*c).indexcol), (*c).indexquals.cast())
    }
}

pub(crate) fn planner_rt_fetch(rel_r: u32, root: &HostPlannerInfo) -> (u32, bool) {
    // SAFETY: `rel_r` is a valid 1-based RTI in `root->simple_rte_array`.
    unsafe {
        let r = ptr::from_ref(root).cast::<PlannerInfo>();
        let rte = opt_slice((*r).simple_rte_array, (*r).simple_rel_array_size.max(0) as usize)[rel_r as usize];
        ((*rte).relid, (*rte).inh)
    }
}

pub(crate) fn datum_get_array_type_p(
    ki: u64,
    flag: bool,
) -> Result<(*mut ArrayType, u32, u32, i32, *mut u64, *mut bool, i32), SiftError> {
    // SAFETY: `ki` is a valid PostgreSQL array `Datum`.
    unsafe {
        pg_try_call(|| {
            let arr = pg_detoast_datum((ki as usize) as *mut sift_pg_sys::pg::varlena).cast::<ArrayType>();
            let et = (*arr).elemtype;
            let varsize = VARSIZE(arr.cast()) as u32;
            let ndim = (*arr).ndim;
            let hdr_sz = size_of::<ArrayType>();
            let arr_bytes = opt_slice(arr.cast::<u8>(), hdr_sz + ndim.max(0) as usize * size_of::<c_int>());
            let nitems = if ndim <= 0 { 0 } else { ArrayGetNItems(ndim, arr_bytes[hdr_sz..].as_ptr().cast()) };
            let mut el: *mut Datum = ptr::null_mut();
            let mut nl: *mut bool = ptr::null_mut();
            let mut n: c_int = 0;
            if flag {
                let mut ln: i16 = 0;
                let mut bv = false;
                let mut al: c_char = 0;
                get_typlenbyvalalign(et, &mut ln, &mut bv, &mut al);
                deconstruct_array(arr, et, c_int::from(ln), bv, al, &mut el, &mut nl, &mut n);
            }
            (arr, et, varsize, nitems, el.cast(), nl, n)
        })
    }
}

pub(crate) fn scan_datum_get_text_pp(ki: u64) -> Result<(*mut c_char, u32), SiftError> {
    // SAFETY: `ki` is a valid PostgreSQL `text` `Datum`.
    unsafe {
        pg_try_call(|| {
            let t = pg_detoast_datum_packed((ki as usize) as *mut sift_pg_sys::pg::varlena);
            (VARDATA_ANY(t.cast()).cast_mut(), VARSIZE_ANY_EXHDR(t.cast()) as u32)
        })
    }
}

pub(crate) fn pull_varattnos(
    ptr: Option<&PgBitmapset>,
    rest: Option<&PgNode>,
    sh: u32,
) -> Result<*mut PgBitmapset, SiftError> {
    // SAFETY: `ptr` and `rest` are null or valid PostgreSQL planner nodes.
    unsafe {
        pg_try_call(|| {
            let mut bm = ptr.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut().cast());
            pg_pull_varattnos(rest.map_or(ptr::null_mut(), |r| ptr::from_ref(r).cast_mut().cast()), sh, &mut bm);
            bm.cast()
        })
    }
}

pub(crate) fn bms_equal(ptr: Option<&PgBitmapset>, ptr2: Option<&PgBitmapset>) -> bool {
    // SAFETY: `ptr` and `ptr2` are null or valid `Bitmapset`s.
    unsafe {
        sift_pg_sys::pg::bms_equal(
            ptr.map_or(ptr::null(), |p| ptr::from_ref(p).cast()),
            ptr2.map_or(ptr::null(), |p| ptr::from_ref(p).cast()),
        )
    }
}

pub(crate) unsafe fn copy_index(
    ptr: *mut HostIndexOptInfo,
    ptr2: *const c_char,
) -> Result<*mut HostIndexOptInfo, SiftError> {
    // SAFETY: `ptr` is a live `IndexOptInfo` and `ptr2` is a NUL-terminated C string.
    unsafe {
        pg_try_call(|| {
            let ii = ptr.cast::<IndexOptInfo>();
            let oi = palloc0(size_of::<IndexOptInfo>()).cast::<IndexOptInfo>();
            ptr::copy_nonoverlapping(ii, oi, 1);
            (*oi).type_ = NodeTag::T_IndexOptInfo;
            (*oi).amhasgettuple = true;
            (*oi).indextlist = ptr::null_mut();
            for te in PgListRef::<TargetEntry>::from_raw((*ii).indextlist).iter().flatten() {
                let copy = flatCopyTargetEntry(te.as_ptr());
                if (*oi).indextlist.is_null() {
                    (*copy).resname = pstrdup(ptr2);
                }
                (*oi).indextlist = lappend((*oi).indextlist, copy.cast());
            }
            oi.cast()
        })
    }
}

pub(crate) fn create_path(eq: &RestrictInfo) -> Result<*mut PgList, SiftError> {
    // SAFETY: `eq` is a live `RestrictInfo`.
    unsafe {
        pg_try_call(|| {
            let ic = palloc0(size_of::<IndexClause>()).cast::<IndexClause>();
            (*ic).type_ = NodeTag::T_IndexClause;
            let eq_p = ptr::from_ref(eq).cast_mut();
            (*ic).rinfo = eq_p;
            (*ic).indexquals = list_make1_impl(NodeTag::T_List, sift_pg_sys::pg::ListCell { ptr_value: eq_p.cast() });
            list_make1_impl(NodeTag::T_List, sift_pg_sys::pg::ListCell { ptr_value: ic.cast() }).cast()
        })
    }
}

pub(crate) fn build_expression_pathkey(
    root: &HostPlannerInfo,
    expr: &Expr,
    operator_oid: u32,
    relids: Option<&PgBitmapset>,
) -> Result<*mut PgList, SiftError> {
    // SAFETY: `root`, `expr`, and optional `relids` are live planner nodes.
    unsafe {
        pg_try_call(|| {
            pg_build_expression_pathkey(
                ptr::from_ref(root).cast_mut().cast(),
                ptr::from_ref(expr).cast_mut(),
                operator_oid,
                relids.map_or(ptr::null_mut(), |r| ptr::from_ref(r).cast_mut().cast()),
                false,
            )
            .cast()
        })
    }
}

pub(crate) fn truncate_pathkeys(
    root: &HostPlannerInfo,
    rel: &HostRel,
    keys: Option<&PgList>,
) -> Result<*mut PgList, SiftError> {
    // SAFETY: `root`, `rel` (a `RelOptInfo`), and optional `keys` are live planner nodes.
    unsafe {
        pg_try_call(|| {
            truncate_useless_pathkeys(
                ptr::from_ref(root).cast_mut().cast(),
                rel.as_ptr().cast(),
                keys.map_or(ptr::null_mut(), |k| ptr::from_ref(k).cast_mut().cast()),
            )
            .cast()
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn index_path(
    root: &HostPlannerInfo,
    idx: &HostIndexOptInfo,
    clauses: Option<&PgList>,
    order: Option<&PgList>,
    cols: Option<&PgList>,
    keys: Option<&PgList>,
    dir: i32,
    only: bool,
    outer: Option<&PgBitmapset>,
    loops: f64,
) -> Result<*mut IndexPath, SiftError> {
    // SAFETY: all planner arguments are live for the duration of planning.
    unsafe {
        pg_try_call(|| {
            let opt_list =
                |p: Option<&PgList>| p.map_or(ptr::null_mut::<List>(), |l| ptr::from_ref(l).cast_mut().cast());
            let scan_dir = ScanDirection(dir);
            create_index_path(
                ptr::from_ref(root).cast_mut().cast(),
                ptr::from_ref(idx).cast_mut().cast(),
                opt_list(clauses),
                opt_list(order),
                opt_list(cols),
                opt_list(keys),
                scan_dir,
                only,
                outer.map_or(ptr::null_mut(), |o| ptr::from_ref(o).cast_mut().cast()),
                loops,
                false,
            )
        })
    }
}

pub(crate) fn bitmap_heap_path(
    root: &HostPlannerInfo,
    rel: &HostRel,
    path: &Path,
    outer: Option<&PgBitmapset>,
) -> Result<*mut BitmapHeapPath, SiftError> {
    // SAFETY: `root`, `rel` (a `RelOptInfo`), `path`, and optional `outer` are live planner nodes.
    unsafe {
        pg_try_call(|| {
            create_bitmap_heap_path(
                ptr::from_ref(root).cast_mut().cast(),
                rel.as_ptr().cast(),
                ptr::from_ref(path).cast_mut(),
                outer.map_or(ptr::null_mut(), |o| ptr::from_ref(o).cast_mut().cast()),
                1.0,
                0,
            )
        })
    }
}

pub(crate) fn bt_get_endpoint(
    flag: bool,
    bt: &HostRel,
    next_blk: u32,
    strat: Option<&mut BufferAccessStrategyData>,
) -> Result<(i32, bool, *mut c_char, u32, bool, u32, u32), SiftError> {
    // SAFETY: `bt` is a live btree index relation.
    unsafe {
        pg_try_call(|| {
            let buf: Buffer = if flag {
                _bt_get_endpoint(bt.as_ptr().cast(), 0, false)
            } else {
                let b = ReadBufferExtended(
                    bt.as_ptr().cast(),
                    ForkNumber::MAIN_FORKNUM,
                    next_blk,
                    ReadBufferMode::RBM_NORMAL,
                    strat.map_or(ptr::null_mut(), ptr::from_mut),
                );
                LockBuffer(b, BufferLockMode::BUFFER_LOCK_SHARE);
                b
            };
            let valid = buf != 0;
            if !valid {
                return (buf, false, ptr::null_mut(), 0, false, 0, 0);
            }
            let pg = BufferGetPage(buf);
            let page = opt_slice(pg.cast::<u8>(), sift_abi::pg::BLCKSZ);
            let hdr = &*page.as_ptr().cast::<PageHeaderData>();
            let opq = &*page[usize::from(hdr.pd_special)..].as_ptr().cast::<BTPageOpaqueData>();
            let flags = opq.btpo_flags;
            let ignore = (flags & (BTP_DELETED | BTP_HALF_DEAD) as u16) != 0;
            let is_leaf = (flags & BTP_LEAF as u16) != 0;
            let first = if opq.btpo_next == P_NONE as u32 { P_HIKEY as u32 } else { P_FIRSTKEY as u32 };
            let max_off = u32::from(page_max_offset(hdr));
            (buf, true, pg, opq.btpo_next, !ignore && is_leaf, first, max_off)
        })
    }
}

pub(crate) unsafe fn page_get_item_id(
    pg: *mut c_char,
    off: u32,
    want_key: bool,
    bt: *mut HostRel,
) -> (bool, *mut IndexTupleData, bool, i32, u32, u64, bool) {
    // SAFETY: `pg` is a locked btree leaf page and `off` is within `1..=max_offset`.
    unsafe {
        let id = &*PageGetItemId(pg, off as u16);
        let dead = item_id_flags(id) == LP_DEAD as u32;
        if dead {
            return (true, ptr::null_mut(), false, 0, 0, 0, false);
        }
        let itup_slice = &opt_slice(pg.cast::<u8>(), sift_abi::pg::BLCKSZ)[item_id_off(id)..];
        let itup: IndexTuple = itup_slice.as_ptr().cast_mut().cast();
        let posting =
            ((*itup).t_info & INDEX_ALT_TID_MASK as u16) != 0 && ((*itup).t_tid.ip_posid & BT_IS_POSTING as u16) != 0;
        let n = if posting { i32::from((*itup).t_tid.ip_posid & BT_OFFSET_MASK as u16) } else { 1 };
        let blk = if posting { 0 } else { tid_block(&(*itup).t_tid) };
        let mut key = 0u64;
        let mut isnull = false;
        if want_key {
            let desc = (*bt.cast::<RelationData>()).rd_att;
            if ((*itup).t_info & INDEX_NULL_MASK as u16) == 0 {
                key = nocache_index_getattr(itup, 1, desc) as u64;
            } else if (itup_slice[size_of::<IndexTupleData>()] & 1) == 0 {
                isnull = true;
            } else {
                key = nocache_index_getattr(itup, 1, desc) as u64;
            }
        }
        (false, itup, posting, n, blk, key, isnull)
    }
}

pub(crate) fn item_pointer_get_block_number(rit: &IndexTupleData, pi: i32) -> u32 {
    // SAFETY: `rit` is a btree posting tuple and `pi` is within `0..nposting`.
    unsafe {
        let tuple_len = usize::from(rit.t_info & sift_pg_sys::pg::INDEX_SIZE_MASK as u16);
        let pos = tid_block(&rit.t_tid) as usize + (pi as usize) * size_of::<ItemPointerData>();
        let bytes = opt_slice(ptr::from_ref(rit).cast::<u8>(), tuple_len);
        tid_block(&*bytes[pos..pos + size_of::<ItemPointerData>()].as_ptr().cast::<ItemPointerData>())
    }
}

pub(crate) fn index_getprocinfo(bt: &HostRel) -> Result<*mut FmgrInfo, SiftError> {
    // SAFETY: `bt` is a live btree index relation.
    unsafe { pg_try_call(|| pg_index_getprocinfo(bt.as_ptr().cast(), 1, BTORDER_PROC as u16)) }
}

pub(crate) fn bulk_strategy() -> Result<*mut BufferAccessStrategyData, SiftError> {
    // SAFETY: allocates a `BAS_BULKREAD` strategy in PostgreSQL.
    unsafe { pg_try_call(|| GetAccessStrategy(BufferAccessStrategyType::BAS_BULKREAD)) }
}

pub(crate) fn release_strategy(strategy: Option<&mut BufferAccessStrategyData>) {
    if let Some(s) = strategy {
        // SAFETY: `s` was returned by `GetAccessStrategy`.
        unsafe { FreeAccessStrategy(s) };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn scan_item_pointer_set(
    num: i32,
    blk: u32,
    off: u32,
    heap: *mut HostRel,
    snap: *mut HostSnap,
    slot: *mut HostSlot,
    info: *mut PgIndexInfo,
    estate: *mut PgExecutorState,
    vals: *mut u64,
    isnull: *mut bool,
) -> Result<bool, SiftError> {
    // SAFETY: caller passes a pinned buffer, live heap/snapshot/slot/info/estate, and output arrays.
    unsafe {
        pg_try_call(|| {
            let mut hit = ItemPointerData {
                ip_blkid: sift_pg_sys::pg::BlockIdData { bi_hi: (blk >> 16) as u16, bi_lo: (blk & 0xFFFF) as u16 },
                ip_posid: off as u16,
            };
            let mut ht: HeapTupleData = core::mem::zeroed();
            LockBuffer(num, BufferLockMode::BUFFER_LOCK_SHARE);
            let ok = heap_hot_search_buffer(&mut hit, heap.cast(), num, snap.cast(), &mut ht, ptr::null_mut(), true);
            LockBuffer(num, BufferLockMode::BUFFER_LOCK_UNLOCK);
            if ok {
                IncrBufferRefCount(num);
                ExecStorePinnedBufferHeapTuple(&mut ht, slot.cast(), num);
                FormIndexDatum(info.cast(), slot.cast(), estate.cast(), vals.cast(), isnull);
            }
            ok
        })
    }
}

pub(crate) fn create_executor_state(
    slot: Option<&HostSlot>,
) -> Result<(*mut PgExecutorState, *mut PgExprContext), SiftError> {
    // SAFETY: creates a PostgreSQL `EState` and per-tuple `ExprContext`.
    unsafe {
        pg_try_call(|| {
            let es: *mut EState = CreateExecutorState();
            if (*es).es_per_tuple_exprcontext.is_null() {
                (*es).es_per_tuple_exprcontext = CreateExprContext(es);
            }
            let ec: *mut ExprContext = (*es).es_per_tuple_exprcontext;
            (*ec).ecxt_scantuple = slot.map_or(ptr::null_mut(), |s| ptr::from_ref(s).cast_mut().cast());
            (es.cast(), ec.cast())
        })
    }
}

pub(crate) fn reset_expr_context(ec: &PgExprContext) -> Result<(), SiftError> {
    // SAFETY: `ec` is a live `ExprContext`.
    unsafe { pg_try_call(|| ReScanExprContext(ptr::from_ref(ec).cast_mut().cast())) }
}

pub(crate) fn exec_clear_tuple(slot: &HostSlot) -> Result<(), SiftError> {
    // SAFETY: `slot` is a live `TupleTableSlot`.
    unsafe {
        pg_try_call(|| {
            let _ = ExecClearTuple(ptr::from_ref(slot).cast_mut().cast());
        })
    }
}

pub(crate) fn datum_estimate_space(bd: u64, attbyval: bool, attlen: i32) -> Result<(u64, *mut c_char), SiftError> {
    // SAFETY: `bd` is a valid PostgreSQL `Datum` matching `(attbyval, attlen)`.
    unsafe {
        pg_try_call(|| {
            let sz = datumEstimateSpace(bd as Datum, false, attbyval, c_int::from(attlen as i16)) as u64;
            (sz, ptr::null_mut())
        })
    }
}

pub(crate) unsafe fn datum_serialize(
    kp: *mut c_void,
    bd: u64,
    attbyval: bool,
    attlen: i32,
) -> Result<*mut c_char, SiftError> {
    // SAFETY: `kp` has enough room from `datum_estimate_space` for `bd`.
    unsafe {
        pg_try_call(|| {
            let mut p = kp.cast::<c_char>();
            datumSerialize(bd as Datum, false, attbyval, c_int::from(attlen as i16), &mut p);
            p
        })
    }
}

pub(crate) unsafe fn datum_restore(ptr: *mut c_void) -> Result<(u64, *mut c_char), SiftError> {
    // SAFETY: `ptr` points to a datum previously serialized by `datum_serialize`.
    unsafe {
        pg_try_call(|| {
            let mut p = ptr.cast::<c_char>();
            let mut isn = false;
            let val = datumRestore(&mut p, &mut isn) as u64;
            (val, p)
        })
    }
}

pub(crate) fn scan_get_base_type(
    ptr: Option<&HostRel>,
    rtd: u32,
    flag: bool,
) -> Result<(u32, u32, bool, i32, i32, u32, bool), SiftError> {
    // SAFETY: `ptr` is null or a live index relation.
    unsafe {
        pg_try_call(|| {
            let base = if rtd != InvalidOid { getBaseType(rtd) } else { InvalidOid };
            let opc = if flag && base != InvalidOid { GetDefaultOpClass(base, BTREE_AM_OID) } else { InvalidOid };
            let Some(rel) = ptr else {
                return (base, opc, false, 0, 0, 0, false);
            };
            let bt = rel.as_ptr().cast::<RelationData>();
            let ix = (*bt).rd_index;
            let is_btree = (*(*bt).rd_rel).relam == BTREE_AM_OID;
            let attno = i32::from(*(*ix).indkey.values.as_ptr());
            let indopt = i32::from(*(*bt).rd_indoption);
            let opfam = *(*bt).rd_opfamily;
            let usable = (*ix).indisvalid
                && (*ix).indisready
                && (*ix).indislive
                && RelationGetIndexPredicate(bt).is_null()
                && (!(*ix).indcheckxmin
                    || TransactionIdPrecedes(HeapTupleHeaderGetXmin((*(*bt).rd_indextuple).t_data), TransactionXmin));
            (base, opc, is_btree, attno, indopt, opfam, usable)
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_scan_key_entry_initialize(
    ptr: &HostRel,
    rg: bool,
    flag: bool,
    value: u64,
    flag2: bool,
    value2: u64,
    heap: &HostRel,
    snap: &HostSnap,
) -> Result<*mut HostIndexScan, SiftError> {
    // SAFETY: `ptr`, `heap`, and `snap` are live PostgreSQL handles.
    unsafe {
        pg_try_call(|| {
            let mut keys: [ScanKeyData; 2] = core::mem::zeroed();
            let mut nk = 0usize;
            let bt = ptr.as_ptr().cast::<RelationData>();
            let tp = *(*bt).rd_opcintype;
            let opf = *(*bt).rd_opfamily;
            if rg {
                ScanKeyEntryInitialize(
                    &mut keys[nk],
                    (SK_ISNULL | SK_SEARCHNULL) as c_int,
                    1,
                    BTEqualStrategyNumber as u16,
                    InvalidOid,
                    InvalidOid,
                    InvalidOid,
                    0,
                );
                nk += 1;
            }
            if flag {
                let op = get_opcode(pg_get_opfamily_member(opf, tp, tp, BTGreaterEqualStrategyNumber as i16));
                ScanKeyInit(&mut keys[nk], 1, BTGreaterEqualStrategyNumber as u16, op, value as Datum);
                nk += 1;
            }
            if flag2 {
                let op = get_opcode(pg_get_opfamily_member(opf, tp, tp, BTLessStrategyNumber as i16));
                ScanKeyInit(&mut keys[nk], 1, BTLessStrategyNumber as u16, op, value2 as Datum);
                nk += 1;
            }
            let sc = index_beginscan_compat(heap.as_ptr().cast(), bt, snap.as_ptr().cast(), nk as c_int);
            index_rescan(sc, keys.as_mut_ptr(), nk as c_int, ptr::null_mut(), 0);
            sc.cast()
        })
    }
}

pub(crate) unsafe fn reindex_is_processing_index(
    ptr: *mut HostRel,
    flag2: bool,
    vers: *mut c_void,
) -> Result<(bool, u32, u32), SiftError> {
    // SAFETY: `ptr` is a live index relation and `vers` matches callback 14 when `flag2`.
    unsafe {
        pg_try_call(|| {
            let idx = ptr.cast::<RelationData>();
            let relid = (*idx).rd_id;
            let processing = ReindexIsProcessingIndex(relid);
            if flag2 {
                let cr = table_open(RelationRelationId, AccessShareLock as c_int);
                let mut sk: ScanKeyData = core::mem::zeroed();
                ScanKeyInit(&mut sk, Anum_pg_class_oid as i16, BTEqualStrategyNumber as u16, F_OIDEQ, relid as Datum);
                let sc = systable_beginscan(cr, ClassOidIndexId, true, &raw mut SnapshotAnyData, 1, &mut sk);
                loop {
                    let tp = systable_getnext(sc);
                    if tp.is_null() {
                        break;
                    }
                    let hdr = &*(*tp).t_data;
                    let tup = opt_slice((*tp).t_data.cast::<u8>(), (*tp).t_len as usize);
                    let f = &*tup[usize::from(hdr.t_hoff)..].as_ptr().cast::<FormData_pg_class>();
                    let _ = sift_rs_f1a1_cb(
                        14,
                        PgRef::from_raw(vers),
                        PgRef::from_raw(f.relfilenode as usize as *mut c_void),
                        PgRef::from_raw(f.reltablespace as usize as *mut c_void),
                        PgRef::from_raw(tid_key(&(*tp).t_self) as usize as *mut c_void),
                        tid_key(&hdr.t_ctid),
                    );
                }
                systable_endscan(sc);
                table_close(cr, AccessShareLock as c_int);
            }
            (processing, MyDatabaseTableSpace, MyDatabaseId)
        })
    }
}

pub(crate) fn meta_peek_format(view: &HostRel) -> Result<(i32, u32), SiftError> {
    // SAFETY: `view` is a live relation handle.
    unsafe {
        pg_try_call(|| {
            let pk = crate::host::sift_meta_peek_format(view.as_ptr());
            (pk.status as i32, u32::from(pk.major))
        })
    }
}

pub(crate) fn seg_set_xstamp(ptr: &mut SiftSegEntry, next: u32) -> Result<(), SiftError> {
    // SAFETY: `SiftSegEntry` handle has the layout of `sift_pg_bm25::SiftSegEntry`.
    let entry = unsafe { &mut *ptr::from_mut(ptr).cast::<sift_pg_bm25::SiftSegEntry>() };
    crate::maint::merge::exec::seg_set_xstamp(entry, SiftXStampC { next, base: 0, open: 0 });
    Ok(())
}
