//! C-ABI FFI replacement for `sift_cur` source cursors, operator helpers,
//! heap management, and blob cursor initialization previously in `src/bm25/bitmap/bitmap.c`.
//!
//! Zero `longjmp` through Rust frames: any potentially-longjmping host callback
//! (`c->gr.locate`, `c->group_read`, `c->group_peek`, custom `c->seek`, or
//! `sift_codec_corrupt`) is executed strictly on the C stack by `src/bm25/bridge/bitmap.c`.

use core::ffi::c_char;
use core::ptr;

use sift_pg_core::bm25_simd::SiftGrp;

use super::{
    PACKED_TYPE, SIFT_GROUP_PAGES, SIFT_GROUP_SHIFT, SiftCur, active_kernels, group_width_ok,
    ld64u, packed_bytes, packed_w_of, sift_stn,
};

const GALLOP_SCAN_MIN: u32 = 8;
const GALLOP_SCAN_MAX: u32 = 64;

#[inline]
pub(crate) const fn grouped_table_bytes(ng: u64, poff64: bool) -> u64 {
    if poff64 {
        24 + 16 * ng
    } else {
        12 + 4 * (3 * ng + 2)
    }
}

#[inline]
pub(crate) unsafe fn set_err(err_out: *mut *const c_char, msg: *const c_char) {
    if !err_out.is_null() {
        // SAFETY: caller passes a valid writable `err_out` pointer.
        unsafe { *err_out = msg };
    }
}

#[inline]
fn keys_below(key: &[u32], v: u32) -> u32 {
    let mut c = 0u32;
    for &x in key {
        c += u32::from(x < v);
    }
    c
}

unsafe fn gallop_sorted<T: Copy + Ord>(
    arr: *const T,
    n: u32,
    i: u32,
    target: T,
    fast_below: impl FnOnce(*const T, u32) -> u32,
) -> u32 {
    let mut step = 1u32;
    let mut lo = i;
    let mut hi = i;
    // SAFETY: `arr[..n]` is readable; `hi < n` checked before dereference.
    unsafe {
        while hi < n && *arr.add(hi as usize) < target {
            lo = hi + 1;
            hi = hi.saturating_add(step);
            step = step.saturating_mul(2);
        }
        if hi > n {
            hi = n;
        }
        while hi - lo > GALLOP_SCAN_MAX {
            let mid = lo + (hi - lo) / 2;
            if *arr.add(mid as usize) < target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if hi - lo > GALLOP_SCAN_MIN {
            return lo + fast_below(arr.add(lo as usize), hi - lo);
        }
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if *arr.add(mid as usize) < target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
    }
    lo
}

/// Galloping binary search over sorted `u32` keys (`key[..n]`) starting at `i`.
///
/// # Safety
/// `key` must point to `n` readable `u32` entries.
pub unsafe extern "C" fn sift_rs_gallop32(key: *const u32, n: u32, i: u32, v: u64) -> u32 {
    if v > u64::from(u32::MAX) {
        return n;
    }
    let t = v as u32;
    // SAFETY: `key[..n]` is readable.
    unsafe {
        gallop_sorted(key, n, i, t, |p, len| {
            keys_below(core::slice::from_raw_parts(p, len as usize), t)
        })
    }
}

pub(crate) unsafe fn gallop_tid(t: *const u64, n: u32, i: u32, gid: u32) -> u32 {
    let lim = u64::from(gid) << (16 + SIFT_GROUP_SHIFT);
    // SAFETY: `t[..n]` is readable.
    unsafe {
        gallop_sorted(t, n, i, lim, |p, len| {
            (active_kernels().tids_below)(p, len, lim)
        })
    }
}

pub(crate) struct GroupBuilder {
    pub(crate) pages: [u64; 4],
    cur: u64,
    r: u32,
    last: u32,
    pub(crate) w: u32,
    off: *mut u8,
}

impl GroupBuilder {
    pub(crate) fn new(w: u32, off: *mut u8) -> Self {
        Self {
            pages: [0; 4],
            cur: 0,
            r: 0,
            last: u32::MAX,
            w,
            off,
        }
    }

    #[inline]
    pub(crate) unsafe fn flush(&mut self) {
        if self.w <= 8 && self.last != u32::MAX {
            // SAFETY: `self.off` has `SIFT_GRP_BYTES` writable bytes.
            unsafe {
                sift_stn(
                    self.off.add(((self.r - 1) * self.w) as usize),
                    self.w,
                    self.cur,
                );
            }
        }
    }

    #[inline]
    pub(crate) unsafe fn add(&mut self, pg: u32, o: u32) -> Result<(), *const c_char> {
        if pg != self.last {
            if self.last != u32::MAX && pg < self.last {
                return Err(c"postings of a group are not in page order".as_ptr());
            }
            // SAFETY: flushes previous page if narrow.
            unsafe { self.flush() };
            self.cur = 0;
            self.r += 1;
            self.last = pg;
            self.pages[(pg >> 6) as usize] |= 1u64 << (pg & 63);
            if self.w > 8 {
                // SAFETY: `self.off` has `SIFT_GRP_BYTES` writable bytes.
                unsafe {
                    ptr::write_bytes(
                        self.off.add(((self.r - 1) * self.w) as usize),
                        0,
                        self.w as usize,
                    );
                }
            }
        }
        if self.w <= 8 {
            self.cur |= 1u64 << o;
        } else {
            // SAFETY: `self.off` has `SIFT_GRP_BYTES` writable bytes.
            unsafe {
                let dst = self.off.add(((self.r - 1) * self.w + (o >> 3)) as usize);
                *dst |= 1u8 << (o & 7);
            }
        }
        Ok(())
    }
}

#[inline]
pub(crate) unsafe fn cur_found(
    c: *mut SiftCur,
    gid: u32,
    w: u32,
    pages: [u64; 4],
    off: *const u8,
    base: u32,
    n: u32,
) -> *const SiftGrp {
    // SAFETY: `c` is valid and writable.
    unsafe {
        (*c).g = SiftGrp {
            gid,
            w,
            base,
            n,
            pages,
            off,
        };
        (*c).state = 1;
        &(*c).g
    }
}

#[inline]
pub(crate) unsafe fn cur_ended(c: *mut SiftCur) -> *const SiftGrp {
    // SAFETY: `c` is valid and writable.
    unsafe { (*c).state = 2 };
    ptr::null()
}

#[inline]
unsafe fn next_set(bits: *const u8, mut from: u32, n: u32) -> u32 {
    while from < n {
        // SAFETY: blob is followed by SIFT_KERN_PAD zero bytes.
        let x = unsafe { ld64u(bits.add((from >> 3) as usize)) } >> (from & 7);
        if x != 0 {
            let pos = from + x.trailing_zeros();
            return if pos < n { pos } else { n };
        }
        from += 64 - (from & 7);
    }
    n
}

#[inline]
pub(crate) unsafe fn gr_poff(c: &SiftCur, i: u32) -> u64 {
    // SAFETY: caller guarantees `c` is a GROUPED cursor and `i <= ng`.
    unsafe {
        if c.u.gr.poff_is_64 != 0 {
            ld64u(c.u.gr.poff64.add((i as usize) * 8))
        } else {
            u64::from(*c.u.gr.poff.add(i as usize))
        }
    }
}

unsafe fn packed_decode(
    c: *mut SiftCur,
    gid: u32,
    w: u32,
    p: *const u8,
    len: u32,
    base: u32,
    n: u32,
    err_out: *mut *const c_char,
) -> *const SiftGrp {
    let ob = if len != 0 {
        // SAFETY: `len > 0` and `p` is readable.
        u32::from(unsafe { *p })
    } else {
        0
    };
    if len < 33 || ob == 0 || ob > 8 * w || ob > 16 || (len as usize) != packed_bytes(n, ob) {
        // SAFETY: `err_out` is writable.
        unsafe { set_err(err_out, c"GROUPED packed group has the wrong size".as_ptr()) };
        return ptr::null();
    }
    let olim = 8 * w;
    let omask = (1u64 << ob) - 1;
    let mut pages = [0u64; 4];
    // SAFETY: `p[1..33]` is readable.
    unsafe { ptr::copy_nonoverlapping(p.add(1), pages.as_mut_ptr().cast::<u8>(), 32) };
    // SAFETY: offsets and last-bits slices lie inside padded group payload.
    let (offs, last) = unsafe {
        let offs = p.add(33);
        let last = offs.add((((u64::from(n) * u64::from(ob)) + 7) >> 3) as usize);
        (offs, last)
    };
    // SAFETY: `c` is valid and `c->buf` has `SIFT_GRP_BYTES`.
    let mut row = unsafe { (*c).buf };
    let mut k = 0u32;
    let mut bit = 0u64;
    let mut bad = false;
    for &pword in &pages {
        let mut m = pword;
        while m != 0 {
            // SAFETY: `last` is readable up to `n` bits + padding.
            let e = unsafe { next_set(last, k, n) };
            if k >= n {
                // SAFETY: `err_out` is writable.
                unsafe {
                    set_err(
                        err_out,
                        c"GROUPED packed group has more pages than postings".as_ptr(),
                    );
                }
                return ptr::null();
            }
            if w <= 8 {
                let mut cur = 0u64;
                while k <= e && k < n {
                    // SAFETY: `offs` is readable with trailing padding.
                    let o = ((unsafe { ld64u(offs.add((bit >> 3) as usize)) } >> (bit & 7)) & omask)
                        as u32;
                    bad |= o >= olim;
                    cur |= 1u64 << (o & 63);
                    k += 1;
                    bit += u64::from(ob);
                }
                // SAFETY: `row[..w]` is within `c->buf`.
                unsafe { sift_stn(row, w, cur) };
            } else {
                // SAFETY: `row[..w]` is within `c->buf`.
                unsafe { ptr::write_bytes(row, 0, w as usize) };
                while k <= e && k < n {
                    // SAFETY: `offs` is readable with trailing padding.
                    let o = ((unsafe { ld64u(offs.add((bit >> 3) as usize)) } >> (bit & 7)) & omask)
                        as u32;
                    bad |= o >= olim;
                    if o < olim {
                        // SAFETY: `o < olim = 8 * w`, so `(o & 511) >> 3 < w`.
                        unsafe {
                            let dst = row.add(((o & 511) >> 3) as usize);
                            *dst |= 1u8 << (o & 7);
                        }
                    }
                    k += 1;
                    bit += u64::from(ob);
                }
            }
            // SAFETY: advancing by `w` within `c->buf`.
            row = unsafe { row.add(w as usize) };
            m &= m - 1;
        }
    }
    if bad || k != n {
        // SAFETY: `err_out` is writable.
        unsafe {
            set_err(
                err_out,
                c"GROUPED packed group does not match its page mask".as_ptr(),
            );
        }
        return ptr::null();
    }
    // SAFETY: `c` is valid and `c->buf` holds the decoded rows.
    unsafe { cur_found(c, gid, w, pages, (*c).buf, base, n) }
}

/// Validates the located GROUPED group at `c->gr.i` and returns its payload `(lo, len)`.
/// Returns `true` on success; on corruption sets `*err_out` and returns `false`.
///
/// # Safety
/// `c` must be a valid GROUPED cursor with `c->gr.i < c->gr.ng`; output pointers must be writable.
pub unsafe extern "C" fn sift_rs_gr_prep_read(
    c: *const SiftCur,
    lo_out: *mut u64,
    len_out: *mut u32,
    err_out: *mut *const c_char,
) -> bool {
    // SAFETY: `err_out` is writable.
    unsafe { set_err(err_out, ptr::null()) };
    // SAFETY: `c` is a valid GROUPED cursor.
    let cr = unsafe { &*c };
    // SAFETY: `cr` is a GROUPED cursor.
    let (i, key, base, bnext, lo, hi, plen, total) = unsafe {
        let i = cr.u.gr.i - cr.u.gr.first;
        let key = *cr.u.gr.key.add(i as usize);
        let base = *cr.u.gr.base.add(i as usize);
        let bnext = *cr.u.gr.base.add((i + 1) as usize);
        let lo = gr_poff(cr, i);
        let hi = gr_poff(cr, i + 1);
        (i, key, base, bnext, lo, hi, cr.u.gr.plen, cr.u.gr.total)
    };
    let _ = i;
    let packed = (key & 0xff) >= PACKED_TYPE;
    let w = if packed { packed_w_of(key) } else { key & 0x7f };
    if !group_width_ok(w)
        || lo >= hi
        || hi > plen
        || hi - lo > u64::from(u32::MAX)
        || bnext <= base
        || bnext > total
    {
        // SAFETY: `err_out` is writable.
        unsafe { set_err(err_out, c"GROUPED group extents are out of order".as_ptr()) };
        return false;
    }
    // SAFETY: output pointers are writable.
    unsafe {
        *lo_out = lo;
        *len_out = (hi - lo) as u32;
    }
    true
}

/// Decodes a GROUPED group payload `p[..len]` at `c->gr.i` into `c->g`.
///
/// # Safety
/// `c` must be a valid GROUPED cursor with validated `c->gr.i`; `p` must have `len` readable bytes (+ padding).
pub unsafe extern "C" fn sift_rs_gr_decode(
    c: *mut SiftCur,
    p: *const u8,
    len: u32,
    err_out: *mut *const c_char,
) -> *const SiftGrp {
    // SAFETY: `err_out` is writable.
    unsafe { set_err(err_out, ptr::null()) };
    // SAFETY: `c` is a valid GROUPED cursor.
    let (key, base, n) = unsafe {
        let i = (*c).u.gr.i - (*c).u.gr.first;
        let key = *(*c).u.gr.key.add(i as usize);
        let base = *(*c).u.gr.base.add(i as usize);
        let n = *(*c).u.gr.base.add((i + 1) as usize) - base;
        (key, base, n)
    };
    let packed = (key & 0xff) >= PACKED_TYPE;
    let w = if packed { packed_w_of(key) } else { key & 0x7f };
    if packed {
        // SAFETY: `p[..len]` is valid and padded.
        return unsafe { packed_decode(c, key >> 8, w, p, len, base, n, err_out) };
    }
    if (key & 0x80) == 0 {
        if len < 32 {
            // SAFETY: `err_out` is writable.
            unsafe {
                set_err(
                    err_out,
                    c"GROUPED bitmap group is shorter than its page mask".as_ptr(),
                );
            }
            return ptr::null();
        }
        let mut pages = [0u64; 4];
        // SAFETY: `p[..32]` is readable.
        unsafe { ptr::copy_nonoverlapping(p, pages.as_mut_ptr().cast::<u8>(), 32) };
        // SAFETY: `pages` is 32 readable bytes.
        let np = unsafe { (active_kernels().popcount)(pages.as_ptr().cast::<u8>(), 32) };
        if u64::from(len - 32) != np * u64::from(w) {
            // SAFETY: `err_out` is writable.
            unsafe {
                set_err(
                    err_out,
                    c"GROUPED bitmap group does not match its page mask".as_ptr(),
                );
            }
            return ptr::null();
        }
        // SAFETY: `p + 32` is the zero-copy offset bitmap payload.
        return unsafe { cur_found(c, key >> 8, w, pages, p.add(32), base, n) };
    }
    let es = if w <= 32 { 2u64 } else { 4u64 };
    if u64::from(len) != u64::from(n) * es {
        // SAFETY: `err_out` is writable.
        unsafe { set_err(err_out, c"GROUPED array group has the wrong size".as_ptr()) };
        return ptr::null();
    }
    // SAFETY: `c->buf` has `SIFT_GRP_BYTES`.
    let mut b = GroupBuilder::new(w, unsafe { (*c).buf });
    let mut bad = false;
    let olim = 8 * w;
    let omask = if w <= 8 { 63u32 } else { 511u32 };
    for k in 0..n {
        // SAFETY: `p` has `n * es` readable bytes.
        let (pg, o) = unsafe { super::chunk::read_array_entry(p, w, k) };
        bad |= pg >= SIFT_GROUP_PAGES as u32 || o >= olim;
        // SAFETY: `pg` and `o` are masked into valid bounds; `bad` raises after loop.
        if let Err(msg) = unsafe { b.add(pg & (SIFT_GROUP_PAGES as u32 - 1), o & omask) } {
            // SAFETY: `err_out` is writable.
            unsafe { set_err(err_out, msg) };
            return ptr::null();
        }
    }
    if bad {
        // SAFETY: `err_out` is writable.
        unsafe {
            set_err(
                err_out,
                c"GROUPED array entry lies outside its page bitmap".as_ptr(),
            );
        }
        return ptr::null();
    }
    // SAFETY: flushes final narrow page and sets `c->g`.
    unsafe {
        b.flush();
        cur_found(c, key >> 8, w, b.pages, (*c).buf, base, n)
    }
}

/// Fast-path in-memory GROUPED seek when `c->gr.locate == NULL && c->group_read == NULL`.
///
/// # Safety
/// `c` must be a valid in-memory GROUPED cursor; `err_out` must be writable.
pub unsafe extern "C" fn sift_rs_gr_seek_mem(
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
        let start = if (*c).state != 0 { (*c).u.gr.i + 1 } else { 0 };
        let idx = sift_rs_gallop32((*c).u.gr.key, (*c).u.gr.ng, start, u64::from(target) << 8);
        (*c).u.gr.i = idx;
        if idx == (*c).u.gr.ng {
            return cur_ended(c);
        }
        let mut lo = 0u64;
        let mut len = 0u32;
        if !sift_rs_gr_prep_read(c, &mut lo, &mut len, err_out) {
            return ptr::null();
        }
        let p = (*c).u.gr.payload.add(lo as usize);
        sift_rs_gr_decode(c, p, len, err_out)
    }
}
