use crate::c::{sift_host_alloc, sift_host_free};
use crate::kll_wire::sift_kll_decode;
use core::ffi::c_char;
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_sketches::kll::{KLL_MAX_LEVELS, KLL_MIN_LEVEL_CAP, Kll, dirty_ok};
/// C-ABI mirror of `SiftKll` in `src/col/kll.h`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftKll {
    pub cxt: *mut HostMemCtx,
    pub k: u16,
    pub nlevels: u8,
    pub l0_sorted: bool,
    pub n: u64,
    pub min: f64,
    pub max: f64,
    pub rng: u64,
    pub parity_bits: u64,
    pub cap: u32,
    pub tcap: u32,
    pub tmp_cap: u32,
    pub tmp: *mut f64,
    pub lvl: [u32; KLL_MAX_LEVELS + 1],
    pub items: *mut f64,
}
sift_pg_base::from_zeros!(SiftKll);
pub(crate) struct KllLevels<'a> {
    pub(crate) sketch: &'a SiftKll,
    values: &'a [f64],
}
impl SiftKll {
    pub(crate) fn retained(&self) -> u32 {
        self.lvl[usize::from(self.nlevels)] - self.lvl[0]
    }

    // Only the suffix starting at lvl[0] contains initialized samples.
    pub(crate) unsafe fn levels(&self) -> KllLevels<'_> {
        let values = unsafe { opt_slice(self.items.wrapping_add(self.lvl[0] as usize), self.retained() as usize) };
        KllLevels { sketch: self, values }
    }
}
impl KllLevels<'_> {
    pub(crate) fn level(&self, h: usize) -> &[f64] {
        let s = self.sketch;
        if h >= usize::from(s.nlevels) {
            return &[];
        }
        let offset = |i: usize| (s.lvl[i] - s.lvl[0]) as usize;
        &self.values[offset(h)..offset(h + 1)]
    }
}
/// C-ABI mirror of `SiftKllSecIn` in `src/col/kll.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKllSecIn {
    pub col: u16,
    pub granule: u32,
    pub sketch: *mut SiftKll,
}
/// C-ABI mirror of `SiftKllSpecCol` in `src/col/kll.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKllSpecCol {
    pub name: *const c_char,
    pub len: u32,
    pub k: u16,
    pub kll: bool,
    pub quoted: bool,
}
sift_pg_base::from_zeros!(SiftKllSpecCol);
pub(crate) fn kll_fill_caps(k: u32, nlevels: usize, by_depth: &mut [u32; KLL_MAX_LEVELS]) -> u32 {
    let (mut c, mut sum) = (k, 0u32);
    for slot in by_depth.iter_mut().take(nlevels) {
        *slot = c.max(KLL_MIN_LEVEL_CAP);
        sum += *slot;
        c = (2 * c).div_ceil(3);
    }
    sum
}
pub(crate) fn kll_total_cap(k: u32, nlevels: usize) -> u32 {
    let mut by_depth = [0u32; KLL_MAX_LEVELS];
    kll_fill_caps(k, nlevels, &mut by_depth)
}
pub(crate) unsafe fn kll_alloc_in(cxt: *mut HostMemCtx, bytes: usize, align: usize) -> *mut u8 {
    let mut eb = SiftErrBuf::default();
    unsafe { sift_host_alloc(cxt, ptr::null_mut(), bytes, align, false, &mut eb) }
}
fn kll_regrow(s: &mut SiftKll, new_cap: u32) {
    unsafe {
        let bytes = (new_cap as usize) * core::mem::size_of::<f64>();
        let p = kll_alloc_in(s.cxt, bytes, 8).cast::<f64>();
        if p.is_null() {
            return;
        }
        let used = (s.lvl[usize::from(s.nlevels)] - s.lvl[0]) as usize;
        let delta = new_cap - s.cap;
        if used > 0 {
            sift_pg_base::guard::copy_opt(s.items.add(s.lvl[0] as usize), p.add(new_cap as usize - used), used);
        }
        if !s.items.is_null() {
            sift_host_free(s.items);
        }
        s.items = p;
        s.cap = new_cap;
        for h in 0..=usize::from(s.nlevels) {
            s.lvl[h] += delta;
        }
    }
}
fn kll_scratch(s: &mut SiftKll, n: u32) -> *mut f64 {
    unsafe {
        if n > s.tmp_cap {
            let new_cap = n + n / 2 + 16;
            let bytes = (new_cap as usize) * core::mem::size_of::<f64>();
            let p = kll_alloc_in(s.cxt, bytes, 8).cast::<f64>();
            if p.is_null() {
                return ptr::null_mut();
            }
            if !s.tmp.is_null() {
                sift_host_free(s.tmp);
            }
            s.tmp = p;
            s.tmp_cap = new_cap;
        }
        s.tmp
    }
}
fn kll_level_to_compact(s: &SiftKll) -> Option<usize> {
    let mut by_depth = [0u32; KLL_MAX_LEVELS];
    let nlevels = usize::from(s.nlevels);
    let top = if nlevels == KLL_MAX_LEVELS { nlevels - 1 } else { nlevels };
    kll_fill_caps(u32::from(s.k), nlevels, &mut by_depth);
    (0..top).find(|&h| s.lvl[h + 1] - s.lvl[h] >= by_depth[nlevels - 1 - h])
}
fn kll_compact_level(s: &mut SiftKll, h: usize) {
    unsafe {
        let lo = s.lvl[h] as usize;
        let sz = (s.lvl[h + 1] - s.lvl[h]) as usize;
        let left = sz & 1;
        let count = sz >> 1;
        let par = ((s.parity_bits >> h) & 1) as usize;
        s.parity_bits ^= 1u64 << h;
        if h == 0 && !s.l0_sorted && sz > 1 {
            let l0 = sift_pg_base::guard::opt_slice_mut(s.items.add(lo), sz);
            sift_host::sort::sort_unstable_by(&mut l0[..], &mut |a, b| f64::total_cmp(a, b));
        }
        if h + 1 == usize::from(s.nlevels) {
            s.nlevels += 1;
            s.lvl[usize::from(s.nlevels)] = s.lvl[h + 1];
            s.tcap = kll_total_cap(u32::from(s.k), usize::from(s.nlevels));
        }
        let picks_ptr = kll_scratch(s, count as u32);
        if picks_ptr.is_null() {
            return;
        }
        let start = s.lvl[0] as usize;
        let it = opt_slice_mut(s.items.add(start), s.retained() as usize);
        let lo = lo - start;
        let picks = opt_slice_mut(picks_ptr.cast::<MaybeUninit<f64>>(), count);
        let keep = if left != 0 { it[lo] } else { 0.0 };
        let src_start = lo + left + par;
        for (j, slot) in picks.iter_mut().enumerate() {
            slot.write(it[src_start + 2 * j]);
        }
        let picks = opt_slice(picks_ptr, count);
        let up_lo = s.lvl[h + 1] as usize - start;
        let up_sz = (s.lvl[h + 2] - s.lvl[h + 1]) as usize;
        let w0 = up_lo - count;
        let (mut p, mut u) = (0usize, 0usize);
        for w in w0..(w0 + count + up_sz) {
            let take_pick = u == up_sz || (p < count && picks[p] <= it[up_lo + u]);
            it[w] = if take_pick {
                let v = picks[p];
                p += 1;
                v
            } else {
                let v = it[up_lo + u];
                u += 1;
                v
            };
        }
        it.copy_within(..lo, count);
        if left != 0 {
            it[lo + count] = keep;
        }
        for i in 0..=h {
            s.lvl[i] += count as u32;
        }
        s.lvl[h + 1] = (start + lo + count + left) as u32;
        if h == 0 {
            s.l0_sorted = true;
        }
    }
}
fn kll_compress(s: &mut SiftKll) {
    while s.retained() >= s.tcap {
        let Some(h) = kll_level_to_compact(s) else {
            break;
        };
        kll_compact_level(s, h);
    }
}
pub unsafe extern "C" fn sift_kll_init_seeded(s: *mut SiftKll, k: u16, seed: u64, cxt: *mut HostMemCtx) -> bool {
    unsafe {
        if s.is_null() {
            return false;
        }
        let Ok(seed_kll) = Kll::with_seed(k, seed) else {
            return false;
        };
        let cap = 64u32;
        let bytes = (cap as usize) * core::mem::size_of::<f64>();
        let items = kll_alloc_in(cxt, bytes, 8).cast::<f64>();
        if items.is_null() {
            return false;
        }
        let mut lvl = [0u32; KLL_MAX_LEVELS + 1];
        lvl[0] = cap;
        lvl[1] = cap;
        ptr::write(
            s,
            SiftKll {
                cxt,
                k,
                nlevels: 1,
                l0_sorted: true,
                n: 0,
                min: 0.0,
                max: 0.0,
                rng: seed_kll.rng_state(),
                parity_bits: seed_kll.parity_bits(),
                cap,
                tcap: kll_total_cap(u32::from(k), 1),
                tmp_cap: 0,
                tmp: ptr::null_mut(),
                lvl,
                items,
            },
        );
        true
    }
}
pub unsafe extern "C" fn sift_kll_init(s: *mut SiftKll, k: u16, cxt: *mut HostMemCtx) -> bool {
    unsafe { sift_kll_init_seeded(s, k, 0, cxt) }
}
pub unsafe extern "C" fn sift_kll_free(s: *mut SiftKll) {
    if s.is_null() {
        return;
    }
    unsafe {
        let sk = &mut *s;
        if !sk.items.is_null() {
            sift_host_free(sk.items);
            sk.items = ptr::null_mut();
        }
        if !sk.tmp.is_null() {
            sift_host_free(sk.tmp);
            sk.tmp = ptr::null_mut();
        }
        sk.cap = 0;
        sk.tmp_cap = 0;
    }
}
pub unsafe extern "C" fn sift_kll_size(s: *const SiftKll) -> u32 {
    if s.is_null() {
        return 0;
    }
    unsafe { (*s).retained() }
}
pub unsafe extern "C" fn sift_kll_weight(s: *const SiftKll) -> u64 {
    if s.is_null() {
        return 0;
    }
    let sk = unsafe { &*s };
    let mut w = 0u64;
    for h in (1..=usize::from(sk.nlevels)).rev() {
        w = 2 * w + u64::from(sk.lvl[h] - sk.lvl[h - 1]);
    }
    w
}
pub unsafe extern "C" fn sift_kll_add(s: *mut SiftKll, mut v: f64) -> bool {
    unsafe {
        if s.is_null() || v.is_nan() {
            return false;
        }
        if v == 0.0 {
            v = 0.0;
        }
        let sk = &mut *s;
        if sk.lvl[0] == 0 {
            let new_cap = if sk.cap < 32 { 64 } else { sk.cap * 2 };
            kll_regrow(sk, new_cap);
            if sk.lvl[0] == 0 {
                return false;
            }
        }
        if sk.n == 0 {
            sk.min = v;
            sk.max = v;
        } else if v < sk.min {
            sk.min = v;
        } else if v > sk.max {
            sk.max = v;
        }
        sk.l0_sorted &= sk.levels().level(0).first().is_none_or(|&first| v <= first);
        sk.lvl[0] -= 1;
        let slots = opt_slice_mut(sk.items.cast::<MaybeUninit<f64>>(), sk.cap as usize);
        slots[sk.lvl[0] as usize].write(v);
        sk.n += 1;
        if sk.retained() >= sk.tcap {
            kll_compress(sk);
        }
        true
    }
}
fn merge_levels(a: KllLevels<'_>, b: KllLevels<'_>, lvl: &mut [u32], dst: &mut [MaybeUninit<f64>]) -> bool {
    for h in 0..lvl.len() - 1 {
        let (x, y) = (a.level(h), b.level(h));
        let start = lvl[h] as usize;
        let end = start + x.len() + y.len();
        let out = &mut dst[start..end];
        if h == 0 {
            out[..x.len()].write_copy_of_slice(x);
            out[x.len()..].write_copy_of_slice(y);
        } else {
            let (mut i, mut j) = (0, 0);
            for slot in out {
                if j == y.len() || (i < x.len() && x[i] <= y[j]) {
                    slot.write(x[i]);
                    i += 1;
                } else {
                    slot.write(y[j]);
                    j += 1;
                }
            }
        }
        lvl[h + 1] = end as u32;
    }
    a.sketch.l0_sorted && b.sketch.l0_sorted && a.level(0).last().zip(b.level(0).first()).is_none_or(|(x, y)| x <= y)
}
pub unsafe extern "C" fn sift_kll_merge(dst: *mut SiftKll, src: *const SiftKll) {
    unsafe {
        if dst.is_null() || src.is_null() {
            return;
        }
        let (d, s) = (&mut *dst, &*src);
        if s.n == 0 {
            return;
        }
        let nl = usize::from(d.nlevels.max(s.nlevels));
        let total = d.retained() + s.retained();
        let new_cap = total + 32;
        let bytes = (new_cap as usize) * core::mem::size_of::<f64>();
        let p = kll_alloc_in(d.cxt, bytes, 8).cast::<f64>();
        if p.is_null() {
            return;
        }
        let mut lvl = [0u32; KLL_MAX_LEVELS + 1];
        lvl[0] = new_cap - total;
        let dst = opt_slice_mut(p.cast::<MaybeUninit<f64>>(), new_cap as usize);
        d.l0_sorted = merge_levels(d.levels(), s.levels(), &mut lvl[..=nl], dst);
        if !d.items.is_null() {
            sift_host_free(d.items);
        }
        d.items = p;
        d.cap = new_cap;
        d.lvl[..=nl].copy_from_slice(&lvl[..=nl]);
        if d.n == 0 {
            d.min = s.min;
            d.max = s.max;
        } else {
            if s.min < d.min {
                d.min = s.min;
            }
            if s.max > d.max {
                d.max = s.max;
            }
        }
        d.k = d.k.max(s.k);
        d.n += s.n;
        d.nlevels = nl as u8;
        d.tcap = kll_total_cap(u32::from(d.k), nl);
        kll_compress(d);
    }
}
pub unsafe fn sift_kll_merge_wire(dst: Option<&mut SiftKll>, blob: &[u8]) -> bool {
    let (Some(dst), Ok(len)) = (dst, u32::try_from(blob.len())) else { return false };
    let mut tmp = core::mem::MaybeUninit::<SiftKll>::uninit();
    unsafe {
        let cxt = dst.cxt;
        if !sift_kll_decode(tmp.as_mut_ptr(), blob.as_ptr(), len, cxt) {
            return false;
        }
        sift_kll_merge(dst, tmp.as_ptr());
        sift_kll_free(tmp.as_mut_ptr());
    }
    true
}
pub fn sift_kll_dirty_ok(rows: u64, dirty: u64, ppm: u32) -> bool {
    dirty_ok(rows, dirty, ppm)
}
