//! A checked view of a lookup dependencies section (`SEC_LOOKUP_DEPS`).

use core::ffi::CStr;

use sift_f2_wire::lookup_deps::{DepRefs, StringPool};
use sift_f2_wire::rdep::{RdepDamage, RdepDir};

use super::{
    LookupDepsHdr, LookupDepsSlot, SIFT_LDEP_CODEC_FIXED64, SIFT_LDEP_CODEC_PACKED_OFF, SIFT_LDEP_HDR_BYPASS_ONLY,
    SIFT_LDEP_HDR_HAS_RDEP, SIFT_LDEP_HDR_HAS_REFS, SIFT_LDEP_HDR_REFS_POOLED, SIFT_LDEP_SLOT_BYPASS,
    SIFT_LOOKUP_DEPS_MAGIC, SIFT_LOOKUP_DEPS_VERSION, SIFT_LOOKUP_DEPS_VERSION_V2, lookup_spec_valid,
};
use crate::lookup_deps_ops::{deps_slot_validate, sets_intersect_packed, sorted_i64_bytes_contains};
use crate::rdep::align8;

const BAD_HEADER: &CStr = c"the lookup dependencies header has invalid fields";
const BAD_DIRECTORY: &CStr = c"the lookup dependencies directory lies outside the section";
const KNOWN_FLAGS: u16 =
    SIFT_LDEP_HDR_BYPASS_ONLY | SIFT_LDEP_HDR_HAS_REFS | SIFT_LDEP_HDR_HAS_RDEP | SIFT_LDEP_HDR_REFS_POOLED;

/// The header, the string pool and the bounds of every table are sound. Slots are checked as they are read.
#[derive(Copy, Clone, Debug)]
pub struct DepsSection<'a> {
    bytes: &'a [u8],
    header: LookupDepsHdr,
    slots: &'a [[u8; LookupDepsSlot::WIRE_SIZE]],
    dir_end: u64,
    payload_end: u64,
    pool: Option<StringPool<'a>>,
    rdep: Option<&'a [u8]>,
}

impl<'a> DepsSection<'a> {
    pub fn open(bytes: &'a [u8], ngranules: u32) -> Result<Self, &'static CStr> {
        let header = LookupDepsHdr::decode(bytes).map_err(|_| c"the lookup dependencies header is truncated")?;
        if header.magic != SIFT_LOOKUP_DEPS_MAGIC
            || !matches!(header.version, SIFT_LOOKUP_DEPS_VERSION | SIFT_LOOKUP_DEPS_VERSION_V2)
            || header.flags & !KNOWN_FLAGS != 0
            || header.ngranules != ngranules
            || !lookup_spec_valid(header.spec)
        {
            return Err(BAD_HEADER);
        }
        let start = LookupDepsHdr::WIRE_SIZE;
        let has = |flag| header.flags & flag != 0;
        let v2 = header.version == SIFT_LOOKUP_DEPS_VERSION_V2;
        if v2 && has(SIFT_LDEP_HDR_BYPASS_ONLY) && header.directory_off == 0 {
            if header.flags != SIFT_LDEP_HDR_BYPASS_ONLY || header.data_bytes != 0 || bytes.len() != start {
                return Err(c"the all-bypass lookup dependencies header is inconsistent");
            }
            let end = start as u64;
            return Ok(Self { bytes, header, slots: &[], dir_end: end, payload_end: end, pool: None, rdep: None });
        }
        if header.directory_off as usize != start {
            return Err(BAD_HEADER);
        }
        let (directory, data) =
            bytes[start..].split_at_checked(ngranules as usize * LookupDepsSlot::WIRE_SIZE).ok_or(BAD_DIRECTORY)?;
        let (dir_end, room) = ((bytes.len() - data.len()) as u64, data.len() as u64);
        if header.data_bytes > room || !has(SIFT_LDEP_HDR_HAS_RDEP) && header.data_bytes != room {
            return Err(BAD_DIRECTORY);
        }
        let mut payload_end = dir_end + header.data_bytes;
        let rdep = if has(SIFT_LDEP_HDR_HAS_RDEP) {
            let tail = bytes.get(align8(payload_end as usize)..);
            Some(tail.ok_or(c"the reverse dependency directory lies outside the section")?)
        } else {
            None
        };
        let mut pool = None;
        if has(SIFT_LDEP_HDR_REFS_POOLED) {
            if !v2 || !has(SIFT_LDEP_HDR_HAS_REFS) || has(SIFT_LDEP_HDR_BYPASS_ONLY) {
                return Err(c"the lookup dependencies pooled refs flag is invalid");
            }
            let (strings, at) = StringPool::parse(bytes, dir_end, header.data_bytes)?;
            (pool, payload_end) = (Some(strings), at);
        }
        if let Some(rdep) = rdep {
            RdepDir::open(rdep).map_err(|RdepDamage(damage)| damage)?;
        }
        Ok(Self { bytes, header, slots: directory.as_chunks().0, dir_end, payload_end, pool, rdep })
    }

    /// Opens the section and checks that it is about the lookup `spec`.
    pub fn open_for(bytes: &'a [u8], ngranules: u32, spec: u64) -> Result<Self, &'static CStr> {
        Self::open(bytes, ngranules)?.about(spec)
    }

    pub fn about(self, spec: u64) -> Result<Self, &'static CStr> {
        if self.header.spec == spec {
            Ok(self)
        } else {
            Err(c"the lookup dependencies spec does not match the derived list")
        }
    }

    /// Checks everything that [`Self::open`] leaves to the readers. Returns how many granules have pooled references.
    pub fn check(&self) -> Result<u32, &'static CStr> {
        if let Some(pool) = &self.pool {
            pool.check_order()?;
        }
        if let Some(rdep) = self.rdep {
            RdepDir::open_checked(rdep).map_err(|RdepDamage(damage)| damage)?;
        }
        let mut pooled = 0;
        for g in 0..self.slots.len() as u32 {
            let granule = self.granule(g)?;
            if self.pool.is_some() && granule.slot.refs_len != 0 {
                granule.refs(2).try_for_each(|read| read.map(drop))?;
                pooled += 1;
            }
        }
        Ok(pooled)
    }

    pub const fn len(&self) -> usize {
        self.bytes.len()
    }

    pub const fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// No granule reads the lookup.
    pub const fn is_bypass_only(&self) -> bool {
        self.header.flags & SIFT_LDEP_HDR_BYPASS_ONLY != 0
    }

    /// A section that only says that no granule reads the lookup has no slots.
    pub const fn has_slots(&self) -> bool {
        self.header.directory_off != 0
    }

    /// The references of all granules share their strings.
    pub const fn is_pooled(&self) -> bool {
        self.pool.is_some()
    }

    pub const fn rdep(&self) -> Option<&'a [u8]> {
        self.rdep
    }

    pub fn slot(&self, g: u32) -> Option<LookupDepsSlot> {
        self.slots.get(g as usize).and_then(|slot| LookupDepsSlot::decode(slot).ok())
    }

    pub fn granule(&self, g: u32) -> Result<GranuleDeps<'a>, &'static CStr> {
        let slot = self.slot(g).ok_or(BAD_DIRECTORY)?;
        let Self { bytes, header, dir_end, payload_end, pool, .. } = *self;
        match deps_slot_validate(bytes, &slot, header.version, header.flags, dir_end, payload_end) {
            Some(damage) => Err(damage),
            None => Ok(GranuleDeps { bytes, slot, pool }),
        }
    }

    pub fn is_dependent(&self, g: u32) -> bool {
        !self.is_bypass_only() && self.slot(g).is_none_or(|slot| slot.flags & SIFT_LDEP_SLOT_BYPASS == 0)
    }
}

/// The dependencies of one granule. Its lists and references lie inside the section.
#[derive(Copy, Clone, Debug)]
pub struct GranuleDeps<'a> {
    bytes: &'a [u8],
    slot: LookupDepsSlot,
    pool: Option<StringPool<'a>>,
}

impl<'a> GranuleDeps<'a> {
    pub const fn slot(&self) -> &LookupDepsSlot {
        &self.slot
    }

    pub const fn section_bytes(&self) -> &'a [u8] {
        self.bytes
    }

    pub fn refs(&self, n_out: u16) -> DepRefs<'a> {
        let bytes =
            if self.slot.refs_len == 0 { &[] } else { &self.list(self.slot.refs_off)[..self.slot.refs_len as usize] };
        DepRefs::new(bytes, self.pool, n_out)
    }

    fn list(&self, off: u32) -> &'a [u8] {
        &self.bytes[off as usize..]
    }

    /// Whether one of the sorted `keys` is an entity of the granule. True as well when it has no list of them.
    pub fn has_entity(&self, keys: &[i64]) -> bool {
        let (slot, list) = (&self.slot, self.list(self.slot.fk_off));
        match slot.fk_codec {
            SIFT_LDEP_CODEC_FIXED64 => sets_intersect_packed(list, 0, 0, false, slot.nfks, keys),
            SIFT_LDEP_CODEC_PACKED_OFF => sets_intersect_packed(list, slot.fk_min, list[0], true, slot.nfks, keys),
            _ => true,
        }
    }

    /// Whether one of the sorted `hashes` is a map key of the granule. True as well when it has no list of them.
    pub fn has_map(&self, hashes: &[i64]) -> bool {
        !self.lists_maps() || sets_intersect_packed(self.list(self.slot.map_off), 0, 0, false, self.slot.nmaps, hashes)
    }

    fn lists_maps(&self) -> bool {
        self.slot.map_codec == SIFT_LDEP_CODEC_FIXED64
    }

    /// Whether the granule lists the map key `hash`.
    pub fn lists_map(&self, hash: i64) -> bool {
        self.lists_maps() && sorted_i64_bytes_contains(self.list(self.slot.map_off), self.slot.nmaps, hash)
    }
}
