use super::stitch::{
    OptCellCursor, opt_drain_year_cells, rebind_l2_root, rebind_one_cube, stitch_descs,
    stitch_excl, stitch_l1_nodes, stitch_roots_and_topk,
};
use super::*;

struct StitchTarget {
    pay: (u64, u64),
    dst_wr: *mut c_void,
    desc: (u64, u32, usize),
    dst_pool: *mut c_void,
    dst_count: *mut u32,
    byte_base: u64,
}

impl StitchTarget {
    fn new(
        pay: (u64, u64),
        dst_wr: *mut c_void,
        desc: (u64, u32, usize),
        dst_pool: *mut c_void,
        dst_count: *mut u32,
        byte_base: u64,
    ) -> Self {
        Self {
            pay,
            dst_wr,
            desc,
            dst_pool,
            dst_count,
            byte_base,
        }
    }
}

unsafe fn copy_and_stitch_descs<T>(
    hr: *mut c_void,
    io_buf: &mut [u8],
    key_ord_base: u32,
    t: StitchTarget,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: copies payload bytes to `t.dst_wr`.
    crate::try_status!(unsafe { shard_copy_to_write(hr, t.pay.0, t.pay.1, t.dst_wr, io_buf, err) });
    // SAFETY: stitches descriptors into `t.dst_pool`.
    unsafe {
        stitch_descs::<T>(
            hr,
            t.desc.0,
            t.desc.1,
            t.desc.2,
            t.dst_pool.cast::<SiftScopePoolC>(),
            t.dst_count,
            key_ord_base,
            t.byte_base,
            err,
        )
    }
}

unsafe fn append_pod_and_inc<T>(
    pool: *mut c_void,
    val: &T,
    count: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: appends `val` to pool and increments `*count`.
    let res = unsafe {
        sift_rs_f2a_scpool_append(
            pool.cast::<SiftScopePoolC>(),
            ptr::from_ref(val).cast::<c_void>(),
            size_of::<T>() as u64,
            err,
        )
    };
    if res.is_ok() {
        // SAFETY: `count` is valid.
        unsafe { *count += 1 };
    }
    res
}

#[allow(clippy::too_many_arguments)]
unsafe fn stitch_opt_shard(
    hr: *mut c_void,
    raw_len: u64,
    ft: &SiftParShardFooterC,
    st: *mut SiftEmitStreamState,
    info: &SiftEmitStreamStitchC,
    opt: *mut SiftOptWritersC,
    key_ord_base: u32,
    l1_node_base: u32,
    mm_byte_base: u64,
    topk_buf: &mut Vec<u8>,
    io_buf: &mut [u8],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: gets handoff read callback pointer.
    let hr_sec = SiftScopeSectionC {
        p: ptr::null(),
        len: raw_len,
        off: 0,
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        read: unsafe { sift_f2a_handoff_read_cb() },
        arg: hr,
    };
    let make_cur = |desc_off: u64,
                    data_off: u64,
                    total: u32,
                    dst_wr: *mut c_void,
                    dst_pool: *mut c_void,
                    dst_cnt: *mut u32| OptCellCursor {
        hr,
        hr_sec: &hr_sec,
        desc_off,
        data_off,
        total,
        pos: 0,
        dst_wr,
        dst_pool: dst_pool.cast::<SiftScopePoolC>(),
        dst_cnt,
        opt,
    };
    let mut y_cur = make_cur(
        ft.year_desc_off,
        ft.year_off,
        if info.has_time { ft.nyears } else { 0 },
        info.year_wr,
        info.year_desc_pool,
        info.nyears,
    );
    let mut ey_cur = make_cur(
        ft.excl_year_off,
        ft.excl_off,
        if info.has_excl { ft.nexcl_years } else { 0 },
        info.excl_wr,
        info.excl_year_pool,
        info.nexcl_years,
    );
    let rsz = size_of::<SiftScopeL2RootC>() as u64;
    let eksz = size_of::<SiftScopeExclKeyC>() as u64;
    let emsz = size_of::<SiftScopeExclMonthCellC>() as u64;
    let mut topk_pos = 0u64;
    let mut ek_pos = 0u32;
    let mut em_pos = 0u32;

    for k in 0..ft.nkeys {
        // SAFETY: checks interrupts.
        crate::try_status!(unsafe { sift_host_check_interrupts(err) });
        // SAFETY: reads root `k`.
        let mut r: SiftScopeL2RootC = match unsafe {
            super::stitch::handoff_read_pod(hr, ft.root_off + u64::from(k) * rsz, err)
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let tlen = if (r.flags & SIFT_L2_HAS_TOPK) != 0 {
            // SAFETY: computes ring byte length.
            unsafe { sift_rings_bytes(&r, info.nrings, info.wide) }
        } else {
            0
        };
        if (tlen as usize) > topk_buf.len() {
            topk_buf.resize((tlen as usize).max(4096), 0);
        }
        if tlen > 0 {
            // SAFETY: reads topk bytes.
            crate::try_status!(unsafe {
                sift_f2a_handoff_read(
                    hr,
                    ft.topk_off + topk_pos,
                    u64::from(tlen),
                    topk_buf.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            });
        }
        topk_pos += u64::from(tlen);
        r.l1_first += l1_node_base;
        let mut need_off64 = false;
        if (r.flags & SIFT_L2_HAS_MONTHMAP) != 0 {
            let new_mm = mm_byte_base
                + ((((r.reserved1[1] as u32) as u64) << 32) | u64::from(r.monthmap_off));
            r.monthmap_off = new_mm as u32;
            r.reserved1[1] = (r.reserved1[1] & !0xFFFF_FFFF) | (new_mm >> 32);
            if new_mm > u64::from(u32::MAX) {
                need_off64 = true;
            }
        }
        if (r.all_cube_len > 0 || r.nmonths > 0) && (r.flags & SIFT_L2_PART_LOCAL) == 0 {
            // SAFETY: rebinds L2 root cubes.
            crate::try_status!(unsafe {
                rebind_l2_root(
                    &hr_sec,
                    ft.l2_off,
                    &mut r,
                    info.l2_wr,
                    opt,
                    &mut need_off64,
                    err,
                )
            });
        }
        let tp = if tlen > 0 {
            topk_buf.as_ptr().cast::<c_char>()
        } else {
            ptr::null()
        };
        // SAFETY: stitches root and topk bytes.
        crate::try_status!(unsafe {
            sift_rs_f2a_emit_stream_stitch_root(st, &mut r, tp, tlen, need_off64, err)
        });
        // SAFETY: drains year cells for key `k`.
        crate::try_status!(unsafe {
            opt_drain_year_cells(&mut y_cur, key_ord_base, k, 0, true, err)
        });
        if info.has_excl && ek_pos < ft.nexcl_keys {
            // SAFETY: peeks excl key `ek_pos`.
            let mut ek: SiftScopeExclKeyC = match unsafe {
                super::stitch::handoff_read_pod(hr, ft.excl_key_off + u64::from(ek_pos) * eksz, err)
            } {
                Ok(v) => v,
                Err(st) => return st,
            };
            if ek.key_ord == k {
                let old_y_end = ek.year_dir_off + u32::from(ek.nyears);
                let old_m_end = ek.month_dir_off + u32::from(ek.nmonths);
                let orig_all_off = ek.all_off;
                ek.key_ord += key_ord_base;
                // SAFETY: reads destination write offset.
                ek.all_off = unsafe { (*info.excl_wr.cast::<SiftScopeWriteC>()).len };
                // SAFETY: rebinds excl all-time cube.
                crate::try_status!(unsafe {
                    rebind_one_cube(
                        &hr_sec,
                        ft.excl_off + orig_all_off,
                        ek.all_len,
                        info.excl_wr,
                        opt,
                        &mut ek.all_len,
                        err,
                    )
                });
                // SAFETY: captures new year/month dir offsets.
                unsafe {
                    ek.year_dir_off = *info.nexcl_years;
                    ek.month_dir_off = *info.nexcl_months;
                }
                // SAFETY: drains excl year cells.
                crate::try_status!(unsafe {
                    opt_drain_year_cells(&mut ey_cur, key_ord_base, k, old_y_end, false, err)
                });
                while em_pos < ft.nexcl_months && em_pos < old_m_end {
                    // SAFETY: reads excl month cell.
                    let mut em: SiftScopeExclMonthCellC = match unsafe {
                        super::stitch::handoff_read_pod(
                            hr,
                            ft.excl_month_off + u64::from(em_pos) * emsz,
                            err,
                        )
                    } {
                        Ok(v) => v,
                        Err(st) => return st,
                    };
                    let orig_em_off = em.cube_off;
                    // SAFETY: reads destination offset.
                    em.cube_off = unsafe { (*info.excl_wr.cast::<SiftScopeWriteC>()).len };
                    // SAFETY: rebinds excl month cube.
                    crate::try_status!(unsafe {
                        rebind_one_cube(
                            &hr_sec,
                            ft.excl_off + orig_em_off,
                            em.cube_len,
                            info.excl_wr,
                            opt,
                            &mut em.cube_len,
                            err,
                        )
                    });
                    // SAFETY: appends patched excl month cell.
                    crate::try_status!(unsafe {
                        append_pod_and_inc(info.excl_month_pool, &em, info.nexcl_months, err)
                    });
                    em_pos += 1;
                }
                // SAFETY: appends patched excl key.
                crate::try_status!(unsafe {
                    append_pod_and_inc(info.excl_key_pool, &ek, info.nexcl_keys, err)
                });
                ek_pos += 1;
            }
        }
    }
    if topk_pos != ft.topk_len {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope parallel merge: topk shard length mismatch",
        );
    }
    if info.has_time && ft.ndays > 0 {
        // SAFETY: reads destination day write offset.
        let day_base = unsafe { (*info.day_wr.cast::<SiftScopeWriteC>()).len };
        let day_tgt = StitchTarget::new(
            (ft.day_off, ft.day_len),
            info.day_wr,
            (
                ft.day_desc_off,
                ft.ndays,
                offset_of!(SiftScopeDayBlockEntryC, off),
            ),
            info.day_desc_pool,
            info.ndays,
            day_base,
        );
        // SAFETY: copies day payload and stitches dayblock descriptors.
        crate::try_status!(unsafe {
            copy_and_stitch_descs::<SiftScopeDayBlockEntryC>(hr, io_buf, key_ord_base, day_tgt, err)
        });
    }
    if info.has_excl && ft.nexcl_dbs > 0 {
        let dsz = size_of::<SiftScopeDayBlockEntryC>() as u64;
        for i in 0..ft.nexcl_dbs {
            // SAFETY: reads excl dayblock entry.
            let mut db: SiftScopeDayBlockEntryC = match unsafe {
                super::stitch::handoff_read_pod(hr, ft.excl_db_off + u64::from(i) * dsz, err)
            } {
                Ok(v) => v,
                Err(st) => return st,
            };
            // SAFETY: reads destination offset.
            let new_off = unsafe { (*info.excl_wr.cast::<SiftScopeWriteC>()).len };
            // SAFETY: copies dayblock payload.
            crate::try_status!(unsafe {
                shard_copy_to_write(
                    hr,
                    ft.excl_off + db.off,
                    u64::from(db.len),
                    info.excl_wr,
                    io_buf,
                    err,
                )
            });
            db.key_ord += key_ord_base;
            db.off = new_off;
            // SAFETY: appends patched excl dayblock entry.
            crate::try_status!(unsafe {
                sift_rs_f2a_scpool_append(
                    info.excl_db_pool.cast::<SiftScopePoolC>(),
                    ptr::from_ref(&db).cast::<c_void>(),
                    dsz,
                    err,
                )
            });
        }
        // SAFETY: updates `nexcl_dbs`.
        unsafe { *info.nexcl_dbs += ft.nexcl_dbs };
    }
    SiftStatus::Ok
}

struct ParStitchCtx {
    plan: *mut SiftScopeParMergePlanC,
    fs: *mut c_void,
    prefix: *const c_char,
    shm: *mut c_char,
}

/// Leader `keys_fn` callback invoked by `sift_scope_par_merge_finish`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_par_stitch_shards(
    job: *const SiftScopeMergeJobC,
    slice_base: *const u32,
    wide: bool,
    st: *mut SiftEmitStreamState,
    root_cx: *mut HostMemCtx,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: borrows `ctx`, `plan`, `job`.
    let (ctx, jr) = unsafe { (&*arg.cast::<ParStitchCtx>(), &*job) };
    // SAFETY: `ctx.plan` is valid.
    let plan = unsafe { &mut *ctx.plan };
    if plan.nitems == 0 {
        // SAFETY: runs serial key-range merge when no parallel key items exist.
        crate::try_status!(unsafe {
            sift_rs_f2a_scope_merge_key_range(
                job,
                slice_base,
                plan.depth.as_ptr(),
                plan.nrings,
                wide,
                0,
                plan.nkeys,
                st,
                root_cx,
                err,
            )
        });
    }
    if !jr.await_ranges.is_null() {
        // SAFETY: waits for worker barrier.
        crate::try_status!(unsafe { sift_f2a_merge_job_await_ranges(job, err) });
    }
    let mut info = MaybeUninit::<SiftEmitStreamStitchC>::zeroed();
    // SAFETY: gets stitch descriptors from `st`.
    let info = unsafe {
        sift_emit_stream_stitch_info(st, info.as_mut_ptr());
        info.assume_init()
    };
    let mut io_buf = vec![0u8; SHARD_IO_BUF];
    let mut topk_buf = Vec::new();
    let ftsz = size_of::<SiftParShardFooterC>() as u64;

    for idx in 0..plan.nitems {
        // SAFETY: checks interrupts.
        crate::try_status!(unsafe { sift_host_check_interrupts(err) });
        let slen = plan.shard_len[idx as usize];
        if slen.raw_len == 0 {
            continue;
        }
        let mut slot = i32::from(plan.shard_slot[idx as usize]) - 1;
        let slot_shm = if slot >= 0 && !ctx.shm.is_null() {
            // SAFETY: computes slot offset in `ctx.shm`.
            unsafe { ctx.shm.add((slot as usize) * (plan.pool_slot_cap as usize)) }
        } else {
            ptr::null_mut()
        };
        let name = format_shard_name(ctx.prefix, idx);
        let mut hr = [0u64; 182];
        // SAFETY: opens handoff reader.
        let mut sres = unsafe {
            sift_f2a_handoff_reader_open(
                hr.as_mut_ptr().cast::<c_void>(),
                slot_shm,
                slen,
                ctx.fs,
                name.as_ptr().cast::<c_char>(),
                err,
            )
        };
        if sres.is_ok() && slen.raw_len < ftsz {
            let msg = format!(
                "scope parallel merge: truncated shard {idx} ({} bytes)",
                slen.raw_len
            );
            sres = set_err(err, SiftStatus::ErrInvariant, &msg);
        }
        let mut ft = SiftParShardFooterC::default();
        if sres.is_ok() {
            // SAFETY: reads shard footer.
            sres = unsafe {
                sift_f2a_handoff_read(
                    hr.as_mut_ptr().cast::<c_void>(),
                    slen.raw_len - ftsz,
                    ftsz,
                    ptr::from_mut(&mut ft).cast::<c_void>(),
                    err,
                )
            };
        }
        if sres.is_ok() && ft.magic != SIFT_PAR_SHARD_MAGIC {
            let msg = format!("scope parallel merge: bad shard {idx} magic");
            sres = set_err(err, SiftStatus::ErrInvariant, &msg);
        }
        if sres.is_ok() && ft.nkeys > 0 {
            // SAFETY: reads running bases from `info`.
            let (key_ord_base, l1_node_base) = unsafe { (*info.nkeys, *info.nnodes) };
            // SAFETY: invokes optional SIFT_TESTING stitch hook.
            sres = unsafe { sift_f2a_par_stitch_hook(idx, &info, err) };
            if sres.is_ok() {
                // SAFETY: stitches L1 nodes.
                sres = unsafe {
                    stitch_l1_nodes(
                        hr.as_mut_ptr().cast::<c_void>(),
                        &ft,
                        st,
                        &info,
                        key_ord_base,
                        l1_node_base,
                        &mut io_buf,
                        err,
                    )
                };
            }
            let mut mm_byte_base = 0u64;
            if sres.is_ok() {
                // SAFETY: reads `info.mm_wr->len` and copies monthmap bytes.
                mm_byte_base = unsafe { (*info.mm_wr.cast::<SiftScopeWriteC>()).len };
                // SAFETY: copies monthmap bytes.
                sres = unsafe {
                    shard_copy_to_write(
                        hr.as_mut_ptr().cast::<c_void>(),
                        ft.mm_off,
                        ft.mm_len,
                        info.mm_wr,
                        &mut io_buf,
                        err,
                    )
                };
            }
            if sres.is_ok() {
                // SAFETY: gets opt writers from stream.
                let opt = unsafe { sift_emit_stream_opt(st) };
                if !opt.is_null() {
                    // SAFETY: stitches shard with opt-stream rebinding.
                    sres = unsafe {
                        stitch_opt_shard(
                            hr.as_mut_ptr().cast::<c_void>(),
                            slen.raw_len,
                            &ft,
                            st,
                            &info,
                            opt,
                            key_ord_base,
                            l1_node_base,
                            mm_byte_base,
                            &mut topk_buf,
                            &mut io_buf,
                            err,
                        )
                    };
                } else {
                    let l2_byte_base = if ft.l2_len > 0 {
                        // SAFETY: pads `info.l2_wr`.
                        sres = unsafe { sift_f2a_scope_write_pad(info.l2_wr, err) };
                        // SAFETY: reads `info.l2_wr->len`.
                        let base = unsafe { (*info.l2_wr.cast::<SiftScopeWriteC>()).len };
                        if sres.is_ok() {
                            // SAFETY: copies L2 bytes.
                            sres = unsafe {
                                shard_copy_to_write(
                                    hr.as_mut_ptr().cast::<c_void>(),
                                    ft.l2_off,
                                    ft.l2_len,
                                    info.l2_wr,
                                    &mut io_buf,
                                    err,
                                )
                            };
                        }
                        base
                    } else {
                        // SAFETY: reads `info.l2_wr->len`.
                        unsafe { (*info.l2_wr.cast::<SiftScopeWriteC>()).len }
                    };
                    if sres.is_ok() {
                        // SAFETY: stitches roots & topk.
                        sres = unsafe {
                            stitch_roots_and_topk(
                                hr.as_mut_ptr().cast::<c_void>(),
                                &ft,
                                st,
                                &info,
                                l1_node_base,
                                mm_byte_base,
                                l2_byte_base,
                                &mut topk_buf,
                                err,
                            )
                        };
                    }
                    if sres.is_ok() && info.has_time {
                        // SAFETY: reads year & day byte bases.
                        let (year_base, day_base) = unsafe {
                            (
                                (*info.year_wr.cast::<SiftScopeWriteC>()).len,
                                (*info.day_wr.cast::<SiftScopeWriteC>()).len,
                            )
                        };
                        let hr_p = hr.as_mut_ptr().cast::<c_void>();
                        let y_off = offset_of!(SiftScopeYearCellC, cube_off);
                        let d_off = offset_of!(SiftScopeDayBlockEntryC, off);
                        let year_tgt = StitchTarget::new(
                            (ft.year_off, ft.year_len),
                            info.year_wr,
                            (ft.year_desc_off, ft.nyears, y_off),
                            info.year_desc_pool,
                            info.nyears,
                            year_base,
                        );
                        let day_tgt = StitchTarget::new(
                            (ft.day_off, ft.day_len),
                            info.day_wr,
                            (ft.day_desc_off, ft.ndays, d_off),
                            info.day_desc_pool,
                            info.ndays,
                            day_base,
                        );
                        // SAFETY: copies year payload and stitches year descriptors.
                        sres = unsafe {
                            copy_and_stitch_descs::<SiftScopeYearCellC>(
                                hr_p,
                                &mut io_buf,
                                key_ord_base,
                                year_tgt,
                                err,
                            )
                        };
                        if sres.is_ok() {
                            // SAFETY: copies day payload and stitches day descriptors.
                            sres = unsafe {
                                copy_and_stitch_descs::<SiftScopeDayBlockEntryC>(
                                    hr_p,
                                    &mut io_buf,
                                    key_ord_base,
                                    day_tgt,
                                    err,
                                )
                            };
                        }
                    }
                    if sres.is_ok() && info.has_excl {
                        // SAFETY: stitches excl section.
                        sres = unsafe {
                            stitch_excl(
                                hr.as_mut_ptr().cast::<c_void>(),
                                &ft,
                                &info,
                                key_ord_base,
                                &mut io_buf,
                                err,
                            )
                        };
                    }
                }
            }
        }
        // SAFETY: always closes handoff reader and releases SHM slot.
        unsafe {
            sift_f2a_handoff_reader_close(hr.as_mut_ptr().cast::<c_void>());
            if sres.is_ok() && slen.disk_len > 0 {
                let _ = sift_f2a_handoff_delete_file(ctx.fs, name.as_ptr().cast::<c_char>(), err);
            }
            if slot >= 0 {
                plan.shard_slot[idx as usize] = 0;
                sift_f2a_par_plan_slot_release(ctx.plan, slot);
                slot = -1;
            }
        }
        let _ = slot;
        crate::try_status!(sres);
        if !jr.range_done.is_null() {
            // SAFETY: invokes `job->range_done()`.
            crate::try_status!(unsafe { sift_f2a_merge_job_range_done(job, err) });
        }
        if !jr.peak_bytes.is_null() && (idx.is_multiple_of(8) || idx + 1 == plan.nitems) {
            // SAFETY: samples peak memory.
            let cur = unsafe { sift_f2a_mcxt_mem_allocated(root_cx, true) } as u64;
            // SAFETY: updates `*jr.peak_bytes`.
            unsafe {
                if cur > *jr.peak_bytes {
                    *jr.peak_bytes = cur;
                }
            }
        }
    }
    SiftStatus::Ok
}

/// Leader `months_fn` callback invoked by `sift_scope_par_merge_finish`.
///
/// # Safety
/// `out` and `arg` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_par_stitch_members(
    out: *mut SiftScopeWriteC,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows `ctx` / `plan`.
    let (ctx, plan) = unsafe {
        sift_f2a_phase_visit_merge_par(1);
        let c = &*arg.cast::<ParStitchCtx>();
        (c, &mut *c.plan)
    };
    let mut eo = MaybeUninit::<EmOutC>::zeroed();
    // SAFETY: initializes `EmOutC`.
    crate::try_status!(unsafe {
        sift_rs_f2a_em_out_init(eo.as_mut_ptr(), out.cast::<c_void>(), err)
    });
    // SAFETY: `eo` was initialized.
    let eo = unsafe { eo.assume_init_mut() };
    // SAFETY: gets handoff read callback.
    let read_cb = unsafe { sift_f2a_handoff_read_cb() };

    let mut status = SiftStatus::Ok;
    for i in 0..plan.em_ranges {
        let idx = plan.nitems + i;
        let slen = plan.shard_len[idx as usize];
        let slot = i32::from(plan.shard_slot[idx as usize]) - 1;
        if slen.raw_len == 0 {
            if slot >= 0 {
                plan.shard_slot[idx as usize] = 0;
                // SAFETY: releases unused SHM handoff slot.
                unsafe { sift_f2a_par_plan_slot_release(ctx.plan, slot) };
            }
            continue;
        }
        let slot_shm = if slot >= 0 && !ctx.shm.is_null() {
            // SAFETY: computes slot offset inside `ctx.shm`.
            unsafe { ctx.shm.add((slot as usize) * (plan.pool_slot_cap as usize)) }
        } else {
            ptr::null_mut()
        };
        let name = format_shard_name(ctx.prefix, idx);
        let mut hr = [0u64; 182];
        // SAFETY: opens handoff reader.
        status = unsafe {
            sift_f2a_handoff_reader_open(
                hr.as_mut_ptr().cast::<c_void>(),
                slot_shm,
                slen,
                ctx.fs,
                name.as_ptr().cast::<c_char>(),
                err,
            )
        };
        if status.is_ok() {
            let sec = SiftScopeSectionC {
                p: ptr::null(),
                len: slen.raw_len,
                off: 0,
                read: read_cb,
                arg: hr.as_mut_ptr().cast::<c_void>(),
            };
            // SAFETY: stitches entity-month shard.
            status = unsafe { sift_rs_f2a_em_stitch(eo, &sec, err) };
        }
        // SAFETY: closes handoff reader, deletes file, and releases slot.
        unsafe {
            sift_f2a_handoff_reader_close(hr.as_mut_ptr().cast::<c_void>());
            if status.is_ok() && slen.disk_len > 0 {
                let _ = sift_f2a_handoff_delete_file(ctx.fs, name.as_ptr().cast::<c_char>(), err);
            }
            if slot >= 0 {
                plan.shard_slot[idx as usize] = 0;
                sift_f2a_par_plan_slot_release(ctx.plan, slot);
            }
        }
        if !status.is_ok() {
            break;
        }
    }
    if status.is_ok() {
        // SAFETY: finishes entity-month output.
        status = unsafe { sift_rs_f2a_em_out_finish(eo, err) };
    }
    let mut eb_f = SiftErrBuf::zeroed();
    // SAFETY: frees `EmOutC`.
    let st_f = unsafe { sift_rs_f2a_em_out_free(eo, if status.is_ok() { err } else { &mut eb_f }) };
    crate::try_status!(status);
    st_f
}

/// FFI entrypoint for `sift_scope_par_merge_finish`.
///
/// # Safety
/// `job`, `plan`, `fs`, and `prefix` must be valid; `shm` may be null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_par_merge_finish(
    job: *const SiftScopeMergeJobC,
    plan: *mut SiftScopeParMergePlanC,
    fs: *mut c_void,
    prefix: *const c_char,
    shm: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ctx = ParStitchCtx {
        plan,
        fs,
        prefix,
        shm,
    };
    // SAFETY: reads `plan->em_ranges` and callback pointers.
    let (has_em, shards_cb, members_cb) = unsafe {
        (
            (*plan).em_ranges > 0,
            sift_f2a_par_stitch_shards_cb(),
            sift_f2a_par_stitch_members_cb(),
        )
    };
    // SAFETY: runs `sift_scope_merge_with` with leader stitch callbacks.
    unsafe {
        sift_rs_f2a_scope_merge_with(
            job,
            ptr::null_mut(),
            shards_cb,
            if has_em { members_cb } else { ptr::null() },
            ptr::from_mut(&mut ctx).cast::<c_void>(),
            err,
        )
    }
}
