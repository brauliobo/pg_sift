//! `src/col/f1/amscan/ord_merge_cut.c` and `ord_merge_group.c` live Rust implementation.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_limit_get;
use crate::r3_f1_ws_ffi::amscan::ord_merge::{cur_addr_ok, cur_at_impl, gbuf_read};
use crate::r3_f1_ws_ffi::amscan::{
    GBUF_OFF_ADDR, GBUF_OFF_AT, GBUF_OFF_COMPACT, GBUF_OFF_KEY, OrdMergeCurC, SIFT_CGORD_STR_MAX,
    SIFT_GORD_CHECK, SIFT_GORD_EXACT, SIFT_GORD_UNKNOWN, SiftOrdMergeC, SiftOrdPendC,
    r3_d_cgord_str_order_try, r3_d_gdead_stat_add, r3_d_noskip_enabled,
};
use crate::r3_f1_ws_ffi::scan::gorder::{
    sift_rs_col_gorder_before, sift_rs_col_gorder_exact, sift_rs_col_gorder_group_at,
    sift_rs_col_gorder_head, sift_rs_col_gorder_seek, sift_rs_col_gorder_str,
    sift_rs_col_gorder_strrank,
};
use crate::r3_f1_ws_ffi::scan::{
    alloc_in_try, check_status, palloc_try, palloc0_try, pfree_try, repalloc_try,
};

const GORD_SKIP_LEFT: i64 = 32;
const GORD_SKIP_PASSES: c_int = 3;
const GORD_TEXT_SKIP_MIN: u32 = 2048;

unsafe fn ordm_group_load(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `g` and `c` are valid.
    unsafe {
        while (*c).gnext < (*c).ngrp {
            let gi = if (*g).desc {
                (*c).ngrp - 1 - (*c).gnext
            } else {
                (*c).gnext
            };
            let mut vs = 0u32;
            let mut ve = 0u32;
            check_status(sift_rs_col_gorder_group_at(
                (*g).src,
                (*c).src,
                (*g).leaf,
                gi,
                &mut (*c).gval,
                &mut vs,
                &mut ve,
                &mut (*c).ns,
                &mut (*c).ne,
                err,
            ))?;
            (*c).gnext += 1;
            (*c).pos = vs;
            (*c).end = ve;
            (*c).gnull = false;
            if ve > vs || (*c).ne > (*c).ns {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub(crate) unsafe fn ordm_group_next_impl(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `g` and `c` are valid.
    unsafe {
        loop {
            if (*c).pos < (*c).end {
                let p = (*c).pos;
                (*c).pos += 1;
                let mut k = 0i64;
                let mut a = 0u64;
                cur_at_impl(g, c, p, &mut k, &mut a, err)?;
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
            if !ordm_group_load(g, c, err)? {
                (*c).have = false;
                (*c).region = 2;
                return Ok(());
            }
        }
    }
}

unsafe fn gm_before(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    v: i64,
    groups: &mut u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: `g` and `c` are valid.
    unsafe {
        let mut lo = 0u32;
        let mut hi = (*c).ngrp;
        let mut vs = 0u32;
        let mut ve = 0u32;
        let mut ns = 0u32;
        let mut ne = 0u32;
        let mut grp = 0i64;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            check_status(sift_rs_col_gorder_group_at(
                (*g).src,
                (*c).src,
                (*g).leaf,
                mid,
                &mut grp,
                &mut vs,
                &mut ve,
                &mut ns,
                &mut ne,
                err,
            ))?;
            if if (*g).desc { grp <= v } else { grp < v } {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let idx = lo;
        let prefix = if idx >= (*c).ngrp {
            (*c).entries
        } else {
            check_status(sift_rs_col_gorder_group_at(
                (*g).src,
                (*c).src,
                (*g).leaf,
                idx,
                &mut grp,
                &mut vs,
                &mut ve,
                &mut ns,
                &mut ne,
                err,
            ))?;
            vs + (ns - (*c).values)
        };
        *groups = if (*g).desc { (*c).ngrp - idx } else { idx };
        Ok(if (*g).desc {
            (*c).entries - prefix
        } else {
            prefix
        })
    }
}

unsafe fn pend_push(
    g: *mut SiftOrdMergeC,
    tid: u64,
    key: i64,
    cur: c_int,
    check: bool,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `g` is valid.
    unsafe {
        if (*g).npend == (*g).cpend {
            (*g).cpend = ((*g).cpend * 2).max(1024);
            let bytes = (*g).cpend as usize * size_of::<SiftOrdPendC>();
            let mut np = ptr::null_mut();
            if (*g).pend.is_null() {
                check_status(alloc_in_try((*g).cxt, bytes, &mut np, err))?;
            } else {
                check_status(repalloc_try((*g).pend as *mut c_void, bytes, &mut np, err))?;
            }
            (*g).pend = np as *mut SiftOrdPendC;
        }
        *(*g).pend.add((*g).npend as usize) = SiftOrdPendC {
            tid,
            key,
            check,
            cur,
        };
        (*g).npend += 1;
        Ok(())
    }
}

unsafe fn ordm_group_skip(
    g: *mut SiftOrdMergeC,
    k: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: `g` is valid.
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
        let pend_max = sift_host_limit_get(c"skip_pending".as_ptr(), 1 << 20) as u32;
        let mut tp = ptr::null_mut();
        check_status(palloc_try(ncur * size_of::<u32>(), &mut tp, err))?;
        let take = tp as *mut u32;
        let mut addr_p: *mut c_void = ptr::null_mut();
        let mut room = 0u32;
        let body = (|| -> Result<u32, SiftStatus> {
            let c0 = *(*g).cur;
            let mut lo = 0u32;
            let mut hi = (*c0).ngrp - 1;
            let (mut vs, mut ve, mut ns, mut ne) = (0u32, 0u32, 0u32, 0u32);
            let group_at_ord = |c: *mut OrdMergeCurC,
                                ord: u32,
                                vs: &mut u32,
                                ve: &mut u32,
                                ns: &mut u32,
                                ne: &mut u32|
             -> Result<i64, SiftStatus> {
                let gi = if (*g).desc { (*c).ngrp - 1 - ord } else { ord };
                let mut grp = 0i64;
                check_status(sift_rs_col_gorder_group_at(
                    (*g).src,
                    (*c).src,
                    (*g).leaf,
                    gi,
                    &mut grp,
                    vs,
                    ve,
                    ns,
                    ne,
                    err,
                ))?;
                Ok(grp)
            };
            while lo < hi {
                let mid = lo + (hi - lo).div_ceil(2);
                let grp = group_at_ord(c0, mid, &mut vs, &mut ve, &mut ns, &mut ne)?;
                let mut n = 0u32;
                let mut tmp = 0u32;
                for i in 0..ncur {
                    n = n.saturating_add(gm_before(g, *(*g).cur.add(i), grp, &mut tmp, err)?);
                }
                if n <= k {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            if lo == 0 {
                return Ok(0);
            }
            let v = group_at_ord(c0, lo, &mut vs, &mut ve, &mut ns, &mut ne)?;
            for i in 0..ncur {
                let mut t = 0u32;
                let _ = gm_before(g, *(*g).cur.add(i), v, &mut t, err)?;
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
                            check_status(palloc_try(bytes, &mut addr_p, err))?;
                        } else {
                            let mut np = ptr::null_mut();
                            check_status(repalloc_try(addr_p, bytes, &mut np, err))?;
                            addr_p = np;
                        }
                    }
                    let addr = addr_p as *mut u64;
                    let mut stp = ptr::null_mut();
                    check_status(palloc_try(
                        m.max(1) as usize * size_of::<c_int>(),
                        &mut stp,
                        err,
                    ))?;
                    let st_arr = stp as *mut c_int;
                    let mut stuck = false;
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
                            let mut key = 0i64;
                            let mut a = 0u64;
                            cur_at_impl(g, c, p, &mut key, &mut a, err)?;
                            *addr.add(e as usize) = a;
                            let mut ex = SIFT_GORD_UNKNOWN;
                            check_status(sift_rs_col_gorder_exact(
                                (*g).src,
                                (*c).src,
                                a,
                                &mut ex,
                                err,
                            ))?;
                            *st_arr.add(e as usize) = ex;
                            stuck = ex == SIFT_GORD_UNKNOWN
                                || (ex == SIFT_GORD_CHECK && (*g).npend + m > pend_max);
                        }
                        if !stuck {
                            for e in 0..m as usize {
                                let ex = *st_arr.add(e);
                                if ex == SIFT_GORD_EXACT {
                                    total += 1;
                                } else if ex == SIFT_GORD_CHECK {
                                    pend_push(g, *addr.add(e), grp, i as c_int, true, err)?;
                                }
                            }
                            (*c).gskip = n + 1;
                        }
                        Ok(())
                    })();
                    let _ = pfree_try(stp, err);
                    grp_res?;
                    if stuck {
                        break;
                    }
                }
            }
            Ok(total)
        })();
        if !addr_p.is_null() {
            let _ = pfree_try(addr_p, err);
        }
        let _ = pfree_try(tp, err);
        body
    }
}

unsafe fn seek_far(g: *mut SiftOrdMergeC, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    // SAFETY: `g` is valid.
    unsafe {
        for i in 0..(*g).ncur as usize {
            let c = *(*g).cur.add(i);
            if !(*c).lazy {
                continue;
            }
            (*c).lazy = false;
            let mut out = 0u32;
            check_status(sift_rs_col_gorder_seek(
                (*g).src,
                (*c).src,
                (*g).leaf,
                (*c).vs,
                (*c).ve,
                (*g).far,
                !(*g).desc,
                ptr::null_mut(),
                &mut out,
                err,
            ))?;
            if (*g).desc {
                (*c).vs = out;
            } else {
                (*c).ve = out;
            }
        }
        Ok(())
    }
}

unsafe fn skip_count(
    g: *mut SiftOrdMergeC,
    v: i64,
    k: u32,
    clo: *mut u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `g` is valid.
    unsafe {
        let mut total = 0u64;
        for i in 0..(*g).ncur as usize {
            let c = *(*g).cur.add(i);
            let mut lo = 0u32;
            let mut hi = 0u32;
            let mut ok = false;
            check_status(sift_rs_col_gorder_before(
                (*g).src,
                (*c).src,
                (*g).leaf,
                (*c).vs,
                (*c).ve,
                v,
                (*g).desc,
                &mut lo,
                &mut hi,
                (*c).buf,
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
    g: *const SiftOrdMergeC,
    c: *const OrdMergeCurC,
    s: *const c_char,
    len: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: `g` and `c` are valid.
    unsafe {
        let mut rank = 0u32;
        check_status(sift_rs_col_gorder_strrank(
            (*g).src,
            (*c).src,
            (*g).leaf,
            s,
            len,
            (*g).desc,
            &mut rank,
            err,
        ))?;
        let mut pos = 0u32;
        check_status(sift_rs_col_gorder_seek(
            (*g).src,
            (*c).src,
            (*g).leaf,
            (*c).vs,
            (*c).ve,
            rank as i64,
            false,
            ptr::null_mut(),
            &mut pos,
            err,
        ))?;
        Ok(if (*g).desc {
            (*c).ve - pos
        } else {
            pos - (*c).vs
        })
    }
}

unsafe fn cur_nth_str(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    m: u32,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: `g`, `c`, `dst` are valid.
    unsafe {
        let mut key = 0i64;
        let mut addr = 0u64;
        let p = if (*g).desc {
            (*c).ve - 1 - m
        } else {
            (*c).vs + m
        };
        cur_at_impl(g, c, p, &mut key, &mut addr, err)?;
        super::ord_merge::copy_gorder_str(g, c, key, dst, err)
    }
}

unsafe fn text_cut(
    g: *mut SiftOrdMergeC,
    s: *const c_char,
    len: u32,
    k: u32,
    clo: *mut u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `g` and `clo` are valid.
    unsafe {
        let mut total = 0u64;
        for i in 0..(*g).ncur as usize {
            let v = cur_before_str(g, *(*g).cur.add(i), s, len, err)?;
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
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `g` and `clo` are valid.
    unsafe {
        const FRAC: [f64; 3] = [0.9, 0.5, 0.2];
        let ncur = (*g).ncur as usize;
        let mut cand_p = ptr::null_mut();
        let mut tmp_p = ptr::null_mut();
        let mut clen_p = ptr::null_mut();
        let mut ord_p = ptr::null_mut();
        check_status(palloc_try(ncur * SIFT_CGORD_STR_MAX, &mut cand_p, err))?;
        check_status(palloc_try(ncur * size_of::<u32>(), &mut tmp_p, err))?;
        check_status(palloc_try(ncur * size_of::<u32>(), &mut clen_p, err))?;
        check_status(palloc_try(ncur * size_of::<c_int>(), &mut ord_p, err))?;
        let cand = cand_p as *mut u8;
        let tmp = tmp_p as *mut u32;
        let clen = clen_p as *mut u32;
        let ord = ord_p as *mut c_int;
        let body = (|| -> Result<bool, SiftStatus> {
            if !resume {
                ptr::write_bytes(clo, 0, ncur);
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
                        let mut cmp = 0;
                        check_status(r3_d_cgord_str_order_try(
                            cand.add(x * SIFT_CGORD_STR_MAX) as *const c_char,
                            *clen.add(x),
                            cand.add(y * SIFT_CGORD_STR_MAX) as *const c_char,
                            *clen.add(y),
                            (*g).collid,
                            &mut cmp,
                            err,
                        ))?;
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
                            ptr::copy_nonoverlapping(tmp, clo, ncur);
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
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `g` and `clo` are valid.
    unsafe {
        if !skip_count(
            g,
            if (*g).desc { i64::MAX } else { i64::MIN },
            k,
            ptr::null_mut(),
            err,
        )? {
            return Ok(false);
        }
        let mut lo = 0u64;
        let mut hi = u64::MAX;
        while lo < hi {
            let mid = lo + (hi - lo) / 2 + if (*g).desc { 0 } else { (hi - lo) & 1 };
            let v = mid.wrapping_add(i64::MIN as u64) as i64;
            if skip_count(g, v, k, ptr::null_mut(), err)? {
                if (*g).desc {
                    hi = mid;
                } else {
                    lo = mid;
                }
            } else if (*g).desc {
                lo = mid + 1;
            } else {
                hi = mid - 1;
            }
        }
        let _ = skip_count(g, lo.wrapping_add(i64::MIN as u64) as i64, k, clo, err)?;
        Ok(true)
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ordm_skip(
    g: *mut SiftOrdMergeC,
    k: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let res = (|| -> Result<u32, SiftStatus> {
            if r3_d_noskip_enabled()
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
            seek_far(g, err)?;
            let mut clo_p = ptr::null_mut();
            let mut done_p = ptr::null_mut();
            check_status(palloc_try(ncur * size_of::<u32>(), &mut clo_p, err))?;
            check_status(palloc0_try(ncur * size_of::<u32>(), &mut done_p, err))?;
            let clo = clo_p as *mut u32;
            let done = done_p as *mut u32;
            let pend_max = sift_host_limit_get(c"skip_pending".as_ptr(), 1 << 20) as u32;
            let body = (|| -> Result<u32, SiftStatus> {
                let mut total = 0u32;
                let mut stuck = false;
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
                    ptr::copy_nonoverlapping(done, clo, ncur);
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
                        while n < target {
                            let p = if (*g).desc {
                                (*c).ve - 1 - n
                            } else {
                                (*c).vs + n
                            };
                            if !cur_addr_ok((*c).buf, p) {
                                check_status(sift_rs_col_gorder_head(
                                    (*g).src,
                                    (*c).src,
                                    (*g).leaf,
                                    p,
                                    u32::MAX,
                                    (*c).buf,
                                    err,
                                ))?;
                            }
                            let at: u32 = gbuf_read((*c).buf, GBUF_OFF_AT);
                            let idx = (p - at) as usize;
                            let a = *(((*c).buf as *const u8).add(GBUF_OFF_ADDR) as *const u64)
                                .add(idx);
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
                                let compact: bool = gbuf_read((*c).buf, GBUF_OFF_COMPACT);
                                let kv = if compact {
                                    0
                                } else {
                                    *(((*c).buf as *const u8).add(GBUF_OFF_KEY) as *const i64)
                                        .add(idx)
                                };
                                pend_push(g, a, kv, i as c_int, !compact, err)?;
                            }
                            n += 1;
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
                    r3_d_gdead_stat_add(d as u64);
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

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ordm_pend_str(
    g: *mut SiftOrdMergeC,
    p: *const SiftOrdPendC,
    len: *mut u32,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let src_i = (*(*(*g).cur.add((*p).cur as usize))).src;
        sift_rs_col_gorder_str((*g).src, src_i, (*g).leaf, (*p).key, len, out, err)
    }
}

/// # Safety
/// `g` and `n` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ordm_pending(
    g: *const SiftOrdMergeC,
    n: *mut u32,
) -> *const SiftOrdPendC {
    // SAFETY: `g` and `n` are valid.
    unsafe {
        *n = (*g).npend;
        (*g).pend
    }
}

/// # Safety
/// `g` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ordm_pending_done(g: *mut SiftOrdMergeC) {
    // SAFETY: `g` is valid.
    unsafe {
        if !(*g).pend.is_null() {
            crate::r3_f1_ws_ffi::pg_free((*g).pend as *mut c_void);
        }
        (*g).pend = ptr::null_mut();
        (*g).npend = 0;
        (*g).cpend = 0;
    }
}
