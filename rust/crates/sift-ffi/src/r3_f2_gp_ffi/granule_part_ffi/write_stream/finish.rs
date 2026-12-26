//! Split submodule of `write_stream`.

use super::*;

pub(crate) unsafe fn add_nonnull_sec(
    secs: *mut CSecInput,
    nsec: &mut c_int,
    tag: u16,
    data: *const c_void,
    len: u64,
) {
    if !data.is_null() {
        // SAFETY: caller guarantees `secs` has room and `data` covers `len` bytes.
        unsafe { sift_part_add_section(secs, nsec, tag, 0, data, len, false) };
    }
}

pub(crate) fn part_rows_writer_finish_impl(
    w_ptr: *mut CPartRowsWriter,
) -> Result<CPartDesc, SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let w = unsafe { &mut *w_ptr };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let old = unsafe { sift_r3_mcxt_switch(w.cx) };
    // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
    let mut desc: CPartDesc = unsafe { core::mem::zeroed() };
    let res = (|| -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        if !w.inited || w.nrows < 1 {
            return Err(invalid_err("sift: a part holds at least one row"));
        }
        let rows = w.single_rows;
        let memory = w.single_memory;
        let zbytes = (w.nc.max(1) as usize) * (w.ng as usize) * core::mem::size_of::<CZone>();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let zraw = unsafe { sift_r3_rb_alloc(w.cx, zbytes.max(1), true, true, &mut eb) };
        if zraw.is_null() {
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        let zones = zraw.cast::<CZone>();
        for g in 0..w.ng as usize {
            for c in 0..w.nc as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *zones.add(c * (w.ng as usize) + g) = *w.zones_rm.add(g * (w.nc as usize) + c);
                }
            }
        }
        let mut schema = CStringInfoData {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
            pad: 0,
        };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_gpw_encode_schema_init_try(&mut schema, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        part_encode_schema_impl(
            &mut schema,
            w.nc,
            if !rows.is_null() {
                rows_cols(rows)
            } else {
                w.col_tmpl
            },
            ptr::null(),
            w.sort_cols.as_ptr(),
            w.sort_flags.as_ptr(),
            w.nsort,
            w.promos,
            w.npromo,
            if !rows.is_null() {
                rows_col_ids(rows)
            } else {
                ptr::null()
            },
            if !rows.is_null() {
                rows_ncol_ids(rows)
            } else {
                0
            },
            !rows.is_null() && rows_defaults_len(rows) > 0,
            if !rows.is_null() {
                rows_defaults_stamp(rows)
            } else {
                0
            },
        )?;

        let mut secs = [CSecInput::default(); 27];
        let mut nsec: c_int = 0;
        let mut pin = CPartIn::default();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_part_add_section(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_SCHEMA,
                SIFT_SEC_FLAG_REQUIRED,
                schema.data.cast(),
                schema.len as u64,
                false,
            );
            if !rows.is_null() && rows_defaults_len(rows) > 0 {
                sift_part_add_section(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_SCHEMA_DEFAULTS,
                    0,
                    rows_defaults(rows),
                    rows_defaults_len(rows),
                    false,
                );
            }
            sift_part_add_section(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_GRANULE_DIR,
                SIFT_SEC_FLAG_REQUIRED,
                w.dir.cast(),
                (w.ng as u64) * core::mem::size_of::<CGranuleDesc>() as u64,
                false,
            );
            sift_part_add_section(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_GRANULES,
                SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_NO_CRC,
                w.gdata.data.cast(),
                w.gdata.len,
                false,
            );
            if w.dictsec.len > 0 {
                sift_part_add_section(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_DICTS,
                    SIFT_SEC_FLAG_REQUIRED,
                    w.dictsec.data.cast(),
                    w.dictsec.len,
                    false,
                );
            }
        }
        if w.vers.len > 0 {
            let mut allow_compact = false;
            let rc =
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_gpw_allow_compact_vers_try(w.rel, &mut allow_compact, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_gpw_vers_maybe_compact_try(
                    allow_compact,
                    &mut w.vers,
                    &mut pin.fmt21_flags,
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_part_add_section(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_VERS,
                    SIFT_SEC_FLAG_REQUIRED,
                    w.vers.data.cast(),
                    w.vers.len,
                    false,
                );
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_part_add_section(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_TID_INDEX,
                0,
                w.tix.cast(),
                (w.ng as u64) * core::mem::size_of::<CTidIndexEntry>() as u64,
                false,
            );
            sift_part_add_section(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_TID_OFFSETS,
                0,
                w.tid_end.cast(),
                (w.ng as u64) * 4,
                false,
            );
        }
        if !rows.is_null() && rows_nsource_gens(rows) > 0 {
            let nsrc = rows_nsource_gens(rows) as usize;
            let gens = scope_alloc(nsrc * 8, false)?.cast::<u64>();
            let tag = if source_granules_match(rows, w.gstart, w.ng) {
                SEC_GRANULE_SOURCE_GENS
            } else {
                SEC_COMPACT_SOURCE_GENS
            };
            let srcs = rows_sources(rows);
            for i in 0..nsrc {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *gens.add(i) = (*srcs.add(i)).part_gen };
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_part_add_section(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    tag,
                    0,
                    gens.cast(),
                    (nsrc as u64) * 8,
                    false,
                );
            }
        }
        if !rows.is_null() {
            for (tag, data, len) in [
                (
                    SEC_COMPACT_LINEAGE,
                    rows_compact_lineage(rows),
                    rows_compact_lineage_len(rows),
                ),
                (
                    SEC_TRANSFORM_EVENT,
                    rows_transform_event(rows),
                    rows_transform_event_len(rows),
                ),
                (
                    SEC_GRANULE_STATE,
                    rows_granule_state(rows),
                    rows_granule_state_len(rows),
                ),
            ] {
                if !data.is_null() && len > 0 {
                    // SAFETY: appends metadata section descriptor.
                    unsafe { add_nonnull_sec(secs.as_mut_ptr(), &mut nsec, tag, data, len) };
                }
            }
        }
        if !w.pa.is_null() {
            let (mut pa_len, mut pa_sec) = (0u64, ptr::null_mut());
            crate::guard::host_try(|eb| {
                // SAFETY: finishes preagg section.
                unsafe { sift_r3_gpw_preagg_finish_try(w.pa, &mut pa_len, &mut pa_sec, eb) }
            })?;
            // SAFETY: appends preagg section descriptor.
            unsafe {
                sift_part_add_section(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_PREAGG,
                    0,
                    pa_sec,
                    pa_len,
                    false,
                );
            }
        }
        if !w.dl.is_null() {
            let (mut dl_len, mut dl_sec) = (0u64, ptr::null_mut());
            crate::guard::host_try(|eb| {
                // SAFETY: finishes derived list section.
                unsafe { sift_r3_gpw_derived_finish_try(w.dl, w.ng, &mut dl_len, &mut dl_sec, eb) }
            })?;
            // SAFETY: appends derived list section when non-null.
            unsafe {
                add_nonnull_sec(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_DERIVED_LIST,
                    dl_sec,
                    dl_len,
                );
            }
        }
        // SAFETY: appends zones section descriptor.
        unsafe {
            sift_part_add_section(
                secs.as_mut_ptr(),
                &mut nsec,
                SEC_ZONES,
                0,
                zones.cast(),
                (w.nc as u64) * (w.ng as u64) * core::mem::size_of::<CZone>() as u64,
                false,
            );
        }
        if !w.sum.agg_totals.is_null() {
            let (mut alen, mut asec) = (0u64, ptr::null_mut());
            crate::guard::host_try(|eb| {
                // SAFETY: finishes agg totals section.
                unsafe {
                    sift_r3_gpw_agg_totals_finish_try(
                        w.sum.agg_totals,
                        w.ng as u32,
                        &mut alen,
                        &mut asec,
                        eb,
                    )
                }
            })?;
            // SAFETY: appends agg totals section when non-null.
            unsafe { add_nonnull_sec(secs.as_mut_ptr(), &mut nsec, SEC_AGG_TOTALS, asec, alen) };
        }
        if w.range_zones.len > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_part_add_section(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_RANGE_ZONES,
                    0,
                    w.range_zones.data.cast(),
                    w.range_zones.len,
                    false,
                )
            };
        }
        if w.time_col > 0 {
            part_add_tstride_section_impl(
                secs.as_mut_ptr(),
                &mut nsec,
                w.ng as u32,
                w.tstride_off,
                &w.tstride,
            )?;
        }
        if w.excs.len > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_part_add_section(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_VARIANT_EXC,
                    0,
                    w.excs.data.cast(),
                    w.excs.len,
                    false,
                )
            };
        }

        let mut aux = CAuxBudget::default();
        let data_bytes = w.gdata.len + w.dictsec.len;
        let comp_b = if !rows.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_part_compressible_bytes(rows, data_bytes) }
        } else {
            w.gdata.len
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_aux_begin(
                (&raw mut aux).cast(),
                data_bytes,
                comp_b,
                inline_sec_bytes(&secs, nsec as usize),
                w.nrows as u32,
                w.ng as u32,
                w.level as u32,
            );
        }
        let mut marks = ptr::null_mut();
        let mut marks_len = 0u64;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_gpw_key_marks_finish_try(
                w.marks,
                w.sum.comp_bytes / 10,
                w.ng,
                &mut marks_len,
                &mut marks,
                &mut eb,
            )
        };
        w.marks = ptr::null_mut();
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if !marks.is_null()
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            && !unsafe { sift_aux_marks((&raw mut aux).cast(), sift_key_marks_aux_bytes(marks, marks_len)) }
        {
            marks = ptr::null_mut();
        }
        let mut statsec = ptr::null_mut();
        let mut stats_len = 0u64;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_gpw_col_stats_finish_try(
                w.sum.col_stats,
                w.nc,
                w.dicts.cast(),
                w.ng,
                &mut stats_len,
                &mut statsec,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let stats_in = unsafe { sift_aux_col_stats((&raw mut aux).cast(), stats_len) };

        let mut has_tid_hash = false;
        let mut has_row_pack = false;
        let mut skipsec = CPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        if !rows.is_null() {
            let mut explicit_skip = false;
            let sdecl = rows_skip_decl(rows);
            if !sdecl.is_null() {
                for c in 0..w.nc as usize {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    if unsafe { *sdecl.add(c) } != 0 {
                        explicit_skip = true;
                        break;
                    }
                }
            }
            if w.tier >= SIFT_TIER_WARM_L1 || (w.level > 0 && explicit_skip) {
                let mut ok = false;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_gpw_skip_build_try(
                        rows,
                        w.gstart,
                        w.ng,
                        w.dicts.cast(),
                        w.promos,
                        (&raw mut aux).cast(),
                        &mut skipsec,
                        &mut ok,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                if ok {
                    // SAFETY: charges aux budget and appends skip index section.
                    unsafe {
                        sift_aux_charge((&raw mut aux).cast(), skipsec.len);
                        add_nonnull_sec(
                            secs.as_mut_ptr(),
                            &mut nsec,
                            SEC_SKIP_INDEX,
                            skipsec.data.cast(),
                            skipsec.len,
                        );
                    }
                }
            }
            if w.level > 0 {
                let mut pdata = ptr::null();
                let mut plen = 0u64;
                let mut ok = false;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_gpw_point_dir_build_try(
                        rows,
                        w.gstart,
                        w.ng,
                        w.gdata.len,
                        &mut pdata,
                        &mut plen,
                        &mut ok,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                if ok {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_part_add_section(
                            secs.as_mut_ptr(),
                            &mut nsec,
                            SEC_POINT,
                            0,
                            pdata,
                            plen,
                            false,
                        )
                    };
                }
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let idx_tbl = unsafe { sift_r3_gpw_indexed_table(w.rel, rows_ncol_ids(rows)) };
            let mut rdata = ptr::null();
            let mut rlen = 0u64;
            if idx_tbl && w.level > 0 && rows_nrows(rows) >= SIFT_TID_HASH_MIN_ROWS {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_gpw_row_pack_build_try(
                        rows,
                        w.gdata.len,
                        &mut rdata,
                        &mut rlen,
                        &mut has_row_pack,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
            }
            let mut tidhash = ptr::null_mut();
            let mut th_len = 0u64;
            if idx_tbl {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_gpw_tid_hash_build_try(
                        rows,
                        w.level,
                        w.gstart,
                        w.ng,
                        has_row_pack,
                        &mut th_len,
                        &mut tidhash,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
            }
            has_tid_hash = !tidhash.is_null();
            has_row_pack = has_row_pack && has_tid_hash;
            if has_tid_hash {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_part_add_section(
                        secs.as_mut_ptr(),
                        &mut nsec,
                        SEC_TID_HASH,
                        0,
                        tidhash.cast(),
                        th_len,
                        false,
                    )
                };
            }
            if has_row_pack {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_part_add_section(
                        secs.as_mut_ptr(),
                        &mut nsec,
                        SEC_ROW_PACK,
                        0,
                        rdata,
                        rlen,
                        false,
                    )
                };
            }
            if !rows_kll(rows).is_null()
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                && unsafe { sift_r3_gpw_aux_kll_explicit_k(&aux, u16::MAX) } > 0
            {
                let seed = if !rows_admission(rows).is_null() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *rows_tid(rows) }
                } else {
                    w.part_gen
                };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_gpw_kll_build_sec_try(
                        w.cx,
                        rows,
                        seed,
                        (&raw mut aux).cast(),
                        secs.as_mut_ptr(),
                        &mut nsec,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
            }
        }
        if !marks.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_part_add_section(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_KEY_MARKS,
                    0,
                    marks,
                    marks_len,
                    false,
                )
            };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_gpw_daymask_add_sec_try(&mut w.daymask, secs.as_mut_ptr(), &mut nsec, &mut eb)
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if stats_in {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_part_add_section(
                    secs.as_mut_ptr(),
                    &mut nsec,
                    SEC_COL_STATS,
                    0,
                    statsec,
                    stats_len,
                    false,
                )
            };
        }
        if !w.sum.mstats.is_null() {
            let mut mlen = 0u64;
            let mut msec = ptr::null_mut();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_gpw_mstats_finish_try(
                    w.sum.mstats,
                    w.dicts.cast(),
                    w.nc,
                    w.ng as u32,
                    w.nrows as u64,
                    &mut mlen,
                    &mut msec,
                    &mut eb,
                )
            };
            w.sum.mstats = ptr::null_mut();
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            if !msec.is_null() && mlen > 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_part_add_section(
                        secs.as_mut_ptr(),
                        &mut nsec,
                        SEC_MERGEABLE_STATS,
                        0,
                        msec,
                        mlen,
                        false,
                    )
                };
            }
        }
        if !rows.is_null() && memory.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_gpw_uniq_filter_sec_try(
                    w.rel,
                    rows,
                    w.cx,
                    secs.as_mut_ptr(),
                    &mut nsec,
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }

        let mut tmin = [0i64; SIFT_MANIFEST_TIME_COLS];
        let mut tmax = [0i64; SIFT_MANIFEST_TIME_COLS];
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let tb_flags = unsafe {
            sift_r3_gpw_part_zones_time_bounds(
                zones.cast(),
                w.ng,
                w.ng,
                1,
                w.time_cols.as_ptr(),
                tmin.as_mut_ptr(),
                tmax.as_mut_ptr(),
            )
        };
        pin.part_id = w.part_id;
        pin.part_gen = w.part_gen;
        pin.level = w.level;
        pin.ncols = w.nc as u16;
        pin.flags = (if w.level == 0 {
            SIFT_PART_FLAG_L0_MICRO
        } else {
            0
        }) | (if w.sum.unfrozen {
            SIFT_PART_FLAG_UNFROZEN
        } else {
            SIFT_PART_FLAG_ALL_VISIBLE
        }) | (if w.nsort == 0 {
            SIFT_PART_FLAG_UNKEYED
        } else {
            0
        }) | w.part_flags
            | tb_flags;
        pin.nrows = w.nrows as u64;
        pin.ngranules = w.ng as u32;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        pin.granule_rows = unsafe { sift_r3_gpw_f2_granule_rows() as u32 };
        pin.min_xid = w.sum.pmin;
        pin.max_xid = w.sum.pmax;
        pin.sections = secs.as_ptr();
        pin.nsections = nsec;
        pin.inline_extent_cap = -1;
        pin.bulk_tail = w.bulk_tail;
        pin.admission = if w.has_admission {
            &w.admission
        } else {
            ptr::null()
        };

        if !memory.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_mcxt_switch(old) };
            let mut mpart = ptr::null_mut();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_gpw_part_in_memory_try(w.rel, &pin, &mut desc, &mut mpart, &mut eb)
            };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_mcxt_switch(w.cx) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *memory = mpart };
        } else {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_gpw_part_write_try(w.rel, &pin, &mut desc, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *pdesc_ext_flags_mut(&mut desc) = (if !marks.is_null() {
                SIFT_PART_EXT_KEY_MARKS
            } else {
                0
            }) | (if stats_in {
                SIFT_PART_EXT_COL_STATS
            } else {
                0
            }) | (if has_tid_hash {
                SIFT_PART_EXT_TID_HASH
            } else {
                0
            }) | (if has_row_pack {
                SIFT_PART_EXT_ROW_PACK
            } else {
                0
            }) | (if !w.pa.is_null() {
                SIFT_PART_EXT_PREAGG
            } else {
                0
            });
            ptr::copy_nonoverlapping(
                w.kmin.as_ptr(),
                pdesc_key_lo_mut(&mut desc),
                SIFT_BOUND_BYTES,
            );
            ptr::copy_nonoverlapping(
                w.kmax.as_ptr(),
                pdesc_key_hi_mut(&mut desc),
                SIFT_BOUND_BYTES,
            );
            ptr::copy_nonoverlapping(
                tmin.as_ptr(),
                pdesc_time_min_mut(&mut desc),
                SIFT_MANIFEST_TIME_COLS,
            );
            ptr::copy_nonoverlapping(
                tmax.as_ptr(),
                pdesc_time_max_mut(&mut desc),
                SIFT_MANIFEST_TIME_COLS,
            );
        }
        if !w.dicts.is_null() {
            for c in 0..w.nc as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let d = unsafe { *w.dicts.add(c) };
                if !d.is_null() {
                    let slot = dict_enc_row_codes_slot(d);
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let rc_ptr = unsafe { *slot };
                    let keep =
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        !rows.is_null() && !unsafe { (*rows_cols(rows).add(c)).pdict }.is_null();
                    if !rc_ptr.is_null() && !keep {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe {
                            scope_free(rc_ptr.cast());
                            *slot = ptr::null_mut();
                        }
                    }
                }
            }
        }
        if !w.codecs.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_gpw_codecs_free(w.codecs) };
        }
        Ok(())
    })();
    let cx = w.cx;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_mcxt_switch(old) };
    if res.is_ok() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_ctx_delete(cx) };
    }
    res.map(|()| desc)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_rows_writer_open(
    rel: *mut c_void,
    part_id: u32,
    part_gen: u64,
    level: u16,
    tier: c_int,
    out: *mut *mut CPartRowsWriter,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let w = part_rows_writer_open_impl(rel, part_id, part_gen, level, tier)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = w };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_rows_writer_append(
    w: *mut CPartRowsWriter,
    rows: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, { part_rows_writer_append_impl(w, rows) })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_rows_writer_finish(
    w: *mut CPartRowsWriter,
    out: *mut CPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let d = part_rows_writer_finish_impl(w)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = d };
        Ok(())
    })
}
