use super::init::stream_topk_flush_block;
use super::topk::{finish_topk_section, stream_record_root};
use super::*;
pub(super) unsafe fn begin_sec(
    s: &mut SiftEmitStreamState,
    tag: u16,
) -> Result<u64, sift_host::SiftError> {
    let mut start = 0u64;
    unsafe {
        sift_rs_f2a_emit_begin_section(s.out, s.dir.as_mut_ptr(), &mut s.nsec, tag, &mut start)
    }?;
    Ok(start)
}
unsafe fn write_sec_footer(
    out: &mut SiftScopeWriteC,
    cnt: u32,
    flags: u32,
    pool: u64,
) -> Result<(), sift_host::SiftError> {
    let f: [u32; 2] = [cnt, flags];
    unsafe { crate::f2::cube::write_pod_st(out, &f) }?;
    unsafe { crate::f2::cube::write_pod_st(out, &pool) }
}
unsafe fn stream_pool_and_pad(
    out: &mut SiftScopeWriteC,
    p: *mut SiftScopePoolC,
    flag: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { stream_and_close_pool(out, p, flag) }?;
    unsafe { sift_f2a_scope_write_pad(out) }
}
unsafe fn finish_excl_section(s: &mut SiftEmitStreamState) -> Result<(), sift_host::SiftError> {
    let out = s.out;
    let start = match unsafe { begin_sec(s, SEC_SCOPE_EXCL) } {
        Ok(v) => v,
        Err(e) => return Err(e),
    };
    unsafe { stream_pool_and_pad(&mut *out, &mut s.excl_pool, &mut s.has_excl_pool) }?;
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
        *off_slot = unsafe { crate::cube::abi::sift_f2a_write_len(out) } - start;
        unsafe { stream_pool_and_pad(&mut *out, pool, &mut *flag) }?;
    }
    unsafe { crate::f2::cube::write_pod_st(out, &ft) }?;
    unsafe { sift_emit_end_section(out, s.dir.as_mut_ptr(), &mut s.nsec, start) };
    Ok(())
}
unsafe fn finish_desc_section(
    out: &mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    tag: u16,
    pay: *mut SiftScopePoolC,
    has_pay: &mut bool,
    desc: *mut SiftScopePoolC,
    has_desc: &mut bool,
    cnt: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut start = 0u64;
        sift_rs_f2a_emit_begin_section(out, dir, nsec, tag, &mut start)?;
        stream_pool_and_pad(out, pay, has_pay)?;
        let pool = crate::cube::abi::sift_f2a_write_len(out) - start;
        stream_and_close_pool(out, desc, has_desc)?;
        write_sec_footer(out, cnt, 0, pool)?;
        sift_emit_end_section(out, dir, nsec, start);
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_emit_stream_finish(
    st: *mut SiftEmitStreamState,
    em: *mut SiftEmitC,
) -> Result<(), sift_host::SiftError> {
    let (s, emr) = unsafe { (&mut *st, &*em) };
    let out = s.out;
    let mut hdr = emr.hdr;
    if s.in_key {
        return Err(crate::err_of(
            SiftStatus::ErrInvariant,
            "scope emit stream: unfinished key at stream finish",
        ));
    }
    let hdr_rings = sift_hdr_rings(&hdr);
    if s.wide != (hdr.total_granules > u64::from(SIFT_TOPK_COMPACT_GRANS))
        || s.nrings != hdr_rings
        || s.has_time != (hdr.time_leaf >= 0)
        || s.has_excl != ((hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0)
    {
        return Err(crate::err_of(
            SiftStatus::ErrInvariant,
            "scope emit stream: header mismatch between begin and finish",
        ));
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
    unsafe { s.free_tmp_arrays() };
    let pool_l1 = unsafe { crate::cube::abi::sift_f2a_write_len(out) } - s.l1_start;
    unsafe { sift_f2a_scope_write_pad(out) }?;
    unsafe { stream_and_close_pool(&mut *out, &mut s.l1_desc_pool, &mut s.has_l1_desc_pool) }?;
    if s.l1_off64 {
        unsafe { stream_and_close_pool(&mut *out, &mut s.l1_hi_pool, &mut s.has_l1_hi_pool) }?;
    } else if s.has_l1_hi_pool {
        s.has_l1_hi_pool = false;
        unsafe { sift_scpool_close(&mut s.l1_hi_pool) };
    }
    unsafe {
        write_sec_footer(
            &mut *out,
            s.nnodes,
            if s.l1_off64 { SIFT_SEC_FOOTER_OFF64 } else { 0 },
            pool_l1,
        )
    }?;
    unsafe { sift_emit_end_section(out, s.dir.as_mut_ptr(), &mut s.nsec, s.l1_start) };
    unsafe { finish_topk_section(s) }?;
    let start = match unsafe { begin_sec(s, SEC_SCOPE_MONTHMAP) } {
        Ok(v) => v,
        Err(e) => return Err(e),
    };
    unsafe { stream_and_close_pool(&mut *out, &mut s.mm_pool, &mut s.has_mm_pool) }?;
    unsafe { sift_emit_end_section(out, s.dir.as_mut_ptr(), &mut s.nsec, start) };
    let start = match unsafe { begin_sec(s, SEC_SCOPE_L2) } {
        Ok(v) => v,
        Err(e) => return Err(e),
    };
    unsafe { stream_and_close_pool(&mut *out, &mut s.l2_pool, &mut s.has_l2_pool) }?;
    let pool_l2 = unsafe { crate::cube::abi::sift_f2a_write_len(out) } - start;
    unsafe { sift_f2a_scope_write_pad(out) }?;
    unsafe { stream_and_close_pool(&mut *out, &mut s.root_pool, &mut s.has_root_pool) }?;
    unsafe { write_sec_footer(&mut *out, s.nkeys, 0, pool_l2) }?;
    unsafe { sift_emit_end_section(out, s.dir.as_mut_ptr(), &mut s.nsec, start) };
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
            unsafe {
                finish_desc_section(
                    &mut *out,
                    s.dir.as_mut_ptr(),
                    &mut s.nsec,
                    tag,
                    pay,
                    &mut *has_pay,
                    desc,
                    &mut *has_desc,
                    cnt,
                )
            }?;
        }
    }
    if s.has_excl {
        unsafe { finish_excl_section(s) }?;
    }
    unsafe {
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
            &s.l1_dayindex,
        )
    }?;
    unsafe { stream_close(st, false) };
    Ok(())
}
pub unsafe fn sift_emit_stream_abort(st: *mut SiftEmitStreamState) {
    unsafe { stream_close(st, true) };
}
unsafe fn dump_shard_pool(
    out: &mut SiftScopeWriteC,
    p: *mut SiftScopePoolC,
    flag: &mut bool,
    off: &mut u64,
    len: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *off = crate::cube::abi::sift_f2a_write_len(out);
        let res = stream_and_close_pool(out, p, flag);
        if res.is_ok() {
            *len = crate::cube::abi::sift_f2a_write_len(out) - *off;
        }
        res
    }
}
pub unsafe fn sift_rs_f2a_emit_stream_shard_finish(
    st: *mut SiftEmitStreamState,
    out: *mut SiftScopeWriteC,
    ft: *mut SiftParShardFooterC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (s, ftr) = (&mut *st, &mut *ft);
        if !s.shard_mode || s.in_key {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "scope emit stream: invalid shard finish state",
            ));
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
            l1_len: crate::cube::abi::sift_f2a_write_len(out) - s.l1_start,
            ..SiftParShardFooterC::default()
        };
        s.free_tmp_arrays();
        let dump_list = |items: &mut [(*mut SiftScopePoolC, *mut bool, &mut u64, &mut u64)]|
         -> Result<(), sift_host::SiftError> {
            for (pool, flag, off, len) in items.iter_mut() {
                dump_shard_pool(&mut *out, *pool, &mut **flag, off, len)?;
            }
            Ok(())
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
                sift_scpool_close(&mut s.l1_hi_pool);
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
            res = sift_f2a_scope_write(out, ft.cast(), size_of::<SiftParShardFooterC>() as u64);
        }
        res?;
        stream_close(st, false);
        Ok(())
    }
}
pub unsafe fn sift_emit_stream_stitch_info(
    st: *mut SiftEmitStreamState,
    info: *mut SiftEmitStreamStitchC,
) {
    unsafe {
        let s = &mut *st;
        *info = SiftEmitStreamStitchC {
            out: s.out,
            l1_start: s.l1_start,
            wide: s.wide,
            pad0: [0; 3],
            nrings: s.nrings,
            has_time: s.has_time,
            has_excl: s.has_excl,
            pad1: [0; 6],
            mm_wr: ptr::from_mut(&mut s.mm_wr),
            l2_wr: ptr::from_mut(&mut s.l2_wr),
            year_wr: ptr::from_mut(&mut s.year_wr),
            year_desc_pool: ptr::from_mut(&mut s.year_desc_pool).cast(),
            nyears: &mut s.nyears,
            day_wr: ptr::from_mut(&mut s.day_wr),
            day_desc_pool: ptr::from_mut(&mut s.day_desc_pool).cast(),
            ndays: &mut s.ndays,
            excl_wr: ptr::from_mut(&mut s.excl_wr),
            excl_key_pool: ptr::from_mut(&mut s.excl_key_pool),
            excl_year_pool: ptr::from_mut(&mut s.excl_year_pool).cast(),
            excl_month_pool: ptr::from_mut(&mut s.excl_month_pool),
            excl_db_pool: ptr::from_mut(&mut s.excl_db_pool).cast(),
            nexcl_keys: &mut s.nexcl_keys,
            nexcl_years: &mut s.nexcl_years,
            nexcl_months: &mut s.nexcl_months,
            nexcl_dbs: &mut s.nexcl_dbs,
            nkeys: &mut s.nkeys,
            nnodes: &mut s.nnodes,
        };
    }
}
pub unsafe fn sift_rs_f2a_emit_stream_stitch_root(
    st: *mut SiftEmitStreamState,
    root: *mut SiftScopeL2RootC,
    topk_bytes: *const c_char,
    topk_len: u32,
    need_off64: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (s, rr) = (&mut *st, &mut *root);
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.mcxt);
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        if !s.raw_topk && s.topk_blk_keys == SIFT_SCOPE_KEY_BLOCK {
            status = stream_topk_flush_block(s);
        }
        if status.is_ok() && (rr.flags & SIFT_L2_HAS_TOPK) != 0 {
            let off = if s.raw_topk {
                s.topk_wr.len
            } else {
                s.topk_raw + (s.topk_blk.len as u64)
            };
            if s.raw_topk {
                status = sift_f2a_scope_write(
                    ptr::from_mut(&mut s.topk_wr),
                    topk_bytes.cast(),
                    u64::from(topk_len),
                );
            } else if topk_len > 0 {
                let sl = sift_pg_base::guard::opt_slice(topk_bytes.cast::<u8>(), topk_len as usize);
                status = si_append(ptr::from_mut(&mut s.topk_blk).cast(), sl);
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
            status = stream_record_root(s, rr);
        }
        drop(_mcxt);
        status
    }
}
pub unsafe fn sift_key_rec_free(rec: *mut SiftKeyRecC, free_node_blocks: bool) {
    unsafe {
        let rr = &mut *rec;
        if !rr.nodes.is_null() {
            if free_node_blocks {
                for node in sift_pg_base::guard::opt_slice(rr.nodes, rr.nnodes as usize) {
                    let blk = node.block;
                    pfree(blk.cast_mut());
                }
            }
            pfree(rr.nodes);
        }
        if rr.from.is_null() {
            pfree(rr.topk);
            pfree(rr.monthmap.cast_mut());
            pfree(rr.l2block.cast_mut());
        }
        if !rr.l2_years.is_null() {
            sift_syear_free(rr.l2_years);
            pfree(rr.l2_years);
        }
        if !rr.l2_days.is_null() {
            sift_sday_free(rr.l2_days);
            pfree(rr.l2_days);
        }
        key_excl_free(&mut rr.excl);
        *rec = sift_pg_base::zero::FromZeros::new_zeroed();
    }
}
