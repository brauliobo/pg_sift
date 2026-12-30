use super::*;

pub(crate) fn part_encode_schema_impl(
    out: *mut CStringInfoData,
    nc: c_int,
    cols: *const CColIn,
    kinds: *const c_int,
    sort_cols: *const u16,
    sort_flags: *const u8,
    nsort: c_int,
    promos: *const CColPromo,
    npromo: c_int,
    col_ids: *const CPartColIdentity,
    ncol_ids: c_int,
    has_defaults: bool,
    defaults_stamp: u32,
) -> Result<(), SiftError> {
    unsafe {
        if ncol_ids != 0 && ncol_ids != nc {
            return Err(invalid_err(format!(
                "sift: a part names {ncol_ids} column identities for {nc} columns"
            )));
        }
        if has_defaults && ncol_ids == 0 {
            return Err(invalid_err(
                "sift: a part has defaults but no column identities",
            ));
        }
        let hdr = [
            nc as u16,
            (nsort as u16)
                | if npromo > 0 { SIFT_SCHEMA_EXT_PROMO } else { 0 }
                | if ncol_ids > 0 {
                    SIFT_SCHEMA_EXT_ATTNUM
                } else {
                    0
                }
                | if has_defaults {
                    SIFT_SCHEMA_EXT_DEFAULTS
                } else {
                    0
                },
        ];
        let append = |buf: *const u8, len: c_int| {
            sift_pg_base::host_result!(crate::c::sift_host_stringinfo_append(
                out.cast(),
                buf,
                len as usize
            ))
        };
        let pad8 = || {
            let rem = crate::c::sift_host_stringinfo_len(out.cast()) & 7;
            if rem == 0 {
                return Ok(());
            }
            append(crate::f2::consts::ZEROS.as_ptr(), 8 - rem as i32)
        };
        append(hdr.as_ptr().cast(), 4)?;
        let kinds = opt_slice(kinds, nc as usize);
        let cols = if kinds.is_empty() {
            opt_slice(cols, nc as usize)
        } else {
            &[]
        };
        for c in 0..nc as usize {
            let k = if kinds.is_empty() {
                cols[c].kind as u8
            } else {
                kinds[c] as u8
            };
            append(&k, 1)?;
        }
        if crate::c::sift_host_stringinfo_len(out.cast()) % 2 != 0 {
            let z = 0u8;
            append(&z, 1)?;
        }
        if nsort > 0 {
            append(sort_cols.cast(), nsort * 2)?;
        }
        let flags = opt_slice(sort_flags, nsort as usize);
        for k in 0..nsort as usize {
            let f = if flags.is_empty() { 0 } else { flags[k] };
            append(&f, 1)?;
        }
        if npromo > 0 {
            let cnt = npromo as u16;
            pad8()?;
            append((&raw const cnt).cast(), 2)?;
            pad8()?;
            for p in opt_slice(promos, nc.max(0) as usize) {
                if p.kind != SIFT_PROMO_NONE {
                    append(
                        (p as *const CColPromo).cast(),
                        core::mem::size_of::<CColPromo>() as i32,
                    )?;
                }
            }
        }
        if ncol_ids > 0 {
            pad8()?;
            append(
                col_ids.cast(),
                ncol_ids * core::mem::size_of::<CPartColIdentity>() as i32,
            )?;
        }
        if has_defaults {
            let stamp = defaults_stamp as u64;
            pad8()?;
            append((&raw const stamp).cast(), 8)?;
        }
        Ok(())
    }
}
pub fn part_add_tstride_section_impl(
    secs: *mut CSecInput,
    nsec: *mut c_int,
    ng: u32,
    tstride_off: *mut u32,
    tstride: *const CPartBuf,
) -> Result<(), SiftError> {
    unsafe {
        let mut ts = CPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        let tstride = &*tstride;
        let total = (tstride.len / core::mem::size_of::<CTimeStride>() as u64) as u32;
        let th = CTStrideHeader {
            ngranules: ng,
            total_strides: total,
        };
        opt_slice_mut(tstride_off, ng as usize + 1)[ng as usize] = total;
        for (p, l) in [
            (
                (&raw const th).cast::<u8>(),
                core::mem::size_of::<CTStrideHeader>() as u64,
            ),
            (tstride_off.cast(), (ng as u64 + 1) * 4),
        ] {
            sift_pg_base::host_result!(sift_r3_gpw_buf_append_try(&mut ts, p.cast(), l))?;
        }
        sift_pg_base::host_result!(sift_r3_gpw_buf_pad8_try(&mut ts))?;
        sift_pg_base::host_result!(sift_r3_gpw_buf_append_try(
            &mut ts,
            tstride.data.cast(),
            tstride.len
        ))?;
        sift_part_add_section(
            secs,
            nsec,
            SEC_GRANULE_TSTRIDE,
            0,
            ts.data.cast(),
            ts.len,
            false,
        );
        Ok(())
    }
}
pub(super) fn part_promos(
    rows: &CRows,
    dicts: *mut *mut CR3DictEnc,
) -> Result<(*mut CColPromo, c_int), SiftError> {
    unsafe {
        let nc = rows.ncols;
        let pm = scope_alloc(
            (nc.max(1) as usize) * core::mem::size_of::<CColPromo>(),
            true,
        )?
        .cast::<CColPromo>();
        let cols = opt_slice(rows.cols, nc as usize);
        let dicts = opt_slice_mut(dicts, nc as usize);
        let promos = opt_slice_mut(pm, nc as usize);
        let mut npromo = 0;
        let decl = rows.preagg_decl;
        let nrows = rows.nrows;
        for c in 0..nc as usize {
            let dict = if !dicts.is_empty() {
                dicts[c]
            } else {
                ptr::null_mut()
            };
            if !dict.is_null() {
                let skip_dist = dict_enc_n(dict.cast()) <= SIFT_PAG_DIST_BM_BITS as u32
                    && sift_preagg_decl_distinct(decl.cast(), c as i32);
                let skip_dim = sift_preagg_decl_dim(decl.cast(), c as i32);
                let skip_index = crate::f2::storage::part::skip_build::needs_dict_bitset(
                    rows.skip_decl,
                    c,
                    dict_enc_n(dict.cast()),
                );
                if skip_dist || skip_dim || skip_index {
                    continue;
                }
            }
            let mut matched = false;
            sift_pg_base::host_result!(sift_r3_gpw_promo_infer_try(
                &cols[c],
                nrows,
                dict.cast(),
                &mut promos[c],
                &mut matched
            ))?;
            if matched {
                promos[c].col = c as u16;
                if !dicts.is_empty() {
                    dicts[c] = ptr::null_mut();
                }
                npromo += 1;
            }
        }
        if npromo == 0 {
            scope_free(pm);
            return Ok((ptr::null_mut(), 0));
        }
        Ok((pm, npromo))
    }
}
pub(super) fn write_rows_impl(
    rel: *mut sift_abi::HostRel,
    part_id: u32,
    part_gen: u64,
    level: u16,
    tier: c_int,
    input: &CRows,
    memory: *mut *mut sift_pg_col::host::types::CSiftPart,
) -> Result<CPartDesc, SiftError> {
    unsafe {
        sift_r3_gpw_phase_visit(0);
        let rows = ptr::from_ref(input).cast::<c_void>();
        let n = input.nrows;
        if n < 1 {
            return Err(invalid_err("sift: a part holds at least one row"));
        }
        let w = part_rows_writer_open_impl(rel, part_id, part_gen, level, tier)?;
        let writer = &mut *w;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(writer.cx.cast());
        let res = (|| -> Result<(), SiftError> {
            writer.single_rows = rows;
            writer.single_memory = memory.cast();
            let mut gcap: usize = 16;
            sift_pg_base::host_result!(sift_r3_gpw_buf_reserve_try(
                &mut writer.gstart_buf,
                (gcap as u64) * 4
            ))?;
            writer.gstart = writer.gstart_buf.data.cast();
            let (mut from, mut ng) = (0, 0);
            while n > from {
                if (ng as usize) + 2 > gcap {
                    gcap *= 2;
                    sift_pg_base::host_result!(sift_r3_gpw_buf_reserve_try(
                        &mut writer.gstart_buf,
                        (gcap as u64) * 4
                    ))?;
                    writer.gstart = writer.gstart_buf.data.cast();
                }
                *writer.gstart.add(ng as usize) = from;
                from += rows_granule_len_impl(input, from)?;
                ng += 1;
            }
            *writer.gstart.add(ng as usize) = n;
            let summarize = level > 0 && !(input.defer_preagg && ng < 16);
            if tier >= SIFT_TIER_WARM_L1 {
                let dicts = part_dict_encs(input)?;
                let (promos, npromo) = part_promos(input, dicts)?;
                let mut codecs = ptr::null_mut();
                crate::f2::storage::codec::p1::part_codecs::sift_r3_part_codecs_train(
                    rows.cast(),
                    tier,
                    dicts.cast(),
                    promos,
                    input.adopt_dicts.cast::<CPartDicts>(),
                    &mut codecs,
                )?;
                writer.dicts = dicts.cast();
                writer.promos = promos;
                writer.npromo = npromo;
                writer.codecs = codecs;
                if !dicts.is_null() || (&*codecs).nentries > 0 {
                    put_dicts(input, tier, dicts, &*codecs, &mut writer.dictsec)?;
                }
            }
            if summarize && memory.is_null() {
                let mut dl = ptr::null_mut();
                sift_pg_base::host_result!(sift_r3_gpw_derived_begin_try(
                    rel,
                    input.ncols,
                    rows,
                    &mut dl
                ))?;
                writer.dl = dl;
            }
            if summarize && input.preagg {
                let mut pa = ptr::null_mut();
                sift_pg_base::host_result!(sift_r3_gpw_preagg_begin_for_rows_try(
                    rel,
                    rows,
                    writer.dicts.cast(),
                    writer.gstart,
                    ng,
                    &mut pa
                ))?;
                writer.pa = pa;
            }
            Ok(())
        })();
        drop(_mcxt);
        res?;
        part_rows_writer_append_impl(w, input)?;
        part_rows_writer_finish_impl(w)
    }
}
pub unsafe fn sift_part_compressible_bytes(rows: *const CRows, data_bytes: u64) -> u64 {
    let input = unsafe { &*rows.cast::<CRows>() };
    let nc = input.ncols as usize;
    let nr = input.nrows as u64;
    let mut raw = 0u64;
    for col in unsafe { opt_slice(input.cols, nc) } {
        if col.hint == SIFT_CHINT_UUID {
            raw += 16 * nr;
        }
    }
    data_bytes.saturating_sub(raw)
}
pub unsafe fn sift_granule_xid_bounds(xmin: &[u32], gi: &mut CGranuleIn) {
    unsafe {
        let (mut lo, mut hi, mut frozen) = (0u32, 0u32, true);
        for &x in xmin {
            if xid_is_normal(x) {
                frozen = false;
                lo = if lo != 0 && xid_precedes(lo, x) {
                    lo
                } else {
                    x
                };
                hi = if hi != 0 && xid_follows(hi, x) { hi } else { x };
            }
        }
        gi.all_frozen = frozen;
        gi.min_xid = sift_r3_gpw_xid_to_fxid(if frozen { FROZEN_XID } else { lo });
        gi.max_xid = sift_r3_gpw_xid_to_fxid(if frozen { FROZEN_XID } else { hi });
    }
}
pub unsafe fn sift_exc_classify_col(col: &CColIn, nv: c_int, n_entries: &mut u32) -> u16 {
    unsafe {
        let (mut cf, mut n) = (0u16, 0u32);
        for (r, &t) in (opt_slice(col.tag, nv.max(0) as usize)).iter().enumerate() {
            if t == 0 {
                continue;
            }
            n += 1;
            if t == SIFT_COLTAG_WIDE_BLOB {
                cf |= SIFT_EXC_CLS_WIDE_BLOB;
            } else if t == SIFT_COLTAG_UNSURE {
                cf |= 1u16 << SIFT_COLTAG_UNKNOWN;
            } else if t <= SIFT_COLTAG_ROOTKEY {
                cf |= 1u16 << t;
                let xplen = col_xplen(col);
                if t == SIFT_COLTAG_STRING && !xplen.is_null() {
                    let xl = *xplen.add(r);
                    if xl > 0 && xl <= MAX_INDEX_TERM_BYTES {
                        cf |= SIFT_EXC_CLS_SHORT_STR;
                    }
                }
            } else {
                cf |= 1u16 << SIFT_COLTAG_UNKNOWN;
            }
        }
        *n_entries = n;
        if n > 0 { cf | SIFT_EXC_CLS_VALID } else { 0 }
    }
}
pub unsafe fn sift_part_add_section(
    secs: *mut CSecInput,
    n: *mut c_int,
    tag: u16,
    flags: u16,
    data: *const u8,
    len: u64,
    inl: bool,
) {
    unsafe {
        let idx = *n;
        *n = idx + 1;
        *secs.add(idx as usize) = CSecInput {
            tag,
            flags,
            _pad0: 0,
            data,
            len,
            inline_in_header: inl,
            _pad1: [0; 7],
            fill: None,
            fill_arg: ptr::null_mut(),
        };
    }
}
pub(crate) fn sift_r3_row_elems_fit(n: u64) -> Result<(), sift_host::SiftError> {
    row_elems_fit_impl(n)
}
pub unsafe fn sift_r3_rows_granule_len(
    rows: *const c_void,
    from: c_int,
    out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = rows_granule_len_impl(&*rows.cast::<CRows>(), from)?;
        *out = n;
        Ok(())
    }
}

pub(crate) fn sift_r3_granule_summarize(
    g: u32,
    cnt: c_int,
    nc: c_int,
    gi: *const CGranuleIn,
    gcols: *const CColIn,
    rec: *const c_char,
    gd: *mut CGranuleDesc,
    tix: *mut CTidIndexEntry,
    tid_end: *mut u32,
    zones_out: *mut CZone,
    zone_stride: usize,
    range_types: *const u32,
    time_col: c_int,
    tstride_off: *mut u32,
    xmin: *const u32,
    cmin: *const u32,
    dicts: *const *const c_void,
    st: *mut CGranuleSummaryState,
) -> Result<(), sift_host::SiftError> {
    granule_summarize_impl(
        g,
        cnt,
        nc,
        gi,
        gcols,
        rec,
        gd,
        tix,
        tid_end,
        zones_out,
        zone_stride,
        range_types,
        time_col,
        tstride_off,
        xmin,
        cmin,
        dicts,
        st,
    )
}
pub use self::part_add_tstride_section_impl as sift_r3_part_add_tstride_section;
pub(crate) use self::part_encode_schema_impl as sift_r3_part_encode_schema;
#[derive(Debug)]
pub struct SiftR3PartWriteRowsArgs {
    pub rel: *mut sift_abi::HostRel,
    pub part_id: u32,
    pub part_gen: u64,
    pub level: u16,
    pub tier: c_int,
    pub rows: *const c_void,
    pub memory: *mut *mut c_void,
    pub out: *mut CPartDesc,
}
pub unsafe fn sift_r3_part_write_rows(
    SiftR3PartWriteRowsArgs {
        rel,
        part_id,
        part_gen,
        level,
        tier,
        rows,
        memory,
        out,
    }: SiftR3PartWriteRowsArgs,
) -> Result<(), sift_host::SiftError> {
    let d = write_rows_impl(
        rel,
        part_id,
        part_gen,
        level,
        tier,
        unsafe { &*rows.cast() },
        memory.cast(),
    )?;
    unsafe { *out = d };
    Ok(())
}
