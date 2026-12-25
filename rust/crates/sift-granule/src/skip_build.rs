//! `SKP2` Skip Index builder and multi-part joiner mirroring
//! `src/col/skip/{build,join}.c`.

use std::collections::HashSet;

use sift_host::SiftError;
use sift_sketches::{SBBF_BPK, SBBF_BPK_LEAN, Sbbf, sbbf::nblocks as sbbf_nblocks};

use crate::enc_str::DictEnc;
use crate::skip::{
    AuxBudget, SKIP_DECL_BLOOM, SKIP_DECL_TRIGRAM, SKIP_DESC_EXPLICIT, SKIP_DICT_MAX,
    SKIP_EXACT_HASHES, SKIP_EXACT_MAX, SKIP_FILTER_MIN_ROWS, SKIP_GRAN_EMPTY, SKIP_GRAN_NONE,
    SKIP_GRAN_PRESENT, SKIP_MAGIC, SKIP_SATURATED_PCT, SKIP_SPAN, SKIP_TRIGRAM_MAX_BLOCKS,
    SKIP_TRIGRAM_SATURATE, SKIP_VERSION, SkipColDesc, SkipIndexHeader, SkipIndexReader,
    SkipIntBitset64, SkipKind, skip_hash_bytes, skip_hash_i64, skip_hash_trigram, skip_param_joins,
    skip_trigram,
};
use crate::{ColHint, ColIn, ColKind, corrupt, pad8, put_i64_le, put_u32_le, put_u64_le, rup8};

const AUX_EXPLICIT_SKIP_CAP: u64 = 64 << 20;
const AUX_SKIP_AGG_CAP: u64 = 64 << 20;

#[derive(Clone, Debug)]
struct Stream {
    col: u16,
    kind: SkipKind,
    is_explicit: bool,
    param: u16,
    data: Vec<u8>,
    plen: Vec<u32>,
    flags: Vec<u8>,
}

impl Stream {
    fn new(col: u16, kind: SkipKind, param: u16, ng: usize, is_explicit: bool) -> Self {
        Self {
            col,
            kind,
            is_explicit,
            param,
            data: Vec::new(),
            plen: vec![0u32; ng],
            flags: vec![SKIP_GRAN_NONE; ng],
        }
    }

    fn put(&mut self, g: usize, payload: &[u8]) {
        self.flags[g] = SKIP_GRAN_PRESENT;
        self.plen[g] = payload.len() as u32;
        self.data.extend_from_slice(payload);
    }
}

fn col_eligible(c: &ColIn<'_>) -> bool {
    if c.group1 > 0 || c.eoff.is_some() {
        return false;
    }
    match c.kind {
        ColKind::Int => matches!(c.hint, ColHint::Auto | ColHint::Num64 | ColHint::Bool),
        ColKind::Str => matches!(c.hint, ColHint::Auto | ColHint::View | ColHint::Uuid),
        ColKind::F8 => false,
    }
}

fn distinct_hashes(col: &ColIn<'_>, from: usize, to: usize, cap: usize) -> Option<Vec<u64>> {
    let mut set = HashSet::new();
    for r in from..to {
        if col.is_null_at(r) {
            continue;
        }
        let h = match col.kind {
            ColKind::Int => skip_hash_i64(col.ints[r]),
            ColKind::Str => skip_hash_bytes(col.strs[r]),
            ColKind::F8 => continue,
        };
        set.insert(h);
        if set.len() > cap {
            return None;
        }
    }
    let mut v: Vec<u64> = set.into_iter().collect();
    v.sort_unstable();
    Some(v)
}

fn put_unsaturated(s: &mut Stream, g: usize, sbbf: &Sbbf) {
    let bytes = sbbf.encode();
    let set_bits: u64 = bytes.iter().map(|b| u64::from(b.count_ones())).sum();
    let total_bits = (bytes.len() as u64) * 8;
    if set_bits * 100 < total_bits * SKIP_SATURATED_PCT {
        s.put(g, &bytes);
    }
}

fn build_bloom_stream(
    col: &ColIn<'_>,
    col_idx: u16,
    gstart: &[usize],
    want: &[bool],
    bpk: u32,
    is_explicit: bool,
) -> Stream {
    let ng = gstart.len() - 1;
    let mut s = Stream::new(col_idx, SkipKind::BloomSb, bpk as u16, ng, is_explicit);
    for g in 0..ng {
        if !want[g] {
            continue;
        }
        let from = gstart[g];
        let to = gstart[g + 1];
        let n = to - from;
        if !is_explicit && n < SKIP_FILTER_MIN_ROWS {
            continue;
        }
        let Some(hashes) = distinct_hashes(col, from, to, 16_384) else {
            continue;
        };
        if hashes.is_empty() {
            continue;
        }
        let nb = sbbf_nblocks(hashes.len() as u32, bpk);
        if let Ok(mut sbbf) = Sbbf::new(nb) {
            sbbf.insert_batch(&hashes);
            put_unsaturated(&mut s, g, &sbbf);
        }
    }
    s
}

fn build_trigram_stream(
    col: &ColIn<'_>,
    col_idx: u16,
    gstart: &[usize],
    want: &[bool],
    bpk: u32,
    is_explicit: bool,
) -> Stream {
    let ng = gstart.len() - 1;
    let mut s = Stream::new(col_idx, SkipKind::TrigramSb, bpk as u16, ng, is_explicit);
    for g in 0..ng {
        if !want[g] {
            continue;
        }
        let from = gstart[g];
        let to = gstart[g + 1];
        let n = to - from;
        if !is_explicit && n < SKIP_FILTER_MIN_ROWS {
            continue;
        }
        let mut tris: HashSet<u32> = HashSet::new();
        let mut saturated = false;
        for r in from..to {
            if col.is_null_at(r) {
                continue;
            }
            let bytes = col.strs[r];
            for win in bytes.windows(3) {
                let t = skip_trigram([win[0], win[1], win[2]]);
                tris.insert(t);
                if tris.len() > SKIP_TRIGRAM_SATURATE {
                    saturated = true;
                    break;
                }
            }
            if saturated {
                break;
            }
        }
        if saturated || tris.is_empty() {
            continue;
        }
        let nb = sbbf_nblocks(tris.len() as u32, bpk).min(SKIP_TRIGRAM_MAX_BLOCKS);
        if let Ok(mut sbbf) = Sbbf::new(nb) {
            for t in tris {
                sbbf.insert_hash(skip_hash_trigram(t));
            }
            put_unsaturated(&mut s, g, &sbbf);
        }
    }
    s
}

fn avg_str_len(col: &ColIn<'_>, nrows: usize) -> u64 {
    let mut bytes = 0u64;
    let mut cnt = 0u64;
    for r in 0..nrows.min(4096) {
        if cnt >= 1024 {
            break;
        }
        if !col.is_null_at(r) {
            bytes += col.strs[r].len() as u64;
            cnt += 1;
        }
    }
    bytes.checked_div(cnt).unwrap_or(0)
}

/// Builds a `SKP2` skip-index section across granules `[gstart[g]..gstart[g+1])`
/// (`sift_skip_build`). Returns `None` if no column produced any skip summary.
pub fn build_skip_index(
    cols: &[ColIn<'_>],
    nrows: usize,
    gstart: &[usize],
    dicts: Option<&[Option<&DictEnc>]>,
    skip_decl: Option<&[u8]>,
    aux: &AuxBudget,
) -> Option<Vec<u8>> {
    if gstart.len() < 2 {
        return None;
    }
    let ng = gstart.len() - 1;
    let budget = aux.skip_budget();
    let has_explicit = skip_decl.is_some_and(|sd| sd.iter().any(|&d| d != 0));
    if budget == 0 && !has_explicit {
        return None;
    }
    let auto_cap = budget.min(AUX_SKIP_AGG_CAP);
    let exp_cap = budget
        .clamp(AUX_EXPLICIT_SKIP_CAP, AUX_SKIP_AGG_CAP)
        .max(auto_cap);
    let meta = rup8((ng + 1) * 4 + ng) as u64;

    let mut streams: Vec<Stream> = Vec::new();
    let mut empty: Vec<Vec<bool>> = vec![vec![false; ng]; cols.len()];

    struct Cand {
        col: usize,
        kind: SkipKind,
        want: Vec<bool>,
        weight: u64,
        is_explicit: bool,
    }
    let mut cands: Vec<Cand> = Vec::new();
    let mut exact_used = SkipIndexHeader::SIZE as u64;

    let find_or_create =
        |streams: &mut Vec<Stream>, col: u16, kind: SkipKind, param: u16| -> usize {
            if let Some(pos) = streams.iter().position(|s| s.col == col && s.kind == kind) {
                pos
            } else {
                streams.push(Stream::new(col, kind, param, ng, false));
                streams.len() - 1
            }
        };

    for (c, col) in cols.iter().enumerate() {
        if !col_eligible(col) {
            continue;
        }
        let decl = skip_decl.and_then(|sd| sd.get(c).copied()).unwrap_or(0);
        let exp_bloom = (decl & SKIP_DECL_BLOOM) != 0;
        let exp_trigram = (decl & SKIP_DECL_TRIGRAM) != 0;
        if budget == 0 && !exp_bloom && !exp_trigram {
            continue;
        }
        let dict = dicts.and_then(|ds| ds.get(c).copied().flatten());
        let small_dict = dict.is_some_and(|d| d.strings.len() <= SKIP_DICT_MAX);
        let mut wide = vec![false; ng];
        let mut text = vec![false; ng];
        let prev_ns = streams.len();

        for g in 0..ng {
            let from = gstart[g];
            let to = gstart[g + 1];
            let mut nn = 0usize;
            for r in from..to {
                if !col.is_null_at(r) {
                    nn += 1;
                }
            }
            if nn == 0 {
                empty[c][g] = true;
                continue;
            }
            if budget > 0 && exact_used < auto_cap {
                if col.kind == ColKind::Int {
                    let mut mn = i64::MAX;
                    let mut mx = i64::MIN;
                    for r in from..to {
                        if !col.is_null_at(r) {
                            let v = col.ints[r];
                            mn = mn.min(v);
                            mx = mx.max(v);
                        }
                    }
                    if (mx as u64).wrapping_sub(mn as u64) < SKIP_SPAN {
                        let mut bits = 0u64;
                        for r in from..to {
                            if !col.is_null_at(r) {
                                bits |= 1u64 << ((col.ints[r] as u64).wrapping_sub(mn as u64));
                            }
                        }
                        let bs = SkipIntBitset64 { base: mn, bits };
                        let si = find_or_create(&mut streams, c as u16, SkipKind::IntBitset64, 0);
                        streams[si].put(g, &bs.to_bytes());
                    } else {
                        let mut vals: Vec<i64> = Vec::new();
                        let mut few = true;
                        for r in from..to {
                            if col.is_null_at(r) {
                                continue;
                            }
                            let v = col.ints[r];
                            if !vals.contains(&v) {
                                if vals.len() >= SKIP_EXACT_MAX {
                                    few = false;
                                    break;
                                }
                                vals.push(v);
                            }
                        }
                        if few {
                            vals.sort_unstable();
                            let mut p = Vec::with_capacity(8 + vals.len() * 8);
                            put_u32_le(&mut p, vals.len() as u32);
                            put_u32_le(&mut p, 0);
                            for v in vals {
                                put_i64_le(&mut p, v);
                            }
                            let si = find_or_create(&mut streams, c as u16, SkipKind::ExactSet, 0);
                            streams[si].put(g, &p);
                        } else {
                            wide[g] = true;
                        }
                    }
                } else if col.kind == ColKind::Str {
                    if let Some(d) = dict
                        && d.strings.len() <= SKIP_DICT_MAX
                        && ng > 1
                    {
                        let nwords = d.strings.len().div_ceil(64);
                        let mut bits = vec![0u64; nwords];
                        for r in from..to {
                            if !col.is_null_at(r) {
                                let code = if let Some(dc) = col.dcode {
                                    dc[r]
                                } else {
                                    d.find(col.strs[r]).unwrap_or(0)
                                } as usize;
                                bits[code >> 6] |= 1u64 << (code & 63);
                            }
                        }
                        let mut pay = Vec::with_capacity(nwords * 8);
                        for w in bits {
                            put_u64_le(&mut pay, w);
                        }
                        let si = find_or_create(
                            &mut streams,
                            c as u16,
                            SkipKind::DictBitset,
                            nwords as u16,
                        );
                        streams[si].put(g, &pay);
                    } else if let Some(hashes) = distinct_hashes(col, from, to, SKIP_EXACT_MAX) {
                        let mut p = Vec::with_capacity(8 + hashes.len() * 8);
                        put_u32_le(&mut p, hashes.len() as u32);
                        put_u32_le(&mut p, 0);
                        for h in hashes {
                            put_u64_le(&mut p, h);
                        }
                        let si = find_or_create(
                            &mut streams,
                            c as u16,
                            SkipKind::ExactSet,
                            SKIP_EXACT_HASHES,
                        );
                        streams[si].put(g, &p);
                    } else {
                        wide[g] = true;
                    }
                }
            } else {
                wide[g] = true;
            }
            text[g] = col.kind == ColKind::Str && (exp_trigram || !small_dict);
        }

        for s in &streams[prev_ns..] {
            exact_used += (SkipColDesc::SIZE as u64) + meta + (s.data.len() as u64);
        }

        if exp_bloom {
            cands.push(Cand {
                col: c,
                kind: SkipKind::BloomSb,
                want: wide,
                weight: 0,
                is_explicit: true,
            });
        } else if budget > 0 && aux.bloom_ok(dict.map_or(u64::MAX, |d| d.strings.len() as u64)) {
            cands.push(Cand {
                col: c,
                kind: SkipKind::BloomSb,
                want: wide,
                weight: 0,
                is_explicit: false,
            });
        }

        if exp_trigram && col.kind == ColKind::Str {
            cands.push(Cand {
                col: c,
                kind: SkipKind::TrigramSb,
                want: text,
                weight: 0,
                is_explicit: true,
            });
        } else if budget > 0
            && col.kind == ColKind::Str
            && !small_dict
            && aux.trigram_ok(avg_str_len(col, nrows))
        {
            cands.push(Cand {
                col: c,
                kind: SkipKind::TrigramSb,
                want: text,
                weight: 0,
                is_explicit: false,
            });
        }
    }

    let mut auto_weight = 0u64;
    for cd in &mut cands {
        for g in 0..ng {
            if cd.want[g] && (cd.is_explicit || gstart[g + 1] - gstart[g] >= SKIP_FILTER_MIN_ROWS) {
                cd.weight += 1;
            }
        }
        if !cd.is_explicit {
            auto_weight += cd.weight;
        }
    }

    let mut auto_bytes = SkipIndexHeader::SIZE as u64;
    for s in &streams {
        auto_bytes += (SkipColDesc::SIZE as u64) + meta + (s.data.len() as u64);
    }
    let mut exp_bytes = SkipIndexHeader::SIZE as u64;

    let build_and_keep = |cd: &Cand, avail: u64, streams: &mut Vec<Stream>, used: &mut u64| {
        let overhead = (SkipColDesc::SIZE as u64) + meta;
        if avail <= overhead {
            return;
        }
        let pay_budget = avail - overhead;
        let mut s = match cd.kind {
            SkipKind::BloomSb => build_bloom_stream(
                &cols[cd.col],
                cd.col as u16,
                gstart,
                &cd.want,
                SBBF_BPK,
                cd.is_explicit,
            ),
            SkipKind::TrigramSb => build_trigram_stream(
                &cols[cd.col],
                cd.col as u16,
                gstart,
                &cd.want,
                SBBF_BPK,
                cd.is_explicit,
            ),
            _ => return,
        };
        if (s.data.len() as u64) > pay_budget {
            s = match cd.kind {
                SkipKind::BloomSb => build_bloom_stream(
                    &cols[cd.col],
                    cd.col as u16,
                    gstart,
                    &cd.want,
                    SBBF_BPK_LEAN,
                    cd.is_explicit,
                ),
                SkipKind::TrigramSb => build_trigram_stream(
                    &cols[cd.col],
                    cd.col as u16,
                    gstart,
                    &cd.want,
                    SBBF_BPK_LEAN,
                    cd.is_explicit,
                ),
                _ => return,
            };
        }
        if !s.data.is_empty() && (s.data.len() as u64) <= pay_budget {
            *used += overhead + (s.data.len() as u64);
            streams.push(s);
        }
    };

    for cd in &cands {
        if cd.is_explicit && cd.weight > 0 && exp_bytes < exp_cap {
            build_and_keep(cd, exp_cap - exp_bytes, &mut streams, &mut exp_bytes);
        }
    }
    for pass in 0..3 {
        for cd in &cands {
            if cd.is_explicit || cd.weight == 0 {
                continue;
            }
            let is_str = cols[cd.col].kind == ColKind::Str;
            let take = match pass {
                0 => is_str && cd.kind == SkipKind::BloomSb,
                1 => is_str && cd.kind == SkipKind::TrigramSb,
                _ => !is_str,
            };
            if take && auto_weight > 0 {
                if auto_bytes < auto_cap {
                    let share = (auto_cap - auto_bytes) * cd.weight / auto_weight;
                    build_and_keep(cd, share, &mut streams, &mut auto_bytes);
                }
                auto_weight -= cd.weight;
            }
        }
    }

    if streams.is_empty() {
        return None;
    }

    streams.sort_by_key(|a| (a.col, a.kind));
    let nslots = streams.len();
    let at_base = (SkipIndexHeader::SIZE + nslots * SkipColDesc::SIZE) as u64;
    let mut descs: Vec<SkipColDesc> = Vec::with_capacity(nslots);
    let mut body = Vec::new();
    let mut auto_used = 0u64;

    for s in &mut streams {
        let stream_bytes = meta + (s.data.len() as u64);
        let cur_end = at_base + (body.len() as u64) + stream_bytes;
        if s.is_explicit {
            if cur_end > exp_cap || cur_end > u64::from(u32::MAX) {
                continue;
            }
        } else if at_base + auto_used + stream_bytes > auto_cap
            || cur_end > exp_cap
            || cur_end > u64::from(u32::MAX)
        {
            continue;
        } else {
            auto_used += stream_bytes;
        }
        let col_idx = usize::from(s.col);
        for (g, &is_empty) in empty[col_idx].iter().enumerate().take(ng) {
            if is_empty {
                s.flags[g] = SKIP_GRAN_EMPTY;
            }
        }
        let meta_off = (at_base + (body.len() as u64)) as u32;
        let data_off = (at_base + (body.len() as u64) + meta) as u32;
        descs.push(SkipColDesc {
            col: s.col,
            kind: s.kind as u8,
            flags: if s.is_explicit { SKIP_DESC_EXPLICIT } else { 0 },
            param: s.param,
            pad: 0,
            meta_off,
            data_off,
        });
        let mut off = 0u32;
        for g in 0..=ng {
            put_u32_le(&mut body, off);
            if g < ng && s.flags[g] == SKIP_GRAN_PRESENT {
                off = off.wrapping_add(s.plen[g]);
            }
        }
        body.extend_from_slice(&s.flags);
        pad8(&mut body);
        body.extend_from_slice(&s.data);
    }

    if descs.is_empty() {
        return None;
    }
    let kept = descs.len();
    let shift = ((nslots - kept) * SkipColDesc::SIZE) as u32;
    for d in &mut descs {
        d.meta_off -= shift;
        d.data_off -= shift;
    }
    let hdr = SkipIndexHeader {
        magic: SKIP_MAGIC,
        version: SKIP_VERSION,
        flags: 0,
        nentries: kept as u32,
        ngranules: ng as u32,
        reserved: [0; 4],
    };
    let mut out = Vec::with_capacity(SkipIndexHeader::SIZE + kept * SkipColDesc::SIZE + body.len());
    out.extend_from_slice(&hdr.to_bytes());
    for d in descs {
        out.extend_from_slice(&d.to_bytes());
    }
    out.extend_from_slice(&body);
    Some(out)
}

/// Joins multiple `SKP2` skip-index sections in granule order (`sift_skip_join`).
pub fn join_skip_indexes(
    parts: &[Option<&[u8]>],
    ngranules_per_part: &[u32],
    ncols: usize,
) -> Result<Option<Vec<u8>>, SiftError> {
    if parts.len() != ngranules_per_part.len() {
        return Err(corrupt("skip join part count mismatch"));
    }
    let total_ng: usize = ngranules_per_part.iter().map(|&n| n as usize).sum();
    if total_ng == 0 {
        return Ok(None);
    }
    let mut readers: Vec<Option<SkipIndexReader<'_>>> = Vec::with_capacity(parts.len());
    let mut keys: Vec<(u16, u8, u16, u8)> = Vec::new();
    for (&sec, &ng) in parts.iter().zip(ngranules_per_part.iter()) {
        if let Some(bytes) = sec {
            let r = SkipIndexReader::open(bytes, ncols, ng)?;
            for d in &r.descs {
                if !keys.iter().any(|&(c, k, _, _)| c == d.col && k == d.kind) {
                    keys.push((d.col, d.kind, d.param, d.flags));
                }
            }
            readers.push(Some(r));
        } else {
            readers.push(None);
        }
    }
    if keys.is_empty() {
        return Ok(None);
    }
    keys.sort_unstable_by_key(|&(c, k, _, _)| (c, k));

    let meta = rup8((total_ng + 1) * 4 + total_ng);
    let at_base = SkipIndexHeader::SIZE + keys.len() * SkipColDesc::SIZE;
    let mut descs = Vec::with_capacity(keys.len());
    let mut body = Vec::new();

    for &(col, kind, param, flags) in &keys {
        let mut all_flags = Vec::with_capacity(total_ng);
        let mut all_lens = Vec::with_capacity(total_ng);
        let mut pay_data = Vec::new();
        for (p_idx, r_opt) in readers.iter().enumerate() {
            let ng = ngranules_per_part[p_idx] as usize;
            let entry = r_opt.as_ref().and_then(|r| {
                r.descs
                    .iter()
                    .enumerate()
                    .find(|(_, d)| {
                        d.col == col && d.kind == kind && skip_param_joins(kind, d.param, param)
                    })
                    .map(|(i, _)| (r, i))
            });
            if let Some((r, ei)) = entry {
                for g in 0..ng {
                    let fl = r.granule_flag(ei, g)?;
                    all_flags.push(fl);
                    if fl == SKIP_GRAN_PRESENT {
                        let p = r.granule_payload(ei, g)?;
                        all_lens.push(p.len() as u32);
                        pay_data.extend_from_slice(p);
                    } else {
                        all_lens.push(0);
                    }
                }
            } else {
                for _ in 0..ng {
                    all_flags.push(SKIP_GRAN_NONE);
                    all_lens.push(0);
                }
            }
        }
        let meta_off = (at_base + body.len()) as u32;
        let data_off = (at_base + body.len() + meta) as u32;
        descs.push(SkipColDesc {
            col,
            kind,
            flags,
            param,
            pad: 0,
            meta_off,
            data_off,
        });
        let mut off = 0u32;
        for g in 0..=total_ng {
            put_u32_le(&mut body, off);
            if g < total_ng && all_flags[g] == SKIP_GRAN_PRESENT {
                off = off.wrapping_add(all_lens[g]);
            }
        }
        body.extend_from_slice(&all_flags);
        pad8(&mut body);
        body.extend_from_slice(&pay_data);
    }

    let hdr = SkipIndexHeader {
        magic: SKIP_MAGIC,
        version: SKIP_VERSION,
        flags: 0,
        nentries: descs.len() as u32,
        ngranules: total_ng as u32,
        reserved: [0; 4],
    };
    let mut out = Vec::with_capacity(at_base + body.len());
    out.extend_from_slice(&hdr.to_bytes());
    for d in descs {
        out.extend_from_slice(&d.to_bytes());
    }
    out.extend_from_slice(&body);
    Ok(Some(out))
}
