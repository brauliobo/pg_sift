use crate::abi::consts::{
    SEC_GRANULES, SEC_SCHEMA, SEC_SCHEMA_DEFAULTS, SEC_TID_HASH, SEC_TID_INDEX,
};
use crate::f2::consts::{
    SEC_COMPACT_LINEAGE, SEC_DERIVED_LIST, SEC_DICTS, SEC_GRANULE_DIR, SEC_GRANULE_STATE,
    SEC_POINT, SEC_PREAGG, SEC_RANGE_ZONES, SEC_TID_OFFSETS, SEC_TRANSFORM_EVENT, SEC_VARIANT_EXC,
    SEC_VERS, SEC_ZONES,
};
use crate::f2::storage::abi::base::{
    CCrcSecInput, CGranuleDesc, CPartBuf, SIFT_SEC_FLAG_REQUIRED, pg_alloc, pg_free,
    sift_f2d_alloc_huge, sift_f2d_format_version, sift_f2d_limit_skip_off_max,
    sift_f2d_mcxt_switch, sift_f2d_meta_read_f2, sift_f2d_meta_upgrade_minor_try,
    sift_f2d_repalloc_huge,
};
use crate::f2::storage::abi::consts::SIFT_F25_COL_LINEAGE_DIGEST;
use crate::f2::storage::abi::structs::{
    CSiftHybridCtx, CSiftHybridOutGran, CSiftPart, CSiftPartDesc,
};
use crate::f2::storage::common::{corrupt_err, pg_rs_call};
use crate::f2::storage::compact::corr_row::sift_corr_row_attach_draft;
use crate::f2::storage::compact::epoch::sift_epoch_part_flag;
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::hybrid::emit::{
    SiftRsHybEmitAssembleMetaArgs, SiftRsHybEmitAuxSecsArgs, sift_rs_hyb_emit_assemble_meta,
    sift_rs_hyb_emit_aux_secs,
};
use crate::f2::storage::compact::hybrid::exec::{
    sift_hybrid_build_dicts_section, sift_hybrid_tid_hash_single_pass,
};
use crate::f2::storage::compact::hybrid::ops::{
    SiftRsHybEmitDirLayoutArgs, sift_rs_hyb_choose_splits, sift_rs_hyb_emit_dir_layout,
};
use crate::f2::storage::compact::hybrid::splice::sift_hybrid_splice_preagg;
pub use crate::f2::storage::compact::runner::adopt_api::sift_manifest_new_gen;
use crate::f2::storage::granule::part::sift_part_add_section;
use crate::f2::storage::l0::vers_codec::sift_vers_v2_maybe_compact;
use crate::f2::storage::part::base::api::sift_part_read_section;
use crate::host::sift_maint_objects;
use crate::storage::compact::runner::hybrid::point_api::sift_hybrid_rebuild_point_dir;
use crate::storage::compact::runner::hybrid::write_api::{
    CSiftPartIn, HybFill, add_kll_section, hyb_fill_cb, hyb_fill_drop_rec, part_inline_sec_bytes,
    part_key_bounds,
};
use crate::storage::compact::runner::pg_try::{
    SIFT_MAX_PART_LEVEL, part_zones_time_bounds, run_pg_call,
};
use crate::storage::compact::runner::plan_api::sift_hybrid_lookup_splice;
use crate::storage::compact::runner::xform_lineage_api::{
    SiftTransformDraftCaptureHybridArgs, sift_compact_granule_state_build_hybrid,
    sift_compact_lineage_build_hybrid, sift_transform_draft_capture_hybrid,
};
use crate::storage::compact::runner::xform_log_api::sift_transform_encode_inline;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::{
    SIFT_F2_FMT_2_4, SIFT_PAGE_PAYLOAD, SIFT_PART_EXT_PREAGG, SIFT_PART_EXT_TID_HASH,
    SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_BUILT, SIFT_PART_FLAG_UNFROZEN,
};
use sift_f2_wire::transform_log::SIFT_XFORM_F_COL_LINEAGE;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::zero::FromZeros;
#[inline]
unsafe fn sift_part_add_tstride_section(
    secs: *mut CCrcSecInput,
    nsec: *mut c_int,
    ng: u32,
    tstride_off: *mut u32,
    tstrides: *const CPartBuf,
) {
    unsafe {
        crate::host::sift_part_add_tstride_section(
            secs.cast(),
            nsec,
            ng,
            tstride_off,
            tstrides.cast(),
        )
    };
}
#[inline]
unsafe fn sift_part_write(rel: *mut sift_abi::HostRel, inp: *const CSiftPartIn) -> CSiftPartDesc {
    unsafe { crate::storage::compact::runner::rust_deps::sift_part_write(rel, inp.cast()) }
}
unsafe fn emit_subpart(
    hx: *const CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    epoch_id: i64,
    res: *mut CSiftCompactResult,
) -> CSiftPartDesc {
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
        let dictsec = sift_hybrid_build_dicts_section(&*hx);
        let (mut gtotal, mut nrows, mut pmin_u, mut pmax_u) = (0u64, 0u64, 0u64, 0u64);
        let (mut unfrozen, mut all_concat) = (false, false);
        pg_rs_call(h.rel, |e| {
            sift_rs_hyb_emit_dir_layout(SiftRsHybEmitDirLayoutArgs {
                grans,
                ng,
                in_ngranules: in_ng,
                ngens: h.ngens,
                dir_out: dir,
                tix_out: tix.cast(),
                tid_end_out: tid_end,
                gtotal_out: &mut gtotal,
                nrows_out: &mut nrows,
                pmin_out: &mut pmin_u,
                pmax_out: &mut pmax_u,
                unfrozen_out: &mut unfrozen,
                all_concat_out: &mut all_concat,
                err: e,
            })
        });
        pg_free(in_ng);
        let mut zones = ptr::null_mut();
        let mut tstride_off = ptr::null_mut();
        let mut excs: CPartBuf = FromZeros::new_zeroed();
        let mut rz: CPartBuf = FromZeros::new_zeroed();
        let mut tstrides: CPartBuf = FromZeros::new_zeroed();
        let mut vers: CPartBuf = FromZeros::new_zeroed();
        let mut pointsec: CPartBuf = FromZeros::new_zeroed();
        pg_result(h.rel, || {
            sift_rs_hyb_emit_assemble_meta(SiftRsHybEmitAssembleMetaArgs {
                in_parts: h.in_parts,
                ngens: h.ngens,
                grans,
                ng,
                ncols: nc,
                has_tstride: h.has_tstride,
                zones_out: &mut zones,
                excs_buf: &mut excs,
                rz_buf: &mut rz,
                tstride_off_out: &mut tstride_off,
                tstrides_buf: &mut tstrides,
                vers_buf: &mut vers,
            })
        });
        let mut secs: [CCrcSecInput; 30] = FromZeros::new_zeroed();
        let mut nsec: c_int = 0;
        let dom_part = (*h.in_parts.add(h.dp.dominant as usize))
            .part
            .cast::<CSiftPart>();
        let mut len = 0u64;
        let schema = sift_part_read_section(h.rel, dom_part, SEC_SCHEMA, &mut len);
        sift_part_add_section(
            secs.as_mut_ptr().cast(),
            &mut nsec,
            SEC_SCHEMA,
            SIFT_SEC_FLAG_REQUIRED,
            schema.cast(),
            len,
            false,
        );
        let defaults = sift_part_read_section(h.rel, dom_part, SEC_SCHEMA_DEFAULTS, &mut len);
        if !defaults.is_null() {
            sift_part_add_section(
                secs.as_mut_ptr().cast(),
                &mut nsec,
                SEC_SCHEMA_DEFAULTS,
                0,
                defaults.cast(),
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
        secs[nsec as usize] = CCrcSecInput {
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
        for (tag, ptr, bytes) in [
            (SEC_TID_INDEX, tix.cast(), u64::from(ng) * 24),
            (SEC_TID_OFFSETS, tid_end.cast(), u64::from(ng) * 4),
        ] {
            sift_part_add_section(
                secs.as_mut_ptr().cast(),
                &mut nsec,
                tag,
                0,
                ptr,
                bytes,
                false,
            );
        }
        sift_part_add_section(
            secs.as_mut_ptr().cast(),
            &mut nsec,
            SEC_ZONES,
            0,
            zones.cast(),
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
                    pa.cast(),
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
                    der.cast(),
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
            let hash = sift_hybrid_tid_hash_single_pass(&*hx, grans, dir, ng, nrows, &mut hlen);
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
        pg_result(h.rel, || {
            sift_rs_hyb_emit_aux_secs(SiftRsHybEmitAuxSecsArgs {
                in_parts: h.in_parts,
                ngens: h.ngens,
                dominant: h.dp.dominant,
                grans,
                ng,
                nrows,
                ncols: nc as u16,
                km_spec: (&raw const h.km_spec_ncols).cast(),
                nkey_cols: km_ncols,
                key_bytes: km_bytes,
                dicts: h.dp.dicts.cast(),
                code_maps: h.dp.code_map.cast(),
                map_ns: h.dp.map_n,
                skip_decl: sp.skip_decl,
                off_max: sift_f2d_limit_skip_off_max(),
                gtotal_plus_dict: gtotal + dictsec.len,
                fixed_inline,
                has_fold: !h.fold.is_null(),
                all_concat,
                secs: secs.as_mut_ptr(),
                nsec_inout: &mut nsec,
                ext_flags_inout: &mut ext_flags,
                skip_status_out: &mut sk_st,
                skip_bad_part_out: &mut sk_bad,
            })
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
            add_kll_section(&*hx, grans, ng, gen_val, secs.as_mut_ptr(), &mut nsec);
        }
        let draft_p = h
            .draft
            .cast::<crate::f2::storage::compact::xform::draft::CSiftTransformDraft>();
        if !draft_p.is_null() && (*draft_p).inline_ok && h.single_out && !(*draft_p).populated {
            let mut tmp_d: CSiftPartDesc = FromZeros::new_zeroed();
            tmp_d.part_gen = gen_val;
            tmp_d.ngranules = ng;
            let prev = sift_f2d_mcxt_switch(h.out_cx);
            sift_transform_draft_capture_hybrid(SiftTransformDraftCaptureHybridArgs {
                d: draft_p,
                hx,
                grans,
                ng,
                nrows,
                concat: all_concat,
                res: &*res,
                out_desc: &tmp_d,
            });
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
                    ev.cast(),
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
                    lin.cast(),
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
                    gs.cast(),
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
            opt_slice(sp.time_cols.as_ptr(), 2usize),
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
            let prev = sift_f2d_mcxt_switch(h.out_cx);
            sift_transform_draft_capture_hybrid(SiftTransformDraftCaptureHybridArgs {
                d: draft_p,
                hx,
                grans,
                ng,
                nrows,
                concat: all_concat,
                res: &*res,
                out_desc: &d,
            });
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
    h: &mut CSiftHybridCtx,
    out: *mut *mut CSiftPartDesc,
    nout: *mut c_int,
    d: CSiftPartDesc,
) {
    unsafe {
        if h.out_cap > 0 && *nout >= h.out_cap {
            let ncap = h.out_cap * 2;
            let old = if !h.out_cx.is_null() {
                sift_f2d_mcxt_switch(h.out_cx)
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
pub unsafe fn sift_hybrid_emit_side(
    hx: *mut CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    epoch_id: i64,
    res: *mut CSiftCompactResult,
    out: *mut *mut CSiftPartDesc,
    nout: *mut c_int,
) {
    unsafe {
        let h = &*hx;
        let (km_ncols, km_bytes) = (h.km_spec_ncols, h.km_spec_key_bytes);
        let lead_kind = if km_ncols > 0 { h._km_rest[0] } else { 0 };
        let mut cuts = [0u32; 64];
        let mut ncuts: c_int = 0;
        pg_result(h.rel, || {
            sift_rs_hyb_choose_splits(
                km_ncols,
                lead_kind,
                km_bytes,
                opt_slice(grans, ng as usize),
                cuts.as_mut_ptr(),
                cuts.len() as i32,
                &mut ncuts,
            )
        });
        let mut from = 0u32;
        for &c in &cuts[..ncuts.max(0) as usize] {
            let d = emit_subpart(hx, grans.add(from as usize), c - from, epoch_id, res);
            append_emitted_part(&mut *hx, out, nout, d);
            from = c;
        }
        if from < ng {
            let d = emit_subpart(hx, grans.add(from as usize), ng - from, epoch_id, res);
            append_emitted_part(&mut *hx, out, nout, d);
        }
    }
}
