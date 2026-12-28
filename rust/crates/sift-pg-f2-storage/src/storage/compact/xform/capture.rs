use crate::f2::consts::SIFT_GSTATE_DV_SETTLED;
use crate::f2::consts::{SIFT_GSTATE_EXACT_DIGEST, SIFT_GSTATE_NO_DV_SLICE};
use crate::f2::consts::{SIFT_GSTATE_HAS_DELTA, SIFT_GSTATE_HAS_DV};
use crate::f2::storage::abi::base::{
    INVALID_BLOCK_NUMBER, SIFT_CELL_STR, SIFT_PART_FLAG_DV_SETTLED, pg_free,
    sift_f2d_ensure_gstate_compat_try,
};
use crate::f2::storage::abi::consts::SIFT_GSTATE_HDR_FOLDED;
use crate::f2::storage::abi::structs::{
    CSiftHybridOutGran, CSiftPartDesc, CSiftPartSpec, CSiftTransformEventView,
};
use crate::f2::storage::common::compact_visit;
use crate::f2::storage::common::invalid_err;
use crate::f2::storage::compact::dict::{CCodeMap, CDictMerge};
use crate::f2::storage::compact::digest::CTransformColDigest;
use crate::f2::storage::compact::hybrid::dict::CSiftHybridDictPlan;
use crate::f2::storage::compact::hybrid::emit::CSiftHybridIn;
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::compact::runner::xform_lineage_api::sift_transform_folded_bloom_cut;
use crate::f2::storage::compact::xform::batch::{
    sift_rs_xform_read_part_ev, sift_transform_event_free,
};
use crate::f2::storage::compact::xform::draft::{
    CSiftTransformDraft, sift_rs_xform_draft_clone, write_draft_build_out,
};
use crate::f2::storage::compact::xform::ops::{c_out_to_rust, pg_dup_slice};
use crate::f2::storage::compact::xform::root_cache::CSiftTransformOutEntry;
use crate::f2::storage::part::base::format_exports::sift_r3_part_open;
use crate::guard::opt_slice;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_compact::dict::is_code_map_identity;
use sift_f2_compact::lineage_codec::HybridRunGran;
use sift_f2_compact::skip_splice::{
    BuildLineageSectionWireArgs, LineageDictInput, LineageGranInput, LineageSrcInput,
    build_lineage_section_wire,
};
use sift_f2_compact::visit::CompactVisit;
use sift_f2_compact::xform_draft::{
    BuildDraftCoreArgs, DraftColLineageInput, DraftDictInput, DraftGranFoldInput, DraftSrcInput,
    build_draft_core,
};
use sift_f2_compact::xform_wire::OutIdxEntry;
use sift_f2_wire::transform_log::SiftTransformColDigest;
use sift_host::SiftError;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct CGranuleStateRec {
    slot: u32,
    flags: u32,
    dv_gen: u64,
    delta_cut: u64,
    hash_lo: u64,
    hash_hi: u64,
    ndead: u32,
    dv_slice: u32,
    col_off: u32,
    col_count: u32,
}
const _: () = assert!(core::mem::size_of::<CGranuleStateRec>() == 56);
use crate::f2::storage::build::delta_hooks::sift_f2d_cd_att_bit;
use crate::f2::storage::compact::digest::sift_f2d_granule_state_serialize_cols_try;
use crate::f2::storage::compact::runner::pg_leaves::sift_f2c_fold_vtable;
fn fold_query(
    rel: *mut HostRel,
    fold: *mut c_void,
    op: c_int,
    part_gen: u64,
    granule: u32,
) -> Result<(bool, u64, u64, u64, *mut CTransformColDigest, u32), SiftError> {
    if fold.is_null() {
        return Ok((false, 0, 0, 0, ptr::null_mut(), 0));
    }
    unsafe {
        let vt = sift_f2c_fold_vtable();
        if vt.is_null() {
            return Ok((false, 0, 0, 0, ptr::null_mut(), 0));
        }
        pg_try(move || {
            let v = &*vt;
            let (mut b, mut u0, mut u1, mut u2, mut cols, mut ncols) =
                (false, 0u64, 0u64, 0u64, ptr::null_mut(), 0u32);
            match op {
                0 => {
                    if let Some(f) = v.folds_part {
                        b = f(fold, part_gen);
                    }
                }
                1 => {
                    if let Some(f) = v.folded_part_digest {
                        u0 = f(fold, part_gen);
                    }
                }
                2 => {
                    u0 = sift_transform_folded_bloom_cut(rel, fold, &mut u1);
                }
                3 => {
                    if let Some(f) = v.folded_granule_state {
                        b = f(
                            fold, part_gen, granule, &mut u0, &mut u1, &mut u2, &mut cols,
                            &mut ncols,
                        );
                    }
                }
                _ => {}
            }
            (b, u0, u1, u2, cols, ncols)
        })
    }
}
unsafe fn source_desc_and_ng<'a>(
    hx_in: *const CSiftHybridIn,
    at: *const *const CSiftPartDesc,
    src_ng: *const u32,
    i: usize,
) -> (&'a CSiftPartDesc, u32) {
    unsafe {
        if !hx_in.is_null() {
            let hin = &*hx_in.add(i);
            (&hin.d, hin.ngranules)
        } else {
            let (d, ng) = (&**at.add(i), *src_ng.add(i));
            (d, ng)
        }
    }
}
unsafe fn collect_src_dicts<'a>(
    hx_dp: *const CSiftHybridDictPlan,
    dm: *const CDictMerge,
    kinds: &[i32],
    i: usize,
    nc: usize,
) -> Vec<(u16, bool, bool, Option<&'a [u32]>)> {
    unsafe {
        let mut out = Vec::new();
        for (c, &k) in kinds.iter().enumerate().take(nc) {
            if !hx_dp.is_null() {
                if k != (SIFT_CELL_STR as i32) {
                    continue;
                }
                let (dp, idx) = (&*hx_dp, i * nc + c);
                let (id, cp, cn) = (
                    *dp.map_identity.add(idx),
                    *dp.code_map.add(idx),
                    *dp.map_n.add(idx),
                );
                out.push((c as u16, id, false, Some(opt_slice(cp, cn as usize))));
            } else if !dm.is_null() {
                let dmr = &*dm;
                if (*dmr.dict.add(c)).n > 0 {
                    let cm: &CCodeMap = &*dmr.map.add(i * (dmr.ncols as usize) + c);
                    out.push((c as u16, false, true, Some(opt_slice(cm.to, cm.n as usize))));
                } else if k == (SIFT_CELL_STR as i32) {
                    out.push((c as u16, false, false, None));
                }
            } else if k == (SIFT_CELL_STR as i32) {
                out.push((c as u16, false, false, None));
            }
        }
        out
    }
}
pub(crate) struct SiftRsLineageBuildFromInputsArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) spec: *const CSiftPartSpec,
    pub(crate) at: *const *const CSiftPartDesc,
    pub(crate) src_ngranules: *const u32,
    pub(crate) hx_in: *const CSiftHybridIn,
    pub(crate) hx_dp: *const CSiftHybridDictPlan,
    pub(crate) dm: *const CDictMerge,
    pub(crate) ngens: c_int,
    pub(crate) fold: *mut c_void,
    pub(crate) all_settled_ok: bool,
    pub(crate) concat: bool,
    pub(crate) grans: *const CSiftHybridOutGran,
    pub(crate) ng: u32,
    pub(crate) out_nrows: u64,
    pub(crate) out_ptr: *mut *mut u8,
    pub(crate) len_out: &'a0 mut u64,
}
pub(crate) unsafe fn sift_rs_lineage_build_from_inputs(
    SiftRsLineageBuildFromInputsArgs {
        rel,
        spec,
        at,
        src_ngranules,
        hx_in,
        hx_dp,
        dm,
        ngens,
        fold,
        all_settled_ok,
        concat,
        grans,
        ng,
        out_nrows,
        out_ptr,
        len_out,
    }: SiftRsLineageBuildFromInputsArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        if spec.is_null() || out_ptr.is_null() {
            return Err(invalid_err("null lineage_build_from_inputs arg"));
        }
        *out_ptr = ptr::null_mut();
        *len_out = 0;
        let n = ngens.max(0) as usize;
        if n == 0 {
            return Ok(());
        }
        let sp = &*spec;
        let nc = sp.ncols.max(0) as usize;
        let kinds = opt_slice(sp.kinds, nc);
        let mut srcs = Vec::with_capacity(n);
        let mut dicts: Vec<LineageDictInput<'_>> = Vec::new();
        let mut any_fold = false;
        for i in 0..n {
            let (sd, sng) = source_desc_and_ng(hx_in, at, src_ngranules, i);
            let folded = if !fold.is_null() {
                fold_query(rel, fold, 0, sd.part_gen, 0)?.0
            } else {
                false
            };
            any_fold |= folded;
            srcs.push(LineageSrcInput {
                part_gen: sd.part_gen,
                dv_gen: sd.dv_gen,
                nrows: sd.nrows,
                ndead: sd.ndead,
                ngranules: sng,
                has_dv: sd.dv_blk != INVALID_BLOCK_NUMBER,
                dv_settled: (sd.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0,
                folded,
            });
            let src_dicts = collect_src_dicts(hx_dp, dm, kinds, i, nc);
            for (leaf, id, chk_id, codes_opt) in src_dicts {
                let identity = |codes| {
                    compact_visit(CompactVisit::CodeMapIsIdentity);
                    is_code_map_identity(codes)
                };
                if id || (chk_id && codes_opt.is_some_and(identity)) {
                    continue;
                }
                dicts.push(LineageDictInput {
                    src_idx: i as u16,
                    leaf,
                    codes: codes_opt,
                });
            }
        }
        let (f_bloom, f_dgen) = if any_fold {
            let (_, bloom, dgen, _, _, _) = fold_query(rel, fold, 2, 0, 0)?;
            (bloom, dgen)
        } else {
            (0, 0)
        };
        let cgrs = if grans.is_null() {
            &[][..]
        } else {
            opt_slice(grans, ng as usize)
        };
        let has_grans = !cgrs.is_empty()
            && cgrs
                .iter()
                .all(|g| g.is_pass || g.has_lineage_src || g.has_col_lineage);
        let lgrans: Vec<LineageGranInput> = if has_grans {
            cgrs.iter()
                .map(|g| LineageGranInput {
                    src_part: u32::from(g.src_part),
                    src_g: g.src_g,
                    is_pass: g.is_pass,
                })
                .collect()
        } else {
            Vec::new()
        };
        let wire = build_lineage_section_wire(BuildLineageSectionWireArgs {
            srcs: &srcs,
            dicts: &dicts,
            grans: has_grans.then_some(lgrans.as_slice()),
            whole_ok: all_settled_ok,
            concat,
            out_nrows,
            folded_att_bloom: f_bloom,
            folded_delta_gen: f_dgen,
        });
        *out_ptr = pg_dup_slice(&wire)?;
        *len_out = wire.len() as u64;
        Ok(())
    }
}
pub(crate) struct SiftRsGranuleStateBuildFullArgs {
    pub(crate) rel: *mut HostRel,
    pub(crate) at: *const *const CSiftPartDesc,
    pub(crate) src_ngranules: *const u32,
    pub(crate) hx_in: *const CSiftHybridIn,
    pub(crate) ngens: c_int,
    pub(crate) fold: *mut c_void,
    pub(crate) out_ptr: *mut *mut c_void,
    pub(crate) len_out: *mut u64,
}
pub(crate) unsafe fn sift_rs_granule_state_build_full(
    SiftRsGranuleStateBuildFullArgs {
        rel,
        at,
        src_ngranules,
        hx_in,
        ngens,
        fold,
        out_ptr,
        len_out,
    }: SiftRsGranuleStateBuildFullArgs,
) -> Result<(), SiftError> {
    unsafe {
        let (Some(op), Some(lo)) = (out_ptr.as_mut(), len_out.as_mut()) else {
            return Err(invalid_err("null granule_state_build_full arg"));
        };
        *op = ptr::null_mut();
        *lo = 0;
        let n = ngens.max(0) as usize;
        if n == 0 || fold.is_null() {
            return Ok(());
        }
        let mut entries: Vec<CGranuleStateRec> = Vec::new();
        let mut cols_buf: Vec<CTransformColDigest> = Vec::new();
        let mut slot_base = 0u32;
        for i in 0..n {
            compact_visit(CompactVisit::AppendSource);
            let (sd, sng) = source_desc_and_ng(hx_in, at, src_ngranules, i);
            let settled_dv = sd.dv_blk != INVALID_BLOCK_NUMBER
                && (sd.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0
                && sd.ndead > 0;
            if fold_query(rel, fold, 0, sd.part_gen, 0)?.0 {
                for g in 0..sng {
                    let (ok, cut, h0, h1, cptr, cn) = fold_query(rel, fold, 3, sd.part_gen, g)?;
                    if !ok {
                        continue;
                    }
                    let col_off = cols_buf.len() as u32;
                    if cn > 0 && !cptr.is_null() {
                        cols_buf.extend_from_slice(opt_slice(cptr, cn as usize));
                        pg_free(cptr);
                    }
                    entries.push(CGranuleStateRec {
                        slot: slot_base + g,
                        flags: SIFT_GSTATE_HAS_DELTA
                            | SIFT_GSTATE_EXACT_DIGEST
                            | if settled_dv {
                                SIFT_GSTATE_HAS_DV | SIFT_GSTATE_DV_SETTLED
                            } else {
                                0
                            },
                        dv_gen: if settled_dv { sd.dv_gen } else { 0 },
                        delta_cut: cut,
                        hash_lo: h0,
                        hash_hi: h1,
                        ndead: 0,
                        dv_slice: SIFT_GSTATE_NO_DV_SLICE,
                        col_off,
                        col_count: cn,
                    });
                }
            }
            slot_base = slot_base.wrapping_add(sng);
        }
        if entries.is_empty() {
            return Ok(());
        }
        let mut eb = SiftErrBuf::default();
        let st = sift_f2d_ensure_gstate_compat_try(rel, &mut eb);
        sift_pg_base::pg::error::check_status(st, &eb)?;
        let mut sec = ptr::null_mut();
        let st = sift_f2d_granule_state_serialize_cols_try(
            entries.as_ptr().cast(),
            entries.len() as u32,
            cols_buf.as_ptr(),
            cols_buf.len() as u32,
            SIFT_GSTATE_HDR_FOLDED,
            &mut sec,
            &mut eb,
        );
        sift_pg_base::pg::error::check_status(st, &eb)?;
        let sec_len = 16u64 + (entries.len() as u64) * 56 + (cols_buf.len() as u64) * 24;
        *out_ptr = sec;
        *len_out = sec_len;
        Ok(())
    }
}
pub(crate) struct SiftRsXformCaptureDraftDirectArgs {
    pub(crate) d: *mut CSiftTransformDraft,
    pub(crate) rel: *mut HostRel,
    pub(crate) part_id: u64,
    pub(crate) spec: *const CSiftPartSpec,
    pub(crate) at: *const *const CSiftPartDesc,
    pub(crate) src_ngranules: *const u32,
    pub(crate) hx_in: *const CSiftHybridIn,
    pub(crate) hx_dp: *const CSiftHybridDictPlan,
    pub(crate) dm: *const CDictMerge,
    pub(crate) ngens: c_int,
    pub(crate) fold: *mut c_void,
    pub(crate) want_dicts: bool,
    pub(crate) allow_v2: bool,
    pub(crate) all_settled_ok: bool,
    pub(crate) aborted_removed: bool,
    pub(crate) concat: bool,
    pub(crate) grans: *const CSiftHybridOutGran,
    pub(crate) ng: u32,
    pub(crate) out_desc: *const CSiftPartDesc,
    pub(crate) out_nrows: u64,
}
pub(crate) unsafe fn sift_rs_xform_capture_draft_direct(
    SiftRsXformCaptureDraftDirectArgs {
        d,
        rel,
        part_id,
        spec,
        at,
        src_ngranules,
        hx_in,
        hx_dp,
        dm,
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
    }: SiftRsXformCaptureDraftDirectArgs,
) -> Result<(), SiftError> {
    unsafe {
        if d.is_null() || spec.is_null() {
            return Err(invalid_err("null capture_draft_direct arg"));
        }
        let n = ngens.max(0) as usize;
        if n == 0 || out_desc.is_null() {
            return Ok(());
        }
        let (sp, od) = (&*spec, &*out_desc);
        let nc = sp.ncols.max(0) as usize;
        let kinds = opt_slice(sp.kinds, nc);
        let mut srcs_in = Vec::with_capacity(n);
        let mut dicts_in: Vec<DraftDictInput<'_>> = Vec::new();
        let mut gran_folds: Vec<DraftGranFoldInput> = Vec::new();
        let mut any_fold = false;
        for i in 0..n {
            let (sd, sng) = source_desc_and_ng(hx_in, at, src_ngranules, i);
            let (folded, delta_digest) = if !fold.is_null() {
                let f = fold_query(rel, fold, 0, sd.part_gen, 0)?.0;
                if f {
                    (true, fold_query(rel, fold, 1, sd.part_gen, 0)?.1)
                } else {
                    (false, 0)
                }
            } else {
                (false, 0)
            };
            any_fold |= folded;
            let has_dv = sd.dv_blk != INVALID_BLOCK_NUMBER;
            let dv_settled = (sd.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0;
            srcs_in.push(DraftSrcInput {
                part_gen: sd.part_gen,
                dv_gen: sd.dv_gen,
                nrows: sd.nrows,
                ndead: sd.ndead,
                ngranules: sng,
                has_dv,
                dv_settled,
                folded,
                delta_digest,
            });
            if want_dicts {
                let src_dicts = collect_src_dicts(hx_dp, dm, kinds, i, nc);
                for (leaf, identity, check_identity, codes_opt) in src_dicts {
                    dicts_in.push(DraftDictInput {
                        src_idx: i as u32,
                        leaf,
                        identity,
                        check_identity,
                        codes: codes_opt.unwrap_or(&[]),
                    });
                }
            }
            if folded && allow_v2 {
                let settled_dv = sd.dv_blk != INVALID_BLOCK_NUMBER
                    && (sd.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0
                    && sd.ndead > 0;
                for g in 0..sng {
                    let (ok, gcut, _, _, cptr, gncols) = fold_query(rel, fold, 3, sd.part_gen, g)?;
                    if !ok {
                        continue;
                    }
                    let mut gbloom = 0u64;
                    let mut col_digests = Vec::with_capacity(gncols as usize);
                    if gncols > 0 && !cptr.is_null() {
                        let ds = opt_slice(cptr, gncols as usize);
                        for cd in ds {
                            gbloom |= sift_f2d_cd_att_bit(cd.attnum);
                            col_digests.push(SiftTransformColDigest {
                                attnum: cd.attnum,
                                reserved: [0; 3],
                                hash_lo: cd.hash_lo,
                                hash_hi: cd.hash_hi,
                            });
                        }
                        pg_free(cptr);
                    }
                    gran_folds.push(DraftGranFoldInput {
                        src_idx: i as u32,
                        granule: g,
                        dv_gen: if settled_dv { sd.dv_gen } else { 0 },
                        delta_cut: gcut,
                        gbloom,
                        col_digests,
                    });
                }
            }
        }
        let part_fold_bc = if any_fold {
            let (_, bloom, cut, _, _, _) = fold_query(rel, fold, 2, 0, 0)?;
            Some((bloom, cut))
        } else {
            None
        };
        let cgrs = if grans.is_null() {
            &[][..]
        } else {
            opt_slice(grans, ng as usize)
        };
        let mut col_lins: Vec<DraftColLineageInput<'_>> = Vec::new();
        if allow_v2 && !cgrs.is_empty() && nc > 0 {
            for og in cgrs {
                if !og.has_col_lineage || og.out_col_digests.is_null() {
                    continue;
                }
                let digs = opt_slice(og.out_col_digests.cast::<SiftTransformColDigest>(), nc);
                col_lins.push(DraftColLineageInput {
                    src_part: u32::from(og.src_part),
                    src_g: og.src_g,
                    col_diff_bloom: og.col_diff_bloom,
                    digests: digs,
                });
            }
        }
        let hgrans: Vec<HybridRunGran> = cgrs
            .iter()
            .map(|g| HybridRunGran {
                src_part: u32::from(g.src_part),
                src_g: g.src_g,
                is_pass: g.is_pass,
                has_col_lineage: g.has_col_lineage,
            })
            .collect();
        let all_mapped = !cgrs.is_empty()
            && cgrs
                .iter()
                .all(|g| g.is_pass || g.has_lineage_src || g.has_col_lineage);
        let built = build_draft_core(BuildDraftCoreArgs {
            srcs_in: &srcs_in,
            dicts_in: &dicts_in,
            want_dicts,
            part_fold_bloom_cut: part_fold_bc,
            gran_folds: &gran_folds,
            col_lineage_grans: &col_lins,
            out_gen: od.part_gen,
            out_nrows,
            out_ndead: od.ndead,
            out_ngranules: if !hx_in.is_null() { ng } else { od.ngranules },
            all_settled_ok,
            aborted_removed,
            concat,
            hybrid_grans: (!grans.is_null()).then_some(hgrans.as_slice()),
            all_grans_mapped: all_mapped,
            visit: &mut compact_visit,
        });
        write_draft_build_out(d, part_id, &built)?;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_xform_collect_inline_inputs(
    rel: *mut HostRel,
    inputs: *const c_char,
    stride: usize,
    nold: c_int,
    out_idx: &[CSiftTransformOutEntry],

    out_drafts: &mut *mut CSiftTransformDraft,
    nout_out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        if nout_out.is_null() {
            return Err(invalid_err("null collect_inline_inputs arg"));
        }
        *out_drafts = ptr::null_mut();
        *nout_out = 0;
        let n = nold.max(0) as usize;
        if n == 0 || inputs.is_null() {
            return Ok(());
        }
        let oi: Vec<OutIdxEntry> = out_idx.iter().map(c_out_to_rust).collect();
        let mut list: Vec<CSiftTransformDraft> = Vec::new();
        for i in 0..n {
            let d = &*inputs.add(i * stride).cast::<CSiftPartDesc>();
            if d.header_blk == INVALID_BLOCK_NUMBER {
                continue;
            }
            let logged = |generation| {
                compact_visit(CompactVisit::FindOutput);
                sift_f2_compact::xform_wire::find_output_entry(&oi, generation).is_some()
            };
            if !oi.is_empty() && logged(d.part_gen) {
                continue;
            }
            let (mut part, mut eb) = (ptr::null_mut(), SiftErrBuf::default());
            let st = sift_r3_part_open(rel, d.header_blk, d.part_gen, 0, &mut part, &mut eb);
            sift_pg_base::pg::error::check_status(st, &eb)?;
            let mut ev = CSiftTransformEventView::default();
            let mut found = false;
            let st = sift_rs_xform_read_part_ev(rel, part, &mut ev, &mut found, &mut eb);
            sift_pg_base::pg::error::check_status(st, &eb)?;
            if found {
                let mut dr = CSiftTransformDraft::default();
                let mut tmp = CSiftTransformDraft::default();
                tmp.populated = true;
                tmp.part_id = ev.hdr.part_id;
                tmp.flags = ev.hdr.flags;
                tmp.nsrc = ev.hdr.nsrc;
                tmp.nout = ev.hdr.nout;
                tmp.nruns = ev.hdr.nruns;
                tmp.nstates = ev.hdr.nstates;
                tmp.ndicts = ev.hdr.ndicts;
                tmp.ncodes = ev.hdr.ncodes;
                tmp.ncol_digests = ev.ncol_digests;
                tmp.srcs = ev.srcs.cast_mut();
                tmp.outs = ev.outs.cast_mut();
                tmp.runs = ev.runs.cast_mut();
                tmp.states = ev.states.cast_mut().cast();
                tmp.dicts = ev.dicts.cast_mut();
                tmp.codes = ev.codes.cast_mut();
                tmp.col_digests = ev.col_digests.cast_mut();
                let st =
                    crate::guard::run_ffi(&mut eb, || sift_rs_xform_draft_clone(&tmp, &mut dr));
                sift_transform_event_free(&mut ev);
                sift_pg_base::pg::error::check_status(st, &eb)?;
                list.push(dr);
            }
        }
        *out_drafts = pg_dup_slice(&list)?;
        *nout_out = list.len() as i32;
        Ok(())
    }
}
