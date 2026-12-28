//! Safe Rust whole-section splicer for `SEC_SKIP_INDEX` (`hybrid_splice.c`),
//! `SEC_COMPACT_LINEAGE` builder (`lineage.c`), and generic `SiftTransformDraft`
//! capture (`transform_draft.c`).

use sift_f2_wire::transform_log::{
    SIFT_XFORM_F_ABORTED_REMOVED, SIFT_XFORM_F_COMPLETE_DST, SIFT_XFORM_F_COMPLETE_SRC,
    SIFT_XFORM_F_DELTA_FOLDED, SIFT_XFORM_F_DV_EXCISED, SIFT_XFORM_F_EXACT_RUNS,
    SIFT_XFORM_F_WHOLE_UNION, SIFT_XFORM_PART_DICT_IDENTITY, SIFT_XFORM_PART_DV_SETTLED,
    SIFT_XFORM_PART_HAS_DV, SiftTransformPart, SiftTransformRun,
};

use crate::digest::{
    SIFT_CLNG_DELTA_FOLDED, SIFT_CLNG_DICT_IDENTITY, SIFT_CLNG_DICT_REMAPPED,
    SIFT_CLNG_DICT_UNMAPPED, SIFT_CLNG_DV_EXCISED, SIFT_CLNG_GRAN_DV_EXCISED, SIFT_CLNG_GRAN_EXACT,
    SIFT_CLNG_GRAN_FOLDED, SIFT_CLNG_GRANULE_CONCAT, SIFT_CLNG_GRANULE_MAP,
    SIFT_CLNG_SRC_DICT_IDENTITY, SIFT_CLNG_SRC_FOLDED, SIFT_CLNG_WHOLE_PARTS,
    SIFT_COMPACT_LINEAGE_DICT_CAP, SIFT_COMPACT_LINEAGE_MAGIC, SIFT_COMPACT_LINEAGE_VERSION,
};
use crate::lineage_codec::{build_concat_runs, remap_skip_dict_bitset};

pub const SIFT_SKIP_MAGIC: u32 = 0x534B_5032;
pub const SIFT_SKIP_VERSION: u16 = 1;
pub const SIFT_SKIP_DICT_BITSET: u8 = 1;
pub(crate) const SIFT_SKIP_BLOOM_SB: u8 = 4;
pub(crate) const SIFT_SKIP_TRIGRAM_SB: u8 = 5;
pub(crate) const SIFT_SKIP_DECL_BLOOM: u8 = 1;
pub(crate) const SIFT_SKIP_DECL_TRIGRAM: u8 = 2;
pub(crate) const SIFT_SKIP_DESC_EXPLICIT: u8 = 1;
pub(crate) const SIFT_SKIP_DICT_MAX: u32 = 512;
pub const SIFT_SKIP_GRAN_PRESENT: u8 = 0;
pub(crate) const SIFT_SKIP_GRAN_NONE: u8 = 2;

const SKIP_HDR_BYTES: usize = 32;
const SKIP_DESC_BYTES: usize = 16;

use sift_abi::bytes::{u16_at as u16_le, u32_at as u32_le};

use sift_abi::bytes::range_within;

#[derive(Copy, Clone, Debug)]
struct SkipDesc {
    col: u16,
    kind: u8,
    flags: u8,
    param: u16,
    meta_off: u32,
    data_off: u32,
}

fn parse_skip_hdr_descs(blob: &[u8], expect_ng: u32) -> Option<Vec<SkipDesc>> {
    if blob.len() < SKIP_HDR_BYTES {
        return None;
    }
    let magic = u32_le(blob, 0);
    let version = u16_le(blob, 4);
    let nentries = u32_le(blob, 8);
    let ngranules = u32_le(blob, 12);
    if magic != SIFT_SKIP_MAGIC || version != SIFT_SKIP_VERSION || ngranules != expect_ng {
        return None;
    }
    let dbytes = u64::from(nentries) * (SKIP_DESC_BYTES as u64);
    if !range_within(SKIP_HDR_BYTES as u64, dbytes, blob.len() as u64) {
        return None;
    }
    let mut out = Vec::with_capacity(nentries as usize);
    for e in 0..(nentries as usize) {
        let base = SKIP_HDR_BYTES + e * SKIP_DESC_BYTES;
        out.push(SkipDesc {
            col: u16_le(blob, base),
            kind: blob[base + 2],
            flags: blob[base + 3],
            param: u16_le(blob, base + 4),
            meta_off: u32_le(blob, base + 8),
            data_off: u32_le(blob, base + 12),
        });
    }
    Some(out)
}

#[inline]
fn skip_param_joins(kind: u8, a: u16, b: u16) -> bool {
    a == b || kind == SIFT_SKIP_BLOOM_SB || kind == SIFT_SKIP_TRIGRAM_SB
}

/// Borrowed input part view for `splice_skip_index_section`.
#[derive(Copy, Clone, Debug)]
pub struct SkipInPart<'a> {
    pub skip_blob: &'a [u8],
    pub ngranules: u32,
}

/// Borrowed output granule view for `splice_skip_index_section`.
#[derive(Copy, Clone, Debug)]
pub struct SkipOutGran<'a> {
    pub is_pass: bool,
    pub src_part: u16,
    pub src_g: u32,
    pub rew_skip_sec: &'a [u8],
}

/// Corrupt input error returned by [`splice_skip_index_section`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SkipSpliceCorrupt {
    pub part_idx: usize,
    pub kind: u8, // 1 = entry OOB, 2 = payload OOB, 3 = dict code OOB
}

#[derive(Debug)]
pub struct SpliceSkipIndexSectionArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub in_parts: &'a0 [SkipInPart<'a1>],
    pub dominant: usize,
    pub grans: &'a2 [SkipOutGran<'a3>],
    pub ncols: usize,
    pub dict_lens: &'a4 [Option<u32>],
    pub code_maps: &'a5 [&'a6 [u32]],
    pub skip_decl: Option<&'a7 [u8]>,
    pub off_max: u64,
    pub auto_cap: u64,
    pub exp_cap: u64,
}
/// Splices `SEC_SKIP_INDEX` across pass-through and rewritten granules under budget caps
/// (`sift_hybrid_splice_skip_index` in `hybrid_splice.c`).
pub fn splice_skip_index_section(
    SpliceSkipIndexSectionArgs {
        in_parts,
        dominant,
        grans,
        ncols,
        dict_lens,
        code_maps,
        skip_decl,
        off_max,
        auto_cap,
        exp_cap,
    }: SpliceSkipIndexSectionArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<Option<Vec<u8>>, SkipSpliceCorrupt> {
    let Some(din) = in_parts.get(dominant) else {
        return Ok(None);
    };
    let Some(dd) = parse_skip_hdr_descs(din.skip_blob, din.ngranules) else {
        return Ok(None);
    };
    if dd.is_empty() {
        return Ok(None);
    }
    let ng = grans.len();
    let nkeys = dd.len();
    let at = (SKIP_HDR_BYTES + nkeys * SKIP_DESC_BYTES) as u64;
    let meta = (((ng + 1) * 4 + ng + 7) & !7) as u64;

    let part_descs: Vec<Option<Vec<SkipDesc>>> = in_parts
        .iter()
        .map(|p| parse_skip_hdr_descs(p.skip_blob, p.ngranules))
        .collect();

    let mut auto_used = 0u64;
    let mut odesc: Vec<SkipDesc> = Vec::with_capacity(nkeys);
    let mut body: Vec<u8> = Vec::new();

    for ddk in &dd {
        let param = if ddk.kind == SIFT_SKIP_DICT_BITSET {
            let Some(dn) = dict_lens.get(usize::from(ddk.col)).copied().flatten() else {
                continue;
            };
            if dn > SIFT_SKIP_DICT_MAX {
                continue;
            }
            dn.div_ceil(64) as u16
        } else {
            ddk.param
        };
        let mut dflags = ddk.flags;
        if let Some(decls) = skip_decl
            && usize::from(ddk.col) < decls.len()
        {
            let decl = decls[usize::from(ddk.col)];
            if (ddk.kind == SIFT_SKIP_BLOOM_SB && (decl & SIFT_SKIP_DECL_BLOOM) != 0)
                || (ddk.kind == SIFT_SKIP_TRIGRAM_SB && (decl & SIFT_SKIP_DECL_TRIGRAM) != 0)
            {
                dflags |= SIFT_SKIP_DESC_EXPLICIT;
            }
        }
        let is_exp = (dflags & SIFT_SKIP_DESC_EXPLICIT) != 0;
        let body_len = body.len() as u64;
        let limit = if is_exp {
            if at + body_len + meta > exp_cap {
                continue;
            }
            exp_cap - (at + body_len + meta)
        } else {
            let ceiling = off_max.min(exp_cap);
            if at + auto_used + meta > auto_cap || at + body_len + meta > ceiling {
                continue;
            }
            (auto_cap - (at + auto_used + meta)).min(ceiling - (at + body_len + meta))
        };

        let mut data: Vec<u8> = Vec::new();
        let mut off = vec![0u32; ng + 1];
        let mut flags = vec![SIFT_SKIP_GRAN_NONE; ng];
        let mut fit = true;

        for (g, og) in grans.iter().enumerate() {
            if !fit {
                break;
            }
            if og.is_pass {
                let sp = usize::from(og.src_part);
                let Some(Some(pds)) = part_descs.get(sp) else {
                    off[g + 1] = data.len() as u32;
                    continue;
                };
                if let Some(pd) = pds.iter().find(|pd| {
                    pd.col == ddk.col
                        && pd.kind == ddk.kind
                        && (ddk.kind == SIFT_SKIP_DICT_BITSET
                            || skip_param_joins(ddk.kind, pd.param, ddk.param))
                }) {
                    dflags |= pd.flags;
                    let pin = &in_parts[sp];
                    let png = pin.ngranules as usize;
                    let mneed = (png as u64 + 1) * 4 + (png as u64);
                    if !range_within(u64::from(pd.meta_off), mneed, pin.skip_blob.len() as u64) {
                        return Err(SkipSpliceCorrupt {
                            part_idx: sp,
                            kind: 1,
                        });
                    }
                    let mbase = pd.meta_off as usize;
                    let gflag = pin.skip_blob[mbase + (png + 1) * 4 + (og.src_g as usize)];
                    if gflag == SIFT_SKIP_GRAN_PRESENT {
                        let o0 = u32_le(pin.skip_blob, mbase + (og.src_g as usize) * 4);
                        let o1 = u32_le(pin.skip_blob, mbase + (og.src_g as usize + 1) * 4);
                        if o1 < o0
                            || !range_within(
                                u64::from(pd.data_off) + u64::from(o0),
                                u64::from(o1 - o0),
                                pin.skip_blob.len() as u64,
                            )
                        {
                            return Err(SkipSpliceCorrupt {
                                part_idx: sp,
                                kind: 2,
                            });
                        }
                        let pay_s = (pd.data_off as usize) + (o0 as usize);
                        let pay_e = pay_s + ((o1 - o0) as usize);
                        let pay = &pin.skip_blob[pay_s..pay_e];
                        if pd.kind == SIFT_SKIP_DICT_BITSET {
                            let cmap = code_maps
                                .get(sp * ncols + usize::from(pd.col))
                                .copied()
                                .unwrap_or(&[]);
                            let Some(remapped) =
                                remap_skip_dict_bitset(pay, cmap, usize::from(param))
                            else {
                                return Err(SkipSpliceCorrupt {
                                    part_idx: sp,
                                    kind: 3,
                                });
                            };
                            data.extend_from_slice(&remapped);
                        } else {
                            data.extend_from_slice(pay);
                        }
                        flags[g] = SIFT_SKIP_GRAN_PRESENT;
                        fit = (data.len() as u64) <= limit;
                    } else {
                        flags[g] = gflag;
                    }
                }
            } else if !og.rew_skip_sec.is_empty()
                && let Some(rdescs) = parse_skip_hdr_descs(og.rew_skip_sec, 1)
                && let Some(rd) = rdescs.iter().find(|rd| {
                    rd.col == ddk.col
                        && rd.kind == ddk.kind
                        && (ddk.kind == SIFT_SKIP_DICT_BITSET
                            || skip_param_joins(ddk.kind, rd.param, ddk.param))
                })
                && range_within(u64::from(rd.meta_off), 9, og.rew_skip_sec.len() as u64)
            {
                let mb = rd.meta_off as usize;
                let rf = og.rew_skip_sec[mb + 8];
                let o0 = u32_le(og.rew_skip_sec, mb);
                let o1 = u32_le(og.rew_skip_sec, mb + 4);
                if rf == SIFT_SKIP_GRAN_PRESENT && o1 >= o0 {
                    let glen = o1 - o0;
                    if (ddk.kind != SIFT_SKIP_DICT_BITSET || glen == u32::from(param) * 8)
                        && range_within(
                            u64::from(rd.data_off) + u64::from(o0),
                            u64::from(glen),
                            og.rew_skip_sec.len() as u64,
                        )
                    {
                        let ps = (rd.data_off as usize) + (o0 as usize);
                        dflags |= rd.flags;
                        data.extend_from_slice(&og.rew_skip_sec[ps..ps + (glen as usize)]);
                        flags[g] = SIFT_SKIP_GRAN_PRESENT;
                        fit = (data.len() as u64) <= limit;
                    }
                }
            }
            off[g + 1] = data.len() as u32;
        }

        let dlen = data.len() as u64;
        let exceeds = if is_exp {
            at + body_len + meta + dlen > exp_cap
        } else {
            at + auto_used + meta + dlen > auto_cap
                || at + body_len + meta + dlen > off_max.min(exp_cap)
        };
        if !fit || exceeds {
            continue;
        }
        if !is_exp {
            auto_used += meta + dlen;
        }
        odesc.push(SkipDesc {
            col: ddk.col,
            kind: ddk.kind,
            flags: dflags,
            param,
            meta_off: (at + body_len) as u32,
            data_off: (at + body_len + meta) as u32,
        });
        for &o in &off {
            body.extend_from_slice(&o.to_le_bytes());
        }
        body.extend_from_slice(&flags);
        let pad = (8 - (body.len() & 7)) & 7;
        body.resize(body.len() + pad, 0);
        body.extend_from_slice(&data);
    }

    if odesc.is_empty() {
        return Ok(None);
    }
    let kept = odesc.len();
    let shift = ((nkeys - kept) * SKIP_DESC_BYTES) as u32;
    let mut out = Vec::with_capacity(SKIP_HDR_BYTES + kept * SKIP_DESC_BYTES + body.len());
    out.extend_from_slice(&SIFT_SKIP_MAGIC.to_le_bytes());
    out.extend_from_slice(&SIFT_SKIP_VERSION.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(kept as u32).to_le_bytes());
    out.extend_from_slice(&(ng as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    for d in &odesc {
        out.extend_from_slice(&d.col.to_le_bytes());
        out.push(d.kind);
        out.push(d.flags);
        out.extend_from_slice(&d.param.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(d.meta_off - shift).to_le_bytes());
        out.extend_from_slice(&(d.data_off - shift).to_le_bytes());
    }
    out.extend_from_slice(&body);
    Ok(Some(out))
}

// ---------------------------------------------------------------------------
// Whole `SEC_COMPACT_LINEAGE` section builder (`src/col/f2/compact/lineage.c`)
// ---------------------------------------------------------------------------

/// Input descriptor for one compaction source in `build_lineage_section_wire`.
#[derive(Copy, Clone, Debug)]
pub struct LineageSrcInput {
    pub part_gen: u64,
    pub dv_gen: u64,
    pub nrows: u64,
    pub ndead: u64,
    pub ngranules: u32,
    pub has_dv: bool,
    pub dv_settled: bool,
    pub folded: bool,
}

/// Input descriptor for one non-identity column dictionary remap.
#[derive(Copy, Clone, Debug)]
pub struct LineageDictInput<'a> {
    pub src_idx: u16,
    pub leaf: u16,
    pub codes: Option<&'a [u32]>,
}

/// Input descriptor for one mapped output granule in `build_lineage_section_wire`.
#[derive(Copy, Clone, Debug)]
pub struct LineageGranInput {
    pub src_part: u32,
    pub src_g: u32,
    pub is_pass: bool,
}

#[derive(Debug)]
pub struct BuildLineageSectionWireArgs<'a0, 'a1, 'a2, 'a3> {
    pub srcs: &'a0 [LineageSrcInput],
    pub dicts: &'a1 [LineageDictInput<'a2>],
    pub grans: Option<&'a3 [LineageGranInput]>,
    pub whole_ok: bool,
    pub concat: bool,
    pub out_nrows: u64,
    pub folded_att_bloom: u64,
    pub folded_delta_gen: u64,
}
/// Builds a complete `SEC_COMPACT_LINEAGE` wire section (`build_lineage_core` in `lineage.c`).
pub fn build_lineage_section_wire(
    BuildLineageSectionWireArgs {
        srcs,
        dicts,
        grans,
        mut whole_ok,
        concat,
        out_nrows,
        folded_att_bloom,
        folded_delta_gen,
    }: BuildLineageSectionWireArgs<'_, '_, '_, '_>,
) -> Vec<u8> {
    let n = srcs.len();
    let mut expected_live = 0u64;
    let mut any_dv = false;
    let mut any_fold = false;
    let mut src_has_remap = vec![false; n];
    for d in dicts {
        if usize::from(d.src_idx) < n {
            src_has_remap[usize::from(d.src_idx)] = true;
        }
    }
    let all_dict_id = dicts.is_empty();

    let mut src_wire: Vec<u8> = Vec::with_capacity(n * 40);
    let mut src_ndead = vec![0u32; n];
    let mut src_flags = vec![0u32; n];
    for (i, s) in srcs.iter().enumerate() {
        let settled = s.has_dv && s.dv_settled;
        if s.has_dv && !settled {
            whole_ok = false;
        }
        let nd = if settled {
            s.ndead.min(s.nrows) as u32
        } else {
            0
        };
        let live = s.nrows.saturating_sub(u64::from(nd));
        expected_live = expected_live.saturating_add(live);
        any_dv |= nd > 0;
        let mut fl = 0u32;
        if s.folded {
            fl |= SIFT_CLNG_SRC_FOLDED;
            any_fold = true;
        }
        if !src_has_remap[i] {
            fl |= SIFT_CLNG_SRC_DICT_IDENTITY;
        }
        src_ndead[i] = nd;
        src_flags[i] = fl;
        src_wire.extend_from_slice(&s.part_gen.to_le_bytes());
        src_wire.extend_from_slice(&(if settled { s.dv_gen } else { 0 }).to_le_bytes());
        src_wire.extend_from_slice(&live.to_le_bytes());
        src_wire.extend_from_slice(&nd.to_le_bytes());
        src_wire.extend_from_slice(&s.ngranules.to_le_bytes());
        src_wire.extend_from_slice(&fl.to_le_bytes());
        src_wire.extend_from_slice(&0u32.to_le_bytes());
    }

    let mut dict_wire: Vec<u8> = Vec::with_capacity(dicts.len() * 16);
    let mut codes_out: Vec<u32> = Vec::new();
    for d in dicts {
        let (ncodes, off, dflags) = match d.codes {
            Some(cm)
                if !cm.is_empty()
                    && ((codes_out.len() + cm.len()) as u64) * 4
                        <= SIFT_COMPACT_LINEAGE_DICT_CAP =>
            {
                let o = codes_out.len() as u32;
                codes_out.extend_from_slice(cm);
                (cm.len() as u32, o, 0u32)
            }
            _ => (0, 0, SIFT_CLNG_DICT_UNMAPPED),
        };
        dict_wire.extend_from_slice(&d.src_idx.to_le_bytes());
        dict_wire.extend_from_slice(&d.leaf.to_le_bytes());
        dict_wire.extend_from_slice(&ncodes.to_le_bytes());
        dict_wire.extend_from_slice(&off.to_le_bytes());
        dict_wire.extend_from_slice(&dflags.to_le_bytes());
    }

    let mut hdr_flags = 0u32;
    if whole_ok && out_nrows == expected_live {
        hdr_flags |= SIFT_CLNG_WHOLE_PARTS;
    }
    if concat && (hdr_flags & SIFT_CLNG_WHOLE_PARTS) != 0 {
        hdr_flags |= SIFT_CLNG_GRANULE_CONCAT;
    }
    hdr_flags |= if all_dict_id {
        SIFT_CLNG_DICT_IDENTITY
    } else {
        SIFT_CLNG_DICT_REMAPPED
    };
    if any_dv {
        hdr_flags |= SIFT_CLNG_DV_EXCISED;
    }
    if any_fold {
        hdr_flags |= SIFT_CLNG_DELTA_FOLDED;
    }

    let mut gran_wire: Vec<u8> = Vec::new();
    let mut ng_out = 0u32;
    if let Some(gs) = grans
        && (hdr_flags & SIFT_CLNG_GRANULE_CONCAT) == 0
    {
        gran_wire.reserve(gs.len() * 16);
        for g in gs {
            let mut gf = SIFT_CLNG_GRAN_EXACT;
            if !g.is_pass && (g.src_part as usize) < n {
                if src_ndead[g.src_part as usize] > 0 {
                    gf |= SIFT_CLNG_GRAN_DV_EXCISED;
                }
                if (src_flags[g.src_part as usize] & SIFT_CLNG_SRC_FOLDED) != 0 {
                    gf |= SIFT_CLNG_GRAN_FOLDED;
                }
            }
            gran_wire.extend_from_slice(&g.src_part.to_le_bytes());
            gran_wire.extend_from_slice(&g.src_g.to_le_bytes());
            gran_wire.extend_from_slice(&gf.to_le_bytes());
            gran_wire.extend_from_slice(&0u32.to_le_bytes());
        }
        hdr_flags |= SIFT_CLNG_GRANULE_MAP;
        ng_out = gs.len() as u32;
    }

    let total = 56 + src_wire.len() + gran_wire.len() + dict_wire.len() + codes_out.len() * 4;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&SIFT_COMPACT_LINEAGE_MAGIC.to_le_bytes());
    out.extend_from_slice(&SIFT_COMPACT_LINEAGE_VERSION.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&hdr_flags.to_le_bytes());
    out.extend_from_slice(&(n as u32).to_le_bytes());
    out.extend_from_slice(&ng_out.to_le_bytes());
    out.extend_from_slice(&(dicts.len() as u32).to_le_bytes());
    out.extend_from_slice(&(codes_out.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(if any_fold { folded_att_bloom } else { 0 }).to_le_bytes());
    out.extend_from_slice(&(if any_fold { folded_delta_gen } else { 0 }).to_le_bytes());
    out.extend_from_slice(&out_nrows.to_le_bytes());
    out.extend_from_slice(&src_wire);
    out.extend_from_slice(&gran_wire);
    out.extend_from_slice(&dict_wire);
    for &c in &codes_out {
        out.extend_from_slice(&c.to_le_bytes());
    }
    out
}

// ---------------------------------------------------------------------------
// Generic `SiftTransformDraft` capture (`transform_draft.c`)
// ---------------------------------------------------------------------------

/// Input part summary for `capture_generic_draft_parts`.
#[derive(Copy, Clone, Debug)]
pub struct GenericDraftPartIn {
    pub part_gen: u64,
    pub nrows: u64,
    pub ndead: u64,
    pub dv_gen: u64,
    pub ngranules: u32,
    pub dv_settled: bool,
    pub key_lo: [u8; 40],
}

/// Output of `capture_generic_draft_parts`.
#[derive(Clone, Debug)]
pub struct GenericDraftOut {
    pub flags: u16,
    pub srcs: Vec<SiftTransformPart>,
    pub outs: Vec<SiftTransformPart>,
    pub runs: Vec<SiftTransformRun>,
}

/// Builds `srcs`, `outs`, `flags`, and optional concat `runs` (`sift_transform_draft_capture_generic`).
pub fn capture_generic_draft_parts(
    inputs: &[GenericDraftPartIn],
    outputs: &[GenericDraftPartIn],
    pure_granule_order: bool,
    dead_dropped: u64,
    aborted_dropped: u64,
    folded_deltas: bool,
) -> GenericDraftOut {
    let mut order: Vec<usize> = (0..inputs.len()).collect();
    if pure_granule_order && order.len() > 1 {
        sift_host::sort::sort_by(&mut order[..], &mut |&a, &b| {
            inputs[a].key_lo.cmp(&inputs[b].key_lo)
        });
    }
    let mut sum_rows = 0u64;
    let mut srcs = Vec::with_capacity(inputs.len());
    for &idx in &order {
        let p = &inputs[idx];
        srcs.push(SiftTransformPart {
            generation: p.part_gen,
            rows: p.nrows,
            ndead: p.ndead,
            dv_gen: if p.dv_settled { p.dv_gen } else { 0 },
            delta_digest: 0,
            ngranules: p.ngranules,
            flags: SIFT_XFORM_PART_DICT_IDENTITY
                | if p.dv_settled {
                    SIFT_XFORM_PART_DV_SETTLED | SIFT_XFORM_PART_HAS_DV
                } else {
                    0
                },
        });
        sum_rows = sum_rows.saturating_add(p.nrows.saturating_sub(p.nrows.min(p.ndead)));
    }
    let mut out_rows = 0u64;
    let mut outs = Vec::with_capacity(outputs.len());
    for p in outputs {
        outs.push(SiftTransformPart {
            generation: p.part_gen,
            rows: p.nrows,
            ndead: p.ndead,
            dv_gen: 0,
            delta_digest: 0,
            ngranules: p.ngranules,
            flags: 0,
        });
        out_rows = out_rows.saturating_add(p.nrows);
    }
    let mut flags = SIFT_XFORM_F_COMPLETE_SRC | SIFT_XFORM_F_COMPLETE_DST;
    if aborted_dropped == 0 && out_rows == sum_rows {
        flags |= SIFT_XFORM_F_WHOLE_UNION;
    }
    if dead_dropped > 0 {
        flags |= SIFT_XFORM_F_DV_EXCISED;
    }
    if aborted_dropped > 0 {
        flags |= SIFT_XFORM_F_ABORTED_REMOVED;
    }
    if folded_deltas {
        flags |= SIFT_XFORM_F_DELTA_FOLDED;
    }
    let mut runs = Vec::new();
    if pure_granule_order
        && outs.len() == 1
        && outs[0].ngranules > 0
        && let Some(r) = build_concat_runs(&srcs, outs[0].ngranules)
    {
        runs = r;
        flags |= SIFT_XFORM_F_EXACT_RUNS;
    }
    GenericDraftOut {
        flags,
        srcs,
        outs,
        runs,
    }
}
