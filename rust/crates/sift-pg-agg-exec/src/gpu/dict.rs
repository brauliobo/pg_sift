use crate::abi::pg_leaves::{c_try, invariant_check, mcxt_alloc0, pwt_pg_entry};
use crate::gpu::scan_api::CSiftGpuQueryFull;
use crate::gpu::scan_api::CSiftGpuUnit as CSiftGpuUnitFull;
use crate::gpu::scan_api::CSiftGpuUnits as CSiftGpuUnitsFull;
use crate::gpu::scan_api::{CSiftGpuUnit, CSiftGpuUnits};
use crate::group::rec::CSiftAggStrIn;
use crate::shared::col_f2_gpu_plan::CSiftGpuPlan;
use crate::shared::f2::prefetch::CSiftGpuOps;
use crate::vexpr::compile::sift_vexpr_compile;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::agg::SIFT_CELL_STR;
use sift_abi::handles::{SiftGpuPlan, SiftGpuQuery, SiftGpuUnit, SiftGpuUnits};
use sift_gpu::SIFT_VK_MAXKEYS;
use sift_pg_base::abi::consts::SIFT_CHINT_AUTO;
use sift_pg_col::f2::gpu_plan::CSiftGpuDictView as DictView;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PaddedDictView {
    pub n: u32,
    pub _pad: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
}
pub use PaddedDictView as CSiftGpuDictView;
pub use sift_pg_base::abi::agg_types::CSiftVkTopk;
pub unsafe fn sift_rs_gpu_dict_code_in(d: *const CSiftGpuDictView, s: *const u8, len: u32) -> i64 {
    unsafe { dict_code_in(&*d.cast::<DictView>(), s, len) }
}
unsafe fn dict_code_in(dv: &DictView, s: *const u8, len: u32) -> i64 {
    unsafe {
        let needle = if len > 0 {
            crate::guard::opt_slice(s, len as usize)
        } else {
            &[]
        };
        let (mut lo, mut hi) = (0u32, dv.n);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let hay = {
                let off0 = *dv.off.add(mid as usize) as usize;
                let off1 = *dv.off.add(mid as usize + 1) as usize;
                crate::guard::opt_slice(dv.bytes.cast::<u8>().add(off0), off1 - off0)
            };
            match hay.cmp(needle) {
                core::cmp::Ordering::Equal => return i64::from(mid),
                core::cmp::Ordering::Less => lo = mid + 1,
                core::cmp::Ordering::Greater => hi = mid,
            }
        }
        -1
    }
}
pub unsafe fn sift_gpu_units_to_run(us_raw: *const CSiftGpuUnits) -> c_int {
    if us_raw.is_null() {
        return 1;
    }
    let us = unsafe { &*us_raw };
    let mut cnt = 0i32;
    for i in 0..(us.n as usize) {
        if !unsafe { (*us.unit.add(i)).skip } {
            cnt += 1;
        }
    }
    cnt
}
pub unsafe fn sift_gpu_units_rank(us_raw: *const c_void, topk: *mut CSiftVkTopk) -> bool {
    if unsafe { sift_gpu_units_to_run(us_raw.cast()) } <= 1 {
        return true;
    }
    let tk = unsafe { &mut *topk };
    for i in 0..(tk.ncomp as usize) {
        if (tk.comp[i] & 1) != 0 {
            tk.ncomp = i as u32;
            break;
        }
    }
    tk.cover = 0;
    tk.ncomp != 0
}
#[inline]
fn gpu_slot_is_text(q: &CSiftGpuQueryFull, slot: c_int) -> bool {
    if slot < 0 {
        return false;
    }
    unsafe {
        let leaf = q.leaf[slot as usize] as usize;
        *q.sch.leaf_kinds.add(leaf) == SIFT_CELL_STR
            && *q.sch.leaf_hints.add(leaf) == SIFT_CHINT_AUTO
    }
}
#[inline]
fn gpu_query_slot(q: &CSiftGpuQueryFull, attno: c_int) -> c_int {
    let leaf = unsafe { *q.sch.att_first.add(attno as usize) };
    for c in 0..(q.ncols as usize) {
        if q.leaf[c] == leaf {
            return c as i32;
        }
    }
    -1
}
pub unsafe extern "C" fn sift_gpu_units(
    q_raw: *const SiftGpuQuery,
    p_raw: *const SiftGpuPlan,
    cx: *mut HostMemCtx,
    why: *mut *const c_char,
) -> *mut SiftGpuUnits {
    unsafe {
        pwt_pg_entry(|| {
            *why = ptr::null();
            let q = &*q_raw.cast::<CSiftGpuQueryFull>();
            let p = &*p_raw.cast::<CSiftGpuPlan>();
            let mut text = false;
            for c in 0..q.ncols {
                text |= gpu_slot_is_text(q, c);
            }
            if !text {
                return Ok(ptr::null_mut());
            }
            let us = mcxt_alloc0(cx, size_of::<CSiftGpuUnitsFull>())?.cast::<CSiftGpuUnitsFull>();
            let mut text_key = false;
            if !q.spec.is_null() {
                for i in 0..((*q.spec).nkeys as usize) {
                    let att = (*(*q.spec).key.add(i)).attno;
                    if gpu_slot_is_text(q, gpu_query_slot(q, att)) {
                        text_key = true;
                        break;
                    }
                }
            }
            (*us).text_key = text_key;
            (*us).unit = mcxt_alloc0(
                cx,
                (p.ndevice as usize).max(1) * size_of::<CSiftGpuUnitFull>(),
            )?
            .cast();
            let ops = &*p.ops.cast::<CSiftGpuOps>();
            let mut code = [0i64; 4];
            let mut last = [0i64; 4];
            for i in 0..p.ndevice {
                let mut g0 = 0u32;
                let mut g1 = 0u32;
                let mut none = false;
                let dq = q.dict;
                if !dq.is_null() {
                    for j in 0..((*dq).n as usize) {
                        let cmp = &(*dq).cmp[j];
                        let dv = c_try(|| (ops.dict)(p, i, cmp.slot))?;
                        code[j] = dict_code_in(&dv, cmp.str_ptr.cast(), cmp.len);
                        none |= code[j] < 0 && !cmp.ne;
                    }
                }
                c_try(|| (ops.part)(p, i, &raw mut g0, &raw mut g1))?;
                if (*us).n > 0 && !(*us).text_key {
                    let prev = (*us).unit.add((*us).n as usize - 1);
                    let same =
                        dq.is_null() || code[..((*dq).n as usize)] == last[..((*dq).n as usize)];
                    if same {
                        (*prev).g1 = g1;
                        continue;
                    }
                }
                let u = (*us).unit.add((*us).n as usize);
                (*us).n += 1;
                (*u).g0 = g0;
                (*u).g1 = g1;
                (*u).part = i;
                (*u).skip = none;
                last = code;
                if !none && !dq.is_null() && !(*dq).r#where.is_null() {
                    for j in 0..((*dq).n as usize) {
                        (*(*dq).cmp[j].code).i64_val = code[j];
                    }
                    if !sift_vexpr_compile((*dq).r#where, (&raw mut (*u).r#where)) {
                        *why = c"a comparison with the constant of a text does not compile for the device"
                            .as_ptr();
                        return Ok(ptr::null_mut());
                    }
                }
            }
            Ok(us.cast())
        })
    }
}
pub unsafe extern "C" fn sift_gpu_key_strings(
    q_raw: *const SiftGpuQuery,
    p_raw: *const SiftGpuPlan,
    us_raw: *const SiftGpuUnits,
    u_raw: *const SiftGpuUnit,
    nkeys: u32,
    key_slot: *const c_int,
    key: *const i64,
    nulls: u64,
    str_out: *mut CSiftAggStrIn,
) -> *const CSiftAggStrIn {
    unsafe {
        pwt_pg_entry(|| {
            if us_raw.is_null() || !(*us_raw.cast::<CSiftGpuUnitsFull>()).text_key {
                return Ok(ptr::null());
            }
            let q = &*q_raw.cast::<CSiftGpuQueryFull>();
            let p = &*p_raw.cast::<CSiftGpuPlan>();
            let u = &*u_raw.cast::<CSiftGpuUnitFull>();
            let ops = &*p.ops.cast::<CSiftGpuOps>();
            sift_pg_base::guard::opt_slice_mut(
                str_out.cast::<u8>(),
                SIFT_VK_MAXKEYS * size_of::<CSiftAggStrIn>(),
            )
            .fill(0);
            for (i, &sl) in sift_pg_base::guard::opt_slice(key_slot, nkeys as usize)
                .iter()
                .enumerate()
            {
                if gpu_slot_is_text(q, sl) && ((nulls >> i) & 1) == 0 {
                    let d = c_try(|| (ops.dict)(p, u.part, sl))?;
                    let kv = *key.add(i);
                    invariant_check(
                        kv >= 0 && kv < i64::from(d.n),
                        "sift gpu: the code of a text key is in no dictionary of its part",
                    )?;
                    let off0 = *d.off.add(kv as usize);
                    let off1 = *d.off.add(kv as usize + 1);
                    *str_out.add(i) = CSiftAggStrIn {
                        p: d.bytes.add(off0 as usize).cast(),
                        len: off1 - off0,
                    };
                }
            }
            Ok(str_out.cast_const())
        })
    }
}
const _: () = {
    assert!(size_of::<CSiftGpuUnit>() == 40_992);
    assert!(offset_of!(CSiftGpuUnit, skip) == 12);
    assert!(size_of::<CSiftGpuUnits>() == 24);
    assert!(offset_of!(CSiftGpuUnits, n) == 0);
    assert!(offset_of!(CSiftGpuUnits, unit) == 8);
};
