use crate::abi::spec::{CSiftAggSpec, agg_col_same};
use crate::abi::vec::{CSiftBatchSel, SVEC_DICT32};
use crate::common::pg_alloc_bytes;
use crate::consts::{
    DATEOID, INT2OID, INT4OID, INT8OID, SIFT_AGG_MAX_KEYS, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};
use crate::par::wordsink::SAGG_SRC_ATTR;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::topn::rows_filter::{code_range, simd_filter_key0};
use crate::topn::topk_run::{
    CSiftAggTopKRun, sift_agg_topk_run_end, sift_agg_topk_run_worst, sift_rs_topk_run_finish, sift_rs_topk_run_new,
    sift_rs_topk_run_next, sift_rs_topk_run_put, sift_rs_topk_run_wants, sift_rs_topk_run_wants_compare,
};
use core::ffi::c_void;
use core::mem::size_of;
use sift_abi::HostMemCtx;
pub use sift_abi::agg::{SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SAGG_SRC_DIM;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::check_interrupts;
use sift_pg_core::sys::runtime::shm_par::{CAtomicBound, sift_bound_i64, sift_bound_key_i64};
use sift_vec::VEC_WORDS;
const SHORT_TEXT_MAX: usize = 126;
pub use crate::abi::par::SIFT_AGG_ROWS_ALL;
const SIFT_AGG_ROWS_ADDR_BITS: u32 = 48;
pub use crate::abi::win_topn::CSiftF2Bound;
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggRows {
    pub(crate) spec: *const CSiftAggSpec,
    pub(super) run: *mut CSiftAggTopKRun,
    pub(crate) sort: *mut c_void,
    pub(crate) in_slot: *mut c_void,
    pub(crate) out_slot: *mut c_void,
    pub(crate) tmp: *mut HostMemCtx,
    pub(crate) values: [u64; SIFT_AGG_MAX_KEYS + 1],
    pub(crate) isnull: [bool; SIFT_AGG_MAX_KEYS + 1],
    pub(crate) base_typid: [u32; SIFT_AGG_MAX_KEYS],
    pub(super) sbuf: [[u8; SHORT_TEXT_MAX + 1]; SIFT_AGG_MAX_KEYS],
    pub(super) bound: CSiftF2Bound,
    pub(super) shared_bound: Option<&'static CAtomicBound>,
    pub(crate) bounded: bool,
    pub(crate) by_code: bool,
    pub(crate) simd_key0: bool,
    pub(crate) text_items: u32,
    pub(crate) desc: bool,
    pub(super) source: u64,
    pub(super) coded_out: u64,
    pub(super) simd_pruned: u64,
}
#[repr(C)]
struct RowCand {
    r: *const CSiftAggRows,
    keyvec: *const *mut CSiftVec,
    row: u16,
    sbuf: [u8; SHORT_TEXT_MAX + 1],
}
pub use crate::common::sift_r3_mcxt_reset;
pub use crate::leaf::{
    sift_r3_ps_collate_is_c, sift_r3_rows_cand_compare_fn, sift_r3_rows_datum_f4_wide, sift_r3_rows_init_pg,
    sift_r3_rows_int_key_datum, sift_r3_rows_key_datum, sift_r3_rows_sort_end, sift_r3_rows_sort_finish,
    sift_r3_rows_sort_next, sift_r3_rows_sort_put, sift_r3_rows_sort_skip, sift_r3_rows_text_datum,
};
#[inline]
const fn text_type(typid: u32) -> bool {
    typid == TEXTOID || typid == VARCHAROID
}
#[inline]
const fn bound_type(typid: u32) -> bool {
    matches!(typid, INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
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
        let key0 = &spec.keys[tk0.pos as usize];
        key0.derive == 0
            && key0.src != SAGG_SRC_DIM
            && text_type(key0.typid)
            && tk0.collid != 0
            && sift_r3_ps_collate_is_c(tk0.collid)
    }
}
pub unsafe fn sift_agg_rows_code_key(spec: &CSiftAggSpec, k: i32) -> bool {
    unsafe {
        if !spec.rows || !by_code(spec) {
            return false;
        }
        let tk0 = spec.topk_item[0];
        agg_col_same(&spec.keys[k as usize], &spec.keys[tk0.pos as usize])
    }
}
pub fn sift_agg_rows_bound(rows: Option<PgRef<'_, CSiftAggRows>>) -> Option<PgRef<'_, CSiftF2Bound>> {
    let r = rows?.as_ptr();
    unsafe { PgRef::from_raw(&raw const (*r).bound).filter(|_| (*r).bounded) }
}
impl CSiftAggRows {
    /// Rows that their encoded sort key kept out.
    pub const fn coded_out(&self) -> u64 {
        self.coded_out
    }
    pub const fn simd_pruned(&self) -> u64 {
        self.simd_pruned
    }
    /// The source that the next rows come from.
    pub fn set_source(&mut self, source: u32) {
        self.source = u64::from(source) << SIFT_AGG_ROWS_ADDR_BITS;
    }
    /// A key of the current row, and whether it is NULL.
    pub fn key(&self, key: i32) -> (u64, bool) {
        (self.values[key as usize], self.isnull[key as usize])
    }
    /// Shares the bound with the other workers of a scan.
    pub fn share_bound(&mut self, shared: Option<&'static CAtomicBound>) {
        self.shared_bound = shared;
    }
    /// Gives the bound to the other workers, and takes theirs when it is better.
    pub fn sync_bound(&mut self) {
        let Some(shared) = self.shared_bound.filter(|_| self.bounded) else { return };
        let bound = &mut self.bound;
        if bound.active && !bound.worst_null {
            let key = sift_bound_key_i64(bound.value, bound.desc);
            if key != 0 {
                shared.raise(key);
            }
        }
        let key = shared.load();
        if key != 0 {
            let value = sift_bound_i64(key, bound.desc);
            let better = if bound.desc { value > bound.value } else { value < bound.value };
            if !bound.active || (!bound.worst_null && better) {
                (bound.active, bound.worst_null, bound.value) = (true, false, value);
            }
        }
    }
}
unsafe fn rows_keep(r: &mut CSiftAggRows) -> Result<(), SiftError> {
    unsafe {
        if r.sort.is_null() {
            return sift_rs_topk_run_put(&mut *r.run, &r.values, &r.isnull);
        }
        sift_r3_rows_sort_put(r)
    }
}
#[inline]
pub unsafe fn rows_worst(r: &CSiftAggRows, item: i32, value: &mut u64, isnull: &mut bool) -> bool {
    r.sort.is_null() && unsafe { sift_agg_topk_run_worst(&*r.run, item, value, isnull) }
}
pub unsafe fn sift_rs_agg_rows_new<'a>(
    cx: &'a HostMemCtx,
    spec_ref: &CSiftAggSpec,
) -> Result<PgRef<'a, CSiftAggRows>, SiftError> {
    unsafe {
        let r = &mut *pg_alloc_bytes(cx.as_ptr(), size_of::<CSiftAggRows>(), 8, true)?.cast::<CSiftAggRows>();
        r.spec = spec_ref;
        let tk0 = spec_ref.topk_item[0];
        let key0 = &spec_ref.keys[tk0.pos as usize];
        r.bounded = !spec_ref.rows_unbounded
            && key0.derive == 0
            && key0.src == SAGG_SRC_ATTR
            && key0.jmember == 0
            && bound_type(key0.typid);
        r.by_code = by_code(spec_ref);
        let tupdesc = sift_r3_rows_init_pg(cx, r)?;
        if spec_ref.topk != SIFT_AGG_ROWS_ALL {
            let desc = tupdesc.ok_or_else(|| SiftError::invariant("missing row sort descriptor"))?;
            r.run = sift_rs_topk_run_new(cx, spec_ref, &*desc.as_ptr())?.as_ptr();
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
        sift_pg_base::pg::planner::live(r)
    }
}
pub unsafe fn sift_rs_agg_rows_put(
    r: &mut CSiftAggRows,
    values: &[u64],
    isnull: &[bool],
    tid: u64,
) -> Result<(), SiftError> {
    unsafe {
        if r.sort.is_null() && !sift_rs_topk_run_wants(&mut *r.run, values, isnull)? {
            return Ok(());
        }
        let nkeys = values.len();
        r.values[..nkeys].copy_from_slice(values);
        r.isnull[..nkeys].copy_from_slice(isnull);
        r.values[nkeys] = tid | r.source;
        r.isnull[nkeys] = false;
        rows_keep(r)
    }
}
pub unsafe fn sift_rs_agg_rows_update(
    r: &mut CSiftAggRows,
    bs: &CSiftBatchSel,
    columns: &[Option<&CSiftVec>],
    tids: &[u64],
) -> Result<(), SiftError> {
    unsafe {
        let sel = crate::views::SelView::new(bs);
        let n_raw = sel.n_raw();
        let nkeys = columns.len();
        let tk0 = (*r.spec).topk_item[0];
        let missing = || SiftError::invariant("missing row sort key");
        let k0 = columns[tk0.pos as usize].ok_or_else(missing)?;
        let mut keys = [k0; SIFT_AGG_MAX_KEYS];
        let kvecs = &mut keys[..nkeys];
        for (key, column) in kvecs.iter_mut().zip(columns) {
            *key = column.ok_or_else(missing)?;
        }
        let k0_view = crate::views::VecView::with_len(k0, n_raw);
        let coded = r.by_code && k0.ty() == SVEC_DICT32;
        let tmp = r.tmp;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(tmp);
        let res = (|| -> Result<(), SiftError> {
            let (mut lo, mut hi) = if coded { code_range(r, &k0_view)? } else { (0, u32::MAX) };
            let mut cand_buf = [0u64; VEC_WORDS];
            let use_cand = simd_filter_key0(r, bs, k0, coded, lo, hi, &mut cand_buf);
            let mask_slice = if use_cand { &cand_buf[..sel.words()] } else { sel.mask() };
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
                            r.coded_out += 1;
                            continue;
                        }
                    }
                    if !r.run.is_null() {
                        let mut c = RowCand { r, keyvec: kvecs.as_ptr().cast(), row, sbuf: [0u8; SHORT_TEXT_MAX + 1] };
                        if !sift_rs_topk_run_wants_compare(&mut *r.run, cmp_fn, &mut c)? {
                            continue;
                        }
                    }
                    for (i, &kv) in kvecs.iter().enumerate() {
                        (r.values[i], r.isnull[i]) =
                            sift_r3_rows_key_datum(&*r.spec, r.base_typid[i], i as i32, kv, row, &mut r.sbuf[i])?;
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
        if r.bounded {
            {
                let (mut worst, mut worst_null) = (0u64, false);
                let has_w = rows_worst(r, 0, &mut worst, &mut worst_null);
                r.bound.active = has_w && (!worst_null || r.bound.nulls_first);
                r.bound.worst_null = worst_null;
                if r.bound.active && !worst_null {
                    let typid = (&*r.spec).keys[tk0.pos as usize].typid;
                    r.bound.value = bound_value(typid, worst);
                }
            }
            r.sync_bound();
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_agg_rows_put_raw<'a>(
    r: &mut CSiftAggRows,
    integer: impl Fn(usize) -> i64,
    text: Option<impl Fn(usize) -> &'a [u8]>,
    nulls: &[bool],
    tid: u64,
) -> Result<(), SiftError> {
    unsafe {
        let tmp = r.tmp;
        let old = sift_pg_base::pg::PgMcxtGuard::switch(tmp);
        let keys = &(*r.spec).keys;
        let res = (|| {
            for (i, key) in keys.iter().enumerate() {
                r.isnull[i] = nulls[i];
                r.values[i] = if nulls[i] {
                    0
                } else if text_type(key.typid) {
                    sift_r3_rows_text_datum(
                        text.as_ref().ok_or_else(|| SiftError::invariant("missing row text columns"))?(i),
                        &mut r.sbuf[i],
                    )?
                } else {
                    sift_r3_rows_int_key_datum(key.typid, integer(i))
                };
            }
            r.values[keys.len()] = tid | r.source;
            r.isnull[keys.len()] = false;
            if r.sort.is_null() && !sift_rs_topk_run_wants(&mut *r.run, &r.values, &r.isnull)? {
                return Ok(());
            }
            rows_keep(r)
        })();
        drop(old);
        sift_r3_mcxt_reset(tmp);
        res
    }
}
pub unsafe fn sift_rs_agg_rows_finish(r: &mut CSiftAggRows) -> Result<(), SiftError> {
    unsafe { if !r.sort.is_null() { sift_r3_rows_sort_finish(r) } else { sift_rs_topk_run_finish(&mut *r.run) } }
}
pub unsafe fn sift_agg_rows_end(r: &mut CSiftAggRows) {
    unsafe {
        if !r.run.is_null() {
            sift_agg_topk_run_end(&mut *r.run);
            return;
        }
        if r.sort.is_null() {
            return;
        }
        sift_r3_rows_sort_end(r);
    }
}
pub unsafe fn sift_rs_agg_rows_next(r: &mut CSiftAggRows) -> Result<Option<(u32, u64)>, SiftError> {
    unsafe {
        let nkeys = (&*r.spec).keys.len();
        if r.sort.is_null() {
            let Some((values, nulls)) = sift_rs_topk_run_next(&mut *r.run)? else { return Ok(None) };
            r.values[..values.len()].copy_from_slice(values);
            r.isnull[..nulls.len()].copy_from_slice(nulls);
        } else if !sift_r3_rows_sort_next(r)? {
            return Ok(None);
        }
        let addr = r.values[nkeys];
        Ok(Some(((addr >> SIFT_AGG_ROWS_ADDR_BITS) as u32, addr & ((1u64 << SIFT_AGG_ROWS_ADDR_BITS) - 1))))
    }
}
pub unsafe fn sift_rs_agg_rows_skip(r: &mut CSiftAggRows, mut n: i64) -> Result<(), SiftError> {
    unsafe {
        if !r.sort.is_null() {
            return sift_r3_rows_sort_skip(r, n);
        }
        while n > 0 {
            n -= 1;
            if sift_rs_topk_run_next(&mut *r.run)?.is_none() {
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
