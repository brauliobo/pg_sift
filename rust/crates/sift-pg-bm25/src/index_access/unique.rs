use crate::SiftSegEntry;
use crate::analyze_doc::unique_term;
use crate::dispatch::live::index_analyzer_config;
use crate::guard::opt_slice;
use crate::index_access::build::progress::{unique_lock_tid_rs, unique_raise_dup_rs, unique_wait_rs};
use crate::index_access::byte_sort::{ByteSort, Reads};
use crate::index_access::document::KeyColumns;
use crate::index_access::host::system::{
    Bm25aDirMeta, Bm25aProbeRowOut, bm25a_mcxt_delete, bm25a_mcxt_mem_allocated, bm25a_mcxt_reset,
    bm25a_mcxt_set_parent, bm25a_mem_sample, bm25a_unique_dir_read_try, bm25a_work_mem_kb,
};
use crate::index_access::safe_requests::count_visit;
use crate::index_access::{check_interrupts, child_context, guarded_call, pack_tid, unpack_tid, with_current};
use crate::planner_maintenance::pg_syms::{ExecDropSingleTupleTableSlot, FreeExecutorState};
use crate::planner_maintenance::wread::WbufReader;
use crate::seg_abi::CSiftSegment;
use crate::seg_abi::OffsetMask;
use crate::segment::{open_segment, sift_seg_close};
use crate::text_index::TextIndex;
use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_bm25::mig_heavy::unique::{Probe, UniqueHost, probe_locked};
use sift_bm25::varint::term_hash;
use sift_host::SiftError;
use sift_pg_base::pg::{IndexScan, McxtOps, McxtRef, PgError, PgMemCtx};
use sift_pg_base::sys::pg::SK_ISNULL;
use std::collections::HashSet;
/// # Safety
/// `seg` must be a live open segment whose buffers stay valid in `cx`.
fn scan_seg_candidates(
    seg: &mut CSiftSegment,
    term: &[u8; SIFT_UNIQUE_TERM_BYTES],
    cx: McxtRef<'_>,
    found: &mut Vec<u64>,
) -> Result<(), SiftError> {
    let Some(info) = (crate::liveness::seg_lookup_rs(seg, term))? else {
        return Ok(());
    };
    unsafe {
        let (cur, mut sb) = guarded_call(|| {
            let pc = &mut *crate::posting_api::sift_post_open(&mut seg.sr, &info, cx.as_ptr().as_ref());
            (crate::posting_api::sift_post_cursor(pc), seg.header().sb_lo)
        })?;
        loop {
            let Some(gr) = guarded_call(|| crate::bitmap_api::cur_seek(&mut *cur, sb))? else {
                break;
            };
            let gid = gr.gid;
            let gw = gr.w as usize;
            let total_pages: usize = gr.pages.iter().map(|w| w.count_ones() as usize).sum();
            let off_bytes = opt_slice(gr.off, total_pages.saturating_mul(gw));
            let mut row_off = 0usize;
            for (w, &word) in gr.pages.iter().enumerate() {
                let mut pages = word;
                while pages != 0 {
                    let page = w * 64 + (pages.trailing_zeros() as usize);
                    pages &= pages - 1;
                    let mut mask = OffsetMask::default();
                    let row = off_bytes.get(row_off..row_off + gw).unwrap_or_default();
                    row_off += gw;
                    for (j, word_out) in mask.iter_mut().enumerate() {
                        if let Some(chunk) = row.get(j * 8..) {
                            *word_out = sift_abi::bytes::word_at_le(chunk);
                        }
                    }
                    crate::liveness::seg_live_mask_rs(seg, gid, page as c_int, &mut mask)?;
                    let base = (u64::from(gid) * (1u64 << sift_bm25::SIFT_SB_SHIFT) + page as u64) << 16;
                    for (j, &mw) in mask.iter().enumerate() {
                        let mut m = mw;
                        while m != 0 {
                            let off = (j * 64 + (m.trailing_zeros() as usize) + 1) as u64;
                            found.push(base | off);
                            m &= m - 1;
                        }
                    }
                }
            }
            crate::bm25::sift_sr_unlock((&raw mut seg.sr).cast());
            check_interrupts()?;
            sb = gid + 1;
        }
    }
    Ok(())
}
fn scan_wbuf_candidates(
    index: &TextIndex,
    entry: &SiftSegEntry,
    term: &[u8; SIFT_UNIQUE_TERM_BYTES],
    hash: u32,
    found: &mut Vec<u64>,
) -> Result<(), SiftError> {
    let mut docs = WbufReader::open(index, entry, false)?;
    while let Some(doc) = docs.next_in(&mut |bloom| bloom.has(hash))? {
        check_interrupts()?;
        if !doc.deleted && doc.has_term(hash, term) {
            found.push(doc.key);
        }
    }
    Ok(())
}
use crate::consts::{INDEX_MAX_KEYS, SIFT_UNIQUE_TERM_BYTES};
use sift_pg_base::abi::engine::{UNIQUE_CHECK_EXISTING, UNIQUE_CHECK_YES};
const VISIT_UNIQUE_SEEN_GENS: c_int = 1;
const VISIT_UNIQUE_CANDIDATES: c_int = 2;
#[inline]
fn key_lock_tid(key: u64) -> (u32, u16) {
    ((key >> 16) as u32, ((key % u64::from(u16::MAX)) + 1) as u16)
}
struct CachedSeg {
    seg: NonNull<CSiftSegment>,
    mcxt: NonNull<sift_abi::HostMemCtx>,
}
#[derive(Default)]
struct ProbeBegin {
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    info: *mut sift_abi::PgIndexInfo,
    estate: *mut sift_abi::PgExecutorState,
    slot: *mut sift_abi::HostSlot,
    fetch: *mut sift_pg_sys::pg::IndexFetchTableData,
    predicate: *mut sift_pg_sys::pg::ExprState,
}
fn bm25a_same_key(idx: &sift_pg_sys::pg::RelationData, a: &[u64], an: &[bool], b: &[u64], bn: &[bool]) -> bool {
    let nkeys = unsafe { (*idx.rd_index).indnkeyatts } as usize;
    let collations = unsafe { crate::guard::opt_slice(idx.rd_indcollation, nkeys) };
    for k in 0..nkeys {
        if an[k] || bn[k] {
            if an[k] != bn[k] {
                return false;
            }
            continue;
        }
        unsafe {
            let typid = (*sift_pg_sys::pg::TupleDescAttr(idx.rd_att, k)).atttypid;
            let tc = sift_pg_sys::pg::lookup_type_cache(typid, sift_pg_sys::pg::TYPECACHE_EQ_OPR_FINFO as i32);
            if (*tc).eq_opr == 0 {
                let ty_name = sift_pg_sys::pg::format_type_be((*tc).type_id);
                if sift_pg_sys::pg::errstart(sift_pg_sys::pg::ERROR, core::ptr::null()) {
                    sift_pg_sys::pg::errcode(sift_pg_base::sys::pg_layout().errcode_undefined_function);
                    sift_pg_sys::pg::errmsg_internal(
                        c"could not identify an equality operator for type %s".as_ptr(),
                        ty_name,
                    );
                    sift_pg_sys::pg::errfinish(core::ptr::null(), 0, core::ptr::null());
                }
            }
            let eq = sift_pg_sys::pg::FunctionCall2Coll(
                &raw mut (*tc).eq_opr_finfo,
                collations[k],
                a[k] as usize,
                b[k] as usize,
            );
            if eq == 0 {
                return false;
            }
        }
    }
    true
}
pub(crate) struct Prober {
    state: ProbeBegin,
    segcx: Option<NonNull<sift_abi::HostMemCtx>>,
    dir_version: u32,
    held: usize,
    segs: Vec<Option<CachedSeg>>,
    segs_valid: bool,
}
impl Prober {
    crate::pg_safe_methods! {
    fn index(&self) -> &sift_abi::HostRel { &*self.state.index }
    fn heap(&self) -> &sift_abi::HostRel { &*self.state.heap }
    }
    fn open(
        heap: &sift_abi::HostRel,
        index: &sift_abi::HostRel,
        segcx: Option<McxtRef<'_>>,
    ) -> Result<Self, SiftError> {
        let copy_slot = segcx.is_some();
        let state = crate::bm25_try! {
            let h = heap.as_ptr().cast::<sift_pg_sys::pg::RelationData>();
            let idx = index.as_ptr().cast::<sift_pg_sys::pg::RelationData>();
            let info = sift_pg_sys::pg::BuildIndexInfo(idx);
            let estate = sift_pg_sys::pg::CreateExecutorState();
            let slot = if copy_slot {
                sift_pg_sys::pg::MakeSingleTupleTableSlot(
                    sift_pg_sys::pg::CreateTupleDescCopyConstr((*h).rd_att),
                    sift_pg_sys::pg::table_slot_callbacks(h),
                )
            } else {
                sift_pg_sys::pg::table_slot_create(h, core::ptr::null_mut())
            };
            let fetch = if copy_slot { core::ptr::null_mut() } else { sift_pg_sys::pg::table_index_fetch_begin(h) };
            let predicate = if (*info).ii_Predicate.is_null() {
                core::ptr::null_mut()
            } else {
                sift_pg_sys::pg::ExecPrepareQual((*info).ii_Predicate, estate)
            };
            ProbeBegin {
                heap: heap.as_ptr(),
                index: index.as_ptr(),
                info: info.cast(),
                estate: estate.cast(),
                slot: slot.cast(),
                fetch,
                predicate,
            }
        }?;
        Ok(Self {
            state,
            segcx: segcx.map(NonNull::from),
            dir_version: 0,
            held: 0,
            segs: Vec::new(),
            segs_valid: false,
        })
    }
    fn fetch_dirty_tuple(&self, blk: u32, off: u16, dirty: &mut sift_pg_sys::pg::SnapshotData) -> bool {
        let mut tid = sift_pg_sys::pg::ItemPointerData {
            ip_blkid: sift_pg_sys::pg::BlockIdData { bi_hi: (blk >> 16) as u16, bi_lo: blk as u16 },
            ip_posid: off,
        };
        let (mut ag, mut ad) = (false, false);
        unsafe {
            sift_pg_sys::pg::table_index_fetch_tuple(
                self.state.fetch,
                &raw mut tid,
                dirty,
                self.state.slot.cast(),
                &raw mut ag,
                &raw mut ad,
            )
        }
    }
    fn probe_row(
        &mut self,
        blk: u32,
        off: u16,
        values: &[u64],
        isnull: &[bool],
    ) -> Result<Bm25aProbeRowOut, SiftError> {
        crate::bm25_try! {
            let mut dirty = sift_pg_sys::pg::SnapshotData {
                snapshot_type: sift_pg_sys::pg::SnapshotType::SNAPSHOT_DIRTY,
                ..sift_pg_sys::pg::SnapshotAnyData
            };
            let es = self.state.estate.cast::<sift_pg_sys::pg::EState>();
            let sl = self.state.slot.cast::<sift_pg_sys::pg::TupleTableSlot>();
            let mut status = 0i32;
            if self.fetch_dirty_tuple(blk, off, &mut dirty) {
                if dirty.xmin != 0 {
                    status = 2;
                } else {
                    let ec = sift_pg_sys::pg::GetPerTupleExprContext(es);
                    sift_pg_sys::pg::MemoryContextReset((*ec).ecxt_per_tuple_memory);
                    (*ec).ecxt_scantuple = sl;
                    let pass = if self.state.predicate.is_null() {
                        true
                    } else if let Some(eval) = (*self.state.predicate).evalfunc {
                        let mut nl = false;
                        eval(self.state.predicate, ec, &raw mut nl) != 0 && !nl
                    } else {
                        true
                    };
                    if pass {
                        let mut rv = [0usize; INDEX_MAX_KEYS];
                        let mut rn = [false; INDEX_MAX_KEYS];
                        sift_pg_sys::pg::FormIndexDatum(
                            self.state.info.cast(),
                            sl,
                            es,
                            rv.as_mut_ptr(),
                            rn.as_mut_ptr(),
                        );
                        let rv_u64: [u64; INDEX_MAX_KEYS] = core::array::from_fn(|i| rv[i] as u64);
                        if bm25a_same_key(&*self.state.index.cast(), values, isnull, &rv_u64, &rn) {
                            status = if dirty.xmax == 0 { 1 } else { 2 };
                        }
                    }
                }
            }
            let (xwait, token) = if status == 2 {
                (if dirty.xmin != 0 { dirty.xmin } else { dirty.xmax }, dirty.speculativeToken)
            } else {
                (0, 0)
            };
            Bm25aProbeRowOut { status, xwait, token }
        }
    }
    fn fetch_row(
        &mut self,
        block: u32,
        offset: u16,
        values: &mut [u64; INDEX_MAX_KEYS],
        isnull: &mut [bool; INDEX_MAX_KEYS],
    ) -> Result<bool, SiftError> {
        crate::bm25_try! {
            let mut dirty = sift_pg_sys::pg::SnapshotData {
                snapshot_type: sift_pg_sys::pg::SnapshotType::SNAPSHOT_DIRTY,
                ..sift_pg_sys::pg::SnapshotAnyData
            };
            let es = self.state.estate.cast::<sift_pg_sys::pg::EState>();
            let sl = self.state.slot.cast::<sift_pg_sys::pg::TupleTableSlot>();
            let found = self.fetch_dirty_tuple(block, offset, &mut dirty);
            if found {
                let ec = sift_pg_sys::pg::GetPerTupleExprContext(es);
                sift_pg_sys::pg::MemoryContextReset((*ec).ecxt_per_tuple_memory);
                (*ec).ecxt_scantuple = sl;
                let mut rv = [0usize; INDEX_MAX_KEYS];
                sift_pg_sys::pg::FormIndexDatum(
                    self.state.info.cast(),
                    sl,
                    es,
                    rv.as_mut_ptr(),
                    isnull.as_mut_ptr(),
                );
                for i in 0..INDEX_MAX_KEYS {
                    values[i] = rv[i] as u64;
                }
            }
            found
        }
    }
}
impl Drop for Prober {
    fn drop(&mut self) {
        let state = &self.state;
        let _ = crate::bm25_try! {
            if !state.fetch.is_null() {
                sift_pg_sys::pg::table_index_fetch_end(state.fetch);
            }
            ExecDropSingleTupleTableSlot(state.slot);
            FreeExecutorState(state.estate);
        };
    }
}
struct DirSnapshotInfo {
    version: u32,
    imm_gens: HashSet<u64>,
}
fn scan_candidates(
    p: &mut Prober,
    key: u64,
    layout: u32,
    all: bool,
    seen: Option<&DirSnapshotInfo>,
    cx: McxtRef<'_>,
) -> Result<(Vec<u64>, DirSnapshotInfo), SiftError> {
    count_visit(VISIT_UNIQUE_CANDIDATES);
    let term = unique_term(key);
    let hash = term_hash(&term);
    let mut meta = Bm25aDirMeta::default();
    let dir = bm25a_unique_dir_read_try(cx, p.index(), layout, &mut meta)?;
    let mut segcx = child_context(cx, c"sift unique key probe")?;
    // SAFETY: `dir` was returned by `bm25a_unique_dir_read_try` in `cx`.
    let entries = crate::dispatch::live::pg_dir_segs(dir);
    let nsegs = (meta.nsegs.max(0) as usize).min(entries.len());
    let budget = (bm25a_work_mem_kb().max(0) as usize) * 1024;
    if seen.is_some_and(|s| s.version != meta.version) {
        count_visit(VISIT_UNIQUE_SEEN_GENS);
    }
    unsafe {
        if let Some(scx) = p.segcx
            && (!p.segs_valid || p.dir_version != meta.version)
        {
            bm25a_mcxt_reset(Some(scx.as_ref()));
            p.held = bm25a_mcxt_mem_allocated(scx.as_ptr(), false);
            p.segs.clear();
            p.segs_valid = nsegs.max(1) * core::mem::size_of::<*mut c_void>() <= budget;
            if p.segs_valid {
                p.segs.resize_with(nsegs, || None);
            }
            p.dir_version = meta.version;
        }
        let (mut found, mut cur_gens) = (Vec::new(), HashSet::new());
        let text_index = TextIndex::from_rel(&*p.index().as_ptr());
        for (i, e) in entries[..nsegs].iter().enumerate() {
            if e.kind == SIFT_SEG_IMMUTABLE {
                cur_gens.insert(e.seg_gen);
                if seen.is_some_and(|s| s.version == meta.version || s.imm_gens.contains(&e.seg_gen)) {
                    continue;
                }
                let (seg, dedicated) = if p.segs_valid
                    && let Some(mut cs) = p.segs.get_mut(i).and_then(Option::take)
                {
                    p.held = p.held.saturating_sub(bm25a_mcxt_mem_allocated(cs.mcxt.as_ptr(), false));
                    (cs.seg.as_mut(), Some(cs.mcxt))
                } else {
                    let once = !(p.segs_valid && p.held < budget);
                    let parent = segcx.mcxt();
                    let cx = if once {
                        parent
                    } else {
                        &*crate::host::mcxt_create(Some(parent), c"sift unique reader", false)?
                    };
                    let seg = open_segment(p.index(), e, cx, once)?;
                    (seg, (!once).then(|| NonNull::from(cx)))
                };
                let scan_res = {
                    let res = scan_seg_candidates(seg, &term, segcx.mcxt(), &mut found);
                    sift_seg_close(seg);
                    res
                };
                if let Some(mc) = dedicated {
                    let bytes = bm25a_mcxt_mem_allocated(mc.as_ptr(), false);
                    if scan_res.is_ok()
                        && p.held + bytes <= budget
                        && i < p.segs.len()
                        && let Some(parent) = p.segcx
                    {
                        bm25a_mcxt_set_parent(mc.as_ptr(), parent.as_ptr());
                        p.segs[i] = Some(CachedSeg { seg: NonNull::from(seg), mcxt: mc });
                        p.held += bytes;
                    } else {
                        bm25a_mcxt_delete(Some(mc.as_ref()));
                    }
                }
                scan_res?;
            } else if all || seen.is_some() {
                scan_wbuf_candidates(text_index, e, &term, hash, &mut found)?;
            }
            segcx.reset()?;
        }
        Ok((found, DirSnapshotInfo { version: meta.version, imm_gens: cur_gens }))
    }
}
struct LockedProbeHost<'a, 'cx> {
    p: &'a mut Prober,
    values: &'a [u64],
    isnull: &'a [bool],
    self_key: u64,
    lock_blk: u32,
    lock_off: u16,
    key: u64,
    attempt_cx: PgMemCtx<'cx>,
    layout: u32,
    imm_seen: Option<DirSnapshotInfo>,
    found: Vec<u64>,
    xwait: u32,
    at_blk: u32,
    at_off: u16,
    token: u32,
}
impl UniqueHost for LockedProbeHost<'_, '_> {
    fn begin_attempt(&mut self) -> Result<(), SiftError> {
        self.attempt_cx.reset()?;
        check_interrupts()?;
        self.xwait = 0;
        self.token = 0;
        self.imm_seen = None;
        self.found.clear();
        Ok(())
    }
    fn candidates(&mut self, under_lock: bool) -> Result<usize, SiftError> {
        let seen = if under_lock { self.imm_seen.as_ref() } else { None };
        let cx = self.attempt_cx.mcxt();
        let (cands, snap) = cx.switch(|| scan_candidates(self.p, self.key, self.layout, false, seen, cx))?;
        if !under_lock {
            self.imm_seen = Some(snap);
        }
        self.found = cands;
        Ok(self.found.len())
    }
    fn probe(&mut self, candidate: usize) -> Result<Probe, SiftError> {
        let cand_key = self.found[candidate];
        if cand_key == self.self_key {
            return Ok(Probe::Free);
        }
        let (blk, off) = unpack_tid(cand_key);
        let before = self.xwait;
        let out = self.attempt_cx.mcxt().switch(|| self.p.probe_row(blk, off, self.values, self.isnull))?;
        if out.status == 2 {
            self.xwait = out.xwait;
            self.token = out.token;
            if self.xwait != before {
                self.at_blk = blk;
                self.at_off = off;
            }
            return Ok(Probe::Wait);
        }
        if out.status == 1 {
            return Ok(Probe::Duplicate);
        }
        Ok(Probe::Free)
    }
    fn lock(&mut self) -> Result<(), SiftError> {
        unique_lock_tid_rs(self.p.index(), self.lock_blk, self.lock_off, false)
    }
    fn unlock(&mut self) -> Result<(), SiftError> {
        unique_lock_tid_rs(self.p.index(), self.lock_blk, self.lock_off, true)
    }
    fn wait(&mut self) -> Result<(), SiftError> {
        unique_wait_rs(self.p.heap(), self.xwait, self.token, self.at_blk, self.at_off)
    }
}
#[allow(clippy::too_many_arguments)]
fn unique_check_impl(
    p: &mut Prober,
    values: &[u64],
    isnull: &[bool],
    self_blk: u32,
    self_off: u16,
    check: c_int,
    key: u64,
    layout: u32,
) -> Result<bool, SiftError> {
    let (lock_blk, lock_off) = key_lock_tid(key);
    let fetch = crate::bm25_try! { sift_pg_sys::pg::table_index_fetch_begin(p.heap().as_ptr().cast()) }?;
    p.state.fetch = fetch;
    let probe_res = with_current(|parent| {
        let attempt_cx = child_context(parent, c"sift unique attempt")?;
        let mut host = LockedProbeHost {
            p,
            values,
            isnull,
            self_key: pack_tid(self_blk, self_off),
            lock_blk,
            lock_off,
            key,
            attempt_cx,
            layout,
            imm_seen: None,
            found: Vec::new(),
            xwait: 0,
            at_blk: 0,
            at_off: 0,
            token: 0,
        };
        probe_locked(&mut host)
    });
    p.state.fetch = ptr::null_mut();
    let closed = crate::bm25_try! {
        sift_pg_sys::pg::ExecClearTuple(p.state.slot.cast());
        sift_pg_sys::pg::table_index_fetch_end(fetch);
    };
    let duplicated = probe_res?;
    closed?;
    if check == UNIQUE_CHECK_EXISTING {
        unique_lock_tid_rs(p.index(), lock_blk, lock_off, true)?;
    }
    if duplicated && (check == UNIQUE_CHECK_YES || check == UNIQUE_CHECK_EXISTING) {
        // SAFETY: `values` and `isnull` hold entries for every key column of `p.index`.
        unique_raise_dup_rs(p.heap(), p.index(), values, isnull, false)?;
    }
    Ok(!duplicated)
}
/// The rows of the table that hold the unique key of `scan`.
pub(crate) fn rows_with_key(scan: &IndexScan<'_>) -> Result<Vec<u64>, PgError> {
    let (index_ref, heap_ref) = (scan.index()?, scan.heap()?);
    let mut values = [0u64; INDEX_MAX_KEYS];
    let mut isnull = [false; INDEX_MAX_KEYS];
    for key in scan.keys() {
        let column = (key.sk_attno - 1).max(0) as usize;
        if column < INDEX_MAX_KEYS {
            values[column] = key.sk_argument as u64;
            isnull[column] = key.sk_flags & SK_ISNULL != 0;
        }
    }
    with_current(|cur_cx| {
        let keys = KeyColumns::open(index_ref, cur_cx)?;
        // SAFETY: the scan passes values for the key columns of `index`.
        let key = keys.row(&values, &isnull).unique_key()?;
        let Some(key) = key else {
            return Ok(Vec::new());
        };
        // SAFETY: `index_ref` is open for the scan.
        let cfg = index_analyzer_config(index_ref)?;
        let mut p = Prober::open(heap_ref, index_ref, None)?;
        let (cands, _) = scan_candidates(&mut p, key, cfg.hash, true, None, cur_cx)?;
        let mut twins = Vec::new();
        for cand in cands {
            let (blk, off) = unpack_tid(cand);
            let out = p.probe_row(blk, off, &values, &isnull)?;
            if out.status != 0 {
                twins.push(cand);
            }
        }
        Ok(twins)
    })
}
/// The keys of a build in their order, in which rows with equal keys follow each other.
pub(crate) struct UniqueBuilder<'a> {
    heap: &'a sift_abi::HostRel,
    index: &'a sift_abi::HostRel,
    sort: ByteSort<'a>,
}
const KEY_BYTES: usize = size_of::<u64>();
impl<'a> UniqueBuilder<'a> {
    pub(crate) fn begin(
        heap: &'a sift_abi::HostRel,
        index: &'a sift_abi::HostRel,
        cx: McxtRef<'a>,
        budget: usize,
    ) -> Result<Self, SiftError> {
        let work_kb = if budget <= 256 << 10 { 64 } else { (budget / 1024) as i32 };
        Ok(Self { heap, index, sort: ByteSort::begin(work_kb, Reads::Once, cx)? })
    }
    pub(crate) fn add(&mut self, blk: u32, off: u16, key: u64) -> Result<(), SiftError> {
        let mut row = [0; 2 * KEY_BYTES];
        row[..KEY_BYTES].copy_from_slice(&key.to_be_bytes());
        row[KEY_BYTES..].copy_from_slice(&pack_tid(blk, off).to_be_bytes());
        Ok(self.sort.put(&row)?)
    }
    pub(crate) fn finish(self) -> Result<(), SiftError> {
        let (mut p, mut row) = (Prober::open(self.heap, self.index, None)?, Prober::open(self.heap, self.index, None)?);
        bm25a_mem_sample();
        let mut sort = self.sort.finish()?;
        bm25a_mem_sample();
        let (mut same, mut last) = (Vec::<u64>::new(), None);
        let (mut values, mut isnull) = ([0u64; INDEX_MAX_KEYS], [false; INDEX_MAX_KEYS]);
        while let Some((key, tid)) = sort.next()?.and_then(<[u8]>::split_first_chunk::<KEY_BYTES>) {
            let (key, tid) = (Some(*key), tid.iter().fold(0, |tid, &byte| tid << 8 | u64::from(byte)));
            check_interrupts()?;
            if key != last {
                same.clear();
                last = key;
            } else {
                let (blk, off) = unpack_tid(tid);
                if row.fetch_row(blk, off, &mut values, &mut isnull)? {
                    for &twin in &same {
                        let (blk, off) = unpack_tid(twin);
                        if p.probe_row(blk, off, &values, &isnull)?.status != 0 {
                            // SAFETY: `values` and `isnull` hold values fetched from `row`.
                            unique_raise_dup_rs(p.heap(), p.index(), &values, &isnull, true)?;
                        }
                    }
                }
            }
            same.push(tid);
        }
        Ok(())
    }
}
/* ---- Direct C-linkage entrypoints (non-dlsym) ---- */
impl Prober {
    /// Makes the prober that the inserts of a statement share, which `cx` owns.
    pub(crate) fn begin<'p>(
        heap: &sift_abi::HostRel,
        index: &sift_abi::HostRel,
        cx: McxtRef<'p>,
    ) -> Result<&'p mut Self, SiftError> {
        cx.switch(|| unsafe {
            let parent = sift_pg_base::pg::context(cx.as_ptr());
            let segcx = super::create_child_mcxt(parent, c"sift unique segments", true)?;
            let prober = Self::open(heap, index, Some(segcx))?;
            let cleanup = super::create_child_mcxt(parent, c"sift unique probe cleanup", false)?;
            Ok(&mut *sift_pg_base::pg::mcxt::pg_own_box(cleanup.as_ptr(), prober)?.0)
        })
    }

    /// Tells if no other row has the unique `key` of the row at `tid`, or raises for a duplicate.
    pub(crate) fn check(
        &mut self,
        values: &[u64],
        nulls: &[bool],
        tid: u64,
        check: c_int,
        key: u64,
        layout: u32,
    ) -> Result<bool, SiftError> {
        let (block, offset) = unpack_tid(tid);
        unique_check_impl(self, values, nulls, block, offset, check, key, layout)
    }
}

/// Gives back the lock on `key` that a check took.
pub(crate) fn release_key(index: &sift_abi::HostRel, key: u64) -> Result<(), SiftError> {
    let (block, offset) = key_lock_tid(key);
    unique_lock_tid_rs(index, block, offset, true)
}
