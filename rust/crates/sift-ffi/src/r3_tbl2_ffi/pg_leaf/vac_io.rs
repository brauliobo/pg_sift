use super::*;

pub(crate) unsafe fn vac_io_try(
    ctx: *mut c_void,
    op: c_int,
    io_p: *mut CVacIo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let io = unsafe { &mut *io_p };
        if op <= 9 {
            let vs = unsafe { &mut *ctx.cast::<VacStageCtx>() };
            match op {
                1 => {
                    vs.pool = CSiftSpoolPool {
                        budget: (112 * 1024).min((vc_max_b() / 8) as usize),
                        used: 0,
                    };
                    vs.runs = unsafe { zeroed() };
                    vs.runs.pool = ptr::from_mut(&mut vs.pool).cast();
                    vs.ds = unsafe { sift_f2_compact_policy(vs.rel) }.dead_scale;
                    vs.old_cx = unsafe { sift_r3_mcxt_current() };
                    let (ver, cur) = find_key_ver_inner(vs.rel, Some(&vs.cand.key_lo), false)?;
                    let found = cur.part_id == vs.cand.part_id && cur.key_lo == vs.cand.key_lo;
                    vs.entry = unsafe { core::ptr::read(ptr::from_ref(&cur).cast()) };
                    vs.ver = ver;
                    if !found || vs.entry.nparts == 0 {
                        io.i0 = 0;
                    } else if (vs.entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0
                        || unsafe { sift_f2s_lineage_has_consumers(vs.rel) }
                        || (vs.entry.total_dead > 0 && unsafe { sift_f2s_bridge_needed(vs.rel) })
                    {
                        io.i0 = 1;
                    } else {
                        vs.keep = unsafe { sift_spool_pool(ptr::from_mut(&mut vs.pool).cast()) };
                        unsafe { sift_source_begin(&mut vs.cur, ptr::from_ref(&vs.entry).cast()) };
                        io.i0 = 2;
                    }
                }
                2 => {
                    io.b0 = unsafe {
                        sift_source_next(
                            vs.rel,
                            ptr::from_ref(&vs.entry).cast(),
                            &mut vs.cur,
                            &mut vs.pg,
                        )
                    };
                    if io.b0 {
                        vs.pk = vs.pk.max(vs.pg.n);
                        io.i1 = vs.pg.n.min(io.i0 as u32) as i32;
                        let m = io.p.cast::<CVacPartMeta>();
                        for i in 0..io.i1 as usize {
                            let d =
                                unsafe { &*ptr::from_ref(&vs.pg.parts[i]).cast::<CSiftPartDesc>() };
                            unsafe {
                                *m.add(i) = CVacPartMeta {
                                    level: d.level,
                                    has_dv: d.dv_blk != INVALID_BLOCK_NUMBER,
                                    needs_compact: sift_vac_needs_compaction(
                                        ptr::from_ref(d).cast(),
                                        CFullTransactionId { value: vs.target },
                                        vs.ds,
                                        false,
                                    ),
                                    _pad: 0,
                                    flags: u32::from(d.flags),
                                };
                            }
                        }
                    }
                }
                3 => {
                    if io.i0 < 0 {
                        let runs_n = vs.runs.runs;
                        if io.b1 {
                            d2_op(
                                18,
                                &mut CSiftF2PgIo {
                                    a: 9,
                                    b: vs.cur.ordinal,
                                    c: vs.pk,
                                    u0: vs.cur.chain.steps,
                                    u1: vs.cur.reads.saturating_sub(vs.cur.chain.steps),
                                    u2: u64::from(runs_n),
                                    ..Default::default()
                                },
                            )?;
                        }
                        if !io.b1 || runs_n == 0 {
                            unsafe { sift_spool_close(vs.keep) };
                            for j in 0..2 {
                                let fp = vs.runs.file[j];
                                if !fp.is_null() {
                                    unsafe { sift_spool_close(fp) };
                                }
                            }
                        }
                        io.u0 = runs_n;
                    } else if !io.b1 {
                        unsafe { sift_source_close(&mut vs.cur) };
                    } else {
                        let kf = io.cp.cast::<bool>();
                        let mut n = 0u32;
                        for i in 0..vs.pg.n as usize {
                            if unsafe { *kf.add(i) } {
                                unsafe {
                                    sift_spool_write(
                                        vs.keep,
                                        ptr::from_ref(&vs.pg.parts[i]).cast(),
                                        size_of::<CSiftPartDesc>(),
                                    )
                                };
                            } else {
                                vs.pg.parts[n as usize] = vs.pg.parts[i];
                                n += 1;
                            }
                        }
                        vs.pg.n = n;
                        unsafe {
                            sift_vac_runs_add(&mut vs.runs, ptr::from_mut(&mut vs.pg).cast())
                        };
                    }
                }
                4 => {
                    let mut b: Box<CSiftCompactBatch> = Box::new(unsafe { zeroed() });
                    let cut = unsafe { sift_f2_store_cut(vs.st.cast()) };
                    b.rel = vs.rel;
                    b.entry = &vs.entry;
                    b.spec = ptr::from_ref(unsafe { &(*vs.st).spec }).cast();
                    b.cut = unsafe { core::ptr::read(ptr::from_ref(&cut).cast()) };
                    b.horizon = vs.oldest;
                    let bp: *mut CSiftCompactBatch = &mut *b;
                    unsafe { sift_compact_batch_begin(bp.cast(), vs.ver) };
                    let mut hc: CXidHorizonCache = unsafe { zeroed() };
                    unsafe {
                        sift_xid_horizon_init(&mut hc, CFullTransactionId { value: vs.raw_o });
                        sift_spool_rewind(vs.keep);
                    }
                    let klen = unsafe { sift_spool_len(vs.keep) };
                    let mut at = 0u64;
                    while at < klen {
                        host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
                        let mut d: CSiftPartDesc = unsafe { zeroed() };
                        unsafe {
                            sift_spool_read(
                                vs.keep,
                                ptr::from_mut(&mut d).cast(),
                                size_of::<CSiftPartDesc>(),
                            )
                        };
                        if d.dv_blk != INVALID_BLOCK_NUMBER {
                            let mut cur = d;
                            let mut len = 0u32;
                            host_try(|eb| unsafe {
                                sift_r3_dv_refresh_desc(
                                    vs.rel,
                                    ptr::from_mut(&mut cur).cast(),
                                    &mut len,
                                    eb,
                                )
                            })?;
                            if unsafe { sift_dv_settle_due(ptr::from_ref(&cur).cast(), vs.oldest) }
                            {
                                let (mut rl, mut nr) = (ptr::null_mut(), 0i32);
                                unsafe {
                                    sift_manifest_batch_expect(
                                        (*bp).list,
                                        ptr::from_ref(&d).cast(),
                                        len,
                                    );
                                    sift_dv_settle_part(
                                        vs.rel,
                                        vs.entry.part_id as u32,
                                        ptr::from_mut(&mut cur).cast(),
                                        vs.oldest,
                                        &mut rl,
                                        &mut nr,
                                    );
                                    let mut d_out = cur;
                                    d_out.header_blk = INVALID_BLOCK_NUMBER;
                                    sift_spool_write(
                                        (*bp).outputs,
                                        ptr::from_ref(&d_out).cast(),
                                        size_of::<CSiftPartDesc>(),
                                    );
                                    sift_manifest_batch_retire((*bp).list, rl.cast(), nr);
                                    d = cur;
                                    (*bp).changed = true;
                                }
                            }
                        }
                        if unsafe {
                            sift_part_try_seal(
                                vs.rel,
                                vs.entry.part_id as u32,
                                ptr::from_mut(&mut d).cast(),
                                ptr::from_mut(&mut hc).cast(),
                            )
                        } {
                            unsafe { (*bp).changed = true };
                        }
                        unsafe {
                            (*bp).plan_rewrites |=
                                d.level > 0 || (u32::from(d.flags) & SIFT_PART_FLAG_UNFROZEN) != 0;
                            sift_manifest_batch_put((*bp).list, ptr::from_ref(&d).cast());
                        }
                        at += size_of::<CSiftPartDesc>() as u64;
                    }
                    unsafe { sift_spool_close(vs.keep) };
                    vs.ord = unsafe { sift_vac_runs_finish(&mut vs.runs) };
                    vs.ord_at = 0;
                    vs.ord_len = unsafe { sift_spool_len(vs.ord) };
                    vs.grp = unsafe { sift_spool_pool(ptr::from_mut(&mut vs.pool).cast()) };
                    vs.b = Some(b);
                    io.a = unsafe { sift_f2_vac_output_budget() };
                    io.b = unsafe { sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2) as u64 };
                }
                5 => {
                    if vs.ord_at < vs.ord_len {
                        host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
                        unsafe {
                            sift_spool_read(
                                vs.ord,
                                ptr::from_mut(&mut vs.cur_it).cast(),
                                size_of::<CSiftVacItem>(),
                            )
                        };
                        vs.ord_at += size_of::<CSiftVacItem>() as u64;
                        io.b0 = true;
                        io.b1 = vs.cur_it.gen_id == vs.cur_it.part.part_gen;
                        io.a = vs.cur_it.part.nbytes;
                        io.b = unsafe { sift_vac_part_mem(ptr::from_ref(&vs.cur_it.part).cast()) };
                    } else {
                        io.b0 = false;
                    }
                }
                6 => unsafe {
                    sift_spool_write(
                        vs.grp,
                        ptr::from_ref(&vs.cur_it.part).cast(),
                        size_of::<CSiftPartDesc>(),
                    )
                },
                7 => {
                    let bp: *mut CSiftCompactBatch = &mut **vs.b.as_mut().unwrap();
                    unsafe { sift_spool_rewind(vs.grp) };
                    if io.b > 0 && unsafe { sift_f2_vac_can_rewrite(io.a, io.i0) } {
                        let w = unsafe { sift_f2_vac_stage_chunk(bp.cast(), vs.grp, io.i0) };
                        io.b = io.b.saturating_sub(w);
                    } else {
                        for _ in 0..io.i0 {
                            let mut d: CSiftPartDesc = unsafe { zeroed() };
                            unsafe {
                                sift_spool_read(
                                    vs.grp,
                                    ptr::from_mut(&mut d).cast(),
                                    size_of::<CSiftPartDesc>(),
                                );
                                sift_manifest_batch_put((*bp).list, ptr::from_ref(&d).cast());
                            }
                        }
                    }
                    unsafe { sift_spool_close(vs.grp) };
                    vs.grp = if io.b0 {
                        ptr::null_mut()
                    } else {
                        unsafe { sift_spool_pool(ptr::from_mut(&mut vs.pool).cast()) }
                    };
                }
                8 => {
                    unsafe { sift_spool_close(vs.ord) };
                    d2_op(
                        18,
                        &mut CSiftF2PgIo {
                            a: 10,
                            u0: io.a,
                            u1: io.a.saturating_sub(io.b),
                            ..Default::default()
                        },
                    )?;
                    let bp: *mut CSiftCompactBatch = &mut **vs.b.as_mut().unwrap();
                    if unsafe { sift_compact_batch_publish(bp.cast()) } {
                        io.a = io.b;
                        io.b0 = unsafe { (*bp).plan_rewrites };
                    }
                }
                9 => {
                    unsafe { sift_r3_mcxt_switch(vs.old_cx) };
                    let bp: *mut CSiftCompactBatch = &mut **vs.b.as_mut().unwrap();
                    unsafe { sift_compact_batch_end(bp.cast()) };
                    if !unsafe { (*bp).committed } {
                        let mut found = false;
                        if unsafe { (*bp).changed } {
                            let _ = host_try(|eb| unsafe {
                                sift_r3_del_manifest_find_entry_try(
                                    vs.rel,
                                    vs.cand.part_id,
                                    vs.cand.key_lo.as_ptr(),
                                    (&raw mut vs.entry).cast(),
                                    &mut found,
                                    eb,
                                )
                            });
                        }
                        io.i0 = if found && (vs.entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                            1
                        } else {
                            2
                        };
                    } else {
                        io.i0 = 0;
                    }
                }
                _ => {}
            }
        } else if op <= 18 {
            let sc = unsafe { &mut *ctx.cast::<VacSettleCtx>() };
            match op {
                11 => {
                    host_try(|eb| unsafe { sift_f2_pg_vac_delay_point_try(eb) })?;
                    let mut pio = CSiftF2PgIo {
                        p0: sc.rel,
                        ..Default::default()
                    };
                    let _ = d2_op(11, &mut pio);
                    io.b0 = (pio.u0 & 8) != 0;
                }
                12 => {
                    io.i0 = c_int::from(unsafe {
                        sift_vac_stage(
                            sc.rel,
                            sc.st.cast(),
                            &sc.cand,
                            CFullTransactionId { value: sc.old },
                            CFullTransactionId { value: sc.raw },
                            CFullTransactionId { value: sc.tgt },
                            &mut io.a,
                            &mut io.b0,
                            &mut io.b1,
                        )
                    });
                }
                13 => {
                    let _ = unsafe {
                        sift_part_lock_acquire(
                            sc.rel,
                            sc.cand.part_id as u32,
                            SIFT_PART_COMPACT,
                            PG_EXCLUSIVE_LOCK,
                            false,
                        )
                    };
                }
                14 => unsafe {
                    sift_part_lock_release(
                        sc.rel,
                        sc.cand.part_id as u32,
                        SIFT_PART_COMPACT,
                        PG_EXCLUSIVE_LOCK,
                    )
                },
                15 => vc_cmp_planned(
                    sc.rel,
                    sc.st,
                    &sc.cand,
                    ptr::null(),
                    0,
                    false,
                    sc.old,
                    &mut io.a,
                )?,
                16 => {
                    let mut found = false;
                    host_try(|eb| unsafe {
                        sift_r3_del_manifest_find_entry_try(
                            sc.rel,
                            sc.cand.part_id,
                            sc.cand.key_lo.as_ptr(),
                            (&raw mut sc.entry).cast(),
                            &mut found,
                            eb,
                        )
                    })?;
                    if !found {
                        io.i1 = -1;
                    } else {
                        let ds = unsafe { sift_f2_compact_policy(sc.rel) }.dead_scale;
                        let v = read_parts_vec(
                            sc.rel,
                            unsafe { &*ptr::from_ref(&sc.entry).cast::<SiftPartitionEntry>() },
                            None,
                            None,
                            None,
                            None,
                        )?
                        .unwrap_or_default();
                        sc.pts = v
                            .into_iter()
                            .map(|p| unsafe { core::ptr::read(ptr::from_ref(&p).cast()) })
                            .collect();
                        unsafe {
                            sift_xid_horizon_init(&mut sc.shc, CFullTransactionId { value: sc.raw })
                        };
                        sc.meta = sc
                            .pts
                            .iter()
                            .map(|p| CVacSettlePart {
                                part_gen: p.part_gen,
                                needs_compact: unsafe {
                                    sift_vac_needs_compaction(
                                        ptr::from_ref(p).cast(),
                                        CFullTransactionId { value: sc.tgt },
                                        ds,
                                        sc.kd,
                                    )
                                },
                            })
                            .collect();
                        io.i1 = sc.pts.len() as i32;
                        io.b0 = (sc.entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
                        io.cp = sc.meta.as_ptr().cast();
                    }
                }
                17 => {
                    let bf = io.a;
                    let mut ng = io.i1;
                    let mut gs = vec![0u64; sc.pts.len().max(1)];
                    if ng > 0 {
                        unsafe {
                            ptr::copy_nonoverlapping(
                                io.p.cast::<u64>(),
                                gs.as_mut_ptr(),
                                ng as usize,
                            )
                        };
                    }
                    unsafe {
                        sift_f2_vac_settle_or_seal_parts(
                            sc.rel,
                            ptr::from_ref(&sc.entry).cast(),
                            false,
                            if io.i0 > 0 { io.cp.cast() } else { ptr::null() },
                            io.i0,
                            true,
                            sc.old,
                            ptr::from_mut(&mut sc.shc).cast(),
                            ptr::null_mut(),
                            0,
                        );
                    }
                    if io.b0 {
                        let mut pio = CSiftF2PgIo {
                            p0: sc.rel,
                            ..Default::default()
                        };
                        let _ = d2_op(11, &mut pio);
                        let is_av = (pio.u0 & 4) != 0;
                        unsafe { crate::r3_tbl2_ffi::pg_leaf::cd_fold::cd_phase_visit(2) };
                        host_try(|eb| unsafe {
                            sift_rs_col_delta_fold_gens(
                                sc.rel,
                                ptr::from_ref(&sc.entry).cast(),
                                sc.pts.as_ptr().cast(),
                                sc.pts.len() as c_int,
                                sc.old,
                                sc.ag || !is_av,
                                gs.as_mut_ptr(),
                                ng,
                                &mut ng,
                                eb,
                            )
                        })?;
                    }
                    if ng > 0 {
                        host_try(|eb| unsafe {
                            vac_compact_chunks_try(
                                sc.rel,
                                sc.st.cast(),
                                ptr::from_ref(&sc.entry).cast(),
                                sc.pts.as_ptr().cast(),
                                sc.pts.len() as c_int,
                                gs.as_ptr(),
                                ng,
                                sc.kd,
                                sc.old,
                                &mut io.a,
                                eb,
                            )
                        })?;
                    }
                    vc_cmp_planned(
                        sc.rel,
                        sc.st,
                        &sc.entry,
                        sc.pts.as_ptr(),
                        sc.pts.len() as c_int,
                        sc.kd,
                        sc.old,
                        &mut io.a,
                    )?;
                    if io.a < bf {
                        unsafe {
                            sift_f2_vac_settle_or_seal_parts(
                                sc.rel,
                                ptr::from_ref(&sc.entry).cast(),
                                true,
                                ptr::null(),
                                0,
                                false,
                                sc.old,
                                ptr::from_mut(&mut sc.shc).cast(),
                                ptr::null_mut(),
                                0,
                            );
                        }
                    }
                    if io.b0 {
                        let mut gc: CSiftColDeltaGc = unsafe { zeroed() };
                        host_try(|eb| unsafe {
                            sift_rs_col_delta_gc(
                                sc.rel,
                                sc.entry.part_id,
                                sc.entry.key_lo.as_ptr(),
                                sc.old,
                                &mut gc,
                                eb,
                            )
                        })?;
                    }
                }
                18 => host_try(|eb| unsafe { sift_r3_l0_pace_pay_try(eb) })?,
                _ => {}
            }
        } else {
            vac_io_run_op(ctx, op, io)?;
        }
        Ok(())
    })
}
