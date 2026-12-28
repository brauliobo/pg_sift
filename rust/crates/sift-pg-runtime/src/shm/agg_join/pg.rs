use crate::shm::agg_join::{HOST, JoinExtCtx, exports};
use core::ffi::c_void;
use core::ptr;
use sift_col_api::agg_join::dim_guard;
use sift_col_api::agg_join::empty_reads;
use sift_col_api::agg_join::pairs;
use sift_host::SiftError;
use sift_pg_agg_plan::plan::abi::join::CSiftAggJoinShape;
use sift_pg_agg_plan::plan::host::join as join_host;
use sift_pg_agg_plan::plan::join::pg::u64_p;
use sift_pg_agg_plan::plan::join::pg::{
    bms_from_u32s, bms_num_members, list_len, list_make_ptrs, list_nth, p_u64, pc_u64,
};
use sift_pg_agg_plan::plan::join::push;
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
        let info = join_host::complex::type_layout(u64::from(t))?;
        let len = info.0 as i64 as i16;
        let byval = info.1 != 0;
        let coll = info.3 as u32;
        let ok = if len <= 0 || byval || coll != 0 {
            false
        } else {
            join_host::complex::equal_image(u64::from(t))? != 0
        };
        IMAGE_KEY_CACHE.with_borrow_mut(|tbl| tbl[slot] = (t, if ok { 2 } else { 1 }));
        return Ok(ok);
    }
    let info = join_host::complex::type_layout(u64::from(t))?;
    let len = info.0 as i64 as i16;
    let byval = info.1 != 0;
    let coll = info.3 as u32;
    if len <= 0 || byval || coll != 0 {
        return Ok(false);
    }
    Ok(join_host::complex::equal_image(u64::from(t))? != 0)
}
fn shape_preserved_exists(sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    if sh.sub_qual.is_null() {
        return Ok(false);
    }
    let ri = join_host::structs::restriction_relids(sh.sub_qual.cast_mut().cast(), 0)?;
    Ok(ri[0] != 0 && bms_num_members(ri[0] as usize as *mut sift_abi::PgBitmapset)? > 0)
}
pub(crate) fn handle_pg(op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            1 => return join_host::complex::window((a as usize as *mut u8).cast(), c as u64),
            3 => out[0] = sift_pg_sys::pg_list_len(a as *const _) as u64,
            4 => {
                out[0] = u64_p(
                    sift_pg_sys::pg_list_nth_ptr::<c_void>(a as *const _, c as usize)
                        .unwrap_or(ptr::null_mut()),
                )
            }
            5 => {
                out[0] = sift_pg_sys::pg_list_nth_cell(a as *const _, c as usize)
                    .map_or(0, |cell| sift_pg_sys::pg_cell_int(cell) as u64)
            }
            6 => {
                out[0] = join_host::equal(
                    (a as usize as *mut u8).cast(),
                    (b as usize as *mut u8).cast(),
                )?
            }
            7 => out[0] = join_host::node_kind((a as usize as *mut u8).cast())?[0],
            8 => {
                let v = join_host::structs::variable((a as usize as *mut u8).cast())?;
                if b == 1 {
                    out[0] = v[3];
                } else {
                    out[0] = v[0];
                    out[1] = v[1];
                }
            }
            9 => return join_host::structs::operator((a as usize as *mut u8).cast()),
            10 => out[0] = join_host::structs::expression_type((a as usize as *mut u8).cast())?[0],
            11 => {
                out[0] = join_host::variables(
                    (a as usize as *mut u8).cast(),
                    (b as usize as *mut u8).cast(),
                    0,
                )?[0]
            }
            12 => out[0] = join_host::ext::is_plain_var((a as usize as *mut u8).cast())?[0],
            13 => out[0] = join_host::ext::strip_relabel_const(a)?[0],
            14 => out[0] = join_host::volatile(a)?,
            15 => out[0] = join_host::has_vars(a)?,
            16 => out[0] = join_host::subplans(a)?,
            17 => return join_host::complex::tail::path_info((a as usize as *mut u8).cast()),
            18 => {
                let tag = (join_host::complex::tail::path_info((a as usize as *mut u8).cast())?[0]
                    & 0xff) as u32;
                if matches!(tag, 2..=4) {
                    let jp = join_host::structs::tail::join_path((a as usize as *mut u8).cast())?;
                    out[0] = jp[2];
                    out[1] = jp[3];
                } else {
                    return join_host::complex::tail::path_children((a as usize as *mut u8).cast());
                }
            }
            19 => {
                let jp = join_host::structs::tail::join_path((a as usize as *mut u8).cast())?;
                out[0] = jp[0];
                out[1] = jp[1];
            }
            20 => {
                let p = join_host::complex::tail::path_info((a as usize as *mut u8).cast())?;
                out[0] = join_host::structs::relation_size((p[2] as usize as *mut u8).cast())?[3];
            }
            21 => out[0] = join_host::subpath((a as usize as *mut u8).cast(), 0)?[0],
            22 => out[0] = u64::from(pairs::has_custom_path(&HOST, a, b != 0)?),
            23 => {
                out[0] = u64_p(
                    join_host::structs::planner_relation((a as usize as *mut u8).cast(), c as u64)?
                        [0],
                )
            }
            24 => {
                let r0 = join_host::structs::planner((a as usize as *mut u8).cast())?;
                let r1 = join_host::structs::planner_relids((a as usize as *mut u8).cast())?;
                out[0] = if b == 1 {
                    r0[3] & 1
                } else if b == 2 {
                    r1[1]
                } else {
                    r1[0]
                };
                out[1] = r0[2];
            }
            25 => return join_host::structs::restriction((a as usize as *mut u8).cast(), 0),
            26 => {
                out[0] = join_host::ext::planned_qual_may_raise((a as usize as *mut u8).cast(), b)?
            }
            27 => {
                out[0] = join_host::ext::planned_expr_may_raise(
                    (a as usize as *mut u8).cast(),
                    (b as usize as *mut u8).cast(),
                )?
            }
            28 => {
                out[0] =
                    join_host::ext::planned_rinfos_may_raise(a, (b as usize as *mut u8).cast())?
            }
            29 => {
                out[0] = join_host::ext::tail::join_dim_quals_raise(
                    (a as usize as *mut u8).cast(),
                    (b as usize as *mut u8).cast(),
                )?
            }
            30 => {
                let sh = &*pc_u64::<CSiftAggJoinShape>(a);
                if b == 0 {
                    let pe = shape_preserved_exists(sh)?;
                    let elem_id = if sh.elem.is_null() {
                        0
                    } else {
                        (join_host::structs::relation(sh.elem.cast())?[0] >> 32) as u32
                    };
                    let fact_id = if sh.fact.is_null() {
                        0
                    } else {
                        (join_host::structs::relation(sh.fact.cast())?[0] >> 32) as u32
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
                    out[2] = u64_p(sh.fact);
                    out[3] = u64_p(sh.elem);
                } else {
                    out[0] = u64_p(sh.resid);
                    out[1] = u64_p(sh.splits);
                    out[2] = u64_p(sh.test_dims);
                    out[3] = u64_p(sh.sub_qual.cast_mut());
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
                    out[1] = u64_p(d.rels);
                    out[2] = u64_p(d.under);
                    out[3] = u64_p(d.on);
                } else {
                    out[0] = u64_p(d.rel);
                    out[1] = u64_p(d.path);
                    out[2] = u64_p(d.range);
                    out[3] = u64_p(d.bound[0]);
                }
            }
            32 => {
                let idx = (b & 0xffff_ffff) as usize;
                let k = c as usize;
                let d = &(&*pc_u64::<CSiftAggJoinShape>(a)).dim[idx];
                if (b >> 32) == 0 {
                    out[0] = u64_p(d.probe[k].cast_mut());
                    out[1] = u64_p(d.key[k].cast_mut());
                    out[2] = u64_p(d.kexpr[k].cast_mut());
                    out[3] = u64::from(d.kpos[k] as u32) | (u64::from(d.null_safe[k]) << 32);
                } else {
                    out[0] = u64::from(d.kopno[k]);
                    out[1] = u64::from(d.kcoll[k]);
                    out[2] = u64_p(d.bound[1]);
                }
            }
            33 => {
                out[0] = sift_pg_agg_plan::plan::join::plan::join_role(
                    (a as usize as *mut u8).cast(),
                    (b as usize as *mut u8).cast(),
                )? as i64 as u64;
            }
            34 => {
                out[0] = if a != 0 {
                    join_host::ext::planned_expr_may_raise_after(
                        (a as usize as *mut u8).cast(),
                        (b as usize as *mut u8).cast(),
                        ptr::null_mut(),
                    )?
                } else {
                    join_host::ext::node_may_raise((b as usize as *mut u8).cast())?
                };
            }
            36 => {
                if b == 0 {
                    return join_host::structs::relation((a as usize as *mut u8).cast());
                } else if b == 1 {
                    let r0 = join_host::structs::relation((a as usize as *mut u8).cast())?;
                    let r1 = join_host::structs::relation_size((a as usize as *mut u8).cast())?;
                    out[0] = r1[0];
                    out[1] = r1[2];
                    out[2] = r0[0] & 0xff;
                    out[3] = r0[3];
                } else if b == 2 {
                    let r0 = join_host::structs::relation((a as usize as *mut u8).cast())?;
                    let r3 = join_host::structs::relation_subquery((a as usize as *mut u8).cast())?;
                    out[0] = r3[1];
                    out[1] = r0[0] & 0xffff;
                } else {
                    out[0] = join_host::structs::relation_size((a as usize as *mut u8).cast())?[3];
                }
            }
            37 => out[0] = join_host::structs::parameter(a, ptr::null_mut())?[0] & 0xffff_ffff,
            38 => out[0] = u64_p(join_host::boolean_argument((a as usize as *mut u8).cast())?),
            40 => {
                out[0] = if b == 1 {
                    join_host::relabeltype_arg((a as usize as *mut u8).cast())?
                } else {
                    u64_p(join_host::complex::walk_expr_children(
                        (a as usize as *mut u8).cast(),
                    )?)
                };
            }
            41 => out[0] = join_host::ext::aggregate_class(a, 0)?[0],
            42 => out[0] = u64::from(image_key_type(a as u32)?),
            43 => out[0] = join_host::ext::aggregate_class(a, 1)?[1],
            44 => {
                let j = join_host::complex::join_support(a, b)?;
                out[0] = j.0 & 1;
                out[1] = (j.0 >> 1) & 1;
            }
            45 => out[0] = empty_reads::own_paths(&HOST, a, b)?,
            46 => out[0] = dim_guard::guard_paths(&HOST, a, b)?,
            47 => out[0] = u64::from(dim_guard::dim_provably_non_empty(&HOST, a, b, c != 0)?),
            49 => {
                out[0] =
                    exports::join_empty_reads_dims(a as usize as *mut u8, b, c as u32, 0)?.0 as u64
            }
            50 => out[0] = u64_p(join_host::ext::tail::join_fact_probe_quals(a, b)?),
            51 => {
                let pq = join_host::ext::tail::join_fact_probe_quals(a, b)?;
                let dim_ptr = &(&*pc_u64::<CSiftAggJoinShape>(b)).dim[c as usize];
                out[0] = join_host::ext::tail::join_dim_raises(
                    a,
                    ptr::from_ref(dim_ptr).cast_mut().cast(),
                    pq,
                )?;
            }
            53 => {
                out[0] = join_host::compare_paths(
                    (a as usize as *mut u8).cast(),
                    (b as usize as *mut u8).cast(),
                    0,
                    &[],
                )?[0]
            }
            54 => {
                let tag = (join_host::complex::tail::path_info((a as usize as *mut u8).cast())?[0]
                    & 0xff) as u32;
                let k: u8 = if tag == 3 {
                    1
                } else if tag == 4 {
                    2
                } else {
                    0
                };
                let jp = join_host::structs::tail::join_path((a as usize as *mut u8).cast())?;
                let jt = (jp[0] & 0xffff_ffff) as i32;
                let inner_unique = (jp[0] >> 32) != 0;
                let (mso, mhi) = if k == 2 {
                    let mp = join_host::structs::tail::merge_path((a as usize as *mut u8).cast())?;
                    (mp[1] != 0, mp[2] != 0)
                } else {
                    (false, false)
                };
                out[0] = u64::from(join_side_whole(k, jt, b != 0, mso, mhi, inner_unique));
            }
            55 => {
                let opf = join_host::complex::type_cache(b)?.0;
                let s = join_host::operator_strategy(a, opf)? as i64 as i32;
                out[0] = (if c != 0 && s != 0 { bt_commute(s) } else { s }) as i64 as u64;
            }
            56 => {
                out[0] = join_host::ext::pgexpr_plan_ok(
                    (a as usize as *mut u8).cast(),
                    (b as usize as *mut u8).cast(),
                )?
            }
            57 => out[0] = join_host::structs::relation_paths((a as usize as *mut u8).cast())?[3],
            58 => return join_host::structs::tail::path_params(a),
            _ => {}
        }
        Ok(out)
    }
}
pub(crate) fn handle_shared_ext(
    ctx: JoinExtCtx,
    op: u32,
    a: *mut u8,
    b: *mut u8,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        2 => {
            let ids: Vec<u32> = in_i32.iter().map(|&x| x as u32).collect();
            out[0] = u64_p(bms_from_u32s(&ids)?);
        }
        35 => out[0] = u64_p(list_make_ptrs(in_u64)?),
        100 => {
            let ec = join_host::structs::equivalence(a.cast())?;
            if b.is_null() {
                let mut n = 0u64;
                let nmem = list_len(ec[1] as usize as *mut sift_abi::PgList)?;
                for i in 0..nmem {
                    let em = list_nth(ec[1] as usize as *mut sift_abi::PgList, i)?.cast::<c_void>();
                    if join_host::structs::member(em.cast())?[1] == 0 {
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
                out[0] = u64_p(
                    join_host::ext::tail::callback(
                        (fn_ptr as usize as *mut u8).cast(),
                        a.cast(),
                        0,
                        &[(arg as usize as *mut u8).cast()],
                    )?[0],
                );
            }
            JoinExtCtx::ForClauseRs { fn_ptr, arg } => {
                out[0] = u64::from(fn_ptr(u64_p(a), arg)?);
            }
            _ => {}
        },
        102 => {
            let relid = (join_host::structs::relation(b.cast())?[0] >> 32) as u32;
            if c == 3 {
                let rte1 = join_host::complex::tail::rte_children(a.cast(), u64::from(relid))?;
                out[0] = join_host::volatile(rte1.2)?;
            } else if c == 5 {
                let rte1 = join_host::complex::tail::rte_children(a.cast(), u64::from(relid))?;
                out[0] = join_host::volatile(rte1.1)?;
            } else if c == 1 {
                let subroot =
                    join_host::structs::relation_subquery(b.cast())?[0] as usize as *mut u8;
                if !subroot.is_null() {
                    let parse = join_host::structs::planner(subroot.cast())?[0];
                    let q2 = join_host::structs::query_limits(parse)?;
                    out[1] = u64::from(q2[1] != 0 || q2[2] != 0);
                    out[0] = join_host::volatile(parse)?;
                }
            }
        }
        103 => {
            let v0 = join_host::structs::variable(b.cast())?;
            let varno = v0[0] as u32;
            let varattno = (v0[0] >> 32) as i32 as i16;
            let vartype = v0[1] as u32;
            if varattno <= 0 || varno == 0 {
                return Ok(out);
            }
            let rr = join_host::structs::planner_relation(a.cast(), u64::from(varno))?;
            if rr[1].is_null() {
                return Ok(out);
            }
            let rte0 = join_host::complex::tail::rte_info(rr[1])?;
            let rtekind = (rte0.0 & 0xff) as u32;
            if rtekind == 0 {
                out[0] = 1;
                return Ok(out);
            }
            let self_ref = ((rte0.0 >> 10) & 1) != 0;
            let sub = if rtekind == 6 && !self_ref {
                join_host::ext::cte_root(a.cast(), rr[1])?.cast()
            } else if rtekind == 1 && !rr[0].is_null() {
                join_host::structs::relation_subquery(rr[0])?[0] as usize as *mut u8
            } else {
                ptr::null_mut::<c_void>().cast()
            };
            if !sub.is_null() {
                let parse = join_host::structs::planner(sub.cast())?[0];
                if parse != 0 && join_host::structs::query_limits(parse)?[3] == 0 {
                    let tlist = join_host::structs::query_flags(parse)?[2];
                    let te = join_host::tle_by_resno(tlist, varattno as u64)?;
                    if !te.is_null() {
                        let ti = join_host::structs::target(te)?;
                        if ti[2] == 0 {
                            let next =
                                join_host::ext::is_plain_var((ti[0] as usize as *mut u8).cast())?
                                    [0];
                            if next != 0
                                && (join_host::structs::variable((next as usize as *mut u8).cast())?
                                    [1] as u32)
                                    == vartype
                            {
                                out[0] = 2;
                                out[1] = u64_p(sub);
                                out[2] = next;
                            }
                        }
                    }
                }
            }
        }
        104 => return join_host::complex::tail::stat_int_span(a.cast(), b.cast()),
        105 => {
            let mut pt = [0u32; 16];
            let np = in_i32.len().min(16);
            for i in 0..np {
                pt[i] = in_i32[i] as u32;
            }
            out[0] = join_host::ext::star_dim_bytes(
                in_u64[0],
                in_u64[1],
                pt.as_ptr().cast_mut().cast(),
                np as u64,
                in_u64[2],
                c as u64,
                in_u64[3],
                in_u64[4],
            )?;
        }
        106 => out[0] = join_host::ext::budgets(c as u64)?[2],
        108 => {
            let relid = (join_host::structs::relation((in_u64[0] as usize as *mut u8).cast())?[0]
                >> 32) as usize;
            let charged = unsafe { &mut *p_u64::<f64>(in_u64[3]).add(relid) };
            push::charge_probes(
                (in_u64[0] as usize as *mut u8).cast(),
                f64::from_bits(in_u64[2]),
                charged,
                (in_u64[1] as usize as *mut u8).cast(),
            )?;
        }
        120 => {
            let pcxt = join_host::structs::planner_costs(a.cast())?[2] as usize as *mut u8;
            join_host::complex::tail::execute_join_cb(pcxt.cast(), a.cast())?;
        }
        140 => out[0] = join_host::structs::operator_info(u64_p(a), b.cast())?[3],
        141 => out[0] = u64_p(join_host::complex::tail::index_path_clauses(a.cast())?.0),
        142 => {
            let parent = join_host::complex::tail::path_info(b.cast())?[2] as usize as *mut u8;
            let top = join_host::structs::relation_partitions(parent.cast(), 0)?[1];
            out[0] = u64_p(join_host::adjust_appendrel(
                a.cast(),
                (in_u64[0] as usize as *mut u8).cast(),
                parent.cast(),
                top,
            )?);
        }
        143 => {
            out[0] = join_host::structs::restriction_relids(a.cast(), 0)?[3];
            out[1] = join_host::structs::restriction_relids(a.cast(), 2)?[3];
        }
        _ => {}
    }
    Ok(out)
}
