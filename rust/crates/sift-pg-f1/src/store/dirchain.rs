use crate::abi::consts::BUFFER_LOCK_SHARE;
use crate::common::{corrupt_index_err, pg_alloc_u8 as pg_alloc, pg_free};
use crate::consts::{SIFT_BLCKSZ, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_SPECIAL_SIZE};
use crate::store::dirchain_memo::{memo_find_clone, memo_find_ptrs, memo_keep};
use crate::store::shims::{
    sift_f1c_buf_copy_page, sift_f1c_read_locked_try, sift_f1c_recovery_in_progress, sift_f1c_ref_span_try,
    sift_f1c_unlock_release_buf,
};
use crate::store::store::rel_name;
use crate::store::types::{CSiftDirChain, CSiftSegEntry};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicI32, Ordering};
use sift_abi::HostRel;
use sift_abi::bytes::{u16_at, u32_at, u64_at};
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_f1_store::dir_substrate::wire::{SIFT_CHAIN_LEAF_CAP, SIFT_CHAIN_ROOT_CAP, SIFT_DIR_FLAT_MAX, SiftPageType};
use sift_f1_store::dirchain::{Chain, ChainPages, ChainRef, DirInner, KeySpan, read_chain};
use sift_f1_store::live_audit::page_used;
use sift_host::SiftError;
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
pub fn leaf_cap() -> u32 {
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
pub fn flat_max() -> i32 {
    #[cfg(feature = "testing")]
    {
        let v = sift_test_dir_flat_max.load(Ordering::Relaxed);
        if v > 0 {
            return (SIFT_DIR_FLAT_MAX as i32).min(v);
        }
    }
    SIFT_DIR_FLAT_MAX as i32
}
pub use self::flat_max as sift_dir_flat_max;
pub use self::leaf_cap as sift_dirchain_leaf_cap;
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
fn check_chain_page(
    index: *mut HostRel,
    blk: u32,
    page: &[u8; SIFT_BLCKSZ],
    ptype: SiftPageType,
    generation: u64,
) -> Result<(), SiftError> {
    if !page_layout_ok(page) {
        return Err(chain_corrupt(index, format!("Block {blk} of the directory chain has an invalid page layout.")));
    }
    let sp = &page[SIFT_BLCKSZ - SIFT_PAGE_SPECIAL_SIZE..];
    let f_type = u16_at(sp, 0);
    let f_flags = u16_at(sp, 2);
    let f_part = u32_at(sp, 4);
    let f_gen = u64_at(sp, 8);
    if f_type == ptype as u16 && f_gen == generation && f_flags == 0 && f_part == 0 {
        return Ok(());
    }
    if sift_f1c_recovery_in_progress() {
        return Err(SiftError::new(sift_host::SiftErrorKind::Serialization {
            msg: "sift directory recycled during scan, retry".to_owned(),
        }));
    }
    Err(chain_corrupt(
        index,
        format!(
            "Block {blk} of the directory chain: expected page type {} version {generation}, found type {f_type} version {f_gen}.",
            ptype as u16
        ),
    ))
}
struct DirChainPages(*mut HostRel);
impl ChainPages for DirChainPages {
    fn page(
        &mut self,
        blk: u32,
        ptype: SiftPageType,
        generation: u64,
        dst: &mut [u8; SIFT_PAGE_PAYLOAD],
    ) -> Result<usize, SiftError> {
        let mut page = [0u8; SIFT_BLCKSZ];
        let buf = sift_f1c_read_locked_try(self.0, blk, BUFFER_LOCK_SHARE)?;
        sift_f1c_buf_copy_page(buf, &mut page);
        sift_f1c_unlock_release_buf(buf);
        check_chain_page(self.0, blk, &page, ptype, generation)?;
        dst.copy_from_slice(&page[SIFT_PAGE_DATA_OFFSET..][..SIFT_PAGE_PAYLOAD]);
        Ok(page_used(&page) as usize)
    }
    fn corrupt(&self, detail: String) -> SiftError {
        chain_corrupt(self.0, detail)
    }
}
fn chain_corrupt(index: *mut HostRel, detail: String) -> SiftError {
    corrupt_index_err(format!("sift index \"{}\" is corrupted", rel_name(index)), detail)
}
fn chain_read_rs(index: *mut HostRel, root: u32, version: u64, keys: Option<KeySpan<'_>>) -> Result<Chain, SiftError> {
    read_chain(&mut DirChainPages(index), root, version, root_cap(), keys)
}
#[allow(clippy::too_many_arguments)]
fn fill_c_chain_outputs(
    root: u32,
    room: i32,
    segs_slice: &[CSiftSegEntry],
    nall: u32,
    inner_slice: &[DirInner],
    leaf_slice: &[ChainRef],
    blocks_slice: &[u32],
    segs_out: *mut *mut CSiftSegEntry,
    chain_out: &mut CSiftDirChain,
) -> Result<i32, SiftError> {
    fn alloc_copy_t<T: Copy>(src: &[T], cap: usize) -> Result<*mut T, SiftError> {
        unsafe {
            let p = (pg_alloc(ptr::null_mut(), cap.max(1) * size_of::<T>(), false))?.cast::<T>();
            sift_pg_base::guard::write_slice(p, src.as_ref());
            Ok(p)
        }
    }
    let n = segs_slice.len();
    let segs_p = alloc_copy_t(segs_slice, n + room.max(0) as usize)?;
    let inner_p = alloc_copy_t(inner_slice, inner_slice.len())?;
    let leaf_p = alloc_copy_t(leaf_slice, leaf_slice.len())?;
    let blocks_p = alloc_copy_t(blocks_slice, blocks_slice.len())?;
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
pub unsafe fn sift_dirchain_entries_release(ent: &mut CSiftDirEntries) {
    if !ent.kept {
        unsafe {
            pg_free(ent.segs.cast_mut());
            pg_free(ent.blocks.cast_mut());
        }
    }
}
pub(crate) unsafe fn sift_rs_f1_dirchain_entries(
    index: *mut HostRel,
    root: u32,
    version: u64,
    out: *mut CSiftDirEntries,
) -> Result<(), SiftError> {
    unsafe {
        if let Some((segs, nsegs, blocks, nblocks)) = memo_find_ptrs(index, root, version) {
            *out = CSiftDirEntries { segs, nsegs, _pad0: 0, blocks, nblocks, kept: true, _pad1: [0; 3] };
            return Ok(());
        }
        let r = chain_read_rs(index, root, version, None)?;
        let kept = memo_keep(index, root, version, r.segs.clone(), r.nall, r.inner, r.leaves, r.blocks.clone());
        if kept && let Some((segs, nsegs, blocks, nblocks)) = memo_find_ptrs(index, root, version) {
            *out = CSiftDirEntries { segs, nsegs, _pad0: 0, blocks, nblocks, kept: true, _pad1: [0; 3] };
            return Ok(());
        }
        let (n, nb) = (r.segs.len(), r.blocks.len());
        let segs_p = pg_alloc(ptr::null_mut(), n.max(1) * size_of::<CSiftSegEntry>(), false)?.cast::<CSiftSegEntry>();
        let blks_p = pg_alloc(ptr::null_mut(), nb.max(1) * size_of::<u32>(), false)?.cast::<u32>();
        if n > 0 {
            sift_pg_base::guard::copy_opt(r.segs.as_ptr(), segs_p, n);
        }
        if nb > 0 {
            sift_pg_base::guard::copy_opt(r.blocks.as_ptr(), blks_p, nb);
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
        Ok(())
    }
}
pub(crate) fn sift_rs_f1_dirchain_load(
    index: *mut HostRel,
    root: u32,
    version: u64,
    segs_out: &mut *mut CSiftSegEntry,
    chain_out: &mut CSiftDirChain,
    n_out: &mut i32,
) -> Result<(), SiftError> {
    let cached = memo_find_clone(index, root, version);
    let (segs, nall, inner, leaf, blocks) = if let Some(s) = cached {
        s
    } else {
        let r = chain_read_rs(index, root, version, None)?;
        let _ = memo_keep(
            index,
            root,
            version,
            r.segs.clone(),
            r.nall,
            r.inner.clone(),
            r.leaves.clone(),
            r.blocks.clone(),
        );
        (r.segs, r.nall, r.inner, r.leaves, r.blocks)
    };
    let n = fill_c_chain_outputs(root, 0, &segs, nall, &inner, &leaf, &blocks, segs_out, &mut *(chain_out))?;
    *n_out = n;
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsF1DirchainReadArgs {
    pub index: *mut HostRel,
    pub root: u32,
    pub version: u64,
    pub room: i32,
    pub keys: *const c_void,
    pub segs_out: *mut *mut CSiftSegEntry,
    pub chain_out: *mut CSiftDirChain,
    pub n_out: *mut i32,
}
pub unsafe fn sift_rs_f1_dirchain_read(
    SiftRsF1DirchainReadArgs { index, root, version, room, keys, segs_out, chain_out, n_out }: SiftRsF1DirchainReadArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let span = |refs: &[ChainRef]| {
            let (from, to) = sift_f1c_ref_span_try(index, refs, refs.len() as u32, keys)?;
            Ok(from as usize..to as usize)
        };
        let keys: Option<KeySpan<'_>> = if keys.is_null() { None } else { Some(&span) };
        let r = chain_read_rs(index, root, version, keys)?;
        let n = fill_c_chain_outputs(
            root,
            room,
            &r.segs,
            r.nall,
            &r.inner,
            &r.leaves,
            &r.blocks,
            segs_out,
            &mut *(chain_out),
        )?;
        *n_out = n;
        Ok(())
    }
}
