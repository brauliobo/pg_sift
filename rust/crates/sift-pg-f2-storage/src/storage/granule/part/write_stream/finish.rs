use super::*;
use sift_pg_base::zero::FromZeros;
#[inline]
unsafe fn add_sec_flagged<T>(
    secs: &mut [CSecInput; 27],
    nsec: &mut c_int,
    tag: u16,
    flags: u16,
    data: *const T,
    len: u64,
) {
    unsafe { sift_part_add_section(secs.as_mut_ptr(), nsec, tag, flags, data.cast(), len, false) };
}
pub(crate) unsafe fn add_nonnull_sec(secs: *mut CSecInput, nsec: &mut c_int, tag: u16, data: *const u8, len: u64) {
    if !data.is_null() {
        unsafe { sift_part_add_section(secs, nsec, tag, 0, data.cast(), len, false) };
    }
}
pub(crate) unsafe fn part_rows_writer_finish_impl(writer: *mut CPartRowsWriter) -> Result<CPartDesc, SiftError> {
    let w = unsafe { &mut *writer };
    let old = unsafe { sift_pg_base::pg::mcxt_current() };
    let mut desc: CPartDesc = FromZeros::new_zeroed();
    let res = {
        let _mcxt = unsafe { PgMcxtGuard::switch(w.cx.cast()) };
        (|| -> Result<(), SiftError> {
            if !w.inited || w.nrows < 1 {
                return Err(invalid_err("sift: a part holds at least one row"));
            }
            let rows = w.single_rows;
            let batch = unsafe { rows.cast::<CRows>().as_ref() };
            let memory = w.single_memory;
            let zbytes = (w.nc.max(1) as usize) * (w.ng as usize) * core::mem::size_of::<CZone>();
            let zraw = unsafe { sift_f2d_alloc_huge(w.cx.cast(), zbytes.max(1), true)? };
            let zones = zraw.cast::<CZone>();
            for g in 0..w.ng as usize {
                for c in 0..w.nc as usize {
                    unsafe {
                        *zones.add(c * (w.ng as usize) + g) = *w.zones_rm.add(g * (w.nc as usize) + c);
                    }
                }
            }
            let mut schema = CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
            unsafe { sift_pg_base::host_result!(sift_r3_gpw_encode_schema_init_try(&mut schema)) }?;
            part_encode_schema_impl(
                &mut schema,
                w.nc,
                batch.map_or(w.col_tmpl, |r| r.cols),
                ptr::null(),
                w.sort_cols.as_ptr(),
                w.sort_flags.as_ptr(),
                w.nsort,
                w.promos,
                w.npromo,
                batch.map_or(ptr::null(), |r| r.col_ids.cast()),
                batch.map_or(0, |r| r.ncol_ids),
                batch.is_some_and(|r| r.defaults_len > 0),
                batch.map_or(0, |r| r.defaults_stamp),
            )?;
            let mut secs = [CSecInput::default(); 27];
            let mut nsec: c_int = 0;
            let mut pin = CPartIn::default();
            unsafe {
                add_sec_flagged(
                    &mut secs,
                    &mut nsec,
                    SEC_SCHEMA,
                    SIFT_SEC_FLAG_REQUIRED,
                    schema.data,
                    schema.len as u64,
                );
                if let Some(input) = batch.filter(|r| r.defaults_len > 0) {
                    add_sec_flagged(&mut secs, &mut nsec, SEC_SCHEMA_DEFAULTS, 0, input.defaults, input.defaults_len);
                }
                add_sec_flagged(
                    &mut secs,
                    &mut nsec,
                    SEC_GRANULE_DIR,
                    SIFT_SEC_FLAG_REQUIRED,
                    w.dir,
                    (w.ng as u64) * core::mem::size_of::<CGranuleDesc>() as u64,
                );
                add_sec_flagged(
                    &mut secs,
                    &mut nsec,
                    SEC_GRANULES,
                    SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_NO_CRC,
                    w.gdata.data,
                    w.gdata.len,
                );
                if w.dictsec.len > 0 {
                    add_sec_flagged(
                        &mut secs,
                        &mut nsec,
                        SEC_DICTS,
                        SIFT_SEC_FLAG_REQUIRED,
                        w.dictsec.data,
                        w.dictsec.len,
                    );
                }
            }
            if w.vers.len > 0 {
                let mut allow_compact = false;
                unsafe {
                    sift_pg_base::host_result!(sift_r3_gpw_allow_compact_vers_try(w.rel.as_ref(), &mut allow_compact))
                }?;
                unsafe {
                    sift_pg_base::host_result!(sift_r3_gpw_vers_maybe_compact_try(
                        allow_compact,
                        &mut w.vers,
                        &mut pin.fmt21_flags
                    ))
                }?;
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
            let gens: Vec<u64>;
            if let Some(input) = batch.filter(|r| r.nsource_gens > 0) {
                let sources = unsafe { opt_slice(input.sources.cast::<CGranuleSource>(), input.nsource_gens as usize) };
                let starts = unsafe { opt_slice(w.gstart, w.ng as usize + 1) };
                let tag = if unsafe { source_granules_match(input.source_order, sources, starts) } {
                    SEC_GRANULE_SOURCE_GENS
                } else {
                    SEC_COMPACT_SOURCE_GENS
                };
                gens = sources.iter().map(|src| src.part_gen).collect();
                unsafe { add_sec(&mut secs, &mut nsec, tag, gens.as_ptr().cast(), (gens.len() as u64) * 8) };
            }
            if let Some(input) = batch {
                for (tag, data, len) in [
                    (SEC_COMPACT_LINEAGE, input.compact_lineage, input.compact_lineage_len),
                    (SEC_TRANSFORM_EVENT, input.transform_event, input.transform_event_len),
                    (SEC_GRANULE_STATE, input.granule_state, input.granule_state_len),
                ] {
                    if !data.is_null() && len > 0 {
                        unsafe { add_nonnull_sec(secs.as_mut_ptr(), &mut nsec, tag, data.cast(), len) };
                    }
                }
            }
            if !w.pa.is_null() {
                let (pa_len, pa_sec) =
                    sift_pg_base::guard::host_out((0u64, ptr::null_mut()), |(pa_len, pa_sec), eb| unsafe {
                        sift_r3_gpw_preagg_finish_try(w.pa.cast(), pa_len, pa_sec, eb)
                    })?;
                unsafe {
                    sift_part_add_section(secs.as_mut_ptr(), &mut nsec, SEC_PREAGG, 0, pa_sec.cast(), pa_len, false);
                }
            }
            if !w.dl.is_null() {
                let (dl_len, dl_sec) =
                    sift_pg_base::guard::host_out((0u64, ptr::null_mut()), |(dl_len, dl_sec), eb| unsafe {
                        sift_r3_gpw_derived_finish_try(w.dl.cast(), w.ng, dl_len, dl_sec, eb)
                    })?;
                unsafe {
                    add_nonnull_sec(secs.as_mut_ptr(), &mut nsec, SEC_DERIVED_LIST, dl_sec.cast(), dl_len);
                }
            }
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
                let (alen, asec) = sift_pg_base::guard::host_out((0u64, ptr::null_mut()), |(alen, asec), eb| unsafe {
                    sift_r3_gpw_agg_totals_finish_try(w.sum.agg_totals.cast(), w.ng as u32, alen, asec, eb)
                })?;
                unsafe { add_nonnull_sec(secs.as_mut_ptr(), &mut nsec, SEC_AGG_TOTALS, asec.cast(), alen) };
            }
            if w.range_zones.len > 0 {
                unsafe { add_sec(&mut secs, &mut nsec, SEC_RANGE_ZONES, w.range_zones.data.cast(), w.range_zones.len) };
            }
            if w.time_col > 0 {
                part_add_tstride_section_impl(secs.as_mut_ptr(), &mut nsec, w.ng as u32, w.tstride_off, &w.tstride)?;
            }
            if w.excs.len > 0 {
                unsafe { add_sec(&mut secs, &mut nsec, SEC_VARIANT_EXC, w.excs.data.cast(), w.excs.len) };
            }
            let mut aux = CAuxBudget::default();
            let data_bytes = w.gdata.len + w.dictsec.len;
            let comp_b = if batch.is_some() {
                unsafe { sift_part_compressible_bytes(rows.cast(), data_bytes) }
            } else {
                w.gdata.len
            };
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
            let result = sift_pg_base::guard::call_host(|eb| unsafe {
                sift_r3_gpw_key_marks_finish_try(
                    w.marks.cast(),
                    w.sum.comp_bytes / 10,
                    w.ng,
                    &mut marks_len,
                    &mut marks,
                    eb,
                )
            });
            w.marks = ptr::null_mut();
            result?;
            if !marks.is_null()
                && !unsafe { sift_aux_marks((&raw mut aux).cast(), sift_key_marks_aux_bytes(marks.cast(), marks_len)) }
            {
                marks = ptr::null_mut();
            }
            let mut statsec = ptr::null_mut();
            let mut stats_len = 0u64;
            unsafe {
                sift_pg_base::host_result!(sift_r3_gpw_col_stats_finish_try(
                    w.sum.col_stats,
                    w.nc,
                    w.dicts,
                    w.ng,
                    &mut stats_len,
                    &mut statsec
                ))
            }?;
            let stats_in = unsafe { sift_aux_col_stats((&raw mut aux).cast(), stats_len) };
            let mut has_tid_hash = false;
            let mut has_row_pack = false;
            let mut skipsec = CPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
            if let Some(input) = batch {
                let mut explicit_skip = false;
                let sdecl = input.skip_decl;
                if !sdecl.is_null() {
                    for c in 0..w.nc as usize {
                        if unsafe { *sdecl.add(c) } != 0 {
                            explicit_skip = true;
                            break;
                        }
                    }
                }
                if w.tier >= SIFT_TIER_WARM_L1 || (w.level > 0 && explicit_skip) {
                    let mut ok = false;
                    unsafe {
                        crate::f2::storage::part::skip_build::sift_rs_skip_build(
                            rows.cast(),
                            w.gstart,
                            w.ng,
                            w.dicts.cast(),
                            w.promos,
                            (&raw mut aux).cast(),
                            &mut skipsec,
                            &mut ok,
                        )
                    }?;
                    if ok {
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
                    let result = sift_pg_base::guard::call_host(|eb| unsafe {
                        sift_r3_gpw_point_dir_build_try(
                            sift_pg_col::gran::write_stream::SiftR3GpwPointDirBuildTryArgs {
                                rows,
                                gstart: w.gstart,
                                ng: w.ng,
                                gdata_len: w.gdata.len,
                                data_out: &mut pdata,
                                len_out: &mut plen,
                                ok: &mut ok,
                                err: eb,
                            },
                        )
                    });
                    result?;
                    if ok {
                        unsafe { add_sec(&mut secs, &mut nsec, SEC_POINT, pdata.cast(), plen) };
                    }
                }
                let idx_tbl = unsafe { sift_r3_gpw_indexed_table(w.rel, input.ncol_ids) };
                let mut rdata = ptr::null();
                let mut rlen = 0u64;
                if idx_tbl && w.level > 0 && input.nrows >= SIFT_TID_HASH_MIN_ROWS as i32 {
                    unsafe {
                        sift_pg_base::host_result!(sift_r3_gpw_row_pack_build_try(
                            rows,
                            w.gdata.len,
                            &mut rdata,
                            &mut rlen,
                            &mut has_row_pack
                        ))
                    }?;
                }
                let mut tidhash = ptr::null_mut();
                let mut th_len = 0u64;
                if idx_tbl {
                    unsafe {
                        sift_pg_base::host_result!(sift_r3_gpw_tid_hash_build_try(
                            rows.cast(),
                            w.level,
                            w.gstart,
                            w.ng,
                            has_row_pack,
                            &mut th_len,
                            &mut tidhash
                        ))
                    }?;
                }
                has_tid_hash = !tidhash.is_null();
                has_row_pack = has_row_pack && has_tid_hash;
                if has_tid_hash {
                    unsafe { add_sec(&mut secs, &mut nsec, SEC_TID_HASH, tidhash.cast(), th_len) };
                }
                if has_row_pack {
                    unsafe { add_sec(&mut secs, &mut nsec, SEC_ROW_PACK, rdata.cast(), rlen) };
                }
                if !input.kll.is_null() && unsafe { sift_r3_gpw_aux_kll_explicit_k(&aux, u16::MAX) } > 0 {
                    let seed = if !input.admission.is_null() { unsafe { *input.tid } } else { w.part_gen };
                    unsafe {
                        sift_pg_base::host_result!(sift_r3_gpw_kll_build_sec_try(
                            w.cx.cast(),
                            rows.cast(),
                            seed,
                            (&raw mut aux),
                            secs.as_mut_ptr(),
                            &mut nsec
                        ))
                    }?;
                }
            }
            if !marks.is_null() {
                unsafe { add_sec(&mut secs, &mut nsec, SEC_KEY_MARKS, marks.cast(), marks_len) };
            }
            unsafe {
                sift_pg_base::host_result!(sift_r3_gpw_daymask_add_sec_try(
                    &mut w.daymask,
                    secs.as_mut_ptr(),
                    &mut nsec
                ))
            }?;
            if stats_in {
                unsafe { add_sec(&mut secs, &mut nsec, SEC_COL_STATS, statsec.cast(), stats_len) };
            }
            if !w.sum.mstats.is_null() {
                let mut mlen = 0u64;
                let mut msec = ptr::null_mut();
                let result = sift_pg_base::guard::call_host(|eb| unsafe {
                    sift_r3_gpw_mstats_finish_try(sift_pg_col::gran::write_stream::SiftR3GpwMstatsFinishTryArgs {
                        ms: w.sum.mstats,
                        dicts: w.dicts,
                        nc: w.nc,
                        ng: w.ng as u32,
                        nrows: w.nrows as u64,
                        len_out: &mut mlen,
                        out: &mut msec,
                        err: eb,
                    })
                });
                w.sum.mstats = ptr::null_mut();
                result?;
                if !msec.is_null() && mlen > 0 {
                    unsafe { add_sec(&mut secs, &mut nsec, SEC_MERGEABLE_STATS, msec.cast(), mlen) };
                }
            }
            if !rows.is_null() && memory.is_null() {
                unsafe {
                    sift_pg_base::host_result!(sift_r3_gpw_uniq_filter_sec_try(
                        w.rel.as_ref(),
                        rows.cast(),
                        w.cx.cast(),
                        secs.as_mut_ptr(),
                        &mut nsec
                    ))
                }?;
            }
            let mut tmin = [0i64; SIFT_MANIFEST_TIME_COLS];
            let mut tmax = [0i64; SIFT_MANIFEST_TIME_COLS];
            let tb_flags = unsafe {
                sift_r3_gpw_part_zones_time_bounds(
                    zones,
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
            pin.flags = (if w.level == 0 { SIFT_PART_FLAG_L0_MICRO } else { 0 })
                | (if w.sum.unfrozen { SIFT_PART_FLAG_UNFROZEN } else { SIFT_PART_FLAG_ALL_VISIBLE })
                | (if w.nsort == 0 { SIFT_PART_FLAG_UNKEYED } else { 0 })
                | w.part_flags
                | tb_flags;
            pin.nrows = w.nrows as u64;
            pin.ngranules = w.ng as u32;
            pin.granule_rows = unsafe { sift_r3_gpw_f2_granule_rows() as u32 };
            pin.min_xid = w.sum.pmin;
            pin.max_xid = w.sum.pmax;
            pin.sections = secs.as_ptr();
            pin.nsections = nsec;
            pin.inline_extent_cap = -1;
            pin.bulk_tail = w.bulk_tail;
            pin.admission = if w.has_admission { &w.admission } else { ptr::null() };
            if !memory.is_null() {
                let mut mpart = ptr::null_mut();
                {
                    let _old_mcxt = unsafe { PgMcxtGuard::switch(old) };
                    unsafe {
                        crate::f2::storage::part::base::format_exports::sift_r3_part_in_memory(
                            w.rel.as_ref(),
                            &pin,
                            &mut desc,
                            &mut mpart,
                        )
                    }?;
                }
                unsafe { *memory = mpart.cast() };
            } else {
                unsafe { crate::f2::storage::part::base::format_exports::sift_r3_part_write(w.rel, &pin, &mut desc) }?;
            }
            unsafe {
                let desc = &mut *ptr::from_mut(&mut desc).cast::<CSiftPartDesc>();
                desc.ext_flags = (if !marks.is_null() { SIFT_PART_EXT_KEY_MARKS } else { 0 })
                    | (if stats_in { SIFT_PART_EXT_COL_STATS } else { 0 })
                    | (if has_tid_hash { SIFT_PART_EXT_TID_HASH } else { 0 })
                    | (if has_row_pack { SIFT_PART_EXT_ROW_PACK } else { 0 })
                    | (if !w.pa.is_null() { SIFT_PART_EXT_PREAGG } else { 0 });
                desc.key_lo = w.kmin;
                desc.key_hi = w.kmax;
                desc.time_min = tmin;
                desc.time_max = tmax;
            }
            if !w.dicts.is_null() {
                for (c, &d) in
                    unsafe { sift_pg_base::guard::opt_slice(w.dicts, w.nc.max(0) as usize) }.iter().enumerate()
                {
                    let keep = batch.is_some_and(|r| !unsafe { (*r.cols.add(c)).pdict }.is_null());
                    if !keep && let Some(dict) = unsafe { d.cast::<CR3DictEnc>().as_mut() } {
                        unsafe { scope_free(core::mem::replace(&mut dict.row_codes, ptr::null_mut())) };
                    }
                }
            }
            if !w.codecs.is_null() {
                unsafe { crate::f2::storage::codec::p1::part_codecs::sift_part_codecs_free(w.codecs) };
            }
            Ok(())
        })()
    };
    res?;
    let cx = w.cx;
    unsafe { crate::f2::storage::common::pg_mcxt_delete(cx) };
    Ok(desc)
}
pub fn sift_r3_part_rows_writer_open(
    rel: *mut sift_abi::HostRel,
    part_id: u32,
    part_gen: u64,
    level: u16,
    tier: c_int,
    out: &mut *mut CPartRowsWriter,
) -> Result<(), sift_host::SiftError> {
    let w = part_rows_writer_open_impl(rel, part_id, part_gen, level, tier)?;
    *out = w;
    Ok(())
}
pub unsafe fn sift_r3_part_rows_writer_append(
    w: *mut CPartRowsWriter,
    rows: *const CRows,
) -> Result<(), sift_host::SiftError> {
    unsafe { part_rows_writer_append_impl(&mut *w, &*rows) }
}
pub unsafe fn sift_r3_part_rows_writer_finish(
    w: *mut CPartRowsWriter,
    out: &mut CPartDesc,
) -> Result<(), sift_host::SiftError> {
    let d = unsafe { part_rows_writer_finish_impl(w) }?;
    *out = d;
    Ok(())
}
#[inline]
unsafe fn add_sec(secs: &mut [CSecInput], nsec: &mut c_int, tag: u16, data: *const u8, len: u64) {
    unsafe { sift_part_add_section(secs.as_mut_ptr(), nsec, tag, 0, data, len, false) };
}
