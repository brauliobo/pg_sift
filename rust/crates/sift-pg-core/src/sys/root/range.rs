use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::{c_int, c_uint, c_void};
pub use sift_col_am::range::{
    SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, SIFT_BOUND_PAYLOAD, SIFT_BOUND_TID_MAX, SIFT_KEY_DESC,
    SIFT_KEY_NULLS_FIRST, SiftBound, SiftComp, SiftKeyRange, SiftRange,
};
use sift_col_am::range::{range_apart, range_span};
pub type SiftBoundAt = unsafe extern "C" fn(refs: *const c_void, i: u32) -> *const SiftBound;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_clear(b: *mut SiftBound) {
    if let Some(b) = unsafe { b.as_mut() } {
        b.clear();
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_push_key_i64(b: *mut SiftBound, v: i64, flags: c_uint) -> bool {
    unsafe { b.as_mut() }.is_some_and(|b| b.push_key_i64(v, flags))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_push_key_null(b: *mut SiftBound, flags: c_uint) -> bool {
    unsafe { b.as_mut() }.is_some_and(|b| b.push_key_null(flags))
}
pub unsafe fn sift_bound_push_i64(b: *mut SiftBound, v: i64) -> bool {
    unsafe { b.as_mut() }.is_some_and(|b| b.push_key_i64(v, 0))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_push_tid(b: *mut SiftBound, tid: u64) -> bool {
    unsafe { b.as_mut() }.is_some_and(|b| b.push_tid(tid))
}
pub unsafe extern "C" fn sift_bound_set_tid(b: *mut SiftBound, tid: u64) -> bool {
    unsafe { b.as_mut() }.is_some_and(|b| b.set_tid(tid))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_pack(b: *const SiftBound, out: *mut u8) {
    unsafe {
        if let Some(b) = b.as_ref() {
            let dst = opt_slice_mut(out, SIFT_BOUND_BYTES);
            b.pack(dst);
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_unpack(input: *const u8, b: *mut SiftBound) -> bool {
    unsafe {
        let (Some(out), raw) = (b.as_mut(), opt_slice(input, SIFT_BOUND_BYTES)) else {
            return false;
        };
        out.unpack(raw)
    }
}
pub unsafe fn sift_bound_comp(b: *const SiftBound, i: u32, v: *mut i64) -> SiftComp {
    unsafe {
        let Some(b) = b.as_ref() else {
            return SiftComp::None;
        };
        let (kind, val) = b.comp(i);
        if kind == SiftComp::Value {
            if let Some(vp) = v.as_mut() {
                *vp = val;
            }
        }
        kind
    }
}
pub unsafe fn sift_bound_tid(b: *const SiftBound, tid: *mut u64) -> bool {
    unsafe {
        let Some(t) = (b.as_ref()).and_then(SiftBound::tid) else {
            return false;
        };
        if let Some(tp) = tid.as_mut() {
            *tp = t;
        }
        true
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_cmp(a: *const SiftBound, b: *const SiftBound) -> c_int {
    unsafe { (&*a).cmp_bytes(&*b) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_depth(a: *const SiftBound, b: *const SiftBound) -> u32 {
    unsafe { (&*a).common_depth(&*b) }
}
fn bound_prefix_next(src: SiftBound) -> Option<SiftBound> {
    let b = sift_f1_store::bound::SiftBound {
        len: src.len,
        ncomp: src.ncomp,
        bytes: src.bytes,
    };
    b.prefix_next().map(|next| SiftBound {
        len: next.len,
        ncomp: next.ncomp,
        bytes: next.bytes,
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_prefix_next(p: *const SiftBound, out: *mut SiftBound) -> bool {
    unsafe {
        let (Some(src), Some(dst)) = (p.as_ref(), out.as_mut()) else {
            return false;
        };
        if let Some(next) = bound_prefix_next(*src) {
            *dst = next;
            true
        } else {
            dst.clear();
            false
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_range_overlap(a: *const SiftRange, b: *const SiftRange) -> bool {
    unsafe { (&*a).overlaps(&*b) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_range_contains(r: *const SiftRange, key: *const SiftBound) -> bool {
    unsafe { (&*r).contains(&*key) }
}
pub unsafe fn sift_key_range_equal(a: *const SiftKeyRange, b: *const SiftKeyRange) -> bool {
    unsafe { (&*a).equal(&*b) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_prefix_range(
    prefix: *const SiftBound,
    ncomp: u32,
    out: *mut SiftRange,
) {
    unsafe {
        let (Some(src), Some(dst)) = (prefix.as_ref(), out.as_mut()) else {
            return;
        };
        let mut low = *src;
        if !low.has_tid() {
            while (low.ncomp as u32) < ncomp {
                let _ = low.push_key_i64(i64::MIN, 0);
            }
            let _ = low.push_tid(0);
        }
        dst.lo = low;
        dst.hi = bound_prefix_next(*src).unwrap_or_else(SiftBound::empty);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_range_span(
    refs: *const c_void,
    at: SiftBoundAt,
    n: u32,
    keys: *const SiftRange,
    shared: bool,
    first: *mut u32,
    last: *mut u32,
) {
    unsafe {
        let (Some(kr), Some(f_out), Some(l_out)) = (keys.as_ref(), first.as_mut(), last.as_mut())
        else {
            return;
        };
        let (f, l) = range_span(n, kr, shared, |i| *at(refs, i));
        *f_out = f;
        *l_out = l;
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_range_apart(
    r: *const SiftRange,
    weight: *const u64,
    n: u32,
    out: *mut u32,
) -> u32 {
    let nu = n as usize;
    if nu == 0 || r.is_null() || weight.is_null() || out.is_null() {
        return 0;
    }
    let (ranges, weights, out_sl) = unsafe {
        (
            opt_slice(r, nu),
            opt_slice(weight, nu),
            opt_slice_mut(out, nu),
        )
    };
    let chosen = range_apart(ranges, weights);
    out_sl[..chosen.len()].copy_from_slice(&chosen);
    chosen.len() as u32
}
