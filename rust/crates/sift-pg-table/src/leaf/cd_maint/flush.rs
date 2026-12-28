use crate::leaf::cd_maint::*;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
/* ---- Flush / Relocate / Fallback (`cd_flush.rs` + `sift_delta_writer`) ---- */
pub unsafe fn cdf_item_part_id(cd_p: *const c_void, ord: *const c_int, idx: c_int) -> u64 {
    unsafe {
        let cd = &*cd_p.cast::<CSiftColDeltaStage>();
        let i = (*ord.add(idx as usize)) as usize;
        (*cd.items.add(i)).part_id
    }
}
pub unsafe fn cdf_conflict_in_try(
    rel: *mut sift_abi::HostRel,
    p: *const u32,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_stage_conflict_in(rel, p.cast_mut(), n) };
    Ok(())
}
pub unsafe fn cdf_compact_stage_try(
    cd_p: *mut c_void,
    pr: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cd = &*cd_p.cast::<CSiftColDeltaStage>();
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
        sift_col_delta_stage_compact(cd_p.cast());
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
                sift_mem_release_os(before - after);
            }
        }
        sift_mem_trim_if_free(256 * 1024);
        Ok(())
    }
}
struct CdfRelocateStaleArgs<'a0> {
    rel: *mut sift_abi::HostRel,
    st: *mut c_void,
    ts: *mut sift_abi::HostTransactionStage,
    cd_p: *mut CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
    parts: &'a0 [CSiftPartDesc],
    mgen: u64,
}
fn cdf_relocate_stale(
    CdfRelocateStaleArgs {
        rel,
        st,
        ts,
        cd_p,
        ord,
        lo,
        hi,
        parts,
        mgen,
    }: CdfRelocateStaleArgs<'_>,
) -> Result<c_int, SiftError> {
    unsafe {
        let rfl = crate::leaf::rel_flags(rel);
        let is_idx = (rfl & (1 << 4)) != 0;
        let live = sift_col_delta_sorted_gens(parts.as_ptr().cast(), parts.len() as i32);
        let mut moved = 0i32;
        let cd = &mut *cd_p;
        let run = (|| -> Result<c_int, SiftError> {
            for k in lo..hi {
                crate::leaf::check_interrupts()?;
                let oi = *ord.add(k as usize);
                let it = &mut *cd.items.add(oi as usize);
                let mut h: CSiftColDeltaEntryHdr = core::ptr::read(it.rec.cast());
                if sift_rs_all_gens_present_sorted(
                    opt_slice(&h.part_gen, 1.max(0) as usize),
                    opt_slice(live, (parts.len() as i32).max(0) as usize),
                ) {
                    it.manifest_gen = mgen;
                    continue;
                }
                let mut loc: CSiftF2Loc = FromZeros::new_zeroed();
                let found = if is_idx {
                    sift_cdi_locate_published(
                        rel,
                        st.cast(),
                        ts.cast(),
                        it.anchor_tid,
                        ptr::from_mut(&mut loc),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )
                } else {
                    locate_checked_packed_res(
                        rel,
                        st.cast(),
                        h.tid(),
                        ptr::null(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::from_mut(&mut loc),
                        ptr::null_mut(),
                    )?
                };
                if !found {
                    sift_col_delta_stage_release(cd_p, oi);
                    continue;
                }
                let gb = &*loc.gb.cast::<CSiftF2GranuleBuf>();
                h.part_gen = (*gb.pin).part_gen;
                h.granule_id = gb.granule_id;
                h.row_ordinal = loc.row;
                core::ptr::write(it.rec.cast(), h);
                if loc.entry.part_id != it.part_id {
                    sift_col_delta_stage_book(cd_p, it, -i64::from(h.rec_bytes), -1);
                    it.part_id = loc.entry.part_id;
                    it.manifest_gen = loc.entry.manifest_gen;
                    it.key_lo = loc.entry.key_lo;
                    sift_col_delta_stage_book(cd_p, it, i64::from(h.rec_bytes), 1);
                    moved += 1;
                } else {
                    it.manifest_gen = loc.entry.manifest_gen;
                }
                sift_f2_gbuf_unref(loc.gb);
            }
            Ok(moved)
        })();
        sift_pg_base::guard::free_opt(live);
        run
    }
}
fn cdf_append_locked(
    rel: *mut sift_abi::HostRel,
    e: &CSiftPartitionEntry,
    b: *mut CSiftColDeltaBatch,
    next: u64,
    out: &mut CSiftColDeltaAnchor,
) -> Result<u32, SiftError> {
    unsafe {
        let raw_a = sift_manifest_read_col_delta(rel, ptr::from_ref(e).cast());
        let mut a: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&raw_a).cast());
        let mut maxp = crate::c::sift_host_limit_get(
            c"col_delta_max_pages".as_ptr(),
            i64::from(SIFT_COL_DELTA_MAX_PAGES),
        ) as u32;
        let rfl = crate::leaf::rel_flags(rel);
        if (rfl & (1 << 4)) != 0 {
            let pc = index_max_pages(e.total_bytes, maxp);
            if pc < maxp {
                let mut xio = CSiftF2PgIo {
                    a: 2,
                    ..Default::default()
                };
                let _ = lock_op(8, &mut xio);
                let tg = if xio.u0 != 0 {
                    xio.u0
                } else {
                    sift_f2d_read_next_fxid()
                };
                let hz = sift_horizon(rel).value;
                if hz < tg {
                    maxp = pc;
                }
            }
        }
        let mut d = DiskChainRs::new(rel, ptr::from_ref(e), ptr::null_mut());
        let w = sift_col_delta_disk_writer(ptr::from_mut(&mut d).cast());
        let rem = sift_col_delta_chain_append(
            ptr::from_ref(&w).cast(),
            ptr::from_mut(&mut a).cast(),
            b,
            next,
            maxp,
        );
        *out = a;
        Ok(rem)
    }
}
fn cdf_table_fallback(
    rel: *mut sift_abi::HostRel,
    store_p: *mut crate::types::CSiftF2Store,
    cd_p: *const CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let store = &*store_p;
        let mut ts = ptr::null_mut();
        sift_r3_stage_get(rel, ptr::from_ref(&store.spec).cast(), &mut ts)?;
        let mut fb_io = CSiftF2PgIo {
            a: 0,
            p0: rel.cast(),
            ..Default::default()
        };
        cd_op(6, &mut fb_io)?;
        let fb_ctx = fb_io.p1;
        let fs = fb_io.p2;
        let vs = fb_io.p3;
        let natts = fb_io.b as usize;
        let cur = sift_r3_mcxt_current();
        let rcx = crate::leaf::alloc_mcxt(cur, c"sift col_delta fallback row")?;
        let ncols = store.ncols.max(1) as usize;
        let mut cells = vec![<CSiftCell as FromZeros>::new_zeroed(); ncols];
        let mut elem = if store.has_groups {
            vec![ptr::null_mut::<CSiftCell>(); ncols]
        } else {
            Vec::new()
        };
        let mut remap = std::collections::HashMap::<u64, u64>::new();
        let (mut rid, mut sub, mut is_temp, mut vm_rmgr) = (0u32, 0u32, false, false);
        dml_rel_ctx(rel, &mut rid, &mut sub, &mut is_temp, &mut vm_rmgr);
        let cd = &*cd_p;
        let run = (|| -> Result<(), SiftError> {
            for k in lo..hi {
                let it = &*cd.items.add((*ord.add(k as usize)) as usize);
                if it.rec.is_null() {
                    continue;
                }
                crate::leaf::check_interrupts()?;
                let h: CSiftColDeltaEntryHdr = core::ptr::read(it.rec.cast());
                let mut by: CStageBy = FromZeros::new_zeroed();
                by.xid = h.xmin;
                by.cid = h.cid;
                by.sub = it.subxid;
                let ot = h.tid();
                let mut ct = ot;
                while let Some(&nx) = remap.get(&ct) {
                    ct = nx;
                }
                let mut loc: CSiftF2Loc = FromZeros::new_zeroed();
                let found = sift_pg_base::guard::host_out(false, |output, eb| {
                    sift_rs_f2_locate_cached_read(
                        rel,
                        store_p,
                        ct,
                        ptr::from_mut(&mut loc).cast(),
                        output,
                        eb,
                    )
                })?;
                if !found {
                    continue;
                }
                loc.gb = hold_gbuf_try(loc.gb)?;
                let rs = row_state_at_inner(rel, ct, ptr::from_ref(&loc).cast())?;
                if (sift_f2_pg_xid_flags(rs.xmax) & 1) != 0 {
                    sift_f2_gbuf_unhold(loc.gb);
                    continue;
                }
                let old = sift_r3_mcxt_switch(rcx.cast());
                let row_res = (|| -> Result<(), SiftError> {
                    if !sift_tbl_f2_store_locked_row(
                        rel,
                        store_p,
                        ptr::from_mut(&mut loc).cast(),
                        fs.cast(),
                    ) {
                        sift_f2_gbuf_unhold(loc.gb);
                        return Ok(());
                    }
                    let mut f_io = CSiftF2PgIo {
                        p1: fs,
                        ..Default::default()
                    };
                    d_op(1, &mut f_io)?;
                    sift_f2_gbuf_unhold(loc.gb);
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
                        sift_r3_row_key(
                            ptr::from_ref(&store.spec).cast(),
                            ptr::null(),
                            ct,
                            true,
                            ok.as_mut_ptr(),
                        )?;
                    } else {
                        let mut kc = vec![<CSiftCell as FromZeros>::new_zeroed(); ncols];
                        for i in 0..nks {
                            let l = usize::from(*store.spec.sort_cols.add(i));
                            let a = c_int::from(*store.leaf_attno.add(l));
                            let au = (a - 1) as usize;
                            kc[l].isnull = *nulls.add(au);
                            if !kc[l].isnull {
                                d_op(
                                    10,
                                    &mut CSiftF2PgIo {
                                        p1: vs,
                                        p2: ptr::from_mut(&mut kc[l]).cast(),
                                        cp0: store_p.cast(),
                                        a: a as u32,
                                        u0: (*vals.add(au)) as u64,
                                        ..Default::default()
                                    },
                                )?;
                            }
                        }
                        sift_r3_row_key(
                            ptr::from_ref(&store.spec).cast(),
                            kc.as_ptr().cast(),
                            ct,
                            true,
                            ok.as_mut_ptr(),
                        )?;
                    }
                    let mut p: *const u8 = it.rec.add(size_of::<CSiftColDeltaEntryHdr>());
                    let end: *const u8 = it.rec.add(usize::from(h.rec_bytes));
                    for _ in 0..h.ncols {
                        let mut pt: CSiftColDeltaPatch = FromZeros::new_zeroed();
                        p = sift_col_delta_decode_col(p, end, ptr::from_mut(&mut pt));
                        if p.is_null() {
                            return Err(SiftError::invariant(
                                "invalid staged column delta record in fallback",
                            ));
                        }
                        let a = c_int::from(pt.attnum);
                        if a >= 1 && (a as usize) <= natts {
                            let au = (a - 1) as usize;
                            if (pt.flags & SIFT_CDCOL_IS_NULL) != 0 {
                                *nulls.add(au) = true;
                                *vals.add(au) = 0;
                            } else {
                                let lf = *store.att_first.add(a as usize);
                                let sc = if lf >= 0 {
                                    *store.scales.add(lf as usize)
                                } else {
                                    0
                                };
                                let mut pio = CSiftF2PgIo {
                                    a: 3,
                                    p0: rel.cast(),
                                    p1: vs,
                                    p2: ptr::from_mut(&mut pt).cast(),
                                    p3: rcx,
                                    cp0: store_p.cast(),
                                    b: a as u32,
                                    c: (u32::from((pt.flags & SIFT_CDCOL_KIND_MASK) >> 1) << 8)
                                        | u32::from(sc),
                                    ..Default::default()
                                };
                                cd_op(4, &mut pio)?;
                                *nulls.add(au) = false;
                                *vals.add(au) = pio.u0 as usize;
                            }
                        }
                    }
                    let (nt, nip) =
                        crate::leaf::tid_next_packed(rel, rid, sub, is_temp, vm_rmgr, store_p)?;
                    let mut nk = [0u8; SIFT_BOUND_BYTES];
                    sift_f2_store_pack_row(
                        rel,
                        store_p,
                        rcx.cast(),
                        ptr::from_ref(&nip).cast(),
                        vals.cast(),
                        nulls,
                        true,
                        cells.as_mut_ptr(),
                        if elem.is_empty() {
                            ptr::null_mut()
                        } else {
                            elem.as_mut_ptr()
                        },
                        nk.as_mut_ptr(),
                    );
                    crate::leaf::stage_add_packed(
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
                    sift_r3_stage_delete_update(ts, ok.as_ptr(), ct, nt, by)?;
                    sift_tbl_f2_record_update(rel, ct, nt, by.xid, by.cid);
                    sift_tbl_f2_publish_staged(
                        rel,
                        store_p,
                        nt,
                        core::ptr::read(ptr::from_ref(&by).cast()),
                        0,
                    );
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
                sift_r3_mcxt_switch(old);
                pg_mcxt_reset(rcx.cast());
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
        pg_mcxt_delete(rcx.cast());
        let _ = (
            sift_stage_delete_sub,
            sift_stage_has_pending,
            sift_f2_gbuf_unref,
        );
        run
    }
}
struct CdfRunStableArgs<'a0, 'a1, 'a2> {
    rel: *mut sift_abi::HostRel,
    e: &'a0 CSiftPartitionEntry,
    cd_p: *const CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
    locked: &'a1 mut CSiftPartitionEntry,
    preads: &'a2 mut u64,
}
fn cdf_run_stable(
    CdfRunStableArgs {
        rel,
        e,
        cd_p,
        ord,
        lo,
        hi,
        locked,
        preads,
    }: CdfRunStableArgs<'_, '_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut found = false;
        (sift_r3_del_manifest_find_entry_try(
            rel,
            e.part_id,
            e.key_lo.as_ptr(),
            ptr::from_mut(locked).cast(),
            &mut found,
        ))?;
        if !found {
            return Ok(false);
        }
        if locked.manifest_gen == e.manifest_gen {
            return Ok(true);
        }
        let parts = read_parts_vec(
            rel,
            &*ptr::from_ref(locked).cast::<SiftPartitionEntry>(),
            None,
            None,
            None,
            None,
        )?
        .unwrap_or_default();
        let live = sift_col_delta_sorted_gens(parts.as_ptr().cast(), parts.len() as i32);
        *preads += 1;
        let ok = sift_rs_cdf_run_gens_in(cd_p, ord, lo, hi, live, parts.len() as i32);
        if !live.is_null() {
            sift_host_free(live);
        }
        Ok(ok)
    }
}
fn cdf_release_and_gate(
    cd_p: *mut CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
) -> Result<(), SiftError> {
    unsafe {
        sift_rs_cdf_release_run(cd_p, ord, lo, hi)?;
        let _ = cd_op(
            2,
            &mut CSiftF2PgIo {
                a: 5,
                b: 0,
                ..Default::default()
            },
        );
        sift_f2_pg_gate(SIFT_F2_GATE_COL_DELTA);
        Ok(())
    }
}
#[derive(Debug)]
pub struct CdfFlushPartTryArgs<'a0, 'a1, 'a2> {
    pub rel: *mut sift_abi::HostRel,
    pub store_p: *mut crate::types::CSiftF2Store,
    pub ts: *mut sift_abi::HostTransactionStage,
    pub cd_p: *mut c_void,
    pub ord: *const c_int,
    pub lo: c_int,
    pub hi: c_int,
    pub next_u64: u64,
    pub mo: &'a0 mut c_int,
    pub re: &'a1 mut u64,
    pub pr: &'a2 mut u64,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn cdf_flush_part_try(
    CdfFlushPartTryArgs {
        rel,
        store_p,
        ts,
        cd_p,
        ord,
        mut lo,
        hi,
        next_u64,
        mo,
        re,
        pr,
        err,
    }: CdfFlushPartTryArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let cd = &mut *cd_p.cast::<CSiftColDeltaStage>();
            let first_it = &*cd.items.add((*ord.add(lo as usize)) as usize);
            let pid = first_it.part_id;
            let klo = first_it.key_lo;
            let mut anchor: CSiftColDeltaAnchor = FromZeros::new_zeroed();
            let (mut moved, mut pbytes) = (0i32, 0u64);
            let _ = cd_op(
                2,
                &mut CSiftF2PgIo {
                    a: 4,
                    b: 18,
                    ..Default::default()
                },
            );
            *re = 0;
            *pr = 0;
            let is_idx = crate::leaf::rel_is_index(rel);
            let mut done_early = false;
            for attempt in 0..SIFT_RETRY_TRIES {
                let mut e: CSiftPartitionEntry = FromZeros::new_zeroed();
                let mut locked: CSiftPartitionEntry = FromZeros::new_zeroed();
                let mut found = false;
                if attempt == 0 {
                    sift_r3_del_manifest_find_entry_try(
                        rel,
                        pid,
                        klo.as_ptr(),
                        ptr::from_mut(&mut e).cast(),
                        &mut found,
                    )?;
                }
                let fast = attempt == 0
                    && found
                    && sift_rs_cdf_run_fast_check(cd_p.cast(), ord, lo, hi, e.manifest_gen);
                if fast {
                    moved = 0;
                } else {
                    *pr += 1;
                    let parts_opt = {
                        let _g = StructReadGuard::begin(rel)?;
                        sift_r3_del_manifest_find_entry_try(
                            rel,
                            pid,
                            klo.as_ptr(),
                            ptr::from_mut(&mut e).cast(),
                            &mut found,
                        )?;
                        if found {
                            read_parts_vec(
                                rel,
                                &*ptr::from_ref(&e).cast::<SiftPartitionEntry>(),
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
                        .map(|p| core::ptr::read(ptr::from_ref(&p).cast()))
                        .collect();
                    moved = cdf_relocate_stale(CdfRelocateStaleArgs {
                        rel,
                        st: store_p.cast(),
                        ts,
                        cd_p: cd,
                        ord,
                        lo,
                        hi,
                        parts: &parts_vec,
                        mgen: e.manifest_gen,
                    })?;
                    if moved != 0 || !hp {
                        break;
                    }
                }
                let mut b = CSiftColDeltaBatch::default();
                sift_rs_cdf_build_batch(cd_p.cast(), ord, lo, hi, next_u64, ptr::from_mut(&mut b))?;
                sift_f2_pg_gate(SIFT_F2_GATE_COL_DELTA_RUN);
                pbytes = e.total_bytes;
                let mut stable = false;
                {
                    let mut done = false;
                    sift_part_lock_acquire(rel, pid as u32, SIFT_PART_CHANGE, SHARE_LOCK, false);
                    let share_res = (|| -> Result<(), SiftError> {
                        if b.nentries > 0 {
                            stable = cdf_run_stable(CdfRunStableArgs {
                                rel,
                                e: &e,
                                cd_p: cd,
                                ord,
                                lo,
                                hi,
                                locked: &mut locked,
                                preads: &mut *pr,
                            })?;
                            if stable {
                                let raw_a = sift_manifest_read_col_delta(
                                    rel,
                                    ptr::from_ref(&locked).cast(),
                                );
                                let a: CSiftColDeltaAnchor =
                                    core::ptr::read(ptr::from_ref(&raw_a).cast());
                                let mut dc = DiskChainRs::new(rel, &locked, ptr::null_mut());
                                done = sift_col_delta_disk_append_in_place(
                                    ptr::from_mut(&mut dc).cast(),
                                    &a,
                                    &mut b,
                                    CFullTransactionId { value: next_u64 },
                                );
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
                    sift_part_lock_release(rel, pid as u32, SIFT_PART_CHANGE, SHARE_LOCK);
                    if let Err(err) = share_res {
                        let cap = b.cap as usize;
                        sift_col_delta_batch_free(ptr::from_mut(&mut b));
                        sift_mem_release_os(cap);
                        return Err(err);
                    }
                    if done {
                        let cap = b.cap as usize;
                        sift_col_delta_batch_free(ptr::from_mut(&mut b));
                        sift_mem_release_os(cap);
                        break;
                    }
                }
                if stable {
                    sift_part_lock_acquire(
                        rel,
                        pid as u32,
                        SIFT_PART_CHANGE,
                        EXCLUSIVE_LOCK,
                        false,
                    );
                    let mut fallback_lo: Option<c_int> = None;
                    let excl_res = (|| -> Result<(), SiftError> {
                        stable = cdf_run_stable(CdfRunStableArgs {
                            rel,
                            e: &e,
                            cd_p: cd,
                            ord,
                            lo,
                            hi,
                            locked: &mut locked,
                            preads: &mut *pr,
                        })?;
                        if stable {
                            let rem = if b.nentries == 0 {
                                0
                            } else {
                                cdf_append_locked(rel, &locked, &mut b, next_u64, &mut anchor)?
                            };
                            if rem > 0 {
                                let mut sp = hi;
                                sift_rs_cdf_split_fallback(cd_p.cast(), ord, lo, hi, rem, &mut sp)?;
                                fallback_lo = Some(sp);
                                return Ok(());
                            }
                            cdf_release_and_gate(cd_p.cast(), ord, lo, hi)?;
                        }
                        Ok(())
                    })();
                    sift_part_lock_release(rel, pid as u32, SIFT_PART_CHANGE, EXCLUSIVE_LOCK);
                    let cap = b.cap as usize;
                    sift_col_delta_batch_free(ptr::from_mut(&mut b));
                    sift_mem_release_os(cap);
                    excl_res?;
                    if let Some(sp) = fallback_lo {
                        lo = sp;
                        if is_idx {
                            sift_cdi_fallback(rel, cd_p.cast(), ord, lo, hi);
                        } else {
                            cdf_table_fallback(rel, store_p, cd, ord, lo, hi)?;
                        }
                        sift_rs_cdf_release_run(cd_p.cast(), ord, lo, hi)?;
                        *mo = 0;
                        done_early = true;
                        break;
                    }
                } else {
                    let cap = b.cap as usize;
                    sift_col_delta_batch_free(ptr::from_mut(&mut b));
                    sift_mem_release_os(cap);
                }
                if stable {
                    break;
                }
                *re += 1;
            }
            if !done_early {
                if sift_f2_fold_due(rel, core::ptr::read(ptr::from_ref(&anchor)), pbytes) {
                    let hi_p = anchor.npages >= SIFT_COL_DELTA_FOLD_MAX_PAGES;
                    sift_f2_maint_request_tier(
                        rel,
                        if hi_p {
                            SIFT_MK_COMPACT_PART as i32
                        } else {
                            SIFT_MK_COMPACT_L2
                        },
                        if hi_p { SIFT_TIER_P1 } else { SIFT_TIER_P2 },
                        pid,
                        klo.as_ptr(),
                    );
                }
                *mo = moved;
            }
            let _ = (
                sift_fsm_note_orphans,
                cd_disk_release_and_free,
                sift_host_alloc,
                size_of::<CSiftStageColDelta>(),
            );
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
