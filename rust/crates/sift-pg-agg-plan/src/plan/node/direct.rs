use super::ca::*;
use crate::guard::call_host;
use crate::hooks::{agg_gen_combine, agg_gen_finish, agg_gen_free, agg_gen_new, agg_gen_unbound};
use crate::hooks::{
    group_agg_datum, group_bulk_next, group_bulk_settle, group_compact_batch, group_compact_next,
    group_dist_init, group_gid_fold_slice, group_key_datums, group_sets_settle, group_tlht_next,
    sift_agg_first_new, sift_agg_first_next, sift_agg_first_offer, sift_agg_rows_finish,
    sift_agg_rows_next, sift_agg_rows_skip, sift_str_batch_upsert, sift_wide_batch_init,
};
use crate::hooks::{mcxt_chunk_cx, sift_agg_key_expr_reset, sift_agg_par_node_summary};
use crate::hooks::{
    sift_agg_star_close, sift_agg_star_one_pass, sift_ht_presize, sift_ht_upsert_batch,
    sift_mem_allocset_create_export as sift_mem_allocset_create,
    sift_mem_allocset_exact_create_export as sift_mem_allocset_exact_create, sift_rec_flush_ht,
};
use crate::hooks::{
    sift_ht_reserve_batch, sift_ht_upsert_wide_lazy, sift_rec_distinct_count, sift_rec_merge,
    sift_rec_merge_state, sift_tlht_upsert_batch,
};
use crate::ile::call_raises_ops;
use crate::plan::fuse::scope;
use crate::plan::order::bsort_cursor::{
    sift_bsort_begin_raw, sift_bsort_finish, sift_bsort_get_slot, sift_bsort_next_raw,
    sift_bsort_put_raw, sift_bsort_put_slot,
};
use crate::plan::pb::exports::join::sift_agg_marker_explain;
use crate::plan::scope::route_plan;
use crate::plan::star::host::key_filters;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::acc;
use sift_pg_agg_abi::externs::{
    AllocSetContextCreateInternal, ExplainPropertyInteger, ExplainPropertyList,
    ExplainPropertyText, ExplainPropertyUInteger, FunctionCall1Coll, FunctionCall2Coll,
    MemoryContextAllocAligned, MemoryContextAllocExtended, cstring_to_text_with_len, datumCopy,
    datumGetSize, estimate_num_groups, float_overflow_error,
};
use sift_pg_agg_abi::externs::{
    ExplainPropertyFloat, tuplestore_begin_heap, tuplestore_end, tuplestore_putvalues,
};
use sift_pg_agg_abi::fuse_scope;
use sift_pg_agg_abi::group::{CAggSet, CSiftAggGroup, CSiftRadixShape};
use sift_pg_agg_abi::pwt_pg_leaves::c_try;
use sift_pg_agg_abi::stream_exec;
use sift_pg_agg_abi::stream_state::agg_state_tail;
use sift_pg_agg_abi::vector;
use sift_pg_agg_exec::group::fast::{
    sift_rs_wide_batch_build, sift_rs_wide_batch_upsert, sift_rs_wide_dict_upsert,
};
use sift_pg_base::zero::FromZeros;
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
    fn ExplainPropertyListNested(
        qlabel: *const c_char,
        data: *mut c_void,
        es: *mut sift_abi::PgExplainState,
    );
    pub fn tuplestore_gettupleslot(
        ts: *mut c_void,
        fwd: bool,
        copy: bool,
        slot: *mut sift_abi::HostSlot,
    ) -> bool;
    fn tuplestore_clear(ts: *mut c_void);
}
impl Request for MakeDatum {
    fn execute(&mut self) -> Result<(), SiftError> {
        let a = self;
        unsafe {
            a.value0 = if a.flag0 {
                (c_try(|| cstring_to_text_with_len(a.arg0.cast(), a.oid0 as i32))?) as usize as u64
            } else {
                let v = sift_abi::ffi::CSiftI128 {
                    lo: a.value0,
                    hi: a.number0,
                };
                c_try(|| crate::hooks::host_shims_sift_agg_scaled_numeric(v, a.index0))?
            };
            Ok(())
        }
    }
}
impl Request for DatumStorage {
    fn execute(&mut self) -> Result<(), SiftError> {
        let a = self;
        unsafe {
            a.value0 = if a.oid0 == 0 {
                c_try(|| datumCopy(a.value0, a.flag0, i32::from(a.index0 as i16)))?
            } else {
                c_try(|| datumGetSize(a.value0, a.flag0, i32::from(a.index0 as i16)))? as u64
            };
            Ok(())
        }
    }
}
impl Request for Allocate {
    fn execute(&mut self) -> Result<(), SiftError> {
        let a = self;
        unsafe {
            a.arg1 = match a.oid0 {
                0 => c_try(|| sift_mem_allocset_create(a.arg0.cast(), a.arg2.cast()))?.cast(),
                1 => (c_try(|| {
                    MemoryContextAllocAligned(
                        a.arg0.cast(),
                        a.value0 as usize,
                        a.value1 as usize,
                        0,
                    )
                })?)
                .cast(),
                2 => {
                    let fl = 1 | if a.flag0 { 4 } else { 0 };
                    (c_try(|| MemoryContextAllocExtended(a.arg0.cast(), a.value0 as usize, fl))?)
                        .cast()
                }
                3 => c_try(|| sift_mem_allocset_exact_create(a.arg0.cast(), a.arg2.cast()))?.cast(),
                5 => c_try(|| {
                    AllocSetContextCreateInternal(a.arg0.cast(), a.arg2.cast(), 0, 1024, 8192)
                })?
                .cast(),
                _ => {
                    if !a.arg0.is_null() {
                        c_try(|| {
                            crate::hooks::sift_cache_create_context_in(a.arg0.cast(), a.arg2.cast())
                        })?
                        .cast()
                    } else {
                        c_try(|| crate::hooks::sift_cache_create_context(a.arg2.cast()))?.cast()
                    }
                }
            };
            Ok(())
        }
    }
}
impl Request for CollationCall {
    fn execute(&mut self) -> Result<(), SiftError> {
        let a = self;
        unsafe {
            a.oid2 = if a.oid0 == 0 {
                c_try(|| FunctionCall1Coll(a.arg0.cast(), a.oid1, a.value0))? as u32
            } else {
                u32::from(
                    c_try(|| FunctionCall2Coll(a.arg0.cast(), a.oid1, a.value0, a.value1))? != 0,
                )
            };
            Ok(())
        }
    }
}
impl Request for UserFunction {
    fn execute(&mut self) -> Result<(), SiftError> {
        let a = self;
        a.flag0 = match a.index0 {
            0 => call_raises_ops::unplanned_const_call_impl(a.oid1, a.arg0)?,
            1 => call_raises_ops::type_user_range_impl(a.oid1)?,
            _ => call_raises_ops::type_user_compared_impl(a.oid1)?,
        };
        Ok(())
    }
}
impl Request for ExplainProperty {
    fn execute(&mut self) -> Result<(), SiftError> {
        let a = self;
        unsafe {
            let es = a.arg0;
            match a.oid0 {
                0 => {
                    if a.flag1 {
                        c_try(|| {
                            ExplainCloseGroup(a.arg1.cast(), a.arg1.cast(), a.flag0, es.cast())
                        })?;
                    } else {
                        c_try(|| {
                            ExplainOpenGroup(a.arg1.cast(), a.arg1.cast(), a.flag0, es.cast())
                        })?;
                    }
                }
                1 => c_try(|| ExplainPropertyText(a.arg1.cast(), a.arg2.cast(), es.cast()))?,
                2 => {
                    if a.flag0 {
                        c_try(|| {
                            ExplainPropertyUInteger(
                                a.arg1.cast(),
                                a.arg2.cast(),
                                a.value0,
                                es.cast(),
                            )
                        })?;
                    } else {
                        c_try(|| {
                            ExplainPropertyInteger(
                                a.arg1.cast(),
                                a.arg2.cast(),
                                a.number0,
                                es.cast(),
                            )
                        })?;
                    }
                }
                3 => {
                    c_try(|| {
                        ExplainPropertyFloat(
                            a.arg1.cast(),
                            a.arg2.cast(),
                            a.cost0,
                            a.index0,
                            es.cast(),
                        );
                    })?;
                }
                _ => {
                    if a.flag0 {
                        c_try(|| {
                            ExplainPropertyListNested(a.arg1.cast(), a.arg2.cast(), es.cast())
                        })?;
                    } else {
                        c_try(|| ExplainPropertyList(a.arg1.cast(), a.arg2.cast(), es.cast()))?;
                    }
                }
            }
            Ok(())
        }
    }
}
impl Request for ExplainMarker {
    fn execute(&mut self) -> Result<(), SiftError> {
        let a = self;
        unsafe {
            c_try(|| {
                sift_agg_marker_explain(a.arg0.cast(), a.oid1, a.arg2.cast());
                route_plan::sift_agg_scope_route_explain(a.arg1.cast(), a.oid1, a.arg2.cast());
            })
        }
    }
}
impl Request for TupleStore {
    fn execute(&mut self) -> Result<(), SiftError> {
        let a = self;
        unsafe {
            if a.oid0 == 0 {
                let old = crate::hooks::mcxt_switch(a.arg1.cast());
                let res = (|| -> Result<(), SiftError> {
                    let rcx = c_try(|| {
                        AllocSetContextCreateInternal(
                            a.arg1.cast(),
                            c"sift agg tuple".as_ptr(),
                            0,
                            1024,
                            8192,
                        )
                    })?;
                    let wm = sift_pg_agg_abi::externs::work_mem.max(1024);
                    let ts = c_try(|| tuplestore_begin_heap(false, false, wm))?;
                    let fifo = a.arg0.cast::<stream_exec::CSiftAggFifo>();
                    (*fifo).row_cx = rcx;
                    (*fifo).store = ts.cast();
                    Ok(())
                })();
                crate::hooks::mcxt_switch(old);
                res?;
            } else if a.oid0 == 1 {
                match a.index0 {
                    0 => {
                        c_try(|| {
                            tuplestore_putvalues(
                                a.arg0.cast(),
                                a.arg1.cast(),
                                a.arg2.cast(),
                                a.arg3.cast(),
                            );
                        })?;
                        a.flag0 = true;
                    }
                    1 => {
                        a.flag0 = c_try(|| {
                            tuplestore_gettupleslot(a.arg0.cast(), true, false, a.arg1.cast())
                        })?;
                    }
                    2 => c_try(|| tuplestore_clear(a.arg0.cast()))?,
                    3 => c_try(|| tuplestore_end(a.arg0.cast()))?,
                    _ => a.arg1 = mcxt_chunk_cx(a.arg0.cast_const().cast()).cast(),
                }
            } else {
                match a.index0 {
                    1 => {
                        a.flag0 = c_try(|| {
                            crate::plan::s1::exports::sift_agg_pgexpr_exec(
                                a.arg0.cast_const().cast(),
                            )
                        })?;
                    }
                    2 => c_try(|| {
                        crate::plan::s1::exports::sift_agg_pgexpr_reset_cache(a.arg0.cast());
                    })?,
                    _ => c_try(|| sift_agg_key_expr_reset(a.arg0.cast()))?,
                }
            }
            Ok(())
        }
    }
}
impl Request for PathRuntime {
    fn execute(&mut self) -> Result<(), SiftError> {
        let a = self;
        unsafe {
            if a.oid0 == 4 {
                a.cost0 = c_try(|| {
                    estimate_num_groups(
                        a.arg0.cast(),
                        a.arg1.cast(),
                        a.cost0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )
                })?;
            } else if a.oid0 == 9 {
                a.flag0 = match a.index0 {
                    1 => c_try(|| sift_bsort_get_slot(a.arg0.cast(), true, a.arg1.cast()))?,
                    2 => c_try(|| {
                        sift_bsort_next_raw(
                            a.arg0.cast(),
                            (&raw mut a.arg1).cast(),
                            &raw mut a.oid1,
                        )
                    })?,
                    3 => {
                        c_try(|| sift_bsort_put_slot(a.arg0.cast(), a.arg1.cast()))?;
                        true
                    }
                    4 => {
                        c_try(|| {
                            sift_bsort_put_raw(
                                a.arg0.cast(),
                                a.value0,
                                a.arg1.cast_const().cast(),
                                a.oid1,
                            )
                        })?;
                        true
                    }
                    5 => {
                        c_try(|| sift_bsort_finish(a.arg0.cast()))?;
                        true
                    }
                    _ => {
                        let cmp = if a.arg1.is_null() {
                            None
                        } else {
                            Some(sift_pg_agg_abi::pwt_pg_leaves::fn_ptr(
                                a.arg1.cast_const().cast(),
                            ))
                        };
                        a.arg2 = c_try(|| {
                            sift_bsort_begin_raw(
                                a.arg0.cast(),
                                a.value0,
                                -1,
                                false,
                                true,
                                cmp,
                                a.arg3.cast(),
                            )
                        })?
                        .cast();
                        true
                    }
                };
            } else {
                a.flag0 = match a.index0 {
                    0 => {
                        a.arg3 = c_try(|| {
                            sift_agg_first_new(a.arg0.cast(), a.arg1, a.arg2.cast(), a.value0)
                        })?
                        .cast();
                        true
                    }
                    1 => {
                        c_try(|| sift_agg_first_offer(a.arg0, a.arg1))?;
                        true
                    }
                    _ => c_try(|| sift_agg_first_next(a.arg0, a.arg1))?,
                };
            }
            Ok(())
        }
    }
}
impl PathRuntime {
    pub(crate) unsafe fn execute_raw(
        &mut self,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus {
        unsafe { crate::guard::run_ffi(err, || self.execute()) }
    }
}
impl Request for GroupUpdate {
    fn execute(&mut self) -> Result<(), SiftError> {
        let a = self;
        unsafe {
            let g = a.arg0.cast::<CSiftAggGroup>();
            let set = a.arg1.cast::<CAggSet>();
            match a.oid0 {
                1 => c_try(|| {
                    if a.flag0 {
                        crate::hooks::sift_agg_wide_overflow()
                    } else {
                        float_overflow_error()
                    }
                })?,
                3 => c_try(|| {
                    agg_gen_combine(
                        (*g).r#gen.cast(),
                        a.index0,
                        a.arg1.cast(),
                        a.arg2.cast_const().cast(),
                    )
                })?,
                5 => c_try(|| {
                    group_dist_init(g);
                    crate::hooks::group_filter_init(a.arg0.cast());
                    crate::hooks::sift_hbytes_init((&raw mut (*g).kbuf), (*g).cx);
                })?,
                6 => {
                    (*g).r#gen = c_try(|| {
                        agg_gen_new(a.arg2.cast_const().cast(), (*g).cx.cast(), (*g).budget)
                    })?
                    .cast();
                }
                7 => c_try(|| {
                    if a.flag0 {
                        agg_gen_finish((*g).r#gen.cast(), a.arg0.cast());
                    } else {
                        group_bulk_settle(g);
                        group_sets_settle(g);
                    }
                })?,
                9 => {
                    if a.flag0 {
                        a.flag1 = c_try(|| group_bulk_next(g, a.arg2.cast(), a.arg3.cast()))?;
                    } else {
                        a.arg4 = if !(*set).cmp.is_null() {
                            c_try(|| group_compact_next(g, set, a.arg2.cast(), a.arg3.cast()))?
                                .cast_mut()
                                .cast()
                        } else {
                            c_try(|| group_tlht_next(g, set, a.arg2.cast(), a.arg3.cast()))?
                                .cast_mut()
                                .cast()
                        };
                    }
                }
                10 => {
                    if a.flag1 {
                        a.value0 = c_try(|| {
                            group_agg_datum(
                                g,
                                a.arg2.cast(),
                                a.arg3.cast(),
                                a.oid1,
                                &raw mut a.flag0,
                            )
                        })?;
                    } else {
                        c_try(|| {
                            group_key_datums(
                                g,
                                set,
                                a.arg4.cast(),
                                a.arg5.cast(),
                                a.arg2.cast(),
                                a.arg3.cast(),
                                u32::MAX,
                            );
                        })?;
                    }
                }
                11 => c_try(|| {
                    if a.flag0 {
                        agg_gen_free((*g).r#gen.cast());
                    } else {
                        agg_gen_unbound((*g).r#gen.cast());
                    }
                })?,
                12 => c_try(|| {
                    if a.flag0 {
                        sift_rec_flush_ht(
                            a.arg0.cast(),
                            a.arg1.cast(),
                            a.arg2,
                            sift_pg_agg_abi::pwt_pg_leaves::fn_ptr(a.arg3.cast_const().cast()),
                            a.arg4,
                        );
                    } else {
                        sift_rec_distinct_count(a.arg0.cast(), a.arg1.cast(), a.value0);
                    }
                })?,
                13 => {
                    if a.flag0 {
                        let ht = a.arg0.cast::<vector::CSiftSaltedHT>();
                        let sh = &*a.arg1.cast::<CSiftRadixShape>();
                        c_try(|| {
                            crate::hooks::sift_ht_init_ex(
                                ht,
                                a.oid1,
                                sh.wide_key,
                                sh.ext_stride,
                                sh.ext_dist_off,
                            );
                            (*ht).inline_ext = sh.inline_ext;
                        })?;
                    } else if a.flag1 {
                        c_try(|| sift_rec_merge(a.arg0.cast(), a.arg1.cast()))?;
                    } else {
                        a.arg2 =
                            c_try(|| sift_rec_merge_state(a.arg0.cast(), a.arg1.cast()))?.cast();
                    }
                }
                14 => {
                    let sh = &*a.arg0.cast::<CSiftRadixShape>();
                    if a.flag0 {
                        if !sh.part_begin.is_null() {
                            let f: unsafe extern "C" fn(*const CSiftRadixShape) =
                                sift_pg_agg_abi::pwt_pg_leaves::fn_ptr(sh.part_begin.cast());
                            c_try(|| f(sh))?;
                        }
                    } else if !sh.held.is_null() {
                        let f: unsafe extern "C" fn(*const CSiftRadixShape) -> u64 =
                            sift_pg_agg_abi::pwt_pg_leaves::fn_ptr(sh.held.cast());
                        a.value0 = c_try(|| f(sh))?;
                    } else {
                        a.value0 = 0;
                    }
                }
                15 => match a.index0 {
                    0 => {
                        a.flag0 = c_try(|| {
                            group_compact_batch(g, set, a.arg2.cast(), a.arg3.cast(), a.arg4.cast())
                        })?;
                    }
                    1 => {
                        c_try(|| group_gid_fold_slice(g, set, a.oid1 as u16, a.arg2.cast()))?;
                    }
                    2 => c_try(|| {
                        crate::hooks::sift_hbytes_put(
                            a.arg0.cast(),
                            a.arg1.cast_const().cast(),
                            a.oid1 as usize,
                        );
                    })?,
                    3 => {
                        a.arg2 = c_try(|| {
                            crate::hooks::sift_hbytes_room(a.arg0.cast(), a.value0 as usize)
                        })?
                        .cast();
                    }
                    4 => {
                        let b = &mut *a.arg0.cast::<acc::CSiftAggBudget>();
                        *b = FromZeros::new_zeroed();
                        b.total = a.value0;
                    }
                    _ => {
                        let tracked = &mut *a.arg1.cast::<u64>();
                        let old = *tracked;
                        let new_b = a.value0;
                        *tracked = new_b;
                        if !a.arg0.is_null() && new_b != old {
                            let b = &mut *a.arg0.cast::<acc::CSiftAggBudget>();
                            let c = a.oid1 as usize;
                            if new_b > old {
                                let d = new_b - old;
                                b.comp_cur[c] = b.comp_cur[c].wrapping_add(d);
                                b.reserved = b.reserved.wrapping_add(d);
                                if b.comp_cur[c] > b.comp_peak[c] {
                                    b.comp_peak[c] = b.comp_cur[c];
                                }
                                if b.reserved > b.peak_total {
                                    b.peak_total = b.reserved;
                                }
                            } else {
                                let d = old - new_b;
                                b.comp_cur[c] = b.comp_cur[c].saturating_sub(d);
                                b.reserved = b.reserved.saturating_sub(d);
                            }
                        }
                    }
                },
                _ => match a.index0 {
                    0 => {
                        a.arg3 = c_try(|| {
                            sift_ht_upsert_wide_lazy(
                                (&raw mut (*set).ht),
                                a.value0,
                                a.arg2.cast_const().cast(),
                                a.oid1,
                                u64::from(a.flag0),
                                &raw mut a.flag1,
                            )
                        })?
                        .cast();
                    }
                    1 => c_try(|| sift_ht_reserve_batch((&raw mut (*set).ht), a.oid1))?,
                    2 => c_try(|| {
                        if !(*set).tlht.is_null() {
                            sift_tlht_upsert_batch(
                                (*set).tlht.cast(),
                                (*g).hash.as_ptr(),
                                (*g).ikey.as_ptr().cast(),
                                u32::from(a.oid1 as u16),
                                (*g).slots.as_mut_ptr(),
                            );
                        } else {
                            sift_ht_upsert_batch(
                                &raw mut (*set).ht,
                                (*g).hash.as_ptr(),
                                (*g).ikey.as_ptr(),
                                u32::from(a.oid1 as u16),
                                (*g).slots.as_mut_ptr(),
                            );
                        }
                    })?,
                    3 => c_try(|| {
                        sift_str_batch_upsert(
                            (&raw mut (*set).ht),
                            a.arg2.cast(),
                            (*g).sel.as_ptr(),
                            a.oid1 as u16,
                            (*g).hash.as_mut_ptr(),
                            (*g).slots.as_mut_ptr(),
                        );
                    })?,
                    4 => c_try(|| sift_ht_presize(&raw mut (*set).ht, a.oid1))?,
                    5 => c_try(|| {
                        sift_wide_batch_init((&raw mut (*g).wb), (*g).cx, a.oid1 as u16);
                    })?,
                    6 => {
                        sift_pg_base::guard::call_host(|__err| {
                            sift_rs_wide_dict_upsert(
                                sift_pg_agg_exec::group::fast::SiftRsWideDictUpsertArgs {
                                    wb: (&raw mut (*g).wb),
                                    cx: (*g).cx,
                                    ht: (&raw mut (*set).ht),
                                    kidx: (*set).kidx.as_ptr(),
                                    nk: (*set).nk,
                                    keyvec: a.arg2.cast(),
                                    sel: (*g).sel.as_ptr(),
                                    n: a.oid1 as u16,
                                    hash: (*g).hash.as_mut_ptr(),
                                    slots: (*g).slots.as_mut_ptr(),
                                    handled_out: &mut a.flag0,
                                    err: __err,
                                },
                            )
                        })?;
                    }
                    _ => call_host(|err| {
                        let st = sift_rs_wide_batch_build(
                            (&raw mut (*g).wb),
                            (*set).kidx.as_ptr(),
                            (*set).nk,
                            a.arg2.cast(),
                            (*g).sel.as_ptr(),
                            a.oid1 as u16,
                            err,
                        );
                        if !st.is_ok() {
                            return st;
                        }
                        sift_rs_wide_batch_upsert(
                            (&raw mut (*set).ht),
                            (&raw mut (*g).wb),
                            a.oid1 as u16,
                            (*g).slots.as_mut_ptr(),
                            err,
                        )
                    })?,
                },
            }
            Ok(())
        }
    }
}
impl GroupUpdate {
    pub(crate) unsafe fn execute_raw(
        &mut self,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus {
        unsafe { crate::guard::run_ffi(err, || self.execute()) }
    }
}
impl Request for Parallel {
    fn execute(&mut self) -> Result<(), SiftError> {
        let a = self;
        unsafe {
            let st = agg_state_tail(a.arg0.cast());
            if a.oid0 == 8 {
                match a.index0 {
                    0 => {
                        a.flag0 = c_try(|| {
                            crate::hooks::sift_agg_par_node_attached(st.par.cast_const().cast())
                        })?;
                    }
                    1 => c_try(|| {
                        sift_agg_par_node_summary(st.par.cast_const().cast(), a.arg1.cast())
                    })?,
                    2 => c_try(|| {
                        crate::hooks::sift_agg_par_node_set_alone(st.par.cast(), a.flag0);
                    })?,
                    3 => {
                        c_try(|| {
                            key_filters::sift_agg_star_set_budget(st.star.cast(), a.arg1);
                        })?;
                        a.flag0 = c_try(|| sift_agg_star_one_pass(st.star.cast_const().cast()))?;
                    }
                    4 => {
                        if a.flag0 {
                            c_try(|| sift_agg_star_close(st.star.cast()))?;
                        } else {
                            let _ = c_try(|| {
                                key_filters::sift_agg_star_cache(
                                    st.star.cast(),
                                    &raw mut a.oid1,
                                    &raw mut a.oid2,
                                )
                            })?;
                        }
                    }
                    5 => {
                        if a.flag0 {
                            c_try(|| {
                                scope::sift_agg_fuse_detach(&raw mut st.arm);
                            })?;
                        } else {
                            a.value0 = c_try(|| {
                                scope::sift_agg_fuse_parts_sig(st.spec.cast(), st.nsources)
                            })?;
                        }
                    }
                    6 => {
                        a.flag0 = if a.flag2 {
                            let st1 = agg_state_tail(a.arg1.cast());
                            c_try(|| {
                                scope::sift_agg_fuse_same_parts(
                                    st.spec.cast(),
                                    st.nsources,
                                    st1.spec.cast(),
                                    st1.nsources,
                                )
                            })?
                        } else {
                            let st1 = agg_state_tail(a.arg1.cast());
                            c_try(|| {
                                route_plan::sift_agg_scope_routers_equal(
                                    st1.sources.cast(),
                                    st.sources.cast(),
                                )
                            })?
                        };
                    }
                    7 => c_try(|| {
                        crate::hooks::sift_agg_gpu_end(&raw mut st.gpu);
                    })?,
                    8 => c_try(|| {
                        sift_agg_rows_finish(st.rows.cast());
                        sift_agg_rows_skip(st.rows.cast(), a.number0);
                    })?,
                    _ => {
                        a.flag0 = c_try(|| {
                            sift_agg_rows_next(st.rows.cast(), &raw mut a.oid1, &raw mut a.value0)
                        })?;
                    }
                }
            } else {
                let c_ptr = a.arg1.cast::<fuse_scope::CSiftAggFuseCohort>();
                match a.index0 {
                    0 => {
                        let c = &mut *c_ptr;
                        let unnest = !(*st.spec).ext.is_null() && (*(*st.spec).ext).unnest;
                        *a = Self::default();
                        a.arg2 = (&raw mut c.budget).cast();
                        a.index1 = c.narms;
                        a.flag0 = unnest;
                    }
                    1 => {
                        let arms = scope::cohort_arms_ptr(c_ptr);
                        a.arg2 = ((*(*arms.add(a.index1 as usize))).owner).cast();
                    }
                    2 => {
                        if !a.arg2.is_null() {
                            st.gcx = a.arg2.cast();
                        }
                        if !a.arg3.is_null() {
                            st.exec_budget = a.arg3.cast();
                        }
                        if !a.arg4.is_null() {
                            st.group = a.arg4.cast();
                        }
                        st.ran = true;
                    }
                    _ => (*c_ptr).ran = true,
                }
            }
            Ok(())
        }
    }
}
