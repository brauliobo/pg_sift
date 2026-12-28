use crate::c::sift_host_limit_get;
use crate::hooks::{
    explain_int, explain_text, explain_uint, mcxt_delete, mcxt_reset, ord_work_mem_bytes,
    sift_agg_sweep_lead_col,
};
use crate::plan::consts::MAX_ALLOC_SIZE_WORD as MAX_ALLOC_SIZE;
use crate::plan::order::bsort::{
    CSiftBlockSort, SiftRsBsortBeginTupleArgs, sift_bsort_end, sift_bsort_spilled,
    sift_bsort_stats, sift_rs_bsort_begin_tuple, sift_rs_bsort_finish, sift_rs_bsort_put_slot,
};
use crate::plan::order::bsort_cursor::sift_rs_bsort_get_slot;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, PgExplainState, PgExprContext, SiftErrBuf, SiftStatus};
use sift_col_am::osa::{
    GroupOrderSweepEligibleArgs, group_order_column_spread_ok, group_order_explain_text,
    group_order_sort_attnos, group_order_sweep_eligible,
};
use sift_pg_agg_abi::acc_sweep::CSiftAggSweepLead;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_AGG_MAX_TOPK_ITEMS};
use sift_pg_agg_abi::externs::sift_apc_rank_cxt_new;
use sift_pg_agg_exec::shared::externs::vector as vx;
pub use sift_pg_agg_exec::shared::plan::group_order::SWEEP_GROUP_BYTES;
use sift_pg_base::pg::frame::pg_rs_call as tgv_pg_rs_call;
use sift_pg_core::st_try;
pub type SiftAggGroupNext = unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool;
#[derive(Debug)]
pub struct SiftAggOrder {
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    desc: *mut sift_abi::PgTupleDesc,
    sweep: *mut sift_abi::PgNode,
    batches: u32,
    spills: u64,
    sort: *mut CSiftBlockSort,
    in_slot: *mut sift_abi::PgNode,
    out_slot: *mut sift_abi::PgNode,
    natts: c_int,
    expr: [*mut sift_abi::PgNode; SIFT_AGG_MAX_TOPK_ITEMS],
    econtext: *mut PgExprContext,
    groups: u64,
}
unsafe fn expr_of(
    spec: &CSiftAggSpec,
    idx: usize,
) -> Result<*mut sift_abi::handles::Expr, SiftStatus> {
    if spec.ord_expr.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut nth_item = core::ptr::null_mut();
    let st = unsafe { vx::sift_vx_nth(spec.ord_expr.cast(), idx as i64, &raw mut nth_item) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(nth_item.cast())
}
unsafe fn sort_begin(o: &mut SiftAggOrder, eb: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let spec = { &*o.spec };
        let nord = (spec.nord.max(0) as usize).min(SIFT_AGG_MAX_TOPK_ITEMS);
        let mut att = [0i16; SIFT_AGG_MAX_TOPK_ITEMS];
        let mut op = [0u32; SIFT_AGG_MAX_TOPK_ITEMS];
        let mut coll = [0u32; SIFT_AGG_MAX_TOPK_ITEMS];
        let mut nf = [false; SIFT_AGG_MAX_TOPK_ITEMS];
        let mut has_expr = [false; SIFT_AGG_MAX_TOPK_ITEMS];
        let mut ord_pos = [0i32; SIFT_AGG_MAX_TOPK_ITEMS];
        for i in 0..nord {
            let ex = match { expr_of(spec, i) } {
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
        let lim = { sift_host_limit_get(c"bsort_bytes".as_ptr(), (MAX_ALLOC_SIZE / 4) as i64) };
        let wm = { ord_work_mem_bytes() as u64 };
        let budget = wm.min(lim.max(0) as u64);
        {
            sift_rs_bsort_begin_tuple(SiftRsBsortBeginTupleArgs {
                parent: o.cx.cast(),
                desc: o.desc,
                nkeys: nord as c_int,
                attnos: att.as_ptr(),
                sortops: op.as_ptr(),
                collations: coll.as_ptr(),
                nulls_first: nf.as_ptr(),
                budget,
                bound: -1,
                random_access: false,
                out: &mut o.sort,
                err: eb,
            })
        }
    }
}
unsafe fn sort_groups(
    o: &mut SiftAggOrder,
    slot: *mut sift_abi::HostSlot,
    next: Option<SiftAggGroupNext>,
    arg: *mut sift_abi::PgNode,
    is_band: bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        st_try!({ sort_begin(o, eb) });
        let mut context = core::ptr::null_mut();
        st_try!({
            sift_apc_rank_cxt_new(
                o.cx.cast(),
                c"sift agg group order row".as_ptr(),
                &mut context,
                eb,
            )
        });
        let row_cx = context;
        let nord = { (*o.spec).nord };
        let mut st;
        loop {
            let mut step_result: bool = Default::default();
            st = {
                vx::sift_vx_step(
                    row_cx,
                    slot.cast(),
                    o.in_slot.cast(),
                    o.econtext.cast(),
                    o.expr.as_ptr().cast_mut().cast(),
                    arg.cast(),
                    i64::from(o.natts),
                    i64::from(nord),
                    is_band,
                    next.map_or(0, |f| f as usize as u64),
                    &raw mut step_result,
                    eb,
                )
            };
            if st != SiftStatus::Ok || !step_result {
                break;
            }
            st = sift_rs_bsort_put_slot(o.sort, o.in_slot.cast(), eb);
            if st != SiftStatus::Ok {
                break;
            }
            o.groups += 1;
            {
                mcxt_reset(row_cx.cast())
            };
        }
        {
            mcxt_delete(row_cx.cast())
        };
        if st != SiftStatus::Ok {
            return st;
        }
        sift_rs_bsort_finish(o.sort, eb)
    }
}
pub unsafe extern "C" fn sift_agg_order_run(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    slot: *mut sift_abi::HostSlot,
    sweep: *mut sift_abi::handles::SiftAggSweep,
    next: Option<SiftAggGroupNext>,
    arg: *mut c_void,
) -> *mut SiftAggOrder {
    let mut out: *mut SiftAggOrder = ptr::null_mut();
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut order = Box::new(SiftAggOrder {
                cx,
                spec,
                desc: ptr::null_mut(),
                sweep: sweep.cast(),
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
            let mut order_desc: *mut u8 = core::ptr::null_mut();
            let mut order_input: *mut u8 = core::ptr::null_mut();
            let mut order_minimal: u64 = Default::default();
            let mut order_context: u64 = Default::default();
            let mut order_count: i64 = Default::default();
            st_try!(vx::sift_vx_order(
                cx.cast(),
                spec.cast_mut().cast(),
                slot.cast(),
                order.expr.as_mut_ptr().cast(),
                (&raw mut order_desc).cast(),
                (&raw mut order_input).cast(),
                &raw mut order_minimal,
                &raw mut order_context,
                &raw mut order_count,
                eb
            ));
            order.desc = order_desc.cast();
            order.in_slot = order_input.cast();
            order.out_slot = core::ptr::with_exposed_provenance_mut(order_minimal as usize);
            order.econtext = order_context as usize as *mut PgExprContext;
            order.natts = order_count as c_int;
            if sweep.is_null() {
                st_try!(sort_groups(
                    &mut order,
                    slot.cast(),
                    next,
                    arg.cast(),
                    false,
                    eb
                ));
            }
            out = Box::into_raw(order);
            SiftStatus::Ok
        });
    }
    out
}
pub unsafe extern "C" fn sift_agg_order_next(
    o: *mut SiftAggOrder,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    let mut got = false;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let ord = &mut *o;
            loop {
                let mut has = false;
                if !ord.sort.is_null() {
                    st_try!(sift_rs_bsort_get_slot(
                        ord.sort,
                        true,
                        ord.out_slot.cast(),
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
                let mut next_result: *mut u8 = core::ptr::null_mut();
                st_try!(vx::sift_vx_next(
                    ord.sweep.cast(),
                    (&raw mut next_result).cast(),
                    eb
                ));
                let g = next_result;
                if g.is_null() {
                    got = false;
                    return SiftStatus::Ok;
                }
                if !ord.sort.is_null() {
                    sift_bsort_end(ord.sort);
                    ord.sort = ptr::null_mut();
                }
                st_try!(sort_groups(ord, slot.cast(), None, g.cast(), true, eb));
                let mut done_spills: u64 = Default::default();
                st_try!(vx::sift_vx_done(
                    ord.sweep.cast(),
                    g.cast(),
                    &raw mut done_spills,
                    eb
                ));
                ord.batches += 1;
                ord.spills = done_spills;
            }
            st_try!(vx::sift_vx_slot(
                ord.out_slot.cast(),
                slot.cast(),
                i64::from(ord.natts),
                eb
            ));
            got = true;
            SiftStatus::Ok
        });
    }
    got
}
pub unsafe extern "C" fn sift_agg_order_end(o: *mut SiftAggOrder) {
    if o.is_null() {
        return;
    }
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let ord = Box::from_raw(o);
            if !ord.sort.is_null() {
                sift_bsort_end(ord.sort);
            }
            vx::sift_vx_end(
                ord.sweep.cast(),
                ord.in_slot.cast(),
                ord.out_slot.cast(),
                ord.econtext.cast(),
                eb,
            )
        });
    }
}
pub unsafe extern "C" fn sift_agg_order_sweep(
    spec: *const CSiftAggSpec,
    src: *const u8,
    nsources: c_int,
    snap: *mut sift_abi::HostSnap,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    desc: *mut sift_abi::PgTupleDesc,
) -> *mut sift_abi::handles::SiftAggSweep {
    let mut out: *mut sift_abi::PgNode = ptr::null_mut();
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let sp = &*spec;
            let first = sp.ord[0];
            let first_expr = match expr_of(sp, 0) {
                Ok(p) => p,
                Err(st) => return st,
            };
            let mut meta_indexed: bool = Default::default();
            let mut meta_limit: f64 = Default::default();
            st_try!(vx::sift_vx_meta(
                src.cast_mut().cast(),
                &raw mut meta_indexed,
                &raw mut meta_limit
            ));
            let has_index = meta_indexed;
            let hash_limit = meta_limit;
            if !group_order_sweep_eligible(GroupOrderSweepEligibleArgs {
                nord: sp.nord,
                nsources,
                has_index,
                has_ext: !sp.ext.is_null(),
                has_text_index: sp.text_indexoid != 0,
                nsets: sp.nsets,
                first_pos: first.pos,
                nkeys: sp.nkeys,
                has_first_expr: !first_expr.is_null(),
                groups_est: f64::from(sp.groups_est),
                sweep_group_bytes: SWEEP_GROUP_BYTES,
                hash_mem_limit: hash_limit,
            }) {
                return SiftStatus::Ok;
            }
            let mut lead = CSiftAggSweepLead::default();
            let key_ptr = sp.key.add(first.pos.max(0) as usize);
            if !sift_agg_sweep_lead_col(spec.cast(), key_ptr.cast(), first.pos, &mut lead) {
                return SiftStatus::Ok;
            }
            if lead.bin.is_null() {
                let mut spread_freq: f64 = Default::default();
                let mut spread_distinct: f64 = Default::default();
                let mut spread_found: bool = Default::default();
                let mut spread_rows: u64 = Default::default();
                st_try!(vx::sift_vx_spread(
                    src.cast_mut().cast(),
                    i64::from(lead.attno),
                    &raw mut spread_freq,
                    &raw mut spread_distinct,
                    &raw mut spread_found,
                    &raw mut spread_rows,
                    eb
                ));
                lead.value_rows = spread_freq;
                if spread_found
                    && !group_order_column_spread_ok(spread_distinct as f32, spread_rows as f64)
                {
                    return SiftStatus::Ok;
                }
            }
            let mut begin_handle: *mut sift_abi::PgNode = spec.cast_mut().cast();
            st_try!(vx::sift_vx_begin(
                (&raw mut begin_handle).cast(),
                src.cast_mut().cast(),
                snap,
                stats.cast(),
                desc.cast(),
                (&raw mut lead).cast(),
                u64::from(first.sortop),
                first.nulls_first,
                eb
            ));
            out = begin_handle;
            SiftStatus::Ok
        });
    }
    out.cast()
}
unsafe fn explain_groups_inner(
    spec: *const CSiftAggSpec,
    o: *const SiftAggOrder,
    mut spills: u64,
    es: *mut PgExplainState,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if o.is_null() {
            return SiftStatus::Ok;
        }
        let mut explain_analyze: bool = Default::default();
        let mut explain_text_format: bool = Default::default();
        let mut explain_verbose: bool = Default::default();
        st_try!({
            vx::sift_vx_explain(
                es,
                &raw mut explain_analyze,
                &raw mut explain_text_format,
                &raw mut explain_verbose,
            )
        });
        if !explain_analyze {
            return SiftStatus::Ok;
        }
        let (ord, sp) = { (&*o, &*spec) };
        if !ord.sweep.is_null() {
            spills = ord.spills;
        }
        if !explain_text_format {
            if ord.sweep.is_null() && !ord.sort.is_null() && { sift_bsort_spilled(ord.sort) } {
                let st = { &*sift_bsort_stats(ord.sort) };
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
                    st_try!({ explain_uint(es, lbl.as_ptr(), ptr::null(), val, eb) });
                }
            }
            {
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
        {
            explain_text(
                es,
                c"Group Order".as_ptr(),
                line.as_ptr().cast::<c_char>(),
                eb,
            )
        }
    }
}
pub unsafe extern "C" fn sift_agg_explain_groups(
    spec: *const CSiftAggSpec,
    o: *const SiftAggOrder,
    spills: u64,
    es: *mut PgExplainState,
) {
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            explain_groups_inner(spec, o, spills, es, eb)
        });
    }
}
