//! Opaque handle wrappers and helper C-ABI exports moved from
//! `src/host_pg/agg_exec_leaf_api.c`, `agg_exec_leaf_ast.c`, and `agg_exec_leaf_two.c`:
//! `SiftParWords`, `SiftAggGSink`, `SiftWinCarry`, `SiftWinx`, `SiftSpillSet`
//! (except `ErrorContextCallback` put/get), `SiftTextArena`, and `sift_agg_derive_*`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::consts::SIFT_PAR_MAX_THREADS;
use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec};
use crate::agg_pwt_ffi::pg_leaves::{
    c_try, ereport_err, invariant_check, mcxt_alloc, mcxt_alloc_aligned, mcxt_alloc0,
    mcxt_create_small, mcxt_switch, pwt_pg_entry,
};
use crate::agg_pwt_ffi::pg_sys::{MemoryContextReset, pfree, repalloc};
use crate::agg_pwt_ffi::sift_externs::{sift_rs_own, sift_rs_owned_drop};
use crate::agg1_exec_ffi::par_group::CSiftRadixOut;
use crate::agg1_exec_ffi::par_gsink::{
    sift_rs_gsink_emit, sift_rs_gsink_parse_next, sift_rs_gsink_records,
};
use crate::agg1_exec_ffi::par_wordsink::{
    sift_rs_par_words_drop, sift_rs_par_words_halted, sift_rs_par_words_new, sift_rs_par_words_out,
    sift_rs_par_words_refused, sift_rs_par_words_reset, sift_rs_par_words_sink,
};
use crate::agg1_exec_ffi::spill_set::{
    sift_rs_spill_create, sift_rs_spill_drop, sift_rs_spill_drop_mem, sift_rs_spill_drop_part,
    sift_rs_spill_nparts_of, sift_rs_spill_part_bytes, sift_rs_spill_part_records,
    sift_rs_spill_rewind, sift_rs_spill_total_bytes,
};
use crate::agg1_exec_ffi::win_carry::{
    CSiftAggBatch, CSiftWinCarrySpec, sift_rs_win_carry_create, sift_rs_win_carry_drop,
    sift_rs_win_carry_put, sift_rs_win_carry_take, sift_rs_win_carry_type_ok,
};
use crate::agg1_exec_ffi::win_datebin::{
    CSiftWinxBatch, CSiftWinxSpec, CSiftWinxStats, CSiftWinxVal,
};
use crate::agg1_exec_ffi::win_winx_ffi::{
    sift_rs_winx_batch_ptr, sift_rs_winx_create, sift_rs_winx_drop, sift_rs_winx_drop_mem,
    sift_rs_winx_set_eof, sift_rs_winx_stats, sift_rs_winx_step,
};
use crate::core_runtime::shm_par::{sift_radix_init, sift_radix_scan};
use crate::flip5_agg_exec::par_group_key::{CSiftParGroupRow, CSiftParGroupSpec};
use crate::guard::host_try;
use crate::pg::externs::IsTransactionState;
use crate::sys::runtime::arena::{SIFT_ARENA_ALIGN, sift_arena_create};

unsafe extern "C" {
    static proc_exit_inprogress: bool;
    fn ProcessInterrupts();
    static InterruptPending: i32;
}

#[inline]
unsafe fn check_interrupts() -> Result<(), SiftError> {
    // SAFETY: reads PG's volatile interrupt flag and invokes `ProcessInterrupts` under `c_try`.
    unsafe {
        if core::ptr::read_volatile(&raw const InterruptPending) != 0 {
            c_try(|| ProcessInterrupts())?;
        }
    }
    Ok(())
}

/* ---- SiftSpillSet (layout shared with C `sift_spill_put`/`sift_spill_get`) ---- */

#[repr(C)]
pub struct CSiftSpillSet {
    pub cx: *mut HostMemCtx,
    pub own: *mut c_void,
    pub rs: *mut c_void,
}

unsafe extern "C" fn spill_drop_cb(p: *mut c_void) {
    unsafe {
        if IsTransactionState() && !proc_exit_inprogress {
            sift_rs_spill_drop(p);
        } else {
            sift_rs_spill_drop_mem(p);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spill_create(cx: *mut HostMemCtx, nparts: u32) -> *mut CSiftSpillSet {
    unsafe {
        pwt_pg_entry(|| {
            invariant_check(
                nparts >= 2 && (nparts & (nparts - 1)) == 0,
                "spill: partition count is no power of two",
            )?;
            let s = mcxt_alloc0(cx, size_of::<CSiftSpillSet>())?.cast::<CSiftSpillSet>();
            (*s).cx = cx;
            (*s).rs = sift_rs_spill_create(cx, nparts);
            (*s).own = c_try(|| sift_rs_own(cx, (*s).rs, spill_drop_cb))?;
            Ok(s)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spill_nparts_of(s: *const CSiftSpillSet) -> u32 {
    unsafe { sift_rs_spill_nparts_of((*s).rs) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spill_part_records(s: *const CSiftSpillSet, part: u32) -> u64 {
    unsafe { sift_rs_spill_part_records((*s).rs, part) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spill_part_bytes(s: *const CSiftSpillSet, part: u32) -> u64 {
    unsafe { sift_rs_spill_part_bytes((*s).rs, part) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spill_total_bytes(s: *const CSiftSpillSet) -> u64 {
    unsafe { sift_rs_spill_total_bytes((*s).rs) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spill_drop(s: *mut CSiftSpillSet, part: u32) {
    unsafe { sift_rs_spill_drop_part((*s).rs, part) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spill_rewind(s: *mut CSiftSpillSet, part: u32) {
    unsafe {
        let old = mcxt_switch((*s).cx);
        let st = host_try(|eb| sift_rs_spill_rewind((*s).rs, part, eb));
        mcxt_switch(old);
        if let Err(e) = st {
            pwt_pg_entry::<()>(|| Err(e));
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spill_free(s: *mut CSiftSpillSet) {
    unsafe {
        pwt_pg_entry(|| {
            c_try(|| {
                sift_rs_owned_drop((*s).own);
                pfree(s.cast());
            })
        });
    }
}

/* ---- SiftWinCarry ---- */

#[repr(C)]
pub struct CSiftWinCarry {
    pub own: *mut c_void,
    pub rs: *mut c_void,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_win_carry_put(c: *mut CSiftWinCarry, b: *const CSiftAggBatch) {
    unsafe { sift_rs_win_carry_put((*c).rs, b) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_win_carry_take(
    c: *mut CSiftWinCarry,
    tag: u64,
    v: *mut u64,
    n: *mut bool,
) -> bool {
    unsafe { sift_rs_win_carry_take((*c).rs, tag, v.cast(), n) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_win_carry_free(c: *mut CSiftWinCarry) {
    unsafe {
        pwt_pg_entry(|| {
            c_try(|| {
                sift_rs_owned_drop((*c).own);
                pfree(c.cast());
            })
        });
    }
}

/* ---- SiftWinx ---- */

type WinxNextFn = unsafe extern "C" fn(*mut c_void, *mut CSiftWinxBatch) -> bool;
type WinxEmitFn = unsafe extern "C" fn(*mut c_void, u64, *const CSiftWinxVal);

#[repr(C)]
pub struct CSiftWinx {
    own: *mut c_void,
    rs: *mut c_void,
    next: Option<WinxNextFn>,
    src: *mut c_void,
    emit: Option<WinxEmitFn>,
    emit_arg: *mut c_void,
}

unsafe extern "C" fn winx_drop_cb(p: *mut c_void) {
    unsafe {
        if IsTransactionState() && !proc_exit_inprogress {
            sift_rs_winx_drop(p);
        } else {
            sift_rs_winx_drop_mem(p);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_winx_create(
    cx: *mut HostMemCtx,
    spec: *const CSiftWinxSpec,
    next: Option<WinxNextFn>,
    src: *mut c_void,
    emit: Option<WinxEmitFn>,
    emit_arg: *mut c_void,
) -> *mut CSiftWinx {
    unsafe {
        pwt_pg_entry(|| {
            let w = mcxt_alloc0(cx, size_of::<CSiftWinx>())?.cast::<CSiftWinx>();
            let mut rs = ptr::null_mut();
            host_try(|eb| sift_rs_winx_create(spec, &raw mut rs, eb))?;
            (*w).rs = rs;
            (*w).own = c_try(|| sift_rs_own(cx, rs, winx_drop_cb))?;
            (*w).next = next;
            (*w).src = src;
            (*w).emit = emit;
            (*w).emit_arg = emit_arg;
            Ok(w)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_winx_step(w: *mut CSiftWinx) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            loop {
                let mut eb = SiftErrBuf::zeroed();
                let mut tag = 0u64;
                let mut res: *const CSiftWinxVal = ptr::null();
                let rc = sift_rs_winx_step((*w).rs, &raw mut tag, &raw mut res, &raw mut eb);
                if rc == 1 {
                    if let Some(emit) = (*w).emit {
                        c_try(|| emit((*w).emit_arg, tag, res))?;
                    }
                    return Ok(true);
                }
                if rc == 0 {
                    return Ok(false);
                }
                if rc == 2 {
                    let b = sift_rs_winx_batch_ptr((*w).rs);
                    check_interrupts()?;
                    let got = if let Some(next) = (*w).next {
                        c_try(|| next((*w).src, b))?
                    } else {
                        false
                    };
                    if !got {
                        sift_rs_winx_set_eof((*w).rs);
                    }
                    continue;
                }
                if rc == 3 {
                    check_interrupts()?;
                    continue;
                }
                let msg = if eb.msg[0] != 0 {
                    core::ffi::CStr::from_ptr(eb.msg.as_ptr().cast())
                        .to_str()
                        .unwrap_or("window execution error")
                } else {
                    "window execution error"
                };
                return Err(ereport_err(3, msg, None, None));
            }
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_winx_stats(w: *const CSiftWinx) -> *const CSiftWinxStats {
    unsafe { sift_rs_winx_stats((*w).rs) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_winx_free(w: *mut CSiftWinx) {
    unsafe {
        pwt_pg_entry(|| {
            c_try(|| {
                sift_rs_owned_drop((*w).own);
                pfree(w.cast());
            })
        });
    }
}

/* ---- SiftParWords ---- */

#[repr(C)]
pub struct CSiftParWords {
    own: *mut c_void,
    rs: *mut c_void,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_words_new(
    cx: *mut HostMemCtx,
    sh: *const c_void,
    cap: u32,
) -> *mut CSiftParWords {
    unsafe {
        pwt_pg_entry(|| {
            let w = mcxt_alloc0(cx, size_of::<CSiftParWords>())?.cast::<CSiftParWords>();
            (*w).rs = sift_rs_par_words_new(sh, cap);
            (*w).own = c_try(|| sift_rs_own(cx, (*w).rs, sift_rs_par_words_drop))?;
            Ok(w)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_words_reset(w: *mut CSiftParWords) {
    unsafe { sift_rs_par_words_reset((*w).rs) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_words_sink(
    arg: *mut c_void,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
) {
    unsafe { sift_rs_par_words_sink((*arg.cast::<CSiftParWords>()).rs, bs, kv, av) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_words_halted(w: *const CSiftParWords) -> bool {
    unsafe { sift_rs_par_words_halted((*w).rs) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_words_refused(w: *const CSiftParWords, err: *mut c_void) -> bool {
    unsafe { sift_rs_par_words_refused((*w).rs, err) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_words_out(w: *const CSiftParWords, out: *mut c_void) {
    unsafe { sift_rs_par_words_out((*w).rs, out) };
}

/* ---- SiftAggGSink ---- */

#[repr(C)]
struct GSinkStream {
    arena: *mut c_void,
    out: CSiftRadixOut,
}

#[repr(C)]
pub struct CSiftAggGSink {
    gs: CSiftParGroupSpec,
    nthreads: c_int,
    full: AtomicBool,
    s: [*mut GSinkStream; SIFT_PAR_MAX_THREADS],
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_gsink_new(
    cx: *mut HostMemCtx,
    gs: *const CSiftParGroupSpec,
    nthreads: c_int,
    bytes: usize,
) -> *mut CSiftAggGSink {
    unsafe {
        pwt_pg_entry(|| {
            let k = mcxt_alloc0(cx, size_of::<CSiftAggGSink>())?.cast::<CSiftAggGSink>();
            (*k).gs = *gs;
            (*k).nthreads = nthreads;
            (*k).full.store(false, Ordering::Relaxed);
            for t in 0..(nthreads as usize) {
                let st = mcxt_alloc_aligned(cx, size_of::<GSinkStream>(), SIFT_ARENA_ALIGN, false)?
                    .cast::<GSinkStream>();
                (*st).arena = c_try(|| sift_arena_create(cx.cast(), bytes))?.cast();
                sift_radix_init((&raw mut (*st).out).cast(), (*st).arena.cast());
                (*k).s[t] = st;
            }
            Ok(k)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_gsink_emit(
    k: *mut CSiftAggGSink,
    worker: c_int,
    row: *const c_void,
) {
    unsafe {
        let st = (*k).s[worker as usize];
        sift_rs_gsink_emit(
            &raw const (*k).gs,
            (&raw mut (*st).out).cast(),
            &raw const (*k).full,
            row,
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_gsink_full(k: *const CSiftAggGSink) -> bool {
    unsafe { (*k).full.load(Ordering::Relaxed) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_gsink_records(k: *const CSiftAggGSink) -> u64 {
    unsafe {
        let mut outs = [ptr::null::<c_void>(); SIFT_PAR_MAX_THREADS];
        for t in 0..((*k).nthreads as usize) {
            outs[t] = (&raw const (*(*k).s[t]).out).cast();
        }
        sift_rs_gsink_records(outs.as_ptr(), (*k).nthreads)
    }
}

type GSinkFoldFn = unsafe extern "C" fn(*mut c_void, *const c_void);

#[repr(C)]
struct GSinkDrain {
    gs: *const CSiftParGroupSpec,
    fold: Option<GSinkFoldFn>,
    arg: *mut c_void,
}

unsafe extern "C" fn gsink_drain_chunk(arg: *mut c_void, b: *const u8, len: u32) -> bool {
    unsafe {
        let d = &*arg.cast::<GSinkDrain>();
        let mut off = 0u32;
        let mut row = core::mem::MaybeUninit::<CSiftParGroupRow>::uninit();
        while sift_rs_gsink_parse_next(d.gs, b, len, &raw mut off, row.as_mut_ptr().cast()) {
            if let Some(fold) = d.fold {
                fold(d.arg, row.as_ptr().cast());
            }
        }
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_gsink_drain(
    k: *mut CSiftAggGSink,
    fold: Option<GSinkFoldFn>,
    arg: *mut c_void,
) {
    unsafe {
        let mut d = GSinkDrain {
            gs: &raw const (*k).gs,
            fold,
            arg,
        };
        for t in 0..((*k).nthreads as usize) {
            sift_radix_scan(
                (&raw const (*(*k).s[t]).out).cast(),
                0,
                Some(gsink_drain_chunk),
                (&raw mut d).cast(),
            );
        }
    }
}

/* ---- SiftTextArena ---- */

use super::group_abi::CSiftTextArena;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tarena_resize(
    ar: *mut CSiftTextArena,
    p: *mut c_void,
    room: usize,
    need: usize,
) -> *mut c_void {
    unsafe {
        pwt_pg_entry(|| {
            (*ar).cap = (*ar)
                .cap
                .wrapping_sub(room as u64)
                .wrapping_add(need as u64);
            if need == 0 {
                c_try(|| pfree(p))?;
                return Ok(ptr::null_mut());
            }
            if !p.is_null() {
                return c_try(|| repalloc(p, need));
            }
            if (*ar).chunks.is_null() {
                (*ar).chunks = mcxt_create_small((*ar).cx, c"Sift aggregate state chunks")?;
            }
            mcxt_alloc((*ar).chunks, need)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tarena_reset(ar: *mut CSiftTextArena) {
    unsafe {
        pwt_pg_entry(|| {
            if !(*ar).chunks.is_null() {
                c_try(|| MemoryContextReset((*ar).chunks))?;
            }
            (*ar).cap = 0;
            Ok(())
        });
    }
}

/* ---- Additional leaf C-ABI entrypoints (split from c_api.rs to stay < 1000 LOC) ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_rows_replay(g: *mut c_void) -> bool {
    let mut more = false;
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            super::group_rows_replay::sift_rs_group_rows_replay(g, &raw mut more, eb)
        });
    }
    more
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_dist_live_bytes(g: *const c_void) -> u64 {
    unsafe { super::group_spill::sift_rs_group_dist_live_bytes(g) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_dist_bytes(g: *const c_void) -> u64 {
    unsafe { super::group_spill::sift_rs_group_dist_bytes(g) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_rows_stats(g: *const c_void, puts: *mut u64, bytes: *mut u64) {
    unsafe { super::group_rows::sift_rs_group_rows_stats(g, puts, bytes) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vexpr_dup(cx: *mut HostMemCtx, q: *const u8) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            crate::agg1_exec_ffi::batch_source::sift_rs_agg_vexpr_dup(cx, q, &raw mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vexpr_cover(
    quals: *const c_void,
    in_p: *const c_void,
    b: *const CSiftAggBatch,
) {
    let mut zone = ptr::null_mut();
    let mut lo = 0i64;
    let mut hi = 0i64;
    unsafe {
        if crate::agg1_exec_ffi::batch_source::sift_rs_agg_vexpr_ts_bounds(
            quals,
            in_p,
            b.cast(),
            &raw mut zone,
            &raw mut lo,
            &raw mut hi,
        ) {
            crate::flip7_core_root::zoneoff::zone_cover(
                zone.cast::<crate::flip7_core_root::zoneoff::ZoneOff>(),
                lo,
                hi,
            );
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_admit(sh: *mut c_void, plan_window: usize) -> usize {
    let mut out = 0usize;
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            crate::agg1_exec_ffi::par_dsm::sift_rs_agg_par_admit(sh, plan_window, &raw mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pipe_level_of(
    p: *mut super::agg_abi::CSiftAggPipe,
    l: c_int,
) -> *mut super::agg_abi::CSiftAggPipeBatch {
    unsafe {
        let cur = (*p).lvl[l as usize];
        if !cur.is_null() {
            return cur;
        }
        let mut out = ptr::null_mut();
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            super::pipe_payload::sift_rs_agg_pipe_level_of(p, l, &raw mut out, eb)
        });
        out
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pipe_cells(
    p: *mut super::agg_abi::CSiftAggPipe,
    fact: *const *mut CSiftVec,
    bs: *const CSiftBatchSel,
    acc: *const crate::agg1_exec_ffi::CAggAcc,
) {
    unsafe {
        pwt_pg_entry(|| {
            invariant_check(
                super::pipe_gate::sift_rs_pipe_bind_cells(p, fact, -1, ptr::null_mut()),
                "the cells of a relation reached a pipe whose rows go elsewhere than to its groups",
            )?;
            Ok(())
        });
        super::c_api::sift_agg_group_update_cells(
            (*p).group.cast(),
            bs,
            (*p).keyvec.cast_const(),
            (*p).argvec.cast_const(),
            acc,
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_spill_get_in(
    s: *mut CSiftSpillSet,
    part: u32,
    tag: *mut u64,
    buf: *mut *mut u8,
    cap: *mut u32,
    len: *mut u32,
) -> bool {
    unsafe extern "C" {
        fn sift_spill_get(
            s: *mut CSiftSpillSet,
            part: u32,
            tag: *mut u64,
            buf: *mut *mut u8,
            cap: *mut u32,
            len: *mut u32,
        ) -> bool;
    }
    unsafe {
        pwt_pg_entry(|| {
            let old = mcxt_switch((*s).cx);
            let res = c_try(|| sift_spill_get(s, part, tag, buf, cap, len));
            mcxt_switch(old);
            res
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_win_carry_open(
    cx: *mut HostMemCtx,
    in_p: *mut c_void,
    vars: *const *const c_void,
    nvars: c_int,
    max_bytes: u64,
) -> *mut CSiftWinCarry {
    use crate::agg_pwt_ffi::pg_leaves::node_fields;
    use crate::r3_apv_ffi::vexpr_plan_ffi::{
        CSiftAggInCol, CSiftAggInput, sift_agg_input_add_var, sift_agg_vec_type,
    };

    if nvars == 0 {
        return ptr::null_mut();
    }
    unsafe {
        pwt_pg_entry(|| {
            let nv = nvars as usize;
            let slots = mcxt_alloc(cx, nv * size_of::<c_int>())?.cast::<c_int>();
            let typids = mcxt_alloc(cx, nv * size_of::<u32>())?.cast::<u32>();
            let mut cand: CSiftAggInput = ptr::read(in_p.cast::<CSiftAggInput>());
            for i in 0..nv {
                let v = *vars.add(i);
                let f = node_fields(0, v)?;
                let vtype = f[3] as u32;
                let vtypmod = f[4] as i32;
                let mut col: CSiftAggInCol = core::mem::zeroed();
                let ok = c_try(|| sift_agg_vec_type(vtype, vtypmod, (&raw mut col).cast()))?;
                if !ok || !sift_rs_win_carry_type_ok(vtype, col.r#type) {
                    return Ok(ptr::null_mut());
                }
                let sl = c_try(|| sift_agg_input_add_var((&raw mut cand).cast(), v.cast_mut()))?;
                if sl < 0 {
                    return Ok(ptr::null_mut());
                }
                *slots.add(i) = sl;
                *typids.add(i) = vtype;
            }
            ptr::write(in_p.cast::<CSiftAggInput>(), cand);
            let cs = CSiftWinCarrySpec {
                nvars,
                slot: slots,
                typid: typids,
                max_bytes,
            };
            let c = mcxt_alloc(cx, size_of::<CSiftWinCarry>())?.cast::<CSiftWinCarry>();
            (*c).rs = sift_rs_win_carry_create(&raw const cs);
            (*c).own = c_try(|| sift_rs_own(cx, (*c).rs, sift_rs_win_carry_drop))?;
            Ok(c)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cb_pipe_invoke_sink(
    sink: *const c_void,
    arg: *mut c_void,
    bs: *mut CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
) {
    // SAFETY: `sink` is a valid `SiftAggBatchFn` pointer.
    unsafe {
        let f: unsafe extern "C" fn(
            *mut c_void,
            *mut CSiftBatchSel,
            *const *mut CSiftVec,
            *const *mut CSiftVec,
        ) = crate::agg_pwt_ffi::pg_leaves::fn_ptr(sink);
        f(arg, bs, kv, av);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_r3_agv_work_mem_kb() -> c_int {
    unsafe { crate::agg_pwt_ffi::pg_sys::work_mem }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_current_mcxt() -> *mut c_void {
    unsafe { crate::agg_pwt_ffi::pg_sys::CurrentMemoryContext.cast() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_alloc_huge(
    cx: *mut c_void,
    bytes: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    use crate::agg_pwt_ffi::pg_sys::{
        CurrentMemoryContext, MemoryContextAllocAligned, MemoryContextAllocExtended,
    };
    let mut out = ptr::null_mut();
    let st = unsafe {
        crate::guard::run_ffi(err, || {
            let target = if cx.is_null() {
                CurrentMemoryContext
            } else {
                cx.cast()
            };
            let flags = 1 | if zero { 4 } else { 0 };
            out = if align > 8 {
                c_try(|| MemoryContextAllocAligned(target, bytes, align, flags))?
            } else {
                c_try(|| MemoryContextAllocExtended(target, bytes, flags))?
            };
            Ok(())
        })
    };
    if st.is_ok() { out } else { ptr::null_mut() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_realloc_huge(
    p: *mut c_void,
    new_bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    let st = unsafe {
        crate::guard::run_ffi(err, || {
            out = c_try(|| crate::agg_pwt_ffi::pg_sys::repalloc_huge(p, new_bytes))?;
            Ok(())
        })
    };
    if st.is_ok() { out } else { ptr::null_mut() }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_release_os(bytes: u64) {
    crate::r3_core_ffi::memtrack::sift_mem_release_os(bytes as usize);
}

#[unsafe(no_mangle)]
pub extern "C" fn group_int_datum(typid: u32, x: i64) -> u64 {
    use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, NUMERICOID};
    match typid {
        INT2OID => (x as i16) as u16 as u64,
        INT4OID | DATEOID => (x as i32) as u32 as u64,
        BOOLOID => u64::from(x != 0),
        NUMERICOID => unsafe { crate::agg_pwt_ffi::pg_sys::int64_to_numeric(x) as usize as u64 },
        _ => x as u64,
    }
}

/* ---- Anchor unused helper imports ---- */
pub(crate) fn _keep_handles_imports() -> usize {
    let _ = (size_of::<SiftStatus>(), size_of::<c_char>());
    0
}
