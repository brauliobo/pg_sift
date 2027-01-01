use crate::plan::bridge::support::host_free_ptr;
use crate::plan::consts::OUTER_VAR;
use crate::plan::host::join as join_host;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::{
    CSiftBatchFilter, ExprCbHeader, bms_add, mcxt_delete, mcxt_reset, p_u64, pc_u64, pg_call, pg_cfi, pg_node_tag,
    pg_var_info,
};
use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::agg::{SVEC_DATUM, SVEC_STRVIEW};
use sift_col_api::agg_join::host_ops::batch_active_word;
use sift_host::SiftError;
use sift_pg_agg_abi::f1_abi_ws::SIFT_VEC_PAD;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftStrView, CSiftStrViewTail, CSiftVec, CSiftVecParts};
use sift_pg_base::guard;
use sift_pg_base::pg::borrow::{PgRef, PgSet};
use sift_pg_sys::pg as sys;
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
    #[allow(clippy::vec_box)]
    prods: Vec<Box<CSiftBatchProducer>>,
}
sift_pg_base::pg_backend_local! {
    static BATCH_REGS: RefCell<Vec<EstateReg>> = const { RefCell::new(Vec::new()) };
}
fn batch_reg_insert(
    estate: PgRef<'_, sift_abi::PgExecutorState>,
    ps: PgRef<'_, sys::Node>,
    kind: Option<&CStr>,
    next: Option<PgRef<'_, sys::Node>>,
    reset: Option<PgRef<'_, sys::Node>>,
    ctx: Option<PgRef<'_, sys::Node>>,
) -> bool {
    let key = estate.as_ptr() as usize;
    let ps_p: *mut c_void = ps.as_ptr().cast();
    let prod = CSiftBatchProducer {
        ps: ps_p,
        kind: kind.map_or(ptr::null(), CStr::as_ptr),
        next: next.map_or(ptr::null(), |p| p.as_ptr().cast_const().cast()),
        reset: reset.map_or(ptr::null(), |p| p.as_ptr().cast_const().cast()),
        ctx: ctx.map_or(ptr::null_mut(), |p| p.as_ptr().cast()),
    };
    BATCH_REGS.with(|regs| {
        let mut regs = regs.borrow_mut();
        if let Some(entry) = regs.iter_mut().find(|e| e.estate == key) {
            if let Some(existing) = entry.prods.iter_mut().find(|p| p.ps == ps_p) {
                **existing = prod;
            } else {
                entry.prods.push(Box::new(prod));
            }
            false
        } else {
            regs.push(EstateReg { estate: key, prods: vec![Box::new(prod)] });
            true
        }
    })
}
pub fn batch_reg_forget(estate: PgRef<'_, sift_abi::PgExecutorState>) {
    let key = estate.as_ptr() as usize;
    BATCH_REGS.with(|regs| {
        regs.borrow_mut().retain(|e| e.estate != key);
    });
}
fn batch_reg_lookup(
    estate: PgRef<'_, sift_abi::PgExecutorState>,
    target_ps: PgRef<'_, sys::Node>,
) -> *const CSiftBatchProducer {
    let key = estate.as_ptr() as usize;
    let target_p: *mut c_void = target_ps.as_ptr().cast();
    BATCH_REGS.with(|regs| {
        let regs = regs.borrow();
        let Some(entry) = regs.iter().find(|e| e.estate == key) else {
            return ptr::null();
        };
        for p in &entry.prods {
            if p.ps == target_p {
                return (&**p) as *const CSiftBatchProducer;
            }
        }
        ptr::null()
    })
}
pub fn register_batches(
    estate: PgRef<'_, sift_abi::PgExecutorState>,
    state: PgRef<'_, sys::Node>,
    kind: &CStr,
    first: usize,
    context: PgRef<'_, sys::Node>,
) -> Result<(), SiftError> {
    let none = ptr::null_mut();
    let callbacks = crate::plan::host::join::ext::tail::callback(none, none, 2, &[])?;
    let (next, reset) =
        unsafe { (PgRef::from_raw(callbacks[first].cast()), PgRef::from_raw(callbacks[first + 1].cast())) };
    batch_register(estate, state, Some(kind), next, reset, Some(context))?;
    crate::plan::host::join::structs::tail::update_state(state.as_ptr().cast(), context.as_ptr().cast(), 2)?;
    Ok(())
}
pub fn batch_register(
    estate: PgRef<'_, sift_abi::PgExecutorState>,
    ps: PgRef<'_, sys::Node>,
    kind: Option<&CStr>,
    next: Option<PgRef<'_, sys::Node>>,
    reset: Option<PgRef<'_, sys::Node>>,
    ctx: Option<PgRef<'_, sys::Node>>,
) -> Result<(), SiftError> {
    if batch_reg_insert(estate, ps, kind, next, reset, ctx) {
        let qcx = join_host::structs::tail::executor(estate.as_ptr().cast(), 0)?.0;
        join_host::complex::tail::release_group_on_reset(qcx, estate.as_ptr().cast())?;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_batch_register(
    estate: *mut sift_abi::PgExecutorState,
    ps: *mut c_void,
    kind: *const c_char,
    next: *const c_void,
    reset: *const c_void,
    ctx: *mut c_void,
) {
    pg_call(|| {
        let (estate_r, ps_r, kind_r, next_r, reset_r, ctx_r) = unsafe {
            (
                PgRef::from_raw(estate),
                PgRef::from_raw(ps.cast()),
                (!kind.is_null()).then(|| CStr::from_ptr(kind)),
                PgRef::from_raw(next.cast()),
                PgRef::from_raw(reset.cast()),
                PgRef::from_raw(ctx.cast()),
            )
        };
        if let (Some(estate_r), Some(ps_r)) = (estate_r, ps_r) {
            batch_register(estate_r, ps_r, kind_r, next_r, reset_r, ctx_r)?;
        }
        Ok(())
    });
}
pub fn sift_batch_unregister(estate: Option<PgRef<'_, sift_abi::PgExecutorState>>, ps: Option<PgRef<'_, sys::Node>>) {
    let (Some(estate), Some(ps)) = (estate, ps) else {
        return;
    };
    let key = estate.as_ptr() as usize;
    let ps_p: *mut c_void = ps.as_ptr().cast();
    BATCH_REGS.with(|regs| {
        let mut regs = regs.borrow_mut();
        if let Some(entry) = regs.iter_mut().find(|e| e.estate == key) {
            entry.prods.retain(|p| p.ps != ps_p);
        }
    });
}
fn unwrap_passthrough<'a>(mut ps: PgRef<'a, sys::Node>) -> Result<PgRef<'a, sys::Node>, SiftError> {
    loop {
        let p: *mut sift_abi::PgNode = ps.as_ptr().cast();
        let ps0 = join_host::structs::tail::plan_state(p)?;
        if ((ps0.0 >> 16) & 1) == 0 {
            break;
        }
        let ps1 = join_host::structs::tail::state_exprs(p, 0)?;
        let sub = join_host::structs::tail::state_children(p)?[2];
        if ps1[1].is_null() && ps1[2].is_null() {
            if let Some(sub_r) = unsafe { PgRef::from_raw(sub.cast()) } {
                ps = sub_r;
                continue;
            }
        }
        break;
    }
    Ok(ps)
}
pub fn batch_lookup(
    estate: PgRef<'_, sift_abi::PgExecutorState>,
    ps: PgRef<'_, sys::Node>,
) -> Result<*const CSiftBatchProducer, SiftError> {
    let target = unwrap_passthrough(ps)?;
    Ok(batch_reg_lookup(estate, target))
}
pub fn pipe_batch_init(
    b: &mut CSiftPipeBatch,
    cx_r: PgRef<'_, HostMemCtx>,
    desc_r: Option<PgRef<'_, sys::Node>>,
) -> Result<(), SiftError> {
    let cx: *mut sift_abi::PgNode = cx_r.as_ptr().cast();
    let desc: *mut sift_abi::PgNode = desc_r.map_or(ptr::null_mut(), |d| d.as_ptr().cast());
    *b = sift_pg_base::zero::FromZeros::new_zeroed();
    let natts = if !desc.is_null() { (join_host::structs::tail::attribute(desc, 0)?[3] >> 32) as usize } else { 0 };
    b.desc = desc.cast();
    b.ncols = natts.min(SIFT_PIPE_MAX_COLS) as i32;
    b.sel = join_host::aligned(cx, size_of::<CSiftBatchSel>() as u64)?.cast();
    b.batch_cx = join_host::create_context(cx, c"sift pipe batch".as_ptr().cast())?;
    if b.ncols == 0 {
        return Ok(());
    }
    b.valid = join_host::context_zero(cx, (b.ncols as usize * SIFT_VEC_WORDS * size_of::<u64>()) as u64)?.cast();
    for c in 0..b.ncols as usize {
        let a = join_host::structs::tail::attribute(desc, c as u64)?;
        let typid = a[0] as u32;
        let attlen = (a[3] & 0xffff) as u16 as i16;
        let attbyval = ((a[3] >> 16) & 1) != 0;
        let native = typid != 0 && join_host::ext::aggregate_class(u64::from(typid), 0)?[2] != 0;
        let vt = if !native {
            SVEC_DATUM
        } else {
            join_host::ext::result_type(u64::from(typid), 0, core::ptr::null_mut())?[0] as u32
        };
        let csz = join_host::ext::result_type(0, u64::from(vt), core::ptr::null_mut())?[1] as usize;
        b.typid[c] = typid;
        b.typlen[c] = attlen;
        b.typbyval[c] = attbyval;
        b.data[c] = (join_host::aligned(cx, (SIFT_VEC_LEN * csz + SIFT_VEC_PAD) as u64)?).cast();
        // SAFETY: `b.data[c]` and `vptr` are freshly allocated in `cx`; `len = 0`.
        b.col[c] = unsafe {
            let vptr = b.valid.add(c * SIFT_VEC_WORDS);
            CSiftVec::from_parts(CSiftVecParts {
                data: b.data[c].cast(),
                valid: vptr,
                len: 0,
                all_valid: false,
                dense: true,
                r#type: vt,
                typid: if vt == SVEC_DATUM { typid } else { 0 },
                typlen: attlen,
                typbyval: attbyval,
                ..Default::default()
            })
        }?;
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub fn batch_put_value(
    vtype: u32,
    data_r: sift_pg_base::pg::borrow::PgRef<'_, u8>,
    r: u16,
    d: u64,
    typid: u32,
    typbyval: bool,
    typlen: i16,
    cx_r: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::HostMemCtx>>,
) -> Result<(), SiftError> {
    let data = data_r.as_ptr().cast::<sift_abi::PgNode>();
    let cx = cx_r.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
    unsafe {
        let idx = usize::from(r);
        if vtype == SVEC_DATUM {
            let val = if typbyval {
                d
            } else {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
                join_host::copy_datum(d, 0, i64::from(typlen) as u64)?
            };
            core::ptr::write_unaligned(data.cast::<usize>().add(idx), val as usize);
        } else if vtype == SVEC_STRVIEW {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
            let dt = join_host::complex::tail::packed_bytes(d)?;
            let src = pc_u64::<u8>(dt.0);
            let len = dt.1 as u32;
            let mut sv = CSiftStrView { len, prefix: [0u8; 4], u: CSiftStrViewTail { tail: [0u8; 8] } };
            if len <= 12 {
                let p = (len as usize).min(4);
                if p > 0 {
                    sift_pg_base::guard::copy_opt(src, sv.prefix.as_mut_ptr(), p);
                }
                if len > 4 {
                    sift_pg_base::guard::copy_opt(src.add(4), sv.u.tail.as_mut_ptr(), len as usize - 4);
                }
            } else {
                let copy = join_host::context_zero(core::ptr::null_mut(), u64::from(len))?.cast::<u8>();
                sift_pg_base::guard::copy_opt(src, copy, len as usize);
                sift_pg_base::guard::copy_opt(copy, sv.prefix.as_mut_ptr(), 4);
                sv.u = CSiftStrViewTail { ptr: copy.cast::<c_char>() };
            }
            let views = data.cast::<core::mem::MaybeUninit<CSiftStrView>>();
            crate::guard::opt_slice_mut(views, SIFT_VEC_LEN)[idx].write(sv);
        } else {
            sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_result_put(typid, data.cast(), r, d as usize))?;
        }
        Ok(())
    }
}
pub fn pipe_batch_append_slot(
    b: &mut CSiftPipeBatch,
    slot_r: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
) -> Result<(), SiftError> {
    let slot = slot_r.as_ptr().cast::<sift_abi::PgNode>();
    unsafe {
        let r = b.nrows;
        if usize::from(r) >= SIFT_VEC_LEN {
            return Err(SiftError::invariant("pipe batch overflow"));
        }
        let sl = join_host::complex::tail::slot_values(slot, 1)?;
        let len = b.ncols.max(0) as usize;
        let vals = crate::guard::opt_slice::<usize>(sl.0.cast(), len);
        let nulls = crate::guard::opt_slice(sl.1.cast::<bool>(), len);
        let ri = usize::from(r);
        for c in 0..b.ncols.max(0) as usize {
            let (is_null, val) = (nulls[c], vals[c] as u64);
            if !is_null {
                crate::guard::opt_slice_mut(b.col[c].valid_mut_ptr(), SIFT_VEC_WORDS)[ri >> 6] |= 1u64 << (ri & 63);
                if let Some(data_r) = sift_pg_base::pg::borrow::PgRef::from_raw(b.col[c].data_mut_ptr().cast()) {
                    batch_put_value(
                        b.col[c].ty(),
                        data_r,
                        r,
                        val,
                        b.typid[c],
                        b.typbyval[c],
                        b.typlen[c],
                        sift_pg_base::pg::borrow::PgRef::from_raw(b.batch_cx),
                    )?;
                }
            }
        }
        (*b.sel).mask[ri >> 6] |= 1u64 << (ri & 63);
        b.nrows = r + 1;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_pipe_batch_append_slot(b: *mut CSiftPipeBatch, slot: *mut sift_abi::HostSlot) {
    pg_call(|| {
        if let (Some(br), Some(sr)) =
            (unsafe { b.as_mut() }, unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(slot.cast()) })
        {
            pipe_batch_append_slot(br, sr)?;
        }
        Ok(())
    });
}
fn slot_col(b: &CSiftPipeBatch, row: u16, c: usize) -> Result<(usize, bool), SiftError> {
    let d = join_host::complex::tail::vec_datum_res(
        (&raw const b.col[c]).cast(),
        u64::from(row),
        u64::from(b.typid[c]),
        0,
    )?;
    Ok((d.0 as usize, d.1 != 0))
}
pub fn pipe_batch_slot_at(b: &CSiftPipeBatch, row: u16, slot: PgRef<'_, sys::Node>) -> Result<(), SiftError> {
    write_slot(b, row, slot, 0..b.ncols.max(0) as usize, false)
}
fn write_slot(
    b: &CSiftPipeBatch,
    row: u16,
    slot_r: PgRef<'_, sys::Node>,
    cols: impl Iterator<Item = usize>,
    clear: bool,
) -> Result<(), SiftError> {
    let slot: *mut sift_abi::PgNode = slot_r.as_ptr().cast();
    join_host::clear_slot(slot)?;
    let sl = join_host::complex::tail::slot_values(slot, 0)?;
    let len = b.ncols.max(0) as usize;
    let (vals, nulls) = unsafe {
        (crate::guard::opt_slice_mut::<usize>(sl.0.cast(), len), crate::guard::opt_slice_mut(sl.1.cast::<bool>(), len))
    };
    if clear {
        nulls.fill(true);
    }
    for c in cols {
        (vals[c], nulls[c]) = slot_col(b, row, c)?;
    }
    join_host::store_virtual(slot)?[0];
    Ok(())
}
pub fn pipe_batch_slot_cols(
    b: &CSiftPipeBatch,
    row: u16,
    cols: PgSet<'_>,
    slot: PgRef<'_, sys::Node>,
) -> Result<(), SiftError> {
    write_slot(b, row, slot, cols.iter().map(|i| i as usize), true)
}
#[repr(C)]
struct OuterColsCtx {
    hdr: ExprCbHeader,
    cols: u64,
}
impl crate::plan::join::pg::ExprWalk for OuterColsCtx {
    fn step(&mut self, n: u64) -> Result<bool, SiftError> {
        let node: *mut sift_abi::PgNode = p_u64(n);
        if node.is_null() {
            return Ok(false);
        }
        if pg_node_tag(node)? == 1 {
            let (varno, varattno, _, _, _, _, _) = pg_var_info(node)?;
            if varno == OUTER_VAR && varattno > 0 {
                self.cols = bms_add(self.cols, i32::from(varattno) - 1)?;
            }
            return Ok(false);
        }
        Ok(join_host::mutate(n, core::ptr::from_mut(self).cast(), 1, &[])?[0] != 0)
    }
}
pub fn batch_outer_cols(expr: Option<PgRef<'_, sys::Node>>) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ctx = OuterColsCtx { hdr: ExprCbHeader::for_walk::<OuterColsCtx>(), cols: 0 };
    if let Some(e) = expr {
        crate::plan::join::pg::ExprWalk::step(&mut ctx, u64_p(e.as_ptr()))?;
    }
    Ok(crate::pg::node_ptr(ctx.cols))
}
pub fn pipe_batch_eval_filters(
    b: &CSiftPipeBatch,
    ecxt: u64,
    slot: PgRef<'_, sys::Node>,
    cols: PgSet<'_>,
    filters: &mut [CSiftBatchFilter],
) -> Result<(), SiftError> {
    let n = b.nrows;
    let nwords = usize::from(n).div_ceil(64);
    for f in filters.iter_mut() {
        for w in 0..nwords {
            f.mask[w] = 0;
        }
    }
    let sel = unsafe { &*b.sel };
    let per_tuple = join_host::exprcontext_ecxt_per_tuple_memory(ecxt)?;
    for w in 0..nwords {
        let mut bits = batch_active_word(sel.all_active, sel.mask[w], w as u32, nwords as u32, n);
        while bits != 0 {
            let tz = bits.trailing_zeros();
            let r = (w as u16) * 64 + tz as u16;
            bits &= bits - 1;
            join_host::reset_expr_context(ecxt)?;
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(per_tuple.cast()) };
            pipe_batch_slot_cols(b, r, cols, slot)?;
            join_host::set_exprcontext_ecxt_outertuple(ecxt, slot.as_ptr().cast())?;
            for f in filters.iter_mut() {
                let d = join_host::complex::tail::eval_expr(f.state.cast(), ecxt)?;
                if d.1 == 0 && d.0 != 0 {
                    f.mask[w] |= 1u64 << (r & 63);
                }
            }
        }
    }
    Ok(())
}
pub fn batch_puller_init(
    p: &mut CSiftBatchPuller,
    estate_r: PgRef<'_, sift_abi::PgExecutorState>,
    ps_r: PgRef<'_, sys::Node>,
    cx_r: Option<PgRef<'_, HostMemCtx>>,
) -> Result<(), SiftError> {
    let (estate, ps, cx) = (
        estate_r.as_ptr(),
        ps_r.as_ptr().cast::<sift_abi::PgNode>(),
        cx_r.map_or(ptr::null_mut(), |c| c.as_ptr().cast::<sift_abi::PgNode>()),
    );
    unsafe {
        let unwrapped: *mut sift_abi::PgNode = unwrap_passthrough(ps_r)?.as_ptr().cast();
        *p = sift_pg_base::zero::FromZeros::new_zeroed();
        p.estate = estate;
        p.ps = ps.cast();
        p.prod = batch_lookup(estate_r, ps_r)?;
        if !p.prod.is_null() {
            return Ok(());
        }
        if ((join_host::structs::tail::plan_state(unwrapped)?.0 >> 19) & 1) != 0 {
            let a = join_host::structs::tail::append_state(unwrapped)?;
            let qual = join_host::structs::tail::state_exprs(unwrapped, 0)?[1];
            let nplans = a[0] as usize;
            if nplans > 0 && a[1] == 0 && a[2] == 0 && qual.is_null() {
                p.narms = nplans as c_int;
                p.union_arms = p_u64(a[3]);
                p.arm_pullers =
                    join_host::context_zero(cx, (nplans * size_of::<*mut CSiftBatchPuller>()) as u64)?.cast();
                for i in 0..nplans {
                    let ap: *mut CSiftBatchPuller =
                        join_host::context_zero(cx, size_of::<CSiftBatchPuller>() as u64)?.cast();
                    crate::guard::opt_slice_mut(p.arm_pullers, nplans)[i] = ap;
                    let arm_ps = crate::guard::opt_slice(p.union_arms, nplans)[i];
                    if let Some(arm_r) = sift_pg_base::pg::borrow::PgRef::from_raw(arm_ps.cast()) {
                        batch_puller_init(&mut *ap, estate_r, arm_r, cx_r)?;
                    }
                }
            }
        }
        Ok(())
    }
}
pub fn batch_pull(p: &mut CSiftBatchPuller, out: &mut CSiftPipeBatch) -> Result<bool, SiftError> {
    unsafe {
        if p.eof {
            return Ok(false);
        }
        if !p.prod.is_null() {
            let prod = &*p.prod;
            if !join_host::ext::tail::callback(
                prod.next as *mut sift_abi::PgNode,
                prod.ctx.cast(),
                1,
                &[core::ptr::from_mut(out).cast()],
            )?[0]
                .is_null()
            {
                p.batches_direct += 1;
                return Ok(true);
            }
            p.eof = true;
            return Ok(false);
        }
        if !p.arm_pullers.is_null() {
            while p.cur_arm < p.narms {
                let arm = &mut *crate::guard::opt_slice(p.arm_pullers, p.narms as usize)[p.cur_arm as usize];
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
        sift_pipe_batch_reset(out);
        while usize::from(out.nrows) < SIFT_VEC_LEN {
            pg_cfi(false)?;
            let s = join_host::complex::tail::exec_proc_node(p.ps.cast())?;
            if !s.1.is_null() {
                p.eof = true;
                break;
            }
            if let Some(sr) = sift_pg_base::pg::borrow::PgRef::from_raw(s.0.cast()) {
                pipe_batch_append_slot(out, sr)?;
            }
        }
        if out.nrows == 0 {
            return Ok(false);
        }
        sift_pipe_batch_finalize(out);
        p.batches_adapted += 1;
        Ok(true)
    }
}
pub fn batch_puller_reset(p: &mut CSiftBatchPuller) -> Result<(), SiftError> {
    unsafe {
        p.eof = false;
        p.cur_arm = 0;
        if !p.prod.is_null() {
            let prod = &*p.prod;
            if !prod.reset.is_null() {
                join_host::ext::tail::explain_with_callback(prod.reset as *mut sift_abi::PgNode, prod.ctx.cast())?;
            }
        }
        if !p.arm_pullers.is_null() {
            for &arm in crate::guard::opt_slice(p.arm_pullers, p.narms.max(0) as usize) {
                batch_puller_reset(&mut *arm)?;
            }
        }
        Ok(())
    }
}
pub fn sift_pipe_batch_reset(batch: &mut CSiftPipeBatch) {
    unsafe {
        pg_call(|| {
            batch.nrows = 0;
            let sel = &mut *batch.sel;
            sel.n_raw = 0;
            sel.n_active = 0;
            sel.all_active = true;
            sel.has_sel = false;
            sel.mask = [0u64; SIFT_VEC_WORDS];
            if batch.ncols > 0 && !batch.valid.is_null() {
                sift_pg_base::guard::opt_slice_mut(batch.valid, batch.ncols.max(0) as usize * SIFT_VEC_WORDS).fill(0);
            }
            for c in 0..batch.ncols as usize {
                batch.col[c].truncate(0);
                batch.col[c].all_valid = false;
                batch.col[c].dense = true;
                batch.col[c].clear_sel();
            }
            mcxt_reset(sift_pg_base::pg::borrow::PgRef::from_raw(batch.batch_cx))?;
            Ok(())
        });
    }
}
pub fn pipe_batch_free(batch: &mut CSiftPipeBatch) -> Result<(), SiftError> {
    unsafe {
        mcxt_delete(sift_pg_base::pg::borrow::PgRef::from_raw(batch.batch_cx))?;
        for c in 0..batch.ncols as usize {
            host_free_ptr(batch.data[c]);
        }
        host_free_ptr(batch.valid);
        host_free_ptr(batch.sel);
        *batch = sift_pg_base::zero::FromZeros::new_zeroed();
        Ok(())
    }
}
pub fn sift_pipe_batch_finalize(batch: &mut CSiftPipeBatch) {
    unsafe {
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
            if let Ok(v) = CSiftVec::from_parts(CSiftVecParts {
                len: n,
                dense: true,
                sel: ptr::null_mut(),
                all_valid: false,
                ..batch.col[c].parts()
            }) {
                batch.col[c] = v;
            }
        }
    }
}
pub fn batch_puller_free(puller: &mut CSiftBatchPuller) {
    unsafe {
        if !puller.arm_pullers.is_null() {
            for &arm in guard::opt_slice(puller.arm_pullers, puller.narms.max(0) as usize) {
                if !arm.is_null() {
                    batch_puller_free(&mut *arm);
                    host_free_ptr(arm);
                }
            }
            host_free_ptr(puller.arm_pullers);
        }
        *puller = sift_pg_base::zero::FromZeros::new_zeroed();
    }
}
pub fn batch_emitter_reset(e: &mut CSiftBatchEmitter) {
    e.pos = 0;
    e.have_batch = false;
    if e.initialized {
        sift_pipe_batch_reset(&mut e.batch);
    }
}
pub fn batch_emitter_free(e: &mut CSiftBatchEmitter) -> Result<(), SiftError> {
    if e.initialized {
        pipe_batch_free(&mut e.batch)?;
    }
    *e = sift_pg_base::zero::FromZeros::new_zeroed();
    Ok(())
}

sift_pg_base::from_zeros!(CSiftBatchPuller);

sift_pg_base::from_zeros!(CSiftPipeBatch);

sift_pg_base::from_zeros!(CSiftBatchEmitter);
