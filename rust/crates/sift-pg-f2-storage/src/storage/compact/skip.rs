use crate::f2::storage::abi::SiftPartDesc;
use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::compact::lineage::{CSiftTransformPart, CSiftTransformRun, to_xrun_c};
use crate::guard::opt_slice;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_f2_compact::skip_splice::{
    GenericDraftPartIn, LineageSrcInput, capture_generic_draft_parts,
};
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
pub(crate) struct SiftRsXformCaptureGenericArgs {
    pub(crate) inputs: *const u8,
    pub(crate) stride: usize,
    pub(crate) nold: c_int,
    pub(crate) outputs: *const SiftPartDesc,
    pub(crate) nnew: c_int,
    pub(crate) pure_granule_order: bool,
    pub(crate) dead_dropped: u64,
    pub(crate) aborted_dropped: u64,
    pub(crate) folded_deltas: bool,
    pub(crate) flags_out: *mut u16,
    pub(crate) srcs_out: *mut *mut CSiftTransformPart,
    pub(crate) outs_out: *mut *mut CSiftTransformPart,
    pub(crate) runs_out: *mut *mut CSiftTransformRun,
    pub(crate) nruns_out: *mut u32,
}
pub(crate) unsafe fn sift_rs_xform_capture_generic(
    SiftRsXformCaptureGenericArgs {
        inputs,
        stride,
        nold,
        outputs,
        nnew,
        pure_granule_order,
        dead_dropped,
        aborted_dropped,
        folded_deltas,
        flags_out,
        srcs_out,
        outs_out,
        runs_out,
        nruns_out,
    }: SiftRsXformCaptureGenericArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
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
            let d = &*inputs.add(i * stride).cast::<SiftPartDesc>();
            ins.push(to_in(d));
        }
        let outs_in: Vec<GenericDraftPartIn> = opt_slice(outputs, nnew.max(0) as usize)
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
                r.add(i).write(to_xrun_c(*run));
            }
            r
        };
        flags_out.write(res.flags);
        srcs_out.write(srcs_pg);
        outs_out.write(outs_pg);
        runs_out.write(runs_pg);
        nruns_out.write(res.runs.len() as u32);
        Ok(())
    }
}
