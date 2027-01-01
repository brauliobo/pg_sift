use core::{
    any::Any,
    cell::{Cell, RefCell, UnsafeCell},
    fmt,
    marker::PhantomData,
    ops::{Deref, DerefMut},
    ptr::{self, NonNull},
};
use sift_f2_cube::{list_cube::SlcRangeSource, section::outside};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;

/// A record whose memory bytes are its stored bytes.
///
/// # Safety
/// Every byte pattern must be a valid value and the layout must have no padding.
pub unsafe trait Record: Copy {}

/// Implements `Record` for `#[repr(C)]` structs after checking their fields and that they have no padding.
#[macro_export]
macro_rules! records {
    ($($ty:ty { $($field:ident),+ $(,)? })+) => { $(
        const _: () = {
            const fn field_size<T, F: $crate::host::Record>(_: fn(T) -> F) -> usize {
                ::core::mem::size_of::<F>()
            }
            assert!(0 $(+ field_size(|r: $ty| r.$field))+ == ::core::mem::size_of::<$ty>());
        };
        // SAFETY: every field is a `Record` and the fields fill the whole struct.
        unsafe impl $crate::host::Record for $ty {}
    )+ };
}

macro_rules! scalar_records {
    ($($ty:ty),*) => { $(
        // SAFETY: integers and IEEE floats have no padding and no invalid bit patterns.
        unsafe impl Record for $ty {}
    )* };
}
scalar_records!(u8, i8, u16, i16, u32, i32, u64, i64, usize, f64);

#[cfg(feature = "host-pg")]
records! {
    sift_f2_scope_store::ctree_flip_exec::CScopeKeyRangeChunk {
        key_lo, key_hi, hot_off, cold_off, key_first, key_count, l1_first, l1_count, l0_first, l0_count, hot_len,
        hot_raw_len, hot_crc, cold_len, cold_raw_len, cold_crc,
    }
}

// SAFETY: arrays add no padding between their elements.
unsafe impl<T: Record, const N: usize> Record for [T; N] {}

struct Zeroed<T>(T);
// SAFETY: a `Record` accepts every byte pattern.
unsafe impl<T: Record> FromZeros for Zeroed<T> {}

#[inline]
pub fn record_bytes<T: Record>(records: &[T]) -> &[u8] {
    // SAFETY: a `Record` has no padding, so all of its bytes are initialized.
    unsafe { sift_pg_base::guard::opt_slice(records.as_ptr().cast(), size_of_val(records)) }
}

#[inline]
pub fn record_bytes_mut<T: Record>(records: &mut [T]) -> &mut [u8] {
    // SAFETY: a `Record` has no padding and accepts every byte pattern.
    unsafe { sift_pg_base::guard::opt_slice_mut(records.as_mut_ptr().cast(), size_of_val(records)) }
}

/// A source that copies `dst.len()` bytes from `off`.
pub trait SectionRead {
    fn read_at(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError>;
}

/// What a section reads from: a `SectionRead` behind a shared reference.
pub trait SectionSource {
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError>;

    fn shared(&self) -> Option<&dyn Any> {
        None
    }
}

impl<T: SectionRead> SectionSource for RefCell<T> {
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.try_borrow_mut().map_err(|_| SiftError::invariant("a scope section reads itself"))?.read_at(off, dst)
    }
}

/// A reader that its owner also uses through a pointer.
#[repr(transparent)]
struct SharedReader<T>(UnsafeCell<T>);

impl<T: SectionRead + 'static> SectionSource for SharedReader<T> {
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        // SAFETY: `Section::shared` got a pointer that nobody else uses during a read.
        unsafe { &mut *self.0.get() }.read_at(off, dst)
    }

    fn shared(&self) -> Option<&dyn Any> {
        Some(self)
    }
}

/// A byte range of a scope object, in memory or behind a host reader. C layout of `SiftScopeSection`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct Section<'a> {
    bytes: *const u8,
    len: u64,
    off: u64,
    source: Option<&'a (dyn SectionSource + 'a)>,
}

impl fmt::Debug for Section<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Section")
            .field("off", &self.off)
            .field("len", &self.len)
            .field("stream", &self.is_stream())
            .finish_non_exhaustive()
    }
}

impl Default for Section<'_> {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl<'a> From<&'a [u8]> for Section<'a> {
    fn from(bytes: &'a [u8]) -> Self {
        Self { bytes: bytes.as_ptr(), len: bytes.len() as u64, ..Self::EMPTY }
    }
}

impl<'a> Section<'a> {
    pub const EMPTY: Self = Self { bytes: core::ptr::null(), len: 0, off: 0, source: None };

    /// A section of `len` bytes that another writer holds: it has a length and no bytes to read.
    pub const fn unreadable(len: u64) -> Self {
        Self { len, ..Self::EMPTY }
    }

    pub fn stream<T: SectionRead>(source: &'a RefCell<T>, len: u64) -> Self {
        Self { len, source: Some(source), ..Self::EMPTY }
    }

    /// The first `len` bytes of a reader that its owner also uses.
    ///
    /// # Safety
    /// `reader` must stay valid during `'a`, and nothing else may use it during a read of the section.
    pub unsafe fn shared<T: SectionRead + 'static>(reader: *mut T, len: u64) -> Self {
        // SAFETY: `SharedReader` is transparent over `T`, and the caller keeps `reader` valid.
        Self { len, source: Some(unsafe { &*reader.cast::<SharedReader<T>>() }), ..Self::EMPTY }
    }

    /// The reader given to `shared`, when it is a `T`.
    pub fn reader<T: 'static>(&self) -> Option<*mut T> {
        self.source?.shared()?.downcast_ref::<SharedReader<T>>().map(|shared| shared.0.get())
    }

    fn source_addr(&self) -> usize {
        self.source.map_or(0, |source| core::ptr::from_ref(source).addr())
    }

    #[inline]
    pub const fn len(&self) -> u64 {
        self.len
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn fits(&self, off: u64, len: u64) -> bool {
        off <= self.len && len <= self.len - off
    }

    #[inline]
    pub fn memory(&self) -> Option<&'a [u8]> {
        // SAFETY: a non-null `bytes` addresses `len` initialized bytes for `'a`.
        (!self.bytes.is_null()).then(|| unsafe { sift_pg_base::guard::opt_slice(self.bytes, self.len as usize) })
    }

    /// This section and `next`, when `next` continues it inside the same source.
    pub fn join(&self, next: &Self) -> Option<Self> {
        let same = next.bytes.is_null() && self.source_addr() == next.source_addr();
        let follows = self.bytes.is_null() && self.off + self.len == next.off;
        (same && follows).then_some(Self { len: self.len + next.len, ..*self })
    }

    /// The object of `len` bytes that this section is a range of.
    ///
    /// # Safety
    /// Every `range` that led to this section must have started from an object of at least `len` bytes.
    pub unsafe fn whole(&self, len: u64) -> Self {
        // SAFETY: `off` is the distance from the start of the object, which holds `len` bytes.
        let bytes = if self.bytes.is_null() { self.bytes } else { unsafe { self.bytes.sub(self.off as usize) } };
        Self { bytes, len, off: 0, ..*self }
    }

    /// The same section with a lifetime that the compiler does not check.
    ///
    /// # Safety
    /// What this section reads from must stay readable for all of `'b`.
    #[inline]
    pub const unsafe fn unbound<'b>(self) -> Section<'b> {
        // SAFETY: only the lifetime changes, and the caller keeps the source readable for `'b`.
        unsafe { (&raw const self).cast::<Section<'b>>().read() }
    }

    /// Offset of this section inside the object it is a range of.
    #[inline]
    pub const fn reader_off(&self) -> u64 {
        self.off
    }

    /// Whether the bytes come from a reader instead of memory.
    #[inline]
    pub const fn is_stream(&self) -> bool {
        self.source.is_some()
    }

    pub fn range(&self, off: u64, len: u64) -> Result<Self, SiftError> {
        if !self.fits(off, len) {
            return Err(outside());
        }
        Ok(match self.memory() {
            Some(bytes) => Self { off: self.off + off, ..Self::from(&bytes[off as usize..(off + len) as usize]) },
            None => Self { len, off: self.off + off, ..*self },
        })
    }

    #[inline]
    pub fn read_into(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        if !self.fits(off, dst.len() as u64) {
            return Err(outside());
        }
        match self.memory() {
            _ if dst.is_empty() => Ok(()),
            Some(bytes) => {
                dst.copy_from_slice(&bytes[off as usize..][..dst.len()]);
                Ok(())
            }
            None => self.source.ok_or_else(outside)?.read_at(self.off + off, dst),
        }
    }

    #[inline]
    pub fn read_slice<T: Record>(&self, off: u64, dst: &mut [T]) -> Result<(), SiftError> {
        self.read_into(off, record_bytes_mut(dst))
    }

    #[inline]
    pub fn read<T: Record>(&self, off: u64) -> Result<T, SiftError> {
        let mut record = Zeroed::<T>::new_zeroed().0;
        self.read_slice(off, core::slice::from_mut(&mut record))?;
        Ok(record)
    }

    /// The `idx`-th record of an array that starts at `base`.
    #[inline]
    pub fn read_nth<T: Record>(&self, base: u64, idx: impl Into<u64>) -> Result<T, SiftError> {
        self.read(base + idx.into() * size_of::<T>() as u64)
    }

    /// The record that ends the section, unless the section is too short to hold it.
    #[inline]
    pub fn read_tail<T: Record>(&self) -> Result<Option<T>, SiftError> {
        self.len.checked_sub(size_of::<T>() as u64).map(|off| self.read(off)).transpose()
    }

    #[inline]
    pub fn view(&self, off: u64, len: u64) -> Result<SectionBytes<'a>, SiftError> {
        if !self.fits(off, len) {
            return Err(outside());
        }
        if let Some(bytes) = self.memory() {
            return Ok(SectionBytes::Mapped(&bytes[off as usize..(off + len) as usize]));
        }
        Ok(SectionBytes::Copied(self.read_owned(off, len as usize)?, PhantomData))
    }

    pub fn read_owned(&self, off: u64, len: usize) -> Result<HostBytes, SiftError> {
        let mut copy = HostBytes::zeroed(len)?;
        self.read_into(off, &mut copy)?;
        Ok(copy)
    }
}

impl SlcRangeSource for Section<'_> {
    #[inline]
    fn len(&self) -> u64 {
        self.len
    }

    #[inline]
    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.read_into(off, dst)
    }
}

/// Bytes of a section: borrowed when it is in memory, else copied to the current memory context.
#[derive(Debug)]
pub enum SectionBytes<'a> {
    Mapped(&'a [u8]),
    Copied(HostBytes, PhantomData<&'a [u8]>),
}

impl SectionBytes<'_> {
    /// The address of the bytes. A copy stays in the memory context that was current when it was made.
    pub fn into_raw(self) -> *const [u8] {
        match self {
            Self::Mapped(bytes) => bytes,
            Self::Copied(copy, _) => copy.into_raw(),
        }
    }
}

impl Deref for SectionBytes<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        match self {
            Self::Mapped(bytes) => bytes,
            Self::Copied(bytes, _) => bytes,
        }
    }
}

/// An owned allocation of the memory context that was current when it was made.
#[derive(Debug)]
pub struct HostBytes {
    ptr: NonNull<u8>,
    len: usize,
}

impl HostBytes {
    pub fn zeroed(len: usize) -> Result<Self, SiftError> {
        let ptr = NonNull::new(sift_pg_base::pg::mcxt::pg_alloc_cur(len, true)?)
            .ok_or_else(|| SiftError::invariant("null host allocation"))?;
        Ok(Self { ptr, len })
    }

    /// Leaves the allocation to its memory context. An empty section still owns the one-byte `palloc`.
    pub fn into_raw(self) -> *mut [u8] {
        let this = core::mem::ManuallyDrop::new(self);
        ptr::slice_from_raw_parts_mut(this.ptr.as_ptr(), this.len)
    }
}

impl Deref for HostBytes {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: `zeroed` initialized `len` bytes that this owner keeps until it drops.
        unsafe { sift_pg_base::guard::opt_slice(self.ptr.as_ptr(), self.len) }
    }
}

impl DerefMut for HostBytes {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `deref`, and `self` is exclusive.
        unsafe { sift_pg_base::guard::opt_slice_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for HostBytes {
    fn drop(&mut self) {
        // SAFETY: this is the only owner of the allocation.
        unsafe { sift_pg_base::c::sift_host_free(self.ptr.as_ptr()) };
    }
}

/// A `SiftScopeSection` field of a C record. A lazy section replaces itself on its first read, so the field is a `Cell`.
#[repr(transparent)]
#[derive(Debug, Default)]
pub struct SiftScopeSectionC(Cell<Section<'static>>);
sift_pg_base::from_zeros!(SiftScopeSectionC);

impl SiftScopeSectionC {
    #[inline]
    pub const fn get(&self) -> Section<'_> {
        self.0.get()
    }

    #[inline]
    pub const fn len(&self) -> u64 {
        self.get().len
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn clear(&self) {
        self.0.set(Section::EMPTY);
    }

    /// # Safety
    /// What `section` reads from must stay readable for as long as this record is read.
    #[inline]
    pub unsafe fn set(&self, section: Section<'_>) {
        // SAFETY: the caller keeps the source readable.
        self.0.set(unsafe { section.unbound() });
    }
}
