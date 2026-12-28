use super::bsort_merge::{
    bsort_heap_free_runs, bsort_merge_runs, bsort_spill_current_run, bsort_tape_close,
    bsort_try_prune_bound,
};
use super::bsort_sort::bsort_sort_in_memory;
pub use crate::abi::consts::SIFT_PAR_MAX_THREADS;
use crate::c::sift_host_buffile_close;
use crate::hooks::check_status;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_core::st_try;
use sift_planner::sort_layout::{
    BSORT_EXACT_BLOCK, BSORT_INIT_ARENA, BSORT_INIT_ENTRIES, BSORT_K0_NULL_FLAG, BSORT_LEN_MASK,
    BSORT_TAPE_BYTES, bsort_bytes_cmp_slices, bsort_bytes_prefix_k0, bsort_clamp_budget, maxalign,
};
pub const BSORT_PHASE_GROW_RUN_BUFFER: u32 = 0;
pub const BSORT_PHASE_RUN_ROOM: u32 = 1;
pub const BSORT_PHASE_FINISH_RUN: u32 = 2;
pub const BSORT_PHASE_WRITE_RUN_RECORD: u32 = 3;
pub const BSORT_PHASE_SPILL_CURRENT_RUN: u32 = 4;
pub const BSORT_PHASE_ROW_BUFFER: u32 = 5;
pub const BSORT_PHASE_HEAP_INIT_RUNS: u32 = 6;
pub const BSORT_PHASE_MERGE_GROUP: u32 = 7;
pub const BSORT_PHASE_MATERIALIZE_RANDOM: u32 = 8;
pub const BSORT_PHASE_MERGE_RUNS: u32 = 9;
pub const BSORT_PHASE_READ_RANDOM_ROW: u32 = 10;
pub use sift_pg_agg_exec::shared::plan::order_bsort::{
    BsEntry, BsMergeRun, BsRandPos, BsRun, BsTape, CSiftBsStats, SiftBsRawCmp,
};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BsRandHdr {
    pub prev_fileno: i32,
    pub len: u32,
    pub prev_offset: i64,
}
pub use crate::plan::order::host::{
    SiftApcBsortPutSlotExtractArgs, sift_apc_bsort_alloc, sift_apc_bsort_buffile_create,
    sift_apc_bsort_buffile_tell, sift_apc_bsort_clear_slot, sift_apc_bsort_ctx_delete,
    sift_apc_bsort_ctx_mem, sift_apc_bsort_ctx_new, sift_apc_bsort_par_run, sift_apc_bsort_pfree,
    sift_apc_bsort_phase_visit, sift_apc_bsort_put_slot_extract, sift_apc_bsort_store_slot,
    sift_apc_bsort_tuple_free, sift_bsort_tuple_init,
};
pub use sift_pg_agg_exec::shared::plan::order_bsort::CSiftBlockSort;
#[inline]
pub unsafe fn bsort_memory(s: &mut CSiftBlockSort) -> u64 {
    let used = unsafe { sift_apc_bsort_ctx_mem(s.cx) };
    if used > s.stats.peak_bytes {
        s.stats.peak_bytes = used;
    }
    used
}
#[inline]
pub unsafe fn bsort_fits(s: &mut CSiftBlockSort, extra: u64) -> bool {
    let tape = if s.tape.data.is_null() {
        BSORT_TAPE_BYTES
    } else {
        0
    };
    let used = unsafe { bsort_memory(s) };
    used.saturating_add(extra)
        .saturating_add(tape)
        .saturating_add(BSORT_EXACT_BLOCK)
        <= s.budget
}
#[inline]
pub unsafe fn bsort_alloc_in_cx(
    s: &mut CSiftBlockSort,
    bytes: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    unsafe {
        let mut out = ptr::null_mut();
        check_status(sift_apc_bsort_alloc(s.cx, bytes, zero, &mut out, err))?;
        let _ = bsort_memory(s);
        Ok(out.cast::<u8>())
    }
}
#[derive(Debug)]
pub struct BsortCompareRowsArgs<'a0> {
    pub s: &'a0 mut CSiftBlockSort,
    pub a: *const u8,
    pub alen_flags: u32,
    pub ak0: u64,
    pub b: *const u8,
    pub blen_flags: u32,
    pub bk0: u64,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn bsort_compare_rows(
    BsortCompareRowsArgs {
        s,
        a,
        alen_flags,
        ak0,
        b,
        blen_flags,
        bk0,
        err,
    }: BsortCompareRowsArgs<'_>,
) -> Result<i32, SiftStatus> {
    unsafe {
        if s.is_tuple {
            let key = &s.first_key;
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
            check_status(sift_pg_agg_abi::externs::sift_tgv_bsort_tuple_cmp(
                s.tuple_ctx,
                a,
                ak0,
                anull,
                b,
                bk0,
                bnull,
                &mut c,
                err,
            ))?;
            return Ok(c);
        }
        let Some(cmp) = s.raw_cmp else {
            return Ok(0);
        };
        let c = cmp(
            a,
            alen_flags & BSORT_LEN_MASK,
            ak0,
            b,
            blen_flags & BSORT_LEN_MASK,
            bk0,
            s.raw_arg,
        );
        Ok(c)
    }
}
unsafe fn grow_run_buffer(
    s: &mut CSiftBlockSort,
    old: *mut u8,
    used: usize,
    bytes: usize,
    err: &mut SiftErrBuf,
) -> Result<*mut u8, SiftStatus> {
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_GROW_RUN_BUFFER);
        let buf = bsort_alloc_in_cx(s, bytes, false, err)?;
        if !old.is_null() {
            if used > 0 {
                ptr::copy_nonoverlapping(old, buf, used);
            }
            sift_apc_bsort_pfree(old.cast());
        }
        Ok(buf)
    }
}
unsafe fn run_room(
    s: &mut CSiftBlockSort,
    aligned: u64,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_RUN_ROOM);
        if s.nrows > 0 && s.nrows >= u64::from(s.run_rows) {
            bsort_spill_current_run(s, err)?;
        }
        let (entries, arena) = loop {
            let (mut extra, mut entries, mut arena) = (0u64, s.entries_cap, s.arena_cap);
            if s.nrows == entries {
                entries = if entries != 0 {
                    entries.saturating_mul(2)
                } else {
                    BSORT_INIT_ENTRIES
                };
                extra = extra.saturating_add(entries.saturating_mul(size_of::<BsEntry>() as u64));
            }
            if s.arena_used.saturating_add(aligned) > arena {
                let grown = if s.nrows != 0 {
                    arena.saturating_mul(2)
                } else {
                    BSORT_INIT_ARENA
                };
                arena = s.arena_used.saturating_add(aligned).max(grown);
                extra = extra.saturating_add(arena);
            }
            if extra == 0 {
                return Ok(());
            }
            if s.nrows == 0 || bsort_fits(s, extra) {
                break (entries, arena);
            }
            if !bsort_try_prune_bound(s, err)? {
                bsort_spill_current_run(s, err)?;
            }
        };
        if entries != s.entries_cap {
            let next = grow_run_buffer(
                s,
                s.entries.cast::<u8>(),
                (s.nrows as usize).saturating_mul(size_of::<BsEntry>()),
                (entries as usize).saturating_mul(size_of::<BsEntry>()),
                err,
            )?;
            s.entries = next.cast::<BsEntry>();
            s.entries_cap = entries;
        }
        if arena != s.arena_cap {
            if s.nrows == 0 && !s.arena.is_null() {
                sift_apc_bsort_pfree(s.arena.cast());
                s.arena = ptr::null_mut();
            }
            s.arena = grow_run_buffer(s, s.arena, s.arena_used as usize, arena as usize, err)?;
            s.arena_cap = arena;
        }
        Ok(())
    }
}
pub unsafe fn bsort_append_row(
    s: &mut CSiftBlockSort,
    k0: u64,
    len_flags: u32,
    data: *const u8,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let len = len_flags & BSORT_LEN_MASK;
        let aligned = maxalign(u64::from(len));
        if s.bound == 0 {
            return Ok(());
        }
        run_room(s, aligned, err)?;
        if len > 0 {
            ptr::copy_nonoverlapping(data, s.arena.add(s.arena_used as usize), len as usize);
        }
        *s.entries.add(s.nrows as usize) = BsEntry {
            k0,
            off: s.arena_used,
            len_flags,
            pad: 0,
        };
        s.nrows += 1;
        s.arena_used += aligned;
        if aligned as u32 > s.row_bytes {
            s.row_bytes = aligned as u32;
        }
        s.total_rows += 1;
        Ok(())
    }
}
unsafe fn bsort_alloc_common(
    parent: *mut sift_abi::PgNode,
    budget: u64,
    bound: i64,
    random_access: bool,
    parallel_safe: bool,
    err: &mut SiftErrBuf,
) -> Result<*mut CSiftBlockSort, SiftStatus> {
    unsafe {
        let mut cx = ptr::null_mut();
        let mut run_rows: u32 = u32::MAX;
        check_status(sift_apc_bsort_ctx_new(
            parent.cast(),
            &mut cx,
            &mut run_rows,
            err,
        ))?;
        let mut raw = ptr::null_mut();
        let st2 = sift_apc_bsort_alloc(cx, size_of::<CSiftBlockSort>(), true, &mut raw, err);
        if st2 != SiftStatus::Ok {
            sift_apc_bsort_ctx_delete(cx);
            return Err(st2);
        }
        let s = raw.cast::<CSiftBlockSort>();
        let sr = &mut *s;
        sr.cx = cx;
        sr.budget = bsort_clamp_budget(budget);
        sr.run_rows = run_rows;
        sr.bound = bound;
        sr.random_access = random_access;
        sr.parallel_safe = parallel_safe;
        Ok(s)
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
    let (sa, sb) = unsafe {
        (
            crate::guard::opt_slice(a, alen as usize),
            crate::guard::opt_slice(b, blen as usize),
        )
    };
    bsort_bytes_cmp_slices(sa, ak0, sb, bk0)
}
#[derive(Debug)]
pub struct SiftRsBsortBeginRawArgs {
    pub parent: *mut sift_abi::PgNode,
    pub budget: u64,
    pub bound: i64,
    pub random_access: bool,
    pub parallel_safe: bool,
    pub cmp: Option<SiftBsRawCmp>,
    pub cmp_arg: *mut sift_abi::PgNode,
    pub out: *mut *mut CSiftBlockSort,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_bsort_begin_raw(
    SiftRsBsortBeginRawArgs {
        parent,
        budget,
        bound,
        random_access,
        parallel_safe,
        cmp,
        cmp_arg,
        out,
        err,
    }: SiftRsBsortBeginRawArgs,
) -> SiftStatus {
    unsafe {
        match bsort_alloc_common(
            parent,
            budget,
            bound,
            random_access,
            parallel_safe,
            &mut *err,
        ) {
            Ok(s) => {
                let sr = &mut *s;
                sr.is_tuple = false;
                sr.raw_cmp = cmp;
                sr.raw_arg = cmp_arg.cast();
                *out = s;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
#[derive(Debug)]
pub struct SiftRsBsortBeginTupleArgs<'a0> {
    pub parent: *mut sift_abi::PgNode,
    pub desc: *mut sift_abi::PgTupleDesc,
    pub nkeys: c_int,
    pub attnos: *const i16,
    pub sortops: *const u32,
    pub collations: *const u32,
    pub nulls_first: *const bool,
    pub budget: u64,
    pub bound: i64,
    pub random_access: bool,
    pub out: *mut *mut CSiftBlockSort,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_bsort_begin_tuple(
    SiftRsBsortBeginTupleArgs {
        parent,
        desc,
        nkeys,
        attnos,
        sortops,
        collations,
        nulls_first,
        budget,
        bound,
        random_access,
        out,
        err,
    }: SiftRsBsortBeginTupleArgs<'_>,
) -> SiftStatus {
    unsafe {
        let s = match bsort_alloc_common(parent, budget, bound, random_access, false, err) {
            Ok(p) => p,
            Err(st) => return st,
        };
        let sr = &mut *s;
        sr.is_tuple = true;
        let st = sift_bsort_tuple_init(
            sr.cx,
            desc,
            nkeys,
            attnos,
            sortops,
            collations,
            nulls_first,
            &raw mut sr.tuple_ctx,
            &mut sr.first_key,
            err,
        );
        if st != SiftStatus::Ok {
            sift_apc_bsort_ctx_delete(sr.cx);
            return st;
        }
        *out = s;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_bsort_set_bound(s: *mut CSiftBlockSort, bound: i64) {
    unsafe { (*s).bound = bound };
}
pub unsafe fn sift_rs_bsort_put_raw(
    s: *mut CSiftBlockSort,
    k0: u64,
    data: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sr = &mut *s;
        match bsort_append_row(sr, k0, len & BSORT_LEN_MASK, data, &mut *err) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}
pub unsafe fn sift_rs_bsort_put_bytes(
    s: *mut CSiftBlockSort,
    data: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let bytes = crate::guard::opt_slice(data, len as usize);
        let k0 = bsort_bytes_prefix_k0(bytes);
        sift_rs_bsort_put_raw(s, k0, data, len, err)
    }
}
pub unsafe fn sift_rs_bsort_put_slot(
    s: *mut CSiftBlockSort,
    slot: *mut sift_abi::HostSlot,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sr = &mut *s;
        if sr.bound == 0 {
            return SiftStatus::Ok;
        }
        let (mut k0, mut flags, mut mt, mut len) = (0u64, 0u32, ptr::null_mut(), 0u32);
        st_try!(sift_apc_bsort_put_slot_extract(
            SiftApcBsortPutSlotExtractArgs {
                tuple_ctx: sr.tuple_ctx,
                cx: sr.cx,
                slot,
                k0_out: &mut k0,
                flags_out: &mut flags,
                mt_out: &mut mt,
                len_out: &mut len,
                err
            }
        ));
        let res = bsort_append_row(sr, k0, (len & BSORT_LEN_MASK) | flags, mt, err);
        sift_apc_bsort_pfree(mt.cast());
        match res {
            Ok(()) => SiftStatus::Ok,
            Err(e) => e,
        }
    }
}
pub unsafe fn sift_rs_bsort_finish(s: *mut CSiftBlockSort, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let sr = &mut *s;
        if sr.finished {
            return SiftStatus::Ok;
        }
        sr.finished = true;
        sr.emitted = 0;
        sr.rpos = BsRandPos::default();
        sr.rmark = BsRandPos::default();
        if sr.bound == 0 {
            sr.nrows = 0;
            sr.total_rows = 0;
            return SiftStatus::Ok;
        }
        if sr.tape.nruns == 0 {
            if let Err(st) = bsort_sort_in_memory(sr, err) {
                return st;
            }
            if sr.bound > 0 && sr.nrows > (sr.bound as u64) {
                sr.nrows = sr.bound as u64;
            }
            sr.total_rows = sr.nrows;
            return SiftStatus::Ok;
        }
        if sr.nrows > 0 {
            if let Err(st) = bsort_spill_current_run(sr, &mut *err) {
                return st;
            }
        }
        sr.stats.initial_runs = sr.tape.nruns;
        sr.stats.run_bytes = sr.spilled_bytes;
        sr.stats.budget = sr.budget;
        let _ = bsort_memory(sr);
        if !sr.entries.is_null() {
            sift_apc_bsort_pfree(sr.entries.cast());
            sr.entries = ptr::null_mut();
            sr.entries_cap = 0;
        }
        if !sr.arena.is_null() {
            sift_apc_bsort_pfree(sr.arena.cast());
            sr.arena = ptr::null_mut();
            sr.arena_cap = 0;
            sr.arena_used = 0;
        }
        match bsort_merge_runs(sr, &mut *err) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}
pub unsafe extern "C" fn sift_bsort_end(s: *mut CSiftBlockSort) {
    unsafe {
        if s.is_null() {
            return;
        }
        let sr = &mut *s;
        bsort_heap_free_runs(sr);
        if !sr.tape.data.is_null() {
            bsort_tape_close(&mut sr.tape);
        }
        if !sr.rand_file.is_null() {
            sift_host_buffile_close(sr.rand_file);
        }
        if !sr.tuple_ctx.is_null() {
            sift_apc_bsort_tuple_free(sr.tuple_ctx);
        }
        let cx = sr.cx;
        sift_apc_bsort_ctx_delete(cx);
    }
}
pub unsafe fn sift_bsort_stats(s: *const CSiftBlockSort) -> *const CSiftBsStats {
    unsafe { ptr::addr_of!((*s).stats) }
}
pub unsafe extern "C" fn sift_bsort_spilled(s: *const CSiftBlockSort) -> bool {
    unsafe { (*s).tape.nruns > 0 }
}
pub unsafe extern "C" fn sift_bsort_nrows(s: *const CSiftBlockSort) -> u64 {
    unsafe { (*s).total_rows }
}
pub unsafe extern "C" fn sift_bsort_spilled_bytes(s: *const CSiftBlockSort) -> u64 {
    unsafe { (*s).spilled_bytes }
}
