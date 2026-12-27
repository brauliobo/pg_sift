use crate::shm::agg_join::{JoinExtCtx, call_join, exports};
use sift_host::SiftError;
use sift_pg_agg_plan::plan::abi::join::CSiftAggJoinShape;
use sift_pg_agg_plan::plan::join::pg::{
    bms_from_u32s, bms_num_members, jpg, jpg_in, jpg4, list_len, list_make_ptrs, list_nth, p_u64,
    pc_u64, u64_p, u64_pm,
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
        let info = jpg4(503, u64::from(t), 0, 0, &[])?;
        let len = info[0] as i64 as i16;
        let byval = info[1] != 0;
        let coll = info[3] as u32;
        let ok = if len <= 0 || byval || coll != 0 {
            false
        } else {
            jpg(503, u64::from(t), 0, 3)? != 0
        };
        IMAGE_KEY_CACHE.with_borrow_mut(|tbl| tbl[slot] = (t, if ok { 2 } else { 1 }));
        return Ok(ok);
    }
    let info = jpg4(503, u64::from(t), 0, 0, &[])?;
    let len = info[0] as i64 as i16;
    let byval = info[1] != 0;
    let coll = info[3] as u32;
    if len <= 0 || byval || coll != 0 {
        return Ok(false);
    }
    Ok(jpg(503, u64::from(t), 0, 3)? != 0)
}
fn shape_preserved_exists(sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    if sh.sub_qual.is_null() {
        return Ok(false);
    }
    let ri = jpg4(49, u64_p(sh.sub_qual), 0, 0, &[])?;
    Ok(ri[0] != 0 && bms_num_members(ri[0])? > 0)
}
pub(crate) fn handle_pg(op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            1 => return jpg4(500, a, c as u64, 3, &[]),
            3 => out[0] = sift_pg_sys::pg_list_len(a as *const _) as u64,
            4 => {
                out[0] = sift_pg_sys::pg_list_nth_cell(a as *const _, c as usize)
                    .map_or(0, |cell| sift_pg_sys::pg_cell_ptr(cell) as u64)
            }
            5 => {
                out[0] = sift_pg_sys::pg_list_nth_cell(a as *const _, c as usize)
                    .map_or(0, |cell| sift_pg_sys::pg_cell_int(cell) as u64)
            }
            6 => out[0] = jpg(11, a, b, 0)?,
            7 => out[0] = jpg(10, a, 0, 0)?,
            8 => {
                let v = jpg4(31, a, 0, 0, &[])?;
                if b == 1 {
                    out[0] = v[3];
                } else {
                    out[0] = v[0];
                    out[1] = v[1];
                }
            }
            9 => return jpg4(33, a, 0, 0, &[]),
            10 => out[0] = jpg4(30, a, 0, 0, &[])?[0],
            11 => out[0] = jpg(13, a, b, 0)?,
            12 => out[0] = jpg(123, a, 0, 0)?,
            13 => out[0] = jpg(123, a, 0, 1)?,
            14 => out[0] = jpg(12, a, 0, 2)?,
            15 => out[0] = jpg(12, a, 0, 3)?,
            16 => out[0] = jpg(12, a, 0, 4)?,
            17 => return jpg4(504, a, 0, 3, &[]),
            18 => {
                let tag = (jpg4(504, a, 0, 3, &[])?[0] & 0xff) as u32;
                if matches!(tag, 2..=4) {
                    let jp = jpg4(69, a, 0, 0, &[])?;
                    out[0] = jp[2];
                    out[1] = jp[3];
                } else {
                    return jpg4(504, a, 0, 4, &[]);
                }
            }
            19 => {
                let jp = jpg4(69, a, 0, 0, &[])?;
                out[0] = jp[0];
                out[1] = jp[1];
            }
            20 => {
                let p = jpg4(504, a, 0, 3, &[])?;
                out[0] = jpg4(59, p[2], 0, 0, &[])?[3];
            }
            21 => out[0] = jpg(21, a, 0, 0)?,
            22 => out[0] = call_join(64, &[a, u64::from(b != 0)])?,
            23 => out[0] = jpg4(57, a, c as u64, 0, &[])?[0],
            24 => {
                let r0 = jpg4(52, a, 0, 0, &[])?;
                let r1 = jpg4(53, a, 0, 0, &[])?;
                out[0] = if b == 1 {
                    r0[3] & 1
                } else if b == 2 {
                    r1[1]
                } else {
                    r1[0]
                };
                out[1] = r0[2];
            }
            25 => return jpg4(48, a, 0, 0, &[]),
            26 => out[0] = jpg(120, a, b, 0)?,
            27 => out[0] = jpg(120, a, b, 1)?,
            28 => out[0] = jpg(120, a, b, 2)?,
            29 => out[0] = jpg(156, a, b, 0)?,
            30 => {
                let sh = &*pc_u64::<CSiftAggJoinShape>(a);
                if b == 0 {
                    let pe = shape_preserved_exists(sh)?;
                    let elem_id = if sh.elem.is_null() {
                        0
                    } else {
                        (jpg4(58, u64_pm(sh.elem), 0, 0, &[])?[0] >> 32) as u32
                    };
                    let fact_id = if sh.fact.is_null() {
                        0
                    } else {
                        (jpg4(58, u64_pm(sh.fact), 0, 0, &[])?[0] >> 32) as u32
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
                    jpg_in(120, a, b, 3, &[0])?
                } else {
                    jpg(121, b, 0, 0)?
                };
            }
            36 => {
                if b == 0 {
                    return jpg4(58, a, 0, 0, &[]);
                } else if b == 1 {
                    let r0 = jpg4(58, a, 0, 0, &[])?;
                    let r1 = jpg4(59, a, 0, 0, &[])?;
                    out[0] = r1[0];
                    out[1] = r1[2];
                    out[2] = r0[0] & 0xff;
                    out[3] = r0[3];
                } else if b == 2 {
                    let r0 = jpg4(58, a, 0, 0, &[])?;
                    let r3 = jpg4(61, a, 0, 0, &[])?;
                    out[0] = r3[1];
                    out[1] = r0[0] & 0xffff;
                } else {
                    out[0] = jpg4(59, a, 0, 0, &[])?[3];
                }
            }
            37 => out[0] = jpg4(35, a, 0, 0, &[])?[0] & 0xffff_ffff,
            38 => out[0] = jpg(15, a, 0, 6)?,
            40 => {
                out[0] = if b == 1 {
                    jpg(15, a, 0, 2)?
                } else {
                    jpg(501, a, 0, 1)?
                };
            }
            41 => out[0] = jpg4(124, a, 0, 0, &[])?[0],
            42 => out[0] = u64::from(image_key_type(a as u32)?),
            43 => out[0] = jpg4(124, a, 0, 1, &[])?[1],
            44 => {
                let j = jpg4(503, a, b, 2, &[])?;
                out[0] = j[0] & 1;
                out[1] = (j[0] >> 1) & 1;
            }
            45 => out[0] = call_join(130, &[a, b])?,
            46 => out[0] = call_join(120, &[a, b])?,
            47 => out[0] = call_join(121, &[a, b, u64::from(c != 0)])?,
            49 => out[0] = exports::join_empty_reads_dims(a, b, c as u32, 0)?.0 as u64,
            50 => out[0] = jpg(156, a, b, 2)?,
            51 => {
                let pq = jpg(156, a, b, 2)?;
                let dim_ptr = &(&*pc_u64::<CSiftAggJoinShape>(b)).dim[c as usize];
                out[0] = jpg_in(156, a, u64_p(dim_ptr), 3, &[pq])?;
            }
            53 => out[0] = jpg(23, a, b, 0)?,
            54 => {
                let tag = (jpg4(504, a, 0, 3, &[])?[0] & 0xff) as u32;
                let k: u8 = if tag == 3 {
                    1
                } else if tag == 4 {
                    2
                } else {
                    0
                };
                let jp = jpg4(69, a, 0, 0, &[])?;
                let jt = (jp[0] & 0xffff_ffff) as i32;
                let inner_unique = (jp[0] >> 32) != 0;
                let (mso, mhi) = if k == 2 {
                    let mp = jpg4(71, a, 0, 0, &[])?;
                    (mp[1] != 0, mp[2] != 0)
                } else {
                    (false, false)
                };
                out[0] = u64::from(join_side_whole(k, jt, b != 0, mso, mhi, inner_unique));
            }
            55 => {
                let opf = jpg4(503, b, 0, 1, &[])?[0];
                let s = jpg(18, a, opf, 1)? as i64 as i32;
                out[0] = (if c != 0 && s != 0 { bt_commute(s) } else { s }) as i64 as u64;
            }
            56 => out[0] = jpg(123, a, b, 2)?,
            57 => out[0] = jpg4(60, a, 0, 0, &[])?[3],
            58 => return jpg4(73, a, 0, 0, &[]),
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
            let ec = jpg4(50, a, 0, 0, &[])?;
            if b == 0 {
                let mut n = 0u64;
                let nmem = list_len(ec[1])?;
                for i in 0..nmem {
                    let em = list_nth(ec[1], i)?;
                    if jpg4(51, em, 0, 0, &[])?[1] == 0 {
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
                out[0] = jpg_in(145, fn_ptr, a, 0, &[arg])?;
            }
            JoinExtCtx::ForClauseRs { fn_ptr, arg } => {
                out[0] = u64::from(fn_ptr(a, arg)?);
            }
            _ => {}
        },
        102 => {
            let relid = (jpg4(58, b, 0, 0, &[])?[0] >> 32) as u32;
            if c == 3 {
                let rte1 = jpg4(504, a, u64::from(relid), 1, &[0])?;
                out[0] = jpg(12, rte1[2], 0, 2)?;
            } else if c == 5 {
                let rte1 = jpg4(504, a, u64::from(relid), 1, &[0])?;
                out[0] = jpg(12, rte1[1], 0, 2)?;
            } else if c == 1 {
                let subroot = jpg4(61, b, 0, 0, &[])?[0];
                if subroot != 0 {
                    let parse = jpg4(52, subroot, 0, 0, &[])?[0];
                    let q2 = jpg4(44, parse, 0, 0, &[])?;
                    out[1] = u64::from(q2[1] != 0 || q2[2] != 0);
                    out[0] = jpg(12, parse, 0, 2)?;
                }
            }
        }
        103 => {
            let v0 = jpg4(31, b, 0, 0, &[])?;
            let varno = v0[0] as u32;
            let varattno = (v0[0] >> 32) as i32 as i16;
            let vartype = v0[1] as u32;
            if varattno <= 0 || varno == 0 {
                return Ok(out);
            }
            let rr = jpg4(57, a, u64::from(varno), 0, &[])?;
            if rr[1] == 0 {
                return Ok(out);
            }
            let rte0 = jpg4(504, rr[1], 0, 0, &[2])?;
            let rtekind = (rte0[0] & 0xff) as u32;
            if rtekind == 0 {
                out[0] = 1;
                return Ok(out);
            }
            let self_ref = ((rte0[0] >> 10) & 1) != 0;
            let sub = if rtekind == 6 && !self_ref {
                jpg(130, a, rr[1], 7)?
            } else if rtekind == 1 && rr[0] != 0 {
                jpg4(61, rr[0], 0, 0, &[])?[0]
            } else {
                0
            };
            if sub != 0 {
                let parse = jpg4(52, sub, 0, 0, &[])?[0];
                if parse != 0 && jpg4(44, parse, 0, 0, &[])?[3] == 0 {
                    let tlist = jpg4(42, parse, 0, 0, &[])?[2];
                    let te = jpg(19, tlist, varattno as u64, 0)?;
                    if te != 0 {
                        let ti = jpg4(40, te, 0, 0, &[])?;
                        if ti[2] == 0 {
                            let next = jpg(123, ti[0], 0, 0)?;
                            if next != 0 && (jpg4(31, next, 0, 0, &[])?[1] as u32) == vartype {
                                out[0] = 2;
                                out[1] = sub;
                                out[2] = next;
                            }
                        }
                    }
                }
            }
        }
        104 => return jpg4(507, a, b, 0, &[]),
        105 => {
            let mut pt = [0u32; 16];
            let np = in_i32.len().min(16);
            for i in 0..np {
                pt[i] = in_i32[i] as u32;
            }
            out[0] = jpg_in(
                129,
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
            )?;
        }
        106 => out[0] = jpg4(128, c as u64, 0, 0, &[])?[2],
        108 => {
            let relid = (jpg4(58, in_u64[0], 0, 0, &[])?[0] >> 32) as usize;
            let charged = unsafe { &mut *p_u64::<f64>(in_u64[3]).add(relid) };
            sift_pg_agg_plan::plan::join::push::charge_probes(
                in_u64[0],
                f64::from_bits(in_u64[2]),
                charged,
                in_u64[1],
            )?;
        }
        120 => {
            let pcxt = jpg4(54, a, 0, 0, &[])?[2];
            jpg_in(506, pcxt, a, 8, &[2])?;
        }
        140 => out[0] = jpg4(39, a, b, 0, &[])?[3],
        141 => out[0] = jpg4(504, a, 0, 5, &[])?[0],
        142 => {
            let parent = jpg4(504, b, 0, 3, &[])?[2];
            let top = jpg4(62, parent, 0, 0, &[])?[1];
            out[0] = jpg_in(22, a, in_u64[0], 1, &[parent, top])?;
        }
        143 => {
            out[0] = jpg4(49, a, 0, 0, &[])?[3];
            out[1] = jpg4(49, a, 2, 0, &[])?[3];
        }
        _ => {}
    }
    Ok(out)
}
