//! [`Section`]: a range of a stored object, in memory or behind a [`ByteSource`].

use core::cell::RefCell;
use core::fmt;

use sift_abi::bytes::range_within;
use sift_host::SiftError;
use sift_page::ByteSource;

/// A cheap handle to a range of a stored object. Every read is checked against the range.
///
/// Decode fixed-size records from [`Section::array`] or [`Section::view`] with `sift_abi::bytes`.
/// Copy a section to a `ByteSink` with `sink.append(&mut section)`.
#[derive(Copy, Clone)]
pub struct Section<'a> {
    object: Object<'a>,
    off: u64,
    len: u64,
}

#[derive(Copy, Clone)]
enum Object<'a> {
    Memory(&'a [u8]),
    Stream(&'a RefCell<dyn ByteSource + 'a>),
}

impl Object<'_> {
    fn is(&self, other: &Object<'_>) -> bool {
        match (self, other) {
            (Self::Memory(a), Object::Memory(b)) => core::ptr::eq(*a, *b),
            (Self::Stream(a), Object::Stream(b)) => core::ptr::addr_eq(*a, *b),
            _ => false,
        }
    }
}

impl fmt::Debug for Section<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Section")
            .field("off", &self.off)
            .field("len", &self.len)
            .field("in_memory", &matches!(self.object, Object::Memory(_)))
            .finish()
    }
}

impl Default for Section<'_> {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl<'a> From<&'a [u8]> for Section<'a> {
    fn from(bytes: &'a [u8]) -> Self {
        Self { object: Object::Memory(bytes), off: 0, len: bytes.len() as u64 }
    }
}

#[cold]
#[inline(never)]
pub fn outside() -> SiftError {
    SiftError::corrupt_index("corrupt scope object: bytes lie outside section")
}

impl<'a> Section<'a> {
    pub const EMPTY: Self = Self { object: Object::Memory(&[]), off: 0, len: 0 };

    /// An object of `len` bytes at the start of `source`, which may hold more: stored streams end with a full page.
    /// Sections of one source share its cached pages.
    pub fn stream<S: ByteSource + 'a>(source: &'a RefCell<S>, len: u64) -> Result<Self, SiftError> {
        if len > source.try_borrow().map_err(|_| reads_itself())?.len() {
            return Err(outside());
        }
        Ok(Self { object: Object::Stream(source), off: 0, len })
    }

    #[inline]
    pub const fn len(&self) -> u64 {
        self.len
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Where this section starts in its object.
    #[inline]
    pub const fn start(&self) -> u64 {
        self.off
    }

    #[inline]
    pub const fn fits(&self, off: u64, len: u64) -> bool {
        range_within(off, len, self.len)
    }

    fn check(&self, off: u64, len: u64) -> Result<(), SiftError> {
        if self.fits(off, len) { Ok(()) } else { Err(outside()) }
    }

    /// `len` bytes of this section from `off`.
    pub fn range(&self, off: u64, len: u64) -> Result<Self, SiftError> {
        self.check(off, len)?;
        Ok(Self { off: self.off + off, len, ..*self })
    }

    /// This section and `next`, when `next` starts where this one ends in the same object.
    pub fn join(&self, next: &Section<'_>) -> Option<Self> {
        let follows = self.object.is(&next.object) && self.off + self.len == next.off;
        follows.then(|| Self { len: self.len + next.len, ..*self })
    }

    /// Whether both are the same range of the same object.
    pub fn is_same(&self, other: &Section<'_>) -> bool {
        self.object.is(&other.object) && (self.off, self.len) == (other.off, other.len)
    }

    /// The bytes, when the object is in memory.
    #[inline]
    pub fn memory(&self) -> Option<&'a [u8]> {
        match self.object {
            Object::Memory(bytes) => bytes.get(self.off as usize..(self.off + self.len) as usize),
            Object::Stream(_) => None,
        }
    }

    #[inline]
    pub fn read(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.check(off, dst.len() as u64)?;
        let at = self.off + off;
        match self.object {
            Object::Memory(mut bytes) => bytes.read(at, dst),
            Object::Stream(source) => source.try_borrow_mut().map_err(|_| reads_itself())?.read(at, dst),
        }
    }

    /// The `N` bytes at `off`: one fixed-size record.
    #[inline]
    pub fn array<const N: usize>(&self, off: u64) -> Result<[u8; N], SiftError> {
        let mut bytes = [0; N];
        self.read(off, &mut bytes)?;
        Ok(bytes)
    }

    /// Record `idx` of an array of `N`-byte records that starts at `base`.
    #[inline]
    pub fn nth<const N: usize>(&self, base: u64, idx: u64) -> Result<[u8; N], SiftError> {
        let off = idx.checked_mul(N as u64).and_then(|off| off.checked_add(base));
        self.array(off.ok_or_else(outside)?)
    }

    /// The last `N` bytes, or `None` when the section is shorter.
    pub fn tail<const N: usize>(&self) -> Result<Option<[u8; N]>, SiftError> {
        self.len.checked_sub(N as u64).map(|off| self.array(off)).transpose()
    }

    /// `len` bytes from `off`: in place when the object is in memory, else read into `scratch`.
    pub fn view<'b>(&self, off: u64, len: usize, scratch: &'b mut Vec<u8>) -> Result<&'b [u8], SiftError>
    where
        'a: 'b,
    {
        let range = self.range(off, len as u64)?;
        if let Some(bytes) = range.memory() {
            return Ok(bytes);
        }
        scratch.clear();
        scratch.resize(len, 0);
        range.read(0, scratch)?;
        Ok(scratch)
    }
}

#[cold]
#[inline(never)]
fn reads_itself() -> SiftError {
    SiftError::invariant("a stored section reads itself")
}

impl ByteSource for Section<'_> {
    fn len(&self) -> u64 {
        self.len
    }

    fn read(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        Section::read(self, off, dst)
    }

    fn release(&mut self) {
        if let Object::Stream(source) = self.object
            && let Ok(mut source) = source.try_borrow_mut()
        {
            source.release();
        }
    }
}
