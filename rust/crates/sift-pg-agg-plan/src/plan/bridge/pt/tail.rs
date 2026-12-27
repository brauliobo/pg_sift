use crate::plan::bridge::pt::*;
use crate::plan::host::client::bitmap;
use crate::plan::host::invoke;
use crate::plan::host::pg;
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
        expr_replace_kids(node, kids)
    }
    fn mutate_expr(
        &self,
        node: u64,
        f: &mut dyn FnMut(u64) -> Result<Option<u64>, SiftError>,
    ) -> Result<u64, SiftError> {
        crate::plan::cte::tree::mutate_expr(node, &mut |x| f(x))
    }
    fn inspect_tag(&self, a: u64, b: u64) -> Result<(u64, u64), Self::Error> {
        let mut n = a;
        if b == 1 || b == 4 {
            n = node_tags(u2p(n), true).4 as u64;
        } else if b == 2 || b == 3 {
            while n != 0 && tag_of(n) == TAG_RELABEL {
                let rl = nodes::relabel(n);
                let arg = rl[0];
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
        Ok((tag_of(n), n))
    }
    fn read_query(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::query(a))
    }
    fn read_grouping(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::grouping(a))
    }
    fn read_ordering(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::ordering(a))
    }
    fn read_dependencies(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::dependencies(a))
    }
    fn read_rte(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::rte(a))
    }
    fn read_rte_source(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::rte_source(a))
    }
    fn read_rte_join(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::rte_join(a))
    }
    fn walk_children(
        &self,
        a: u64,
        d: i32,
        b: u64,
    ) -> Result<impl ExactSizeIterator<Item = u64>, Self::Error> {
        let skip =
            d != 2 && b != 0 && a != 0 && crate::plan::host::rewrite::throwing::is_const_list(a);

        let flags = if b & 1 != 0 { 0x10 } else { 0 }
            | if b & 2 != 0 {
                QTW_IGNORE_JOINALIASES
            } else {
                0
            };
        crate::plan::cte::tree::tree_children(
            if skip { 0 } else { a },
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
        if d != 2 && b != 0 && crate::plan::host::rewrite::throwing::is_const_list(a) {
            return Ok(false);
        }
        if d == 0 {
            if let Some(hit) =
                crate::plan::host::client::try_visit_expr_children(a, false, |c| f(c))?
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
        Ok(pg_try(28, &[a, b, 0, 0, 1])?[0])
    }
    fn build_booltest(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok({
            let bt = pg::make_or_copy(10, core::ptr::null_mut())? as u64;
            set::boolean_arg(bt, b);
            set::boolean_test(bt, a);
            bt
        })
    }
    fn build_case_when(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(case_when_impl(a, b)?)
    }
    fn build_coalesce_zero(&self, a: u64) -> Result<u64, Self::Error> {
        Ok({
            let ce = pg::make_or_copy(13, core::ptr::null_mut())? as u64;
            set::coalesce_type(ce, u64::from(INT8OID), 0);
            set::coalesce_args(ce, list_make2(a, make_int8_const(0)?)?);
            ce
        })
    }
    fn build_coerce(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(43, &[a, b, c, (-1i64) as u64, 1])?[0])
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
            pg_try(28, &[u64::from(fid), b, list_make1(c)?, 0, 0])?[0]
        })
    }
    fn build_nulltest(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(make_null_test(b, a != 0, -1)?)
    }
    fn build_opclause(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok({
            let opno = (a & 0xFFFF_FFFF) as u32;
            let oe = make_opclause(opno, BOOLOID, b, c, (a >> 32) as u32)?;
            set::operator_function(oe, pg_try(70, &[u64::from(opno)])?[0]);
            oe
        })
    }
    fn build_simple_agg(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(make_simple_agg(F_COUNT_ANY, b as u32, a, c, false)?)
    }
    fn build_sublink(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok({
            let sl = pg::make_or_copy(19, core::ptr::null_mut())? as u64;
            set::sublink_type(sl, a);
            set::sublink_body(sl, c, b);
            set::sublink_location(sl, (-1i64) as u64);
            sl
        })
    }
    fn build_sum_of_expr(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok({
            let sumfn = pg_try(77, &[p2u(b"sum\0".as_ptr()), b])?[0] as u32;
            make_simple_agg(sumfn, b as u32, a, c, false)?
        })
    }
    fn build_tle(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok({
            let nm = if c == 1 {
                pstrdup_bytes(format!("_a{}", b as i32).as_bytes())?
            } else {
                0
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
                let a0 = nodes::aggregate(a);
                let a1 = nodes::aggregate_options(a);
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
        Ok(pg_try(55, &[a, 3, b])?[0])
    }
    fn expr_ands_explicit(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(make_ands_explicit(a)?)
    }
    fn expr_ands_implicit(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(make_ands_implicit(a)?)
    }
    fn expr_and_qual(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(make_and_qual(a, b)?)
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
        Ok(pg::bms_singleton(a as i64)? as u64)
    }
    fn bitmap_copy(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(pg::bms_copy(u2p(a))? as u64)
    }
    fn bitmap_union(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(pg::bms_union(u2p(a), u2p(b))? as u64)
    }
    fn expr_call1_datum(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(86, &[0, a & 0xFFFF_FFFF, a >> 32, b])?[0])
    }
    fn expr_call2_bool(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(86, &[1, a & 0xFFFF_FFFF, a >> 32, b, c])?[0])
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
        Ok(conjuncts_impl(a)?)
    }
    fn expr_const_eq(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                let ka = nodes::constant(a);
                let kb = nodes::constant(b);
                let byval = ((ka[2] >> 33) & 1) != 0;
                let len = ((ka[2] >> 40) & 0xFFFF) as u16 as i16 as i64 as u64;
                out[0] = pg_try(87, &[0, ka[3], kb[3], u64::from(byval), len])?[0];
            }
            out
        })
    }
    fn expr_copy(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(copy_object(a)?)
    }
    fn expr_date_op_kind(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(pt_date_op_kind(a as u32))
    }
    fn expr_equal(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(pg_equal(a, b)?))
    }
    fn expr_eq_compat(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(73, &[a, b, 0, 0, 1])?[0])
    }
    fn expr_eval_const(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(41, &[a, b, 3])?[0])
    }
    fn expr_fix_opfuncids(&self, a: u64) -> Result<(), Self::Error> {
        Ok({
            let _ = pg_try(41, &[a, 0, 4])?;
        })
    }
    fn expr_func_name_kind(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                let fi = pg_try(69, &[a])?;
                let nm = fi[0];
                out[0] = if nm == 0 {
                    0
                } else {
                    // SAFETY: `get_func_name` returns a valid C string.
                    pt_func_name_code(unsafe { CStr::from_ptr(u2p::<c_char>(nm)) }.to_bytes())
                };
                out[1] = fi[1];
                if nm != 0 {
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
                let p = pg_try(84, &[1, a])?;
                if p[0] != 0 {
                    out[0] = p[1];
                    out[1] = p[2];
                    out[2] = p[3];
                }
                out[3] = pg_try(78, &[a, 0, 0, 0, 3])?[0];
            }
            out
        })
    }
    fn expr_has_outer_vars(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(has_outer_vars_impl(a, b as i32)?))
    }
    fn expr_has_sublink(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(55, &[a, 5, 0])?[0])
    }
    fn expr_has_winfunc(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(55, &[a, 4, 0])?[0])
    }
    fn expr_inc_varlevels(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok({
            let _ = pg_try(47, &[a, b, c, 0, 0])?;
        })
    }
    fn expr_is_not(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(pg_try(34, &[a, 0, 6])?)
    }
    fn expr_is_pg_count(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(is_pg_count_agg_impl(a)?))
    }
    fn expr_is_simple_arm(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(query_is_simple_arm_impl(a, b != 0, c != 0)))
    }
    fn expr_key_equality(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                let (ok, inv, outv) = run_key_eq(a)?;
                out[0] = u64::from(ok);
                out[1] = inv;
                out[2] = outv;
            }
            out
        })
    }
    fn expr_may_raise(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(crate::ile::safety_pred::node_may_raise_impl(
            a as *mut _,
        )?))
    }
    fn expr_misc_contains(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                out[0] = pg_try(55, &[a, 7, 0])?[0];
                out[1] = pg_try(55, &[a, 8, 0])?[0];
                out[2] = pg_try(55, &[a, 9, 0])?[0];
            }
            out
        })
    }
    fn expr_nonnullable(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(51, &[a, 0, 0, 2])?[0])
    }
    fn expr_nonstrict(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(crate::ile::safety_pred::node_nonstrict_impl(
            u2p(a),
        )?))
    }
    fn expr_not_clause(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(34, &[a, 0, 2])?[0])
    }
    fn expr_one_table_ties(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                if b == 0 {
                    out[0] = u64::from(run_one_table_fn(a)?);
                } else {
                    let (ok, eqs, rest) = run_split_ties_fn(a)?;
                    out[0] = u64::from(ok);
                    out[1] = eqs;
                    out[2] = rest;
                }
            }
            out
        })
    }
    fn expr_opfam_member(&self, a: u64, b: u64, c: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                out[0] = pg_try(
                    73,
                    &[a, b, c & 0xFFFF_FFFF, (c >> 32) as i16 as i64 as u64, 0],
                )?[0]
            }
            out
        })
    }
    fn expr_op_meta(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                let o = pg_try(70, &[a])?;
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
                    out[0] = pg_try(70, &[a])?[1];
                    if b != 0 {
                        let o = pg_try(72, &[a, 0, b])?;
                        out[1] = o[3];
                        out[2] = o[2];
                    }
                }
                if c != 0 {
                    out[3] = pg_try(71, &[0, c, 0])?[2];
                }
            }
            out
        })
    }
    fn expr_or_clause(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(make_orclause(a)?)
    }
    fn expr_pull_varnos(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(51, &[a, b, c, 1])?[0])
    }
    fn expr_pull_var_clause(&self, a: u64, _b: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                let fl =
                    PVC_INCLUDE_AGGREGATES | PVC_INCLUDE_WINDOWFUNCS | PVC_INCLUDE_PLACEHOLDERS;
                out[0] = pg_try(51, &[a, fl as u64, 0, 0])?[0];
            }
            out
        })
    }
    fn expr_query_raises(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                if b != 0 {
                    out[0] = u64::from(crate::ile::safety_pred::query_qual_may_raise_impl(
                        a as *mut _,
                        b as *mut _,
                    )?);
                    out[1] = u64::from(crate::ile::safety_pred::query_expr_may_raise_impl(
                        a as *mut _,
                        b as *mut _,
                    )?);
                }
                out[2] = u64::from(crate::ile::safety::query_sorts_raise_impl(u2p(a))?);
            }
            out
        })
    }
    fn expr_rel_props(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                out[0] = u64::from(crate::ile::keys_src::rel_scannable_impl(a as u32)?);
                out[1] = pg_try(78, &[a, 0, 0, 0, 1])?[3];
            }
            out
        })
    }
    fn expr_ret_set(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(55, &[a, 6, 0])?[0])
    }
    fn expr_rpg_list_props(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                if b != 0 {
                    out[0] =
                        u64::from(crate::ile::safety::rte_has_rls_impl(u2p(a), u2p(b), false)?);
                    out[2] = u64::from(crate::ile::call_raises::rte_raises_itself_impl(u2p(b))?);
                } else {
                    out[1] = u64::from(crate::ile::safety::query_reads_rls_impl(u2p(a))?);
                }
            }
            out
        })
    }
    fn expr_sgc_expr(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(57, &[a, b, 0, 0])?[0])
    }
    fn expr_str_eq(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(u64::from(cstr_eq(a, b)))
    }
    fn expr_tle_by_resno(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(57, &[a, b, 0, 3])?[0])
    }
    fn expr_tlist_member(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(57, &[a, b, 0, 4])?[0])
    }
    fn expr_typecache(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                let f = (TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_HASH_PROC) as u64;
                let tc1 = pg_try(83, &[a, f, 1])?;
                let tc2 = pg_try(83, &[a, f, 0])?;
                out[0] = tc1[0];
                out[1] = tc1[1];
                out[2] = tc2[0];
                out[3] = pg_try(78, &[a, 0, 0, 0, 0])?[3];
            }
            out
        })
    }
    fn expr_type_eq_image(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let mut out = [0u64; 4];
            {
                out[0] = u64::from(crate::ile::safety_pred::type_equal_image_impl(
                    a as u32, b as u32,
                )?)
            }
            out
        })
    }
    fn expr_type_info(&self, a: u64) -> Result<(u64, i32, u64), Self::Error> {
        let (ty, tm, coll) = expr_type_mod_coll(a)?;
        Ok((ty.into(), tm, coll.into()))
    }
    fn expr_ungroup(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(ungroup_expr_impl(a, b)?)
    }
    fn expr_vars_lvl(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(55, &[a, 2, b])?[0])
    }
    fn expr_volatile(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(pg_try(55, &[a, 0, 0])?[0])
    }
    fn expr_win_isolates_key(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(invoke::call!(
            sift_agg_window_isolates_key,
            bool_ptr_u32_ptr,
            a,
            b,
            c
        )?)
    }
    fn pg_list_append(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(lappend(a, b)?)
    }
    fn pg_list_concat(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(pg::concat(u2p(a), u2p(b))? as u64)
    }
    fn pg_list_copy(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(pg::copy_list(u2p(a))? as u64)
    }
    fn pg_list_copy_tail(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(pg::copy_tail(u2p(a), b as i64)? as u64)
    }
    fn pg_list_len(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(crate::plan::host::client::list_length(u2p(a)))
    }
    fn pg_list_make1(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(list_make1(a)?)
    }
    fn pg_list_make2(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(list_make2(a, b)?)
    }
    fn pg_list_make3(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(crate::plan::bridge::pg::list_make3(a, b, c)?)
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
        Ok(crate::plan::host::client::list_ptr(u2p(a), b as i64))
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
        Ok(nodes::aggregate(a))
    }
    fn read_aggref2(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::aggregate_options(a))
    }
    fn read_args(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::arguments(a))
    }
    fn read_bool(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::boolean(a))
    }
    fn read_booltest(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::boolean_test(a))
    }
    fn read_case(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::case_expr(a))
    }
    fn read_casewhen(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::case_when(a))
    }
    fn read_const(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::constant(a))
    }
    fn read_cte(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::cte(a))
    }
    fn read_dist_saop(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::comparison(a))
    }
    fn read_from(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::from(a))
    }
    fn read_func(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::function(a))
    }
    fn read_interval(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::interval(a))
    }
    fn read_join(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let j = nodes::join(a);
            [j[0] & 0xFFFF_FFFF, j[1], j[2], j[3]]
        })
    }
    fn read_nulltest(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::null_test(a))
    }
    fn read_op(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::operator(a))
    }
    fn read_op_flags(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok([read::op_retset(a), 0, 0, 0])
    }
    fn read_param(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::parameter(a))
    }
    fn read_phv(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::placeholder(a))
    }
    fn read_relabel(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::relabel(a))
    }
    fn read_rinfo(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let r = nodes::restriction(a);
            [r[0], r[1] & 1, 0, 0]
        })
    }
    fn read_rowcmp(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::row_compare(a))
    }
    fn read_rowcmp_coll(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::row_collations(a))
    }
    fn read_rtref(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok([read::range_index(a), 0, 0, 0])
    }
    fn read_setop(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::set_operation(a))
    }
    fn read_setop2(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::set_columns(a))
    }
    fn read_sgc(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::sort_group(a))
    }
    fn read_sjinfo(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::special_join(a))
    }
    fn read_sublink(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::sublink(a))
    }
    fn read_subplan(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::subplan(a))
    }
    fn read_subplan_test(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok([nodes::subplan_inputs(a)[0], 0, 0, 0])
    }
    fn read_tle(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::target_entry(a))
    }
    fn read_var(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::var(a))
    }
    fn read_var2(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::var_source(a))
    }
    fn read_window_clause(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::window_clause(a))
    }
    fn read_window_offsets(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::window_offsets(a))
    }
    fn read_winfunc(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(nodes::window_function(a))
    }
    fn set_agg_args(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok({
            if c == 1 {
                set::agg_numbers(a, (-1i64) as u64, (-1i64) as u64);
            } else {
                set::agg_args(a, make_arg_list(b)?);
            }
        })
    }
    fn set_agg_filter(&self, a: u64, b: u64, _c: u64) -> Result<(), Self::Error> {
        Ok(set::agg_filter(a, b))
    }
    fn set_cte_query(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::cte_query(a, b))
    }
    fn set_join_larg(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok(set::join_args(a, b, c))
    }
    fn set_join_quals(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok(if c == 1 {
            set::from_quals(a, b)
        } else {
            set::join_quals(a, b)
        })
    }
    fn set_op_args(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::operator_args(a, b, 0))
    }
    fn set_phv_clear_nulling(&self, a: u64) -> Result<(), Self::Error> {
        Ok(set::placeholder(a, 0, 0))
    }
    fn set_q_flags(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok({
            if b == 2 {
                set::has_aggs(a, c);
            } else if b == 4 {
                set::has_sublinks(a, c);
            }
        })
    }
    fn set_q_fromlist(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::from_list(a, b))
    }
    fn set_q_having(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::having(a, b))
    }
    fn set_q_quals(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::query_quals(a, b))
    }
    fn set_q_rtable(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::rtable(a, b))
    }
    fn set_q_setop(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::set_operations(a, b))
    }
    fn set_q_tlist(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::target_list(a, b))
    }
    fn set_rte_groupexprs(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::group_exprs(a, b))
    }
    fn set_rte_subq(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::subquery(a, b))
    }
    fn set_sl_fields(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok({
            if (b >> 32) == 1 {
                set::sublink_type(a, if (b & 0xFF) == 2 { 2 } else { 0 });
                let sub = read::sublink_select(a);
                set::sublink_body(a, sub, c);
            } else if b <= 5 {
                if b == 0 || b == 2 {
                    set::sublink_type(a, b);
                }
                set::sublink_location(a, c);
            } else {
                set::sublink_body(a, b, c);
            }
        })
    }
    fn set_tle_expr(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok({
            let t = tag_of(a);
            if t == TAG_TARGET_ENTRY {
                set::target_expr(a, b);
            } else if t == TAG_BOOL_TEST {
                set::boolean_arg(a, b);
            } else if t == TAG_CASE_EXPR {
                set::case_results(a, b, c);
            } else if t == TAG_CASE_WHEN {
                set::when_results(a, b, c);
            }
        })
    }
    fn set_var_no_att(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok(set::var_source(a, b, c))
    }
    fn set_var_nulling(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(set::var_nulling(a, b))
    }
}
