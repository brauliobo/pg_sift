//! C-ABI FFI replacement for LIST/tids cursors, blob cursor initialization,
//! OR min-heap helpers, and GROUPED peek helpers (`src/bm25/bitmap/bitmap.c`).

use core::ffi::{c_char, c_int};
use core::ptr;

use sift_pg_core::bm25_simd::SiftGrp;

use super::blob::{sift_blob_kind, sift_w_for};
use super::cursor::{
    GroupBuilder, cur_ended, cur_found, gallop_tid, gr_poff, grouped_table_bytes, set_err,
};
use super::{
    EfBlk, PACKED_TYPE, SIFT_F_POFF64, SIFT_F_TF, SIFT_GROUP_PAGES, SIFT_GROUP_SHIFT, SIFT_GROUPED,
    SIFT_LIST, SIFT_LIST_BLOCK, SIFT_LIST_OB_MAX, SIFT_LIST_SLICE, SiftCur, active_kernels,
    blk_cnt, ef_highs, ef_l, ef_lows, get_varint_n, get_varint_padded, ld_upto8, ld32, sift_tid,
    tid_blk, tid_gid, tid_off,
};

unsafe fn ef_hdr(
    p: *const u8,
    end: *const u8,
    lim: u64,
    prev: u64,
    cnt: u32,
    chk: bool,
    b: &mut EfBlk,
) -> Result<(), *const c_char> {
    // SAFETY: blob is padded with SIFT_KERN_PAD zero bytes.
    let (d, p1) = unsafe { get_varint_padded(p) }?;
    // SAFETY: blob is padded with SIFT_KERN_PAD zero bytes.
    let (u1, p2) = unsafe { get_varint_padded(p1) }?;
    if chk && (p2 > end || u1 + 1 < u64::from(cnt) || prev + d + u1 >= lim) {
        return Err(c"LIST block header is out of bounds".as_ptr());
    }
    b.x0 = prev + d;
    b.u = u1 + 1;
    b.cnt = cnt;
    b.l = ef_l(b.u, cnt);
    let lows = ef_lows(cnt, b.l);
    let highs = ef_highs(b.u, cnt, b.l);
    if chk {
        // SAFETY: `p2 <= end` verified above.
        let rem = unsafe { end.offset_from(p2) } as usize;
        if rem < lows + highs {
            return Err(c"LIST block overruns the blob".as_ptr());
        }
    }
    b.lows = p2;
    // SAFETY: `lows` and `highs` validated against `end`.
    unsafe {
        b.highs = p2.add(lows);
        b.end = b.highs.add(highs);
    }
    Ok(())
}

unsafe fn ef_slice(
    b: &EfBlk,
    ob: u32,
    mut k: u32,
    pos: u64,
    m: u32,
    out: *mut u64,
    next: &mut u64,
) -> u32 {
    let l = b.l;
    let mask = (1u64 << l) - 1;
    let omask = (1u64 << ob) - 1;
    // SAFETY: `b.highs <= b.end`.
    let nw = (unsafe { b.end.offset_from(b.highs) } as usize).div_ceil(8);
    let mut n = 0u32;
    let start_wi = (pos / 64) as usize;
    let mut wi = start_wi;
    while wi < nw && n < m && k < b.cnt {
        // SAFETY: `b.highs + 8 * wi <= b.end`.
        let mut w = unsafe { ld_upto8(b.highs.add(8 * wi), b.end) };
        if wi == start_wi {
            w &= !0u64 << (pos % 64);
        }
        while w != 0 && n < m && k < b.cnt {
            let bit = (64 * wi) as u64 + u64::from(w.trailing_zeros());
            let lp = u64::from(k) * u64::from(l);
            // SAFETY: `b.lows + (lp >> 3) <= b.highs`.
            let lo =
                (unsafe { ld_upto8(b.lows.add((lp >> 3) as usize), b.highs) } >> (lp & 7)) & mask;
            let x = b.x0 + (((bit - u64::from(k)) << l) | lo);
            // SAFETY: `n < m`, `out[..m]` is writable.
            unsafe {
                *out.add(n as usize) = sift_tid((x >> ob) as u32, ((x & omask) + 1) as u32);
            }
            *next = bit + 1;
            w &= w - 1;
            k += 1;
            n += 1;
        }
        wi += 1;
    }
    n
}

unsafe fn ef_decode(b: &EfBlk, ob: u32, out: *mut u64) -> Result<(), *const c_char> {
    let mut next = 0u64;
    // SAFETY: `out` has room for `b.cnt` tids.
    if unsafe { ef_slice(b, ob, 0, 0, b.cnt, out, &mut next) } != b.cnt {
        return Err(c"LIST block high bits do not count its postings".as_ptr());
    }
    Ok(())
}

unsafe fn ef_rank(b: &EfBlk, h: u64) -> (u32, u64) {
    let mut pos = 0u64;
    // SAFETY: `b.highs..b.end` is readable.
    let ones = unsafe { (active_kernels().ef_rank)(b.highs, b.end, h, &mut pos) };
    // SAFETY: `b.highs <= b.end`.
    let nbits_total = 64 * ((unsafe { b.end.offset_from(b.highs) } as u64).div_ceil(8));
    let k = if pos == nbits_total || ones > u64::from(b.cnt) {
        b.cnt
    } else {
        ones as u32
    };
    (k, pos)
}

unsafe fn ls_slice(c: *mut SiftCur, target: u32) -> Result<(), *const c_char> {
    // SAFETY: `c` is a valid LIST cursor.
    unsafe {
        let ls = &mut (*c).u.ls;
        let b = ls.cb;
        let mut k = ls.ck;
        let mut pos = ls.cpos;
        let tk = (u64::from(target) << SIFT_GROUP_SHIFT) << ls.ob;
        if tk > b.x0 + (1u64 << b.l) && (k == 0 || tid_gid(ls.blk[(ls.bn - 1) as usize]) < target) {
            let (rk, rp) = ef_rank(&b, (tk - b.x0) >> b.l);
            if rk > k {
                k = rk;
                pos = rp;
            }
        }
        ls.bi = ls.cstart + k;
        let take = ls.cw.min(b.cnt - k);
        ls.bn = ef_slice(&b, ls.ob, k, pos, take, ls.blk.as_mut_ptr(), &mut ls.cpos);
        if ls.bn == 0 && k < b.cnt {
            return Err(c"LIST block high bits do not count its postings".as_ptr());
        }
        ls.ck = k + ls.bn;
        if ls.cw < SIFT_LIST_BLOCK as u32 {
            ls.cw *= 2;
        }
    }
    Ok(())
}

unsafe fn ls_at(c: *mut SiftCur, i: &mut u32, target: u32) -> Result<u64, *const c_char> {
    // SAFETY: `c` is a valid LIST cursor.
    unsafe {
        if !(*c).u.ls.t.is_null() {
            return Ok(*(*c).u.ls.t.add(*i as usize));
        }
        while *i >= (*c).u.ls.bi + (*c).u.ls.bn {
            let mut start = (*c).u.ls.bi + (*c).u.ls.bn;
            if (*c).u.ls.ck < (*c).u.ls.cb.cnt {
                start = (*c).u.ls.cstart + (*c).u.ls.ck;
            } else if start >= (*c).u.ls.n {
                return Ok(u64::MAX);
            } else {
                let mut cb = (*c).u.ls.cb;
                ef_hdr(
                    (*c).u.ls.p,
                    (*c).u.ls.end,
                    (*c).u.ls.lim,
                    (*c).u.ls.prev,
                    blk_cnt((*c).u.ls.n, start),
                    (*c).tf.is_null(),
                    &mut cb,
                )?;
                (*c).u.ls.cb = cb;
                (*c).u.ls.p = cb.end;
                (*c).u.ls.prev = cb.x0 + cb.u - 1;
                (*c).u.ls.cstart = start;
                (*c).u.ls.ck = 0;
                (*c).u.ls.cpos = 0;
                (*c).u.ls.cw = SIFT_LIST_SLICE;
            }
            let last_gid =
                (((*c).u.ls.cb.x0 + (*c).u.ls.cb.u - 1) >> (*c).u.ls.ob) >> SIFT_GROUP_SHIFT;
            if *i <= start && last_gid < u64::from(target) {
                (*c).u.ls.ck = (*c).u.ls.cb.cnt;
                (*c).u.ls.bi = (*c).u.ls.cstart + (*c).u.ls.cb.cnt;
                (*c).u.ls.bn = 0;
                *i = (*c).u.ls.bi;
                if *i >= (*c).u.ls.n {
                    return Ok(u64::MAX);
                }
                continue;
            }
            ls_slice(c, target)?;
            if *i < (*c).u.ls.bi {
                *i = (*c).u.ls.bi;
            }
        }
        Ok((*c).u.ls.blk[(*i - (*c).u.ls.bi) as usize])
    }
}

/// Seeks a LIST or raw-tid cursor to the first group with `gid >= target`.
///
/// # Safety
/// `c` must be a valid LIST/tids cursor; `err_out` must be writable.
pub unsafe extern "C" fn sift_rs_ls_seek(
    c: *mut SiftCur,
    target: u32,
    err_out: *mut *const c_char,
) -> *const SiftGrp {
    // SAFETY: `err_out` and `c` are valid.
    unsafe {
        set_err(err_out, ptr::null());
        if (*c).state == 2 {
            return ptr::null();
        }
        if (*c).state == 1 && (*c).g.gid >= target {
            return &(*c).g;
        }
        let mut i = (*c).u.ls.i;
        let n = (*c).u.ls.n;
        if !(*c).u.ls.t.is_null() {
            i = gallop_tid((*c).u.ls.t, n, i, target);
        }
        while i < n {
            let tid = match ls_at(c, &mut i, target) {
                Ok(v) => v,
                Err(msg) => {
                    set_err(err_out, msg);
                    return ptr::null();
                }
            };
            if tid_gid(tid) >= target {
                break;
            }
            i += 1;
        }
        if i >= n {
            return cur_ended(c);
        }
        let base = i;
        let first_tid = match ls_at(c, &mut i, target) {
            Ok(v) => v,
            Err(msg) => {
                set_err(err_out, msg);
                return ptr::null();
            }
        };
        let gid = tid_gid(first_tid);
        let mut b = GroupBuilder::new((*c).u.ls.w, (*c).buf);
        loop {
            let is_raw = !(*c).u.ls.t.is_null();
            let (t_ptr, o, end) = if is_raw {
                ((*c).u.ls.t, 0u32, n)
            } else {
                (
                    (*c).u.ls.blk.as_ptr(),
                    (*c).u.ls.bi,
                    (*c).u.ls.bi + (*c).u.ls.bn,
                )
            };
            while i < end {
                let x = *t_ptr.add((i - o) as usize);
                if tid_gid(x) != gid {
                    break;
                }
                let pg = tid_blk(x) & (SIFT_GROUP_PAGES as u32 - 1);
                let off = tid_off(x) - 1;
                if let Err(msg) = b.add(pg, off) {
                    set_err(err_out, msg);
                    return ptr::null();
                }
                i += 1;
            }
            if i < end || i == n {
                break;
            }
            let next_tid = match ls_at(c, &mut i, target) {
                Ok(v) => v,
                Err(msg) => {
                    set_err(err_out, msg);
                    return ptr::null();
                }
            };
            if tid_gid(next_tid) != gid {
                break;
            }
        }
        b.flush();
        (*c).u.ls.i = i;
        cur_found(c, gid, b.w, b.pages, (*c).buf, base, i - base)
    }
}

/// Collects ascending distinct gids of an unpositioned LIST cursor.
///
/// # Safety
/// `c` must be an unpositioned LIST cursor; `out` must hold `n` entries; `err_out` writable.
pub unsafe extern "C" fn sift_rs_cur_gids(
    c: *mut SiftCur,
    out: *mut u32,
    err_out: *mut *const c_char,
) -> u32 {
    // SAFETY: `err_out` and `c` are valid.
    unsafe {
        set_err(err_out, ptr::null());
        let mut ng = 0u32;
        let n = (*c).u.ls.n;
        let mut last = u32::MAX;
        let mut blk = [0u64; SIFT_LIST_BLOCK];
        let t = (*c).u.ls.t;
        let mut i = 0u32;
        while i < n {
            let cnt = blk_cnt(n, i);
            let src = if t.is_null() {
                let Some(b) = read_ef_blk(
                    (*c).u.ls.p,
                    (*c).u.ls.end,
                    (*c).u.ls.lim,
                    (*c).u.ls.prev,
                    cnt,
                    (*c).tf.is_null(),
                    err_out,
                ) else {
                    return 0;
                };
                (*c).u.ls.p = b.end;
                (*c).u.ls.prev = b.x0 + b.u - 1;
                if let Err(msg) = ef_decode(&b, (*c).u.ls.ob, blk.as_mut_ptr()) {
                    set_err(err_out, msg);
                    return 0;
                }
                blk.as_ptr()
            } else {
                t.add(i as usize)
            };
            for k in 0..cnt as usize {
                let gid = tid_gid(*src.add(k));
                if gid != last {
                    *out.add(ng as usize) = gid;
                    ng += 1;
                    last = gid;
                }
            }
            i += SIFT_LIST_BLOCK as u32;
        }
        ng
    }
}

unsafe fn read_ef_blk(
    p: *const u8,
    end: *const u8,
    lim: u64,
    prev: u64,
    cnt: u32,
    no_tf: bool,
    err_out: *mut *const c_char,
) -> Option<EfBlk> {
    let mut b = EfBlk {
        x0: 0,
        u: 0,
        cnt: 0,
        l: 0,
        lows: ptr::null(),
        highs: ptr::null(),
        end: ptr::null(),
    };
    // SAFETY: caller validates `[p, end)` slice bounds.
    if let Err(msg) = unsafe { ef_hdr(p, end, lim, prev, cnt, no_tf, &mut b) } {
        // SAFETY: `err_out` is writable.
        unsafe { set_err(err_out, msg) };
        None
    } else {
        Some(b)
    }
}

/// Computes the first and last gid of an unpositioned non-empty LIST cursor.
///
/// # Safety
/// `c` must be an unpositioned non-empty LIST cursor; `lo`, `hi`, `err_out` writable.
pub unsafe extern "C" fn sift_rs_cur_gid_span(
    c: *const SiftCur,
    lo: *mut u32,
    hi: *mut u32,
    err_out: *mut *const c_char,
) {
    // SAFETY: `err_out`, `c`, `lo`, `hi` are valid.
    unsafe {
        set_err(err_out, ptr::null());
        let n = (*c).u.ls.n;
        if !(*c).u.ls.t.is_null() {
            *lo = tid_gid(*(*c).u.ls.t);
            *hi = tid_gid(*(*c).u.ls.t.add((n - 1) as usize));
            return;
        }
        let mut p = (*c).u.ls.p;
        let mut prev = (*c).u.ls.prev;
        let mut first = 0u64;
        let mut i = 0u32;
        while i < n {
            let Some(b) = read_ef_blk(
                p,
                (*c).u.ls.end,
                (*c).u.ls.lim,
                prev,
                blk_cnt(n, i),
                (*c).tf.is_null(),
                err_out,
            ) else {
                return;
            };
            if i == 0 {
                first = b.x0;
            }
            p = b.end;
            prev = b.x0 + b.u - 1;
            i += SIFT_LIST_BLOCK as u32;
        }
        *lo = ((first >> (*c).u.ls.ob) >> SIFT_GROUP_SHIFT) as u32;
        *hi = ((prev >> (*c).u.ls.ob) >> SIFT_GROUP_SHIFT) as u32;
    }
}

/// Initializes a GROUPED cursor header & tables in `c`, validating all header invariants.
///
/// # Safety
/// `c` must be writable; `blob[..len]` must be readable; `err_out` writable.
pub unsafe fn sift_rs_cur_grouped_init(
    c: *mut SiftCur,
    blob: *const u8,
    len: usize,
    buf: *mut u8,
    read: Option<unsafe extern "C" fn(*mut SiftCur, u64, u32) -> *const u8>,
    gr_seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    err_out: *mut *const c_char,
) {
    // SAFETY: `err_out` and `c` are valid.
    unsafe {
        set_err(err_out, ptr::null());
        let b0 = *blob;
        let wtf = ((b0 >> 4) & SIFT_F_TF) != 0;
        let p64 = ((b0 >> 4) & SIFT_F_POFF64) != 0;
        let n = u64::from(ld32(blob.add(4)));
        let ng = u64::from(ld32(blob.add(8)));
        let tables = grouped_table_bytes(ng, p64);
        if ng > n {
            set_err(err_out, c"GROUPED group count is out of range".as_ptr());
            return;
        }
        if tables > len as u64 {
            set_err(err_out, c"GROUPED tables overrun the blob".as_ptr());
            return;
        }
        cur_zero_head(c, gr_seek_fn, buf);
        (*c).group_read = read;
        (*c).cur_kind = 1;
        (*c).u.gr.ng = ng as u32;
        (*c).u.gr.total = n as u32;
        (*c).u.gr.plen = 0;
        (*c).u.gr.locate = None;
        (*c).u.gr.i = 0;
        (*c).u.gr.first = 0;
        (*c).u.gr.poff_is_64 = u8::from(p64);
        let key_ptr = blob.add(12).cast::<u32>();
        (*c).u.gr.key = key_ptr;
        if p64 {
            let base_ptr = key_ptr.add(ng as usize);
            (*c).u.gr.base = base_ptr;
            (*c).u.gr.poff64 = base_ptr.add(ng as usize + 1).cast::<u8>();
            (*c).u.gr.poff = ptr::null();
        } else {
            let poff_ptr = key_ptr.add(ng as usize);
            (*c).u.gr.poff = poff_ptr;
            (*c).u.gr.base = poff_ptr.add(ng as usize + 1);
            (*c).u.gr.poff64 = ptr::null();
        }
        (*c).u.gr.payload = if read.is_some() {
            ptr::null()
        } else {
            blob.add(tables as usize)
        };
        let plen = gr_poff(&*c, ng as u32);
        if plen > (len as u64) - tables
            || (wtf && (len as u64) - tables - plen < 9 * ng + n.div_ceil(2))
        {
            set_err(err_out, c"GROUPED payload overruns the blob".as_ptr());
            return;
        }
        if gr_poff(&*c, 0) != 0
            || *(*c).u.gr.base != 0
            || u64::from(*(*c).u.gr.base.add(ng as usize)) != n
        {
            set_err(
                err_out,
                c"GROUPED offsets do not start at zero and end at the count".as_ptr(),
            );
            return;
        }
        (*c).u.gr.plen = plen;
        if wtf {
            (*c).ub = (*c).u.gr.payload.add(plen as usize);
            (*c).blk = (*c).ub.add(ng as usize);
            (*c).tf = (*c).blk.add(8 * ng as usize);
        }
    }
}

/// Initializes a blob cursor (`LIST` or `GROUPED`), validating headers.
///
/// # Safety
/// `c` must be writable; `blob[..len]` readable; `err_out` writable.
pub unsafe extern "C" fn sift_rs_cur_blob_init(
    c: *mut SiftCur,
    blob: *const u8,
    len: usize,
    buf: *mut u8,
    ls_seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    gr_seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    err_out: *mut *const c_char,
) {
    // SAFETY: `err_out` and `c` are valid.
    unsafe {
        set_err(err_out, ptr::null());
        if len < 3 {
            set_err(err_out, c"blob header is invalid".as_ptr());
            return;
        }
        let b0 = *blob;
        if ((b0 >> 4) & !(SIFT_F_TF | SIFT_F_POFF64)) != 0 {
            set_err(err_out, c"blob header is invalid".as_ptr());
            return;
        }
        let end = blob.add(len);
        let wtf = ((b0 >> 4) & SIFT_F_TF) != 0;
        let kind = sift_blob_kind(blob);
        if kind == SIFT_LIST {
            if ((b0 >> 4) & SIFT_F_POFF64) != 0 {
                set_err(err_out, c"blob header is invalid".as_ptr());
                return;
            }
            let ob = u32::from(*blob.add(1));
            if ob > SIFT_LIST_OB_MAX {
                set_err(err_out, c"LIST offset bits out of range".as_ptr());
                return;
            }
            let Some((nn, mut p)) = get_varint_n(blob.add(2), end) else {
                set_err(err_out, c"LIST header overruns the blob".as_ptr());
                return;
            };
            if nn > u64::from(u32::MAX) || (wtf && p >= end) {
                set_err(err_out, c"LIST header overruns the blob".as_ptr());
                return;
            }
            let n = nn as u32;
            cur_zero_head(c, ls_seek_fn, buf);
            (*c).u.ls.t = ptr::null();
            (*c).u.ls.n = n;
            (*c).u.ls.i = 0;
            (*c).u.ls.bi = 0;
            (*c).u.ls.bn = 0;
            (*c).u.ls.ck = 0;
            (*c).u.ls.cb.cnt = 0;
            if wtf {
                (*c).ub1 = u32::from(*p);
                p = p.add(1);
            }
            (*c).u.ls.p = p;
            (*c).u.ls.end = end;
            (*c).u.ls.lim = 1u64 << (32 + ob);
            (*c).u.ls.ob = ob;
            (*c).u.ls.w = sift_w_for(1u32 << ob);
            (*c).u.ls.prev = 0;
            if wtf {
                let mut prev = 0u64;
                let mut i = 0u32;
                while i < n {
                    let Some(b) =
                        read_ef_blk(p, end, (*c).u.ls.lim, prev, blk_cnt(n, i), true, err_out)
                    else {
                        return;
                    };
                    p = b.end;
                    prev = b.x0 + b.u - 1;
                    i += SIFT_LIST_BLOCK as u32;
                }
                if (end.offset_from(p) as usize) < (n as usize).div_ceil(2) {
                    set_err(err_out, c"LIST tf stream overruns the blob".as_ptr());
                    return;
                }
                (*c).tf = p;
            }
            return;
        }
        if kind != SIFT_GROUPED {
            set_err(err_out, c"blob kind is unknown".as_ptr());
            return;
        }
        if len < 12 {
            set_err(err_out, c"GROUPED header overruns the blob".as_ptr());
            return;
        }
        sift_rs_cur_grouped_init(c, blob, len, buf, None, gr_seek_fn, err_out);
    }
}

#[inline]
unsafe fn cur_zero_head(
    c: *mut SiftCur,
    seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    buf: *mut u8,
) {
    // SAFETY: zeros only the common header prefix before union `u`.
    unsafe {
        let head_len = core::mem::offset_of!(SiftCur, u);
        ptr::write_bytes(c.cast::<u8>(), 0, head_len);
        (*c).seek = seek_fn;
        (*c).buf = buf;
        (*c).ub1 = 255;
    }
}

/// Initializes a raw-tids cursor.
///
/// # Safety
/// `c` must be writable; `t[..n]` readable.
pub unsafe extern "C" fn sift_rs_cur_tids_init(
    c: *mut SiftCur,
    t: *const u64,
    n: u32,
    buf: *mut u8,
    ls_seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
) {
    let mut maxoff = 1u32;
    // SAFETY: `t[..n]` is readable.
    unsafe {
        for i in 0..n as usize {
            let off = tid_off(*t.add(i));
            if off > maxoff {
                maxoff = off;
            }
        }
        cur_zero_head(c, ls_seek_fn, buf);
        (*c).u.ls.t = t;
        (*c).u.ls.n = n;
        (*c).u.ls.i = 0;
        (*c).u.ls.bi = 0;
        (*c).u.ls.bn = 0;
        (*c).u.ls.ck = 0;
        (*c).u.ls.cb.cnt = 0;
        (*c).u.ls.w = sift_w_for(maxoff);
    }
}

/// Sorts `kid[..k]` ascending by `est[..k]` (insertion sort with binary search, matching `bitmap.c`).
///
/// # Safety
/// `kid` and `est` must have `k` elements.
pub unsafe extern "C" fn sift_rs_sort_and_kids(kid: *mut *mut SiftCur, est: *mut u64, k: c_int) {
    let ku = k.max(0) as usize;
    // SAFETY: `kid` and `est` have `ku` elements.
    unsafe {
        for i in 1..ku {
            let xk = *kid.add(i);
            let xe = *est.add(i);
            let mut lo = 0usize;
            let mut hi = i;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if *est.add(mid) > xe {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
            let shift = i - lo;
            if shift > 0 {
                ptr::copy(kid.add(lo), kid.add(lo + 1), shift);
                ptr::copy(est.add(lo), est.add(lo + 1), shift);
            }
            *kid.add(lo) = xk;
            *est.add(lo) = xe;
        }
    }
}

#[inline]
unsafe fn or_cur_gid(k: *const SiftCur) -> i64 {
    // SAFETY: `k` is valid.
    unsafe {
        match (*k).state {
            1 => i64::from((*k).g.gid),
            0 => -1,
            _ => i64::MAX,
        }
    }
}

/// Sifts down `hp[i]` in a min-heap of `n` cursors ordered by `or_cur_gid`.
///
/// # Safety
/// `hp[..n]` must hold valid `SiftCur` pointers and `i < n`.
pub unsafe extern "C" fn sift_rs_or_sift_down(hp: *mut *mut SiftCur, n: c_int, mut i: c_int) {
    let nu = n.max(0) as usize;
    let mut idx = i.max(0) as usize;
    // SAFETY: `hp[..nu]` are valid cursor pointers.
    unsafe {
        while idx * 2 + 1 < nu {
            let mut child = idx * 2 + 1;
            if child + 1 < nu && or_cur_gid(*hp.add(child + 1)) < or_cur_gid(*hp.add(child)) {
                child += 1;
            }
            if or_cur_gid(*hp.add(child)) >= or_cur_gid(*hp.add(idx)) {
                break;
            }
            ptr::swap(hp.add(idx), hp.add(child));
            idx = child;
            i = idx as c_int;
        }
    }
    let _ = i;
}

/// Builds a min-heap in `hp` of all non-exhausted cursors in `kid[..k]`, returning heap length.
///
/// # Safety
/// `hp` and `kid` must hold `k` cursor pointers.
pub unsafe extern "C" fn sift_rs_or_heap_build(
    hp: *mut *mut SiftCur,
    kid: *const *mut SiftCur,
    k: c_int,
) -> c_int {
    let mut n = 0usize;
    // SAFETY: `kid[..k]` and `hp[..k]` are valid.
    unsafe {
        for i in 0..k.max(0) as usize {
            let c = *kid.add(i);
            if (*c).state != 2 {
                *hp.add(n) = c;
                n += 1;
            }
        }
        let mut idx = n / 2;
        while idx > 0 {
            idx -= 1;
            sift_rs_or_sift_down(hp, n as c_int, idx as c_int);
        }
    }
    n as c_int
}

/// Merges all heap children at `mg` into `c->g` using `sift_k->or2`.
///
/// # Safety
/// `c` must be a valid OR cursor with `hp[..hlen]` valid.
pub unsafe extern "C" fn sift_rs_or_merge_at(c: *mut SiftCur, mg: u32, hlen: c_int) {
    // SAFETY: `c` is a valid OR cursor.
    unsafe {
        let kid = (*c).u.op.hp;
        let hlen_u = hlen.max(0) as usize;
        let mut acc: *const SiftGrp = ptr::null();
        let mut nb = 0usize;
        let mut stk = [0usize; 40];
        let mut nstk = 0usize;
        let mut i = 0usize;
        let or2 = active_kernels().or2;
        loop {
            if i < hlen_u && (**kid.add(i)).state == 1 && (**kid.add(i)).g.gid == mg {
                let k = *kid.add(i);
                if acc.is_null() {
                    acc = &(*k).g;
                } else {
                    let dst = (*c).buf.add((nb & 1) * super::SIFT_GRP_BYTES);
                    nb += 1;
                    or2(acc, &(*k).g, &mut (*c).g, dst);
                    acc = &(*c).g;
                }
                if 2 * i + 2 < hlen_u {
                    stk[nstk] = 2 * i + 2;
                    nstk += 1;
                }
                i = 2 * i + 1;
            } else if nstk != 0 {
                nstk -= 1;
                i = stk[nstk];
            } else {
                break;
            }
        }
        if !acc.is_null() && !ptr::eq(acc, &(*c).g) {
            (*c).g = *acc;
        }
        (*c).state = 1;
    }
}

/// Checks if a GROUPED cursor has a peekable page mask at `c->gr.pi` and outputs `(lo + skip)` if so.
///
/// # Safety
/// `c` must be a valid GROUPED cursor; `off_out` writable.
pub unsafe extern "C" fn sift_rs_gr_peek_off(c: *const SiftCur, off_out: *mut u64) -> c_int {
    // SAFETY: `c` is a valid GROUPED cursor.
    unsafe {
        let cr = &*c;
        let i = cr.u.gr.pi - cr.u.gr.first;
        let key = *cr.u.gr.key.add(i as usize);
        let lo = gr_poff(cr, i);
        let hi = gr_poff(cr, i + 1);
        let skip = if (key & 0xff) >= PACKED_TYPE {
            1u64
        } else if (key & 0x80) == 0 {
            0u64
        } else {
            return 0;
        };
        if lo > hi || hi > cr.u.gr.plen || hi - lo < skip + 32 {
            return 0;
        }
        *off_out = lo + skip;
        1
    }
}
