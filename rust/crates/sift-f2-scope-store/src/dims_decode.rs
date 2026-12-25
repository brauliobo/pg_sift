//! Safe dimension decoding, array-flag matching, and slab exactness helpers
//! migrating pure algorithms from `src/col/f2/scope/dims.c`.

#![forbid(unsafe_code)]

use crate::list_meas::{SIFT_COLTAG_JNULL, path_tag_exact};

pub const SCOPE_DIM_NULL: i64 = i64::MIN;
pub const SCOPE_DIM_DICT_NULL: i64 = -1;
pub const SCOPE_DIM_DICT_UNSEEN: i64 = -2;

pub const SDIM_INT: u8 = 0;
pub const SDIM_DICT: u8 = 1;
pub const SDIM_KEY_EXISTS: u8 = 2;
pub const SDIM_ARR_FLAGS: u8 = 3;

use sift_abi::format::{SIFT_ZONE_KEY_ALL_ABSENT, SIFT_ZONE_KEY_ALL_PRESENT};

#[inline]
fn fill_selected_rows(at: Option<&[u16]>, out: &mut [i64], mut f: impl FnMut(usize) -> i64) {
    match at {
        None => {
            for (r, dst) in out.iter_mut().enumerate() {
                *dst = f(r);
            }
        }
        Some(sel) => {
            for (dst, &row) in out.iter_mut().zip(sel.iter()) {
                *dst = f(usize::from(row));
            }
        }
    }
}

/// Decodes integer dimension values for full or gathered (`at`) rows.
pub fn decode_int_dim_rows(vals: &[i64], nulls: &[bool], at: Option<&[u16]>, out: &mut [i64]) {
    fill_selected_rows(at, out, |r| if nulls[r] { SCOPE_DIM_NULL } else { vals[r] });
}

/// Decodes dictionary-encoded dimension rows using a pre-mapped local->canonical table.
pub fn decode_dict_dim_coded_rows(
    codes: &[u32],
    nulls: &[bool],
    cmap: &[i64],
    at: Option<&[u16]>,
    out: &mut [i64],
) {
    fill_selected_rows(at, out, |r| {
        if nulls[r] {
            SCOPE_DIM_DICT_NULL
        } else {
            cmap[codes[r] as usize]
        }
    });
}

/// Decodes key-exists dimension rows combining `kp` with optional parent-null flags.
pub fn decode_key_exists_rows(
    kp: &[bool],
    parent_null: Option<&[bool]>,
    at: Option<&[u16]>,
    out: &mut [i64],
) {
    fill_selected_rows(at, out, |r| {
        if let Some(pnl) = parent_null
            && pnl[r]
        {
            return SCOPE_DIM_NULL;
        }
        i64::from(kp[r])
    });
}

/// Returns the bitmask of matching flag strings in `flags` (up to 3).
#[inline]
pub fn match_flag_bits(s: &[u8], flags: &[Option<&[u8]>]) -> u8 {
    let mut m = 0u8;
    for (b, f) in flags.iter().enumerate() {
        if let Some(target) = f
            && s == *target
        {
            m |= 1u8 << b;
        }
    }
    m
}

/// Computes array-flag bitmasks per selected row from dictionary-coded element arrays.
pub fn decode_arr_flags_coded(
    eoff: &[u32],
    codes: &[u32],
    cnull: &[bool],
    fbit: &[u8],
    at: Option<&[u16]>,
    out: &mut [i64],
) {
    fill_selected_rows(at, out, |r| {
        let e0 = eoff[r] as usize;
        let e1 = eoff[r + 1] as usize;
        let mut m = 0u8;
        for e in e0..e1 {
            if !cnull[e] {
                m |= fbit[codes[e] as usize];
            }
        }
        i64::from(m)
    });
}

/// Checks whether a `DICT` dimension with non-empty JSONB path has exact slab tags.
pub fn slab_dict_tags_exact(tags: &[u8]) -> bool {
    tags.iter().all(|&t| path_tag_exact(t))
}

/// Checks whether an `ARR_FLAGS` dimension has exact parent and element slab tags.
pub fn slab_arr_flags_tags_exact(
    nrows: usize,
    estart: &[u32],
    parent_tags: Option<&[u8]>,
    elem_tags: Option<&[u8]>,
) -> bool {
    for r in 0..nrows {
        if let Some(pt) = parent_tags {
            let t = pt[r];
            if t != 0 && t != SIFT_COLTAG_JNULL {
                return false;
            }
        }
        if let Some(et) = elem_tags {
            let e0 = estart[r] as usize;
            let e1 = estart[r + 1] as usize;
            for &t in &et[e0..e1] {
                if t != 0 && t != SIFT_COLTAG_JNULL {
                    return false;
                }
            }
        }
    }
    true
}

/// Returns true iff non-empty granules show both key-present and key-absent zones.
pub fn zones_key_exists_selective(nrows: &[u16], zflags: &[u32]) -> bool {
    let mut any_present = false;
    let mut any_absent = false;
    for (&nr, &fl) in nrows.iter().zip(zflags.iter()) {
        if nr == 0 {
            continue;
        }
        any_present |= (fl & SIFT_ZONE_KEY_ALL_ABSENT) == 0;
        any_absent |= (fl & SIFT_ZONE_KEY_ALL_PRESENT) == 0;
        if any_present && any_absent {
            return true;
        }
    }
    any_present && any_absent
}

/// Evaluates whether a JSONB key is present for a slab row.
#[inline]
pub const fn key_row_present(isnull: bool, tag: u8) -> bool {
    !isnull || tag == SIFT_COLTAG_JNULL
}
