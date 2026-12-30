use crate::amscan::ord_merge::{cur_addr_ok, cur_at_impl};
use crate::amscan::{
    OrdMergeCurC, SIFT_CGORD_STR_MAX, SIFT_GORD_CHECK, SIFT_GORD_EXACT, SIFT_GORD_UNKNOWN,
    SiftOrdMergeC, SiftOrdPendC, gdead_stat_add, noskip_enabled,
};
use crate::c::sift_host_limit_get;
use crate::seg::SiftCGOrdBufC;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
const GORD_PEND_MAX: i64 = 1 << 20;
use crate::scan::gorder::{
    sift_rs_col_gorder_before, sift_rs_col_gorder_exact, sift_rs_col_gorder_group_at,
    sift_rs_col_gorder_head, sift_rs_col_gorder_seek, sift_rs_col_gorder_str,
    sift_rs_col_gorder_strrank,
};
use crate::scan::{alloc_in_try, check_status, palloc_try, palloc0_try, pfree_try, repalloc_try};
const GORD_SKIP_LEFT: i64 = 32;
const GORD_SKIP_PASSES: c_int = 3;
const GORD_TEXT_SKIP_MIN: u32 = 2048;
unsafe fn ordm_group_load(
    g: &mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        while (*c).gnext < (*c).ngrp {
            let gi = if g.desc {
                (*c).ngrp - 1 - (*c).gnext
            } else {
                (*c).gnext
            };
            let (gval, vs, ve, ns, ne) =
                sift_rs_col_gorder_group_at(g.src, (*c).src, g.leaf, gi, err)?;
            (*c).gval = gval;
            (*c).ns = ns;
            (*c).ne = ne;
            (*c).gnext += 1;
            (*c).pos = vs;
            (*c).end = ve;
            (*c).gnull = false;
            if ve > vs || ne > ns {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub(crate) unsafe fn ordm_group_next_impl(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        loop {
            if (*c).pos < (*c).end {
                let p = (*c).pos;
                (*c).pos += 1;
                let (_, a) = cur_at_impl(g, c, p, err)?;
                (*c).have = true;
                (*c).cls = 1;
                (*c).k = (*c).gval;
                (*c).tid = a;
                return Ok(());
            }
            if !(*c).gnull && (*c).ne > (*c).ns {
                (*c).gnull = true;
                (*c).pos = (*c).ns;
                (*c).end = (*c).ne;
                continue;
            }
            if !ordm_group_load(&mut *(g), c, err)? {
                (*c).have = false;
                (*c).region = 2;
                return Ok(());
            }
        }
    }
}
unsafe fn gm_before(
    g: &mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    v: i64,
    groups: &mut u32,
    err: &mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        let idx = sift_host::sort::try_partition_point_usize_err(0, (*c).ngrp as usize, |mid| {
            let (grp, ..) = sift_rs_col_gorder_group_at(g.src, (*c).src, g.leaf, mid as u32, err)?;
            Ok(if g.desc { grp <= v } else { grp < v })
        })? as u32;
        let prefix = if idx >= (*c).ngrp {
            (*c).entries
        } else {
            let (_, vs, _, ns, _) = sift_rs_col_gorder_group_at(g.src, (*c).src, g.leaf, idx, err)?;
            vs + (ns - (*c).values)
        };
        *groups = if g.desc { (*c).ngrp - idx } else { idx };
        Ok(if g.desc {
            (*c).entries - prefix
        } else {
            prefix
        })
    }
}
unsafe fn pend_push(
    g: &mut SiftOrdMergeC,
    tid: u64,
    key: i64,
    cur: c_int,
    check: bool,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        if g.npend == g.cpend {
            g.cpend = (g.cpend * 2).max(1024);
            let bytes = g.cpend as usize * size_of::<SiftOrdPendC>();
            let mut np = ptr::null_mut();
            if g.pend.is_null() {
                check_status(alloc_in_try(g.cxt, bytes, &mut np, err))?;
            } else {
                check_status(repalloc_try(
                    (g.pend as *mut u8).cast(),
                    bytes,
                    &mut np,
                    err,
                ))?;
            }
            g.pend = np as *mut SiftOrdPendC;
        }
        *g.pend.add(g.npend as usize) = SiftOrdPendC {
            tid,
            key,
            check,
            cur,
        };
        g.npend += 1;
        Ok(())
    }
}
unsafe fn ordm_group_skip(
    g: *mut SiftOrdMergeC,
    k: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        let ncur = (*g).ncur as usize;
        for i in 0..ncur {
            let c = *(*g).cur.add(i);
            if !(*c).gm || (*c).gskip != 0 {
                return Ok(0);
            }
        }
        if (*g).npend != 0 || (*(*(*g).cur)).ngrp == 0 {
            return Ok(0);
        }
        let pend_max = sift_host_limit_get(c"skip_pending".as_ptr(), GORD_PEND_MAX) as u32;
        let mut tp = ptr::null_mut();
        check_status(palloc_try(ncur * size_of::<u32>(), &mut tp, &mut *err))?;
        let take = tp as *mut u32;
        let mut addr_p: *mut c_void = core::ptr::null_mut();
        let mut room = 0u32;
        let body = (|| -> Result<u32, SiftStatus> {
            let c0 = *(*g).cur;
            let (mut lo, hi) = (0u32, (*c0).ngrp - 1);
            let (mut vs, mut ve, mut ns, mut ne) = (0u32, 0u32, 0u32, 0u32);
            let group_at_ord = |c: *mut OrdMergeCurC,
                                ord: u32,
                                vs: &mut u32,
                                ve: &mut u32,
                                ns: &mut u32,
                                ne: &mut u32|
             -> Result<i64, SiftStatus> {
                let gi = if (*g).desc { (*c).ngrp - 1 - ord } else { ord };
                let (grp, vs_v, ve_v, ns_v, ne_v) =
                    sift_rs_col_gorder_group_at((*g).src, (*c).src, (*g).leaf, gi, &mut *err)?;
                *vs = vs_v;
                *ve = ve_v;
                *ns = ns_v;
                *ne = ne_v;
                Ok(grp)
            };
            lo = sift_host::sort::try_partition_point_u64_err(
                u64::from(lo) + 1,
                u64::from(hi) + 1,
                |mid| {
                    let grp = group_at_ord(c0, mid as u32, &mut vs, &mut ve, &mut ns, &mut ne)?;
                    let (mut n, mut tmp) = (0u32, 0u32);
                    for i in 0..ncur {
                        n = n.saturating_add(gm_before(
                            &mut *(g),
                            *(*g).cur.add(i),
                            grp,
                            &mut tmp,
                            &mut *err,
                        )?);
                    }
                    Ok(n <= k)
                },
            )? as u32
                - 1;
            if lo == 0 {
                return Ok(0);
            }
            let v = group_at_ord(c0, lo, &mut vs, &mut ve, &mut ns, &mut ne)?;
            for i in 0..ncur {
                let mut t = 0u32;
                let _ = gm_before(&mut *(g), *(*g).cur.add(i), v, &mut t, &mut *err)?;
                *take.add(i) = t;
            }
            let mut total = 0u32;
            for i in 0..ncur {
                let c = *(*g).cur.add(i);
                for n in 0..*take.add(i) {
                    let grp = group_at_ord(c, n, &mut vs, &mut ve, &mut ns, &mut ne)?;
                    let m = (ve - vs) + (ne - ns);
                    if m > pend_max {
                        break;
                    }
                    if m > room {
                        room = m.max(room * 2);
                        let bytes = room as usize * size_of::<u64>();
                        if addr_p.is_null() {
                            check_status(palloc_try(bytes, &mut addr_p, &mut *err))?;
                        } else {
                            let mut np = ptr::null_mut();
                            check_status(repalloc_try(addr_p, bytes, &mut np, &mut *err))?;
                            addr_p = np;
                        }
                    }
                    let (addr, mut stp) = (addr_p as *mut u64, ptr::null_mut());
                    check_status(palloc_try(
                        m.max(1) as usize * size_of::<c_int>(),
                        &mut stp,
                        &mut *err,
                    ))?;
                    let (st_arr, mut stuck) = (stp as *mut c_int, false);
                    let grp_res = (|| -> Result<(), SiftStatus> {
                        for e in 0..m {
                            if stuck {
                                break;
                            }
                            let p = if e < ve - vs {
                                vs + e
                            } else {
                                ns + (e - (ve - vs))
                            };
                            let (_, a) = cur_at_impl(g, c, p, &mut *err)?;
                            *addr.add(e as usize) = a;
                            let mut ex = SIFT_GORD_UNKNOWN;
                            check_status(sift_rs_col_gorder_exact(
                                (*g).src,
                                (*c).src,
                                a,
                                &mut ex,
                                &mut *err,
                            ))?;
                            *st_arr.add(e as usize) = ex;
                            stuck = ex == SIFT_GORD_UNKNOWN
                                || (ex == SIFT_GORD_CHECK && (*g).npend + m > pend_max);
                        }
                        if !stuck {
                            for (e, &ex) in opt_slice(st_arr, m as usize).iter().enumerate() {
                                if ex == SIFT_GORD_EXACT {
                                    total += 1;
                                } else if ex == SIFT_GORD_CHECK {
                                    pend_push(
                                        &mut *(g),
                                        *addr.add(e),
                                        grp,
                                        i as c_int,
                                        true,
                                        &mut *err,
                                    )?;
                                }
                            }
                            (*c).gskip = n + 1;
                        }
                        Ok(())
                    })();
                    let _ = pfree_try(stp, &mut *err);
                    grp_res?;
                    if stuck {
                        break;
                    }
                }
            }
            Ok(total)
        })();
        if !addr_p.is_null() {
            let _ = pfree_try(addr_p, &mut *err);
        }
        let _ = pfree_try(tp, &mut *err);
        body
    }
}
unsafe fn seek_far(g: &mut SiftOrdMergeC, err: &mut SiftErrBuf) -> Result<(), SiftStatus> {
    unsafe {
        for i in 0..g.ncur as usize {
            let c = *g.cur.add(i);
            if !(*c).lazy {
                continue;
            }
            (*c).lazy = false;
            let mut out = 0u32;
            check_status(sift_rs_col_gorder_seek(
                g.src,
                (*c).src,
                g.leaf,
                (*c).vs,
                (*c).ve,
                g.far,
                !g.desc,
                ptr::null_mut(),
                &mut out,
                err,
            ))?;
            if g.desc {
                (*c).vs = out;
            } else {
                (*c).ve = out;
            }
        }
        Ok(())
    }
}
unsafe fn skip_count(
    g: &mut SiftOrdMergeC,
    v: i64,
    k: u32,
    clo: *mut u32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut total = 0u64;
        for i in 0..g.ncur as usize {
            let c = *g.cur.add(i);
            let (mut lo, mut hi, mut ok) = (0u32, 0u32, false);
            check_status(sift_rs_col_gorder_before(
                g.src,
                (*c).src,
                g.leaf,
                (*c).vs,
                (*c).ve,
                v,
                g.desc,
                &mut lo,
                &mut hi,
                (*c).buf.cast(),
                &mut ok,
                err,
            ))?;
            if !ok {
                lo = 0;
                hi = (*c).ve - (*c).vs;
            }
            total += hi as u64;
            if !clo.is_null() {
                *clo.add(i) = lo;
            }
        }
        Ok(total <= k as u64)
    }
}
unsafe fn cur_before_str(
    g: &SiftOrdMergeC,
    c: &OrdMergeCurC,
    s: *const c_char,
    len: u32,
    err: &mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        let rank = sift_rs_col_gorder_strrank(g.src, c.src, g.leaf, s, len, g.desc, err)?;
        let mut pos = 0u32;
        check_status(sift_rs_col_gorder_seek(
            g.src,
            c.src,
            g.leaf,
            c.vs,
            c.ve,
            rank as i64,
            false,
            ptr::null_mut(),
            &mut pos,
            err,
        ))?;
        Ok(if g.desc { c.ve - pos } else { pos - c.vs })
    }
}
unsafe fn cur_nth_str(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    m: u32,
    dst: *mut u8,
    err: &mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        let p = if (*g).desc {
            (*c).ve - 1 - m
        } else {
            (*c).vs + m
        };
        let (key, _) = cur_at_impl(g, c, p, err)?;
        super::ord_merge::copy_gorder_str(g, c, key, dst, err)
    }
}
unsafe fn text_cut(
    g: *mut SiftOrdMergeC,
    s: *const c_char,
    len: u32,
    k: u32,
    clo: *mut u32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut total = 0u64;
        for i in 0..(*g).ncur as usize {
            let v = cur_before_str(&*(g), &*(*(*g).cur.add(i)), s, len, err)?;
            *clo.add(i) = v;
            total += v as u64;
        }
        Ok(total <= k as u64)
    }
}
unsafe fn text_skip(
    g: *mut SiftOrdMergeC,
    k: u32,
    clo: *mut u32,
    rounds: c_int,
    resume: bool,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        const FRAC: [f64; 3] = [0.9, 0.5, 0.2];
        let ncur = (*g).ncur as usize;
        let (mut cand_p, mut tmp_p, mut clen_p) =
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let mut ord_p = ptr::null_mut();
        check_status(palloc_try(ncur * SIFT_CGORD_STR_MAX, &mut cand_p, err))?;
        check_status(palloc_try(ncur * size_of::<u32>(), &mut tmp_p, err))?;
        check_status(palloc_try(ncur * size_of::<u32>(), &mut clen_p, err))?;
        check_status(palloc_try(ncur * size_of::<c_int>(), &mut ord_p, err))?;
        let (cand, tmp, clen) = (cand_p as *mut u8, tmp_p as *mut u32, clen_p as *mut u32);
        let ord = ord_p as *mut c_int;
        let body = (|| -> Result<bool, SiftStatus> {
            if !resume {
                sift_pg_base::zero::zero_slice(clo, ncur);
            }
            let mut total = 0u32;
            for i in 0..ncur {
                total += *clo.add(i);
            }
            let mut f = 0usize;
            for _ in 0..rounds {
                if f >= FRAC.len() || k.saturating_sub(total) <= 32 {
                    break;
                }
                let mut rem = 0u64;
                for i in 0..ncur {
                    let c = *(*g).cur.add(i);
                    rem += ((*c).ve - (*c).vs - *clo.add(i)) as u64;
                }
                let mut nc = 0usize;
                if rem > 0 {
                    for i in 0..ncur {
                        let c = *(*g).cur.add(i);
                        let left = ((*c).ve - (*c).vs - *clo.add(i)) as u64;
                        let q = *clo.add(i) as u64
                            + (FRAC[f] * (k - total) as f64 * (left as f64 / rem as f64)) as u64;
                        if q >= ((*c).ve - (*c).vs) as u64 {
                            continue;
                        }
                        *clen.add(nc) =
                            cur_nth_str(g, c, q as u32, cand.add(nc * SIFT_CGORD_STR_MAX), err)?;
                        *ord.add(nc) = nc as c_int;
                        nc += 1;
                    }
                }
                for i in 1..nc {
                    let mut j = i;
                    while j > 0 {
                        let x = *ord.add(j - 1) as usize;
                        let y = *ord.add(j) as usize;
                        let cmp = crate::table::col::gorder::meta::sift_cgord_str_order(
                            cand.add(x * SIFT_CGORD_STR_MAX) as *const c_char,
                            *clen.add(x),
                            cand.add(y * SIFT_CGORD_STR_MAX) as *const c_char,
                            *clen.add(y),
                            (*g).collid,
                        );
                        if if (*g).desc { cmp <= 0 } else { cmp >= 0 } {
                            break;
                        }
                        *ord.add(j - 1) = y as c_int;
                        *ord.add(j) = x as c_int;
                        j -= 1;
                    }
                }
                let mut moved = false;
                for i in 0..nc {
                    if moved {
                        break;
                    }
                    let oi = *ord.add(i) as usize;
                    if text_cut(
                        g,
                        cand.add(oi * SIFT_CGORD_STR_MAX) as *const c_char,
                        *clen.add(oi),
                        k,
                        tmp,
                        err,
                    )? {
                        let mut t2 = 0u32;
                        for j in 0..ncur {
                            t2 += *tmp.add(j);
                        }
                        if t2 > total {
                            sift_pg_base::guard::copy_opt(tmp, clo, ncur);
                            total = t2;
                            moved = true;
                        }
                    }
                }
                if !moved {
                    f += 1;
                }
            }
            Ok(total > 0)
        })();
        let _ = pfree_try(cand_p, err);
        let _ = pfree_try(tmp_p, err);
        let _ = pfree_try(clen_p, err);
        let _ = pfree_try(ord_p, err);
        body
    }
}
unsafe fn num_skip(
    g: *mut SiftOrdMergeC,
    k: u32,
    clo: *mut u32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if !skip_count(
            &mut *(g),
            if (*g).desc { i64::MAX } else { i64::MIN },
            k,
            ptr::null_mut(),
            err,
        )? {
            return Ok(false);
        }
        let lo = if (*g).desc {
            sift_host::sort::try_partition_point_u64_err(0, u64::MAX, |mid| {
                let v = mid.wrapping_add(i64::MIN as u64) as i64;
                Ok(!skip_count(&mut *(g), v, k, ptr::null_mut(), err)?)
            })?
        } else if skip_count(&mut *(g), i64::MAX, k, ptr::null_mut(), err)? {
            u64::MAX
        } else {
            sift_host::sort::try_partition_point_u64_err(1, u64::MAX, |mid| {
                let v = mid.wrapping_add(i64::MIN as u64) as i64;
                skip_count(&mut *(g), v, k, ptr::null_mut(), err)
            })? - 1
        };
        let _ = skip_count(
            &mut *(g),
            lo.wrapping_add(i64::MIN as u64) as i64,
            k,
            clo,
            err,
        )?;
        Ok(true)
    }
}
pub unsafe fn sift_rs_ordm_skip(
    g: *mut SiftOrdMergeC,
    k: u32,
    out: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<u32, SiftStatus> {
            if noskip_enabled()
                || (*g).started
                || (*g).ends
                || !(*g).in_arr.is_null()
                || k == 0
                || (*g).ncur == 0
                || ((*g).collid != 0 && k < GORD_TEXT_SKIP_MIN)
            {
                return Ok(0);
            }
            if (*g).gm {
                return if (*g).collid == 0 && (*g).ncur > 0 {
                    ordm_group_skip(g, k, err)
                } else {
                    Ok(0)
                };
            }
            let ncur = (*g).ncur as usize;
            for i in 0..ncur {
                let c = *(*g).cur.add(i);
                if (*c).sk != 0 || ((*g).nulls_first && (*c).ne > (*c).ns && !(*g).bounded) {
                    return Ok(0);
                }
            }
            seek_far(&mut *(g), err)?;
            let (mut clo_p, mut done_p) = (ptr::null_mut(), ptr::null_mut());
            check_status(palloc_try(ncur * size_of::<u32>(), &mut clo_p, err))?;
            check_status(palloc0_try(ncur * size_of::<u32>(), &mut done_p, err))?;
            let (clo, done) = (clo_p as *mut u32, done_p as *mut u32);
            let pend_max = sift_host_limit_get(c"skip_pending".as_ptr(), GORD_PEND_MAX) as u32;
            let body = (|| -> Result<u32, SiftStatus> {
                let (mut total, mut stuck) = (0u32, false);
                let passes = if (*g).collid != 0 {
                    GORD_SKIP_PASSES
                } else {
                    1
                };
                for pass in 0..passes {
                    if stuck {
                        break;
                    }
                    let left = k as i64 - total as i64 - (*g).npend as i64;
                    if pass > 0 && left < GORD_SKIP_LEFT {
                        break;
                    }
                    let mut taken = 0u32;
                    for i in 0..ncur {
                        taken += *done.add(i);
                    }
                    sift_pg_base::guard::copy_opt(done, clo, ncur);
                    let ok = if (*g).collid != 0 {
                        text_skip(
                            g,
                            taken + left as u32,
                            clo,
                            if pass == 0 { 8 } else { 1 },
                            pass > 0,
                            err,
                        )?
                    } else {
                        num_skip(g, taken + left as u32, clo, err)?
                    };
                    if !ok {
                        break;
                    }
                    for i in 0..ncur {
                        if *clo.add(i) < *done.add(i) {
                            stuck = true;
                        }
                    }
                    if stuck {
                        break;
                    }
                    for i in 0..ncur {
                        let c = *(*g).cur.add(i);
                        let mut n = *done.add(i);
                        let target = *clo.add(i);
                        for step in n..target {
                            let p = if (*g).desc {
                                (*c).ve - 1 - step
                            } else {
                                (*c).vs + step
                            };
                            if !cur_addr_ok(&*(*c).buf.cast::<SiftCGOrdBufC>(), p) {
                                check_status(sift_rs_col_gorder_head(
                                    (*g).src,
                                    (*c).src,
                                    (*g).leaf,
                                    p,
                                    u32::MAX,
                                    (*c).buf.cast(),
                                    err,
                                ))?;
                            }
                            let gb = &*(*c).buf.cast::<SiftCGOrdBufC>();
                            let idx = (p - gb.at) as usize;
                            let a = gb.addr[idx];
                            let mut ex = SIFT_GORD_UNKNOWN;
                            check_status(sift_rs_col_gorder_exact(
                                (*g).src,
                                (*c).src,
                                a,
                                &mut ex,
                                err,
                            ))?;
                            if ex == SIFT_GORD_EXACT {
                                total += 1;
                            } else if ex == SIFT_GORD_UNKNOWN
                                || (ex == SIFT_GORD_CHECK && (*g).npend >= pend_max)
                            {
                                break;
                            } else if ex == SIFT_GORD_CHECK {
                                let kv = if gb.compact { 0 } else { gb.key[idx] };
                                pend_push(&mut *(g), a, kv, i as c_int, !gb.compact, err)?;
                            }
                            n = step + 1;
                        }
                        stuck |= n < target;
                        *done.add(i) = n;
                    }
                }
                for i in 0..ncur {
                    let c = *(*g).cur.add(i);
                    let d = *done.add(i);
                    if (*g).desc {
                        (*c).ve -= d;
                    } else {
                        (*c).vs += d;
                    }
                    (*c).sk = d;
                    gdead_stat_add(d as u64);
                }
                Ok(total)
            })();
            let _ = pfree_try(clo_p, err);
            let _ = pfree_try(done_p, err);
            body
        })();
        match res {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub unsafe fn sift_rs_ordm_pend_str(
    g: *mut SiftOrdMergeC,
    p: *const SiftOrdPendC,
    len: &mut u32,
    out: &mut *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let src_i = (*(*(*g).cur.add((*p).cur as usize))).src;
        match sift_rs_col_gorder_str((*g).src, src_i, (*g).leaf, (*p).key, err) {
            Ok((l, s)) => {
                *len = l;
                *out = s;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub fn sift_ordm_pending(g: &SiftOrdMergeC, n: &mut u32) -> *const SiftOrdPendC {
    *n = g.npend;
    g.pend
}
pub unsafe fn sift_ordm_pending_done(g: *mut SiftOrdMergeC) {
    unsafe {
        if !(*g).pend.is_null() {
            crate::common::pg_free((*g).pend as *mut u8);
        }
        (*g).pend = ptr::null_mut();
        (*g).npend = 0;
        (*g).cpend = 0;
    }
}
