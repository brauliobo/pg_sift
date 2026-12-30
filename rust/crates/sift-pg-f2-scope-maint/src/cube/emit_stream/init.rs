use super::*;
use sift_pg_base::zero::FromZeros;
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
    unsafe {
        let mut mcxt = ptr::null_mut();
        crate::check_status(crate::status_of(
            err,
            sift_f2a_allocset_exact_create(parent, c"scope emit stream".as_ptr(), &mut mcxt),
        ))?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
        let tfl = sift_f2a_temp_file_limit();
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
        let mut state = <SiftEmitStreamState as FromZeros>::new_zeroed();
        state.keydir = Vec::new();
        state.topk_dir = Vec::new();
        state.l1_dayindex = Vec::new();
        state.l1_dayindex_src_sec = None;
        state.mcxt = mcxt;
        state.shard_mode = shard_mode;
        state.desc_limit = cap;
        state.wide = wide;
        state.nrings = nrings;
        state.has_time = has_time;
        state.has_excl = has_excl;
        let (raw, _owner) = match sift_pg_base::pg::mcxt::pg_own_box(mcxt, state) {
            Ok(pair) => pair,
            Err(e) => {
                let st = crate::status_of(err, Err(e));
                sift_f2a_mcxt_delete(mcxt);
                return Err(st);
            }
        };
        let s = &mut *raw;
        let init_list = |items: &mut [(
            *mut SiftScopePoolC,
            Option<*mut SiftScopeWriteC>,
            *mut bool,
        )]|
         -> SiftStatus {
            for &(pool, wr, flag) in items.iter() {
                crate::try_status!(crate::status_of(
                    err,
                    init_pool(pool, wr.map(|w| &mut *w), &mut *flag, mcxt, cap)
                ));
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
            stream_close(raw, true);
            return Err(status);
        }
        s.topk_blk = crate::f2::cube::stringinfo_new(1024);
        if !shard_mode && use_opt {
            let ow = palloc_in(mcxt, size_of::<SiftOptWritersC>(), true).cast::<SiftOptWritersC>();
            sift_opt_writers_init(ow, mcxt, cap, ptr::null_mut());
            s.opt = ow;
        }
        Ok(raw)
    }
}
pub(crate) unsafe fn sift_rs_f2a_emit_stream_begin(
    flat: *mut StringInfoDataC,
    stream: *mut SiftScopeWriteC,
    em: *const SiftEmitC,
    pool_limit: u64,
    parent: *mut HostMemCtx,
    st_out: &mut *mut SiftEmitStreamState,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let emr = &*em;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
        let use_opt = !emr.legacy_f2
            && !emr.no_opt_streams
            && (emr.ndims_meta > 0
                || emr.nrollups_meta > 0
                || (emr.hdr.flags & SIFT_SMETA_DSETS) != 0);
        let nrings = sift_hdr_rings(&emr.hdr);
        let raw = match emit_stream_alloc_init(
            parent,
            emr.hdr.total_granules > u64::from(SIFT_TOPK_COMPACT_GRANS),
            nrings,
            emr.hdr.time_leaf >= 0,
            (emr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
            false,
            use_opt,
            pool_limit,
            err,
        ) {
            Ok(p) => p,
            Err(st) => {
                drop(_mcxt);
                return st;
            }
        };
        let s = &mut *raw;
        if !s.opt.is_null() {
            (*s.opt).v2 = emr.opt_stream_v2;
        }
        s.local_out = zero_write();
        s.local_out.append = sift_f2a_scope_write_flat_fn();
        s.local_out.arg = flat.cast();
        s.local_out.len = if !flat.is_null() {
            (*flat).len as u64
        } else {
            0
        };
        s.out = if stream.is_null() {
            &mut s.local_out
        } else {
            stream
        };
        s.raw_topk =
            (emr.hdr.flags & SIFT_SMETA_L2_ONLY) != 0 && sift_host_colz_available(SIFT_CC_ALG_ZSTD);
        let bsrc = (*s.out).borrow_source;
        let bfn = sift_f2a_scpool_borrow_fn();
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
        drop(_mcxt);
        let st = {
            let r = crate::status_of(
                err,
                sift_rs_f2a_emit_l0_section(
                    s.out,
                    s.dir.as_mut_ptr(),
                    &mut s.nsec,
                    em,
                    &mut s.l0_off64,
                ),
            );
            if r.is_ok() {
                crate::status_of(
                    err,
                    sift_rs_f2a_emit_begin_section(
                        s.out,
                        s.dir.as_mut_ptr(),
                        &mut s.nsec,
                        SEC_SCOPE_L1,
                        &mut s.l1_start,
                    ),
                )
            } else {
                r
            }
        };
        if !st.is_ok() {
            stream_close(raw, true);
            return st;
        }
        *st_out = raw;
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_rs_f2a_emit_stream_shard_begin(
    l1_out: &mut SiftScopeWriteC,
    wide: bool,
    nrings: u32,
    has_time: bool,
    has_excl: bool,
    pool_limit: u64,
    st_out: &mut *mut SiftEmitStreamState,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let caller = sift_host_current_mcxt();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
        let raw = match emit_stream_alloc_init(
            caller, wide, nrings, has_time, has_excl, true, false, pool_limit, err,
        ) {
            Ok(p) => p,
            Err(st) => {
                drop(_mcxt);
                return st;
            }
        };
        (*raw).out = l1_out;
        (*raw).l1_start = (*l1_out).len;
        drop(_mcxt);
        *st_out = raw;
        SiftStatus::Ok
    })
}
unsafe fn stream_put_ring_as(
    out: *mut StringInfoDataC,
    rec: &SiftKeyRecC,
    wide: bool,
    nrings: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for r in 0..nrings {
            let mut e = [SiftScopeNewestC::default(); SIFT_SCOPE_TOPK_CAP];
            let mut n = sift_ring_count(&rec.root, r);
            if !rec.from.is_null() {
                sift_rs_f2a_scope_topk_get_ring(rec.from, &rec.root, r, e.as_mut_ptr(), &mut n)?;
            } else {
                let start = sift_ring_start(&rec.root, r, rec.topk_wide);
                sift_topk_read(
                    rec.topk.add(start as usize),
                    n,
                    rec.topk_wide,
                    e.as_mut_ptr(),
                );
            }
            let h = SiftTopKHeapC {
                n,
                cap: SIFT_SCOPE_TOPK_CAP as u32,
                depth: 0,
                dropped: false,
                invalid: false,
                excl_bits: 0,
                e: e.as_mut_ptr(),
                order: ptr::null(),
            };
            let mut _wlen = 0u32;
            sift_rs_f2a_topk_write(&h, wide, out.cast(), &mut _wlen)?;
        }
        Ok(())
    }
}
pub(super) unsafe fn stream_pack_topk_block(
    out: *mut StringInfoDataC,
    start: u64,
    legacy: bool,
    packed_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        *packed_out = false;
        let or = &mut *out;
        let raw_len = (or.len as u64) - start;
        if raw_len > u64::from(u32::MAX) {
            let msg = format!("scope object: the rings take {raw_len} bytes");
            return set_err(err, SiftStatus::ErrInvariant, &msg);
        }
        let raw32 = raw_len as u32;
        if raw_len > 0 && (!legacy || raw_len <= 64 * 1024) && scope_inner_lz4() {
            let cap = sift_host_colz_bound(SIFT_CC_ALG_LZ4, raw_len as usize);
            let mut packed = vec![0u8; cap];
            let mut clen = 0usize;
            crate::try_status!(sift_host_lz4_compress(
                or.data.add(start as usize).cast::<u8>(),
                raw_len as usize,
                packed.as_mut_ptr(),
                cap,
                &mut clen,
                err,
            ));
            let extra = if legacy { 4usize } else { 0usize };
            if clen > 0
                && (clen + extra) * 100
                    <= (raw_len as usize) * (100 - SIFT_SCOPE_TOPK_LZ4_MIN_PCT as usize)
            {
                or.len = start as i32;
                if legacy {
                    crate::try_status!(crate::status_of(
                        err,
                        si_append(out.cast(), &raw32.to_ne_bytes())
                    ));
                }
                crate::try_status!(crate::status_of(
                    err,
                    si_append(out.cast(), &packed[..clen])
                ));
                *packed_out = true;
            }
        }
        SiftStatus::Ok
    })
}
pub(super) unsafe fn stream_topk_flush_block(
    s: &mut SiftEmitStreamState,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.mcxt);
        s.topk_dir.push(SiftScopeTopKBlock64C {
            raw_off: s.topk_raw,
            stored_off: s.topk_pool.len,
        });
        s.topk_raw += s.topk_blk.len as u64;
        let mut _packed = false;
        let mut st = stream_pack_topk_block(&mut s.topk_blk, 0, false, &mut _packed);
        if st.is_ok() {
            st = sift_rs_f2a_scpool_append(
                &mut s.topk_pool,
                s.topk_blk.data.cast(),
                s.topk_blk.len as u64,
            );
        }
        s.topk_blk.len = 0;
        s.topk_blk.cursor = 0;
        if !s.topk_blk.data.is_null() {
            *s.topk_blk.data = 0;
        }
        s.topk_blk_keys = 0;
        drop(_mcxt);
        st
    }
}
pub(super) unsafe fn stream_topk_append_raw(
    s: &mut SiftEmitStreamState,
    rec: &SiftKeyRecC,
    bytes: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if rec.topk_wide != s.wide {
            return stream_put_ring_as(&mut s.topk_blk, rec, s.wide, s.nrings);
        }
        if !rec.from.is_null() {
            if bytes == 0 {
                return Ok(());
            }
            let fm = &*rec.from;
            let off = scope_ring_offset(&rec.root);
            let mut tmp = vec![0u8; bytes as usize];
            sift_f2a_bytes_read(
                ptr::from_ref(&fm.topk),
                off,
                u64::from(bytes),
                tmp.as_mut_ptr().cast(),
            )?;
            return si_append(ptr::from_mut(&mut s.topk_blk).cast(), &tmp);
        }
        if bytes > 0 {
            let sl = sift_pg_base::guard::opt_slice(rec.topk.cast::<u8>(), bytes as usize);
            return si_append(ptr::from_mut(&mut s.topk_blk).cast(), sl);
        }
        Ok(())
    }
}
