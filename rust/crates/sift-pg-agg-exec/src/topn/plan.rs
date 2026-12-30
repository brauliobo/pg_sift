use crate::abi::par::{
    PG_CMD_SELECT, PG_COERCE_EXPLICIT_CALL, PG_F_INT8_INT2, PG_F_INT8_INT4,
    PG_F_JSONB_OBJECT_FIELD, PG_F_JSONB_OBJECT_FIELD_TEXT, PG_FIRST_NORMAL_OID, PG_LIMIT_COUNT,
    PG_LIMIT_WITH_TIES, PG_PARAM_EXTERN, PWT_TAG_COERCEVIAIO, PWT_TAG_CONST, PWT_TAG_CUSTOMPATH,
    PWT_TAG_FUNCEXPR, PWT_TAG_GATHERMERGEPATH, PWT_TAG_OPEXPR, PWT_TAG_PARAM,
    PWT_TAG_PROJECTIONPATH, PWT_TAG_RELABEL, PWT_TAG_SORTPATH, PWT_TAG_VAR, SIFT_AGG_PARAM_ROWS,
    SIFT_TOURN_MAX_KEYS,
};
use crate::abi::pg_leaves::opaque;
use crate::abi::pg_leaves::{
    ExplainPropertyBool, ExplainPropertyInteger, ExplainPropertyList, ExplainPropertyText,
    agg_enabled, alloc_null_safe_cstr, c_try, contain_volatile_functions, copyObjectImpl,
    cstr_from_ptr, exprCollation, exprType, fast_string, fast_window_tag,
    get_equality_op_for_ordering_op, get_opcode, get_sortgroupclause_expr,
    get_sortgroupref_clause_noerr, lappend, list_copy_head, list_len, list_nth_ptr, makeString,
    mcxt_cur, node_fields, node_tag, plan_param, pwt_pg_entry, sift_path_disabled, sift_plan_init,
    sift_strip_relabel, u64_p,
};
use crate::abi::win_topn::{CSiftAggTopNSpec, CSiftTournKey};
use crate::consts::{INT2OID, INT4OID, INT8OID, TEXTOID, VARCHAROID};
use crate::host::sift_agg_input_attno;
use crate::host::{
    agg_planned_expr_may_raise, agg_planned_rinfos_may_raise, sift_agg_deparse_planning,
    sift_agg_input_add_text, sift_agg_input_add_var, sift_agg_rel_sorted_by, sift_agg_scan_tlist,
    sift_agg_var_nonnull, sift_agg_vexpr_quals, sift_store_ops_for_oid,
};
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::shared::ile_keys_src::CSiftAggRelSource;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::vexpr::host::sift_agg_col_order_ok;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::JSONBOID;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
unsafe fn sort_key_text(
    root: *mut sift_abi::HostPlannerInfo,
    e: *mut c_void,
) -> Result<String, SiftError> {
    let mut_e = unsafe { c_try(|| sift_plan_init(e.cast(), root))? };
    let p = unsafe { c_try(|| sift_agg_deparse_planning(root, mut_e.cast(), false))? };
    Ok(cstr_from_ptr(p).to_owned())
}
pub unsafe extern "C" fn sift_agg_topn_desc(
    root: *mut sift_abi::HostPlannerInfo,
    nkeys: c_int,
) -> *mut sift_abi::PgList {
    unsafe {
        pwt_pg_entry(|| {
            let rtf = node_fields(19, root.cast())?;
            let qf = node_fields(20, u64_p(rtf[0]))?;
            let head = c_try(|| list_copy_head(u64_p(qf[3]), nkeys))?;
            let tlist: *mut c_void = u64_p(qf[2]);
            let mut keys: *mut sift_abi::PgList = ptr::null_mut();
            let nh = list_len(head);
            for i in 0..nh {
                let sgc = list_nth_ptr(head, i);
                let sf = node_fields(12, sgc)?;
                let mut desc = false;
                let _ = c_try(|| get_equality_op_for_ordering_op(sf[0] as u32, &raw mut desc))?;
                let nf = sf[1] != 0;
                let expr = c_try(|| get_sortgroupclause_expr(sgc.cast(), tlist.cast()))?;
                let txt = sort_key_text(root, expr.cast())?;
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
                keys = c_try(|| lappend(keys, sn.cast()))?;
            }
            Ok(keys)
        })
    }
}
pub unsafe extern "C" fn sift_agg_topn_bound(limit: *const c_void, offset: *const c_void) -> i64 {
    pwt_pg_entry(|| {
        if limit.is_null() || node_tag(limit.cast()) != PWT_TAG_CONST {
            return Ok(-1);
        }
        let lf = node_fields(1, limit.cast())?;
        if lf[1] != 0 {
            return Ok(-1);
        }
        let ov = if offset.is_null() {
            0i64
        } else if node_tag(offset.cast()) == PWT_TAG_CONST {
            let of = node_fields(1, offset.cast())?;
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
pub unsafe extern "C" fn sift_agg_topn_explain(
    es: *mut sift_abi::PgExplainState,
    keys: *const sift_abi::PgList,
    bound: i64,
    prefix: bool,
    ties: bool,
) {
    unsafe {
        pwt_pg_entry(|| {
            let mut labels: *mut c_void = ptr::null_mut();
            let nk = list_len(keys);
            for i in 0..nk {
                let k = list_nth_ptr(keys, i);
                let s: *mut c_void = u64_p(fast_string(opaque(k)));
                labels = c_try(|| lappend(labels.cast(), s))?.cast();
            }
            let prop = if prefix {
                c"Presorted Key".as_ptr()
            } else {
                c"Sort Key".as_ptr()
            };
            c_try(|| {
                ExplainPropertyList(prop, labels.cast(), es);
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
pub unsafe fn sift_agg_topn_tournament_keys_ok(spec: *const CSiftAggTopNSpec) -> bool {
    unsafe {
        if (*spec).is_table {
            let ops = sift_store_ops_for_oid((*spec).indexoid, true)
                .cast::<crate::abi::win_topn::CSiftStoreOps>();
            if ops.is_null() || cstr_from_ptr((*ops).name) != "f2" {
                return false;
            }
        }
        for k in 0..((*spec).nkeys as usize) {
            if !(*spec).keyexpr[k].is_null()
                || !sift_agg_exec::win::plan::topn_int_order_type((*spec).key[k].typid)
            {
                return false;
            }
        }
        true
    }
}
unsafe fn count_param(mut n: *const c_void) -> Result<*const c_void, SiftError> {
    if node_tag(n.cast()) == PWT_TAG_FUNCEXPR {
        let ff = node_fields(4, n.cast())?;
        let fid = ff[0] as u32;
        if fid == PG_F_INT8_INT4 || fid == PG_F_INT8_INT2 {
            n = list_nth_ptr(u64_p(ff[2]), 0).cast_const().cast();
        }
    }
    if node_tag(n.cast()) == PWT_TAG_PARAM && node_fields(2, n.cast())?[0] == PG_PARAM_EXTERN {
        Ok(n)
    } else {
        Ok(ptr::null())
    }
}
unsafe fn count_ok(n: *const c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(true);
    }
    if node_tag(n.cast()) == PWT_TAG_CONST {
        return Ok((node_fields(1, n.cast())?[0] as u32) == INT8OID);
    }
    let prm = unsafe { count_param(n)? };
    if prm.is_null() {
        return Ok(false);
    }
    let pt = node_fields(2, prm.cast())?[2] as u32;
    Ok(pt == INT8OID || pt == INT4OID || pt == INT2OID)
}
pub unsafe fn sift_agg_topn_count_value(
    params: *mut c_void,
    n: *const c_void,
    out: *mut i64,
) -> bool {
    if n.is_null() {
        return false;
    }
    unsafe {
        pwt_pg_entry(|| {
            if node_tag(n.cast()) == PWT_TAG_CONST {
                let cf = node_fields(1, n.cast())?;
                let isnull = cf[1] != 0;
                *out = if isnull { 0 } else { cf[2] as i64 };
                return Ok(!isnull);
            }
            let param = count_param(n)?;
            let pf = node_fields(2, param.cast())?;
            let pid = pf[1];
            let ptype = pf[2] as u32;
            let prm = plan_param(params.cast(), pid as i32)?;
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
pub unsafe fn plan_rows(limit: *const c_void, offset: *const c_void) -> Result<f64, SiftError> {
    let lv = if !limit.is_null() && node_tag(limit.cast()) == PWT_TAG_CONST {
        let lf = node_fields(1, limit.cast())?;
        if lf[1] == 0 {
            (lf[2] as i64) as f64
        } else {
            SIFT_AGG_PARAM_ROWS
        }
    } else {
        SIFT_AGG_PARAM_ROWS
    };
    let ov = if !offset.is_null() && node_tag(offset.cast()) == PWT_TAG_CONST {
        let of = node_fields(1, offset.cast())?;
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
unsafe fn outputs_may_raise(
    root: *mut sift_abi::HostPlannerInfo,
    q: *const c_void,
) -> Result<bool, SiftError> {
    let qf = node_fields(20, q.cast())?;
    let tl: *const c_void = u64_p(qf[2]);
    let sc: *mut c_void = u64_p(qf[3]);
    let n = list_len(tl.cast());
    unsafe {
        for i in 0..n {
            let te = list_nth_ptr(tl.cast(), i);
            let tef = node_fields(8, te)?;
            let sref = tef[2] as u32;
            if c_try(|| get_sortgroupref_clause_noerr(sref, sc.cast()))?.is_null()
                && c_try(|| agg_planned_expr_may_raise(root, u64_p(tef[0])))?
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub unsafe fn shape_ok(
    root: *mut sift_abi::HostPlannerInfo,
    spec: *mut CSiftAggTopNSpec,
) -> Result<bool, SiftError> {
    let rtf = node_fields(19, root.cast())?;
    let q: *const c_void = u64_p(rtf[0]);
    let qf = node_fields(20, q.cast())?;
    let fl = qf[1];
    let sc: *const c_void = u64_p(qf[3]);
    let lc: *mut c_void = u64_p(qf[6]);
    let lo: *mut c_void = u64_p(qf[7]);
    unsafe {
        if !agg_enabled()
            || qf[0] != PG_CMD_SELECT
            || (fl & (1 | 16 | 32 | 2 | 4 | 64 | 128 | 256)) != 0
            || sc.is_null()
            || (list_len(sc.cast()) as usize) > SIFT_TOURN_MAX_KEYS
            || lc.is_null()
            || !count_ok(lc)?
            || !count_ok(lo)?
            || outputs_may_raise(root, q)?
        {
            return Ok(false);
        }
        if node_tag(lc.cast()) == PWT_TAG_CONST {
            let lcf = node_fields(1, lc.cast_const().cast())?;
            if lcf[1] != 0 || (lcf[2] as i64) <= 0 {
                return Ok(false);
            }
        }
        if !lo.is_null() && node_tag(lo.cast()) == PWT_TAG_CONST {
            let lof = node_fields(1, lo.cast_const().cast())?;
            if lof[1] == 0 && (lof[2] as i64) < 0 {
                return Ok(false);
            }
        }
        let lopt = ((fl >> 16) & 0xffff) as u32;
        (*spec).limit = lc.cast();
        (*spec).offset = lo.cast();
        (*spec).with_ties = lopt == PG_LIMIT_WITH_TIES;
        Ok(lopt == PG_LIMIT_COUNT || (*spec).with_ties)
    }
}
#[derive(Debug)]
pub struct TopNPlan {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub rel: *mut c_void,
    pub out: *mut sift_abi::HostRelOptInfo,
    pub src: *const CSiftAggRelSource,
    pub spec: CSiftAggTopNSpec,
    pub inp: CSiftAggInput,
    pub scan_tlist: *mut sift_abi::PgList,
    pub quals: *mut sift_abi::PgList,
    pub lead: *mut c_void,
}
unsafe fn key_col(
    p: &mut TopNPlan,
    v: *const c_void,
    key: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let vf = node_fields(0, v.cast())?;
    let vatt = vf[1] as i64 as i16;
    let vtype = vf[3] as u32;
    unsafe {
        if p.spec.is_table {
            *key = FromZeros::new_zeroed();
            key.attno = i32::from(vatt);
            key.typid = vtype;
            return Ok(sift_agg_exec::win::plan::topn_table_key_type_ok(vtype));
        }
        let slot = if vtype == TEXTOID || vtype == VARCHAROID {
            c_try(|| sift_agg_input_add_text(&raw mut p.inp, v.cast()))?
        } else {
            c_try(|| sift_agg_input_add_var(&raw mut p.inp, v.cast()))?
        };
        if slot < 0 {
            return Ok(false);
        }
        let col = &p.inp.col[slot as usize];
        if !sift_agg_exec::win::plan::topn_index_key_type_ok(col.typid, col.r#type) {
            return Ok(false);
        }
        *key = FromZeros::new_zeroed();
        key.attno = i32::from(col.attno);
        key.typid = col.typid;
        key.scale = i32::from(col.scale);
        Ok(true)
    }
}
unsafe fn json_doc(n: *const c_void, relid: u32) -> Result<bool, SiftError> {
    if node_tag(n.cast()) == PWT_TAG_VAR {
        let vf = node_fields(0, n.cast())?;
        return Ok((vf[0] as u32) == relid
            && vf[2] == 0
            && (vf[1] as i64 as i16) > 0
            && (vf[3] as u32) == JSONBOID);
    }
    unsafe { json_member(n, relid, PG_F_JSONB_OBJECT_FIELD) }
}
unsafe fn json_member(n: *const c_void, relid: u32, fnoid: u32) -> Result<bool, SiftError> {
    unsafe {
        if node_tag(n.cast()) != PWT_TAG_OPEXPR {
            return Ok(false);
        }
        let of = node_fields(3, n.cast())?;
        if c_try(|| get_opcode(of[0] as u32))? != fnoid {
            return Ok(false);
        }
        let args: *const sift_abi::PgList = u64_p(of[1]);
        let a1 = list_nth_ptr(args, 1);
        if node_tag(a1.cast()) != PWT_TAG_CONST || node_fields(1, a1)?[1] != 0 {
            return Ok(false);
        }
        json_doc(list_nth_ptr(args, 0).cast_const().cast(), relid)
    }
}
unsafe fn uncast(n: *const c_void) -> Result<*const c_void, SiftError> {
    unsafe {
        let tag = node_tag(n.cast());
        if tag == PWT_TAG_RELABEL || tag == PWT_TAG_COERCEVIAIO {
            return uncast(u64_p(node_fields(22, n.cast())?[0]));
        }
        if tag != PWT_TAG_FUNCEXPR {
            return Ok(n);
        }
        let ff = node_fields(4, n.cast())?;
        if ff[1] == PG_COERCE_EXPLICIT_CALL || (ff[0] as u32) >= PG_FIRST_NORMAL_OID {
            return Ok(n);
        }
        let args: *const sift_abi::PgList = u64_p(ff[2]);
        let na = list_len(args);
        for i in 1..na {
            if node_tag(list_nth_ptr(args, i).cast()) != PWT_TAG_CONST {
                return Ok(n);
            }
        }
        uncast(list_nth_ptr(args, 0).cast_const().cast())
    }
}
unsafe fn pg_reads_in_order(out: *const sift_abi::HostRelOptInfo) -> Result<bool, SiftError> {
    let plist: *const c_void = u64_p(node_fields(18, out.cast())?[2]);
    let n = list_len(plist.cast());
    for i in 0..n {
        let path = list_nth_ptr(plist.cast(), i);
        let mut cur: *const c_void = path.cast_const().cast();
        while matches!(
            node_tag(cur.cast()),
            PWT_TAG_PROJECTIONPATH | PWT_TAG_GATHERMERGEPATH
        ) {
            cur = u64_p(node_fields(16, cur.cast())?[3]);
        }
        if node_tag(path.cast()) != PWT_TAG_CUSTOMPATH
            && !sift_path_disabled(path.cast_const().cast())
            && node_tag(cur.cast()) != PWT_TAG_SORTPATH
        {
            return Ok(true);
        }
    }
    Ok(false)
}
unsafe fn json_key(p: &mut TopNPlan, sort: *mut c_void, k: usize) -> Result<bool, SiftError> {
    let relid = node_fields(17, p.rel.cast_const().cast())?[0] as u32;
    unsafe {
        let typid = c_try(|| exprType(sort.cast()))?;
        let unc = uncast(sort)?;
        if (!json_member(unc, relid, PG_F_JSONB_OBJECT_FIELD_TEXT)?
            && !json_member(unc, relid, PG_F_JSONB_OBJECT_FIELD)?)
            || typid >= PG_FIRST_NORMAL_OID
            || c_try(|| contain_volatile_functions(sort.cast()))?
            || (c_try(|| agg_planned_expr_may_raise(p.root, sort.cast()))?
                && pg_reads_in_order(p.out)?)
        {
            return Ok(false);
        }
        p.spec.key[k] = FromZeros::new_zeroed();
        p.spec.key[k].typid = typid;
        p.spec.keyexpr[k] = c_try(|| copyObjectImpl(sort.cast()))?.cast();
        Ok(true)
    }
}
pub unsafe fn compile_keys(p: &mut TopNPlan) -> Result<bool, SiftError> {
    let rtf = node_fields(19, p.root.cast())?;
    let qf = node_fields(20, u64_p(rtf[0]))?;
    let sc: *const c_void = u64_p(qf[3]);
    let tl: *mut c_void = u64_p(qf[2]);
    let relid = node_fields(17, p.rel.cast_const().cast())?[0] as u32;
    let n = list_len(sc.cast());
    unsafe {
        for i in 0..n {
            let sgc = list_nth_ptr(sc.cast(), i);
            let sf = node_fields(12, sgc)?;
            let sortop = sf[0] as u32;
            let nf = sf[1] != 0;
            let sort = c_try(|| get_sortgroupclause_expr(sgc.cast(), tl.cast()))?;
            let e = sift_strip_relabel(sort);
            let mut reverse = false;
            if c_try(|| get_equality_op_for_ordering_op(sortop, &raw mut reverse))? == 0 {
                return Ok(false);
            }
            let nk = p.spec.nkeys as usize;
            if node_tag(e) == PWT_TAG_VAR {
                let st = c_try(|| exprType(sort))?;
                let et = c_try(|| exprType(e))?;
                let vno = node_fields(0, e.cast())?[0] as u32;
                let mut kc = CSiftAggCol::default();
                if st != et || vno != relid || !key_col(p, e.cast(), &mut kc)? {
                    return Ok(false);
                }
                p.spec.key[nk] = kc;
            } else if !json_key(p, sort.cast(), nk)? {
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
                if c_try(|| sift_agg_var_nonnull(p.root, p.rel.cast(), p.lead.cast()))? {
                    p.spec.order[0].nulls_first = reverse;
                }
            }
            p.spec.nkeys += 1;
        }
    }
    Ok(true)
}
pub unsafe fn tlist_pos(
    tlist: *const sift_abi::PgList,
    inp: *const CSiftAggInput,
    col: i32,
) -> Result<i32, SiftError> {
    let target = unsafe { sift_agg_input_attno(inp, col) };
    let n = list_len(tlist);
    for i in 0..n {
        let te = list_nth_ptr(tlist, i);
        let e: *const c_void = u64_p(node_fields(8, te)?[0]);
        if (node_fields(0, e.cast())?[1] as i64 as i32) == target {
            return Ok(i);
        }
    }
    Ok(-1)
}
pub unsafe fn compile_outputs(p: &mut TopNPlan) -> Result<bool, SiftError> {
    let of = node_fields(18, p.out.cast())?;
    let rf = node_fields(17, p.rel.cast_const().cast())?;
    let inv_tag = fast_window_tag(0) as i32;
    unsafe {
        p.scan_tlist = c_try(|| sift_agg_scan_tlist(u64_p(of[1]), rf[0] as u32, inv_tag))?.cast();
        let n = list_len(p.scan_tlist);
        for i in 0..n {
            let te = list_nth_ptr(p.scan_tlist, i);
            let e: *const c_void = u64_p(node_fields(8, te)?[0]);
            if (node_fields(0, e.cast())?[1] as i64 as i16) <= 0 {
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
pub unsafe fn compile_quals(p: &mut TopNPlan) -> Result<bool, SiftError> {
    let rf = node_fields(17, p.rel.cast_const().cast())?;
    let relid = rf[0] as u32;
    let bri: *mut sift_abi::PgList = u64_p(rf[7]);
    let n = list_len(bri);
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
pub unsafe fn sift_agg_topn_leading_key_ordered(spec: *const CSiftAggTopNSpec) -> bool {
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
pub use crate::topn::plan_cost::*;
