use super::*;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
unsafe fn apply_dv_selection(dg: *const CDvGran, nrows: u16, mut selected: *mut bool) -> *mut bool {
    unsafe {
        if !dg.is_null() {
            let mut dead = [0u64; SIFT_DV_MASK_WORDS];
            if sift_dv_mask64(dg, ptr::null_mut(), dead.as_mut_ptr()) > 0 {
                if selected.is_null() {
                    selected = host_alloc_bytes(nrows.max(1) as usize, false).cast::<bool>();
                    ptr::write_bytes(selected, 1, nrows as usize);
                }
                for (r, keep) in opt_slice_mut(selected, nrows as usize)
                    .iter_mut()
                    .enumerate()
                {
                    if ((dead[r >> 6] >> (r & 63)) & 1) != 0 {
                        *keep = false;
                    }
                }
            }
        }
        selected
    }
}
#[cfg(feature = "testing")]
fn count_non_pred_leaves(want: &[bool], pred_want: &[bool]) -> i64 {
    want.iter()
        .enumerate()
        .filter(|&(c, &wanted)| wanted && (pred_want.is_empty() || !pred_want[c]))
        .count() as i64
}
unsafe fn compute_passthrough_leaves(
    input: &CPreaggPartInput,
    spec: *const CPreaggIndexSpec,
    view: &CGranuleView,
    gm: *const CColDeltaGranMap,
    want: *const bool,
    pred_want: *const bool,
    dicts: *const *const SiftDictEnc,
) -> *mut bool {
    unsafe {
        if spec.is_null() || (*spec).dict_leaves.is_null() || dicts.is_null() {
            return ptr::null_mut();
        }
        let store = (*input.base).store;
        let ncols = (*store).spec.ncols as usize;
        let mut pass: *mut bool = ptr::null_mut();
        let mut leaf = -1;
        loop {
            leaf = bms_next_member((*spec).dict_leaves.cast(), leaf);
            if leaf < 0 {
                break;
            }
            let ul = leaf as usize;
            let phys = if !input.remap.is_null() {
                c_int::from(*(*input.remap).phys.add(ul))
            } else {
                leaf
            };
            if !*want.add(ul)
                || (!pred_want.is_null() && *pred_want.add(ul))
                || bms_is_member(leaf, input.local_dicts.cast())
                || (*dicts.add(ul)).is_null()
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
            let cref = granule_hdr_chunk(view.hdr, (phys + 1) as usize);
            if ((*cref).enc & SIFT_ENC_MASK) != SIFT_CENC_DICT_CODE
                || ((*cref).enc & SIFT_ENC_PART_DICT) == 0
            {
                continue;
            }
            if pass.is_null() {
                pass = host_alloc_bytes(ncols.max(1), true).cast::<bool>();
            }
            *pass.add(ul) = true;
        }
        pass
    }
}
struct DecodeRowbufColsArgs<'a0> {
    input: &'a0 CPreaggPartInput,
    view: *const CGranuleView,
    gm: *const CColDeltaGranMap,
    layout: *const CPartSpec,
    col_want: *const bool,
    nrows: u16,
    rb_out: *mut *mut CRowBuf,
    cols_out: *mut CColIn,
}
unsafe fn decode_rowbuf_cols(
    DecodeRowbufColsArgs {
        input,
        view,
        gm,
        layout,
        col_want,
        nrows,
        rb_out,
        cols_out,
    }: DecodeRowbufColsArgs<'_>,
) -> bool {
    unsafe {
        let rb = sift_rowbuf_new(layout);
        sift_rowbuf_add_granule_cols(
            rb,
            view,
            layout,
            input.remap,
            0,
            c_int::from(nrows),
            col_want,
        );
        if !gm.is_null()
            && !cd_apply_rowbuf_exec(rb, (*input.base).store, gm, col_want, u32::from(nrows))
        {
            return false;
        }
        if !cols_out.is_null() {
            let _ = sift_rowbuf_rows(rb, cols_out, layout as *const CPartSpec);
        }
        sift_pg_base::guard::write_opt(rb_out, rb);
        true
    }
}
struct EvalGranuleSelectionArgs<'a0, 'a1> {
    dg: *const CDvGran,
    nrows: u16,
    cols: *mut CColIn,
    sel_out: &'a0 mut *mut bool,
    kept_out: &'a1 mut c_int,
}
impl<'a0, 'a1> EvalGranuleSelectionArgs<'a0, 'a1> {
    #[inline(always)]
    fn new(
        dg: *const CDvGran,
        nrows: u16,
        cols: *mut CColIn,
        sel_out: &'a0 mut *mut bool,
        kept_out: &'a1 mut c_int,
    ) -> Self {
        Self {
            dg,
            nrows,
            cols,
            sel_out,
            kept_out,
        }
    }
}

unsafe fn eval_granule_selection(
    input: *const CPreaggPartInput,
    base: *const CDerivedBase,
    view: &CGranuleView,
    gm: *const CColDeltaGranMap,
    layout: *const CPartSpec,
    want_mask: *const bool,
    EvalGranuleSelectionArgs {
        dg,
        nrows,
        cols,
        sel_out,
        kept_out,
    }: EvalGranuleSelectionArgs<'_, '_>,
) -> bool {
    unsafe {
        let mut rb = ptr::null_mut();
        if !decode_rowbuf_cols(DecodeRowbufColsArgs {
            input: &*(input),
            view,
            gm,
            layout,
            col_want: want_mask,
            nrows,
            rb_out: &mut rb,
            cols_out: cols,
        }) {
            return false;
        }
        let mut unknown = false;
        let sel = selected_rows(base, (*input).predicate, rb, &mut unknown);
        if unknown {
            return false;
        }
        let sel = apply_dv_selection(dg, nrows, sel);
        *sel_out = sel;
        *kept_out = if sel.is_null() {
            c_int::from(nrows)
        } else {
            opt_slice(sel, nrows as usize)
                .iter()
                .filter(|&&keep| keep)
                .count() as c_int
        };
        true
    }
}
pub(crate) struct ReadGranuleExecArgs<'a0> {
    pub(crate) input: *const CPreaggPartInput,
    pub(crate) spec: *const CPreaggIndexSpec,
    pub(crate) g: u32,
    pub(crate) gd: *const CSiftGranuleDesc,
    pub(crate) want: *const bool,
    pub(crate) phys_want: *const bool,
    pub(crate) pred_want: *const bool,
    pub(crate) pred_phys: *const bool,
    pub(crate) dicts: *const *const SiftDictEnc,
    pub(crate) images: *mut c_void,
    pub(crate) cols: *mut CColIn,
    pub(crate) selection: &'a0 mut *const bool,
    pub(crate) nrows_out: *mut c_int,
    pub(crate) rem_want_cb:
        unsafe fn(*const bool, *const bool, *const bool, *const i16, c_int, *mut bool, *mut bool),
}
pub(crate) unsafe fn read_granule_exec(
    ReadGranuleExecArgs {
        input,
        spec,
        g,
        gd,
        want,
        phys_want,
        pred_want,
        pred_phys,
        dicts,
        images,
        cols,
        selection,
        nrows_out,
        rem_want_cb,
    }: ReadGranuleExecArgs<'_>,
) -> bool {
    unsafe {
        let (base, part) = ((*input).base, (*input).part);
        let layout = &(*(*base).store).spec;
        let dg = if !(*input).dv.is_null() {
            sift_dv_granule((*input).dv, g)
        } else {
            ptr::null()
        };
        let gm = if !(*input).cd_map.is_null() {
            sift_col_delta_gran_map((*input).cd_map.cast(), g).cast::<CColDeltaGranMap>()
        } else {
            ptr::null()
        };
        let two_stage =
            !pred_want.is_null() && !pred_phys.is_null() && !(*(*input).predicate).qual.is_null();
        let bytes = MemoryContextAllocHuge(sift_f2c_current_mem_ctx(), (*gd).data_len as usize)
            .cast::<c_char>();
        let mut selected = ptr::null_mut();
        let mut kept = c_int::from((*gd).nrows);
        let view: CGranuleView;
        let pass: *mut bool;
        if two_stage {
            sift_part_read_granule_into((*base).rel, part, g, pred_phys, gd, bytes);
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.base_granules_decoded += 1;
            }
            let view1 = sift_granule_open_part((*base).rel, part, bytes, (*gd).data_len, gd);
            if !eval_granule_selection(
                input,
                base,
                &view1,
                gm,
                layout,
                pred_want,
                EvalGranuleSelectionArgs::new(dg, (*gd).nrows, cols, &mut selected, &mut kept),
            ) {
                return false;
            }
            if kept == 0 {
                #[cfg(feature = "testing")]
                {
                    sift_preagg_refresh_stats.pred_measure_decodes_skipped += count_non_pred_leaves(
                        opt_slice(want, layout.ncols as usize),
                        opt_slice(pred_want, layout.ncols as usize),
                    );
                }
                *selection = selected;
                sift_pg_base::guard::write_opt(nrows_out, 0);
                return true;
            }
            sift_part_read_granule_into((*base).rel, part, g, phys_want, gd, bytes);
            view = sift_granule_open_part((*base).rel, part, bytes, (*gd).data_len, gd);
            pass = compute_passthrough_leaves(&*(input), spec, &view, gm, want, ptr::null(), dicts);
            let ncols = layout.ncols as usize;
            let rem_want = host_alloc_bytes(ncols.max(1), true).cast::<bool>();
            let mut any_rem = false;
            rem_want_cb(
                want,
                pred_want,
                pass,
                layout.parent,
                layout.ncols,
                rem_want,
                &mut any_rem,
            );
            if any_rem {
                let rem_cols =
                    host_alloc_bytes(ncols.max(1) * size_of::<CColIn>(), false).cast::<CColIn>();
                if !decode_rowbuf_cols(DecodeRowbufColsArgs {
                    input: &*(input),
                    view: &view,
                    gm,
                    layout,
                    col_want: rem_want,
                    nrows: (*gd).nrows,
                    rb_out: ptr::null_mut(),
                    cols_out: rem_cols,
                }) {
                    return false;
                }
                for c in 0..ncols {
                    if *rem_want.add(c) {
                        *cols.add(c) = *rem_cols.add(c);
                    }
                }
            }
        } else {
            sift_part_read_granule_into((*base).rel, part, g, phys_want, gd, bytes);
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.base_granules_decoded += 1;
            }
            view = sift_granule_open_part((*base).rel, part, bytes, (*gd).data_len, gd);
            pass = compute_passthrough_leaves(&*(input), spec, &view, gm, want, pred_want, dicts);
            let decode_want = if !pass.is_null() {
                let ncols = layout.ncols as usize;
                let dw = host_alloc_bytes(ncols.max(1), false).cast::<bool>();
                ptr::copy_nonoverlapping(want, dw, ncols);
                for (decode, &skip) in opt_slice_mut(dw, ncols)
                    .iter_mut()
                    .zip(opt_slice(pass, ncols))
                {
                    *decode &= !skip;
                }
                dw as *const bool
            } else {
                want
            };
            if !eval_granule_selection(
                input,
                base,
                &view,
                gm,
                layout,
                decode_want,
                EvalGranuleSelectionArgs::new(dg, (*gd).nrows, cols, &mut selected, &mut kept),
            ) {
                return false;
            }
            #[cfg(feature = "testing")]
            if kept == 0 && !(*(*input).predicate).qual.is_null() {
                sift_preagg_refresh_stats.pred_measure_decodes_unnecessary += count_non_pred_leaves(
                    opt_slice(want, layout.ncols as usize),
                    opt_slice(pred_want, layout.ncols as usize),
                );
            }
        }
        if !spec.is_null()
            && kept > 0
            && !encode_dictionaries(EncodeDictionariesArgs {
                input,
                spec,
                view: &view,
                dicts,
                images,
                passthrough: pass,
                cols,
                nrows: c_int::from((*gd).nrows),
                selected,
            })
        {
            return false;
        }
        *selection = selected;
        if !nrows_out.is_null() {
            *nrows_out = if kept == 0 {
                0
            } else {
                c_int::from((*gd).nrows)
            };
        }
        true
    }
}
pub(crate) unsafe fn image_cd_watch_exec(
    store: *const CF2Store,
    local_dicts: *const sift_abi::PgBitmapset,
    pred_attrs: *const sift_abi::PgBitmapset,
    base: *const CDerivedBase,
) -> u64 {
    unsafe {
        let (mut watch, mut leaf) = (0u64, -1);
        loop {
            leaf = bms_next_member(local_dicts.cast(), leaf);
            if leaf < 0 {
                break;
            }
            let att = f2_delta_attnum(store, leaf);
            if att > 0 {
                watch |= cd_att_bit(att);
            }
        }
        let mut bit = -1;
        loop {
            bit = bms_next_member(pred_attrs.cast(), bit);
            if bit < 0 {
                break;
            }
            let first = c_int::from(
                *(*base)
                    .leaf
                    .offset((bit + FIRST_LOW_INVALID_HEAP_ATTNUM) as isize),
            );
            let attno = c_int::from(*(*store).leaf_attno.add(first as usize));
            let end = first + sift_f2_store_attr_leaves(store.cast(), attno);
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
pub(crate) struct DeltaElemLayoutExecArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) cd: *const crate::shared::SiftPreaggCubeDesc,
    pub(crate) v: *const CGranuleView,
    pub(crate) rows: *const u16,
    pub(crate) nrows: u16,
    pub(crate) edim: *mut bool,
    pub(crate) emeas: *mut bool,
    pub(crate) edist: *mut bool,
    pub(crate) eenum: &'a0 mut bool,
    pub(crate) erows_out: &'a1 mut *mut u32,
    pub(crate) nerows_out: &'a2 mut u32,
    pub(crate) offsets_out: &'a3 mut *const u32,
    pub(crate) offsets_len_out: &'a4 mut u32,
}
pub(crate) unsafe fn delta_elem_layout_exec(
    DeltaElemLayoutExecArgs {
        cd,
        v,
        rows,
        nrows,
        edim,
        emeas,
        edist,
        eenum,
        erows_out,
        nerows_out,
        offsets_out,
        offsets_len_out,
    }: DeltaElemLayoutExecArgs<'_, '_, '_, '_, '_>,
) -> bool {
    unsafe {
        let hdr = (*v).hdr;
        let nchunks = (*hdr).nchunks;
        let leaves_ok =
            |arr: &[u16], n: usize| -> bool { arr[..n].iter().all(|&lf| lf + 1 < nchunks) };
        if !leaves_ok(&(*cd).dim_leaf, usize::from((*cd).ndims))
            || !leaves_ok(&(*cd).meas_leaf, usize::from((*cd).nmeasures))
            || !leaves_ok(&(*cd).dist_leaf, usize::from((*cd).ndistinct))
            || (((*cd).flags & sift_f2_preagg::wire::SIFT_PCUBE_ELEM_ENUM) != 0
                && (*cd).enum_leaf + 1 >= nchunks)
        {
            return false;
        }
        let is_elem = |lf: u16| -> bool {
            ((*granule_hdr_chunk(hdr, usize::from(lf) + 1)).flags & SIFT_CHUNK_ELEMS) != 0
        };
        let mut group_leaf = (*cd).meas_leaf[0];
        for d in (0..usize::from((*cd).ndims)).rev() {
            let lf = (*cd).dim_leaf[d];
            if is_elem(lf) {
                group_leaf = lf;
                break;
            }
        }
        let len_col =
            (*granule_hdr_chunk(hdr, usize::from(group_leaf) + 1)).flags >> SIFT_CHUNK_GROUP_SHIFT;
        let mark_elems = |arr: &[u16], n: usize, out: *mut bool| {
            for i in 0..n {
                *out.add(i) = is_elem(arr[i]);
            }
        };
        mark_elems(&(*cd).dim_leaf, usize::from((*cd).ndims), edim);
        mark_elems(&(*cd).meas_leaf, usize::from((*cd).nmeasures), emeas);
        mark_elems(&(*cd).dist_leaf, usize::from((*cd).ndistinct), edist);
        if ((*cd).flags & sift_f2_preagg::wire::SIFT_PCUBE_ELEM_ENUM) != 0 {
            *eenum = is_elem((*cd).enum_leaf);
        }
        let mut lay = CArrayLayout::default();
        let has_lay = sift_granule_array_layout(v, c_int::from(len_col), &mut lay);
        let mut total = 0u32;
        if has_lay {
            for i in 0..(nrows as usize) {
                let r = *rows.add(i) as usize;
                total += *lay.offsets.add(r + 1) - *lay.offsets.add(r);
            }
        }
        *nerows_out = total;
        *erows_out = ptr::null_mut();
        if total > 0 {
            let erows = host_alloc_bytes((total as usize) * size_of::<u32>(), false).cast::<u32>();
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
        *offsets_len_out = if has_lay {
            u32::from((*hdr).nrows) + 1
        } else {
            0
        };
        true
    }
}
pub(crate) struct GranOpenAndSubtractExecArgs {
    pub(crate) base_rel: *mut sift_abi::HostRel,
    pub(crate) bpart: *const CPart,
    pub(crate) gd: *const CSiftGranuleDesc,
    pub(crate) g: u32,
    pub(crate) want: *const bool,
    pub(crate) cd: *const crate::shared::SiftPreaggCubeDesc,
    pub(crate) grans: *mut CPreaggGran,
    pub(crate) reads: *const c_void,
    pub(crate) ncubes: c_int,
    pub(crate) rows: *const u16,
    pub(crate) nrows: u16,
}
pub(crate) unsafe fn gran_open_and_subtract_exec(
    GranOpenAndSubtractExecArgs {
        base_rel,
        bpart,
        gd,
        g,
        want,
        cd,
        grans,
        reads,
        ncubes,
        rows,
        nrows,
    }: GranOpenAndSubtractExecArgs,
) -> bool {
    unsafe {
        let bytes = MemoryContextAllocHuge(sift_f2c_current_mem_ctx(), (*gd).data_len as usize)
            .cast::<c_char>();
        sift_part_read_granule_into(base_rel, bpart, g, want, gd, bytes);
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.base_granules_decoded += 1;
        }
        let v = sift_granule_open_part(base_rel, bpart, bytes, (*gd).data_len, gd);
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
pub(crate) struct CdFoldCollectCorrsExecArgs<'a0, 'a1> {
    pub(crate) base: *const CDerivedBase,
    pub(crate) bpart: *const CPart,
    pub(crate) dir: *const CSiftGranuleDesc,
    pub(crate) part: *const SiftPartDesc,
    pub(crate) cd_map: *const c_void,
    pub(crate) dv: *const CDv,
    pub(crate) want: *const bool,
    pub(crate) att_bloom: u64,
    pub(crate) input_leaves: *const sift_abi::PgBitmapset,
    pub(crate) cd_digests: *mut SiftPreaggCdDigestC,
    pub(crate) work_cx: *mut sift_abi::HostMemCtx,
    pub(crate) gran_cx: *mut sift_abi::HostMemCtx,
    pub(crate) corr: *mut CCorrRowBuf,
    pub(crate) fold_rows_out: &'a0 mut u64,
    pub(crate) scanned_bytes_out: &'a1 mut u64,
}
pub(crate) unsafe fn cd_fold_collect_corrs_exec(
    CdFoldCollectCorrsExecArgs {
        base,
        bpart,
        dir,
        part,
        cd_map,
        dv,
        want,
        att_bloom,
        input_leaves,
        cd_digests,
        work_cx,
        gran_cx,
        corr,
        fold_rows_out,
        scanned_bytes_out,
    }: CdFoldCollectCorrsExecArgs<'_, '_>,
) -> bool {
    unsafe {
        let layout = &(*(*base).store).spec;
        let pinput = CPreaggPartInput {
            base,
            part: bpart,
            remap: ptr::null(),
            predicate: ptr::null(),
            dv: ptr::null(),
            cd_map: ptr::null_mut(),
            local_dicts: ptr::null_mut(),
        };
        let phys_want = sift_preagg_physical_columns((&raw const pinput).cast(), want);
        sift_corr_row_init(corr, (*base).rel, work_cx);
        (*corr).enabled = true;
        let (mut dvi, mut fold_rows, mut scanned) = (0, 0u64, 0u64);
        let ng = (*bpart).hdr.ngranules;
        for g in 0..ng {
            let gm = sift_col_delta_gran_map(cd_map.cast(), g).cast::<CColDeltaGranMap>();
            let mut dg: *const CDvGran = ptr::null();
            if !dv.is_null() {
                while dvi < (*dv).ndirty && (*(*dv).gran.add(dvi as usize)).granule_id < g {
                    dvi += 1;
                }
                if dvi < (*dv).ndirty && (*(*dv).gran.add(dvi as usize)).granule_id == g {
                    dg = (*dv).gran.add(dvi as usize);
                    dvi += 1;
                }
            }
            if gm.is_null() {
                continue;
            }
            *cd_digests.add(g as usize) =
                cd_granule_digest_exec(gm, att_bloom, input_leaves, (*base).store);
            let saved = MemoryContextSwitchTo(gran_cx);
            let rb = sift_rowbuf_new(layout);
            let gd = dir.add(g as usize);
            let bytes = host_alloc_bytes((*gd).data_len.max(1) as usize, false).cast::<c_char>();
            sift_part_read_granule_into((*base).rel, bpart, g, phys_want, gd, bytes);
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.base_granules_decoded += 1;
            }
            let view = sift_granule_open_part((*base).rel, bpart, bytes, (*gd).data_len, gd);
            sift_rowbuf_add_granule_cols(
                rb,
                &view,
                layout,
                ptr::null(),
                0,
                c_int::from((*gd).nrows),
                want,
            );
            let snap = sift_corr_row_snapshot_before_fold(
                corr,
                rb.cast(),
                (*part).part_gen,
                g,
                ptr::null_mut(),
            );
            if !cd_apply_rowbuf_exec(rb, (*base).store, gm, want, u32::from((*gd).nrows)) {
                MemoryContextSwitchTo(saved);
                return false;
            }
            let mut dead: *mut *mut u64 = ptr::null_mut();
            if !dg.is_null() && (*dg).ndead > 0 {
                dead = host_alloc_bytes((ng as usize) * size_of::<*mut u64>(), true).cast();
                let words = ((u32::from((*gd).nrows) + 63) / 64) as usize;
                let bits = host_alloc_bytes(words.max(1) * size_of::<u64>(), true).cast::<u64>();
                for k in 0..((*dg).ndead as usize) {
                    let row = *(*dg).rows.add(k) as usize;
                    *bits.add(row >> 6) |= 1u64 << (row & 63);
                }
                *dead.add(g as usize) = bits;
            }
            sift_corr_row_diff_after_fold(
                corr,
                snap,
                rb.cast(),
                (*part).part_gen,
                g,
                0,
                dead.cast(),
            );
            MemoryContextSwitchTo(saved);
            MemoryContextReset(gran_cx);
            if (*corr).overflow {
                return false;
            }
            fold_rows += u64::from((*gd).nrows);
            scanned += u64::from((*gd).data_len);
        }
        *fold_rows_out = fold_rows;
        *scanned_bytes_out = scanned;
        true
    }
}
pub(crate) struct PatchCdSectionExecArgs<'a0, 'a1, 'a2> {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) spec: *const CPreaggIndexSpec,
    pub(crate) in_data: *const c_void,
    pub(crate) in_len: u64,
    pub(crate) ngranules: u32,
    pub(crate) by_granule: bool,
    pub(crate) src_gen: u64,
    pub(crate) gran_hi: u32,
    pub(crate) corr: &'a0 CCorrRowBuf,
    pub(crate) out_data: &'a1 mut *mut c_void,
    pub(crate) out_len: &'a2 mut u64,
}
pub(crate) unsafe fn patch_cd_section_exec(
    PatchCdSectionExecArgs {
        index,
        spec,
        in_data,
        in_len,
        ngranules,
        by_granule,
        src_gen,
        gran_hi,
        corr,
        out_data,
        out_len,
    }: PatchCdSectionExecArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        if corr.ncorrs > 0 {
            let corrs = CTransformPreaggCorrs {
                complete: true,
                _pad0: [0; 7],
                max_seq: 0,
                ncorrs: corr.ncorrs,
                _pad1: 0,
                corrs: corr.corrs.cast(),
                payload: corr.payload,
                payload_bytes: corr.payload_len,
                _pad2: 0,
            };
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
            return sift_preagg_apply_corrections(SiftPreaggApplyCorrectionsArgs {
                _index: index.cast(),
                spec: spec.cast(),
                pa_data: in_data,
                pa_len: in_len,
                dicts: ptr::null(),
                ncols: (*spec).plan.ncols,
                ngranules,
                by_granule,
                corrs: (&raw const corrs).cast(),
                filters: &flt,
                nfilters: 1,
                out_data,
                out_len,
            });
        }
        *out_data = in_data.cast_mut();
        *out_len = in_len;
        true
    }
}
pub(crate) struct DvPredBeginExecArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) base: *const CDerivedBase,
    pub(crate) bpart: *const CPart,
    pub(crate) spec: *const CPreaggIndexSpec,
    pub(crate) pred_buf: &'a0 mut CDerivedPredicate,
    pub(crate) pred_want_out: &'a1 mut *mut bool,
    pub(crate) pred_phys_out: &'a2 mut *mut bool,
    pub(crate) input_buf: &'a3 mut CPreaggPartInput,
}
pub(crate) unsafe fn dv_pred_begin_exec(
    DvPredBeginExecArgs {
        heap,
        base,
        bpart,
        spec,
        pred_buf,
        pred_want_out,
        pred_phys_out,
        input_buf,
    }: DvPredBeginExecArgs<'_, '_, '_, '_>,
) {
    unsafe {
        *pred_buf = sift_derived_predicate_begin(heap, (*spec).predicate.cast());
        let ncols = (*spec).plan.ncols as usize;
        *pred_want_out = host_alloc_bytes(ncols.max(1), true).cast::<bool>();
        let tmp = CPreaggPartInput {
            base,
            part: bpart,
            remap: ptr::null(),
            predicate: pred_buf,
            dv: ptr::null(),
            cd_map: ptr::null_mut(),
            local_dicts: ptr::null_mut(),
        };
        sift_preagg_want_predicate((&raw const tmp).cast(), *pred_want_out);
        *pred_phys_out = sift_preagg_physical_columns((&raw const tmp).cast(), *pred_want_out);
        *input_buf = tmp;
    }
}
pub(crate) unsafe fn dv_pred_end_exec(pred_buf: *mut CDerivedPredicate) {
    unsafe { sift_derived_predicate_end(pred_buf.cast()) }
}
pub(crate) unsafe fn dv_state_append_exec(
    build: *mut SiftDerivedBuildPrefix,
    base_rel: *mut sift_abi::HostRel,
    part: *const SiftPartDesc,
    part_id: u32,
    grans: *const CPreaggDvGran,
    ngrans: c_int,
) {
    unsafe {
        let mut st = (*build).am_state.cast::<CPreaggDvState>();
        let max_deltas = (PG_MAX_ALLOC_SIZE / size_of::<CPreaggDvPart>()) as c_int;
        if st.is_null() {
            st = host_alloc_bytes(size_of::<CPreaggDvState>(), true).cast();
            (*build).am_state = st.cast();
            (*st).base_rel = base_rel.cast();
        }
        if (*st).ndeltas == (*st).cap {
            (*st).cap = ((*st).cap * 2).max(4).min(max_deltas);
            (*st).deltas = sift_host_preagg_repalloc(
                (*st).deltas.cast(),
                ((*st).cap as usize) * size_of::<CPreaggDvPart>(),
            )
            .cast();
        }
        let dst = (*st).deltas.add((*st).ndeltas as usize);
        (*st).ndeltas += 1;
        let ng = ngrans as usize;
        let dst_grans =
            host_alloc_bytes(ng.max(1) * size_of::<CPreaggDvGran>(), false).cast::<CPreaggDvGran>();
        *dst = CPreaggDvPart {
            desc: *part,
            part_id,
            ngrans,
            grans: dst_grans,
        };
        for (k, src_g) in sift_pg_base::guard::opt_slice(grans, ng).iter().enumerate() {
            let nr = src_g.nrows as usize;
            let rows = host_alloc_bytes(nr.max(1) * size_of::<u16>(), false).cast::<u16>();
            if nr > 0 {
                ptr::copy_nonoverlapping(src_g.rows, rows, nr);
            }
            *dst_grans.add(k) = CPreaggDvGran {
                granule: src_g.granule,
                nrows: src_g.nrows,
                _pad0: 0,
                rows,
            };
        }
    }
}
