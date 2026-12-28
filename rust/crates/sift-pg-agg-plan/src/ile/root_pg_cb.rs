use super::lat_keys::*;
use super::native;
use super::safety::{node_may_raise_impl, rinfos_may_raise_impl, root_rte_has_rls_impl};
use crate::abi::consts::RTE_CTE;
use crate::guard::cstr_or_empty;
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::remap_var;
use crate::ile::pg::{
    TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR, TAG_QUERY, copy_object, list_len, list_nth, node_tag,
    pg_free, u64_ptr,
};
use crate::plan::abi::join::{CSiftAggExistsTestDim, CSiftAggJoinShape};
use crate::plan::host::client;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::{bitmap, fd_get};
use crate::plan::host::fields::{FD_RANGETBLENTRY_FUNCTIONS, FD_RANGETBLENTRY_JOINALIASVARS};
use crate::plan::host::pg;
use crate::plan::host::pg::bms_free;
use crate::plan::join::pg::u64_p;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{JSONBOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_agg_exec::shared::fields;
use sift_pg_core::sys::crt::host_cb as native_ast;
pub fn ile_root_pg_cb(op: u32, a: u64, b: u64, c: u64) -> Result<[u64; 8], SiftError> {
    unsafe {
        let mut out = [0u64; 8];
        match op {
            1 => out[0] = classify_expr_kind(u64_ptr(a))?,
            2 => out[0] = u64_p(client::node_tags(u64_ptr(a), true).4),
            3 => out[0] = native_ast::equal(a as *const _, b as *const _)?,
            4 => out[0] = u64::from(crate::ile::pg::expr_type(u64_ptr(a))?),
            5 => out[0] = native_ast::base_type((a) as u32)?,
            6 => out[0] = leaf::deterministic(a)?,
            10 => out[0] = pg_fields::length(a as *const _),
            11 => {
                out[0] = u64_p(
                    sift_pg_sys::pg_list_nth_ptr::<sift_abi::PgNode>(a as *const _, b as usize)
                        .unwrap_or(ptr::null_mut()),
                )
            }
            12 => out[0] = client::list_int(u64_ptr(a), b as i64),
            13 => out[0] = client::list_oid(u64_ptr(a), b as i64),
            14 => out[0] = u64_p(pg::append(u64_ptr(a), u64_ptr(b))?),
            15 => out[0] = leaf::append_unique(a, b)?,
            16 => out[0] = client::contains_ptr(u64_ptr(a), u64_ptr(b)),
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
            31 => match node_tag(u64_ptr(a))? {
                TAG_OPEXPR => {
                    let o0 = pg_fields::operator(a as *const _);
                    let opno = o0 & 0xffff_ffff;
                    let args = pg_fields::op_args(a as *const _);
                    out[0] = leaf::operator_function(opno)?;
                    out[1] = opno;
                    out[2] = pg_fields::op_collation(a as *const _);
                    out[3] = 0;
                    out[4] = u64_p(args);
                    out[5] = pg_fields::length(args.cast_const());
                }
                TAG_FUNCEXPR => {
                    let f0 = pg_fields::function(a as *const _);
                    let args = pg_fields::func_args(a as *const _).cast::<sift_abi::PgList>();
                    out[0] = f0 & 0xffff_ffff;
                    out[1] = 0;
                    out[2] = pg_fields::func_collation(a as *const _);
                    out[3] = (f0 >> 32) & 1;
                    out[4] = u64_p(args);
                    out[5] = pg_fields::length(args.cast_const());
                }
                _ => {}
            },
            32 => out[0] = leaf::not_arg(a)?,
            33 => out[0] = u64_p(client::read::bool_args(u64_ptr::<c_void>(a))),
            34 => {
                let np = u64_ptr::<c_void>(a);
                out[0] = u64::from(client::read::null_test(np) == 0);
                out[1] = u64::from(client::read::null_row(np) != 0);
                out[2] = native_ast::null_arg(a as *const _);
            }
            35 => {
                let n = pg_fields::strip(a as *const _).cast::<PgNode>();
                if !n.is_null() && node_tag(n.cast::<c_void>().cast_const().cast())? == TAG_CONST {
                    let kv = pg_fields::const_info(n.cast_const());
                    if (kv >> 32) == 0 && (kv as u32) == TEXTOID {
                        let s = native::text_ptr(n.cast::<c_void>().cast())?.cast::<c_char>();
                        out[0] = u64::from(cstr_or_empty(s) == cstr_or_empty(u64_ptr(b)));
                        pg_free(s.cast())?;
                    }
                }
            }
            36 => {
                let n = pg_fields::strip(a as *const _).cast::<PgNode>();
                if !n.is_null() && node_tag(n.cast::<c_void>().cast_const().cast())? == TAG_CONST {
                    let kv = pg_fields::const_info(n.cast_const());
                    if (kv >> 32) == 0 && (kv as u32) == JSONBOID {
                        let jw = native::json_vars_raw(n.cast::<c_void>().cast())?;
                        out[0] = u64::from(jw[0] != 0 && jw[1] == 0);
                    }
                }
            }
            37 => {
                let sv = native::string_value_ptr(a as *mut _)?.cast::<c_char>();
                out[0] = u64::from(cstr_or_empty(sv) == cstr_or_empty(u64_ptr(b)));
            }
            38 | 39 => {
                out[0] = u64::from(
                    a != 0 && b != 0 && cstr_or_empty(u64_ptr(a)) == cstr_or_empty(u64_ptr(b)),
                );
            }
            40 => {
                let w = native::upper_raw(0, a, 0, 0, 0, 0, 0, 0)?;
                out[0] = w[0];
                out[1] = w[1];
            }
            45 => {
                let qw = fields::query((a as usize as *const sift_abi::PgNode).cast());
                out[0] = qw[1];
                out[1] = native_ast::targets(a as *const _);
                out[2] = qw[0];
                out[3] = u64::from(qw[4] != 0);
                out[4] = (native_ast::query_flags(a as *const _) >> 4) & 1;
            }
            46 => {
                let rw = fields::rte((b as usize as *const sift_abi::PgNode).cast());
                let rfl = native_ast::rte_flags(b as *const _)?;
                let is_lat = ((rfl >> 19) & 1) != 0;
                let has_rls = a != 0 && root_rte_has_rls_impl(u64_ptr(a), u64_ptr(b))?;
                let fl = (rw[7] << 32)
                    | u64::from(is_lat)
                    | (u64::from((rw[2] & 4) != 0) << 1)
                    | (u64::from((rw[2] & 1) != 0) << 2)
                    | (u64::from((rw[2] & 2) != 0) << 3)
                    | (u64::from((rw[2] & 16) != 0) << 4)
                    | (u64::from((rw[2] & 8) != 0) << 5)
                    | (u64::from(has_rls) << 6);
                out[0] = if rw[0] <= RTE_CTE { rw[0] } else { 99 };
                out[1] = rw[1];
                out[2] = fl;
                out[3] = native_ast::subquery(b as *const _);
                out[4] = rw[4];
                out[5] = rw[5];
                out[6] = fd_get(u64_ptr(b), FD_RANGETBLENTRY_JOINALIASVARS);
                out[7] = rw[6];
            }
            47 => {
                if list_len(u64_ptr(a))? == 1 {
                    let fe = fields::range_function((list_nth(u64_ptr(a), 0)?).cast())[0]
                        as *mut sift_abi::PgNode;
                    if node_tag(fe)? == TAG_FUNCEXPR {
                        out[0] = u64_p(fe);
                    }
                }
            }
            48 => {
                let cw = fields::cte((a as usize as *const sift_abi::PgNode).cast());
                out[0] = cw[0];
                out[1] = cw[1];
                out[2] = if node_tag(u64_ptr(cw[2]))? == TAG_QUERY {
                    cw[2]
                } else {
                    0
                };
            }
            49 => {
                let te = native::expression_ptr(a as usize as *mut sift_abi::PgNode, 15, b)?;
                if !te.is_null() {
                    out[0] = pg_fields::target_info(te.cast()) & 1;
                    out[1] = native_ast::target_expr(te.cast());
                }
            }
            50 => {
                fd_set_ptr(
                    u64_ptr(a),
                    FD_RANGETBLENTRY_FUNCTIONS,
                    ptr::null_mut::<sift_abi::PgNode>(),
                );
            }
            60 => out[0] = u64::from(super::jsonb::jp_const_numeric_impl(u64_ptr(a), u64_ptr(b))?),
            61 => out[0] = leaf::check_constraints(a)?,
            62 => out[0] = leaf::fetch_rte(a as usize as *mut sift_abi::PgNode, b)?,
            63 => out[0] = leaf::collect_queries(a)?,
            70 => {
                let rw = fields::planner((a as usize as *const sift_abi::PgNode).cast());
                let r2 = native::make_raw(11, a, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
                let parse = rw[1];
                out[0] = rw[7];
                out[1] = if parse != 0 {
                    pg_fields::length((pg_fields::rtable(parse as *const _)).cast_const())
                } else {
                    0
                };
                out[2] = r2[0];
                out[3] = r2[3];
                out[4] = rw[0];
                out[5] = if parse != 0 {
                    fields::query((parse as usize as *const sift_abi::PgNode).cast())[0]
                } else {
                    0
                };
            }
            71 => {
                let arr = u64_ptr::<*mut sift_abi::PgNode>(
                    fields::planner((a as usize as *const sift_abi::PgNode).cast())[6],
                );
                out[0] = u64_p(*arr.add(b as usize));
            }
            72 => {
                let r1 = native::rel_info_raw(a as *mut _)?;
                let r2 = native::join_path_raw(0, a, 0, 0, 0, 0, 0, 0, 0)?;
                let r3 = fields::relation((a as usize as *const sift_abi::PgNode).cast());
                out[0] = r1[0];
                out[1] = r2[7];
                out[2] = (r3[3] << 32) | (r1[3] & 1) | (u64::from(r2[5] != 0) << 1);
                out[3] = r1[6];
                out[4] = r1[7];
                out[5] = r1[4];
                out[6] = r1[5];
            }
            73 => {
                let sh = &*u64_ptr::<CSiftAggJoinShape>(a);
                out[0] = u64_p(sh.fact);
                out[1] = sh.nd as u64;
            }
            74 => {
                let d = &(*u64_ptr::<CSiftAggJoinShape>(a)).dim[b as usize];
                out[0] = u64_p(d.rel);
                out[1] = u64_p(d.rels);
                out[2] = i64::from(d.mode as i32) as u64;
                out[3] = u64::from(d.lateral);
            }
            75 => {
                let sh = &*u64_ptr::<CSiftAggJoinShape>(a);
                if !sh.elem.is_null() && native::rel_info_raw(sh.elem as *mut _)?[0] == b {
                    out[0] = u64_p(sh.elem);
                } else {
                    for i in 0..list_len(sh.test_dims.cast())? {
                        let td =
                            &*list_nth(sh.test_dims.cast(), i)?.cast::<CSiftAggExistsTestDim>();
                        if !td.elem_rel.is_null()
                            && native::rel_info_raw(td.elem_rel as *mut _)?[0] == b
                        {
                            out[0] = u64_p(td.elem_rel);
                            break;
                        }
                    }
                }
            }
            76 => {
                out[0] = leaf::join_role(
                    a as usize as *mut sift_abi::PgNode,
                    b as usize as *mut sift_abi::PgNode,
                )?
            }
            77 => match c {
                1 => out[0] = u64::from(bitmap(u64_ptr(b)).member(a as i32)),
                2 => out[0] = leaf::bitmap_subset(a as usize as *mut sift_abi::PgNode, b)?,
                3 => out[0] = u64::from(bitmap(u64_ptr(a)).overlaps(bitmap(u64_ptr(b)))),
                4 => out[0] = bitmap(u64_ptr(a)).count(),
                5 => {
                    if bitmap(u64_ptr(a)).membership() == 1 {
                        out[0] = 1;
                        out[1] = leaf::singleton_member(a as usize as *mut sift_abi::PgNode)?;
                    }
                }
                6 => out[0] = u64_p(pg::bms_add_member(u64_ptr(a), b as i64)?),
                7 => out[0] = leaf::add_members(a, b)?,
                8 => out[0] = leaf::difference(a, b)?,
                9 => out[0] = leaf::copy_bitmap(a)?,
                10 => {
                    bms_free(u64_ptr(a))?;
                }
                _ => {}
            },
            78 => out[0] = bitmap(u64_ptr(a)).next(b as i32) as u64,
            79 => {
                let w = native::make_raw(9, a, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
                out[0] = w[0];
                out[1] = w[1];
                out[2] = w[2];
                out[3] = w[3];
                out[4] = w[4];
            }
            80 => {
                let w = native::make_raw(13, a, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
                out[0] = w[0];
                out[1] = w[1];
                out[2] = w[2];
            }
            81 => {
                let p = &*u64_ptr::<[u64; 4]>(a);
                out[0] = leaf::implied_equalities(p[0], p[1], p[2], p[3])?;
            }
            82 => out[0] = leaf::pull_vars(a as usize as *mut sift_abi::PgNode)?,
            83 => {
                out[0] = u64::from(match b {
                    1 => rinfos_may_raise_impl(u64_ptr(a))?,
                    2 => node_may_raise_impl(u64_ptr(a))?,
                    3 => native_ast::volatile(a as *const _)? != 0,
                    4 => native_ast::subplans(a as *const _)? != 0,
                    5 => super::safety::has_any_param_impl(u64_ptr(a))?,
                    6 => native::operand_bool(1, a, 0, 0, ptr::null_mut())?,
                    7 => native::operand_bool(2, a, 0, 0, ptr::null_mut())?,
                    _ => false,
                });
            }
            84 => out[0] = u64::from(native::children_ptr(a)?.is_null() == false),
            85 => {
                let qfl = fields::query((a as usize as *const sift_abi::PgNode).cast())[7];
                out[0] = u64::from((qfl & 2) != 0 || (qfl & 8) != 0);
            }
            86 => {
                let (res, ok) = remap_columns_impl(u64_ptr(a), u64_ptr(b))?;
                out[0] = u64_p(res);
                out[1] = u64::from(ok);
            }
            87 => {
                let p = &*u64_ptr::<[*mut sift_abi::PgNode; 4]>(a);
                out[0] = u64::from(filter_dim_keys_unique(
                    p[0].cast(),
                    p[1].cast(),
                    p[2].cast(),
                    ((u64_p(p[3])) & 1) != 0,
                    ((u64_p(p[3])) & 2) != 0,
                )?);
            }
            88 => {
                let p = &*u64_ptr::<[*mut sift_abi::PgNode; 5]>(a);
                out[0] = u64_p(keys_query_build(
                    p[0].cast(),
                    p[1].cast(),
                    p[2].cast(),
                    p[3].cast(),
                    p[4].cast(),
                )?);
            }
            89 => {
                let p = &*u64_ptr::<[*mut sift_abi::PgNode; 5]>(a);
                keys_order_apply(p[0].cast(), p[1].cast(), p[2].cast(), p[3].cast(), p[4])?;
            }
            90 => {
                let fw = native::rel_info_raw(b as *mut _)?;
                let sel = native::selectivity_f64(a as *mut _, (fw[6]) as *mut _, 0)?;
                let rows = native::clamp_rows(f64::from_bits(fw[4]) * sel);
                out[0] = rows.to_bits();
            }
            91 => {
                let v = copy_object(u64_ptr(b))?;
                remap_var(v, None, None, Some(0));
                out[0] = native::distinct(a as *mut _, v as *mut _, false, true)?;
            }
            _ => {}
        }
        Ok(out)
    }
}
