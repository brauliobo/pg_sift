//! Thin FFI boundary for `src/agg/win/par.c` backed by `#![forbid(unsafe_code)]`
//! `sift_agg_exec::win::regroup::WinRegroup`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::win::regroup::{
    CELL_VALUE, RegroupOrdKey, VEC_STRVIEW, WinRegroup, regroup_fits, regroup_type_ok,
    seal_cell_states,
};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg::exec::abi::vec::{CSiftStrView, CSiftVec};
use crate::agg::exec::common::make_strview;

/// C-ABI order key descriptor passed from `src/agg/win/par.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRegroupOrdKey {
    pub slot: c_int,
    pub desc: bool,
    pub nulls_first: bool,
    pub non_c_coll: bool,
}

type CmpStrFn = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    *const u8,
    u32,
    *const u8,
    u32,
    *mut c_int,
    *mut SiftErrBuf,
) -> SiftStatus;
type CmpDatumFn =
    unsafe extern "C" fn(*mut c_void, c_int, u64, u64, *mut c_int, *mut SiftErrBuf) -> SiftStatus;
type DatumSizeFn =
    unsafe extern "C" fn(*mut c_void, c_int, u64, *mut u64, *mut SiftErrBuf) -> SiftStatus;
type SpillPutRowFn = unsafe extern "C" fn(
    *mut c_void,
    u64,
    *const u8,
    *const *const c_char,
    *mut SiftErrBuf,
) -> SiftStatus;

/// Checks whether a vector type is supported by partition regrouping.
pub(crate) fn sift_rs_win_rg_type_ok(t: u32) -> bool {
    regroup_type_ok(t)
}

/// Evaluates `sift_win_regroup_fits` memory-fit heuristic.
///
/// # Safety
/// `types` must cover `ncols` readable `u32` entries when `ncols > 0`.
pub(crate) unsafe fn sift_rs_win_rg_fits(
    types: *const u32,
    ncols: c_int,
    n_part: c_int,
    rows: f64,
    groups: f64,
    keep: u64,
    max_bytes: u64,
) -> bool {
    if ncols < 0 || (ncols > 0 && types.is_null()) {
        return false;
    }
    let ts = if ncols == 0 {
        &[]
    } else {
        // SAFETY: `types` covers `ncols` elements.
        unsafe { slice::from_raw_parts(types, ncols as usize) }
    };
    regroup_fits(ts, n_part.max(0) as usize, rows, groups, keep, max_bytes)
}

/// Creates a Rust-owned `WinRegroup` handle.
///
/// # Safety
/// `types[..ncols]` and `ord[..n_ord]` must be valid readable arrays.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_win_rg_new(
    types: *const u32,
    ncols: c_int,
    n_part: c_int,
    ord: *const CRegroupOrdKey,
    n_ord: c_int,
    keep: u64,
    max_bytes: u64,
    max_rows_limit: u64,
    max_groups_limit: u64,
) -> *mut c_void {
    // SAFETY: caller guarantees `types` and `ord` cover `ncols` and `n_ord`.
    let (ts, ords) = unsafe {
        let ts = if ncols <= 0 || types.is_null() {
            Vec::new()
        } else {
            slice::from_raw_parts(types, ncols as usize).to_vec()
        };
        let ords = if n_ord <= 0 || ord.is_null() {
            Vec::new()
        } else {
            slice::from_raw_parts(ord, n_ord as usize)
                .iter()
                .map(|o| RegroupOrdKey {
                    slot: o.slot as usize,
                    desc: o.desc,
                    nulls_first: o.nulls_first,
                    non_c_coll: o.non_c_coll,
                })
                .collect()
        };
        (ts, ords)
    };
    let rg = WinRegroup::new(
        ts,
        n_part.max(0) as usize,
        ords,
        keep,
        max_bytes,
        max_rows_limit as usize,
        max_groups_limit as usize,
    );
    Box::into_raw(Box::new(rg)).cast()
}

/// Drops a Rust-owned `WinRegroup` handle.
///
/// # Safety
/// `p` must be null or returned by `sift_rs_win_rg_new`.
pub(crate) unsafe extern "C" fn sift_rs_win_rg_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<WinRegroup>()) });
    }
}

/// Checks if another row fits; if not and `keep > 0`, runs `keep_best` pruning.
/// Sets `*fits_out = true` if the row can be stored in memory, `false` if caller must spill.
///
/// # Safety
/// `p`, `fits_out`, and `err` must be valid pointers.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_win_rg_ensure_room(
    p: *mut c_void,
    genkey_bytes: u64,
    cb_arg: *mut c_void,
    cmp_str: Option<CmpStrFn>,
    cmp_datum: Option<CmpDatumFn>,
    datum_size: Option<DatumSizeFn>,
    fits_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is a valid `WinRegroup` handle.
    let rg = unsafe { &mut *p.cast::<WinRegroup>() };
    if rg.has_row_room(genkey_bytes) {
        if !fits_out.is_null() {
            // SAFETY: `fits_out` is writable.
            unsafe { *fits_out = true };
        }
        return SiftStatus::Ok;
    }
    let res = rg.keep_best(
        genkey_bytes,
        |ord_k, a, b| {
            let Some(f) = cmp_str else { return Ok(0) };
            let mut out = 0i32;
            // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `varstr_cmp` trampoline.
            let st = unsafe {
                f(
                    cb_arg,
                    ord_k as c_int,
                    a.as_ptr(),
                    a.len() as u32,
                    b.as_ptr(),
                    b.len() as u32,
                    &mut out,
                    err,
                )
            };
            if st.is_ok() { Ok(out) } else { Err(st) }
        },
        |ord_k, a, b| {
            let Some(f) = cmp_datum else { return Ok(0) };
            let mut out = 0i32;
            // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `FunctionCall2Coll` trampoline.
            let st = unsafe { f(cb_arg, ord_k as c_int, a, b, &mut out, err) };
            if st.is_ok() { Ok(out) } else { Err(st) }
        },
        |col, d| {
            let Some(f) = datum_size else { return Ok(0) };
            let mut out = 0u64;
            // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `datumGetSize` trampoline.
            let st = unsafe { f(cb_arg, col as c_int, d, &mut out, err) };
            if st.is_ok() { Ok(out) } else { Err(st) }
        },
    );
    match res {
        Ok(fits) => {
            if !fits_out.is_null() {
                // SAFETY: `fits_out` is writable.
                unsafe { *fits_out = fits };
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// Interns `(key, nulls)` into partition table and appends row cells from `cols`.
/// Returns `true` on success, `false` if adding a new partition exceeded limits (must spill).
///
/// # Safety
/// All pointers must be valid for `n_part` / `ncols` elements.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_win_rg_push_row(
    p: *mut c_void,
    tag: u64,
    key: *const i64,
    nulls: *const bool,
    genkey_bytes: u64,
    states: *const u8,
    cells: *const *const u8,
    extra_datum_bytes: u64,
) -> bool {
    // SAFETY: `p`, `key`, `nulls`, `states`, and `cells` cover their declared lengths.
    let (rg, key_s, nulls_s, states_s, cells_s) = unsafe {
        let rg = &mut *p.cast::<WinRegroup>();
        let n_part = rg.n_part;
        let ncols = rg.ncols;
        (
            rg,
            slice::from_raw_parts(key, n_part),
            slice::from_raw_parts(nulls, n_part),
            slice::from_raw_parts(states, ncols),
            slice::from_raw_parts(cells, ncols),
        )
    };
    let Some(gid) = rg.group_of(key_s, nulls_s, genkey_bytes) else {
        return false;
    };
    let mut raw_cells = [&[][..]; 64];
    let mut str_slices = [&[][..]; 64];
    let nc = rg.ncols;
    // SAFETY: `cells_s[c]` points to valid cell bytes (`CSiftStrView` for `VEC_STRVIEW`).
    unsafe {
        for c in 0..nc {
            if states_s[c] != CELL_VALUE {
                continue;
            }
            if rg.types[c] == VEC_STRVIEW {
                let sv = &*cells_s[c].cast::<CSiftStrView>();
                str_slices[c] = sv.as_bytes();
            } else {
                raw_cells[c] = slice::from_raw_parts(cells_s[c], rg.esz[c]);
            }
        }
    }
    rg.push_row(
        tag,
        gid,
        states_s,
        &raw_cells[..nc],
        &str_slices[..nc],
        extra_datum_bytes,
    );
    true
}

/// Drains all buffered rows to `put_fn` for spilling and clears in-memory storage.
///
/// # Safety
/// `p` must be a valid `WinRegroup` handle; `put_fn` must be valid.
pub(crate) unsafe fn sift_rs_win_rg_drain_to_spill(
    p: *mut c_void,
    put_ctx: *mut c_void,
    put_fn: SpillPutRowFn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is a valid `WinRegroup` handle.
    let rg = unsafe { &mut *p.cast::<WinRegroup>() };
    let nc = rg.ncols;
    let n = rg.nrows();
    let mut states = [0u8; 64];
    let mut svs = [CSiftStrView::empty(); 64];
    let mut ptrs = [ptr::null::<c_char>(); 64];

    for i in 0..n {
        for c in 0..nc {
            states[c] = rg.valid[c][i];
            if rg.types[c] == VEC_STRVIEW {
                svs[c] = if states[c] == CELL_VALUE {
                    make_strview(rg.str_bytes_at(c, i))
                } else {
                    CSiftStrView::empty()
                };
                ptrs[c] = ptr::from_ref(&svs[c]).cast::<c_char>();
            } else {
                ptrs[c] = rg.raw_cell_at(c, i).as_ptr().cast::<c_char>();
            }
        }
        // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `sift_win_spill_put` trampoline.
        let st = unsafe { put_fn(put_ctx, rg.tags[i], states.as_ptr(), ptrs.as_ptr(), err) };
        if !st.is_ok() {
            return st;
        }
    }
    rg.clear_for_spill();
    SiftStatus::Ok
}

/// Sorts buffered rows by partition ID for sequential emission.
///
/// # Safety
/// `p` must be a valid `WinRegroup` handle.
pub(crate) unsafe fn sift_rs_win_rg_sort_rows(p: *mut c_void) {
    // SAFETY: `p` is a valid `WinRegroup` handle.
    unsafe { (*p.cast::<WinRegroup>()).sort_by_partition() };
}

/// Emits the next `<= VEC_LEN` memory-buffered rows into caller-owned batch buffers.
///
/// # Safety
/// All output buffers must cover `ncols` columns and `VEC_LEN` rows.
pub(crate) unsafe fn sift_rs_win_rg_memory_batch(
    p: *mut c_void,
    obuf: *const *mut u8,
    ostate: *const *mut u8,
    opart: *mut i64,
    otag: *mut u64,
) -> u32 {
    // SAFETY: `p` and output arrays are valid per caller contract.
    let rg = unsafe { &mut *p.cast::<WinRegroup>() };
    let rem = rg.nrows().saturating_sub(rg.pos);
    let m = rem.min(VEC_LEN);
    if m == 0 {
        return 0;
    }
    let nc = rg.ncols;
    let pos0 = rg.pos;
    // SAFETY: writes `m` elements into `obuf[c]`, `ostate[c]`, `opart`, and `otag`.
    unsafe {
        let obufs = slice::from_raw_parts(obuf, nc);
        let ostates = slice::from_raw_parts(ostate, nc);
        let opart_s = slice::from_raw_parts_mut(opart, m);
        let otag_s = slice::from_raw_parts_mut(otag, m);
        for c in 0..nc {
            let esz = rg.esz[c];
            let st_dst = slice::from_raw_parts_mut(ostates[c], m);
            if rg.types[c] == VEC_STRVIEW {
                let sv_dst = slice::from_raw_parts_mut(obufs[c].cast::<CSiftStrView>(), m);
                for i in 0..m {
                    let row = rg.order[pos0 + i] as usize;
                    let st = rg.valid[c][row];
                    st_dst[i] = st;
                    sv_dst[i] = if st == CELL_VALUE {
                        make_strview(rg.str_bytes_at(c, row))
                    } else {
                        CSiftStrView::empty()
                    };
                }
            } else {
                let dst = slice::from_raw_parts_mut(obufs[c], m * esz);
                for i in 0..m {
                    let row = rg.order[pos0 + i] as usize;
                    st_dst[i] = rg.valid[c][row];
                    dst[i * esz..(i + 1) * esz].copy_from_slice(rg.raw_cell_at(c, row));
                }
            }
        }
        for i in 0..m {
            let row = rg.order[pos0 + i] as usize;
            opart_s[i] = i64::from(rg.gids[row]);
            otag_s[i] = rg.tags[row];
        }
    }
    rg.pos += m;
    m as u32
}

/// Advances spill-mode partition IDs across `m` rows from `peer_cols[..n_part]`.
///
/// # Safety
/// `p`, `peer_cols[..n_part]` (each covering `m`), and `opart[..m]` must be valid.
pub(crate) unsafe fn sift_rs_win_rg_spill_peers(
    p: *mut c_void,
    peer_cols: *const *const i64,
    m: u32,
    opart: *mut i64,
) {
    let m_u = m as usize;
    if m_u == 0 {
        return;
    }
    // SAFETY: `p`, `peer_cols`, and `opart` cover their declared counts.
    let (rg, opart_s, cols) = unsafe {
        let rg = &mut *p.cast::<WinRegroup>();
        let ptrs = slice::from_raw_parts(peer_cols, rg.n_part);
        let mut cols = [&[][..]; 64];
        for (k, &cp) in ptrs.iter().enumerate() {
            cols[k] = slice::from_raw_parts(cp, m_u);
        }
        (rg, slice::from_raw_parts_mut(opart, m_u), cols)
    };
    let np = rg.n_part;
    rg.advance_spill_peers(&cols[..np], m_u, opart_s);
}

/// Seals `ostate[..m]` into `valid`/`nan` bitmaps and initializes `ovec`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_win_rg_seal_vec(
    data: *mut c_void,
    ostate: *const u8,
    m: u32,
    vtype: u32,
    scale: i16,
    valid_words: *mut u64,
    nan_words: *mut u64,
    out_vec: *mut CSiftVec,
) {
    // SAFETY: caller guarantees valid `ostate[..m]`, `valid_words[..VEC_WORDS]`, `nan_words`, `out_vec`.
    let (states, valid, nan, out) = unsafe {
        (
            slice::from_raw_parts(ostate, m as usize),
            slice::from_raw_parts_mut(valid_words, VEC_WORDS),
            slice::from_raw_parts_mut(nan_words, VEC_WORDS),
            &mut *out_vec,
        )
    };
    let (all_valid, has_nan) = seal_cell_states(states, valid, nan);
    *out = CSiftVec {
        data,
        valid: if all_valid {
            ptr::null_mut()
        } else {
            valid_words
        },
        sel: ptr::null_mut(),
        len: m as u16,
        all_valid,
        dense: true,
        r#type: vtype,
        scale,
        dict: ptr::null(),
        nan: if has_nan { nan_words } else { ptr::null_mut() },
        typid: 0,
        typlen: 0,
        typbyval: false,
    };
}
