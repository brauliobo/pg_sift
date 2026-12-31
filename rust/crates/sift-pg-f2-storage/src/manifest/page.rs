//! Typed views of the allocator records on a page.

use crate::f2::manifest::pg_io::sift_f2_pg_phase_visit;
use crate::f2::manifest::{CSiftFsmPageHdr, CSiftFsmSlabTableHdr};
use core::mem::{align_of, size_of};
use core::ops::{Deref, DerefMut};
use sift_f2_fsm::ops::{init_list_page_buf, seal_chain_page_buf, seal_root_page_buf};
use sift_f2_fsm::quarantine::summarize_queue_extents;
use sift_f2_fsm::slab::slab_init;
use sift_f2_fsm::wire::{
    SIFT_FSM_CHAIN_SLABS, SIFT_FSM_PAGE_CAP, SIFT_FSM_ROOT_SLABS, SIFT_FSM_ROOT_SLABS_V3, SIFT_FSM_ROOT_V2_OFF,
    SIFT_FSM_SLABS_OFF, SIFT_FSM_STAMP_OFF, SIFT_FSM_STRUCT_FENCE_OFF, SIFT_FSM_STRUCT_OFF, SIFT_FSM_VERSION,
    SiftFsmExtent, SiftFsmMetaPageData, SiftFsmRootV2, SiftFsmSlab, SiftFsmStructFence, SiftFsmStructQueue,
    SiftQueueDirectory,
};
use sift_f2_fsm::wire::{SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_PAGE_DIRECTORY};
use sift_f2_manifest::journal::{SIFT_KJ_HEADER_SIZE, SiftKeyJrnlHeader};
use sift_f2_manifest::meta::meta_seal_buf;
use sift_f2_manifest::wire::{SiftColMetaPageData, SiftOwnerRoot};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD, page_seal};
use sift_host::{BlockNo, SiftError};

const PAGE_ALIGN: usize = 8;

/// A page as PostgreSQL keeps it: aligned for every record stored on it.
#[repr(C, align(8))]
#[derive(Clone, Debug)]
pub struct Page([u8; BLCKSZ]);

const _: () = assert!(align_of::<Page>() == PAGE_ALIGN && size_of::<Page>() == BLCKSZ);

impl Deref for Page {
    type Target = [u8; BLCKSZ];

    fn deref(&self) -> &[u8; BLCKSZ] {
        &self.0
    }
}

impl DerefMut for Page {
    fn deref_mut(&mut self) -> &mut [u8; BLCKSZ] {
        &mut self.0
    }
}

/// A record that lies on a page as it lies in memory.
///
/// # Safety
/// The type holds only integers and arrays of them, without padding.
unsafe trait PageRecord: Sized {}

macro_rules! page_records {
    ($($ty:ty: $size:expr),* $(,)?) => {
        $(
            // SAFETY: the record holds only integers, and its size is the sum of their sizes.
            unsafe impl PageRecord for $ty {}
            const _: () = assert!(size_of::<$ty>() == $size && align_of::<$ty>() <= PAGE_ALIGN);
        )*
    };
}

page_records! {
    u64: 8,
    SiftFsmMetaPageData: SIFT_FSM_SLABS_OFF,
    SiftFsmRootV2: SIFT_FSM_STAMP_OFF - SIFT_FSM_ROOT_V2_OFF,
    SiftFsmStructQueue: SIFT_FSM_ROOT_V2_OFF - SIFT_FSM_STRUCT_OFF,
    SiftFsmStructFence: SIFT_FSM_STRUCT_OFF - SIFT_FSM_STRUCT_FENCE_OFF,
    CSiftFsmPageHdr: 24,
    CSiftFsmSlabTableHdr: 8,
    SiftFsmSlab: 40,
    SiftFsmExtent: 16,
    SiftQueueDirectory: 40,
    SiftColMetaPageData: 432,
    SiftOwnerRoot: 16,
    SiftKeyJrnlHeader: SIFT_KJ_HEADER_SIZE,
}

/// Where `N` records of one type start on a page.
struct At<T, const N: usize>(usize, core::marker::PhantomData<T>);

impl<T: PageRecord, const N: usize> At<T, N> {
    const fn new(payload_off: usize) -> Self {
        let off = SIFT_PAGE_DATA_OFFSET + payload_off;
        assert!(off.is_multiple_of(align_of::<T>()) && off + N * size_of::<T>() <= BLCKSZ);
        Self(off, core::marker::PhantomData)
    }
}

const INDEX_META: At<SiftColMetaPageData, 1> = At::new(0);
const OWNER_ROOT: At<SiftOwnerRoot, 1> = At::new(size_of::<SiftColMetaPageData>());
const JOURNAL: At<SiftKeyJrnlHeader, 1> = At::new(0);
const ROOT_META: At<SiftFsmMetaPageData, 1> = At::new(0);
const ROOT_V2: At<SiftFsmRootV2, 1> = At::new(SIFT_FSM_ROOT_V2_OFF);
const STRUCTS: At<SiftFsmStructQueue, 1> = At::new(SIFT_FSM_STRUCT_OFF);
const FENCE: At<SiftFsmStructFence, 1> = At::new(SIFT_FSM_STRUCT_FENCE_OFF);
const STAMP: At<u64, 1> = At::new(SIFT_FSM_STAMP_OFF);
const LIST: At<CSiftFsmPageHdr, 1> = At::new(0);
const EXTENTS: At<SiftFsmExtent, SIFT_FSM_PAGE_CAP> = At::new(24);
const ROOT_TABLE: At<CSiftFsmSlabTableHdr, 1> = At::new(SIFT_FSM_SLABS_OFF);
const ROOT_SLABS: At<SiftFsmSlab, SIFT_FSM_ROOT_SLABS_V3> = At::new(SIFT_FSM_SLABS_OFF + 8);
const CHAIN_TABLE: At<CSiftFsmSlabTableHdr, 1> = At::new(16);
const CHAIN_SLABS: At<SiftFsmSlab, SIFT_FSM_CHAIN_SLABS> = At::new(24);

/// Which of the two pages with a slab table this is.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Table {
    Root,
    Chain,
}

impl Page {
    pub const fn zeroed() -> Self {
        Self([0; BLCKSZ])
    }

    fn get<T: PageRecord, const N: usize>(&self, at: &At<T, N>) -> &[T; N] {
        // SAFETY: `At` keeps the array inside the page and aligned, and every bit pattern is a `PageRecord`.
        unsafe { &*self.0.as_ptr().add(at.0).cast() }
    }

    fn get_mut<T: PageRecord, const N: usize>(&mut self, at: &At<T, N>) -> &mut [T; N] {
        // SAFETY: as for `get`; the array borrows the whole page.
        unsafe { &mut *self.0.as_mut_ptr().add(at.0).cast() }
    }

    pub fn lsn(&self) -> u64 {
        let half = |at: usize| u64::from(u32::from_ne_bytes([self[at], self[at + 1], self[at + 2], self[at + 3]]));
        (half(0) << 32) | half(4)
    }

    fn upper(&self) -> usize {
        usize::from(u16::from_ne_bytes([self[14], self[15]]))
    }

    fn set_used(&mut self, used: usize) {
        self[12..14].copy_from_slice(&((SIFT_PAGE_DATA_OFFSET + used) as u16).to_ne_bytes());
    }

    /// The metapage of the index.
    pub fn index_meta(&self) -> &SiftColMetaPageData {
        &self.get(&INDEX_META)[0]
    }

    /// Changes the metapage of the index and seals it.
    pub fn edit_index_meta(&mut self, change: impl FnOnce(&mut SiftColMetaPageData)) {
        change(self.index_meta_mut());
        self.seal_index_meta();
    }

    pub fn index_meta_mut(&mut self) -> &mut SiftColMetaPageData {
        &mut self.get_mut(&INDEX_META)[0]
    }

    /// The root of the directory of packed parts, behind the metapage.
    pub fn owner_root(&self) -> &SiftOwnerRoot {
        &self.get(&OWNER_ROOT)[0]
    }

    pub fn owner_root_mut(&mut self) -> &mut SiftOwnerRoot {
        &mut self.get_mut(&OWNER_ROOT)[0]
    }

    /// Seals the metapage of the index after a change.
    pub fn seal_index_meta(&mut self) {
        let size = usize::from(self.index_meta().common.struct_size);
        meta_seal_buf(self, size);
    }

    /// The header page of the key journal.
    pub fn journal(&self) -> &SiftKeyJrnlHeader {
        &self.get(&JOURNAL)[0]
    }

    pub fn journal_mut(&mut self) -> &mut SiftKeyJrnlHeader {
        &mut self.get_mut(&JOURNAL)[0]
    }

    pub fn meta(&self) -> &SiftFsmMetaPageData {
        &self.get(&ROOT_META)[0]
    }

    pub fn meta_mut(&mut self) -> &mut SiftFsmMetaPageData {
        &mut self.get_mut(&ROOT_META)[0]
    }

    pub fn v2(&self) -> &SiftFsmRootV2 {
        &self.get(&ROOT_V2)[0]
    }

    pub fn v2_mut(&mut self) -> &mut SiftFsmRootV2 {
        &mut self.get_mut(&ROOT_V2)[0]
    }

    pub fn structs(&self) -> &SiftFsmStructQueue {
        &self.get(&STRUCTS)[0]
    }

    pub fn structs_mut(&mut self) -> &mut SiftFsmStructQueue {
        &mut self.get_mut(&STRUCTS)[0]
    }

    pub fn fence(&self) -> &SiftFsmStructFence {
        &self.get(&FENCE)[0]
    }

    pub fn fence_mut(&mut self) -> &mut SiftFsmStructFence {
        &mut self.get_mut(&FENCE)[0]
    }

    pub fn list(&self) -> &CSiftFsmPageHdr {
        &self.get(&LIST)[0]
    }

    pub fn list_mut(&mut self) -> &mut CSiftFsmPageHdr {
        &mut self.get_mut(&LIST)[0]
    }

    /// The places of the extents in use. The queue of structures counts the ones it freed at the front in `pad`.
    fn extent_range(&self) -> Result<core::ops::Range<usize>, SiftError> {
        let list = self.list();
        let first = if list.size_class == SIFT_FSM_CLASS_STRUCT_Q { list.pad as usize } else { 0 };
        let end = first.saturating_add(list.nentries as usize);
        if end > SIFT_FSM_PAGE_CAP {
            return Err(SiftError::corrupt_index(format!("An allocator list page ends at extent {end}.")));
        }
        Ok(first..end)
    }

    pub fn extents(&self) -> Result<&[SiftFsmExtent], SiftError> {
        let range = self.extent_range()?;
        Ok(&self.get(&EXTENTS)[range])
    }

    pub fn extents_mut(&mut self) -> Result<&mut [SiftFsmExtent], SiftError> {
        let range = self.extent_range()?;
        Ok(&mut self.get_mut(&EXTENTS)[range])
    }

    pub fn set_extents(&mut self, extents: &[SiftFsmExtent]) -> Result<(), SiftError> {
        self.list_mut().nentries = extents.len() as u32;
        self.extents_mut()?.copy_from_slice(extents);
        Ok(())
    }

    pub fn init_list(&mut self, size_class: u16, flags: u16, next_blk: u32) {
        init_list_page_buf(self, size_class, flags, next_blk);
    }

    pub fn has_directory(&self) -> bool {
        self.list().flags & SIFT_FSM_PAGE_DIRECTORY != 0
    }

    fn directory_at(&self) -> Result<core::ops::Range<usize>, SiftError> {
        let off = SIFT_PAGE_DATA_OFFSET + size_of::<CSiftFsmPageHdr>();
        let off = off + self.list().nentries as usize * size_of::<SiftFsmExtent>();
        let end = off + size_of::<SiftQueueDirectory>();
        if end > BLCKSZ {
            return Err(SiftError::corrupt_index("A page of the release queue has no room for its directory."));
        }
        Ok(off..end)
    }

    /// The directory of the release queue, behind the extents.
    pub fn directory(&self) -> Result<SiftQueueDirectory, SiftError> {
        let bytes = &self[self.directory_at()?];
        // SAFETY: the slice has the size of the record, and every bit pattern is a `PageRecord`.
        Ok(unsafe { bytes.as_ptr().cast::<SiftQueueDirectory>().read_unaligned() })
    }

    pub fn set_directory(&mut self, directory: &SiftQueueDirectory) -> Result<(), SiftError> {
        let range = self.directory_at()?;
        // SAFETY: the slice has the size of the record, which has no padding.
        unsafe { self[range].as_mut_ptr().cast::<SiftQueueDirectory>().write_unaligned(*directory) };
        Ok(())
    }

    /// Notes the oldest transaction of a release queue page on the page.
    pub fn summarize_queue(&mut self) -> Result<(), SiftError> {
        let (pad, min_safexid) = summarize_queue_extents(self.extents()?);
        self.list_mut().pad = pad;
        if self.has_directory() {
            self.set_directory(&SiftQueueDirectory { min_safexid, ..self.directory()? })?;
        }
        Ok(())
    }

    pub fn seal_list(&mut self) -> Result<(), SiftError> {
        if self.list().size_class == SIFT_FSM_CLASS_QUEUE {
            sift_f2_pg_phase_visit(1);
            self.summarize_queue()?;
        }
        let directory = if self.has_directory() { size_of::<SiftQueueDirectory>() } else { 0 };
        let extents = self.extent_range()?.end * size_of::<SiftFsmExtent>();
        self.set_used(size_of::<CSiftFsmPageHdr>() + extents + directory);
        page_seal(self);
        Ok(())
    }

    pub fn seal_root(&mut self) {
        seal_root_page_buf(self);
    }

    pub fn seal_chain(&mut self) {
        seal_chain_page_buf(self);
    }

    /// Whether the root has its replay fence, in the place of the last slab of older roots.
    pub fn has_replay_fence(&self) -> bool {
        self.upper() == SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF
    }

    pub fn set_replay_fence(&mut self, fence: SiftFsmStructFence) {
        let upper = (SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF) as u16;
        self[14..16].copy_from_slice(&upper.to_ne_bytes());
        *self.fence_mut() = fence;
    }

    pub fn table(&self, table: Table) -> &CSiftFsmSlabTableHdr {
        match table {
            Table::Root => &self.get(&ROOT_TABLE)[0],
            Table::Chain => &self.get(&CHAIN_TABLE)[0],
        }
    }

    pub fn table_mut(&mut self, table: Table) -> &mut CSiftFsmSlabTableHdr {
        match table {
            Table::Root => &mut self.get_mut(&ROOT_TABLE)[0],
            Table::Chain => &mut self.get_mut(&CHAIN_TABLE)[0],
        }
    }

    /// The slabs of the table, with the unused places behind them.
    pub fn slab_places_mut(&mut self, table: Table) -> &mut [SiftFsmSlab] {
        match table {
            Table::Root => {
                let places = self.root_slab_places();
                &mut self.get_mut(&ROOT_SLABS)[..places]
            }
            Table::Chain => self.get_mut(&CHAIN_SLABS),
        }
    }

    pub fn slabs(&self, table: Table) -> Result<&[SiftFsmSlab], SiftError> {
        let held = self.table(table).nslabs;
        let places: &[SiftFsmSlab] = match table {
            Table::Root => &self.get(&ROOT_SLABS)[..self.root_slab_places()],
            Table::Chain => self.get(&CHAIN_SLABS),
        };
        places.get(..held as usize).ok_or_else(|| too_many_slabs(held))
    }

    /// Adds a slab of free pages in the order of the blocks. The slab that holds the chain page stays first.
    pub fn insert_slab(&mut self, table: Table, start: u32, nblocks: u32) -> Result<(), SiftError> {
        let slab = slab_init(BlockNo::new(start), nblocks)?;
        let held = self.slabs(table)?.len();
        let places = self.slab_places_mut(table);
        if held == places.len() {
            return Err(too_many_slabs(held as u32 + 1));
        }
        let mut at = held;
        while at > 1 && places[at - 1].start > start {
            at -= 1;
        }
        places.copy_within(at..held, at + 1);
        places[at] = slab;
        self.table_mut(table).nslabs += 1;
        Ok(())
    }

    fn root_slab_places(&self) -> usize {
        if self.has_replay_fence() { SIFT_FSM_ROOT_SLABS } else { SIFT_FSM_ROOT_SLABS_V3 }
    }

    /// Changes whenever the chain of slab pages does. Zero on a root of an older format, which has no stamp.
    pub fn chain_stamp(&self) -> u64 {
        let used = usize::from(u16::from_ne_bytes([self[12], self[13]])).saturating_sub(SIFT_PAGE_DATA_OFFSET);
        let stamped = self.meta().version == SIFT_FSM_VERSION || used == SIFT_PAGE_PAYLOAD;
        if stamped { self.get(&STAMP)[0] } else { 0 }
    }

    pub fn advance_chain_stamp(&mut self) {
        let stamp = &mut self.get_mut(&STAMP)[0];
        *stamp = stamp.wrapping_add(1);
    }
}

#[cold]
fn too_many_slabs(held: u32) -> SiftError {
    SiftError::corrupt_index(format!("The allocator root lists {held} metadata slabs, more than it holds."))
}
