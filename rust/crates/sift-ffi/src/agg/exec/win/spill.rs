//! Thin FFI boundary for `src/agg/win/spill.c` backed by `#![forbid(unsafe_code)]`
//! `sift_agg_exec::win::spill_codec::WinSpillCodec`.

use core::ffi::{c_char, c_int, c_void};
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::win::regroup::{CELL_VALUE, VEC_STRVIEW};
use sift_agg_exec::win::spill_codec::{
    INLINE_STR_MAX, SpillKeyKind, WinSpillCodec, spill_key_kind, spill_value_op, spill_value_type,
};

use crate::agg::exec::abi::bridges::sift_rs_win_spill_cmp_fixed;
use crate::agg::exec::abi::vec::CSiftStrView;
use crate::agg::exec::common::opt_slice;

type SerDatumFn = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    u64,
    *mut *const u8,
    *mut usize,
    *mut SiftErrBuf,
) -> SiftStatus;
type RestoreDatumFn = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    *const u8,
    *mut u64,
    *mut usize,
    *mut SiftErrBuf,
) -> SiftStatus;
type AllocStrFn =
    unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut u64, *mut SiftErrBuf) -> SiftStatus;
type KeyEqFn = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    u8,
    u64,
    u64,
    *mut bool,
    *mut SiftErrBuf,
) -> SiftStatus;
type ResetPrevFn = unsafe extern "C" fn(*mut c_void);
type CopyPrevFn =
    unsafe extern "C" fn(*mut c_void, c_int, u8, u64, *mut u64, *mut SiftErrBuf) -> SiftStatus;

/// Classifies `SiftVecType` into `SpillKeyKind` (`0..=5`).
pub(crate) fn sift_rs_win_spill_key_kind(vec_type: u32) -> u8 {
    spill_key_kind(vec_type) as u8
}

/// Maps `(key_kind, datum_ktype)` to PostgreSQL type OID (`value_type`).
pub(crate) fn sift_rs_win_spill_value_type(kind: u8, datum_ktype: u32) -> u32 {
    spill_value_type(kind_from_u8(kind), datum_ktype)
}

/// Maps `(key_kind, desc, klt, kgt)` to PostgreSQL operator OID (`value_op`).
pub(crate) fn sift_rs_win_spill_value_op(kind: u8, desc: bool, klt: u32, kgt: u32) -> u32 {
    spill_value_op(kind_from_u8(kind), desc, klt, kgt)
}

#[inline]
const fn kind_from_u8(k: u8) -> SpillKeyKind {
    match k {
        0 => SpillKeyKind::Int8,
        1 => SpillKeyKind::Float8,
        2 => SpillKeyKind::Text,
        3 => SpillKeyKind::Numeric,
        4 => SpillKeyKind::Datum,
        _ => SpillKeyKind::Bytea,
    }
}

/// Creates a Rust-owned `WinSpillCodec` and reports whether `raw_keys` mode is enabled.
///
/// # Safety
/// All arrays must cover `ncols` / `n_ord` readable elements; `raw_keys_out` must be writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_win_spill_codec_new(
    ncols: c_int,
    types: *const u32,
    esz: *const usize,
    typbyval: *const bool,
    n_ord: c_int,
    ord_slots: *const c_int,
    ord_desc: *const bool,
    ord_nulls_first: *const bool,
    can_raw_keys: bool,
    raw_keys_out: *mut bool,
) -> *mut c_void {
    let nc = ncols.max(0) as usize;
    let no = n_ord.max(0) as usize;
    // SAFETY: caller guarantees slices cover `nc` and `no` elements.
    let codec = unsafe {
        let slots_u: Vec<usize> = opt_slice(ord_slots, no)
            .iter()
            .map(|&s| s.max(0) as usize)
            .collect();
        WinSpillCodec::new(
            opt_slice(types, nc),
            opt_slice(esz, nc),
            opt_slice(typbyval, nc),
            &slots_u,
            opt_slice(ord_desc, no),
            opt_slice(ord_nulls_first, no),
            can_raw_keys,
        )
    };
    if !raw_keys_out.is_null() {
        // SAFETY: `raw_keys_out` is writable.
        unsafe { *raw_keys_out = codec.raw_keys };
    }
    Box::into_raw(Box::new(codec)).cast()
}

/// Drops a Rust-owned `WinSpillCodec`.
///
/// # Safety
/// `p` must be null or returned by `sift_rs_win_spill_codec_new`.
pub(crate) unsafe extern "C" fn sift_rs_win_spill_codec_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was allocated by `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<WinSpillCodec>()) });
    }
}

/// Compares two fixed raw spill rows using cached `ord_is_float`/`ord_desc` metadata.
///
/// # Safety
/// `p` must be a valid `WinSpillCodec`; `a[..alen]` and `b[..blen]` must be readable.
pub(crate) unsafe fn sift_rs_win_spill_codec_cmp(
    p: *const c_void,
    a: *const u8,
    alen: u32,
    ak0: u64,
    b: *const u8,
    blen: u32,
    bk0: u64,
) -> c_int {
    // SAFETY: `p` is valid and `a`/`b` cover `alen`/`blen` bytes.
    let codec = unsafe { &*p.cast::<WinSpillCodec>() };
    // SAFETY: delegates to `sift_rs_win_spill_cmp_fixed` with valid cached metadata slices.
    unsafe {
        sift_rs_win_spill_cmp_fixed(
            a,
            alen,
            ak0,
            b,
            blen,
            bk0,
            codec.ord.len() as c_int,
            codec.ord_is_float.as_ptr(),
            codec.ord_desc.as_ptr(),
        )
    }
}

/// Encodes one row payload into `WinSpillCodec.scratch` and returns `(ptr, len)`.
///
/// # Safety
/// `p`, `states[..ncols]`, `cells[..ncols]`, `out_ptr`, `out_len`, and `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_win_spill_encode(
    p: *mut c_void,
    tag: u64,
    states: *const u8,
    cells: *const *const c_char,
    cb_ctx: *mut c_void,
    ser_datum: SerDatumFn,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is valid and `states`/`cells` cover `ncols` entries.
    let (codec, st_s, cell_ptrs) = unsafe {
        let codec = &mut *p.cast::<WinSpillCodec>();
        let nc = codec.ncols;
        (
            codec,
            slice::from_raw_parts(states, nc),
            slice::from_raw_parts(cells, nc),
        )
    };
    let nc = codec.ncols;
    let mut raw_cells = [&[][..]; 64];
    let mut long_strs = [&[][..]; 64];
    // SAFETY: cell pointers cover `esz[c]` bytes when `st_s[c] == CELL_VALUE`.
    unsafe {
        for c in 0..nc {
            if st_s[c] != CELL_VALUE {
                continue;
            }
            let esz = codec.esz[c];
            raw_cells[c] = slice::from_raw_parts(cell_ptrs[c].cast::<u8>(), esz);
            if codec.types[c] == VEC_STRVIEW {
                let sv = &*cell_ptrs[c].cast::<CSiftStrView>();
                if (sv.len as usize) > INLINE_STR_MAX {
                    long_strs[c] = sv.as_bytes();
                }
            }
        }
    }
    let res = codec.encode_payload(
        tag,
        st_s,
        &raw_cells[..nc],
        &long_strs[..nc],
        |col, d, dst| {
            let (mut dp, mut dl) = (core::ptr::null(), 0usize);
            // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `datumSerialize` trampoline.
            let st = unsafe { ser_datum(cb_ctx, col as c_int, d, &mut dp, &mut dl, err) };
            if !st.is_ok() {
                return Err(st);
            }
            // SAFETY: `dp` covers `dl` serialized bytes.
            dst.extend_from_slice(unsafe { opt_slice(dp, dl) });
            Ok(())
        },
    );
    match res {
        Ok(buf) => {
            // SAFETY: output pointers are writable.
            unsafe {
                *out_ptr = buf.as_ptr();
                *out_len = buf.len();
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// Decodes one row payload at row slot `row_i` of `out_cols[..ncols]` and `out_states[..ncols]`.
///
/// # Safety
/// All pointers must be valid for `ncols` columns and row index `row_i`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_win_spill_decode(
    p: *const c_void,
    payload: *const u8,
    payload_len: usize,
    row_i: u16,
    tag_out: *mut u64,
    out_cols: *const *mut c_char,
    out_states: *const *mut u8,
    cb_ctx: *mut c_void,
    restore_datum: RestoreDatumFn,
    alloc_str: AllocStrFn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is valid; `payload` covers `payload_len` bytes; arrays cover `ncols`.
    let (codec, pbytes, col_ptrs, st_ptrs) = unsafe {
        let codec = &*p.cast::<WinSpillCodec>();
        let nc = codec.ncols;
        (
            codec,
            slice::from_raw_parts(payload, payload_len),
            slice::from_raw_parts(out_cols, nc),
            slice::from_raw_parts(out_states, nc),
        )
    };
    let nc = codec.ncols;
    let ri = usize::from(row_i);
    let mut tag = 0u64;
    let mut row_st = [0u8; 64];
    let mut cell_bufs: Vec<&mut [u8]> = Vec::with_capacity(nc);
    // SAFETY: each `col_ptrs[c]` has room for `(ri + 1) * esz[c]` writable bytes.
    unsafe {
        for (c, &col_p) in col_ptrs.iter().enumerate().take(nc) {
            let esz = codec.esz[c];
            let ptr = col_p.cast::<u8>().add(ri * esz);
            cell_bufs.push(slice::from_raw_parts_mut(ptr, esz));
        }
    }
    let res = codec.decode_payload(
        pbytes,
        &mut tag,
        &mut row_st[..nc],
        &mut cell_bufs,
        |col, rem| {
            let (mut d, mut consumed) = (0u64, 0usize);
            // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `datumRestore` trampoline.
            let st = unsafe {
                restore_datum(
                    cb_ctx,
                    col as c_int,
                    rem.as_ptr(),
                    &mut d,
                    &mut consumed,
                    err,
                )
            };
            if st.is_ok() {
                Ok((d, consumed))
            } else {
                Err(st)
            }
        },
        |_col, sbytes| {
            let mut ptr_u64 = 0u64;
            // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `MemoryContextAlloc` + `memcpy` trampoline.
            let st = unsafe { alloc_str(cb_ctx, sbytes.as_ptr(), sbytes.len(), &mut ptr_u64, err) };
            if st.is_ok() { Ok(ptr_u64) } else { Err(st) }
        },
    );
    match res {
        Ok(()) => {
            // SAFETY: `tag_out` and `st_ptrs[c].add(ri)` are writable.
            unsafe {
                *tag_out = tag;
                for c in 0..nc {
                    *st_ptrs[c].add(ri) = row_st[c];
                }
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// Steps peer-change counters for one output row (`count_changes` in `spill.c`).
///
/// # Safety
/// All arrays must cover `n_ord` entries; `peer_cols[k]` (when non-null) must be writable at `row_i`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_win_spill_step_peers(
    p: *mut c_void,
    row_i: u16,
    codes: *const i16,
    vals: *const u64,
    nulls: *const bool,
    peer_cols: *const *mut i64,
    cb_ctx: *mut c_void,
    key_eq: KeyEqFn,
    reset_prev: ResetPrevFn,
    copy_prev: CopyPrevFn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is valid and slices cover `n_ord`.
    let (codec, codes_s, vals_s, nulls_s, peer_ptrs) = unsafe {
        let codec = &mut *p.cast::<WinSpillCodec>();
        let no = codec.ord.len();
        (
            codec,
            opt_slice(codes, no),
            opt_slice(vals, no),
            opt_slice(nulls, no),
            opt_slice(peer_cols, no),
        )
    };
    let no = codec.ord.len();
    let mut need = [false; 64];
    let mut out_peers = [0i64; 64];
    for k in 0..no {
        need[k] = !peer_ptrs[k].is_null();
    }
    let res = codec.step_peer_changes(
        &need[..no],
        codes_s,
        vals_s,
        nulls_s,
        &mut out_peers[..no],
        |k, kind, a, b| {
            let mut eq = false;
            // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `key_same` trampoline.
            let st = unsafe { key_eq(cb_ctx, k as c_int, kind as u8, a, b, &mut eq, err) };
            if st.is_ok() { Ok(eq) } else { Err(st) }
        },
        || {
            // SAFETY: invokes `MemoryContextReset(sp->prev_cx)` hook.
            unsafe { reset_prev(cb_ctx) };
        },
        |k, kind, val| {
            let mut cp = 0u64;
            // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `datumCopy` trampoline.
            let st = unsafe { copy_prev(cb_ctx, k as c_int, kind as u8, val, &mut cp, err) };
            if st.is_ok() { Ok(cp) } else { Err(st) }
        },
    );
    match res {
        Ok(()) => {
            let ri = usize::from(row_i);
            for k in 0..no {
                if !peer_ptrs[k].is_null() {
                    // SAFETY: `peer_ptrs[k]` is writable at offset `ri`.
                    unsafe { *peer_ptrs[k].add(ri) = out_peers[k] };
                }
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
