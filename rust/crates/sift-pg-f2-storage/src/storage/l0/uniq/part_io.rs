//! What a published part keeps for a unique index: its rows and the filter of its keys.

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
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::kept;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps as _, McxtRef, PgMemCtx, PgSlice, PgVec, guard};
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
    pin: PgRef<'a, CSiftF2PartPin>,
}

impl<'a> PinnedKeyPart<'a> {
    pub(super) fn new(index: &'a HostRel, part_id: u64, part: &CSiftPartDesc) -> Result<Self, SiftError> {
        // SAFETY: the index is open, the part belongs to it, and this value holds the pin until drop.
        let pin = unsafe {
            let pin = sift_rs_f2_scan_pin(index, &*ptr::from_ref(part).cast(), part_id as u32)?;
            guard(|| sift_f2_pin_hold(&*pin.as_ptr().cast()))?;
            pin
        };
        Ok(Self { index, pin })
    }

    fn pin(&self) -> &CSiftF2PartPin {
        // SAFETY: the pin is held until drop.
        unsafe { &*self.pin.as_ptr() }
    }

    fn part(&self) -> &CSiftPart {
        // SAFETY: the pin is held.
        unsafe { &*self.pin().part_ptr() }
    }

    fn granules(&self) -> &[CGranuleDesc] {
        self.pin().granules()
    }

    fn reader(&self) -> Result<sift_pg_col::host::types::PartReader<'_>, SiftError> {
        // SAFETY: the index is open and the pin is held.
        unsafe { sift_pg_col::host::types::PartReader::borrow(self.index, self.part()) }
    }

    /// The rows of a granule, in memory of the current context.
    fn tids(&self, granule: usize) -> Result<PgSlice<'_, u64>, SiftError> {
        sift_r3_part_read_tids(
            sift_pg_col::host::types::GranuleReader { reader: self.reader()?, dir: self.granules() },
            granule as u32,
        )
    }

    /// Gives `put` the fingerprint of the key of each row, until it has no room. Tells whether there was room.
    pub(super) fn fold(
        &self,
        rows: &KeyRows<'_>,
        put: &mut dyn FnMut(u64) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        let mut memory = PgMemCtx::growing(crate::storage::l0::current_mcxt(), c"sift unique part keys")?;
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
        let section = sift_r3_part_read_section(self.reader()?, SEC_UNIQUE_FILTER)?;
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
    use sift_abi::bytes::{u16_at, u32_at};
    let (header, blocks) = section.split_at_checked(HEADER)?;
    let magic = u32_at(header, core::mem::offset_of!(CUniqFilterHdr, magic));
    let version = u16_at(header, core::mem::offset_of!(CUniqFilterHdr, version));
    let nprobes = u16_at(header, core::mem::offset_of!(CUniqFilterHdr, nprobes));
    let nblocks = u32_at(header, core::mem::offset_of!(CUniqFilterHdr, nblocks));
    let flags = u32_at(header, core::mem::offset_of!(CUniqFilterHdr, flags));
    let known = magic == SIFT_UNIQ_FILTER_MAGIC
        && version == SIFT_UNIQ_FILTER_VERSION
        && usize::from(nprobes) == SIFT_UNIQ_BLOOM_PROBES
        && flags == 0;
    let whole = nblocks as usize * size_of::<Block>() == blocks.len();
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
