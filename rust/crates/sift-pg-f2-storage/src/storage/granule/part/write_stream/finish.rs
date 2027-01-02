use super::*;
use sift_pg_base::zero::FromZeros;
pub(crate) fn add_nonnull_sec(secs: &mut [CSecInput], nsec: &mut c_int, section: CSecInput) {
    if !section.data.is_null() {
        sift_part_add_section(secs, nsec, section);
    }
}
pub(crate) fn part_rows_writer_finish_impl(mut writer: PartRowsWriter<'_>) -> Result<CPartDesc, SiftError> {
    unsafe {
        let w = &mut *writer.state;
        let old = sift_pg_base::pg::mcxt_current();
        let mut desc: CPartDesc = FromZeros::new_zeroed();
        let res = {
            let _mcxt = PgMcxtGuard::switch(w.cx.cast());
            (|| -> Result<(), SiftError> {
                if !w.inited || w.nrows < 1 {
                    return Err(invalid_err("sift: a part holds at least one row"));
                }
                let rows = w.single_rows;
                let batch = rows.cast::<CRows>().as_ref();
                let memory = w.single_memory;
                let zbytes = (w.nc.max(1) as usize) * (w.ng as usize) * core::mem::size_of::<CZone>();
                let zraw = sift_f2d_alloc_huge(w.cx.cast::<sift_abi::HostMemCtx>().as_ref(), zbytes.max(1), true)?
                    .into_raw()
                    .cast::<core::ffi::c_void>();
                let zones = zraw.cast::<CZone>();
                for g in 0..w.ng as usize {
                    for c in 0..w.nc as usize {
                        {
                            *zones.add(c * (w.ng as usize) + g) = *w.zones_rm.add(g * (w.nc as usize) + c);
                        }
                    }
                }
                let mut schema = sift_pg_col::common::init_strinfo()?;
                let cols = opt_slice(batch.map_or(w.col_tmpl, |r| r.cols), w.nc as usize);
                let nsort = w.nsort as usize;
                part_encode_schema_impl(
                    &mut schema,
                    cols.iter().map(|col| col.kind),
                    &w.sort_cols[..nsort],
                    &w.sort_flags[..nsort],
                    opt_slice(w.promos, cols.len()),
                    w.npromo,
                    batch.map_or(&[][..], |r| opt_slice(r.col_ids.cast(), r.ncol_ids as usize)),
                    batch.is_some_and(|r| r.defaults_len > 0),
                    batch.map_or(0, |r| r.defaults_stamp),
                )?;
                let mut secs = [CSecInput::default(); 27];
                let mut nsec: c_int = 0;
                let mut pin = CPartIn::default();
                {
                    sift_part_add_section(
                        &mut secs,
                        &mut nsec,
                        CSecInput::from_bytes(SEC_SCHEMA, opt_slice(schema.data.cast(), (schema.len) as usize)),
                    );
                    if let Some(input) = batch.filter(|r| r.defaults_len > 0) {
                        sift_part_add_section(
                            &mut secs,
                            &mut nsec,
                            CSecInput::optional(SEC_SCHEMA_DEFAULTS, input.defaults.cast(), input.defaults_len),
                        );
                    }
                    let dir_len = (w.ng as u64) * core::mem::size_of::<CGranuleDesc>() as u64;
                    sift_part_add_section(
                        &mut secs,
                        &mut nsec,
                        CSecInput::from_bytes(SEC_GRANULE_DIR, opt_slice(w.dir.cast(), (dir_len) as usize)),
                    );
                    sift_part_add_section(
                        &mut secs,
                        &mut nsec,
                        CSecInput {
                            flags: SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_NO_CRC,
                            ..CSecInput::from_bytes(SEC_GRANULES, opt_slice(w.gdata.data.cast(), w.gdata.len as usize))
                        },
                    );
                    if w.dictsec.len > 0 {
                        sift_part_add_section(
                            &mut secs,
                            &mut nsec,
                            CSecInput::from_bytes(
                                SEC_DICTS,
                                opt_slice(w.dictsec.data.cast(), (w.dictsec.len) as usize),
                            ),
                        );
                    }
                }
                if w.vers.len > 0 {
                    let mut allow_compact = false;
                    sift_pg_base::host_result!(sift_r3_gpw_allow_compact_vers_try(w.rel.as_ref(), &mut allow_compact))?;
                    sift_pg_base::host_result!(sift_r3_gpw_vers_maybe_compact_try(
                        allow_compact,
                        &mut w.vers,
                        &mut pin.fmt21_flags
                    ))?;
                    sift_part_add_section(
                        &mut secs,
                        &mut nsec,
                        CSecInput::from_bytes(SEC_VERS, opt_slice(w.vers.data.cast(), w.vers.len as usize)),
                    );
                }
                {
                    let tix_len = (w.ng as u64) * core::mem::size_of::<CTidIndexEntry>() as u64;
                    sift_part_add_section(
                        &mut secs,
                        &mut nsec,
                        CSecInput::optional(SEC_TID_INDEX, w.tix.cast(), tix_len),
                    );
                    sift_part_add_section(
                        &mut secs,
                        &mut nsec,
                        CSecInput::optional(SEC_TID_OFFSETS, w.tid_end.cast(), (w.ng as u64) * 4),
                    );
                }
                let gens: Vec<u64>;
                if let Some(input) = batch.filter(|r| r.nsource_gens > 0) {
                    let sources = opt_slice(input.sources, input.nsource_gens as usize);
                    let starts = opt_slice(w.gstart, w.ng as usize + 1);
                    let tag = if source_granules_match(input.source_order, sources, starts) {
                        SEC_GRANULE_SOURCE_GENS
                    } else {
                        SEC_COMPACT_SOURCE_GENS
                    };
                    gens = sources.iter().map(|src| src.part_gen).collect();
                    sift_part_add_section(
                        &mut secs,
                        &mut nsec,
                        CSecInput::optional(tag, gens.as_ptr().cast(), (gens.len() as u64) * 8),
                    );
                }
                if let Some(input) = batch {
                    for (tag, data, len) in [
                        (SEC_COMPACT_LINEAGE, input.compact_lineage, input.compact_lineage_len),
                        (SEC_TRANSFORM_EVENT, input.transform_event, input.transform_event_len),
                        (SEC_GRANULE_STATE, input.granule_state, input.granule_state_len),
                    ] {
                        if !data.is_null() && len > 0 {
                            sift_part_add_section(&mut secs, &mut nsec, CSecInput::optional(tag, data.cast(), len));
                        }
                    }
                }
                if !w.pa.is_null() {
                    let (pa_len, pa_sec) =
                        sift_pg_base::guard::host_out((0u64, ptr::null_mut()), |(pa_len, pa_sec), eb| {
                            sift_r3_gpw_preagg_finish_try(w.pa.cast(), pa_len, pa_sec, eb)
                        })?;
                    sift_part_add_section(&mut secs, &mut nsec, CSecInput::optional(SEC_PREAGG, pa_sec.cast(), pa_len));
                }
                if !w.dl.is_null() {
                    let (dl_len, dl_sec) =
                        sift_pg_base::guard::host_out((0u64, ptr::null_mut()), |(dl_len, dl_sec), eb| {
                            sift_r3_gpw_derived_finish_try(w.dl.cast(), w.ng, dl_len, dl_sec, eb)
                        })?;
                    add_nonnull_sec(&mut secs, &mut nsec, CSecInput::optional(SEC_DERIVED_LIST, dl_sec.cast(), dl_len));
                }
                sift_part_add_section(
                    &mut secs,
                    &mut nsec,
                    CSecInput::optional(
                        SEC_ZONES,
                        zones.cast(),
                        (w.nc as u64) * (w.ng as u64) * core::mem::size_of::<CZone>() as u64,
                    ),
                );

                if !w.sum.agg_totals.is_null() {
                    let (alen, asec) = sift_pg_base::guard::host_out((0u64, ptr::null_mut()), |(alen, asec), eb| {
                        sift_r3_gpw_agg_totals_finish_try(w.sum.agg_totals.cast(), w.ng as u32, alen, asec, eb)
                    })?;
                    add_nonnull_sec(&mut secs, &mut nsec, CSecInput::optional(SEC_AGG_TOTALS, asec.cast(), alen));
                }
                if w.range_zones.len > 0 {
                    sift_part_add_section(
                        &mut secs,
                        &mut nsec,
                        CSecInput::optional(SEC_RANGE_ZONES, w.range_zones.data.cast(), w.range_zones.len),
                    );
                }
                if w.time_col > 0 {
                    part_add_tstride_section_impl(
                        &mut secs,
                        &mut nsec,
                        sift_pg_base::guard::opt_slice_mut(w.tstride_off, w.ng as usize + 1),
                        &w.tstride,
                    )?;
                }
                if w.excs.len > 0 {
                    sift_part_add_section(
                        &mut secs,
                        &mut nsec,
                        CSecInput::optional(SEC_VARIANT_EXC, w.excs.data.cast(), w.excs.len),
                    );
                }

                let data_bytes = w.gdata.len + w.dictsec.len;
                let comp_b =
                    if let Some(input) = batch { sift_part_compressible_bytes(input, data_bytes) } else { w.gdata.len };
                let mut aux = sift_aux_begin(
                    data_bytes,
                    comp_b,
                    inline_sec_bytes(&secs, nsec as usize),
                    w.nrows as u32,
                    w.ng as u32,
                    w.level as u32,
                );
                let mut marks = ptr::null_mut();
                let mut marks_len = 0u64;
                let result = sift_pg_base::guard::call_host(|eb| {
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
                    && !sift_aux_marks(
                        &mut aux,
                        sift_key_marks_aux_bytes(sift_pg_base::guard::opt_slice(marks.cast(), marks_len as usize)),
                    )
                {
                    marks = ptr::null_mut();
                }
                let stats = {
                    let builder = core::mem::replace(&mut w.sum.col_stats, ptr::null_mut());
                    let dicts = opt_slice(w.dicts.cast(), w.nc.max(0) as usize);
                    sift_r3_gpw_col_stats_finish_try(sift_pg_base::pg::PgBox::from_raw(builder.cast()), dicts, w.ng)?
                };
                let stats_len = stats.as_ref().map_or(0, |data| data.len() as u64);
                let stats_in = sift_aux_col_stats(&mut aux, stats_len);
                let mut has_tid_hash = false;
                let mut has_row_pack = false;
                let mut skipsec = CPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
                if let Some(input) = batch {
                    let starts = opt_slice(w.gstart, w.ng as usize + 1);
                    let mut explicit_skip = false;
                    let sdecl = input.skip_decl;
                    if !sdecl.is_null() {
                        for c in 0..w.nc as usize {
                            if *sdecl.add(c) != 0 {
                                explicit_skip = true;
                                break;
                            }
                        }
                    }
                    if w.tier >= SIFT_TIER_WARM_L1 || (w.level > 0 && explicit_skip) {
                        let ok = crate::f2::storage::part::skip_build::sift_rs_skip_build(
                            &*rows.cast(),
                            starts,
                            opt_slice(w.dicts.cast(), w.nc as usize),
                            opt_slice(w.promos, w.nc as usize),
                            Some(&aux),
                            &mut skipsec,
                        )?;
                        if ok {
                            sift_aux_charge(Some(&mut aux), skipsec.len);
                            add_nonnull_sec(
                                &mut secs,
                                &mut nsec,
                                CSecInput::optional(SEC_SKIP_INDEX, skipsec.data.cast(), skipsec.len),
                            );
                        }
                    }
                    if w.level > 0 {
                        let mut dir = sift_pg_col::common::init_strinfo()?;
                        {
                            let built = crate::storage::part::point_dir::sift_rs_point_dir_build(
                                &*rows.cast(),
                                starts,
                                w.gdata.len,
                                &mut dir,
                            )?;
                            if built {
                                sift_part_add_section(
                                    &mut secs,
                                    &mut nsec,
                                    CSecInput::from_bytes(SEC_POINT, opt_slice(dir.data.cast(), (dir.len) as usize)),
                                );
                            }
                        }
                    }
                    let idx_tbl = sift_r3_gpw_indexed_table(w.rel, input.ncol_ids);
                    let mut pack = None;
                    if idx_tbl && w.level > 0 && input.nrows >= SIFT_TID_HASH_MIN_ROWS as i32 {
                        let mut data = sift_pg_col::common::init_strinfo()?;
                        has_row_pack = sift_pg_table::row::pack::sift_rs_row_pack_build(
                            rows.cast::<sift_pg_table::row::pack::SiftRowsHeadC>().as_ref(),
                            w.gdata.len,
                            &mut *(&raw mut data).cast(),
                        )?;
                        if has_row_pack {
                            pack = Some(data);
                        }
                    }
                    let mut tidhash = ptr::null_mut();
                    let mut th_len = 0u64;
                    if idx_tbl {
                        sift_pg_base::host_result!(sift_r3_gpw_tid_hash_build_try(
                            rows.cast(),
                            w.level,
                            w.gstart,
                            w.ng,
                            has_row_pack,
                            &mut th_len,
                            &mut tidhash
                        ))?;
                    }
                    has_tid_hash = !tidhash.is_null();
                    has_row_pack = has_row_pack && has_tid_hash;
                    if has_tid_hash {
                        sift_part_add_section(
                            &mut secs,
                            &mut nsec,
                            CSecInput::optional(SEC_TID_HASH, tidhash.cast(), th_len),
                        );
                    }
                    if let Some(data) = pack.filter(|_| has_tid_hash) {
                        sift_part_add_section(
                            &mut secs,
                            &mut nsec,
                            CSecInput::from_bytes(SEC_ROW_PACK, opt_slice(data.data.cast(), data.len as usize)),
                        );
                    }
                    if !input.kll.is_null() && sift_r3_gpw_aux_kll_explicit_k((&raw const aux).cast(), u16::MAX) > 0 {
                        let seed = if !input.admission.is_null() { *input.tid } else { w.part_gen };
                        sift_pg_base::host_result!(sift_r3_gpw_kll_build_sec_try(
                            w.cx.cast(),
                            rows.cast(),
                            seed,
                            (&raw mut aux).cast(),
                            secs.as_mut_ptr(),
                            &mut nsec
                        ))?;
                    }
                }
                if !marks.is_null() {
                    sift_part_add_section(
                        &mut secs,
                        &mut nsec,
                        CSecInput::optional(SEC_KEY_MARKS, marks.cast(), marks_len),
                    );
                }
                {
                    let daymask = core::mem::replace(&mut w.daymask, ptr::null_mut());
                    if let Some(builder) = sift_pg_base::pg::PgBox::from_raw(daymask.cast())
                        && let Some(bytes) = crate::storage::meta::daymask::sift_daymask_finish(builder)
                    {
                        secs[nsec as usize] = CSecInput::from_bytes(
                            sift_f2_wire::tags::SiftSectionTag::SecTimeDaymask as u16,
                            bytes.leak(),
                        );
                        nsec += 1;
                    }
                }
                if let Some(section) = stats.filter(|_| stats_in) {
                    sift_part_add_section(&mut secs, &mut nsec, CSecInput::from_bytes(SEC_COL_STATS, section.leak()));
                }
                let ms = core::mem::replace(&mut w.sum.mstats, ptr::null_mut());
                if let Some(builder) = sift_pg_base::guard::take_raw_box(ms.cast()) {
                    let section = {
                        let dicts = opt_slice(w.dicts.cast(), w.nc as usize);
                        sift_r3_gpw_mstats_finish_try(builder, dicts, w.ng as u32, w.nrows as u64)?
                    };
                    if let Some(section) = section.filter(|s| !s.is_empty()) {
                        let data = section.leak();
                        sift_part_add_section(&mut secs, &mut nsec, CSecInput::from_bytes(SEC_MERGEABLE_STATS, data));
                    }
                }
                if let (Some(input), Some(rel)) = (batch.filter(|_| memory.is_null()), w.rel.as_ref()) {
                    use crate::storage::build::granule_hooks::UniqFilterBuild;
                    if let Some(mut filter) = UniqFilterBuild::begin(Some(rel), input.nrows as u64, &*w.cx.cast())? {
                        filter.add_cols(opt_slice(input.cols.cast(), input.ncols as usize), input.nrows as u32)?;
                        if let Some(section) = filter.finish() {
                            let bytes = section.leak();
                            sift_part_add_section(&mut secs, &mut nsec, CSecInput::from_bytes(0x0217, bytes));
                        }
                    }
                }
                let mut tmin = [0i64; SIFT_MANIFEST_TIME_COLS];
                let mut tmax = [0i64; SIFT_MANIFEST_TIME_COLS];
                let tb_flags = sift_r3_gpw_part_zones_time_bounds(
                    zones,
                    w.ng,
                    w.ng,
                    1,
                    w.time_cols.as_ptr(),
                    tmin.as_mut_ptr(),
                    tmax.as_mut_ptr(),
                );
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
                pin.granule_rows = sift_r3_gpw_f2_granule_rows() as u32;
                pin.min_xid = w.sum.pmin;
                pin.max_xid = w.sum.pmax;
                pin.sections = secs.as_ptr();
                pin.nsections = nsec;
                pin.inline_extent_cap = -1;
                pin.bulk_tail = w.bulk_tail;
                pin.admission = if w.has_admission { &w.admission } else { ptr::null() };
                if !memory.is_null() {
                    let _old_mcxt = PgMcxtGuard::switch(old);
                    let (written, part) =
                        crate::f2::storage::part::base::format_exports::sift_r3_part_in_memory(w.rel.as_ref(), &pin)?;
                    desc = written;
                    *memory = part.into_raw().cast();
                } else {
                    desc = crate::f2::storage::part::base::format_exports::sift_r3_part_write(&*w.rel, &pin)?;
                }
                {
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
                    for (c, &d) in sift_pg_base::guard::opt_slice(w.dicts, w.nc.max(0) as usize).iter().enumerate() {
                        let keep = batch.is_some_and(|r| !(*r.cols.add(c)).pdict.is_null());
                        if !keep && let Some(dict) = d.cast::<CR3DictEnc>().as_mut() {
                            scope_free(core::mem::replace(&mut dict.row_codes, ptr::null_mut()).cast());
                        }
                    }
                }
                if !w.codecs.is_null() {
                    crate::storage::common::pg_mcxt_delete((*w.codecs).cx.cast());
                }
                Ok(())
            })()
        };
        res?;
        Ok(desc)
    }
}
