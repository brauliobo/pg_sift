//! Live C-ABI FFI exports for `src/col/f2/agg/unnest/{xtest,rows,cols,member,path,json,where,two_stream_dates}.c`.

use core::ffi::c_void;
use core::slice;

use sift_f2_agg::two_scope::compute_bin_mask;
use sift_f2_agg::unnest::exec::{
    SCMP_EQ, SCMP_NE, XTestConj, XTestEngine, XTestPart, active_elem_range, coalesce_active_spans,
    count_active_bits, drop_failed_mask, find_map_dict_code, mask_and_any, merge_heap_mask,
    or_jnull_chunk, split_heap_mask, two_stream_date_bounds, two_stream_trunc_unit_supported,
    unnest_any_parents,
};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::shared::CSiftStrView;
use crate::shared::CSiftVec;
use sift_abi::agg::SVEC_DICT32;
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;

/// C-ABI mirror of `SiftTwoBinPred` (`src/agg/unnest/cells.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTwoBinPredC {
    pub ecol: i32,
    pub nclauses: i32,
    pub is_or: bool,
    pub want_nonnull: bool,
    pub op: [u8; 4],
    pub val: [f64; 4],
}

/// Direct live C-ABI export of `sift_f2_unnest_bin_mask` (`unnest/where.c`).
///
/// # Safety
/// `cut`, `bp`, and `mask_out` must be valid pointers.
pub unsafe extern "C" fn sift_f2_unnest_bin_mask(
    cut: *const f64,
    bp: *const SiftTwoBinPredC,
    keep: u8,
    mask_out: *mut u8,
) -> bool {
    if cut.is_null() || bp.is_null() || mask_out.is_null() {
        return false;
    }
    // SAFETY: `cut` points to 2 `f64`s and `bp` is valid.
    let c = unsafe { [*cut, *cut.add(1)] };
    // SAFETY: `bp` is valid.
    let pred = unsafe { &*bp };
    let nc = pred.nclauses.clamp(0, 4) as usize;
    let Some(m) = compute_bin_mask(c, &pred.op[..nc], &pred.val[..nc], pred.is_or, keep) else {
        return false;
    };
    // SAFETY: `mask_out` is writable.
    unsafe {
        *mask_out = m;
    }
    true
}

/// # Safety
/// All bitmask arrays must have at least `n.div_ceil(64)` words.
pub unsafe extern "C" fn sift_rs_unnest_drop_failed_mask(
    held: *mut u64,
    failed: *const u64,
    raised: *const u64,
    bs_mask: *mut u64,
    heap: *mut u64,
    n: i32,
) -> u16 {
    if held.is_null()
        || failed.is_null()
        || raised.is_null()
        || bs_mask.is_null()
        || heap.is_null()
        || n <= 0
    {
        return 0;
    }
    let nu = n as usize;
    let w = nu.div_ceil(64);
    // SAFETY: caller guarantees each slice has at least `w` words.
    unsafe {
        drop_failed_mask(
            slice::from_raw_parts_mut(held, w),
            slice::from_raw_parts(failed, w),
            slice::from_raw_parts(raised, w),
            slice::from_raw_parts_mut(bs_mask, w),
            slice::from_raw_parts_mut(heap, w),
            nu,
        )
    }
}

/// # Safety
/// `mask` must have at least `n.div_ceil(64)` words.
pub unsafe extern "C" fn sift_rs_unnest_count_active(mask: *const u64, n: i32) -> u16 {
    if mask.is_null() || n <= 0 {
        return 0;
    }
    let nu = n as usize;
    // SAFETY: caller guarantees `mask` has at least `nu.div_ceil(64)` words.
    count_active_bits(unsafe { slice::from_raw_parts(mask, nu.div_ceil(64)) }, nu)
}

/// # Safety
/// `dst` and `keep` must have at least `words` entries.
pub unsafe extern "C" fn sift_rs_unnest_mask_and_any(
    dst: *mut u64,
    keep: *const u64,
    words: i32,
) -> bool {
    if dst.is_null() || keep.is_null() || words <= 0 {
        return false;
    }
    let wu = words as usize;
    // SAFETY: caller guarantees `dst` and `keep` have `wu` words.
    unsafe {
        mask_and_any(
            slice::from_raw_parts_mut(dst, wu),
            slice::from_raw_parts(keep, wu),
            wu,
        )
    }
}

/// # Safety
/// `bs_mask`, `heap_in`, and `heap_out` must have at least `n.div_ceil(64)` words.
pub unsafe extern "C" fn sift_rs_unnest_split_heap_mask(
    bs_mask: *mut u64,
    heap_in: *const u64,
    heap_out: *mut u64,
    n: i32,
) -> u16 {
    if bs_mask.is_null() || heap_in.is_null() || heap_out.is_null() || n <= 0 {
        return 0;
    }
    let nu = n as usize;
    let w = nu.div_ceil(64);
    // SAFETY: caller guarantees each slice has `w` words.
    unsafe {
        split_heap_mask(
            slice::from_raw_parts_mut(bs_mask, w),
            slice::from_raw_parts(heap_in, w),
            slice::from_raw_parts_mut(heap_out, w),
            nu,
        )
    }
}

/// # Safety
/// `bs_mask` and `heap_in` must have at least `n.div_ceil(64)` words.
pub unsafe extern "C" fn sift_rs_unnest_merge_heap_mask(
    bs_mask: *mut u64,
    heap_in: *const u64,
    n: i32,
) -> u16 {
    if bs_mask.is_null() || heap_in.is_null() || n <= 0 {
        return 0;
    }
    let nu = n as usize;
    let w = nu.div_ceil(64);
    // SAFETY: caller guarantees each slice has `w` words.
    unsafe {
        merge_heap_mask(
            slice::from_raw_parts_mut(bs_mask, w),
            slice::from_raw_parts(heap_in, w),
            nu,
        )
    }
}

/// # Safety
/// `lo_out` and `hi_out` must be valid writable pointers.
pub unsafe extern "C" fn sift_rs_two_stream_date_bounds(
    month_day_min: i64,
    month_day_max: i64,
    iv_month: i32,
    iv_day: i32,
    iv_time: i64,
    lo_out: *mut i64,
    hi_out: *mut i64,
) {
    let (lo, hi) = two_stream_date_bounds(month_day_min, month_day_max, iv_month, iv_day, iv_time);
    if !lo_out.is_null() {
        // SAFETY: caller guarantees `lo_out` is writable.
        unsafe {
            *lo_out = lo;
        }
    }
    if !hi_out.is_null() {
        // SAFETY: caller guarantees `hi_out` is writable.
        unsafe {
            *hi_out = hi;
        }
    }
}

/// # Safety
/// `name` must be valid for `len` bytes when `len > 0`.
pub unsafe extern "C" fn sift_rs_two_stream_trunc_unit_ok(name: *const u8, len: usize) -> bool {
    if name.is_null() || len == 0 {
        return false;
    }
    // SAFETY: caller guarantees `name` holds `len` bytes.
    two_stream_trunc_unit_supported(unsafe { slice::from_raw_parts(name, len) })
}

/// # Safety
/// `codes` and `valid` must be valid for indices `< hi`; `at_out` must be writable.
pub unsafe extern "C" fn sift_rs_unnest_find_map_dict(
    codes: *const u32,
    valid: *const u64,
    lo: u32,
    hi: u32,
    target: u32,
    at_out: *mut u32,
) -> bool {
    if codes.is_null() || valid.is_null() || at_out.is_null() || lo > hi {
        return false;
    }
    if lo == hi {
        // SAFETY: `at_out` is writable.
        unsafe {
            *at_out = u32::MAX;
        }
        return true;
    }
    let hi_u = hi as usize;
    // SAFETY: caller guarantees `codes[0..hi]` and `valid[0..ceil(hi/64)]` are readable.
    let (ok, at) = unsafe {
        find_map_dict_code(
            slice::from_raw_parts(codes, hi_u),
            slice::from_raw_parts(valid, hi_u.div_ceil(64)),
            lo as usize,
            hi_u,
            target,
        )
    };
    // SAFETY: `at_out` is writable.
    unsafe {
        *at_out = at;
    }
    ok
}

/// # Safety
/// `held` (`ceil(n_parents/64)` words), optional `doc_valid`, `offsets` (`n_parents + 1`), `lo_out`, `hi_out` must be valid.
pub unsafe extern "C" fn sift_rs_unnest_active_elem_range(
    held: *const u64,
    doc_valid: *const u64,
    offsets: *const u32,
    n_parents: u32,
    lo_out: *mut u32,
    hi_out: *mut u32,
) -> bool {
    if held.is_null() || offsets.is_null() || lo_out.is_null() || hi_out.is_null() || n_parents == 0
    {
        return false;
    }
    let np = n_parents as usize;
    let pw = np.div_ceil(64);
    // SAFETY: caller guarantees valid slices.
    let h = unsafe { slice::from_raw_parts(held, pw) };
    let dv = if doc_valid.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `doc_valid` has `pw` words.
        Some(unsafe { slice::from_raw_parts(doc_valid, pw) })
    };
    // SAFETY: caller guarantees `offsets` has `np + 1` entries.
    let offs = unsafe { slice::from_raw_parts(offsets, np + 1) };
    let Some((lo, hi)) = active_elem_range(h, dv, offs, np) else {
        return false;
    };
    // SAFETY: `lo_out` and `hi_out` are writable.
    unsafe {
        *lo_out = lo;
        *hi_out = hi;
    }
    true
}

// ---- Rust-owned `XTestEngine` (`unnest/xtest.c`) ----

pub extern "C" fn sift_rs_xtest_new(ntests: i32) -> *mut c_void {
    Box::into_raw(Box::new(XTestEngine::new(ntests.max(0) as usize))).cast()
}

/// # Safety
/// `ptr` must be null or returned by `sift_rs_xtest_new`.
pub unsafe extern "C" fn sift_rs_xtest_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` came from `Box::into_raw`.
        drop(unsafe { Box::from_raw(ptr.cast::<XTestEngine>()) });
    }
}

/// # Safety
/// `ptr` must be a valid `XTestEngine`.
pub unsafe extern "C" fn sift_rs_xtest_item_begin(
    ptr: *mut c_void,
    k: i32,
    stream: i32,
    nparts: i32,
) {
    if ptr.is_null() || k < 0 || stream < 0 || nparts <= 0 {
        return;
    }
    // SAFETY: `ptr` is a valid `XTestEngine`.
    let eng = unsafe { &mut *ptr.cast::<XTestEngine>() };
    let ku = k as usize;
    if ku >= eng.items.len() {
        return;
    }
    eng.items[ku].stream = stream as usize;
    eng.items[ku].parts = (0..(nparts as usize))
        .map(|_| XTestPart { conj: Vec::new() })
        .collect();
}

/// # Safety
/// `ptr` must be a valid `XTestEngine`; `str_val` must hold `str_len` bytes when `is_text && str_len > 0`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_xtest_add_conj(
    ptr: *mut c_void,
    k: i32,
    part_idx: i32,
    vcol: i32,
    kcol: i32,
    op: u32,
    is_text: bool,
    str_val: *const u8,
    str_len: u32,
    i64_val: i64,
) {
    if ptr.is_null() || k < 0 || part_idx < 0 || vcol < 0 {
        return;
    }
    // SAFETY: `ptr` is a valid `XTestEngine`.
    let eng = unsafe { &mut *ptr.cast::<XTestEngine>() };
    let ku = k as usize;
    let pu = part_idx as usize;
    if ku >= eng.items.len() || pu >= eng.items[ku].parts.len() {
        return;
    }
    let sv = if is_text && !str_val.is_null() && str_len > 0 {
        // SAFETY: caller guarantees `str_val` holds `str_len` bytes.
        unsafe { slice::from_raw_parts(str_val, str_len as usize) }.to_vec()
    } else {
        Vec::new()
    };
    eng.items[ku].parts[pu].conj.push(XTestConj {
        vcol: vcol as usize,
        kcol: (kcol >= 0).then_some(kcol as usize),
        op,
        is_text,
        str_val: sv,
        i64_val,
        dict_gen: 0,
        nmatch: 0,
        match_code: 0,
        lut: Vec::new(),
    });
}

/// # Safety
/// `ptr` must be a valid `XTestEngine`.
pub unsafe extern "C" fn sift_rs_xtest_item_commit(ptr: *mut c_void, k: i32, active: bool) {
    if ptr.is_null() || k < 0 {
        return;
    }
    // SAFETY: `ptr` is a valid `XTestEngine`.
    let eng = unsafe { &mut *ptr.cast::<XTestEngine>() };
    let ku = k as usize;
    if ku >= eng.items.len() {
        return;
    }
    if active && !eng.items[ku].active {
        eng.items[ku].active = true;
        eng.nactive += 1;
    } else if !active {
        eng.items[ku].active = false;
        eng.items[ku].parts.clear();
    }
}

/// # Safety
/// `ptr` must be a valid `XTestEngine`.
pub unsafe extern "C" fn sift_rs_xtest_nactive(ptr: *const c_void) -> i32 {
    if ptr.is_null() {
        return 0;
    }
    // SAFETY: `ptr` is a valid `XTestEngine`.
    unsafe { (*ptr.cast::<XTestEngine>()).nactive as i32 }
}

unsafe fn eval_conj_chunk_ffi(
    cj: &XTestConj,
    ev: &[CSiftVec],
    abs_at: usize,
    cnt: usize,
    bits: &mut [u64; VEC_WORDS],
) {
    let nwords = cnt.div_ceil(64);
    let vvec = &ev[cj.vcol];
    let vvalid = if vvec.all_valid || vvec.valid.is_null() {
        None
    } else {
        // SAFETY: `abs_at` is 64-aligned and `valid` holds bits for `abs_at..abs_at+cnt`.
        Some(unsafe { slice::from_raw_parts(vvec.valid.add(abs_at / 64), nwords) })
    };
    let dict = if cj.is_text && vvec.r#type == SVEC_DICT32 && !vvec.dict.is_null() {
        // SAFETY: `vvec.dict` points to a valid `CSiftGranuleDict`.
        Some(unsafe { &*vvec.dict.cast::<CSiftGranuleDict>() })
    } else {
        None
    };

    if let Some(d) = dict {
        // SAFETY: `vvec.data` holds `u32` codes for `abs_at..abs_at+cnt`.
        let codes = unsafe { slice::from_raw_parts(vvec.data.cast::<u32>().add(abs_at), cnt) };
        cj.eval_dict_chunk(codes, d.n, vvalid, &mut bits[..nwords]);
    } else if cj.is_text {
        // SAFETY: `vvec.data` holds `CSiftStrView` entries for `abs_at..abs_at+cnt`.
        let svs =
            unsafe { slice::from_raw_parts(vvec.data.cast::<CSiftStrView>().add(abs_at), cnt) };
        let target = cj.str_val.as_slice();
        let want_eq = cj.op == (SCMP_EQ as u32);
        for w in 0..nwords {
            let base = w * 64;
            let lim = (cnt - base).min(64);
            let vw = vvalid.map_or(!0u64, |vv| vv[w]);
            let mut word = 0u64;
            for b in 0..lim {
                if ((vw >> b) & 1) == 0 {
                    continue;
                }
                // SAFETY: valid row `base + b` has an initialized `CSiftStrView`.
                let bytes = unsafe { svs[base + b].as_bytes() };
                let eq = bytes == target;
                if eq == want_eq {
                    word |= 1u64 << b;
                }
            }
            bits[w] = word;
        }
        let _ = SCMP_NE;
    } else {
        // SAFETY: `vvec.data` holds `i64` values for `abs_at..abs_at+cnt`.
        let vals = unsafe { slice::from_raw_parts(vvec.data.cast::<i64>().add(abs_at), cnt) };
        cj.eval_i64_chunk(vals, vvalid, &mut bits[..nwords]);
    }

    if let Some(kcol) = cj.kcol {
        let kvec = &ev[kcol];
        // SAFETY: `kvec.data` holds `i64` kind values for `abs_at..abs_at+cnt`.
        let kinds = unsafe { slice::from_raw_parts(kvec.data.cast::<i64>().add(abs_at), cnt) };
        let kvalid = if kvec.all_valid || kvec.valid.is_null() {
            None
        } else {
            // SAFETY: `abs_at` is 64-aligned and `kvec.valid` covers `abs_at..abs_at+cnt`.
            Some(unsafe { slice::from_raw_parts(kvec.valid.add(abs_at / 64), nwords) })
        };
        or_jnull_chunk(kinds, kvalid, &mut bits[..nwords]);
    }
}

/// Evaluates one active `XTestItem` `k` over stream `(ev, offsets, n_parents, doc_valid)`,
/// writing `yes_out[VEC_WORDS]` and `known_out[VEC_WORDS]` and incrementing `elems_tested_out`.
/// Returns `true` if item `k` was active and evaluated.
///
/// # Safety
/// All pointers must be valid for their declared sizes.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_xtest_eval_item(
    ptr: *mut c_void,
    k: i32,
    ev: *const CSiftVec,
    nev: i32,
    offsets_in: *const u32,
    n_parents: u32,
    held: *const u64,
    doc_valid: *const u64,
    yes_out: *mut u64,
    known_out: *mut u64,
    elems_tested_out: *mut u64,
) -> bool {
    if ptr.is_null()
        || k < 0
        || ev.is_null()
        || nev <= 0
        || offsets_in.is_null()
        || held.is_null()
        || yes_out.is_null()
        || known_out.is_null()
    {
        return false;
    }
    // SAFETY: `ptr` is a valid `XTestEngine`.
    let eng = unsafe { &mut *ptr.cast::<XTestEngine>() };
    let ku = k as usize;
    if ku >= eng.items.len() || !eng.items[ku].active {
        return false;
    }
    let np = n_parents as usize;
    let pwords = np.div_ceil(64);
    // SAFETY: caller guarantees valid slices for `ev`, `offsets_in`, `held`, `yes_out`, `known_out`.
    let evs = unsafe { slice::from_raw_parts(ev, nev as usize) };
    // SAFETY: `offsets_in` has `np + 1` elements.
    let offs_in = unsafe { slice::from_raw_parts(offsets_in, np + 1) };
    // SAFETY: `held` has `VEC_WORDS` entries.
    let held_sl = unsafe { slice::from_raw_parts(held, VEC_WORDS) };
    let dv_sl = if doc_valid.is_null() {
        None
    } else {
        // SAFETY: `doc_valid` has at least `pwords` entries.
        Some(unsafe { slice::from_raw_parts(doc_valid, pwords) })
    };
    // SAFETY: `yes_out` and `known_out` hold `VEC_WORDS` entries.
    let yes = unsafe { &mut *yes_out.cast::<[u64; VEC_WORDS]>() };
    // SAFETY: `known_out` holds `VEC_WORDS` entries.
    let known = unsafe { &mut *known_out.cast::<[u64; VEC_WORDS]>() };

    let base = offs_in[0] & !63u32;
    let mut rel_offs = [0u32; VEC_LEN + 1];
    for p in 0..=np {
        rel_offs[p] = offs_in[p] - base;
    }
    let hi_total = rel_offs[np];
    eng.reserve_keep((hi_total as usize).max(1));

    let nparts = eng.items[ku].parts.len();
    let mut prior = [0u64; VEC_WORDS];
    let mut scratch = [0u64; VEC_WORDS];
    let mut tested = 0u64;

    for p in 0..nparts {
        // Prepare dicts for all conjuncts in part `p`.
        let mut always_false = false;
        for cj in &mut eng.items[ku].parts[p].conj {
            let vvec = &evs[cj.vcol];
            if cj.is_text && vvec.r#type == SVEC_DICT32 && !vvec.dict.is_null() {
                // SAFETY: `vvec.dict` points to a valid `CSiftGranuleDict`.
                let d = unsafe { &*vvec.dict.cast::<CSiftGranuleDict>() };
                if d.n == 0 {
                    cj.prepare_dict(0, &[0], &[], d.gcx_gen);
                } else if !d.off.is_null() {
                    // SAFETY: `d.off` has `d.n + 1` offsets; `d.bytes` has `d.off[d.n]` bytes.
                    let d_offs = unsafe { slice::from_raw_parts(d.off, d.n as usize + 1) };
                    let blen = d_offs[d.n as usize] as usize;
                    let d_bytes = if !d.bytes.is_null() && blen > 0 {
                        // SAFETY: `d.bytes` has `blen` readable bytes.
                        unsafe { slice::from_raw_parts(d.bytes.cast::<u8>(), blen) }
                    } else {
                        &[]
                    };
                    cj.prepare_dict(d.n, d_offs, d_bytes, d.gcx_gen);
                }
                if cj.op == (SCMP_EQ as u32) && cj.nmatch == 0 {
                    always_false = true;
                    break;
                }
            }
        }
        if always_false {
            yes.fill(0);
            if p == 0 {
                for w in 0..pwords {
                    known[w] = held_sl[w] & dv_sl.map_or(!0u64, |dv| dv[w]);
                }
                for slot in known.iter_mut().skip(pwords) {
                    *slot = 0;
                }
            }
            break;
        }
        let pmask: &[u64] = if p == 0 { held_sl } else { &prior };
        coalesce_active_spans(&rel_offs, np, hi_total, pmask, dv_sl, &mut eng.spans);
        let pt = &eng.items[ku].parts[p];
        for &(span_lo, span_hi) in &eng.spans {
            let mut at = span_lo as usize;
            let shi = span_hi as usize;
            while at < shi {
                let cnt = VEC_LEN.min(shi - at);
                let nwords = cnt.div_ceil(64);
                let abs_at = (base as usize) + at;
                tested += cnt as u64;
                let mut acc = [0u64; VEC_WORDS];
                // SAFETY: `evs`, `abs_at`, `cnt` are valid within this granule.
                unsafe {
                    eval_conj_chunk_ffi(&pt.conj[0], evs, abs_at, cnt, &mut acc);
                }
                for cj in pt.conj.iter().skip(1) {
                    if acc[..nwords].iter().all(|&w| w == 0) {
                        break;
                    }
                    let mut cbits = [0u64; VEC_WORDS];
                    // SAFETY: `evs`, `abs_at`, `cnt` are valid within this granule.
                    unsafe {
                        eval_conj_chunk_ffi(cj, evs, abs_at, cnt, &mut cbits);
                    }
                    for w in 0..nwords {
                        acc[w] &= cbits[w];
                    }
                }
                eng.keep[(at / 64)..(at / 64 + nwords)].copy_from_slice(&acc[..nwords]);
                at += VEC_LEN;
            }
        }
        unnest_any_parents(
            &rel_offs,
            np,
            &eng.keep,
            pmask,
            dv_sl,
            yes,
            if p == 0 { known } else { &mut scratch },
        );
        if p + 1 < nparts {
            prior = *yes;
        }
    }
    if !elems_tested_out.is_null() {
        // SAFETY: `elems_tested_out` is writable.
        unsafe {
            *elems_tested_out = (*elems_tested_out).wrapping_add(tested);
        }
    }
    true
}
