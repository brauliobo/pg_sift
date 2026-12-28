use crate::f2::consts::SIFT_CLNG_GRANULE_CONCAT;
use crate::f2::storage::abi::base::{sift_f2d_mcxt_switch, sift_f2d_part_section};
use crate::f2::storage::abi::structs::{
    CSiftHybridCtx, CSiftHybridOutGran, CSiftPart, CSiftPartDesc, CSiftPartSpec,
};
use crate::f2::storage::common::{pg_rs_call, pg_rs_call_out};
use crate::f2::storage::compact::digest::sift_col_lineage_write_allowed;
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::lineage::{
    sift_rs_lineage_dict_map, sift_rs_lineage_gmap_is_concat,
};
use crate::f2::storage::compact::skip::{
    SiftRsXformCaptureGenericArgs, sift_rs_xform_capture_generic,
};
use crate::f2::storage::compact::xform::batch::{
    sift_rs_lineage_read_part_sections, sift_transform_draft_free,
};
use crate::f2::storage::compact::xform::capture::{
    SiftRsGranuleStateBuildFullArgs, SiftRsLineageBuildFromInputsArgs,
    SiftRsXformCaptureDraftDirectArgs, sift_rs_granule_state_build_full,
    sift_rs_lineage_build_from_inputs, sift_rs_xform_capture_draft_direct,
    sift_rs_xform_collect_inline_inputs,
};
use crate::f2::storage::compact::xform::draft::{
    CSiftTransformDraft, sift_rs_xform_draft_add_folds, sift_rs_xform_draft_clone,
};
use crate::f2::storage::compact::xform::ops::CSiftCompactLineageView;
use crate::f2::storage::compact::xform::resolve::{
    sift_transform_resolve_preagg, sift_transform_resolve_preagg_desc, sift_transform_source_gens,
};
use crate::f2::storage::compact::xform::root_cache::CSiftTransformRootView;
use crate::f2::storage::part::base::format_exports::sift_r3_part_open;
use crate::host::CSiftLineageFoldBuf;
use crate::storage::compact::runner::xform_log_api::{
    sift_transform_encode_inline, sift_transform_read_root, sift_transform_root_free,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftU64Set;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::zero::FromZeros;
const SIFT_XFORM_F_EXACT_RUNS: u16 = 1u16 << 3;
use crate::f2::consts::SEC_TRANSFORM_EVENT;
use crate::f2::storage::abi::consts::SIFT_F24_LOGICAL_LINEAGE;
use crate::f2::storage::build::delta_hooks::sift_f2d_cd_att_bit;
use crate::f2::storage::build::hooks::sift_f2d_granule_rows;
use crate::f2::storage::root::stor::sift_f2d_store_delta_attnum;
use crate::storage::compact::runner::rust_deps::{sift_f2_store_open, sift_part_open_desc};
sift_pg_base::pg_extern! {
    pub(crate) fn sift_f2_pg_u64set_add_try(set: *mut SiftU64Set, v: u64, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
}
use crate::f2::storage::compact::runner::f2cv_vac_op::sift_f2st_phase_visit;
#[inline]
pub(crate) fn sift_xform_pg_visit(tag: c_int) {
    sift_f2st_phase_visit(47 + tag);
}
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_transform_has_preagg, sift_transform_preagg_caps,
};
use crate::storage::compact::runner::pg_leaves::{
    sift_f2c_fold_vtable, sift_xform_pg_meta_compat_has_lineage,
};
#[inline]
unsafe fn lineage_gmap_is_concat_c(v: *const CSiftCompactLineageView) -> bool {
    unsafe { pg_global::result_out(false, |ok| sift_rs_lineage_gmap_is_concat(v, ok)) }
}
pub unsafe fn sift_compact_lineage_build_hybrid(
    hx: *const CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    nrows: u64,
    concat: bool,
    res: *const CSiftCompactResult,
    len_out: &mut u64,
) -> *mut c_void {
    unsafe {
        sift_xform_pg_visit(0);
        *len_out = 0;
        let h = &*hx;
        if h.ngens <= 0 || !sift_transform_has_preagg(h.rel) {
            return ptr::null_mut();
        }
        sift_xform_pg_visit(1);
        let all_settled_ok = (*res).aborted_dropped == 0 && h.single_out;
        pg_result_out(h.rel, ptr::null_mut::<u8>(), |out| {
            sift_rs_lineage_build_from_inputs(SiftRsLineageBuildFromInputsArgs {
                rel: h.rel,
                spec: h.spec,
                at: ptr::null(),
                src_ngranules: ptr::null(),
                hx_in: h.in_parts,
                hx_dp: &h.dp,
                dm: ptr::null(),
                ngens: h.ngens,
                fold: h.fold,
                all_settled_ok,
                concat,
                grans,
                ng,
                out_nrows: nrows,
                out_ptr: out,
                len_out,
            })
        })
        .cast()
    }
}
#[derive(Debug)]
pub struct SiftCompactLineageBuildFullArgs<'a0> {
    pub rel: *mut HostRel,
    pub spec: *const CSiftPartSpec,
    pub at: *const *const CSiftPartDesc,
    pub src_ngranules: *const u32,
    pub ngens: c_int,
    pub dm: *const c_void,
    pub fold: *mut c_void,
    pub whole_parts: bool,
    pub concat: bool,
    pub out_nrows: u64,
    pub len_out: &'a0 mut u64,
}
pub unsafe fn sift_compact_lineage_build_full(
    SiftCompactLineageBuildFullArgs {
        rel,
        spec,
        at,
        src_ngranules,
        ngens,
        dm,
        fold,
        whole_parts,
        concat,
        out_nrows,
        len_out,
    }: SiftCompactLineageBuildFullArgs<'_>,
) -> *mut c_void {
    unsafe {
        sift_xform_pg_visit(2);
        *len_out = 0;
        if ngens <= 0 || !sift_transform_has_preagg(rel) {
            return ptr::null_mut();
        }
        sift_xform_pg_visit(1);
        pg_result_out(rel, ptr::null_mut::<u8>(), |out| {
            sift_rs_lineage_build_from_inputs(SiftRsLineageBuildFromInputsArgs {
                rel,
                spec,
                at,
                src_ngranules,
                hx_in: ptr::null(),
                hx_dp: ptr::null(),
                dm: dm.cast(),
                ngens,
                fold,
                all_settled_ok: whole_parts,
                concat,
                grans: ptr::null(),
                ng: 0,
                out_nrows,
                out_ptr: out,
                len_out,
            })
        })
        .cast()
    }
}
pub unsafe fn sift_transform_folded_bloom_cut(
    rel: *mut HostRel,
    fold: *mut c_void,
    delta_cut: &mut u64,
) -> u64 {
    unsafe {
        sift_xform_pg_visit(27);
        *delta_cut = 0;
        let vt = sift_f2c_fold_vtable();
        if fold.is_null() || vt.is_null() {
            return 0;
        }
        let v = &*vt;
        if let Some(fw) = v.folded_watermark {
            *delta_cut = fw(fold);
        }
        let mut bloom = 0u64;
        if let Some(fl) = v.folded_leaves {
            let leaves = fl(fold);
            let store = sift_f2_store_open(rel);
            if !leaves.is_null() && !store.is_null() {
                for c in 0..(*store).ncols {
                    if *leaves.add(c as usize) {
                        bloom |= sift_f2d_cd_att_bit(sift_f2d_store_delta_attnum(store, c));
                    }
                }
            }
        }
        bloom
    }
}
pub unsafe fn sift_compact_granule_state_build(
    rel: *mut HostRel,
    at: *const *const CSiftPartDesc,
    src_ngranules: *const u32,
    in_parts: *const crate::f2::storage::compact::hybrid::emit::CSiftHybridIn,
    ngens: c_int,
    fold: *mut c_void,
    len_out: *mut u64,
) -> *mut c_void {
    unsafe {
        sift_xform_pg_visit(3);
        *len_out = 0;
        let vt = sift_f2c_fold_vtable();
        if ngens <= 0
            || fold.is_null()
            || vt.is_null()
            || (*vt).folded_granule_state.is_none()
            || !sift_transform_has_preagg(rel)
        {
            return ptr::null_mut();
        }
        pg_result_out(rel, ptr::null_mut(), |sec| {
            sift_rs_granule_state_build_full(SiftRsGranuleStateBuildFullArgs {
                rel,
                at,
                src_ngranules,
                hx_in: in_parts,
                ngens,
                fold,
                out_ptr: sec,
                len_out,
            })
        })
    }
}
pub unsafe fn sift_compact_granule_state_build_hybrid(
    hx: *const CSiftHybridCtx,
    len_out: &mut u64,
) -> *mut c_void {
    unsafe {
        sift_xform_pg_visit(4);
        let h = &*hx;
        sift_compact_granule_state_build(
            h.rel,
            ptr::null(),
            ptr::null(),
            h.in_parts,
            h.ngens,
            h.fold,
            len_out,
        )
    }
}
pub unsafe fn sift_compact_lineage_read_desc(
    rel: *mut HostRel,
    desc: *const CSiftPartDesc,
    part_id: u32,
    previous: *const c_void,
    out: *mut CSiftCompactLineageView,
) -> bool {
    unsafe {
        *out = FromZeros::new_zeroed();
        if sift_transform_resolve_preagg_desc(rel.cast(), desc, previous, out) {
            if lineage_gmap_is_concat_c(out) {
                (*out).hdr.flags |= u32::from(SIFT_CLNG_GRANULE_CONCAT);
            }
            return true;
        }
        let part = sift_part_open_desc(rel, desc, part_id);
        sift_compact_lineage_read_for_ledger(rel, part, previous, out)
    }
}
pub unsafe fn sift_compact_lineage_read_for_ledger(
    rel: *mut HostRel,
    part: *const CSiftPart,
    previous: *const c_void,
    out: *mut CSiftCompactLineageView,
) -> bool {
    unsafe {
        sift_xform_pg_visit(5);
        *out = FromZeros::new_zeroed();
        if sift_transform_resolve_preagg(rel.cast(), part, previous, out) {
            if lineage_gmap_is_concat_c(out) {
                (*out).hdr.flags |= u32::from(SIFT_CLNG_GRANULE_CONCAT);
            }
            return true;
        }
        pg_result_out(rel, false, |ok| {
            sift_rs_lineage_read_part_sections(rel, part, out, ok)
        })
    }
}
pub unsafe fn sift_compact_lineage_source_gens(
    rel: *mut HostRel,
    part: *const CSiftPart,
    gens: *mut c_void,
) {
    unsafe {
        sift_xform_pg_visit(6);
        if sift_transform_source_gens(rel.cast(), part, gens) {
            return;
        }
        let mut view: CSiftCompactLineageView = FromZeros::new_zeroed();
        if !sift_compact_lineage_read_for_ledger(rel, part, ptr::null(), &mut view) {
            return;
        }
        for i in 0..view.hdr.nsources as usize {
            let src_gen = (*view.sources.add(i)).src_gen;
            pg_rs_call(rel, |eb| {
                sift_f2_pg_u64set_add_try(gens.cast(), src_gen, eb)
            });
        }
    }
}
pub unsafe fn sift_compact_lineage_dict_map(
    v: *const CSiftCompactLineageView,
    src_idx: u32,
    leaf: u16,
    unmapped: *mut bool,
    ncodes: *mut u32,
) -> *const u32 {
    unsafe {
        sift_xform_pg_visit(7);
        pg_global::result_out(ptr::null(), |codes_ptr| {
            sift_rs_lineage_dict_map(v, src_idx, leaf, unmapped, ncodes, codes_ptr)
        })
    }
}
struct CaptureDraftCoreArgs {
    d: *mut CSiftTransformDraft,
    rel: *mut HostRel,
    part_id: u64,
    spec: *const CSiftPartSpec,
    descs: *const *const CSiftPartDesc,
    src_ngranules: *const u32,
    ngens: c_int,
    dm: *const c_void,
    hx: *const CSiftHybridCtx,
    fold: *mut c_void,
    all_settled_ok: bool,
    aborted_removed: bool,
    concat: bool,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    out_desc: *const CSiftPartDesc,
    out_nrows: u64,
}
unsafe fn capture_draft_core(
    CaptureDraftCoreArgs {
        d,
        rel,
        part_id,
        spec,
        descs,
        src_ngranules,
        ngens,
        dm,
        hx,
        fold,
        all_settled_ok,
        aborted_removed,
        concat,
        grans,
        ng,
        out_desc,
        out_nrows,
    }: CaptureDraftCoreArgs,
) {
    let mut want_dicts = false;
    unsafe {
        sift_transform_preagg_caps(rel, &mut want_dicts, ptr::null_mut());
        sift_transform_draft_free(d);
        if ngens <= 0 || out_desc.is_null() {
            return;
        }
        let allow_v2 = sift_col_lineage_write_allowed(rel);
        let (hx_in, hx_dp) = if !hx.is_null() {
            ((*hx).in_parts as *const _, &(*hx).dp as *const _)
        } else {
            (ptr::null(), ptr::null())
        };
        pg_result(rel, || {
            sift_rs_xform_capture_draft_direct(SiftRsXformCaptureDraftDirectArgs {
                d,
                rel,
                part_id,
                spec,
                at: descs,
                src_ngranules,
                hx_in,
                hx_dp,
                dm: dm.cast(),
                ngens,
                fold,
                want_dicts,
                allow_v2,
                all_settled_ok,
                aborted_removed,
                concat,
                grans,
                ng,
                out_desc,
                out_nrows,
            })
        });
    }
}
#[derive(Debug)]
pub struct SiftTransformDraftCaptureHybridArgs<'a0, 'a1> {
    pub d: *mut CSiftTransformDraft,
    pub hx: *const CSiftHybridCtx,
    pub grans: *const CSiftHybridOutGran,
    pub ng: u32,
    pub nrows: u64,
    pub concat: bool,
    pub res: &'a0 CSiftCompactResult,
    pub out_desc: &'a1 CSiftPartDesc,
}
pub unsafe fn sift_transform_draft_capture_hybrid(
    SiftTransformDraftCaptureHybridArgs {
        d,
        hx,
        grans,
        ng,
        nrows,
        concat,
        res,
        out_desc,
    }: SiftTransformDraftCaptureHybridArgs<'_, '_>,
) {
    unsafe {
        sift_xform_pg_visit(9);
        let (h, r) = (&*hx, res);
        capture_draft_core(CaptureDraftCoreArgs {
            d,
            rel: h.rel,
            part_id: h.part_id,
            spec: h.spec,
            descs: ptr::null(),
            src_ngranules: ptr::null(),
            ngens: h.ngens,
            dm: ptr::null(),
            hx,
            fold: h.fold,
            all_settled_ok: r.aborted_dropped == 0 && h.single_out,
            aborted_removed: r.aborted_dropped > 0,
            concat,
            grans,
            ng,
            out_desc,
            out_nrows: nrows,
        });
    }
}
#[derive(Debug)]
pub struct SiftTransformDraftCaptureFullArgs<'a0> {
    pub d: *mut CSiftTransformDraft,
    pub rel: *mut HostRel,
    pub spec: *const CSiftPartSpec,
    pub at: *const *const CSiftPartDesc,
    pub src_ngranules: *const u32,
    pub ngens: c_int,
    pub dm: *const c_void,
    pub fold: *mut c_void,
    pub whole_parts: bool,
    pub concat: bool,
    pub out_desc: &'a0 CSiftPartDesc,
    pub out_nrows: u64,
}
pub unsafe fn sift_transform_draft_capture_full(
    SiftTransformDraftCaptureFullArgs {
        d,
        rel,
        spec,
        at,
        src_ngranules,
        ngens,
        dm,
        fold,
        whole_parts,
        concat,
        out_desc,
        out_nrows,
    }: SiftTransformDraftCaptureFullArgs<'_>,
) {
    unsafe {
        sift_xform_pg_visit(10);
        capture_draft_core(CaptureDraftCoreArgs {
            d,
            rel,
            part_id: 0,
            spec,
            descs: at,
            src_ngranules,
            ngens,
            dm,
            hx: ptr::null(),
            fold,
            all_settled_ok: whole_parts,
            aborted_removed: !whole_parts,
            concat,
            grans: ptr::null(),
            ng: 0,
            out_desc,
            out_nrows,
        });
    }
}
#[derive(Debug)]
pub struct SiftTransformCaptureInlineFullArgs<'a0> {
    pub d: *mut CSiftTransformDraft,
    pub cx: *mut HostMemCtx,
    pub rel: *mut HostRel,
    pub spec: *const CSiftPartSpec,
    pub at: *const *const CSiftPartDesc,
    pub src_ngranules: *const u32,
    pub ngens: c_int,
    pub dm: *const c_void,
    pub fold: *mut c_void,
    pub whole_parts: bool,
    pub concat: bool,
    pub part_gen: u64,
    pub out_nrows: u64,
    pub len_out: &'a0 mut u64,
}
pub unsafe fn sift_transform_capture_inline_full(
    SiftTransformCaptureInlineFullArgs {
        d,
        cx,
        rel,
        spec,
        at,
        src_ngranules,
        ngens,
        dm,
        fold,
        whole_parts,
        concat,
        part_gen,
        out_nrows,
        len_out,
    }: SiftTransformCaptureInlineFullArgs<'_>,
) -> *mut c_void {
    unsafe {
        let grow = sift_f2d_granule_rows();
        let ng = if out_nrows > 0 {
            out_nrows.div_ceil(grow) as u32
        } else {
            0
        };
        let mut tmp: CSiftPartDesc = FromZeros::new_zeroed();
        tmp.part_gen = part_gen;
        tmp.ngranules = ng;
        let prev = sift_f2d_mcxt_switch(cx);
        sift_transform_draft_capture_full(SiftTransformDraftCaptureFullArgs {
            d,
            rel,
            spec,
            at,
            src_ngranules,
            ngens,
            dm,
            fold,
            whole_parts,
            concat,
            out_desc: &tmp,
            out_nrows,
        });
        sift_f2d_mcxt_switch(prev);
        let mut granule_only = false;
        sift_transform_preagg_caps(rel, ptr::null_mut(), &mut granule_only);
        if granule_only && ((*d).flags & SIFT_XFORM_F_EXACT_RUNS) == 0 {
            (*d).embedded = true;
            *len_out = 0;
            return ptr::null_mut();
        }
        sift_transform_encode_inline(d, ng, len_out)
    }
}
pub unsafe fn sift_transform_draft_add_folds(
    d: *mut CSiftTransformDraft,
    fold_buf: *const CSiftLineageFoldBuf,
) {
    unsafe {
        sift_xform_pg_visit(11);
        if d.is_null() || fold_buf.is_null() {
            return;
        }
        let fb = &*fold_buf;
        pg_global::result(|| {
            sift_rs_xform_draft_add_folds(d, fb.rows, fb.n, fb.ndel, fb.nupd, fb.overflow)
        });
    }
}
#[derive(Debug)]
pub struct SiftTransformDraftCaptureGenericArgs {
    pub d: *mut CSiftTransformDraft,
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub inputs: *const c_char,
    pub stride: usize,
    pub nold: c_int,
    pub outputs: *const CSiftPartDesc,
    pub nnew: c_int,
    pub pure_granule_order: bool,
    pub dead_dropped: u64,
    pub aborted_dropped: u64,
    pub folded_deltas: bool,
    pub fold_buf: *const CSiftLineageFoldBuf,
}
pub unsafe fn sift_transform_draft_capture_generic(
    SiftTransformDraftCaptureGenericArgs {
        d,
        rel,
        part_id,
        inputs,
        stride,
        nold,
        outputs,
        nnew,
        pure_granule_order,
        dead_dropped,
        aborted_dropped,
        folded_deltas,
        fold_buf,
    }: SiftTransformDraftCaptureGenericArgs,
) {
    unsafe {
        sift_xform_pg_visit(12);
        sift_transform_draft_free(d);
        if nold <= 0 {
            return;
        }
        let dr = &mut *d;
        dr.populated = true;
        dr.part_id = part_id;
        dr.nsrc = nold as u32;
        dr.nout = nnew as u32;
        pg_result(rel, || {
            sift_rs_xform_capture_generic(SiftRsXformCaptureGenericArgs {
                inputs: inputs.cast(),
                stride,
                nold,
                outputs: outputs.cast(),
                nnew,
                pure_granule_order,
                dead_dropped,
                aborted_dropped,
                folded_deltas,
                flags_out: &mut dr.flags,
                srcs_out: (&raw mut dr.srcs).cast(),
                outs_out: (&raw mut dr.outs).cast(),
                runs_out: (&raw mut dr.runs).cast(),
                nruns_out: &mut dr.nruns,
            })
        });
        sift_transform_draft_add_folds(d, fold_buf);
    }
}
pub unsafe fn sift_transform_draft_clone(src: &CSiftTransformDraft) -> CSiftTransformDraft {
    unsafe {
        sift_xform_pg_visit(13);
        pg_global::result_out(FromZeros::new_zeroed(), |dst| {
            sift_rs_xform_draft_clone(src, dst)
        })
    }
}
pub unsafe fn sift_transform_inline_ok(
    rel: *mut HostRel,
    need_bridge: bool,
    inputs: *const c_char,
    stride: usize,
    nold: c_int,
) -> bool {
    unsafe {
        sift_xform_pg_visit(14);
        if need_bridge || !sift_transform_has_preagg(rel) {
            return false;
        }
        let mut compat = 0u64;
        if sift_xform_pg_meta_compat_has_lineage(rel, &mut compat)
            || (compat & SIFT_F24_LOGICAL_LINEAGE) != 0
        {
            return false;
        }
        for i in 0..nold.max(0) as usize {
            let d = &*inputs.add(i * stride).cast::<CSiftPartDesc>();
            if d.header_blk != INVALID_BLOCK_NUMBER {
                let p = pg_rs_call_out(rel, ptr::null_mut(), |po, eb| {
                    sift_r3_part_open(rel, d.header_blk, d.part_gen, 0, po, eb)
                });
                if !sift_f2d_part_section(p, SEC_TRANSFORM_EVENT).is_null() {
                    return false;
                }
            }
        }
        true
    }
}
pub unsafe fn sift_transform_collect_inline_inputs(
    rel: *mut HostRel,
    inputs: *const c_char,
    stride: usize,
    nold: c_int,
    out_drafts: &mut *mut CSiftTransformDraft,
) -> c_int {
    unsafe {
        sift_xform_pg_visit(15);
        let mut rv: CSiftTransformRootView = FromZeros::new_zeroed();
        let has_root = sift_transform_read_root(rel, &mut rv);
        let (out_idx, nout_idx) = if has_root {
            (rv.out_idx, rv.dir_hdr.nout_idx)
        } else {
            (ptr::null(), 0)
        };
        let n = pg_result_out(rel, 0, |n_out| {
            sift_rs_xform_collect_inline_inputs(
                rel,
                inputs,
                stride,
                nold,
                opt_slice(out_idx, nout_idx as usize),
                out_drafts,
                n_out,
            )
        });
        sift_transform_root_free(&mut rv);
        n
    }
}
