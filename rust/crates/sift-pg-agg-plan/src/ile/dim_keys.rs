//! Rust implementation of `dim_keys` (`sift_agg_dim_path`, `sift_agg_dim_join_paths`,
//! `sift_agg_dim_keys_join`, `sift_agg_dim_keys_plan`, `sift_agg_dim_keys_filter`)
//! migrated from `src/host_pg/agg_exec_inset_keys.c`, preserving PG 17 `disable_cost`
//! handling (`b632eeadb3`).

use super::native;
use crate::abi::consts::{BTREE_AM_OID, RELKIND_INDEX};
use crate::ile::leaf;
use crate::plan::abi::star::SAGG_J_ANTI_EQUI;
use crate::plan::consts::JOIN_INNER;
use crate::plan::host::client::{bitmap, fd_set};
use crate::plan::host::fields::FD_RANGETBLENTRY_PERMINFOINDEX;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_agg_exec::shared::fields;
use sift_pg_base::abi::consts::SAGG_J_SEMI_EQUI;

use sift_abi::pg::BTEQUAL_STRATEGY_NUMBER;
use sift_host::SiftError;

use crate::hooks::pg_op;
use crate::hooks::{
    sift_rs_dim_key_path_cost, sift_rs_dim_sample_cutoff, sift_rs_dim_sample_params,
};
use crate::ile_pg_entry;
use crate::plan::abi::join::{CSiftAggJoinDim, CSiftAggJoinShape};
use sift_pg_agg_abi::agg::CSiftAggExt;

use super::safety::{index_complete_impl, rel_security_ok_impl};
use crate::abi::consts::{
    BMS_SINGLETON, JOIN_SEMI, PARAM_EXTERN, RELKIND_MATVIEW, RELKIND_RELATION, RELOPT_BASEREL,
    RTE_RELATION, SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI, SAGG_SRC_ATTR,
};
use crate::hooks::pg_special_vars;
use crate::ile::pg::TAG_ALT_SUBPLAN;
use crate::ile::pg::TAG_BITMAP_HEAP_PATH;
use crate::ile::pg::TAG_CONST;
use crate::ile::pg::TAG_INDEX_ONLY_SCAN;
use crate::ile::pg::TAG_INDEX_PATH;
use crate::ile::pg::TAG_INDEX_SCAN;
use crate::ile::pg::TAG_PARAM;
use crate::ile::pg::TAG_PLACEHOLDER_VAR;
use crate::ile::pg::TAG_SEQ_SCAN;
use crate::ile::pg::TAG_SUBPLAN;
use crate::ile::pg::TAG_VAR;
use crate::ile::pg::children_of;
use crate::ile::pg::copy_object;
use crate::ile::pg::expr_type;
use crate::ile::pg::list_append;
use crate::ile::pg::list_concat;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::node_tag;
use crate::ile::pg::nodes_equal;
use crate::ile::pg::opexpr_binary;
use crate::ile::pg::pg_globals;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::saop_or_binary;
use crate::ile::pg::u64_ptr;

const DIM_TAG_BITMAP_HEAP_SCAN: i32 = 80;
const DIM_TAG_SUBQUERY_SCAN: i32 = 81;
const DIM_TAG_AGG: i32 = 82;
const DIM_TAG_UNIQUE: i32 = 83;
const DIM_TAG_SORT: i32 = 84;
const DIM_TAG_MATERIAL: i32 = 85;
const DIM_TAG_LIMIT: i32 = 86;
const DIM_TAG_HASH: i32 = 87;
const DIM_TAG_APPEND: i32 = 88;
const TAG_HASH_JOIN: i32 = 89;
const TAG_MERGE_JOIN: i32 = 90;
const TAG_NEST_LOOP: i32 = 91;

fn fact_key_list(fact: *const c_void, attno: i16) -> Result<*const c_void, SiftError> {
    let fw = native::rel_info_raw(fact as *mut _)?;
    let fact_id = fw[0] as u32;
    let br = u64_ptr::<c_void>(fw[6]);
    for i in 0..list_len(br)? {
        let cl =
            u64_ptr::<c_void>(native::restriction_raw((ptr_u64(list_nth(br, i)?)) as *mut _)?[0]);
        let Some((v, arr, sa_opno, ic)) = saop_or_binary(cl)? else {
            continue;
        };
        if node_tag(v)? != TAG_VAR {
            continue;
        }
        let arr_ok = match node_tag(arr)? {
            TAG_CONST => (pg_op(11, ptr_u64(arr), 0, 0)? >> 32) == 0,
            TAG_PARAM => (pg_op(19, ptr_u64(arr), 0, 0)? & 0xff) as u32 == PARAM_EXTERN,
            _ => false,
        };
        if !arr_ok {
            continue;
        }
        let vv = pg_op(10, ptr_u64(v), 0, 0)?;
        let vt = pg_op(10, ptr_u64(v), 0, 1)? as u32;
        let vc = pg_op(10, ptr_u64(v), 0, 2)? as u32;
        if (vv & 0xffff) as u32 == fact_id
            && ((vv >> 16) & 0xffff) as i16 == attno
            && ((vv >> 32) & 0xffff) == 0
            && ic == vc
            && sa_opno == native::type_cache_raw(u64::from(vt))?[5] as u32
        {
            return Ok(cl.cast_const());
        }
    }
    Ok(ptr::null())
}

fn serial_plan(p: *const c_void) -> Result<bool, SiftError> {
    let pw = native::join_path_raw(2, ptr_u64(p), 0, 0, 0, 0, 0, 0, 0)?;
    Ok((pw[0] & 3) == 0)
}

fn cheapest_index_path(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    best: *mut c_void,
    extra: f64,
) -> Result<*mut c_void, SiftError> {
    let mut found = best;
    let bw = native::join_path_raw(2, ptr_u64(best), 0, 0, 0, 0, 0, 0, 0)?;
    let mut cost = f64::from_bits(bw[4]);
    let g = pg_globals()?;
    let pg17_all_dis =
        (bw[0] & 4) != 0 && !g.enable_indexscan && !g.enable_bitmapscan && !g.enable_indexonlyscan;
    let used_pg17_dis = native::join_path_bool(
        3,
        ptr_u64(root),
        ptr_u64(rel),
        u64::from(pg17_all_dis),
        0,
        0,
        0,
        0,
        0,
    )?;
    if used_pg17_dis {
        cost = f64::from_bits(bw[2]);
    }
    let plist = u64_ptr::<c_void>(native::join_path_raw(0, ptr_u64(rel), 0, 0, 0, 0, 0, 0, 0)?[2]);
    for i in 0..list_len(plist)? {
        let p = list_nth(plist, i)?;
        let pw = native::join_path_raw(2, ptr_u64(p), 0, 0, 0, 0, 0, 0, 0)?;
        let p_cost = f64::from_bits(pw[4]);
        if (pw[0] & 3) == 0 && (!serial_plan(found)? || p_cost + extra < cost) {
            found = p;
            cost = p_cost + extra;
        }
    }
    if found != best {
        let fw = native::join_path_raw(2, ptr_u64(found), 0, 0, 0, 0, 0, 0, 0)?;
        let mut sc = f64::from_bits(fw[1]);
        let mut tc = f64::from_bits(fw[4]);
        if used_pg17_dis {
            let dc = f64::from_bits(fw[3]);
            sc += dc;
            tc += dc;
        }
        sc += extra;
        tc += extra;
        leaf::path_cost(found, sc, tc)?;
    }
    Ok(found)
}

fn indexed_tbl(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    let rw = native::rel_info_raw(rel as *mut _)?;
    let ixs = native::rel_paths_raw(rel as *mut _)?[0];
    if (rw[3] & 1) == 0 || ixs == 0 {
        return Ok(false);
    }
    let rte = native::rte_ptr(root as *mut _, rw[0])?;
    let rfl = pg_op(22, ptr_u64(rte), 0, 1)?;
    Ok((rfl & 0xff) as u32 == RTE_RELATION && ((rfl >> 16) & 1) == 0)
}

pub unsafe extern "C" fn sift_agg_dim_path(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *const c_void,
    dim: *mut sift_abi::HostRelOptInfo,
    mode: u32,
    nkeys: c_int,
    probe_attno: *const i16,
    key: *const *const c_void,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        let d2 = native::join_path_raw(0, ptr_u64(dim), 0, 0, 0, 0, 0, 0, 0)?;
        let mut best = u64_ptr::<c_void>(d2[4]);
        let plist = u64_ptr::<c_void>(d2[2]);
        for i in 0..list_len(plist)? {
            let p = list_nth(plist, i)?;
            let pw = native::join_path_raw(2, ptr_u64(p), 0, 0, 0, 0, 0, 0, 0)?;
            let b_cost =
                f64::from_bits(native::join_path_raw(2, ptr_u64(best), 0, 0, 0, 0, 0, 0, 0)?[4]);
            if (pw[0] & 3) == 0 && (!serial_plan(best)? || f64::from_bits(pw[4]) < b_cost) {
                best = p;
            }
        }
        let dw = native::rel_info_raw(dim as *mut _)?;
        let rte = native::rte_ptr(root as *mut _, dw[0])?;
        let rfl = pg_op(22, ptr_u64(rte), 0, 1)?;
        if node_tag(best)? == TAG_INDEX_PATH
            && (dw[3] & 1) != 0
            && (rfl & 0xff) as u32 == RTE_RELATION
            && ((rfl >> 16) & 1) == 0
            && ((rfl >> 18) & 1) == 0
            && d2[5] == 0
            && matches!(
                ((rfl >> 8) & 0xff) as u32,
                RELKIND_RELATION | RELKIND_MATVIEW
            )
        {
            let seq = native::join_path_ptr(4, ptr_u64(root), ptr_u64(dim), 0, 0, 0, 0, 0, 0)?;
            if (leaf::compare_costs(seq, best)? as i64) < 0 {
                best = seq;
            }
        }
        if native::scan_cost_bool(10, ptr_u64(best), 0, 0, 0, 0, 0)?
            || !indexed_tbl(root, dim)?
            || !matches!(
                mode,
                SAGG_J_INNER_EQUI | SAGG_J_LEFT_EQUI | SAGG_J_SEMI_EQUI | SAGG_J_ANTI_EQUI
            )
        {
            return Ok(best);
        }
        let g = pg_globals()?;
        let mut conds: *mut sift_abi::PgList = ptr::null_mut();
        for k in 0..(nkeys.max(0) as usize) {
            // SAFETY: `probe_attno` and `key` hold `nkeys` entries.
            let (pa, kk) = unsafe { (*probe_attno.add(k), *key.add(k)) };
            if pa == 0 {
                continue;
            }
            let sa = fact_key_list(fact, pa)?;
            if sa.is_null() {
                continue;
            }
            let sa_args = u64_ptr::<c_void>(pg_op(27, ptr_u64(sa), 0, 1)?);
            let col = list_nth(sa_args, 0)?;
            let arr_node = list_nth(sa_args, 1)?;
            if pg_op(10, ptr_u64(kk), 0, 1)? != pg_op(10, ptr_u64(col), 0, 1)?
                || pg_op(10, ptr_u64(kk), 0, 2)? != pg_op(10, ptr_u64(col), 0, 2)?
            {
                continue;
            }
            let pair = native::expression_ptr(ptr_u64(copy_object(kk)?), 13, ptr_u64(arr_node))?;
            let c = native::copy_index_ptr(ptr_u64(sa), 0, ptr_u64(pair), 0, 0)?;
            let cond = native::change_ptr(ptr_u64(root), 8, ptr_u64(c), 0)?;
            if node_tag(arr_node)? == TAG_PARAM {
                conds = list_append(conds, cond)?;
                continue;
            }
            let arr_d = leaf::constant_value(ptr_u64(arr_node))?;
            let aw = native::array_raw(arr_d)?;
            let count = leaf::array_length(aw[0])? as i32;
            if aw[1] != 0 {
                crate::ile::pg::pg_free(u64_ptr(aw[0]))?;
            }
            let nd = native::distinct_f64(root as *mut _, kk as *mut _, (1) != 0, false)?;
            if nd > 0.0 && f64::from(count) <= nd * 0.5 {
                conds = list_append(conds, cond)?;
            } else if nd == 0.0
                && g.enable_indexscan
                && d2[5] == 0
                && rel_security_ok_impl(root, dim)?
            {
                let relid = pg_op(22, ptr_u64(rte), 0, 2)? as u32;
                let cutoff = sift_rs_dim_sample_cutoff(f64::from_bits(dw[4]));
                let ixs = u64_ptr::<c_void>(native::rel_paths_raw(dim as *mut _)?[0]);
                let kk_att = ((pg_op(10, ptr_u64(kk), 0, 0)? >> 16) & 0xffff) as i16;
                let kk_coll = pg_op(10, ptr_u64(kk), 0, 2)? as u32;
                let sa_opno = pg_op(27, ptr_u64(sa), 0, 0)? as u32;
                let sa_coll = pg_op(27, ptr_u64(sa), 0, 2)? as u32;
                for i in 0..list_len(ixs)? {
                    let ix = list_nth(ixs, i)?;
                    let ix3 = native::index_info_raw(ix as *mut _)?;
                    let ix5 = native::join_path_raw(1, ptr_u64(ix), 0, 0, 0, 0, 0, 0, 0)?;
                    if ix3[0] != u64::from(BTREE_AM_OID) || !index_complete_impl(ix)? {
                        continue;
                    }
                    // SAFETY: `indexcollations` and `opfamily` have entry 0.
                    let (ic0, opf0) = unsafe { (*u64_ptr::<u32>(ix5[5]), *u64_ptr::<u32>(ix5[4])) };
                    if (ix3[3] as i64 as i16) != kk_att
                        || ic0 != kk_coll
                        || pg_op(25, u64::from(sa_opno), u64::from(opf0), 14)? as i32
                            != BTEQUAL_STRATEGY_NUMBER
                    {
                        continue;
                    }
                    let is_uniq_1 = (ix5[0] & 1) != 0 && ix5[1] == 1;
                    let entries = if count > 0 && !is_uniq_1 {
                        let (mut samples, mut lim) = (0i32, 0.0f64);
                        // SAFETY: stack out pointers are valid.
                        unsafe { sift_rs_dim_sample_params(count, cutoff, &mut samples, &mut lim) };
                        native::join_path_f64(
                            6,
                            u64::from(relid),
                            ix3[1],
                            arr_d,
                            u64::from(sa_opno),
                            u64::from(sa_coll),
                            cutoff.to_bits(),
                            samples as u64,
                            lim.to_bits(),
                        )?
                    } else {
                        f64::from(count)
                    };
                    if entries < cutoff {
                        let ipw = native::copy_index_raw(
                            ptr_u64(ix),
                            4,
                            ptr_u64(cond),
                            ptr_u64(root),
                            entries.to_bits(),
                        )?;
                        let ip = u64_ptr::<c_void>(ipw[0]);
                        let per_tup = f64::from_bits(ipw[1]);
                        let pinfo = native::join_path_raw(2, ptr_u64(ip), 0, 0, 0, 0, 0, 0, 0)?;
                        let ix_rel_pages = native::rel_info_raw((ix5[6]) as *mut _)?[1] as u32;
                        let cold = native::page_cost_f64(
                            2,
                            u64::from(ix_rel_pages + (ix3[2] as u32)),
                            core::ptr::null_mut(),
                            core::ptr::null_mut(),
                            core::ptr::null_mut(),
                        )?;
                        let new_tot = sift_rs_dim_key_path_cost(
                            f64::from_bits(pinfo[1]),
                            f64::from_bits(pinfo[4]),
                            entries,
                            g.cpu_tuple_cost,
                            per_tup,
                            cold,
                        );
                        leaf::path_cost(ip, f64::from_bits(pinfo[1]), new_tot)?;
                        if new_tot
                            < native::scan_cost_f64(5, 5, ptr_u64(root), ptr_u64(best), 0, 0, 0)?
                        {
                            best = ip;
                        }
                    }
                }
            }
        }
        if conds.is_null() {
            return Ok(best);
        }
        let rr = native::copy_index_ptr(ptr_u64(dim), 3, ptr_u64(conds), ptr_u64(root), 0)?;
        cheapest_index_path(root, rr, best, 0.0)
    })
}

fn foreign_walk(n: *const c_void) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    match node_tag(n)? {
        TAG_PARAM => return Ok((pg_op(19, ptr_u64(n), 0, 0)? & 0xff) as u32 != PARAM_EXTERN),
        TAG_SUBPLAN | TAG_ALT_SUBPLAN | TAG_PLACEHOLDER_VAR => return Ok(true),
        _ => {}
    }
    for ch in children_of(n, 0, 0)? {
        if foreign_walk(u64_ptr(ch))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn keyed_dim(sh: &CSiftAggJoinShape, jd: &CSiftAggJoinDim) -> Result<bool, SiftError> {
    if jd.nkeys != 1 || jd.null_safe[0] || !jd.kexpr[0].is_null() || jd.lateral {
        return Ok(false);
    }
    if bitmap(jd.rels).membership() != BMS_SINGLETON {
        return Ok(false);
    }
    if (native::rel_info_raw(jd.rel as *mut _)?[3] & 1) == 0 {
        return Ok(false);
    }
    let v = native::plain_var_ptr((ptr_u64(jd.probe[0])) as *mut _)?;
    if v.is_null() {
        return Ok(false);
    }
    let fact_id = native::rel_info_raw(sh.fact as *mut _)?[0] as u32;
    Ok((pg_op(10, ptr_u64(v), 0, 0)? & 0xffff) as u32 == fact_id)
}

fn nloops(
    root: *mut sift_abi::HostPlannerInfo,
    jr: *mut c_void,
    o: *mut c_void,
    i: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let first = native::join_path_ptr(
        7,
        ptr_u64(root),
        ptr_u64(jr),
        ptr_u64(o),
        ptr_u64(i),
        0,
        0,
        0,
        0,
    )?;
    let mut j = list_append(ptr::null_mut(), first)?;
    let o_par = native::join_path_raw(2, ptr_u64(o), 0, 0, 0, 0, 0, 0, 0)?[7];
    let o_relids = native::join_path_raw(0, o_par, 0, 0, 0, 0, 0, 0, 0)?[7];
    let i_par = native::join_path_raw(2, ptr_u64(i), 0, 0, 0, 0, 0, 0, 0)?[7];
    let i_plist = u64_ptr::<c_void>(native::join_path_raw(0, i_par, 0, 0, 0, 0, 0, 0, 0)?[2]);
    for k in 0..list_len(i_plist)? {
        let p = list_nth(i_plist, k)?;
        let pw = native::join_path_raw(2, ptr_u64(p), 0, 0, 0, 0, 0, 0, 0)?;
        if (pw[0] & 1) != 0
            && matches!(node_tag(p)?, TAG_INDEX_PATH | TAG_BITMAP_HEAP_PATH)
            && native::expression_bool(pw[6], 7, o_relids)?
        {
            let nl = native::join_path_ptr(
                7,
                ptr_u64(root),
                ptr_u64(jr),
                ptr_u64(o),
                ptr_u64(p),
                0,
                0,
                0,
                0,
            )?;
            j = list_append(j, nl)?;
        }
    }
    Ok(j.cast())
}

pub unsafe extern "C" fn sift_agg_dim_join_paths(
    root: *mut sift_abi::HostPlannerInfo,
    jrel: *mut sift_abi::HostRelOptInfo,
    a: *mut c_void,
    b: *mut c_void,
    inner: bool,
) -> *mut sift_abi::PgList {
    ile_pg_entry!(ptr::null_mut(), {
        let mut ps: *mut sift_abi::PgList = ptr::null_mut();
        let plist =
            u64_ptr::<c_void>(native::join_path_raw(0, ptr_u64(jrel), 0, 0, 0, 0, 0, 0, 0)?[2]);
        for i in 0..list_len(plist)? {
            let p = list_nth(plist, i)?;
            if (native::join_path_raw(2, ptr_u64(p), 0, 0, 0, 0, 0, 0, 0)?[0] & 1) == 0 {
                ps = list_append(ps, p)?;
            }
        }
        if !inner || !native::scan_cost_bool(11, ptr_u64(jrel), 0, 0, 0, 0, 0)? {
            return Ok(ps);
        }
        let ab = nloops(root, jrel.cast(), a, b)?;
        let ba = nloops(root, jrel.cast(), b, a)?;
        list_concat(ps, list_concat(ab.cast(), ba.cast())?)
    })
}

pub unsafe extern "C" fn sift_agg_dim_keys_join(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *mut CSiftAggJoinShape,
) {
    ile_pg_entry!((), {
        // SAFETY: caller passes valid `sh`.
        let s = unsafe { &mut *sh };
        if !s.elem.is_null() {
            return Ok(());
        }
        let nd = s.nd.clamp(0, 16) as usize;
        for d in 0..nd {
            if !matches!(
                s.dim[d].mode,
                SAGG_J_INNER_EQUI | SAGG_J_LEFT_EQUI | SAGG_J_SEMI_EQUI | SAGG_J_ANTI_EQUI
            ) {
                return Ok(());
            }
        }
        for d in 0..nd {
            let jd = s.dim[d];
            if !keyed_dim(s, &jd)?
                || native::join_path_raw(2, ptr_u64(jd.path), 0, 0, 0, 0, 0, 0, 0)?[7]
                    != ptr_u64(jd.rel)
                || native::scan_cost_bool(10, ptr_u64(jd.path), 0, 0, 0, 0, 0)?
                || !indexed_tbl(root, jd.rel.cast())?
            {
                continue;
            }
            let probe = native::plain_var_ptr((ptr_u64(jd.probe[0])) as *mut _)?;
            let probe_att = ((pg_op(10, ptr_u64(probe), 0, 0)? >> 16) & 0xffff) as i16;
            let mut best_e: Option<usize> = None;
            let mut best_rows = 0.0f64;
            for e in 0..nd {
                if e == d {
                    continue;
                }
                let je = &s.dim[e];
                if (je.mode == SAGG_J_INNER_EQUI || je.mode == SAGG_J_SEMI_EQUI)
                    && keyed_dim(s, je)?
                {
                    let ep = native::plain_var_ptr((ptr_u64(je.probe[0])) as *mut _)?;
                    let e_att = ((pg_op(10, ptr_u64(ep), 0, 0)? >> 16) & 0xffff) as i16;
                    let erows = f64::from_bits(native::rel_info_raw(je.rel as *mut _)?[5]);
                    if e_att == probe_att && (best_e.is_none() || erows < best_rows) {
                        best_e = Some(e);
                        best_rows = erows;
                    }
                }
            }
            let Some(be) = best_e else { continue };
            let from = s.dim[be].rel;
            let fk = s.dim[be].key[0];
            let dk = jd.key[0];
            let dk_t = pg_op(10, ptr_u64(dk), 0, 1)? as u32;
            let dk_c = pg_op(10, ptr_u64(dk), 0, 2)? as u32;
            let fk_t = pg_op(10, ptr_u64(fk), 0, 1)? as u32;
            let fk_c = pg_op(10, ptr_u64(fk), 0, 2)? as u32;
            let arr = pg_op(25, u64::from(dk_t), 0, 6)? as u32;
            let ndist = native::distinct_f64(root as *mut _, dk as *mut _, (0) != 0, false)?;
            if arr == 0 || fk_t != dk_t || fk_c != dk_c || best_rows > ndist * 0.5 {
                continue;
            }
            let fw = native::rel_info_raw(from as *mut _)?;
            let f2 = native::join_path_raw(0, ptr_u64(from), 0, 0, 0, 0, 0, 0, 0)?;
            let rte = copy_object(native::rte_ptr(root as *mut _, fw[0])?)?;
            let rfl = pg_op(22, ptr_u64(rte), 0, 1)?;
            if (rfl & 0xff) as u32 != RTE_RELATION
                || ((rfl >> 16) & 1) != 0
                || ((rfl >> 17) & 1) != 0
                || f2[5] != 0
            {
                continue;
            }
            let fbr = u64_ptr::<c_void>(fw[6]);
            let mut quals: *mut sift_abi::PgList = ptr::null_mut();
            let mut ok = true;
            for i in 0..list_len(fbr)? {
                let cl = u64_ptr::<c_void>(
                    native::restriction_raw((ptr_u64(list_nth(fbr, i)?)) as *mut _)?[0],
                );
                let c = copy_object(cl)?;
                if foreign_walk(c)? || pg_op(8, ptr_u64(c), 0, 0)? != 0 {
                    ok = false;
                    break;
                }
                leaf::change_vars(c, fw[0], 1)?;
                quals = list_append(quals, c)?;
            }
            if !ok {
                continue;
            }
            let fk_att = ((pg_op(10, ptr_u64(fk), 0, 0)? >> 16) & 0xffff) as i16;
            let fk_tm = pg_op(6, ptr_u64(fk), 0, 1)?;
            let mv = native::var_ptr(
                1,
                i64::from(fk_att) as u64,
                u64::from(fk_t),
                fk_tm,
                u64::from(fk_c),
                0,
            )?;
            let te = native::state_ptr(ptr_u64(mv), 8, 1, c"key".as_ptr() as usize as u64, 0)?;
            let qn = if quals.is_null() {
                0
            } else {
                pg_op(7, ptr_u64(quals), 0, 1)?
            };
            let tl = list_append(ptr::null_mut(), te)?;
            let perms = leaf::copy_permissions(root, rte)?;
            if perms != 0 {
                fd_set(rte, FD_RANGETBLENTRY_PERMINFOINDEX, 1);
            }
            let q = native::upper_ptr(15, ptr_u64(rte), perms, qn, ptr_u64(tl), 0, 0, 0)?;
            let sub = native::join_path_ptr(
                9,
                ptr_u64(root),
                ptr_u64(q),
                c"keys".as_ptr() as usize as u64,
                0,
                0,
                0,
                0,
                0,
            )?;
            let kp = native::checked_ptr(
                2,
                ptr_u64(sub),
                core::ptr::null_mut(),
                0,
                core::ptr::null_mut(),
            )?;
            let kpw = native::join_path_raw(2, ptr_u64(kp), 0, 0, 0, 0, 0, 0, 0)?;
            let kp_tot = f64::from_bits(kpw[4]);
            let kp_rows = f64::from_bits(kpw[5]);
            let eq_opr = native::type_cache_raw(u64::from(dk_t))?[5];
            let prm = native::join_path_ptr(
                10,
                ptr_u64(root),
                u64::from(arr),
                u64::from(dk_c),
                0,
                0,
                0,
                0,
                0,
            )?;
            let sa_args = native::expression_ptr(ptr_u64(copy_object(dk)?), 13, ptr_u64(prm))?;
            let sa = native::copy_index_ptr(eq_opr, 2, u64::from(dk_c), ptr_u64(sa_args), 0)?;
            let cond = list_append(
                ptr::null_mut(),
                native::change_ptr(ptr_u64(root), 8, ptr_u64(sa), 0)?,
            )?;
            let rr = native::copy_index_ptr(ptr_u64(jd.rel), 3, ptr_u64(cond), ptr_u64(root), 0)?;
            let jd_rows = f64::from_bits(native::rel_info_raw(jd.rel as *mut _)?[5]);
            let est = native::page_cost_f64(
                0,
                jd_rows.min(kp_rows * jd_rows / ndist).to_bits(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            )?;
            leaf::set_rows(rr, est)?;
            let p = cheapest_index_path(root, rr, jd.path, kp_tot)?;
            if p != jd.path {
                leaf::set_subroot(rr, sub.cast())?;
                s.dim[d].path = p;
            }
        }
        Ok(())
    })
}

pub unsafe extern "C" fn sift_agg_dim_keys_plan(
    root: *mut sift_abi::HostPlannerInfo,
    dim_paths: *const sift_abi::PgList,
) {
    ile_pg_entry!((), {
        for i in 0..list_len(dim_paths.cast())? {
            let path = list_nth(dim_paths.cast(), i)?;
            let rel =
                u64_ptr::<c_void>(native::join_path_raw(2, ptr_u64(path), 0, 0, 0, 0, 0, 0, 0)?[7]);
            let rw = fields::relation(ptr_u64(rel));
            if rw[3] != u64::from(RTE_RELATION) || rw[2] == 0 {
                continue;
            }
            let br = u64_ptr::<c_void>(rw[4]);
            let last_ri = list_nth(br, list_len(br)? - 1)?;
            let cl = u64_ptr::<c_void>(native::restriction_raw(last_ri as *mut _)?[0]);
            let sa_args = u64_ptr::<c_void>(pg_op(27, ptr_u64(cl), 0, 1)?);
            let prm = list_nth(sa_args, 1)?;
            leaf::init_plan(root, rw[2], prm)?;
        }
        Ok(())
    })
}

fn find_tlist_expr(
    tl: *const sift_abi::PgList,
    e: *const c_void,
) -> Result<Option<i32>, SiftError> {
    for i in 0..list_len(tl.cast())? {
        let te = list_nth(tl.cast(), i)?;
        let te_ex = u64_ptr::<c_void>(pg_op(18, ptr_u64(te), 0, 0)?);
        if nodes_equal(te_ex, e)? {
            return Ok(Some(i + 1));
        }
    }
    Ok(None)
}

fn push_key_to_leaves(
    plan: *mut c_void,
    col_idx: i32,
    fact: *const c_void,
    fatt: i16,
) -> Result<bool, SiftError> {
    if plan.is_null() {
        return Ok(false);
    }
    let pw = native::state_raw(ptr_u64(plan), 0, 0, 0, 0)?;
    let tl = u64_ptr::<c_void>(pw[0]);
    if col_idx <= 0 || col_idx > list_len(tl)? {
        return Ok(false);
    }
    let tle = list_nth(tl, col_idx - 1)?;
    let tle_ex = u64_ptr::<c_void>(pg_op(18, ptr_u64(tle), 0, 0)?);
    let lt = u64_ptr::<c_void>(pw[1]);
    let rt = u64_ptr::<c_void>(pw[2]);
    match node_tag(plan)? {
        DIM_TAG_SUBQUERY_SCAN => {
            let sub = native::state_ptr(ptr_u64(plan), 1, 0, 0, 0)?;
            push_key_to_leaves(sub, col_idx, fact, fatt)
        }
        DIM_TAG_AGG | DIM_TAG_UNIQUE | DIM_TAG_SORT | DIM_TAG_MATERIAL | DIM_TAG_LIMIT
        | DIM_TAG_HASH => push_key_to_leaves(lt, col_idx, fact, fatt),
        DIM_TAG_APPEND => {
            let aps = native::state_ptr(ptr_u64(plan), 1, 0, 0, 0)?;
            let mut any = false;
            for i in 0..list_len(aps)? {
                any |= push_key_to_leaves(list_nth(aps, i)?, col_idx, fact, fatt)?;
            }
            Ok(any)
        }
        TAG_HASH_JOIN | TAG_MERGE_JOIN | TAG_NEST_LOOP => {
            let jt = native::state(ptr_u64(plan), 1, 0, 0, 0)?;
            if jt != JOIN_INNER && jt != JOIN_SEMI {
                return Ok(false);
            }
            if node_tag(tle_ex)? == TAG_VAR {
                let vv = pg_op(10, ptr_u64(tle_ex), 0, 0)?;
                let vno = (vv & 0xffff) as u32;
                let vatt = ((vv >> 16) & 0xffff) as i16;
                let (inner_var, outer_var, _) = pg_special_vars();
                if vno == (outer_var & 0xffff) {
                    return push_key_to_leaves(lt, i32::from(vatt), fact, fatt);
                }
                if vno == (inner_var & 0xffff) {
                    return push_key_to_leaves(rt, i32::from(vatt), fact, fatt);
                }
            }
            if !lt.is_null() {
                let ltl = u64_ptr::<c_void>(native::state_raw(ptr_u64(lt), 0, 0, 0, 0)?[0]);
                if let Some(sp) = find_tlist_expr(ltl.cast(), tle_ex)? {
                    return push_key_to_leaves(lt, sp, fact, fatt);
                }
            }
            if !rt.is_null() {
                let rtl = u64_ptr::<c_void>(native::state_raw(ptr_u64(rt), 0, 0, 0, 0)?[0]);
                if let Some(sp) = find_tlist_expr(rtl.cast(), tle_ex)? {
                    return push_key_to_leaves(rt, sp, fact, fatt);
                }
            }
            Ok(false)
        }
        TAG_SEQ_SCAN | TAG_INDEX_SCAN | TAG_INDEX_ONLY_SCAN | DIM_TAG_BITMAP_HEAP_SCAN => {
            let dt = expr_type(tle_ex)?;
            let dc = pg_op(6, ptr_u64(tle_ex), 0, 2)? as u32;
            let mut ex: *mut c_void = ptr::null_mut();
            let sa = fact_key_list(fact, fatt)?;
            if !sa.is_null() {
                let sa_args = u64_ptr::<c_void>(pg_op(27, ptr_u64(sa), 0, 1)?);
                let a0 = list_nth(sa_args, 0)?;
                if dt == pg_op(10, ptr_u64(a0), 0, 1)? as u32
                    && dc == pg_op(10, ptr_u64(a0), 0, 2)? as u32
                {
                    let pair = native::expression_ptr(
                        ptr_u64(copy_object(tle_ex)?),
                        13,
                        ptr_u64(copy_object(list_nth(sa_args, 1)?)?),
                    )?;
                    ex = native::copy_index_ptr(ptr_u64(sa), 0, ptr_u64(pair), 0, 0)?;
                }
            }
            if ex.is_null() {
                let fw = native::rel_info_raw(fact as *mut _)?;
                let fid = fw[0] as u32;
                let fbr = u64_ptr::<c_void>(fw[6]);
                for i in 0..list_len(fbr)? {
                    let cl = u64_ptr::<c_void>(
                        native::restriction_raw((ptr_u64(list_nth(fbr, i)?)) as *mut _)?[0],
                    );
                    let Some((l, r, _, _)) = opexpr_binary(cl)? else {
                        continue;
                    };
                    let (v, k) = if node_tag(l)? == TAG_VAR && node_tag(r)? == TAG_CONST {
                        (l, r)
                    } else if node_tag(r)? == TAG_VAR && node_tag(l)? == TAG_CONST {
                        (r, l)
                    } else {
                        continue;
                    };
                    let vv = pg_op(10, ptr_u64(v), 0, 0)?;
                    let vt = pg_op(10, ptr_u64(v), 0, 1)? as u32;
                    let vc = pg_op(10, ptr_u64(v), 0, 2)? as u32;
                    let opno = pg_op(12, ptr_u64(cl), 0, 0)? as u32;
                    let ic = pg_op(12, ptr_u64(cl), 0, 2)? as u32;
                    if (pg_op(11, ptr_u64(k), 0, 0)? >> 32) != 0
                        || (vv & 0xffff) as u32 != fid
                        || ((vv >> 16) & 0xffff) as i16 != fatt
                        || ((vv >> 32) & 0xffff) != 0
                        || ic != vc
                        || dt != vt
                        || dc != vc
                        || opno != native::type_cache_raw(u64::from(vt))?[5] as u32
                    {
                        continue;
                    }
                    let pair = native::expression_ptr(
                        ptr_u64(copy_object(tle_ex)?),
                        13,
                        ptr_u64(copy_object(k)?),
                    )?;
                    ex = native::copy_index_ptr(ptr_u64(cl), 1, ptr_u64(pair), 0, 0)?;
                    break;
                }
            }
            if ex.is_null() {
                return Ok(false);
            }
            leaf::append_qual(plan, ex)?;
            Ok(true)
        }
        _ => {
            if lt.is_null() {
                return Ok(false);
            }
            let ltl = u64_ptr::<c_void>(native::state_raw(ptr_u64(lt), 0, 0, 0, 0)?[0]);
            if let Some(sp) = find_tlist_expr(ltl.cast(), tle_ex)? {
                return push_key_to_leaves(lt, sp, fact, fatt);
            }
            Ok(false)
        }
    }
}

pub unsafe extern "C" fn sift_agg_dim_keys_filter(
    root: *mut sift_abi::HostPlannerInfo,
    fact_oid: u32,
    x: *const CSiftAggExt,
    custom_plans: *mut sift_abi::PgList,
) {
    ile_pg_entry!((), {
        let mut toid = if fact_oid != 0 {
            leaf::index_relation(fact_oid)? as u32
        } else {
            0
        };
        if toid == 0 {
            toid = fact_oid;
        }
        let mut fact: *const c_void = ptr::null();
        if toid != 0 {
            let rw = native::planner_raw(root as *mut _)?;
            let arr = u64_ptr::<*mut c_void>(rw[4]);
            let sz = rw[5] as usize;
            for rti in 1..sz {
                // SAFETY: `rti < simple_rel_array_size`.
                let rel = unsafe { *arr.add(rti) };
                if rel.is_null() {
                    continue;
                }
                let rmeta = fields::relation(ptr_u64(rel));
                if rmeta[0] == RELOPT_BASEREL && rmeta[3] == u64::from(RTE_RELATION) {
                    let rte = native::rte_ptr(root as *mut _, rti as u64)?;
                    if pg_op(22, ptr_u64(rte), 0, 2)? as u32 == toid {
                        fact = rel;
                        break;
                    }
                }
            }
        }
        if fact.is_null() {
            return Ok(());
        }
        // SAFETY: caller provides valid `x`.
        let ex = unsafe { &*x };
        let nd = ex.ndims.clamp(0, 16) as usize;
        let np = list_len(custom_plans.cast())?;
        for d in 0..(np.max(0) as usize).min(nd) {
            let plan = list_nth(custom_plans.cast(), d as i32)?;
            let xd = &ex.dim[d];
            if (xd.mode != SAGG_J_SEMI_EQUI && xd.mode != SAGG_J_INNER_EQUI) || xd.probed {
                continue;
            }
            for k in 0..(xd.nkeys.clamp(0, 8) as usize) {
                if xd.fsrc[k] != SAGG_SRC_ATTR
                    || xd.kx[k] != 0
                    || (xd.null_safe & (1u32 << k)) != 0
                    || xd.fatt[k] <= 0
                    || fact_oid == 0
                {
                    continue;
                }
                let mut fatt = xd.fatt[k] as i16;
                if leaf::relation_kind(u64::from(fact_oid))? == u64::from(RELKIND_INDEX) {
                    let idx = native::close_ptr(2, u64::from(fact_oid), 0)?;
                    let im = native::relation_raw(15, ptr_u64(idx), 0)?;
                    let natts = im[2] as i32;
                    fatt = if xd.fatt[k] <= natts {
                        // SAFETY: `xd.fatt[k] - 1 < indnatts`.
                        unsafe { *u64_ptr::<i16>(im[4]).add((xd.fatt[k] - 1) as usize) }
                    } else {
                        0
                    };
                    leaf::close_index(idx, 0)?;
                }
                if fatt > 0 {
                    let _ = push_key_to_leaves(plan, i32::from(xd.kcol[k]), fact, fatt)?;
                }
            }
        }
        Ok(())
    })
}
