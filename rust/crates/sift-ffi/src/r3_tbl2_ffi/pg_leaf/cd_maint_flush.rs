use super::*;

/* ---- Flush / Relocate / Fallback (`cd_flush.rs` + `sift_delta_writer`) ---- */

pub(crate) unsafe fn cdf_item_part_id(cd_p: *const c_void, ord: *const c_int, idx: c_int) -> u64 {
    let cd = unsafe { &*cd_p.cast::<CSiftColDeltaStage>() };
    let i = unsafe { *ord.add(idx as usize) } as usize;
    unsafe { (*cd.items.add(i)).part_id }
}

pub(crate) unsafe fn cdf_conflict_in_try(
    rel: *mut c_void,
    p: *const u32,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { sift_stage_conflict_in(rel, p.cast_mut(), n) };
        Ok(())
    })
}

pub(crate) unsafe fn cdf_compact_stage_try(
    cd_p: *mut c_void,
    pr: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cd = unsafe { &*cd_p.cast::<CSiftColDeltaStage>() };
        let before = if !cd.records.is_null() {
            let mut mio = CSiftF2PgIo {
                a: 4,
                p1: cd.records.cast(),
                ..Default::default()
            };
            let _ = cd_op(8, &mut mio);
            mio.u0 as usize
        } else {
            0
        };
        if !pr && cd.bytes != 0 {
            return Err(SiftError::invariant(
                "a full column delta flush left staged records",
            ));
        }
        unsafe { sift_col_delta_stage_compact(cd_p.cast()) };
        if before > 0 {
            let after = if !cd.records.is_null() {
                let mut mio = CSiftF2PgIo {
                    a: 4,
                    p1: cd.records.cast(),
                    ..Default::default()
                };
                let _ = cd_op(8, &mut mio);
                mio.u0 as usize
            } else {
                0
            };
            if before > after {
                unsafe { sift_mem_release_os(before - after) };
            }
        }
        unsafe { sift_mem_trim_if_free(256 * 1024) };
        Ok(())
    })
}

fn cdf_relocate_stale(
    rel: *mut c_void,
    st: *mut c_void,
    ts: *mut c_void,
    cd_p: *mut CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
    parts: &[CSiftPartDesc],
    mgen: u64,
) -> Result<c_int, SiftError> {
    let mut rfl = 0u8;
    unsafe {
        sift_f2_pg_rel_info(
            rel,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut rfl,
        )
    };
    let is_idx = (rfl & (1 << 4)) != 0;
    let live = unsafe { sift_col_delta_sorted_gens(parts.as_ptr().cast(), parts.len() as c_int) };
    let mut moved = 0i32;
    let cd = unsafe { &mut *cd_p };
    let run = (|| -> Result<c_int, SiftError> {
        for k in lo..hi {
            host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
            let oi = unsafe { *ord.add(k as usize) };
            let it = unsafe { &mut *cd.items.add(oi as usize) };
            let mut h: CSiftColDeltaEntryHdr = unsafe { core::ptr::read(it.rec.cast()) };
            if unsafe {
                sift_rs_all_gens_present_sorted(&h.part_gen, 1, live, parts.len() as c_int)
            } {
                it.manifest_gen = mgen;
                continue;
            }
            let mut loc: CSiftF2Loc = unsafe { zeroed() };
            let found = if is_idx {
                unsafe {
                    sift_cdi_locate_published(
                        rel,
                        st.cast(),
                        ts.cast(),
                        it.anchor_tid,
                        ptr::from_mut(&mut loc).cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )
                }
            } else {
                unsafe {
                    locate_checked_packed_res(
                        rel,
                        st.cast(),
                        h.tid(),
                        ptr::null(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::from_mut(&mut loc).cast(),
                        ptr::null_mut(),
                    )?
                }
            };
            if !found {
                unsafe { sift_col_delta_stage_release(cd_p, oi) };
                continue;
            }
            let gb = unsafe { &*loc.gb.cast::<CSiftF2GranuleBuf>() };
            h.part_gen = unsafe { (*gb.pin).part_gen };
            h.granule_id = gb.granule_id;
            h.row_ordinal = loc.row;
            unsafe { core::ptr::write(it.rec.cast(), h) };
            if loc.entry.part_id != it.part_id {
                unsafe { sift_col_delta_stage_book(cd_p, it, -i64::from(h.rec_bytes), -1) };
                it.part_id = loc.entry.part_id;
                it.manifest_gen = loc.entry.manifest_gen;
                it.key_lo = loc.entry.key_lo;
                unsafe { sift_col_delta_stage_book(cd_p, it, i64::from(h.rec_bytes), 1) };
                moved += 1;
            } else {
                it.manifest_gen = loc.entry.manifest_gen;
            }
            unsafe { sift_f2_gbuf_unref(loc.gb.cast()) };
        }
        Ok(moved)
    })();
    if !live.is_null() {
        unsafe { sift_host_free(live.cast()) };
    }
    run
}

fn cdf_append_locked(
    rel: *mut c_void,
    e: &CSiftPartitionEntry,
    b: *mut CSiftColDeltaBatch,
    next: u64,
    out: *mut CSiftColDeltaAnchor,
) -> Result<u32, SiftError> {
    let raw_a = unsafe { sift_manifest_read_col_delta(rel, ptr::from_ref(e).cast()) };
    let mut a: CSiftColDeltaAnchor = unsafe { core::ptr::read(ptr::from_ref(&raw_a).cast()) };
    let mut maxp = unsafe {
        crate::c_host::sift_host_limit_get(
            c"col_delta_max_pages".as_ptr(),
            i64::from(SIFT_COL_DELTA_MAX_PAGES),
        )
    } as u32;
    let mut rfl = 0u8;
    unsafe {
        sift_f2_pg_rel_info(
            rel,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut rfl,
        )
    };
    if (rfl & (1 << 4)) != 0 {
        let pc = cd_index_max_pages(e.total_bytes, maxp);
        if pc < maxp {
            let mut xio = CSiftF2PgIo {
                a: 2,
                ..Default::default()
            };
            let _ = lock_op(8, &mut xio);
            let tg = if xio.u0 != 0 {
                xio.u0
            } else {
                unsafe { sift_f2d_read_next_fxid() }
            };
            let hz = unsafe { sift_horizon(rel) };
            if hz < tg {
                maxp = pc;
            }
        }
    }
    let mut d = DiskChainRs::new(rel, ptr::from_ref(e), ptr::null_mut());
    let w = unsafe { sift_col_delta_disk_writer(ptr::from_mut(&mut d).cast()) };
    let rem = unsafe {
        sift_col_delta_chain_append(
            ptr::from_ref(&w).cast(),
            ptr::from_mut(&mut a).cast(),
            b.cast(),
            next,
            maxp,
        )
    };
    unsafe { *out = a };
    Ok(rem)
}

fn cdf_table_fallback(
    rel: *mut c_void,
    store_p: *mut c_void,
    cd_p: *const CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
) -> Result<(), SiftError> {
    let store = unsafe { &*store_p.cast::<CSiftF2Store>() };
    let mut ts = ptr::null_mut();
    host_try(|eb| unsafe {
        sift_r3_stage_get(rel, ptr::from_ref(&store.spec).cast(), &mut ts, eb)
    })?;
    let mut fb_io = CSiftF2PgIo {
        a: 0,
        p0: rel,
        ..Default::default()
    };
    cd_op(6, &mut fb_io)?;
    let fb_ctx = fb_io.p1;
    let fs = fb_io.p2;
    let vs = fb_io.p3;
    let natts = fb_io.b as usize;
    let cur = unsafe { sift_r3_mcxt_current() };
    let rcx = crate::r3_tbl2_ffi::pg_leaf::alloc_mcxt(cur, c"sift col_delta fallback row")?;
    let ncols = store.ncols.max(1) as usize;
    let mut cells = vec![unsafe { zeroed::<CSiftCell>() }; ncols];
    let mut elem = if store.has_groups {
        vec![ptr::null_mut::<CSiftCell>(); ncols]
    } else {
        Vec::new()
    };
    let mut remap = std::collections::HashMap::<u64, u64>::new();
    let (mut rid, mut sub, mut is_temp, mut vm_rmgr) = (0u32, 0u32, false, false);
    unsafe { dml_rel_ctx(rel, &mut rid, &mut sub, &mut is_temp, &mut vm_rmgr) };
    let cd = unsafe { &*cd_p };
    let run = (|| -> Result<(), SiftError> {
        for k in lo..hi {
            let it = unsafe { &*cd.items.add((*ord.add(k as usize)) as usize) };
            if it.rec.is_null() {
                continue;
            }
            host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
            let h: CSiftColDeltaEntryHdr = unsafe { core::ptr::read(it.rec.cast()) };
            let mut by: CStageBy = unsafe { zeroed() };
            by.xid = h.xmin;
            by.cid = h.cid;
            by.sub = it.subxid;
            let ot = h.tid();
            let mut ct = ot;
            while let Some(&nx) = remap.get(&ct) {
                ct = nx;
            }
            let mut loc: CSiftF2Loc = unsafe { zeroed() };
            let mut found = false;
            host_try(|eb| unsafe {
                sift_rs_f2_locate_cached_read(
                    rel,
                    store_p,
                    ct,
                    ptr::from_mut(&mut loc).cast(),
                    &mut found,
                    eb,
                )
            })?;
            if !found {
                continue;
            }
            loc.gb = hold_gbuf_try(loc.gb)?;
            let rs = unsafe { row_state_at_inner(rel, ct, ptr::from_ref(&loc).cast())? };
            if (unsafe { sift_f2_pg_xid_flags(rs.xmax) } & 1) != 0 {
                unsafe { sift_f2_gbuf_unhold(loc.gb) };
                continue;
            }
            let old = unsafe { sift_r3_mcxt_switch(rcx) };
            let row_res = (|| -> Result<(), SiftError> {
                if !unsafe {
                    sift_tbl_f2_store_locked_row(rel, store_p, ptr::from_mut(&mut loc).cast(), fs)
                } {
                    unsafe { sift_f2_gbuf_unhold(loc.gb) };
                    return Ok(());
                }
                let mut f_io = CSiftF2PgIo {
                    p1: fs,
                    ..Default::default()
                };
                d_op(1, &mut f_io)?;
                unsafe { sift_f2_gbuf_unhold(loc.gb) };
                cd_op(
                    6,
                    &mut CSiftF2PgIo {
                        a: 1,
                        p1: fb_ctx,
                        p2: fs,
                        p3: vs,
                        ..Default::default()
                    },
                )?;
                let mut v_io = CSiftF2PgIo {
                    p1: vs,
                    ..Default::default()
                };
                d_op(1, &mut v_io)?;
                let vals = v_io.p2.cast::<usize>();
                let nulls = v_io.p3.cast::<bool>();
                let mut ok = [0u8; SIFT_BOUND_BYTES];
                let nks = (store.spec.nsort.max(0) as usize).min(SIFT_BOUND_COMPS);
                if nks == 0 {
                    host_try(|eb| unsafe {
                        sift_r3_row_key(
                            ptr::from_ref(&store.spec).cast(),
                            ptr::null(),
                            ct,
                            true,
                            ok.as_mut_ptr(),
                            eb,
                        )
                    })?;
                } else {
                    let mut kc = vec![unsafe { zeroed::<CSiftCell>() }; ncols];
                    for i in 0..nks {
                        let l = usize::from(unsafe { *store.spec.sort_cols.add(i) });
                        let a = c_int::from(unsafe { *store.leaf_attno.add(l) });
                        let au = (a - 1) as usize;
                        kc[l].isnull = unsafe { *nulls.add(au) };
                        if !kc[l].isnull {
                            d_op(
                                10,
                                &mut CSiftF2PgIo {
                                    p1: vs,
                                    p2: ptr::from_mut(&mut kc[l]).cast(),
                                    cp0: store_p,
                                    a: a as u32,
                                    u0: unsafe { *vals.add(au) } as u64,
                                    ..Default::default()
                                },
                            )?;
                        }
                    }
                    host_try(|eb| unsafe {
                        sift_r3_row_key(
                            ptr::from_ref(&store.spec).cast(),
                            kc.as_ptr().cast(),
                            ct,
                            true,
                            ok.as_mut_ptr(),
                            eb,
                        )
                    })?;
                }
                let mut p: *const u8 = unsafe { it.rec.add(size_of::<CSiftColDeltaEntryHdr>()) };
                let end: *const u8 = unsafe { it.rec.add(usize::from(h.rec_bytes)) };
                for _ in 0..h.ncols {
                    let mut pt: CSiftColDeltaPatch = unsafe { zeroed() };
                    p = unsafe { sift_col_delta_decode_col(p, end, ptr::from_mut(&mut pt).cast()) };
                    if p.is_null() {
                        return Err(SiftError::invariant(
                            "invalid staged column delta record in fallback",
                        ));
                    }
                    let a = c_int::from(pt.attnum);
                    if a >= 1 && (a as usize) <= natts {
                        let au = (a - 1) as usize;
                        if (pt.flags & SIFT_CDCOL_IS_NULL) != 0 {
                            unsafe {
                                *nulls.add(au) = true;
                                *vals.add(au) = 0;
                            }
                        } else {
                            let lf = unsafe { *store.att_first.add(a as usize) };
                            let sc = if lf >= 0 {
                                unsafe { *store.scales.add(lf as usize) }
                            } else {
                                0
                            };
                            let mut pio = CSiftF2PgIo {
                                a: 3,
                                p0: rel,
                                p1: vs,
                                p2: ptr::from_mut(&mut pt).cast(),
                                p3: rcx,
                                cp0: store_p,
                                b: a as u32,
                                c: (u32::from((pt.flags & SIFT_CDCOL_KIND_MASK) >> 1) << 8)
                                    | u32::from(sc),
                                ..Default::default()
                            };
                            cd_op(4, &mut pio)?;
                            unsafe {
                                *nulls.add(au) = false;
                                *vals.add(au) = pio.u0 as usize;
                            }
                        }
                    }
                }
                let (nt, nip) = crate::r3_tbl2_ffi::pg_leaf::tid_next_packed(
                    rel, rid, sub, is_temp, vm_rmgr, store_p,
                )?;
                let mut nk = [0u8; SIFT_BOUND_BYTES];
                unsafe {
                    sift_f2_store_pack_row(
                        rel,
                        store_p.cast(),
                        rcx,
                        ptr::from_ref(&nip).cast(),
                        vals.cast(),
                        nulls.cast(),
                        true,
                        cells.as_mut_ptr(),
                        if elem.is_empty() {
                            ptr::null_mut()
                        } else {
                            elem.as_mut_ptr()
                        },
                        nk.as_mut_ptr(),
                    );
                }
                crate::r3_tbl2_ffi::pg_leaf::stage_add_packed(
                    rel,
                    ts,
                    nk.as_ptr(),
                    nt,
                    by,
                    cells.as_ptr().cast(),
                    if elem.is_empty() {
                        ptr::null()
                    } else {
                        elem.as_ptr().cast()
                    },
                )?;
                host_try(|eb| unsafe {
                    sift_r3_stage_delete_update(ts, ok.as_ptr(), ct, nt, by, eb)
                })?;
                unsafe {
                    sift_tbl_f2_record_update(rel, ct, nt, by.xid, by.cid);
                    sift_tbl_f2_publish_staged(
                        rel,
                        store_p,
                        nt,
                        core::ptr::read(ptr::from_ref(&by).cast()),
                        0,
                    );
                }
                d_op(
                    2,
                    &mut CSiftF2PgIo {
                        p1: vs,
                        u0: nt,
                        a: rid,
                        ..Default::default()
                    },
                )?;
                cd_op(
                    6,
                    &mut CSiftF2PgIo {
                        a: 2,
                        p1: fb_ctx,
                        p2: vs,
                        ..Default::default()
                    },
                )?;
                remap.insert(ot, nt);
                Ok(())
            })();
            unsafe {
                sift_r3_mcxt_switch(old);
                pg_mcxt_reset(rcx);
            }
            let _ = cd_op(
                6,
                &mut CSiftF2PgIo {
                    a: 3,
                    p1: fb_ctx,
                    p2: fs,
                    p3: vs,
                    ..Default::default()
                },
            );
            row_res?;
        }
        cd_op(
            6,
            &mut CSiftF2PgIo {
                a: 4,
                p1: fb_ctx,
                ..Default::default()
            },
        )
    })();
    let _ = cd_op(
        6,
        &mut CSiftF2PgIo {
            a: 5,
            p1: fb_ctx,
            ..Default::default()
        },
    );
    unsafe { pg_mcxt_delete(rcx) };
    let _ = (
        sift_stage_delete_sub,
        sift_stage_has_pending,
        sift_f2_gbuf_unref,
    );
    run
}

fn cdf_run_stable(
    rel: *mut c_void,
    e: &CSiftPartitionEntry,
    cd_p: *const CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
    locked: &mut CSiftPartitionEntry,
    preads: &mut u64,
) -> Result<bool, SiftError> {
    let mut found = false;
    host_try(|eb| unsafe {
        sift_r3_del_manifest_find_entry_try(
            rel,
            e.part_id,
            e.key_lo.as_ptr(),
            ptr::from_mut(locked).cast(),
            &mut found,
            eb,
        )
    })?;
    if !found {
        return Ok(false);
    }
    if locked.manifest_gen == e.manifest_gen {
        return Ok(true);
    }
    let parts = read_parts_vec(
        rel,
        unsafe { &*ptr::from_ref(locked).cast::<SiftPartitionEntry>() },
        None,
        None,
        None,
        None,
    )?
    .unwrap_or_default();
    let live = unsafe { sift_col_delta_sorted_gens(parts.as_ptr().cast(), parts.len() as c_int) };
    *preads += 1;
    let ok =
        unsafe { sift_rs_cdf_run_gens_in(cd_p.cast(), ord, lo, hi, live, parts.len() as c_int) };
    if !live.is_null() {
        unsafe { sift_host_free(live.cast()) };
    }
    Ok(ok)
}

#[allow(clippy::too_many_arguments)]
fn cdf_release_and_gate(
    cd_p: *mut CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_rs_cdf_release_run(cd_p, ord, lo, hi, eb) })?;
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 5,
            b: 0,
            ..Default::default()
        },
    );
    unsafe { sift_f2_pg_gate(SIFT_F2_GATE_COL_DELTA) };
    Ok(())
}

pub(crate) unsafe fn cdf_flush_part_try(
    rel: *mut c_void,
    store_p: *mut c_void,
    ts: *mut c_void,
    cd_p: *mut c_void,
    ord: *const c_int,
    mut lo: c_int,
    hi: c_int,
    next_u64: u64,
    mo: *mut c_int,
    re: *mut u64,
    pr: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cd = unsafe { &mut *cd_p.cast::<CSiftColDeltaStage>() };
        let first_it = unsafe { &*cd.items.add((*ord.add(lo as usize)) as usize) };
        let pid = first_it.part_id;
        let klo = first_it.key_lo;
        let mut anchor: CSiftColDeltaAnchor = unsafe { zeroed() };
        let (mut moved, mut pbytes) = (0i32, 0u64);
        let _ = cd_op(
            2,
            &mut CSiftF2PgIo {
                a: 4,
                b: 18,
                ..Default::default()
            },
        );
        unsafe {
            *re = 0;
            *pr = 0;
        }
        let is_idx = crate::r3_tbl2_ffi::pg_leaf::rel_is_index(rel);
        let mut done_early = false;
        for attempt in 0..SIFT_RETRY_TRIES {
            let mut e: CSiftPartitionEntry = unsafe { zeroed() };
            let mut locked: CSiftPartitionEntry = unsafe { zeroed() };
            let mut found = false;
            if attempt == 0 {
                host_try(|eb| unsafe {
                    sift_r3_del_manifest_find_entry_try(
                        rel,
                        pid,
                        klo.as_ptr(),
                        ptr::from_mut(&mut e).cast(),
                        &mut found,
                        eb,
                    )
                })?;
            }
            let fast = attempt == 0
                && found
                && unsafe { sift_rs_cdf_run_fast_check(cd_p.cast(), ord, lo, hi, e.manifest_gen) };
            if fast {
                moved = 0;
            } else {
                unsafe { *pr += 1 };
                let parts_opt = {
                    let _g = StructReadGuard::begin(rel)?;
                    host_try(|eb| unsafe {
                        sift_r3_del_manifest_find_entry_try(
                            rel,
                            pid,
                            klo.as_ptr(),
                            ptr::from_mut(&mut e).cast(),
                            &mut found,
                            eb,
                        )
                    })?;
                    if found {
                        read_parts_vec(
                            rel,
                            unsafe { &*ptr::from_ref(&e).cast::<SiftPartitionEntry>() },
                            None,
                            None,
                            None,
                            None,
                        )?
                    } else {
                        None
                    }
                };
                let hp = parts_opt.is_some();
                let parts_vec: Vec<CSiftPartDesc> = parts_opt
                    .unwrap_or_default()
                    .into_iter()
                    .map(|p| unsafe { core::ptr::read(ptr::from_ref(&p).cast()) })
                    .collect();
                moved = cdf_relocate_stale(
                    rel,
                    store_p,
                    ts,
                    cd,
                    ord,
                    lo,
                    hi,
                    &parts_vec,
                    e.manifest_gen,
                )?;
                if moved != 0 || !hp {
                    break;
                }
            }
            let mut b = CSiftColDeltaBatch::default();
            host_try(|eb| unsafe {
                sift_rs_cdf_build_batch(
                    cd_p.cast(),
                    ord,
                    lo,
                    hi,
                    next_u64,
                    ptr::from_mut(&mut b).cast(),
                    eb,
                )
            })?;
            unsafe { sift_f2_pg_gate(SIFT_F2_GATE_COL_DELTA_RUN) };
            pbytes = e.total_bytes;
            let mut stable = false;
            {
                let mut done = false;
                unsafe {
                    sift_part_lock_acquire(rel, pid as u32, SIFT_PART_CHANGE, SHARE_LOCK, false)
                };
                let share_res = (|| -> Result<(), SiftError> {
                    if b.nentries > 0 {
                        stable = cdf_run_stable(rel, &e, cd, ord, lo, hi, &mut locked, unsafe {
                            &mut *pr
                        })?;
                        if stable {
                            let raw_a = unsafe {
                                sift_manifest_read_col_delta(rel, ptr::from_ref(&locked).cast())
                            };
                            let a: CSiftColDeltaAnchor =
                                unsafe { core::ptr::read(ptr::from_ref(&raw_a).cast()) };
                            let mut dc = DiskChainRs::new(rel, &locked, ptr::null_mut());
                            done = unsafe {
                                sift_col_delta_disk_append_in_place(
                                    ptr::from_mut(&mut dc).cast(),
                                    &a,
                                    &mut b,
                                    CFullTransactionId { value: next_u64 },
                                )
                            };
                            anchor = a;
                        }
                    } else {
                        stable = true;
                    }
                    if done {
                        cdf_release_and_gate(cd_p.cast(), ord, lo, hi)?;
                    }
                    Ok(())
                })();
                unsafe { sift_part_lock_release(rel, pid as u32, SIFT_PART_CHANGE, SHARE_LOCK) };
                if let Err(err) = share_res {
                    let cap = b.cap as usize;
                    unsafe {
                        sift_col_delta_batch_free(ptr::from_mut(&mut b).cast());
                        sift_mem_release_os(cap);
                    }
                    return Err(err);
                }
                if done {
                    let cap = b.cap as usize;
                    unsafe {
                        sift_col_delta_batch_free(ptr::from_mut(&mut b).cast());
                        sift_mem_release_os(cap);
                    }
                    break;
                }
            }
            if stable {
                unsafe {
                    sift_part_lock_acquire(rel, pid as u32, SIFT_PART_CHANGE, EXCLUSIVE_LOCK, false)
                };
                let mut fallback_lo: Option<c_int> = None;
                let excl_res = (|| -> Result<(), SiftError> {
                    stable =
                        cdf_run_stable(rel, &e, cd, ord, lo, hi, &mut locked, unsafe { &mut *pr })?;
                    if stable {
                        let rem = if b.nentries == 0 {
                            0
                        } else {
                            cdf_append_locked(rel, &locked, &mut b, next_u64, &mut anchor)?
                        };
                        if rem > 0 {
                            let mut sp = hi;
                            host_try(|eb| unsafe {
                                sift_rs_cdf_split_fallback(
                                    cd_p.cast(),
                                    ord,
                                    lo,
                                    hi,
                                    rem,
                                    &mut sp,
                                    eb,
                                )
                            })?;
                            fallback_lo = Some(sp);
                            return Ok(());
                        }
                        cdf_release_and_gate(cd_p.cast(), ord, lo, hi)?;
                    }
                    Ok(())
                })();
                unsafe {
                    sift_part_lock_release(rel, pid as u32, SIFT_PART_CHANGE, EXCLUSIVE_LOCK)
                };
                let cap = b.cap as usize;
                unsafe {
                    sift_col_delta_batch_free(ptr::from_mut(&mut b).cast());
                    sift_mem_release_os(cap);
                }
                excl_res?;
                if let Some(sp) = fallback_lo {
                    lo = sp;
                    if is_idx {
                        unsafe { sift_cdi_fallback(rel, cd_p.cast(), ord, lo, hi) };
                    } else {
                        cdf_table_fallback(rel, store_p, cd, ord, lo, hi)?;
                    }
                    host_try(|eb| unsafe {
                        sift_rs_cdf_release_run(cd_p.cast(), ord, lo, hi, eb)
                    })?;
                    unsafe { *mo = 0 };
                    done_early = true;
                    break;
                }
            } else {
                let cap = b.cap as usize;
                unsafe {
                    sift_col_delta_batch_free(ptr::from_mut(&mut b).cast());
                    sift_mem_release_os(cap);
                }
            }
            if stable {
                break;
            }
            unsafe { *re += 1 };
        }
        if !done_early {
            if unsafe {
                sift_f2_fold_due(rel, core::ptr::read(ptr::from_ref(&anchor).cast()), pbytes)
            } {
                let hi_p = anchor.npages >= SIFT_COL_DELTA_FOLD_MAX_PAGES;
                unsafe {
                    sift_f2_maint_request_tier(
                        rel,
                        if hi_p {
                            SIFT_MK_COMPACT_PART
                        } else {
                            SIFT_MK_COMPACT_L2
                        },
                        if hi_p { SIFT_TIER_P1 } else { SIFT_TIER_P2 },
                        pid,
                        klo.as_ptr(),
                    );
                }
            }
            unsafe { *mo = moved };
        }
        let _ = (
            sift_fsm_note_orphans,
            cd_disk_release_and_free,
            sift_host_alloc,
            size_of::<CSiftStageColDelta>(),
        );
        Ok(())
    })
}
