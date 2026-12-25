//! Bounded page/granule pin window (`PinWin` over `Host`) and lazy section
//! loader (`PartView`) matching `src/col/f2/pin_win.{h,c}` and `src/col/f2/part/pin_scan.{h,c}`.

use std::cell::RefCell;
use std::collections::HashMap;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_f2_wire::daymask::Daymask;
use sift_f2_wire::key_marks::{KeyMarks, SiftKeySpec};
use sift_f2_wire::page::{BLCKSZ, PageReader, SiftPageType};
use sift_f2_wire::tags::SiftSectionTag;
use sift_granule::{ByteSource, GRANULE_DESC_SIZE, GranuleDesc, LazyGranule, SkipIndexReader};
use sift_host::{CommitProof, RelHandle, SiftError};
use sift_shred::DynPart;

use crate::agg_totals::AggTotalsReader;
use crate::container::Part;
use crate::defaults::SchemaDefaults;
use crate::granule_state::GranuleStateSec;
use crate::point_dir::PointDir;
use crate::prune::{SiftVariantExcSummary, SiftZone, decode_zones};
use crate::tid::{TidHashReader, decode_tid_offsets};
use crate::{PartHost, corrupt, invalid};

/// Maximum slots in a bounded [`PinWin`] (`SIFT_PIN_WIN_SLOTS_MAX`).
pub const SIFT_PIN_WIN_SLOTS_MAX: usize = 64;

/// Instrumentation counters for [`PinWin`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PinWinStats {
    pub page_hits: u64,
    pub page_misses: u64,
    pub evictions: u64,
    pub pinned_slots: usize,
}

/// One pinned 8 KiB page slot inside a [`PinWin`].
#[derive(Clone, Debug)]
pub struct PinSlot {
    pub blkno: u32,
    pub generation: u64,
    pub age: u64,
    pub data: [u8; SIFT_RS_BLCKSZ],
}

/// Bounded page pin window over any [`PartHost`], caching at most `max_slots`
/// (`1..=SIFT_PIN_WIN_SLOTS_MAX`) pages with deterministic LRU eviction.
#[derive(Debug)]
pub struct PinWin<'h, H: PartHost> {
    host: &'h H,
    rel: RelHandle,
    max_slots: usize,
    tick: RefCell<u64>,
    slots: RefCell<Vec<PinSlot>>,
    stats: RefCell<PinWinStats>,
}

impl<'h, H: PartHost> PinWin<'h, H> {
    /// Creates a bounded pin window holding at most `max_slots` pages
    /// (`1..=SIFT_PIN_WIN_SLOTS_MAX`).
    pub fn new(host: &'h H, rel: RelHandle, max_slots: usize) -> Result<Self, SiftError> {
        if max_slots == 0 || max_slots > SIFT_PIN_WIN_SLOTS_MAX {
            return Err(invalid(format!(
                "PinWin max_slots {max_slots} must be in 1..={SIFT_PIN_WIN_SLOTS_MAX}"
            )));
        }
        Ok(Self {
            host,
            rel,
            max_slots,
            tick: RefCell::new(0),
            slots: RefCell::new(Vec::with_capacity(max_slots)),
            stats: RefCell::new(PinWinStats::default()),
        })
    }

    #[inline]
    pub const fn max_slots(&self) -> usize {
        self.max_slots
    }

    #[inline]
    pub fn stats(&self) -> PinWinStats {
        let mut st = *self.stats.borrow();
        st.pinned_slots = self.slots.borrow().len();
        st
    }

    /// Drops all pinned pages from the window.
    pub fn clear(&self) {
        self.slots.borrow_mut().clear();
    }

    /// Pins `blkno` into the bounded window (reading from `Host` only on miss)
    /// and passes its immutable 8 KiB buffer to `f`.
    pub fn with_page<R>(
        &self,
        blkno: u32,
        f: impl FnOnce(&[u8; BLCKSZ]) -> Result<R, SiftError>,
    ) -> Result<R, SiftError> {
        // Fast path: already pinned.
        {
            let mut slots = self.slots.borrow_mut();
            if let Some(pos) = slots.iter().position(|s| s.blkno == blkno) {
                let mut tick = self.tick.borrow_mut();
                *tick = tick.wrapping_add(1);
                slots[pos].age = *tick;
                self.stats.borrow_mut().page_hits += 1;
                return f(&slots[pos].data);
            }
        }

        // Miss: fetch from host.
        let mut page = [0u8; BLCKSZ];
        self.host.read_page(self.rel, blkno, &mut page)?;
        let generation = PageReader::open(&page)
            .map(|pr| pr.opaque().generation)
            .unwrap_or(0);

        let mut slots = self.slots.borrow_mut();
        let mut tick = self.tick.borrow_mut();
        *tick = tick.wrapping_add(1);
        let age = *tick;

        let slot_idx = if slots.len() < self.max_slots {
            slots.push(PinSlot {
                blkno,
                generation,
                age,
                data: page,
            });
            slots.len() - 1
        } else {
            let victim = slots
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| s.age)
                .map_or(0, |(idx, _)| idx);
            slots[victim] = PinSlot {
                blkno,
                generation,
                age,
                data: page,
            };
            self.stats.borrow_mut().evictions += 1;
            victim
        };
        self.stats.borrow_mut().page_misses += 1;
        f(&slots[slot_idx].data)
    }
    /// Reads `blkno` into `dst` through the bounded pin window.
    pub fn read_page(&self, blkno: u32, dst: &mut [u8; SIFT_RS_BLCKSZ]) -> Result<(), SiftError> {
        self.with_page(blkno, |page| {
            dst.copy_from_slice(page);
            Ok(())
        })
    }

    /// Reads `len` bytes from `part`'s physical extents using this bounded pin window.
    pub fn read_part_phys_bytes(
        &self,
        part: &Part,
        mut phys_off: u64,
        dst: &mut [u8],
    ) -> Result<(), SiftError> {
        let mut rem = dst.len();
        let mut out_pos = 0usize;
        while rem > 0 {
            let page_idx = sift_f2_wire::page::payload_page(phys_off);
            let in_page = sift_f2_wire::page::payload_off(phys_off);
            let take = rem.min(sift_f2_wire::page::SIFT_PAGE_PAYLOAD - in_page);
            let blk = part.page_block(page_idx)?;
            self.with_page(blk, |raw| {
                let pr = PageReader::open(raw)?;
                pr.expect(SiftPageType::Data, part.hdr.part_gen, part.hdr.part_id)?;
                let data = pr.payload_capacity();
                dst[out_pos..out_pos + take].copy_from_slice(&data[in_page..in_page + take]);
                Ok(())
            })?;
            out_pos += take;
            phys_off += take as u64;
            rem -= take;
        }
        Ok(())
    }
}

impl<H: PartHost> PartHost for PinWin<'_, H> {
    fn read_page(
        &self,
        _rel: RelHandle,
        blkno: u32,
        dst: &mut [u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        self.with_page(blkno, |page| {
            dst.copy_from_slice(page);
            Ok(())
        })
    }

    fn hash_bytes_ext(&self, data: &[u8], seed: u64) -> u64 {
        self.host.hash_bytes_ext(data, seed)
    }

    fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
        self.host.lz4_compress(src, dst)
    }

    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        self.host.lz4_decompress(src, dst)
    }

    fn zstd_compress(&self, src: &[u8], level: i32, dst: &mut [u8]) -> Result<usize, SiftError> {
        self.host.zstd_compress(src, level, dst)
    }

    fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        self.host.zstd_decompress(src, dst)
    }

    fn xlog_write_full_pages(
        &self,
        rel: RelHandle,
        pages: &[(u32, [u8; SIFT_RS_BLCKSZ])],
    ) -> Result<Option<CommitProof>, SiftError> {
        self.host.xlog_write_full_pages(rel, pages)
    }
}

/// `ByteSource` adapter reading logical slices of a granule record from a [`Part`].
#[derive(Debug)]
struct PartGranuleSource<'a, H: PartHost> {
    host: &'a H,
    rel: RelHandle,
    part: &'a Part,
    base_off: u64,
    max_len: u64,
}

impl<H: PartHost> ByteSource for PartGranuleSource<'_, H> {
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        if off.saturating_add(dst.len() as u64) > self.max_len {
            return Err(corrupt("lazy granule read past granule record end"));
        }
        self.part
            .read_bytes(self.host, self.rel, self.base_off + off, dst)
    }
}

/// Lazy section loader & per-part cache (`SiftF2PartPin` / `PartView`).
///
/// Sections are loaded from `Host` strictly on first request and cached for the
/// lifetime of the `PartView`.
#[derive(Debug)]
pub struct PartView<'h, H: PartHost> {
    host: &'h H,
    rel: RelHandle,
    part: Part,
    gdir: RefCell<Option<Vec<GranuleDesc>>>,
    section_cache: RefCell<HashMap<u16, Option<Vec<u8>>>>,
    zones_cache: RefCell<HashMap<u16, Option<Vec<SiftZone>>>>,
}

impl<'h, H: PartHost> PartView<'h, H> {
    pub fn new(host: &'h H, rel: RelHandle, part: Part) -> Self {
        Self {
            host,
            rel,
            part,
            gdir: RefCell::new(None),
            section_cache: RefCell::new(HashMap::new()),
            zones_cache: RefCell::new(HashMap::new()),
        }
    }

    #[inline]
    pub const fn part(&self) -> &Part {
        &self.part
    }

    #[inline]
    pub const fn host(&self) -> &'h H {
        self.host
    }

    #[inline]
    pub const fn rel(&self) -> RelHandle {
        self.rel
    }

    /// Loads and caches a raw (decompressed, CRC-verified) section payload by tag.
    pub fn section_bytes(&self, tag: SiftSectionTag) -> Result<Option<Vec<u8>>, SiftError> {
        let raw_tag = tag as u16;
        if let Some(cached) = self.section_cache.borrow().get(&raw_tag) {
            return Ok(cached.clone());
        }
        let loaded = self.part.read_section(self.host, self.rel, raw_tag)?;
        self.section_cache
            .borrow_mut()
            .insert(raw_tag, loaded.clone());
        Ok(loaded)
    }

    /// Lazily loads and decodes `SEC_GRANULE_DIR` (`GranuleDesc[ngranules]`).
    pub fn granule_dir(&self) -> Result<Vec<GranuleDesc>, SiftError> {
        if let Some(dir) = self.gdir.borrow().as_ref() {
            return Ok(dir.clone());
        }
        let Some(bytes) = self.section_bytes(SiftSectionTag::SecGranuleDir)? else {
            return Ok(Vec::new());
        };
        let ng = self.part.hdr.ngranules as usize;
        if bytes.len() != ng * GRANULE_DESC_SIZE {
            return Err(corrupt(format!(
                "SEC_GRANULE_DIR length {} does not match {ng} granules",
                bytes.len()
            )));
        }
        let mut out = Vec::with_capacity(ng);
        for g in 0..ng {
            let off = g * GRANULE_DESC_SIZE;
            out.push(GranuleDesc::from_bytes(
                &bytes[off..off + GRANULE_DESC_SIZE],
            )?);
        }
        *self.gdir.borrow_mut() = Some(out.clone());
        Ok(out)
    }

    /// Lazily loads the per-granule `SiftZone` array for physical column `col`.
    /// Reads ONLY column `col`'s slice of `SEC_ZONES` (`ngranules * 24 B`).
    pub fn column_zones(&self, col: u16) -> Result<Option<Vec<SiftZone>>, SiftError> {
        if let Some(cached) = self.zones_cache.borrow().get(&col) {
            return Ok(cached.clone());
        }
        let Some(&sec) = self.part.section_tag(SiftSectionTag::SecZones) else {
            self.zones_cache.borrow_mut().insert(col, None);
            return Ok(None);
        };
        let ng = self.part.hdr.ngranules as usize;
        let col_bytes = ng * SiftZone::WIRE_SIZE;
        let col_off = (usize::from(col) * col_bytes) as u64;
        if col_off + (col_bytes as u64) > sec.len {
            self.zones_cache.borrow_mut().insert(col, None);
            return Ok(None);
        }
        let mut buf = vec![0u8; col_bytes];
        self.part
            .read_section_bytes(self.host, self.rel, &sec, col_off, &mut buf)?;
        let zones = decode_zones(&buf, self.part.hdr.ngranules)?;
        self.zones_cache
            .borrow_mut()
            .insert(col, Some(zones.clone()));
        Ok(Some(zones))
    }

    /// Lazily loads `SEC_VARIANT_EXC` (`SiftVariantExcSummary[]`).
    pub fn variant_exceptions(&self) -> Result<Vec<SiftVariantExcSummary>, SiftError> {
        let Some(bytes) = self.section_bytes(SiftSectionTag::SecVariantExc)? else {
            return Ok(Vec::new());
        };
        if !bytes.len().is_multiple_of(SiftVariantExcSummary::WIRE_SIZE) {
            return Err(corrupt("SEC_VARIANT_EXC length not a multiple of 16"));
        }
        let n = bytes.len() / SiftVariantExcSummary::WIRE_SIZE;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let off = i * SiftVariantExcSummary::WIRE_SIZE;
            out.push(SiftVariantExcSummary::decode(
                &bytes[off..off + SiftVariantExcSummary::WIRE_SIZE],
            )?);
        }
        Ok(out)
    }

    /// Opens `SEC_TIME_DAYMASK` (`0x0223`) if present.
    pub fn daymask_bytes(&self) -> Result<Option<Vec<u8>>, SiftError> {
        let Some(bytes) = self.section_bytes(SiftSectionTag::SecTimeDaymask)? else {
            return Ok(None);
        };
        let _ = Daymask::open(&bytes, self.part.hdr.ngranules)?;
        Ok(Some(bytes))
    }

    /// Opens `SEC_KEY_MARKS` (`0x020D`) against `spec` if present.
    pub fn key_marks_bytes(&self, spec: &SiftKeySpec) -> Result<Option<Vec<u8>>, SiftError> {
        let Some(bytes) = self.section_bytes(SiftSectionTag::SecKeyMarks)? else {
            return Ok(None);
        };
        let _ = KeyMarks::open(&bytes, spec, self.part.hdr.ngranules)?;
        Ok(Some(bytes))
    }

    /// Opens `SEC_SKIP_INDEX` (`0x020B`, `SKP2`) if present.
    pub fn skip_index_bytes(&self) -> Result<Option<Vec<u8>>, SiftError> {
        let Some(bytes) = self.section_bytes(SiftSectionTag::SecSkipIndex)? else {
            return Ok(None);
        };
        let _ = SkipIndexReader::open(
            &bytes,
            usize::from(self.part.hdr.ncols),
            self.part.hdr.ngranules,
        )?;
        Ok(Some(bytes))
    }

    /// Opens `SEC_POINT` (`0x0209`) header/descriptors lazily.
    pub fn point_dir(&self) -> Result<Option<PointDir>, SiftError> {
        PointDir::open(self.host, self.rel, &self.part)
    }

    /// Opens `SEC_TID_HASH` (`0x0103`) header lazily.
    pub fn tid_hash(&self) -> Result<Option<TidHashReader>, SiftError> {
        TidHashReader::open(self.host, self.rel, &self.part, self.part.hdr.nrows)
    }

    /// Lazily loads `SEC_TID_OFFSETS` (`0x0105`).
    pub fn tid_offsets(&self) -> Result<Option<Vec<u32>>, SiftError> {
        let Some(bytes) = self.section_bytes(SiftSectionTag::SecTidOffsets)? else {
            return Ok(None);
        };
        Ok(Some(decode_tid_offsets(&bytes, self.part.hdr.ngranules)?))
    }

    /// Lazily loads and validates `SEC_AGG_TOTALS` (`0x0216`).
    pub fn agg_totals_bytes(&self) -> Result<Option<Vec<u8>>, SiftError> {
        let Some(bytes) = self.section_bytes(SiftSectionTag::SecAggTotals)? else {
            return Ok(None);
        };
        let _ = AggTotalsReader::open(&bytes, self.part.hdr.ngranules)?;
        Ok(Some(bytes))
    }

    /// Lazily loads `SEC_GRANULE_STATE` (`0x021A`).
    pub fn granule_state(&self) -> Result<Option<GranuleStateSec>, SiftError> {
        let Some(bytes) = self.section_bytes(SiftSectionTag::SecGranuleState)? else {
            return Ok(None);
        };
        Ok(Some(GranuleStateSec::decode(&bytes)?))
    }

    /// Lazily loads `SEC_DYN_JSONB` (`0x0113`).
    pub fn dyn_jsonb(&self) -> Result<Option<DynPart>, SiftError> {
        let Some(bytes) = self.section_bytes(SiftSectionTag::SecDynJsonb)? else {
            return Ok(None);
        };
        Ok(Some(DynPart::deserialize(&bytes)?))
    }

    /// Lazily loads `SEC_SCHEMA_DEFAULTS` (`0x0305`).
    pub fn schema_defaults(&self) -> Result<Option<SchemaDefaults>, SiftError> {
        let Some(bytes) = self.section_bytes(SiftSectionTag::SecSchemaDefaults)? else {
            return Ok(None);
        };
        Ok(Some(SchemaDefaults::decode(&bytes)?))
    }

    /// Opens granule `g` as a [`LazyGranule`] and loads ONLY the requested
    /// `chunk_indices` (0 = `_tid`, `c + 1` = data column `c`).
    ///
    /// On a Format 2.1 wide part (`SFWP`), this reads ONLY `hdr_stream` + the
    /// requested column streams — touching ZERO blocks of unrequested columns!
    pub fn load_granule_chunks(
        &self,
        g: u32,
        chunk_indices: &[usize],
    ) -> Result<(GranuleDesc, LazyGranule), SiftError> {
        let gdir = self.granule_dir()?;
        let gd = *gdir
            .get(g as usize)
            .ok_or_else(|| corrupt(format!("granule {g} out of range")))?;
        let gs = self
            .part
            .section_tag(SiftSectionTag::SecGranules)
            .ok_or_else(|| corrupt("part lacks SEC_GRANULES"))?;
        let src = PartGranuleSource {
            host: self.host,
            rel: self.rel,
            part: &self.part,
            base_off: gs.off,
            max_len: gs.len,
        };
        let mut lg = LazyGranule::open(&src, 0, gd, usize::from(self.part.hdr.ncols))?;
        lg.load(&src, chunk_indices)?;
        Ok((gd, lg))
    }
}
