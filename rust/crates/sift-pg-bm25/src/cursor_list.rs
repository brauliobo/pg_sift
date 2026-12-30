use super::blob::{sift_blob_kind, sift_w_for};
use super::cursor::{GroupBuilder, cur_ended, cur_found, gallop_tid, gr_poff, set_err};
use super::{
    EfBlk, PACKED_TYPE, SIFT_F_POFF64, SIFT_F_TF, SIFT_GROUP_PAGES, SIFT_GROUP_SHIFT, SIFT_GROUPED,
    SIFT_LIST, SIFT_LIST_BLOCK, SIFT_LIST_OB_MAX, SIFT_LIST_SLICE, SiftCur, active_kernels,
    blk_cnt, ef_highs, ef_l, ef_lows, get_varint_n, get_varint_padded, ld_upto8, ld32, sift_tid,
    tid_blk, tid_gid, tid_off,
};
use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_pg_core::bm25::simd::SiftGrp;
unsafe fn ef_hdr(
    p: *const u8,
    end: *const u8,
    lim: u64,
    prev: u64,
    cnt: u32,
    chk: bool,
    b: &mut EfBlk,
) -> Result<(), *const c_char> {
    unsafe {
        let (d, p1) = get_varint_padded(p)?;
        let (u1, p2) = get_varint_padded(p1)?;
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
            let rem = end.offset_from(p2) as usize;
            if rem < lows + highs {
                return Err(c"LIST block overruns the blob".as_ptr());
            }
        }
        b.lows = p2;
        b.highs = p2.add(lows);
        b.end = b.highs.add(highs);
        Ok(())
    }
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
    unsafe {
        let l = b.l;
        let mask = (1u64 << l) - 1;
        let omask = (1u64 << ob) - 1;
        let nw = (b.end.offset_from(b.highs) as usize).div_ceil(8);
        let out_sl = opt_slice_mut(out, m as usize);
        let mut n = 0u32;
        let start_wi = (pos / 64) as usize;
        for wi in start_wi..nw {
            if n >= m || k >= b.cnt {
                break;
            }
            let mut w = ld_upto8(b.highs.add(8 * wi), b.end);
            if wi == start_wi {
                w &= !0u64 << (pos % 64);
            }
            while w != 0 && n < m && k < b.cnt {
                let bit = (64 * wi) as u64 + u64::from(w.trailing_zeros());
                let lp = u64::from(k) * u64::from(l);
                let lo = (ld_upto8(b.lows.add((lp >> 3) as usize), b.highs) >> (lp & 7)) & mask;
                let x = b.x0 + (((bit - u64::from(k)) << l) | lo);
                out_sl[n as usize] = sift_tid((x >> ob) as u32, ((x & omask) + 1) as u32);
                *next = bit + 1;
                w &= w - 1;
                k += 1;
                n += 1;
            }
        }
        n
    }
}
unsafe fn ef_decode(b: &EfBlk, ob: u32, out: *mut u64) -> Result<(), *const c_char> {
    let mut next = 0u64;
    if unsafe { ef_slice(b, ob, 0, 0, b.cnt, out, &mut next) } != b.cnt {
        return Err(c"LIST block high bits do not count its postings".as_ptr());
    }
    Ok(())
}
unsafe fn ef_rank(b: &EfBlk, h: u64) -> (u32, u64) {
    unsafe {
        let mut pos = 0u64;
        let ones = (active_kernels().ef_rank)(b.highs, b.end, h, &mut pos);
        let nbits_total = 64 * ((b.end.offset_from(b.highs) as u64).div_ceil(8));
        let k = if pos == nbits_total || ones > u64::from(b.cnt) {
            b.cnt
        } else {
            ones as u32
        };
        (k, pos)
    }
}
fn ls_slice(ls: &mut super::SiftCurLs, target: u32) -> Result<(), *const c_char> {
    unsafe {
        let (b, mut k, mut pos) = (ls.cb, ls.ck, ls.cpos);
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
fn ls_at(
    ls: &mut super::SiftCurLs,
    no_tf: bool,
    i: &mut u32,
    target: u32,
) -> Result<u64, *const c_char> {
    unsafe {
        if !ls.t.is_null() {
            return Ok(opt_slice(ls.t, ls.n as usize)[*i as usize]);
        }
        while *i >= ls.bi + ls.bn {
            let mut start = ls.bi + ls.bn;
            if ls.ck < ls.cb.cnt {
                start = ls.cstart + ls.ck;
            } else if start >= ls.n {
                return Ok(u64::MAX);
            } else {
                let mut cb = ls.cb;
                ef_hdr(
                    ls.p,
                    ls.end,
                    ls.lim,
                    ls.prev,
                    blk_cnt(ls.n, start),
                    no_tf,
                    &mut cb,
                )?;
                ls.cb = cb;
                ls.p = cb.end;
                ls.prev = cb.x0 + cb.u - 1;
                ls.cstart = start;
                ls.ck = 0;
                ls.cpos = 0;
                ls.cw = SIFT_LIST_SLICE;
            }
            let last_gid = ((ls.cb.x0 + ls.cb.u - 1) >> ls.ob) >> SIFT_GROUP_SHIFT;
            if *i <= start && last_gid < u64::from(target) {
                ls.ck = ls.cb.cnt;
                ls.bi = ls.cstart + ls.cb.cnt;
                ls.bn = 0;
                *i = ls.bi;
                if *i >= ls.n {
                    return Ok(u64::MAX);
                }
                continue;
            }
            ls_slice(ls, target)?;
            if *i < ls.bi {
                *i = ls.bi;
            }
        }
        Ok(ls.blk[(*i - ls.bi) as usize])
    }
}
pub unsafe fn sift_rs_ls_seek(
    c: *mut SiftCur,
    target: u32,
    err_out: &mut *const c_char,
) -> *const SiftGrp {
    unsafe {
        let c = &mut *c;
        set_err(err_out, ptr::null());
        if c.state == 2 {
            return ptr::null();
        }
        if c.state == 1 && c.g.gid >= target {
            return &c.g;
        }
        let no_tf = c.tf.is_null();
        let buf = c.buf;
        let ls = &mut c.u.ls;
        let (mut i, n) = (ls.i, ls.n);
        if !ls.t.is_null() {
            i = gallop_tid(ls.t, n, i, target);
        }
        let mut next_tid_at = |ls: &mut _, i: &mut u32| -> Option<u64> {
            match ls_at(ls, no_tf, i, target) {
                Ok(v) => Some(v),
                Err(msg) => {
                    set_err(err_out, msg);
                    None
                }
            }
        };
        loop {
            if i >= n {
                break;
            }
            let Some(tid) = next_tid_at(ls, &mut i) else {
                return ptr::null();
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
        let Some(first_tid) = next_tid_at(ls, &mut i) else {
            return ptr::null();
        };
        let gid = tid_gid(first_tid);
        let mut b = GroupBuilder::new(ls.w, buf);
        loop {
            let is_raw = !ls.t.is_null();
            let (t_sl, o, end) = if is_raw {
                (opt_slice(ls.t, n as usize), 0u32, n)
            } else {
                (&ls.blk[..ls.bn as usize], ls.bi, ls.bi + ls.bn)
            };
            for idx in i..end {
                let x = t_sl[(idx - o) as usize];
                if tid_gid(x) != gid {
                    break;
                }
                let pg = tid_blk(x) & (SIFT_GROUP_PAGES as u32 - 1);
                let off = tid_off(x) - 1;
                if let Err(msg) = b.add(pg, off) {
                    set_err(err_out, msg);
                    return ptr::null();
                }
                i = idx + 1;
            }
            if i < end || i == n {
                break;
            }
            let Some(next_tid) = next_tid_at(ls, &mut i) else {
                return ptr::null();
            };
            if tid_gid(next_tid) != gid {
                break;
            }
        }
        b.flush();
        ls.i = i;
        cur_found(c, gid, b.w, b.pages, buf, base, i - base)
    }
}
pub unsafe fn sift_rs_cur_gids(c: *mut SiftCur, out: *mut u32, err_out: &mut *const c_char) -> u32 {
    unsafe {
        let c = &mut *c;
        set_err(err_out, ptr::null());
        let (mut ng, n) = (0u32, c.u.ls.n);
        let mut last = u32::MAX;
        let mut blk = [0u64; SIFT_LIST_BLOCK];
        let t = c.u.ls.t;
        let t_sl = if t.is_null() {
            &[]
        } else {
            opt_slice(t, n as usize)
        };
        let no_tf = c.tf.is_null();
        let ls = &mut c.u.ls;
        for i in (0..n).step_by(SIFT_LIST_BLOCK) {
            let cnt = blk_cnt(n, i);
            let src: &[u64] = if t.is_null() {
                let Some(b) = read_ef_blk(ls.p, ls.end, ls.lim, ls.prev, cnt, no_tf, err_out)
                else {
                    return 0;
                };
                ls.p = b.end;
                ls.prev = b.x0 + b.u - 1;
                if let Err(msg) = ef_decode(&b, ls.ob, blk.as_mut_ptr()) {
                    set_err(err_out, msg);
                    return 0;
                }
                &blk[..cnt as usize]
            } else {
                &t_sl[i as usize..(i + cnt) as usize]
            };
            for &x in src {
                let gid = tid_gid(x);
                if gid != last {
                    *out.add(ng as usize) = gid;
                    ng += 1;
                    last = gid;
                }
            }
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
    err_out: &mut *const c_char,
) -> Option<EfBlk> {
    unsafe {
        let mut b = EfBlk {
            x0: 0,
            u: 0,
            cnt: 0,
            l: 0,
            lows: ptr::null(),
            highs: ptr::null(),
            end: ptr::null(),
        };
        if let Err(msg) = ef_hdr(p, end, lim, prev, cnt, no_tf, &mut b) {
            set_err(err_out, msg);
            None
        } else {
            Some(b)
        }
    }
}
pub unsafe fn sift_rs_cur_gid_span(
    c: *const SiftCur,
    lo: &mut u32,
    hi: &mut u32,
    err_out: &mut *const c_char,
) {
    unsafe {
        let c = &*c;
        set_err(err_out, ptr::null());
        let n = c.u.ls.n;
        if !c.u.ls.t.is_null() {
            let ts = opt_slice(c.u.ls.t, n as usize);
            *lo = tid_gid(ts[0]);
            *hi = tid_gid(ts[(n - 1) as usize]);
            return;
        }
        let (mut p, mut prev) = (c.u.ls.p, c.u.ls.prev);
        let mut first = 0u64;
        for i in (0..n).step_by(SIFT_LIST_BLOCK) {
            let Some(b) = read_ef_blk(
                p,
                c.u.ls.end,
                c.u.ls.lim,
                prev,
                blk_cnt(n, i),
                c.tf.is_null(),
                err_out,
            ) else {
                return;
            };
            if i == 0 {
                first = b.x0;
            }
            p = b.end;
            prev = b.x0 + b.u - 1;
        }
        *lo = ((first >> c.u.ls.ob) >> SIFT_GROUP_SHIFT) as u32;
        *hi = ((prev >> c.u.ls.ob) >> SIFT_GROUP_SHIFT) as u32;
    }
}
pub unsafe fn sift_rs_cur_grouped_init(
    c: *mut SiftCur,
    blob: *const u8,
    len: usize,
    buf: *mut u8,
    read: Option<unsafe extern "C" fn(*mut SiftCur, u64, u32) -> *const u8>,
    gr_seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    err_out: &mut *const c_char,
) {
    unsafe {
        let c = &mut *c;
        set_err(err_out, ptr::null());
        let blob_sl = opt_slice(blob, len);
        let b0 = blob_sl[0];
        let wtf = ((b0 >> 4) & SIFT_F_TF) != 0;
        let p64 = ((b0 >> 4) & SIFT_F_POFF64) != 0;
        let n = u64::from(ld32(blob_sl[4..].as_ptr()));
        let ng = u64::from(ld32(blob_sl[8..].as_ptr()));
        let tables = sift_bm25::bitmap::grouped_table_bytes(ng as u32, p64) as u64;
        if ng > n {
            set_err(err_out, c"GROUPED group count is out of range".as_ptr());
            return;
        }
        if tables > len as u64 {
            set_err(err_out, c"GROUPED tables overrun the blob".as_ptr());
            return;
        }
        cur_zero_head(c, gr_seek_fn, buf);
        c.group_read = read;
        c.cur_kind = 1;
        c.u.gr.ng = ng as u32;
        c.u.gr.total = n as u32;
        c.u.gr.plen = 0;
        c.u.gr.locate = None;
        c.u.gr.i = 0;
        c.u.gr.first = 0;
        c.u.gr.poff_is_64 = u8::from(p64);
        let key_ptr = blob_sl[12..].as_ptr().cast::<u32>();
        c.u.gr.key = key_ptr;
        if p64 {
            let base_ptr = key_ptr.add(ng as usize);
            c.u.gr.base = base_ptr;
            c.u.gr.poff64 = base_ptr.add(ng as usize + 1).cast::<u8>();
            c.u.gr.poff = ptr::null();
        } else {
            let poff_ptr = key_ptr.add(ng as usize);
            c.u.gr.poff = poff_ptr;
            c.u.gr.base = poff_ptr.add(ng as usize + 1);
            c.u.gr.poff64 = ptr::null();
        }
        c.u.gr.payload = if read.is_some() {
            ptr::null()
        } else {
            blob_sl[tables as usize..].as_ptr()
        };
        let plen = gr_poff(c, ng as u32);
        if plen > (len as u64) - tables
            || (wtf && (len as u64) - tables - plen < 9 * ng + n.div_ceil(2))
        {
            set_err(err_out, c"GROUPED payload overruns the blob".as_ptr());
            return;
        }
        let bases = opt_slice(c.u.gr.base, ng as usize + 1);
        if gr_poff(c, 0) != 0 || bases[0] != 0 || u64::from(bases[ng as usize]) != n {
            set_err(
                err_out,
                c"GROUPED offsets do not start at zero and end at the count".as_ptr(),
            );
            return;
        }
        c.u.gr.plen = plen;
        if wtf {
            let tail = &blob_sl[(tables + plen) as usize..];
            c.ub = tail.as_ptr();
            c.blk = tail[ng as usize..].as_ptr();
            c.tf = tail[9 * ng as usize..].as_ptr();
        }
    }
}
pub unsafe fn sift_rs_cur_blob_init(
    c: *mut SiftCur,
    blob: *const u8,
    len: usize,
    buf: *mut u8,
    ls_seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    gr_seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    err_out: &mut *const c_char,
) {
    unsafe {
        set_err(err_out, ptr::null());
        if len < 3 {
            set_err(err_out, c"blob header is invalid".as_ptr());
            return;
        }
        let blob_sl = opt_slice(blob, len);
        let b0 = blob_sl[0];
        if ((b0 >> 4) & !(SIFT_F_TF | SIFT_F_POFF64)) != 0 {
            set_err(err_out, c"blob header is invalid".as_ptr());
            return;
        }
        let end = blob_sl.as_ptr_range().end;
        let wtf = ((b0 >> 4) & SIFT_F_TF) != 0;
        let kind = sift_blob_kind(blob);
        if kind == SIFT_LIST {
            if ((b0 >> 4) & SIFT_F_POFF64) != 0 {
                set_err(err_out, c"blob header is invalid".as_ptr());
                return;
            }
            let ob = u32::from(blob_sl[1]);
            if ob > SIFT_LIST_OB_MAX {
                set_err(err_out, c"LIST offset bits out of range".as_ptr());
                return;
            }
            let Some((nn, mut p)) = get_varint_n(blob_sl[2..].as_ptr(), end) else {
                set_err(err_out, c"LIST header overruns the blob".as_ptr());
                return;
            };
            if nn > u64::from(u32::MAX) || (wtf && p >= end) {
                set_err(err_out, c"LIST header overruns the blob".as_ptr());
                return;
            }
            let c = &mut *c;
            let n = nn as u32;
            cur_zero_head(c, ls_seek_fn, buf);
            c.u.ls.t = ptr::null();
            c.u.ls.n = n;
            c.u.ls.i = 0;
            c.u.ls.bi = 0;
            c.u.ls.bn = 0;
            c.u.ls.ck = 0;
            c.u.ls.cb.cnt = 0;
            if wtf {
                c.ub1 = u32::from(*p);
                p = p.add(1);
            }
            c.u.ls.p = p;
            c.u.ls.end = end;
            c.u.ls.lim = 1u64 << (32 + ob);
            c.u.ls.ob = ob;
            c.u.ls.w = sift_w_for(1u32 << ob);
            c.u.ls.prev = 0;
            if wtf {
                let mut prev = 0u64;
                for i in (0..n).step_by(SIFT_LIST_BLOCK) {
                    let Some(b) =
                        read_ef_blk(p, end, c.u.ls.lim, prev, blk_cnt(n, i), true, err_out)
                    else {
                        return;
                    };
                    p = b.end;
                    prev = b.x0 + b.u - 1;
                }
                if (end.offset_from(p) as usize) < (n as usize).div_ceil(2) {
                    set_err(err_out, c"LIST tf stream overruns the blob".as_ptr());
                    return;
                }
                c.tf = p;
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
    c: &mut SiftCur,
    seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    buf: *mut u8,
) {
    unsafe {
        let head_len = core::mem::offset_of!(SiftCur, u);
        opt_slice_mut((c as *mut SiftCur).cast::<u8>(), head_len).fill(0);
        c.seek = seek_fn;
        c.buf = buf;
        c.ub1 = 255;
    }
}
pub unsafe fn sift_rs_cur_tids_init(
    c: *mut SiftCur,
    t: *const u64,
    n: u32,
    buf: *mut u8,
    ls_seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
) {
    let mut maxoff = 1u32;
    unsafe {
        for &tid in opt_slice(t, n as usize) {
            let off = tid_off(tid);
            if off > maxoff {
                maxoff = off;
            }
        }
        let c = &mut *c;
        cur_zero_head(c, ls_seek_fn, buf);
        c.u.ls.t = t;
        c.u.ls.n = n;
        c.u.ls.i = 0;
        c.u.ls.bi = 0;
        c.u.ls.bn = 0;
        c.u.ls.ck = 0;
        c.u.ls.cb.cnt = 0;
        c.u.ls.w = sift_w_for(maxoff);
    }
}
pub fn sift_rs_sort_and_kids(kid: &mut [*mut SiftCur], est: &mut [u64], k: c_int) {
    let ku = k.max(0) as usize;
    let (kids, estimates) = (kid, est);
    for i in 1..ku {
        let pos = estimates[..i].partition_point(|&e| e <= estimates[i]);
        if pos < i {
            kids[pos..=i].rotate_right(1);
            estimates[pos..=i].rotate_right(1);
        }
    }
}
#[inline]
fn or_cur_gid(k: &SiftCur) -> i64 {
    match k.state {
        1 => i64::from(k.g.gid),
        0 => -1,
        _ => i64::MAX,
    }
}
unsafe fn sift_down(heap: &mut [*mut SiftCur], mut idx: usize) {
    let gid = |p: *mut SiftCur| or_cur_gid(unsafe { &*p });
    loop {
        let mut child = idx * 2 + 1;
        if child >= heap.len() {
            break;
        }
        if child + 1 < heap.len() && gid(heap[child + 1]) < gid(heap[child]) {
            child += 1;
        }
        if gid(heap[child]) >= gid(heap[idx]) {
            break;
        }
        heap.swap(idx, child);
        idx = child;
    }
}
pub unsafe fn sift_rs_or_sift_down(hp: *mut *mut SiftCur, n: c_int, i: c_int) {
    unsafe { sift_down(opt_slice_mut(hp, n.max(0) as usize), i.max(0) as usize) }
}
pub unsafe fn sift_rs_or_heap_build(
    hp: *mut *mut SiftCur,
    kid: *const *mut SiftCur,
    k: c_int,
) -> c_int {
    let mut n = 0usize;
    unsafe {
        let ku = k.max(0) as usize;
        let hp_sl = opt_slice_mut(hp, ku);
        for &c in opt_slice(kid, ku) {
            if (&*c).state != 2 {
                hp_sl[n] = c;
                n += 1;
            }
        }
        let heap = &mut hp_sl[..n];
        for idx in (0..n / 2).rev() {
            sift_down(heap, idx);
        }
    }
    n as i32
}
pub unsafe fn sift_rs_or_merge_at(c: *mut SiftCur, mg: u32, hlen: c_int) {
    unsafe {
        let c = &mut *c;
        let hlen_u = hlen.max(0) as usize;
        let kids = opt_slice(c.u.op.hp, hlen_u);
        let mut acc: *const SiftGrp = ptr::null();
        let mut nb = 0usize;
        let mut stk = [0usize; 40];
        let (mut nstk, mut i) = (0usize, 0usize);
        let or2 = active_kernels().or2;
        loop {
            if i < hlen_u {
                let k = &*kids[i];
                if k.state == 1 && k.g.gid == mg {
                    if acc.is_null() {
                        acc = &k.g;
                    } else {
                        let dst = c.buf.add((nb & 1) * super::SIFT_GRP_BYTES);
                        nb += 1;
                        or2(acc, &k.g, &mut c.g, dst);
                        acc = &c.g;
                    }
                    if 2 * i + 2 < hlen_u {
                        stk[nstk] = 2 * i + 2;
                        nstk += 1;
                    }
                    i = 2 * i + 1;
                    continue;
                }
            }
            if nstk != 0 {
                nstk -= 1;
                i = stk[nstk];
            } else {
                break;
            }
        }
        if !acc.is_null() && !ptr::eq(acc, &c.g) {
            c.g = *acc;
        }
        c.state = 1;
    }
}
pub unsafe fn sift_rs_gr_peek_off(cr: &SiftCur, off_out: &mut u64) -> c_int {
    unsafe {
        let i = cr.u.gr.pi - cr.u.gr.first;
        let key = opt_slice(cr.u.gr.key, (i + 1) as usize)[i as usize];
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
