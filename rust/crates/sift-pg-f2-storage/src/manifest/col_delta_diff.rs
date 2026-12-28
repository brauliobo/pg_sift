use super::col_delta_idx::CSiftColSchema;
use super::try_alloc;
use crate::f2::manifest::col_delta_idx::sift_cdi_encode_group;
use crate::f2::manifest::col_delta_types::{
    CSiftCell, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_COL_DELTA_MAX_PAYLOAD,
};
use core::ffi::{c_int, c_void};
use core::{ptr, slice};
use sift_abi::HostMemCtx;
use sift_pg_base::guard::{opt_slice, write_slice};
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
use crate::f2::storage::root::stor::{sift_r3_diff_update_try, sift_r3_diff_varlena_fast_equal};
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
                        slice::from_raw_parts(ov as *const u8, len),
                        slice::from_raw_parts(nv as *const u8, len),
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
        if new_in {
            SIFT_PRED_BOTH
        } else {
            SIFT_PRED_EXITED
        }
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
            return slice::from_raw_parts(a.xp, len) == slice::from_raw_parts(b.xp, len);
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
        slice::from_raw_parts(a.s, len) == slice::from_raw_parts(b.s, len)
    }
}
unsafe fn sift_f2_leaf_diff(
    kinds: &[u32],
    parent: &[i16],
    want: &[bool],
    oldc: &[CSiftCell],
    olde: &[*mut CSiftCell],
    newc: &[CSiftCell],
    newe: &[*mut CSiftCell],
) -> CSiftF2LeafDiff {
    unsafe {
        let mut res = CSiftF2LeafDiff::default();
        let mut is_len = vec![false; parent.len()];
        for &p in parent {
            if p >= 0 {
                is_len[p as usize] = true;
            }
        }
        let columns = kinds.iter().zip(parent).zip(want).zip(&is_len);
        let cells = oldc.iter().zip(newc);
        let elements = olde.iter().zip(newe);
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
                let (ng, og, group_kind) = (
                    newc.get_unchecked(g),
                    oldc.get_unchecked(g),
                    *kinds.get_unchecked(g),
                );
                let n = if ng.isnull { 0 } else { ng.i };
                let same_len = cell_same(group_kind, og, ng);
                let mut same_elems = true;
                if same_len && n > 0 {
                    let (old, new) = (
                        slice::from_raw_parts(oe, n as usize),
                        slice::from_raw_parts(ne, n as usize),
                    );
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
        && nchanged_leaves
            <= (total_leaves * SIFT_COL_DELTA_MAX_RATIO_NUM / SIFT_COL_DELTA_MAX_RATIO_DEN).max(1);
    if !cols_fit {
        return false;
    }
    (payload_bytes as usize) <= SIFT_COL_DELTA_MAX_PAYLOAD
}
pub(crate) struct SiftRsDiffFinishShredArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9> {
    pub(crate) schema: *const CSiftColSchema,
    pub(crate) kinds: &'a0 [u32],
    pub(crate) parent: &'a1 [i16],
    pub(crate) att_is_jsonb: &'a2 [bool],
    pub(crate) key_cols: &'a3 [u16],
    pub(crate) changed: u64,
    pub(crate) want: &'a4 [bool],
    pub(crate) oc: &'a5 [CSiftCell],
    pub(crate) oe: &'a6 [*mut CSiftCell],
    pub(crate) nc: &'a7 [CSiftCell],
    pub(crate) ne: &'a8 [*mut CSiftCell],
    pub(crate) out_cx: *mut HostMemCtx,
    pub(crate) out: &'a9 mut CSiftF2DiffResult,
}
pub(crate) unsafe fn sift_rs_diff_finish_shred(
    SiftRsDiffFinishShredArgs {
        schema,
        kinds,
        parent,
        att_is_jsonb,
        key_cols,
        changed,
        want,
        oc,
        oe,
        nc,
        ne,
        out_cx,
        out,
    }: SiftRsDiffFinishShredArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        out.leaves = sift_f2_leaf_diff(kinds, parent, want, oc, oe, nc, ne);
        if out.leaves.rejected {
            let mut gr = CSiftF2LeafDiff::default();
            let cols = opt_slice((*schema).cols, kinds.len());
            for (a, &jsonb) in att_is_jsonb.iter().enumerate() {
                if gr.rejected {
                    break;
                }
                if ((changed >> a) & 1) == 0 {
                    continue;
                }
                let attno = (a + 1) as i32;
                let has_group = jsonb
                    && cols
                        .iter()
                        .zip(parent)
                        .any(|(col, &p)| c_int::from(col.attno) == attno && p >= 0);
                if has_group {
                    let mut tmp = vec![0u8; SIFT_COL_DELTA_MAX_PAYLOAD];
                    let encode = |buf: &mut [u8], cells: &[CSiftCell], elems: &[*mut CSiftCell]| {
                        sift_cdi_encode_group(buf, cols, kinds, parent, attno, cells, elems)
                    };
                    let Some(len) = encode(&mut tmp, nc, ne) else {
                        gr.rejected = true;
                        break;
                    };
                    let Some(first) = cols.iter().position(|col| c_int::from(col.attno) == attno)
                    else {
                        gr.rejected = true;
                        break;
                    };
                    let mut otmp = vec![0u8; SIFT_COL_DELTA_MAX_PAYLOAD];
                    if encode(&mut otmp, oc, oe) == Some(len) && otmp[..len] == tmp[..len] {
                        continue;
                    }
                    if (gr.nchanged as usize) == SIFT_F2_DIFF_MAX_LEAVES {
                        gr.rejected = true;
                        break;
                    }
                    let buf = try_alloc(out_cx, len, false, false)?;
                    write_slice(buf, &tmp[..len]);
                    let idx = gr.nchanged as usize;
                    gr.leaf[idx] = first as i16;
                    gr.cell[idx] = CSiftCell {
                        s: buf.cast(),
                        slen: len as u32,
                        isnull: false,
                        ..CSiftCell::default()
                    };
                    gr.group_replace[idx] = true;
                    gr.nchanged += 1;
                } else {
                    let want_att: Vec<_> = cols
                        .iter()
                        .map(|col| c_int::from(col.attno) == attno)
                        .collect();
                    let sub = sift_f2_leaf_diff(kinds, parent, &want_att, oc, oe, nc, ne);
                    if sub.rejected
                        || (gr.nchanged + sub.nchanged) as usize > SIFT_F2_DIFF_MAX_LEAVES
                    {
                        gr.rejected = true;
                        break;
                    }
                    let (start, n) = (gr.nchanged as usize, sub.nchanged as usize);
                    gr.leaf[start..start + n].copy_from_slice(&sub.leaf[..n]);
                    gr.cell[start..start + n].copy_from_slice(&sub.cell[..n]);
                    gr.nchanged += sub.nchanged;
                }
            }
            if !gr.rejected {
                out.leaves = gr;
            }
        }
        out.key_changed = key_cols.iter().any(|&key| {
            let c = usize::from(key);
            *want.get_unchecked(c)
                && !cell_same(
                    *kinds.get_unchecked(c),
                    oc.get_unchecked(c),
                    nc.get_unchecked(c),
                )
        });
        for i in 0..out.leaves.nchanged as usize {
            let lf = out.leaves.leaf[i] as usize;
            if !out.leaves.group_replace[i]
                && !out.leaves.cell[i].isnull
                && *kinds.get_unchecked(lf) == SIFT_CELL_STR
            {
                let slen = out.leaves.cell[i].slen as usize;
                let dst = try_alloc(out_cx, slen.max(1), false, false)?;
                if slen > 0 {
                    ptr::copy_nonoverlapping(out.leaves.cell[i].s.cast::<u8>(), dst, slen);
                }
                out.leaves.cell[i].s = dst.cast();
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2_diff_update(
    env: *const c_void,
    oldt: *const sift_abi::handles::HeapTupleData,
    newt: *const sift_abi::handles::HeapTupleData,
    res: *mut CSiftF2DiffResult,
) {
    let index = unsafe { *env.cast::<*mut c_void>() };
    super::pg_io::pg_call_res(index.cast(), || unsafe {
        sift_r3_diff_update_try(env.cast(), oldt.cast(), newt.cast(), res)
    });
}
