use super::stitch::{
    OptCellCursor, opt_drain_year_cells, rebind_l2_root, rebind_one_cube, stitch_descs,
    stitch_excl, stitch_l1_nodes, stitch_roots_and_topk,
};
use super::*;
use crate::scope::store::spill_handoff::CSiftHandoffReader;
use core::mem::MaybeUninit;
struct StitchTarget {
    pay: (u64, u64),
    dst_wr: *mut crate::cube::abi::SiftScopeWriteC,
    desc: (u64, u32, usize),
    dst_pool: *mut c_void,
    dst_count: *mut u32,
    byte_base: u64,
}
impl StitchTarget {
    fn new(
        pay: (u64, u64),
        dst_wr: *mut crate::cube::abi::SiftScopeWriteC,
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
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        crate::try_status!(unsafe {
            crate::status_of(
                err,
                shard_copy_to_write(hr, t.pay.0, t.pay.1, t.dst_wr, io_buf),
            )
        });
        unsafe {
            crate::status_of(
                err,
                stitch_descs::<T>(
                    hr,
                    t.desc.0,
                    t.desc.1,
                    t.desc.2,
                    t.dst_pool.cast::<SiftScopePoolC>(),
                    t.dst_count,
                    key_ord_base,
                    t.byte_base,
                ),
            )
        }
    })
}
unsafe fn append_pod_and_inc<T>(
    pool: *mut SiftScopePoolC,
    val: &T,
    count: *mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let res = crate::status_of(
            err,
            sift_rs_f2a_scpool_append(pool, ptr::from_ref(val).cast(), size_of::<T>() as u64),
        );
        if res.is_ok() {
            *count += 1;
        }
        res
    })
}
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
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let hr_sec = SiftScopeSectionC {
            p: ptr::null(),
            len: raw_len,
            off: 0,
            read: sift_f2a_handoff_read_cb(),
            arg: hr,
        };
        let make_cur = |desc_off: u64,
                        data_off: u64,
                        total: u32,
                        dst_wr: *mut crate::cube::abi::SiftScopeWriteC,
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
            crate::try_status!(sift_host_check_interrupts(err));
            let mut r: SiftScopeL2RootC =
                match super::stitch::handoff_read_pod(hr, ft.root_off + u64::from(k) * rsz, err) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            let tlen = if (r.flags & SIFT_L2_HAS_TOPK) != 0 {
                sift_rings_bytes(&r, info.nrings, info.wide)
            } else {
                0
            };
            if (tlen as usize) > topk_buf.len() {
                topk_buf.resize((tlen as usize).max(4096), 0);
            }
            if tlen > 0 {
                crate::try_status!(crate::status_of(
                    err,
                    sift_f2a_handoff_read(
                        hr,
                        ft.topk_off + topk_pos,
                        u64::from(tlen),
                        topk_buf.as_mut_ptr().cast()
                    )
                ));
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
                crate::try_status!(crate::status_of(
                    err,
                    rebind_l2_root(&hr_sec, ft.l2_off, &mut r, info.l2_wr, opt, &mut need_off64)
                ));
            }
            let tp = if tlen > 0 {
                topk_buf.as_ptr().cast::<c_char>()
            } else {
                ptr::null()
            };
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_emit_stream_stitch_root(st, &mut r, tp, tlen, need_off64)
            ));
            crate::try_status!(crate::status_of(
                err,
                opt_drain_year_cells(&mut y_cur, key_ord_base, k, 0, true)
            ));
            if info.has_excl && ek_pos < ft.nexcl_keys {
                let mut ek: SiftScopeExclKeyC = match super::stitch::handoff_read_pod(
                    hr,
                    ft.excl_key_off + u64::from(ek_pos) * eksz,
                    err,
                ) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                if ek.key_ord == k {
                    let old_y_end = ek.year_dir_off + u32::from(ek.nyears);
                    let old_m_end = ek.month_dir_off + u32::from(ek.nmonths);
                    ek.key_ord += key_ord_base;
                    crate::try_status!(crate::status_of(
                        err,
                        rebind_exclusion(
                            &hr_sec,
                            ft.excl_off,
                            &mut ek.all_off,
                            &mut ek.all_len,
                            info.excl_wr,
                            opt
                        )
                    ));
                    ek.year_dir_off = *info.nexcl_years;
                    ek.month_dir_off = *info.nexcl_months;
                    crate::try_status!(crate::status_of(
                        err,
                        opt_drain_year_cells(&mut ey_cur, key_ord_base, k, old_y_end, false)
                    ));
                    while em_pos < ft.nexcl_months && em_pos < old_m_end {
                        let mut em: SiftScopeExclMonthCellC = match super::stitch::handoff_read_pod(
                            hr,
                            ft.excl_month_off + u64::from(em_pos) * emsz,
                            err,
                        ) {
                            Ok(v) => v,
                            Err(st) => return st,
                        };
                        crate::try_status!(crate::status_of(
                            err,
                            rebind_exclusion(
                                &hr_sec,
                                ft.excl_off,
                                &mut em.cube_off,
                                &mut em.cube_len,
                                info.excl_wr,
                                opt
                            )
                        ));
                        crate::try_status!(crate::status_of(
                            err,
                            append_pod_and_inc(info.excl_month_pool, &em, info.nexcl_months)
                        ));
                        em_pos += 1;
                    }
                    crate::try_status!(crate::status_of(
                        err,
                        append_pod_and_inc(info.excl_key_pool, &ek, info.nexcl_keys)
                    ));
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
            let day_base = (*info.day_wr).len;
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
            crate::try_status!(crate::status_of(
                err,
                copy_and_stitch_descs::<SiftScopeDayBlockEntryC>(hr, io_buf, key_ord_base, day_tgt)
            ));
        }
        if info.has_excl && ft.nexcl_dbs > 0 {
            let dsz = size_of::<SiftScopeDayBlockEntryC>() as u64;
            for i in 0..ft.nexcl_dbs {
                let mut db: SiftScopeDayBlockEntryC = match super::stitch::handoff_read_pod(
                    hr,
                    ft.excl_db_off + u64::from(i) * dsz,
                    err,
                ) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                let new_off = (*info.excl_wr).len;
                crate::try_status!(crate::status_of(
                    err,
                    shard_copy_to_write(
                        hr,
                        ft.excl_off + db.off,
                        u64::from(db.len),
                        info.excl_wr,
                        io_buf
                    )
                ));
                db.key_ord += key_ord_base;
                db.off = new_off;
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_scpool_append(
                        info.excl_db_pool.cast::<SiftScopePoolC>(),
                        ptr::from_ref(&db).cast(),
                        dsz
                    )
                ));
            }
            *info.nexcl_dbs += ft.nexcl_dbs;
        }
        SiftStatus::Ok
    })
}
pub(crate) struct ParStitchCtx {
    plan: *mut SiftScopeParMergePlanC,
    fs: *mut sift_abi::PgSharedFileSet,
    prefix: *const c_char,
    shm: *mut c_char,
}
impl ParStitchCtx {
    unsafe fn close_shard(
        &self,
        plan: &mut SiftScopeParMergePlanC,
        idx: u32,
        reader: *mut CSiftHandoffReader,
        name: &ShardNameBuf,
        status: SiftStatus,
        err: *mut SiftErrBuf,
    ) {
        let i = idx as usize;
        unsafe {
            sift_f2a_handoff_reader_close(reader);
            if status.is_ok() && plan.shard_len[i].disk_len > 0 {
                let _ = crate::status_of(
                    err,
                    sift_f2a_handoff_delete_file(self.fs, name.as_ptr().cast()),
                );
            }
            let slot = core::mem::take(&mut plan.shard_slot[i]);
            if slot != 0 {
                sift_f2a_par_plan_slot_release(plan, i32::from(slot) - 1);
            }
        }
    }
}
pub(crate) unsafe fn sift_rs_f2a_par_stitch_shards(
    job: *const SiftScopeMergeJobC,
    slice_base: *const u32,
    wide: bool,
    st: *mut SiftEmitStreamState,
    root_cx: *mut HostMemCtx,
    arg: *mut ParStitchCtx,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (ctx, jr) = (&*arg, &*job);
        let plan = &mut *ctx.plan;
        if plan.nitems == 0 {
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scope_merge_key_range(
                    &*job,
                    slice_base,
                    plan.depth.as_ptr(),
                    plan.nrings,
                    wide,
                    0,
                    plan.nkeys,
                    st,
                    root_cx
                )
            ));
        }
        if !jr.await_ranges.is_null() {
            crate::try_status!(crate::status_of(err, sift_f2a_merge_job_await_ranges(job)));
        }
        let mut info = MaybeUninit::<SiftEmitStreamStitchC>::zeroed();
        let info = {
            sift_emit_stream_stitch_info(st, info.as_mut_ptr());
            info.assume_init()
        };
        let mut io_buf = vec![0u8; SHARD_IO_BUF];
        let mut topk_buf = Vec::new();
        let ftsz = size_of::<SiftParShardFooterC>() as u64;
        for idx in 0..plan.nitems {
            crate::try_status!(sift_host_check_interrupts(err));
            let slen = plan.shard_len[idx as usize];
            if slen.raw_len == 0 {
                continue;
            }
            let slot = i32::from(plan.shard_slot[idx as usize]) - 1;
            let slot_shm = if slot >= 0 && !ctx.shm.is_null() {
                ctx.shm.add((slot as usize) * (plan.pool_slot_cap as usize))
            } else {
                ptr::null_mut()
            };
            let name = format_shard_name(ctx.prefix, idx);
            let mut hr = MaybeUninit::<CSiftHandoffReader>::zeroed();
            let mut sres = crate::status_of(
                err,
                sift_f2a_handoff_reader_open(
                    hr.as_mut_ptr(),
                    slot_shm,
                    slen,
                    ctx.fs,
                    name.as_ptr().cast::<c_char>(),
                ),
            );
            if sres.is_ok() && slen.raw_len < ftsz {
                let msg = format!(
                    "scope parallel merge: truncated shard {idx} ({} bytes)",
                    slen.raw_len
                );
                sres = set_err(err, SiftStatus::ErrInvariant, &msg);
            }
            let mut ft = SiftParShardFooterC::default();
            if sres.is_ok() {
                sres = crate::status_of(
                    err,
                    sift_f2a_handoff_read(
                        hr.as_mut_ptr().cast(),
                        slen.raw_len - ftsz,
                        ftsz,
                        ptr::from_mut(&mut ft).cast(),
                    ),
                );
            }
            if sres.is_ok() && ft.magic != SIFT_PAR_SHARD_MAGIC {
                let msg = format!("scope parallel merge: bad shard {idx} magic");
                sres = set_err(err, SiftStatus::ErrInvariant, &msg);
            }
            if sres.is_ok() && ft.nkeys > 0 {
                let (key_ord_base, l1_node_base) = (*info.nkeys, *info.nnodes);
                sres = crate::status_of(err, sift_f2a_par_stitch_hook(idx, &info));
                if sres.is_ok() {
                    sres = crate::status_of(
                        err,
                        stitch_l1_nodes(
                            hr.as_mut_ptr().cast(),
                            &ft,
                            st,
                            &info,
                            key_ord_base,
                            l1_node_base,
                            &mut io_buf,
                        ),
                    );
                }
                let mut mm_byte_base = 0u64;
                if sres.is_ok() {
                    mm_byte_base = (*info.mm_wr).len;
                    sres = crate::status_of(
                        err,
                        shard_copy_to_write(
                            hr.as_mut_ptr().cast(),
                            ft.mm_off,
                            ft.mm_len,
                            info.mm_wr,
                            &mut io_buf,
                        ),
                    );
                }
                if sres.is_ok() {
                    let opt = sift_emit_stream_opt(st);
                    if !opt.is_null() {
                        sres = crate::status_of(
                            err,
                            stitch_opt_shard(
                                hr.as_mut_ptr().cast(),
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
                            ),
                        );
                    } else {
                        let l2_byte_base = if ft.l2_len > 0 {
                            sres = crate::status_of(err, sift_f2a_scope_write_pad(info.l2_wr));
                            let base = (*info.l2_wr).len;
                            if sres.is_ok() {
                                sres = crate::status_of(
                                    err,
                                    shard_copy_to_write(
                                        hr.as_mut_ptr().cast(),
                                        ft.l2_off,
                                        ft.l2_len,
                                        info.l2_wr,
                                        &mut io_buf,
                                    ),
                                );
                            }
                            base
                        } else {
                            (*info.l2_wr).len
                        };
                        if sres.is_ok() {
                            sres = crate::status_of(
                                err,
                                stitch_roots_and_topk(
                                    hr.as_mut_ptr().cast(),
                                    &ft,
                                    st,
                                    &info,
                                    l1_node_base,
                                    mm_byte_base,
                                    l2_byte_base,
                                    &mut topk_buf,
                                ),
                            );
                        }
                        if sres.is_ok() && info.has_time {
                            let (year_base, day_base) = ((*info.year_wr).len, (*info.day_wr).len);
                            let hr_p = hr.as_mut_ptr().cast();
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
                            sres = crate::status_of(
                                err,
                                copy_and_stitch_descs::<SiftScopeYearCellC>(
                                    hr_p,
                                    &mut io_buf,
                                    key_ord_base,
                                    year_tgt,
                                ),
                            );
                            if sres.is_ok() {
                                sres = crate::status_of(
                                    err,
                                    copy_and_stitch_descs::<SiftScopeDayBlockEntryC>(
                                        hr_p,
                                        &mut io_buf,
                                        key_ord_base,
                                        day_tgt,
                                    ),
                                );
                            }
                        }
                        if sres.is_ok() && info.has_excl {
                            sres = crate::status_of(
                                err,
                                stitch_excl(
                                    hr.as_mut_ptr().cast(),
                                    &ft,
                                    &info,
                                    key_ord_base,
                                    &mut io_buf,
                                ),
                            );
                        }
                    }
                }
            }
            ctx.close_shard(plan, idx, hr.as_mut_ptr(), &name, sres, err);
            crate::try_status!(sres);
            if !jr.range_done.is_null() {
                crate::try_status!(crate::status_of(err, sift_f2a_merge_job_range_done(job)));
            }
            if !jr.peak_bytes.is_null() && (idx.is_multiple_of(8) || idx + 1 == plan.nitems) {
                let cur = sift_f2a_mcxt_mem_allocated(root_cx, true) as u64;
                if cur > *jr.peak_bytes {
                    *jr.peak_bytes = cur;
                }
            }
        }
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_par_stitch_members(
    out: *mut SiftScopeWriteC,
    arg: *mut ParStitchCtx,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let (ctx, plan) = unsafe {
            sift_f2a_phase_visit_merge_par(1);
            let c = &*arg;
            (c, &mut *c.plan)
        };
        let mut eo = MaybeUninit::<EmOutC>::zeroed();
        crate::try_status!(unsafe {
            crate::status_of(err, sift_rs_f2a_em_out_init(eo.as_mut_ptr(), out))
        });
        let eo = unsafe { eo.assume_init_mut() };
        let read_cb = sift_f2a_handoff_read_cb();
        let mut status = SiftStatus::Ok;
        for i in 0..plan.em_ranges {
            let idx = plan.nitems + i;
            let slen = plan.shard_len[idx as usize];
            let slot = i32::from(plan.shard_slot[idx as usize]) - 1;
            if slen.raw_len == 0 {
                if slot >= 0 {
                    plan.shard_slot[idx as usize] = 0;
                    unsafe { sift_f2a_par_plan_slot_release(ctx.plan, slot) };
                }
                continue;
            }
            let slot_shm = if slot >= 0 && !ctx.shm.is_null() {
                unsafe { ctx.shm.add((slot as usize) * (plan.pool_slot_cap as usize)) }
            } else {
                ptr::null_mut()
            };
            let name = format_shard_name(ctx.prefix, idx);
            let mut hr = MaybeUninit::<CSiftHandoffReader>::zeroed();
            status = unsafe {
                crate::status_of(
                    err,
                    sift_f2a_handoff_reader_open(
                        hr.as_mut_ptr(),
                        slot_shm,
                        slen,
                        ctx.fs,
                        name.as_ptr().cast::<c_char>(),
                    ),
                )
            };
            if status.is_ok() {
                let sec = SiftScopeSectionC {
                    p: ptr::null(),
                    len: slen.raw_len,
                    off: 0,
                    read: read_cb,
                    arg: hr.as_mut_ptr().cast(),
                };
                status = unsafe { crate::status_of(err, sift_rs_f2a_em_stitch(eo, &sec)) };
            }
            unsafe {
                ctx.close_shard(plan, idx, hr.as_mut_ptr(), &name, status, err);
            }
            if !status.is_ok() {
                break;
            }
        }
        if status.is_ok() {
            status = unsafe { crate::status_of(err, sift_rs_f2a_em_out_finish(eo)) };
        }
        let mut eb_f = SiftErrBuf::zero();
        let st_f = unsafe {
            crate::status_of(
                if status.is_ok() { err } else { &mut eb_f },
                sift_rs_f2a_em_out_free(eo),
            )
        };
        crate::try_status!(status);
        st_f
    })
}
pub(crate) unsafe fn sift_rs_f2a_scope_par_merge_finish(
    job: *const SiftScopeMergeJobC,
    plan: *mut SiftScopeParMergePlanC,
    fs: *mut c_void,
    prefix: *const c_char,
    shm: *mut c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut ctx = ParStitchCtx {
            plan,
            fs: fs.cast(),
            prefix,
            shm,
        };
        let (has_em, shards_cb, members_cb) = (
            (*plan).em_ranges > 0,
            sift_f2a_par_stitch_shards_cb(),
            sift_f2a_par_stitch_members_cb(),
        );
        sift_rs_f2a_scope_merge_with(
            job,
            ptr::null_mut(),
            shards_cb,
            if has_em { members_cb } else { ptr::null() },
            ptr::from_mut(&mut ctx).cast(),
        )
    }
}
unsafe fn rebind_exclusion(
    section: &SiftScopeSectionC,
    base: u64,
    offset: &mut u64,
    len: &mut u32,
    writer: *mut crate::cube::abi::SiftScopeWriteC,
    opt: *mut SiftOptWritersC,
) -> Result<(), sift_host::SiftError> {
    let source = base + *offset;
    *offset = unsafe { (*writer).len };
    unsafe { rebind_one_cube(section, source, *len, writer, opt, len) }
}
