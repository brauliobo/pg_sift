use super::*;

fn anchor_sane(a: &CSiftColDeltaAnchor) -> bool {
    let has = a.delta_head_blkno != INVALID_BLOCK_NUMBER;
    a.magic == SIFT_COL_DELTA_ANCHOR_MAGIC
        && a.version == SIFT_COL_DELTA_ANCHOR_VER
        && a.pad == 0
        && (a.flags & !SIFT_CDLA_KNOWN) == 0
        && if has { a.npages >= 1 } else { a.npages == 0 }
}

pub(crate) unsafe fn vm_cd_newest_try(
    rel: *mut c_void,
    e: *const c_void,
    out_nw: *mut u64,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let ent = unsafe { &*e.cast::<CSiftPartitionEntry>() };
        unsafe { *out_nw = 0 };
        if (ent.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 {
            unsafe { *out_ok = true };
            return Ok(());
        }
        let a_raw = read_col_delta_inner(rel, unsafe { &*e.cast::<SiftPartitionEntry>() })?;
        let a: CSiftColDeltaAnchor = unsafe {
            core::ptr::read((&a_raw as *const sift_f2_manifest::wire::SiftColDeltaAnchor).cast())
        };
        if !anchor_sane(&a) {
            unsafe { *out_ok = false };
            return Ok(());
        }
        if a.delta_head_blkno == INVALID_BLOCK_NUMBER {
            unsafe { *out_ok = true };
            return Ok(());
        }
        let mut d = CdDiskReader {
            rel,
            part_id: ent.part_id as u32,
            snap_manifest_ver: 0,
            head_mask: ptr::null_mut(),
        };
        let r = unsafe { sift_col_delta_disk_reader(&mut d) };
        let mut hi = a.max_xid;
        let mut page = vec![0u8; BLCKSZ];
        let mut blk = a.delta_head_blkno;
        let mut ok = true;
        if (a.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
            let _guard = StructReadGuard::begin(rel)?;
            if (ent.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
                let mut tv: CSiftPartTailView = unsafe { zeroed() };
                let ok_tv = part_tail_read_chain_inner(
                    rel,
                    unsafe { &*e.cast::<SiftPartitionEntry>() },
                    0,
                    0,
                    unsafe { &mut *ptr::from_mut(&mut tv).cast() },
                )?;
                let tv_cd: CSiftColDeltaAnchor =
                    unsafe { core::ptr::read(ptr::from_ref(&tv.col_delta).cast()) };
                if !ok_tv || !tv.has_col_delta || tv_cd.delta_head_blkno != a.delta_head_blkno {
                    ok = false;
                }
            }
            let mut seen = 0u32;
            while ok && blk != INVALID_BLOCK_NUMBER {
                let rd = unsafe { (r.read_dir)(r.ctx, blk, page.as_mut_ptr().cast()) };
                let chk = unsafe { sift_cddir_page_check(page.as_ptr().cast()) };
                if seen >= u32::from(a.npages) || !rd.is_null() || !chk.is_null() {
                    ok = false;
                    break;
                }
                let dh = unsafe {
                    &*page
                        .as_ptr()
                        .add(SIFT_PAGE_HEADER_SIZE)
                        .cast::<CSiftColDeltaDirHdr>()
                };
                hi = hi.max(dh.max_xid);
                blk = dh.next_dir_blk;
                seen += 1;
            }
        } else {
            for _ in 0..a.npages {
                if blk == INVALID_BLOCK_NUMBER
                    || !unsafe { (r.read)(r.ctx, blk, page.as_mut_ptr().cast()) }.is_null()
                    || !unsafe { sift_col_delta_page_check(page.as_ptr().cast()) }.is_null()
                {
                    ok = false;
                    break;
                }
                let ph = unsafe {
                    &*page
                        .as_ptr()
                        .add(SIFT_PAGE_HEADER_SIZE)
                        .cast::<CSiftColDeltaPageData>()
                };
                hi = hi.max(ph.max_xid);
                blk = ph.prev_blk;
            }
        }
        if ok {
            unsafe { *out_nw = hi };
        }
        unsafe { *out_ok = ok };
        Ok(())
    })
}

pub(crate) unsafe fn maint_step_info(cap: u64, act: *mut bool, sp: *mut bool, bytes: *mut u64) {
    unsafe {
        *act = sift_maint_step_active();
        *sp = sift_maint_step_spent(cap);
        *bytes = sift_maint_step_bytes();
    }
}

pub(crate) unsafe fn vm_fold_col_deltas_try(
    rel: *mut c_void,
    out_err: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (oldest_xid, _) = crate::r3_tbl2_ffi::pg_leaf::vm_call_u64_b(
            rel,
            14,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
        )?;
        let nx = unsafe { sift_f2d_read_next_fxid() };
        let horizon = unsafe { sift_r3_vac_cutoff_allowable(nx, oldest_xid as u32) };
        unsafe { *out_err = 0 };
        host_try(|eb| unsafe { sift_rs_tbl_f2_flush_all_slabs(rel, eb) })?;
        let mut meta = SiftColMetaPageData::default();
        host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(rel, &mut meta, eb) })?;
        let (entries, _) = if meta.partdir_root_blk == INVALID_BLOCK_NUMBER {
            (Vec::new(), 0)
        } else {
            collect_range_inner(
                rel,
                meta.partdir_root_blk,
                meta.partdir_level as u16,
                None,
                None,
                false,
            )?
        };
        for e in &entries {
            host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?;
            if (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 {
                continue;
            }
            let ep = (e as *const SiftPartitionEntry).cast::<CSiftPartitionEntry>();
            let parts = read_parts_vec(rel, e, None, None, None, None)?.unwrap_or_default();
            let np = parts.len() as c_int;
            let mut gens = vec![0u64; parts.len().max(1)];
            let mut ngens: c_int = 0;
            unsafe { crate::r3_tbl2_ffi::pg_leaf::cd_fold::cd_phase_visit(2) };
            host_try(|eb| unsafe {
                sift_rs_col_delta_fold_gens(
                    rel,
                    ep.cast(),
                    parts.as_ptr().cast(),
                    np,
                    horizon,
                    true,
                    gens.as_mut_ptr(),
                    0,
                    &mut ngens,
                    eb,
                )
            })?;
            if ngens > 0 {
                let store = store_open_impl(rel)?;
                let mut left = u64::MAX;
                host_try(|eb| unsafe {
                    sift_r3_vac_compact_chunks_try(
                        rel,
                        store.cast(),
                        ep.cast(),
                        parts.as_ptr().cast(),
                        np,
                        gens.as_ptr(),
                        ngens,
                        false,
                        horizon,
                        &mut left,
                        eb,
                    )
                })?;
            }
            let mut gc_out: CSiftColDeltaGc = unsafe { zeroed() };
            host_try(|eb| unsafe {
                sift_rs_col_delta_gc(rel, e.part_id, e.key_lo.as_ptr(), horizon, &mut gc_out, eb)
            })?;
            let remote = parts
                .iter()
                .any(|p| (p.ext_flags & SIFT_PART_EXT_REMOTE) != 0);
            let mut fresh: CSiftPartitionEntry = unsafe { zeroed() };
            host_try(|eb| unsafe {
                sift_rs_col_delta_fresh_entry(
                    rel,
                    e.part_id,
                    e.key_lo.as_ptr(),
                    (&mut fresh as *mut CSiftPartitionEntry).cast(),
                    eb,
                )
            })?;
            let mut tv: CSiftPartTailView = unsafe { zeroed() };
            part_tail_read_inner(
                rel,
                unsafe { &*(&fresh as *const CSiftPartitionEntry).cast::<SiftPartitionEntry>() },
                unsafe { &mut *ptr::from_mut(&mut tv).cast() },
            )?;
            if tv.has_col_delta {
                unsafe { *out_err = if remote { 2 } else { 1 } };
                break;
            }
            host_try(|eb| unsafe { sift_r3_l0_pace_pay_try(eb) })?;
        }
        Ok(())
    })
}

/* ---- VM Sweep Host Context & IO (replaces sift_r3_vm_io_try) ---- */

struct VmHostCtx {
    rel: *mut c_void,
    store: *mut CSiftF2Store,
    entries: Vec<CSiftPartitionEntry>,
    cur_parts: Vec<CSiftPartDesc>,
    cur_metas: Vec<CVmPartMeta>,
    cur_l0: Vec<u64>,
    cur_pd: Vec<u64>,
}

pub(crate) unsafe fn vm_ctx_end(vp: *mut c_void) {
    if !vp.is_null() {
        unsafe { drop(Box::from_raw(vp.cast::<VmHostCtx>())) };
    }
}

pub(crate) unsafe fn vm_io_try(
    rel: *mut c_void,
    vp: *mut c_void,
    op: c_int,
    io_p: *mut CVmIo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let io = unsafe { &mut *io_p };
        match op {
            1 => {
                let nc = Box::into_raw(Box::new(VmHostCtx {
                    rel,
                    store: ptr::null_mut(),
                    entries: Vec::new(),
                    cur_parts: Vec::new(),
                    cur_metas: Vec::new(),
                    cur_l0: Vec::new(),
                    cur_pd: Vec::new(),
                }));
                io.p0 = nc.cast();
            }
            2 => {
                let c = unsafe { &mut *vp.cast::<VmHostCtx>() };
                c.entries.clear();
                c.cur_parts.clear();
                c.cur_metas.clear();
                c.cur_l0.clear();
                c.cur_pd.clear();
            }
            3 => {
                let mut flags = 0u8;
                unsafe {
                    sift_f2_pg_rel_info(
                        rel,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut flags,
                    )
                };
                io.b0 = unsafe { sift_tbl_vm_active(rel) };
                io.b1 = (flags & ((1 << 0) | (1 << 1))) != 0;
                io.b2 = (flags & (1 << 2)) != 0;
                io.b3 = unsafe { sift_maint_step_spent(sift_f2_step_budget()) };
                io.sz = unsafe { sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2) };
            }
            4 => {
                let out = unsafe { &mut *io.p0.cast::<CVmMetaSnap>() };
                let mut m = SiftColMetaPageData::default();
                host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(rel, &mut m, eb) })?;
                let mut cloc = CRelFileLocator::default();
                unsafe {
                    sift_f2_pg_rel_info(
                        rel,
                        &mut cloc,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )
                };
                let sloc = to_shm_loc(cloc);
                out.next_vblock = m.next_vblock;
                out.ro_compat_flags = m.common.ro_compat_flags;
                out.next_xid = unsafe { sift_f2d_read_next_fxid() };
                out.state_flags = m.state_flags;
                out.pad = 0;
                for i in 0..SIFT_VM_LOCK_SLOTS {
                    out.changes[i] = unsafe { sift_shm_tid_vm_changes(&sloc, i as u32, false) };
                }
            }
            5 => {
                let mut cloc = CRelFileLocator::default();
                unsafe {
                    sift_f2_pg_rel_info(
                        rel,
                        &mut cloc,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )
                };
                let sloc = to_shm_loc(cloc);
                match io.i0 {
                    1 => {
                        let _ = unsafe { sift_ttl_rearm_rocompat(rel) };
                    }
                    2 => io.b = unsafe { sift_tbl_vm_recycle_gen(rel) },
                    3 => host_try(|eb| unsafe {
                        vm_store_try(
                            rel,
                            false,
                            false,
                            0,
                            0,
                            0,
                            1u32 << 4,
                            0,
                            sift_rs_vm_counts_stored,
                            eb,
                        )
                    })?,
                    4 => unsafe { sift_tbl_vm_recycle_drain_runs(rel) },
                    5 => {
                        let mut fl = 0u64;
                        let mut interrupted = false;
                        io.b0 = unsafe {
                            sift_rs_shm_tid_lease_floor(&sloc, io.a, &mut fl, &mut interrupted)
                        };
                        io.b = fl;
                    }
                    6 => {
                        let mut fl = io.a;
                        unsafe { sift_tbl_vm_recycle_resv_floor(rel, &mut fl) };
                        io.b = fl;
                    }
                    7 => io.b = unsafe { sift_lease_vblock_cursor(&sloc) },
                    8 => host_try(|eb| unsafe { sift_f2_pg_vac_delay_point_try(eb) })?,
                    9 => {
                        io.b = unsafe {
                            sift_tbl_vacuum_tid_limit(sift_f2_step_budget(), io.a as c_int)
                        }
                    }
                    _ => {}
                }
            }
            6 => {
                let s = unsafe { sift_tbl_vm_orphan_read(rel) };
                io.seen.orphans = s.orphans;
                io.seen.swept = s.swept;
                io.seen.made = s.made;
            }
            7 => {
                let s = CSiftVmOrphanSeen {
                    orphans: io.seen.orphans,
                    swept: io.seen.swept,
                    made: io.seen.made,
                };
                io.b0 = unsafe { sift_tbl_vm_orphan_clear(rel, s) };
            }
            8 => {
                let c = unsafe { &mut *vp.cast::<VmHostCtx>() };
                if c.store.is_null() {
                    c.store = store_open_impl(c.rel)?;
                }
                let mut meta = SiftColMetaPageData::default();
                host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(c.rel, &mut meta, eb) })?;
                c.entries.clear();
                if meta.partdir_root_blk != INVALID_BLOCK_NUMBER {
                    let (raw, _) = collect_range_inner(
                        c.rel,
                        meta.partdir_root_blk,
                        meta.partdir_level as u16,
                        None,
                        None,
                        false,
                    )?;
                    c.entries.extend(raw.into_iter().map(|e| unsafe {
                        core::ptr::read(
                            (&e as *const SiftPartitionEntry).cast::<CSiftPartitionEntry>(),
                        )
                    }));
                }
                io.i0 = c.entries.len() as c_int;
            }
            9 => {
                let c = unsafe { &mut *vp.cast::<VmHostCtx>() };
                let out = unsafe { &mut *io.p0.cast::<CVmPartSnap>() };
                *out = CVmPartSnap::default();
                let ent = c.entries[io.i0 as usize];
                let mut cur: CSiftPartitionEntry = unsafe { zeroed() };
                let mut tv: CSiftPartTailView = unsafe { zeroed() };
                let mut found = false;
                let mut parts: Vec<CSiftPartDesc> = Vec::new();
                unsafe {
                    sift_part_lock_acquire(
                        c.rel,
                        ent.part_id as u32,
                        SIFT_PART_CHANGE,
                        PG_SHARE_LOCK,
                        false,
                    )
                };
                let lock_res = (|| -> Result<(), SiftError> {
                    host_try(|eb| unsafe {
                        sift_r3_del_manifest_find_entry_try(
                            c.rel,
                            ent.part_id,
                            ent.key_lo.as_ptr(),
                            (&raw mut cur).cast(),
                            &mut found,
                            eb,
                        )
                    })?;
                    if found {
                        let cur_ref = unsafe {
                            &*(&cur as *const CSiftPartitionEntry).cast::<SiftPartitionEntry>()
                        };
                        part_tail_read_inner(c.rel, cur_ref, unsafe {
                            &mut *ptr::from_mut(&mut tv).cast()
                        })?;
                        let v = read_parts_vec(c.rel, cur_ref, None, None, None, None)?
                            .unwrap_or_default();
                        parts = v
                            .into_iter()
                            .map(|p| unsafe { core::ptr::read(ptr::from_ref(&p).cast()) })
                            .collect();
                    }
                    Ok(())
                })();
                unsafe {
                    sift_part_lock_release(
                        c.rel,
                        ent.part_id as u32,
                        SIFT_PART_CHANGE,
                        PG_SHARE_LOCK,
                    )
                };
                lock_res?;
                out.found = found;
                if found {
                    let mut nw = 0u64;
                    let mut cd_ok = false;
                    out.has_col_delta = tv.has_col_delta;
                    host_try(|eb| unsafe {
                        vm_cd_newest_try(c.rel, ptr::from_ref(&cur).cast(), &mut nw, &mut cd_ok, eb)
                    })?;
                    out.col_delta_ok = cd_ok;
                    out.col_delta_newest = nw;
                    out.part_desc_bytes = size_of::<CSiftPartDesc>() * parts.len();
                    c.cur_l0.clear();
                    c.cur_pd.clear();
                    c.cur_metas.clear();
                    if tv.l0_head != INVALID_BLOCK_NUMBER {
                        let mut tmp = ptr::null_mut();
                        host_try(|eb| unsafe {
                            sift_f2s3_chk_mcxt_create_try(
                                c"sift vm unsettled".as_ptr(),
                                &mut tmp,
                                eb,
                            )
                        })?;
                        let old = unsafe { sift_r3_mcxt_switch(tmp) };
                        let l0_res = (|| -> Result<(), SiftError> {
                            let mut rb = ptr::null_mut();
                            let spec = ptr::from_ref(unsafe { &(*c.store).spec });
                            host_try(|eb| unsafe {
                                sift_r3_rowbuf_new_named(
                                    spec.cast(),
                                    c"sift row buffer".as_ptr(),
                                    &mut rb,
                                    eb,
                                )
                            })?;
                            let mut read_ok = false;
                            let mut pgs = ptr::null_mut();
                            let mut npg: c_int = 0;
                            let r = host_try(|eb| unsafe {
                                sift_r3_l0_slab_read_full(
                                    c.rel,
                                    cur.part_id,
                                    tv.l0_head,
                                    rb.cast(),
                                    spec.cast(),
                                    ptr::null_mut(),
                                    0,
                                    ptr::null(),
                                    &mut pgs,
                                    &mut npg,
                                    &mut read_ok,
                                    eb,
                                )
                            });
                            if r.is_ok() {
                                let rbr = unsafe {
                                    &*rb.cast::<crate::f2d_storage_ffi::abi_structs::CSiftRowBuf>()
                                };
                                if rbr.n > 0 {
                                    let sl = unsafe {
                                        core::slice::from_raw_parts(rbr.tid, rbr.n as usize)
                                    };
                                    c.cur_l0.extend_from_slice(sl);
                                }
                            }
                            unsafe { sift_rowbuf_free(rb) };
                            r
                        })();
                        unsafe {
                            sift_r3_mcxt_switch(old);
                            sift_mem_release_os(0);
                            pg_mcxt_delete(tmp);
                        }
                        l0_res?;
                        if !c.cur_l0.is_empty() {
                            out.l0_tids = c.cur_l0.as_ptr();
                            out.nl0 = c.cur_l0.len() as c_int;
                        }
                    }
                    if tv.pd_head != INVALID_BLOCK_NUMBER {
                        let mut nr: c_int = 0;
                        let mut recs: *mut CPendDelRec = ptr::null_mut();
                        let mut pgs = ptr::null_mut();
                        let mut npg: c_int = 0;
                        host_try(|eb| unsafe {
                            sift_r3_pend_del_read_chain(
                                c.rel,
                                cur.part_id,
                                tv.pd_head,
                                ptr::null_mut(),
                                &mut nr,
                                &mut pgs,
                                &mut npg,
                                ptr::null_mut(),
                                false,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                &mut recs,
                                eb,
                            )
                        })?;
                        if nr > 0 && !recs.is_null() {
                            for k in 0..nr as usize {
                                c.cur_pd.push(unsafe { (*recs.add(k)).tid });
                            }
                            out.pd_tids = c.cur_pd.as_ptr();
                            out.npd = nr;
                        }
                        if !recs.is_null() {
                            unsafe { crate::f2d_storage_ffi::abi::pg_free(recs.cast()) };
                        }
                        if !pgs.is_null() {
                            unsafe { crate::f2d_storage_ffi::abi::pg_free(pgs.cast()) };
                        }
                    }
                    c.cur_parts = parts;
                    for d in &mut c.cur_parts {
                        let mut out_len = 0u32;
                        host_try(|eb| unsafe {
                            sift_r3_dv_refresh_desc(
                                c.rel,
                                (d as *mut CSiftPartDesc).cast(),
                                &mut out_len,
                                eb,
                            )
                        })?;
                    }
                    for d in &c.cur_parts {
                        c.cur_metas.push(CVmPartMeta {
                            tid_min: d.tid_min,
                            tid_max: d.tid_max,
                            max_xid: d.max_xid,
                            dv_max_xid: d.dv_max_xid,
                            flags: u32::from(d.flags),
                            part_id: cur.part_id as u32,
                            ext_flags: d.ext_flags,
                            has_dv: d.dv_blk != INVALID_BLOCK_NUMBER,
                            pad: [0; 6],
                            part_ptr: (d as *const CSiftPartDesc).cast(),
                        });
                    }
                    if !c.cur_metas.is_empty() {
                        out.parts = c.cur_metas.as_ptr();
                        out.nparts = c.cur_metas.len() as c_int;
                    }
                }
            }
            10 => {
                let mut vb = 0i32;
                let mut pg = ptr::null_mut::<u8>();
                let mut ok = false;
                host_try(|eb| unsafe {
                    sift_f2_pg_vm_op_try(
                        rel,
                        7,
                        io.a,
                        0,
                        0,
                        0,
                        ptr::from_mut(&mut vb).cast(),
                        ptr::from_mut(&mut pg).cast(),
                        ptr::null(),
                        ptr::null(),
                        ptr::null_mut(),
                        &mut ok,
                        eb,
                    )
                })?;
                if ok {
                    let even = io.p0.cast::<u64>();
                    let odd = io.p1.cast::<u64>();
                    let words = unsafe { pg.add(24).cast::<u64>() };
                    const EVEN_MASK: u64 = 0x5555_5555_5555_5555;
                    for w in 0..1021usize {
                        let wd = unsafe { *words.add(w) };
                        unsafe {
                            *even.add(w) = wd & EVEN_MASK;
                            *odd.add(w) = (wd >> 1) & EVEN_MASK;
                        }
                    }
                    let _ = host_try(|eb| unsafe {
                        sift_f2_pg_vm_op_try(
                            rel,
                            6,
                            0,
                            0,
                            0,
                            0,
                            ptr::from_mut(&mut vb).cast(),
                            ptr::null_mut(),
                            ptr::null(),
                            ptr::null(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            eb,
                        )
                    });
                }
            }
            11 => {
                let c = unsafe { &mut *vp.cast::<VmHostCtx>() };
                let mut pin_raw = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_r3_pin_open(
                        c.rel,
                        c.store.cast(),
                        io.cp0.cast(),
                        io.u0,
                        false,
                        &mut pin_raw,
                        eb,
                    )
                })?;
                let pin_held = hold_pin_try(pin_raw)?;
                let res = (|| -> Result<(), SiftError> {
                    let pin = unsafe { &*pin_held.cast::<CSiftF2PartPin>() };
                    let ng = unsafe { (*pin.part).hdr.ngranules };
                    let gdir = pin.gdir.cast::<CGranuleDesc>();
                    let cb: unsafe extern "C" fn(*mut c_void, u64) =
                        unsafe { core::ptr::read((&io.p0 as *const *mut c_void).cast()) };
                    let mut tids = vec![0u64; SIFT_GRANULE_ROWS];
                    for g in 0..ng {
                        let gd = unsafe { &*gdir.add(g as usize) };
                        host_try(|eb| unsafe { sift_f2_pg_vac_delay_point_try(eb) })?;
                        if (gd.tid_max >> 16) < io.a || (gd.tid_min >> 16) >= io.b {
                            continue;
                        }
                        host_try(|eb| unsafe {
                            sift_r3_pin_granule_tids(c.rel, pin_held, g, tids.as_mut_ptr(), eb)
                        })?;
                        for &t in tids.iter().take(usize::from(gd.nrows)) {
                            unsafe { cb(io.p1, t) };
                        }
                    }
                    Ok(())
                })();
                unsafe { sift_f2_pin_unhold(pin_held) };
                res?;
            }
            12 => {
                let changes = io.cp0.cast::<u64>();
                let mut cloc = CRelFileLocator::default();
                unsafe {
                    sift_f2_pg_rel_info(
                        rel,
                        &mut cloc,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )
                };
                let sloc = to_shm_loc(cloc);
                let mut lkd = 0u32;
                for i in 0..SIFT_VM_LOCK_SLOTS as u32 {
                    if (io.u0 & (1u32 << i)) == 0 {
                        continue;
                    }
                    let mut got = false;
                    host_try(|eb| unsafe {
                        sift_f2_pg_vm_op_try(
                            rel,
                            8,
                            0,
                            0,
                            i,
                            0,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null(),
                            ptr::null(),
                            ptr::null_mut(),
                            &mut got,
                            eb,
                        )
                    })?;
                    if got {
                        if unsafe {
                            sift_shm_tid_vm_changes(&sloc, i, false) == *changes.add(i as usize)
                        } {
                            lkd |= 1u32 << i;
                        } else {
                            let _ = crate::r3_tbl2_ffi::pg_leaf::vm_call_u64_b(
                                rel,
                                9,
                                0,
                                0,
                                i,
                                0,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null(),
                                ptr::null(),
                            )?;
                        }
                    }
                }
                io.u1 = lkd;
            }
            13 => {
                if io.i0 > 0 {
                    let _ = crate::r3_tbl2_ffi::pg_leaf::vm_call_u64_b(
                        rel,
                        10,
                        io.a,
                        u64::from(io.fl),
                        io.u0,
                        io.i0 as u32,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        io.cp0,
                        io.cp1,
                    )?;
                }
                for i in 0..SIFT_VM_LOCK_SLOTS as u32 {
                    if (io.u1 & (1u32 << i)) != 0 {
                        let _ = crate::r3_tbl2_ffi::pg_leaf::vm_call_u64_b(
                            rel,
                            9,
                            0,
                            0,
                            i,
                            0,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null(),
                            ptr::null(),
                        )?;
                    }
                }
            }
            14 => {
                let cap = unsafe { sift_f2_step_budget() };
                let indexes = io.p0.cast::<*mut c_void>();
                let stats = io.p1.cast::<*mut c_void>();
                let mut batch = CSiftVacOrphanBatch {
                    limit: 0,
                    rs: ptr::null_mut(),
                    deferred: false,
                };
                unsafe { sift_tbl_vacuum_orphan_batch_init(&mut batch, io.a) };
                let mut i = 0;
                let res = (|| -> Result<(), SiftError> {
                    while i < io.i0 && !unsafe { sift_maint_step_spent(cap) } {
                        let idx_rel = unsafe { *indexes.add(i as usize) };
                        let stat_slot = unsafe { stats.add(i as usize) };
                        host_try(|eb| unsafe {
                            sift_f2_pg_vm_op_try(
                                rel,
                                12,
                                io.p2 as usize as u64,
                                stat_slot as usize as u64,
                                0,
                                0,
                                idx_rel,
                                (&mut batch as *mut CSiftVacOrphanBatch).cast(),
                                io.cp0,
                                io.cp1,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                eb,
                            )
                        })?;
                        i += 1;
                    }
                    Ok(())
                })();
                unsafe { sift_tbl_vacuum_orphan_batch_free(&mut batch) };
                res?;
                host_try(|eb| unsafe { sift_r3_l0_pace_pay_try(eb) })?;
                io.b0 = i == io.i0 && !batch.deferred;
            }
            15 => match io.i0 {
                1 => {
                    let _ = crate::r3_tbl2_ffi::pg_leaf::vm_call_u64_b(
                        rel,
                        13,
                        0,
                        0,
                        0,
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null(),
                        ptr::null(),
                    )?;
                }
                2 => {
                    let (packed, _) = crate::r3_tbl2_ffi::pg_leaf::vm_call_u64_b(
                        rel,
                        11,
                        0,
                        0,
                        0,
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null(),
                        ptr::null(),
                    )?;
                    io.u0 = packed as u32;
                    io.u1 = (packed >> 32) as u32;
                }
                3 => host_try(|eb| unsafe {
                    vm_store_try(
                        rel,
                        io.b0,
                        true,
                        io.u0,
                        io.u1,
                        io.a,
                        io.u2,
                        io.u3,
                        sift_rs_vm_counts_stored,
                        eb,
                    )
                })?,
                _ => {}
            },
            16 => {
                let mut cp = if io.i0 > 0 {
                    unsafe {
                        core::slice::from_raw_parts(
                            io.cp0.cast::<CSiftVmClearRange>(),
                            io.i0 as usize,
                        )
                    }
                    .to_vec()
                } else {
                    Vec::new()
                };
                unsafe {
                    sift_tbl_vm_recycle_sweep(
                        rel,
                        io.a,
                        io.b,
                        if cp.is_empty() {
                            ptr::null_mut()
                        } else {
                            cp.as_mut_ptr()
                        },
                        io.i0,
                    );
                }
            }
            _ => {}
        }
        Ok(())
    })
}

/* ---- SIFT_TESTING SQL helper: sift_rs_test_vm_lease_fill ---- */

#[cfg(feature = "testing")]
mod test_vm_lease {
    use super::*;
    use crate::tbc_rest_ffi::shm_tid::{
        sift_shm_tid_lease_acquire, sift_shm_tid_lease_release, sift_tid_dyn_test_disable,
    };

    const SIFT_SHM_TID_LEASES: usize = 4096;

    struct LeaseFillState {
        reg: bool,
        filled: Vec<(c_int, u64)>,
    }

    thread_local! {
        static LEASE_FILL: RefCell<LeaseFillState> = const {
            RefCell::new(LeaseFillState { reg: false, filled: Vec::new() })
        };
    }

    extern "C" fn unfill_cb(_c: c_int, _a: usize) {
        LEASE_FILL.with(|cell| {
            let mut st = cell.borrow_mut();
            while let Some((slot, seq)) = st.filled.pop() {
                unsafe { sift_shm_tid_lease_release(slot, seq) };
            }
        });
        unsafe { sift_tid_dyn_test_disable(false) };
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_rs_test_vm_lease_fill(
        n: c_int,
        out_nfilled: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        ffi_guard!(err, {
            let lim = n.clamp(0, SIFT_SHM_TID_LEASES as c_int) as usize;
            LEASE_FILL.with(|cell| {
                let mut st = cell.borrow_mut();
                if !st.reg {
                    unsafe { sift_shm_register_before_exit(unfill_cb, 0) };
                    st.reg = true;
                }
                if n >= SIFT_SHM_TID_LEASES as c_int {
                    unsafe { sift_tid_dyn_test_disable(true) };
                }
                while st.filled.len() < lim {
                    let loc = RelFileLocator {
                        spc_oid: 1,
                        db_oid: 2,
                        rel_number: 4_000_000 + st.filled.len() as u32,
                    };
                    let mut seq = 0u64;
                    let slot = unsafe { sift_shm_tid_lease_acquire(&loc, &mut seq) };
                    if slot < 0 {
                        break;
                    }
                    st.filled.push((slot, seq));
                }
                unsafe { *out_nfilled = st.filled.len() as c_int };
            });
            Ok(())
        })
    }
}
