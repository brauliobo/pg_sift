use crate::abi::consts::BUFFER_LOCK_SHARE;
use crate::common::{corrupt_index_err, pg_alloc_u8 as pg_alloc};
use crate::consts::{SIFT_BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use crate::store::dirchain_memo::{memo_keep, memo_lookup};
use crate::store::shims::{
    sift_f1c_buf_copy_page, sift_f1c_read_locked_try, sift_f1c_recovery_in_progress, sift_f1c_ref_span_try,
    sift_f1c_unlock_release_buf,
};
use crate::store::store::rel_name;
use crate::store::types::{CSiftDirChain, CSiftSegEntry};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicI32, Ordering};
use sift_abi::HostRel;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::range::SiftKeyRange;
use sift_f1_store::dir_substrate::wire::{SIFT_CHAIN_LEAF_CAP, SIFT_CHAIN_ROOT_CAP, SIFT_DIR_FLAT_MAX, SiftPageType};
use sift_f1_store::dirchain::{Chain, ChainPages, ChainRef, read_chain};
use sift_host::SiftError;
use sift_page::page::{SiftPageOpaque, page_layout_ok, page_used};
use std::rc::Rc;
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
fn check_chain_page(
    index: &HostRel,
    blk: u32,
    page: &[u8; SIFT_BLCKSZ],
    ptype: SiftPageType,
    generation: u64,
) -> Result<(), SiftError> {
    if !page_layout_ok(page) {
        return Err(chain_corrupt(index, format!("Block {blk} of the directory chain has an invalid page layout.")));
    }
    let SiftPageOpaque { page_type: f_type, flags: f_flags, part_id: f_part, generation: f_gen } =
        SiftPageOpaque::decode(page);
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
struct DirChainPages<'a>(&'a HostRel);
impl ChainPages for DirChainPages<'_> {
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
        Ok(page_used(&page))
    }
    fn corrupt(&self, detail: String) -> SiftError {
        chain_corrupt(self.0, detail)
    }
}
fn chain_corrupt(index: &HostRel, detail: String) -> SiftError {
    corrupt_index_err(format!("sift index \"{}\" is corrupted", rel_name(index)), detail)
}
pub fn read_directory_chain(
    index: &HostRel,
    root: u32,
    version: u64,
    keys: Option<&SiftKeyRange>,
) -> Result<Chain, SiftError> {
    let Some(keys) = keys else { return read_chain(&mut DirChainPages(index), root, version, root_cap(), None) };
    let span = |refs: &[ChainRef]| {
        let (from, to) = sift_f1c_ref_span_try(index, refs, keys)?;
        Ok(from as usize..to as usize)
    };
    read_chain(&mut DirChainPages(index), root, version, root_cap(), Some(&span))
}
pub(crate) fn load_directory_chain(index: &HostRel, root: u32, version: u64) -> Result<Rc<Chain>, SiftError> {
    if let Some(chain) = memo_lookup(index, root, version) {
        return Ok(chain);
    }
    let chain = Rc::new(read_directory_chain(index, root, version, None)?);
    memo_keep(index, root, version, Rc::clone(&chain))?;
    Ok(chain)
}
pub(crate) fn fill_c_chain_outputs(
    root: u32,
    room: i32,
    chain: &Chain,
) -> Result<(*mut CSiftSegEntry, CSiftDirChain, i32), SiftError> {
    fn alloc_copy_t<T: Copy>(src: &[T], cap: usize) -> Result<*mut T, SiftError> {
        unsafe {
            let p = (pg_alloc(ptr::null_mut(), cap.max(1) * size_of::<T>(), false))?.cast::<T>();
            sift_pg_base::guard::write_slice(p, src.as_ref());
            Ok(p)
        }
    }
    let n = chain.segs.len();
    let segs = alloc_copy_t(&chain.segs, n + room.max(0) as usize)?;
    let out = CSiftDirChain {
        root,
        nall: chain.nall,
        ninner: chain.inner.len() as u32,
        _pad0: 0,
        inner: alloc_copy_t(&chain.inner, chain.inner.len())?,
        nleaves: chain.leaves.len() as u32,
        _pad1: 0,
        leaf: alloc_copy_t(&chain.leaves, chain.leaves.len())?,
        blocks: alloc_copy_t(&chain.blocks, chain.blocks.len())?,
        nblocks: chain.blocks.len() as i32,
        maxblocks: chain.blocks.len().max(1) as i32,
    };
    Ok((segs, out, n as i32))
}
