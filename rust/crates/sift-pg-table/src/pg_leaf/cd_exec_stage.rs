use super::*;

/* ---- 3. Ops & Disk Reader ---- */

unsafe extern "C" fn cdi_op_vis(c: *mut c_void, x: u32, cid: u32) -> bool {
    if c.is_null() {
        return false;
    }
    unsafe { sift_rs_tbl_f2_delta_visible(c, x, cid) }
}
unsafe extern "C" fn cdi_op_cur(_c: *mut c_void, x: u32) -> bool {
    (unsafe { sift_f2_pg_xid_flags(x) } & 1) != 0
}
unsafe extern "C" fn cdi_op_inprog(_c: *mut c_void, x: u32) -> bool {
    (unsafe { sift_f2_pg_xid_flags(x) } & 2) != 0
}
unsafe extern "C" fn cdi_op_abort(_c: *mut c_void, x: u32) -> bool {
    (unsafe { sift_f2_pg_xid_flags(x) } & 7) == 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_ops_make(
    o: *mut CSiftColDeltaOps,
    c: *mut c_void,
    v: unsafe extern "C" fn(*mut c_void, u32, u32) -> bool,
) {
    unsafe {
        *o = CSiftColDeltaOps {
            ctx: c,
            visible: v,
            is_current: cdi_op_cur,
            in_progress: cdi_op_inprog,
            is_aborted: cdi_op_abort,
        };
    }
}

pub unsafe fn sift_col_delta_ops_init(o: *mut CSiftColDeltaOps, v: *mut c_void) {
    unsafe { sift_col_delta_ops_make(o, v, cdi_op_vis) };
}

fn cdi_retry_recycled(r: *mut c_void, b: u32, s: u64, v: u64) -> Result<(), SiftError> {
    if unsafe { sift_standby_recycled(r.cast(), b, s, v) } {
        cd_op(
            2,
            &mut CSiftF2PgIo {
                a: 6,
                b: 3,
                p0: r,
                cp0: c"a column delta page was recycled during the scan, retry"
                    .as_ptr()
                    .cast(),
                ..Default::default()
            },
        )?;
    }
    Ok(())
}

pub(super) fn cdi_read_typed_rs(
    d: &mut CSiftColDeltaDiskReader,
    tp: u16,
    blk: u32,
    dst: *mut c_char,
    count_read: bool,
) -> Result<(), SiftError> {
    if count_read {
        CD_READS.fetch_add(1, Ordering::Relaxed);
    }
    let mut buf = 0i32;
    let mut page = ptr::null_mut();
    host_try(|eb| unsafe {
        sift_f2_pg_blk_read_try(d.rel, blk, BUFFER_LOCK_SHARE, &mut buf, &mut page, eb)
    })?;
    unsafe {
        ptr::copy_nonoverlapping(page, dst.cast::<u8>(), 8192);
        sift_f2_pg_buf_unlock_release(buf);
    }
    cd_op(
        7,
        &mut CSiftF2PgIo {
            a: 3,
            p0: d.rel.cast(),
            p1: dst.cast(),
            b: blk,
            c: (u32::from(tp) << 16) | (d.part_id & 0xFFFF),
            u0: u64::from(d.part_id),
            u1: d.snap_manifest_ver,
            ..Default::default()
        },
    )?;
    let mut sio = CSiftF2PgIo {
        a: 4,
        cp0: dst.cast(),
        ..Default::default()
    };
    cd_op(7, &mut sio)?;
    if !sio.b1 {
        let mut lio = CSiftF2PgIo {
            a: 13,
            cp0: dst.cast(),
            ..Default::default()
        };
        cd_op(7, &mut lio)?;
        cdi_retry_recycled(d.rel.cast(), blk, lio.u1, d.snap_manifest_ver)?;
    }
    Ok(())
}

unsafe extern "C" fn cdi_read_pg_cb(c: *mut c_void, b: u32, dst: *mut c_char) -> *const c_char {
    let d = unsafe { &mut *c.cast::<CSiftColDeltaDiskReader>() };
    let rel = d.rel;
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            cdi_read_typed_rs(d, SIFT_PT_COL_DELTA, b, dst, true)
        });
    }
    ptr::null()
}

unsafe extern "C" fn cdi_read_dir_cb(c: *mut c_void, b: u32, dst: *mut c_char) -> *const c_char {
    let d = unsafe { &mut *c.cast::<CSiftColDeltaDiskReader>() };
    let rel = d.rel;
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            cdi_read_typed_rs(d, SIFT_PT_COL_DELTA_DIR, b, dst, false)
        });
    }
    if !d.head_mask.is_null() {
        let h_fl = unsafe { *dst.byte_add(SIFT_PAGE_HDR_SIZE + 6).cast::<u16>() };
        let h_cm = unsafe { *dst.byte_add(SIFT_PAGE_HDR_SIZE + 28).cast::<u32>() };
        unsafe {
            *d.head_mask = if (h_fl & SIFT_CDDIR_CHAIN_MASK) != 0 {
                h_cm
            } else {
                u32::MAX
            };
        }
        d.head_mask = ptr::null_mut();
    }
    ptr::null()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_disk_reader(
    d: *mut CSiftColDeltaDiskReader,
) -> CSiftColDeltaPageReader {
    CSiftColDeltaPageReader {
        read: cdi_read_pg_cb,
        read_dir: cdi_read_dir_cb,
        ctx: d.cast(),
    }
}

/* ---- 4. IO / Plan / Stage (`cd_io.rs`) ---- */

pub unsafe fn cdi_head_mask_read_try(
    d_p: *mut c_void,
    tv_p: *const c_void,
    o_p: *mut CHeadMaskInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let d = unsafe { &mut *d_p.cast::<CSiftColDeltaDiskReader>() };
        let tv = unsafe { &*tv_p.cast::<CSiftPartTailView>() };
        let o = unsafe { &mut *o_p };
        *o = unsafe { zeroed() };
        if tv.cd_mask != 0 {
            o.has_tv_mask = true;
            o.tv_mask = tv.cd_mask;
        } else if !tv.cd_entries.is_null() {
            o.has_tv_entries = true;
        } else {
            let a: CSiftColDeltaAnchor =
                unsafe { core::ptr::read(ptr::from_ref(&tv.col_delta).cast()) };
            let dir = (a.flags & SIFT_CDLA_INDEXED_DIR) != 0;
            o.is_dir = dir;
            o.anchor_npages = u32::from(a.npages);
            let mut blk = [0u8; 8192];
            cdi_read_typed_rs(
                d,
                if dir {
                    SIFT_PT_COL_DELTA_DIR
                } else {
                    SIFT_PT_COL_DELTA
                },
                a.delta_head_blkno,
                blk.as_mut_ptr().cast(),
                false,
            )?;
            let mut sio = CSiftF2PgIo {
                a: 4,
                cp0: blk.as_ptr().cast(),
                ..Default::default()
            };
            cd_op(7, &mut sio)?;
            o.sum_ok = sio.b1;
            unsafe {
                sift_rs_decode_head_mask_page(
                    blk.as_ptr().cast(),
                    dir,
                    &mut o.used,
                    &mut o.magic,
                    &mut o.version,
                    &mut o.flags,
                    &mut o.count,
                    &mut o.chain_mask,
                );
            }
        }
        Ok(())
    })
}

fn cdi_read_cap_rs(
    rel: *mut sift_abi::HostRel,
    e: &CSiftPartitionEntry,
    tv: &CSiftPartTailView,
    smv: u64,
    pr: *const CSiftColDeltaPrune,
    c: *mut CSiftColDeltaChain,
) -> Result<bool, SiftError> {
    let mut d = CSiftColDeltaDiskReader {
        rel,
        part_id: e.part_id as u32,
        snap_manifest_ver: smv,
        head_mask: ptr::null_mut(),
    };
    let r = unsafe { sift_col_delta_disk_reader(&mut d) };
    unsafe { *c = zeroed() };
    if tv.has_col_delta
        && !pr.is_null()
        && unsafe { (*pr).attnum_bloom } != 0
        && (unsafe { sift_col_delta_head_mask(&mut d, ptr::from_ref(tv).cast()) }
            & cd_chain_mask(unsafe { (*pr).attnum_bloom }))
            == 0
    {
        return Ok(false);
    }
    let (mut why, mut rec) = (ptr::null(), false);
    if !unsafe { sift_col_delta_load_chain_view(rel, e, tv, &r, pr, smv, c, &mut why, &mut rec) } {
        return Ok(false);
    }
    if !why.is_null() {
        let a: CSiftColDeltaAnchor =
            unsafe { core::ptr::read(ptr::from_ref(&tv.col_delta).cast()) };
        if rec {
            let st = cd_anchor_stamp(&a);
            cdi_retry_recycled(rel.cast(), a.delta_head_blkno, st, smv)?;
        }
        let ws = unsafe { core::ffi::CStr::from_ptr(why).to_string_lossy() };
        return Err(cd_corrupt_err(
            rel,
            &format!("{ws} (partition {}).", e.part_id),
        ));
    }
    Ok(true)
}

fn cdi_load_pruned_rs(
    rel: *mut sift_abi::HostRel,
    e: &CSiftPartitionEntry,
    smv: u64,
    pr: *const CSiftColDeltaPrune,
    c: *mut CSiftColDeltaChain,
) -> Result<bool, SiftError> {
    unsafe { *c = zeroed() };
    if (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 {
        return Ok(false);
    }
    let mut tv: CSiftPartTailView = unsafe { zeroed() };
    if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) == 0 {
        part_tail_read_inner(
            rel,
            unsafe { &*ptr::from_ref(e).cast::<sift_f2_manifest::wire::SiftPartitionEntry>() },
            unsafe { &mut *ptr::from_mut(&mut tv).cast() },
        )?;
        return cdi_read_cap_rs(rel, e, &tv, smv, pr, c);
    }
    let guard = StructReadGuard::begin(rel)?;
    let mut now = *e;
    let pg = if !pr.is_null() {
        unsafe { (*pr).part_gen }
    } else {
        0
    };
    if !unsafe {
        sift_part_tail_read_chain_at(
            guard.as_ref(),
            ptr::from_mut(&mut now).cast(),
            smv,
            pg,
            ptr::from_mut(&mut tv).cast(),
        )
    } {
        cd_op(
            2,
            &mut CSiftF2PgIo {
                a: 6,
                b: 3,
                p0: rel.cast(),
                cp0: c"column delta anchor moved during read, retry"
                    .as_ptr()
                    .cast(),
                ..Default::default()
            },
        )?;
    }
    cdi_read_cap_rs(rel, &now, &tv, smv, pr, c)
}

struct CdiSettledOps {
    vis: *mut CSiftTblVis,
    last: u32,
    unsettled: bool,
}

unsafe extern "C" fn cdi_settled_vis_cb(ctx: *mut c_void, x: u32, cid: u32) -> bool {
    let s = unsafe { &mut *ctx.cast::<CdiSettledOps>() };
    let mut snap_ty = 0i32;
    unsafe {
        sift_f2_pg_snap_info(
            (*s.vis).snap,
            &mut snap_ty,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if snap_ty == SNAPSHOT_ANY && x != s.last && x >= 3 {
        let fl = unsafe { sift_f2_pg_xid_flags(x) };
        if (fl & 1) == 0 {
            s.last = x;
            s.unsettled |= (fl & 2) != 0;
        }
    }
    unsafe { cdi_op_vis(s.vis.cast(), x, cid) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn cdi_read_captured_try(
    r: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    smv: u64,
    p: *const CSiftColDeltaPrune,
    c: *mut CSiftColDeltaChain,
    o: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let res = cdi_read_cap_rs(
            r.cast(),
            unsafe { &*e.cast::<CSiftPartitionEntry>() },
            unsafe { &*tv.cast::<CSiftPartTailView>() },
            smv,
            p,
            c,
        )?;
        unsafe { *o = res };
        Ok(())
    })
}

pub unsafe fn cdi_load_pruned_try(
    r: *mut c_void,
    e: *const c_void,
    smv: u64,
    p: *const CSiftColDeltaPrune,
    c: *mut CSiftColDeltaChain,
    o: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let res = cdi_load_pruned_rs(
            r.cast(),
            unsafe { &*e.cast::<CSiftPartitionEntry>() },
            smv,
            p,
            c,
        )?;
        unsafe { *o = res };
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn cdi_load_map_pruned_try(
    r: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    p: *const CSiftColDeltaPrune,
    ng: u32,
    v: *mut c_void,
    smv: u64,
    set: *mut bool,
    mo: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut ch: CSiftColDeltaChain = unsafe { zeroed() };
        let loaded = if !tv.is_null() {
            cdi_read_cap_rs(
                r.cast(),
                unsafe { &*e.cast::<CSiftPartitionEntry>() },
                unsafe { &*tv.cast::<CSiftPartTailView>() },
                smv,
                p,
                &mut ch,
            )?
        } else {
            cdi_load_pruned_rs(
                r.cast(),
                unsafe { &*e.cast::<CSiftPartitionEntry>() },
                smv,
                p,
                &mut ch,
            )?
        };
        let mut m: *mut c_void = ptr::null_mut();
        if loaded {
            let mut so = CdiSettledOps {
                vis: v.cast(),
                last: 0,
                unsettled: false,
            };
            let mut ops_uninit = core::mem::MaybeUninit::<CSiftColDeltaOps>::uninit();
            let ops = unsafe {
                sift_col_delta_ops_make(
                    ops_uninit.as_mut_ptr(),
                    ptr::from_mut(&mut so).cast(),
                    cdi_settled_vis_cb,
                );
                ops_uninit.assume_init()
            };
            let mut why: *const c_char = ptr::null();
            m = unsafe {
                sift_col_delta_build_part_map(
                    ptr::from_mut(&mut ch).cast(),
                    (*p).part_gen,
                    ng,
                    ptr::from_ref(&ops).cast(),
                    &mut why,
                    ptr::null_mut(),
                )
            }
            .cast();
            if !why.is_null() {
                let ws = unsafe { core::ffi::CStr::from_ptr(why).to_string_lossy() };
                let pid = unsafe { (*e.cast::<CSiftPartitionEntry>()).part_id };
                return Err(cd_corrupt_err(
                    r.cast(),
                    &format!("{ws} (partition {pid})."),
                ));
            }
            if !set.is_null() {
                unsafe { *set = !so.unsettled };
            }
        }
        unsafe { *mo = m };
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn cdi_part_att_bloom_try(
    r: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    part_p: *const c_void,
    v: *mut c_void,
    ver: u64,
    inp: u64,
    bo: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let p = unsafe { &*part_p.cast::<CSiftPartDesc>() };
        let pr = CSiftColDeltaPrune {
            part_gen: p.part_gen,
            by_granule: false,
            granule_lo: 0,
            granule_hi: 0,
            attnum_bloom: inp,
        };
        let m = unsafe {
            sift_col_delta_load_map_pruned(r, e, tv, &pr, p.ngranules, v, ver, ptr::null_mut())
        };
        if !m.is_null() {
            let mut io = CSiftF2PgIo {
                a: 14,
                cp0: m,
                ..Default::default()
            };
            cd_op(7, &mut io)?;
            unsafe {
                *bo = io.u0;
                sift_col_delta_part_map_free(m.cast());
            }
        } else {
            unsafe { *bo = 0 };
        }
        Ok(())
    })
}

pub unsafe fn cdi_plan_try(
    rel: *mut sift_abi::HostRel,
    store_p: *mut c_void,
    loc_p: *const c_void,
    old_sl: *mut c_void,
    nw_sl: *mut c_void,
    plan_p: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let store = unsafe { &*store_p.cast::<CSiftF2Store>() };
        let loc = unsafe { &*loc_p.cast::<CSiftF2Loc>() };
        let plan = unsafe { &mut *plan_p.cast::<CSiftColDeltaPlan>() };
        *plan = unsafe { zeroed() };
        let x = unsafe { tbl_extra(store_p) };
        let mut ts = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_r3_stage_get(rel, ptr::from_ref(&store.spec).cast(), &mut ts, eb)
        })?;
        let stg = crate::pg_leaf::cd_stage_get_cd(ts)?;
        let mut o_io = CSiftF2PgIo {
            p1: old_sl,
            ..Default::default()
        };
        d_op(1, &mut o_io)?;
        let mut n_io = CSiftF2PgIo {
            p1: nw_sl,
            ..Default::default()
        };
        d_op(1, &mut n_io)?;
        let ov_ptr = o_io.p2.cast::<usize>();
        let on_ptr = o_io.p3.cast::<bool>();
        let nv_ptr = n_io.p2.cast::<usize>();
        let nn_ptr = n_io.p3.cast::<bool>();
        let (mut nc, mut live) = (0i32, 0i32);
        let (mut hi, mut hs, mut hp, mut ov) = (false, false, false, false);
        let t0 = if store.spec.time_cols[0] > 0 {
            c_int::from(unsafe { *store.leaf_attno.add((store.spec.time_cols[0] - 1) as usize) })
        } else {
            0
        };
        let t1 = if store.spec.time_cols[1] > 0 {
            c_int::from(unsafe { *store.leaf_attno.add((store.spec.time_cols[1] - 1) as usize) })
        } else {
            0
        };
        for a in 1..=store.natts {
            let lf = unsafe { *store.att_first.add(a as usize) };
            if lf >= 0 {
                live += 1;
            }
            if lf < 0 {
                continue;
            }
            let au = (a - 1) as usize;
            let mut eq = CSiftF2PgIo {
                p0: rel.cast(),
                a: a as u32,
                u0: unsafe { *ov_ptr.add(au) } as u64,
                u1: unsafe { *nv_ptr.add(au) } as u64,
                b1: unsafe { *on_ptr.add(au) },
                b2: unsafe { *nn_ptr.add(au) },
                ..Default::default()
            };
            d_op(9, &mut eq)?;
            if eq.b0 {
                continue;
            }
            let mut bio = CSiftF2PgIo {
                a: 1,
                p0: rel.cast(),
                p1: x.cast(),
                b: a as u32,
                ..Default::default()
            };
            cd_op(4, &mut bio)?;
            hi |= bio.b1;
            hs |= bio.b2;
            hp |= (bio.u0 & 1) != 0;
            let n_null = unsafe { *nn_ptr.add(au) };
            let mut cell: CSiftCell = unsafe { zeroed() };
            cell.isnull = n_null;
            if !n_null {
                let mut cio = CSiftF2PgIo {
                    a: 0,
                    p0: rel.cast(),
                    p1: nw_sl,
                    p2: ptr::from_mut(&mut cell).cast(),
                    cp0: store_p,
                    b: a as u32,
                    b0: (nc as usize) < SIFT_COL_DELTA_MAX_COLS_PER_REC && !ov,
                    ..Default::default()
                };
                cd_op(4, &mut cio)?;
                ov |= cio.b1;
            }
            plan.flags |= sift_rs_time_col_flags_for_att(a, t0, t1);
            if (nc as usize) < SIFT_COL_DELTA_MAX_COLS_PER_REC && !ov {
                let c = &mut plan.cols[nc as usize];
                c.attnum = a as i16;
                c.kind = unsafe { *store.kinds.add(lf as usize) } as u32;
                c.cell = cell;
                c.key_absent = false;
                c.group_replace = false;
                ov |= c.cell.isnull != n_null;
            }
            nc += 1;
        }
        let gb_p = loc.gb.cast::<CSiftF2GranuleBuf>();
        let row_in_part =
            !gb_p.is_null() && unsafe { !(*gb_p).pin.is_null() && (*(*gb_p).pin).part_gen != 0 };
        let mut tio = CSiftF2PgIo {
            a: 1,
            p0: rel.cast(),
            p1: x.cast(),
            b: 0,
            ..Default::default()
        };
        cd_op(4, &mut tio)?;
        let after_upd = tio.b0;
        let mut chain_pages = 0u32;
        if row_in_part {
            let mut cur: CSiftPartitionEntry = unsafe { zeroed() };
            let mut found = false;
            host_try(|eb| unsafe {
                sift_r3_del_manifest_find_entry_try(
                    rel,
                    loc.entry.part_id,
                    loc.entry.key_lo.as_ptr(),
                    ptr::from_mut(&mut cur).cast(),
                    &mut found,
                    eb,
                )
            })?;
            if found && (cur.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                chain_pages = u32::from(
                    unsafe { sift_manifest_read_col_delta(rel, ptr::from_ref(&cur).cast()) }.npages,
                );
            } else if (loc.entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                chain_pages = u32::from(
                    unsafe { sift_manifest_read_col_delta(rel, ptr::from_ref(&loc.entry).cast()) }
                        .npages,
                );
            }
        }
        let mut cd_io = CSiftF2PgIo {
            a: 15,
            p1: ts,
            ..Default::default()
        };
        let _ = cd_op(7, &mut cd_io);
        let _ = cd_io;
        plan.reason = unsafe {
            sift_rs_cdi_admit_plan(
                live,
                row_in_part,
                after_upd,
                nc,
                hi,
                hp,
                ov,
                plan.cols.as_ptr().cast(),
                chain_pages,
                stg.cast(),
                loc.entry.part_id,
                u64::from(SIFT_COL_DELTA_PAGE_ROOM),
            )
        };
        if plan.reason == SIFT_CD_OK {
            plan.nchanged = nc;
            plan.summarizing = hs;
            plan.part_id = loc.entry.part_id;
            plan.manifest_gen = loc.entry.manifest_gen;
            plan.key_lo = loc.entry.key_lo;
            plan.target = CSiftColDeltaTarget {
                part_gen: unsafe { (*(*gb_p).pin).part_gen },
                granule_id: unsafe { (*gb_p).granule_id },
                row_ordinal: loc.row,
                tid: unsafe { crate::pg_leaf::sift_f2_pg_slot_tid(old_sl) },
            };
        }
        Ok(())
    })
}

pub unsafe fn cdi_stage_plan_try(
    rel: *mut sift_abi::HostRel,
    plan_p: *const c_void,
    cid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let plan = unsafe { &*plan_p.cast::<CSiftColDeltaPlan>() };
        let store = store_open_impl(rel)?;
        let mut ts = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_r3_stage_get(rel, ptr::from_ref(&(*store).spec).cast(), &mut ts, eb)
        })?;
        let mut env = CSiftF2PgIo::default();
        cd_op(1, &mut env)?;
        let mut xio = CSiftF2PgIo {
            a: 0,
            ..Default::default()
        };
        crate::pg_leaf::lock_op(8, &mut xio)?;
        let fl = sift_rs_stage_plan_record_flags(plan.flags, env.a as c_int, plan.nchanged);
        let mut rec = [0u8; SIFT_COL_DELTA_MAX_REC_BYTES];
        let n = unsafe {
            sift_col_delta_encode(
                rec.as_mut_ptr(),
                rec.len() as u32,
                ptr::from_ref(&plan.target).cast(),
                xio.u0 as u32,
                cid,
                fl,
                plan.cols.as_ptr().cast(),
                plan.nchanged,
            )
        };
        if n == 0 {
            return Err(SiftError::invariant(
                "an admitted column delta does not fit a record",
            ));
        }
        let mut stg_io = CSiftF2PgIo {
            a: 15,
            p1: ts,
            ..Default::default()
        };
        cd_op(7, &mut stg_io)?;
        if !stg_io.p2.is_null() {
            let bytes = unsafe { (*stg_io.p2.cast::<CStagePrefix>()).bytes };
            if bytes + u64::from(n) >= SIFT_COL_DELTA_TBL_STAGE_BYTES {
                unsafe { cdf_flush_rs(rel, ts, false, false)? };
            }
        }
        unsafe {
            cdf_stage_rs(
                ts,
                plan.part_id,
                plan.key_lo.as_ptr(),
                plan.manifest_gen,
                rec.as_ptr(),
                plan.target.tid,
            )?
        };
        Ok(())
    })
}

pub unsafe fn cdi_fresh_entry_try(
    rel: *mut sift_abi::HostRel,
    pid: u64,
    klo: *const u8,
    o: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut found = false;
        host_try(|eb| unsafe {
            sift_r3_del_manifest_find_entry_try(rel, pid, klo, o.cast(), &mut found, eb)
        })?;
        if !found {
            cd_op(
                2,
                &mut CSiftF2PgIo {
                    a: 6,
                    b: 4,
                    cp0: c"sift: partition is not in the manifest".as_ptr().cast(),
                    ..Default::default()
                },
            )?;
        }
        Ok(())
    })
}

/* ---- 5. Writers / Protected Attrs / ChainOut / Entry / Verdict ---- */
