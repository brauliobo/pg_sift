use super::init::stream_topk_flush_block;
use super::topk::{finish_topk_section, stream_record_root};
use super::*;

pub(super) unsafe fn begin_sec(
    s: &mut SiftEmitStreamState,
    tag: u16,
    err: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    let mut start = 0u64;
    // SAFETY: begins section.
    let res = unsafe {
        sift_rs_f2a_emit_begin_section(s.out, s.dir.as_mut_ptr(), &mut s.nsec, tag, &mut start, err)
    };
    if res.is_ok() { Ok(start) } else { Err(res) }
}

unsafe fn write_sec_footer(
    out: *mut SiftScopeWriteC,
    cnt: u32,
    flags: u32,
    pool: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let f: [u32; 2] = [cnt, flags];
    // SAFETY: writes footer count/flags.
    crate::try_status!(unsafe { crate::f2a_cube_ffi::write_pod_st(out.cast::<c_void>(), &f, err) });
    // SAFETY: writes pool byte length.
    unsafe { crate::f2a_cube_ffi::write_pod_st(out.cast::<c_void>(), &pool, err) }
}

unsafe fn stream_pool_and_pad(
    out: *mut SiftScopeWriteC,
    p: *mut SiftScopePoolC,
    flag: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: streams pool.
    crate::try_status!(unsafe { stream_and_close_pool(out, p, flag, err) });
    // SAFETY: pads output.
    unsafe { sift_f2a_scope_write_pad(out.cast::<c_void>(), err) }
}

unsafe fn finish_excl_section(s: &mut SiftEmitStreamState, err: *mut SiftErrBuf) -> SiftStatus {
    let out = s.out;
    // SAFETY: begins EXCL section.
    let start = match unsafe { begin_sec(s, SEC_SCOPE_EXCL, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: streams excl payload pool and pads.
    crate::try_status!(unsafe {
        stream_pool_and_pad(out, &mut s.excl_pool, &mut s.has_excl_pool, err)
    });
    let mut ft = SiftScopeExclFooterC {
        nkeys: s.nexcl_keys,
        nyears: s.nexcl_years,
        nmonths: s.nexcl_months,
        ndayblocks: s.nexcl_dbs,
        keys_off: 0,
        years_off: 0,
        months_off: 0,
        dayblocks_off: 0,
    };
    let pools: [(*mut SiftScopePoolC, *mut bool, &mut u64); 4] = [
        (
            &raw mut s.excl_key_pool,
            &raw mut s.has_excl_key_pool,
            &mut ft.keys_off,
        ),
        (
            &raw mut s.excl_year_pool,
            &raw mut s.has_excl_year_pool,
            &mut ft.years_off,
        ),
        (
            &raw mut s.excl_month_pool,
            &raw mut s.has_excl_month_pool,
            &mut ft.months_off,
        ),
        (
            &raw mut s.excl_db_pool,
            &raw mut s.has_excl_db_pool,
            &mut ft.dayblocks_off,
        ),
    ];
    for (pool, flag, off_slot) in pools {
        // SAFETY: reads `out->len`.
        *off_slot = unsafe { (*out).len } - start;
        // SAFETY: streams excl sub-pool and pads.
        crate::try_status!(unsafe { stream_pool_and_pad(out, pool, &mut *flag, err) });
    }
    // SAFETY: writes excl footer.
    crate::try_status!(unsafe {
        crate::f2a_cube_ffi::write_pod_st(out.cast::<c_void>(), &ft, err)
    });
    // SAFETY: ends EXCL section.
    unsafe { sift_emit_end_section(out, s.dir.as_mut_ptr(), &mut s.nsec, start) };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn finish_desc_section(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    tag: u16,
    pay: *mut SiftScopePoolC,
    has_pay: &mut bool,
    desc: *mut SiftScopePoolC,
    has_desc: &mut bool,
    cnt: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut start = 0u64;
    // SAFETY: begins section.
    crate::try_status!(unsafe {
        sift_rs_f2a_emit_begin_section(out, dir, nsec, tag, &mut start, err)
    });
    // SAFETY: streams payload pool and pads.
    crate::try_status!(unsafe { stream_pool_and_pad(out, pay, has_pay, err) });
    // SAFETY: reads `out->len`.
    let pool = unsafe { (*out).len } - start;
    // SAFETY: streams descriptor pool.
    crate::try_status!(unsafe { stream_and_close_pool(out, desc, has_desc, err) });
    // SAFETY: writes footer.
    crate::try_status!(unsafe { write_sec_footer(out, cnt, 0, pool, err) });
    // SAFETY: ends section.
    unsafe { sift_emit_end_section(out, dir, nsec, start) };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_emit_stream_finish`.
///
/// # Safety
/// `st` and `em` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_emit_stream_finish(
    st: *mut SiftEmitStreamState,
    em: *mut SiftEmitC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `st` and `em` are valid.
    let (s, emr) = unsafe { (&mut *st, &*em) };
    let out = s.out;
    let mut hdr = emr.hdr;
    if s.in_key {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope emit stream: unfinished key at stream finish",
        );
    }
    // SAFETY: computes ring count from header.
    let hdr_rings = unsafe { sift_hdr_rings(&hdr) };
    if s.wide != (hdr.total_granules > u64::from(SIFT_TOPK_COMPACT_GRANS))
        || s.nrings != hdr_rings
        || s.has_time != (hdr.time_leaf >= 0)
        || s.has_excl != ((hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0)
    {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope emit stream: header mismatch between begin and finish",
        );
    }
    if s.l0_off64 || s.l1_off64 {
        s.off64 = true;
    }
    hdr.flags = (if s.wide {
        hdr.flags | SIFT_SMETA_TOPK_WIDE
    } else {
        hdr.flags & !SIFT_SMETA_TOPK_WIDE
    }) | SIFT_SMETA_VAR_TOPK
        | SIFT_SMETA_TOPK_DELTA;
    hdr.flags = (hdr.flags & !(SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64 | SIFT_SMETA_L1_OFF64))
        | if s.off64 { SIFT_SMETA_OFF64 } else { 0 }
        | if s.l0_off64 { SIFT_SMETA_L0_OFF64 } else { 0 }
        | if s.l1_off64 { SIFT_SMETA_L1_OFF64 } else { 0 };

    // SAFETY: releases single-key scratch buffers.
    unsafe { s.free_tmp_arrays() };

    // 2. Finish L1
    // SAFETY: reads `out->len`.
    let pool_l1 = unsafe { (*out).len } - s.l1_start;
    // SAFETY: pads output and streams L1 descriptors.
    crate::try_status!(unsafe { sift_f2a_scope_write_pad(out.cast::<c_void>(), err) });
    // SAFETY: streams L1 descriptors.
    crate::try_status!(unsafe {
        stream_and_close_pool(out, &mut s.l1_desc_pool, &mut s.has_l1_desc_pool, err)
    });
    if s.l1_off64 {
        // SAFETY: streams L1 high offsets.
        crate::try_status!(unsafe {
            stream_and_close_pool(out, &mut s.l1_hi_pool, &mut s.has_l1_hi_pool, err)
        });
    } else if s.has_l1_hi_pool {
        s.has_l1_hi_pool = false;
        // SAFETY: closes unused `l1_hi_pool`.
        unsafe { sift_scpool_close(&mut s.l1_hi_pool) };
    }
    // SAFETY: writes L1 footer.
    crate::try_status!(unsafe {
        write_sec_footer(
            out,
            s.nnodes,
            if s.l1_off64 { SIFT_SEC_FOOTER_OFF64 } else { 0 },
            pool_l1,
            err,
        )
    });
    // SAFETY: ends L1 section.
    unsafe { sift_emit_end_section(out, s.dir.as_mut_ptr(), &mut s.nsec, s.l1_start) };

    // 3. TOPK
    // SAFETY: finishes TOPK section.
    crate::try_status!(unsafe { finish_topk_section(s, err) });

    // 4. MONTHMAP
    // SAFETY: begins MONTHMAP section.
    let start = match unsafe { begin_sec(s, SEC_SCOPE_MONTHMAP, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: streams monthmap pool.
    crate::try_status!(unsafe {
        stream_and_close_pool(out, &mut s.mm_pool, &mut s.has_mm_pool, err)
    });
    // SAFETY: ends MONTHMAP section.
    unsafe { sift_emit_end_section(out, s.dir.as_mut_ptr(), &mut s.nsec, start) };

    // 5. L2
    // SAFETY: begins L2 section.
    let start = match unsafe { begin_sec(s, SEC_SCOPE_L2, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: streams L2 payload pool.
    crate::try_status!(unsafe {
        stream_and_close_pool(out, &mut s.l2_pool, &mut s.has_l2_pool, err)
    });
    // SAFETY: reads `out->len`.
    let pool_l2 = unsafe { (*out).len } - start;
    // SAFETY: pads output.
    crate::try_status!(unsafe { sift_f2a_scope_write_pad(out.cast::<c_void>(), err) });
    // SAFETY: streams root descriptor pool.
    crate::try_status!(unsafe {
        stream_and_close_pool(out, &mut s.root_pool, &mut s.has_root_pool, err)
    });
    // SAFETY: writes L2 footer.
    crate::try_status!(unsafe { write_sec_footer(out, s.nkeys, 0, pool_l2, err) });
    // SAFETY: ends L2 section.
    unsafe { sift_emit_end_section(out, s.dir.as_mut_ptr(), &mut s.nsec, start) };

    // 6 & 7. L2_YEAR & DAYBLOCKS
    if s.has_time {
        let time_secs: [(
            u16,
            *mut SiftScopePoolC,
            *mut bool,
            *mut SiftScopePoolC,
            *mut bool,
            u32,
        ); 2] = [
            (
                SEC_SCOPE_L2_YEAR,
                &raw mut s.year_pool,
                &raw mut s.has_year_pool,
                &raw mut s.year_desc_pool,
                &raw mut s.has_year_desc_pool,
                s.nyears,
            ),
            (
                SEC_SCOPE_DAYBLOCKS,
                &raw mut s.day_pool,
                &raw mut s.has_day_pool,
                &raw mut s.day_desc_pool,
                &raw mut s.has_day_desc_pool,
                s.ndays,
            ),
        ];
        for (tag, pay, has_pay, desc, has_desc, cnt) in time_secs {
            // SAFETY: finishes time-indexed descriptor section.
            crate::try_status!(unsafe {
                finish_desc_section(
                    out,
                    s.dir.as_mut_ptr(),
                    &mut s.nsec,
                    tag,
                    pay,
                    &mut *has_pay,
                    desc,
                    &mut *has_desc,
                    cnt,
                    err,
                )
            });
        }
    }

    // 8. EXCL
    if s.has_excl {
        // SAFETY: finishes EXCL section.
        crate::try_status!(unsafe { finish_excl_section(s, err) });
    }

    // 9. Tail sections + Trailer
    // SAFETY: emits tail sections.
    crate::try_status!(unsafe {
        sift_rs_f2a_emit_tail_sections(
            out,
            s.dir.as_mut_ptr(),
            &mut s.nsec,
            em,
            &mut hdr,
            s.nkeys,
            s.nnodes,
            if s.keydir.is_empty() {
                ptr::null()
            } else {
                s.keydir.as_ptr()
            },
            s.keydir.len() as u32,
            s.opt,
            err,
        )
    });
    // SAFETY: closes stream and frees resources.
    unsafe { stream_close(st, false) };
    SiftStatus::Ok
}

/// C-ABI export for `sift_emit_stream_abort`.
///
/// # Safety
/// `st` may be null or valid.
pub unsafe extern "C" fn sift_emit_stream_abort(st: *mut SiftEmitStreamState) {
    // SAFETY: unwind-closes stream.
    unsafe { stream_close(st, true) };
}

unsafe fn dump_shard_pool(
    out: *mut SiftScopeWriteC,
    p: *mut SiftScopePoolC,
    flag: &mut bool,
    off: &mut u64,
    len: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `out->len`.
    *off = unsafe { (*out).len };
    // SAFETY: streams and closes pool.
    let res = unsafe { stream_and_close_pool(out, p, flag, err) };
    if res.is_ok() {
        // SAFETY: computes written length.
        *len = unsafe { (*out).len } - *off;
    }
    res
}

/// FFI entrypoint for `sift_emit_stream_shard_finish`.
///
/// # Safety
/// `st`, `out`, and `ft` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_emit_stream_shard_finish(
    st: *mut SiftEmitStreamState,
    out: *mut SiftScopeWriteC,
    ft: *mut SiftParShardFooterC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `st` and `ft` are valid.
    let (s, ftr) = unsafe { (&mut *st, &mut *ft) };
    if !s.shard_mode || s.in_key {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope emit stream: invalid shard finish state",
        );
    }
    *ftr = SiftParShardFooterC {
        magic: SIFT_PAR_SHARD_MAGIC,
        flags: (if s.l1_off64 {
            SIFT_PAR_SHARD_L1_OFF64
        } else {
            0
        }) | (if s.off64 { SIFT_PAR_SHARD_OFF64 } else { 0 }),
        nkeys: s.nkeys,
        nnodes: s.nnodes,
        nyears: s.nyears,
        ndays: s.ndays,
        nexcl_keys: s.nexcl_keys,
        nexcl_years: s.nexcl_years,
        nexcl_months: s.nexcl_months,
        nexcl_dbs: s.nexcl_dbs,
        l1_off: s.l1_start,
        // SAFETY: reads `out->len`.
        l1_len: unsafe { (*out).len } - s.l1_start,
        ..SiftParShardFooterC::default()
    };
    // SAFETY: frees temporary arrays.
    unsafe { s.free_tmp_arrays() };
    let dump_list =
        |items: &mut [(*mut SiftScopePoolC, *mut bool, &mut u64, &mut u64)]| -> SiftStatus {
            for (pool, flag, off, len) in items.iter_mut() {
                // SAFETY: dumps pool into `out` and records offset/len in footer.
                crate::try_status!(unsafe {
                    dump_shard_pool(out, *pool, &mut **flag, off, len, err)
                });
            }
            SiftStatus::Ok
        };
    let mut res = dump_list(&mut [(
        &raw mut s.l1_desc_pool,
        &raw mut s.has_l1_desc_pool,
        &mut ftr.l1_desc_off,
        &mut ftr.l1_desc_len,
    )]);
    if res.is_ok() {
        if s.l1_off64 {
            res = dump_list(&mut [(
                &raw mut s.l1_hi_pool,
                &raw mut s.has_l1_hi_pool,
                &mut ftr.l1_hi_off,
                &mut ftr.l1_hi_len,
            )]);
        } else if s.has_l1_hi_pool {
            s.has_l1_hi_pool = false;
            // SAFETY: closes unused `l1_hi_pool`.
            unsafe { sift_scpool_close(&mut s.l1_hi_pool) };
        }
    }
    macro_rules! dump_pools {
        ($(($cond:expr, $pool:ident, $has:ident, $off:ident, $len:ident)),+ $(,)?) => {
            for (cond, pool, has, off, len) in [
                $(($cond, &raw mut s.$pool, &raw mut s.$has, &mut ftr.$off, &mut ftr.$len)),+
            ] {
                if res.is_ok() && cond {
                    res = dump_list(&mut [(pool, has, off, len)]);
                }
            }
        };
    }
    dump_pools!(
        (true, topk_pool, has_topk_pool, topk_off, topk_len),
        (true, mm_pool, has_mm_pool, mm_off, mm_len),
        (true, l2_pool, has_l2_pool, l2_off, l2_len),
        (true, root_pool, has_root_pool, root_off, root_len),
        (s.has_time, year_pool, has_year_pool, year_off, year_len),
        (
            s.has_time,
            year_desc_pool,
            has_year_desc_pool,
            year_desc_off,
            year_desc_len
        ),
        (s.has_time, day_pool, has_day_pool, day_off, day_len),
        (
            s.has_time,
            day_desc_pool,
            has_day_desc_pool,
            day_desc_off,
            day_desc_len
        ),
        (s.has_excl, excl_pool, has_excl_pool, excl_off, excl_len),
        (
            s.has_excl,
            excl_key_pool,
            has_excl_key_pool,
            excl_key_off,
            excl_key_len
        ),
        (
            s.has_excl,
            excl_year_pool,
            has_excl_year_pool,
            excl_year_off,
            excl_year_len
        ),
        (
            s.has_excl,
            excl_month_pool,
            has_excl_month_pool,
            excl_month_off,
            excl_month_len
        ),
        (
            s.has_excl,
            excl_db_pool,
            has_excl_db_pool,
            excl_db_off,
            excl_db_len
        ),
    );
    if res.is_ok() {
        // SAFETY: writes shard footer.
        res = unsafe {
            sift_f2a_scope_write(
                out.cast::<c_void>(),
                ft.cast::<c_void>(),
                size_of::<SiftParShardFooterC>() as u64,
                err,
            )
        };
    }
    crate::try_status!(res);
    // SAFETY: closes shard stream.
    unsafe { stream_close(st, false) };
    SiftStatus::Ok
}

/// C-ABI export for `sift_emit_stream_stitch_info`.
///
/// # Safety
/// `st` and `info` must be valid.
pub unsafe extern "C" fn sift_emit_stream_stitch_info(
    st: *mut SiftEmitStreamState,
    info: *mut SiftEmitStreamStitchC,
) {
    // SAFETY: `st` and `info` are valid.
    let s = unsafe { &mut *st };
    // SAFETY: writes stitch descriptor pointers.
    unsafe {
        *info = SiftEmitStreamStitchC {
            out: s.out.cast::<c_void>(),
            l1_start: s.l1_start,
            wide: s.wide,
            pad0: [0; 3],
            nrings: s.nrings,
            has_time: s.has_time,
            has_excl: s.has_excl,
            pad1: [0; 6],
            mm_wr: ptr::from_mut(&mut s.mm_wr).cast::<c_void>(),
            l2_wr: ptr::from_mut(&mut s.l2_wr).cast::<c_void>(),
            year_wr: ptr::from_mut(&mut s.year_wr).cast::<c_void>(),
            year_desc_pool: ptr::from_mut(&mut s.year_desc_pool).cast::<c_void>(),
            nyears: &mut s.nyears,
            day_wr: ptr::from_mut(&mut s.day_wr).cast::<c_void>(),
            day_desc_pool: ptr::from_mut(&mut s.day_desc_pool).cast::<c_void>(),
            ndays: &mut s.ndays,
            excl_wr: ptr::from_mut(&mut s.excl_wr).cast::<c_void>(),
            excl_key_pool: ptr::from_mut(&mut s.excl_key_pool).cast::<c_void>(),
            excl_year_pool: ptr::from_mut(&mut s.excl_year_pool).cast::<c_void>(),
            excl_month_pool: ptr::from_mut(&mut s.excl_month_pool).cast::<c_void>(),
            excl_db_pool: ptr::from_mut(&mut s.excl_db_pool).cast::<c_void>(),
            nexcl_keys: &mut s.nexcl_keys,
            nexcl_years: &mut s.nexcl_years,
            nexcl_months: &mut s.nexcl_months,
            nexcl_dbs: &mut s.nexcl_dbs,
            nkeys: &mut s.nkeys,
            nnodes: &mut s.nnodes,
        };
    }
}

/// FFI entrypoint for `sift_emit_stream_stitch_root`.
///
/// # Safety
/// `st` and `root` must be valid; `topk_bytes` must be valid for `topk_len` when `topk_len > 0`.
pub unsafe extern "C" fn sift_rs_f2a_emit_stream_stitch_root(
    st: *mut SiftEmitStreamState,
    root: *mut SiftScopeL2RootC,
    topk_bytes: *const c_char,
    topk_len: u32,
    need_off64: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `st` and `root` are valid.
    let (s, rr) = unsafe { (&mut *st, &mut *root) };
    // SAFETY: switches into `s.mcxt`.
    let old = unsafe { sift_f2a_mcxt_switch(s.mcxt) };
    let mut status = SiftStatus::Ok;
    if !s.raw_topk && s.topk_blk_keys == SIFT_SCOPE_KEY_BLOCK {
        // SAFETY: flushes full topk block.
        status = unsafe { stream_topk_flush_block(s, err) };
    }
    if status.is_ok() && (rr.flags & SIFT_L2_HAS_TOPK) != 0 {
        let off = if s.raw_topk {
            s.topk_wr.len
        } else {
            s.topk_raw + (s.topk_blk.len as u64)
        };
        if s.raw_topk {
            // SAFETY: writes raw topk bytes.
            status = unsafe {
                sift_f2a_scope_write(
                    ptr::from_mut(&mut s.topk_wr).cast::<c_void>(),
                    topk_bytes.cast::<c_void>(),
                    u64::from(topk_len),
                    err,
                )
            };
        } else if topk_len > 0 {
            // SAFETY: `topk_bytes` spans `topk_len` bytes.
            let sl =
                unsafe { core::slice::from_raw_parts(topk_bytes.cast::<u8>(), topk_len as usize) };
            // SAFETY: appends to `s.topk_blk`.
            status = unsafe { si_append(ptr::from_mut(&mut s.topk_blk).cast::<c_void>(), sl, err) };
        }
        rr.topk_off = off as u32;
        rr.reserved0 = (off >> 32) as u32;
    }
    if !s.raw_topk {
        s.topk_blk_keys += 1;
    }
    if need_off64 {
        s.off64 = true;
    }
    if status.is_ok() {
        // SAFETY: records root descriptor.
        status = unsafe { stream_record_root(s, rr, err) };
    }
    // SAFETY: restores context.
    unsafe { sift_f2a_mcxt_switch(old) };
    status
}

/// C-ABI export for `sift_key_rec_free`.
///
/// # Safety
/// `rec` must be valid.
pub unsafe extern "C" fn sift_key_rec_free(rec: *mut SiftKeyRecC, free_node_blocks: bool) {
    // SAFETY: `rec` is valid.
    let rr = unsafe { &mut *rec };
    // SAFETY: frees heap allocations owned by `rec`.
    unsafe {
        if !rr.nodes.is_null() {
            if free_node_blocks {
                for j in 0..rr.nnodes {
                    let blk = (*rr.nodes.add(j as usize)).block;
                    pfree(blk.cast_mut().cast::<c_void>());
                }
            }
            pfree(rr.nodes.cast::<c_void>());
        }
        if rr.from.is_null() {
            pfree(rr.topk.cast::<c_void>());
            pfree(rr.monthmap.cast_mut().cast::<c_void>());
            pfree(rr.l2block.cast_mut().cast::<c_void>());
        }
        if !rr.l2_years.is_null() {
            sift_syear_free(rr.l2_years);
            pfree(rr.l2_years.cast::<c_void>());
        }
        if !rr.l2_days.is_null() {
            sift_sday_free(rr.l2_days);
            pfree(rr.l2_days.cast::<c_void>());
        }
        key_excl_free(&mut rr.excl);
        ptr::write_bytes(rec, 0, 1);
    }
}
