//! Format 2.5 `SEC_SCOPE_LIST_CUBE` (`0x0425`, `SLC1` v1): per-scope-key,
//! per-month dictionary-coded unnest/enum cube builder, binary reader, and
//! multi-source merger matching `src/col/f2/cube/list_cube.{h,c}`.
//!
//! Exact on-disk struct sizes verified against C ABI:
//! - `SiftScopeListCubeHdr`: `64` bytes
//! - `SiftScopeListCubeGroup`: `22` bytes
//! - `SiftScopeListCubeKeyEntry`: `32` bytes
//! - `SiftScopeListCubeCell`: `96` bytes (`elem_count` at offset `24`)

use std::collections::HashMap;

use sift_host::{Host, SiftError};

use crate::le;
use crate::list_cube_pf::{
    PfBuilder, PfReader, SIFT_SLC_FLAG_DAY_BUCKET, SIFT_SLC_FLAG_PER_FACT, SIFT_SLC_VER_V2,
    SiftScopeListCubePfGroup, SiftScopeListCubePfKey,
};
use crate::lz4;

pub(crate) const SIFT_SLC_MAGIC: u32 = 0x534C_4331; // "SLC1"
pub(crate) const SIFT_SLC_VER: u16 = 1;
pub(crate) const SIFT_SLC_MAX_GROUPS: usize = 4;
pub(crate) const SIFT_SLC_MAX_STR: usize = 3;
pub(crate) const SIFT_SLC_MAX_VAL: usize = 2;
pub(crate) const SIFT_SLC_MAX_STRINGS: usize = 65_536;
pub(crate) const SIFT_SLC_MAX_CELLS: usize = 262_144;
pub(crate) const SIFT_SLC_MAX_CELLS_V2: usize = 8_388_608;
pub(crate) const SIFT_SLC_KEY_LZ4: u32 = 1;

pub const SLC_HDR_SIZE: usize = 64;
pub const SLC_GROUP_SIZE: usize = 22;
pub const SLC_KEY_ENTRY_SIZE: usize = 32;
pub const SLC_CELL_SIZE: usize = 96;
pub const SLC_GROUP_COMPLETE: u8 = 1;
pub const SLC_GROUP_LIST_LOOKUP: u8 = 2;

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeListCubeGroup {
    pub parent_leaf: u16,
    pub nstr: u8,
    pub nval: u8,
    pub complete: u8,
    pub str_leaf: [u16; SIFT_SLC_MAX_STR],
    pub val_leaf: [u16; SIFT_SLC_MAX_VAL],
    pub val_is_float: [u8; SIFT_SLC_MAX_VAL],
}

sift_f2_wire::impl_seq_wire_codec!(vec_encode SiftScopeListCubeGroup, SLC_GROUP_SIZE, {
    parent_leaf,
    nstr,
    nval,
    complete,
    pad(3),
    str_leaf,
    val_leaf,
    val_is_float,
    pad(2),
});

impl SiftScopeListCubeGroup {
    #[inline]
    pub const fn is_complete(self) -> bool {
        (self.complete & SLC_GROUP_COMPLETE) != 0
    }

    #[inline]
    pub fn invalidate(&mut self) {
        self.complete &= !SLC_GROUP_COMPLETE;
    }

    #[inline]
    pub(crate) fn schema_matches(&self, other: &Self) -> bool {
        self.parent_leaf == other.parent_leaf
            && self.nstr == other.nstr
            && self.nval == other.nval
            && (self.complete & SLC_GROUP_LIST_LOOKUP) == (other.complete & SLC_GROUP_LIST_LOOKUP)
            && self.str_leaf == other.str_leaf
            && self.val_leaf == other.val_leaf
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeListCubeHdr {
    pub magic: u32,
    pub version: u16,
    pub ngroups: u16,
    pub nkeys: u32,
    pub nstrings: u32,
    pub flags: u32,
    pub groups_off: u64,
    pub dict_off: u64,
    pub dict_bytes: u64,
    pub key_dir_off: u64,
    pub payload_off: u64,
}

sift_f2_wire::impl_seq_wire_codec!(vec_encode SiftScopeListCubeHdr, SLC_HDR_SIZE, {
    magic,
    version,
    ngroups,
    nkeys,
    nstrings,
    flags,
    pad(4),
    groups_off,
    dict_off,
    dict_bytes,
    key_dir_off,
    payload_off,
});

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeListCubeKeyEntry {
    pub scope_key: i64,
    pub off: u64,
    pub comp_len: u32,
    pub raw_len: u32,
    pub ncells: u32,
    pub flags: u32,
}

sift_f2_wire::impl_seq_wire_codec!(vec_encode SiftScopeListCubeKeyEntry, SLC_KEY_ENTRY_SIZE, {
    scope_key,
    off,
    comp_len,
    raw_len,
    ncells,
    flags,
});

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct SiftScopeListCubeCell {
    pub group_idx: u8,
    pub month: i32,
    pub str_id: [i32; SIFT_SLC_MAX_STR],
    pub elem_count: u64,
    pub val_count: [u64; SIFT_SLC_MAX_VAL],
    pub val_sum: [f64; SIFT_SLC_MAX_VAL],
    pub val_min: [f64; SIFT_SLC_MAX_VAL],
    pub val_max: [f64; SIFT_SLC_MAX_VAL],
}

sift_f2_wire::impl_seq_wire_codec!(vec_encode SiftScopeListCubeCell, SLC_CELL_SIZE, {
    group_idx,
    pad(3),
    month,
    str_id,
    pad(4),
    elem_count,
    val_count,
    val_sum,
    val_min,
    val_max,
});

// ---------------------------------------------------------------------------
// Builder (`sift_slc_builder_*`)
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
struct SlcCellKey {
    scope_key: i64,
    group_idx: u8,
    month: i32,
    str_id: [i32; SIFT_SLC_MAX_STR],
}

#[inline]
fn add_single_val(entry: &mut SlcCellAcc, v: usize, val: f64) {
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

#[derive(Clone, Debug, Default)]
struct SlcCellAcc {
    elem_count: u64,
    val_count: [u64; SIFT_SLC_MAX_VAL],
    val_sum: [f64; SIFT_SLC_MAX_VAL],
    val_comp: [f64; SIFT_SLC_MAX_VAL],
    val_min: [f64; SIFT_SLC_MAX_VAL],
    val_max: [f64; SIFT_SLC_MAX_VAL],
}

#[inline]
pub(crate) fn kahan_add(sum: &mut f64, comp: &mut f64, v: f64) {
    let t = *sum + v;
    if sum.abs() >= v.abs() {
        *comp += (*sum - t) + v;
    } else {
        *comp += (v - t) + *sum;
    }
    *sum = t;
}

#[inline]
pub(crate) fn fold_val_sample(
    cnt: &mut u64,
    sum: &mut f64,
    comp: &mut f64,
    mn: &mut f64,
    mx: &mut f64,
    add_cnt: u64,
    add_sum: f64,
    add_min: f64,
    add_max: f64,
) {
    if add_cnt == 0 {
        return;
    }
    if *cnt == 0 {
        *mn = add_min;
        *mx = add_max;
    } else {
        if add_min < *mn {
            *mn = add_min;
        }
        if add_max > *mx {
            *mx = add_max;
        }
    }
    *cnt += add_cnt;
    kahan_add(sum, comp, add_sum);
}

pub(crate) fn append_key_payload(
    raw: &[u8],
    scope_key: i64,
    ncells: u32,
    host: Option<&dyn Host>,
    payload: &mut Vec<u8>,
) -> SiftScopeListCubeKeyEntry {
    let raw_len = raw.len() as u32;
    let off = payload.len() as u64;
    let (comp_len, flags) = if let Some(h) = host
        && let Some(comp) = lz4::try_compress(h, raw)
    {
        payload.extend_from_slice(&comp);
        (comp.len() as u32, SIFT_SLC_KEY_LZ4)
    } else {
        payload.extend_from_slice(raw);
        (raw_len, 0)
    };
    SiftScopeListCubeKeyEntry {
        scope_key,
        off,
        comp_len,
        raw_len,
        ncells,
        flags,
    }
}

pub(crate) fn bsearch_key_dir(
    nkeys: u32,
    scope_key: i64,
    entry_at: impl Fn(u32) -> Result<SiftScopeListCubeKeyEntry, SiftError>,
) -> Result<Option<SiftScopeListCubeKeyEntry>, SiftError> {
    let mut found = None;
    let _ = sift_host::sort::try_binary_search_u64(0, u64::from(nkeys), |mid| {
        let ke = entry_at(mid as u32)?;
        let ord = ke.scope_key.cmp(&scope_key);
        if ord == core::cmp::Ordering::Equal {
            found = Some(ke);
        }
        Ok(ord)
    })?;
    Ok(found)
}

pub(crate) fn decompress_key_slice<'a>(
    bytes: &'a [u8],
    start: usize,
    end: usize,
    ke: &SiftScopeListCubeKeyEntry,
    host: Option<&dyn Host>,
    scratch: &'a mut Vec<u8>,
) -> Result<&'a [u8], SiftError> {
    if (ke.flags & SIFT_SLC_KEY_LZ4) != 0 {
        let h = host.ok_or_else(|| {
            SiftError::unsupported(
                "LZ4 SLC key requires Host decompression",
                "Pass a Host supporting LZ4.",
            )
        })?;
        scratch.resize(ke.raw_len as usize, 0);
        lz4::decompress_exact(h, &bytes[start..end], scratch)?;
        Ok(scratch.as_slice())
    } else {
        Ok(&bytes[start..end])
    }
}

pub(crate) fn remap_str_ids(
    src: &[i32; SIFT_SLC_MAX_STR],
    smap: &[i32],
) -> Option<[i32; SIFT_SLC_MAX_STR]> {
    let mut mapped = [-1i32; SIFT_SLC_MAX_STR];
    for (s, slot) in mapped.iter_mut().enumerate().take(SIFT_SLC_MAX_STR) {
        let old_id = src[s];
        if old_id < 0 {
            *slot = -1;
        } else if (old_id as usize) >= smap.len() || smap[old_id as usize] < 0 {
            return None;
        } else {
            *slot = smap[old_id as usize];
        }
    }
    Some(mapped)
}

/// Builder for `SEC_SCOPE_LIST_CUBE` (`SLC1` v1/v2).
#[derive(Debug)]
pub struct ListCubeBuilder {
    groups: Vec<SiftScopeListCubeGroup>,
    strings: Vec<Vec<u8>>,
    str_map: HashMap<Vec<u8>, i32>,
    cells: HashMap<SlcCellKey, SlcCellAcc>,
    day_bucketed: bool,
    pf: PfBuilder,
}

impl ListCubeBuilder {
    pub fn new(groups: &[SiftScopeListCubeGroup]) -> Self {
        let take = groups.len().min(SIFT_SLC_MAX_GROUPS);
        Self {
            groups: groups[..take].to_vec(),
            strings: Vec::new(),
            str_map: HashMap::new(),
            cells: HashMap::new(),
            day_bucketed: false,
            pf: PfBuilder::new(take),
        }
    }

    pub fn set_day_bucketed(&mut self, yes: bool) {
        self.day_bucketed = yes;
    }

    pub fn set_group_bins(&mut self, group_idx: u8, val_idx: usize, cuts: [f64; 2]) {
        self.pf.set_group_bins(group_idx, val_idx, cuts);
    }

    pub fn invalidate(&mut self, group_idx: u8) {
        if let Some(g) = self.groups.get_mut(usize::from(group_idx)) {
            g.invalidate();
        }
    }

    pub fn add_fact(
        &mut self,
        group_idx: u8,
        scope_key: i64,
        member_id: i64,
        day: i32,
        elem_strs: &[[Option<&[u8]>; SIFT_SLC_MAX_STR]],
        elem_vals: &[[Option<f64>; SIFT_SLC_MAX_VAL]],
    ) {
        let g_idx = usize::from(group_idx);
        if g_idx >= self.groups.len() || !self.groups[g_idx].is_complete() || elem_strs.is_empty() {
            return;
        }
        let nstr = usize::from(self.groups[g_idx].nstr);
        let nval = usize::from(self.groups[g_idx].nval);
        let mut sids = Vec::with_capacity(elem_strs.len());
        let max_cells = if self.day_bucketed {
            SIFT_SLC_MAX_CELLS_V2
        } else {
            SIFT_SLC_MAX_CELLS
        };
        for (strs, vals) in elem_strs.iter().zip(elem_vals.iter()) {
            let mut str_id = [-1i32; SIFT_SLC_MAX_STR];
            for (i, slot) in str_id.iter_mut().enumerate().take(SIFT_SLC_MAX_STR) {
                if i < nstr
                    && let Some(s) = strs[i]
                {
                    match self.intern_bytes(s) {
                        Some(id) => *slot = id,
                        None => {
                            self.groups[g_idx].invalidate();
                            return;
                        }
                    }
                }
            }
            let key = SlcCellKey {
                scope_key,
                group_idx,
                month: day,
                str_id,
            };
            if !self.cells.contains_key(&key) && self.cells.len() >= max_cells {
                self.groups[g_idx].invalidate();
                return;
            }
            let entry = self.cells.entry(key).or_default();
            entry.elem_count += 1;
            for (v, val_opt) in vals
                .iter()
                .copied()
                .enumerate()
                .take(nval.min(SIFT_SLC_MAX_VAL))
            {
                let Some(val) = val_opt else {
                    self.pf.note_val_null(group_idx, v);
                    continue;
                };
                if !val.is_finite() {
                    self.groups[g_idx].invalidate();
                    return;
                }
                add_single_val(entry, v, val);
            }
            sids.push(str_id);
        }
        if self.day_bucketed
            && !self.pf.add_fact(
                group_idx, nstr, nval, scope_key, member_id, day, &sids, elem_vals,
            )
        {
            self.groups[g_idx].invalidate();
        }
    }

    fn intern_bytes(&mut self, s: &[u8]) -> Option<i32> {
        if let Some(&id) = self.str_map.get(s) {
            return Some(id);
        }
        if self.strings.len() >= SIFT_SLC_MAX_STRINGS {
            return None;
        }
        let id = self.strings.len() as i32;
        let owned = s.to_vec();
        self.strings.push(owned.clone());
        self.str_map.insert(owned, id);
        Some(id)
    }

    pub fn add(
        &mut self,
        group_idx: u8,
        scope_key: i64,
        month: i32,
        strs: &[Option<&[u8]>],
        vals: &[Option<f64>],
    ) {
        let g_idx = usize::from(group_idx);
        if g_idx >= self.groups.len() || !self.groups[g_idx].is_complete() {
            return;
        }
        let nstr = usize::from(self.groups[g_idx].nstr);
        let nval = usize::from(self.groups[g_idx].nval);
        let mut str_id = [-1i32; SIFT_SLC_MAX_STR];
        for (i, slot) in str_id.iter_mut().enumerate().take(SIFT_SLC_MAX_STR) {
            if i < nstr
                && let Some(Some(s)) = strs.get(i)
            {
                match self.intern_bytes(s) {
                    Some(id) => *slot = id,
                    None => {
                        self.groups[g_idx].invalidate();
                        return;
                    }
                }
            }
        }
        let key = SlcCellKey {
            scope_key,
            group_idx,
            month,
            str_id,
        };
        if !self.cells.contains_key(&key) && self.cells.len() >= SIFT_SLC_MAX_CELLS {
            self.groups[g_idx].invalidate();
            return;
        }
        let entry = self.cells.entry(key).or_default();
        entry.elem_count += 1;
        for v in 0..nval.min(SIFT_SLC_MAX_VAL) {
            let Some(Some(val)) = vals.get(v).copied() else {
                continue;
            };
            if !val.is_finite() {
                self.groups[g_idx].invalidate();
                return;
            }
            add_single_val(entry, v, val);
        }
    }

    fn merge_cell(
        &mut self,
        gidx: u8,
        scope_key: i64,
        month: i32,
        str_id: [i32; SIFT_SLC_MAX_STR],
        c: &SiftScopeListCubeCell,
    ) {
        let gi = usize::from(gidx);
        if gi >= self.groups.len() || !self.groups[gi].is_complete() {
            return;
        }
        let key = SlcCellKey {
            scope_key,
            group_idx: gidx,
            month,
            str_id,
        };
        let max_cells = if self.day_bucketed {
            SIFT_SLC_MAX_CELLS_V2
        } else {
            SIFT_SLC_MAX_CELLS
        };
        if !self.cells.contains_key(&key) && self.cells.len() >= max_cells {
            self.groups[gi].invalidate();
            return;
        }
        let nval = usize::from(self.groups[gi].nval).min(SIFT_SLC_MAX_VAL);
        let entry = self.cells.entry(key).or_default();
        entry.elem_count += c.elem_count;
        for v in 0..nval {
            fold_val_sample(
                &mut entry.val_count[v],
                &mut entry.val_sum[v],
                &mut entry.val_comp[v],
                &mut entry.val_min[v],
                &mut entry.val_max[v],
                c.val_count[v],
                c.val_sum[v],
                c.val_min[v],
                c.val_max[v],
            );
        }
    }

    /// Serializes the `SLC1` section matching `sift_slc_builder_finish`.
    /// Returns `Ok(None)` when no group remains complete.
    pub fn finish(self, host: Option<&dyn Host>) -> Result<Option<Vec<u8>>, SiftError> {
        if self.groups.is_empty() || !self.groups.iter().any(|g| g.is_complete()) {
            return Ok(None);
        }
        let mut kept: Vec<(SlcCellKey, SlcCellAcc)> = self
            .cells
            .into_iter()
            .filter(|(k, _)| self.groups[usize::from(k.group_idx)].is_complete())
            .collect();
        sift_host::sort::sort_by_key(&mut kept[..], |a| a.0);

        let mut kdir = Vec::new();
        let mut payload = Vec::new();
        let mut i = 0usize;
        while i < kept.len() {
            let sk = kept[i].0.scope_key;
            let mut j = i;
            while j < kept.len() && kept[j].0.scope_key == sk {
                j += 1;
            }
            let nc = j - i;
            let mut raw = Vec::with_capacity(nc * SLC_CELL_SIZE);
            for (k, acc) in &kept[i..j] {
                let mut val_sum = [0.0f64; SIFT_SLC_MAX_VAL];
                for (v, slot) in val_sum.iter_mut().enumerate().take(SIFT_SLC_MAX_VAL) {
                    *slot = acc.val_sum[v] + acc.val_comp[v];
                }
                let cell = SiftScopeListCubeCell {
                    group_idx: k.group_idx,
                    month: k.month,
                    str_id: k.str_id,
                    elem_count: acc.elem_count,
                    val_count: acc.val_count,
                    val_sum,
                    val_min: acc.val_min,
                    val_max: acc.val_max,
                };
                cell.encode(&mut raw);
            }
            kdir.push(append_key_payload(&raw, sk, nc as u32, host, &mut payload));
            i = j;
        }

        let mut dict_offs = Vec::with_capacity(self.strings.len() + 1);
        let mut dict_bytes = 0u64;
        for s in &self.strings {
            dict_offs.push(dict_bytes as u32);
            dict_bytes += s.len() as u64;
        }
        dict_offs.push(dict_bytes as u32);

        let groups_off = SLC_HDR_SIZE as u64;
        let dict_off = groups_off + (self.groups.len() * SLC_GROUP_SIZE) as u64;
        let key_dir_off = dict_off + (dict_offs.len() * 4) as u64 + dict_bytes;
        let payload_off = key_dir_off + (kdir.len() * SLC_KEY_ENTRY_SIZE) as u64;

        let is_v2 = self.day_bucketed || self.pf.active;
        let mut hdr_flags = 0u32;
        if self.day_bucketed {
            hdr_flags |= SIFT_SLC_FLAG_DAY_BUCKET;
        }
        if self.pf.active {
            hdr_flags |= SIFT_SLC_FLAG_PER_FACT;
        }
        let hdr = SiftScopeListCubeHdr {
            magic: SIFT_SLC_MAGIC,
            version: if is_v2 { SIFT_SLC_VER_V2 } else { SIFT_SLC_VER },
            ngroups: self.groups.len() as u16,
            nkeys: kdir.len() as u32,
            nstrings: self.strings.len() as u32,
            flags: hdr_flags,
            groups_off,
            dict_off,
            dict_bytes,
            key_dir_off,
            payload_off,
        };
        let mut out = Vec::with_capacity(payload_off as usize + payload.len());
        hdr.encode(&mut out);
        for g in &self.groups {
            g.encode(&mut out);
        }
        for o in &dict_offs {
            out.extend_from_slice(&o.to_le_bytes());
        }
        for s in &self.strings {
            out.extend_from_slice(s);
        }
        for ke in &kdir {
            ke.encode(&mut out);
        }
        out.extend_from_slice(&payload);
        if self.pf.active {
            let kept_groups: Vec<bool> = self.groups.iter().map(|g| g.is_complete()).collect();
            self.pf.encode_trailer(&kept_groups, host, &mut out)?;
        }
        Ok(Some(out))
    }
}

// ---------------------------------------------------------------------------
// Reader & Multi-Source Merger (`sift_slc_read_*`, `sift_slc_merge`)
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct ListCubeReader<'a> {
    bytes: &'a [u8],
    pub hdr: SiftScopeListCubeHdr,
    pub groups: Vec<SiftScopeListCubeGroup>,
    pf: Option<PfReader<'a>>,
}

impl<'a> ListCubeReader<'a> {
    pub fn open(bytes: &'a [u8]) -> Result<Self, SiftError> {
        let hdr = SiftScopeListCubeHdr::decode(bytes)?;
        if hdr.magic != SIFT_SLC_MAGIC
            || (hdr.version != SIFT_SLC_VER && hdr.version != SIFT_SLC_VER_V2)
            || hdr.ngroups == 0
            || usize::from(hdr.ngroups) > SIFT_SLC_MAX_GROUPS
        {
            return Err(SiftError::corrupt_data(
                "invalid SLC1 header magic/version/ngroups",
            ));
        }
        let sec_len = bytes.len() as u64;
        let groups_end = hdr
            .groups_off
            .saturating_add(u64::from(hdr.ngroups) * SLC_GROUP_SIZE as u64);
        let dict_end = hdr
            .dict_off
            .saturating_add((u64::from(hdr.nstrings) + 1) * 4)
            .saturating_add(hdr.dict_bytes);
        let kdir_end = hdr
            .key_dir_off
            .saturating_add(u64::from(hdr.nkeys) * SLC_KEY_ENTRY_SIZE as u64);
        if groups_end > sec_len
            || dict_end > sec_len
            || kdir_end > sec_len
            || hdr.payload_off > sec_len
        {
            return Err(SiftError::corrupt_data(
                "SLC1 section offsets exceed section length",
            ));
        }
        let mut groups = Vec::with_capacity(usize::from(hdr.ngroups));
        for g in 0..usize::from(hdr.ngroups) {
            let at = hdr.groups_off as usize + g * SLC_GROUP_SIZE;
            groups.push(SiftScopeListCubeGroup::decode(
                &bytes[at..at + SLC_GROUP_SIZE],
            )?);
        }
        let pf = if hdr.version == SIFT_SLC_VER_V2 && (hdr.flags & SIFT_SLC_FLAG_PER_FACT) != 0 {
            let pr = PfReader::open(bytes)?;
            if pr.groups.len() != groups.len() {
                return Err(SiftError::corrupt_data("SLPF group count mismatch"));
            }
            Some(pr)
        } else {
            None
        };
        Ok(Self {
            bytes,
            hdr,
            groups,
            pf,
        })
    }

    #[inline]
    pub fn is_day_bucketed(&self) -> bool {
        self.hdr.version == SIFT_SLC_VER_V2 && (self.hdr.flags & SIFT_SLC_FLAG_DAY_BUCKET) != 0
    }

    #[inline]
    pub fn has_per_fact(&self) -> bool {
        self.pf.is_some()
    }

    #[inline]
    pub fn pf_groups(&self) -> Option<&[SiftScopeListCubePfGroup]> {
        self.pf.as_ref().map(|p| p.groups.as_slice())
    }

    pub fn read_pf_key(
        &self,
        scope_key: i64,
        host: Option<&dyn Host>,
    ) -> Result<Option<SiftScopeListCubePfKey>, SiftError> {
        let Some(ref pf) = self.pf else {
            return Ok(None);
        };
        pf.read_key(scope_key, host)
    }

    pub fn read_dict(&self) -> Result<Vec<&'a [u8]>, SiftError> {
        let n = self.hdr.nstrings as usize;
        let offs_start = self.hdr.dict_off as usize;
        let data_start = offs_start + (n + 1) * 4;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let s0 = le::u32_at(self.bytes, offs_start + i * 4) as usize;
            let s1 = le::u32_at(self.bytes, offs_start + (i + 1) * 4) as usize;
            if s0 > s1 || s1 as u64 > self.hdr.dict_bytes {
                return Err(SiftError::corrupt_data(
                    "invalid SLC1 dictionary offset range",
                ));
            }
            out.push(&self.bytes[data_start + s0..data_start + s1]);
        }
        Ok(out)
    }

    pub fn key_entry(&self, idx: u32) -> Result<SiftScopeListCubeKeyEntry, SiftError> {
        if idx >= self.hdr.nkeys {
            return Err(SiftError::corrupt_data("SLC1 key index out of range"));
        }
        let at = self.hdr.key_dir_off as usize + (idx as usize) * SLC_KEY_ENTRY_SIZE;
        SiftScopeListCubeKeyEntry::decode(&self.bytes[at..at + SLC_KEY_ENTRY_SIZE])
    }

    pub fn read_key(
        &self,
        scope_key: i64,
        host: Option<&dyn Host>,
    ) -> Result<Vec<SiftScopeListCubeCell>, SiftError> {
        let Some(ke) = bsearch_key_dir(self.hdr.nkeys, scope_key, |idx| self.key_entry(idx))?
        else {
            return Ok(Vec::new());
        };
        if ke.ncells == 0 {
            return Ok(Vec::new());
        }
        let start = self
            .hdr
            .payload_off
            .checked_add(ke.off)
            .ok_or_else(|| SiftError::corrupt_data("SLC1 key payload offset overflow"))?;
        let end = start
            .checked_add(u64::from(ke.comp_len))
            .ok_or_else(|| SiftError::corrupt_data("SLC1 key payload end overflow"))?;
        if end > self.bytes.len() as u64
            || ke.raw_len as usize != (ke.ncells as usize) * SLC_CELL_SIZE
        {
            return Err(SiftError::corrupt_data("SLC1 key entry length mismatch"));
        }
        let mut scratch = Vec::new();
        let raw = decompress_key_slice(
            self.bytes,
            start as usize,
            end as usize,
            &ke,
            host,
            &mut scratch,
        )?;
        let mut cells = Vec::with_capacity(ke.ncells as usize);
        for c in 0..ke.ncells as usize {
            cells.push(SiftScopeListCubeCell::decode(
                &raw[c * SLC_CELL_SIZE..(c + 1) * SLC_CELL_SIZE],
            )?);
        }
        Ok(cells)
    }
}

/// Merges multiple `SLC1` list-cube sections into one (`sift_slc_merge`).
pub fn merge_list_cubes(
    sources: &[&[u8]],
    host: Option<&dyn Host>,
) -> Result<Option<Vec<u8>>, SiftError> {
    if sources.is_empty() {
        return Ok(None);
    }
    let mut readers = Vec::with_capacity(sources.len());
    for &src in sources {
        if src.is_empty() {
            return Ok(None);
        }
        readers.push(ListCubeReader::open(src)?);
    }
    // Intersect groups across sources by schema so optional groups (e.g. a
    // `list_lookup` group absent from one participant or older segment) are
    // dropped cleanly rather than failing the merge.
    let mut out_groups: Vec<SiftScopeListCubeGroup> = Vec::new();
    let mut src_to_out: Vec<Vec<Option<u8>>> = readers
        .iter()
        .map(|r| vec![None; r.groups.len()])
        .collect();
    for (gi0, g0) in readers[0].groups.iter().enumerate() {
        let mut matched = Vec::with_capacity(readers.len());
        matched.push(gi0);
        let mut combined = *g0;
        let mut all_have = true;
        for r in &readers[1..] {
            if let Some((gi, g)) = r
                .groups
                .iter()
                .enumerate()
                .find(|(_, g)| g0.schema_matches(g))
            {
                if !g.is_complete() {
                    combined.invalidate();
                }
                matched.push(gi);
            } else {
                all_have = false;
                break;
            }
        }
        if all_have {
            let out_gi = out_groups.len() as u8;
            out_groups.push(combined);
            for (ri, src_gi) in matched.into_iter().enumerate() {
                src_to_out[ri][src_gi] = Some(out_gi);
            }
        }
    }
    if out_groups.is_empty() || !out_groups.iter().any(|g| g.is_complete()) {
        return Ok(None);
    }
    let all_day = readers.iter().all(|r| r.is_day_bucketed());
    let all_pf = all_day && readers.iter().all(|r| r.has_per_fact());
    let mut builder = ListCubeBuilder::new(&out_groups);
    builder.set_day_bucketed(all_day);
    if all_pf {
        for (ri, r) in readers.iter().enumerate() {
            if let Some(pgs) = r.pf_groups() {
                for (src_gi, pg) in pgs.iter().enumerate() {
                    let Some(out_gi) = src_to_out[ri].get(src_gi).copied().flatten() else {
                        continue;
                    };
                    for v in 0..SIFT_SLC_MAX_VAL {
                        if pg.val_has_null[v] != 0 {
                            builder.pf.note_val_null(out_gi, v);
                        }
                        if pg.has_bins[v] != 0 {
                            builder.pf.set_group_bins(out_gi, v, pg.bin_cut[v]);
                        }
                    }
                }
            }
        }
    }
    for (ri, r) in readers.iter().enumerate() {
        let dict = r.read_dict()?;
        let smap: Vec<_> = (dict)
            .into_iter()
            .map(|s| builder.intern_bytes(s).unwrap_or(-2))
            .collect();
        for ki in 0..r.hdr.nkeys {
            let ke = r.key_entry(ki)?;
            let cells = r.read_key(ke.scope_key, host)?;
            for cell in &cells {
                let Some(out_gi) = src_to_out[ri]
                    .get(usize::from(cell.group_idx))
                    .copied()
                    .flatten()
                else {
                    continue;
                };
                let gi = usize::from(out_gi);
                if gi >= builder.groups.len() || !builder.groups[gi].is_complete() {
                    continue;
                }
                let Some(mapped) = remap_str_ids(&cell.str_id, &smap) else {
                    builder.groups[gi].invalidate();
                    continue;
                };
                let time_b = if !all_day && r.is_day_bucketed() {
                    crate::shape::scope_month_of(crate::shape::scope_day_start(cell.month))
                } else {
                    cell.month
                };
                builder.merge_cell(out_gi, ke.scope_key, time_b, mapped, cell);
            }
        }
        if all_pf && let Some(ref pf) = r.pf {
            for ki in 0..pf.nkeys {
                let ke = pf.key_entry(ki)?;
                let Some(pk) = pf.read_key(ke.scope_key, host)? else {
                    continue;
                };
                for cell in &pk.cells {
                    let Some(out_gi) = src_to_out[ri]
                        .get(usize::from(cell.group_idx))
                        .copied()
                        .flatten()
                    else {
                        continue;
                    };
                    let gi = usize::from(out_gi);
                    if gi >= builder.groups.len() || !builder.groups[gi].is_complete() {
                        continue;
                    }
                    let Some(mapped) = remap_str_ids(&cell.str_id, &smap) else {
                        builder.groups[gi].invalidate();
                        continue;
                    };
                    if !builder.pf.merge_cell(
                        out_gi,
                        usize::from(builder.groups[gi].nval),
                        ke.scope_key,
                        mapped,
                        &pk.members,
                        cell,
                    ) {
                        builder.groups[gi].invalidate();
                    }
                }
            }
        }
    }
    builder.finish(host)
}
