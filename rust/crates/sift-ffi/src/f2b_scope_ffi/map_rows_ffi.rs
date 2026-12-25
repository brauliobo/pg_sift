//! Live Rust FFI implementation replacing `src/col/f2/scope/map_rows.c`.

use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::delta_api::{sift_f2s_map_part_code, sift_f2s_map_strings};
use super::host_palloc;
use super::map_cells::{
    CMapDispatch, CSiftGranuleDict, CSiftMapProjection, CSiftScopeMapMeasure, CSiftStrCell,
    sift_f2s_map_local_codes,
};
use super::over_core::{CSiftMeasMask, SIFT_SCOPE_MEAS_CAP, span_has};
use super::scope_caches::CSiftScopeSpan;
use crate::ffi_guard;

use sift_abi::col::SIFT_COLTAG_JNULL;

use super::maps_rt::{
    sift_f2b_hook_map_decode_group_prep, sift_f2b_hook_map_decode_val_col,
    sift_f2b_hook_map_log_probes, sift_f2b_hook_map_parent_phys, sift_f2b_hook_map_rows_meta,
    sift_f2b_hook_map_slab_check_complete, sift_f2b_hook_map_slab_check_exact,
    sift_f2b_hook_map_slab_eval, sift_f2b_hook_rows_set_meas,
};
use super::query_rt::sift_f2b_hook_string_bucket;

/// Replaces `sift_scope_dict_code` (`src/col/f2/scope/map_rows.c`).
///
/// # Safety
/// `off` must have `n + 1` elements, `bytes` must cover `off[n]`, and `key`
/// must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_dict_code(
    n: u32,
    off: *const u32,
    bytes: *const c_char,
    key: *const c_char,
) -> i32 {
    // SAFETY: `key` is a valid C string.
    let key_bytes = unsafe { CStr::from_ptr(key) }.to_bytes();
    let mut lo = 0u32;
    let mut hi = n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: `mid + 1 <= n`.
        let o0 = unsafe { *off.add(mid as usize) } as usize;
        // SAFETY: `mid + 1 <= n`.
        let o1 = unsafe { *off.add(mid as usize + 1) } as usize;
        // SAFETY: `bytes[o0..o1]` is within dictionary payload.
        let entry = unsafe { slice::from_raw_parts((bytes as *const u8).add(o0), o1 - o0) };
        match entry.cmp(key_bytes) {
            core::cmp::Ordering::Equal => return mid as i32,
            core::cmp::Ordering::Less => lo = mid + 1,
            core::cmp::Ordering::Greater => hi = mid,
        }
    }
    -1
}

#[derive(Copy, Clone, Default)]
struct ParentPhys {
    parent: i32,
    granule: i32,
    key: i32,
    val: i32,
    is_pd: bool,
    has_phys: bool,
}

fn read_parent_phys(
    p: *mut c_void,
    s: *mut c_void,
    m: *const CSiftScopeMapMeasure,
    v: *const c_void,
) -> Result<ParentPhys, sift_host::SiftError> {
    let mut r = ParentPhys {
        parent: -1,
        granule: -1,
        key: -1,
        val: -1,
        is_pd: false,
        has_phys: false,
    };
    super::call_eb(|eb| {
        // SAFETY: queries parent leaf and physical columns inside `SIFT_HOST_TRY`.
        unsafe {
            sift_f2b_hook_map_parent_phys(
                p,
                s,
                m,
                v,
                &mut r.parent,
                &mut r.granule,
                &mut r.key,
                &mut r.val,
                &mut r.is_pd,
                &mut r.has_phys,
                eb,
            )
        }
    })?;
    Ok(r)
}

fn read_map_rows_meta(
    p: *const c_void,
    r: *const c_void,
) -> (i32, *const CSiftScopeMapMeasure, CSiftMeasMask, u32) {
    let (mut nmaps, mut bm, mut tl) = (0i32, 0i32, -1i32);
    let mut entries: *const CSiftScopeMapMeasure = ptr::null();
    let (mut fm, mut pm) = (CSiftMeasMask::ZERO, CSiftMeasMask::ZERO);
    let (mut rn, mut tu) = (0u32, 1i64);
    // SAFETY: reads map measure table metadata.
    unsafe {
        sift_f2b_hook_map_rows_meta(
            p,
            r,
            &mut nmaps,
            &mut entries,
            &mut fm,
            &mut rn,
            &mut bm,
            &mut pm,
            &mut tl,
            &mut tu,
        );
    }
    (nmaps, entries, fm, rn)
}

/// Replaces `sift_f2s_maps_decode` (`src/col/f2/scope/map_rows.c`).
///
/// # Safety
/// All pointers must be valid (`at` may be null).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_maps_decode(
    p: *mut c_void,
    s: *mut c_void,
    v: *const c_void,
    at: *const u16,
    map_mask: CSiftMeasMask,
    r: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (nmaps, entries, float_meas, rn) = read_map_rows_meta(p, r);
        if entries.is_null() || nmaps <= 0 {
            return Ok(());
        }
        let mut done = CSiftMeasMask::ZERO;
        for i in 0..(nmaps as usize) {
            // SAFETY: `i < nmaps`.
            let mi = unsafe { &*entries.add(i) };
            if done.test(i as u32) || !map_mask.test(u32::from(mi.slot)) {
                continue;
            }
            let group_parent = read_parent_phys(p, s, mi, v)?.parent;
            let mut proj: [CSiftMapProjection; SIFT_SCOPE_MEAS_CAP] = [CSiftMapProjection {
                m: ptr::null(),
                val: 0,
                code: -1,
                key_len: 0,
                pad: 0,
                out: ptr::null_mut(),
                out_null: ptr::null_mut(),
                values: ptr::null(),
                nulls: ptr::null(),
            };
                SIFT_SCOPE_MEAS_CAP];
            let mut slots = CSiftMeasMask::ZERO;
            let mut parent = -1i32;
            let mut key = -1i32;
            for j in i..(nmaps as usize) {
                // SAFETY: `j < nmaps`.
                let m = unsafe { &*entries.add(j) };
                if !map_mask.test(u32::from(m.slot)) {
                    continue;
                }
                let pp = read_parent_phys(p, s, m, v)?;
                let (mp, g, k, val, is_pd, has_phys) =
                    (pp.parent, pp.granule, pp.key, pp.val, pp.is_pd, pp.has_phys);
                if mp != group_parent {
                    continue;
                }
                done.set(j as u32);
                let out = host_palloc((rn.max(1) as usize) * size_of::<i64>(), true)? as *mut i64;
                let nulls = host_palloc(rn.max(1) as usize, false)? as *mut u8;
                if rn > 0 {
                    // SAFETY: initializes null mask to 1.
                    unsafe { ptr::write_bytes(nulls, 1, rn as usize) };
                }
                // SAFETY: stores buffers on `r`.
                unsafe { sift_f2b_hook_rows_set_meas(r, m.slot, out, nulls) };
                if m.key[0] == 0 || !has_phys {
                    continue;
                }
                let mut code = -1i32;
                if is_pd {
                    // SAFETY: calls `sift_f2s_map_part_code` (already Rust-backed via trampoline).
                    code = unsafe { sift_f2s_map_part_code(p, s, m, k) };
                    if code < 0 {
                        continue;
                    }
                }
                parent = g;
                key = k;
                let key_len = m.key.iter().position(|&b| b == 0).unwrap_or(m.key.len()) as u32;
                slots.set(u32::from(m.slot));
                proj[usize::from(m.slot)] = CSiftMapProjection {
                    m,
                    val,
                    code,
                    key_len,
                    pad: 0,
                    out,
                    out_null: nulls,
                    values: ptr::null(),
                    nulls: ptr::null(),
                };
            }
            if !slots.any() {
                continue;
            }
            let mut eoff: *mut u32 = ptr::null_mut();
            let mut ne = 0u32;
            let (mut has_codes, mut is_part_dict) = (false, false);
            let mut code_arr: *mut u32 = ptr::null_mut();
            let mut key_null: *mut bool = ptr::null_mut();
            let mut keys_arr: *mut CSiftStrCell = ptr::null_mut();
            let mut gdict = CSiftGranuleDict {
                n: 0,
                pad: 0,
                off: ptr::null(),
                bytes: ptr::null(),
                rest: [0; 2],
            };
            let mut part_dispatch: *const CMapDispatch = ptr::null();
            crate::guard::host_try(|eb| {
                // SAFETY: decodes group lengths + element keys/codes.
                unsafe {
                    sift_f2b_hook_map_decode_group_prep(
                        p,
                        s,
                        v,
                        parent,
                        key,
                        &mut eoff,
                        &mut ne,
                        &mut has_codes,
                        &mut is_part_dict,
                        &mut code_arr,
                        &mut key_null,
                        &mut keys_arr,
                        &mut gdict,
                        &mut part_dispatch,
                        eb,
                    )
                }
            })?;
            if ne == 0 {
                continue;
            }
            let mut local_md = CMapDispatch {
                bucket: [CSiftMeasMask::ZERO; 2 * SIFT_SCOPE_MEAS_CAP],
            };
            let dispatch: *const CMapDispatch = if !has_codes {
                // SAFETY: returns string dispatch table.
                unsafe { sift_f2s_map_strings(p) }
            } else if is_part_dict {
                part_dispatch
            } else {
                // SAFETY: populates local bucket dispatch table.
                unsafe {
                    sift_f2s_map_local_codes(&mut local_md, &gdict, proj.as_mut_ptr(), slots)
                };
                &local_md as *const CMapDispatch
            };
            let mut rem = slots;
            while rem.any() {
                let mut tmp = rem;
                let slot = tmp.pop_next() as usize;
                let val_col = proj[slot].val;
                let values = host_palloc((ne as usize) * size_of::<i64>(), false)? as *mut i64;
                let nulls = host_palloc((ne as usize) * size_of::<bool>(), false)? as *mut bool;
                crate::guard::host_try(|eb| {
                    // SAFETY: decodes value column `val_col`.
                    unsafe {
                        sift_f2b_hook_map_decode_val_col(
                            v,
                            val_col,
                            float_meas.test(slot as u32),
                            values,
                            nulls,
                            eb,
                        )
                    }
                })?;
                let mut rest = rem;
                loop {
                    let j = rest.pop_next();
                    if j < 0 {
                        break;
                    }
                    let ju = j as usize;
                    if proj[ju].val == val_col {
                        proj[ju].values = values;
                        proj[ju].nulls = nulls;
                        if ju < 64 {
                            rem.w[0] &= !(1u64 << ju);
                        } else {
                            rem.w[1] &= !(1u64 << (ju - 64));
                        }
                    }
                }
            }
            // SAFETY: `dispatch` is valid.
            let disp = unsafe { &*dispatch };
            let mut probes = 0u64;
            let mut elements = 0u32;
            for ri in 0..(rn as usize) {
                let row = if at.is_null() {
                    ri
                } else {
                    // SAFETY: `ri < rn`.
                    unsafe { *at.add(ri) as usize }
                };
                // SAFETY: `row + 1 <= nr`.
                let e0 = unsafe { *eoff.add(row) } as usize;
                // SAFETY: `row + 1 <= nr`.
                let e1 = unsafe { *eoff.add(row + 1) } as usize;
                elements = elements.wrapping_add((e1 - e0) as u32);
                for e in e0..e1 {
                    let is_null = if has_codes {
                        // SAFETY: `e < ne`.
                        unsafe { *key_null.add(e) }
                    } else {
                        // SAFETY: `e < ne`.
                        unsafe { (*keys_arr.add(e)).isnull }
                    };
                    if is_null {
                        continue;
                    }
                    let bucket = if has_codes {
                        // SAFETY: `e < ne`.
                        let c = unsafe { *code_arr.add(e) };
                        (c as usize) % (2 * SIFT_SCOPE_MEAS_CAP)
                    } else {
                        // SAFETY: `e < ne`.
                        let kc = unsafe { &*keys_arr.add(e) };
                        // SAFETY: hashes string key.
                        unsafe {
                            sift_f2b_hook_string_bucket(kc.p as *const c_char, kc.len) as usize
                        }
                    };
                    let mut cand = disp.bucket[bucket].and(slots);
                    probes += 1;
                    loop {
                        let ci = cand.pop_next();
                        if ci < 0 {
                            break;
                        }
                        let m = &proj[ci as usize];
                        probes += 1;
                        let matched = if has_codes {
                            // SAFETY: `e < ne`.
                            unsafe { *code_arr.add(e) == m.code as u32 }
                        } else {
                            // SAFETY: `e < ne` and `m.m` is valid.
                            let kc = unsafe { &*keys_arr.add(e) };
                            if kc.len != m.key_len {
                                false
                            } else {
                                // SAFETY: compares `kc.len` bytes.
                                unsafe {
                                    let mm = &*m.m;
                                    slice::from_raw_parts(kc.p, kc.len as usize)
                                        == &mm.key[..(kc.len as usize)]
                                }
                            }
                        };
                        if matched {
                            // SAFETY: `e < ne`.
                            let vnull = unsafe { *m.nulls.add(e) };
                            if !vnull {
                                // SAFETY: `ri < rn` and `e < ne`.
                                unsafe {
                                    *m.out.add(ri) = *m.values.add(e);
                                    *m.out_null.add(ri) = 0;
                                }
                            }
                        }
                    }
                }
            }
            let nslots = slots.w[0].count_ones() + slots.w[1].count_ones();
            // SAFETY: optional debug log under `SIFT_TESTING`.
            unsafe { sift_f2b_hook_map_log_probes(has_codes, nslots, elements, probes) };
        }
        let _ = (SIFT_COLTAG_JNULL, span_has);
        Ok(())
    })
}

/// Replaces `sift_f2s_maps_slab_exact` (`src/col/f2/scope/map_rows.c`).
///
/// # Safety
/// `p`, `rb`, and `span` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_maps_slab_exact(
    p: *const c_void,
    rb: *const c_void,
    want: CSiftMeasMask,
    span: *const CSiftScopeSpan,
) -> CSiftMeasMask {
    let mut exact = want;
    if !want.any() {
        return exact;
    }
    let (nmaps, entries, _, _) = read_map_rows_meta(p, ptr::null());
    if entries.is_null() {
        return exact;
    }
    for i in 0..(nmaps.max(0) as usize) {
        // SAFETY: `i < nmaps`.
        let m = unsafe { &*entries.add(i) };
        let sl = u32::from(m.slot);
        // SAFETY: checks slab tag exactness for `m`.
        if want.test(sl) && !unsafe { sift_f2b_hook_map_slab_check_exact(p, rb, m, span) } {
            let idx = sl as usize;
            if idx < 64 {
                exact.w[0] &= !(1u64 << idx);
            } else if idx < 128 {
                exact.w[1] &= !(1u64 << (idx - 64));
            }
        }
    }
    exact
}

/// Replaces `sift_f2s_maps_slab_complete` (`src/col/f2/scope/map_rows.c`).
///
/// # Safety
/// `p`, `rb`, and `span` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_maps_slab_complete(
    p: *const c_void,
    rb: *const c_void,
    span: *const CSiftScopeSpan,
) -> bool {
    // SAFETY: checks slab completeness for configured map measures.
    unsafe { sift_f2b_hook_map_slab_check_complete(p, rb, span) }
}

/// Replaces `sift_f2s_map_slab` (`src/col/f2/scope/map_rows.c`).
///
/// # Safety
/// `p`, `rb`, `value`, and `isnull` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_map_slab(
    p: *const c_void,
    rb: *const c_void,
    row: i32,
    m: i32,
    value: *mut i64,
    isnull: *mut u8,
) {
    // SAFETY: evaluates map measure `m` from rowbuf row `row`.
    unsafe { sift_f2b_hook_map_slab_eval(p, rb, row, m, value, isnull) };
}
