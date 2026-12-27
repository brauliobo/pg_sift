//! Planner cost extraction, ordered/address path generation, and rel-info hooks
//! for Format 1 AM scan.

use crate::abi::pg_req::{ParallelWorker, RootOptions};
use crate::leaf::pg;
use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::pg_leaf;

use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;

use crate::amscan::cost_ranges::{CostPlanInC, CostQualC};

use crate::col::scope::make::sift_rs_scope_journal_managed;
use crate::common::check_host_st;
use crate::host::sift_rs_col_is_scope_journal;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, index_close, index_open, list_free, list_len, list_nth_ptr, mcxt_switch,
    opt_str, palloc_cur,
};
use crate::root::rel_cache::leaf_cache_entry;
use crate::table::col_am::preds::sift_rs_col_handed_sel;
use crate::table::col_am::rel::sift_rs_col_plan_memo;

use crate::abi::pg_req::{
    F1A_FIRST_LOW_INVALID_ATTNO as FIRST_LOW_INVALID_ATTNO, F1A_TAG_CONST as TAG_CONST,
    F1A_TAG_NULL_TEST as TAG_NULL_TEST, F1A_TAG_OPER_EXPR as TAG_OPER_EXPR,
    F1A_TAG_SAO_EXPR as TAG_SAO_EXPR,
};
use crate::consts::{BT_EQUAL, BT_GREATER, BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL};
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_col_am::preds::COL_STRAT_LIKE;

const COL_STRAT_STARTS_WITH: i32 = 8;
const SIFT_COST_COL_US_PER_UNIT: f64 = 1.75;
const F1_CGORD_OL_WHOLE: u8 = 1;

#[derive(Copy, Clone)]
struct SetMemoEntry {
    arr: *mut u8,
    arr_sz: usize,
    keys: *mut i64,
    nkeys: c_int,
}

impl Default for SetMemoEntry {
    fn default() -> Self {
        Self {
            arr: ptr::null_mut(),
            arr_sz: 0,
            keys: ptr::null_mut(),
            nkeys: 0,
        }
    }
}

struct SetMemoState {
    entries: [SetMemoEntry; 4],
    used: usize,
    memo_plan: u64,
}

thread_local! {
    static SET_MEMO: RefCell<SetMemoState> = RefCell::new(SetMemoState {
        entries: [SetMemoEntry::default(); 4],
        used: 0,
        memo_plan: 0,
    });
}

#[derive(Copy, Clone)]
pub(super) struct CostEnv {
    pub seq_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_index_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub enable_col_scan: bool,
    pub enable_agg: bool,
    pub col_am_oid: u32,
}

pub(super) fn cost_env() -> CostEnv {
    let r = unsafe { pg::col_am_oid() }.unwrap_or_default();
    CostEnv {
        seq_page_cost: r.1,
        cpu_tuple_cost: r.2,
        cpu_index_tuple_cost: r.3,
        cpu_operator_cost: r.4,
        enable_col_scan: r.5,
        enable_agg: r.6,
        col_am_oid: r.7,
    }
}

pub(super) unsafe fn is_scope_journal_rel(rel: *mut HostRel) -> Result<bool, SiftError> {
    let rk = unsafe { opt_str(rel, 0) };
    // SAFETY: caller upholds PG leaf call invariants.
    let rc =
        unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 0, i32s_2: 6, p0: rel).try_run()? };
    let conn = rc.p1.cast::<c_char>();
    // SAFETY: `rk` and `conn` are valid NUL-terminated strings or null.
    Ok(unsafe { sift_rs_col_is_scope_journal(rk, conn) })
}

pub(super) fn scope_journal_managed(oid: u32) -> Result<bool, SiftError> {
    let mut out = false;
    // SAFETY: `sift_rs_scope_journal_managed` runs in Rust under `ffi_guard`.
    unsafe { sift_rs_scope_journal_managed(oid, &mut out) }?;
    Ok(out)
}

pub(super) unsafe fn bms_next(bms: *mut sift_abi::PgBitmapset, prev: i32) -> i32 {
    let r = unsafe { pg::bms_next_member(bms.cast(), prev) };
    r
}

pub(super) unsafe fn pull_varattnos(
    bm: *mut c_void,
    node: *mut sift_abi::PgNode,
    varno: u32,
) -> Result<*mut c_void, SiftError> {
    let r = unsafe { pg::pull_varattnos(bm, node.cast(), varno) }?;
    Ok(r)
}

pub(super) unsafe fn node_inspect(node: *mut sift_abi::PgNode) -> pg::NodeInfo {
    let r = unsafe { pg::inspect_node(node.cast()) }.unwrap_or_default();
    r
}

fn sorted_keys(const_datum: u64, et: u32) -> Result<(*mut i64, c_int), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut plan: u64 = 0;
        let mut cx = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let st = sift_rs_col_plan_memo(&mut plan, &mut cx, &mut eb);
        check_host_st(st, &eb)?;

        let ra = pg::datum_get_array_type_p(const_datum, false)?;
        let arr_ptr = ra.0.cast::<u8>();
        let arr_sz = ra.2 as usize;

        if !cx.is_null() {
            let hit = SET_MEMO.with(|cell| {
                let mut st = cell.borrow_mut();
                if plan != st.memo_plan {
                    st.used = 0;
                    st.memo_plan = plan;
                }
                for i in 0..st.used {
                    let e = st.entries[i];
                    if e.arr_sz == arr_sz
                        && core::slice::from_raw_parts(e.arr, arr_sz)
                            == core::slice::from_raw_parts(arr_ptr, arr_sz)
                    {
                        return Some((e.keys, e.nkeys));
                    }
                }
                None
            });
            if let Some(pair) = hit {
                return Ok(pair);
            }
        }

        let rd = pg::datum_get_array_type_p(const_datum, true)?;
        let el = rd.4.cast::<usize>();
        let nl = rd.5.cast::<bool>();
        let n = rd.6.max(0) as usize;

        let alloc_cx = if !cx.is_null() {
            cx
        } else {
            crate::root::pg_callbacks::cur_mcxt()
        };
        let old = mcxt_switch(alloc_cx);
        let vals_res = palloc_cur(n.max(1) * size_of::<i64>(), false);
        mcxt_switch(old);
        let vals = vals_res?.cast::<i64>();

        let mut m = 0usize;
        for j in 0..n {
            if !*nl.add(j) {
                let d = *el.add(j);
                let v = match et {
                    INT2OID => (d as i16) as i64,
                    INT4OID | DATEOID => (d as i32) as i64,
                    _ => d as i64,
                };
                *vals.add(m) = v;
                m += 1;
            }
        }
        if m > 1 {
            core::slice::from_raw_parts_mut(vals, m).sort_unstable();
        }
        let _ = pg::count_sorts();

        if !cx.is_null() {
            let need_save = SET_MEMO.with(|cell| cell.borrow().used < 4);
            if need_save {
                let old2 = mcxt_switch(cx);
                let copy_res = palloc_cur(arr_sz, false);
                mcxt_switch(old2);
                let arr_copy = copy_res?;
                ptr::copy_nonoverlapping(arr_ptr, arr_copy, arr_sz);
                SET_MEMO.with(|cell| {
                    let mut st = cell.borrow_mut();
                    if st.used < 4 {
                        let idx = st.used;
                        st.entries[idx] = SetMemoEntry {
                            arr: arr_copy,
                            arr_sz,
                            keys: vals,
                            nkeys: m as c_int,
                        };
                        st.used += 1;
                    }
                });
            }
        }
        Ok((vals, m as c_int))
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn clause_range(
    root: *mut sift_abi::HostPlannerInfo,
    opfamily: u32,
    clause: *mut c_void,
    lo: &mut i64,
    hi: &mut i64,
    set: &mut *const i64,
    nset: &mut c_int,
) -> Result<bool, SiftError> {
    *lo = i64::MIN;
    *hi = i64::MAX;
    *set = ptr::null();
    *nset = 0;

    let ni = unsafe { node_inspect(clause.cast()) };
    let tag = ni.0;
    if tag != TAG_OPER_EXPR && tag != TAG_SAO_EXPR {
        return Ok(false);
    }
    let opno = ni.1;
    let args = ni.3;
    let (left, right0) = unsafe { (list_nth_ptr(args.cast(), 0), list_nth_ptr(args.cast(), 1)) };
    let mut strat = unsafe { pg::get_op_opfamily_strategy(opno, opfamily) }? as i32;

    let re = unsafe { pg::estimate_expression_value(root, right0) }?;
    let right = re;
    let ri = unsafe { node_inspect(right.cast()) };
    if ri.0 != TAG_CONST || ri.4 {
        return Ok(false);
    }
    let ctype = ri.1;
    let cval = ri.6;
    let ltype = unsafe { pg::expr_type(left) }?;
    let rtype = if tag == TAG_OPER_EXPR {
        ctype
    } else {
        unsafe { pg::get_element_type(ctype) }?
    };

    let rx = unsafe { pg::xtime_pair(ltype, rtype, false, 0, 0) }?;
    if rx.0 {
        if tag != TAG_OPER_EXPR {
            return Ok(false);
        }
        let rxb = unsafe { pg::xtime_pair(ltype, ctype, true, cval, strat) }?;
        if rxb.1 != 1 {
            return Ok(false);
        }
        strat = rxb.2;
        let v = rxb.3;
        apply_bound(strat, v, lo, hi);
        return Ok(true);
    }

    if tag == TAG_OPER_EXPR {
        let v = match ctype {
            INT2OID => (cval as i16) as i64,
            INT4OID | DATEOID => (cval as i32) as i64,
            INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => cval as i64,
            _ => return Ok(false),
        };
        apply_bound(strat, v, lo, hi);
        return Ok(true);
    }

    let ra = unsafe { pg::datum_get_array_type_p(cval, false) }?;
    let et = ra.1;
    if strat != BT_EQUAL
        || !matches!(
            et,
            INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
        )
    {
        return Ok(false);
    }
    let (keys, nk) = sorted_keys(cval, et)?;
    *set = keys;
    *nset = nk;
    Ok(true)
}

unsafe fn prefix_clause(args: *mut sift_abi::PgList, strategy: i32) -> Result<bool, SiftError> {
    if strategy != i32::from(COL_STRAT_LIKE) && strategy != COL_STRAT_STARTS_WITH {
        return Ok(false);
    }
    if unsafe { list_len(args) } != 2 {
        return Ok(false);
    }
    let snd = unsafe { list_nth_ptr(args, 1) };
    let ci = unsafe { node_inspect(snd.cast()) };
    if ci.0 != TAG_CONST || ci.4 || ci.1 != TEXTOID {
        return Ok(false);
    }
    let rt = unsafe { pg::scan_datum_get_text_pp(ci.6) }?;
    let len = rt.1 as usize;
    if len == 0 {
        return Ok(false);
    }
    if strategy == COL_STRAT_STARTS_WITH {
        return Ok(true);
    }
    // SAFETY: `len > 0` so first byte is readable.
    let b0 = unsafe { *rt.0.cast::<u8>() };
    Ok(b0 != b'%' && b0 != b'_' && b0 != b'\\')
}

fn ios_var_columns(ii_r: &pg::IndexInfo, rel_r: &pg::RelationInfo) -> Result<c_int, SiftError> {
    let relid = rel_r.6;
    let mut used = unsafe { pull_varattnos(ptr::null_mut(), rel_r.0.cast(), relid)? };
    let nri = unsafe { list_len(rel_r.1.cast()) };
    for i in 0..nri {
        let ri = unsafe { list_nth_ptr(rel_r.1.cast(), i) };
        let rri = unsafe { pg::pseudoconstant(ri) };
        used = unsafe { pull_varattnos(used, rri.0.cast(), relid)? };
    }
    let nk = ii_r.9;
    let keys = ii_r.3;
    let colls = ii_r.4.cast::<u32>();
    let mut n = 0;
    for col in 0..nk as usize {
        // SAFETY: `col < nk`.
        let (coll, k) = unsafe { (*colls.add(col), *keys.add(col)) };
        if coll != 0 && unsafe { pg::bms_is_member(k - FIRST_LOW_INVALID_ATTNO, used) } {
            n += 1;
        }
    }
    Ok(n)
}

pub(crate) unsafe fn sift_cpg_amcost_range_sel(
    root: *mut sift_abi::HostPlannerInfo,
    path: *mut c_void,
    ris: *const *mut c_void,
    nris: c_int,
    out_sel: &mut f64,
) -> Result<(), SiftError> {
    let rp = unsafe { pg::path_info(path) };
    let rii = unsafe { pg::index_info(rp.0, false, false) };
    let rrel = unsafe { pg::scan_relation_info(rii.0, false, core::ptr::null_mut()) };
    let mut lst = ptr::null_mut();
    for i in 0..nris as usize {
        // SAFETY: `i < nris`.
        lst = unsafe { pg::scan_lappend(lst, *ris.add(i)) }?;
    }
    let mut rs: f64 = Default::default();
    let sel_res = {
        unsafe { pg::clauselist_selectivity(root, lst.cast(), rrel.6) }.map(|value| {
            rs = value;
        })
    };
    unsafe { list_free(lst.cast()) };
    sel_res?;
    *out_sel = rs;
    Ok(())
}

pub(crate) unsafe fn sift_cpg_amcost_extract(
    root: *mut sift_abi::HostPlannerInfo,
    path: *mut c_void,
    loop_count: f64,
    out: &mut CostPlanInC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let env = cost_env();
        let rp = pg::path_info(path);
        let rii = pg::index_info(rp.0, false, false);
        let rrel = pg::scan_relation_info(rii.0, false, core::ptr::null_mut());

        let indexoid = rii.7;
        let irel = index_open(indexoid, ACCESS_SHARE_LOCK)?;
        let close_on_err = |irel: *mut c_void| {
            let _ = index_close(irel.cast(), ACCESS_SHARE_LOCK);
        };

        let mut rcr = pg_leaf!(RootOptions; i32s_0: 2, p0: irel);
        let cr_check = (|| -> Result<bool, SiftError> {
            if is_scope_journal_rel(irel)? || scope_journal_managed(indexoid)? {
                return Ok(true);
            }
            rcr.try_call()?;
            Ok(rcr.b4)
        })();
        match cr_check {
            Err(e) => {
                close_on_err(irel.cast());
                return Err(e);
            }
            Ok(true) => {
                index_close(irel, ACCESS_SHARE_LOCK)?;
                (*out).skip_stale = true;
                return Ok(());
            }
            Ok(false) => {}
        }

        let mut irel_open = true;
        let inner = (|| -> Result<(), SiftError> {
            let rgc = pg::genericcostestimate(root, path, loop_count)?;
            let mut num_index_tuples = rgc.0;
            let mut index_sel = rgc.1;
            let num_sa_scans = rgc.2;

            let mut handed = 0.0f64;
            let mut eb = SiftErrBuf::zeroed();
            let st = sift_rs_col_handed_sel(root.cast(), path, false, &mut handed, &mut eb);
            check_host_st(st, &eb)?;
            if index_sel > 0.0 {
                num_index_tuples *= handed / index_sel;
            }
            index_sel = handed;

            let scale = env.cpu_operator_cost / 0.0025 / SIFT_COST_COL_US_PER_UNIT;
            let o = &mut *out;
            o.scale = scale;
            o.num_index_tuples = num_index_tuples;
            o.index_selectivity = index_sel;
            o.num_sa_scans = num_sa_scans;
            o.rel_pages = rrel.8;
            o.rel_tuples = rrel.9;
            o.index_pages = rii.11;
            o.seq_page_cost = env.seq_page_cost;
            o.cpu_tuple_cost = env.cpu_tuple_cost;
            o.cpu_index_tuple_cost = env.cpu_index_tuple_cost;
            o.nkeycolumns = rii.9;
            o.is_index_scan = rp.6;
            o.is_index_only = rp.7;

            let scandir = rp.8;
            let pathkeys = rp.4;
            if scandir != 0 && !pathkeys.is_null() {
                let mut pair = false;
                let mut te0_expr = ptr::null_mut();
                if !rii.1.is_null() {
                    let te0 = list_nth_ptr(rii.1.cast(), 0);
                    let rte = pg::resname(te0);
                    te0_expr = rte.0;
                    if !rte.1.is_null() {
                        let nm = CStr::from_ptr(rte.1.cast());
                        pair = nm.to_bytes() == b"sift_ordered_pair_scan";
                    }
                }
                let first_ptr = rcr.p7.cast::<c_int>();
                let leaf = *first_ptr.add(1);
                let pagg = rcr.p4.cast::<SiftCPaggSpecC>();
                o.is_ordered = true;
                o.ordered_whole = pair
                    || (leaf >= 0
                        && !pagg.is_null()
                        && (*pagg).glayout[leaf as usize] == F1_CGORD_OL_WHOLE);
                o.ordered_groups = if pair && !rp.1.is_null() {
                    1.0
                } else if pair {
                    let rng = pg::group_count(root, te0_expr, rrel.9.max(1.0))?;
                    rng.min(num_index_tuples)
                } else {
                    0.0
                };
                index_close(irel, ACCESS_SHARE_LOCK)?;
                irel_open = false;
                return Ok(());
            }

            let nk = rii.9 as usize;
            let first_copy = palloc_cur((nk + 1) * size_of::<c_int>(), false)?.cast::<c_int>();
            ptr::copy_nonoverlapping(rcr.p7.cast::<c_int>(), first_copy, nk + 1);
            o.first = first_copy;
            o.nleaves = rcr.i32s_5;
            let (ls0, z0, _, _) = leaf_cache_entry(irel, ptr::null())?;
            o.ls = ls0;
            o.z = z0.cast();
            index_close(irel, ACCESS_SHARE_LOCK)?;
            irel_open = false;

            o.ios_var_cols = if o.is_index_only {
                ios_var_columns(&rii, &rrel)?
            } else {
                0
            };

            let rroot = pg::query_info(root);
            let ic_list = rp.1;
            let nic = list_len(ic_list.cast());
            if rroot.7 {
                for i in 0..nic {
                    let ic = list_nth_ptr(ic_list.cast(), i);
                    let ric = pg::indexquals(ic);
                    let nq = list_len(ric.1.cast());
                    for j in 0..nq {
                        let ri = list_nth_ptr(ric.1.cast(), j);
                        let rri = pg::pseudoconstant(ri);
                        if pg::f1a1_exec_param_of_parent(rri.0, root)? {
                            o.rescan =
                                0.9 * (rrel.8 * env.seq_page_cost + rrel.9 * env.cpu_tuple_cost);
                        }
                    }
                }
            }

            let mut total_q = 0usize;
            for i in 0..nic {
                let ic = list_nth_ptr(ic_list.cast(), i);
                let ric = pg::indexquals(ic);
                total_q += list_len(ric.1.cast()).max(0) as usize;
            }
            let qs = if total_q > 0 {
                palloc_cur(total_q * size_of::<CostQualC>(), true)?.cast::<CostQualC>()
            } else {
                ptr::null_mut()
            };
            let opfams = rii.2.cast::<u32>();
            let mut qi = 0usize;
            for i in 0..nic {
                let ic = list_nth_ptr(ic_list.cast(), i);
                let ric = pg::indexquals(ic);
                let col = ric.0;
                let leaf = *first_copy.add((col + 1) as usize);
                let opf = *opfams.add(col as usize);
                let nq = list_len(ric.1.cast());
                for j in 0..nq {
                    let ri = list_nth_ptr(ric.1.cast(), j);
                    let rri = pg::pseudoconstant(ri);
                    let cl = rri.0;
                    let ci = node_inspect(cl.cast());
                    let tag = ci.0;
                    let opno = if tag == TAG_OPER_EXPR || tag == TAG_SAO_EXPR {
                        ci.1
                    } else {
                        0
                    };
                    let q = &mut *qs.add(qi);
                    qi += 1;
                    q.col = col;
                    q.leaf = leaf;
                    q.ri_ptr = ri;
                    q.is_op = tag == TAG_OPER_EXPR;
                    q.is_sao = tag == TAG_SAO_EXPR;
                    q.is_nulltest = tag == TAG_NULL_TEST;
                    q.use_or = q.is_sao && ci.4;
                    q.strategy = if opno != 0 {
                        pg::get_op_opfamily_strategy(opno, opf)? as c_int
                    } else {
                        0
                    };
                    q.is_prefix = q.is_op && prefix_clause(ci.3.cast(), q.strategy)?;
                    let rcs = pg::clause_selectivity(root, ri, rrel.6)?;
                    q.sel = rcs;
                    q.arr_len = if q.is_sao {
                        let snd = list_nth_ptr(ci.3.cast(), 1);
                        let ral = pg::array_length(root, snd)?;
                        ral
                    } else {
                        1.0
                    };
                    if !o.z.is_null() {
                        let zref = &*o.z;
                        if leaf >= 0
                            && leaf < zref.ncols
                            && !(*zref.lo.add(leaf as usize)).is_null()
                        {
                            let mut set_p = ptr::null();
                            q.has_range = clause_range(
                                root,
                                opf,
                                cl,
                                &mut q.lo,
                                &mut q.hi,
                                &mut set_p,
                                &mut q.nset,
                            )?;
                            q.set = set_p;
                            if !q.has_range
                                && q.is_op
                                && list_len(ci.3.cast()) == 2
                                && q.strategy == BT_EQUAL
                            {
                                let a0 = node_inspect(list_nth_ptr(ci.3.cast(), 0).cast());
                                let a1 = node_inspect(list_nth_ptr(ci.3.cast(), 1).cast());
                                if a0.0 != TAG_CONST && a1.0 != TAG_CONST {
                                    q.is_param_eq = true;
                                }
                            }
                        }
                    }
                }
            }
            o.quals = qs;
            o.nquals = qi as c_int;
            Ok(())
        })();
        if let Err(e) = inner {
            if irel_open {
                close_on_err(irel.cast());
            }
            return Err(e);
        }
        Ok(())
    }
}

fn apply_bound(strat: i32, v: i64, lo: &mut i64, hi: &mut i64) {
    match strat {
        BT_LESS => *hi = v.saturating_sub(1),
        BT_LESS_EQUAL => *hi = v,
        BT_EQUAL => {
            *lo = v;
            *hi = v;
        }
        BT_GREATER => *lo = v.saturating_add(1),
        BT_GREATER_EQUAL => *lo = v,
        _ => {}
    }
}
