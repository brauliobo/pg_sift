use crate::hooks::{
    sift_agg_key_expr_reset, sift_agg_par_node_summary, sift_agg_rows_finish, sift_agg_rows_next, sift_agg_rows_skip,
    sift_agg_star_close, sift_agg_star_one_pass, sift_mem_allocset_create_export as sift_mem_allocset_create,
    sift_mem_allocset_exact_create_export as sift_mem_allocset_exact_create, sift_rec_distinct_count, sift_rec_merge,
    sift_rec_merge_state,
};
use crate::pg::NodeOpt;
use crate::plan::fuse::scope;
use crate::plan::order::bsort::{SiftBsRawCmp, bsort_begin_raw_impl, bsort_mut};
use crate::plan::scope::route_cache::CSiftAggScopeRoute;
use crate::plan::scope::route_plan;
use crate::plan::star::host::key_filters;
use core::ffi::c_void;
use core::ptr;
use sift_abi::handles::{SiftAggBudget, SiftAggFuseCohort, SiftAggState};
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{
    FunctionCall1Coll, FunctionCall2Coll, MemoryContextAllocAligned, cstring_to_text_with_len, datum_copy_try,
    datumGetSize, estimate_num_groups, float_overflow_error,
};
use sift_pg_agg_abi::group::CSiftRadixShape;
use sift_pg_agg_abi::pwt_pg_leaves::{c_try, fn_ptr};
use sift_pg_agg_abi::stream_state::agg_state_tail;
use sift_pg_agg_abi::{acc, fuse_scope, vector};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;

type Ptr = *mut sift_abi::PgNode;

unsafe extern "C" {
    pub fn tuplestore_gettupleslot(ts: *mut c_void, fwd: bool, copy: bool, slot: *mut sift_abi::HostSlot) -> bool;
}

#[inline]
pub(crate) fn cstring_to_text(bytes: &[u8]) -> Result<usize, SiftError> {
    let len = i32::try_from(bytes.len()).map_err(|_| SiftError::invariant("text exceeds PostgreSQL length"))?;
    Ok(unsafe { c_try(|| cstring_to_text_with_len(bytes.as_ptr().cast(), len))? } as usize)
}

#[inline]
pub(crate) fn scaled_numeric(lo: u64, hi: i64, scale: i32) -> Result<u64, SiftError> {
    let v = sift_abi::ffi::CSiftI128 { lo, hi };
    c_try(|| crate::hooks::host_shims_sift_agg_scaled_numeric(v, scale))
}

#[inline]
pub(crate) fn datum_copy(val: u64, byval: bool, typlen: i16) -> Result<u64, SiftError> {
    datum_copy_try(val, byval, i32::from(typlen))
}

#[inline]
pub(crate) fn datum_size(val: u64, byval: bool, typlen: i16) -> Result<u64, SiftError> {
    Ok(unsafe { c_try(|| datumGetSize(val, byval, i32::from(typlen)))? } as u64)
}

#[inline]
pub fn alloc_context<'a>(
    kind: u32,
    parent: Option<sift_pg_base::pg::McxtRef<'a>>,
    name: &'static core::ffi::CStr,
) -> Result<sift_pg_base::pg::McxtRef<'a>, SiftError> {
    let parent = parent.map_or(core::ptr::null_mut(), sift_abi::HostMemCtx::as_ptr);
    let name = name.as_ptr();
    unsafe {
        let child: *mut sift_abi::HostMemCtx = match kind {
            0 => c_try(|| sift_mem_allocset_create(parent.cast(), name.cast()))?.cast(),
            3 => c_try(|| sift_mem_allocset_exact_create(parent.cast(), name.cast()))?.cast(),
            5 => c_try(|| sift_pg_sys::pg::AllocSetContextCreateInternal(parent.cast(), name.cast(), 0, 1024, 8192))?
                .cast(),
            _ if !parent.is_null() => {
                c_try(|| crate::hooks::sift_cache_create_context_in(parent.cast(), name.cast()))?.cast()
            }
            _ => c_try(|| crate::hooks::sift_cache_create_context(name.cast()))?.cast(),
        };
        child.as_ref().ok_or_else(|| SiftError::invariant("missing memory context"))
    }
}

#[inline]
pub(crate) fn alloc_aligned(cx: NodeOpt<'_>, size: usize, align: usize) -> Result<Ptr, SiftError> {
    Ok(unsafe { c_try(|| MemoryContextAllocAligned(cx.as_ptr().cast(), size, align, 0))? }.cast())
}

#[inline]
pub(crate) fn fn_call1_coll(finfo: Ptr, coll: u32, val: u64) -> Result<u32, SiftError> {
    Ok(unsafe { c_try(|| FunctionCall1Coll(finfo.cast(), coll, val))? } as u32)
}

#[inline]
pub(crate) fn fn_call2_coll(finfo: Ptr, coll: u32, a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(unsafe { c_try(|| FunctionCall2Coll(finfo.cast(), coll, a, b))? } != 0)
}

#[inline]
pub(crate) fn explain_marker(marker: Ptr, route: Ptr, es: Ptr, relid: u32) -> Result<(), SiftError> {
    unsafe {
        crate::plan::pb::backend::win_scope::scope_summary::explain_scope_marker(
            PgRef::from_raw(marker.cast()),
            PgRef::from_raw(es.cast()),
            relid.into(),
        )?;
        let route = route.cast::<CSiftAggScopeRoute>().as_ref();
        route.map_or(Ok(()), |route| route_plan::explain_route(route, relid, &*es.cast::<sift_abi::PgExplainState>()))
    }
}

#[inline]
pub(crate) fn pgexpr_exec(expr: NodeOpt<'_>) -> Result<bool, SiftError> {
    unsafe { c_try(|| crate::plan::s1::exports::sift_agg_pgexpr_exec(expr.as_ptr().cast_const().cast())) }
}

#[inline]
pub(crate) fn pgexpr_reset_cache(expr: NodeOpt<'_>) -> Result<(), SiftError> {
    unsafe { c_try(|| crate::plan::s1::exports::sift_agg_pgexpr_reset_cache(expr.as_ptr().cast())) }
}

#[inline]
pub(crate) fn key_expr_reset(expr: NodeOpt<'_>) -> Result<(), SiftError> {
    unsafe { sift_agg_key_expr_reset(expr.as_ptr().cast::<sift_pg_agg_exec::pipe::direct::CSiftAggKeyExpr>().as_ref()) }
}

#[inline]
pub(crate) fn estimate_groups(root: NodeOpt<'_>, exprs: NodeOpt<'_>, input_rows: f64) -> Result<f64, SiftError> {
    unsafe {
        c_try(|| {
            estimate_num_groups(
                root.as_ptr().cast(),
                exprs.as_ptr().cast(),
                input_rows,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        })
    }
}

#[inline]
pub(crate) fn bsort_get_slot(bs: NodeOpt<'_>, slot: NodeOpt<'_>) -> Result<bool, SiftError> {
    unsafe { bsort_mut(bs)?.get_slot(true, &*slot.as_ptr().cast()) }
}

#[inline]
pub(crate) fn bsort_next_raw(bs: Ptr) -> Result<Option<(Ptr, u32)>, SiftError> {
    Ok(unsafe { bsort_mut(PgRef::from_raw(bs))?.next_raw()? }.map(|r| (r.as_ptr().cast_mut().cast(), r.len() as u32)))
}

#[inline]
pub(crate) fn bsort_put_slot(bs: NodeOpt<'_>, slot: NodeOpt<'_>) -> Result<(), SiftError> {
    unsafe { bsort_mut(bs)?.put_slot(&*slot.as_ptr().cast()) }
}

#[inline]
pub(crate) fn bsort_put_raw(bs: Ptr, key: u64, data: Ptr, len: u32) -> Result<(), SiftError> {
    unsafe { bsort_mut(PgRef::from_raw(bs))?.put_raw(key, sift_pg_base::guard::opt_slice(data.cast(), len as usize)) }
}

#[inline]
pub(crate) fn bsort_finish(bs: Ptr) -> Result<(), SiftError> {
    unsafe { bsort_mut(PgRef::from_raw(bs))?.finish() }
}

#[inline]
pub(crate) fn bsort_begin_raw(cxt: Ptr, budget: u64, cmp: Option<SiftBsRawCmp>, arg: Ptr) -> Result<Ptr, SiftError> {
    unsafe {
        Ok(bsort_begin_raw_impl(McxtRef::from_raw(cxt.cast()), budget, -1, false, true, cmp, PgRef::from_raw(arg))?
            .handle()
            .as_ptr())
    }
}

#[inline]
pub(crate) fn overflow_error(wide: bool) -> Result<(), SiftError> {
    unsafe { c_try(|| if wide { crate::hooks::sift_agg_wide_overflow() } else { float_overflow_error() }) }
}

#[inline]
pub(crate) fn rec_distinct_count(
    rec: &mut vector::CSiftRecMerge,
    ht: &mut vector::CSiftAggSlot64,
    count: u64,
) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_rec_distinct_count(rec, ht, count)) }
}

#[inline]
pub(crate) fn ht_init_radix(ht: &mut vector::CSiftSaltedHT, sh: &CSiftRadixShape, cap: u32) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            crate::hooks::sift_ht_init_ex(ht, cap, sh.wide_key, sh.ext_stride, sh.ext_dist_off);
            ht.set_inline_ext(sh.inline_ext);
        })
    }
}

#[inline]
pub(crate) fn rec_merge(dst: &mut vector::CSiftRecMerge, src: &[u8]) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_rec_merge(dst, src.as_ptr())) }
}

#[inline]
pub(crate) fn rec_merge_state<'a>(
    dst: &'a mut vector::CSiftRecMerge,
    src: &[u8],
) -> Result<Option<PgRef<'a, vector::CSiftAggSlot64>>, SiftError> {
    unsafe { Ok(PgRef::from_raw(c_try(|| sift_rec_merge_state(dst, src.as_ptr()))?)) }
}

enum RadixSlot {
    PartBegin,
    Held,
}

#[inline]
fn radix_call<R>(sh: &CSiftRadixShape, slot: RadixSlot, default: R) -> Result<R, SiftError> {
    let raw = match slot {
        RadixSlot::PartBegin => sh.part_begin.cast::<core::ffi::c_void>(),
        RadixSlot::Held => sh.held.cast::<core::ffi::c_void>(),
    };
    if raw.is_null() {
        return Ok(default);
    }
    unsafe {
        let f: unsafe extern "C" fn(*const CSiftRadixShape) -> R = fn_ptr(raw.cast());
        c_try(|| f(sh))
    }
}

#[inline]
pub(crate) fn radix_part_begin(sh: &CSiftRadixShape) -> Result<(), SiftError> {
    radix_call(sh, RadixSlot::PartBegin, ())
}

#[inline]
pub(crate) fn radix_held(sh: &CSiftRadixShape) -> Result<u64, SiftError> {
    radix_call(sh, RadixSlot::Held, 0)
}

#[inline]
pub(crate) fn budget_reset(budget: &mut acc::CSiftAggBudget, total: u64) {
    *budget = acc::CSiftAggBudget { total, ..FromZeros::new_zeroed() };
}

#[inline]
pub(crate) fn par_attached(state: &SiftAggState) -> Result<bool, SiftError> {
    unsafe {
        c_try(|| {
            crate::hooks::sift_agg_par_node_attached(PgRef::from_raw(
                agg_state_tail(state.as_ptr().cast()).par.cast_const().cast(),
            ))
        })
    }
}

#[inline]
pub(crate) fn par_summary(state: &SiftAggState, summary: NodeOpt<'_>) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            sift_agg_par_node_summary(
                agg_state_tail(state.as_ptr().cast()).par.cast_const().cast(),
                summary.as_ptr().cast(),
            )
        })
    }
}

#[inline]
pub(crate) fn par_set_alone(state: &SiftAggState, alone: bool) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            crate::hooks::sift_agg_par_node_set_alone(
                PgRef::from_raw(agg_state_tail(state.as_ptr().cast()).par.cast()),
                alone,
            )
        })
    }
}

#[inline]
pub(crate) fn star_set_budget_one_pass(
    state: &SiftAggState,
    budget: Option<PgRef<'_, SiftAggBudget>>,
) -> Result<bool, SiftError> {
    unsafe {
        let st = agg_state_tail(state.as_ptr().cast());
        c_try(|| key_filters::sift_agg_star_set_budget(&mut *st.star.cast(), crate::pg::opt_abi(budget)))?;
        c_try(|| sift_agg_star_one_pass(st.star.cast_const().cast()))
    }
}

#[inline]
pub(crate) fn star_close(state: &SiftAggState) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_agg_star_close(&mut *agg_state_tail(state.as_ptr().cast()).star.cast())) }
}

#[inline]
pub(crate) fn star_cache(state: &SiftAggState) -> Result<(u32, u32), SiftError> {
    let (mut hits, mut misses) = (0u32, 0u32);
    unsafe {
        c_try(|| {
            key_filters::sift_agg_star_cache(
                &*agg_state_tail(state.as_ptr().cast()).star.cast(),
                &mut hits,
                &mut misses,
            )
        })?
    };
    Ok((hits, misses))
}

#[inline]
pub(crate) fn fuse_detach(state: &SiftAggState) -> Result<(), SiftError> {
    unsafe { c_try(|| scope::sift_agg_fuse_detach(&mut agg_state_tail(state.as_ptr().cast()).arm)) }
}

#[inline]
pub(crate) fn fuse_parts_sig(state: &SiftAggState) -> Result<u64, SiftError> {
    unsafe {
        let st = agg_state_tail(state.as_ptr().cast());
        c_try(|| scope::sift_agg_fuse_parts_sig(&*st.spec.cast(), st.nsources))
    }
}

#[inline]
pub(crate) fn fuse_same_parts(state: &SiftAggState, other: &SiftAggState) -> Result<bool, SiftError> {
    unsafe {
        let (st, st1) = (agg_state_tail(state.as_ptr().cast()), agg_state_tail(other.as_ptr().cast()));
        c_try(|| scope::sift_agg_fuse_same_parts(&*st.spec.cast(), st.nsources, &*st1.spec.cast(), st1.nsources))
    }
}

#[inline]
pub(crate) fn scope_routers_equal(state: &SiftAggState, other: &SiftAggState) -> Result<bool, SiftError> {
    unsafe {
        let (st, st1) = (agg_state_tail(state.as_ptr().cast()), agg_state_tail(other.as_ptr().cast()));
        crate::plan::scope::pg::store::routers_equal(
            st1.sources.cast::<sift_pg_agg_exec::abi::win_topn::CSiftAggScanSrc>().as_ref(),
            st.sources.cast::<sift_pg_agg_exec::abi::win_topn::CSiftAggScanSrc>().as_ref(),
        )
    }
}

#[inline]
pub(crate) fn gpu_end(state: &SiftAggState) -> Result<(), SiftError> {
    unsafe { c_try(|| agg_state_tail(state.as_ptr().cast()).gpu.end()) }
}

#[inline]
pub(crate) fn rows_finish_skip(state: &SiftAggState, skip: i64) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(state.as_ptr().cast());
        c_try(|| {
            sift_agg_rows_finish(st.rows.cast());
            sift_agg_rows_skip(PgRef::from_raw(st.rows.cast()), skip);
        })
    }
}

#[inline]
pub(crate) fn rows_next(state: &SiftAggState) -> Result<Option<(u32, u64)>, SiftError> {
    let (mut src, mut row) = (0u32, 0u64);
    let ok = unsafe {
        c_try(|| sift_agg_rows_next(agg_state_tail(state.as_ptr().cast()).rows.cast(), &raw mut src, &raw mut row))?
    };
    Ok(ok.then_some((src, row)))
}

#[inline]
pub(crate) fn cohort_info(state: &SiftAggState, cohort: &SiftAggFuseCohort) -> (Ptr, i32, bool) {
    unsafe {
        let (st, c) =
            (agg_state_tail(state.as_ptr().cast()), &mut *cohort.as_ptr().cast::<fuse_scope::CSiftAggFuseCohort>());
        ((&raw mut c.budget).cast(), c.narms, (&*st.spec).ext.as_ref().is_some_and(|ext| ext.unnest))
    }
}

#[inline]
pub(crate) fn cohort_arm_owner(cohort: &SiftAggFuseCohort, idx: i32) -> Option<&SiftAggState> {
    let arm = scope::cohort_arms(cohort).get(usize::try_from(idx).ok()?)?;
    // SAFETY: each arm owner in a live cohort is a live `SiftAggState`.
    unsafe { (*arm.as_ptr()).owner.cast::<SiftAggState>().as_ref() }
}

#[inline]
pub(crate) fn state_attach_cohort(state: &SiftAggState, gcx: Ptr, budget: NodeOpt<'_>, group: NodeOpt<'_>) {
    unsafe {
        let st = agg_state_tail(state.as_ptr().cast());
        if !gcx.is_null() {
            st.gcx = gcx.cast();
        }
        if budget.is_some() {
            st.exec_budget = budget.as_ptr().cast();
        }
        if group.is_some() {
            st.group = group.as_ptr().cast();
        }
        st.ran = true;
    }
}

#[inline]
pub(crate) fn cohort_mark_ran(cohort: &SiftAggFuseCohort) {
    unsafe {
        (&mut *cohort.as_ptr().cast::<fuse_scope::CSiftAggFuseCohort>()).ran = true;
    }
}
