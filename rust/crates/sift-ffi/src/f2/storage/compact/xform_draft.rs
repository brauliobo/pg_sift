//! FFI bridge for `sift-f2-compact::xform_draft_ops` backing
//! `src/col/f2/compact/{transform_draft,transform_log,lineage}.c`.

use core::ffi::c_void;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::xform_draft_ops::{DraftBuildOut, FoldedRowInput, build_fold_corrections};
use sift_f2_wire::transform_log::{
    SiftTransformColDigest, SiftTransformCorrection, SiftTransformDict, SiftTransformPart,
    SiftTransformRun, SiftTransformState,
};
use sift_host::SiftError;

use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::common::invalid_err;
use crate::f2::storage::compact::xform_ops::pg_dup_slice;
use crate::ffi_guard;
use crate::guard::opt_slice;

/// C-ABI mirror of `SiftTransformDraft` (144 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTransformDraft {
    pub populated: bool,
    pub inline_ok: bool,
    pub embedded: bool,
    pub _pad0: [u8; 5],
    pub part_id: u64,
    pub flags: u16,
    pub _pad1: u16,
    pub nsrc: u32,
    pub nout: u32,
    pub nruns: u32,
    pub nstates: u32,
    pub ndicts: u32,
    pub ncodes: u32,
    pub ncol_digests: u32,
    pub ncorrections: u32,
    pub nfolded_del: u32,
    pub nfolded_upd: u32,
    pub fold_overflow: bool,
    pub _pad2: [u8; 3],
    pub srcs: *mut c_void,
    pub outs: *mut c_void,
    pub runs: *mut c_void,
    pub states: *mut c_void,
    pub dicts: *mut c_void,
    pub codes: *mut u32,
    pub col_digests: *mut c_void,
    pub corrs: *mut c_void,
    pub corr_payload: *mut u8,
    pub corr_payload_bytes: u32,
    pub _pad3: u32,
}

/// C-ABI mirror of `SiftLineageFoldedRow` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLineageFoldedRow {
    pub old_gen: u64,
    pub tid: u64,
    pub old_granule: u32,
    pub old_row: u16,
    pub flags: u16,
}

/// C-ABI mirror of `SiftLineagePartRef` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLineagePartRef {
    pub part_gen: u64,
    pub ngranules: u32,
    pub pad: u32,
    pub nrows: u64,
    pub ndead: u64,
}

/// C-ABI mirror of `SiftLineageGranMap` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLineageGranMap {
    pub old_gen: u64,
    pub old_granule: u32,
    pub ngranules: u32,
    pub new_gen: u64,
    pub new_granule: u32,
    pub flags: u32,
}

/// C-ABI input for `sift_rs_xform_draft_capture` source descriptors.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CW14DraftSrcIn {
    pub part_gen: u64,
    pub dv_gen: u64,
    pub nrows: u64,
    pub ndead: u64,
    pub delta_digest: u64,
    pub ngranules: u32,
    pub has_dv: bool,
    pub dv_settled: bool,
    pub folded: bool,
    pub _pad: u8,
}

/// C-ABI input for `sift_rs_xform_draft_capture` dict mappings.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CW14DraftDictIn {
    pub codes: *const u32,
    pub ncodes: u32,
    pub src_idx: u32,
    pub leaf: u16,
    pub identity: bool,
    pub check_identity: bool,
    pub _pad: [u8; 4],
}

/// C-ABI input for `sift_rs_xform_draft_capture` per-granule folds.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CW14DraftGranFoldIn {
    pub src_idx: u32,
    pub granule: u32,
    pub dv_gen: u64,
    pub delta_cut: u64,
    pub gbloom: u64,
    pub digests: *const SiftTransformColDigest,
    pub ndigests: u32,
    pub _pad: u32,
}

/// C-ABI input for `sift_rs_xform_draft_capture` per-output-granule col lineage.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CW14DraftColLinIn {
    pub src_part: u32,
    pub src_g: u32,
    pub col_diff_bloom: u64,
    pub digests: *const SiftTransformColDigest,
    pub ndigests: u32,
    pub _pad: u32,
}

/// C-ABI input for `sift_rs_xform_draft_capture` hybrid output granule summary.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CW14DraftHybGran {
    pub src_part: u16,
    pub is_pass: bool,
    pub has_lineage_src: bool,
    pub src_g: u32,
    pub has_col_lineage: bool,
    pub _pad: [u8; 3],
}

const _: () = assert!(core::mem::size_of::<CSiftTransformDraft>() == 144);
const _: () = assert!(core::mem::size_of::<CSiftLineageFoldedRow>() == 24);
const _: () = assert!(core::mem::size_of::<CSiftLineagePartRef>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftLineageGranMap>() == 32);

pub(crate) unsafe fn write_draft_build_out(
    d: *mut CSiftTransformDraft,
    part_id: u64,
    built: &DraftBuildOut,
) -> Result<(), SiftError> {
    // SAFETY: allocates PG-owned copies for every non-empty vector.
    unsafe {
        (*d).populated = true;
        (*d).part_id = part_id;
        (*d).flags = built.flags;
        (*d).nsrc = built.srcs.len() as u32;
        (*d).nout = built.outs.len() as u32;
        (*d).nruns = built.runs.len() as u32;
        (*d).nstates = built.states.len() as u32;
        (*d).ndicts = built.dicts.len() as u32;
        (*d).ncodes = built.codes.len() as u32;
        (*d).ncol_digests = built.col_digests.len() as u32;
        (*d).srcs = pg_dup_slice(&built.srcs)?.cast();
        (*d).outs = pg_dup_slice(&built.outs)?.cast();
        (*d).runs = pg_dup_slice(&built.runs)?.cast();
        (*d).states = pg_dup_slice(&built.states)?.cast();
        (*d).dicts = pg_dup_slice(&built.dicts)?.cast();
        (*d).codes = pg_dup_slice(&built.codes)?;
        (*d).col_digests = pg_dup_slice(&built.col_digests)?.cast();
    }
    Ok(())
}

/// Captures a complete Format 2.3/2.4 transformation draft (`capture_draft_core`).
///
/// # Safety
/// `d` must be writable; `rows` holds `nrows` entries.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_xform_draft_add_folds(
    d: *mut CSiftTransformDraft,
    rows: *const CSiftLineageFoldedRow,
    nrows: u32,
    ndel: u32,
    nupd: u32,
    overflow: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if d.is_null() {
            return Ok(());
        }
        // SAFETY: `d` is non-null.
        let dr = unsafe { &mut *d };
        if overflow {
            dr.fold_overflow = true;
            return Ok(());
        }
        if nrows == 0 {
            return Ok(());
        }
        let mut frows = Vec::with_capacity(nrows as usize);
        // SAFETY: `rows` holds `nrows` entries.
        let rows_sl = unsafe { opt_slice(rows, nrows as usize) };
        for r in rows_sl {
            frows.push(FoldedRowInput {
                old_gen: r.old_gen,
                tid: r.tid,
                old_granule: r.old_granule,
                old_row: r.old_row,
                flags: r.flags,
            });
        }
        dr.nfolded_del = ndel;
        dr.nfolded_upd = nupd;
        let (new_corrs, new_pay) = build_fold_corrections(dr.corr_payload_bytes, &frows);

        // SAFETY: existing arrays match stored lengths.
        let old_corrs = unsafe {
            opt_slice(
                dr.corrs.cast::<SiftTransformCorrection>(),
                dr.ncorrections as usize,
            )
        };
        let mut all_corrs = Vec::with_capacity(old_corrs.len() + new_corrs.len());
        all_corrs.extend_from_slice(old_corrs);
        all_corrs.extend_from_slice(&new_corrs);

        // SAFETY: existing payload matches stored length.
        let old_pay = unsafe { opt_slice(dr.corr_payload, dr.corr_payload_bytes as usize) };
        let mut all_pay = Vec::with_capacity(old_pay.len() + new_pay.len());
        all_pay.extend_from_slice(old_pay);
        all_pay.extend_from_slice(&new_pay);

        // SAFETY: allocates combined arrays in PG MemoryContext.
        let corrs_p = unsafe { pg_dup_slice(&all_corrs)? };
        // SAFETY: allocates combined payload.
        let pay_p = unsafe { pg_dup_slice(&all_pay)? };
        // SAFETY: frees replaced PG allocations if non-null.
        unsafe {
            if !dr.corrs.is_null() {
                pg_free(dr.corrs);
            }
            if !dr.corr_payload.is_null() {
                pg_free(dr.corr_payload.cast());
            }
        }
        dr.corrs = corrs_p.cast();
        dr.ncorrections = all_corrs.len() as u32;
        dr.corr_payload = pay_p;
        dr.corr_payload_bytes = all_pay.len() as u32;
        if !dr.fold_overflow {
            dr.flags |= sift_f2_wire::transform_log::SIFT_XFORM_F_COMPLETE_CORR;
        }
        Ok(())
    })
}

/// Deep-clones `SiftTransformDraft` in the current PG MemoryContext (`sift_transform_draft_clone`).
///
/// # Safety
/// `src` and `dst_out` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_xform_draft_clone(
    src: *const CSiftTransformDraft,
    dst_out: *mut CSiftTransformDraft,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if src.is_null() || dst_out.is_null() {
            return Err(invalid_err("null draft_clone arg"));
        }
        // SAFETY: `src` is non-null.
        let s = unsafe { *src };
        let mut d = s;
        // SAFETY: clones each non-empty array from `src` into current PG MemoryContext.
        unsafe {
            unsafe fn dup_void<T: Copy>(
                p: *const c_void,
                n: u32,
            ) -> Result<*mut c_void, sift_host::SiftError> {
                // SAFETY: caller guarantees `p` holds `n` `T` values.
                Ok(unsafe { pg_dup_slice(opt_slice(p.cast::<T>(), n as usize))? }.cast())
            }
            d.srcs = dup_void::<SiftTransformPart>(s.srcs, s.nsrc)?;
            d.outs = dup_void::<SiftTransformPart>(s.outs, s.nout)?;
            d.runs = dup_void::<SiftTransformRun>(s.runs, s.nruns)?;
            d.states = dup_void::<SiftTransformState>(s.states, s.nstates)?;
            d.dicts = dup_void::<SiftTransformDict>(s.dicts, s.ndicts)?;
            d.codes = pg_dup_slice(opt_slice(s.codes, s.ncodes as usize))?;
            d.col_digests = dup_void::<SiftTransformColDigest>(s.col_digests, s.ncol_digests)?;
            d.corrs = dup_void::<SiftTransformCorrection>(s.corrs, s.ncorrections)?;
            d.corr_payload =
                pg_dup_slice(opt_slice(s.corr_payload, s.corr_payload_bytes as usize))?;
            *dst_out = d;
        }
        Ok(())
    })
}
