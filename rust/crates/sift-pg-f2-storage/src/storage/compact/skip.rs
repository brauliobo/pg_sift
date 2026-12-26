//! Thin C-ABI shims bridging whole-section `SEC_SKIP_INDEX` splicing (`hybrid_splice.c`),
//! `SEC_COMPACT_LINEAGE` assembly (`lineage.c`), and generic draft capture (`transform_draft.c`)
//! to `#![forbid(unsafe_code)]` `sift-f2-compact::skip_splice`.

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::skip_splice::{
    GenericDraftPartIn, LineageSrcInput, capture_generic_draft_parts,
};

use crate::f2::storage::abi::SiftPartDesc;
use crate::ffi_guard;
use crate::guard::opt_slice;

use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::compact::lineage::{CSiftTransformPart, CSiftTransformRun, to_xrun_c};

/// C-ABI descriptor for one input part's skip-index blob.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSkipInPart {
    pub skip_blob: *const u8,
    pub skip_len: u64,
    pub ngranules: u32,
    pub _pad: u32,
}

/// C-ABI descriptor for one output granule's skip-index source.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSkipOutGran {
    pub rew_skip_sec: *const u8,
    pub rew_skip_len: u64,
    pub src_g: u32,
    pub src_part: u16,
    pub is_pass: bool,
    pub _pad: u8,
}

/// C-ABI descriptor for one source in `sift_rs_lineage_build_section`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLineageSrcIn {
    pub part_gen: u64,
    pub dv_gen: u64,
    pub nrows: u64,
    pub ndead: u64,
    pub ngranules: u32,
    pub has_dv: bool,
    pub dv_settled: bool,
    pub folded: bool,
    pub _pad: u8,
}

/// C-ABI descriptor for one non-identity dict remap in `sift_rs_lineage_build_section`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLineageDictIn {
    pub codes: *const u32,
    pub ncodes: u32,
    pub src_idx: u16,
    pub leaf: u16,
}

impl From<&CLineageSrcIn> for LineageSrcInput {
    #[inline]
    fn from(s: &CLineageSrcIn) -> Self {
        Self {
            part_gen: s.part_gen,
            dv_gen: s.dv_gen,
            nrows: s.nrows,
            ndead: s.ndead,
            ngranules: s.ngranules,
            has_dv: s.has_dv,
            dv_settled: s.dv_settled,
            folded: s.folded,
        }
    }
}

/// Captures generic `SiftTransformDraft` arrays (`sift_transform_draft_capture_generic`).
///
/// # Safety
/// `inputs` is a strided array of `nold` `SiftPartDesc`s; `outputs` holds `nnew` `SiftPartDesc`s.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_xform_capture_generic(
    inputs: *const u8,
    stride: usize,
    nold: c_int,
    outputs: *const SiftPartDesc,
    nnew: c_int,
    pure_granule_order: bool,
    dead_dropped: u64,
    aborted_dropped: u64,
    folded_deltas: bool,
    flags_out: *mut u16,
    srcs_out: *mut *mut CSiftTransformPart,
    outs_out: *mut *mut CSiftTransformPart,
    runs_out: *mut *mut CSiftTransformRun,
    nruns_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let to_in = |d: &SiftPartDesc| GenericDraftPartIn {
            part_gen: d.part_gen,
            nrows: d.nrows,
            ndead: d.ndead,
            dv_gen: d.dv_gen,
            ngranules: d.ngranules,
            dv_settled: d.dv_blk != u32::MAX
                && (u32::from(d.flags) & SIFT_PART_FLAG_DV_SETTLED) != 0,
            key_lo: d.key_lo,
        };
        let no = nold.max(0) as usize;
        let mut ins = Vec::with_capacity(no);
        for i in 0..no {
            // SAFETY: `inputs + i * stride` points to a valid `SiftPartDesc`.
            let d = unsafe { &*inputs.add(i * stride).cast::<SiftPartDesc>() };
            ins.push(to_in(d));
        }
        // SAFETY: `outputs` holds `nnew` valid `SiftPartDesc`s.
        let outs_in: Vec<GenericDraftPartIn> = unsafe { opt_slice(outputs, nnew.max(0) as usize) }
            .iter()
            .map(to_in)
            .collect();
        let res = capture_generic_draft_parts(
            &ins,
            &outs_in,
            pure_granule_order,
            dead_dropped,
            aborted_dropped,
            folded_deltas,
        );
        let export_parts =
            |ps: &[sift_f2_wire::transform_log::SiftTransformPart]| -> Result<*mut CSiftTransformPart, sift_host::SiftError> {
                if ps.is_empty() {
                    return Ok(ptr::null_mut());
                }
                let raw = pg_alloc_cur(ps.len() * size_of::<CSiftTransformPart>(), false)?
                    .cast::<CSiftTransformPart>();
                for (i, p) in ps.iter().enumerate() {
                    // SAFETY: `i < ps.len()`.
                    unsafe {
                        raw.add(i).write(CSiftTransformPart {
                            r#gen: p.generation,
                            rows: p.rows,
                            ndead: p.ndead,
                            dv_gen: p.dv_gen,
                            delta_digest: p.delta_digest,
                            ngranules: p.ngranules,
                            flags: p.flags,
                        });
                    }
                }
                Ok(raw)
            };
        let srcs_pg = export_parts(&res.srcs)?;
        let outs_pg = export_parts(&res.outs)?;
        let runs_pg = if res.runs.is_empty() {
            ptr::null_mut()
        } else {
            let r = pg_alloc_cur(res.runs.len() * size_of::<CSiftTransformRun>(), false)?
                .cast::<CSiftTransformRun>();
            for (i, run) in res.runs.iter().enumerate() {
                // SAFETY: `i < res.runs.len()`.
                unsafe { r.add(i).write(to_xrun_c(*run)) };
            }
            r
        };
        // SAFETY: out pointers are writable.
        unsafe {
            flags_out.write(res.flags);
            srcs_out.write(srcs_pg);
            outs_out.write(outs_pg);
            runs_out.write(runs_pg);
            nruns_out.write(res.runs.len() as u32);
        }
        Ok(())
    })
}
