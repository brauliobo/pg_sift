//! C-ABI FFI exports for Format 1 pre-aggregate options (`src/col/f1/preagg/preagg.h`),
//! replacing `src/col/f1/preagg/opt.c`.

use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::col::SIFT_COLS_F4;
use sift_abi::col::SIFT_COLS_F8;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLT_INT2;
use sift_abi::col::SIFT_COLT_INT4;
use sift_abi::col::SIFT_COLT_INT8;
use sift_abi::col::SIFT_COLT_NUMERIC;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema, def_needs_wide};
use crate::am_table_ffi::f1_runs::resolve_leaf_list_c;
use crate::am_table_ffi::host_helpers::cstr_bytes;
use crate::flip2_f1::f1_limit;
use crate::flip2_f1::pagg_types::{
    SIFT_PAGG_DEF_GROUPS, SIFT_PAGG_DEF_MEAS, SIFT_PAGG_DEF_PERMILLE, SIFT_PAGG_MAX_DIMS,
    SIFT_PAGG_MAX_MEAS, SIFT_PAGG_MAX_RDIMS, SIFT_PAGG_MAX_ROLLUPS, SiftCPaggDimC,
    SiftCPaggRollupC, SiftCPaggSpecC, cal_type_inner,
};

pub(crate) fn depth1(s: &SiftColSchema, d: &SiftColDef) -> bool {
    if d.kind != SIFT_COLK_SCALAR {
        return false;
    }
    if d.parent < 0 {
        return true;
    }
    let p = d.parent as usize;
    if p < (s.ncols.max(0) as usize) && !s.cols.is_null() {
        // SAFETY: `p < s.ncols`.
        unsafe { (*s.cols.add(p)).parent < 0 }
    } else {
        false
    }
}

fn is_present_def(d: &SiftColDef) -> bool {
    // SAFETY: `d.path` is NUL-terminated.
    let path = unsafe { cstr_bytes(d.path) };
    path.len() > 8 && &path[path.len() - 8..] == b"#present"
}

pub(crate) fn dim_ok_inner(s: &SiftColSchema, d: &SiftColDef) -> bool {
    depth1(s, d)
        && !def_needs_wide(d)
        && !is_present_def(d)
        && (d.store == SIFT_COLS_INT || d.store == SIFT_COLS_STR)
}

pub(crate) fn meas_in_inner(s: &SiftColSchema, m: &SiftColDef, parent: i16) -> bool {
    if m.parent != parent || !depth1(s, m) || def_needs_wide(m) {
        return false;
    }
    if m.store == SIFT_COLS_F4 || m.store == SIFT_COLS_F8 {
        return true;
    }
    m.store == SIFT_COLS_INT
        && matches!(
            m.col_type,
            SIFT_COLT_INT2 | SIFT_COLT_INT4 | SIFT_COLT_INT8 | SIFT_COLT_NUMERIC
        )
}

pub(crate) fn rows_meas_ok(s: &SiftColSchema, m: &SiftColDef) -> bool {
    meas_in_inner(s, m, -1) && m.store == SIFT_COLS_INT
}

/// Checks whether `d` can be a preagg dimension (`sift_cpagg_dim_ok`).
///
/// # Safety
/// `s` and `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_dim_ok(s: *const SiftColSchema, d: *const SiftColDef) -> bool {
    if s.is_null() || d.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `s` and `d`.
    dim_ok_inner(unsafe { &*s }, unsafe { &*d })
}

/// Strips optional leading `"auto"` / `"auto:"` prefix (`sift_cpagg_auto_list`).
///
/// # Safety
/// `opt` may be null or a valid NUL-terminated C string; `autolist` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_auto_list(
    opt: *const c_char,
    autolist: *mut bool,
) -> *const c_char {
    let mut p = if opt.is_null() { c"".as_ptr() } else { opt };
    // SAFETY: `p` points into a NUL-terminated C string.
    unsafe {
        while *p == (b' ' as c_char) {
            p = p.add(1);
        }
        let s = CStr::from_ptr(p).to_bytes();
        let is_auto = s.starts_with(b"auto") && (s.len() == 4 || s[4] == b':' || s[4] == b' ');
        if !autolist.is_null() {
            *autolist = is_auto;
        }
        if is_auto {
            p = p.add(4);
            while *p == (b' ' as c_char) {
                p = p.add(1);
            }
            if *p == (b':' as c_char) {
                p = p.add(1);
            }
        }
    }
    p
}

/// Parses a comma-separated column list option (`sift_cpagg_leaf_list`).
///
/// # Safety
/// `opt`, `s`, `names`, `leaf`, `ok`, and `bad` follow the C contract in `col/api/ident.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_leaf_list(
    opt: *const c_char,
    s: *const SiftColSchema,
    names: *const *const c_char,
    leaf: *mut bool,
    ok: Option<unsafe extern "C" fn(*const SiftColSchema, *const SiftColDef) -> bool>,
    bad: *const c_char,
) -> *const c_char {
    // SAFETY: delegates to shared `am_table_ffi::f1_runs::resolve_leaf_list_c`.
    unsafe {
        resolve_leaf_list_c(
            opt,
            s,
            names,
            leaf,
            |sc, def| match ok {
                Some(f) => f(sc, def),
                None => true,
            },
            bad,
        )
    }
}

/// Checks whether `m` can be a measure of dimension `dim` (`sift_cpagg_meas_ok`).
///
/// # Safety
/// `s`, `m`, and `dim` must be valid.
pub unsafe extern "C" fn sift_cpagg_meas_ok(
    s: *const SiftColSchema,
    m: *const SiftColDef,
    dim: *const SiftColDef,
) -> bool {
    if s.is_null() || m.is_null() || dim.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `s`, `m`, `dim`.
    meas_in_inner(unsafe { &*s }, unsafe { &*m }, unsafe { (*dim).parent })
}

fn default_meas(s: &SiftColSchema, dim: usize, meas: &mut [i16; SIFT_PAGG_MAX_MEAS]) -> u8 {
    let ncols = s.ncols.max(0) as usize;
    // SAFETY: `s.cols` holds `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(s.cols, ncols) };
    let parent = cols[dim].parent;
    let mut nm = 0usize;
    for pass in 0..2 {
        for (c, d) in cols.iter().enumerate() {
            if nm >= SIFT_PAGG_DEF_MEAS {
                break;
            }
            let first = d.col_type == SIFT_COLT_NUMERIC
                || d.store == SIFT_COLS_F4
                || d.store == SIFT_COLS_F8;
            if c != dim && meas_in_inner(s, d, parent) && first == (pass == 0) {
                meas[nm] = c as i16;
                nm += 1;
            }
        }
    }
    nm as u8
}

pub(crate) fn rollup_measures(s: &SiftColSchema, list: i16, ru: &mut SiftCPaggRollupC) {
    let max_meas = f1_limit(c"cube_measures", SIFT_PAGG_MAX_MEAS as i64)
        .clamp(0, SIFT_PAGG_MAX_MEAS as i64) as usize;
    let ncols = s.ncols.max(0) as usize;
    // SAFETY: `s.cols` holds `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(s.cols, ncols) };
    for pass in 0..2 {
        for (c, d) in cols.iter().enumerate() {
            if (ru.nmeas as usize) >= max_meas {
                break;
            }
            let first = d.col_type == SIFT_COLT_NUMERIC
                || d.store == SIFT_COLS_F4
                || d.store == SIFT_COLS_F8;
            if meas_in_inner(s, d, list) && first == (pass == 0) {
                ru.meas[ru.nmeas as usize] = c as i16;
                ru.nmeas += 1;
            }
        }
    }
}

pub(crate) fn add_dim(s: &SiftColSchema, spec: &mut SiftCPaggSpecC, c: usize, cal: bool) {
    let idx = spec.ndims as usize;
    spec.ndims += 1;
    let sd = &mut spec.dim[idx];
    *sd = SiftCPaggDimC {
        leaf: c as i16,
        cal,
        ..SiftCPaggDimC::default()
    };
    sd.nmeas = default_meas(s, c, &mut sd.meas);
}

pub(crate) fn max_dims_limit() -> usize {
    f1_limit(c"cube_dims", SIFT_PAGG_MAX_DIMS as i64).clamp(0, SIFT_PAGG_MAX_DIMS as i64) as usize
}

pub(crate) fn max_rollups_limit() -> usize {
    f1_limit(c"rollups", SIFT_PAGG_MAX_ROLLUPS as i64).clamp(0, SIFT_PAGG_MAX_ROLLUPS as i64)
        as usize
}

pub(crate) fn max_rdims_limit() -> usize {
    f1_limit(c"rollup_dims", SIFT_PAGG_MAX_RDIMS as i64).clamp(0, SIFT_PAGG_MAX_RDIMS as i64)
        as usize
}

pub(crate) fn max_meas_limit() -> usize {
    f1_limit(c"cube_measures", SIFT_PAGG_MAX_MEAS as i64).clamp(0, SIFT_PAGG_MAX_MEAS as i64)
        as usize
}

/// Initializes `spec` to the default Format 1 preagg spec (`sift_cpagg_spec_default`).
///
/// # Safety
/// `s` and `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_spec_default(
    s: *const SiftColSchema,
    spec: *mut SiftCPaggSpecC,
) {
    if s.is_null() || spec.is_null() {
        return;
    }
    // SAFETY: `spec` is writable; zero-initialize.
    unsafe { ptr::write_bytes(spec, 0, 1) };
    // SAFETY: caller guarantees valid `s` and `spec`.
    let (sr, sp) = unsafe { (&*s, &mut *spec) };
    let max_dims = max_dims_limit();
    let max_rollups = max_rollups_limit();
    sp.max_groups = f1_limit(c"cube_groups", i64::from(SIFT_PAGG_DEF_GROUPS)).max(0) as u32;
    sp.permille = SIFT_PAGG_DEF_PERMILLE;
    let ncols = sr.ncols.max(0) as usize;
    // SAFETY: `sr.cols` holds `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(sr.cols, ncols) };
    for (c, d) in cols.iter().enumerate() {
        if dim_ok_inner(sr, d) && d.parent < 0 && (sp.ndims as usize) < max_dims {
            add_dim(sr, sp, c, false);
        }
    }
    for (c, d) in cols.iter().enumerate() {
        if (sp.nrollups as usize) >= max_rollups {
            break;
        }
        if d.kind == SIFT_COLK_GROUP && d.parent < 0 {
            let mut ru = SiftCPaggRollupC {
                list: c as i16,
                ..SiftCPaggRollupC::default()
            };
            for (k, cd) in cols.iter().enumerate() {
                if i32::from(cd.parent) == (c as i32)
                    && dim_ok_inner(sr, cd)
                    && (ru.ndims as usize) < SIFT_PAGG_MAX_RDIMS
                {
                    ru.dim[ru.ndims as usize] = k as i16;
                    ru.ndims += 1;
                }
            }
            rollup_measures(sr, c as i16, &mut ru);
            if ru.ndims > 0 {
                sp.rollup[sp.nrollups as usize] = ru;
                sp.nrollups += 1;
            }
        }
    }
}

pub(crate) fn make_room(s: &SiftColSchema, spec: &mut SiftCPaggSpecC, n: usize) {
    let max_dims = max_dims_limit();
    for pass in 0..2 {
        if spec.fixed {
            break;
        }
        let mut d = spec.ndims;
        while d > 0 && (spec.ndims as usize) + n > max_dims {
            d -= 1;
            let idx = d as usize;
            if spec.dim[idx].cal || cal_type_inner(s, spec.dim[idx].leaf as usize) != (pass == 0) {
                continue;
            }
            let tail = (spec.ndims as usize) - idx - 1;
            spec.dim.copy_within(idx + 1..idx + 1 + tail, idx);
            spec.ndims -= 1;
        }
    }
}

/// Counts top-level calendar-eligible columns in `s` (`sift_cpagg_cal_count`).
///
/// # Safety
/// `s` must be valid.
pub unsafe extern "C" fn sift_cpagg_cal_count(s: *const SiftColSchema) -> c_int {
    if s.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `s`.
    let sr = unsafe { &*s };
    let ncols = sr.ncols.max(0) as usize;
    // SAFETY: `sr.cols` holds `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(sr.cols, ncols) };
    let mut n = 0;
    for (c, d) in cols.iter().enumerate() {
        if cal_type_inner(sr, c) && depth1(sr, d) && !def_needs_wide(d) {
            n += 1;
        }
    }
    n
}

/// Adds calendar dims for all eligible date/timestamp columns (`sift_cpagg_spec_calendar`).
///
/// # Safety
/// `s` and `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_spec_calendar(
    s: *const SiftColSchema,
    spec: *mut SiftCPaggSpecC,
) {
    if s.is_null() || spec.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `s` and `spec`.
    let (sr, sp) = unsafe { (&*s, &mut *spec) };
    // SAFETY: `s` is valid.
    let cnt = unsafe { sift_cpagg_cal_count(s) }.max(0) as usize;
    make_room(sr, sp, cnt);
    let max_dims = max_dims_limit();
    let ncols = sr.ncols.max(0) as usize;
    // SAFETY: `sr.cols` holds `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(sr.cols, ncols) };
    for (c, d) in cols.iter().enumerate() {
        if cal_type_inner(sr, c)
            && depth1(sr, d)
            && !def_needs_wide(d)
            && (sp.ndims as usize) < max_dims
        {
            add_dim(sr, sp, c, true);
        }
    }
}

/// Lists calendar-eligible leaves missing from `spec` (`sift_cpagg_cal_missing`).
///
/// # Safety
/// `s` and `spec` must be valid; `out` must hold `max` writable `c_int`s when `max > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpagg_cal_missing(
    s: *const SiftColSchema,
    spec: *const SiftCPaggSpecC,
    out: *mut c_int,
    max: c_int,
) -> c_int {
    if s.is_null() || spec.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `s` and `spec`.
    let (sr, sp) = unsafe { (&*s, &*spec) };
    let ncols = sr.ncols.max(0) as usize;
    // SAFETY: `sr.cols` holds `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(sr.cols, ncols) };
    let mut n: c_int = 0;
    for (c, d) in cols.iter().enumerate() {
        if !cal_type_inner(sr, c) || !depth1(sr, d) || def_needs_wide(d) {
            continue;
        }
        let have = sp.dim[..sp.ndims as usize]
            .iter()
            .any(|dm| i32::from(dm.leaf) == (c as i32) && dm.cal);
        if !have {
            if n < max && !out.is_null() {
                // SAFETY: `n < max`.
                unsafe { *out.add(n as usize) = c as c_int };
            }
            n += 1;
        }
    }
    n
}
