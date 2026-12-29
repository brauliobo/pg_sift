use crate::ile::call_raises;
use crate::ile::keys_src;
use crate::ile::safety;
use crate::ile::safety_pred;
use crate::plan::bridge::pt::*;
use crate::plan::cte::tree;
use crate::plan::host::client::bitmap;
use crate::plan::host::pg;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::throwing;
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
impl sift_cost::plan_tail::host::PlanTailHost for PtRestHost<'_> {
    type Error = SiftError;
    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: u64,
        d: i32,
        u: &[u64],
        i: &[i32],
    ) -> Result<[u64; 4], SiftError> {
        (self.ext_fn)(op, a, b, c, d, u, i)
    }
    fn mutate_children(&self, node: u64, kids: &[u64]) -> Result<u64, SiftError> {
        expr_replace_kids(node as usize as *mut sift_abi::PgNode, kids)
    }
    fn mutate_expr(
        &self,
        node: u64,
        f: &mut dyn FnMut(u64) -> Result<Option<u64>, SiftError>,
    ) -> Result<u64, SiftError> {
        tree::mutate_expr(node as usize as *mut sift_abi::PgNode, &mut |x| f(x))
    }
    fn inspect_tag(&self, a: u64, b: u64) -> Result<(u64, u64), Self::Error> {
        let mut n = a as usize as *mut sift_abi::PgNode;
        if b == 1 || b == 4 {
            let (raw_tag, _, _, _, stripped) = node_tags(n, true);
            let code = if stripped.is_null() {
                0
            } else {
                sift_pg_sys::pg_rewrite_tag_code(raw_tag as usize)
            };
            return Ok((code, u64_p(stripped)));
        }
        if b == 2 || b == 3 {
            while !n.is_null() && tag_of(n) == TAG_RELABEL {
                let rl = nodes::relabel(n);
                let arg = rl[0] as usize as *mut sift_abi::PgNode;
                if b == 2 {
                    let (at, atm, _) = expr_type_mod_coll(arg)?;
                    if rl[1] as u32 != at || (rl[2] as i64 as i32) != atm {
                        break;
                    }
                } else if b == 3 {
                    let (_, _, ac) = expr_type_mod_coll(arg)?;
                    if rl[3] as u32 != ac {
                        break;
                    }
                }
                n = arg;
            }
        }
        Ok((tag_of(n), n as usize as u64))
    }
    fn read_query(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::query(a as usize as *mut sift_abi::PgNode))
    }
    fn read_grouping(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::grouping(a as usize as *mut sift_abi::PgNode))
    }
    fn read_ordering(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::ordering(a as usize as *mut sift_abi::PgNode))
    }
    fn read_dependencies(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::dependencies(a as usize as *mut sift_abi::PgNode))
    }
    fn read_rte(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::rte(a as usize as *mut sift_abi::PgNode))
    }
    fn read_rte_source(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::rte_source(a as usize as *mut sift_abi::PgNode))
    }
    fn read_rte_join(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::rte_join(a as usize as *mut sift_abi::PgNode))
    }
    fn walk_children(
        &self,
        a: u64,
        d: i32,
        b: u64,
    ) -> Result<impl ExactSizeIterator<Item = u64>, Self::Error> {
        let ptr = a as usize as *mut sift_abi::PgNode;
        let skip = d != 2
            && b != 0
            && a != 0
            && node_tags(ptr, false).1 == 46
            && throwing::is_const_list(ptr);

        let flags = if b & 1 != 0 { 0x10 } else { 0 }
            | if b & 2 != 0 {
                QTW_IGNORE_JOINALIASES
            } else {
                0
            };
        tree::tree_children(
            if skip {
                ptr::null_mut::<c_void>().cast()
            } else {
                ptr
            },
            d == 2,
            d == 1,
            flags as u64,
        )
    }
    fn visit_children(
        &self,
        a: u64,
        d: i32,
        b: u64,
        f: &mut dyn FnMut(u64) -> Result<bool, Self::Error>,
    ) -> Result<bool, Self::Error> {
        if a == 0 {
            return Ok(false);
        }
        let ptr = a as usize as *mut sift_abi::PgNode;
        if d != 2 && b != 0 && node_tags(ptr, false).1 == 46 && throwing::is_const_list(ptr) {
            return Ok(false);
        }
        if d == 0 {
            if let Some(hit) =
                crate::plan::host::client::try_visit_expr_children(ptr, false, |c| {
                    f(c as usize as u64)
                })?
            {
                return Ok(hit);
            }
        }
        for k in self.walk_children(a, d, b)? {
            if f(k)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn build_bool(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok((throwing::bool_expr(a, b as usize as *mut sift_abi::PgNode)?) as usize as u64)
    }
    fn build_booltest(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok({
            let bt = pg::make_or_copy(10, ptr::null_mut())?;
            set::boolean_arg(bt, b);
            set::boolean_test(bt, a);
            u64_p(bt)
        })
    }
    fn build_case_when(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(case_when_impl(a, b as usize as *mut sift_abi::PgNode)?)
    }
    fn build_coalesce_zero(&self, a: u64) -> Result<u64, Self::Error> {
        Ok({
            let ce = pg::make_or_copy(13, ptr::null_mut())?;
            set::coalesce_type(ce, u64::from(INT8OID), 0);
            set::coalesce_args(ce, list_make2(a, make_int8_const(0)?)?);
            u64_p(ce)
        })
    }
    fn build_coerce(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(throwing::coerce(a, b, c, (-1i64) as u64, 1)?)
    }
    fn build_const_bool(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(make_bool_const(a != 0, false)?)
    }
    fn build_const_int4(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(make_int4_const(a as i32)?)
    }
    fn build_const_null(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(make_null_const(
            (a & 0xFFFF_FFFF) as u32,
            (a >> 32) as i32,
            b as u32,
        )?)
    }
    fn build_func1(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok({
            let fid = if a == 1 { F_INT8_NUMERIC } else { a as u32 };
            throwing::make_func(
                u64::from(fid),
                b,
                list_make1(c as usize as *mut sift_abi::PgNode)?,
            )?
        })
    }
    fn build_nulltest(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(make_null_test(b, a != 0, -1)?)
    }
    fn build_opclause(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok({
            let opno = (a & 0xFFFF_FFFF) as u32;
            let oe = make_opclause(opno, BOOLOID, b, c, (a >> 32) as u32)?;
            set::operator_function(oe, catalog::operator_info(u64::from(opno))?[0]);
            oe
        })
    }
    fn build_simple_agg(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(make_simple_agg(F_COUNT_ANY, b as u32, a, c, false)?)
    }
    fn build_sublink(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok({
            let sl = u64_p(pg::make_or_copy(19, ptr::null_mut())?);
            set::sublink_type(sl, a);
            set::sublink_body(sl, c as usize as *mut sift_abi::PgNode, b);
            set::sublink_location(sl, (-1i64) as u64);
            sl
        })
    }
    fn build_sum_of_expr(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok({
            let sumfn = catalog::lookup_function(b"sum\0".as_ptr().cast_mut().cast(), b)? as u32;
            make_simple_agg(sumfn, b as u32, a, c, false)?
        })
    }
    fn build_tle(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok({
            let nm = if c == 1 {
                pstrdup_bytes(format!("_a{}", b as i32).as_bytes())?
            } else {
                ptr::null_mut::<c_void>().cast()
            };
            make_tlist_entry(a, b as i16, nm, false)?
        })
    }
    fn build_var(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(make_var(
            (a & 0xFFFF_FFFF) as u32,
            (a >> 32) as i16,
            (b & 0xFFFF_FFFF) as u32,
            (b >> 32) as i32,
            c as u32,
            0,
        )?)
    }
    fn expr_aggs_count_zero(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                let a0 = nodes::aggregate(a as usize as *mut sift_abi::PgNode);
                let a1 = nodes::aggregate_options(a as usize as *mut sift_abi::PgNode);
                let lvl = a1[3] as u16 as u32;
                let kind = ((a1[3] >> 32) & 0xFF) as u8;
                if pt_is_plain_count_agg(lvl, kind, a0[0] as u32, (a0[0] >> 32) as u32) {
                    out[0] = 1;
                    out[1] = 0;
                }
            }
            out
        })
    }
    fn expr_aggs_lvl(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(throwing::aggs_at_level(
            a as usize as *mut sift_abi::PgNode,
            b,
        )?)
    }
    fn expr_ands_explicit(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(make_ands_explicit(a as usize as *mut sift_abi::PgNode)?)
    }
    fn expr_ands_implicit(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(make_ands_implicit(
            a as usize as *mut sift_abi::PgNode,
        )?))
    }
    fn expr_and_qual(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(make_and_qual(
            a as usize as *mut sift_abi::PgNode,
            b as usize as *mut sift_abi::PgNode,
        )?)
    }
    fn bitmap_empty(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(a == 0)
    }
    fn bitmap_membership(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(bitmap(u2p(a)).membership())
    }
    fn bitmap_first(&self, a: u64) -> Result<i32, Self::Error> {
        Ok(bitmap(u2p(a)).next(-1))
    }
    fn bitmap_contains(&self, a: u64, b: i32) -> Result<bool, Self::Error> {
        Ok(bitmap(u2p(a)).member(b))
    }
    fn bitmap_equal(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(bitmap(u2p(a)).equals(bitmap(u2p(b))))
    }
    fn bitmap_subset(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(bitmap(u2p(a)).subset(bitmap(u2p(b))))
    }
    fn bitmap_next(&self, a: u64, b: i32) -> Result<i32, Self::Error> {
        Ok(bitmap(u2p(a)).next(b))
    }
    fn bitmap_singleton(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(pg::bms_singleton(a as i64)?))
    }
    fn bitmap_copy(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(pg::bms_copy(u2p(a))?))
    }
    fn bitmap_union(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(pg::bms_union(u2p(a), u2p(b))?))
    }
    fn expr_call1_datum(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(catalog::call_unary(a & 0xFFFF_FFFF, a >> 32, b)?)
    }
    fn expr_call2_bool(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(catalog::call_binary_bool(a & 0xFFFF_FFFF, a >> 32, b, c)?)
    }
    fn expr_check_int(&self) -> Result<(), Self::Error> {
        if !pg::stack_ok() {
            pg::ast_check_stack()?;
        }
        Ok(())
    }
    fn expr_coll_det(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(coll_det(a as u32)?))
    }
    fn expr_conjuncts(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(conjuncts_impl(a as usize as *mut sift_abi::PgNode)?))
    }
    fn expr_const_eq(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                let ka = nodes::constant(a as usize as *mut sift_abi::PgNode);
                let kb = nodes::constant(b as usize as *mut sift_abi::PgNode);
                let byval = ((ka[2] >> 33) & 1) != 0;
                let len = ((ka[2] >> 40) & 0xFFFF) as u16 as i16 as i64 as u64;
                out[0] = catalog::datum_equal(ka[3], kb[3], u64::from(byval), len)?;
            }
            out
        })
    }
    fn expr_copy(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(copy_object(a as usize as *mut sift_abi::PgNode)?)
    }
    fn expr_date_op_kind(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(pt_date_op_kind(a as u32))
    }
    fn expr_equal(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(pg_equal(
            a as usize as *mut sift_abi::PgNode,
            b as usize as *mut sift_abi::PgNode,
        )?))
    }
    fn expr_eq_compat(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(catalog::compatible_equality(a, b)?)
    }
    fn expr_eval_const(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(throwing::eval_const(
            a as usize as *mut sift_abi::PgNode,
            b as usize as *mut sift_abi::PgNode,
        )?))
    }
    fn expr_fix_opfuncids(&self, a: u64) -> Result<(), Self::Error> {
        Ok({
            let _ = throwing::fix_ops(a as usize as *mut sift_abi::PgNode)?;
        })
    }
    fn expr_func_name_kind(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                let fi = catalog::function_info(a)?;
                let nm = fi.0 as usize as *mut sift_abi::PgNode;
                out[0] = if nm.is_null() {
                    0
                } else {
                    // SAFETY: `get_func_name` returns a valid C string.
                    pt_func_name_code(unsafe { CStr::from_ptr(nm.cast::<c_char>()) }.to_bytes())
                };
                out[1] = fi.1;
                if !nm.is_null() {
                    pfree(nm)?;
                }
            }
            out
        })
    }
    fn expr_func_props(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                let p = catalog::lookup_procedure(a)?;
                if p.0 != 0 {
                    out[0] = p.1;
                    out[1] = p.2;
                    out[2] = p.3;
                }
                out[3] = catalog::type_array(a)?;
            }
            out
        })
    }
    fn expr_has_outer_vars(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(has_outer_vars_impl(
            a as usize as *mut sift_abi::PgNode,
            b as i32,
        )?))
    }
    fn expr_has_sublink(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(throwing::sublink(a as usize as *mut sift_abi::PgNode)?)
    }
    fn expr_has_winfunc(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(throwing::window(a as usize as *mut sift_abi::PgNode)?)
    }
    fn expr_inc_varlevels(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok({
            let _ = throwing::increment_levels(a, b, c)?;
        })
    }
    fn expr_is_not(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(throwing::not_argument(a as usize as *mut sift_abi::PgNode)?)
    }
    fn expr_is_pg_count(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(is_pg_count_agg_impl(
            a as usize as *mut sift_abi::PgNode,
        )?))
    }
    fn expr_is_simple_arm(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(query_is_simple_arm_impl(
            a as usize as *mut sift_abi::PgNode,
            b != 0,
            c != 0,
        )))
    }
    fn expr_key_equality(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                let (ok, inv, outv) = run_key_eq(a)?;
                out[0] = u64::from(ok);
                out[1] = u64_p(inv);
                out[2] = u64_p(outv);
            }
            out
        })
    }
    fn expr_may_raise(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(safety_pred::node_may_raise_impl(a as *mut _)?))
    }
    fn expr_misc_contains(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                out[0] = throwing::leaked_vars(a as usize as *mut sift_abi::PgNode)?;
                out[1] = throwing::subplans(a as usize as *mut sift_abi::PgNode)?;
                out[2] = throwing::has_vars(a as usize as *mut sift_abi::PgNode)?;
            }
            out
        })
    }
    fn expr_nonnullable(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(throwing::nonnullable(a)?))
    }
    fn expr_nonstrict(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(safety_pred::node_nonstrict_impl(u2p(a))?))
    }
    fn expr_not_clause(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(throwing::make_not(
            a as usize as *mut sift_abi::PgNode,
        )?))
    }
    fn expr_one_table_ties(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                if b == 0 {
                    out[0] = u64::from(run_one_table_fn(a as usize as *mut PgNode)?);
                } else {
                    let (ok, eqs, rest) = run_split_ties_fn(a as usize as *mut PgNode)?;
                    out[0] = u64::from(ok);
                    out[1] = u64_p(eqs);
                    out[2] = u64_p(rest);
                }
            }
            out
        })
    }
    fn expr_opfam_member(&self, a: u64, b: u64, c: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                out[0] =
                    catalog::family_member(a, b, c & 0xFFFF_FFFF, (c >> 32) as i16 as i64 as u64)?
            }
            out
        })
    }
    fn expr_op_meta(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                let o = catalog::operator_info(a)?;
                out[0] = o[3];
                out[1] = o[2];
                out[2] = o[0];
            }
            out
        })
    }
    fn expr_op_props(&self, a: u64, b: u64, c: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                if a != 0 {
                    out[0] = catalog::operator_info(a)?[1];
                    if b != 0 {
                        let o = catalog::operator_strategy(a, 0, b)?;
                        out[1] = o.3;
                        out[2] = o.2;
                    }
                }
                if c != 0 {
                    out[3] = catalog::pg_try_cat_function_info(c)?;
                }
            }
            out
        })
    }
    fn expr_or_clause(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(make_orclause(a as usize as *mut sift_abi::PgNode)?))
    }
    fn expr_pull_varnos(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(throwing::varnos(
            a as usize as *mut sift_abi::PgNode,
            b as usize as *mut sift_abi::PgNode,
            c,
        )?))
    }
    fn expr_pull_var_clause(&self, a: u64, _b: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                let fl =
                    PVC_INCLUDE_AGGREGATES | PVC_INCLUDE_WINDOWFUNCS | PVC_INCLUDE_PLACEHOLDERS;
                out[0] = u64_p(throwing::var_clause(
                    a as usize as *mut sift_abi::PgNode,
                    fl as u64,
                )?);
            }
            out
        })
    }
    fn expr_query_raises(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                if b != 0 {
                    out[0] = u64::from(safety_pred::query_qual_may_raise_impl(
                        a as *mut _,
                        b as *mut _,
                    )?);
                    out[1] = u64::from(safety_pred::query_expr_may_raise_impl(
                        a as *mut _,
                        b as *mut _,
                    )?);
                }
                out[2] = u64::from(safety::query_sorts_raise_impl(u2p(a))?);
            }
            out
        })
    }
    fn expr_rel_props(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                out[0] = u64::from(keys_src::rel_scannable_impl(a as u32)?);
                out[1] = catalog::attribute_type(a, 0)?.1;
            }
            out
        })
    }
    fn expr_ret_set(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(throwing::returns_set(a as usize as *mut sift_abi::PgNode)?)
    }
    fn expr_rpg_list_props(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                if b != 0 {
                    out[0] = u64::from(safety::rte_has_rls_impl(u2p(a), u2p(b), false)?);
                    out[2] = u64::from(call_raises::rte_raises_itself_impl(u2p(b))?);
                } else {
                    out[1] = u64::from(safety::query_reads_rls_impl(u2p(a))?);
                }
            }
            out
        })
    }
    fn expr_sgc_expr(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(throwing::sort_expression(
            a,
            b as usize as *mut sift_abi::PgNode,
        )?))
    }
    fn expr_str_eq(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(cstr_eq(
            a as usize as *mut sift_abi::PgNode,
            b as usize as *mut sift_abi::PgNode,
        )))
    }
    fn expr_tle_by_resno(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(throwing::tle_by_resno(
            a as usize as *mut sift_abi::PgNode,
            b,
        )?))
    }
    fn expr_tlist_member(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(throwing::target_member(
            a,
            b as usize as *mut sift_abi::PgNode,
        )?))
    }
    fn expr_typecache(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                let f = (TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_HASH_PROC) as u64;
                let tc1 = catalog::type_cache(a, f)?;
                let tc2 = catalog::pg_try_cat_type_cache(a, f)?;
                out[0] = tc1.0;
                out[1] = tc1.1;
                out[2] = tc2.0;
                out[3] = catalog::type_base(a)?.3;
            }
            out
        })
    }
    fn expr_type_eq_image(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                out[0] = u64::from(safety_pred::type_equal_image_impl(a as u32, b as u32)?)
            }
            out
        })
    }
    fn expr_type_info(&self, a: u64) -> Result<(u64, i32, u64), Self::Error> {
        let (ty, tm, coll) = expr_type_mod_coll(a as usize as *mut sift_abi::PgNode)?;
        Ok((ty.into(), tm, coll.into()))
    }
    fn expr_ungroup(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(ungroup_expr_impl(
            a as usize as *mut sift_abi::PgNode,
            b as usize as *mut sift_abi::PgNode,
        )?)
    }
    fn expr_vars_lvl(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(throwing::vars_at_level(
            a as usize as *mut sift_abi::PgNode,
            b,
        )?)
    }
    fn expr_volatile(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(throwing::volatile(a as usize as *mut sift_abi::PgNode)?)
    }
    fn expr_win_isolates_key(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(unsafe {
            sift_agg_window_isolates_key(
                (a as usize as *mut sift_abi::PgNode).cast(),
                (b) as u32,
                (c as usize as *mut sift_abi::PgNode).cast(),
            )
        }
        .map(u64::from)?)
    }
    fn pg_list_append(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(lappend(a as usize as *mut sift_abi::PgNode, b)?))
    }
    fn pg_list_concat(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(pg::concat(u2p(a), u2p(b))?))
    }
    fn pg_list_copy(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(pg::copy_list(u2p(a))?))
    }
    fn pg_list_copy_tail(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(pg::copy_tail(u2p(a), b as i64)?))
    }
    fn pg_list_len(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(crate::plan::host::client::list_length(u2p(a)))
    }
    fn pg_list_make1(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(list_make1(a as usize as *mut sift_abi::PgNode)?))
    }
    fn pg_list_make2(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(list_make2(a, b)?))
    }
    fn pg_list_make3(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(crate::plan::bridge::pg::list_make3(
            a as usize as *mut sift_abi::PgNode,
            b as usize as *mut sift_abi::PgNode,
            c as usize as *mut sift_abi::PgNode,
        )?))
    }
    fn pg_list_member(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(pg::list_member(u2p(a), u2p(b))?)
    }
    fn pg_list_member_int(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(crate::plan::host::client::contains_int(u2p(a), b as i64))
    }
    fn pg_list_member_ptr(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(crate::plan::host::client::contains_ptr(u2p(a), u2p(b)))
    }
    fn list_collect(&self, list: u64) -> Result<sift_host::StackVec<u64, 16>, Self::Error> {
        Ok(sift_host::StackVec::from_slice(
            crate::plan::host::client::ptr_list_slice(u2p(list)),
        ))
    }
    fn pg_list_nth(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64_p(crate::plan::host::client::list_ptr(u2p(a), b as i64)))
    }
    fn pg_list_nth_int(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(crate::plan::host::client::list_int(u2p(a), b as i64))
    }
    fn pg_list_nth_oid(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(crate::plan::host::client::list_oid(u2p(a), b as i64))
    }
    fn pg_list_set_nth(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok({
            crate::plan::host::client::list_replace(u2p(a), b as i64, u2p(c));
        })
    }
    fn read_aggref(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::aggregate(a as usize as *mut sift_abi::PgNode))
    }
    fn read_aggref2(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::aggregate_options(
            a as usize as *mut sift_abi::PgNode,
        ))
    }
    fn read_args(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::arguments(a as usize as *mut sift_abi::PgNode))
    }
    fn read_bool(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::boolean(a as usize as *mut sift_abi::PgNode))
    }
    fn read_booltest(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::boolean_test(a as usize as *mut sift_abi::PgNode))
    }
    fn read_case(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::case_expr(a as usize as *mut sift_abi::PgNode))
    }
    fn read_casewhen(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::case_when(a as usize as *mut sift_abi::PgNode))
    }
    fn read_const(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::constant(a as usize as *mut sift_abi::PgNode))
    }
    fn read_cte(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::cte(a))
    }
    fn read_dist_saop(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::comparison(a as usize as *mut sift_abi::PgNode))
    }
    fn read_from(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::from(a as usize as *mut sift_abi::PgNode))
    }
    fn read_func(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::function(a as usize as *mut sift_abi::PgNode))
    }
    fn read_interval(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::interval(a as usize as *mut sift_abi::PgNode))
    }
    fn read_join(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let j = nodes::join(a as usize as *mut sift_abi::PgNode);
            [j[0] & 0xFFFF_FFFF, j[1], j[2], j[3]]
        })
    }
    fn read_nulltest(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::null_test(a as usize as *mut sift_abi::PgNode))
    }
    fn read_op(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::operator(a as usize as *mut sift_abi::PgNode))
    }
    fn read_op_flags(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok([
            read::op_retset(a as usize as *mut sift_abi::PgNode),
            0,
            0,
            0,
        ])
    }
    fn read_param(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::parameter(a as usize as *mut sift_abi::PgNode))
    }
    fn read_phv(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::placeholder(a as usize as *mut sift_abi::PgNode))
    }
    fn read_relabel(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::relabel(a as usize as *mut sift_abi::PgNode))
    }
    fn read_rinfo(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let r = nodes::restriction(a);
            [r[0], r[1] & 1, 0, 0]
        })
    }
    fn read_rowcmp(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::row_compare(a as usize as *mut sift_abi::PgNode))
    }
    fn read_rowcmp_coll(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::row_collations(a as usize as *mut sift_abi::PgNode))
    }
    fn read_rtref(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok([
            read::range_index(a as usize as *mut sift_abi::PgNode),
            0,
            0,
            0,
        ])
    }
    fn read_setop(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::set_operation(a as usize as *mut sift_abi::PgNode))
    }
    fn read_setop2(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::set_columns(a as usize as *mut sift_abi::PgNode))
    }
    fn read_sgc(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::sort_group(a))
    }
    fn read_sjinfo(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::special_join(a))
    }
    fn read_sublink(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::sublink(a as usize as *mut sift_abi::PgNode))
    }
    fn read_subplan(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::subplan(a as usize as *mut sift_abi::PgNode))
    }
    fn read_subplan_test(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok([nodes::subplan_inputs(a)[0], 0, 0, 0])
    }
    fn read_tle(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::target_entry(a))
    }
    fn read_var(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::var(a as usize as *mut sift_abi::PgNode))
    }
    fn read_var2(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::var_source(a as usize as *mut sift_abi::PgNode))
    }
    fn read_window_clause(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::window_clause(a))
    }
    fn read_window_offsets(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::window_offsets(a as usize as *mut sift_abi::PgNode))
    }
    fn read_winfunc(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::window_function(a))
    }
    fn set_agg_args(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok(if c == 1 {
            set::agg_numbers(
                a as usize as *mut sift_abi::PgNode,
                (-1i64) as u64,
                (-1i64) as u64,
            );
        } else {
            set::agg_args(a as usize as *mut sift_abi::PgNode, make_arg_list(b)?);
        })
    }
    fn set_agg_filter(&self, a: u64, b: u64, _c: u64) -> Result<(), Self::Error> {
        Ok(set::agg_filter(a as usize as *mut sift_abi::PgNode, b))
    }
    fn set_cte_query(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::cte_query(a as usize as *mut sift_abi::PgNode, b))
    }
    fn set_join_larg(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok(set::join_args(a as usize as *mut sift_abi::PgNode, b, c))
    }
    fn set_join_quals(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok(if c == 1 {
            set::from_quals(a as usize as *mut sift_abi::PgNode, b)
        } else {
            set::join_quals(a as usize as *mut sift_abi::PgNode, b)
        })
    }
    fn set_op_args(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::operator_args(
            a,
            b as usize as *mut sift_abi::PgNode,
            0,
        ))
    }
    fn set_phv_clear_nulling(&self, a: u64) -> Result<(), Self::Error> {
        Ok(set::placeholder(a as usize as *mut sift_abi::PgNode, 0, 0))
    }
    fn set_q_flags(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok(if b == 2 {
            set::has_aggs(a as usize as *mut sift_abi::PgNode, c);
        } else if b == 4 {
            set::has_sublinks(a as usize as *mut sift_abi::PgNode, c);
        })
    }
    fn set_q_fromlist(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::from_list(
            a as usize as *mut sift_abi::PgNode,
            b as usize as *mut sift_abi::PgNode,
        ))
    }
    fn set_q_having(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::having(a, b))
    }
    fn set_q_quals(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::query_quals(a as usize as *mut sift_abi::PgNode, b))
    }
    fn set_q_rtable(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::rtable(
            a as usize as *mut sift_abi::PgNode,
            b as usize as *mut sift_abi::PgNode,
        ))
    }
    fn set_q_setop(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::set_operations(a as usize as *mut sift_abi::PgNode, b))
    }
    fn set_q_tlist(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::target_list(
            a as usize as *mut sift_abi::PgNode,
            b as usize as *mut sift_abi::PgNode,
        ))
    }
    fn set_rte_groupexprs(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::group_exprs(a as usize as *mut sift_abi::PgNode, b))
    }
    fn set_rte_subq(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::subquery(
            a as usize as *mut sift_abi::PgNode,
            b as usize as *mut sift_abi::PgNode,
        ))
    }
    fn set_sl_fields(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok(if (b >> 32) == 1 {
            set::sublink_type(a, if (b & 0xFF) == 2 { 2 } else { 0 });
            let sub = read::sublink_select(a as usize as *mut sift_abi::PgNode);
            set::sublink_body(a, sub.cast(), c);
        } else if b <= 5 {
            if b == 0 || b == 2 {
                set::sublink_type(a, b);
            }
            set::sublink_location(a, c);
        } else {
            set::sublink_body(a, b as usize as *mut sift_abi::PgNode, c);
        })
    }
    fn set_tle_expr(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok({
            let t = tag_of(a as usize as *mut sift_abi::PgNode);
            if t == TAG_TARGET_ENTRY {
                set::target_expr(a as usize as *mut sift_abi::PgNode, b);
            } else if t == TAG_BOOL_TEST {
                set::boolean_arg(a as usize as *mut sift_abi::PgNode, b);
            } else if t == TAG_CASE_EXPR {
                set::case_results(a as usize as *mut sift_abi::PgNode, b, c);
            } else if t == TAG_CASE_WHEN {
                set::when_results(a as usize as *mut sift_abi::PgNode, b, c);
            }
        })
    }
    fn set_var_no_att(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok(set::var_source(a, b, c))
    }
    fn set_var_nulling(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::var_nulling(a, b as usize as *mut sift_abi::PgNode))
    }
}
