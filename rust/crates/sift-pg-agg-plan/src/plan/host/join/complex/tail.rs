use super::*;
use crate::hooks;
use crate::plan::host::client::{
    fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, list_node, read,
};
use crate::plan::host::fields;
use crate::plan::host::inlines::new_node;
use crate::plan::host::scope::summary;
use crate::plan::host::snapshot;
use crate::plan::host::{operations, pg};
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_pg_base::pg::pg_try_call;
pub fn rte_info(a: *mut PgNode) -> Result<(u64, u64, u64), SiftError> {
    let rte = a;
    let r = rte;
    Ok((
        read::rte_kind(r)
            | (u64::from(read::rte_inh(r) != 0) << 8)
            | (u64::from(read::rte_lateral(r) != 0) << 9)
            | (u64::from(read::rte_self_reference(r) != 0) << 10)
            | (u64::from(!read::rte_security_quals(r).is_null()) << 11)
            | (u64::from(!read::rte_tablesample(r).is_null()) << 12)
            | ((read::rte_relkind(r) & 0xFF) << 16),
        read::rte_relid(r),
        read::rte_ctelevelsup(r),
    ))
}
pub fn path_info(a: *mut PgNode) -> Result<[u64; 4], SiftError> {
    let p = a;
    let (code, sub, scan) = jpg_path_tag_and_sub(p);
    let pi = crate::plan::join::pg::u64_p(read::path_param(a));
    let par = crate::plan::join::pg::u64_p(read::path_parent(a));
    let ps = read::path_safe(a);
    let pa = read::path_aware(a);
    let pk = crate::plan::join::pg::u64_p(read::path_keys(a));
    let ptype = read::path_type(a);
    let rok = if par != 0 {
        read::relopt_reloptkind(par as usize as *mut PgNode)
    } else {
        99
    };
    let g6 = snapshot::immutable_tags();
    let is_upper = par != 0 && (rok == 4 || rok == 5); // RELOPT_UPPER_REL / OTHER_UPPER_REL
    Ok([
        code | (u64::from(scan) << 8)
            | (u64::from(pi != 0) << 9)
            | (u64::from(is_upper) << 10)
            | (u64::from(ps != 0) << 11)
            | (u64::from(pa != 0) << 12)
            | (u64::from(pk != 0) << 13)
            | (u64::from(rok == 0) << 14)
            | (u64::from(rok == 2) << 15)
            | (u64::from(ptype == g6.seq_scan) << 16)
            | (u64::from(ptype == g6.values_scan) << 17)
            | (u64::from(ptype == g6.index_only) << 18),
        sub,
        par,
        pi,
    ])
}
pub fn planner_rte_info(a: *mut PgNode, b: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let rte = {
        let ap = pg::planner_rte(a.cast(), b)?;
        ap
    };
    let r = rte;
    Ok((
        read::rte_kind(r)
            | (u64::from(read::rte_inh(r) != 0) << 8)
            | (u64::from(read::rte_lateral(r) != 0) << 9)
            | (u64::from(read::rte_self_reference(r) != 0) << 10)
            | (u64::from(!read::rte_security_quals(r).is_null()) << 11)
            | (u64::from(!read::rte_tablesample(r).is_null()) << 12)
            | ((read::rte_relkind(r) & 0xFF) << 16),
        read::rte_relid(r),
        read::rte_ctelevelsup(r),
        (rte) as usize as u64,
    ))
}
pub fn rte_children(a: *mut PgNode, b: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let rte = {
        let ap = pg::planner_rte(a.cast(), b)?;
        ap
    };
    let r = rte;
    Ok((
        crate::plan::host::client::fd_get(r.cast_const().cast(), fields::FD_RANGETBLENTRY_SUBQUERY),
        crate::plan::host::client::fd_get(
            r.cast_const().cast(),
            fields::FD_RANGETBLENTRY_VALUES_LISTS,
        ),
        crate::plan::host::client::fd_get(
            r.cast_const().cast(),
            fields::FD_RANGETBLENTRY_FUNCTIONS,
        ),
        crate::plan::host::client::fd_get(r.cast_const().cast(), fields::FD_RANGETBLENTRY_CTENAME),
    ))
}
pub fn register_relation_oid(root: *mut PgNode, relid: u64) -> Result<*mut PgNode, SiftError> {
    let global = field_pointer(root, FD_PLANNERINFO_GLOB);
    if relid != 0 && !global.is_null() {
        let relations = field_pointer(global, FD_PLANNERGLOBAL_RELATIONOIDS);
        fd_set_ptr(
            global,
            FD_PLANNERGLOBAL_RELATIONOIDS,
            pg::append_oid(relations, relid)?,
        );
    }
    Ok(planned_subplans(root)?.0)
}
pub fn rte_subquery_node(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let rte = a;
    let r = rte;
    Ok(read::rte_ctename(r).cast())
}
pub fn planned_subplans(root: *mut PgNode) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let global = field_pointer(root, FD_PLANNERINFO_GLOB);
    Ok((
        fd_ptr(global, FD_PLANNERGLOBAL_SUBROOTS),
        fd_ptr(global, FD_PLANNERGLOBAL_SUBPLANS),
    ))
}
pub fn path_children(a: *mut PgNode) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let p = a;
    match node_tags(p, false).3 {
        14 => out[0] = fd_get(p, FD_APPENDPATH_SUBPATHS),
        15 => out[0] = fd_get(p, FD_MERGEAPPENDPATH_SUBPATHS),
        8 => out[0] = fd_get(p, FD_SUBQUERYSCANPATH_SUBPATH),
        33 => {
            let l = fd_get(p, FD_RECURSIVEUNIONPATH_LEFTPATH);
            let r = fd_get(p, FD_RECURSIVEUNIONPATH_RIGHTPATH);
            out = [l, r, 0, 0];
        }
        32 => {
            let l = fd_get(p, FD_SETOPPATH_LEFTPATH);
            let r = fd_get(p, FD_SETOPPATH_RIGHTPATH);
            out = [l, r, 0, 0];
        }
        _ => {}
    }
    Ok(out)
}
pub fn rte_by_index(a: *mut PgNode, b: u64) -> Result<(u64, u64), SiftError> {
    let rte = list_node(a.cast(), (b as i64) - 1);
    let r = rte.cast::<c_void>();
    Ok((
        read::rte_kind(r)
            | (u64::from(read::rte_inh(r) != 0) << 8)
            | (u64::from(read::rte_lateral(r) != 0) << 9)
            | (u64::from(read::rte_self_reference(r) != 0) << 10)
            | (u64::from(!read::rte_security_quals(r).is_null()) << 11)
            | (u64::from(!read::rte_tablesample(r).is_null()) << 12)
            | ((read::rte_relkind(r) & 0xFF) << 16),
        (rte) as usize as u64,
    ))
}
pub fn index_path_clauses(
    a: *mut PgNode,
) -> Result<(*mut PgNode, *mut PgNode, *mut PgNode), SiftError> {
    let ic_list = fd_ptr(a, FD_INDEXPATH_INDEXCLAUSES);
    let ix = fd_ptr(a, FD_INDEXPATH_INDEXINFO);
    let n = list_length(ic_list.cast());
    let mut rinfos = ptr::null_mut();
    let mut first_ri = core::ptr::null_mut::<PgNode>();
    for idx in 0..n as i64 {
        let ic = list_node(ic_list.cast(), idx).cast();
        let ri = fd_ptr(ic, FD_INDEXCLAUSE_RINFO);
        if idx == 0 {
            first_ri = ri.cast();
        }
        rinfos = pg::append(rinfos, ri)?;
    }
    Ok((rinfos, ix, first_ri.cast()))
}
pub fn rte_subquery(a: *mut PgNode, b: u64) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let rte = list_node(a.cast(), (b as i64) - 1);
    let r = rte.cast::<c_void>();
    Ok((
        read::rte_subquery(r).cast(),
        read::rte_values_lists(r).cast(),
    ))
}
pub fn immutable_tags(a: *mut PgNode) -> Result<(u64, u64), SiftError> {
    let sp = fd_ptr(a, FD_UNIQUEPATH_SUBPATH);
    let um = fd_get(a, FD_UNIQUEPATH_UMETHOD);
    let pg_ver = snapshot::immutable_tags().pg_version;
    Ok((
        crate::plan::host::client::fd_get(sp, fields::FD_PATH_PATHTARGET),
        u64::from(pg_ver < 190_000 && um == 1),
    ))
}
fn join_custom_path(
    kind: u64,
    rel: *mut PgNode,
    [startup, total, rows]: [u64; 3],
    private: *mut PgNode,
    children: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let [startup, total, rows] = [startup, total, rows].map(f64::from_bits);
    pg::custom_path(
        rel,
        core::ptr::null_mut(),
        private,
        children,
        join_cb(17 + kind)?,
        startup,
        total,
        rows,
    )
}
pub fn cost_join_cb(
    a: *mut PgNode,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: *mut PgNode,
    value4: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let cp = join_custom_path(1, a, [value0, value1, value2], value3, value4)?;

    summary::force_price(cp)?;
    Ok(cp)
}
pub fn custom_scan_plan(
    b: u64,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: u64,
    value3: *mut PgNode,
    value4: *mut PgNode,
    value5: *mut PgNode,
    value6: u64,
) -> Result<[*mut PgNode; 4], SiftError> {
    let mut out = [core::ptr::null_mut(); 4];
    let m = join_cb(21 + b)?;
    let cs = new_node(
        22,
        [
            (FD_PLAN_TARGETLIST, value0 as usize as u64),
            (FD_PLAN_QUAL, value1 as usize as u64),
            (FD_CUSTOMSCAN_FLAGS, value2 & 0xFFFF_FFFF),
            (FD_CUSTOMSCAN_CUSTOM_PLANS, value3 as usize as u64),
        ],
    )?;
    fd_set(cs, FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST, value4 as usize as u64);
    fd_set_ptr(cs, FD_CUSTOMSCAN_CUSTOM_PRIVATE, value5);
    fd_set(cs, FD_CUSTOMSCAN_CUSTOM_EXPRS, value6);
    fd_set_ptr(cs, FD_CUSTOMSCAN_METHODS, m);
    out[0] = cs.cast();
    Ok(out)
}
pub fn custom_path_for_dimension(
    a: *mut PgNode,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: *mut PgNode,
    value4: *mut PgNode,
    value5: u64,
) -> Result<*mut PgNode, SiftError> {
    let cp = join_custom_path(2, a, [value0, value1, value2], value3, value4)?;
    if (value5 as i64) >= 0 {
        pg::set_disabled(cp, value5 as i64)?;
    }
    summary::force_price(cp)?;
    Ok(cp)
}
pub fn qual_cost(a: *mut PgNode, b: *mut PgNode, value0: u64) -> Result<(u64, u64), SiftError> {
    let ap = pg::qual_cost(b, a, i64::from(value0 == 0))?;
    Ok((ap.startup.to_bits(), ap.per_tuple.to_bits()))
}
pub fn cost_join_cb_0_3_5(
    a: *mut PgNode,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: *mut PgNode,
    value4: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let cp = join_custom_path(3, a, [value0, value1, value2], value3, value4)?;
    pg::set_disabled(cp, 0)?;
    summary::force_price(cp)?;
    Ok(cp)
}
pub fn page_costs(a: u64) -> Result<u64, SiftError> {
    let ap = pg::page_costs(a)?;
    Ok(ap.random.to_bits())
}
pub fn left_join_paths(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: *mut PgNode,
) -> Result<u64, SiftError> {
    pg::left_join_paths(a, b, value0, value1, value2)?;
    Ok(0)
}
pub fn target_sort_cost(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    let tc = fd_get(b, FD_PATH_TOTAL_COST);
    let rw = fd_get(b, FD_PATH_ROWS);
    let ptg = fd_ptr(b, FD_PATH_PATHTARGET);
    let w = read::target_width(ptg);
    let g0 = snapshot::planner_settings();
    let ap = pg::sort_cost(
        a,
        f64::from_bits(tc),
        f64::from_bits(rw),
        w as i64,
        0.0,
        g0.work_mem,
        -1.0,
    )?;
    Ok(ap.total.to_bits())
}
pub fn cost_join_cb_0_5(
    a: *mut PgNode,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: *mut PgNode,
    value4: *mut PgNode,
    value5: u64,
    value6: u64,
    value7: u64,
) -> Result<[*mut PgNode; 4], SiftError> {
    let mut out = [core::ptr::null_mut(); 4];
    let m = join_cb(17 + 0)?;
    let cp = {
        let cp = pg::make_or_copy(21, core::ptr::null_mut())?;
        let g6 = snapshot::immutable_tags();
        let ca = pg::clamp_rows(f64::from_bits(value2))?;
        let rt = read::relopt_reltarget(a);
        fd_set(cp, FD_PATH_PATHTYPE, g6.custom_scan);
        fd_set_ptr(cp, FD_PATH_PARENT, a);
        fd_set_ptr(cp, FD_PATH_PATHTARGET, rt);
        fd_set(cp, FD_PATH_ROWS, ca.to_bits());
        fd_set(cp, FD_PATH_STARTUP_COST, value0);
        fd_set(cp, FD_PATH_TOTAL_COST, value1);
        fd_set(cp, FD_PATH_PARALLEL_AWARE, u64::from((value6 & 1) != 0));
        fd_set(cp, FD_PATH_PARALLEL_SAFE, u64::from((value6 & 2) != 0));
        fd_set(cp, FD_PATH_PARALLEL_WORKERS, value7);
        fd_set_ptr(cp, FD_CUSTOMPATH_CUSTOM_PATHS, value4);
        fd_set_ptr(cp, FD_CUSTOMPATH_CUSTOM_PRIVATE, value3);
        fd_set_ptr(cp, FD_CUSTOMPATH_METHODS, m);
        cp
    };
    if (value5 as i64) >= 0 {
        pg::set_disabled(cp, value5 as i64)?;
    }
    summary::force_price(cp)?;
    out[0] = cp.cast();
    Ok(out)
}
pub fn pathkeys_prefix(a: *mut PgNode, b: *mut PgNode) -> Result<(u64, u64), SiftError> {
    let ap = pg::pathkeys_prefix(a, b)?;
    Ok((ap.contained, ap.prefix as u64))
}
pub fn cost(a: *mut PgNode, b: *mut PgNode, c: u64, inp: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    match c {
        0 => {
            let ap = pg::qual_cost(b, a, i64::from(g(0) == 0))?;
            out = [ap.startup.to_bits(), ap.per_tuple.to_bits(), 0, 0];
        }
        1 => {
            let ap = pg::pathkeys_prefix(a, b)?;
            out = [ap.contained, ap.prefix as u64, 0, 0];
        }
        2 => {
            let ap = pg::page_costs((a) as usize as u64)?;
            out[0] = ap.random.to_bits();
        }
        3 => {
            out[0] = target_sort_cost(a, b)?;
        }
        4 => {
            pg::left_join_paths(a, b, u2p(g(0)), u2p(g(1)), u2p(g(2)))?;
        }
        5 => {
            let m = join_cb(17 + (b as usize as u64))?;
            let cp = if b.is_null() {
                let cp = pg::make_or_copy(21, core::ptr::null_mut())?;
                let g6 = snapshot::immutable_tags();
                let ca = pg::clamp_rows(f64::from_bits(g(2)))?;
                let rt = read::relopt_reltarget(a);
                fd_set(cp, FD_PATH_PATHTYPE, g6.custom_scan);
                fd_set_ptr(cp, FD_PATH_PARENT, a);
                fd_set_ptr(cp, FD_PATH_PATHTARGET, rt);
                fd_set(cp, FD_PATH_ROWS, ca.to_bits());
                fd_set(cp, FD_PATH_STARTUP_COST, g(0));
                fd_set(cp, FD_PATH_TOTAL_COST, g(1));
                fd_set(cp, FD_PATH_PARALLEL_AWARE, u64::from((g(6) & 1) != 0));
                fd_set(cp, FD_PATH_PARALLEL_SAFE, u64::from((g(6) & 2) != 0));
                fd_set(cp, FD_PATH_PARALLEL_WORKERS, g(7));
                fd_set(cp, FD_CUSTOMPATH_CUSTOM_PATHS, g(4));
                fd_set(cp, FD_CUSTOMPATH_CUSTOM_PRIVATE, g(3));
                fd_set_ptr(cp, FD_CUSTOMPATH_METHODS, m);
                cp
            } else {
                pg::custom_path(
                    a,
                    core::ptr::null_mut(),
                    u2p(g(3)),
                    u2p(g(4)),
                    m,
                    f64::from_bits(g(0)),
                    f64::from_bits(g(1)),
                    f64::from_bits(g(2)),
                )?
            };
            if (g(5) as i64) >= 0 {
                pg::set_disabled(cp, g(5) as i64)?;
            }
            summary::force_price(cp)?;
            out[0] = (cp) as usize as u64;
        }
        6 => {
            let m = join_cb(21 + (b as usize as u64))?;
            let cs = new_node(
                22,
                [
                    (FD_PLAN_TARGETLIST, g(0)),
                    (FD_PLAN_QUAL, g(1)),
                    (FD_CUSTOMSCAN_FLAGS, g(2) & 0xFFFF_FFFF),
                    (FD_CUSTOMSCAN_CUSTOM_PLANS, g(3)),
                ],
            )?;
            fd_set(cs, FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST, g(4));
            fd_set(cs, FD_CUSTOMSCAN_CUSTOM_PRIVATE, g(5));
            fd_set(cs, FD_CUSTOMSCAN_CUSTOM_EXPRS, g(6));
            fd_set_ptr(cs, FD_CUSTOMSCAN_METHODS, m);
            out[0] = (cs) as usize as u64;
        }
        _ => {
            pg::materialize_paths(
                a,
                b,
                u2p(g(0)),
                u2p(g(1)),
                g(2),
                inp[3..].as_ptr().cast_mut().cast(),
                (inp.len() - 3) as i64,
            )?;
        }
    };
    Ok(out)
}
pub fn slot_values(
    a: *mut PgNode,
    b: u64,
) -> Result<(*mut PgNode, *mut PgNode, *mut PgNode, *mut PgNode), SiftError> {
    let ap = pg::slot_info(a, i64::from(b != 0))?;
    Ok((
        ap.values,
        ap.nulls,
        ap.desc,
        ap.natts as usize as *mut PgNode,
    ))
}
pub fn exec_proc_node(a: *mut PgNode) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let ap = pg::proc_node(a)?;
    Ok((ap.slot, ap.is_null.cast()))
}
pub fn exec_with_args(
    a: *mut PgNode,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: u64,
) -> Result<*mut PgNode, SiftError> {
    let args = [value0, value1, value2, value3];
    let mut ap = crate::plan::host::operations::ApJoinExec::default();

    {
        ap.action = 0;
        ap.join = a.cast();
        ap.input = args.as_ptr().cast_mut().cast();
        operations::join_exec(&mut ap)?;
        Ok(ap.join.cast())
    }
}
pub fn eval_expr(a: *mut PgNode, b: u64) -> Result<(u64, u64), SiftError> {
    let ap = pg::eval_expr(a, u2p(b))?;
    Ok((ap.value, ap.is_null))
}
pub fn release_group_on_reset(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    let cb = join_cb(12)?;
    pg::on_reset(a, cb, b)?;
    Ok(0)
}
pub fn packed_bytes(a: u64) -> Result<(u64, u64), SiftError> {
    let ap = pg::packed_bytes(a)?;
    Ok(((ap.data) as usize as u64, ap.len))
}
pub fn slot_attr(a: *mut PgNode, b: u64) -> Result<(u64, u64), SiftError> {
    let ap = pg::slot_attr(a, b as i64)?;
    Ok((ap.value, ap.is_null))
}
pub fn minimal_tuple(a: *mut PgNode) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let ap = pg::minimal_tuple(a)?;
    Ok((ap.tuple, ap.len.cast()))
}
pub fn planner_cost_units(a: *mut PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [5], p = [a])?;
    Ok((
        ap.rows.to_bits(),
        ap.cost.to_bits(),
        ap.startup.to_bits(),
        ap.total.to_bits(),
    ))
}
pub fn release_join_on_reset(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    let cb = join_cb(13)?;
    pg::on_reset(a, cb, b)?;
    Ok(0)
}
pub fn execute_join_cb(a: *mut PgNode, b: *mut PgNode) -> Result<u64, SiftError> {
    let cb = join_cb(11)?;
    pg::on_reset(a, cb, b)?;
    Ok(0)
}
pub fn vec_datum_res(
    a: *mut PgNode,
    b: u64,
    value0: u64,
    value1: u64,
) -> Result<(u64, u64), SiftError> {
    unsafe {
        let (datum, null) = ext::vec_datum_res(&*a.cast(), b as u16, value0 as u32, value1 as i32)?;
        Ok((datum, u64::from(null)))
    }
}
pub fn store_attribute_info(
    a: *mut PgNode,
    b: u64,
    value0: u64,
    value1: u64,
) -> Result<(u64, u64), SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec::default();
    host_op!(
        ap,
        join_exec,
        u = [11, value1],
        p = [a],
        i = [b as i64, value0 as i64]
    )?;
    Ok((ap.action, ap.tag))
}
pub fn dimension_cache_open(
    a: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: u64,
    value3: u64,
    value4: u64,
) -> Result<(u64, u64), SiftError> {
    let args = [
        (value0) as usize as u64,
        (value1) as usize as u64,
        value2,
        value3,
        value4,
    ];
    let ap = dimcache_exec(a, 0, args.as_ptr().cast_mut().cast())?;
    Ok((ap.kind as u64, ap.action))
}
fn dimcache_exec(
    a: *mut PgNode,
    kind: i64,
    args_ptr: *mut PgNode,
) -> Result<crate::plan::host::operations::ApJoinExec, SiftError> {
    let mut ap = crate::plan::host::operations::ApJoinExec {
        action: 12,
        join: a.cast(),
        kind: kind,
        ..Default::default()
    };
    host_op!(ap, join_exec, p[2] = [args_ptr])?;
    Ok(ap)
}
pub fn dimcache_whole_table(a: *mut PgNode, b: u64) -> Result<(u64, u64), SiftError> {
    let mut att = 0i16;
    let p = crate::plan::host::invoke::ptr_ptr_int_ptr(
        ext::sift_dimcache_whole_table as *mut PgNode,
        a,
        b,
        (&raw mut att).cast(),
    )?;
    Ok(((p) as usize as u64, i64::from(att) as u64))
}
pub fn dimension_cache_find(
    a: *mut PgNode,
    value0: *mut PgNode,
    value1: u64,
    value2: *mut PgNode,
) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let args = [value0, value1 as usize as *mut PgNode, value2];
    let ap = dimcache_exec(a, 1, args.as_ptr().cast_mut().cast())?;
    Ok((ap.join.cast(), ap.action as usize as *mut PgNode))
}
pub fn dimension_cache_insert(
    a: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: *mut PgNode,
    value3: *mut PgNode,
    value4: *mut PgNode,
    value5: *mut PgNode,
) -> Result<u64, SiftError> {
    let args = [value0, value1, value2, value3, value4, value5];
    let _ = dimcache_exec(a, 2, args.as_ptr().cast_mut().cast())?;
    Ok(0)
}
pub fn dimension_cache_publish(
    a: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: *mut PgNode,
    value3: *mut PgNode,
    value4: *mut PgNode,
    value5: *mut PgNode,
    value6: *mut PgNode,
    value7: *mut PgNode,
) -> Result<u64, SiftError> {
    let args = [
        value0, value1, value2, value3, value4, value5, value6, value7,
    ];
    let _ = dimcache_exec(a, 3, args.as_ptr().cast_mut().cast())?;
    Ok(0)
}
pub fn dimension_cache_scope(
    a: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: *mut PgNode,
) -> Result<u64, SiftError> {
    let args = [value0, value1, value2];
    unsafe {
        let mut ap = crate::plan::host::operations::ApScopeExec::default();
        let out = 0u64;
        ap.action = 6;
        ap.mode = 3;
        ap.scope = a.cast();
        ap.context = args.as_ptr().cast_mut().cast();
        operations::scope_exec(&mut ap)?;
        if !value1.is_null() {
            core::ptr::write_unaligned(value1.cast::<i64>(), ap.action as i64);
        }
        if !value2.is_null() {
            core::ptr::write_unaligned(value2.cast::<i64>(), ap.mode as i64);
        }
        Ok(out)
    }
}
pub fn store_ops_for_oid(a: u64, b: u64) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let ops = {
        unsafe {
            pg_try_call(|| {
                hooks::sift_store_ops_for_oid((a) as u32, (b) != 0)
                    .cast_mut()
                    .cast::<sift_abi::PgNode>()
            })
        }?
    };
    if !ops.is_null() {
        let z = fd_get(ops, FD_SIFTSTOREOPS_ZONE);
        let sc = fd_ptr(ops, FD_SIFTSTOREOPS_SCOPE);
        let mut ea = crate::plan::host::operations::ApScopeExec::default();
        host_op!(ea, scope_exec, u = [6, 100], p = [ops])?;
        let has_rk = ((ea.action >> 6) & 1) != 0;
        let has_conn = fd_get(ops, FD_SIFTSTOREOPS_CONN) != 0;
        let _ = sc;
        out = [
            (ops) as usize as u64,
            u64::from(z != 0),
            u64::from(has_conn),
            u64::from(has_rk),
        ];
    }
    Ok((out[0], out[1], out[3]))
}
pub fn lead_heap_att(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value3: *mut PgNode,
    value6: *mut PgNode,
) -> Result<(u64, u64), SiftError> {
    let lead = i64::from(unsafe { ext::sift_agg_lead_heap_att(value3.cast()) }?) as u64;
    join_key_share(a, b, lead, [value0, value1, value6])
}
pub fn agg_cost(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value2: u64,
) -> Result<(u64, u64), SiftError> {
    let (mut open, mut scan) = (0.0f64, 0.0f64);
    let op = (&raw mut open).cast::<c_void>();
    let sc = (&raw mut scan).cast::<c_void>();
    let [x, y, z] = [value0, value1, value2 as usize as *mut PgNode];
    unsafe {
        ext::sift_agg_agg_cost(
            a.cast(),
            b.cast(),
            x.cast(),
            y.cast(),
            f64::from_bits((z) as usize as u64),
            op.cast(),
            sc.cast(),
        )
    }?;
    Ok((open.to_bits(), scan.to_bits()))
}
pub fn table_spec_cost(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: u64,
    value1: *mut PgNode,
    value2: u64,
) -> Result<(u64, u64), SiftError> {
    let (mut open, mut scan) = (0.0f64, 0.0f64);
    let op = (&raw mut open).cast::<c_void>();
    let sc = (&raw mut scan).cast::<c_void>();
    let [x, y, z] = [value0, (value1) as usize as u64, value2];
    unsafe {
        pg_try_call(|| {
            ext::sift_agg_table_spec_cost(
                a.cast(),
                b.cast(),
                (x) as u32,
                (y as usize as *mut PgNode).cast(),
                f64::from_bits(z),
                op.cast(),
                sc.cast(),
            );
        })
    }?;
    Ok((open.to_bits(), scan.to_bits()))
}
pub fn group_spill_cost(a: *mut PgNode, b: u64, value0: u64) -> Result<u64, SiftError> {
    let mut dv = 0.0f64;
    Ok(unsafe {
        pg_try_call(|| {
            (ext::sift_agg_group_spill_cost(
                a.cast(),
                f64::from_bits(b),
                f64::from_bits(value0),
                (&raw mut dv).cast(),
            ))
            .to_bits()
        })
    }?)
}
pub fn interval_day_bounds(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
) -> Result<(u64, u64, u64), SiftError> {
    let (mut lo, mut hi) = (0i64, 0i64);
    let ok = unsafe {
        pg_try_call(|| {
            u64::from(ext::agg_interval_day_bounds(
                a.cast(),
                b.cast(),
                value0.cast(),
                (&raw mut lo).cast(),
                (&raw mut hi).cast(),
            ))
        })
    }?;
    Ok((ok, lo as u64, hi as u64))
}
pub fn base_lead_att(
    a: *mut PgNode,
    b: *mut PgNode,
    value0: *mut PgNode,
    value1: *mut PgNode,
    value3: u64,
    value4: u64,
    value5: *mut PgNode,
    value6: *mut PgNode,
) -> Result<(u64, u64), SiftError> {
    let lead = {
        unsafe {
            pg_try_call(|| {
                (ext::sift_agg_base_lead_att((value3) as u32, (value4) != 0, value5.cast())) as i64
                    as u64
            })
        }?
    };
    join_key_share(a, b, lead, [value0, value1, value6])
}
pub fn cte_fold_consts(a: u64) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let mut f: *mut PgNode = ptr::null_mut();
    let ok = unsafe {
        pg_try_call(|| {
            u64::from(ext::sift_cte_fold_consts(
                (a as usize as *mut PgNode).cast(),
                (&raw mut f).cast(),
            ))
        })
    }? as usize as *mut PgNode;
    Ok((ok, f))
}
pub fn doc_present_var(a: *mut PgNode, b: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let mut iv = 0;
    Ok(unsafe {
        pg_try_call(|| {
            (ext::sift_agg_doc_present_var(a.cast(), b.cast(), (&raw mut iv).cast()))
                .cast::<sift_abi::PgNode>()
        })
    }?)
}
pub fn stat_int_span(a: *mut PgNode, b: *mut PgNode) -> Result<[u64; 4], SiftError> {
    let (mut lo, mut hi) = (0i64, 0i64);
    let ok = u64::from(unsafe {
        ext::sift_agg_stat_int_span(
            a.cast(),
            b.cast(),
            true,
            (&raw mut lo).cast(),
            (&raw mut hi).cast(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        )
    }?);
    Ok([ok, lo as u64, hi as u64, 0])
}
fn join_key_share(
    root: *mut PgNode,
    rel: *mut PgNode,
    lead: u64,
    [fact, dimension, distinct]: [*mut PgNode; 3],
) -> Result<(u64, u64), SiftError> {
    let mut rows = 0.0f64;
    let share = unsafe {
        pg_try_call(|| {
            (ext::sift_agg_join_key_share(
                root.cast(),
                rel.cast(),
                (lead) as i16,
                fact.cast(),
                dimension.cast(),
                distinct.cast(),
                (&raw mut rows).cast(),
            ))
            .to_bits()
        })
    }?;
    Ok((share, rows.to_bits()))
}
pub fn storeops_conn(a: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(
        !a.is_null() && fd_get(a, FD_SIFTSTOREOPS_CONN) != 0,
    ))
}
pub fn store_ops_require(relid: u64, is_table: u64) -> Result<*mut PgNode, SiftError> {
    unsafe {
        pg_try_call(|| {
            hooks::sift_store_ops_require(relid as u32, is_table != 0)
                .cast_mut()
                .cast::<sift_abi::PgNode>()
        })
    }
}
