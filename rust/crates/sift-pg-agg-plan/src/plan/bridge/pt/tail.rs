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
                let rl = node_get(32, n, 0);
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
    fn read_query(&self, q: u64, part: i32) -> Result<[u64; 4], Self::Error> {
        Ok(get_query_rte(1, u2p(q), part as u64))
    }
    fn read_rte(&self, rte: u64, part: i32) -> Result<[u64; 4], Self::Error> {
        Ok(get_query_rte(2, u2p(rte), part as u64))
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
            node_set(22, bt, 2, b, 0);
            node_set(22, bt, 26, a, 0);
            bt
        })
    }
    fn build_case_when(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        Ok(case_when_impl(a, b)?)
    }
    fn build_coalesce_zero(&self, a: u64) -> Result<u64, Self::Error> {
        Ok({
            let ce = pg::make_or_copy(13, core::ptr::null_mut())? as u64;
            node_set(22, ce, 27, u64::from(INT8OID), 0);
            node_set(22, ce, 15, list_make2(a, make_int8_const(0)?)?, 0);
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
            node_set(22, oe, 6, pg_try(70, &[u64::from(opno)])?[0], 0);
            oe
        })
    }
    fn build_simple_agg(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok(make_simple_agg(F_COUNT_ANY, b as u32, a, c, false)?)
    }
    fn build_sublink(&self, a: u64, b: u64, c: u64) -> Result<u64, Self::Error> {
        Ok({
            let sl = pg::make_or_copy(19, core::ptr::null_mut())? as u64;
            node_set(16, sl, 0, a, 0);
            node_set(16, sl, 1, c, b);
            node_set(16, sl, 2, (-1i64) as u64, 0);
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
                let a0 = node_get(20, a, 0);
                let a1 = node_get(20, a, 1);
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
                let ka = node_get(13, a, 0);
                let kb = node_get(13, b, 0);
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
    fn list_collect(&self, list: u64) -> Result<Vec<u64>, Self::Error> {
        Ok(crate::plan::host::client::ptr_list_vec(u2p(list)))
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
        Ok(node_get(20, a, 0))
    }
    fn read_aggref2(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(20, a, 1))
    }
    fn read_args(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(35, a, 0))
    }
    fn read_bool(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(16, a, 0))
    }
    fn read_booltest(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(17, a, 0))
    }
    fn read_case(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(33, a, 0))
    }
    fn read_casewhen(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(34, a, 0))
    }
    fn read_const(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(13, a, 0))
    }
    fn read_cte(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(30, a, 0))
    }
    fn read_dist_saop(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(36, a, 0))
    }
    fn read_from(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(24, a, 0))
    }
    fn read_func(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(15, a, 0))
    }
    fn read_interval(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(41, a, 0))
    }
    fn read_join(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let j = node_get(23, a, 0);
            [j[0] & 0xFFFF_FFFF, j[1], j[2], j[3]]
        })
    }
    fn read_nulltest(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(18, a, 0))
    }
    fn read_op(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(14, a, 0))
    }
    fn read_op_flags(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok([node_get(14, a, 1)[3], 0, 0, 0])
    }
    fn read_param(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(31, a, 0))
    }
    fn read_phv(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(38, a, 0))
    }
    fn read_relabel(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(32, a, 0))
    }
    fn read_rinfo(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok({
            let r = node_get(44, a, 0);
            [r[0], r[1] & 1, 0, 0]
        })
    }
    fn read_rowcmp(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(37, a, 0))
    }
    fn read_rowcmp_coll(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(37, a, 1))
    }
    fn read_rtref(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(25, a, 0))
    }
    fn read_setop(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(26, a, 0))
    }
    fn read_setop2(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(26, a, 1))
    }
    fn read_sgc(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(29, a, 0))
    }
    fn read_sjinfo(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(43, a, 0))
    }
    fn read_sublink(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(19, a, 0))
    }
    fn read_subplan(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(42, a, 0))
    }
    fn read_subplan_test(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok([node_get(42, a, 1)[0], 0, 0, 0])
    }
    fn read_tle(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(28, a, 0))
    }
    fn read_var(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(11, a, 0))
    }
    fn read_var2(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(11, a, 1))
    }
    fn read_winclause(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(40, a, b))
    }
    fn read_winfunc(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok(node_get(39, a, 0))
    }
    fn set_agg_args(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok({
            if c == 1 {
                node_set(18, a, 2, (-1i64) as u64, (-1i64) as u64);
            } else {
                node_set(18, a, 1, make_arg_list(b)?, 0);
            }
        })
    }
    fn set_agg_filter(&self, a: u64, b: u64, _c: u64) -> Result<(), Self::Error> {
        Ok(node_set(18, a, 0, b, 0))
    }
    fn set_cte_query(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(node_set(17, a, 0, b, 0))
    }
    fn set_join_larg(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok(node_set(21, a, 3, b, c))
    }
    fn set_join_quals(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok(node_set(21, a, if c == 1 { 0 } else { 2 }, b, 0))
    }
    fn set_op_args(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(node_set(22, a, 5, b, 0))
    }
    fn set_phv_clear_nulling(&self, a: u64) -> Result<(), Self::Error> {
        Ok(node_set(20, a, 0, 0, 0))
    }
    fn set_q_flags(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok({
            if b == 2 {
                node_set(1, a, 5, 1, c);
            } else if b == 4 {
                node_set(1, a, 5, 2, c);
            }
        })
    }
    fn set_q_fromlist(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(node_set(1, a, 6, b, 0))
    }
    fn set_q_having(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(node_set(1, a, 1, b, 0))
    }
    fn set_q_quals(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(node_set(1, a, 0, b, 0))
    }
    fn set_q_rtable(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(node_set(1, a, 4, b, 0))
    }
    fn set_q_setop(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(node_set(1, a, 3, b, 0))
    }
    fn set_q_tlist(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(node_set(1, a, 2, b, 0))
    }
    fn set_rte_groupexprs(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(node_set(15, a, 2, b, 0))
    }
    fn set_rte_subq(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(node_set(15, a, 1, b, 0))
    }
    fn set_sl_fields(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok({
            if (b >> 32) == 1 {
                node_set(16, a, 0, if (b & 0xFF) == 2 { 2 } else { 0 }, 0);
                let sub = node_get(19, a, 0)[2];
                node_set(16, a, 1, sub, c);
            } else if b <= 5 {
                if b == 0 || b == 2 {
                    node_set(16, a, 0, b, 0);
                }
                node_set(16, a, 2, c, 0);
            } else {
                node_set(16, a, 1, b, c);
            }
        })
    }
    fn set_tle_expr(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok({
            let t = tag_of(a);
            if t == TAG_TARGET_ENTRY {
                node_set(22, a, 0, b, 0);
            } else if t == TAG_BOOL_TEST {
                node_set(22, a, 2, b, 0);
            } else if t == TAG_CASE_EXPR {
                node_set(22, a, 3, b, c);
            } else if t == TAG_CASE_WHEN {
                node_set(22, a, 4, b, c);
            }
        })
    }
    fn set_var_no_att(&self, a: u64, b: u64, c: u64) -> Result<(), Self::Error> {
        Ok(node_set(19, a, 1, b, c))
    }
    fn set_var_nulling(&self, a: u64, b: u64) -> Result<(), Self::Error> {
        Ok(node_set(19, a, 0, b, 0))
    }
}
