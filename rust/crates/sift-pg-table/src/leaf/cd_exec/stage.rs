use crate::leaf::cd_exec::*;
use crate::leaf::dispatch::cd::*;
/* ---- 3. Ops & Disk Reader ---- */
unsafe extern "C" fn cdi_op_vis(c: *mut c_void, x: u32, cid: u32) -> bool {
    if c.is_null() {
        return false;
    }
    unsafe { delta_visible(&mut *c.cast(), x, cid) }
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
pub(crate) fn col_delta_ops_make(
    c: *mut c_void,
    v: unsafe extern "C" fn(*mut c_void, u32, u32) -> bool,
) -> CSiftColDeltaOps {
    CSiftColDeltaOps {
        ctx: c,
        visible: v,
        is_current: cdi_op_cur,
        in_progress: cdi_op_inprog,
        is_aborted: cdi_op_abort,
    }
}
pub(crate) fn col_delta_ops_init(v: *mut c_void) -> CSiftColDeltaOps {
    col_delta_ops_make(v, cdi_op_vis)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_ops_make(
    o: *mut CSiftColDeltaOps,
    c: *mut c_void,
    v: unsafe extern "C" fn(*mut c_void, u32, u32) -> bool,
) {
    unsafe { *o = col_delta_ops_make(c, v) };
}
pub unsafe fn sift_col_delta_ops_init(o: *mut CSiftColDeltaOps, v: *mut c_void) {
    unsafe { *o = col_delta_ops_init(v) };
}
fn cdi_retry_recycled(r: &sift_abi::HostRel, b: u32, s: u64, v: u64) -> Result<(), SiftError> {
    if unsafe { sift_standby_recycled(r, b, s, v) } {
        cd_report_err(crate::leaf::CdError::Retry(r), c"a column delta page was recycled during the scan, retry")?;
    }
    Ok(())
}
pub(super) fn cdi_read_typed_rs(
    d: &mut CSiftColDeltaDiskReader,
    tp: u16,
    blk: u32,
    dst: &mut [u8; 8192],
    count_read: bool,
) -> Result<(), SiftError> {
    unsafe {
        if count_read {
            CD_READS.fetch_add(1, Ordering::Relaxed);
        }
        let (mut buf, mut page) = (0i32, ptr::null_mut());
        (sift_f2_pg_blk_read_try(d.rel, blk, BUFFER_LOCK_SHARE, &mut buf, &mut page))?;
        sift_pg_base::guard::copy_opt(page, dst.as_mut_ptr(), 8192);
        sift_f2_pg_buf_unlock_release(buf);
        cd_page_expect_snap(&*d.rel, dst.as_mut_ptr(), blk, tp, d.part_id, d.snap_manifest_ver)?;
        if !cd_page_inspect(dst.as_ptr()).sum_ok {
            let lsn = cd_page_opaque_lsn(dst.as_ptr()).lsn;
            cdi_retry_recycled(&*d.rel, blk, lsn, d.snap_manifest_ver)?;
        }
        Ok(())
    }
}
unsafe extern "C" fn cdi_read_pg_cb(c: *mut c_void, b: u32, dst: *mut c_char) -> *const c_char {
    unsafe {
        let d = &mut *c.cast::<CSiftColDeltaDiskReader>();
        let rel = d.rel;
        crate::common::tbl_pg_void(rel, || cdi_read_typed_rs(d, SIFT_PT_COL_DELTA, b, &mut *dst.cast(), true));
        ptr::null()
    }
}
unsafe extern "C" fn cdi_read_dir_cb(c: *mut c_void, b: u32, dst: *mut c_char) -> *const c_char {
    unsafe {
        let d = &mut *c.cast::<CSiftColDeltaDiskReader>();
        let rel = d.rel;
        crate::common::tbl_pg_void(rel, || cdi_read_typed_rs(d, SIFT_PT_COL_DELTA_DIR, b, &mut *dst.cast(), false));
        if !d.head_mask.is_null() {
            let h_fl = dst.byte_add(SIFT_PAGE_HDR_SIZE + 6).cast::<u16>().read_unaligned();
            let h_cm = dst.byte_add(SIFT_PAGE_HDR_SIZE + 28).cast::<u32>().read_unaligned();
            *d.head_mask = if (h_fl & SIFT_CDDIR_CHAIN_MASK) != 0 { h_cm } else { u32::MAX };
            d.head_mask = ptr::null_mut();
        }
        ptr::null()
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_disk_reader(d: *mut CSiftColDeltaDiskReader) -> CSiftColDeltaPageReader {
    CSiftColDeltaPageReader { read: cdi_read_pg_cb, read_dir: cdi_read_dir_cb, ctx: d.cast() }
}
/* ---- 4. IO / Plan / Stage (`cd_io.rs`) ---- */
pub unsafe fn cdi_head_mask_read_try(
    d_p: *mut CSiftColDeltaDiskReader,
    tv_p: *const CSiftPartTailView,
    o_p: *mut CHeadMaskInfo,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (d, tv, o) = (&mut *d_p.cast::<CSiftColDeltaDiskReader>(), &*tv_p.cast::<CSiftPartTailView>(), &mut *o_p);
        *o = FromZeros::new_zeroed();
        if tv.cd_mask != 0 {
            o.has_tv_mask = true;
            o.tv_mask = tv.cd_mask;
        } else if !tv.cd_entries.is_null() {
            o.has_tv_entries = true;
        } else {
            let a: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&tv.col_delta).cast());
            let dir = (a.flags & SIFT_CDLA_INDEXED_DIR) != 0;
            o.is_dir = dir;
            o.anchor_npages = u32::from(a.npages);
            let mut blk = [0u8; 8192];
            cdi_read_typed_rs(
                d,
                if dir { SIFT_PT_COL_DELTA_DIR } else { SIFT_PT_COL_DELTA },
                a.delta_head_blkno,
                &mut blk,
                false,
            )?;
            o.sum_ok = cd_page_inspect(blk.as_ptr().cast()).sum_ok;
            if let Some(f) = sift_rs_decode_head_mask_page(blk.as_ptr().cast(), dir) {
                o.used = f.used;
                o.magic = f.magic;
                o.version = f.version;
                o.flags = f.flags;
                o.count = f.count;
                o.chain_mask = f.chain_mask;
            }
        }
        Ok(())
    }
}
fn cdi_read_cap_rs(
    rel: &sift_abi::HostRel,
    e: &CSiftPartitionEntry,
    tv: &CSiftPartTailView,
    smv: u64,
    pr: Option<&CSiftColDeltaPrune>,
    c: &mut CSiftColDeltaChain,
) -> Result<bool, SiftError> {
    unsafe {
        let mut d = CSiftColDeltaDiskReader {
            rel: rel.as_ptr(),
            part_id: e.part_id as u32,
            snap_manifest_ver: smv,
            head_mask: ptr::null_mut(),
        };
        let r = sift_col_delta_disk_reader(&mut d);
        *c = FromZeros::new_zeroed();
        if tv.has_col_delta
            && let Some(pr_ref) = pr
            && pr_ref.attnum_bloom != 0
            && (sift_col_delta_head_mask(&mut d, ptr::from_ref(tv).cast()) & cd_chain_mask(pr_ref.attnum_bloom)) == 0
        {
            return Ok(false);
        }
        let (mut why, mut rec) = (ptr::null(), false);
        if !(sift_col_delta_load_chain_view(crate::leaf::cd_disk::SiftColDeltaLoadChainViewArgs {
            rel: rel.as_ptr(),
            e,
            tv_p: tv,
            r: &r,
            pr: pr.map_or(ptr::null(), ptr::from_ref),
            smv,
            c,
            wo: &mut why,
            ro: &mut rec,
        })) {
            return Ok(false);
        }
        if !why.is_null() {
            let a: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&tv.col_delta).cast());
            if rec {
                let st = cd_anchor_stamp(&a);
                cdi_retry_recycled(rel, a.delta_head_blkno, st, smv)?;
            }
            let ws = sift_pg_base::cstr::cstr_lossy(why);
            return Err(cd_corrupt_err(rel, &format!("{ws} (partition {}).", e.part_id)));
        }
        Ok(true)
    }
}
fn cdi_load_pruned_rs(
    rel: &sift_abi::HostRel,
    e: &CSiftPartitionEntry,
    smv: u64,
    pr: Option<&CSiftColDeltaPrune>,
    c: &mut CSiftColDeltaChain,
) -> Result<bool, SiftError> {
    unsafe {
        *c = FromZeros::new_zeroed();
        if (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 {
            return Ok(false);
        }
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) == 0 {
            part_tail_read_inner(
                rel,
                &*ptr::from_ref(e).cast::<sift_f2_manifest::wire::SiftPartitionEntry>(),
                &mut *ptr::from_mut(&mut tv),
            )?;
            return cdi_read_cap_rs(rel, e, &tv, smv, pr, c);
        }
        let guard = StructReadGuard::begin(rel)?;
        let mut now = *e;
        let pg = pr.map_or(0, |p| p.part_gen);
        if !sift_part_tail_read_chain_at(
            guard.as_ref(),
            ptr::from_mut(&mut now).cast(),
            smv,
            pg,
            ptr::from_mut(&mut tv),
        ) {
            cd_report_err(crate::leaf::CdError::Retry(rel), c"column delta anchor moved during read, retry")?;
        }
        cdi_read_cap_rs(rel, &now, &tv, smv, pr, c)
    }
}
struct CdiSettledOps {
    vis: *mut CSiftTblVis,
    last: u32,
    unsettled: bool,
}
unsafe extern "C" fn cdi_settled_vis_cb(ctx: *mut c_void, x: u32, cid: u32) -> bool {
    unsafe {
        let s = &mut *ctx.cast::<CdiSettledOps>();
        let mut snap_ty = 0i32;
        sift_f2_pg_snap_info(
            (*s.vis).snap.cast(),
            &mut snap_ty,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        if snap_ty == SNAPSHOT_ANY && x != s.last && x >= 3 {
            let fl = sift_f2_pg_xid_flags(x);
            if (fl & 1) == 0 {
                s.last = x;
                s.unsettled |= (fl & 2) != 0;
            }
        }
        cdi_op_vis(s.vis.cast(), x, cid)
    }
}
pub unsafe fn cdi_read_captured_try(
    r: *mut c_void,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    smv: u64,
    p: *const CSiftColDeltaPrune,
    c: *mut CSiftColDeltaChain,
    o: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let res = cdi_read_cap_rs(
            &*r.cast(),
            &*e.cast::<CSiftPartitionEntry>(),
            &*tv.cast::<CSiftPartTailView>(),
            smv,
            p.as_ref(),
            &mut *c,
        )?;
        *o = res;
        Ok(())
    }
}
pub unsafe fn cdi_load_pruned_try(
    r: *mut c_void,
    e: *const CSiftPartitionEntry,
    smv: u64,
    p: *const CSiftColDeltaPrune,
    c: *mut CSiftColDeltaChain,
    o: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let res = cdi_load_pruned_rs(&*r.cast(), &*e.cast::<CSiftPartitionEntry>(), smv, p.as_ref(), &mut *c)?;
        *o = res;
        Ok(())
    }
}
pub unsafe fn cdi_load_map_pruned_try(
    r: *mut c_void,
    part_view: (*const CSiftPartitionEntry, *const CSiftPartTailView),
    p: *const CSiftColDeltaPrune,
    ng: u32,
    v: *mut c_void,
    smv: u64,
    set: *mut bool,
) -> Result<*mut c_void, sift_host::SiftError> {
    let (e, tv) = part_view;
    unsafe {
        let (rel, e_ref, pr) = (&*r.cast(), &*e.cast::<CSiftPartitionEntry>(), p.as_ref());
        let mut ch: CSiftColDeltaChain = FromZeros::new_zeroed();
        let loaded = if !tv.is_null() {
            cdi_read_cap_rs(rel, e_ref, &*tv.cast::<CSiftPartTailView>(), smv, pr, &mut ch)?
        } else {
            cdi_load_pruned_rs(rel, e_ref, smv, pr, &mut ch)?
        };
        let mut m: *mut c_void = ptr::null_mut();
        if loaded {
            let mut so = CdiSettledOps { vis: v.cast(), last: 0, unsettled: false };
            let ops = col_delta_ops_make(ptr::from_mut(&mut so).cast(), cdi_settled_vis_cb);
            let mut why = ptr::null();
            m = sift_col_delta_build_part_map(
                ptr::from_mut(&mut ch),
                (*p).part_gen,
                ng,
                ptr::from_ref(&ops).cast(),
                &raw mut why,
            )
            .cast();
            if !why.is_null() {
                let ws = core::ffi::CStr::from_ptr(why).to_string_lossy();
                let pid = (*e.cast::<CSiftPartitionEntry>()).part_id;
                return Err(cd_corrupt_err(rel, &format!("{ws} (partition {pid}).")));
            }
            sift_pg_base::guard::write_opt(set, !so.unsettled);
        }
        Ok(m)
    }
}
pub unsafe fn cdi_part_att_bloom_try(
    r: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    part_p: *const CSiftPartDesc,
    v: *mut c_void,
    ver: u64,
    inp: u64,
) -> Result<u64, sift_host::SiftError> {
    unsafe {
        let p = &*part_p.cast::<CSiftPartDesc>();
        let pr = CSiftColDeltaPrune {
            part_gen: p.part_gen,
            by_granule: false,
            granule_lo: 0,
            granule_hi: 0,
            attnum_bloom: inp,
        };
        let m = sift_col_delta_load_map_pruned(
            r.cast(),
            e.cast(),
            tv.cast(),
            &pr,
            p.ngranules,
            v.cast(),
            ver,
            ptr::null_mut(),
        );
        if !m.is_null() {
            let pgen = cd_partmap_meta(m.cast()).part_gen;
            sift_col_delta_part_map_free(m);
            Ok(pgen)
        } else {
            Ok(0)
        }
    }
}
pub unsafe fn cdi_plan_try(
    rel: &sift_abi::HostRel,
    store_p: *mut crate::types::CSiftF2Store,
    loc_p: *const CSiftF2Loc,
    old_sl: *mut c_void,
    nw_sl: *mut c_void,
    plan_p: *mut CSiftColDeltaPlan,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (store, loc, plan) = (&*store_p, &*loc_p.cast::<CSiftF2Loc>(), &mut *plan_p.cast::<CSiftColDeltaPlan>());
        *plan = FromZeros::new_zeroed();
        let x = tbl_extra(&*store_p);
        let mut ts = ptr::null_mut();
        sift_r3_stage_get(rel.as_ptr(), ptr::from_ref(&store.spec).cast(), &mut ts)?;
        let stg = crate::leaf::cd_stage_get_cd(&*ts)?;
        let (ov_ptr, on_ptr) = slot_get_all_attrs(&*old_sl.cast())?;
        let (nv_ptr, nn_ptr) = slot_get_all_attrs(&*nw_sl.cast())?;
        let (mut nc, mut live) = (0i32, 0i32);
        let (mut hi, mut hs, mut hp, mut ov) = (false, false, false, false);
        let t0 = if store.spec.time_cols[0] > 0 {
            c_int::from(*store.leaf_attno.add((store.spec.time_cols[0] - 1) as usize))
        } else {
            0
        };
        let t1 = if store.spec.time_cols[1] > 0 {
            c_int::from(*store.leaf_attno.add((store.spec.time_cols[1] - 1) as usize))
        } else {
            0
        };
        for a in 1..=store.natts {
            let lf = *store.att_first.add(a as usize);
            if lf >= 0 {
                live += 1;
            }
            if lf < 0 {
                continue;
            }
            let au = (a - 1) as usize;
            if att_datum_equal(rel, a as u32, *ov_ptr.add(au), *on_ptr.add(au), *nv_ptr.add(au), *nn_ptr.add(au))? {
                continue;
            }
            let fl = cd_attr_flags(x, a as u32);
            hi |= fl.hot_blocking;
            hs |= fl.summarized;
            hp |= fl.protected;
            let n_null = *nn_ptr.add(au);
            let mut cell = CSiftCell::default();
            cell.isnull = n_null;
            if !n_null {
                ov |= cd_stage_pack_cell(
                    rel,
                    nw_sl.cast(),
                    ptr::from_mut(&mut cell).cast(),
                    store_p.cast(),
                    a as u32,
                    (nc as usize) < SIFT_COL_DELTA_MAX_COLS_PER_REC && !ov,
                )?;
            }
            plan.flags |= sift_rs_time_col_flags_for_att(a, t0, t1);
            if (nc as usize) < SIFT_COL_DELTA_MAX_COLS_PER_REC && !ov {
                let c = &mut plan.cols[nc as usize];
                c.attnum = a as i16;
                c.kind = (*store.kinds.add(lf as usize)) as u32;
                c.cell = cell;
                c.key_absent = false;
                c.group_replace = false;
                ov |= c.cell.isnull != n_null;
            }
            nc += 1;
        }
        let gb_p = loc.gb.cast::<CSiftF2GranuleBuf>();
        let row_in_part = !gb_p.is_null() && !(*gb_p).pin.is_null() && (*(*gb_p).pin).part_gen != 0;
        let after_upd = cd_has_after_update_triggers(rel, x)?;
        let mut chain_pages = 0u32;
        if row_in_part {
            let mut cur: CSiftPartitionEntry = FromZeros::new_zeroed();
            let mut found = false;
            sift_r3_del_manifest_find_entry_try(
                rel.as_ptr(),
                loc.entry.part_id,
                loc.entry.key_lo.as_ptr(),
                ptr::from_mut(&mut cur).cast(),
                &mut found,
            )?;
            if found && (cur.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                chain_pages = u32::from(sift_manifest_read_col_delta(rel, ptr::from_ref(&cur).cast()).npages);
            } else if (loc.entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                chain_pages = u32::from(sift_manifest_read_col_delta(rel, ptr::from_ref(&loc.entry).cast()).npages);
            }
        }
        plan.reason = sift_rs_cdi_admit_plan(CdiAdmitPlanInput {
            live_attrs: live,
            row_in_part,
            after_update_triggers: after_upd,
            nchanged: nc,
            hits_index: hi,
            hits_protected: hp,
            overflow: ov,
            cols: plan.cols.as_ptr(),
            chain_pages,
            stg: stg.cast(),
            part_id: loc.entry.part_id,
            page_room: u64::from(SIFT_COL_DELTA_PAGE_ROOM),
        });
        if plan.reason == SIFT_CD_OK {
            plan.nchanged = nc;
            plan.summarizing = hs;
            plan.part_id = loc.entry.part_id;
            plan.manifest_gen = loc.entry.manifest_gen;
            plan.key_lo = loc.entry.key_lo;
            plan.target = CSiftColDeltaTarget {
                part_gen: (*(*gb_p).pin).part_gen,
                granule_id: (*gb_p).granule_id,
                row_ordinal: loc.row,
                tid: crate::leaf::sift_f2_pg_slot_tid(&*old_sl.cast()),
            };
        }
        Ok(())
    }
}
pub unsafe fn cdi_stage_plan_try(
    rel: &sift_abi::HostRel,
    plan_p: *const CSiftColDeltaPlan,
    cid: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let plan = &*plan_p.cast::<CSiftColDeltaPlan>();
        let store = store_open_impl(rel.as_ptr())?;
        let mut ts = ptr::null_mut();
        sift_r3_stage_get(rel.as_ptr(), ptr::from_ref(&(*store).spec).cast(), &mut ts)?;
        let env = cd_env_io()?;
        let xid = crate::leaf::lock_cur_xid()?;
        let fl = sift_rs_stage_plan_record_flags(plan.flags, env.a as c_int, plan.nchanged);
        let mut rec = [0u8; SIFT_COL_DELTA_MAX_REC_BYTES];
        let n = sift_col_delta_encode(
            rec.as_mut_ptr(),
            rec.len() as u32,
            ptr::from_ref(&plan.target),
            xid,
            cid,
            fl,
            plan.cols.as_ptr(),
            plan.nchanged,
        );
        if n == 0 {
            return Err(SiftError::invariant("an admitted column delta does not fit a record"));
        }
        let stg = cd_txn_stage_get_host(&*ts.cast::<crate::types::CTxnStage>());
        if !stg.is_null() {
            let bytes = (*stg.cast::<CStagePrefix>()).bytes;
            if bytes + u64::from(n) >= SIFT_COL_DELTA_TBL_STAGE_BYTES {
                cdf_flush_rs(rel, ts, false, false)?;
            }
        }
        cdf_stage_rs(ts, plan.part_id, plan.key_lo.as_ptr(), plan.manifest_gen, rec.as_ptr(), plan.target.tid)?;
        Ok(())
    }
}
pub unsafe fn cdi_fresh_entry_try(
    rel: &sift_abi::HostRel,
    pid: u64,
    klo: *const u8,
    o: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut found = false;
    unsafe { sift_r3_del_manifest_find_entry_try(rel.as_ptr(), pid, klo, o, &mut found) }?;
    if !found {
        cd_report_err(crate::leaf::CdError::Missing, c"sift: partition is not in the manifest")?;
    }
    Ok(())
}
/* ---- 5. Writers / Protected Attrs / ChainOut / Entry / Verdict ---- */
