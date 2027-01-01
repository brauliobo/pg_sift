use super::stitch::{
    HandoffBatchCursor, OptCellCursor, opt_drain_year_cells, rebind_l2_root, rebind_one_cube, stitch_descs,
    stitch_excl, stitch_l1_nodes, stitch_roots_and_topk,
};
use super::*;
use crate::cube::abi::Section;
use crate::cube::abi::{SectionRead, SiftScopePoolC, record_bytes_mut};
use crate::cube::merge::MergeKeyPass;
use core::mem::MaybeUninit;
use sift_pg_f2_storage::host::record_bytes;
struct StitchTarget {
    pay: (u64, u64),
    dst: *mut SiftScopePoolC,
    desc: (u64, u32, usize),
    dst_pool: *mut SiftScopePoolC,
    dst_count: *mut u32,
}
unsafe fn copy_and_stitch_descs<T>(
    hr: *mut CSiftHandoffReader,
    io_buf: &mut [u8],
    key_ord_base: u32,
    t: StitchTarget,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let base = (&*t.dst).len;
        shard_copy_to_write(&mut *hr, t.pay.0, t.pay.1, &mut *t.dst, io_buf)?;
        stitch_descs::<T>(hr, t.desc.0, t.desc.1, t.desc.2, &mut *t.dst_pool, t.dst_count, key_ord_base, base)
    }
}
unsafe fn append_pod_and_inc<T: sift_pg_f2_storage::host::Record>(
    pool: &mut SiftScopePoolC,
    val: &T,
    count: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let res = (*pool).append(record_bytes(core::slice::from_ref(val)));
    if res.is_ok() {
        *count += 1;
    }
    res
}
unsafe fn stitch_opt_shard(
    hr: *mut CSiftHandoffReader,
    raw_len: u64,
    ft: &SiftParShardFooterC,
    st: *mut SiftEmitStreamState,
    info: &SiftEmitStreamStitchC,
    opt: &mut SiftOptWritersC,
    key_ord_base: u32,
    l1_node_base: u32,
    mm_byte_base: u64,
    topk_buf: &mut Vec<u8>,
    io_buf: &mut [u8],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let hr_sec = Section::shared(hr, raw_len);
        let make_cur = |desc_off: u64,
                        data_off: u64,
                        total: u32,
                        dst: *mut SiftScopePoolC,
                        dst_pool: *mut SiftScopePoolC,
                        dst_cnt: *mut u32| OptCellCursor {
            cur: HandoffBatchCursor::new(hr, desc_off, total),
            hr_sec,
            data_off,
            dst,
            dst_pool,
            dst_cnt,
        };
        let mut y_cur = make_cur(
            ft.year_desc_off,
            ft.year_off,
            if info.has_time { ft.nyears } else { 0 },
            info.year_pool,
            info.year_desc_pool,
            info.nyears,
        );
        let mut ey_cur = make_cur(
            ft.excl_year_off,
            ft.excl_off,
            if info.has_excl { ft.nexcl_years } else { 0 },
            info.excl_pool,
            info.excl_year_pool,
            info.nexcl_years,
        );
        let mut ek_cur = HandoffBatchCursor::<SiftScopeExclKeyC>::new(
            hr,
            ft.excl_key_off,
            if info.has_excl { ft.nexcl_keys } else { 0 },
        );
        let mut em_cur = HandoffBatchCursor::<SiftScopeExclMonthCellC>::new(
            hr,
            ft.excl_month_off,
            if info.has_excl { ft.nexcl_months } else { 0 },
        );
        let mut scratch = Vec::new();
        let rsz = size_of::<SiftScopeL2RootC>() as u64;
        let mut topk_pos = 0u64;
        let mut roots = [SiftScopeL2RootC::default(); SHARD_ROOT_BATCH];
        let mut tlens = [0u32; SHARD_ROOT_BATCH];
        for done in (0..ft.nkeys).step_by(SHARD_ROOT_BATCH) {
            let take = (ft.nkeys - done).min(SHARD_ROOT_BATCH as u32) as usize;
            sift_pg_base::pg::check_interrupts()?;
            (*hr).read_at(ft.root_off + u64::from(done) * rsz, record_bytes_mut(&mut roots[..take]))?;
            super::read_topk_batch(&mut *hr, ft.topk_off, &mut topk_pos, info, &roots[..take], &mut tlens, topk_buf)?;
            let mut toff = 0usize;
            for (i, r_in) in roots.iter().enumerate().take(take) {
                let k = done + i as u32;
                let mut r = *r_in;
                let tlen = tlens[i];
                r.l1_first += l1_node_base;
                let mut need_off64 = false;
                if (r.flags & SIFT_L2_HAS_MONTHMAP) != 0 {
                    let new_mm = mm_byte_base + ((((r.reserved1[1] as u32) as u64) << 32) | u64::from(r.monthmap_off));
                    r.monthmap_off = new_mm as u32;
                    r.reserved1[1] = (r.reserved1[1] & !0xFFFF_FFFF) | (new_mm >> 32);
                    if new_mm > u64::from(u32::MAX) {
                        need_off64 = true;
                    }
                }
                if (r.all_cube_len > 0 || r.nmonths > 0) && (r.flags & SIFT_L2_PART_LOCAL) == 0 {
                    rebind_l2_root(hr_sec, ft.l2_off, &mut r, &mut *info.l2_pool, opt, &mut need_off64, &mut scratch)?;
                }
                let tp = if tlen > 0 { topk_buf.as_ptr().add(toff).cast::<c_char>() } else { ptr::null() };
                sift_rs_f2a_emit_stream_stitch_root(&mut *st, &mut r, tp, tlen, need_off64)?;
                toff += tlen as usize;
                opt_drain_year_cells(&mut y_cur, opt, key_ord_base, k, 0, true)?;
                if info.has_excl
                    && let Some(mut ek) = ek_cur.peek()?
                    && ek.key_ord == k
                {
                    ek_cur.advance();
                    let old_y_end = ek.year_dir_off + u32::from(ek.nyears);
                    let old_m_end = ek.month_dir_off + u32::from(ek.nmonths);
                    ek.key_ord += key_ord_base;
                    rebind_exclusion(hr_sec, ft.excl_off, &mut ek.all_off, &mut ek.all_len, &mut *info.excl_pool, opt)?;
                    ek.year_dir_off = *info.nexcl_years;
                    ek.month_dir_off = *info.nexcl_months;
                    opt_drain_year_cells(&mut ey_cur, opt, key_ord_base, k, old_y_end, false)?;
                    while em_cur.pos() < old_m_end {
                        let Some(mut em) = em_cur.next()? else {
                            break;
                        };
                        rebind_exclusion(
                            hr_sec,
                            ft.excl_off,
                            &mut em.cube_off,
                            &mut em.cube_len,
                            &mut *info.excl_pool,
                            opt,
                        )?;
                        append_pod_and_inc(&mut *info.excl_month_pool, &em, &mut *info.nexcl_months)?;
                    }
                    append_pod_and_inc(&mut *info.excl_key_pool, &ek, &mut *info.nexcl_keys)?;
                }
            }
        }
        if topk_pos != ft.topk_len {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope parallel merge: topk shard length mismatch"));
        }
        if info.has_time && ft.ndays > 0 {
            let day_tgt = StitchTarget {
                pay: (ft.day_off, ft.day_len),
                dst: info.day_pool,
                desc: (ft.day_desc_off, ft.ndays, offset_of!(SiftScopeDayBlockEntryC, off)),
                dst_pool: info.day_desc_pool,
                dst_count: info.ndays,
            };
            copy_and_stitch_descs::<SiftScopeDayBlockEntryC>(hr, io_buf, key_ord_base, day_tgt)?;
        }
        if info.has_excl && ft.nexcl_dbs > 0 {
            let mut db_cur = HandoffBatchCursor::<SiftScopeDayBlockEntryC>::new(hr, ft.excl_db_off, ft.nexcl_dbs);
            while let Some(mut db) = db_cur.next()? {
                let new_off = (&*info.excl_pool).len;
                shard_copy_to_write(&mut *hr, ft.excl_off + db.off, u64::from(db.len), &mut *info.excl_pool, io_buf)?;
                db.key_ord += key_ord_base;
                db.off = new_off;
                (*info.excl_db_pool).append(record_bytes(core::slice::from_ref(&db)))?;
            }
            *info.nexcl_dbs += ft.nexcl_dbs;
        }
        Ok(())
    }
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
        ok: bool,
    ) {
        let i = idx as usize;
        unsafe {
            sift_f2a_handoff_reader_close(&mut *reader);
            if ok && plan.shard_len[i].disk_len > 0 {
                let _ = sift_f2a_handoff_delete_file(&mut *self.fs, name.as_ptr().cast());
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
    pass: MergeKeyPass<'_>,
    ctx: &ParStitchCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let MergeKeyPass { slice_base, wide, st, root_cx } = pass;
        let slice_base = slice_base.as_ptr();
        let jr = &*job;
        let plan = &mut *ctx.plan;
        if plan.nitems == 0 {
            sift_rs_f2a_scope_merge_key_range(
                &*job,
                slice_base,
                &plan.depth,
                plan.nrings,
                wide,
                0,
                plan.nkeys,
                &mut *st,
                sift_pg_base::pg::context(root_cx),
            )?;
        }
        if !jr.await_ranges.is_null() {
            sift_f2a_merge_job_await_ranges(&*job)?;
        }
        let info = sift_emit_stream_stitch_info(&mut *st);
        let mut io_buf = vec![0u8; SHARD_IO_BUF];
        let mut topk_buf = Vec::new();
        let ftsz = size_of::<SiftParShardFooterC>() as u64;
        for idx in 0..plan.nitems {
            sift_pg_base::pg::check_interrupts()?;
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
            let name = format_shard_name(sift_pg_base::cstr::opt_c_str(ctx.prefix), idx);
            let mut hr = MaybeUninit::<CSiftHandoffReader>::zeroed();
            let sres = (|| -> Result<(), sift_host::SiftError> {
                sift_f2a_handoff_reader_open(
                    &mut *hr.as_mut_ptr(),
                    slot_shm,
                    slen,
                    ctx.fs,
                    name.as_ptr().cast::<c_char>(),
                )?;
                if slen.raw_len < ftsz {
                    return Err(crate::err_of(
                        SiftStatus::ErrInvariant,
                        &format!("scope parallel merge: truncated shard {idx} ({} bytes)", slen.raw_len),
                    ));
                }
                let mut ft = SiftParShardFooterC::default();
                (*hr.as_mut_ptr()).read_at(slen.raw_len - ftsz, record_bytes_mut(core::slice::from_mut(&mut ft)))?;
                if ft.magic != SIFT_PAR_SHARD_MAGIC {
                    return Err(crate::err_of(
                        SiftStatus::ErrInvariant,
                        &format!("scope parallel merge: bad shard {idx} magic"),
                    ));
                }
                if ft.nkeys > 0 {
                    let (key_ord_base, l1_node_base) = (*info.nkeys, *info.nnodes);
                    sift_f2a_par_stitch_hook(idx, &info)?;
                    stitch_l1_nodes(
                        &mut *hr.as_mut_ptr().cast(),
                        &ft,
                        st,
                        &info,
                        key_ord_base,
                        l1_node_base,
                        &mut io_buf,
                    )?;
                    let mm_byte_base = (&*info.mm_pool).len;
                    shard_copy_to_write(
                        &mut *hr.as_mut_ptr().cast(),
                        ft.mm_off,
                        ft.mm_len,
                        &mut *info.mm_pool,
                        &mut io_buf,
                    )?;
                    if let Some(opt) = sift_emit_stream_opt(st).as_mut() {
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
                        )?;
                    } else {
                        let l2_byte_base = if ft.l2_len > 0 {
                            let out: &mut dyn ScopeOut = &mut *info.l2_pool;
                            out.pad()?;
                            let base = out.len();
                            shard_copy_to_write(&mut *hr.as_mut_ptr().cast(), ft.l2_off, ft.l2_len, out, &mut io_buf)?;
                            base
                        } else {
                            (&*info.l2_pool).len
                        };
                        stitch_roots_and_topk(
                            &mut *hr.as_mut_ptr().cast(),
                            &ft,
                            st,
                            &info,
                            l1_node_base,
                            mm_byte_base,
                            l2_byte_base,
                            &mut topk_buf,
                        )?;
                        if info.has_time {
                            let hr_p = hr.as_mut_ptr().cast();
                            let y_off = offset_of!(SiftScopeYearCellC, cube_off);
                            let d_off = offset_of!(SiftScopeDayBlockEntryC, off);
                            let year_tgt = StitchTarget {
                                pay: (ft.year_off, ft.year_len),
                                dst: info.year_pool,
                                desc: (ft.year_desc_off, ft.nyears, y_off),
                                dst_pool: info.year_desc_pool,
                                dst_count: info.nyears,
                            };
                            let day_tgt = StitchTarget {
                                pay: (ft.day_off, ft.day_len),
                                dst: info.day_pool,
                                desc: (ft.day_desc_off, ft.ndays, d_off),
                                dst_pool: info.day_desc_pool,
                                dst_count: info.ndays,
                            };
                            copy_and_stitch_descs::<SiftScopeYearCellC>(hr_p, &mut io_buf, key_ord_base, year_tgt)?;
                            copy_and_stitch_descs::<SiftScopeDayBlockEntryC>(hr_p, &mut io_buf, key_ord_base, day_tgt)?;
                        }
                        if info.has_excl {
                            stitch_excl(hr.as_mut_ptr().cast(), &ft, &info, key_ord_base, &mut io_buf)?;
                        }
                    }
                }
                Ok(())
            })();
            ctx.close_shard(plan, idx, hr.as_mut_ptr(), &name, sres.is_ok());
            sres?;
            if !jr.range_done.is_null() {
                sift_f2a_merge_job_range_done(&*job)?;
            }
            if !jr.peak_bytes.is_null() && (idx.is_multiple_of(8) || idx + 1 == plan.nitems) {
                let cur = sift_f2a_mcxt_mem_allocated(sift_pg_base::pg::context(root_cx), true) as u64;
                if cur > *jr.peak_bytes {
                    *jr.peak_bytes = cur;
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_par_stitch_members(
    out: &mut dyn ScopeOut,
    ctx: &ParStitchCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_merge_par(1);
        let plan = &mut *ctx.plan;
        let mut eo = EmOut::new(out, 0, ptr::null_mut())?;
        for i in 0..plan.em_ranges {
            let idx = plan.nitems + i;
            let slen = plan.shard_len[idx as usize];
            let slot = i32::from(plan.shard_slot[idx as usize]) - 1;
            if slen.raw_len == 0 {
                if slot >= 0 {
                    plan.shard_slot[idx as usize] = 0;
                    sift_f2a_par_plan_slot_release(&mut *ctx.plan, slot);
                }
                continue;
            }
            let slot_shm = if slot >= 0 && !ctx.shm.is_null() {
                ctx.shm.add((slot as usize) * (plan.pool_slot_cap as usize))
            } else {
                ptr::null_mut()
            };
            let name = format_shard_name(sift_pg_base::cstr::opt_c_str(ctx.prefix), idx);
            let mut hr = MaybeUninit::<CSiftHandoffReader>::zeroed();
            let sres = sift_f2a_handoff_reader_open(
                &mut *hr.as_mut_ptr(),
                slot_shm,
                slen,
                ctx.fs,
                name.as_ptr().cast::<c_char>(),
            )
            .and_then(|()| sift_rs_f2a_em_stitch(&mut eo, Section::shared(hr.as_mut_ptr(), slen.raw_len)));
            ctx.close_shard(plan, idx, hr.as_mut_ptr(), &name, sres.is_ok());
            sres?;
        }
        eo.finish()
    }
}
pub(crate) unsafe fn sift_rs_f2a_scope_par_merge_finish(
    job: &SiftScopeMergeJobC,
    plan: &mut SiftScopeParMergePlanC,
    fs: *mut c_void,
    prefix: *const c_char,
    shm: *mut c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ctx = ParStitchCtx { plan, fs: fs.cast(), prefix, shm };
        let months = |out: &mut dyn ScopeOut| sift_rs_f2a_par_stitch_members(out, &ctx);
        sift_rs_f2a_scope_merge_with(
            job,
            |pass| sift_rs_f2a_par_stitch_shards(job, pass, &ctx),
            if (&*plan).em_ranges > 0 { Some(&months) } else { None },
        )
    }
}
unsafe fn rebind_exclusion(
    section: Section<'_>,
    base: u64,
    offset: &mut u64,
    len: &mut u32,
    writer: &mut dyn ScopeOut,
    opt: &mut SiftOptWritersC,
) -> Result<(), sift_host::SiftError> {
    let source = base + *offset;
    *offset = writer.len();
    unsafe { rebind_one_cube(section, source, *len, writer, opt, len) }
}
