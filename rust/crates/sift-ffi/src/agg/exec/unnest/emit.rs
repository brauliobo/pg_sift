//! Thin FFI bridges from `src/agg/unnest/pairs_host.c` to `#![forbid(unsafe_code)]`
//! `sift_agg_exec::unnest_emit`.

use core::ffi::{c_int, c_void};
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::unnest_emit::{
    ArithErr, ChunkStep, UNNEST_GATHER_NONE, UNNEST_VEC_DATUM, UNNEST_VEC_STRVIEW, UnnestPairBuf,
    drive_unnest_chunk, eval_arith_pairs, unnest_count_keep_bits, unnest_derive_clear,
    unnest_prep_cells_sel, unnest_propagate_derive_on, unnest_slot_holds, unnest_slot_raising,
};
use sift_vec::VEC_WORDS;

use crate::agg::exec::abi::vec::{CSiftBatchSel, CSiftStrView, CSiftVec};
use crate::agg::exec::common::set_err;
use crate::agg::exec::common::{make_strview, opt_slice};

/// Evaluates `SVD_ARITH` stack-machine bytecode for `m` rows (`sift_un_emit_arith_pairs`).
///
/// # Safety
/// All pointer arrays must cover `nin`/`m`/`VEC_WORDS` entries.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_emit_arith_pairs(
    m: u32,
    obs_mask: *const u64,
    cval: *const i64,
    kconst: f64,
    nin: c_int,
    in_vecs: *const *const CSiftVec,
    in_f64: *const bool,
    out_data: *mut f64,
    out_valid: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let m_u = m as usize;
    let nin_u = nin.max(0) as usize;
    // SAFETY: caller guarantees valid slices for `obs_mask`, `cval`, `in_vecs`, `in_f64`, and outputs.
    let (obs_s, cval_s, f64_s, all_v, valid_s, f64_d, i64_d, out_d, out_v) = unsafe {
        let words = m_u.div_ceil(64);
        let obs_s = slice::from_raw_parts(obs_mask, words);
        let cval_s = slice::from_raw_parts(cval, 4);
        let f64_s = slice::from_raw_parts(in_f64, nin_u);
        let vecs = slice::from_raw_parts(in_vecs, nin_u);
        let mut all_v = [false; 16];
        let mut valid_s: [Option<&[u64]>; 16] = [None; 16];
        let mut f64_d: [Option<&[f64]>; 16] = [None; 16];
        let mut i64_d: [Option<&[i64]>; 16] = [None; 16];
        for c in 0..nin_u {
            let v = &*vecs[c];
            all_v[c] = v.all_valid;
            if !v.all_valid && !v.valid.is_null() {
                valid_s[c] = Some(slice::from_raw_parts(v.valid, words));
            }
            if f64_s[c] {
                f64_d[c] = Some(slice::from_raw_parts(v.data.cast::<f64>(), m_u));
            } else {
                i64_d[c] = Some(slice::from_raw_parts(v.data.cast::<i64>(), m_u));
            }
        }
        (
            obs_s,
            cval_s,
            f64_s,
            all_v,
            valid_s,
            f64_d,
            i64_d,
            slice::from_raw_parts_mut(out_data, m_u),
            slice::from_raw_parts_mut(out_valid, VEC_WORDS),
        )
    };
    match eval_arith_pairs(
        m_u,
        obs_s,
        cval_s,
        kconst,
        f64_s,
        &all_v[..nin_u],
        &valid_s[..nin_u],
        &f64_d[..nin_u],
        &i64_d[..nin_u],
        out_d,
        out_v,
    ) {
        Ok(()) => SiftStatus::Ok,
        Err(ArithErr::Overflow) => {
            set_err(err, SiftStatus::ErrRange, "value out of range: overflow");
            SiftStatus::ErrRange
        }
        Err(ArithErr::Underflow) => {
            set_err(err, SiftStatus::ErrRange, "value out of range: underflow");
            SiftStatus::ErrRange
        }
    }
}

/// Finds the first raising column read by `slot` (`slot_raising` in `pairs_host.c`).
///
/// # Safety
/// `nin[..nderive]`, `ins[..nderive]`, and `read_ptrs[..ncols + 1]` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_slot_raising(
    ncols: c_int,
    nel: c_int,
    nderive: c_int,
    late_elem_mask: u64,
    has_late_elem: bool,
    nin: *const c_int,
    ins: *const *const c_int,
    read_ptrs: *const *const c_void,
    slot: c_int,
) -> c_int {
    let nc = ncols.max(0) as usize;
    let nd = nderive.max(0) as usize;
    let mut read_err = [false; 129];
    let mut d_ins: [&[i32]; 64] = [&[]; 64];
    // SAFETY: caller guarantees `read_ptrs[..nc+1]`, `nin[..nd]`, and `ins[..nd]` are valid.
    unsafe {
        if !read_ptrs.is_null() {
            let rps = slice::from_raw_parts(read_ptrs, (nc + 1).min(read_err.len()));
            for (dst, &p) in read_err.iter_mut().zip(rps.iter()) {
                *dst = !p.is_null();
            }
        }
        if nd > 0 && !nin.is_null() && !ins.is_null() {
            let nins = slice::from_raw_parts(nin, nd);
            let inps = slice::from_raw_parts(ins, nd);
            for k in 0..nd {
                let len = nins[k].max(0) as usize;
                if len > 0 && !inps[k].is_null() {
                    d_ins[k] = slice::from_raw_parts(inps[k], len);
                }
            }
        }
    }
    unnest_slot_raising(
        nc,
        nel.max(0) as usize,
        late_elem_mask,
        has_late_elem,
        &d_ins[..nd],
        &read_err[..nc + 1],
        slot,
    )
}

/// Checks `slot_holds` predicate for late-pair gating.
///
/// # Safety
/// `on` must cover `below` readable `bool` entries when `below > 0`.
pub(crate) unsafe fn sift_rs_un_slot_holds(
    ncols: c_int,
    nel: c_int,
    late_elem_mask: u64,
    on: *const bool,
    slot: c_int,
    below: c_int,
) -> bool {
    let on_s = if below <= 0 || on.is_null() {
        &[]
    } else {
        // SAFETY: `on` covers `below` entries.
        unsafe { slice::from_raw_parts(on, below as usize) }
    };
    unnest_slot_holds(
        ncols.max(0) as usize,
        nel.max(0) as usize,
        late_elem_mask,
        on_s,
        slot,
        below,
    )
}

/// Clears `on[k]` for derivations reading raising columns (`sift_un_derive_clear`).
///
/// # Safety
/// `nin[..nderive]`, `ins[..nderive]`, `read_ptrs[..ncols + 1]`, and `on[..nderive]` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_derive_clear(
    ncols: c_int,
    nel: c_int,
    nderive: c_int,
    late_elem_mask: u64,
    has_late_elem: bool,
    nin: *const c_int,
    ins: *const *const c_int,
    read_ptrs: *const *const c_void,
    on: *mut bool,
) {
    let nc = ncols.max(0) as usize;
    let nd = nderive.max(0) as usize;
    if nd == 0 || on.is_null() {
        return;
    }
    let mut read_err = [false; 129];
    let mut d_ins: [&[i32]; 64] = [&[]; 64];
    // SAFETY: caller guarantees valid slices for `read_ptrs`, `nin`, `ins`, and `on`.
    let on_s = unsafe {
        if !read_ptrs.is_null() {
            let rps = slice::from_raw_parts(read_ptrs, (nc + 1).min(read_err.len()));
            for (dst, &p) in read_err.iter_mut().zip(rps.iter()) {
                *dst = !p.is_null();
            }
        }
        let nins = slice::from_raw_parts(nin, nd);
        let inps = slice::from_raw_parts(ins, nd);
        for k in 0..nd {
            let len = nins[k].max(0) as usize;
            if len > 0 && !inps[k].is_null() {
                d_ins[k] = slice::from_raw_parts(inps[k], len);
            }
        }
        slice::from_raw_parts_mut(on, nd)
    };
    unnest_derive_clear(
        nc,
        nel.max(0) as usize,
        late_elem_mask,
        has_late_elem,
        &d_ins[..nd],
        &read_err[..nc + 1],
        on_s,
    );
}

/// Propagates `on[k]` backwards through derive dependencies (`sift_un_late_row_gate`).
///
/// # Safety
/// `nin[..nderive]`, `ins[..nderive]`, and `on[..nderive]` must be valid.
pub(crate) unsafe fn sift_rs_un_propagate_derive_on(
    ncols: c_int,
    nel: c_int,
    nderive: c_int,
    nin: *const c_int,
    ins: *const *const c_int,
    on: *mut bool,
) {
    let nd = nderive.max(0) as usize;
    if nd == 0 || on.is_null() {
        return;
    }
    let mut d_ins: [&[i32]; 64] = [&[]; 64];
    // SAFETY: caller guarantees valid slices for `nin`, `ins`, and `on`.
    let on_s = unsafe {
        let nins = slice::from_raw_parts(nin, nd);
        let inps = slice::from_raw_parts(ins, nd);
        for k in 0..nd {
            let len = nins[k].max(0) as usize;
            if len > 0 && !inps[k].is_null() {
                d_ins[k] = slice::from_raw_parts(inps[k], len);
            }
        }
        slice::from_raw_parts_mut(on, nd)
    };
    unnest_propagate_derive_on(
        ncols.max(0) as usize,
        nel.max(0) as usize,
        &d_ins[..nd],
        on_s,
    );
}

/// Prepares `eidx[0..m]` and `bs` mask/active counts for `sift_un_emit_cells`.
///
/// # Safety
/// `keep[..ceil(m/64)]`, `eidx[..m]`, and `bs` must be valid.
pub(crate) unsafe fn sift_rs_un_prep_cells_sel(
    m: u32,
    keep: *const u64,
    eidx: *mut u32,
    bs: *mut CSiftBatchSel,
) {
    let m_u = m as usize;
    let words = m_u.div_ceil(64);
    // SAFETY: caller guarantees valid `keep`, `eidx`, and `bs`.
    let (keep_s, eidx_s, bs_ref) = unsafe {
        (
            if words == 0 {
                &[]
            } else {
                slice::from_raw_parts(keep, words)
            },
            if m_u == 0 {
                &mut []
            } else {
                slice::from_raw_parts_mut(eidx, m_u)
            },
            &mut *bs,
        )
    };
    let n_active = unnest_prep_cells_sel(m_u, keep_s, eidx_s, &mut bs_ref.mask);
    bs_ref.n_raw = m as u16;
    bs_ref.n_active = n_active;
    bs_ref.all_active = usize::from(n_active) == m_u;
    bs_ref.has_sel = false;
}

type FlushPairsFn = unsafe extern "C" fn(*mut c_void, u32, *mut SiftErrBuf) -> SiftStatus;
type LatePairFn = unsafe extern "C" fn(*mut c_void, u32, *mut SiftErrBuf) -> SiftStatus;

/// Drives `sift_un_emit_chunk` through safe Rust, invoking `SIFT_HOST_TRY`-wrapped C callbacks.
///
/// # Safety
/// `pidx`/`eidx` cover `batch_cap`; `keep` (when non-null) covers `ceil(nel/64)`;
/// `late` (when non-null) covers `nel`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_emit_chunk(
    nel: u32,
    row: u32,
    batch_cap: u32,
    keep: *const u64,
    late: *const *const c_void,
    pidx: *mut u32,
    eidx: *mut u32,
    ctx: *mut c_void,
    flush_fn: FlushPairsFn,
    late_fn: LatePairFn,
    count_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let nel_u = nel as usize;
    let cap_u = batch_cap as usize;
    let words = nel_u.div_ceil(64);
    // SAFETY: caller guarantees valid slices for `keep`, `late`, `pidx`, and `eidx`.
    let (keep_s, late_flags, pidx_s, eidx_s) = unsafe {
        let keep_s = (!keep.is_null() && words > 0).then(|| slice::from_raw_parts(keep, words));
        let late_flags: Option<Vec<bool>> = if !late.is_null() && nel_u > 0 {
            Some(
                slice::from_raw_parts(late, nel_u)
                    .iter()
                    .map(|p| !p.is_null())
                    .collect(),
            )
        } else {
            None
        };
        (
            keep_s,
            late_flags,
            slice::from_raw_parts_mut(pidx, cap_u),
            slice::from_raw_parts_mut(eidx, cap_u),
        )
    };
    let mut err_st = SiftStatus::Ok;
    let cnt = drive_unnest_chunk(
        nel_u,
        row,
        cap_u,
        keep_s,
        late_flags.as_deref(),
        pidx_s,
        eidx_s,
        |step| {
            if !err_st.is_ok() {
                return;
            }
            // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C callback.
            err_st = unsafe {
                match step {
                    ChunkStep::FlushPairs(m) => flush_fn(ctx, m, err),
                    ChunkStep::LatePair(k) => late_fn(ctx, k, err),
                }
            };
        },
    );
    if !err_st.is_ok() {
        return err_st;
    }
    if !count_out.is_null() {
        // SAFETY: `count_out` is writable.
        unsafe { *count_out = cnt };
    }
    SiftStatus::Ok
}

type PairDatumCopyFn =
    unsafe extern "C" fn(*mut c_void, c_int, u64, *mut u64, *mut SiftErrBuf) -> SiftStatus;
type PairFlushFn = unsafe extern "C" fn(
    *mut c_void,
    *const u32,
    *const u32,
    *const CSiftVec,
    u32,
    *mut SiftErrBuf,
) -> SiftStatus;
type PairLateFn = unsafe extern "C" fn(*mut c_void, u32, *mut SiftErrBuf) -> SiftStatus;

/// Allocates a Rust-owned `UnnestPairBuf`.
///
/// # Safety
/// All arrays must cover `nel` readable elements.
pub(crate) unsafe fn sift_rs_un_pair_buf_new(
    nel: c_int,
    types: *const u32,
    widths: *const usize,
    typids: *const u32,
    typlen: *const i16,
    typbyval: *const bool,
) -> *mut c_void {
    let n = nel.max(0) as usize;
    // SAFETY: caller guarantees `n` readable entries per slice.
    let (ts, ws, tids, tl, tbv) = unsafe {
        (
            opt_slice(types, n),
            opt_slice(widths, n),
            opt_slice(typids, n),
            opt_slice(typlen, n),
            opt_slice(typbyval, n),
        )
    };
    Box::into_raw(Box::new(UnnestPairBuf::new(ts, ws, tids, tl, tbv))).cast()
}

/// Drops a Rust-owned `UnnestPairBuf`.
///
/// # Safety
/// `p` must be null or returned by `sift_rs_un_pair_buf_new`.
pub(crate) unsafe extern "C" fn sift_rs_un_pair_buf_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was allocated by `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<UnnestPairBuf>()) });
    }
}

unsafe fn flush_pair_buf_inner(
    buf: &mut UnnestPairBuf,
    cb_ctx: *mut c_void,
    flush_fn: PairFlushFn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if buf.n == 0 {
        return SiftStatus::Ok;
    }
    let m = buf.n;
    let nel = buf.nel;
    let mut vecs = [CSiftVec {
        data: core::ptr::null_mut(),
        valid: core::ptr::null_mut(),
        sel: core::ptr::null_mut(),
        len: 0,
        all_valid: false,
        dense: true,
        r#type: 0,
        scale: 0,
        dict: core::ptr::null(),
        nan: core::ptr::null(),
        typid: 0,
        typlen: 0,
        typbyval: false,
    }; 16];
    for (c, vec) in vecs.iter_mut().enumerate().take(nel) {
        if buf.types[c] == UNNEST_VEC_STRVIEW {
            // SAFETY: `buf.data[c]` is sized for `UNNEST_PAIR_BATCH * 16` bytes.
            let dst = unsafe {
                slice::from_raw_parts_mut(buf.data[c].as_mut_ptr().cast::<CSiftStrView>(), m)
            };
            for (r, slot) in dst.iter_mut().enumerate() {
                if ((buf.valid[c][r >> 6] >> (r & 63)) & 1) != 0 {
                    *slot = make_strview(buf.str_bytes(c, r));
                }
            }
        }
        *vec = CSiftVec {
            data: buf.data[c].as_mut_ptr().cast(),
            valid: buf.valid[c].as_mut_ptr(),
            sel: core::ptr::null_mut(),
            len: m as u16,
            all_valid: false,
            dense: true,
            r#type: buf.types[c],
            scale: 0,
            dict: core::ptr::null(),
            nan: core::ptr::null(),
            typid: if buf.types[c] == UNNEST_VEC_DATUM {
                buf.typids[c]
            } else {
                0
            },
            typlen: buf.typlen[c],
            typbyval: buf.typbyval[c],
        };
    }
    // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `emit_pairs` trampoline.
    let st = unsafe {
        flush_fn(
            cb_ctx,
            buf.pidx.as_ptr(),
            buf.eidx.as_ptr(),
            vecs.as_ptr(),
            m as u32,
            err,
        )
    };
    buf.clear();
    st
}

#[allow(clippy::too_many_arguments)]
unsafe fn push_pair_buf_inner(
    buf: &mut UnnestPairBuf,
    ev: *const CSiftVec,
    row: u32,
    k: u32,
    cb_ctx: *mut c_void,
    flush_fn: PairFlushFn,
    copy_fn: PairDatumCopyFn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if buf.is_full() {
        // SAFETY: flushes full buffer via `SIFT_HOST_TRY`-wrapped C callback.
        let st = unsafe { flush_pair_buf_inner(buf, cb_ctx, flush_fn, err) };
        if !st.is_ok() {
            return st;
        }
    }
    if k == UNNEST_GATHER_NONE {
        buf.push_none(row);
        return SiftStatus::Ok;
    }
    let nel = buf.nel;
    let ku = k as usize;
    // SAFETY: `ev` covers `nel` readable `CSiftVec`s.
    let evs = unsafe { slice::from_raw_parts(ev, nel) };
    let mut col_valid = [false; 16];
    let mut copied_datums = [[0u8; 8]; 16];
    let mut copied_mask = 0u32;
    let mut raw_cells = [&[][..]; 16];
    let mut str_slices = [&[][..]; 16];
    for c in 0..nel {
        let src = &evs[c];
        // SAFETY: `src.valid` covers `(ku >> 6) + 1` words when non-null.
        let v = src.all_valid
            || (!src.valid.is_null()
                && ((unsafe { *src.valid.add(ku >> 6) } >> (ku & 63)) & 1) != 0);
        if !v {
            continue;
        }
        col_valid[c] = true;
        if buf.types[c] == UNNEST_VEC_STRVIEW {
            // SAFETY: `src.data` holds `CSiftStrView` elements.
            let sv = unsafe { &*src.data.cast::<CSiftStrView>().add(ku) };
            // SAFETY: `sv` is valid per caller batch contract.
            str_slices[c] = unsafe { sv.as_bytes() };
        } else if buf.types[c] == UNNEST_VEC_DATUM && !buf.typbyval[c] {
            // SAFETY: `src.data` holds `u64` Datums.
            let orig = unsafe { *src.data.cast::<u64>().add(ku) };
            let mut cp = 0u64;
            // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `datumCopy` trampoline.
            let st = unsafe { copy_fn(cb_ctx, c as c_int, orig, &mut cp, err) };
            if !st.is_ok() {
                return st;
            }
            copied_datums[c] = cp.to_ne_bytes();
            copied_mask |= 1u32 << c;
        } else {
            let w = buf.widths[c];
            // SAFETY: `src.data` holds elements of width `w`.
            raw_cells[c] = unsafe { slice::from_raw_parts(src.data.cast::<u8>().add(ku * w), w) };
        }
    }
    for c in 0..nel {
        if ((copied_mask >> c) & 1) != 0 {
            raw_cells[c] = &copied_datums[c];
        }
    }
    buf.push_row(
        row,
        &col_valid[..nel],
        &raw_cells[..nel],
        &str_slices[..nel],
    );
    SiftStatus::Ok
}

/// Flushes buffered cross-row pairs via `flush_fn`.
///
/// # Safety
/// `p`, `flush_fn`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_un_pair_buf_flush(
    p: *mut c_void,
    cb_ctx: *mut c_void,
    flush_fn: PairFlushFn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if p.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `p` is a valid `UnnestPairBuf`.
    unsafe { flush_pair_buf_inner(&mut *p.cast::<UnnestPairBuf>(), cb_ctx, flush_fn, err) }
}

/// Pushes one `(row, k)` pair into `UnnestPairBuf`, auto-flushing when full.
///
/// # Safety
/// `p`, `ev` (when `k != SIFT_GATHER_NONE`), callbacks, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_pair_buf_push(
    p: *mut c_void,
    ev: *const CSiftVec,
    row: u32,
    k: u32,
    cb_ctx: *mut c_void,
    flush_fn: PairFlushFn,
    copy_fn: PairDatumCopyFn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is a valid `UnnestPairBuf`.
    unsafe {
        push_pair_buf_inner(
            &mut *p.cast::<UnnestPairBuf>(),
            ev,
            row,
            k,
            cb_ctx,
            flush_fn,
            copy_fn,
            err,
        )
    }
}

/// Drives `sift_un_emit_chunk_batched` over `0..nel`, flushing before late-error elements.
///
/// # Safety
/// All pointers must cover their declared lengths.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_emit_chunk_batched(
    p: *mut c_void,
    ev: *const CSiftVec,
    keep: *const u64,
    nel: u32,
    row: u32,
    late: *const *const c_void,
    cb_ctx: *mut c_void,
    flush_fn: PairFlushFn,
    copy_fn: PairDatumCopyFn,
    late_fn: PairLateFn,
    count_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let nel_u = nel as usize;
    let words = nel_u.div_ceil(64);
    // SAFETY: `p`, `keep`, and `late` cover their declared lengths.
    let (buf, keep_s, late_s) = unsafe {
        (
            &mut *p.cast::<UnnestPairBuf>(),
            (!keep.is_null() && words > 0).then(|| slice::from_raw_parts(keep, words)),
            (!late.is_null() && nel_u > 0).then(|| slice::from_raw_parts(late, nel_u)),
        )
    };
    for k in 0..nel_u {
        if late_s.is_some_and(|l| !l[k].is_null()) {
            // SAFETY: flushes via `SIFT_HOST_TRY`-wrapped C trampoline.
            let st = unsafe { flush_pair_buf_inner(buf, cb_ctx, flush_fn, err) };
            if !st.is_ok() {
                return st;
            }
            // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `emit_late_pair` trampoline.
            let st2 = unsafe { late_fn(cb_ctx, k as u32, err) };
            if !st2.is_ok() {
                return st2;
            }
        } else if keep_s.is_none_or(|b| ((b[k >> 6] >> (k & 63)) & 1) != 0) {
            // SAFETY: pushes into `buf` with `SIFT_HOST_TRY`-wrapped callbacks.
            let st = unsafe {
                push_pair_buf_inner(buf, ev, row, k as u32, cb_ctx, flush_fn, copy_fn, err)
            };
            if !st.is_ok() {
                return st;
            }
        }
    }
    if !count_out.is_null() {
        // SAFETY: `count_out` is writable.
        unsafe { *count_out = unnest_count_keep_bits(keep_s, nel_u) };
    }
    SiftStatus::Ok
}
