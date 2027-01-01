use crate::hooks::{
    sift_agg_first_new, sift_agg_first_next, sift_agg_first_offer, sift_agg_key_expr_reset, sift_agg_par_node_summary,
    sift_agg_rows_finish, sift_agg_rows_next, sift_agg_rows_skip, sift_agg_star_close, sift_agg_star_one_pass,
    sift_mem_allocset_create_export as sift_mem_allocset_create,
    sift_mem_allocset_exact_create_export as sift_mem_allocset_exact_create, sift_rec_distinct_count,
    sift_rec_flush_ht, sift_rec_merge, sift_rec_merge_state,
};
use crate::plan::fuse::scope;
use crate::plan::order::bsort::{bsort_begin_raw_impl, bsort_finish_impl, bsort_put_raw_impl, bsort_put_slot_impl};
use crate::plan::order::bsort_cursor::{bsort_get_slot_impl, bsort_next_raw_impl};
use crate::plan::pb::exports::join::sift_agg_marker_explain;
use crate::plan::scope::route_plan;
use crate::plan::star::host::key_filters;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::acc;
use sift_pg_agg_abi::externs::{
    ExplainPropertyFloat, ExplainPropertyInteger, ExplainPropertyList, ExplainPropertyText, ExplainPropertyUInteger,
    FunctionCall1Coll, FunctionCall2Coll, MemoryContextAllocAligned, cstring_to_text_with_len, datum_copy_try,
    datumGetSize, estimate_num_groups, float_overflow_error,
};
use sift_pg_agg_abi::fuse_scope;
use sift_pg_agg_abi::group::CSiftRadixShape;
use sift_pg_agg_abi::pwt_pg_leaves::{c_try, fn_ptr};
use sift_pg_agg_abi::stream_state::agg_state_tail;
use sift_pg_agg_abi::vector;
use sift_pg_base::zero::FromZeros;

type Ptr = *mut sift_abi::PgNode;

unsafe extern "C" {
    fn ExplainOpenGroup(
        objtype: *const c_char,
        labelname: *const c_char,
        labeled: bool,
        es: *mut sift_abi::PgExplainState,
    );
    fn ExplainCloseGroup(
        objtype: *const c_char,
        labelname: *const c_char,
        labeled: bool,
        es: *mut sift_abi::PgExplainState,
    );
    fn ExplainPropertyListNested(qlabel: *const c_char, data: *mut c_void, es: *mut sift_abi::PgExplainState);
    pub fn tuplestore_gettupleslot(ts: *mut c_void, fwd: bool, copy: bool, slot: *mut sift_abi::HostSlot) -> bool;
}

#[inline]
pub(crate) fn cstring_to_text(ptr: Ptr, len: u32) -> Result<u64, SiftError> {
    Ok(unsafe { c_try(|| cstring_to_text_with_len(ptr.cast(), len as i32))? } as usize as u64)
}

#[inline]
pub(crate) fn scaled_numeric(lo: u64, hi: i64, scale: i32) -> Result<u64, SiftError> {
    let v = sift_abi::ffi::CSiftI128 { lo, hi };
    unsafe { c_try(|| crate::hooks::host_shims_sift_agg_scaled_numeric(v, scale)) }
}

#[inline]
pub(crate) fn datum_copy(val: u64, byval: bool, typlen: i16) -> Result<u64, SiftError> {
    unsafe { datum_copy_try(val, byval, i32::from(typlen)) }
}

#[inline]
pub(crate) fn datum_size(val: u64, byval: bool, typlen: i16) -> Result<u64, SiftError> {
    Ok(unsafe { c_try(|| datumGetSize(val, byval, i32::from(typlen)))? } as u64)
}

#[inline]
pub(crate) fn alloc_context(kind: u32, parent: Ptr, name: Ptr) -> Result<Ptr, SiftError> {
    unsafe {
        Ok(match kind {
            0 => c_try(|| sift_mem_allocset_create(parent.cast(), name.cast()))?.cast(),
            3 => c_try(|| sift_mem_allocset_exact_create(parent.cast(), name.cast()))?.cast(),
            5 => c_try(|| sift_pg_sys::pg::AllocSetContextCreateInternal(parent.cast(), name.cast(), 0, 1024, 8192))?
                .cast(),
            _ if !parent.is_null() => {
                c_try(|| crate::hooks::sift_cache_create_context_in(parent.cast(), name.cast()))?.cast()
            }
            _ => c_try(|| crate::hooks::sift_cache_create_context(name.cast()))?.cast(),
        })
    }
}

#[inline]
pub(crate) fn alloc_aligned(cx: Ptr, size: usize, align: usize) -> Result<Ptr, SiftError> {
    Ok(unsafe { c_try(|| MemoryContextAllocAligned(cx.cast(), size, align, 0))? }.cast())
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
pub(crate) fn explain_group(
    es: Ptr,
    label: *const core::ffi::c_char,
    labeled: bool,
    close: bool,
) -> Result<(), SiftError> {
    unsafe {
        if close {
            c_try(|| ExplainCloseGroup(label, label, labeled, es.cast()))
        } else {
            c_try(|| ExplainOpenGroup(label, label, labeled, es.cast()))
        }
    }
}

#[inline]
pub(crate) fn explain_text(
    es: Ptr,
    label: *const core::ffi::c_char,
    val: *const core::ffi::c_char,
) -> Result<(), SiftError> {
    unsafe { c_try(|| ExplainPropertyText(label, val, es.cast())) }
}

#[inline]
pub(crate) fn explain_int(es: Ptr, label: Ptr, unit: Ptr, val: i64) -> Result<(), SiftError> {
    unsafe { c_try(|| ExplainPropertyInteger(label.cast(), unit.cast(), val, es.cast())) }
}

#[inline]
pub(crate) fn explain_uint(
    es: Ptr,
    label: *const core::ffi::c_char,
    unit: *const core::ffi::c_char,
    val: u64,
) -> Result<(), SiftError> {
    unsafe { c_try(|| ExplainPropertyUInteger(label, unit, val, es.cast())) }
}

#[inline]
pub(crate) fn explain_float(
    es: Ptr,
    label: *const core::ffi::c_char,
    unit: *const core::ffi::c_char,
    val: f64,
    ndigits: i32,
) -> Result<(), SiftError> {
    unsafe { c_try(|| ExplainPropertyFloat(label, unit, val, ndigits, es.cast())) }
}

#[inline]
pub(crate) fn explain_list(es: Ptr, label: *const core::ffi::c_char, data: Ptr, nested: bool) -> Result<(), SiftError> {
    unsafe {
        if nested {
            c_try(|| ExplainPropertyListNested(label, data.cast(), es.cast()))
        } else {
            c_try(|| ExplainPropertyList(label, data.cast(), es.cast()))
        }
    }
}

#[inline]
pub(crate) fn explain_marker(marker: Ptr, route: Ptr, es: Ptr, relid: u32) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            sift_agg_marker_explain(marker.cast(), relid, es.cast());
            route_plan::sift_agg_scope_route_explain(route.cast(), relid, es.cast());
        })
    }
}

#[inline]
pub(crate) fn pgexpr_exec(expr: Ptr) -> Result<bool, SiftError> {
    unsafe { c_try(|| crate::plan::s1::exports::sift_agg_pgexpr_exec(expr.cast_const().cast())) }
}

#[inline]
pub(crate) fn pgexpr_reset_cache(expr: Ptr) -> Result<(), SiftError> {
    unsafe { c_try(|| crate::plan::s1::exports::sift_agg_pgexpr_reset_cache(expr.cast())) }
}

#[inline]
pub(crate) fn key_expr_reset(expr: Ptr) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_agg_key_expr_reset(expr.cast())) }
}

#[inline]
pub(crate) fn estimate_groups(root: Ptr, exprs: Ptr, input_rows: f64) -> Result<f64, SiftError> {
    unsafe { c_try(|| estimate_num_groups(root.cast(), exprs.cast(), input_rows, ptr::null_mut(), ptr::null_mut())) }
}

#[inline]
pub(crate) fn bsort_get_slot(bs: Ptr, slot: Ptr) -> Result<bool, SiftError> {
    unsafe { bsort_get_slot_impl(bs.cast(), true, slot.cast()) }
}

#[inline]
pub(crate) fn bsort_next_raw(bs: Ptr) -> Result<Option<(Ptr, u32)>, SiftError> {
    Ok(unsafe { bsort_next_raw_impl(bs.cast())? }.map(|(p, len)| (p.cast_mut().cast(), len)))
}

#[inline]
pub(crate) fn bsort_put_slot(bs: Ptr, slot: Ptr) -> Result<(), SiftError> {
    unsafe { bsort_put_slot_impl(bs.cast(), slot.cast()) }
}

#[inline]
pub(crate) fn bsort_put_raw(bs: Ptr, key: u64, data: Ptr, len: u32) -> Result<(), SiftError> {
    unsafe { bsort_put_raw_impl(bs.cast(), key, data.cast_const().cast(), len) }
}

#[inline]
pub(crate) fn bsort_finish(bs: Ptr) -> Result<(), SiftError> {
    unsafe { bsort_finish_impl(bs.cast()) }
}

#[inline]
pub(crate) fn bsort_begin_raw(cxt: Ptr, budget: u64, cmp: Ptr, arg: Ptr) -> Result<Ptr, SiftError> {
    unsafe {
        let cmp_fn = (!cmp.is_null()).then(|| fn_ptr(cmp.cast_const().cast()));
        Ok(bsort_begin_raw_impl(cxt.cast(), budget, -1, false, true, cmp_fn, arg.cast())?.cast())
    }
}

#[inline]
pub(crate) fn first_new(cx: Ptr, desc: Ptr, keys: Ptr, half_hash: u64) -> Result<Ptr, SiftError> {
    Ok(unsafe { c_try(|| sift_agg_first_new(cx.cast(), desc, keys.cast(), half_hash))? }.cast())
}

#[inline]
pub(crate) fn first_offer(first: Ptr, slot: Ptr) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_agg_first_offer(first, slot)) }
}

#[inline]
pub(crate) fn first_next(first: Ptr, slot: Ptr) -> Result<bool, SiftError> {
    unsafe { c_try(|| sift_agg_first_next(first, slot)) }
}

#[inline]
pub(crate) fn overflow_error(wide: bool) -> Result<(), SiftError> {
    unsafe { c_try(|| if wide { crate::hooks::sift_agg_wide_overflow() } else { float_overflow_error() }) }
}

#[inline]
pub(crate) fn rec_flush_ht(rec: Ptr, ht: Ptr, acc: Ptr, emit: Ptr, ctx: Ptr) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_rec_flush_ht(rec.cast(), ht.cast(), acc, fn_ptr(emit.cast_const().cast()), ctx)) }
}

#[inline]
pub(crate) fn rec_distinct_count(rec: Ptr, ht: Ptr, count: u64) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_rec_distinct_count(rec.cast(), ht.cast(), count)) }
}

#[inline]
pub(crate) fn ht_init_radix(ht: Ptr, shape: Ptr, cap: u32) -> Result<(), SiftError> {
    unsafe {
        let h = ht.cast::<vector::CSiftSaltedHT>();
        let sh = &*shape.cast::<CSiftRadixShape>();
        c_try(|| {
            crate::hooks::sift_ht_init_ex(h, cap, sh.wide_key, sh.ext_stride, sh.ext_dist_off);
            (&mut *h).set_inline_ext(sh.inline_ext);
        })
    }
}

#[inline]
pub(crate) fn rec_merge(dst: Ptr, src: Ptr) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_rec_merge(dst.cast(), src.cast())) }
}

#[inline]
pub(crate) fn rec_merge_state(dst: Ptr, src: Ptr) -> Result<Ptr, SiftError> {
    Ok(unsafe { c_try(|| sift_rec_merge_state(dst.cast(), src.cast()))? }.cast())
}

#[inline]
pub(crate) fn radix_part_begin(shape: Ptr) -> Result<(), SiftError> {
    unsafe {
        let sh = &*shape.cast::<CSiftRadixShape>();
        if !sh.part_begin.is_null() {
            let f: unsafe extern "C" fn(*const CSiftRadixShape) = fn_ptr(sh.part_begin.cast());
            c_try(|| f(sh))?;
        }
        Ok(())
    }
}

#[inline]
pub(crate) fn radix_held(shape: Ptr) -> Result<u64, SiftError> {
    unsafe {
        let sh = &*shape.cast::<CSiftRadixShape>();
        if !sh.held.is_null() {
            let f: unsafe extern "C" fn(*const CSiftRadixShape) -> u64 = fn_ptr(sh.held.cast());
            return c_try(|| f(sh));
        }
        Ok(0)
    }
}

#[inline]
pub(crate) fn hbytes_put_raw(buf: Ptr, src: *const sift_abi::PgNode, len: u32) -> Result<(), SiftError> {
    unsafe { c_try(|| crate::hooks::sift_hbytes_put(buf.cast(), src.cast(), len as usize)) }
}

#[inline]
pub(crate) fn hbytes_room_raw(buf: Ptr, len: u64) -> Result<Ptr, SiftError> {
    Ok(unsafe { c_try(|| crate::hooks::sift_hbytes_room(buf.cast(), len as usize))? }.cast())
}

#[inline]
pub(crate) fn budget_reset(budget: &mut acc::CSiftAggBudget, total: u64) {
    *budget = acc::CSiftAggBudget { total, ..FromZeros::new_zeroed() };
}

#[inline]
pub(crate) fn par_attached(state: Ptr) -> Result<bool, SiftError> {
    unsafe {
        let st = agg_state_tail(state.cast());
        c_try(|| crate::hooks::sift_agg_par_node_attached(st.par.cast_const().cast()))
    }
}

#[inline]
pub(crate) fn par_summary(state: Ptr, summary: Ptr) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(state.cast());
        c_try(|| sift_agg_par_node_summary(st.par.cast_const().cast(), summary.cast()))
    }
}

#[inline]
pub(crate) fn par_set_alone(state: Ptr, alone: bool) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(state.cast());
        c_try(|| crate::hooks::sift_agg_par_node_set_alone(st.par.cast(), alone))
    }
}

#[inline]
pub(crate) fn star_set_budget_one_pass(state: Ptr, budget: Ptr) -> Result<bool, SiftError> {
    unsafe {
        let st = agg_state_tail(state.cast());
        c_try(|| key_filters::sift_agg_star_set_budget(st.star.cast(), budget))?;
        c_try(|| sift_agg_star_one_pass(st.star.cast_const().cast()))
    }
}

#[inline]
pub(crate) fn star_close(state: Ptr) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(state.cast());
        c_try(|| sift_agg_star_close(st.star.cast()))
    }
}

#[inline]
pub(crate) fn star_cache(state: Ptr) -> Result<(u32, u32), SiftError> {
    let (mut hits, mut misses) = (0u32, 0u32);
    unsafe {
        let st = agg_state_tail(state.cast());
        let _ = c_try(|| key_filters::sift_agg_star_cache(st.star.cast(), &raw mut hits, &raw mut misses))?;
    }
    Ok((hits, misses))
}

#[inline]
pub(crate) fn fuse_detach(state: Ptr) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(state.cast());
        c_try(|| scope::sift_agg_fuse_detach(&raw mut st.arm))
    }
}

#[inline]
pub(crate) fn fuse_parts_sig(state: Ptr) -> Result<u64, SiftError> {
    unsafe {
        let st = agg_state_tail(state.cast());
        c_try(|| scope::sift_agg_fuse_parts_sig(&*st.spec.cast(), st.nsources))
    }
}

#[inline]
pub(crate) fn fuse_same_parts(state: Ptr, other: Ptr) -> Result<bool, SiftError> {
    unsafe {
        let st = agg_state_tail(state.cast());
        let st1 = agg_state_tail(other.cast());
        c_try(|| scope::sift_agg_fuse_same_parts(&*st.spec.cast(), st.nsources, &*st1.spec.cast(), st1.nsources))
    }
}

#[inline]
pub(crate) fn scope_routers_equal(state: Ptr, other: Ptr) -> Result<bool, SiftError> {
    unsafe {
        let st = agg_state_tail(state.cast());
        let st1 = agg_state_tail(other.cast());
        c_try(|| route_plan::sift_agg_scope_routers_equal(st1.sources.cast(), st.sources.cast()))
    }
}

#[inline]
pub(crate) fn gpu_end(state: Ptr) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(state.cast());
        c_try(|| crate::hooks::sift_agg_gpu_end(&raw mut st.gpu))
    }
}

#[inline]
pub(crate) fn rows_finish_skip(state: Ptr, skip: i64) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(state.cast());
        c_try(|| {
            sift_agg_rows_finish(st.rows.cast());
            sift_agg_rows_skip(st.rows.cast(), skip);
        })
    }
}

#[inline]
pub(crate) fn rows_next(state: Ptr) -> Result<Option<(u32, u64)>, SiftError> {
    let (mut src, mut row) = (0u32, 0u64);
    let ok = unsafe {
        let st = agg_state_tail(state.cast());
        c_try(|| sift_agg_rows_next(st.rows.cast(), &raw mut src, &raw mut row))?
    };
    Ok(ok.then_some((src, row)))
}

#[inline]
pub(crate) fn cohort_info(state: Ptr, cohort: Ptr) -> (Ptr, i32, bool) {
    unsafe {
        let st = agg_state_tail(state.cast());
        let c = &mut *cohort.cast::<fuse_scope::CSiftAggFuseCohort>();
        let unnest = (&*st.spec).ext.as_ref().is_some_and(|ext| ext.unnest);
        ((&raw mut c.budget).cast(), c.narms, unnest)
    }
}

#[inline]
pub(crate) fn cohort_arm_owner(cohort: Ptr, idx: i32) -> Ptr {
    unsafe {
        let arms = scope::cohort_arms_ptr(cohort.cast());
        let count = (&*cohort.cast::<fuse_scope::CSiftAggFuseCohort>()).narms;
        let arm = sift_pg_base::guard::opt_slice(arms, count as usize)[idx as usize];
        (&*arm).owner.cast()
    }
}

#[inline]
pub(crate) fn state_attach_cohort(state: Ptr, gcx: Ptr, budget: Ptr, group: Ptr) {
    unsafe {
        let st = agg_state_tail(state.cast());
        if !gcx.is_null() {
            st.gcx = gcx.cast();
        }
        if !budget.is_null() {
            st.exec_budget = budget.cast();
        }
        if !group.is_null() {
            st.group = group.cast();
        }
        st.ran = true;
    }
}

#[inline]
pub(crate) fn cohort_mark_ran(cohort: Ptr) {
    unsafe {
        (&mut *cohort.cast::<fuse_scope::CSiftAggFuseCohort>()).ran = true;
    }
}
