use super::bsort_merge::MergeRun;
use super::bsort_sort::bsort_sort_in_memory;
pub use crate::abi::consts::SIFT_PAR_MAX_THREADS;
use crate::plan::order::host::{
    ord_ctx_mem, phase_visit, sift_apc_bsort_ctx_delete, sift_apc_bsort_ctx_new, sift_apc_bsort_pfree,
    sift_apc_bsort_tuple_free, sift_bsort_tuple_init, sift_tgv_bsort_put_slot_extract,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::BsTupleCtx;
use sift_abi::{HostMemCtx, HostSlot, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub use sift_pg_agg_exec::shared::plan::order_bsort::{
    BsEntry, BsFirstKey, BsMergeRun, BsRandPos, BsRun, BsTape, CSiftBlockSort, CSiftBsStats, SiftBsRawCmp,
};
use sift_pg_base::guard::{opt_slice, write_error};
use sift_pg_base::host_result;
use sift_pg_base::pg::{McxtOps, McxtRef, PgOwned, SpillFile};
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
pub(super) struct BlockSort {
    pub(super) cx: *mut HostMemCtx,
    pub(super) tuple_ctx: *mut BsTupleCtx,
    pub(super) budget: u64,
    pub(super) run_rows: u32,
    pub(super) stats: CSiftBsStats,
    pub(super) bound: i64,
    pub(super) random_access: bool,
    pub(super) parallel_safe: bool,
    pub(super) is_tuple: bool,
    pub(super) finished: bool,
    pub(super) raw_cmp: Option<SiftBsRawCmp>,
    pub(super) raw_arg: *mut c_void,
    pub(super) entries: Vec<BsEntry>,
    pub(super) arena: Vec<u8>,
    pub(super) tape: Option<BsTape>,
    pub(super) nruns: u64,
    pub(super) open_files: u64,
    pub(super) output: BsRun,
    pub(super) row_bytes: u32,
    pub(super) spilled_bytes: u64,
    pub(super) total_rows: u64,
    pub(super) mruns: Vec<MergeRun>,
    pub(super) heap: Vec<u32>,
    pub(super) heap_pop_pending: bool,
    pub(super) heap_top_run: u32,
    pub(super) emitted: u64,
    pub(super) rand_file: Option<SpillFile>,
    pub(super) rpos: BsRandPos,
    pub(super) rmark: BsRandPos,
    pub(super) out_buf: Vec<u8>,
    pub(super) first_key: BsFirstKey,
}

impl BlockSort {
    pub(super) fn nruns(&self) -> u64 {
        self.nruns
    }

    pub(super) fn spilled(&self) -> bool {
        self.nruns > 0
    }

    fn vec_bytes(&self) -> u64 {
        let mruns_bytes: usize = self.mruns.capacity() * size_of::<MergeRun>()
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
        if self.is_tuple {
            let key = &self.first_key;
            let anull = alen_flags & BSORT_K0_NULL_FLAG != 0;
            let bnull = blen_flags & BSORT_K0_NULL_FLAG != 0;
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
            let mut c: c_int = 0;
            // SAFETY: `self.tuple_ctx` is initialized in `self.cx`, and `a`/`b` hold valid MinimalTuples.
            unsafe {
                host_result!(sift_pg_agg_abi::externs::sift_tgv_bsort_tuple_cmp(
                    self.tuple_ctx,
                    a.as_ptr(),
                    ak0,
                    anull,
                    b.as_ptr(),
                    bk0,
                    bnull,
                    &mut c,
                ))?;
            }
            return Ok(c);
        }
        let Some(cmp) = self.raw_cmp else {
            return Ok(0);
        };
        // SAFETY: `raw_cmp` and `raw_arg` were validated at creation; `a`/`b` are valid byte slices.
        Ok(unsafe { cmp(a.as_ptr(), a.len() as u32, ak0, b.as_ptr(), b.len() as u32, bk0, self.raw_arg) })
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

    pub(super) fn finish(&mut self) -> Result<(), SiftError> {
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
        let (tuple_ctx, cx) = (self.tuple_ctx, self.cx);
        self.tuple_ctx = ptr::null_mut();
        drop(self);
        // SAFETY: all Rust state referencing `cx` is dropped; `tuple_ctx` and `cx` are owned by this sort.
        unsafe {
            if !tuple_ctx.is_null() {
                sift_apc_bsort_tuple_free(tuple_ctx);
            }
            sift_apc_bsort_ctx_delete(cx);
        }
    }

    pub(super) unsafe fn put_slot(&mut self, slot: *mut HostSlot) -> Result<(), SiftError> {
        if self.bound == 0 {
            return Ok(());
        }
        let (mut k0, mut flags, mut mt, mut len) = (0u64, 0u32, ptr::null_mut(), 0u32);
        // SAFETY: caller provides a valid `slot`; `self.tuple_ctx` and `self.cx` are live.
        unsafe {
            host_result!(sift_tgv_bsort_put_slot_extract(
                self.tuple_ctx,
                self.cx.cast(),
                slot,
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

/// Owned handle to a `BlockSort` stored in its PostgreSQL memory context (used by `rank`).
#[derive(Debug)]
pub(super) struct OwnedBlockSort(*mut CSiftBlockSort);

impl OwnedBlockSort {
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn begin_tuple(
        parent: *mut sift_abi::PgNode,
        desc: *mut sift_abi::PgTupleDesc,
        attnos: &[i16],
        sortops: &[u32],
        collations: &[u32],
        nulls_first: &[bool],
        budget: u64,
        bound: i64,
        random_access: bool,
    ) -> Result<Self, SiftError> {
        let mut out = ptr::null_mut();
        // SAFETY: caller provides valid PG `parent` and `desc`; key slices share length `attnos.len()`.
        unsafe {
            host_result!(sift_rs_bsort_begin_tuple(
                parent,
                desc,
                attnos.len() as c_int,
                attnos.as_ptr(),
                sortops.as_ptr(),
                collations.as_ptr(),
                nulls_first.as_ptr(),
                budget,
                bound,
                random_access,
                &mut out,
            ))?;
        }
        Ok(Self(out))
    }

    #[inline]
    pub(super) fn as_ptr(&self) -> *mut CSiftBlockSort {
        self.0
    }

    pub(super) fn get_mut(&mut self) -> Result<&mut BlockSort, SiftError> {
        // SAFETY: `self` exclusively owns this live `BlockSort` until `end(self)`.
        unsafe { bsort_mut(self.0) }
    }

    pub(super) fn get(&self) -> Result<&BlockSort, SiftError> {
        // SAFETY: `self` owns this live `BlockSort` with no concurrent mutable access.
        unsafe { bsort_mut(self.0).map(|s| &*s) }
    }

    pub(super) fn end(self) {
        // SAFETY: `self` transfers ownership of the live `BlockSort`.
        unsafe { sift_bsort_end(self.0) };
    }
}

pub(super) unsafe fn bsort_mut<'a>(s: *mut CSiftBlockSort) -> Result<&'a mut BlockSort, SiftError> {
    // SAFETY: caller provides a live handle created by `own_block_sort` with no concurrent borrow.
    unsafe { PgOwned::<BlockSort>::from_opaque(s.cast()) }?
        .into_mut()
        .ok_or_else(|| SiftError::invariant("block sort already ended"))
}

unsafe fn alloc_common(
    parent: *mut sift_abi::PgNode,
    budget: u64,
    bound: i64,
    random_access: bool,
    parallel_safe: bool,
) -> Result<BlockSort, SiftError> {
    let (mut cx, mut run_rows) = (ptr::null_mut(), u32::MAX);
    // SAFETY: caller provides a valid parent memory context (or null for current).
    unsafe { host_result!(sift_apc_bsort_ctx_new(parent.cast(), &mut cx, &mut run_rows))? };
    Ok(BlockSort {
        cx,
        tuple_ctx: ptr::null_mut(),
        budget: bsort_clamp_budget(budget),
        run_rows,
        stats: CSiftBsStats::default(),
        bound,
        random_access,
        parallel_safe,
        is_tuple: false,
        finished: false,
        raw_cmp: None,
        raw_arg: ptr::null_mut(),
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
        first_key: BsFirstKey::default(),
    })
}

fn own_block_sort(bs: BlockSort) -> Result<*mut CSiftBlockSort, SiftError> {
    let cx = bs.cx;
    // SAFETY: `cx` is a freshly created live AllocSet context on the backend thread.
    unsafe {
        McxtRef::from_raw(cx).own(bs).map(|o| o.as_opaque().cast::<CSiftBlockSort>()).inspect_err(|_| {
            sift_apc_bsort_ctx_delete(cx);
        })
    }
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

#[derive(Debug)]
pub struct SiftRsBsortBeginRawArgs<'a> {
    pub parent: *mut sift_abi::PgNode,
    pub budget: u64,
    pub bound: i64,
    pub random_access: bool,
    pub parallel_safe: bool,
    pub cmp: Option<SiftBsRawCmp>,
    pub cmp_arg: *mut sift_abi::PgNode,
    pub out: &'a mut *mut CSiftBlockSort,
}

pub unsafe fn sift_rs_bsort_begin_raw(
    SiftRsBsortBeginRawArgs { parent, budget, bound, random_access, parallel_safe, cmp, cmp_arg, out }: SiftRsBsortBeginRawArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: the caller supplies a live parent context and comparator.
    unsafe {
        let mut bs = alloc_common(parent, budget, bound, random_access, parallel_safe)?;
        bs.raw_cmp = cmp;
        bs.raw_arg = cmp_arg.cast();
        *out = own_block_sort(bs)?;
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_bsort_begin_tuple(
    parent: *mut sift_abi::PgNode,
    desc: *mut sift_abi::PgTupleDesc,
    nkeys: c_int,
    attnos: *const i16,
    sortops: *const u32,
    collations: *const u32,
    nulls_first: *const bool,
    budget: u64,
    bound: i64,
    random_access: bool,
    out: *mut *mut CSiftBlockSort,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `parent`, `desc`, key arrays of length `nkeys`, and writable `out`.
    unsafe {
        let mut bs = match alloc_common(parent, budget, bound, random_access, false) {
            Ok(bs) => bs,
            Err(e) => return write_error(err, &e),
        };
        bs.is_tuple = true;
        let st = sift_bsort_tuple_init(
            bs.cx,
            desc,
            nkeys,
            attnos,
            sortops,
            collations,
            nulls_first,
            &raw mut bs.tuple_ctx,
            &mut bs.first_key,
            err,
        );
        if st != SiftStatus::Ok {
            let cx = bs.cx;
            drop(bs);
            sift_apc_bsort_ctx_delete(cx);
            return st;
        }
        match own_block_sort(bs) {
            Ok(s) => {
                *out = s;
                SiftStatus::Ok
            }
            Err(e) => write_error(err, &e),
        }
    }
}

pub unsafe fn sift_rs_bsort_put_raw(
    s: *mut CSiftBlockSort,
    k0: u64,
    data: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let masked = len & BSORT_LEN_MASK;
    // SAFETY: caller provides a live `s`, `data` valid for `masked` bytes, and `err`.
    unsafe {
        match bsort_mut(s).and_then(|sr| sr.append_row(k0, masked, opt_slice(data, masked as usize))) {
            Ok(()) => SiftStatus::Ok,
            Err(e) => write_error(err, &e),
        }
    }
}

pub unsafe fn sift_rs_bsort_put_bytes(
    s: *mut CSiftBlockSort,
    data: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides `data` valid for `len` bytes and a live `s`.
    unsafe {
        let k0 = bsort_bytes_prefix_k0(opt_slice(data, len as usize));
        sift_rs_bsort_put_raw(s, k0, data, len, err)
    }
}

pub unsafe fn sift_rs_bsort_put_slot(s: *mut CSiftBlockSort, slot: *mut HostSlot, err: &mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller provides a live `s` and valid `slot`.
    unsafe {
        match bsort_mut(s).and_then(|sr| sr.put_slot(slot)) {
            Ok(()) => SiftStatus::Ok,
            Err(e) => write_error(err, &e),
        }
    }
}

pub unsafe fn sift_rs_bsort_finish(s: *mut CSiftBlockSort, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller provides a live `s` and `err`.
    unsafe {
        match bsort_mut(s).and_then(BlockSort::finish) {
            Ok(()) => SiftStatus::Ok,
            Err(e) => write_error(err, &e),
        }
    }
}

pub(crate) unsafe fn bsort_begin_raw_impl(
    parent: *mut sift_abi::HostMemCtx,
    budget: u64,
    bound: i64,
    random_access: bool,
    parallel_safe: bool,
    cmp: Option<SiftBsRawCmp>,
    cmp_arg: *mut c_void,
) -> Result<*mut CSiftBlockSort, SiftError> {
    // SAFETY: caller provides live `parent` and valid `cmp`/`cmp_arg`.
    let mut bs = unsafe { alloc_common(parent.cast(), budget, bound, random_access, parallel_safe)? };
    bs.raw_cmp = cmp;
    bs.raw_arg = cmp_arg;
    own_block_sort(bs)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bsort_begin_tuple_impl(
    parent: *mut sift_abi::HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    nkeys: c_int,
    attnos: *const i16,
    sortops: *const u32,
    collations: *const u32,
    nulls_first: *const bool,
    budget: u64,
    bound: i64,
    random_access: bool,
) -> Result<*mut CSiftBlockSort, SiftError> {
    // SAFETY: caller provides live `parent`, `desc`, and key arrays of length `nkeys`.
    unsafe {
        let mut bs = alloc_common(parent.cast(), budget, bound, random_access, false)?;
        bs.is_tuple = true;
        if let Err(e) = host_result!(sift_bsort_tuple_init(
            bs.cx,
            desc,
            nkeys,
            attnos,
            sortops,
            collations,
            nulls_first,
            &raw mut bs.tuple_ctx,
            &mut bs.first_key,
        )) {
            let cx = bs.cx;
            drop(bs);
            sift_apc_bsort_ctx_delete(cx);
            return Err(e);
        }
        own_block_sort(bs)
    }
}

pub(crate) unsafe fn bsort_put_raw_impl(
    s: *mut CSiftBlockSort,
    k0: u64,
    data: *const u8,
    len: u32,
) -> Result<(), SiftError> {
    let masked = len & BSORT_LEN_MASK;
    // SAFETY: caller provides live `s` and `data` valid for `masked` bytes.
    unsafe { bsort_mut(s)?.append_row(k0, masked, opt_slice(data, masked as usize)) }
}

pub(crate) unsafe fn bsort_put_slot_impl(s: *mut CSiftBlockSort, slot: *mut HostSlot) -> Result<(), SiftError> {
    // SAFETY: caller provides live `s` and valid `slot`.
    unsafe { bsort_mut(s)?.put_slot(slot) }
}

pub(crate) unsafe fn bsort_finish_impl(s: *mut CSiftBlockSort) -> Result<(), SiftError> {
    // SAFETY: caller provides live `s`.
    unsafe { bsort_mut(s) }?.finish()
}

pub unsafe extern "C" fn sift_bsort_end(s: *mut CSiftBlockSort) {
    if s.is_null() {
        return;
    }
    // SAFETY: caller transfers ownership of the handle created by `own_block_sort`.
    if let Ok(owned) = unsafe { PgOwned::<BlockSort>::from_opaque(s.cast()) }
        && let Some(bs) = owned.take()
    {
        bs.end();
    }
}

pub unsafe extern "C" fn sift_bsort_spilled(s: *const CSiftBlockSort) -> bool {
    // SAFETY: caller provides a live handle with no concurrent borrow.
    unsafe { bsort_mut(s.cast_mut()) }.is_ok_and(|sr| sr.spilled())
}

pub unsafe extern "C" fn sift_bsort_nrows(s: *const CSiftBlockSort) -> u64 {
    // SAFETY: caller provides a live handle with no concurrent borrow.
    unsafe { bsort_mut(s.cast_mut()) }.map_or(0, |sr| sr.total_rows)
}

pub unsafe extern "C" fn sift_bsort_spilled_bytes(s: *const CSiftBlockSort) -> u64 {
    // SAFETY: caller provides a live handle with no concurrent borrow.
    unsafe { bsort_mut(s.cast_mut()) }.map_or(0, |sr| sr.spilled_bytes)
}

pub unsafe fn sift_bsort_set_bound(s: *mut CSiftBlockSort, bound: i64) {
    // SAFETY: caller provides a live handle with no concurrent borrow.
    if let Ok(sr) = unsafe { bsort_mut(s) } {
        sr.bound = bound;
    }
}

pub unsafe fn sift_bsort_stats(s: *const CSiftBlockSort) -> *const CSiftBsStats {
    // SAFETY: caller provides a live handle with no concurrent borrow.
    unsafe { bsort_mut(s.cast_mut()) }.map_or(ptr::null(), |sr| ptr::from_ref(&sr.stats))
}
