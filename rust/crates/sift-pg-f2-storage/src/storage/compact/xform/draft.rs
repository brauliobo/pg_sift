use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::compact::xform::ops::pg_dup_slice;
use crate::guard::opt_slice;
pub use sift_f2_compact::compact_xform_draft_abi_types::{
    CSiftLineageFoldedRow, CSiftLineageGranMap, CSiftLineagePartRef,
};
use sift_f2_compact::xform_draft::{DraftBuildOut, FoldedRowInput, build_fold_corrections};
use sift_f2_wire::transform_log::SiftTransformCorrection;
use sift_host::SiftError;
pub use sift_pg_table::types::CSiftTransformDraft;
pub(crate) struct DraftWireSlices<'a> {
    pub(crate) chunks: [&'a [u8]; 6],
    pub(crate) col_digests: &'a [u8],
    pub(crate) corrs: &'a [u8],
    pub(crate) corr_payload: &'a [u8],
}
pub(crate) fn draft_wire_slices(d: &CSiftTransformDraft) -> DraftWireSlices<'_> {
    use sift_f2_wire::transform_log::{
        SiftTransformColDigest, SiftTransformDict, SiftTransformPart, SiftTransformRun, SiftTransformState,
    };
    unsafe {
        DraftWireSlices {
            chunks: [
                opt_slice(d.srcs.cast::<u8>(), d.nsrc as usize * size_of::<SiftTransformPart>()),
                opt_slice(d.outs.cast::<u8>(), d.nout as usize * size_of::<SiftTransformPart>()),
                opt_slice(d.runs.cast::<u8>(), d.nruns as usize * size_of::<SiftTransformRun>()),
                opt_slice(d.states.cast::<u8>(), d.nstates as usize * size_of::<SiftTransformState>()),
                opt_slice(d.dicts.cast::<u8>(), d.ndicts as usize * size_of::<SiftTransformDict>()),
                opt_slice(d.codes.cast::<u8>(), d.ncodes as usize * size_of::<u32>()),
            ],
            col_digests: opt_slice(
                d.col_digests.cast::<u8>(),
                d.ncol_digests as usize * size_of::<SiftTransformColDigest>(),
            ),
            corrs: opt_slice(d.corrs.cast::<u8>(), d.ncorrections as usize * size_of::<SiftTransformCorrection>()),
            corr_payload: opt_slice(d.corr_payload, d.corr_payload_bytes as usize),
        }
    }
}
pub(crate) fn write_draft_build_out(
    d: &mut CSiftTransformDraft,
    part_id: u64,
    built: &DraftBuildOut,
) -> Result<(), SiftError> {
    d.populated = true;
    d.part_id = part_id;
    d.flags = built.flags;
    d.nsrc = built.srcs.len() as u32;
    d.nout = built.outs.len() as u32;
    d.nruns = built.runs.len() as u32;
    d.nstates = built.states.len() as u32;
    d.ndicts = built.dicts.len() as u32;
    d.ncodes = built.codes.len() as u32;
    d.ncol_digests = built.col_digests.len() as u32;
    d.srcs = pg_dup_slice(&built.srcs)?.map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr());
    d.outs = pg_dup_slice(&built.outs)?.map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr());
    d.runs = pg_dup_slice(&built.runs)?.map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr());
    d.states = pg_dup_slice(&built.states)?.map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr());
    d.dicts = pg_dup_slice(&built.dicts)?.map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr());
    d.codes = pg_dup_slice(&built.codes)?.map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr());
    d.col_digests = pg_dup_slice(&built.col_digests)?.map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr());
    Ok(())
}
pub(crate) fn sift_rs_xform_draft_add_folds(
    dr: &mut CSiftTransformDraft,
    fb: &crate::host::CSiftLineageFoldBuf,
) -> Result<(), SiftError> {
    unsafe {
        if fb.overflow {
            dr.fold_overflow = true;
            return Ok(());
        }
        if fb.n == 0 {
            return Ok(());
        }
        let rows = opt_slice(fb.rows, fb.n as usize);
        let mut frows = Vec::with_capacity(rows.len());
        for r in rows {
            frows.push(FoldedRowInput {
                old_gen: r.old_gen,
                tid: r.tid,
                old_granule: r.old_granule,
                old_row: r.old_row,
                flags: r.flags,
            });
        }
        dr.nfolded_del = fb.ndel;
        dr.nfolded_upd = fb.nupd;
        let (new_corrs, new_pay) = build_fold_corrections(0, &frows);
        append_corrections(dr, &new_corrs, &new_pay)
    }
}
pub(crate) fn append_corrections(
    dr: &mut CSiftTransformDraft,
    new_corrs: &[SiftTransformCorrection],
    new_pay: &[u8],
) -> Result<(), SiftError> {
    unsafe {
        let old_corrs = opt_slice(dr.corrs, dr.ncorrections as usize);
        let mut all_corrs = Vec::with_capacity(old_corrs.len() + new_corrs.len());
        all_corrs.extend_from_slice(old_corrs);
        all_corrs.extend(
            new_corrs
                .iter()
                .map(|row| SiftTransformCorrection { payload_off: row.payload_off + dr.corr_payload_bytes, ..*row }),
        );
        let old_pay = opt_slice(dr.corr_payload, dr.corr_payload_bytes as usize);
        let mut all_pay = Vec::with_capacity(old_pay.len() + new_pay.len());
        all_pay.extend_from_slice(old_pay);
        all_pay.extend_from_slice(new_pay);
        let corrs_p = pg_dup_slice(&all_corrs)?.map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr());
        let pay_p = pg_dup_slice(&all_pay)?.map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr());
        if !dr.corrs.is_null() {
            pg_free(dr.corrs);
        }
        if !dr.corr_payload.is_null() {
            pg_free(dr.corr_payload);
        }
        dr.corrs = corrs_p;
        dr.ncorrections = all_corrs.len() as u32;
        dr.corr_payload = pay_p;
        dr.corr_payload_bytes = all_pay.len() as u32;
        if !dr.fold_overflow {
            dr.flags |= sift_f2_wire::transform_log::SIFT_XFORM_F_COMPLETE_CORR;
        }
        Ok(())
    }
}
pub(crate) fn sift_rs_xform_draft_clone(src: &CSiftTransformDraft) -> Result<CSiftTransformDraft, SiftError> {
    unsafe {
        macro_rules! copy_sections {
            ($($section:ident: $count:ident),*) => {
                CSiftTransformDraft {
                    $($section: pg_dup_slice(opt_slice(src.$section, src.$count as usize))?
                        .map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr()),)*
                    ..*src
                }
            };
        }
        Ok(copy_sections!(
            srcs: nsrc, outs: nout, runs: nruns, states: nstates, dicts: ndicts, codes: ncodes,
            col_digests: ncol_digests, corrs: ncorrections, corr_payload: corr_payload_bytes
        ))
    }
}
