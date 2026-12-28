//! Safe sibling `sift_preagg` covering-cube matcher, candidate ranker, and
//! row-group hashing replacing stateful C logic in `src/col/f2/scope/sibling_preagg.c`.

use core::cmp::Ordering;
use sift_f2_cube::SiftMeasMask;

pub const SDIM_INT: u8 = 0;
pub const SDIM_DICT: u8 = 1;

pub const PDIM_INT64: u8 = 1;
pub const PDIM_DICT32: u8 = 2;
pub const PDIM_DATE_DAY: u8 = 12;

pub const PMEAS_INT64: u8 = 1;
pub(crate) const PMEAS_NUM64: u8 = 2;
pub(crate) const PMEAS_F4: u8 = 3;
pub const PMEAS_F8: u8 = 4;

pub const PCUBE_ELEMENTS: u8 = 1 << 1;
pub(crate) const PCUBE_LIST: u8 = 1 << 2;
pub(crate) const PCUBE_KIND: u8 = PCUBE_ELEMENTS | PCUBE_LIST;

pub const PREAGG_PART: u8 = 0;

/// Describes one preagg cube descriptor's dimensions, measures, and optional bin cut.
#[derive(Clone, Debug)]
pub struct PreaggCubeDescInput<'a> {
    pub flags: u8,
    pub dim_leaf: &'a [u16],
    pub dim_kind: &'a [u8],
    pub meas_leaf: &'a [u16],
    pub meas_kind: &'a [u8],
    pub bin_meas: u8,
    pub bin_cut: [f64; 2],
}

/// Describes one scope map-measure bin check.
#[derive(Copy, Clone, Debug)]
pub struct ScopeMapMeasCheck {
    pub has_bins: bool,
    pub bin_cut: [f64; 2],
}

/// Describes the scope configuration to match against a preagg cube.
#[derive(Clone, Debug)]
pub struct ScopeMatchTarget<'a> {
    pub member_leaf: i32,
    pub time_leaf: i32,
    pub time_is_date: bool,
    pub dim_leaves: &'a [i16],
    pub dim_kinds: &'a [u8],
    pub dim_is_date: &'a [bool],
    pub meas_leaves: &'a [i16],
    pub float_meas: SiftMeasMask,
    pub has_maps: bool,
    pub map_key_leaf: i32,
    pub map_val_leaf: i32,
    pub map_first_slot: u16,
    pub map_slot_mask: SiftMeasMask,
    pub map_checks: &'a [ScopeMapMeasCheck],
}

/// Mapping produced when a sibling preagg cube covers the scope target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MatchedPreaggCube {
    pub member_dim: i32,
    pub time_dim: i32,
    pub key_dim: i32,
    pub map_meas_idx: i32,
    pub dim_map: Vec<i32>,
    pub meas_map: Vec<i32>,
    pub meas_from_dim: Vec<i32>,
}

#[inline]
pub(crate) const fn dim_kind_matches(is_date: bool, skind: u8, pkind: u8) -> bool {
    if skind == SDIM_DICT {
        return pkind == PDIM_DICT32;
    }
    if pkind == PDIM_INT64 {
        return true;
    }
    is_date && pkind == PDIM_DATE_DAY
}

#[inline]
pub(crate) fn cube_measure_slot(
    meas_leaf: &[u16],
    meas_kind: &[u8],
    leaf: i32,
    want_flt: bool,
) -> i32 {
    for (pm, (&ml, &mk)) in meas_leaf.iter().zip(meas_kind.iter()).enumerate() {
        let is_flt = mk == PMEAS_F4 || mk == PMEAS_F8;
        let is_int = mk == PMEAS_INT64 || mk == PMEAS_NUM64;
        if i32::from(ml) == leaf && if want_flt { is_flt } else { is_int } {
            return pm as i32;
        }
    }
    -1
}

/// Attempts to match a sibling preagg cube against `target`.
///
/// Mirrors `match_cube` in `src/col/f2/scope/sibling_preagg.c`.
pub fn match_sibling_preagg_cube(
    cd: &PreaggCubeDescInput<'_>,
    target: &ScopeMatchTarget<'_>,
) -> Option<MatchedPreaggCube> {
    let ndims = cd.dim_leaf.len();
    let (key_dim, row_ndims) = if target.has_maps {
        if (cd.flags & PCUBE_KIND) != PCUBE_ELEMENTS
            || ndims < 2
            || i32::from(cd.dim_leaf[ndims - 1]) != target.map_key_leaf
            || cd.dim_kind[ndims - 1] != PDIM_DICT32
        {
            return None;
        }
        ((ndims - 1) as i32, ndims - 1)
    } else {
        if (cd.flags & PCUBE_KIND) != 0 {
            return None;
        }
        (-1i32, ndims)
    };

    let member_dim = (0..row_ndims).find(|&d| {
        i32::from(cd.dim_leaf[d]) == target.member_leaf && cd.dim_kind[d] == PDIM_INT64
    })? as i32;

    let time_dim = if target.time_leaf >= 0 {
        (0..row_ndims).find(|&d| {
            i32::from(cd.dim_leaf[d]) == target.time_leaf
                && dim_kind_matches(target.time_is_date, SDIM_INT, cd.dim_kind[d])
        })? as i32
    } else {
        -1
    };

    let mut dim_map = Vec::with_capacity(target.dim_leaves.len());
    for sd in 0..target.dim_leaves.len() {
        let leaf = i32::from(target.dim_leaves[sd]);
        let skind = target.dim_kinds[sd];
        let is_date = target.dim_is_date[sd];
        let found = (0..row_ndims).find(|&d| {
            i32::from(cd.dim_leaf[d]) == leaf && dim_kind_matches(is_date, skind, cd.dim_kind[d])
        })?;
        dim_map.push(found as i32);
    }

    let map_meas_idx = if target.has_maps {
        let want_flt = target.float_meas.test(u32::from(target.map_first_slot));
        let found = cube_measure_slot(cd.meas_leaf, cd.meas_kind, target.map_val_leaf, want_flt);
        if found < 0 {
            return None;
        }
        for chk in target.map_checks {
            if chk.has_bins
                && (i32::from(cd.bin_meas) != found + 1
                    || cd.bin_cut[0] != chk.bin_cut[0]
                    || cd.bin_cut[1] != chk.bin_cut[1])
            {
                return None;
            }
        }
        found
    } else {
        -1
    };

    let nmeas = target.meas_leaves.len();
    let mut meas_map = vec![-1i32; nmeas];
    let mut meas_from_dim = vec![-1i32; nmeas];
    for sm in 0..nmeas {
        if target.map_slot_mask.test(sm as u32) {
            continue;
        }
        let leaf = i32::from(target.meas_leaves[sm]);
        let want_flt = target.float_meas.test(sm as u32);
        let found_pm = cube_measure_slot(cd.meas_leaf, cd.meas_kind, leaf, want_flt);
        let found_dim = if found_pm < 0 && !want_flt {
            (0..row_ndims)
                .find(|&d| i32::from(cd.dim_leaf[d]) == leaf && cd.dim_kind[d] == PDIM_INT64)
                .map_or(-1, |d| d as i32)
        } else {
            -1
        };
        if found_pm < 0 && found_dim < 0 {
            return None;
        }
        meas_map[sm] = found_pm;
        meas_from_dim[sm] = found_dim;
    }

    Some(MatchedPreaggCube {
        member_dim,
        time_dim,
        key_dim,
        map_meas_idx,
        dim_map,
        meas_map,
        meas_from_dim,
    })
}

#[derive(Debug)]
pub struct CmpSiblingCandArgs {
    pub a_gran: u8,
    pub a_bytes: u64,
    pub a_nblocks: u32,
    pub a_ndims: u32,
    pub b_gran: u8,
    pub b_bytes: u64,
    pub b_nblocks: u32,
    pub b_ndims: u32,
}
/// Candidate ranking comparator mirroring `cmp_cand` in `sibling_preagg.c`.
#[inline]
pub fn cmp_sibling_cand(
    CmpSiblingCandArgs {
        a_gran,
        a_bytes,
        a_nblocks,
        a_ndims,
        b_gran,
        b_bytes,
        b_nblocks,
        b_ndims,
    }: CmpSiblingCandArgs,
) -> Ordering {
    if a_gran != b_gran {
        return if a_gran == PREAGG_PART {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let xb = if a_bytes > 0 {
        a_bytes
    } else {
        u64::from(a_nblocks) * 8192
    };
    let yb = if b_bytes > 0 {
        b_bytes
    } else {
        u64::from(b_nblocks) * 8192
    };
    xb.cmp(&yb).then_with(|| a_ndims.cmp(&b_ndims))
}

use sift_abi::hash::fmix64;

/// Hashes a preagg row group `(keys[..row_ndims], row_null_mask)`.
#[inline]
pub fn row_group_hash(keys: &[i64], row_null_mask: u16) -> u64 {
    let mut h = fmix64(u64::from(row_null_mask) + 1);
    for (d, &k) in keys.iter().enumerate() {
        let word = if ((row_null_mask >> d) & 1) != 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            k as u64
        };
        h = fmix64(h ^ word);
    }
    h
}
