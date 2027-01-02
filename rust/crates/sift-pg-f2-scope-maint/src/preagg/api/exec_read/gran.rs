use super::*;
use crate::f2::preagg::common::host_alloc_array;
use sift_f2_preagg::spec_parse::mark_remaining_columns;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::alloc_typed;
fn apply_dv_selection(dg: Option<&CDvGran>, nrows: u16, selected: Option<&mut [bool]>) -> *mut bool {
    unsafe {
        let mut sel = selected.map_or(ptr::null_mut(), |s| s.as_mut_ptr());
        if let Some(dg) = dg {
            let mut dead = [0u64; SIFT_DV_MASK_WORDS];
            if sift_dv_mask64(dg, ptr::null_mut(), dead.as_mut_ptr()) > 0 {
                if sel.is_null() {
                    sel = callback_result(alloc_typed::<bool>(nrows.max(1) as usize, false));
                    sift_pg_base::guard::opt_slice_mut(sel, nrows as usize).fill(true);
                }
                for (r, keep) in opt_slice_mut(sel, nrows as usize).iter_mut().enumerate() {
                    if ((dead[r >> 6] >> (r & 63)) & 1) != 0 {
                        *keep = false;
                    }
                }
            }
        }
        sel
    }
}
#[cfg(feature = "testing")]
fn count_non_pred_leaves(want: &[bool], pred_want: &[bool]) -> i64 {
    want.iter().enumerate().filter(|&(c, &wanted)| wanted && (pred_want.is_empty() || !pred_want[c])).count() as i64
}
fn compute_passthrough_leaves(
    input: &CPreaggPartInput,
    spec: Option<&CPreaggIndexSpec>,
    view: &CGranuleView,
    gm: Option<&CColDeltaGranMap>,
    want: &[bool],
    pred_want: &[bool],
    dicts: &[*const SiftDictEnc],
) -> *mut bool {
    unsafe {
        let Some(spec) = spec else {
            return ptr::null_mut();
        };
        if spec.dict_leaves.is_null() || dicts.is_empty() {
            return ptr::null_mut();
        }
        let store = &*(*input.base).store;
        let ncols = store.spec.ncols as usize;
        let mut pass: *mut bool = ptr::null_mut();
        for leaf in sift_pg_base::pg::ast::bms_iter(spec.dict_leaves.cast()) {
            let ul = leaf as usize;
            let phys = if !input.remap.is_null() { c_int::from(*(*input.remap).phys.add(ul)) } else { leaf };
            if !want[ul]
                || (!pred_want.is_empty() && pred_want[ul])
                || bms_is_member(leaf, input.local_dicts.cast())
                || dicts[ul].is_null()
                || leaf_has_cd_patch(store, gm, leaf)
                || phys < 0
                || phys >= c_int::from((*view.hdr).nchunks) - 1
            {
                continue;
            }
            if !input.remap.is_null()
                && !(*input.remap).num64_scale.is_null()
                && *(*input.remap).num64_scale.add(ul) >= 0
            {
                continue;
            }
            let cref = &*(granule_hdr_chunk(view.hdr, (phys + 1) as usize));
            if (cref.enc & SIFT_ENC_MASK) != SIFT_CENC_DICT_CODE || (cref.enc & SIFT_ENC_PART_DICT) == 0 {
                continue;
            }
            if pass.is_null() {
                pass = host_alloc_array::<bool>(ncols, true);
            }
            opt_slice_mut(pass, ncols)[ul] = true;
        }
        pass
    }
}
fn decode_rowbuf_cols(
    input: &CPreaggPartInput,
    view: &CGranuleView,
    gm: Option<&CColDeltaGranMap>,
    layout: &CSiftPartSpec,
    col_want: &[bool],
    nrows: u16,
    rb_out: Option<&mut *mut CRowBuf>,
    cols_out: Option<&mut [CColIn]>,
) -> Result<bool, SiftError> {
    unsafe {
        let rb = sift_rowbuf_new(layout);
        sift_rowbuf_add_granule_cols(
            &mut *rb,
            view,
            layout,
            input.remap.as_ref(),
            0,
            c_int::from(nrows),
            Some(col_want),
        );
        if gm.is_some() && !cd_apply_rowbuf_exec(&mut *rb, &*((*input.base).store), gm, col_want, u32::from(nrows)) {
            return Ok(false);
        }
        if let Some(cols_out) = cols_out {
            sift_rowbuf_rows(&*rb, cols_out, layout)?;
        }
        if let Some(out) = rb_out {
            *out = rb;
        }
        Ok(true)
    }
}

fn eval_granule_selection(
    input: &CPreaggPartInput,
    base: &CDerivedBase,
    view: &CGranuleView,
    gm: Option<&CColDeltaGranMap>,
    layout: &CSiftPartSpec,
    want_mask: &[bool],
    dg: Option<&CDvGran>,
    nrows: u16,
    cols: &mut [CColIn],
) -> Result<Option<(*mut bool, c_int)>, SiftError> {
    unsafe {
        let mut rb = ptr::null_mut();
        if !decode_rowbuf_cols(input, view, gm, layout, want_mask, nrows, Some(&mut rb), Some(cols))? {
            return Ok(None);
        }
        let mut unknown = false;
        let sel = selected_rows(base, &*((*input).predicate), &*rb, &mut unknown);
        if unknown {
            return Ok(None);
        }
        let sel_slice = (!sel.is_null()).then(|| opt_slice_mut(sel, nrows as usize));
        let sel = apply_dv_selection(dg, nrows, sel_slice);
        let kept = if sel.is_null() {
            c_int::from(nrows)
        } else {
            opt_slice(sel, nrows as usize).iter().filter(|&&keep| keep).count() as c_int
        };
        Ok(Some((sel, kept)))
    }
}
pub(crate) unsafe fn read_granule_exec(
    input: *const CPreaggPartInput,
    spec: *const CPreaggIndexSpec,
    g: u32,
    gd: *const CSiftGranuleDesc,
    want: *const bool,
    phys_want: *const bool,
    pred_want: *const bool,
    pred_phys: *const bool,
    dicts: *const *const SiftDictEnc,
    images: Option<&mut Images<'_>>,
    cols: *mut CColIn,
    selection: &mut *const bool,
    nrows_out: *mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let gd_ref = &*gd;
        let input_ref = &*input;
        let (base, part) = (&*input_ref.base, input_ref.part);
        let layout = &(*base.store).spec;
        let dg = input_ref.dv.as_ref().and_then(|dv| sift_dv_granule(dv, g));
        let gm = if !input_ref.cd_map.is_null() {
            sift_col_delta_gran_map(input_ref.cd_map.cast(), g).cast::<CColDeltaGranMap>()
        } else {
            ptr::null()
        };
        let two_stage = !pred_want.is_null() && !pred_phys.is_null() && !(*input_ref.predicate).qual.is_null();
        let mut eb = sift_abi::SiftErrBuf::uninit_header();
        let bytes = crate::host::sift_host_alloc_huge(
            sift_f2c_current_mem_ctx(),
            gd_ref.data_len as usize,
            0,
            false,
            eb.as_mut_ptr(),
        )
        .cast::<c_char>();
        let ncols = layout.ncols.max(0) as usize;
        let evaluate = |view: &CGranuleView, mask: *const bool| {
            eval_granule_selection(
                input_ref,
                base,
                view,
                gm.as_ref(),
                layout,
                opt_slice(mask, ncols),
                dg,
                gd_ref.nrows,
                opt_slice_mut(cols, ncols),
            )
        };
        let (selected, kept);
        let view: CGranuleView;
        let pass: *mut bool;
        if two_stage {
            sift_part_read_granule_into(base.rel.as_ref(), part, g, pred_phys, gd, bytes);
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.base_granules_decoded += 1;
            }
            let view1 = sift_granule_open_part(base.rel.as_ref(), part, bytes, gd_ref.data_len, gd);
            let Some(result) = evaluate(&view1, pred_want)? else {
                return Ok(false);
            };
            (selected, kept) = result;
            if kept == 0 {
                #[cfg(feature = "testing")]
                {
                    sift_preagg_refresh_stats.pred_measure_decodes_skipped += count_non_pred_leaves(
                        opt_slice(want, layout.ncols.max(0) as usize),
                        opt_slice(pred_want, layout.ncols.max(0) as usize),
                    );
                }
                *selection = selected;
                sift_pg_base::guard::write_opt(nrows_out, 0);
                return Ok(true);
            }
            sift_part_read_granule_into(base.rel.as_ref(), part, g, phys_want, gd, bytes);
            view = sift_granule_open_part(base.rel.as_ref(), part, bytes, gd_ref.data_len, gd);
            pass = compute_passthrough_leaves(
                input_ref,
                spec.as_ref(),
                &view,
                gm.as_ref(),
                opt_slice(want, ncols),
                &[],
                opt_slice(dicts, ncols),
            );
            let rem_want = host_alloc_array::<bool>(ncols, true);
            let any_rem = mark_remaining_columns(
                opt_slice(want, ncols),
                opt_slice(pred_want, ncols),
                sift_pg_base::guard::some_slice(pass.cast_const(), ncols),
                sift_pg_base::guard::some_slice(layout.parent, ncols),
                opt_slice_mut(rem_want, ncols),
            );
            if any_rem {
                let rem_cols = host_alloc_array::<CColIn>(ncols, false);
                if !decode_rowbuf_cols(
                    input_ref,
                    &view,
                    gm.as_ref(),
                    layout,
                    opt_slice(rem_want, ncols),
                    gd_ref.nrows,
                    None,
                    Some(opt_slice_mut(rem_cols, ncols)),
                )? {
                    return Ok(false);
                }
                let rem_want_s = sift_pg_base::guard::opt_slice(rem_want, ncols);
                let rem_cols_s = sift_pg_base::guard::opt_slice(rem_cols, ncols);
                for c in 0..ncols {
                    if rem_want_s[c] {
                        *cols.add(c) = rem_cols_s[c];
                    }
                }
            }
        } else {
            sift_part_read_granule_into(base.rel.as_ref(), part, g, phys_want, gd, bytes);
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.base_granules_decoded += 1;
            }
            view = sift_granule_open_part(base.rel.as_ref(), part, bytes, gd_ref.data_len, gd);
            pass = compute_passthrough_leaves(
                input_ref,
                spec.as_ref(),
                &view,
                gm.as_ref(),
                opt_slice(want, ncols),
                opt_slice(pred_want, ncols),
                opt_slice(dicts, ncols),
            );
            let decode_want = if !pass.is_null() {
                let ncols = layout.ncols as usize;
                let dw = host_alloc_array::<bool>(ncols, false);
                sift_pg_base::guard::copy_opt(want, dw, ncols);
                for (decode, &skip) in opt_slice_mut(dw, ncols).iter_mut().zip(opt_slice(pass, ncols)) {
                    *decode &= !skip;
                }
                dw as *const bool
            } else {
                want
            };
            let Some(result) = evaluate(&view, decode_want)? else {
                return Ok(false);
            };
            (selected, kept) = result;
            #[cfg(feature = "testing")]
            if kept == 0 && !(*input_ref.predicate).qual.is_null() {
                sift_preagg_refresh_stats.pred_measure_decodes_unnecessary += count_non_pred_leaves(
                    opt_slice(want, layout.ncols.max(0) as usize),
                    opt_slice(pred_want, layout.ncols.max(0) as usize),
                );
            }
        }
        if !spec.is_null()
            && kept > 0
            && !encode_dictionaries(
                &*input,
                spec,
                &view,
                dicts,
                images,
                pass,
                cols,
                c_int::from(gd_ref.nrows),
                selected,
            )?
        {
            return Ok(false);
        }
        *selection = selected;
        if !nrows_out.is_null() {
            *nrows_out = if kept == 0 { 0 } else { c_int::from(gd_ref.nrows) };
        }
        Ok(true)
    }
}
pub(crate) fn image_cd_watch_exec(
    store: &CF2Store,
    local_dicts: Option<&sift_abi::PgBitmapset>,
    pred_attrs: Option<&sift_abi::PgBitmapset>,
    base: &CDerivedBase,
) -> u64 {
    unsafe {
        let mut watch = 0u64;
        for leaf in
            sift_pg_base::pg::ast::bms_iter(local_dicts.map_or(::core::ptr::null(), |r| r.as_ptr().cast_const()).cast())
        {
            let att = f2_delta_attnum(store, leaf);
            if att > 0 {
                watch |= cd_att_bit(att);
            }
        }
        for bit in
            sift_pg_base::pg::ast::bms_iter(pred_attrs.map_or(::core::ptr::null(), |r| r.as_ptr().cast_const()).cast())
        {
            let first = c_int::from(*(*base).leaf.offset((bit + FIRST_LOW_INVALID_HEAP_ATTNUM) as isize));
            let attno = c_int::from(*store.leaf_attno.add(first as usize));
            let end = first + sift_f2_store_attr_leaves(ptr::from_ref(store).cast(), attno);
            for lf in first..end {
                let att = f2_delta_attnum(store, lf);
                if att > 0 {
                    watch |= cd_att_bit(att);
                }
            }
        }
        watch
    }
}
pub(crate) unsafe fn delta_elem_layout_exec(
    cd: &crate::shared::SiftPreaggCubeDesc,
    v: &CGranuleView,
    rows: *const u16,
    nrows: u16,
    edim: *mut bool,
    emeas: *mut bool,
    edist: *mut bool,
    eenum: &mut bool,
    erows_out: &mut *mut u32,
    nerows_out: &mut u32,
    offsets_out: &mut *const u32,
    offsets_len_out: &mut u32,
) -> bool {
    unsafe {
        let cd = &*cd;
        let hdr = (*v).hdr;
        let nchunks = (*hdr).nchunks;
        let leaves_ok = |arr: &[u16], n: usize| -> bool { arr[..n].iter().all(|&lf| lf + 1 < nchunks) };
        if !leaves_ok(&cd.dim_leaf, usize::from(cd.ndims))
            || !leaves_ok(&cd.meas_leaf, usize::from(cd.nmeasures))
            || !leaves_ok(&cd.dist_leaf, usize::from(cd.ndistinct))
            || ((cd.flags & sift_f2_preagg::wire::SIFT_PCUBE_ELEM_ENUM) != 0 && cd.enum_leaf + 1 >= nchunks)
        {
            return false;
        }
        let is_elem =
            |lf: u16| -> bool { ((*granule_hdr_chunk(hdr, usize::from(lf) + 1)).flags & SIFT_CHUNK_ELEMS) != 0 };
        let mut group_leaf = cd.meas_leaf[0];
        for d in (0..usize::from(cd.ndims)).rev() {
            let lf = cd.dim_leaf[d];
            if is_elem(lf) {
                group_leaf = lf;
                break;
            }
        }
        let len_col = (*granule_hdr_chunk(hdr, usize::from(group_leaf) + 1)).flags >> SIFT_CHUNK_GROUP_SHIFT;
        let mark_elems = |arr: &[u16], n: usize, out: *mut bool| {
            let out_s = sift_pg_base::guard::opt_slice_mut(out, n);
            for i in 0..n {
                out_s[i] = is_elem(arr[i]);
            }
        };
        mark_elems(&cd.dim_leaf, usize::from(cd.ndims), edim);
        mark_elems(&cd.meas_leaf, usize::from(cd.nmeasures), emeas);
        mark_elems(&cd.dist_leaf, usize::from(cd.ndistinct), edist);
        if (cd.flags & sift_f2_preagg::wire::SIFT_PCUBE_ELEM_ENUM) != 0 {
            *eenum = is_elem(cd.enum_leaf);
        }
        let mut lay = CArrayLayout::default();
        let has_lay = sift_granule_array_layout(v, c_int::from(len_col), &mut lay);
        let mut total = 0u32;
        if has_lay {
            let rows_s = sift_pg_base::guard::opt_slice(rows, nrows as usize);
            for i in 0..(nrows as usize) {
                let r = rows_s[i] as usize;
                total += *lay.offsets.add(r + 1) - *lay.offsets.add(r);
            }
        }
        *nerows_out = total;
        *erows_out = ptr::null_mut();
        if total > 0 {
            let erows = host_alloc_array::<u32>(total as usize, false);
            let mut k = 0usize;
            for i in 0..(nrows as usize) {
                let r = *rows.add(i) as usize;
                for e in *lay.offsets.add(r)..*lay.offsets.add(r + 1) {
                    *erows.add(k) = e;
                    k += 1;
                }
            }
            *erows_out = erows;
        }
        *offsets_out = if has_lay { lay.offsets } else { ptr::null() };
        *offsets_len_out = if has_lay { u32::from((*hdr).nrows) + 1 } else { 0 };
        true
    }
}
pub(crate) unsafe fn gran_open_and_subtract_exec(
    base_rel: &sift_abi::HostRel,
    bpart: &CPart,
    gd: &CSiftGranuleDesc,
    g: u32,
    want: *const bool,
    cd: *const crate::shared::SiftPreaggCubeDesc,
    grans: *mut CPreaggGran,
    reads: *const c_void,
    ncubes: c_int,
    rows: *const u16,
    nrows: u16,
) -> bool {
    unsafe {
        let mut eb = sift_abi::SiftErrBuf::uninit_header();
        let gd_ref = &*gd;
        let bytes = crate::host::sift_host_alloc_huge(
            sift_f2c_current_mem_ctx(),
            gd_ref.data_len as usize,
            0,
            false,
            eb.as_mut_ptr(),
        )
        .cast::<c_char>();
        sift_part_read_granule_into(<*mut sift_abi::HostRel>::as_ref(base_rel.as_ptr()), bpart, g, want, gd, bytes);
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.base_granules_decoded += 1;
        }
        let v = sift_granule_open_part(
            <*mut sift_abi::HostRel>::as_ref(base_rel.as_ptr()),
            bpart,
            bytes,
            gd_ref.data_len,
            gd,
        );
        let mut ok = true;
        for k in 0..(ncubes as usize) {
            if !ok {
                break;
            }
            ok = sift_preagg_v2_subtract(
                cd.add(k),
                grans.add(k),
                (&raw const v),
                rows,
                nrows,
                reads.byte_add(k * 48).cast(),
            );
        }
        ok
    }
}
pub(crate) unsafe fn cd_fold_collect_corrs_exec(
    base: &CDerivedBase,
    bpart: &CPart,
    dir: *const CSiftGranuleDesc,
    part: &SiftPartDesc,
    cd_map: *const c_void,
    dv: *const CDv,
    want: *const bool,
    att_bloom: u64,
    input_leaves: Option<&sift_abi::PgBitmapset>,
    cd_digests: *mut CdDigest,
    gran_cx: &sift_abi::HostMemCtx,
    corr: &mut CorrRows,
    fold_rows_out: &mut u64,
    scanned_bytes_out: &mut u64,
) -> bool {
    unsafe {
        let base_ref = &*base;
        let part = &*part;
        let layout = &(*base_ref.store).spec;
        let pinput = CPreaggPartInput {
            base,
            part: bpart,
            remap: ptr::null(),
            predicate: ptr::null(),
            dv: ptr::null(),
            cd_map: ptr::null_mut(),
            local_dicts: ptr::null_mut(),
        };
        let phys_want = sift_preagg_physical_columns(&pinput, opt_slice(want, layout.ncols.max(0) as usize));

        let (mut dvi, mut fold_rows, mut scanned) = (0usize, 0u64, 0u64);
        let ng = (*bpart).hdr().ngranules;
        let cd_digests_s = sift_pg_base::guard::opt_slice_mut(cd_digests, (ng) as usize);
        for g in 0..ng {
            let gm = sift_col_delta_gran_map(cd_map.cast(), g).cast::<CColDeltaGranMap>();
            let mut dg: *const CDvGran = ptr::null();
            if !dv.is_null() {
                let dv = &*dv;
                let grans = sift_pg_base::guard::opt_slice(dv.gran, dv.ndirty as usize);
                dvi += grans[dvi..].iter().take_while(|x| x.granule_id < g).count();
                if let Some(entry) = grans.get(dvi)
                    && entry.granule_id == g
                {
                    dg = ptr::from_ref(entry);
                    dvi += 1;
                }
            }
            if gm.is_null() {
                continue;
            }
            cd_digests_s[g as usize] =
                cd_granule_digest_exec(gm.as_ref(), att_bloom, input_leaves, base_ref.store.as_ref());
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gran_cx.as_ptr());
            let rb = sift_rowbuf_new(layout);
            let gd = &opt_slice(dir, ng as usize)[g as usize];
            let bytes = callback_result(alloc_typed::<c_char>(gd.data_len.max(1) as usize, false));
            sift_part_read_granule_into(base_ref.rel.as_ref(), bpart, g, phys_want, gd, bytes);
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.base_granules_decoded += 1;
            }
            let view = sift_granule_open_part(base_ref.rel.as_ref(), bpart, bytes, gd.data_len, gd);
            sift_rowbuf_add_granule_cols(
                &mut *rb,
                &view,
                layout,
                None,
                0,
                c_int::from(gd.nrows),
                sift_pg_base::guard::some_slice(want, layout.ncols as usize),
            );
            let snap = sift_corr_row_snapshot_before_fold(corr, &*rb.cast());
            if !cd_apply_rowbuf_exec(
                &mut *rb,
                &*base_ref.store,
                gm.as_ref(),
                opt_slice(want, layout.ncols.max(0) as usize),
                u32::from(gd.nrows),
            ) {
                drop(_mcxt);
                return false;
            }
            let mut dead = Vec::new();
            if let Some(dg) = dg.as_ref().filter(|dg| dg.ndead > 0) {
                dead.resize(usize::from(gd.nrows).div_ceil(64), 0u64);
                for &row in opt_slice(dg.rows, dg.ndead as usize) {
                    let row = row as usize;
                    dead[row >> 6] |= 1u64 << (row & 63);
                }
            }
            sift_corr_row_diff_after_fold(corr, snap.as_ref(), &*rb.cast(), part.part_gen, g, 0, &dead);
            drop(_mcxt);
            MemoryContextReset(gran_cx.as_ptr());
            if corr.overflow {
                return false;
            }
            fold_rows += u64::from(gd.nrows);
            scanned += u64::from(gd.data_len);
        }
        *fold_rows_out = fold_rows;
        *scanned_bytes_out = scanned;
        true
    }
}
/// Applies changed columns to a section. Returns `None` if the section does not keep enough state for them.
///
/// # Safety
/// The changes are those of the part, and the current context outlives `'a`.
pub(crate) fn patch_cd_section_exec<'a>(
    spec: &CPreaggIndexSpec,
    section: &'a [u8],
    ngranules: u32,
    by_granule: bool,
    src_gen: u64,
    gran_hi: u32,
    corr: &CorrRows,
) -> Option<&'a [u8]> {
    unsafe {
        if !corr.corrs.is_empty() {
            let flt = SiftPreaggCorrFilterC {
                src_gen,
                gran_lo: 0,
                gran_hi,
                out_base: 0,
                apply_dv: false,
                apply_cd: true,
                reject_dv: false,
                _pad0: 0,
            };
            return sift_preagg_apply_corrections(
                spec,
                section,
                ptr::null(),
                ngranules,
                by_granule,
                (&corr.corrs, &corr.payload),
                &[flt],
            );
        }
        Some(section)
    }
}
