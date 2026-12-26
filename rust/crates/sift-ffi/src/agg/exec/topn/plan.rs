//! Top-N planner hooks, costing, offset pushdown, and spec pack/unpack
//! (replaces Part 1 of `src/host_pg/agg_exec_topn_plan.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::pg::JSONBOID;
use sift_host::SiftError;

use crate::agg::exec::consts::{INT2OID, INT4OID, INT8OID, TEXTOID, VARCHAROID};
use crate::agg::exec::vexpr::expr_str::CSiftAggCol;
use crate::agg::exec::win::plan_exports::{
    sift_rs_topn_index_key_type_ok, sift_rs_topn_int_order_type, sift_rs_topn_table_key_type_ok,
};
use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_input_attno;

use crate::agg::exec::abi::{
    par::{
        PG_CMD_SELECT, PG_COERCE_EXPLICIT_CALL, PG_F_INT8_INT2, PG_F_INT8_INT4,
        PG_F_JSONB_OBJECT_FIELD, PG_F_JSONB_OBJECT_FIELD_TEXT, PG_FIRST_NORMAL_OID, PG_LIMIT_COUNT,
        PG_LIMIT_WITH_TIES, PG_PARAM_EXTERN, PWT_TAG_COERCEVIAIO, PWT_TAG_CONST,
        PWT_TAG_CUSTOMPATH, PWT_TAG_FUNCEXPR, PWT_TAG_GATHERMERGEPATH, PWT_TAG_OPEXPR,
        PWT_TAG_PARAM, PWT_TAG_PROJECTIONPATH, PWT_TAG_RELABEL, PWT_TAG_SORTPATH, PWT_TAG_VAR,
        SIFT_AGG_PARAM_ROWS, SIFT_TOURN_MAX_KEYS,
    },
    win_topn::{CSiftAggInput, CSiftAggRelSource, CSiftAggTopNSpec, CSiftTournKey},
};
use crate::{
    agg::exec::{
        abi::pg_leaves::{
            ExplainPropertyBool, ExplainPropertyInteger, ExplainPropertyList, ExplainPropertyText,
            agg_enabled, alloc_null_safe_cstr, c_try, contain_volatile_functions, copyObjectImpl,
            cstr_from_ptr, exprCollation, exprType, fast, get_equality_op_for_ordering_op,
            get_opcode, get_sortgroupclause_expr, get_sortgroupref_clause_noerr, lappend,
            list_copy_head, list_len, list_nth_ptr, makeString, mcxt_cur, node_fields, node_tag,
            p_u64, plan_op, pwt_pg_entry, sift_path_disabled, sift_strip_relabel, u64_p,
        },
        vexpr::host::sift_agg_col_order_ok,
    },
    agg_plan_pl_rest_ffi::path_build::sift_agg_scan_tlist,
    ile::{
        safety::agg_planned_rinfos_may_raise, safety_pred::agg_planned_expr_may_raise,
        unique_key::sift_agg_var_nonnull, util::sift_agg_rel_sorted_by,
    },
    r3_apv_ffi::{
        core_a::explain::sift_agg_deparse_planning,
        vexpr_plan_ffi::{sift_agg_input_add_text, sift_agg_input_add_var, sift_agg_vexpr_quals},
    },
    sys::crt::host::store_host::sift_store_ops_for_oid,
};

unsafe fn sort_key_text(root: *mut c_void, e: *mut c_void) -> Result<String, SiftError> {
    let mut_e: *mut c_void = u64_p(plan_op(8, &[p_u64(e), p_u64(root)])?[0]);
    // SAFETY: `sift_agg_deparse_planning` runs under `c_try`.
    let p = unsafe { c_try(|| sift_agg_deparse_planning(root, mut_e, false))? };
    Ok(cstr_from_ptr(p).to_owned())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_topn_desc(root: *mut c_void, nkeys: c_int) -> *mut c_void {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let rtf = node_fields(19, root)?;
            let qf = node_fields(20, u64_p(rtf[0]))?;
            let head = c_try(|| list_copy_head(u64_p(qf[3]), nkeys))?;
            let tlist: *mut c_void = u64_p(qf[2]);
            let mut keys: *mut c_void = ptr::null_mut();
            let nh = list_len(head);
            for i in 0..nh {
                let sgc = list_nth_ptr(head, i);
                let sf = node_fields(12, sgc)?;
                let mut desc = false;
                let _ = c_try(|| get_equality_op_for_ordering_op(sf[0] as u32, &raw mut desc))?;
                let nf = sf[1] != 0;
                let expr = c_try(|| get_sortgroupclause_expr(sgc, tlist))?;
                let txt = sort_key_text(root, expr)?;
                let d_s = if desc { " DESC" } else { "" };
                let n_s = if nf == desc {
                    ""
                } else if nf {
                    " NULLS FIRST"
                } else {
                    " NULLS LAST"
                };
                let cs = alloc_null_safe_cstr(&format!("{}{}{}", txt, d_s, n_s))?;
                let sn = c_try(|| makeString(cs))?;
                keys = c_try(|| lappend(keys, sn))?;
            }
            Ok(keys)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_topn_bound(limit: *const c_void, offset: *const c_void) -> i64 {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            if limit.is_null() || node_tag(limit) != PWT_TAG_CONST {
                return Ok(-1);
            }
            let lf = node_fields(1, limit)?;
            if lf[1] != 0 {
                return Ok(-1);
            }
            let ov = if offset.is_null() {
                0i64
            } else if node_tag(offset) == PWT_TAG_CONST {
                let of = node_fields(1, offset)?;
                if of[1] != 0 {
                    return Ok(-1);
                }
                of[2] as i64
            } else {
                return Ok(-1);
            };
            Ok((lf[2] as i64).checked_add(ov).unwrap_or(-1))
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_topn_explain(
    es: *mut c_void,
    keys: *const c_void,
    bound: i64,
    prefix: bool,
    ties: bool,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let mut labels: *mut c_void = ptr::null_mut();
            let nk = list_len(keys);
            for i in 0..nk {
                let k = list_nth_ptr(keys, i);
                let s: *mut c_void = u64_p(fast(13, p_u64(k), 0, 0));
                labels = c_try(|| lappend(labels, s))?;
            }
            let prop = if prefix {
                c"Presorted Key".as_ptr()
            } else {
                c"Sort Key".as_ptr()
            };
            c_try(|| {
                ExplainPropertyList(prop, labels, es);
                if bound >= 0 {
                    ExplainPropertyInteger(c"Row Bound".as_ptr(), ptr::null(), bound, es);
                } else if bound == -1 {
                    ExplainPropertyText(
                        c"Row Bound Source".as_ptr(),
                        c"Query parameters".as_ptr(),
                        es,
                    );
                }
                if ties {
                    ExplainPropertyBool(c"Includes Ties".as_ptr(), true, es);
                }
            })
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_topn_tournament_keys_ok(spec: *const CSiftAggTopNSpec) -> bool {
    // SAFETY: `spec` is valid.
    unsafe {
        if (*spec).is_table {
            let ops = sift_store_ops_for_oid((*spec).indexoid, true)
                .cast::<crate::agg::exec::abi::win_topn::CSiftStoreOps>();
            if ops.is_null() || cstr_from_ptr((*ops).name) != "f2" {
                return false;
            }
        }
        for k in 0..((*spec).nkeys as usize) {
            if !(*spec).keyexpr[k].is_null() || !sift_rs_topn_int_order_type((*spec).key[k].typid) {
                return false;
            }
        }
        true
    }
}

unsafe fn count_param(mut n: *const c_void) -> Result<*const c_void, SiftError> {
    if node_tag(n) == PWT_TAG_FUNCEXPR {
        let ff = node_fields(4, n)?;
        let fid = ff[0] as u32;
        if fid == PG_F_INT8_INT4 || fid == PG_F_INT8_INT2 {
            n = list_nth_ptr(u64_p(ff[2]), 0);
        }
    }
    if node_tag(n) == PWT_TAG_PARAM && node_fields(2, n)?[0] == PG_PARAM_EXTERN {
        Ok(n)
    } else {
        Ok(ptr::null())
    }
}

unsafe fn count_ok(n: *const c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(true);
    }
    if node_tag(n) == PWT_TAG_CONST {
        return Ok((node_fields(1, n)?[0] as u32) == INT8OID);
    }
    // SAFETY: `count_param` inspects valid PG node `n`.
    let prm = unsafe { count_param(n)? };
    if prm.is_null() {
        return Ok(false);
    }
    let pt = node_fields(2, prm)?[2] as u32;
    Ok(pt == INT8OID || pt == INT4OID || pt == INT2OID)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_topn_count_value(
    params: *mut c_void,
    n: *const c_void,
    out: *mut i64,
) -> bool {
    if n.is_null() {
        return false;
    }
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            if node_tag(n) == PWT_TAG_CONST {
                let cf = node_fields(1, n)?;
                let isnull = cf[1] != 0;
                *out = if isnull { 0 } else { cf[2] as i64 };
                return Ok(!isnull);
            }
            let param = count_param(n)?;
            let pf = node_fields(2, param)?;
            let pid = pf[1];
            let ptype = pf[2] as u32;
            let prm = plan_op(1, &[p_u64(params), pid])?;
            let isnull = prm[1] != 0;
            *out = if isnull {
                0
            } else if ptype == INT8OID {
                prm[0] as i64
            } else if ptype == INT4OID {
                i64::from(prm[0] as i32)
            } else {
                i64::from(prm[0] as i16)
            };
            Ok(!isnull)
        })
    }
}

pub(crate) unsafe fn plan_rows(
    limit: *const c_void,
    offset: *const c_void,
) -> Result<f64, SiftError> {
    let lv = if !limit.is_null() && node_tag(limit) == PWT_TAG_CONST {
        let lf = node_fields(1, limit)?;
        if lf[1] == 0 {
            (lf[2] as i64) as f64
        } else {
            SIFT_AGG_PARAM_ROWS
        }
    } else {
        SIFT_AGG_PARAM_ROWS
    };
    let ov = if !offset.is_null() && node_tag(offset) == PWT_TAG_CONST {
        let of = node_fields(1, offset)?;
        if of[1] == 0 {
            (of[2] as i64) as f64
        } else {
            0.0
        }
    } else {
        0.0
    };
    Ok(lv + ov)
}

unsafe fn outputs_may_raise(root: *mut c_void, q: *const c_void) -> Result<bool, SiftError> {
    let qf = node_fields(20, q)?;
    let tl: *const c_void = u64_p(qf[2]);
    let sc: *mut c_void = u64_p(qf[3]);
    let n = list_len(tl);
    // SAFETY: checks non-sort-key target expressions for raising ops.
    unsafe {
        for i in 0..n {
            let te = list_nth_ptr(tl, i);
            let tef = node_fields(8, te)?;
            let sref = tef[2] as u32;
            if c_try(|| get_sortgroupref_clause_noerr(sref, sc))?.is_null()
                && c_try(|| agg_planned_expr_may_raise(root, u64_p(tef[0])))?
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(crate) unsafe fn shape_ok(
    root: *mut c_void,
    spec: *mut CSiftAggTopNSpec,
) -> Result<bool, SiftError> {
    let rtf = node_fields(19, root)?;
    let q: *const c_void = u64_p(rtf[0]);
    let qf = node_fields(20, q)?;
    let fl = qf[1];
    let sc: *const c_void = u64_p(qf[3]);
    let lc: *mut c_void = u64_p(qf[6]);
    let lo: *mut c_void = u64_p(qf[7]);
    // SAFETY: validates SELECT + ORDER BY + LIMIT shape.
    unsafe {
        if !agg_enabled()
            || qf[0] != PG_CMD_SELECT
            || (fl & (1 | 16 | 32 | 2 | 4 | 64 | 128 | 256)) != 0
            || sc.is_null()
            || (list_len(sc) as usize) > SIFT_TOURN_MAX_KEYS
            || lc.is_null()
            || !count_ok(lc)?
            || !count_ok(lo)?
            || outputs_may_raise(root, q)?
        {
            return Ok(false);
        }
        if node_tag(lc) == PWT_TAG_CONST {
            let lcf = node_fields(1, lc)?;
            if lcf[1] != 0 || (lcf[2] as i64) <= 0 {
                return Ok(false);
            }
        }
        if !lo.is_null() && node_tag(lo) == PWT_TAG_CONST {
            let lof = node_fields(1, lo)?;
            if lof[1] == 0 && (lof[2] as i64) < 0 {
                return Ok(false);
            }
        }
        let lopt = ((fl >> 16) & 0xffff) as u32;
        (*spec).limit = lc;
        (*spec).offset = lo;
        (*spec).with_ties = lopt == PG_LIMIT_WITH_TIES;
        Ok(lopt == PG_LIMIT_COUNT || (*spec).with_ties)
    }
}

pub(crate) struct TopNPlan {
    pub(crate) root: *mut c_void,
    pub(crate) rel: *mut c_void,
    pub(crate) out: *mut c_void,
    pub(crate) src: *const CSiftAggRelSource,
    pub(crate) spec: CSiftAggTopNSpec,
    pub(crate) inp: CSiftAggInput,
    pub(crate) scan_tlist: *mut c_void,
    pub(crate) quals: *mut c_void,
    pub(crate) lead: *mut c_void,
}

unsafe fn key_col(
    p: &mut TopNPlan,
    v: *const c_void,
    key: *mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let vf = node_fields(0, v)?;
    let vatt = vf[1] as i64 as i16;
    let vtype = vf[3] as u32;
    // SAFETY: maps sort key Var to table or index column slot.
    unsafe {
        if p.spec.is_table {
            *key = core::mem::zeroed();
            (*key).attno = i32::from(vatt);
            (*key).typid = vtype;
            return Ok(sift_rs_topn_table_key_type_ok(vtype));
        }
        let slot = if vtype == TEXTOID || vtype == VARCHAROID {
            c_try(|| sift_agg_input_add_text(&raw mut p.inp, v))?
        } else {
            c_try(|| sift_agg_input_add_var(&raw mut p.inp, v))?
        };
        if slot < 0 {
            return Ok(false);
        }
        let col = &p.inp.col[slot as usize];
        if !sift_rs_topn_index_key_type_ok(col.typid, col.r#type) {
            return Ok(false);
        }
        *key = core::mem::zeroed();
        (*key).attno = i32::from(col.attno);
        (*key).typid = col.typid;
        (*key).scale = i32::from(col.scale);
        Ok(true)
    }
}

unsafe fn json_doc(n: *const c_void, relid: u32) -> Result<bool, SiftError> {
    if node_tag(n) == PWT_TAG_VAR {
        let vf = node_fields(0, n)?;
        return Ok((vf[0] as u32) == relid
            && vf[2] == 0
            && (vf[1] as i64 as i16) > 0
            && (vf[3] as u32) == JSONBOID);
    }
    // SAFETY: `json_member` inspects valid PG node `n`.
    unsafe { json_member(n, relid, PG_F_JSONB_OBJECT_FIELD) }
}

unsafe fn json_member(n: *const c_void, relid: u32, fnoid: u32) -> Result<bool, SiftError> {
    if node_tag(n) != PWT_TAG_OPEXPR {
        return Ok(false);
    }
    let of = node_fields(3, n)?;
    // SAFETY: `get_opcode` runs under `c_try`.
    if unsafe { c_try(|| get_opcode(of[0] as u32))? } != fnoid {
        return Ok(false);
    }
    let args: *const c_void = u64_p(of[1]);
    let a1 = list_nth_ptr(args, 1);
    if node_tag(a1) != PWT_TAG_CONST || node_fields(1, a1)?[1] != 0 {
        return Ok(false);
    }
    // SAFETY: `json_doc` inspects valid PG node `args[0]`.
    unsafe { json_doc(list_nth_ptr(args, 0), relid) }
}

unsafe fn uncast(n: *const c_void) -> Result<*const c_void, SiftError> {
    let tag = node_tag(n);
    if tag == PWT_TAG_RELABEL || tag == PWT_TAG_COERCEVIAIO {
        // SAFETY: recursively strips valid PG relabel/coerce node.
        return unsafe { uncast(u64_p(node_fields(22, n)?[0])) };
    }
    if tag != PWT_TAG_FUNCEXPR {
        return Ok(n);
    }
    let ff = node_fields(4, n)?;
    if ff[1] == PG_COERCE_EXPLICIT_CALL || (ff[0] as u32) >= PG_FIRST_NORMAL_OID {
        return Ok(n);
    }
    let args: *const c_void = u64_p(ff[2]);
    let na = list_len(args);
    for i in 1..na {
        if node_tag(list_nth_ptr(args, i)) != PWT_TAG_CONST {
            return Ok(n);
        }
    }
    // SAFETY: recursively strips valid PG implicit cast node.
    unsafe { uncast(list_nth_ptr(args, 0)) }
}

unsafe fn pg_reads_in_order(out: *const c_void) -> Result<bool, SiftError> {
    let plist: *const c_void = u64_p(node_fields(18, out)?[2]);
    let n = list_len(plist);
    for i in 0..n {
        let path = list_nth_ptr(plist, i);
        let mut cur: *const c_void = path;
        while matches!(
            node_tag(cur),
            PWT_TAG_PROJECTIONPATH | PWT_TAG_GATHERMERGEPATH
        ) {
            cur = u64_p(node_fields(16, cur)?[3]);
        }
        if node_tag(path) != PWT_TAG_CUSTOMPATH
            && !sift_path_disabled(path)
            && node_tag(cur) != PWT_TAG_SORTPATH
        {
            return Ok(true);
        }
    }
    Ok(false)
}

unsafe fn json_key(p: &mut TopNPlan, sort: *mut c_void, k: usize) -> Result<bool, SiftError> {
    let relid = node_fields(17, p.rel)?[0] as u32;
    // SAFETY: checks JSONB member sort key expression eligibility.
    unsafe {
        let typid = c_try(|| exprType(sort))?;
        let unc = uncast(sort)?;
        if (!json_member(unc, relid, PG_F_JSONB_OBJECT_FIELD_TEXT)?
            && !json_member(unc, relid, PG_F_JSONB_OBJECT_FIELD)?)
            || typid >= PG_FIRST_NORMAL_OID
            || c_try(|| contain_volatile_functions(sort))?
            || (c_try(|| agg_planned_expr_may_raise(p.root, sort))? && pg_reads_in_order(p.out)?)
        {
            return Ok(false);
        }
        p.spec.key[k] = core::mem::zeroed();
        p.spec.key[k].typid = typid;
        p.spec.keyexpr[k] = c_try(|| copyObjectImpl(sort))?;
        Ok(true)
    }
}

pub(crate) unsafe fn compile_keys(p: &mut TopNPlan) -> Result<bool, SiftError> {
    let rtf = node_fields(19, p.root)?;
    let qf = node_fields(20, u64_p(rtf[0]))?;
    let sc: *const c_void = u64_p(qf[3]);
    let tl: *mut c_void = u64_p(qf[2]);
    let relid = node_fields(17, p.rel)?[0] as u32;
    let n = list_len(sc);
    // SAFETY: compiles each ORDER BY SortGroupClause into `p.spec`.
    unsafe {
        for i in 0..n {
            let sgc = list_nth_ptr(sc, i);
            let sf = node_fields(12, sgc)?;
            let sortop = sf[0] as u32;
            let nf = sf[1] != 0;
            let sort = c_try(|| get_sortgroupclause_expr(sgc, tl))?;
            let e = sift_strip_relabel(sort);
            let mut reverse = false;
            if c_try(|| get_equality_op_for_ordering_op(sortop, &raw mut reverse))? == 0 {
                return Ok(false);
            }
            let nk = p.spec.nkeys as usize;
            if node_tag(e) == PWT_TAG_VAR {
                let st = c_try(|| exprType(sort))?;
                let et = c_try(|| exprType(e))?;
                let vno = node_fields(0, e)?[0] as u32;
                let mut kc: CSiftAggCol = core::mem::zeroed();
                if st != et || vno != relid || !key_col(p, e, &raw mut kc)? {
                    return Ok(false);
                }
                p.spec.key[nk] = kc;
            } else if !json_key(p, sort, nk)? {
                return Ok(false);
            }
            p.spec.order[nk] = CSiftTournKey {
                desc: reverse,
                nulls_first: nf,
            };
            p.spec.sortop[nk] = sortop;
            p.spec.collation[nk] = c_try(|| exprCollation(sort))?;
            if nk == 0 {
                p.lead = if node_tag(e) == PWT_TAG_VAR {
                    e as *mut c_void
                } else {
                    ptr::null_mut()
                };
                if c_try(|| sift_agg_var_nonnull(p.root, p.rel, p.lead))? {
                    p.spec.order[0].nulls_first = reverse;
                }
            }
            p.spec.nkeys += 1;
        }
    }
    Ok(true)
}

pub(crate) unsafe fn tlist_pos(
    tlist: *const c_void,
    inp: *const CSiftAggInput,
    col: i32,
) -> Result<i32, SiftError> {
    // SAFETY: `sift_agg_input_attno` is pure Rust.
    let target = unsafe { sift_agg_input_attno(inp.cast(), col) };
    let n = list_len(tlist);
    for i in 0..n {
        let te = list_nth_ptr(tlist, i);
        let e: *const c_void = u64_p(node_fields(8, te)?[0]);
        if (node_fields(0, e)?[1] as i64 as i32) == target {
            return Ok(i);
        }
    }
    Ok(-1)
}

pub(crate) unsafe fn compile_outputs(p: &mut TopNPlan) -> Result<bool, SiftError> {
    let of = node_fields(18, p.out)?;
    let rf = node_fields(17, p.rel)?;
    let inv_tag = fast(10, 0, 1, 0) as i32;
    // SAFETY: checks all scan_tlist entries are user attributes and cover all column sort keys.
    unsafe {
        p.scan_tlist = c_try(|| sift_agg_scan_tlist(u64_p(of[1]), rf[0] as u32, inv_tag))?;
        let n = list_len(p.scan_tlist);
        for i in 0..n {
            let te = list_nth_ptr(p.scan_tlist, i);
            let e: *const c_void = u64_p(node_fields(8, te)?[0]);
            if (node_fields(0, e)?[1] as i64 as i16) <= 0 {
                return Ok(false);
            }
        }
        for k in 0..(p.spec.nkeys as usize) {
            if p.spec.keyexpr[k].is_null()
                && tlist_pos(
                    p.scan_tlist,
                    &raw const p.inp,
                    i32::from(p.spec.key[k].attno),
                )? < 0
            {
                return Ok(false);
            }
        }
    }
    Ok(!p.scan_tlist.is_null())
}

pub(crate) unsafe fn compile_quals(p: &mut TopNPlan) -> Result<bool, SiftError> {
    let rf = node_fields(17, p.rel)?;
    let relid = rf[0] as u32;
    let bri: *mut c_void = u64_p(rf[7]);
    let n = list_len(bri);
    // SAFETY: validates non-pseudoconstant, non-raising quals compile against `p.inp`.
    unsafe {
        for i in 0..n {
            let ri = list_nth_ptr(bri, i);
            let rif = node_fields(13, ri)?;
            if rif[0] != 0 {
                return Ok(false);
            }
            p.quals = c_try(|| lappend(p.quals, u64_p(rif[1])))?;
        }
        if c_try(|| agg_planned_rinfos_may_raise(p.root, bri))? {
            return Ok(false);
        }
        let mut probe = vec![0u8; 41616];
        let cx = mcxt_cur();
        c_try(|| {
            sift_agg_vexpr_quals(
                cx,
                p.quals,
                relid,
                ptr::null_mut(),
                &raw mut p.inp,
                probe.as_mut_ptr().cast(),
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_topn_leading_key_ordered(spec: *const CSiftAggTopNSpec) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let att = i32::from((*spec).key[0].attno);
            Ok(
                c_try(|| sift_agg_col_order_ok((*spec).key[0].typid, (*spec).collation[0], true))?
                    && c_try(|| {
                        sift_agg_rel_sorted_by(
                            (*spec).indexoid,
                            (*spec).is_table,
                            &raw const att,
                            1,
                        )
                    })?
                    && (*spec).order[0].desc == (*spec).order[0].nulls_first,
            )
        })
    }
}

pub(crate) use crate::agg::exec::topn::plan_cost::*;
