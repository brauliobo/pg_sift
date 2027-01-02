use super::lat_keys::classify_expr_kind;
use super::native;
use crate::abi::consts::RTE_CTE;
use crate::guard::cstr_or_empty;
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{TAG_FUNCEXPR, TAG_OPEXPR, TAG_QUERY, list_first, list_len, node_tag, u64_ptr};
use crate::pg::planner_node;
use crate::pg::{node_ptr, planner_list, planner_operator, u64_const};
use crate::plan::bridge::ast_helpers::subqueries;
use crate::plan::host::client::bitmap;

use crate::plan::host::pg::bms_free;
use crate::plan::host::{client, pg};
use crate::plan::join::pg::u64_p;
use crate::plan::qual::jsonb::eval::doc_chain;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_exec::shared::fields;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_core::sys::crt::host_cb as native_ast;
pub fn ile_root_pg_cb(op: u32, a: u64, b: u64, c: u64) -> Result<[u64; 8], SiftError> {
    unsafe {
        let mut out = [0u64; 8];
        match op {
            1 => out[0] = classify_expr_kind(PgRef::from_raw(u64_ptr(a)))?,
            2 => out[0] = u64_p(client::node_tags(u64_ptr(a), true).4),
            3 => out[0] = native_ast::equal(a as *const _, b as *const _)?,
            4 => out[0] = u64::from(crate::ile::pg::expr_type(planner_node(&u64_ptr(a)))?),
            5 => out[0] = native_ast::base_type((a) as u32)?,
            6 => out[0] = leaf::deterministic(a)?,
            10 => out[0] = crate::plan::host::client::list_length(node_ptr(a).cast()),
            11 => {
                out[0] =
                    u64_p(sift_pg_sys::pg_list_nth_ptr::<PgNode>(a as *const _, b as usize).unwrap_or(ptr::null_mut()))
            }
            12 => out[0] = client::list_int(crate::pg::planner_ints(&(u64_ptr(a) as *mut sift_abi::PgNode)), b as i64),
            13 => out[0] = client::list_oid(crate::pg::planner_oids(&(u64_ptr(a) as *mut sift_abi::PgNode)), b as i64),
            14 => out[0] = u64_p(pg::append(u64_ptr(a), u64_ptr(b))?),
            17 => out[0] = u64_p(pg::concat(u64_ptr(a), u64_ptr(b))?),
            18 => out[0] = u64_p(pg::copy_list(u64_ptr(a))?),
            19 => out[0] = u64_p(pg::copy_tail(u64_ptr(a), b as i64)?),
            20 => out[0] = u64_p(pg::prepend(u64_ptr(b), u64_ptr(a))?),
            21 => {
                pg::free_list(u64_ptr(a))?;
            }
            30 => {
                let vp = u64_ptr::<c_void>(a);
                out[0] = client::read::var_no(vp);
                out[1] = i64::from(client::read::var_attno(vp) as i16) as u64;
                out[2] = client::read::var_levelsup(vp);
                out[3] = client::read::var_type(vp);
                out[4] = i64::from(client::read::var_typmod(vp) as i32) as u64;
                out[5] = client::read::var_collid(vp);
            }
            31 => match node_tag(planner_node(&u64_ptr(a))) {
                TAG_OPEXPR => {
                    let o0 = pg_fields::operator(planner_operator(&node_ptr(a)));
                    let opno = o0 & 0xffff_ffff;
                    let args = pg_fields::op_args(planner_operator(&node_ptr(a))).as_ptr().cast::<sift_abi::PgList>();
                    out[0] = sift_pg_base::pg::exprs::function_of(opno as u32, 0)?.into();
                    out[1] = opno;
                    out[2] = pg_fields::op_collation(planner_operator(&node_ptr(a)));
                    out[3] = 0;
                    out[4] = u64_p(args);
                    out[5] = planner_list(&args.cast()).len() as u64;
                }
                TAG_FUNCEXPR => {
                    let f0 = pg_fields::function(planner_node(&node_ptr(a)));
                    let args = pg_fields::func_args(planner_node(&node_ptr(a))).as_ptr().cast::<sift_abi::PgList>();
                    out[0] = f0 & 0xffff_ffff;
                    out[1] = 0;
                    out[2] = pg_fields::func_collation(planner_node(&node_ptr(a)));
                    out[3] = (f0 >> 32) & 1;
                    out[4] = u64_p(args);
                    out[5] = planner_list(&args.cast()).len() as u64;
                }
                _ => {}
            },
            32 => out[0] = leaf::not_arg(a)?,
            33 => out[0] = u64_p(client::read::bool_args(planner_node(&u64_ptr::<PgNode>(a).cast()))),
            34 => {
                let np = u64_ptr::<c_void>(a);
                out[0] = u64::from(client::read::null_test(planner_node(&np.cast())) == 0);
                out[1] = u64::from(client::read::null_row(planner_node(&np.cast())) != 0);
                out[2] = native_ast::null_arg(a as *const _);
            }
            35 => {
                let n = pg_fields::strip(planner_node(&node_ptr(a))).as_ptr().cast::<PgNode>();
                if let Some(value) = PgRef::<sift_pg_sys::Node>::from_raw(n.cast())
                    .and_then(|expr| expr.cast::<sift_pg_sys::pg::Const>())
                    && let Some(text) = sift_pg_base::pg::exprs::text(value)?
                {
                    out[0] = u64::from(text == cstr_or_empty(u64_ptr(b)));
                }
            }
            36 => {
                let expr = PgRef::from_raw(u64_ptr(a));
                out[0] = u64::from(super::jsonpath::variables(expr)?.is_some_and(|vars| vars.is_none()));
            }
            38 => {
                out[0] = u64::from(a != 0 && b != 0 && cstr_or_empty(u64_ptr(a)) == cstr_or_empty(u64_ptr(b)));
            }
            40 => {
                let (doc, path) = doc_chain(PgRef::from_raw(node_ptr(a)))?;
                out[0] = u64_p(doc.as_ptr());
                out[1] = u64_p(path.as_ptr());
            }
            45 => {
                let qw = fields::query(u64_const::<PgNode>(a).cast());
                out[0] = qw[1];
                out[1] = native_ast::targets(a as *const _);
                out[2] = qw[0];
                out[3] = u64::from(qw[4] != 0);
                out[4] = (native_ast::query_flags(a as *const _) >> 4) & 1;
            }
            46 => {
                let rw = fields::rte(u64_const::<PgNode>(a).cast());
                let rfl = native_ast::rte_flags(a as *const _)?;
                let is_lat = ((rfl >> 19) & 1) != 0;
                let fl = (rw[7] << 32) | u64::from(is_lat) | (u64::from((rw[2] & 2) != 0) << 1);
                out[0] = if rw[0] <= RTE_CTE { rw[0] } else { 99 };
                out[1] = rw[1];
                out[2] = fl;
                out[3] = native_ast::subquery(a as *const _);
                out[4] = rw[4];
                out[5] = rw[5];
                out[6] = child!(&u64_ptr(a), RangeTblEntry, joinaliasvars).as_ptr() as u64;
                out[7] = rw[6];
            }
            47 => {
                if list_len(planner_node(&u64_ptr(a))) == 1 {
                    let fe = fields::range_function(
                        (list_first(planner_list(&u64_ptr(a))).as_ptr().cast::<sift_abi::PgNode>()).cast(),
                    )[0] as *mut PgNode;
                    if node_tag(planner_node(&fe)) == TAG_FUNCEXPR {
                        out[0] = u64_p(fe);
                    }
                }
            }
            48 => {
                let cw = fields::cte(u64_const::<PgNode>(a).cast());
                out[0] = cw[0];
                out[1] = cw[1];
                out[2] = if node_tag(planner_node(&u64_ptr(cw[2]))) == TAG_QUERY { cw[2] } else { 0 };
            }
            49 => {
                let te = native::expression_ptr(node_ptr(a), 15, b)?;
                if !te.is_null() {
                    out[0] = pg_fields::target_info(planner_node(&te.cast())) & 1;
                    out[1] = native_ast::target_expr(te.cast());
                }
            }
            50 => {
                let raw = u64_ptr(a);
                let rte = crate::pg::required_node::<sift_pg_sys::pg::RangeTblEntry>(&raw)?;
                (*rte.as_ptr()).functions = ptr::null_mut();
            }
            60 => {
                out[0] = u64::from(super::jsonb::jp_const_numeric_impl(
                    PgRef::from_raw(u64_ptr(a)),
                    sift_pg_base::pg::borrow::PgListRef::from_raw(u64_ptr(b)),
                )?)
            }
            61 => out[0] = leaf::check_constraints(a)?,
            62 => out[0] = leaf::fetch_rte(node_ptr(a), b)?,
            63 => out[0] = u64_p(subqueries(PgRef::from_raw(node_ptr(a)), true)?.as_ptr()),
            77 => match c {
                1 => out[0] = u64::from(bitmap(u64_ptr(b)).member(a as i32)),
                2 => out[0] = leaf::bitmap_subset(node_ptr(a), b)?,
                4 => out[0] = bitmap(u64_ptr(a)).count(),
                6 => out[0] = u64_p(pg::bms_add_member(u64_ptr(a), b as i64)?),
                10 => {
                    bms_free(u64_ptr(a))?;
                }
                _ => {}
            },
            78 => out[0] = bitmap(u64_ptr(a)).next(b as i32) as u64,
            _ => {}
        }
        Ok(out)
    }
}
use crate::plan::fields::child;
