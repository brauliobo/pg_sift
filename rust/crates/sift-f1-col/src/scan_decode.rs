#![forbid(unsafe_code)]

//! Internal chunk decoding, zone computation, and pruning helpers for [`crate::scan`].

use std::collections::HashMap;

use sift_col_api::{
    ColDef, ColDict, ColOp, ColPred, ColPrune, ColRow, ColSchema, ColSel, ColStore, ColTest,
    ColType, ColValue, ColVec, ColZone, f8_from_key, f8_to_key, str_matches_op, str_prefix_key,
};
use sift_f1_store::enc::{F1Chunk, F1UnitRecord, SiftCZone, parse_f1_chunk};
use sift_f1_store::f1_preagg::{ColpHeader, F1CubeBlob};
use sift_f1_store::f1_scope::ScopeSuperBlock;
use sift_f1_store::live::live1_dirty;
use sift_f1_store::seg::F1SegmentReader;
use sift_f1_store::wire::{SiftComp, SiftKeyRange, SiftSegEntry};
use sift_host::{Host, RelHandle, SiftError};

use crate::wbuf::WbufKeys;

/// Decoded in-memory state of one immutable segment opened by [`crate::scan::F1ColSource`].
#[derive(Debug)]
pub(crate) struct OpenedImmSeg {
    pub entry: SiftSegEntry,
    pub zones: Vec<Vec<SiftCZone>>,
    pub dicts: Vec<Option<ColDict>>,
    pub colp: Option<(ColpHeader, Vec<F1CubeBlob>, Option<ScopeSuperBlock>)>,
    pub units_cache: HashMap<usize, F1UnitRecord>,
    pub unit_dirty: Vec<bool>,
}

/// Builds `(nulls_bitmap, ovf_bitmap)` from an iterator of `(is_null, is_ovf)` flags.
pub(crate) fn collect_null_ovf_bitmaps<I>(
    flags: I,
    len: usize,
) -> (Option<Vec<u64>>, Option<Vec<u64>>)
where
    I: IntoIterator<Item = (bool, bool)>,
{
    let words = len.div_ceil(64);
    let mut nulls = vec![0u64; words];
    let mut ovf = vec![0u64; words];
    let mut any_null = false;
    let mut any_ovf = false;
    for (i, (is_n, is_o)) in flags.into_iter().enumerate() {
        if is_n {
            nulls[i / 64] |= 1u64 << (i % 64);
            any_null = true;
        }
        if is_o {
            ovf[i / 64] |= 1u64 << (i % 64);
            any_ovf = true;
        }
    }
    (any_null.then_some(nulls), any_ovf.then_some(ovf))
}

pub(crate) fn open_imm_segment<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: SiftSegEntry,
    schema: &ColSchema,
) -> Result<OpenedImmSeg, SiftError> {
    let mut reader = F1SegmentReader::open(host, rel, entry)?;
    let ncols = schema.ncols();
    let nsb = reader.sbdir.len();

    let mut dicts = Vec::with_capacity(ncols);
    for c in 0..ncols {
        if let Some(d) = reader.read_dict(host, c)? {
            dicts.push(Some(ColDict {
                id: (entry.generation << 16) | (c as u64),
                offsets: d.offsets,
                bytes: d.bytes,
                sorted: d.sorted,
                row_counts: d.rows,
            }));
        } else {
            dicts.push(None);
        }
    }

    let colp = reader.read_colp().ok();
    let dirty_bm = live1_dirty(host, rel, &reader.live)?;
    let mut zones = vec![vec![SiftCZone::default(); nsb]; ncols];
    let mut unit_dirty = Vec::with_capacity(nsb);
    for u in 0..nsb {
        unit_dirty.push(((dirty_bm[u / 8] >> (u % 8)) & 1) != 0);
        let urec = reader.read_unit(u)?;
        for (c, z_col) in zones.iter_mut().enumerate().take(ncols) {
            if let Some(raw_ch) = &urec.chunks[c] {
                let ch = parse_f1_chunk(raw_ch)?;
                let store = crate::to_store_col(schema.cols[c].store);
                if store == sift_f1_store::enc::ColStore::Var {
                    let nnull = ch
                        .nulls
                        .as_ref()
                        .map_or(0u32, |bm| bm.iter().map(|w| w.count_ones()).sum());
                    z_col[u] = SiftCZone {
                        nvals: ch.n,
                        nnull,
                        ..SiftCZone::default()
                    };
                } else {
                    let vals = ch.decode_i64(host)?;
                    z_col[u] =
                        SiftCZone::from_i64(&vals, ch.nulls.as_deref(), ch.ovf.as_deref(), store);
                }
            }
        }
    }

    Ok(OpenedImmSeg {
        entry,
        zones,
        dicts,
        colp,
        units_cache: HashMap::new(),
        unit_dirty,
    })
}

pub(crate) fn czone_to_col_zone(z: &SiftCZone) -> ColZone {
    ColZone {
        min: z.min,
        max: z.max,
        sum_i: z.sum_i,
        sum_f: z.sum_f,
        nvals: z.nvals,
        nnull: z.nnull,
        nosum: (z.flags & sift_f1_store::enc::SIFT_COLZ_NOSUM) != 0,
        has_nan: (z.flags & sift_f1_store::enc::SIFT_COLZ_NAN) != 0,
        is_const: (z.flags & sift_f1_store::enc::SIFT_COLZ_CONST) != 0,
        has_ovf: (z.flags & sift_f1_store::enc::SIFT_COLZ_OVERFLOW) != 0,
        inline_vals: (z.flags & sift_f1_store::enc::SIFT_COLZ_INLINE) != 0,
    }
}

pub(crate) fn compile_seg_tests(
    schema: &ColSchema,
    dicts: &[Option<ColDict>],
    preds: &[ColPred],
) -> Vec<ColTest> {
    preds
        .iter()
        .map(|p| ColTest::compile(&schema.cols[p.col], dicts[p.col].as_ref(), p))
        .collect()
}

pub(crate) fn eval_prune_imm(
    schema: &ColSchema,
    dicts: &[Option<ColDict>],
    zones: &[Vec<SiftCZone>],
    unit_idx: usize,
    prune: &ColPrune,
) -> bool {
    for p in &prune.preds {
        let t = ColTest::compile(&schema.cols[p.col], dicts[p.col].as_ref(), p);
        let cz = &zones[p.col][unit_idx];
        let zset = (schema.cols[p.col].store == ColStore::Str).then_some(&cz.set);
        if !t.zone_may_pass(&czone_to_col_zone(cz), zset) {
            return false;
        }
    }
    if let Some(kcol) = prune.key_col
        && !prune.exact_set.is_empty()
    {
        let cz = &zones[kcol][unit_idx];
        if cz.nnull >= cz.nvals {
            return false;
        }
        let pos = prune.exact_set.partition_point(|&k| k < cz.min);
        if pos >= prune.exact_set.len() || prune.exact_set[pos] > cz.max {
            return false;
        }
    }
    if prune.kids.is_empty() {
        return true;
    }
    if prune.any {
        prune
            .kids
            .iter()
            .any(|k| eval_prune_imm(schema, dicts, zones, unit_idx, k))
    } else {
        prune
            .kids
            .iter()
            .all(|k| eval_prune_imm(schema, dicts, zones, unit_idx, k))
    }
}

pub(crate) fn filter_chunk<H: Host>(
    host: &H,
    ch: &F1Chunk,
    def: &ColDef,
    test: &ColTest,
    pred: &ColPred,
    sel: &mut ColSel,
) -> Result<(), SiftError> {
    let n = ch.n as usize;
    let is_null = |i: usize| {
        ch.nulls
            .as_ref()
            .is_some_and(|bm| ((bm[i / 64] >> (i % 64)) & 1) != 0)
    };
    let is_ovf = |i: usize| {
        ch.ovf
            .as_ref()
            .is_some_and(|bm| ((bm[i / 64] >> (i % 64)) & 1) != 0)
    };

    if def.store == ColStore::Var
        || matches!(
            ch.enc,
            sift_f1_store::enc::SIFT_COLENC_STRS | sift_f1_store::enc::SIFT_COLENC_ISTR
        )
    {
        let (offs, bytes) = ch.decode_strs(host)?;
        for i in 0..n {
            if !sel.test(i as u32) || is_ovf(i) {
                continue;
            }
            let keep = if is_null(i) {
                pred.op == ColOp::IsNull
            } else {
                test.eval_str(&bytes[offs[i] as usize..offs[i + 1] as usize])
            };
            if !keep {
                sel.clear(i as u32);
            }
        }
        return Ok(());
    }

    let vals = ch.decode_i64(host)?;
    for (i, &k) in vals.iter().enumerate() {
        if !sel.test(i as u32) || is_ovf(i) {
            continue;
        }
        let keep = if is_null(i) {
            pred.op == ColOp::IsNull
        } else {
            test.eval_i64(k)
        };
        if !keep {
            sel.clear(i as u32);
        }
    }
    Ok(())
}

pub(crate) fn decode_chunk_to_vec<H: Host>(
    host: &H,
    ch: &F1Chunk,
    def: &ColDef,
    dict: Option<ColDict>,
    sel: Option<&ColSel>,
) -> Result<ColVec, SiftError> {
    let pick: Vec<usize> = match sel {
        Some(s) if def.parent < 0 => s.to_indices().into_iter().map(|i| i as usize).collect(),
        _ => (0..ch.n as usize).collect(),
    };
    let (nulls, ovf) = collect_null_ovf_bitmaps(
        pick.iter().map(|&src_i| {
            let is_n = ch
                .nulls
                .as_ref()
                .is_some_and(|bm| ((bm[src_i / 64] >> (src_i % 64)) & 1) != 0);
            let is_o = ch
                .ovf
                .as_ref()
                .is_some_and(|bm| ((bm[src_i / 64] >> (src_i % 64)) & 1) != 0);
            (is_n, is_o)
        }),
        pick.len(),
    );

    let mut vec = ColVec {
        store: def.store,
        n: pick.len() as u32,
        nulls,
        ovf,
        ..ColVec::default()
    };
    if def.store == ColStore::Var
        || matches!(
            ch.enc,
            sift_f1_store::enc::SIFT_COLENC_STRS | sift_f1_store::enc::SIFT_COLENC_ISTR
        )
    {
        let (offs, bytes) = ch.decode_strs(host)?;
        vec.voff.push(0);
        for &src_i in &pick {
            vec.vbytes
                .extend_from_slice(&bytes[offs[src_i] as usize..offs[src_i + 1] as usize]);
            vec.voff.push(vec.vbytes.len() as u64);
        }
        return Ok(vec);
    }

    let raw = ch.decode_i64(host)?;
    match def.store {
        ColStore::Int => vec.ints = pick.iter().map(|&i| raw[i]).collect(),
        ColStore::F4 | ColStore::F8 => {
            vec.floats = pick.iter().map(|&i| f8_from_key(raw[i])).collect()
        }
        ColStore::Str => {
            vec.codes = pick.iter().map(|&i| raw[i] as u32).collect();
            vec.dict = dict;
        }
        ColStore::Var => {}
    }
    Ok(vec)
}

pub(crate) fn read_wbuf_col(
    def: &ColDef,
    rows: &[ColRow],
    col: usize,
    sel: Option<&ColSel>,
) -> Result<ColVec, SiftError> {
    let pick: Vec<usize> = match sel {
        Some(s) => s.to_indices().into_iter().map(|i| i as usize).collect(),
        None => (0..rows.len()).collect(),
    };
    let vals: Vec<&ColValue> = if def.parent >= 0 {
        pick.iter()
            .flat_map(|&r| rows[r].elems[col].iter())
            .collect()
    } else {
        pick.iter().map(|&r| &rows[r].vals[col]).collect()
    };
    let (nulls, ovf) =
        collect_null_ovf_bitmaps(vals.iter().map(|v| (v.is_null(), v.overflow)), vals.len());
    let mut out = ColVec {
        store: def.store,
        n: vals.len() as u32,
        nulls,
        ovf,
        ..ColVec::default()
    };
    match def.store {
        ColStore::Int => out.ints = vals.iter().map(|v| v.as_i64().unwrap_or(0)).collect(),
        ColStore::F4 | ColStore::F8 => {
            out.floats = vals.iter().map(|v| v.as_f64().unwrap_or(0.0)).collect();
        }
        ColStore::Str | ColStore::Var => {
            out.voff.push(0);
            for v in &vals {
                if let Some(b) = v.as_bytes() {
                    out.vbytes.extend_from_slice(b);
                }
                out.voff.push(out.vbytes.len() as u64);
            }
        }
    }
    Ok(out)
}

pub(crate) fn eval_col_vec_slot(cv: &ColVec, idx: usize, pred: &ColPred) -> bool {
    if cv.is_ovf(idx) {
        return true;
    }
    if cv.is_null(idx) {
        return pred.op == ColOp::IsNull;
    }
    if pred.op == ColOp::NotNull {
        return true;
    }
    match cv.store {
        ColStore::Int => {
            let def = ColDef::scalar(0, 1, ColStore::Int, ColType::Int8, "");
            ColTest::compile(&def, None, pred).eval_i64(cv.ints[idx])
        }
        ColStore::F4 | ColStore::F8 => {
            let def = ColDef::scalar(0, 1, ColStore::F8, ColType::Float8, "");
            ColTest::compile(&def, None, pred).eval_i64(f8_to_key(cv.floats[idx]))
        }
        ColStore::Str | ColStore::Var => cv
            .str_at(idx)
            .is_some_and(|s| str_matches_op(pred.op, s, &pred.vals)),
    }
}

pub(crate) fn compute_wbuf_unit_zones(schema: &ColSchema, rows: &[ColRow]) -> Vec<ColZone> {
    let mut out = Vec::with_capacity(schema.ncols());
    for (c, def) in schema.cols.iter().enumerate() {
        let mut z = ColZone {
            min: i64::MAX,
            max: i64::MIN,
            nvals: rows.len() as u32,
            inline_vals: def.store == ColStore::Str,
            ..ColZone::default()
        };
        let mut sum_i = 0i128;
        let mut has_val = false;
        for r in rows {
            let v = &r.vals[c];
            if v.overflow {
                z.has_ovf = true;
            }
            if v.is_null() {
                z.nnull += 1;
                continue;
            }
            has_val = true;
            match def.store {
                ColStore::Int => {
                    let k = v.as_i64().unwrap_or(0);
                    z.min = z.min.min(k);
                    z.max = z.max.max(k);
                    sum_i += i128::from(k);
                }
                ColStore::F4 | ColStore::F8 => {
                    let f = v.as_f64().unwrap_or(0.0);
                    let k = f8_to_key(f);
                    z.min = z.min.min(k);
                    z.max = z.max.max(k);
                    z.sum_f += f;
                    if f.is_nan() {
                        z.has_nan = true;
                    }
                }
                ColStore::Str | ColStore::Var => {
                    if let Some(b) = v.as_bytes() {
                        let pk = str_prefix_key(b);
                        z.min = z.min.min(pk);
                        z.max = z.max.max(pk);
                    }
                }
            }
        }
        if !has_val {
            z.min = 0;
            z.max = 0;
        } else if z.min == z.max {
            z.is_const = true;
        }
        if def.store == ColStore::Int {
            if sum_i < i128::from(i64::MIN) || sum_i > i128::from(i64::MAX) {
                z.nosum = true;
            } else {
                z.sum_i = sum_i as i64;
            }
        }
        out.push(z);
    }
    out
}

pub(crate) fn key_range_to_wbuf_keys(kr: Option<&SiftKeyRange>) -> Option<WbufKeys> {
    let kr = kr?;
    let lo = match kr.keys.lo.comp(0) {
        SiftComp::Value(v) => v,
        _ => i64::MIN,
    };
    let hi = match kr.keys.hi.comp(0) {
        SiftComp::Value(v) => v,
        _ => i64::MAX,
    };
    if lo == i64::MIN && hi == i64::MAX {
        None
    } else {
        Some(WbufKeys { leaf: 0, lo, hi })
    }
}
