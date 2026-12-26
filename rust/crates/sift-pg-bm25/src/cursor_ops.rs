//! Thin C-ABI shim driving `sift_cur` combinators (`AND`, `OR`, `ANDNOT`,
//! `seek_eq`, `peek_gid`, `peek_pages`, `count`, `tids`) through
//! `#![forbid(unsafe_code)]` `sift_bm25::bitmap::combinator`.

use core::ffi::{CStr, c_char, c_int};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::bitmap::combinator::{
    CurHost, CurKind, and_seek_lim, andnot_seek_lim, cur_count, cur_est, cur_tids, or_seek_lim,
    peek_gid_lim, seek_eq,
};
use sift_host::SiftError;

use crate::ffi_guard;
use sift_pg_core::bm25_simd::SiftGrp;

use super::cursor::{
    cur_ended, sift_rs_gallop32, sift_rs_gr_decode, sift_rs_gr_prep_read, sift_rs_gr_seek_mem,
};
use super::cursor_list::{
    sift_rs_gr_peek_off, sift_rs_ls_seek, sift_rs_or_heap_build, sift_rs_or_merge_at,
    sift_rs_or_sift_down, sift_rs_sort_and_kids,
};
use super::{SIFT_GRP_BYTES, SiftCur, active_kernels};

/// Zero-longjmp host callbacks supplied by `src/bm25/bridge/bitmap.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCurHostOps {
    pub gr_seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    pub ls_seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    pub and_seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    pub or_seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    pub andnot_seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    pub seek_ext_try: Option<
        unsafe extern "C" fn(*mut SiftCur, u32, *mut *const SiftGrp, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub locate_try: Option<
        unsafe extern "C" fn(*mut SiftCur, u32, u32, *mut u32, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub group_read_try: Option<
        unsafe extern "C" fn(*mut SiftCur, u64, u32, *mut *const u8, *mut SiftErrBuf) -> SiftStatus,
    >,
    pub group_peek_try:
        Option<unsafe extern "C" fn(*const SiftCur, u64, *mut u8, *mut SiftErrBuf) -> SiftStatus>,
}

#[derive(Debug)]
enum HostErr {
    Corrupt(&'static str),
    Host(SiftError),
}

impl From<HostErr> for SiftError {
    fn from(e: HostErr) -> Self {
        match e {
            HostErr::Corrupt(msg) => SiftError::CorruptData {
                msg: msg.to_owned(),
                detail: String::new(),
            },
            HostErr::Host(err) => err,
        }
    }
}

fn cstr_to_static(p: *const c_char) -> &'static str {
    if p.is_null() {
        return "corrupt posting data";
    }
    // SAFETY: `p` is a static C string literal returned by `flip1_bm25` decoders.
    unsafe { CStr::from_ptr(p) }
        .to_str()
        .unwrap_or("corrupt posting data")
}

struct FfiCurHost {
    ops: SiftCurHostOps,
    tids_out: *mut u64,
}

impl FfiCurHost {
    #[inline]
    fn cur_ptr(id: usize) -> *mut SiftCur {
        id as *mut SiftCur
    }

    #[inline]
    fn fn_eq(
        a: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
        b: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    ) -> bool {
        match (a, b) {
            (Some(fa), Some(fb)) => (fa as usize) == (fb as usize),
            (None, None) => true,
            _ => false,
        }
    }

    fn locate_gr(&self, c: *mut SiftCur, target: u32) -> Result<u32, HostErr> {
        // SAFETY: `c` is a valid GROUPED `SiftCur`.
        let (start, has_loc, key, ng) = unsafe {
            let st = (*c).state;
            let start = if st != 0 { (*c).u.gr.i + 1 } else { 0 };
            (
                start,
                (*c).u.gr.locate.is_some(),
                (*c).u.gr.key,
                (*c).u.gr.ng,
            )
        };
        if !has_loc {
            // SAFETY: `key[..ng]` is readable.
            return Ok(unsafe { sift_rs_gallop32(key, ng, start, u64::from(target) << 8) });
        }
        let mut idx = 0u32;
        let mut eb = SiftErrBuf::default();
        let cb = self
            .ops
            .locate_try
            .ok_or(HostErr::Corrupt("missing locate_try"))?;
        // SAFETY: `cb` wraps `c->gr.locate` in `R3_TRY` and writes `idx`/`eb`.
        let st = unsafe { cb(c, start, target, &mut idx, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(HostErr::Host(SiftError::from_err_buf(st, &eb)));
        }
        Ok(idx)
    }
}

impl CurHost for FfiCurHost {
    type Err = HostErr;

    fn kind(&self, id: usize) -> CurKind {
        // SAFETY: `id` is a valid `*mut SiftCur`.
        let seek = unsafe { (*Self::cur_ptr(id)).seek };
        if Self::fn_eq(seek, self.ops.gr_seek_fn) {
            CurKind::Grouped
        } else if Self::fn_eq(seek, self.ops.ls_seek_fn) {
            CurKind::List
        } else if Self::fn_eq(seek, self.ops.and_seek_fn) {
            CurKind::And
        } else if Self::fn_eq(seek, self.ops.or_seek_fn) {
            CurKind::Or
        } else if Self::fn_eq(seek, self.ops.andnot_seek_fn) {
            CurKind::AndNot
        } else {
            CurKind::Other
        }
    }

    fn state(&self, id: usize) -> i32 {
        // SAFETY: `id` is a valid `*mut SiftCur`.
        unsafe { (*Self::cur_ptr(id)).state }
    }

    fn set_state(&mut self, id: usize, st: i32) {
        // SAFETY: `id` is a valid `*mut SiftCur`.
        unsafe { (*Self::cur_ptr(id)).state = st };
    }

    fn cur_gid(&self, id: usize) -> u32 {
        // SAFETY: `id` is a valid `*mut SiftCur`.
        unsafe { (*Self::cur_ptr(id)).g.gid }
    }

    fn cur_pages(&self, id: usize) -> [u64; 4] {
        // SAFETY: `id` is a valid `*mut SiftCur`.
        unsafe { (*Self::cur_ptr(id)).g.pages }
    }

    fn kids_len(&self, id: usize) -> usize {
        // SAFETY: `id` is an operator `SiftCur`.
        unsafe { (*Self::cur_ptr(id)).u.op.k.max(0) as usize }
    }

    fn kid(&self, id: usize, idx: usize) -> usize {
        // SAFETY: `idx < k` for operator `SiftCur`.
        unsafe { (*(*Self::cur_ptr(id)).u.op.kid.add(idx)) as usize }
    }

    fn gr_locate_and_decode(&mut self, id: usize, target: u32) -> Result<bool, HostErr> {
        let c = Self::cur_ptr(id);
        // SAFETY: `c` is a valid GROUPED `SiftCur`.
        let (has_loc, has_read) =
            unsafe { ((*c).u.gr.locate.is_some(), (*c).group_read.is_some()) };
        if !has_loc && !has_read {
            let mut err: *const c_char = ptr::null();
            // SAFETY: in-memory GROUPED cursor.
            let g = unsafe { sift_rs_gr_seek_mem(c, target, &mut err) };
            if !err.is_null() {
                return Err(HostErr::Corrupt(cstr_to_static(err)));
            }
            return Ok(!g.is_null());
        }
        // SAFETY: `c` is valid.
        let st = unsafe { (*c).state };
        if st == 2 {
            return Ok(false);
        }
        // SAFETY: `c` is valid.
        if st == 1 && unsafe { (*c).g.gid } >= target {
            return Ok(true);
        }
        let idx = self.locate_gr(c, target)?;
        // SAFETY: `c` is a valid GROUPED `SiftCur`.
        unsafe {
            (*c).u.gr.i = idx;
            if idx == (*c).u.gr.ng {
                cur_ended(c);
                return Ok(false);
            }
        }
        let mut lo = 0u64;
        let mut len = 0u32;
        let mut err: *const c_char = ptr::null();
        // SAFETY: `c->gr.i < c->gr.ng`.
        if !unsafe { sift_rs_gr_prep_read(c, &mut lo, &mut len, &mut err) } {
            return Err(HostErr::Corrupt(cstr_to_static(err)));
        }
        let p = if has_read {
            let mut ptr_out: *const u8 = ptr::null();
            let mut eb = SiftErrBuf::default();
            let cb = self
                .ops
                .group_read_try
                .ok_or(HostErr::Corrupt("missing group_read_try"))?;
            // SAFETY: `cb` wraps `c->group_read` in `R3_TRY`.
            let rc = unsafe { cb(c, lo, len, &mut ptr_out, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(HostErr::Host(SiftError::from_err_buf(rc, &eb)));
            }
            ptr_out
        } else {
            // SAFETY: `lo` validated by `sift_rs_gr_prep_read`.
            unsafe { (*c).u.gr.payload.add(lo as usize) }
        };
        // SAFETY: `p[..len]` is valid and padded.
        let g = unsafe { sift_rs_gr_decode(c, p, len, &mut err) };
        if !err.is_null() {
            return Err(HostErr::Corrupt(cstr_to_static(err)));
        }
        Ok(!g.is_null())
    }

    fn gr_peek_gid(&mut self, id: usize, target: u32) -> Result<u32, HostErr> {
        let c = Self::cur_ptr(id);
        // SAFETY: `c` is a valid GROUPED cursor.
        unsafe {
            if (*c).state == 2 {
                return Ok(u32::MAX);
            }
            if (*c).state == 1 && (*c).g.gid >= target {
                (*c).u.gr.pi = (*c).u.gr.i;
                return Ok((*c).g.gid);
            }
        }
        let i = self.locate_gr(c, target)?;
        // SAFETY: `c` is a valid GROUPED cursor.
        unsafe {
            if i == (*c).u.gr.ng {
                cur_ended(c);
                return Ok(u32::MAX);
            }
            (*c).u.gr.pi = i;
            let rel = (i - (*c).u.gr.first) as usize;
            Ok((*(*c).u.gr.key.add(rel)) >> 8)
        }
    }

    fn gr_peek_pages(&mut self, id: usize) -> Result<Option<[u64; 4]>, HostErr> {
        let c = Self::cur_ptr(id);
        if self.kind(id) != CurKind::Grouped {
            return Ok(None);
        }
        // SAFETY: `c` is a valid GROUPED cursor.
        let (has_read, has_peek) =
            unsafe { ((*c).group_read.is_some(), (*c).group_peek.is_some()) };
        if has_read && !has_peek {
            return Ok(None);
        }
        let mut off = 0u64;
        // SAFETY: `c` is a valid GROUPED cursor.
        if unsafe { sift_rs_gr_peek_off(c, &mut off) } == 0 {
            return Ok(None);
        }
        let mut pages = [0u64; 4];
        if has_peek {
            let mut eb = SiftErrBuf::default();
            let cb = self
                .ops
                .group_peek_try
                .ok_or(HostErr::Corrupt("missing group_peek_try"))?;
            // SAFETY: `cb` wraps `c->group_peek` in `R3_TRY` and writes 32 bytes.
            let rc = unsafe { cb(c, off, pages.as_mut_ptr().cast::<u8>(), &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(HostErr::Host(SiftError::from_err_buf(rc, &eb)));
            }
        } else {
            // SAFETY: `off` validated by `sift_rs_gr_peek_off`.
            unsafe {
                ptr::copy_nonoverlapping(
                    (*c).u.gr.payload.add(off as usize),
                    pages.as_mut_ptr().cast::<u8>(),
                    32,
                );
            }
        }
        Ok(Some(pages))
    }

    fn leaf_seek(&mut self, id: usize, target: u32) -> Result<bool, HostErr> {
        let c = Self::cur_ptr(id);
        if self.kind(id) == CurKind::List {
            let mut err: *const c_char = ptr::null();
            // SAFETY: `c` is a valid LIST cursor.
            let g = unsafe { sift_rs_ls_seek(c, target, &mut err) };
            if !err.is_null() {
                return Err(HostErr::Corrupt(cstr_to_static(err)));
            }
            return Ok(!g.is_null());
        }
        let mut g: *const SiftGrp = ptr::null();
        let mut eb = SiftErrBuf::default();
        let cb = self
            .ops
            .seek_ext_try
            .ok_or(HostErr::Corrupt("missing seek_ext_try"))?;
        // SAFETY: `cb` wraps custom `c->seek` in `R3_TRY`.
        let rc = unsafe { cb(c, target, &mut g, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(HostErr::Host(SiftError::from_err_buf(rc, &eb)));
        }
        Ok(!g.is_null())
    }

    fn or_has_heap(&self, id: usize) -> bool {
        // SAFETY: `id` is an OR cursor.
        unsafe { !(*Self::cur_ptr(id)).u.op.hp.is_null() }
    }

    fn or_heapified(&self, id: usize) -> bool {
        // SAFETY: `id` is an OR cursor.
        unsafe { (*Self::cur_ptr(id)).u.op.heapified != 0 }
    }

    fn set_or_heapified(&mut self, id: usize, v: bool) {
        // SAFETY: `id` is an OR cursor.
        unsafe { (*Self::cur_ptr(id)).u.op.heapified = u8::from(v) };
    }

    fn or_hlen(&self, id: usize) -> usize {
        // SAFETY: `id` is an OR cursor.
        unsafe { (*Self::cur_ptr(id)).u.op.hlen.max(0) as usize }
    }

    fn set_or_hlen(&mut self, id: usize, n: usize) {
        // SAFETY: `id` is an OR cursor.
        unsafe { (*Self::cur_ptr(id)).u.op.hlen = n as c_int };
    }

    fn or_heap_build(&mut self, id: usize) -> usize {
        let c = Self::cur_ptr(id);
        // SAFETY: `c` is an OR cursor with `hp` and `kid[..k]`.
        unsafe { sift_rs_or_heap_build((*c).u.op.hp, (*c).u.op.kid, (*c).u.op.k).max(0) as usize }
    }

    fn or_heap_top(&self, id: usize) -> usize {
        // SAFETY: caller ensures `hlen > 0`.
        unsafe { (*(*Self::cur_ptr(id)).u.op.hp) as usize }
    }

    fn or_heap_sift_down(&mut self, id: usize, hlen: usize, i: usize) {
        // SAFETY: `hp[..hlen]` is valid.
        unsafe { sift_rs_or_sift_down((*Self::cur_ptr(id)).u.op.hp, hlen as c_int, i as c_int) };
    }

    fn or_heap_park_top(&mut self, id: usize, new_hlen: usize) {
        // SAFETY: swaps `hp[0]` and `hp[new_hlen]` within `hp[..k]`.
        unsafe {
            let hp = (*Self::cur_ptr(id)).u.op.hp;
            let top = *hp;
            *hp = *hp.add(new_hlen);
            *hp.add(new_hlen) = top;
        }
    }

    fn or_merge_at(&mut self, id: usize, mg: u32, hlen: usize) {
        // SAFETY: `c` is an OR cursor with valid heap.
        unsafe { sift_rs_or_merge_at(Self::cur_ptr(id), mg, hlen as c_int) };
    }

    fn and2_into(&mut self, dst: usize, a: usize, b: usize, mask: [u64; 4]) {
        let dc = Self::cur_ptr(dst);
        let ac = Self::cur_ptr(a);
        let bc = Self::cur_ptr(b);
        // SAFETY: valid cursors and SIMD kernel dispatch.
        unsafe {
            (active_kernels().and2)(&(*ac).g, &(*bc).g, mask.as_ptr(), &mut (*dc).g, (*dc).buf)
        };
    }

    fn and2_self(&mut self, dst: usize, b: usize) {
        let dc = Self::cur_ptr(dst);
        let bc = Self::cur_ptr(b);
        // SAFETY: valid cursors and SIMD kernel dispatch; copy mask to stack so aliasing is avoided.
        unsafe {
            let m = (*dc).g.pages;
            let g_copy = (*dc).g;
            (active_kernels().and2)(&g_copy, &(*bc).g, m.as_ptr(), &mut (*dc).g, (*dc).buf);
        }
    }

    fn or2_into(&mut self, dst: usize, acc_is_dst: bool, acc_id: usize, b: usize, buf_slot: usize) {
        let dc = Self::cur_ptr(dst);
        let bc = Self::cur_ptr(b);
        // SAFETY: valid cursors and two-slot `SIFT_CUR_BUF`.
        unsafe {
            let out_buf = (*dc).buf.add((buf_slot & 1) * SIFT_GRP_BYTES);
            if acc_is_dst {
                let g_copy = (*dc).g;
                (active_kernels().or2)(&g_copy, &(*bc).g, &mut (*dc).g, out_buf);
            } else {
                let ac = Self::cur_ptr(acc_id);
                (active_kernels().or2)(&(*ac).g, &(*bc).g, &mut (*dc).g, out_buf);
            }
        }
    }

    fn andnot_into(&mut self, dst: usize, a: usize, b: usize) {
        let dc = Self::cur_ptr(dst);
        let ac = Self::cur_ptr(a);
        let bc = Self::cur_ptr(b);
        // SAFETY: valid cursors and SIMD kernel dispatch.
        unsafe { (active_kernels().andnot)(&(*ac).g, &(*bc).g, &mut (*dc).g, (*dc).buf) };
    }

    fn copy_grp(&mut self, dst: usize, src: usize) {
        // SAFETY: both pointers are valid `SiftCur`.
        unsafe { (*Self::cur_ptr(dst)).g = (*Self::cur_ptr(src)).g };
    }

    fn and_count2(&self, a: usize, b: usize) -> u64 {
        // SAFETY: both pointers are positioned `SiftCur`.
        unsafe { (active_kernels().and_count)(&(*Self::cur_ptr(a)).g, &(*Self::cur_ptr(b)).g) }
    }

    fn grp_count(&self, id: usize) -> u64 {
        let c = Self::cur_ptr(id);
        // SAFETY: `c` is a positioned `SiftCur`.
        unsafe {
            let g = &(*c).g;
            if g.n != 0 {
                u64::from(g.n)
            } else {
                let np = (active_kernels().popcount)(g.pages.as_ptr().cast::<u8>(), 32);
                (active_kernels().popcount)(g.off, (np as usize) * (g.w as usize))
            }
        }
    }

    fn cur_total(&self, id: usize) -> Option<u64> {
        let c = Self::cur_ptr(id);
        // SAFETY: `c` is a valid `SiftCur`.
        if unsafe { (*c).state } != 0 {
            return None;
        }
        match self.kind(id) {
            CurKind::Grouped => Some(self.gr_total(id)),
            CurKind::List => Some(self.ls_total(id)),
            _ => None,
        }
    }

    fn grp_tids_append(&mut self, id: usize, out_pos: usize) -> usize {
        // SAFETY: caller provides `tids_out` large enough for all yielded tids.
        unsafe {
            (active_kernels().tids)(
                &(*Self::cur_ptr(id)).g,
                ptr::null(),
                self.tids_out.add(out_pos),
            ) as usize
        }
    }

    fn gr_total(&self, id: usize) -> u64 {
        // SAFETY: `id` is a GROUPED cursor.
        unsafe { u64::from((*Self::cur_ptr(id)).u.gr.total) }
    }

    fn ls_total(&self, id: usize) -> u64 {
        // SAFETY: `id` is a LIST cursor.
        unsafe { u64::from((*Self::cur_ptr(id)).u.ls.n) }
    }

    fn op_est(&self, id: usize) -> u64 {
        // SAFETY: `id` is an operator cursor.
        unsafe { (*Self::cur_ptr(id)).u.op.est }
    }
}

fn init_op_common(
    c: *mut SiftCur,
    seek: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    kid: *mut *mut SiftCur,
    k: c_int,
    buf: *mut u8,
) {
    // SAFETY: `c` is a valid writable `SiftCur`; zero header before union.
    unsafe {
        ptr::write_bytes(c.cast::<u8>(), 0, core::mem::offset_of!(SiftCur, u));
        (*c).seek = seek;
        (*c).buf = buf;
        (*c).ub1 = 255;
        (*c).u.op.kid = kid;
        (*c).u.op.k = k;
        (*c).u.op.hp = ptr::null_mut();
        (*c).u.op.hlen = 0;
        (*c).u.op.heapified = 0;
        (*c).u.op.est = 0;
    }
}

/// Initializes a windowed GROUPED cursor (`sift_cur_window`).
///
/// # Safety
/// `c` and `buf` must be valid writable pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_cur_init_window(
    c: *mut SiftCur,
    ng: u32,
    total: u32,
    plen: u64,
    buf: *mut u8,
    locate: Option<unsafe extern "C" fn(*mut SiftCur, u32, u32) -> u32>,
    read: Option<unsafe extern "C" fn(*mut SiftCur, u64, u32) -> *const u8>,
    gr_seek_fn: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
) {
    // SAFETY: `c` is writable.
    unsafe {
        ptr::write_bytes(c.cast::<u8>(), 0, core::mem::offset_of!(SiftCur, u));
        (*c).seek = gr_seek_fn;
        (*c).buf = buf;
        (*c).ub1 = 255;
        (*c).group_read = read;
        (*c).cur_kind = 1;
        (*c).u.gr.ng = ng;
        (*c).u.gr.total = total;
        (*c).u.gr.plen = plen;
        (*c).u.gr.locate = locate;
        (*c).u.gr.i = 0;
        (*c).u.gr.first = 0;
    }
}

/// Initializes an `AND` combinator cursor and sorts `kid[..k]` by estimated size.
///
/// # Safety
/// `ops`, `c`, `kid[..k]`, and `buf` must be valid.
pub unsafe extern "C" fn sift_rs_cur_init_and(
    ops: *const SiftCurHostOps,
    c: *mut SiftCur,
    kid: *mut *mut SiftCur,
    k: c_int,
    buf: *mut u8,
) {
    // SAFETY: `ops` is valid.
    let ops_val = unsafe { *ops };
    init_op_common(c, ops_val.and_seek_fn, kid, k, buf);
    let host = FfiCurHost {
        ops: ops_val,
        tids_out: ptr::null_mut(),
    };
    let ku = k.max(0) as usize;
    let mut ests = vec![0u64; ku];
    let mut min_est = u64::MAX;
    for (i, slot) in ests.iter_mut().enumerate() {
        // SAFETY: `kid[i]` is valid.
        let kp = unsafe { *kid.add(i) } as usize;
        let e = cur_est(&host, kp);
        *slot = e;
        if e < min_est {
            min_est = e;
        }
    }
    // SAFETY: `c` and `kid[..k]` are writable.
    unsafe {
        (*c).u.op.est = min_est;
        (*c).cur_kind = 2;
        sift_rs_sort_and_kids(kid, ests.as_mut_ptr(), k);
    }
}

/// Initializes an `OR` combinator cursor.
///
/// # Safety
/// `ops`, `c`, `kid[..k]`, and `buf` must be valid.
pub unsafe extern "C" fn sift_rs_cur_init_or(
    ops: *const SiftCurHostOps,
    c: *mut SiftCur,
    kid: *mut *mut SiftCur,
    k: c_int,
    buf: *mut u8,
) {
    // SAFETY: `ops` is valid.
    let ops_val = unsafe { *ops };
    init_op_common(c, ops_val.or_seek_fn, kid, k, buf);
    let host = FfiCurHost {
        ops: ops_val,
        tids_out: ptr::null_mut(),
    };
    let mut sum = 0u64;
    for i in 0..k.max(0) as usize {
        // SAFETY: `kid[i]` is valid.
        let kp = unsafe { *kid.add(i) } as usize;
        sum = sum.wrapping_add(cur_est(&host, kp));
    }
    // SAFETY: `c` is writable.
    unsafe { (*c).u.op.est = sum };
}

/// Initializes an `ANDNOT` combinator cursor (`kid[0] AND NOT kid[1]`).
///
/// # Safety
/// `ops`, `c`, `kid[..2]`, and `buf` must be valid.
pub unsafe extern "C" fn sift_rs_cur_init_andnot(
    ops: *const SiftCurHostOps,
    c: *mut SiftCur,
    kid: *mut *mut SiftCur,
    buf: *mut u8,
) {
    // SAFETY: `ops` is valid.
    let ops_val = unsafe { *ops };
    init_op_common(c, ops_val.andnot_seek_fn, kid, 2, buf);
    let host = FfiCurHost {
        ops: ops_val,
        tids_out: ptr::null_mut(),
    };
    // SAFETY: `kid[0]` is valid and `c` is writable.
    unsafe { (*c).u.op.est = cur_est(&host, (*kid) as usize) };
}

unsafe fn run_cur_seek<E: Into<SiftError>>(
    ops: *const SiftCurHostOps,
    c: *mut SiftCur,
    out_grp: *mut *const SiftGrp,
    err: *mut SiftErrBuf,
    f: impl FnOnce(&mut FfiCurHost, usize) -> Result<bool, E>,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ops` is valid.
        let ops_v = unsafe { *ops };
        let mut host = FfiCurHost {
            ops: ops_v,
            tids_out: ptr::null_mut(),
        };
        let ok = f(&mut host, c as usize).map_err(Into::into)?;
        // SAFETY: `out_grp` is writable and `c->g` is valid when `ok`.
        unsafe { *out_grp = if ok { &(*c).g } else { ptr::null() } };
        Ok(())
    })
}

/// Drives GROUPED cursor seek (in-memory or windowed/streamed).
///
/// # Safety
/// `ops`, `c`, `out_grp`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_cur_gr_seek(
    ops: *const SiftCurHostOps,
    c: *mut SiftCur,
    target: u32,
    out_grp: *mut *const SiftGrp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees valid pointers per function contract.
    unsafe {
        run_cur_seek(ops, c, out_grp, err, |h, id| {
            h.gr_locate_and_decode(id, target)
        })
    }
}

/// Drives `AND` cursor seek.
///
/// # Safety
/// `ops`, `c`, `out_grp`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_cur_and_seek(
    ops: *const SiftCurHostOps,
    c: *mut SiftCur,
    target: u32,
    out_grp: *mut *const SiftGrp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees valid pointers per function contract.
    unsafe {
        run_cur_seek(ops, c, out_grp, err, |h, id| {
            and_seek_lim(h, id, target, u32::MAX)
        })
    }
}

/// Drives `OR` cursor seek.
///
/// # Safety
/// `ops`, `c`, `out_grp`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_cur_or_seek(
    ops: *const SiftCurHostOps,
    c: *mut SiftCur,
    target: u32,
    out_grp: *mut *const SiftGrp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees valid pointers per function contract.
    unsafe {
        run_cur_seek(ops, c, out_grp, err, |h, id| {
            or_seek_lim(h, id, target, u32::MAX)
        })
    }
}

/// Drives `ANDNOT` cursor seek.
///
/// # Safety
/// `ops`, `c`, `out_grp`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_cur_andnot_seek(
    ops: *const SiftCurHostOps,
    c: *mut SiftCur,
    target: u32,
    out_grp: *mut *const SiftGrp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees valid pointers per function contract.
    unsafe {
        run_cur_seek(ops, c, out_grp, err, |h, id| {
            andnot_seek_lim(h, id, target, u32::MAX)
        })
    }
}

/// Drives `sift_seek_eq`.
///
/// # Safety
/// `ops`, `c`, `out_grp`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_cur_seek_eq(
    ops: *const SiftCurHostOps,
    c: *mut SiftCur,
    gid: u32,
    out_grp: *mut *const SiftGrp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees valid pointers per function contract.
    unsafe { run_cur_seek(ops, c, out_grp, err, |h, id| seek_eq(h, id, gid)) }
}

/// Drives `sift_cur_peek_gid`.
///
/// # Safety
/// `ops`, `c`, `out_gid`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_cur_peek_gid(
    ops: *const SiftCurHostOps,
    c: *mut SiftCur,
    target: u32,
    out_gid: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ops` is valid.
        let ops_v = unsafe { *ops };
        let mut host = FfiCurHost {
            ops: ops_v,
            tids_out: ptr::null_mut(),
        };
        let gid = peek_gid_lim(&mut host, c as usize, target, u32::MAX).map_err(SiftError::from)?;
        // SAFETY: `out_gid` is writable.
        unsafe { *out_gid = gid };
        Ok(())
    })
}

/// Drives `sift_cur_peek_pages`.
///
/// # Safety
/// `ops`, `c`, `pages_out[..4]`, `out_ok`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_cur_peek_pages(
    ops: *const SiftCurHostOps,
    c: *const SiftCur,
    pages_out: *mut u64,
    out_ok: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ops` is valid.
        let ops_v = unsafe { *ops };
        let mut host = FfiCurHost {
            ops: ops_v,
            tids_out: ptr::null_mut(),
        };
        let res = host.gr_peek_pages(c as usize).map_err(SiftError::from)?;
        // SAFETY: `pages_out[..4]` and `out_ok` are writable.
        unsafe {
            match res {
                Some(pages) => {
                    ptr::copy_nonoverlapping(pages.as_ptr(), pages_out, 4);
                    *out_ok = 1;
                }
                None => *out_ok = 0,
            }
        }
        Ok(())
    })
}

/// Drives `sift_cur_count`.
///
/// # Safety
/// `ops`, `c`, `out_cnt`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_cur_count(
    ops: *const SiftCurHostOps,
    c: *mut SiftCur,
    out_cnt: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ops` is valid.
        let ops_v = unsafe { *ops };
        let mut host = FfiCurHost {
            ops: ops_v,
            tids_out: ptr::null_mut(),
        };
        let total = cur_count(&mut host, c as usize).map_err(SiftError::from)?;
        // SAFETY: `out_cnt` is writable.
        unsafe { *out_cnt = total };
        Ok(())
    })
}

/// Drives `sift_tids`.
///
/// # Safety
/// `ops`, `c`, `out_tids`, `out_n`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_cur_tids(
    ops: *const SiftCurHostOps,
    c: *mut SiftCur,
    out_tids: *mut u64,
    out_n: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ops` is valid.
        let ops_v = unsafe { *ops };
        let mut host = FfiCurHost {
            ops: ops_v,
            tids_out: out_tids,
        };
        let n = cur_tids(&mut host, c as usize).map_err(SiftError::from)?;
        // SAFETY: `out_n` is writable.
        unsafe { *out_n = n };
        Ok(())
    })
}
