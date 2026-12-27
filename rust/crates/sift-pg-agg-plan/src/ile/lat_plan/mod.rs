//! Rust implementation of `agg_exec_lat_plan.c` (`sift_agg_lateral_join_dim`,
//! `sift_agg_lateral_join_exists_dim`, `sift_agg_lateral_adopt`), implementing
//! `sift_ht::lateral_driver::LatPlanHost` directly in Rust.

use super::native;
use crate::abi::consts::TIDOID;
use crate::ile::leaf;
use crate::ile::pg::remap_var;
use crate::ile::pg::set_join_quals;
use crate::plan::host::client::{fd_get, fd_set};
use crate::plan::host::fields::{
    FD_QUERY_DISTINCTCLAUSE, FD_QUERY_HASDISTINCTON, FD_QUERY_LIMITCOUNT, FD_QUERY_LIMITOFFSET,
    FD_QUERY_SORTCLAUSE, FD_QUERY_TARGETLIST, FD_TARGETENTRY_EXPR, FD_TARGETENTRY_RESNAME,
    FD_TARGETENTRY_RESNO,
};
use core::ffi::c_void;
use core::ptr;
use sift_pg_agg_exec::shared::fields;

use sift_abi::pg::{BTGREATER_STRATEGY_NUMBER, BTLESSEQUAL_STRATEGY_NUMBER, INT8OID};
use sift_host::SiftError;

use crate::hooks::pg_op;
use crate::ile_pg_entry;
use crate::plan::abi::join::CSiftAggLateralDim;

use super::lat_keys::{
    key_cols_impl, key_cols_query_impl, lift_outer_cols_impl, remap_columns_impl, subquery_rte_impl,
};
use super::lat_memo::{CSiftAggLatLevels, lat_levels_query, lat_levels_walk};
use crate::ile::pg::TAG_CONST;
use crate::ile::pg::TAG_PROJECTION_PATH;
use crate::ile::pg::TAG_VAR;
use crate::ile::pg::copy_object;
use crate::ile::pg::expr_type;
use crate::ile::pg::index_opt_keys;
use crate::ile::pg::list_append;
use crate::ile::pg::list_concat;
use crate::ile::pg::list_copy;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::node_tag;
use crate::ile::pg::pg_globals;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::u64_ptr;

use crate::plan::consts::INTEGER_BTREE_FAM_OID_WORD as INTEGER_BTREE_FAM_OID;
use crate::plan::consts::SELF_ITEM_PTR_ATTNO_LONG as SELF_ITEM_PTR_ATTNO;
const LAT_PLAN_TAG_LIMIT_PATH: i32 = 70;

#[derive(Default, Debug)]
pub struct Ties {
    pub keys: *mut sift_abi::PgList,
    pub probes: *mut sift_abi::PgList,
    pub colls: *mut c_void,
    pub ops: *mut c_void,
    pub null_safe: *mut c_void,
    pub rest: *mut sift_abi::PgList,
    pub gates: *mut sift_abi::PgList,
    pub gate_quals: *mut sift_abi::PgList,
}

pub fn count_of(n: *mut c_void) -> Result<i64, SiftError> {
    if n.is_null() {
        return Ok(-1);
    }
    let c = native::expression_ptr(ptr_u64(n), 2, 0)?;
    if c.is_null() || node_tag(c)? != TAG_CONST {
        return Ok(-1);
    }
    let kv = pg_op(11, ptr_u64(c), 0, 0)?;
    if (kv >> 32) != 0 || kv as u32 != INT8OID {
        return Ok(-1);
    }
    Ok(pg_op(11, ptr_u64(c), 0, 1)? as i64)
}

pub fn needed_column(attrs: *const c_void, attno: i16, fl_low: i32) -> Result<bool, SiftError> {
    Ok(
        native::bitmap_bool(ptr_u64(attrs), 1, (i32::from(attno) - fl_low) as i64 as u64)?
            || native::bitmap_bool(ptr_u64(attrs), 1, (-fl_low) as i64 as u64)?,
    )
}

pub fn visible_outputs(
    attrs: *const c_void,
    q: *mut c_void,
    fl_low: i32,
) -> Result<(*mut c_void, *mut sift_abi::PgList), SiftError> {
    let tl = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 1)?);
    let mut visible: *mut sift_abi::PgList = ptr::null_mut();
    let mut junk: *mut sift_abi::PgList = ptr::null_mut();
    for i in 0..list_len(tl)? {
        let te = list_nth(tl, i)?;
        let meta = pg_op(18, ptr_u64(te), 0, 1)?;
        if (meta & 1) != 0 {
            junk = list_append(junk, te)?;
        } else {
            let sgref = ((meta >> 1) & 0xffff_ffff) as u32;
            let resno = ((meta >> 33) & 0xffff) as i16;
            if sgref == 0 && !needed_column(attrs, resno, fl_low)? {
                let ex = pg_op(18, ptr_u64(te), 0, 0)?;
                let nul = native::operand_ptr(
                    16,
                    pg_op(6, ex, 0, 0)?,
                    pg_op(6, ex, 0, 1)?,
                    pg_op(6, ex, 0, 2)?,
                    core::ptr::null_mut(),
                )?;
                fd_set(te, FD_TARGETENTRY_EXPR, ptr_u64(nul));
            }
            visible = list_append(visible, te)?;
        }
    }
    Ok((visible.cast(), junk))
}

pub fn scan_of(mut p: *const c_void) -> Result<*const c_void, SiftError> {
    while !p.is_null() && matches!(node_tag(p)?, LAT_PLAN_TAG_LIMIT_PATH | TAG_PROJECTION_PATH) {
        p = u64_ptr(native::path_info_raw(p as *mut _)?[1]);
    }
    Ok(p)
}

pub fn native_scan(lateral: *const c_void) -> Result<*const c_void, SiftError> {
    let subroot = fields::relation(ptr_u64(lateral))[2];
    let plist = u64_ptr::<c_void>(native::upper_raw(4, subroot, 0, 0, 0, 0, 0, 0)?[1]);
    let mut best: *const c_void = ptr::null();
    let mut bcost = 0.0f64;
    for i in 0..list_len(plist)? {
        let p = list_nth(plist, i)?;
        let pc = f64::from_bits(native::join_path_raw(2, ptr_u64(p), 0, 0, 0, 0, 0, 0, 0)?[4]);
        if best.is_null() || pc < bcost {
            best = p;
            bcost = pc;
        }
    }
    scan_of(best)
}

pub fn add_sort_clause(
    q: *mut c_void,
    te: *mut c_void,
    out: &mut *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    let sgc = native::upper_ptr(18, ptr_u64(q), ptr_u64(te), 0, 0, 0, 0, 0)?;
    if sgc.is_null() {
        return Ok(false);
    }
    *out = list_append(*out, sgc)?;
    Ok(true)
}

pub fn init_dim_query(
    attrs: *const c_void,
    sub: *const c_void,
    t: &Ties,
    fl_low: i32,
) -> Result<(*mut c_void, *mut sift_abi::PgList, *mut sift_abi::PgList), SiftError> {
    let q = copy_object(sub)?;
    let (vis, junk) = visible_outputs(attrs, q, fl_low)?;
    let mut tl = vis;
    let rq = if t.rest.is_null() {
        ptr::null_mut()
    } else {
        u64_ptr::<c_void>(pg_op(7, ptr_u64(copy_object(t.rest.cast())?), 0, 1)?)
    };
    set_join_quals(q, ptr_u64(rq));
    fd_set(q, FD_QUERY_LIMITCOUNT, 0);
    let mut keys_out: *mut sift_abi::PgList = ptr::null_mut();
    for i in 0..list_len(t.keys.cast())? {
        let nm = format!("sift_key{}\0", i + 1);
        let te = native::state_ptr(
            ptr_u64(copy_object(list_nth(t.keys.cast(), i)?)?),
            8,
            0,
            ptr_u64(nm.as_ptr()),
            0,
        )?;
        tl = list_append(tl.cast(), te)?.cast();
        keys_out = list_append(keys_out, te)?;
    }
    fd_set(q, FD_QUERY_TARGETLIST, ptr_u64(tl));
    Ok((q, junk, keys_out))
}

fn make_tid_te() -> Result<*mut c_void, SiftError> {
    let tid_v = native::var_ptr(
        1,
        SELF_ITEM_PTR_ATTNO as u64,
        u64::from(TIDOID),
        -1i32 as i64 as u64,
        0,
        0,
    )?;
    native::state_ptr(
        ptr_u64(tid_v),
        8,
        0,
        c"sift_tid".as_ptr() as usize as u64,
        1,
    )
}

pub fn dimension_query(
    attrs: *const c_void,
    sub: *const c_void,
    t: &Ties,
    unique: bool,
    ix: *const c_void,
    fl_low: i32,
) -> Result<*mut c_void, SiftError> {
    let (q, junk, keys) = init_dim_query(attrs, sub, t, fl_low)?;
    let mut tl = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 1)?);
    if unique {
        fd_set(q, FD_QUERY_SORTCLAUSE, 0);
    } else {
        tl = list_concat(tl.cast(), junk)?.cast();
        fd_set(q, FD_QUERY_TARGETLIST, ptr_u64(tl));
        let mut order = ptr::null_mut();
        if ix.is_null() {
            let tid = make_tid_te()?;
            tl = list_append(tl.cast(), tid)?.cast();
            fd_set(q, FD_QUERY_TARGETLIST, ptr_u64(tl));
            for i in 0..list_len(keys.cast())? {
                if !add_sort_clause(q, list_nth(keys.cast(), i)?, &mut order)? {
                    return Ok(ptr::null_mut());
                }
            }
            fd_set(q, FD_QUERY_DISTINCTCLAUSE, ptr_u64(list_copy(order)?));
            let mut sc = list_concat(order, u64_ptr(pg_op(21, ptr_u64(q), 0, 6)?))?;
            if !add_sort_clause(q, tid, &mut sc)? {
                return Ok(ptr::null_mut());
            }
            fd_set(q, FD_QUERY_SORTCLAUSE, ptr_u64(sc));
        } else {
            let ix5 = native::join_path_raw(1, ptr_u64(ix), 0, 0, 0, 0, 0, 0, 0)?;
            let nk = ix5[1] as usize;
            // SAFETY: `IndexOptInfo.indexkeys` holds `nk` `int` entries.
            let iks = unsafe { index_opt_keys(ix5[7], nk) };
            let r1 = u64_ptr::<c_void>(pg_op(22, ptr_u64(q), 1, 0)?);
            let relid = pg_op(22, ptr_u64(r1), 0, 2)?;
            for &ik in iks {
                let ik16 = ik as i16;
                let mut found: *mut c_void = ptr::null_mut();
                for j in 0..list_len(tl)? {
                    let o = list_nth(tl, j)?;
                    let ex = u64_ptr::<c_void>(pg_op(18, ptr_u64(o), 0, 0)?);
                    if node_tag(ex)? == TAG_VAR {
                        let vv = pg_op(10, ptr_u64(ex), 0, 0)?;
                        if ((vv >> 16) & 0xffff) as i16 == ik16 && ((vv >> 32) & 0xffff) == 0 {
                            found = o;
                            break;
                        }
                    }
                }
                if found.is_null() {
                    let aw = native::atttype_raw(relid, i64::from(ik16) as u64)?;
                    let mv = native::var_ptr(1, i64::from(ik16) as u64, aw[0], aw[1], aw[2], 0)?;
                    found = native::state_ptr(
                        ptr_u64(mv),
                        8,
                        0,
                        c"sift_order".as_ptr() as usize as u64,
                        1,
                    )?;
                    tl = list_append(tl.cast(), found)?.cast();
                    fd_set(q, FD_QUERY_TARGETLIST, ptr_u64(tl));
                }
                if !add_sort_clause(q, found, &mut order)? {
                    return Ok(ptr::null_mut());
                }
            }
            let dcl = native::operand_ptr(
                6,
                ptr_u64(order),
                list_len(keys.cast())? as u64,
                0,
                core::ptr::null_mut(),
            )?;
            fd_set(q, FD_QUERY_DISTINCTCLAUSE, ptr_u64(dcl));
            fd_set(q, FD_QUERY_SORTCLAUSE, ptr_u64(order));
        }
        fd_set(q, FD_QUERY_HASDISTINCTON, 1);
    }
    for i in 0..list_len(tl)? {
        fd_set(list_nth(tl, i)?, FD_TARGETENTRY_RESNO, (i + 1) as u64);
    }
    Ok(q)
}

pub fn ranked_query(
    attrs: *const c_void,
    sub: *const c_void,
    t: &Ties,
    from: i64,
    to: i64,
    r: &mut CSiftAggLatLevels,
    fl_low: i32,
) -> Result<*mut c_void, SiftError> {
    let (inn, junk, keys) = init_dim_query(attrs, sub, t, fl_low)?;
    fd_set(inn, FD_QUERY_LIMITOFFSET, 0);
    lat_levels_query(inn, r)?;
    lat_levels_walk(junk.cast(), r)?;
    let wfw = native::make_raw(8, 3, 0, 0, 0, 0, 0, 0, 0)?;
    let wc = u64_ptr::<c_void>(wfw[0]);
    let rank = u64_ptr::<c_void>(wfw[1]);
    let tid = make_tid_te()?;
    let r_te = native::state_ptr(
        ptr_u64(rank),
        8,
        0,
        c"sift_rank".as_ptr() as usize as u64,
        0,
    )?;
    let mut in_tl = u64_ptr::<c_void>(pg_op(21, ptr_u64(inn), 0, 1)?);
    in_tl = list_append(list_concat(list_append(in_tl.cast(), r_te)?, junk)?, tid)?.cast();
    fd_set(inn, FD_QUERY_TARGETLIST, ptr_u64(in_tl));
    let mut part = ptr::null_mut();
    for i in 0..list_len(keys.cast())? {
        if !add_sort_clause(inn, list_nth(keys.cast(), i)?, &mut part)? {
            return Ok(ptr::null_mut());
        }
    }
    let mut ord = list_copy(u64_ptr(pg_op(21, ptr_u64(inn), 0, 6)?))?;
    if !add_sort_clause(inn, tid, &mut ord)? {
        return Ok(ptr::null_mut());
    }
    let wc2 = native::make_raw(8, 3, ptr_u64(part), ptr_u64(ord), 0, 0, 0, 0, 0)?[0];
    let _ = wc;
    native::make(
        6,
        ptr_u64(inn),
        11,
        ptr_u64(list_append(ptr::null_mut(), u64_ptr(wc2))?),
        1,
        0,
        0,
        0,
        0,
    )?;
    fd_set(inn, FD_QUERY_SORTCLAUSE, 0);
    let mut cols: *mut sift_abi::PgList = ptr::null_mut();
    let mut tlist: *mut sift_abi::PgList = ptr::null_mut();
    for i in 0..list_len(in_tl)? {
        let te = list_nth(in_tl, i)?;
        fd_set(te, FD_TARGETENTRY_RESNO, (i + 1) as u64);
        if (pg_op(18, ptr_u64(te), 0, 1)? & 1) == 0 {
            let rn = native::make_ptr(7, ptr_u64(te), 2, 0, 0, 0, 0, 0, 0)?;
            let cn = if rn.is_null() {
                c"c".as_ptr() as usize as u64
            } else {
                ptr_u64(rn)
            };
            cols = list_append(cols, native::string_ptr(cn as *mut _)?)?;
            if pg_op(18, ptr_u64(te), 0, 0)? != ptr_u64(rank) {
                let v = native::operand_ptr(20, 1, ptr_u64(te), 0, core::ptr::null_mut())?;
                leaf::add_target((&raw mut tlist).cast(), v, ptr_u64(rn))?;
            }
        }
    }
    let rte = native::make_ptr(
        8,
        2,
        ptr_u64(inn),
        0,
        c"sift_ranked".as_ptr() as usize as u64,
        ptr_u64(cols),
        0,
        0,
        0,
    )?;
    let rv = native::var_ptr(
        1,
        (list_len(tlist.cast())? + 1) as u64,
        u64::from(INT8OID),
        -1i32 as i64 as u64,
        0,
        0,
    )?;
    let gt_op = leaf::family_member(
        INTEGER_BTREE_FAM_OID,
        u64::from(INT8OID),
        u64::from(INT8OID),
        BTGREATER_STRATEGY_NUMBER as u64,
    )?;
    let le_op = leaf::family_member(
        INTEGER_BTREE_FAM_OID,
        u64::from(INT8OID),
        u64::from(INT8OID),
        BTLESSEQUAL_STRATEGY_NUMBER as u64,
    )?;
    let c_from = native::constant_ptr(
        u64::from(INT8OID),
        -1i32 as i64 as u64,
        0,
        8,
        from as u64,
        0,
        1,
    )?;
    let c_to = native::constant_ptr(
        u64::from(INT8OID),
        -1i32 as i64 as u64,
        0,
        8,
        to as u64,
        0,
        1,
    )?;
    let b1 = native::operand_ptr(21, gt_op, 16, ptr_u64(copy_object(rv)?), c_from as *mut _)?;
    let b2 = native::operand_ptr(21, le_op, 16, ptr_u64(copy_object(rv)?), c_to as *mut _)?;
    let qual = u64_ptr::<c_void>(pg_op(7, ptr_u64(b1), ptr_u64(b2), 2)?);
    native::upper_ptr(15, ptr_u64(rte), 0, ptr_u64(qual), ptr_u64(tlist), 0, 0, 0)
}

pub fn keyed_query(
    attrs: *const c_void,
    sub: *const c_void,
    keys: *mut c_void,
    t: &Ties,
    cols: *mut sift_abi::PgList,
    fl_low: i32,
) -> Result<*mut c_void, SiftError> {
    let s = key_cols_query_impl(sub, cols)?;
    let rtes = native::expression_ptr(
        ptr_u64(subquery_rte_impl(keys, c"sift_keys".as_ptr(), false)?),
        13,
        ptr_u64(subquery_rte_impl(s, c"sift_probe".as_ptr(), true)?),
    )?;
    let from = native::expression_ptr(
        ptr_u64(native::upper_ptr(16, 1, 0, 0, 0, 0, 0, 0)?),
        13,
        ptr_u64(native::upper_ptr(16, 2, 0, 0, 0, 0, 0, 0)?),
    )?;
    let q = native::upper_ptr(14, ptr_u64(rtes), 0, ptr_u64(from), 0, 0, 0, 0)?;
    let mut tl: *mut c_void = ptr::null_mut();
    let stl = u64_ptr::<c_void>(pg_op(21, ptr_u64(s), 0, 1)?);
    for i in 0..list_len(stl)? {
        let te = list_nth(stl, i)?;
        let meta = pg_op(18, ptr_u64(te), 0, 1)?;
        if (meta & 1) == 0 {
            let resno = ((meta >> 33) & 0xffff) as i16;
            let ex = if needed_column(attrs, resno, fl_low)? {
                native::operand_ptr(20, 2, ptr_u64(te), 0, core::ptr::null_mut())?
            } else {
                let oe = pg_op(18, ptr_u64(te), 0, 0)?;
                native::operand_ptr(
                    16,
                    pg_op(6, oe, 0, 0)?,
                    pg_op(6, oe, 0, 1)?,
                    pg_op(6, oe, 0, 2)?,
                    core::ptr::null_mut(),
                )?
            };
            let rn = fd_get(te, FD_TARGETENTRY_RESNAME);
            leaf::add_target((&raw mut tl).cast(), ex, rn)?;
        }
    }
    for i in 0..list_len(t.probes.cast())? {
        let nm = format!("sift_key{}\0", i + 1);
        let p = key_cols_impl(list_nth(t.probes.cast(), i)?, cols)?;
        leaf::add_target((&raw mut tl).cast(), p, ptr_u64(nm.as_ptr()))?;
    }
    fd_set(q, FD_QUERY_TARGETLIST, ptr_u64(tl));
    Ok(q)
}

pub fn dimension_rel(
    root: *mut sift_abi::HostPlannerInfo,
    lateral: *const c_void,
    relid: u32,
    sub: *mut c_void,
    t: &Ties,
    attrs: *const c_void,
    map: *const u32,
    out: &mut CSiftAggLateralDim,
    fl_low: i32,
) -> Result<*mut c_void, SiftError> {
    if needed_column(attrs, 0, fl_low)? {
        return Ok(ptr::null_mut());
    }
    let ptl = u64_ptr::<c_void>(native::make_raw(11, ptr_u64(sub), 0, 0, 0, 0, 0, 0, 0)?[2]);
    let mut nvis = 0i32;
    for i in 0..list_len(ptl)? {
        if (pg_op(18, ptr_u64(list_nth(ptl, i)?), 0, 1)? & 1) == 0 {
            nvis += 1;
        }
    }
    let target = native::upper_ptr(5, 0, 0, 0, 0, 0, 0, 0)?;
    let lexprs = u64_ptr::<c_void>(native::rel_paths_raw(lateral as *mut _)?[1]);
    for i in 0..list_len(lexprs)? {
        let n = list_nth(lexprs, i)?;
        if node_tag(n)? != TAG_VAR || ((pg_op(10, ptr_u64(n), 0, 0)? >> 16) & 0xffff) as i16 <= 0 {
            return Ok(ptr::null_mut());
        }
        let col = copy_object(n)?;
        remap_var(col, Some(u64::from(relid)), None, None);
        leaf::add_column(target, col)?;
    }
    out.nkeys = list_len(t.keys.cast())?;
    for k in 0..(out.nkeys.clamp(0, 8) as usize) {
        let attno = (nvis - out.nkeys + (k as i32) + 1) as i16;
        let kte = native::expression_ptr(ptr_u64(ptl), 15, i64::from(attno) as u64)?;
        if kte.is_null() {
            return Ok(ptr::null_mut());
        }
        let kex = pg_op(18, ptr_u64(kte), 0, 0)?;
        let ktype = pg_op(6, kex, 0, 0)? as u32;
        let col = native::var_ptr(
            u64::from(relid),
            i64::from(attno) as u64,
            u64::from(ktype),
            pg_op(6, kex, 0, 1)?,
            pg_op(6, kex, 0, 2)?,
            0,
        )?;
        leaf::add_column(target, col)?;
        out.key[k] = col;
        out.probe[k] = list_nth(t.probes.cast(), k as i32)?;
        out.coll[k] = crate::plan::host::client::list_oid(t.colls.cast(), k as i64) as u32;
        out.op[k] = crate::plan::host::client::list_oid(t.ops.cast(), k as i64) as u32;
        out.null_safe[k] = crate::plan::host::client::list_int(t.null_safe.cast(), k as i64) != 0;
        let orig_kt = expr_type(list_nth(t.keys.cast(), k as i32)?)?;
        if ktype != orig_kt {
            let eq = native::type_cache_raw(u64::from(ktype))?[5] as u32;
            out.op[k] = eq;
            if eq == 0 {
                return Ok(ptr::null_mut());
            }
        }
    }
    let dim = crate::ile::pg::make_subquery_dim_rel(root, lateral, relid, target, sub)?;
    let lbr = u64_ptr::<c_void>(native::rel_info_raw(lateral as *mut _)?[6]);
    let mut qok = true;
    for i in 0..list_len(lbr)? {
        let ri = list_nth(lbr, i)?;
        let c = if !map.is_null() {
            let cl = u64_ptr::<c_void>(native::restriction_raw(ri as *mut _)?[0]);
            let (rem, ok) = remap_columns_impl(cl, map)?;
            qok &= ok;
            native::make_ptr(8, 8, ptr_u64(ri), ptr_u64(rem), 0, 0, 0, 0, 0)?
        } else {
            ri
        };
        leaf::append_restriction(dim, c)?;
    }
    Ok(if qok { dim } else { ptr::null_mut() })
}

pub fn attach_dim_path(dim: *mut c_void, subpath: *mut c_void) -> Result<(), SiftError> {
    let spw = native::join_path_raw(2, ptr_u64(subpath), 0, 0, 0, 0, 0, 0, 0)?;
    let g = pg_globals()?;
    let tot = f64::from_bits(spw[4]) + g.cpu_tuple_cost * f64::from_bits(spw[5]);
    leaf::subquery_path(dim, subpath, tot)?;
    Ok(())
}

pub fn ungated_sub(
    sub: *const c_void,
    t: &Ties,
    attrs: *const c_void,
    map: *const u32,
    fl_low: i32,
) -> Result<*mut c_void, SiftError> {
    let q = copy_object(sub)?;
    let conjs = u64_ptr::<c_void>(pg_op(7, pg_op(21, ptr_u64(sub), 0, 3)?, 0, 0)?);
    let mut quals: *mut sift_abi::PgList = ptr::null_mut();
    for i in 0..list_len(conjs)? {
        let ql = list_nth(conjs, i)?;
        if !native::operand_bool(
            5,
            ptr_u64(t.gate_quals),
            ptr_u64(ql),
            0,
            core::ptr::null_mut(),
        )? {
            quals = list_append(quals, copy_object(ql)?)?;
        }
    }
    let qn = u64_ptr::<c_void>(pg_op(7, ptr_u64(quals), 0, 1)?);
    set_join_quals(q, ptr_u64(qn));
    let (vis, junk) = visible_outputs(attrs, q, fl_low)?;
    fd_set(
        q,
        FD_QUERY_TARGETLIST,
        ptr_u64(list_concat(vis.cast(), junk)?),
    );
    if !map.is_null() {
        lift_outer_cols_impl(q, map)
    } else {
        Ok(q)
    }
}

#[derive(Debug)]
pub struct SupArg<'a> {
    pub sub: *const c_void,
    pub map: *const u32,
    pub keys: *mut c_void,
    pub t: &'a Ties,
    pub cols: *mut sift_abi::PgList,
    pub ix: *const c_void,
    pub unique: bool,
    pub fl_low: i32,
}

pub unsafe extern "C" fn dim_sup_cb(attrs: *const c_void, arg: *mut c_void) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        // SAFETY: `arg` points to `SupArg`.
        let c = unsafe { &*arg.cast::<SupArg<'_>>() };
        let dq = dimension_query(attrs, c.sub, c.t, c.unique, c.ix, c.fl_low)?;
        if dq.is_null() {
            return Ok(ptr::null_mut());
        }
        let mut r = CSiftAggLatLevels::default();
        lat_levels_query(dq, &mut r)?;
        Ok(if !r.up1 && !r.up2 && !r.deeper {
            dq
        } else {
            ptr::null_mut()
        })
    })
}

pub unsafe extern "C" fn keyed_sup_cb(attrs: *const c_void, arg: *mut c_void) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        // SAFETY: `arg` points to `SupArg`.
        let c = unsafe { &*arg.cast::<SupArg<'_>>() };
        let sub = ungated_sub(c.sub, c.t, attrs, c.map, c.fl_low)?;
        if sub.is_null() {
            return Ok(ptr::null_mut());
        }
        keyed_query(attrs, sub, c.keys, c.t, c.cols, c.fl_low)
    })
}

pub use super::lat_run::*;

pub unsafe extern "C" fn sift_agg_lateral_join_dim(
    root: *mut sift_abi::HostPlannerInfo,
    home: *mut c_void,
    map: *const u32,
    lateral: *mut c_void,
    relid: u32,
    sh: *mut crate::plan::abi::join::CSiftAggJoinShape,
    at: core::ffi::c_int,
) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: `sh` is valid.
        let nd = unsafe { (*sh).nd };
        lateral_join_dim_impl(
            root,
            home,
            map,
            lateral,
            relid,
            sh,
            at,
            false,
            ptr::null(),
            0,
            nd,
        )
    })
}

pub unsafe fn sift_agg_lateral_join_exists_dim(
    root: *mut sift_abi::HostPlannerInfo,
    home: *mut c_void,
    map: *const u32,
    lateral: *mut c_void,
    relid: u32,
    sh: *mut crate::plan::abi::join::CSiftAggJoinShape,
    at: core::ffi::c_int,
    sp: *const c_void,
    outer_resid_len: core::ffi::c_int,
    ndims: core::ffi::c_int,
) -> bool {
    ile_pg_entry!(false, {
        lateral_join_dim_impl(
            root,
            home,
            map,
            lateral,
            relid,
            sh,
            at,
            true,
            sp,
            outer_resid_len,
            ndims,
        )
    })
}

pub unsafe extern "C" fn sift_agg_lateral_adopt(
    root: *mut sift_abi::HostPlannerInfo,
    dim_paths: *const sift_abi::PgList,
    dim_plans: *const sift_abi::PgList,
) {
    ile_pg_entry!((), {
        let n = list_len(dim_paths.cast())?.min(list_len(dim_plans.cast())?);
        for i in 0..n {
            let p = list_nth(dim_paths.cast(), i)?;
            let parent = native::join_path_raw(2, ptr_u64(p), 0, 0, 0, 0, 0, 0, 0)?[7];
            let plan = list_nth(dim_plans.cast(), i)?;
            leaf::register_lateral(root, parent, plan)?;
        }
        Ok(())
    })
}
