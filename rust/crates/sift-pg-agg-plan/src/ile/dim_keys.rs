use super::native;
use super::safety::{index_complete_impl, rel_security_ok_impl};
use crate::abi::consts::{
    BMS_SINGLETON, JOIN_SEMI, PARAM_EXTERN, RELKIND_MATVIEW, RELKIND_RELATION, RELOPT_BASEREL,
    RTE_RELATION, SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI, SAGG_SRC_ATTR,
};
use crate::abi::consts::{BTREE_AM_OID, RELKIND_INDEX};
use crate::hooks::pg_fields;
use crate::hooks::pg_special_vars;
use crate::hooks::{
    sift_rs_dim_key_path_cost, sift_rs_dim_sample_cutoff, sift_rs_dim_sample_params,
};
use crate::ile::leaf;
use crate::ile::pg::{
    TAG_ALT_SUBPLAN, TAG_BITMAP_HEAP_PATH, TAG_CONST, TAG_INDEX_ONLY_SCAN, TAG_INDEX_PATH,
    TAG_INDEX_SCAN, TAG_PARAM, TAG_PLACEHOLDER_VAR, TAG_SEQ_SCAN, TAG_SUBPLAN, TAG_VAR,
    children_of, copy_object, expr_type, list_append, list_concat, list_len, list_nth, node_tag,
    nodes_equal, opexpr_binary, pg_globals, saop_or_binary, u64_ptr,
};
use crate::ile_pg_entry;
use crate::plan::abi::join::{CSiftAggJoinDim, CSiftAggJoinShape};
use crate::plan::abi::star::SAGG_J_ANTI_EQUI;
use crate::plan::consts::JOIN_INNER;
use crate::plan::host::client::{bitmap, fd_set};
use crate::plan::host::fields::FD_RANGETBLENTRY_PERMINFOINDEX;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::BTEQUAL_STRATEGY_NUMBER;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggExt;
use sift_pg_agg_exec::shared::fields;
use sift_pg_base::abi::consts::SAGG_J_SEMI_EQUI;
use sift_pg_core::sys::crt::host_cb as native_ast;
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
fn fact_key_list(
    fact: *const sift_abi::PgNode,
    attno: i16,
) -> Result<*const sift_abi::PgNode, SiftError> {
    let fw = native::rel_info_raw(fact as *mut _)?;
    let fact_id = fw[0] as u32;
    let br = u64_ptr::<c_void>(fw[6]);
    for i in 0..list_len(br.cast_const().cast())? {
        let cl = u64_ptr::<sift_abi::PgNode>(
            native::restriction_raw(list_nth(br.cast_const().cast(), i)?)?[0],
        );
        let Some((v, arr, sa_opno, ic)) = saop_or_binary(cl.cast_const().cast())? else {
            continue;
        };
        if node_tag(v)? != TAG_VAR {
            continue;
        }
        let arr_ok = match node_tag(arr)? {
            TAG_CONST => (pg_fields::const_info(arr.cast()) >> 32) == 0,
            TAG_PARAM => (native_ast::param(arr.cast()) & 0xff) as u32 == PARAM_EXTERN,
            _ => false,
        };
        if !arr_ok {
            continue;
        }
        let vv = pg_fields::var_info(v.cast());
        let vt = pg_fields::var_type(v.cast()) as u32;
        let vc = pg_fields::var_collation(v.cast()) as u32;
        if (vv & 0xffff) as u32 == fact_id
            && ((vv >> 16) & 0xffff) as i16 == attno
            && ((vv >> 32) & 0xffff) == 0
            && ic == vc
            && sa_opno == native::type_cache_raw(u64::from(vt))?[5] as u32
        {
            return Ok(cl.cast_const().cast());
        }
    }
    Ok(ptr::null())
}
fn serial_plan(p: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let pw = native::join_path_raw(2, p.cast_mut(), 0, 0, 0, 0, 0, 0, 0)?;
    Ok((pw[0] & 3) == 0)
}
fn cheapest_index_path(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::PgNode,
    best: *mut sift_abi::PgNode,
    extra: f64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut found = best;
    let bw = native::join_path_raw(2, best, 0, 0, 0, 0, 0, 0, 0)?;
    let mut cost = f64::from_bits(bw[4]);
    let g = pg_globals()?;
    let pg17_all_dis =
        (bw[0] & 4) != 0 && !g.enable_indexscan && !g.enable_bitmapscan && !g.enable_indexonlyscan;
    let used_pg17_dis =
        native::join_path_bool(3, root, rel, u64::from(pg17_all_dis), 0, 0, 0, 0, 0)?;
    if used_pg17_dis {
        cost = f64::from_bits(bw[2]);
    }
    let plist = u64_ptr::<c_void>(native::join_path_raw(0, rel, 0, 0, 0, 0, 0, 0, 0)?[2]);
    for i in 0..list_len(plist.cast_const().cast())? {
        let p = list_nth(plist.cast_const().cast(), i)?;
        let pw = native::join_path_raw(2, p, 0, 0, 0, 0, 0, 0, 0)?;
        let p_cost = f64::from_bits(pw[4]);
        if (pw[0] & 3) == 0 && (!serial_plan(found)? || p_cost + extra < cost) {
            found = p;
            cost = p_cost + extra;
        }
    }
    if found != best {
        let fw = native::join_path_raw(2, found, 0, 0, 0, 0, 0, 0, 0)?;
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
    let rfl = native_ast::rte_flags(rte.cast())?;
    Ok((rfl & 0xff) as u32 == RTE_RELATION && ((rfl >> 16) & 1) == 0)
}
pub unsafe fn sift_agg_dim_path(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *const c_void,
    dim: *mut sift_abi::HostRelOptInfo,
    mode: u32,
    nkeys: c_int,
    probe_attno: *const i16,
    key: *const *const c_void,
) -> Result<*mut c_void, sift_host::SiftError> {
    {
        let d2 = native::join_path_raw(0, dim, 0, 0, 0, 0, 0, 0, 0)?;
        let mut best = u64_ptr::<c_void>(d2[4]);
        let plist = u64_ptr::<c_void>(d2[2]);
        for i in 0..list_len(plist.cast_const().cast())? {
            let p = list_nth(plist.cast_const().cast(), i)?;
            let pw = native::join_path_raw(2, p, 0, 0, 0, 0, 0, 0, 0)?;
            let b_cost = f64::from_bits(native::join_path_raw(2, best, 0, 0, 0, 0, 0, 0, 0)?[4]);
            if (pw[0] & 3) == 0
                && (!serial_plan(best.cast_const().cast())? || f64::from_bits(pw[4]) < b_cost)
            {
                best = p.cast();
            }
        }
        let dw = native::rel_info_raw(dim as *mut _)?;
        let rte = native::rte_ptr(root as *mut _, dw[0])?;
        let rfl = native_ast::rte_flags(rte.cast())?;
        if node_tag(best.cast_const().cast())? == TAG_INDEX_PATH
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
            let seq = native::join_path_ptr(4, root, dim, 0, 0, 0, 0, 0, 0)?;
            if (leaf::compare_costs(seq, best.cast_const().cast())? as i64) < 0 {
                best = seq.cast();
            }
        }
        if native::scan_cost_bool(10, best, ptr::null_mut(), 0, 0, 0, 0)?
            || !indexed_tbl(root, dim)?
            || !matches!(
                mode,
                SAGG_J_INNER_EQUI | SAGG_J_LEFT_EQUI | SAGG_J_SEMI_EQUI | SAGG_J_ANTI_EQUI
            )
        {
            return Ok(best);
        }
        let g = pg_globals()?;
        let mut conds: *mut PgList = ptr::null_mut();
        for k in 0..(nkeys.max(0) as usize) {
            let (pa, kk) = unsafe { (*probe_attno.add(k), *key.add(k)) };
            if pa == 0 {
                continue;
            }
            let sa = fact_key_list(fact.cast(), pa)?;
            if sa.is_null() {
                continue;
            }
            let sa_args = u64_ptr::<sift_abi::PgNode>(native_ast::scalar_args(sa.cast()));
            let col = list_nth(sa_args.cast_const().cast(), 0)?;
            let arr_node = list_nth(sa_args.cast_const().cast(), 1)?;
            if pg_fields::var_type(kk.cast()) != pg_fields::var_type(col.cast())
                || pg_fields::var_collation(kk.cast()) != pg_fields::var_collation(col.cast())
            {
                continue;
            }
            let pair = native::expression_ptr(copy_object(kk.cast())?, 13, arr_node)?;
            let c = native::copy_index_ptr(sa.cast_mut(), 0, pair, ptr::null_mut(), 0)?;
            let cond = native::change_ptr(root, 8, c, 0)?;
            if node_tag(arr_node)? == TAG_PARAM {
                conds = list_append(conds, cond)?;
                continue;
            }
            let arr_d = leaf::constant_value(arr_node)?;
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
                let relid = pg_fields::relid(rte.cast()) as u32;
                let cutoff = sift_rs_dim_sample_cutoff(f64::from_bits(dw[4]));
                let ixs = u64_ptr::<c_void>(native::rel_paths_raw(dim as *mut _)?[0]);
                let kk_att = ((pg_fields::var_info(kk.cast()) >> 16) & 0xffff) as i16;
                let kk_coll = pg_fields::var_collation(kk.cast()) as u32;
                let sa_opno = native_ast::scalar_op(sa.cast()) as u32;
                let sa_coll = native_ast::scalar_collation(sa.cast()) as u32;
                for i in 0..list_len(ixs.cast_const().cast())? {
                    let ix = list_nth(ixs.cast_const().cast(), i)?;
                    let ix3 = native::index_info_raw(ix as *mut _)?;
                    let ix5 = native::join_path_raw(1, ix, 0, 0, 0, 0, 0, 0, 0)?;
                    if ix3[0] != u64::from(BTREE_AM_OID) || !index_complete_impl(ix)? {
                        continue;
                    }
                    let (ic0, opf0) = unsafe { (*u64_ptr::<u32>(ix5[5]), *u64_ptr::<u32>(ix5[4])) };
                    if (ix3[3] as i64 as i16) != kk_att
                        || ic0 != kk_coll
                        || native_ast::strategy(u32::from(sa_opno), u32::from(opf0))? as i32
                            != BTEQUAL_STRATEGY_NUMBER
                    {
                        continue;
                    }
                    let is_uniq_1 = (ix5[0] & 1) != 0 && ix5[1] == 1;
                    let entries = if count > 0 && !is_uniq_1 {
                        let (mut samples, mut lim) = (0i32, 0.0f64);
                        sift_rs_dim_sample_params(count, cutoff, &mut samples, &mut lim);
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
                        let ipw =
                            native::copy_index_raw(ix, 4, cond, root.cast(), entries.to_bits())?;
                        let ip = u64_ptr::<c_void>(ipw[0]);
                        let per_tup = f64::from_bits(ipw[1]);
                        let pinfo = native::join_path_raw(2, ip, 0, 0, 0, 0, 0, 0, 0)?;
                        let ix_rel_pages = native::rel_info_raw((ix5[6]) as *mut _)?[1] as u32;
                        let cold = crate::plan::pb::core::sift_agg_cold_share(f64::from(
                            ix_rel_pages + (ix3[2] as u32),
                        ));
                        let new_tot = sift_rs_dim_key_path_cost(
                            f64::from_bits(pinfo[1]),
                            f64::from_bits(pinfo[4]),
                            entries,
                            g.cpu_tuple_cost,
                            per_tup,
                            cold,
                        );
                        leaf::path_cost(ip.cast_const().cast(), f64::from_bits(pinfo[1]), new_tot)?;
                        if new_tot < native::scan_cost_f64(5, 5, root.cast(), best, 0, 0, 0)? {
                            best = ip;
                        }
                    }
                }
            }
        }
        if conds.is_null() {
            return Ok(best);
        }
        let rr = native::copy_index_ptr(dim, 3, conds, root.cast(), 0)?;
        (cheapest_index_path(root, rr, best.cast(), 0.0)).map(|p| p.cast())
    }
}
fn foreign_walk(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    match node_tag(n)? {
        TAG_PARAM => return Ok((native_ast::param(n.cast()) & 0xff) as u32 != PARAM_EXTERN),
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
    let v = native::plain_var_ptr(jd.probe[0].cast_mut().cast())?;
    if v.is_null() {
        return Ok(false);
    }
    let fact_id = native::rel_info_raw(sh.fact as *mut _)?[0] as u32;
    Ok((pg_fields::var_info(v.cast()) & 0xffff) as u32 == fact_id)
}
fn nloops(
    root: *mut sift_abi::HostPlannerInfo,
    jr: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
    i: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let first = native::join_path_ptr(7, root, jr, o, i, 0, 0, 0, 0)?;
    let mut j = list_append(ptr::null_mut(), first)?;
    let o_par = native::join_path_raw(2, o, 0, 0, 0, 0, 0, 0, 0)?[7];
    let o_relids = native::join_path_raw(0, o_par, 0, 0, 0, 0, 0, 0, 0)?[7];
    let i_par = native::join_path_raw(2, i, 0, 0, 0, 0, 0, 0, 0)?[7];
    let i_plist = u64_ptr::<c_void>(native::join_path_raw(0, i_par, 0, 0, 0, 0, 0, 0, 0)?[2]);
    for k in 0..list_len(i_plist.cast_const().cast())? {
        let p = list_nth(i_plist.cast_const().cast(), k)?;
        let pw = native::join_path_raw(2, p, 0, 0, 0, 0, 0, 0, 0)?;
        if (pw[0] & 1) != 0
            && matches!(node_tag(p)?, TAG_INDEX_PATH | TAG_BITMAP_HEAP_PATH)
            && native::expression_bool(pw[6] as usize as *mut sift_abi::PgNode, 7, o_relids)?
        {
            let nl = native::join_path_ptr(7, root, jr, o, p, 0, 0, 0, 0)?;
            j = list_append(j, nl)?;
        }
    }
    Ok(j.cast())
}
pub unsafe fn sift_agg_dim_join_paths(
    root: *mut sift_abi::HostPlannerInfo,
    jrel: *mut sift_abi::HostRelOptInfo,
    a: *mut c_void,
    b: *mut c_void,
    inner: bool,
) -> Result<*mut PgList, sift_host::SiftError> {
    {
        let mut ps: *mut PgList = ptr::null_mut();
        let plist = u64_ptr::<c_void>(native::join_path_raw(0, jrel, 0, 0, 0, 0, 0, 0, 0)?[2]);
        for i in 0..list_len(plist.cast_const().cast())? {
            let p = list_nth(plist.cast_const().cast(), i)?;
            if (native::join_path_raw(2, p, 0, 0, 0, 0, 0, 0, 0)?[0] & 1) == 0 {
                ps = list_append(ps, p)?;
            }
        }
        if !inner || !native::scan_cost_bool(11, jrel, ptr::null_mut(), 0, 0, 0, 0)? {
            return Ok(ps);
        }
        let ab = nloops(root, jrel.cast(), a.cast(), b.cast())?;
        let ba = nloops(root, jrel.cast(), b.cast(), a.cast())?;
        list_concat(ps, list_concat(ab.cast(), ba.cast())?)
    }
}
pub unsafe fn sift_agg_dim_keys_join(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *mut CSiftAggJoinShape,
) -> Result<(), sift_host::SiftError> {
    {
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
                || native::join_path_raw(2, jd.path, 0, 0, 0, 0, 0, 0, 0)?[7] as usize
                    as *mut sift_abi::PgNode
                    != jd.rel.cast()
                || native::scan_cost_bool(10, jd.path, ptr::null_mut(), 0, 0, 0, 0)?
                || !indexed_tbl(root, jd.rel.cast())?
            {
                continue;
            }
            let probe = native::plain_var_ptr(jd.probe[0].cast_mut().cast())?;
            let probe_att = ((pg_fields::var_info(probe.cast()) >> 16) & 0xffff) as i16;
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
                    let ep = native::plain_var_ptr(je.probe[0].cast_mut().cast())?;
                    let e_att = ((pg_fields::var_info(ep.cast()) >> 16) & 0xffff) as i16;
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
            let dk_t = pg_fields::var_type(dk.cast()) as u32;
            let dk_c = pg_fields::var_collation(dk.cast()) as u32;
            let fk_t = pg_fields::var_type(fk.cast()) as u32;
            let fk_c = pg_fields::var_collation(fk.cast()) as u32;
            let arr = native_ast::array_type(u32::from(dk_t))? as u32;
            let ndist = native::distinct_f64(root as *mut _, dk as *mut _, (0) != 0, false)?;
            if arr == 0 || fk_t != dk_t || fk_c != dk_c || best_rows > ndist * 0.5 {
                continue;
            }
            let fw = native::rel_info_raw(from as *mut _)?;
            let f2 = native::join_path_raw(0, from, 0, 0, 0, 0, 0, 0, 0)?;
            let rte = copy_object(native::rte_ptr(root as *mut _, fw[0])?)?;
            let rfl = native_ast::rte_flags(rte.cast())?;
            if (rfl & 0xff) as u32 != RTE_RELATION
                || ((rfl >> 16) & 1) != 0
                || ((rfl >> 17) & 1) != 0
                || f2[5] != 0
            {
                continue;
            }
            let fbr = u64_ptr::<c_void>(fw[6]);
            let mut quals: *mut PgList = ptr::null_mut();
            let mut ok = true;
            for i in 0..list_len(fbr.cast_const().cast())? {
                let cl = u64_ptr::<c_void>(
                    native::restriction_raw(list_nth(fbr.cast_const().cast(), i)?)?[0],
                );
                let c = copy_object(cl.cast_const().cast())?;
                if foreign_walk(c)? || native_ast::volatile(c.cast())? != 0 {
                    ok = false;
                    break;
                }
                leaf::change_vars(c, fw[0], 1)?;
                quals = list_append(quals, c)?;
            }
            if !ok {
                continue;
            }
            let fk_att = ((pg_fields::var_info(fk.cast()) >> 16) & 0xffff) as i16;
            let fk_tm = native_ast::typmod(fk.cast())?;
            let mv = native::var_ptr(
                1,
                i64::from(fk_att) as u64,
                u64::from(fk_t),
                fk_tm,
                u64::from(fk_c),
                0,
            )?;
            let te = native::state_ptr(mv, 8, 1, c"key".as_ptr().cast_mut().cast(), 0)?;
            let qn = if quals.is_null() {
                0
            } else {
                native_ast::explicit(quals.cast())?
            };
            let tl = list_append(ptr::null_mut(), te)?;
            let perms = leaf::copy_permissions(root, rte)?;
            if perms != 0 {
                fd_set(rte, FD_RANGETBLENTRY_PERMINFOINDEX, 1);
            }
            let q = native::upper_ptr(15, rte, perms, qn, tl, 0, 0, 0)?;
            let sub = native::join_path_ptr(
                9,
                root,
                q,
                c"keys".as_ptr().cast_mut().cast::<c_void>(),
                0,
                0,
                0,
                0,
                0,
            )?;
            let kp =
                native::checked_ptr(2, sub, ptr::null_mut(), ptr::null_mut(), ptr::null_mut())?;
            let kpw = native::join_path_raw(2, kp, 0, 0, 0, 0, 0, 0, 0)?;
            let kp_tot = f64::from_bits(kpw[4]);
            let kp_rows = f64::from_bits(kpw[5]);
            let eq_opr =
                native::type_cache_raw(u64::from(dk_t))?[5] as usize as *mut sift_abi::PgNode;
            let prm =
                native::join_path_ptr(10, root, u64::from(arr), u64::from(dk_c), 0, 0, 0, 0, 0)?;
            let sa_args = native::expression_ptr(copy_object(dk.cast())?, 13, prm)?;
            let sa = native::copy_index_ptr(eq_opr, 2, u64::from(dk_c), sa_args, 0)?;
            let cond = list_append(ptr::null_mut(), native::change_ptr(root, 8, sa, 0)?)?;
            let rr = native::copy_index_ptr(jd.rel, 3, cond, root.cast(), 0)?;
            let jd_rows = f64::from_bits(native::rel_info_raw(jd.rel as *mut _)?[5]);
            let est = native::clamp_rows(jd_rows.min(kp_rows * jd_rows / ndist));
            leaf::set_rows(rr, est)?;
            let p = cheapest_index_path(root, rr, jd.path.cast(), kp_tot)?;
            if p != jd.path.cast() {
                leaf::set_subroot(rr, sub.cast())?;
                s.dim[d].path = p.cast();
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_agg_dim_keys_plan(
    root: *mut sift_abi::HostPlannerInfo,
    dim_paths: *const PgList,
) -> Result<(), sift_host::SiftError> {
    {
        for i in 0..list_len(dim_paths.cast())? {
            let path = list_nth(dim_paths.cast(), i)?;
            let rel = u64_ptr::<c_void>(native::join_path_raw(2, path, 0, 0, 0, 0, 0, 0, 0)?[7]);
            let rw = fields::relation((rel).cast());
            if rw[3] != u64::from(RTE_RELATION) || rw[2] == 0 {
                continue;
            }
            let br = u64_ptr::<c_void>(rw[4]);
            let last_ri = list_nth(
                br.cast_const().cast(),
                list_len(br.cast_const().cast())? - 1,
            )?;
            let cl = u64_ptr::<c_void>(native::restriction_raw(last_ri as *mut _)?[0]);
            let sa_args = u64_ptr::<sift_abi::PgNode>(native_ast::scalar_args(cl.cast()));
            let prm = list_nth(sa_args.cast_const().cast(), 1)?;
            leaf::init_plan(root, rw[2], prm)?;
        }
        Ok(())
    }
}
fn find_tlist_expr(
    tl: *const PgList,
    e: *const sift_abi::PgNode,
) -> Result<Option<i32>, SiftError> {
    for i in 0..list_len(tl.cast())? {
        let te = list_nth(tl.cast(), i)?;
        let te_ex = pg_fields::target_expr(te.cast()).cast::<c_void>();
        if nodes_equal(te_ex.cast_const().cast(), e)? {
            return Ok(Some(i + 1));
        }
    }
    Ok(None)
}
fn push_key_to_leaves(
    plan: *mut sift_abi::PgNode,
    col_idx: i32,
    fact: *const sift_abi::PgNode,
    fatt: i16,
) -> Result<bool, SiftError> {
    if plan.is_null() {
        return Ok(false);
    }
    let pw = native::state_raw(plan, 0, 0, ptr::null_mut(), 0)?;
    let tl = u64_ptr::<c_void>(pw[0]);
    if col_idx <= 0 || col_idx > list_len(tl.cast_const().cast())? {
        return Ok(false);
    }
    let tle = list_nth(tl.cast_const().cast(), col_idx - 1)?;
    let tle_ex = pg_fields::target_expr(tle.cast()).cast::<c_void>();
    let lt = u64_ptr::<c_void>(pw[1]);
    let rt = u64_ptr::<c_void>(pw[2]);
    match node_tag(plan)? {
        DIM_TAG_SUBQUERY_SCAN => {
            let sub = native::state_ptr(plan, 1, 0, ptr::null_mut(), 0)?;
            push_key_to_leaves(sub, col_idx, fact, fatt)
        }
        DIM_TAG_AGG | DIM_TAG_UNIQUE | DIM_TAG_SORT | DIM_TAG_MATERIAL | DIM_TAG_LIMIT
        | DIM_TAG_HASH => push_key_to_leaves(lt.cast(), col_idx, fact, fatt),
        DIM_TAG_APPEND => {
            let aps = native::state_ptr(plan, 1, 0, ptr::null_mut(), 0)?;
            let mut any = false;
            for i in 0..list_len(aps)? {
                any |= push_key_to_leaves(list_nth(aps, i)?, col_idx, fact, fatt)?;
            }
            Ok(any)
        }
        TAG_HASH_JOIN | TAG_MERGE_JOIN | TAG_NEST_LOOP => {
            let jt = native::state(plan, 1, 0, ptr::null_mut(), 0)?;
            if jt != JOIN_INNER && jt != JOIN_SEMI {
                return Ok(false);
            }
            if node_tag(tle_ex.cast_const().cast())? == TAG_VAR {
                let vv = pg_fields::var_info(tle_ex.cast());
                let vno = (vv & 0xffff) as u32;
                let vatt = ((vv >> 16) & 0xffff) as i16;
                let (inner_var, outer_var, _) = pg_special_vars();
                if vno == (outer_var & 0xffff) {
                    return push_key_to_leaves(lt.cast(), i32::from(vatt), fact, fatt);
                }
                if vno == (inner_var & 0xffff) {
                    return push_key_to_leaves(rt.cast(), i32::from(vatt), fact, fatt);
                }
            }
            if !lt.is_null() {
                let ltl = u64_ptr::<sift_abi::PgNode>(
                    native::state_raw(lt.cast(), 0, 0, ptr::null_mut(), 0)?[0],
                );
                if let Some(sp) = find_tlist_expr(ltl.cast(), tle_ex.cast_const().cast())? {
                    return push_key_to_leaves(lt.cast(), sp, fact, fatt);
                }
            }
            if !rt.is_null() {
                let rtl = u64_ptr::<sift_abi::PgNode>(
                    native::state_raw(rt.cast(), 0, 0, ptr::null_mut(), 0)?[0],
                );
                if let Some(sp) = find_tlist_expr(rtl.cast(), tle_ex.cast_const().cast())? {
                    return push_key_to_leaves(rt.cast(), sp, fact, fatt);
                }
            }
            Ok(false)
        }
        TAG_SEQ_SCAN | TAG_INDEX_SCAN | TAG_INDEX_ONLY_SCAN | DIM_TAG_BITMAP_HEAP_SCAN => {
            let dt = expr_type(tle_ex.cast_const().cast())?;
            let dc = native_ast::collation(tle_ex.cast())? as u32;
            let mut ex: *mut sift_abi::PgNode = ptr::null_mut();
            let sa = fact_key_list(fact, fatt)?;
            if !sa.is_null() {
                let sa_args = u64_ptr::<sift_abi::PgNode>(native_ast::scalar_args(sa.cast()));
                let a0 = list_nth(sa_args.cast_const().cast(), 0)?;
                if dt == pg_fields::var_type(a0.cast()) as u32
                    && dc == pg_fields::var_collation(a0.cast()) as u32
                {
                    let pair = native::expression_ptr(
                        copy_object(tle_ex.cast_const().cast())?,
                        13,
                        copy_object(list_nth(sa_args.cast_const().cast(), 1)?)?,
                    )?;
                    ex = native::copy_index_ptr(sa.cast_mut(), 0, pair, ptr::null_mut(), 0)?;
                }
            }
            if ex.is_null() {
                let fw = native::rel_info_raw(fact as *mut _)?;
                let fid = fw[0] as u32;
                let fbr = u64_ptr::<c_void>(fw[6]);
                for i in 0..list_len(fbr.cast_const().cast())? {
                    let cl = u64_ptr::<c_void>(
                        native::restriction_raw(list_nth(fbr.cast_const().cast(), i)?)?[0],
                    );
                    let Some((l, r, _, _)) = opexpr_binary(cl.cast_const().cast())? else {
                        continue;
                    };
                    let (v, k) = if node_tag(l)? == TAG_VAR && node_tag(r)? == TAG_CONST {
                        (l, r)
                    } else if node_tag(r)? == TAG_VAR && node_tag(l)? == TAG_CONST {
                        (r, l)
                    } else {
                        continue;
                    };
                    let vv = pg_fields::var_info(v.cast());
                    let vt = pg_fields::var_type(v.cast()) as u32;
                    let vc = pg_fields::var_collation(v.cast()) as u32;
                    let opno = pg_fields::operator(cl.cast()) as u32;
                    let ic = pg_fields::op_collation(cl.cast()) as u32;
                    if (pg_fields::const_info(k.cast()) >> 32) != 0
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
                        copy_object(tle_ex.cast_const().cast())?,
                        13,
                        copy_object(k)?,
                    )?;
                    ex = native::copy_index_ptr(cl, 1, pair, ptr::null_mut(), 0)?;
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
            let ltl = u64_ptr::<sift_abi::PgNode>(
                native::state_raw(lt.cast(), 0, 0, ptr::null_mut(), 0)?[0],
            );
            if let Some(sp) = find_tlist_expr(ltl.cast(), tle_ex.cast_const().cast())? {
                return push_key_to_leaves(lt.cast(), sp, fact, fatt);
            }
            Ok(false)
        }
    }
}
pub unsafe extern "C" fn sift_agg_dim_keys_filter(
    root: *mut sift_abi::HostPlannerInfo,
    fact_oid: u32,
    x: *const CSiftAggExt,
    custom_plans: *mut PgList,
) {
    unsafe {
        ile_pg_entry!((), {
            let mut toid = if fact_oid != 0 {
                leaf::index_relation(fact_oid)? as u32
            } else {
                0
            };
            if toid == 0 {
                toid = fact_oid;
            }
            let mut fact: *const sift_abi::PgNode = ptr::null();
            if toid != 0 {
                let rw = native::planner_raw(root as *mut _)?;
                let arr = u64_ptr::<*mut sift_abi::PgNode>(rw[4]);
                let sz = rw[5] as usize;
                for rti in 1..sz {
                    let rel = *arr.add(rti);
                    if rel.is_null() {
                        continue;
                    }
                    let rmeta = fields::relation((rel).cast());
                    if rmeta[0] == RELOPT_BASEREL && rmeta[3] == u64::from(RTE_RELATION) {
                        let rte = native::rte_ptr(root as *mut _, rti as u64)?;
                        if pg_fields::relid(rte.cast()) as u32 == toid {
                            fact = rel;
                            break;
                        }
                    }
                }
            }
            if fact.is_null() {
                return Ok(());
            }
            let ex = &*x;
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
                        let im = native::relation_raw(15, idx, 0)?;
                        let natts = im[2] as i32;
                        fatt = if xd.fatt[k] <= natts {
                            *u64_ptr::<i16>(im[4]).add((xd.fatt[k] - 1) as usize)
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
}
