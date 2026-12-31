use core::ffi::c_char;
use core::marker::PhantomData;
use core::ptr;
use sift_pg_base::guard::opt_slice;

/// A term of a document, as C sees it.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTermFreq<'a> {
    term: *const c_char,
    length: u16,
    pub tf: u8,
    pub hash: u32,
    positions: *const u8,
    positions_length: u32,
    pub r#ref: u32,
    borrow: PhantomData<&'a [u8]>,
}

impl<'a> SiftTermFreq<'a> {
    /// `positions` is empty when the document keeps none for the term.
    #[inline]
    pub fn new(term: &'a [u8], hash: u32, tf: u8, positions: &'a [u8]) -> Self {
        Self {
            term: term.as_ptr().cast(),
            length: term.len() as u16,
            tf,
            hash,
            positions: if positions.is_empty() { ptr::null() } else { positions.as_ptr() },
            positions_length: positions.len() as u32,
            r#ref: 0,
            borrow: PhantomData,
        }
    }

    #[inline]
    pub fn term(&self) -> &'a [u8] {
        // SAFETY: the bytes were borrowed for `'a`, by `new` or by the C caller that lends the terms.
        unsafe { opt_slice(self.term.cast(), self.length as usize) }
    }

    #[inline]
    pub fn positions(&self) -> Option<&'a [u8]> {
        // SAFETY: as in `term`.
        (!self.positions.is_null()).then(|| unsafe { opt_slice(self.positions, self.positions_length as usize) })
    }
}

/// Keeps the allocation of a list of terms from one document to the next.
#[derive(Debug, Default)]
pub struct TermBuffer(Vec<SiftTermFreq<'static>>);

impl TermBuffer {
    /// An empty list for the terms of one document.
    #[inline]
    pub fn start<'t>(&mut self) -> &mut Vec<SiftTermFreq<'t>> {
        self.0.clear();
        // SAFETY: only the lifetime differs. The list is empty now, and nobody reads it again before the next `start`.
        unsafe { &mut *ptr::from_mut(&mut self.0).cast() }
    }

    pub fn shrink_if_over(&mut self, bytes: usize) {
        if self.0.capacity() * size_of::<SiftTermFreq<'_>>() > bytes {
            self.0 = Vec::new();
        }
    }
}
