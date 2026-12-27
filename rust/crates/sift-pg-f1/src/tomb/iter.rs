//! Live C-ABI cutover for tombstone log iterators (`sift_tomb_{key,walk,each}_*`, `sift_dv_next`).

use crate::common::host_out;
use crate::tomb::tomb::CSiftTomb;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_maint::tomb::SIFT_TOMB_CAP;
use sift_maint::tomb::SIFT_TOMB_DVEC;
use sift_maint::tomb::SIFT_TOMB_DVEC_BODY;
use sift_maint::tomb::run_heap_build;
use sift_maint::tomb::run_heap_sift_down;
use sift_maint::tomb_alg::find_tomb_run;

use crate::common::invariant_err;
use crate::common::pg_alloc_u8 as pg_alloc;
use crate::common::pg_free;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::tomb::runtime::{
    CSiftTombEach, CSiftTombKeyWalk, CSiftTombLog, CSiftTombWalk, CTombSortRunCur, sift_dv_decode,
    sift_dv_slots_of, sift_f1lt_srun_cur_chunk_try, sift_f1lt_srun_cur_init_try,
    sift_f1lt_srun_cur_next_try, sift_f1lt_srun_cur_peek_try, sift_f1lt_srun_cur_seek_try,
    tomb_flatten_inner,
};
use crate::tomb::tomb::as_tomb_slice;

/* ---- Iterators (`iter.c`) ---- */

fn key_enter_inner(w: &mut CSiftTombKeyWalk) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let t = &*w.t;
        w.arr = ptr::null();
        w.n = 0;
        if w.stage < t.spilled.nruns {
            sift_pg_base::host_result!(sift_f1lt_srun_cur_seek_try(
                &mut w.cur, &t.spilled, w.stage, w.key
            ))?;
        } else if w.stage == t.spilled.nruns {
            let (lo, cnt) =
                find_tomb_run(as_tomb_slice(opt_slice(t.ents, t.nents as usize)), w.key);
            w.arr = if cnt > 0 { t.ents.add(lo) } else { ptr::null() };
            w.n = cnt as u32;
        } else {
            let (lo, cnt) = find_tomb_run(
                as_tomb_slice(opt_slice(t.recent, t.nrecent as usize)),
                w.key,
            );
            w.arr = if cnt > 0 {
                t.recent.add(lo)
            } else {
                ptr::null()
            };
            w.n = cnt as u32;
        }
        Ok(())
    }
}

unsafe fn init_empty_run_cur(
    cxt: *mut HostMemCtx,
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
        // SAFETY: initializes sort run cursor in `cxt`.
        unsafe {
            host_result!(sift_f1lt_srun_cur_init_try(
                &mut cur,
                ptr::null(),
                -1,
                size_of::<CSiftTomb>() as u32,
                cxt
            ))
        }?;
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
    cxt: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let wk = w.as_mut().ok_or_else(|| invariant_err("null key walk"))?;
            let log = t.as_ref().ok_or_else(|| invariant_err("null tomb log"))?;
            let cur = init_empty_run_cur(cxt, log.spilled.nruns > 0)?;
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
            key_enter_inner(wk)
        };
        crate::guard::run_ffi(err, _f)
    }
}

fn tomb_key_next_inner(w: &mut CSiftTombKeyWalk) -> Result<*const CSiftTomb, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nruns = (*w.t).spilled.nruns;
        loop {
            if w.stage < nruns {
                loop {
                    let rp: *const c_void = host_out(ptr::null(), |output, err| {
                        sift_f1lt_srun_cur_peek_try(&mut w.cur, output, err)
                    })?;
                    if rp.is_null() {
                        break;
                    }
                    let rec = &*rp.cast::<CSiftTomb>();
                    if rec.key < w.key {
                        host_result!(sift_f1lt_srun_cur_next_try(&mut w.cur))?;
                        continue;
                    }
                    if rec.key == w.key {
                        host_result!(sift_f1lt_srun_cur_next_try(&mut w.cur))?;
                        return Ok(rec);
                    }
                    break;
                }
            } else if w.n > 0 {
                w.n -= 1;
                let ret = w.arr;
                w.arr = w.arr.add(1);
                return Ok(ret);
            }
            if w.stage > nruns {
                return Ok(ptr::null());
            }
            w.stage += 1;
            key_enter_inner(w)?;
        }
    }
}

/// # Safety
/// `w`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_key_next(
    w: *mut CSiftTombKeyWalk,
    out: *mut *const CSiftTomb,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let wk = w.as_mut().ok_or_else(|| invariant_err("null key walk"))?;
        let p = tomb_key_next_inner(wk)?;
        if let Some(o) = out.as_mut() {
            *o = p;
        }
        Ok(())
    }
}

/// Direct C export: `sift_tomb_key_end`.
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_key_end(w: *mut CSiftTombKeyWalk) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if let Some(wk) = w.as_mut()
            && !wk.t.is_null()
            && (*wk.t).spilled.nruns > 0
        {
            pg_free(wk.cur.blk);
        }
    }
}

unsafe fn walk_head_key(cur: *mut CTombSortRunCur, r: u32) -> Result<u64, SiftError> {
    // SAFETY: peeks run cursor `r`.
    let rp: *const c_void = host_out(ptr::null(), |output, err| unsafe {
        sift_f1lt_srun_cur_peek_try(cur.add(r as usize), output, err)
    })?;
    // SAFETY: heap only holds non-empty cursors.
    Ok(unsafe { (*rp.cast::<CSiftTomb>()).key })
}

/// # Safety
/// `w`, `t` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_walk_begin(
    w: *mut CSiftTombWalk,
    t: *mut CSiftTombLog,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let wk = w.as_mut().ok_or_else(|| invariant_err("null tomb walk"))?;
        let log = t.as_mut().ok_or_else(|| invariant_err("null tomb log"))?;
        tomb_flatten_inner(log)?;
        let nruns = log.spilled.nruns;
        let alloc_runs = (nruns as usize).max(1);
        let cur = pg_alloc(
            ptr::null_mut(),
            alloc_runs * size_of::<CTombSortRunCur>(),
            true,
        )?
        .cast::<CTombSortRunCur>();
        let heap = pg_alloc(ptr::null_mut(), alloc_runs * size_of::<u32>(), true)?.cast::<u32>();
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
            host_result!(sift_f1lt_srun_cur_init_try(
                cur.add(r as usize),
                &log.spilled,
                r as c_int,
                size_of::<CSiftTomb>() as u32,
                ptr::null_mut()
            ))?;
            let rp: *const c_void = host_out(ptr::null(), |output, err| {
                sift_f1lt_srun_cur_peek_try(cur.add(r as usize), output, err)
            })?;
            if !rp.is_null() {
                keys_cache[r as usize] = (*rp.cast::<CSiftTomb>()).key;
                *heap.add(wk.nheap as usize) = r;
                wk.nheap += 1;
            }
        }
        if wk.nheap > 1 {
            let hsl = opt_slice_mut(heap, wk.nheap as usize);
            run_heap_build(hsl, |r| keys_cache[r as usize]);
        }
        Ok(())
    }
}

fn tomb_walk_next_inner(w: &mut CSiftTombWalk) -> Result<*mut CSiftTomb, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let log = &mut *w.t;
        let from = if w.nheap > 0 { *w.heap as i32 } else { -1 };
        if w.i < log.nents {
            let take_mem = if from < 0 {
                true
            } else {
                let mem_k = (*log.ents.add(w.i as usize)).key;
                mem_k < walk_head_key(w.cur, from as u32)?
            };
            if take_mem {
                let idx = w.i as usize;
                w.i += 1;
                return Ok(log.ents.add(idx));
            }
        }
        if from < 0 {
            return Ok(ptr::null_mut());
        }
        let from_u = from as u32;
        let rp: *const c_void = host_out(ptr::null(), |output, err| {
            sift_f1lt_srun_cur_peek_try(w.cur.add(from_u as usize), output, err)
        })?;
        w.copy = *rp.cast::<CSiftTomb>();
        host_result!(sift_f1lt_srun_cur_next_try(w.cur.add(from_u as usize)))?;
        let next_rp: *const c_void = host_out(ptr::null(), |output, err| {
            sift_f1lt_srun_cur_peek_try(w.cur.add(from_u as usize), output, err)
        })?;
        if next_rp.is_null() {
            w.nheap -= 1;
            *w.heap = *w.heap.add(w.nheap as usize);
        }
        if w.nheap > 1 {
            let hsl = opt_slice_mut(w.heap, w.nheap as usize);
            let mut err_seen: Option<SiftError> = None;
            run_heap_sift_down(hsl, 0, |r| {
                if err_seen.is_some() {
                    return u64::MAX;
                }
                match walk_head_key(w.cur, r) {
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
}

/// # Safety
/// `w`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_walk_next(
    w: *mut CSiftTombWalk,
    out: *mut *mut CSiftTomb,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let wk = w.as_mut().ok_or_else(|| invariant_err("null tomb walk"))?;
        let p = tomb_walk_next_inner(wk)?;
        if let Some(o) = out.as_mut() {
            *o = p;
        }
        Ok(())
    }
}

/// # Safety
/// `w`, `buf` (SIFT_TOMB_CAP slots), `n_out`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_walk_next_rec(
    w: *mut CSiftTombWalk,
    buf: *mut CSiftTomb,
    n_out: *mut u32,
    out: *mut *mut CSiftTomb,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let wk = w.as_mut().ok_or_else(|| invariant_err("null tomb walk"))?;
        let e = tomb_walk_next_inner(wk)?;
        if let Some(no) = n_out.as_mut() {
            *no = 1;
        }
        let Some(first) = e.as_ref() else {
            if let Some(o) = out.as_mut() {
                *o = ptr::null_mut();
            }
            return Ok(());
        };
        if first.kind != SIFT_TOMB_DVEC {
            if let Some(o) = out.as_mut() {
                *o = e;
            }
            return Ok(());
        }
        let bsl = opt_slice_mut(buf, SIFT_TOMB_CAP);
        bsl[0] = *first;
        let e2 = tomb_walk_next_inner(wk)?;
        let Some(second) = e2.as_ref() else {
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
        let want = sift_dv_slots_of(buf, SIFT_TOMB_CAP as u32);
        if want == 0 || (want as usize) > SIFT_TOMB_CAP {
            return Err(invariant_err(
                "sift: a deletion record of the tombstone log is damaged",
            ));
        }
        for slot in bsl.iter_mut().take(want as usize).skip(2) {
            let ek = tomb_walk_next_inner(wk)?;
            let Some(rec) = ek.as_ref() else {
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
        {
            if let Some(no) = n_out.as_mut() {
                *no = want;
            }
            if let Some(o) = out.as_mut() {
                *o = buf;
            }
        }
        Ok(())
    }
}

/// Direct C export: `sift_tomb_walk_end`.
///
/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_walk_end(w: *mut CSiftTombWalk) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let Some(wk) = w.as_mut() else {
            return;
        };
        if !wk.t.is_null() && !wk.cur.is_null() {
            let nruns = (*wk.t).spilled.nruns as usize;
            for r in 0..nruns {
                pg_free((*wk.cur.add(r)).blk);
            }
        }

        pg_free(wk.cur);
        pg_free(wk.heap);
    }
}

/// # Safety
/// `e`, `t`, `cxt` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_each_begin(
    e: *mut CSiftTombEach,
    t: *const CSiftTombLog,
    cxt: *mut HostMemCtx,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let it = e.as_mut().ok_or_else(|| invariant_err("null tomb each"))?;
        let log = t.as_ref().ok_or_else(|| invariant_err("null tomb log"))?;
        let cur = init_empty_run_cur(cxt, log.spilled.nruns > 0)?;
        *it = CSiftTombEach {
            t,
            arrays: 0,
            run: 0,
            cur,
        };
        Ok(())
    }
}

/// # Safety
/// `e`, `n_out`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_each_next(
    e: *mut CSiftTombEach,
    n_out: *mut u32,
    out: *mut *const CSiftTomb,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let it = e.as_mut().ok_or_else(|| invariant_err("null tomb each"))?;
        let log =
            it.t.as_ref()
                .ok_or_else(|| invariant_err("null tomb log"))?;
        let mem_arrays = [
            (log.ents as *const CSiftTomb, log.nents),
            (log.recent, log.nrecent),
        ];
        while (it.arrays as usize) < mem_arrays.len() {
            let (arr, len) = mem_arrays[it.arrays as usize];
            it.arrays += 1;
            if len > 0 {
                emit_tomb_ptr(arr, len, n_out, out);
                return Ok(());
            }
        }
        while it.run < log.spilled.nruns {
            let run_idx = it.run;
            if it.cur.run.is_null() {
                sift_pg_base::host_result!(sift_f1lt_srun_cur_seek_try(
                    &mut it.cur,
                    &log.spilled,
                    run_idx,
                    0
                ))?;
            }
            let mut chunk = ptr::null();
            let n = host_out(0u32, |output, eb| {
                sift_f1lt_srun_cur_chunk_try(&mut it.cur, output, &mut chunk, eb)
            })?;
            if !chunk.is_null() {
                emit_tomb_ptr(chunk.cast(), n, n_out, out);
                return Ok(());
            }
            it.cur.run = ptr::null();
            it.run += 1;
        }

        if let Some(o) = out.as_mut() {
            *o = ptr::null();
        }

        Ok(())
    }
}

/// Direct C export: `sift_tomb_each_end`.
///
/// # Safety
/// `e` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_each_end(e: *mut CSiftTombEach) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if let Some(it) = e.as_mut()
            && !it.t.is_null()
            && (*it.t).spilled.nruns > 0
        {
            pg_free(it.cur.blk);
        }
    }
}

/// # Safety
/// `w`, `r`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_dv_next(
    w: *mut CSiftTombKeyWalk,
    r: *mut c_void,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let wk = w.as_mut().ok_or_else(|| invariant_err("null key walk"))?;
        let mut slots = [CSiftTomb::default(); SIFT_TOMB_CAP];
        let mut have = 0usize;
        let mut want = 0usize;
        while want == 0 || have < want {
            let e = tomb_key_next_inner(wk)?;
            let Some(rec) = e.as_ref() else {
                break;
            };
            if have == 0 && rec.kind != SIFT_TOMB_DVEC {
                continue;
            }
            slots[have] = *rec;
            have += 1;
            if have == 2 {
                want = sift_dv_slots_of(slots.as_ptr(), SIFT_TOMB_CAP as u32) as usize;
                if want == 0 || want > SIFT_TOMB_CAP {
                    return Err(invariant_err(
                        "sift: a deletion record of the tombstone log is damaged",
                    ));
                }
            }
        }
        if have == 0 {
            if let Some(o) = out.as_mut() {
                *o = false;
            }
            return Ok(());
        }
        if have != want {
            return Err(invariant_err(
                "sift: a deletion record of the tombstone log is cut short",
            ));
        }
        sift_dv_decode(slots.as_ptr(), have as u32, r);
        if let Some(o) = out.as_mut() {
            *o = true;
        }
        Ok(())
    }
}
