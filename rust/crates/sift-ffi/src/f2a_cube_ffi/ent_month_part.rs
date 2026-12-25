//! Live Rust replacement for `src/col/f2/cube/ent_month_part.c`.
//!
//! Entity-month hash partitioning, partition replay/drain, part collapse,
//! HLL cardinality estimation, and multi-entity granule row folding.

use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering as AtomicOrd};

use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};

use crate::c_host::{
    sift_host_buffile_create_temp, sift_host_buffile_seek, sift_host_check_interrupts,
};
use crate::f2a_cube_ffi::abi::{
    EmFrameInC, EmKeyC, EmPartFileC, EmSlotHdrC, SIFT_MEAS_ASIDE, SIFT_SCOPE_DIMS_CAP,
    SIFT_SCOPE_MEAS_CAP, SiftEntityMonthAccC, SiftScopeDictMapC, SiftScopeDimC, SiftScopeRowsFullC,
    StringInfoDataC, sift_f2a_buffile_close_slot, sift_f2a_em_add_row_map, sift_f2a_em_close_parts,
    sift_f2a_em_drop, sift_f2a_em_flush_frame, sift_f2a_em_frame_next, sift_f2a_em_get,
    sift_f2a_em_merge_slot, sift_f2a_em_rehash, sift_f2a_em_slot_add_row, sift_f2a_em_spill,
    sift_f2a_em_test_note_slot_cache_hit, sift_f2a_gran_source_caps,
    sift_f2a_gran_source_rows_direct, sift_f2a_mcxt_switch,
};
use crate::f2a_cube_ffi::dirty::{mm_any, mm_set, mm_test, mm_zero};
use crate::f2a_cube_ffi::extrema::{dim_key_checked, mm_popcount};
use crate::f2a_cube_ffi::wire::{
    WireCurC, put_mm, put_u8, put_var, si_append, wire_unzig, wire_zig,
};
use crate::f2a_cube_ffi::{palloc, pfree, regrow_in, set_err};

use sift_abi::pg::BLCKSZ;
const EM_HLL_M: usize = 2048;
const EM_CHECK_STRIDE: u64 = 256;
const EM_PART_MEM: usize = 2 * BLCKSZ;
const SIFT_ENT_MONTH_MIN_ROWS: u64 = 64;

#[inline]
const fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^ (k >> 33)
}

#[inline]
pub(crate) const fn em_hash64(k: &EmKeyC) -> u64 {
    fmix64(k.entity_id as u64)
        ^ fmix64((((k.month_id as u32) as u64) << 1) | (k.is_excl as u64))
        ^ fmix64(k.part_id)
}

#[inline]
pub(crate) fn em_key_cmp(x: &EmKeyC, y: &EmKeyC) -> Ordering {
    x.entity_id
        .cmp(&y.entity_id)
        .then_with(|| x.month_id.cmp(&y.month_id))
        .then_with(|| x.is_excl.cmp(&y.is_excl))
        .then_with(|| x.part_id.cmp(&y.part_id))
}

#[inline]
fn em_mem_used(a: &SiftEntityMonthAccC) -> usize {
    let slot_width = a.slot_size + (a.ndim_all as usize) * size_of::<SiftScopeDimC>();
    (a.cap as usize) * slot_width
        + (a.ht_cap as usize) * size_of::<u32>()
        + a.dim_bytes
        + (a.nparts as usize) * EM_PART_MEM
}

#[inline]
unsafe fn em_cache_hit(a: &SiftEntityMonthAccC, k: &EmKeyC) -> *mut c_char {
    if a.last_valid
        && a.last_idx < a.n
        && a.last_key.entity_id == k.entity_id
        && a.last_key.month_id == k.month_id
        && a.last_key.is_excl == k.is_excl
        && a.last_key.part_id == k.part_id
    {
        // SAFETY: `a.last_idx < a.n`.
        unsafe { a.slots.add((a.last_idx as usize) * a.slot_size) }
    } else {
        ptr::null_mut()
    }
}

#[inline]
const fn slot_dim_slot(h: &EmSlotHdrC) -> u32 {
    h.bitfield & ((1u32 << 30) - 1)
}

#[inline]
fn set_slot_dim_slot(h: &mut EmSlotHdrC, val: u32) {
    h.bitfield = (h.bitfield & !((1u32 << 30) - 1)) | (val & ((1u32 << 30) - 1));
}

/// C-ABI export for `sift_em_live`.
///
/// # Safety
/// `a` may be null or point to a valid `SiftEntityMonthAccC`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_em_live(a: *const SiftEntityMonthAccC) -> bool {
    if a.is_null() {
        return false;
    }
    // SAFETY: `a` is non-null.
    let ar = unsafe { &*a };
    if ar.sparse {
        return false;
    }
    if !ar.abort_flag.is_null() {
        // SAFETY: `abort_flag` points to an atomic `u32`.
        let flag = unsafe { &*ar.abort_flag.cast::<AtomicU32>() };
        if flag.load(AtomicOrd::Relaxed) != 0 {
            return false;
        }
    }
    true
}

/// FFI entrypoint for `sift_em_aborted`.
///
/// # Safety
/// `a` and `aborted_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_aborted(
    a: *mut SiftEntityMonthAccC,
    aborted_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks PG interrupts.
    crate::try_status!(unsafe { sift_host_check_interrupts(err) });
    // SAFETY: `a` is valid.
    let ar = unsafe { &*a };
    if !ar.abort_flag.is_null() {
        // SAFETY: `abort_flag` points to an atomic `u32`.
        let flag = unsafe { &*ar.abort_flag.cast::<AtomicU32>() };
        if flag.load(AtomicOrd::Relaxed) != 0 {
            // SAFETY: drops accumulator.
            crate::try_status!(unsafe { sift_f2a_em_drop(a, err) });
            // SAFETY: `aborted_out` is valid.
            unsafe { *aborted_out = true };
            return SiftStatus::Ok;
        }
    }
    // SAFETY: `aborted_out` is valid.
    unsafe { *aborted_out = false };
    SiftStatus::Ok
}

/// C-ABI export for `sift_em_close_parts`.
///
/// # Safety
/// `a` and `close_file` must be valid.
pub unsafe extern "C" fn sift_em_close_parts(
    a: *mut SiftEntityMonthAccC,
    close_file: *const c_void,
) {
    // SAFETY: delegates BufFile closes to thin C trampoline.
    unsafe { sift_f2a_em_close_parts(a, close_file) };
}

/// FFI entrypoint for `sift_em_part_open`.
///
/// # Safety
/// `a` and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_part_open(
    a: *mut SiftEntityMonthAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` and `ok_out` are valid.
    let ar = unsafe { &mut *a };
    if ar.parted {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    if ar.nparts == 0 || ar.part_used + ar.part_bits > 32 {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: switches into `ar.mcxt`.
    let old = unsafe { sift_f2a_mcxt_switch(ar.mcxt) };
    // SAFETY: zeroes `ar.parts`.
    unsafe { ptr::write_bytes(ar.parts.as_mut_ptr(), 0, ar.parts.len()) };
    ar.parted = true;
    let mut status = SiftStatus::Ok;
    for p in 0..(ar.nparts as usize) {
        let mut f = ptr::null_mut();
        // SAFETY: creates temp BufFile.
        status = unsafe { sift_host_buffile_create_temp(false, &mut f, err) };
        if !status.is_ok() {
            break;
        }
        // SAFETY: allocates StringInfo buffer in `ar.mcxt`.
        let data = unsafe { palloc(1024, false) }.cast::<c_char>();
        if !data.is_null() {
            // SAFETY: NUL-terminates empty StringInfo.
            unsafe { *data = 0 };
        }
        ar.parts[p] = EmPartFileC {
            f: f.cast::<c_void>(),
            n: 0,
            frame: StringInfoDataC {
                data,
                len: 0,
                maxlen: 1024,
                cursor: 0,
            },
            used: ar.part_used + ar.part_bits,
            pad: 0,
        };
    }
    // SAFETY: restores caller context.
    unsafe { sift_f2a_mcxt_switch(old) };
    crate::try_status!(status);
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}

unsafe fn em_part_row(
    a: &mut SiftEntityMonthAccC,
    k: &EmKeyC,
    r: &crate::f2a_cube_ffi::abi::SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut valid = mm_zero();
    let mut skip = mm_zero();
    let mut dims = 0u8;
    let mut flags = k.is_excl & 1;
    let mut ts = 0i64;
    let mut values = [0i64; (SIFT_SCOPE_MEAS_CAP as usize) + SIFT_SCOPE_DIMS_CAP + 1];
    let mut n = 0usize;

    let h64 = em_hash64(k);
    let pidx = ((h64 >> (64 - a.parts[0].used)) as u32 & (a.nparts - 1)) as usize;
    let ri = row as usize;

    if k.part_id != 0 {
        flags |= 4;
        values[n] = k.part_id as i64;
        n += 1;
    }
    let has_t = !r.time.is_null()
        && (r.time_null.is_null() || {
            // SAFETY: `ri < r.n`.
            unsafe { *r.time_null.add(ri) == 0 }
        });
    if has_t {
        flags |= 2;
        // SAFETY: `ri < r.n`.
        ts = unsafe { *r.time.add(ri) };
    }
    for m in 0..u32::from(a.shape.nmeas) {
        let mi = m as usize;
        let state = if r.meas_null[mi].is_null() {
            0
        } else {
            // SAFETY: `ri < r.n`.
            unsafe { *r.meas_null[mi].add(ri) }
        };
        if r.meas[mi].is_null() || state == SIFT_MEAS_ASIDE {
            mm_set(&mut skip, m);
        } else if state == 0 {
            mm_set(&mut valid, m);
            // SAFETY: `ri < r.n`.
            values[n] = unsafe { *r.meas[mi].add(ri) };
            n += 1;
        }
    }
    for d in 0..u32::from(a.shape.ndims) {
        let di = d as usize;
        if !r.dim[di].is_null() {
            dims |= 1u8 << d;
            // SAFETY: `ri < r.n`.
            let raw_v = unsafe { *r.dim[di].add(ri) };
            let dk = match dim_key_checked(map, d, raw_v, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
            values[n] = dk;
            n += 1;
        }
    }
    if mm_any(skip) {
        flags |= 8;
    }
    if dims != 0 {
        flags |= 16;
    }

    let pf = &mut a.parts[pidx];
    let est_len = 72usize + n * 8;
    if (pf.frame.len as usize) + est_len >= BLCKSZ {
        // SAFETY: flushes full frame to partition BufFile.
        crate::try_status!(unsafe { sift_f2a_em_flush_frame(pf.f, &mut pf.frame, err) });
    }

    let mut enc = Vec::with_capacity(est_len);
    put_u8(&mut enc, flags);
    put_var(&mut enc, wire_zig(k.entity_id));
    put_var(&mut enc, wire_zig(i64::from(k.month_id)));
    put_mm(&mut enc, valid, u32::from(a.shape.nmeas));
    if mm_any(skip) {
        put_mm(&mut enc, skip, u32::from(a.shape.nmeas));
    }
    if dims != 0 {
        put_u8(&mut enc, dims);
    }
    if (flags & 2) != 0 {
        enc.extend_from_slice(&ts.to_ne_bytes());
    }
    for &v in &values[..n] {
        enc.extend_from_slice(&v.to_ne_bytes());
    }
    // SAFETY: appends encoded row to partition frame.
    crate::try_status!(unsafe {
        si_append(ptr::from_mut(&mut pf.frame).cast::<c_void>(), &enc, err)
    });
    pf.n += 1;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_em_add_row_key`.
///
/// # Safety
/// `a`, `k`, and `r` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_add_row_key(
    a: *mut SiftEntityMonthAccC,
    k: *const EmKeyC,
    r: *const crate::f2a_cube_ffi::abi::SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a`, `k`, `r` are valid.
    let (ar, rr) = unsafe { (&mut *a, &*r) };
    let used = em_mem_used(ar);
    // SAFETY: copies key.
    let mut key = unsafe { *k };
    if ar.drop_part_id {
        key.part_id = 0;
    }
    if used <= ar.budget {
        // SAFETY: checks 1-entry slot cache.
        let slot = unsafe { em_cache_hit(ar, &key) };
        if !slot.is_null() {
            // SAFETY: bumps test counter and adds row to slot.
            unsafe {
                sift_f2a_em_test_note_slot_cache_hit();
                return sift_f2a_em_slot_add_row(a, slot, r, row, map, err);
            }
        }
    }
    if ar.n > 0 && used > ar.budget {
        let must_spill = if used > ar.budget + ar.budget / 4 {
            true
        } else {
            let mut opened = false;
            // SAFETY: tries opening hash partitions.
            crate::try_status!(unsafe { sift_rs_f2a_em_part_open(a, &mut opened, err) });
            !opened
        };
        if must_spill {
            // SAFETY: spills slots to run file.
            crate::try_status!(unsafe { sift_f2a_em_spill(a, err) });
        }
    }
    if ar.drop_part_id {
        key.part_id = 0;
    }
    let mut slot: *mut c_char = ptr::null_mut();
    // SAFETY: looks up or inserts slot.
    crate::try_status!(unsafe { sift_f2a_em_get(a, key, true, &mut slot, err) });
    if !slot.is_null() {
        // SAFETY: folds row into slot.
        return unsafe { sift_f2a_em_slot_add_row(a, slot, r, row, map, err) };
    }
    if ar.parted {
        if ar.drop_part_id {
            key.part_id = 0;
        }
        // SAFETY: writes row to hash partition file.
        return unsafe { em_part_row(ar, &key, rr, row, map, err) };
    }
    SiftStatus::Ok
}

/// C-ABI export for `sift_em_hll_estimate`.
///
/// # Safety
/// `hll` must point to `EM_HLL_M` (2048) bytes.
pub unsafe extern "C" fn sift_em_hll_estimate(hll: *const u8) -> f64 {
    let m = EM_HLL_M as f64;
    let alpha = 0.7213 / (1.0 + 1.079 / m);
    let mut inv = 0.0f64;
    let mut zeros = 0u32;
    // SAFETY: `hll` spans `EM_HLL_M` bytes.
    let s = unsafe { core::slice::from_raw_parts(hll, EM_HLL_M) };
    for &b in s {
        inv += 2.0f64.powi(-(i32::from(b)));
        if b == 0 {
            zeros += 1;
        }
    }
    let est = alpha * m * m / inv;
    if est <= 2.5 * m && zeros > 0 {
        m * (m / f64::from(zeros)).ln()
    } else {
        est
    }
}

/// FFI entrypoint for `sift_em_collapse_parts`.
///
/// # Safety
/// `a` and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_collapse_parts(
    a: *mut SiftEntityMonthAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` and `ok_out` are valid.
    let ar = unsafe {
        *ok_out = false;
        &mut *a
    };
    if ar.drop_part_id || ar.nparts_seen < 2 || ar.max_entries == u32::MAX {
        return SiftStatus::Ok;
    }
    // SAFETY: estimates global HLL cardinality.
    let est = unsafe { sift_em_hll_estimate(ar.global_hll.as_ptr()) };
    if est > f64::from(ar.max_entries) + f64::from(ar.max_entries / 4) {
        return SiftStatus::Ok;
    }
    ar.drop_part_id = true;
    ar.cur_part_id = 0;
    ar.hll = ar.global_hll;
    ar.last_valid = false;

    if ar.n > 0 {
        let n = ar.n as usize;
        let ssz = ar.slot_size;
        for i in 0..n {
            // SAFETY: zeroes `part_id` in slot `i`.
            unsafe { (*ar.slots.add(i * ssz).cast::<EmSlotHdrC>()).k.part_id = 0 };
        }
        // SAFETY: sorts `ar.slots` by `EmKey`.
        unsafe { crate::f2a_cube_ffi::ent_month::spill::sort_slots_by_key(ar) };

        let mut out = 0usize;
        for i in 0..n {
            // SAFETY: `i < n`.
            let cur = unsafe { ar.slots.add(i * ssz) };
            let same = out > 0 && {
                // SAFETY: `out - 1 < n`.
                let prev = unsafe { &(*ar.slots.add((out - 1) * ssz).cast::<EmSlotHdrC>()).k };
                // SAFETY: `cur` is valid.
                let curk = unsafe { &(*cur.cast::<EmSlotHdrC>()).k };
                em_key_cmp(prev, curk) == Ordering::Equal
            };
            if same {
                // SAFETY: merges duplicate slot into `out - 1`.
                crate::try_status!(unsafe {
                    sift_f2a_em_merge_slot(a, ar.slots.add((out - 1) * ssz), cur, err)
                });
            } else {
                if out != i {
                    // SAFETY: `out < i`, non-overlapping slots.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            cur.cast::<u8>(),
                            ar.slots.add(out * ssz).cast::<u8>(),
                            ssz,
                        );
                    }
                }
                out += 1;
            }
        }

        if !ar.slot_dims.is_null() {
            let ndim = ar.ndim_all as usize;
            let mut owner = vec![0u32; ar.cap as usize];
            for j in 0..out {
                // SAFETY: `j < out`.
                let ds = slot_dim_slot(unsafe { &*ar.slots.add(j * ssz).cast::<EmSlotHdrC>() });
                owner[ds as usize] = (j + 1) as u32;
            }
            let zero_dim = SiftScopeDimC {
                ngroups: 0,
                cap: 0,
                overflow: false,
                nk: 0,
                unsorted: false,
                ht: ptr::null_mut(),
                ht_cap: 0,
                groups: ptr::null_mut(),
            };
            for j in 0..out {
                // SAFETY: `j < out`.
                let hj = unsafe { &mut *ar.slots.add(j * ssz).cast::<EmSlotHdrC>() };
                let src = slot_dim_slot(hj) as usize;
                if src == j {
                    continue;
                }
                if owner[j] != 0 {
                    let k = (owner[j] - 1) as usize;
                    // SAFETY: `k < out`.
                    let hk = unsafe { &mut *ar.slots.add(k * ssz).cast::<EmSlotHdrC>() };
                    for d in 0..ndim {
                        // SAFETY: swaps dim slots `j` and `src`.
                        unsafe {
                            let pj = ar.slot_dims.add(j * ndim + d);
                            let ps = ar.slot_dims.add(src * ndim + d);
                            ptr::swap(pj, ps);
                        }
                    }
                    set_slot_dim_slot(hk, src as u32);
                    owner[src] = (k + 1) as u32;
                } else {
                    for d in 0..ndim {
                        // SAFETY: moves dim slot `src` to `j` and zeroes `src`.
                        unsafe {
                            *ar.slot_dims.add(j * ndim + d) = *ar.slot_dims.add(src * ndim + d);
                            *ar.slot_dims.add(src * ndim + d) = zero_dim;
                        }
                    }
                    owner[src] = 0;
                }
                set_slot_dim_slot(hj, j as u32);
                owner[j] = (j + 1) as u32;
            }
        }
        ar.n = out as u32;
        // SAFETY: rehashes slot table.
        crate::try_status!(unsafe { sift_f2a_em_rehash(a, ar.ht_cap, err) });
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}

unsafe fn em_replay_row(
    a: *mut SiftEntityMonthAccC,
    in_f: &mut EmFrameInC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` is valid.
    let ar = unsafe { &*a };
    let mut c = WireCurC::from_raw(
        in_f.buf.wrapping_add(in_f.pos as usize),
        (in_f.len - in_f.pos) as usize,
    );
    let flags = c.get_u8();
    let entity_id = wire_unzig(c.get_var());
    let month_id = wire_unzig(c.get_var()) as i32;
    let valid = c.get_mm(u32::from(ar.shape.nmeas));
    let skip = if (flags & 8) != 0 {
        c.get_mm(u32::from(ar.shape.nmeas))
    } else {
        mm_zero()
    };
    let dims = if (flags & 16) != 0 { c.get_u8() } else { 0 };
    let mut ts = 0i64;
    if (flags & 2) != 0 {
        let mut tbuf = [0u8; 8];
        c.get_bytes(&mut tbuf);
        ts = i64::from_ne_bytes(tbuf);
    }
    if c.bad {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "entity_month: truncated partition header",
        );
    }
    let nvals = (if (flags & 4) != 0 { 1usize } else { 0usize })
        + (mm_popcount(valid) as usize)
        + (dims.count_ones() as usize);
    let mut values = [0i64; (SIFT_SCOPE_MEAS_CAP as usize) + SIFT_SCOPE_DIMS_CAP + 1];
    if nvals > 0 {
        // SAFETY: `values` is valid for `nvals * 8` bytes.
        let dst =
            unsafe { core::slice::from_raw_parts_mut(values.as_mut_ptr().cast::<u8>(), nvals * 8) };
        c.get_bytes(dst);
    }
    if c.bad {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "entity_month: truncated partition row",
        );
    }
    in_f.pos = ((c.p as usize) - (in_f.buf as usize)) as u32;

    let mut n = 0usize;
    let part_id = if (flags & 4) != 0 {
        let v = values[n] as u64;
        n += 1;
        v
    } else {
        0
    };
    let k = EmKeyC {
        entity_id,
        part_id,
        month_id,
        is_excl: flags & 1,
        pad: [0; 3],
    };

    let zero = 0i64;
    let is_null = 1u8;
    let mut rows = MaybeUninit::<SiftScopeRowsFullC>::zeroed();
    // SAFETY: initializes `rows` with single replayed row.
    let rb = unsafe {
        let p = rows.assume_init_mut();
        p.n = 1;
        p.time = if (flags & 2) != 0 { &ts } else { ptr::null() };
        for m in 0..u32::from(ar.shape.nmeas) {
            let mi = m as usize;
            if mm_test(valid, m) {
                p.meas[mi] = &values[n];
                n += 1;
            } else if !mm_test(skip, m) {
                p.meas[mi] = &zero;
                p.meas_null[mi] = &is_null;
            }
        }
        for d in 0..u32::from(ar.shape.ndims) {
            if ((dims >> d) & 1) != 0 {
                p.dim[d as usize] = &values[n];
                n += 1;
            }
        }
        p.as_rows()
    };
    // SAFETY: adds replayed row to accumulator.
    unsafe { sift_rs_f2a_em_add_row_key(a, &k, rb, 0, ptr::null(), err) }
}

/// FFI entrypoint for `sift_em_drain_parts`.
///
/// # Safety
/// `a` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_drain_parts(
    a: *mut SiftEntityMonthAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` is valid.
    let ar = unsafe { &mut *a };
    let mut in_f = EmFrameInC {
        buf: ptr::null_mut(),
        pos: 0,
        len: 0,
        cap: 0,
    };
    let mut status = SiftStatus::Ok;

    while !ar.sparse {
        if ar.parted {
            if ar.npend + ar.nparts > ar.pend_cap {
                let cap = (ar.pend_cap * 2).max(ar.npend + ar.nparts);
                // SAFETY: grows `ar.pend` in `ar.mcxt`.
                ar.pend = unsafe {
                    regrow_in(
                        ar.mcxt,
                        ar.pend.cast::<c_void>(),
                        (cap as usize) * size_of::<EmPartFileC>(),
                    )
                }
                .cast::<EmPartFileC>();
                ar.pend_cap = cap;
            }
            for p in 0..(ar.nparts as usize) {
                // SAFETY: flushes final frame of partition `p`.
                status =
                    unsafe { sift_f2a_em_flush_frame(ar.parts[p].f, &mut ar.parts[p].frame, err) };
                if !status.is_ok() {
                    break;
                }
            }
            if !status.is_ok() {
                break;
            }
            for p in 0..(ar.nparts as usize) {
                // SAFETY: frees frame buffer and pushes partition onto pending stack.
                unsafe {
                    pfree(ar.parts[p].frame.data.cast::<c_void>());
                    *ar.pend.add(ar.npend as usize) = ar.parts[p];
                }
                ar.npend += 1;
            }
            ar.parted = false;
        }
        if ar.npend == 0 {
            break;
        }
        // SAFETY: peeks top pending partition.
        let (pf_f, pf_n, pf_used) = unsafe {
            let pf = &*ar.pend.add((ar.npend - 1) as usize);
            (pf.f, pf.n, pf.used)
        };
        if pf_n > u64::from(ar.cap - ar.n) {
            // SAFETY: spills slots to run file.
            status = unsafe { sift_f2a_em_spill(a, err) };
            if !status.is_ok() {
                break;
            }
        }
        if ar.sparse {
            break;
        }
        ar.part_used = pf_used;
        // SAFETY: rewinds partition BufFile to 0.
        status = unsafe { sift_host_buffile_seek(pf_f.cast::<HostBufFile>(), 0, 0, 0, err) };
        if !status.is_ok() {
            status = set_err(err, SiftStatus::ErrInvariant, "entity_month: rewind failed");
            break;
        }
        for i in 0..pf_n {
            if ar.sparse {
                break;
            }
            if (i & (EM_CHECK_STRIDE - 1)) == 0 {
                let mut ab = false;
                // SAFETY: checks abort flag and interrupts.
                status = unsafe { sift_rs_f2a_em_aborted(a, &mut ab, err) };
                if !status.is_ok() || ab {
                    break;
                }
            }
            if in_f.pos >= in_f.len {
                // SAFETY: reads next frame from partition BufFile.
                status = unsafe { sift_f2a_em_frame_next(pf_f, &mut in_f, err) };
                if !status.is_ok() {
                    break;
                }
            }
            // SAFETY: replays one row.
            status = unsafe { em_replay_row(a, &mut in_f, err) };
            if !status.is_ok() {
                break;
            }
        }
        if !status.is_ok() || ar.sparse {
            break;
        }
        ar.npend -= 1;
        // SAFETY: closes drained partition BufFile.
        unsafe { sift_f2a_buffile_close_slot(&mut (*ar.pend.add(ar.npend as usize)).f) };
        in_f.pos = 0;
        in_f.len = 0;
    }

    // SAFETY: frees frame buffer if allocated.
    unsafe { pfree(in_f.buf.cast::<c_void>()) };
    status
}

/// C-ABI export for `sift_em_part_local_sparse`.
///
/// # Safety
/// `a` must be valid.
pub unsafe extern "C" fn sift_em_part_local_sparse(a: *const SiftEntityMonthAccC) -> bool {
    // SAFETY: `a` is valid.
    let ar = unsafe { &*a };
    if ar.max_entries == u32::MAX || ar.nparts_seen < 2 || ar.cur_part_id == 0 {
        return false;
    }
    let mut rows = 0u64;
    let mut ents = 0u64;
    for i in 0..(ar.n as usize) {
        // SAFETY: `i < ar.n`.
        let h = unsafe { &*ar.slots.add(i * ar.slot_size).cast::<EmSlotHdrC>() };
        if h.k.part_id != ar.cur_part_id {
            rows += h.row_count;
            ents += 1;
        }
    }
    ents >= 16 && rows < ents * (SIFT_ENT_MONTH_MIN_ROWS / 2)
}

/// FFI entrypoint for `sift_em_fold_rows`.
///
/// # Safety
/// `a`, `src`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_em_fold_rows(
    a: *mut SiftEntityMonthAccC,
    src: *const c_void,
    gidx: u32,
    want_filter: bool,
    dual: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = false };
    // SAFETY: checks liveness.
    if !unsafe { sift_em_live(a) } {
        return SiftStatus::Ok;
    }
    let mut has_rows = false;
    let mut has_cube = false;
    // SAFETY: checks `src->rows`.
    unsafe { sift_f2a_gran_source_caps(src, &mut has_rows, &mut has_cube) };
    if !has_rows {
        // SAFETY: drops accumulator when source cannot supply rows.
        return unsafe { sift_f2a_em_drop(a, err) };
    }
    let mut rows = MaybeUninit::<SiftScopeRowsFullC>::zeroed();
    // SAFETY: initializes `rows`.
    let rows = unsafe {
        (*rows.as_mut_ptr()).want_filter = want_filter;
        rows.assume_init_mut()
    };
    let mut map: *const SiftScopeDictMapC = ptr::null();
    // SAFETY: calls `src->rows` in current context.
    crate::try_status!(unsafe { sift_f2a_gran_source_rows_direct(src, gidx, rows, &mut map, err) });
    let rb = rows.as_rows();
    for r in 0..rb.n {
        // SAFETY: checks liveness.
        if !unsafe { sift_em_live(a) } {
            break;
        }
        let ri = r as usize;
        let excl = !rb.excluded.is_null() && {
            // SAFETY: `ri < rb.n`.
            unsafe { *rb.excluded.add(ri) != 0 }
        };
        if !rb.member_null.is_null() {
            // SAFETY: `ri < rb.n`.
            if unsafe { *rb.member_null.add(ri) != 0 } {
                continue;
            }
        }
        if excl && !dual {
            continue;
        }
        // SAFETY: `ri < rb.n`.
        let mem = unsafe { *rb.member.add(ri) };
        // SAFETY: folds row into entity-month accumulator.
        crate::try_status!(unsafe {
            sift_f2a_em_add_row_map(a, mem, rb, r, map, u8::from(excl), err)
        });
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}
