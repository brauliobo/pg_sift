use crate::shm::agg_join::{JoinExtCtx, call_join, exports};
use sift_host::SiftError;
use sift_pg_agg_plan::plan::abi::join::CSiftAggJoinShape;
use sift_pg_agg_plan::plan::host::join as join_host;
use sift_pg_agg_plan::plan::join::pg::{
    bms_from_u32s, bms_num_members, list_len, list_make_ptrs, list_nth, p_u64, pc_u64, u64_p,
    u64_pm,
};
use sift_planner::join::order_plan::join_side_whole;
fn bt_commute(s: i32) -> i32 {
    match s {
        1 => 5,
        2 => 4,
        3 => 3,
        4 => 2,
        5 => 1,
        _ => 0,
    }
}
sift_pg_base::pg_backend_local! {
    static IMAGE_KEY_CACHE: core::cell::RefCell<[(u32, u8); 64]> =
        const { core::cell::RefCell::new([(0, 0); 64]) };
}
fn image_key_type(t: u32) -> Result<bool, SiftError> {
    if t != 0 && t < 16384 {
        let slot = (t as usize) & 63;
        if let Some(ok) = IMAGE_KEY_CACHE.with_borrow(|tbl| {
            let e = tbl[slot];
            (e.0 == t && e.1 != 0).then_some(e.1 == 2)
        }) {
            return Ok(ok);
        }
        let info = join_host::complex::type_info(u64::from(t), 0, 0, &[])?;
        let len = info[0] as i64 as i16;
        let byval = info[1] != 0;
        let coll = info[3] as u32;
        let ok = if len <= 0 || byval || coll != 0 {
            false
        } else {
            join_host::complex::type_info(u64::from(t), 0, 3, &[])?[0] != 0
        };
        IMAGE_KEY_CACHE.with_borrow_mut(|tbl| tbl[slot] = (t, if ok { 2 } else { 1 }));
        return Ok(ok);
    }
    let info = join_host::complex::type_info(u64::from(t), 0, 0, &[])?;
    let len = info[0] as i64 as i16;
    let byval = info[1] != 0;
    let coll = info[3] as u32;
    if len <= 0 || byval || coll != 0 {
        return Ok(false);
    }
    Ok(join_host::complex::type_info(u64::from(t), 0, 3, &[])?[0] != 0)
}
fn shape_preserved_exists(sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    if sh.sub_qual.is_null() {
        return Ok(false);
    }
    let ri = join_host::structs::restriction_relids(u64_p(sh.sub_qual), 0)?;
    Ok(ri[0] != 0 && bms_num_members(ri[0])? > 0)
}
pub(crate) fn handle_pg(op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            1 => return join_host::complex::bitmap(a, c as u64, 3, &[]),
            3 => out[0] = sift_pg_sys::pg_list_len(a as *const _) as u64,
            4 => {
                out[0] = sift_pg_sys::pg_list_nth_cell(a as *const _, c as usize)
                    .map_or(0, |cell| sift_pg_sys::pg_cell_ptr(cell) as u64)
            }
            5 => {
                out[0] = sift_pg_sys::pg_list_nth_cell(a as *const _, c as usize)
                    .map_or(0, |cell| sift_pg_sys::pg_cell_int(cell) as u64)
            }
            6 => out[0] = join_host::expression(a, b, 0)?[0],
            7 => out[0] = join_host::node_kind(a)?[0],
            8 => {
                let v = join_host::structs::variable(a)?;
                if b == 1 {
                    out[0] = v[3];
                } else {
                    out[0] = v[0];
                    out[1] = v[1];
                }
            }
            9 => return join_host::structs::operator(a),
            10 => out[0] = join_host::structs::expression_type(a)?[0],
            11 => out[0] = join_host::variables(a, b, 0)?[0],
            12 => out[0] = join_host::ext::plain_var(a, 0, 0)?[0],
            13 => out[0] = join_host::ext::plain_var(a, 0, 1)?[0],
            14 => out[0] = join_host::expression_flags(a, 2)?[0],
            15 => out[0] = join_host::expression_flags(a, 3)?[0],
            16 => out[0] = join_host::expression_flags(a, 4)?[0],
            17 => return join_host::complex::tail::range_table(a, 0, 3, &[]),
            18 => {
                let tag = (join_host::complex::tail::range_table(a, 0, 3, &[])?[0] & 0xff) as u32;
                if matches!(tag, 2..=4) {
                    let jp = join_host::structs::tail::join_path(a)?;
                    out[0] = jp[2];
                    out[1] = jp[3];
                } else {
                    return join_host::complex::tail::range_table(a, 0, 4, &[]);
                }
            }
            19 => {
                let jp = join_host::structs::tail::join_path(a)?;
                out[0] = jp[0];
                out[1] = jp[1];
            }
            20 => {
                let p = join_host::complex::tail::range_table(a, 0, 3, &[])?;
                out[0] = join_host::structs::relation_size(p[2])?[3];
            }
            21 => out[0] = join_host::subpath(a, 0)?[0],
            22 => out[0] = call_join(64, &[a, u64::from(b != 0)])?,
            23 => out[0] = join_host::structs::planner_relation(a, c as u64)?[0],
            24 => {
                let r0 = join_host::structs::planner(a)?;
                let r1 = join_host::structs::planner_relids(a)?;
                out[0] = if b == 1 {
                    r0[3] & 1
                } else if b == 2 {
                    r1[1]
                } else {
                    r1[0]
                };
                out[1] = r0[2];
            }
            25 => return join_host::structs::restriction(a, 0),
            26 => out[0] = join_host::ext::planned_errors(a, b, 0, &[])?[0],
            27 => out[0] = join_host::ext::planned_errors(a, b, 1, &[])?[0],
            28 => out[0] = join_host::ext::planned_errors(a, b, 2, &[])?[0],
            29 => out[0] = join_host::ext::tail::dimension_quals(a, b, 0, &[])?[0],
            30 => {
                let sh = &*pc_u64::<CSiftAggJoinShape>(a);
                if b == 0 {
                    let pe = shape_preserved_exists(sh)?;
                    let elem_id = if sh.elem.is_null() {
                        0
                    } else {
                        (join_host::structs::relation(u64_pm(sh.elem))?[0] >> 32) as u32
                    };
                    let fact_id = if sh.fact.is_null() {
                        0
                    } else {
                        (join_host::structs::relation(u64_pm(sh.fact))?[0] >> 32) as u32
                    };
                    out[0] = u64::from(sh.semi)
                        | (u64::from(sh.elem_left) << 1)
                        | (u64::from(sh.split_semi) << 2)
                        | (u64::from(sh.td_split) << 3)
                        | (u64::from(sh.td_bad) << 4)
                        | (u64::from(!sh.series.is_null()) << 5)
                        | (u64::from(!sh.splits.is_null()) << 6)
                        | (u64::from(!sh.test_dims.is_null()) << 7)
                        | (u64::from(pe) << 8)
                        | (u64::from(elem_id) << 32);
                    out[1] = u64::from(sh.nd as u16)
                        | (u64::from(sh.nmain as u16) << 16)
                        | (u64::from(fact_id) << 32);
                    out[2] = u64_pm(sh.fact);
                    out[3] = u64_pm(sh.elem);
                } else {
                    out[0] = u64_pm(sh.resid);
                    out[1] = u64_pm(sh.splits);
                    out[2] = u64_pm(sh.test_dims);
                    out[3] = u64_p(sh.sub_qual);
                }
            }
            31 => {
                let d = &(&*pc_u64::<CSiftAggJoinShape>(a)).dim[c as usize];
                if b == 0 {
                    out[0] = u64::from(d.mode as u8)
                        | (u64::from(d.nkeys as u8) << 8)
                        | (u64::from(d.ojrelid as u16) << 16)
                        | (u64::from(d.closing) << 32)
                        | (u64::from(d.lateral) << 33)
                        | (u64::from(d.probed) << 34)
                        | (u64::from(d.ranked) << 35)
                        | (u64::from(d.key_relid) << 40);
                    out[1] = u64_pm(d.rels);
                    out[2] = u64_pm(d.under);
                    out[3] = u64_pm(d.on);
                } else {
                    out[0] = u64_pm(d.rel);
                    out[1] = u64_pm(d.path);
                    out[2] = u64_pm(d.range);
                    out[3] = u64_pm(d.bound[0]);
                }
            }
            32 => {
                let idx = (b & 0xffff_ffff) as usize;
                let k = c as usize;
                let d = &(&*pc_u64::<CSiftAggJoinShape>(a)).dim[idx];
                if (b >> 32) == 0 {
                    out[0] = u64_p(d.probe[k]);
                    out[1] = u64_p(d.key[k]);
                    out[2] = u64_p(d.kexpr[k]);
                    out[3] = u64::from(d.kpos[k] as u32) | (u64::from(d.null_safe[k]) << 32);
                } else {
                    out[0] = u64::from(d.kopno[k]);
                    out[1] = u64::from(d.kcoll[k]);
                    out[2] = u64_pm(d.bound[1]);
                }
            }
            33 => {
                out[0] = sift_pg_agg_plan::plan::join::plan::join_role(a, b)? as i64 as u64;
            }
            34 => {
                out[0] = if a != 0 {
                    join_host::ext::planned_errors(a, b, 3, &[0])?[0]
                } else {
                    join_host::ext::node_errors(b, 0, 0)?[0]
                };
            }
            36 => {
                if b == 0 {
                    return join_host::structs::relation(a);
                } else if b == 1 {
                    let r0 = join_host::structs::relation(a)?;
                    let r1 = join_host::structs::relation_size(a)?;
                    out[0] = r1[0];
                    out[1] = r1[2];
                    out[2] = r0[0] & 0xff;
                    out[3] = r0[3];
                } else if b == 2 {
                    let r0 = join_host::structs::relation(a)?;
                    let r3 = join_host::structs::relation_subquery(a)?;
                    out[0] = r3[1];
                    out[1] = r0[0] & 0xffff;
                } else {
                    out[0] = join_host::structs::relation_size(a)?[3];
                }
            }
            37 => out[0] = join_host::structs::parameter(a, 0)?[0] & 0xffff_ffff,
            38 => out[0] = join_host::expression_args(a, 6)?[0],
            40 => {
                out[0] = if b == 1 {
                    join_host::expression_args(a, 2)?[0]
                } else {
                    join_host::complex::ast(a, 0, 1, &[])?[0]
                };
            }
            41 => out[0] = join_host::ext::aggregate_class(a, 0)?[0],
            42 => out[0] = u64::from(image_key_type(a as u32)?),
            43 => out[0] = join_host::ext::aggregate_class(a, 1)?[1],
            44 => {
                let j = join_host::complex::type_info(a, b, 2, &[])?;
                out[0] = j[0] & 1;
                out[1] = (j[0] >> 1) & 1;
            }
            45 => out[0] = call_join(130, &[a, b])?,
            46 => out[0] = call_join(120, &[a, b])?,
            47 => out[0] = call_join(121, &[a, b, u64::from(c != 0)])?,
            49 => out[0] = exports::join_empty_reads_dims(a, b, c as u32, 0)?.0 as u64,
            50 => out[0] = join_host::ext::tail::dimension_quals(a, b, 2, &[])?[0],
            51 => {
                let pq = join_host::ext::tail::dimension_quals(a, b, 2, &[])?[0];
                let dim_ptr = &(&*pc_u64::<CSiftAggJoinShape>(b)).dim[c as usize];
                out[0] = join_host::ext::tail::dimension_quals(a, u64_p(dim_ptr), 3, &[pq])?[0];
            }
            53 => out[0] = join_host::compare_paths(a, b, 0, &[])?[0],
            54 => {
                let tag = (join_host::complex::tail::range_table(a, 0, 3, &[])?[0] & 0xff) as u32;
                let k: u8 = if tag == 3 {
                    1
                } else if tag == 4 {
                    2
                } else {
                    0
                };
                let jp = join_host::structs::tail::join_path(a)?;
                let jt = (jp[0] & 0xffff_ffff) as i32;
                let inner_unique = (jp[0] >> 32) != 0;
                let (mso, mhi) = if k == 2 {
                    let mp = join_host::structs::tail::merge_path(a)?;
                    (mp[1] != 0, mp[2] != 0)
                } else {
                    (false, false)
                };
                out[0] = u64::from(join_side_whole(k, jt, b != 0, mso, mhi, inner_unique));
            }
            55 => {
                let opf = join_host::complex::type_info(b, 0, 1, &[])?[0];
                let s = join_host::operator_family(a, opf, 1, &[])?[0] as i64 as i32;
                out[0] = (if c != 0 && s != 0 { bt_commute(s) } else { s }) as i64 as u64;
            }
            56 => out[0] = join_host::ext::plain_var(a, b, 2)?[0],
            57 => out[0] = join_host::structs::relation_paths(a)?[3],
            58 => return join_host::structs::tail::path_params(a),
            _ => {}
        }
        Ok(out)
    }
}
pub(crate) fn handle_shared_ext(
    ctx: JoinExtCtx,
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        2 => {
            let ids: Vec<u32> = in_i32.iter().map(|&x| x as u32).collect();
            out[0] = bms_from_u32s(&ids)?;
        }
        35 => out[0] = list_make_ptrs(in_u64)?,
        100 => {
            let ec = join_host::structs::equivalence(a)?;
            if b == 0 {
                let mut n = 0u64;
                let nmem = list_len(ec[1])?;
                for i in 0..nmem {
                    let em = list_nth(ec[1], i)?;
                    if join_host::structs::member(em)?[1] == 0 {
                        n += 1;
                    }
                }
                out[0] = n;
            } else {
                out[0] = ec[2];
                out[1] = ec[3];
            }
        }
        101 => match ctx {
            JoinExtCtx::ForClauseC { fn_ptr, arg } => {
                out[0] = join_host::ext::tail::callback(fn_ptr, a, 0, &[arg])?[0];
            }
            JoinExtCtx::ForClauseRs { fn_ptr, arg } => {
                out[0] = u64::from(fn_ptr(a, arg)?);
            }
            _ => {}
        },
        102 => {
            let relid = (join_host::structs::relation(b)?[0] >> 32) as u32;
            if c == 3 {
                let rte1 = join_host::complex::tail::range_table(a, u64::from(relid), 1, &[0])?;
                out[0] = join_host::expression_flags(rte1[2], 2)?[0];
            } else if c == 5 {
                let rte1 = join_host::complex::tail::range_table(a, u64::from(relid), 1, &[0])?;
                out[0] = join_host::expression_flags(rte1[1], 2)?[0];
            } else if c == 1 {
                let subroot = join_host::structs::relation_subquery(b)?[0];
                if subroot != 0 {
                    let parse = join_host::structs::planner(subroot)?[0];
                    let q2 = join_host::structs::query_limits(parse)?;
                    out[1] = u64::from(q2[1] != 0 || q2[2] != 0);
                    out[0] = join_host::expression_flags(parse, 2)?[0];
                }
            }
        }
        103 => {
            let v0 = join_host::structs::variable(b)?;
            let varno = v0[0] as u32;
            let varattno = (v0[0] >> 32) as i32 as i16;
            let vartype = v0[1] as u32;
            if varattno <= 0 || varno == 0 {
                return Ok(out);
            }
            let rr = join_host::structs::planner_relation(a, u64::from(varno))?;
            if rr[1] == 0 {
                return Ok(out);
            }
            let rte0 = join_host::complex::tail::range_table(rr[1], 0, 0, &[2])?;
            let rtekind = (rte0[0] & 0xff) as u32;
            if rtekind == 0 {
                out[0] = 1;
                return Ok(out);
            }
            let self_ref = ((rte0[0] >> 10) & 1) != 0;
            let sub = if rtekind == 6 && !self_ref {
                join_host::ext::relation_checks(a, rr[1], 7, &[])?[0]
            } else if rtekind == 1 && rr[0] != 0 {
                join_host::structs::relation_subquery(rr[0])?[0]
            } else {
                0
            };
            if sub != 0 {
                let parse = join_host::structs::planner(sub)?[0];
                if parse != 0 && join_host::structs::query_limits(parse)?[3] == 0 {
                    let tlist = join_host::structs::query_flags(parse)?[2];
                    let te = join_host::target_entry(tlist, varattno as u64, 0)?[0];
                    if te != 0 {
                        let ti = join_host::structs::target(te)?;
                        if ti[2] == 0 {
                            let next = join_host::ext::plain_var(ti[0], 0, 0)?[0];
                            if next != 0
                                && (join_host::structs::variable(next)?[1] as u32) == vartype
                            {
                                out[0] = 2;
                                out[1] = sub;
                                out[2] = next;
                            }
                        }
                    }
                }
            }
        }
        104 => return join_host::complex::tail::lookup(a, b, 0, &[]),
        105 => {
            let mut pt = [0u32; 16];
            let np = in_i32.len().min(16);
            for i in 0..np {
                pt[i] = in_i32[i] as u32;
            }
            out[0] = join_host::ext::rewrite(
                in_u64[0],
                in_u64[1],
                5,
                &[
                    u64_p(pt.as_ptr()),
                    np as u64,
                    in_u64[2],
                    c as u64,
                    in_u64[3],
                    in_u64[4],
                ],
            )?[0];
        }
        106 => out[0] = join_host::ext::budgets(c as u64)?[2],
        108 => {
            let relid = (join_host::structs::relation(in_u64[0])?[0] >> 32) as usize;
            let charged = unsafe { &mut *p_u64::<f64>(in_u64[3]).add(relid) };
            sift_pg_agg_plan::plan::join::push::charge_probes(
                in_u64[0],
                f64::from_bits(in_u64[2]),
                charged,
                in_u64[1],
            )?;
        }
        120 => {
            let pcxt = join_host::structs::planner_costs(a)?[2];
            join_host::complex::tail::execute(pcxt, a, 8, &[2])?[0];
        }
        140 => out[0] = join_host::structs::operator_info(a, b)?[3],
        141 => out[0] = join_host::complex::tail::range_table(a, 0, 5, &[])?[0],
        142 => {
            let parent = join_host::complex::tail::range_table(b, 0, 3, &[])?[2];
            let top = join_host::structs::relation_partitions(parent, 0)?[1];
            out[0] = join_host::index_match(a, in_u64[0], 1, &[parent, top])?[0];
        }
        143 => {
            out[0] = join_host::structs::restriction_relids(a, 0)?[3];
            out[1] = join_host::structs::restriction_relids(a, 2)?[3];
        }
        _ => {}
    }
    Ok(out)
}
