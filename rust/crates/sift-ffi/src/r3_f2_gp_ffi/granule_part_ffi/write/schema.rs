//! Split submodule of `write`.

use super::*;

#[allow(clippy::too_many_arguments)]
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
    let mut eb = SiftErrBuf::zeroed();
    let append = |buf: *const u8, len: c_int, eb: &mut SiftErrBuf| -> Result<(), SiftError> {
        // SAFETY: `sift_host_stringinfo_append` wraps `appendBinaryStringInfo` in `SIFT_HOST_TRY`.
        let rc = unsafe {
            crate::c_host::sift_host_stringinfo_append(out.cast(), buf, len as usize, eb)
        };
        if rc != SiftStatus::Ok {
            Err(err_from_buf(rc, eb))
        } else {
            Ok(())
        }
    };
    let pad8 = |eb: &mut SiftErrBuf| -> Result<(), SiftError> {
        // SAFETY: `out` is a valid PostgreSQL `StringInfo`.
        let rem = (unsafe { crate::c_host::sift_host_stringinfo_len(out.cast()) } as usize) & 7;
        if rem == 0 {
            return Ok(());
        }
        const ZEROS: [u8; 8] = [0; 8];
        // SAFETY: `sift_host_stringinfo_append` wraps `appendBinaryStringInfo` in `SIFT_HOST_TRY`.
        let rc = unsafe {
            crate::c_host::sift_host_stringinfo_append(out.cast(), ZEROS.as_ptr(), 8 - rem, eb)
        };
        if rc != SiftStatus::Ok {
            Err(err_from_buf(rc, eb))
        } else {
            Ok(())
        }
    };
    append(hdr.as_ptr().cast(), 4, &mut eb)?;
    for c in 0..nc as usize {
        let k = if !kinds.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *kinds.add(c) as u8 }
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { (*cols.add(c)).kind as u8 }
        };
        append(&k, 1, &mut eb)?;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if (unsafe { (*out).len } % 2) != 0 {
        let z = 0u8;
        append(&z, 1, &mut eb)?;
    }
    if nsort > 0 {
        append(sort_cols.cast(), nsort * 2, &mut eb)?;
    }
    for k in 0..nsort as usize {
        let f = if !sort_flags.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *sort_flags.add(k) }
        } else {
            0
        };
        append(&f, 1, &mut eb)?;
    }
    if npromo > 0 {
        let cnt = npromo as u16;
        pad8(&mut eb)?;
        append((&raw const cnt).cast(), 2, &mut eb)?;
        pad8(&mut eb)?;
        for c in 0..nc as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let p = unsafe { &*promos.add(c) };
            if p.kind != SIFT_PROMO_NONE {
                append(
                    (p as *const CColPromo).cast(),
                    core::mem::size_of::<CColPromo>() as c_int,
                    &mut eb,
                )?;
            }
        }
    }
    if ncol_ids > 0 {
        pad8(&mut eb)?;
        append(
            col_ids.cast(),
            ncol_ids * core::mem::size_of::<CPartColIdentity>() as c_int,
            &mut eb,
        )?;
    }
    if has_defaults {
        let stamp = defaults_stamp as u64;
        pad8(&mut eb)?;
        append((&raw const stamp).cast(), 8, &mut eb)?;
    }
    Ok(())
}

pub(crate) fn part_add_tstride_section_impl(
    secs: *mut CSecInput,
    nsec: *mut c_int,
    ng: u32,
    tstride_off: *mut u32,
    tstride: *const CPartBuf,
) -> Result<(), SiftError> {
    let mut ts = CPartBuf {
        data: ptr::null_mut(),
        len: 0,
        cap: 0,
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let total = (unsafe { (*tstride).len } / core::mem::size_of::<CTimeStride>() as u64) as u32;
    let th = CTStrideHeader {
        ngranules: ng,
        total_strides: total,
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *tstride_off.add(ng as usize) = total };
    let mut eb = SiftErrBuf::zeroed();
    for (p, l) in [
        (
            (&raw const th).cast::<c_void>(),
            core::mem::size_of::<CTStrideHeader>() as u64,
        ),
        (tstride_off.cast::<c_void>(), (ng as u64 + 1) * 4),
    ] {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_gpw_buf_append_try(&mut ts, p, l, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_gpw_buf_pad8_try(&mut ts, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rc = unsafe {
        sift_r3_gpw_buf_append_try(&mut ts, (*tstride).data.cast(), (*tstride).len, &mut eb)
    };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_part_add_section(
            secs,
            nsec,
            SEC_GRANULE_TSTRIDE,
            0,
            ts.data.cast(),
            ts.len,
            false,
        );
    }
    Ok(())
}

pub(super) fn part_promos(
    rows: *const c_void,
    dicts: *mut *mut c_void,
    npromo: &mut c_int,
) -> Result<*mut CColPromo, SiftError> {
    let nc = rows_ncols(rows);
    let pm = scope_alloc(
        (nc.max(1) as usize) * core::mem::size_of::<CColPromo>(),
        true,
    )?
    .cast::<CColPromo>();
    let cols = rows_cols(rows);
    let decl = rows_preagg_decl(rows);
    let nrows = rows_nrows(rows);
    let mut eb = SiftErrBuf::zeroed();
    for c in 0..nc as usize {
        let dict = if !dicts.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *dicts.add(c) }
        } else {
            ptr::null_mut()
        };
        if !dict.is_null() {
            let skip_dist = dict_enc_n(dict) <= SIFT_PAG_DIST_BM_BITS
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                && unsafe { sift_preagg_decl_distinct(decl.cast(), c as c_int) };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let skip_dim = unsafe { sift_preagg_decl_dim(decl.cast(), c as c_int) };
            if skip_dist || skip_dim {
                continue;
            }
        }
        let mut matched = false;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_gpw_promo_infer_try(cols.add(c), nrows, dict, pm.add(c), &mut matched, &mut eb)
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if matched {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { (*pm.add(c)).col = c as u16 };
            if !dicts.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *dicts.add(c) = ptr::null_mut() };
            }
            *npromo += 1;
        }
    }
    if *npromo == 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(pm.cast()) };
        return Ok(ptr::null_mut());
    }
    Ok(pm)
}

pub(super) fn write_rows_impl(
    rel: *mut c_void,
    part_id: u32,
    part_gen: u64,
    level: u16,
    tier: c_int,
    rows: *const c_void,
    memory: *mut *mut c_void,
) -> Result<CPartDesc, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_gpw_phase_visit(0) };
    let n = rows_nrows(rows);
    if n < 1 {
        return Err(invalid_err("sift: a part holds at least one row"));
    }
    let w = part_rows_writer_open_impl(rel, part_id, part_gen, level, tier)?;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let old = unsafe { sift_r3_mcxt_switch((*w).cx) };
    let res = (|| -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            (*w).single_rows = rows;
            (*w).single_memory = memory;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_gpw_buf_reserve_try(&mut (*w).gstart_buf, ((n as u64) + 1) * 4, &mut eb)
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { (*w).gstart = (*w).gstart_buf.data.cast() };
        let mut from = 0;
        let mut ng = 0;
        while from < n {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *(*w).gstart.add(ng as usize) = from };
            from += rows_granule_len_impl(rows, from)?;
            ng += 1;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *(*w).gstart.add(ng as usize) = n };
        let summarize = level > 0 && !(rows_defer_preagg(rows) && ng < 16);
        if tier >= SIFT_TIER_WARM_L1 {
            let dicts = part_dict_encs(rows)?;
            let mut npromo = 0;
            let promos = part_promos(rows, dicts, &mut npromo)?;
            let mut codecs = ptr::null_mut();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_gpw_codecs_train_try(
                    rows,
                    tier,
                    dicts.cast(),
                    promos,
                    rows_adopt_dicts(rows),
                    &mut codecs,
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                (*w).dicts = dicts;
                (*w).promos = promos;
                (*w).npromo = npromo;
                (*w).codecs = codecs;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if !dicts.is_null() || unsafe { (*codecs).nentries } > 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                put_dicts(rows, tier, dicts, codecs, unsafe { &mut (*w).dictsec })?;
            }
        }
        if summarize && memory.is_null() {
            let mut dl = ptr::null_mut();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_gpw_derived_begin_try(rel, rows_ncols(rows), rows, &mut dl, &mut eb)
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { (*w).dl = dl };
        }
        if summarize && rows_preagg(rows) {
            let mut pa = ptr::null_mut();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_gpw_preagg_begin_for_rows_try(
                    rel,
                    rows,
                    (*w).dicts.cast(),
                    (*w).gstart,
                    ng,
                    &mut pa,
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { (*w).pa = pa };
        }
        Ok(())
    })();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_mcxt_switch(old) };
    res?;
    part_rows_writer_append_impl(w, rows)?;
    part_rows_writer_finish_impl(w)
}

// ---- Direct non-throwing C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_compressible_bytes(rows: *const c_void, data_bytes: u64) -> u64 {
    let nc = rows_ncols(rows) as usize;
    let nr = rows_nrows(rows) as u64;
    let cols = rows_cols(rows);
    let mut raw = 0u64;
    for c in 0..nc {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { (*cols.add(c)).hint } == SIFT_CHINT_UUID {
            raw += 16 * nr;
        }
    }
    data_bytes.saturating_sub(raw)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_xid_bounds(
    xmin: *const u32,
    cnt: c_int,
    gi: *mut CGranuleIn,
) {
    let mut lo = 0u32;
    let mut hi = 0u32;
    let mut frozen = true;
    for r in 0..cnt as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let x = unsafe { *xmin.add(r) };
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
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        (*gi).all_frozen = frozen;
        (*gi).min_xid = sift_r3_gpw_xid_to_fxid(if frozen { FROZEN_XID } else { lo });
        (*gi).max_xid = sift_r3_gpw_xid_to_fxid(if frozen { FROZEN_XID } else { hi });
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_exc_classify_col(
    c: *const CColIn,
    nv: c_int,
    n_entries: *mut u32,
) -> u16 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let col = unsafe { &*c };
    let mut cf = 0u16;
    let mut n = 0u32;
    for r in 0..nv as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let t = unsafe { *col.tag.add(r) };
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
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let xl = unsafe { *xplen.add(r) };
                if xl > 0 && xl <= SIFT_MAX_TERM_BYTES {
                    cf |= SIFT_EXC_CLS_SHORT_STR;
                }
            }
        } else {
            cf |= 1u16 << SIFT_COLTAG_UNKNOWN;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *n_entries = n };
    if n > 0 { cf | SIFT_EXC_CLS_VALID } else { 0 }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_add_section(
    secs: *mut CSecInput,
    n: *mut c_int,
    tag: u16,
    flags: u16,
    data: *const c_void,
    len: u64,
    inl: bool,
) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let idx = unsafe { *n };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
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

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_row_elems_fit(n: u64, err: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(err, { row_elems_fit_impl(n) })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rows_granule_len(
    rows: *const c_void,
    from: c_int,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let n = rows_granule_len_impl(rows, from)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = n };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_put_str_dict(
    sec: *mut CPartBuf,
    c: c_int,
    d: *const c_void,
    pol: *const CCcPolicy,
    out: *mut CDictsEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let e = part_put_str_dict_impl(sec, c, d, pol)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = e };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_granule_summarize(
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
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
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_encode_schema(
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        part_encode_schema_impl(
            out,
            nc,
            cols,
            kinds,
            sort_cols,
            sort_flags,
            nsort,
            promos,
            npromo,
            col_ids,
            ncol_ids,
            has_defaults,
            defaults_stamp,
        )
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_add_tstride_section(
    secs: *mut CSecInput,
    nsec: *mut c_int,
    ng: u32,
    tstride_off: *mut u32,
    tstride: *const CPartBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        part_add_tstride_section_impl(secs, nsec, ng, tstride_off, tstride)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_part_write_rows(
    rel: *mut c_void,
    part_id: u32,
    part_gen: u64,
    level: u16,
    tier: c_int,
    rows: *const c_void,
    memory: *mut *mut c_void,
    out: *mut CPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let d = write_rows_impl(rel, part_id, part_gen, level, tier, rows, memory)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = d };
        Ok(())
    })
}
