//! `ffi_guard!`-protected C-ABI exports backing:
//! - `src/col/f2/preagg/corr_apply.c` (entire `sift_preagg_apply_corrections`)
//! - `src/col/f2/preagg/contrib_patch.c` (`sift_preagg_contrib_patch_parts`)
//! - `src/col/f2/preagg/cost_synopsis.c` (`sift_preagg_cost_synopsis_decode`, `to_family_meta`)
//! - `src/col/f2/preagg/merge.c` (`sift_preagg_cell_merge`, `sift_preagg_cell_subtract`)

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::corr_apply::{
    ContribPatchPart, CorrFilter, CorrRecord, apply_corrections_section, patch_contrib_sections,
    synopsis_cube_wire_size,
};
use sift_f2_preagg::delta::subtract_cell;
use sift_f2_preagg::merge::merge_cell;
use sift_f2_preagg::wire::{PreaggCell, SIFT_PREAGG_MAX_CUBES, WireLayout};

use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use crate::f2d_storage_ffi::xform_ops_ffi::CSiftTransformPreaggCorrs;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::derived_abi::SiftDerivedLinkHeader;
use super::format_24_ext_write_allowed;
use super::preagg_distinct::SiftDictEnc;
use super::preagg_meta::SiftPreaggFamilyMeta;
use super::preagg_ops::SiftPartDictC;

/// C-ABI mirror of `SiftTransformCorrection` in `src/col/f2/compact/transform_log.h` (40 bytes).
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

/// C-ABI mirror of `SiftPreaggCorrFilter` in `src/col/f2/preagg/am.h`.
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

/// C-ABI input bundle for one part in `sift_rs_preagg_contrib_patch_sections`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftContribPatchInputC {
    pub sec_data: *const u8,
    pub sec_len: u64,
    pub dicts: *const *const SiftPartDictC,
    pub ndicts: c_int,
}

/// C-ABI mirror of `SiftPreaggCostSynopsisHdr` in `src/col/f2/preagg/cost_synopsis.h` (104 bytes).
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

const SIFT_PSYN_HAS_FAMILY_META: u32 = 1 << 1;
const SIFT_PSYN_IS_GLOBAL: u32 = 1 << 2;

/// C-ABI mirror of `SiftPreaggCostSynopsisCube` in `src/col/f2/preagg/cost_synopsis.h` (64 bytes).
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

/// C-ABI mirror of `SiftPreaggCostSynopsis` in `src/col/f2/preagg/cost_synopsis.h`.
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
    if dicts.is_null() || ncols == 0 {
        return Vec::new();
    }
    // SAFETY: `dicts` holds `ncols` nullable pointers to valid `SiftDictEnc`.
    let ptrs = unsafe { opt_slice(dicts, ncols) };
    let mut out = Vec::with_capacity(ncols);
    for &dp in ptrs {
        // SAFETY: each non-null `SiftDictEnc` holds `n` valid `(p[i], len[i])` entries.
        let Some(d) = (unsafe { dp.as_ref() }) else {
            out.push(None);
            continue;
        };
        let n = d.n as usize;
        // SAFETY: `d.p` and `d.len` cover `n` entries.
        let (ps, ls) = unsafe {
            (
                opt_slice(d.p.cast_const(), n),
                opt_slice(d.len.cast_const(), n),
            )
        };
        let mut entries = Vec::with_capacity(n);
        for i in 0..n {
            // SAFETY: `ps[i]` holds `ls[i]` readable bytes when non-null.
            entries.push(unsafe { opt_slice(ps[i].cast::<u8>(), ls[i] as usize) });
        }
        out.push(Some(entries));
    }
    out
}

unsafe fn extract_part_dict_tables<'a>(
    dicts: *const *const SiftPartDictC,
    ndicts: usize,
) -> Vec<Option<Vec<&'a [u8]>>> {
    if dicts.is_null() || ndicts == 0 {
        return Vec::new();
    }
    // SAFETY: `dicts` holds `ndicts` nullable `SiftPartDictC` pointers.
    let ptrs = unsafe { opt_slice(dicts, ndicts) };
    let mut out = Vec::with_capacity(ndicts);
    for &dp in ptrs {
        // SAFETY: each non-null `SiftPartDictC` holds valid `off[0..=n]` and `bytes`.
        let Some(d) = (unsafe { dp.as_ref() }) else {
            out.push(None);
            continue;
        };
        let n = d.n as usize;
        if n == 0 || d.off.is_null() {
            out.push(Some(Vec::new()));
            continue;
        }
        // SAFETY: `d.off` holds `n + 1` offsets and `d.bytes` covers `offs[n]` bytes.
        let entries = unsafe {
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

unsafe fn copy_vec_to_host(bytes: &[u8]) -> *mut c_void {
    if bytes.is_empty() {
        return ptr::null_mut();
    }
    // SAFETY: allocates in active PG memory context and copies `bytes`.
    unsafe {
        let p = host_alloc_bytes(bytes.len(), false);
        if !p.is_null() {
            ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        }
        p.cast::<c_void>()
    }
}

/// Direct C-ABI export replacing `src/col/f2/preagg/corr_apply.c` (`sift_preagg_apply_corrections`).
///
/// # Safety
/// All non-null pointers must be valid per `sift_preagg_apply_corrections` contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_preagg_apply_corrections(
    _index: *mut c_void,
    spec: *const c_void,
    pa_data: *const c_void,
    pa_len: u64,
    dicts: *const *const SiftDictEnc,
    ncols: c_int,
    ngranules: u32,
    by_granule: bool,
    corrs: *const CSiftTransformPreaggCorrs,
    filters: *const SiftPreaggCorrFilterC,
    nfilters: c_int,
    out_data: *mut *mut c_void,
    out_len: *mut u64,
) -> bool {
    // SAFETY: checks `spec != NULL && spec->predicate == NIL` without throwing.
    let group_leaf: c_int = unsafe {
        let s = spec.cast::<super::preagg_api::abi::CPreaggIndexSpec>();
        if s.is_null() || !(*s).predicate.is_null() {
            return false;
        }
        (*s).group_leaf
    };
    if pa_data.is_null() || pa_len == 0 || corrs.is_null() {
        return false;
    }
    // SAFETY: `corrs` is non-null and valid per caller contract.
    let cr = unsafe { &*corrs };
    if !cr.complete {
        return false;
    }
    let mut ok = false;
    // SAFETY: delegates to `sift_rs_preagg_apply_corrections` via `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_apply_corrections(
                pa_data.cast::<u8>(),
                pa_len,
                group_leaf,
                dicts,
                ncols,
                ngranules,
                by_granule,
                cr.corrs.cast::<SiftTransformCorrectionC>(),
                cr.ncorrs,
                cr.payload,
                cr.payload_bytes,
                filters,
                nfilters,
                out_data,
                out_len,
                &mut ok,
                eb,
            )
        });
    }
    ok
}

/// Applies Format 2.4 row-delta corrections directly to a `PAG2` section
/// (`sift_preagg_apply_corrections` in `src/col/f2/preagg/corr_apply.c`).
///
/// # Safety
/// All non-null pointers must cover their caller-supplied lengths; active PG memory context.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_preagg_apply_corrections(
    pa_data: *const u8,
    pa_len: u64,
    group_leaf: c_int,
    dicts: *const *const SiftDictEnc,
    ncols: c_int,
    ngranules: u32,
    by_granule: bool,
    corrs: *const SiftTransformCorrectionC,
    ncorrs: u32,
    payload: *const u8,
    payload_bytes: u32,
    filters: *const SiftPreaggCorrFilterC,
    nfilters: c_int,
    out_data: *mut *mut c_void,
    out_len: *mut u64,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: output pointers and input slices are valid per caller contract.
        let (pa_sl, corr_sl, pay_sl, flt_sl, od, ol, ok_p) = unsafe {
            (
                opt_slice(pa_data, pa_len as usize),
                opt_slice(corrs, ncorrs as usize),
                opt_slice(payload, payload_bytes as usize),
                opt_slice(filters, nfilters.max(0) as usize),
                &mut *out_data,
                &mut *out_len,
                &mut *out_ok,
            )
        };
        *od = ptr::null_mut();
        *ol = 0;
        *ok_p = false;
        // SAFETY: `dicts` covers `ncols` nullable pointers.
        let safe_dicts = unsafe { extract_dict_enc_tables(dicts, ncols.max(0) as usize) };
        let safe_corrs: Vec<CorrRecord> = corr_sl.iter().map(CorrRecord::from).collect();
        let safe_filters: Vec<CorrFilter> = flt_sl.iter().map(CorrFilter::from).collect();
        if let Some(sec) = apply_corrections_section(
            pa_sl,
            group_leaf,
            &safe_dicts,
            ngranules,
            by_granule,
            &safe_corrs,
            pay_sl,
            &safe_filters,
            format_24_ext_write_allowed(),
        ) {
            // SAFETY: active PG memory context.
            let p = unsafe { copy_vec_to_host(&sec) };
            if !p.is_null() {
                *od = p;
                *ol = sec.len() as u64;
                *ok_p = true;
            }
        }
        Ok(())
    })
}

/// Performs exact signed patching `(prior + added - retired)` of contrib `PAG2` sections
/// (`sift_preagg_contrib_patch_parts` in `src/col/f2/preagg/contrib_patch.c`).
///
/// # Safety
/// Input bundles cover their caller-supplied counts; active PG memory context.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_preagg_contrib_patch_sections(
    prior: *const SiftContribPatchInputC,
    added: *const SiftContribPatchInputC,
    nadded: c_int,
    retired: *const SiftContribPatchInputC,
    nretired: c_int,
    out_data: *mut *mut c_void,
    out_len: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: pointers and slices are valid per caller contract.
        let (pr_ref, add_sl, ret_sl, od, ol) = unsafe {
            (
                &*prior,
                opt_slice(added, nadded.max(0) as usize),
                opt_slice(retired, nretired.max(0) as usize),
                &mut *out_data,
                &mut *out_len,
            )
        };
        *od = ptr::null_mut();
        *ol = 0;
        let to_part = |inp: &SiftContribPatchInputC| -> ContribPatchPart<'_> {
            // SAFETY: `inp.sec_data` covers `inp.sec_len` bytes; `inp.dicts` covers `inp.ndicts`.
            unsafe {
                ContribPatchPart {
                    sec_bytes: opt_slice(inp.sec_data, inp.sec_len as usize),
                    dicts: extract_part_dict_tables(inp.dicts, inp.ndicts.max(0) as usize),
                }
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
            // SAFETY: active PG memory context.
            let p = unsafe { copy_vec_to_host(&sec) };
            if !p.is_null() {
                *od = p;
                *ol = sec.len() as u64;
            }
        }
        Ok(())
    })
}

/// Folds or subtracts one AoS cell into another (`sift_preagg_cell_merge` / `sift_preagg_cell_subtract`).
///
/// # Safety
/// `cd`, `dst`, `src`, `out_ok`, and `err` must be valid (`dst`/`src` cover `cd.cell_size()` bytes).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_combine_cell(
    cd: *const SiftPreaggCubeDesc,
    dst: *mut u8,
    src: *const u8,
    subtract: bool,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `cd`, `dst`, `src`, `out_ok` are valid per caller contract.
        let (c_cd, ok_p) = unsafe { (&*cd, &mut *out_ok) };
        let r_cd = c_cd.to_rust();
        let csize = r_cd.cell_size();
        // SAFETY: `dst` and `src` each cover `csize` valid cell bytes.
        let (dst_sl, src_sl) = unsafe { (opt_slice_mut(dst, csize), opt_slice(src, csize)) };
        let mut dst_cell = PreaggCell::decode_aos(&r_cd, WireLayout::LegacyRc8, dst_sl)?;
        let src_cell = PreaggCell::decode_aos(&r_cd, WireLayout::LegacyRc8, src_sl)?;
        let ok = if subtract {
            subtract_cell(&r_cd, &mut dst_cell, &src_cell)
        } else {
            merge_cell(&r_cd, &mut dst_cell, &src_cell)
        };
        if ok {
            let mut enc = Vec::with_capacity(csize);
            dst_cell.encode_aos_into(&r_cd, WireLayout::LegacyRc8, &mut enc);
            if enc.len() != csize {
                *ok_p = false;
                return Ok(());
            }
            dst_sl.copy_from_slice(&enc);
        }
        *ok_p = ok;
        Ok(())
    })
}

/// Returns the per-cube wire size of a `SiftPreaggCostSynopsis` tail (`cost_synopsis.c`).
///
/// # Safety
/// `out_sz` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_synopsis_cube_wire_size(
    version: u16,
    ncubes: u16,
    tail_len: usize,
    out_sz: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_sz` is writable.
        unsafe {
            *out_sz = synopsis_cube_wire_size(
                version,
                ncubes,
                tail_len,
                size_of::<SiftPreaggCostSynopsisHdrC>(),
                40,
                48,
                size_of::<SiftPreaggCostSynopsisCubeC>(),
            );
        }
        Ok(())
    })
}

/// Converts a `SiftPreaggCostSynopsis` into a `SiftPreaggFamilyMeta` (`cost_synopsis.c`).
///
/// # Safety
/// `syn` (optional), `out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_synopsis_to_family_meta(
    syn: *const SiftPreaggCostSynopsisC,
    out: *mut SiftPreaggFamilyMeta,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out` is writable; zero-initializing `SiftPreaggFamilyMeta`.
        let out_ref = unsafe {
            ptr::write_bytes(out, 0, 1);
            &mut *out
        };
        // SAFETY: `syn` is null or valid per caller contract.
        let Some(s) = (unsafe { syn.as_ref() }) else {
            return Ok(());
        };
        const SIFT_PAG_FAMILY_META_MAGIC: u32 = 0x4D46_4150;
        const SIFT_PAG_FAMILY_META_VERSION: u16 = 2;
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
    })
}

/// Records the scaled family metadata of the sampled parts in the synopsis
/// (`cost_synopsis.c`).
///
/// # Safety
/// `fm`, `syn`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_preagg_synopsis_from_family_meta(
    fm: *const SiftPreaggFamilyMeta,
    is_global: bool,
    syn: *mut SiftPreaggCostSynopsisC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: both structs are valid per the caller contract.
        let (fm, out) = unsafe { (&*fm, &mut *syn) };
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
    })
}
