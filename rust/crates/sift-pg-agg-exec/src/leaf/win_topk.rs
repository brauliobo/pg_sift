use crate::abi::vec::CSiftAggSlot64;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::cells::{
    SiftRsCellsDistUpdateArgs, SiftRsCellsUpdateArgs, sift_rs_cells_dist_update,
    sift_rs_cells_update,
};
use crate::group::topk::CSiftAggTopKItem;
use crate::leaf::first_cells::sift_r3_datum_copy_in;
use crate::leaf::grp_compact::group_compact_key_datums_rs;
use crate::leaf::grp_rec_out::group_key_datums_rs;

use crate::two::hash::{sift_rs_two_hash_next, sift_rs_two_hash_probe};
use crate::win::partsort::{CSiftAggBatch, CSiftAggSource, CSiftWinPsSpec, CSiftWinSpillOut};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostSlot, PgExprContext, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub unsafe fn sift_r3_tf_put_strview(
    data: *mut u8,
    r: u16,
    d: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::leaves::sift_pg_tf_put_strview(data.cast(), u64::from(r), d as u64, err) }
}
pub unsafe fn sift_r3_tf_datum_copy(
    d: usize,
    typbyval: bool,
    typlen: i16,
    out: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut res = 0u64;
        let st = sift_r3_datum_copy_in(ptr::null_mut(), d as u64, typbyval, typlen, &mut res, err);
        if st.is_ok() {
            *out = res as usize;
        }
        st
    }
}
#[derive(Debug)]
pub struct SiftR3TfFlushArgs {
    pub group: *mut u8,
    pub bs: *mut u8,
    pub n: u16,
    pub keyvec: *mut *mut u8,
    pub argvec: *mut *mut u8,
    pub bcx: *mut u8,
    pub econtext: *mut PgExprContext,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_tf_flush(
    SiftR3TfFlushArgs {
        group,
        bs,
        n,
        keyvec,
        argvec,
        bcx,
        econtext,
        err,
    }: SiftR3TfFlushArgs,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            let bs = &mut *bs.cast::<crate::abi::vec::CSiftBatchSel>();
            let n = n;
            bs.mask = [0u64; sift_vec::VEC_WORDS];
            let full = (n / 64) as usize;
            for w in 0..full {
                bs.mask[w] = u64::MAX;
            }
            if (n % 64) != 0 {
                bs.mask[full] = (1u64 << (n % 64)) - 1;
            }
            bs.n_raw = n;
            bs.n_active = n;
            bs.all_active = true;
            bs.has_sel = false;
            crate::host::sift_agg_group_update(group.cast(), bs, keyvec.cast(), argvec.cast());
            crate::pg::externs::MemoryContextReset(bcx.cast());
            let _ =
                crate::abi::pg_leaves::plan_op(11, &[0, crate::abi::pg_leaves::p_u64(econtext)]);
        })
    }
}
pub(crate) unsafe fn eval_fold_expr(
    econtext: *mut PgExprContext,
    scantuple: *mut u8,
    outertuple: *mut u8,
    expr: *mut sift_abi::PgNode,
    reset_after: bool,
) -> Result<(usize, bool), sift_host::SiftError> {
    let mut datum = 0;
    let mut null_flag = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_tf_eval_expr(
                econtext.cast(),
                scantuple.cast(),
                outertuple.cast(),
                expr.cast(),
                u64::from(reset_after),
                &mut datum,
                &mut null_flag,
                eb,
            )
        })?
    };
    Ok((datum as usize, null_flag != 0))
}
pub unsafe fn sift_r3_tf_slot_getattr(
    slot: *mut HostSlot,
    attno: c_int,
    out_val: *mut usize,
    out_null: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut datum = 0;
    let mut null_flag = 0;
    let st = unsafe {
        super::leaves::sift_pg_tf_slot_getattr(
            i64::from(attno),
            slot.cast(),
            &mut datum,
            &mut null_flag,
            err,
        )
    };
    if st.is_ok() {
        unsafe {
            *out_val = datum as usize;
            *out_null = null_flag != 0;
        }
    }
    st
}
pub unsafe fn sift_r3_tf_set_outer_tuple(econtext: *mut PgExprContext, spine: *mut u8) {
    unsafe { crate::leaf::set_outer_tuple(econtext.cast(), spine) };
}
pub unsafe fn sift_r3_tf_merge_dist(
    group: *mut u8,
    distinct: c_int,
    keyvec: *const *mut u8,
    dist_arg: *mut u8,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_rs_cells_dist_update(SiftRsCellsDistUpdateArgs {
            g: group.cast(),
            aggs_ptr: &distinct,
            naggs: 1,
            bs_in: ptr::null(),
            all_n: n,
            use_all_rows: true,
            keyvec: keyvec.cast(),
            argvec_in: ptr::null(),
            single_dist_arg: dist_arg.cast(),
            eval_fclause_mask: 0,
            err,
        })
    }
}
pub unsafe fn sift_r3_tf_merge_cells(
    group: *mut u8,
    keyvec: *const *mut u8,
    acc: *const u8,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_rs_cells_update(SiftRsCellsUpdateArgs {
            g: group.cast(),
            bs_in: ptr::null(),
            all_n: n,
            use_all_rows: true,
            keyvec: keyvec.cast(),
            argvec: ptr::null(),
            acc: acc.cast(),
            eval_fclause_mask: 0,
            agg_mode: ptr::null(),
            err,
        })
    }
}
pub unsafe fn sift_r3_tf_group_finish(group: *mut u8, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            crate::host::sift_agg_group_finish(group.cast());
        })
    }
}
pub unsafe fn sift_r3_tf_alloc_outer_spec(
    spec: *const sift_abi::handles::SiftAggSpec,
    cx: *mut sift_abi::HostMemCtx,
    out_spec: *mut *mut u8,
    out_aggs: *mut *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                let result_spec: *mut u8;
                let result_aggs: *mut u8;
                let spec = &*spec.cast_mut().cast::<crate::abi::spec::CSiftAggSpec>();
                let os = crate::abi::pg_sys::MemoryContextAlloc(
                    cx.cast(),
                    core::mem::size_of::<crate::abi::spec::CSiftAggSpec>(),
                )
                .cast::<crate::abi::spec::CSiftAggSpec>();
                let naggs = spec.naggs.max(1) as usize;
                let oa = crate::abi::pg_sys::MemoryContextAlloc(
                    cx.cast(),
                    naggs * core::mem::size_of::<crate::abi::spec::CSiftAggCall>(),
                )
                .cast::<crate::abi::spec::CSiftAggCall>();
                ptr::copy_nonoverlapping(spec, os, 1);
                ptr::copy_nonoverlapping(spec.agg, oa, naggs);
                result_spec = os.cast();
                result_aggs = oa.cast();
                (result_spec, result_aggs)
            },
            |(result_spec, result_aggs)| {
                *out_spec = result_spec;
                *out_aggs = result_aggs;
            },
        )
    }
}
pub unsafe fn sift_r3_tf_exec_arm_next(
    arm: *mut u8,
    out_slot: &mut *mut HostSlot,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::leaf::rows_th::sift_r3_th_exec_proc_node(arm.cast(), out_slot, err) }
}
pub unsafe fn sift_r3_tf_hash_probe(
    hash: *mut u8,
    cell: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_two_hash_probe(hash.cast(), cell.cast(), err) }
}
pub unsafe fn sift_r3_tf_hash_next(
    hash: *mut u8,
    out_spine: &mut *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_two_hash_next(hash.cast(), core::ptr::from_mut(out_spine).cast(), err) }
}
pub unsafe fn sift_r3_tf_run_raw(
    ist: *mut u8,
    src: *mut u8,
    group: *mut u8,
    keys: *mut u8,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            let ist = crate::abi::state::agg_state_tail(ist.cast());
            let src = &*src.cast::<crate::abi::win_topn::CSiftAggScanSrc>();
            let cx = crate::host::sift_mem_allocset_create(
                crate::pg::externs::CurrentMemoryContext,
                c"sift agg two raw pass".as_ptr(),
            );
            let saved = crate::pg::externs::CurrentMemoryContext;
            crate::pg::externs::CurrentMemoryContext = cx.cast();
            if !ist.star.is_null() {
                crate::host::sift_agg_star_open_raw(ist.star.cast());
            }
            let f: unsafe extern "C" fn(
                *const crate::abi::spec::CSiftAggSpec,
                *mut crate::group::abi::CSiftAggGroup,
                *mut u8,
                *mut u8,
                *mut u8,
                core::ffi::c_int,
                *mut u8,
                *const u8,
                *mut crate::abi::spec::CSiftAggScanStats,
                *mut u8,
            ) = crate::abi::pg_leaves::fn_ptr((*(*src.ops).jsonb).unnest_run.cast());
            loop {
                f(
                    src.spec,
                    group.cast(),
                    src.heap.cast(),
                    src.index.cast(),
                    keys,
                    nkeys,
                    snap.cast(),
                    src.router.cast(),
                    &raw mut ist.stats,
                    ist.star.cast(),
                );
                crate::pg::externs::MemoryContextReset(cx.cast());
                if ist.star.is_null() || !crate::host::sift_agg_star_next_raw(ist.star.cast()) {
                    break;
                }
            }
            crate::pg::externs::CurrentMemoryContext = saved;
            sift_pg_base::abi::externs::MemoryContextDelete(cx.cast());
        })
    }
}
pub unsafe fn sift_r3_ps_collate_is_c(collid: u32) -> bool {
    unsafe { crate::leaf::collate_is_c(i64::from(collid)) != 0 }
}
pub unsafe fn sift_r3_ps_varstr_cmp(
    va: *const u8,
    alen: i32,
    vb: *const u8,
    blen: i32,
    collid: u32,
    cmp_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                i64::from(crate::abi::pg_sys::varstr_cmp(
                    va.cast_mut().cast(),
                    i64::from(alen) as core::ffi::c_int,
                    vb.cast_mut().cast(),
                    i64::from(blen) as core::ffi::c_int,
                    collid,
                ))
            },
            |value| *cmp_out = value as i32,
        )
    }
}
pub unsafe fn sift_r3_ps_datum_cmp(
    cmp_fn: *mut u8,
    collid: u32,
    va: u64,
    vb: u64,
    cmp_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                i64::from(
                    crate::abi::pg_sys::FunctionCall2Coll(cmp_fn.cast(), collid, va, vb) as i32,
                )
            },
            |value| *cmp_out = value as i32,
        )
    }
}
pub(crate) unsafe fn datum_column(
    cx: *mut HostMemCtx,
    typid: u32,
) -> Result<(i16, bool, *mut u8), sift_host::SiftError> {
    let mut length = 0;
    let mut compare = core::ptr::null_mut();
    let mut by_value = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_ps_init_datum_col(
                &mut length,
                cx.cast(),
                &mut compare,
                u64::from(typid),
                &mut by_value,
                eb,
            )
        })?
    };
    Ok((length as i16, by_value != 0, compare.cast()))
}
pub unsafe fn sift_r3_ps_src_next(
    s: *mut CSiftAggSource,
    out: *mut CSiftAggBatch,
    got_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                let next_fn: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool =
                    *s.cast::<unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool>();
                u64::from(next_fn(s.cast(), out.cast()))
            },
            |got| *got_out = got != 0,
        )
    }
}
pub unsafe fn sift_r3_ps_src_close(s: *mut CSiftAggSource) {
    unsafe { crate::leaf::ps_src_close(s.cast()) };
}
pub unsafe fn sift_r3_ps_spill_begin(
    cx: *mut HostMemCtx,
    spec: *const CSiftWinPsSpec,
    max_bytes: u64,
    out: &mut *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || crate::win::spill_run::sift_win_spill_begin(cx, spec.cast_mut(), max_bytes).cast(),
            |value| *out = value,
        )
    }
}
pub unsafe fn sift_r3_ps_spill_put(
    sp: *mut sift_abi::handles::SiftAggSpec,
    tag: u64,
    state: *const u8,
    cell: *const *const u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::common::status(
            crate::win::spill_run::sift_win_spill_put(sp.cast(), tag, state, cell.cast()),
            err,
        )
    }
}
pub unsafe fn sift_r3_ps_spill_sort(
    sp: *mut sift_abi::handles::SiftAggSpec,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::try_pg_err(err, || {
            crate::win::spill_run::sift_win_spill_sort(sp.cast());
        })
    }
}
pub unsafe fn sift_r3_ps_spill_read(
    sp: *mut sift_abi::handles::SiftAggSpec,
    m: u16,
    out: *mut CSiftWinSpillOut,
    got_out: &mut u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || crate::win::spill_run::sift_win_spill_read(sp.cast(), m, out),
            |got| *got_out = got,
        )
    }
}
pub unsafe fn sift_r3_ps_spill_end(sp: *mut sift_abi::handles::SiftAggSpec) {
    unsafe { crate::leaf::ps_spill_end(sp.cast()) };
}
unsafe extern "C" {
    pub fn sift_r3_ps_vtable(
        next_out: *mut Option<
            unsafe extern "C" fn(*mut CSiftAggSource, *mut CSiftAggBatch) -> bool,
        >,
        fetch_out: *mut Option<
            unsafe extern "C" fn(
                *mut CSiftAggSource,
                u64,
                *const i16,
                i32,
                *mut u64,
                *mut bool,
            ) -> bool,
        >,
        close_out: *mut Option<unsafe extern "C" fn(*mut CSiftAggSource)>,
    );
}
pub unsafe fn sift_r3_gtopk_work_budget() -> u64 {
    unsafe { crate::leaf::work_budget() }
}
pub unsafe fn sift_r3_gtopk_init_pg(
    cx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    nitems: i32,
    items: *const CSiftAggTopKItem,
) -> Result<(i32, *mut u8), SiftError> {
    let mut attributes = 0;
    let mut support = core::ptr::null_mut();
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_gtopk_init(
                i64::from(nitems),
                &mut attributes,
                cx.cast(),
                desc,
                items.cast_mut().cast(),
                &mut support,
                eb,
            )
        })?
    };
    Ok((attributes as i32, support.cast()))
}
pub unsafe fn sift_r3_gtopk_ssup_at(ssup: *mut u8, i: i32) -> *mut u8 {
    unsafe { (crate::leaf::gtopk_ssup_at(ssup, i64::from(i)) as usize as *mut u8).cast() }
}
pub unsafe fn sift_r3_gtopk_cmp_item(
    ssup: *mut u8,
    i: i32,
    va: u64,
    a_null: bool,
    vb: u64,
    b_null: bool,
) -> Result<i32, SiftError> {
    let mut gtopk_cmp_index1 = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_gtopk_cmp(
                i64::from(i),
                &mut gtopk_cmp_index1,
                ssup.cast(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                0,
                va,
                u64::from(a_null),
                vb,
                u64::from(b_null),
                eb,
            )
        })?
    };
    let cmp = gtopk_cmp_index1;
    Ok(cmp as i32)
}
struct GtopkCmpCbArgs<'a0> {
    sub_op: u64,
    cb: *mut u8,
    ctx: *mut u8,
    i: i32,
    worst: u64,
    worst_null: bool,
    order: *mut u8,
    cmp_out: *mut i32,
    err: &'a0 mut SiftErrBuf,
}
unsafe fn gtopk_cmp_cb(
    GtopkCmpCbArgs {
        sub_op,
        cb,
        ctx,
        i,
        worst,
        worst_null,
        order,
        cmp_out,
        err,
    }: GtopkCmpCbArgs<'_>,
) -> SiftStatus {
    let mut gtopk_cmp_index1 = 0;
    unsafe {
        let status = super::leaves::sift_pg_gtopk_cmp(
            i64::from(i),
            &mut gtopk_cmp_index1,
            cb.cast(),
            ctx.cast(),
            order.cast(),
            sub_op,
            worst,
            u64::from(worst_null),
            0,
            0,
            err,
        );
        if status.is_ok() {
            *cmp_out = {
                let value = gtopk_cmp_index1;
                value as i32
            };
        }
        status
    }
}
pub struct SiftR3GtopkCallCompareArgs<'a0> {
    pub compare: unsafe extern "C" fn(*mut c_void, i32, u64, bool, *mut c_void) -> i32,
    pub ctx: *mut u8,
    pub i: i32,
    pub worst: u64,
    pub worst_null: bool,
    pub order: *mut u8,
    pub cmp_out: *mut i32,
    pub err: &'a0 mut SiftErrBuf,
}
impl core::fmt::Debug for SiftR3GtopkCallCompareArgs<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftR3GtopkCallCompareArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_r3_gtopk_call_compare(
    SiftR3GtopkCallCompareArgs {
        compare,
        ctx,
        i,
        worst,
        worst_null,
        order,
        cmp_out,
        err,
    }: SiftR3GtopkCallCompareArgs<'_>,
) -> SiftStatus {
    unsafe {
        gtopk_cmp_cb(GtopkCmpCbArgs {
            sub_op: 1,
            cb: (compare as *const ()).cast_mut().cast(),
            ctx,
            i,
            worst,
            worst_null,
            order,
            cmp_out,
            err,
        })
    }
}
pub struct SiftR3GtopkCallValueCmpArgs<'a0> {
    pub value: unsafe extern "C" fn(*mut c_void, i32, *mut bool) -> u64,
    pub ctx: *mut u8,
    pub i: i32,
    pub worst: u64,
    pub worst_null: bool,
    pub order: *mut u8,
    pub cmp_out: *mut i32,
    pub err: &'a0 mut SiftErrBuf,
}
impl core::fmt::Debug for SiftR3GtopkCallValueCmpArgs<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftR3GtopkCallValueCmpArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_r3_gtopk_call_value_cmp(
    SiftR3GtopkCallValueCmpArgs {
        value,
        ctx,
        i,
        worst,
        worst_null,
        order,
        cmp_out,
        err,
    }: SiftR3GtopkCallValueCmpArgs<'_>,
) -> SiftStatus {
    unsafe {
        gtopk_cmp_cb(GtopkCmpCbArgs {
            sub_op: 2,
            cb: (value as *const ()).cast_mut().cast(),
            ctx,
            i,
            worst,
            worst_null,
            order,
            cmp_out,
            err,
        })
    }
}
pub unsafe fn sift_r3_gtopk_row_bytes(
    desc: *mut sift_abi::PgTupleDesc,
    values: *const u64,
    isnull: *const bool,
) -> Result<u64, SiftError> {
    let mut gtopk_row_value1 = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_gtopk_row(
                desc,
                values.cast_mut().cast(),
                isnull.cast_mut().cast(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                0,
                &mut gtopk_row_value1,
                eb,
            )
        })?
    };
    let size = gtopk_row_value1;
    Ok(size)
}
pub unsafe fn sift_r3_gtopk_pack_row(
    desc: *mut sift_abi::PgTupleDesc,
    values: *const u64,
    isnull: *const bool,
    dst_values: *mut u64,
    dst_isnull: *mut bool,
    vbuf: *mut u8,
) -> Result<(), SiftError> {
    let mut gtopk_row_value1 = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_gtopk_row(
                desc,
                values.cast_mut().cast(),
                isnull.cast_mut().cast(),
                dst_values.cast(),
                dst_isnull.cast(),
                vbuf.cast(),
                1,
                &mut gtopk_row_value1,
                eb,
            )
        })?;
    }
    Ok(())
}
pub unsafe fn sift_r3_gtopk_sort_begin(
    cx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    nitems: i32,
    items: *const CSiftAggTopKItem,
    k: u32,
    ties: bool,
) -> Result<(*mut sift_abi::handles::Tuplesortstate, *mut u8, *mut u8), SiftError> {
    let mut sort = core::ptr::null_mut();
    let mut input = core::ptr::null_mut();
    let mut output = core::ptr::null_mut();
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_gtopk_sort_init(
                i64::from(nitems),
                cx.cast(),
                desc,
                items.cast_mut().cast(),
                &mut sort,
                &mut input,
                &mut output,
                u64::from(k),
                u64::from(ties),
                eb,
            )
        })?
    };
    Ok((sort.cast(), input.cast(), output.cast()))
}
pub unsafe fn sift_r3_gtopk_sort_put(
    sort: *mut sift_abi::handles::Tuplesortstate,
    in_slot: *mut u8,
    natts: i32,
    values: *const u64,
    isnull: *const bool,
) -> Result<(), SiftError> {
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_gtopk_sort_put(
                i64::from(natts),
                sort.cast(),
                in_slot.cast(),
                values.cast_mut().cast(),
                isnull.cast_mut().cast(),
                eb,
            )
        })?;
    }
    Ok(())
}
pub unsafe fn sift_r3_gtopk_sort_next(
    sort: *mut sift_abi::handles::Tuplesortstate,
    out_slot: *mut u8,
) -> Result<(*const u64, *const bool), SiftError> {
    let mut values = core::ptr::null_mut();
    let mut nulls = core::ptr::null_mut();
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_gtopk_sort_get(
                sort.cast(),
                out_slot.cast(),
                &mut values,
                &mut nulls,
                eb,
            )
        })?
    };
    Ok((values.cast(), nulls.cast()))
}
pub unsafe fn sift_r3_gtopk_sort_end(
    sort: *mut sift_abi::handles::Tuplesortstate,
    in_slot: *mut u8,
    out_slot: *mut u8,
) {
    unsafe {
        crate::leaf::gtopk_sort_end(sort.cast(), in_slot);
        crate::leaf::release_slot(out_slot);
    }
}
pub unsafe fn sift_r3_topk_run_init_pg(
    cx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
) -> Result<(i32, *mut HostMemCtx), SiftError> {
    let mut natts = 0;
    let mut mcxt_create_ptr1 = desc;
    let mut context = core::ptr::null_mut();
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_mcxt_create(
                4,
                &mut natts,
                cx.cast(),
                &mut mcxt_create_ptr1,
                &mut context,
                eb,
            )
        })?
    };
    Ok((natts as i32, context.cast()))
}
pub unsafe fn sift_r3_topk_tmp_release(tmp: *mut HostMemCtx, uses: *mut u32) {
    unsafe { crate::leaf::topk_tmp_release(tmp.cast(), uses.cast()) };
}
pub unsafe fn sift_r3_topk_having(
    qual: *mut sift_abi::PgList,
    ec: *mut u8,
    slot: *mut sift_abi::HostSlot,
    natts: i32,
    values: *const u64,
    isnull: *const bool,
) -> Result<bool, SiftError> {
    let mut ok = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_topk_having(
                i64::from(natts),
                qual.cast(),
                ec.cast(),
                slot,
                values.cast_mut().cast(),
                isnull.cast_mut().cast(),
                &mut ok,
                eb,
            )
        })?
    };
    Ok(ok != 0)
}
pub unsafe fn sift_r3_topk_cand_keys(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    slot: *const CSiftAggSlot64,
    cslot: *const u64,
    values: *mut u64,
    isnull: *mut bool,
    want: u32,
) -> Result<(), SiftError> {
    unsafe {
        if !cslot.is_null() {
            group_compact_key_datums_rs(g, set, cslot, values, isnull, want)
        } else {
            group_key_datums_rs(g, set, &(*set).ht, &*slot, values, isnull, want)
        }
    }
}
