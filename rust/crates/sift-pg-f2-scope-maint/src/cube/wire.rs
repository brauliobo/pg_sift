use crate::c::{
    sift_host_colz_available, sift_host_colz_bound, sift_host_lz4_compress,
    sift_host_lz4_decompress, sift_host_stringinfo_append,
};
use crate::f2::cube::abi::{SIFT_SLA_SKIP, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeDimC};
use crate::f2::cube::extrema::{
    dim_rec, leaf_at, meas_cmp_shape, mm_andnot, mm_any, mm_or, mm_set, mm_test, rec_ext_mut,
    rec_m_mut,
};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
pub use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};
use sift_abi::{SiftErrBuf, SiftStatus};
pub const SIFT_EXT_WIRE_COUNTS: u8 = 1;
pub const SIFT_EXT_WIRE_TOP2: u8 = 2;
pub const SIFT_EXT_WIRE_TOP2_FULL: u8 = 4;
pub const SIFT_EXT_TOP2_MAX_CNT: u64 = 1;
pub use crate::f2::cube::common::SIFT_EXT_TOP2_MIN_ROWS;
pub const SIFT_EXT_TOP2_DELTA_MAX: u64 = 0x00FF_FFFF;
pub use crate::f2::consts::SIFT_EXT_TOP2_CNT_SAT;
pub const SIFT_SCUBE_LZ4: u16 = 1 << 0;
pub const SIFT_SCUBE_HAS_DSETS: u16 = 1 << 1;
pub const SIFT_SCUBE_HAS_ROLLUP: u16 = 1 << 2;
pub const SIFT_SCUBE_MINMAX: u16 = 1 << 3;
pub const SIFT_SCUBE_SPARSE_DIM: u16 = 1 << 4;
pub const SIFT_SCUBE_DIM_BINS: u16 = 1 << 5;
pub const SIFT_SCUBE_NULL_LEAVES: u16 = 1 << 6;
pub const SIFT_SCUBE_COLUMNS: u16 = 1 << 7;
pub const SIFT_SCUBE_DSET_FRAME: u16 = 1 << 8;
pub const SIFT_SCUBE_EXTERNAL_DSETS: u16 = 1 << 9;
pub const SIFT_SCUBE_EXTERNAL_GROUPS: u16 = 1 << 10;
pub const SIFT_SCUBE_EXTREMA_COUNTS: u16 = 1 << 11;
pub const SIFT_SCUBE_FLOAT_BITS: u16 = 1 << 12;
pub const SIFT_SCUBE_COMPACT: u16 = 1 << 13;
pub const SIFT_SCUBE_EXTREMA_TOP2: u16 = 1 << 14;
pub const SIFT_SCUBE_KNOWN: u16 = SIFT_SCUBE_LZ4
    | SIFT_SCUBE_HAS_DSETS
    | SIFT_SCUBE_HAS_ROLLUP
    | SIFT_SCUBE_MINMAX
    | SIFT_SCUBE_SPARSE_DIM
    | SIFT_SCUBE_DIM_BINS
    | SIFT_SCUBE_NULL_LEAVES
    | SIFT_SCUBE_COLUMNS
    | SIFT_SCUBE_DSET_FRAME
    | SIFT_SCUBE_EXTERNAL_DSETS
    | SIFT_SCUBE_EXTERNAL_GROUPS
    | SIFT_SCUBE_FLOAT_BITS
    | SIFT_SCUBE_EXTREMA_COUNTS
    | SIFT_SCUBE_COMPACT
    | SIFT_SCUBE_EXTREMA_TOP2;
pub const SIFT_SCUBE_LZ4_MIN: usize = 256;
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub struct WireCurC {
    pub p: *const c_char,
    pub end: *const c_char,
    pub bad: bool,
}
impl WireCurC {
    #[inline]
    pub fn from_raw(p: *const c_char, len: usize) -> Self {
        Self {
            p,
            end: if len == 0 { p } else { p.wrapping_add(len) },
            bad: false,
        }
    }
    #[inline]
    pub fn avail(&self) -> usize {
        if self.end >= self.p {
            unsafe { self.end.offset_from(self.p) as usize }
        } else {
            0
        }
    }
    #[inline]
    pub fn rem(&self) -> usize {
        self.avail()
    }
    #[inline]
    pub fn get_u8(&mut self) -> u8 {
        if self.p >= self.end {
            self.bad = true;
            return 0;
        }
        let b = unsafe { *self.p as u8 };
        self.p = unsafe { self.p.add(1) };
        b
    }
    #[inline]
    fn get_var_bits(&mut self, max_bits: u32, max_shift: u32) -> u128 {
        let mut v = 0u128;
        let mut shift = 0u32;
        while shift < max_shift {
            let b = self.get_u8();
            if shift < max_bits {
                v |= u128::from(b & 0x7F) << shift;
            }
            if (b & 0x80) == 0 {
                return v;
            }
            if self.bad {
                return 0;
            }
            shift += 7;
        }
        self.bad = true;
        0
    }
    #[inline]
    pub fn get_var(&mut self) -> u64 {
        self.get_var_bits(64, 70) as u64
    }
    #[inline]
    pub fn get_var128(&mut self) -> u128 {
        self.get_var_bits(128, 133)
    }
    #[inline]
    pub fn get_bytes(&mut self, dst: &mut [u8]) {
        if dst.is_empty() {
            return;
        }
        if self.avail() < dst.len() {
            self.bad = true;
            dst.fill(0);
            return;
        }
        unsafe {
            dst.copy_from_slice(sift_pg_base::guard::opt_slice(self.p.cast(), dst.len()));
            self.p = self.p.add(dst.len());
        }
    }
    #[inline]
    pub fn skip_bytes(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        if self.avail() < n {
            self.bad = true;
            self.p = self.end;
            return;
        }
        self.p = unsafe { self.p.add(n) };
    }
    #[inline]
    fn skip_var_n(&mut self, count: u64, max_bytes: u32) {
        let (mut p, end) = (self.p, self.end);
        for _ in 0..count {
            let mut n = 0u32;
            loop {
                if p >= end || n >= max_bytes {
                    self.p = p;
                    self.bad = true;
                    return;
                }
                let b = unsafe { *p as u8 };
                p = unsafe { p.add(1) };
                if (b & 0x80) == 0 {
                    break;
                }
                n += 1;
            }
        }
        self.p = p;
    }
    #[inline]
    pub fn skip_vars(&mut self, count: u64) {
        self.skip_var_n(count, 10);
    }
    #[inline]
    pub fn skip_vars128(&mut self, count: u64) {
        self.skip_var_n(count, 19);
    }
    #[inline]
    pub fn get_mm(&mut self, nmeas: u32) -> SiftMeasMaskC {
        SiftMeasMaskC {
            w: [self.get_var(), if nmeas > 64 { self.get_var() } else { 0 }],
        }
    }
}
#[inline]
pub const fn wire_zig(v: i64) -> u64 {
    ((v as u64) << 1) ^ ((v >> 63) as u64)
}
#[inline]
pub const fn wire_unzig(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}
#[inline]
pub const fn wire_zig128(v: i128) -> u128 {
    ((v as u128) << 1) ^ ((v >> 127) as u128)
}
#[inline]
pub const fn wire_unzig128(v: u128) -> i128 {
    ((v >> 1) as i128) ^ -((v & 1) as i128)
}
#[inline]
pub const fn varint_len(mut v: u64) -> u32 {
    let mut n = 1u32;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}
#[inline]
pub const fn wire_mm_len(m: SiftMeasMaskC, nmeas: u32) -> u32 {
    let [lo, hi] = m.w;
    let mut len = varint_len(lo);
    if nmeas > 64 {
        len += varint_len(hi);
    }
    len
}
#[inline]
pub fn put_u8(out: &mut Vec<u8>, v: u8) {
    out.push(v);
}
#[inline]
pub fn put_var(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}
#[inline]
pub fn put_var128(out: &mut Vec<u8>, mut v: u128) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}
#[inline]
pub fn put_mm(out: &mut Vec<u8>, m: SiftMeasMaskC, nmeas: u32) {
    m.to_wire().encode_wire(nmeas, out);
}
#[inline]
pub fn put_pod<T: Copy>(out: &mut Vec<u8>, val: &T) {
    let bytes =
        unsafe { sift_pg_base::guard::opt_slice(ptr::from_ref(val).cast::<u8>(), size_of::<T>()) };
    out.extend_from_slice(bytes);
}
#[inline]
pub unsafe fn si_append(si: *mut c_void, data: &[u8]) -> Result<(), sift_host::SiftError> {
    if data.is_empty() {
        return Ok(());
    }
    crate::call_host_ptr(|err| unsafe {
        sift_host_stringinfo_append(si.cast(), data.as_ptr(), data.len(), err)
    })
}
#[inline]
pub fn scope_inner_lz4() -> bool {
    unsafe {
        sift_host_colz_available(SIFT_CC_ALG_LZ4) && !sift_host_colz_available(SIFT_CC_ALG_ZSTD)
    }
}
#[inline]
pub fn require_lz4() -> Result<(), sift_host::SiftError> {
    if unsafe { sift_host_colz_available(SIFT_CC_ALG_LZ4) } {
        Ok(())
    } else {
        Err(crate::err_of(
            SiftStatus::ErrUnsupported,
            "pg_sift was built without lz4 support",
        ))
    }
}
pub fn lz4_try_compress(src: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        if src.is_empty() {
            return None;
        }
        let cap = sift_host_colz_bound(SIFT_CC_ALG_LZ4, src.len());
        if cap == 0 {
            return None;
        }
        let mut dst = vec![0u8; cap];
        let mut out_len = 0usize;
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_host_lz4_compress(
            src.as_ptr(),
            src.len(),
            dst.as_mut_ptr(),
            dst.len(),
            &mut out_len,
            eb.as_mut_ptr(),
        );
        if st.is_ok() && out_len > 0 && out_len < src.len() {
            dst.truncate(out_len);
            Some(dst)
        } else {
            None
        }
    }
}
pub fn lz4_decompress_exact(src: &[u8], dst: &mut [u8]) -> bool {
    if dst.is_empty() {
        return true;
    }
    let mut eb = SiftErrBuf::uninit_header();
    let st = unsafe {
        sift_host_lz4_decompress(
            src.as_ptr(),
            src.len(),
            dst.as_mut_ptr(),
            dst.len(),
            eb.as_mut_ptr(),
        )
    };
    st.is_ok()
}
/* ---- extrema_wire.h helpers ---- */
#[inline]
pub const fn ext_top2_min_rows(ext_mode: u8) -> u32 {
    if (ext_mode & SIFT_EXT_WIRE_TOP2_FULL) != 0 {
        2
    } else {
        SIFT_EXT_TOP2_MIN_ROWS
    }
}
#[inline]
pub const fn ext_wire_mode(flags: u16) -> u8 {
    (if (flags & SIFT_SCUBE_EXTREMA_COUNTS) != 0 {
        SIFT_EXT_WIRE_COUNTS
    } else {
        0
    }) | (if (flags & SIFT_SCUBE_EXTREMA_TOP2) != 0 {
        SIFT_EXT_WIRE_TOP2
    } else {
        0
    })
}
#[inline]
const fn ext_pack_cnt(p: u32) -> u8 {
    (p >> 24) as u8
}
#[inline]
const fn ext_pack_delta(p: u32) -> u32 {
    p & (SIFT_EXT_TOP2_DELTA_MAX as u32)
}
#[inline]
const fn ext_pack_make(delta: u32, cnt: u8) -> u32 {
    if cnt == 0 || delta == 0 || delta > (SIFT_EXT_TOP2_DELTA_MAX as u32) {
        0
    } else {
        ((cnt as u32) << 24) | delta
    }
}
#[inline]
const fn ext_want_top2_bound(cnt: u64, cnt2: u64) -> bool {
    cnt > 0 && cnt <= SIFT_EXT_TOP2_MAX_CNT && cnt2 > 0
}
fn cube_dims_any_ext(a: &SiftScopeCubeAccC, check_top2: bool, top2_min: u32) -> bool {
    unsafe {
        if !a.shape.minmax {
            return false;
        }
        let ndims = usize::from(a.shape.ndims);
        let ndall = ndims + usize::from(a.shape.nrollups);
        for i in 0..ndall {
            let d = if i < ndims {
                &a.dim[i]
            } else {
                &a.rollup[i - ndims]
            };
            let nk = u32::from(d.nk);
            for g in 0..d.ngroups {
                let rec = dim_rec(&a.shape, d, g);
                let gm = rec_m_mut(rec, nk);
                let ge = rec_ext_mut(&a.shape, rec, nk);
                for m in 0..usize::from(a.shape.nmeas) {
                    let (nn, ext) = ((*gm.add(m)).nn, *ge.add(m));
                    let hit = if check_top2 {
                        nn >= u64::from(top2_min)
                            && (ext_want_top2_bound(
                                u64::from(ext.min_cnt),
                                u64::from(ext_pack_cnt(ext.min2_pack)),
                            ) || ext_want_top2_bound(
                                u64::from(ext.max_cnt),
                                u64::from(ext_pack_cnt(ext.max2_pack)),
                            ))
                    } else {
                        nn > 0 && (ext.min_cnt == 0 || ext.max_cnt == 0)
                    };
                    if hit {
                        return true;
                    }
                }
            }
        }
        false
    }
}
pub fn cube_has_ext_top2(a: &SiftScopeCubeAccC, top2_min: u32) -> bool {
    if top2_min == 0 || a.row_count < u64::from(top2_min) {
        return false;
    }
    for m in 0..u32::from(a.shape.nmeas) {
        let l = leaf_at(a, m);
        if a.row_count < l.nnull.saturating_add(u64::from(top2_min))
            || (l.zflags & SIFT_SLA_SKIP) != 0
            || mm_test(a.shape.float_meas, m)
        {
            continue;
        }
        if ext_want_top2_bound(u64::from(l.min_cnt), u64::from(ext_pack_cnt(l.min2_pack)))
            || ext_want_top2_bound(u64::from(l.max_cnt), u64::from(ext_pack_cnt(l.max2_pack)))
        {
            return true;
        }
    }
    cube_dims_any_ext(a, true, top2_min)
}
pub fn cube_has_exact_counts(a: &SiftScopeCubeAccC) -> bool {
    if a.row_count == 0 {
        return false;
    }
    if a.has_time && (a.time_nn == 0 || a.time_min_cnt == 0 || a.time_max_cnt == 0) {
        return false;
    }
    for m in 0..u32::from(a.shape.nmeas) {
        let l = leaf_at(a, m);
        if a.row_count > l.nnull
            && (l.zflags & SIFT_SLA_SKIP) == 0
            && (l.min_cnt == 0 || l.max_cnt == 0)
        {
            return false;
        }
    }
    !cube_dims_any_ext(a, false, 0)
}
#[inline]
fn wire_get_cnt_p2(c: &mut WireCurC) -> u64 {
    let v = c.get_var();
    if c.bad || v > u64::MAX - 2 {
        c.bad = true;
        return 0;
    }
    v + 2
}
pub fn put_time_counts(out: &mut Vec<u8>, a: &SiftScopeCubeAccC) {
    if !a.has_time {
        return;
    }
    put_var(out, a.time_nn);
    if a.time_min != a.time_max {
        let tm = u8::from(a.time_min_cnt >= 2) | (u8::from(a.time_max_cnt >= 2) << 1);
        put_u8(out, tm);
        if (tm & 1) != 0 {
            put_var(out, a.time_min_cnt - 2);
        }
        if (tm & 2) != 0 {
            put_var(out, a.time_max_cnt - 2);
        }
    }
}
pub fn get_time_counts(c: &mut WireCurC, a: &mut SiftScopeCubeAccC) {
    if !a.has_time {
        return;
    }
    a.time_nn = c.get_var();
    if c.bad || a.time_nn == 0 || a.time_nn > a.row_count {
        c.bad = true;
        return;
    }
    if a.time_min == a.time_max {
        a.time_min_cnt = a.time_nn;
        a.time_max_cnt = a.time_nn;
        return;
    }
    let tm = c.get_u8();
    if c.bad || (tm & !3) != 0 {
        c.bad = true;
        return;
    }
    a.time_min_cnt = if (tm & 1) != 0 { wire_get_cnt_p2(c) } else { 1 };
    a.time_max_cnt = if (tm & 2) != 0 { wire_get_cnt_p2(c) } else { 1 };
    if !c.bad && (a.time_min_cnt > a.time_nn || a.time_max_cnt > a.time_nn - a.time_min_cnt) {
        c.bad = true;
    }
}
pub fn put_leaf_ext_counts(out: &mut Vec<u8>, a: &SiftScopeCubeAccC) {
    let (mut min_mask, mut max_mask) = (SiftMeasMaskC::default(), SiftMeasMaskC::default());
    for m in 0..u32::from(a.shape.nmeas) {
        let l = leaf_at(a, m);
        if a.row_count <= l.nnull
            || (l.zflags & SIFT_SLA_SKIP) != 0
            || meas_cmp_shape(&a.shape, m, l.min, l.max) == 0
        {
            continue;
        }
        if l.min_cnt >= 2 {
            mm_set(&mut min_mask, m);
        }
        if l.max_cnt >= 2 {
            mm_set(&mut max_mask, m);
        }
    }
    put_mm(out, min_mask, u32::from(a.shape.nmeas));
    put_mm(out, max_mask, u32::from(a.shape.nmeas));
    for side in 0..2 {
        let mask = if side == 0 { min_mask } else { max_mask };
        for m in 0..u32::from(a.shape.nmeas) {
            if mm_test(mask, m) {
                let l = leaf_at(a, m);
                let cnt = if side == 0 { l.min_cnt } else { l.max_cnt };
                put_var(out, u64::from(cnt - 2));
            }
        }
    }
}
pub fn get_leaf_ext_counts(c: &mut WireCurC, a: &mut SiftScopeCubeAccC) {
    unsafe {
        let nmeas = u32::from(a.shape.nmeas);
        let min_mask = c.get_mm(nmeas);
        let max_mask = c.get_mm(nmeas);
        let mut nonconst = SiftMeasMaskC::default();
        if c.bad {
            return;
        }
        for m in 0..nmeas {
            let l = &mut *a.leaf.add(m as usize);
            let nn = a.row_count.saturating_sub(l.nnull);
            if nn == 0 || (l.zflags & SIFT_SLA_SKIP) != 0 {
                continue;
            }
            if meas_cmp_shape(&a.shape, m, l.min, l.max) == 0 {
                let v = if nn <= u64::from(u32::MAX) {
                    nn as u32
                } else {
                    0
                };
                l.min_cnt = v;
                l.max_cnt = v;
            } else {
                mm_set(&mut nonconst, m);
                l.min_cnt = 1;
                l.max_cnt = 1;
            }
        }
        if mm_any(mm_andnot(mm_or(min_mask, max_mask), nonconst)) {
            c.bad = true;
            return;
        }
        for side in 0..2 {
            if c.bad {
                break;
            }
            let mask = if side == 0 { min_mask } else { max_mask };
            for m in 0..nmeas {
                if c.bad {
                    break;
                }
                if mm_test(mask, m) {
                    let v = wire_get_cnt_p2(c);
                    if v > u64::from(u32::MAX) {
                        c.bad = true;
                        break;
                    }
                    let l = &mut *a.leaf.add(m as usize);
                    if side == 0 {
                        l.min_cnt = v as u32;
                    } else {
                        l.max_cnt = v as u32;
                    }
                }
            }
        }
        for m in 0..nmeas {
            if c.bad {
                break;
            }
            if mm_test(nonconst, m) {
                let l = &*a.leaf.add(m as usize);
                let nn = a.row_count - l.nnull;
                if u64::from(l.min_cnt) > nn || u64::from(l.max_cnt) > nn - u64::from(l.min_cnt) {
                    c.bad = true;
                }
            }
        }
    }
}
#[inline]
fn put_top2_pack(out: &mut Vec<u8>, pack: u32) {
    put_var(out, u64::from(ext_pack_delta(pack)));
    put_var(out, u64::from(ext_pack_cnt(pack) - 1));
}
#[inline]
fn get_top2_pack(c: &mut WireCurC, max_cnt2: u64, pack: &mut u32) {
    let d = c.get_var();
    let v = c.get_var();
    if c.bad
        || d == 0
        || d > SIFT_EXT_TOP2_DELTA_MAX
        || v >= SIFT_EXT_TOP2_CNT_SAT as u64
        || (v + 1 < SIFT_EXT_TOP2_CNT_SAT as u64 && v + 1 > max_cnt2)
    {
        c.bad = true;
        return;
    }
    *pack = ext_pack_make(d as u32, (v + 1) as u8);
}
pub fn put_leaf_ext_top2(out: &mut Vec<u8>, a: &SiftScopeCubeAccC, top2_min: u32) {
    let (nmeas, mut min2_mask) = (u32::from(a.shape.nmeas), SiftMeasMaskC::default());
    let mut max2_mask = SiftMeasMaskC::default();
    for m in 0..nmeas {
        let l = leaf_at(a, m);
        if a.row_count < l.nnull.saturating_add(u64::from(top2_min))
            || (l.zflags & SIFT_SLA_SKIP) != 0
            || mm_test(a.shape.float_meas, m)
            || meas_cmp_shape(&a.shape, m, l.min, l.max) == 0
        {
            continue;
        }
        if ext_want_top2_bound(u64::from(l.min_cnt), u64::from(ext_pack_cnt(l.min2_pack))) {
            mm_set(&mut min2_mask, m);
        }
        if ext_want_top2_bound(u64::from(l.max_cnt), u64::from(ext_pack_cnt(l.max2_pack))) {
            mm_set(&mut max2_mask, m);
        }
    }
    put_mm(out, min2_mask, nmeas);
    put_mm(out, max2_mask, nmeas);
    for m in 0..nmeas {
        let l = leaf_at(a, m);
        if mm_test(min2_mask, m) {
            put_top2_pack(out, l.min2_pack);
        }
        if mm_test(max2_mask, m) {
            put_top2_pack(out, l.max2_pack);
        }
    }
}
pub fn get_leaf_ext_top2(c: &mut WireCurC, a: &mut SiftScopeCubeAccC) {
    let nmeas = u32::from(a.shape.nmeas);
    let min2_mask = c.get_mm(nmeas);
    let max2_mask = c.get_mm(nmeas);
    if c.bad {
        return;
    }
    for m in 0..nmeas {
        if c.bad {
            break;
        }
        let l = unsafe { &mut *a.leaf.add(m as usize) };
        let nn = a.row_count.saturating_sub(l.nnull);
        if mm_test(min2_mask, m) {
            get_top2_pack(c, nn.saturating_sub(u64::from(l.min_cnt)), &mut l.min2_pack);
        }
        if mm_test(max2_mask, m) {
            get_top2_pack(c, nn.saturating_sub(u64::from(l.max_cnt)), &mut l.max2_pack);
        }
    }
}
fn dim_ext_nonconst(a: &SiftScopeCubeAccC, d: &SiftScopeDimC, m: u32, fill_const: bool) -> u32 {
    unsafe {
        let (mut nnc, nk) = (0u32, u32::from(d.nk));
        for g in 0..d.ngroups {
            let rec = dim_rec(&a.shape, d, g);
            let (nn, ext) = (
                (*rec_m_mut(rec, nk).add(m as usize)).nn,
                &mut *rec_ext_mut(&a.shape, rec, nk).add(m as usize),
            );
            if nn == 0 {
                continue;
            }
            if meas_cmp_shape(&a.shape, m, ext.min, ext.max) == 0 {
                if fill_const {
                    let v = if nn <= u64::from(u32::MAX) {
                        nn as u32
                    } else {
                        0
                    };
                    ext.min_cnt = v;
                    ext.max_cnt = v;
                }
                continue;
            }
            nnc += 1;
        }
        nnc
    }
}
pub fn put_dim_ext_counts(out: &mut Vec<u8>, a: &SiftScopeCubeAccC, d: &SiftScopeDimC, m: u32) {
    unsafe {
        let nnc = dim_ext_nonconst(a, d, m, false);
        if nnc == 0 {
            return;
        }
        let nk = u32::from(d.nk);
        let nbytes = (nnc as usize * 2).div_ceil(8);
        let mut bits = vec![0u8; nbytes];
        let mut k = 0usize;
        for g in 0..d.ngroups {
            let rec = dim_rec(&a.shape, d, g);
            let nn = (*rec_m_mut(rec, nk).add(m as usize)).nn;
            let ext = *rec_ext_mut(&a.shape, rec, nk).add(m as usize);
            if nn == 0 || ext.min == ext.max || meas_cmp_shape(&a.shape, m, ext.min, ext.max) == 0 {
                continue;
            }
            if ext.min_cnt >= 2 {
                bits[(k * 2) >> 3] |= 1u8 << ((k * 2) & 7);
            }
            if ext.max_cnt >= 2 {
                bits[(k * 2 + 1) >> 3] |= 1u8 << ((k * 2 + 1) & 7);
            }
            k += 1;
        }
        out.extend_from_slice(&bits);
        for g in 0..d.ngroups {
            let rec = dim_rec(&a.shape, d, g);
            let nn = (*rec_m_mut(rec, nk).add(m as usize)).nn;
            let ext = *rec_ext_mut(&a.shape, rec, nk).add(m as usize);
            if nn == 0 || ext.min == ext.max || meas_cmp_shape(&a.shape, m, ext.min, ext.max) == 0 {
                continue;
            }
            if ext.min_cnt >= 2 {
                put_var(out, u64::from(ext.min_cnt - 2));
            }
            if ext.max_cnt >= 2 {
                put_var(out, u64::from(ext.max_cnt - 2));
            }
        }
    }
}
pub fn get_dim_ext_counts_nnc(
    c: &mut WireCurC,
    a: &SiftScopeCubeAccC,
    d: &SiftScopeDimC,
    m: u32,
    nnc: u32,
) {
    unsafe {
        if nnc == 0 {
            return;
        }
        let nk = u32::from(d.nk);
        let nbytes = (nnc as usize * 2).div_ceil(8);
        let mut stack_bits = [0u8; 256];
        let mut heap_bits = Vec::new();
        let bits: &mut [u8] = if nbytes <= stack_bits.len() {
            &mut stack_bits[..nbytes]
        } else {
            heap_bits.resize(nbytes, 0);
            &mut heap_bits[..nbytes]
        };
        c.get_bytes(bits);
        let gs = crate::f2::cube::extrema::rec_size(&a.shape, nk);
        let mi = m as usize;
        let m_off = (nk as usize + 1) * size_of::<i64>()
            + mi * size_of::<crate::f2::cube::abi::SiftScopeGroupMC>();
        let e_off = (nk as usize + 1) * size_of::<i64>()
            + usize::from(a.shape.nmeas) * size_of::<crate::f2::cube::abi::SiftScopeGroupMC>()
            + mi * size_of::<crate::f2::cube::abi::SiftScopeGroupExtC>();
        let mut rec = d.groups;
        let mut k = 0usize;
        for _ in 0..d.ngroups {
            if c.bad {
                break;
            }
            let nn = (*rec.add(m_off).cast::<crate::f2::cube::abi::SiftScopeGroupMC>()).nn;
            let ext = &mut *rec
                .add(e_off)
                .cast::<crate::f2::cube::abi::SiftScopeGroupExtC>();
            rec = rec.add(gs);
            if nn == 0 || ext.min == ext.max || meas_cmp_shape(&a.shape, m, ext.min, ext.max) == 0 {
                continue;
            }
            let lo = if ((bits[(k * 2) >> 3] >> ((k * 2) & 7)) & 1) != 0 {
                wire_get_cnt_p2(c)
            } else {
                1
            };
            let hi = if ((bits[(k * 2 + 1) >> 3] >> ((k * 2 + 1) & 7)) & 1) != 0 {
                wire_get_cnt_p2(c)
            } else {
                1
            };
            if !c.bad
                && (lo > u64::from(u32::MAX) || hi > u64::from(u32::MAX) || lo > nn || hi > nn - lo)
            {
                c.bad = true;
            }
            ext.min_cnt = lo as u32;
            ext.max_cnt = hi as u32;
            k += 1;
        }
    }
}
pub fn skip_dim_ext_counts(c: &mut WireCurC, nnc: u32) {
    if nnc == 0 {
        return;
    }
    let nbits = (nnc as usize) * 2;
    let nbytes = nbits.div_ceil(8);
    if c.avail() < nbytes {
        c.bad = true;
        c.p = c.end;
        return;
    }
    let sl = unsafe { sift_pg_base::guard::opt_slice(c.p.cast::<u8>(), nbytes) };
    let mut nvars = 0u64;
    let full = nbits >> 3;
    for &b in &sl[..full] {
        nvars += u64::from(b.count_ones());
    }
    if (nbits & 7) != 0 {
        let mask = (1u8 << (nbits & 7)) - 1;
        nvars += u64::from((sl[full] & mask).count_ones());
    }
    c.p = unsafe { c.p.add(nbytes) };
    c.skip_vars(nvars);
}
pub fn skip_dim_ext_top2(c: &mut WireCurC, ngroups: u32) {
    let n = c.get_var();
    if c.bad || n > u64::from(ngroups) {
        c.bad = true;
        return;
    }
    for _ in 0..n {
        if c.bad {
            break;
        }
        let _dg = c.get_var();
        let sb = c.get_u8();
        if c.bad || (sb & !3) != 0 || sb == 0 {
            c.bad = true;
            return;
        }
        if (sb & 1) != 0 {
            c.skip_vars(2);
        }
        if (sb & 2) != 0 {
            c.skip_vars(2);
        }
    }
}
pub fn put_dim_ext_top2(
    out: &mut Vec<u8>,
    a: &SiftScopeCubeAccC,
    d: &SiftScopeDimC,
    m: u32,
    top2_min: u32,
) {
    unsafe {
        if mm_test(a.shape.float_meas, m) {
            put_var(out, 0);
            return;
        }
        let (nk, mut n) = (u32::from(d.nk), 0u32);
        for g in 0..d.ngroups {
            let rec = dim_rec(&a.shape, d, g);
            let nn = (*rec_m_mut(rec, nk).add(m as usize)).nn;
            let ext = *rec_ext_mut(&a.shape, rec, nk).add(m as usize);
            if nn < u64::from(top2_min) || meas_cmp_shape(&a.shape, m, ext.min, ext.max) == 0 {
                continue;
            }
            if ext_want_top2_bound(
                u64::from(ext.min_cnt),
                u64::from(ext_pack_cnt(ext.min2_pack)),
            ) || ext_want_top2_bound(
                u64::from(ext.max_cnt),
                u64::from(ext_pack_cnt(ext.max2_pack)),
            ) {
                n += 1;
            }
        }
        put_var(out, u64::from(n));
        if n == 0 {
            return;
        }
        let mut prev_g = 0u32;
        for g in 0..d.ngroups {
            let rec = dim_rec(&a.shape, d, g);
            let nn = (*rec_m_mut(rec, nk).add(m as usize)).nn;
            let ext = *rec_ext_mut(&a.shape, rec, nk).add(m as usize);
            if nn < u64::from(top2_min) || meas_cmp_shape(&a.shape, m, ext.min, ext.max) == 0 {
                continue;
            }
            let sb = u8::from(ext_want_top2_bound(
                u64::from(ext.min_cnt),
                u64::from(ext_pack_cnt(ext.min2_pack)),
            )) | (u8::from(ext_want_top2_bound(
                u64::from(ext.max_cnt),
                u64::from(ext_pack_cnt(ext.max2_pack)),
            )) << 1);
            if sb == 0 {
                continue;
            }
            put_var(out, u64::from(g - prev_g));
            prev_g = g;
            put_u8(out, sb);
            if (sb & 1) != 0 {
                put_top2_pack(out, ext.min2_pack);
            }
            if (sb & 2) != 0 {
                put_top2_pack(out, ext.max2_pack);
            }
        }
    }
}
pub fn get_dim_ext_top2(c: &mut WireCurC, a: &SiftScopeCubeAccC, d: &SiftScopeDimC, m: u32) {
    unsafe {
        let n = c.get_var();
        if c.bad || n > u64::from(d.ngroups) {
            c.bad = true;
            return;
        }
        let (nk, mut g) = (u32::from(d.nk), 0u64);
        for _ in 0..n {
            if c.bad {
                break;
            }
            let dg = c.get_var();
            let sb = c.get_u8();
            g = g.wrapping_add(dg);
            if c.bad || g >= u64::from(d.ngroups) || (sb & !3) != 0 || sb == 0 {
                c.bad = true;
                return;
            }
            let rec = dim_rec(&a.shape, d, g as u32);
            let (nn, ext) = (
                (*rec_m_mut(rec, nk).add(m as usize)).nn,
                &mut *rec_ext_mut(&a.shape, rec, nk).add(m as usize),
            );
            if (sb & 1) != 0 {
                get_top2_pack(
                    c,
                    nn.saturating_sub(u64::from(ext.min_cnt)),
                    &mut ext.min2_pack,
                );
            }
            if (sb & 2) != 0 {
                get_top2_pack(
                    c,
                    nn.saturating_sub(u64::from(ext.max_cnt)),
                    &mut ext.max2_pack,
                );
            }
        }
    }
}
