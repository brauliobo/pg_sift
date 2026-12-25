//! Thin C-ABI FFI shims for `src/col/f1/build/pg_choices.c`,
//! `src/col/f1/rollup.c` (`sift_col_caps`), and `src/col/f1_engine/{pg_preagg_a.c,pg_preagg_b.c}`,
//! backed by `#![forbid(unsafe_code)]` `sift_f1_col::{choices_logic,cube_logic}`.

use core::ffi::{CStr, c_char, c_int};

use sift_f1_col::choices_logic::{
    ChoiceSummaryItem, after_auto, choice_kind_bit, filter_point_tid_list, format_choices_notice,
    format_col_caps, select_order_minor, split_auto_paths,
};

use crate::guard::{opt_slice, opt_slice_mut};

/// Helper: copies `s` (with trailing NUL) into `dst[..cap]`, returning required bytes (`s.len() + 1`).
///
/// # Safety
/// `dst` must cover `cap` writable bytes when non-null.
unsafe fn write_cstr(s: &str, dst: *mut c_char, cap: usize) -> usize {
    let bytes = s.as_bytes();
    let need = bytes.len() + 1;
    if !dst.is_null() && cap >= need {
        // SAFETY: `dst` covers at least `need` writable bytes.
        let out = unsafe { opt_slice_mut(dst.cast::<u8>(), need) };
        out[..bytes.len()].copy_from_slice(bytes);
        out[bytes.len()] = 0;
    }
    need
}

/// Helper: converts nullable C string pointer to `&str`.
///
/// # Safety
/// `p` must be null or a valid NUL-terminated UTF-8/ASCII C string.
unsafe fn opt_cstr<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: `p` is a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

/// Maps choice kind C string to `SIFT_CHOICE_*` bit.
///
/// # Safety
/// `kind` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ch_kind_bit(kind: *const c_char) -> c_int {
    // SAFETY: `kind` is a valid C string when non-null.
    choice_kind_bit(unsafe { opt_cstr(kind) }.unwrap_or(""))
}

/// Returns pointer offset past `"auto:"` + leading spaces, or `-1` if absent/empty.
///
/// # Safety
/// `opt` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ch_after_auto_off(opt: *const c_char) -> c_int {
    // SAFETY: `opt` is a valid C string when non-null.
    let Some(s) = (unsafe { opt_cstr(opt) }) else {
        return -1;
    };
    match after_auto(s) {
        Some(rest) => (s.len() - rest.len()) as c_int,
        None => -1,
    }
}

/// Splits auto-discovered paths into JSONB paths and array elements (`pg_choices.c:d_paths`).
/// Writes required buffer sizes (`len + 1`) to `js_need_out` and `ar_need_out`.
///
/// # Safety
/// `paths` is a valid C string; output buffers cover their stated capacities when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ch_split_paths(
    paths: *const c_char,
    js_buf: *mut c_char,
    js_cap: usize,
    js_need_out: *mut usize,
    ar_buf: *mut c_char,
    ar_cap: usize,
    ar_need_out: *mut usize,
) {
    // SAFETY: `paths` is a valid C string when non-null.
    let raw = unsafe { opt_cstr(paths) }.unwrap_or("");
    let (js, ar) = split_auto_paths(raw);
    // SAFETY: output buffers and out pointers valid per caller contract.
    unsafe {
        *js_need_out = write_cstr(&js, js_buf, js_cap);
        *ar_need_out = write_cstr(&ar, ar_buf, ar_cap);
    }
}

/// Filters `row_key` out of `point_tid_columns` list (`pg_choices.c:d_point_tid`).
/// Returns required buffer size (`len + 1`).
///
/// # Safety
/// `list` and optional `row_key` are valid C strings; `out` covers `cap` bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ch_filter_point_tid(
    list: *const c_char,
    row_key: *const c_char,
    out: *mut c_char,
    cap: usize,
) -> usize {
    // SAFETY: input strings valid when non-null.
    let (ls, rk) = unsafe { (opt_cstr(list).unwrap_or(""), opt_cstr(row_key)) };
    let shown = filter_point_tid_list(ls, rk);
    // SAFETY: `out` covers `cap` bytes when non-null.
    unsafe { write_cstr(&shown, out, cap) }
}

/// Selects global-order format minor (`pg_choices.c:r3_order_minor`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_ch_order_minor(
    has_seek: bool,
    has_perm: bool,
    has_compact: bool,
    has_ends: bool,
) -> c_int {
    select_order_minor(has_seek, has_perm, has_compact, has_ends)
}

/// Formats `(head, detail)` notice strings for `sift_r3_ch_choices_say`.
/// Returns `true` iff non-action choices exist; writes required sizes (`len + 1`) to `*_need_out`.
///
/// # Safety
/// Arrays cover `n` valid C string pointers; output buffers cover stated capacities.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_ch_format_notice(
    name: *const c_char,
    kind_bits: *const c_int,
    choices: *const *const c_char,
    values: *const *const c_char,
    n: c_int,
    head_buf: *mut c_char,
    head_cap: usize,
    head_need_out: *mut usize,
    detail_buf: *mut c_char,
    detail_cap: usize,
    detail_need_out: *mut usize,
) -> bool {
    let nu = n.max(0) as usize;
    // SAFETY: caller guarantees valid C strings and slices of length `nu`.
    let (nm, kbs, chs, vls) = unsafe {
        (
            opt_cstr(name).unwrap_or(""),
            opt_slice(kind_bits, nu),
            opt_slice(choices, nu),
            opt_slice(values, nu),
        )
    };
    let mut items = Vec::with_capacity(nu);
    for i in 0..nu {
        // SAFETY: each choice/value pointer is a valid C string.
        let (ch, vl) = unsafe {
            (
                opt_cstr(chs[i]).unwrap_or(""),
                opt_cstr(vls[i]).unwrap_or(""),
            )
        };
        items.push(ChoiceSummaryItem {
            kind_bit: kbs[i],
            choice: ch,
            value: vl,
        });
    }
    let Some((head, detail)) = format_choices_notice(nm, &items) else {
        return false;
    };
    // SAFETY: output buffers and out pointers valid per caller contract.
    unsafe {
        *head_need_out = write_cstr(&head, head_buf, head_cap);
        *detail_need_out = write_cstr(&detail, detail_buf, detail_cap);
    }
    true
}

/// Formats `sift_col_caps` report entries as NUL-separated `id\0val\0...\0\0` bytes.
/// Returns required buffer size (`>= 1`).
///
/// # Safety
/// All arrays must be valid for their stated lengths; `out_buf[..out_cap]` writable when non-null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_col_format_caps(
    units: u32,
    sets_units: u32,
    pres_units: u32,
    rows_units: u32,
    fixed: bool,
    keyauto: bool,
    ndims: c_int,
    dim_labels: *const *const c_char,
    with_dim: *const u32,
    ncols: c_int,
    col_labels: *const *const c_char,
    col_pres: *const bool,
    bloom: *const u32,
    no_set: *const u32,
    no_pres: *const u32,
    nrolls: c_int,
    roll_labels: *const *const c_char,
    roll_is_rows: *const bool,
    with_roll: *const u32,
    out_buf: *mut c_char,
    out_cap: usize,
) -> usize {
    let nd = ndims.max(0) as usize;
    let nc = ncols.max(0) as usize;
    let nr = nrolls.max(0) as usize;
    // SAFETY: caller guarantees valid arrays of stated lengths.
    let (dls_p, wd, cls_p, cpr, bl, ns, np, rls_p, rir, wr) = unsafe {
        (
            opt_slice(dim_labels, nd),
            opt_slice(with_dim, nd),
            opt_slice(col_labels, nc),
            opt_slice(col_pres, nc),
            opt_slice(bloom, nc),
            opt_slice(no_set, nc),
            opt_slice(no_pres, nc),
            opt_slice(roll_labels, nr),
            opt_slice(roll_is_rows, nr),
            opt_slice(with_roll, nr),
        )
    };
    let to_strs = |ptrs: &[*const c_char]| -> Vec<&str> {
        ptrs.iter()
            // SAFETY: each label is a valid C string.
            .map(|&p| unsafe { opt_cstr(p) }.unwrap_or(""))
            .collect()
    };
    let (dls, cls, rls) = (to_strs(dls_p), to_strs(cls_p), to_strs(rls_p));
    let pairs = format_col_caps(
        units, sets_units, pres_units, rows_units, fixed, keyauto, &dls, wd, &cls, cpr, bl, ns, np,
        &rls, rir, wr,
    );
    let mut flat = Vec::new();
    for (id, val) in &pairs {
        flat.extend_from_slice(id.as_bytes());
        flat.push(0);
        flat.extend_from_slice(val.as_bytes());
        flat.push(0);
    }
    flat.push(0);
    if !out_buf.is_null() && out_cap >= flat.len() {
        // SAFETY: `out_buf` covers `flat.len()` writable bytes.
        unsafe { opt_slice_mut(out_buf.cast::<u8>(), flat.len()).copy_from_slice(&flat) };
    }
    flat.len()
}
