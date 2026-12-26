//! Live C-ABI cutover for `src/col/f2/build/{loser,stage_validate}.c`,
//! `src/col/f2/tier/{check,host}.c`, and `src/core/f2/manifest/anchor.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{CExtent, CRelFileLocator, pg_alloc};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftCompactCut, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry, CStageSliceCursor,
};
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf, oom_err};
use crate::ffi_guard;

const SIFT_EPOCH_NULL: i64 = i64::MIN;
const SIFT_TIER_OK: c_int = 0;
const SIFT_TIER_E_NOT_FOUND: c_int = 6;
const SIFT_TIER_E_CORRUPT: c_int = 7;
const SIFT_TIER_E_MISMATCH: c_int = 8;
use crate::f2::storage::abi::consts::SIFT_TIER_FETCH_BATCH;
const TIER_REF_SIZE: usize = 96;
use crate::f2::storage::abi::consts::PART_ENTRY_SIZE;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CLoserNode {
    pub cursor_idx: i32,
    pub _pad: i32,
    pub epoch: i64,
    pub key_hi: u64,
    pub key_lo: u64,
}

#[repr(C)]
#[derive(Debug)]
pub struct CLoserTree {
    pub k: c_int,
    pub k_pow2: c_int,
    pub tree: *mut CLoserNode,
    pub cursors: *mut *mut c_void,
    pub cut: *const c_void,
    pub keys_cover_order: bool,
    pub _pad: [u8; 7],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColDeltaAnchor {
    pub raw: [u8; 32],
}

const _: () = assert!(core::mem::size_of::<CLoserNode>() == 32);
const _: () = assert!(core::mem::size_of::<CLoserTree>() == 40);
const _: () = assert!(core::mem::size_of::<CColDeltaAnchor>() == 32);

use crate::r3_f2_gp_ffi::f2d_rust_hooks::{
    sift_f2d_epoch_of, sift_f2d_mf_read_parts_try, sift_f2d_part_lock_release,
    sift_f2d_stage_cursor_advance_try, sift_f2d_stage_cursor_cmp_tail, sift_f2d_tier_refs_find,
};
use crate::r3_f2_gp_ffi::f2d_rust_hooks_c::sift_f2d_mf_read_all_entries_try;

use crate::f2d_storage_ffi::stor_pg::{
    sift_f2d_anchor_lru_evict, sift_f2d_anchor_lru_get, sift_f2d_anchor_lru_put,
    sift_f2d_part_lock_acquire, sift_f2d_stage_check_unique_try, sift_f2d_tier_check_one_try,
    sift_f2d_tier_host_open_try, sift_f2d_tier_host_pf_open_try, sift_f2d_tier_host_prime_try,
    sift_f2d_tier_host_read_ranges_try, sift_f2d_tier_host_read_try, sift_f2d_tier_raise_try,
    sift_f2d_tier_refs_try, sift_f2d_tier_release_one_try,
};

/* ---- 1. build/loser.c ---- */

unsafe fn loser_cmp_nodes(lt: &CLoserTree, a: &CLoserNode, b: &CLoserNode) -> c_int {
    if a.cursor_idx < 0 {
        return c_int::from(b.cursor_idx >= 0);
    }
    if b.cursor_idx < 0 {
        return -1;
    }
    if a.epoch != b.epoch {
        return if a.epoch < b.epoch { -1 } else { 1 };
    }
    if a.key_hi != b.key_hi {
        return if a.key_hi < b.key_hi { -1 } else { 1 };
    }
    if a.key_lo != b.key_lo {
        return if a.key_lo < b.key_lo { -1 } else { 1 };
    }
    // SAFETY: `a.cursor_idx` and `b.cursor_idx` are valid cursor indices.
    let ca = unsafe { *lt.cursors.add(a.cursor_idx as usize) };
    // SAFETY: `b.cursor_idx` is valid.
    let cb = unsafe { *lt.cursors.add(b.cursor_idx as usize) };
    // SAFETY: compares cursor tail keys.
    unsafe { sift_f2d_stage_cursor_cmp_tail(ca, cb, lt.keys_cover_order) }
}

unsafe fn cursor_epoch_id(
    cut: *const c_void,
    spec: *const CSiftPartSpec,
    cur: *const CStageSliceCursor,
) -> i64 {
    // SAFETY: `cut`, `spec`, and `cur` point to valid C structs.
    let slot = unsafe { (*cut.cast::<CSiftCompactCut>()).slot } as usize;
    // SAFETY: `slot < 2` (`SIFT_MANIFEST_TIME_COLS`).
    let tc = unsafe { (*spec).time_cols[slot] } - 1;
    if tc < 0 {
        return SIFT_EPOCH_NULL;
    }
    // SAFETY: `cur` points to a valid `StageSliceCursor`.
    let (cols, row) = unsafe { ((*cur).cols, (*cur).row as usize) };
    // SAFETY: `tc` indexes `cur->cols`.
    let cv = unsafe { &*cols.add(tc as usize) };
    // SAFETY: `row` is in bounds for the current chunk.
    if cv.all_null || (!cv.isnull.is_null() && unsafe { *cv.isnull.add(row) }) {
        return SIFT_EPOCH_NULL;
    }
    // SAFETY: `row` is valid in slice.
    let ts = unsafe { *cv.i.add(row) };
    // SAFETY: computes epoch id.
    unsafe { sift_f2d_epoch_of(cut, ts) }
}

unsafe fn node_for_cursor(lt: &CLoserTree, idx: i32) -> CLoserNode {
    if idx < 0 {
        return CLoserNode {
            cursor_idx: -1,
            _pad: 0,
            epoch: 0,
            key_hi: u64::MAX,
            key_lo: u64::MAX,
        };
    }
    // SAFETY: `idx < lt.k`.
    let cur = unsafe { *lt.cursors.add(idx as usize) }.cast::<CStageSliceCursor>();
    // SAFETY: `cur` points to a valid `StageSliceCursor` when non-null.
    if cur.is_null() || unsafe { (*cur).done } {
        return CLoserNode {
            cursor_idx: -1,
            _pad: 0,
            epoch: 0,
            key_hi: u64::MAX,
            key_lo: u64::MAX,
        };
    }
    // SAFETY: `cur` points to a valid `StageSliceCursor`.
    let (key_hi, key_lo, spec) = unsafe { ((*cur).key_hi, (*cur).key_lo, (*cur).spec) };
    let epoch = if !lt.cut.is_null() {
        // SAFETY: computes cursor epoch.
        unsafe { cursor_epoch_id(lt.cut, spec, cur) }
    } else {
        0
    };
    CLoserNode {
        cursor_idx: idx,
        _pad: 0,
        epoch,
        key_hi,
        key_lo,
    }
}

unsafe fn replay_from_leaf(lt: &mut CLoserTree, mut cand: CLoserNode, leaf_idx: i32) {
    let mut p = ((lt.k_pow2 + leaf_idx) >> 1) as usize;
    while p >= 1 {
        // SAFETY: `p < lt.k_pow2`.
        let mut cur = unsafe { *lt.tree.add(p) };
        // SAFETY: compares nodes.
        if unsafe { loser_cmp_nodes(lt, &cand, &cur) } > 0 {
            core::mem::swap(&mut cur, &mut cand);
            // SAFETY: `p < lt.k_pow2`.
            unsafe { *lt.tree.add(p) = cur };
        }
        p >>= 1;
    }
    // SAFETY: `tree[0]` holds overall winner.
    unsafe { *lt.tree = cand };
}

/// # Safety
/// `cx`, `cursors`, and `cut` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_loser_tree_create(
    cx: *mut HostMemCtx,
    cursors: *mut *mut c_void,
    k: c_int,
    keys_cover_order: bool,
    cut: *const c_void,
) -> *mut CLoserTree {
    // SAFETY: allocates `SiftLoserTree` in `cx`.
    let lt = unsafe { pg_alloc(cx, core::mem::size_of::<CLoserTree>(), true) }.cast::<CLoserTree>();
    let kp2 = (k.max(1) as u32).next_power_of_two() as usize;
    // SAFETY: allocates `tree` in `cx`.
    let tree = unsafe { pg_alloc(cx, kp2 * core::mem::size_of::<CLoserNode>(), false) }
        .cast::<CLoserNode>();
    // SAFETY: initializes `lt`.
    let ltr = unsafe { &mut *lt };
    ltr.k = k;
    ltr.k_pow2 = kp2 as c_int;
    ltr.cursors = cursors;
    ltr.keys_cover_order = keys_cover_order;
    ltr.cut = cut;
    ltr.tree = tree;
    let mut win = vec![CLoserNode::default(); 2 * kp2];
    for i in 0..kp2 {
        // SAFETY: builds leaf node.
        win[kp2 + i] =
            unsafe { node_for_cursor(ltr, if (i as c_int) < k { i as i32 } else { -1 }) };
    }
    for p in (1..kp2).rev() {
        let l = win[2 * p];
        let r = win[2 * p + 1];
        // SAFETY: compares children.
        if unsafe { loser_cmp_nodes(ltr, &l, &r) } <= 0 {
            win[p] = l;
            // SAFETY: `p < kp2`.
            unsafe { *tree.add(p) = r };
        } else {
            win[p] = r;
            // SAFETY: `p < kp2`.
            unsafe { *tree.add(p) = l };
        }
    }
    // SAFETY: writes tournament winner at `tree[0]`.
    unsafe { *tree = win[1] };
    lt
}

/// # Safety
/// `lt` is valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_loser_tree_winner(lt: *const CLoserTree) -> *mut c_void {
    // SAFETY: `lt` and `lt.tree` are valid.
    let ltr = unsafe { &*lt };
    // SAFETY: `tree[0]` holds winner.
    let idx = unsafe { (*ltr.tree).cursor_idx };
    if idx >= 0 {
        // SAFETY: `idx < ltr.k`.
        unsafe { *ltr.cursors.add(idx as usize) }
    } else {
        ptr::null_mut()
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_loser_tree_advance`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_loser_tree_advance`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_loser_tree_advance(p_0: *mut CLoserTree, p_1: *mut c_int) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_rs_loser_tree_advance(p_0, p_1, eb)
        })
    };
}

pub unsafe extern "C" fn sift_rs_loser_tree_advance(
    lt: *mut CLoserTree,
    exhausted_idx: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `lt` and `exhausted_idx` are valid.
        let ltr = unsafe { &mut *lt };
        // SAFETY: `tree[0]` holds winner.
        let idx = unsafe { (*ltr.tree).cursor_idx };
        // SAFETY: `idx` is valid cursor index.
        let cur = unsafe { *ltr.cursors.add(idx as usize) };
        // SAFETY: `exhausted_idx` is writable.
        unsafe { *exhausted_idx = -1 };
        let mut has_next = false;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: advances winning cursor under SIFT_HOST_TRY.
        let st = unsafe { sift_f2d_stage_cursor_advance_try(cur, &mut has_next, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let cand = if has_next {
            // SAFETY: reads new key/epoch from `cur`.
            unsafe { node_for_cursor(ltr, idx) }
        } else {
            // SAFETY: marks cursor exhausted.
            unsafe { *exhausted_idx = idx };
            CLoserNode {
                cursor_idx: -1,
                _pad: 0,
                epoch: 0,
                key_hi: u64::MAX,
                key_lo: u64::MAX,
            }
        };
        // SAFETY: replays tournament from leaf `idx`.
        unsafe { replay_from_leaf(ltr, cand, idx) };
        Ok(())
    })
}

/* ---- 2. build/stage_validate.c ---- */

/// # Safety
/// Direct C-ABI entrypoint for `sift_f2_stage_check_unique`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_check_unique(
    st_ptr: *mut c_void,
    bs: *mut c_void,
    next: *mut c_void,
) -> bool {
    let idx = unsafe { *bs.cast::<*mut c_void>().add(1) };
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(idx, false, |r, eb| {
            sift_rs_f2_stage_check_unique(st_ptr, bs, next, r, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_f2_stage_check_unique(
    st_ptr: *mut c_void,
    bs: *mut c_void,
    next: *mut c_void,
    ran_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: runs staged unique validation under SIFT_HOST_TRY.
        let st = unsafe { sift_f2d_stage_check_unique_try(st_ptr, bs, next, ran_out, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    })
}

/* ---- 3. tier/check.c + tier/host.c ---- */

#[inline]
fn tier_is_damage(st: c_int) -> bool {
    st == SIFT_TIER_E_NOT_FOUND || st == SIFT_TIER_E_MISMATCH || st == SIFT_TIER_E_CORRUPT
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_tier_check_remote`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_check_remote`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_check_remote(p_0: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| sift_rs_tier_check_remote(p_0, eb)) };
}

pub unsafe extern "C" fn sift_rs_tier_check_remote(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut nents: c_int = 0;
        let mut ents: *mut c_void = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: reads all manifest entries under SIFT_HOST_TRY.
        let st = unsafe { sift_f2d_mf_read_all_entries_try(rel, &mut nents, &mut ents, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let mut nrefs: c_int = 0;
        let mut refs: *const u8 = ptr::null();
        let mut reb = SiftErrBuf::zeroed();
        // SAFETY: reads tier refs under SIFT_HOST_TRY.
        let rst = unsafe { sift_f2d_tier_refs_try(rel, &mut nrefs, &mut refs, &mut reb) };
        if rst != SiftStatus::Ok {
            return Err(err_from_buf(rst, &reb));
        }
        let mut msg: [c_char; 256] = [0; 256];
        for i in 0..(nents.max(0) as usize) {
            // SAFETY: `i < nents`.
            let entry = unsafe { ents.cast::<u8>().add(i * PART_ENTRY_SIZE) }.cast::<c_void>();
            let mut np: c_int = 0;
            let mut parts: *mut c_void = ptr::null_mut();
            let mut peb = SiftErrBuf::zeroed();
            // SAFETY: reads parts for entry under SIFT_HOST_TRY.
            let pst =
                unsafe { sift_f2d_mf_read_parts_try(rel, entry, &mut np, &mut parts, &mut peb) };
            if pst != SiftStatus::Ok {
                return Err(err_from_buf(pst, &peb));
            }
            for p in 0..(np.max(0) as usize) {
                // SAFETY: `p < np`, `parts` points to `SiftPartDesc` array.
                let desc = unsafe { &*parts.cast::<CSiftPartDesc>().add(p) };
                if (desc.ext_flags & SIFT_PART_EXT_REMOTE) == 0 {
                    continue;
                }
                let pgen = desc.part_gen;
                let tref = if refs.is_null() {
                    ptr::null()
                } else {
                    // SAFETY: searches sorted tier refs.
                    unsafe { sift_f2d_tier_refs_find(refs, nrefs, pgen) }
                };
                if tref.is_null() {
                    return Err(corrupt_err(format!(
                        "Part {pgen} is in object storage and the tier directory has no ref for it."
                    )));
                }
                let mut tst: c_int = 0;
                let mut ceb = SiftErrBuf::zeroed();
                // SAFETY: verifies remote object under SIFT_HOST_TRY.
                let cst = unsafe {
                    sift_f2d_tier_check_one_try(
                        rel,
                        pgen,
                        tref,
                        &mut tst,
                        msg.as_mut_ptr(),
                        msg.len(),
                        &mut ceb,
                    )
                };
                if cst != SiftStatus::Ok {
                    return Err(err_from_buf(cst, &ceb));
                }
                if tier_is_damage(tst) {
                    // SAFETY: `msg` is NUL-terminated.
                    let m = unsafe { core::ffi::CStr::from_ptr(msg.as_ptr()) }
                        .to_str()
                        .unwrap_or("damaged object");
                    return Err(corrupt_err(format!(
                        "Part {pgen}: its object in the store is not sound: {m}."
                    )));
                }
                if tst != SIFT_TIER_OK {
                    let mut teb = SiftErrBuf::zeroed();
                    // SAFETY: raises non-damage tier error under SIFT_HOST_TRY.
                    let rst2 = unsafe {
                        sift_f2d_tier_raise_try(
                            tst,
                            msg.as_ptr(),
                            c"cannot check a part in object storage".as_ptr(),
                            &mut teb,
                        )
                    };
                    return Err(err_from_buf(rst2, &teb));
                }
            }
        }
        let _ = (TIER_REF_SIZE, SIFT_TIER_FETCH_BATCH, oom_err);
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_tier_host_open`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_host_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_host_open(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: *mut *mut c_char,
    p_3: *mut u32,
    p_4: *mut *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| {
            sift_rs_tier_host_open(p_0, p_1, p_2, p_3, p_4, eb)
        })
    };
}

pub unsafe extern "C" fn sift_rs_tier_host_open(
    rel: *mut c_void,
    d: *const c_void,
    image: *mut *mut c_char,
    image_len: *mut u32,
    remote: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `d` points to a valid `SiftPartDesc`.
        let pgen = unsafe { (*d.cast::<CSiftPartDesc>()).part_gen };
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: opens remote tiered part under SIFT_HOST_TRY.
        let st =
            unsafe { sift_f2d_tier_host_open_try(rel, pgen, image, image_len, remote, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_tier_host_prime`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_host_prime`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_host_prime(
    p_0: *mut c_void,
    p_1: *const *const c_void,
    p_2: c_int,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| sift_rs_tier_host_prime(p_0, p_1, p_2, eb))
    };
}

pub unsafe extern "C" fn sift_rs_tier_host_prime(
    rel: *mut c_void,
    parts: *const *const c_void,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: primes batch of remote parts under SIFT_HOST_TRY.
        let st = unsafe { sift_f2d_tier_host_prime_try(rel, parts, n, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_tier_host_pf_open`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_host_pf_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_host_pf_open(p_0: *mut c_void, p_1: *mut c_void) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_rs_tier_host_pf_open(p_0, p_1, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_tier_host_pf_open(
    rel: *mut c_void,
    remote: *mut c_void,
    pf_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if remote.is_null() {
            // SAFETY: `pf_out` is writable.
            unsafe { *pf_out = ptr::null_mut() };
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: opens tier prefetcher under SIFT_HOST_TRY.
        let st = unsafe { sift_f2d_tier_host_pf_open_try(rel, remote, pf_out, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_tier_host_read`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_host_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_host_read(
    p_0: *mut c_void,
    p_1: *mut c_void,
    p_2: u64,
    p_3: u64,
    p_4: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| {
            sift_rs_tier_host_read(p_0, p_1, p_2, p_3, p_4, eb)
        })
    };
}

pub(crate) unsafe fn sift_rs_tier_host_read(
    rel: *mut c_void,
    remote: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: reads remote bytes under SIFT_HOST_TRY.
        let st = unsafe { sift_f2d_tier_host_read_try(rel, remote, off, len, dst, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_tier_host_read_ranges`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_host_read_ranges`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_host_read_ranges(
    p_0: *mut c_void,
    p_1: *mut c_void,
    p_2: *const c_void,
    p_3: c_int,
    p_4: *mut c_char,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| {
            sift_rs_tier_host_read_ranges(p_0, p_1, p_2, p_3, p_4, eb)
        })
    };
}

pub unsafe extern "C" fn sift_rs_tier_host_read_ranges(
    rel: *mut c_void,
    remote: *mut c_void,
    ranges: *const c_void,
    n: c_int,
    dst_base: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if n <= 0 {
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: reads remote ranges under SIFT_HOST_TRY.
        let st = unsafe {
            sift_f2d_tier_host_read_ranges_try(rel, remote, ranges, n, dst_base, &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// `rel` is a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_lock_compaction(rel: *mut c_void, part_id: u64) -> bool {
    // SAFETY: acquires conditional partition compaction lock (`kind=0`).
    unsafe { sift_f2d_part_lock_acquire(rel, part_id, 0, true) }
}

/// # Safety
/// `rel` is a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_unlock_compaction(rel: *mut c_void, part_id: u64) {
    // SAFETY: releases partition compaction lock (`kind=0`).
    unsafe { sift_f2d_part_lock_release(rel, part_id, 0) };
}

/// # Safety
/// `rel` is a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_lock_part(rel: *mut c_void, part_id: u64) {
    // SAFETY: acquires blocking partition change lock (`kind=1`).
    let _ = unsafe { sift_f2d_part_lock_acquire(rel, part_id, 1, false) };
}

/// # Safety
/// `rel` is a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_unlock_part(rel: *mut c_void, part_id: u64) {
    // SAFETY: releases partition change lock (`kind=1`).
    unsafe { sift_f2d_part_lock_release(rel, part_id, 1) };
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_tier_release_extents`.
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Caller upholds C-ABI invariants for `sift_tier_release_extents`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_release_extents(
    p_0: *mut c_void,
    p_1: u64,
    p_2: *const c_void,
    p_3: c_int,
    p_4: *const u64,
    p_5: c_int,
    p_6: bool,
    p_7: *mut *mut CExtent,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, 0, |out, eb| {
            sift_rs_tier_release_extents(p_0, p_1, p_2, p_3, p_4, p_5, p_6, p_7, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_tier_release_extents(
    rel: *mut c_void,
    part_id: u64,
    parts: *const c_void,
    nparts: c_int,
    gens: *const u64,
    ngens: c_int,
    dropped: bool,
    out_ptr: *mut *mut CExtent,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut by_gen: Vec<(u64, usize)> = Vec::with_capacity(nparts.max(0) as usize);
        let parts_p = parts.cast::<CSiftPartDesc>();
        for i in 0..(nparts.max(0) as usize) {
            // SAFETY: `i < nparts`.
            let pgen = unsafe { (*parts_p.add(i)).part_gen };
            by_gen.push((pgen, i));
        }
        by_gen.sort_unstable_by_key(|&(g, _)| g);

        let gslice = if ngens <= 0 || gens.is_null() {
            &[]
        } else {
            // SAFETY: `gens` holds `ngens` entries.
            unsafe { slice::from_raw_parts(gens, ngens as usize) }
        };
        let mut v: *mut CExtent = ptr::null_mut();
        let mut n: c_int = 0;
        let mut checked = false;
        for &g in gslice {
            let Ok(pos) = by_gen.binary_search_by_key(&g, |&(pg, _)| pg) else {
                continue;
            };
            // SAFETY: `by_gen[pos].1 < nparts`.
            let dp = unsafe { parts_p.add(by_gen[pos].1) };
            // SAFETY: `dp` points to a valid `SiftPartDesc`.
            let (flags, eflags) = unsafe { ((*dp).flags, (*dp).ext_flags) };
            let d = dp.cast::<c_void>();
            if !dropped
                && ((eflags & SIFT_PART_EXT_REMOTE) != 0
                    || (flags & (SIFT_PART_FLAG_PACKED_SLOT as u16)) != 0)
            {
                continue;
            }
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: collects extents for one part under SIFT_HOST_TRY.
            let st = unsafe {
                sift_f2d_tier_release_one_try(
                    rel,
                    part_id as u32,
                    d,
                    dropped,
                    &mut checked,
                    &mut v,
                    &mut n,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        // SAFETY: writes outputs.
        unsafe {
            *out_ptr = v;
            *n_out = n;
        }
        Ok(())
    })
}

/* ---- 4. core/f2/manifest/anchor.c ---- */

#[unsafe(no_mangle)]
pub extern "C" fn sift_mf_anchor_evict() -> bool {
    // SAFETY: evicts one entry from PG-managed LRU.
    unsafe { sift_f2d_anchor_lru_evict() }
}

/// # Safety
/// `loc`, `entry`, and `out` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mf_anchor_get(
    loc: *const CRelFileLocator,
    entry: *const c_void,
    out: *mut CColDeltaAnchor,
) -> bool {
    // SAFETY: `entry` points to a valid `SiftPartitionEntry`.
    let ent = unsafe { &*entry.cast::<CSiftPartitionEntry>() };
    // SAFETY: queries anchor LRU.
    unsafe { sift_f2d_anchor_lru_get(loc, ent.part_id, ent.manifest_gen, ent.manifest_blk, out) }
}

/// # Safety
/// `loc` and `entry` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mf_anchor_put(
    loc: *const CRelFileLocator,
    entry: *const c_void,
    a: CColDeltaAnchor,
) {
    // SAFETY: `entry` points to a valid `SiftPartitionEntry`.
    let ent = unsafe { &*entry.cast::<CSiftPartitionEntry>() };
    if ent.manifest_gen == 0 {
        return;
    }
    // SAFETY: inserts into anchor LRU.
    unsafe { sift_f2d_anchor_lru_put(loc, ent.part_id, ent.manifest_gen, ent.manifest_blk, &a) };
}
