//! Full Rust implementation of shared Sift Hybrid store binding, qual evaluation,
//! adaptive routing, heap/visibility verification, and EXPLAIN strategy, driven
//! directly against `HybShell` (`agg_plan_leaf_hybrid.c`, op 50) and `RustHybState`.

use crate::hooks::{pg_children_iter, pg_fields, pg_node_list};
use crate::pg::NodeOpt;
use crate::plan::common::StoredHandle;
use crate::plan::cte::tree;
use crate::plan::host::client::{fd_ptr, field_pointer};
use crate::plan::host::fields::{FD_ESTATE_ES_QUERY_CXT, FD_PLANSTATE_STATE};
use crate::plan::hybrid::state::{HybShell, RustHybExt, RustHybState, SIFT_HYB_HOST_TABLE, SIFT_NHYBE};
use crate::plan::join::pg::u64_p;
use crate::plan::s1::ast;
use crate::plan::s1::exec::{executor, star_leaves};
use crate::plan::s1::hybrid::{custom_scan, exec};
use crate::plan::scope::pg::store;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_core::sys::crt::host_cb as native_ast;

use sift_abi::col::{
    SIFT_COL_CMP_ARR_CONTAINS, SIFT_COL_CMP_ARR_OVERLAP, SIFT_COL_CMP_GE, SIFT_COL_CMP_IIN, SIFT_COL_CMP_NE,
    SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL,
};
use sift_abi::pg::INT4OID;
use sift_host::SiftError;
use sift_ht::hybrid_plan::{HYB_OID_INT4ARRAY, HYB_OID_INT8ARRAY};
use sift_planner::hybrid_scan::{HybridStringVerdict, hybrid_btree_op, hybrid_key_set_scale};

use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::s1::host::s1_special_vars;
use sift_pg_core::sys::root::col::abi::{SiftColPred, SiftColValUnion, SiftColValue};

use crate::plan::hybrid::bitmask::{hybrid_eval_string_core, hybrid_iin_elem_class_core};
use crate::plan::hybrid::semi::{commuted_fold_collation, int_op_strat};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};

use crate::plan::consts::{
    PARAM_EXTERN_WORD as PARAM_EXTERN, SHQ_EXISTS, SHQ_RESIDUAL, SIFT_ARR_INT4_WORD as SIFT_ARR_INT4,
    SIFT_ARR_TEXT_WORD as SIFT_ARR_TEXT, SIFT_HYB_ARRAY_GUESS, TAG_PARAM, TAG_VAR,
};

const SHQ_STD: i32 = 0;
const SHQ_IPREFIX: i32 = 1;
const SHQ_IEQ: i32 = 2;
const SHQ_IIN: i32 = 3;
const SHQ_ARR_OVERLAP: i32 = 4;
const SHQ_ARR_CONTAINS: i32 = 5;
const SHQ_CARD: i32 = 6;
const SHQ_NE: i32 = 7;
const SHQ_NOTIN: i32 = 8;
const SHQ_KEYSET: i32 = 11;

const SIFT_ARR_INT8: u64 = 3;

use crate::abi::consts::SK_ISNULL;
use crate::plan::consts::SK_SEARCHNULL_WORD as SK_SEARCHNULL;
const SK_SEARCHNOTNULL_WORD: u64 = sift_abi::pg::SK_SEARCHNOTNULL as u64;

fn deconstruct_in_cxt<'a>(cxt: PgRef<'_, PgNode>, d: u64) -> Result<(&'a [usize], &'a [bool], u64), SiftError> {
    // SAFETY: `cxt` is a live PostgreSQL `MemoryContext`.
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cxt.as_ptr().cast()) };
    let arr = ast::array_info(d)?;
    drop(_mcxt);
    // SAFETY: `arr.values` and `arr.nulls` hold `arr.count` elements from `deconstruct_array` in `cxt`.
    let values: *const usize = arr.values.cast();
    let nulls: *const bool = arr.nulls.cast();
    Ok((unsafe { opt_slice(values, arr.count) }, unsafe { opt_slice(nulls, arr.count) }, u64::from(arr.elem_type)))
}

fn has_extern_param(root: u64) -> Result<bool, SiftError> {
    if root == 0 {
        return Ok(false);
    }
    let mut st = vec![root];
    while let Some(n) = st.pop() {
        if pg_fields::tag(n as *const _) == TAG_PARAM && (native_ast::param(n as *const _) & 0xff) == PARAM_EXTERN {
            return Ok(true);
        }
        for ch in pg_children_iter(n, 0, 0, false)? {
            st.push(ch);
        }
    }
    Ok(false)
}

struct VarMapCtx<'a> {
    att_map: Option<&'a [i16]>,
    tlist: PgListRef<'a, sift_pg_sys::Node>,
    target_varno: u64,
    index_var16: u64,
}

fn map_var_step(node: u64, m: &VarMapCtx<'_>) -> Result<u64, SiftError> {
    if node == 0 {
        return Ok(0);
    }
    tree::mutate_expr(crate::pg::node_ptr(node), &mut |x| {
        if pg_fields::tag(x.cast_const()) == TAG_VAR {
            let vp = pg_fields::var_info(x.cast_const());
            if (vp & 0xffff) == m.index_var16 {
                let idx = ((vp >> 16) & 0xffff) as usize;
                let te = idx
                    .checked_sub(1)
                    .and_then(|i| m.tlist.get(i))
                    .ok_or_else(|| SiftError::invalid("invalid hybrid target column"))?;
                let v = pg_fields::target_expr(te.as_ptr().cast());
                let vatt = ((pg_fields::var_info(v.cast_const()) >> 16) & 0xffff) as i16;
                let att = match m.att_map {
                    Some(mp) => mp[idx - 1],
                    None => vatt,
                };
                if att < 0 {
                    return Err(SiftError::invalid("sift: a column of a qual of the hybrid scan is not in its store"));
                }
                let vt = native_ast::expr_type(v.cast_const())?;
                let vtm = native_ast::typmod(v.cast_const())? as i32 as i64;
                let vc = native_ast::collation(v.cast_const())?;
                return Ok(Some(crate::pg::node_ptr(ast::make_var(m.target_varno, vt, vc, i64::from(att), vtm)?)));
            }
        }
        Ok(None)
    })
    .map(|p| crate::plan::join::pg::u64_p(p))
}

fn ext_init(
    sh: HybShell<'_>,
    kind: i32,
    fold: bool,
    expr: PgRef<'_, sift_pg_sys::Node>,
    leaf: i32,
    has_arrlen: bool,
) -> Result<Box<RustHybExt>, SiftError> {
    let clause = expr.as_ptr().cast::<PgNode>();
    let (collid, akind, col_op, rhs_expr) = if kind == SHQ_IIN {
        let args = crate::pg::u64_ptr::<PgList>(native_ast::scalar_args(clause.cast_const()));
        let f = pg_fields::nth(args.cast_const(), 0).cast::<PgNode>();
        (
            pg_fields::func_collation(f.cast_const()) as u32,
            0u64,
            0i32,
            pg_fields::nth(args.cast_const(), 1).cast::<PgNode>(),
        )
    } else if kind == SHQ_NOTIN {
        let args = crate::pg::u64_ptr::<PgList>(native_ast::scalar_args(clause.cast_const()));
        (
            native_ast::scalar_collation(clause.cast_const()) as u32,
            0u64,
            0i32,
            pg_fields::nth(args.cast_const(), 1).cast::<PgNode>(),
        )
    } else {
        let args = pg_fields::op_args(clause.cast_const());
        let l = pg_fields::strip((pg_fields::nth(args.cast_const(), 0)).cast()).cast::<PgNode>();
        let lt = native_ast::expr_type(l.cast_const())? as u32;
        let coll = if kind == SHQ_IEQ || kind == SHQ_IPREFIX {
            commuted_fold_collation(expr)?
        } else {
            pg_fields::op_collation(clause.cast_const()) as u32
        };
        let ak = if lt == HYB_OID_INT4ARRAY {
            SIFT_ARR_INT4
        } else if lt == HYB_OID_INT8ARRAY {
            SIFT_ARR_INT8
        } else {
            SIFT_ARR_TEXT
        };
        let op = if kind == SHQ_CARD {
            let opno = (pg_fields::operator(clause.cast_const()) & 0xffff_ffff) as u32;
            hybrid_btree_op(int_op_strat(opno)?) as i32
        } else {
            0
        };
        (coll, ak, op, pg_fields::nth(args.cast_const(), 1).cast::<PgNode>())
    };
    let rhs_typid = native_ast::expr_type(rhs_expr.cast_const())? as u32;
    let rhs_state = crate::plan::host::pg::init_expr(rhs_expr.cast(), sh.node().as_ptr())?;
    Ok(Box::new(RustHybExt {
        kind,
        fold,
        leaf,
        has_arrlen,
        collid,
        akind,
        op: col_op,
        rhs_state: (rhs_state) as usize as u64,
        rhs_typid,
        preds: Vec::new(),
        vals: Box::new([[SiftColValue::zero(); 2]; 2]),
        iin_vals: Vec::new(),
    }))
}

fn ext_eval(
    sh: HybShell<'_>,
    rt_econtext: PgRef<'_, PgNode>,
    cxt: PgRef<'_, PgNode>,
    ext: &mut RustHybExt,
    remaining: &mut usize,
) -> Result<(bool, bool), SiftError> {
    let cxt_ptr = cxt.as_ptr();
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        ext.preds.clear();
        ext.iin_vals.clear();
        let ev = executor::evaluate(
            PgRef::from_raw(crate::pg::node_ptr(ext.rhs_state)),
            PgRef::from_raw(rt_econtext.as_ptr()),
        )?;
        if ev.1 != 0 {
            return Ok((true, false));
        }
        let d = ev.0;
        match ext.kind {
            SHQ_IPREFIX | SHQ_IEQ => {
                let txt = executor::packed_bytes(d)?;
                let len = txt.len as usize;
                let src = opt_slice(txt.data.cast::<u8>(), len);
                let lit = crate::plan::host::pg::context_alloc(cxt_ptr, u64::from((len as u32).max(1)))?.cast::<u8>();
                let dst = opt_slice_mut(lit, len);
                let (litlen, verdict) = hybrid_eval_string_core(ext.kind == SHQ_IEQ, ext.fold, src, dst);
                let (col_op, nvals) = match verdict {
                    HybridStringVerdict::ToHeap => return Ok((false, true)),
                    HybridStringVerdict::Unsat => return Ok((true, false)),
                    HybridStringVerdict::Pred { col_op, nvals } => (col_op, nvals),
                };
                let non_c = exec::ctype_is_c(u64::from(ext.collid))?;
                ext.vals[0][0] = SiftColValue {
                    v: SiftColValUnion { s: lit.cast::<c_char>().cast_const() },
                    len: litlen,
                    ..SiftColValue::zero()
                };
                ext.vals[0][1] = SiftColValue::from_i64(non_c as i64);
                ext.preds.push(SiftColPred {
                    col: ext.leaf,
                    op: col_op as i32,
                    nvals,
                    vals: ext.vals[0].as_ptr(),
                    collid: ext.collid,
                    exc_pass: false,
                });
                Ok((false, false))
            }
            SHQ_IIN => {
                let (els, nulls, _) = deconstruct_in_cxt(cxt, d)?;
                for i in 0..els.len() {
                    if nulls[i] {
                        continue;
                    }
                    let txt = executor::packed_bytes(els[i] as u64)?;
                    let len = txt.len as u32;
                    let src = opt_slice(txt.data.cast::<u8>(), len as usize);
                    let cls = hybrid_iin_elem_class_core(src);
                    if cls == 1 {
                        return Ok((false, true));
                    }
                    if cls == 2 {
                        continue;
                    }
                    let cp = crate::plan::host::pg::context_alloc(cxt_ptr, u64::from(len.max(1)))?.cast::<u8>();
                    if len > 0 {
                        opt_slice_mut(cp, len as usize).copy_from_slice(src);
                    }
                    ext.iin_vals.push(SiftColValue {
                        v: SiftColValUnion { s: cp.cast::<c_char>() },
                        len,
                        ..SiftColValue::zero()
                    });
                }
                if ext.iin_vals.is_empty() {
                    return Ok((true, false));
                }
                ext.preds.push(SiftColPred {
                    col: ext.leaf,
                    op: SIFT_COL_CMP_IIN as i32,
                    nvals: ext.iin_vals.len() as i32,
                    vals: ext.iin_vals.as_ptr(),
                    collid: ext.collid,
                    exc_pass: false,
                });
                Ok((false, false))
            }
            SHQ_ARR_OVERLAP | SHQ_ARR_CONTAINS => {
                let contains = ext.kind == SHQ_ARR_CONTAINS;
                let r0 = exec::index_scan_keys(sh, d, PgRef::from_raw(cxt_ptr), ext.akind)?;
                let (it, aq) = (r0.0, r0.1);
                let mut to_heap = false;
                loop {
                    let stp = exec::array_query_step(
                        sh,
                        it,
                        aq,
                        PgRef::from_raw((remaining as *mut usize).cast()),
                        PgRef::from_raw(cxt_ptr),
                    )?;
                    if stp.0 == 0 {
                        break;
                    }
                    if stp.1 != 0 {
                        to_heap = true;
                        break;
                    }
                }
                let fin = exec::array_query_finish(sh, it, aq, u64::from(to_heap), PgRef::from_raw(cxt_ptr))?;
                let aq_n = fin.0;
                let has_null = fin.1 != 0;
                let sizeof_aq = fin.2 as u32;
                to_heap |= contains && has_null;
                if to_heap {
                    return Ok((false, true));
                }
                if aq_n == 0 {
                    if !contains {
                        return Ok((true, false));
                    }
                    ext.preds.push(SiftColPred {
                        col: ext.leaf,
                        op: SIFT_COL_CMP_NOTNULL as i32,
                        nvals: 0,
                        vals: ptr::null(),
                        collid: 0,
                        exc_pass: false,
                    });
                    return Ok((false, false));
                }
                ext.vals[0][0] = SiftColValue {
                    v: SiftColValUnion { s: aq.as_ptr().cast() },
                    len: sizeof_aq,
                    ..SiftColValue::zero()
                };
                ext.preds.push(SiftColPred {
                    col: ext.leaf,
                    op: if contains { SIFT_COL_CMP_ARR_CONTAINS } else { SIFT_COL_CMP_ARR_OVERLAP } as i32,
                    nvals: 1,
                    vals: ext.vals[0].as_ptr(),
                    collid: ext.collid,
                    exc_pass: false,
                });
                if ext.has_arrlen {
                    ext.vals[1][0] = SiftColValue::from_i64(if contains { aq_n as i64 } else { 1 });
                    ext.preds.push(SiftColPred {
                        col: ext.leaf + 1,
                        op: SIFT_COL_CMP_GE as i32,
                        nvals: 1,
                        vals: ext.vals[1].as_ptr(),
                        collid: 0,
                        exc_pass: false,
                    });
                }
                Ok((false, false))
            }
            SHQ_NE => {
                ext.vals[0][0] = SiftColValue::zero();
                let _ = exec::add_array_query(
                    sh,
                    u64::from(ext.rhs_typid),
                    d,
                    PgRef::from_raw((&raw mut ext.vals[0][0]).cast()),
                    PgRef::from_raw(cxt_ptr),
                )?;
                ext.preds.push(SiftColPred {
                    col: ext.leaf,
                    op: SIFT_COL_CMP_NE as i32,
                    nvals: 1,
                    vals: ext.vals[0].as_ptr(),
                    collid: ext.collid,
                    exc_pass: false,
                });
                Ok((false, false))
            }
            SHQ_NOTIN => {
                let (els, nulls, elem) = deconstruct_in_cxt(cxt, d)?;
                let n = els.len();
                if nulls.iter().any(|&b| b) {
                    return Ok((true, false));
                }
                if n == 0 {
                    return Ok((false, false));
                }
                ext.iin_vals.resize(n, SiftColValue::zero());
                for (i, &ev_d) in els.iter().enumerate() {
                    let _ = exec::add_array_query(
                        sh,
                        elem,
                        ev_d as u64,
                        PgRef::from_raw((&raw mut ext.iin_vals[i]).cast()),
                        PgRef::from_raw(cxt_ptr),
                    )?;
                }
                ext.preds.push(SiftColPred {
                    col: ext.leaf,
                    op: SIFT_COL_CMP_NOTIN as i32,
                    nvals: n as i32,
                    vals: ext.iin_vals.as_ptr(),
                    collid: ext.collid,
                    exc_pass: false,
                });
                Ok((false, false))
            }
            SHQ_CARD => {
                let v = if ext.rhs_typid == INT4OID { i64::from(d as u32 as i32) } else { d as i64 };
                ext.vals[0][0] = SiftColValue::from_i64(v);
                ext.preds.push(SiftColPred {
                    col: ext.leaf + 1,
                    op: ext.op,
                    nvals: 1,
                    vals: ext.vals[0].as_ptr(),
                    collid: 0,
                    exc_pass: false,
                });
                Ok((false, false))
            }
            _ => Err(SiftError::invalid("sift: a standard qual is no extended one")),
        }
    }
}

pub fn hybrid_open(sh: HybShell<'_>, estate: NodeOpt<'_>, heap: PgRef<'_, PgNode>) -> Result<(), SiftError> {
    let sh_ptr = sh.node().as_ptr();
    let heap = heap.as_ptr();
    let p = sh.attach_state(estate)?;
    let (cpriv, cexprs, scan_tlist) =
        (crate::pg::u64_ptr::<PgList>(p[4]), crate::pg::u64_ptr::<PgList>(p[5]), crate::pg::u64_ptr::<PgList>(p[6]));
    let ints = pg_fields::nth(cpriv.cast_const(), 0).cast::<PgList>();
    let qinfo = pg_fields::nth(cpriv.cast_const(), 1);
    let estc = pg_fields::nth(cpriv.cast_const(), 2).cast::<PgList>();
    let nints = pg_fields::length(ints.cast_const()) as i64;
    let g = |idx: i64| -> Result<i32, SiftError> {
        Ok(ast::list_int(unsafe { PgRef::from_raw(ints.cast()) }, idx)? as i32)
    };
    let dir = g(0)? as u32;
    let host = g(1)? as u32;
    let text_oid = g(2)? as u32;
    let store_oid = g(3)? as u32;
    let k = i64::from(g(4)?);
    let ranked = g(5)? != 0;
    let ties = g(6)? != 0;
    let covered = g(7)? != 0;
    let residual = g(8)? != 0;
    let nqueries = if nints > 9 { g(9)? } else { 1 };
    let is_table = host == SIFT_HYB_HOST_TABLE;

    let mut est = [0.0f64; SIFT_NHYBE];
    for (i, slot) in est.iter_mut().enumerate() {
        let cnode = pg_fields::nth(estc.cast_const(), i as i64);
        *slot = f64::from_bits(ast::const_value(unsafe { PgRef::from_raw(cnode) })?);
    }
    let mut queries = Vec::with_capacity(nqueries.max(0) as usize);
    for i in 0..nqueries {
        let qe = pg_fields::nth(cexprs.cast_const(), i64::from(i));
        queries.push(core::ptr::NonNull::new(crate::plan::host::pg::init_expr(qe, sh_ptr)?.cast()));
    }
    let text_index = exec::index_open(u64::from(text_oid))?;
    let heap_relid = star_leaves::relation_info(unsafe { PgRef::from_raw(heap) })?;
    let store_target = if is_table { heap_relid } else { u64::from(store_oid) };
    let op_res = exec::store_open(&sh, store_target, u64::from(is_table))?;
    let ops = op_res.0;
    let tsch_att_first = op_res.1.as_ptr().cast::<c_int>();
    let store_index = if is_table {
        core::ptr::null_mut::<PgNode>()
    } else {
        exec::index_open(u64::from(store_oid))?.node().as_ptr().cast()
    };
    let res3 = exec::begin_contexts(&sh, text_index.node(), unsafe { PgRef::from_raw(heap) })?;
    let (qual_econtext, rt_econtext, heapslot, cxt) = (res3.0, res3.1, res3.2, res3.3);

    let ntl = pg_fields::length(scan_tlist.cast_const()) as usize;
    let mut idx_map = Vec::with_capacity(ntl);
    if !is_table {
        let indnatts = exec::scan_catalog(unsafe { PgRef::from_raw(store_index.cast()) })? as usize;
        let indkey_p = exec::index_key_columns(unsafe { PgRef::from_raw(store_index.cast()) })?.as_ptr().cast::<i16>();
        // SAFETY: `indkey_p` points to `indnatts` `AttrNumber`s.
        let indkey = unsafe { opt_slice(indkey_p, indnatts) };
        for i in 0..ntl {
            let te = pg_fields::nth(scan_tlist.cast_const(), i as i64).cast::<PgNode>();
            let ex = pg_fields::target_expr(te.cast_const());
            if pg_fields::tag(ex.cast_const()) == TAG_VAR {
                let vatt = ((pg_fields::var_info(ex.cast_const()) >> 16) & 0xffff) as i16;
                let mapped = indkey.iter().position(|&a| a == vatt).map_or(-1i16, |j| (j + 1) as i16);
                idx_map.push(mapped);
            } else {
                idx_map.push(-1);
            }
        }
    }
    let (_, outer_var, index_var) = s1_special_vars()?;
    let mut pushed = Vec::new();
    let mut heap_forms = Vec::new();
    let mut rel_forms = Vec::new();
    let mut std_quals = Vec::new();
    let mut hint_quals = Vec::new();
    let mut hint_caps = Vec::new();
    let mut res_forms = Vec::new();
    let mut ex_forms = Vec::new();
    let mut exts = Vec::new();

    let total_exprs = pg_fields::length(cexprs.cast_const()) as i64;

    // SAFETY: the shell holds the scan plan and its targets throughout setup.
    let (targets, expressions, first_p) = unsafe {
        (
            PgListRef::<sift_pg_sys::Node>::from_raw(scan_tlist.cast()),
            PgListRef::<sift_pg_sys::Node>::from_raw(cexprs.cast()),
            if !is_table {
                exec::col_rel(PgRef::from_raw(store_index.cast()))?.as_ptr().cast::<c_int>()
            } else {
                ptr::null()
            },
        )
    };
    let map_q = |q: u64, target_varno: u64, use_idx_map: bool| -> Result<u64, SiftError> {
        let ctx = VarMapCtx {
            att_map: if use_idx_map && !is_table { Some(&idx_map) } else { None },
            tlist: targets,
            target_varno,
            index_var16: u64::from(index_var & 0xffff),
        };
        map_var_step(q, &ctx)
    };

    for ei in i64::from(nqueries)..total_exprs {
        let qi = ei - i64::from(nqueries);
        let q = native_ast::nth(cexprs.cast_const(), ei);
        let kind = ast::list_int(unsafe { PgRef::from_raw(qinfo) }, 3 * qi)? as i32;
        let col = ast::list_int(unsafe { PgRef::from_raw(qinfo) }, 3 * qi + 1)? as i32;
        let third = ast::list_int(unsafe { PgRef::from_raw(qinfo) }, 3 * qi + 2)? as i32;
        match kind {
            SHQ_KEYSET => {
                hint_caps.push(third);
                hint_quals.push(map_q(q, u64::from(index_var), true)?);
                rel_forms.push(map_q(q, 1, false)?);
            }
            SHQ_RESIDUAL => res_forms.push(q),
            SHQ_EXISTS => ex_forms.push(q),
            SHQ_STD => {
                pushed.push(q);
                heap_forms.push(map_q(q, u64::from(outer_var), false)?);
                rel_forms.push(map_q(q, 1, false)?);
                std_quals.push(map_q(q, u64::from(index_var), true)?);
            }
            _ => {
                if is_table {
                    return Err(SiftError::invalid("sift: a sift_table takes only standard quals in a hybrid scan"));
                }
                // SAFETY: `first_p` covers `col + 1`.
                let leaf = unsafe { *first_p.add((col + 1) as usize) };
                let ci =
                    exec::column_definition(sh, unsafe { PgRef::from_raw(store_index.cast()) }, leaf as u32 as u64, 0)?;
                let has_arrlen = ((ci.0 >> 16) & 1) != 0;
                pushed.push(q);
                heap_forms.push(map_q(q, u64::from(outer_var), false)?);
                rel_forms.push(map_q(q, 1, false)?);
                let expr =
                    expressions.get(ei as usize).ok_or_else(|| SiftError::invariant("missing hybrid predicate"))?;
                exts.push(ext_init(sh, kind, third != 0, expr, leaf, has_arrlen)?);
            }
        }
    }
    let to_l = |v: &[u64]| -> Result<u64, SiftError> { if v.is_empty() { Ok(0) } else { pg_node_list(v, false) } };
    let hl = to_l(&heap_forms)?;
    let rl = to_l(&rel_forms)?;
    let has_ep = has_extern_param(hl)?;
    let res_l = crate::pg::node_ptr(to_l(&res_forms)?);
    let ex_l = crate::pg::node_ptr(to_l(&ex_forms)?);
    let pushed_l = to_l(&pushed)?;
    let std_l = crate::pg::node_ptr(to_l(&std_quals)?);
    let hint_l = crate::pg::node_ptr(to_l(&hint_quals)?);

    let heap_quals = crate::plan::host::pg::init_qual(crate::pg::node_ptr(hl), sh_ptr)?;
    let residual_state = crate::plan::host::pg::init_qual(res_l, sh_ptr)?;
    let exists_state = crate::plan::host::pg::init_qual(ex_l, sh_ptr)?;

    let (table_quals, keys, rtkeys, nkeys, nrt, sizeof_sk, hint_keys, hint_rtkeys, nhint, nhrt) = if is_table {
        let memory = fd_ptr(field_pointer(sh_ptr, FD_PLANSTATE_STATE), FD_ESTATE_ES_QUERY_CXT);
        let tq = unsafe {
            store::compile_quals_in(
                ops.as_ptr().cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>().as_ref(),
                PgRef::from_raw(heap.cast()),
                PgListRef::from_raw(std_l.cast()),
                PgListRef::NIL,
                sift_pg_base::pg::context(memory.cast()),
            )?
        }
        .as_ptr()
        .cast::<PgNode>();
        (tq, 0, 0, 0, 0, 0, 0, 0, 0, 0)
    } else {
        let sk0 = exec::init_scan_keys(sh, unsafe { PgRef::from_raw(store_index.cast()) }, unsafe {
            PgRef::from_raw(std_l)
        })?;
        let hk0 = exec::init_scan_keys(sh, unsafe { PgRef::from_raw(store_index.cast()) }, unsafe {
            PgRef::from_raw(hint_l)
        })?;
        (
            core::ptr::null_mut(),
            sk0.0,
            sk0.1,
            (sk0.2 & 0xffff_ffff) as i32,
            (sk0.2 >> 32) as i32,
            sk0.3 as usize,
            hk0.0,
            hk0.1,
            (hk0.2 & 0xffff_ffff) as i32,
            (hk0.2 >> 32) as i32,
        )
    };
    let _ = exec::bind_store_host(sh, u64::from(host), u64::from(is_table), 1)?;

    sh.with_state_mut(|st| {
        st.dir = dir;
        st.host = host;
        st.adaptive = dir == 3;
        st.text_oid = text_oid;
        st.store_oid = store_oid;
        st.k = k;
        st.ranked = ranked;
        st.plan_ranked = ranked;
        st.ties = ties;
        st.covered = covered;
        st.residual = residual;
        st.is_table = is_table;
        st.est = est;
        st.heap = (heap) as usize as u64;
        st.heap_decide = true;
        st.scan_tlist = core::ptr::NonNull::new(scan_tlist.cast());
        st.text_index = u64_p(text_index.node().as_ptr());
        st.store_index = u64_p(store_index);
        st.ops = u64_p(ops.as_ptr());
        st.tsch_att_first = core::ptr::NonNull::new(tsch_att_first.cast());
        st.queries = queries;
        st.pushed_quals = pushed_l;
        st.priced_quals = core::ptr::NonNull::new(crate::pg::u64_ptr(rl)).filter(|_| has_ep);
        st.heap_quals = core::ptr::NonNull::new(heap_quals.cast());
        st.residual_state = u64_p(residual_state);
        st.exists_state = u64_p(exists_state);
        st.nexists = ex_forms.len() as i32;
        st.qual_econtext = core::ptr::NonNull::new(qual_econtext.as_ptr().cast());
        st.rt_econtext = core::ptr::NonNull::new(rt_econtext.as_ptr().cast());
        st.heapslot = core::ptr::NonNull::new(heapslot.as_ptr().cast());
        st.cxt = u64_p(cxt.as_ptr());
        st.table_quals = core::ptr::NonNull::new(table_quals.cast());
        st.keys = keys;
        st.rtkeys = rtkeys;
        st.nkeys = nkeys;
        st.nrt = nrt;
        st.sizeof_scankey = sizeof_sk;
        st.hint_keys = hint_keys;
        st.hint_rtkeys = hint_rtkeys;
        st.nhint = nhint;
        st.nhrt = nhrt;
        st.hint_caps = hint_caps;
        st.exts = exts;
    })
}

pub fn eval_quals(sh: HybShell<'_>, st: &mut RustHybState, work_mem_kb: i64) -> Result<bool, SiftError> {
    let (rt_ec, cxt_ptr, store_index, keys, rtkeys, nkeys, nrt, nhint, sizeof_sk, est_rows) = (
        unsafe { st.rt_econtext.borrow() }.as_ptr().cast::<sift_abi::PgNode>(),
        crate::pg::node_ptr(st.cxt),
        crate::pg::node_ptr(st.store_index),
        st.keys,
        st.rtkeys,
        st.nkeys,
        st.nrt,
        st.nhint,
        st.sizeof_scankey,
        st.est[0],
    );
    let _ = executor::reset_expression_context(rt_ec)?;
    if nrt > 0 {
        let _ = exec::runtime_keys(unsafe { PgRef::from_raw(rt_ec) }, rtkeys, nrt as u32 as u64)?;
    }
    let scan_keys = if sizeof_sk > 0 {
        let bytes = ((nkeys + nhint).max(1) as usize) * sizeof_sk;
        crate::plan::host::pg::context_alloc(cxt_ptr, bytes as u64)?
    } else {
        ptr::null_mut()
    };

    st.exact_quals = true;
    st.ext_preds.clear();
    st.scan_keys = core::ptr::NonNull::new(scan_keys.cast());
    st.nscan = 0;
    st.key_scale = 1.0;

    let acl_max = (custom_scan::hyb_acl_push_max(i64::from(nkeys.max(1)) as u64, 8)? as i32).max(1);
    let mut exact = true;
    let mut key_scale = 1.0f64;
    let mut nscan = 0i32;

    for k in 0..nkeys {
        let sk = exec::scan_key_info(sh, keys, k as u64, unsafe { PgRef::from_raw(store_index) }, 0)?;
        if (sk.0 & (SK_ISNULL | SK_SEARCHNULL | SK_SEARCHNOTNULL_WORD)) == SK_ISNULL {
            return Ok(false);
        }
    }
    for i in 0..nrt {
        let sk = exec::scan_key_info(sh, rtkeys, i as u64, None, 1)?;
        let sz = sk.1 as i32;
        if sz > 0 {
            key_scale *= hybrid_key_set_scale(est_rows, sz, acl_max, SIFT_HYB_ARRAY_GUESS);
        }
    }
    for k in 0..nkeys {
        let sk = exec::scan_key_info(sh, keys, k as u64, unsafe { PgRef::from_raw(store_index) }, 0)?;
        let sz = sk.1 as i32;
        if sz > acl_max || sk.2 == 0 {
            exact = false;
        } else {
            let _ = exec::copy_scan_key(sh, unsafe { PgRef::from_raw(scan_keys) }, nscan as u64, keys, k as u64)?;
            nscan += 1;
        }
    }

    let mut remaining = (work_mem_kb.max(1) as usize) * 512;
    let mut all_preds = Vec::with_capacity(st.exts.len() * 2);
    // SAFETY: `rt_ec` and `cxt_ptr` are live PostgreSQL contexts owned by `st`.
    let rt_ec_r = unsafe { PgRef::from_raw(rt_ec) }.ok_or_else(|| SiftError::invalid("sift: null hybrid econtext"))?;
    let cxt = unsafe { PgRef::from_raw(cxt_ptr) }.ok_or_else(|| SiftError::invalid("sift: null hybrid context"))?;
    for ext in &mut st.exts {
        let (unsat, to_heap) = ext_eval(sh, rt_ec_r, cxt, ext, &mut remaining)?;
        if unsat {
            return Ok(false);
        }
        exact &= !to_heap;
        all_preds.extend_from_slice(&ext.preds);
    }

    st.exact_quals = exact;
    st.nscan = nscan;
    st.key_scale = key_scale;
    st.ext_preds = all_preds;

    Ok(true)
}
