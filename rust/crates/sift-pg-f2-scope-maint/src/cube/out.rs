use crate::abi::consts::MAX_ALLOC_SIZE;
use crate::cube::abi::{Section, sift_f2a_phase_visit_emit};
use core::ffi::c_void;
use core::ptr::{self, NonNull};
use sift_f2_cube::section::outside;
use sift_host::SiftError;
use sift_pg_base::pg::PgBytes;
use sift_pg_f2_storage::host::{Record, record_bytes};

/// Where the bytes of a stored summary go: a buffer, a pool, a file or another process.
pub trait ScopeOut {
    fn append(&mut self, bytes: &[u8]) -> Result<(), SiftError>;
    /// The bytes appended so far, with those that are only referenced.
    fn len(&self) -> u64;
    /// Takes `len` bytes of `section` by reference or as compressed blocks, and says whether it did.
    fn borrow(&mut self, _section: Section<'_>, _off: u64, _len: u64) -> Result<bool, SiftError> {
        Ok(false)
    }
    /// The reader of the stored summary whose bytes [`Self::borrow`] can reference.
    fn borrow_source(&self) -> *const c_void {
        ptr::null()
    }
    fn takes_marks(&self) -> bool {
        false
    }
    fn takes_reused_marks(&self) -> bool {
        false
    }
    fn refers_to_reused(&self) -> bool {
        false
    }
    /// Notes that the appended bytes at `off` are one stored unit.
    fn mark(&mut self, _off: u64, _len: u64, _tag: u16) -> Result<(), SiftError> {
        Ok(())
    }
    /// Appends the unit that the older summary stores at `old_off` by reference, and says whether it did.
    fn mark_reused(&mut self, _old_off: u64, _len: u64, _tag: u16) -> Result<bool, SiftError> {
        Ok(false)
    }
    fn write_at(&mut self, _off: u64, _bytes: &[u8]) -> Result<(), SiftError> {
        Err(SiftError::invariant("scope output: it takes appended bytes only"))
    }
    /// Whether the maintenance step has no budget left for more output.
    fn stopped(&self) -> bool {
        false
    }
}

impl dyn ScopeOut + '_ {
    pub fn put<T: Record>(&mut self, record: &T) -> Result<(), SiftError> {
        self.append(record_bytes(core::slice::from_ref(record)))
    }
    pub fn put_all<T: Record>(&mut self, records: &[T]) -> Result<(), SiftError> {
        self.append(record_bytes(records))
    }
    pub fn put_at<T: Record>(&mut self, off: u64, record: &T) -> Result<(), SiftError> {
        self.write_at(off, record_bytes(core::slice::from_ref(record)))
    }
    /// Appends zeros up to a multiple of 8 bytes.
    pub fn pad(&mut self) -> Result<(), SiftError> {
        self.append(&[0; 7][..(self.len().wrapping_neg() & 7) as usize])
    }
}

/// An output that the caller of a build owns, or none.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct OutRef(Option<NonNull<dyn ScopeOut>>);
sift_pg_base::from_zeros!(OutRef);
impl OutRef {
    /// # Safety
    /// `out` outlives every copy of the reference, and nobody else uses it while [`Self::get`] lends it.
    pub unsafe fn new(out: &mut (dyn ScopeOut + 'static)) -> Self {
        Self(Some(NonNull::from(out)))
    }
    pub fn is_none(self) -> bool {
        self.0.is_none()
    }
    /// # Safety
    /// As for [`Self::get`].
    pub unsafe fn borrow_source(self) -> *const c_void {
        unsafe { self.get() }.map_or(ptr::null(), |out| out.borrow_source())
    }
    /// # Safety
    /// As for [`Self::new`]: no other borrow of the output is in use.
    pub unsafe fn get<'a>(self) -> Option<&'a mut (dyn ScopeOut + 'static)> {
        self.0.map(|mut out| unsafe { out.as_mut() })
    }
    /// # Safety
    /// As for [`Self::get`].
    pub unsafe fn required<'a>(self) -> Result<&'a mut (dyn ScopeOut + 'static), SiftError> {
        unsafe { self.get() }.ok_or_else(|| SiftError::invariant("scope build: no output"))
    }
}

impl ScopeOut for PgBytes<'_> {
    fn append(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        sift_f2a_phase_visit_emit(1);
        PgBytes::append(self, bytes)
    }
    fn len(&self) -> u64 {
        PgBytes::len(self) as u64
    }
}

impl ScopeOut for Vec<u8> {
    fn append(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        if self.as_slice().len() + bytes.len() >= MAX_ALLOC_SIZE {
            return Err(SiftError::limit(
                "scope summary packed blob exceeds 1 GiB limit",
                "Use fewer keys per member or cluster the scope.",
            ));
        }
        self.extend_from_slice(bytes);
        Ok(())
    }
    fn len(&self) -> u64 {
        self.as_slice().len() as u64
    }
    fn write_at(&mut self, off: u64, bytes: &[u8]) -> Result<(), SiftError> {
        self.get_mut(off as usize..)
            .and_then(|rest| rest.get_mut(..bytes.len()))
            .ok_or_else(outside)?
            .copy_from_slice(bytes);
        Ok(())
    }
}
