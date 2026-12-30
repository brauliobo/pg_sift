#[cfg(feature = "host-pg")]
pub mod dimension_groups;
#[cfg(feature = "host-pg")]
pub mod subplan_2hop;
use crate::guard;
use crate::plan::abi::scope::{CScopeDimGroup, CScopeDimRel, CScopePlan};
use crate::plan::consts::{
    F_JSONB_EXISTS, F_JSONB_PATH_EXISTS, F_JSONB_PATH_EXISTS_OPR,
    INTEGER_BTREE_FAM_OID_WORD as INTEGER_BTREE_FAM_OID, OID_BOOL, OID_INT2, OID_INT4, OID_INT8,
    OID_TEXT, OID_VARCHAR, SIFT_SLDIM_DICT_BYTE as SIFT_SLDIM_DICT,
    SIFT_SLDIM_INT_BYTE as SIFT_SLDIM_INT,
};
use crate::plan::scope::dim_map::{sift_agg_scope_add_dim_group, sift_agg_scope_find_layout_dim};
use crate::plan::scope::matching::pairs::plain_table;
use crate::plan::scope::periods::{is_int_type, period_rel_rows};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::{exec, nodes};
use crate::plan::scope::pg_leaf::{
    PG_LOCK_NO_LOCK, bms_add, bms_count, bms_free, bms_intersect, bms_is_member,
    bms_singleton_member, collect_rtis, copy_obj, cstr_to_pg, expr_eq, expr_type_mod_coll,
    extract_plain_var_op2, lappend, list_len, list_make1, list_member, list_member_oid, list_nth,
    list_nth_int, pg_alloc_typed, rel_at, rte_fetch, scope_pg_call, strip_relabel, tag,
    text_datum_to_string, u2p,
};
use crate::plan::scope::plan_path::index_col;
use core::ffi::{c_char, c_int, c_void};
use core::{mem, ptr};
use sift_host::SiftError;
use sift_scope_plan::dim::{arr_flag_path_matches, dim_rel_budget_ok};
use sift_scope_plan::join_graph::{
    RelLeftJoin, RtiSpan, SpecialJoinDesc, classify_rel_left_join, facts_joininfo_ok,
};
use sift_scope_plan::plan_core::measure_json_retry_cast;
const SIFT_SLDIM_KEY_EXISTS: u8 = 2;
const SIFT_SLDIM_ARR_FLAGS: u8 = 3;
pub fn pack_special_joins(
    join_info_list: u64,
) -> Result<(Vec<u32>, Vec<SpecialJoinDesc>), SiftError> {
    unsafe {
        let n = list_len(join_info_list)?;
        let mut pool = Vec::new();
        let mut sjs = Vec::with_capacity(n.max(0) as usize);
        if n <= 0 {
            return Ok((pool, sjs));
        }
        let mut c_pool = CScopeRtiPool {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        let r = tail::pack_scope_joins(
            (&raw mut c_pool).cast(),
            join_info_list as usize as *mut sift_abi::PgNode,
        )?;
        let nsjs = r.1 as usize;
        let raw_sjs = u2p::<CRsSpecialJoin>(r.0);
        if c_pool.len > 0 && !c_pool.data.is_null() {
            pool.extend_from_slice(guard::opt_slice(c_pool.data, c_pool.len.max(0) as usize));
        }
        if nsjs > 0 && !raw_sjs.is_null() {
            let sl = guard::opt_slice(raw_sjs, nsjs);
            for s in sl {
                sjs.push(SpecialJoinDesc {
                    jointype: s.jointype,
                    ojrelid: s.ojrelid,
                    min_lh: RtiSpan {
                        off: s.min_lh.off,
                        len: s.min_lh.len,
                    },
                    syn_lh: RtiSpan {
                        off: s.syn_lh.off,
                        len: s.syn_lh.len,
                    },
                    min_rh: RtiSpan {
                        off: s.min_rh.off,
                        len: s.min_rh.len,
                    },
                    syn_rh: RtiSpan {
                        off: s.syn_rh.off,
                        len: s.syn_rh.len,
                    },
                });
            }
        }
        Ok((pool, sjs))
    }
}
#[repr(C)]
struct CScopeRtiPool {
    data: *mut u32,
    len: c_int,
    cap: c_int,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct CRsRtiSpan {
    off: u32,
    len: u32,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct CRsSpecialJoin {
    jointype: c_int,
    ojrelid: u32,
    min_lh: CRsRtiSpan,
    syn_lh: CRsRtiSpan,
    min_rh: CRsRtiSpan,
    syn_rh: CRsRtiSpan,
}
pub fn dim_fk_col(p: *const CScopePlan, k: i32) -> Result<i32, SiftError> {
    let (fact_id, fk_att) = unsafe {
        let pl = &*p;
        (
            scope_pg::relation_base(pl.fact.cast())?.0,
            (*pl.dim_rels.add(k as usize)).fk_att,
        )
    };
    let fv = cat::make_var(fact_id, 0, 0, 0, fk_att as u64)?;
    index_col(p, fv)
}
pub fn add_dim_str(p: *mut CScopePlan, s: &str) -> Result<i32, SiftError> {
    unsafe {
        let pl = &mut *p;
        let n = list_len((pl.spec.dim_strs) as usize as u64)?;
        for idx in 0..n {
            let item = list_nth((pl.spec.dim_strs) as usize as u64, idx)?;
            let sp = nodes::string_value(item)?;
            let existing = guard::cstr_or_empty(sp.cast::<c_char>());
            if existing == s {
                return Ok(idx);
            }
        }
        let cs = cstr_to_pg(s)?;
        let st = cat::make_string(cs.cast())?;
        pl.spec.dim_strs = u2p(lappend((pl.spec.dim_strs) as usize as u64, st)?);
        Ok(n)
    }
}
fn const_int_or_bool(c_node: u64) -> Result<Option<i64>, SiftError> {
    let kc = scope_pg::constant(c_node, 0)?;
    if kc[0] != 0 {
        return Ok(None);
    }
    let val = match kc[1] as u32 {
        OID_BOOL => i64::from((kc[2] & 0xFF) != 0),
        OID_INT2 => i64::from(kc[2] as i16),
        OID_INT4 => i64::from(kc[2] as i32),
        OID_INT8 => kc[2] as i64,
        _ => return Ok(None),
    };
    Ok(Some(val))
}
pub fn scalar_dim(
    p: *const CScopePlan,
    n: *const sift_abi::PgNode,
    kind_out: *mut u8,
) -> Result<i32, SiftError> {
    unsafe {
        let (t, bare) = strip_relabel((n.cast_mut()) as usize as u64)?;
        if t == 1 {
            let col = index_col(p, u2p(bare))?;
            if col < 1 {
                return Ok(-1);
            }
            let vt = scope_pg::variable(bare, 1)?[0] as u32;
            let k = if is_int_type(vt) || vt == OID_BOOL {
                SIFT_SLDIM_INT
            } else if vt == OID_TEXT || vt == OID_VARCHAR {
                SIFT_SLDIM_DICT
            } else {
                return Ok(-1);
            };
            let d = sift_agg_scope_find_layout_dim(p, col, 0, k);
            if d >= 0 && !kind_out.is_null() {
                *kind_out = k;
            }
            return Ok(d);
        }
        let jr = tail::json_measure_leaf(p.cast_mut().cast(), bare, 0, 0, 0)?;
        if jr.0 == 0 || (jr.2 as u32) != OID_TEXT {
            return Ok(-1);
        }
        let attno = jr.1 as u32 as i32;
        let jleaf = (jr.1 >> 32) as u32 as i32;
        let d = sift_agg_scope_find_layout_dim(p, attno, jleaf, SIFT_SLDIM_DICT);
        if d >= 0 && !kind_out.is_null() {
            *kind_out = SIFT_SLDIM_DICT;
        }
        Ok(d)
    }
}
pub unsafe extern "C" fn sift_agg_scope_scalar_dim(
    p: *const CScopePlan,
    n: *const c_void,
    kind_out: *mut u8,
) -> c_int {
    unsafe { scope_pg_call(-1, || scalar_dim(p, n.cast(), kind_out)) }
}
fn match_arr_flag_call(p: *const CScopePlan, n: u64) -> Result<Option<(i32, i32)>, SiftError> {
    unsafe {
        let t = tag(n)?;
        let (fid, args) = if t == 4 {
            let fe = nodes::func_expr_fields(n)?;
            (fe.1 as u32, fe.0)
        } else if t == 3 {
            let op = nodes::op_expr_fields(n)?;
            (nodes::operator_info(op.1)? as u32, op.0)
        } else {
            return Ok(None);
        };
        let nargs = list_len(args)?;
        let mut vars_node = 0u64;
        if fid == F_JSONB_PATH_EXISTS {
            if nargs != 2 && nargs != 4 {
                return Ok(None);
            }
            if nargs == 4 {
                let (st, silent) = strip_relabel(list_nth(args, 3)?)?;
                if st != 2 {
                    return Ok(None);
                }
                let sc = scope_pg::constant(silent, 0)?;
                if sc[0] != 0 || (sc[2] & 0xFF) != 0 {
                    return Ok(None);
                }
                vars_node = list_nth(args, 2)?;
            }
        } else if fid != F_JSONB_PATH_EXISTS_OPR || nargs != 2 {
            return Ok(None);
        }
        let (dt, doc) = strip_relabel(list_nth(args, 0)?)?;
        let (pt, path_arg) = strip_relabel(list_nth(args, 1)?)?;
        if dt != 1 || pt != 2 {
            return Ok(None);
        }
        let pc = scope_pg::constant(path_arg, 0)?;
        if pc[0] != 0 {
            return Ok(None);
        }
        let col = index_col(p, u2p(doc))?;
        if col < 1 {
            return Ok(None);
        }
        let jr = tail::lax_jsonpath_filter(pc[2], vars_node)?;
        if jr.0 == 0 {
            return Ok(None);
        }
        let arr_key = if jr.1 != 0 {
            Some(guard::cstr_or_empty(u2p::<c_char>(jr.1)))
        } else {
            None
        };
        let fld = guard::cstr_or_empty(u2p::<c_char>(jr.2));
        let lit = guard::cstr_or_empty(u2p::<c_char>(jr.3));
        let pl = &*p;
        let o_fl = exec::host_operation(
            exec::HostOperation::Store,
            pl.ops.cast_mut().cast(),
            100,
            [],
        )?[0];
        if (o_fl & 1024) == 0 {
            return Ok(None);
        }
        let ncols = tail::schema_col(p.cast_mut().cast(), 0, 0)?[0] as i32;
        if ncols <= 0 {
            return Ok(None);
        }
        for d in 0..pl.layout.ndims.max(0) as usize {
            let ld = &pl.layout.dims[d];
            if ld.kind != SIFT_SLDIM_ARR_FLAGS || ld.col != col || ld.path < 1 {
                continue;
            }
            let cd = tail::schema_col(p.cast_mut().cast(), 0, (ld.path - 1) as u64)?;
            let parent_idx = cd[3] as i64 as i32;
            if parent_idx < 0 || cd[2] == 0 {
                continue;
            }
            let pcd = tail::schema_col(p.cast_mut().cast(), 0, parent_idx as u64)?;
            let ppath = (pcd[2] != 0).then(|| guard::cstr_or_empty(u2p::<c_char>(pcd[2])));
            let cpath = guard::cstr_or_empty(u2p::<c_char>(cd[2]));
            if !arr_flag_path_matches(ppath, cpath, arr_key, fld) {
                continue;
            }
            for b in 0..ld.nflags as usize {
                let fstr = guard::cstr_or_empty(ld.flags[b].as_ptr());
                if fstr == lit {
                    return Ok(Some((d as i32, b as i32)));
                }
            }
        }
        Ok(None)
    }
}
pub fn dim_match_arr_filter(
    p: *const CScopePlan,
    filter: *const sift_abi::PgNode,
    dim_out: &mut i32,
    bit_out: &mut i32,
    neg_out: &mut bool,
) -> Result<bool, SiftError> {
    let mut inner = (filter.cast_mut()) as usize as u64;
    *neg_out = false;
    if tag(inner)? == 7 {
        let be = nodes::boolexpr_args_fields(inner)?;
        if be.1 == 2 && list_len(be.0)? == 1 {
            *neg_out = true;
            inner = list_nth(be.0, 0)?;
        }
    }
    if let Some((d, b)) = match_arr_flag_call(p, inner)? {
        *dim_out = d;
        *bit_out = b;
        return Ok(true);
    }
    Ok(false)
}
fn match_key_exists_dim(p: *const CScopePlan, n: u64) -> Result<Option<i32>, SiftError> {
    unsafe {
        if tag(n)? != 3 {
            return Ok(None);
        }
        let op = nodes::op_expr_fields(n)?;
        let pl = &*p;
        let o_fl = exec::host_operation(
            exec::HostOperation::Store,
            pl.ops.cast_mut().cast(),
            100,
            [],
        )?[0];
        if nodes::operator_info(op.1)? as u32 != F_JSONB_EXISTS
            || list_len(op.0)? != 2
            || (o_fl & 4096) == 0
        {
            return Ok(None);
        }
        let (dt, doc) = strip_relabel(list_nth(op.0, 0)?)?;
        let (kt, key) = strip_relabel(list_nth(op.0, 1)?)?;
        if dt != 1 || kt != 2 {
            return Ok(None);
        }
        let kc = scope_pg::constant(key, 0)?;
        if kc[0] != 0 || kc[1] as u32 != OID_TEXT {
            return Ok(None);
        }
        let col = index_col(p, u2p(doc))?;
        if col < 1 {
            return Ok(None);
        }
        let ks = text_datum_to_string(kc[2])?;
        let cks = cstr_to_pg(&ks)?;
        let kl = list_make1(cat::make_string(cks.cast())?)?;
        let leaf = exec::host_operation(
            exec::HostOperation::Scope,
            pl.ops.cast_mut().cast(),
            13,
            [
                u64::from(pl.spec.relid),
                u64::from(pl.spec.is_table),
                col as u64,
                kl,
            ],
        )?[0] as i64 as i32;
        let d = if leaf >= 0 {
            sift_agg_scope_find_layout_dim(p, col, leaf + 1, SIFT_SLDIM_KEY_EXISTS)
        } else {
            -1
        };
        Ok(if d >= 0 { Some(d) } else { None })
    }
}
#[derive(Debug)]
pub struct DimPredOut {
    pub kind: u8,
    pub dim: i32,
    pub neg: bool,
    pub ival: i64,
    pub bit: i32,
    pub sval: *const c_char,
}
fn bool_var_dim_pred(
    p: *const CScopePlan,
    var_node: u64,
    neg: bool,
) -> Result<Option<DimPredOut>, SiftError> {
    let col = index_col(p, u2p(var_node))?;
    let dim = if col > 0 {
        unsafe { sift_agg_scope_find_layout_dim(p, col, 0, SIFT_SLDIM_INT) }
    } else {
        -1
    };
    Ok((dim >= 0).then_some(DimPredOut {
        kind: 1,
        dim,
        neg,
        ival: 0,
        bit: -1,
        sval: ptr::null(),
    }))
}
pub fn dim_extract_pred(
    p: *const CScopePlan,
    clause_raw: *const sift_abi::PgNode,
    allow_arr: bool,
) -> Result<Option<DimPredOut>, SiftError> {
    let cl = if allow_arr {
        (clause_raw.cast_mut()) as usize as u64
    } else {
        strip_relabel((clause_raw.cast_mut()) as usize as u64)?.1
    };
    if cl == 0 {
        return Ok(None);
    }
    let mut dk = 0u8;
    let t = tag(cl)?;
    if t == 6 {
        let nt = nodes::nulltest_arg_fields(cl)?;
        if nt.2 != 0 {
            return Ok(None);
        }
        let dim = scalar_dim(p, u2p(nt.0), &mut dk)?;
        if dim < 0 {
            return Ok(None);
        }
        return Ok(Some(DimPredOut {
            kind: 0,
            dim,
            neg: nt.1 != 0,
            ival: 0,
            bit: -1,
            sval: ptr::null(),
        }));
    }
    if t == 1 && scope_pg::variable(cl, 1)?[0] as u32 == OID_BOOL {
        return bool_var_dim_pred(p, cl, false);
    }
    if t == 7 {
        let be = nodes::boolexpr_args_fields(cl)?;
        if be.1 == 2 && list_len(be.0)? == 1 {
            let (at, arg) = strip_relabel(list_nth(be.0, 0)?)?;
            if at == 1 && scope_pg::variable(arg, 1)?[0] as u32 == OID_BOOL {
                return bool_var_dim_pred(p, arg, true);
            }
            if let Some(dim) = match_key_exists_dim(p, arg)? {
                return Ok(Some(DimPredOut {
                    kind: 2,
                    dim,
                    neg: true,
                    ival: 0,
                    bit: -1,
                    sval: ptr::null(),
                }));
            }
            if allow_arr && let Some((dim, bit)) = match_arr_flag_call(p, arg)? {
                return Ok(Some(DimPredOut {
                    kind: 3,
                    dim,
                    neg: true,
                    ival: 0,
                    bit,
                    sval: ptr::null(),
                }));
            }
            return Ok(None);
        }
    }
    if let Some(dim) = match_key_exists_dim(p, cl)? {
        return Ok(Some(DimPredOut {
            kind: 2,
            dim,
            neg: false,
            ival: 0,
            bit: -1,
            sval: ptr::null(),
        }));
    }
    if allow_arr
        && (t == 4 || t == 3)
        && let Some((dim, bit)) = match_arr_flag_call(p, cl)?
    {
        return Ok(Some(DimPredOut {
            kind: 3,
            dim,
            neg: false,
            ival: 0,
            bit,
            sval: ptr::null(),
        }));
    }
    if t == 3 {
        let op = nodes::op_expr_fields(cl)?;
        if list_len(op.0)? == 2 {
            let (mut lt, mut l) = strip_relabel(list_nth(op.0, 0)?)?;
            let (mut rt, mut r) = strip_relabel(list_nth(op.0, 1)?)?;
            let lhs_ty = expr_type_mod_coll(if lt == 2 { r } else { l })?.0;
            let st = nodes::default_operator_strategy(op.1, u64::from(lhs_ty))? as i32;
            if st != 3 && st != 6 {
                return Ok(None);
            }
            if lt == 2 && rt != 2 {
                mem::swap(&mut l, &mut r);
                mem::swap(&mut lt, &mut rt);
            }
            if rt != 2 || scope_pg::constant(r, 0)?[0] != 0 {
                return Ok(None);
            }
            let dim = scalar_dim(p, u2p(l), &mut dk)?;
            if dim < 0 {
                return Ok(None);
            }
            let neg = st == 6;
            if dk == SIFT_SLDIM_INT {
                let Some(iv) = const_int_or_bool(r)? else {
                    return Ok(None);
                };
                return Ok(Some(DimPredOut {
                    kind: 4,
                    dim,
                    neg,
                    ival: iv,
                    bit: -1,
                    sval: ptr::null(),
                }));
            }
            if dk == SIFT_SLDIM_DICT {
                let rc = scope_pg::constant(r, 0)?;
                let incoll = (op.3 >> 32) as u32;
                if rc[1] as u32 != OID_TEXT
                    || (incoll != 0 && nodes::deterministic(u64::from(incoll))? == 0)
                {
                    return Ok(None);
                }
                let s_ptr = tail::text_cstring(rc[2])?;
                return Ok(Some(DimPredOut {
                    kind: 5,
                    dim,
                    neg,
                    ival: 0,
                    bit: -1,
                    sval: s_ptr.cast(),
                }));
            }
        }
    }
    Ok(None)
}
pub fn dim_build_join_path(p: *mut CScopePlan, k: i32) -> Result<*mut sift_abi::PgNode, SiftError> {
    let pl = unsafe { &*p };
    let view = crate::plan::views::ScopePlanView::new(pl);
    let dr_s = &view.dim_rels()[k as usize];
    let dj = &view.dim_joins()[k as usize];
    let (root, dr, pk_att, pk_type, out_exprs, flt_exprs) = (
        pl.root,
        dr_s.rel,
        dr_s.pk_att,
        dr_s.pk_type,
        (dj.out_exprs) as usize as u64,
        (dj.filter_exprs) as usize as u64,
    );
    let dr_id = scope_pg::relation_base(dr.cast())?.0;
    let v = cat::make_var(dr_id, u64::from(pk_type), u64::MAX, 0, pk_att as u64)?;
    let pt = cat::empty_target()?;
    let _ = cat::add_column(pt, v)?;
    for item in crate::plan::scope::pg_leaf::list_ptrs(out_exprs) {
        let e = rewrite_lookup_subplans(root.cast(), strip_nullingrels(item)? as usize as *mut sift_abi::PgNode)?;
        let _ = cat::add_column(pt, e)?;
    }
    for item in crate::plan::scope::pg_leaf::list_ptrs(flt_exprs) {
        let e = strip_nullingrels(item)? as usize as *mut sift_abi::PgNode;
        let _ = cat::add_column(pt, e)?;
    }
    let _ = cat::cost_target(root.cast(), pt)?;
    let ch = scope_pg::relation_shape(dr.cast())?.3;
    Ok(cat::project_path(root.cast(), dr.cast(), ch, pt)?)
}
pub fn scope_ec_equality(ec: u64, typid: u32) -> Result<bool, SiftError> {
    let opf = tail::type_operators(u64::from(typid), 0x200)?.0 as u32;
    let e0 = scope_pg::equivalence(ec, 0)?;
    let e1 = scope_pg::equivalence(ec, 1)?;
    let coll = e0[3] as u32;
    Ok((e0[0] & 1) == 0
        && opf != 0
        && list_member_oid(e1[0], opf)?
        && (coll == 0 || nodes::deterministic(u64::from(coll))? != 0))
}
fn find_unique_1col_index(
    drel: *mut sift_abi::PgNode,
    pk_att: i16,
    mut opf_ok: impl FnMut(u32) -> Result<bool, SiftError>,
) -> Result<u32, SiftError> {
    let ixs = scope_pg::relation_size(drel)?[2];
    for item in crate::plan::scope::pg_leaf::list_ptrs(ixs) {
        let ix = item as usize as *mut sift_abi::PgNode;
        let info = nodes::indexoptinfo_indexoid_fields(ix)?;
        let fl = info.2;
        if (fl & 7) == 3 && info.3 == 0 && ((fl >> 8) & 0xFFFF) == 1 {
            let k0 = nodes::indexoptinfo_indexkeys_fields(ix, 0)?;
            if k0.0 as i16 == pk_att && opf_ok(k0.1 as u32)? {
                return Ok(info.0 as u32);
            }
        }
    }
    Ok(0)
}
pub fn scope_unique_col_oid(
    drel: *mut sift_abi::PgNode,
    pk_att: i16,
    ec: u64,
) -> Result<u32, SiftError> {
    let ec_opfs = scope_pg::equivalence(ec, 1)?[0];
    find_unique_1col_index(drel, pk_att, |opf| list_member_oid(ec_opfs, opf))
}
pub fn add_dim_rel(
    p: *mut CScopePlan,
    drel: *mut sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgGroupPathExtra,
    dim_relids: &mut *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    unsafe {
        if drel.is_null() {
            return Ok(false);
        }
        let pl = &mut *p;
        let root = pl.root.cast::<c_void>();
        let dr = drel;
        let d0 = scope_pg::relation_base(dr)?;
        let d3 = scope_pg::relation_shape(dr)?;
        let mut is_union_all = false;
        if (d3.0 & 1) == 0
            || d0.2 != 0
            || d3.3 == 0
            || !dim_rel_source_ok(root.cast(), dr, &mut is_union_all)?
            || nodes::rel_security_ok(root.cast(), dr)? == 0
            || !dim_rel_budget_ok(
                f64::from_bits(scope_pg::relation_size(dr)?[0]),
                f64::from_bits(scope_pg::relation_size(pl.pairs.cast())?[0]),
                f64::from_bits(scope_pg::relation_size(pl.fact.cast())?[0]),
            )
        {
            return Ok(false);
        }
        for item in crate::plan::scope::pg_leaf::list_ptrs(d0.1) {
            let cl = nodes::restrict_info_fields(item)?.0;
            if nodes::node_alone(cl)? == 0 || nodes::planned_dim_may_raise(root.cast(), cl)? != 0 {
                return Ok(false);
            }
        }
        let (mut is_left, mut pk_att, mut fk_att, mut pk_type, mut pk_index) =
            (false, 0i16, 0i16, 0u32, 0u32);
        let mut used_out = false;
        if !dim_join_edge(
            root.cast(),
            pl.fact.cast(),
            dr,
            &mut is_left,
            &mut pk_att,
            &mut fk_att,
            &mut pk_type,
            &mut pk_index,
            !is_union_all,
            false,
        )? || !check_dim_output_usage(
            root.cast(),
            d0.0 as u32,
            out,
            extra.cast(),
            pk_att,
            &mut used_out,
        )? {
            return Ok(false);
        }
        {
            let slot = pl.ndim_rels as usize;
            *pl.dim_rels.add(slot) = CScopeDimRel {
                rel: drel.cast(),
                pk_att,
                fk_att,
                pk_type,
                pk_index: 0,
                left: is_left,
                check_dup: is_union_all,
            };
            pl.ndim_rels += 1;
            *dim_relids = u2p(bms_add((*dim_relids) as usize as u64, d0.0 as i32)?);
        }
        Ok(true)
    }
}
pub fn dim_compose_setup(
    root: *mut sift_abi::HostPlannerInfo,
    in_rel: *mut sift_abi::PgNode,
    period_rel_out: &mut *mut sift_abi::PgNode,
    rtis_out: &mut *mut c_int,
    nr_out: &mut c_int,
) -> Result<bool, SiftError> {
    let rels = bms_intersect(
        scope_pg::relation_shape(in_rel)?.1,
        scope_pg::planner_query(root.cast())?.1,
    )?;
    let nrels = bms_count(rels)?;
    let jlen = scope_pg::join_summary(root.cast())?[0] as i32;
    if nrels < 3 || jlen >= nrels {
        return Ok(false);
    }
    let mut period_rel: *mut sift_abi::PgNode = ptr::null_mut();
    let mut v = Vec::new();
    for r in crate::plan::scope::pg_leaf::bms_members(rels) {
        let rel = rel_at(root.cast(), r)?;
        if !rel.is_null() && period_rel_rows(root, rel)? != 0 {
            if !period_rel.is_null() {
                return Ok(false);
            }
            period_rel = rel;
        } else {
            v.push(r);
        }
    }
    if v.len() < 3 {
        return Ok(false);
    }
    let arr = pg_alloc_typed::<c_int>(v.len(), false)?;
    unsafe {
        guard::opt_slice_mut(arr, v.len()).copy_from_slice(&v);
        *period_rel_out = period_rel;
        *rtis_out = arr;
        *nr_out = v.len() as i32;
    }
    Ok(true)
}
pub use crate::plan::scope::dim_compose::dimension_groups::*;
pub use crate::plan::scope::dim_compose::subplan_2hop::*;
pub fn scope_unique_col(
    drel: *mut sift_abi::PgNode,
    pk_att: i16,
    ec: u64,
) -> Result<bool, SiftError> {
    Ok(scope_unique_col_oid(drel, pk_att, ec)? != 0)
}
pub fn scope_unique_op_index(
    drel: *mut sift_abi::PgNode,
    pk_att: i16,
    opno: u32,
) -> Result<u32, SiftError> {
    find_unique_1col_index(drel, pk_att, |opf| {
        Ok(nodes::operator_strategy(u64::from(opno), u64::from(opf))? == 3)
    })
}
