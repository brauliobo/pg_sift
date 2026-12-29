use super::*;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, list_node};
use crate::plan::host::inlines::copy_string;
use crate::plan::host::{inspect, invoke, operations, pg};
use core::ffi::c_void;
use sift_pg_base::pg::pg_try_call;
pub(crate) fn close_scope(sp: *mut sift_abi::PgNode) -> Result<(), sift_host::SiftError> {
    let sum = fd_ptr(sp, FD_SCOPEPLAN_SUMMARY);
    let irel = fd_ptr(sp, FD_SCOPEPLAN_IREL);
    if !sum.is_null() {
        pg::index_close(sum, sift_pg_base::pg::LockMode::NO_LOCK)?;
    }
    pg::relation_close(irel, sift_pg_base::pg::LockMode::NO_LOCK)
}
pub(crate) fn finish_summary(sp: *mut sift_abi::PgNode) -> Result<i64, sift_host::SiftError> {
    let sum = fd_ptr(sp, FD_SCOPEPLAN_SUMMARY);
    let irel = fd_ptr(sp, FD_SCOPEPLAN_IREL);
    if !sum.is_null() {
        Ok(1)
    } else {
        bridge::tail::scope_count(sp, irel)
    }
}
pub(crate) fn marker_flags(
    clause: *mut sift_abi::PgNode,
) -> Result<(bool, bool), sift_host::SiftError> {
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::default();
    let hm = unsafe { holds_marker_walk(clause.cast(), ptr::null_mut(), &mut st, &mut eb) };
    let im = is_marker(clause)?;
    Ok((hm, im))
}
pub(crate) fn marker_note(
    plan: *mut sift_abi::PgNode,
    reason: *mut sift_abi::PgNode,
) -> Result<(), sift_host::SiftError> {
    let sp_addr = fd_addr(plan, FD_AGGPLAN_SPEC);
    let mut mk = field_pointer(sp_addr, FD_SIFTAGGSPEC_MARKER);
    if mk.is_null() {
        mk = pg::alloc_zero(64)?;
        fd_set(mk, FD_SIFTAGGMARKER_ORD, (-1i64) as u64);
        fd_set_ptr(sp_addr, FD_SIFTAGGSPEC_MARKER, mk);
    }
    if fd_ptr(mk, FD_SIFTAGGMARKER_WHY).is_null() {
        fd_set_ptr(mk, FD_SIFTAGGMARKER_WHY, reason);
    }
    Ok(())
}
pub(crate) enum MarkerKeysResult {
    Taken,
    Skip,
    Reason(*const core::ffi::c_char),
}
pub(crate) fn marker_keys(
    p: *mut sift_abi::PgNode,
    f: *mut sift_abi::PgNode,
    top_level: bool,
) -> Result<MarkerKeysResult, sift_host::SiftError> {
    let ix = fd_ptr(p, FD_AGGPLAN_INDEX);
    let inf = fd_get(p, FD_AGGPLAN_IN_FILTER);
    let ops = fd_ptr(p, FD_AGGPLAN_OPS);
    let rl = fd_ptr(p, FD_AGGPLAN_REL);
    let rt = fd_ptr(p, FD_AGGPLAN_ROOT);
    let relid = fd_get(p, FD_AGGPLAN_RELID);
    let rta = pg::planner_rte(rt.cast(), read::relopt_relid(rl))?;
    let rs = !ix.is_null()
        && inf == 0
        && !ops.is_null()
        && !fd_ptr(ops, FD_SIFTSTOREOPS_SCOPE).is_null()
        && fd_get(ops, FD_SIFTSTOREOPS_ZONE) != 0
        && (fd_get(rta.cast_const().cast(), FD_RANGETBLENTRY_RELKIND) as u8) == b'r';
    let sp_addr = fd_addr(p, FD_AGGPLAN_SPEC);
    let mk = field_pointer(sp_addr, FD_SIFTAGGSPEC_MARKER);
    if !rs {
        return Ok(MarkerKeysResult::Reason(
            c"the scan reads no scope".as_ptr(),
        ));
    }
    if !top_level {
        return Ok(MarkerKeysResult::Reason(
            c"scope qual inside another expression".as_ptr(),
        ));
    }
    if !mk.is_null() && (fd_get(mk, FD_SIFTAGGMARKER_ORD) as i64) >= 0 {
        if fd_ptr(mk, FD_SIFTAGGMARKER_LEFT).is_null() {
            fd_set_ptr(
                mk,
                FD_SIFTAGGMARKER_LEFT,
                c"second scope qual: a scan reads one scope"
                    .as_ptr()
                    .cast_mut()
                    .cast::<c_void>(),
            );
        }
        return Ok(MarkerKeysResult::Skip);
    }
    let fargs = read::func_args(f).cast::<c_void>();
    let nth_s = |i| pg::ast_strip_relabel(list_node(fargs.cast(), i).cast());
    let (a0, a1, v, a3) = (nth_s(0), nth_s(1), nth_s(2), nth_s(3));
    let is_c = |n: *mut sift_abi::PgNode| {
        !n.is_null() && node_tags(n, false).1 == 7 && read::const_isnull(n) == 0
    };
    if !is_c(a0) || !is_c(a1) || !is_c(a3) {
        return Ok(MarkerKeysResult::Reason(
            c"scope index, name or keys are not constants".as_ptr(),
        ));
    }
    if (read::const_value(a0) & 0xFFFF_FFFF) != relid {
        return Ok(MarkerKeysResult::Reason(
            c"scope index is not the scanned index".as_ptr(),
        ));
    }
    if read::const_type(a3) == 1016 && pg::array_info(read::const_value(a3))?.has_nulls != 0 {
        return Ok(MarkerKeysResult::Reason(c"a scope key is NULL".as_ptr()));
    }
    let mut col = 0i64;
    if !v.is_null()
        && node_tags(v, false).1 == 6
        && read::var_no(v) == read::relopt_relid(rl)
        && read::var_levelsup(v) == 0
    {
        let vatt = read::var_attno(v) as i64;
        let nc = fd_get(ix, FD_INDEXOPTINFO_NCOLUMNS);
        let ik = fd_ptr(ix, FD_INDEXOPTINFO_INDEXKEYS);
        for i in 0..nc as i64 {
            if arr_rw(ik, 4, i as u64, false, 1) as i64 == vatt {
                col = i + 1;
                break;
            }
        }
    }
    if col == 0 {
        return Ok(MarkerKeysResult::Reason(
            c"member key is not a column of the scanned index".as_ptr(),
        ));
    }
    let ir = pg::index_open(relid, sift_pg_base::pg::LockMode::NO_LOCK)?;
    let sc_ops = fd_ptr(ops, FD_SIFTSTOREOPS_SCOPE);
    let mut ord = -1i64;
    if invoke::bool_ptr(field_pointer(sc_ops, FD_SIFTSCOPEOPS_READABLE), ir)? == 0 {
        ord = -2;
    } else {
        let ss =
            unsafe { pg_try_call(|| (sift_scope_specs(ir.cast())).cast::<sift_abi::PgNode>()) }?;
        let ta = pg::text_cstring(read::const_value(a1))?;
        let kn = unsafe { CStr::from_ptr(ta.cast()) }.to_bytes();
        let nsp = if ss.is_null() {
            0
        } else {
            fd_get(ss, FD_SIFTSCOPESPECS_N) as i64
        };
        for o in 0..nsp {
            let s_o = u2p(arr_rw(
                fd_addr(ss, FD_SIFTSCOPESPECS_S),
                8,
                o as u64,
                false,
                0,
            ));
            let sn = fd_ptr(s_o, FD_SIFTSCOPESPEC_KEY_NAME);
            if !sn.is_null() && unsafe { CStr::from_ptr(sn.cast()) }.to_bytes() == kn {
                let ly =
                    pg::alloc_zero(crate::plan::host::client::struct_size(SZ_SIFTSCOPELAYOUT))?;
                if invoke::scope_layout(sc_ops, ir, o as u64, ly)? != 0
                    && fd_get(ly, FD_SIFTSCOPELAYOUT_MEMBER_COL) as i64 == col
                {
                    ord = o;
                }
                let _ = pg::free(ly)?;
                break;
            }
        }
    }
    pg::index_close(ir, sift_pg_base::pg::LockMode::NO_LOCK)?;
    if ord < 0 {
        return Ok(MarkerKeysResult::Reason(if ord == -2 {
            c"the scope summary of the index is not current".as_ptr()
        } else {
            c"no scope of that name is declared on the member key".as_ptr()
        }));
    }
    let m = if mk.is_null() {
        let nm = pg::alloc_zero(crate::plan::host::client::struct_size(SZ_SIFTAGGMARKER))?;
        fd_set_ptr(sp_addr, FD_SIFTAGGSPEC_MARKER, nm);
        nm
    } else {
        mk
    };
    let ks_cp = pg::ast_copy(a3)?;
    fd_set(m, FD_SIFTAGGMARKER_ORD, ord as u64);
    fd_set(m, FD_SIFTAGGMARKER_MEMBER_COL, col as u64);
    fd_set_ptr(m, FD_SIFTAGGMARKER_KEYS, ks_cp);
    Ok(MarkerKeysResult::Taken)
}
pub(crate) fn marker_order(
    marker: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let ord = fd_get(marker, FD_SIFTAGGMARKER_ORD);
    let mc = fd_get(marker, FD_SIFTAGGMARKER_MEMBER_COL);
    let ks = fd_ptr(marker, FD_SIFTAGGMARKER_KEYS);
    let why = fd_ptr(marker, FD_SIFTAGGMARKER_WHY);
    let left = fd_ptr(marker, FD_SIFTAGGMARKER_LEFT);
    let l0 = pg::append_int(pg::int_list(ord as i64)?, mc as i64)?;
    let mk_s1 = |p: *mut sift_abi::PgNode| -> Result<*mut sift_abi::PgNode, SiftError> {
        if p.is_null() {
            return Ok(ptr::null_mut());
        }
        pg::list1(pg::make_string(p, 1)?)
    };
    pg::list5(l0, ks, mk_s1(why)?, mk_s1(left)?, core::ptr::null_mut())
}
pub(crate) fn new_marker(
    l: *mut sift_abi::PgList,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let m = pg::alloc_zero(64)?;
    let l0 = list_node(l, 0);
    let s_of = |idx: i64| -> *mut sift_abi::PgNode {
        let sub = list_node(l, idx);
        if sub.is_null() {
            return core::ptr::null_mut();
        }
        inspect::string_value(list_node(sub.cast(), 0).cast())
    };
    fd_set(
        m,
        FD_SIFTAGGMARKER_ORD,
        crate::plan::host::client::list_int(l0.cast(), 0),
    );
    fd_set(
        m,
        FD_SIFTAGGMARKER_MEMBER_COL,
        crate::plan::host::client::list_int(l0.cast(), 1),
    );
    fd_set_ptr(m, FD_SIFTAGGMARKER_KEYS, list_ptr(l, 1).cast::<c_void>());
    fd_set_ptr(m, FD_SIFTAGGMARKER_WHY, s_of(2));
    fd_set_ptr(m, FD_SIFTAGGMARKER_LEFT, s_of(3));
    Ok(m)
}
pub(crate) fn bind_marker(
    state: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
    flags: i64,
) -> Result<(), sift_host::SiftError> {
    bridge::tail::bind_marker(state, estate, flags)
}
pub(crate) fn explain_scope_marker(
    m: *mut sift_abi::PgNode,
    explain: *mut sift_abi::PgExplainState,
    index: u64,
) -> Result<(), sift_host::SiftError> {
    let es = explain.cast::<sift_abi::PgNode>();
    if m.is_null() {
        return Ok(());
    }
    let ord = fd_get(m, FD_SIFTAGGMARKER_ORD);
    let ks = fd_ptr(m, FD_SIFTAGGMARKER_KEYS);
    let qual = fd_ptr(m, FD_SIFTAGGMARKER_QUAL);
    let mems = fd_get(m, FD_SIFTAGGMARKER_MEMBERS);
    let us = fd_get(m, FD_SIFTAGGMARKER_UNITS_SKIPPED);
    let why = fd_ptr(m, FD_SIFTAGGMARKER_WHY);
    let left = fd_ptr(m, FD_SIFTAGGMARKER_LEFT);
    let exp_txt =
        |k: &'static core::ffi::CStr, v: *mut sift_abi::PgNode| -> Result<(), SiftError> {
            pg::explain_text(es, k.as_ptr().cast_mut().cast(), v)
        };
    let exp_int = |k: &'static core::ffi::CStr, v: i64| -> Result<(), SiftError> {
        pg::explain_integer(es, k.as_ptr().cast_mut().cast(), v)
    };
    if (ord as i64) >= 0 {
        let ix = pg::index_open(index, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        let mut rn = crate::plan::host::operations::ApScopeCatalog {
            action: 6,
            kind: 5,
            flags: 27,
            object: ix.cast(),
            ..Default::default()
        };
        operations::scope_catalog(&mut rn)?;
        let ss =
            unsafe { pg_try_call(|| (sift_scope_specs(ix.cast())).cast::<sift_abi::PgNode>()) }?;
        let s_o = u2p(arr_rw(fd_addr(ss, FD_SIFTSCOPESPECS_S), 8, ord, false, 0));
        let rns = unsafe { CStr::from_ptr(u2p(rn.action).cast()) }
            .to_str()
            .unwrap_or("");
        let kns = unsafe { CStr::from_ptr(field_pointer(s_o, FD_SIFTSCOPESPEC_KEY_NAME).cast()) }
            .to_str()
            .unwrap_or("");
        let msg = format!("{rns} ({kns})\0");
        let mp = copy_string(msg.as_ptr().cast_mut().cast())?;
        exp_txt(c"Scope Index", mp)?;
        pg::index_close(ix, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        let ck = crate::plan::host::invoke::int_ptr(
            sift_agg_scope_const_keys as *mut sift_abi::PgNode,
            ks,
        )? as i64;
        exp_int(c"Scope Key Count", ck)?;
        exp_txt(
            c"Scope Row Matching",
            c"Once per member".as_ptr().cast_mut().cast(),
        )?;
        if fd_get(es, FD_EXPLAINSTATE_ANALYZE) != 0 && !qual.is_null() {
            exp_int(c"Scope Members", mems as i64)?;
            exp_int(c"Scope Storage Units Skipped", us as i64)?;
        }
    }
    if (ord as i64) < 0 && !why.is_null() {
        exp_txt(c"Scope Fallback", why)?;
    }
    if !left.is_null() {
        exp_txt(c"Remaining Scope Filter", left)?;
    }
    Ok(())
}
pub(crate) fn member_column(
    sp: *mut sift_abi::PgNode,
    expression: *mut sift_abi::PgNode,
) -> Result<(bool, i32, i64), sift_host::SiftError> {
    let br = pg::ast_strip_relabel(expression);
    let is_v = !br.is_null() && node_tags(br, false).1 == 6;
    let ic = if is_v {
        crate::plan::host::invoke::int_ptr_ptr(
            sift_agg_scope_index_col as *mut sift_abi::PgNode,
            sp,
            br,
        )? as i32
    } else {
        0
    };
    let pc = crate::plan::host::invoke::int_ptr_ptr(
        sift_agg_scope_period_col as *mut sift_abi::PgNode,
        sp,
        expression,
    )? as i64;
    Ok((is_v, ic, pc))
}
pub(crate) fn member_rollup(sp: *mut sift_abi::PgNode) {
    fd_set(sp, FD_SCOPEPLAN_SPEC_MEMBER_ROLLUP, 1);
}
pub(crate) fn index_legs(
    oid: u64,
) -> Result<(bool, *mut sift_abi::PgNode, usize), sift_host::SiftError> {
    let io_a = pg::index_open(oid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    let buf = pg::alloc(192 * 8)?;
    let mut cnt = 0i64;
    let has_ss = collect_legs_buf(io_a, buf.cast(), &mut cnt)?;
    pg::index_close(io_a, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    Ok((has_ss, buf, cnt as usize))
}
pub(crate) fn has_subclass(oid: u64) -> Result<bool, sift_host::SiftError> {
    Ok(pg::has_subclass(oid)? != 0)
}
pub(crate) fn join_equivalence(
    rt: *mut sift_abi::PgNode,
    first: i64,
    second: i64,
    count: i64,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let ecs = field_pointer(rt, FD_PLANNERINFO_EQ_CLASSES);
    let s2 = pg::bms_singleton(count)?;
    for ec in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(ecs.cast()) } {
        let ms = field_pointer(ec, FD_EQUIVALENCECLASS_EC_MEMBERS);
        let (mut ky, mut ot) = (ptr::null_mut(), ptr::null_mut());
        for em in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(ms.cast()) } {
            let ex = fd_ptr(em, FD_EQUIVALENCEMEMBER_EM_EXPR);
            let er = fd_ptr(em, FD_EQUIVALENCEMEMBER_EM_RELIDS);
            let v = pg::ast_strip_relabel(ex);
            if node_tags(v, false).1 == 6
                && read::var_no(v) == second as u64
                && read::var_attno(v) as i64 == first
            {
                ky = ex;
            } else if crate::plan::host::client::bitmap(er.cast())
                .equals(crate::plan::host::client::bitmap(s2.cast()))
                && node_tags(v, false).1 != 6
            {
                ot = ex;
            }
        }
        if !ky.is_null() && !ot.is_null() {
            let dk = unsafe {
                pg_try_call(|| {
                    (sift_agg_deparse_planning(rt.cast(), ky.cast(), true))
                        .cast::<sift_abi::PgNode>()
                })
            }?;
            let do_ = unsafe {
                pg_try_call(|| {
                    (sift_agg_deparse_planning(rt.cast(), ot.cast(), true))
                        .cast::<sift_abi::PgNode>()
                })
            }?;
            let s1 = unsafe { CStr::from_ptr(dk.cast()) }.to_str().unwrap_or("");
            let s2s = unsafe { CStr::from_ptr(do_.cast()) }.to_str().unwrap_or("");
            let msg = format!("({s1} = {s2s})\0");
            return copy_string(msg.as_ptr().cast_mut().cast());
        }
    }
    Ok(ptr::null_mut())
}
pub(crate) fn join_list(
    root: *mut sift_abi::PgNode,
) -> (*mut sift_abi::PgNode, *mut sift_abi::PgBitmapset) {
    (
        fd_ptr(root, FD_PLANNERINFO_JOIN_INFO_LIST),
        fd_ptr(root, FD_PLANNERINFO_ALL_BASERELS).cast(),
    )
}
pub(crate) fn join_kind(sj: *mut sift_abi::PgNode) -> (*mut sift_abi::PgBitmapset, u64) {
    (
        fd_ptr(sj, FD_SPECIALJOININFO_SYN_RIGHTHAND).cast(),
        fd_get(sj, FD_SPECIALJOININFO_JOINTYPE),
    )
}
pub(crate) fn join_keys(root: *mut sift_abi::PgNode, count: i64, index: i64) -> bool {
    let ecs = field_pointer(root, FD_PLANNERINFO_EQ_CLASSES);
    for ec in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(ecs.cast()) } {
        let hc = fd_get(ec, FD_EQUIVALENCECLASS_EC_HAS_CONST);
        let hv = fd_get(ec, FD_EQUIVALENCECLASS_EC_HAS_VOLATILE);
        let ms = fd_ptr(ec, FD_EQUIVALENCECLASS_EC_MEMBERS);
        if hc != 0 || hv != 0 {
            continue;
        }
        let (mut ky, mut ot) = (false, false);
        for em in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(ms.cast()) } {
            let v = pg::ast_strip_relabel(field_pointer(em, FD_EQUIVALENCEMEMBER_EM_EXPR));
            if node_tags(v, false).1 == 6 && read::var_levelsup(v) == 0 {
                let vn = fd_get(v, FD_VAR_VARNO);
                let va = fd_get(v, FD_VAR_VARATTNO);
                ky |= vn == index as u64 && va as i64 == count;
                ot |= vn != index as u64;
            }
        }
        if ky && ot {
            return true;
        }
    }
    false
}
