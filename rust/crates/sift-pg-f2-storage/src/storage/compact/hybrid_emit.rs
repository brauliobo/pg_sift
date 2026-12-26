//! FFI bridge for `sift-f2-compact::hybrid_emit_ops` and direct `SiftHybridIn` consumers
//! backing `src/col/f2/compact/{hybrid_write,hybrid_splice,hybrid_dict,hybrid_point}.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::hybrid_codecs::{
    HybColStatsBuilder, PassPartColStat, hyb_granule_codec_bad, splice_key_marks_bytes,
};
use sift_f2_compact::hybrid_emit_ops::{
    EmitInPartMeta, EmitOutGranMeta, ExcRaw, RangeZoneRaw, RowVerRaw, TStrideRaw, ZoneRaw,
    assemble_emit_granule_meta,
};
use sift_f2_compact::skip_splice::{SkipInPart, SkipOutGran, splice_skip_index_section};

use sift_f2_wire::tags::SiftSectionTag;

use crate::f2::storage::abi::base::{
    CCrcSecInput, CDictEnc, CGranuleDesc, CPartBuf, SEC_COMPACT_SOURCE_GENS,
    SEC_GRANULE_SOURCE_GENS, SEC_GRANULES, pg_alloc, sift_f2d_part_buf_append_try,
    sift_f2d_part_read_bytes_try, sift_f2d_part_section,
};
use crate::f2::storage::abi::structs::{CSiftHybridOutGran, CSiftPartDesc};
use crate::f2::storage::common::{err_from_buf, invalid_err, oom_err};
use crate::f2::storage::compact::exec_core::CCompactDead;
use crate::f2::storage::compact::xform_ops::pg_dup_slice;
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
use crate::ffi_guard;
use crate::guard::opt_slice;

unsafe fn push_sec(
    secs: *mut CCrcSecInput,
    nsec_inout: *mut c_int,
    tag: u16,
    data: *const c_void,
    len: u64,
) {
    // SAFETY: caller guarantees `secs` has spare capacity and `nsec_inout` is writable.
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

/// Full C-ABI mirror of `SiftHybridIn` (`src/col/f2/compact/hybrid.h`, 632 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybridIn {
    pub d: CSiftPartDesc,
    pub part: *mut c_void,
    pub cx: *mut c_void,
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

/// Assembles `zones`, `excs`, `rz`, `tstride_off`, `tstrides`, and `vers` for `emit_subpart`.
///
/// # Safety
/// `in_parts` holds `ngens`; `grans` holds `ng`; output pointers writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_hyb_emit_assemble_meta(
    in_parts: *const CSiftHybridIn,
    ngens: c_int,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    ncols: c_int,
    has_tstride: bool,
    zones_out: *mut *mut c_void,
    excs_buf: *mut CPartBuf,
    rz_buf: *mut CPartBuf,
    tstride_off_out: *mut *mut u32,
    tstrides_buf: *mut CPartBuf,
    vers_buf: *mut CPartBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let null_out = zones_out.is_null()
            || excs_buf.is_null()
            || rz_buf.is_null()
            || tstride_off_out.is_null()
            || tstrides_buf.is_null()
            || vers_buf.is_null();
        if null_out {
            return Err(invalid_err("null emit_assemble_meta out"));
        }
        let (np, nc, ngr) = (ngens.max(0) as usize, ncols.max(0) as usize, ng as usize);
        // SAFETY: `in_parts` holds `np` entries; `grans` holds `ngr` entries.
        let cins = unsafe { opt_slice(in_parts, np) };
        // SAFETY: `grans` holds `ngr` entries.
        let cgrs = unsafe { opt_slice(grans, ngr) };

        let mut ins_meta = Vec::with_capacity(np);
        for hin in cins {
            let zlen = nc.saturating_mul(hin.ngranules as usize);
            // SAFETY: input part metadata arrays match declared lengths.
            let zones = unsafe { opt_slice(hin.zones, zlen) };
            // SAFETY: `hin.excs` holds `hin.nexcs` entries.
            let excs = unsafe { opt_slice(hin.excs, hin.nexcs.max(0) as usize) };
            // SAFETY: `hin.rz` holds `hin.nrz` entries.
            let rzs = unsafe { opt_slice(hin.rz, hin.nrz.max(0) as usize) };
            let tstride_sec = if hin.tstride_sec.is_null() {
                None
            } else {
                // SAFETY: `hin.tstride_sec` holds `hin.tstride_len` bytes.
                Some(unsafe { opt_slice(hin.tstride_sec, hin.tstride_len as usize) })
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
                // SAFETY: rewritten granule holds `nc` zones.
                unsafe { opt_slice(og.zones.cast::<ZoneRaw>(), nc) }
            };
            // SAFETY: `og.excs` holds `og.nexcs` entries.
            let excs = unsafe { opt_slice(og.excs.cast::<ExcRaw>(), og.nexcs.max(0) as usize) };
            // SAFETY: `og.rz` holds `og.nrz` entries.
            let rzs = unsafe { opt_slice(og.rz.cast::<RangeZoneRaw>(), og.nrz.max(0) as usize) };
            // SAFETY: `og.tstrides` holds `og.ntstrides` entries.
            let tstrides =
                unsafe { opt_slice(og.tstrides.cast::<TStrideRaw>(), og.ntstrides as usize) };
            let vers = if og.vers.is_null() {
                &[][..]
            } else {
                // SAFETY: `og.vers` holds `og.gd.nrows` entries.
                unsafe { opt_slice(og.vers.cast::<RowVerRaw>(), usize::from(og.gd.nrows)) }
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
        // SAFETY: allocate zones (huge-safe via sift_f2d_alloc_huge) and copy.
        let zbytes = asm.zones.len().max(1) * 24;
        let mut eb_alloc = SiftErrBuf::default();
        // SAFETY: allocates zones buffer in current PG MemoryContext.
        let zptr = unsafe {
            crate::f2::storage::abi::base::sift_f2d_alloc_huge(
                ptr::null_mut(),
                zbytes,
                false,
                &mut eb_alloc,
            )
        };
        if zptr.is_null() {
            return Err(oom_err());
        }
        if !asm.zones.is_empty() {
            // SAFETY: copies `asm.zones` into allocated buffer.
            unsafe {
                ptr::copy_nonoverlapping(
                    asm.zones.as_ptr(),
                    zptr.cast::<ZoneRaw>(),
                    asm.zones.len(),
                )
            };
        }
        // SAFETY: allocates `tstride_off` in PG MemoryContext.
        let toff_ptr = unsafe { pg_dup_slice(&asm.tstride_off)? };
        // SAFETY: writes out pointers.
        unsafe {
            *zones_out = zptr;
            *tstride_off_out = toff_ptr;
        }
        let append_buf =
            |buf: *mut CPartBuf, ptr: *const u8, len: usize| -> Result<(), sift_host::SiftError> {
                if len == 0 {
                    return Ok(());
                }
                let mut eb = SiftErrBuf::default();
                // SAFETY: appends slice to PG `SiftPartBuf`.
                let st =
                    unsafe { sift_f2d_part_buf_append_try(buf, ptr.cast(), len as u64, &mut eb) };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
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
    })
}

/// Shared granule header codec-mismatch check (`hybrid_dict.c` & `hybrid.c`).
pub(crate) fn check_granule_codec_bad_inner(
    rel: *mut c_void,
    part: *const c_void,
    gd: &CGranuleDesc,
    cdiff: &[u8],
    nc: usize,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: `sift_f2d_part_section` returns section directory entry or null.
    let gs = unsafe { sift_f2d_part_section(part, SEC_GRANULES) };
    let hdrlen = 16 + (nc + 1) * 16;
    if gs.is_null() || hdrlen > gd.data_len as usize {
        return Ok(true);
    }
    // SAFETY: `gs` checked non-null.
    let sec_off = unsafe { (*gs).off };
    let mut hbuf = vec![0u8; hdrlen];
    let mut eb = SiftErrBuf::default();
    // SAFETY: reads granule header bytes under `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_f2d_part_read_bytes_try(
            rel,
            part,
            sec_off.wrapping_add(gd.data_off),
            hdrlen as u64,
            hbuf.as_mut_ptr().cast(),
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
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

/// Complete `sift_hybrid_splice_marks` using `CSiftHybridIn` directly (`hybrid_splice.c`).
///
/// # Safety
/// `in_parts` holds `ngens`; `grans` holds `ng`; output pointers writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_hyb_splice_marks_full(
    nkey_cols: u8,
    key_bytes: u8,
    in_parts: *const CSiftHybridIn,
    ngens: c_int,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    out_ptr: *mut *mut u8,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_ptr.is_null() || len_out.is_null() {
            return Err(invalid_err("null splice_marks_full out"));
        }
        // SAFETY: zero-init outputs.
        unsafe {
            *out_ptr = ptr::null_mut();
            *len_out = 0;
        }
        if ng < 2 {
            return Ok(());
        }
        // SAFETY: input arrays match counts.
        let cins = unsafe { opt_slice(in_parts, ngens.max(0) as usize) };
        // SAFETY: `grans` holds `ng` entries.
        let cgrs = unsafe { opt_slice(grans, ng as usize) };
        let mut exact = true;
        let mut key_los: Vec<[u8; 40]> = Vec::with_capacity(cgrs.len());
        let mut key_his: Vec<[u8; 40]> = Vec::with_capacity(cgrs.len());
        for og in cgrs {
            if og.km_broken {
                return Ok(());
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
        if let Some(wire) = splice_key_marks_bytes(nkey_cols, key_bytes, &key_los, &key_his, exact)
        {
            // SAFETY: allocates wire copy in PG MemoryContext.
            unsafe {
                *out_ptr = pg_dup_slice(&wire)?;
                *len_out = wire.len() as u64;
            }
        }
        Ok(())
    })
}

/// Complete `sift_hybrid_splice_skip_index` reading `CSiftHybridIn` + `CSiftHybridOutGran` directly.
///
/// # Safety
/// All arrays match declared counts; output pointers writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_hyb_splice_skip_full(
    in_parts: *const CSiftHybridIn,
    nparts: c_int,
    dominant: c_int,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    ncols: c_int,
    dicts: *const *const CDictEnc,
    code_maps: *const *const u32,
    map_ns: *const u32,
    skip_decl: *const u8,
    off_max: u64,
    auto_cap: u64,
    exp_cap: u64,
    out_ptr: *mut *mut u8,
    out_len: *mut u64,
    status_out: *mut c_int,
    bad_part_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_ptr.is_null() || out_len.is_null() || status_out.is_null() || bad_part_out.is_null()
        {
            return Err(invalid_err("null splice_skip_full arg"));
        }
        let np = nparts.max(0) as usize;
        let nc = ncols.max(0) as usize;
        // SAFETY: input arrays match declared counts.
        let cins = unsafe { opt_slice(in_parts, np) };
        // SAFETY: `grans` holds `ng` entries.
        let cgrs = unsafe { opt_slice(grans, ng as usize) };
        // SAFETY: `dicts` holds `nc` pointers.
        let cdicts = unsafe { opt_slice(dicts, nc) };
        // SAFETY: `code_maps` and `map_ns` hold `np * nc` entries.
        let cmaps = unsafe { opt_slice(code_maps, np * nc) };
        // SAFETY: `map_ns` holds `np * nc` entries.
        let mns = unsafe { opt_slice(map_ns, np * nc) };
        let decl = if skip_decl.is_null() {
            None
        } else {
            // SAFETY: `skip_decl` holds `nc` bytes.
            Some(unsafe { opt_slice(skip_decl, nc) })
        };
        let ips: Vec<SkipInPart<'_>> = cins
            .iter()
            .map(|h| SkipInPart {
                skip_blob: if h.skip_blob.is_null() {
                    &[]
                } else {
                    // SAFETY: `skip_blob` holds `skip_len` bytes.
                    unsafe { opt_slice(h.skip_blob.cast::<u8>(), h.skip_len as usize) }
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
                    // SAFETY: `rew_skip_sec` holds `rew_skip_len` bytes.
                    unsafe { opt_slice(og.rew_skip_sec.cast::<u8>(), og.rew_skip_len as usize) }
                },
            })
            .collect();
        let dict_lens: Vec<Option<u32>> = cdicts
            .iter()
            // SAFETY: non-null `CDictEnc` has `n`.
            .map(|&p| (!p.is_null()).then(|| unsafe { (*p).n }))
            .collect();
        let maps: Vec<&[u32]> = (0..np * nc)
            .map(|k| {
                if !cmaps[k].is_null() && mns[k] > 0 {
                    // SAFETY: `cmaps[k]` holds `mns[k]` entries.
                    unsafe { opt_slice(cmaps[k], mns[k] as usize) }
                } else {
                    &[]
                }
            })
            .collect();

        match splice_skip_index_section(
            &ips,
            dominant as usize,
            &ogs,
            nc,
            &dict_lens,
            &maps,
            decl,
            off_max,
            auto_cap,
            exp_cap,
        ) {
            Ok(Some(wire)) => {
                // SAFETY: allocates copy in PG MemoryContext.
                unsafe {
                    *out_ptr = pg_dup_slice(&wire)?;
                    *out_len = wire.len() as u64;
                    *status_out = 1;
                }
            }
            Ok(None) => {
                // SAFETY: `status_out` non-null.
                unsafe { *status_out = 0 };
            }
            Err(e) => {
                // SAFETY: output pointers non-null.
                unsafe {
                    *status_out = match e.kind {
                        1 => 2,
                        2 => 3,
                        _ => 4,
                    };
                    *bad_part_out = e.part_idx as c_int;
                }
            }
        }
        Ok(())
    })
}

/// Complete `sift_hybrid_splice_col_stats` reading `CSiftHybridIn` + `CSiftHybridOutGran` directly.
///
/// # Safety
/// All arrays match declared counts; `out_ptr` and `len_out` writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_hyb_splice_col_stats_full(
    in_parts: *const CSiftHybridIn,
    ngens: c_int,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    ncols: u16,
    dicts: *const *const CDictEnc,
    out_ptr: *mut *mut u8,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_ptr.is_null() || len_out.is_null() {
            return Err(invalid_err("null splice_col_stats_full out"));
        }
        let np = ngens.max(0) as usize;
        let nc = usize::from(ncols);
        // SAFETY: input arrays match declared counts.
        let cins = unsafe { opt_slice(in_parts, np) };
        // SAFETY: `grans` holds `ng` entries.
        let cgrs = unsafe { opt_slice(grans, ng as usize) };
        // SAFETY: `dicts` holds `nc` pointers.
        let cdicts = unsafe { opt_slice(dicts, nc) };

        let mut b = HybColStatsBuilder::new(nc, ng);
        let mut pass_g = vec![0u32; np];

        for og in cgrs {
            b.add_rows(u64::from(og.gd.nrows));
            if og.is_pass {
                let sp = usize::from(og.src_part);
                pass_g[sp] += 1;
                let hin = &cins[sp];
                // SAFETY: `hin.zones` holds `nc * hin.ngranules` entries.
                let zslice =
                    unsafe { opt_slice(hin.zones, nc.saturating_mul(hin.ngranules as usize)) };
                let in_ng = hin.ngranules as usize;
                let sg = og.src_g as usize;
                for c in 0..nc {
                    let z = &zslice[c * in_ng + sg];
                    let nn = u64::from(u32::from_le_bytes([z[16], z[17], z[18], z[19]]));
                    b.add_pass_nulls(c, nn);
                }
            } else {
                // SAFETY: `og.zones` holds `nc` entries.
                let zslice = unsafe { opt_slice(og.zones.cast::<ZoneRaw>(), nc) };
                // SAFETY: `og.rec` holds `16 + (nc + 1) * 16` header bytes.
                let gh = unsafe { opt_slice(og.rec.cast::<u8>(), 16 + (nc + 1) * 16) };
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

        // SAFETY: zero-init `SiftMStatsNdv` sketch accumulators per column.
        let mut mndv: Vec<SiftMStatsNdv> =
            (0..nc).map(|_| unsafe { core::mem::zeroed() }).collect();
        let mut has_mndv = vec![false; nc];
        for (p, hin) in cins.iter().enumerate() {
            if pass_g[p] == 0 || hin.cs_blob.is_null() || hin.ngranules == 0 {
                continue;
            }
            // SAFETY: zero-init `SiftColStatsC`.
            let mut cs: SiftColStatsC = unsafe { core::mem::zeroed() };
            // SAFETY: pure Rust parser in `f2_storage::stats`.
            if !unsafe {
                sift_col_stats_open(hin.cs_blob, hin.cs_len, ncols, hin.ngranules, &mut cs)
            }
            .is_null()
            {
                continue;
            }
            for c in 0..nc {
                // SAFETY: pure Rust accessor.
                let st = unsafe { sift_col_stats_get(&cs, c as i32) };
                let pstat = PassPartColStat {
                    total_bytes: st.total_bytes,
                    est_ndv: st.est_ndv,
                    dominant_enc: st.dominant_enc,
                    chunks: st.chunks,
                };
                b.merge_pass_part_col(c, &pstat, pass_g[p], hin.ngranules);
            }
            if !hin.ms_blob.is_null() {
                let mut ms = SiftMStatsC::zeroed();
                // SAFETY: pure Rust parser in `f2_storage::mstats`.
                if unsafe {
                    sift_mstats_open(hin.ms_blob, hin.ms_len, ncols, hin.ngranules, &mut ms)
                }
                .is_null()
                {
                    for c in 0..nc {
                        // SAFETY: zero-init sketch.
                        let mut s: SiftMStatsNdv = unsafe { core::mem::zeroed() };
                        // SAFETY: pure Rust sketch read + merge.
                        if unsafe { sift_mstats_col_ndv(&ms, c as i32, &mut s) } {
                            // SAFETY: pure Rust merge.
                            unsafe { sift_mstats_ndv_merge(&mut mndv[c], &s) };
                            has_mndv[c] = true;
                        }
                    }
                }
            }
        }

        for c in 0..nc {
            if has_mndv[c] {
                // SAFETY: pure Rust estimator.
                let est = unsafe { sift_mstats_ndv_estimate(&mndv[c]) };
                b.raise_ndv(c, est);
            }
        }
        let dict_n: Vec<Option<u32>> = cdicts
            .iter()
            // SAFETY: non-null `CDictEnc` has `n`.
            .map(|&p| (!p.is_null()).then(|| unsafe { (*p).n }))
            .collect();
        let wire = b.finish(&dict_n);
        // SAFETY: allocates copy in PG MemoryContext.
        let ptr = unsafe { pg_alloc(ptr::null_mut(), wire.len().max(1), false) }.cast::<u8>();
        if ptr.is_null() {
            return Err(oom_err());
        }
        // SAFETY: copies `wire` into allocated buffer.
        unsafe {
            ptr::copy_nonoverlapping(wire.as_ptr(), ptr, wire.len());
            *out_ptr = ptr;
            *len_out = wire.len() as u64;
        }
        Ok(())
    })
}

/// Combined aux-budget + section wiring (`SEC_KEY_MARKS`, `SEC_COL_STATS`, `SEC_MERGEABLE_STATS`,
/// `SEC_SKIP_INDEX`, `SEC_GRANULE_SOURCE_GENS`/`SEC_COMPACT_SOURCE_GENS`) for `emit_subpart`
/// (`hybrid_write.c`).
///
/// # Safety
/// All arrays and pointers match `hybrid_write.c` caller invariants.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_hyb_emit_aux_secs(
    in_parts: *const CSiftHybridIn,
    ngens: c_int,
    dominant: c_int,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    nrows: u64,
    ncols: u16,
    km_spec: *const c_void,
    nkey_cols: u8,
    key_bytes: u8,
    dicts: *const *const CDictEnc,
    code_maps: *const *const u32,
    map_ns: *const u32,
    skip_decl: *const u8,
    off_max: u64,
    gtotal_plus_dict: u64,
    fixed_inline: u64,
    has_fold: bool,
    all_concat: bool,
    secs: *mut CCrcSecInput,
    nsec_inout: *mut c_int,
    ext_flags_inout: *mut u8,
    skip_status_out: *mut c_int,
    skip_bad_part_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if secs.is_null()
            || nsec_inout.is_null()
            || ext_flags_inout.is_null()
            || skip_status_out.is_null()
            || skip_bad_part_out.is_null()
        {
            return Err(invalid_err("null emit_aux_secs arg"));
        }
        // SAFETY: `skip_status_out` non-null.
        unsafe { *skip_status_out = 0 };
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
        // SAFETY: pure Rust aux budget init (`level = 2`).
        unsafe {
            sift_aux_begin(
                &mut aux,
                gtotal_plus_dict,
                gtotal_plus_dict,
                fixed_inline,
                nr32,
                ng,
                2,
            )
        };

        // 1) SEC_KEY_MARKS
        let (mut marks_ptr, mut marks_len) = (ptr::null_mut::<u8>(), 0u64);
        let mut eb = SiftErrBuf::default();
        let check_st = |st: SiftStatus, eb: &SiftErrBuf| {
            if st == SiftStatus::Ok {
                Ok(())
            } else {
                Err(err_from_buf(st, eb))
            }
        };
        // SAFETY: calls our Rust splice_marks helper.
        let st = unsafe {
            sift_rs_hyb_splice_marks_full(
                nkey_cols,
                key_bytes,
                in_parts,
                ngens,
                grans,
                ng,
                &mut marks_ptr,
                &mut marks_len,
                &mut eb,
            )
        };
        check_st(st, &eb)?;
        if !marks_ptr.is_null() {
            // SAFETY: pure Rust key-marks verifier in `f2_storage::key_marks`.
            let checked =
                unsafe { sift_key_marks_sound(marks_ptr.cast(), marks_len, km_spec.cast(), ng) };
            if !checked.is_null() {
                // SAFETY: pure Rust marks aux byte calculation + budget charge.
                let aux_b = unsafe { sift_key_marks_aux_bytes(checked, marks_len) };
                // SAFETY: `aux` is valid; checks aux budget for key marks.
                if unsafe { sift_aux_marks(&mut aux, aux_b) } {
                    // SAFETY: appends `SEC_KEY_MARKS` and sets `SIFT_PART_EXT_KEY_MARKS` (1 << 1).
                    unsafe {
                        push_sec(
                            secs,
                            nsec_inout,
                            SiftSectionTag::SecKeyMarks as u16,
                            checked,
                            marks_len,
                        );
                        *ext_flags_inout |= 1 << 1;
                    }
                }
            }
        }

        // 2) SEC_COL_STATS
        let (mut stats_ptr, mut stats_len) = (ptr::null_mut::<u8>(), 0u64);
        // SAFETY: calls our Rust splice_col_stats helper.
        let st = unsafe {
            sift_rs_hyb_splice_col_stats_full(
                in_parts,
                ngens,
                grans,
                ng,
                ncols,
                dicts,
                &mut stats_ptr,
                &mut stats_len,
                &mut eb,
            )
        };
        check_st(st, &eb)?;
        // SAFETY: `aux` is valid; checks aux budget for column stats.
        if !stats_ptr.is_null() && unsafe { sift_aux_col_stats(&mut aux, stats_len) } {
            // SAFETY: appends `SEC_COL_STATS` and sets `SIFT_PART_EXT_COL_STATS` (1 << 2).
            unsafe {
                push_sec(
                    secs,
                    nsec_inout,
                    SiftSectionTag::SecColStats as u16,
                    stats_ptr.cast(),
                    stats_len,
                );
                *ext_flags_inout |= 1 << 2;
            }
        }

        // 3) SEC_MERGEABLE_STATS
        let np = ngens.max(0) as usize;
        // SAFETY: `in_parts` holds `np` entries.
        let cins = unsafe { opt_slice(in_parts, np) };
        if np > 0 && cins.iter().all(|h| !h.ms_blob.is_null()) {
            let blobs: Vec<*const c_void> = cins.iter().map(|h| h.ms_blob.cast_const()).collect();
            let lens: Vec<u64> = cins.iter().map(|h| h.ms_len).collect();
            let mut mlen = 0u64;
            // SAFETY: pure Rust mstats merge.
            let merged =
                unsafe { sift_mstats_merge(blobs.as_ptr(), lens.as_ptr(), np as c_int, &mut mlen) };
            if !merged.is_null() && mlen >= 24 {
                // SAFETY: patches `ngranules` and `total_rows` and appends `SEC_MERGEABLE_STATS`.
                unsafe {
                    let b = merged.cast::<u8>();
                    ptr::copy_nonoverlapping(ng.to_le_bytes().as_ptr(), b.add(8), 4);
                    ptr::copy_nonoverlapping(nrows.to_le_bytes().as_ptr(), b.add(16), 8);
                    push_sec(
                        secs,
                        nsec_inout,
                        SiftSectionTag::SecMergeableStats as u16,
                        merged,
                        mlen,
                    );
                }
            }
        }

        // 4) SEC_SKIP_INDEX
        // SAFETY: reads remaining skip budget from `aux`.
        let sbudget = unsafe { sift_aux_skip_budget(&aux) };
        let agg_cap = off_max.min(64 << 20);
        let auto_cap = sbudget.min(agg_cap);
        let exp_cap = sbudget.max(16 << 20).min(agg_cap).max(auto_cap);
        let mut swire: *mut u8 = ptr::null_mut();
        let mut swlen = 0u64;
        // SAFETY: calls our Rust splice_skip_full helper.
        let st = unsafe {
            sift_rs_hyb_splice_skip_full(
                in_parts,
                ngens,
                dominant,
                grans,
                ng,
                c_int::from(ncols),
                dicts,
                code_maps,
                map_ns,
                skip_decl,
                off_max,
                auto_cap,
                exp_cap,
                &mut swire,
                &mut swlen,
                skip_status_out,
                skip_bad_part_out,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: checks `*skip_status_out`.
        if unsafe { *skip_status_out } == 1 && !swire.is_null() {
            // SAFETY: charges skip bytes and appends `SEC_SKIP_INDEX`.
            unsafe {
                let _ = sift_aux_charge(&mut aux, swlen);
                push_sec(
                    secs,
                    nsec_inout,
                    SiftSectionTag::SecSkipIndex as u16,
                    swire.cast(),
                    swlen,
                );
            }
        }

        // 5) SEC_GRANULE_SOURCE_GENS / SEC_COMPACT_SOURCE_GENS
        if !has_fold && np > 0 {
            let total: u64 = cins.iter().map(|h| h.d.nrows).sum();
            if nrows == total {
                let gens: Vec<u64> = cins.iter().map(|h| h.d.part_gen).collect();
                // SAFETY: duplicates `gens` in PG MemoryContext and appends section.
                let gptr = unsafe { pg_dup_slice(&gens)? };
                let tag = if all_concat {
                    SEC_GRANULE_SOURCE_GENS
                } else {
                    SEC_COMPACT_SOURCE_GENS
                };
                // SAFETY: appends source gens section.
                unsafe {
                    push_sec(secs, nsec_inout, tag, gptr.cast(), (gens.len() * 8) as u64);
                }
            }
        }
        Ok(())
    })
}
