//! Partition-dictionary fast path for single-text-key `SiftParGroup`.
//!
//! When granules of a single-text-key grouped aggregation use partition
//! dictionaries (`dict.part && dict.n <= 65_536`), each worker accumulates
//! directly into up to `DICT_SLOTS` `u32`-indexed arrays in its state arena —
//! eliminating per-row string expansion, CRC32C hashing, radix partitioning,
//! and Phase 2 hash-table probing. If any worker encounters more than
//! `DICT_SLOTS` distinct dictionaries or runs out of arena space, active
//! dictionary accumulators spill seamlessly into `w.pa` for standard Phase 2.

use core::cell::Cell;
use core::ffi::c_int;
use core::ptr;
use core::slice;
use core::sync::atomic::Ordering;

use sift_abi::agg::SIFT_STR_NULL;
use sift_agg_exec::par::threads_pack::fsum_of_double;

use crate::agg::exec::par::group_key::{
    CSiftParGroupRow, CSiftParGroupSpec, CSiftStrRef, fsum_combine_words, pgk_put,
};
use crate::agg::exec::par::tseries::CSiftErr;

use crate::agg::exec::par::group::{CSiftParGroup, GroupWorker, SIFT_RADIX_PARTS, fail_mem};

pub(crate) const DICT_FAST_MAX_N: u32 = 65_536;
pub(crate) const DICT_SLOTS: usize = 4;

/// Zero-copy granule batch metadata passed synchronously from `sift_rs_par_grp_fill`
/// to `group_phase1` on the same worker thread.
#[derive(Copy, Clone, Debug)]
pub(crate) struct DictBatchHint {
    pub(crate) dict_n: u32,
    pub(crate) dict_off: *const u32,
    pub(crate) dict_bytes: *const u8,
    pub(crate) n: u32,
    pub(crate) active: *const u64,
    pub(crate) dcode: *const u32,
    pub(crate) key_isnull: *const u8,
    pub(crate) fvals: *const f64,
    pub(crate) f_isnull: *const u8,
    pub(crate) has_fsum: bool,
}

/// One arena-allocated partition-dictionary accumulator (POD, zero `Drop`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct DictAcc {
    pub(crate) dict_n: u32,
    pub(crate) has_fsum: bool,
    pub(crate) active: bool,
    pub(crate) dict_off: *const u32,
    pub(crate) dict_bytes: *const u8,
    pub(crate) cnt: *mut u64,
    pub(crate) fcnt: *mut u64,
    pub(crate) fsum: *mut f64,
    pub(crate) fexact: *mut [u64; 4],
}

/// Per-worker table of up to `DICT_SLOTS` active partition dictionaries (POD, zero `Drop`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct DictWorker {
    pub(crate) n_active: u8,
    pub(crate) mixed: bool,
    pub(crate) slots: [DictAcc; DICT_SLOTS],
}

thread_local! {
    static DICT_HINT: Cell<Option<DictBatchHint>> = const { Cell::new(None) };
}

#[inline]
pub(crate) fn set_dict_batch_hint(hint: DictBatchHint) {
    DICT_HINT.with(|c| c.set(Some(hint)));
}

#[inline]
pub(crate) fn take_dict_batch_hint() -> Option<DictBatchHint> {
    DICT_HINT.with(|c| c.replace(None))
}

#[inline]
fn fsum_words_of(sum: f64, count: u64) -> [u64; 4] {
    if count == 0 {
        return [0; 4];
    }
    let (n, v0, v1, aux) = fsum_of_double(sum, count as i64);
    [n as u64, v0, v1 as u64, aux as u64]
}

unsafe fn promote_fexact(w: &mut GroupWorker, slot_idx: usize, slots: usize) -> bool {
    if !w.dict.slots[slot_idx].fexact.is_null() {
        return true;
    }
    // SAFETY: `w.raw.arena` is valid for worker `w`.
    let a = unsafe { &mut *w.raw.arena };
    let ptr = a.alloc(slots * 32, 8, true).cast::<[u64; 4]>();
    if ptr.is_null() {
        return false;
    }
    let acc = &mut w.dict.slots[slot_idx];
    for i in 0..slots {
        // SAFETY: `i < slots`.
        let c = unsafe { *acc.fcnt.add(i) };
        if c != 0 {
            // SAFETY: `i < slots`.
            let s = unsafe { *acc.fsum.add(i) };
            // SAFETY: `i < slots`.
            unsafe { *ptr.add(i) = fsum_words_of(s, c) };
        }
    }
    acc.fexact = ptr;
    true
}

unsafe fn row_for_code(
    dict_n: usize,
    dict_off: *const u32,
    dict_bytes: *const u8,
    code: usize,
    count: u64,
    has_fsum: bool,
    fwords: [u64; 4],
) -> CSiftParGroupRow {
    // SAFETY: zeroed `CSiftParGroupRow` is valid.
    let mut r: CSiftParGroupRow = unsafe { core::mem::zeroed() };
    r.count = count;
    if code == dict_n {
        r.str_vals[0] = CSiftStrRef {
            p: ptr::null(),
            len: SIFT_STR_NULL,
        };
    } else {
        // SAFETY: `code < dict_n`, `dict_off` has `dict_n + 1` entries.
        let (s0, s1) = unsafe { (*dict_off.add(code), *dict_off.add(code + 1)) };
        r.str_vals[0] = CSiftStrRef {
            // SAFETY: `s0 <= s1` within `dict_bytes`.
            p: unsafe { dict_bytes.add(s0 as usize) },
            len: s1 - s0,
        };
    }
    if has_fsum {
        r.sum[0] = fwords[0];
        r.sum[1] = fwords[1];
        r.sum[2] = fwords[2];
        r.sum[3] = fwords[3];
    }
    r
}

#[inline]
unsafe fn dict_acc_fwords(acc: &DictAcc, code: usize) -> [u64; 4] {
    if !acc.has_fsum {
        [0; 4]
    } else if !acc.fexact.is_null() {
        // SAFETY: `code < acc.dict_n + 1`.
        unsafe { *acc.fexact.add(code) }
    } else {
        // SAFETY: `code < acc.dict_n + 1`.
        unsafe { fsum_words_of(*acc.fsum.add(code), *acc.fcnt.add(code)) }
    }
}

#[inline]
unsafe fn for_each_acc_row(acc: &DictAcc, mut f: impl FnMut(&CSiftParGroupRow) -> bool) -> bool {
    let dn = acc.dict_n as usize;
    let slots = dn + 1;
    let has_fsum = acc.has_fsum;
    for code in 0..slots {
        // SAFETY: `code < slots`.
        let cnt = unsafe { *acc.cnt.add(code) };
        if cnt == 0 {
            continue;
        }
        // SAFETY: `code < slots`.
        let fwords = unsafe { dict_acc_fwords(acc, code) };
        // SAFETY: builds row for `code` using pinned partition dictionary.
        let r = unsafe {
            row_for_code(
                dn,
                acc.dict_off,
                acc.dict_bytes,
                code,
                cnt,
                has_fsum,
                fwords,
            )
        };
        if !f(&r) {
            return false;
        }
    }
    true
}

#[inline]
unsafe fn collect_matching_accs(
    g: &CSiftParGroup,
    u: &UniqueDict,
    accs: &mut [*const DictAcc; 256],
) -> (usize, bool) {
    let nw = g.nw as usize;
    let mut nact_w = 0usize;
    let mut any_exact = false;
    for t in 0..nw {
        // SAFETY: `g.w` covers `t`.
        let wt = unsafe { &*g.w.add(t) };
        for si in 0..usize::from(wt.dict.n_active) {
            let acc = &wt.dict.slots[si];
            if acc.active
                && acc.dict_off == u.dict_off
                && acc.dict_bytes == u.dict_bytes
                && acc.dict_n == u.dict_n
                && nact_w < accs.len()
            {
                accs[nact_w] = acc;
                any_exact |= !acc.fexact.is_null();
                nact_w += 1;
                break;
            }
        }
    }
    (nact_w, any_exact)
}

#[inline]
unsafe fn row_dict_idx(dh: &DictBatchHint, has_knull: bool, r: usize, dn: usize) -> usize {
    // SAFETY: `r < dh.n`.
    if has_knull && unsafe { *dh.key_isnull.add(r) } != 0 {
        dn
    } else {
        // SAFETY: `r < dh.n`; code < dn.
        (unsafe { *dh.dcode.add(r) } as usize).min(dn)
    }
}

/// Spills all active dictionary accumulators on worker `w` into `w.pa`.
pub(crate) unsafe fn spill_worker_dict(
    sp: &CSiftParGroupSpec,
    w: &mut GroupWorker,
    err: *mut CSiftErr,
) -> bool {
    let n_act = usize::from(w.dict.n_active);
    for si in 0..n_act {
        let acc = w.dict.slots[si];
        if !acc.active {
            continue;
        }
        // SAFETY: iterates occupied slots of `acc` and writes records into `w.pa`.
        let ok = unsafe {
            for_each_acc_row(&acc, |r| {
                pgk_put(&w.local, sp, ptr::from_mut(&mut w.pa).cast(), true, r)
            })
        };
        if !ok {
            return fail_mem(
                err,
                c"parallel aggregation: the arena of a thread has no room for a batch",
            );
        }
        w.dict.slots[si].active = false;
    }
    w.dict.n_active = 0;
    w.dict.mixed = true;
    w.radix = true;
    true
}

/// Folds one dictionary-coded batch directly into worker `t`'s `dict` slots,
/// or spills to `w.raw`/`w.pa` if more than `DICT_SLOTS` dictionaries appear or arena is full.
pub(crate) unsafe fn fold_dict_batch(
    g: &mut CSiftParGroup,
    t: usize,
    dh: &DictBatchHint,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: `g.w` covers `t`.
    let w = unsafe { &mut *g.w.add(t) };
    let dn = dh.dict_n as usize;
    let slots = dn + 1;

    let mut found_slot: Option<usize> = None;
    if !w.dict.mixed {
        let n_act = usize::from(w.dict.n_active);
        for si in 0..n_act {
            let acc = &w.dict.slots[si];
            if acc.active
                && acc.dict_off == dh.dict_off
                && acc.dict_bytes == dh.dict_bytes
                && acc.dict_n == dh.dict_n
            {
                found_slot = Some(si);
                break;
            }
        }
        if found_slot.is_none() && n_act < DICT_SLOTS {
            // SAFETY: `w.raw.arena` is valid.
            let a = unsafe { &mut *w.raw.arena };
            let need = slots * (if dh.has_fsum { 24 } else { 8 });
            let free = a.cap.saturating_sub(a.used);
            if need <= free / 3 {
                let cnt = a.alloc(slots * 8, 8, true).cast::<u64>();
                let fcnt = if dh.has_fsum && !cnt.is_null() {
                    a.alloc(slots * 8, 8, true).cast::<u64>()
                } else {
                    ptr::null_mut()
                };
                let fsum = if dh.has_fsum && !fcnt.is_null() {
                    a.alloc(slots * 8, 8, true).cast::<f64>()
                } else {
                    ptr::null_mut()
                };
                if !cnt.is_null() && (!dh.has_fsum || (!fcnt.is_null() && !fsum.is_null())) {
                    w.dict.slots[n_act] = DictAcc {
                        dict_n: dh.dict_n,
                        has_fsum: dh.has_fsum,
                        active: true,
                        dict_off: dh.dict_off,
                        dict_bytes: dh.dict_bytes,
                        cnt,
                        fcnt,
                        fsum,
                        fexact: ptr::null_mut(),
                    };
                    w.dict.n_active = (n_act + 1) as u8;
                    found_slot = Some(n_act);
                }
            }
        }
    }

    if let Some(si) = found_slot {
        let nw = (dh.n as usize).div_ceil(64);
        // SAFETY: `dh.active` covers `nw` u64s.
        let active = unsafe { slice::from_raw_parts(dh.active, nw) };
        let is_avg = (g.sp.avg_sums & 1) != 0;
        let has_knull = !dh.key_isnull.is_null();
        let has_fnull = !dh.f_isnull.is_null();
        let cnt_p = w.dict.slots[si].cnt;
        let fcnt_p = w.dict.slots[si].fcnt;
        let fsum_p = w.dict.slots[si].fsum;

        if !dh.has_fsum {
            for (wi, &word) in active.iter().enumerate() {
                let mut bits = word;
                let base = wi * 64;
                while bits != 0 {
                    let r = base + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    // SAFETY: `r < dh.n`; `idx < slots`.
                    let idx = unsafe { row_dict_idx(dh, has_knull, r, dn) };
                    // SAFETY: `idx < slots`.
                    unsafe { *cnt_p.add(idx) += 1 };
                }
            }
            return true;
        }

        // Dense fast path: all rows active and no nulls on either column.
        let n_rows = dh.n as usize;
        let all_active = if n_rows == 0 {
            false
        } else {
            let full = n_rows / 64;
            let rem = n_rows & 63;
            let tail_ok = rem == 0 || active[full] == ((1u64 << rem) - 1);
            tail_ok && active[..full].iter().all(|&w| w == u64::MAX)
        };
        if all_active && w.dict.slots[si].fexact.is_null() {
            // SAFETY: `dcode` and `fvals` cover `n_rows` elements; `isnull` checked before fast loop.
            let no_knull = !has_knull
                || unsafe { slice::from_raw_parts(dh.key_isnull, n_rows) }
                    .iter()
                    .all(|&b| b == 0);
            let no_fnull = !has_fnull
                // SAFETY: caller guarantees valid C-ABI pointers and bounds.
                || unsafe { slice::from_raw_parts(dh.f_isnull, n_rows) }
                    .iter()
                    .all(|&b| b == 0);
            if no_knull && no_fnull {
                // SAFETY: `dcode` and `fvals` cover `n_rows` elements.
                let (dcodes, fvals) = unsafe {
                    (
                        slice::from_raw_parts(dh.dcode, n_rows),
                        slice::from_raw_parts(dh.fvals, n_rows),
                    )
                };
                let mut fallback_r: Option<usize> = None;
                for r in 0..n_rows {
                    let idx = (dcodes[r] as usize).min(dn);
                    let v = fvals[r];
                    // SAFETY: `idx < slots`.
                    let cur = unsafe { *fsum_p.add(idx) };
                    let next = cur + v;
                    if v.is_finite() && next.is_finite() {
                        // SAFETY: `idx < slots`.
                        unsafe {
                            *cnt_p.add(idx) += 1;
                            *fsum_p.add(idx) = next;
                            *fcnt_p.add(idx) += 1;
                        }
                    } else {
                        fallback_r = Some(r);
                        break;
                    }
                }
                let Some(start_r) = fallback_r else {
                    return true;
                };
                // SAFETY: promotes slot to exact FSum words on non-finite/overflowing float.
                if !unsafe { promote_fexact(w, si, slots) } {
                    // SAFETY: spills existing dict state.
                    if !unsafe { spill_worker_dict(&g.sp, w, err) } {
                        return false;
                    }
                    g.radix.store(true, Ordering::Relaxed);
                    // SAFETY: spills remaining rows from `start_r`.
                    return unsafe { spill_dict_batch_from(g, t, dh, start_r / 64, start_r, err) };
                }
                for r in start_r..n_rows {
                    let idx = (dcodes[r] as usize).min(dn);
                    let v = fvals[r];
                    // SAFETY: `idx < slots`.
                    unsafe { *cnt_p.add(idx) += 1 };
                    let src = fsum_words_of(v, 1);
                    // SAFETY: `fexact` has `slots` entries.
                    fsum_combine_words(
                        unsafe { &mut *w.dict.slots[si].fexact.add(idx) },
                        &src,
                        is_avg,
                    );
                }
                return true;
            }
        }

        for (wi, &word) in active.iter().enumerate() {
            let mut bits = word;
            let base = wi * 64;
            while bits != 0 {
                let r = base + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                // SAFETY: `r < dh.n`; `idx < slots`.
                let idx = unsafe { row_dict_idx(dh, has_knull, r, dn) };
                // SAFETY: `idx < slots`.
                unsafe { *cnt_p.add(idx) += 1 };
                // SAFETY: `r < dh.n`.
                if has_fnull && unsafe { *dh.f_isnull.add(r) } != 0 {
                    continue;
                }
                // SAFETY: `r < dh.n`.
                let v = unsafe { *dh.fvals.add(r) };
                if w.dict.slots[si].fexact.is_null() {
                    // SAFETY: `idx < slots`.
                    let cur = unsafe { *fsum_p.add(idx) };
                    let next = cur + v;
                    if v.is_finite() && next.is_finite() {
                        // SAFETY: `idx < slots`.
                        unsafe {
                            *fsum_p.add(idx) = next;
                            *fcnt_p.add(idx) += 1;
                        }
                        continue;
                    }
                    // Non-finite or overflowing float: promote slot to exact FSum words.
                    // SAFETY: allocates `fexact` in `w.raw.arena`.
                    if !unsafe { promote_fexact(w, si, slots) } {
                        // SAFETY: spills existing dict state.
                        if !unsafe { spill_worker_dict(&g.sp, w, err) } {
                            return false;
                        }
                        g.radix.store(true, Ordering::Relaxed);
                        // SAFETY: puts current row and remaining rows directly into `w.raw`.
                        return unsafe { spill_dict_batch_from(g, t, dh, wi, r, err) };
                    }
                }
                let src = fsum_words_of(v, 1);
                // SAFETY: `fexact` is allocated with `slots` entries.
                fsum_combine_words(
                    unsafe { &mut *w.dict.slots[si].fexact.add(idx) },
                    &src,
                    is_avg,
                );
            }
        }
        return true;
    }

    // Too many distinct dictionaries or arena tight: spill any active dict slots and fall back.
    if w.dict.n_active > 0 {
        // SAFETY: spills prior dictionaries into `w.pa`.
        if !unsafe { spill_worker_dict(&g.sp, w, err) } {
            return false;
        }
        g.radix.store(true, Ordering::Relaxed);
    }
    w.dict.mixed = true;
    w.radix = true;
    g.radix.store(true, Ordering::Relaxed);
    // SAFETY: puts every active row of `dh` directly into `w.raw`.
    unsafe { spill_dict_batch_from(g, t, dh, 0, 0, err) }
}

unsafe fn spill_dict_batch_from(
    g: &mut CSiftParGroup,
    t: usize,
    dh: &DictBatchHint,
    start_wi: usize,
    start_r: usize,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: `g.w` covers `t`.
    let w = unsafe { &mut *g.w.add(t) };
    let dn = dh.dict_n as usize;
    let nw = (dh.n as usize).div_ceil(64);
    // SAFETY: `dh.active` covers `nw` u64s.
    let active = unsafe { slice::from_raw_parts(dh.active, nw) };
    let has_knull = !dh.key_isnull.is_null();
    let has_fnull = !dh.f_isnull.is_null();
    for (wi, &word) in active.iter().enumerate().skip(start_wi) {
        let mut bits = word;
        let base = wi * 64;
        while bits != 0 {
            let r = base + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            if wi == start_wi && r < start_r {
                continue;
            }
            // SAFETY: `r < dh.n`.
            let code = if has_knull && unsafe { *dh.key_isnull.add(r) } != 0 {
                dn
            } else {
                // SAFETY: `r < dh.n`.
                (unsafe { *dh.dcode.add(r) } as usize).min(dn)
            };
            // SAFETY: caller guarantees valid C-ABI pointers and bounds.
            let fwords = if !dh.has_fsum || (has_fnull && unsafe { *dh.f_isnull.add(r) } != 0) {
                [0; 4]
            } else {
                // SAFETY: `r < dh.n`.
                fsum_words_of(unsafe { *dh.fvals.add(r) }, 1)
            };
            // SAFETY: constructs single-row record for `w.raw`.
            let row = unsafe {
                row_for_code(dn, dh.dict_off, dh.dict_bytes, code, 1, dh.has_fsum, fwords)
            };
            // SAFETY: writes row into `w.raw`.
            if !unsafe {
                pgk_put(
                    &w.local,
                    &g.sp,
                    ptr::from_mut(&mut w.raw).cast(),
                    false,
                    &row,
                )
            } {
                return fail_mem(
                    err,
                    c"parallel aggregation: the arena of a thread has no room for a batch",
                );
            }
        }
    }
    true
}

/// Checks in `group_seal` whether all active workers stayed in partition-dictionary slots.
/// Returns `Ok(true)` if the dict fast path handles the whole run (skipping Phase 2),
/// `Ok(false)` if any dict accumulators were spilled to `w.pa` for standard Phase 2.
pub(crate) unsafe fn seal_dict_fast(g: &mut CSiftParGroup, err: *mut CSiftErr) -> Result<bool, ()> {
    let nw = g.nw as usize;
    let mut any_dict = false;
    let mut can_fast = g.sp.topk == 0;

    for t in 0..nw {
        // SAFETY: `g.w` covers `t`.
        let wt = unsafe { &*g.w.add(t) };
        if wt.dict.mixed || wt.local.count > 0 {
            can_fast = false;
        }
        for p in 0..SIFT_RADIX_PARTS {
            if wt.raw.st[p].nrec > 0 || wt.pa.st[p].nrec > 0 {
                can_fast = false;
                break;
            }
        }
        if wt.dict.n_active > 0 {
            any_dict = true;
        }
    }

    if !any_dict {
        return Ok(false);
    }
    if can_fast {
        g.dict_fast.store(true, Ordering::Release);
        return Ok(true);
    }

    for t in 0..nw {
        // SAFETY: `g.w` covers `t`.
        let wt = unsafe { &mut *g.w.add(t) };
        if wt.dict.n_active > 0 {
            // SAFETY: spills worker `t`'s dict slots into `wt.pa`.
            if !unsafe { spill_worker_dict(&g.sp, wt, err) } {
                return Err(());
            }
        }
    }
    g.radix.store(true, Ordering::Relaxed);
    Ok(false)
}

#[derive(Copy, Clone)]
struct UniqueDict {
    dict_n: u32,
    dict_off: *const u32,
    dict_bytes: *const u8,
    has_fsum: bool,
}

unsafe fn collect_unique_dicts(g: &CSiftParGroup) -> ([UniqueDict; 16], usize) {
    let mut out = [UniqueDict {
        dict_n: 0,
        dict_off: ptr::null(),
        dict_bytes: ptr::null(),
        has_fsum: false,
    }; 16];
    let mut nu = 0usize;
    let nw = g.nw as usize;
    for t in 0..nw {
        // SAFETY: `g.w` covers `t`.
        let wt = unsafe { &*g.w.add(t) };
        for si in 0..usize::from(wt.dict.n_active) {
            let acc = &wt.dict.slots[si];
            if !acc.active {
                continue;
            }
            let exists = out[..nu].iter().any(|u| {
                u.dict_off == acc.dict_off
                    && u.dict_bytes == acc.dict_bytes
                    && u.dict_n == acc.dict_n
            });
            if !exists && nu < out.len() {
                out[nu] = UniqueDict {
                    dict_n: acc.dict_n,
                    dict_off: acc.dict_off,
                    dict_bytes: acc.dict_bytes,
                    has_fsum: acc.has_fsum,
                };
                nu += 1;
            }
        }
    }
    (out, nu)
}

/// Counts total non-zero merged groups when `g.dict_fast` is active.
pub(crate) unsafe fn dict_fast_records(g: &CSiftParGroup) -> u64 {
    // SAFETY: `g` is valid.
    let (dicts, nu) = unsafe { collect_unique_dicts(g) };
    let mut total = 0u64;
    for u in &dicts[..nu] {
        let slots = u.dict_n as usize + 1;
        let mut accs: [*const DictAcc; 256] = [ptr::null(); 256];
        // SAFETY: `g` and `u` are valid.
        let (nact_w, _) = unsafe { collect_matching_accs(g, u, &mut accs) };
        for code in 0..slots {
            let mut any = false;
            for &ap in &accs[..nact_w] {
                // SAFETY: `ap` is valid and `code < slots`.
                if unsafe { *(*ap).cnt.add(code) } != 0 {
                    any = true;
                    break;
                }
            }
            total += u64::from(any);
        }
    }
    total
}

/// Merges per-worker dictionary accumulators per unique partition dictionary and
/// emits each non-zero group to the leader hook (`sift_agg_group_fold_rec` merges
/// identical keys across partitions).
pub(crate) unsafe fn finish_dict_fast(g: &CSiftParGroup) {
    let Some(emit) = g.hooks.emit else {
        return;
    };
    // SAFETY: `g` is valid.
    let (dicts, nu) = unsafe { collect_unique_dicts(g) };
    let is_avg = (g.sp.avg_sums & 1) != 0;

    // Reuse one zeroed `CSiftParGroupRow` (1296 B) across all emitted groups to avoid per-group memset.
    // SAFETY: zeroed `CSiftParGroupRow` is valid.
    let mut row: CSiftParGroupRow = unsafe { core::mem::zeroed() };
    for u in &dicts[..nu] {
        let mut accs: [*const DictAcc; 256] = [ptr::null(); 256];
        // SAFETY: `g` and `u` are valid.
        let (nact_w, any_exact) = unsafe { collect_matching_accs(g, u, &mut accs) };
        if nact_w == 0 {
            continue;
        }
        let dn = u.dict_n as usize;
        let slots = dn + 1;
        for code in 0..slots {
            let mut count = 0u64;
            for &ap in &accs[..nact_w] {
                // SAFETY: `ap` is valid and `code < slots`.
                count += unsafe { *(*ap).cnt.add(code) };
            }
            if count == 0 {
                continue;
            }
            let fwords = if !u.has_fsum {
                [0; 4]
            } else if !any_exact {
                let mut fcnt = 0u64;
                let mut fsum = 0.0f64;
                let mut ok = true;
                for &ap in &accs[..nact_w] {
                    // SAFETY: `ap` is valid and `code < slots`.
                    let wc = unsafe { *(*ap).fcnt.add(code) };
                    if wc != 0 {
                        // SAFETY: `ap` is valid and `code < slots`.
                        let ws = unsafe { *(*ap).fsum.add(code) };
                        let next = fsum + ws;
                        if !next.is_finite() {
                            ok = false;
                            break;
                        }
                        fsum = next;
                        fcnt += wc;
                    }
                }
                if ok {
                    fsum_words_of(fsum, fcnt)
                } else {
                    let mut acc = [0u64; 4];
                    for &ap in &accs[..nact_w] {
                        // SAFETY: `ap` is valid and `code < slots`.
                        let wc = unsafe { *(*ap).fcnt.add(code) };
                        if wc != 0 {
                            // SAFETY: `ap` is valid and `code < slots`.
                            let wsrc = fsum_words_of(unsafe { *(*ap).fsum.add(code) }, wc);
                            fsum_combine_words(&mut acc, &wsrc, is_avg);
                        }
                    }
                    acc
                }
            } else {
                let mut acc = [0u64; 4];
                for &ap in &accs[..nact_w] {
                    // SAFETY: `ap` is valid and `code < slots`.
                    let da = unsafe { &*ap };
                    let wsrc = if !da.fexact.is_null() {
                        // SAFETY: `code < slots`.
                        unsafe { *da.fexact.add(code) }
                    } else {
                        // SAFETY: `code < slots`.
                        unsafe { fsum_words_of(*da.fsum.add(code), *da.fcnt.add(code)) }
                    };
                    if wsrc[0] != 0 {
                        fsum_combine_words(&mut acc, &wsrc, is_avg);
                    }
                }
                acc
            };
            row.count = count;
            if code == dn {
                row.str_vals[0] = CSiftStrRef {
                    p: ptr::null(),
                    len: SIFT_STR_NULL,
                };
            } else {
                // SAFETY: `code < dn` and `dict_off` has `dn + 1` entries.
                let (s0, s1) = unsafe { (*u.dict_off.add(code), *u.dict_off.add(code + 1)) };
                row.str_vals[0] = CSiftStrRef {
                    // SAFETY: `s0 <= s1` within `dict_bytes`.
                    p: unsafe { u.dict_bytes.add(s0 as usize) },
                    len: s1 - s0,
                };
            }
            if u.has_fsum {
                row.sum[0] = fwords[0];
                row.sum[1] = fwords[1];
                row.sum[2] = fwords[2];
                row.sum[3] = fwords[3];
            }
            // SAFETY: invokes leader `emit` hook.
            unsafe { emit(g.hooks.arg, 0, &row) };
        }
    }
}

/// Drains any active dictionary accumulators during overflow fallback.
pub(crate) unsafe fn drain_worker_dict(g: &CSiftParGroup, t: usize) {
    let Some(emit) = g.hooks.emit else {
        return;
    };
    // SAFETY: `g.w` covers `t`.
    let wt = unsafe { &*g.w.add(t) };
    for si in 0..usize::from(wt.dict.n_active) {
        let acc = &wt.dict.slots[si];
        if !acc.active {
            continue;
        }
        // SAFETY: emits every occupied slot in `acc` to leader hook.
        unsafe {
            for_each_acc_row(acc, |row| {
                emit(g.hooks.arg, t as c_int, row);
                true
            });
        }
    }
}
