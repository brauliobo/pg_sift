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
/// Whether the row change of `xid` and `cid` is visible, as asked with the context of the operations.
pub type CdVisibleFn = unsafe extern "C" fn(*mut c_void, u32, u32) -> bool;
pub(crate) fn col_delta_ops_make<T>(ctx: Option<&mut T>, visible: CdVisibleFn) -> CSiftColDeltaOps {
    CSiftColDeltaOps {
        ctx: ctx.map_or(ptr::null_mut(), |c| ptr::from_mut(c).cast()),
        visible,
        is_current: cdi_op_cur,
        in_progress: cdi_op_inprog,
        is_aborted: cdi_op_abort,
    }
}
/// A context that says whether the row change of `xid` and `cid` is visible.
pub(crate) trait CdVisible {
    fn visible(&mut self, xid: u32, cid: u32) -> bool;
}
unsafe extern "C" fn visible_of<T: CdVisible>(ctx: *mut c_void, xid: u32, cid: u32) -> bool {
    unsafe { (*ctx.cast::<T>()).visible(xid, cid) }
}
/// The operations that ask `ctx`: the pointer and the callback that reads it have the one type.
pub(crate) fn col_delta_ops_of<T: CdVisible>(ctx: &mut T) -> CSiftColDeltaOps {
    col_delta_ops_make(Some(ctx), visible_of::<T>)
}
pub(crate) fn col_delta_ops_init(v: Option<&mut CSiftTblVis>) -> CSiftColDeltaOps {
    col_delta_ops_make(v, cdi_op_vis)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_ops_make(
    o: *mut CSiftColDeltaOps,
    c: *mut c_void,
    v: unsafe extern "C" fn(*mut c_void, u32, u32) -> bool,
) {
    unsafe { *o = col_delta_ops_make(c.as_mut(), v) };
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
        cd_page_expect_snap(&*d.rel, dst, blk, tp, d.part_id, d.snap_manifest_ver)?;
        if !cd_page_inspect(dst).sum_ok {
            let lsn = cd_page_opaque_lsn(dst).lsn;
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
    d: &mut CSiftColDeltaDiskReader,
    tv: &CSiftPartTailView,
    o: &mut CHeadMaskInfo,
) -> Result<(), sift_host::SiftError> {
    unsafe {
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
            o.sum_ok = cd_page_inspect(&blk).sum_ok;
            if let Some(f) = sift_rs_decode_head_mask_page(&blk, dir) {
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
pub unsafe fn cdi_read_captured_try(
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
        *c = FromZeros::new_zeroed();
        if !tv.has_col_delta {
            return Ok(false);
        }
        if let Some(pr_ref) = pr
            && pr_ref.attnum_bloom != 0
            && (sift_col_delta_head_mask(&mut d, ptr::from_ref(tv).cast()) & cd_chain_mask(pr_ref.attnum_bloom)) == 0
        {
            return Ok(false);
        }
        let reader = sift_col_delta_disk_reader(&mut d);
        match read_chain_view(rel, e, tv, &reader, pr, smv, c)? {
            ChainRead::Empty => Ok(false),
            ChainRead::Loaded => Ok(true),
            ChainRead::Invalid { reason, recycled } => {
                if recycled {
                    cd_report_err(
                        crate::leaf::CdError::Retry(rel),
                        c"a column delta page was recycled during the scan, retry",
                    )?;
                }
                let ws = reason.to_string_lossy();
                Err(cd_corrupt_err(rel, &format!("{ws} (partition {}).", e.part_id)))
            }
        }
    }
}
#[derive(Debug)]
pub enum ChainRead<'a> {
    Empty,
    Loaded,
    Invalid { reason: &'a core::ffi::CStr, recycled: bool },
}
pub unsafe fn read_chain_view<'a>(
    rel: &sift_abi::HostRel,
    e: &CSiftPartitionEntry,
    tv: &CSiftPartTailView,
    r: &'a CSiftColDeltaPageReader,
    pr: Option<&CSiftColDeltaPrune>,
    smv: u64,
    c: &mut CSiftColDeltaChain,
) -> Result<ChainRead<'a>, SiftError> {
    if !tv.has_col_delta {
        return Ok(ChainRead::Empty);
    }
    unsafe {
        let pr = pr.map_or(ptr::null(), ptr::from_ref);
        let anc: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&tv.col_delta).cast());
        let why: *const c_char = if (anc.flags & SIFT_CDLA_INDEXED_DIR) != 0 && !tv.cd_entries.is_null() {
            let entries = sift_pg_base::guard::opt_slice(tv.cd_entries.cast(), tv.ncd_entries as usize);
            let cov = tv.cd_cov_complete.then(|| sift_pg_base::guard::opt_slice(tv.cd_cov.cast(), tv.ncd_cov as usize));
            crate::cd::dir_cov_pg::sift_rs_cddir_read_entries(entries, cov, r, pr.as_ref(), c)?
        } else {
            let _guard = (anc.flags & SIFT_CDLA_INDEXED_DIR != 0
                && !crate::leaf::cd_disk::part_change_held(rel, e.part_id))
            .then(|| crate::types::StructReadGuard::begin(rel))
            .transpose()?;
            crate::host::sift_col_delta_chain_read_pruned(
                ptr::from_ref(&anc).cast(),
                ptr::from_ref(r).cast(),
                pr.cast(),
                c,
            )
        };
        if why.is_null() {
            return Ok(ChainRead::Loaded);
        }
        let recycled = sift_standby_recycled(rel, anc.delta_head_blkno, cd_anchor_stamp(&anc), smv);
        Ok(ChainRead::Invalid { reason: core::ffi::CStr::from_ptr(why), recycled })
    }
}
pub fn cdi_load_pruned_try(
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
            return cdi_read_captured_try(rel, e, &tv, smv, pr, c);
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
        cdi_read_captured_try(rel, &now, &tv, smv, pr, c)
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
        let snap_ty = crate::leaf::snap_type_of(&*(*s.vis).snap);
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
#[derive(Debug)]
pub struct LoadedMap {
    pub map: *mut crate::types::CSiftColDeltaPartMap,
    pub settled: bool,
}
pub unsafe fn cdi_load_map_pruned_try(
    rel: &sift_abi::HostRel,
    entry: &CSiftPartitionEntry,
    tail: Option<&CSiftPartTailView>,
    prune: &CSiftColDeltaPrune,
    ng: u32,
    vis: &mut CSiftTblVis,
    smv: u64,
) -> Result<Option<LoadedMap>, SiftError> {
    let mut chain: CSiftColDeltaChain = FromZeros::new_zeroed();
    let loaded = if let Some(tv) = tail {
        unsafe { cdi_read_captured_try(rel, entry, tv, smv, Some(prune), &mut chain)? }
    } else {
        cdi_load_pruned_try(rel, entry, smv, Some(prune), &mut chain)?
    };
    if !loaded {
        return Ok(None);
    }
    let mut so = CdiSettledOps { vis, last: 0, unsettled: false };
    let ops = col_delta_ops_make(Some(&mut so), cdi_settled_vis_cb);
    let mut why = ptr::null();
    let map =
        unsafe { sift_col_delta_build_part_map(&mut chain, prune.part_gen, ng, ptr::from_ref(&ops).cast(), &mut why) };
    if !why.is_null() {
        let ws = unsafe { core::ffi::CStr::from_ptr(why) }.to_string_lossy();
        return Err(cd_corrupt_err(rel, &format!("{ws} (partition {}).", entry.part_id)));
    }
    Ok(Some(LoadedMap { map, settled: !so.unsettled }))
}
pub unsafe fn cdi_part_att_bloom_try(
    rel: &sift_abi::HostRel,
    entry: &CSiftPartitionEntry,
    tail: Option<&CSiftPartTailView>,
    part: &CSiftPartDesc,
    vis: &mut CSiftTblVis,
    ver: u64,
    inp: u64,
) -> Result<u64, SiftError> {
    let prune = CSiftColDeltaPrune {
        part_gen: part.part_gen,
        by_granule: false,
        granule_lo: 0,
        granule_hi: 0,
        attnum_bloom: inp,
    };
    let loaded = unsafe { cdi_load_map_pruned_try(rel, entry, tail, &prune, part.ngranules, vis, ver)? };
    let Some(loaded) = loaded else { return Ok(0) };
    let Some(map) = (unsafe { loaded.map.as_ref() }) else { return Ok(0) };
    let bloom = map.dirty_attnum_bloom;
    unsafe { sift_col_delta_part_map_free(loaded.map.cast()) };
    Ok(bloom)
}
pub unsafe fn cdi_plan_try(
    rel: &sift_abi::HostRel,
    store: &crate::types::CSiftF2Store,
    loc: &CSiftF2Loc,
    old_sl: &sift_abi::HostSlot,
    nw_sl: &sift_abi::HostSlot,
) -> Result<CSiftColDeltaPlan, sift_host::SiftError> {
    unsafe {
        let mut plan: CSiftColDeltaPlan = FromZeros::new_zeroed();
        let x = tbl_extra(store).get();
        let mut ts = ptr::null_mut();
        sift_r3_stage_get(rel.as_ptr(), ptr::from_ref(&store.spec).cast(), &mut ts)?;
        let ts = sift_pg_base::pg::borrow::PgRef::from_raw(ts)
            .ok_or_else(|| SiftError::invariant("missing column delta stage"))?;
        let stg = (*ts.as_ptr()).host_stage;
        let old = slot_get_all_attrs(old_sl, store.natts)?;
        let new = slot_get_all_attrs(nw_sl, store.natts)?;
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
            let before = old.datum(au);
            let after = new.datum(au);
            if att_datum_equal(
                rel,
                a as u32,
                before.unwrap_or_default(),
                before.is_none(),
                after.unwrap_or_default(),
                after.is_none(),
            )? {
                continue;
            }
            let fl = cd_attr_flags(&*x, a as u32);
            hi |= fl.hot_blocking;
            hs |= fl.summarized;
            hp |= fl.protected;
            let n_null = after.is_none();
            let mut cell = CSiftCell::default();
            cell.isnull = n_null;
            if !n_null {
                ov |= cd_stage_pack_cell(
                    rel,
                    nw_sl,
                    &mut cell,
                    store,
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
        let after_upd = cd_has_after_update_triggers(rel)?;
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
                tid: crate::leaf::sift_f2_pg_slot_tid(old_sl),
            };
        }
        Ok(plan)
    }
}
pub unsafe fn cdi_stage_plan_try(
    rel: &sift_abi::HostRel,
    plan: &CSiftColDeltaPlan,
    cid: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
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
        let ts = sift_pg_base::pg::borrow::PgRef::from_raw(ts)
            .ok_or_else(|| SiftError::invariant("missing column delta stage"))?;
        let stg = (*ts.as_ptr()).host_stage;
        if !stg.is_null() {
            let bytes = (*stg.cast::<crate::types::CSiftColDeltaStage>()).bytes;
            if bytes + u64::from(n) >= SIFT_COL_DELTA_TBL_STAGE_BYTES {
                cdf_flush_rs(rel, ts, false, false)?;
            }
        }
        cdf_stage_rs(
            &mut *ts.as_ptr(),
            plan.part_id,
            &plan.key_lo,
            plan.manifest_gen,
            &rec[..n as usize],
            plan.target.tid,
        )?;
        Ok(())
    }
}
pub fn cdi_fresh_entry_try(
    rel: &sift_abi::HostRel,
    pid: u64,
    key: Option<&[u8; SIFT_BOUND_BYTES]>,
) -> Result<CSiftPartitionEntry, SiftError> {
    let mut found = false;
    let mut entry: CSiftPartitionEntry = FromZeros::new_zeroed();
    let key = key.map_or(ptr::null(), |key| key.as_ptr());
    unsafe {
        sift_r3_del_manifest_find_entry_try(rel.as_ptr(), pid, key, ptr::from_mut(&mut entry).cast(), &mut found)
    }?;
    if !found {
        cd_report_err(crate::leaf::CdError::Missing, c"sift: partition is not in the manifest")?;
    }
    Ok(entry)
}
