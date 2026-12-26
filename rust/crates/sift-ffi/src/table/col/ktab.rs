//! C-ABI FFI exports for Format 1 segment key tables (`src/col/f1/ktab.h`),
//! replacing `src/col/f1/ktab.c`.

use crate::table::col::setsum::bit_test;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::bytes::u64_at;
use sift_abi::col::{
    SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_DATE, SIFT_COLT_INT2, SIFT_COLT_INT4,
    SIFT_COLT_INT8, SIFT_COLT_NUMERIC, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
pub use sift_f1_store::f1_preagg::SIFT_PAGG_MAX_MEAS;

use sift_abi::HostMemCtx;
use sift_shred::hash::sift_fib64;

pub use crate::abi::consts::SIFT_COL_MAX_COLS;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::runs::SiftCPaggColC;
use crate::table::host_helpers::{host_alloc, host_free, host_realloc, le_i64, si_append};

pub const SIFT_KTAB_MEAS: usize = 2;
const SIFT_KTAB_MAX_GROUPS: u32 = 16384;
const SIFT_KTAB_PERMILLE: usize = 30;
const KT_NONE: u32 = u32::MAX;

/// C-ABI mirror of `typedef __int128 sift_w128 __attribute__((aligned(8)))`.
///
/// Two 64-bit integer eightbytes match SysV x86_64/AArch64 register passing and
/// 8-byte alignment in structs/pointers without triggering `improper_ctypes`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftW128C {
    pub lo: u64,
    pub hi: i64,
}

impl SiftW128C {
    #[inline]
    pub(crate) fn from_i128(v: i128) -> Self {
        Self {
            lo: v as u64,
            hi: (v >> 64) as i64,
        }
    }

    #[inline]
    pub(crate) fn to_i128(self) -> i128 {
        ((self.hi as i128) << 64) | i128::from(self.lo)
    }
}

/// C-ABI mirror of `SiftCHistDim` in `src/col/f1/preagg/preagg.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCHistDimC {
    pub leaf: c_int,
    pub ngroups: u32,
    pub has_null: bool,
    pub minmax: bool,
    pub nmeas: c_int,
    pub meas: [i16; SIFT_PAGG_MAX_MEAS],
    pub key: *mut i64,
    pub count: *mut u32,
    pub nn: [*mut u32; SIFT_PAGG_MAX_MEAS],
    pub sum: [*mut SiftW128C; SIFT_PAGG_MAX_MEAS],
    pub sumf: [*mut f64; SIFT_PAGG_MAX_MEAS],
    pub min: [*mut i64; SIFT_PAGG_MAX_MEAS],
    pub max: [*mut i64; SIFT_PAGG_MAX_MEAS],
}

/// Prefix of `SiftCPaggSpec` in `src/col/f1/preagg/preagg.h` covering fields read/written
/// by `sift_ktab_spec` and `sift_cset_keys_parse`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCPaggSpecHeadC {
    pub lean: bool,
    pub unordered: bool,
    pub off: bool,
    pub fixed: bool,
    pub rfixed: bool,
    pub skipped: *mut core::ffi::c_char,
    pub measlen: bool,
    pub cal_all: bool,
    pub table: bool,
    pub key_table: bool,
    pub minmax: bool,
    pub set: [bool; SIFT_COL_MAX_COLS],
    pub ktn: [u8; SIFT_COL_MAX_COLS],
    pub ktm: [[i16; SIFT_KTAB_MEAS]; SIFT_COL_MAX_COLS],
    pub keyauto: bool,
    pub super_fan: u16,
    pub cal_groups: u32,
    pub dsets: [bool; SIFT_COL_MAX_COLS],
    pub lookup: [bool; SIFT_COL_MAX_COLS],
    pub dict_hash: bool,
    pub lookup_pct: u8,
    pub pres: [bool; SIFT_COL_MAX_COLS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct KtMeas {
    nn: u32,
    pad: u32,
    mn: i64,
    mx: i64,
    sum: [u64; 2],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct KtGroup {
    key: i64,
    cnt: u32,
    pad: u32,
    m: [KtMeas; SIFT_KTAB_MEAS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct KtHdr {
    leaf: u32,
    ng: u32,
    nm: u16,
    nullg: u16,
    meas: [i16; SIFT_KTAB_MEAS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct KtLeaf {
    leaf: c_int,
    dead: bool,
    nm: c_int,
    meas: [i16; SIFT_KTAB_MEAS],
    ng: u32,
    cap: u32,
    hsize: u32,
    nullg: u32,
    hg: *mut u32,
    grp: *mut KtGroup,
}

/// Opaque accumulator allocated entirely in `mcxt` (zero Rust-heap leaks on context reset).
#[repr(C)]
#[derive(Debug)]
pub struct SiftCKtab {
    s: *const SiftColSchema,
    cx: *mut HostMemCtx,
    nleaf: c_int,
    leaf: *mut KtLeaf,
    meas_ok: [bool; SIFT_COL_MAX_COLS],
}

#[inline]
const fn kt_rec_size(nm: usize) -> usize {
    16 + nm * 40
}

#[inline]
const fn blob_size(ng: u32, nm: usize) -> usize {
    16 + (ng as usize) * kt_rec_size(nm)
}

#[inline]
fn meas_leaf(d: &SiftColDef) -> bool {
    d.parent < 0
        && d.kind == SIFT_COLK_SCALAR
        && d.store == SIFT_COLS_INT
        && matches!(
            d.col_type,
            SIFT_COLT_INT2
                | SIFT_COLT_INT4
                | SIFT_COLT_INT8
                | SIFT_COLT_NUMERIC
                | SIFT_COLT_DATE
                | SIFT_COLT_TIMESTAMP
                | SIFT_COLT_TIMESTAMPTZ
        )
}

#[inline]
const fn meas_rank(d: &SiftColDef) -> c_int {
    if d.col_type == SIFT_COLT_NUMERIC {
        0
    } else if matches!(
        d.col_type,
        SIFT_COLT_DATE | SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ
    ) {
        1
    } else if d.col_type == SIFT_COLT_INT8 {
        2
    } else if d.col_type == SIFT_COLT_INT4 {
        3
    } else {
        4
    }
}

unsafe fn ktab_measures(s: &SiftColSchema, c: usize, meas: &mut [i16; SIFT_KTAB_MEAS]) -> c_int {
    let ncols = s.ncols.max(0) as usize;
    // SAFETY: caller guarantees `s.cols` has `ncols` entries.
    let cols = unsafe { core::slice::from_raw_parts(s.cols, ncols) };
    let mut n = 0usize;
    for rank in 0..=4 {
        for (m, col) in cols.iter().enumerate() {
            if n >= SIFT_KTAB_MEAS {
                break;
            }
            if m != c && meas_leaf(col) && meas_rank(col) == rank {
                meas[n] = m as i16;
                n += 1;
            }
        }
    }
    n as c_int
}

#[inline]
fn slot_of(k: i64, mask: u32) -> u32 {
    ((sift_fib64(k as u64) >> 40) as u32) & mask
}

#[inline]
unsafe fn bits_any(bits: *const u64, n: u32) -> bool {
    if bits.is_null() || n == 0 {
        return false;
    }
    let nw = (n as usize).div_ceil(64);
    // SAFETY: `bits` covers `nw` u64 words.
    let slice = unsafe { core::slice::from_raw_parts(bits, nw) };
    slice.iter().any(|&w| w != 0)
}

#[inline]
unsafe fn usable(c: &SiftCPaggColC, nrows: u32) -> bool {
    // SAFETY: `c.ovf` covers `nrows` bits.
    c.ready && c.n == nrows && !unsafe { bits_any(c.ovf, nrows) }
}

unsafe fn grow_leaf(cx: *mut HostMemCtx, l: &mut KtLeaf) {
    let new_cap = if l.cap > 0 { l.cap * 2 } else { 256 };
    let bytes = (new_cap as usize) * core::mem::size_of::<KtGroup>();
    let new_grp = if l.grp.is_null() {
        // SAFETY: allocates in `cx`.
        unsafe { host_alloc(cx, bytes, 8, true) }.cast::<KtGroup>()
    } else {
        // SAFETY: reallocates `l.grp` in its owning context `cx`.
        let p = unsafe { host_realloc(l.grp.cast(), bytes) }.cast::<KtGroup>();
        if !p.is_null() {
            // SAFETY: zero-initializes the newly grown tail `l.cap..new_cap`.
            unsafe {
                ptr::write_bytes(p.add(l.cap as usize), 0, (new_cap - l.cap) as usize);
            }
        }
        p
    };
    if new_grp.is_null() {
        return;
    }
    l.grp = new_grp;
    l.cap = new_cap;
    if !l.hg.is_null() {
        // SAFETY: `l.hg` was allocated via `host_alloc`.
        unsafe { host_free(l.hg.cast()) };
    }
    l.hsize = 2 * new_cap;
    // SAFETY: allocates `l.hsize` u32s in `cx`.
    let hg = unsafe {
        host_alloc(
            cx,
            (l.hsize as usize) * core::mem::size_of::<u32>(),
            4,
            false,
        )
    }
    .cast::<u32>();
    if hg.is_null() {
        l.hg = ptr::null_mut();
        return;
    }
    // SAFETY: `hg` has `l.hsize` writable u32s.
    unsafe { ptr::write_bytes(hg, 0xFF, l.hsize as usize) };
    l.hg = hg;
    let mask = l.hsize - 1;
    for g in 0..l.ng {
        if g != l.nullg {
            // SAFETY: `g < l.ng <= l.cap`.
            let k = unsafe { (*l.grp.add(g as usize)).key };
            let mut h = slot_of(k, mask);
            // SAFETY: `h < l.hsize` and table load <= 0.5 so an empty slot exists.
            while unsafe { *l.hg.add(h as usize) } != KT_NONE {
                h = (h + 1) & mask;
            }
            // SAFETY: `h < l.hsize`.
            unsafe { *l.hg.add(h as usize) = g };
        }
    }
}

unsafe fn add_group(cx: *mut HostMemCtx, l: &mut KtLeaf) -> u32 {
    if l.ng == SIFT_KTAB_MAX_GROUPS {
        return KT_NONE;
    }
    if l.ng == l.cap {
        // SAFETY: `cx` is valid.
        unsafe { grow_leaf(cx, l) };
        if l.grp.is_null() || l.hg.is_null() {
            return KT_NONE;
        }
    }
    let g = l.ng;
    l.ng += 1;
    g
}

unsafe fn group_of(cx: *mut HostMemCtx, l: &mut KtLeaf, isnull: bool, k: i64) -> *mut KtGroup {
    if isnull {
        if l.nullg == KT_NONE {
            // SAFETY: `cx` is valid.
            l.nullg = unsafe { add_group(cx, l) };
            if l.nullg == KT_NONE {
                return ptr::null_mut();
            }
        }
        // SAFETY: `l.nullg < l.cap`.
        return unsafe { l.grp.add(l.nullg as usize) };
    }
    let mut mask = l.hsize - 1;
    let mut h = slot_of(k, mask);
    loop {
        // SAFETY: `h < l.hsize`.
        let slot = unsafe { *l.hg.add(h as usize) };
        if slot == KT_NONE {
            break;
        }
        // SAFETY: `slot < l.ng <= l.cap`.
        if unsafe { (*l.grp.add(slot as usize)).key } == k {
            // SAFETY: `slot < l.cap`.
            return unsafe { l.grp.add(slot as usize) };
        }
        h = (h + 1) & mask;
    }
    // SAFETY: `cx` is valid.
    let g = unsafe { add_group(cx, l) };
    if g == KT_NONE {
        return ptr::null_mut();
    }
    // SAFETY: `g < l.cap`.
    unsafe { (*l.grp.add(g as usize)).key = k };
    mask = l.hsize - 1;
    h = slot_of(k, mask);
    // SAFETY: `h < l.hsize`.
    while unsafe { *l.hg.add(h as usize) } != KT_NONE {
        h = (h + 1) & mask;
    }
    // SAFETY: `h < l.hsize` and `g < l.cap`.
    unsafe {
        *l.hg.add(h as usize) = g;
        l.grp.add(g as usize)
    }
}

fn live_meas(t: &SiftCKtab, l: &KtLeaf) -> c_int {
    let mut nm = 0;
    while nm < l.nm && t.meas_ok[l.meas[nm as usize] as usize] {
        nm += 1;
    }
    nm
}

unsafe fn encode_leaf_blob(l: &KtLeaf, nm: c_int) -> Vec<u8> {
    let nm_us = nm as usize;
    let mut sorted: Vec<KtGroup> = Vec::with_capacity(l.ng as usize);
    for g in 0..l.ng {
        if g != l.nullg {
            // SAFETY: `g < l.ng <= l.cap`.
            sorted.push(unsafe { *l.grp.add(g as usize) });
        }
    }
    sorted.sort_unstable_by_key(|g| g.key);
    if l.nullg != KT_NONE {
        // SAFETY: `l.nullg < l.ng <= l.cap`.
        sorted.push(unsafe { *l.grp.add(l.nullg as usize) });
    }
    let mut out = Vec::with_capacity(blob_size(l.ng, nm_us));
    out.extend_from_slice(&(l.leaf as u32).to_le_bytes());
    out.extend_from_slice(&l.ng.to_le_bytes());
    out.extend_from_slice(&(nm as u16).to_le_bytes());
    let nullg_flag: u16 = if l.nullg != KT_NONE { 1 } else { 0 };
    out.extend_from_slice(&nullg_flag.to_le_bytes());
    for m_idx in 0..SIFT_KTAB_MEAS {
        let mv = if m_idx < nm_us { l.meas[m_idx] } else { 0 };
        out.extend_from_slice(&mv.to_le_bytes());
    }
    for g in &sorted {
        out.extend_from_slice(&g.key.to_le_bytes());
        out.extend_from_slice(&g.cnt.to_le_bytes());
        out.extend_from_slice(&g.pad.to_le_bytes());
        for m in g.m.iter().take(nm_us) {
            out.extend_from_slice(&m.nn.to_le_bytes());
            out.extend_from_slice(&m.pad.to_le_bytes());
            out.extend_from_slice(&m.mn.to_le_bytes());
            out.extend_from_slice(&m.mx.to_le_bytes());
            out.extend_from_slice(&m.sum[0].to_le_bytes());
            out.extend_from_slice(&m.sum[1].to_le_bytes());
        }
    }
    out
}

/// # Safety
/// `s` and `spec` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ktab_spec(s: *const SiftColSchema, spec: *mut SiftCPaggSpecHeadC) {
    if s.is_null() || spec.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `s` and `spec`.
    let sr = unsafe { &*s };
    // SAFETY: caller guarantees valid writable `spec`.
    let sp = unsafe { &mut *spec };
    let ncols = (sr.ncols.max(0) as usize).min(SIFT_COL_MAX_COLS);
    for c in 0..ncols {
        // SAFETY: `c < sr.ncols`.
        let col = unsafe { &*sr.cols.add(c) };
        if sp.key_table && sp.set[c] && meas_leaf(col) {
            // SAFETY: `sr` is valid.
            sp.ktn[c] = unsafe { ktab_measures(sr, c, &mut sp.ktm[c]) } as u8;
        } else {
            sp.ktn[c] = 0;
        }
    }
}

/// # Safety
/// `s`, `key` (`s.ncols` bools), and `mcxt` must be valid.
pub unsafe extern "C" fn sift_ktab_begin(
    s: *const SiftColSchema,
    key: *const bool,
    mcxt: *mut HostMemCtx,
) -> *mut SiftCKtab {
    if s.is_null() || key.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees valid `s`.
    let sr = unsafe { &*s };
    let ncols = sr.ncols.max(0) as usize;
    if ncols == 0 {
        return ptr::null_mut();
    }
    // SAFETY: allocates `SiftCKtab` zeroed in `mcxt`.
    let t_ptr =
        unsafe { host_alloc(mcxt, core::mem::size_of::<SiftCKtab>(), 8, true) }.cast::<SiftCKtab>();
    if t_ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: allocates `ncols` `KtLeaf` entries zeroed in `mcxt`.
    let leaves = unsafe { host_alloc(mcxt, ncols * core::mem::size_of::<KtLeaf>(), 8, true) }
        .cast::<KtLeaf>();
    if leaves.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `t_ptr` was just allocated.
    let t = unsafe { &mut *t_ptr };
    t.s = s;
    t.cx = mcxt;
    t.leaf = leaves;
    t.nleaf = 0;

    for c in 0..ncols.min(SIFT_COL_MAX_COLS) {
        t.meas_ok[c] = true;
        // SAFETY: `key` has `ncols` entries and `sr.cols` has `ncols` entries.
        let is_key = unsafe { *key.add(c) };
        // SAFETY: `c < ncols`.
        let col = unsafe { &*sr.cols.add(c) };
        if !is_key || !meas_leaf(col) {
            continue;
        }
        // SAFETY: `t.nleaf < ncols`.
        let l = unsafe { &mut *leaves.add(t.nleaf as usize) };
        l.leaf = c as c_int;
        l.nullg = KT_NONE;
        // SAFETY: `sr` is valid.
        l.nm = unsafe { ktab_measures(sr, c, &mut l.meas) };
        // SAFETY: `mcxt` is valid.
        unsafe { grow_leaf(mcxt, l) };
        t.nleaf += 1;
    }
    if t.nleaf > 0 { t_ptr } else { ptr::null_mut() }
}

/// # Safety
/// `t` must be returned by `sift_ktab_begin`; `cols` must have `t.s.ncols` entries.
pub unsafe extern "C" fn sift_ktab_add(t: *mut SiftCKtab, cols: *const SiftCPaggColC, nrows: u32) {
    if t.is_null() || cols.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `t`, `t.s`, and `cols`.
    let tr = unsafe { &mut *t };
    // SAFETY: `tr.s` is valid.
    let sr = unsafe { &*tr.s };
    let ncols = (sr.ncols.max(0) as usize).min(SIFT_COL_MAX_COLS);
    for m in 0..ncols {
        // SAFETY: `m < ncols`.
        let col_def = unsafe { &*sr.cols.add(m) };
        // SAFETY: `m < ncols`.
        let col_in = unsafe { &*cols.add(m) };
        // SAFETY: `col_in` covers `nrows`.
        if tr.meas_ok[m] && meas_leaf(col_def) && !unsafe { usable(col_in, nrows) } {
            tr.meas_ok[m] = false;
        }
    }
    for i in 0..(tr.nleaf as usize) {
        // SAFETY: `i < tr.nleaf`.
        let l = unsafe { &mut *tr.leaf.add(i) };
        // SAFETY: `l.leaf < ncols`.
        let kc = unsafe { &*cols.add(l.leaf as usize) };
        let nm = live_meas(tr, l);
        // SAFETY: `kc` covers `nrows`.
        l.dead = l.dead || !unsafe { usable(kc, nrows) };
        if l.dead {
            continue;
        }
        for r in 0..nrows {
            // SAFETY: `r < nrows`.
            let isnull = unsafe { bit_test(kc.nulls, r) };
            // SAFETY: `r < nrows`.
            let key = unsafe { *kc.key.add(r as usize) };
            // SAFETY: `tr.cx` is valid.
            let g_ptr = unsafe { group_of(tr.cx, l, isnull, key) };
            if g_ptr.is_null() {
                l.dead = true;
                break;
            }
            // SAFETY: `g_ptr` is valid inside `l.grp`.
            let g = unsafe { &mut *g_ptr };
            g.cnt += 1;
            for j in 0..(nm as usize) {
                // SAFETY: `l.meas[j] < ncols`.
                let mc = unsafe { &*cols.add(l.meas[j] as usize) };
                // SAFETY: `r < nrows`.
                if unsafe { bit_test(mc.nulls, r) } {
                    continue;
                }
                // SAFETY: `r < nrows`.
                let v = unsafe { *mc.key.add(r as usize) };
                let x = &mut g.m[j];
                let lo = x.sum[0];
                x.sum[0] = lo.wrapping_add(v as u64);
                let carry = u64::from(x.sum[0] < lo);
                x.sum[1] = x.sum[1].wrapping_add((v >> 63) as u64).wrapping_add(carry);
                if x.nn == 0 {
                    x.mn = v;
                    x.mx = v;
                } else {
                    x.mn = x.mn.min(v);
                    x.mx = x.mx.max(v);
                }
                x.nn += 1;
            }
        }
    }
}

/// # Safety
/// `t` must be valid; `out` must be a valid `StringInfo`.
pub unsafe extern "C" fn sift_ktab_finish(t: *mut SiftCKtab, bytes: usize, out: *mut c_void) {
    if t.is_null() || out.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `t`.
    let tr = unsafe { &*t };
    let mut budget = (bytes / 1000) * SIFT_KTAB_PERMILLE;
    for i in 0..(tr.nleaf as usize) {
        // SAFETY: `i < tr.nleaf`.
        let l = unsafe { &*tr.leaf.add(i) };
        let mut nm = live_meas(tr, l);
        if l.dead || l.ng == 0 {
            continue;
        }
        while nm > 0 && blob_size(l.ng, nm as usize) > budget {
            nm -= 1;
        }
        let sz = blob_size(l.ng, nm as usize);
        if sz > budget {
            continue;
        }
        budget -= sz;
        // SAFETY: `l` is valid.
        let blob = unsafe { encode_leaf_blob(l, nm) };
        // SAFETY: `out` is a valid `StringInfo`.
        let _ = unsafe { si_append(out, &blob) };
    }
}

/// # Safety
/// `s`, `p` (`len` bytes), `cx`, `out` must be valid.
pub unsafe extern "C" fn sift_ktab_decode(
    s: *const SiftColSchema,
    p: *const u8,
    len: u32,
    cx: *mut HostMemCtx,
    out: *mut SiftCHistDimC,
) -> u32 {
    if s.is_null() || p.is_null() || out.is_null() || (len as usize) < 16 {
        return 0;
    }
    // SAFETY: caller guarantees valid `s` and `p[..len]`.
    let sr = unsafe { &*s };
    // SAFETY: `p` has `len` readable bytes.
    let bytes = unsafe { core::slice::from_raw_parts(p, len as usize) };
    let h = KtHdr {
        leaf: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        ng: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        nm: u16::from_le_bytes([bytes[8], bytes[9]]),
        nullg: u16::from_le_bytes([bytes[10], bytes[11]]),
        meas: [
            i16::from_le_bytes([bytes[12], bytes[13]]),
            i16::from_le_bytes([bytes[14], bytes[15]]),
        ],
    };
    let nm = usize::from(h.nm);
    if h.ng == 0
        || h.ng > SIFT_KTAB_MAX_GROUPS
        || nm > SIFT_KTAB_MEAS
        || h.nullg > 1
        || h.leaf >= (sr.ncols.max(0) as u32)
    {
        return 0;
    }
    // SAFETY: `h.leaf < sr.ncols`.
    if !meas_leaf(unsafe { &*sr.cols.add(h.leaf as usize) }) {
        return 0;
    }
    let size = blob_size(h.ng, nm);
    if size > (len as usize) {
        return 0;
    }
    for m in 0..SIFT_KTAB_MEAS {
        if m < nm {
            let ml = h.meas[m];
            if ml < 0 || i32::from(ml) >= sr.ncols {
                return 0;
            }
            // SAFETY: `ml` in `0..sr.ncols`.
            if !meas_leaf(unsafe { &*sr.cols.add(ml as usize) }) {
                return 0;
            }
        } else if h.meas[m] != 0 {
            return 0;
        }
    }

    // SAFETY: zero-initializes `out`.
    unsafe { ptr::write_bytes(out, 0, 1) };
    // SAFETY: `out` is valid writable.
    let dim = unsafe { &mut *out };
    dim.leaf = h.leaf as c_int;
    dim.ngroups = h.ng;
    dim.has_null = h.nullg != 0;
    dim.minmax = true;
    dim.nmeas = nm as c_int;

    let ng_us = h.ng as usize;
    // SAFETY: allocates decoded arrays in `cx`.
    unsafe {
        dim.key = host_alloc(cx, ng_us * 8, 8, false).cast::<i64>();
        dim.count = host_alloc(cx, ng_us * 4, 4, false).cast::<u32>();
        if dim.key.is_null() || dim.count.is_null() {
            return 0;
        }
        for m in 0..nm {
            dim.meas[m] = h.meas[m];
            dim.nn[m] = host_alloc(cx, ng_us * 4, 4, false).cast::<u32>();
            dim.sum[m] = host_alloc(cx, ng_us * 16, 8, false).cast::<SiftW128C>();
            dim.min[m] = host_alloc(cx, ng_us * 8, 8, false).cast::<i64>();
            dim.max[m] = host_alloc(cx, ng_us * 8, 8, false).cast::<i64>();
            if dim.nn[m].is_null()
                || dim.sum[m].is_null()
                || dim.min[m].is_null()
                || dim.max[m].is_null()
            {
                return 0;
            }
        }
    }

    let rec_sz = kt_rec_size(nm);
    for i in 0..ng_us {
        let off = 16 + i * rec_sz;
        let rec = &bytes[off..off + rec_sz];
        let gkey = i64::from_le_bytes([
            rec[0], rec[1], rec[2], rec[3], rec[4], rec[5], rec[6], rec[7],
        ]);
        let gcnt = u32::from_le_bytes([rec[8], rec[9], rec[10], rec[11]]);
        let gpad = u32::from_le_bytes([rec[12], rec[13], rec[14], rec[15]]);
        // SAFETY: `i < ng_us` within allocated arrays.
        unsafe {
            *dim.key.add(i) = gkey;
            *dim.count.add(i) = gcnt;
        }
        if gpad != 0 || (h.nullg != 0 && i == ng_us - 1 && gkey != 0) {
            return 0;
        }
        for m in 0..nm {
            let mo = 16 + m * 40;
            let km = &rec[mo..mo + 40];
            let nn = u32::from_le_bytes([km[0], km[1], km[2], km[3]]);
            let pad = u32::from_le_bytes([km[4], km[5], km[6], km[7]]);
            if pad != 0 {
                return 0;
            }
            let mn = le_i64(km, 8);
            let mx = le_i64(km, 16);
            let sum_lo = u64_at(km, 24);
            let sum_hi = u64_at(km, 32);
            // SAFETY: `i < ng_us` within allocated arrays.
            unsafe {
                *dim.nn[m].add(i) = nn;
                *dim.sum[m].add(i) = SiftW128C {
                    lo: sum_lo,
                    hi: sum_hi as i64,
                };
                *dim.min[m].add(i) = mn;
                *dim.max[m].add(i) = mx;
            }
        }
        if i > 0 && i + usize::from(h.nullg) < ng_us {
            // SAFETY: `i - 1 < ng_us`.
            let prev = unsafe { *dim.key.add(i - 1) };
            if gkey <= prev {
                return 0;
            }
        }
    }
    size as u32
}

/// # Safety
/// `t` and `d` must be valid pointers.
pub unsafe extern "C" fn sift_ktab_check(t: *const SiftCKtab, d: *const SiftCHistDimC) -> bool {
    if t.is_null() || d.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `t` and `d`.
    let tr = unsafe { &*t };
    // SAFETY: caller guarantees valid `d`.
    let dr = unsafe { &*d };
    let mut found: Option<&KtLeaf> = None;
    for i in 0..(tr.nleaf as usize) {
        // SAFETY: `i < tr.nleaf`.
        let l = unsafe { &*tr.leaf.add(i) };
        if l.leaf == dr.leaf {
            found = Some(l);
        }
    }
    let Some(l) = found else {
        return false;
    };
    if l.dead || dr.nmeas < 0 || dr.nmeas > live_meas(tr, l) {
        return false;
    }
    // SAFETY: `l` is valid.
    let blob = unsafe { encode_leaf_blob(l, dr.nmeas) };
    let mut e = core::mem::MaybeUninit::<SiftCHistDimC>::zeroed();
    // SAFETY: `tr.s`, `blob`, `tr.cx`, and `e` are valid.
    let used = unsafe {
        sift_ktab_decode(
            tr.s,
            blob.as_ptr(),
            blob.len() as u32,
            tr.cx,
            e.as_mut_ptr(),
        )
    };
    if used as usize != blob.len() {
        return false;
    }
    // SAFETY: `sift_ktab_decode` succeeded and initialized `e`.
    let er = unsafe { e.assume_init() };
    if er.ngroups != dr.ngroups || er.has_null != dr.has_null {
        return false;
    }
    let ng = er.ngroups as usize;
    let nm = dr.nmeas as usize;
    // SAFETY: decoded and stored arrays hold `ng` elements.
    unsafe {
        if core::slice::from_raw_parts(er.key, ng) != core::slice::from_raw_parts(dr.key, ng)
            || core::slice::from_raw_parts(er.count, ng)
                != core::slice::from_raw_parts(dr.count, ng)
            || er.meas[..nm] != dr.meas[..nm]
        {
            return false;
        }
        for m in 0..nm {
            if core::slice::from_raw_parts(er.nn[m], ng)
                != core::slice::from_raw_parts(dr.nn[m], ng)
                || core::slice::from_raw_parts(er.sum[m], ng)
                    != core::slice::from_raw_parts(dr.sum[m], ng)
                || core::slice::from_raw_parts(er.min[m], ng)
                    != core::slice::from_raw_parts(dr.min[m], ng)
                || core::slice::from_raw_parts(er.max[m], ng)
                    != core::slice::from_raw_parts(dr.max[m], ng)
            {
                return false;
            }
        }
    }
    true
}
