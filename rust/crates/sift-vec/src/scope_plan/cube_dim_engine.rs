//! Rules for the keys of a document and for the columns of its lists.

use crate::scope_plan::{LAYOUT_LC_STR_CAP, LC_FLT_EQ};

/// Pure path key validation matching `map_path_key_ok` in `src/agg/scope/dim_expr.c`.
pub fn map_path_key_ok(ks: &[u8], object_only: bool) -> bool {
    for &b in ks {
        if matches!(b, b'.' | b'[' | b']' | b'*' | b'#') {
            return false;
        }
    }
    if !object_only {
        return true;
    }
    let idx = ks.iter().position(|&b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)).unwrap_or(ks.len());
    if idx >= ks.len() {
        return true;
    }
    !matches!(ks[idx], b' ' | b'+' | b'-' | b'0'..=b'9')
}

/// Pure list-cube column path suffix match: checks `leaf_path == "{want_path}.{cname}"`.
pub fn lc_path_matches_col(leaf_path: &[u8], want_path: &[u8], cname: &[u8]) -> bool {
    let plen = want_path.len();
    leaf_path.len() == plen + 1 + cname.len()
        && &leaf_path[..plen] == want_path
        && leaf_path[plen] == b'.'
        && &leaf_path[plen + 1..] == cname
}

/// Pure list-cube group slot assignment (`sift_agg_scope_list_cube_group`).
pub fn lc_assign_group_slot(group_strs: &mut [u8], ngroup_strs: &mut u8, sidx: u8) -> Option<i32> {
    let n = usize::from(*ngroup_strs);
    for (i, &g) in group_strs.iter().take(n).enumerate() {
        if g == sidx {
            return Some(i as i32);
        }
    }
    if n >= LAYOUT_LC_STR_CAP || n >= group_strs.len() {
        return None;
    }
    group_strs[n] = sidx;
    *ngroup_strs = (n + 1) as u8;
    Some(n as i32)
}

/// Pure list-cube output column lookup (`sift_agg_scope_list_cube_out_col`).
pub fn lc_find_or_add_out_col(
    group_strs: &mut [u8],
    ngroup_strs: &mut u8,
    filters: &[(u8, u8, u8)], // (str_idx, op, is_where)
    sidx: u8,
) -> i32 {
    let n = usize::from(*ngroup_strs);
    for (i, &g) in group_strs.iter().take(n).enumerate() {
        if g == sidx {
            return i as i32;
        }
    }
    for &(f_sidx, f_op, f_where) in filters {
        if f_where != 0 && f_op == LC_FLT_EQ && f_sidx == sidx && n < LAYOUT_LC_STR_CAP && n < group_strs.len() {
            group_strs[n] = sidx;
            *ngroup_strs = (n + 1) as u8;
            return n as i32;
        }
    }
    -1
}
