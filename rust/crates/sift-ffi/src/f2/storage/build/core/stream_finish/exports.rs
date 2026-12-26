//! Split submodule of `stream_finish`.

use super::*;

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_stream_finish(
    w_raw: *mut c_void,
    ended_out: *mut *const CPendDelRec,
    nended_out: *mut c_int,
    desc_out: *mut CPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let w = CStreamPtr(w_raw.cast());
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(*w.cx());
        let res = (|| -> Result<CPartDesc, SiftError> {
            let mut eb = SiftErrBuf::zeroed();
            let mut secs = [CSecInput::default(); 27];
            let mut dir = [CSecDirEntry::default(); 27];
            let mut nsec: c_int = 0;
            let f = *w.rel_info();
            let spec = f2rel_spec(f);
            let nc = (*f).ncols;
            let sh = *w.shared();
            let npromo = if !sh.is_null() { shared_npromo(sh) } else { 0 };
            let (has_dictsec, dictsec) = if !sh.is_null() {
                shared_dictsec(sh)
            } else {
                (
                    false,
                    CPartBuf {
                        data: ptr::null_mut(),
                        len: 0,
                        cap: 0,
                    },
                )
            };
            let dict_len = if has_dictsec { dictsec.len } else { 0 };

            stream_flush_granule_impl(w)?;
            if !ended_out.is_null() {
                *ended_out = *w.ended();
            }
            if !nended_out.is_null() {
                *nended_out = *w.nended();
            }

            let mut schema = CStringInfoData {
                data: ptr::null_mut(),
                len: 0,
                maxlen: 0,
                cursor: 0,
                pad: 0,
            };
            sb_init(&mut schema)?;
            check_host(
                sift_r3_bs_part_encode_schema_try(
                    &mut schema,
                    nc,
                    (*f).kinds,
                    (*spec).sort_cols,
                    (*spec).sort_flags.as_ptr(),
                    (*spec).nsort,
                    if !sh.is_null() {
                        shared_promos(sh)
                    } else {
                        ptr::null()
                    },
                    npromo,
                    (*spec).col_ids,
                    (*spec).ncol_ids,
                    (*spec).defaults_len > 0,
                    (*spec).defaults_stamp,
                    &mut eb,
                ),
                &eb,
            )?;
            crate::guard::host_try(|eb| {
                sift_r3_bs_part_add_section_try(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_SCHEMA,
                    SIFT_SEC_FLAG_REQUIRED,
                    schema.data.cast(),
                    schema.len as u64,
                    eb,
                )
            })?;
            if (*spec).defaults_len > 0 {
                crate::guard::host_try(|eb| {
                    sift_r3_bs_part_add_section_try(
                        secs.as_mut_ptr(),
                        &mut nsec,
                        SEC_SCHEMA_DEFAULTS,
                        0,
                        (*spec).defaults,
                        (*spec).defaults_len,
                        eb,
                    )
                })?;
            }
            let ng = *w.ngranules();
            crate::guard::host_try(|eb| {
                sift_r3_bs_part_add_section_try(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_GRANULE_DIR,
                    SIFT_SEC_FLAG_REQUIRED,
                    (*w.dir()).cast(),
                    (ng as u64) * 64,
                    eb,
                )
            })?;
            let gptr = if *w.streaming_started() {
                ptr::null()
            } else {
                (*w.stream_buf()).data.cast()
            };
            crate::guard::host_try(|eb| {
                sift_r3_bs_part_add_section_try(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_GRANULES,
                    SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_NO_CRC,
                    gptr,
                    *w.gdata_bytes(),
                    eb,
                )
            })?;
            if dict_len > 0 {
                crate::guard::host_try(|eb| {
                    sift_r3_bs_part_add_section_try(
                        secs.as_mut_ptr(),
                        &mut nsec,
                        SEC_DICTS,
                        SIFT_SEC_FLAG_REQUIRED,
                        dictsec.data.cast(),
                        dict_len,
                        eb,
                    )
                })?;
            }

            let mut fmt21_flags = 0u32;
            if (*w.vers()).len > 0 {
                let allow_compact = if !(*w.rel()).is_null() {
                    let mut minor = 0u32;
                    crate::guard::host_try(|eb| sift_r3_saux_meta_minor(*w.rel(), &mut minor, eb))?;
                    minor >= u32::from(SIFT_F2_FMT_2_4)
                } else {
                    sift_r3_bs_format_version() >= u32::from(SIFT_F2_FMT_2_4)
                };
                crate::guard::host_try(|eb| {
                    sift_r3_bs_vers_maybe_compact_try(allow_compact, w.vers(), &mut fmt21_flags, eb)
                })?;
                crate::guard::host_try(|eb| {
                    sift_r3_bs_part_add_section_try(
                        secs.as_mut_ptr(),
                        &mut nsec,
                        SEC_VERS,
                        SIFT_SEC_FLAG_REQUIRED,
                        (*w.vers()).data.cast(),
                        (*w.vers()).len,
                        eb,
                    )
                })?;
            }
            crate::guard::host_try(|eb| {
                sift_r3_bs_part_add_section_try(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_TID_INDEX,
                    0,
                    (*w.tix()).cast(),
                    (ng as u64) * 24,
                    eb,
                )
            })?;
            crate::guard::host_try(|eb| {
                sift_r3_bs_part_add_section_try(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_TID_OFFSETS,
                    0,
                    (*w.tid_end()).cast(),
                    (ng as u64) * 4,
                    eb,
                )
            })?;

            let mut pa_sec = ptr::null_mut();
            if !(*w.pa()).is_null() {
                let mut pa_len = 0u64;
                crate::guard::host_try(|eb| {
                    sift_r3_bs_preagg_finish_ng_try(*w.pa(), ng, &mut pa_len, &mut pa_sec, eb)
                })?;
                crate::guard::host_try(|eb| {
                    sift_r3_bs_part_add_section_try(
                        secs.as_mut_ptr(),
                        &mut nsec,
                        SEC_PREAGG,
                        0,
                        pa_sec,
                        pa_len,
                        eb,
                    )
                })?;
            }
            unsafe fn add_part_sec(
                secs: *mut CSecInput,
                nsec: &mut c_int,
                tag: u16,
                data: *const c_void,
                len: u64,
            ) -> Result<(), SiftError> {
                crate::guard::host_try(|eb| {
                    // SAFETY: appends section descriptor inside `SIFT_HOST_TRY`.
                    unsafe { sift_r3_bs_part_add_section_try(secs, nsec, tag, 0, data, len, eb) }
                })
            }

            unsafe fn finish_optional_sec(
                slot: *mut *mut c_void,
                ng: u32,
                secs: *mut CSecInput,
                nsec: &mut c_int,
                tag: u16,
                finish_fn: unsafe extern "C" fn(
                    *mut c_void,
                    u32,
                    *mut u64,
                    *mut *mut c_void,
                    *mut SiftErrBuf,
                ) -> SiftStatus,
            ) -> Result<(), SiftError> {
                // SAFETY: `slot` is valid; finishes and clears optional builder handle.
                unsafe {
                    if !(*slot).is_null() {
                        let (mut slen, mut sdata) = (0u64, ptr::null_mut());
                        crate::guard::host_try(|eb| {
                            finish_fn(*slot, ng, &mut slen, &mut sdata, eb)
                        })?;
                        *slot = ptr::null_mut();
                        if !sdata.is_null() {
                            add_part_sec(secs, nsec, tag, sdata, slen)?;
                        }
                    }
                    Ok(())
                }
            }

            #[allow(clippy::too_many_arguments)]
            unsafe fn make_part_in(
                w: CStreamPtr,
                nc: c_int,
                part_flags: u32,
                ng: u32,
                secs: *const CSecInput,
                nsec: c_int,
                fmt21_flags: u32,
                inline_extent_cap: c_int,
                bulk_tail: bool,
            ) -> CPartIn {
                // SAFETY: reads stream metadata fields from valid `w`.
                unsafe {
                    CPartIn {
                        part_id: *w.part_id(),
                        part_gen: *w.part_gen(),
                        level: *w.level(),
                        ncols: nc as u16,
                        flags: part_flags,
                        nrows: *w.total_rows(),
                        ngranules: ng,
                        granule_rows: sift_r3_bs_granule_rows() as u32,
                        min_xid: *w.pmin(),
                        max_xid: *w.pmax(),
                        sections: secs,
                        nsections: nsec,
                        inline_extent_cap,
                        bulk_tail,
                        fmt21_flags,
                        ..CPartIn::default()
                    }
                }
            }

            finish_optional_sec(
                w.derived(),
                ng,
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_DERIVED_LIST,
                sift_r3_bs_derived_finish_try,
            )?;
            let zcol = zones_by_column(w, nc as usize)?;
            add_part_sec(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_ZONES,
                zcol.cast(),
                (nc as u64) * (ng as u64) * 24,
            )?;
            finish_optional_sec(
                w.agg_totals(),
                ng,
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_AGG_TOTALS,
                sift_r3_bs_agg_totals_finish_try,
            )?;
            if (*w.range_zones()).len > 0 {
                add_part_sec(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_RANGE_ZONES,
                    (*w.range_zones()).data.cast(),
                    (*w.range_zones()).len,
                )?;
            }
            if (*spec).time_col > 0 {
                crate::guard::host_try(|eb| {
                    sift_r3_bs_part_add_tstride_try(
                        secs.as_mut_ptr(),
                        &mut nsec,
                        ng,
                        *w.tstride_off(),
                        w.tstride(),
                        eb,
                    )
                })?;
            }
            if (*w.excs()).len > 0 {
                add_part_sec(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_VARIANT_EXC,
                    (*w.excs()).data.cast(),
                    (*w.excs()).len,
                )?;
            }

            let mut aux = [0u8; SIFT_AUX_BUDGET_SIZE];
            let inline_b = sift_r3_bs_part_inline_sec_bytes(secs.as_ptr(), nsec);
            sift_r3_bs_aux_begin(
                aux.as_mut_ptr().cast(),
                *w.gdata_bytes() + dict_len,
                *w.gdata_comp_bytes() + dict_len,
                inline_b,
                (*w.total_rows()).min(u32::MAX as u64) as u32,
                ng,
                *w.level(),
            );

            let mut marks = ptr::null_mut();
            let mut marks_len = 0u64;
            if !(*w.km_builder()).is_null() {
                if !*w.km_broken() && ng >= 2 {
                    sift_r3_bs_key_marks_cap_subgran(*w.km_builder(), *w.gdata_comp_bytes() / 10);
                    crate::guard::host_try(|eb| {
                        sift_r3_bs_key_marks_finish_try(
                            *w.km_builder(),
                            &mut marks_len,
                            &mut marks,
                            eb,
                        )
                    })?;
                    let mut sound = ptr::null_mut();
                    crate::guard::host_try(|eb| {
                        sift_r3_bs_key_marks_sound_try(
                            marks,
                            marks_len,
                            w.km_spec(),
                            ng,
                            &mut sound,
                            eb,
                        )
                    })?;
                    marks = sound;
                    if !marks.is_null()
                        && !sift_r3_bs_aux_marks(
                            aux.as_mut_ptr().cast(),
                            sift_r3_bs_key_marks_aux_bytes(marks, marks_len),
                        )
                    {
                        scope_free(marks);
                        marks = ptr::null_mut();
                    }
                } else {
                    let mut tmp = ptr::null_mut();
                    crate::guard::host_try(|eb| {
                        sift_r3_bs_key_marks_finish_try(
                            *w.km_builder(),
                            &mut marks_len,
                            &mut tmp,
                            eb,
                        )
                    })?;
                    scope_free(tmp);
                }
                *w.km_builder() = ptr::null_mut();
            }

            for c in 0..nc as usize {
                let seen = *(*w.dict_seen()).add(c);
                if !seen.is_null() {
                    crate::guard::host_try(|eb| {
                        sift_r3_bs_col_stats_codes_try(
                            *w.col_stats(),
                            c as c_int,
                            *shared_dicts(sh).add(c),
                            seen,
                            eb,
                        )
                    })?;
                }
            }
            let mut statsec = ptr::null_mut();
            let mut stats_len = 0u64;
            crate::guard::host_try(|eb| {
                sift_r3_bs_col_stats_finish_try(
                    *w.col_stats(),
                    nc,
                    ng,
                    &mut stats_len,
                    &mut statsec,
                    eb,
                )
            })?;
            *w.col_stats() = ptr::null_mut();
            let stats_in = sift_r3_bs_aux_col_stats(aux.as_mut_ptr().cast(), stats_len);

            let mut skipsec = CPartBuf {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            let mut skip_ok = false;
            crate::guard::host_try(|eb| {
                sift_r3_stream_skip_finish(
                    w.0.cast(),
                    aux.as_ptr().cast(),
                    &mut skipsec,
                    &mut skip_ok,
                    eb,
                )
            })?;
            if skip_ok {
                sift_r3_bs_aux_charge(aux.as_mut_ptr().cast(), skipsec.len);
                crate::guard::host_try(|eb| {
                    sift_r3_bs_part_add_section_try(
                        secs.as_mut_ptr(),
                        &mut nsec,
                        SEC_SKIP_INDEX,
                        0,
                        skipsec.data.cast(),
                        skipsec.len,
                        eb,
                    )
                })?;
            }

            let mut pointsec = CStringInfoData {
                data: ptr::null_mut(),
                len: 0,
                maxlen: 0,
                cursor: 0,
                pad: 0,
            };
            sb_init(&mut pointsec)?;
            let mut pt_ok = false;
            crate::guard::host_try(|eb| {
                sift_r3_stream_point_finish(
                    w.0.cast(),
                    *w.gdata_bytes(),
                    &mut pointsec,
                    &mut pt_ok,
                    eb,
                )
            })?;
            if pt_ok {
                crate::guard::host_try(|eb| {
                    sift_r3_bs_part_add_section_try(
                        secs.as_mut_ptr(),
                        &mut nsec,
                        SEC_POINT,
                        0,
                        pointsec.data.cast(),
                        pointsec.len as u64,
                        eb,
                    )
                })?;
            }
            sift_r3_bs_stream_point_free(w.0.cast());

            if *w.has_kll() && sift_r3_bs_aux_kll_k(aux.as_ptr().cast(), u16::MAX) > 0 {
                let nsec_before = nsec;
                crate::guard::host_try(|eb| {
                    sift_r3_bs_kll_add_section_try(*w.kll(), secs.as_mut_ptr(), &mut nsec, eb)
                })?;
                if nsec > nsec_before
                    && !sift_r3_bs_aux_charge(
                        aux.as_mut_ptr().cast(),
                        secs[(nsec - 1) as usize].len,
                    )
                {
                    nsec = nsec_before;
                }
            }
            if !marks.is_null() {
                crate::guard::host_try(|eb| {
                    sift_r3_bs_part_add_section_try(
                        secs.as_mut_ptr(),
                        &mut nsec,
                        SEC_KEY_MARKS,
                        0,
                        marks,
                        marks_len,
                        eb,
                    )
                })?;
            }
            crate::guard::host_try(|eb| {
                sift_r3_bs_daymask_add_section_try(w.daymask(), secs.as_mut_ptr(), &mut nsec, eb)
            })?;
            if stats_in {
                crate::guard::host_try(|eb| {
                    sift_r3_bs_part_add_section_try(
                        secs.as_mut_ptr(),
                        &mut nsec,
                        SEC_COL_STATS,
                        0,
                        statsec,
                        stats_len,
                        eb,
                    )
                })?;
            }
            if !(*w.mstats()).is_null() {
                if *w.total_rows() >= 64 {
                    let mut mlen = 0u64;
                    let mut msec = ptr::null_mut();
                    crate::guard::host_try(|eb| {
                        sift_r3_bs_mstats_finish_try(
                            *w.mstats(),
                            ng,
                            *w.total_rows(),
                            &mut mlen,
                            &mut msec,
                            eb,
                        )
                    })?;
                    *w.mstats() = ptr::null_mut();
                    if !msec.is_null() && mlen > 0 {
                        crate::guard::host_try(|eb| {
                            sift_r3_bs_part_add_section_try(
                                secs.as_mut_ptr(),
                                &mut nsec,
                                SEC_MERGEABLE_STATS,
                                0,
                                msec,
                                mlen,
                                eb,
                            )
                        })?;
                    }
                } else {
                    sift_r3_bs_mstats_free(*w.mstats());
                    *w.mstats() = ptr::null_mut();
                }
            }
            if !(*w.uniq_filter()).is_null() {
                let mut uflen = 0u64;
                let mut ufsec = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    sift_r3_bs_uniq_filter_finish_try(*w.uniq_filter(), &mut uflen, &mut ufsec, eb)
                })?;
                if !ufsec.is_null() && uflen > 0 {
                    crate::guard::host_try(|eb| {
                        sift_r3_bs_part_add_section_try(
                            secs.as_mut_ptr(),
                            &mut nsec,
                            SEC_UNIQUE_FILTER,
                            0,
                            ufsec,
                            uflen,
                            eb,
                        )
                    })?;
                }
            }

            *w.time_flags() = sift_r3_bs_part_zones_time_bounds(
                *w.zones(),
                ng,
                1,
                nc,
                (*spec).time_cols.as_ptr(),
                (*w.tmin()).as_mut_ptr(),
                (*w.tmax()).as_mut_ptr(),
            );
            let part_flags = (if *w.unfrozen() {
                SIFT_PART_FLAG_UNFROZEN
            } else {
                SIFT_PART_FLAG_ALL_VISIBLE
            }) | (if (*spec).nsort == 0 {
                SIFT_PART_FLAG_UNKEYED
            } else {
                0
            }) | SIFT_PART_FLAG_BUILT
                | *w.time_flags()
                | *w.extra_part_flags();

            let mut d: CPartDesc = core::mem::zeroed();
            if !*w.streaming_started() {
                let pin = make_part_in(
                    w,
                    nc,
                    part_flags,
                    ng,
                    secs.as_ptr(),
                    nsec,
                    fmt21_flags,
                    -1,
                    true,
                );
                crate::guard::host_try(|eb| sift_r3_bs_part_write_try(*w.rel(), &pin, &mut d, eb))?;
            } else {
                let mut hdr_ver = 0u16;
                crate::guard::host_try(|eb| {
                    sift_r3_bs_part_write_version_try(*w.rel(), fmt21_flags, &mut hdr_ver, eb)
                })?;
                crate::guard::host_try(|eb| {
                    sift_r3_bs_preagg_cell_counts_try(hdr_ver, secs.as_mut_ptr(), &mut nsec, eb)
                })?;
                let fixed = SIFT_PART_HDR_SIZE as u32
                    + (nsec as u32) * (core::mem::size_of::<CSecDirEntry>() as u32);
                let mut pin = make_part_in(
                    w,
                    nc,
                    part_flags,
                    ng,
                    secs.as_ptr(),
                    nsec,
                    fmt21_flags,
                    0,
                    false,
                );
                let mut req_compat = 0u64;
                let mut compressed = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    sift_r3_bs_part_prepare_sections_try(
                        secs.as_mut_ptr(),
                        nsec,
                        hdr_ver,
                        &mut pin.fmt21_flags,
                        &mut req_compat,
                        &mut compressed,
                        eb,
                    )
                })?;
                sift_r3_bs_part_inline_sections(
                    secs.as_mut_ptr(),
                    nsec,
                    SIFT_INLINE_EXTENT_RESERVE,
                );

                let mut tail_bytes = 0u64;
                for sec in secs.iter().take(nsec as usize) {
                    if !sec.inline_in_header && sec.tag != SEC_GRANULES {
                        tail_bytes = maxalign_u64(tail_bytes) + sec.len;
                    }
                }
                let tail_pages = payload_pages((*w.stream_buf()).len + tail_bytes + 8);
                stream_pad8(w, true, tail_pages)?;

                let mut inline_bytes = 0u32;
                for i in 0..nsec as usize {
                    sift_r3_bs_part_secdir_init(&mut dir[i], &secs[i]);
                    if secs[i].tag == SEC_GRANULES {
                        dir[i].off = 0;
                    } else if secs[i].inline_in_header {
                        dir[i].off = inline_bytes as u64;
                        inline_bytes += maxalign_u64(secs[i].len) as u32;
                    } else {
                        stream_pad8(w, true, tail_pages)?;
                        dir[i].off = *w.stream_off();
                        stream_write_bytes_impl(
                            w,
                            secs[i].data.cast(),
                            secs[i].len,
                            true,
                            tail_pages,
                        )?;
                    }
                }
                if (*w.stream_buf()).len > 0 {
                    stream_emit_page_impl(
                        w,
                        (*w.stream_buf()).data,
                        (*w.stream_buf()).len as u32,
                        true,
                        1,
                    )?;
                }
                if !(*w.bulk_run()).is_null() {
                    crate::guard::host_try(|eb| sift_r3_bs_bulk_run_end_try(*w.bulk_run(), eb))?;
                    *w.bulk_run() = ptr::null_mut();
                }
                if *w.fallback_open() {
                    crate::guard::host_try(|eb| sift_r3_bs_bulk_end_try(w.fallback_w(), eb))?;
                    *w.fallback_open() = false;
                }
                if *w.nextents() > 0 && *w.cur_ext_blk() < (*w.cur_ext()).nblocks {
                    let unused = CExtent {
                        start: (*w.cur_ext()).start + *w.cur_ext_blk(),
                        nblocks: (*w.cur_ext()).nblocks - *w.cur_ext_blk(),
                    };
                    if *w.cur_ext_blk() == 0 {
                        *w.nextents() -= 1;
                    } else {
                        (*(*w.extents()).add((*w.nextents() - 1) as usize)).nblocks =
                            *w.cur_ext_blk();
                    }
                    crate::guard::host_try(|eb| {
                        sift_r3_bs_fsm_release_try(*w.rel(), &unused, 1, eb)
                    })?;
                }
                let ninline = (((SIFT_PAGE_PAYLOAD as u32) - fixed - inline_bytes) / 8)
                    .min(*w.nextents() as u32);
                let mut extlist = INVALID_BLOCK_NUMBER;
                if (ninline as c_int) < *w.nextents() {
                    crate::guard::host_try(|eb| {
                        sift_r3_bs_extlist_write_try(
                            *w.rel(),
                            *w.part_gen(),
                            *w.part_id(),
                            (*w.extents()).add(ninline as usize),
                            *w.nextents() - (ninline as c_int),
                            &mut extlist,
                            eb,
                        )
                    })?;
                    *w.extlist_blk() = extlist;
                    *w.extlist_n() = *w.nextents() - (ninline as c_int);
                }
                let mut hdr_blk = INVALID_BLOCK_NUMBER;
                crate::guard::host_try(|eb| {
                    sift_r3_bs_fsm_alloc_meta_page_try(*w.rel(), &mut hdr_blk, eb)
                })?;
                *w.hdr_blk() = hdr_blk;
                crate::guard::host_try(|eb| {
                    sift_r3_bs_part_write_header_try(
                        *w.rel(),
                        hdr_blk,
                        hdr_ver,
                        &pin,
                        secs.as_ptr(),
                        dir.as_ptr(),
                        nsec,
                        *w.stream_off(),
                        *w.extents(),
                        ninline,
                        *w.nextents() as u32,
                        extlist,
                        inline_bytes,
                        eb,
                    )
                })?;
                if !compressed.is_null() {
                    sift_r3_rb_ctx_delete(compressed);
                }
                crate::guard::host_try(|eb| {
                    sift_r3_bs_part_publish_caps_try(
                        *w.rel(),
                        hdr_ver,
                        pin.fmt21_flags,
                        req_compat,
                        eb,
                    )
                })?;
                *w.nextents() = 0;
                *w.extlist_blk() = INVALID_BLOCK_NUMBER;
                *w.extlist_n() = 0;
                *w.hdr_blk() = INVALID_BLOCK_NUMBER;
                let tid_bounds = [*w.tid_min(), *w.tid_max()];
                sift_r3_bs_part_build_desc(
                    &pin,
                    hdr_blk,
                    *w.stream_off(),
                    hdr_ver,
                    pin.fmt21_flags,
                    tid_bounds.as_ptr(),
                    (*w.excs()).data,
                    (*w.excs()).len,
                    (*w.excs()).len > 0,
                    &mut d,
                );
            }

            let d_bytes = (&mut d as *mut CPartDesc).cast::<u8>();
            *d_bytes.add(9) = (if !marks.is_null() {
                SIFT_PART_EXT_KEY_MARKS
            } else {
                0
            }) | (if stats_in { SIFT_PART_EXT_COL_STATS } else { 0 })
                | (if !pa_sec.is_null() {
                    SIFT_PART_EXT_PREAGG
                } else {
                    0
                });
            ptr::copy_nonoverlapping((*w.kmin()).as_ptr(), d_bytes.add(80), SIFT_BOUND_BYTES);
            ptr::copy_nonoverlapping((*w.kmax()).as_ptr(), d_bytes.add(120), SIFT_BOUND_BYTES);
            ptr::copy_nonoverlapping((*w.tmin()).as_ptr().cast::<u8>(), d_bytes.add(160), 16);
            ptr::copy_nonoverlapping((*w.tmax()).as_ptr().cast::<u8>(), d_bytes.add(176), 16);
            let nbytes = *d_bytes.add(72).cast::<u64>();
            sift_r3_bs_build_note_tiny((*w.bs()).cast(), nbytes <= SIFT_PACKED_SLOT_MAX_BYTES);
            Ok(d)
        })();
        sift_r3_mcxt_switch(old);
        *desc_out = res?;
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_stream_abort(w_raw: *mut c_void) {
    // SAFETY: `w_raw` is null or a valid `SiftPartStreamWriter`.
    unsafe {
        if w_raw.is_null() {
            return;
        }
        let w = CStreamPtr(w_raw.cast());
        if !(*w.bulk_run()).is_null() {
            sift_r3_bs_bulk_run_abort(*w.bulk_run());
            *w.bulk_run() = ptr::null_mut();
        }
        if *w.fallback_open() {
            sift_r3_bs_bulk_abort(w.fallback_w());
            *w.fallback_open() = false;
        }
        if *w.nextents() > 0
            || *w.extlist_blk() != INVALID_BLOCK_NUMBER
            || *w.hdr_blk() != INVALID_BLOCK_NUMBER
        {
            sift_r3_bs_abort_release_quiet(
                *w.cx(),
                *w.rel(),
                *w.part_gen(),
                *w.part_id(),
                *w.extents(),
                *w.nextents(),
                *w.extlist_blk(),
                *w.extlist_n(),
                *w.hdr_blk(),
            );
            *w.nextents() = 0;
            *w.extlist_blk() = INVALID_BLOCK_NUMBER;
            *w.extlist_n() = 0;
            *w.hdr_blk() = INVALID_BLOCK_NUMBER;
        }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_stream_release_parts(
    rel: *mut c_void,
    part_id: u64,
    descs: *const CPartDesc,
    nparts: c_int,
) {
    // SAFETY: `descs` has `nparts` valid `CPartDesc` entries.
    unsafe { part_stream_release_parts_impl(rel, part_id, descs, nparts) }
}
