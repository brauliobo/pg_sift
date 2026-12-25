//! C-ABI FFI exports for `SEC_MERGEABLE_STATS` (`src/col/f2/mstats.h`) reader,
//! hash/HLL primitives, and histogram merger, part 1 of 2 (with `mstats_build.rs`).

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

pub const SIFT_MSTATS_MAGIC: u32 = 0x3254_534D; // "MST2"
pub const SIFT_MSTATS_VERSION: u16 = 1;
pub const SIFT_MSTATS_NDV_REGS: usize = 256;
pub const SIFT_MSTATS_MCV_MAX: usize = 16;
pub const SIFT_MSTATS_HIST_BINS: usize = 16;
pub const SIFT_MSTATS_JOINT_MAX: usize = 8;

pub const SIFT_MCOL_HAS_NDV: u16 = 1 << 0;
pub const SIFT_MCOL_HAS_MCV: u16 = 1 << 1;
pub const SIFT_MCOL_HAS_HIST: u16 = 1 << 2;
pub const SIFT_MCOL_IS_HASH: u16 = 1 << 3;
pub const SIFT_MCOL_NDV_EXACT: u16 = 1 << 4;
pub const SIFT_MCOL_HIST_REST: u16 = 1 << 5;

/// C-ABI mirror of `SiftMStatsHdr` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMStatsHdr {
    pub magic: u32,
    pub version: u16,
    pub ncols: u16,
    pub ngranules: u32,
    pub njoints: u16,
    pub flags: u16,
    pub total_rows: u64,
}

/// C-ABI mirror of `SiftMStatsCol` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMStatsCol {
    pub flags: u16,
    pub n_mcv: u8,
    pub n_hist: u8,
    pub est_ndv: u32,
    pub nonnull_rows: u64,
    pub ndv_off: u32,
    pub mcv_off: u32,
    pub hist_off: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftMStatsMcv` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMStatsMcv {
    pub val_or_hash: u64,
    pub count: u64,
}

/// C-ABI mirror of `SiftMStatsJoint` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMStatsJoint {
    pub col_a: u16,
    pub col_b: u16,
    pub est_ndv: u32,
    pub ndv_off: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftMStatsNdv` (256 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftMStatsNdv {
    pub reg: [u8; SIFT_MSTATS_NDV_REGS],
}

impl SiftMStatsNdv {
    pub const fn zeroed() -> Self {
        Self {
            reg: [0u8; SIFT_MSTATS_NDV_REGS],
        }
    }
}

/// C-ABI mirror of `SiftMStats` in `src/col/f2/mstats.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftMStatsC {
    pub base: *const u8,
    pub len: u64,
    pub hdr: SiftMStatsHdr,
    pub cols: *const u8,
    pub joints: *const u8,
}

impl SiftMStatsC {
    pub fn zeroed() -> Self {
        Self {
            base: ptr::null(),
            len: 0,
            hdr: SiftMStatsHdr::default(),
            cols: ptr::null(),
            joints: ptr::null(),
        }
    }
}

/// C-ABI mirror of `SiftMStatsHistSrc` in `src/col/f2/mstats.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftMStatsHistSrc {
    pub fences: *const i64,
    pub nb: u8,
    pub rest: bool,
    pub rows: f64,
    pub weight: f64,
    pub mcvs: *const SiftMStatsMcv,
    pub n_mcv: i32,
}

#[inline]
pub(crate) const fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[inline]
fn hist_below(f: &[i64], nb: usize, t: f64) -> f64 {
    let mut a = f[0] as f64;
    if t <= a {
        return 0.0;
    }
    for b in 0..nb {
        let c = (f[b + 1] as f64) + if b + 1 < nb { 0.5 } else { 1.0 };
        if t < c {
            return (b as f64 + (t - a) / (c - a)) / (nb as f64);
        }
        a = c;
    }
    1.0
}

#[inline]
fn hist_range(f: &[i64], nb: usize, lo: i64, hi: i64) -> f64 {
    (hist_below(f, nb, (hi as f64) + 1.0) - hist_below(f, nb, lo as f64)).max(0.0)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_mstats_hash_i64(v: i64) -> u64 {
    mix64(v as u64)
}

/// # Safety
/// `p` must be readable for `len` bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_hash_bytes(p: *const c_void, len: u32) -> u64 {
    let bytes = if len == 0 || p.is_null() {
        &[][..]
    } else {
        // SAFETY: `p` is readable for `len` bytes.
        unsafe { slice::from_raw_parts(p.cast::<u8>(), len as usize) }
    };
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    mix64(h ^ u64::from(len))
}

/// # Safety
/// `s` must point to a valid `SiftMStatsNdv`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_ndv_add_hash(s: *mut SiftMStatsNdv, h: u64) {
    if s.is_null() {
        return;
    }
    let idx = (h >> 56) as usize;
    let rank = (((h << 8) | (1u64 << 7)).leading_zeros() + 1) as u8;
    // SAFETY: `s` is valid writable `SiftMStatsNdv`.
    let sr = unsafe { &mut *s };
    if rank > sr.reg[idx] {
        sr.reg[idx] = rank;
    }
}

/// # Safety
/// `dst` and `src` must point to valid `SiftMStatsNdv`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_ndv_merge(dst: *mut SiftMStatsNdv, src: *const SiftMStatsNdv) {
    if dst.is_null() || src.is_null() {
        return;
    }
    // SAFETY: `dst` and `src` are valid.
    let (d, s) = unsafe { (&mut *dst, &*src) };
    for i in 0..SIFT_MSTATS_NDV_REGS {
        if s.reg[i] > d.reg[i] {
            d.reg[i] = s.reg[i];
        }
    }
}

/// # Safety
/// `s` must point to a valid `SiftMStatsNdv`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_ndv_estimate(s: *const SiftMStatsNdv) -> u64 {
    if s.is_null() {
        return 0;
    }
    // SAFETY: `s` is valid.
    let sr = unsafe { &*s };
    let m = SIFT_MSTATS_NDV_REGS as f64;
    let mut sum = 0.0f64;
    let mut zeros = 0i32;
    for &r in &sr.reg {
        sum += f64::from_bits(((1023i64 - i64::from(r)) as u64) << 52);
        if r == 0 {
            zeros += 1;
        }
    }
    if zeros == SIFT_MSTATS_NDV_REGS as i32 {
        return 0;
    }
    let mut e = (0.7213 / (1.0 + 1.079 / m)) * m * m / sum;
    if e <= 2.5 * m && zeros > 0 {
        e = m * (m / f64::from(zeros)).ln();
    }
    (e + 0.5) as u64
}

#[inline]
const fn range_ok(off: u64, sz: u64, total: u64) -> bool {
    off <= total && sz <= total - off
}

/// # Safety
/// `blob` must be readable for `len` bytes; `ms` must be valid writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_open(
    blob: *const c_void,
    len: u64,
    ncols: u16,
    ngranules: u32,
    ms: *mut SiftMStatsC,
) -> *const c_char {
    if blob.is_null() || (len as usize) < core::mem::size_of::<SiftMStatsHdr>() {
        return c"the mergeable statistics are shorter than their header".as_ptr();
    }
    // SAFETY: `blob` has at least header bytes.
    let hdr = unsafe { ptr::read_unaligned(blob.cast::<SiftMStatsHdr>()) };
    if hdr.magic != SIFT_MSTATS_MAGIC || hdr.version != SIFT_MSTATS_VERSION {
        return c"the mergeable statistics have another magic or version".as_ptr();
    }
    if hdr.flags != 0 {
        return c"the mergeable statistics have flags this build does not know".as_ptr();
    }
    if hdr.ncols != ncols || (ngranules != 0 && hdr.ngranules != ngranules) {
        return c"the mergeable statistics are of another schema or part than the one read"
            .as_ptr();
    }
    if usize::from(hdr.njoints) > SIFT_MSTATS_JOINT_MAX {
        return c"the mergeable statistics have more joint pairs than allowed".as_ptr();
    }
    let dir_end = (core::mem::size_of::<SiftMStatsHdr>() as u64)
        + u64::from(hdr.ncols) * (core::mem::size_of::<SiftMStatsCol>() as u64)
        + u64::from(hdr.njoints) * (core::mem::size_of::<SiftMStatsJoint>() as u64);
    if dir_end > len {
        return c"the mergeable statistics directory extends past the section".as_ptr();
    }
    let base = blob.cast::<u8>();
    // SAFETY: `dir_end <= len`, so `cols` and `joints` lie within `blob`.
    let cols = unsafe { base.add(core::mem::size_of::<SiftMStatsHdr>()) };
    // SAFETY: `dir_end <= len`.
    let joints =
        unsafe { cols.add(usize::from(hdr.ncols) * core::mem::size_of::<SiftMStatsCol>()) };
    let local = SiftMStatsC {
        base,
        len,
        hdr,
        cols,
        joints,
    };
    for c in 0..usize::from(hdr.ncols) {
        // SAFETY: `c < hdr.ncols`.
        let mc = unsafe { sift_mstats_col_get(&local, c as i32) };
        if usize::from(mc.n_mcv) > SIFT_MSTATS_MCV_MAX
            || (mc.n_hist != 0 && usize::from(mc.n_hist) != SIFT_MSTATS_HIST_BINS)
        {
            return c"the mergeable statistics have invalid MCV or histogram counts".as_ptr();
        }
        if (mc.flags & SIFT_MCOL_HAS_NDV) != 0
            && (u64::from(mc.ndv_off) < dir_end
                || !range_ok(u64::from(mc.ndv_off), SIFT_MSTATS_NDV_REGS as u64, len))
        {
            return c"the mergeable statistics NDV sketch lies outside the section".as_ptr();
        }
        if (mc.flags & SIFT_MCOL_HAS_MCV) != 0
            && mc.n_mcv > 0
            && (u64::from(mc.mcv_off) < dir_end
                || !range_ok(
                    u64::from(mc.mcv_off),
                    u64::from(mc.n_mcv) * (core::mem::size_of::<SiftMStatsMcv>() as u64),
                    len,
                ))
        {
            return c"the mergeable statistics MCV list lies outside the section".as_ptr();
        }
        if (mc.flags & SIFT_MCOL_HAS_HIST) != 0
            && mc.n_hist > 0
            && (u64::from(mc.hist_off) < dir_end
                || !range_ok(u64::from(mc.hist_off), (u64::from(mc.n_hist) + 1) * 8, len))
        {
            return c"the mergeable statistics histogram lies outside the section".as_ptr();
        }
    }
    for j in 0..usize::from(hdr.njoints) {
        // SAFETY: `j < hdr.njoints`.
        let mj = unsafe { sift_mstats_joint_get(&local, j as i32) };
        if mj.col_a >= hdr.ncols || mj.col_b >= hdr.ncols || mj.col_a == mj.col_b {
            return c"the mergeable statistics joint pair names an invalid column".as_ptr();
        }
        if u64::from(mj.ndv_off) < dir_end
            || !range_ok(u64::from(mj.ndv_off), SIFT_MSTATS_NDV_REGS as u64, len)
        {
            return c"the mergeable statistics joint NDV sketch lies outside the section".as_ptr();
        }
    }
    if !ms.is_null() {
        // SAFETY: `ms` is valid writable storage.
        unsafe { ptr::write(ms, local) };
    }
    ptr::null()
}

/// # Safety
/// `ms` must be opened; `0 <= c < ms.hdr.ncols`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_col_get(ms: *const SiftMStatsC, c: i32) -> SiftMStatsCol {
    if ms.is_null() || c < 0 {
        return SiftMStatsCol::default();
    }
    // SAFETY: `ms.cols` holds `ncols` records.
    unsafe {
        ptr::read_unaligned(
            (*ms)
                .cols
                .add((c as usize) * core::mem::size_of::<SiftMStatsCol>())
                .cast::<SiftMStatsCol>(),
        )
    }
}

/// # Safety
/// `ms` must be opened; `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_col_ndv(
    ms: *const SiftMStatsC,
    c: i32,
    out: *mut SiftMStatsNdv,
) -> bool {
    if ms.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: `ms` is valid.
    let mc = unsafe { sift_mstats_col_get(ms, c) };
    if (mc.flags & SIFT_MCOL_HAS_NDV) == 0 || mc.ndv_off == 0 {
        return false;
    }
    // SAFETY: `ndv_off` validated by `sift_mstats_open`.
    unsafe {
        ptr::copy_nonoverlapping(
            (*ms).base.add(mc.ndv_off as usize),
            (*out).reg.as_mut_ptr(),
            SIFT_MSTATS_NDV_REGS,
        );
    }
    true
}

/// # Safety
/// `ms` must be opened; `out` must hold `max_out` entries when `max_out > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_col_mcvs(
    ms: *const SiftMStatsC,
    c: i32,
    out: *mut SiftMStatsMcv,
    max_out: i32,
) -> i32 {
    if ms.is_null() || out.is_null() || max_out <= 0 {
        return 0;
    }
    // SAFETY: `ms` is valid.
    let mc = unsafe { sift_mstats_col_get(ms, c) };
    if (mc.flags & SIFT_MCOL_HAS_MCV) == 0 || mc.n_mcv == 0 {
        return 0;
    }
    let n = i32::from(mc.n_mcv).min(max_out);
    for i in 0..(n as usize) {
        // SAFETY: `mcv_off` validated by `sift_mstats_open`; `out` holds `max_out` entries.
        unsafe {
            let src = (*ms)
                .base
                .add((mc.mcv_off as usize) + i * core::mem::size_of::<SiftMStatsMcv>());
            ptr::write(out.add(i), ptr::read_unaligned(src.cast::<SiftMStatsMcv>()));
        }
    }
    n
}

/// # Safety
/// `ms` must be opened; `fences_out` must hold `SIFT_MSTATS_HIST_BINS + 1` i64s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_col_hist(
    ms: *const SiftMStatsC,
    c: i32,
    fences_out: *mut i64,
) -> i32 {
    if ms.is_null() || fences_out.is_null() {
        return 0;
    }
    // SAFETY: `ms` is valid.
    let mc = unsafe { sift_mstats_col_get(ms, c) };
    if (mc.flags & SIFT_MCOL_HAS_HIST) == 0 || mc.n_hist == 0 {
        return 0;
    }
    let nf = usize::from(mc.n_hist) + 1;
    // SAFETY: `hist_off` validated by `sift_mstats_open`; `fences_out` holds `nf` i64s.
    unsafe {
        ptr::copy_nonoverlapping(
            (*ms).base.add(mc.hist_off as usize),
            fences_out.cast::<u8>(),
            nf * 8,
        );
    }
    i32::from(mc.n_hist)
}

/// # Safety
/// `ms` must be opened; `0 <= j < ms.hdr.njoints`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_joint_get(ms: *const SiftMStatsC, j: i32) -> SiftMStatsJoint {
    if ms.is_null() || j < 0 {
        return SiftMStatsJoint::default();
    }
    // SAFETY: `ms.joints` holds `njoints` entries.
    unsafe {
        ptr::read_unaligned(
            (*ms)
                .joints
                .add((j as usize) * core::mem::size_of::<SiftMStatsJoint>())
                .cast::<SiftMStatsJoint>(),
        )
    }
}

/// # Safety
/// `ms` must be opened; `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_joint_ndv(
    ms: *const SiftMStatsC,
    j: i32,
    out: *mut SiftMStatsNdv,
) -> bool {
    if ms.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: `ms` is valid.
    let mj = unsafe { sift_mstats_joint_get(ms, j) };
    if mj.ndv_off == 0 {
        return false;
    }
    // SAFETY: `ndv_off` validated by `sift_mstats_open`.
    unsafe {
        ptr::copy_nonoverlapping(
            (*ms).base.add(mj.ndv_off as usize),
            (*out).reg.as_mut_ptr(),
            SIFT_MSTATS_NDV_REGS,
        );
    }
    true
}

/// # Safety
/// `mc` must be valid; `mcvs` must hold `n_mcv` entries when `rest` is true and `n_mcv > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_hist_src(
    mc: *const SiftMStatsCol,
    fences: *const i64,
    nb: i32,
    mcvs: *const SiftMStatsMcv,
    n_mcv: i32,
    weight: f64,
) -> SiftMStatsHistSrc {
    // SAFETY: caller guarantees valid `mc`.
    let m = unsafe { &*mc };
    let rest = (m.flags & SIFT_MCOL_HIST_REST) != 0;
    let mut rows = m.nonnull_rows as f64;
    if rest && !mcvs.is_null() && n_mcv > 0 {
        for i in 0..(n_mcv as usize) {
            // SAFETY: `mcvs` holds `n_mcv` entries.
            rows -= unsafe { (*mcvs.add(i)).count } as f64;
        }
    }
    SiftMStatsHistSrc {
        fences,
        nb: nb as u8,
        rest,
        rows: rows.max(0.0),
        weight,
        mcvs,
        n_mcv,
    }
}

fn hist_point(s: &SiftMStatsHistSrc, val_or_hash: u64, rest: bool, kept: &[u64]) -> bool {
    s.rest && !(rest && kept.contains(&val_or_hash))
}

unsafe fn merged_rows_le(srcs: &[SiftMStatsHistSrc], rest: bool, kept: &[u64], x: i64) -> f64 {
    let mut r = 0.0f64;
    for s in srcs {
        let nb = usize::from(s.nb);
        // SAFETY: `s.fences` holds `nb + 1` readable i64s.
        let fences = unsafe { slice::from_raw_parts(s.fences, nb + 1) };
        r += s.weight * s.rows * hist_range(fences, nb, i64::MIN, x);
        if !s.mcvs.is_null() && s.n_mcv > 0 {
            // SAFETY: `s.mcvs` holds `s.n_mcv` entries.
            let mcvs = unsafe { slice::from_raw_parts(s.mcvs, s.n_mcv as usize) };
            for m in mcvs {
                if (m.val_or_hash as i64) <= x && hist_point(s, m.val_or_hash, rest, kept) {
                    r += s.weight * (m.count as f64);
                }
            }
        }
    }
    r
}

/// # Safety
/// `src` holds `n` entries; `kept` holds `n_kept` entries; `out_fences` holds `17` i64s; `rest` is valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_merge_hists(
    src: *const SiftMStatsHistSrc,
    n: i32,
    kept: *const u64,
    n_kept: i32,
    out_fences: *mut i64,
    rest: *mut bool,
) -> bool {
    if rest.is_null() || out_fences.is_null() {
        return false;
    }
    if n <= 0 || src.is_null() {
        // SAFETY: `rest` is valid writable bool.
        unsafe { *rest = false };
        return false;
    }
    // SAFETY: `src` holds `n` valid entries.
    let srcs = unsafe { slice::from_raw_parts(src, n as usize) };
    let kept_slice = if n_kept <= 0 || kept.is_null() {
        &[][..]
    } else {
        // SAFETY: `kept` holds `n_kept` entries.
        unsafe { slice::from_raw_parts(kept, n_kept as usize) }
    };
    let all_rest = srcs.iter().all(|s| s.rest);
    // SAFETY: `rest` is valid writable bool.
    unsafe { *rest = all_rest };

    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    let mut total = 0.0f64;
    for s in srcs {
        let nb = usize::from(s.nb);
        // SAFETY: `s.fences` holds `nb + 1` i64s.
        let fences = unsafe { slice::from_raw_parts(s.fences, nb + 1) };
        lo = lo.min(fences[0]);
        hi = hi.max(fences[nb]);
        total += s.weight * s.rows;
        if !s.mcvs.is_null() && s.n_mcv > 0 {
            // SAFETY: `s.mcvs` holds `s.n_mcv` entries.
            let mcvs = unsafe { slice::from_raw_parts(s.mcvs, s.n_mcv as usize) };
            for m in mcvs {
                if hist_point(s, m.val_or_hash, all_rest, kept_slice) {
                    let v = m.val_or_hash as i64;
                    lo = lo.min(v);
                    hi = hi.max(v);
                    total += s.weight * (m.count as f64);
                }
            }
        }
    }
    if total <= 0.0 || lo > hi {
        return false;
    }
    // SAFETY: `out_fences` holds `SIFT_MSTATS_HIST_BINS + 1` writable i64s.
    let out = unsafe { slice::from_raw_parts_mut(out_fences, SIFT_MSTATS_HIST_BINS + 1) };
    out[0] = lo;
    out[SIFT_MSTATS_HIST_BINS] = hi;
    for b in 1..SIFT_MSTATS_HIST_BINS {
        let target = total * (b as f64) / (SIFT_MSTATS_HIST_BINS as f64);
        let mut a = lo;
        let mut c = hi;
        while a < c {
            let mid = a.wrapping_add(((c as u64).wrapping_sub(a as u64) / 2) as i64);
            // SAFETY: `srcs` entries are valid.
            if unsafe { merged_rows_le(srcs, all_rest, kept_slice, mid) } < target {
                a = mid + 1;
            } else {
                c = mid;
            }
        }
        out[b] = out[b - 1].max(a);
    }
    true
}
