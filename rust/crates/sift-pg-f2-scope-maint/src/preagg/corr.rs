use super::distinct::SiftDictEnc;
use super::format_24_ext_write_allowed;
use super::meta::SiftPreaggFamilyMeta;
use super::ops::SiftPartDictC;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::host_alloc_bytes;
use crate::preagg::api::abi::CPreaggIndexSpec;
use crate::preagg::derived::abi::SiftDerivedLinkHeader;
use crate::shared::{CSiftTransformPreaggCorrs, SiftPreaggCubeDesc};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_preagg::corr_apply::{
    ApplyCorrectionsSectionArgs, ContribPatchPart, CorrFilter, CorrRecord,
    apply_corrections_section, patch_contrib_sections, synopsis_cube_wire_size,
};
use sift_f2_preagg::delta::subtract_cell;
use sift_f2_preagg::merge::merge_cell;
use sift_f2_preagg::wire::{PreaggCell, SIFT_PREAGG_MAX_CUBES, WireLayout};
use sift_pg_base::pg::frame::global as pg_global;
/// C-ABI mirror of `SiftTransformCorrection` in `src/col/f2/journal.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftTransformCorrectionC {
    pub consumer_identity: u64,
    pub source_gen: u64,
    pub src_granule: u32,
    pub dst_idx: u32,
    pub dst_granule: u32,
    pub kind: u16,
    pub flags: u16,
    pub payload_off: u32,
    pub payload_len: u32,
}
const _: () = assert!(size_of::<SiftTransformCorrectionC>() == 40);
/// C-ABI mirror of `SiftPreaggCorrFilter` in `src/col/f2/journal.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggCorrFilterC {
    pub src_gen: u64,
    pub gran_lo: u32,
    pub gran_hi: u32,
    pub out_base: u32,
    pub apply_dv: bool,
    pub apply_cd: bool,
    pub reject_dv: bool,
    pub _pad0: u8,
}
const _: () = assert!(size_of::<SiftPreaggCorrFilterC>() == 24);
impl From<&SiftTransformCorrectionC> for CorrRecord {
    fn from(c: &SiftTransformCorrectionC) -> Self {
        Self {
            source_gen: c.source_gen,
            src_granule: c.src_granule,
            kind: c.kind,
            flags: c.flags,
            payload_off: c.payload_off,
            payload_len: c.payload_len,
        }
    }
}
impl From<&SiftPreaggCorrFilterC> for CorrFilter {
    fn from(f: &SiftPreaggCorrFilterC) -> Self {
        Self {
            src_gen: f.src_gen,
            gran_lo: f.gran_lo,
            gran_hi: f.gran_hi,
            out_base: f.out_base,
            apply_dv: f.apply_dv,
            apply_cd: f.apply_cd,
            reject_dv: f.reject_dv,
        }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftContribPatchInputC {
    pub sec_data: *const u8,
    pub sec_len: u64,
    pub dicts: *const *const SiftPartDictC,
    pub ndicts: c_int,
}
/// C-ABI mirror of `SiftPreaggCostSynopsisHdr` in `src/col/f2/journal.h` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggCostSynopsisHdrC {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub flags: u32,
    pub crc32c: u32,
    pub derived_link_gen: u64,
    pub derived_link_blk: u32,
    pub nderived_links: u32,
    pub link_hdr: SiftDerivedLinkHeader,
    pub sample_part_bytes: u64,
    pub fm_total_stream_bytes: u64,
    pub fm_grain: u8,
    pub pad0: u8,
    pub fm_ncond_preds: u16,
    pub fm_flags: u32,
}
const _: () = assert!(size_of::<SiftPreaggCostSynopsisHdrC>() == 104);
use crate::f2::consts::{SIFT_PSYN_HAS_FAMILY_META, SIFT_PSYN_IS_GLOBAL};
/// C-ABI mirror of `SiftPreaggCostSynopsisCube` in `src/col/f2/journal.h` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggCostSynopsisCubeC {
    pub cube_bytes: u64,
    pub cube_cells: u64,
    pub fm_cell_count: u64,
    pub fm_stream_bytes: u64,
    pub fm_block_count: u32,
    pub fm_ndims: u8,
    pub fm_nmeasures: u8,
    pub fm_ncond_streams: u16,
    pub soa_blocks: u32,
    pub lead_keys: u32,
    pub fm_elem_count: u64,
    pub fm_member_row_count: u64,
}
const _: () = assert!(size_of::<SiftPreaggCostSynopsisCubeC>() == 64);
/// C-ABI mirror of `SiftPreaggCostSynopsis` in `src/col/f2/journal.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggCostSynopsisC {
    pub hdr: SiftPreaggCostSynopsisHdrC,
    pub cube: [SiftPreaggCostSynopsisCubeC; SIFT_PREAGG_MAX_CUBES],
}
unsafe fn extract_dict_enc_tables<'a>(
    dicts: *const *const SiftDictEnc,
    ncols: usize,
) -> Vec<Option<Vec<&'a [u8]>>> {
    unsafe {
        if dicts.is_null() || ncols == 0 {
            return Vec::new();
        }
        let ptrs = opt_slice(dicts, ncols);
        let mut out = Vec::with_capacity(ncols);
        for &dp in ptrs {
            let Some(d) = dp.as_ref() else {
                out.push(None);
                continue;
            };
            let n = d.n as usize;
            let (ps, ls) = (
                opt_slice(d.p.cast_const(), n),
                opt_slice(d.len.cast_const(), n),
            );
            let mut entries = Vec::with_capacity(n);
            for i in 0..n {
                entries.push(opt_slice(ps[i].cast::<u8>(), ls[i] as usize));
            }
            out.push(Some(entries));
        }
        out
    }
}
unsafe fn extract_part_dict_tables<'a>(
    dicts: *const *const SiftPartDictC,
    ndicts: usize,
) -> Vec<Option<Vec<&'a [u8]>>> {
    unsafe {
        if dicts.is_null() || ndicts == 0 {
            return Vec::new();
        }
        let ptrs = opt_slice(dicts, ndicts);
        let mut out = Vec::with_capacity(ndicts);
        for &dp in ptrs {
            let Some(d) = dp.as_ref() else {
                out.push(None);
                continue;
            };
            let n = d.n as usize;
            if n == 0 || d.off.is_null() {
                out.push(Some(Vec::new()));
                continue;
            }
            let entries = {
                let offs = opt_slice(d.off.cast_const(), n + 1);
                let bytes = opt_slice(d.bytes.cast::<u8>().cast_const(), offs[n] as usize);
                let mut v = Vec::with_capacity(n);
                for i in 0..n {
                    let s = (offs[i] as usize).min(bytes.len());
                    let e = (offs[i + 1] as usize).min(bytes.len());
                    v.push(&bytes[s..e]);
                }
                v
            };
            out.push(Some(entries));
        }
        out
    }
}
fn copy_vec_to_host(bytes: &[u8]) -> *mut c_void {
    if bytes.is_empty() {
        return ptr::null_mut();
    }
    unsafe {
        let p = host_alloc_bytes(bytes.len(), false);
        if !p.is_null() {
            sift_pg_base::guard::write_slice(p, bytes.as_ref());
        }
        p.cast()
    }
}
pub(crate) struct SiftPreaggApplyCorrectionsArgs<'a0, 'a1> {
    pub(crate) _index: *mut sift_abi::HostRel,
    pub(crate) spec: *const CPreaggIndexSpec,
    pub(crate) pa_data: *const c_void,
    pub(crate) pa_len: u64,
    pub(crate) dicts: *const *const SiftDictEnc,
    pub(crate) ncols: c_int,
    pub(crate) ngranules: u32,
    pub(crate) by_granule: bool,
    pub(crate) corrs: *const CSiftTransformPreaggCorrs,
    pub(crate) filters: *const SiftPreaggCorrFilterC,
    pub(crate) nfilters: c_int,
    pub(crate) out_data: &'a0 mut *mut c_void,
    pub(crate) out_len: &'a1 mut u64,
}
pub(crate) unsafe fn sift_preagg_apply_corrections(
    SiftPreaggApplyCorrectionsArgs {
        _index,
        spec,
        pa_data,
        pa_len,
        dicts,
        ncols,
        ngranules,
        by_granule,
        corrs,
        filters,
        nfilters,
        out_data,
        out_len,
    }: SiftPreaggApplyCorrectionsArgs<'_, '_>,
) -> bool {
    unsafe {
        let group_leaf: c_int = {
            let s = spec.cast::<super::api::abi::CPreaggIndexSpec>();
            if s.is_null() || !(*s).predicate.is_null() {
                return false;
            }
            (*s).group_leaf
        };
        if pa_data.is_null() || pa_len == 0 || corrs.is_null() {
            return false;
        }
        let cr = &*corrs;
        if !cr.complete {
            return false;
        }
        let mut ok = false;
        pg_global::result(|| {
            sift_rs_preagg_apply_corrections(SiftRsPreaggApplyCorrectionsArgs {
                pa_data: opt_slice(pa_data.cast::<u8>(), pa_len as usize),
                group_leaf,
                dicts,
                ncols,
                ngranules,
                by_granule,
                corrs: opt_slice(
                    cr.corrs.cast::<SiftTransformCorrectionC>(),
                    cr.ncorrs as usize,
                ),
                payload: opt_slice(cr.payload, cr.payload_bytes as usize),
                filters: opt_slice(filters, nfilters.max(0) as usize),
                out_data,
                out_len,
                out_ok: &mut ok,
            })
        });
        ok
    }
}
pub(crate) struct SiftRsPreaggApplyCorrectionsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) pa_data: &'a0 [u8],
    pub(crate) group_leaf: c_int,
    pub(crate) dicts: *const *const SiftDictEnc,
    pub(crate) ncols: c_int,
    pub(crate) ngranules: u32,
    pub(crate) by_granule: bool,
    pub(crate) corrs: &'a1 [SiftTransformCorrectionC],
    pub(crate) payload: &'a2 [u8],
    pub(crate) filters: &'a3 [SiftPreaggCorrFilterC],
    pub(crate) out_data: &'a4 mut *mut c_void,
    pub(crate) out_len: &'a5 mut u64,
    pub(crate) out_ok: &'a6 mut bool,
}
pub(crate) unsafe fn sift_rs_preagg_apply_corrections(
    SiftRsPreaggApplyCorrectionsArgs {
        pa_data,
        group_leaf,
        dicts,
        ncols,
        ngranules,
        by_granule,
        corrs,
        payload,
        filters,
        out_data,
        out_len,
        out_ok,
    }: SiftRsPreaggApplyCorrectionsArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (pa_sl, corr_sl, pay_sl, flt_sl, od, ol, ok_p) = (
            pa_data,
            corrs,
            payload,
            filters,
            &mut *out_data,
            &mut *out_len,
            &mut *out_ok,
        );
        *od = ptr::null_mut();
        *ol = 0;
        *ok_p = false;
        let safe_dicts = extract_dict_enc_tables(dicts, ncols.max(0) as usize);
        let safe_corrs: Vec<CorrRecord> = corr_sl.iter().map(CorrRecord::from).collect();
        let safe_filters: Vec<CorrFilter> = flt_sl.iter().map(CorrFilter::from).collect();
        if let Some(sec) = apply_corrections_section(ApplyCorrectionsSectionArgs {
            pa_data: pa_sl,
            group_leaf,
            dicts: &safe_dicts,
            ngranules,
            by_granule,
            corrs: &safe_corrs,
            payload: pay_sl,
            filters: &safe_filters,
            allow_seek: format_24_ext_write_allowed(),
        }) {
            let p = copy_vec_to_host(&sec);
            if !p.is_null() {
                *od = p;
                *ol = sec.len() as u64;
                *ok_p = true;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_preagg_contrib_patch_sections(
    prior: &SiftContribPatchInputC,
    added: &[SiftContribPatchInputC],

    retired: &[SiftContribPatchInputC],

    out_data: &mut *mut c_void,
    out_len: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (pr_ref, add_sl, ret_sl, od, ol) =
            (&*prior, added, retired, &mut *out_data, &mut *out_len);
        *od = ptr::null_mut();
        *ol = 0;
        let to_part = |inp: &SiftContribPatchInputC| -> ContribPatchPart<'_> {
            ContribPatchPart {
                sec_bytes: opt_slice(inp.sec_data, inp.sec_len as usize),
                dicts: extract_part_dict_tables(inp.dicts, inp.ndicts.max(0) as usize),
            }
        };
        let safe_prior = to_part(pr_ref);
        let safe_added: Vec<ContribPatchPart<'_>> = add_sl.iter().map(to_part).collect();
        let safe_retired: Vec<ContribPatchPart<'_>> = ret_sl.iter().map(to_part).collect();
        if let Some(sec) = patch_contrib_sections(
            &safe_prior,
            &safe_added,
            &safe_retired,
            format_24_ext_write_allowed(),
        ) {
            let p = copy_vec_to_host(&sec);
            if !p.is_null() {
                *od = p;
                *ol = sec.len() as u64;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_preagg_combine_cell(
    cd: &SiftPreaggCubeDesc,
    dst: *mut u8,
    src: *const u8,
    subtract: bool,
    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (c_cd, ok_p) = (cd, &mut *out_ok);
        let csize = c_cd.cell_size();
        let (dst_sl, src_sl) = (opt_slice_mut(dst, csize), opt_slice(src, csize));
        let mut dst_cell = PreaggCell::decode_aos(c_cd, WireLayout::LegacyRc8, dst_sl)?;
        let src_cell = PreaggCell::decode_aos(c_cd, WireLayout::LegacyRc8, src_sl)?;
        let ok = if subtract {
            subtract_cell(c_cd, &mut dst_cell, &src_cell)
        } else {
            merge_cell(c_cd, &mut dst_cell, &src_cell)
        };
        if ok {
            let mut enc = Vec::with_capacity(csize);
            dst_cell.encode_aos_into(c_cd, WireLayout::LegacyRc8, &mut enc);
            if enc.len() != csize {
                *ok_p = false;
                return Ok(());
            }
            dst_sl.copy_from_slice(&enc);
        }
        *ok_p = ok;
        Ok(())
    }
}
pub(crate) fn sift_rs_preagg_synopsis_cube_wire_size(
    version: u16,
    ncubes: u16,
    tail_len: usize,
    out_sz: &mut usize,
) -> Result<(), sift_host::SiftError> {
    *out_sz = synopsis_cube_wire_size(
        version,
        ncubes,
        tail_len,
        size_of::<SiftPreaggCostSynopsisHdrC>(),
        40,
        48,
        size_of::<SiftPreaggCostSynopsisCubeC>(),
    );
    Ok(())
}
pub(crate) unsafe fn sift_rs_preagg_synopsis_to_family_meta(
    syn: *const SiftPreaggCostSynopsisC,
    out: *mut SiftPreaggFamilyMeta,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let out_ref = {
            ptr::write_bytes(out, 0, 1);
            &mut *out
        };
        let Some(s) = syn.as_ref() else {
            return Ok(());
        };
        use crate::f2::consts::SIFT_PAG_FAMILY_META_MAGIC;
        use crate::f2::consts::SIFT_PAG_FAMILY_META_VERSION;
        if (s.hdr.flags & SIFT_PSYN_HAS_FAMILY_META) == 0
            || s.hdr.ncubes == 0
            || usize::from(s.hdr.ncubes) > SIFT_PREAGG_MAX_CUBES
        {
            return Ok(());
        }
        out_ref.hdr.magic = SIFT_PAG_FAMILY_META_MAGIC;
        out_ref.hdr.version = SIFT_PAG_FAMILY_META_VERSION;
        out_ref.hdr.ncubes = s.hdr.ncubes;
        out_ref.hdr.grain = s.hdr.fm_grain;
        out_ref.hdr.ncond_preds = s.hdr.fm_ncond_preds;
        out_ref.hdr.flags = s.hdr.fm_flags;
        out_ref.hdr.total_stream_bytes = s.hdr.fm_total_stream_bytes;
        for k in 0..usize::from(s.hdr.ncubes) {
            let sc = &s.cube[k];
            let dc = &mut out_ref.cube[k];
            dc.cube_idx = k as u8;
            dc.ndims = sc.fm_ndims;
            dc.nmeasures = sc.fm_nmeasures;
            dc.ncond_streams = sc.fm_ncond_streams;
            dc.cell_count = sc.fm_cell_count;
            dc.elem_count = sc.fm_elem_count;
            dc.member_row_count = sc.fm_member_row_count;
            dc.stream_bytes = sc.fm_stream_bytes;
            dc.block_count = sc.fm_block_count;
        }
        Ok(())
    }
}
pub fn sift_rs_preagg_synopsis_from_family_meta(
    fm: &SiftPreaggFamilyMeta,
    is_global: bool,
    syn: &mut SiftPreaggCostSynopsisC,
) -> Result<(), sift_host::SiftError> {
    let (fm, out) = (&*fm, syn);
    let ncubes = fm.hdr.ncubes;
    if ncubes == 0 || usize::from(ncubes) > SIFT_PREAGG_MAX_CUBES {
        return Ok(());
    }
    if out.hdr.ncubes == 0 {
        out.hdr.ncubes = ncubes;
    }
    if ncubes != out.hdr.ncubes {
        return Ok(());
    }
    out.hdr.flags |= SIFT_PSYN_HAS_FAMILY_META;
    if is_global {
        out.hdr.flags |= SIFT_PSYN_IS_GLOBAL;
    }
    out.hdr.fm_total_stream_bytes = fm.hdr.total_stream_bytes;
    out.hdr.fm_grain = fm.hdr.grain;
    out.hdr.fm_ncond_preds = fm.hdr.ncond_preds;
    out.hdr.fm_flags = fm.hdr.flags;
    for (dc, sc) in out.cube.iter_mut().zip(&fm.cube).take(usize::from(ncubes)) {
        dc.fm_cell_count = sc.cell_count;
        dc.fm_elem_count = sc.elem_count;
        dc.fm_member_row_count = sc.member_row_count;
        dc.fm_stream_bytes = sc.stream_bytes;
        dc.fm_block_count = sc.block_count;
        dc.fm_ndims = sc.ndims;
        dc.fm_nmeasures = sc.nmeasures;
        dc.fm_ncond_streams = sc.ncond_streams;
    }
    Ok(())
}

sift_pg_base::from_zeros!(SiftPreaggCostSynopsisC);
