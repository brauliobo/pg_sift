use super::bsort_merge::BsortRun;
use super::bsort_sort::bsort_sort_in_memory;
pub use crate::abi::consts::SIFT_PAR_MAX_THREADS;
use crate::pg::NodeOpt;
use crate::plan::order::host::{
    ord_ctx_mem, phase_visit, sift_apc_bsort_ctx_delete, sift_apc_bsort_ctx_new, sift_apc_bsort_pfree,
    sift_apc_bsort_tuple_free, sift_bsort_tuple_init, sift_tgv_bsort_put_slot_extract,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::BsTupleCtx;
use sift_abi::{HostMemCtx, HostSlot, PgNode};
use sift_host::SiftError;
pub use sift_pg_agg_exec::shared::plan::order_bsort::{
    BsEntry, BsFirstKey, BsMergeRun, BsRandPos, BsRun, BsTape, CSiftBlockSort, CSiftBsStats, SiftBsRawCmp,
};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx, PgOwned, SpillFile};
use sift_pg_base::pg::{entry, frame::global as pg_global};
pub use sift_plan_ir::order_bsort_wire_types::{
    BSORT_PHASE_FINISH_RUN, BSORT_PHASE_GROW_RUN_BUFFER, BSORT_PHASE_HEAP_INIT_RUNS, BSORT_PHASE_MATERIALIZE_RANDOM,
    BSORT_PHASE_MERGE_GROUP, BSORT_PHASE_MERGE_RUNS, BSORT_PHASE_READ_RANDOM_ROW, BSORT_PHASE_ROW_BUFFER,
    BSORT_PHASE_RUN_ROOM, BSORT_PHASE_SPILL_CURRENT_RUN, BSORT_PHASE_WRITE_RUN_RECORD, BsRandHdr,
};
use sift_planner::sort_layout::{
    BSORT_EXACT_BLOCK, BSORT_INIT_ARENA, BSORT_INIT_ENTRIES, BSORT_K0_NULL_FLAG, BSORT_LEN_MASK, BSORT_TAPE_BYTES,
    bsort_bytes_cmp_slices, bsort_bytes_prefix_k0, bsort_clamp_budget, maxalign,
};

#[derive(Debug)]
pub(super) enum SortMode {
    Tuple { ctx: *mut BsTupleCtx, key: BsFirstKey },
    Raw { cmp: Option<SiftBsRawCmp>, arg: *mut c_void, parallel_safe: bool },
}

#[derive(Debug)]
pub struct BlockSort {
    pub(super) cx: *mut HostMemCtx,
    pub(super) mode: SortMode,
    pub(super) budget: u64,
    pub(super) run_rows: u32,
    pub(crate) stats: CSiftBsStats,
    pub(super) bound: i64,
    pub(super) random_access: bool,
    pub(super) finished: bool,
    pub(super) entries: Vec<BsEntry>,
    pub(super) arena: Vec<u8>,
    pub(super) tape: Option<BsTape>,
    pub(super) nruns: u64,
    pub(super) open_files: u64,
    pub(super) output: BsRun,
    pub(super) row_bytes: u32,
    pub(super) spilled_bytes: u64,
    pub(super) total_rows: u64,
    pub(super) mruns: Vec<BsortRun>,
    pub(super) heap: Vec<u32>,
    pub(super) heap_pop_pending: bool,
    pub(super) heap_top_run: u32,
    pub(super) emitted: u64,
    pub(super) rand_file: Option<SpillFile>,
    pub(super) rpos: BsRandPos,
    pub(super) rmark: BsRandPos,
    pub(super) out_buf: Vec<u8>,
}

impl BlockSort {
    pub(super) fn is_tuple(&self) -> bool {
        matches!(self.mode, SortMode::Tuple { .. })
    }

    pub(super) fn nruns(&self) -> u64 {
        self.nruns
    }

    pub(crate) fn spilled(&self) -> bool {
        self.nruns > 0
    }

    fn vec_bytes(&self) -> u64 {
        let mruns_bytes: usize = self.mruns.capacity() * size_of::<BsortRun>()
            + self.mruns.iter().map(|r| r.buf.capacity() + r.cur_row.capacity()).sum::<usize>();
        (self.entries.capacity() * size_of::<BsEntry>()
            + self.arena.capacity()
            + self.heap.capacity() * size_of::<u32>()
            + self.out_buf.capacity()
            + mruns_bytes) as u64
    }

    #[inline]
    pub(super) fn memory(&mut self) -> u64 {
        // SAFETY: `self.cx` is a live AllocSet context owned by this `BlockSort`.
        let used = unsafe { ord_ctx_mem(self.cx, true) }
            .saturating_add(self.vec_bytes())
            .saturating_add(self.open_files * (BSORT_TAPE_BYTES / 2));
        if used > self.stats.peak_bytes {
            self.stats.peak_bytes = used;
        }
        used
    }

    #[inline]
    pub(super) fn fits(&mut self, extra: u64) -> bool {
        let tape = if self.tape.is_none() { BSORT_TAPE_BYTES } else { 0 };
        let used = self.memory();
        used.saturating_add(extra).saturating_add(tape).saturating_add(BSORT_EXACT_BLOCK) <= self.budget
    }

    pub(super) fn compare_rows(
        &mut self,
        a: &[u8],
        alen_flags: u32,
        ak0: u64,
        b: &[u8],
        blen_flags: u32,
        bk0: u64,
    ) -> Result<i32, SiftError> {
        let anull = alen_flags & BSORT_K0_NULL_FLAG != 0;
        let bnull = blen_flags & BSORT_K0_NULL_FLAG != 0;
        if let SortMode::Tuple { ref key, .. } = self.mode {
            if key.i32_key || key.i64_key || key.unsigned_key {
                let order = if anull || bnull {
                    (anull ^ key.nulls_first).cmp(&(bnull ^ key.nulls_first))
                } else {
                    let cmp = if key.i32_key {
                        (ak0 as i32).cmp(&(bk0 as i32))
                    } else if key.i64_key {
                        (ak0 as i64).cmp(&(bk0 as i64))
                    } else {
                        ak0.cmp(&bk0)
                    };
                    if key.reverse { cmp.reverse() } else { cmp }
                };
                if !order.is_eq() || (key.single && (anull || !key.abbreviated)) {
                    return Ok(order as i32);
                }
            }
        }
        // SAFETY: `tuple_ctx` or `raw_cmp`/`raw_arg` was validated at creation; `a`/`b` are valid row slices.
        unsafe {
            if let SortMode::Tuple { ctx, .. } = self.mode {
                let mut c: c_int = 0;
                host_result!(sift_pg_agg_abi::externs::sift_tgv_bsort_tuple_cmp(
                    ctx,
                    a.as_ptr(),
                    ak0,
                    anull,
                    b.as_ptr(),
                    bk0,
                    bnull,
                    &mut c,
                ))?;
                return Ok(c);
            }
            match self.mode {
                SortMode::Raw { cmp: Some(cmp), arg, .. } => {
                    Ok(cmp(a.as_ptr(), a.len() as u32, ak0, b.as_ptr(), b.len() as u32, bk0, arg))
                }
                _ => Ok(0),
            }
        }
    }

    fn run_room(&mut self, aligned: u64) -> Result<(), SiftError> {
        phase_visit(BSORT_PHASE_RUN_ROOM);
        if !self.entries.is_empty() && (self.entries.len() as u64) >= u64::from(self.run_rows) {
            self.spill_current_run()?;
        }
        let (entries_cap, arena_cap) = loop {
            let nrows = self.entries.len() as u64;
            let (mut extra, mut entries, mut arena) =
                (0u64, self.entries.capacity() as u64, self.arena.capacity() as u64);
            let arena_used = self.arena.len() as u64;
            if nrows == entries {
                entries = if entries != 0 { entries.saturating_mul(2) } else { BSORT_INIT_ENTRIES };
                extra = extra.saturating_add(entries.saturating_mul(size_of::<BsEntry>() as u64));
            }
            if arena_used.saturating_add(aligned) > arena {
                let grown = if nrows != 0 { arena.saturating_mul(2) } else { BSORT_INIT_ARENA };
                arena = arena_used.saturating_add(aligned).max(grown);
                extra = extra.saturating_add(arena);
            }
            if extra == 0 {
                return Ok(());
            }
            if nrows == 0 || self.fits(extra) {
                break (entries, arena);
            }
            if !self.try_prune_bound()? {
                self.spill_current_run()?;
            }
        };
        if entries_cap != self.entries.capacity() as u64 {
            phase_visit(BSORT_PHASE_GROW_RUN_BUFFER);
            let mut next = Vec::with_capacity(entries_cap as usize);
            next.extend_from_slice(&self.entries);
            self.entries = next;
            let _ = self.memory();
        }
        if arena_cap != self.arena.capacity() as u64 {
            phase_visit(BSORT_PHASE_GROW_RUN_BUFFER);
            let mut next = Vec::with_capacity(arena_cap as usize);
            next.extend_from_slice(&self.arena);
            self.arena = next;
            let _ = self.memory();
        }
        Ok(())
    }

    pub(super) fn append_row(&mut self, k0: u64, len_flags: u32, data: &[u8]) -> Result<(), SiftError> {
        let len = (len_flags & BSORT_LEN_MASK) as usize;
        let aligned = maxalign(len as u64);
        if self.bound == 0 {
            return Ok(());
        }
        self.run_room(aligned)?;
        let off = self.arena.len();
        if len > 0 {
            self.arena.extend_from_slice(&data[..len]);
        }
        self.arena.resize(off + aligned as usize, 0);
        self.entries.push(BsEntry { k0, off: off as u64, len_flags, pad: 0 });
        if aligned as u32 > self.row_bytes {
            self.row_bytes = aligned as u32;
        }
        self.total_rows += 1;
        Ok(())
    }

    pub fn finish(&mut self) -> Result<(), SiftError> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        self.emitted = 0;
        self.rpos = BsRandPos::default();
        self.rmark = BsRandPos::default();
        if self.bound == 0 {
            self.entries.clear();
            self.total_rows = 0;
            return Ok(());
        }
        if self.nruns() == 0 {
            bsort_sort_in_memory(self)?;
            if self.bound > 0 && (self.entries.len() as u64) > (self.bound as u64) {
                self.entries.truncate(self.bound as usize);
            }
            self.total_rows = self.entries.len() as u64;
            return Ok(());
        }
        if !self.entries.is_empty() {
            self.spill_current_run()?;
        }
        self.stats.initial_runs = self.nruns();
        self.stats.run_bytes = self.spilled_bytes;
        self.stats.budget = self.budget;
        let _ = self.memory();
        self.entries = Vec::new();
        self.arena = Vec::new();
        self.merge_runs()
    }

    pub(super) fn end(mut self) {
        self.heap_free_runs();
        self.tape = None;
        self.rand_file = None;
        let cx = self.cx;
        let tuple_ctx = match self.mode {
            SortMode::Tuple { ctx, .. } => Some(ctx),
            _ => None,
        };
        drop(self);
        // SAFETY: all Rust state referencing `cx` is dropped; `tuple_ctx` and `cx` are owned by this sort.
        unsafe {
            if let Some(tuple_ctx) = tuple_ctx {
                sift_apc_bsort_tuple_free(tuple_ctx);
            }
            sift_apc_bsort_ctx_delete(cx);
        }
    }

    /// # Safety
    /// `slot` holds a tuple of the descriptor that the sort was begun with.
    pub unsafe fn put_slot(&mut self, slot: &HostSlot) -> Result<(), SiftError> {
        if self.bound == 0 {
            return Ok(());
        }
        let SortMode::Tuple { ctx, .. } = self.mode else {
            return Err(SiftError::invariant("tuple slot supplied to raw block sort"));
        };
        let (mut k0, mut flags, mut mt, mut len) = (0u64, 0u32, ptr::null_mut(), 0u32);
        // SAFETY: caller provides a valid `slot`; `ctx` and `self.cx` are live.
        unsafe {
            host_result!(sift_tgv_bsort_put_slot_extract(
                ctx,
                self.cx.cast(),
                slot.as_ptr(),
                &mut k0,
                &mut flags,
                &mut mt,
                &mut len,
            ))?;
            let data = opt_slice(mt, (len & BSORT_LEN_MASK) as usize);
            let res = self.append_row(k0, (len & BSORT_LEN_MASK) | flags, data);
            sift_apc_bsort_pfree(mt.cast());
            res
        }
    }
}

#[derive(Debug)]
pub struct OwnedBlockSort<'pg>(PgRef<'pg, PgNode>);

impl<'pg> OwnedBlockSort<'pg> {
    pub fn handle(&self) -> PgRef<'pg, PgNode> {
        self.0
    }

    pub(super) fn get_mut(&mut self) -> Result<&mut BlockSort, SiftError> {
        unsafe { bsort_mut(Some(self.0)) }
    }

    pub(super) fn end(self) {
        unsafe { sift_bsort_end(self.0.as_ptr().cast()) }
    }
    #[allow(clippy::too_many_arguments)]
    pub fn begin_tuple(
        parent: McxtRef<'pg>,
        desc: &sift_abi::PgTupleDesc,
        attnos: &[i16],
        sortops: &[u32],
        collations: &[u32],
        nulls_first: &[bool],
        budget: u64,
        bound: i64,
        random_access: bool,
    ) -> Result<Self, SiftError> {
        if [sortops.len(), collations.len(), nulls_first.len()].iter().any(|&n| n != attnos.len()) {
            return Err(SiftError::invariant("block sort key lengths differ"));
        }
        let nkeys = c_int::try_from(attnos.len()).map_err(|_| SiftError::invariant("too many block sort keys"))?;
        // SAFETY: the context and the descriptor are live, and all key arrays have nkeys entries.
        unsafe {
            begin_sort(parent, budget, bound, random_access, |cx| {
                let mut ctx = ptr::null_mut();
                let mut key = BsFirstKey::default();
                host_result!(sift_bsort_tuple_init(
                    cx.as_ptr(),
                    desc.as_ptr(),
                    nkeys,
                    attnos.as_ptr(),
                    sortops.as_ptr(),
                    collations.as_ptr(),
                    nulls_first.as_ptr(),
                    &mut ctx,
                    &mut key,
                ))?;
                Ok(SortMode::Tuple { ctx, key })
            })
        }
    }
}
/// # Safety
/// The caller has exclusive access to a live block sort for the borrow.
pub unsafe fn bsort_mut(s: NodeOpt<'_>) -> Result<&mut BlockSort, SiftError> {
    unsafe { PgOwned::<BlockSort>::from_opaque(s.as_ptr().cast()) }?
        .into_mut()
        .ok_or_else(|| SiftError::invariant("block sort already ended"))
}

fn begin_sort<'pg>(
    parent: McxtRef<'pg>,
    budget: u64,
    bound: i64,
    random_access: bool,
    init: impl FnOnce(McxtRef<'_>) -> Result<SortMode, SiftError>,
) -> Result<OwnedBlockSort<'pg>, SiftError> {
    let (mut cx, mut run_rows) = (ptr::null_mut(), u32::MAX);
    // SAFETY: caller provides a valid parent memory context (or null for current).
    let owner = unsafe {
        host_result!(sift_apc_bsort_ctx_new(parent.as_ptr(), &mut cx, &mut run_rows))?;
        PgMemCtx::from_owned(cx).ok_or_else(|| SiftError::invariant("missing block sort context"))?
    };
    let mode = init(owner.mcxt())?;
    let sort = owner
        .mcxt()
        .own(BlockSort {
            cx,
            mode,
            budget: bsort_clamp_budget(budget),
            run_rows,
            stats: CSiftBsStats::default(),
            bound,
            random_access,
            finished: false,
            entries: Vec::new(),
            arena: Vec::new(),
            tape: None,
            nruns: 0,
            open_files: 0,
            output: BsRun::default(),
            row_bytes: 0,
            spilled_bytes: 0,
            total_rows: 0,
            mruns: Vec::new(),
            heap: Vec::new(),
            heap_pop_pending: false,
            heap_top_run: 0,
            emitted: 0,
            rand_file: None,
            rpos: BsRandPos::default(),
            rmark: BsRandPos::default(),
            out_buf: Vec::new(),
        })?
        .as_opaque()
        .cast();
    // The sort releases its context at end, or PostgreSQL resets it with its parent.
    let _ = owner.into_raw();
    Ok(OwnedBlockSort(unsafe { PgRef::from_raw(sort) }.ok_or_else(|| SiftError::invariant("missing block sort"))?))
}

pub unsafe extern "C" fn sift_bsort_bytes_cmp(
    a: *const u8,
    alen: u32,
    ak0: u64,
    b: *const u8,
    blen: u32,
    bk0: u64,
    _arg: *mut c_void,
) -> c_int {
    // SAFETY: caller provides `a` valid for `alen` bytes and `b` valid for `blen` bytes.
    let (sa, sb) = unsafe { (opt_slice(a, alen as usize), opt_slice(b, blen as usize)) };
    bsort_bytes_cmp_slices(sa, ak0, sb, bk0)
}

/// # Safety
/// The comparator and its argument must stay valid until the sort ends.
pub unsafe fn bsort_begin_raw_impl<'pg>(
    parent: McxtRef<'pg>,
    budget: u64,
    bound: i64,
    random_access: bool,
    parallel_safe: bool,
    cmp: Option<SiftBsRawCmp>,
    cmp_arg: NodeOpt<'_>,
) -> Result<OwnedBlockSort<'pg>, SiftError> {
    let mode = SortMode::Raw { cmp, arg: cmp_arg.as_ptr().cast(), parallel_safe };
    begin_sort(parent, budget, bound, random_access, |_| Ok(mode))
}

impl BlockSort {
    pub fn put_raw(&mut self, k0: u64, data: &[u8]) -> Result<(), SiftError> {
        let len = data.len() as u32 & BSORT_LEN_MASK;
        self.append_row(k0, len, &data[..len as usize])
    }
    pub fn put_bytes(&mut self, data: &[u8]) -> Result<(), SiftError> {
        self.put_raw(bsort_bytes_prefix_k0(data), data)
    }
    pub fn set_bound(&mut self, bound: i64) {
        self.bound = bound;
    }
}

pub unsafe extern "C" fn sift_bsort_end(s: *mut CSiftBlockSort) {
    if s.is_null() {
        return;
    }
    unsafe {
        pg_global::result(|| {
            if let Some(bs) = PgOwned::<BlockSort>::from_opaque(s.cast())?.take() {
                bs.end();
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_bsort_spilled(s: *const CSiftBlockSort) -> bool {
    unsafe { entry::run(ptr::null_mut(), || Ok(bsort_mut(PgRef::from_raw(s.cast()))?.spilled())) }
}
pub unsafe extern "C" fn sift_bsort_nrows(s: *const CSiftBlockSort) -> u64 {
    unsafe { entry::run(ptr::null_mut(), || Ok(bsort_mut(PgRef::from_raw(s.cast()))?.total_rows)) }
}
pub unsafe extern "C" fn sift_bsort_spilled_bytes(s: *const CSiftBlockSort) -> u64 {
    unsafe { entry::run(ptr::null_mut(), || Ok(bsort_mut(PgRef::from_raw(s.cast()))?.spilled_bytes)) }
}
