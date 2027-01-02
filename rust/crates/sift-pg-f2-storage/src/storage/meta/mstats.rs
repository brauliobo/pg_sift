pub use crate::f2::storage::abi::consts::SIFT_MSTATS_JOINT_MAX;
use core::ffi::{CStr, c_char, c_void};
use core::mem::{MaybeUninit, offset_of, size_of};
use core::ptr;
use sift_abi::bytes::{u16_at, u32_at, u64_at};
pub use sift_f2_part::meta_mstats_abi_types::{
    SIFT_MCOL_HAS_HIST, SIFT_MCOL_HAS_MCV, SIFT_MCOL_HAS_NDV, SIFT_MCOL_HIST_REST, SIFT_MCOL_IS_HASH,
    SIFT_MCOL_NDV_EXACT, SIFT_MSTATS_HIST_BINS, SIFT_MSTATS_MAGIC, SIFT_MSTATS_MCV_MAX, SIFT_MSTATS_VERSION,
    SiftMStatsCol, SiftMStatsHdr, SiftMStatsJoint, SiftMStatsMcv,
};
pub(crate) use sift_pg_col::host::types::mix64;
pub use sift_pg_col::host::types::{SIFT_MSTATS_NDV_REGS, SiftMStatsNdv};
/// C-ABI mirror of `SiftMStats` in `src/col/f2/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMStatsC {
    base: *const u8,
    pub len: u64,
    pub hdr: SiftMStatsHdr,
    cols: *const u8,
    joints: *const u8,
}
sift_pg_base::from_zeros!(SiftMStatsC);
impl SiftMStatsC {
    pub fn zero() -> Self {
        Self { base: ptr::null(), len: 0, hdr: SiftMStatsHdr::default(), cols: ptr::null(), joints: ptr::null() }
    }
    #[inline]
    fn bytes(&self) -> &[u8] {
        // SAFETY: `mstats_open` sets `base` and `len` from a validated slice.
        unsafe { sift_pg_base::guard::opt_slice(self.base, self.len as usize) }
    }
}
#[derive(Clone, Copy, Default, Debug)]
pub struct SiftMStatsHistSrc<'a> {
    fences: &'a [i64],
    rest: bool,
    rows: f64,
    weight: f64,
    mcvs: &'a [SiftMStatsMcv],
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
pub fn sift_mstats_hash_i64(v: i64) -> u64 {
    mix64(v as u64)
}
pub unsafe extern "C" fn sift_mstats_hash_bytes(p: *const c_void, len: u32) -> u64 {
    let bytes = if len == 0 || p.is_null() {
        &[][..]
    } else {
        unsafe { sift_pg_base::guard::opt_slice(p.cast::<u8>(), len as usize) }
    };
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    mix64(h ^ u64::from(len))
}
pub(crate) fn sift_mstats_ndv_add_hash(sr: &mut SiftMStatsNdv, h: u64) {
    let idx = (h >> 56) as usize;
    let rank = (((h << 8) | (1u64 << 7)).leading_zeros() + 1) as u8;
    if rank > sr.reg[idx] {
        sr.reg[idx] = rank;
    }
}
pub fn sift_mstats_ndv_merge(dst: &mut SiftMStatsNdv, src: &SiftMStatsNdv) {
    let (d, s) = (&mut *dst, &*src);
    for i in 0..SIFT_MSTATS_NDV_REGS {
        if s.reg[i] > d.reg[i] {
            d.reg[i] = s.reg[i];
        }
    }
}
pub(crate) fn hll_estimate(regs: &[u8]) -> u64 {
    let m = regs.len() as f64;
    let (mut sum, mut zeros) = (0.0f64, 0usize);
    for &r in regs {
        sum += f64::from_bits(((1023i64 - i64::from(r)) as u64) << 52);
        if r == 0 {
            zeros += 1;
        }
    }
    if zeros == regs.len() {
        return 0;
    }
    let mut e = (0.7213 / (1.0 + 1.079 / m)) * m * m / sum;
    if e <= 2.5 * m && zeros > 0 {
        e = m * (m / (zeros as f64)).ln();
    }
    (e + 0.5) as u64
}
pub fn sift_mstats_ndv_estimate(sr: &SiftMStatsNdv) -> u64 {
    hll_estimate(&sr.reg)
}
#[inline]
const fn range_ok(off: u64, sz: u64, total: u64) -> bool {
    off <= total && sz <= total - off
}
pub(crate) fn mstats_open(bytes: &[u8], ncols: u16, ngranules: u32) -> Result<SiftMStatsC, &'static CStr> {
    let len = bytes.len() as u64;
    if bytes.len() < size_of::<SiftMStatsHdr>() {
        return Err(c"the mergeable statistics are shorter than their header");
    }
    let hdr = SiftMStatsHdr {
        magic: u32_at(bytes, offset_of!(SiftMStatsHdr, magic)),
        version: u16_at(bytes, offset_of!(SiftMStatsHdr, version)),
        ncols: u16_at(bytes, offset_of!(SiftMStatsHdr, ncols)),
        ngranules: u32_at(bytes, offset_of!(SiftMStatsHdr, ngranules)),
        njoints: u16_at(bytes, offset_of!(SiftMStatsHdr, njoints)),
        flags: u16_at(bytes, offset_of!(SiftMStatsHdr, flags)),
        total_rows: u64_at(bytes, offset_of!(SiftMStatsHdr, total_rows)),
    };
    if hdr.magic != SIFT_MSTATS_MAGIC || hdr.version != SIFT_MSTATS_VERSION {
        return Err(c"the mergeable statistics have another magic or version");
    }
    if hdr.flags != 0 {
        return Err(c"the mergeable statistics have flags this build does not know");
    }
    if hdr.ncols != ncols || (ngranules != 0 && hdr.ngranules != ngranules) {
        return Err(c"the mergeable statistics are of another schema or part than the one read");
    }
    if usize::from(hdr.njoints) > SIFT_MSTATS_JOINT_MAX {
        return Err(c"the mergeable statistics have more joint pairs than allowed");
    }
    let dir_end = (core::mem::size_of::<SiftMStatsHdr>() as u64)
        + u64::from(hdr.ncols) * (core::mem::size_of::<SiftMStatsCol>() as u64)
        + u64::from(hdr.njoints) * (core::mem::size_of::<SiftMStatsJoint>() as u64);
    if dir_end > len {
        return Err(c"the mergeable statistics directory extends past the section");
    }
    let cols_off = core::mem::size_of::<SiftMStatsHdr>();
    let joints_off = cols_off + usize::from(hdr.ncols) * core::mem::size_of::<SiftMStatsCol>();
    let local = SiftMStatsC {
        base: bytes.as_ptr(),
        len,
        hdr,
        cols: bytes[cols_off..].as_ptr(),
        joints: bytes[joints_off..].as_ptr(),
    };
    for c in 0..usize::from(hdr.ncols) {
        let mc = sift_mstats_col_get(Some(&local), c as i32);
        if usize::from(mc.n_mcv) > SIFT_MSTATS_MCV_MAX
            || (mc.n_hist != 0 && usize::from(mc.n_hist) != SIFT_MSTATS_HIST_BINS)
        {
            return Err(c"the mergeable statistics have invalid MCV or histogram counts");
        }
        if (mc.flags & SIFT_MCOL_HAS_NDV) != 0
            && (u64::from(mc.ndv_off) < dir_end || !range_ok(u64::from(mc.ndv_off), SIFT_MSTATS_NDV_REGS as u64, len))
        {
            return Err(c"the mergeable statistics NDV sketch lies outside the section");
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
            return Err(c"the mergeable statistics MCV list lies outside the section");
        }
        if (mc.flags & SIFT_MCOL_HAS_HIST) != 0
            && mc.n_hist > 0
            && (u64::from(mc.hist_off) < dir_end
                || !range_ok(u64::from(mc.hist_off), (u64::from(mc.n_hist) + 1) * 8, len))
        {
            return Err(c"the mergeable statistics histogram lies outside the section");
        }
    }
    for j in 0..usize::from(hdr.njoints) {
        let mj = sift_mstats_joint_get(&local, j as i32);
        if mj.col_a >= hdr.ncols || mj.col_b >= hdr.ncols || mj.col_a == mj.col_b {
            return Err(c"the mergeable statistics joint pair names an invalid column");
        }
        if u64::from(mj.ndv_off) < dir_end || !range_ok(u64::from(mj.ndv_off), SIFT_MSTATS_NDV_REGS as u64, len) {
            return Err(c"the mergeable statistics joint NDV sketch lies outside the section");
        }
    }
    Ok(local)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_open(
    blob: *const c_void,
    len: u64,
    ncols: u16,
    ngranules: u32,
    ms: *mut SiftMStatsC,
) -> *const c_char {
    if blob.is_null() {
        return c"the mergeable statistics are shorter than their header".as_ptr();
    }
    // SAFETY: caller provides `len` readable bytes at `blob` and optional writable `ms`.
    unsafe {
        let bytes = sift_pg_base::guard::opt_slice(blob.cast::<u8>(), len as usize);
        match mstats_open(bytes, ncols, ngranules) {
            Ok(local) => {
                if !ms.is_null() {
                    ptr::write(ms, local);
                }
                ptr::null()
            }
            Err(msg) => msg.as_ptr(),
        }
    }
}
pub extern "C" fn sift_mstats_col_get(ms: Option<&SiftMStatsC>, c: i32) -> SiftMStatsCol {
    let Some(ms) = ms.filter(|ms| (0..i32::from(ms.hdr.ncols)).contains(&c)) else {
        return SiftMStatsCol::default();
    };
    let off = size_of::<SiftMStatsHdr>() + (c as usize) * size_of::<SiftMStatsCol>();
    let b = &ms.bytes()[off..off + size_of::<SiftMStatsCol>()];
    SiftMStatsCol {
        flags: u16_at(b, offset_of!(SiftMStatsCol, flags)),
        n_mcv: b[offset_of!(SiftMStatsCol, n_mcv)],
        n_hist: b[offset_of!(SiftMStatsCol, n_hist)],
        est_ndv: u32_at(b, offset_of!(SiftMStatsCol, est_ndv)),
        nonnull_rows: u64_at(b, offset_of!(SiftMStatsCol, nonnull_rows)),
        ndv_off: u32_at(b, offset_of!(SiftMStatsCol, ndv_off)),
        mcv_off: u32_at(b, offset_of!(SiftMStatsCol, mcv_off)),
        hist_off: u32_at(b, offset_of!(SiftMStatsCol, hist_off)),
        pad: u32_at(b, offset_of!(SiftMStatsCol, pad)),
    }
}
fn read_ndv(ms: &SiftMStatsC, offset: u32, out: &mut SiftMStatsNdv) -> bool {
    if offset == 0 {
        return false;
    }
    let off = offset as usize;
    out.reg.copy_from_slice(&ms.bytes()[off..off + SIFT_MSTATS_NDV_REGS]);
    true
}
pub fn sift_mstats_col_ndv(ms: &SiftMStatsC, c: i32, out: &mut SiftMStatsNdv) -> bool {
    let mc = sift_mstats_col_get(Some(ms), c);
    mc.flags & SIFT_MCOL_HAS_NDV != 0 && read_ndv(ms, mc.ndv_off, out)
}
pub(crate) fn mstats_col_mcvs(ms: &SiftMStatsC, c: i32, dst: &mut [SiftMStatsMcv]) -> usize {
    let mc = sift_mstats_col_get(Some(ms), c);
    if mc.flags & SIFT_MCOL_HAS_MCV == 0 {
        return 0;
    }
    let n = usize::from(mc.n_mcv).min(dst.len());
    let b = ms.bytes();
    let base = mc.mcv_off as usize;
    for (i, slot) in dst.iter_mut().take(n).enumerate() {
        let off = base + i * size_of::<SiftMStatsMcv>();
        *slot = SiftMStatsMcv {
            val_or_hash: u64_at(b, off + offset_of!(SiftMStatsMcv, val_or_hash)),
            count: u64_at(b, off + offset_of!(SiftMStatsMcv, count)),
        };
    }
    n
}
pub(crate) fn mstats_col_hist(ms: &SiftMStatsC, c: i32, fences: &mut [i64; SIFT_MSTATS_HIST_BINS + 1]) -> usize {
    let mc = sift_mstats_col_get(Some(ms), c);
    if mc.flags & SIFT_MCOL_HAS_HIST == 0 || mc.n_hist == 0 {
        return 0;
    }
    let nf = usize::from(mc.n_hist) + 1;
    let b = ms.bytes();
    let base = mc.hist_off as usize;
    for (i, slot) in fences.iter_mut().take(nf).enumerate() {
        *slot = u64_at(b, base + i * 8) as i64;
    }
    usize::from(mc.n_hist)
}
pub unsafe extern "C" fn sift_mstats_col_mcvs(
    ms: Option<&SiftMStatsC>,
    c: i32,
    out: *mut SiftMStatsMcv,
    max_out: i32,
) -> i32 {
    let Some(ms) = ms else { return 0 };
    let mc = sift_mstats_col_get(Some(ms), c);
    if out.is_null() || mc.flags & SIFT_MCOL_HAS_MCV == 0 {
        return 0;
    }
    let n = usize::from(mc.n_mcv).min(max_out.max(0) as usize);
    let mut tmp = [SiftMStatsMcv::default(); SIFT_MSTATS_MCV_MAX];
    let got = mstats_col_mcvs(ms, c, &mut tmp[..n]);
    // SAFETY: `out` holds `max_out` writable `SiftMStatsMcv` slots.
    let slots = unsafe { sift_pg_base::guard::opt_slice_mut(out.cast::<MaybeUninit<SiftMStatsMcv>>(), got) };
    for (slot, &mcv) in slots.iter_mut().zip(&tmp[..got]) {
        slot.write(mcv);
    }
    got as i32
}
pub unsafe extern "C" fn sift_mstats_col_hist(ms: Option<&SiftMStatsC>, c: i32, fences_out: *mut i64) -> i32 {
    let Some(ms) = ms else { return 0 };
    if fences_out.is_null() {
        return 0;
    }
    let mut tmp = [0i64; SIFT_MSTATS_HIST_BINS + 1];
    let nb = mstats_col_hist(ms, c, &mut tmp);
    if nb == 0 {
        return 0;
    }
    // SAFETY: `fences_out` holds `nb + 1` writable `i64` slots.
    let slots = unsafe { sift_pg_base::guard::opt_slice_mut(fences_out.cast::<MaybeUninit<i64>>(), nb + 1) };
    for (slot, &v) in slots.iter_mut().zip(&tmp[..=nb]) {
        slot.write(v);
    }
    nb as i32
}
pub fn sift_mstats_joint_get(ms: &SiftMStatsC, j: i32) -> SiftMStatsJoint {
    if !(0..i32::from(ms.hdr.njoints)).contains(&j) {
        return SiftMStatsJoint::default();
    }
    let off = size_of::<SiftMStatsHdr>()
        + usize::from(ms.hdr.ncols) * size_of::<SiftMStatsCol>()
        + (j as usize) * size_of::<SiftMStatsJoint>();
    let b = &ms.bytes()[off..off + size_of::<SiftMStatsJoint>()];
    SiftMStatsJoint {
        col_a: u16_at(b, offset_of!(SiftMStatsJoint, col_a)),
        col_b: u16_at(b, offset_of!(SiftMStatsJoint, col_b)),
        est_ndv: u32_at(b, offset_of!(SiftMStatsJoint, est_ndv)),
        ndv_off: u32_at(b, offset_of!(SiftMStatsJoint, ndv_off)),
        pad: u32_at(b, offset_of!(SiftMStatsJoint, pad)),
    }
}
pub fn sift_mstats_joint_ndv(ms: &SiftMStatsC, j: i32, out: &mut SiftMStatsNdv) -> bool {
    read_ndv(ms, sift_mstats_joint_get(ms, j).ndv_off, out)
}
pub fn sift_mstats_hist_src<'a>(
    m: &SiftMStatsCol,
    fences: &'a [i64],
    mcvs: &'a [SiftMStatsMcv],
    weight: f64,
) -> SiftMStatsHistSrc<'a> {
    let rest = m.flags & SIFT_MCOL_HIST_REST != 0;
    let mut rows = m.nonnull_rows as f64;
    if rest {
        for mcv in mcvs {
            rows -= mcv.count as f64;
        }
    }
    SiftMStatsHistSrc { fences, rest, rows: rows.max(0.0), weight, mcvs }
}
fn hist_point(s: &SiftMStatsHistSrc<'_>, val_or_hash: u64, rest: bool, kept: &[u64]) -> bool {
    s.rest && !(rest && kept.contains(&val_or_hash))
}
fn merged_rows_le(srcs: &[SiftMStatsHistSrc<'_>], rest: bool, kept: &[u64], x: i64) -> f64 {
    let mut r = 0.0f64;
    for s in srcs {
        let fences = s.fences;
        let nb = fences.len() - 1;
        r += s.weight * s.rows * hist_range(fences, nb, i64::MIN, x);
        for m in s.mcvs {
            if (m.val_or_hash as i64) <= x && hist_point(s, m.val_or_hash, rest, kept) {
                r += s.weight * (m.count as f64);
            }
        }
    }
    r
}
pub fn sift_mstats_merge_hists(
    srcs: &[SiftMStatsHistSrc<'_>],
    kept_slice: &[u64],
    out: &mut [i64],
    rest: &mut bool,
) -> bool {
    if srcs.is_empty() {
        *rest = false;
        return false;
    }
    let all_rest = srcs.iter().all(|s| s.rest);
    *rest = all_rest;
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    let mut total = 0.0f64;
    for s in srcs {
        let fences = s.fences;
        let nb = fences.len() - 1;
        lo = lo.min(fences[0]);
        hi = hi.max(fences[nb]);
        total += s.weight * s.rows;
        for m in s.mcvs {
            if hist_point(s, m.val_or_hash, all_rest, kept_slice) {
                let v = m.val_or_hash as i64;
                lo = lo.min(v);
                hi = hi.max(v);
                total += s.weight * (m.count as f64);
            }
        }
    }
    if total <= 0.0 || lo > hi {
        return false;
    }

    out[0] = lo;
    out[SIFT_MSTATS_HIST_BINS] = hi;
    for b in 1..SIFT_MSTATS_HIST_BINS {
        let target = total * (b as f64) / (SIFT_MSTATS_HIST_BINS as f64);
        let (mut a, mut c) = (lo, hi);
        while a != c {
            let mid = a.wrapping_add(((c as u64).wrapping_sub(a as u64) / 2) as i64);
            if merged_rows_le(srcs, all_rest, kept_slice, mid) < target {
                a = mid + 1;
            } else {
                c = mid;
            }
        }
        out[b] = out[b - 1].max(a);
    }
    true
}
