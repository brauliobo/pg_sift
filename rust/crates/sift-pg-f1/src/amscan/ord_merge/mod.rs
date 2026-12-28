use crate::amscan::ord_merge_cut_group::ordm_group_next_impl;
use crate::amscan::{
    GBUF_OFF_ADDR, GBUF_OFF_AFROM, GBUF_OFF_AN, GBUF_OFF_AT, GBUF_OFF_CM, GBUF_OFF_COMPACT,
    GBUF_OFF_DESC, GBUF_OFF_KEY, GBUF_OFF_KFROM, GBUF_OFF_KN, GBUF_OFF_ROWS, GBUF_OFF_STORED,
    GBUF_SIZE, GORD_TREE_MIN, OrdMergeCurC, SIFT_GORD_EXACT, SIFT_GORD_UNKNOWN, SiftOrdBoundC,
    SiftOrdMergeC, cgord_str_order_try, gbuf_register, key_to_tid_d, ordm_register_release_try,
    tid_to_key_d,
};
use crate::scan::gorder::{
    SiftRsColGorderOpenArgs, SiftRsColGorderRangeArgs, SiftRsColGorderSeekArgs,
    SiftRsColGorderStrrankArgs, SiftRsColGorderValuesArgs, sift_col_gorder_compact,
    sift_col_gorder_cuts, sift_col_gorder_groups, sift_rs_col_gorder_clean,
    sift_rs_col_gorder_exact, sift_rs_col_gorder_head, sift_rs_col_gorder_info,
    sift_rs_col_gorder_open, sift_rs_col_gorder_range, sift_rs_col_gorder_seek,
    sift_rs_col_gorder_str, sift_rs_col_gorder_strrank, sift_rs_col_gorder_values,
};
use crate::scan::{
    SIFT_CGORD_ROWS, SiftCGOrdWantC, alloc_in_try, check_status, chunk_mcxt, palloc_try, pfree_try,
};
use crate::wbuf::cache_create_context_try;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
const GORD_HEAD_MIN: u32 = 32;
const GBUF_KEEP: usize = 64;
static GBUF_CX: AtomicPtr<HostMemCtx> = AtomicPtr::new(ptr::null_mut());
static GBUF_SPARE: [AtomicPtr<c_void>; GBUF_KEEP] =
    [const { AtomicPtr::new(ptr::null_mut()) }; GBUF_KEEP];
static NGBUF_SPARE: AtomicUsize = AtomicUsize::new(0);
static GBUF_USED: AtomicU64 = AtomicU64::new(0);
static GBUF_REGISTERED: AtomicBool = AtomicBool::new(false);
pub fn sift_rs_gbuf_oldest() -> u64 {
    if NGBUF_SPARE.load(Ordering::Relaxed) > 0 {
        GBUF_USED.load(Ordering::Relaxed)
    } else {
        u64::MAX
    }
}
pub fn sift_rs_gbuf_evict_pick() -> *mut c_void {
    let n = NGBUF_SPARE.load(Ordering::Relaxed);
    if n == 0 {
        return ptr::null_mut();
    }
    NGBUF_SPARE.store(n - 1, Ordering::Relaxed);
    GBUF_SPARE[n - 1].swap(ptr::null_mut(), Ordering::Relaxed)
}
pub unsafe fn ordm_buf_put(b: *mut c_void) {
    unsafe {
        let n = NGBUF_SPARE.load(Ordering::Relaxed);
        if n >= GBUF_KEEP {
            crate::common::pg_free(b);
            return;
        }
        if !GBUF_REGISTERED.swap(true, Ordering::Relaxed) {
            gbuf_register();
        }
        GBUF_SPARE[n].store(b, Ordering::Relaxed);
        NGBUF_SPARE.store(n + 1, Ordering::Relaxed);
        GBUF_USED.store(crate::host::sift_cache_tick(), Ordering::Relaxed);
    }
}
pub(crate) unsafe fn ordm_buf_get_impl(err: &mut SiftErrBuf) -> Result<*mut c_void, SiftStatus> {
    unsafe {
        let n = NGBUF_SPARE.load(Ordering::Relaxed);
        let b = if n > 0 {
            NGBUF_SPARE.store(n - 1, Ordering::Relaxed);
            GBUF_SPARE[n - 1].swap(ptr::null_mut(), Ordering::Relaxed)
        } else {
            let mut cx = GBUF_CX.load(Ordering::Relaxed);
            if cx.is_null() {
                check_status(cache_create_context_try(
                    c"sift cache cursors".as_ptr(),
                    &mut cx,
                    err,
                ))?;
                GBUF_CX.store(cx, Ordering::Relaxed);
            }
            let mut bp = ptr::null_mut();
            check_status(alloc_in_try(cx, GBUF_SIZE, &mut bp, err))?;
            bp
        };
        let p = b as *mut u8;
        ptr::write(p.add(GBUF_OFF_AT) as *mut u32, u32::MAX);
        ptr::write(p.add(GBUF_OFF_CM) as *mut u32, 0u32);
        ptr::write(p.add(GBUF_OFF_ROWS) as *mut u32, 0u32);
        ptr::write(p.add(GBUF_OFF_KFROM) as *mut u32, 0u32);
        ptr::write(p.add(GBUF_OFF_KN) as *mut u32, 0u32);
        ptr::write(p.add(GBUF_OFF_AFROM) as *mut u32, 0u32);
        ptr::write(p.add(GBUF_OFF_AN) as *mut u32, 0u32);
        ptr::write(p.add(GBUF_OFF_COMPACT) as *mut bool, false);
        ptr::write(p.add(GBUF_OFF_STORED) as *mut bool, false);
        ptr::write(p.add(GBUF_OFF_DESC) as *mut bool, false);
        Ok(b)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ordm_release(arg: *mut c_void) {
    unsafe {
        let g = arg as *mut SiftOrdMergeC;
        for i in 0..(*g).ncur as usize {
            let cur = *(*g).cur.add(i);
            if !(*cur).buf.is_null() {
                ordm_buf_put((*cur).buf.cast());
            }
        }
    }
}
#[inline]
pub(crate) unsafe fn gbuf_write<T: Copy>(b: *mut c_void, off: usize, v: T) {
    unsafe { ptr::write((b as *mut u8).add(off) as *mut T, v) }
}
#[inline]
pub(crate) unsafe fn cur_addr_ok(b: *const c_void, p: u32) -> bool {
    unsafe {
        let at: u32 = gbuf_read(b, GBUF_OFF_AT);
        let afrom: u32 = gbuf_read(b, GBUF_OFF_AFROM);
        let an: u32 = gbuf_read(b, GBUF_OFF_AN);
        p.wrapping_sub(at).wrapping_sub(afrom) < an
    }
}
pub(crate) unsafe fn ordm_cur_fill_impl(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    p: u32,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let b = (*c).buf;
        let at: u32 = gbuf_read(b.cast_const().cast(), GBUF_OFF_AT);
        let rows: u32 = gbuf_read(b.cast_const().cast(), GBUF_OFF_ROWS);
        let an: u32 = gbuf_read(b.cast_const().cast(), GBUF_OFF_AN);
        let w = if (*c).gm {
            u32::MAX
        } else if p.wrapping_sub(at) < rows {
            an.saturating_mul(2).max((*g).head)
        } else {
            (*g).head
        };
        check_status(sift_rs_col_gorder_head(
            (*g).src,
            (*c).src,
            (*g).leaf,
            p,
            w,
            b,
            err,
        ))
    }
}
pub(crate) unsafe fn cur_at_impl(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    p: u32,
    key: &mut i64,
    addr: &mut u64,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let b = (*c).buf;
        let at: u32 = gbuf_read(b.cast_const().cast(), GBUF_OFF_AT);
        let kfrom: u32 = gbuf_read(b.cast_const().cast(), GBUF_OFF_KFROM);
        let kn: u32 = gbuf_read(b.cast_const().cast(), GBUF_OFF_KN);
        let need_fill = if (*c).gm {
            !cur_addr_ok(b.cast_const().cast(), p)
        } else {
            p.wrapping_sub(at).wrapping_sub(kfrom) >= kn || !cur_addr_ok(b.cast_const().cast(), p)
        };
        if need_fill {
            ordm_cur_fill_impl(g, c, p, err)?;
        }
        let at2: u32 = gbuf_read(b.cast_const().cast(), GBUF_OFF_AT);
        let idx = (p - at2) as usize;
        *key = *((b as *const u8).add(GBUF_OFF_KEY) as *const i64).add(idx);
        *addr = *((b as *const u8).add(GBUF_OFF_ADDR) as *const u64).add(idx);
        Ok(())
    }
}
unsafe fn cur_group(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if (*c).ge <= (*c).vs {
            return Ok(false);
        }
        let (mut k, mut a) = (0i64, 0u64);
        cur_at_impl(g, c, (*c).ge - 1, &mut k, &mut a, err)?;
        if (*c).lazy && k < (*g).far {
            (*c).vs = (*c).ge;
            (*c).lazy = false;
            return Ok(false);
        }
        (*c).gs = (*c).ge - 1;
        while (*c).gs > (*c).vs {
            let mut k2 = 0i64;
            cur_at_impl(g, c, (*c).gs - 1, &mut k2, &mut a, err)?;
            if k2 != k {
                break;
            }
            (*c).gs -= 1;
        }
        (*c).pos = (*c).gs;
        Ok(true)
    }
}
#[inline]
fn cur_cut(g: &SiftOrdMergeC, c: &OrdMergeCurC, nulls: bool) -> bool {
    if !c.ends {
        return false;
    }
    if nulls {
        return c.cuts.null_cut;
    }
    if g.desc {
        c.cuts.lo_cut && c.vs <= c.cuts.lo
    } else {
        c.cuts.hi_cut && c.ve >= c.cuts.hi
    }
}
unsafe fn cur_enter(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let nulls = ((*c).region == 0) == (*g).nulls_first;
        if nulls {
            (*c).pos = if (*g).bounded { 0 } else { (*c).ns };
            (*c).end = if (*g).bounded { 0 } else { (*c).ne };
        } else if (*g).desc {
            (*c).ge = (*c).ve;
            (*c).end = if cur_group(g, c, err)? { (*c).ge } else { 0 };
            (*c).pos = if (*c).end == 0 { 0 } else { (*c).gs };
        } else {
            (*c).pos = (*c).vs;
            (*c).end = (*c).ve;
        }
        Ok(())
    }
}
pub(super) unsafe fn copy_gorder_str(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    k: i64,
    dst: *mut u8,
    err: &mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        let (mut len, mut s) = (0u32, ptr::null());
        check_status(sift_rs_col_gorder_str(
            (*g).src,
            (*c).src,
            (*g).leaf,
            k,
            &mut len,
            &mut s,
            err,
        ))?;
        if len > 0 {
            ptr::copy_nonoverlapping(s as *const u8, dst, len as usize);
        }
        Ok(len)
    }
}
unsafe fn cur_str(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    k: i64,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        if (*c).skey == k {
            return Ok(());
        }
        (*c).slen = copy_gorder_str(g, c, k, (*c).str_buf.as_mut_ptr(), err)?;
        (*c).skey = k;
        Ok(())
    }
}
unsafe fn cur_next(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        if (*c).gm {
            return ordm_group_next_impl(g, c, err);
        }
        loop {
            if (*c).region >= 2 {
                (*c).have = false;
                return Ok(());
            }
            let nulls = ((*c).region == 0) == (*g).nulls_first;
            if (*c).pos < (*c).end {
                let p = (*c).pos;
                (*c).pos += 1;
                let (mut k, mut a) = (0i64, 0u64);
                cur_at_impl(g, c, p, &mut k, &mut a, err)?;
                if (*c).lazy && !nulls && !(*g).desc && k > (*g).far {
                    (*c).pos -= 1;
                    (*c).end = (*c).pos;
                    (*c).ve = (*c).pos;
                    (*c).lazy = false;
                    continue;
                }
                (*c).have = true;
                (*c).cls = if nulls {
                    if (*g).nulls_first { 0 } else { 2 }
                } else {
                    1
                };
                (*c).k = if nulls { 0 } else { k };
                (*c).tid = a;
                if (*g).collid != 0 && !nulls {
                    cur_str(g, c, k, err)?;
                }
                return Ok(());
            }
            if !nulls && (*g).desc && (*c).end > 0 {
                (*c).ge = (*c).gs;
                if cur_group(g, c, err)? {
                    (*c).end = (*c).ge;
                    continue;
                }
            }
            if cur_cut(&*(g), &*c, nulls) {
                (*g).short_ = true;
                (*c).region = 2;
                continue;
            }
            (*c).region += 1;
            if (*c).region < 2 {
                cur_enter(g, c, err)?;
            }
        }
    }
}
unsafe fn cur_start(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        (*c).region = 0;
        (*c).have = false;
        if (*c).gm {
            (*c).gnext = (*c).gskip;
            (*c).pos = 0;
            (*c).end = 0;
            (*c).ns = 0;
            (*c).ne = 0;
            (*c).gnull = true;
            return ordm_group_next_impl(g, c, err);
        }
        cur_enter(g, c, err)?;
        cur_next(g, c, err)
    }
}
unsafe fn cur_window(
    g: *mut SiftOrdMergeC,
    c: *mut OrdMergeCurC,
    b: *const SiftOrdBoundC,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let has_lo = (*g).bounded && (*b).has_lo;
        let has_hi = (*g).bounded && (*b).has_hi;
        (*c).lazy = !(*c).ends && (*g).bounded && if (*g).desc { (*b).has_lo } else { (*b).has_hi };
        (*c).vs = if has_lo && !((*c).lazy && (*g).desc) {
            let mut out = 0u32;
            let keep = if (*g).desc { ptr::null_mut() } else { (*c).buf };
            check_status(sift_rs_col_gorder_seek(SiftRsColGorderSeekArgs {
                src: (*g).src,
                i: (*c).src,
                col: (*g).leaf,
                vs: (*c).rvs,
                ve: (*c).rve,
                key: (*b).lo,
                after: false,
                keep: keep.cast(),
                out: &mut out,
                err,
            }))?;
            out
        } else {
            (*c).rvs
        };
        (*c).ve = if has_hi && !((*c).lazy && !(*g).desc) {
            let mut out = 0u32;
            let keep = if (*g).desc { (*c).buf } else { ptr::null_mut() };
            check_status(sift_rs_col_gorder_seek(SiftRsColGorderSeekArgs {
                src: (*g).src,
                i: (*c).src,
                col: (*g).leaf,
                vs: (*c).rvs,
                ve: (*c).rve,
                key: (*b).hi,
                after: true,
                keep: keep.cast(),
                out: &mut out,
                err,
            }))?;
            out
        } else {
            (*c).rve
        };
        Ok(())
    }
}
unsafe fn gord_in_window(
    g: *mut SiftOrdMergeC,
    j: u32,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let idx = if (*g).desc { (*g).nin - 1 - j } else { j } as usize;
        let v = *(*g).in_arr.add(idx);
        let mut b = <SiftOrdBoundC as FromZeros>::new_zeroed();
        b.has_lo = true;
        b.has_hi = true;
        b.lo = v;
        b.hi = v;
        (*g).iin = j;
        (*g).far = v;
        for i in 0..(*g).ncur as usize {
            cur_window(g, *(*g).cur.add(i), &b, err)?;
        }
        Ok(())
    }
}
unsafe fn gord_in_advance(g: *mut SiftOrdMergeC, err: &mut SiftErrBuf) -> Result<bool, SiftStatus> {
    unsafe {
        if (*g).in_arr.is_null() || (*g).iin + 1 >= (*g).nin {
            return Ok(false);
        }
        gord_in_window(g, (*g).iin + 1, err)?;
        for i in 0..(*g).ncur as usize {
            cur_start(g, *(*g).cur.add(i), err)?;
        }
        (*g).prev = ptr::null_mut();
        (*g).runner = ptr::null_mut();
        Ok(true)
    }
}
pub(crate) struct OrdmOpenFromImplArgs {
    pub(crate) prev: *mut SiftOrdMergeC,
    pub(crate) src: *mut crate::abi::src::SiftColSourceC,
    pub(crate) leaf: c_int,
    pub(crate) rows: c_int,
    pub(crate) desc: bool,
    pub(crate) nulls_first: bool,
    pub(crate) collid: u32,
    pub(crate) b: *const SiftOrdBoundC,
    pub(crate) cxt: *mut HostMemCtx,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn ordm_open_from_impl(
    OrdmOpenFromImplArgs {
        prev,
        src,
        leaf,
        rows,
        desc,
        nulls_first,
        collid,
        b,
        cxt,
        err,
    }: OrdmOpenFromImplArgs,
) -> Result<*mut SiftOrdMergeC, SiftStatus> {
    unsafe {
        let want = SiftCGOrdWantC {
            rows: rows as u32,
            desc,
            pad_5: u8::from(nulls_first),
            has_lo: !b.is_null() && collid == 0 && (*b).has_lo,
            has_hi: !b.is_null() && collid == 0 && (*b).has_hi,
            lo: if !b.is_null() { (*b).lo } else { 0 },
            hi: if !b.is_null() { (*b).hi } else { 0 },
            bygroup: b.is_null(),
            pad_25: [0; 7],
        };
        let (mut grouped, mut n) = (-1, -1);
        check_status(sift_rs_col_gorder_open(SiftRsColGorderOpenArgs {
            src,
            col: leaf,
            rows,
            npin: if !b.is_null() { (*b).npin } else { 0 },
            pinleaf: if !b.is_null() {
                (*b).pinleaf.as_ptr()
            } else {
                ptr::null()
            },
            pinval: if !b.is_null() {
                (*b).pinval.as_ptr()
            } else {
                ptr::null()
            },
            grouped: &mut grouped,
            collid,
            want: &want,
            out: &mut n,
            err: &mut *err,
        }))?;
        if n < 0 {
            return Ok(ptr::null_mut());
        }
        let g = crate::common::alloc_zero_in_typed::<SiftOrdMergeC>(cxt, 1, &mut *err)?;
        (*g).src = src;
        (*g).cxt = cxt;
        (*g).leaf = leaf;
        (*g).grouped = grouped;
        (*g).desc = desc;
        (*g).nulls_first = nulls_first;
        (*g).collid = collid;
        (*g).bounded = !b.is_null() && ((*b).has_lo || (*b).has_hi);
        (*g).far = if b.is_null() {
            0
        } else if desc {
            (*b).lo
        } else {
            (*b).hi
        };
        if !b.is_null() && collid == 0 && (*b).nin > 1 {
            (*g).nin = (*b).nin;
            let inp = crate::common::alloc_in_typed::<i64>(cxt, (*b).nin as usize, &mut *err)?;
            ptr::copy_nonoverlapping((*b).in_arr, inp, (*b).nin as usize);
            (*g).in_arr = inp;
        }
        (*g).cur =
            crate::common::alloc_in_typed::<*mut OrdMergeCurC>(cxt, n.max(1) as usize, &mut *err)?;
        check_status(ordm_register_release_try(cxt, g, &mut *err))?;
        for i in 0..n {
            let c = crate::common::alloc_in_typed::<OrdMergeCurC>(cxt, 1, &mut *err)?;
            ptr::write_bytes(c as *mut u8, 0, offset_of!(OrdMergeCurC, str_buf));
            (*c).src = i;
            (*c).skey = -1;
            let mut has = false;
            check_status(sift_rs_col_gorder_info(
                src,
                i,
                leaf,
                &mut (*c).entries,
                &mut (*c).values,
                &mut has,
                &mut *err,
            ))?;
            if !has || (*c).entries == 0 {
                continue;
            }
            (*c).buf = (ordm_buf_get_impl(&mut *err)?).cast();
            gbuf_write((*c).buf.cast(), GBUF_OFF_DESC, desc);
            (*c).slot = (*g).ncur;
            *(*g).cur.add((*g).ncur as usize) = c;
            (*g).ncur += 1;
            if b.is_null() && collid == 0 && sift_col_gorder_groups(src, i, leaf, &mut (*c).ngrp) {
                (*c).gm = true;
                (*g).gm = true;
                continue;
            }
            (*c).ends = sift_col_gorder_cuts(src, i, leaf, &mut (*c).cuts);
            (*g).ends |= (*c).ends;
            check_status(sift_rs_col_gorder_range(SiftRsColGorderRangeArgs {
                src,
                i,
                col: leaf,
                vs: &mut (*c).rvs,
                ve: &mut (*c).rve,
                ns: &mut (*c).ns,
                ne: &mut (*c).ne,
                err: &mut *err,
            }))?;
            if (*g).bounded && collid != 0 {
                let (rvs, rve, cbuf) = ((*c).rvs, (*c).rve, (*c).buf);
                let seek_rank = |has: bool,
                                 s_ptr: *const c_char,
                                 s_len: u32,
                                 excl: bool,
                                 buf_use: *mut c_void,
                                 default_pos: u32|
                 -> Result<u32, SiftStatus> {
                    if !has {
                        return Ok(default_pos);
                    }
                    let mut r = 0u32;
                    check_status(sift_rs_col_gorder_strrank(SiftRsColGorderStrrankArgs {
                        src,
                        i,
                        col: leaf,
                        s: s_ptr,
                        len: s_len,
                        after: excl,
                        out: &mut r,
                        err: &mut *err,
                    }))?;
                    let mut out = 0u32;
                    check_status(sift_rs_col_gorder_seek(SiftRsColGorderSeekArgs {
                        src,
                        i,
                        col: leaf,
                        vs: rvs,
                        ve: rve,
                        key: r as i64,
                        after: false,
                        keep: buf_use,
                        out: &mut out,
                        err: &mut *err,
                    }))?;
                    Ok(out)
                };
                (*c).vs = seek_rank(
                    (*b).has_lo,
                    (*b).slo,
                    (*b).slolen,
                    (*b).slo_excl,
                    if desc { ptr::null_mut() } else { cbuf.cast() },
                    rvs,
                )?;
                (*c).ve = seek_rank(
                    (*b).has_hi,
                    (*b).shi,
                    (*b).shilen,
                    !(*b).shi_excl,
                    if desc { cbuf.cast() } else { ptr::null_mut() },
                    rve,
                )?;
            } else if (*g).in_arr.is_null() {
                cur_window(g, c, b, &mut *err)?;
            }
            let bad_range =
                (*g).bounded && collid == 0 && (*b).has_lo && (*b).has_hi && (*b).lo > (*b).hi;
            if (*g).in_arr.is_null()
                && (bad_range || ((*c).vs >= (*c).ve && ((*g).bounded || (*c).ns >= (*c).ne)))
            {
                (*g).short_ |= !bad_range
                    && (cur_cut(&*(g), &*c, false) || (!(*g).bounded && cur_cut(&*(g), &*c, true)));
                (*g).ncur -= 1;
                ordm_buf_put((*c).buf.cast());
                continue;
            }
            if !prev.is_null() {
                for j in 0..(*prev).ncur as usize {
                    let pc = *(*prev).cur.add(j);
                    if (*pc).src == i && !(*pc).buf.is_null() {
                        ordm_buf_put((*c).buf.cast());
                        (*c).buf = (*pc).buf;
                        (*pc).buf = ptr::null_mut();
                        gbuf_write((*c).buf.cast(), GBUF_OFF_DESC, desc);
                        if !gbuf_read::<bool>((*c).buf.cast_const().cast(), GBUF_OFF_STORED) {
                            gbuf_write((*c).buf.cast(), GBUF_OFF_AT, u32::MAX);
                            gbuf_write((*c).buf.cast(), GBUF_OFF_CM, 0u32);
                            gbuf_write((*c).buf.cast(), GBUF_OFF_ROWS, 0u32);
                            gbuf_write((*c).buf.cast(), GBUF_OFF_KFROM, 0u32);
                            gbuf_write((*c).buf.cast(), GBUF_OFF_KN, 0u32);
                            gbuf_write((*c).buf.cast(), GBUF_OFF_AFROM, 0u32);
                            gbuf_write((*c).buf.cast(), GBUF_OFF_AN, 0u32);
                            gbuf_write((*c).buf.cast(), GBUF_OFF_COMPACT, false);
                        }
                        break;
                    }
                }
            }
        }
        if !(*g).in_arr.is_null() {
            gord_in_window(g, 0, &mut *err)?;
        }
        let share = if (*g).ncur > 0 {
            5u32.saturating_mul(rows.max(0) as u32) / (4 * (*g).ncur as u32)
        } else {
            0
        };
        (*g).head = GORD_HEAD_MIN.max(SIFT_CGORD_ROWS.min(share));
        Ok(g)
    }
}
mod step;
pub use step::*;
#[inline]
pub(crate) unsafe fn gbuf_read<T: Copy>(b: *const c_void, off: usize) -> T {
    unsafe { ptr::read((b as *const u8).add(off) as *const T) }
}
