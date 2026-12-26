//! Live C-ABI cutover for `src/core/f1/dirchain/memo.c` and the read/parts paths of
//! `src/core/f1/dirchain/dirchain.c` (both deleted), backed by `sift-f1-store`.

use crate::f1::store::shims::{
    sift_f1c_buf_copy_page, sift_f1c_read_locked_try, sift_f1c_recovery_in_progress,
    sift_f1c_ref_span_try, sift_f1c_unlock_release_buf,
};
use crate::f1::store::store::rel_name;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicI32, Ordering};
use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::pg::INVALID_BUFFER;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::wire::{
    SIFT_CHAIN_LEAF_CAP, SIFT_CHAIN_ROOT_CAP, SIFT_DIR_FLAT_MAX, SIFT_DIR_WIDE_MAX, SiftPageType,
};
use sift_host::SiftError;

use crate::f1::common::corrupt_index_err;
use crate::f1::common::pg_alloc_u8 as pg_alloc;
use crate::f1::common::pg_free;
use crate::f1::consts::SIFT_BLCKSZ;
use crate::f1::consts::SIFT_PAGE_DATA_OFFSET;
use crate::f1::consts::SIFT_PAGE_SPECIAL_SIZE;
use crate::f1::store::dirchain_memo::{memo_find_clone, memo_find_ptrs, memo_keep};
use crate::f1::store::types::CSiftChainRef;
use crate::f1::store::types::CSiftDirChain;
use crate::f1::store::types::CSiftDirInner;
use crate::f1::store::types::CSiftSegEntry;
use crate::ffi_guard;
use sift_abi::format::SIFT_BOUND_BYTES;

const SIFT_CHAIN_LEVELS_MAX: u32 = 2;
use crate::abi::consts::BUFFER_LOCK_SHARE;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_dir_flat_max: AtomicI32 = AtomicI32::new(0);

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_dir_leaf_max: AtomicI32 = AtomicI32::new(0);

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_dir_root_max: AtomicI32 = AtomicI32::new(0);

#[inline]
pub(crate) fn leaf_cap() -> u32 {
    #[cfg(feature = "testing")]
    {
        let v = sift_test_dir_leaf_max.load(Ordering::Relaxed);
        if v > 0 {
            return (SIFT_CHAIN_LEAF_CAP as u32).min(v as u32);
        }
    }
    SIFT_CHAIN_LEAF_CAP as u32
}

#[inline]
pub(crate) fn root_cap() -> u32 {
    #[cfg(feature = "testing")]
    {
        let v = sift_test_dir_root_max.load(Ordering::Relaxed);
        if v > 0 {
            return (SIFT_CHAIN_ROOT_CAP as u32).min(v as u32);
        }
    }
    SIFT_CHAIN_ROOT_CAP as u32
}

#[inline]
pub(crate) fn flat_max() -> i32 {
    #[cfg(feature = "testing")]
    {
        let v = sift_test_dir_flat_max.load(Ordering::Relaxed);
        if v > 0 {
            return (SIFT_DIR_FLAT_MAX as i32).min(v);
        }
    }
    SIFT_DIR_FLAT_MAX as i32
}

/// Direct C export: `sift_dirchain_leaf_cap`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_dirchain_leaf_cap() -> u32 {
    leaf_cap()
}

/// Direct C export: `sift_dir_flat_max`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_dir_flat_max() -> i32 {
    flat_max()
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDirEntries {
    pub segs: *const CSiftSegEntry,
    pub nsegs: i32,
    pub _pad0: i32,
    pub blocks: *const u32,
    pub nblocks: i32,
    pub kept: bool,
    pub _pad1: [u8; 3],
}

fn page_layout_ok(page: &[u8; SIFT_BLCKSZ]) -> bool {
    let pd_lower = usize::from(u16_at(page, 12));
    let pd_upper = usize::from(u16_at(page, 14));
    let pd_special = usize::from(u16_at(page, 16));
    pd_special == SIFT_BLCKSZ - SIFT_PAGE_SPECIAL_SIZE
        && pd_lower >= SIFT_PAGE_DATA_OFFSET
        && pd_lower <= pd_upper
        && pd_upper <= pd_special
}

fn page_used(page: &[u8; SIFT_BLCKSZ]) -> u32 {
    u32::from(u16_at(page, 12)).saturating_sub(SIFT_PAGE_DATA_OFFSET as u32)
}

fn check_chain_page(
    index: *mut c_void,
    blk: u32,
    page: &[u8; SIFT_BLCKSZ],
    ptype: SiftPageType,
    generation: u64,
) -> Result<(), SiftError> {
    if !page_layout_ok(page) {
        return Err(corrupt_index_err(
            format!("sift index \"{}\" is corrupted", rel_name(index)),
            format!("Block {blk} of the directory chain has an invalid page layout."),
        ));
    }
    let sp = &page[SIFT_BLCKSZ - SIFT_PAGE_SPECIAL_SIZE..];
    let f_type = u16_at(sp, 0);
    let f_flags = u16_at(sp, 2);
    let f_part = u32_at(sp, 4);
    let f_gen = u64_at(sp, 8);
    if f_type == ptype as u16 && f_gen == generation && f_flags == 0 && f_part == 0 {
        return Ok(());
    }
    // SAFETY: queries `RecoveryInProgress()`.
    if unsafe { sift_f1c_recovery_in_progress() } {
        return Err(SiftError::Serialization {
            msg: "sift directory recycled during scan, retry".to_owned(),
        });
    }
    Err(corrupt_index_err(
        format!("sift index \"{}\" is corrupted", rel_name(index)),
        format!(
            "Block {blk} of the directory chain: expected page type {} version {generation}, found type {f_type} version {f_gen}.",
            ptype as u16
        ),
    ))
}

fn read_chain_page(
    index: *mut c_void,
    blk: u32,
    ptype: SiftPageType,
    generation: u64,
    page: &mut [u8; SIFT_BLCKSZ],
) -> Result<(), SiftError> {
    let mut buf = INVALID_BUFFER;
    crate::guard::host_try(|eb| {
        // SAFETY: reads and share-locks `blk` under SIFT_HOST_TRY.
        unsafe { sift_f1c_read_locked_try(index, blk, BUFFER_LOCK_SHARE, &mut buf, eb) }
    })?;
    // SAFETY: copies 8 KiB page while share lock is held, then immediately releases lock.
    unsafe {
        sift_f1c_buf_copy_page(buf, page.as_mut_ptr());
        sift_f1c_unlock_release_buf(buf);
    }
    check_chain_page(index, blk, page, ptype, generation)
}

#[inline]
fn root_used(nrefs: u32) -> u32 {
    16 + nrefs * (size_of::<CSiftChainRef>() as u32)
}

#[inline]
fn leaf_used(n: u32) -> u32 {
    8 + n * (size_of::<CSiftSegEntry>() as u32)
}

fn check_refs(
    index: *mut c_void,
    nrefs: u32,
    nsegs: u32,
    rlevel: u32,
    used: u32,
    level: u32,
    blk: u32,
    empty_ok: bool,
) -> Result<(), SiftError> {
    if rlevel != level
        || (nrefs == 0 && !empty_ok)
        || nrefs > root_cap()
        || nsegs > SIFT_DIR_WIDE_MAX as u32
        || used != root_used(nrefs)
    {
        return Err(corrupt_index_err(
            format!("sift index \"{}\" is corrupted", rel_name(index)),
            format!(
                "Directory page {blk} is of level {rlevel} and holds {nrefs} references and {nsegs} entries in {used} bytes, this build reads level {level}."
            ),
        ));
    }
    Ok(())
}

#[inline]
fn bound_is_zero(lo: &[u8; SIFT_BOUND_BYTES]) -> bool {
    lo.iter().all(|&b| b == 0)
}

fn read_refs_from_page(page: &[u8; SIFT_BLCKSZ], nrefs: u32) -> Vec<CSiftChainRef> {
    let mut out = Vec::with_capacity(nrefs as usize);
    let base = SIFT_PAGE_DATA_OFFSET + 16;
    for i in 0..nrefs as usize {
        let off = base + i * size_of::<CSiftChainRef>();
        // SAFETY: `page` is 8 KiB and `check_refs` validated `nrefs` fits within `SIFT_PAGE_PAYLOAD`.
        let r = unsafe { ptr::read_unaligned(page.as_ptr().add(off).cast::<CSiftChainRef>()) };
        out.push(r);
    }
    out
}

fn read_segs_from_leaf(page: &[u8; SIFT_BLCKSZ], at: u16, n: u16, dst: &mut Vec<CSiftSegEntry>) {
    let base = SIFT_PAGE_DATA_OFFSET + 8 + (at as usize) * size_of::<CSiftSegEntry>();
    for i in 0..n as usize {
        let off = base + i * size_of::<CSiftSegEntry>();
        // SAFETY: caller validated `at + n <= leaf.n` and `leaf_used(leaf.n)` fits in page.
        let s = unsafe { ptr::read_unaligned(page.as_ptr().add(off).cast::<CSiftSegEntry>()) };
        dst.push(s);
    }
}

struct ReadChainResult {
    segs: Vec<CSiftSegEntry>,
    nall: u32,
    inner: Vec<CSiftDirInner>,
    leaf: Vec<CSiftChainRef>,
    blocks: Vec<u32>,
}

fn chain_read_rs(
    index: *mut c_void,
    root: u32,
    version: u64,
    keys: *const c_void,
) -> Result<ReadChainResult, SiftError> {
    let mut page = [0u8; SIFT_BLCKSZ];
    read_chain_page(index, root, SiftPageType::DirRoot, version, &mut page)?;
    let data = &page[SIFT_PAGE_DATA_OFFSET..];
    let ntop = u32_at(data, 0);
    let nsegs = u32_at(data, 4);
    let level = u32_at(data, 8);
    if !(1..=SIFT_CHAIN_LEVELS_MAX).contains(&level) {
        return Err(corrupt_index_err(
            format!("sift index \"{}\" is corrupted", rel_name(index)),
            format!(
                "Directory root {root} is of level {level}, this build reads up to level {SIFT_CHAIN_LEVELS_MAX}."
            ),
        ));
    }
    check_refs(
        index,
        ntop,
        nsegs,
        level,
        page_used(&page),
        level,
        root,
        level == 1,
    )?;
    let top = read_refs_from_page(&page, ntop);
    let mut blocks = vec![root];
    let mut inner_list = Vec::with_capacity(if level > 1 { ntop as usize } else { 0 });

    let z = if level > 1 {
        top.iter().take_while(|r| bound_is_zero(&r.lo)).count() as u32
    } else {
        0
    };
    let mut pages_from = 0u32;
    let mut pages_to = ntop;
    if !keys.is_null() && level > 1 && ntop > z {
        crate::guard::host_try(|eb| {
            // SAFETY: computes range span over `top[z..]` under SIFT_HOST_TRY.
            unsafe {
                sift_f1c_ref_span_try(
                    index,
                    top.as_ptr().add(z as usize),
                    ntop - z,
                    keys,
                    &mut pages_from,
                    &mut pages_to,
                    eb,
                )
            }
        })?;
        pages_from += z;
        pages_to += z;
    }

    let refs_cap = if level == 1 {
        ntop
    } else {
        nsegs.min(ntop.saturating_mul(root_cap())).max(1)
    };
    let mut refs = if level == 1 {
        top.clone()
    } else {
        Vec::with_capacity(refs_cap as usize)
    };

    if level > 1 {
        let sum: u64 = top.iter().map(|r| u64::from(r.n)).sum();
        if sum != u64::from(nsegs) {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!(
                    "Directory root {root} says {nsegs} entries, its interior pages hold {sum}."
                ),
            ));
        }
        for (t, inner) in top.iter().enumerate() {
            let t32 = t as u32;
            if t32 >= z && (t32 < pages_from || t32 >= pages_to) {
                continue;
            }
            if inner.lineage != 0 {
                return Err(corrupt_index_err(
                    format!("sift index \"{}\" is corrupted", rel_name(index)),
                    format!(
                        "Directory interior reference {t32} of root {root} has the lineage {}.",
                        inner.lineage
                    ),
                ));
            }
            read_chain_page(
                index,
                inner.blk,
                SiftPageType::DirRoot,
                inner.generation,
                &mut page,
            )?;
            let idata = &page[SIFT_PAGE_DATA_OFFSET..];
            let ir_nrefs = u32_at(idata, 0);
            let ir_nsegs = u32_at(idata, 4);
            let ir_level = u32_at(idata, 8);
            check_refs(
                index,
                ir_nrefs,
                ir_nsegs,
                ir_level,
                page_used(&page),
                1,
                inner.blk,
                false,
            )?;
            let ir_refs = read_refs_from_page(&page, ir_nrefs);
            if ir_nsegs != u32::from(inner.n) || ir_refs[0].lo != inner.lo {
                return Err(corrupt_index_err(
                    format!("sift index \"{}\" is corrupted", rel_name(index)),
                    format!(
                        "Directory interior page {} holds {ir_nsegs} entries from another bound, its root says {}.",
                        inner.blk, inner.n
                    ),
                ));
            }
            for (i, r) in ir_refs.iter().enumerate() {
                if r.n == 0 {
                    return Err(corrupt_index_err(
                        format!("sift index \"{}\" is corrupted", rel_name(index)),
                        format!(
                            "Directory interior page {} has an empty reference {i}.",
                            inner.blk
                        ),
                    ));
                }
            }
            let below: u64 = ir_refs.iter().map(|r| u64::from(r.n)).sum();
            if below != u64::from(inner.n) {
                return Err(corrupt_index_err(
                    format!("sift index \"{}\" is corrupted", rel_name(index)),
                    format!(
                        "Directory interior page {} says {} entries, its leaves hold {below}.",
                        inner.blk, inner.n
                    ),
                ));
            }
            if (refs.len() as u32) + ir_nrefs > refs_cap {
                return Err(corrupt_index_err(
                    format!("sift index \"{}\" is corrupted", rel_name(index)),
                    format!(
                        "Directory interior page {} adds {ir_nrefs} references past the {refs_cap} its root allows.",
                        inner.blk
                    ),
                ));
            }
            let leaf0 = refs.len() as u32;
            refs.extend_from_slice(&ir_refs);
            inner_list.push(CSiftDirInner {
                r: *inner,
                leaf0,
                _pad: 0,
            });
            blocks.push(inner.blk);
        }
    }

    let nrefs = refs.len() as u32;
    let k0 = refs.iter().take_while(|r| r.lineage == 0).count() as u32;
    let mut from = 0u32;
    let mut to = nrefs - k0;
    if !keys.is_null() && nrefs > k0 {
        crate::guard::host_try(|eb| {
            // SAFETY: computes leaf range span under SIFT_HOST_TRY.
            unsafe {
                sift_f1c_ref_span_try(
                    index,
                    refs.as_ptr().add(k0 as usize),
                    nrefs - k0,
                    keys,
                    &mut from,
                    &mut to,
                    eb,
                )
            }
        })?;
    }

    let mut segs = Vec::with_capacity(nsegs as usize);
    let mut leaves = Vec::with_capacity(refs.len());
    let mut in_partitions = false;
    let mut cur_leaf_blk = INVALID_BLOCK_NUMBER;
    let mut cur_leaf_n = 0u32;
    let mut leaf_end = 0u32;
    let mut leaf_page = [0u8; SIFT_BLCKSZ];

    for (i, r) in refs.iter().enumerate() {
        let i32_idx = i as u32;
        if i32_idx >= k0 && (i32_idx - k0 < from || i32_idx - k0 >= to) {
            continue;
        }
        if r.n == 0
            || usize::from(r.n) > SIFT_CHAIN_LEAF_CAP
            || (segs.len() as u32) + u32::from(r.n) > nsegs
        {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!(
                    "Directory reference {} of root {root} holds {} of the {nsegs} entries.",
                    leaves.len(),
                    r.n
                ),
            ));
        }
        let order_bad = if r.lineage == 0 {
            in_partitions || !bound_is_zero(&r.lo)
        } else {
            !leaves.is_empty()
                && in_partitions
                && leaves.last().is_some_and(|p: &CSiftChainRef| p.lo > r.lo)
        };
        if order_bad {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!(
                    "Directory reference {} of root {root} breaks the order of its partitions (lineage {}).",
                    leaves.len(),
                    r.lineage
                ),
            ));
        }
        in_partitions |= r.lineage != 0;
        if cur_leaf_blk != r.blk {
            read_chain_page(
                index,
                r.blk,
                SiftPageType::DirLeaf,
                r.generation,
                &mut leaf_page,
            )?;
            cur_leaf_blk = r.blk;
            cur_leaf_n = u32_at(&leaf_page[SIFT_PAGE_DATA_OFFSET..], 0);
            let used = page_used(&leaf_page);
            if used != leaf_used(cur_leaf_n) {
                return Err(corrupt_index_err(
                    format!("sift index \"{}\" is corrupted", rel_name(index)),
                    format!(
                        "Directory leaf {} holds {cur_leaf_n} entries in {used} bytes.",
                        r.blk
                    ),
                ));
            }
            blocks.push(r.blk);
            leaf_end = if keys.is_null() { 0 } else { u32::from(r.at) };
        }
        let bad_at = if keys.is_null() {
            u32::from(r.at) != leaf_end
        } else {
            u32::from(r.at) < leaf_end
        };
        if bad_at || u32::from(r.at) + u32::from(r.n) > cur_leaf_n {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!(
                    "Directory leaf {} of root {root} holds {cur_leaf_n} entries, a reference takes {} from {}.",
                    r.blk, r.n, r.at
                ),
            ));
        }
        read_segs_from_leaf(&leaf_page, r.at, r.n, &mut segs);
        leaf_end = u32::from(r.at) + u32::from(r.n);
        leaves.push(*r);
        if keys.is_null()
            && (i + 1 == refs.len() || refs[i + 1].blk != r.blk)
            && leaf_end != cur_leaf_n
        {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!(
                    "Directory leaf {} holds {cur_leaf_n} entries, its references take {leaf_end}.",
                    r.blk
                ),
            ));
        }
    }

    // Check unique non-zero lineages.
    let mut ids: Vec<u64> = leaves
        .iter()
        .filter(|r| r.lineage != 0)
        .map(|r| r.lineage)
        .collect();
    ids.sort_unstable();
    for w in ids.windows(2) {
        if w[0] == w[1] {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!("Directory root {root} lists the partition {} twice.", w[0]),
            ));
        }
    }
    if keys.is_null() && segs.len() as u32 != nsegs {
        return Err(corrupt_index_err(
            format!("sift index \"{}\" is corrupted", rel_name(index)),
            format!(
                "Directory root {root} says {nsegs} entries, its leaves hold {}.",
                segs.len()
            ),
        ));
    }

    Ok(ReadChainResult {
        segs,
        nall: nsegs,
        inner: inner_list,
        leaf: leaves,
        blocks,
    })
}

fn fill_c_chain_outputs(
    root: u32,
    room: i32,
    segs_slice: &[CSiftSegEntry],
    nall: u32,
    inner_slice: &[CSiftDirInner],
    leaf_slice: &[CSiftChainRef],
    blocks_slice: &[u32],
    segs_out: *mut *mut CSiftSegEntry,
    chain_out: *mut CSiftDirChain,
) -> Result<i32, SiftError> {
    fn alloc_copy_t<T: Copy>(src: &[T], cap: usize) -> Result<*mut T, SiftError> {
        // SAFETY: allocates output array in CurrentMemoryContext.
        let p =
            unsafe { pg_alloc(ptr::null_mut(), cap.max(1) * size_of::<T>(), false) }?.cast::<T>();
        if !src.is_empty() {
            // SAFETY: `p` has room for `src.len()` elements.
            unsafe { ptr::copy_nonoverlapping(src.as_ptr(), p, src.len()) };
        }
        Ok(p)
    }
    let n = segs_slice.len();
    let segs_p = alloc_copy_t(segs_slice, n + room.max(0) as usize)?;
    let inner_p = alloc_copy_t(inner_slice, inner_slice.len())?;
    let leaf_p = alloc_copy_t(leaf_slice, leaf_slice.len())?;
    let blocks_p = alloc_copy_t(blocks_slice, blocks_slice.len())?;

    // SAFETY: writes freshly allocated output pointers into caller structs.
    unsafe {
        *segs_out = segs_p;
        *chain_out = CSiftDirChain {
            root,
            nall,
            ninner: inner_slice.len() as u32,
            _pad0: 0,
            inner: inner_p,
            nleaves: leaf_slice.len() as u32,
            _pad1: 0,
            leaf: leaf_p,
            blocks: blocks_p,
            nblocks: blocks_slice.len() as i32,
            maxblocks: blocks_slice.len().max(1) as i32,
        };
    }
    Ok(n as i32)
}

/// Direct C export: `sift_dirchain_entries_release`.
///
/// # Safety
/// `e` must point to a valid `CSiftDirEntries`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dirchain_entries_release(e: *mut CSiftDirEntries) {
    // SAFETY: `e` is valid.
    let ent = unsafe { &*e };
    if !ent.kept {
        // SAFETY: frees non-memoized PG-allocated arrays.
        unsafe {
            pg_free(ent.segs.cast_mut().cast::<c_void>());
            pg_free(ent.blocks.cast_mut().cast::<c_void>());
        }
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_dirchain_entries`.
pub(crate) unsafe fn sift_rs_f1_dirchain_entries(
    index: *mut c_void,
    root: u32,
    version: u64,
    out: *mut CSiftDirEntries,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if let Some((segs, nsegs, blocks, nblocks)) = memo_find_ptrs(index, root, version) {
            // SAFETY: `out` is writable.
            unsafe {
                *out = CSiftDirEntries {
                    segs,
                    nsegs,
                    _pad0: 0,
                    blocks,
                    nblocks,
                    kept: true,
                    _pad1: [0; 3],
                };
            }
            return Ok(());
        }
        let r = chain_read_rs(index, root, version, ptr::null())?;
        let kept = memo_keep(
            index,
            root,
            version,
            r.segs.clone(),
            r.nall,
            r.inner,
            r.leaf,
            r.blocks.clone(),
        );
        if kept && let Some((segs, nsegs, blocks, nblocks)) = memo_find_ptrs(index, root, version) {
            // SAFETY: `out` is writable.
            unsafe {
                *out = CSiftDirEntries {
                    segs,
                    nsegs,
                    _pad0: 0,
                    blocks,
                    nblocks,
                    kept: true,
                    _pad1: [0; 3],
                };
            }
            return Ok(());
        }
        let n = r.segs.len();
        let nb = r.blocks.len();
        // SAFETY: allocates uncached arrays in CurrentMemoryContext.
        let segs_p = unsafe {
            pg_alloc(
                ptr::null_mut(),
                n.max(1) * size_of::<CSiftSegEntry>(),
                false,
            )
        }?
        .cast::<CSiftSegEntry>();
        // SAFETY: allocates uncached block array.
        let blks_p = unsafe { pg_alloc(ptr::null_mut(), nb.max(1) * size_of::<u32>(), false) }?
            .cast::<u32>();
        // SAFETY: copies into PG buffers and writes output struct.
        unsafe {
            if n > 0 {
                ptr::copy_nonoverlapping(r.segs.as_ptr(), segs_p, n);
            }
            if nb > 0 {
                ptr::copy_nonoverlapping(r.blocks.as_ptr(), blks_p, nb);
            }
            *out = CSiftDirEntries {
                segs: segs_p,
                nsegs: n as i32,
                _pad0: 0,
                blocks: blks_p,
                nblocks: nb as i32,
                kept: false,
                _pad1: [0; 3],
            };
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_dirchain_load`.
pub(crate) unsafe fn sift_rs_f1_dirchain_load(
    index: *mut c_void,
    root: u32,
    version: u64,
    segs_out: *mut *mut CSiftSegEntry,
    chain_out: *mut CSiftDirChain,
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cached = memo_find_clone(index, root, version);
        let (segs, nall, inner, leaf, blocks) = if let Some(s) = cached {
            s
        } else {
            let r = chain_read_rs(index, root, version, ptr::null())?;
            let _ = memo_keep(
                index,
                root,
                version,
                r.segs.clone(),
                r.nall,
                r.inner.clone(),
                r.leaf.clone(),
                r.blocks.clone(),
            );
            (r.segs, r.nall, r.inner, r.leaf, r.blocks)
        };
        let n = fill_c_chain_outputs(
            root, 0, &segs, nall, &inner, &leaf, &blocks, segs_out, chain_out,
        )?;
        // SAFETY: `n_out` is writable.
        unsafe { *n_out = n };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_dirchain_read` and `sift_dirchain_read_range`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_dirchain_read(
    index: *mut c_void,
    root: u32,
    version: u64,
    room: i32,
    keys: *const c_void,
    segs_out: *mut *mut CSiftSegEntry,
    chain_out: *mut CSiftDirChain,
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let r = chain_read_rs(index, root, version, keys)?;
        let n = fill_c_chain_outputs(
            root, room, &r.segs, r.nall, &r.inner, &r.leaf, &r.blocks, segs_out, chain_out,
        )?;
        // SAFETY: `n_out` is writable.
        unsafe { *n_out = n };
        Ok(())
    })
}
