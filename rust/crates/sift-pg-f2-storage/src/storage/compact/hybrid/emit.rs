use crate::f2::storage::abi::base::{
    CCrcSecInput, CGranuleDesc, CPartBuf, SEC_COMPACT_SOURCE_GENS, SEC_GRANULE_SOURCE_GENS, SEC_GRANULES,
    sift_f2d_part_buf_append_try,
};
use crate::f2::storage::abi::structs::{CSiftHybridOutGran, CSiftPartDesc};
use crate::f2::storage::compact::hybrid::dict::HybridDicts;
use crate::f2::storage::compact::runner::pg_try::CSiftCompactDead;
use crate::f2::storage::compact::xform::ops::pg_dup_slice;
use crate::f2::storage::meta::aux_budget::{
    sift_aux_begin, sift_aux_charge, sift_aux_col_stats, sift_aux_marks, sift_aux_skip_budget,
};
use crate::f2::storage::meta::key_marks::{HeldKeyMarks, sift_key_marks_aux_bytes, sift_key_marks_sound};
use crate::f2::storage::meta::mstats::{
    SiftMStatsC, SiftMStatsNdv, sift_mstats_col_ndv, sift_mstats_ndv_estimate, sift_mstats_ndv_merge, sift_mstats_open,
};
use crate::f2::storage::meta::mstats_build::sift_mstats_merge;
use crate::f2::storage::meta::stats::{SiftColStatsC, sift_col_stats_get, sift_col_stats_open};
use crate::guard::opt_slice;
use crate::storage::common::corrupt_err;
use crate::storage::granule::part::sift_part_add_section;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_f2_compact::hybrid_codecs::{
    HybColStatsBuilder, PassPartColStat, hyb_granule_codec_bad, splice_key_marks_bytes,
};
use sift_f2_compact::hybrid_emit::{
    EmitInPartMeta, EmitOutGranMeta, ExcRaw, RangeZoneRaw, RowVerRaw, TStrideRaw, ZoneRaw, assemble_emit_granule_meta,
};
use sift_f2_compact::skip_splice::{SkipInPart, SkipOutGran, splice_skip_index_section};
use sift_f2_wire::tags::SiftSectionTag;
/// A part that a compaction reads.
#[derive(Debug)]
pub struct HybridInput<'a> {
    pub d: CSiftPartDesc,
    pub part: crate::storage::abi::PartViewRef<'a>,
    pub dir: &'a [CGranuleDesc],
    pub dead: CSiftCompactDead,
    pub marks: HeldKeyMarks,
    pub zones: &'a [ZoneRaw],
    pub tix: &'a [[u64; 3]],
    pub tid_end: &'a [u32],
    pub pp: Option<&'a crate::storage::preagg::v2_wire::CPreaggPart>,
    pub derived: Option<&'a crate::host::SiftDerivedListPart>,
    pub derived_pa: &'a [u8],
    pub pa_blob: &'a [u8],
    pub cs_blob: &'a [u8],
    pub ms_blob: &'a [u8],
    pub skip_blob: &'a [u8],
    pub rz: &'a [RangeZoneRaw],
    pub excs: &'a [ExcRaw],
    pub tstride_sec: Option<&'a [u8]>,
    pub force_rewrite: bool,
}

pub(crate) unsafe fn sift_rs_hyb_emit_assemble_meta<'a>(
    in_parts: &[HybridInput<'_>],
    grans: &[CSiftHybridOutGran],
    ncols: c_int,
    has_tstride: bool,

    excs_buf: &mut CPartBuf,
    rz_buf: &mut CPartBuf,

    tstrides_buf: &mut CPartBuf,
    vers_buf: &mut CPartBuf,
) -> Result<(&'a [crate::storage::abi::granule::CZone], &'a mut [u32]), sift_host::SiftError> {
    unsafe {
        let (nc, ngr) = (ncols.max(0) as usize, grans.len());
        let cgrs = grans;
        let ins_meta: Vec<_> = in_parts
            .iter()
            .map(|input| EmitInPartMeta {
                ngranules: input.part.ngranules(),
                zones: input.zones,
                excs: input.excs,
                rzs: input.rz,
                tstride_sec: input.tstride_sec,
            })
            .collect();
        let mut outs_meta = Vec::with_capacity(ngr);
        for og in cgrs {
            let zones = if og.is_pass || og.zones.is_null() {
                &[][..]
            } else {
                {
                    let ptr: *const ZoneRaw = og.zones.cast();
                    opt_slice(ptr, nc)
                }
            };
            let (excs, rzs) = (
                {
                    let ptr: *const ExcRaw = og.excs.cast();
                    opt_slice(ptr, og.nexcs.max(0) as usize)
                },
                {
                    let ptr: *const RangeZoneRaw = og.rz.cast();
                    opt_slice(ptr, og.nrz.max(0) as usize)
                },
            );
            let tstrides = {
                let ptr: *const TStrideRaw = og.tstrides.cast();
                opt_slice(ptr, og.ntstrides as usize)
            };
            let vers = if og.vers.is_null() {
                &[][..]
            } else {
                {
                    let ptr: *const RowVerRaw = og.vers.cast();
                    opt_slice(ptr, usize::from(og.gd.nrows))
                }
            };
            outs_meta.push(EmitOutGranMeta {
                is_pass: og.is_pass,
                src_part: og.src_part,
                src_g: og.src_g,
                gd_flags: u32::from(og.gd.flags),
                gd_nrows: og.gd.nrows,
                zones,
                excs,
                rzs,
                tstrides,
                vers,
            });
        }
        let asm = assemble_emit_granule_meta(&ins_meta, &outs_meta, nc, has_tstride);
        let append_buf = |buf: &mut CPartBuf, ptr: *const u8, len: usize| -> Result<(), sift_host::SiftError> {
            if len == 0 {
                return Ok(());
            }
            sift_f2d_part_buf_append_try(buf, ptr, len as u64)?;
            Ok(())
        };
        append_buf(excs_buf, asm.excs.as_ptr().cast(), asm.excs.len() * 16)?;
        append_buf(rz_buf, asm.rzs.as_ptr().cast(), asm.rzs.len() * 48)?;
        append_buf(tstrides_buf, asm.tstrides.as_ptr().cast(), asm.tstrides.len() * 16)?;
        append_buf(vers_buf, asm.vers.as_ptr().cast(), asm.vers.len() * 8)?;
        let zones = crate::storage::abi::base::sift_f2d_alloc_huge(None, asm.zones.len().max(1) * 24, false)?;
        sift_pg_base::guard::copy_opt(asm.zones.as_ptr(), zones.cast(), asm.zones.len());
        let off = sift_pg_base::pg::mem::alloc_slice_current(&asm.tstride_off)?;
        Ok((opt_slice(zones.cast(), asm.zones.len()), sift_pg_base::guard::opt_slice_mut(off, asm.tstride_off.len())))
    }
}
pub(crate) fn check_granule_codec_bad_inner(
    rel: &HostRel,
    part: crate::storage::abi::PartViewRef<'_>,
    gd: &CGranuleDesc,
    cdiff: &[u8],
    nc: usize,
) -> Result<bool, sift_host::SiftError> {
    let Some(gs) = part.section(SEC_GRANULES) else { return Ok(true) };
    let hdrlen = 16 + (nc + 1) * 16;
    if hdrlen > gd.data_len as usize {
        return Ok(true);
    }
    let mut hbuf = vec![0u8; hdrlen];
    part.read_bytes(rel, gs.entry().off.wrapping_add(gd.data_off), &mut hbuf)?;
    let mut encs = Vec::with_capacity(nc);
    let mut nn = Vec::with_capacity(nc);
    for c in 0..nc {
        let off = 16 + (c + 1) * 16;
        encs.push(u16::from_le_bytes([hbuf[off + 8], hbuf[off + 9]]));
        nn.push(u32::from_le_bytes([hbuf[off + 12], hbuf[off + 13], hbuf[off + 14], hbuf[off + 15]]));
    }
    Ok(hyb_granule_codec_bad(&encs, &nn, cdiff))
}
fn splice_marks(
    nkey_cols: u8,
    key_bytes: u8,
    cins: &[HybridInput<'_>],
    cgrs: &[CSiftHybridOutGran],
) -> Option<Vec<u8>> {
    if cgrs.len() < 2 {
        return None;
    }
    let mut exact = true;
    let mut key_los: Vec<[u8; 40]> = Vec::with_capacity(cgrs.len());
    let mut key_his: Vec<[u8; 40]> = Vec::with_capacity(cgrs.len());
    for og in cgrs {
        if og.km_broken {
            return None;
        }
        let is_exact = |part: &HybridInput<'_>| part.marks.get().is_some_and(|marks| marks.is_exact());
        exact &= if og.is_pass { is_exact(&cins[usize::from(og.src_part)]) } else { !og.key_cut };
        key_los.push(og.key_lo);
        key_his.push(og.key_hi);
    }
    splice_key_marks_bytes(nkey_cols, key_bytes, &key_los, &key_his, exact)
}

unsafe fn splice_skip(
    in_parts: &[HybridInput<'_>],
    grans: &[CSiftHybridOutGran],
    dicts: &HybridDicts,
    decl: Option<&[u8]>,
    off_max: u64,
    auto_cap: u64,
    exp_cap: u64,
) -> Result<Option<Vec<u8>>, sift_host::SiftError> {
    unsafe {
        let (cins, cgrs) = (in_parts, grans);
        let ips: Vec<SkipInPart<'_>> =
            cins.iter().map(|h| SkipInPart { skip_blob: h.skip_blob, ngranules: h.part.ngranules() }).collect();
        let ogs: Vec<SkipOutGran<'_>> = cgrs
            .iter()
            .map(|og| SkipOutGran {
                is_pass: og.is_pass,
                src_part: og.src_part,
                src_g: og.src_g,
                rew_skip_sec: if og.rew_skip_sec.is_null() {
                    &[]
                } else {
                    opt_slice(og.rew_skip_sec.cast::<u8>(), og.rew_skip_len as usize)
                },
            })
            .collect();
        splice_skip_index_section(
            &ips,
            dicts.dominant as usize,
            &ogs,
            &dicts.lens(),
            dicts.maps(),
            decl,
            off_max,
            auto_cap,
            exp_cap,
        )
        .map_err(|e| {
            corrupt_err(match e.kind {
                1 => "An entry of the skipping indexes lies outside its section.",
                2 => "A payload of the skipping indexes lies outside its section.",
                _ => "A dictionary bitset of the skipping indexes holds a code the dictionary of the part does not.",
            })
        })
    }
}
unsafe fn splice_col_stats(
    cins: &[HybridInput<'_>],
    cgrs: &[CSiftHybridOutGran],
    ncols: u16,
    dicts: &HybridDicts,
) -> Vec<u8> {
    unsafe {
        let np = cins.len();
        let ng = cgrs.len() as u32;
        let nc = usize::from(ncols);
        let mut b = HybColStatsBuilder::new(nc, ng);
        let mut pass_g = vec![0u32; np];
        for og in cgrs {
            b.add_rows(u64::from(og.gd.nrows));
            if og.is_pass {
                let sp = usize::from(og.src_part);
                pass_g[sp] += 1;
                let hin = &cins[sp];
                let zslice = hin.zones;
                let in_ng = hin.part.ngranules() as usize;
                let sg = og.src_g as usize;
                for c in 0..nc {
                    let z = &zslice[c * in_ng + sg];
                    let nn = u64::from(u32::from_le_bytes([z[16], z[17], z[18], z[19]]));
                    b.add_pass_nulls(c, nn);
                }
            } else {
                let (zslice, gh) = (
                    {
                        let ptr: *const ZoneRaw = og.zones.cast();
                        opt_slice(ptr, nc)
                    },
                    opt_slice(og.rec.cast::<u8>(), 16 + (nc + 1) * 16),
                );
                for (c, z) in zslice.iter().enumerate() {
                    let nn = u64::from(u32::from_le_bytes([z[16], z[17], z[18], z[19]]));
                    let off = 16 + (c + 1) * 16;
                    let clen = u64::from(u32::from_le_bytes([gh[off + 4], gh[off + 5], gh[off + 6], gh[off + 7]]));
                    let enc = u16::from_le_bytes([gh[off + 8], gh[off + 9]]);
                    b.add_rew_chunk(c, nn, clen, enc);
                }
            }
        }
        let mut mndv: Vec<SiftMStatsNdv> = (0..nc).map(|_| SiftMStatsNdv::default()).collect();
        let mut has_mndv = vec![false; nc];
        for (p, hin) in cins.iter().enumerate() {
            if pass_g[p] == 0 || hin.cs_blob.is_empty() || hin.part.ngranules() == 0 {
                continue;
            }
            let mut cs = SiftColStatsC::default();
            if !sift_col_stats_open(
                hin.cs_blob.as_ptr().cast(),
                hin.cs_blob.len() as u64,
                ncols,
                hin.part.ngranules(),
                &mut cs,
            )
            .is_null()
            {
                continue;
            }
            for c in 0..nc {
                let st = sift_col_stats_get(&cs, c as i32);
                let pstat = PassPartColStat {
                    total_bytes: st.total_bytes,
                    est_ndv: st.est_ndv,
                    dominant_enc: st.dominant_enc,
                    chunks: st.chunks,
                };
                b.merge_pass_part_col(c, &pstat, pass_g[p], hin.part.ngranules());
            }
            if !hin.ms_blob.is_empty() {
                let mut ms = SiftMStatsC::zero();
                if sift_mstats_open(
                    hin.ms_blob.as_ptr().cast(),
                    hin.ms_blob.len() as u64,
                    ncols,
                    hin.part.ngranules(),
                    &mut ms,
                )
                .is_null()
                {
                    for c in 0..nc {
                        let mut s: SiftMStatsNdv = SiftMStatsNdv::default();
                        if sift_mstats_col_ndv(&ms, c as i32, &mut s) {
                            sift_mstats_ndv_merge(&mut mndv[c], &s);
                            has_mndv[c] = true;
                        }
                    }
                }
            }
        }
        for c in 0..nc {
            if has_mndv[c] {
                let est = sift_mstats_ndv_estimate(&mndv[c]);
                b.raise_ndv(c, est);
            }
        }
        b.finish(&dicts.lens())
    }
}

pub(crate) unsafe fn sift_rs_hyb_emit_aux_secs(
    h: &crate::storage::abi::structs::CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
    nrows: u64,
    off_max: u64,
    gtotal_plus_dict: u64,
    fixed_inline: u64,
    all_concat: bool,
    secs: &mut [CCrcSecInput],
    nsec_inout: &mut c_int,
    ext_flags_inout: &mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (in_parts, dicts, ncols) = (&h.in_parts, &h.dp, h.spec.ncols as u16);
        let (nkey_cols, key_bytes) = (h.km.ncols, h.km.key_bytes);
        let mut push = |sec| sift_part_add_section(secs, nsec_inout, sec);
        let nr32 = nrows.min(u64::from(u32::MAX)) as u32;
        let ng = grans.len() as u32;
        let mut aux = sift_aux_begin(gtotal_plus_dict, gtotal_plus_dict, fixed_inline, nr32, ng, 2);
        let np = in_parts.len();
        let (cins, cgrs) = (in_parts, grans);
        if let Some(wire) = splice_marks(nkey_cols, key_bytes, cins, cgrs) {
            let marks_ptr = pg_dup_slice(&wire)?.map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr());
            let marks_len = wire.len() as u64;
            let checked = sift_key_marks_sound(marks_ptr.cast(), marks_len, ptr::from_ref(&h.km).cast(), ng);
            if !checked.is_null() {
                let aux_b =
                    sift_key_marks_aux_bytes(sift_pg_base::guard::opt_slice(checked.cast(), marks_len as usize));
                if sift_aux_marks(&mut aux, aux_b) {
                    push(CCrcSecInput::optional(SiftSectionTag::SecKeyMarks as u16, checked.cast(), marks_len));
                    *ext_flags_inout |= 1 << 1;
                }
            }
        }
        let stats = splice_col_stats(cins, cgrs, ncols, dicts);
        let stats_len = stats.len() as u64;
        if sift_aux_col_stats(&mut aux, stats_len) {
            push(CCrcSecInput::optional(
                SiftSectionTag::SecColStats as u16,
                sift_pg_base::pg::mem::alloc_slice_current(&stats)?,
                stats_len,
            ));
            *ext_flags_inout |= 1 << 2;
        }
        if np > 0 && cins.iter().all(|h| !h.ms_blob.is_empty()) {
            let blobs: Vec<*const c_void> = cins.iter().map(|h| h.ms_blob.as_ptr().cast()).collect();
            let lens: Vec<u64> = cins.iter().map(|h| h.ms_blob.len() as u64).collect();
            let mut mlen = 0u64;
            let merged = sift_mstats_merge(blobs.as_ptr(), lens.as_ptr(), np as i32, &mut mlen);
            if !merged.is_null() && mlen >= 24 {
                let b = merged.cast::<u8>();
                sift_pg_base::guard::copy_opt(ng.to_le_bytes().as_ptr(), b.add(8), 4);
                sift_pg_base::guard::copy_opt(nrows.to_le_bytes().as_ptr(), b.add(16), 8);
                push(CCrcSecInput::optional(SiftSectionTag::SecMergeableStats as u16, merged.cast(), mlen));
            }
        }
        let sbudget = sift_aux_skip_budget(Some(&aux));
        let agg_cap = off_max.min(64 << 20);
        let auto_cap = sbudget.min(agg_cap);
        let exp_cap = sbudget.max(16 << 20).min(agg_cap).max(auto_cap);
        let decl = sift_pg_base::guard::some_slice(h.spec.skip_decl, usize::from(ncols));
        if let Some(wire) = splice_skip(in_parts, grans, dicts, decl, off_max, auto_cap, exp_cap)? {
            let len = wire.len() as u64;
            let _ = sift_aux_charge(Some(&mut aux), len);
            push(CCrcSecInput::optional(
                SiftSectionTag::SecSkipIndex as u16,
                sift_pg_base::pg::mem::alloc_slice_current(&wire)?,
                len,
            ));
        }
        if h.fold.is_none() && np > 0 {
            let total: u64 = cins.iter().map(|h| h.d.nrows).sum();
            if nrows == total {
                let gens: Vec<u64> = cins.iter().map(|h| h.d.part_gen).collect();
                let gptr = pg_dup_slice(&gens)?.map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr());
                let tag = if all_concat { SEC_GRANULE_SOURCE_GENS } else { SEC_COMPACT_SOURCE_GENS };
                push(CCrcSecInput::optional(tag, gptr.cast(), (gens.len() * 8) as u64));
            }
        }
        Ok(())
    }
}
