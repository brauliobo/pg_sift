use super::outputs::*;
use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftF2PartPin, CSiftPartDesc};
use crate::f2::storage::root::plan::order::{CAutoCandInfo, SampleVisitFn};
use crate::storage::root::plan::choices::sift_f2s3_index_choices_rs;
use crate::storage::root::plan::cluster::sift_f2s3_col_clustering_sql_rs;
use crate::storage::root::plan::cost_host::{sift_f2s3_ord_pathlist_rs, sift_f2s3_ord_withhold_rs};
use crate::storage::root::rel::rel::{sift_f2_rel, sift_f2_scope_key_order};
use crate::storage::root::stor::gbuf::{sift_f2_pin_hold, sift_f2_pin_unhold};
use crate::storage::root::trampolines::sift_f2_scan_pin;
use core::cell::Cell;
use core::ffi::{c_char, c_int};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostCallInfo, HostPlannerInfo, HostRel, HostSlot, HostSnap, SiftErrBuf, SiftStatus};
use sift_f2_wire::cost_est::NativeOrderCol;
use sift_pg_base::abi::engine::{CSiftColSample, CSiftColSampleRow};
use sift_pg_base::abi::sift_types::SiftColDef;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_col::am::connection_api::{sift_attr_is_fk, sift_attr_is_unique, sift_conn_route_check_parents};
use sift_pg_col::am::index_api::{
    sift_col_handed_sel, sift_col_ops, sift_col_plan_rel, sift_col_rel, sift_conn_parents,
};
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_col::am::tramps::{
    sift_col_is_scope_journal, sift_col_key_order_auto_pending, sift_col_options_connect, sift_col_options_key_order,
    sift_col_options_row_key, sift_col_paths_redecide,
};
use sift_pg_col::host::types::{CSiftConnParent, SiftLeafClust};
use sift_pg_col::track::host::{sift_col_hear_lock_briefly, sift_col_swap_origin, sift_col_track_deaf};
use sift_pg_col::track::swap::sift_col_ric_origin;
use sift_pg_sys::pg::{
    self, ATTSTATSSLOT_NUMBERS, AccessShareLock, ArrayType, AttStatsSlot, BLCKSZ, BTEqualStrategyNumber,
    BTLessStrategyNumber, Const, Datum, F_EQSEL, FirstLowInvalidHeapAttributeNumber, ForkNumber, IndexClause,
    IndexOptInfo, IndexPath, InvalidOid, ItemPointerData, JoinType, List, ListCell, NoLock, Node, NodeTag, OpExpr,
    Path, PlannerInfo, PointerGetDatum, RangeTblEntry, RelOptInfo, RelabelType, Relation, RestrictInfo, ReturnSetInfo,
    RowCompareExpr, STATISTIC_KIND_CORRELATION, ScalarArrayOpExpr, ScanDirection, ShareLock, ShareRowExclusiveLock,
    ShareUpdateExclusiveLock, SysCacheIdentifier, TEXTOID, TargetEntry, Var, set_rel_pathlist_hook_type,
};
use sift_pg_table::types::CSiftF2Rel;

sift_pg_base::pg_extern! {
    pub fn sift_pg_f1_col_set_option(
        index: *mut HostRel,
        name: *const c_char,
        value: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

macro_rules! set_col_option {
    ($index:expr, $name:expr, $value:expr) => {{
        if let Err(e) = sift_pg_base::host_result!(sift_pg_f1_col_set_option($index, $name, $value)) {
            crate::storage::common::raise_sift_err(e);
        }
    }};
}

thread_local! {
    static PREV_REL_INFO: Cell<sift_pg_sys::version::RelInfoHookFn> = const { Cell::new(None) };
    static PREV_PATHLIST: Cell<set_rel_pathlist_hook_type> = const { Cell::new(None) };
}

macro_rules! agg {
    ($f:ident) => {
        (crate::host::bindings().agg.$f)
    };
}

macro_rules! f2r_try {
    ($name:ident($($arg:ident: $ty:ty),* $(,)?) => $body:expr) => {
        pub fn $name($($arg: $ty,)* err: *mut SiftErrBuf) -> SiftStatus {
            unsafe { sift_pg_base::pg::pg_try_eb(err, || { $body }) }
        }
    };
}

macro_rules! f2r_plain {
    ($name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr) => {
        pub fn $name($($arg: $ty),*) -> $ret {
            #[allow(unused_unsafe)] unsafe { $body }
        }
    };
    ($name:ident($($arg:ident: $ty:ty),* $(,)?) => $body:expr) => {
        pub fn $name($($arg: $ty),*) {
            #[allow(unused_unsafe)] unsafe { $body }
        }
    };
}

macro_rules! ord_key_type {
    ($t:expr) => {
        matches!($t, INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
    };
}

macro_rules! ord_value {
    ($t:expr, $d:expr) => {
        if $t == INT2OID {
            i64::from($d as i16)
        } else if $t == INT4OID || $t == DATEOID {
            i64::from($d as i32)
        } else {
            $d as i64
        }
    };
}

macro_rules! cost_clauses_on {
    ($path:expr, $col:expr) => {{
        let mut l = ptr::null_mut();
        for ic in PgListRef::<IndexClause>::from_raw((*$path).indexclauses.cast()).iter().flatten() {
            if c_int::from((*ic.as_ptr()).indexcol) == $col {
                l = pg::lappend(l, (*ic.as_ptr()).rinfo.cast());
            }
        }
        l
    }};
}

macro_rules! cost_prefix_sel {
    ($root:expr, $path:expr, $sc:expr, $leaves:expr) => {{
        let mut p = ptr::null_mut();
        for &leaf in $leaves {
            let attno = (*$sc).cols()[usize::from(leaf)].attno;
            let cl = cost_clauses_on!($path, c_int::from(attno) - 1);
            if cl.is_null() {
                break;
            }
            p = pg::list_concat(p, cl);
        }
        if p.is_null() {
            1.0
        } else {
            pg::clauselist_selectivity(
                $root,
                p,
                (*(*(*$path).indexinfo).rel).relid as c_int,
                JoinType::JOIN_INNER,
                ptr::null_mut(),
            )
        }
    }};
}

fn copy_cstr_bytes(src: &[u8], dst: &mut [u8]) {
    if !dst.is_empty() {
        let n = src.len().min(dst.len() - 1);
        dst[..n].copy_from_slice(&src[..n]);
        dst[n] = 0;
    }
}

fn ptr_list(items: &[*mut core::ffi::c_void]) -> *mut List {
    items.iter().fold(ptr::null_mut(), |l, &p| unsafe { pg::lappend(l, p) })
}

macro_rules! hook_fn {
    ($name:ident($($arg:ident: $ty:ty),*) => $body:expr) => {
        unsafe extern "C-unwind" fn $name($($arg: $ty),*) {
            #[allow(unused_unsafe)] unsafe { $body }
        }
    };
}

hook_fn!(ord_pathlist_hook(root: *mut PlannerInfo, rel: *mut RelOptInfo, rti: pg::Index, rte: *mut RangeTblEntry) => {
    if let Some(prev) = PREV_PATHLIST.with(Cell::get) {
        prev(root, rel, rti, rte);
    }
    if sift_pg_sys::version::ROWCOMPARE_INDEX_QUALS {
        sift_f2s3_ord_pathlist_rs(PgRef::from_raw(root.cast()), PgRef::from_raw(rel.cast()));
    }
});

struct OrdRelInfoHook;
impl sift_pg_sys::version::RelInfoCallback for OrdRelInfoHook {
    fn prev() -> sift_pg_sys::version::RelInfoHookFn {
        PREV_REL_INFO.with(Cell::get)
    }
    fn on_rel(root: Option<&PlannerInfo>, rel: Option<&RelOptInfo>) {
        f2r_plain!(run(r: *const PlannerInfo, rl: *const RelOptInfo) => {
            sift_f2s3_ord_withhold_rs(PgRef::from_raw(r.cast_mut().cast()), PgRef::from_raw(rl.cast_mut().cast()));
        });
        run(root.map_or(ptr::null(), ptr::from_ref), rel.map_or(ptr::null(), ptr::from_ref));
    }
}

f2r_plain!(install_f2_ord_plan() => {
    let prev_ri = sift_pg_sys::version::install_rel_info_hook::<OrdRelInfoHook>();
    PREV_REL_INFO.with(|c| c.set(prev_ri));
    let prev_pl = core::mem::replace(&mut *(&raw mut pg::set_rel_pathlist_hook), Some(ord_pathlist_hook));
    PREV_PATHLIST.with(|c| c.set(prev_pl));
});

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_col_clustering(fcinfo: *mut HostCallInfo) -> usize {
    f2r_plain!(call_cluster(fc: *mut HostCallInfo) -> usize => {
        let f = fc.cast::<pg::FunctionCallInfoBaseData>();
        let relid = pg::PG_GETARG_DATUM(f, 0) as u32;
        let width = f64::from_bits(pg::PG_GETARG_DATUM(f, 1) as u64) / 100.0;
        let Some(fc_ref) = PgRef::from_raw(fc) else { return 0 };
        sift_f2s3_col_clustering_sql_rs(fc_ref, relid, width)
    });
    call_cluster(fcinfo)
}

f2r_plain!(sift_f2_index_choices(fcinfo: *mut HostCallInfo) -> usize => {
    let f = fcinfo.cast::<pg::FunctionCallInfoBaseData>();
    let relid = pg::PG_GETARG_DATUM(f, 0) as u32;
    let Ok((rel_addr, is_col)) = agg!(api_open_rel)(relid, AccessShareLock) else {
        (*f).isnull = true;
        return 0;
    };
    let rel: *mut HostRel = core::ptr::with_exposed_provenance_mut(rel_addr);
    pg::InitMaterializedSRF(f, 0);
    let rsi = (*f).resultinfo.cast::<ReturnSetInfo>();
    let types = [TEXTOID; 9];
    agg!(sift_api_check_desc)((*rsi).setDesc.cast(), types.as_ptr(), 9, 9);
    let qname = pg::quote_identifier((*(*rel.cast::<pg::RelationData>()).rd_rel).relname.data.as_ptr());
    if let Some(qn) = PgRef::from_raw(qname.cast_mut()) {
        sift_f2s3_index_choices_rs(&*rel, &mut *rsi, qn, is_col);
    }
    pg::relation_close(rel.cast(), AccessShareLock);
    (*f).isnull = true;
    0
});

f2r_try!(f2r_planner_indexes(root: *mut HostPlannerInfo, r: *mut RelOptInfo, out: *mut RootPlannerIndexes) => {
    let cam = (*sift_pg_base::pg::externs::sift_catalog()).col_am;
    let list = PgListRef::<IndexOptInfo>::from_raw((*r).indexlist.cast());
    let n = list.len();
    let arr = if n > 0 { pg::palloc(n * size_of::<*mut IndexOptInfo>()).cast::<*mut IndexOptInfo>() } else { ptr::null_mut() };
    let mut k = 0;
    let out_arr = if n > 0 { &mut *ptr::slice_from_raw_parts_mut(arr, n) } else { &mut [] };
    for ii in list.iter().flatten() {
        if (*ii.as_ptr()).relam == cam {
            out_arr[k] = ii.as_ptr();
            k += 1;
        }
    }
    (*out).indexes = arr.cast();
    (*out).glob = if root.is_null() { ptr::null_mut() } else { (*root.cast::<PlannerInfo>()).glob.cast() };
    (*out).count = k as i32;
});

f2r_try!(f2r_withhold_order(ii: *mut IndexOptInfo) => {
    let idx = if (*ii).hypothetical { ptr::null_mut() } else { pg::index_open((*ii).indexoid, NoLock) };
    if !idx.is_null() && sift_col_is_scope_journal(idx.cast()) {
        (*ii).amhasgettuple = false;
        (*ii).amhasgetbitmap = false;
        (*ii).sortopfamily = ptr::null_mut();
    } else if !(*ii).sortopfamily.is_null() && (idx.is_null() || !crate::storage::root::plan::cost::sift_f2_native_order_matches(&*idx.cast())) {
        (*ii).sortopfamily = ptr::null_mut();
    }
    if !idx.is_null() {
        pg::index_close(idx, NoLock);
    }
});

f2r_try!(f2r_ordered_paths(r: *mut RelOptInfo, out: *mut RootOrderedPaths) => {
    let cam = (*sift_pg_base::pg::externs::sift_catalog()).col_am;
    let plist = PgListRef::<Path>::from_raw((*r).pathlist.cast());
    let rlist = PgListRef::<RestrictInfo>::from_raw((*r).baserestrictinfo.cast());
    let (np, nr) = (plist.len(), rlist.len());
    let ps = if np > 0 { pg::palloc(np * size_of::<*mut Path>()).cast::<*mut Path>() } else { ptr::null_mut() };
    let rs = if nr > 0 { pg::palloc(nr * size_of::<*mut RestrictInfo>()).cast::<*mut RestrictInfo>() } else { ptr::null_mut() };
    let (mut kp, mut kr) = (0, 0);
    let ps_s = if np > 0 { &mut *ptr::slice_from_raw_parts_mut(ps, np) } else { &mut [] };
    let rs_s = if nr > 0 { &mut *ptr::slice_from_raw_parts_mut(rs, nr) } else { &mut [] };
    for p_ref in plist.iter().flatten() {
        let p = p_ref.as_ptr();
        if (*p).type_ == NodeTag::T_IndexPath && !(*p).pathkeys.is_null() && (*p).param_info.is_null() && (*(*p.cast::<IndexPath>()).indexinfo).relam == cam {
            ps_s[kp] = p;
            kp += 1;
        }
    }
    for ri_ref in rlist.iter().flatten() {
        let ri = ri_ref.as_ptr();
        let cl = (*ri).clause.cast::<Node>();
        if (*ri).security_level == 0 && !cl.is_null() && (*cl).type_ == NodeTag::T_RowCompareExpr && !sift_pg_sys::version::row_compare_is_eq(cl.cast()) {
            rs_s[kr] = ri;
            kr += 1;
        }
    }
    ((*out).paths, (*out).restrictions, (*out).npaths, (*out).nrestrictions) = (ps, rs, kp as i32, kr as i32);
});

f2r_plain!(f2r_compare_shape(ip: *mut IndexPath, ri: *mut RestrictInfo, out: *mut RootCompareShape) => {
    let rc = (*ri).clause.cast::<RowCompareExpr>();
    (*out).nargs = PgListRef::<Node>::from_raw((*rc).largs.cast()).len() as i32;
    (*out).nkeys = (*(*ip).indexinfo).nkeycolumns;
    (*out).present = PgListRef::<IndexClause>::from_raw((*ip).indexclauses.cast()).iter().flatten().any(|ic| (*ic.as_ptr()).rinfo == ri);
});

f2r_try!(f2r_compare_types(root: *mut HostPlannerInfo, r: *mut RelOptInfo, ip: *mut IndexPath, ri: *mut RestrictInfo, i: i32, out: *mut RootCompareTypes) => {
    let rc = (*ri).clause.cast::<RowCompareExpr>();
    let mut lf = PgListRef::<Node>::from_raw((*rc).largs.cast()).get(i as usize).map_or(ptr::null_mut(), PgRef::as_ptr);
    while !lf.is_null() && (*lf).type_ == NodeTag::T_RelabelType {
        lf = (*lf.cast::<RelabelType>()).arg.cast();
    }
    let rt = PgListRef::<Node>::from_raw((*rc).rargs.cast()).get(i as usize).map_or(ptr::null_mut(), PgRef::as_ptr);
    let ii = &*(*ip).indexinfo;
    let opno = sift_pg_base::pg::borrow::PgOidList::from_raw((*rc).opnos.cast()).get(i as usize).unwrap_or(InvalidOid);
    let fam = (&*ptr::slice_from_raw_parts(ii.opfamily, ii.nkeycolumns.max(0) as usize))[i as usize];
    let key = (&*ptr::slice_from_raw_parts(ii.indexkeys, ii.ncolumns.max(0) as usize))[i as usize];
    (*out).left_type = pg::exprType(lf);
    (*out).right_type = pg::exprType(rt);
    if !lf.is_null() && (*lf).type_ == NodeTag::T_Var {
        let v = &*lf.cast::<Var>();
        let relid = (*r).relid as c_int;
        if v.varno == relid
            && v.varlevelsup == 0
            && c_int::from(v.varattno) == key
            && !pg::contain_volatile_functions(rt)
            && !pg::bms_is_member(relid, pg::pull_varnos(root.cast(), rt))
            && pg::get_op_opfamily_strategy(opno, fam) != 0
        {
            let (mut st, mut lo, mut ro) = (0, InvalidOid, InvalidOid);
            pg::get_op_opfamily_properties(opno, fam, false, &raw mut st, &raw mut lo, &raw mut ro);
            (*out).matches = pg::get_opfamily_proc(fam, lo, ro, 1) != InvalidOid;
        }
    }
});

f2r_try!(f2r_compare_path(root: *mut HostPlannerInfo, ip: *mut IndexPath, ri: *mut RestrictInfo, count: i32, out: *mut *mut IndexPath) => {
    let irc = pg::copyObjectImpl((*ri).clause.cast()).cast::<RowCompareExpr>();
    let ic = pg::palloc0(size_of::<IndexClause>()).cast::<IndexClause>();
    (*ic).type_ = NodeTag::T_IndexClause;
    (*irc).opfamilies = ptr::null_mut();
    let mut cols = ptr::null_mut();
    let fams = &*ptr::slice_from_raw_parts((*(*ip).indexinfo).opfamily, (*(*ip).indexinfo).nkeycolumns.max(0) as usize);
    for k in 0..count {
        (*irc).opfamilies = pg::lappend_oid((*irc).opfamilies, fams[k as usize]);
        cols = pg::lappend_int(cols, k);
    }
    let simple = pg::make_restrictinfo(root.cast(), irc.cast(), true, false, false, false, 0, ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    (*ic).rinfo = ri;
    (*ic).indexquals = pg::list_make1_impl(NodeTag::T_List, ListCell { ptr_value: simple.cast() });
    (*ic).lossy = true;
    (*ic).indexcols = cols;
    let clauses = pg::lappend(pg::list_copy((*ip).indexclauses), ic.cast());
    *out = pg::create_index_path(
        root.cast(), (*ip).indexinfo, clauses, (*ip).indexorderbys, (*ip).indexorderbycols,
        (*ip).path.pathkeys, (*ip).indexscandir, (*ip).path.pathtype == NodeTag::T_IndexOnlyScan,
        ptr::null_mut(), 1.0, false,
    );
});

f2r_try!(f2r_add_path(r: *mut RelOptInfo, path: *mut sift_abi::PgNode) => pg::add_path(r, path.cast()));

f2r_try!(f2r_cost_inputs(root: *mut HostPlannerInfo, path: *mut sift_abi::PgNode, out: *mut RootCostInputs) => {
    let ip = path.cast::<IndexPath>();
    let index = (*ip).indexinfo;
    let irel = pg::index_open((*index).indexoid, AccessShareLock);
    let r = &*sift_col_plan_rel(irel.cast()).cast::<CSiftColRel>();
    let f = &*sift_f2_rel(irel.cast()).cast::<CSiftF2Rel>();
    let sc = r.schema.cast::<CSiftColSchema>();
    let mut ft = 1.0f64;
    for tc in f.spec.time_cols {
        if tc > 0 {
            let leaf = [(tc - 1) as u16];
            ft = ft.min(cost_prefix_sel!(root.cast(), ip, sc, &leaf));
        }
    }
    let mut nr = 0;
    let index_only = (*ip).path.pathtype == NodeTag::T_IndexOnlyScan;
    if index_only {
        let mut used = ptr::null_mut();
        let rel = (*index).rel;
        pg::pull_varattnos((*(*rel).reltarget).exprs.cast(), (*rel).relid, &raw mut used);
        for ri in PgListRef::<RestrictInfo>::from_raw((*rel).baserestrictinfo.cast()).iter().flatten() {
            pg::pull_varattnos((*ri.as_ptr()).clause.cast(), (*rel).relid, &raw mut used);
        }
        let keys = &*ptr::slice_from_raw_parts((*index).indexkeys, (*index).ncolumns.max(0) as usize);
        for (k, &att) in keys.iter().enumerate() {
            if att != 0 && cost_clauses_on!(ip, k as c_int).is_null() && pg::bms_is_member(c_int::from(att) - FirstLowInvalidHeapAttributeNumber, used) {
                nr += 1;
            }
        }
    }
    let nk = f.nkey();
    let kcols = f.key_cols();
    *out = RootCostInputs {
        irel: irel.cast(),
        glob: if root.is_null() { ptr::null_mut() } else { (*root.cast::<PlannerInfo>()).glob.cast() },
        ncols: (*index).ncolumns,
        nkeys: nk as i32,
        lead_col: if nk > 0 { c_int::from((*sc).cols()[usize::from(kcols[0])].attno) - 1 } else { -1 },
        nclauses: PgListRef::<IndexClause>::from_raw((*ip).indexclauses.cast()).len() as i32,
        nrest: nr,
        index_only,
        has_pathkeys: !(*ip).path.pathkeys.is_null(),
        has_sortopfamily: !(*index).sortopfamily.is_null(),
        has_epoch: f.epoch_kind != 0,
        buffers: pg::NBuffers as u32,
        max_vals: crate::c::limit_of(c"point_values", 4096) as u32,
        max_comp: crate::c::limit_of(c"point_comp", 4) as u32,
        random_page_cost: pg::random_page_cost,
        cpu_operator_cost: pg::cpu_operator_cost,
        cpu_index_tuple_cost: pg::cpu_index_tuple_cost,
        seq_page_cost: pg::seq_page_cost,
        index_pages: f64::from((*index).pages),
        f_time: ft,
        sel: sift_col_handed_sel(root.as_mut(), ip.as_ref(), true),
        f_mark: if nk > 0 { cost_prefix_sel!(root.cast(), ip, sc, &kcols[..nk]) } else { 1.0 },
        rel_tuples: (*(*index).rel).tuples,
    };
});

f2r_try!(f2r_correlation(root: *mut HostPlannerInfo, path: *mut sift_abi::PgNode, out: *mut f64) => {
    let index = (*path.cast::<IndexPath>()).indexinfo;
    let rp = root.cast::<PlannerInfo>();
    let rti = (*(*index).rel).relid;
    let rte = if !(*rp).simple_rte_array.is_null() {
        (&*ptr::slice_from_raw_parts((*rp).simple_rte_array, (*rp).simple_rel_array_size.max(0) as usize))[rti as usize]
    } else {
        PgListRef::<RangeTblEntry>::from_raw((*(*rp).parse).rtable.cast()).get((rti - 1) as usize).map_or(ptr::null_mut(), PgRef::as_ptr)
    };
    let st = pg::SearchSysCache3(SysCacheIdentifier::STATRELATTINH, pg::ObjectIdGetDatum((*rte).relid), pg::Int16GetDatum(*(*index).indexkeys as i16), usize::from((*rte).inh));
    let mut lc = 0.0f64;
    if !st.is_null() {
        let mut sl = MaybeUninit::<AttStatsSlot>::uninit();
        let op = pg::get_opfamily_member(*(*index).sortopfamily, *(*index).opcintype, *(*index).opcintype, BTLessStrategyNumber as i16);
        if pg::get_attstatsslot(sl.as_mut_ptr(), st, STATISTIC_KIND_CORRELATION as c_int, op, ATTSTATSSLOT_NUMBERS) {
            let sp = sl.as_mut_ptr();
            if (*sp).nnumbers == 1 {
                lc = f64::from(if *(*index).reverse_sort { -*(*sp).numbers } else { *(*sp).numbers });
            }
            pg::free_attstatsslot(sp);
        }
        pg::ReleaseSysCache(st);
    }
    *out = lc;
});

f2r_try!(f2r_column_clauses(root: *mut HostPlannerInfo, path: *mut sift_abi::PgNode, col: i32, out: *mut RootColumnClauses) => {
    let ip = path.cast::<IndexPath>();
    let clauses = cost_clauses_on!(ip, col);
    let list = PgListRef::<RestrictInfo>::from_raw(clauses.cast());
    let n = list.len();
    if n > 0 {
        let index = (*ip).indexinfo;
        let arr = pg::palloc(n * size_of::<*mut RestrictInfo>()).cast::<*mut RestrictInfo>();
        let out_arr = &mut *ptr::slice_from_raw_parts_mut(arr, n);
        for (k, ri) in list.iter().flatten().enumerate() {
            out_arr[k] = ri.as_ptr();
        }
        let tle = PgListRef::<TargetEntry>::from_raw((*index).indextlist.cast()).get(col as usize).map_or(ptr::null_mut(), PgRef::as_ptr);
        (*out).clauses = arr;
        (*out).count = n as i32;
        (*out).expr_type = pg::exprType((*tle).expr.cast());
        (*out).family = (&*ptr::slice_from_raw_parts((*index).opfamily, (*index).nkeycolumns.max(0) as usize))[col as usize];
        (*out).selectivity = pg::clauselist_selectivity(root.cast(), clauses, (*(*index).rel).relid as c_int, JoinType::JOIN_INNER, ptr::null_mut());
    }
});

f2r_try!(f2r_filter_clause(root: *mut HostPlannerInfo, ri: *mut RestrictInfo, fam: u32, out: *mut RootFilterClause) => {
    let cl = (*ri).clause.cast::<Node>();
    if (*cl).type_ == NodeTag::T_ScalarArrayOpExpr {
        let op = &*cl.cast::<ScalarArrayOpExpr>();
        let arr = PgListRef::<Node>::from_raw(op.args.cast()).get(1).map_or(ptr::null_mut(), PgRef::as_ptr);
        (*out).kind = 3;
        (*out).array = arr.cast();
        (*out).equality = pg::get_op_opfamily_strategy(op.opno, fam) == BTEqualStrategyNumber;
        (*out).is_const = !arr.is_null() && (*arr).type_ == NodeTag::T_Const;
        (*out).use_or = op.useOr;
        if (*out).is_const {
            (*out).nonnull = !(*arr.cast::<Const>()).constisnull;
            (*out).length = agg!(sift_agg_const_array_len)(PgRef::from_raw(arr));
        }
        (*out).estimate = pg::estimate_array_length(root.cast(), arr) as i64;
    } else if (*cl).type_ == NodeTag::T_NullTest {
        (*out).kind = 1;
    } else if (*cl).type_ == NodeTag::T_OpExpr {
        (*out).kind = 2;
        (*out).equality = pg::get_op_opfamily_strategy((*cl.cast::<OpExpr>()).opno, fam) == BTEqualStrategyNumber;
    }
});

f2r_try!(f2r_in_lists_cost(path: *mut sift_abi::PgNode, items: *const *mut core::ffi::c_void, count: i32, out: *mut f64) => {
    let l = ptr_list(if items.is_null() || count <= 0 { &[] } else { &*ptr::slice_from_raw_parts(items, count as usize) });
    *out = agg!(sift_agg_in_lists_cost)(PgRef::from_raw((*path.cast::<IndexPath>()).indexinfo.cast()), PgListRef::from_raw(l.cast()));
});

f2r_try!(f2r_num_groups(root: *mut HostPlannerInfo, path: *mut sift_abi::PgNode, items: *const *mut core::ffi::c_void, count: i32, out: *mut f64) => {
    let l = ptr_list(if items.is_null() || count <= 0 { &[] } else { &*ptr::slice_from_raw_parts(items, count as usize) });
    let tuples = (*(*(*path.cast::<IndexPath>()).indexinfo).rel).tuples.max(1.0);
    *out = pg::estimate_num_groups(root.cast(), l, tuples, ptr::null_mut(), ptr::null_mut());
});

f2r_try!(f2r_card_range(path: *mut sift_abi::PgNode, irel: *mut HostRel, out: *mut RootCardRange) => {
    let index = (*path.cast::<IndexPath>()).indexinfo;
    let vw = if (*index).hypothetical {
        ptr::null()
    } else {
        agg!(sift_agg_rel_card_view)((*index).indexoid, false).cast::<sift_pg_col::host::types::SiftCardStatsView>()
    };
    if let Some(s) = vw.as_ref() {
        let col = u32::from((*sift_f2_rel(irel).cast::<CSiftF2Rel>()).key_cols()[0]);
        if col < s.ncols {
            if let Some(ensure_fn) = s.ensure_col {
                ensure_fn(vw, col);
            }
            if !s.cols.is_null() {
                let cs = &(&*ptr::slice_from_raw_parts(s.cols, s.ncols as usize))[col as usize];
                if (cs.flags & 1) != 0 {
                    ((*out).has_range, (*out).min_value, (*out).max_value) = (true, cs.min_i64, cs.max_i64);
                }
            }
        }
    }
});

f2r_try!(f2r_array_values(constant: *mut sift_abi::PgNode, values: *mut i64, capacity: i32, out: *mut RootArrayValues) => {
    let at = pg::pg_detoast_datum(pg::DatumGetPointer((*constant.cast::<Const>()).constvalue)).cast::<ArrayType>();
    let et = (*at).elemtype;
    (*out).length = f64::from(agg!(sift_agg_const_array_len)(PgRef::from_raw(constant.cast())));
    if ord_key_type!(et) {
        let (mut el, mut eb, mut ea) = (0i16, false, 0 as c_char);
        let (mut elems, mut nulls, mut ne) = (ptr::null_mut::<Datum>(), ptr::null_mut::<bool>(), 0);
        pg::get_typlenbyvalalign(et, &raw mut el, &raw mut eb, &raw mut ea);
        pg::deconstruct_array(at, et, c_int::from(el), eb, ea, &raw mut elems, &raw mut nulls, &raw mut ne);
        if ne <= capacity {
            let ne = ne.max(0) as usize;
            let ns = if ne > 0 { &*ptr::slice_from_raw_parts(nulls, ne) } else { &[] };
            let es = if ne > 0 { &*ptr::slice_from_raw_parts(elems, ne) } else { &[] };
            let vs = if ne > 0 { &mut *ptr::slice_from_raw_parts_mut(values, capacity.max(0) as usize) } else { &mut [] };
            for (&is_null, &elem) in ns.iter().zip(es) {
                if !is_null {
                    vs[(*out).count as usize] = ord_value!(et, elem);
                    (*out).count += 1;
                }
            }
            (*out).fits = true;
        }
        pg::pfree(elems.cast());
        pg::pfree(nulls.cast());
    }
});

f2r_try!(f2r_point_clause(path: *mut sift_abi::PgNode, pos: i32, out: *mut RootPointClause) => {
    let ip = path.cast::<IndexPath>();
    let index = (*ip).indexinfo;
    let ic = PgListRef::<IndexClause>::from_raw((*ip).indexclauses.cast()).get(pos as usize).map_or(ptr::null_mut(), PgRef::as_ptr);
    let tle = PgListRef::<TargetEntry>::from_raw((*index).indextlist.cast()).get((*ic).indexcol as usize).map_or(ptr::null_mut(), PgRef::as_ptr);
    let expr = (*tle).expr.cast::<Node>();
    let cl = (*(*ic).rinfo).clause.cast::<Node>();
    let ec = pg::exprCollation(expr);
    (*out).col = c_int::from((*ic).indexcol);
    (*out).deterministic = ec == InvalidOid || pg::get_collation_isdeterministic(ec);
    (*out).expr = expr.cast();
    (*out).expr_type = pg::exprType(expr);
    if (*cl).type_ == NodeTag::T_OpExpr && pg::get_oprrest((*cl.cast::<OpExpr>()).opno) == F_EQSEL {
        (*out).values = 1;
    } else if (*cl).type_ == NodeTag::T_ScalarArrayOpExpr {
        let op = &*cl.cast::<ScalarArrayOpExpr>();
        if op.useOr && pg::get_oprrest(op.opno) == F_EQSEL {
            let arr = PgListRef::<Node>::from_raw(op.args.cast()).get(1).map_or(ptr::null_mut(), PgRef::as_ptr);
            (*out).values = agg!(sift_agg_const_array_len)(PgRef::from_raw(arr));
        }
    }
});

f2r_plain!(f2r_pages_fetched(root: *mut HostPlannerInfo, path: *mut IndexPath, pages: f64, index_pages: f64) -> f64 => {
    pg::index_pages_fetched(pages, (*(*path).indexinfo).pages.max(1), index_pages, root.cast())
});

f2r_plain!(f2r_cost_visit() => agg!(phase_visit)(30));

f2r_try!(f2r_index_size(rel: *mut HostRel, is_index: bool, out: *mut RootIndexSize) => {
    if is_index {
        let sc = (*sift_col_rel(rel).cast::<CSiftColRel>()).schema.cast::<CSiftColSchema>();
        (*out).ncols = (*sc).ncols() as i32;
    }
    (*out).blocks = pg::RelationGetNumberOfBlocksInFork(rel.cast(), ForkNumber::MAIN_FORKNUM);
});

f2r_try!(f2r_column_name(rel: *mut HostRel, col: i32, buf: *mut c_char, capacity: usize) => {
    let sc = (*sift_col_rel(rel).cast::<CSiftColRel>()).schema.cast::<CSiftColSchema>();
    let d = &(*sc).cols()[col as usize];
    let name = if !d.path.is_null() && *d.path != 0 {
        d.path
    } else {
        (*pg::TupleDescAttr((*rel.cast::<pg::RelationData>()).rd_att, (d.attno - 1) as usize)).attname.data.as_ptr()
    };
    if !buf.is_null() && capacity > 0 {
        copy_cstr_bytes(sift_pg_base::cstr::cstr_bytes(name), &mut *ptr::slice_from_raw_parts_mut(buf.cast::<u8>(), capacity));
    }
});

f2r_try!(f2r_emit_choice(rsi: *mut ReturnSetInfo, qname: *const c_char, choice: *const c_char, value: *const c_char, cost: *const c_char, why: *const c_char, off: *const c_char) => {
    let mut values = [0usize; 9];
    let nulls = [false, false, false, cost.is_null(), true, false, off.is_null(), true, false];
    values[0] = PointerGetDatum(pg::cstring_to_text(choice));
    values[1] = PointerGetDatum(pg::cstring_to_text(c"auto".as_ptr()));
    values[2] = PointerGetDatum(pg::cstring_to_text(value));
    if !cost.is_null() {
        values[3] = PointerGetDatum(pg::cstring_to_text(cost));
    }
    values[5] = PointerGetDatum(pg::cstring_to_text(why));
    if !off.is_null() {
        let rep = pg::replace_percent_placeholders(off, c"off".as_ptr(), c"s".as_ptr(), qname);
        values[6] = PointerGetDatum(pg::cstring_to_text(rep));
    }
    values[8] = PointerGetDatum(pg::cstring_to_text(c"FORMAT.md".as_ptr()));
    pg::tuplestore_putvalues((*rsi).setResult, (*rsi).setDesc, values.as_mut_ptr(), nulls.as_ptr().cast_mut());
});

f2r_try!(f2r_scalar_int(rel: *mut HostRel, col: i32, out: *mut bool) => {
    let sc = (*sift_col_rel(rel).cast::<CSiftColRel>()).schema.cast::<CSiftColSchema>();
    let d = &(*sc).cols()[col as usize];
    *out = d.store == 0 && d.kind == 0 && d.lane == 0;
});

f2r_try!(f2r_pin_part(rel: *mut HostRel, desc: *const CSiftPartDesc, part_id: u32, out: *mut *mut CSiftF2PartPin) => {
    let pin = sift_f2_scan_pin(rel, desc.cast(), part_id);
    *out = sift_f2_pin_hold(&*pin.cast()).cast();
});

f2r_plain!(f2r_unhold(pin: *mut CSiftF2PartPin) => sift_f2_pin_unhold(pin.cast()));

f2r_try!(f2r_emit_cluster(rsi: *mut ReturnSetInfo, idx: *mut HostRel, col: i32, units: i64, zones: *mut sift_col_am::cluster::SiftClusterZone, n: i64, nbad: i64, width: f64, scored: bool) => {
    let mut lc = SiftLeafClust {
        n: 0,
        useful_pct: 0.0,
        point: 0.0,
        range: 0.0,
        ideal: 0.0,
        depth: 0.0,
        corr: 0.0,
        has_range: false,
        has_corr: false,
        verdict: ptr::null(),
    };
    if scored {
        agg!(sift_col_leaf_clustering)(zones, n, nbad, width, &raw mut lc);
    }
    let sc = (*sift_col_rel(idx).cast::<CSiftColRel>()).schema.cast::<CSiftColSchema>();
    let def = ptr::from_ref(&(*sc).cols()[col as usize]).cast::<SiftColDef>();
    agg!(sift_col_emit_clustering_row)(rsi.as_mut(), idx.as_ref(), col, def.as_ref(), units, Some(&lc), scored);
});

f2r_try!(f2r_parents(rel: *mut HostRel, idx: *mut HostRel, tables: *mut u32, indexes: *mut u32, atts: *mut i16, out: *mut i32) => {
    let sp = agg!(sift_conn_specs)(idx.as_ref());
    let mut rf = [CSiftConnParent { table: 0, index: 0, spec: ptr::null() }; 32];
    let n = sift_conn_parents(rel, idx, sp.cast(), rf.as_mut_ptr());
    let len = n.max(0) as usize;
    if len > 0 {
        let (ts, idxs, atts_s) = (&mut *ptr::slice_from_raw_parts_mut(tables, len), &mut *ptr::slice_from_raw_parts_mut(indexes, len), &mut *ptr::slice_from_raw_parts_mut(atts, len));
        for i in 0..len {
            (ts[i], idxs[i], atts_s[i]) = (rf[i].table, rf[i].index, pg::get_attnum(rf[i].table, (*rf[i].spec).parent_key));
        }
    }
    if !sp.is_null() {
        agg!(sift_conn_specs_free)(sp);
    }
    *out = n;
});

f2r_try!(f2r_open_parent(table_oid: u32, index_oid: u32, out: *mut RootOpenParent) => {
    (*out).parent = pg::table_open(table_oid, NoLock).cast();
    (*out).idx = pg::index_open(index_oid, AccessShareLock).cast();
    (*out).tracking = (crate::host::bindings().f1.sift_col_track_on)((*out).idx);
});

f2r_try!(f2r_lock_parent(rel: *mut HostRel, brief: bool, out: *mut bool) => {
    let r: Relation = rel.cast();
    let oid = (*(*r).rd_rel).oid;
    *out = if brief {
        pg::CheckRelationLockedByMe(r, ShareRowExclusiveLock, true) || sift_col_hear_lock_briefly(oid, ShareRowExclusiveLock)
    } else {
        pg::CheckRelationLockedByMe(r, ShareLock, true) || pg::ConditionalLockRelationOid(oid, ShareUpdateExclusiveLock)
    };
});

f2r_plain!(f2r_close_parent(rel: *mut HostRel, idx: *mut HostRel, unlock: bool) => {
    if !idx.is_null() {
        pg::index_close(idx.cast(), if unlock { AccessShareLock } else { NoLock });
    }
    if !rel.is_null() {
        pg::table_close(rel.cast(), NoLock);
    }
});

f2r_try!(f2r_parent_index(rel: *mut HostRel, oid: u32, att: i16, enable_tracking: bool, out: *mut *mut HostRel) => {
    let pi = pg::index_open(oid, ShareUpdateExclusiveLock);
    if enable_tracking {
        if !(crate::host::bindings().f1.sift_col_track_on)(pi.cast()) {
            let name = pg::get_attname((*(*rel.cast::<pg::RelationData>()).rd_rel).oid, att, false);
            set_col_option!(pi.cast(), c"track_changes".as_ptr(), name);
        }
        pg::index_close(pi, NoLock);
    } else {
        *out = pi.cast();
    }
});

f2r_try!(f2r_route_parents(rel: *mut HostRel, idx: *mut HostRel, out: *mut bool) => {
    if sift_pg_base::cstr::cstr_bytes(sift_col_options_connect(idx.as_ref())) == b"auto" {
        agg!(sift_conn_auto)(rel.as_ref(), idx.as_ref());
    }
    sift_conn_route_check_parents(rel.as_ref(), idx.as_ref(), 2);
    *out = sift_col_ric_origin(idx) != InvalidOid;
});

f2r_try!(f2r_journal_info(rel: *mut HostRel, idx: *mut HostRel, out: *mut RootJournalInfo) => {
    agg!(phase_visit)(31);
    (*out).index_oid = (*(*idx.cast::<pg::RelationData>()).rd_rel).oid;
    (*out).heap_oid = (*(*rel.cast::<pg::RelationData>()).rd_rel).oid;
    (*out).tracking = (crate::host::bindings().f1.sift_col_track_on)(idx);
    (*out).has_origin = sift_col_ric_origin(idx) != InvalidOid;
});

f2r_try!(f2r_swap_origin(rel: *mut HostRel, idx: *mut HostRel, out: *mut u32) => {
    agg!(phase_visit)(31);
    *out = sift_col_swap_origin(rel.as_ref(), idx.as_ref(), false);
});

f2r_try!(f2r_native_order(rel: *mut HostRel, cols: *mut NativeOrderCol, out: *mut RootNativeOrder) => {
    let r_pg: Relation = rel.cast();
    let nk = c_int::from((*(*r_pg).rd_index).indnkeyatts);
    if !sift_col_is_scope_journal(rel)
        && (*sift_col_ops(rel.as_ref()).cast::<crate::storage::root::ops::CSiftColFormatOps>()).major == 2
        && nk <= 4
    {
        let r = &*sift_col_rel(rel).cast::<CSiftColRel>();
        if !r.stale && r.nscope == 0 {
            let f = &*sift_f2_rel(rel).cast::<CSiftF2Rel>();
            if f.nkey() == nk as usize {
                let sc = r.schema.cast::<CSiftColSchema>();
                let kcols = f.key_cols();
                let nk_u = nk.max(0) as usize;
                let indkeys = &*ptr::slice_from_raw_parts((&raw const (*(*r_pg).rd_index).indkey.values).cast::<i16>(), nk_u);
                let indopts = &*ptr::slice_from_raw_parts((*r_pg).rd_indoption, nk_u);
                let cols_s = if nk_u > 0 { &mut *ptr::slice_from_raw_parts_mut(cols, nk_u) } else { &mut [] };
                for k in 0..nk_u {
                    let kc = usize::from(kcols[k]);
                    let d = &(*sc).cols()[kc];
                    cols_s[k] = NativeOrderCol {
                        attno: d.attno,
                        indkey: indkeys[k],
                        indoption: indopts[k],
                        flags: d.flags,
                        cell_kind: f.kinds()[kc],
                        col_type: d.r#type,
                        lane: d.lane,
                        col_kind: d.kind,
                        sort_flags: f.spec.sort_flags[k],
                        path_empty: d.path.is_null() || *d.path == 0, pad: [0; 3],
                    };
                }
                ((*out).eligible, (*out).nkeys) = (true, nk);
            }
        }
    }
});

f2r_try!(f2r_visit_stored(rel: *mut HostRel, s: *const CSiftColSample, visit: SampleVisitFn, arg: *mut core::ffi::c_void) => {
    let slot = pg::MakeSingleTupleTableSlot((*rel.cast::<pg::RelationData>()).rd_att, &raw const pg::TTSOpsHeapTuple);
    let rows = if (*s).nrows > 0 { &*ptr::slice_from_raw_parts((*s).rows, (*s).nrows as usize) } else { &[] };
    for row in rows {
        pg::ExecStoreHeapTuple(row.tuple.cast(), slot, false);
        visit(slot.cast(), row.range, arg.cast());
    }
    pg::ExecDropSingleTupleTableSlot(slot);
});

f2r_try!(f2r_scan_range(rel: *mut HostRel, snap: *mut HostSnap, slot: *mut HostSlot, start: u32, len: u32, range: i32, limit: i32, seen: i32, visit: SampleVisitFn, arg: *mut core::ffi::c_void, out: *mut i32) => {
    let mut lo = ItemPointerData { ip_blkid: pg::BlockIdData { bi_hi: (start >> 16) as u16, bi_lo: start as u16 }, ip_posid: 1 };
    let end_blk = start + len - 1;
    let mut hi = ItemPointerData { ip_blkid: pg::BlockIdData { bi_hi: (end_blk >> 16) as u16, bi_lo: end_blk as u16 }, ip_posid: 0xffff };
    let scan = pg::table_beginscan_tidrange(rel.cast(), snap.cast(), &raw mut lo, &raw mut hi);
    *out = seen;
    while *out < limit && pg::table_scan_getnextslot_tidrange(scan, ScanDirection::ForwardScanDirection, slot.cast()) {
        *out += i32::from(visit(slot.cast(), range, arg.cast()));
    }
    pg::table_endscan(scan);
});

f2r_try!(f2r_scan_open(rel: *mut HostRel, out: *mut RootScanOpen) => {
    (*out).snap = pg::RegisterSnapshot(pg::GetTransactionSnapshot()).cast();
    (*out).slot = pg::table_slot_create(rel.cast(), ptr::null_mut()).cast();
});

f2r_plain!(f2r_scan_close(snap: *mut HostSnap, slot: *mut HostSlot) => {
    if !slot.is_null() {
        pg::ExecDropSingleTupleTableSlot(slot.cast());
    }
    if !snap.is_null() {
        pg::UnregisterSnapshot(snap.cast());
    }
});

struct SampleCopy {
    sample: *mut CSiftColSample,
    rows: *mut CSiftColSampleRow,
    range: i32,
    bytes: usize,
    limit: usize,
}

unsafe extern "C" fn ord_copy_cb(slot: *mut core::ffi::c_void, range: c_int, arg: *mut core::ffi::c_void) -> bool {
    f2r_plain!(step(slot: *mut HostSlot, range: c_int, copy: *mut SampleCopy) -> bool => {
        let mut free_tuple = false;
        let tuple = pg::ExecFetchSlotHeapTuple(slot.cast(), false, &raw mut free_tuple);
        let bytes = size_of::<pg::HeapTupleData>() + (*tuple).t_len as usize;
        if (*copy).range != range {
            ((*copy).range, (*copy).bytes) = (range, 0);
        }
        if (*copy).bytes + bytes <= (*copy).limit {
            (*copy).bytes += bytes;
            let idx = (*(*copy).sample).nrows as usize;
            (*(*copy).sample).nrows += 1;
            let rows = &mut *ptr::slice_from_raw_parts_mut((*copy).rows, (*(*copy).sample).capacity as usize);
            rows[idx] = CSiftColSampleRow { tuple: pg::heap_copytuple(tuple).cast(), range };
        }
        if free_tuple {
            pg::heap_freetuple(tuple);
        }
        true
    });
    step(slot.cast(), range, arg.cast())
}

f2r_try!(f2r_copy_sample(rel: *mut HostRel, s: *mut CSiftColSample, budget: usize) => {
    let mut copy = SampleCopy {
        sample: s,
        rows: pg::palloc((*s).capacity as usize * size_of::<CSiftColSampleRow>()).cast(),
        range: 0,
        bytes: 0,
        limit: 0,
    };
    if (*s).nranges > 0 {
        copy.limit = (BLCKSZ as usize).max(budget / (*s).nranges as usize);
        crate::storage::root::plan::order::sift_col_sample_visit(rel, s, ord_copy_cb, (&raw mut copy).cast());
    }
    (*s).rows = copy.rows;
});

f2r_try!(f2r_auto_paths(rel: *mut HostRel, idx: *mut HostRel, sample: *const CSiftColSample, out: *mut RootAutoPaths) => {
    if !pg::IsBinaryUpgrade && sift_pg_base::cstr::cstr_bytes(sift_col_options_row_key(idx)) == b"auto" && !sift_col_track_deaf(rel.as_ref()).is_null() {
        set_col_option!(idx, c"track_changes".as_ptr(), c"off".as_ptr());
    }
    if sift_col_paths_redecide(idx) {
        agg!(sift_col_auto_paths)(rel, idx, sample.cast());
    }
    let order = sift_col_options_key_order(idx);
    if *order != 0 {
        (*out).pending = sift_col_key_order_auto_pending(idx);
    }
    if *order == 0 || (*out).pending {
        let scope = sift_f2_scope_key_order(&*idx, sift_col_rel(idx).cast::<sift_abi::handles::SiftColRel>().as_ref());
        if !scope.is_null() {
            set_col_option!(idx, c"key_order".as_ptr(), pg::psprintf(c"auto: %s".as_ptr(), scope));
            (*out).pending = false;
        }
    }
    (*out).paths_pending = (*sift_col_rel(idx).cast::<CSiftColRel>()).paths_pending;
});

f2r_try!(f2r_candidates(rel: *mut HostRel, idx: *mut HostRel, candidates: *mut CAutoCandInfo, capacity: i32, out: *mut i32) => {
    let idx_pg: Relation = idx.cast();
    let natts_u = c_int::from((*(*idx_pg).rd_index).indnkeyatts).max(0) as usize;
    let indkeys = if natts_u > 0 { &*ptr::slice_from_raw_parts((&raw const (*(*idx_pg).rd_index).indkey.values).cast::<i16>(), natts_u) } else { &[] };
    let cands = if capacity > 0 { &mut *ptr::slice_from_raw_parts_mut(candidates, capacity as usize) } else { &mut [] };
    let mut n = 0;
    for (i, &h) in indkeys.iter().enumerate() {
        if n >= capacity {
            break;
        }
        let a = &*pg::TupleDescAttr((*idx_pg).rd_att, i);
        if h != 0 && ord_key_type!(a.atttypid) && !sift_pg_base::cstr::cstr_bytes(a.attname.data.as_ptr()).contains(&b',') {
            let cand = &mut cands[n as usize];
            n += 1;
            cand.hatt = h;
            cand.is_time = matches!(a.atttypid, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID);
            cand.is_fk = sift_attr_is_fk(rel, h);
            cand.is_unique = sift_attr_is_unique(rel, h);
            copy_cstr_bytes(sift_pg_base::cstr::cstr_bytes(a.attname.data.as_ptr()), &mut cand.name);
        }
    }
    *out = n;
});

f2r_try!(f2r_sample_values(rel: *mut HostRel, s: *const CSiftColSample, hatts: *const i16, nc: i32, rows: u32, vals: *mut i64, nulls: *mut bool) => {
    let desc = (*rel.cast::<pg::RelationData>()).rd_att;
    let nc_u = nc.max(0) as usize;
    let total = rows as usize * nc_u;
    if total == 0 { return; }
    let srows = &*ptr::slice_from_raw_parts((*s).rows, (*s).nrows as usize);
    let hatts_s = &*ptr::slice_from_raw_parts(hatts, nc_u);
    let nulls_s = &mut *ptr::slice_from_raw_parts_mut(nulls, total);
    let vals_s = &mut *ptr::slice_from_raw_parts_mut(vals, total);
    for r in 0..rows {
        let tup = srows[((u64::from(r) * (*s).nrows as u64) / u64::from(rows)) as usize].tuple.cast();
        for (i, &hatt) in hatts_s.iter().enumerate() {
            let mut isnull = false;
            let d = pg::heap_getattr(tup, c_int::from(hatt), desc, &mut isnull);
            let t = (*pg::TupleDescAttr(desc, (hatt - 1) as usize)).atttypid;
            let idx = r as usize * nc_u + i;
            nulls_s[idx] = isnull;
            if !isnull {
                vals_s[idx] = ord_value!(t, d);
            }
        }
    }
});

f2r_try!(f2r_set_key_order(rel: *mut HostRel, idx: *mut HostRel, entity: i16, time_att: i16) => {
    let relid = (*(*rel.cast::<pg::RelationData>()).rd_rel).oid;
    let first = if entity > 0 { pg::get_attname(relid, entity, false) } else { ptr::null_mut() };
    let second = if time_att > 0 { pg::get_attname(relid, time_att, false) } else { ptr::null_mut() };
    let opt = if !first.is_null() && !second.is_null() {
        pg::psprintf(c"auto: %s, %s".as_ptr(), first, second)
    } else {
        let name = if !first.is_null() { first } else if !second.is_null() { second } else { c"".as_ptr() };
        pg::psprintf(c"auto: %s".as_ptr(), name)
    };
    set_col_option!(idx, c"key_order".as_ptr(), opt);
});
