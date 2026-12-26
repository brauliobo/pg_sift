//! Output and overflow-drain iterators for `SiftParDistinct` (`src/agg/par/distinct.h`).

use crate::core_runtime::shm_par::sift_radix_scan;
use core::ffi::{c_int, c_void};
use core::ptr;

use crate::agg::exec::par::distinct_p2::CSiftDuPair;
use crate::agg::exec::par::keytab::CSiftTabKey;

use crate::agg::exec::par::derive::CSiftStrRef;
use crate::agg::exec::par::distinct::{
    CSiftParDistinct, CSiftParDistinctRow, DistWorker, EachRowFn, EachValueFn, SIFT_KEY_HEAD,
    SIFT_PAR_DISTINCT_MM_MAX, dist_mm_offer, dist_pay_last, dist_pay_mm, keytab_at, keytab_key,
    keytab_pay, rec_bytes,
};
use crate::agg::exec::par::group::SIFT_RADIX_PARTS;

unsafe fn row_add(
    d: &CSiftParDistinct,
    row: &mut CSiftParDistinctRow,
    mm: &mut [u64; 3 * SIFT_PAR_DISTINCT_MM_MAX],
    pay: *const u64,
) {
    // SAFETY: `pay` covers `dist_pay_last(d) + 1` words.
    unsafe {
        row.rows = row.rows.wrapping_add(*pay);
        for m in 0..usize::from(d.sp.nsum) {
            row.sum[m] = row.sum[m].wrapping_add(*pay.add(1 + m));
        }
        row.distinct = row.distinct.wrapping_add(*pay.add(dist_pay_last(d)));
        for m in 0..usize::from(d.sp.nmm) {
            let s = pay.add(dist_pay_mm(d, m));
            if *s.add(1) != 0 {
                dist_mm_offer(
                    mm.as_mut_ptr().add(3 * m),
                    ((d.sp.mm_max >> m) & 1) != 0,
                    (*s as usize) as *const u8,
                    (*s.add(1) - 1) as u32,
                    ptr::null_mut(),
                );
            }
        }
    }
}

unsafe fn row_emit(
    d: &CSiftParDistinct,
    row: &mut CSiftParDistinctRow,
    mm: &[u64; 3 * SIFT_PAR_DISTINCT_MM_MAX],
    fn_cb: EachRowFn,
    arg: *mut c_void,
) {
    for m in 0..usize::from(d.sp.nmm) {
        if mm[3 * m + 1] != 0 {
            row.mm[m] = CSiftStrRef {
                p: (mm[3 * m] as usize) as *const u8,
                len: (mm[3 * m + 1] - 1) as u32,
            };
        }
    }
    // SAFETY: invokes caller emit callback.
    unsafe { fn_cb(arg, row) };
}

/// Visits every final group row (`sift_par_distinct_each`).
///
/// # Safety
/// `d_raw` and `fn_cb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_distinct_each(
    d_raw: *const c_void,
    fn_cb: EachRowFn,
    arg: *mut c_void,
) {
    // SAFETY: `d_raw` is valid.
    let d = unsafe { &*d_raw.cast::<CSiftParDistinct>() };
    if !d.grouped {
        // SAFETY: zeroed row.
        let mut row: CSiftParDistinctRow = unsafe { core::mem::zeroed() };
        let mut mm = [0u64; 3 * SIFT_PAR_DISTINCT_MM_MAX];
        for t in 0..(d.nw as usize) {
            // SAFETY: reads worker `t`'s key 0 payload and count.
            unsafe {
                let wt = &*d.w.add(t);
                row_add(
                    d,
                    &mut row,
                    &mut mm,
                    keytab_pay(&wt.keys, keytab_at(&wt.keys, 0)),
                );
                row.distinct = row.distinct.wrapping_add(wt.cnt);
            }
        }
        // SAFETY: emits final ungrouped row.
        unsafe { row_emit(d, &mut row, &mm, fn_cb, arg) };
        return;
    }
    if d.direct {
        for id in 0..d.sp.direct_n {
            // SAFETY: zeroed row.
            let mut row: CSiftParDistinctRow = unsafe { core::mem::zeroed() };
            row.key[0] = (d.sp.direct_lo as u64).wrapping_add(u64::from(id));
            let mut mm = [0u64; 3 * SIFT_PAR_DISTINCT_MM_MAX];
            for t in 0..(d.nw as usize) {
                // SAFETY: folds worker `t`'s direct entry `id`.
                unsafe {
                    let wt = &*d.w.add(t);
                    row_add(
                        d,
                        &mut row,
                        &mut mm,
                        keytab_pay(&wt.keys, keytab_at(&wt.keys, id)),
                    );
                }
            }
            if row.rows > 0 {
                // SAFETY: emits row.
                unsafe { row_emit(d, &mut row, &mm, fn_cb, arg) };
            }
        }
        return;
    }
    for t in 0..(d.nw as usize) {
        // SAFETY: walks `d.w[t].out` list.
        unsafe {
            let wt = &*d.w.add(t);
            let ew = wt.keys.ew as usize;
            let mut o = wt.out;
            while !o.is_null() {
                let on = (*o).n as usize;
                let base = (*o).ent.as_ptr();
                for i in 0..on {
                    let e = base.add(i * ew);
                    let k = keytab_key(e);
                    let mut row: CSiftParDistinctRow = core::mem::zeroed();
                    row.str_p = k.p;
                    row.len = k.len;
                    ptr::copy_nonoverlapping(k.w, row.key.as_mut_ptr(), usize::from(d.sp.kw));
                    let mut mm = [0u64; 3 * SIFT_PAR_DISTINCT_MM_MAX];
                    row_add(
                        d,
                        &mut row,
                        &mut mm,
                        e.add(SIFT_KEY_HEAD + usize::from(d.sp.kw)),
                    );
                    row_emit(d, &mut row, &mm, fn_cb, arg);
                }
                o = (*o).next;
            }
        }
    }
}

struct DistInputCtx {
    d: *const CSiftParDistinct,
    w: *const DistWorker,
    fn_val: EachValueFn,
    arg: *mut c_void,
}

unsafe fn input_key(
    d: &CSiftParDistinct,
    w: &DistWorker,
    id: u32,
    direct: &mut u64,
) -> CSiftTabKey {
    if d.direct {
        *direct = (d.sp.direct_lo as u64).wrapping_add(u64::from(id));
        CSiftTabKey {
            h: 0,
            w: ptr::from_ref(direct),
            p: ptr::null(),
            len: 0,
        }
    } else {
        // SAFETY: reads key `id` from `w.keys`.
        unsafe { keytab_key(keytab_at(&w.keys, id)) }
    }
}

unsafe extern "C" fn input_values_chunk(arg: *mut c_void, bytes: *const u8, len: u32) -> bool {
    // SAFETY: `arg` is `DistInputCtx *`.
    let ctx = unsafe { &*arg.cast::<DistInputCtx>() };
    // SAFETY: `ctx.d` and `ctx.w` are valid.
    let d = unsafe { &*ctx.d };
    // SAFETY: `ctx.w` is valid.
    let w = unsafe { &*ctx.w };
    let rb = rec_bytes(d);
    let mut at = 0usize;
    while at < (len as usize) {
        let mut pair = CSiftDuPair::default();
        // SAFETY: copies `rb` bytes into `pair`.
        unsafe {
            ptr::copy_nonoverlapping(bytes.add(at), ptr::from_mut(&mut pair).cast::<u8>(), rb);
        }
        let mut direct = 0u64;
        let id = if d.grouped { pair.gid1 - 1 } else { 0 };
        // SAFETY: fetches key for `id`.
        let key = unsafe { input_key(d, w, id, &mut direct) };
        let str_val = if d.sp.vstr {
            // SAFETY: fetches value string from `w.vals`.
            let vk = unsafe { keytab_key(keytab_at(&w.vals, pair.val as u32)) };
            CSiftStrRef {
                p: vk.p,
                len: vk.len,
            }
        } else {
            CSiftStrRef {
                p: ptr::null(),
                len: 0,
            }
        };
        // SAFETY: invokes value callback.
        unsafe {
            (ctx.fn_val)(
                ctx.arg,
                key.w,
                CSiftStrRef {
                    p: key.p,
                    len: key.len,
                },
                pair.val,
                str_val,
            );
        }
        at += rb;
    }
    true
}

/// Drains raw phase-1 inputs after overflow (`sift_par_distinct_each_input`).
///
/// # Safety
/// `d_raw`, `row_cb`, and `val_cb` must be valid.
pub unsafe extern "C" fn sift_par_distinct_each_input(
    d_raw: *const c_void,
    row_cb: EachRowFn,
    val_cb: EachValueFn,
    arg: *mut c_void,
) {
    // SAFETY: `d_raw` is valid.
    let d = unsafe { &*d_raw.cast::<CSiftParDistinct>() };
    for t in 0..(d.nw as usize) {
        // SAFETY: `d.w` covers `t`.
        let w = unsafe { &*d.w.add(t) };
        let mut input = DistInputCtx {
            d,
            w,
            fn_val: val_cb,
            arg,
        };
        for id in 0..w.keys.count {
            // SAFETY: reads payload for `id`.
            let pay = unsafe { keytab_pay(&w.keys, keytab_at(&w.keys, id)) };
            // SAFETY: checks `pay[0] == 0`.
            if unsafe { *pay } == 0 {
                continue;
            }
            let mut direct = 0u64;
            let mut mm = [0u64; 3 * SIFT_PAR_DISTINCT_MM_MAX];
            // SAFETY: fetches key for `id`.
            let k = unsafe { input_key(d, w, id, &mut direct) };
            // SAFETY: zeroed row.
            let mut r: CSiftParDistinctRow = unsafe { core::mem::zeroed() };
            r.str_p = k.p;
            r.len = k.len;
            // SAFETY: copies key words, adds payload, and emits row.
            unsafe {
                ptr::copy_nonoverlapping(k.w, r.key.as_mut_ptr(), usize::from(d.sp.kw));
                row_add(d, &mut r, &mut mm, pay);
                row_emit(d, &mut r, &mm, row_cb, arg);
            }
        }
        for p in 0..SIFT_RADIX_PARTS {
            // SAFETY: scans worker `t`'s `raw` stream for partition `p`.
            unsafe {
                sift_radix_scan(
                    ptr::from_ref(&w.raw).cast(),
                    p as u32,
                    Some(input_values_chunk),
                    ptr::from_mut(&mut input).cast(),
                );
            }
        }
    }
}

/// Bitwise-ORs `nbits` bitmaps over thread `t`'s slice of `nwords` (`sift_par_distinct_bits_or`).
///
/// # Safety
/// `bits` must cover `nbits` pointers each covering `nwords`; `out` (if non-null) covers `nwords`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_distinct_bits_or(
    bits: *const *const u64,
    nbits: c_int,
    nwords: u32,
    t: c_int,
    nthreads: c_int,
    out: *mut u64,
) -> u64 {
    let lo = (u64::from(nwords) * (t as u64) / (nthreads as u64)) as usize;
    let hi = (u64::from(nwords) * ((t + 1) as u64) / (nthreads as u64)) as usize;
    let mut set = 0u64;
    for i in lo..hi {
        let mut x = 0u64;
        for b in 0..(nbits as usize) {
            // SAFETY: `bits[b]` covers `i`.
            x |= unsafe { *(*bits.add(b)).add(i) };
        }
        if !out.is_null() {
            // SAFETY: `out` covers `i`.
            unsafe { *out.add(i) = x };
        }
        set += u64::from(x.count_ones());
    }
    set
}
