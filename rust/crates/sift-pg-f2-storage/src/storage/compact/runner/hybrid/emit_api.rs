use crate::abi::consts::{SEC_GRANULES, SEC_SCHEMA, SEC_SCHEMA_DEFAULTS, SEC_TID_HASH, SEC_TID_INDEX};
use crate::f2::consts::{
    SEC_COMPACT_LINEAGE, SEC_DERIVED_LIST, SEC_DICTS, SEC_GRANULE_DIR, SEC_GRANULE_STATE, SEC_POINT, SEC_PREAGG,
    SEC_RANGE_ZONES, SEC_TID_OFFSETS, SEC_TRANSFORM_EVENT, SEC_VARIANT_EXC, SEC_VERS, SEC_ZONES,
};
use crate::f2::storage::abi::base::{
    CCrcSecInput, CGranuleDesc, CPartBuf, SIFT_SEC_FLAG_REQUIRED, sift_f2d_alloc_huge, sift_f2d_limit_skip_off_max,
    sift_f2d_meta_read_f2, sift_f2d_meta_upgrade_minor_try,
};
use crate::f2::storage::abi::consts::SIFT_F25_COL_LINEAGE_DIGEST;
use crate::f2::storage::abi::structs::{CSiftHybridCtx, CSiftHybridOutGran, CSiftPart, CSiftPartDesc};

use crate::f2::storage::compact::corr_row::sift_corr_row_attach_draft;
use crate::f2::storage::compact::epoch::part_flag;
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::hybrid::emit::{sift_rs_hyb_emit_assemble_meta, sift_rs_hyb_emit_aux_secs};
use crate::f2::storage::compact::hybrid::exec::{sift_dicts_section, sift_hybrid_tid_hash_single_pass};
use crate::f2::storage::compact::hybrid::ops::{sift_rs_hyb_choose_splits, sift_rs_hyb_emit_dir_layout};
use crate::f2::storage::compact::hybrid::splice::sift_hybrid_splice_preagg;
pub use crate::f2::storage::compact::runner::adopt_api::sift_manifest_new_gen;
use crate::f2::storage::granule::part::sift_part_add_section;
use crate::f2::storage::l0::vers_codec::sift_vers_v2_maybe_compact;
use crate::f2::storage::part::base::api::sift_part_read_section;
use crate::storage::compact::hybrid::splice::sift_hybrid_lookup_splice;
use crate::storage::compact::runner::hybrid::point_api::sift_hybrid_rebuild_point_dir;
use crate::storage::compact::runner::hybrid::write_api::{
    HybFill, add_kll_section, hyb_fill_cb, part_inline_sec_bytes, part_key_bounds,
};
use crate::storage::compact::runner::pg_try::{SIFT_MAX_PART_LEVEL, part_zones_time_bounds};
use crate::storage::compact::runner::rust_deps::sift_part_write;
use crate::storage::compact::runner::xform_lineage_api::{
    build_lineage, hybrid_sources, sift_compact_granule_state_build, sift_transform_draft_capture_hybrid,
};
use crate::storage::compact::runner::xform_log_api::sift_transform_encode_inline;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::{
    SIFT_F2_FMT_2_4, SIFT_PAGE_PAYLOAD, SIFT_PART_EXT_PREAGG, SIFT_PART_EXT_TID_HASH, SIFT_PART_FLAG_ALL_VISIBLE,
    SIFT_PART_FLAG_BUILT, SIFT_PART_FLAG_UNFROZEN,
};
use sift_f2_compact::hybrid_ops::EmitDirLayout;
use sift_f2_wire::transform_log::SIFT_XFORM_F_COL_LINEAGE;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::zero::FromZeros;
unsafe fn emit_subpart(
    h: &CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
    epoch_id: i64,
    res: &mut CSiftCompactResult,
    mut draft: Option<&mut crate::storage::compact::xform::draft::CSiftTransformDraft>,
) -> CSiftPartDesc {
    unsafe {
        let sp = h.spec;
        let nc = sp.ncols;
        let ng = grans.len() as u32;
        let (dir, tix, tid_end) = sift_pg_base::pg::entry::run(h.rel.as_ptr(), || {
            let alloc = |stride| {
                sift_f2d_alloc_huge(None, grans.len() * stride, false)
                    .map(|buf| buf.into_raw().cast::<core::ffi::c_void>())
            };
            Ok((
                alloc(size_of::<CGranuleDesc>())?.cast::<CGranuleDesc>(),
                alloc(24)?,
                alloc(size_of::<u32>())?.cast::<u32>(),
            ))
        });
        let encs = h.dp.encoders();
        let dictsec = sift_dicts_section(&encs, h.spec.compress_alg, &h.dp);
        let EmitDirLayout { gtotal, nrows, pmin: pmin_u, pmax: pmax_u, unfrozen, all_concat, .. } =
            sift_rs_hyb_emit_dir_layout(
                grans,
                &h.in_parts,
                opt_slice_mut(dir.cast(), grans.len()),
                opt_slice_mut(tix.cast(), grans.len()),
                opt_slice_mut(tid_end.cast(), grans.len()),
            );
        let mut excs: CPartBuf = FromZeros::new_zeroed();
        let mut rz: CPartBuf = FromZeros::new_zeroed();
        let mut tstrides: CPartBuf = FromZeros::new_zeroed();
        let mut vers: CPartBuf = FromZeros::new_zeroed();
        let mut pointsec: CPartBuf = FromZeros::new_zeroed();
        let (zones, tstride_off, allow_compact) = sift_pg_base::pg::entry::run(h.rel.as_ptr(), || {
            let (zones, offsets) = sift_rs_hyb_emit_assemble_meta(
                &h.in_parts,
                grans,
                nc,
                h.has_tstride,
                &mut excs,
                &mut rz,
                &mut tstrides,
                &mut vers,
            )?;
            let compact =
                vers.len != 0 && sift_f2_compact::hybrid::supports_format_24(sift_f2d_meta_read_f2(Some(h.rel)))?;
            Ok((zones, offsets, compact))
        });
        let mut secs: [CCrcSecInput; 30] = FromZeros::new_zeroed();
        let mut nsec: c_int = 0;
        let dom_part = h.in_parts[h.dp.dominant as usize].part.open().raw().as_ptr().cast::<CSiftPart>();
        let mut len = 0u64;
        let schema = sift_part_read_section(h.rel.as_ptr(), dom_part, SEC_SCHEMA, &mut len);
        sift_part_add_section(
            &mut secs,
            &mut nsec,
            CCrcSecInput::from_bytes(SEC_SCHEMA, crate::guard::opt_slice(schema.cast(), (len) as usize)),
        );
        let defaults = sift_part_read_section(h.rel.as_ptr(), dom_part, SEC_SCHEMA_DEFAULTS, &mut len);
        if !defaults.is_null() {
            sift_part_add_section(
                &mut secs,
                &mut nsec,
                CCrcSecInput::optional(SEC_SCHEMA_DEFAULTS, crate::guard::opt_slice(defaults.cast(), (len) as usize)),
            );
        }
        sift_part_add_section(
            &mut secs,
            &mut nsec,
            CCrcSecInput::from_bytes(
                SEC_GRANULE_DIR,
                crate::guard::opt_slice(dir.cast(), (u64::from(ng) * size_of::<CGranuleDesc>() as u64) as usize),
            ),
        );
        let fill_index = nsec as usize;
        secs[nsec as usize] = CCrcSecInput {
            tag: SEC_GRANULES,
            flags: SIFT_SEC_FLAG_REQUIRED,
            pad: 0,
            data: ptr::null(),
            len: gtotal,
            crc32c: 0,
            pad2: 0,
            fill: Some(hyb_fill_cb),
            fill_arg: ptr::null_mut(),
        };
        nsec += 1;
        if dictsec.len > 0 {
            sift_part_add_section(
                &mut secs,
                &mut nsec,
                CCrcSecInput::from_bytes(
                    SEC_DICTS,
                    crate::guard::opt_slice(dictsec.data.cast(), (dictsec.len) as usize),
                ),
            );
        }
        let mut fmt21_flags = 0u32;
        if vers.len > 0 {
            sift_vers_v2_maybe_compact(allow_compact, (&raw mut vers).cast(), &mut fmt21_flags);
            sift_part_add_section(
                &mut secs,
                &mut nsec,
                CCrcSecInput::from_bytes(SEC_VERS, crate::guard::opt_slice(vers.data.cast(), (vers.len) as usize)),
            );
        }
        for (tag, ptr, bytes) in
            [(SEC_TID_INDEX, tix.cast(), u64::from(ng) * 24), (SEC_TID_OFFSETS, tid_end.cast(), u64::from(ng) * 4)]
        {
            sift_part_add_section(
                &mut secs,
                &mut nsec,
                CCrcSecInput::optional(tag, crate::guard::opt_slice(ptr, (bytes) as usize)),
            );
        }
        sift_part_add_section(
            &mut secs,
            &mut nsec,
            CCrcSecInput::optional(
                SEC_ZONES,
                crate::guard::opt_slice(zones.as_ptr().cast(), ((nc as u64) * u64::from(ng) * 24) as usize),
            ),
        );
        let mut ext_flags = 0u8;
        if h.has_preagg
            && let Some(pa) = sift_hybrid_splice_preagg(h, grans, opt_slice_mut(dir, grans.len()))
        {
            let len = pa.len() as u64;
            sift_part_add_section(
                &mut secs,
                &mut nsec,
                CCrcSecInput::optional(SEC_PREAGG, crate::guard::opt_slice(pa.into_raw().cast(), (len) as usize)),
            );
            ext_flags |= SIFT_PART_EXT_PREAGG;
        }
        if let Some(der) = sift_pg_base::pg::entry::run(h.rel.as_ptr(), || {
            Ok(sift_hybrid_lookup_splice(h, grans, crate::storage::compact::runner::lookup_dict_budget(h.mem))?)
        }) {
            let len = der.len() as u64;
            sift_part_add_section(
                &mut secs,
                &mut nsec,
                CCrcSecInput::optional(
                    SEC_DERIVED_LIST,
                    crate::guard::opt_slice(der.into_raw().cast(), (len) as usize),
                ),
            );
        }
        if h.has_tstride {
            sift_pg_base::pg::frame::global::result(|| {
                crate::storage::granule::part::write::part_add_tstride_section_impl(
                    &mut *(ptr::from_mut(&mut secs[..]) as *mut [sift_pg_col::host::types::CSecInput]),
                    &mut nsec,
                    tstride_off,
                    &*ptr::from_ref(&tstrides).cast(),
                )
            });
        }
        if nrows <= u64::from(u32::MAX) && h.any_tid_hash {
            if let Some(hash) =
                sift_hybrid_tid_hash_single_pass(h, grans, sift_pg_base::guard::opt_slice(dir, grans.len()), nrows)
            {
                let len = hash.len() as u64;
                sift_part_add_section(
                    &mut secs,
                    &mut nsec,
                    CCrcSecInput::optional(
                        SEC_TID_HASH,
                        crate::guard::opt_slice(hash.into_raw().cast(), (len) as usize),
                    ),
                );
                ext_flags |= SIFT_PART_EXT_TID_HASH;
            }
        }
        for (tag, buf) in [(SEC_RANGE_ZONES, &rz), (SEC_VARIANT_EXC, &excs)] {
            if buf.len > 0 {
                sift_part_add_section(
                    &mut secs,
                    &mut nsec,
                    CCrcSecInput::optional(tag, crate::guard::opt_slice(buf.data.cast(), (buf.len) as usize)),
                );
            }
        }
        let fixed_inline = part_inline_sec_bytes(&secs[..nsec as usize]);
        pg_result(h.rel.as_ptr(), || {
            sift_rs_hyb_emit_aux_secs(
                h,
                grans,
                nrows,
                sift_f2d_limit_skip_off_max(),
                gtotal + dictsec.len,
                fixed_inline,
                all_concat,
                &mut secs,
                &mut nsec,
                &mut ext_flags,
            )
        });
        if sift_hybrid_rebuild_point_dir(h, grans, nrows, gtotal, &mut pointsec) {
            sift_part_add_section(
                &mut secs,
                &mut nsec,
                CCrcSecInput::optional(
                    SEC_POINT,
                    crate::guard::opt_slice(pointsec.data.cast(), (pointsec.len) as usize),
                ),
            );
        }
        let gen_val = sift_manifest_new_gen(h.rel.as_ptr(), 1);
        if !sp.kll.is_null() {
            add_kll_section(h, grans, gen_val, &mut secs, &mut nsec);
        }
        if let Some(draft_p) = draft.as_deref_mut().filter(|d| d.inline_ok && h.single_out && !d.populated) {
            let mut tmp_d: CSiftPartDesc = FromZeros::new_zeroed();
            tmp_d.part_gen = gen_val;
            tmp_d.ngranules = ng;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(h.out_cx.as_ptr());
            sift_transform_draft_capture_hybrid(&mut *draft_p, h, grans, nrows, all_concat, res, &tmp_d);
            drop(_mcxt);
            let ev = sift_transform_encode_inline(&mut *draft_p, ng);
            if !ev.is_empty() {
                if ((*draft_p).flags & SIFT_XFORM_F_COL_LINEAGE) != 0 {
                    sift_pg_base::pg::frame::pg_result(h.rel.as_ptr(), || {
                        sift_f2d_meta_upgrade_minor_try(h.rel, SIFT_F2_FMT_2_4, SIFT_F25_COL_LINEAGE_DIGEST)
                    });
                }
                sift_part_add_section(
                    &mut secs,
                    &mut nsec,
                    CCrcSecInput::optional(
                        SEC_TRANSFORM_EVENT,
                        crate::guard::opt_slice(ev.as_ptr(), (ev.len() as u64) as usize),
                    ),
                );
            }
        }
        if !h.has_draft || !h.fold.is_none() {
            let sources = hybrid_sources(h);
            let lin = if !h.has_draft {
                build_lineage(
                    h.rel,
                    h.spec,
                    sources,
                    h.fold,
                    res.aborted_dropped == 0 && h.single_out,
                    all_concat,
                    grans,
                    nrows,
                )
            } else {
                &[]
            };
            if h.has_draft || !lin.is_empty() {
                let gs = sift_compact_granule_state_build(h.rel, sources, h.fold);
                for (tag, bytes) in [(SEC_COMPACT_LINEAGE, lin), (SEC_GRANULE_STATE, gs)] {
                    if !bytes.is_empty() {
                        sift_part_add_section(
                            &mut secs,
                            &mut nsec,
                            CCrcSecInput::optional(
                                tag,
                                crate::guard::opt_slice(bytes.as_ptr(), (bytes.len() as u64) as usize),
                            ),
                        );
                    }
                }
            }
        }
        let mut tmin = [0i64; 2];
        let mut tmax = [0i64; 2];
        let tflags = part_zones_time_bounds(zones, ng as usize, &sp.time_cols, &mut tmin, &mut tmax);
        let mut pflags =
            SIFT_PART_FLAG_BUILT | if unfrozen { SIFT_PART_FLAG_UNFROZEN } else { SIFT_PART_FLAG_ALL_VISIBLE } | tflags;
        if h.split {
            pflags |= part_flag(h.cut, epoch_id);
        }
        let mut fill = HybFill {
            hx: h,
            grans,
            dir: sift_pg_base::guard::opt_slice(dir, grans.len()),
            res,
            at: 0,
            loaded: None,
            held_max: 0,
        };
        secs[fill_index].fill_arg = (&raw mut fill).cast();
        let inp = crate::storage::granule::part::write_abi::CPartIn {
            part_id: h.part_id as u32,
            _pad0: 0,
            part_gen: gen_val,
            level: u16::from(SIFT_MAX_PART_LEVEL),
            ncols: nc as u16,
            flags: pflags,
            nrows,
            ngranules: ng,
            granule_rows: (*dom_part).hdr().granule_rows,
            min_xid: pmin_u,
            max_xid: pmax_u,
            sections: secs.as_ptr().cast(),
            nsections: nsec,
            inline_extent_cap: -1,
            bulk_tail: true,
            fmt21_flags,
            ..sift_pg_base::zero::FromZeros::new_zeroed()
        };
        let mut d = sift_part_write(h.rel, &inp);
        let mut wb = fill.held_max + SIFT_PAGE_PAYLOAD as u64;
        drop(fill);
        d.ext_flags |= ext_flags;
        d.time_min = tmin;
        d.time_max = tmax;
        (d.key_lo, d.key_hi) = part_key_bounds(h, grans);
        if let Some(draft_p) = draft.filter(|d| h.single_out && !d.populated) {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(h.out_cx.as_ptr());
            sift_transform_draft_capture_hybrid(&mut *draft_p, h, grans, nrows, all_concat, res, &d);
            pg_result(h.rel.as_ptr(), || sift_corr_row_attach_draft(&mut *draft_p, &h.corr_buf));
            drop(_mcxt);
        }

        for s in &secs[..nsec as usize] {
            if s.fill.is_none() {
                wb += s.len;
            }
        }
        res.writer_bytes = res.writer_bytes.max(wb);
        if res.new_gen == 0 {
            res.new_gen = gen_val;
        }
        res.granules_written += u64::from(ng);
        res.bytes_out += d.nbytes;
        (crate::host::bindings().maint.sift_maint_objects)(d.nbytes);
        res.rows_out += nrows;
        d
    }
}
pub(crate) unsafe fn sift_hybrid_emit_side(
    h: &CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
    epoch_id: i64,
    res: &mut CSiftCompactResult,
    out: &mut Vec<CSiftPartDesc>,
    mut draft: Option<&mut crate::storage::compact::xform::draft::CSiftTransformDraft>,
) {
    unsafe {
        let (km_ncols, km_bytes) = (h.km.ncols, h.km.key_bytes);
        let lead_kind = if km_ncols > 0 { h.km.cols[0].kind } else { 0 };
        let mut cuts = [0u32; 64];
        let ncuts = sift_rs_hyb_choose_splits(km_ncols, lead_kind, km_bytes, grans, &mut cuts);
        let mut from = 0;
        for to in cuts[..ncuts].iter().map(|&c| c as usize).chain(core::iter::once(grans.len())) {
            if from < to {
                out.push(emit_subpart(h, &grans[from..to], epoch_id, res, draft.as_deref_mut()));
            }
            from = to;
        }
    }
}
