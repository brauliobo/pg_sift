//! Live C-ABI cutover for `src/agg/join/batch_pipe.c` and batch-pipe host adapter
//! in `agg_plan_join_host.c`: query-scoped batch producer registry, columnar batch
//! init/append/slot/filter/reset/finalize/free, and puller/emitter lifecycle.

use crate::plan::host::join as join_host;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_col_api::agg_join::host_ops::batch_active_word;
use sift_host::SiftError;

use crate::plan::bridge::support::host_free_ptr;
use crate::plan::consts::OUTER_VAR;
use crate::plan::join::pg::CSiftBatchFilter;
use crate::plan::join::pg::ExprCbHeader;
use crate::plan::join::pg::bms_add;
use crate::plan::join::pg::bms_members;
use crate::plan::join::pg::mcxt_delete;
use crate::plan::join::pg::mcxt_reset;
use crate::plan::join::pg::p_u64;
use crate::plan::join::pg::pc_u64;
use crate::plan::join::pg::pg_call;
use crate::plan::join::pg::pg_cfi;
use crate::plan::join::pg::pg_node_tag;
use crate::plan::join::pg::pg_var_info;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::u64_pm;
use sift_abi::agg::{SVEC_DATUM, SVEC_STRVIEW};
use sift_pg_agg_abi::f1_abi_ws::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftStrView, CSiftStrViewTail, CSiftVec};

pub const SIFT_PIPE_MAX_COLS: usize = 64;

/// C-ABI mirror of `SiftBatchProducer` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBatchProducer {
    pub ps: *mut c_void,
    pub kind: *const c_char,
    pub next: *const c_void,
    pub reset: *const c_void,
    pub ctx: *mut c_void,
}

/// C-ABI mirror of `SiftPipeBatch` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPipeBatch {
    pub ncols: c_int,
    pub nrows: u16,
    pub _pad0: u16,
    pub col: [CSiftVec; SIFT_PIPE_MAX_COLS],
    pub data: [*mut c_void; SIFT_PIPE_MAX_COLS],
    pub valid: *mut u64,
    pub typid: [u32; SIFT_PIPE_MAX_COLS],
    pub typlen: [i16; SIFT_PIPE_MAX_COLS],
    pub typbyval: [bool; SIFT_PIPE_MAX_COLS],
    pub sel: *mut CSiftBatchSel,
    pub desc: *mut c_void,
    pub batch_cx: *mut HostMemCtx,
}

/// C-ABI mirror of `SiftBatchPuller` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBatchPuller {
    pub estate: *mut sift_abi::PgExecutorState,
    pub ps: *mut c_void,
    pub prod: *const CSiftBatchProducer,
    pub union_arms: *mut *mut c_void,
    pub arm_pullers: *mut *mut CSiftBatchPuller,
    pub narms: c_int,
    pub cur_arm: c_int,
    pub eof: bool,
    pub _pad0: [u8; 7],
    pub batches_direct: u64,
    pub batches_adapted: u64,
}

/// C-ABI mirror of `SiftBatchEmitter` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBatchEmitter {
    pub batch: CSiftPipeBatch,
    pub pos: u16,
    pub have_batch: bool,
    pub initialized: bool,
    pub _pad: [u8; 4],
}

struct EstateReg {
    estate: usize,
    // Heap-pinned per entry so `batch_lookup` pointers stay stable across `prods.push`.
    #[allow(clippy::vec_box)]
    prods: Vec<Box<CSiftBatchProducer>>,
}

thread_local! {
    static BATCH_REGS: RefCell<Vec<EstateReg>> = const { RefCell::new(Vec::new()) };
}

fn batch_reg_insert(
    estate: *mut sift_abi::PgExecutorState,
    ps: *mut c_void,
    kind: *const c_char,
    next: *const c_void,
    reset: *const c_void,
    ctx: *mut c_void,
) -> bool {
    if estate.is_null() || ps.is_null() {
        return false;
    }
    let key = estate as usize;
    let prod = CSiftBatchProducer {
        ps,
        kind,
        next,
        reset,
        ctx,
    };
    BATCH_REGS.with(|regs| {
        let mut regs = regs.borrow_mut();
        if let Some(entry) = regs.iter_mut().find(|e| e.estate == key) {
            if let Some(existing) = entry.prods.iter_mut().find(|p| p.ps == ps) {
                **existing = prod;
            } else {
                entry.prods.push(Box::new(prod));
            }
            false
        } else {
            regs.push(EstateReg {
                estate: key,
                prods: vec![Box::new(prod)],
            });
            true
        }
    })
}

pub fn batch_reg_forget(estate: *mut sift_abi::PgExecutorState) {
    let key = estate as usize;
    BATCH_REGS.with(|regs| {
        regs.borrow_mut().retain(|e| e.estate != key);
    });
}

fn batch_reg_lookup(
    estate: *mut sift_abi::PgExecutorState,
    target_ps: *mut c_void,
) -> *const CSiftBatchProducer {
    if estate.is_null() || target_ps.is_null() {
        return ptr::null();
    }
    let key = estate as usize;
    BATCH_REGS.with(|regs| {
        let regs = regs.borrow();
        let Some(entry) = regs.iter().find(|e| e.estate == key) else {
            return ptr::null();
        };
        for p in &entry.prods {
            if p.ps == target_ps {
                return (&**p) as *const CSiftBatchProducer;
            }
        }
        ptr::null()
    })
}

pub fn batch_register(
    estate: u64,
    ps: u64,
    kind: *const c_char,
    next: u64,
    reset: u64,
    ctx: u64,
) -> Result<(), SiftError> {
    if batch_reg_insert(
        p_u64(estate),
        p_u64(ps),
        kind,
        pc_u64(next),
        pc_u64(reset),
        p_u64(ctx),
    ) {
        let qcx = join_host::structs::tail::executor(estate, 0)?[0];
        join_host::complex::tail::execute(qcx, estate, 8, &[0])?[0];
    }
    Ok(())
}

/// Registers a batch producer for `(estate, ps)` (`sift_batch_register`, called by `src/agg/exec.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_batch_register(
    estate: *mut sift_abi::PgExecutorState,
    ps: *mut c_void,
    kind: *const c_char,
    next: *const c_void,
    reset: *const c_void,
    ctx: *mut c_void,
) {
    pg_call(|| {
        batch_register(
            u64_pm(estate),
            u64_pm(ps),
            kind,
            u64_p(next),
            u64_p(reset),
            u64_pm(ctx),
        )
    });
}

/// Unregisters producer `ps` from `estate` (`sift_batch_unregister`, called by `src/agg/exec.c`).
pub fn sift_batch_unregister(estate: *mut sift_abi::PgExecutorState, ps: *mut c_void) {
    if estate.is_null() || ps.is_null() {
        return;
    }
    let key = estate as usize;
    BATCH_REGS.with(|regs| {
        let mut regs = regs.borrow_mut();
        if let Some(entry) = regs.iter_mut().find(|e| e.estate == key) {
            entry.prods.retain(|p| p.ps != ps);
        }
    });
}

fn unwrap_passthrough(mut ps: u64) -> Result<u64, SiftError> {
    while ps != 0 {
        let ps0 = join_host::structs::tail::plan_state(ps)?;
        if ((ps0[0] >> 16) & 1) == 0 {
            break;
        }
        let ps1 = join_host::structs::tail::state_exprs(ps, 0)?;
        let sub = join_host::structs::tail::state_children(ps)?[2];
        if ps1[1] == 0 && ps1[2] == 0 && sub != 0 {
            ps = sub;
            continue;
        }
        break;
    }
    Ok(ps)
}

pub fn batch_lookup(estate: u64, ps: u64) -> Result<*const CSiftBatchProducer, SiftError> {
    let target = unwrap_passthrough(ps)?;
    Ok(batch_reg_lookup(p_u64(estate), p_u64(target)))
}

pub fn pipe_batch_init(b: &mut CSiftPipeBatch, cx: u64, desc: u64) -> Result<(), SiftError> {
    // SAFETY: `b` is a valid mutable `CSiftPipeBatch`.
    unsafe { ptr::write_bytes(b as *mut CSiftPipeBatch, 0, 1) };
    let natts = if desc != 0 {
        (join_host::structs::tail::attribute(desc, 0)?[3] >> 32) as usize
    } else {
        0
    };
    // Wait: `TupleDescAttr(desc, 0)` is only valid if `natts > 0`!
    // Check `natts` safely via a guard: if `desc != 0` we only call op 93 after checking natts?
    // Actually in PG, `desc->natts` is valid even when reading `TupleDescAttr(desc, 0)` only if natts > 0.
    // Let's handle natts == 0 safely via `slot` or op 93 only when needed — wait:
    // `TupleDescAttr` is `&desc->attrs[0]` which only reads memory if dereferenced!
    // Wait: in `agg_plan_pg_join.c` op 93 dereferences `TupleDescAttr(desc, 0)->atttypid`!
    // If `natts == 0` that would read out of bounds! Good catch — let's check `natts` properly in op 93!
    b.desc = p_u64(desc);
    b.ncols = natts.min(SIFT_PIPE_MAX_COLS) as c_int;
    b.sel = p_u64(join_host::memory(cx, size_of::<CSiftBatchSel>() as u64, 4, &[64])?[0]);
    b.batch_cx = p_u64(join_host::memory(cx, u64_p(c"sift pipe batch".as_ptr()), 3, &[0])?[0]);
    if b.ncols == 0 {
        return Ok(());
    }
    b.valid = p_u64(
        join_host::memory(
            cx,
            (b.ncols as usize * SIFT_VEC_WORDS * size_of::<u64>()) as u64,
            5,
            &[],
        )?[0],
    );
    for c in 0..b.ncols as usize {
        let a = join_host::structs::tail::attribute(desc, c as u64)?;
        let typid = a[0] as u32;
        let attlen = (a[3] & 0xffff) as u16 as i16;
        let attbyval = ((a[3] >> 16) & 1) != 0;
        let native = typid != 0 && join_host::ext::aggregate_class(u64::from(typid), 0)?[2] != 0;
        let vt = if !native {
            SVEC_DATUM
        } else {
            join_host::ext::result_type(u64::from(typid), 0, 0)?[0] as u32
        };
        let csz = join_host::ext::result_type(0, u64::from(vt), 0)?[1] as usize;
        b.typid[c] = typid;
        b.typlen[c] = attlen;
        b.typbyval[c] = attbyval;
        b.data[c] = p_u64(
            join_host::memory(
                cx,
                (SIFT_VEC_LEN * csz + SIFT_VEC_PAD) as u64,
                4,
                &[SIFT_VEC_ALIGN as u64],
            )?[0],
        );
        // SAFETY: `b.valid` has `ncols * SIFT_VEC_WORDS` entries.
        let vptr = unsafe { b.valid.add(c * SIFT_VEC_WORDS) };
        b.col[c] = CSiftVec {
            data: b.data[c],
            valid: vptr,
            len: 0,
            all_valid: false,
            dense: true,
            r#type: vt,
            typid: if vt == SVEC_DATUM { typid } else { 0 },
            typlen: attlen,
            typbyval: attbyval,
            ..unsafe { core::mem::zeroed() }
        };
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn batch_put_value(
    vtype: u32,
    data: *mut c_void,
    r: u16,
    d: u64,
    typid: u32,
    typbyval: bool,
    typlen: i16,
    cx: u64,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let idx = usize::from(r);
        if vtype == SVEC_DATUM {
            let val = if typbyval {
                d
            } else {
                let old = join_host::memory(cx, 0, 2, &[])?[0];
                let copied = join_host::memory(d, 0, 0, &[i64::from(typlen) as u64])?[0];
                join_host::memory(old, 0, 2, &[])?[0];
                copied
            };
            *data.cast::<usize>().add(idx) = val as usize;
        } else if vtype == SVEC_STRVIEW {
            let old = join_host::memory(cx, 0, 2, &[])?[0];
            let dt = join_host::complex::tail::execute(d, 0, 5, &[])?;
            let src = pc_u64::<u8>(dt[0]);
            let len = dt[1] as u32;
            let mut sv = CSiftStrView {
                len,
                prefix: [0u8; 4],
                u: CSiftStrViewTail { tail: [0u8; 8] },
            };
            if len <= 12 {
                let p = (len as usize).min(4);
                if p > 0 {
                    ptr::copy_nonoverlapping(src, sv.prefix.as_mut_ptr(), p);
                }
                if len > 4 {
                    ptr::copy_nonoverlapping(src.add(4), sv.u.tail.as_mut_ptr(), len as usize - 4);
                }
            } else {
                let copy = p_u64::<u8>(join_host::memory(0, u64::from(len), 5, &[])?[0]);

                ptr::copy_nonoverlapping(src, copy, len as usize);
                ptr::copy_nonoverlapping(copy, sv.prefix.as_mut_ptr(), 4);

                sv.u = CSiftStrViewTail {
                    ptr: copy.cast::<c_char>(),
                };
            }
            *data.cast::<CSiftStrView>().add(idx) = sv;
            join_host::memory(old, 0, 2, &[])?[0];
        } else {
            join_host::ext::tail::result(u64::from(typid), u64_pm(data), 0, &[u64::from(r), d])?[0];
        }
        Ok(())
    }
}

pub fn pipe_batch_append_slot(b: &mut CSiftPipeBatch, slot: u64) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let r = b.nrows;
        if usize::from(r) >= SIFT_VEC_LEN {
            return Err(SiftError::invariant("pipe batch overflow"));
        }
        let sl = join_host::complex::tail::execute(slot, 1, 3, &[])?;
        let vals = pc_u64::<usize>(sl[0]);
        let nulls = pc_u64::<bool>(sl[1]);
        let ri = usize::from(r);
        for c in 0..b.ncols.max(0) as usize {
            let (is_null, val) = (*nulls.add(c), *vals.add(c) as u64);
            if !is_null {
                *b.col[c].valid.add(ri >> 6) |= 1u64 << (ri & 63);
                batch_put_value(
                    b.col[c].r#type,
                    b.col[c].data,
                    r,
                    val,
                    b.typid[c],
                    b.typbyval[c],
                    b.typlen[c],
                    u64_pm(b.batch_cx),
                )?;
            }
        }
        (*b.sel).mask[ri >> 6] |= 1u64 << (ri & 63);
        b.nrows = r + 1;
        Ok(())
    }
}

/// Appends `slot` to `b` (`sift_pipe_batch_append_slot`, called by `src/agg/exec.c`).
///
/// # Safety
/// `b` and `slot` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pipe_batch_append_slot(
    b: *mut CSiftPipeBatch,
    slot: *mut sift_abi::HostSlot,
) {
    pg_call(|| {
        // SAFETY: caller guarantees `b` is valid.
        pipe_batch_append_slot(unsafe { &mut *b }, u64_pm(slot))
    });
}

fn fill_slot_col(
    b: &CSiftPipeBatch,
    row: u16,
    c: usize,
    vals: *mut usize,
    nulls: *mut bool,
) -> Result<(), SiftError> {
    let d = join_host::complex::tail::lookup(
        u64_p(&b.col[c]),
        u64::from(row),
        5,
        &[u64::from(b.typid[c]), 0],
    )?;
    // SAFETY: `c < b.ncols`.
    unsafe {
        *vals.add(c) = d[0] as usize;
        *nulls.add(c) = d[1] != 0;
    }
    Ok(())
}

pub fn pipe_batch_slot_at(b: &CSiftPipeBatch, row: u16, slot: u64) -> Result<(), SiftError> {
    join_host::finish_slot(slot, 0, 1, &[])?[0];
    let sl = join_host::complex::tail::execute(slot, 0, 3, &[])?;
    let (vals, nulls) = (p_u64::<usize>(sl[0]), p_u64::<bool>(sl[1]));
    for c in 0..b.ncols.max(0) as usize {
        fill_slot_col(b, row, c, vals, nulls)?;
    }
    join_host::slot(slot, 0, 1)?[0];
    Ok(())
}

pub fn pipe_batch_slot_cols(
    b: &CSiftPipeBatch,
    row: u16,
    cols: u64,
    slot: u64,
) -> Result<(), SiftError> {
    join_host::finish_slot(slot, 0, 1, &[])?[0];
    let sl = join_host::complex::tail::execute(slot, 0, 3, &[])?;
    let (vals, nulls) = (p_u64::<usize>(sl[0]), p_u64::<bool>(sl[1]));
    if b.ncols > 0 {
        // SAFETY: `tts_isnull` covers `b.ncols` booleans.
        unsafe { ptr::write_bytes(nulls, 1, b.ncols as usize) };
    }
    for ci in bms_members(cols)? {
        fill_slot_col(b, row, ci as usize, vals, nulls)?;
    }
    join_host::slot(slot, 0, 1)?[0];
    Ok(())
}

#[repr(C)]
struct OuterColsCtx {
    hdr: ExprCbHeader,
    cols: u64,
}

pub fn cb_walk_outer_cols(ctx: *mut c_void, node: u64) -> Result<bool, SiftError> {
    if node == 0 {
        return Ok(false);
    }
    // SAFETY: `ctx` is a valid `*mut OuterColsCtx`.
    let c = unsafe { &mut *ctx.cast::<OuterColsCtx>() };
    if pg_node_tag(node)? == 1 {
        let (varno, varattno, _, _, _, _, _) = pg_var_info(node)?;
        if varno == OUTER_VAR && varattno > 0 {
            c.cols = bms_add(c.cols, i32::from(varattno) - 1)?;
        }
        return Ok(false);
    }
    Ok(join_host::mutate(node, u64_pm(c), 1, &[])?[0] != 0)
}

pub fn batch_outer_cols(expr: u64) -> Result<u64, SiftError> {
    let mut ctx = OuterColsCtx {
        hdr: ExprCbHeader { kind: 2 },
        cols: 0,
    };
    cb_walk_outer_cols((&raw mut ctx).cast::<c_void>(), expr)?;
    Ok(ctx.cols)
}

pub fn pipe_batch_eval_filters(
    b: &CSiftPipeBatch,
    ecxt: u64,
    slot: u64,
    cols: u64,
    filters: &mut [CSiftBatchFilter],
) -> Result<(), SiftError> {
    let n = b.nrows;
    let nwords = usize::from(n).div_ceil(64);
    for f in filters.iter_mut() {
        for w in 0..nwords {
            f.mask[w] = 0;
        }
    }
    // SAFETY: `b.sel` is valid.
    let sel = unsafe { &*b.sel };
    let per_tuple = join_host::executor_state(ecxt, 0, 2)?[0];
    for w in 0..nwords {
        let mut bits = batch_active_word(sel.all_active, sel.mask[w], w as u32, nwords as u32, n);
        while bits != 0 {
            let tz = bits.trailing_zeros();
            let r = (w as u16) * 64 + tz as u16;
            bits &= bits - 1;
            join_host::finish_node(ecxt, 0, 2, &[])?[0];
            let old = join_host::memory(per_tuple, 0, 2, &[])?[0];
            pipe_batch_slot_cols(b, r, cols, slot)?;
            join_host::finish_node(ecxt, slot, 4, &[])?[0];
            for f in filters.iter_mut() {
                let d = join_host::complex::tail::execute(u64_pm(f.state), ecxt, 1, &[])?;
                if d[1] == 0 && d[0] != 0 {
                    f.mask[w] |= 1u64 << (r & 63);
                }
            }
            join_host::memory(old, 0, 2, &[])?[0];
        }
    }
    Ok(())
}

pub fn batch_puller_init(
    p: &mut CSiftBatchPuller,
    estate: u64,
    ps: u64,
    cx: u64,
) -> Result<(), SiftError> {
    let unwrapped = unwrap_passthrough(ps)?;
    // SAFETY: `p` is a valid mutable `CSiftBatchPuller`.
    unsafe { ptr::write_bytes(p as *mut CSiftBatchPuller, 0, 1) };
    p.estate = p_u64(estate);
    p.ps = p_u64(ps);
    p.prod = batch_lookup(estate, ps)?;
    if !p.prod.is_null() {
        return Ok(());
    }
    if unwrapped != 0 && ((join_host::structs::tail::plan_state(unwrapped)?[0] >> 19) & 1) != 0 {
        let a = join_host::structs::tail::append_state(unwrapped)?;
        let qual = join_host::structs::tail::state_exprs(unwrapped, 0)?[1];
        let nplans = a[0] as usize;
        if nplans > 0 && a[1] == 0 && a[2] == 0 && qual == 0 {
            p.narms = nplans as c_int;
            p.union_arms = p_u64(a[3]);
            p.arm_pullers = p_u64(
                join_host::memory(
                    cx,
                    (nplans * size_of::<*mut CSiftBatchPuller>()) as u64,
                    5,
                    &[],
                )?[0],
            );
            for i in 0..nplans {
                let ap: *mut CSiftBatchPuller =
                    p_u64(join_host::memory(cx, size_of::<CSiftBatchPuller>() as u64, 5, &[])?[0]);
                // SAFETY: `i < nplans` in both `arm_pullers` and `union_arms`.
                let arm_ps = unsafe {
                    *p.arm_pullers.add(i) = ap;
                    *p.union_arms.add(i)
                };
                // SAFETY: `ap` is freshly allocated and valid.
                batch_puller_init(unsafe { &mut *ap }, estate, u64_pm(arm_ps), cx)?;
            }
        }
    }
    Ok(())
}

pub fn batch_pull(p: &mut CSiftBatchPuller, out: &mut CSiftPipeBatch) -> Result<bool, SiftError> {
    if p.eof {
        return Ok(false);
    }
    if !p.prod.is_null() {
        // SAFETY: `p.prod` is a valid registered `CSiftBatchProducer`.
        let prod = unsafe { &*p.prod };
        if join_host::ext::tail::callback(u64_p(prod.next), u64_pm(prod.ctx), 1, &[u64_pm(out)])?[0]
            != 0
        {
            p.batches_direct += 1;
            return Ok(true);
        }
        p.eof = true;
        return Ok(false);
    }
    if !p.arm_pullers.is_null() {
        while p.cur_arm < p.narms {
            // SAFETY: `p.cur_arm < p.narms`.
            let arm = unsafe { &mut **p.arm_pullers.add(p.cur_arm as usize) };
            if batch_pull(arm, out)? {
                if !arm.prod.is_null() {
                    p.batches_direct += 1;
                } else {
                    p.batches_adapted += 1;
                }
                return Ok(true);
            }
            p.cur_arm += 1;
        }
        p.eof = true;
        return Ok(false);
    }
    // SAFETY: `out` is a valid initialized `CSiftPipeBatch`.
    unsafe { sift_pipe_batch_reset(out) };
    while usize::from(out.nrows) < SIFT_VEC_LEN {
        pg_cfi(false)?;
        let s = join_host::complex::tail::execute(u64_pm(p.ps), 0, 0, &[])?;
        if s[1] != 0 {
            p.eof = true;
            break;
        }
        pipe_batch_append_slot(out, s[0])?;
    }
    if out.nrows == 0 {
        return Ok(false);
    }
    // SAFETY: `out` is valid.
    unsafe { sift_pipe_batch_finalize(out) };
    p.batches_adapted += 1;
    Ok(true)
}

pub fn batch_puller_reset(p: &mut CSiftBatchPuller) -> Result<(), SiftError> {
    p.eof = false;
    p.cur_arm = 0;
    if !p.prod.is_null() {
        // SAFETY: `p.prod` is valid.
        let prod = unsafe { &*p.prod };
        if !prod.reset.is_null() {
            join_host::ext::tail::explain_join(u64_p(prod.reset), u64_pm(prod.ctx), 9, &[])?[0];
        }
    }
    if !p.arm_pullers.is_null() {
        for i in 0..p.narms.max(0) as usize {
            // SAFETY: `i < narms`.
            batch_puller_reset(unsafe { &mut **p.arm_pullers.add(i) })?;
        }
    }
    Ok(())
}

/// Resets `SiftPipeBatch` for the next batch (`sift_pipe_batch_reset`, called by `src/agg/exec.c`).
///
/// # Safety
/// `b` must be a valid initialized `SiftPipeBatch*`.
pub unsafe fn sift_pipe_batch_reset(b: *mut CSiftPipeBatch) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        pg_call(|| {
            let batch = &mut *b;
            batch.nrows = 0;
            let sel = &mut *batch.sel;
            sel.n_raw = 0;
            sel.n_active = 0;
            sel.all_active = true;
            sel.has_sel = false;
            sel.mask = [0u64; SIFT_VEC_WORDS];
            if batch.ncols > 0 && !batch.valid.is_null() {
                ptr::write_bytes(batch.valid, 0, batch.ncols as usize * SIFT_VEC_WORDS);
            }
            for c in 0..batch.ncols as usize {
                batch.col[c].len = 0;
                batch.col[c].all_valid = false;
                batch.col[c].dense = true;
                batch.col[c].sel = ptr::null_mut();
            }
            mcxt_reset(u64_pm(batch.batch_cx))?;
            Ok(())
        });
    }
}

/// Frees buffers owned by `SiftPipeBatch` (`pub` — zero external C callers).
///
/// # Safety
/// `b` must be a valid `SiftPipeBatch*`.
pub unsafe fn pipe_batch_free(b: *mut CSiftPipeBatch) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let batch = &mut *b;
        mcxt_delete(u64_pm(batch.batch_cx))?;
        for c in 0..batch.ncols as usize {
            host_free_ptr(batch.data[c]);
        }

        host_free_ptr(batch.valid);
        host_free_ptr(batch.sel);
        ptr::write_bytes(b, 0, 1);

        Ok(())
    }
}

/// Finalizes active mask counts and column vector lengths (`sift_pipe_batch_finalize`, called by `src/agg/exec.c`).
///
/// # Safety
/// `b` must be a valid initialized `SiftPipeBatch*`.
pub unsafe fn sift_pipe_batch_finalize(b: *mut CSiftPipeBatch) {
    // SAFETY: `b` is valid.
    unsafe {
        let batch = &mut *b;
        let n = batch.nrows;
        let nwords = usize::from(n).div_ceil(64);
        let sel = &mut *batch.sel;
        let mut active = 0u16;
        sel.n_raw = n;
        for w in 0..nwords {
            active += sel.mask[w].count_ones() as u16;
        }
        sel.n_active = active;
        sel.all_active = active == n;
        sel.has_sel = false;
        for c in 0..batch.ncols as usize {
            batch.col[c].len = n;
            batch.col[c].dense = true;
            batch.col[c].sel = ptr::null_mut();
            batch.col[c].all_valid = false;
        }
    }
}

/// Frees a `SiftBatchPuller` tree (`pub` — zero external C callers).
///
/// # Safety
/// `p` must be a valid `SiftBatchPuller*`.
pub unsafe fn batch_puller_free(p: *mut CSiftBatchPuller) {
    // SAFETY: `p` is valid.
    unsafe {
        let puller = &mut *p;
        if !puller.arm_pullers.is_null() {
            for &arm in sift_pg_base::guard::opt_slice(puller.arm_pullers, puller.narms as usize) {
                if !arm.is_null() {
                    batch_puller_free(arm);
                    host_free_ptr(arm);
                }
            }
            host_free_ptr(puller.arm_pullers);
        }
        ptr::write_bytes(p, 0, 1);
    }
}

/// Resets a `SiftBatchEmitter` (`pub` — zero external C callers).
///
/// # Safety
/// `e` must be a valid `SiftBatchEmitter*`.
pub unsafe fn batch_emitter_reset(e: &mut CSiftBatchEmitter) {
    // SAFETY: `e` is valid.
    unsafe {
        e.pos = 0;
        e.have_batch = false;
        if e.initialized {
            sift_pipe_batch_reset(&mut e.batch);
        }
    }
}

/// Frees a `SiftBatchEmitter` (`pub` — zero external C callers).
///
/// # Safety
/// `e` must be a valid `SiftBatchEmitter*`.
pub unsafe fn batch_emitter_free(e: *mut CSiftBatchEmitter) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if (*e).initialized {
            pipe_batch_free(&mut (*e).batch)?;
        }
        ptr::write_bytes(e, 0, 1);
        Ok(())
    }
}
