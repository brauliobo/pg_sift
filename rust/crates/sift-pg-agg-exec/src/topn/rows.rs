use crate::abi::spec::{CSiftAggSpec, agg_col_same};
use crate::abi::vec::{CSiftBatchSel, SVEC_DICT32};
use crate::common::pg_alloc_bytes;
use crate::consts::{
    DATEOID, INT2OID, INT4OID, INT8OID, SIFT_AGG_MAX_KEYS, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
    VARCHAROID,
};
use crate::par::wordsink::SAGG_SRC_ATTR;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::topn::rows_filter::{code_range, simd_filter_key0};
use crate::topn::topk_run::{
    CSiftAggTopKRun, sift_agg_topk_run_end, sift_agg_topk_run_worst, sift_rs_topk_run_finish,
    sift_rs_topk_run_new, sift_rs_topk_run_next, sift_rs_topk_run_put, sift_rs_topk_run_wants,
    sift_rs_topk_run_wants_compare,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
pub use sift_abi::agg::{SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SAGG_SRC_DIM;
use sift_pg_base::pg::check_interrupts;
pub use sift_pg_core::sys::runtime::shm_par::{
    sift_bound_i64, sift_bound_key_i64, sift_bound_load, sift_bound_raise,
};
use sift_vec::VEC_WORDS;
const SHORT_TEXT_MAX: usize = 126;
pub use crate::abi::par::SIFT_AGG_ROWS_ALL;
const SIFT_AGG_ROWS_ADDR_BITS: u32 = 48;
pub const SIFT_COLW_32: usize = 2;
pub use crate::abi::win_topn::CSiftF2Bound;
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggRows {
    pub spec: *const CSiftAggSpec,
    pub run: *mut CSiftAggTopKRun,
    pub sort: *mut c_void,
    pub in_slot: *mut c_void,
    pub out_slot: *mut c_void,
    pub tmp: *mut HostMemCtx,
    pub values: [u64; SIFT_AGG_MAX_KEYS + 1],
    pub isnull: [bool; SIFT_AGG_MAX_KEYS + 1],
    pub base_typid: [u32; SIFT_AGG_MAX_KEYS],
    pub sbuf: [[u8; SHORT_TEXT_MAX + 1]; SIFT_AGG_MAX_KEYS],
    pub bound: CSiftF2Bound,
    pub shared_bound: *mut u64,
    pub bounded: bool,
    pub by_code: bool,
    pub simd_key0: bool,
    pub text_items: u32,
    pub desc: bool,
    pub source: u64,
    pub coded_out: u64,
    pub simd_pruned: u64,
}
#[repr(C)]
struct RowCand {
    r: *const CSiftAggRows,
    keyvec: *const *mut CSiftVec,
    row: u16,
    sbuf: [u8; SHORT_TEXT_MAX + 1],
}
#[repr(C)]
struct DatumCand {
    r: *const CSiftAggRows,
    values: *const u64,
    isnull: *const bool,
}
pub use crate::common::sift_r3_mcxt_reset;
pub use crate::leaf::{
    sift_r3_ps_collate_is_c, sift_r3_rows_cand_compare_fn, sift_r3_rows_datum_f4_wide,
    sift_r3_rows_datum_value_fn, sift_r3_rows_init_pg, sift_r3_rows_int_key_datum,
    sift_r3_rows_key_datum, sift_r3_rows_sort_end, sift_r3_rows_sort_finish,
    sift_r3_rows_sort_next, sift_r3_rows_sort_put, sift_r3_rows_sort_skip, sift_r3_rows_text_datum,
};
#[inline]
const fn text_type(typid: u32) -> bool {
    typid == TEXTOID || typid == VARCHAROID
}
#[inline]
const fn bound_type(typid: u32) -> bool {
    matches!(
        typid,
        INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
    )
}
#[inline]
pub(super) const fn bound_value(typid: u32, d: u64) -> i64 {
    if typid == INT2OID {
        (d as i16) as i64
    } else if typid == INT4OID || typid == DATEOID {
        (d as i32) as i64
    } else {
        d as i64
    }
}
#[inline]
pub const fn one_key(spec: &CSiftAggSpec) -> bool {
    spec.ntopk == 1 && !spec.topk_ties
}
unsafe fn by_code(spec: &CSiftAggSpec) -> bool {
    unsafe {
        let tk0 = spec.topk_item[0];
        let key0 = &*spec.key.add(tk0.pos as usize);
        key0.derive == 0
            && key0.src != SAGG_SRC_DIM
            && text_type(key0.typid)
            && tk0.collid != 0
            && sift_r3_ps_collate_is_c(tk0.collid)
    }
}
pub unsafe fn sift_agg_rows_code_key(spec: *const CSiftAggSpec, k: i32) -> bool {
    unsafe {
        let spec = &*spec;
        if !spec.rows || !by_code(spec) {
            return false;
        }
        let tk0 = spec.topk_item[0];
        agg_col_same(&*spec.key.add(k as usize), &*spec.key.add(tk0.pos as usize))
    }
}
pub unsafe fn sift_agg_rows_coded_out(r: *const CSiftAggRows) -> u64 {
    unsafe { (*r).coded_out }
}
pub unsafe fn sift_agg_rows_simd_pruned(r: *const CSiftAggRows) -> u64 {
    unsafe { (*r).simd_pruned }
}
pub unsafe fn sift_agg_rows_bound(r: *const CSiftAggRows) -> *const CSiftF2Bound {
    unsafe {
        let r = &*r;
        if r.bounded { &r.bound } else { ptr::null() }
    }
}
pub unsafe fn sift_agg_rows_set_shared_bound(r: *mut CSiftAggRows, shared: *mut u64) {
    unsafe { (*r).shared_bound = shared };
}
pub unsafe fn sift_agg_rows_sync_bound(r_ptr: *mut CSiftAggRows) {
    unsafe {
        let r = &mut *r_ptr;
        if !r.bounded || r.shared_bound.is_null() {
            return;
        }
        if r.bound.active && !r.bound.worst_null {
            let key = sift_bound_key_i64(r.bound.value, r.bound.desc);
            if key != 0 {
                sift_bound_raise(r.shared_bound.cast(), key);
            }
        }
        let sb = sift_bound_load(r.shared_bound.cast());
        if sb != 0 {
            let sv = sift_bound_i64(sb, r.bound.desc);
            if !r.bound.active
                || (!r.bound.worst_null
                    && if r.bound.desc {
                        sv > r.bound.value
                    } else {
                        sv < r.bound.value
                    })
            {
                r.bound.active = true;
                r.bound.worst_null = false;
                r.bound.value = sv;
            }
        }
    }
}
pub unsafe fn sift_agg_rows_source(r: *mut CSiftAggRows, source: u32) {
    unsafe { (*r).source = u64::from(source) << SIFT_AGG_ROWS_ADDR_BITS };
}
pub unsafe fn sift_agg_rows_key(r: *const CSiftAggRows, key: i32, isnull: *mut bool) -> u64 {
    unsafe {
        let rr = &*r;
        *isnull = rr.isnull[key as usize];
        rr.values[key as usize]
    }
}
pub unsafe extern "C" fn sift_rs_rows_datum_value_cb(
    ctx: *mut c_void,
    item: i32,
    isnull: *mut bool,
) -> u64 {
    sift_pg_base::ffi_catch_or!(0, {
        unsafe {
            let c = &*ctx.cast::<DatumCand>();
            let tk = (*(*c.r).spec).topk_item[item as usize];
            let pos = tk.pos as usize;
            *isnull = *c.isnull.add(pos);
            *c.values.add(pos)
        }
    })
}
unsafe fn rows_keep(r: &mut CSiftAggRows) -> Result<(), SiftError> {
    unsafe {
        if r.sort.is_null() {
            return sift_rs_topk_run_put(&mut *r.run, r.values.as_ptr(), r.isnull.as_ptr());
        }
        let n = (*r.spec).nkeys + 1;
        sift_r3_rows_sort_put(
            r.sort.cast(),
            r.in_slot.cast(),
            n,
            r.values.as_ptr(),
            r.isnull.as_ptr(),
        )
    }
}
#[inline]
pub unsafe fn rows_worst(r: &CSiftAggRows, item: i32, value: &mut u64, isnull: &mut bool) -> bool {
    r.sort.is_null() && unsafe { sift_agg_topk_run_worst(r.run, item, value, isnull) }
}
pub unsafe fn sift_rs_agg_rows_new(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
) -> Result<*mut CSiftAggRows, SiftError> {
    unsafe {
        let r_ptr = pg_alloc_bytes(cx, size_of::<CSiftAggRows>(), 8, true)?.cast::<CSiftAggRows>();
        let r = &mut *r_ptr;
        let spec_ref = &*spec;
        r.spec = spec;
        let tk0 = spec_ref.topk_item[0];
        let key0 = &*spec_ref.key.add(tk0.pos as usize);
        r.bounded = !spec_ref.rows_unbounded
            && key0.derive == 0
            && key0.src == SAGG_SRC_ATTR
            && key0.jmember == 0
            && bound_type(key0.typid);
        r.by_code = by_code(spec_ref);
        let mut tupdesc = ptr::null_mut();
        sift_r3_rows_init_pg(
            cx,
            spec,
            r.base_typid.as_mut_ptr(),
            &mut r.text_items,
            &mut r.simd_key0,
            &mut r.desc,
            r.bounded,
            r.by_code,
            &mut tupdesc,
            (&raw mut r.sort).cast(),
            (&raw mut r.in_slot).cast(),
            (&raw mut r.out_slot).cast(),
            &mut r.tmp,
        )?;
        if spec_ref.topk != SIFT_AGG_ROWS_ALL {
            r.run = sift_rs_topk_run_new(cx, spec, tupdesc.cast())?;
        }
        if r.bounded || r.by_code {
            r.bound = CSiftF2Bound {
                active: false,
                desc: r.desc,
                nulls_first: tk0.nulls_first,
                ties: !one_key(spec_ref),
                worst_null: false,
                _pad: [0; 3],
                value: 0,
            };
        }
        Ok(r_ptr)
    }
}
pub unsafe fn sift_rs_agg_rows_put(
    r_ptr: *mut CSiftAggRows,
    values: *const u64,
    isnull: *const bool,
    tid: u64,
) -> Result<(), SiftError> {
    unsafe {
        if (*r_ptr).sort.is_null() {
            let mut c = DatumCand {
                r: r_ptr,
                values,
                isnull,
            };
            if !sift_rs_topk_run_wants(
                &mut *(*r_ptr).run,
                sift_r3_rows_datum_value_fn(),
                (&raw mut c).cast(),
            )? {
                return Ok(());
            }
        }
        let r = &mut *r_ptr;
        let nkeys = (*r.spec).nkeys as usize;
        sift_pg_base::guard::copy_opt(values, r.values.as_mut_ptr(), nkeys);
        sift_pg_base::guard::copy_opt(isnull, r.isnull.as_mut_ptr(), nkeys);
        r.values[nkeys] = tid | r.source;
        r.isnull[nkeys] = false;
        rows_keep(r)
    }
}
pub unsafe fn sift_rs_agg_rows_update(
    r_ptr: *mut CSiftAggRows,
    bs_ptr: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    tid: *const u64,
) -> Result<(), SiftError> {
    unsafe {
        let bs = &*bs_ptr;
        let sel = crate::views::SelView::new(bs);
        let n_raw = sel.n_raw();
        let nkeys = (*(*r_ptr).spec).nkeys as usize;
        let kvecs = crate::guard::opt_slice(keyvec, nkeys);
        let tids = crate::guard::opt_slice(tid, n_raw);
        let tk0 = (*(*r_ptr).spec).topk_item[0];
        let k0 = &*kvecs[tk0.pos as usize];
        let k0_view = crate::views::VecView::with_len(k0, n_raw);
        let coded = (*r_ptr).by_code && k0.r#type == SVEC_DICT32;
        let tmp = (*r_ptr).tmp;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(tmp);
        let res = (|| -> Result<(), SiftError> {
            let (mut lo, mut hi) = if coded {
                code_range(&mut *r_ptr, &k0_view)?
            } else {
                (0, u32::MAX)
            };
            let mut cand_buf = [0u64; VEC_WORDS];
            let use_cand = simd_filter_key0(&mut *r_ptr, bs, k0, coded, lo, hi, &mut cand_buf);
            let mask_slice = if use_cand {
                &cand_buf[..sel.words()]
            } else {
                sel.mask()
            };
            let cmp_fn = sift_r3_rows_cand_compare_fn();
            for (w, &word) in mask_slice.iter().enumerate() {
                let mut bits = word;
                while bits != 0 {
                    let row_u = w * 64 + bits.trailing_zeros() as usize;
                    let row = row_u as u16;
                    bits &= bits - 1;
                    if coded && k0_view.is_valid(row_u) {
                        let code = k0_view.u32s()[row_u];
                        if code > hi || code < lo {
                            (*r_ptr).coded_out += 1;
                            continue;
                        }
                    }
                    if !(*r_ptr).run.is_null() {
                        let mut c = RowCand {
                            r: r_ptr,
                            keyvec,
                            row,
                            sbuf: [0u8; SHORT_TEXT_MAX + 1],
                        };
                        if !sift_rs_topk_run_wants_compare(
                            &mut *(*r_ptr).run,
                            cmp_fn,
                            (&raw mut c).cast(),
                        )? {
                            continue;
                        }
                    }
                    let r = &mut *r_ptr;
                    for (i, &kv) in kvecs.iter().enumerate() {
                        (r.values[i], r.isnull[i]) = sift_r3_rows_key_datum(
                            r.spec,
                            r.base_typid[i],
                            i as i32,
                            kv,
                            row,
                            r.sbuf[i].as_mut_ptr(),
                        )?;
                    }
                    r.values[nkeys] = tids[row_u] | r.source;
                    r.isnull[nkeys] = false;
                    rows_keep(r)?;
                    if coded {
                        (lo, hi) = code_range(r, &k0_view)?;
                    }
                }
            }
            Ok(())
        })();
        drop(_old_mcxt);
        sift_r3_mcxt_reset(tmp);
        res?;
        if (*r_ptr).bounded {
            {
                let r = &mut *r_ptr;
                let (mut worst, mut worst_null) = (0u64, false);
                let has_w = rows_worst(r, 0, &mut worst, &mut worst_null);
                r.bound.active = has_w && (!worst_null || r.bound.nulls_first);
                r.bound.worst_null = worst_null;
                if r.bound.active && !worst_null {
                    let typid = (*(*r.spec).key.add(tk0.pos as usize)).typid;
                    r.bound.value = bound_value(typid, worst);
                }
            }
            sift_agg_rows_sync_bound(r_ptr);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_agg_rows_put_raw(
    r_ptr: *mut CSiftAggRows,
    ival: *const i64,
    str_p: *const *const u8,
    slen: *const u32,
    isnull: *const bool,
    tid: u64,
) -> Result<(), SiftError> {
    unsafe {
        let tmp = (*r_ptr).tmp;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(tmp);
        let (nkeys, keys) = ((*(*r_ptr).spec).nkeys as usize, (*(*r_ptr).spec).key);
        let keys_s = crate::guard::opt_slice(keys, nkeys);
        let isnull_s = crate::guard::opt_slice(isnull, nkeys);
        let str_s = crate::guard::opt_slice(str_p, nkeys);
        let slen_s = crate::guard::opt_slice(slen, nkeys);
        let ival_s = crate::guard::opt_slice(ival, nkeys);
        let res = (|| -> Result<(), SiftError> {
            {
                let r = &mut *r_ptr;
                for i in 0..nkeys {
                    let isn = isnull_s[i];
                    r.isnull[i] = isn;
                    if isn {
                        r.values[i] = 0;
                    } else {
                        let typid = keys_s[i].typid;
                        if text_type(typid) {
                            r.values[i] = sift_r3_rows_text_datum(
                                str_s[i],
                                slen_s[i],
                                r.sbuf[i].as_mut_ptr(),
                            )?;
                        } else {
                            r.values[i] = sift_r3_rows_int_key_datum(typid, ival_s[i]);
                        }
                    }
                }
                r.values[nkeys] = tid | r.source;
                r.isnull[nkeys] = false;
            }
            if (*r_ptr).sort.is_null() {
                let mut c = DatumCand {
                    r: r_ptr,
                    values: (*r_ptr).values.as_ptr(),
                    isnull: (*r_ptr).isnull.as_ptr(),
                };
                if !sift_rs_topk_run_wants(
                    &mut *(*r_ptr).run,
                    sift_r3_rows_datum_value_fn(),
                    (&raw mut c).cast(),
                )? {
                    return Ok(());
                }
            }
            rows_keep(&mut *r_ptr)
        })();
        drop(_old_mcxt);
        sift_r3_mcxt_reset(tmp);
        res
    }
}
pub unsafe fn sift_rs_agg_rows_finish(r: &mut CSiftAggRows) -> Result<(), SiftError> {
    unsafe {
        if !r.sort.is_null() {
            sift_r3_rows_sort_finish(r.sort.cast())
        } else {
            sift_rs_topk_run_finish(r.run)
        }
    }
}
pub unsafe fn sift_agg_rows_end(r_ptr: *mut CSiftAggRows) {
    unsafe {
        let r = &mut *r_ptr;
        if !r.run.is_null() {
            sift_agg_topk_run_end(r.run);
            return;
        }
        if r.sort.is_null() {
            return;
        }
        sift_r3_rows_sort_end(r.sort.cast(), r.in_slot.cast(), r.out_slot.cast());
        r.sort = ptr::null_mut();
    }
}
pub unsafe fn sift_rs_agg_rows_next(
    r: &mut CSiftAggRows,
    source: *mut u32,
    tid: *mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let nkeys = (*r.spec).nkeys as usize;
        let got = if r.sort.is_null() {
            sift_rs_topk_run_next(r.run, r.values.as_mut_ptr(), r.isnull.as_mut_ptr())?
        } else {
            sift_r3_rows_sort_next(
                r.sort.cast(),
                r.out_slot.cast(),
                (nkeys + 1) as i32,
                r.values.as_mut_ptr(),
                r.isnull.as_mut_ptr(),
            )?
        };
        if !got {
            return Ok(false);
        }
        let addr = r.values[nkeys];
        *source = (addr >> SIFT_AGG_ROWS_ADDR_BITS) as u32;
        *tid = addr & ((1u64 << SIFT_AGG_ROWS_ADDR_BITS) - 1);
        Ok(true)
    }
}
pub unsafe fn sift_rs_agg_rows_skip(r: &mut CSiftAggRows, mut n: i64) -> Result<(), SiftError> {
    unsafe {
        if !r.sort.is_null() {
            return sift_r3_rows_sort_skip(r.sort.cast(), n);
        }
        while n > 0 {
            n -= 1;
            if !sift_rs_topk_run_next(r.run, r.values.as_mut_ptr(), r.isnull.as_mut_ptr())? {
                return Ok(());
            }
            check_interrupts()?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_rows_text_at(
    v: *const CSiftVec,
    row: u16,
    ptr_out: *mut *const u8,
    len_out: *mut u32,
) {
    unsafe {
        let row_u = usize::from(row);
        let bytes = crate::views::VecView::with_len(&*v, row_u + 1).str_at(row_u);
        *len_out = bytes.len() as u32;
        *ptr_out = bytes.as_ptr();
    }
}
