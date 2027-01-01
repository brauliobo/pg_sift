use crate::plan::bridge::shells;
use core::cell::RefCell;
use core::ffi::{c_char, c_int};
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicU64, Ordering};
use core::{ptr, slice};
use sift_abi::pg::NUMERICOID;
use sift_pg_agg_exec::abi::vec::make_strview;
use sift_pg_base::pg::borrow::PgRef;

use crate::hooks::sift_distinct_f64_bits;
use sift_abi::agg::{
    SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW, SVEC_UUID,
};
use sift_pg_agg_abi::vector::{CSiftStrView, CSiftUuid16, CSiftVec};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;

use crate::plan::abi::star::{
    CSiftStarProbe, CSiftStarRow, SIFT_STAR_MAX_KEYS, SIFT_STAR_NULL_KEY_HASH, SSC_F64, SSC_STR, star_anti,
    star_date_to_ts_key, star_hash_bytes64, star_keeps_fact, star_mix64, star_period,
};
use crate::plan::bridge::support::host_free_ptr;
use crate::plan::star::exec::sift_star_row_hash;
use crate::plan::views::StarDimView;
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};

pub const DICT_CACHE_MAX: usize = 8192;
pub const DICT_HASH_SLOTS: usize = 2;

static STAR_DICT_HASH_BYTES: AtomicU64 = AtomicU64::new(0);

/// Reads (and optionally resets) the testing dict-hash byte counter (`sift_rs_star_dict_hash_bytes`).
pub extern "C" fn sift_rs_star_dict_hash_bytes(reset: bool) -> u64 {
    if reset { STAR_DICT_HASH_BYTES.swap(0, Ordering::Relaxed) } else { STAR_DICT_HASH_BYTES.load(Ordering::Relaxed) }
}

#[derive(Debug)]
pub struct DictHashSlot {
    pub dict_gen: u64,
    pub bytes: usize,
    pub n: u32,
    pub done: [u64; DICT_CACHE_MAX / 64],
    pub hashes: [u64; DICT_CACHE_MAX],
}

impl DictHashSlot {
    const fn new() -> Self {
        Self { dict_gen: 0, bytes: 0, n: 0, done: [0; DICT_CACHE_MAX / 64], hashes: [0; DICT_CACHE_MAX] }
    }
}

#[derive(Debug)]
pub struct DictRowSlot {
    pub dim: usize,
    pub head: usize,
    pub nrows: u32,
    pub ht_cap: u32,
    pub dict_gen: u64,
    pub bytes: usize,
    pub n: u32,
    pub null_row: u32,
    pub row_ids: [u32; DICT_CACHE_MAX],
}

impl DictRowSlot {
    const fn new() -> Self {
        Self {
            dim: 0,
            head: 0,
            nrows: 0,
            ht_cap: 0,
            dict_gen: 0,
            bytes: 0,
            n: 0,
            null_row: u32::MAX,
            row_ids: [u32::MAX; DICT_CACHE_MAX],
        }
    }
}

#[derive(Debug)]
pub struct StarThreadCache {
    pub hash_slots: [DictHashSlot; DICT_HASH_SLOTS],
    pub hash_rr: u32,
    pub row_slot: DictRowSlot,
}

impl StarThreadCache {
    const fn new() -> Self {
        Self { hash_slots: [DictHashSlot::new(), DictHashSlot::new()], hash_rr: 0, row_slot: DictRowSlot::new() }
    }
}

sift_pg_base::pg_backend_local! {
    static CACHE: RefCell<StarThreadCache> = const { RefCell::new(StarThreadCache::new()) };
}

#[inline]
pub(super) fn with_star_cache<T>(f: impl FnOnce(&mut StarThreadCache) -> T) -> T {
    CACHE.with(|cache| f(&mut cache.borrow_mut()))
}

#[inline]
fn hash_dict_bytes(gd: &CSiftGranuleDict, off: usize, len: usize) -> u64 {
    #[cfg(feature = "testing")]
    STAR_DICT_HASH_BYTES.fetch_add(len as u64, Ordering::Relaxed);
    let bytes = if len == 0 || gd.bytes.is_null() {
        &[]
    } else {
        // SAFETY: `gd.bytes + off` holds `len` readable bytes.
        unsafe { crate::guard::opt_slice(gd.bytes.cast::<u8>().add(off), len) }
    };
    star_hash_bytes64(bytes)
}

#[inline]
pub const fn dict_cache_valid(gd: &CSiftGranuleDict, dict_gen: u64) -> bool {
    gd.gcx_gen != 0 && gd.gcx_gen == dict_gen
}

pub fn dict_hash_in_cache(
    cache: &mut StarThreadCache,
    gd: &CSiftGranuleDict,
    code: u32,
    off: usize,
    len: usize,
) -> u64 {
    let bytes_addr = gd.bytes as usize;
    let mut slot_idx = None;
    for i in 0..DICT_HASH_SLOTS {
        let s = &cache.hash_slots[i];
        if dict_cache_valid(gd, s.dict_gen) && s.bytes == bytes_addr && s.n == gd.n {
            slot_idx = Some(i);
            break;
        }
    }
    let idx = slot_idx.unwrap_or_else(|| {
        let i = (cache.hash_rr as usize) & (DICT_HASH_SLOTS - 1);
        cache.hash_rr = cache.hash_rr.wrapping_add(1);
        let s = &mut cache.hash_slots[i];
        s.dict_gen = gd.gcx_gen;
        s.bytes = bytes_addr;
        s.n = gd.n;
        s.done[..(gd.n as usize).div_ceil(64)].fill(0);
        i
    });
    let s = &mut cache.hash_slots[idx];
    let (w, bit) = ((code >> 6) as usize, 1u64 << (code & 63));
    if (s.done[w] & bit) == 0 {
        s.hashes[code as usize] = hash_dict_bytes(gd, off, len);
        s.done[w] |= bit;
    }
    s.hashes[code as usize]
}

/// Computes or retrieves cached hash for dictionary code `code` (`sift_star_dict_hash`).
///
/// # Safety
/// `gd` must be valid and `code < gd.n`.
pub unsafe fn sift_star_dict_hash(gd: &CSiftGranuleDict, code: u32) -> u64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (off, len) = {
            let off = *gd.off.add(code as usize) as usize;
            (off, (*gd.off.add(code as usize + 1) as usize) - off)
        };
        if gd.gcx_gen == 0 || (gd.n as usize) > DICT_CACHE_MAX {
            return hash_dict_bytes(gd, off, len);
        }
        with_star_cache(|cache| dict_hash_in_cache(cache, gd, code, off, len))
    }
}

#[derive(Copy, Clone, Debug)]
pub struct ProbeCell {
    pub i: i64,
    pub p: *const c_char,
    pub len: u32,
    pub isnull: bool,
    pub uuid: [u8; 16],
    pub wire: *mut sift_abi::PgNode,
}

impl Default for ProbeCell {
    fn default() -> Self {
        Self { i: 0, p: ptr::null(), len: 0, isnull: false, uuid: [0; 16], wire: ptr::null_mut() }
    }
}

#[inline]
unsafe fn free_if_nonnull(p: *mut sift_abi::PgNode) {
    if !p.is_null() {
        // SAFETY: `p` was allocated by `sift_distinct_numeric_wire`.
        unsafe { host_free_ptr(p) };
    }
}

#[inline]
pub unsafe fn free_cells(cells: &mut [ProbeCell], n: usize) {
    for c in cells.iter_mut().take(n) {
        // SAFETY: frees wire if non-null.
        unsafe { free_if_nonnull(c.wire) };
        c.wire = ptr::null_mut();
    }
}

pub unsafe fn probe_cell(v: &CSiftVec, r: u32, date_to_ts: bool, c: &mut ProbeCell) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nan = !v.nan_ptr().is_null() && (((*v.nan_ptr().add((r >> 6) as usize)) >> (r & 63)) & 1) != 0;
        c.wire = ptr::null_mut();
        if nan {
            c.isnull = false;

            shells::probe_numeric_wire(
                PgRef::from_raw(ptr::from_ref(v).cast()),
                r,
                true,
                &mut c.p,
                &mut c.len,
                &mut c.wire,
            );

            return;
        }
        c.isnull = !v.valid_at(r as usize);
        if c.isnull {
            return;
        }
        let idx = r as usize;
        match v.ty() {
            SVEC_DICT32 => {
                let d = &*v.dict_ptr().cast::<CSiftGranuleDict>();
                let code = ptr::read_unaligned(v.data_mut_ptr().cast::<u32>().add(idx)) as usize;
                let off = *d.off.add(code);
                c.p = d.bytes.add(off as usize);
                c.len = *d.off.add(code + 1) - off;
            }
            SVEC_STRVIEW => {
                let sv = &*v.data_mut_ptr().cast::<CSiftStrView>().add(idx);
                let bytes = sv.as_bytes();
                c.p = bytes.as_ptr().cast();
                c.len = sv.len;
            }
            SVEC_UUID => {
                let u = *v.data_mut_ptr().cast::<CSiftUuid16>().add(idx);
                c.uuid[..8].copy_from_slice(&u.hi.to_be_bytes());
                c.uuid[8..].copy_from_slice(&u.lo.to_be_bytes());
                c.p = c.uuid.as_ptr().cast();
                c.len = 16;
            }
            SVEC_NUM64 | SVEC_NUM128 => {
                shells::probe_numeric_wire(
                    PgRef::from_raw(ptr::from_ref(v).cast()),
                    r,
                    false,
                    &mut c.p,
                    &mut c.len,
                    &mut c.wire,
                );
            }
            SVEC_DATUM => {
                if v.typid == NUMERICOID {
                    shells::probe_numeric_wire(
                        PgRef::from_raw(ptr::from_ref(v).cast()),
                        r,
                        false,
                        &mut c.p,
                        &mut c.len,
                        &mut c.wire,
                    );
                } else {
                    c.p = *v.data_mut_ptr().cast::<*const c_char>().add(idx);
                    c.len = v.typlen as u32;
                }
            }
            SVEC_F64 => {
                let f = ptr::read_unaligned(v.data_mut_ptr().cast::<f64>().add(idx));
                c.i = sift_distinct_f64_bits(f) as i64;
            }
            SVEC_I32 => {
                let iv = ptr::read_unaligned(v.data_mut_ptr().cast::<i32>().add(idx));
                c.i = if date_to_ts { star_date_to_ts_key(iv) } else { i64::from(iv) };
            }
            SVEC_BOOL => {
                c.i = i64::from(*v.data_mut_ptr().cast::<u8>().add(idx));
            }
            _ => {
                let iv = ptr::read_unaligned(v.data_mut_ptr().cast::<i64>().add(idx));
                c.i = if date_to_ts { star_date_to_ts_key(iv as i32) } else { iv };
            }
        }
    }
}

#[inline(always)]
fn bytes_eq_fast(a: &[u8], b: &[u8]) -> bool {
    fn ends<const N: usize>(a: &[u8], b: &[u8]) -> bool {
        (a.first_chunk::<N>() == b.first_chunk::<N>()) & (a.last_chunk::<N>() == b.last_chunk::<N>())
    }
    match a.len() {
        2..=3 => ends::<2>(a, b),
        4..=7 => ends::<4>(a, b),
        8..=15 => ends::<8>(a, b),
        16..=32 => ends::<16>(a, b),
        _ => a == b,
    }
}

#[inline(always)]
pub unsafe fn key_matches(d: &CSiftStarDim, row0: u32, k: &[ProbeCell]) -> bool {
    let view = StarDimView::new(d);
    let idx = row0 as usize;
    let nk = view.nkeys().min(k.len()).min(d.col.len());
    let (ks, kcls) = (&k[..nk], &d.shape.kcls[..nk]);
    for c in 0..nk {
        let kc = &ks[c];
        let da = view.nulls(c)[idx] != 0;
        if da || kc.isnull {
            if da != kc.isnull {
                return false;
            }
            continue;
        }
        if kcls[c] == SSC_STR {
            let dlen = view.lens(c)[idx];
            if dlen != kc.len {
                return false;
            }
            if dlen > 0 {
                let off = view.cols(c)[idx] as usize;
                // SAFETY: caller upholds `d.arena` and `kc.p` hold `dlen` readable bytes.
                unsafe {
                    let a = d.arena.cast::<u8>().add(off);
                    if !bytes_eq_fast(
                        crate::guard::opt_slice(a, dlen as usize),
                        crate::guard::opt_slice(kc.p.cast(), dlen as usize),
                    ) {
                        return false;
                    }
                }
            }
        } else if view.cols(c)[idx] != (kc.i as u64) {
            return false;
        }
    }
    true
}

#[inline]
unsafe fn hash_probe_cell(vec: &CSiftVec, r: u32, cls: u32, c: &ProbeCell) -> u64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if cls == SSC_STR {
            if vec.ty() == SVEC_DICT32 {
                let code = ptr::read_unaligned(vec.data_mut_ptr().cast::<u32>().add(r as usize));
                sift_star_dict_hash(&*vec.dict_ptr().cast(), code)
            } else if c.len == 0 {
                star_hash_bytes64(&[])
            } else {
                star_hash_bytes64(crate::guard::opt_slice(c.p.cast::<u8>(), c.len as usize))
            }
        } else {
            star_mix64(c.i as u64)
        }
    }
}

pub unsafe fn key_slot(d: &CSiftStarDim, p: &CSiftStarProbe, r: u32, k: &mut [ProbeCell]) -> Option<u32> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut h = 0u64;
        for c in 0..(d.shape.nkeys as usize) {
            let d2ts = ((d.shape.date_to_ts_mask >> c) & 1) != 0;
            probe_cell(&*p.key[c], r, d2ts, &mut k[c]);
            let kh = if k[c].isnull {
                if ((d.shape.null_safe >> c) & 1) == 0 {
                    free_cells(k, c);
                    return None;
                }
                SIFT_STAR_NULL_KEY_HASH
            } else {
                hash_probe_cell(&*p.key[c], r, d.shape.kcls[c], &k[c])
            };
            h = star_mix64(h.wrapping_mul(31).wrapping_add(kh));
        }
        Some((h as u32) & (d.ht_cap - 1))
    }
}

#[inline(always)]
fn scalar_first(d: &CSiftStarDim, value: i64, valid: bool) -> u32 {
    if !valid && (d.shape.null_safe & 1) == 0 {
        return 0;
    }

    let kh = if valid { star_mix64(value as u64) } else { SIFT_STAR_NULL_KEY_HASH };
    let slot = (star_mix64(kh) as u32) & (d.ht_cap - 1);
    slot_first_i64(d, slot, value, !valid)
}

#[inline(always)]
fn slot_first_i64(d: &CSiftStarDim, mut slot: u32, key: i64, isnull: bool) -> u32 {
    let view = StarDimView::new(d);
    let (mask, heads, null0, col0, ku) = (d.ht_cap - 1, view.head(), view.nulls(0), view.cols(0), key as u64);
    loop {
        let head = heads[slot as usize];
        if head == 0 {
            return 0;
        }
        let idx = (head - 1) as usize;
        let dn = null0[idx] != 0;
        if dn == isnull && (isnull || col0[idx] == ku) {
            return head;
        }
        slot = (slot + 1) & mask;
    }
}

#[inline(always)]
pub unsafe fn slot_first(d: &CSiftStarDim, mut slot: u32, k: &[ProbeCell]) -> u32 {
    if d.shape.nkeys == 1 && d.shape.kcls[0] != SSC_STR {
        return slot_first_i64(d, slot, k[0].i, k[0].isnull);
    }
    let view = StarDimView::new(d);
    let (mask, heads) = (d.ht_cap - 1, view.head());
    loop {
        let head = heads[slot as usize];
        // SAFETY: caller upholds `k` matches `d.shape.nkeys`.
        if head == 0 || unsafe { key_matches(d, head - 1, k) } {
            return head;
        }
        slot = (slot + 1) & mask;
    }
}

#[inline]
fn hash_first_with(d: &CSiftStarDim, p: &CSiftStarProbe, r: u32, k: &mut [ProbeCell]) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let Some(slot) = key_slot(d, p, r, k) else {
            return 0;
        };
        let res = slot_first(d, slot, k);
        free_cells(k, d.shape.nkeys as usize);
        res
    }
}

pub unsafe fn hash_first(d: &CSiftStarDim, p: &CSiftStarProbe, r: u32) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.dense {
            let mut c0 = ProbeCell::default();
            probe_cell(&*p.key[0], r, false, &mut c0);
            return if c0.isnull { 0 } else { StarDimView::new(d).dense_row(c0.i) };
        }
        if d.shape.nkeys == 1 && d.shape.kcls[0] != SSC_STR {
            let mut c0 = ProbeCell::default();
            probe_cell(&*p.key[0], r, (d.shape.date_to_ts_mask & 1) != 0, &mut c0);
            return scalar_first(d, c0.i, !c0.isnull);
        }
        if d.shape.nkeys <= 2 {
            let mut k = [ProbeCell::default(); 2];
            return hash_first_with(d, p, r, &mut k);
        }
        let mut k = [ProbeCell::default(); SIFT_STAR_MAX_KEYS];
        hash_first_with(d, p, r, &mut k)
    }
}

/// Probes a single stored i64 key (`sift_star_probe_i64`).
///
/// # Safety
/// `d` must be valid.
pub unsafe fn sift_star_probe_i64(d: &CSiftStarDim, key: i64, valid: bool) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.dense {
            return if valid { StarDimView::new(d).dense_row(key) } else { 0 };
        }
        if d.shape.nkeys == 1 {
            let value = if valid && (d.shape.date_to_ts_mask & 1) != 0 { star_date_to_ts_key(key as i32) } else { key };
            return scalar_first(d, value, valid);
        }
        let mut cells = [ProbeCell::default(); SIFT_STAR_MAX_KEYS];
        let mut hash = 0u64;
        for (k, cell) in cells.iter_mut().enumerate().take(d.shape.nkeys as usize) {
            if !valid && ((d.shape.null_safe >> k) & 1) == 0 {
                return 0;
            }
            let value =
                if valid && ((d.shape.date_to_ts_mask >> k) & 1) != 0 { star_date_to_ts_key(key as i32) } else { key };
            cell.i = value;
            cell.isnull = !valid;
            let kh = if valid { star_mix64(value as u64) } else { SIFT_STAR_NULL_KEY_HASH };
            hash = star_mix64(hash.wrapping_mul(31).wrapping_add(kh));
        }
        slot_first(d, (hash as u32) & (d.ht_cap - 1), &cells)
    }
}

/// Probes `d` using the single key of row `row` from `src` (`sift_star_probe_key`).
///
/// # Safety
/// `d` and `src` must be valid 1-key dimensions and `row` valid in `src`.
pub unsafe fn sift_star_probe_key(d: &CSiftStarDim, src: &CSiftStarDim, row: u32) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (d_view, src_view) = (StarDimView::new(d), StarDimView::new(src));
        if src_view.row_null_key(row) {
            return 0;
        }
        let bits =
            if src.dense { src.dbase.wrapping_add(i64::from(row)) } else { src_view.cols(0)[row as usize] as i64 };
        let isnull = !src.dense && src_view.nulls(0)[row as usize] != 0;
        if d.dense {
            return if !isnull { d_view.dense_row(bits) } else { 0 };
        }
        let h = sift_star_row_hash(src, row);
        let slot = (h as u32) & (d.ht_cap - 1);
        if src.shape.kcls[0] != SSC_STR {
            return slot_first_i64(d, slot, bits, isnull);
        }
        let mut cell = ProbeCell { i: bits, isnull, ..ProbeCell::default() };
        if !isnull {
            cell.p = src.arena.add(bits as usize);
            cell.len = src_view.lens(0)[row as usize];
        }
        slot_first(d, slot, slice::from_ref(&cell))
    }
}

#[inline]
const fn part_of_hash(h: u64, nparts: u32) -> u32 {
    ((h >> 32) as u32) % nparts
}

/// Computes hash partition of dimension row `row` (`sift_star_row_part`).
///
/// # Safety
/// `sh_ptr` and `row_ptr` must be valid.
pub unsafe fn sift_star_row_part(sh_ptr: &CSiftStarShape, row_ptr: &CSiftStarRow, nparts: u32) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (sh, row) = (sh_ptr, row_ptr);
        if star_period(sh.mode) {
            return 0;
        }
        let mut h = 0u64;
        for k in 0..(sh.nkeys as usize) {
            let kh = if row.key_null[k] {
                if ((sh.null_safe >> k) & 1) == 0 {
                    return 0;
                }
                SIFT_STAR_NULL_KEY_HASH
            } else if sh.kcls[k] == SSC_STR {
                let len = row.key_len[k] as usize;
                if len == 0 {
                    star_hash_bytes64(&[])
                } else {
                    star_hash_bytes64(crate::guard::opt_slice(row.key_p[k].cast::<u8>(), len))
                }
            } else if sh.kcls[k] == SSC_F64 {
                star_mix64(sift_distinct_f64_bits(f64::from_bits(row.key_i[k] as u64)))
            } else {
                star_mix64(row.key_i[k] as u64)
            };
            h = star_mix64(h.wrapping_mul(31).wrapping_add(kh));
        }
        part_of_hash(h, nparts)
    }
}

/// Checks if rows of `d` fall in more than one of `nparts` partitions (`sift_star_dim_splits`).
///
/// # Safety
/// `d` must be valid.
pub unsafe fn sift_star_dim_splits(d: &CSiftStarDim, nparts: u32) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let view = StarDimView::new(d);
        let n = if d.dense { d.dcap } else { d.nrows };
        let mut first: Option<u32> = None;
        for i in 0..n {
            if d.dense && !view.dense_has(u64::from(i)) {
                continue;
            }
            let p = if view.row_null_key(i) { 0 } else { part_of_hash(sift_star_row_hash(d, i), nparts) };
            match first {
                None => first = Some(p),
                Some(f) if f != p => return true,
                _ => {}
            }
        }
        false
    }
}

/// Computes hash partition of fact probe row `r` (`sift_star_probe_part`).
///
/// # Safety
/// `sh_ptr` and `p_ptr` must be valid for row `r`.
pub unsafe fn sift_star_probe_part(sh: &CSiftStarShape, p: &CSiftStarProbe, r: u32, nparts: u32) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if star_period(sh.mode) {
            return 0;
        }
        let mut h = 0u64;
        for k in 0..(sh.nkeys as usize) {
            let mut c = ProbeCell::default();
            let d2ts = ((sh.date_to_ts_mask >> k) & 1) != 0;
            probe_cell(&*p.key[k], r, d2ts, &mut c);
            let kh = if c.isnull {
                if ((sh.null_safe >> k) & 1) == 0 {
                    return 0;
                }
                SIFT_STAR_NULL_KEY_HASH
            } else {
                hash_probe_cell(&*p.key[k], r, sh.kcls[k], &c)
            };
            if !c.wire.is_null() {
                host_free_ptr(c.wire);
            }
            h = star_mix64(h.wrapping_mul(31).wrapping_add(kh));
        }
        part_of_hash(h, nparts)
    }
}

/// Applies join match mask to fact row active bitmap (`sift_star_apply`).
///
pub fn sift_star_apply(mode: u32, matches: &[u32], mask: &mut [u64]) {
    if star_keeps_fact(mode) {
        return;
    }
    let anti = star_anti(mode);
    for (word, rows) in mask.iter_mut().zip(matches.chunks(64)) {
        for (i, &row) in rows.iter().enumerate() {
            if (row != 0) == anti {
                *word &= !(1u64 << i);
            }
        }
    }
}

#[inline]
fn gather<T: Copy>(
    rows: &[u32],
    dst: &mut [MaybeUninit<T>],
    valid: &mut [u64],
    empty: T,
    mut fetch: impl FnMut(u32) -> Option<T>,
) {
    let mut prev = 0;
    let mut value = None;
    for ((rows, dst), word) in rows.chunks(64).zip(dst.chunks_mut(64)).zip(valid.iter_mut()) {
        let mut bits = 0;
        for (i, (&row, slot)) in rows.iter().zip(dst).enumerate() {
            if row != prev {
                prev = row;
                value = row.checked_sub(1).and_then(&mut fetch);
            }
            bits |= u64::from(value.is_some()) << i;
            slot.write(value.unwrap_or(empty));
        }
        *word = bits;
    }
    valid.iter_mut().skip(rows.len().div_ceil(64)).for_each(|word| *word = 0);
}
/// # Safety
/// The dimension must own the payload for every nonzero row through its last use.
pub unsafe fn sift_star_gather_bits(
    d: &CSiftStarDim,
    pay: c_int,
    rows: &[u32],
    dst: &mut [MaybeUninit<u64>],
    valid: &mut [u64],
) {
    let view = StarDimView::new(d);
    let pay = pay as usize;
    gather(rows, dst, valid, 0, |row| (!view.pay_null(pay, row)).then(|| view.pay_bits(pay, row)));
}
/// # Safety
/// The dimension must own the payload for every nonzero row through its last use.
pub unsafe fn sift_star_gather_datum(
    d: &CSiftStarDim,
    pay: c_int,
    rows: &[u32],
    dst: &mut [MaybeUninit<u64>],
    valid: &mut [u64],
) {
    let view = StarDimView::new(d);
    let pay = pay as usize;
    gather(rows, dst, valid, 0, |row| {
        (!view.pay_null(pay, row)).then(|| d.arena.wrapping_add(view.pay_bits(pay, row) as usize) as u64)
    });
}
/// # Safety
/// The dimension must own the payload for every nonzero row through its last use.
pub unsafe fn sift_star_gather_str(
    d: &CSiftStarDim,
    pay: c_int,
    rows: &[u32],
    dst: &mut [MaybeUninit<CSiftStrView>],
    valid: &mut [u64],
) {
    let view = StarDimView::new(d);
    let pay = pay as usize;
    let string = |off: u64, len: u32| unsafe {
        make_strview(crate::guard::opt_slice(d.arena.wrapping_add(off as usize).cast(), len as usize))
    };
    if d.dense {
        let (lengths, nulls) = (view.dlen(pay), view.dnull(pay));
        gather(rows, dst, valid, CSiftStrView::empty(), |idx| {
            ((nulls[(idx >> 6) as usize] >> (idx & 63)) & 1 == 0)
                .then(|| string(view.dense_bits(pay, idx), lengths[idx as usize]))
        });
    } else {
        let col = view.nkeys() + pay;
        let (offsets, lengths, nulls) = (view.cols(col), view.lens(col), view.nulls(col));
        gather(rows, dst, valid, CSiftStrView::empty(), |idx| {
            let i = idx as usize;
            (nulls[i] == 0).then(|| string(offsets[i], lengths[i]))
        });
    }
}
