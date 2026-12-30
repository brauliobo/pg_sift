use crate::amscan::ord_merge::{cur_addr_ok, cur_at_impl};
use crate::amscan::{
    OrdMergeCurC, SIFT_CGORD_STR_MAX, SIFT_GORD_CHECK, SIFT_GORD_EXACT, SIFT_GORD_UNKNOWN,
    SiftOrdMergeC, SiftOrdPendC, gdead_stat_add, noskip_enabled,
};
use crate::c::sift_host_limit_get;
use crate::common::{palloc_typed, palloc0_typed, pg_alloc_aligned, pg_free, pg_realloc};
use crate::scan::gorder::{
    sift_rs_col_gorder_before, sift_rs_col_gorder_exact, sift_rs_col_gorder_group_at,
    sift_rs_col_gorder_head, sift_rs_col_gorder_seek, sift_rs_col_gorder_str,
    sift_rs_col_gorder_strrank,
};
use crate::scan::status_out;
use crate::seg::SiftCGOrdBufC;
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
const GORD_PEND_MAX: i64 = 1 << 20;
const GORD_SKIP_LEFT: i64 = 32;
const GORD_SKIP_PASSES: c_int = 3;
const GORD_TEXT_SKIP_MIN: u32 = 2048;
unsafe fn ordm_group_load(g: &mut SiftOrdMergeC, c: *mut OrdMergeCurC) -> Result<bool, SiftError> {
    unsafe {
        while (*c).gnext < (*c).ngrp {
            let gi = if g.desc {
                (*c).ngrp - 1 - (*c).gnext
            } else {
                (*c).gnext
            };
            let (gval, vs, ve, ns, ne) = sift_rs_col_gorder_group_at(g.src, (*c).src, g.leaf, gi)?;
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
) -> Result<(), SiftError> {
    unsafe {
        loop {
            if (*c).pos < (*c).end {
                let p = (*c).pos;
                (*c).pos += 1;
                let (_, a) = cur_at_impl(g, c, p)?;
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
            if !ordm_group_load(&mut *g, c)? {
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
) -> Result<u32, SiftError> {
    unsafe {
        let idx = sift_host::sort::try_partition_point_usize_err::<SiftError>(
            0,
            (*c).ngrp as usize,
            |mid| {
                let (grp, ..) = sift_rs_col_gorder_group_at(g.src, (*c).src, g.leaf, mid as u32)?;
                Ok(if g.desc { grp <= v } else { grp < v })
            },
        )? as u32;
        let prefix = if idx >= (*c).ngrp {
            (*c).entries
        } else {
            let (_, vs, _, ns, _) = sift_rs_col_gorder_group_at(g.src, (*c).src, g.leaf, idx)?;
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
) -> Result<(), SiftError> {
    unsafe {
        if g.npend == g.cpend {
            g.cpend = (g.cpend * 2).max(1024);
            let bytes = g.cpend as usize * size_of::<SiftOrdPendC>();
            let np = if g.pend.is_null() {
                pg_alloc_aligned(g.cxt, bytes, 8, false)?
            } else {
                pg_realloc(g.pend.cast(), bytes)?
            };
            g.pend = np.cast::<SiftOrdPendC>();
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
unsafe fn ordm_group_skip(g: *mut SiftOrdMergeC, k: u32) -> Result<u32, SiftError> {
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
        let take = palloc_typed::<u32>(ncur)?;
        let mut addr: *mut u64 = ptr::null_mut();
        let mut room = 0u32;
        let body = (|| -> Result<u32, SiftError> {
            let c0 = *(*g).cur;
            let (mut lo, hi) = (0u32, (*c0).ngrp - 1);
            let (mut vs, mut ve, mut ns, mut ne) = (0u32, 0u32, 0u32, 0u32);
            let group_at_ord = |c: *mut OrdMergeCurC,
                                ord: u32,
                                vs: &mut u32,
                                ve: &mut u32,
                                ns: &mut u32,
                                ne: &mut u32|
             -> Result<i64, SiftError> {
                let gi = if (*g).desc { (*c).ngrp - 1 - ord } else { ord };
                let (grp, vs_v, ve_v, ns_v, ne_v) =
                    sift_rs_col_gorder_group_at((*g).src, (*c).src, (*g).leaf, gi)?;
                *vs = vs_v;
                *ve = ve_v;
                *ns = ns_v;
                *ne = ne_v;
                Ok(grp)
            };
            lo = sift_host::sort::try_partition_point_u64_err::<SiftError>(
                u64::from(lo) + 1,
                u64::from(hi) + 1,
                |mid| {
                    let grp = group_at_ord(c0, mid as u32, &mut vs, &mut ve, &mut ns, &mut ne)?;
                    let (mut n, mut tmp) = (0u32, 0u32);
                    for i in 0..ncur {
                        n = n.saturating_add(gm_before(&mut *g, *(*g).cur.add(i), grp, &mut tmp)?);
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
                let _ = gm_before(&mut *g, *(*g).cur.add(i), v, &mut t)?;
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
                        addr = if addr.is_null() {
                            pg_alloc_aligned(ptr::null_mut(), bytes, 8, false)?
                        } else {
                            pg_realloc(addr.cast(), bytes)?
                        }
                        .cast::<u64>();
                    }
                    let st_arr = palloc_typed::<c_int>(m.max(1) as usize)?;
                    let mut stuck = false;
                    let grp_res = (|| -> Result<(), SiftError> {
                        for e in 0..m {
                            if stuck {
                                break;
                            }
                            let p = if e < ve - vs {
                                vs + e
                            } else {
                                ns + (e - (ve - vs))
                            };
                            let (_, a) = cur_at_impl(g, c, p)?;
                            *addr.add(e as usize) = a;
                            let mut ex = SIFT_GORD_UNKNOWN;
                            host_result!(sift_rs_col_gorder_exact((*g).src, (*c).src, a, &mut ex))?;
                            *st_arr.add(e as usize) = ex;
                            stuck = ex == SIFT_GORD_UNKNOWN
                                || (ex == SIFT_GORD_CHECK && (*g).npend + m > pend_max);
                        }
                        if !stuck {
                            for (e, &ex) in opt_slice(st_arr, m as usize).iter().enumerate() {
                                if ex == SIFT_GORD_EXACT {
                                    total += 1;
                                } else if ex == SIFT_GORD_CHECK {
                                    pend_push(&mut *g, *addr.add(e), grp, i as c_int, true)?;
                                }
                            }
                            (*c).gskip = n + 1;
                        }
                        Ok(())
                    })();
                    pg_free(st_arr);
                    grp_res?;
                    if stuck {
                        break;
                    }
                }
            }
            Ok(total)
        })();
        pg_free(addr);
        pg_free(take);
        body
    }
}
unsafe fn seek_far(g: &mut SiftOrdMergeC) -> Result<(), SiftError> {
    unsafe {
        for i in 0..g.ncur as usize {
            let c = *g.cur.add(i);
            if !(*c).lazy {
                continue;
            }
            (*c).lazy = false;
            let mut out = 0u32;
            host_result!(sift_rs_col_gorder_seek(
                g.src,
                (*c).src,
                g.leaf,
                (*c).vs,
                (*c).ve,
                g.far,
                !g.desc,
                ptr::null_mut(),
                &mut out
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
) -> Result<bool, SiftError> {
    unsafe {
        let mut total = 0u64;
        for i in 0..g.ncur as usize {
            let c = *g.cur.add(i);
            let (mut lo, mut hi, mut ok) = (0u32, 0u32, false);
            host_result!(sift_rs_col_gorder_before(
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
                &mut ok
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
) -> Result<u32, SiftError> {
    unsafe {
        let rank = sift_rs_col_gorder_strrank(g.src, c.src, g.leaf, s, len, g.desc)?;
        let mut pos = 0u32;
        host_result!(sift_rs_col_gorder_seek(
            g.src,
            c.src,
            g.leaf,
            c.vs,
            c.ve,
            rank as i64,
            false,
            ptr::null_mut(),
            &mut pos
        ))?;
        Ok(if g.desc { c.ve - pos } else { pos - c.vs })
    }
}
unsafe fn cur_nth_str(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    m: u32,
    dst: *mut u8,
) -> Result<u32, SiftError> {
    unsafe {
        let p = if (*g).desc {
            (*c).ve - 1 - m
        } else {
            (*c).vs + m
        };
        let (key, _) = cur_at_impl(g, c, p)?;
        super::ord_merge::copy_gorder_str(g, c, key, dst)
    }
}
unsafe fn text_cut(
    g: *mut SiftOrdMergeC,
    s: *const c_char,
    len: u32,
    k: u32,
    clo: *mut u32,
) -> Result<bool, SiftError> {
    unsafe {
        let mut total = 0u64;
        for i in 0..(*g).ncur as usize {
            let v = cur_before_str(&*g, &*(*(*g).cur.add(i)), s, len)?;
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
) -> Result<bool, SiftError> {
    unsafe {
        const FRAC: [f64; 3] = [0.9, 0.5, 0.2];
        let ncur = (*g).ncur as usize;
        let (mut cand, mut tmp, mut clen, mut ord) = (
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let body = (|| -> Result<bool, SiftError> {
            cand = palloc_typed::<u8>(ncur * SIFT_CGORD_STR_MAX)?;
            tmp = palloc_typed::<u32>(ncur)?;
            clen = palloc_typed::<u32>(ncur)?;
            ord = palloc_typed::<c_int>(ncur)?;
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
                            cur_nth_str(g, c, q as u32, cand.add(nc * SIFT_CGORD_STR_MAX))?;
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
        pg_free(cand);
        pg_free(tmp);
        pg_free(clen);
        pg_free(ord);
        body
    }
}
unsafe fn num_skip(g: *mut SiftOrdMergeC, k: u32, clo: *mut u32) -> Result<bool, SiftError> {
    unsafe {
        if !skip_count(
            &mut *g,
            if (*g).desc { i64::MAX } else { i64::MIN },
            k,
            ptr::null_mut(),
        )? {
            return Ok(false);
        }
        let lo = if (*g).desc {
            sift_host::sort::try_partition_point_u64_err::<SiftError>(0, u64::MAX, |mid| {
                let v = mid.wrapping_add(i64::MIN as u64) as i64;
                Ok(!skip_count(&mut *g, v, k, ptr::null_mut())?)
            })?
        } else if skip_count(&mut *g, i64::MAX, k, ptr::null_mut())? {
            u64::MAX
        } else {
            sift_host::sort::try_partition_point_u64_err::<SiftError>(1, u64::MAX, |mid| {
                let v = mid.wrapping_add(i64::MIN as u64) as i64;
                skip_count(&mut *g, v, k, ptr::null_mut())
            })? - 1
        };
        let _ = skip_count(&mut *g, lo.wrapping_add(i64::MIN as u64) as i64, k, clo)?;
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
        status_out(
            (|| -> Result<u32, SiftError> {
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
                        ordm_group_skip(g, k)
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
                seek_far(&mut *g)?;
                let clo = palloc_typed::<u32>(ncur)?;
                let done = match palloc0_typed::<u32>(ncur) {
                    Ok(p) => p,
                    Err(e) => {
                        pg_free(clo);
                        return Err(e);
                    }
                };
                let pend_max = sift_host_limit_get(c"skip_pending".as_ptr(), GORD_PEND_MAX) as u32;
                let body = (|| -> Result<u32, SiftError> {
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
                            )?
                        } else {
                            num_skip(g, taken + left as u32, clo)?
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
                                    host_result!(sift_rs_col_gorder_head(
                                        (*g).src,
                                        (*c).src,
                                        (*g).leaf,
                                        p,
                                        u32::MAX,
                                        (*c).buf.cast()
                                    ))?;
                                }
                                let gb = &*(*c).buf.cast::<SiftCGOrdBufC>();
                                let idx = (p - gb.at) as usize;
                                let a = gb.addr[idx];
                                let mut ex = SIFT_GORD_UNKNOWN;
                                host_result!(sift_rs_col_gorder_exact(
                                    (*g).src,
                                    (*c).src,
                                    a,
                                    &mut ex
                                ))?;
                                if ex == SIFT_GORD_EXACT {
                                    total += 1;
                                } else if ex == SIFT_GORD_UNKNOWN
                                    || (ex == SIFT_GORD_CHECK && (*g).npend >= pend_max)
                                {
                                    break;
                                } else if ex == SIFT_GORD_CHECK {
                                    let kv = if gb.compact { 0 } else { gb.key[idx] };
                                    pend_push(&mut *g, a, kv, i as c_int, !gb.compact)?;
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
                pg_free(clo);
                pg_free(done);
                body
            })(),
            out,
            err,
        )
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
        match sift_rs_col_gorder_str((*g).src, src_i, (*g).leaf, (*p).key) {
            Ok((l, s)) => {
                *len = l;
                *out = s;
                SiftStatus::Ok
            }
            Err(e) => crate::guard::write_error(err, &e),
        }
    }
}
pub fn sift_ordm_pending(g: &SiftOrdMergeC, n: &mut u32) -> *const SiftOrdPendC {
    *n = g.npend;
    g.pend
}
pub unsafe fn sift_ordm_pending_done(g: *mut SiftOrdMergeC) {
    unsafe {
        pg_free((*g).pend);
        (*g).pend = ptr::null_mut();
        (*g).npend = 0;
        (*g).cpend = 0;
    }
}
