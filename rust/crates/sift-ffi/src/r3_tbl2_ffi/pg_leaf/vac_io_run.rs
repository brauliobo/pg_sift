use super::*;

pub(crate) fn vac_io_run_op(ctx: *mut c_void, op: c_int, io: &mut CVacIo) -> Result<(), SiftError> {
    let vr = unsafe { &mut *ctx.cast::<VacRunCtx>() };
    match op {
        20 => {
            vr.store = store_open_impl(vr.rel)?;
            let mut cio = CSiftF2PgIo {
                p0: vr.rel,
                cp0: vr.params,
                p1: vr.cutoffs_buf.as_mut_ptr().cast(),
                ..Default::default()
            };
            d2_op(11, &mut cio)?;
            vr.ag = cio.b0;
            vr.fs = cio.b1;
            vr.elevel = if cio.b2 { 17 } else { 13 };
            vr.oldest_mxact = cio.c;
            let next = CFullTransactionId {
                value: unsafe { sift_f2d_read_next_fxid() },
            };
            vr.raw_o = unsafe { sift_vac_cutoff_fx(next, cio.a) }.value;
            let safe = if vr.ag {
                vr.raw_o
            } else {
                unsafe { sift_standby_safe_horizon(vr.rel, false) }
            };
            vr.old_fx = safe.min(vr.raw_o);
            vr.frz_fx = unsafe { sift_vac_cutoff_fx(next, cio.b) }.value;
            vr.tgt_fx = if vr.ag { vr.old_fx } else { vr.frz_fx };
            vr.vc.cx = unsafe { sift_r3_mcxt_current() };
            vr.vc.rel = vr.rel;
            vr.vc.strategy = vr.bs;
            vr.vc.rs_batch = unsafe { sift_rs_f2_vac_batch_new() };
            let mut meta = SiftColMetaPageData::default();
            host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(vr.rel, &mut meta, eb) })?;
            let mut tio = CSiftF2PgIo::default();
            d_op(17, &mut tio)?;
            vr.t0 = tio.i0;
            vr.mbef = meta.manifest_version;
            let mut cloc = CRelFileLocator::default();
            let (mut rid, mut flags) = (0u32, 0u8);
            unsafe {
                sift_f2_pg_rel_info(vr.rel, &mut cloc, &mut rid, ptr::null_mut(), &mut flags)
            };
            let sloc = RelFileLocator {
                spc_oid: cloc.spc_oid,
                db_oid: cloc.db_oid,
                rel_number: cloc.rel_number,
            };
            vr.gbef = meta.next_gen.min(unsafe { sift_lease_gen_cursor(&sloc) });
            vr.tr = !vr.fs && (cio.u0 & 1) != 0 && unsafe { (*vr.store).opts.vacuum_truncate };
            vr.ski = vr.fs || (cio.u0 & 2) != 0;
            vr.kd = vr.ski && (flags & 4) != 0;
            d2_op(
                12,
                &mut CSiftF2PgIo {
                    b0: vr.fs,
                    b1: unsafe { sift_worker_paced() },
                    ..Default::default()
                },
            )?;
            vr.bown = (cio.u0 & 4) != 0 && unsafe { sift_maint_step_begin() };
            unsafe { sift_f2_pin_cache_off(true) };
            vr.vhold = unsafe { sift_maint_rel_vacuum_begin(rid, true) };
            d2_op(
                18,
                &mut CSiftF2PgIo {
                    p0: vr.rel,
                    a: 0,
                    ..Default::default()
                },
            )?;
            if vr.elevel == 17 {
                d2_op(
                    18,
                    &mut CSiftF2PgIo {
                        p0: vr.rel,
                        p1: vr.trace_buf.as_mut_ptr().cast(),
                        a: 7,
                        ..Default::default()
                    },
                )?;
            }
            if !vr.ski {
                let mut iio = CSiftF2PgIo {
                    p0: vr.rel,
                    b0: true,
                    ..Default::default()
                };
                d2_op(13, &mut iio)?;
                vr.vc.nindexes = iio.a as c_int;
                vr.vc.indexes = iio.p1.cast();
                vr.vc.stats = iio.p2.cast();
            }
            host_try(|eb| unsafe { sift_f2_pg_horizon_vac_begin_try(vr.rel, eb) })?;
            host_try(|eb| unsafe { sift_r3_stage_flush(vr.rel, eb) })?;
            let mut m2 = SiftColMetaPageData::default();
            host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(vr.rel, &mut m2, eb) })?;
            let (raw_e, _) = if m2.partdir_root_blk == INVALID_BLOCK_NUMBER {
                (Vec::new(), 0)
            } else {
                collect_range_inner(
                    vr.rel,
                    m2.partdir_root_blk,
                    m2.partdir_level as u16,
                    None,
                    None,
                    false,
                )?
            };
            vr.entries = raw_e
                .into_iter()
                .map(|e| unsafe { core::ptr::read(ptr::from_ref(&e).cast()) })
                .collect();
            d2_op(
                18,
                &mut CSiftF2PgIo {
                    p0: vr.rel,
                    a: 1,
                    ..Default::default()
                },
            )?;
            let mut nb_io = CSiftF2PgIo {
                p0: vr.rel,
                ..Default::default()
            };
            c_op(6, &mut nb_io)?;
            vr.vc.nblocks = nb_io.a;
            vr.vc.parts_total = vr.entries.iter().map(|e| e.nparts as c_int).sum();
            host_try(|eb| unsafe {
                sift_f2s3_chk_mcxt_create_try(
                    c"sift table vacuum partition".as_ptr(),
                    &mut vr.pcx,
                    eb,
                )
            })?;
            vr.rb = unsafe { sift_vacuum_rewrite_budget(vr.ag) };
            if vr.em && vr.entries.len() > 1 {
                let mut wb: Box<CSiftMaintWindow> = Box::new(unsafe { zeroed() });
                wb.horizon = vr.old_fx;
                wb.raw = vr.raw_o;
                wb.target = vr.tgt_fx;
                wb.aggressive = vr.ag;
                wb.keep_dead = vr.kd;
                let cut = unsafe { sift_f2_store_cut(vr.store.cast()) };
                wb.cut = unsafe { core::ptr::read(ptr::from_ref(&cut).cast()) };
                vr.win_buf = Some(wb);
            }
            io.i0 = vr.entries.len() as i32;
            io.a = vr.old_fx;
            io.b = vr.rb;
            io.b0 = vr.win_buf.is_some();
            io.b1 = vr.ski;
        }
        21 => io.b0 = unsafe { sift_maint_step_spent(sift_f2_step_budget()) },
        22 => vc_collect_part(vr, io.i0 as usize)?,
        23 => {
            let (mut pending, mut idef, mut asw) = (0u32, false, false);
            d2_op(
                18,
                &mut CSiftF2PgIo {
                    a: 3,
                    b: 1,
                    c: 1,
                    ..Default::default()
                },
            )?;
            unsafe {
                sift_rs_f2_vac_batch_stats(
                    vr.vc.rs_batch,
                    &mut pending,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if pending > 0 && !unsafe { sift_maint_step_spent(sift_f2_step_budget()) } {
                let pr = unsafe {
                    sift_tbl_vm_orphan_prep(
                        vr.rel,
                        CFullTransactionId { value: vr.raw_o },
                        ptr::from_mut(&mut vr.seen).cast(),
                    )
                };
                idef = !vc_flush(&mut vr.vc, pr)?;
                asw = !idef && unsafe { sift_tbl_vm_orphan_prep_complete(pr) };
                unsafe { sift_tbl_vm_orphan_prep_free(pr) };
            }
            d2_op(
                18,
                &mut CSiftF2PgIo {
                    a: 2,
                    b: PROGRESS_VACUUM_PHASE_VACUUM_HEAP,
                    ..Default::default()
                },
            )?;
            if vr.ag {
                unsafe { sift_tbl_rowlock_clear_lockers(vr.rel) };
            }
            vr.oldest_mxact = unsafe { sift_tbl_rowlock_vacuum_mxid(vr.rel, vr.oldest_mxact) };
            if vr.tr {
                let _ = vc_reclaim_ex(vr.rel, true)?;
            }
            io.b0 = idef;
            io.b1 = asw;
        }
        24 => {
            let oc = unsafe { sift_r3_mcxt_switch(vr.pcx) };
            let cand = vr.entries[io.i0 as usize];
            let res = (|| -> Result<u64, SiftError> {
                host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
                if let Some(e) = crate::r3_tbl2_ffi::pg_leaf::find_manifest_entry_res(
                    vr.rel,
                    cand.part_id,
                    cand.key_lo.as_ptr(),
                )? {
                    vc_part_old(vr.rel, &e, vr.old_fx)
                } else {
                    Ok(vr.old_fx)
                }
            })();
            unsafe {
                sift_r3_mcxt_switch(oc);
                pg_mcxt_reset(vr.pcx);
            }
            io.a = res?;
        }
        25 => {
            let wb = vr.win_buf.as_mut().unwrap();
            let idxs = io.cp.cast::<i32>();
            let defs = io.p.cast::<bool>();
            wb.n = io.i0;
            unsafe {
                for j in 0..io.i0 as usize {
                    wb.entries[j] = vr.entries[*idxs.add(j) as usize];
                }
                io.b0 = sift_maint_window(vr.rel, ptr::from_mut(&mut **wb).cast());
                if io.b0 {
                    for j in 0..io.i0 as usize {
                        *defs.add(j) = wb.steps[j] != 0;
                    }
                }
            }
        }
        26 => {
            let oc = unsafe { sift_r3_mcxt_switch(vr.pcx) };
            let cand = vr.entries[io.i0 as usize];
            io.b0 = unsafe {
                sift_vac_settle(
                    vr.rel,
                    vr.store.cast(),
                    &cand,
                    CFullTransactionId { value: vr.old_fx },
                    CFullTransactionId { value: vr.raw_o },
                    CFullTransactionId { value: vr.tgt_fx },
                    vr.ag,
                    vr.kd,
                    &mut io.a,
                )
            };
            unsafe {
                sift_r3_mcxt_switch(oc);
                pg_mcxt_reset(vr.pcx);
            }
        }
        27 => d2_op(
            18,
            &mut CSiftF2PgIo {
                a: 5,
                i0: i64::from(vr.vc.nblocks) * i64::from(io.i0) / i64::from(io.i1.max(1)),
                ..Default::default()
            },
        )?,
        28 => {
            let h = if io.a < vr.old_fx { io.a } else { 0 };
            d2_op(
                15,
                &mut CSiftF2PgIo {
                    p0: vr.rel,
                    u0: h,
                    ..Default::default()
                },
            )?;
            d2_op(
                17,
                &mut CSiftF2PgIo {
                    p0: vr.rel,
                    b: io.a as u32,
                    c: vr.oldest_mxact,
                    b0: false,
                    ..Default::default()
                },
            )?;
        }
        29 => unsafe { sift_vacuum_say_deferred(vr.elevel, vr.rb) },
        30 => {
            let (idef, asw) = (io.b0, io.b1);
            let mut tot_dead = 0u64;
            unsafe { sift_f2_tier_maintain(vr.rel, vr.store.cast(), vr.old_fx, vr.kd) };
            let vm_ok = unsafe {
                sift_tbl_vm_vacuum_opts(
                    vr.rel,
                    CFullTransactionId { value: vr.raw_o },
                    CFullTransactionId { value: vr.frz_fx },
                    vr.vc.indexes,
                    vr.vc.nindexes,
                    vr.vc.stats,
                    vr.bs,
                    asw,
                    crate::r3_tbl2_ffi::tbl_vm::CVmOrphanSeen {
                        orphans: vr.seen.orphans,
                        swept: vr.seen.swept,
                        made: vr.seen.made,
                    },
                    vr.ski,
                )
            };
            io.b0 = idef || !vm_ok;
            unsafe {
                sift_rs_f2_vac_batch_stats(
                    vr.vc.rs_batch,
                    ptr::null_mut(),
                    &mut tot_dead,
                    ptr::null_mut(),
                )
            };
            let mut mt0 = SiftColMetaPageData::default();
            host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(vr.rel, &mut mt0, eb) })?;
            let dc = !vr.em || tot_dead > 0 || asw || mt0.manifest_version != vr.mbef;
            if dc {
                d2_op(
                    14,
                    &mut CSiftF2PgIo {
                        p0: vr.rel,
                        p1: vr.vc.indexes.cast(),
                        p2: vr.vc.stats.cast(),
                        cp0: vr.bs,
                        a: vr.vc.nindexes as u32,
                        u0: mt0.total_rows,
                        ..Default::default()
                    },
                )?;
            }
            if !vr.ski {
                d2_op(
                    13,
                    &mut CSiftF2PgIo {
                        p0: vr.rel,
                        p1: vr.vc.indexes.cast(),
                        a: vr.vc.nindexes as u32,
                        b0: false,
                        ..Default::default()
                    },
                )?;
            }
            if unsafe { (*vr.store).nscopes } > 0 {
                let _ = unsafe { sift_f2_scope_refresh(vr.rel) };
            }
            d2_op(
                18,
                &mut CSiftF2PgIo {
                    a: 2,
                    b: PROGRESS_VACUUM_PHASE_FINAL_CLEANUP,
                    ..Default::default()
                },
            )?;
            if dc {
                let mut m_meta = SiftColMetaPageData::default();
                host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(vr.rel, &mut m_meta, eb) })?;
                let (m2, _) = if m_meta.partdir_root_blk == INVALID_BLOCK_NUMBER {
                    (Vec::new(), 0)
                } else {
                    collect_range_inner(
                        vr.rel,
                        m_meta.partdir_root_blk,
                        m_meta.partdir_level as u16,
                        None,
                        None,
                        false,
                    )?
                };
                let mut lo = vr.old_fx;
                for e in &m2 {
                    host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
                    lo = vc_part_old(
                        vr.rel,
                        unsafe { &*ptr::from_ref(e).cast::<CSiftPartitionEntry>() },
                        lo,
                    )?;
                }
                let h = if lo < vr.old_fx { lo } else { 0 };
                d2_op(
                    15,
                    &mut CSiftF2PgIo {
                        p0: vr.rel,
                        u0: h,
                        ..Default::default()
                    },
                )?;
                let mut mt = SiftColMetaPageData::default();
                host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(vr.rel, &mut mt, eb) })?;
                let mut nb_io = CSiftF2PgIo {
                    p0: vr.rel,
                    ..Default::default()
                };
                c_op(6, &mut nb_io)?;
                let (mut av, mut af, mut avf) = (0u32, 0u32, 0.0f64);
                unsafe { sift_tbl_vm_fractions(vr.rel, nb_io.a, &mut av, &mut af, &mut avf) };
                let live = mt.total_rows.saturating_sub(mt.total_dead);
                d2_op(
                    17,
                    &mut CSiftF2PgIo {
                        p0: vr.rel,
                        a: nb_io.a,
                        b: lo as u32,
                        c: vr.oldest_mxact,
                        u0: live,
                        u1: (u64::from(af) << 32) | u64::from(av),
                        u2: mt.total_dead,
                        b0: true,
                        ..Default::default()
                    },
                )?;
            }
        }
        31 => unsafe { sift_horizon_vacuum_read_end(vr.rel) },
        32 => {
            unsafe { sift_f2s_bridge_prune(vr.rel) };
            d2_op(
                18,
                &mut CSiftF2PgIo {
                    a: 2,
                    b: PROGRESS_VACUUM_PHASE_TRUNCATE,
                    ..Default::default()
                },
            )?;
            let qb = unsafe { sift_fsm_stats_fast(vr.rel) }.quarantine_blocks;
            if !(vr.tr && qb > 0 && vc_reclaim_ex(vr.rel, false)?) {
                let _ = unsafe { sift_fsm_reclaim(vr.rel) };
            }
            if vr.tr && !unsafe { sift_maint_step_spent(sift_f2_step_budget()) } {
                unsafe {
                    sift_colz_thread_fini();
                    sift_mem_trim_os();
                }
                let st = store_open_impl(vr.rel)?;
                let gcut = if vr.em || unsafe { sift_maint_step_active() } {
                    vr.gbef
                } else {
                    0
                };
                let _ = unsafe {
                    sift_f2_tail_relocate_ex(
                        vr.rel,
                        st.cast(),
                        vr.old_fx,
                        i64::MIN,
                        false,
                        vr.kd,
                        gcut,
                        ptr::null_mut(),
                    )
                };
                let _ = unsafe { sift_fsm_tail_shrink(vr.rel, false) };
            }
            io.b0 = !vr.ski && !io.b0 && !unsafe { sift_maint_step_spent(sift_f2_step_budget()) };
            let mut meta = SiftColMetaPageData::default();
            host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(vr.rel, &mut meta, eb) })?;
            let (mut td, mut nb) = (0u64, 0i32);
            unsafe {
                sift_rs_f2_vac_batch_stats(vr.vc.rs_batch, ptr::null_mut(), &mut td, &mut nb)
            };
            if td > 0 || meta.manifest_version != vr.mbef {
                unsafe { sift_col_meta_note_ok(vr.rel, SIFT_JOB_VACUUM, vr.t0, false) };
            }
            d2_op(
                18,
                &mut CSiftF2PgIo {
                    p0: vr.rel,
                    p1: vr.trace_buf.as_mut_ptr().cast(),
                    a: 8,
                    b: vr.elevel as u32,
                    c: nb as u32,
                    u0: td,
                    u1: meta.total_rows.saturating_sub(meta.total_dead),
                    u2: meta.total_dead,
                    ..Default::default()
                },
            )?;
            d2_op(
                18,
                &mut CSiftF2PgIo {
                    a: 6,
                    ..Default::default()
                },
            )?;
            host_try(|eb| unsafe { sift_r3_l0_pace_pay_try(eb) })?;
        }
        33 => {
            if !vr.pcx.is_null() {
                unsafe { pg_mcxt_delete(vr.pcx) };
                vr.pcx = ptr::null_mut();
            }
            vr.win_buf = None;
            unsafe {
                sift_rs_f2_vac_batch_free(vr.vc.rs_batch);
                sift_f2_pin_cache_off(false);
            }
            if vr.vhold {
                let mut rid = 0u32;
                unsafe {
                    sift_f2_pg_rel_info(
                        vr.rel,
                        ptr::null_mut(),
                        &mut rid,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                    sift_maint_rel_vacuum_end(rid, io.b0, false);
                }
            }
            if vr.bown {
                unsafe {
                    sift_maint_step_end();
                    sift_f2_pace_reset();
                }
            }
            unsafe { sift_mem_trim_os() };
        }
        _ => {}
    }

    Ok(())
}

pub(crate) unsafe fn vac_dead_tids_try(
    vcp: *mut c_void,
    tids: *const u64,
    nt: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let vc = unsafe { &mut *vcp.cast::<VacCtx>() };
        let mut mx = vc_max_t(vc.nindexes);
        let mut i = 0u32;
        while i < nt {
            if mx == 0 {
                let _ = unsafe {
                    sift_maint_step_can_write_est(
                        sift_f2_step_budget(),
                        tbl_vacuum_tid_cost(vc.nindexes),
                        false,
                    )
                };
                break;
            }
            i +=
                unsafe { sift_rs_f2_vac_batch_push(vc.rs_batch, tids.add(i as usize), nt - i, mx) };
            if i < nt {
                if !vc_flush(vc, ptr::null())? {
                    break;
                }
                mx = vc_max_t(vc.nindexes);
            }
        }
        let (mut ntids, mut tot, mut batches) = (0u32, 0u64, 0i32);
        unsafe { sift_rs_f2_vac_batch_stats(vc.rs_batch, &mut ntids, &mut tot, &mut batches) };
        if mx > 0 {
            d2_op(
                18,
                &mut CSiftF2PgIo {
                    a: 4,
                    b: batches as u32,
                    u0: tot + u64::from(ntids),
                    u1: u64::from(ntids) * 8,
                    u2: vc_max_b(),
                    ..Default::default()
                },
            )?;
        }
        Ok(())
    })
}

struct ChunkRunCtx {
    r: *mut c_void,
    s: *mut CSiftF2Store,
    e: *const CSiftPartitionEntry,
    kd: bool,
    ox: u64,
    rl: *mut u64,
    err: Option<SiftError>,
}

unsafe extern "C" fn vc_chunk_run_cb(
    ctx: *mut c_void,
    gens: *const u64,
    k: c_int,
    out: u64,
) -> bool {
    let c = unsafe { &mut *ctx.cast::<ChunkRunCtx>() };
    let rl = unsafe { &mut *c.rl };
    if *rl == 0 || unsafe { sift_maint_step_spent(sift_f2_step_budget()) } {
        return false;
    }
    if let Err(e) = host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) }) {
        c.err = Some(e);
        return false;
    }
    if !unsafe { sift_f2_vac_can_rewrite(out, k) } {
        return false;
    }
    let wr = vc_cmp_grp(c.r, c.s, c.e, gens, k, false, false, c.kd, c.ox);
    *rl = rl.saturating_sub(wr);
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn vac_compact_chunks_try(
    r: *mut c_void,
    s: *mut c_void,
    e: *const c_void,
    pts: *const c_void,
    np: c_int,
    gens: *const u64,
    ng: c_int,
    kd: bool,
    ox_u: u64,
    rl: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut inp = Vec::with_capacity(np.max(0) as usize);
        for i in 0..np.max(0) as usize {
            let d = unsafe { &*pts.cast::<CSiftPartDesc>().add(i) };
            inp.push(CVacPartInput {
                part_gen: d.part_gen,
                nbytes: d.nbytes,
                part_mem: unsafe { sift_vac_part_mem(ptr::from_ref(d).cast()) },
                min_xid: d.min_xid,
                key_lo: d.key_lo,
                key_hi: d.key_hi,
            });
        }
        let mut ctx = ChunkRunCtx {
            r,
            s: s.cast(),
            e: e.cast(),
            kd,
            ox: ox_u,
            rl,
            err: None,
        };
        unsafe {
            sift_rs_f2_vac_plan_chunks(
                if inp.is_empty() {
                    ptr::null()
                } else {
                    inp.as_ptr().cast()
                },
                np,
                gens,
                ng,
                sift_f2_vac_output_budget(),
                sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2) as u64,
                Some(vc_chunk_run_cb),
                ptr::from_mut(&mut ctx).cast(),
            );
        }
        if let Some(err) = ctx.err {
            return Err(err);
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vac_stage(
    r: *mut c_void,
    s: *mut c_void,
    c: *const CSiftPartitionEntry,
    o: CFullTransactionId,
    ro: CFullTransactionId,
    t: CFullTransactionId,
    l: *mut u64,
    pl: *mut bool,
    df: *mut bool,
) -> bool {
    let mut vs = VacStageCtx {
        rel: r,
        st: s.cast(),
        cand: unsafe { *c },
        oldest: o.value,
        raw_o: ro.value,
        target: t.value,
        pool: CSiftSpoolPool { budget: 0, used: 0 },
        runs: unsafe { zeroed() },
        entry: unsafe { zeroed() },
        ver: 0,
        ds: 0.0,
        old_cx: ptr::null_mut(),
        keep: ptr::null_mut(),
        ord: ptr::null_mut(),
        grp: ptr::null_mut(),
        cur: unsafe { zeroed() },
        pg: unsafe { zeroed() },
        pk: 0,
        b: None,
        ord_at: 0,
        ord_len: 0,
        cur_it: unsafe { zeroed() },
    };
    unsafe { sift_vac_stage_run_c(r, ptr::from_mut(&mut vs).cast(), l, pl, df) }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vac_settle(
    r: *mut c_void,
    s: *mut c_void,
    c: *const CSiftPartitionEntry,
    o: CFullTransactionId,
    rw: CFullTransactionId,
    t: CFullTransactionId,
    ag: bool,
    kd: bool,
    l: *mut u64,
) -> bool {
    let mut sc = VacSettleCtx {
        rel: r,
        st: s.cast(),
        cand: unsafe { *c },
        old: o.value,
        raw: rw.value,
        tgt: t.value,
        ag,
        kd,
        entry: unsafe { zeroed() },
        pts: Vec::new(),
        meta: Vec::new(),
        shc: unsafe { zeroed() },
    };
    unsafe { sift_vac_settle_run_c(r, ptr::from_mut(&mut sc).cast(), kd, l) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_vacuum_entry(
    r: *mut c_void,
    params: *const c_void,
    bs: *mut c_void,
    em: bool,
) {
    let mut vr = VacRunCtx {
        rel: r,
        params,
        bs,
        em,
        ag: false,
        kd: false,
        tr: false,
        ski: false,
        fs: false,
        vhold: false,
        bown: false,
        store: ptr::null_mut(),
        cutoffs_buf: [0; 64],
        oldest_mxact: 0,
        old_fx: 0,
        raw_o: 0,
        frz_fx: 0,
        tgt_fx: 0,
        vc: VacCtx {
            cx: ptr::null_mut(),
            rel: r,
            indexes: ptr::null_mut(),
            nindexes: 0,
            stats: ptr::null_mut(),
            strategy: bs,
            rs_batch: ptr::null_mut(),
            parts_done: 0,
            parts_total: 0,
            nblocks: 0,
        },
        entries: Vec::new(),
        elevel: 13,
        trace_buf: [0; 128],
        t0: 0,
        mbef: 0,
        gbef: 0,
        rb: 0,
        seen: CSiftVmOrphanSeen::default(),
        pcx: ptr::null_mut(),
        win_buf: None,
    };
    unsafe { sift_tbl_f2_vacuum_run_c(r, ptr::from_mut(&mut vr).cast()) };
}
