use sift_abi::align::align8_u64;
use sift_abi::bytes::{u32_at, u64_at};
use sift_abi::format::SIFT_MAX_FIELDS;
use sift_f1_store::live::{
    SIFT_LIVE2_BOUNDS_MAGIC, SiftLive2HeaderDataC, fill_rank_page, live2_bounds_cap, region_bounds_off,
    region_run_bytes,
};
use sift_f1_store::live_audit::live_total_bytes_of;
use sift_f1_store::store_host_wire_types::SIFT_PT_LIVE;
use sift_host::{BlockNo, SiftError};
use sift_page::{ByteSource, Extent, PageId, PageSink, SIFT_PAGE_PAYLOAD, init_page, set_used};

use crate::segment::live::Live2BoundEntry;

const DATA: usize = sift_host::SIFT_PAGE_DATA_OFFSET as usize;
const PAYLOAD: u64 = SIFT_PAGE_PAYLOAD as u64;
const REGION_HEADER: u64 = 48;
const BOUNDS_HEADER: u64 = 24;
const BOUND: u64 = size_of::<Live2BoundEntry>() as u64;
const FIELD_COUNTS: u64 = SIFT_MAX_FIELDS as u64 * 8;

/// The pages that say which rows of a segment live: contiguous, filled in order.
struct LivePages<'k, K: PageSink> {
    sink: &'k mut K,
    id: PageId,
    pages: Extent,
    page: Option<K::Page>,
    next: u32,
    used: usize,
}

impl<'k, K: PageSink> LivePages<'k, K> {
    fn new(sink: &'k mut K, generation: u64, bytes: u64) -> Result<Self, SiftError> {
        let count = u32::try_from(bytes.div_ceil(PAYLOAD))
            .map_err(|_| SiftError::invariant(format!("sift: {bytes} bytes of row liveness")))?;
        let pages = sink.reserve(count, count)?;
        Ok(Self { sink, id: PageId::new(SIFT_PT_LIVE as u16, generation), pages, page: None, next: 0, used: 0 })
    }

    fn write(&mut self, mut data: &[u8]) -> Result<(), SiftError> {
        while !data.is_empty() {
            let page = match &mut self.page {
                Some(page) => page,
                none => {
                    let mut page = self.sink.new_page()?;
                    init_page(&mut page, self.id);
                    none.insert(page)
                }
            };
            let (now, later) = data.split_at(data.len().min(SIFT_PAGE_PAYLOAD - self.used));
            page[DATA + self.used..][..now.len()].copy_from_slice(now);
            self.used += now.len();
            data = later;
            if self.used == SIFT_PAGE_PAYLOAD {
                self.end_page()?;
            }
        }
        Ok(())
    }

    fn zeros(&mut self, mut len: u64) -> Result<(), SiftError> {
        while len > 0 {
            let now = len.min(256);
            self.write(&[0; 256][..now as usize])?;
            len -= now;
        }
        Ok(())
    }

    fn end_page(&mut self) -> Result<(), SiftError> {
        let Some(mut page) = self.page.take() else {
            return Ok(());
        };
        if self.next == self.pages.nblocks {
            return Err(SiftError::invariant("sift: the row liveness of a segment outgrew its pages"));
        }
        set_used(&mut page, core::mem::take(&mut self.used))?;
        self.next += 1;
        self.sink.write(BlockNo::new(self.pages.start + self.next - 1), page)
    }

    fn finish(mut self) -> Result<Extent, SiftError> {
        self.end_page()?;
        Ok(self.pages)
    }
}

/// The first layout: one bit for each document of `superblocks` superblocks. All of them live.
pub fn write_rank_rows<K: PageSink>(
    sink: &mut K,
    generation: u64,
    superblocks: u32,
    docs: u64,
) -> Result<Extent, SiftError> {
    let mut pages = LivePages::new(sink, generation, live_total_bytes_of(superblocks, docs))?;
    let mut payload = vec![0; SIFT_PAGE_PAYLOAD];
    for page in 0..pages.pages.nblocks {
        let used = fill_rank_page(page, superblocks, docs, &mut payload);
        pages.write(&payload[..used])?;
    }
    pages.finish()
}

/// Where the rows of the superblocks before `after` end. Stored in 16 bytes, one for each superblock that has documents.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RegionEnd {
    pub after: u32,
    pub end: u64,
}

impl RegionEnd {
    pub const BYTES: usize = 16;

    pub fn encode(self) -> [u8; Self::BYTES] {
        let mut bytes = [0; Self::BYTES];
        bytes[..4].copy_from_slice(&self.after.to_le_bytes());
        bytes[8..].copy_from_slice(&self.end.to_le_bytes());
        bytes
    }

    fn read(from: &mut dyn ByteSource, index: u64) -> Result<Option<Self>, SiftError> {
        let at = index * Self::BYTES as u64;
        if at == from.len() {
            return Ok(None);
        }
        let mut bytes = [0; Self::BYTES];
        from.read(at, &mut bytes)?;
        Ok(Some(Self { after: u32_at(&bytes, 0), end: u64_at(&bytes, 8) }))
    }
}

/// The second layout: a region of row masks for each superblock, and a count of dead documents for each of `slots` posting lists.
pub fn write_region_rows<K: PageSink>(
    sink: &mut K,
    generation: u64,
    superblocks: u32,
    slots: u32,
    with_fields: bool,
    ends: &mut dyn ByteSource,
    rows: &mut dyn ByteSource,
) -> Result<Extent, SiftError> {
    let dirty = align8_u64(u64::from(superblocks).div_ceil(8));
    let reg_off = REGION_HEADER + dirty + if with_fields { FIELD_COUNTS } else { 0 };
    let rows_off = reg_off + (u64::from(superblocks) + 1) * 8;
    let tbl_off = rows_off + rows.len();
    let header =
        SiftLive2HeaderDataC { nsb: superblocks, nslots: slots, reg_off, rows_off, tbl_off, ..Default::default() };
    let bounds = live2_bounds_cap(superblocks, slots);
    let end = region_run_bytes(&header);
    let bounds_off = region_bounds_off(&header);
    let total = if bounds > 0 { bounds_off + BOUNDS_HEADER + u64::from(bounds) * BOUND } else { end };

    let mut pages = LivePages::new(sink, generation, total)?;
    pages.write(&encode_header(&header))?;
    pages.zeros(reg_off - REGION_HEADER)?;
    write_offsets(&mut pages, superblocks, ends)?;
    let mut chunk = vec![0; SIFT_PAGE_PAYLOAD];
    for at in (0..rows.len()).step_by(SIFT_PAGE_PAYLOAD) {
        let part = &mut chunk[..(rows.len() - at).min(PAYLOAD) as usize];
        rows.read(at, part)?;
        pages.write(part)?;
    }
    pages.zeros(u64::from(slots) * 4)?;
    if bounds > 0 {
        pages.zeros(bounds_off - end)?;
        pages.write(&SIFT_LIVE2_BOUNDS_MAGIC.to_le_bytes())?;
        pages.write(&bounds.to_le_bytes())?;
        pages.zeros(BOUNDS_HEADER - 8 + u64::from(bounds) * BOUND)?;
    }
    pages.finish()
}

fn encode_header(h: &SiftLive2HeaderDataC) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(REGION_HEADER as usize);
    [h.nsb, h.ndead].iter().for_each(|word| bytes.extend_from_slice(&word.to_le_bytes()));
    bytes.extend_from_slice(&h.dead_dl.to_le_bytes());
    [h.nslots, h.tbl_ndead].iter().for_each(|word| bytes.extend_from_slice(&word.to_le_bytes()));
    [h.reg_off, h.rows_off, h.tbl_off].iter().for_each(|word| bytes.extend_from_slice(&word.to_le_bytes()));
    bytes
}

/// For each superblock where its rows begin, and at last where all end. A superblock without documents repeats the one before.
fn write_offsets<K: PageSink>(
    pages: &mut LivePages<'_, K>,
    superblocks: u32,
    ends: &mut dyn ByteSource,
) -> Result<(), SiftError> {
    let mut read = 0;
    let mut next = RegionEnd::read(ends, read)?;
    let mut end = 0;
    for superblock in 0..=superblocks {
        if let Some(region) = next.filter(|region| region.after == superblock) {
            end = region.end;
            read += 1;
            next = RegionEnd::read(ends, read)?;
        }
        pages.write(&u64::to_le_bytes(end))?;
    }
    Ok(())
}
