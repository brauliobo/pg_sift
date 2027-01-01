use crate::cube::abi::{
    ScopeKeyPartEntryC, Section, SiftScopeMetaC, SiftScopePartContribEntryC, SiftScopePartContribHdrC,
};
use crate::cube::native_v3::v3_route_hdr;
use crate::cube::part_contrib_codec::pcontrib_hdr;
use core::ops::Range;
use sift_host::SiftError;

/// One stored cube of a key: what one partition adds to it.
#[derive(Copy, Clone, Debug)]
pub(crate) struct ContribCube {
    pub(crate) key_ord: u32,
    pub(crate) part_id: u64,
    pub(crate) off: u64,
    pub(crate) len: u32,
}

/// The cubes that each partition adds to each key, ordered by key and partition.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct ContribDir<'a> {
    pub(crate) cubes: Section<'a>,
    entries: Section<'a>,
    off: u64,
    nentries: u32,
    native: bool,
}

impl<'a> ContribDir<'a> {
    pub(crate) fn open(m: &'a SiftScopeMetaC) -> Result<Self, SiftError> {
        if !m.is_native_v3() {
            let sec = m.part_contrib.get();
            return Ok(pcontrib_hdr(sec)?.map_or(Self { cubes: sec, ..Self::default() }, |hdr| Self::packed(sec, &hdr)));
        }
        let (off, nentries) = v3_route_hdr(m)?.map_or((0, 0), |hdr| (hdr.entries_off, hdr.nentries));
        Ok(Self { cubes: m.part_cubes.get(), entries: m.key_part_route.get(), off, nentries, native: true })
    }

    /// Cubes and directory in one section, as a build writes them.
    pub(crate) const fn packed(sec: Section<'a>, hdr: &SiftScopePartContribHdrC) -> Self {
        Self { cubes: sec, entries: sec, off: hdr.dir_off, nentries: hdr.nentries, native: false }
    }

    pub(crate) fn entry(&self, idx: u32) -> Result<ContribCube, SiftError> {
        if self.native {
            let e: ScopeKeyPartEntryC = self.entries.read_nth(self.off, idx)?;
            return Ok(ContribCube { key_ord: e.key_ord, part_id: e.partition_id, off: e.cube_off, len: e.cube_len });
        }
        let e: SiftScopePartContribEntryC = self.entries.read_nth(self.off, idx)?;
        Ok(ContribCube { key_ord: e.key_ord, part_id: e.part_id, off: e.cube_off, len: e.cube_len })
    }

    pub(crate) fn key_range(&self, key_ord: u32) -> Result<Range<u32>, SiftError> {
        if self.native {
            crate::cube::abi::sift_f2a_phase_visit_v3(13);
        }
        let pos = crate::cube::common::lower_bound_u32(self.nentries, |i| Ok(self.entry(i)?.key_ord < key_ord))?;
        ContribCursor { dir: *self, pos, next: None }.take_key(key_ord)
    }
}

/// Walks a [`ContribDir`] for keys in ascending order.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct ContribCursor<'a> {
    pub(crate) dir: ContribDir<'a>,
    pos: u32,
    next: Option<u32>,
}

impl<'a> ContribCursor<'a> {
    pub(crate) fn open(m: &'a SiftScopeMetaC) -> Result<Self, SiftError> {
        Ok(Self { dir: ContribDir::open(m)?, pos: 0, next: None })
    }

    /// The entries of `key_ord`. Keys must be asked for in ascending order.
    pub(crate) fn advance(&mut self, key_ord: u32) -> Result<Range<u32>, SiftError> {
        while self.next_key()?.is_some_and(|next| next < key_ord) {
            self.step();
        }
        self.take_key(key_ord)
    }

    fn take_key(&mut self, key_ord: u32) -> Result<Range<u32>, SiftError> {
        let first = self.pos;
        while self.next_key()? == Some(key_ord) {
            self.step();
        }
        Ok(first..self.pos)
    }

    fn next_key(&mut self) -> Result<Option<u32>, SiftError> {
        if self.next.is_none() && self.pos < self.dir.nentries {
            self.next = Some(self.dir.entry(self.pos)?.key_ord);
        }
        Ok(self.next)
    }

    const fn step(&mut self) {
        self.pos += 1;
        self.next = None;
    }
}
