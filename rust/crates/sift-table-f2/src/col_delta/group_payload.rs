//! Pure-Rust Format 2 column-delta group-patch wire decoder (`#![forbid(unsafe_code)]`).

use crate::col_delta::{ElemRowWrite, LeafStorage, TypedCell};
use std::collections::BTreeMap;

pub const C_CELL_INT: i32 = 1;
pub const C_CELL_F8: i32 = 3;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CellKind {
    Int,
    F8,
    Str,
}

#[inline]
pub fn c_kind_to_col_kind(k: i32) -> CellKind {
    match k {
        C_CELL_INT => CellKind::Int,
        C_CELL_F8 => CellKind::F8,
        _ => CellKind::Str,
    }
}

pub fn empty_leaf(kind: CellKind, len: usize) -> LeafStorage {
    match kind {
        CellKind::Int => LeafStorage::Int {
            vals: vec![0; len],
            nulls: vec![true; len],
            tags: None,
            xpay: None,
        },
        CellKind::F8 => LeafStorage::Float {
            vals: vec![0.0; len],
            nulls: vec![true; len],
            tags: None,
            xpay: None,
        },
        CellKind::Str => LeafStorage::Bytes {
            vals: vec![None; len],
            tags: None,
            xpay: None,
        },
    }
}

pub fn decode_group_cell(buf: &[u8], pos: &mut usize, kind: CellKind) -> Option<TypedCell> {
    let cflags = *buf.get(*pos)?;
    *pos += 1;
    let isnull = (cflags & 1) != 0;
    let tag = if (cflags & 4) != 0 {
        let t = *buf.get(*pos)?;
        *pos += 1;
        t
    } else {
        0
    };
    if (cflags & 2) != 0 {
        let len_bytes = buf.get(*pos..*pos + 4)?;
        let xlen =
            u32::from_le_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]) as usize;
        *pos += 4;
        let xp_slice = buf.get(*pos..*pos + xlen)?;
        *pos += xlen;
        let xpay = Some(xp_slice.to_vec().into_boxed_slice());
        return Some(if isnull {
            TypedCell::Null { tag, xpay }
        } else {
            match kind {
                CellKind::Int => TypedCell::Int { val: 0, tag, xpay },
                CellKind::F8 => TypedCell::Float {
                    val: 0.0,
                    tag,
                    xpay,
                },
                CellKind::Str => TypedCell::Bytes {
                    val: Box::<[u8]>::default(),
                    tag,
                    xpay,
                },
            }
        });
    }
    if isnull {
        return Some(TypedCell::Null { tag, xpay: None });
    }
    match kind {
        CellKind::Int => {
            let b = buf.get(*pos..*pos + 8)?;
            *pos += 8;
            let val = i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
            Some(TypedCell::Int {
                val,
                tag,
                xpay: None,
            })
        }
        CellKind::F8 => {
            let b = buf.get(*pos..*pos + 8)?;
            *pos += 8;
            let val = f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
            Some(TypedCell::Float {
                val,
                tag,
                xpay: None,
            })
        }
        CellKind::Str => {
            let lb = buf.get(*pos..*pos + 4)?;
            let slen = u32::from_le_bytes([lb[0], lb[1], lb[2], lb[3]]) as usize;
            *pos += 4;
            let s = buf.get(*pos..*pos + slen)?;
            *pos += slen;
            Some(TypedCell::Bytes {
                val: s.to_vec().into_boxed_slice(),
                tag,
                xpay: None,
            })
        }
    }
}

#[derive(Debug, Default)]
pub struct DecodedGroupPatch {
    pub non_elem: Vec<(u16, TypedCell)>,
    pub elem_groups: BTreeMap<usize, (u32, Vec<ElemRowWrite>)>,
}

pub fn decode_group_payload_with(
    ncols: usize,
    payload: &[u8],
    mut elem_parent: impl FnMut(usize) -> Option<usize>,
) -> DecodedGroupPatch {
    let mut out = DecodedGroupPatch::default();
    if payload.len() < 2 || ncols == 0 {
        return out;
    }
    let nleaves = u16::from_le_bytes([payload[0], payload[1]]);
    let mut pos = 2usize;
    for _ in 0..nleaves {
        let Some(hdr) = payload.get(pos..pos + 8) else {
            break;
        };
        let leaf_idx = u16::from_le_bytes([hdr[0], hdr[1]]);
        let kind = c_kind_to_col_kind(i32::from(hdr[2]));
        let is_elem = hdr[3] != 0;
        let count = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        pos += 8;
        let leaf_valid = (leaf_idx as usize) < ncols;
        let pcol_opt = if is_elem && leaf_valid {
            elem_parent(leaf_idx as usize)
        } else {
            None
        };
        if is_elem && count == 0 {
            if let Some(pcol) = pcol_opt {
                out.elem_groups
                    .entry(pcol)
                    .and_modify(|(c, _)| *c = 0)
                    .or_insert_with(|| (0, Vec::new()));
            }
            continue;
        }
        for j in 0..count {
            let Some(cell) = decode_group_cell(payload, &mut pos, kind) else {
                return out;
            };
            if !leaf_valid {
                continue;
            }
            if is_elem {
                if let Some(pcol) = pcol_opt {
                    let entry = out
                        .elem_groups
                        .entry(pcol)
                        .or_insert_with(|| (count, Vec::new()));
                    entry.0 = count;
                    entry.1.push(ElemRowWrite {
                        leaf_idx,
                        elem_idx: j,
                        cell,
                    });
                }
            } else if j == 0 {
                out.non_elem.push((leaf_idx, cell));
            }
        }
    }
    out
}
