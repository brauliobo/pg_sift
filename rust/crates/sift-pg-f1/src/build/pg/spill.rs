use crate::abi::bm::SiftMemTrackerC;
use crate::abi::pg_req::{ERRCODE_PROGRAM_LIMIT_EXCEEDED, RootDescriptor};
use crate::bm25::SiftSegEntry;
use crate::build::open_orch::{
    sift_rs_colb_key_leaf, sift_rs_colb_key_of, sift_rs_colb_open_allowed, sift_rs_colb_open_finish,
    sift_rs_colb_open_take_held, sift_rs_colb_spill_leaf_of,
};
use crate::build::orch::{sift_rs_colb_spill_batch, sift_rs_colb_spill_finish_drain, sift_rs_colb_spill_row_bytes};
use crate::build::pg::choices_par::{col_final_name_impl, sift_colb_peak_note};
use crate::build::pg::ops::{
    ColBuild, F1_ROWFILE_BLOCK_MAX, F1_ROWFILE_BLOCK_MIN, SCOPE_ROWS_FACTOR, SIFT_MEM_MIN_MAINT_BYTES, SIFT_SB_PAGES,
    SIFT_SB_SHIFT, SpillStorage, build_env_info, col_rel_info, pg_make_row, pg_mem_assert_within, pg_mem_init_sub,
    pg_rel_nblocks,
};
use crate::build::pg::ops::{ScanRange, index_build_scan};
use crate::build::pg::run::colb_write_run;
use crate::build::run::sift_rs_colb_budget;
use crate::build::spill_orch::{
    SpillStart, scope_report_msg, sift_rs_colb_scope_say_rollup, sift_rs_colb_spill_start_run,
};
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowC, SiftColRowRefC, sift_cbatch_create, sift_cbatch_reset, sift_cbatch_trim};
use crate::leaf::pg;
use crate::root::chunk_spool::{sift_rs_chunkplan_make, sift_rs_chunkplan_row_bytes};
use crate::root::pg_callbacks::{mcxt_create, opt_cstr, pg_error};
use crate::scope::fill::ScopeFillState;
use crate::scope::fill::sift_rs_scope_fill_member;
use crate::scope::fill_expand::for_each_scope_entry;
use crate::seg_write::begin::SegWriter;
use crate::seg_write::types::sift_colw_set_index_rows;
use crate::seg_write::{sift_rs_colw_set_fill, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg};
use crate::store::store::try_store_new_gen;
use core::ffi::c_int;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::pg::build_scan::BuildRows;
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::ItemPointerData;
pub(crate) struct SpillSpace {
    pub limit: f64,
    pub room: f64,
}
impl SpillSpace {
    pub fn available() -> Result<Self, SiftError> {
        let r = pg::prepare_temp_tablespaces()?;
        let room = r.0;
        let n = r.1.max(1);
        #[cfg(feature = "testing")]
        let room = {
            let ov = crate::build::SIFT_TEST_COL_TEMP_FREE_KB.load(Ordering::Relaxed);
            if ov >= 0 { f64::from(ov) * 1024.0 } else { room }
        };
        let scaled = if room < 0.0 { -1.0 } else { room * f64::from(n) / 2.0 };
        Ok(Self { limit: if r.2 >= 0 { f64::from(r.2) * 1024.0 } else { -1.0 }, room: scaled })
    }
    pub fn allowed(&self) -> f64 {
        if self.limit < 0.0 {
            self.room
        } else if self.room < 0.0 {
            self.limit
        } else {
            self.limit.min(self.room)
        }
    }
    pub fn fits(&self, need: f64) -> bool {
        let allowed = self.allowed();
        allowed < 0.0 || need <= allowed
    }
}
fn spill_run_cap(run_cap: usize) -> usize {
    #[cfg(feature = "testing")]
    {
        let ov = crate::build::SIFT_TEST_COL_SPILL_RUN_KB.load(Ordering::Relaxed);
        if ov > 0 {
            return ov as usize * 1024;
        }
    }
    let env = build_env_info();
    run_cap.max(SIFT_MEM_MIN_MAINT_BYTES).min(env.max_alloc_size / 4 * 3)
}
pub(crate) struct PriceState {
    cr: ptr::NonNull<sift_abi::handles::SiftColRel>,
    batch: Option<ptr::NonNull<SiftColBatchC>>,
    cx: ptr::NonNull<HostMemCtx>,
    tmpcx: PgMemCtx<'static>,
    last: CItemPointerData,
    stride: u32,
    seen: u32,
    n: u32,
}
impl BuildRows for PriceState {
    fn row(&mut self, tid: &ItemPointerData, values: &[usize], nulls: &[bool]) -> Result<(), SiftError> {
        // SAFETY: a `CItemPointerData` is an `ItemPointerData`.
        let tid = unsafe { &*ptr::from_ref(tid).cast::<CItemPointerData>() };
        unsafe {
            let p = self;
            p.seen += 1;
            if p.seen % p.stride != 0
                || p.n == 16384
                || (crate::pg::mcxt::mcxt_allocated(p.cx.as_ptr(), false) as i64) > (8i64 << 20)
            {
                return Ok(());
            }
            let t = tid;
            let t_key = crate::amscan::tid_to_key_d(t);
            let l_key = crate::amscan::tid_to_key_d(&p.last);
            if t_key <= l_key {
                return Ok(());
            }
            p.last = *t;
            let mut row = SiftColRowC::default();
            pg_make_row(p.cr.as_ref(), tid, values, nulls, &mut row, p.tmpcx.mcxt())?;
            crate::core::batch_copy::batch_add_row(
                p.batch.ok_or_else(|| SiftError::invariant("missing price batch"))?.as_mut(),
                &row,
                [0, 0],
            )?;
            p.n += 1;
            p.tmpcx.reset()?;
            Ok(())
        }
    }
}
pub(crate) unsafe fn colb_spill_price(
    heap: &HostRel,
    index: &HostRel,
    info: &sift_abi::PgIndexInfo,
    total_rows: u64,
) -> Result<f64, SiftError> {
    let nb = pg_rel_nblocks(heap)?;
    let nsb = nb.div_ceil(SIFT_SB_PAGES);
    let take = nsb.min(16);
    let cx = unsafe { mcxt_create(crate::pg::mcxt_current().as_ref(), c"sift_col build price", false)?.into_raw() };
    let res = (|| -> Result<f64, SiftError> {
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
        let cr = col_rel_info(
            index,
            Some(unsafe {
                use sift_pg_base::pg::McxtOps as _;
                sift_pg_base::pg::McxtRef::from_raw(cx)
            }),
        )?;
        let tmpcx = PgMemCtx::small(unsafe { sift_pg_base::pg::context(cx) }, c"sift_col build price row")?;
        let share = unsafe { sift_rs_colb_budget(1) };
        let mut p = PriceState {
            cr: cr.cr,
            batch: None,
            cx: ptr::NonNull::new(cx).ok_or_else(|| SiftError::invariant("missing price context"))?,
            tmpcx,
            last: CItemPointerData { bi_hi: 0, bi_lo: 0, ip_posid: 0 },
            stride: ((total_rows as f64 / f64::from(nsb.max(1)) * f64::from(take)) / 16384.0).max(1.0) as u32,
            seen: 0,
            n: 0,
        };
        let mut held: Vec<ptr::NonNull<SiftColBatchC>> = Vec::with_capacity(take as usize);
        for i in 0..take {
            let st = ((u64::from(i) * u64::from(nsb) / u64::from(take) + u64::from(nsb) / u64::from(take) / 2)
                * u64::from(SIFT_SB_PAGES)) as u32;
            if st >= nb {
                continue;
            }
            let batch = ptr::NonNull::new(unsafe { sift_cbatch_create(cx, cr.schema.as_ptr()) })
                .ok_or_else(|| SiftError::invariant("missing price batch"))?;
            p.batch = Some(batch);
            unsafe { sift_cbatch_reset(batch.as_ptr(), st >> SIFT_SB_SHIFT) };
            p.last = CItemPointerData { bi_hi: 0, bi_lo: 0, ip_posid: 0 };
            index_build_scan(heap, index, info, &mut p, ScanRange::Blocks(st, SIFT_SB_PAGES.min(nb - st)))?;
            held.push(batch);
        }
        let mut refs: Vec<SiftColRowRefC> = Vec::with_capacity(16384);
        for &hb in &held {
            let nr = unsafe { hb.as_ref().nrows };
            for r in 0..nr {
                refs.push(SiftColRowRefC { b: hb.as_ptr(), row: r });
            }
        }
        let n = refs.len() as u32;
        let alloc_bytes = unsafe { (crate::pg::mcxt::mcxt_allocated(cx, true) as i64).max(1) } as f64;
        let rc = spill_run_cap(share) as f64;
        let nr = (((4.0 * total_rows as f64) / ((rc * f64::from(n) / alloc_bytes).max(1.0))).ceil()).clamp(3.0, 512.0)
            as i32;
        let mut plan = None;
        if n > 0 {
            plan = unsafe { sift_rs_chunkplan_make(cr.schema(), &refs[..n as usize], nr, share) }?;
        }
        let mut pr = 0.0f64;
        if let Some(plan) = plan {
            pr = sift_rs_chunkplan_row_bytes(&plan);
        } else if n > 0 {
            let blk_sz = (share / (nr as usize * 2)).clamp(F1_ROWFILE_BLOCK_MIN, F1_ROWFILE_BLOCK_MAX);
            unsafe {
                sift_rs_colb_spill_row_bytes(
                    cr.schema(),
                    held.iter().map(|b| b.as_ref()),
                    u64::from(n),
                    blk_sz,
                    &mut pr,
                )
            }?;
        }
        Ok(pr)
    })();
    unsafe {
        let _ = crate::pg::mcxt::host_mcxt_delete(cx);
    }
    res
}
pub(crate) fn colb_open_finish(b: &mut ColBuild<'_>) -> Result<(), SiftError> {
    if let Some(open) = b.open.take() {
        sift_rs_colb_open_finish(b, open)?;
    }
    Ok(())
}
pub(crate) use crate::build::open_orch::sift_rs_colb_make_room as colb_make_room;
pub(crate) fn colb_spill_start(b: &mut ColBuild<'_>) -> Result<bool, SiftError> {
    let leaf = if b.shared { -1 } else { sift_rs_colb_key_leaf(b.r.schema(), b.r.cut()) };
    if leaf < 0 || b.ksample.is_empty() || b.entries == 0 || b.held_rows == 0 {
        return Ok(false);
    }
    #[cfg(feature = "testing")]
    if crate::build::SIFT_TEST_COL_BUILD_RUNS_OVERLAP.load(Ordering::Relaxed) {
        return Ok(false);
    }
    let fname = col_final_name_impl(b.index)?;
    let open_ok = sift_rs_colb_open_allowed(b.shared, b.scope_leaf, b.btree != 0);
    let rcap = spill_run_cap(b.run_cap);
    let started = unsafe {
        sift_rs_colb_spill_start_run(
            b.index,
            fname.to_str().unwrap_or(""),
            b.cxt.mcxt(),
            b.heldcxt.as_mut().ok_or_else(|| SiftError::invariant("missing held context"))?,
            &b.r,
            leaf,
            b.scope_leaf,
            b.budget,
            rcap,
            b.entries,
            &b.ksample,
            b.held.iter_mut().map(|b| b.as_mut()).collect(),
            b.held_rows,
            open_ok,
            &mut b.spill_aim,
            &mut b.spill_run_rows,
        )
    }?;
    match started {
        None => return Ok(false),
        Some(SpillStart::Open(mut open)) => {
            unsafe {
                sift_rs_colb_open_take_held(b, &mut open)?;
            }
            b.open = Some(open);
            return Ok(true);
        }
        Some(SpillStart::Spill(s)) => b.spill = Some(s),
    }
    b.held.clear();
    b.held_rows = 0;
    b.trimmed = 0;
    Ok(true)
}
pub(crate) fn spill_run(b: &mut ColBuild<'_>) -> Result<(), SiftError> {
    if unsafe { (*b.batch.as_ptr()).nrows } == 0 {
        return Ok(());
    }
    unsafe { sift_cbatch_trim(Some(b.batch.as_mut()))? };
    b.held.clear();
    b.held.push(b.batch);
    b.held_rows = u64::from(unsafe { (*b.batch.as_ptr()).nrows });
    colb_write_run(b, false)?;
    b.replace_batch()?;
    unsafe {
        (*b.batch.as_ptr()).keyed = true;
        (*b.batch.as_ptr()).unsorted = true;
    }
    Ok(())
}
pub(crate) unsafe fn colb_spill_batch(b: &mut ColBuild<'_>, batch: &SiftColBatchC) -> Result<(), SiftError> {
    let s = b.spill.as_mut().ok_or_else(|| SiftError::invariant("colb_spill_batch without spill"))?;
    let mut mt = SiftMemTrackerC::default();
    pg_mem_init_sub(&mut mt, c"col_build_spool", s.cx.mcxt(), unsafe { sift_rs_colb_budget(1) })?;
    unsafe {
        sift_rs_colb_spill_batch(s, batch)?;
    }
    if matches!(s.storage, SpillStorage::Chunks { .. }) {
        pg_mem_assert_within(&mut mt)?;
    }
    Ok(())
}
pub(crate) fn colb_spill_finish(b: &mut ColBuild<'_>) -> Result<(), SiftError> {
    let s = b.spill.take().ok_or_else(|| SiftError::invariant("colb_spill_finish without spill"))?;
    b.spill_final = true;
    if let Some(cx) = b.heldcxt.as_mut() {
        cx.reset()?;
    }
    b.held.clear();
    b.held_rows = 0;
    b.trimmed = 0;
    b.replace_batch()?;
    unsafe {
        (*b.batch.as_ptr()).keyed = true;
        (*b.batch.as_ptr()).unsorted = true;
    }
    unsafe { sift_rs_colb_spill_finish_drain(*s, b) }
}
fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^ (k >> 33)
}
#[inline]
fn sample_next(at: u64, stride: u32) -> u64 {
    at + 1 + fmix64(at) % (2 * u64::from(stride) - 1)
}
struct SampleKeys {
    leaf: c_int,
    scope: c_int,
    att: i16,
    typid: u32,
    keys: Vec<i64>,
    rows: u64,
    entries: u64,
}
struct SampleState<'a> {
    b: &'a ColBuild<'a>,
    stride: u32,
    seen: u64,
    next: u64,
    of: Vec<SampleKeys>,
    cx: PgMemCtx<'a>,
}
impl BuildRows for SampleState<'_> {
    fn row(&mut self, tid: &ItemPointerData, values: &[usize], nulls: &[bool]) -> Result<(), SiftError> {
        // SAFETY: a `CItemPointerData` is an `ItemPointerData`.
        let tid = unsafe { &*ptr::from_ref(tid).cast::<CItemPointerData>() };
        unsafe {
            let sm = self;
            let s = sm.seen;
            sm.seen += 1;
            if s != sm.next {
                return Ok(());
            }
            sm.next = sample_next(sm.next, sm.stride);
            let b = sm.b;
            for k in &mut sm.of {
                if k.scope < 0 {
                    let mut row = SiftColRowC::default();
                    pg_make_row(b.r.cr.as_ref(), tid, values, nulls, &mut row, sm.cx.mcxt())?;
                    let v = &*row.val.add(k.leaf as usize);
                    if !v.isnull && !v.overflow && k.keys.len() < k.keys.capacity() {
                        let def = &b.r.schema().cols()[k.leaf as usize];
                        let kv = sift_rs_colb_key_of(def, v);
                        k.keys.push(kv);
                    }
                } else if !nulls[(k.att - 1) as usize] {
                    let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(b.cxt.mcxt().as_ptr());
                    let mut m = 0i64;
                    let mut scope = b.sfill.ok_or_else(|| SiftError::invariant("missing scope sampler"))?;
                    sift_rs_scope_fill_member(
                        ScopeFillState::borrow(scope.as_ref()),
                        k.scope,
                        k.typid,
                        values[(k.att - 1) as usize],
                        &mut m,
                    )?;
                    let n = for_each_scope_entry(
                        ScopeFillState::borrow_mut(scope.as_mut()),
                        k.scope as usize,
                        &[m],
                        None,
                        |_, key| {
                            if k.keys.len() < k.keys.capacity() {
                                k.keys.push(key);
                            }
                            Ok(())
                        },
                    )?;
                    k.rows += 1;
                    k.entries += u64::from(n);
                }
            }
            sm.cx.reset()?;
            Ok(())
        }
    }
}
unsafe fn sample_add(sm: &mut SampleState<'_>, scope: c_int) -> Result<(), SiftError> {
    unsafe {
        let br = if scope < 0 { sm.b } else { &sm.b.scopes[scope as usize] };
        let leaf = sift_rs_colb_key_leaf(br.r.schema(), br.r.cut());
        let (att, typid, cap) = if scope >= 0 {
            let root_b = &*sm.b;
            let sl = root_b.r.scope_leaf(scope as usize);
            let attno = (root_b.r.schema().cols()[sl as usize]).attno;
            let rtd = pg_leaf!(RootDescriptor; i32s_0: i32::from(attno), p0: root_b.index.as_ptr()).try_run()?;
            (attno, rtd.u32s_0, (100_000 * SCOPE_ROWS_FACTOR) as u32)
        } else {
            (0, 0, 200_000)
        };
        sm.of.push(SampleKeys { leaf, scope, att, typid, keys: Vec::with_capacity(cap as usize), rows: 0, entries: 0 });
        Ok(())
    }
}
pub(crate) unsafe fn colb_spill_sample(
    b: &mut ColBuild<'_>,
    heap: &HostRel,
    info: &sift_abi::PgIndexInfo,
) -> Result<(), SiftError> {
    unsafe {
        let nb = pg_rel_nblocks(heap)?;
        let nsb = nb.div_ceil(SIFT_SB_PAGES);
        let mut sm = SampleState {
            b,
            stride: 1,
            seen: 0,
            next: 0,
            of: Vec::new(),
            cx: PgMemCtx::small(b.cxt.mcxt(), c"sift_col build sample")?,
        };
        if b.r.key_cut
            && !b.shared
            && sift_rs_colb_spill_leaf_of(b.r.schema(), b.r.cut(), u64::from(nb), b.total_rows, b.budget) >= 0
        {
            sample_add(&mut sm, -1)?;
        }
        for s in 0..b.scopes.len() {
            let sbr = &b.scopes[s];
            if !sbr.shared
                && sift_rs_colb_spill_leaf_of(
                    sbr.r.schema(),
                    sbr.r.cut(),
                    u64::from(nb) * SCOPE_ROWS_FACTOR,
                    sbr.total_rows,
                    sbr.budget,
                ) >= 0
            {
                sample_add(&mut sm, s as i32)?;
            }
        }
        if sm.of.is_empty() {
            return Ok(());
        }
        let take = nsb.min(512);
        sm.stride = ((b.total_rows as f64 / f64::from(nsb.max(1)) * f64::from(take)) / 100_000.0).max(1.0) as u32;
        for i in 0..take {
            let st = ((u64::from(i) * u64::from(nsb) / u64::from(take) + u64::from(nsb) / u64::from(take) / 2)
                * u64::from(SIFT_SB_PAGES)) as u32;
            if st < nb {
                let range = ScanRange::Blocks(st, SIFT_SB_PAGES.min(nb - st));
                index_build_scan(heap, b.index, info, &mut sm, range)?;
            }
        }
        let samples = core::mem::take(&mut sm.of);
        drop(sm);
        for mut k in samples {
            k.keys.sort_unstable();
            let kb = if k.scope < 0 { &mut *b } else { &mut b.scopes[k.scope as usize] };
            kb.ksample = k.keys;
            if k.scope >= 0 && k.rows > 0 {
                kb.entries = (kb.total_rows as f64 * k.entries as f64 / k.rows as f64) as u64;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_ch_scope_report(
    index: &HostRel,
    s: c_int,
    rows: u64,
    entries: u64,
    before: u64,
    added: u64,
) -> Result<(), SiftError> {
    unsafe {
        let cr = col_rel_info(index, None)?;
        let sl = cr.scope_leaf(s as usize);
        let path_s = (cr.schema().cols()[sl as usize]).path().and_then(|p| p.to_str().ok()).unwrap_or("");
        let stripped = path_s.strip_suffix("#scope").unwrap_or(path_s);
        let rsp = pg::scope_multiplicity(index.as_ptr().cast(), s)?;
        let limit = rsp.1;
        scope_report_msg(stripped, limit, rows, entries, before, added)
    }
}
pub(crate) fn segs_sum(segs: &[SiftSegEntry], bytes: bool) -> u64 {
    let mut sum = 0u64;
    for e in segs {
        sum += if bytes { e.bytes } else { e.ndocs };
    }
    sum
}
pub(crate) fn colb_scope_say_rollup(index: &HostRel) -> Result<(), SiftError> {
    let dir = crate::store::ops::Directory::read(index)?;
    let fname = col_final_name_impl(index)?;
    let rcols = opt_cstr(index, 8).map_or(core::ptr::null(), core::ffi::CStr::as_ptr);
    let nblks = pg_rel_nblocks(index)?;
    unsafe {
        sift_rs_colb_scope_say_rollup(
            index,
            fname.to_str().unwrap_or(""),
            sift_pg_base::guard::cstr_or_empty(rcols),
            sift_pg_base::pg::context(crate::pg::mcxt_current()),
            dir.columns(),
            f64::from(nblks) * 8192.0,
        )
    }
}
pub(crate) fn colb_segs_room(b: &ColBuild<'_>, n: usize) -> Result<(), SiftError> {
    if b.segs.len() + n <= b.segcap {
        return Ok(());
    }
    pg_error(
        ERRCODE_PROGRAM_LIMIT_EXCEEDED,
        &format!("sift_col build needs more than {} segments", b.segcap),
        None,
        Some("Raise maintenance_work_mem: each segment holds up to half of it."),
    )
}
pub(crate) fn next_gen(b: &ColBuild<'_>) -> Result<u64, SiftError> {
    if b.shared || !b.lvl.is_empty() || b.metagen { try_store_new_gen(b.index) } else { Ok((b.segs.len() + 1) as u64) }
}
pub(crate) fn colb_writer_begin(b: &mut ColBuild<'_>, budget: usize) -> Result<SegWriter<'static>, SiftError> {
    let mut w = begin_segment(b, budget)?;
    sift_rs_colw_set_keyed(&mut w, b.aim, b.r.cut())?;
    Ok(w)
}
pub(super) fn begin_segment(b: &ColBuild<'_>, budget: usize) -> Result<SegWriter<'static>, SiftError> {
    let gen_id = next_gen(b)?;
    let minor = crate::root::am::sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed);
    let mut w = unsafe {
        SegWriter::begin(
            Some(b.wt),
            gen_id,
            b.r.schema(),
            b.r.policy(),
            minor,
            sift_pg_base::pg::context(b.cxt.mcxt().as_ptr()),
            budget,
        )
    }?;
    if let Some(mut fill) = b.fill {
        unsafe { sift_rs_colw_set_fill(&mut w, Some(fill.as_mut())) }?;
    }
    sift_colw_set_index_rows(&mut w, b.total_rows);
    sift_rs_colw_set_preagg(&mut w, b.r.preagg())?;
    Ok(w)
}
pub(crate) fn end_segment(b: &mut ColBuild<'_>) -> Result<(), SiftError> {
    if let Some(w) = b.w.take() {
        finish_writer(b, w)?;
    }
    Ok(())
}
pub(crate) fn finish_writer(b: &mut ColBuild<'_>, w: SegWriter<'_>) -> Result<(), SiftError> {
    unsafe {
        colb_segs_room(b, 1)?;
        sift_colb_peak_note();
        let mut entry = SiftSegEntry::default();
        w.finish(&mut entry)?;
        b.segs.push(entry);
        sift_colb_peak_note();
    }
    Ok(())
}
