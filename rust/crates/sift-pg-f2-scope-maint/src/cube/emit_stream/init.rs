use super::*;
use crate::cube::ring_io::pack_block_vec;
use crate::cube::ring_io::put_ring_as;
use sift_pg_base::colz;
use sift_pg_base::zero::FromZeros;
unsafe fn emit_stream_alloc_init(
    parent: &HostMemCtx,
    wide: bool,
    nrings: u32,
    has_time: bool,
    has_excl: bool,
    shard_mode: bool,
    use_opt: bool,
    pool_limit: u64,
) -> Result<*mut SiftEmitStreamState, sift_host::SiftError> {
    unsafe {
        let mut mcxt = ptr::null_mut();
        sift_f2a_allocset_exact_create(parent, c"scope emit stream".as_ptr(), &mut mcxt)?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
        let tfl = sift_f2a_temp_file_limit();
        let cap = if tfl == 0 {
            if pool_limit > 0 { pool_limit.min(SIFT_MEM_POOL_MAX_INLINE) } else { SIFT_EMIT_STREAM_POOL_CAP }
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
                sift_f2a_mcxt_delete(mcxt);
                return Err(e);
            }
        };
        let s = &mut *raw;
        let status = [
            (true, &raw mut s.root_pool, &raw mut s.has_root_pool),
            (true, &raw mut s.l1_desc_pool, &raw mut s.has_l1_desc_pool),
            (has_time, &raw mut s.year_desc_pool, &raw mut s.has_year_desc_pool),
            (has_time, &raw mut s.day_desc_pool, &raw mut s.has_day_desc_pool),
            (has_excl, &raw mut s.excl_key_pool, &raw mut s.has_excl_key_pool),
            (has_excl, &raw mut s.excl_year_pool, &raw mut s.has_excl_year_pool),
            (has_excl, &raw mut s.excl_month_pool, &raw mut s.has_excl_month_pool),
            (has_excl, &raw mut s.excl_db_pool, &raw mut s.has_excl_db_pool),
            (true, &raw mut s.topk_pool, &raw mut s.has_topk_pool),
            (true, &raw mut s.mm_pool, &raw mut s.has_mm_pool),
            (true, &raw mut s.l2_pool, &raw mut s.has_l2_pool),
            (has_time, &raw mut s.year_pool, &raw mut s.has_year_pool),
            (has_time, &raw mut s.day_pool, &raw mut s.has_day_pool),
            (has_excl, &raw mut s.excl_pool, &raw mut s.has_excl_pool),
        ]
        .into_iter()
        .filter(|(used, ..)| *used)
        .try_for_each(|(_, pool, flag)| init_pool(pool, &mut *flag, sift_pg_base::pg::context(mcxt), cap));
        if let Err(e) = status {
            stream_close(raw);
            return Err(e);
        }
        if !shard_mode && use_opt {
            let ow = palloc_in(sift_pg_base::pg::context(mcxt), size_of::<SiftOptWritersC>(), true)
                .cast::<SiftOptWritersC>();
            sift_opt_writers_init(ow, sift_pg_base::pg::context(mcxt), cap, ptr::null_mut());
            s.opt = ow;
        }
        Ok(raw)
    }
}
pub(crate) unsafe fn sift_rs_f2a_emit_stream_begin(
    out: &mut (dyn ScopeOut + 'static),
    em: *const SiftEmitC,
    pool_limit: u64,
    parent: &HostMemCtx,
    st_out: &mut *mut SiftEmitStreamState,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let emr = &*em;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
        let use_opt = !emr.legacy_f2
            && !emr.no_opt_streams
            && (emr.ndims_meta > 0 || emr.nrollups_meta > 0 || (emr.hdr.flags & SIFT_SMETA_DSETS) != 0);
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
        ) {
            Ok(p) => p,
            Err(e) => {
                drop(_mcxt);
                return Err(e);
            }
        };
        let s = &mut *raw;
        if !s.opt.is_null() {
            (&mut *s.opt).v2 = emr.opt_stream_v2;
        }
        s.raw_topk = (emr.hdr.flags & SIFT_SMETA_L2_ONLY) != 0 && colz::available(SIFT_CC_ALG_ZSTD);
        let source = out.borrow_source();
        for pool in
            [&mut s.topk_pool, &mut s.mm_pool, &mut s.l2_pool, &mut s.year_pool, &mut s.day_pool, &mut s.excl_pool]
        {
            pool.borrow_source = source;
        }
        drop(_mcxt);
        let res =
            sift_rs_f2a_emit_l0_section(out, s.dir.as_mut_ptr(), &mut s.nsec, em, &mut s.l0_off64).and_then(|()| {
                sift_rs_f2a_emit_begin_section(out, s.dir.as_mut_ptr(), &mut s.nsec, SEC_SCOPE_L1, &mut s.l1_start)
            });
        if let Err(e) = res {
            stream_close(raw);
            return Err(e);
        }
        s.out = OutRef::new(out);
        *st_out = raw;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_emit_stream_shard_begin(
    l1_out: &mut (dyn ScopeOut + 'static),
    wide: bool,
    nrings: u32,
    has_time: bool,
    has_excl: bool,
    pool_limit: u64,
    st_out: &mut *mut SiftEmitStreamState,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let caller = sift_host_current_mcxt();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
        let raw = match emit_stream_alloc_init(
            sift_pg_base::pg::context(caller),
            wide,
            nrings,
            has_time,
            has_excl,
            true,
            false,
            pool_limit,
        ) {
            Ok(p) => p,
            Err(e) => {
                drop(_mcxt);
                return Err(e);
            }
        };
        (&mut *raw).l1_start = l1_out.len();
        (&mut *raw).out = OutRef::new(l1_out);
        drop(_mcxt);
        *st_out = raw;
        Ok(())
    }
}
pub(super) unsafe fn stream_topk_flush_block(s: &mut SiftEmitStreamState) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.mcxt);
        s.topk_dir.push(SiftScopeTopKBlock64C { raw_off: s.topk_raw, stored_off: s.topk_pool.len });
        s.topk_raw += s.topk_blk.len() as u64;
        let st = pack_block_vec(&mut s.topk_blk, false).and_then(|_| s.topk_pool.append(&s.topk_blk));
        s.topk_blk.clear();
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
            return put_ring_as(&mut s.topk_blk, rec, s.wide, s.nrings);
        }
        if !rec.from.is_null() {
            if bytes == 0 {
                return Ok(());
            }
            let fm = &*rec.from;
            let off = scope_ring_offset(&rec.root);
            let mut tmp = vec![0u8; bytes as usize];
            fm.topk.get().read_slice(off, &mut tmp[..bytes as usize])?;
            return ScopeOut::append(&mut s.topk_blk, &tmp);
        }
        if bytes > 0 {
            let sl = sift_pg_base::guard::opt_slice(rec.topk.cast::<u8>(), bytes as usize);
            return ScopeOut::append(&mut s.topk_blk, sl);
        }
        Ok(())
    }
}
