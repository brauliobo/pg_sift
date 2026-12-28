use crate::leaf::vac::VacCompactChunksTryArgs;
use crate::leaf::vm::*;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
fn anchor_sane(a: &CSiftColDeltaAnchor) -> bool {
    let has = a.delta_head_blkno != INVALID_BLOCK_NUMBER;
    a.magic == SIFT_COL_DELTA_ANCHOR_MAGIC
        && a.version == SIFT_COL_DELTA_ANCHOR_VER
        && a.pad == 0
        && (a.flags & !SIFT_CDLA_KNOWN) == 0
        && if has { a.npages >= 1 } else { a.npages == 0 }
}
pub unsafe fn vm_cd_newest_try(
    rel: *mut sift_abi::HostRel,
    e: *const c_void,
    out_nw: &mut u64,
    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ent = &*e.cast::<CSiftPartitionEntry>();
        *out_nw = 0;
        if (ent.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 {
            *out_ok = true;
            return Ok(());
        }
        let a_raw = read_col_delta_inner(rel, &*e.cast::<SiftPartitionEntry>())?;
        let a: CSiftColDeltaAnchor = core::ptr::read((&raw const a_raw).cast());
        if !anchor_sane(&a) {
            *out_ok = false;
            return Ok(());
        }
        if a.delta_head_blkno == INVALID_BLOCK_NUMBER {
            *out_ok = true;
            return Ok(());
        }
        let mut d = CdDiskReader {
            rel,
            part_id: ent.part_id as u32,
            snap_manifest_ver: 0,
            head_mask: ptr::null_mut(),
        };
        let r = sift_col_delta_disk_reader(&mut d);
        let mut hi = a.max_xid;
        let mut page = vec![0u8; BLCKSZ];
        let (mut blk, mut ok) = (a.delta_head_blkno, true);
        if (a.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
            let _guard = StructReadGuard::begin(rel)?;
            if (ent.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
                let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
                let ok_tv = part_tail_read_chain_inner(
                    rel,
                    &*e.cast::<SiftPartitionEntry>(),
                    0,
                    0,
                    &mut *ptr::from_mut(&mut tv),
                )?;
                let tv_cd: CSiftColDeltaAnchor =
                    core::ptr::read(ptr::from_ref(&tv.col_delta).cast());
                if !ok_tv || !tv.has_col_delta || tv_cd.delta_head_blkno != a.delta_head_blkno {
                    ok = false;
                }
            }
            let mut seen = 0u32;
            while ok && blk != INVALID_BLOCK_NUMBER {
                let rd = (r.read_dir)(r.ctx, blk, page.as_mut_ptr().cast());
                let chk = sift_cddir_page_check(page.as_ptr().cast());
                if seen >= u32::from(a.npages) || !rd.is_null() || !chk.is_null() {
                    ok = false;
                    break;
                }
                let dh = &*page
                    .as_ptr()
                    .add(SIFT_PAGE_HEADER_SIZE)
                    .cast::<CSiftColDeltaDirHdr>();
                hi = hi.max(dh.max_xid);
                blk = dh.next_dir_blk;
                seen += 1;
            }
        } else {
            for _ in 0..a.npages {
                if blk == INVALID_BLOCK_NUMBER
                    || !(r.read)(r.ctx, blk, page.as_mut_ptr().cast()).is_null()
                    || !sift_col_delta_page_check(page.as_ptr()).is_null()
                {
                    ok = false;
                    break;
                }
                let ph = &*page
                    .as_ptr()
                    .add(SIFT_PAGE_HEADER_SIZE)
                    .cast::<CSiftColDeltaPageData>();
                hi = hi.max(ph.max_xid);
                blk = ph.prev_blk;
            }
        }
        if ok {
            *out_nw = hi;
        }
        *out_ok = ok;
        Ok(())
    }
}
pub fn maint_step_info(cap: u64, act: &mut bool, sp: &mut bool, bytes: &mut u64) {
    *act = sift_maint_step_active();
    *sp = sift_maint_step_spent(cap);
    *bytes = sift_maint_step_bytes();
}
pub unsafe fn vm_fold_col_deltas_try(
    rel: *mut sift_abi::HostRel,
    out_err: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (oldest_xid, _) = {
            let __a = crate::leaf::VmCallU64BArgs::new(
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
            );
            crate::leaf::vm_call_u64_b(rel, 14, 0, 0, 0, 0, __a)
        }?;
        let nx = sift_f2d_read_next_fxid();
        let horizon = sift_r3_vac_cutoff_allowable(nx, oldest_xid as u32);
        *out_err = 0;
        crate::leaf::ddl::ddl_flush_all_slabs_try(rel)?;
        let meta = crate::leaf::read_col_meta(rel)?;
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
            crate::leaf::check_interrupts()?;
            if (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 {
                continue;
            }
            let ep = (e as *const SiftPartitionEntry).cast::<CSiftPartitionEntry>();
            let parts = read_parts_vec(rel, e, None, None, None, None)?.unwrap_or_default();
            let np = parts.len() as i32;
            let mut gens = vec![0u64; parts.len().max(1)];
            let mut ngens: c_int = 0;
            crate::leaf::cd_fold::cd_phase_visit(2);
            sift_rs_col_delta_fold_gens(SiftRsColDeltaFoldGensArgs {
                rel,
                entry: ep.cast(),
                parts: parts.as_ptr().cast(),
                nparts: np,
                horizon,
                fold_short: true,
                gens: gens.as_mut_ptr(),
                ngens: 0,
                out_ngens: &mut ngens,
            })?;
            if ngens > 0 {
                let store = store_open_impl(rel)?;
                let mut left = u64::MAX;
                sift_r3_vac_compact_chunks_try(VacCompactChunksTryArgs {
                    r: rel.cast(),
                    s: store.cast(),
                    e: ep.cast(),
                    pts: parts.as_ptr().cast(),
                    np,
                    gens: gens.as_ptr(),
                    ng: ngens,
                    kd: false,
                    ox_u: horizon,
                    rl: &mut left,
                })?;
            }
            let mut gc_out: CSiftColDeltaGc = FromZeros::new_zeroed();
            sift_rs_col_delta_gc(rel, e.part_id, e.key_lo.as_ptr(), horizon, &mut gc_out)?;
            let remote = parts
                .iter()
                .any(|p| (p.ext_flags & SIFT_PART_EXT_REMOTE) != 0);
            let mut fresh: CSiftPartitionEntry = FromZeros::new_zeroed();
            sift_rs_col_delta_fresh_entry(
                rel,
                e.part_id,
                e.key_lo.as_ptr(),
                (&raw mut fresh).cast(),
            )?;
            let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
            part_tail_read_inner(
                rel,
                &*(&raw const fresh).cast::<SiftPartitionEntry>(),
                &mut *ptr::from_mut(&mut tv),
            )?;
            if tv.has_col_delta {
                *out_err = if remote { 2 } else { 1 };
                break;
            }
            sift_r3_l0_pace_pay_try()?;
        }
        Ok(())
    }
}
/* ---- VM Sweep Host Context & IO (replaces sift_r3_vm_io_try) ---- */
#[allow(missing_debug_implementations)]
pub struct VmHostCtx {
    rel: *mut sift_abi::HostRel,
    store: *mut CSiftF2Store,
    entries: Vec<CSiftPartitionEntry>,
    plan_parts: Vec<Vec<CSiftPartDesc>>,
    cur_metas: Vec<CVmPartMeta>,
    cur_l0: Vec<u64>,
    cur_pd: Vec<u64>,
}
pub unsafe fn vm_ctx_end(vp: *mut VmHostCtx) {
    if !vp.is_null() {
        unsafe { drop(Box::from_raw(vp.cast::<VmHostCtx>())) };
    }
}
pub unsafe fn vm_io_try(
    rel: *mut sift_abi::HostRel,
    vp: *mut VmHostCtx,
    op: c_int,
    io_p: *mut CVmIo,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let io = &mut *io_p;
        match op {
            1 => {
                let nc = Box::into_raw(Box::new(VmHostCtx {
                    rel,
                    store: ptr::null_mut(),
                    entries: Vec::new(),
                    plan_parts: Vec::new(),
                    cur_metas: Vec::new(),
                    cur_l0: Vec::new(),
                    cur_pd: Vec::new(),
                }));
                io.p0 = nc.cast();
            }
            2 => {
                let c = &mut *vp;
                c.entries.clear();
                c.plan_parts.clear();
                c.cur_metas.clear();
                c.cur_l0.clear();
                c.cur_pd.clear();
            }
            3 => {
                let flags = crate::leaf::rel_flags(rel);
                io.b0 = sift_tbl_vm_active(rel);
                io.b1 = (flags & ((1 << 0) | (1 << 1))) != 0;
                io.b2 = (flags & (1 << 2)) != 0;
                io.b3 = sift_maint_step_spent(sift_f2_step_budget());
                io.sz = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2);
            }
            4 => {
                let out = &mut *io.p0.cast::<CVmMetaSnap>();
                let m = crate::leaf::read_col_meta(rel)?;
                let cloc = crate::leaf::file_locator(rel);
                let sloc = to_shm_loc(cloc);
                out.next_vblock = m.next_vblock;
                out.ro_compat_flags = m.common.ro_compat_flags;
                out.next_xid = sift_f2d_read_next_fxid();
                out.state_flags = m.state_flags;
                out.pad = 0;
                for i in 0..SIFT_VM_LOCK_SLOTS {
                    out.changes[i] = sift_shm_tid_vm_changes(&sloc, i as u32, false);
                }
            }
            5 => {
                let cloc = crate::leaf::file_locator(rel);
                let sloc = to_shm_loc(cloc);
                match io.i0 {
                    1 => {
                        let _ = sift_ttl_rearm_rocompat(rel);
                    }
                    2 => io.b = sift_tbl_vm_recycle_gen(rel),
                    3 => vm_store_try(VmStoreTryArgs {
                        rel,
                        en: false,
                        cnt: false,
                        av: 0,
                        af: 0,
                        tot: 0,
                        sf: 1u32 << 4,
                        cf: 0,
                        chk: sift_rs_vm_counts_stored,
                    })?,
                    4 => sift_tbl_vm_recycle_drain_runs(rel),
                    5 => {
                        let mut fl = 0u64;
                        let mut interrupted = false;
                        io.b0 = sift_rs_shm_tid_lease_floor(&sloc, io.a, &mut fl, &mut interrupted);
                        io.b = fl;
                    }
                    6 => {
                        let mut fl = io.a;
                        sift_tbl_vm_recycle_resv_floor(rel, &mut fl);
                        io.b = fl;
                    }
                    7 => io.b = sift_lease_vblock_cursor(&sloc),
                    8 => host_result!(sift_f2_pg_vac_delay_point_try())?,
                    9 => io.b = sift_tbl_vacuum_tid_limit(sift_f2_step_budget(), io.a as i32),
                    _ => {}
                }
            }
            6 => {
                let s = sift_tbl_vm_orphan_read(rel);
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
                io.b0 = sift_tbl_vm_orphan_clear(rel, s);
            }
            8 => {
                let c = &mut *vp;
                if c.store.is_null() {
                    c.store = store_open_impl(c.rel)?;
                }
                let meta = crate::leaf::read_col_meta(c.rel)?;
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
                    c.entries
                        .extend(raw.into_iter().map(|e| {
                            core::ptr::read((&raw const e).cast::<CSiftPartitionEntry>())
                        }));
                }
                io.i0 = c.entries.len() as i32;
            }
            9 => {
                let c = &mut *vp;
                let out = &mut *io.p0.cast::<CVmPartSnap>();
                *out = CVmPartSnap::default();
                let ent = c.entries[io.i0 as usize];
                let mut cur: CSiftPartitionEntry = FromZeros::new_zeroed();
                let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
                let mut found = false;
                let mut parts: Vec<CSiftPartDesc> = Vec::new();
                sift_part_lock_acquire(
                    c.rel,
                    ent.part_id as u32,
                    SIFT_PART_CHANGE,
                    PG_SHARE_LOCK,
                    false,
                );
                let lock_res = (|| -> Result<(), SiftError> {
                    sift_r3_del_manifest_find_entry_try(
                        c.rel,
                        ent.part_id,
                        ent.key_lo.as_ptr(),
                        (&raw mut cur).cast(),
                        &mut found,
                    )?;
                    if found {
                        let cur_ref = &*(&raw const cur).cast::<SiftPartitionEntry>();
                        part_tail_read_inner(c.rel, cur_ref, &mut *ptr::from_mut(&mut tv))?;
                        let v = read_parts_vec(c.rel, cur_ref, None, None, None, None)?
                            .unwrap_or_default();
                        parts = v
                            .into_iter()
                            .map(|p| core::ptr::read(ptr::from_ref(&p).cast()))
                            .collect();
                    }
                    Ok(())
                })();
                sift_part_lock_release(c.rel, ent.part_id as u32, SIFT_PART_CHANGE, PG_SHARE_LOCK);
                lock_res?;
                out.found = found;
                if found {
                    let mut nw = 0u64;
                    let mut cd_ok = false;
                    out.has_col_delta = tv.has_col_delta;
                    vm_cd_newest_try(c.rel, ptr::from_ref(&cur).cast(), &mut nw, &mut cd_ok)?;
                    out.col_delta_ok = cd_ok;
                    out.col_delta_newest = nw;
                    out.part_desc_bytes = size_of::<CSiftPartDesc>() * parts.len();
                    c.cur_l0.clear();
                    c.cur_pd.clear();
                    c.cur_metas.clear();
                    if tv.l0_head != INVALID_BLOCK_NUMBER {
                        let tmp = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                            sift_f2s3_chk_mcxt_create_try(c"sift vm unsettled".as_ptr(), output, eb)
                        })?;
                        let old = sift_r3_mcxt_switch(tmp);
                        let l0_res = (|| -> Result<(), SiftError> {
                            let mut rb = ptr::null_mut();
                            let spec = ptr::from_ref(&(*c.store).spec);
                            sift_r3_rowbuf_new_named(
                                spec.cast(),
                                c"sift row buffer".as_ptr(),
                                &mut rb,
                            )?;
                            let mut read_ok = false;
                            let mut pgs = ptr::null_mut();
                            let mut npg: c_int = 0;
                            let r = sift_r3_l0_slab_read_full(
                                c.rel,
                                cur.part_id,
                                tv.l0_head,
                                rb.cast(),
                                spec,
                                ptr::null_mut(),
                                0,
                                ptr::null(),
                                &mut pgs,
                                &mut npg,
                                &mut read_ok,
                            );
                            if r.is_ok() {
                                let rbr = &*rb.cast::<crate::types::CSiftRowBuf>();
                                if rbr.n > 0 {
                                    let sl = core::slice::from_raw_parts(rbr.tid, rbr.n as usize);
                                    c.cur_l0.extend_from_slice(sl);
                                }
                            }
                            sift_rowbuf_free(rb);
                            r
                        })();
                        sift_r3_mcxt_switch(old);
                        sift_mem_release_os(0);
                        pg_mcxt_delete(tmp);
                        l0_res?;
                        if !c.cur_l0.is_empty() {
                            out.l0_tids = c.cur_l0.as_ptr();
                            out.nl0 = c.cur_l0.len() as i32;
                        }
                    }
                    if tv.pd_head != INVALID_BLOCK_NUMBER {
                        let mut nr: c_int = 0;
                        let mut recs = ptr::null_mut();
                        let mut pgs = ptr::null_mut();
                        let mut npg: c_int = 0;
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
                        )?;
                        if nr > 0 && !recs.is_null() {
                            for k in 0..nr as usize {
                                c.cur_pd.push((*recs.add(k)).tid);
                            }
                            out.pd_tids = c.cur_pd.as_ptr();
                            out.npd = nr;
                        }
                        if !recs.is_null() {
                            crate::host::pg_free(recs.cast());
                        }
                        if !pgs.is_null() {
                            crate::host::pg_free(pgs.cast());
                        }
                    }
                    for d in &mut parts {
                        let mut out_len = 0u32;
                        sift_r3_dv_refresh_desc(
                            c.rel,
                            (d as *mut CSiftPartDesc).cast(),
                            &mut out_len,
                        )?;
                    }
                    for d in &parts {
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
                    if !parts.is_empty() {
                        c.plan_parts.push(parts);
                        out.parts = c.cur_metas.as_ptr();
                        out.nparts = c.cur_metas.len() as i32;
                    }
                }
            }
            10 => {
                let mut vb = 0i32;
                let mut pg = ptr::null_mut::<u8>();
                let ok = sift_pg_base::guard::host_out(false, |output, eb| {
                    let __a = SiftF2PgVmOpTryArgs::new(
                        ptr::from_mut(&mut vb).cast(),
                        ptr::from_mut(&mut pg).cast(),
                        ptr::null(),
                        ptr::null(),
                        ptr::null_mut(),
                        output,
                        eb,
                    );
                    sift_f2_pg_vm_op_try(rel, 7, io.a, 0, 0, 0, __a)
                })?;
                if ok {
                    let even = io.p0.cast::<u64>();
                    let odd = io.p1.cast::<u64>();
                    let words = pg.add(24).cast::<u64>();
                    const EVEN_MASK: u64 = 0x5555_5555_5555_5555;
                    for (w, &wd) in sift_pg_base::guard::opt_slice(words, 1021usize)
                        .iter()
                        .enumerate()
                    {
                        *even.add(w) = wd & EVEN_MASK;
                        *odd.add(w) = (wd >> 1) & EVEN_MASK;
                    }
                    let _ = sift_pg_base::guard::call_host(|__err| {
                        let __a = SiftF2PgVmOpTryArgs::new(
                            ptr::from_mut(&mut vb).cast(),
                            ptr::null_mut(),
                            ptr::null(),
                            ptr::null(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            __err,
                        );
                        sift_f2_pg_vm_op_try(rel, 6, 0, 0, 0, 0, __a)
                    });
                }
            }
            11 => {
                let c = &mut *vp;
                let mut pin_raw = ptr::null_mut();
                sift_r3_pin_open(c.rel, c.store, io.cp0.cast(), io.u0, false, &mut pin_raw)?;
                let pin_held = hold_pin_try(pin_raw)?;
                let res = (|| -> Result<(), SiftError> {
                    let pin = &*pin_held.cast::<CSiftF2PartPin>();
                    let ng = (*pin.part).hdr.ngranules;
                    let gdir = pin.gdir;
                    let cb: unsafe extern "C" fn(*mut c_void, u64) =
                        core::ptr::read((&io.p0 as *const *mut c_void).cast());
                    let mut tids = vec![0u64; SIFT_GRANULE_ROWS];
                    for g in 0..ng {
                        let gd = &*gdir.add(g as usize);
                        host_result!(sift_f2_pg_vac_delay_point_try())?;
                        if (gd.tid_max >> 16) < io.a || (gd.tid_min >> 16) >= io.b {
                            continue;
                        }
                        sift_r3_pin_granule_tids(c.rel, pin_held, g, tids.as_mut_ptr())?;
                        for &t in tids.iter().take(usize::from(gd.nrows)) {
                            cb(io.p1, t);
                        }
                    }
                    Ok(())
                })();
                sift_f2_pin_unhold(pin_held.cast());
                res?;
            }
            12 => {
                let changes = io.cp0.cast::<u64>();
                let cloc = crate::leaf::file_locator(rel);
                let sloc = to_shm_loc(cloc);
                let mut lkd = 0u32;
                for i in 0..SIFT_VM_LOCK_SLOTS as u32 {
                    if (io.u0 & (1u32 << i)) == 0 {
                        continue;
                    }
                    let got = sift_pg_base::guard::host_out(false, |output, eb| {
                        let __a = SiftF2PgVmOpTryArgs::new(
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null(),
                            ptr::null(),
                            ptr::null_mut(),
                            output,
                            eb,
                        );
                        sift_f2_pg_vm_op_try(rel, 8, 0, 0, i, 0, __a)
                    })?;
                    if got {
                        if sift_shm_tid_vm_changes(&sloc, i, false) == *changes.add(i as usize) {
                            lkd |= 1u32 << i;
                        } else {
                            let _ = {
                                let __a = crate::leaf::VmCallU64BArgs::new(
                                    ptr::null_mut(),
                                    ptr::null_mut(),
                                    ptr::null(),
                                    ptr::null(),
                                );
                                crate::leaf::vm_call_u64_b(rel, 9, 0, 0, i, 0, __a)
                            }?;
                        }
                    }
                }
                io.u1 = lkd;
            }
            13 => {
                if io.i0 > 0 {
                    let _ = {
                        let __a = crate::leaf::VmCallU64BArgs::new(
                            ptr::null_mut(),
                            ptr::null_mut(),
                            io.cp0,
                            io.cp1,
                        );
                        crate::leaf::vm_call_u64_b(
                            rel,
                            10,
                            io.a,
                            u64::from(io.fl),
                            io.u0,
                            io.i0 as u32,
                            __a,
                        )
                    }?;
                }
                for i in 0..SIFT_VM_LOCK_SLOTS as u32 {
                    if (io.u1 & (1u32 << i)) != 0 {
                        let _ = {
                            let __a = crate::leaf::VmCallU64BArgs::new(
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null(),
                                ptr::null(),
                            );
                            crate::leaf::vm_call_u64_b(rel, 9, 0, 0, i, 0, __a)
                        }?;
                    }
                }
            }
            14 => {
                let cap = sift_f2_step_budget();
                let indexes = io.p0.cast::<*mut c_void>();
                let stats = io.p1.cast::<*mut c_void>();
                let mut batch = CSiftVacOrphanBatch {
                    limit: 0,
                    rs: ptr::null_mut(),
                    deferred: false,
                };
                sift_tbl_vacuum_orphan_batch_init(&mut batch, io.a);
                let mut i = 0;
                let res = (|| -> Result<(), SiftError> {
                    while i < io.i0 && !sift_maint_step_spent(cap) {
                        let (idx_rel, stat_slot) =
                            (*indexes.add(i as usize), stats.add(i as usize));
                        sift_pg_base::guard::call_host(|__err| {
                            let __a = SiftF2PgVmOpTryArgs::new(
                                idx_rel,
                                (&raw mut batch).cast(),
                                io.cp0,
                                io.cp1,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                __err,
                            );
                            sift_f2_pg_vm_op_try(
                                rel,
                                12,
                                io.p2 as usize as u64,
                                stat_slot as usize as u64,
                                0,
                                0,
                                __a,
                            )
                        })?;
                        i += 1;
                    }
                    Ok(())
                })();
                sift_tbl_vacuum_orphan_batch_free(&mut batch);
                res?;
                sift_r3_l0_pace_pay_try()?;
                io.b0 = i == io.i0 && !batch.deferred;
            }
            15 => match io.i0 {
                1 => {
                    let _ = {
                        let __a = crate::leaf::VmCallU64BArgs::new(
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null(),
                            ptr::null(),
                        );
                        crate::leaf::vm_call_u64_b(rel, 13, 0, 0, 0, 0, __a)
                    }?;
                }
                2 => {
                    let (packed, _) = {
                        let __a = crate::leaf::VmCallU64BArgs::new(
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null(),
                            ptr::null(),
                        );
                        crate::leaf::vm_call_u64_b(rel, 11, 0, 0, 0, 0, __a)
                    }?;
                    io.u0 = packed as u32;
                    io.u1 = (packed >> 32) as u32;
                }
                3 => vm_store_try(VmStoreTryArgs {
                    rel,
                    en: io.b0,
                    cnt: true,
                    av: io.u0,
                    af: io.u1,
                    tot: io.a,
                    sf: io.u2,
                    cf: io.u3,
                    chk: sift_rs_vm_counts_stored,
                })?,
                _ => {}
            },
            16 => {
                let ranges = sift_pg_base::guard::opt_slice(
                    io.cp0.cast::<CSiftVmClearRange>(),
                    io.i0.max(0) as usize,
                );
                sift_tbl_vm_recycle_sweep(rel, io.a, io.b, ranges);
            }
            _ => {}
        }
        Ok(())
    }
}
/* ---- SIFT_TESTING SQL helper: sift_rs_test_vm_lease_fill ---- */
#[cfg(feature = "testing")]
mod test_vm_lease {
    use crate::host::{
        sift_shm_tid_lease_acquire, sift_shm_tid_lease_release, sift_tid_dyn_test_disable,
    };
    use crate::leaf::vm::*;
    use sift_pg_base::abi::consts::SIFT_SHM_TID_LEASES;
    struct LeaseFillState {
        reg: bool,
        filled: Vec<(c_int, u64)>,
    }
    sift_pg_base::pg_backend_local! {
        static LEASE_FILL: RefCell<LeaseFillState> = const {
            RefCell::new(LeaseFillState { reg: false, filled: Vec::new() })
        };
    }
    extern "C" fn unfill_cb(_c: c_int, _a: usize) {
        LEASE_FILL.with(|cell| {
            let mut st = cell.borrow_mut();
            while let Some((slot, seq)) = st.filled.pop() {
                sift_shm_tid_lease_release(slot, seq);
            }
        });
        sift_tid_dyn_test_disable(false);
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_rs_test_vm_lease_fill(
        n: c_int,
        out_nfilled: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        {
            let _f = || {
                let lim = n.clamp(0, SIFT_SHM_TID_LEASES as i32) as usize;
                LEASE_FILL.with(|cell| {
                    let mut st = cell.borrow_mut();
                    if !st.reg {
                        unsafe { sift_shm_register_before_exit(unfill_cb, 0) };
                        st.reg = true;
                    }
                    if n >= SIFT_SHM_TID_LEASES as i32 {
                        sift_tid_dyn_test_disable(true);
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
                    unsafe { *out_nfilled = st.filled.len() as i32 };
                });
                Ok(())
            };
            unsafe { sift_pg_base::guard::run_ffi(err, _f) }
        }
    }
}
