//! Live C-ABI exports for `src/agg/par/wordsink.h`, replacing `src/agg/par/wordsink.c` (226 LOC).

use crate::agg1_exec_ffi::par_group::SIFT_PAR_GROUP_MAX_KEYS;
use crate::agg1_exec_ffi::par_winpart::SIFT_ERR_SERIAL;
use crate::core_runtime::shm_par::sift_err_fill;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::agg::SIFT_STR_NULL;

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftStrView, CSiftVec};
use crate::c_host::sift_host_limit_get;
use crate::flip5_agg_exec::par_group_key::{CSiftParGroupSpec, CSiftStrRef};

use super::abi::{CSiftAggCol, CSiftAggSpec};
use super::par_group::CSiftParGroupBatch;
use super::{
    INT2OID, INT4OID, SAGG_AVG, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_STAR,
    SAGG_SUM, agg_class_of_oid, vec_is_valid,
};

const SIGN_FLIP: u64 = 1u64 << 63;
const NULL_WORD: u64 = u64::MAX;
const INLINE_BYTES: usize = 12;
pub(crate) const SIFT_PAR_GROUP_MAX_SUM: usize = 64;
const SIFT_PAR_WORD_AGGS: usize = 16;
pub(crate) const SIFT_ERR_ARENA_FULL: u32 = 6;
pub(crate) const SAGG_SRC_ATTR: u32 = 0;

/// C-ABI mirror of `SiftParWordSlot` (`src/agg/par/wordsink.h`, size 8).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftParWordSlot {
    pub agg: i32,
    pub valid: bool,
    pub _pad0: [u8; 3],
}

/// C-ABI mirror of `SiftParWordShape` (`src/agg/par/wordsink.h`, size 632).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftParWordShape {
    pub gs: CSiftParGroupSpec,
    pub nk: i32,
    pub nsum: i32,
    pub slot: [CSiftParWordSlot; SIFT_PAR_GROUP_MAX_SUM],
    pub n_slot: [i8; SIFT_PAR_WORD_AGGS],
    pub v_slot: [i8; SIFT_PAR_WORD_AGGS],
}

#[inline]
const fn plain_col(c: &CSiftAggCol, via: u32) -> bool {
    if c.src == via {
        return c.derive == 0 && c.jleaf == 0;
    }
    c.src == SAGG_SRC_ATTR && c.derive == 0 && c.jleaf == 0 && c.scale == 0 && c.attno > 0
}

/// Checks whether `sp` matches the parallel word-sink shape (`sift_par_word_shape`).
///
/// # Safety
/// `sp_raw` and `sh_raw` must be valid pointers.
pub unsafe extern "C" fn sift_par_word_shape(
    sp_raw: *const c_void,
    via: u32,
    attr_text: bool,
    sh_raw: *mut c_void,
) -> bool {
    // SAFETY: caller guarantees `sp_raw` and `sh_raw` point to valid structs.
    let (sp, sh) = unsafe {
        (
            &*sp_raw.cast::<CSiftAggSpec>(),
            &mut *sh_raw.cast::<CSiftParWordShape>(),
        )
    };
    let eligible = !sp.is_table
        && sp.nparts == 0
        && !sp.rows
        && sp.nsets == 0
        && sp.nbins == 0
        && sp.nderive == 0
        && sp.nfilters == 0
        && sp.lock_k == 0
        && !sp.affine
        && sp.jsonqual.is_null()
        && sp.vqual.is_null()
        && sp.text_indexoid == 0
        && sp.topk == 0;
    if !eligible {
        return false;
    }
    let naggs = sp.naggs;
    let nkeys = sp.nkeys;
    // SAFETY: reads `par_group_keys` limit.
    let max_keys =
        unsafe { sift_host_limit_get(c"par_group_keys".as_ptr(), SIFT_PAR_GROUP_MAX_KEYS as i64) }
            as i32;
    if !(1..=(SIFT_PAR_WORD_AGGS as i32)).contains(&naggs) || nkeys > max_keys {
        return false;
    }
    // SAFETY: zeroes `sh` (size 632).
    unsafe { ptr::write_bytes(sh_raw.cast::<CSiftParWordShape>(), 0, 1) };
    sh.nk = nkeys;

    let mut strs = 0u32;
    for i in 0..(nkeys as usize) {
        // SAFETY: `sp.key` covers `nkeys` entries.
        let c = unsafe { &*sp.key.add(i) };
        if !plain_col(c, via) {
            return false;
        }
        let cls = agg_class_of_oid(c.typid);
        if cls == SAGG_C_TEXT && (c.src == via || attr_text) {
            strs |= 1u32 << i;
        } else if cls != SAGG_C_I32 && cls != SAGG_C_I64 {
            return false;
        }
    }
    sh.gs.strs = strs;

    // SAFETY: reads `par_group_sums` limit.
    let max_sum =
        unsafe { sift_host_limit_get(c"par_group_sums".as_ptr(), SIFT_PAR_GROUP_MAX_SUM as i64) }
            as i32;
    let mut nsum = 0i32;
    for j in 0..(naggs as usize) {
        // SAFETY: `sp.agg` covers `naggs` entries.
        let a = unsafe { &*sp.agg.add(j) };
        sh.n_slot[j] = -1;
        sh.v_slot[j] = -1;
        if a.fclause != 0 || a.nxcols != 0 {
            return false;
        }
        if a.kind == SAGG_COUNT_STAR {
            continue;
        }
        let sums = a.kind == SAGG_SUM || a.kind == SAGG_AVG;
        if !plain_col(&a.arg, via) || nsum + i32::from(sums) + 1 > max_sum {
            return false;
        }
        let typid = a.arg.typid;
        if a.kind != SAGG_COUNT && !(sums && (typid == INT2OID || typid == INT4OID)) {
            return false;
        }
        sh.slot[nsum as usize] = CSiftParWordSlot {
            agg: j as i32,
            valid: true,
            _pad0: [0; 3],
        };
        sh.n_slot[j] = nsum as i8;
        nsum += 1;
        if sums {
            sh.slot[nsum as usize] = CSiftParWordSlot {
                agg: j as i32,
                valid: false,
                _pad0: [0; 3],
            };
            sh.v_slot[j] = nsum as i8;
            nsum += 1;
        }
    }
    sh.nsum = nsum;
    sh.gs.nk = nkeys.max(1) as u8;
    sh.gs.nsum = nsum as u8;
    true
}

/// Pure Rust `SiftParWords` sink state.
#[derive(Debug)]
pub struct RsParWords {
    nk: usize,
    nsum: usize,
    strs: u32,
    slot_agg: Vec<usize>,
    slot_valid: Vec<bool>,
    cap: usize,
    n: usize,
    serial: bool,
    full: bool,
    key: [Vec<u64>; SIFT_PAR_GROUP_MAX_KEYS],
    sum: Vec<Vec<u64>>,
    str_ref: [Vec<CSiftStrRef>; SIFT_PAR_GROUP_MAX_KEYS],
    inl: [Vec<u8>; SIFT_PAR_GROUP_MAX_KEYS],
}

/// Creates a `RsParWords` handle (`sift_rs_par_words_new`).
///
/// # Safety
/// `sh_raw` must be a valid `SiftParWordShape *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_par_words_new(sh_raw: *const c_void, cap: u32) -> *mut c_void {
    // SAFETY: caller guarantees `sh_raw` points to a valid `SiftParWordShape`.
    let sh = unsafe { &*sh_raw.cast::<CSiftParWordShape>() };
    let nk = sh.nk as usize;
    let gs_nk = usize::from(sh.gs.nk);
    let strs = sh.gs.strs;
    let nsum = sh.nsum as usize;
    let cap_u = cap as usize;

    let mut slot_agg = Vec::with_capacity(nsum);
    let mut slot_valid = Vec::with_capacity(nsum);
    for slot in &sh.slot[..nsum] {
        slot_agg.push(slot.agg as usize);
        slot_valid.push(slot.valid);
    }
    let key = core::array::from_fn(|j| {
        if j < gs_nk && ((strs >> j) & 1) == 0 {
            vec![0u64; cap_u]
        } else {
            Vec::new()
        }
    });
    let str_ref = core::array::from_fn(|j| {
        if j < gs_nk && ((strs >> j) & 1) != 0 {
            vec![
                CSiftStrRef {
                    p: ptr::null(),
                    len: 0
                };
                cap_u
            ]
        } else {
            Vec::new()
        }
    });
    let inl = core::array::from_fn(|j| {
        if j < gs_nk && ((strs >> j) & 1) != 0 {
            vec![0u8; cap_u * INLINE_BYTES]
        } else {
            Vec::new()
        }
    });
    let sum = (0..nsum).map(|_| vec![0u64; cap_u]).collect();
    Box::into_raw(Box::new(RsParWords {
        nk,
        nsum,
        strs,
        slot_agg,
        slot_valid,
        cap: cap_u,
        n: 0,
        serial: false,
        full: false,
        key,
        sum,
        str_ref,
        inl,
    }))
    .cast()
}

/// Drops a `RsParWords` handle (`sift_rs_par_words_drop`).
///
/// # Safety
/// `p` must be null or returned by `sift_rs_par_words_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_par_words_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<RsParWords>()) });
    }
}

/// Resets `RsParWords` (`sift_par_words_reset`).
///
/// # Safety
/// `p` must be a valid `RsParWords` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_par_words_reset(p: *mut c_void) {
    // SAFETY: `p` is valid.
    let w = unsafe { &mut *p.cast::<RsParWords>() };
    w.n = 0;
    w.serial = false;
    w.full = false;
}

/// Sinks a batch into `RsParWords` (`sift_par_words_sink`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_par_words_sink(
    arg: *mut c_void,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
) {
    // SAFETY: `arg` and `bs` are valid.
    let w = unsafe { &mut *arg.cast::<RsParWords>() };
    if w.serial || w.full {
        return;
    }
    // SAFETY: reads `bs`.
    let sel = unsafe { &*bs };
    if w.n + usize::from(sel.n_active) > w.cap {
        w.full = true;
        return;
    }
    let n_words = usize::from(sel.n_raw).div_ceil(64);
    for word_i in 0..n_words {
        let mut bits = sel.mask[word_i];
        if word_i + 1 == n_words && (sel.n_raw & 63) != 0 {
            bits &= (1u64 << (sel.n_raw & 63)) - 1;
        }
        while bits != 0 {
            let r = (word_i << 6) + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let idx = w.n;
            if w.nk == 0 {
                w.key[0][idx] = 0;
            }
            for j in 0..w.nk {
                // SAFETY: `keyvec[j]` is valid.
                let v = unsafe { &*(*keyvec.add(j)) };
                if ((w.strs >> j) & 1) != 0 {
                    // SAFETY: checks validity and reads string view.
                    if !unsafe { vec_is_valid(v, r) } {
                        w.str_ref[j][idx] = CSiftStrRef {
                            p: ptr::null(),
                            len: SIFT_STR_NULL,
                        };
                    } else {
                        // SAFETY: `v.data` holds `CSiftStrView`.
                        let sv = unsafe { &*v.data.cast::<CSiftStrView>().add(r) };
                        // SAFETY: `sv.as_bytes()` is valid.
                        let bytes = unsafe { sv.as_bytes() };
                        if bytes.len() <= INLINE_BYTES {
                            let off = idx * INLINE_BYTES;
                            w.inl[j][off..off + bytes.len()].copy_from_slice(bytes);
                            // SAFETY: points inside stable `w.inl[j]` backing Vec.
                            let ptr_in = unsafe { w.inl[j].as_ptr().add(off) };
                            w.str_ref[j][idx] = CSiftStrRef {
                                p: ptr_in,
                                len: sv.len,
                            };
                        } else {
                            w.str_ref[j][idx] = CSiftStrRef {
                                p: bytes.as_ptr(),
                                len: sv.len,
                            };
                        }
                    }
                } else {
                    // SAFETY: checks validity and reads `i64`.
                    let valid = unsafe { vec_is_valid(v, r) };
                    let word = if valid {
                        // SAFETY: `v.data` holds `i64`s.
                        (unsafe { *v.data.cast::<i64>().add(r) } as u64) ^ SIGN_FLIP
                    } else {
                        NULL_WORD
                    };
                    if valid && word == NULL_WORD {
                        w.serial = true;
                        return;
                    }
                    w.key[j][idx] = word;
                }
            }
            for m in 0..w.nsum {
                // SAFETY: `argvec[slot_agg[m]]` is valid.
                let v = unsafe { &*(*argvec.add(w.slot_agg[m])) };
                // SAFETY: checks validity.
                let valid = unsafe { vec_is_valid(v, r) };
                w.sum[m][idx] = if w.slot_valid[m] {
                    u64::from(valid)
                } else if valid {
                    // SAFETY: `v.data` holds `i64`s.
                    unsafe { *v.data.cast::<i64>().add(r) as u64 }
                } else {
                    0
                };
            }
            w.n += 1;
        }
    }
}

/// Checks if `RsParWords` halted (`sift_rs_par_words_halted`).
///
/// # Safety
/// `p` must be a valid `RsParWords` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_par_words_halted(p: *const c_void) -> bool {
    // SAFETY: `p` is valid.
    let w = unsafe { &*p.cast::<RsParWords>() };
    w.serial || w.full
}

/// Fills `SiftErr` if `RsParWords` refused the batch (`sift_par_words_refused`).
///
/// # Safety
/// `p` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_par_words_refused(p: *const c_void, err: *mut c_void) -> bool {
    // SAFETY: `p` is valid.
    let w = unsafe { &*p.cast::<RsParWords>() };
    if w.serial {
        // SAFETY: fills `SiftErr`.
        unsafe {
            sift_err_fill(
                err.cast(),
                SIFT_ERR_SERIAL,
                0,
                0,
                c"the NULL key word is the scan's".as_ptr(),
            );
        }
        return true;
    }
    if w.full {
        // SAFETY: fills `SiftErr`.
        unsafe {
            sift_err_fill(
                err.cast(),
                SIFT_ERR_ARENA_FULL,
                0,
                0,
                c"the pairs of the item are more than the sink holds".as_ptr(),
            );
        }
        return true;
    }
    false
}

/// Exports pointers to the accumulated batch arrays (`sift_par_words_out`).
///
/// # Safety
/// `p` and `out_raw` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_par_words_out(p: *const c_void, out_raw: *mut c_void) {
    // SAFETY: `p` and `out_raw` point to valid structs.
    let (w, out) = unsafe {
        (
            &*p.cast::<RsParWords>(),
            &mut *out_raw.cast::<CSiftParGroupBatch>(),
        )
    };
    out.n = w.n as u32;
    for j in 0..SIFT_PAR_GROUP_MAX_KEYS {
        out.key[j] = if w.key[j].is_empty() {
            ptr::null()
        } else {
            w.key[j].as_ptr()
        };
        out.str_vals[j] = if w.str_ref[j].is_empty() {
            ptr::null()
        } else {
            w.str_ref[j].as_ptr()
        };
    }
    for m in 0..w.nsum {
        out.arg[m] = w.sum[m].as_ptr();
    }
}

const _: () = {
    assert!(size_of::<CSiftParWordSlot>() == 8);
    assert!(offset_of!(CSiftParWordSlot, agg) == 0);
    assert!(offset_of!(CSiftParWordSlot, valid) == 4);

    assert!(size_of::<CSiftParWordShape>() == 632);
    assert!(offset_of!(CSiftParWordShape, gs) == 0);
    assert!(offset_of!(CSiftParWordShape, nk) == 80);
    assert!(offset_of!(CSiftParWordShape, nsum) == 84);
    assert!(offset_of!(CSiftParWordShape, slot) == 88);
    assert!(offset_of!(CSiftParWordShape, n_slot) == 600);
    assert!(offset_of!(CSiftParWordShape, v_slot) == 616);

    assert!(size_of::<CSiftParGroupBatch>() == 1040);
    assert!(offset_of!(CSiftParGroupBatch, n) == 0);
    assert!(offset_of!(CSiftParGroupBatch, key) == 8);
    assert!(offset_of!(CSiftParGroupBatch, str_vals) == 272);
    assert!(offset_of!(CSiftParGroupBatch, arg) == 528);
};
