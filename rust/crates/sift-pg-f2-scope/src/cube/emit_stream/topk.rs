use super::init::{stream_pack_topk_block, stream_topk_append_raw, stream_topk_flush_block};
use super::*;

unsafe fn stream_topk_key(
    s: &mut SiftEmitStreamState,
    rec: &SiftKeyRecC,
    out_root: &mut SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let old = sift_f2a_mcxt_switch(s.mcxt);
        let mut status = SiftStatus::Ok;
        if s.shard_mode || s.raw_topk {
            if (rec.root.flags & SIFT_L2_HAS_TOPK) != 0 {
                let off = s.topk_wr.len;
                let bytes = sift_rings_bytes(&rec.root, s.nrings, s.wide);
                if !rec.from.is_null() && rec.topk_wide == s.wide {
                    let fm = &*rec.from;
                    status = sift_rs_f2a_scope_stream_range(
                        &mut s.topk_wr,
                        &fm.topk,
                        scope_ring_offset(&rec.root),
                        u64::from(bytes),
                        err,
                    );
                } else {
                    s.topk_blk.len = 0;
                    s.topk_blk.cursor = 0;
                    status = stream_topk_append_raw(s, rec, bytes, err);
                    if status.is_ok() {
                        status = sift_f2a_scope_write(
                            ptr::from_mut(&mut s.topk_wr),
                            s.topk_blk.data.cast::<c_void>(),
                            s.topk_blk.len as u64,
                            err,
                        );
                    }
                }
                out_root.topk_off = off as u32;
                out_root.reserved0 = (off >> 32) as u32;
            }
            sift_f2a_mcxt_switch(old);
            return status;
        }

        if s.topk_blk_keys == SIFT_SCOPE_KEY_BLOCK {
            status = stream_topk_flush_block(s, err);
        }
        if status.is_ok() && (rec.root.flags & SIFT_L2_HAS_TOPK) != 0 {
            let off = s.topk_raw + (s.topk_blk.len as u64);
            let bytes = sift_rings_bytes(&rec.root, s.nrings, s.wide);
            status = stream_topk_append_raw(s, rec, bytes, err);
            out_root.topk_off = off as u32;
            out_root.reserved0 = (off >> 32) as u32;
        }
        s.topk_blk_keys += 1;
        sift_f2a_mcxt_switch(old);
        status
    }
}

unsafe fn ensure_l1_hi_pool(
    s: &mut SiftEmitStreamState,
    mut zeros_before: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if s.has_l1_hi_pool {
            return SiftStatus::Ok;
        }
        crate::try_status!(init_pool(
            &mut s.l1_hi_pool,
            None,
            &mut s.has_l1_hi_pool,
            s.mcxt,
            s.desc_limit,
            err,
        ));
        if !s.pool_budget.is_null() {
            sift_scpool_attach_budget(&mut s.l1_hi_pool, s.pool_budget);
        }
        let zbuf = [0u32; 256];
        while zeros_before > 0 {
            let n = zeros_before.min(zbuf.len() as u32);
            crate::try_status!(sift_rs_f2a_scpool_append(
                &mut s.l1_hi_pool,
                zbuf.as_ptr().cast::<c_void>(),
                u64::from(n) * 4,
                err,
            ));
            zeros_before -= n;
        }
        SiftStatus::Ok
    }
}

/// FFI entrypoint for `sift_emit_stream_key_begin`.
///
/// # Safety
/// `st` must be valid.
pub unsafe fn sift_rs_f2a_emit_stream_key_begin(
    st: *mut SiftEmitStreamState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `st` is valid.
    let s = unsafe { &mut *st };
    if s.in_key {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope emit stream: nested key_begin",
        );
    }
    s.in_key = true;
    s.key_l1_first = s.nnodes;
    s.key_l1_count = 0;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_emit_stream_stitch_l1_desc`.
///
/// # Safety
/// `st` and `d` must be valid.
pub unsafe fn sift_rs_f2a_emit_stream_stitch_l1_desc(
    st: *mut SiftEmitStreamState,
    d: *const SiftScopeL1NodeC,
    hi: u32,
    need_off64: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &mut *st;
        crate::try_status!(sift_rs_f2a_scpool_append(
            &mut s.l1_desc_pool,
            d.cast::<c_void>(),
            size_of::<SiftScopeL1NodeC>() as u64,
            err,
        ));
        if need_off64 {
            s.l1_off64 = true;
        }
        if s.l1_off64 {
            if !s.has_l1_hi_pool {
                crate::try_status!(ensure_l1_hi_pool(s, s.nnodes, err));
            }
            crate::try_status!(sift_rs_f2a_scpool_append(
                &mut s.l1_hi_pool,
                ptr::from_ref(&hi).cast::<c_void>(),
                4,
                err,
            ));
        }
        s.nnodes += 1;
        SiftStatus::Ok
    }
}

/// FFI entrypoint for `sift_emit_stream_l1_node`.
///
/// # Safety
/// `st` and `nr` must be valid.
pub unsafe fn sift_rs_f2a_emit_stream_l1_node(
    st: *mut SiftEmitStreamState,
    nr: *const SiftKeyNodeRecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &mut *st;
        if !s.in_key {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope emit stream: l1_node without key_begin",
            );
        }
        let mut d = SiftScopeL1NodeC::default();
        let mut hi = 0u32;
        crate::try_status!(sift_rs_f2a_emit_l1_node(
            s.out,
            s.l1_start,
            s.nnodes,
            s.nkeys,
            nr,
            &mut d,
            &mut hi,
            &mut s.l1_off64,
            err,
        ));
        crate::try_status!(sift_rs_f2a_emit_stream_stitch_l1_desc(
            st, &d, hi, s.l1_off64, err
        ));
        s.key_l1_count += 1;
        if (s.key_l1_count & 15) == 0 || s.key_l1_count == 1 {
            s.sample_peak();
        }
        SiftStatus::Ok
    }
}

pub(super) unsafe fn stream_record_root(
    s: &mut SiftEmitStreamState,
    root: &SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let key_ord = s.nkeys;
    // SAFETY: appends root descriptor to `s.root_pool`.
    crate::try_status!(unsafe {
        sift_rs_f2a_scpool_append(
            &mut s.root_pool,
            ptr::from_ref(root).cast::<c_void>(),
            size_of::<SiftScopeL2RootC>() as u64,
            err,
        )
    });
    s.nkeys += 1;
    if !s.shard_mode && key_ord.is_multiple_of(SIFT_SCOPE_KEY_BLOCK) {
        s.keydir.push(root.scope_key);
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_emit_stream_key_finish`.
///
/// # Safety
/// `st` and `rec` must be valid.
pub unsafe fn sift_rs_f2a_emit_stream_key_finish(
    st: *mut SiftEmitStreamState,
    rec: *mut SiftKeyRecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (s, rr) = (&mut *st, &*rec);
        if !s.in_key {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope emit stream: key_finish without key_begin",
            );
        }
        let key_ord = s.nkeys;
        let mut root = rr.root;
        s.in_key = false;
        root.l1_first = s.key_l1_first;
        root.l1_count = s.key_l1_count;

        // 1. TOPK
        crate::try_status!(stream_topk_key(s, rr, &mut root, err));

        // 2. MONTHMAP
        if (rr.root.flags & SIFT_L2_HAS_MONTHMAP) != 0 {
            let off = s.mm_wr.len;
            if !rr.from.is_null() {
                let fm = &*rr.from;
                let src_off = scope_monthmap_offset(fm, &rr.root);
                let copy_len =
                    align8_u64(u64::from(rr.root.monthmap_len)).min(fm.monthmap.len - src_off);
                crate::try_status!(sift_rs_f2a_scope_stream_range(
                    &mut s.mm_wr,
                    &fm.monthmap,
                    src_off,
                    copy_len,
                    err
                ));
            } else {
                crate::try_status!(sift_f2a_scope_write(
                    ptr::from_mut(&mut s.mm_wr),
                    rr.monthmap.cast::<c_void>(),
                    u64::from(rr.root.monthmap_len),
                    err,
                ));
            }
            root.monthmap_off = off as u32;
            root.reserved1[1] = (root.reserved1[1] & !0xFFFF_FFFF) | (off >> 32);
            if off > u64::from(u32::MAX) {
                s.off64 = true;
            }
            crate::try_status!(sift_f2a_scope_write_pad(ptr::from_mut(&mut s.mm_wr), err));
        }

        // 3. L2
        crate::try_status!(sift_rs_f2a_emit_l2_root(
            &mut s.l2_wr,
            0,
            rec,
            &mut root,
            &mut s.off64,
            s.opt,
            err
        ));

        // 4 & 5. YEARS & DAYBLOCKS
        let append_desc = |pool: &mut SiftScopePoolC,
                           ptr_raw: *const c_void,
                           n: u32,
                           rec_sz: usize,
                           total: &mut u32|
         -> SiftStatus {
            if n == 0 {
                return SiftStatus::Ok;
            }
            let r = sift_rs_f2a_scpool_append(pool, ptr_raw, u64::from(n) * (rec_sz as u64), err);
            if r.is_ok() {
                *total += n;
            }
            r
        };
        if s.has_time {
            let mut ny = 0u32;
            let mut res = sift_rs_f2a_emit_years_key(
                key_ord,
                rec,
                ptr::from_mut(&mut s.year_wr),
                0,
                &mut s.tmp_years,
                &mut ny,
                &mut s.cap_tmp_years,
                s.mcxt,
                s.opt,
                err,
            );
            if res.is_ok() {
                res = append_desc(
                    &mut s.year_desc_pool,
                    s.tmp_years.cast::<c_void>(),
                    ny,
                    size_of::<SiftScopeYearCellC>(),
                    &mut s.nyears,
                );
            }
            let mut nd = 0u32;
            if res.is_ok() {
                res = sift_rs_f2a_emit_dayblocks_key(
                    key_ord,
                    rec,
                    ptr::from_mut(&mut s.day_wr),
                    0,
                    &mut s.tmp_days,
                    &mut nd,
                    &mut s.cap_tmp_days,
                    s.mcxt,
                    err,
                );
            }
            if res.is_ok() {
                res = append_desc(
                    &mut s.day_desc_pool,
                    s.tmp_days.cast::<c_void>(),
                    nd,
                    size_of::<SiftScopeDayBlockEntryC>(),
                    &mut s.ndays,
                );
            }
            crate::try_status!(res);
        }

        // 6. EXCL
        if s.has_excl {
            let (mut nk, mut ny, mut nm, mut ndb) = (0u32, 0u32, 0u32, 0u32);
            crate::try_status!(sift_rs_f2a_emit_excl_key(
                key_ord,
                rec,
                ptr::from_mut(&mut s.excl_wr),
                0,
                &mut s.tmp_ekeys,
                &mut nk,
                &mut s.cap_tmp_ekeys,
                &mut s.tmp_eyears,
                &mut ny,
                &mut s.cap_tmp_eyears,
                &mut s.tmp_emonths,
                &mut nm,
                &mut s.cap_tmp_emonths,
                &mut s.tmp_edbs,
                &mut ndb,
                &mut s.cap_tmp_edbs,
                s.mcxt,
                s.opt,
                err,
            ));
            for i in 0..nk {
                (*s.tmp_ekeys.add(i as usize)).year_dir_off += s.nexcl_years;
                (*s.tmp_ekeys.add(i as usize)).month_dir_off += s.nexcl_months;
            }
            macro_rules! push_excl {
            ($(($pool:ident, $tmp:ident, $cnt:expr, $ty:ty, $tot:ident)),+ $(,)?) => {
                $(
                    crate::try_status!(append_desc(
                        &mut s.$pool,
                        s.$tmp.cast(),
                        $cnt,
                        size_of::<$ty>(),
                        &mut s.$tot,
                    ));
                )+
            };
        }
            push_excl!(
                (excl_key_pool, tmp_ekeys, nk, SiftScopeExclKeyC, nexcl_keys),
                (
                    excl_year_pool,
                    tmp_eyears,
                    ny,
                    SiftScopeYearCellC,
                    nexcl_years
                ),
                (
                    excl_month_pool,
                    tmp_emonths,
                    nm,
                    SiftScopeExclMonthCellC,
                    nexcl_months
                ),
                (
                    excl_db_pool,
                    tmp_edbs,
                    ndb,
                    SiftScopeDayBlockEntryC,
                    nexcl_dbs
                ),
            );
        }

        // 7. Record finalized root
        crate::try_status!(stream_record_root(s, &root, err));
        if s.sharing_room {
            stream_share_room(s);
        }
        if (key_ord & 63) == 0 {
            s.sample_peak();
        }
        SiftStatus::Ok
    }
}

pub(super) unsafe fn finish_topk_section(
    s: &mut SiftEmitStreamState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let out = s.out;
        let start = match super::finish::begin_sec(s, SEC_SCOPE_TOPK, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let flags: u32;
        if s.raw_topk {
            crate::try_status!(stream_and_close_pool(
                out,
                &mut s.topk_pool,
                &mut s.has_topk_pool,
                err
            ));
            flags = 0;
        } else if s.topk_dir.is_empty() {
            let mut packed = false;
            crate::try_status!(stream_pack_topk_block(
                &mut s.topk_blk,
                0,
                true,
                &mut packed,
                err
            ));
            flags = if packed { SIFT_SEC_LZ4 } else { 0 };
            crate::try_status!(sift_f2a_scope_write(
                out,
                s.topk_blk.data.cast::<c_void>(),
                s.topk_blk.len as u64,
                err,
            ));
            if s.has_topk_pool {
                s.has_topk_pool = false;
                sift_scpool_close(&mut s.topk_pool);
            }
        } else {
            if s.topk_blk_keys > 0 {
                crate::try_status!(stream_topk_flush_block(s, err));
            }
            let stored_end = s.topk_pool.len;
            s.topk_dir.push(SiftScopeTopKBlock64C {
                raw_off: s.topk_raw,
                stored_off: stored_end,
            });
            crate::try_status!(stream_and_close_pool(
                out,
                &mut s.topk_pool,
                &mut s.has_topk_pool,
                err
            ));
            if s.topk_raw <= u64::from(u32::MAX) && stored_end <= u64::from(u32::MAX) {
                let small: Vec<SiftScopeTopKBlockC> = s
                    .topk_dir
                    .iter()
                    .map(|b| SiftScopeTopKBlockC {
                        raw_off: b.raw_off as u32,
                        stored_off: b.stored_off as u32,
                    })
                    .collect();
                crate::try_status!(sift_f2a_scope_write(
                    out,
                    small.as_ptr().cast::<c_void>(),
                    (small.len() * size_of::<SiftScopeTopKBlockC>()) as u64,
                    err,
                ));
                flags = SIFT_SEC_TOPK_BLOCKS;
            } else {
                crate::try_status!(sift_f2a_scope_write(
                    out,
                    s.topk_dir.as_ptr().cast::<c_void>(),
                    (s.topk_dir.len() * size_of::<SiftScopeTopKBlock64C>()) as u64,
                    err,
                ));
                flags = SIFT_SEC_TOPK_BLOCKS64;
            }
        }
        s.dir[s.nsec as usize].flags = flags as u16;

        sift_emit_end_section(out, s.dir.as_mut_ptr(), &mut s.nsec, start);
        pfree(s.topk_blk.data);

        s.topk_blk = StringInfoDataC::default();
        s.topk_dir.clear();
        SiftStatus::Ok
    }
}
