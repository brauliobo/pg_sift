use super::*;
use sift_abi::ffi::CItemPointerData;

unsafe fn cand_cmp(
    g: *const SiftOrdMergeC,
    a: *const OrdMergeCurC,
    b: *const OrdMergeCurC,
    text: bool,
    err: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    // SAFETY: `g`, `a`, `b` are valid.
    unsafe {
        if (*a).cls != (*b).cls {
            return Ok(if (*a).cls < (*b).cls { -1 } else { 1 });
        }
        if text && (*a).cls == 1 {
            let mut c = 0;
            check_status(r3_d_cgord_str_order_try(
                (*a).str_buf.as_ptr() as *const c_char,
                (*a).slen,
                (*b).str_buf.as_ptr() as *const c_char,
                (*b).slen,
                (*g).collid,
                &mut c,
                err,
            ))?;
            if c != 0 {
                return Ok(if (c < 0) != (*g).desc { -1 } else { 1 });
            }
        } else if (*a).k != (*b).k {
            return Ok(if ((*a).k < (*b).k) != (*g).desc {
                -1
            } else {
                1
            });
        }
        Ok(if (*a).tid < (*b).tid {
            -1
        } else if (*a).tid > (*b).tid {
            1
        } else {
            0
        })
    }
}

unsafe fn text_before(
    g: *const SiftOrdMergeC,
    a: *const OrdMergeCurC,
    b: *const OrdMergeCurC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `g`, `a`, `b` are valid.
    unsafe {
        if !(*a).have {
            return Ok(false);
        }
        if !(*b).have {
            return Ok(true);
        }
        Ok(cand_cmp(g, a, b, (*g).collid != 0, err)? < 0)
    }
}

unsafe fn text_replay(
    g: *mut SiftOrdMergeC,
    j: c_int,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `g` is valid.
    unsafe {
        let k = (*g).ncur;
        let mut w = j;
        let mut node = (k + j) / 2;
        while node >= 1 {
            let tn = *(*g).tree.add(node as usize);
            if text_before(
                g,
                *(*g).cur.add(tn as usize),
                *(*g).cur.add(w as usize),
                err,
            )? {
                *(*g).tree.add(node as usize) = w;
                w = tn;
            }
            node /= 2;
        }
        *(*g).tree = w;
        Ok(())
    }
}

unsafe fn text_tournament(g: *mut SiftOrdMergeC, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    // SAFETY: `g` is valid.
    unsafe {
        let k = (*g).ncur as usize;
        let mut wp = ptr::null_mut();
        check_status(palloc_try(
            (2 * k).max(2) * size_of::<c_int>(),
            &mut wp,
            err,
        ))?;
        let win = wp as *mut c_int;
        let body = (|| -> Result<(), SiftStatus> {
            if (*g).tree.is_null() {
                let mut tp = ptr::null_mut();
                check_status(alloc_in_try(
                    r3_c_chunk_mcxt(g as *const c_void),
                    k.max(1) * size_of::<c_int>(),
                    &mut tp,
                    err,
                ))?;
                (*g).tree = tp as *mut c_int;
            }
            for j in 0..k {
                *win.add(k + j) = j as c_int;
            }
            for i in (1..k).rev() {
                let a = *win.add(2 * i);
                let b = *win.add(2 * i + 1);
                let a_wins =
                    text_before(g, *(*g).cur.add(a as usize), *(*g).cur.add(b as usize), err)?;
                *win.add(i) = if a_wins { a } else { b };
                *(*g).tree.add(i) = if a_wins { b } else { a };
            }
            *(*g).tree = if k > 1 { *win.add(1) } else { 0 };
            Ok(())
        })();
        let _ = pfree_try(wp, err);
        body
    }
}

unsafe fn gord_next_tree(
    g: *mut SiftOrdMergeC,
    key: *mut i64,
    isnull: *mut bool,
    tid: *mut CItemPointerData,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: Pointers are valid.
    unsafe {
        if !(*g).started {
            (*g).prev = ptr::null_mut();
            for i in 0..(*g).ncur as usize {
                cur_start(g, *(*g).cur.add(i), err)?;
            }
            text_tournament(g, err)?;
            (*g).started = true;
        }
        while (*g).ncur > 0 {
            let best = *(*g).cur.add(*(*g).tree as usize);
            if !(*best).have {
                break;
            }
            *key = (*best).k;
            *isnull = (*best).cls != 1;
            *tid = key_to_tid_d((*best).tid);
            let same_val = if (*g).collid != 0 && (*best).cls == 1 {
                (*g).last_len == (*best).slen
                    && core::slice::from_raw_parts((*g).last_str.as_ptr(), (*best).slen as usize)
                        == core::slice::from_raw_parts(
                            (*best).str_buf.as_ptr(),
                            (*best).slen as usize,
                        )
            } else {
                (*g).last_key == (*best).k
            };
            let dup = (*g).last_set
                && (*g).last_cls == (*best).cls
                && (*g).last_tid == (*best).tid
                && same_val;
            (*g).repeat |= dup;
            (*g).prev = best;
            if !dup {
                (*g).last_set = true;
                (*g).last_cls = (*best).cls;
                (*g).last_key = (*best).k;
                (*g).last_tid = (*best).tid;
                if (*g).collid != 0 && (*best).cls == 1 {
                    let sl = (*best).slen as usize;
                    if sl > 0 {
                        ptr::copy_nonoverlapping(
                            (*best).str_buf.as_ptr(),
                            (*g).last_str.as_mut_ptr(),
                            sl,
                        );
                    }
                    (*g).last_len = (*best).slen;
                }
            }
            cur_next(g, best, err)?;
            text_replay(g, (*best).slot, err)?;
            if !dup {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

unsafe fn gord_pick(
    g: *mut SiftOrdMergeC,
    err: *mut SiftErrBuf,
) -> Result<*mut OrdMergeCurC, SiftStatus> {
    // SAFETY: `g` is valid.
    unsafe {
        if (*g).ncur == 2 {
            let a = *(*g).cur;
            let b = *(*g).cur.add(1);
            let best = if !(*b).have || ((*a).have && cand_cmp(g, a, b, false, err)? < 0) {
                a
            } else {
                b
            };
            return Ok(if (*best).have { best } else { ptr::null_mut() });
        }
        let mut best = (*g).prev;
        let need_scan = best.is_null()
            || !(*best).have
            || (!(*g).runner.is_null() && cand_cmp(g, best, (*g).runner, false, err)? >= 0);
        if need_scan {
            best = ptr::null_mut();
            (*g).runner = ptr::null_mut();
            for i in 0..(*g).ncur as usize {
                let c = *(*g).cur.add(i);
                if !(*c).have {
                    continue;
                }
                if best.is_null() || cand_cmp(g, c, best, false, err)? < 0 {
                    (*g).runner = best;
                    best = c;
                } else if (*g).runner.is_null() || cand_cmp(g, c, (*g).runner, false, err)? < 0 {
                    (*g).runner = c;
                }
            }
        }
        Ok(best)
    }
}

pub(crate) unsafe fn ordm_next_impl(
    g: *mut SiftOrdMergeC,
    key: *mut i64,
    isnull: *mut bool,
    tid: *mut CItemPointerData,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: Pointers are valid.
    unsafe {
        (*g).repeat = false;
        if (*g).collid != 0
            || ((*g).ncur > GORD_TREE_MIN
                && (*g).in_arr.is_null()
                && !(*g).ends
                && !(*g).gm
                && !(*g).short_)
        {
            return gord_next_tree(g, key, isnull, tid, err);
        }
        if !(*g).started {
            for i in 0..(*g).ncur as usize {
                cur_start(g, *(*g).cur.add(i), err)?;
            }
            (*g).started = true;
            (*g).prev = ptr::null_mut();
        }
        if (*g).ncur == 1 {
            let best = *(*g).cur;
            while !(*g).short_ && !(*best).have && gord_in_advance(g, err)? {}
            if (*g).short_ || !(*best).have {
                return Ok(false);
            }
            *key = (*best).k;
            *isnull = (*best).cls != 1;
            *tid = key_to_tid_d((*best).tid);
            (*g).prev = best;
            cur_next(g, best, err)?;
            return Ok(true);
        }
        loop {
            let mut best = ptr::null_mut();
            loop {
                if (*g).short_ {
                    break;
                }
                best = gord_pick(g, err)?;
                if !best.is_null() || !gord_in_advance(g, err)? {
                    break;
                }
            }
            if (*g).short_ || best.is_null() {
                return Ok(false);
            }
            *key = (*best).k;
            *isnull = (*best).cls != 1;
            *tid = key_to_tid_d((*best).tid);
            if best != (*g).prev
                && (*g).last_set
                && (*g).last_cls == (*best).cls
                && (*g).last_tid == (*best).tid
                && (*g).last_key == (*best).k
            {
                (*g).repeat = true;
                (*g).prev = best;
                cur_next(g, best, err)?;
                continue;
            }
            (*g).prev = best;
            (*g).last_set = true;
            (*g).last_cls = (*best).cls;
            (*g).last_key = (*best).k;
            (*g).last_tid = (*best).tid;
            cur_next(g, best, err)?;
            return Ok(true);
        }
    }
}

pub(crate) unsafe fn ordm_state_impl(
    g: *const SiftOrdMergeC,
    tid: *const CItemPointerData,
    err: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    // SAFETY: Pointers are valid.
    unsafe {
        let c = (*g).prev;
        if c.is_null() {
            return Ok(SIFT_GORD_UNKNOWN);
        }
        if (*c).clean == 0 {
            let mut cl = false;
            check_status(sift_rs_col_gorder_clean((*g).src, (*c).src, &mut cl, err))?;
            (*c).clean = if cl { 1 } else { 2 };
        }
        if (*c).clean == 1 {
            return Ok(SIFT_GORD_EXACT);
        }
        let mut ex = SIFT_GORD_UNKNOWN;
        check_status(sift_rs_col_gorder_exact(
            (*g).src,
            (*c).src,
            tid_to_key_d(&*tid),
            &mut ex,
            err,
        ))?;
        Ok(ex)
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ordm_open_from(
    prev: *mut SiftOrdMergeC,
    src: *mut c_void,
    leaf: c_int,
    rows: c_int,
    desc: bool,
    nulls_first: bool,
    collid: u32,
    b: *const SiftOrdBoundC,
    cxt: *mut HostMemCtx,
    out: *mut *mut SiftOrdMergeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        match ordm_open_from_impl(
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
        ) {
            Ok(g) => {
                *out = g;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ordm_next(
    g: *mut SiftOrdMergeC,
    key: *mut i64,
    isnull: *mut bool,
    tid: *mut CItemPointerData,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        match ordm_next_impl(g, key, isnull, tid, err) {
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
pub unsafe extern "C" fn sift_rs_ordm_state(
    g: *const SiftOrdMergeC,
    tid: *const CItemPointerData,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        match ordm_state_impl(g, tid, err) {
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
pub unsafe extern "C" fn sift_rs_ordm_values(
    g: *const SiftOrdMergeC,
    leaf: c_int,
    seg: *const c_int,
    tid: *const u64,
    n: u32,
    val: *mut i64,
    st_arr: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to `sift_rs_col_gorder_values`.
    unsafe { sift_rs_col_gorder_values((*g).src, leaf, seg, tid, n, val, st_arr, err) }
}

/// # Safety
/// `g` must be a valid `SiftOrdMerge`.
pub unsafe extern "C" fn sift_ordm_compact(g: *const SiftOrdMergeC) -> bool {
    // SAFETY: `g` is valid.
    unsafe {
        for i in 0..(*g).ncur as usize {
            if sift_col_gorder_compact((*g).src, (*(*(*g).cur.add(i))).src, (*g).leaf) {
                return true;
            }
        }
        false
    }
}

/// # Safety
/// `g` must be a valid `SiftOrdMerge`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ordm_repeated(g: *const SiftOrdMergeC) -> bool {
    // SAFETY: `g` is valid.
    unsafe { (*g).repeat }
}

/// # Safety
/// `g` must be a valid `SiftOrdMerge` with non-null `prev`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ordm_src(g: *const SiftOrdMergeC) -> c_int {
    // SAFETY: `g` and `(*g).prev` are valid.
    unsafe { (*(*g).prev).src }
}

/// # Safety
/// `g` must be a valid `SiftOrdMerge`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ordm_short(g: *const SiftOrdMergeC) -> bool {
    // SAFETY: `g` is valid.
    unsafe { (*g).short_ }
}

/// # Safety
/// `g` and `len` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ordm_str(g: *const SiftOrdMergeC, len: *mut u32) -> *const c_char {
    // SAFETY: `g` and `len` are valid.
    unsafe {
        *len = (*g).last_len;
        (*g).last_str.as_ptr() as *const c_char
    }
}

/// # Safety
/// `g` must be a valid `SiftOrdMerge`.
pub unsafe extern "C" fn sift_ordm_ends(g: *const SiftOrdMergeC) -> bool {
    // SAFETY: `g` is valid.
    unsafe { (*g).ends }
}

/// # Safety
/// `g` must be a valid `SiftOrdMerge`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ordm_group(g: *const SiftOrdMergeC) -> c_int {
    // SAFETY: `g` is valid.
    unsafe { (*g).grouped }
}
