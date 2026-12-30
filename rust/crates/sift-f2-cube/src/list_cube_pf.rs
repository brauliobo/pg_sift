//! Per-fact (`SLPF`) trailer for `SEC_SCOPE_LIST_CUBE` (`SLC1` v2):
//! day-bucketed per-fact aggregates (`avg(avg(val))`, `min`, `max`, 5-bin
//! counts, `fact_count`, and exact per-key member sets for
//! `count(DISTINCT member_id)`).

use std::collections::{HashMap, HashSet};

use sift_host::{Host, SiftError};

use crate::le;
use crate::list_cube::{
    SIFT_SLC_MAX_GROUPS, SIFT_SLC_MAX_STR, SIFT_SLC_MAX_VAL, SLC_KEY_ENTRY_SIZE,
    SiftScopeListCubeKeyEntry, append_key_payload, bsearch_key_dir, decompress_key_slice,
    fold_val_sample,
};

pub const SIFT_SLC_VER_V2: u16 = 2;
pub const SIFT_SLC_FLAG_DAY_BUCKET: u32 = 1 << 0;
pub const SIFT_SLC_FLAG_PER_FACT: u32 = 1 << 1;

pub(crate) const SIFT_SLPF_MAGIC: u32 = 0x534C_5046; // "SLPF"
pub(crate) const SIFT_SLPF_VER: u16 = 1;
pub const SIFT_SLC_PF_BINS: usize = 5;
const SLPF_HDR_SIZE: usize = 16;
const SLPF_GROUP_SIZE: usize = 40;

#[inline]
pub fn classify_bin5(val: f64, cuts: [f64; 2]) -> usize {
    if val < cuts[0] {
        0
    } else if val == cuts[0] {
        1
    } else if val < cuts[1] {
        2
    } else if val == cuts[1] {
        3
    } else {
        4
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct SiftScopeListCubePfGroup {
    pub val_has_null: [u8; SIFT_SLC_MAX_VAL],
    pub has_bins: [u8; SIFT_SLC_MAX_VAL],
    pub bin_cut: [[f64; 2]; SIFT_SLC_MAX_VAL],
}

impl SiftScopeListCubePfGroup {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.val_has_null);
        out.extend_from_slice(&self.has_bins);
        out.extend_from_slice(&[0u8; 4]);
        for pair in self.bin_cut {
            out.extend_from_slice(&pair[0].to_le_bytes());
            out.extend_from_slice(&pair[1].to_le_bytes());
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let b = le::check_len(bytes, SLPF_GROUP_SIZE, "SiftScopeListCubePfGroup")?;
        Ok(Self {
            val_has_null: [b[0], b[1]],
            has_bins: [b[2], b[3]],
            bin_cut: [
                [le::f64_at(b, 8), le::f64_at(b, 16)],
                [le::f64_at(b, 24), le::f64_at(b, 32)],
            ],
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SiftScopeListCubePfCell {
    pub group_idx: u8,
    pub str_mask: u8,
    pub day: i32,
    pub str_id: [i32; SIFT_SLC_MAX_STR],
    pub fact_count: u64,
    pub val_fact_count: [u64; SIFT_SLC_MAX_VAL],
    pub val_fact_sum: [f64; SIFT_SLC_MAX_VAL],
    pub val_fact_min: [f64; SIFT_SLC_MAX_VAL],
    pub val_fact_max: [f64; SIFT_SLC_MAX_VAL],
    pub val_fact_bins: [[u64; SIFT_SLC_PF_BINS]; SIFT_SLC_MAX_VAL],
    pub member_ords: Vec<u32>,
}

impl SiftScopeListCubePfCell {
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.group_idx);
        out.push(self.str_mask);
        out.extend_from_slice(&[0u8; 2]);
        out.extend_from_slice(&self.day.to_le_bytes());
        for s in self.str_id {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out.extend_from_slice(&self.fact_count.to_le_bytes());
        for c in self.val_fact_count {
            out.extend_from_slice(&c.to_le_bytes());
        }
        for v in self.val_fact_sum {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in self.val_fact_min {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in self.val_fact_max {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for bins in self.val_fact_bins {
            for b in bins {
                out.extend_from_slice(&b.to_le_bytes());
            }
        }
        out.extend_from_slice(&(self.member_ords.len() as u32).to_le_bytes());
        for &ord in &self.member_ords {
            out.extend_from_slice(&ord.to_le_bytes());
        }
    }

    pub(crate) fn decode(bytes: &[u8], off: &mut usize) -> Result<Self, SiftError> {
        const FIXED: usize = 4 + 4 + 12 + 8 + 16 + 16 + 16 + 16 + 80 + 4;
        if bytes.len().saturating_sub(*off) < FIXED {
            return Err(SiftError::corrupt_data("truncated SiftScopeListCubePfCell"));
        }
        let b = &bytes[*off..];
        let group_idx = b[0];
        let str_mask = b[1];
        let day = le::i32_at(b, 4);
        let str_id = [le::i32_at(b, 8), le::i32_at(b, 12), le::i32_at(b, 16)];
        let fact_count = le::u64_at(b, 20);
        let val_fact_count = [le::u64_at(b, 28), le::u64_at(b, 36)];
        let val_fact_sum = [le::f64_at(b, 44), le::f64_at(b, 52)];
        let val_fact_min = [le::f64_at(b, 60), le::f64_at(b, 68)];
        let val_fact_max = [le::f64_at(b, 76), le::f64_at(b, 84)];
        let mut val_fact_bins = [[0u64; SIFT_SLC_PF_BINS]; SIFT_SLC_MAX_VAL];
        let mut bo = 92usize;
        for v in &mut val_fact_bins {
            for slot in v.iter_mut() {
                *slot = le::u64_at(b, bo);
                bo += 8;
            }
        }
        let n_ords = le::u32_at(b, bo) as usize;
        bo += 4;
        let need = bo
            .checked_add(n_ords.saturating_mul(4))
            .ok_or_else(|| SiftError::corrupt_data("SLPF member_ords overflow"))?;
        if need > b.len() {
            return Err(SiftError::corrupt_data("truncated SLPF member_ords"));
        }
        let member_ords: Vec<_> = (0..n_ords).map(|i| le::u32_at(b, bo + i * 4)).collect();
        *off += need;
        Ok(Self {
            group_idx,
            str_mask,
            day,
            str_id,
            fact_count,
            val_fact_count,
            val_fact_sum,
            val_fact_min,
            val_fact_max,
            val_fact_bins,
            member_ords,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SiftScopeListCubePfKey {
    pub members: Vec<i64>,
    pub cells: Vec<SiftScopeListCubePfCell>,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub(crate) struct SlcPfCellKey {
    pub(crate) scope_key: i64,
    pub(crate) group_idx: u8,
    pub(crate) str_mask: u8,
    pub(crate) day: i32,
    pub(crate) str_id: [i32; SIFT_SLC_MAX_STR],
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SlcPfCellAcc {
    pub(crate) fact_count: u64,
    pub(crate) val_fact_count: [u64; SIFT_SLC_MAX_VAL],
    pub(crate) val_fact_sum: [f64; SIFT_SLC_MAX_VAL],
    pub(crate) val_fact_comp: [f64; SIFT_SLC_MAX_VAL],
    pub(crate) val_fact_min: [f64; SIFT_SLC_MAX_VAL],
    pub(crate) val_fact_max: [f64; SIFT_SLC_MAX_VAL],
    pub(crate) val_fact_bins: [[u64; SIFT_SLC_PF_BINS]; SIFT_SLC_MAX_VAL],
    pub(crate) members: HashSet<i64>,
}

pub(crate) fn fold_pf_cell(
    acc: &mut SlcPfCellAcc,
    nval: usize,
    src_members: &[i64],
    c: &SiftScopeListCubePfCell,
) {
    let nval_c = nval.min(SIFT_SLC_MAX_VAL);
    acc.fact_count += c.fact_count;
    for &ord in &c.member_ords {
        if let Some(&mid) = src_members.get(ord as usize) {
            acc.members.insert(mid);
        }
    }
    for v in 0..nval_c {
        fold_val_sample(
            &mut acc.val_fact_count[v],
            &mut acc.val_fact_sum[v],
            &mut acc.val_fact_comp[v],
            &mut acc.val_fact_min[v],
            &mut acc.val_fact_max[v],
            c.val_fact_count[v],
            c.val_fact_sum[v],
            c.val_fact_min[v],
            c.val_fact_max[v],
        );
        for b in 0..SIFT_SLC_PF_BINS {
            acc.val_fact_bins[v][b] += c.val_fact_bins[v][b];
        }
    }
}

pub(crate) fn encode_pf_members<'a>(
    member_sets: impl Iterator<Item = &'a HashSet<i64>>,
    raw: &mut Vec<u8>,
) -> HashMap<i64, u32> {
    let mut mem_set: HashSet<i64> = HashSet::new();
    for ms in member_sets {
        for &m in ms {
            mem_set.insert(m);
        }
    }
    let mut members: Vec<i64> = mem_set.into_iter().collect();
    members.sort_unstable();
    let mem_idx: HashMap<i64, u32> = members
        .iter()
        .enumerate()
        .map(|(idx, &m)| (m, idx as u32))
        .collect();
    raw.extend_from_slice(&(members.len() as u32).to_le_bytes());
    for &m in &members {
        raw.extend_from_slice(&m.to_le_bytes());
    }
    mem_idx
}

pub(crate) fn build_pf_cell_fields(
    group_idx: u8,
    str_mask: u8,
    day: i32,
    str_id: [i32; SIFT_SLC_MAX_STR],
    acc: &SlcPfCellAcc,
    mem_idx: &HashMap<i64, u32>,
) -> SiftScopeListCubePfCell {
    let mut val_fact_sum = [0.0f64; SIFT_SLC_MAX_VAL];
    for (v, slot) in val_fact_sum.iter_mut().enumerate().take(SIFT_SLC_MAX_VAL) {
        *slot = acc.val_fact_sum[v] + acc.val_fact_comp[v];
    }
    let mut member_ords: Vec<u32> = acc
        .members
        .iter()
        .filter_map(|m| mem_idx.get(m).copied())
        .collect();
    member_ords.sort_unstable();
    SiftScopeListCubePfCell {
        group_idx,
        str_mask,
        day,
        str_id,
        fact_count: acc.fact_count,
        val_fact_count: acc.val_fact_count,
        val_fact_sum,
        val_fact_min: acc.val_fact_min,
        val_fact_max: acc.val_fact_max,
        val_fact_bins: acc.val_fact_bins,
        member_ords,
    }
}

pub(crate) fn encode_pf_key_cells(entries: &[(SlcPfCellKey, SlcPfCellAcc)], raw: &mut Vec<u8>) {
    let mem_idx = encode_pf_members(entries.iter().map(|(_, acc)| &acc.members), raw);
    for (k, acc) in entries {
        build_pf_cell_fields(k.group_idx, k.str_mask, k.day, k.str_id, acc, &mem_idx).encode(raw);
    }
}

pub(crate) fn write_pf_trailer(
    groups: &[SiftScopeListCubePfGroup],
    kdir: &[SiftScopeListCubeKeyEntry],
    payload: &[u8],
    out: &mut Vec<u8>,
) {
    let pf_off = out.len() as u64;
    out.extend_from_slice(&SIFT_SLPF_MAGIC.to_le_bytes());
    out.extend_from_slice(&SIFT_SLPF_VER.to_le_bytes());
    out.extend_from_slice(&(groups.len() as u16).to_le_bytes());
    out.extend_from_slice(&(kdir.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for g in groups {
        g.encode(out);
    }
    for ke in kdir {
        ke.encode(out);
    }
    out.extend_from_slice(payload);
    out.extend_from_slice(&pf_off.to_le_bytes());
}

#[derive(Debug)]
pub(crate) struct PfBuilder {
    pub(crate) groups: Vec<SiftScopeListCubePfGroup>,
    pub(crate) cells: HashMap<SlcPfCellKey, SlcPfCellAcc>,
    pub(crate) active: bool,
}

pub(crate) fn pf_masks_for_nstr(nstr: usize) -> &'static [u8] {
    match nstr {
        0 => &[0u8],
        1 => &[0u8, 0b001],
        2 => &[0u8, 0b001, 0b011],
        _ => &[0u8, 0b001, 0b011, 0b111],
    }
}

pub(crate) type PfLocalGroup = (
    [i32; SIFT_SLC_MAX_STR],
    [u32; SIFT_SLC_MAX_VAL],
    [f64; SIFT_SLC_MAX_VAL],
);

pub(crate) fn pf_group_fact_elems(
    mask: u8,
    nval_c: usize,
    elem_str_ids: &[[i32; SIFT_SLC_MAX_STR]],
    elem_vals: &[[Option<f64>; SIFT_SLC_MAX_VAL]],
    local: &mut Vec<PfLocalGroup>,
) {
    local.clear();
    for (sids, vals) in elem_str_ids.iter().zip(elem_vals.iter()) {
        let mut msid = [-1i32; SIFT_SLC_MAX_STR];
        for s in 0..SIFT_SLC_MAX_STR {
            if (mask & (1u8 << s)) != 0 {
                msid[s] = sids[s];
            }
        }
        let pos = if let Some(p) = local.iter().position(|e| e.0 == msid) {
            p
        } else {
            local.push((msid, [0; SIFT_SLC_MAX_VAL], [0.0; SIFT_SLC_MAX_VAL]));
            local.len() - 1
        };
        for v in 0..nval_c {
            if let Some(fv) = vals[v] {
                local[pos].1[v] += 1;
                local[pos].2[v] += fv;
            }
        }
    }
}

pub(crate) fn pf_fold_fact_acc(
    acc: &mut SlcPfCellAcc,
    member_id: i64,
    nval_c: usize,
    pf_grp: &SiftScopeListCubePfGroup,
    vcnt: &[u32; SIFT_SLC_MAX_VAL],
    vsum: &[f64; SIFT_SLC_MAX_VAL],
) -> bool {
    acc.fact_count += 1;
    acc.members.insert(member_id);
    for v in 0..nval_c {
        if vcnt[v] == 0 {
            continue;
        }
        let favg = vsum[v] / f64::from(vcnt[v]);
        if !favg.is_finite() {
            return false;
        }
        fold_val_sample(
            &mut acc.val_fact_count[v],
            &mut acc.val_fact_sum[v],
            &mut acc.val_fact_comp[v],
            &mut acc.val_fact_min[v],
            &mut acc.val_fact_max[v],
            1,
            favg,
            favg,
            favg,
        );
        if pf_grp.has_bins[v] != 0 {
            let b = classify_bin5(favg, pf_grp.bin_cut[v]);
            acc.val_fact_bins[v][b] += 1;
        }
    }
    true
}

impl PfBuilder {
    pub(crate) fn new(ngroups: usize) -> Self {
        Self {
            groups: vec![SiftScopeListCubePfGroup::default(); ngroups],
            cells: HashMap::new(),
            active: false,
        }
    }

    pub(crate) fn set_group_bins(&mut self, group_idx: u8, val_idx: usize, cuts: [f64; 2]) {
        let gi = usize::from(group_idx);
        if gi < self.groups.len() && val_idx < SIFT_SLC_MAX_VAL && cuts[0] < cuts[1] {
            self.groups[gi].has_bins[val_idx] = 1;
            self.groups[gi].bin_cut[val_idx] = cuts;
        }
    }

    pub(crate) fn note_val_null(&mut self, group_idx: u8, val_idx: usize) {
        let gi = usize::from(group_idx);
        if gi < self.groups.len() && val_idx < SIFT_SLC_MAX_VAL {
            self.groups[gi].val_has_null[val_idx] = 1;
        }
    }

    pub(crate) fn add_fact(
        &mut self,
        group_idx: u8,
        nstr: usize,
        nval: usize,
        scope_key: i64,
        member_id: i64,
        day: i32,
        elem_str_ids: &[[i32; SIFT_SLC_MAX_STR]],
        elem_vals: &[[Option<f64>; SIFT_SLC_MAX_VAL]],
    ) -> bool {
        let gi = usize::from(group_idx);
        if gi >= self.groups.len() || elem_str_ids.is_empty() {
            return true;
        }
        self.active = true;
        let masks = pf_masks_for_nstr(nstr);
        let nval_c = nval.min(SIFT_SLC_MAX_VAL);
        let pf_grp = self.groups[gi];
        let mut local: Vec<PfLocalGroup> = Vec::with_capacity(elem_str_ids.len().min(16));
        for &mask in masks {
            pf_group_fact_elems(mask, nval_c, elem_str_ids, elem_vals, &mut local);
            for &(msid, vcnt, vsum) in &local {
                let key = SlcPfCellKey {
                    scope_key,
                    group_idx,
                    str_mask: mask,
                    day,
                    str_id: msid,
                };
                let acc = self.cells.entry(key).or_default();
                if !pf_fold_fact_acc(acc, member_id, nval_c, &pf_grp, &vcnt, &vsum) {
                    return false;
                }
            }
        }
        true
    }

    pub(crate) fn encode_trailer(
        self,
        kept_groups: &[bool],
        group_smap: &[Vec<i32>],
        host: Option<&dyn Host>,
        out: &mut Vec<u8>,
    ) -> Result<(), SiftError> {
        let mut kept: Vec<(SlcPfCellKey, SlcPfCellAcc)> = self
            .cells
            .into_iter()
            .filter_map(|(mut k, acc)| {
                let gi = usize::from(k.group_idx);
                if !kept_groups.get(gi).copied().unwrap_or(false) {
                    return None;
                }
                k.str_id = crate::list_cube::remap_str_ids(&k.str_id, &group_smap[gi])?;
                Some((k, acc))
            })
            .collect();
        sift_host::sort::sort_by_key(&mut kept[..], |a| a.0);

        let mut kdir = Vec::new();
        let mut payload = Vec::new();
        let mut raw = Vec::new();
        for grp in kept.chunk_by(|a, b| a.0.scope_key == b.0.scope_key) {
            let sk = grp[0].0.scope_key;
            raw.clear();
            encode_pf_key_cells(grp, &mut raw);
            kdir.push(append_key_payload(
                &raw,
                sk,
                grp.len() as u32,
                host,
                &mut payload,
            ));
        }
        write_pf_trailer(&self.groups, &kdir, &payload, out);
        Ok(())
    }
}

#[derive(Debug)]
pub struct PfReader<'a> {
    bytes: &'a [u8],
    pub groups: Vec<SiftScopeListCubePfGroup>,
    pub nkeys: u32,
    key_dir_off: usize,
    payload_off: usize,
    end_off: usize,
}

impl<'a> PfReader<'a> {
    pub fn open(bytes: &'a [u8]) -> Result<Self, SiftError> {
        if bytes.len() < 8 + SLPF_HDR_SIZE {
            return Err(SiftError::corrupt_data("truncated SLPF trailer"));
        }
        let end_off = bytes.len() - 8;
        let pf_off = le::u64_at(bytes, end_off) as usize;
        if pf_off + SLPF_HDR_SIZE > end_off {
            return Err(SiftError::corrupt_data("invalid SLPF trailer offset"));
        }
        let magic = le::u32_at(bytes, pf_off);
        let ver = le::u16_at(bytes, pf_off + 4);
        let ngroups = le::u16_at(bytes, pf_off + 6);
        let nkeys = le::u32_at(bytes, pf_off + 8);
        if magic != SIFT_SLPF_MAGIC
            || ver != SIFT_SLPF_VER
            || ngroups == 0
            || usize::from(ngroups) > SIFT_SLC_MAX_GROUPS
        {
            return Err(SiftError::corrupt_data("invalid SLPF header"));
        }
        let groups_off = pf_off + SLPF_HDR_SIZE;
        let key_dir_off = groups_off + usize::from(ngroups) * SLPF_GROUP_SIZE;
        let payload_off = key_dir_off + (nkeys as usize) * SLC_KEY_ENTRY_SIZE;
        if payload_off > end_off {
            return Err(SiftError::corrupt_data(
                "SLPF offsets exceed section length",
            ));
        }
        let mut groups = Vec::with_capacity(usize::from(ngroups));
        for g in 0..usize::from(ngroups) {
            let at = groups_off + g * SLPF_GROUP_SIZE;
            groups.push(SiftScopeListCubePfGroup::decode(
                &bytes[at..at + SLPF_GROUP_SIZE],
            )?);
        }
        Ok(Self {
            bytes,
            groups,
            nkeys,
            key_dir_off,
            payload_off,
            end_off,
        })
    }

    pub(crate) fn key_entry(&self, idx: u32) -> Result<SiftScopeListCubeKeyEntry, SiftError> {
        if idx >= self.nkeys {
            return Err(SiftError::corrupt_data("SLPF key index out of range"));
        }
        let at = self.key_dir_off + (idx as usize) * SLC_KEY_ENTRY_SIZE;
        SiftScopeListCubeKeyEntry::decode(&self.bytes[at..at + SLC_KEY_ENTRY_SIZE])
    }

    pub fn read_key(
        &self,
        scope_key: i64,
        host: Option<&dyn Host>,
    ) -> Result<Option<SiftScopeListCubePfKey>, SiftError> {
        let Some(ke) = bsearch_key_dir(self.nkeys, scope_key, |idx| self.key_entry(idx))? else {
            return Ok(None);
        };
        let start = self
            .payload_off
            .checked_add(ke.off as usize)
            .ok_or_else(|| SiftError::corrupt_data("SLPF payload offset overflow"))?;
        let end = start
            .checked_add(ke.comp_len as usize)
            .ok_or_else(|| SiftError::corrupt_data("SLPF payload end overflow"))?;
        if end > self.end_off {
            return Err(SiftError::corrupt_data("SLPF payload out of bounds"));
        }
        let mut scratch = Vec::new();
        let raw = decompress_key_slice(self.bytes, start, end, &ke, host, &mut scratch)?;
        if raw.len() < 4 {
            return Err(SiftError::corrupt_data("truncated SLPF member count"));
        }
        let nmembers = le::u32_at(raw, 0) as usize;
        let mut off = 4usize;
        let mem_end = off
            .checked_add(nmembers.saturating_mul(8))
            .ok_or_else(|| SiftError::corrupt_data("SLPF member array overflow"))?;
        if mem_end > raw.len() {
            return Err(SiftError::corrupt_data("truncated SLPF members"));
        }
        let members: Vec<_> = (0..nmembers)
            .map(|i| le::i64_at(raw, off + i * 8))
            .collect();
        off = mem_end;
        let cells: Vec<_> = (0..ke.ncells)
            .map(|_| SiftScopeListCubePfCell::decode(raw, &mut off))
            .collect::<Result<_, _>>()?;
        Ok(Some(SiftScopeListCubePfKey { members, cells }))
    }
}
