use crate::abi::vec::SVEC_I32;
use crate::c::sift_host_alloc;
use crate::shared::exec_abi_vec::CSiftVec;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_exec::inset::{
    INSET_PLAIN_LIMIT, inset_filter_bitmap, inset_populate, inset_sort_dedup, inset_table_dims,
    inset_types_ok,
};
use sift_pg_base::abi::consts::MAX_ALLOC_SIZE;
/// C-ABI mirror of `SiftAggInSet` in `src/agg/planning.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggInSet {
    pub slot: i32,
    pub n: i32,
    pub vals: *const i64,
    pub vmin: i64,
    pub vmax: i64,
    pub bloom: *mut u64,
    pub bloom_mask: u32,
    pub table: *mut i64,
    pub table_mask: u32,
    pub has_empty: bool,
}
use crate::abi::handles::sift_r3_agv_work_mem_kb;
pub unsafe fn sift_rs_agg_inset_index(
    keep: *mut HostMemCtx,
    s: *mut CSiftAggInSet,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let set = &mut *s;
        let vals = if set.n > 0 && !set.vals.is_null() {
            crate::guard::opt_slice(set.vals, set.n.max(0) as usize)
        } else {
            &[]
        };
        if let (Some(&first), Some(&last)) = (vals.first(), vals.last()) {
            set.vmin = first;
            set.vmax = last;
        } else {
            set.vmin = i64::MAX;
            set.vmax = i64::MIN;
        }
        set.bloom = ptr::null_mut();
        set.table = ptr::null_mut();
        set.has_empty = false;
        if set.n <= INSET_PLAIN_LIMIT {
            return SiftStatus::Ok;
        }
        let (words, cap) = inset_table_dims(set.n as u32);
        let wm_bytes = (sift_r3_agv_work_mem_kb().max(0) as usize).saturating_mul(1024);
        let table_bytes = (cap as usize).saturating_mul(core::mem::size_of::<i64>());
        if table_bytes > MAX_ALLOC_SIZE.min(wm_bytes) {
            return SiftStatus::Ok;
        }
        let bloom_bytes = (words as usize) * core::mem::size_of::<u64>();
        let (bloom, table) = {
            let bloom = sift_host_alloc(keep, ptr::null_mut(), bloom_bytes, 8, true, err);
            if bloom.is_null() {
                return SiftStatus::ErrOom;
            }
            let table = sift_host_alloc(keep, ptr::null_mut(), table_bytes, 8, false, err);
            if table.is_null() {
                return SiftStatus::ErrOom;
            }
            (bloom.cast::<u64>(), table.cast::<i64>())
        };
        set.bloom = bloom;
        set.bloom_mask = words - 1;
        set.table = table;
        set.table_mask = cap - 1;
        let (bloom_s, table_s) = (
            crate::guard::opt_slice_mut(bloom, words as usize),
            crate::guard::opt_slice_mut(table, cap as usize),
        );
        set.has_empty = inset_populate(vals, bloom_s, table_s);
        SiftStatus::Ok
    }
}
pub unsafe extern "C" fn sift_agg_inset_filter(
    s: *const CSiftAggInSet,
    col: *const CSiftVec,
    n: u16,
    out: *mut u64,
    left: u16,
) -> u16 {
    let n_u = usize::from(n);
    let words = n_u.div_ceil(64);
    if words == 0 {
        return left;
    }
    let (set, vals, bloom, table, valid, d32, d64, out_s) = unsafe {
        let (set, vec) = (&*s, &*col);
        let vals = if set.n > 0 && !set.vals.is_null() {
            crate::guard::opt_slice(set.vals, set.n.max(0) as usize)
        } else {
            &[]
        };
        let (bloom, table) = if !set.bloom.is_null() && !set.table.is_null() {
            (
                Some(crate::guard::opt_slice(
                    set.bloom,
                    (set.bloom_mask as usize) + 1,
                )),
                Some(crate::guard::opt_slice(
                    set.table,
                    (set.table_mask as usize) + 1,
                )),
            )
        } else {
            (None, None)
        };
        let valid = (!vec.valid.is_null()).then(|| crate::guard::opt_slice(vec.valid, words));
        let (d32, d64) = if vec.r#type == SVEC_I32 {
            (
                Some({
                    let ptr: *const i32 = vec.data.cast();
                    crate::guard::opt_slice(ptr, n_u)
                }),
                None,
            )
        } else {
            (
                None,
                Some({
                    let ptr: *const i64 = vec.data.cast();
                    crate::guard::opt_slice(ptr, n_u)
                }),
            )
        };
        let out_s = crate::guard::opt_slice_mut(out, words);
        (set, vals, bloom, table, valid, d32, d64, out_s)
    };
    inset_filter_bitmap(
        set.vmin,
        set.vmax,
        set.has_empty,
        vals,
        bloom,
        table,
        valid,
        d32,
        d64,
        out_s,
        left,
    )
}
pub unsafe fn sift_rs_agg_inset_sort_dedup(vals: *mut i64, len: i32) -> i32 {
    if len <= 1 || vals.is_null() {
        return len.max(0);
    }
    let s = unsafe { crate::guard::opt_slice_mut(vals, len.max(0) as usize) };
    inset_sort_dedup(s) as i32
}
pub fn sift_rs_agg_inset_types_ok(arr_elem: u32, vartype: u32) -> bool {
    inset_types_ok(arr_elem, vartype)
}
