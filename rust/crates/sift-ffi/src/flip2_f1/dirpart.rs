//! C-ABI FFI exports for Format 1 directory partition lineage & layout
//! (`src/core/f1/dirpart.h`), replacing the core logic of `src/core/f1/dirpart.c`.

use crate::guard::opt_slice;
use crate::guard::opt_slice_mut;
use core::cell::Cell;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_BOUND_BYTES;

use crate::am_table_ffi::f1_live::SiftSegEntryC;
use crate::am_table_ffi::host_helpers::{host_alloc, host_free, host_realloc};
use crate::f1_tbl_dml_ffi::f1_store_ks::{CSiftChainRef, CSiftDirPart};

/// C-ABI mirror of `SiftPartOf` in `src/core/f1/dirpart.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPartOfC {
    pub r#gen: u64,
    pub lineage: u64,
    pub lo: [u8; SIFT_BOUND_BYTES],
}

/// C-ABI mirror of `SiftDirParts` in `src/core/f1/dirpart.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDirPartsC {
    pub of: *mut SiftPartOfC,
    pub n: c_int,
    pub max: c_int,
}

/// C-ABI mirror of `SiftDirChain` in `src/core/f1/dirchain/dirchain.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDirChainC {
    pub root: u32,
    pub nall: u32,
    pub ninner: u32,
    pub inner: *mut core::ffi::c_void,
    pub nleaves: u32,
    pub leaf: *mut CSiftChainRef,
    pub blocks: *mut u32,
    pub nblocks: c_int,
    pub maxblocks: c_int,
}

thread_local! {
    static CUR_PARTS: Cell<*mut SiftDirPartsC> = const { Cell::new(ptr::null_mut()) };
}

/// Sets the active `SiftDirParts` pointer for `sift_dirpart_mutate` (called from `f1_pg.c`).
///
/// # Safety
/// `e` must be null or valid for the duration of the mutator call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dirpart_set_cur(e: *mut SiftDirPartsC) {
    CUR_PARTS.with(|c| c.set(e));
}

/// Returns the active `SiftDirParts` pointer (used by unit tests verifying `PG_FINALLY` cleanup).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_dirpart_get_cur() -> *mut SiftDirPartsC {
    CUR_PARTS.with(Cell::get)
}

fn part_add(
    e: &mut SiftDirPartsC,
    generation: u64,
    lineage: u64,
    lo: Option<&[u8; SIFT_BOUND_BYTES]>,
) {
    if e.n == e.max {
        e.max = (e.max * 2).max(16);
        let bytes = (e.max as usize) * size_of::<SiftPartOfC>();
        e.of = if e.of.is_null() {
            // SAFETY: allocates in `CurrentMemoryContext`.
            unsafe { host_alloc(ptr::null_mut(), bytes, 8, false) }.cast::<SiftPartOfC>()
        } else {
            // SAFETY: reallocates `e.of`.
            unsafe { host_realloc(e.of.cast(), bytes) }.cast::<SiftPartOfC>()
        };
    }
    let idx = e.n as usize;
    let mut entry = SiftPartOfC {
        r#gen: generation,
        lineage,
        lo: [0u8; SIFT_BOUND_BYTES],
    };
    if let Some(b) = lo {
        entry.lo = *b;
    }
    // SAFETY: `idx < e.max`.
    unsafe { *e.of.add(idx) = entry };
    e.n += 1;
}

fn part_sort(e: &mut SiftDirPartsC) {
    let n = e.n.max(0) as usize;
    if n > 1 && !e.of.is_null() {
        // SAFETY: `e.of` holds `n` entries.
        let s = unsafe { slice::from_raw_parts_mut(e.of, n) };
        s.sort_unstable_by_key(|p| p.r#gen);
    }
}

fn part_find_idx(e: &SiftDirPartsC, generation: u64) -> Option<usize> {
    let n = e.n.max(0) as usize;
    if n == 0 || e.of.is_null() {
        return None;
    }
    // SAFETY: `e.of` holds `n` entries sorted by `gen`.
    let s = unsafe { slice::from_raw_parts(e.of, n) };
    s.binary_search_by_key(&generation, |p| p.r#gen).ok()
}

/// Opens partition lineage table from a chained directory (`sift_dirpart_open`).
///
/// # Safety
/// `e`, `chain`, and `old` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dirpart_open(
    e: *mut SiftDirPartsC,
    chain: *const SiftDirChainC,
    old: *const SiftSegEntryC,
) {
    if e.is_null() || chain.is_null() || old.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `e` and `chain`.
    let (er, cr) = unsafe { (&mut *e, &*chain) };
    let nleaves = cr.nleaves as usize;
    if nleaves == 0 || cr.leaf.is_null() {
        return;
    }
    // SAFETY: `cr.leaf` holds `nleaves` entries.
    let leaves = unsafe { slice::from_raw_parts(cr.leaf, nleaves) };
    let mut at = 0usize;
    for lf in leaves {
        let cnt = usize::from(lf.n);
        if lf.lineage != 0 {
            for i in 0..cnt {
                // SAFETY: `old` covers all directory entries.
                let generation = unsafe { (*old.add(at + i)).r#gen };
                part_add(er, generation, lf.lineage, Some(&lf.lo));
            }
        }
        at += cnt;
    }
    part_sort(er);
}

/// Replaces old partition entries with new ones in the active mutator (`sift_dir_part_replace`).
///
/// # Safety
/// `old[0..nold]`, `neu[0..nneu]`, and optional `lo[0..nneu]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_part_replace(
    old: *const u64,
    nold: c_int,
    neu: *const SiftSegEntryC,
    nneu: c_int,
    lo: *const [u8; SIFT_BOUND_BYTES],
) {
    let e_ptr = CUR_PARTS.with(Cell::get);
    if e_ptr.is_null() {
        return;
    }
    // SAFETY: `CUR_PARTS` is valid during `sift_dirpart_mutate`.
    let e = unsafe { &mut *e_ptr };
    // SAFETY: caller guarantees `old[0..nold]` is readable.
    let old_s = unsafe { opt_slice(old, nold.max(0) as usize) };
    // SAFETY: caller guarantees `neu[0..nneu]` is readable.
    let neu_s = unsafe { opt_slice(neu, nneu.max(0) as usize) };

    let mut lin: Vec<u64> = Vec::with_capacity(old_s.len());
    for &g in old_s {
        if let Some(idx) = part_find_idx(e, g) {
            // SAFETY: `idx < e.n`.
            let l = unsafe { (*e.of.add(idx)).lineage };
            if !lin.contains(&l) {
                lin.push(l);
            }
        }
    }
    for &g in old_s {
        if let Some(idx) = part_find_idx(e, g) {
            // SAFETY: `idx < e.n`.
            unsafe { (*e.of.add(idx)).r#gen = u64::MAX };
        }
    }
    part_sort(e);
    while e.n > 0 {
        // SAFETY: `e.n - 1 < e.max`.
        if unsafe { (*e.of.add((e.n - 1) as usize)).r#gen } == u64::MAX {
            e.n -= 1;
        } else {
            break;
        }
    }
    let m = lin.len();
    let nn = neu_s.len();
    for (j, ne) in neu_s.iter().enumerate() {
        let mut id = ne.r#gen;
        if m > 0 && nn == 1 {
            id = lin.iter().copied().min().unwrap_or(id);
        } else if m > 0 && nn < m {
            let k0 = (j * m) / nn;
            let k1 = ((j + 1) * m) / nn;
            id = lin[k0];
            for &lk in &lin[k0..k1] {
                id = id.min(lk);
            }
        } else if m > 0 && (nn - 1 - j) < m {
            id = lin[m - 1 - (nn - 1 - j)];
        }
        let lo_ref = if lo.is_null() {
            None
        } else {
            // SAFETY: `lo` holds `nn` entries when non-null.
            Some(unsafe { &*lo.add(j) })
        };
        part_add(e, ne.r#gen, id, lo_ref);
    }
    part_sort(e);
}

/// Inherits the shared partition lineage of `old[0..nold]` onto `neu[0..nneu]` (`sift_dir_part_inherit`).
///
/// # Safety
/// `old[0..nold]` and `neu[0..nneu]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_part_inherit(
    old: *const u64,
    nold: c_int,
    neu: *const SiftSegEntryC,
    nneu: c_int,
) {
    let e_ptr = CUR_PARTS.with(Cell::get);
    if e_ptr.is_null() || nold <= 0 || old.is_null() || nneu <= 0 || neu.is_null() {
        return;
    }
    // SAFETY: `CUR_PARTS` is valid during `sift_dirpart_mutate`.
    let e = unsafe { &mut *e_ptr };
    // SAFETY: `old` holds `nold` entries.
    let old_s = unsafe { slice::from_raw_parts(old, nold as usize) };
    // SAFETY: `neu` holds `nneu` entries.
    let neu_s = unsafe { slice::from_raw_parts(neu, nneu as usize) };
    let mut home: Option<SiftPartOfC> = None;
    for &g in old_s {
        let Some(idx) = part_find_idx(e, g) else {
            return;
        };
        // SAFETY: `idx < e.n`.
        let p = unsafe { *e.of.add(idx) };
        if let Some(h) = home
            && h.lineage != p.lineage
        {
            return;
        }
        home = Some(p);
    }
    let Some(h) = home else {
        return;
    };
    for ne in neu_s {
        part_add(e, ne.r#gen, h.lineage, Some(&h.lo));
    }
    part_sort(e);
}

/// Arranges `segs[0..n]` by partition and builds `parts` (`sift_dirpart_arrange` backend).
///
/// Returns `ng >= 0` on success, or `-overflow_count` when a partition exceeds `leaf_cap`.
///
/// # Safety
/// `e`, `segs[0..n]`, and `parts` must be valid.
pub unsafe extern "C" fn sift_rs_dirpart_arrange(
    e: *const SiftDirPartsC,
    segs: *mut SiftSegEntryC,
    n: c_int,
    leaf_cap: u32,
    parts: *mut *mut CSiftDirPart,
) -> c_int {
    if e.is_null() || parts.is_null() || n < 0 {
        return 0;
    }
    // SAFETY: caller guarantees valid `e`.
    let er = unsafe { &*e };
    let nu = n as usize;
    // SAFETY: `segs` holds `nu` writable entries.
    let seg_slice = unsafe { opt_slice_mut(segs, nu) };

    let mut refs: Vec<(u64, [u8; SIFT_BOUND_BYTES], usize)> = Vec::new();
    for (i, s) in seg_slice.iter().enumerate() {
        if let Some(idx) = part_find_idx(er, s.r#gen) {
            // SAFETY: `idx < er.n`.
            let p = unsafe { *er.of.add(idx) };
            refs.push((p.lineage, p.lo, i));
        }
    }
    refs.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));

    struct Group {
        lineage: u64,
        lo: [u8; SIFT_BOUND_BYTES],
        first: usize,
        from: usize,
        len: usize,
    }
    let mut groups: Vec<Group> = Vec::new();
    for (r, &(lin, lo, at)) in refs.iter().enumerate() {
        if r == 0 || lin != refs[r - 1].0 {
            groups.push(Group {
                lineage: lin,
                lo,
                first: at,
                from: r,
                len: 1,
            });
        } else if let Some(last) = groups.last_mut() {
            last.len += 1;
        }
    }
    for g in &groups {
        if (g.len as u32) > leaf_cap {
            return -(g.len as c_int);
        }
    }
    groups.sort_unstable_by(|a, b| a.lo.cmp(&b.lo).then_with(|| a.first.cmp(&b.first)));

    let mut out = Vec::with_capacity(nu);
    for s in seg_slice.iter() {
        if part_find_idx(er, s.r#gen).is_none() {
            out.push(*s);
        }
    }
    let ng = groups.len();
    // SAFETY: allocates `parts[ng.max(1)]` in `CurrentMemoryContext`.
    let parts_ptr = unsafe {
        host_alloc(
            ptr::null_mut(),
            ng.max(1) * size_of::<CSiftDirPart>(),
            8,
            false,
        )
    }
    .cast::<CSiftDirPart>();
    for (k, g) in groups.iter().enumerate() {
        // SAFETY: `k < ng <= ng.max(1)`.
        unsafe {
            *parts_ptr.add(k) = CSiftDirPart {
                lineage: g.lineage,
                first: out.len() as u32,
                n: g.len as u32,
                lo: g.lo,
            };
        }
        for &(_, _, at) in &refs[g.from..g.from + g.len] {
            out.push(seg_slice[at]);
        }
    }
    seg_slice.copy_from_slice(&out);
    // SAFETY: `parts` is writable.
    unsafe { *parts = parts_ptr };
    ng as c_int
}

/// Frees `e->of` (`sift_dirpart_leave`).
///
/// # Safety
/// `e` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dirpart_leave(e: *mut SiftDirPartsC) {
    if !e.is_null() {
        // SAFETY: `e` is valid.
        let of = unsafe { (*e).of };
        if !of.is_null() {
            // SAFETY: `of` was allocated by host allocator.
            unsafe { host_free(of.cast()) };
        }
    }
}
