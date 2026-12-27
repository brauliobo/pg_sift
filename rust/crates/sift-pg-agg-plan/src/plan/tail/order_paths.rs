//! Rust implementation of `tail_d` (`order_paths`, `order_push_paths`,
//! `order_pathlist`, `sift_shared_reduce_build_ext`), replacing
//! `src/host_pg/agg_plan_pl_tail_d.c`.

#![cfg(feature = "host-pg")]

use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_cost::plan_tail::{order_plan::ordered_copy_costs, run_plan_tail_entry};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::exec_group_topk::CSiftAggTopKItem;

use crate::hooks::{sift_agg_has_numeric_paths, sift_agg_spec_path_avgs};
use crate::plan::abi::rewrite::{
    RELOPT_BASEREL, REWRITE_TAG_CUSTOM_PATH as TAG_CUSTOM_PATH,
    REWRITE_TAG_INCSORT_PATH as TAG_INCSORT_PATH, REWRITE_TAG_PROJ_PATH as TAG_PROJ_PATH,
    REWRITE_TAG_SORT_PATH as TAG_SORT_PATH, REWRITE_TAG_VAR as TAG_VAR, TAG_SUBQ_PATH,
};
use crate::plan::bridge::pg::lappend;
use crate::plan::bridge::pg::list_concat_copy;
use crate::plan::bridge::pg::list_copy;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_member;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::list_to_vec;
use crate::plan::bridge::pg::pg_equal;
use crate::plan::bridge::pg::run_pg;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;

fn unpack_orderable_spec(priv_list: u64) -> Result<*mut CSiftAggSpec, SiftError> {
    let s: *mut CSiftAggSpec = crate::ile::host_spec::spec_unpack_impl(
        list_nth(priv_list, 0)? as *mut _,
        core::ptr::null_mut(),
    )?
    .cast();
    // SAFETY: `s` was unpacked above.
    let sp = unsafe { &*s };
    // SAFETY: the unpacked spec owns a live array of aggregate calls.
    let (pavgs, hnum) = unsafe { (sift_agg_spec_path_avgs(s), sift_agg_has_numeric_paths(s)) };
    if sp.topk > 0
        || sp.rows
        || sp.lock_k > 0
        || sp.par_strategy != 0
        || sp.nkeys == 0
        || pavgs > 0
        || hnum
    {
        free_spec(s)?;
        return Ok(ptr::null_mut());
    }
    Ok(s)
}

fn run_order_entry(entry: u32, args: &[u64]) -> Result<[u64; 2], SiftError> {
    let ob = core::cell::RefCell::new(OrderBuild {
        s: ptr::null_mut(),
        scan_tlist: 0,
        paid: false,
        exprs: 0,
        any_expr: false,
    });
    let _ext =
        PtRestHost::bind(|_, a, b, c, d, u, i| order_ext(&mut ob.borrow_mut(), a, b, c, d, u, i));
    let host = PtRestHost::new(&_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(entry, &host, args, &mut out)?;
    Ok(out)
}

struct OrderBuild {
    s: *mut CSiftAggSpec,
    scan_tlist: u64,
    paid: bool,
    exprs: u64,
    any_expr: bool,
}

fn trivial_target(rel: u64, rti: u32) -> Result<bool, SiftError> {
    let mut attno = 1i16;
    for n in list_to_vec(node_get(48, rel, 2)[1])? {
        if tag_of(n) != TAG_VAR {
            return Ok(false);
        }
        let v0 = node_get(11, n, 0);
        if (v0[0] as u32) != rti || (v0[1] as i64 as i16) != attno {
            return Ok(false);
        }
        attno += 1;
    }
    let subroot = node_get(48, rel, 4)[3];
    let sub_tl = node_get(1, node_get(47, subroot, 0)[0], 0)[3];
    Ok(i32::from(attno) == list_len(sub_tl) + 1)
}

fn wanted_orders(root: u64, extra: u64) -> Result<u64, SiftError> {
    let p2 = node_get(47, root, 2);
    let mut wanted = 0u64;
    for pks in [p2[3], p2[2], p2[1], extra] {
        if pks != 0 && !list_member(wanted, pks)? {
            wanted = lappend(wanted, pks)?;
        }
    }
    let parse = node_get(47, root, 0)[0];
    let tl = node_get(1, parse, 0)[3];
    for wc in list_to_vec(node_get(1, parse, 3)[1])? {
        let w = node_get(40, wc, 0);
        let sc = list_concat_copy(w[1], w[2])?;
        let wpk = pg_try(103, &[root, sc, tl, 5])?[0];
        if wpk != 0 && !list_member(wanted, wpk)? {
            wanted = lappend(wanted, wpk)?;
        }
    }
    Ok(wanted)
}

fn make_ordered_copy(
    root: u64,
    cp: u64,
    pathkeys: u64,
    s: *mut CSiftAggSpec,
    paid: bool,
) -> Result<u64, SiftError> {
    let top = pg_try(126, &[cp, 0, 0, 7])?[0];
    node_set(23, top, 5, pathkeys, 0);
    if !paid {
        let parent = node_get(51, cp, 0)[1];
        let sort = pg_try(97, &[root, parent, cp, pathkeys, (-1.0f64).to_bits(), 0, 0])?[0];
        let cp1 = node_get(51, cp, 1);
        let s1 = node_get(51, sort, 1);
        let dis = f64::from_bits(pg_try(126, &[0, 0, 0, 3])?[0]);
        let cpu_op = f64::from_bits(node_get(55, 0, 0)[0]);
        let force = node_get(55, 0, 1)[1] != 0;
        let (st, tot) = ordered_copy_costs(
            f64::from_bits(cp1[2]),
            f64::from_bits(s1[1]),
            f64::from_bits(s1[2]),
            f64::from_bits(s1[0]),
            dis,
            cpu_op,
            if force { 1e-6 } else { 1.0 },
        );
        node_set(23, top, 6, st.to_bits(), tot.to_bits());
    }
    let priv_l = list_copy(node_get(51, cp, 2)[2])?;
    let packed = crate::ile::host_spec::spec_pack_impl(s)? as u64;
    crate::plan::host::client::list_replace(priv_l as *mut _, 0, packed as *mut _);
    node_set(23, top, 8, priv_l, 0);
    Ok(top)
}

pub fn free_spec_pub(s: *mut CSiftAggSpec) -> Result<(), SiftError> {
    free_spec(s)
}

fn free_spec(s: *mut CSiftAggSpec) -> Result<(), SiftError> {
    if !s.is_null() {
        // SAFETY: `s` was unpacked with `sift_agg_spec_unpack`.
        let sp = unsafe { &*s };
        for p in [
            p2u(sp.part_index),
            p2u(sp.part_attno),
            p2u(sp.part_is_table),
            p2u(sp.key),
            p2u(sp.agg),
            p2u(sp.set_mask),
            p2u(sp.func),
            p2u(sp.out),
            p2u(sp.ext),
            p2u(s),
        ] {
            if p != 0 {
                let _ = crate::plan::host::pg::free(p as *mut _)?;
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn order_ext(
    b: &mut OrderBuild,
    a: u64,
    c_arg: u64,
    c: u64,
    d: i32,
    in_u64: &[u64],
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut out = [0u64; 4];
        let methods = node_get(55, 0, 4);
        match d {
            1 => {
                if tag_of(a) != TAG_CUSTOM_PATH {
                    return Ok(out);
                }
                let p0 = node_get(51, a, 0);
                let p2 = node_get(51, a, 2);
                if (p2[1] != methods[0] && p2[1] != methods[3]) || ((p0[0] >> 16) & 1) != 0 {
                    return Ok(out);
                }
                let s = unpack_orderable_spec(p2[2])?;
                if s.is_null() {
                    return Ok(out);
                }
                let sp = &mut *s;
                let scan_tlist = list_nth(p2[2], 1)?;
                b.s = s;
                b.scan_tlist = scan_tlist;
                b.paid = sp.nord > 0;
                b.exprs = 0;
                b.any_expr = false;
                sp.nord = 0;
                sp.ord_expr = ptr::null_mut();
                out = [1, scan_tlist, sp.nkeys as u64, 0];
            }
            2 => {
                free_spec(b.s)?;
                b.s = ptr::null_mut();
            }
            3 => {
                let max_items = node_get(55, 0, 2)[3] as i32;
                let sp = &mut *b.s;
                if sp.nord >= max_items {
                    return Ok(out);
                }
                let pk = node_get(46, a, 3);
                let idx = sp.nord as usize;
                sp.ord[idx] = CSiftAggTopKItem {
                    pos: in_i32[0],
                    sortop: c_arg as u32,
                    collid: pk[1] as u32,
                    nulls_first: (pk[0] >> 32) != 0,
                };
                sp.nord += 1;
                b.exprs = lappend(b.exprs, c)?;
                b.any_expr |= c != 0;
                out[0] = 1;
            }
            4 => {
                (*b.s).ord_expr = if b.any_expr {
                    u2p(b.exprs)
                } else {
                    ptr::null_mut()
                };
                out[0] = make_ordered_copy(a, c_arg, c, b.s, b.paid)?;
            }
            5 => {
                if in_u64.first() == Some(&1) {
                    let em = node_get(46, list_nth(a, c_arg as i32)?, 2);
                    out = [em[0], em[1], em[2], 0];
                } else {
                    let pk = node_get(46, a, 3);
                    out = [pk[0], pk[1], pk[2], 0];
                }
            }
            6 => out[0] = pg_try(126, &[a, c_arg, 0, 4])?[0],
            7 => {
                let np = crate::plan::host::pg::make_or_copy(23, a as *mut _)? as u64;
                let old_sub = node_get(51, a, 2)[0];
                let wp1 = node_get(51, a, 1);
                let b1 = node_get(51, c_arg, 1);
                let os1 = node_get(51, old_sub, 1);
                node_set(23, np, 9, c_arg, 0);
                node_set(23, np, 5, 0, 0);
                let ns = f64::from_bits(wp1[1]) + f64::from_bits(b1[1]) - f64::from_bits(os1[1]);
                let nt = f64::from_bits(wp1[2]) + f64::from_bits(b1[2]) - f64::from_bits(os1[2]);
                node_set(23, np, 6, ns.to_bits(), nt.to_bits());
                let _ = pg_try(126, &[np, c_arg, old_sub, 2])?;
                out[0] = np;
            }
            8 => {
                let o0 = node_get(51, c_arg, 0);
                out[0] = pg_try(97, &[a, o0[1], c, o0[2], 0, 0, 2])?[0];
            }
            9 => {
                let rel = node_get(51, c_arg, 0)[1];
                let rti = (node_get(48, rel, 0)[0] & 0xFFFF) as u32;
                let req = node_get(51, c_arg, 1)[3];
                out[0] = pg_try(
                    97,
                    &[a, rel, c, u64::from(trivial_target(rel, rti)?), 0, req, 3],
                )?[0];
            }
            10 => {
                let subroot = node_get(48, a, 4)[3];
                let sub_tl = node_get(1, node_get(47, subroot, 0)[0], 0)[3];
                out = [node_get(48, a, 0)[0] & 0xFFFF, subroot, sub_tl, 0];
            }
            11 => {
                let w2 = node_get(51, c_arg, 2);
                let wc = node_get(40, w2[1], 0);
                let ptl = node_get(47, a, 0)[3];
                let pks = pg_try(103, &[a, list_concat_copy(wc[1], wc[2])?, ptl, 5])?[0];
                let sub = w2[0];
                let st = tag_of(sub);
                let inner = if st == TAG_SORT_PATH || st == TAG_INCSORT_PATH {
                    node_get(51, sub, 2)[0]
                } else {
                    sub
                };
                out = [pks, wc[1], ptl, inner];
            }
            12 => {
                if in_u64.first() == Some(&1) {
                    let p1 = node_get(51, a, 1);
                    out[0] = p1[0];
                    out[1] = p1[2];
                } else if tag_of(a) == TAG_PROJ_PATH {
                    out[0] = node_get(51, a, 2)[0];
                } else if tag_of(a) == TAG_SUBQ_PATH {
                    out[0] = node_get(51, a, 2)[0];
                    out[1] = node_get(51, a, 0)[1];
                }
            }
            14 => {
                let extra = if c_arg == 1 {
                    node_get(47, a, 2)[0]
                } else {
                    let pr = node_get(47, a, 0)[1];
                    if pr != 0
                        && (node_get(47, pr, 3)[0] != 0 || node_get(47, pr, 2)[3] != 0)
                        && node_get(1, node_get(47, pr, 0)[0], 2)[2] == 0
                    {
                        let gc = node_get(47, a, 0)[2];
                        let tl = node_get(1, node_get(47, a, 0)[0], 0)[3];
                        pg_try(103, &[a, gc, tl, 5])?[0]
                    } else {
                        0
                    }
                };
                out[0] = wanted_orders(a, extra)?;
            }
            15 => {
                out[0] = node_get(48, a, 1)[2];
                out[1] = node_get(55, 0, 1)[1];
            }
            16 => {
                let _ = pg_try(103, &[a, c_arg, 0, 0])?;
            }
            _ => {}
        }
        Ok(out)
    }
}

pub fn order_paths_impl(root: u64, out_rel: u64) -> Result<(), SiftError> {
    let pr = node_get(47, root, 0)[1];
    let extra = if pr != 0
        && (node_get(47, pr, 3)[0] != 0 || node_get(47, pr, 2)[3] != 0)
        && node_get(1, node_get(47, pr, 0)[0], 2)[2] == 0
    {
        let gc = node_get(47, root, 0)[2];
        let tl = node_get(1, node_get(47, root, 0)[0], 0)[3];
        pg_try(103, &[root, gc, tl, 5])?[0]
    } else {
        0
    };
    let wanted = wanted_orders(root, extra)?;
    if wanted == 0 {
        return Ok(());
    }
    let force = node_get(55, 0, 1)[1] != 0;
    let max_items = node_get(55, 0, 2)[3] as i32;
    let methods = node_get(55, 0, 4);
    if list_len(wanted) == 1 && list_len(list_nth(wanted, 0)?) == 1 && max_items >= 1 {
        let pks = list_nth(wanted, 0)?;
        let pk = list_nth(pks, 0)?;
        let pathlist = list_to_vec(node_get(48, out_rel, 1)[2])?;
        let (mut has_custom, mut cheapest) = (false, 0.0f64);
        for &path in &pathlist {
            if tag_of(path) == TAG_CUSTOM_PATH {
                let tc = f64::from_bits(node_get(51, path, 1)[2]);
                if !has_custom || tc < cheapest {
                    cheapest = tc;
                }
                has_custom = true;
            }
        }
        if !has_custom {
            return Ok(());
        }
        let mut added = Vec::new();
        let mut handled = true;
        let pk_info = node_get(46, pk, 3);
        let members = list_to_vec(pk_info[2])?;
        for &path in &pathlist {
            if tag_of(path) != TAG_CUSTOM_PATH {
                continue;
            }
            let p0 = node_get(51, path, 0);
            let p1 = node_get(51, path, 1);
            let p2 = node_get(51, path, 2);
            if (force && f64::from_bits(p1[2]) > cheapest * 1.01)
                || f64::from_bits(p1[0]) < 2.0
                || (p2[1] != methods[0] && p2[1] != methods[3])
                || ((p0[0] >> 16) & 1) != 0
            {
                continue;
            }
            let s = unpack_orderable_spec(p2[2])?;
            if s.is_null() {
                continue;
            }
            // SAFETY: `s` is non-null from `unpack_orderable_spec`.
            let sp = unsafe { &mut *s };
            let scan_tl = list_to_vec(list_nth(p2[2], 1)?)?;
            let (mut pos, mut sortop) = (-1i32, 0u32);
            for &em in &members {
                let e = node_get(46, em, 2);
                if e[2] != 0 || tag_of(e[0]) != TAG_VAR {
                    continue;
                }
                for (k, &te) in scan_tl.iter().enumerate() {
                    if k as i32 >= sp.nkeys {
                        break;
                    }
                    let tex = node_get(28, te, 0)[0];
                    if tag_of(tex) == TAG_VAR && pg_equal(tex, e[0])? {
                        pos = k as i32;
                        sortop = pg_try(126, &[pk, e[1], 0, 4])?[0] as u32;
                        break;
                    }
                }
                if pos >= 0 {
                    break;
                }
            }
            if pos < 0 || sortop == 0 {
                free_spec(s)?;
                handled = false;
                break;
            }
            let paid = sp.nord > 0;
            sp.nord = 1;
            sp.ord_expr = ptr::null_mut();
            sp.ord[0] = CSiftAggTopKItem {
                pos,
                sortop,
                collid: pk_info[1] as u32,
                nulls_first: (pk_info[0] >> 32) != 0,
            };
            added.push(make_ordered_copy(root, path, pks, s, paid)?);
            free_spec(s)?;
        }
        if handled {
            for np in added {
                let _ = pg_try(103, &[out_rel, np, 0, 0])?;
            }
            return Ok(());
        }
    }
    let _ = run_order_entry(25, &[root, out_rel])?;
    Ok(())
}

pub unsafe fn sift_agg_order_paths(root: *mut sift_abi::HostPlannerInfo, out: *mut c_void) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg((), || order_paths_impl(p2u(root), p2u(out))) };
}

pub unsafe extern "C" fn sift_agg_order_push_paths(
    root: *mut sift_abi::HostPlannerInfo,
    out_rel: *mut c_void,
    cp: *const c_void,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            let _ = run_order_entry(26, &[p2u(root), p2u(out_rel), p2u(cp)])?;
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pl_rest_order_pathlist(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    rti: u32,
    rte: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let (ru, relu, rteu) = (p2u(root), p2u(rel), p2u(rte));
            if node_get(55, 0, 1)[0] == 0
                || (node_get(2, rteu, 0)[0] & 0xFF) != 2
                || node_get(48, relu, 4)[3] == 0
                || node_get(47, ru, 3)[0] == 0
                || ((node_get(48, relu, 0)[0] >> 16) & 0xFF) as u32 != RELOPT_BASEREL
            {
                return Ok(());
            }
            let subroot = node_get(48, relu, 4)[3];
            let final_rel = pg_try(116, &[subroot, node_get(55, 0, 6)[3], 0, 0, 2])?[0];
            let ctp = node_get(48, final_rel, 1)[3];
            if ctp == 0 {
                return Ok(());
            }
            let qpks = node_get(47, ru, 3)[0];
            let out = run_order_entry(27, &[ru, relu, qpks, subroot, ctp])?;
            if out[0] != 0 {
                let lat = node_get(48, relu, 5)[0];
                let sp = pg_try(
                    97,
                    &[
                        ru,
                        relu,
                        out[0],
                        u64::from(trivial_target(relu, rti)?),
                        qpks,
                        lat,
                        3,
                    ],
                )?[0];
                let _ = pg_try(103, &[relu, sp, 0, 0])?;
            }
            Ok(())
        })
    }
}
