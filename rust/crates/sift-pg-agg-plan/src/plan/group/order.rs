//! Direct C-ABI implementation of `src/agg/group/order.h`
//! (replaces the `agg/group/order.c` portion of `src/host_pg/agg_exec_vexpr_ext.c`).
//!
//! All group-sort orchestration, sweep eligibility, sort-key attno wiring, and
//! EXPLAIN formatting run in Rust; irreducible PG TupleDesc/ExprState/SysCache
//! calls go through `sift_tgv_vx_op` (`SIFT_HOST_TRY`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_col_am::osa::{
    group_order_column_spread_ok, group_order_explain_text, group_order_sort_attnos,
    group_order_sweep_eligible,
};

use crate::c_host::sift_host_limit_get;
use crate::hooks::sift_agg_sweep_lead_col;
use crate::hooks::{
    explain_int, explain_text, explain_uint, mcxt_delete, mcxt_reset, ord_work_mem_bytes,
};
use crate::plan::order::bsort::{
    CSiftBlockSort, sift_bsort_end, sift_bsort_spilled, sift_bsort_stats,
    sift_rs_bsort_begin_tuple, sift_rs_bsort_finish, sift_rs_bsort_put_slot,
};
use crate::plan::order::bsort_cursor::sift_rs_bsort_get_slot;
use sift_pg_agg_abi::acc_sweep::CSiftAggSweepLead;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_AGG_MAX_TOPK_ITEMS};
use sift_pg_agg_abi::externs::{sift_tgv_order_op, sift_tgv_vx_op};
use sift_pg_agg_abi::pg_host::{
    CTgvIo, VX_OP_EXPLAIN_META, VX_OP_GROUP_ORDER_END, VX_OP_GROUP_ORDER_INIT,
    VX_OP_GROUP_ORDER_NEXT_SLOT, VX_OP_GROUP_ORDER_SPREAD, VX_OP_GROUP_ORDER_STEP,
    VX_OP_GROUP_ORDER_SWEEP, VX_OP_LIST_NTH,
};
use sift_pg_base::pg::frame::pg_rs_call as tgv_pg_rs_call;
use sift_pg_core::st_try;

use crate::plan::consts::MAX_ALLOC_SIZE_WORD as MAX_ALLOC_SIZE;
pub use sift_pg_agg_exec::shared::plan_group_order::SWEEP_GROUP_BYTES;

pub type SiftAggGroupNext = unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool;

/// Opaque Rust state backing `SiftAggOrder *` (`src/agg/group/order.h`).
#[derive(Debug)]
pub struct SiftAggOrder {
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    desc: *mut c_void,
    sweep: *mut c_void,
    batches: u32,
    spills: u64,
    sort: *mut CSiftBlockSort,
    in_slot: *mut c_void,
    out_slot: *mut c_void,
    natts: c_int,
    expr: [*mut c_void; SIFT_AGG_MAX_TOPK_ITEMS],
    econtext: *mut c_void,
    groups: u64,
}

unsafe fn expr_of(
    spec: &CSiftAggSpec,
    idx: usize,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    if spec.ord_expr.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut io = CTgvIo::default();
    io.p[0] = spec.ord_expr;
    io.i[0] = idx as i64;
    // SAFETY: `VX_OP_LIST_NTH` reads element `idx` from `spec.ord_expr`.
    let st = unsafe { sift_tgv_vx_op(VX_OP_LIST_NTH, &mut io, eb) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(io.p[1])
}

unsafe fn sort_begin(o: &mut SiftAggOrder, eb: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `o.spec` is valid for query lifetime.
    let spec = unsafe { &*o.spec };
    let nord = (spec.nord.max(0) as usize).min(SIFT_AGG_MAX_TOPK_ITEMS);
    let mut att = [0i16; SIFT_AGG_MAX_TOPK_ITEMS];
    let mut op = [0u32; SIFT_AGG_MAX_TOPK_ITEMS];
    let mut coll = [0u32; SIFT_AGG_MAX_TOPK_ITEMS];
    let mut nf = [false; SIFT_AGG_MAX_TOPK_ITEMS];
    let mut has_expr = [false; SIFT_AGG_MAX_TOPK_ITEMS];
    let mut ord_pos = [0i32; SIFT_AGG_MAX_TOPK_ITEMS];
    for i in 0..nord {
        let ex = match unsafe { expr_of(spec, i, eb) } {
            Ok(p) => p,
            Err(st) => return st,
        };
        has_expr[i] = !ex.is_null();
        ord_pos[i] = spec.ord[i].pos;
        op[i] = spec.ord[i].sortop;
        coll[i] = spec.ord[i].collid;
        nf[i] = spec.ord[i].nulls_first;
    }
    group_order_sort_attnos(
        o.natts,
        &has_expr[..nord],
        &ord_pos[..nord],
        &mut att[..nord],
    );
    // SAFETY: reads `work_mem` and `bsort_bytes` limit.
    let lim = unsafe { sift_host_limit_get(c"bsort_bytes".as_ptr(), (MAX_ALLOC_SIZE / 4) as i64) };
    // SAFETY: reads PG `work_mem`.
    let wm = unsafe { ord_work_mem_bytes() as u64 };
    let budget = wm.min(lim.max(0) as u64);
    // SAFETY: starts tuple block sort directly in Rust.
    unsafe {
        sift_rs_bsort_begin_tuple(
            o.cx.cast(),
            o.desc,
            nord as c_int,
            att.as_ptr(),
            op.as_ptr(),
            coll.as_ptr(),
            nf.as_ptr(),
            budget,
            -1,
            false,
            &mut o.sort,
            eb,
        )
    }
}

unsafe fn sort_groups(
    o: &mut SiftAggOrder,
    slot: *mut c_void,
    next: Option<SiftAggGroupNext>,
    arg: *mut c_void,
    is_band: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: begins block sort in `o.cx`.
    st_try!(unsafe { sort_begin(o, eb) });
    // Create per-group scratch context via `ORD_RANK_CXT_NEW`.
    let mut cx_io = CTgvIo::default();
    cx_io.p[0] = o.cx.cast();
    cx_io.p[1] = c"sift agg group order row".as_ptr().cast_mut().cast();
    // SAFETY: `ORD_RANK_CXT_NEW` creates an AllocSet context under `SIFT_HOST_TRY`.
    st_try!(unsafe {
        sift_tgv_order_op(sift_pg_agg_abi::pg_host::ORD_RANK_CXT_NEW, &mut cx_io, eb)
    });
    let row_cx = cx_io.p[1];
    // SAFETY: `o.spec` is valid.
    let nord = unsafe { (*o.spec).nord };
    let mut st;
    loop {
        let mut io = CTgvIo::default();
        io.p[0] = row_cx;
        io.p[1] = slot;
        io.p[2] = o.in_slot;
        io.p[3] = o.econtext;
        io.p[4] = o.expr.as_ptr().cast_mut().cast();
        io.p[5] = arg;
        io.i[0] = i64::from(o.natts);
        io.i[1] = i64::from(nord);
        io.u[0] = next.map_or(0, |f| f as usize as u64);
        io.b[0] = is_band;
        // SAFETY: evaluates next group + order expressions into `o.in_slot` inside `SIFT_HOST_TRY`.
        st = unsafe { sift_tgv_vx_op(VX_OP_GROUP_ORDER_STEP, &mut io, eb) };
        if st != SiftStatus::Ok || !io.b[1] {
            break;
        }
        // SAFETY: puts virtual slot into block sort.
        st = unsafe { sift_rs_bsort_put_slot(o.sort, o.in_slot, eb) };
        if st != SiftStatus::Ok {
            break;
        }
        o.groups += 1;
        // SAFETY: resets per-group scratch context.
        unsafe { mcxt_reset(row_cx) };
    }
    // SAFETY: deletes per-group scratch context.
    unsafe { mcxt_delete(row_cx) };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: finishes block sort.
    unsafe { sift_rs_bsort_finish(o.sort, eb) }
}

/// Runs ordered group sorting (`sift_agg_order_run`).
///
/// # Safety
/// All PostgreSQL pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_order_run(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    slot: *mut c_void,
    sweep: *mut c_void,
    next: Option<SiftAggGroupNext>,
    arg: *mut c_void,
) -> *mut SiftAggOrder {
    let mut out: *mut SiftAggOrder = ptr::null_mut();
    // SAFETY: executes inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut order = Box::new(SiftAggOrder {
                cx,
                spec,
                desc: ptr::null_mut(),
                sweep,
                batches: 0,
                spills: 0,
                sort: ptr::null_mut(),
                in_slot: ptr::null_mut(),
                out_slot: ptr::null_mut(),
                natts: 0,
                expr: [ptr::null_mut(); SIFT_AGG_MAX_TOPK_ITEMS],
                econtext: ptr::null_mut(),
                groups: 0,
            });
            let mut io = CTgvIo::default();
            io.p[0] = cx.cast();
            io.p[1] = spec.cast_mut().cast();
            io.p[2] = slot;
            io.p[3] = order.expr.as_mut_ptr().cast();
            st_try!(sift_tgv_vx_op(VX_OP_GROUP_ORDER_INIT, &mut io, eb));
            order.desc = io.p[4];
            order.in_slot = io.p[5];
            order.out_slot = io.u[0] as usize as *mut c_void;
            order.econtext = io.u[1] as usize as *mut c_void;
            order.natts = io.i[0] as c_int;
            if sweep.is_null() {
                st_try!(sort_groups(&mut order, slot, next, arg, false, eb));
            }
            out = Box::into_raw(order);
            SiftStatus::Ok
        });
    }
    out
}

/// Fetches the next ordered group tuple into `slot` (`sift_agg_order_next`).
///
/// # Safety
/// `o` and `slot` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_order_next(o: *mut SiftAggOrder, slot: *mut c_void) -> bool {
    let mut got = false;
    // SAFETY: executes inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let ord = &mut *o;
            loop {
                let mut has = false;
                if !ord.sort.is_null() {
                    st_try!(sift_rs_bsort_get_slot(
                        ord.sort,
                        true,
                        ord.out_slot,
                        &mut has,
                        eb
                    ));
                }
                if has {
                    break;
                }
                if ord.sweep.is_null() {
                    got = false;
                    return SiftStatus::Ok;
                }
                let mut sw = CTgvIo::default();
                sw.i[0] = 1; // sweep_next
                sw.p[0] = ord.sweep;
                st_try!(sift_tgv_vx_op(VX_OP_GROUP_ORDER_SWEEP, &mut sw, eb));
                let g = sw.p[1];
                if g.is_null() {
                    got = false;
                    return SiftStatus::Ok;
                }
                if !ord.sort.is_null() {
                    sift_bsort_end(ord.sort);
                    ord.sort = ptr::null_mut();
                }
                st_try!(sort_groups(ord, slot, None, g, true, eb));
                let mut done = CTgvIo::default();
                done.i[0] = 2; // sweep_done + spills
                done.p[0] = ord.sweep;
                done.p[1] = g;
                st_try!(sift_tgv_vx_op(VX_OP_GROUP_ORDER_SWEEP, &mut done, eb));
                ord.batches += 1;
                ord.spills = done.u[0];
            }
            let mut cp = CTgvIo::default();
            cp.p[0] = ord.out_slot;
            cp.p[1] = slot;
            cp.i[0] = i64::from(ord.natts);
            st_try!(sift_tgv_vx_op(VX_OP_GROUP_ORDER_NEXT_SLOT, &mut cp, eb));
            got = true;
            SiftStatus::Ok
        });
    }
    got
}

/// Ends ordered group sorting and frees `SiftAggOrder` (`sift_agg_order_end`).
///
/// # Safety
/// `o` must be a valid pointer returned by `sift_agg_order_run`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_order_end(o: *mut SiftAggOrder) {
    if o.is_null() {
        return;
    }
    // SAFETY: reclaims `Box<SiftAggOrder>` and releases PG resources inside `tgv_pg_rs_call`.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let ord = Box::from_raw(o);
            if !ord.sort.is_null() {
                sift_bsort_end(ord.sort);
            }
            let mut io = CTgvIo::default();
            io.p[0] = ord.sweep;
            io.p[1] = ord.in_slot;
            io.p[2] = ord.out_slot;
            io.p[3] = ord.econtext;
            sift_tgv_vx_op(VX_OP_GROUP_ORDER_END, &mut io, eb)
        });
    }
}

/// Starts a zone-order sweep when eligible (`sift_agg_order_sweep`).
///
/// # Safety
/// All PostgreSQL pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_order_sweep(
    spec: *const CSiftAggSpec,
    src: *const c_void,
    nsources: c_int,
    snap: *mut c_void,
    stats: *mut c_void,
    desc: *mut c_void,
) -> *mut c_void {
    let mut out: *mut c_void = ptr::null_mut();
    // SAFETY: executes inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let sp = &*spec;
            let first = sp.ord[0];
            let first_expr = match expr_of(sp, 0, eb) {
                Ok(p) => p,
                Err(st) => return st,
            };
            let mut meta = CTgvIo::default();
            meta.i[0] = 0; // query src->index != NULL and get_hash_memory_limit()
            meta.p[0] = src.cast_mut();
            st_try!(sift_tgv_vx_op(VX_OP_GROUP_ORDER_SWEEP, &mut meta, eb));
            let has_index = meta.b[0];
            let hash_limit = meta.f[0];
            if !group_order_sweep_eligible(
                sp.nord,
                nsources,
                has_index,
                !sp.ext.is_null(),
                sp.text_indexoid != 0,
                sp.nsets,
                first.pos,
                sp.nkeys,
                !first_expr.is_null(),
                f64::from(sp.groups_est),
                SWEEP_GROUP_BYTES,
                hash_limit,
            ) {
                return SiftStatus::Ok;
            }
            let mut lead: CSiftAggSweepLead = core::mem::zeroed();
            let key_ptr = sp.key.add(first.pos.max(0) as usize);
            if !sift_agg_sweep_lead_col(spec.cast(), key_ptr.cast(), first.pos, &mut lead) {
                return SiftStatus::Ok;
            }
            if lead.bin.is_null() {
                let mut sp_io = CTgvIo::default();
                sp_io.p[0] = src.cast_mut();
                sp_io.i[0] = i64::from(lead.attno);
                st_try!(sift_tgv_vx_op(VX_OP_GROUP_ORDER_SPREAD, &mut sp_io, eb));
                lead.value_rows = sp_io.f[0];
                if sp_io.b[0] && !group_order_column_spread_ok(sp_io.f[1] as f32, sp_io.u[0] as f64)
                {
                    return SiftStatus::Ok;
                }
            }
            let mut beg = CTgvIo::default();
            beg.i[0] = 3; // get_equality_op_for_ordering_op + sift_agg_sweep_begin
            beg.u[0] = u64::from(first.sortop);
            beg.b[0] = first.nulls_first;
            beg.p[0] = spec.cast_mut().cast();
            beg.p[1] = src.cast_mut();
            beg.p[2] = snap;
            beg.p[3] = stats;
            beg.p[4] = desc;
            beg.p[5] = (&raw mut lead).cast();
            st_try!(sift_tgv_vx_op(VX_OP_GROUP_ORDER_SWEEP, &mut beg, eb));
            out = beg.p[0];
            SiftStatus::Ok
        });
    }
    out
}

unsafe fn explain_groups_inner(
    spec: *const CSiftAggSpec,
    o: *const SiftAggOrder,
    mut spills: u64,
    es: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    if o.is_null() {
        return SiftStatus::Ok;
    }
    let mut em = CTgvIo::default();
    em.p[0] = es;
    // SAFETY: queries `es->analyze` and `es->format`.
    st_try!(unsafe { sift_tgv_vx_op(VX_OP_EXPLAIN_META, &mut em, eb) });
    if !em.b[0] {
        return SiftStatus::Ok;
    }
    // SAFETY: `o` and `spec` are valid.
    let (ord, sp) = unsafe { (&*o, &*spec) };
    if !ord.sweep.is_null() {
        spills = ord.spills;
    }
    if !em.b[1] {
        if ord.sweep.is_null() && !ord.sort.is_null() && unsafe { sift_bsort_spilled(ord.sort) } {
            // SAFETY: reads block sort stats.
            let st = unsafe { &*sift_bsort_stats(ord.sort) };
            let pairs: [(&core::ffi::CStr, u64); 12] = [
                (c"Sort Initial Runs", u64::from(st.initial_runs)),
                (c"Sort Peak Headers", u64::from(st.peak_headers)),
                (c"Sort Fan-in", u64::from(st.fan)),
                (c"Sort Budget", st.budget),
                (c"Sort Peak Bytes", st.peak_bytes),
                (c"Sort Input Buffer", st.input_buffer),
                (c"Sort Run Comparisons", st.run_comparisons),
                (c"Sort Merge Comparisons", st.merge_comparisons),
                (c"Sort Merge Rows", st.merge_rows),
                (c"Sort Run Bytes", st.run_bytes),
                (c"Sort Bytes Written", st.written),
                (c"Sort Bytes Read", st.read),
            ];
            for (lbl, val) in pairs {
                // SAFETY: emits EXPLAIN UInteger property.
                st_try!(unsafe { explain_uint(es, lbl.as_ptr(), ptr::null(), val, eb) });
            }
        }
        // SAFETY: emits structured group-order EXPLAIN properties in exact order.
        unsafe {
            for (lbl, val, is_int) in [
                (c"Groups Sorted".as_ptr(), ord.groups, false),
                (c"Group Sort Key Count".as_ptr(), sp.nord as u64, true),
                (
                    c"Group Output Batches".as_ptr(),
                    u64::from(ord.batches),
                    false,
                ),
                (c"Group Hash Table Spills".as_ptr(), spills, false),
            ] {
                let st = if is_int {
                    explain_int(es, lbl, ptr::null(), val as i64, eb)
                } else {
                    explain_uint(es, lbl, ptr::null(), val, eb)
                };
                st_try!(st);
            }
            return SiftStatus::Ok;
        }
    }
    let mut line = group_order_explain_text(ord.groups, sp.nord, ord.batches, spills);
    line.push('\0');
    // SAFETY: `line` is NUL-terminated.
    unsafe {
        explain_text(
            es,
            c"Group Order".as_ptr(),
            line.as_ptr().cast::<c_char>(),
            eb,
        )
    }
}

/// Emits EXPLAIN ANALYZE properties for ordered groups (`sift_agg_explain_groups`).
///
/// # Safety
/// `spec`, `o`, and `es` satisfy C-ABI contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_explain_groups(
    spec: *const CSiftAggSpec,
    o: *const SiftAggOrder,
    spills: u64,
    es: *mut c_void,
) {
    // SAFETY: `explain_groups_inner` drops all `String` locals before returning to `tgv_pg_rs_call`.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            explain_groups_inner(spec, o, spills, es, eb)
        });
    }
}
