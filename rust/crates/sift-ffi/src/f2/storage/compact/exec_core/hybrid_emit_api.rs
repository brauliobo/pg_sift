//! Subpart emission and side-split orchestration split from `hybrid_write_api.rs`.
#![allow(unused_imports)]

use crate::maint_pg_ffi::runtime::sift_maint_objects;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::format::{
    SIFT_F2_FMT_2_4, SIFT_PAGE_PAYLOAD, SIFT_PART_EXT_PREAGG, SIFT_PART_EXT_TID_HASH,
    SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_BUILT, SIFT_PART_FLAG_UNFROZEN,
};
use sift_f2_wire::tags::SiftSectionTag;
use sift_f2_wire::transform_log::SIFT_XFORM_F_COL_LINEAGE;

use crate::f2_derived_compact_ffi::compact_epoch::sift_epoch_part_flag;
use crate::f2_part_l0_ffi::vers_codec::sift_vers_v2_maybe_compact;
use crate::f2d_storage_ffi::abi::{
    CGranuleDesc, CPartBuf, CSecInput, SIFT_SEC_FLAG_REQUIRED, pg_alloc, pg_free,
    sift_f2d_alloc_huge, sift_f2d_format_version, sift_f2d_limit_skip_off_max,
    sift_f2d_mcxt_switch, sift_f2d_meta_read_f2, sift_f2d_meta_upgrade_minor_try,
    sift_f2d_repalloc_huge,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftHybridCtx, CSiftHybridOutGran, CSiftPart, CSiftPartDesc,
};
use crate::f2d_storage_ffi::compact_corr_row_ffi::sift_corr_row_attach_draft;
use crate::f2d_storage_ffi::compact_exec_ffi::CSiftCompactResult;
use crate::f2d_storage_ffi::corrupt_err;
use crate::f2d_storage_ffi::hybrid_emit_ffi::{
    sift_rs_hyb_emit_assemble_meta, sift_rs_hyb_emit_aux_secs,
};
use crate::f2d_storage_ffi::hybrid_exec_ffi::{
    sift_hybrid_build_dicts_section, sift_hybrid_tid_hash_single_pass,
};
use crate::f2d_storage_ffi::hybrid_ops_ffi::{
    sift_rs_hyb_choose_splits, sift_rs_hyb_emit_dir_layout,
};
use crate::f2d_storage_ffi::hybrid_splice_ffi::sift_hybrid_splice_preagg;
use crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section;
use crate::r3_f2_gp_ffi::granule_part_ffi::sift_part_add_section;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::hybrid_point_api::sift_hybrid_rebuild_point_dir;
use super::hybrid_write_api::{
    CSiftPartIn, HybFill, add_kll_section, hyb_fill_cb, hyb_fill_drop_rec, part_inline_sec_bytes,
    part_key_bounds, spec_int_keys,
};
use super::pg_try::{SIFT_MAX_PART_LEVEL, part_zones_time_bounds, run_pg_call};
use super::plan_api::sift_hybrid_lookup_splice;
use super::xform_lineage_api::{
    sift_compact_granule_state_build_hybrid, sift_compact_lineage_build_hybrid,
    sift_transform_draft_capture_hybrid,
};
use super::xform_log_api::sift_transform_encode_inline;

use crate::f2::storage::abi::consts::SIFT_F25_COL_LINEAGE_DIGEST;

const SEC_SCHEMA: u16 = SiftSectionTag::SecSchema as u16;
const SEC_SCHEMA_DEFAULTS: u16 = SiftSectionTag::SecSchemaDefaults as u16;
const SEC_GRANULE_DIR: u16 = SiftSectionTag::SecGranuleDir as u16;
const SEC_GRANULES: u16 = SiftSectionTag::SecGranules as u16;
const SEC_DICTS: u16 = SiftSectionTag::SecDicts as u16;
const SEC_VERS: u16 = SiftSectionTag::SecVers as u16;
const SEC_TID_INDEX: u16 = SiftSectionTag::SecTidIndex as u16;
const SEC_TID_OFFSETS: u16 = SiftSectionTag::SecTidOffsets as u16;
const SEC_ZONES: u16 = SiftSectionTag::SecZones as u16;
const SEC_PREAGG: u16 = SiftSectionTag::SecPreagg as u16;
const SEC_DERIVED_LIST: u16 = SiftSectionTag::SecDerivedList as u16;
const SEC_TID_HASH: u16 = SiftSectionTag::SecTidHash as u16;
const SEC_RANGE_ZONES: u16 = SiftSectionTag::SecRangeZones as u16;
const SEC_VARIANT_EXC: u16 = SiftSectionTag::SecVariantExc as u16;
const SEC_POINT: u16 = SiftSectionTag::SecPoint as u16;
const SEC_TRANSFORM_EVENT: u16 = SiftSectionTag::SecTransformEvent as u16;
const SEC_COMPACT_LINEAGE: u16 = SiftSectionTag::SecCompactLineage as u16;
const SEC_GRANULE_STATE: u16 = SiftSectionTag::SecGranuleState as u16;

#[inline]
unsafe fn sift_manifest_new_gen(rel: *mut c_void, n: u32) -> u64 {
    unsafe { crate::f2::storage::compact::exec_core::adopt_api::sift_manifest_new_gen(rel, n) }
}

#[inline]
unsafe fn sift_part_add_tstride_section(
    secs: *mut CSecInput,
    nsec: *mut c_int,
    ng: u32,
    tstride_off: *mut u32,
    tstrides: *const CPartBuf,
) {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_part_add_tstride_section(
            secs.cast(),
            nsec,
            ng,
            tstride_off,
            tstrides.cast(),
        )
    };
}

#[inline]
unsafe fn sift_part_write(rel: *mut c_void, inp: *const CSiftPartIn) -> CSiftPartDesc {
    unsafe { super::rust_deps::sift_part_write(rel, inp.cast()) }
}

unsafe fn emit_subpart(
    hx: *const CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    epoch_id: i64,
    res: *mut CSiftCompactResult,
) -> CSiftPartDesc {
    // SAFETY: zero live `Drop` locals across `pg_rs_call` and PG C calls.
    unsafe {
        let h = &*hx;
        let sp = &*h.spec;
        let nc = sp.ncols;
        let ng_u = ng.max(1) as usize;
        let mut eb = sift_abi::SiftErrBuf::default();
        let dir = sift_f2d_alloc_huge(
            ptr::null_mut(),
            ng_u * size_of::<CGranuleDesc>(),
            false,
            &mut eb,
        )
        .cast::<CGranuleDesc>();
        let tix = sift_f2d_alloc_huge(ptr::null_mut(), ng_u * 24, false, &mut eb);
        let tid_end = sift_f2d_alloc_huge(ptr::null_mut(), ng_u * size_of::<u32>(), false, &mut eb)
            .cast::<u32>();
        let in_ng = pg_alloc(
            ptr::null_mut(),
            (h.ngens.max(1) as usize) * size_of::<u32>(),
            false,
        )
        .cast::<u32>();
        for i in 0..h.ngens.max(0) as usize {
            *in_ng.add(i) = (*h.in_parts.add(i)).ngranules;
        }
        let dictsec = sift_hybrid_build_dicts_section(hx);
        let (mut gtotal, mut nrows, mut pmin_u, mut pmax_u) = (0u64, 0u64, 0u64, 0u64);
        let (mut unfrozen, mut all_concat) = (false, false);
        pg_rs_call(h.rel, |e| {
            sift_rs_hyb_emit_dir_layout(
                grans,
                ng,
                in_ng,
                h.ngens,
                dir,
                tix.cast(),
                tid_end,
                &mut gtotal,
                &mut nrows,
                &mut pmin_u,
                &mut pmax_u,
                &mut unfrozen,
                &mut all_concat,
                e,
            )
        });
        pg_free(in_ng.cast());
        let mut zones: *mut c_void = ptr::null_mut();
        let mut tstride_off: *mut u32 = ptr::null_mut();
        let mut excs: CPartBuf = zeroed();
        let mut rz: CPartBuf = zeroed();
        let mut tstrides: CPartBuf = zeroed();
        let mut vers: CPartBuf = zeroed();
        let mut pointsec: CPartBuf = zeroed();
        pg_rs_call(h.rel, |e| {
            sift_rs_hyb_emit_assemble_meta(
                h.in_parts,
                h.ngens,
                grans,
                ng,
                nc,
                h.has_tstride,
                &mut zones,
                &mut excs,
                &mut rz,
                &mut tstride_off,
                &mut tstrides,
                &mut vers,
                e,
            )
        });
        let mut secs: [CSecInput; 30] = zeroed();
        let mut nsec: c_int = 0;
        let dom_part = (*h.in_parts.add(h.dp.dominant as usize))
            .part
            .cast::<CSiftPart>();
        let mut len = 0u64;
        let schema = sift_part_read_section(h.rel, dom_part.cast(), SEC_SCHEMA, &mut len);
        sift_part_add_section(
            secs.as_mut_ptr().cast(),
            &mut nsec,
            SEC_SCHEMA,
            SIFT_SEC_FLAG_REQUIRED,
            schema,
            len,
            false,
        );
        let defaults =
            sift_part_read_section(h.rel, dom_part.cast(), SEC_SCHEMA_DEFAULTS, &mut len);
        if !defaults.is_null() {
            sift_part_add_section(
                secs.as_mut_ptr().cast(),
                &mut nsec,
                SEC_SCHEMA_DEFAULTS,
                0,
                defaults,
                len,
                false,
            );
        }
        sift_part_add_section(
            secs.as_mut_ptr().cast(),
            &mut nsec,
            SEC_GRANULE_DIR,
            SIFT_SEC_FLAG_REQUIRED,
            dir.cast(),
            u64::from(ng) * size_of::<CGranuleDesc>() as u64,
            false,
        );
        let mut fill = HybFill {
            hx,
            grans,
            dir,
            res,
            ng,
            at: 0,
            loaded_g: u32::MAX,
            rec: ptr::null_mut(),
            own_rec: false,
            held_max: 0,
        };
        secs[nsec as usize] = CSecInput {
            tag: SEC_GRANULES,
            flags: SIFT_SEC_FLAG_REQUIRED,
            pad: 0,
            data: ptr::null(),
            len: gtotal,
            crc32c: 0,
            pad2: 0,
            fill: Some(hyb_fill_cb),
            fill_arg: (&raw mut fill).cast(),
        };
        nsec += 1;
        if dictsec.len > 0 {
            sift_part_add_section(
                secs.as_mut_ptr().cast(),
                &mut nsec,
                SEC_DICTS,
                SIFT_SEC_FLAG_REQUIRED,
                dictsec.data.cast(),
                dictsec.len,
                false,
            );
        }
        let mut fmt21_flags = 0u32;
        if vers.len > 0 {
            let allow_compact = if !h.rel.is_null() {
                let (mut is_f2, mut fm, mut cf, mut f25) = (false, 0u16, 0u64, false);
                let st =
                    sift_f2d_meta_read_f2(h.rel, &mut is_f2, &mut fm, &mut cf, &mut f25, &mut eb);
                st == sift_abi::SiftStatus::Ok && fm >= SIFT_F2_FMT_2_4
            } else {
                sift_f2d_format_version() >= c_int::from(SIFT_F2_FMT_2_4)
            };
            sift_vers_v2_maybe_compact(allow_compact, (&raw mut vers).cast(), &mut fmt21_flags);
            sift_part_add_section(
                secs.as_mut_ptr().cast(),
                &mut nsec,
                SEC_VERS,
                SIFT_SEC_FLAG_REQUIRED,
                vers.data.cast(),
                vers.len,
                false,
            );
        }
        sift_part_add_section(
            secs.as_mut_ptr().cast(),
            &mut nsec,
            SEC_TID_INDEX,
            0,
            tix,
            u64::from(ng) * 24,
            false,
        );
        sift_part_add_section(
            secs.as_mut_ptr().cast(),
            &mut nsec,
            SEC_TID_OFFSETS,
            0,
            tid_end.cast(),
            u64::from(ng) * 4,
            false,
        );
        sift_part_add_section(
            secs.as_mut_ptr().cast(),
            &mut nsec,
            SEC_ZONES,
            0,
            zones,
            (nc as u64) * u64::from(ng) * 24,
            false,
        );
        let mut ext_flags = 0u8;
        if h.has_preagg {
            let mut pa_len = 0u64;
            let pa = sift_hybrid_splice_preagg(hx, grans, ng, dir, &mut pa_len);
            if !pa.is_null() {
                sift_part_add_section(
                    secs.as_mut_ptr().cast(),
                    &mut nsec,
                    SEC_PREAGG,
                    0,
                    pa,
                    pa_len,
                    false,
                );
                ext_flags |= SIFT_PART_EXT_PREAGG;
            }
        }
        if !h.derived.is_null() {
            let mut dlen = 0u64;
            let der = sift_hybrid_lookup_splice(hx, grans, ng, &mut dlen);
            if !der.is_null() {
                sift_part_add_section(
                    secs.as_mut_ptr().cast(),
                    &mut nsec,
                    SEC_DERIVED_LIST,
                    0,
                    der,
                    dlen,
                    false,
                );
            }
        }
        if h.has_tstride {
            sift_part_add_tstride_section(secs.as_mut_ptr(), &mut nsec, ng, tstride_off, &tstrides);
        }
        if nrows <= u64::from(u32::MAX) && h.any_tid_hash {
            let mut hlen = 0u64;
            let hash = sift_hybrid_tid_hash_single_pass(hx, grans, dir, ng, nrows, &mut hlen);
            sift_part_add_section(
                secs.as_mut_ptr().cast(),
                &mut nsec,
                SEC_TID_HASH,
                0,
                hash.cast(),
                hlen,
                false,
            );
            ext_flags |= SIFT_PART_EXT_TID_HASH;
        }
        if rz.len > 0 {
            sift_part_add_section(
                secs.as_mut_ptr().cast(),
                &mut nsec,
                SEC_RANGE_ZONES,
                0,
                rz.data.cast(),
                rz.len,
                false,
            );
        }
        if excs.len > 0 {
            sift_part_add_section(
                secs.as_mut_ptr().cast(),
                &mut nsec,
                SEC_VARIANT_EXC,
                0,
                excs.data.cast(),
                excs.len,
                false,
            );
        }
        let (mut sk_st, mut sk_bad) = (0, 0);
        let km_ncols = h.km_spec_ncols;
        let km_bytes = h.km_spec_key_bytes;
        let fixed_inline = part_inline_sec_bytes(&secs[..nsec as usize]);
        pg_rs_call(h.rel, |e| {
            sift_rs_hyb_emit_aux_secs(
                h.in_parts,
                h.ngens,
                h.dp.dominant,
                grans,
                ng,
                nrows,
                nc as u16,
                (&raw const h.km_spec_ncols).cast(),
                km_ncols,
                km_bytes,
                h.dp.dicts.cast(),
                h.dp.code_map.cast(),
                h.dp.map_n,
                sp.skip_decl,
                sift_f2d_limit_skip_off_max(),
                gtotal + dictsec.len,
                fixed_inline,
                !h.fold.is_null(),
                all_concat,
                secs.as_mut_ptr(),
                &mut nsec,
                &mut ext_flags,
                &mut sk_st,
                &mut sk_bad,
                e,
            )
        });
        if sk_st >= 2 {
            let msg = match sk_st {
                2 => "An entry of the skipping indexes lies outside its section.",
                3 => "A payload of the skipping indexes lies outside its section.",
                _ => {
                    "A dictionary bitset of the skipping indexes holds a code the dictionary of the part does not."
                }
            };
            run_pg_call(h.rel, || Err(corrupt_err(msg)));
        }
        if sift_hybrid_rebuild_point_dir(hx, grans, ng, nrows, gtotal, &mut pointsec) {
            sift_part_add_section(
                secs.as_mut_ptr().cast(),
                &mut nsec,
                SEC_POINT,
                0,
                pointsec.data.cast(),
                pointsec.len,
                false,
            );
        }
        let gen_val = sift_manifest_new_gen(h.rel, 1);
        if !sp.kll.is_null() {
            add_kll_section(hx, grans, ng, gen_val, secs.as_mut_ptr(), &mut nsec);
        }
        let draft_p = h
            .draft
            .cast::<crate::f2d_storage_ffi::xform_draft_ffi::CSiftTransformDraft>();
        if !draft_p.is_null() && (*draft_p).inline_ok && h.single_out && !(*draft_p).populated {
            let mut tmp_d: CSiftPartDesc = zeroed();
            tmp_d.part_gen = gen_val;
            tmp_d.ngranules = ng;
            let prev = sift_f2d_mcxt_switch(h.out_cx.cast());
            sift_transform_draft_capture_hybrid(
                draft_p, hx, grans, ng, nrows, all_concat, res, &tmp_d,
            );
            sift_f2d_mcxt_switch(prev);
            let mut ev_len = 0u64;
            let ev = sift_transform_encode_inline(draft_p, ng, &mut ev_len);
            if !ev.is_null() && ev_len > 0 {
                if ((*draft_p).flags & SIFT_XFORM_F_COL_LINEAGE) != 0 {
                    pg_rs_call(h.rel, |e| {
                        sift_f2d_meta_upgrade_minor_try(
                            h.rel,
                            SIFT_F2_FMT_2_4,
                            SIFT_F25_COL_LINEAGE_DIGEST,
                            e,
                        )
                    });
                }
                sift_part_add_section(
                    secs.as_mut_ptr().cast(),
                    &mut nsec,
                    SEC_TRANSFORM_EVENT,
                    0,
                    ev,
                    ev_len,
                    false,
                );
            }
        }
        if h.draft.is_null() || !h.fold.is_null() {
            let (mut lin_len, mut gs_len) = (0u64, 0u64);
            let lin = if h.draft.is_null() {
                sift_compact_lineage_build_hybrid(
                    hx,
                    grans,
                    ng,
                    nrows,
                    all_concat,
                    res,
                    &mut lin_len,
                )
            } else {
                ptr::null_mut()
            };
            let gs = if !h.draft.is_null() || !lin.is_null() {
                sift_compact_granule_state_build_hybrid(hx, &mut gs_len)
            } else {
                ptr::null_mut()
            };
            if !lin.is_null() && lin_len > 0 {
                sift_part_add_section(
                    secs.as_mut_ptr().cast(),
                    &mut nsec,
                    SEC_COMPACT_LINEAGE,
                    0,
                    lin,
                    lin_len,
                    false,
                );
            }
            if !gs.is_null() && gs_len > 0 {
                sift_part_add_section(
                    secs.as_mut_ptr().cast(),
                    &mut nsec,
                    SEC_GRANULE_STATE,
                    0,
                    gs,
                    gs_len,
                    false,
                );
            }
        }
        let mut tmin = [0i64; 2];
        let mut tmax = [0i64; 2];
        let tflags = part_zones_time_bounds(
            zones,
            ng,
            ng as usize,
            1,
            sp.time_cols.as_ptr(),
            tmin.as_mut_ptr(),
            tmax.as_mut_ptr(),
        );
        let mut pflags = SIFT_PART_FLAG_BUILT
            | if unfrozen {
                SIFT_PART_FLAG_UNFROZEN
            } else {
                SIFT_PART_FLAG_ALL_VISIBLE
            }
            | tflags;
        if h.split {
            pflags |= sift_epoch_part_flag(h.cut.cast(), epoch_id);
        }
        let inp = CSiftPartIn {
            part_id: h.part_id as u32,
            _pad0: 0,
            part_gen: gen_val,
            level: u16::from(SIFT_MAX_PART_LEVEL),
            ncols: nc as u16,
            flags: pflags,
            nrows,
            ngranules: ng,
            granule_rows: (*dom_part).hdr.granule_rows,
            min_xid: pmin_u,
            max_xid: pmax_u,
            sections: secs.as_ptr(),
            nsections: nsec,
            inline_extent_cap: -1,
            _pad1: 0,
            bulk_tail: true,
            _pad2: [0; 3],
            fmt21_flags,
            _tail: [0; 28],
        };
        let mut d = sift_part_write(h.rel, &inp);
        d.ext_flags |= ext_flags;
        d.time_min = tmin;
        d.time_max = tmax;
        part_key_bounds(hx, grans, ng, d.key_lo.as_mut_ptr(), d.key_hi.as_mut_ptr());
        if !draft_p.is_null() && h.single_out && !(*draft_p).populated {
            let prev = sift_f2d_mcxt_switch(h.out_cx.cast());
            sift_transform_draft_capture_hybrid(draft_p, hx, grans, ng, nrows, all_concat, res, &d);
            sift_corr_row_attach_draft(draft_p.cast(), h.corr_buf.cast());
            sift_f2d_mcxt_switch(prev);
        }
        hyb_fill_drop_rec(&mut fill);
        let mut wb = fill.held_max + SIFT_PAGE_PAYLOAD as u64;
        for s in &secs[..nsec as usize] {
            if s.fill.is_none() {
                wb += s.len;
            }
        }
        (*res).writer_bytes = (*res).writer_bytes.max(wb);
        if (*res).new_gen == 0 {
            (*res).new_gen = gen_val;
        }
        (*res).granules_written += u64::from(ng);
        (*res).bytes_out += d.nbytes;
        sift_maint_objects(d.nbytes);
        (*res).rows_out += nrows;
        d
    }
}

unsafe fn append_emitted_part(
    hx: *mut CSiftHybridCtx,
    out: *mut *mut CSiftPartDesc,
    nout: *mut c_int,
    d: CSiftPartDesc,
) {
    // SAFETY: grows `*out` in `hx->out_cx` when needed and appends `d`.
    unsafe {
        let h = &mut *hx;
        if h.out_cap > 0 && *nout >= h.out_cap {
            let ncap = h.out_cap * 2;
            let old = if !h.out_cx.is_null() {
                sift_f2d_mcxt_switch(h.out_cx.cast())
            } else {
                ptr::null_mut()
            };
            let mut eb = sift_abi::SiftErrBuf::default();
            *out = sift_f2d_repalloc_huge(
                (*out).cast(),
                (ncap as usize) * size_of::<CSiftPartDesc>(),
                &mut eb,
            )
            .cast();
            if !old.is_null() {
                sift_f2d_mcxt_switch(old);
            }
            h.out_cap = ncap;
        }
        let idx = *nout as usize;
        *(*out).add(idx) = d;
        *nout += 1;
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_hybrid_emit_side`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_emit_side(
    hx: *mut CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    epoch_id: i64,
    res: *mut CSiftCompactResult,
    out: *mut *mut CSiftPartDesc,
    nout: *mut c_int,
) {
    // SAFETY: zero live `Drop` locals across `pg_rs_call` and `emit_subpart`.
    unsafe {
        let h = &*hx;
        let km_ncols = h.km_spec_ncols;
        let km_bytes = h.km_spec_key_bytes;
        let lead_kind = if km_ncols > 0 { h._km_rest[0] } else { 0 };
        let mut cuts = [0u32; 64];
        let mut ncuts: c_int = 0;
        pg_rs_call(h.rel, |eb| {
            sift_rs_hyb_choose_splits(
                km_ncols,
                lead_kind,
                km_bytes,
                grans,
                ng,
                cuts.as_mut_ptr(),
                cuts.len() as c_int,
                &mut ncuts,
                eb,
            )
        });
        let mut from = 0u32;
        for &c in &cuts[..ncuts.max(0) as usize] {
            let d = emit_subpart(hx, grans.add(from as usize), c - from, epoch_id, res);
            append_emitted_part(hx, out, nout, d);
            from = c;
        }
        if from < ng {
            let d = emit_subpart(hx, grans.add(from as usize), ng - from, epoch_id, res);
            append_emitted_part(hx, out, nout, d);
        }
    }
}

#[cfg(feature = "testing")]
/// # Safety
/// Test entrypoint wrapping `emit_subpart` for unit tests.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_emit_subpart(
    hx: *const CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    epoch_id: i64,
    res: *mut CSiftCompactResult,
) -> CSiftPartDesc {
    // SAFETY: forwards to `emit_subpart`.
    unsafe { emit_subpart(hx, grans, ng, epoch_id, res) }
}
