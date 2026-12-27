use super::native;
use crate::ile::leaf;
use crate::ile::pg::raise_cte_level;
use crate::ile::pg::remap_var;
use crate::plan::host::client::{bitmap, fd_set};
use crate::plan::host::fields::{
    FD_QUERY_DISTINCTCLAUSE, FD_QUERY_GROUPCLAUSE, FD_QUERY_JOINTREE, FD_QUERY_RTABLE,
    FD_QUERY_RTEPERMINFOS, FD_QUERY_SORTCLAUSE, FD_QUERY_TARGETLIST, FD_RANGETBLENTRY_FUNCTIONS,
    FD_RANGETBLENTRY_PERMINFOINDEX, FD_RANGETBLENTRY_SECURITYQUALS,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_agg_exec::shared::fields;

use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, BTLESS_STRATEGY_NUMBER, FIRST_NORMAL_OID};
use sift_agg_vexpr::lateral_keys::key_rels;
use sift_agg_vexpr::lateral_keys::key_ties;
use sift_agg_vexpr::lateral_keys::keys_order;
use sift_agg_vexpr::lateral_keys::keys_query;
use sift_agg_vexpr::lateral_keys::keys_rows;
use sift_agg_vexpr::lateral_keys::outer_cols_match;
use sift_host::SiftError;

use crate::abi::consts::{RTE_RELATION, RTE_SUBQUERY};
use crate::hooks::pg_op;
use crate::plan::bridge::ast::PgAstBridge;

use super::keys_src::{CSiftAggKey, rel_unique_on_impl};
use super::safety::{agg_node_alone, node_may_raise_impl, outer_refs_node_impl};
use crate::ile::pg::MutAction;
use crate::ile::pg::TAG_AGGREF;
use crate::ile::pg::TAG_BOOL_TEST;
use crate::ile::pg::TAG_BOOLEXPR;
use crate::ile::pg::TAG_CASE_EXPR;
use crate::ile::pg::TAG_COALESCE;
use crate::ile::pg::TAG_COERCE_VIA_IO;
use crate::ile::pg::TAG_CONST;
use crate::ile::pg::TAG_FUNCEXPR;
use crate::ile::pg::TAG_INDEX_PATH;
use crate::ile::pg::TAG_JSON_EXPR;
use crate::ile::pg::TAG_NULLTEST;
use crate::ile::pg::TAG_OPEXPR;
use crate::ile::pg::TAG_PARAM;
use crate::ile::pg::TAG_PLACEHOLDER_VAR;
use crate::ile::pg::TAG_QUERY;
use crate::ile::pg::TAG_SCALAR_ARRAY_OP;
use crate::ile::pg::TAG_SUBLINK;
use crate::ile::pg::TAG_SUBPLAN;
use crate::ile::pg::TAG_VAR;
use crate::ile::pg::TAG_WINFUNC;
use crate::ile::pg::copy_object;
use crate::ile::pg::expr_type;
use crate::ile::pg::index_opt_keys;
use crate::ile::pg::list_append;
use crate::ile::pg::list_copy;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::node_tag;
use crate::ile::pg::opexpr_binary;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::tree_mutate;
use crate::ile::pg::u64_ptr;

const LAT_KEYS_TAG_RTE: i32 = 25;
const LAT_KEYS_TAG_ROW_CMP: i32 = 26;
const LAT_KEYS_TAG_MINMAX: i32 = 27;
const LAT_KEYS_TAG_NULLIF: i32 = 29;
const TAG_FIELD_SELECT: i32 = 52;

fn same_col(a: *const c_void, b: *const c_void) -> Result<bool, SiftError> {
    let va = pg_op(10, ptr_u64(a), 0, 0)?;
    let vb = pg_op(10, ptr_u64(b), 0, 0)?;
    Ok((va & 0xffff_ffff) == (vb & 0xffff_ffff))
}

fn walk_outer_cols(
    n: *mut c_void,
    cols: &mut *mut sift_abi::PgList,
    ok: &mut bool,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    match node_tag(n)? {
        TAG_PLACEHOLDER_VAR => {
            *ok = false;
            return Ok(());
        }
        TAG_VAR => {
            let vv = pg_op(10, ptr_u64(n), 0, 0)?;
            let lup = ((vv >> 32) & 0xffff) as u32;
            let att = ((vv >> 16) & 0xffff) as i16;
            if lup > 0 {
                *ok &= lup == 1 && att > 0;
                let mut seen = false;
                for i in 0..list_len((*cols).cast())? {
                    if same_col(list_nth((*cols).cast(), i)?, n)? {
                        seen = true;
                        break;
                    }
                }
                if *ok && !seen {
                    *cols = list_append(*cols, copy_object(n)?)?;
                }
            }
            return Ok(());
        }
        _ => {}
    }
    for ch in crate::hooks::pg_children_iter(ptr_u64(n), 0, 0, false)? {
        walk_outer_cols(u64_ptr(ch), cols, ok)?;
    }
    Ok(())
}

pub fn outer_cols_impl(sub: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut cols = ptr::null_mut();
    let mut ok = true;
    for ch in crate::hooks::pg_children_iter(ptr_u64(sub), 1, 0, false)? {
        walk_outer_cols(u64_ptr(ch), &mut cols, &mut ok)?;
    }
    Ok(if ok { cols.cast() } else { ptr::null_mut() })
}

pub fn outer_cols_match_impl(
    cols: *mut sift_abi::PgList,
    probes: *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    let mut h = PgAstBridge;
    outer_cols_match(&mut h, ptr_u64(cols), ptr_u64(probes))
}

fn mutate_key_cols(
    node: *mut c_void,
    is_query: bool,
    cols: *mut sift_abi::PgList,
    up: u32,
) -> Result<*mut c_void, SiftError> {
    tree_mutate(node, is_query, 0, |n| {
        if node_tag(n)? == TAG_VAR {
            let vv = pg_op(10, ptr_u64(n), 0, 0)?;
            if ((vv >> 32) & 0xffff) as u32 == up {
                for i in 0..list_len(cols.cast())? {
                    if same_col(list_nth(cols.cast(), i)?, n)? {
                        let v = copy_object(n)?;
                        remap_var(v, Some(1), Some((i + 1) as u64), None);
                        return Ok(MutAction::Replace(v));
                    }
                }
            }
        }
        Ok(MutAction::Recurse)
    })
}

pub fn key_cols_query_impl(
    sub: *const c_void,
    cols: *mut sift_abi::PgList,
) -> Result<*mut c_void, SiftError> {
    mutate_key_cols(copy_object(sub)?, true, cols, 1)
}

pub fn lift_outer_cols_impl(sub: *const c_void, map: *const u32) -> Result<*mut c_void, SiftError> {
    let mut ok = true;
    let q = tree_mutate(copy_object(sub)?, true, 0, |n| {
        if node_tag(n)? != TAG_VAR {
            return Ok(MutAction::Recurse);
        }
        let v = copy_object(n)?;
        let vv = pg_op(10, ptr_u64(v), 0, 0)?;
        let vno = (vv & 0xffff) as usize;
        let lup = ((vv >> 32) & 0xffff) as u32;
        if lup == 1 {
            // SAFETY: caller provides `map` covering valid range table indices.
            let mapped = unsafe { *map.add(vno) };
            ok &= mapped != 0;
            remap_var(v, Some(u64::from(mapped)), None, None);
        } else if lup == 2 {
            remap_var(v, None, None, Some(1));
        } else if lup > 2 {
            ok = false;
            remap_var(v, None, None, None);
        } else {
            remap_var(v, None, None, None);
        }
        Ok(MutAction::Replace(v))
    })?;
    Ok(if ok { q } else { ptr::null_mut() })
}

pub fn key_cols_impl(
    n: *mut c_void,
    cols: *mut sift_abi::PgList,
) -> Result<*mut c_void, SiftError> {
    mutate_key_cols(n, false, cols, 0)
}

pub fn subquery_rte_impl(
    sub: *mut c_void,
    name: *const c_char,
    lateral: bool,
) -> Result<*mut c_void, SiftError> {
    let tl = u64_ptr::<c_void>(pg_op(21, ptr_u64(sub), 0, 1)?);
    let mut cols: *mut sift_abi::PgList = ptr::null_mut();
    for i in 0..list_len(tl)? {
        let te = list_nth(tl, i)?;
        if (pg_op(18, ptr_u64(te), 0, 1)? & 1) == 0 {
            let rn = native::make_ptr(7, ptr_u64(te), 2, 0, 0, 0, 0, 0, 0)?;
            let cname = if rn.is_null() {
                c"c".as_ptr() as usize as u64
            } else {
                ptr_u64(rn)
            };
            let s = native::string_ptr(cname as *mut _)?;
            cols = list_append(cols, s)?;
        }
    }
    native::make_ptr(
        8,
        2,
        ptr_u64(sub),
        u64::from(lateral),
        ptr_u64(name),
        ptr_u64(cols),
        0,
        0,
        0,
    )
}

pub fn remap_columns_impl(
    n: *mut c_void,
    map: *const u32,
) -> Result<(*mut c_void, bool), SiftError> {
    if n.is_null() {
        return Ok((ptr::null_mut(), true));
    }
    let mut ok = true;
    let out = tree_mutate(n, false, 0, |cur| {
        match node_tag(cur)? {
            TAG_VAR => {
                let v = copy_object(cur)?;
                let vv = pg_op(10, ptr_u64(v), 0, 0)?;
                let vno = (vv & 0xffff) as usize;
                let lup = ((vv >> 32) & 0xffff) as u32;
                // SAFETY: caller provides `map` covering `vno`.
                let mapped = unsafe { *map.add(vno) };
                ok &= lup == 0 && mapped != 0;
                remap_var(v, Some(u64::from(mapped)), None, None);
                return Ok(MutAction::Replace(v));
            }
            TAG_PARAM => {
                if (pg_op(19, ptr_u64(cur), 0, 0)? & 0xff) as u32 == PARAM_EXTERN {
                    return Ok(MutAction::Replace(copy_object(cur)?));
                }
                ok = false;
                return Ok(MutAction::Replace(cur));
            }
            TAG_SUBPLAN | TAG_PLACEHOLDER_VAR => {
                ok = false;
            }
            _ => {}
        }
        Ok(MutAction::Recurse)
    })?;
    Ok((out, ok))
}

pub fn keys_query_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut c_void,
    quals: *mut sift_abi::PgList,
    cols: *mut sift_abi::PgList,
) -> Result<*mut c_void, SiftError> {
    let mut h = PgAstBridge;
    Ok(u64_ptr(keys_query(
        &mut h,
        ptr_u64(root),
        ptr_u64(rels),
        ptr_u64(quals),
        ptr_u64(cols),
    )?))
}

pub fn keys_order_impl(
    q: *mut c_void,
    cols: *mut sift_abi::PgList,
    keys: *mut sift_abi::PgList,
    probes: *mut sift_abi::PgList,
    scan: *const c_void,
) -> Result<(), SiftError> {
    let mut h = PgAstBridge;
    keys_order(
        &mut h,
        ptr_u64(q),
        ptr_u64(cols),
        ptr_u64(keys),
        ptr_u64(probes),
        ptr_u64(scan),
    )
}

pub fn keys_rows_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut c_void,
    cols: *mut sift_abi::PgList,
) -> Result<f64, SiftError> {
    let mut h = PgAstBridge;
    keys_rows(&mut h, ptr_u64(root), ptr_u64(rels), ptr_u64(cols))
}

pub fn key_rels_impl(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *const c_void,
    at: c_int,
    cols: *mut sift_abi::PgList,
) -> Result<*mut c_void, SiftError> {
    let mut h = PgAstBridge;
    Ok(u64_ptr(key_rels(
        &mut h,
        ptr_u64(root),
        ptr_u64(sh),
        at.max(0) as usize,
        ptr_u64(cols),
    )?))
}

pub fn key_ties_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut h = PgAstBridge;
    Ok(u64_ptr(key_ties(&mut h, ptr_u64(root), ptr_u64(rels))?))
}

pub fn gated_probe_impl(
    probe: *const c_void,
    gates: *mut sift_abi::PgList,
) -> Result<*const c_void, SiftError> {
    let cond = u64_ptr::<c_void>(pg_op(7, ptr_u64(gates), 0, 1)?);
    let res = copy_object(probe)?;
    let ty = pg_op(6, ptr_u64(probe), 0, 0)?;
    let tm = pg_op(6, ptr_u64(probe), 0, 1)?;
    let coll = pg_op(6, ptr_u64(probe), 0, 2)?;
    let def = native::operand_ptr(16, ty, tm, coll, core::ptr::null_mut())?;
    Ok(native::make_ptr(
        8,
        0,
        ptr_u64(cond),
        ptr_u64(res),
        ty,
        coll,
        ptr_u64(def),
        0,
        0,
    )?
    .cast_const())
}

pub fn classify_expr_kind(n: *const c_void) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    Ok(match node_tag(n)? {
        TAG_VAR => 1,
        TAG_CONST => 2,
        TAG_OPEXPR => 3,
        TAG_FUNCEXPR => 4,
        TAG_BOOLEXPR => match pg_op(14, ptr_u64(n), 0, 0)? {
            0 => 5,
            1 => 6,
            _ => 7,
        },
        TAG_NULLTEST => 8,
        TAG_COERCE_VIA_IO => 9,
        TAG_CASE_EXPR => 10,
        TAG_COALESCE => 11,
        LAT_KEYS_TAG_MINMAX => 12,
        LAT_KEYS_TAG_ROW_CMP => 13,
        TAG_JSON_EXPR => 14,
        TAG_AGGREF => 15,
        TAG_FIELD_SELECT => 16,
        LAT_KEYS_TAG_NULLIF => 17,
        TAG_SCALAR_ARRAY_OP => 18,
        TAG_QUERY => 19,
        LAT_KEYS_TAG_RTE => 20,
        TAG_SUBPLAN => 21,
        TAG_PARAM => 22,
        TAG_PLACEHOLDER_VAR => 23,
        TAG_BOOL_TEST => 24,
        TAG_SUBLINK => 25,
        TAG_WINFUNC => 26,
        _ => 0,
    })
}

pub fn filter_dim_keys_unique(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    have: *mut c_void,
    semi_mode: bool,
    is_plain_rel: bool,
) -> Result<bool, SiftError> {
    let rel_relids = native::join_path_raw(0, ptr_u64(rel), 0, 0, 0, 0, 0, 0, 0)?[7];
    let both = native::operand_ptr(10, ptr_u64(have), rel_relids, 0, core::ptr::null_mut())?;
    let rw = native::planner_raw(root as *mut _)?;
    let arr = u64_ptr::<*mut c_void>(rw[4]);
    let arr_sz = rw[5] as i32;
    let mut keys: Vec<CSiftAggKey> = Vec::new();
    let mut h = bitmap(both.cast()).next(-1);
    while h >= 0 {
        if h < arr_sz {
            // SAFETY: `h < simple_rel_array_size`.
            let hr = unsafe { *arr.add(h as usize) };
            if !hr.is_null() {
                let ji = u64_ptr::<c_void>(native::rel_info_raw(hr as *mut _)?[7]);
                for i in 0..list_len(ji)? {
                    let ri = list_nth(ji, i)?;
                    let riw = native::make_raw(13, ptr_u64(ri), 0, 0, 0, 0, 0, 0, 0)?;
                    if !native::bitmap_bool(riw[1], 2, rel_relids)? {
                        continue;
                    }
                    if !native::expression_bool(riw[1], 7, ptr_u64(both))?
                        || node_may_raise_impl(u64_ptr(riw[0]))?
                        || pg_op(8, riw[0], 0, 0)? != 0
                    {
                        return Ok(false);
                    }
                    let kw = native::upper_raw(2, ptr_u64(ri), 0, 0, 0, 0, 0, 0)?;
                    let op = u64_ptr::<c_void>(kw[0]);
                    if op.is_null() || kw[1] != 0 || keys.len() >= 8 {
                        continue;
                    }
                    let args = u64_ptr::<c_void>(pg_op(12, ptr_u64(op), 0, 1)?);
                    let a = list_nth(args, 0)?;
                    let b = list_nth(args, 1)?;
                    let va = native::varnos_ptr(core::ptr::null_mut(), a as *mut _)?;
                    let vb = native::varnos_ptr(core::ptr::null_mut(), b as *mut _)?;
                    let k = if native::expression_bool(ptr_u64(va), 7, rel_relids)?
                        && native::expression_bool(ptr_u64(vb), 7, ptr_u64(have))?
                    {
                        a
                    } else if native::expression_bool(ptr_u64(vb), 7, rel_relids)?
                        && native::expression_bool(ptr_u64(va), 7, ptr_u64(have))?
                    {
                        b
                    } else {
                        ptr::null_mut()
                    };
                    if !k.is_null() {
                        keys.push(CSiftAggKey {
                            expr: k,
                            opno: pg_op(12, ptr_u64(op), 0, 0)? as u32,
                            collid: pg_op(12, ptr_u64(op), 0, 2)? as u32,
                            null_safe: false,
                        });
                    }
                }
            }
        }
        h = bitmap(both.cast()).next(h);
    }
    let ecs = u64_ptr::<c_void>(rw[2]);
    for i in 0..list_len(ecs)? {
        let ec = list_nth(ecs, i)?;
        let ecw = native::equivalence_raw(ec as *mut _)?;
        let ec2 = native::make_raw(10, ptr_u64(ec), 0, 0, 0, 0, 0, 0, 0)?;
        if (ecw[5] & 1) != 0 || (ecw[5] & 2) != 0 || ec2[0] != 0 || ec2[2] == 0 || (ecw[5] & 4) == 0
        {
            continue;
        }
        let mems = u64_ptr::<c_void>(ecw[3]);
        let mut probe: *const c_void = ptr::null();
        let mut kexpr: *const c_void = ptr::null();
        for m in 0..list_len(mems)? {
            let emw = native::member_raw((ptr_u64(list_nth(mems, m)?)) as *mut _)?;
            if emw[0] != 0 {
                continue;
            }
            let vr = native::varnos_ptr(root as *mut _, (emw[1]) as *mut _)?;
            if native::expression_bool(ptr_u64(vr), 8, 0)?
                || node_may_raise_impl(u64_ptr(emw[1]))?
                || pg_op(8, emw[1], 0, 0)? != 0
            {
                continue;
            }
            if native::expression_bool(ptr_u64(vr), 7, rel_relids)? && kexpr.is_null() {
                kexpr = u64_ptr(emw[1]);
            } else if native::expression_bool(ptr_u64(vr), 7, ptr_u64(have))? && probe.is_null() {
                probe = u64_ptr(emw[1]);
            }
        }
        if probe.is_null() || kexpr.is_null() || keys.len() >= 8 {
            continue;
        }
        let opfs = u64_ptr::<c_void>(ec2[1]);
        let pt = expr_type(probe)?;
        let kt = expr_type(kexpr)?;
        let mut eq = 0u32;
        for j in 0..list_len(opfs)? {
            let opf = crate::plan::host::client::list_oid(opfs.cast(), j as i64) as u32;
            if opf < FIRST_NORMAL_OID {
                let m = leaf::family_member(
                    u64::from(opf),
                    u64::from(pt),
                    u64::from(kt),
                    BTEQUAL_STRATEGY_NUMBER as u64,
                )? as u32;
                if m != 0 {
                    eq = m;
                    break;
                }
            }
        }
        if eq != 0 && eq < FIRST_NORMAL_OID {
            keys.push(CSiftAggKey {
                expr: kexpr,
                opno: eq,
                collid: ecw[4] as u32,
                null_safe: false,
            });
        }
    }
    Ok(!keys.is_empty() && (semi_mode || (is_plain_rel && rel_unique_on_impl(rel, &keys)?)))
}

fn keys_rte(
    root: *mut sift_abi::HostPlannerInfo,
    q: *mut c_void,
    rel: *const c_void,
    map: *const u32,
) -> Result<*mut c_void, SiftError> {
    let rti = native::rel_info_raw(rel as *mut _)?[0];
    let rte = copy_object(native::rte_ptr(root as *mut _, rti)?)?;
    let rw = fields::rte(ptr_u64(rte));
    if rw[0] == u64::from(RTE_RELATION) || rw[0] == RTE_FUNCTION {
    } else if rw[0] == RTE_CTE {
        if (rw[2] & 2) != 0 {
            return Ok(ptr::null_mut());
        }
        raise_cte_level(rte, 2);
    } else if rw[0] == u64::from(RTE_SUBQUERY) {
        let sub = u64_ptr::<c_void>(pg_op(22, ptr_u64(rte), 0, 3)?);
        let rfl = pg_op(22, ptr_u64(rte), 0, 1)?;
        let is_lat = ((rfl >> 19) & 1) != 0;
        if sub.is_null() || (rw[2] & 1) != 0 || is_lat {
            return Ok(ptr::null_mut());
        }
        let qfl = fields::query(ptr_u64(sub))[7];
        if (qfl & 2) != 0
            || (qfl & 8) != 0
            || pg_op(8, ptr_u64(sub), 0, 0)? != 0
            || native::operand_bool(1, ptr_u64(sub), 0, 0, core::ptr::null_mut())?
        {
            return Ok(ptr::null_mut());
        }
        native::operand(0, ptr_u64(sub), 2, 1, core::ptr::null_mut())?;
    } else if rw[0] == RTE_VALUES {
        if pg_op(8, rw[5], 0, 0)? != 0
            || native::operand_bool(1, rw[5], 0, 0, core::ptr::null_mut())?
        {
            return Ok(ptr::null_mut());
        }
    } else {
        return Ok(ptr::null_mut());
    }
    if rw[3] != 0 {
        let rparse = fields::planner(ptr_u64(root))[1];
        let rperms = u64_ptr::<c_void>(fields::query(rparse)[2]);
        let perm = copy_object(list_nth(rperms, (rw[3] as i32) - 1)?)?;
        let mut qperms = u64_ptr::<c_void>(fields::query(ptr_u64(q))[2]);
        qperms = list_append(qperms.cast(), perm)?.cast();
        fd_set(q, FD_QUERY_RTEPERMINFOS, ptr_u64(qperms));
        fd_set(
            rte,
            FD_RANGETBLENTRY_PERMINFOINDEX,
            list_len(qperms)? as u64,
        );
    }
    fd_set(rte, FD_RANGETBLENTRY_SECURITYQUALS, 0);
    let (fns, ok) = remap_columns_impl(u64_ptr(rw[4]), map)?;
    fd_set(rte, FD_RANGETBLENTRY_FUNCTIONS, ptr_u64(fns));
    Ok(if ok { rte } else { ptr::null_mut() })
}

pub fn keys_query_build(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut sift_abi::PgList,
    quals_in: *mut sift_abi::PgList,
    cols: *mut sift_abi::PgList,
    map: *const u32,
) -> Result<*mut c_void, SiftError> {
    let mut quals = list_copy(quals_in)?;
    let q = native::upper_ptr(14, 0, 0, 0, 0, 0, 0, 0)?;
    let mut rtable: *mut sift_abi::PgList = ptr::null_mut();
    let mut from: *mut sift_abi::PgList = ptr::null_mut();
    for i in 0..list_len(rels.cast())? {
        let rel = list_nth(rels.cast(), i)?;
        let rte = keys_rte(root, q, rel, map)?;
        if rte.is_null() {
            return Ok(ptr::null_mut());
        }
        rtable = list_append(rtable, rte)?;
        let rtr = native::upper_ptr(16, list_len(rtable.cast())? as u64, 0, 0, 0, 0, 0, 0)?;
        from = list_append(from, rtr)?;
        let br = u64_ptr::<c_void>(native::rel_info_raw(rel as *mut _)?[6]);
        for j in 0..list_len(br)? {
            let cl = u64_ptr::<c_void>(
                native::restriction_raw((ptr_u64(list_nth(br, j)?)) as *mut _)?[0],
            );
            quals = list_append(quals, cl)?;
        }
    }
    fd_set(q, FD_QUERY_RTABLE, ptr_u64(rtable));
    let mut conds: *mut sift_abi::PgList = ptr::null_mut();
    for i in 0..list_len(quals.cast())? {
        let (r, ok) = remap_columns_impl(list_nth(quals.cast(), i)?, map)?;
        if ok {
            conds = list_append(conds, r)?;
        }
    }
    let qn = if conds.is_null() {
        ptr::null_mut()
    } else {
        u64_ptr::<c_void>(pg_op(7, ptr_u64(conds), 0, 1)?)
    };
    let jt = native::operand_ptr(19, ptr_u64(from), ptr_u64(qn), 0, core::ptr::null_mut())?;
    fd_set(q, FD_QUERY_JOINTREE, ptr_u64(jt));
    let mut tlist: *mut sift_abi::PgList = ptr::null_mut();
    let mut dcl: *mut sift_abi::PgList = ptr::null_mut();
    for i in 0..list_len(cols.cast())? {
        let cv = list_nth(cols.cast(), i)?;
        let vv = pg_op(10, ptr_u64(cv), 0, 0)?;
        let vno = (vv & 0xffff) as usize;
        let vatt = ((vv >> 16) & 0xffff) as i16;
        // SAFETY: `map` covers `vno`.
        let mapped = unsafe { *map.add(vno) };
        let mv = native::var_ptr(
            u64::from(mapped),
            i64::from(vatt) as u64,
            pg_op(10, ptr_u64(cv), 0, 1)?,
            pg_op(6, ptr_u64(cv), 0, 1)?,
            pg_op(10, ptr_u64(cv), 0, 2)?,
            0,
        )?;
        let nm = format!("sift_col{}\0", i + 1);
        let te = native::upper_ptr(
            17,
            ptr_u64(&mut tlist),
            ptr_u64(mv),
            ptr_u64(nm.as_ptr()),
            0,
            0,
            0,
            0,
        )?;
        fd_set(q, FD_QUERY_TARGETLIST, ptr_u64(tlist));
        let sgc = native::upper_ptr(18, ptr_u64(q), ptr_u64(te), 0, 0, 0, 0, 0)?;
        if sgc.is_null() {
            return Ok(ptr::null_mut());
        }
        dcl = list_append(dcl, sgc)?;
    }
    fd_set(q, FD_QUERY_DISTINCTCLAUSE, ptr_u64(dcl));
    Ok(q)
}

pub fn keys_order_apply(
    q: *mut c_void,
    cols: *mut sift_abi::PgList,
    keys: *mut sift_abi::PgList,
    probes: *mut sift_abi::PgList,
    scan: *const c_void,
) -> Result<(), SiftError> {
    if node_tag(scan)? != TAG_INDEX_PATH {
        return Ok(());
    }
    let pw = native::path_info_raw(scan as *mut _)?;
    let ix = u64_ptr::<c_void>(pw[2]);
    let iclauses = u64_ptr::<c_void>(pw[6]);
    let sfw = native::make_raw(12, ptr_u64(ix), 0, 0, 0, 0, 0, 0, 0)?;
    if sfw[0] == 0 {
        return Ok(());
    }
    let ix5 = native::join_path_raw(1, ptr_u64(ix), 0, 0, 0, 0, 0, 0, 0)?;
    let nk = ix5[1] as usize;
    // SAFETY: `sortopfamily`, `reverse_sort`, `nulls_first`, `indexcollations`, `indexkeys` (`int *`) have `nk` entries.
    let (sopfs, revs, nfirsts, colls, ikeys) = unsafe {
        (
            crate::guard::opt_slice(u64_ptr::<u32>(sfw[0]), nk),
            crate::guard::opt_slice(u64_ptr::<bool>(sfw[1]), nk),
            crate::guard::opt_slice(u64_ptr::<bool>(sfw[2]), nk),
            crate::guard::opt_slice(u64_ptr::<u32>(ix5[5]), nk),
            index_opt_keys(ix5[7], nk),
        )
    };
    let dcl = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 5)?);
    let mut scl = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 6)?);
    for c in 0..nk {
        let mut fixed = false;
        for i in 0..list_len(iclauses)? {
            let icw = native::make_raw(3, ptr_u64(list_nth(iclauses, i)?), 0, 0, 0, 0, 0, 0, 0)?;
            if icw[0] as usize != c || icw[1] != 0 {
                continue;
            }
            let iqs = u64_ptr::<c_void>(icw[2]);
            for j in 0..list_len(iqs)? {
                let cl = u64_ptr::<c_void>(
                    native::restriction_raw((ptr_u64(list_nth(iqs, j)?)) as *mut _)?[0],
                );
                let Some((a0, mut rhs, mut opno, _)) = opexpr_binary(cl)? else {
                    continue;
                };
                if !native::operand_bool(
                    23,
                    ptr_u64(a0),
                    c as u64,
                    ptr_u64(ix),
                    core::ptr::null_mut(),
                )? {
                    if !native::operand_bool(
                        23,
                        ptr_u64(rhs),
                        c as u64,
                        ptr_u64(ix),
                        core::ptr::null_mut(),
                    )? {
                        continue;
                    }
                    rhs = a0;
                    opno = pg_op(25, u64::from(opno), 0, 12)? as u32;
                }
                if opno != 0
                    && pg_op(25, u64::from(opno), u64::from(sopfs[c]), 14)? as i32
                        == BTEQUAL_STRATEGY_NUMBER
                    && !native::operand_bool(2,ptr_u64(rhs),0,0,core::ptr::null_mut())?
                    && !outer_refs_node_impl(rhs, 0)?
                    // SAFETY: calls our own `agg_node_alone`.
                    && unsafe { agg_node_alone(rhs) }
                {
                    fixed = true;
                    break;
                }
            }
            if fixed {
                break;
            }
        }
        if fixed {
            continue;
        }
        let mut probe: *mut c_void = ptr::null_mut();
        let nkp = list_len(keys.cast())?.min(list_len(probes.cast())?);
        for i in 0..nkp {
            let k = list_nth(keys.cast(), i)?;
            if node_tag(k)? == TAG_VAR
                && i32::from(((pg_op(10, ptr_u64(k), 0, 0)? >> 16) & 0xffff) as i16) == ikeys[c]
            {
                probe = list_nth(probes.cast(), i)?;
                break;
            }
        }
        if probe.is_null()
            || pg_op(10, ptr_u64(probe), 0, 2)? as u32 != colls[c]
            || revs[c]
            || nfirsts[c]
        {
            break;
        }
        let mut sgc: *mut c_void = ptr::null_mut();
        for i in 0..list_len(cols.cast())? {
            if same_col(list_nth(cols.cast(), i)?, probe)? {
                sgc = list_nth(dcl, i)?;
                break;
            }
        }
        if sgc.is_null() {
            break;
        }
        let sortop = fields::sort_group(ptr_u64(sgc))[0] as u32;
        let pt = pg_op(10, ptr_u64(probe), 0, 1)?;
        let lt_op =
            leaf::family_member(u64::from(sopfs[c]), pt, pt, BTLESS_STRATEGY_NUMBER as u64)? as u32;
        if sortop >= FIRST_NORMAL_OID || sortop != lt_op {
            break;
        }
        scl = native::change_ptr(ptr_u64(scl), 7, ptr_u64(sgc), 0)?;
    }
    fd_set(q, FD_QUERY_SORTCLAUSE, ptr_u64(scl));
    if !scl.is_null() {
        fd_set(q, FD_QUERY_GROUPCLAUSE, ptr_u64(dcl));
        fd_set(q, FD_QUERY_DISTINCTCLAUSE, 0);
    }
    Ok(())
}

pub use super::root_pg_cb::ile_root_pg_cb;
use crate::abi::consts::PARAM_EXTERN;
use crate::abi::consts::{RTE_CTE, RTE_FUNCTION, RTE_VALUES};
