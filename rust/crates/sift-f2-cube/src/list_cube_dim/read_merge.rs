//! Reader and multi-source streaming merger for the `SLCD` dim-stratified
//! trailer of `SEC_SCOPE_LIST_CUBE` (`SLC1` v2).

use std::collections::HashMap;
use std::hash::Hash;

use sift_host::{Host, SiftError};

use super::{
    DimElemKey, DimPfKey, SIFT_SLCD_MAGIC, SIFT_SLCD_VER, SLCD_DESC_SIZE, SLCD_ELEM_CELL_SIZE, SLCD_HDR_SIZE,
    SLCD_KIND_INT, SLCD_MAX_DIMS, SiftScopeListCubeDimDesc, SiftScopeListCubeDimElemCell, SiftScopeListCubeDimPfCell,
    SiftScopeListCubeDimPfKey, append_dim_trailer, decode_pf_blob_members, dim_is_complete, encode_dim_elem_key_cells,
    encode_dim_pf_key_cells,
};
use crate::le;
use crate::list_cube::{
    ListCubeReader, SIFT_SLC_MAX_STR, SIFT_SLC_MAX_STRINGS, SIFT_SLC_MAX_VAL, SLC_KEY_ENTRY_SIZE,
    SiftScopeListCubeGroup, SiftScopeListCubeKeyEntry, SlcDict, append_key_payload, bsearch_key_dir,
    decompress_key_slice, fold_slc_cell,
};
use crate::list_cube_merge::remap_lazy;
use crate::list_cube_pf::fold_pf_cell;

#[derive(Debug)]
pub(crate) struct DimReader<'a> {
    bytes: &'a [u8],
    pub(crate) section_off: u64,
    pub(crate) dims: Vec<SiftScopeListCubeDimDesc>,
    nstrings: u32,
    dict_off: usize,
    dict_bytes: u64,
    n_elem_keys: u32,
    elem_kdir_off: usize,
    elem_payload_off: usize,
    n_pf_keys: u32,
    pf_kdir_off: usize,
    pf_payload_off: usize,
}

impl<'a> DimReader<'a> {
    pub(crate) fn open(bytes: &'a [u8]) -> Result<Self, SiftError> {
        if bytes.len() < 8 + SLCD_HDR_SIZE {
            return Err(SiftError::corrupt_data("truncated SLCD trailer"));
        }
        let sec_len = bytes.len() - 8;
        let slcd_off = le::u64_at(bytes, sec_len);
        if slcd_off as usize + SLCD_HDR_SIZE > sec_len {
            return Err(SiftError::corrupt_data("SLCD trailer offset out of range"));
        }
        let h = &bytes[slcd_off as usize..];
        let (magic, ver, ndims) = (le::u32_at(h, 0), le::u16_at(h, 4), le::u16_at(h, 6));
        let (nstrings, n_elem_keys, n_pf_keys) = (le::u32_at(h, 8), le::u32_at(h, 12), le::u32_at(h, 16));
        let (dict_bytes, elem_payload_len) = (le::u64_at(h, 20), le::u64_at(h, 28));
        if magic != SIFT_SLCD_MAGIC || ver != SIFT_SLCD_VER || ndims == 0 || usize::from(ndims) > SLCD_MAX_DIMS {
            return Err(SiftError::corrupt_data("invalid SLCD header"));
        }
        let dims_off = slcd_off as usize + SLCD_HDR_SIZE;
        let dict_off = dims_off + usize::from(ndims) * SLCD_DESC_SIZE;
        let elem_kdir_off = dict_off
            .checked_add((nstrings as usize + 1) * 4)
            .and_then(|v| v.checked_add(dict_bytes as usize))
            .ok_or_else(|| SiftError::corrupt_data("SLCD dict offset overflow"))?;
        let elem_payload_off = elem_kdir_off
            .checked_add((n_elem_keys as usize) * SLC_KEY_ENTRY_SIZE)
            .ok_or_else(|| SiftError::corrupt_data("SLCD elem kdir overflow"))?;
        let pf_kdir_off = elem_payload_off
            .checked_add(elem_payload_len as usize)
            .ok_or_else(|| SiftError::corrupt_data("SLCD elem payload overflow"))?;
        let pf_payload_off = pf_kdir_off
            .checked_add((n_pf_keys as usize) * SLC_KEY_ENTRY_SIZE)
            .ok_or_else(|| SiftError::corrupt_data("SLCD pf kdir overflow"))?;
        if pf_payload_off > sec_len {
            return Err(SiftError::corrupt_data("SLCD offsets exceed section length"));
        }
        let mut dims = Vec::with_capacity(usize::from(ndims));
        for d in 0..usize::from(ndims) {
            let at = dims_off + d * SLCD_DESC_SIZE;
            dims.push(SiftScopeListCubeDimDesc::decode(&bytes[at..at + SLCD_DESC_SIZE])?);
        }
        Ok(Self {
            bytes: &bytes[..sec_len],
            section_off: slcd_off,
            dims,
            nstrings,
            dict_off,
            dict_bytes,
            n_elem_keys,
            elem_kdir_off,
            elem_payload_off,
            n_pf_keys,
            pf_kdir_off,
            pf_payload_off,
        })
    }

    pub(crate) fn read_dict(&self) -> Result<Vec<&'a [u8]>, SiftError> {
        let n = self.nstrings as usize;
        let data_start = self.dict_off + (n + 1) * 4;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let s0 = le::u32_at(self.bytes, self.dict_off + i * 4) as usize;
            let s1 = le::u32_at(self.bytes, self.dict_off + (i + 1) * 4) as usize;
            if s0 > s1 || s1 as u64 > self.dict_bytes {
                return Err(SiftError::corrupt_data("invalid SLCD dict offset range"));
            }
            out.push(&self.bytes[data_start + s0..data_start + s1]);
        }
        Ok(out)
    }

    fn key_entry_in(&self, kdir_off: usize, nkeys: u32, idx: u32) -> Result<SiftScopeListCubeKeyEntry, SiftError> {
        if idx >= nkeys {
            return Err(SiftError::corrupt_data("SLCD key index out of range"));
        }
        let at = kdir_off + (idx as usize) * SLC_KEY_ENTRY_SIZE;
        SiftScopeListCubeKeyEntry::decode(&self.bytes[at..at + SLC_KEY_ENTRY_SIZE])
    }

    fn decompress_entry<'b>(
        &'b self,
        payload_off: usize,
        limit: usize,
        ke: &SiftScopeListCubeKeyEntry,
        host: Option<&dyn Host>,
        scratch: &'b mut Vec<u8>,
    ) -> Result<&'b [u8], SiftError> {
        let start = payload_off
            .checked_add(ke.off as usize)
            .ok_or_else(|| SiftError::corrupt_data("SLCD payload offset overflow"))?;
        let end = start
            .checked_add(ke.comp_len as usize)
            .ok_or_else(|| SiftError::corrupt_data("SLCD payload end overflow"))?;
        if end > limit {
            return Err(SiftError::corrupt_data("SLCD key exceeds section"));
        }
        decompress_key_slice(self.bytes, start, end, ke, host, scratch)
    }

    pub(crate) fn read_elem_key(
        &self,
        scope_key: i64,
        host: Option<&dyn Host>,
    ) -> Result<Vec<SiftScopeListCubeDimElemCell>, SiftError> {
        let Some(ke) = bsearch_key_dir(self.n_elem_keys, scope_key, |idx| {
            self.key_entry_in(self.elem_kdir_off, self.n_elem_keys, idx)
        })?
        else {
            return Ok(Vec::new());
        };
        if ke.ncells == 0 {
            return Ok(Vec::new());
        }
        if ke.raw_len as usize != (ke.ncells as usize) * SLCD_ELEM_CELL_SIZE {
            return Err(SiftError::corrupt_data("SLCD elem key length mismatch"));
        }
        let mut scratch = Vec::new();
        let raw = self.decompress_entry(self.elem_payload_off, self.pf_kdir_off, &ke, host, &mut scratch)?;
        (0..ke.ncells as usize)
            .map(|c| SiftScopeListCubeDimElemCell::decode(&raw[c * SLCD_ELEM_CELL_SIZE..(c + 1) * SLCD_ELEM_CELL_SIZE]))
            .collect()
    }

    pub(crate) fn read_pf_key(
        &self,
        scope_key: i64,
        host: Option<&dyn Host>,
    ) -> Result<Option<SiftScopeListCubeDimPfKey>, SiftError> {
        let Some(ke) =
            bsearch_key_dir(self.n_pf_keys, scope_key, |idx| self.key_entry_in(self.pf_kdir_off, self.n_pf_keys, idx))?
        else {
            return Ok(None);
        };
        let mut scratch = Vec::new();
        let raw = self.decompress_entry(self.pf_payload_off, self.bytes.len(), &ke, host, &mut scratch)?;
        let (members, mut off) = decode_pf_blob_members(raw)?;
        let mut cells = Vec::with_capacity(ke.ncells as usize);
        for _ in 0..ke.ncells {
            cells.push(SiftScopeListCubeDimPfCell::decode(raw, &mut off)?);
        }
        Ok(Some(SiftScopeListCubeDimPfKey { members, cells }))
    }
}

struct DimMergeCtx<'a, 'b> {
    out_dims: Vec<SiftScopeListCubeDimDesc>,
    dim_uni: SlcDict,
    dim_dicts: Vec<Vec<&'a [u8]>>,
    dim_smaps: Vec<Vec<i32>>,
    out_groups: &'b [SiftScopeListCubeGroup],
    src_to_out: &'b [Vec<Option<u8>>],
    reader_dicts: &'b [Vec<&'b [u8]>],
    reader_smaps: &'b mut [Vec<i32>],
    unified: &'b mut SlcDict,
    dict_limit: usize,
}

impl<'a, 'b> DimMergeCtx<'a, 'b> {
    fn remap_cell(
        &mut self,
        ri: usize,
        src_gi: u8,
        dim_idx: u8,
        raw_val: i64,
        src_str_id: &[i32; SIFT_SLC_MAX_STR],
    ) -> Option<(u8, usize, i64, [i32; SIFT_SLC_MAX_STR])> {
        let out_gi = self.src_to_out[ri].get(usize::from(src_gi)).copied().flatten()?;
        let gi = usize::from(out_gi);
        if gi >= self.out_groups.len() || !self.out_groups[gi].is_complete() {
            return None;
        }
        let pos = self.out_dims.iter().position(|d| d.dim_idx == dim_idx)?;
        if !self.out_dims[pos].is_complete() {
            return None;
        }
        let dv = if self.out_dims[pos].dim_kind == SLCD_KIND_INT || raw_val < 0 {
            raw_val
        } else {
            let idx = raw_val as usize;
            if idx >= self.dim_dicts[ri].len() {
                return None;
            }
            if self.dim_smaps[ri][idx] == -1 {
                self.dim_smaps[ri][idx] =
                    self.dim_uni.intern(self.dim_dicts[ri][idx], SIFT_SLC_MAX_STRINGS).unwrap_or(-2);
            }
            if self.dim_smaps[ri][idx] < 0 {
                self.out_dims[pos].complete = 0;
                return None;
            }
            i64::from(self.dim_smaps[ri][idx])
        };
        let mapped =
            remap_lazy(src_str_id, &self.reader_dicts[ri], &mut self.reader_smaps[ri], self.unified, self.dict_limit)?;
        let nval = usize::from(self.out_groups[gi].nval).min(SIFT_SLC_MAX_VAL);
        Some((out_gi, nval, dv, mapped))
    }
}

fn stream_merge_dim_table<K: Copy + Eq + Hash + Ord, V>(
    readers: &[&DimReader<'_>],
    ctx: &mut DimMergeCtx<'_, '_>,
    nkeys_of: impl Fn(&DimReader<'_>) -> u32,
    key_at: impl Fn(&DimReader<'_>, u32) -> Result<i64, SiftError>,
    host: Option<&dyn Host>,
    mut fold_reader: impl FnMut(
        &mut DimMergeCtx<'_, '_>,
        usize,
        &DimReader<'_>,
        i64,
        &mut HashMap<K, V>,
    ) -> Result<(), SiftError>,
    mut keep_key: impl FnMut(&DimMergeCtx<'_, '_>, &K) -> bool,
    mut encode: impl FnMut(&[(K, V)], &mut Vec<u8>),
) -> Result<(Vec<SiftScopeListCubeKeyEntry>, Vec<u8>), SiftError> {
    let mut pos = vec![0u32; readers.len()];
    let mut cur: Vec<Option<i64>> = readers
        .iter()
        .map(|r| if nkeys_of(r) > 0 { key_at(r, 0).map(Some) } else { Ok(None) })
        .collect::<Result<_, _>>()?;
    let (mut kdir, mut payload, mut raw) = (Vec::new(), Vec::new(), Vec::new());
    let mut cells: HashMap<K, V> = HashMap::new();
    while let Some(min_sk) = cur.iter().copied().flatten().min() {
        cells.clear();
        for (ri, dr) in readers.iter().enumerate() {
            if cur[ri] != Some(min_sk) {
                continue;
            }
            fold_reader(ctx, ri, dr, min_sk, &mut cells)?;
            pos[ri] += 1;
            cur[ri] = if pos[ri] < nkeys_of(dr) { Some(key_at(dr, pos[ri])?) } else { None };
        }
        let mut entries: Vec<(K, V)> = cells.drain().filter(|(k, _)| keep_key(ctx, k)).collect();
        if !entries.is_empty() {
            sift_host::sort::sort_by_key(&mut entries[..], |a| a.0);
            raw.clear();
            encode(&entries, &mut raw);
            kdir.push(append_key_payload(&raw, min_sk, entries.len() as u32, host, &mut payload));
        }
    }
    Ok((kdir, payload))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn merge_dim_trailers(
    readers: &[ListCubeReader<'_>],
    out_groups: &[SiftScopeListCubeGroup],
    src_to_out: &[Vec<Option<u8>>],
    reader_dicts: &[Vec<&[u8]>],
    reader_smaps: &mut [Vec<i32>],
    unified: &mut SlcDict,
    dict_limit: usize,
    host: Option<&dyn Host>,
    out: &mut Vec<u8>,
) -> Result<(), SiftError> {
    let Some(dim_readers): Option<Vec<&DimReader<'_>>> = readers.iter().map(|r| r.dim.as_ref()).collect() else {
        return Ok(());
    };
    if dim_readers.is_empty() {
        return Ok(());
    }
    let mut out_dims = Vec::new();
    for &desc0 in &dim_readers[0].dims {
        let mut combined = desc0;
        let all_have = dim_readers[1..].iter().all(|dr| {
            dr.dims
                .iter()
                .find(|d| d.dim_idx == desc0.dim_idx && d.dim_kind == desc0.dim_kind && d.leaf == desc0.leaf)
                .is_some_and(|m| {
                    if !m.is_complete() {
                        combined.complete = 0;
                    }
                    true
                })
        });
        if all_have && combined.is_complete() {
            out_dims.push(combined);
        }
    }
    if out_dims.is_empty() {
        return Ok(());
    }

    let mut dim_dicts = Vec::with_capacity(dim_readers.len());
    let mut dim_smaps = Vec::with_capacity(dim_readers.len());
    for dr in &dim_readers {
        let d = dr.read_dict()?;
        dim_smaps.push(vec![-1i32; d.len()]);
        dim_dicts.push(d);
    }
    let mut ctx = DimMergeCtx {
        out_dims,
        dim_uni: SlcDict::default(),
        dim_dicts,
        dim_smaps,
        out_groups,
        src_to_out,
        reader_dicts,
        reader_smaps,
        unified,
        dict_limit,
    };

    let (elem_kdir, elem_payload) = stream_merge_dim_table(
        &dim_readers,
        &mut ctx,
        |r| r.n_elem_keys,
        |r, i| r.key_entry_in(r.elem_kdir_off, r.n_elem_keys, i).map(|ke| ke.scope_key),
        host,
        |ctx, ri, dr, min_sk, cells| {
            for dc in dr.read_elem_key(min_sk, host)? {
                let c = &dc.cell;
                if let Some((group_idx, nval, dim_val, str_id)) =
                    ctx.remap_cell(ri, c.group_idx, dc.dim_idx, dc.dim_val, &c.str_id)
                {
                    let key =
                        DimElemKey { scope_key: min_sk, dim_idx: dc.dim_idx, dim_val, group_idx, day: c.month, str_id };
                    fold_slc_cell(cells.entry(key).or_default(), nval, c);
                }
            }
            Ok(())
        },
        |ctx, k| dim_is_complete(&ctx.out_dims, k.dim_idx),
        encode_dim_elem_key_cells,
    )?;

    let (pf_kdir, pf_payload) = stream_merge_dim_table(
        &dim_readers,
        &mut ctx,
        |r| r.n_pf_keys,
        |r, i| r.key_entry_in(r.pf_kdir_off, r.n_pf_keys, i).map(|ke| ke.scope_key),
        host,
        |ctx, ri, dr, min_sk, cells| {
            let Some(pk) = dr.read_pf_key(min_sk, host)? else {
                return Ok(());
            };
            for dc in &pk.cells {
                let c = &dc.cell;
                if let Some((group_idx, nval, dim_val, str_id)) =
                    ctx.remap_cell(ri, c.group_idx, dc.dim_idx, dc.dim_val, &c.str_id)
                {
                    let key = DimPfKey {
                        scope_key: min_sk,
                        dim_idx: dc.dim_idx,
                        dim_val,
                        group_idx,
                        str_mask: c.str_mask,
                        day: c.day,
                        str_id,
                    };
                    fold_pf_cell(cells.entry(key).or_default(), nval, &pk.members, c);
                }
            }
            Ok(())
        },
        |ctx, k| dim_is_complete(&ctx.out_dims, k.dim_idx),
        encode_dim_pf_key_cells,
    )?;

    append_dim_trailer(&ctx.out_dims, &ctx.dim_uni.strings, &elem_kdir, &elem_payload, &pf_kdir, &pf_payload, out);
    Ok(())
}
