//! Bounded-memory per-key streaming k-way merge for `SLC1` v1/v2 list cubes.

use std::collections::HashMap;

use sift_host::{Host, SiftError};

use crate::list_cube::{
    ListCubeReader, SIFT_SLC_MAX_GROUPS, SIFT_SLC_MAX_STR, SIFT_SLC_MAX_STRINGS, SIFT_SLC_MAX_VAL,
    SiftScopeListCubeGroup, SlcCellAcc, SlcCellKey, SlcDict, append_key_payload,
    assemble_slc_section, encode_slc_key_cells, fold_slc_cell,
};
use crate::list_cube_pf::{
    SiftScopeListCubePfGroup, SlcPfCellAcc, SlcPfCellKey, encode_pf_key_cells, fold_pf_cell,
    write_pf_trailer,
};

pub(crate) fn remap_lazy(
    src: &[i32; SIFT_SLC_MAX_STR],
    dict: &[&[u8]],
    smap: &mut [i32],
    uni: &mut SlcDict,
    dict_limit: usize,
) -> Option<[i32; SIFT_SLC_MAX_STR]> {
    let mut mapped = [-1i32; SIFT_SLC_MAX_STR];
    for (s, slot) in mapped.iter_mut().enumerate().take(SIFT_SLC_MAX_STR) {
        let old_id = src[s];
        if old_id < 0 {
            *slot = -1;
        } else {
            let idx = old_id as usize;
            if idx >= dict.len() {
                return None;
            }
            if smap[idx] == -1 {
                smap[idx] = uni.intern(dict[idx], dict_limit).unwrap_or(-2);
            }
            if smap[idx] < 0 {
                return None;
            }
            *slot = smap[idx];
        }
    }
    Some(mapped)
}

/// Merges multiple `SLC1` list-cube sections into one (`sift_slc_merge`),
/// streaming one `scope_key` at a time to bound peak working memory.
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
    let mut pf_groups = vec![SiftScopeListCubePfGroup::default(); out_groups.len()];
    if all_pf {
        for (ri, r) in readers.iter().enumerate() {
            if let Some(pgs) = r.pf_groups() {
                for (src_gi, pg) in pgs.iter().enumerate() {
                    let Some(out_gi) = src_to_out[ri].get(src_gi).copied().flatten() else {
                        continue;
                    };
                    let dst = &mut pf_groups[usize::from(out_gi)];
                    for v in 0..SIFT_SLC_MAX_VAL {
                        if pg.val_has_null[v] != 0 {
                            dst.val_has_null[v] = 1;
                        }
                        if pg.has_bins[v] != 0 && pg.bin_cut[v][0] < pg.bin_cut[v][1] {
                            dst.has_bins[v] = 1;
                            dst.bin_cut[v] = pg.bin_cut[v];
                        }
                    }
                }
            }
        }
    }

    let dict_limit = SIFT_SLC_MAX_STRINGS * SIFT_SLC_MAX_GROUPS;
    let mut unified = SlcDict::default();
    let mut reader_dicts: Vec<Vec<&[u8]>> = Vec::with_capacity(readers.len());
    let mut reader_smaps: Vec<Vec<i32>> = Vec::with_capacity(readers.len());
    for r in &readers {
        let dict = r.read_dict()?;
        reader_smaps.push(vec![-1i32; dict.len()]);
        reader_dicts.push(dict);
    }

    // Per-key streaming k-way merge of SLC1 cells (O(1 key) working RAM).
    let mut slc_pos = vec![0u32; readers.len()];
    let mut slc_cur: Vec<Option<i64>> = readers
        .iter()
        .map(|r| {
            if r.hdr.nkeys > 0 {
                r.key_entry(0).map(|ke| Some(ke.scope_key))
            } else {
                Ok(None)
            }
        })
        .collect::<Result<_, _>>()?;
    let mut kdir = Vec::new();
    let mut payload = Vec::new();
    let mut key_cells: HashMap<SlcCellKey, SlcCellAcc> = HashMap::new();
    let mut raw = Vec::new();
    loop {
        let Some(min_sk) = slc_cur.iter().copied().flatten().min() else {
            break;
        };
        key_cells.clear();
        for ri in 0..readers.len() {
            if slc_cur[ri] != Some(min_sk) {
                continue;
            }
            let r = &readers[ri];
            let cells = r.read_key(min_sk, host)?;
            for cell in &cells {
                let Some(out_gi) = src_to_out[ri]
                    .get(usize::from(cell.group_idx))
                    .copied()
                    .flatten()
                else {
                    continue;
                };
                let gi = usize::from(out_gi);
                if gi >= out_groups.len() || !out_groups[gi].is_complete() {
                    continue;
                }
                let Some(mapped) = remap_lazy(
                    &cell.str_id,
                    &reader_dicts[ri],
                    &mut reader_smaps[ri],
                    &mut unified,
                    dict_limit,
                ) else {
                    out_groups[gi].invalidate();
                    continue;
                };
                let time_b = if !all_day && r.is_day_bucketed() {
                    crate::shape::scope_month_of(crate::shape::scope_day_start(cell.month))
                } else {
                    cell.month
                };
                let key = SlcCellKey {
                    scope_key: min_sk,
                    group_idx: out_gi,
                    month: time_b,
                    str_id: mapped,
                };
                let nval = usize::from(out_groups[gi].nval).min(SIFT_SLC_MAX_VAL);
                fold_slc_cell(key_cells.entry(key).or_default(), nval, cell);
            }
            slc_pos[ri] += 1;
            slc_cur[ri] = if slc_pos[ri] < r.hdr.nkeys {
                Some(r.key_entry(slc_pos[ri])?.scope_key)
            } else {
                None
            };
        }
        if !key_cells.is_empty() {
            let mut entries: Vec<(SlcCellKey, SlcCellAcc)> = key_cells
                .drain()
                .filter(|(k, _)| out_groups[usize::from(k.group_idx)].is_complete())
                .collect();
            if !entries.is_empty() {
                sift_host::sort::sort_by_key(&mut entries[..], |a| a.0);
                raw.clear();
                encode_slc_key_cells(&entries, &mut raw);
                kdir.push(append_key_payload(
                    &raw,
                    min_sk,
                    entries.len() as u32,
                    host,
                    &mut payload,
                ));
            }
        }
    }

    // Per-key streaming k-way merge of SLPF cells when all sources have per-fact data.
    let mut pf_kdir = Vec::new();
    let mut pf_payload = Vec::new();
    if all_pf {
        let mut pf_pos = vec![0u32; readers.len()];
        let mut pf_cur: Vec<Option<i64>> = readers
            .iter()
            .map(|r| match r.pf {
                Some(ref pf) if pf.nkeys > 0 => pf.key_entry(0).map(|ke| Some(ke.scope_key)),
                _ => Ok(None),
            })
            .collect::<Result<_, _>>()?;
        let mut pf_key_cells: HashMap<SlcPfCellKey, SlcPfCellAcc> = HashMap::new();
        loop {
            let Some(min_sk) = pf_cur.iter().copied().flatten().min() else {
                break;
            };
            pf_key_cells.clear();
            for ri in 0..readers.len() {
                if pf_cur[ri] != Some(min_sk) {
                    continue;
                }
                let Some(ref pf) = readers[ri].pf else {
                    pf_cur[ri] = None;
                    continue;
                };
                if let Some(pk) = pf.read_key(min_sk, host)? {
                    for cell in &pk.cells {
                        let Some(out_gi) = src_to_out[ri]
                            .get(usize::from(cell.group_idx))
                            .copied()
                            .flatten()
                        else {
                            continue;
                        };
                        let gi = usize::from(out_gi);
                        if gi >= out_groups.len() || !out_groups[gi].is_complete() {
                            continue;
                        }
                        let Some(mapped) = remap_lazy(
                            &cell.str_id,
                            &reader_dicts[ri],
                            &mut reader_smaps[ri],
                            &mut unified,
                            dict_limit,
                        ) else {
                            out_groups[gi].invalidate();
                            continue;
                        };
                        let key = SlcPfCellKey {
                            scope_key: min_sk,
                            group_idx: out_gi,
                            str_mask: cell.str_mask,
                            day: cell.day,
                            str_id: mapped,
                        };
                        let nval = usize::from(out_groups[gi].nval).min(SIFT_SLC_MAX_VAL);
                        fold_pf_cell(
                            pf_key_cells.entry(key).or_default(),
                            nval,
                            &pk.members,
                            cell,
                        );
                    }
                }
                pf_pos[ri] += 1;
                pf_cur[ri] = if pf_pos[ri] < pf.nkeys {
                    Some(pf.key_entry(pf_pos[ri])?.scope_key)
                } else {
                    None
                };
            }
            if !pf_key_cells.is_empty() {
                let mut entries: Vec<(SlcPfCellKey, SlcPfCellAcc)> = pf_key_cells
                    .drain()
                    .filter(|(k, _)| out_groups[usize::from(k.group_idx)].is_complete())
                    .collect();
                if !entries.is_empty() {
                    sift_host::sort::sort_by_key(&mut entries[..], |a| a.0);
                    raw.clear();
                    encode_pf_key_cells(&entries, &mut raw);
                    pf_kdir.push(append_key_payload(
                        &raw,
                        min_sk,
                        entries.len() as u32,
                        host,
                        &mut pf_payload,
                    ));
                }
            }
        }
    }

    if !out_groups.iter().any(|g| g.is_complete()) {
        return Ok(None);
    }
    let mut out = assemble_slc_section(
        &out_groups,
        &unified.strings,
        &kdir,
        &payload,
        all_day,
        all_pf,
    );
    if all_pf {
        write_pf_trailer(&pf_groups, &pf_kdir, &pf_payload, &mut out);
    }
    crate::list_cube_dim::merge_dim_trailers(
        &readers,
        &out_groups,
        &src_to_out,
        &reader_dicts,
        &mut reader_smaps,
        &mut unified,
        dict_limit,
        host,
        &mut out,
    )?;
    Ok(Some(out))
}
