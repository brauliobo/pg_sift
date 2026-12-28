//! Safe granule-level row subtraction (`delta.c`), integer repatching,
//! newly-dead DV diffing (`build_read.c`), and image dictionary interning (`image.c`).

use std::collections::HashMap;

use crate::distinct::retract_int_distinct;
use crate::spec::{date_month, trunc_stride, trunc_value};
use crate::wire::{
    DimKind, MeasKind, PreaggBins, PreaggCell, PreaggCubeDesc, PreaggDistRef, PreaggElemEnum,
    PreaggMeasure, SIFT_PAG_ENUM_SLOTS, SIFT_PAG_NBINS, SIFT_PCUBE_ELEM_ENUM,
    SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_PER_FACT, SIFT_PDIST_I64_COUNTED,
    SIFT_PDIST_I64_DELTA, SIFT_PDIST_I64_DELTA_C, SIFT_PDIST_I64_FIXED, SIFT_PDIST_I64_LIST,
    SIFT_PDIST_INLINE_I64, SIFT_PDIST_MODE_MASK, SIFT_PDIST_PATCHED, SIFT_PDIST_SAT_TOUCHED,
    SIFT_PM_COUNT_MASK, SIFT_PM_COUNT_SHIFT_MAX, SIFT_PM_COUNT_SHIFT_MIN, SIFT_PM_HAS_NAN,
    SIFT_PM_HAS_NINF, SIFT_PM_HAS_PINF, SIFT_PM_SUM_OVERFLOW, SIFT_PREAGG_MAX_DIMS,
    SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS, enum_hash,
};

use sift_abi::format::SIFT_PCUBE_KIND;

/// Dimension/measure/distinct read bitmasks (`SiftPreaggReads`).
#[derive(Copy, Clone, Debug, Default)]
pub struct SubtractReads {
    pub meas: u32,
    pub minmax: u32,
    pub float_sum: u32,
    pub dist: u32,
    pub per_fact: bool,
    pub sketches: bool,
}

/// Decoded column slices for one granule's excluded rows (`RowVals` in `delta.c`).
#[derive(Debug)]
pub struct DeltaRowVals<'a> {
    pub dim_i64: [Option<&'a [i64]>; SIFT_PREAGG_MAX_DIMS],
    pub dim_null: [Option<&'a [bool]>; SIFT_PREAGG_MAX_DIMS],
    pub dim_str: [Option<Vec<Option<&'a [u8]>>>; SIFT_PREAGG_MAX_DIMS],
    pub dict: [Option<Vec<&'a [u8]>>; SIFT_PREAGG_MAX_DIMS],
    pub meas_i64: [Option<&'a [i64]>; SIFT_PREAGG_MAX_MEAS],
    pub meas_f64: [Option<&'a [f64]>; SIFT_PREAGG_MAX_MEAS],
    pub meas_null: [Option<&'a [bool]>; SIFT_PREAGG_MAX_MEAS],
    pub dist_i64: [Option<&'a [i64]>; SIFT_PREAGG_MAX_DIST],
    pub dist_null: [Option<&'a [bool]>; SIFT_PREAGG_MAX_DIST],
    pub enum_str: Option<Vec<Option<&'a [u8]>>>,
}

/// Marks `want[leaf]` for columns read by `sift_preagg_v2_subtract` (`sift_preagg_v2_subtract_cols`).
pub fn mark_subtract_cols(cd: &PreaggCubeDesc, reads: &SubtractReads, want: &mut [bool]) {
    let mark = |w: &mut [bool], leaf: u16| {
        if let Some(slot) = w.get_mut(usize::from(leaf)) {
            *slot = true;
        }
    };
    for d in 0..usize::from(cd.ndims) {
        mark(want, cd.dim_leaf[d]);
    }
    for m in 0..usize::from(cd.nmeasures) {
        if ((reads.meas >> m) & 1) != 0
            || usize::from(cd.bin_meas) == m + 1
            || ((cd.flags & SIFT_PCUBE_PER_FACT) != 0 && reads.per_fact)
        {
            mark(want, cd.meas_leaf[m]);
        }
    }
    for d in 0..usize::from(cd.ndistinct) {
        if ((reads.dist >> d) & 1) != 0 {
            mark(want, cd.dist_leaf[d]);
        }
    }
    if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0
        && (cd.flags & SIFT_PCUBE_PER_FACT) != 0
        && reads.per_fact
    {
        mark(want, cd.enum_leaf);
    }
}

#[derive(Clone, Eq, PartialEq, Hash)]
enum DimValKey<'a> {
    Null,
    Int(i64),
    Str(&'a [u8]),
}

fn cell_key<'a>(
    cd: &PreaggCubeDesc,
    cell: &PreaggCell,
    rv: &'a DeltaRowVals<'a>,
) -> Option<Vec<DimValKey<'a>>> {
    let nd = usize::from(cd.ndims);
    let mut out = Vec::with_capacity(nd);
    for d in 0..nd {
        if ((cell.hdr.dim_null_mask >> d) & 1) != 0 {
            out.push(DimValKey::Null);
        } else if cd.dim_kind_at(d) == Some(DimKind::Dict32) {
            let dict = rv.dict[d].as_ref()?;
            let code = usize::try_from(cell.hdr.keys[d]).ok()?;
            let s = *dict.get(code)?;
            out.push(DimValKey::Str(s));
        } else {
            out.push(DimValKey::Int(cell.hdr.keys[d]));
        }
    }
    Some(out)
}

fn row_key<'a>(
    cd: &PreaggCubeDesc,
    rv: &'a DeltaRowVals<'a>,
    di: &[usize; SIFT_PREAGG_MAX_DIMS],
    force_null: u32,
) -> Option<Vec<DimValKey<'a>>> {
    let nd = usize::from(cd.ndims);
    let mut out = Vec::with_capacity(nd);
    for (d, &d_idx) in di.iter().enumerate().take(nd) {
        if ((force_null >> d) & 1) != 0 {
            out.push(DimValKey::Null);
            continue;
        }
        if cd.dim_kind_at(d) == Some(DimKind::Dict32) {
            let s_opt = rv.dim_str[d].as_ref()?.get(d_idx).copied().flatten();
            match s_opt {
                Some(s) => out.push(DimValKey::Str(s)),
                None => out.push(DimValKey::Null),
            }
        } else {
            let is_n = rv.dim_null[d]
                .and_then(|arr| arr.get(d_idx).copied())
                .unwrap_or(true);
            if is_n {
                out.push(DimValKey::Null);
            } else {
                let v = *rv.dim_i64[d]?.get(d_idx)?;
                out.push(DimValKey::Int(v));
            }
        }
    }
    Some(out)
}

fn take_extrema(
    pm: &mut PreaggMeasure,
    eq_min: bool,
    eq_max: bool,
    uniform: bool,
    read: bool,
) -> bool {
    let nmin = pm.extreme_count(SIFT_PM_COUNT_SHIFT_MIN);
    let nmax = pm.extreme_count(SIFT_PM_COUNT_SHIFT_MAX);
    if read && !uniform && pm.count_nonnull > 1 && ((eq_min && nmin <= 1) || (eq_max && nmax <= 1))
    {
        return false;
    }
    if eq_min && nmin > 0 {
        pm.set_extreme_count(SIFT_PM_COUNT_SHIFT_MIN, nmin - 1);
    }
    if eq_max && nmax > 0 {
        pm.set_extreme_count(SIFT_PM_COUNT_SHIFT_MAX, nmax - 1);
    }
    true
}

fn take_int(pm: &mut PreaggMeasure, x: i64, minmax: bool) -> bool {
    let min_i = pm.words[2] as i64;
    let max_i = pm.words[3] as i64;
    if !take_extrema(pm, x == min_i, x == max_i, min_i == max_i, minmax) {
        return false;
    }
    let sum = ((i128::from(pm.words[1] as i64)) << 64) | i128::from(pm.words[0]);
    let next = sum.wrapping_sub(i128::from(x));
    pm.words[0] = next as u64;
    pm.words[1] = (next >> 64) as u64;
    pm.count_nonnull = pm.count_nonnull.saturating_sub(1);
    true
}

fn f8_same(a: f64, b: f64) -> bool {
    a.to_bits() == b.to_bits()
        || (a == 0.0 && b == 0.0 && a.is_sign_positive() == b.is_sign_positive())
}

fn take_float(pm: &mut PreaggMeasure, x: f64, sum_read: bool, minmax: bool) -> bool {
    let min_f = f64::from_bits(pm.words[2]);
    let max_f = f64::from_bits(pm.words[3]);
    let same_min = f8_same(x, min_f);
    let same_max = f8_same(x, max_f);
    let uniform = f8_same(min_f, max_f) && min_f != 0.0 && pm.scale_or_special == 0;
    if !x.is_finite() {
        return false;
    }
    if sum_read {
        let sum_hi = f64::from_bits(pm.words[0]);
        let sum_lo = f64::from_bits(pm.words[1]);
        let v = -x;
        let t = sum_hi + v;
        let lo = sum_lo
            + if sum_hi.abs() >= v.abs() {
                (sum_hi - t) + v
            } else {
                (v - t) + sum_hi
            };
        if pm.scale_or_special != 0
            || (pm.flags
                & (SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF | SIFT_PM_SUM_OVERFLOW))
                != 0
            || !sum_hi.is_finite()
            || !sum_lo.is_finite()
            || !t.is_finite()
            || !lo.is_finite()
        {
            return false;
        }
        pm.words[0] = t.to_bits();
        pm.words[1] = lo.to_bits();
    }
    if !take_extrema(pm, same_min, same_max, uniform, minmax) {
        return false;
    }
    pm.count_nonnull = pm.count_nonnull.saturating_sub(1);
    if sum_read && pm.count_nonnull == 0 {
        pm.words[0] = 0.0f64.to_bits();
        pm.words[1] = 0.0f64.to_bits();
    }
    true
}

fn is_dist_integer(mode: u8) -> bool {
    matches!(
        mode,
        SIFT_PDIST_I64_LIST
            | SIFT_PDIST_I64_DELTA
            | SIFT_PDIST_I64_FIXED
            | SIFT_PDIST_INLINE_I64
            | SIFT_PDIST_I64_DELTA_C
            | SIFT_PDIST_I64_COUNTED
    )
}

#[derive(Default)]
struct SubFactAcc {
    cidx: usize,
    cnt: [u32; SIFT_PREAGG_MAX_MEAS],
    isum: [i128; SIFT_PREAGG_MAX_MEAS],
    fsum: [f64; SIFT_PREAGG_MAX_MEAS],
    fcomp: [f64; SIFT_PREAGG_MAX_MEAS],
    foverflow: [bool; SIFT_PREAGG_MAX_MEAS],
    nonfinite: [bool; SIFT_PREAGG_MAX_MEAS],
}

impl SubFactAcc {
    fn add_f8(&mut self, m: usize, v: f64) {
        if !v.is_finite() {
            self.nonfinite[m] = true;
            return;
        }
        crate::fold::exact::f8_running_sum_add(
            &mut self.fsum[m],
            &mut self.fcomp[m],
            &mut self.foverflow[m],
            self.cnt[m],
            v,
        );
    }

    fn f8_mean(&self, m: usize) -> f64 {
        crate::fold::exact::f8_running_mean(
            self.fsum[m],
            self.fcomp[m],
            self.foverflow[m],
            self.cnt[m],
        )
    }
}

fn flush_sub_facts(
    cd: &PreaggCubeDesc,
    cells: &mut [PreaggCell],
    reads: &SubtractReads,
    sfa: &[SubFactAcc],
) -> bool {
    for a in sfa {
        let cell = &mut cells[a.cidx];
        if cell.fact_count == 0 {
            return false;
        }
        cell.fact_count -= 1;
        for m in 0..usize::from(cd.nmeasures) {
            if a.cnt[m] == 0 {
                continue;
            }
            let is_float = cd.meas_kind_at(m).is_some_and(MeasKind::is_float);
            let favg = if is_float {
                if a.nonfinite[m] {
                    return false;
                }
                a.f8_mean(m)
            } else {
                (a.isum[m] as f64) / f64::from(a.cnt[m])
            };
            if ((reads.meas >> m) & 1) != 0
                && !take_float(
                    &mut cell.fact_measures[m],
                    favg,
                    ((reads.float_sum >> m) & 1) != 0,
                    ((reads.minmax >> m) & 1) != 0,
                )
            {
                return false;
            }
            if usize::from(cd.bin_meas) == m + 1 {
                let b = PreaggBins::bin_f8(cd.bin_cut, favg);
                let bins = cell.fact_bins.get_or_insert_with(PreaggBins::default);
                if bins.n[b] == 0 {
                    return false;
                }
                bins.n[b] -= 1;
            }
        }
    }
    true
}

struct SubtractEntryArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    cd: &'a0 PreaggCubeDesc,
    cell: &'a1 mut PreaggCell,
    cidx: usize,
    rv: &'a2 DeltaRowVals<'a3>,
    reads: &'a4 SubtractReads,
    emeas: &'a5 [bool; SIFT_PREAGG_MAX_MEAS],
    edist: [bool; SIFT_PREAGG_MAX_DIST],
    eenum: bool,
    dw: &'a6 mut HashMap<(usize, usize), Vec<i64>>,
    sf: Option<&'a7 mut SubFactAcc>,
    r_i: usize,
    e_i: usize,
}
fn subtract_entry(
    SubtractEntryArgs {
        cd,
        cell,
        cidx,
        rv,
        reads,
        emeas,
        edist,
        eenum,
        dw,
        sf,
        r_i,
        e_i,
    }: SubtractEntryArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    if cell.hdr.row_count == 0 {
        return false;
    }
    cell.hdr.row_count -= 1;
    let mut bin = SIFT_PAG_NBINS;
    let mut eslot: Option<usize> = None;

    if let Some(ref es_vec) = rv.enum_str {
        let idx = if eenum { e_i } else { r_i };
        if let Some(Some(bytes)) = es_vec.get(idx) {
            let ee = cell.fact_enum.get_or_insert_with(PreaggElemEnum::default);
            let h = enum_hash(bytes);
            let Some(s) = (0..SIFT_PAG_ENUM_SLOTS).find(|&s| ee.hash[s] == h) else {
                return false;
            };
            if ee.cnt[s] == 0 {
                return false;
            }
            ee.cnt[s] -= 1;
            if ee.cnt[s] == 0 {
                ee.hash[s] = 0;
            }
            eslot = Some(s);
        }
    }

    let mut sf = sf;
    for (m, &is_elem_m) in emeas.iter().enumerate().take(usize::from(cd.nmeasures)) {
        let mi = if is_elem_m { e_i } else { r_i };
        let Some(mnull) = rv.meas_null[m] else {
            continue;
        };
        if mnull.get(mi).copied().unwrap_or(true) {
            continue;
        }
        let is_float = cd.meas_kind_at(m).is_some_and(MeasKind::is_float);
        let minmax = ((reads.minmax >> m) & 1) != 0;
        if ((reads.meas >> m) & 1) != 0 {
            let ok = if is_float {
                let Some(&fv) = rv.meas_f64[m].and_then(|s| s.get(mi)) else {
                    return false;
                };
                take_float(
                    &mut cell.measures[m],
                    fv,
                    ((reads.float_sum >> m) & 1) != 0,
                    minmax,
                )
            } else {
                let Some(&iv) = rv.meas_i64[m].and_then(|s| s.get(mi)) else {
                    return false;
                };
                take_int(&mut cell.measures[m], iv, minmax)
            };
            if !ok {
                return false;
            }
        }
        if usize::from(cd.bin_meas) == m + 1 {
            bin = if is_float {
                let Some(&fv) = rv.meas_f64[m].and_then(|s| s.get(mi)) else {
                    return false;
                };
                PreaggBins::bin_f8(cd.bin_cut, fv)
            } else {
                let Some(&iv) = rv.meas_i64[m].and_then(|s| s.get(mi)) else {
                    return false;
                };
                PreaggBins::bin_i64(cd.bin_cut, iv)
            };
            let bins = cell.bins.get_or_insert_with(PreaggBins::default);
            if bins.n[bin] == 0 {
                return false;
            }
            bins.n[bin] -= 1;
            if let Some(es) = eslot
                && (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0
            {
                let nn = cell.fact_enum_nn.get_or_insert([0; SIFT_PAG_ENUM_SLOTS]);
                if nn[es] == 0 {
                    return false;
                }
                nn[es] -= 1;
            }
        }
        if let Some(acc) = sf.as_deref_mut() {
            acc.cnt[m] += 1;
            if is_float {
                let Some(&fv) = rv.meas_f64[m].and_then(|s| s.get(mi)) else {
                    return false;
                };
                acc.add_f8(m, fv);
            } else {
                let Some(&iv) = rv.meas_i64[m].and_then(|s| s.get(mi)) else {
                    return false;
                };
                acc.isum[m] += i128::from(iv);
            }
        }
    }

    for (d, &is_elem_d) in edist.iter().enumerate().take(usize::from(cd.ndistinct)) {
        if ((reads.dist >> d) & 1) == 0 {
            continue;
        }
        let di = if is_elem_d { e_i } else { r_i };
        if rv.dist_null[d]
            .and_then(|s| s.get(di).copied())
            .unwrap_or(true)
        {
            continue;
        }
        let Some(&dv) = rv.dist_i64[d].and_then(|s| s.get(di)) else {
            return false;
        };
        let dslot = if cd.bin_meas != 0 {
            d * (SIFT_PAG_NBINS + 1) + bin
        } else {
            d
        };
        let Some(&dref) = cell.dists.get(dslot) else {
            return false;
        };
        let mode = dref.mode & SIFT_PDIST_MODE_MASK;
        if !dw.contains_key(&(cidx, dslot))
            && ((dref.mode & SIFT_PDIST_SAT_TOUCHED) != 0
                || !is_dist_integer(mode)
                || (dref.len == 0 && mode != SIFT_PDIST_INLINE_I64))
        {
            return false;
        }
        dw.entry((cidx, dslot)).or_default().push(dv);
    }
    true
}

/// Executes full in-memory row subtraction on decoded `PreaggCell`s
/// (`sift_preagg_v2_subtract` in `src/col/f2/preagg/delta.c`).
pub fn subtract_granule_cells<F>(
    cd: &PreaggCubeDesc,
    cells: &mut [PreaggCell],
    rv: &DeltaRowVals<'_>,
    rows: &[u16],
    elem_offsets: Option<&[u32]>,
    edim: &[bool; SIFT_PREAGG_MAX_DIMS],
    emeas: &[bool; SIFT_PREAGG_MAX_MEAS],
    edist: [bool; SIFT_PREAGG_MAX_DIST],
    eenum: bool,
    reads: &SubtractReads,
    out_dist_base: u32,
    mut read_dist_bytes: F,
) -> Option<Vec<u8>>
where
    F: FnMut(PreaggDistRef) -> Option<Vec<u8>>,
{
    let elements = (cd.flags & SIFT_PCUBE_ELEMENTS) != 0;
    let per_fact = (cd.flags & SIFT_PCUBE_PER_FACT) != 0 && reads.per_fact;
    let row_dim = elements && (cd.flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_ELEMENTS && !edim[0];

    let mut index: HashMap<Vec<DimValKey<'_>>, usize> = HashMap::with_capacity(cells.len());
    for (cidx, c) in cells.iter().enumerate() {
        let k = cell_key(cd, c, rv)?;
        index.insert(k, cidx);
    }

    let mut dw: HashMap<(usize, usize), Vec<i64>> = HashMap::new();
    let mut e_i = 0usize;

    for (i, &r) in rows.iter().enumerate() {
        if !elements {
            let di = [i; SIFT_PREAGG_MAX_DIMS];
            let k = row_key(cd, rv, &di, 0)?;
            let &cidx = index.get(&k)?;
            if !subtract_entry(SubtractEntryArgs {
                cd,
                cell: &mut cells[cidx],
                cidx,
                rv,
                reads,
                emeas,
                edist,
                eenum,
                dw: &mut dw,
                sf: None,
                r_i: i,
                e_i: i,
            }) {
                return None;
            }
            continue;
        }
        if row_dim {
            let mut di = [0usize; SIFT_PREAGG_MAX_DIMS];
            let mut fnull = 0u32;
            for d in 0..usize::from(cd.ndims) {
                di[d] = if edim[d] { 0 } else { i };
                if edim[d] {
                    fnull |= 1u32 << d;
                }
            }
            let k = row_key(cd, rv, &di, fnull)?;
            let &cidx = index.get(&k)?;
            if cells[cidx].hdr.row_count == 0 {
                return None;
            }
            cells[cidx].hdr.row_count -= 1;
        }
        if let Some(offs) = elem_offsets {
            let ru = usize::from(r);
            let cnt = (offs[ru + 1] - offs[ru]) as usize;
            let mut sfa: Vec<SubFactAcc> = Vec::new();
            let mut sf_map: HashMap<usize, usize> = HashMap::new();
            for _ in 0..cnt {
                let mut di = [0usize; SIFT_PREAGG_MAX_DIMS];
                for d in 0..usize::from(cd.ndims) {
                    di[d] = if edim[d] { e_i } else { i };
                }
                let k = row_key(cd, rv, &di, 0)?;
                let &cidx = index.get(&k)?;
                let sf = if per_fact {
                    let slot = *sf_map.entry(cidx).or_insert_with(|| {
                        let p = sfa.len();
                        sfa.push(SubFactAcc {
                            cidx,
                            ..SubFactAcc::default()
                        });
                        p
                    });
                    Some(&mut sfa[slot])
                } else {
                    None
                };
                if !subtract_entry(SubtractEntryArgs {
                    cd,
                    cell: &mut cells[cidx],
                    cidx,
                    rv,
                    reads,
                    emeas,
                    edist,
                    eenum,
                    dw: &mut dw,
                    sf,
                    r_i: i,
                    e_i,
                }) {
                    return None;
                }
                e_i += 1;
            }
            if per_fact && !sfa.is_empty() && !flush_sub_facts(cd, cells, reads, &sfa) {
                return None;
            }
        }
    }

    let mut out_dist = Vec::new();
    let mut work_items: Vec<((usize, usize), Vec<i64>)> = dw.into_iter().collect();
    sift_host::sort::sort_unstable_by_key(&mut work_items[..], |&(k, _)| k);
    for ((cidx, dslot), mut taken) in work_items {
        taken.sort_unstable();
        let dref = cells[cidx].dists[dslot];
        let raw_bytes = if dref.len > 0 {
            read_dist_bytes(dref)?
        } else {
            Vec::new()
        };
        let mut tmp_out = Vec::new();
        let (mut kept, sat) = retract_int_distinct(&mut tmp_out, &dref, &raw_bytes, &taken).ok()?;
        if kept.len > 0 {
            kept.off = out_dist_base.wrapping_add(out_dist.len() as u32);
            out_dist.extend_from_slice(&tmp_out);
            kept.mode |= SIFT_PDIST_PATCHED;
        }
        if sat {
            kept.mode |= SIFT_PDIST_SAT_TOUCHED;
        }
        cells[cidx].dists[dslot] = kept;
    }
    Some(out_dist)
}

/// Applies integer measure repatching on decoded cells (`sift_preagg_v2_repatch` in `delta.c`).
pub fn repatch_granule_cells(
    cd: &PreaggCubeDesc,
    cells: &mut [PreaggCell],
    rv: &DeltaRowVals<'_>,
    m: usize,
    values: &[i64],
    isnull: &[bool],
) -> bool {
    if cd.nsketches != 0
        || cd.meas_kind_at(m) != Some(MeasKind::Int64)
        || (cd.flags & SIFT_PCUBE_PER_FACT) != 0
    {
        return false;
    }
    let mut index: HashMap<Vec<DimValKey<'_>>, usize> = HashMap::with_capacity(cells.len());
    for (cidx, c) in cells.iter().enumerate() {
        let Some(k) = cell_key(cd, c, rv) else {
            return false;
        };
        index.insert(k, cidx);
    }
    let Some(old_vals) = rv.meas_i64[m] else {
        return false;
    };
    let Some(old_null) = rv.meas_null[m] else {
        return false;
    };
    for i in 0..values.len() {
        let di = [i; SIFT_PREAGG_MAX_DIMS];
        let Some(k) = row_key(cd, rv, &di, 0) else {
            return false;
        };
        let Some(&cidx) = index.get(&k) else {
            return false;
        };
        let cell = &mut cells[cidx];
        if cell.hdr.row_count == 0 {
            return false;
        }
        let pm = &mut cell.measures[m];
        if !old_null[i] {
            let sum = ((i128::from(pm.words[1] as i64)) << 64) | i128::from(pm.words[0]);
            let next = sum.wrapping_sub(i128::from(old_vals[i]));
            pm.words[0] = next as u64;
            pm.words[1] = (next >> 64) as u64;
            pm.count_nonnull = pm.count_nonnull.saturating_sub(1);
            if usize::from(cd.bin_meas) == m + 1 {
                let b = PreaggBins::bin_i64(cd.bin_cut, old_vals[i]);
                let bins = cell.bins.get_or_insert_with(PreaggBins::default);
                if bins.n[b] == 0 {
                    return false;
                }
                bins.n[b] -= 1;
            }
        }
        if !isnull[i] {
            let sum = ((i128::from(pm.words[1] as i64)) << 64) | i128::from(pm.words[0]);
            let next = sum.wrapping_add(i128::from(values[i]));
            pm.words[0] = next as u64;
            pm.words[1] = (next >> 64) as u64;
            pm.count_nonnull += 1;
            if usize::from(cd.bin_meas) == m + 1 {
                let b = PreaggBins::bin_i64(cd.bin_cut, values[i]);
                let bins = cell.bins.get_or_insert_with(PreaggBins::default);
                bins.n[b] += 1;
            }
        }
    }
    let _ = SIFT_PM_COUNT_MASK;
    true
}

/// Computes sorted newly-dead row ordinals (`cur \ prior`) for one granule
/// (`sift_preagg_dv_granule_newly_dead` in `build_read.c`).
/// Returns `None` if `prior` is not a subset of `cur`, or if newly-dead rows exceed `cap` / `delta_ok`.
pub fn dv_granule_newly_dead(
    prior: &[u16],
    cur: &[u16],
    nrows: u16,
    dead_max: usize,
    dead_pct: u32,
) -> Option<Vec<u16>> {
    let delta_ok = |nd: usize| -> bool {
        nd <= dead_max && (nd as u64) * 100 <= u64::from(nrows) * u64::from(dead_pct)
    };
    if cur.is_empty() {
        return prior.is_empty().then(Vec::new);
    }
    if prior.is_empty() {
        return delta_ok(cur.len()).then(|| cur.to_vec());
    }
    if cur == prior {
        return Some(Vec::new());
    }
    let mut diff = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < cur.len() || j < prior.len() {
        if j == prior.len() || (i < cur.len() && cur[i] < prior[j]) {
            if diff.len() >= dead_max {
                return None;
            }
            diff.push(cur[i]);
            i += 1;
        } else if i < cur.len() && cur[i] == prior[j] {
            i += 1;
            j += 1;
        } else {
            return None;
        }
    }
    if !diff.is_empty() && !delta_ok(diff.len()) {
        return None;
    }
    Some(diff)
}

/// Maps logical `want[..ncols]` flags to physical column flags via optional `remap`
/// (`sift_preagg_physical_columns` in `build_read.c`).
pub fn map_physical_columns(want: &[bool], remap: Option<&[i16]>, part_ncols: usize) -> Vec<bool> {
    let mut phys_want = vec![false; part_ncols];
    for (leaf, &w) in want.iter().enumerate() {
        if !w {
            continue;
        }
        let phys = match remap {
            Some(rm) => rm.get(leaf).copied().unwrap_or(-1),
            None => leaf as i16,
        };
        if phys >= 0 && (phys as usize) < part_ncols {
            phys_want[phys as usize] = true;
        }
    }
    phys_want
}

const MONTH_DAY_MIN: i64 = -2_451_000;
const MONTH_DAY_MAX: i64 = 106_751_000;

/// Rewrites raw column values into the cube keys of `kind`; false when a value has no key.
pub fn normalize_dim_values(kind: DimKind, vals: &mut [i64], nulls: &mut [bool]) -> bool {
    let cells = vals.iter_mut().zip(nulls.iter_mut());
    if kind == DimKind::NullFlag {
        for (val, null) in cells {
            *val = i64::from(!*null);
            *null = false;
        }
        return true;
    }
    let month = kind == DimKind::Month;
    if !month && trunc_stride(kind) == 0 {
        return true;
    }
    for (val, _) in cells.filter(|(_, null)| !**null) {
        let key = if !month {
            trunc_value(kind, *val)
        } else if (MONTH_DAY_MIN..=MONTH_DAY_MAX).contains(val) {
            Some(i64::from(date_month(*val as i32)))
        } else {
            None
        };
        let Some(key) = key else {
            return false;
        };
        *val = key;
    }
    true
}
