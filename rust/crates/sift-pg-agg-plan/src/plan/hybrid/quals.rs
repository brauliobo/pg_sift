//! Full Rust implementation of shared Sift Hybrid store binding, qual evaluation,
//! adaptive routing, heap/visibility verification, and EXPLAIN strategy, driven
//! directly against `HybShell` (`agg_plan_leaf_hybrid.c`, op 50) and `RustHybState`.

use crate::hooks::pg_fields;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_pg_core::sys::crt::host_cb as native_ast;

use sift_abi::col::{
    SIFT_COL_CMP_ARR_CONTAINS, SIFT_COL_CMP_ARR_OVERLAP, SIFT_COL_CMP_GE, SIFT_COL_CMP_IIN,
    SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL,
};
use sift_abi::pg::INT4OID;
use sift_host::SiftError;
use sift_ht::hybrid_plan::{HYB_OID_INT4ARRAY, HYB_OID_INT8ARRAY};
use sift_planner::hybrid_scan::{hybrid_btree_op, hybrid_key_set_scale};

use crate::guard::opt_slice;
use crate::hooks::{pg_children_iter, pg_node_list};
use crate::plan::s1::host::{s1_ast_6, s1_exec_6, s1_exec_q, s1_special_vars};
use sift_pg_core::sys::root::col::abi::{SiftColPred, SiftColValUnion, SiftColValue};

use crate::plan::hybrid::bitmask::{hybrid_eval_string_core, hybrid_iin_elem_class_core};
use crate::plan::hybrid::semi::{commuted_fold_collation, int_op_strat};
use crate::plan::hybrid::state::{
    RustHybExt, RustHybState, SIFT_HYB_HOST_TABLE, SIFT_NHYBE, hyb_state_attach,
};

use crate::plan::consts::{PARAM_EXTERN_WORD as PARAM_EXTERN, SIFT_HYB_ARRAY_GUESS};
use crate::plan::consts::{TAG_PARAM, TAG_VAR};

const SHQ_STD: i32 = 0;
const SHQ_IPREFIX: i32 = 1;
const SHQ_IEQ: i32 = 2;
const SHQ_IIN: i32 = 3;
const SHQ_ARR_OVERLAP: i32 = 4;
const SHQ_ARR_CONTAINS: i32 = 5;
const SHQ_CARD: i32 = 6;
const SHQ_NE: i32 = 7;
const SHQ_NOTIN: i32 = 8;
use crate::plan::consts::SHQ_EXISTS;
use crate::plan::consts::SHQ_RESIDUAL;
const SHQ_KEYSET: i32 = 11;

use crate::plan::consts::SIFT_ARR_INT4_WORD as SIFT_ARR_INT4;
use crate::plan::consts::SIFT_ARR_TEXT_WORD as SIFT_ARR_TEXT;
const SIFT_ARR_INT8: u64 = 3;

use crate::abi::consts::SK_ISNULL;
use crate::plan::consts::SK_SEARCHNULL_WORD as SK_SEARCHNULL;
const SK_SEARCHNOTNULL_WORD: u64 = sift_abi::pg::SK_SEARCHNOTNULL as u64;

fn deconstruct_in_cxt<'a>(cxt: u64, d: u64) -> Result<(&'a [usize], &'a [bool], u64), SiftError> {
    let old = s1_exec_q(1, cxt, 0, 0, 0, 7)?[0];
    let arr = s1_ast_6(9, [d, 0, 0, 0, 0, 0], 0, 0)?;
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    let n = (arr[2] & 0xffff_ffff) as usize;
    // SAFETY: `arr[0]` and `arr[1]` hold `n` elements from `deconstruct_array` in `cxt`.
    Ok((
        unsafe { opt_slice(arr[0] as usize as *const usize, n) },
        unsafe { opt_slice(arr[1] as usize as *const bool, n) },
        arr[2] >> 32,
    ))
}

fn has_extern_param(root: u64) -> Result<bool, SiftError> {
    if root == 0 {
        return Ok(false);
    }
    let mut st = vec![root];
    while let Some(n) = st.pop() {
        if pg_fields::tag(n as *const _) == TAG_PARAM
            && (native_ast::param(n as *const _) & 0xff) == PARAM_EXTERN
        {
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
    tlist: u64,
    target_varno: u64,
    index_var16: u64,
}

pub fn map_var_step(node: u64, ctx: u64) -> Result<u64, SiftError> {
    if node == 0 {
        return Ok(0);
    }
    // SAFETY: `ctx` points to live `VarMapCtx` on caller stack.
    let m = unsafe { &*(ctx as usize as *const VarMapCtx<'_>) };
    crate::plan::cte::tree::mutate_expr(node, &mut |x| {
        if pg_fields::tag(x as *const _) == TAG_VAR {
            let vp = pg_fields::var_info(x as *const _);
            if (vp & 0xffff) == m.index_var16 {
                let idx = (((vp >> 16) & 0xffff) as i16 - 1) as i64;
                let te = pg_fields::nth(m.tlist as *const _, idx);
                let v = pg_fields::target_expr(te as *const _);
                let vatt = ((pg_fields::var_info(v as *const _) >> 16) & 0xffff) as i16;
                let att = match m.att_map {
                    Some(mp) => mp[idx as usize],
                    None => vatt,
                };
                if att < 0 {
                    return Err(SiftError::invalid(
                        "sift: a column of a qual of the hybrid scan is not in its store",
                    ));
                }
                let vt = native_ast::expr_type(v as *const _)?;
                let vtm = native_ast::typmod(v as *const _)? as i32 as i64;
                let vc = native_ast::collation(v as *const _)?;
                return Ok(Some(
                    s1_ast_6(101, [m.target_varno, vt, vc, 0, 0, 0], i64::from(att), vtm)?[0],
                ));
            }
        }
        Ok(None)
    })
}

fn ext_init(
    sh: u64,
    kind: i32,
    fold: bool,
    clause: u64,
    leaf: i32,
    has_arrlen: bool,
) -> Result<Box<RustHybExt>, SiftError> {
    let (collid, akind, col_op, rhs_expr) = if kind == SHQ_IIN {
        let args = native_ast::scalar_args(clause as *const _);
        let f = pg_fields::nth(args as *const _, 0);
        (
            pg_fields::func_collation(f as *const _) as u32,
            0u64,
            0i32,
            pg_fields::nth(args as *const _, 1),
        )
    } else if kind == SHQ_NOTIN {
        let args = native_ast::scalar_args(clause as *const _);
        (
            native_ast::scalar_collation(clause as *const _) as u32,
            0u64,
            0i32,
            pg_fields::nth(args as *const _, 1),
        )
    } else {
        let args = pg_fields::op_args(clause as *const _);
        let l = pg_fields::strip((pg_fields::nth(args as *const _, 0)) as *const _);
        let lt = native_ast::expr_type(l as *const _)? as u32;
        let coll = if kind == SHQ_IEQ || kind == SHQ_IPREFIX {
            commuted_fold_collation(clause)?
        } else {
            pg_fields::op_collation(clause as *const _) as u32
        };
        let ak = if lt == HYB_OID_INT4ARRAY {
            SIFT_ARR_INT4
        } else if lt == HYB_OID_INT8ARRAY {
            SIFT_ARR_INT8
        } else {
            SIFT_ARR_TEXT
        };
        let op = if kind == SHQ_CARD {
            let opno = (pg_fields::operator(clause as *const _) & 0xffff_ffff) as u32;
            hybrid_btree_op(int_op_strat(opno)?) as i32
        } else {
            0
        };
        (coll, ak, op, pg_fields::nth(args as *const _, 1))
    };
    let rhs_typid = native_ast::expr_type(rhs_expr as *const _)? as u32;
    let rhs_state = s1_exec_6(3, [rhs_expr, sh, 0, 0, 0, 0], 4, 0)?[0];
    Ok(Box::new(RustHybExt {
        kind,
        fold,
        leaf,
        has_arrlen,
        collid,
        akind,
        op: col_op,
        rhs_state,
        rhs_typid,
        preds: Vec::new(),
        vals: Box::new([[SiftColValue::zeroed(); 2]; 2]),
        iin_vals: Vec::new(),
    }))
}

fn ext_eval(
    sh: u64,
    rt_econtext: u64,
    cxt: u64,
    ext: &mut RustHybExt,
    remaining: &mut usize,
) -> Result<(bool, bool), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        ext.preds.clear();
        ext.iin_vals.clear();
        let ev = s1_exec_6(3, [ext.rhs_state, rt_econtext, 0, 0, 0, 0], 6, 0)?;
        if ev[1] != 0 {
            return Ok((true, false));
        }
        let d = ev[0];
        match ext.kind {
            SHQ_IPREFIX | SHQ_IEQ => {
                let txt = s1_exec_6(3, [d, 0, 0, 0, 0, 0], 12, 0)?;
                let src = txt[0] as usize as *const c_char;
                let len = txt[1] as u32;
                let lit = s1_exec_6(1, [cxt, u64::from(len.max(1)), 0, 0, 0, 0], 0, 0)?[0] as usize
                    as *mut c_char;
                let mut litlen = 0u32;
                let mut col_op = 0u32;
                let mut nvals = 0i32;
                let rc = hybrid_eval_string_core(
                    ext.kind == SHQ_IEQ,
                    ext.fold,
                    src,
                    len,
                    lit,
                    &mut litlen,
                    &mut col_op,
                    &mut nvals,
                );
                if rc == 1 {
                    return Ok((false, true));
                }
                if rc == 2 {
                    return Ok((true, false));
                }
                let non_c = s1_exec_6(50, [sh, 26, u64::from(ext.collid), 0, 0, 0], 28, 0)?[0];
                ext.vals[0][0] = SiftColValue {
                    v: SiftColValUnion {
                        s: lit.cast_const(),
                    },
                    len: litlen,
                    ..SiftColValue::zeroed()
                };
                ext.vals[0][1] = SiftColValue::from_i64(non_c as i64);
                ext.preds.push(SiftColPred {
                    col: ext.leaf,
                    op: col_op as c_int,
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
                    let txt = s1_exec_6(3, [els[i] as u64, 0, 0, 0, 0, 0], 12, 0)?;
                    let len = txt[1] as u32;
                    let cls = hybrid_iin_elem_class_core(txt[0] as usize as *const c_char, len);
                    if cls == 1 {
                        return Ok((false, true));
                    }
                    if cls == 2 {
                        continue;
                    }
                    let cp = s1_exec_6(1, [cxt, u64::from(len.max(1)), 0, 0, 0, 0], 0, 0)?[0]
                        as usize as *mut u8;
                    if len > 0 {
                        ptr::copy_nonoverlapping(txt[0] as usize as *const u8, cp, len as usize);
                    }
                    ext.iin_vals.push(SiftColValue {
                        v: SiftColValUnion {
                            s: cp.cast::<c_char>(),
                        },
                        len,
                        ..SiftColValue::zeroed()
                    });
                }
                if ext.iin_vals.is_empty() {
                    return Ok((true, false));
                }
                ext.preds.push(SiftColPred {
                    col: ext.leaf,
                    op: SIFT_COL_CMP_IIN as c_int,
                    nvals: ext.iin_vals.len() as c_int,
                    vals: ext.iin_vals.as_ptr(),
                    collid: ext.collid,
                    exc_pass: false,
                });
                Ok((false, false))
            }
            SHQ_ARR_OVERLAP | SHQ_ARR_CONTAINS => {
                let contains = ext.kind == SHQ_ARR_CONTAINS;
                let r0 = s1_exec_6(50, [sh, 0, d, cxt, ext.akind, 0], 9, 0)?;
                let (it, aq) = (r0[0], r0[1]);
                let mut to_heap = false;
                loop {
                    let stp = s1_exec_6(
                        50,
                        [
                            sh,
                            1,
                            it,
                            aq,
                            (remaining as *mut usize) as usize as u64,
                            cxt,
                        ],
                        9,
                        0,
                    )?;
                    if stp[0] == 0 {
                        break;
                    }
                    if stp[1] != 0 {
                        to_heap = true;
                        break;
                    }
                }
                let fin = s1_exec_6(50, [sh, 2, it, aq, u64::from(to_heap), cxt], 9, 0)?;
                let aq_n = fin[0];
                let has_null = fin[1] != 0;
                let sizeof_aq = fin[2] as u32;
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
                        op: SIFT_COL_CMP_NOTNULL as c_int,
                        nvals: 0,
                        vals: ptr::null(),
                        collid: 0,
                        exc_pass: false,
                    });
                    return Ok((false, false));
                }
                ext.vals[0][0] = SiftColValue {
                    v: SiftColValUnion {
                        s: aq as usize as *const c_char,
                    },
                    len: sizeof_aq,
                    ..SiftColValue::zeroed()
                };
                ext.preds.push(SiftColPred {
                    col: ext.leaf,
                    op: if contains {
                        SIFT_COL_CMP_ARR_CONTAINS
                    } else {
                        SIFT_COL_CMP_ARR_OVERLAP
                    } as c_int,
                    nvals: 1,
                    vals: ext.vals[0].as_ptr(),
                    collid: ext.collid,
                    exc_pass: false,
                });
                if ext.has_arrlen {
                    ext.vals[1][0] = SiftColValue::from_i64(if contains { aq_n as i64 } else { 1 });
                    ext.preds.push(SiftColPred {
                        col: ext.leaf + 1,
                        op: SIFT_COL_CMP_GE as c_int,
                        nvals: 1,
                        vals: ext.vals[1].as_ptr(),
                        collid: 0,
                        exc_pass: false,
                    });
                }
                Ok((false, false))
            }
            SHQ_NE => {
                ext.vals[0][0] = SiftColValue::zeroed();
                let _ = s1_exec_6(
                    50,
                    [
                        sh,
                        u64::from(ext.rhs_typid),
                        d,
                        (&raw mut ext.vals[0][0]) as usize as u64,
                        cxt,
                        0,
                    ],
                    8,
                    0,
                )?;
                ext.preds.push(SiftColPred {
                    col: ext.leaf,
                    op: SIFT_COL_CMP_NE as c_int,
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
                ext.iin_vals.resize(n, SiftColValue::zeroed());
                for (i, &ev_d) in els.iter().enumerate() {
                    let _ = s1_exec_6(
                        50,
                        [
                            sh,
                            elem,
                            ev_d as u64,
                            (&raw mut ext.iin_vals[i]) as usize as u64,
                            cxt,
                            0,
                        ],
                        8,
                        0,
                    )?;
                }
                ext.preds.push(SiftColPred {
                    col: ext.leaf,
                    op: SIFT_COL_CMP_NOTIN as c_int,
                    nvals: n as c_int,
                    vals: ext.iin_vals.as_ptr(),
                    collid: ext.collid,
                    exc_pass: false,
                });
                Ok((false, false))
            }
            SHQ_CARD => {
                let v = if ext.rhs_typid == INT4OID {
                    i64::from(d as u32 as i32)
                } else {
                    d as i64
                };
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
            _ => Err(SiftError::invalid(
                "sift: a standard qual is no extended one",
            )),
        }
    }
}

pub fn hybrid_open(sh: u64, estate: u64, heap: u64) -> Result<*mut RustHybState, SiftError> {
    let (ptr, p) = hyb_state_attach(sh, estate)?;
    let (cpriv, cexprs, scan_tlist) = (p[4], p[5], p[6]);
    let ints = pg_fields::nth(cpriv as *const _, 0);
    let qinfo = pg_fields::nth(cpriv as *const _, 1);
    let estc = pg_fields::nth(cpriv as *const _, 2);
    let nints = pg_fields::length(ints as *const _) as i64;
    let g = |idx: i64| -> Result<i32, SiftError> {
        Ok(s1_ast_6(2, [ints, 0, 0, 0, 0, 0], idx, 0)?[0] as i32)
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
        let cnode = pg_fields::nth(estc as *const _, i as i64);
        *slot = f64::from_bits(s1_ast_6(5, [cnode, 0, 0, 0, 0, 0], 0, 0)?[0]);
    }
    let mut queries = Vec::with_capacity(nqueries.max(0) as usize);
    for i in 0..nqueries {
        let qe = pg_fields::nth(cexprs as *const _, i64::from(i));
        queries.push(s1_exec_6(3, [qe, sh, 0, 0, 0, 0], 4, 0)?[0]);
    }
    let text_index = s1_exec_6(50, [sh, u64::from(text_oid), 0, 1, 0, 0], 2, 0)?[0];
    let heap_relid = s1_exec_q(20, heap, 0, 0, 0, 10)?[0];
    let store_target = if is_table {
        heap_relid
    } else {
        u64::from(store_oid)
    };
    let op_res = s1_exec_6(50, [sh, store_target, u64::from(is_table), 0, 0, 0], 2, 0)?;
    let ops = op_res[0];
    let tsch_att_first = op_res[1] as usize as *const c_int;
    let store_index = if is_table {
        0
    } else {
        s1_exec_6(50, [sh, u64::from(store_oid), 0, 1, 0, 0], 2, 0)?[0]
    };
    let res3 = s1_exec_6(50, [sh, text_index, heap, 0, 0, 0], 3, 0)?;
    let (qual_econtext, rt_econtext, heapslot, cxt) = (res3[0], res3[1], res3[2], res3[3]);

    let ntl = pg_fields::length(scan_tlist as *const _) as usize;
    let mut idx_map = Vec::with_capacity(ntl);
    if !is_table {
        let indnatts = s1_exec_6(50, [sh, 29, store_index, 0, 0, 0], 28, 0)?[0] as usize;
        let indkey_p =
            s1_exec_6(50, [sh, 27, store_index, 0, 0, 0], 28, 0)?[0] as usize as *const i16;
        // SAFETY: `indkey_p` points to `indnatts` `AttrNumber`s.
        let indkey = unsafe { opt_slice(indkey_p, indnatts) };
        for i in 0..ntl {
            let te = pg_fields::nth(scan_tlist as *const _, i as i64);
            let ex = pg_fields::target_expr(te as *const _);
            if pg_fields::tag(ex as *const _) == TAG_VAR {
                let vatt = ((pg_fields::var_info(ex as *const _) >> 16) & 0xffff) as i16;
                let mapped = indkey
                    .iter()
                    .position(|&a| a == vatt)
                    .map_or(-1i16, |j| (j + 1) as i16);
                idx_map.push(mapped);
            } else {
                idx_map.push(-1);
            }
        }
    }
    let (_, outer_var, index_var) = s1_special_vars()?;
    let map_q = |q: u64, target_varno: u64, use_idx_map: bool| -> Result<u64, SiftError> {
        let ctx = VarMapCtx {
            att_map: if use_idx_map && !is_table {
                Some(&idx_map)
            } else {
                None
            },
            tlist: scan_tlist,
            target_varno,
            index_var16: u64::from(index_var & 0xffff),
        };
        map_var_step(q, (&raw const ctx) as usize as u64)
    };

    let mut pushed = Vec::new();
    let mut heap_forms = Vec::new();
    let mut rel_forms = Vec::new();
    let mut std_quals = Vec::new();
    let mut hint_quals = Vec::new();
    let mut hint_caps = Vec::new();
    let mut res_forms = Vec::new();
    let mut ex_forms = Vec::new();
    let mut exts = Vec::new();

    let total_exprs = pg_fields::length(cexprs as *const _) as i64;
    let first_p = if !is_table {
        s1_exec_6(50, [sh, 28, store_index, 0, 0, 0], 28, 0)?[0] as usize as *const c_int
    } else {
        ptr::null()
    };
    for ei in i64::from(nqueries)..total_exprs {
        let qi = ei - i64::from(nqueries);
        let q = pg_fields::nth(cexprs as *const _, ei);
        let kind = s1_ast_6(2, [qinfo, 0, 0, 0, 0, 0], 3 * qi, 0)?[0] as i32;
        let col = s1_ast_6(2, [qinfo, 0, 0, 0, 0, 0], 3 * qi + 1, 0)?[0] as i32;
        let third = s1_ast_6(2, [qinfo, 0, 0, 0, 0, 0], 3 * qi + 2, 0)?[0] as i32;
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
                    return Err(SiftError::invalid(
                        "sift: a sift_table takes only standard quals in a hybrid scan",
                    ));
                }
                // SAFETY: `first_p` covers `col + 1`.
                let leaf = unsafe { *first_p.add((col + 1) as usize) };
                let ci = s1_exec_6(50, [sh, store_index, leaf as u32 as u64, 0, 0, 0], 6, 0)?;
                let has_arrlen = ((ci[0] >> 16) & 1) != 0;
                pushed.push(q);
                heap_forms.push(map_q(q, u64::from(outer_var), false)?);
                rel_forms.push(map_q(q, 1, false)?);
                exts.push(ext_init(sh, kind, third != 0, q, leaf, has_arrlen)?);
            }
        }
    }
    let to_l = |v: &[u64]| -> Result<u64, SiftError> {
        if v.is_empty() {
            Ok(0)
        } else {
            pg_node_list(v, false)
        }
    };
    let hl = to_l(&heap_forms)?;
    let rl = to_l(&rel_forms)?;
    let has_ep = has_extern_param(hl)?;
    let res_l = to_l(&res_forms)?;
    let ex_l = to_l(&ex_forms)?;
    let pushed_l = to_l(&pushed)?;
    let std_l = to_l(&std_quals)?;
    let hint_l = to_l(&hint_quals)?;

    let heap_quals = s1_exec_6(3, [hl, sh, 0, 0, 0, 0], 5, 0)?[0];
    let residual_state = s1_exec_6(3, [res_l, sh, 0, 0, 0, 0], 5, 0)?[0];
    let exists_state = s1_exec_6(3, [ex_l, sh, 0, 0, 0, 0], 5, 0)?[0];

    let (table_quals, keys, rtkeys, nkeys, nrt, sizeof_sk, hint_keys, hint_rtkeys, nhint, nhrt) =
        if is_table {
            let tq = s1_exec_6(50, [sh, 22, ops, heap, std_l, 0], 28, 0)?[0];
            (tq, 0, 0, 0, 0, 0, 0, 0, 0, 0)
        } else {
            let sk0 = s1_exec_6(50, [sh, store_index, std_l, 0, 0, 0], 5, 0)?;
            let hk0 = s1_exec_6(50, [sh, store_index, hint_l, 0, 0, 0], 5, 0)?;
            (
                0,
                sk0[0],
                sk0[1],
                (sk0[2] & 0xffff_ffff) as i32,
                (sk0[2] >> 32) as i32,
                sk0[3] as usize,
                hk0[0],
                hk0[1],
                (hk0[2] & 0xffff_ffff) as i32,
                (hk0[2] >> 32) as i32,
            )
        };
    let _ = s1_exec_6(
        50,
        [sh, 7, u64::from(host), u64::from(is_table), 1, 0],
        28,
        0,
    )?;

    // SAFETY: `ptr` is valid and no other reference is held.
    let st = unsafe { &mut *ptr };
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
    st.heap = heap;
    st.heap_decide = true;
    st.scan_tlist = scan_tlist;
    st.text_index = text_index;
    st.store_index = store_index;
    st.ops = ops;
    st.tsch_att_first = tsch_att_first;
    st.queries = queries;
    st.pushed_quals = pushed_l;
    st.priced_quals = if has_ep { rl } else { 0 };
    st.heap_quals = heap_quals;
    st.residual_state = residual_state;
    st.exists_state = exists_state;
    st.nexists = ex_forms.len() as i32;
    st.qual_econtext = qual_econtext;
    st.rt_econtext = rt_econtext;
    st.heapslot = heapslot;
    st.cxt = cxt;
    st.table_quals = table_quals;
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
    Ok(ptr)
}

pub fn eval_quals(sh: u64, ptr: *mut RustHybState, work_mem_kb: i64) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (rt_ec, cxt, store_index, keys, rtkeys, nkeys, nrt, nhint, sizeof_sk, est_rows) = (
            (*ptr).rt_econtext,
            (*ptr).cxt,
            (*ptr).store_index,
            (*ptr).keys,
            (*ptr).rtkeys,
            (*ptr).nkeys,
            (*ptr).nrt,
            (*ptr).nhint,
            (*ptr).sizeof_scankey,
            (*ptr).est[0],
        );
        let _ = s1_exec_q(3, rt_ec, 0, 0, 0, 1)?;
        if nrt > 0 {
            let _ = s1_exec_6(50, [sh, 24, rt_ec, rtkeys, nrt as u32 as u64, 0], 28, 0)?;
        }
        let scan_keys = if sizeof_sk > 0 {
            let bytes = ((nkeys + nhint).max(1) as usize) * sizeof_sk;
            s1_exec_6(1, [cxt, bytes as u64, 0, 0, 0, 0], 0, 0)?[0]
        } else {
            0
        };

        (*ptr).exact_quals = true;
        (*ptr).ext_preds.clear();
        (*ptr).scan_keys = scan_keys;
        (*ptr).nscan = 0;
        (*ptr).key_scale = 1.0;

        let acl_max = (s1_ast_6(50, [i64::from(nkeys.max(1)) as u64, 8, 0, 0, 0, 0], 16, 12)?[0]
            as i32)
            .max(1);
        let mut exact = true;
        let mut key_scale = 1.0f64;
        let mut nscan = 0i32;

        for k in 0..nkeys {
            let sk = s1_exec_6(50, [sh, keys, k as u64, store_index, 0, 0], 7, 0)?;
            if (sk[0] & (SK_ISNULL | SK_SEARCHNULL | SK_SEARCHNOTNULL_WORD)) == SK_ISNULL {
                return Ok(false);
            }
        }
        for i in 0..nrt {
            let sk = s1_exec_6(50, [sh, rtkeys, i as u64, 0, 1, 0], 7, 0)?;
            let sz = sk[1] as i32;
            if sz > 0 {
                key_scale *= hybrid_key_set_scale(est_rows, sz, acl_max, SIFT_HYB_ARRAY_GUESS);
            }
        }
        for k in 0..nkeys {
            let sk = s1_exec_6(50, [sh, keys, k as u64, store_index, 0, 0], 7, 0)?;
            let sz = sk[1] as i32;
            if sz > acl_max || sk[2] == 0 {
                exact = false;
            } else {
                let _ = s1_exec_6(50, [sh, 25, scan_keys, nscan as u64, keys, k as u64], 28, 0)?;
                nscan += 1;
            }
        }

        let mut remaining = (work_mem_kb.max(1) as usize) * 512;
        let nexts = (*ptr).exts.len();
        let mut all_preds = Vec::with_capacity(nexts * 2);
        for i in 0..nexts {
            let ext = &mut *(&mut (*ptr).exts)[i];
            let (unsat, to_heap) = ext_eval(sh, rt_ec, cxt, ext, &mut remaining)?;
            if unsat {
                return Ok(false);
            }
            exact &= !to_heap;
            all_preds.extend_from_slice(&ext.preds);
        }

        (*ptr).exact_quals = exact;
        (*ptr).nscan = nscan;
        (*ptr).key_scale = key_scale;
        (*ptr).ext_preds = all_preds;

        Ok(true)
    }
}
