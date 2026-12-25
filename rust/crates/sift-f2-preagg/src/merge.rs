//! Multi-way PAG2 preaggregate merge, k-way dictionary union, distinct-set &
//! HLL/KLL sketch merge, and fragmented slice coalescing (`src/col/f2/preagg/merge.c`).

use core::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap};

use sift_host::SiftError;

use crate::assemble::assemble_section;
use crate::distinct::{DistinctSet, SketchState, decode_distinct_values, decode_int_distinct};
use crate::reader::{BytesPartSource, PartDict, PreaggGran, PreaggPartReader};
use crate::soa_pack::SoaPackOptions;
use crate::wire::{
    DimKind, PreaggBins, PreaggCell, PreaggCubeDesc, PreaggDistRef, PreaggElemEnum, PreaggGroupHdr,
    PreaggMeasure, SIFT_PAG_ENUM_SLOTS, SIFT_PAG_HAS_PACKED_DIST, SIFT_PAG_NBINS,
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_NULL_GROUPS, SIFT_PCUBE_PER_FACT,
    SIFT_PDIST_DICT_BM, SIFT_PDIST_EMPTY, SIFT_PDIST_INLINE_U32, SIFT_PDIST_OVERFLOW,
    SIFT_PDIST_U32_LIST, SIFT_PGRP_DIST_OVERFLOW, SIFT_PREAGG_MAX_DIMS, corrupt, key_cmp,
};

/// Granularity of a merged `PAG2` section (`SiftPreaggGranularity`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum PreaggGranularity {
    Part = 0,
    Granule = 1,
    Global = 2,
}

/// Optional per-leaf dictionary code remapping table (`leaf -> old_code -> new_code`).
#[derive(Clone, Debug, Default)]
pub struct DictRemap {
    pub leaf_maps: HashMap<u16, Vec<u32>>,
}

impl DictRemap {
    pub fn map_code(&self, leaf: u16, code: u32) -> Result<u32, SiftError> {
        match self.leaf_maps.get(&leaf) {
            None => Ok(code),
            Some(m) => m
                .get(code as usize)
                .copied()
                .ok_or_else(|| corrupt("dict code out of remap range")),
        }
    }
}

/// One input part slice participating in [`merge_sections`].
#[derive(Debug)]
pub struct MergePartInput<'a> {
    pub reader: &'a mut PreaggPartReader<BytesPartSource>,
    pub first_gran: u32,
    pub ngrans: u32,
    pub dict_remap: Option<&'a DictRemap>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DictHeapItem<'a> {
    bytes: &'a [u8],
    part_idx: usize,
    code: u32,
}

impl Ord for DictHeapItem<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.bytes
            .cmp(other.bytes)
            .then_with(|| self.part_idx.cmp(&other.part_idx))
            .then_with(|| self.code.cmp(&other.code))
    }
}

impl PartialOrd for DictHeapItem<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// K-way heap merge of sorted part dictionaries producing a deduplicated union
/// dictionary and per-part code remap vectors (`sift_preagg_merge_dictionary`).
pub fn merge_dictionaries(sources: &[&PartDict]) -> (PartDict, Vec<Vec<u32>>) {
    let mut heap: BinaryHeap<Reverse<DictHeapItem<'_>>> = BinaryHeap::new();
    let mut remaps: Vec<Vec<u32>> = sources.iter().map(|d| vec![0u32; d.len()]).collect();
    for (p, dict) in sources.iter().enumerate() {
        if let Some(first) = dict.entries.first() {
            heap.push(Reverse(DictHeapItem {
                bytes: first.as_slice(),
                part_idx: p,
                code: 0,
            }));
        }
    }

    let mut out = PartDict::default();
    while let Some(Reverse(item)) = heap.pop() {
        let same_as_last = out
            .entries
            .last()
            .is_some_and(|prev| prev.as_slice() == item.bytes);
        if !same_as_last {
            out.entries.push(item.bytes.to_vec());
        }
        let new_code = (out.entries.len() - 1) as u32;
        remaps[item.part_idx][item.code as usize] = new_code;

        let next_code = item.code + 1;
        if let Some(next_bytes) = sources[item.part_idx].entries.get(next_code as usize) {
            heap.push(Reverse(DictHeapItem {
                bytes: next_bytes.as_slice(),
                part_idx: item.part_idx,
                code: next_code,
            }));
        }
    }
    (out, remaps)
}

fn combine_bins(dst: &mut PreaggBins, src: &PreaggBins) -> bool {
    for b in 0..SIFT_PAG_NBINS {
        let Some(v) = dst.n[b].checked_add(src.n[b]) else {
            return false;
        };
        dst.n[b] = v;
    }
    true
}

pub(crate) fn combine_enum_slots(
    cd: &PreaggCubeDesc,
    dst: &mut PreaggCell,
    src: &PreaggCell,
    is_add: bool,
) -> bool {
    let dst_ee = dst.fact_enum.get_or_insert_with(PreaggElemEnum::default);
    let src_ee = src.fact_enum.unwrap_or_default();
    let has_nn = (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0;
    let dst_nn = if has_nn {
        Some(dst.fact_enum_nn.get_or_insert([0; SIFT_PAG_ENUM_SLOTS]))
    } else {
        None
    };
    let src_nn = src.fact_enum_nn.unwrap_or([0; SIFT_PAG_ENUM_SLOTS]);
    let mut dst_nn_local = dst_nn.as_ref().map(|a| **a);

    for (i, &src_nn_val) in src_nn.iter().enumerate().take(SIFT_PAG_ENUM_SLOTS) {
        if src_ee.hash[i] == 0 {
            continue;
        }
        let mut slot = 0usize;
        while slot < SIFT_PAG_ENUM_SLOTS
            && (!is_add || dst_ee.hash[slot] != 0)
            && dst_ee.hash[slot] != src_ee.hash[i]
        {
            slot += 1;
        }
        if slot == SIFT_PAG_ENUM_SLOTS {
            return false;
        }
        if is_add {
            let Some(nc) = dst_ee.cnt[slot].checked_add(src_ee.cnt[i]) else {
                return false;
            };
            dst_ee.cnt[slot] = nc;
            dst_ee.hash[slot] = src_ee.hash[i];
            if let Some(nn_arr) = dst_nn_local.as_mut() {
                let Some(new_nn) = nn_arr[slot].checked_add(src_nn_val) else {
                    return false;
                };
                nn_arr[slot] = new_nn;
            }
        } else {
            let Some(nc) = dst_ee.cnt[slot].checked_sub(src_ee.cnt[i]) else {
                return false;
            };
            dst_ee.cnt[slot] = nc;
            if let Some(nn_arr) = dst_nn_local.as_mut() {
                let Some(new_nn) = nn_arr[slot].checked_sub(src_nn_val) else {
                    return false;
                };
                nn_arr[slot] = new_nn;
            }
            if dst_ee.cnt[slot] == 0 {
                dst_ee.hash[slot] = 0;
            }
        }
    }
    if let (Some(slot), Some(val)) = (dst_nn, dst_nn_local) {
        *slot = val;
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn combine_lane(
    cd: &PreaggCubeDesc,
    dst_cnt: &mut u64,
    src_cnt: u64,
    dst_meas: &mut [PreaggMeasure],
    src_meas: &[PreaggMeasure],
    dst_bins: &mut Option<PreaggBins>,
    src_bins: Option<PreaggBins>,
    op_cnt: fn(&mut u64, u64) -> bool,
    op_meas: fn(&mut PreaggMeasure, &PreaggMeasure) -> bool,
    op_bins: fn(&mut PreaggBins, &PreaggBins) -> bool,
) -> bool {
    if !op_cnt(dst_cnt, src_cnt) {
        return false;
    }
    for m in 0..usize::from(cd.nmeasures) {
        if !op_meas(&mut dst_meas[m], &src_meas[m]) {
            return false;
        }
    }
    if cd.bin_meas != 0 {
        let db = dst_bins.get_or_insert_with(PreaggBins::default);
        let sb = src_bins.unwrap_or_default();
        if !op_bins(db, &sb) {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn combine_cell_parts(
    cd: &PreaggCubeDesc,
    dst: &mut PreaggCell,
    src: &PreaggCell,
    op_cnt: fn(&mut u64, u64) -> bool,
    op_meas: fn(&mut PreaggMeasure, &PreaggMeasure) -> bool,
    op_bins: fn(&mut PreaggBins, &PreaggBins) -> bool,
    op_enum: fn(&PreaggCubeDesc, &mut PreaggCell, &PreaggCell) -> bool,
) -> bool {
    if !combine_lane(
        cd,
        &mut dst.hdr.row_count,
        src.hdr.row_count,
        &mut dst.measures,
        &src.measures,
        &mut dst.bins,
        src.bins,
        op_cnt,
        op_meas,
        op_bins,
    ) {
        return false;
    }
    if (cd.flags & SIFT_PCUBE_PER_FACT) != 0 {
        if !combine_lane(
            cd,
            &mut dst.fact_count,
            src.fact_count,
            &mut dst.fact_measures,
            &src.fact_measures,
            &mut dst.fact_bins,
            src.fact_bins,
            op_cnt,
            op_meas,
            op_bins,
        ) {
            return false;
        }
        if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 && !op_enum(cd, dst, src) {
            return false;
        }
    }
    true
}

fn combine_enum_merge(cd: &PreaggCubeDesc, dst: &mut PreaggCell, src: &PreaggCell) -> bool {
    combine_enum_slots(cd, dst, src, true)
}

/// Folds `src` cell accumulators into `dst` (`sift_preagg_cell_merge`).
pub fn merge_cell(cd: &PreaggCubeDesc, dst: &mut PreaggCell, src: &PreaggCell) -> bool {
    let add_u64 = |a: &mut u64, b: u64| {
        let Some(v) = a.checked_add(b) else {
            return false;
        };
        *a = v;
        true
    };
    combine_cell_parts(
        cd,
        dst,
        src,
        add_u64,
        PreaggMeasure::merge,
        combine_bins,
        combine_enum_merge,
    )
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct MergeGroupKey {
    null_mask: u16,
    keys: [i64; SIFT_PREAGG_MAX_DIMS],
}

#[derive(Clone, Debug)]
struct MergeGroupAcc {
    cell: PreaggCell,
    dists: Vec<DistinctSet>,
    sketches: Vec<SketchState>,
}

fn merge_distinct_ref(
    set: &mut DistinctSet,
    reader: &PreaggPartReader<BytesPartSource>,
    gran: &PreaggGran,
    r: PreaggDistRef,
    leaf: u16,
    dict_len: Option<u32>,
    remap: Option<&DictRemap>,
) -> Result<(), SiftError> {
    let mode = r.base_mode();
    if mode == SIFT_PDIST_EMPTY {
        return Ok(());
    }
    if mode == SIFT_PDIST_OVERFLOW {
        set.overflow = true;
    }
    if set.overflow {
        return Ok(());
    }
    let is_int = PreaggDistRef::is_integer_mode(mode);
    let is_dict_mode = matches!(
        mode,
        SIFT_PDIST_DICT_BM | SIFT_PDIST_U32_LIST | SIFT_PDIST_INLINE_U32
    );
    if (!is_int && !is_dict_mode) || (dict_len.is_none() != is_int) {
        return Err(corrupt(
            "distinct mode/dictionary kind mismatch during merge",
        ));
    }
    if mode == SIFT_PDIST_INLINE_U32 {
        let code = match remap {
            Some(rm) => rm.map_code(leaf, r.off)?,
            None => r.off,
        };
        if let Some(dlen) = dict_len {
            set.add_dict_code(code, dlen);
        }
        return Ok(());
    }
    let bytes = if r.len > 0 {
        reader.read_gran_dist(gran, &r)?
    } else {
        Vec::new()
    };
    if is_int {
        let pairs = decode_int_distinct(&r, &bytes)?;
        for (v, mult) in pairs {
            if mult != 0 {
                set.add_i64(v, mult);
            }
        }
    } else {
        let codes = decode_distinct_values(&r, &bytes)?;
        if let Some(dlen) = dict_len {
            for raw in codes {
                let c = u32::try_from(raw).map_err(|_| corrupt("negative dict code"))?;
                let mapped = match remap {
                    Some(rm) => rm.map_code(leaf, c)?,
                    None => c,
                };
                set.add_dict_code(mapped, dlen);
            }
        }
    }
    Ok(())
}

fn emit_merged_groups(
    cd: &PreaggCubeDesc,
    groups: &mut [MergeGroupAcc],
    dict_lens: &[Option<u32>],
    dist: &mut Vec<u8>,
) -> Vec<PreaggCell> {
    let ndims = usize::from(cd.ndims);
    groups.sort_by(|a, b| {
        key_cmp(
            a.cell.hdr.dim_null_mask,
            &a.cell.hdr.keys,
            b.cell.hdr.dim_null_mask,
            &b.cell.hdr.keys,
            ndims,
        )
    });
    let mut out = Vec::with_capacity(groups.len());
    for grp in groups.iter_mut() {
        flush_cell_sidecars(
            cd,
            &mut grp.cell,
            &grp.sketches,
            &mut grp.dists,
            dict_lens,
            dist,
        );
        out.push(grp.cell.clone());
    }
    out
}

pub(crate) fn flush_cell_sidecars(
    cd: &PreaggCubeDesc,
    cell: &mut PreaggCell,
    sketches: &[SketchState],
    dists: &mut [DistinctSet],
    dict_lens: &[Option<u32>],
    dist: &mut Vec<u8>,
) {
    let nd = cd.cell_ndist();
    for (s, sk) in sketches.iter().enumerate().take(usize::from(cd.nsketches)) {
        cell.sketches[s] = sk.write_to(dist);
    }
    cell.hdr.flags &= !SIFT_PGRP_DIST_OVERFLOW;
    for (slot, ds) in dists.iter_mut().enumerate().take(nd) {
        let d_idx = if cd.bin_meas != 0 {
            slot / (SIFT_PAG_NBINS + 1)
        } else {
            slot
        };
        let leaf = usize::from(cd.dist_leaf[d_idx]);
        let dlen = dict_lens.get(leaf).copied().flatten();
        let r = ds.write_to(dist, dlen);
        if r.base_mode() == SIFT_PDIST_OVERFLOW {
            cell.hdr.flags |= SIFT_PGRP_DIST_OVERFLOW;
        }
        cell.dists[slot] = r;
    }
}

/// Multi-way merge of `PAG2` v2..v9 sections (`sift_preagg_merge_parts`).
pub fn merge_sections(
    inputs: &mut [MergePartInput<'_>],
    granularity: PreaggGranularity,
    dict_lens: &[Option<u32>],
    pack_opts: SoaPackOptions,
) -> Result<Vec<u8>, SiftError> {
    if inputs.is_empty() {
        return Err(corrupt("cannot merge zero PAG2 inputs"));
    }
    let by_granule = granularity == PreaggGranularity::Granule;
    let ncubes = inputs[0].reader.cubes().len();
    let mut flags = 0u32;
    for inp in inputs.iter() {
        let hdr = inp.reader.hdr();
        let ng = if inp.ngrans > 0 {
            inp.ngrans
        } else {
            hdr.ngranules
        };
        if u64::from(inp.first_gran) + u64::from(ng) > u64::from(hdr.ngranules) {
            return Err(corrupt("merge input granule range out of bounds"));
        }
        if inp.reader.cubes().len() != ncubes {
            return Err(corrupt("merge inputs have differing cube counts"));
        }
        flags |= hdr.flags;
    }
    let packed_distinct = (flags & SIFT_PAG_HAS_PACKED_DIST) != 0;

    let mut cubes_out = Vec::with_capacity(ncubes);
    let mut sketches_out = Vec::with_capacity(ncubes);
    let mut granules_out: Vec<Vec<Vec<PreaggCell>>> = Vec::with_capacity(ncubes);
    let mut dist = Vec::new();

    for k in 0..ncubes {
        let mut cd = inputs[0].reader.cubes()[k];
        let sk_specs = inputs[0].reader.sketches(k).to_vec();
        for inp in inputs.iter().skip(1) {
            let other = inp.reader.cubes()[k];
            if !cd.same_shape(&other) || inp.reader.sketches(k) != sk_specs.as_slice() {
                return Err(corrupt("merge inputs have incompatible cube shapes"));
            }
            cd.flags |= other.flags & SIFT_PCUBE_NULL_GROUPS;
        }

        let mut cube_grans: Vec<Vec<PreaggCell>> = Vec::new();
        let mut groups: Vec<MergeGroupAcc> = Vec::new();
        let mut index: HashMap<MergeGroupKey, usize> = HashMap::new();
        let mut covered = true;

        for inp in inputs.iter_mut() {
            let g0 = inp.first_gran;
            let gn = if inp.ngrans > 0 {
                inp.ngrans
            } else {
                inp.reader.hdr().ngranules
            };
            for g in g0..g0 + gn {
                let gran = inp.reader.read_granule(k, g)?;
                if gran.ncells() == 0 {
                    covered = false;
                    if by_granule {
                        cube_grans.push(Vec::new());
                    }
                    continue;
                }
                for cell in gran.slice() {
                    let mut mkey = MergeGroupKey {
                        null_mask: cell.hdr.dim_null_mask,
                        keys: [0; SIFT_PREAGG_MAX_DIMS],
                    };
                    for d in 0..usize::from(cd.ndims) {
                        if (mkey.null_mask & (1u16 << d)) != 0 {
                            continue;
                        }
                        let mut kv = cell.hdr.keys[d];
                        if cd.dim_kind_at(d).is_some_and(DimKind::is_dict) {
                            let c32 =
                                u32::try_from(kv).map_err(|_| corrupt("negative dict dim key"))?;
                            let mapped = match inp.dict_remap {
                                Some(rm) => rm.map_code(cd.dim_leaf[d], c32)?,
                                None => c32,
                            };
                            if let Some(dlen) = dict_lens
                                .get(usize::from(cd.dim_leaf[d]))
                                .copied()
                                .flatten()
                                && mapped >= dlen
                            {
                                return Err(corrupt("remapped dict key out of range"));
                            }
                            kv = i64::from(mapped);
                        }
                        mkey.keys[d] = kv;
                    }

                    let gid = if let Some(&existing) = index.get(&mkey) {
                        if !merge_cell(&cd, &mut groups[existing].cell, cell) {
                            return Err(corrupt("measure/row overflow merging cells"));
                        }
                        existing
                    } else {
                        let id = groups.len();
                        let mut c_new = cell.clone();
                        c_new.hdr = PreaggGroupHdr {
                            row_count: cell.hdr.row_count,
                            dim_null_mask: mkey.null_mask,
                            flags: cell.hdr.flags,
                            pad: 0,
                            pad2: 0,
                            keys: mkey.keys,
                        };
                        groups.push(MergeGroupAcc {
                            cell: c_new,
                            dists: vec![DistinctSet::new(packed_distinct); cd.cell_ndist()],
                            sketches: vec![SketchState::Empty; usize::from(cd.nsketches)],
                        });
                        index.insert(mkey, id);
                        id
                    };

                    for (s, sk_spec) in sk_specs.iter().enumerate() {
                        let sr = cell.sketches[s];
                        if sr.len == 0 {
                            continue;
                        }
                        let blob = inp
                            .reader
                            .read_dist_span(u64::from(sr.off), u64::from(sr.len))?;
                        groups[gid].sketches[s].merge_blob(sk_spec, &blob)?;
                    }
                    for slot in 0..cd.cell_ndist() {
                        let d_idx = if cd.bin_meas != 0 {
                            slot / (SIFT_PAG_NBINS + 1)
                        } else {
                            slot
                        };
                        let leaf = cd.dist_leaf[d_idx];
                        let dlen = dict_lens.get(usize::from(leaf)).copied().flatten();
                        merge_distinct_ref(
                            &mut groups[gid].dists[slot],
                            inp.reader,
                            &gran,
                            cell.dists[slot],
                            leaf,
                            dlen,
                            inp.dict_remap,
                        )?;
                    }
                }

                if by_granule {
                    let cells = emit_merged_groups(&cd, &mut groups, dict_lens, &mut dist);
                    cube_grans.push(cells);
                    groups.clear();
                    index.clear();
                }
            }
        }

        if !by_granule {
            let cells = if covered {
                emit_merged_groups(&cd, &mut groups, dict_lens, &mut dist)
            } else {
                Vec::new()
            };
            cd.max_groups_per_gran = cells.len() as u32;
            cube_grans.push(cells);
        }

        cubes_out.push(cd);
        sketches_out.push(sk_specs);
        granules_out.push(cube_grans);
    }

    assemble_section(
        &cubes_out,
        &sketches_out,
        &granules_out,
        flags,
        &dist,
        pack_opts,
    )
}

/// Coalesces multiple small/fragmented `PAG2` byte slices into one packed `PAG2` v8/v9
/// section at `granularity` (e.g., `Part` or `Global` folds all slices into 1 granule;
/// `Granule` concatenates granules while re-packing into SoA blocks).
pub fn coalesce_fragmented_slices(
    slices: &[&[u8]],
    ncols: usize,
    granularity: PreaggGranularity,
    dict_lens: &[Option<u32>],
    pack_opts: SoaPackOptions,
) -> Result<Vec<u8>, SiftError> {
    if slices.is_empty() {
        return Err(corrupt("cannot coalesce empty slice list"));
    }
    let mut readers = Vec::with_capacity(slices.len());
    for &bytes in slices {
        readers.push(PreaggPartReader::open_bytes(bytes, ncols, 0)?);
    }
    let mut inputs: Vec<MergePartInput<'_>> = readers
        .iter_mut()
        .map(|r| {
            let ng = r.hdr().ngranules;
            MergePartInput {
                reader: r,
                first_gran: 0,
                ngrans: ng,
                dict_remap: None,
            }
        })
        .collect();
    merge_sections(&mut inputs, granularity, dict_lens, pack_opts)
}
