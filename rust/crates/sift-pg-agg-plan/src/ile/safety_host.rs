//! `IleSafetyHost`: Rust `TreeHost` + `RaiseHost` implementation replacing
//! `sift_agg_safety_*` C callbacks.

use super::native;
use crate::abi::consts::RTE_SUBQUERY;
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::plan::host;
use crate::plan::join::pg::u64_p;
use crate::plan::node::misc;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgList;
use sift_pg_agg_exec::shared::fields;
use sift_pg_core::sys::crt::host_cb as native_ast;

use sift_abi::pg::BOOLOID;
use sift_col_am::agg_heavy::may_raise::{
    AppendChild, Call, CallScope, CaseParts, PlannedRte, QueryParts, RaiseHost, RaiseWalk,
    SubLinkInfo, SubPlanInfo, Volatility,
};
use sift_col_am::agg_heavy::tree::{CteRef, QueryWalk, RteSecurity, TreeHost};
use sift_host::SiftError;

use crate::hooks::{pg_children, pg_node_list};
use crate::ile_pg_entry;

use super::call_raises::{
    ext_call_raises_impl, hashed_test_raises_with, inner_quals_impl, node_raises_itself_impl,
    op_support_raises_with, query_derives_raising_impl, rte_raises_itself_impl,
    sublink_accumulates_arrays_impl,
};
use super::safety::{
    aggref_raises_impl, indexed_expr_impl, initplan_of_impl, initplan_ok_impl, limit_raises_impl,
    list_to_u64s, query_one_row_impl, query_sorts_raise_impl, rte_has_rls_impl,
    winfunc_raises_impl,
};
use crate::abi::consts::RTE_CTE;
use crate::abi::consts::{
    BTORDER_PROC, F_JSONB_BUILD_ARRAY_ANY, F_JSONB_BUILD_OBJECT_ANY, PARAM_EXTERN, RELOPT_BASEREL,
};
use crate::ile::pg::TAG_CONST;
use crate::ile::pg::TAG_FUNCEXPR;
use crate::ile::pg::TAG_OPEXPR;
use crate::ile::pg::TAG_SCALAR_ARRAY_OP;
use crate::ile::pg::copy_object;
use crate::ile::pg::cstr_ref;
use crate::ile::pg::expr_type;
use crate::ile::pg::list_append;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::node_tag;
use crate::ile::pg::u64_ptr;

const F_JSON_BUILD_ARRAY_ANY: u32 = 3198;
const F_JSON_BUILD_OBJECT_ANY: u32 = 3200;
const SAFETY_HOST_TAG_DISTINCTEXPR: i32 = 28;
const TAG_NULLIFEXPR: i32 = 29;

/* ---- 5. `IleSafetyHost`: Rust `TreeHost` + `RaiseHost` (replaces `sift_agg_safety_*` C hooks) ---- */

#[derive(Copy, Clone, Debug)]
pub struct IleSafetyHost;

/// Stack-allocated `TreeHost` wrapper for `query_has_rls` that memoizes verified
/// non-RLS `(relid, owner)` pairs across RTEs, subqueries, and CTEs in a single walk.
pub(super) struct RlsSafetyHost {
    safe: core::cell::RefCell<([(u32, u32); 16], usize)>,
}

impl RlsSafetyHost {
    #[inline]
    pub(super) fn new() -> Self {
        Self {
            safe: core::cell::RefCell::new(([(0, 0); 16], 0)),
        }
    }
}

fn try_visit_rte_children(
    rte: u64,
    examine_before: bool,
    ignore_rt_subqueries: bool,
    found: &mut impl FnMut(u64) -> Result<bool, SiftError>,
) -> Result<Option<bool>, SiftError> {
    use crate::plan::host::client::read;
    if rte == 0 {
        return Ok(Some(false));
    }
    if examine_before && found(rte)? {
        return Ok(Some(true));
    }
    let rp = rte as usize as *const sift_abi::PgNode;
    let kid = match read::rte_kind(rp) as i32 {
        0 => u64_p(read::rte_tablesample(rp)),
        1 => {
            if ignore_rt_subqueries {
                0
            } else {
                u64_p(read::rte_subquery(rp))
            }
        }
        2 => u64_p(read::rte_joinaliasvars(rp)),
        3 => u64_p(read::rte_functions(rp)),
        4 => read::rte_tablefunc(rp),
        5 => u64_p(read::rte_values_lists(rp)),
        6 | 7 | 8 => 0,
        _ => return Ok(None),
    };
    if kid != 0 && found(kid)? {
        return Ok(Some(true));
    }
    let sq = u64_p(read::rte_security_quals(rp));
    if sq != 0 && found(sq)? {
        return Ok(Some(true));
    }
    Ok(Some(false))
}

fn try_visit_select_query_children(
    query: u64,
    walk: QueryWalk,
    found: &mut impl FnMut(u64) -> Result<bool, SiftError>,
) -> Result<Option<bool>, SiftError> {
    use crate::plan::host::client::{fd_get, ptr_list_slice, read};
    use crate::plan::host::fields::FD_QUERY_HASGROUPRTE;
    let qp = query as usize as *const sift_abi::PgNode;
    if read::query_command_type(qp) != 1 || fd_get(qp, FD_QUERY_HASGROUPRTE) != 0 {
        return Ok(None);
    }
    let fields = [
        u64_p(read::query_target_list(qp)),
        u64_p(read::query_jointree(qp)),
        u64_p(read::query_set_operations(qp)),
        u64_p(read::query_having_qual(qp)),
        u64_p(read::query_limit_offset(qp)),
        u64_p(read::query_limit_count(qp)),
        u64_p(read::query_window_clause(qp)),
    ];
    for child in fields {
        if child != 0 && found(child)? {
            return Ok(Some(true));
        }
    }
    if !matches!(walk, QueryWalk::Expressions) {
        let ctes = u64_p(read::query_cte_list(qp));
        if ctes != 0 && found(ctes)? {
            return Ok(Some(true));
        }
    }
    let examine_before = matches!(walk, QueryWalk::RtesBefore);
    let ignore_rt_subqueries = matches!(walk, QueryWalk::Expressions);
    for &rte in ptr_list_slice(read::query_rtable(qp).cast_const()) {
        match try_visit_rte_children(rte, examine_before, ignore_rt_subqueries, found)? {
            Some(true) => return Ok(Some(true)),
            Some(false) => {}
            None => return Ok(None),
        }
    }
    Ok(Some(false))
}

impl TreeHost for RlsSafetyHost {
    #[inline]
    fn tag(&self, node: u64) -> Result<u64, SiftError> {
        IleSafetyHost.tag(node)
    }
    #[inline]
    fn children(&self, node: u64) -> Result<sift_host::StackVec<u64, 16>, SiftError> {
        IleSafetyHost.children(node)
    }
    #[inline]
    fn any_child(
        &self,
        node: u64,
        found: impl FnMut(u64) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        IleSafetyHost.any_child(node, found)
    }
    #[inline]
    fn query_children(&self, query: u64, walk: QueryWalk) -> Result<Vec<u64>, SiftError> {
        IleSafetyHost.query_children(query, walk)
    }
    #[inline]
    fn any_query_child(
        &self,
        query: u64,
        walk: QueryWalk,
        found: impl FnMut(u64) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        IleSafetyHost.any_query_child(query, walk, found)
    }
    #[inline]
    fn param_kind(&self, param: u64) -> Result<u32, SiftError> {
        IleSafetyHost.param_kind(param)
    }
    #[inline]
    fn levels_up(&self, node: u64) -> Result<u32, SiftError> {
        IleSafetyHost.levels_up(node)
    }
    #[inline]
    fn cte_ref(&self, rte: u64) -> Result<Option<CteRef>, SiftError> {
        IleSafetyHost.cte_ref(rte)
    }
    #[inline]
    fn parent_root(&self, root: u64) -> Result<u64, SiftError> {
        IleSafetyHost.parent_root(root)
    }
    #[inline]
    fn root_parse(&self, root: u64) -> Result<u64, SiftError> {
        IleSafetyHost.root_parse(root)
    }
    #[inline]
    fn has_row_security(&self, query: u64) -> Result<bool, SiftError> {
        IleSafetyHost.has_row_security(query)
    }
    #[inline]
    fn rte_security(&self, query: u64) -> Result<Vec<RteSecurity>, SiftError> {
        IleSafetyHost.rte_security(query)
    }
    fn any_rte_security(
        &self,
        query: u64,
        mut found: impl FnMut(RteSecurity) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        let rts = host::client::ptr_list_slice(pg_fields::rtable(query as *const _).cast_const());
        for &rte in rts {
            let rp = rte as usize as *const sift_abi::PgNode;
            let sub = if host::client::read::rte_kind(rp) == u64::from(RTE_SUBQUERY) {
                host::client::read::rte_subquery(rp).cast::<sift_abi::PgNode>()
            } else {
                ptr::null_mut::<c_void>().cast()
            };
            let secured = {
                let mut guard = self.safe.borrow_mut();
                let (cache, len) = &mut *guard;
                super::safety::rte_has_rls_cached(u64_ptr(query), u64_ptr(rte), true, cache, len)?
            };
            if found(RteSecurity {
                secured,
                subquery: u64_p(sub),
            })? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    #[inline]
    fn cte_queries(&self, query: u64) -> Result<Vec<u64>, SiftError> {
        IleSafetyHost.cte_queries(query)
    }
    #[inline]
    fn any_cte_query(
        &self,
        query: u64,
        found: impl FnMut(u64) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        IleSafetyHost.any_cte_query(query, found)
    }
    #[inline]
    fn has_sublinks(&self, query: u64) -> Result<bool, SiftError> {
        IleSafetyHost.has_sublinks(query)
    }
}

impl TreeHost for IleSafetyHost {
    #[inline]
    fn tag(&self, node: u64) -> Result<u64, SiftError> {
        Ok(pg_fields::tag(node as *const _))
    }
    fn children(&self, node: u64) -> Result<sift_host::StackVec<u64, 16>, SiftError> {
        use crate::plan::host::client::{ptr_list_slice, read};
        let tag = read::node_tag(node as usize as *const sift_abi::PgNode) as i32;
        let layout = sift_pg_sys::pg_layout();
        if tag == layout.t_var || tag == layout.t_const || tag == layout.t_param {
            return Ok(sift_host::StackVec::new());
        }
        if tag == layout.t_list {
            let mut items = sift_host::StackVec::new();
            for &item in ptr_list_slice(node as *const _) {
                if item != 0 {
                    items.push(item);
                }
            }
            return Ok(items);
        }
        let mut out = sift_host::StackVec::new();
        if let Ok(Some(_)) = crate::plan::host::client::try_visit_expr_children::<
            core::convert::Infallible,
        >(node as usize as *mut sift_abi::PgNode, false, |val| {
            out.push(crate::ile::pg::ptr_u64(val));
            Ok(false)
        }) {
            return Ok(out);
        }
        sift_pg_core::sys::crt::host_cb::with_pg_children(node, 0, 0, true, |items| {
            Ok(sift_host::StackVec::from_slice(items))
        })
    }
    fn any_child(
        &self,
        node: u64,
        mut found: impl FnMut(u64) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        let tag = crate::plan::host::client::read::node_tag(node as usize as *const c_void) as i32;
        let layout = sift_pg_sys::pg_layout();
        if tag == layout.t_var || tag == layout.t_const || tag == layout.t_param {
            return Ok(false);
        }
        if let Some(hit) = host::client::try_visit_expr_children(
            node as usize as *mut sift_abi::PgNode,
            false,
            |child| found(child as usize as u64),
        )? {
            return Ok(hit);
        }
        sift_pg_core::sys::crt::host_cb::with_pg_children(node, 0, 0, true, |items| {
            for &item in items {
                if found(item)? {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }
    fn query_children(&self, query: u64, walk: QueryWalk) -> Result<Vec<u64>, SiftError> {
        let fl = match walk {
            QueryWalk::All => 0,
            QueryWalk::RtesBefore => leaf::examine_rtes()? as i32,
            QueryWalk::Expressions => leaf::skip_subqueries()? as i32,
        };
        pg_children(query, 1, fl, false)
    }
    fn any_query_child(
        &self,
        query: u64,
        walk: QueryWalk,
        mut found: impl FnMut(u64) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        if let Some(hit) = try_visit_select_query_children(query, walk, &mut found)? {
            return Ok(hit);
        }
        let fl = match walk {
            QueryWalk::All => 0,
            QueryWalk::RtesBefore => leaf::examine_rtes()? as i32,
            QueryWalk::Expressions => leaf::skip_subqueries()? as i32,
        };
        sift_pg_core::sys::crt::host_cb::with_pg_children(query, 1, fl, false, |items| {
            for &item in items {
                if found(item)? {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }
    fn param_kind(&self, param: u64) -> Result<u32, SiftError> {
        Ok((native_ast::param(param as *const _) & 0xff) as u32)
    }
    fn levels_up(&self, node: u64) -> Result<u32, SiftError> {
        Ok(leaf::levels_up(node)? as u32)
    }
    fn cte_ref(&self, rte: u64) -> Result<Option<CteRef>, SiftError> {
        use crate::plan::host::client::read;
        let p = rte as usize as *const sift_abi::PgNode;
        Ok((read::rte_kind(p) == RTE_CTE).then_some(CteRef {
            levels_up: read::rte_ctelevelsup(p) as u32,
            self_reference: read::rte_self_reference(p) != 0,
        }))
    }
    fn parent_root(&self, root: u64) -> Result<u64, SiftError> {
        Ok(u64_p(host::client::read::planner_parent(
            root as usize as *const sift_abi::PgNode,
        )))
    }
    fn root_parse(&self, root: u64) -> Result<u64, SiftError> {
        Ok(u64_p(host::client::read::planner_parse(
            root as usize as *const sift_abi::PgNode,
        )))
    }
    fn has_row_security(&self, query: u64) -> Result<bool, SiftError> {
        Ok(
            host::client::read::query_has_row_security(query as usize as *const sift_abi::PgNode)
                != 0,
        )
    }
    fn rte_security(&self, query: u64) -> Result<Vec<RteSecurity>, SiftError> {
        let rts = host::client::ptr_list_slice(pg_fields::rtable(query as *const _).cast_const());
        let mut out = Vec::with_capacity(rts.len());
        for &rte in rts {
            let rp = rte as usize as *const sift_abi::PgNode;
            let sub = if host::client::read::rte_kind(rp) == u64::from(RTE_SUBQUERY) {
                host::client::read::rte_subquery(rp).cast::<sift_abi::PgNode>()
            } else {
                ptr::null_mut::<c_void>().cast()
            };
            out.push(RteSecurity {
                secured: rte_has_rls_impl(u64_ptr(query), u64_ptr(rte), true)?,
                subquery: u64_p(sub),
            });
        }
        Ok(out)
    }
    fn any_rte_security(
        &self,
        query: u64,
        mut found: impl FnMut(RteSecurity) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        let rts = host::client::ptr_list_slice(pg_fields::rtable(query as *const _).cast_const());
        for &rte in rts {
            let rp = rte as usize as *const sift_abi::PgNode;
            let sub = if host::client::read::rte_kind(rp) == u64::from(RTE_SUBQUERY) {
                host::client::read::rte_subquery(rp).cast::<sift_abi::PgNode>()
            } else {
                ptr::null_mut::<c_void>().cast()
            };
            if found(RteSecurity {
                secured: rte_has_rls_impl(u64_ptr(query), u64_ptr(rte), true)?,
                subquery: u64_p(sub),
            })? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn cte_queries(&self, query: u64) -> Result<Vec<u64>, SiftError> {
        let cl = host::client::read::query_cte_list(query as usize as *const sift_abi::PgNode);
        let slice = host::client::ptr_list_slice(cl.cast_const());
        let mut out = Vec::with_capacity(slice.len());
        for &cte in slice {
            out.push(host::client::read::cte_query(
                cte as usize as *const sift_abi::PgNode,
            ));
        }
        Ok(out)
    }
    fn any_cte_query(
        &self,
        query: u64,
        mut found: impl FnMut(u64) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        let cl = host::client::read::query_cte_list(query as usize as *const sift_abi::PgNode);
        for &cte in host::client::ptr_list_slice(cl.cast_const()) {
            if found(host::client::read::cte_query(
                cte as usize as *const sift_abi::PgNode,
            ))? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn has_sublinks(&self, query: u64) -> Result<bool, SiftError> {
        Ok(((native_ast::query_flags(query as *const _) >> 4) & 1) != 0)
    }
}

struct InlineSubxactCtx<'a> {
    walk: &'a mut RaiseWalk,
    call: &'a Call,
    raises: bool,
}

unsafe extern "C" fn inline_run_tramp(arg: *mut sift_abi::PgNode) {
    ile_pg_entry!((), {
        // SAFETY: `arg` points to `InlineSubxactCtx` on caller stack.
        let ctx = unsafe { &mut *arg.cast::<InlineSubxactCtx<'_>>() };
        ctx.raises = ctx.walk.inlined_body_raises(&IleSafetyHost, ctx.call)?;
        Ok(())
    })
}

impl RaiseHost for IleSafetyHost {
    fn rte_raises_itself(&self, rte: u64) -> Result<bool, SiftError> {
        rte_raises_itself_impl(u64_ptr(rte))
    }
    fn node_raises_itself(&self, node: u64) -> Result<bool, SiftError> {
        node_raises_itself_impl(u64_ptr(node))
    }
    fn check_stack(&self) -> Result<(), SiftError> {
        leaf::check_stack().map(drop)
    }
    fn query_refused(&self, query: u64, check_permissions: bool) -> Result<bool, SiftError> {
        let qw = fields::query((query as usize as *const sift_abi::PgNode).cast());
        let fl = qw[7];
        if (fl & 16) == 0 || (fl & 4) != 0 || (fl & 8) != 0 || (fl & 2) != 0 {
            return Ok(true);
        }
        let lc = pg_fields::limit(query as *const _).cast();
        if limit_raises_impl(lc)? || limit_raises_impl(u64_ptr(qw[6]))? {
            return Ok(true);
        }
        if check_permissions && !native::rls_bool(2, qw[1], qw[2])? {
            return Ok(true);
        }
        Ok(query_sorts_raise_impl(u64_ptr(query))? || query_derives_raising_impl(u64_ptr(query))?)
    }
    fn query_parts(&self, query: u64) -> Result<QueryParts, SiftError> {
        let qp = query as usize as *const sift_abi::PgNode;
        Ok(QueryParts {
            jointree: u64_p(host::client::read::query_jointree(qp)),
            set_operations: u64_p(host::client::read::query_set_operations(qp)),
        })
    }
    fn output_children(&self, query: u64) -> Result<Vec<u64>, SiftError> {
        let l = native::query_children_ptr(query as *mut _)?;
        list_to_u64s(l.cast())
    }
    fn inner_quals(&self, jointree: u64) -> Result<u64, SiftError> {
        Ok(u64_p(inner_quals_impl(u64_ptr(jointree))?))
    }
    fn one_row(&self, query: u64) -> Result<bool, SiftError> {
        query_one_row_impl(u64_ptr(query))
    }
    fn and_clause(&self, left: u64, right: u64) -> Result<u64, SiftError> {
        native_ast::conjunction(left as *const _, right as *const _)
    }
    fn subplan(&self, node: u64) -> Result<SubPlanInfo, SiftError> {
        let w = fields::subplan((node as usize as *const sift_abi::PgNode).cast());
        Ok(SubPlanInfo {
            plan_id: w[0] as u32,
            kind: w[1] as u32,
            first_col_type: w[2] as u32,
            hashed: w[3] != 0,
            testexpr: w[4],
        })
    }
    fn subroot(&self, glob: u64, plan_id: u32) -> Result<u64, SiftError> {
        let srs =
            u64_ptr::<c_void>(fields::global((glob as usize as *const sift_abi::PgNode).cast())[0]);
        Ok(u64_p(list_nth(
            srs.cast_const().cast(),
            (plan_id as i32) - 1,
        )?))
    }
    fn root_glob(&self, root: u64) -> Result<u64, SiftError> {
        Ok(fields::planner((root as usize as *const sift_abi::PgNode).cast())[2])
    }
    fn sublink(&self, node: u64) -> Result<SubLinkInfo, SiftError> {
        Ok(SubLinkInfo {
            kind: native_ast::link_type(node as *const _) as u32,
            subselect: native_ast::subselect(node as *const _),
            testexpr: native_ast::link_test(node as *const _),
        })
    }
    fn first_column_type(&self, query: u64) -> Result<u32, SiftError> {
        let tl = pg_fields::targets(query as *const _);
        let ex = pg_fields::target_expr((list_nth(tl, 0)?) as *const _).cast::<sift_abi::PgNode>();
        expr_type(ex)
    }
    fn accumulates_arrays(&self, kind: u32, column_type: u32) -> Result<bool, SiftError> {
        sublink_accumulates_arrays_impl(kind, column_type)
    }
    fn hashed_test_raises(&self, testexpr: u64, walk: &mut RaiseWalk) -> Result<bool, SiftError> {
        hashed_test_raises_with(u64_ptr(testexpr), |fid, args, ty, ic| {
            let call = Call {
                fid,
                args: u64_p(args),
                result: ty,
                input_collation: ic,
                ..Call::default()
            };
            walk.support_raises(self, call)
        })
    }
    fn exec_param_raises(&self, inits: u64, param: u64) -> Result<bool, SiftError> {
        if initplan_of_impl(u64_ptr(inits), u64_ptr(param))?.is_null() {
            return Ok(false);
        }
        Ok(!initplan_ok_impl(u64_ptr(inits), u64_ptr(param))?)
    }
    fn aggregate_raises(&self, aggref: u64) -> Result<bool, SiftError> {
        aggref_raises_impl(u64_ptr(aggref))
    }
    fn window_func_raises(&self, window_func: u64) -> Result<bool, SiftError> {
        winfunc_raises_impl(u64_ptr(window_func))
    }
    fn case_parts(&self, node: u64) -> Result<CaseParts, SiftError> {
        let wl = host::client::ptr_list_slice(native_ast::case_arms(node as *const _) as *const _);
        let mut whens = sift_host::StackVec::with_capacity(wl.len());
        for &w in wl {
            whens.push((
                native_ast::when_expr(w as *const _),
                native_ast::when_result(w as *const _),
            ));
        }
        Ok(CaseParts {
            arg: native_ast::case_arg(node as *const _),
            whens,
            default: native_ast::case_default(node as *const _),
        })
    }
    fn row_compare_calls(&self, node: u64) -> Result<Vec<Call>, SiftError> {
        let w = fields::row_compare((node as usize as *const sift_abi::PgNode).cast());
        let (opnos, opfs, colls, largs, rargs) = (
            u64_ptr::<c_void>(w[0]),
            u64_ptr::<c_void>(w[1]),
            u64_ptr::<c_void>(w[2]),
            u64_ptr::<c_void>(w[3]),
            u64_ptr::<c_void>(w[4]),
        );
        let n = list_len(opnos.cast_const().cast())?;
        let mut out = Vec::with_capacity(n.max(0) as usize);
        for i in 0..n {
            let opno = host::client::list_oid(opnos.cast(), i as i64);
            let opf = host::client::list_oid(opfs.cast(), i as i64);
            let ic = host::client::list_oid(colls.cast(), i as i64) as u32;
            let tw = native::operators_raw(2, opno, 0, 0, 0)?;
            let fid = leaf::family_proc(opf, tw[0], tw[1], BTORDER_PROC)? as u32;
            let pair = leaf::list_pair(
                list_nth(largs.cast_const().cast(), i)?,
                list_nth(rargs.cast_const().cast(), i)?,
            )?;
            out.push(Call {
                fid,
                args: pair,
                result: 23,
                input_collation: ic,
                ..Call::default()
            });
        }
        Ok(out)
    }
    fn min_max_call(&self, node: u64) -> Result<Call, SiftError> {
        let w = fields::min_max((node as usize as *const sift_abi::PgNode).cast());
        let cmp_proc = native::type_cache_raw(w[0])?[2] as u32;
        Ok(Call {
            fid: cmp_proc,
            args: w[2],
            result: 23,
            input_collation: w[1] as u32,
            ..Call::default()
        })
    }
    fn call_of(&self, node: u64) -> Result<Option<Call>, SiftError> {
        match node_tag(u64_ptr(node))? {
            TAG_FUNCEXPR => {
                let fid = pg_fields::function(node as *const _) as u32;
                let args = pg_fields::func_args(node as *const _);
                let ic = pg_fields::func_collation(node as *const _) as u32;
                let res = pg_fields::result_type(node as *const _) as u32;
                let variadic =
                    native::expression_bool(node as usize as *mut sift_abi::PgNode, 17, 0)?;
                let coll = leaf::function_collation(node as usize as *mut sift_abi::PgNode)? as u32;
                Ok(Some(Call {
                    fid,
                    args: u64_p(args),
                    result: res,
                    collation: coll,
                    input_collation: ic,
                    inlinable: !variadic,
                    unfolded: false,
                }))
            }
            TAG_OPEXPR | SAFETY_HOST_TAG_DISTINCTEXPR | TAG_NULLIFEXPR => {
                let is_op = node_tag(u64_ptr(node))? == TAG_OPEXPR;
                let w = native::expression_raw(node as usize as *mut sift_abi::PgNode, 0, 0)?;
                let args = pg_fields::op_args(node as *const _).cast::<sift_abi::PgNode>();
                Ok(Some(Call {
                    fid: w[0] as u32,
                    args: u64_p(args),
                    result: if is_op { w[1] as u32 } else { BOOLOID },
                    collation: if is_op { w[2] as u32 } else { 0 },
                    input_collation: w[3] as u32,
                    inlinable: true,
                    unfolded: false,
                }))
            }
            TAG_SCALAR_ARRAY_OP => {
                let w = native::expression_raw(node as usize as *mut sift_abi::PgNode, 1, 0)?;
                Ok(Some(Call {
                    fid: w[0] as u32,
                    args: w[2],
                    result: BOOLOID,
                    collation: 0,
                    input_collation: w[1] as u32,
                    inlinable: false,
                    unfolded: false,
                }))
            }
            _ => Ok(None),
        }
    }
    fn op_support_raises(&self, node: u64, walk: &mut RaiseWalk) -> Result<bool, SiftError> {
        op_support_raises_with(u64_ptr(node), |fid, args, ty, ic| {
            let call = Call {
                fid,
                args: u64_p(args),
                result: ty,
                input_collation: ic,
                ..Call::default()
            };
            walk.support_raises(self, call)
        })
    }
    fn indexed_expr(&self, node: u64, walk: &RaiseWalk) -> Result<bool, SiftError> {
        indexed_expr_impl(u64_ptr(node), &walk.queries, walk.flags.virtual_top)
    }
    fn foldable(&self, fid: u32, result: u32) -> Result<bool, SiftError> {
        Ok(leaf::volatility(fid)? == 0
            && !native::catalog_check_bool(5, u64::from(fid))?
            && result != 2249
            && native::catalog_check(6, u64::from(fid))? != 2249)
    }
    fn quiet_text_search(&self, call: &Call, queries: &[u64]) -> Result<bool, SiftError> {
        let cur = queries.last().copied().unwrap_or(0) as usize as *mut sift_abi::PgNode;
        native::setting_bool(3, u64::from(call.fid), call.args as *mut _, cur)
    }
    fn extension_call_raises(
        &self,
        call: &Call,
        scope: CallScope<'_>,
        walk: &RaiseWalk,
    ) -> Result<Option<bool>, SiftError> {
        let queries = pg_node_list(scope.queries, false)? as usize as *mut PgList;
        let rtable = match scope.queries.last() {
            Some(&q) => pg_fields::rtable(q as *const _),
            None => ptr::null_mut::<PgList>(),
        };
        let v = ext_call_raises_impl(crate::ile::call_raises_ops::ExtCallRaisesImplArgs {
            fid: call.fid,
            args: u64_ptr(call.args),
            result: call.result,
            inputcollid: call.input_collation,
            fixed_args: call.inlinable,
            quals: u64_ptr(scope.quals),
            rtable,
            queries,
            ignore_bc_trunc: walk.flags.ignore_bc_trunc,
        })?;
        Ok((v >= 0).then_some(v != 0))
    }
    fn builds_variadic_json(&self, fid: u32) -> Result<bool, SiftError> {
        Ok(matches!(
            fid,
            F_JSON_BUILD_OBJECT_ANY
                | F_JSONB_BUILD_OBJECT_ANY
                | F_JSON_BUILD_ARRAY_ANY
                | F_JSONB_BUILD_ARRAY_ANY
        ))
    }
    fn builtin_raises(
        &self,
        call: &Call,
        scope: CallScope<'_>,
        walk: &RaiseWalk,
    ) -> Result<bool, SiftError> {
        let rtable = match scope.queries.last() {
            Some(&q) => pg_fields::rtable(q as *const _),
            None => ptr::null_mut::<PgList>(),
        };
        misc::builtin_fid_raises_slice(crate::plan::node::misc::BuiltinFidRaisesSliceArgs {
            fid: call.fid,
            args: call.args as *mut _,
            result: call.result,
            inputcollid: call.input_collation,
            unfolded: call.unfolded,
            in_body: walk.in_body as i32,
            unrun: walk.flags.unrun,
            unplanned: walk.flags.unplanned,
            quals: scope.quals as *mut _,
            rtable,
            queries_slice: scope.queries,
            ignore_bc_trunc: walk.flags.ignore_bc_trunc,
        })
    }
    fn volatility(&self, fid: u32) -> Result<Volatility, SiftError> {
        Ok(match leaf::volatility(fid)? {
            0 => Volatility::Immutable,
            1 => Volatility::Stable,
            _ => Volatility::Volatile,
        })
    }
    fn polymorphic(&self, typid: u32) -> Result<bool, SiftError> {
        native::type_info_bool(7, u64::from(typid))
    }
    fn simple_sql_function(&self, fid: u32, args: u64) -> Result<bool, SiftError> {
        let n = list_len(u64_ptr(args))?;
        native::populated_bool(2, u64::from(fid), n as u64)
    }
    fn parallel_mode(&self) -> Result<bool, SiftError> {
        native::expression_bool(ptr::null_mut(), 5, 0)
    }
    fn inlined_in_subxact(&self, call: &Call, walk: &mut RaiseWalk) -> Result<bool, SiftError> {
        let saved = walk.clone();
        let mut ctx = InlineSubxactCtx {
            walk,
            call,
            raises: true,
        };
        let failed = native::subtransaction_bool(
            (inline_run_tramp as *const ()).cast_mut().cast(),
            (&raw mut ctx).cast::<sift_abi::PgNode>(),
        )?;
        if failed {
            *ctx.walk = saved;
            return Ok(true);
        }
        Ok(ctx.raises)
    }
    fn inline_call(&self, call: &Call) -> Result<(u64, Option<u64>), SiftError> {
        let args = u64_ptr::<c_void>(call.args);
        let mut ps: *mut PgList = ptr::null_mut();
        let mut pid = 0i32;
        for i in 0..list_len(args.cast_const().cast())? {
            let a = list_nth(args.cast_const().cast(), i)?;
            let item = if node_tag(a)? == TAG_CONST {
                copy_object(a)?
            } else {
                pid += 1;
                native::parameter_ptr(
                    u64::from(PARAM_EXTERN),
                    pid as u64,
                    native_ast::expr_type(a.cast())?,
                    native_ast::typmod(a.cast())?,
                    native_ast::collation(a.cast())?,
                )?
            };
            ps = list_append(ps, item)?;
        }
        let fe = native::function_ptr(
            u64::from(call.fid),
            u64::from(call.result),
            ps as *mut _,
            u64::from(call.collation),
            u64::from(call.input_collation),
        )?;
        let body = native::expression_ptr(fe, 2, 0)?;
        let kept = (node_tag(body)? == TAG_FUNCEXPR
            && pg_fields::function(body.cast()) as u32 == call.fid)
            .then_some(u64_p(fe));
        Ok((u64_p(body), kept))
    }
    fn sql_body(&self, call_expr: u64) -> Result<Vec<u64>, SiftError> {
        list_to_u64s((native::body_ptr(call_expr as *mut _)?).cast())
    }
    fn sql_body_returns(&self, last_query: u64, call_expr: u64) -> Result<bool, SiftError> {
        let tl = pg_fields::targets(last_query as *const _);
        if list_len(tl)? != 1 {
            return Ok(false);
        }
        let ex = pg_fields::target_expr((list_nth(tl, 0)?) as *const _).cast::<sift_abi::PgNode>();
        Ok(expr_type(ex)? == pg_fields::result_type(call_expr as *const _) as u32)
    }
    fn planned_rtes(&self, root: u64) -> Result<Option<Vec<PlannedRte>>, SiftError> {
        let rw = fields::planner((root as usize as *const sift_abi::PgNode).cast());
        if rw[6] == 0 {
            return Ok(None);
        }
        let parse = rw[1];
        let rtable = pg_fields::rtable(parse as *const _).cast::<sift_abi::PgNode>();
        let len = list_len(rtable)?;
        let all_base = native::planner_raw(root as *mut _)?[0] as usize as *mut sift_abi::PgNode;
        let has_setop = fields::query((parse as usize as *const sift_abi::PgNode).cast())[4] != 0;
        let base_empty = native::expression_bool(all_base, 8, 0)?;
        let arr = u64_ptr::<*mut sift_abi::PgNode>(rw[6]);
        let arr_sz = rw[7] as i32;
        let mut rtes = Vec::with_capacity(len.max(0) as usize);
        for rti in 1..=len {
            let rte = list_nth(rtable, rti - 1)?;
            let rel = if rti < arr_sz {
                // SAFETY: `rti < simple_rel_array_size`.
                unsafe { *arr.add(rti as usize) }
            } else {
                ptr::null_mut()
            };
            if rel.is_null() {
                rtes.push(PlannedRte::Skipped);
                continue;
            }
            let rte_w = fields::rte((rte).cast());
            if rte_w[0] != u64::from(RTE_SUBQUERY) {
                rtes.push(PlannedRte::Scan(u64_p(rte)));
                continue;
            }
            let rel_w = fields::relation((rel).cast());
            let is_dummy = rel_w[1] != 0;
            let skip = if has_setop || base_empty {
                rel_w[0] != RELOPT_BASEREL || is_dummy
            } else {
                !native::bitmap_bool(all_base, 1, rti as u64)?
            };
            if skip {
                rtes.push(PlannedRte::Skipped);
                continue;
            }
            let security_quals = leaf::security_quals(rte)?;
            let subroot = rel_w[2];
            let inh = (rte_w[2] & 4) != 0;
            rtes.push(if subroot != 0 {
                PlannedRte::Planned {
                    security_quals,
                    subroot,
                }
            } else if inh {
                PlannedRte::Appended {
                    security_quals,
                    rti: rti as u32,
                }
            } else if !is_dummy {
                PlannedRte::Unplanned {
                    security_quals,
                    subquery: native_ast::subquery(rte.cast()),
                }
            } else {
                PlannedRte::Dummy { security_quals }
            });
        }
        Ok(Some(rtes))
    }
    fn append_children(&self, root: u64, rti: u32) -> Result<Vec<AppendChild>, SiftError> {
        let rw = fields::planner((root as usize as *const sift_abi::PgNode).cast());
        let apps = u64_ptr::<c_void>(rw[4]);
        let arr = u64_ptr::<*mut sift_abi::PgNode>(rw[6]);
        let arr_sz = rw[7] as u32;
        let mut out = Vec::new();
        for i in 0..list_len(apps.cast_const().cast())? {
            let aw = fields::append_rel((list_nth(apps.cast_const().cast(), i)?).cast());
            let (parent, child) = (aw[0] as u32, aw[1] as u32);
            if parent != rti || child >= arr_sz {
                continue;
            }
            // SAFETY: `child < simple_rel_array_size`.
            let c = unsafe { *arr.add(child as usize) };
            if c.is_null() {
                continue;
            }
            let cw = fields::relation((c).cast());
            if cw[1] != 0 {
                continue;
            }
            if cw[3] == u64::from(RTE_SUBQUERY) && cw[2] != 0 {
                out.push(AppendChild::Planned(cw[2]));
            } else {
                let crte = native::rte_ptr(root as *mut _, u64::from(child))?;
                out.push(AppendChild::Scan(u64_p(crte)));
            }
        }
        Ok(out)
    }
    fn rtable_children(&self, query: u64) -> Result<Vec<u64>, SiftError> {
        let rtable = native_ast::rtable(query as *const _);
        let rts = host::client::ptr_list_slice(rtable as usize as *const PgList);
        let mut out = Vec::with_capacity(rts.len() * 2);
        for &rte in rts {
            if try_visit_rte_children(rte, true, false, &mut |child| {
                out.push(child);
                Ok(false)
            })?
            .is_none()
            {
                let fl = leaf::examine_rtes()? as i32;
                return pg_children(rtable, 3, fl, false);
            }
        }
        Ok(out)
    }
    fn rte_children(&self, rte: u64) -> Result<Vec<u64>, SiftError> {
        let mut out = Vec::with_capacity(4);
        if try_visit_rte_children(rte, false, false, &mut |child| {
            out.push(child);
            Ok(false)
        })?
        .is_some()
        {
            return Ok(out);
        }
        pg_children(rte, 2, 0, false)
    }
    fn find_cte(&self, owner: u64, rte: u64) -> Result<u64, SiftError> {
        let want_p = u64_ptr::<c_void>(fields::rte(rte as usize as *const c_void)[6]);
        let cl = u64_ptr::<c_void>(fields::query(owner as usize as *const c_void)[0]);
        let mut body = 0u64;
        for i in 0..list_len(cl.cast_const().cast())? {
            let cw = fields::cte((list_nth(cl.cast_const().cast(), i)?).cast());
            if crate::plan::cte::leaf::cstr_eq_u64(u64_ptr(cw[0]), want_p.cast()) {
                body = cw[2];
            }
        }
        if body == 0 {
            let want = cstr_ref(want_p.cast());
            return Err(SiftError::invariant(format!(
                "the CTE \"{}\" a scan reads is one of its query",
                want.unwrap_or("")
            )));
        }
        Ok(body)
    }
}
