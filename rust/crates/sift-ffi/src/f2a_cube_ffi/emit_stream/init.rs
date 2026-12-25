use super::*;

#[allow(clippy::too_many_arguments)]
unsafe fn emit_stream_alloc_init(
    parent: *mut HostMemCtx,
    wide: bool,
    nrings: u32,
    has_time: bool,
    has_excl: bool,
    shard_mode: bool,
    use_opt: bool,
    pool_limit: u64,
    err: *mut SiftErrBuf,
) -> Result<*mut SiftEmitStreamState, SiftStatus> {
    let mut mcxt: *mut HostMemCtx = ptr::null_mut();
    // SAFETY: creates exact allocset under `parent`.
    let st = unsafe {
        sift_f2a_allocset_exact_create(parent, c"scope emit stream".as_ptr(), &mut mcxt, err)
    };
    if !st.is_ok() {
        return Err(st);
    }
    // SAFETY: switches into `mcxt`.
    unsafe { sift_f2a_mcxt_switch(mcxt) };
    // SAFETY: reads `temp_file_limit`.
    let tfl = unsafe { sift_f2a_temp_file_limit() };
    let cap = if tfl == 0 {
        if pool_limit > 0 {
            pool_limit.min(SIFT_MEM_POOL_MAX_INLINE)
        } else {
            SIFT_EMIT_STREAM_POOL_CAP
        }
    } else if pool_limit > 0 {
        pool_limit.min(SIFT_EMIT_STREAM_POOL_CAP)
    } else {
        SIFT_EMIT_STREAM_POOL_CAP
    };

    // SAFETY: zero-initializes POD/pointer/bool fields of `SiftEmitStreamState`, then initializes
    // the two Rust `Vec` fields properly via `ptr::write`.
    let b = unsafe {
        let mut uninit = Box::new(MaybeUninit::<SiftEmitStreamState>::zeroed());
        let p = uninit.as_mut_ptr();
        ptr::write(&raw mut (*p).keydir, Vec::new());
        ptr::write(&raw mut (*p).topk_dir, Vec::new());
        let mut b = Box::from_raw(Box::into_raw(uninit).cast::<SiftEmitStreamState>());
        b.mcxt = mcxt;
        b.shard_mode = shard_mode;
        b.desc_limit = cap;
        b.wide = wide;
        b.nrings = nrings;
        b.has_time = has_time;
        b.has_excl = has_excl;
        b
    };

    let raw = Box::into_raw(b);
    // SAFETY: registers PG `MemoryContextCallback` on `mcxt`.
    let st = unsafe { sift_f2a_emit_stream_register_reset(mcxt, raw.cast::<c_void>(), err) };
    if !st.is_ok() {
        // SAFETY: cleans up on registration failure.
        unsafe {
            let _ = Box::from_raw(raw);
            sift_f2a_mcxt_delete(mcxt);
        }
        return Err(st);
    }

    // SAFETY: `raw` is live.
    let s = unsafe { &mut *raw };
    let init_list = |items: &mut [(
        *mut SiftScopePoolC,
        Option<*mut SiftScopeWriteC>,
        *mut bool,
    )]|
     -> SiftStatus {
        for &(pool, wr, flag) in items.iter() {
            // SAFETY: initializes pool with stable address inside `Box`.
            crate::try_status!(unsafe {
                init_pool(pool, wr.map(|w| &mut *w), &mut *flag, mcxt, cap, err)
            });
        }
        SiftStatus::Ok
    };
    let mut status = SiftStatus::Ok;
    let mut init_one = |cond: bool,
                        pool: *mut SiftScopePoolC,
                        wr: Option<*mut SiftScopeWriteC>,
                        flag: *mut bool| {
        if status.is_ok() && cond {
            status = init_list(&mut [(pool, wr, flag)]);
        }
    };
    for (cond, pool, flag) in [
        (true, &raw mut s.root_pool, &raw mut s.has_root_pool),
        (true, &raw mut s.l1_desc_pool, &raw mut s.has_l1_desc_pool),
        (
            s.has_time,
            &raw mut s.year_desc_pool,
            &raw mut s.has_year_desc_pool,
        ),
        (
            s.has_time,
            &raw mut s.day_desc_pool,
            &raw mut s.has_day_desc_pool,
        ),
        (
            s.has_excl,
            &raw mut s.excl_key_pool,
            &raw mut s.has_excl_key_pool,
        ),
        (
            s.has_excl,
            &raw mut s.excl_year_pool,
            &raw mut s.has_excl_year_pool,
        ),
        (
            s.has_excl,
            &raw mut s.excl_month_pool,
            &raw mut s.has_excl_month_pool,
        ),
        (
            s.has_excl,
            &raw mut s.excl_db_pool,
            &raw mut s.has_excl_db_pool,
        ),
    ] {
        init_one(cond, pool, None, flag);
    }
    for (cond, pool, wr, flag) in [
        (
            true,
            &raw mut s.topk_pool,
            &raw mut s.topk_wr,
            &raw mut s.has_topk_pool,
        ),
        (
            true,
            &raw mut s.mm_pool,
            &raw mut s.mm_wr,
            &raw mut s.has_mm_pool,
        ),
        (
            true,
            &raw mut s.l2_pool,
            &raw mut s.l2_wr,
            &raw mut s.has_l2_pool,
        ),
        (
            s.has_time,
            &raw mut s.year_pool,
            &raw mut s.year_wr,
            &raw mut s.has_year_pool,
        ),
        (
            s.has_time,
            &raw mut s.day_pool,
            &raw mut s.day_wr,
            &raw mut s.has_day_pool,
        ),
        (
            s.has_excl,
            &raw mut s.excl_pool,
            &raw mut s.excl_wr,
            &raw mut s.has_excl_pool,
        ),
    ] {
        init_one(cond, pool, Some(wr), flag);
    }
    if !status.is_ok() {
        // SAFETY: aborts partially initialized stream.
        unsafe { stream_close(raw, true) };
        return Err(status);
    }
    // SAFETY: allocates `topk_blk` buffer in `mcxt`.
    s.topk_blk = unsafe { crate::f2a_cube_ffi::stringinfo_new(1024) };
    if !shard_mode && use_opt {
        // SAFETY: allocates and initializes `SiftOptWritersC` in `mcxt`.
        let ow = unsafe { palloc_in(mcxt, size_of::<SiftOptWritersC>(), true) }
            .cast::<SiftOptWritersC>();
        // SAFETY: initializes opt writers.
        unsafe { sift_opt_writers_init(ow, mcxt, cap, ptr::null_mut()) };
        s.opt = ow;
    }
    Ok(raw)
}

/// FFI entrypoint for `sift_emit_stream_begin`.
///
/// # Safety
/// `em`, `parent`, and `st_out` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_emit_stream_begin(
    flat: *mut StringInfoDataC,
    stream: *mut SiftScopeWriteC,
    em: *const SiftEmitC,
    pool_limit: u64,
    parent: *mut HostMemCtx,
    st_out: *mut *mut SiftEmitStreamState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: gets caller context and borrows `em`.
    let (caller, emr) = unsafe { (sift_host_current_mcxt(), &*em) };
    let use_opt = !emr.legacy_f2
        && !emr.no_opt_streams
        && (emr.ndims_meta > 0 || emr.nrollups_meta > 0 || (emr.hdr.flags & SIFT_SMETA_DSETS) != 0);
    // SAFETY: computes ring count.
    let nrings = unsafe { sift_hdr_rings(&emr.hdr) };
    // SAFETY: allocates stream state (switches to `st.mcxt`).
    let raw = match unsafe {
        emit_stream_alloc_init(
            parent,
            emr.hdr.total_granules > u64::from(SIFT_TOPK_COMPACT_GRANS),
            nrings,
            emr.hdr.time_leaf >= 0,
            (emr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
            false,
            use_opt,
            pool_limit,
            err,
        )
    } {
        Ok(p) => p,
        Err(st) => {
            // SAFETY: restores caller context.
            unsafe { sift_f2a_mcxt_switch(caller) };
            return st;
        }
    };
    // SAFETY: configures output writer and borrow sources.
    let s = unsafe { &mut *raw };
    if !s.opt.is_null() {
        // SAFETY: sets opt v2 flag.
        unsafe { (*s.opt).v2 = emr.opt_stream_v2 };
    }
    s.local_out = zero_write();
    // SAFETY: returns the static `sift_scope_write_flat` C callback pointer.
    s.local_out.append = unsafe { sift_f2a_scope_write_flat_fn() };
    s.local_out.arg = flat.cast::<c_void>();
    s.local_out.len = if !flat.is_null() {
        // SAFETY: `flat` is non-null.
        unsafe { (*flat).len as u64 }
    } else {
        0
    };
    s.out = if stream.is_null() {
        &mut s.local_out
    } else {
        stream
    };
    // SAFETY: checks ZSTD availability.
    s.raw_topk = (emr.hdr.flags & SIFT_SMETA_L2_ONLY) != 0
        && unsafe { sift_host_colz_available(SIFT_CC_ALG_ZSTD) };
    // SAFETY: reads `s.out->borrow_source`.
    let bsrc = unsafe { (*s.out).borrow_source };
    // SAFETY: returns the static `sift_scpool_borrow` C callback pointer.
    let bfn = unsafe { sift_f2a_scpool_borrow_fn() };
    s.topk_pool.borrow_source = bsrc;
    s.topk_wr.borrow = bfn;
    s.mm_pool.borrow_source = bsrc;
    s.l2_pool.borrow_source = bsrc;
    s.year_pool.borrow_source = bsrc;
    s.day_pool.borrow_source = bsrc;
    s.excl_pool.borrow_source = bsrc;
    s.mm_wr.borrow = bfn;
    s.l2_wr.borrow = bfn;
    s.year_wr.borrow = bfn;
    s.day_wr.borrow = bfn;
    s.excl_wr.borrow = bfn;
    // SAFETY: restores caller context before writing L0 & opening L1.
    unsafe { sift_f2a_mcxt_switch(caller) };
    // SAFETY: writes L0 section and begins L1 section.
    let st = unsafe {
        let r = sift_rs_f2a_emit_l0_section(
            s.out,
            s.dir.as_mut_ptr(),
            &mut s.nsec,
            em,
            &mut s.l0_off64,
            err,
        );
        if r.is_ok() {
            sift_rs_f2a_emit_begin_section(
                s.out,
                s.dir.as_mut_ptr(),
                &mut s.nsec,
                SEC_SCOPE_L1,
                &mut s.l1_start,
                err,
            )
        } else {
            r
        }
    };
    if !st.is_ok() {
        // SAFETY: aborts stream on failure.
        unsafe { stream_close(raw, true) };
        return st;
    }
    // SAFETY: `st_out` is valid.
    unsafe { *st_out = raw };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_emit_stream_shard_begin`.
///
/// # Safety
/// `l1_out` and `st_out` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_emit_stream_shard_begin(
    l1_out: *mut SiftScopeWriteC,
    wide: bool,
    nrings: u32,
    has_time: bool,
    has_excl: bool,
    pool_limit: u64,
    st_out: *mut *mut SiftEmitStreamState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: gets current memory context.
    let caller = unsafe { sift_host_current_mcxt() };
    // SAFETY: allocates shard stream state.
    let raw = match unsafe {
        emit_stream_alloc_init(
            caller, wide, nrings, has_time, has_excl, true, false, pool_limit, err,
        )
    } {
        Ok(p) => p,
        Err(st) => {
            // SAFETY: restores caller context.
            unsafe { sift_f2a_mcxt_switch(caller) };
            return st;
        }
    };
    // SAFETY: configures shard output writer and restores caller context.
    unsafe {
        (*raw).out = l1_out;
        (*raw).l1_start = (*l1_out).len;
        sift_f2a_mcxt_switch(caller);
        *st_out = raw;
    }
    SiftStatus::Ok
}

unsafe fn stream_put_ring_as(
    out: *mut StringInfoDataC,
    rec: &SiftKeyRecC,
    wide: bool,
    nrings: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    for r in 0..nrings {
        let mut e = [SiftScopeNewestC::default(); SIFT_SCOPE_TOPK_CAP as usize];
        // SAFETY: reads ring count.
        let mut n = unsafe { sift_ring_count(&rec.root, r) };
        if !rec.from.is_null() {
            // SAFETY: reads ring from source meta.
            crate::try_status!(unsafe {
                sift_rs_f2a_scope_topk_get_ring(rec.from, &rec.root, r, e.as_mut_ptr(), &mut n, err)
            });
        } else {
            // SAFETY: reads ring from inline `rec.topk`.
            let start = unsafe { sift_ring_start(&rec.root, r, rec.topk_wide) };
            // SAFETY: decodes topk entries.
            unsafe {
                sift_topk_read(
                    rec.topk.add(start as usize),
                    n,
                    rec.topk_wide,
                    e.as_mut_ptr(),
                )
            };
        }
        let h = SiftTopKHeapC {
            n,
            cap: SIFT_SCOPE_TOPK_CAP,
            depth: 0,
            dropped: false,
            invalid: false,
            excl_bits: 0,
            e: e.as_mut_ptr(),
            order: ptr::null(),
        };
        let mut _wlen = 0u32;
        // SAFETY: encodes ring in target width.
        crate::try_status!(unsafe {
            sift_rs_f2a_topk_write(&h, wide, out.cast::<c_void>(), &mut _wlen, err)
        });
    }
    SiftStatus::Ok
}

pub(super) unsafe fn stream_pack_topk_block(
    out: *mut StringInfoDataC,
    start: u64,
    legacy: bool,
    packed_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *packed_out = false;
    // SAFETY: `out` is valid.
    let or = unsafe { &mut *out };
    let raw_len = (or.len as u64) - start;
    if raw_len > u64::from(u32::MAX) {
        let msg = format!("scope object: the rings take {raw_len} bytes");
        return set_err(err, SiftStatus::ErrInvariant, &msg);
    }
    let raw32 = raw_len as u32;
    if raw_len > 0 && (!legacy || raw_len <= 64 * 1024) && scope_inner_lz4() {
        // SAFETY: computes LZ4 bound.
        let cap = unsafe { sift_host_colz_bound(SIFT_CC_ALG_LZ4, raw_len as usize) };
        let mut packed = vec![0u8; cap];
        let mut clen = 0usize;
        // SAFETY: compresses topk block with LZ4.
        crate::try_status!(unsafe {
            sift_host_lz4_compress(
                or.data.add(start as usize).cast::<u8>(),
                raw_len as usize,
                packed.as_mut_ptr(),
                cap,
                &mut clen,
                err,
            )
        });
        let extra = if legacy { 4usize } else { 0usize };
        if clen > 0
            && (clen + extra) * 100 <= (raw_len as usize) * (100 - SIFT_SCOPE_TOPK_LZ4_MIN_PCT)
        {
            or.len = start as i32;
            if legacy {
                // SAFETY: appends uncompressed length prefix.
                crate::try_status!(unsafe {
                    si_append(out.cast::<c_void>(), &raw32.to_ne_bytes(), err)
                });
            }
            // SAFETY: appends compressed bytes.
            crate::try_status!(unsafe { si_append(out.cast::<c_void>(), &packed[..clen], err) });
            *packed_out = true;
        }
    }
    SiftStatus::Ok
}

pub(super) unsafe fn stream_topk_flush_block(
    s: &mut SiftEmitStreamState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: switches into `s.mcxt`.
    let old = unsafe { sift_f2a_mcxt_switch(s.mcxt) };
    s.topk_dir.push(SiftScopeTopKBlock64C {
        raw_off: s.topk_raw,
        stored_off: s.topk_pool.len,
    });
    s.topk_raw += s.topk_blk.len as u64;
    let mut _packed = false;
    // SAFETY: packs topk block.
    let mut st = unsafe { stream_pack_topk_block(&mut s.topk_blk, 0, false, &mut _packed, err) };
    if st.is_ok() {
        // SAFETY: appends packed block to `s.topk_pool`.
        st = unsafe {
            sift_rs_f2a_scpool_append(
                &mut s.topk_pool,
                s.topk_blk.data.cast::<c_void>(),
                s.topk_blk.len as u64,
                err,
            )
        };
    }
    s.topk_blk.len = 0;
    s.topk_blk.cursor = 0;
    if !s.topk_blk.data.is_null() {
        // SAFETY: NUL-terminates reset buffer.
        unsafe { *s.topk_blk.data = 0 };
    }
    s.topk_blk_keys = 0;
    // SAFETY: restores context.
    unsafe { sift_f2a_mcxt_switch(old) };
    st
}

pub(super) unsafe fn stream_topk_append_raw(
    s: &mut SiftEmitStreamState,
    rec: &SiftKeyRecC,
    bytes: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if rec.topk_wide != s.wide {
        // SAFETY: re-encodes rings in target width.
        return unsafe { stream_put_ring_as(&mut s.topk_blk, rec, s.wide, s.nrings, err) };
    }
    if !rec.from.is_null() {
        if bytes == 0 {
            return SiftStatus::Ok;
        }
        // SAFETY: `rec.from` is valid `SiftScopeMetaC`.
        let fm = unsafe { &*rec.from.cast::<SiftScopeMetaC>() };
        let off = scope_ring_offset(&rec.root);
        let mut tmp = vec![0u8; bytes as usize];
        // SAFETY: reads ring bytes from `fm.topk`.
        crate::try_status!(unsafe {
            sift_f2a_bytes_read(
                ptr::from_ref(&fm.topk).cast::<c_void>(),
                off,
                u64::from(bytes),
                tmp.as_mut_ptr().cast::<c_void>(),
                err,
            )
        });
        // SAFETY: appends bytes to `s.topk_blk`.
        return unsafe { si_append(ptr::from_mut(&mut s.topk_blk).cast::<c_void>(), &tmp, err) };
    }
    if bytes > 0 {
        // SAFETY: `rec.topk` spans `bytes` bytes.
        let sl = unsafe { core::slice::from_raw_parts(rec.topk.cast::<u8>(), bytes as usize) };
        // SAFETY: appends inline ring bytes.
        return unsafe { si_append(ptr::from_mut(&mut s.topk_blk).cast::<c_void>(), sl, err) };
    }
    SiftStatus::Ok
}
