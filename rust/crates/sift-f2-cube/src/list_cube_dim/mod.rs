//! Dim-stratified (`SLCD`) trailer for `SEC_SCOPE_LIST_CUBE` (`SLC1` v2):
//! per-scope-key, per-fact-dimension element-level and per-fact aggregates
//! with bounded-memory per-key spilling and k-way streaming merge.

mod read_merge;

pub(crate) use read_merge::{DimReader, merge_dim_trailers};

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use sift_host::{Host, SiftError};

use crate::le;
use crate::list_cube::{
    SIFT_SLC_MAX_STR, SIFT_SLC_MAX_STRINGS, SIFT_SLC_MAX_VAL, SiftScopeListCubeCell, SiftScopeListCubeGroup,
    SiftScopeListCubeKeyEntry, SlcCellAcc, SlcDict, append_key_payload, fold_slc_cell, fold_val_sample, remap_str_ids,
};
use crate::list_cube_pf::{
    PfLocalGroup, SIFT_SLC_VER_V2, SiftScopeListCubePfCell, SiftScopeListCubePfGroup, SlcPfCellAcc,
    build_pf_cell_fields, encode_pf_members, fold_pf_cell, pf_fold_fact_acc, pf_group_fact_elems, pf_masks_for_nstr,
};
use crate::list_cube_spill::{SlcSpillState, kway_merge_runs};

pub const SIFT_SLC_FLAG_DIM: u32 = 1 << 2;
pub const SLCD_KIND_INT: u8 = 0;
pub const SLCD_KIND_TEXT: u8 = 1;
pub const SLCD_MAX_DIMS: usize = 8;
pub const SLCD_MAX_DIM_CARD: usize = 4_096;
pub const SLCD_DIM_INT_NULL: i64 = i64::MIN;

const SIFT_SLCD_MAGIC: u32 = 0x534C_4344; // "SLCD"
const SIFT_SLCD_VER: u16 = 1;
const SLCD_HDR_SIZE: usize = 40;
const SLCD_DESC_SIZE: usize = 16;
const SLCD_ELEM_CELL_SIZE: usize = 112;

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeListCubeDimDesc {
    pub dim_idx: u8,
    pub dim_kind: u8,
    pub complete: u8,
    pub pad: u8,
    pub leaf: i32,
}

impl SiftScopeListCubeDimDesc {
    #[inline]
    pub const fn is_complete(self) -> bool {
        self.complete != 0
    }

    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&[self.dim_idx, self.dim_kind, self.complete, self.pad]);
        out.extend_from_slice(&self.leaf.to_le_bytes());
        out.extend_from_slice(&[0u8; 8]);
    }

    fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let b = le::check_len(bytes, SLCD_DESC_SIZE, "SiftScopeListCubeDimDesc")?;
        Ok(Self { dim_idx: b[0], dim_kind: b[1], complete: b[2], pad: b[3], leaf: le::i32_at(b, 4) })
    }
}

#[derive(Copy, Clone, Debug)]
pub enum SlcDimVal<'a> {
    Int(Option<i64>),
    Text(Option<&'a [u8]>),
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct SiftScopeListCubeDimElemCell {
    pub dim_idx: u8,
    pub dim_val: i64,
    pub cell: SiftScopeListCubeCell,
}

impl SiftScopeListCubeDimElemCell {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.dim_idx);
        out.extend_from_slice(&[0u8; 7]);
        out.extend_from_slice(&self.dim_val.to_le_bytes());
        self.cell.encode(out);
    }

    fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let b = le::check_len(bytes, SLCD_ELEM_CELL_SIZE, "SiftScopeListCubeDimElemCell")?;
        Ok(Self {
            dim_idx: b[0],
            dim_val: le::i64_at(b, 8),
            cell: SiftScopeListCubeCell::decode(&b[16..SLCD_ELEM_CELL_SIZE])?,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SiftScopeListCubeDimPfCell {
    pub dim_idx: u8,
    pub dim_val: i64,
    pub cell: SiftScopeListCubePfCell,
}

impl SiftScopeListCubeDimPfCell {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.dim_idx);
        out.extend_from_slice(&[0u8; 7]);
        out.extend_from_slice(&self.dim_val.to_le_bytes());
        self.cell.encode(out);
    }

    fn decode(bytes: &[u8], off: &mut usize) -> Result<Self, SiftError> {
        if bytes.len().saturating_sub(*off) < 16 {
            return Err(SiftError::corrupt_data("truncated SiftScopeListCubeDimPfCell"));
        }
        let (dim_idx, dim_val) = (bytes[*off], le::i64_at(bytes, *off + 8));
        *off += 16;
        let cell = SiftScopeListCubePfCell::decode(bytes, off)?;
        Ok(Self { dim_idx, dim_val, cell })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SiftScopeListCubeDimPfKey {
    pub members: Vec<i64>,
    pub cells: Vec<SiftScopeListCubeDimPfCell>,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
struct DimElemKey {
    scope_key: i64,
    dim_idx: u8,
    dim_val: i64,
    group_idx: u8,
    day: i32,
    str_id: [i32; SIFT_SLC_MAX_STR],
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
struct DimPfKey {
    scope_key: i64,
    dim_idx: u8,
    dim_val: i64,
    group_idx: u8,
    str_mask: u8,
    day: i32,
    str_id: [i32; SIFT_SLC_MAX_STR],
}

#[inline]
fn dim_is_complete(dims: &[SiftScopeListCubeDimDesc], dim_idx: u8) -> bool {
    dims.iter().any(|d| d.dim_idx == dim_idx && d.is_complete())
}

fn encode_dim_elem_key_cells(entries: &[(DimElemKey, SlcCellAcc)], raw: &mut Vec<u8>) {
    raw.reserve(entries.len() * SLCD_ELEM_CELL_SIZE);
    for (k, acc) in entries {
        let val_sum = core::array::from_fn(|v| acc.val_sum[v] + acc.val_comp[v]);
        SiftScopeListCubeDimElemCell {
            dim_idx: k.dim_idx,
            dim_val: k.dim_val,
            cell: SiftScopeListCubeCell {
                group_idx: k.group_idx,
                month: k.day,
                str_id: k.str_id,
                elem_count: acc.elem_count,
                val_count: acc.val_count,
                val_sum,
                val_min: acc.val_min,
                val_max: acc.val_max,
            },
        }
        .encode(raw);
    }
}

fn encode_dim_pf_key_cells(entries: &[(DimPfKey, SlcPfCellAcc)], raw: &mut Vec<u8>) {
    let mem_idx = encode_pf_members(entries.iter().map(|(_, acc)| &acc.members), raw);
    for (k, acc) in entries {
        let cell = build_pf_cell_fields(k.group_idx, k.str_mask, k.day, k.str_id, acc, &mem_idx);
        SiftScopeListCubeDimPfCell { dim_idx: k.dim_idx, dim_val: k.dim_val, cell }.encode(raw);
    }
}

fn filter_and_pack<K: Copy + Ord, V>(
    map: HashMap<K, V>,
    groups: &[SiftScopeListCubeGroup],
    dims: &[SiftScopeListCubeDimDesc],
    group_smap: &[Vec<i32>],
    host: Option<&dyn Host>,
    mut remap_key: impl FnMut(&mut K, &[SiftScopeListCubeGroup], &[SiftScopeListCubeDimDesc], &[Vec<i32>]) -> bool,
    key_of: impl Fn(&K) -> i64,
    mut encode: impl FnMut(&[(K, V)], &mut Vec<u8>),
) -> (Vec<SiftScopeListCubeKeyEntry>, Vec<u8>) {
    let mut kept: Vec<(K, V)> = map
        .into_iter()
        .filter_map(|(mut k, acc)| remap_key(&mut k, groups, dims, group_smap).then_some((k, acc)))
        .collect();
    sift_host::sort::sort_by_key(&mut kept[..], |a| a.0);
    let (mut kdir, mut payload, mut raw) = (Vec::new(), Vec::new(), Vec::new());
    for grp in kept.chunk_by(|a, b| key_of(&a.0) == key_of(&b.0)) {
        raw.clear();
        encode(grp, &mut raw);
        kdir.push(append_key_payload(&raw, key_of(&grp[0].0), grp.len() as u32, host, &mut payload));
    }
    (kdir, payload)
}

fn check_and_remap(
    gi: u8,
    dim_idx: u8,
    str_id: &mut [i32; SIFT_SLC_MAX_STR],
    groups: &[SiftScopeListCubeGroup],
    dims: &[SiftScopeListCubeDimDesc],
    group_smap: &[Vec<i32>],
) -> bool {
    let g = usize::from(gi);
    if !groups.get(g).is_some_and(|x| x.is_complete()) || !dim_is_complete(dims, dim_idx) {
        return false;
    }
    let Some(mapped) = remap_str_ids(str_id, &group_smap[g]) else {
        return false;
    };
    *str_id = mapped;
    true
}

fn append_dim_trailer(
    dims: &[SiftScopeListCubeDimDesc],
    dim_strings: &[Vec<u8>],
    elem_kdir: &[SiftScopeListCubeKeyEntry],
    elem_payload: &[u8],
    pf_kdir: &[SiftScopeListCubeKeyEntry],
    pf_payload: &[u8],
    out: &mut Vec<u8>,
) {
    if out.len() < 20 || dims.is_empty() || !dims.iter().any(|d| d.is_complete()) {
        return;
    }
    out[4..6].copy_from_slice(&SIFT_SLC_VER_V2.to_le_bytes());
    let cur_flags = le::u32_at(out, 16) | SIFT_SLC_FLAG_DIM;
    out[16..20].copy_from_slice(&cur_flags.to_le_bytes());

    let mut dict_offs = Vec::with_capacity(dim_strings.len() + 1);
    let mut dict_bytes = 0u64;
    for s in dim_strings {
        dict_offs.push(dict_bytes as u32);
        dict_bytes += s.len() as u64;
    }
    dict_offs.push(dict_bytes as u32);

    let slcd_off = out.len() as u64;
    out.extend_from_slice(&SIFT_SLCD_MAGIC.to_le_bytes());
    out.extend_from_slice(&SIFT_SLCD_VER.to_le_bytes());
    out.extend_from_slice(&(dims.len() as u16).to_le_bytes());
    out.extend_from_slice(&(dim_strings.len() as u32).to_le_bytes());
    out.extend_from_slice(&(elem_kdir.len() as u32).to_le_bytes());
    out.extend_from_slice(&(pf_kdir.len() as u32).to_le_bytes());
    out.extend_from_slice(&dict_bytes.to_le_bytes());
    out.extend_from_slice(&(elem_payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for d in dims {
        d.encode(out);
    }
    for o in &dict_offs {
        out.extend_from_slice(&o.to_le_bytes());
    }
    for s in dim_strings {
        out.extend_from_slice(s);
    }
    for ke in elem_kdir {
        ke.encode(out);
    }
    out.extend_from_slice(elem_payload);
    for ke in pf_kdir {
        ke.encode(out);
    }
    out.extend_from_slice(pf_payload);
    out.extend_from_slice(&slcd_off.to_le_bytes());
}

fn decode_pf_blob_members(raw: &[u8]) -> Result<(Vec<i64>, usize), SiftError> {
    if raw.len() < 4 {
        return Err(SiftError::corrupt_data("truncated SLCD pf blob"));
    }
    let nmembers = le::u32_at(raw, 0) as usize;
    let mem_end = 4usize
        .checked_add(nmembers.saturating_mul(8))
        .ok_or_else(|| SiftError::corrupt_data("SLCD pf members overflow"))?;
    if mem_end > raw.len() {
        return Err(SiftError::corrupt_data("truncated SLCD pf members"));
    }
    let members = (0..nmembers).map(|i| le::i64_at(raw, 4 + i * 8)).collect();
    Ok((members, mem_end))
}

fn flush_dim_run<K: Copy + Eq + Hash + Ord, V>(
    cells: &mut HashMap<K, V>,
    groups: &[SiftScopeListCubeGroup],
    dims: &[SiftScopeListCubeDimDesc],
    sp: &mut SlcSpillState,
    with_byte_len: bool,
    group_of: impl Fn(&K) -> u8,
    dim_of: impl Fn(&K) -> u8,
    key_of: impl Fn(&K) -> i64,
    encode: impl FnMut(&[(K, V)], &mut Vec<u8>),
) -> Result<(), SiftError> {
    let mut kept: Vec<(K, V)> = cells
        .drain()
        .filter(|(k, _)| {
            groups.get(usize::from(group_of(k))).is_some_and(|g| g.is_complete()) && dim_is_complete(dims, dim_of(k))
        })
        .collect();
    cells.shrink_to_fit();
    if kept.is_empty() {
        return Ok(());
    }
    sift_host::sort::sort_by_key(&mut kept[..], |a| a.0);
    let span = sp.write_grouped_run(&kept, key_of, with_byte_len, encode)?;
    if with_byte_len {
        sp.pf_runs.push(span);
    } else {
        sp.slc_runs.push(span);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Builder
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct ListDimCubeBuilder {
    dims: Vec<SiftScopeListCubeDimDesc>,
    dim_seen: Vec<HashSet<i64>>,
    dim_dict: SlcDict,
    elem_cells: HashMap<DimElemKey, SlcCellAcc>,
    pf_cells: HashMap<DimPfKey, SlcPfCellAcc>,
    spill: Option<SlcSpillState>,
    active: bool,
}

impl ListDimCubeBuilder {
    pub(crate) fn configure(&mut self, descs: &[SiftScopeListCubeDimDesc]) {
        self.dims.clear();
        self.dim_seen.clear();
        for &d in descs.iter().take(SLCD_MAX_DIMS) {
            self.dims.push(d);
            self.dim_seen.push(HashSet::new());
        }
    }

    pub(crate) fn invalidate_dim(&mut self, dim_idx: u8) {
        for d in &mut self.dims {
            if d.dim_idx == dim_idx {
                d.complete = 0;
            }
        }
    }

    fn invalidate_all_dims(&mut self) {
        for d in &mut self.dims {
            d.complete = 0;
        }
    }

    fn resolve_dim_val(&mut self, pos: usize, val: SlcDimVal<'_>) -> Option<i64> {
        let d = self.dims.get(pos)?;
        if !d.is_complete() {
            return None;
        }
        let encoded = match (d.dim_kind, val) {
            (SLCD_KIND_INT, SlcDimVal::Int(opt)) => opt.unwrap_or(SLCD_DIM_INT_NULL),
            (SLCD_KIND_TEXT, SlcDimVal::Text(None)) => -1i64,
            (SLCD_KIND_TEXT, SlcDimVal::Text(Some(s))) => {
                let Some(id) = self.dim_dict.intern(s, SIFT_SLC_MAX_STRINGS) else {
                    self.dims[pos].complete = 0;
                    return None;
                };
                i64::from(id)
            }
            _ => return None,
        };
        if !self.dim_seen[pos].contains(&encoded) {
            if self.dim_seen[pos].len() >= SLCD_MAX_DIM_CARD {
                self.dims[pos].complete = 0;
                return None;
            }
            self.dim_seen[pos].insert(encoded);
        }
        Some(encoded)
    }

    fn ensure_spill(&mut self) -> bool {
        if self.spill.is_some() {
            return true;
        }
        match SlcSpillState::create() {
            Ok(sp) => {
                self.spill = Some(sp);
                true
            }
            Err(_) => {
                self.invalidate_all_dims();
                false
            }
        }
    }

    fn maybe_spill_elem(&mut self, groups: &[SiftScopeListCubeGroup], spill_cells: usize) {
        if self.elem_cells.len() < spill_cells {
            return;
        }
        let ok = self.ensure_spill()
            && self.spill.as_mut().is_some_and(|sp| {
                flush_dim_run(
                    &mut self.elem_cells,
                    groups,
                    &self.dims,
                    sp,
                    false,
                    |k| k.group_idx,
                    |k| k.dim_idx,
                    |k| k.scope_key,
                    encode_dim_elem_key_cells,
                )
                .is_ok()
            });
        if !ok {
            self.invalidate_all_dims();
            self.elem_cells.clear();
        }
    }

    fn maybe_spill_pf(&mut self, groups: &[SiftScopeListCubeGroup], spill_cells: usize) {
        if self.pf_cells.len() < spill_cells {
            return;
        }
        let ok = self.ensure_spill()
            && self.spill.as_mut().is_some_and(|sp| {
                flush_dim_run(
                    &mut self.pf_cells,
                    groups,
                    &self.dims,
                    sp,
                    true,
                    |k| k.group_idx,
                    |k| k.dim_idx,
                    |k| k.scope_key,
                    encode_dim_pf_key_cells,
                )
                .is_ok()
            });
        if !ok {
            self.invalidate_all_dims();
            self.pf_cells.clear();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn add_fact(
        &mut self,
        group_idx: u8,
        groups: &[SiftScopeListCubeGroup],
        pf_grp: &SiftScopeListCubePfGroup,
        day_bucketed: bool,
        spill_cells: usize,
        scope_key: i64,
        member_id: i64,
        day: i32,
        elem_str_ids: &[[i32; SIFT_SLC_MAX_STR]],
        elem_vals: &[[Option<f64>; SIFT_SLC_MAX_VAL]],
        dim_vals: &[(u8, SlcDimVal<'_>)],
    ) {
        if self.dims.is_empty() || dim_vals.is_empty() || elem_str_ids.is_empty() {
            return;
        }
        let Some(grp) = groups.get(usize::from(group_idx)) else {
            return;
        };
        if !grp.is_complete() {
            return;
        }
        let nval = usize::from(grp.nval).min(SIFT_SLC_MAX_VAL);
        let mut resolved: Vec<(u8, i64)> = Vec::with_capacity(dim_vals.len());
        for &(dim_idx, dv) in dim_vals {
            if let Some(pos) = self.dims.iter().position(|d| d.dim_idx == dim_idx)
                && let Some(ev) = self.resolve_dim_val(pos, dv)
            {
                resolved.push((dim_idx, ev));
            }
        }
        if resolved.is_empty() {
            return;
        }
        self.active = true;

        for &(dim_idx, dim_val) in &resolved {
            for (sids, vals) in elem_str_ids.iter().zip(elem_vals.iter()) {
                let key = DimElemKey { scope_key, dim_idx, dim_val, group_idx, day, str_id: *sids };
                let entry = self.elem_cells.entry(key).or_default();
                entry.elem_count += 1;
                for (v, val_opt) in vals.iter().copied().enumerate().take(nval) {
                    if let Some(val) = val_opt {
                        if !val.is_finite() {
                            self.invalidate_dim(dim_idx);
                            break;
                        }
                        fold_val_sample(
                            &mut entry.val_count[v],
                            &mut entry.val_sum[v],
                            &mut entry.val_comp[v],
                            &mut entry.val_min[v],
                            &mut entry.val_max[v],
                            1,
                            val,
                            val,
                            val,
                        );
                    }
                }
            }
        }
        self.maybe_spill_elem(groups, spill_cells);
        if !day_bucketed {
            return;
        }

        let mut local: Vec<PfLocalGroup> = Vec::with_capacity(elem_str_ids.len().min(16));
        for &mask in pf_masks_for_nstr(usize::from(grp.nstr)) {
            pf_group_fact_elems(mask, nval, elem_str_ids, elem_vals, &mut local);
            for &(dim_idx, dim_val) in &resolved {
                for &(msid, vcnt, vsum) in &local {
                    let key = DimPfKey { scope_key, dim_idx, dim_val, group_idx, str_mask: mask, day, str_id: msid };
                    let acc = self.pf_cells.entry(key).or_default();
                    if !pf_fold_fact_acc(acc, member_id, nval, pf_grp, &vcnt, &vsum) {
                        self.invalidate_dim(dim_idx);
                        break;
                    }
                }
            }
        }
        self.maybe_spill_pf(groups, spill_cells);
    }

    pub(crate) fn encode_trailer(
        mut self,
        groups: &[SiftScopeListCubeGroup],
        group_smap: &[Vec<i32>],
        host: Option<&dyn Host>,
        out: &mut Vec<u8>,
    ) -> Result<(), SiftError> {
        if !self.active || !self.dims.iter().any(|d| d.is_complete()) {
            return Ok(());
        }
        let (elem_kdir, elem_payload, pf_kdir, pf_payload) = if let Some(mut sp) = self.spill.take() {
            flush_dim_run(
                &mut self.elem_cells,
                groups,
                &self.dims,
                &mut sp,
                false,
                |k| k.group_idx,
                |k| k.dim_idx,
                |k| k.scope_key,
                encode_dim_elem_key_cells,
            )?;
            flush_dim_run(
                &mut self.pf_cells,
                groups,
                &self.dims,
                &mut sp,
                true,
                |k| k.group_idx,
                |k| k.dim_idx,
                |k| k.scope_key,
                encode_dim_pf_key_cells,
            )?;
            let dims = &self.dims;
            let mut cbuf = [0u8; SLCD_ELEM_CELL_SIZE];
            let (ek, ep) = kway_merge_runs(
                &sp.file,
                &sp.slc_runs,
                host,
                |cur, min_sk, key_cells| {
                    for _ in 0..cur.read_u32()? {
                        cur.read_exact(&mut cbuf)?;
                        let mut dc = SiftScopeListCubeDimElemCell::decode(&cbuf)?;
                        if check_and_remap(dc.cell.group_idx, dc.dim_idx, &mut dc.cell.str_id, groups, dims, group_smap)
                        {
                            let nv = usize::from(groups[usize::from(dc.cell.group_idx)].nval).min(SIFT_SLC_MAX_VAL);
                            let k = DimElemKey {
                                scope_key: min_sk,
                                dim_idx: dc.dim_idx,
                                dim_val: dc.dim_val,
                                group_idx: dc.cell.group_idx,
                                day: dc.cell.month,
                                str_id: dc.cell.str_id,
                            };
                            fold_slc_cell(key_cells.entry(k).or_default(), nv, &dc.cell);
                        }
                    }
                    Ok(())
                },
                encode_dim_elem_key_cells,
            )?;
            let mut blob = Vec::new();
            let (pk, pp) = kway_merge_runs(
                &sp.file,
                &sp.pf_runs,
                host,
                |cur, min_sk, key_cells| {
                    let nc = cur.read_u32()?;
                    blob.resize(cur.read_u32()? as usize, 0);
                    cur.read_exact(&mut blob)?;
                    let (members, mut off) = decode_pf_blob_members(&blob)?;
                    for _ in 0..nc {
                        let mut dc = SiftScopeListCubeDimPfCell::decode(&blob, &mut off)?;
                        if check_and_remap(dc.cell.group_idx, dc.dim_idx, &mut dc.cell.str_id, groups, dims, group_smap)
                        {
                            let k = DimPfKey {
                                scope_key: min_sk,
                                dim_idx: dc.dim_idx,
                                dim_val: dc.dim_val,
                                group_idx: dc.cell.group_idx,
                                str_mask: dc.cell.str_mask,
                                day: dc.cell.day,
                                str_id: dc.cell.str_id,
                            };
                            let nv = usize::from(groups[usize::from(dc.cell.group_idx)].nval).min(SIFT_SLC_MAX_VAL);
                            fold_pf_cell(key_cells.entry(k).or_default(), nv, &members, &dc.cell);
                        }
                    }
                    Ok(())
                },
                encode_dim_pf_key_cells,
            )?;
            (ek, ep, pk, pp)
        } else {
            let (ek, ep) = filter_and_pack(
                self.elem_cells,
                groups,
                &self.dims,
                group_smap,
                host,
                |k, g, d, sm| check_and_remap(k.group_idx, k.dim_idx, &mut k.str_id, g, d, sm),
                |k| k.scope_key,
                encode_dim_elem_key_cells,
            );
            let (pk, pp) = filter_and_pack(
                self.pf_cells,
                groups,
                &self.dims,
                group_smap,
                host,
                |k, g, d, sm| check_and_remap(k.group_idx, k.dim_idx, &mut k.str_id, g, d, sm),
                |k| k.scope_key,
                encode_dim_pf_key_cells,
            );
            (ek, ep, pk, pp)
        };
        append_dim_trailer(&self.dims, &self.dim_dict.strings, &elem_kdir, &elem_payload, &pf_kdir, &pf_payload, out);
        Ok(())
    }
}
