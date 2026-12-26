//! Direct-struct FFI bridge for `lineage.c`, `transform_draft.c`, and `transform_log.c`
//! reading `CSiftHybridIn`, `CSiftHybridDictPlan`, `CDictMerge`, and `CSiftHybridOutGran` directly.

use crate::f2d_storage_ffi::compact_visit;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_f2_compact::visit::CompactVisit;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::dict::is_code_map_identity;
use sift_f2_compact::lineage_codec::HybridRunGran;
use sift_f2_compact::skip_splice::{
    LineageDictInput, LineageGranInput, LineageSrcInput, build_lineage_section_wire,
};
use sift_f2_compact::xform_draft_ops::{
    DraftColLineageInput, DraftDictInput, DraftGranFoldInput, DraftSrcInput, build_draft_core,
};
use sift_f2_compact::xform_wire::OutIdxEntry;
use sift_f2_wire::transform_log::SiftTransformColDigest;
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{
    INVALID_BLOCK_NUMBER, SIFT_CELL_STR, SIFT_PART_FLAG_DV_SETTLED, pg_free,
    sift_f2d_ensure_gstate_compat_try,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftHybridOutGran, CSiftPartDesc, CSiftPartSpec, CSiftTransformEventView,
};
use crate::f2d_storage_ffi::compact_core_ffi::pg_try::pg_try;
use crate::f2d_storage_ffi::compact_core_ffi::xform_lineage_api::sift_transform_folded_bloom_cut;
use crate::f2d_storage_ffi::compact_dict_ffi::{CCodeMap, CDictMerge};
use crate::f2d_storage_ffi::compact_digest_ffi::CTransformColDigest;
use crate::f2d_storage_ffi::hybrid_dict_ffi::CSiftHybridDictPlan;
use crate::f2d_storage_ffi::hybrid_emit_ffi::CSiftHybridIn;
use crate::f2d_storage_ffi::xform_batch_ffi::{
    sift_rs_xform_read_part_ev, sift_transform_event_free,
};
use crate::f2d_storage_ffi::xform_draft_ffi::{
    CSiftTransformDraft, sift_rs_xform_draft_clone, write_draft_build_out,
};
use crate::f2d_storage_ffi::xform_ops_ffi::{c_out_to_rust, pg_dup_slice};
use crate::f2d_storage_ffi::xform_root_cache_ffi::CSiftTransformOutEntry;
use crate::f2d_storage_ffi::{err_from_buf, invalid_err};
use crate::ffi_guard;
use crate::guard::opt_slice;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_r3_part_open;

const SIFT_GSTATE_HAS_DV: u32 = 1 << 0;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_GSTATE_HAS_DELTA;
const SIFT_GSTATE_DV_SETTLED: u32 = 1 << 2;
const SIFT_GSTATE_EXACT_DIGEST: u32 = 1 << 3;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_GSTATE_NO_DV_SLICE;
use crate::f2::storage::abi::consts::SIFT_GSTATE_HDR_FOLDED;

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

use crate::r3_f2_gp_ffi::f2d_rust_hooks_f::sift_f2d_cd_att_bit;

#[inline]
unsafe fn sift_f2d_granule_state_serialize_cols_try(
    entries: *const c_void,
    nentries: u32,
    cols: *const CTransformColDigest,
    ncols: u32,
    hdr_flags: u16,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::f2d_rust_hooks_b::sift_f2d_granule_state_serialize_cols_try(
            entries,
            nentries,
            cols.cast(),
            ncols,
            hdr_flags,
            out_ptr,
            err,
        )
    }
}

use crate::f2::storage::compat::f2d_storage_ffi::compact_core_ffi::pg_leaves::sift_f2c_fold_vtable;

fn fold_query(
    rel: *mut c_void,
    fold: *mut c_void,
    op: c_int,
    part_gen: u64,
    granule: u32,
) -> Result<(bool, u64, u64, u64, *mut CTransformColDigest, u32), SiftError> {
    if fold.is_null() {
        return Ok((false, 0, 0, 0, ptr::null_mut(), 0));
    }
    // SAFETY: dispatches `sift_compact_fold` vtable call under `pg_try`.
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
    if !hx_in.is_null() {
        // SAFETY: `i < ngens`.
        let hin = unsafe { &*hx_in.add(i) };
        (&hin.d, hin.ngranules)
    } else {
        // SAFETY: `i < ngens`, `at[i]` non-null, `src_ng` holds `ngens`.
        let d = unsafe { &**at.add(i) };
        // SAFETY: `i < ngens`.
        let ng = unsafe { *src_ng.add(i) };
        (d, ng)
    }
}

unsafe fn collect_src_dicts<'a>(
    hx_dp: *const CSiftHybridDictPlan,
    dm: *const CDictMerge,
    kinds: &[i32],
    i: usize,
    nc: usize,
) -> Vec<(u16, bool, bool, Option<&'a [u32]>)> {
    let mut out = Vec::new();
    for (c, &k) in kinds.iter().enumerate().take(nc) {
        if !hx_dp.is_null() {
            if k != (SIFT_CELL_STR as i32) {
                continue;
            }
            // SAFETY: `hx_dp` non-null; `i * nc + c` in bounds.
            let dp = unsafe { &*hx_dp };
            let idx = i * nc + c;
            // SAFETY: dict plan arrays hold `nparts * nc` entries.
            let (id, cp, cn) = unsafe {
                (
                    *dp.map_identity.add(idx),
                    *dp.code_map.add(idx),
                    *dp.map_n.add(idx),
                )
            };
            // SAFETY: `cp` holds `cn` entries.
            out.push((
                c as u16,
                id,
                false,
                Some(unsafe { opt_slice(cp, cn as usize) }),
            ));
        } else if !dm.is_null() {
            // SAFETY: `dm` is non-null.
            let dmr = unsafe { &*dm };
            // SAFETY: `dmr.dict` holds at least `nc` entries (`c < nc`).
            if unsafe { (*dmr.dict.add(c)).n } > 0 {
                // SAFETY: `dm.map[i * ncols + c]` in bounds.
                let cm: &CCodeMap = unsafe { &*dmr.map.add(i * (dmr.ncols as usize) + c) };
                // SAFETY: `cm.to` holds `cm.n` entries.
                out.push((
                    c as u16,
                    false,
                    true,
                    Some(unsafe { opt_slice(cm.to, cm.n as usize) }),
                ));
            } else if k == (SIFT_CELL_STR as i32) {
                out.push((c as u16, false, false, None));
            }
        } else if k == (SIFT_CELL_STR as i32) {
            out.push((c as u16, false, false, None));
        }
    }
    out
}

/// Complete `build_lineage_core` (`lineage.c`) reading `CSiftHybridIn` / `CDictMerge` directly.
///
/// # Safety
/// Pointers match `lineage.c` caller invariants; `out_ptr` and `len_out` writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_lineage_build_from_inputs(
    rel: *mut c_void,
    spec: *const CSiftPartSpec,
    at: *const *const CSiftPartDesc,
    src_ngranules: *const u32,
    hx_in: *const CSiftHybridIn,
    hx_dp: *const CSiftHybridDictPlan,
    dm: *const CDictMerge,
    ngens: c_int,
    fold: *mut c_void,
    all_settled_ok: bool,
    concat: bool,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    out_nrows: u64,
    out_ptr: *mut *mut u8,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if spec.is_null() || out_ptr.is_null() || len_out.is_null() {
            return Err(invalid_err("null lineage_build_from_inputs arg"));
        }
        // SAFETY: zero-init outputs.
        unsafe {
            *out_ptr = ptr::null_mut();
            *len_out = 0;
        }
        let n = ngens.max(0) as usize;
        if n == 0 {
            return Ok(());
        }
        // SAFETY: `spec` is non-null.
        let sp = unsafe { &*spec };
        let nc = sp.ncols.max(0) as usize;
        // SAFETY: `sp.kinds` holds `nc` entries.
        let kinds = unsafe { opt_slice(sp.kinds, nc) };
        let mut srcs = Vec::with_capacity(n);
        let mut dicts: Vec<LineageDictInput<'_>> = Vec::new();
        let mut any_fold = false;

        for i in 0..n {
            // SAFETY: `i < n`.
            let (sd, sng) = unsafe { source_desc_and_ng(hx_in, at, src_ngranules, i) };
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
            // SAFETY: collects per-column dictionary remap slices for input `i`.
            let src_dicts = unsafe { collect_src_dicts(hx_dp, dm, kinds, i, nc) };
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
            // SAFETY: `grans` holds `ng` entries.
            unsafe { opt_slice(grans, ng as usize) }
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
        let wire = build_lineage_section_wire(
            &srcs,
            &dicts,
            has_grans.then_some(lgrans.as_slice()),
            all_settled_ok,
            concat,
            out_nrows,
            f_bloom,
            f_dgen,
        );
        // SAFETY: allocates copy in PG MemoryContext.
        unsafe {
            *out_ptr = pg_dup_slice(&wire)?;
            *len_out = wire.len() as u64;
        }
        Ok(())
    })
}

/// Complete `sift_compact_granule_state_build` + `_hybrid` (`lineage.c`).
///
/// # Safety
/// Input arrays match `ngens`; `out_ptr` and `len_out` writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_granule_state_build_full(
    rel: *mut c_void,
    at: *const *const CSiftPartDesc,
    src_ngranules: *const u32,
    hx_in: *const CSiftHybridIn,
    ngens: c_int,
    fold: *mut c_void,
    out_ptr: *mut *mut c_void,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validate required output pointers via `as_mut()`.
        let (Some(op), Some(lo)) = (unsafe { out_ptr.as_mut() }, unsafe { len_out.as_mut() })
        else {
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
            // SAFETY: `i < n`.
            let (sd, sng) = unsafe { source_desc_and_ng(hx_in, at, src_ngranules, i) };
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
                        // SAFETY: `cptr` holds `cn` `CTransformColDigest` entries.
                        cols_buf.extend_from_slice(unsafe { opt_slice(cptr, cn as usize) });
                        // SAFETY: frees PG-allocated digest array returned by fold callback.
                        unsafe { pg_free(cptr.cast()) };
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
        // SAFETY: upgrades compat flag under `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2d_ensure_gstate_compat_try(rel, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let mut sec: *mut c_void = ptr::null_mut();
        // SAFETY: serializes granule state section via existing C trampoline.
        let st = unsafe {
            sift_f2d_granule_state_serialize_cols_try(
                entries.as_ptr().cast(),
                entries.len() as u32,
                cols_buf.as_ptr(),
                cols_buf.len() as u32,
                SIFT_GSTATE_HDR_FOLDED,
                &mut sec,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // Header (16B) + entries (56B * n) + cols (24B * m).
        let sec_len = 16u64 + (entries.len() as u64) * 56 + (cols_buf.len() as u64) * 24;
        // SAFETY: outputs validated non-null.
        unsafe {
            *out_ptr = sec;
            *len_out = sec_len;
        }
        Ok(())
    })
}

/// Complete `capture_draft_core` (`transform_draft.c`) reading C structs directly!
///
/// # Safety
/// All pointers match `transform_draft.c` invariants.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_xform_capture_draft_direct(
    d: *mut CSiftTransformDraft,
    rel: *mut c_void,
    part_id: u64,
    spec: *const CSiftPartSpec,
    at: *const *const CSiftPartDesc,
    src_ngranules: *const u32,
    hx_in: *const CSiftHybridIn,
    hx_dp: *const CSiftHybridDictPlan,
    dm: *const CDictMerge,
    ngens: c_int,
    fold: *mut c_void,
    want_dicts: bool,
    allow_v2: bool,
    all_settled_ok: bool,
    aborted_removed: bool,
    concat: bool,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    out_desc: *const CSiftPartDesc,
    out_nrows: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if d.is_null() || spec.is_null() {
            return Err(invalid_err("null capture_draft_direct arg"));
        }
        let n = ngens.max(0) as usize;
        if n == 0 || out_desc.is_null() {
            return Ok(());
        }
        // SAFETY: `spec` and `out_desc` non-null.
        let (sp, od) = unsafe { (&*spec, &*out_desc) };
        let nc = sp.ncols.max(0) as usize;
        // SAFETY: `sp.kinds` holds `nc` entries.
        let kinds = unsafe { opt_slice(sp.kinds, nc) };
        let mut srcs_in = Vec::with_capacity(n);
        let mut dicts_in: Vec<DraftDictInput<'_>> = Vec::new();
        let mut gran_folds: Vec<DraftGranFoldInput> = Vec::new();
        let mut any_fold = false;

        for i in 0..n {
            // SAFETY: `i < n`.
            let (sd, sng) = unsafe { source_desc_and_ng(hx_in, at, src_ngranules, i) };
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
                // SAFETY: collects per-column dictionary remap slices for input `i`.
                let src_dicts = unsafe { collect_src_dicts(hx_dp, dm, kinds, i, nc) };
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
                        // SAFETY: `cptr` holds `gncols` digests.
                        let ds = unsafe { opt_slice(cptr, gncols as usize) };
                        for cd in ds {
                            // SAFETY: computes attnum bloom bit.
                            gbloom |= unsafe { sift_f2d_cd_att_bit(cd.attnum) };
                            col_digests.push(SiftTransformColDigest {
                                attnum: cd.attnum,
                                reserved: [0; 3],
                                hash_lo: cd.hash_lo,
                                hash_hi: cd.hash_hi,
                            });
                        }
                        // SAFETY: frees PG-allocated digest array.
                        unsafe { pg_free(cptr.cast()) };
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
            // SAFETY: `grans` holds `ng` entries.
            unsafe { opt_slice(grans, ng as usize) }
        };
        let mut col_lins: Vec<DraftColLineageInput<'_>> = Vec::new();
        if allow_v2 && !cgrs.is_empty() && nc > 0 {
            for og in cgrs {
                if !og.has_col_lineage || og.out_col_digests.is_null() {
                    continue;
                }
                // SAFETY: `out_col_digests` holds `nc` `SiftTransformColDigest` entries.
                let digs =
                    unsafe { opt_slice(og.out_col_digests.cast::<SiftTransformColDigest>(), nc) };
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
        let built = build_draft_core(
            &srcs_in,
            &dicts_in,
            want_dicts,
            part_fold_bc,
            &gran_folds,
            &col_lins,
            od.part_gen,
            out_nrows,
            od.ndead,
            if !hx_in.is_null() { ng } else { od.ngranules },
            all_settled_ok,
            aborted_removed,
            concat,
            (!grans.is_null()).then_some(hgrans.as_slice()),
            all_mapped,
            &mut compact_visit,
        );
        // SAFETY: writes into caller's draft.
        unsafe { write_draft_build_out(d, part_id, &built)? };
        Ok(())
    })
}

/// Complete `sift_transform_collect_inline_inputs` (`transform_draft.c`).
///
/// # Safety
/// `inputs` holds `nold` strided `CSiftPartDesc` entries; `out_drafts` and `nout_out` writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_xform_collect_inline_inputs(
    rel: *mut c_void,
    inputs: *const c_char,
    stride: usize,
    nold: c_int,
    out_idx: *const CSiftTransformOutEntry,
    nout_idx: u32,
    out_drafts: *mut *mut CSiftTransformDraft,
    nout_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_drafts.is_null() || nout_out.is_null() {
            return Err(invalid_err("null collect_inline_inputs arg"));
        }
        // SAFETY: zero-init outputs.
        unsafe {
            *out_drafts = ptr::null_mut();
            *nout_out = 0;
        }
        let n = nold.max(0) as usize;
        if n == 0 || inputs.is_null() {
            return Ok(());
        }
        // SAFETY: `out_idx` holds `nout_idx` entries.
        let oi: Vec<OutIdxEntry> = unsafe { opt_slice(out_idx, nout_idx as usize) }
            .iter()
            .map(c_out_to_rust)
            .collect();
        let mut list: Vec<CSiftTransformDraft> = Vec::new();
        for i in 0..n {
            // SAFETY: `inputs + i * stride` points to `CSiftPartDesc`.
            let d = unsafe { &*inputs.add(i * stride).cast::<CSiftPartDesc>() };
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
            // SAFETY: opens part, reads inline event, and clones into draft in Rust.
            let mut part: *mut c_void = ptr::null_mut();
            let mut eb = SiftErrBuf::default();
            // SAFETY: opens part under `ffi_guard!`.
            let st =
                unsafe { sift_r3_part_open(rel, d.header_blk, d.part_gen, 0, &mut part, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            // SAFETY: POD zero-init.
            let mut ev: CSiftTransformEventView = unsafe { core::mem::zeroed() };
            let mut found = false;
            // SAFETY: reads inline event section into `ev`.
            let st = unsafe {
                sift_rs_xform_read_part_ev(rel, part.cast(), &mut ev, &mut found, &mut eb)
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            if found {
                // SAFETY: builds temporary view draft and clones arrays via `sift_rs_xform_draft_clone`.
                let mut dr: CSiftTransformDraft = unsafe { core::mem::zeroed() };
                let mut tmp: CSiftTransformDraft = unsafe { core::mem::zeroed() };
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
                // SAFETY: clones `tmp` into PG-allocated `dr`, then frees `ev`.
                let st = unsafe { sift_rs_xform_draft_clone(&tmp, &mut dr, &mut eb) };
                // SAFETY: frees event backing unconditionally.
                unsafe { sift_transform_event_free(&mut ev) };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                list.push(dr);
            }
        }
        // SAFETY: allocates draft array in PG MemoryContext.
        unsafe {
            *out_drafts = pg_dup_slice(&list)?;
            *nout_out = list.len() as c_int;
        }
        Ok(())
    })
}

/// Ensures `CSiftTransformEventView` remains referenced cleanly.
#[allow(dead_code)]
fn _keep_ev_view() -> usize {
    core::mem::size_of::<CSiftTransformEventView>()
}
