use crate::dml::am_slot::{slot_is_lazy_rs, slot_store_group_rs, slot_store_tuple_rs};
use crate::dml::c_prims::mcxt_reset;
use crate::dml::core::{fetch_row_rs, free_row_rs, nvblocks_rs, rec_row, rec_version, store_tuple_free_rs};
use crate::dml::gscan_exec::{GscanState, gscan_block_rs, gscan_plain_rs, gscan_range_rs};
use crate::dml::leaf::{SIFT_TBL_MAX_OFF, key_tid};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::dml::scan::exec::{ensure_scan_gscan_rs, scan_store_rs, seg_map_rs};
use crate::dml::scan::reader::{
    sift_rs_f1_analyze_group_block, sift_rs_f1_analyze_group_vblock, sift_rs_f1_scan_find_vblock_seg,
    sift_rs_f1_scan_resolve_ordinal,
};
use crate::dml::scan::{CSiftTblBlockRow, PgF1ScanHost, ip_to_key, rv_from_c, rv_to_c, sift_f1_scan_tup_key};
use crate::table::common::{TABLE_ERR_INTERNAL, pg_alloc_in, raise_pg_err};
use crate::table::f2::leaf::heap_freetuple;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::HostSnap;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_table_f1::read_plan::{analyze_plan, analyze_thin_mask};
use sift_table_f1::scan_engine::{F1AnalyzeRow, F1BlockRowEntry, F1RowVerMeta, F1ScanHost, SIFT_OFFMASK_WORDS};
use sift_table_f1::wbuf::page_rec;
unsafe extern "C" {
    static default_statistics_target: c_int;
    static SnapshotSelfData: c_void;
    static SnapshotAnyData: c_void;
}
#[inline]
fn snap_self() -> &'static HostSnap {
    // SAFETY: PostgreSQL's static `SnapshotSelfData` is valid for the lifetime of the backend.
    unsafe { &*(&raw const SnapshotSelfData).cast::<HostSnap>() }
}
#[inline]
fn snap_any() -> &'static HostSnap {
    // SAFETY: PostgreSQL's static `SnapshotAnyData` is valid for the lifetime of the backend.
    unsafe { &*(&raw const SnapshotAnyData).cast::<HostSnap>() }
}
fn gscan_block_rows<T>(
    g: *mut GscanState,
    vblock: u32,
    mask: *const u64,
    mut build: impl FnMut(u64, u32, u32, usize) -> T,
) -> Result<Vec<T>, SiftError> {
    let mut tups = [ptr::null_mut::<u8>(); SIFT_TBL_MAX_OFF as usize];
    let mut xmins = [0u32; SIFT_TBL_MAX_OFF as usize];
    let mut cmins = [0u32; SIFT_TBL_MAX_OFF as usize];
    let n = gscan_block_rs(
        g,
        vblock,
        mask,
        tups.as_mut_ptr().cast(),
        xmins.as_mut_ptr(),
        cmins.as_mut_ptr(),
        ptr::null_mut(),
    )?
    .max(0) as usize;
    Ok((0..n)
        .map(|i| {
            let key = sift_f1_scan_tup_key(tups[i].cast());
            build(key, xmins[i], cmins[i], tups[i] as usize)
        })
        .collect())
}
impl F1ScanHost for PgF1ScanHost<'_> {
    type Err = SiftError;
    fn visit_next_unit(&mut self) -> Result<(), Self::Err> {
        Ok(())
    }
    fn par_claim_unit(&mut self) -> Result<u64, Self::Err> {
        // SAFETY: parallel scans point `par` at the live `SiftTblParallel` in DSM.
        Ok(unsafe { &*self.scan.par }.next.fetch_add(1, Ordering::Relaxed))
    }
    fn load_ordinal(&mut self, ordinal: u32) -> Result<Option<(u32, u32)>, Self::Err> {
        let nseg = self.scan.nseg;
        let (mut si, mut pi) = (0i32, 0u32);
        let segs_ptr = self.scan.seg;
        // SAFETY: `self.scan.seg` holds `nseg.max(0)` initialized scan segments.
        let segs = unsafe { sift_pg_base::guard::opt_slice(segs_ptr, nseg.max(0) as usize) };
        if !sift_rs_f1_scan_resolve_ordinal(segs, nseg, &mut self.scan.cursor, ordinal, &mut si, &mut pi) {
            return Ok(None);
        }
        let seg = &segs[si as usize];
        let seg_ptr: *const _ = seg;
        let curv = (seg.vbase + u64::from(pi)) as u32;
        if !self.in_range(curv) {
            return Ok(None);
        }
        self.scan.cursor.requests += 1;
        let seg_val = *seg;
        let Some(nr) = self.scan.load_wbuf_page(&seg_val, pi)? else {
            return Ok(None);
        };
        self.scan.cur = seg_ptr;
        self.scan.curv = curv;
        self.scan.nrows = nr;
        Ok(Some((curv, nr)))
    }
    fn open_groups(&mut self, lo: u32, hi: u32) -> Result<bool, Self::Err> {
        let snap = self.scan.snapshot();
        let g = ensure_scan_gscan_rs(self.scan, snap)?;
        gscan_range_rs(g, lo, hi);
        Ok(true)
    }
    fn gscan_seek_end(&mut self) -> Result<(), Self::Err> {
        // SAFETY: the scan owns its group scan exclusively during the step.
        unsafe { &mut *self.scan.g }.seek_end()
    }
    fn gscan_step(&mut self, forward: bool) -> Result<Option<F1RowVerMeta>, Self::Err> {
        // SAFETY: the scan owns its group scan exclusively during the step.
        Ok(unsafe { &mut *self.scan.g }.step(forward)?.map(|r| rv_from_c(&r)))
    }
    fn gscan_plain(&mut self) -> Result<bool, Self::Err> {
        Ok(gscan_plain_rs(self.scan.g))
    }
    fn page_try_rec(&mut self, curv: u32, off: u16) -> Result<Option<F1RowVerMeta>, Self::Err> {
        let generation = self.scan.cur_generation();
        let tid = CItemPointerData::new(curv, off);
        Ok(page_rec(self.scan.copy(), generation, tid.ip_posid)?.map(|rec| rv_from_c(&rec_version(tid, &rec.head))))
    }
    fn row_visible(&mut self, rv: &F1RowVerMeta) -> Result<bool, Self::Err> {
        self.scan.table().sees(self.scan.snap_ref(), &rv_to_c(rv))
    }
    fn store_current(&mut self, in_groups: bool, rv: &F1RowVerMeta) -> Result<(), Self::Err> {
        let mut c_rv = rv_to_c(rv);
        scan_store_rs(self.scan, in_groups, &mut c_rv, self.slot)
    }
    fn clear_slot(&mut self) -> Result<(), Self::Err> {
        crate::table::f2::pg::clear_slot(self.slot)
    }
    fn reset_cursor_pos(&mut self, idx: usize, first: u32) {
        self.scan.cursor.index = idx as i32;
        self.scan.cursor.first = first;
    }
    fn load_vblock(&mut self, vblock: u32) -> Result<Option<u64>, Self::Err> {
        let idx = sift_rs_f1_scan_find_vblock_seg(self.scan.segs(), self.scan.nseg, vblock);
        if idx < 0 {
            return Ok(None);
        }
        let seg = self.scan.segs()[idx as usize];
        let rel = self.scan.rel();
        let copy = self.scan.copy;
        let m = seg_map_rs(&mut self.scan.map, &seg);
        let ld = crate::table::f2::pg::load_vblock(rel, ptr::from_mut(m).cast(), copy.cast(), vblock, 1)?;
        Ok(ld.ok.then_some(ld.generation))
    }
    fn page_rec_visible_tuple(
        &mut self,
        vblock: u32,
        gen_id: u64,
        off: u16,
        chain: bool,
    ) -> Result<Option<usize>, Self::Err> {
        let pages = self.scan.pages();
        let tid = CItemPointerData::new(vblock, off);
        let Some(rec) = page_rec(self.scan.copy(), gen_id, tid.ip_posid)? else {
            return Ok(None);
        };
        let rv = rec_version(tid, &rec.head);
        let mut table = self.scan.table();
        let hot_skip = chain && table.log().hot_pred(rv.key)?.is_some();
        if !hot_skip && table.sees(self.scan.snap_ref(), &rv)? {
            let tup = rec_row(&pages, tid, &rec, gen_id)?.tuple;
            return Ok((!tup.is_null()).then_some(tup as usize));
        }
        Ok(None)
    }
    fn next_vblock_limit(&mut self) -> Result<u64, Self::Err> {
        Ok(self.scan.dir_next_vb())
    }
    fn hot_offsets(&mut self, vblock: u32) -> Result<[u64; SIFT_OFFMASK_WORDS], Self::Err> {
        let mut mask = [0u64; SIFT_OFFMASK_WORDS];
        let mut table = self.scan.table();
        let rel = table.host();
        table.log().hot_offsets(rel, vblock, None, &mut mask)?;
        Ok(mask)
    }
    fn is_hot_member(&mut self, key: u64) -> Result<bool, Self::Err> {
        Ok(self.scan.table().log().hot_pred(key)?.is_some())
    }
    fn hot_next(&mut self, key: u64) -> Result<Option<u64>, Self::Err> {
        let del = self.scan.table().deletion(key)?;
        Ok(del.hot.then_some(del.succ))
    }
    fn chain_skip(&mut self, key: u64) -> Result<u64, Self::Err> {
        Ok(self.scan.table().chain_skip(self.scan.snap_ref(), key)?.0)
    }
    fn fetch_row_visible(&mut self, key: u64) -> Result<Option<usize>, Self::Err> {
        let mut table = self.scan.table();
        let mut rv = CSiftTblRowVer::default();
        if fetch_row_rs(table.rel(), table.state(), key_tid(key), &mut rv)? {
            if table.sees(self.scan.snap_ref(), &rv)? {
                return Ok((!rv.tuple.is_null()).then_some(rv.tuple as usize));
            }
            free_row_rs(&mut rv);
        }
        Ok(None)
    }
    fn gscan_block_lazy(
        &mut self,
        vblock: u32,
        mask: Option<&[u64; SIFT_OFFMASK_WORDS]>,
    ) -> Result<Vec<F1BlockRowEntry>, Self::Err> {
        let snap = self.scan.snapshot();
        let g = ensure_scan_gscan_rs(self.scan, snap)?;
        let mut buf = [CSiftTblBlockRow::default(); SIFT_TBL_MAX_OFF as usize];
        let mask_ptr = mask.map_or(ptr::null(), |m| m.as_ptr());
        let n = gscan_block_rs(
            g,
            vblock,
            mask_ptr,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            buf.as_mut_ptr().cast(),
        )?
        .max(0) as usize;
        Ok(buf[..n]
            .iter()
            .map(|e| F1BlockRowEntry { key: ip_to_key(e.tid), token: e.token, pos: e.pos, xmin: e.xmin, cmin: e.cmin })
            .collect())
    }
    fn gscan_block_eager(
        &mut self,
        vblock: u32,
        mask: Option<&[u64; SIFT_OFFMASK_WORDS]>,
    ) -> Result<Vec<(F1RowVerMeta, usize)>, Self::Err> {
        let snap = self.scan.snapshot();
        let g = ensure_scan_gscan_rs(self.scan, snap)?;
        let mask_ptr = mask.map_or(ptr::null(), |m| m.as_ptr());
        gscan_block_rows(g, vblock, mask_ptr, |key, xmin, cmin, tup_ptr| {
            (F1RowVerMeta { key, wbuf: false, xmin, cmin, flags: 0, token: 0, tup_ptr }, tup_ptr)
        })
    }
    fn free_tuple(&mut self, tup_ptr: usize) {
        // SAFETY: `tup_ptr` was returned by `gscan_block_eager`, `page_rec_visible_tuple`, or `fetch_row_visible`.
        unsafe { heap_freetuple((tup_ptr as *mut u8).cast()) };
    }
    fn store_tuple(&mut self, tup_ptr: usize) -> Result<(), Self::Err> {
        store_tuple_free_rs(self.slot, (tup_ptr as *mut u8).cast())
    }
    fn store_lazy_block_row(&mut self, row: &F1BlockRowEntry) -> Result<bool, Self::Err> {
        let tid = key_tid(row.key);
        if slot_is_lazy_rs(self.slot) {
            slot_store_group_rs(self.slot, self.scan.rel(), tid, self.scan.g, row.token, row.pos)?;
            return Ok(true);
        }
        let mut rv = CSiftTblRowVer::default();
        if fetch_row_rs(self.scan.rel(), self.scan.st, tid, &mut rv)? {
            store_tuple_free_rs(self.slot, rv.tuple.cast())?;
            return Ok(true);
        }
        Ok(false)
    }
    fn fetch_visible_tid(&mut self, key: u64, no_visible: bool) -> Result<bool, Self::Err> {
        let snap = if no_visible { snap_any() } else { self.scan.snap_ref() };
        // SAFETY: the caller holds a live `TupleTableSlot` for this scan step.
        let slot = unsafe { &*self.slot };
        Ok(self.scan.table().fetch_visible(key_tid(key), snap, slot, true, false)?.0)
    }
    fn sample_next_blk(&mut self, cur_blk: u32) -> Result<Option<u32>, Self::Err> {
        let rel = self.scan.rel();
        let chunk_cx = crate::table::f2::pg::chunk_context(ptr::from_mut(self.scan).cast())?;
        // SAFETY: `chunk_cx` is the scan's owning memory context.
        let _prev_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(chunk_cx.cast()) };
        let nb = nvblocks_rs(rel)? as u32;
        let nxt = crate::table::f2::pg::sample_block(self.extra.cast(), nb, cur_blk)?;
        drop(_prev_mcxt);
        Ok((nxt < nb).then_some(nxt))
    }
    fn sample_reset_rowcxt(&mut self) -> Result<(), Self::Err> {
        mcxt_reset(self.scan.rowcxt)
    }
    fn sample_next_off(&mut self, blk: u32, max_off: u16) -> Result<Option<u16>, Self::Err> {
        let off = crate::table::f2::pg::sample_tuple(self.extra.cast(), blk, max_off)?;
        Ok((off != 0).then_some(off))
    }
    fn store_sample_tuple(&mut self, tup_ptr: usize) -> Result<(), Self::Err> {
        slot_store_tuple_rs(self.slot, (tup_ptr as *mut u8).cast())
    }
    fn check_interrupts(&mut self) -> Result<(), Self::Err> {
        crate::pg::check_interrupts()
    }
    fn analyze_start(&mut self) -> Result<(u64, u64, u64, u32), Self::Err> {
        // SAFETY: PostgreSQL GUC `default_statistics_target` is a plain `c_int` global.
        let dst = unsafe { default_statistics_target };
        let an_p = crate::table::f2::pg::blocks(self.scan.rel())? as u64;
        let an_m = an_p.min(300 * (dst as u64));
        let plan = analyze_plan(self.scan.segs(), self.scan.dir_next_vb(), self.scan.dir_ndocs(), dst);
        let (an_v, an_keep) = (plan.total, plan.keep);
        let ranges = pg_alloc_in(ptr::null_mut(), size_of_val(&plan.ranges[..]).max(1), false)?.cast::<[u64; 2]>();
        // SAFETY: `ranges` was allocated for `plan.ranges.len()` pairs of `u64`.
        unsafe { sift_pg_base::guard::copy_opt(plan.ranges.as_ptr(), ranges, plan.ranges.len()) };
        self.scan.an_p = an_p;
        self.scan.an_m = an_m;
        self.scan.an_v = an_v;
        self.scan.an_keep = an_keep;
        self.scan.an_ranges = ranges.cast();
        self.scan.an_nranges = plan.ranges.len() as c_int;
        Ok((an_p, an_m, an_v, an_keep))
    }
    fn analyze_group_block(&mut self, c: u64) -> Result<(u64, u64, f64), Self::Err> {
        let (mut cur, mut end, mut w) = (c, 0u64, 0.0f64);
        sift_rs_f1_analyze_group_block(
            self.scan.an_p,
            self.scan.ndpages,
            self.scan.an_m,
            self.scan.an_v,
            cur,
            &mut cur,
            &mut end,
            &mut w,
        );
        Ok((cur, end, w))
    }
    fn analyze_load_vblock(&mut self, cur: u64) -> Result<Vec<F1AnalyzeRow>, Self::Err> {
        let mut vb = 0u32;
        if !sift_rs_f1_analyze_group_vblock(self.scan.an_ranges(), self.scan.an_nranges, cur, &mut vb) {
            return Err(raise_pg_err(
                TABLE_ERR_INTERNAL,
                &format!("sift_table: vblock {cur} of the column groups is out of range"),
                None,
                None,
            ));
        }
        let an_keep = self.scan.an_keep;
        let keep = if an_keep > 1 {
            analyze_thin_mask(vb, an_keep, SIFT_TBL_MAX_OFF, &mut self.scan.an_mask);
            self.scan.an_mask.as_ptr()
        } else {
            ptr::null()
        };
        let snap_self = (&raw const SnapshotSelfData).cast_mut().cast();
        let g = ensure_scan_gscan_rs(self.scan, snap_self)?;
        gscan_block_rows(g, vb, keep, |key, xmin, cmin, tup_ptr| F1AnalyzeRow { tup_ptr, key, xmin, cmin })
    }
    fn page_rec_analyze_tuple(&mut self, curv: u32, off: u16) -> Result<Option<Option<usize>>, Self::Err> {
        let generation = self.scan.cur_generation();
        let pages = self.scan.pages();
        let tid = CItemPointerData::new(curv, off);
        let Some(rec) = page_rec(self.scan.copy(), generation, tid.ip_posid)? else {
            return Ok(None);
        };
        if self.scan.table().sees(snap_self(), &rec_version(tid, &rec.head))? {
            let tup = rec_row(&pages, tid, &rec, generation)?.tuple;
            return Ok(Some((!tup.is_null()).then_some(tup as usize)));
        }
        Ok(Some(None))
    }
    fn analyze_row_visible(&mut self, row: &F1AnalyzeRow) -> Result<bool, Self::Err> {
        let rv = CSiftTblRowVer {
            key: row.key,
            wbuf: false,
            _pad0: [0; 3],
            xmin: row.xmin,
            cmin: row.cmin,
            flags: 0,
            _pad1: [0; 2],
            token: 0,
            _pad2: 0,
            tuple: (row.tup_ptr as *mut u8).cast(),
        };
        self.scan.table().sees(snap_self(), &rv)
    }
}
