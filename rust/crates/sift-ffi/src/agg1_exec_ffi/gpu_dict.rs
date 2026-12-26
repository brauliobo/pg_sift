//! Live C-ABI exports for `src/agg/gpu/dict.h`, replacing `src/agg/gpu/dict.c` (167 LOC).
//!
//! Binary-searches part dictionaries, counts runnable GPU units, and trims multi-unit
//! Top-K ranking prefixes in pure Rust.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;
use sift_abi::HostMemCtx;
use sift_gpu::SIFT_VK_MAXKEYS;

use super::group_rec::CSiftAggStrIn;
use crate::agg_pwt_ffi::pg_leaves::{c_try, invariant_check, mcxt_alloc0, pwt_pg_entry};
use crate::f2::agg::source::store_ops_prefetch::CSiftGpuOps;
use crate::flip5_agg_exec::vexpr_compile::sift_vexpr_compile;
use crate::r3_aex_ffi::gpu_scan_api::{
    CSiftGpuQueryFull, CSiftGpuUnit as CSiftGpuUnitFull, CSiftGpuUnits as CSiftGpuUnitsFull,
};
use crate::r3_col_ffi::gpu_chunk::{SIFT_CELL_STR, SIFT_CHINT_AUTO};
use crate::r3_col_ffi::gpu_plan::CSiftGpuPlan;

/// C-ABI mirror of `SiftGpuUnit` (`src/agg/gpu/dict.h`, size 40992, align 8).
#[repr(C, align(8))]
struct CSiftGpuUnit {
    g0: u32,
    g1: u32,
    part: u32,
    skip: bool,
    _pad0: [u8; 40_979],
}

/// C-ABI mirror of `SiftGpuUnits` (`src/agg/gpu/dict.h`, size 24).
#[repr(C)]
struct CSiftGpuUnits {
    n: u32,
    _pad0: u32,
    unit: *const CSiftGpuUnit,
    text_key: bool,
    _pad1: [u8; 7],
}

/// C-ABI mirror of `SiftGpuDictView` (`src/agg/gpu/dict.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuDictView {
    pub n: u32,
    pub _pad: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
}

/// C-ABI mirror of `SiftVkTopk` (`src/agg/vk/vk.h`, size 20).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkTopk {
    pub k: u32,
    pub ncomp: u32,
    pub comp: [u8; 8],
    pub cover: u32,
}

/// Binary-searches a sorted part dictionary for `(s, len)` (`sift_rs_gpu_dict_code_in`).
/// Returns the matching code or `-1` if absent.
///
/// # Safety
/// `d` and `s` (when `len > 0`) must be valid pointers.
pub unsafe fn sift_rs_gpu_dict_code_in(d: *const CSiftGpuDictView, s: *const u8, len: u32) -> i64 {
    // SAFETY: `d` is valid.
    let dv = unsafe { &*d };
    let needle = if len > 0 {
        // SAFETY: `s` covers `len` readable bytes.
        unsafe { slice::from_raw_parts(s, len as usize) }
    } else {
        &[]
    };
    let mut lo = 0u32;
    let mut hi = dv.n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: `dv.off` covers `dv.n + 1`, `dv.bytes` covers `[off0..off1)`.
        let hay = unsafe {
            let off0 = *dv.off.add(mid as usize) as usize;
            let off1 = *dv.off.add(mid as usize + 1) as usize;
            slice::from_raw_parts(dv.bytes.cast::<u8>().add(off0), off1 - off0)
        };
        match hay.cmp(needle) {
            core::cmp::Ordering::Equal => return i64::from(mid),
            core::cmp::Ordering::Less => lo = mid + 1,
            core::cmp::Ordering::Greater => hi = mid,
        }
    }
    -1
}

/// Counts non-skipped units in `SiftGpuUnits` (`sift_gpu_units_to_run`).
///
/// # Safety
/// `us_raw` must be null or a valid `SiftGpuUnits *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_units_to_run(us_raw: *const c_void) -> c_int {
    if us_raw.is_null() {
        return 1;
    }
    // SAFETY: caller guarantees `us_raw` points to a valid `SiftGpuUnits`.
    let us = unsafe { &*us_raw.cast::<CSiftGpuUnits>() };
    let mut cnt = 0i32;
    for i in 0..(us.n as usize) {
        // SAFETY: `us.unit` covers `us.n` entries.
        if !unsafe { (*us.unit.add(i)).skip } {
            cnt += 1;
        }
    }
    cnt
}

/// Restricts Top-K comparison prefix across multi-unit GPU runs (`sift_gpu_units_rank`).
///
/// # Safety
/// `us_raw` must be null or valid; `topk` must be a valid `CSiftVkTopk *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_units_rank(
    us_raw: *const c_void,
    topk: *mut CSiftVkTopk,
) -> bool {
    // SAFETY: `us_raw` is null or valid.
    if unsafe { sift_gpu_units_to_run(us_raw) } <= 1 {
        return true;
    }
    // SAFETY: `topk` is valid.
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
unsafe fn gpu_slot_is_text(q: &CSiftGpuQueryFull, slot: c_int) -> bool {
    if slot < 0 {
        return false;
    }
    // SAFETY: `slot < q.ncols` indexes valid `leaf` and schema arrays.
    unsafe {
        let leaf = q.leaf[slot as usize] as usize;
        *q.sch.leaf_kinds.add(leaf) == SIFT_CELL_STR as u32
            && *q.sch.leaf_hints.add(leaf) == SIFT_CHINT_AUTO
    }
}

#[inline]
unsafe fn gpu_query_slot(q: &CSiftGpuQueryFull, attno: c_int) -> c_int {
    // SAFETY: `attno` indexes `att_first`.
    let leaf = unsafe { *q.sch.att_first.add(attno as usize) };
    for c in 0..(q.ncols as usize) {
        if q.leaf[c] == leaf {
            return c as c_int;
        }
    }
    -1
}

/// Splits a GPU scan into per-dictionary units (`sift_gpu_units`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_units(
    q_raw: *const c_void,
    p_raw: *const c_void,
    cx: *mut HostMemCtx,
    why: *mut *const c_char,
) -> *mut c_void {
    // SAFETY: runs inside `pwt_pg_entry` with zero live Drop across PG raises.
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
                        code[j] = sift_rs_gpu_dict_code_in(
                            (&raw const dv).cast(),
                            cmp.str_ptr.cast(),
                            cmp.len,
                        );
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
                    if !sift_vexpr_compile((*dq).r#where.cast(), (&raw mut (*u).r#where).cast()) {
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

/// Maps GPU text-key dictionary codes back to strings (`sift_gpu_key_strings`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_key_strings(
    q_raw: *const c_void,
    p_raw: *const c_void,
    us_raw: *const c_void,
    u_raw: *const c_void,
    nkeys: u32,
    key_slot: *const c_int,
    key: *const i64,
    nulls: u64,
    str_out: *mut CSiftAggStrIn,
) -> *const CSiftAggStrIn {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            if us_raw.is_null() || !(*us_raw.cast::<CSiftGpuUnitsFull>()).text_key {
                return Ok(ptr::null());
            }
            let q = &*q_raw.cast::<CSiftGpuQueryFull>();
            let p = &*p_raw.cast::<CSiftGpuPlan>();
            let u = &*u_raw.cast::<CSiftGpuUnitFull>();
            let ops = &*p.ops.cast::<CSiftGpuOps>();
            ptr::write_bytes(str_out, 0, SIFT_VK_MAXKEYS);
            for i in 0..(nkeys as usize) {
                let sl = *key_slot.add(i);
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
