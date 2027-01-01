use crate::f2::storage::abi::base::sift_f2d_part_section;
use crate::f2::storage::abi::structs::{CSiftHybridCtx, CSiftHybridOutGran, CSiftPartDesc, CSiftPartSpec};
use crate::f2::storage::compact::digest::sift_col_lineage_write_allowed;
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::xform::batch::{sift_rs_lineage_read_part_sections, sift_transform_draft_free};
use crate::f2::storage::compact::xform::capture::{
    sift_rs_granule_state_build_full, sift_rs_lineage_build_from_inputs, sift_rs_xform_capture_draft_direct,
    sift_rs_xform_collect_inline_inputs,
};
use crate::f2::storage::compact::xform::draft::write_draft_build_out;
use crate::f2::storage::compact::xform::draft::{
    CSiftTransformDraft, sift_rs_xform_draft_add_folds, sift_rs_xform_draft_clone,
};
use crate::f2::storage::compact::xform::ops::{CSiftCompactLineageView, sift_rs_xform_source_gens};
use crate::f2::storage::compact::xform::resolve::{sift_transform_resolve_preagg, sift_transform_resolve_preagg_desc};
use crate::f2::storage::compact::xform::root_cache::CSiftTransformRootView;
use crate::f2::storage::part::base::format_exports::sift_part_open;
use crate::host::CSiftLineageFoldBuf;
use crate::host::SiftDerivedLedger;
use crate::storage::abi::PartViewRef;
use crate::storage::compact::CompactFold;
use crate::storage::compact::runner::xform_log_api::{
    sift_transform_encode_inline, sift_transform_read_root, sift_transform_root_free,
};
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
pub use sift_f2_compact::lineage_codec::DictMapLookup;
use sift_f2_compact::skip_splice::{GenericDraftPartIn, capture_generic_draft_parts};
use sift_f2_compact::xform_draft::DraftBuildOut;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg::guard;
use sift_pg_base::zero::FromZeros;
const SIFT_XFORM_F_EXACT_RUNS: u16 = 1u16 << 3;
use crate::f2::consts::SEC_TRANSFORM_EVENT;
use crate::f2::storage::abi::consts::SIFT_F24_LOGICAL_LINEAGE;
use crate::f2::storage::build::delta_hooks::sift_f2d_cd_att_bit;
use crate::f2::storage::build::hooks::sift_f2d_granule_rows;
use crate::f2::storage::root::stor::sift_f2d_store_delta_attnum;
use crate::storage::compact::runner::rust_deps::{sift_f2_store_open, sift_part_open_desc};
sift_pg_base::pg_extern! {}
use crate::f2::storage::compact::runner::f2cv_vac_op::sift_f2st_phase_visit;
#[inline]
pub(crate) fn sift_xform_pg_visit(tag: c_int) {
    sift_f2st_phase_visit(47 + tag);
}
use crate::f2::storage::compact::runner::f2cv_op::{sift_transform_has_preagg, sift_transform_preagg_caps};
use crate::f2::storage::compact::xform::capture::Sources;

pub(crate) fn hybrid_sources<'a>(h: &'a CSiftHybridCtx<'_>) -> Sources<'a> {
    Sources::Hybrid(&h.in_parts, &h.dp)
}

use crate::storage::compact::runner::pg_leaves::{sift_f2c_fold_vtable, sift_xform_pg_meta_compat_has_lineage};
pub(crate) unsafe fn build_lineage<'a>(
    rel: &HostRel,
    spec: &CSiftPartSpec,
    sources: Sources<'_>,
    fold: CompactFold,
    whole_parts: bool,
    concat: bool,
    grans: &[CSiftHybridOutGran],
    nrows: u64,
) -> &'a [u8] {
    unsafe {
        sift_xform_pg_visit(if matches!(sources, Sources::Hybrid(..)) { 0 } else { 2 });
        if sources.len() == 0 || !sift_transform_has_preagg(rel) {
            return &[];
        }
        sift_xform_pg_visit(1);
        pg_result_out(rel.as_ptr(), &[][..], |out| {
            *out = sift_rs_lineage_build_from_inputs(rel, spec, sources, fold, whole_parts, concat, grans, nrows)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_transform_folded_bloom_cut(rel: &HostRel, fold: CompactFold, delta_cut: &mut u64) -> u64 {
    unsafe {
        sift_xform_pg_visit(27);
        *delta_cut = 0;
        let (Some(v), Some(state)) = (sift_f2c_fold_vtable(), fold.0) else { return 0 };
        if let Some(fw) = v.folded_watermark {
            *delta_cut = fw(state.as_ptr().cast());
        }
        let mut bloom = 0u64;
        if let Some(fl) = v.folded_leaves {
            let leaves = fl(state.as_ptr().cast());
            let store = sift_f2_store_open(rel.as_ptr());
            if !leaves.is_null() && !store.is_null() {
                for c in 0..(*store).ncols {
                    if *leaves.add(c as usize) {
                        bloom |= sift_f2d_cd_att_bit(sift_f2d_store_delta_attnum(&*store, c));
                    }
                }
            }
        }
        bloom
    }
}
pub(crate) unsafe fn sift_compact_granule_state_build<'a>(
    rel: &HostRel,
    sources: Sources<'_>,
    fold: CompactFold,
) -> &'a [u8] {
    unsafe {
        if matches!(sources, Sources::Hybrid(..)) {
            sift_xform_pg_visit(4);
        }
        sift_xform_pg_visit(3);
        if sources.len() == 0
            || fold.is_none()
            || sift_f2c_fold_vtable().and_then(|v| v.folded_granule_state).is_none()
            || !sift_transform_has_preagg(rel)
        {
            return &[];
        }
        pg_result_out(rel.as_ptr(), &[][..], |out| {
            *out = sift_rs_granule_state_build_full(rel, sources, fold)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_compact_lineage_read_desc(
    rel: &HostRel,
    desc: &CSiftPartDesc,
    part_id: u32,
    previous: Option<&SiftDerivedLedger>,
    out: &mut CSiftCompactLineageView,
) -> bool {
    unsafe {
        *out = FromZeros::new_zeroed();
        if sift_transform_resolve_preagg_desc(rel, desc, previous, out) {
            out.mark_concat();
            return true;
        }
        let part = sift_part_open_desc(rel.as_ptr(), ptr::from_ref(desc).cast(), part_id);
        let Some(part) = sift_pg_col::host::types::OpenPart::borrow(part).ok().map(PartViewRef::from) else {
            return false;
        };
        sift_compact_lineage_read_for_ledger(rel, part, previous, out)
    }
}
pub unsafe fn sift_compact_lineage_read_for_ledger(
    rel: &HostRel,
    part: PartViewRef<'_>,
    previous: Option<&SiftDerivedLedger>,
    out: &mut CSiftCompactLineageView,
) -> bool {
    unsafe {
        sift_xform_pg_visit(5);
        *out = FromZeros::new_zeroed();
        if sift_transform_resolve_preagg(rel, part, previous, out) {
            out.mark_concat();
            return true;
        }
        pg_result_out(rel.as_ptr(), false, |ok| sift_rs_lineage_read_part_sections(rel, part, out, ok))
    }
}
/// The generations that `part` was made from.
///
/// # Safety
/// `rel` is open, and `part` is an open part of it.
pub unsafe fn sift_compact_lineage_source_gens(rel: &HostRel, part: PartViewRef<'_>) -> Result<Vec<u64>, SiftError> {
    sift_xform_pg_visit(6);
    // SAFETY: the caller upholds the same contract, and the view stays in the current context.
    unsafe {
        if let Some(gens) = sift_rs_xform_source_gens(rel, part)? {
            return Ok(gens);
        }
        let mut view: CSiftCompactLineageView = FromZeros::new_zeroed();
        if !guard(|| sift_compact_lineage_read_for_ledger(rel, part, None, &mut view))? {
            return Ok(Vec::new());
        }
        Ok(opt_slice(view.sources, view.hdr.nsources as usize).iter().map(|source| source.src_gen).collect())
    }
}
pub unsafe fn sift_compact_lineage_dict_map(view: &CSiftCompactLineageView, src_idx: u32, leaf: u16) -> DictMapLookup {
    sift_xform_pg_visit(7);
    unsafe { view.dict_map(src_idx, leaf) }
}

unsafe fn capture_draft_core(
    d: &mut CSiftTransformDraft,
    rel: &HostRel,
    part_id: u64,
    spec: &CSiftPartSpec,
    sources: Sources<'_>,
    fold: CompactFold,
    all_settled_ok: bool,
    aborted_removed: bool,
    concat: bool,
    grans: &[CSiftHybridOutGran],
    out_desc: &CSiftPartDesc,
    out_nrows: u64,
) {
    unsafe {
        let want_dicts = sift_transform_preagg_caps(rel).need_str_dicts;
        sift_transform_draft_free(d);
        if sources.len() == 0 {
            return;
        }
        let allow_v2 = sift_col_lineage_write_allowed(rel);
        pg_result(rel.as_ptr(), || {
            sift_rs_xform_capture_draft_direct(
                d,
                rel,
                part_id,
                spec,
                sources,
                fold,
                want_dicts,
                allow_v2,
                all_settled_ok,
                aborted_removed,
                concat,
                grans,
                out_desc,
                out_nrows,
            )
        });
    }
}

pub unsafe fn sift_transform_draft_capture_hybrid(
    d: &mut CSiftTransformDraft,
    hx: &CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
    nrows: u64,
    concat: bool,
    res: &CSiftCompactResult,
    out_desc: &CSiftPartDesc,
) {
    unsafe {
        sift_xform_pg_visit(9);
        let (h, r) = (hx, res);
        capture_draft_core(
            d,
            h.rel,
            h.part_id,
            h.spec,
            hybrid_sources(h),
            h.fold,
            r.aborted_dropped == 0 && h.single_out,
            r.aborted_dropped > 0,
            concat,
            grans,
            out_desc,
            nrows,
        );
    }
}

pub(crate) unsafe fn sift_transform_draft_capture_full(
    d: &mut CSiftTransformDraft,
    rel: &HostRel,
    spec: &CSiftPartSpec,
    sources: Sources<'_>,
    fold: CompactFold,
    whole_parts: bool,
    concat: bool,
    out_desc: &CSiftPartDesc,
    out_nrows: u64,
) {
    unsafe {
        sift_xform_pg_visit(10);
        capture_draft_core(d, rel, 0, spec, sources, fold, whole_parts, !whole_parts, concat, &[], out_desc, out_nrows);
    }
}

pub(crate) unsafe fn sift_transform_capture_inline_full<'a>(
    d: &mut CSiftTransformDraft,
    cx: &HostMemCtx,
    rel: &HostRel,
    spec: &CSiftPartSpec,
    sources: Sources<'_>,
    fold: CompactFold,
    whole_parts: bool,
    concat: bool,
    part_gen: u64,
    out_nrows: u64,
) -> &'a [u8] {
    unsafe {
        let grow = sift_f2d_granule_rows();
        let ng = if out_nrows > 0 { out_nrows.div_ceil(grow) as u32 } else { 0 };
        let mut tmp: CSiftPartDesc = FromZeros::new_zeroed();
        tmp.part_gen = part_gen;
        tmp.ngranules = ng;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr());
        sift_transform_draft_capture_full(d, rel, spec, sources, fold, whole_parts, concat, &tmp, out_nrows);
        drop(_mcxt);
        let granule_only = sift_transform_preagg_caps(rel).granule_only;
        if granule_only && (d.flags & SIFT_XFORM_F_EXACT_RUNS) == 0 {
            d.embedded = true;
            return &[];
        }
        sift_transform_encode_inline(d, ng)
    }
}
pub unsafe fn sift_transform_draft_add_folds(d: &mut CSiftTransformDraft, fold_buf: Option<&CSiftLineageFoldBuf>) {
    sift_xform_pg_visit(11);
    if let Some(fb) = fold_buf {
        unsafe {
            pg_global::result(|| sift_rs_xform_draft_add_folds(d, fb));
        }
    }
}

#[derive(Debug)]
pub struct SiftTransformDraftCaptureGenericArgs<'a, I> {
    pub d: &'a mut CSiftTransformDraft,
    pub rel: &'a HostRel,
    pub part_id: u64,
    pub inputs: I,
    pub outputs: &'a [CSiftPartDesc],
    pub pure_granule_order: bool,
    pub dead_dropped: u64,
    pub aborted_dropped: u64,
    pub folded_deltas: bool,
    pub fold_buf: Option<&'a CSiftLineageFoldBuf>,
}

fn draft_part(d: &CSiftPartDesc) -> GenericDraftPartIn {
    GenericDraftPartIn {
        part_gen: d.part_gen,
        nrows: d.nrows,
        ndead: d.ndead,
        dv_gen: d.dv_gen,
        ngranules: d.ngranules,
        dv_settled: d.dv_blk != INVALID_BLOCK_NUMBER
            && u32::from(d.flags) & sift_abi::format::SIFT_PART_FLAG_DV_SETTLED != 0,
        key_lo: d.key_lo,
    }
}

pub unsafe fn sift_transform_draft_capture_generic<'a>(
    args: SiftTransformDraftCaptureGenericArgs<'_, impl Iterator<Item = &'a CSiftPartDesc>>,
) {
    unsafe {
        sift_xform_pg_visit(12);
        sift_transform_draft_free(args.d);
        let mut inputs = args.inputs.peekable();
        if inputs.peek().is_none() {
            return;
        }
        pg_result(args.rel.as_ptr(), || {
            let parts = capture_generic_draft_parts(
                &inputs.map(draft_part).collect::<Vec<_>>(),
                &args.outputs.iter().map(draft_part).collect::<Vec<_>>(),
                args.pure_granule_order,
                args.dead_dropped,
                args.aborted_dropped,
                args.folded_deltas,
            );
            let built = DraftBuildOut {
                flags: parts.flags,
                srcs: parts.srcs,
                outs: parts.outs,
                runs: parts.runs,
                ..Default::default()
            };
            write_draft_build_out(args.d, args.part_id, &built)
        });
        sift_transform_draft_add_folds(args.d, args.fold_buf);
    }
}
pub unsafe fn sift_transform_draft_clone(src: &CSiftTransformDraft) -> CSiftTransformDraft {
    unsafe {
        sift_xform_pg_visit(13);
        pg_global::result_out(FromZeros::new_zeroed(), |dst| {
            *dst = sift_rs_xform_draft_clone(src)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_transform_inline_ok<'a>(
    rel: &HostRel,
    need_bridge: bool,
    inputs: impl Iterator<Item = &'a CSiftPartDesc>,
) -> bool {
    unsafe {
        sift_xform_pg_visit(14);
        if need_bridge || !sift_transform_has_preagg(rel) {
            return false;
        }
        let mut compat = 0u64;
        if sift_xform_pg_meta_compat_has_lineage(rel, &mut compat) || (compat & SIFT_F24_LOGICAL_LINEAGE) != 0 {
            return false;
        }
        for d in inputs {
            if d.header_blk != INVALID_BLOCK_NUMBER {
                let p = sift_part_open(rel.as_ptr(), d.header_blk, d.part_gen, 0);
                if !sift_f2d_part_section(p, SEC_TRANSFORM_EVENT).is_null() {
                    return false;
                }
            }
        }
        true
    }
}
pub unsafe fn sift_transform_collect_inline_inputs<'a>(
    rel: &HostRel,
    inputs: impl Iterator<Item = &'a CSiftPartDesc>,
) -> Vec<CSiftTransformDraft> {
    unsafe {
        sift_xform_pg_visit(15);
        let mut rv: CSiftTransformRootView = FromZeros::new_zeroed();
        let has_root = sift_transform_read_root(rel.as_ptr(), &mut rv);
        let (out_idx, nout_idx) = if has_root { (rv.out_idx, rv.dir_hdr.nout_idx) } else { (ptr::null(), 0) };
        let n = pg_result_out(rel.as_ptr(), Vec::new(), |out| {
            *out = sift_rs_xform_collect_inline_inputs(rel, inputs, opt_slice(out_idx, nout_idx as usize))?;
            Ok(())
        });
        sift_transform_root_free(&mut rv);
        n
    }
}
