//! Live C-ABI exports for `src/agg/star/probe.c` (part 1: dict hash cache, cell extraction,
//! single-key probes, partitioning, apply, and payload gathers).

use crate::plan::bridge::shells;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicU64, Ordering};
use core::{ptr, slice};
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::pg::NUMERICOID;

use crate::hooks::sift_distinct_f64_bits;
use sift_abi::agg::{
    SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW,
    SVEC_UUID,
};
use sift_pg_agg_abi::vector::{CSiftStrView, CSiftVec};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;

use crate::plan::abi::star::{
    CSiftStarProbe, CSiftStarRow, SIFT_STAR_MAX_KEYS, SIFT_STAR_NULL_KEY_HASH, SSC_F64, SSC_STR,
    star_anti, star_date_to_ts_key, star_dense_has, star_dense_row, star_hash_bytes64,
    star_keeps_fact, star_mix64, star_pay_bits, star_pay_null, star_period, star_row_null_key,
};
use crate::plan::bridge::support::{bit_at, host_free_ptr};
use crate::plan::star::exec::sift_star_row_hash;
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};

pub const DICT_CACHE_MAX: usize = 8192;
pub const DICT_HASH_SLOTS: usize = 2;

#[inline]
unsafe fn sift_agg2_probe_numeric_wire(
    v: *const CSiftVec,
    r: u32,
    is_nan: bool,
    p_out: *mut *const c_char,
    len_out: *mut u32,
    wire_out: *mut *mut sift_abi::PgNode,
) -> bool {
    // SAFETY: delegates to `SIFT_HOST_TRY`-guarded leaf op in `agg::plan`.
    unsafe { shells::probe_numeric_wire(v.cast(), r, is_nan, p_out, len_out, wire_out) }
}

static STAR_DICT_HASH_BYTES: AtomicU64 = AtomicU64::new(0);

/// Reads (and optionally resets) the testing dict-hash byte counter (`sift_rs_star_dict_hash_bytes`).
pub extern "C" fn sift_rs_star_dict_hash_bytes(reset: bool) -> u64 {
    if reset {
        STAR_DICT_HASH_BYTES.swap(0, Ordering::Relaxed)
    } else {
        STAR_DICT_HASH_BYTES.load(Ordering::Relaxed)
    }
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
        Self {
            dict_gen: 0,
            bytes: 0,
            n: 0,
            done: [0; DICT_CACHE_MAX / 64],
            hashes: [0; DICT_CACHE_MAX],
        }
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
        Self {
            hash_slots: [DictHashSlot::new(), DictHashSlot::new()],
            hash_rr: 0,
            row_slot: DictRowSlot::new(),
        }
    }
}

#[cfg(all(feature = "host-pg", not(feature = "testing"), not(test)))]
struct StarCache(RefCell<StarThreadCache>);

#[cfg(all(feature = "host-pg", not(feature = "testing"), not(test)))]
// SAFETY: Only PostgreSQL's single backend thread executes star probes.
unsafe impl Sync for StarCache {}

#[inline]
pub(super) fn with_star_cache<T>(f: impl FnOnce(&mut StarThreadCache) -> T) -> T {
    #[cfg(all(feature = "host-pg", not(feature = "testing"), not(test)))]
    {
        static CACHE: StarCache = StarCache(RefCell::new(StarThreadCache::new()));
        f(&mut CACHE.0.borrow_mut())
    }
    #[cfg(any(not(feature = "host-pg"), feature = "testing", test))]
    {
        thread_local! {
            static CACHE: RefCell<StarThreadCache> = const { RefCell::new(StarThreadCache::new()) };
        }
        CACHE.with(|cache| f(&mut cache.borrow_mut()))
    }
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
/// `gd_ptr` must be valid and `code < gd.n`.
pub unsafe fn sift_star_dict_hash(gd_ptr: *const CSiftGranuleDict, code: u32) -> u64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (gd, off, len) = {
            let gd = &*gd_ptr;
            let off = *gd.off.add(code as usize) as usize;
            (gd, off, (*gd.off.add(code as usize + 1) as usize) - off)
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
        Self {
            i: 0,
            p: ptr::null(),
            len: 0,
            isnull: false,
            uuid: [0; 16],
            wire: ptr::null_mut(),
        }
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

use sift_pg_agg_abi::vector::CSiftUuid16;

pub unsafe fn probe_cell(v_ptr: *const CSiftVec, r: u32, date_to_ts: bool, c: &mut ProbeCell) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let v = &*v_ptr;
        let nan = !v.nan.is_null() && (((*v.nan.add((r >> 6) as usize)) >> (r & 63)) & 1) != 0;
        c.wire = ptr::null_mut();
        if nan {
            c.isnull = false;

            sift_agg2_probe_numeric_wire(v_ptr, r, true, &mut c.p, &mut c.len, &mut c.wire);

            return;
        }
        c.isnull = !v.valid_at(r as usize);
        if c.isnull {
            return;
        }
        let idx = r as usize;
        match v.r#type {
            SVEC_DICT32 => {
                let d = &*v.dict.cast::<CSiftGranuleDict>();
                let code = ptr::read_unaligned(v.data.cast::<u32>().add(idx)) as usize;
                let off = *d.off.add(code);
                c.p = d.bytes.add(off as usize);
                c.len = *d.off.add(code + 1) - off;
            }
            SVEC_STRVIEW => {
                let sv = &*v.data.cast::<CSiftStrView>().add(idx);
                let bytes = sv.as_bytes();
                c.p = bytes.as_ptr().cast();
                c.len = sv.len;
            }
            SVEC_UUID => {
                let u = *v.data.cast::<CSiftUuid16>().add(idx);
                c.uuid[..8].copy_from_slice(&u.hi.to_be_bytes());
                c.uuid[8..].copy_from_slice(&u.lo.to_be_bytes());
                c.p = c.uuid.as_ptr().cast();
                c.len = 16;
            }
            SVEC_NUM64 | SVEC_NUM128 => {
                sift_agg2_probe_numeric_wire(v_ptr, r, false, &mut c.p, &mut c.len, &mut c.wire);
            }
            SVEC_DATUM => {
                if v.typid == NUMERICOID {
                    sift_agg2_probe_numeric_wire(
                        v_ptr,
                        r,
                        false,
                        &mut c.p,
                        &mut c.len,
                        &mut c.wire,
                    );
                } else {
                    c.p = *v.data.cast::<*const c_char>().add(idx);
                    c.len = v.typlen as u32;
                }
            }
            SVEC_F64 => {
                let f = ptr::read_unaligned(v.data.cast::<f64>().add(idx));
                c.i = sift_distinct_f64_bits(f) as i64;
            }
            SVEC_I32 => {
                let iv = ptr::read_unaligned(v.data.cast::<i32>().add(idx));
                c.i = if date_to_ts {
                    star_date_to_ts_key(iv)
                } else {
                    i64::from(iv)
                };
            }
            SVEC_BOOL => {
                c.i = i64::from(*v.data.cast::<u8>().add(idx));
            }
            _ => {
                let iv = ptr::read_unaligned(v.data.cast::<i64>().add(idx));
                c.i = if date_to_ts {
                    star_date_to_ts_key(iv as i32)
                } else {
                    iv
                };
            }
        }
    }
}

#[inline(always)]
unsafe fn bytes_eq_fast(a: *const u8, b: *const u8, len: usize) -> bool {
    unsafe fn ends<T: Copy + Eq>(a: *const u8, b: *const u8, len: usize) -> bool {
        let tail = len - size_of::<T>();
        // SAFETY: both byte ranges cover the first and last unaligned integer.
        unsafe {
            (a.cast::<T>().read_unaligned() == b.cast::<T>().read_unaligned())
                & (a.add(tail).cast::<T>().read_unaligned()
                    == b.add(tail).cast::<T>().read_unaligned())
        }
    }
    // SAFETY: both keys contain len bytes and each selected width is at most len.
    unsafe {
        if len >= 16 {
            if len > 32 {
                crate::guard::opt_slice(a, len) == crate::guard::opt_slice(b, len)
            } else {
                ends::<u128>(a, b, len)
            }
        } else if len >= 8 {
            ends::<u64>(a, b, len)
        } else if len >= 4 {
            ends::<u32>(a, b, len)
        } else if len >= 2 {
            ends::<u16>(a, b, len)
        } else {
            len == 0 || *a == *b
        }
    }
}

#[inline(always)]
pub unsafe fn key_matches(d: &CSiftStarDim, row0: u32, k: &[ProbeCell]) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let idx = row0 as usize;
        let nk = (d.shape.nkeys as usize).min(k.len()).min(d.col.len());
        let (ks, nulls, kcls, lens, cols) = (
            &k[..nk],
            &d.null[..nk],
            &d.shape.kcls[..nk],
            &d.len[..nk],
            &d.col[..nk],
        );
        for c in 0..nk {
            let kc = &ks[c];
            let da = *nulls[c].add(idx) != 0;
            if da || kc.isnull {
                if da != kc.isnull {
                    return false;
                }
                continue;
            }
            if kcls[c] == SSC_STR {
                let dlen = *lens[c].add(idx);
                if dlen != kc.len {
                    return false;
                }
                if dlen > 0 {
                    let a = d.arena.cast::<u8>().add(*cols[c].add(idx) as usize);
                    if !bytes_eq_fast(a, kc.p.cast::<u8>(), dlen as usize) {
                        return false;
                    }
                }
            } else if *cols[c].add(idx) != (kc.i as u64) {
                return false;
            }
        }
        true
    }
}

#[inline]
unsafe fn hash_probe_cell(v_ptr: *const CSiftVec, r: u32, cls: u32, c: &ProbeCell) -> u64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if cls == SSC_STR {
            let vec = &*v_ptr;
            if vec.r#type == SVEC_DICT32 {
                let code = ptr::read_unaligned(vec.data.cast::<u32>().add(r as usize));
                sift_star_dict_hash(vec.dict.cast(), code)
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

pub unsafe fn key_slot(
    d: &CSiftStarDim,
    p: &CSiftStarProbe,
    r: u32,
    k: &mut [ProbeCell],
) -> Option<u32> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut h = 0u64;
        for c in 0..(d.shape.nkeys as usize) {
            let d2ts = ((d.shape.date_to_ts_mask >> c) & 1) != 0;
            probe_cell(p.key[c], r, d2ts, &mut k[c]);
            let kh = if k[c].isnull {
                if ((d.shape.null_safe >> c) & 1) == 0 {
                    free_cells(k, c);
                    return None;
                }
                SIFT_STAR_NULL_KEY_HASH
            } else {
                hash_probe_cell(p.key[c], r, d.shape.kcls[c], &k[c])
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

    let kh = if valid {
        star_mix64(value as u64)
    } else {
        SIFT_STAR_NULL_KEY_HASH
    };
    let slot = (star_mix64(kh) as u32) & (d.ht_cap - 1);
    slot_first_i64(d, slot, value, !valid)
}

#[inline(always)]
fn slot_first_i64(d: &CSiftStarDim, mut slot: u32, key: i64, isnull: bool) -> u32 {
    let (mask, head_ptr, null0, col0, ku) = (d.ht_cap - 1, d.head, d.null[0], d.col[0], key as u64);
    loop {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the enclosing checks.
        unsafe {
            let head = *head_ptr.add(slot as usize);
            if head == 0 {
                return 0;
            }
            let idx = (head - 1) as usize;
            let dn = *null0.add(idx) != 0;
            if dn == isnull && (isnull || *col0.add(idx) == ku) {
                return head;
            }
            slot = (slot + 1) & mask;
        }
    }
}

#[inline(always)]
pub unsafe fn slot_first(d: &CSiftStarDim, mut slot: u32, k: &[ProbeCell]) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.shape.nkeys == 1 && d.shape.kcls[0] != SSC_STR {
            return slot_first_i64(d, slot, k[0].i, k[0].isnull);
        }
        let (mask, head_ptr) = (d.ht_cap - 1, d.head);
        loop {
            let head = *head_ptr.add(slot as usize);
            if head == 0 || key_matches(d, head - 1, k) {
                return head;
            }
            slot = (slot + 1) & mask;
        }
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
            probe_cell(p.key[0], r, false, &mut c0);
            return if c0.isnull {
                0
            } else {
                star_dense_row(d, c0.i)
            };
        }
        if d.shape.nkeys == 1 && d.shape.kcls[0] != SSC_STR {
            let mut c0 = ProbeCell::default();
            probe_cell(p.key[0], r, (d.shape.date_to_ts_mask & 1) != 0, &mut c0);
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
/// `d_ptr` must be valid.
pub unsafe fn sift_star_probe_i64(d_ptr: *const CSiftStarDim, key: i64, valid: bool) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let d = &*d_ptr;
        if d.dense {
            return if valid { star_dense_row(d, key) } else { 0 };
        }
        if d.shape.nkeys == 1 {
            let value = if valid && (d.shape.date_to_ts_mask & 1) != 0 {
                star_date_to_ts_key(key as i32)
            } else {
                key
            };
            return scalar_first(d, value, valid);
        }
        let mut cells = [ProbeCell::default(); SIFT_STAR_MAX_KEYS];
        let mut hash = 0u64;
        for (k, cell) in cells.iter_mut().enumerate().take(d.shape.nkeys as usize) {
            if !valid && ((d.shape.null_safe >> k) & 1) == 0 {
                return 0;
            }
            let value = if valid && ((d.shape.date_to_ts_mask >> k) & 1) != 0 {
                star_date_to_ts_key(key as i32)
            } else {
                key
            };
            cell.i = value;
            cell.isnull = !valid;
            let kh = if valid {
                star_mix64(value as u64)
            } else {
                SIFT_STAR_NULL_KEY_HASH
            };
            hash = star_mix64(hash.wrapping_mul(31).wrapping_add(kh));
        }
        slot_first(d, (hash as u32) & (d.ht_cap - 1), &cells)
    }
}

/// Probes `d` using the single key of row `row` from `src` (`sift_star_probe_key`).
///
/// # Safety
/// `d_ptr` and `src_ptr` must be valid 1-key dimensions and `row` valid in `src`.
pub unsafe fn sift_star_probe_key(
    d_ptr: *const CSiftStarDim,
    src_ptr: *const CSiftStarDim,
    row: u32,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (d, src) = (&*d_ptr, &*src_ptr);
        if star_row_null_key(src, row) {
            return 0;
        }
        let bits = if src.dense {
            src.dbase.wrapping_add(i64::from(row))
        } else {
            *src.col[0].add(row as usize) as i64
        };
        let isnull = !src.dense && *src.null[0].add(row as usize) != 0;
        if d.dense {
            return if !isnull { star_dense_row(d, bits) } else { 0 };
        }
        let h = sift_star_row_hash(&*src, row);
        let slot = (h as u32) & (d.ht_cap - 1);
        if src.shape.kcls[0] != SSC_STR {
            return slot_first_i64(d, slot, bits, isnull);
        }
        let mut cell = ProbeCell {
            i: bits,
            isnull,
            ..ProbeCell::default()
        };
        if !isnull {
            cell.p = src.arena.add(bits as usize);
            cell.len = *src.len[0].add(row as usize);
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
pub unsafe fn sift_star_row_part(
    sh_ptr: &CSiftStarShape,
    row_ptr: &CSiftStarRow,
    nparts: u32,
) -> u32 {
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
/// `d_ptr` must be valid.
pub unsafe fn sift_star_dim_splits(d_ptr: *const CSiftStarDim, nparts: u32) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let d = &*d_ptr;
        let n = if d.dense { d.dcap } else { d.nrows };
        let mut first: Option<u32> = None;
        for i in 0..n {
            if d.dense && !star_dense_has(d, u64::from(i)) {
                continue;
            }
            let p = if star_row_null_key(d, i) {
                0
            } else {
                part_of_hash(sift_star_row_hash(d, i), nparts)
            };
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
pub unsafe fn sift_star_probe_part(
    sh_ptr: *const CSiftStarShape,
    p_ptr: *const CSiftStarProbe,
    r: u32,
    nparts: u32,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (sh, p) = (&*sh_ptr, &*p_ptr);
        if star_period(sh.mode) {
            return 0;
        }
        let mut h = 0u64;
        for k in 0..(sh.nkeys as usize) {
            let mut c = ProbeCell::default();
            let d2ts = ((sh.date_to_ts_mask >> k) & 1) != 0;
            probe_cell(p.key[k], r, d2ts, &mut c);
            let kh = if c.isnull {
                if ((sh.null_safe >> k) & 1) == 0 {
                    return 0;
                }
                SIFT_STAR_NULL_KEY_HASH
            } else {
                hash_probe_cell(p.key[k], r, sh.kcls[k], &c)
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
/// # Safety
/// `d_ptr`, `match_ptr`, `gate`, and `mask` must cover `n` rows.
pub unsafe fn sift_star_apply(
    d_ptr: *const CSiftStarDim,
    match_ptr: *const u32,
    gate: *const u64,
    n: u16,
    mask: *mut u64,
) -> u16 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mode = (*d_ptr).shape.mode;
        let keeps = star_keeps_fact(mode);
        let anti = star_anti(mode);
        let mut left = 0u16;

        for r in 0..u32::from(n) {
            let w = (r >> 6) as usize;
            let bit = 1u64 << (r & 63);
            if ((*mask.add(w)) & bit) == 0 {
                continue;
            }
            if !keeps {
                let matched = *match_ptr.add(r as usize) != 0 && bit_at(gate, r);
                if matched == anti {
                    *mask.add(w) &= !bit;
                }
            }
            if ((*mask.add(w)) & bit) != 0 {
                left += 1;
            }
        }
        left
    }
}

#[inline]
unsafe fn vstr_make(p: *const c_char, len: u32) -> CSiftStrView {
    let mut v = CSiftStrView::empty();
    v.len = len;
    let src = p.cast::<u8>();
    let n = len as usize;
    // SAFETY: each load stays inside the n-byte string.
    unsafe {
        if n >= 4 {
            v.prefix = src.cast::<[u8; 4]>().read();
            if n > 12 {
                v.u.ptr = p;
            } else if n >= 8 {
                let last = src.add(n - 8).cast::<u64>().read_unaligned();
                v.u.offset = (last.to_le() >> ((12 - n) * 8)).to_le();
            } else if n > 4 {
                let last = src.add(n - 4).cast::<u32>().read_unaligned();
                v.u.offset = u64::from(last.to_le() >> ((8 - n) * 8)).to_le();
            }
        } else if n != 0 {
            v.prefix[0] = *src;
            if n >= 2 {
                v.prefix[n - 2..n].copy_from_slice(&*src.add(n - 2).cast::<[u8; 2]>());
            }
        }
    }
    v
}

#[inline]
unsafe fn gather_scalar(
    d: &CSiftStarDim,
    pay: c_int,
    dim_row: *const u32,
    n: u16,
    out: *mut u64,
    valid_out: *mut u64,
    as_ptr: bool,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_pg_base::guard::opt_slice_mut(valid_out, SIFT_VEC_WORDS).fill(0);
        let pay_u = pay as usize;
        for i in 0..usize::from(n) {
            {
                let row = *dim_row.add(i);
                let ok = row != 0 && !star_pay_null(d, pay_u, row - 1);
                let val = if !ok {
                    0
                } else if as_ptr {
                    (d.arena
                        .add(star_pay_bits(d, pay_u, row - 1) as usize)
                        .cast::<c_void>()) as usize as u64
                } else {
                    star_pay_bits(d, pay_u, row - 1)
                };
                *out.add(i) = val;
                *valid_out.add(i >> 6) |= u64::from(ok) << (i & 63);
            }
        }
    }
}

/// Gathers scalar 64-bit payload column `pay` (`sift_star_gather_bits`).
///
/// # Safety
/// All pointers must be valid for `n` rows (`valid_out` has `SIFT_VEC_WORDS` u64s).
pub unsafe fn sift_star_gather_bits(
    d_ptr: *const CSiftStarDim,
    pay: c_int,
    dim_row: *const u32,
    n: u16,
    out: *mut u64,
    valid_out: *mut u64,
) {
    // SAFETY: forwards validated arguments to `gather_scalar`.
    unsafe { gather_scalar(&*d_ptr, pay, dim_row, n, out, valid_out, false) };
}

#[inline(always)]
unsafe fn gather_str_loop(
    dim_row: *const u32,
    n: usize,
    out: *mut CSiftStrView,
    valid_out: *mut u64,
    mut fetch: impl FnMut(u32) -> Option<CSiftStrView>,
) {
    // SAFETY: caller guarantees `dim_row`, `out`, and `valid_out` cover `n` rows.
    unsafe {
        let mut prev_row = 0u32;
        let mut prev_ok = false;
        let mut prev_sv = CSiftStrView::empty();
        for base in (0..n).step_by(64) {
            let mut valid = 0u64;
            let end = n.min(base + 64);
            for i in base..end {
                let row = *dim_row.add(i);
                if row != prev_row {
                    prev_row = row;
                    if let Some(sv) = if row != 0 { fetch(row - 1) } else { None } {
                        prev_ok = true;
                        prev_sv = sv;
                    } else {
                        prev_ok = false;
                        prev_sv = CSiftStrView::empty();
                    }
                }
                if prev_ok {
                    valid |= 1 << (i - base);
                }
                *out.add(i) = prev_sv;
            }
            *valid_out.add(base >> 6) = valid;
        }
    }
}

/// Gathers string payload column `pay` (`sift_star_gather_str`).
///
/// # Safety
/// All pointers must be valid for `n` rows (`valid_out` has `SIFT_VEC_WORDS` u64s).
pub unsafe fn sift_star_gather_str(
    d_ptr: *const CSiftStarDim,
    pay: c_int,
    dim_row: *const u32,
    n: u16,
    out: *mut CSiftStrView,
    valid_out: *mut u64,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let d = &*d_ptr;
        let pay = pay as usize;
        let n = usize::from(n);
        let arena = d.arena;
        if d.dense {
            let (offsets, lengths, dnull) = (d.dpay[pay].cast::<u64>(), d.dlen[pay], d.dnull[pay]);
            gather_str_loop(dim_row, n, out, valid_out, |idx| {
                if ((*dnull.add((idx >> 6) as usize) >> (idx & 63)) & 1) == 0 {
                    let i = idx as usize;
                    Some(vstr_make(
                        arena.add(*offsets.add(i) as usize),
                        *lengths.add(i),
                    ))
                } else {
                    None
                }
            });
        } else {
            let col = d.shape.nkeys as usize + pay;
            let (offsets, lengths, nulls) = (d.col[col], d.len[col], d.null[col]);
            gather_str_loop(dim_row, n, out, valid_out, |idx| {
                let i = idx as usize;
                if *nulls.add(i) == 0 {
                    Some(vstr_make(
                        arena.add(*offsets.add(i) as usize),
                        *lengths.add(i),
                    ))
                } else {
                    None
                }
            });
        }
        let used = n.div_ceil(64);
        sift_pg_base::guard::opt_slice_mut(valid_out.add(used), SIFT_VEC_WORDS - used).fill(0);
    }
}

/// Gathers pass-by-reference Datum payload column `pay` (`sift_star_gather_datum`).
///
/// # Safety
/// All pointers must be valid for `n` rows (`valid_out` has `SIFT_VEC_WORDS` u64s).
pub unsafe fn sift_star_gather_datum(
    d_ptr: *const CSiftStarDim,
    pay: c_int,
    dim_row: *const u32,
    n: u16,
    out: *mut u64,
    valid_out: *mut u64,
) {
    // SAFETY: forwards validated arguments to `gather_scalar`.
    unsafe { gather_scalar(&*d_ptr, pay, dim_row, n, out, valid_out, true) };
}
