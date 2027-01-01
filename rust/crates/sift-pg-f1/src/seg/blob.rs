//! The blobs that a section of an open segment holds for its units or key groups.
use crate::seg::pagg::pagg_start;
use crate::seg::segment::Segment;
use crate::seg::{Room, UnitBlobs, seg_corrupt};
use core::cell::Cell;
use core::fmt;
use core::mem;
use core::ops::{Deref, Range};
use sift_host::SiftError;
use sift_pg_base::pg::McxtOps;
/// A blob that was read. Dropped, it gives its bytes back for the next blob of the same kind.
pub(crate) struct Blob<'s> {
    home: &'s Cell<Room<'s>>,
    room: Room<'s>,
    range: Range<usize>,
}
impl<'s> Blob<'s> {
    pub(crate) fn empty(home: &'s Cell<Room<'s>>) -> Self {
        Self { home, room: home.take(), range: 0..0 }
    }
    pub(super) fn read(mut self, seg: Segment<'s>, at: u64, len: usize) -> Result<Self, SiftError> {
        if len > 0 {
            seg.read(at, self.room.bytes(seg.memory(), len)?)?;
            self.range = 0..len;
        }
        Ok(self)
    }
    /// The last content of `home`, when it is blob `at`.
    pub(crate) fn kept(home: &'s Cell<Room<'s>>, at: u32) -> Option<Self> {
        let mut blob = Self::empty(home);
        let (holds, len) = blob.room.holds?;
        blob.range = 0..len;
        (holds == at).then_some(blob)
    }
    /// Lets [`Blob::kept`] find this content as blob `at`.
    pub(crate) const fn keep_as(&mut self, at: u32) {
        self.room.holds = Some((at, self.range.end));
    }
    pub(crate) fn into_range(mut self, range: Range<usize>) -> Self {
        assert!(range.start <= range.end && range.end <= self.len());
        self.range = self.range.start + range.start..self.range.start + range.end;
        self
    }
}
impl fmt::Debug for Blob<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Blob").field("range", &self.range).finish_non_exhaustive()
    }
}
impl Deref for Blob<'_> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.room.kept(self.range.end)[self.range.clone()]
    }
}
impl Drop for Blob<'_> {
    fn drop(&mut self) {
        self.home.set(mem::take(&mut self.room));
    }
}
/// `count` blobs of `bytes` bytes together, `dir_off` behind the header of the pre-aggregates; their offsets come first.
#[derive(Copy, Clone, Debug)]
pub(crate) struct BlobSection {
    pub count: u32,
    pub dir_off: u64,
    pub bytes: u64,
}
impl BlobSection {
    /// Reads the bytes `part` of blob `at`, or what follows its start when `part` ends at `u64::MAX`.
    pub(crate) fn read<'s>(
        self,
        seg: Segment<'s>,
        at: u32,
        part: Range<u64>,
        starts: &Cell<Option<&'s [u64]>>,
        room: &'s Cell<Room<'s>>,
    ) -> Result<Blob<'s>, SiftError> {
        let blob = Blob::empty(room);
        if self.dir_off == 0 {
            return Ok(blob);
        }
        let start = pagg_start(seg) + self.dir_off;
        let starts = match starts.get() {
            Some(starts) => starts,
            None => {
                let read = read_offsets(seg, start, self.count, self.bytes, "cube directory")?;
                starts.set(Some(read));
                read
            }
        };
        let (first, end) = (starts[at as usize], starts[at as usize + 1]);
        let len = end - first;
        if part.start > len || (part.end != u64::MAX && part.end > len) {
            let cut = part.start.max(part.end);
            return Err(seg_corrupt(format!("The cube of group {at} is cut at {cut} of {len} bytes.")));
        }
        let need = part.end.min(len).saturating_sub(part.start) as usize;
        blob.read(seg, start + u64::from(self.count + 1) * 8 + first + part.start, need)
    }
    /// Reads the whole blob `at`.
    pub(crate) fn blob<'s>(self, seg: Segment<'s>, at: u32, kept: &'s UnitBlobs<'s>) -> Result<Blob<'s>, SiftError> {
        self.read(seg, at, 0..u64::MAX, &kept.starts, &kept.room)
    }
}
/// Reads the `count + 1` offsets of the blobs of a section, which hold `bytes` bytes together.
pub(super) fn read_offsets<'s>(
    seg: Segment<'s>,
    at: u64,
    count: u32,
    bytes: u64,
    label: &str,
) -> Result<&'s [u64], SiftError> {
    let offsets = seg.memory().alloc_zeroed_slice::<u64>(count as usize + 1)?;
    seg.read(at, offsets)?;
    match offsets.windows(2).position(|pair| pair[0] > pair[1] || pair[1] > bytes) {
        Some(unit) => Err(seg_corrupt(format!("The {label} is out of order at unit {unit}."))),
        None => Ok(offsets),
    }
}
