//! Split submodule of `stream_write`.

use super::*;

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_build_rowbuf_reset(rb: *mut CRowBuf) {
    // SAFETY: `rb` is a valid `SiftRowBuf`.
    unsafe { build_rowbuf_reset_impl(rb) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stream_flush_granule(
    w: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        stream_flush_granule_impl(CStreamPtr(w.cast()))
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_stream_push_cursor_row(
    w_raw: *mut c_void,
    cur_raw: *mut CStageSliceCursor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let w = CStreamPtr(w_raw.cast());
        let cur = &mut *cur_raw;
        let rb = &mut **w.gbuf();
        let r = cur.row as usize;
        let row_str = cursor_row_str_bytes(cur, r);
        let mut need_flush = false;
        let grows = sift_r3_bs_granule_rows();
        let mut eb = SiftErrBuf::zeroed();

        for gi in 0..rb.ngroups as usize {
            let g = *rb.groups.add(gi) as usize;
            let e0 = *(*cur.cols.add(g)).estart.add(r) as u64;
            let e1 = *(*cur.cols.add(g)).estart.add(r + 1) as u64;
            let add_e = e1 - e0;
            crate::guard::host_try(|eb| sift_r3_bs_row_elems_fit_try(add_e, eb))?;
            need_flush |= rb.n > 0 && (*rb.nelem.add(g) as u64) + add_e > (grows as u64);
        }
        if rb.n > 0
            && (need_flush
                || rb.n >= grows
                || *w.gbuf_str_bytes() + row_str
                    > crate::c_host::sift_host_limit_get(
                        c"granule_bytes_max".as_ptr(),
                        (crate::f2::storage::common::MAX_ALLOC_SIZE / 4) as i64,
                    ) as u64)
        {
            stream_flush_granule_impl(w)?;
        }

        if cur.del_at < cur.ndels {
            let del = *cur.dels.add(cur.del_at as usize);
            if del.row_idx == cur.row {
                if *w.nended() == *w.ended_cap() {
                    let old = sift_r3_mcxt_current();
                    sift_r3_mcxt_switch(*w.cx());
                    let new_cap = (*w.ended_cap() * 2).max(256);
                    let bytes = (new_cap as usize) * core::mem::size_of::<CPendDelRec>();
                    let p = if !(*w.ended()).is_null() {
                        let q =
                            sift_host_realloc((*w.ended()).cast(), ptr::null_mut(), bytes, &mut eb);
                        sift_r3_mcxt_switch(old);
                        if q.is_null() {
                            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
                        }
                        q.cast::<CPendDelRec>()
                    } else {
                        let res = scope_alloc(bytes, false);
                        sift_r3_mcxt_switch(old);
                        res?.cast::<CPendDelRec>()
                    };
                    *w.ended() = p;
                    *w.ended_cap() = new_cap;
                }
                let idx = *w.nended() as usize;
                *(*w.ended()).add(idx) = CPendDelRec {
                    tid: *cur.tid.add(r),
                    xmax: del.xmax,
                    cmax: del.cmax,
                };
                *w.nended() += 1;
                cur.del_at += 1;
            }
        }

        if rb.n >= rb.max {
            crate::guard::host_try(|eb| sift_r3_bs_cursor_emit_try(cur_raw, rb, eb))?;
            *w.gbuf_str_bytes() += row_str;
            return Ok(());
        }

        let dst = rb.n as usize;
        *rb.tid.add(dst) = *cur.tid.add(r);
        *rb.xmin.add(dst) = if cur.all_frozen {
            FROZEN_TRANSACTION_ID
        } else {
            *cur.xmin.add(r)
        };
        *rb.cmin.add(dst) = if cur.all_frozen { 0 } else { *cur.cmin.add(r) };
        *rb.subxid.add(dst) = 0;
        ptr::copy_nonoverlapping(
            cur.keys.add(r).cast::<u8>(),
            rb.keys.add(dst).cast::<u8>(),
            SIFT_BOUND_BYTES,
        );

        unsafe fn copy_cursor_cell_to_rowbuf(
            rb: &mut CRowBuf,
            cv: &crate::f2::storage::build::core::CStageColView,
            c: usize,
            src_idx: usize,
            dst_idx: usize,
            xpay_cap: usize,
        ) -> Result<(), SiftError> {
            // SAFETY: `c < rb.ncols`, `src_idx` is valid in `cv`, `dst_idx` is valid in `rb`.
            unsafe {
                let nu = cv.all_null || (!cv.isnull.is_null() && *cv.isnull.add(src_idx));
                *(*rb.isnull.add(c)).add(dst_idx) = nu;
                *(*rb.tag.add(c)).add(dst_idx) = if !cv.tag.is_null() {
                    *cv.tag.add(src_idx)
                } else {
                    0
                };
                let kind = *rb.kinds.add(c);
                if kind == SIFT_CELL_INT as c_int {
                    *(*rb.i.add(c)).add(dst_idx) = if nu { 0 } else { *cv.i.add(src_idx) };
                } else if kind == SIFT_CELL_F8 as c_int {
                    *(*rb.f.add(c)).add(dst_idx) = if nu { 0.0 } else { *cv.f.add(src_idx) };
                } else if nu {
                    *(*rb.s.add(c)).add(dst_idx) = ptr::null();
                    *(*rb.slen.add(c)).add(dst_idx) = 0;
                } else {
                    let mut copied = ptr::null();
                    let slen = *cv.slen.add(src_idx);
                    crate::guard::host_try(|eb| {
                        sift_r3_bs_str_arena_copy_try(
                            rb.strs.as_mut_ptr().cast(),
                            *cv.s.add(src_idx),
                            slen,
                            &mut copied,
                            eb,
                        )
                    })?;
                    *(*rb.s.add(c)).add(dst_idx) = copied;
                    *(*rb.slen.add(c)).add(dst_idx) = slen;
                }
                if !cv.xpay.is_null() && *cv.xplen.add(src_idx) > 0 {
                    let xlen = *cv.xplen.add(src_idx);
                    let old = sift_r3_mcxt_current();
                    sift_r3_mcxt_switch(rb.cx);
                    let xres = (|| -> Result<(), SiftError> {
                        if (*rb.xpay.add(c)).is_null() {
                            *rb.xpay.add(c) = scope_alloc(xpay_cap * 8, true)?.cast();
                            *rb.xplen.add(c) = scope_alloc(xpay_cap * 4, true)?.cast();
                        }
                        let dst_xp = scope_alloc(xlen as usize, false)?.cast::<c_char>();
                        ptr::copy_nonoverlapping(*cv.xpay.add(src_idx), dst_xp, xlen as usize);
                        *(*rb.xpay.add(c)).add(dst_idx) = dst_xp;
                        *(*rb.xplen.add(c)).add(dst_idx) = xlen;
                        Ok(())
                    })();
                    sift_r3_mcxt_switch(old);
                    xres?;
                } else if !(*rb.xpay.add(c)).is_null() {
                    *(*rb.xpay.add(c)).add(dst_idx) = ptr::null();
                    *(*rb.xplen.add(c)).add(dst_idx) = 0;
                }
                Ok(())
            }
        }

        for c in 0..rb.ncols as usize {
            if rowbuf_is_child(rb, c) {
                continue;
            }
            let cv = &*cur.cols.add(c);
            copy_cursor_cell_to_rowbuf(rb, cv, c, r, dst, rb.max as usize)?;
        }

        for gi in 0..rb.ngroups as usize {
            let g = *rb.groups.add(gi) as usize;
            let e0 = *(*cur.cols.add(g)).estart.add(r) as usize;
            let cnt = (*(*cur.cols.add(g)).estart.add(r + 1) as usize) - e0;
            let edst = *rb.nelem.add(g) as usize;
            *(*rb.estart.add(g)).add(dst) = edst as u32;
            let k0 = *rb.child_off.add(gi) as usize;
            let k1 = *rb.child_off.add(gi + 1) as usize;
            for k in k0..k1 {
                let c = *rb.children.add(k) as usize;
                let cv = &*cur.cols.add(c);
                crate::guard::host_try(|eb| {
                    sift_r3_bs_rowbuf_reserve_child_try(rb, c as c_int, cnt as u32, eb)
                })?;
                let ecap = *rb.ecap.add(c) as usize;
                for j in 0..cnt {
                    copy_cursor_cell_to_rowbuf(rb, cv, c, e0 + j, edst + j, ecap)?;
                }
            }
            *rb.nelem.add(g) = (edst + cnt) as u32;
            *(*rb.estart.add(g)).add(dst + 1) = *rb.nelem.add(g);
        }

        rb.n += 1;
        *w.gbuf_str_bytes() += row_str;
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_stream_begin(
    bs: *mut c_void,
    part_idx: c_int,
    shared: *const CBuildSharedCodecs,
    est_rows: u64,
    est_bytes: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let cur_cx = sift_r3_mcxt_current();
        let mut cx = ptr::null_mut();
        crate::guard::host_try(|eb| {
            sift_r3_bs_allocset_create_try(cur_cx, c"sift f2 stream writer".as_ptr(), &mut cx, eb)
        })?;
        sift_r3_mcxt_switch(cx);
        let res = (|| -> Result<*mut u8, SiftError> {
            let w_raw = scope_alloc(3712, true)?.cast::<u8>();
            let w = CStreamPtr(w_raw);
            let b = CBuildPtr(bs.cast());
            let f = b.f();
            let spec = f2rel_spec(f);
            let nc = (*f).ncols.max(1);

            *w.bs() = bs.cast();
            *w.rel() = b.index();
            *w.rel_info() = f;
            *w.part_id() = (*(*b.splits()).add(part_idx as usize)).id as u32;
            let mut pgen = 0u64;
            crate::guard::host_try(|eb| {
                sift_r3_bs_build_part_gen_try(bs, part_idx, &mut pgen, eb)
            })?;
            *w.part_gen() = pgen;
            *w.level() = SIFT_MAX_PART_LEVEL;
            *w.tier() = SIFT_TIER_COLD_L2;
            *w.budget() = *b.budget() as usize;
            *w.shared() = shared;
            *w.cx() = cx;
            let mut gcx = ptr::null_mut();
            crate::guard::host_try(|eb| {
                sift_r3_bs_allocset_create_try(cx, c"sift f2 stream granule".as_ptr(), &mut gcx, eb)
            })?;
            *w.granule_cx() = gcx;

            let mut gbuf = ptr::null_mut();
            crate::guard::host_try(|eb| sift_r3_bs_rowbuf_new_try(spec, &mut gbuf, eb))?;
            *w.gbuf() = gbuf;

            *w.chunk_bodies() =
                scope_alloc(((nc + 1) as usize) * core::mem::size_of::<CPartBuf>(), true)?.cast();
            *w.chunk_refs() = scope_alloc(
                ((nc + 1) as usize) * core::mem::size_of::<CChunkRef>(),
                true,
            )?
            .cast();
            *w.gcols() = scope_alloc((nc as usize) * core::mem::size_of::<CColIn>(), true)?.cast();
            *w.dcodes() =
                scope_alloc((nc as usize) * core::mem::size_of::<CPartBuf>(), true)?.cast();
            *w.dict_seen() = scope_alloc((nc as usize) * 8, true)?.cast();
            for c in 0..=(nc as usize) {
                buf_recycle((*w.chunk_bodies()).add(c))?;
            }
            buf_recycle(w.granule_enc())?;

            *w.est_rows() = est_rows;
            *w.est_pages() = payload_pages(est_bytes).max(64);
            *w.extlist_blk() = INVALID_BLOCK_NUMBER;
            *w.hdr_blk() = INVALID_BLOCK_NUMBER;

            let mut dummy: CRows = core::mem::zeroed();
            dummy.ncols = (*f).ncols;
            dummy.ncol_ids = (*spec).ncol_ids;
            dummy.col_ids = (*spec).col_ids;
            let mut rtypes = ptr::null();
            crate::guard::host_try(|eb| {
                sift_r3_bs_range_zone_types_try(*w.rel(), &dummy, &mut rtypes, eb)
            })?;
            *w.range_types() = rtypes;

            let mut cstats = ptr::null_mut();
            crate::guard::host_try(|eb| {
                sift_r3_bs_col_stats_begin_try((*f).ncols as u16, &mut cstats, eb)
            })?;
            *w.col_stats() = cstats;

            if !(*w.rel()).is_null() {
                let mut minor = 0u32;
                crate::guard::host_try(|eb| sift_r3_saux_meta_minor(*w.rel(), &mut minor, eb))?;
                if minor >= u32::from(SIFT_F2_FMT_2_4) {
                    let mut ms = ptr::null_mut();
                    crate::guard::host_try(|eb| {
                        sift_r3_bs_mstats_begin_try((*f).ncols as u16, &mut ms, eb)
                    })?;
                    *w.mstats() = ms;
                    if (*spec).time_cols[0] > 0 {
                        let mut dm = ptr::null_mut();
                        crate::guard::host_try(|eb| {
                            sift_r3_bs_daymask_begin_try(
                                ((*spec).time_cols[0] - 1) as u16,
                                f2rel_time_unit0(f) == 1,
                                &mut dm,
                                eb,
                            )
                        })?;
                        *w.daymask() = dm;
                    }
                }
            }

            let has_km = sift_r3_bs_rel_key_spec(f, w.km_spec());
            *w.has_km_spec() = has_km;
            if has_km {
                let mut km = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    sift_r3_bs_key_marks_begin_try(w.km_spec(), &mut km, eb)
                })?;
                *w.km_builder() = km;
                if !(*w.rel()).is_null() {
                    let mut minor = 0u32;
                    crate::guard::host_try(|eb| sift_r3_saux_meta_minor(*w.rel(), &mut minor, eb))?;
                    if minor >= u32::from(SIFT_F2_FMT_2_4) {
                        crate::guard::host_try(|eb| {
                            sift_r3_bs_key_marks_enable_subgran_try(
                                km,
                                (*spec).time_cols[0] as u16,
                                eb,
                            )
                        })?;
                    }
                }
            }

            let int_card = if !shared.is_null() {
                shared_int_card(shared)
            } else {
                ptr::null()
            };
            let mut drv = ptr::null_mut();
            crate::guard::host_try(|eb| {
                sift_r3_bs_derived_begin_try(
                    *w.rel(),
                    (*f).ncols,
                    (*spec).preagg_decl,
                    b.derived_ptr(),
                    int_card,
                    &mut drv,
                    eb,
                )
            })?;
            *w.derived() = drv;

            *w.want_preagg() = (*spec).preagg;
            if *w.want_preagg() {
                let grows = sift_r3_bs_granule_rows().max(1) as u64;
                *w.pa_cap() = ((est_rows / (grows / 2).max(1)) + 64).max(64) as u32;
                if (*spec).preagg_decl.is_null() {
                    let mut plan = vec![0u8; SIFT_PREAGG_PLAN_SIZE];
                    sift_r3_bs_preagg_basic_plan(nc, plan.as_mut_ptr().cast());
                    begin_preagg_with_plan(w, plan.as_ptr().cast())?;
                } else if !shared.is_null() && shared_has_preagg_plan(shared) {
                    begin_preagg_with_plan(w, shared_preagg_plan(shared))?;
                }
            }

            let mut exp_trigram = false;
            if !(*spec).skip_decl.is_null() {
                for c in 0..(*f).ncols as usize {
                    let d = *(*spec).skip_decl.add(c);
                    *w.has_explicit_skip() |= d != 0;
                    exp_trigram |= (d & SIFT_SKIP_DECL_TRIGRAM) != 0;
                }
            }
            *w.want_skip() = *w.has_explicit_skip() || est_rows >= SIFT_AUX_SKIP_MIN_ROWS as u64;
            if *w.want_skip() {
                *w.skip_tab() = scope_alloc(SKIP_TAB_N * 8, true)?.cast();
                *w.skip_tab_gen() = scope_alloc(SKIP_TAB_N * 4, true)?.cast();
                let sidx_bytes = (nc as usize) * (SIFT_SKIP_NKINDS + 1) * 4;
                let sidx = scope_alloc(sidx_bytes, false)?.cast::<u8>();
                ptr::write_bytes(sidx, 0xFF, sidx_bytes);
                *w.skip_sidx() = sidx.cast();
                if exp_trigram {
                    *w.skip_tri_tab() = scope_alloc(32768 * 4, true)?.cast();
                    *w.skip_tris() = scope_alloc((SIFT_TRIGRAM_SATURATE + 1) * 4, false)?.cast();
                }
            }

            *w.want_point() = (*spec).ncol_ids == 0 && est_rows >= SIFT_POINT_MIN_ROWS;
            *w.pt_mem_cap() = (*w.budget() / 4).clamp(128 << 10, 64 << 20);

            if !(*spec).kll.is_null() && est_rows >= SIFT_AUX_KLL_MIN_ROWS as u64 {
                ptr::copy_nonoverlapping(
                    (*spec).kll.cast::<u8>(),
                    w.kll_cols(),
                    SIFT_KLL_COLS_SIZE,
                );
                let kn = *w.kll_cols().cast::<c_int>();
                let kk = w.kll_cols().add(516).cast::<u16>();
                let cap_k = if est_rows < SIFT_AUX_KLL_FULL_ROWS as u64 {
                    SIFT_AUX_KLL_SMALL_K as u16
                } else {
                    u16::MAX
                };
                for s in 0..kn as usize {
                    *kk.add(s) = (*kk.add(s)).min(cap_k);
                }
                let mut kll = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    sift_r3_bs_kll_begin_try(cx, w.kll_cols().cast(), *w.part_gen(), &mut kll, eb)
                })?;
                *w.kll() = kll;
                *w.has_kll() = true;
            }

            let mut uf = ptr::null_mut();
            crate::guard::host_try(|eb| {
                sift_r3_bs_uniq_filter_begin_try(*w.rel(), est_rows, cx, &mut uf, eb)
            })?;
            *w.uniq_filter() = uf;

            Ok(w_raw)
        })();
        sift_r3_mcxt_switch(cur_cx);
        *out = res?.cast();
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_stream_set_epoch(w_raw: *mut c_void, flags: u32) {
    // SAFETY: `w_raw` is a valid `SiftPartStreamWriter`.
    unsafe {
        let w = CStreamPtr(w_raw.cast());
        *w.split_epochs() = true;
        *w.extra_part_flags() = flags;
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_stream_free(
    w_raw: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        if w_raw.is_null() {
            return Ok(());
        }
        let w = CStreamPtr(w_raw.cast());
        if !(*w.bulk_run()).is_null() {
            sift_r3_bs_bulk_run_abort(*w.bulk_run());
            *w.bulk_run() = ptr::null_mut();
        }
        if *w.fallback_open() {
            crate::guard::host_try(|eb| sift_r3_bs_bulk_end_try(w.fallback_w(), eb))?;
            *w.fallback_open() = false;
        }
        sift_r3_bs_derived_abort(*w.derived());
        let mut freed = sift_r3_p1_ctx_mem_allocated(*w.cx());
        if !(*w.gbuf()).is_null() {
            freed += sift_r3_p1_ctx_mem_allocated((**w.gbuf()).cx);
            sift_r3_bs_rowbuf_free(*w.gbuf());
            *w.gbuf() = ptr::null_mut();
        }
        sift_r3_rb_ctx_delete(*w.cx());
        sift_r3_p1_mem_release_os(freed);
        Ok(())
    })
}
