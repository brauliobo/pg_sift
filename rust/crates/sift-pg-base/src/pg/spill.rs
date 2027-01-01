//! Temporary files. `spill_pg` keeps them in PostgreSQL, `spill_embed` in the host of an embedded library.

use core::borrow::Borrow;
use core::ffi::c_int;
use core::marker::PhantomData;
use core::ops::Deref;

use sift_pg_sys::pg::FileSet;

#[cfg(not(feature = "host-pg"))]
use super::spill_embed::{Handle, Set};
#[cfg(feature = "host-pg")]
use super::spill_pg::{Handle, Set};

pub(super) const SEEK_SET: c_int = 0;

/// A temporary file with one position for reads and writes. Dropping it closes the file. Zero bytes are `None`.
#[derive(Debug)]
#[repr(transparent)]
pub struct SpillFile(pub(super) Handle, pub(super) PhantomData<*mut ()>);

/// Files with names that the processes of one parallel operation share. The set removes them when it ends.
#[derive(Copy, Clone, Debug)]
pub struct FileSetRef<'a>(pub(super) Set, pub(super) PhantomData<&'a FileSet>);

/// A new file in a file set, which other processes can open after [`finish`](Self::finish).
///
/// Dropping it before that closes the file without a word about bytes that could not be written.
#[derive(Debug)]
#[repr(transparent)]
#[must_use = "other processes can open the file only after finish"]
pub struct SharedSpill<'a>(pub(super) SpillFile, pub(super) PhantomData<FileSetRef<'a>>);

impl Borrow<SpillFile> for SharedSpill<'_> {
    fn borrow(&self) -> &SpillFile {
        &self.0
    }
}

impl Deref for SharedSpill<'_> {
    type Target = SpillFile;

    fn deref(&self) -> &SpillFile {
        &self.0
    }
}
