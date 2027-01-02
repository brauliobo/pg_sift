use super::*;
use sift_f2_l0::stage::Cursor;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;

/// Keeps that the heap has deleted row `tid`, but a snapshot may still see it.
fn note_ended(w: &mut StreamWriter<'_>, ended: CPendDelRec) -> Result<(), SiftError> {
    unsafe {
        if w.nended == w.ended_cap {
            let cap = (w.ended_cap * 2).max(256);
            let bytes = cap as usize * size_of::<CPendDelRec>();
            let _in = sift_pg_base::pg::PgMcxtGuard::switch(w.cx);
            w.ended = if w.ended.is_null() {
                scope_alloc(bytes, false)?.leak().as_mut_ptr().cast()
            } else {
                sift_pg_base::pg::grow_typed(w.ended, cap as usize)?
            };
            w.ended_cap = cap;
        }
        opt_slice_mut(w.ended, w.ended_cap as usize)[w.nended as usize] = ended;
        w.nended += 1;
        Ok(())
    }
}

/// Adds `row` to the part, behind the rows before it.
///
/// # Safety
/// `writer` must be open.
pub(crate) fn sift_r3_part_stream_push_cursor_row<At: Copy>(
    w: &mut StreamWriter<'_>,
    row: &Cursor<At>,
) -> Result<(), SiftError> {
    unsafe {
        let bytes = row.text_bytes() as u64;
        let rows = &*w.gbuf;
        let mut is_full = rows.len() >= w.granule_rows || w.gbuf_str_bytes + bytes > w.granule_bytes;
        for group in 0..rows.layout().groups().len() {
            let elems = row.elem_count(group);
            crate::f2::storage::granule::part::write::sift_r3_row_elems_fit(elems as u64)?;
            is_full |= rows.elem_count(group) + elems > w.granule_rows;
        }
        if is_full && !rows.is_empty() {
            stream_flush_granule_impl(w)?;
        }
        if let Some((xmax, cmax)) = row.deleted() {
            note_ended(w, CPendDelRec { tid: row.tid(), xmax, cmax })?;
        }
        (*w.gbuf).push(row.head(), *row.key(), row)?;
        w.gbuf_str_bytes += bytes;
        Ok(())
    }
}

/// Begins a part of `range`.
///
/// # Safety
/// `shared` must be null or live for as long as the writer, and the build must outlive it.
pub(crate) fn sift_r3_part_stream_begin<'a>(
    build: &mut Build<'_>,
    range: usize,
    shared: Option<&'a CBuildSharedCodecs>,
    estimate: Estimate,
) -> Result<sift_pg_base::pg::PgBox<'a, StreamWriter<'a>>, SiftError> {
    unsafe {
        let cur_cx = sift_r3_mcxt_current();
        let cx = bs_allocset_create(cur_cx.as_ref(), c"sift f2 stream writer")?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        use sift_pg_base::pg::{McxtOps, McxtRef};
        let mut writer = McxtRef::from_raw(cx).boxed(StreamWriter::new_zeroed())?;
        let w = &mut *writer;
        let (f, est_rows) = (core::ptr::from_ref(build.f()), estimate.rows as u64);
        let spec = &(*f).spec;
        let nc = (*f).ncols.max(1);
        w.rel = build.index.as_ptr();
        w.rel_info = f;
        w.part_id = build.ranges[range].id as u32;
        w.part_gen = build.part_gen(range)?;
        w.level = SIFT_MAX_PART_LEVEL;
        w.tier = SIFT_TIER_COLD_L2;
        w.budget = build.budget;
        w.granule_rows = sift_r3_bs_granule_rows() as usize;
        let most = (crate::f2::storage::common::MAX_ALLOC_SIZE / 4) as i64;
        w.granule_bytes = crate::c::limit_of(c"granule_bytes_max", most) as u64;
        w.shared = shared;
        w.cx = cx;
        w.granule_cx = bs_allocset_create(cx.as_ref(), c"sift f2 stream granule")?;
        (w.gbuf, _) = pg_own_box(cx, new_rows(spec)?)?;
        w.chunk_bodies =
            scope_alloc(((nc + 1) as usize) * core::mem::size_of::<CPartBuf>(), true)?.leak().as_mut_ptr().cast();
        w.chunk_refs =
            scope_alloc(((nc + 1) as usize) * core::mem::size_of::<CChunkRef>(), true)?.leak().as_mut_ptr().cast();
        w.dcodes = scope_alloc((nc as usize) * core::mem::size_of::<CPartBuf>(), true)?.leak().as_mut_ptr().cast();
        w.dict_seen = scope_alloc((nc as usize) * 8, true)?.leak().as_mut_ptr().cast();
        for b in opt_slice_mut(w.chunk_bodies, nc as usize + 1) {
            buf_recycle(b)?;
        }
        buf_recycle(&mut w.granule_enc)?;
        w.est_rows = est_rows;
        w.est_pages = payload_pages(estimate.bytes as u64).max(64);
        w.extlist_blk = INVALID_BLOCK_NUMBER;
        w.hdr_blk = INVALID_BLOCK_NUMBER;
        let ids = opt_slice(spec.col_ids.cast(), spec.ncol_ids.max(0) as usize);
        w.range_types = crate::storage::abi::granule::sift_f2d_gran_range_zone_types(
            sift_pg_base::view::require_ref(w.rel, "build index")?,
            ids,
        );
        w.col_stats = crate::f2::storage::meta::stats::sift_col_stats_begin((*f).ncols as u16).cast();
        if !w.rel.is_null() {
            let minor = sift_r3_saux_meta_minor(sift_pg_base::pg::held(w.rel))?;
            if minor >= u32::from(SIFT_F2_FMT_2_4) {
                w.mstats = crate::f2::storage::meta::mstats_build::sift_mstats_begin((*f).ncols as u16).cast();
                if spec.time_cols[0] > 0 {
                    w.daymask = crate::f2::storage::meta::daymask::sift_daymask_begin(
                        (spec.time_cols[0] - 1) as u16,
                        build.rel.time_unit[0] as i32 == 1,
                    )
                    .cast();
                }
            }
        }
        let has_km =
            crate::f2::storage::part::marks::sift_f2_rel_key_spec(f.cast(), ptr::from_mut(&mut w.km_spec).cast());
        w.has_km_spec = has_km;
        if has_km {
            let km =
                crate::f2::storage::meta::key_marks::sift_key_marks_begin(&*ptr::from_ref(&w.km_spec).cast(), true)
                    .map_or(ptr::null_mut(), sift_pg_base::pg::PgBox::into_raw);
            w.km_builder = km;
            if !w.rel.is_null() {
                let minor = sift_r3_saux_meta_minor(sift_pg_base::pg::held(w.rel))?;
                if minor >= u32::from(SIFT_F2_FMT_2_4) {
                    crate::f2::storage::meta::key_marks::sift_key_marks_enable_subgran(
                        km.as_mut(),
                        spec.time_cols[0] as u16,
                    );
                }
            }
        }
        let int_card: *const core::ffi::c_void = shared.map_or(ptr::null(), |s| s.int_card.cast_const().cast());
        let mut drv = ptr::null_mut();
        sift_r3_bs_derived_begin_try(
            &*w.rel,
            (*f).ncols,
            spec.preagg_decl.as_ref(),
            &mut *core::ptr::from_mut(&mut *build.derived).cast(),
            int_card.as_ref(),
            &mut drv,
        )?;
        w.derived = drv;
        w.want_preagg = spec.preagg;
        if w.want_preagg {
            let grows = w.granule_rows as u64;
            w.pa_cap = ((est_rows / (grows / 2).max(1)) + 64).max(64) as u32;
            if spec.preagg_decl.is_null() {
                let mut plan = Box::new(<crate::host::SiftPreaggPlan as sift_pg_base::zero::FromZeros>::new_zeroed());
                (crate::host::bindings().preagg.sift_preagg_basic_plan)(nc, &mut *plan);
                begin_preagg_with_plan(w, &plan)?;
            } else if let Some(shared) = shared.filter(|s| s.has_preagg_plan) {
                begin_preagg_with_plan(w, &shared.preagg_plan)?;
            }
        }
        let mut exp_trigram = false;
        for &d in opt_slice(spec.skip_decl, (*f).ncols as usize) {
            w.has_explicit_skip |= d != 0;
            exp_trigram |= (d & SIFT_SKIP_DECL_TRIGRAM) != 0;
        }
        w.want_skip = w.has_explicit_skip || est_rows >= SIFT_AUX_SKIP_MIN_ROWS as u64;
        if w.want_skip {
            w.skip_tab = scope_alloc(SKIP_TAB_N * 8, true)?.leak().as_mut_ptr().cast();
            w.skip_tab_gen = scope_alloc(SKIP_TAB_N * 4, true)?.leak().as_mut_ptr().cast();
            let sidx_bytes = (nc as usize) * (SIFT_SKIP_NKINDS + 1) * 4;
            let sidx = scope_alloc(sidx_bytes, false)?.leak().as_mut_ptr().cast::<u8>();
            opt_slice_mut(sidx, sidx_bytes).fill(0xFF);
            w.skip_sidx = sidx.cast();
            if exp_trigram {
                w.skip_tri_tab = scope_alloc(32768 * 4, true)?.leak().as_mut_ptr().cast();
                w.skip_tris = scope_alloc((SIFT_TRIGRAM_SATURATE + 1) * 4, false)?.leak().as_mut_ptr().cast();
            }
        }
        w.want_point = spec.ncol_ids == 0 && est_rows >= SIFT_POINT_MIN_ROWS;
        w.pt_mem_cap = (w.budget / 4).clamp(128 << 10, 64 << 20);
        if !spec.kll.is_null() && est_rows >= SIFT_AUX_KLL_MIN_ROWS as u64 {
            sift_pg_base::guard::copy_opt(
                spec.kll.cast::<u8>(),
                w.kll_cols.as_mut_ptr().cast::<u8>(),
                SIFT_KLL_COLS_SIZE,
            );
            let kn = w.kll_cols[0] as usize;
            let cap_k = if est_rows < SIFT_AUX_KLL_FULL_ROWS as u64 { SIFT_AUX_KLL_SMALL_K as u16 } else { u16::MAX };
            for s in 0..kn {
                let word = &mut w.kll_cols[129 + s / 2];
                let shift = (s & 1) * 16;
                let cur = ((*word >> shift) & 0xFFFF) as u16;
                *word = (*word & !(0xFFFF << shift)) | (u32::from(cur.min(cap_k)) << shift);
            }
            let kll = crate::host::sift_rs_f2_kll_begin(&*cx, &*w.kll_cols.as_ptr().cast(), w.part_gen)?;
            w.kll = kll.into_raw().cast();
            w.has_kll = true;
        }
        w.uniq_filter = crate::storage::build::granule_hooks::UniqFilterBuild::begin(w.rel.as_ref(), est_rows, &*cx)?;
        Ok(writer)
    }
}
pub(crate) fn sift_r3_part_stream_free(
    mut writer: sift_pg_base::pg::PgBox<'_, StreamWriter<'_>>,
) -> Result<(), SiftError> {
    unsafe {
        let w = &mut *writer;
        w.abort_run();
        w.end_fallback()?;
        crate::f2::storage::lookup::build_read::finish::sift_derived_list_abort(
            w.derived.cast::<crate::storage::lookup::build_read::SiftDerivedListBuild>().as_mut(),
        );
        let held = w.gbuf.as_ref().map_or(0, |rows| rows.mem_bytes());
        let freed = sift_r3_p1_ctx_mem_allocated(&*w.cx) + held;
        let cx = w.cx;
        drop(writer);
        pg_mcxt_delete(cx);
        (crate::host::bindings().crt.sift_mem_release_os)(freed);
        Ok(())
    }
}
