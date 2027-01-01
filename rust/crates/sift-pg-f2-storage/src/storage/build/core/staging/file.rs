//! Temporary files of a build, private to a backend or in a set that its workers share.

use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::pg::{PgMcxtGuard, guard};
use sift_pg_sys::pg;

/// A place in a temporary file, which PostgreSQL keeps in segments of at most 1 GB.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FilePos {
    segment: i32,
    offset: i64,
}

impl FilePos {
    pub const fn pack(self) -> u64 {
        (self.segment as u64) << 32 | self.offset as u64
    }

    pub const fn unpack(from: u64) -> Self {
        Self { segment: (from >> 32) as i32, offset: (from & u32::MAX as u64) as i64 }
    }

    /// The place `bytes` further on. A seek finds its segment.
    pub const fn plus(self, bytes: usize) -> Self {
        Self { offset: self.offset + bytes as i64, ..self }
    }

    pub const fn offset(self) -> usize {
        self.offset as usize
    }

    pub const fn is_past(self, bytes: usize) -> bool {
        self.segment > 0 || self.offset > bytes as i64
    }
}

/// Names the file to which worker `worker` spills the parts of bucket `bucket`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SpillName {
    pub bucket: usize,
    pub worker: usize,
}

impl SpillName {
    fn text(self) -> String {
        format!("f2_b{:02}_w{:02}\0", self.bucket, self.worker)
    }
}

/// The files that the workers of a build share.
#[derive(Copy, Clone, Debug)]
pub struct SharedFiles(*mut pg::FileSet);

impl SharedFiles {
    /// # Safety
    /// `set` must stay attached while this value or a file of it is in use.
    pub unsafe fn new(set: &core::cell::UnsafeCell<pg::SharedFileSet>) -> Self {
        // SAFETY: the caller promises that the set is there.
        Self(unsafe { &raw mut (*set.get()).fs })
    }

    pub fn delete(self, name: SpillName) -> Result<(), SiftError> {
        let name = name.text();
        // SAFETY: `new` was promised that the set is attached, and the name ends with a zero byte.
        guard(|| unsafe { pg::BufFileDeleteFileSet(self.0, name.as_ptr().cast(), true) })?;
        Ok(())
    }
}

/// An open temporary file. After an error its resource owner closes it.
#[derive(Debug)]
pub struct StageFile(*mut pg::BufFile);

impl StageFile {
    /// # Safety
    /// `cx` must outlive the file, and the transaction of the call must outlive every use of it.
    pub unsafe fn create(cx: &HostMemCtx, shared: Option<(SharedFiles, SpillName)>) -> Result<Self, SiftError> {
        // SAFETY: the caller promises that the context is live.
        let _in = unsafe { PgMcxtGuard::switch(cx.as_ptr()) };
        let name = shared.map(|(set, name)| (set.0, name.text()));
        // SAFETY: a set is attached, and its names end with a zero byte.
        let file = guard(|| unsafe {
            match &name {
                Some((set, name)) => pg::BufFileCreateFileSet(*set, name.as_ptr().cast()),
                None => pg::BufFileCreateTemp(false),
            }
        })?;
        Ok(Self(file))
    }

    /// Opens for reading what another worker, or this one before, wrote and let go.
    ///
    /// # Safety
    /// As for [`Self::create`].
    pub unsafe fn open(cx: &HostMemCtx, set: SharedFiles, name: SpillName) -> Result<Self, SiftError> {
        const O_RDONLY: i32 = 0;
        // SAFETY: the caller promises that the context is live.
        let _in = unsafe { PgMcxtGuard::switch(cx.as_ptr()) };
        let name = name.text();
        // SAFETY: the set is attached, and the name ends with a zero byte.
        let file = guard(|| unsafe { pg::BufFileOpenFileSet(set.0, name.as_ptr().cast(), O_RDONLY, false) })?;
        Ok(Self(file))
    }

    /// Where the next write goes after a write or a seek.
    pub fn pos(&self) -> FilePos {
        let mut at = FilePos::default();
        // SAFETY: the file is open.
        unsafe { pg::BufFileTell(self.0, &mut at.segment, &mut at.offset) };
        at
    }

    pub fn seek(&mut self, to: FilePos) -> Result<(), SiftError> {
        const SEEK_SET: i32 = 0;
        // SAFETY: the file is open.
        if guard(|| unsafe { pg::BufFileSeek(self.0, to.segment, to.offset, SEEK_SET) })? != 0 {
            return Err(SiftError::corrupt_index("sift: staged build reduce seek failed"));
        }
        Ok(())
    }

    pub fn write(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        // SAFETY: the file is open.
        guard(|| unsafe { pg::BufFileWrite(self.0, bytes.as_ptr().cast(), bytes.len()) })?;
        Ok(())
    }

    /// Reads what is at `at` and returns how many bytes there were for `to`.
    pub fn read(&mut self, at: FilePos, to: &mut [u8]) -> Result<usize, SiftError> {
        self.seek(at)?;
        // SAFETY: the file is open.
        Ok(guard(|| unsafe { pg::BufFileRead(self.0, to.as_mut_ptr().cast(), to.len()) })?)
    }

    pub fn close(self) -> Result<(), SiftError> {
        // SAFETY: the file is open, and nobody uses it any more.
        guard(|| unsafe { pg::BufFileClose(self.0) })?;
        Ok(())
    }

    /// Lets the other workers read the file.
    pub fn share(self) -> Result<(), SiftError> {
        // SAFETY: the file is open, and was created in a set when the pool of the build is shared.
        guard(|| unsafe { pg::BufFileExportFileSet(self.0) })?;
        self.close()
    }
}
