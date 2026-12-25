use super::*;

/* ---- Leader Shard Stitching ---- */

pub(super) unsafe fn handoff_read_pod<T: Default>(
    hr: *mut c_void,
    off: u64,
    err: *mut SiftErrBuf,
) -> Result<T, SiftStatus> {
    let mut v = T::default();
    // SAFETY: reads one POD `T` from handoff reader.
    let st = unsafe {
        sift_f2a_handoff_read(
            hr,
            off,
            size_of::<T>() as u64,
            ptr::from_mut(&mut v).cast::<c_void>(),
            err,
        )
    };
    if st.is_ok() { Ok(v) } else { Err(st) }
}

pub(super) unsafe fn for_each_handoff_batch<T: Copy + Default>(
    hr: *mut c_void,
    base_off: u64,
    total: u32,
    buf: &mut [T],
    err: *mut SiftErrBuf,
    mut on_batch: impl FnMut(u32, &mut [T]) -> SiftStatus,
) -> SiftStatus {
    let esz = size_of::<T>() as u64;
    let max_b = buf.len() as u32;
    let mut done = 0u32;
    while done < total {
        let take = (total - done).min(max_b);
        // SAFETY: checks interrupts.
        crate::try_status!(unsafe { sift_host_check_interrupts(err) });
        // SAFETY: reads batch of `take` elements from handoff reader.
        crate::try_status!(unsafe {
            sift_f2a_handoff_read(
                hr,
                base_off + u64::from(done) * esz,
                u64::from(take) * esz,
                buf.as_mut_ptr().cast::<c_void>(),
                err,
            )
        });
        crate::try_status!(on_batch(done, &mut buf[..take as usize]));
        done += take;
    }
    SiftStatus::Ok
}

pub(super) unsafe fn stitch_l1_nodes(
    hr: *mut c_void,
    ft: &SiftParShardFooterC,
    st: *mut SiftEmitStreamState,
    info: &SiftEmitStreamStitchC,
    key_ord_base: u32,
    l1_node_base: u32,
    io_buf: &mut [u8],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if ft.nnodes == 0 {
        return SiftStatus::Ok;
    }
    let shard_off64 = (ft.flags & SIFT_PAR_SHARD_L1_OFF64) != 0;
    // SAFETY: pads output and computes L1 byte base.
    crate::try_status!(unsafe { sift_f2a_scope_write_pad(info.out, err) });
    // SAFETY: reads `info.out->len`.
    let l1_byte_base = unsafe { (*info.out.cast::<SiftScopeWriteC>()).len } - info.l1_start;

    // SAFETY: copies L1 payload bytes.
    crate::try_status!(unsafe {
        shard_copy_to_write(hr, ft.l1_off, ft.l1_len, info.out, io_buf, err)
    });
    let mut nodes = [SiftScopeL1NodeC::default(); SHARD_DESC_BATCH];
    let mut his = [0u32; SHARD_DESC_BATCH];
    // SAFETY: streams and relocates L1 descriptors in batches.
    unsafe {
        for_each_handoff_batch(
            hr,
            ft.l1_desc_off,
            ft.nnodes,
            &mut nodes,
            err,
            |done, batch| {
                let take = batch.len();
                if shard_off64 {
                    // SAFETY: reads batch of high 32-bit offsets.
                    crate::try_status!(sift_f2a_handoff_read(
                        hr,
                        ft.l1_hi_off + u64::from(done) * 4,
                        (take * 4) as u64,
                        his.as_mut_ptr().cast::<c_void>(),
                        err,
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
                    // SAFETY: computes L1 block length.
                    let blen = (sift_block_end(&d) - u64::from(old_base)) as u32;
                    let new_at = l1_byte_base + local_at;
                    d.node_id += l1_node_base;
                    d.key_ordinal += key_ord_base;
                    let (new_hi, need_off64) =
                        crate::f2a_cube_ffi::emit::sections::relocate_l1_node_wide(
                            &mut d, old_base, new_at, blen,
                        );
                    // SAFETY: records stitched L1 descriptor.
                    crate::try_status!(sift_rs_f2a_emit_stream_stitch_l1_desc(
                        st, &d, new_hi, need_off64, err
                    ));
                }
                SiftStatus::Ok
            },
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn stitch_roots_and_topk(
    hr: *mut c_void,
    ft: &SiftParShardFooterC,
    st: *mut SiftEmitStreamState,
    info: &SiftEmitStreamStitchC,
    l1_node_base: u32,
    mm_byte_base: u64,
    l2_byte_base: u64,
    topk_buf: &mut Vec<u8>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let csz = size_of::<crate::f2a_cube_ffi::abi::SiftScopeMonthCellC>() as u64;
    let mut topk_pos = 0u64;
    let mut roots = [SiftScopeL2RootC::default(); SHARD_ROOT_BATCH];
    let mut tlens = [0u32; SHARD_ROOT_BATCH];
    // SAFETY: streams and stitches root descriptors in batches.
    let res = unsafe {
        for_each_handoff_batch(hr, ft.root_off, ft.nkeys, &mut roots, err, |_, batch| {
            let take = batch.len();
            let mut batch_topk = 0u32;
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
                crate::try_status!(sift_f2a_handoff_read(
                    hr,
                    ft.topk_off + topk_pos,
                    u64::from(batch_topk),
                    topk_buf.as_mut_ptr().cast::<c_void>(),
                    err,
                ));
                topk_pos += u64::from(batch_topk);
            }
            let mut toff = 0usize;
            for (i, r_in) in batch.iter().enumerate().take(take) {
                let mut r = *r_in;
                let mut need_off64 = false;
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
                        r.reserved1[1] = (r.reserved1[1] & 0xFFFF_FFFF) | ((new_l2 >> 32) << 32);
                        need_off64 = true;
                    }
                }
                let tp = if tlens[i] > 0 {
                    topk_buf.as_ptr().add(toff).cast::<c_char>()
                } else {
                    ptr::null()
                };
                crate::try_status!(sift_rs_f2a_emit_stream_stitch_root(
                    st, &mut r, tp, tlens[i], need_off64, err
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
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn stitch_descs<T>(
    hr: *mut c_void,
    desc_off: u64,
    n: u32,
    off_at: usize,
    dst_pool: *mut SiftScopePoolC,
    dst_count: *mut u32,
    key_ord_base: u32,
    byte_base: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let elem = size_of::<T>();
    let mut buf = vec![0u8; SHARD_DESC_BATCH * elem];
    let mut done = 0u32;
    while done < n {
        let take = (n - done).min(SHARD_DESC_BATCH as u32);
        // SAFETY: checks interrupts.
        crate::try_status!(unsafe { sift_host_check_interrupts(err) });
        let bytes = (take as usize) * elem;
        // SAFETY: reads descriptor batch.
        crate::try_status!(unsafe {
            sift_f2a_handoff_read(
                hr,
                desc_off + u64::from(done) * (elem as u64),
                bytes as u64,
                buf.as_mut_ptr().cast::<c_void>(),
                err,
            )
        });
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
        // SAFETY: appends patched descriptors to `dst_pool`.
        crate::try_status!(unsafe {
            sift_rs_f2a_scpool_append(dst_pool, buf.as_ptr().cast::<c_void>(), bytes as u64, err)
        });
        done += take;
    }
    // SAFETY: `dst_count` is valid.
    unsafe { *dst_count += n };
    SiftStatus::Ok
}

pub(super) unsafe fn stitch_excl(
    hr: *mut c_void,
    ft: &SiftParShardFooterC,
    info: &SiftEmitStreamStitchC,
    key_ord_base: u32,
    io_buf: &mut [u8],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads running bases from `info`.
    let (excl_base, year_base, month_base) = unsafe {
        (
            (*info.excl_wr.cast::<SiftScopeWriteC>()).len,
            *info.nexcl_years,
            *info.nexcl_months,
        )
    };
    // SAFETY: copies excl payload bytes.
    crate::try_status!(unsafe {
        shard_copy_to_write(hr, ft.excl_off, ft.excl_len, info.excl_wr, io_buf, err)
    });
    if ft.nexcl_keys > 0 {
        let ksz = size_of::<SiftScopeExclKeyC>() as u64;
        let mut keys = [SiftScopeExclKeyC::default(); SHARD_DESC_BATCH];
        // SAFETY: patches and appends excl keys in batches.
        let res = unsafe {
            for_each_handoff_batch(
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
                    sift_rs_f2a_scpool_append(
                        info.excl_key_pool.cast::<SiftScopePoolC>(),
                        batch.as_ptr().cast::<c_void>(),
                        (batch.len() as u64) * ksz,
                        err,
                    )
                },
            )
        };
        crate::try_status!(res);
        // SAFETY: updates excl key count.
        unsafe { *info.nexcl_keys += ft.nexcl_keys };
    }
    // SAFETY: stitches excl years.
    crate::try_status!(unsafe {
        stitch_descs::<SiftScopeYearCellC>(
            hr,
            ft.excl_year_off,
            ft.nexcl_years,
            offset_of!(SiftScopeYearCellC, cube_off),
            info.excl_year_pool.cast::<SiftScopePoolC>(),
            info.nexcl_years,
            key_ord_base,
            excl_base,
            err,
        )
    });
    if ft.nexcl_months > 0 {
        let msz = size_of::<SiftScopeExclMonthCellC>() as u64;
        let mut done = 0u32;
        while done < ft.nexcl_months {
            let mut cells = [SiftScopeExclMonthCellC::default(); SHARD_DESC_BATCH];
            let take = (ft.nexcl_months - done).min(SHARD_DESC_BATCH as u32);
            // SAFETY: checks interrupts.
            crate::try_status!(unsafe { sift_host_check_interrupts(err) });
            // SAFETY: reads excl month cells.
            crate::try_status!(unsafe {
                sift_f2a_handoff_read(
                    hr,
                    ft.excl_month_off + u64::from(done) * msz,
                    u64::from(take) * msz,
                    cells.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            });
            for c in cells.iter_mut().take(take as usize) {
                c.cube_off += excl_base;
            }
            // SAFETY: appends patched excl month cells.
            crate::try_status!(unsafe {
                sift_rs_f2a_scpool_append(
                    info.excl_month_pool.cast::<SiftScopePoolC>(),
                    cells.as_ptr().cast::<c_void>(),
                    u64::from(take) * msz,
                    err,
                )
            });
            done += take;
        }
        // SAFETY: updates excl month count.
        unsafe { *info.nexcl_months += ft.nexcl_months };
    }
    // SAFETY: stitches excl dayblocks.
    unsafe {
        stitch_descs::<SiftScopeDayBlockEntryC>(
            hr,
            ft.excl_db_off,
            ft.nexcl_dbs,
            offset_of!(SiftScopeDayBlockEntryC, off),
            info.excl_db_pool.cast::<SiftScopePoolC>(),
            info.nexcl_dbs,
            key_ord_base,
            excl_base,
            err,
        )
    }
}

pub(super) unsafe fn rebind_one_cube(
    lr_sec: *const SiftScopeSectionC,
    off: u64,
    len: u32,
    dst: *mut c_void,
    opt: *mut SiftOptWritersC,
    len_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *len_out = 0;
    if len == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: allocates StringInfo buffer.
    let data = unsafe { palloc(1024, false) }.cast::<c_char>();
    let mut cb = StringInfoDataC {
        data,
        len: 0,
        maxlen: 1024,
        cursor: 0,
    };
    // SAFETY: rebinds cube into `cb`.
    let mut st = unsafe {
        sift_rs_f2a_opt_rebind_cube(
            ptr::from_mut(&mut cb).cast::<c_void>(),
            ptr::null(),
            lr_sec.cast::<c_void>(),
            off,
            len,
            opt,
            err,
        )
    };
    let out_len = cb.len as u32;
    if st.is_ok() && out_len > 0 {
        // SAFETY: writes rebound cube bytes.
        st =
            unsafe { sift_f2a_scope_write(dst, cb.data.cast::<c_void>(), u64::from(out_len), err) };
    }
    // SAFETY: frees temporary buffer.
    unsafe { pfree(cb.data.cast::<c_void>()) };
    if st.is_ok() {
        *len_out = out_len;
    }
    st
}

pub(super) unsafe fn rebind_l2_root(
    lr_sec: *const SiftScopeSectionC,
    l2_sec_off: u64,
    r: &mut SiftScopeL2RootC,
    l2_wr: *mut c_void,
    opt: *mut SiftOptWritersC,
    need_off64: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
    // SAFETY: allocates StringInfo buffer.
    let data = unsafe { palloc(1024, false) }.cast::<c_char>();
    let mut blk = StringInfoDataC {
        data,
        len: 0,
        maxlen: 1024,
        cursor: 0,
    };
    let mut st = SiftStatus::Ok;
    if orig_all_len > 0 {
        // SAFETY: rebinds all-time cube.
        st = unsafe {
            sift_rs_f2a_opt_rebind_cube(
                ptr::from_mut(&mut blk).cast::<c_void>(),
                ptr::null(),
                lr_sec.cast::<c_void>(),
                orig_all_abs,
                orig_all_len,
                opt,
                err,
            )
        };
    }
    r.all_cube_len = blk.len as u32;
    let mut mdir_rel = 0u32;
    if st.is_ok() && r.nmonths > 0 {
        // SAFETY: rebinds month cubes & directory.
        st = unsafe {
            sift_rs_f2a_opt_rebind_months(
                ptr::null(),
                lr_sec.cast::<c_void>(),
                base + u64::from(r.month_dir_off),
                u32::from(r.nmonths),
                cbase,
                orig_all_abs,
                orig_all_len,
                0,
                r.all_cube_len,
                opt,
                ptr::from_mut(&mut blk).cast::<c_void>(),
                &mut mdir_rel,
                err,
            )
        };
    }
    if st.is_ok() {
        // SAFETY: pads `l2_wr` and writes rebound L2 block.
        st = unsafe { sift_f2a_scope_write_pad(l2_wr, err) };
        if st.is_ok() {
            // SAFETY: reads `l2_wr->len`.
            let new_l2 = unsafe { (*l2_wr.cast::<SiftScopeWriteC>()).len };
            // SAFETY: writes block bytes.
            st = unsafe {
                sift_f2a_scope_write(l2_wr, blk.data.cast::<c_void>(), blk.len as u64, err)
            };
            if st.is_ok() {
                if new_l2 + (blk.len as u64) <= u64::from(u32::MAX) {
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
            }
        }
    }
    // SAFETY: frees temporary buffer.
    unsafe { pfree(blk.data.cast::<c_void>()) };
    st
}

pub(super) struct OptCellCursor {
    pub(super) hr: *mut c_void,
    pub(super) hr_sec: *const SiftScopeSectionC,
    pub(super) desc_off: u64,
    pub(super) data_off: u64,
    pub(super) total: u32,
    pub(super) pos: u32,
    pub(super) dst_wr: *mut c_void,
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ysz = size_of::<SiftScopeYearCellC>() as u64;
    while c.pos < c.total && (by_key || c.pos < end_pos) {
        let mut cell = SiftScopeYearCellC::default();
        // SAFETY: reads year cell.
        crate::try_status!(unsafe {
            sift_f2a_handoff_read(
                c.hr,
                c.desc_off + u64::from(c.pos) * ysz,
                ysz,
                ptr::from_mut(&mut cell).cast::<c_void>(),
                err,
            )
        });
        if by_key && cell.key_ord != want_k {
            break;
        }
        let orig_off = cell.cube_off;
        cell.key_ord += key_ord_base;
        // SAFETY: reads destination write offset.
        cell.cube_off = unsafe { (*c.dst_wr.cast::<SiftScopeWriteC>()).len };
        // SAFETY: rebinds year cube.
        crate::try_status!(unsafe {
            rebind_one_cube(
                c.hr_sec,
                c.data_off + orig_off,
                cell.cube_len,
                c.dst_wr,
                c.opt,
                &mut cell.cube_len,
                err,
            )
        });
        // SAFETY: appends updated year cell to pool.
        crate::try_status!(unsafe {
            sift_rs_f2a_scpool_append(c.dst_pool, ptr::from_ref(&cell).cast::<c_void>(), ysz, err)
        });
        // SAFETY: increments destination counter.
        unsafe { *c.dst_cnt += 1 };
        c.pos += 1;
    }
    SiftStatus::Ok
}
