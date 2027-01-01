use super::*;
use crate::ile::{host_spec, safety, unique_key};
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, list_length, list_node};
use crate::plan::host::inlines::scalar_array;
use crate::plan::host::snapshot;
use crate::plan::host::{invoke, pg};
use core::ffi::c_void;
use sift_pg_base::pg::pg_try_call;
pub unsafe fn is_score_expr(a0: *mut sift_abi::PgNode, a1: u64) -> Result<u64, SiftError> {
    let mut im = false;
    let ok = u64::from(unsafe { pg_try_call(|| sift_is_score_expr(a0.cast(), a1 as u32, (&raw mut im).cast())) }?);
    Ok(ok | (u64::from(im) << 1))
}
pub fn target_member(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let ap = pg::target_member(a1, a0)?;
    Ok(u64::from(!ap.is_null()))
}
pub fn copy(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut l = a0;
    let cp = pg::ast_copy(a1)?;
    let _ = crate::plan::host::inlines::sift_agg_tlist_add(&mut l, cp, ptr::null_mut(), false)?;
    Ok(l)
}
pub fn planner_settings(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: u64,
    a5: u64,
    f: &mut [f64; 4],
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let g0 = snapshot::planner_settings();
        let g6 = snapshot::path_settings();
        let ra = pg::planner_rte(a0.cast(), read::relopt_relid(a1))?;
        let rte = ra;
        let sq = fd_ptr(rte.cast_const().cast(), FD_RANGETBLENTRY_SECURITYQUALS);
        let sb = fd_get(rte.cast_const().cast(), FD_RANGETBLENTRY_SECURITY_BARRIER);
        let parse = fd_ptr(a0, FD_PLANNERINFO_PARSE);
        let glob = fd_ptr(a0, FD_PLANNERINFO_GLOB);
        let pmok = fd_get(glob, FD_PLANNERGLOBAL_PARALLELMODEOK) != 0;
        let hrs = fd_get(parse, FD_QUERY_HASROWSECURITY) != 0;
        let cpar = fd_get(a1, FD_RELOPTINFO_CONSIDER_PARALLEL) != 0;
        let spar = (g0.flags & (1 << 4)) != 0;
        let ps_ok = |n: u64| -> Result<bool, SiftError> {
            let p = pg::parallel_safe(a0, u2p(n))?;
            Ok(p != 0)
        };
        let oex = fd_get(field_pointer(a2, FD_RELOPTINFO_RELTARGET), FD_PATHTARGET_EXPRS);
        let [_, sp, _, _, _] = hyb_scratch_ptrs(a3)?;
        let cd = u64::from(unsafe { sift_agg_par_count_distinct(sp.cast()) });
        let nk = fd_get(sp, FD_SIFTAGGSPEC_NKEYS);
        let ns = fd_get(sp, FD_SIFTAGGSPEC_NSETS);
        let lk = fd_get(sp, FD_SIFTAGGSPEC_LOCK_K);
        let ext = fd_ptr(sp, FD_SIFTAGGSPEC_EXT);
        let ex_fl = (g0.flags & (1 << 3)) != 0;
        // SAFETY: `sp` is a live `CSiftAggSpec` from `hyb_scratch_ptrs`.
        let sp_ref = unsafe { &*sp.cast() };
        let par_sp = (lk as i64) <= 0
            && ext.is_null()
            && crate::plan::expr::compile::spec_serial_why(a0.cast(), sp_ref)?.is_null()
            && !(ex_fl && crate::plan::expr::compile::has_float_sum_avg(sp_ref)?)
            && unsafe { sift_agg_par_distinct_why(sp.cast()) }.is_null();
        let ok = g0.max_workers > 0
            && spar
            && cpar
            && pmok
            && !hrs
            && sq.is_null()
            && sb == 0
            && par_sp
            && ps_ok(a4)?
            && ps_ok(oex)?
            && ps_ok(a5)?;
        out[1..3].copy_from_slice(&[g0.min_rows as u64, cd | ((nk as u32 as u64) << 16) | ((ns as u32 as u64) << 32)]);
        f[0] = g0.setup_cost;
        f[1] = g0.tuple_cost;
        f[2] = g6.parallel_cost;
        let dbg_par = ((g6.flags >> 4) & 1) != 0;
        u64::from(ok)
            | (u64::from(g0.setup_cost == 0.0 || dbg_par || g0.min_rows == 0) << 1)
            | ((g0.max_workers as u32 as u64) << 32)
    };
    Ok((out[0], out[1], out[2]))
}
pub unsafe fn hyb_plan_hyb_scratch_ptrs(
    a3: *mut sift_abi::PgNode,
    a4: u64,
    f: &mut [f64; 4],
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let [_, sp, _, _, _] = hyb_scratch_ptrs(a3)?;
        let cd = u64::from(unsafe { sift_agg_par_count_distinct(sp.cast()) }) != 0;
        let nw = i64::from(sift_agg_par_fit_workers(a4 as i32, false, cd));
        out[1] = if nw > 0 { u64::from(crate::plan::host::inlines::sift_agg_par_two_stage_cap(nw as u32)) } else { 0 };
        f[0] = if nw > 0 { sift_agg_par_participants(nw as i32) } else { 1.0 };
        nw as u32 as u64
    };
    Ok((out[0], out[1]))
}
pub unsafe fn add_parallel_path(
    a0: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
    a5: u64,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    let [_, sp, _, _, _] = hyb_scratch_ptrs(a3)?;
    let ps_buf = pg::alloc(crate::plan::host::client::struct_size(SZ_SIFTAGGSPEC))?;
    unsafe {
        sift_pg_base::guard::copy_opt(
            sp.cast::<u8>(),
            ps_buf.cast::<u8>(),
            crate::plan::host::client::struct_size(SZ_SIFTAGGSPEC) as usize,
        )
    };
    fd_set(ps_buf, FD_SIFTAGGSPEC_PAR_STRATEGY, (a5 >> 16) & 0xFFFF);
    fd_set(ps_buf, FD_SIFTAGGSPEC_PAR_WORKERS, a5 & 0xFFFF);
    fd_set(ps_buf, FD_SIFTAGGSPEC_PART_FINISH, 0);
    fd_set(ps_buf, FD_SIFTAGGSPEC_SERIAL_BECAUSE, 0);
    let ls = a4;
    let l = |i| list_node(ls.cast(), i).cast();
    let ni = pg::make_integer((a5 >> 32) as i32 as i64)?;
    let l5 = pg::list2(l(3), ni)?;
    let pk = host_spec::spec_pack_impl(ps_buf.cast())?;
    let mut priv_ = pg::list2(l(0), l(1))?;
    priv_ = pg::append(priv_, pk)?;
    priv_ = pg::append(priv_, l(2))?;
    priv_ = pg::append(priv_, l5)?;
    let meth = unsafe { sift_ap_s1_cb(1) };
    let mut gr = f[1];
    let cp = unsafe {
        use sift_pg_base::pg::borrow::{PgListRef, PgRef};
        crate::plan::rewrites::path_build::make_path_impl(
            PgRef::from_raw(a2.cast()),
            PgRef::from_raw(meth.cast()),
            f[0],
            f[0],
            gr / f[2],
            PgListRef::from_raw(ptr::null()),
            PgListRef::from_raw(priv_.cast()),
            PgListRef::from_raw(ptr::null()),
        )
    }?;
    crate::plan::host::rewrite::set::parallelism(cp.path(), true, true, (a5 & 0xFFFF) as i32);
    let tgt = fd_ptr(a2, FD_RELOPTINFO_RELTARGET);
    let g = unsafe {
        pg_try_call(|| {
            create_gather_path(
                a0.cast(),
                a2.cast(),
                cp.as_ptr().cast(),
                tgt.cast(),
                ptr::null_mut(),
                (&raw mut gr).cast(),
            )
        })
    }?
    .cast::<sift_abi::PgNode>();
    fd_set(g, FD_PATH_STARTUP_COST, f[0].to_bits());
    fd_set(g, FD_PATH_TOTAL_COST, f[0].to_bits());
    pg::add_path(a2, g)?;
    Ok(())
}
pub fn query_has_extern_param(a0: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        out[1] = u64::from(safety::query_has_extern_param_impl(a0)?);
        let g6 = snapshot::path_settings();
        let ct = fd_get(a0, FD_QUERY_COMMANDTYPE);
        let hsl = fd_get(a0, FD_QUERY_HASSUBLINKS);
        let rm = fd_get(a0, FD_QUERY_ROWMARKS);
        u64::from(((g6.flags >> 5) & 1) != 0 && ct == 1 && hsl != 0 && rm == 0)
    };
    Ok((out[0], out[1]))
}
pub fn hyb_plan_list_ptr(a0: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<u64, SiftError> = {
        let t = node_tags(a0, false).1;
        if t == 27 {
            out[1] = fd_get(a0, FD_SUBPLAN_SUBLINKTYPE);
            Ok(2)
        } else if t == 28 {
            out[1] = (crate::plan::host::client::list_ptr(field_pointer(a0, FD_ALTERNATIVESUBPLAN_SUBPLANS).cast(), 0))
                as usize as u64;
            Ok(1)
        } else {
            Ok(0)
        }
    };
    out[0] = value?;
    Ok((out[0], out[1]))
}
pub fn path_settings() -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let g6 = snapshot::path_settings();
        let g7 = snapshot::store_settings();
        out[1..3].copy_from_slice(&[g7.match_index | (((g6.flags >> 5) & 1) << 32), g7.semi_planning]);
        g7.match_op | (g7.match_func << 32)
    };
    Ok((out[0], out[1], out[2]))
}
pub fn booleantest_location_fields(a0: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let loc = fd_get(a0, FD_BOOLEANTEST_LOCATION);
        let bt = fd_get(a0, FD_BOOLEANTEST_BOOLTESTTYPE);
        out[1] = loc;
        bt
    };
    Ok((out[0], out[1]))
}
pub fn hyb_plan_copy(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
    a5: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let s = pg::ast_copy(a0)?;
    let opno = fd_get(a1, FD_OPEXPR_OPNO);
    let coll = fd_get(a1, FD_OPEXPR_INPUTCOLLID);
    let oa = pg::operator_info(opno)?;
    let arr = pg::make_or_copy(19, core::ptr::null_mut())?;
    fd_set(arr, FD_SUBLINK_SUBLINKTYPE, 6);
    fd_set_ptr(arr, FD_SUBLINK_SUBSELECT, s);
    fd_set(arr, FD_SUBLINK_LOCATION, (-1i64) as u64);
    let cv = pg::ast_copy(a3)?;
    fd_set(cv, FD_VAR_VARLEVELSUP, 0);
    let sa = scalar_array(cv, arr, opno, oa.function, coll)?;
    fd_set(sa, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
    let tl1 = pg::list1(a2)?;
    let mq = pg::ast_ands_explicit(a4)?;
    fd_set_ptr(s, FD_QUERY_TARGETLIST, tl1);
    fd_set(s, FD_QUERY_LIMITCOUNT, a5);
    fd_set_ptr(field_pointer(s, FD_QUERY_JOINTREE), FD_FROMEXPR_QUALS, mq);
    Ok(sa)
}
pub fn ands_explicit(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let mq = pg::ast_ands_explicit(a1)?;
    fd_set_ptr(field_pointer(a0, FD_QUERY_JOINTREE), FD_FROMEXPR_QUALS, mq);
    Ok(())
}
pub fn s1_cb(a0: u64, f: &mut [f64; 4]) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        if a0 == 0 {
            f[0] = 0.0;
            return {
                out[0] = 0;
                Ok((out[0], out[1], out[2]))
            };
        }
        let lt = fd_get(u2p(a0), FD_PLAN_LEFTTREE);
        let rt = fd_get(u2p(a0), FD_PLAN_RIGHTTREE);
        let tc = fd_get(u2p(a0), FD_PLAN_TOTAL_COST);
        out[1..3].copy_from_slice(&[lt, rt]);
        f[0] = f64::from_bits(tc);
        if node_tags(u2p(a0), false).2 != 20 {
            return {
                out[0] = 0;
                Ok((out[0], out[1], out[2]))
            };
        }
        let m = fd_ptr(u2p(a0), FD_CUSTOMSCAN_METHODS);
        let (m1, m2) = unsafe { (sift_ap_s1_cb(2), sift_ap_s1_cb(3)) };
        u64::from(m == m1 || m == m2)
    };
    Ok((out[0], out[1], out[2]))
}
pub fn make_or_copy(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ls = a2;
    let ints = list_node(ls.cast(), 0);
    let cs = pg::make_or_copy(22, core::ptr::null_mut())?;
    let fl = fd_get(a1, FD_CUSTOMPATH_FLAGS);
    let meth = unsafe { sift_ap_s1_cb(2) };
    fd_set_ptr(cs, FD_PLAN_TARGETLIST, list_ptr(ls.cast(), 1).cast::<c_void>());
    fd_set_ptr(cs, FD_PLAN_QUAL, list_ptr(ls.cast(), 2));
    fd_set_ptr(cs, FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST, list_ptr(ls.cast(), 3));
    fd_set_ptr(cs, FD_CUSTOMSCAN_CUSTOM_EXPRS, list_ptr(ls.cast(), 4));
    fd_set_ptr(cs, FD_CUSTOMSCAN_CUSTOM_PRIVATE, list_ptr(ls.cast(), 5));
    fd_set(cs, FD_CUSTOMSCAN_FLAGS, fl);
    fd_set(cs, FD_PLAN_PARALLEL_AWARE, 0);
    fd_set(cs, FD_PLAN_PARALLEL_SAFE, 0);
    fd_set(cs, FD_SCAN_SCANRELID, a3);
    fd_set_ptr(cs, FD_CUSTOMSCAN_METHODS, meth);
    let glob = field_pointer(a0, FD_PLANNERINFO_GLOB);
    let roids = field_pointer(glob, FD_PLANNERGLOBAL_RELATIONOIDS);
    let r1 = pg::append_oid(roids, crate::plan::host::client::list_int(ints.cast(), 0))?;
    let r2 = pg::append_oid(r1, crate::plan::host::client::list_int(ints.cast(), 1))?;
    fd_set_ptr(glob, FD_PLANNERGLOBAL_RELATIONOIDS, r2);
    Ok(cs)
}
pub fn hyb_plan_make_or_copy(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ls = a2;
    let ints = list_node(ls.cast(), 0);
    let cs = pg::make_or_copy(22, core::ptr::null_mut())?;
    let fl = fd_get(a1, FD_CUSTOMPATH_FLAGS);
    let pa = fd_get(a1, FD_PATH_PARALLEL_AWARE);
    let ps = fd_get(a1, FD_PATH_PARALLEL_SAFE);
    let meth = unsafe { sift_ap_s1_cb(3) };
    fd_set_ptr(cs, FD_PLAN_TARGETLIST, list_ptr(ls.cast(), 1).cast::<c_void>());
    fd_set_ptr(cs, FD_PLAN_QUAL, list_ptr(ls.cast(), 2));
    fd_set_ptr(cs, FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST, list_ptr(ls.cast(), 3));
    fd_set_ptr(cs, FD_CUSTOMSCAN_CUSTOM_EXPRS, list_ptr(ls.cast(), 4));
    fd_set_ptr(cs, FD_CUSTOMSCAN_CUSTOM_PRIVATE, list_ptr(ls.cast(), 5));
    fd_set(cs, FD_CUSTOMSCAN_FLAGS, fl);
    fd_set(cs, FD_PLAN_PARALLEL_AWARE, pa);
    fd_set(cs, FD_PLAN_PARALLEL_SAFE, ps);
    fd_set(cs, FD_SCAN_SCANRELID, 0);
    fd_set_ptr(cs, FD_CUSTOMSCAN_METHODS, meth);
    let glob = field_pointer(a0, FD_PLANNERINFO_GLOB);
    let roids = field_pointer(glob, FD_PLANNERGLOBAL_RELATIONOIDS);
    let r1 = pg::append_oid(roids, crate::plan::host::client::list_int(ints.cast(), 0))?;
    let r2 = pg::append_oid(r1, crate::plan::host::client::list_int(ints.cast(), 1))?;
    fd_set_ptr(glob, FD_PLANNERGLOBAL_RELATIONOIDS, r2);
    Ok(cs)
}
pub fn add_aggregate_path(
    rel: *mut sift_abi::PgNode,
    scratch: *mut sift_abi::PgNode,
    parts: *mut sift_abi::PgNode,
    serial: bool,
    total_cost: f64,
    groups: f64,
) -> Result<i64, SiftError> {
    let [_, spec, _, targets, _] = hyb_scratch_ptrs(scratch)?;
    let ngroup = list_length(unsafe { *targets.cast::<*mut sift_abi::PgNode>() }.cast()) as i64;
    if serial {
        let part = |index| list_node(parts.cast(), index).cast();
        let shape = pg::list2(part(3), pg::make_integer(ngroup)?)?;
        let packed = host_spec::spec_pack_impl(spec.cast())?;
        let mut private = pg::list2(part(0), part(1))?;
        for item in [packed, part(2), shape] {
            private = pg::append(private, item)?;
        }
        invoke::void_ptr_ptr_f64_f64_f64_ptr_ptr_ptr(
            sift_agg_add_path as *mut sift_abi::PgNode,
            rel,
            unsafe { sift_ap_s1_cb(1) },
            total_cost.to_bits(),
            total_cost.to_bits(),
            groups.to_bits(),
            core::ptr::null_mut(),
            private,
            core::ptr::null_mut(),
        )?;
    }
    Ok(ngroup)
}
pub fn hyb_acl_push_max(a0: u64, a1: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_hyb_acl_push_max(a0 as i64, a1 as i64) as u64)
}
pub fn relation_open(a0: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::relation_open(a0, sift_pg_base::pg::LockMode::ACCESS_SHARE, 0)
}
pub fn att_not_null(a0: u64, a1: u64) -> Result<u64, SiftError> {
    Ok(unique_key::att_not_null_impl(a0 as u32, a1 as i32).map(u64::from)?)
}
pub fn restrictinfo_clause(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(fd_ptr(a0, FD_RESTRICTINFO_CLAUSE))
}
pub(crate) use pg::append_unique;
pub fn relation_close(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    pg::relation_close(a0, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    Ok(())
}
pub fn custompath_custom_private(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(fd_ptr(a0, FD_CUSTOMPATH_CUSTOM_PRIVATE))
}
pub(crate) use pg::list_member;
pub fn score_outputs(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(invoke::ptr_ptr_ptr_ptr(crate::hooks::score_outputs as *mut sift_abi::PgNode, a0, a1, a2)?)
}
