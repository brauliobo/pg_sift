//! What a published part keeps for a unique index: its rows and the filter of its keys.

use crate::f2::storage::granule::part::part_ngranules;
use crate::f2::storage::granule::part::read_tids::sift_r3_part_read_tids;
use crate::f2::storage::granule::part::write_abi::SEC_UNIQUE_FILTER;
use crate::f2::storage::l0::uniq::bloom::Block;
use crate::f2::storage::l0::uniq::cache::has_room;
use crate::f2::storage::l0::uniq::row::KeyRows;
use crate::f2::storage::l0::uniq::{
    CItemPointerData, CUniqFilterHdr, SIFT_UNIQ_BLOOM_MAX_BYTES, SIFT_UNIQ_BLOOM_PROBES, SIFT_UNIQ_FILTER_MAGIC,
    SIFT_UNIQ_FILTER_VERSION,
};
use crate::f2::storage::part::base::api::sift_r3_part_read_section;
use crate::f2::storage::part::pin_scan::sift_rs_f2_scan_pin;
use crate::f2::storage::root::stor::gbuf::{sift_f2_pin_hold, sift_f2_pin_unhold};
use core::ptr::{self, NonNull};
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::{host_out, opt_slice};
use sift_pg_base::kept;
use sift_pg_base::pg::{McxtOps as _, McxtRef, PgBox, PgMemCtx, PgSlice, PgVec, guard};
use sift_pg_col::host::types::{CGranuleDesc, CSiftF2PartPin, CSiftPart};

const HEADER: usize = size_of::<CUniqFilterHdr>();

/// The filter that was written with a part.
pub(super) enum StoredFilter<'c> {
    /// The part has none, or one that this version cannot read.
    Missing,
    /// The cache has no room for it.
    NoRoom,
    Read(PgSlice<'c, Block>),
}

/// A part that stays in the cache of parts until this is dropped.
pub(super) struct PinnedKeyPart<'a> {
    index: &'a HostRel,
    pin: NonNull<CSiftF2PartPin>,
}

impl<'a> PinnedKeyPart<'a> {
    pub(super) fn new(index: &'a HostRel, part_id: u64, part: &CSiftPartDesc) -> Result<Self, SiftError> {
        // SAFETY: the index is open and the part belongs to it.
        let pin = host_out(ptr::null_mut(), |out, err| unsafe {
            let part = ptr::from_ref(part).cast();
            sift_rs_f2_scan_pin(index, part, part_id as u32, out, err)
        })?;
        // SAFETY: the pin is live until it is given back, and this call makes this value one of its holders.
        let pin = guard(|| unsafe { sift_f2_pin_hold(pin.cast()) })?;
        NonNull::new(pin.cast()).map(|pin| Self { index, pin }).ok_or_else(|| SiftError::invariant("a part has no pin"))
    }

    const fn part(&self) -> *const CSiftPart {
        // SAFETY: the pin is held.
        unsafe { self.pin.as_ref() }.part
    }

    fn granules(&self) -> &[CGranuleDesc] {
        // SAFETY: a pinned part has an entry for each granule.
        unsafe { opt_slice(self.pin.as_ref().gdir, part_ngranules(&*self.part().cast()) as usize) }
    }

    /// The rows of a granule, in memory of the current context.
    fn tids(&self, granule: usize) -> Result<PgSlice<'_, u64>, SiftError> {
        let rows = self.granules()[granule].nrows as usize;
        // SAFETY: the part is pinned and has this granule. The new array has an entry for each row.
        unsafe {
            let (index, dir) = (self.index.as_ptr(), self.pin.as_ref().gdir);
            let read =
                |out: &mut *mut u64, err| sift_r3_part_read_tids(index, self.part(), dir, granule as u32, out, err);
            let tids = host_out(ptr::null_mut(), |out, err| read(out, err))?;
            PgBox::from_raw(ptr::slice_from_raw_parts_mut(tids, rows))
                .ok_or_else(|| SiftError::invariant("a granule has no rows"))
        }
    }

    /// Gives `put` the fingerprint of the key of each row, until it has no room. Tells whether there was room.
    pub(super) fn fold(
        &self,
        rows: &KeyRows<'_>,
        put: &mut dyn FnMut(u64) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        // SAFETY: the current context outlives this call.
        let mut memory = PgMemCtx::growing(unsafe { McxtRef::from_raw(ptr::null_mut()) }, c"sift unique part keys")?;
        for granule in 0..self.granules().len() {
            let room = memory.mcxt().switch(|| {
                let tids = self.tids(granule)?;
                rows.fold(tids.iter().copied().map(CItemPointerData::from_u64), put)
            })?;
            if !room {
                return Ok(false);
            }
            memory.reset()?;
        }
        Ok(true)
    }

    pub(super) fn filter<'c>(&self, memory: McxtRef<'c>) -> Result<StoredFilter<'c>, SiftError> {
        let mut len = 0u64;
        // SAFETY: the part is pinned. The bytes are new memory of this length.
        let section = unsafe {
            let (index, part, len) = (self.index.as_ptr(), self.part(), &raw mut len);
            let read = host_out(ptr::null_mut(), |out, err| {
                sift_r3_part_read_section(index, part, SEC_UNIQUE_FILTER, len, out, err)
            })?;
            PgBox::from_raw(ptr::slice_from_raw_parts_mut(read.cast::<u8>(), *len as usize))
        };
        let Some(blocks) = section.as_deref().and_then(stored_blocks) else { return Ok(StoredFilter::Missing) };
        if !has_room(blocks.len()) {
            return Ok(StoredFilter::NoRoom);
        }
        let mut read = PgVec::with_capacity_in(memory, blocks.len() / size_of::<Block>())?;
        for block in blocks.as_chunks().0.as_chunks::<8>().0 {
            read.push(block.map(u64::from_ne_bytes))?;
        }
        Ok(StoredFilter::Read(read.into_slice()?))
    }
}

/// The blocks in a section that holds a filter.
fn stored_blocks(section: &[u8]) -> Option<&[u8]> {
    let (header, blocks) = section.split_at_checked(HEADER)?;
    // SAFETY: the header has this many bytes, and any bytes are one.
    let header = unsafe { header.as_ptr().cast::<CUniqFilterHdr>().read_unaligned() };
    let known = header.magic == SIFT_UNIQ_FILTER_MAGIC
        && header.version == SIFT_UNIQ_FILTER_VERSION
        && usize::from(header.nprobes) == SIFT_UNIQ_BLOOM_PROBES
        && header.flags == 0;
    let whole = header.nblocks as usize * size_of::<Block>() == blocks.len();
    (known && whole && !blocks.is_empty() && blocks.len() <= SIFT_UNIQ_BLOOM_MAX_BYTES).then_some(blocks)
}

impl Drop for PinnedKeyPart<'_> {
    fn drop(&mut self) {
        let pin = self.pin.as_ptr().cast();
        // SAFETY: this value holds the pin.
        if let Err(error) = guard(|| unsafe { sift_f2_pin_unhold(pin) }) {
            kept::keep(error.into());
        }
    }
}
