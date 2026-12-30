use super::{
    PACKED_TYPE, SIFT_GROUP_PAGES, SiftCur, active_kernels, group_width_ok, ld64u, packed_bytes,
    packed_w_of, sift_stn,
};
use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::c_char;
use core::ptr;
use sift_bm25::bitmap;
use sift_pg_core::bm25::simd::SiftGrp;
#[inline]
pub(crate) unsafe fn set_err(err_out: *mut *const c_char, msg: *const c_char) {
    unsafe { sift_pg_base::guard::write_opt(err_out, msg) };
}
pub fn sift_rs_gallop32(key: &[u32], i: u32, v: u64) -> u32 {
    let keys = key;
    bitmap::gallop32(keys, i as usize, v) as u32
}
pub(crate) unsafe fn gallop_tid(t: *const u64, n: u32, i: u32, gid: u32) -> u32 {
    unsafe {
        let tids = opt_slice(t, n as usize);
        bitmap::gallop_tid(tids, i as usize, gid, |span, limit| {
            (active_kernels().tids_below)(span.as_ptr(), span.len() as u32, limit) as usize
        }) as u32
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
        unsafe {
            if pg != self.last {
                if self.last != u32::MAX && pg < self.last {
                    return Err(c"postings of a group are not in page order".as_ptr());
                }
                self.flush();
                self.cur = 0;
                self.r += 1;
                self.last = pg;
                self.pages[(pg >> 6) as usize] |= 1u64 << (pg & 63);
                if self.w > 8 {
                    sift_pg_base::guard::opt_slice_mut(
                        self.off.add(((self.r - 1) * self.w) as usize),
                        self.w as usize,
                    )
                    .fill(0);
                }
            }
            if self.w <= 8 {
                self.cur |= 1u64 << o;
            } else {
                let dst = self.off.add(((self.r - 1) * self.w + (o >> 3)) as usize);
                *dst |= 1u8 << (o & 7);
            }
            Ok(())
        }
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
    unsafe {
        let c = &mut *c;
        c.g = SiftGrp {
            gid,
            w,
            base,
            n,
            pages,
            off,
        };
        c.state = 1;
        &c.g
    }
}
#[inline]
pub(crate) fn cur_ended(c: &mut SiftCur) -> *const SiftGrp {
    c.state = 2;
    ptr::null()
}
#[inline]
unsafe fn next_set(bits: *const u8, mut from: u32, n: u32) -> u32 {
    loop {
        if from >= n {
            return n;
        }
        let x = unsafe { ld64u(bits.add((from >> 3) as usize)) } >> (from & 7);
        if x != 0 {
            return (from + x.trailing_zeros()).min(n);
        }
        from += 64 - (from & 7);
    }
}
#[inline]
pub(crate) fn gr_poff(c: &SiftCur, i: u32) -> u64 {
    unsafe {
        let iu = i as usize;
        if c.u.gr.poff_is_64 != 0 {
            ld64u(opt_slice(c.u.gr.poff64, (iu + 1) * 8)[iu * 8..].as_ptr())
        } else {
            u64::from(opt_slice(c.u.gr.poff, iu + 1)[iu])
        }
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn packed_decode(
    c: *mut SiftCur,
    gid: u32,
    w: u32,
    p: *const u8,
    len: u32,
    base: u32,
    n: u32,
    err_out: &mut *const c_char,
) -> *const SiftGrp {
    unsafe {
        let p_sl = opt_slice(p, len as usize);
        let ob = if !p_sl.is_empty() {
            u32::from(p_sl[0])
        } else {
            0
        };
        if len < 33 || ob == 0 || ob > 8 * w || ob > 16 || (len as usize) != packed_bytes(n, ob) {
            set_err(err_out, c"GROUPED packed group has the wrong size".as_ptr());
            return ptr::null();
        }
        let olim = 8 * w;
        let omask = (1u64 << ob) - 1;
        let mut pages = [0u64; 4];
        sift_pg_base::guard::copy_opt(p_sl[1..].as_ptr(), pages.as_mut_ptr().cast::<u8>(), 32);
        let offs_len = (((u64::from(n) * u64::from(ob)) + 7) >> 3) as usize;
        let offs_sl = &p_sl[33..];
        let last = offs_sl[offs_len..].as_ptr();
        let buf = (&*c).buf;
        let mut row = buf;
        let (mut k, mut bit, mut bad) = (0u32, 0u64, false);
        for &pword in &pages {
            let mut m = pword;
            while m != 0 {
                let e = next_set(last, k, n);
                if k >= n {
                    set_err(
                        err_out,
                        c"GROUPED packed group has more pages than postings".as_ptr(),
                    );
                    return ptr::null();
                }
                let kend = e.saturating_add(1).min(n);
                if w <= 8 {
                    let mut cur = 0u64;
                    for _ in k..kend {
                        let o = ((ld64u(offs_sl[(bit >> 3) as usize..].as_ptr()) >> (bit & 7))
                            & omask) as u32;
                        bad |= o >= olim;
                        cur |= 1u64 << (o & 63);
                        bit += u64::from(ob);
                    }
                    k = kend;
                    sift_stn(row, w, cur);
                } else {
                    let row_sl = opt_slice_mut(row, w as usize);
                    row_sl.fill(0);
                    for _ in k..kend {
                        let o = ((ld64u(offs_sl[(bit >> 3) as usize..].as_ptr()) >> (bit & 7))
                            & omask) as u32;
                        bad |= o >= olim;
                        if o < olim {
                            row_sl[((o & 511) >> 3) as usize] |= 1u8 << (o & 7);
                        }
                        bit += u64::from(ob);
                    }
                    k = kend;
                }
                row = row.add(w as usize);
                m &= m - 1;
            }
        }
        if bad || k != n {
            set_err(
                err_out,
                c"GROUPED packed group does not match its page mask".as_ptr(),
            );
            return ptr::null();
        }
        cur_found(c, gid, w, pages, buf, base, n)
    }
}
pub unsafe fn sift_rs_gr_prep_read(
    c: *const SiftCur,
    lo_out: &mut u64,
    len_out: &mut u32,
    err_out: &mut *const c_char,
) -> bool {
    unsafe {
        set_err(err_out, ptr::null());
        let cr = &*c;
        let (key, base, bnext, lo, hi, plen, total) = {
            let i = cr.u.gr.i - cr.u.gr.first;
            let iu = i as usize;
            let key = opt_slice(cr.u.gr.key, iu + 1)[iu];
            let bases = opt_slice(cr.u.gr.base, iu + 2);
            let lo = gr_poff(cr, i);
            let hi = gr_poff(cr, i + 1);
            (
                key,
                bases[iu],
                bases[iu + 1],
                lo,
                hi,
                cr.u.gr.plen,
                cr.u.gr.total,
            )
        };
        let packed = (key & 0xff) >= PACKED_TYPE;
        let w = if packed { packed_w_of(key) } else { key & 0x7f };
        if !group_width_ok(w)
            || lo >= hi
            || hi > plen
            || hi - lo > u64::from(u32::MAX)
            || bnext <= base
            || bnext > total
        {
            set_err(err_out, c"GROUPED group extents are out of order".as_ptr());
            return false;
        }
        *lo_out = lo;
        *len_out = (hi - lo) as u32;
        true
    }
}
pub unsafe fn sift_rs_gr_decode(
    c: *mut SiftCur,
    p: *const u8,
    len: u32,
    err_out: &mut *const c_char,
) -> *const SiftGrp {
    unsafe {
        set_err(err_out, ptr::null());
        let (key, base, n, buf) = {
            let cr = &*c;
            let i = (cr.u.gr.i - cr.u.gr.first) as usize;
            let key = opt_slice(cr.u.gr.key, i + 1)[i];
            let bases = opt_slice(cr.u.gr.base, i + 2);
            (key, bases[i], bases[i + 1] - bases[i], cr.buf)
        };
        let packed = (key & 0xff) >= PACKED_TYPE;
        let w = if packed { packed_w_of(key) } else { key & 0x7f };
        if packed {
            return packed_decode(c, key >> 8, w, p, len, base, n, err_out);
        }
        if (key & 0x80) == 0 {
            if len < 32 {
                set_err(
                    err_out,
                    c"GROUPED bitmap group is shorter than its page mask".as_ptr(),
                );
                return ptr::null();
            }
            let p_sl = opt_slice(p, len as usize);
            let mut pages = [0u64; 4];
            sift_pg_base::guard::copy_opt(p_sl.as_ptr(), pages.as_mut_ptr().cast::<u8>(), 32);
            let np = (active_kernels().popcount)(pages.as_ptr().cast::<u8>(), 32);
            if u64::from(len - 32) != np * u64::from(w) {
                set_err(
                    err_out,
                    c"GROUPED bitmap group does not match its page mask".as_ptr(),
                );
                return ptr::null();
            }
            return cur_found(c, key >> 8, w, pages, p_sl[32..].as_ptr(), base, n);
        }
        let es = if w <= 32 { 2u64 } else { 4u64 };
        if u64::from(len) != u64::from(n) * es {
            set_err(err_out, c"GROUPED array group has the wrong size".as_ptr());
            return ptr::null();
        }
        let mut b = GroupBuilder::new(w, buf);
        let (mut bad, olim) = (false, 8 * w);
        let omask = if w <= 8 { 63u32 } else { 511u32 };
        for k in 0..n {
            let (pg, o) = super::chunk::read_array_entry(p, w, k);
            bad |= pg >= SIFT_GROUP_PAGES as u32 || o >= olim;
            if let Err(msg) = b.add(pg & (SIFT_GROUP_PAGES as u32 - 1), o & omask) {
                set_err(err_out, msg);
                return ptr::null();
            }
        }
        if bad {
            set_err(
                err_out,
                c"GROUPED array entry lies outside its page bitmap".as_ptr(),
            );
            return ptr::null();
        }
        b.flush();
        cur_found(c, key >> 8, w, b.pages, buf, base, n)
    }
}
pub unsafe fn sift_rs_gr_seek_mem(
    c: *mut SiftCur,
    target: u32,
    err_out: &mut *const c_char,
) -> *const SiftGrp {
    unsafe {
        set_err(err_out, ptr::null());
        let cm = &mut *c;
        if cm.state == 2 {
            return ptr::null();
        }
        if cm.state == 1 && cm.g.gid >= target {
            return &cm.g;
        }
        let start = if cm.state != 0 { cm.u.gr.i + 1 } else { 0 };
        let idx = sift_rs_gallop32(
            opt_slice(cm.u.gr.key, cm.u.gr.ng as usize),
            start,
            u64::from(target) << 8,
        );
        cm.u.gr.i = idx;
        if idx == cm.u.gr.ng {
            return cur_ended(cm);
        }
        let (mut lo, mut len) = (0u64, 0u32);
        if !sift_rs_gr_prep_read(cm, &mut lo, &mut len, err_out) {
            return ptr::null();
        }
        let p = opt_slice(cm.u.gr.payload, cm.u.gr.plen as usize)[lo as usize..].as_ptr();
        sift_rs_gr_decode(cm, p, len, err_out)
    }
}
