//! Live Rust replacement for `src/col/f2/cube/evict_l1.c`.
//!
//! Buffers incoming impure level-1 rows for a summary build key in compact form
//! and triggers materialization at the fold threshold.

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::cube::abi::{
    KeyAccC, SIFT_MEAS_ASIDE, SIFT_SCOPE_DSETS_CAP, SiftScopeDictMapC, SiftScopeRowsC,
    SiftScopeShapeC, sift_f2a_sbld_evict_l1_info, sift_f2a_sbld_l1_materialize,
};
use crate::f2::cube::cube::scope_month_of;
use crate::f2::cube::dirty::{mm_set, mm_test, mm_zero};
use crate::f2::cube::topk::sift_rs_f2a_mmap_add;
use crate::f2::cube::wire::{put_pod, put_var, si_append, wire_zig};
use crate::f2::cube::{palloc, set_err};

#[allow(unused_imports)]
use crate::f2::consts::SIFT_SCOPE_L1_MIN;
const SIFT_L1_ROWBUF_FOLD: usize = 256 * 1024;
use crate::f2::cube::common::SIFT_L1_ROWBUF_FOLD_SMALL;

/// FFI entrypoint for `sift_sbld_l1_push_rows`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_l1_push_rows(
    b: *mut c_void,
    k: *mut KeyAccC,
    rows: *const SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    map: *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sh = SiftScopeShapeC::default();
    let mut time_leaf = -1i16;
    // SAFETY: reads `b->spec.shape` and `b->spec.time_leaf`.
    unsafe { sift_f2a_sbld_evict_l1_info(b, &mut sh, &mut time_leaf) };
    let ht = time_leaf >= 0;
    // SAFETY: `k` and `rows` are valid.
    let (kr, rr) = unsafe { (&mut *k, &*rows) };

    if kr.l1_rows.data.is_null() {
        // SAFETY: initializes PG StringInfo in current context.
        kr.l1_rows.data = unsafe { palloc(1024, false) }.cast::<c_char>();
        kr.l1_rows.len = 0;
        kr.l1_rows.maxlen = 1024;
        kr.l1_rows.cursor = 0;
        if !kr.l1_rows.data.is_null() {
            // SAFETY: NUL-terminates empty StringInfo.
            unsafe { *kr.l1_rows.data = 0 };
        }
    }

    let sel_s = if nsel > 0 && !sel.is_null() {
        // SAFETY: `sel` has `nsel` entries.
        unsafe { core::slice::from_raw_parts(sel, nsel as usize) }
    } else {
        &[]
    };

    let mut skip_mask = mm_zero();
    for m in 0..u32::from(sh.nmeas) {
        let mi = m as usize;
        if rr.meas[mi].is_null() {
            mm_set(&mut skip_mask, m);
        } else if !rr.meas_null[mi].is_null() {
            let mn = rr.meas_null[mi];
            for &ri in sel_s {
                // SAFETY: `ri < rr.n`.
                if unsafe { *mn.add(ri as usize) } == SIFT_MEAS_ASIDE {
                    mm_set(&mut skip_mask, m);
                    break;
                }
            }
        }
    }
    let mut dim_mask = 0u16;
    for d in 0..u32::from(sh.ndims) {
        if !rr.dim[d as usize].is_null() {
            dim_mask |= 1u16 << d;
        }
    }

    let mut tmp = Vec::with_capacity(nsel as usize * 32 + 64);
    for &r in sel_s {
        let ri = r as usize;
        let has_t = !rr.time.is_null()
            && (rr.time_null.is_null() || {
                // SAFETY: `ri < rr.n`.
                unsafe { *rr.time_null.add(ri) == 0 }
            });
        let mut valid_mask = mm_zero();
        for m in 0..u32::from(sh.nmeas) {
            let mi = m as usize;
            if !mm_test(skip_mask, m)
                && !rr.meas[mi].is_null()
                && (rr.meas_null[mi].is_null() || {
                    // SAFETY: `ri < rr.n`.
                    unsafe { *rr.meas_null[mi].add(ri) == 0 }
                })
            {
                mm_set(&mut valid_mask, m);
            }
        }
        let mut dset_flags = 0u16;
        let mut dset_val = [0i64; SIFT_SCOPE_DSETS_CAP];
        let mem_valid = !rr.member.is_null()
            && (rr.member_null.is_null() || {
                // SAFETY: `ri < rr.n`.
                unsafe { *rr.member_null.add(ri) == 0 }
            });
        for d in 0..u32::from(sh.ndsets) {
            let di = d as usize;
            let ds_valid = !rr.dset[di].is_null()
                && (rr.dset_null[di].is_null() || {
                    // SAFETY: `ri < rr.n`.
                    unsafe { *rr.dset_null[di].add(ri) == 0 }
                });
            if ds_valid {
                dset_flags |= 1u16 << (1 + d);
                // SAFETY: `ri < rr.n`.
                dset_val[di] = unsafe { *rr.dset[di].add(ri) };
            } else if d == 0 && rr.dset[0].is_null() && mem_valid {
                dset_flags |= 1u16 << 1;
                // SAFETY: `ri < rr.n`.
                dset_val[0] = unsafe { *rr.member.add(ri) };
            } else if d == 1 && rr.dset[1].is_null() && rr.dset_filter_meas_p1 > 0 && mem_valid {
                let fm = u32::from(rr.dset_filter_meas_p1 - 1);
                if fm < u32::from(sh.nmeas) && !mm_test(skip_mask, fm) && mm_test(valid_mask, fm) {
                    dset_flags |= 1u16 << 2;
                    // SAFETY: `ri < rr.n`.
                    dset_val[1] = unsafe { *rr.member.add(ri) };
                }
            }
        }
        let hdr_flags: u32 =
            u32::from(dim_mask) | (u32::from((if has_t { 1u16 } else { 0u16 }) | dset_flags) << 16);
        put_pod(&mut tmp, &valid_mask);
        put_pod(&mut tmp, &skip_mask);
        put_pod(&mut tmp, &hdr_flags);
        if has_t {
            // SAFETY: `ri < rr.n`.
            let t = unsafe { *rr.time.add(ri) };
            put_pod(&mut tmp, &t);
            if ht {
                // SAFETY: updates month map.
                crate::try_status!(unsafe {
                    sift_rs_f2a_mmap_add(&mut kr.mmap, scope_month_of(t), kr.narrivals, err)
                });
            }
        }
        for d in 0..u32::from(sh.ndims) {
            if (dim_mask & (1u16 << d)) != 0 {
                let di = d as usize;
                // SAFETY: `ri < rr.n`.
                let mut v = unsafe { *rr.dim[di].add(ri) };
                if !map.is_null() {
                    // SAFETY: `map` is valid.
                    let mr = unsafe { &*map };
                    if !mr.map[di].is_null() && v >= 0 {
                        if (v as u64) >= u64::from(mr.nmap[di]) {
                            return set_err(
                                err,
                                SiftStatus::ErrInvariant,
                                "scope cube: dictionary code outside its part dictionary",
                            );
                        }
                        // SAFETY: `v < mr.nmap[di]`.
                        v = i64::from(unsafe { *mr.map[di].add(v as usize) });
                    }
                }
                put_var(&mut tmp, wire_zig(v));
            }
        }
        for m in 0..u32::from(sh.nmeas) {
            if mm_test(valid_mask, m) {
                // SAFETY: `ri < rr.n`.
                let val = unsafe { *rr.meas[m as usize].add(ri) };
                put_pod(&mut tmp, &val);
            }
        }
        for d in 0..u32::from(sh.ndsets) {
            if (dset_flags & (1u16 << (1 + d))) != 0 {
                put_var(&mut tmp, wire_zig(dset_val[d as usize]));
            }
        }
    }

    if !tmp.is_empty() {
        // SAFETY: appends encoded rows to `kr.l1_rows`.
        crate::try_status!(unsafe {
            si_append(ptr::from_mut(&mut kr.l1_rows).cast::<c_void>(), &tmp, err)
        });
    }
    let fold_at = if kr.nrefs + 1 < SIFT_SCOPE_L1_MIN {
        SIFT_L1_ROWBUF_FOLD_SMALL
    } else {
        SIFT_L1_ROWBUF_FOLD
    };
    if (kr.l1_rows.len as usize) >= fold_at {
        // SAFETY: materializes buffered L1 rows.
        return unsafe { sift_f2a_sbld_l1_materialize(b, k, err) };
    }
    SiftStatus::Ok
}
