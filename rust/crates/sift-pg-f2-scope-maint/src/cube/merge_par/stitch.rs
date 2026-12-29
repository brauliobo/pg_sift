use super::*;
/* ---- Leader Shard Stitching ---- */
pub(super) struct HandoffBatchCursor<T: Copy + Default> {
    hr: *mut c_void,
    base_off: u64,
    total: u32,
    pos: u32,
    buf_start: u32,
    buf_len: u32,
    buf: Vec<T>,
}
impl<T: Copy + Default> HandoffBatchCursor<T> {
    pub(super) fn new(hr: *mut c_void, base_off: u64, total: u32) -> Self {
        Self {
            hr,
            base_off,
            total,
            pos: 0,
            buf_start: 0,
            buf_len: 0,
            buf: Vec::new(),
        }
    }
    #[inline]
    pub(super) fn pos(&self) -> u32 {
        self.pos
    }
    pub(super) unsafe fn peek(&mut self) -> Result<Option<T>, sift_host::SiftError> {
        if self.pos >= self.total {
            return Ok(None);
        }
        if self.buf_len == 0
            || self.pos < self.buf_start
            || self.pos >= self.buf_start + self.buf_len
        {
            let take = (self.total - self.pos).min(SHARD_DESC_BATCH as u32);
            let need = take as usize;
            if self.buf.len() < need {
                self.buf.resize(need, T::default());
            }
            let esz = size_of::<T>() as u64;
            unsafe {
                sift_f2a_handoff_read(
                    self.hr,
                    self.base_off + u64::from(self.pos) * esz,
                    u64::from(take) * esz,
                    self.buf.as_mut_ptr().cast(),
                )?;
            }
            self.buf_start = self.pos;
            self.buf_len = take;
        }
        Ok(self.buf.get((self.pos - self.buf_start) as usize).copied())
    }
    #[inline]
    pub(super) fn advance(&mut self) {
        self.pos += 1;
    }
    pub(super) unsafe fn next(&mut self) -> Result<Option<T>, sift_host::SiftError> {
        let item = unsafe { self.peek() }?;
        if item.is_some() {
            self.advance();
        }
        Ok(item)
    }
}
pub(super) struct ReusableStringInfo {
    inner: StringInfoDataC,
}
impl ReusableStringInfo {
    pub(super) unsafe fn new(cap: usize) -> Self {
        let data = unsafe { palloc(cap, false).cast::<c_char>() };
        Self {
            inner: StringInfoDataC {
                data,
                len: 0,
                maxlen: cap as i32,
                cursor: 0,
            },
        }
    }
    #[inline]
    pub(super) fn reset(&mut self) {
        self.inner.len = 0;
        self.inner.cursor = 0;
    }
    #[inline]
    pub(super) fn len(&self) -> usize {
        self.inner.len as usize
    }
    #[inline]
    pub(super) fn data_ptr(&self) -> *const c_char {
        self.inner.data.cast_const()
    }
    #[inline]
    pub(super) fn as_mut_ptr(&mut self) -> *mut StringInfoDataC {
        ptr::from_mut(&mut self.inner)
    }
}
impl Drop for ReusableStringInfo {
    fn drop(&mut self) {
        if !self.inner.data.is_null() {
            unsafe { pfree(self.inner.data) };
            self.inner.data = ptr::null_mut();
        }
    }
}
pub(super) unsafe fn for_each_handoff_batch<T: Copy + Default>(
    hr: *mut c_void,
    base_off: u64,
    total: u32,
    buf: &mut [T],
    err: *mut SiftErrBuf,
    mut on_batch: impl FnMut(u32, &mut [T]) -> SiftStatus,
) -> SiftStatus {
    unsafe {
        let esz = size_of::<T>() as u64;
        let (max_b, mut done) = (buf.len() as u32, 0u32);
        while done < total {
            let take = (total - done).min(max_b);
            crate::try_status!(sift_host_check_interrupts(err));
            crate::try_status!(crate::status_of(
                &mut *err,
                sift_f2a_handoff_read(
                    hr,
                    base_off + u64::from(done) * esz,
                    u64::from(take) * esz,
                    buf.as_mut_ptr().cast::<c_void>().cast()
                )
            ));
            crate::try_status!(on_batch(done, &mut buf[..take as usize]));
            done += take;
        }
        SiftStatus::Ok
    }
}
pub(super) unsafe fn stitch_l1_nodes(
    hr: *mut c_void,
    ft: &SiftParShardFooterC,
    st: *mut SiftEmitStreamState,
    info: &SiftEmitStreamStitchC,
    key_ord_base: u32,
    l1_node_base: u32,
    io_buf: &mut [u8],
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        if ft.nnodes == 0 {
            return SiftStatus::Ok;
        }
        let shard_off64 = (ft.flags & SIFT_PAR_SHARD_L1_OFF64) != 0;
        crate::try_status!(crate::status_of(err, sift_f2a_scope_write_pad(info.out)));
        let l1_byte_base = (*info.out).len - info.l1_start;
        crate::try_status!(crate::status_of(
            &mut *err,
            shard_copy_to_write(hr, ft.l1_off, ft.l1_len, info.out, io_buf)
        ));
        let mut nodes = [SiftScopeL1NodeC::default(); SHARD_DESC_BATCH];
        let mut his = [0u32; SHARD_DESC_BATCH];
        for_each_handoff_batch(
            hr,
            ft.l1_desc_off,
            ft.nnodes,
            &mut nodes,
            err,
            |done, batch| {
                let take = batch.len();
                if shard_off64 {
                    crate::try_status!(crate::status_of(
                        &mut *err,
                        sift_f2a_handoff_read(
                            hr,
                            ft.l1_hi_off + u64::from(done) * 4,
                            (take * 4) as u64,
                            his.as_mut_ptr().cast::<c_void>().cast()
                        )
                    ));
                }
                for (i, d_in) in batch.iter().enumerate() {
                    let mut d = *d_in;
                    let local_hi = if shard_off64 { his[i] } else { 0 };
                    let local_at = (u64::from(local_hi) << 32) | u64::from(d.ref_off);
                    let old_base = if (d.flags & SIFT_L1_REL_OFF) != 0 {
                        0
                    } else {
                        d.ref_off
                    };
                    let blen = (sift_block_end(&d) - u64::from(old_base)) as u32;
                    let new_at = l1_byte_base + local_at;
                    d.node_id += l1_node_base;
                    d.key_ordinal += key_ord_base;
                    let (new_hi, need_off64) =
                        crate::f2::cube::emit::sections::relocate_l1_node_wide(
                            &mut d, old_base, new_at, blen,
                        );
                    crate::try_status!(crate::status_of(
                        err,
                        sift_rs_f2a_emit_stream_stitch_l1_desc(st, &d, new_hi, need_off64)
                    ));
                }
                SiftStatus::Ok
            },
        )
    })
}
pub(super) unsafe fn stitch_roots_and_topk(
    hr: *mut c_void,
    ft: &SiftParShardFooterC,
    st: *mut SiftEmitStreamState,
    info: &SiftEmitStreamStitchC,
    l1_node_base: u32,
    mm_byte_base: u64,
    l2_byte_base: u64,
    topk_buf: &mut Vec<u8>,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let csz = size_of::<crate::f2::cube::abi::SiftScopeMonthCellC>() as u64;
        let mut topk_pos = 0u64;
        let mut roots = [SiftScopeL2RootC::default(); SHARD_ROOT_BATCH];
        let mut tlens = [0u32; SHARD_ROOT_BATCH];
        let res = unsafe {
            for_each_handoff_batch(hr, ft.root_off, ft.nkeys, &mut roots, err, |_, batch| {
                let (take, mut batch_topk) = (batch.len(), 0u32);
                for (i, r) in batch.iter().enumerate() {
                    tlens[i] = if (r.flags & SIFT_L2_HAS_TOPK) != 0 {
                        sift_rings_bytes(r, info.nrings, info.wide)
                    } else {
                        0
                    };
                    batch_topk += tlens[i];
                }
                if batch_topk > 0 {
                    if (batch_topk as usize) > topk_buf.len() {
                        topk_buf.resize(batch_topk as usize, 0);
                    }
                    crate::try_status!(crate::status_of(
                        &mut *err,
                        sift_f2a_handoff_read(
                            hr,
                            ft.topk_off + topk_pos,
                            u64::from(batch_topk),
                            topk_buf.as_mut_ptr().cast::<c_void>().cast()
                        )
                    ));
                    topk_pos += u64::from(batch_topk);
                }
                let mut toff = 0usize;
                for (i, r_in) in batch.iter().enumerate().take(take) {
                    let (mut r, mut need_off64) = (*r_in, false);
                    r.l1_first += l1_node_base;
                    if (r.flags & SIFT_L2_HAS_MONTHMAP) != 0 {
                        let local_mm =
                            (((r.reserved1[1] as u32) as u64) << 32) | u64::from(r.monthmap_off);
                        let new_mm = mm_byte_base + local_mm;
                        r.monthmap_off = new_mm as u32;
                        r.reserved1[1] = (r.reserved1[1] & !0xFFFF_FFFF) | (new_mm >> 32);
                        if new_mm > u64::from(u32::MAX) {
                            need_off64 = true;
                        }
                    }
                    if r.all_cube_len > 0 || r.nmonths > 0 {
                        let old_base = if (r.flags & SIFT_L2_REL_OFF) != 0 {
                            0
                        } else {
                            r.all_cube_off
                        };
                        let l2_end = if r.nmonths > 0 {
                            u64::from(r.month_dir_off) + u64::from(r.nmonths) * csz
                        } else {
                            u64::from(old_base) + u64::from(r.all_cube_len)
                        };
                        let l2_blen = (l2_end - u64::from(old_base)) as u32;
                        let new_l2 = l2_byte_base + scope_l2_base(&r);
                        if new_l2 + u64::from(l2_blen) <= u64::from(u32::MAX) {
                            r.flags = (r.flags & !SIFT_L2_REL_OFF) | SIFT_L2_CELL_REL;
                            r.all_cube_off = new_l2 as u32;
                            if r.nmonths > 0 {
                                r.month_dir_off =
                                    (new_l2 + u64::from(r.month_dir_off - old_base)) as u32;
                            }
                            r.reserved1[1] &= 0xFFFF_FFFF;
                        } else {
                            r.flags |= SIFT_L2_REL_OFF | SIFT_L2_CELL_REL;
                            r.all_cube_off = new_l2 as u32;
                            if r.nmonths > 0 {
                                r.month_dir_off -= old_base;
                            }
                            r.reserved1[1] =
                                (r.reserved1[1] & 0xFFFF_FFFF) | ((new_l2 >> 32) << 32);
                            need_off64 = true;
                        }
                    }
                    let tp = if tlens[i] > 0 {
                        topk_buf.as_ptr().add(toff).cast::<c_char>()
                    } else {
                        ptr::null()
                    };
                    crate::try_status!(crate::status_of(
                        &mut *err,
                        sift_rs_f2a_emit_stream_stitch_root(st, &mut r, tp, tlens[i], need_off64)
                    ));
                    toff += tlens[i] as usize;
                }
                SiftStatus::Ok
            })
        };
        crate::try_status!(res);
        if topk_pos != ft.topk_len {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope parallel merge: topk shard length mismatch",
            );
        }
        SiftStatus::Ok
    })
}
pub(super) unsafe fn stitch_descs<T>(
    hr: *mut c_void,
    desc_off: u64,
    n: u32,
    off_at: usize,
    dst_pool: *mut SiftScopePoolC,
    dst_count: *mut u32,
    key_ord_base: u32,
    byte_base: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let elem = size_of::<T>();
        let mut buf = vec![0u8; SHARD_DESC_BATCH * elem];
        let mut done = 0u32;
        while done < n {
            let take = (n - done).min(SHARD_DESC_BATCH as u32);
            sift_pg_base::guard::call_host(|err| sift_host_check_interrupts(err))?;
            let bytes = (take as usize) * elem;
            sift_f2a_handoff_read(
                hr,
                desc_off + u64::from(done) * (elem as u64),
                bytes as u64,
                buf.as_mut_ptr().cast::<c_void>().cast(),
            )?;
            for i in 0..(take as usize) {
                let base = i * elem;
                let ko = u32::from_ne_bytes(buf[base..base + 4].try_into().unwrap_or([0; 4]))
                    .wrapping_add(key_ord_base);
                buf[base..base + 4].copy_from_slice(&ko.to_ne_bytes());
                let bo = u64::from_ne_bytes(
                    buf[base + off_at..base + off_at + 8]
                        .try_into()
                        .unwrap_or([0; 8]),
                )
                .wrapping_add(byte_base);
                buf[base + off_at..base + off_at + 8].copy_from_slice(&bo.to_ne_bytes());
            }
            sift_rs_f2a_scpool_append(
                dst_pool,
                buf.as_ptr().cast::<c_void>().cast(),
                bytes as u64,
            )?;
            done += take;
        }
        *dst_count += n;
        Ok(())
    }
}
pub(super) unsafe fn stitch_excl(
    hr: *mut c_void,
    ft: &SiftParShardFooterC,
    info: &SiftEmitStreamStitchC,
    key_ord_base: u32,
    io_buf: &mut [u8],
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (excl_base, year_base, month_base) =
            ((*info.excl_wr).len, *info.nexcl_years, *info.nexcl_months);
        crate::try_status!(crate::status_of(
            &mut *err,
            shard_copy_to_write(hr, ft.excl_off, ft.excl_len, info.excl_wr, io_buf)
        ));
        if ft.nexcl_keys > 0 {
            let ksz = size_of::<SiftScopeExclKeyC>() as u64;
            let mut keys = [SiftScopeExclKeyC::default(); SHARD_DESC_BATCH];
            let res = for_each_handoff_batch(
                hr,
                ft.excl_key_off,
                ft.nexcl_keys,
                &mut keys,
                err,
                |_, batch| {
                    for k in batch.iter_mut() {
                        k.key_ord += key_ord_base;
                        k.all_off += excl_base;
                        k.year_dir_off += year_base;
                        k.month_dir_off += month_base;
                    }
                    crate::status_of(
                        err,
                        sift_rs_f2a_scpool_append(
                            info.excl_key_pool,
                            batch.as_ptr().cast::<c_void>().cast(),
                            (batch.len() as u64) * ksz,
                        ),
                    )
                },
            );
            crate::try_status!(res);
            *info.nexcl_keys += ft.nexcl_keys;
        }
        crate::try_status!(crate::status_of(
            &mut *err,
            stitch_descs::<SiftScopeYearCellC>(
                hr,
                ft.excl_year_off,
                ft.nexcl_years,
                offset_of!(SiftScopeYearCellC, cube_off),
                info.excl_year_pool.cast::<SiftScopePoolC>(),
                info.nexcl_years,
                key_ord_base,
                excl_base
            )
        ));
        if ft.nexcl_months > 0 {
            let msz = size_of::<SiftScopeExclMonthCellC>() as u64;
            let mut done = 0u32;
            while done < ft.nexcl_months {
                let mut cells = [SiftScopeExclMonthCellC::default(); SHARD_DESC_BATCH];
                let take = (ft.nexcl_months - done).min(SHARD_DESC_BATCH as u32);
                crate::try_status!(sift_host_check_interrupts(err));
                crate::try_status!(crate::status_of(
                    &mut *err,
                    sift_f2a_handoff_read(
                        hr,
                        ft.excl_month_off + u64::from(done) * msz,
                        u64::from(take) * msz,
                        cells.as_mut_ptr().cast::<c_void>().cast()
                    )
                ));
                for c in cells.iter_mut().take(take as usize) {
                    c.cube_off += excl_base;
                }
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_scpool_append(
                        info.excl_month_pool,
                        cells.as_ptr().cast::<c_void>().cast(),
                        u64::from(take) * msz
                    )
                ));
                done += take;
            }
            *info.nexcl_months += ft.nexcl_months;
        }
        crate::status_of(
            &mut *err,
            stitch_descs::<SiftScopeDayBlockEntryC>(
                hr,
                ft.excl_db_off,
                ft.nexcl_dbs,
                offset_of!(SiftScopeDayBlockEntryC, off),
                info.excl_db_pool.cast::<SiftScopePoolC>(),
                info.nexcl_dbs,
                key_ord_base,
                excl_base,
            ),
        )
    })
}
pub(super) unsafe fn rebind_one_cube(
    lr_sec: *const SiftScopeSectionC,
    off: u64,
    len: u32,
    dst: *mut crate::cube::abi::SiftScopeWriteC,
    opt: *mut SiftOptWritersC,
    len_out: &mut u32,
    scratch: &mut ReusableStringInfo,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *len_out = 0;
        if len == 0 {
            return Ok(());
        }
        scratch.reset();
        sift_rs_f2a_opt_rebind_cube(
            scratch.as_mut_ptr().cast(),
            ptr::null(),
            lr_sec,
            off,
            len,
            opt,
        )?;
        let out_len = scratch.len() as u32;
        if out_len > 0 {
            sift_f2a_scope_write(dst, scratch.data_ptr().cast(), u64::from(out_len))?;
        }
        *len_out = out_len;
        Ok(())
    }
}
pub(super) unsafe fn rebind_l2_root(
    lr_sec: *const SiftScopeSectionC,
    l2_sec_off: u64,
    r: &mut SiftScopeL2RootC,
    l2_wr: *mut crate::cube::abi::SiftScopeWriteC,
    opt: *mut SiftOptWritersC,
    need_off64: &mut bool,
    scratch: &mut ReusableStringInfo,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let src_lo = l2_sec_off + scope_l2_base(r);
        let base = if (r.flags & SIFT_L2_REL_OFF) != 0 {
            src_lo
        } else {
            l2_sec_off
        };
        let cbase = if (r.flags & (SIFT_L2_REL_OFF | SIFT_L2_CELL_REL)) != 0 {
            src_lo
        } else {
            l2_sec_off
        };
        let orig_all_abs = if (r.flags & SIFT_L2_REL_OFF) != 0 {
            src_lo
        } else {
            l2_sec_off + u64::from(r.all_cube_off)
        };
        let orig_all_len = r.all_cube_len;
        scratch.reset();
        if orig_all_len > 0 {
            sift_rs_f2a_opt_rebind_cube(
                scratch.as_mut_ptr().cast(),
                ptr::null(),
                lr_sec,
                orig_all_abs,
                orig_all_len,
                opt,
            )?;
        }
        r.all_cube_len = scratch.len() as u32;
        let mut mdir_rel = 0u32;
        if r.nmonths > 0 {
            sift_rs_f2a_opt_rebind_months(
                ptr::null(),
                lr_sec,
                base + u64::from(r.month_dir_off),
                u32::from(r.nmonths),
                cbase,
                orig_all_abs,
                orig_all_len,
                0,
                r.all_cube_len,
                opt,
                scratch.as_mut_ptr().cast(),
                &mut mdir_rel,
            )?;
        }
        sift_f2a_scope_write_pad(l2_wr)?;
        let new_l2 = (*l2_wr).len;
        let blk_len = scratch.len() as u64;
        sift_f2a_scope_write(l2_wr, scratch.data_ptr().cast(), blk_len)?;
        if new_l2 + blk_len <= u64::from(u32::MAX) {
            r.flags = (r.flags & !SIFT_L2_REL_OFF) | SIFT_L2_CELL_REL;
            r.all_cube_off = new_l2 as u32;
            r.month_dir_off = if r.nmonths > 0 {
                (new_l2 + u64::from(mdir_rel)) as u32
            } else {
                0
            };
            r.reserved1[1] &= 0xFFFF_FFFF;
        } else {
            r.flags |= SIFT_L2_REL_OFF | SIFT_L2_CELL_REL;
            r.all_cube_off = new_l2 as u32;
            r.month_dir_off = if r.nmonths > 0 { mdir_rel } else { 0 };
            r.reserved1[1] = (r.reserved1[1] & 0xFFFF_FFFF) | ((new_l2 >> 32) << 32);
            *need_off64 = true;
        }
        Ok(())
    }
}
pub(super) struct OptCellCursor {
    pub(super) cur: HandoffBatchCursor<SiftScopeYearCellC>,
    pub(super) hr_sec: *const SiftScopeSectionC,
    pub(super) data_off: u64,
    pub(super) dst_wr: *mut crate::cube::abi::SiftScopeWriteC,
    pub(super) dst_pool: *mut SiftScopePoolC,
    pub(super) dst_cnt: *mut u32,
    pub(super) opt: *mut SiftOptWritersC,
}
pub(super) unsafe fn opt_drain_year_cells(
    c: &mut OptCellCursor,
    key_ord_base: u32,
    want_k: u32,
    end_pos: u32,
    by_key: bool,
    scratch: &mut ReusableStringInfo,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ysz = size_of::<SiftScopeYearCellC>() as u64;
        while let Some(mut cell) = c.cur.peek()? {
            if !by_key && c.cur.pos() >= end_pos {
                break;
            }
            if by_key && cell.key_ord != want_k {
                break;
            }
            let orig_off = cell.cube_off;
            cell.key_ord += key_ord_base;
            cell.cube_off = (*c.dst_wr).len;
            rebind_one_cube(
                c.hr_sec,
                c.data_off + orig_off,
                cell.cube_len,
                c.dst_wr,
                c.opt,
                &mut cell.cube_len,
                scratch,
            )?;
            sift_rs_f2a_scpool_append(c.dst_pool, ptr::from_ref(&cell).cast(), ysz)?;
            *c.dst_cnt += 1;
            c.cur.advance();
        }
        Ok(())
    }
}
