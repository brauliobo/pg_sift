use crate::f2::storage::abi::base::{
    CCrcSecInput, CDictEnc, CGranuleDesc, CPartBuf, SEC_COMPACT_SOURCE_GENS,
    SEC_GRANULE_SOURCE_GENS, SEC_GRANULES, pg_alloc, sift_f2d_part_buf_append_try,
    sift_f2d_part_read_bytes_try, sift_f2d_part_section,
};
use crate::f2::storage::abi::structs::{CSiftHybridOutGran, CSiftPartDesc};
use crate::f2::storage::common::{invalid_err, oom_err};
use crate::f2::storage::compact::runner::CCompactDead;
use crate::f2::storage::compact::xform::ops::pg_dup_slice;
use crate::f2::storage::meta::aux_budget::{
    SiftAuxBudget, sift_aux_begin, sift_aux_charge, sift_aux_col_stats, sift_aux_marks,
    sift_aux_skip_budget,
};
use crate::f2::storage::meta::key_marks::{sift_key_marks_aux_bytes, sift_key_marks_sound};
use crate::f2::storage::meta::mstats::{
    SiftMStatsC, SiftMStatsNdv, sift_mstats_col_ndv, sift_mstats_ndv_estimate,
    sift_mstats_ndv_merge, sift_mstats_open,
};
use crate::f2::storage::meta::mstats_build::sift_mstats_merge;
use crate::f2::storage::meta::stats::{SiftColStatsC, sift_col_stats_get, sift_col_stats_open};
use crate::guard::opt_slice;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_compact::hybrid_codecs::{
    HybColStatsBuilder, PassPartColStat, hyb_granule_codec_bad, splice_key_marks_bytes,
};
use sift_f2_compact::hybrid_emit::{
    EmitInPartMeta, EmitOutGranMeta, ExcRaw, RangeZoneRaw, RowVerRaw, TStrideRaw, ZoneRaw,
    assemble_emit_granule_meta,
};
use sift_f2_compact::skip_splice::{
    SkipInPart, SkipOutGran, SpliceSkipIndexSectionArgs, splice_skip_index_section,
};
use sift_f2_wire::tags::SiftSectionTag;
use sift_pg_base::zero::FromZeros;
unsafe fn push_sec(
    secs: *mut CCrcSecInput,
    nsec_inout: &mut c_int,
    tag: u16,
    data: *const u8,
    len: u64,
) {
    unsafe {
        let idx = *nsec_inout as usize;
        *secs.add(idx) = CCrcSecInput {
            tag,
            flags: 0,
            pad: 0,
            data,
            len,
            crc32c: 0,
            pad2: 0,
            fill: None,
            fill_arg: ptr::null_mut(),
        };
        *nsec_inout += 1;
    }
}
/// C-ABI mirror of `SiftKeyMarks` (`src/col/f2/key/marks.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyMarks {
    pub base: *const u8,
    pub ngranules: u32,
    pub nkey: u8,
    pub key_bytes: u8,
    pub has_hi: bool,
    pub exact: bool,
    pub has_sub: bool,
    pub _pad0: u8,
    pub sub_frame_rows: u16,
    pub sub_time_col: u16,
    pub _pad1: u16,
    pub total_sub: u32,
    pub sub_stride: u32,
    pub sub_off: *const u32,
    pub sub_base: *const u8,
}
/// Full C-ABI mirror of `SiftHybridIn` (`src/col/f2/journal.h`, 632 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybridIn {
    pub d: CSiftPartDesc,
    pub part: *mut sift_pg_col::host::types::CSiftPart,
    pub cx: *mut sift_abi::HostMemCtx,
    pub dir: *mut CGranuleDesc,
    pub ngranules: u32,
    pub _pad0: u32,
    pub grows: *mut u16,
    pub dead: CCompactDead,
    pub km: CSiftKeyMarks,
    pub km_ok: bool,
    pub _pad1: [u8; 7],
    pub zones: *const ZoneRaw,
    pub tix: *const c_void,
    pub tid_end: *const u32,
    pub pp: *mut c_void,
    pub derived: *mut c_void,
    pub derived_pa: *const c_char,
    pub km_blob: *mut c_void,
    pub km_len: u64,
    pub pa_blob: *mut c_void,
    pub pa_len: u64,
    pub cs_blob: *mut c_void,
    pub cs_len: u64,
    pub ms_blob: *mut c_void,
    pub ms_len: u64,
    pub skip_blob: *mut c_void,
    pub skip_len: u64,
    pub rz: *const RangeZoneRaw,
    pub nrz: c_int,
    pub _pad2: c_int,
    pub excs: *const ExcRaw,
    pub nexcs: c_int,
    pub _pad3: c_int,
    pub tstride_sec: *const u8,
    pub tstride_len: u64,
    pub force_rewrite: bool,
    pub _pad4: [u8; 7],
}
const _: () = assert!(core::mem::size_of::<CSiftKeyMarks>() == 48);
const _: () = assert!(core::mem::size_of::<CSiftHybridIn>() == 632);
pub(crate) struct SiftRsHybEmitAssembleMetaArgs<'a0, 'a1> {
    pub(crate) in_parts: *const CSiftHybridIn,
    pub(crate) ngens: c_int,
    pub(crate) grans: *const CSiftHybridOutGran,
    pub(crate) ng: u32,
    pub(crate) ncols: c_int,
    pub(crate) has_tstride: bool,
    pub(crate) zones_out: &'a0 mut *mut c_void,
    pub(crate) excs_buf: *mut CPartBuf,
    pub(crate) rz_buf: *mut CPartBuf,
    pub(crate) tstride_off_out: &'a1 mut *mut u32,
    pub(crate) tstrides_buf: *mut CPartBuf,
    pub(crate) vers_buf: *mut CPartBuf,
}
pub(crate) unsafe fn sift_rs_hyb_emit_assemble_meta(
    SiftRsHybEmitAssembleMetaArgs {
        in_parts,
        ngens,
        grans,
        ng,
        ncols,
        has_tstride,
        zones_out,
        excs_buf,
        rz_buf,
        tstride_off_out,
        tstrides_buf,
        vers_buf,
    }: SiftRsHybEmitAssembleMetaArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let null_out =
            excs_buf.is_null() || rz_buf.is_null() || tstrides_buf.is_null() || vers_buf.is_null();
        if null_out {
            return Err(invalid_err("null emit_assemble_meta out"));
        }
        let (np, nc, ngr) = (ngens.max(0) as usize, ncols.max(0) as usize, ng as usize);
        let (cins, cgrs) = (opt_slice(in_parts, np), opt_slice(grans, ngr));
        let mut ins_meta = Vec::with_capacity(np);
        for hin in cins {
            let zlen = nc.saturating_mul(hin.ngranules as usize);
            let (zones, excs, rzs) = (
                opt_slice(hin.zones, zlen),
                opt_slice(hin.excs, hin.nexcs.max(0) as usize),
                opt_slice(hin.rz, hin.nrz.max(0) as usize),
            );
            let tstride_sec = if hin.tstride_sec.is_null() {
                None
            } else {
                Some(opt_slice(hin.tstride_sec, hin.tstride_len as usize))
            };
            ins_meta.push(EmitInPartMeta {
                ngranules: hin.ngranules,
                zones,
                excs,
                rzs,
                tstride_sec,
            });
        }
        let mut outs_meta = Vec::with_capacity(ngr);
        for og in cgrs {
            let zones = if og.is_pass || og.zones.is_null() {
                &[][..]
            } else {
                opt_slice(og.zones.cast::<ZoneRaw>(), nc)
            };
            let (excs, rzs) = (
                opt_slice(og.excs.cast::<ExcRaw>(), og.nexcs.max(0) as usize),
                opt_slice(og.rz.cast::<RangeZoneRaw>(), og.nrz.max(0) as usize),
            );
            let tstrides = opt_slice(og.tstrides.cast::<TStrideRaw>(), og.ntstrides as usize);
            let vers = if og.vers.is_null() {
                &[][..]
            } else {
                opt_slice(og.vers.cast::<RowVerRaw>(), usize::from(og.gd.nrows))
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
        let zbytes = asm.zones.len().max(1) * 24;
        let mut eb_alloc = SiftErrBuf::default();
        let zptr = crate::f2::storage::abi::base::sift_f2d_alloc_huge(
            ptr::null_mut(),
            zbytes,
            false,
            &mut eb_alloc,
        );
        if zptr.is_null() {
            return Err(oom_err());
        }
        if !asm.zones.is_empty() {
            ptr::copy_nonoverlapping(asm.zones.as_ptr(), zptr.cast::<ZoneRaw>(), asm.zones.len());
        }
        let toff_ptr = pg_dup_slice(&asm.tstride_off)?;
        *zones_out = zptr;
        *tstride_off_out = toff_ptr;
        let append_buf =
            |buf: *mut CPartBuf, ptr: *const u8, len: usize| -> Result<(), sift_host::SiftError> {
                if len == 0 {
                    return Ok(());
                }
                let mut eb = SiftErrBuf::default();
                let st = sift_f2d_part_buf_append_try(buf, ptr, len as u64, &mut eb);
                sift_pg_base::pg::error::check_status(st, &eb)?;
                Ok(())
            };
        append_buf(excs_buf, asm.excs.as_ptr().cast(), asm.excs.len() * 16)?;
        append_buf(rz_buf, asm.rzs.as_ptr().cast(), asm.rzs.len() * 48)?;
        append_buf(
            tstrides_buf,
            asm.tstrides.as_ptr().cast(),
            asm.tstrides.len() * 16,
        )?;
        append_buf(vers_buf, asm.vers.as_ptr().cast(), asm.vers.len() * 8)?;
        Ok(())
    }
}
pub(crate) fn check_granule_codec_bad_inner(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    gd: &CGranuleDesc,
    cdiff: &[u8],
    nc: usize,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let gs = sift_f2d_part_section(part, SEC_GRANULES);
        let hdrlen = 16 + (nc + 1) * 16;
        if gs.is_null() || hdrlen > gd.data_len as usize {
            return Ok(true);
        }
        let sec_off = (*gs).off;
        let mut hbuf = vec![0u8; hdrlen];
        sift_f2d_part_read_bytes_try(
            rel,
            part,
            sec_off.wrapping_add(gd.data_off),
            hdrlen as u64,
            hbuf.as_mut_ptr().cast(),
        )?;
        let mut encs = Vec::with_capacity(nc);
        let mut nn = Vec::with_capacity(nc);
        for c in 0..nc {
            let off = 16 + (c + 1) * 16;
            encs.push(u16::from_le_bytes([hbuf[off + 8], hbuf[off + 9]]));
            nn.push(u32::from_le_bytes([
                hbuf[off + 12],
                hbuf[off + 13],
                hbuf[off + 14],
                hbuf[off + 15],
            ]));
        }
        Ok(hyb_granule_codec_bad(&encs, &nn, cdiff))
    }
}
fn splice_marks(
    nkey_cols: u8,
    key_bytes: u8,
    cins: &[CSiftHybridIn],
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
        if if og.is_pass {
            !cins[usize::from(og.src_part)].km.exact
        } else {
            og.key_cut
        } {
            exact = false;
        }
        key_los.push(og.key_lo);
        key_his.push(og.key_hi);
    }
    splice_key_marks_bytes(nkey_cols, key_bytes, &key_los, &key_his, exact)
}
#[derive(Debug)]
pub struct SiftRsHybSpliceSkipFullArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub in_parts: &'a0 [CSiftHybridIn],
    pub nparts: c_int,
    pub dominant: c_int,
    pub grans: &'a1 [CSiftHybridOutGran],
    pub ncols: c_int,
    pub dicts: &'a2 [*const CDictEnc],
    pub code_maps: &'a3 [*const u32],
    pub map_ns: &'a4 [u32],
    pub skip_decl: *const u8,
    pub off_max: u64,
    pub auto_cap: u64,
    pub exp_cap: u64,
    pub out_ptr: &'a5 mut *mut u8,
    pub out_len: &'a6 mut u64,
    pub status_out: &'a7 mut c_int,
    pub bad_part_out: &'a8 mut c_int,
}
pub unsafe fn sift_rs_hyb_splice_skip_full(
    SiftRsHybSpliceSkipFullArgs {
        in_parts,
        nparts,
        dominant,
        grans,
        ncols,
        dicts,
        code_maps,
        map_ns,
        skip_decl,
        off_max,
        auto_cap,
        exp_cap,
        out_ptr,
        out_len,
        status_out,
        bad_part_out,
    }: SiftRsHybSpliceSkipFullArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let np = nparts.max(0) as usize;
        let nc = ncols.max(0) as usize;
        let (cins, cgrs, cdicts, cmaps) = (in_parts, grans, dicts, code_maps);
        let mns = map_ns;
        let decl = if skip_decl.is_null() {
            None
        } else {
            Some(opt_slice(skip_decl, nc))
        };
        let ips: Vec<SkipInPart<'_>> = cins
            .iter()
            .map(|h| SkipInPart {
                skip_blob: if h.skip_blob.is_null() {
                    &[]
                } else {
                    opt_slice(h.skip_blob.cast::<u8>(), h.skip_len as usize)
                },
                ngranules: h.ngranules,
            })
            .collect();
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
        let dict_lens: Vec<Option<u32>> = cdicts
            .iter()
            .map(|&p| (!p.is_null()).then(|| (*p).n))
            .collect();
        let maps: Vec<&[u32]> = (0..np * nc)
            .map(|k| {
                if !cmaps[k].is_null() && mns[k] > 0 {
                    opt_slice(cmaps[k], mns[k] as usize)
                } else {
                    &[]
                }
            })
            .collect();
        match splice_skip_index_section(SpliceSkipIndexSectionArgs {
            in_parts: &ips,
            dominant: dominant as usize,
            grans: &ogs,
            ncols: nc,
            dict_lens: &dict_lens,
            code_maps: &maps,
            skip_decl: decl,
            off_max,
            auto_cap,
            exp_cap,
        }) {
            Ok(Some(wire)) => {
                *out_ptr = pg_dup_slice(&wire)?;
                *out_len = wire.len() as u64;
                *status_out = 1;
            }
            Ok(None) => {
                *status_out = 0;
            }
            Err(e) => {
                *status_out = match e.kind {
                    1 => 2,
                    2 => 3,
                    _ => 4,
                };
                *bad_part_out = e.part_idx as i32;
            }
        }
        Ok(())
    }
}
unsafe fn splice_col_stats(
    cins: &[CSiftHybridIn],
    cgrs: &[CSiftHybridOutGran],
    ncols: u16,
    dicts: *const *const CDictEnc,
) -> Result<(*mut u8, u64), sift_host::SiftError> {
    unsafe {
        let np = cins.len();
        let ng = cgrs.len() as u32;
        let nc = usize::from(ncols);
        let cdicts = opt_slice(dicts, nc);
        let mut b = HybColStatsBuilder::new(nc, ng);
        let mut pass_g = vec![0u32; np];
        for og in cgrs {
            b.add_rows(u64::from(og.gd.nrows));
            if og.is_pass {
                let sp = usize::from(og.src_part);
                pass_g[sp] += 1;
                let hin = &cins[sp];
                let zslice = opt_slice(hin.zones, nc.saturating_mul(hin.ngranules as usize));
                let in_ng = hin.ngranules as usize;
                let sg = og.src_g as usize;
                for c in 0..nc {
                    let z = &zslice[c * in_ng + sg];
                    let nn = u64::from(u32::from_le_bytes([z[16], z[17], z[18], z[19]]));
                    b.add_pass_nulls(c, nn);
                }
            } else {
                let (zslice, gh) = (
                    opt_slice(og.zones.cast::<ZoneRaw>(), nc),
                    opt_slice(og.rec.cast::<u8>(), 16 + (nc + 1) * 16),
                );
                for (c, z) in zslice.iter().enumerate() {
                    let nn = u64::from(u32::from_le_bytes([z[16], z[17], z[18], z[19]]));
                    let off = 16 + (c + 1) * 16;
                    let clen = u64::from(u32::from_le_bytes([
                        gh[off + 4],
                        gh[off + 5],
                        gh[off + 6],
                        gh[off + 7],
                    ]));
                    let enc = u16::from_le_bytes([gh[off + 8], gh[off + 9]]);
                    b.add_rew_chunk(c, nn, clen, enc);
                }
            }
        }
        let mut mndv: Vec<SiftMStatsNdv> = (0..nc).map(|_| FromZeros::new_zeroed()).collect();
        let mut has_mndv = vec![false; nc];
        for (p, hin) in cins.iter().enumerate() {
            if pass_g[p] == 0 || hin.cs_blob.is_null() || hin.ngranules == 0 {
                continue;
            }
            let mut cs = SiftColStatsC::default();
            if !sift_col_stats_open(hin.cs_blob, hin.cs_len, ncols, hin.ngranules, &mut cs)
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
                b.merge_pass_part_col(c, &pstat, pass_g[p], hin.ngranules);
            }
            if !hin.ms_blob.is_null() {
                let mut ms = SiftMStatsC::zero();
                if sift_mstats_open(hin.ms_blob, hin.ms_len, ncols, hin.ngranules, &mut ms)
                    .is_null()
                {
                    for c in 0..nc {
                        let mut s: SiftMStatsNdv = FromZeros::new_zeroed();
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
        let dict_n: Vec<Option<u32>> = cdicts
            .iter()
            .map(|&p| (!p.is_null()).then(|| (*p).n))
            .collect();
        let wire = b.finish(&dict_n);
        let ptr = pg_alloc(ptr::null_mut(), wire.len().max(1), false);
        if ptr.is_null() {
            return Err(oom_err());
        }
        sift_pg_base::guard::write_slice(ptr, wire.as_ref());
        Ok((ptr, wire.len() as u64))
    }
}
pub(crate) struct SiftRsHybEmitAuxSecsArgs<'a0, 'a1> {
    pub(crate) in_parts: *const CSiftHybridIn,
    pub(crate) ngens: c_int,
    pub(crate) dominant: c_int,
    pub(crate) grans: *const CSiftHybridOutGran,
    pub(crate) ng: u32,
    pub(crate) nrows: u64,
    pub(crate) ncols: u16,
    pub(crate) km_spec: *const c_void,
    pub(crate) nkey_cols: u8,
    pub(crate) key_bytes: u8,
    pub(crate) dicts: *const *const CDictEnc,
    pub(crate) code_maps: *const *const u32,
    pub(crate) map_ns: *const u32,
    pub(crate) skip_decl: *const u8,
    pub(crate) off_max: u64,
    pub(crate) gtotal_plus_dict: u64,
    pub(crate) fixed_inline: u64,
    pub(crate) has_fold: bool,
    pub(crate) all_concat: bool,
    pub(crate) secs: *mut CCrcSecInput,
    pub(crate) nsec_inout: *mut c_int,
    pub(crate) ext_flags_inout: *mut u8,
    pub(crate) skip_status_out: &'a0 mut c_int,
    pub(crate) skip_bad_part_out: &'a1 mut c_int,
}
pub(crate) unsafe fn sift_rs_hyb_emit_aux_secs(
    SiftRsHybEmitAuxSecsArgs {
        in_parts,
        ngens,
        dominant,
        grans,
        ng,
        nrows,
        ncols,
        km_spec,
        nkey_cols,
        key_bytes,
        dicts,
        code_maps,
        map_ns,
        skip_decl,
        off_max,
        gtotal_plus_dict,
        fixed_inline,
        has_fold,
        all_concat,
        secs,
        nsec_inout,
        ext_flags_inout,
        skip_status_out,
        skip_bad_part_out,
    }: SiftRsHybEmitAuxSecsArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if secs.is_null() || nsec_inout.is_null() || ext_flags_inout.is_null() {
            return Err(invalid_err("null emit_aux_secs arg"));
        }
        *skip_status_out = 0;
        let mut aux = SiftAuxBudget {
            cap: 0,
            rem: 0,
            d_total: 0,
            d_comp: 0,
            nrows: 0,
            ng: 0,
            level: 0,
        };
        let nr32 = nrows.min(u64::from(u32::MAX)) as u32;
        sift_aux_begin(
            &mut aux,
            gtotal_plus_dict,
            gtotal_plus_dict,
            fixed_inline,
            nr32,
            ng,
            2,
        );
        let np = ngens.max(0) as usize;
        let (cins, cgrs) = (opt_slice(in_parts, np), opt_slice(grans, ng as usize));
        if let Some(wire) = splice_marks(nkey_cols, key_bytes, cins, cgrs) {
            let marks_ptr = pg_dup_slice(&wire)?;
            let marks_len = wire.len() as u64;
            let checked = sift_key_marks_sound(marks_ptr.cast(), marks_len, km_spec.cast(), ng);
            if !checked.is_null() {
                let aux_b = sift_key_marks_aux_bytes(checked.cast(), marks_len);
                if sift_aux_marks(&mut aux, aux_b) {
                    push_sec(
                        secs,
                        &mut *(nsec_inout),
                        SiftSectionTag::SecKeyMarks as u16,
                        checked.cast(),
                        marks_len,
                    );
                    *ext_flags_inout |= 1 << 1;
                }
            }
        }
        let (stats_ptr, stats_len) = splice_col_stats(cins, cgrs, ncols, dicts)?;
        if sift_aux_col_stats(&mut aux, stats_len) {
            push_sec(
                secs,
                &mut *(nsec_inout),
                SiftSectionTag::SecColStats as u16,
                stats_ptr.cast(),
                stats_len,
            );
            *ext_flags_inout |= 1 << 2;
        }
        if np > 0 && cins.iter().all(|h| !h.ms_blob.is_null()) {
            let blobs: Vec<*const c_void> = cins.iter().map(|h| h.ms_blob.cast_const()).collect();
            let lens: Vec<u64> = cins.iter().map(|h| h.ms_len).collect();
            let mut mlen = 0u64;
            let merged = sift_mstats_merge(blobs.as_ptr(), lens.as_ptr(), np as i32, &mut mlen);
            if !merged.is_null() && mlen >= 24 {
                let b = merged.cast::<u8>();
                ptr::copy_nonoverlapping(ng.to_le_bytes().as_ptr(), b.add(8), 4);
                ptr::copy_nonoverlapping(nrows.to_le_bytes().as_ptr(), b.add(16), 8);
                push_sec(
                    secs,
                    &mut *(nsec_inout),
                    SiftSectionTag::SecMergeableStats as u16,
                    merged.cast(),
                    mlen,
                );
            }
        }
        let sbudget = sift_aux_skip_budget(&aux);
        let agg_cap = off_max.min(64 << 20);
        let auto_cap = sbudget.min(agg_cap);
        let exp_cap = sbudget.max(16 << 20).min(agg_cap).max(auto_cap);
        let (mut swire, mut swlen) = (ptr::null_mut(), 0u64);
        sift_rs_hyb_splice_skip_full(SiftRsHybSpliceSkipFullArgs {
            in_parts: opt_slice(in_parts, ngens.max(0) as usize),
            nparts: ngens,
            dominant,
            grans: opt_slice(grans, ng as usize),
            ncols: c_int::from(ncols),
            dicts: opt_slice(dicts, c_int::from(ncols).max(0) as usize),
            code_maps: opt_slice(
                code_maps,
                (ngens.max(0) as usize) * (c_int::from(ncols).max(0) as usize),
            ),
            map_ns: opt_slice(
                map_ns,
                (ngens.max(0) as usize) * (c_int::from(ncols).max(0) as usize),
            ),
            skip_decl,
            off_max,
            auto_cap,
            exp_cap,
            out_ptr: &mut swire,
            out_len: &mut swlen,
            status_out: skip_status_out,
            bad_part_out: skip_bad_part_out,
        })?;
        if *skip_status_out == 1 && !swire.is_null() {
            let _ = sift_aux_charge(&mut aux, swlen);
            push_sec(
                secs,
                &mut *(nsec_inout),
                SiftSectionTag::SecSkipIndex as u16,
                swire.cast(),
                swlen,
            );
        }
        if !has_fold && np > 0 {
            let total: u64 = cins.iter().map(|h| h.d.nrows).sum();
            if nrows == total {
                let gens: Vec<u64> = cins.iter().map(|h| h.d.part_gen).collect();
                let gptr = pg_dup_slice(&gens)?;
                let tag = if all_concat {
                    SEC_GRANULE_SOURCE_GENS
                } else {
                    SEC_COMPACT_SOURCE_GENS
                };
                push_sec(
                    secs,
                    &mut *(nsec_inout),
                    tag,
                    gptr.cast(),
                    (gens.len() * 8) as u64,
                );
            }
        }
        Ok(())
    }
}
