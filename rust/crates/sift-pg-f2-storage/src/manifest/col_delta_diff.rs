use super::col_delta_idx::CSiftColSchema;
use sift_pg_base::pg::McxtOps;
pub(crate) struct ShredCells<'a> {
    pub cells: &'a [CSiftCell],
    pub elements: &'a [*mut CSiftCell],
}
use crate::f2::manifest::col_delta_idx::sift_cdi_encode_group;
use crate::f2::manifest::col_delta_types::{
    CSiftCell, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_COL_DELTA_MAX_PAYLOAD,
};
use core::ffi::c_int;
use sift_abi::HostMemCtx;
use sift_pg_base::guard::opt_slice;
const SIFT_F2_DIFF_MAX_LEAVES: usize = 9;
use crate::f2::manifest::common::SIFT_COL_DELTA_MIN_LIVE_ATTRS;
const SIFT_COL_DELTA_MAX_RATIO_NUM: c_int = 3;
const SIFT_COL_DELTA_MAX_RATIO_DEN: c_int = 4;
const SIFT_COL_DELTA_MAX_COLS_INDEX: c_int = 12;
use crate::abi::consts::SIFT_COL_DELTA_MAX_PAGES;
const SIFT_PRED_NEITHER: c_int = 0;
const SIFT_PRED_ENTERED: c_int = 1;
const SIFT_PRED_EXITED: c_int = 2;
use crate::f2::consts::SIFT_PRED_BOTH;
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2AttDesc {
    pub attlen: i16,
    pub attbyval: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2LeafDiff {
    pub nchanged: c_int,
    pub rejected: bool,
    pub leaf: [i16; SIFT_F2_DIFF_MAX_LEAVES],
    pub cell: [CSiftCell; SIFT_F2_DIFF_MAX_LEAVES],
    pub group_replace: [bool; SIFT_F2_DIFF_MAX_LEAVES],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2DiffResult {
    pub pred: c_int,
    pub key_changed: bool,
    pub nchanged_atts: c_int,
    pub leaves: CSiftF2LeafDiff,
}
sift_pg_base::from_zeros!(CSiftF2DiffResult);
use crate::f2::storage::root::stor::sift_r3_diff_varlena_fast_equal;
pub(crate) fn sift_f2_att_diff(
    atts: &[CSiftF2AttDesc],
    oldv: &[usize],
    oldnull: &[bool],
    newv: &[usize],
    newnull: &[bool],
) -> u64 {
    unsafe {
        let mut mask = 0u64;
        let old = oldv.iter().zip(oldnull);
        let new = newv.iter().zip(newnull);
        for (a, ((att, (&ov, &on)), (&nv, &nn))) in atts.iter().zip(old).zip(new).enumerate() {
            let eq = if on || nn {
                on && nn
            } else {
                if att.attbyval {
                    ov == nv
                } else if att.attlen > 0 {
                    let len = att.attlen as usize;
                    let (oa, na) = (
                        sift_pg_base::guard::opt_slice(ov as *const u8, len),
                        sift_pg_base::guard::opt_slice(nv as *const u8, len),
                    );
                    oa == na
                } else if att.attlen == -1 {
                    sift_r3_diff_varlena_fast_equal(ov, nv)
                } else {
                    false
                }
            };
            if !eq {
                mask |= 1u64 << a;
            }
        }
        mask
    }
}
pub(crate) fn sift_f2_pred_move(old_in: bool, new_in: bool) -> c_int {
    if old_in {
        if new_in { SIFT_PRED_BOTH } else { SIFT_PRED_EXITED }
    } else if new_in {
        SIFT_PRED_ENTERED
    } else {
        SIFT_PRED_NEITHER
    }
}
#[inline]
fn cell_same(kind: u32, a: &CSiftCell, b: &CSiftCell) -> bool {
    unsafe {
        if a.isnull != b.isnull || a.tag != b.tag {
            return false;
        }
        if !a.xp.is_null() || !b.xp.is_null() {
            if a.xplen != b.xplen || a.xp.is_null() || b.xp.is_null() {
                return false;
            }
            let len = a.xplen as usize;
            if len == 0 {
                return true;
            }
            return sift_pg_base::guard::opt_slice(a.xp, len) == sift_pg_base::guard::opt_slice(b.xp, len);
        }
        if a.isnull {
            return true;
        }
        if kind == SIFT_CELL_INT {
            return a.i == b.i;
        }
        if kind == SIFT_CELL_F8 {
            return a.f.to_bits() == b.f.to_bits();
        }
        if a.slen != b.slen {
            return false;
        }
        let len = a.slen as usize;
        if len == 0 {
            return true;
        }
        sift_pg_base::guard::opt_slice(a.s, len) == sift_pg_base::guard::opt_slice(b.s, len)
    }
}
fn sift_f2_leaf_diff(
    kinds: &[u32],
    parent: &[i16],
    want: &[bool],
    old: &ShredCells<'_>,
    new: &ShredCells<'_>,
) -> CSiftF2LeafDiff {
    let (old, new) = (old, new);
    unsafe {
        let mut res = CSiftF2LeafDiff::default();
        let mut is_len = vec![false; parent.len()];
        for &p in parent {
            if p >= 0 {
                is_len[p as usize] = true;
            }
        }
        let columns = kinds.iter().zip(parent).zip(want).zip(&is_len);
        let cells = old.cells.iter().zip(new.cells);
        let elements = old.elements.iter().zip(new.elements);
        for (c, (((((&kind, &p), &wanted), &is_len_c), (oc, nc_cell)), (&oe, &ne))) in
            columns.zip(cells).zip(elements).enumerate()
        {
            if res.rejected {
                break;
            }
            if !wanted {
                continue;
            }
            if p >= 0 {
                let g = p as usize;
                let (Some(ng), Some(og), Some(&group_kind)) = (new.cells.get(g), old.cells.get(g), kinds.get(g)) else {
                    res.rejected = true;
                    continue;
                };
                let n = if ng.isnull { 0 } else { ng.i };
                let same_len = cell_same(group_kind, og, ng);
                let mut same_elems = true;
                if same_len && n > 0 {
                    let (old, new) = (opt_slice(oe, n.max(0) as usize), opt_slice(ne, n.max(0) as usize));
                    same_elems = old.iter().zip(new).all(|(a, b)| cell_same(kind, a, b));
                }
                if !same_len || !same_elems {
                    res.rejected = true;
                }
                continue;
            }
            if cell_same(kind, oc, nc_cell) {
                continue;
            }
            if is_len_c
                || !nc_cell.xp.is_null()
                || !oc.xp.is_null()
                || (res.nchanged as usize) == SIFT_F2_DIFF_MAX_LEAVES
            {
                res.rejected = true;
            } else {
                let idx = res.nchanged as usize;
                res.leaf[idx] = c as i16;
                res.cell[idx] = *nc_cell;
                res.nchanged += 1;
            }
        }
        res
    }
}
pub(crate) fn sift_f2_col_delta_admit_index(
    nchanged_leaves: c_int,
    total_leaves: c_int,
    payload_bytes: u32,
    chain_pages: u32,
    staged_pages: u32,
) -> bool {
    if chain_pages.wrapping_add(staged_pages) >= SIFT_COL_DELTA_MAX_PAGES {
        return false;
    }
    if nchanged_leaves == 0 {
        return true;
    }
    if nchanged_leaves > SIFT_COL_DELTA_MAX_COLS_INDEX {
        return false;
    }
    let cols_fit = total_leaves >= SIFT_COL_DELTA_MIN_LIVE_ATTRS
        && nchanged_leaves <= (total_leaves * SIFT_COL_DELTA_MAX_RATIO_NUM / SIFT_COL_DELTA_MAX_RATIO_DEN).max(1);
    if !cols_fit {
        return false;
    }
    (payload_bytes as usize) <= SIFT_COL_DELTA_MAX_PAYLOAD
}

pub(crate) fn sift_rs_diff_finish_shred(
    schema: &CSiftColSchema,
    kinds: &[u32],
    parent: &[i16],
    att_is_jsonb: &[bool],
    key_cols: &[u16],
    changed: u64,
    want: &[bool],
    old: &ShredCells<'_>,
    new: &ShredCells<'_>,
    out_cx: &HostMemCtx,
    out: &mut CSiftF2DiffResult,
) -> Result<(), sift_host::SiftError> {
    let (schema, old_raw, new_raw) = (schema, old, new);
    unsafe {
        out.leaves = sift_f2_leaf_diff(kinds, parent, want, old, new);
        let cols = opt_slice(schema.cols_ptr(), kinds.len());
        let has_group_att = |attno: i32| {
            att_is_jsonb.get((attno - 1) as usize).copied().unwrap_or(false)
                && cols.iter().zip(parent).any(|(col, &p)| c_int::from(col.attno) == attno && p >= 0)
        };
        let needs_group_replace = !out.leaves.rejected
            && out.leaves.leaf[..out.leaves.nchanged.max(0) as usize]
                .iter()
                .any(|&lf| cols.get(lf as usize).is_some_and(|col| has_group_att(c_int::from(col.attno))));
        if out.leaves.rejected || needs_group_replace {
            let mut gr = CSiftF2LeafDiff::default();
            for (a, _) in att_is_jsonb.iter().enumerate() {
                if gr.rejected {
                    break;
                }
                if ((changed >> a) & 1) == 0 {
                    continue;
                }
                let attno = (a + 1) as i32;
                if has_group_att(attno) {
                    let mut tmp = vec![0u8; SIFT_COL_DELTA_MAX_PAYLOAD];
                    let encode = |buf: &mut [u8], row: &ShredCells<'_>| {
                        sift_cdi_encode_group(buf, cols, kinds, parent, attno, row)
                    };
                    let Some(len) = encode(&mut tmp, new_raw) else {
                        gr.rejected = true;
                        break;
                    };
                    let Some(first) = cols.iter().position(|col| c_int::from(col.attno) == attno) else {
                        gr.rejected = true;
                        break;
                    };
                    let mut otmp = vec![0u8; SIFT_COL_DELTA_MAX_PAYLOAD];
                    if encode(&mut otmp, old_raw) == Some(len) && otmp[..len] == tmp[..len] {
                        continue;
                    }
                    if (gr.nchanged as usize) == SIFT_F2_DIFF_MAX_LEAVES {
                        gr.rejected = true;
                        break;
                    }
                    let buf = out_cx.alloc_slice(&tmp[..len])?;
                    let idx = gr.nchanged as usize;
                    gr.leaf[idx] = first as i16;
                    gr.cell[idx] =
                        CSiftCell { s: buf.as_ptr().cast(), slen: len as u32, isnull: false, ..CSiftCell::default() };
                    gr.group_replace[idx] = true;
                    gr.nchanged += 1;
                } else {
                    let want_att: Vec<_> = cols.iter().map(|col| c_int::from(col.attno) == attno).collect();
                    let sub = sift_f2_leaf_diff(kinds, parent, &want_att, old, new);
                    if sub.rejected || (gr.nchanged + sub.nchanged) as usize > SIFT_F2_DIFF_MAX_LEAVES {
                        gr.rejected = true;
                        break;
                    }
                    let (start, n) = (gr.nchanged as usize, sub.nchanged as usize);
                    gr.leaf[start..start + n].copy_from_slice(&sub.leaf[..n]);
                    gr.cell[start..start + n].copy_from_slice(&sub.cell[..n]);
                    gr.nchanged += sub.nchanged;
                }
            }
            out.leaves = gr;
        }
        out.key_changed = key_cols.iter().any(|&key| {
            let c = usize::from(key);
            want.get(c).copied().unwrap_or(false)
                && kinds
                    .get(c)
                    .zip(old_raw.cells.get(c))
                    .zip(new_raw.cells.get(c))
                    .is_some_and(|((&kind, o), n)| !cell_same(kind, o, n))
        });
        if !out.leaves.rejected {
            for i in 0..out.leaves.nchanged as usize {
                let lf = out.leaves.leaf[i] as usize;
                if !out.leaves.group_replace[i]
                    && !out.leaves.cell[i].isnull
                    && kinds.get(lf).copied() == Some(SIFT_CELL_STR)
                {
                    let slen = out.leaves.cell[i].slen as usize;
                    let value = opt_slice(out.leaves.cell[i].s, slen);
                    out.leaves.cell[i].s = out_cx.alloc_slice(value)?.as_ptr();
                }
            }
        }
        Ok(())
    }
}
