//! Live C-ABI cutover for tombstone log iterators (`sift_tomb_{key,walk,each}_*`, `sift_dv_next`).

use crate::f1::tomb::tomb::CSiftTomb;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_maint::tomb_alg::find_tomb_run;
use sift_maint::tomb_ops::{
    SIFT_TOMB_CAP, SIFT_TOMB_DVEC, SIFT_TOMB_DVEC_BODY, run_heap_build, run_heap_sift_down,
};

use crate::f1::common::invariant_err;
use crate::f1::common::pg_alloc_u8 as pg_alloc;
use crate::f1::common::pg_free;
use crate::f1::tomb::runtime::{
    CSiftTombEach, CSiftTombKeyWalk, CSiftTombLog, CSiftTombWalk, CTombSortRunCur, sift_dv_decode,
    sift_dv_slots_of, sift_f1lt_srun_cur_chunk_try, sift_f1lt_srun_cur_init_try,
    sift_f1lt_srun_cur_next_try, sift_f1lt_srun_cur_peek_try, sift_f1lt_srun_cur_seek_try,
    tomb_flatten_inner,
};
use crate::f1::tomb::tomb::as_tomb_slice;
use crate::ffi_guard;
use crate::guard::{host_try, opt_slice, opt_slice_mut};

/* ---- Iterators (`iter.c`) ---- */

unsafe fn key_enter_inner(w: &mut CSiftTombKeyWalk) -> Result<(), SiftError> {
    // SAFETY: `w.t` is valid.
    let t = unsafe { &*w.t };
    w.arr = ptr::null();
    w.n = 0;
    if w.stage < t.spilled.nruns {
        host_try(|eb| {
            // SAFETY: seeks run cursor to `w.key`.
            unsafe { sift_f1lt_srun_cur_seek_try(&mut w.cur, &t.spilled, w.stage, w.key, eb) }
        })?;
    } else if w.stage == t.spilled.nruns {
        // SAFETY: `t.ents` holds `t.nents` entries.
        let (lo, cnt) = find_tomb_run(
            as_tomb_slice(unsafe { opt_slice(t.ents, t.nents as usize) }),
            w.key,
        );
        // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
        w.arr = if cnt > 0 {
            // SAFETY: `lo < t.nents`.
            unsafe { t.ents.add(lo) }
        } else {
            ptr::null()
        };
        w.n = cnt as u32;
    } else {
        // SAFETY: `t.recent` holds `t.nrecent` entries.
        let (lo, cnt) = find_tomb_run(
            as_tomb_slice(unsafe { opt_slice(t.recent, t.nrecent as usize) }),
            w.key,
        );
        // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
        w.arr = if cnt > 0 {
            // SAFETY: `lo < t.nrecent`.
            unsafe { t.recent.add(lo) }
        } else {
            ptr::null()
        };
        w.n = cnt as u32;
    }
    Ok(())
}

unsafe fn init_empty_run_cur(
    cxt: *mut c_void,
    has_runs: bool,
) -> Result<CTombSortRunCur, SiftError> {
    let mut cur = CTombSortRunCur {
        run: ptr::null(),
        recsz: 0,
        _pad: 0,
        pos: 0,
        blkno: 0,
        blk: ptr::null_mut(),
    };
    if has_runs {
        host_try(|eb| {
            // SAFETY: initializes sort run cursor in `cxt`.
            unsafe {
                sift_f1lt_srun_cur_init_try(
                    &mut cur,
                    ptr::null(),
                    -1,
                    size_of::<CSiftTomb>() as u32,
                    cxt,
                    eb,
                )
            }
        })?;
    }
    Ok(cur)
}

unsafe fn emit_tomb_ptr(
    ptr: *const CSiftTomb,
    n: u32,
    n_out: *mut u32,
    out: *mut *const CSiftTomb,
) {
    // SAFETY: caller provides valid output pointers.
    unsafe {
        if let Some(no) = n_out.as_mut() {
            *no = n;
        }
        if let Some(o) = out.as_mut() {
            *o = ptr;
        }
    }
}

/// FFI entrypoint for `sift_tomb_key_begin`.
///
/// # Safety
/// `w`, `t`, `cxt` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_key_begin(
    w: *mut CSiftTombKeyWalk,
    t: *const CSiftTombLog,
    key: u64,
    cxt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `w` and `t` are valid.
        let wk = unsafe { w.as_mut() }.ok_or_else(|| invariant_err("null key walk"))?;
        // SAFETY: `t` is valid.
        let log = unsafe { t.as_ref() }.ok_or_else(|| invariant_err("null tomb log"))?;
        // SAFETY: initializes sort run cursor if spilled runs exist.
        let cur = unsafe { init_empty_run_cur(cxt, log.spilled.nruns > 0)? };
        *wk = CSiftTombKeyWalk {
            t,
            key,
            stage: 0,
            _pad0: 0,
            cur,
            arr: ptr::null(),
            n: 0,
            _pad1: 0,
        };
        // SAFETY: enters stage 0.
        unsafe { key_enter_inner(wk) }
    })
}

unsafe fn tomb_key_next_inner(w: &mut CSiftTombKeyWalk) -> Result<*const CSiftTomb, SiftError> {
    // SAFETY: `w.t` is valid.
    let nruns = unsafe { (*w.t).spilled.nruns };
    loop {
        if w.stage < nruns {
            loop {
                let mut rp: *const c_void = ptr::null();
                host_try(|eb| {
                    // SAFETY: peeks cursor.
                    unsafe { sift_f1lt_srun_cur_peek_try(&mut w.cur, &mut rp, eb) }
                })?;
                if rp.is_null() {
                    break;
                }
                // SAFETY: `rp` points to a `CSiftTomb`.
                let rec = unsafe { &*rp.cast::<CSiftTomb>() };
                if rec.key < w.key {
                    host_try(|eb| {
                        // SAFETY: advances cursor.
                        unsafe { sift_f1lt_srun_cur_next_try(&mut w.cur, eb) }
                    })?;
                    continue;
                }
                if rec.key == w.key {
                    host_try(|eb| {
                        // SAFETY: advances cursor.
                        unsafe { sift_f1lt_srun_cur_next_try(&mut w.cur, eb) }
                    })?;
                    return Ok(rec);
                }
                break;
            }
        } else if w.n > 0 {
            w.n -= 1;
            let ret = w.arr;
            // SAFETY: advances pointer within valid slice.
            w.arr = unsafe { w.arr.add(1) };
            return Ok(ret);
        }
        if w.stage > nruns {
            return Ok(ptr::null());
        }
        w.stage += 1;
        // SAFETY: enters next stage.
        unsafe { key_enter_inner(w)? };
    }
}

/// FFI entrypoint for `sift_tomb_key_next`.
///
/// # Safety
/// `w`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_key_next(
    w: *mut CSiftTombKeyWalk,
    out: *mut *const CSiftTomb,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `w` is valid.
        let wk = unsafe { w.as_mut() }.ok_or_else(|| invariant_err("null key walk"))?;
        // SAFETY: steps key walk.
        let p = unsafe { tomb_key_next_inner(wk)? };
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = p;
        }
        Ok(())
    })
}

/// Direct C export: `sift_tomb_key_end`.
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_key_end(w: *mut CSiftTombKeyWalk) {
    // SAFETY: `w` and `w.t` are valid.
    if let Some(wk) = unsafe { w.as_mut() }
        && !wk.t.is_null()
        // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
        && unsafe { (*wk.t).spilled.nruns > 0 }
    {
        // SAFETY: frees cursor block buffer.
        unsafe { pg_free(wk.cur.blk.cast()) };
    }
}

unsafe fn walk_head_key(cur: *mut CTombSortRunCur, r: u32) -> Result<u64, SiftError> {
    let mut rp: *const c_void = ptr::null();
    host_try(|eb| {
        // SAFETY: peeks run cursor `r`.
        unsafe { sift_f1lt_srun_cur_peek_try(cur.add(r as usize), &mut rp, eb) }
    })?;
    // SAFETY: heap only holds non-empty cursors.
    Ok(unsafe { (*rp.cast::<CSiftTomb>()).key })
}

/// FFI entrypoint for `sift_tomb_walk_begin`.
///
/// # Safety
/// `w`, `t` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_walk_begin(
    w: *mut CSiftTombWalk,
    t: *mut CSiftTombLog,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `w` and `t` are valid.
        let wk = unsafe { w.as_mut() }.ok_or_else(|| invariant_err("null tomb walk"))?;
        // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
        let log = unsafe { t.as_mut() }.ok_or_else(|| invariant_err("null tomb log"))?;
        // SAFETY: flattens `recent` into `ents`.
        unsafe { tomb_flatten_inner(log)? };
        let nruns = log.spilled.nruns;
        let alloc_runs = (nruns as usize).max(1);
        // SAFETY: allocates cursors and heap in `CurrentMemoryContext`.
        let cur = unsafe {
            pg_alloc(
                ptr::null_mut(),
                alloc_runs * size_of::<CTombSortRunCur>(),
                true,
            )?
        }
        .cast::<CTombSortRunCur>();
        // SAFETY: allocates heap indices.
        let heap =
            // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
            unsafe { pg_alloc(ptr::null_mut(), alloc_runs * size_of::<u32>(), true)? }.cast::<u32>();
        *wk = CSiftTombWalk {
            t,
            cur,
            i: 0,
            _pad0: 0,
            copy: CSiftTomb::default(),
            heap,
            nheap: 0,
            _pad1: 0,
        };
        let mut keys_cache = vec![0u64; nruns as usize];
        for r in 0..nruns {
            host_try(|eb| {
                // SAFETY: initializes cursor for run `r`.
                unsafe {
                    sift_f1lt_srun_cur_init_try(
                        cur.add(r as usize),
                        &log.spilled,
                        r as c_int,
                        size_of::<CSiftTomb>() as u32,
                        ptr::null_mut(),
                        eb,
                    )
                }
            })?;
            let mut rp: *const c_void = ptr::null();
            host_try(|eb| {
                // SAFETY: peeks run `r`.
                unsafe { sift_f1lt_srun_cur_peek_try(cur.add(r as usize), &mut rp, eb) }
            })?;
            if !rp.is_null() {
                // SAFETY: `rp` points to a `CSiftTomb`.
                keys_cache[r as usize] = unsafe { (*rp.cast::<CSiftTomb>()).key };
                // SAFETY: `wk.nheap < nruns`.
                unsafe { *heap.add(wk.nheap as usize) = r };
                wk.nheap += 1;
            }
        }
        if wk.nheap > 1 {
            // SAFETY: `heap` holds `wk.nheap` entries.
            let hsl = unsafe { opt_slice_mut(heap, wk.nheap as usize) };
            run_heap_build(hsl, |r| keys_cache[r as usize]);
        }
        Ok(())
    })
}

unsafe fn tomb_walk_next_inner(w: &mut CSiftTombWalk) -> Result<*mut CSiftTomb, SiftError> {
    // SAFETY: `w.t` is valid.
    let log = unsafe { &mut *w.t };
    let from = if w.nheap > 0 {
        // SAFETY: `w.heap` has at least 1 entry.
        unsafe { *w.heap as i32 }
    } else {
        -1
    };
    if w.i < log.nents {
        let take_mem = if from < 0 {
            true
        } else {
            // SAFETY: reads `ents[w.i]` and head key of top run.
            let mem_k = unsafe { (*log.ents.add(w.i as usize)).key };
            // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
            mem_k < unsafe { walk_head_key(w.cur, from as u32)? }
        };
        if take_mem {
            let idx = w.i as usize;
            w.i += 1;
            // SAFETY: `idx < log.nents`.
            return Ok(unsafe { log.ents.add(idx) });
        }
    }
    if from < 0 {
        return Ok(ptr::null_mut());
    }
    let from_u = from as u32;
    let mut rp: *const c_void = ptr::null();
    host_try(|eb| {
        // SAFETY: peeks cursor `from_u`.
        unsafe { sift_f1lt_srun_cur_peek_try(w.cur.add(from_u as usize), &mut rp, eb) }
    })?;
    // SAFETY: `rp` is non-null for active heap element.
    w.copy = unsafe { *rp.cast::<CSiftTomb>() };
    host_try(|eb| {
        // SAFETY: advances cursor `from_u`.
        unsafe { sift_f1lt_srun_cur_next_try(w.cur.add(from_u as usize), eb) }
    })?;
    let mut next_rp: *const c_void = ptr::null();
    host_try(|eb| {
        // SAFETY: checks if cursor `from_u` still has entries.
        unsafe { sift_f1lt_srun_cur_peek_try(w.cur.add(from_u as usize), &mut next_rp, eb) }
    })?;
    if next_rp.is_null() {
        w.nheap -= 1;
        // SAFETY: swaps last heap element to root.
        unsafe { *w.heap = *w.heap.add(w.nheap as usize) };
    }
    if w.nheap > 1 {
        // SAFETY: `w.heap` holds `w.nheap` entries; pre-cache keys for sift_down.
        let hsl = unsafe { opt_slice_mut(w.heap, w.nheap as usize) };
        let mut err_seen: Option<SiftError> = None;
        run_heap_sift_down(hsl, 0, |r| {
            if err_seen.is_some() {
                return u64::MAX;
            }
            // SAFETY: peeks head key of run `r`.
            match unsafe { walk_head_key(w.cur, r) } {
                Ok(k) => k,
                Err(e) => {
                    err_seen = Some(e);
                    u64::MAX
                }
            }
        });
        if let Some(e) = err_seen {
            return Err(e);
        }
    }
    Ok(&mut w.copy)
}

/// FFI entrypoint for `sift_tomb_walk_next`.
///
/// # Safety
/// `w`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_walk_next(
    w: *mut CSiftTombWalk,
    out: *mut *mut CSiftTomb,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `w` is valid.
        let wk = unsafe { w.as_mut() }.ok_or_else(|| invariant_err("null tomb walk"))?;
        // SAFETY: steps walk.
        let p = unsafe { tomb_walk_next_inner(wk)? };
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = p;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_tomb_walk_next_rec`.
///
/// # Safety
/// `w`, `buf` (SIFT_TOMB_CAP slots), `n_out`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_walk_next_rec(
    w: *mut CSiftTombWalk,
    buf: *mut CSiftTomb,
    n_out: *mut u32,
    out: *mut *mut CSiftTomb,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `w` is valid.
        let wk = unsafe { w.as_mut() }.ok_or_else(|| invariant_err("null tomb walk"))?;
        // SAFETY: steps walk.
        let e = unsafe { tomb_walk_next_inner(wk)? };
        // SAFETY: `n_out` is writable.
        if let Some(no) = unsafe { n_out.as_mut() } {
            *no = 1;
        }
        // SAFETY: `e` is null or valid.
        let Some(first) = (unsafe { e.as_ref() }) else {
            // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
            if let Some(o) = unsafe { out.as_mut() } {
                *o = ptr::null_mut();
            }
            return Ok(());
        };
        if first.kind != SIFT_TOMB_DVEC {
            // SAFETY: `out` is writable.
            if let Some(o) = unsafe { out.as_mut() } {
                *o = e;
            }
            return Ok(());
        }
        // SAFETY: `buf` holds `SIFT_TOMB_CAP` writable slots.
        let bsl = unsafe { opt_slice_mut(buf, SIFT_TOMB_CAP) };
        bsl[0] = *first;
        // SAFETY: reads second slot (descriptor).
        let e2 = unsafe { tomb_walk_next_inner(wk)? };
        // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
        let Some(second) = (unsafe { e2.as_ref() }) else {
            return Err(invariant_err(
                "sift: a deletion record of the tombstone log is cut short",
            ));
        };
        if second.kind != SIFT_TOMB_DVEC_BODY {
            return Err(invariant_err(
                "sift: a deletion record of the tombstone log is cut short",
            ));
        }
        bsl[1] = *second;
        // SAFETY: computes total slots of DVEC record.
        let want = unsafe { sift_dv_slots_of(buf, SIFT_TOMB_CAP as u32) };
        if want == 0 || (want as usize) > SIFT_TOMB_CAP {
            return Err(invariant_err(
                "sift: a deletion record of the tombstone log is damaged",
            ));
        }
        for slot in bsl.iter_mut().take(want as usize).skip(2) {
            // SAFETY: reads body slot.
            let ek = unsafe { tomb_walk_next_inner(wk)? };
            // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
            let Some(rec) = (unsafe { ek.as_ref() }) else {
                return Err(invariant_err(
                    "sift: a deletion record of the tombstone log is cut short",
                ));
            };
            if rec.kind != SIFT_TOMB_DVEC_BODY {
                return Err(invariant_err(
                    "sift: a deletion record of the tombstone log is cut short",
                ));
            }
            *slot = *rec;
        }
        // SAFETY: writes outputs.
        unsafe {
            if let Some(no) = n_out.as_mut() {
                *no = want;
            }
            if let Some(o) = out.as_mut() {
                *o = buf;
            }
        }
        Ok(())
    })
}

/// Direct C export: `sift_tomb_walk_end`.
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_walk_end(w: *mut CSiftTombWalk) {
    // SAFETY: `w` is valid.
    let Some(wk) = (unsafe { w.as_mut() }) else {
        return;
    };
    if !wk.t.is_null() && !wk.cur.is_null() {
        // SAFETY: frees each cursor's block buffer.
        let nruns = unsafe { (*wk.t).spilled.nruns } as usize;
        for r in 0..nruns {
            // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
            unsafe { pg_free((*wk.cur.add(r)).blk.cast()) };
        }
    }
    // SAFETY: frees cursor and heap arrays.
    unsafe {
        pg_free(wk.cur.cast());
        pg_free(wk.heap.cast());
    }
}

/// FFI entrypoint for `sift_tomb_each_begin`.
///
/// # Safety
/// `e`, `t`, `cxt` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_each_begin(
    e: *mut CSiftTombEach,
    t: *const CSiftTombLog,
    cxt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `e` and `t` are valid.
        let it = unsafe { e.as_mut() }.ok_or_else(|| invariant_err("null tomb each"))?;
        // SAFETY: `t` is valid.
        let log = unsafe { t.as_ref() }.ok_or_else(|| invariant_err("null tomb log"))?;
        // SAFETY: initializes sort run cursor if spilled runs exist.
        let cur = unsafe { init_empty_run_cur(cxt, log.spilled.nruns > 0)? };
        *it = CSiftTombEach {
            t,
            arrays: 0,
            run: 0,
            cur,
        };
        Ok(())
    })
}

/// FFI entrypoint for `sift_tomb_each_next`.
///
/// # Safety
/// `e`, `n_out`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_each_next(
    e: *mut CSiftTombEach,
    n_out: *mut u32,
    out: *mut *const CSiftTomb,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `e` and `e.t` are valid.
        let it = unsafe { e.as_mut() }.ok_or_else(|| invariant_err("null tomb each"))?;
        // SAFETY: `it.t` is valid.
        let log = unsafe { it.t.as_ref() }.ok_or_else(|| invariant_err("null tomb log"))?;
        let mem_arrays = [
            (log.ents as *const CSiftTomb, log.nents),
            (log.recent, log.nrecent),
        ];
        while (it.arrays as usize) < mem_arrays.len() {
            let (arr, len) = mem_arrays[it.arrays as usize];
            it.arrays += 1;
            if len > 0 {
                // SAFETY: emits non-empty in-memory array.
                unsafe { emit_tomb_ptr(arr, len, n_out, out) };
                return Ok(());
            }
        }
        while it.run < log.spilled.nruns {
            let run_idx = it.run;
            if it.cur.run.is_null() {
                host_try(|eb| {
                    // SAFETY: seeks cursor to start of `run_idx`.
                    unsafe {
                        sift_f1lt_srun_cur_seek_try(&mut it.cur, &log.spilled, run_idx, 0, eb)
                    }
                })?;
            }
            let mut chunk: *const c_void = ptr::null();
            let mut n = 0u32;
            host_try(|eb| {
                // SAFETY: reads next chunk from cursor.
                unsafe { sift_f1lt_srun_cur_chunk_try(&mut it.cur, &mut n, &mut chunk, eb) }
            })?;
            if !chunk.is_null() {
                // SAFETY: emits run chunk.
                unsafe { emit_tomb_ptr(chunk.cast(), n, n_out, out) };
                return Ok(());
            }
            it.cur.run = ptr::null();
            it.run += 1;
        }
        // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
        unsafe {
            if let Some(o) = out.as_mut() {
                *o = ptr::null();
            }
        }
        Ok(())
    })
}

/// Direct C export: `sift_tomb_each_end`.
///
/// # Safety
/// `e` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_each_end(e: *mut CSiftTombEach) {
    // SAFETY: `e` and `e.t` are valid.
    if let Some(it) = unsafe { e.as_mut() }
        && !it.t.is_null()
        // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
        && unsafe { (*it.t).spilled.nruns > 0 }
    {
        // SAFETY: frees cursor block.
        unsafe { pg_free(it.cur.blk.cast()) };
    }
}

/// FFI entrypoint for `sift_dv_next`.
///
/// # Safety
/// `w`, `r`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_dv_next(
    w: *mut CSiftTombKeyWalk,
    r: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `w` is valid.
        let wk = unsafe { w.as_mut() }.ok_or_else(|| invariant_err("null key walk"))?;
        let mut slots = [CSiftTomb::default(); SIFT_TOMB_CAP];
        let mut have = 0usize;
        let mut want = 0usize;
        while want == 0 || have < want {
            // SAFETY: advances key walk.
            let e = unsafe { tomb_key_next_inner(wk)? };
            // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
            let Some(rec) = (unsafe { e.as_ref() }) else {
                break;
            };
            if have == 0 && rec.kind != SIFT_TOMB_DVEC {
                continue;
            }
            slots[have] = *rec;
            have += 1;
            if have == 2 {
                // SAFETY: computes total slots of DVEC record.
                want = unsafe { sift_dv_slots_of(slots.as_ptr(), SIFT_TOMB_CAP as u32) } as usize;
                if want == 0 || want > SIFT_TOMB_CAP {
                    return Err(invariant_err(
                        "sift: a deletion record of the tombstone log is damaged",
                    ));
                }
            }
        }
        if have == 0 {
            // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
            if let Some(o) = unsafe { out.as_mut() } {
                *o = false;
            }
            return Ok(());
        }
        if have != want {
            return Err(invariant_err(
                "sift: a deletion record of the tombstone log is cut short",
            ));
        }
        // SAFETY: decodes DVEC record into `r`.
        unsafe { sift_dv_decode(slots.as_ptr(), have as u32, r) };
        // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = true;
        }
        Ok(())
    })
}
