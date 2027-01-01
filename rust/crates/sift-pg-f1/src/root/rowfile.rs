//! Rows that a build or a sort sets aside, in memory or in a temporary file.

use crate::core::rowpack::RowCodec;
use crate::core::rows::{Columns, LeafRow, RowBuf};
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::format::SIFT_CC_ALG_LZ4;
#[cfg(feature = "testing")]
use sift_abi::format::SIFT_CC_ALG_NONE;
use sift_f1_col::rowfile_driver::{self, RowFileDriver, RowFileHost};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtRef, PgVec, SpillFile};
use sift_pg_col::compress as colz;
#[cfg(feature = "testing")]
use sift_pg_col::test::gucs;

/// Where the blocks of a row file go.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Sink {
    /// Nowhere. Only their size counts.
    Count,
    Memory,
    File,
}

#[derive(Debug)]
struct RowFileBlock<'c> {
    cx: McxtRef<'c>,
    bytes: PgVec<'c, u8>,
}

impl<'c> RowFileBlock<'c> {
    fn new(cx: McxtRef<'c>) -> Self {
        Self { cx, bytes: PgVec::new_in(cx) }
    }
}

impl rowfile_driver::RowBuf for RowFileBlock<'_> {
    fn empty(&self) -> Self {
        Self::new(self.cx)
    }

    fn resize(&mut self, len: usize) -> Result<(), SiftError> {
        self.bytes.resize(len, 0)
    }

    fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}

struct Io<'f, 'c> {
    file: Option<&'f SpillFile>,
    blocks: core::marker::PhantomData<RowFileBlock<'c>>,
}

impl<'f> Io<'f, '_> {
    fn new(file: &'f Option<SpillFile>) -> Self {
        Self { file: file.as_ref(), blocks: core::marker::PhantomData }
    }

    fn file(&self) -> Result<&'f SpillFile, SiftError> {
        self.file.ok_or_else(|| SiftError::invariant("rows in memory have no file"))
    }
}

impl<'c> RowFileHost for Io<'_, 'c> {
    type Buf = RowFileBlock<'c>;

    fn alg(&self) -> u8 {
        #[cfg(feature = "testing")]
        if gucs::SIFT_TEST_COL_SPOOL_LAYER.load(Ordering::Relaxed) == 4 {
            return SIFT_CC_ALG_NONE;
        }
        SIFT_CC_ALG_LZ4
    }

    fn compress(&mut self, alg: u8, src: &[u8], dst: &mut RowFileBlock<'c>) -> Result<usize, SiftError> {
        dst.bytes.resize(colz::bound(alg, src.len()), 0)?;
        Ok(colz::compress(alg, 0, src, &mut dst.bytes).unwrap_or(0))
    }

    fn decompress(&mut self, alg: u8, src: &[u8], dst: &mut [u8]) -> Result<bool, SiftError> {
        Ok(colz::decompress(alg, src, dst).is_ok())
    }

    fn file_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        self.file()?.write(data)
    }

    fn file_rewind(&mut self) -> Result<(), SiftError> {
        self.file()?.rewind()
    }

    fn file_read_hdr(&mut self, hdr: &mut [u8; 8]) -> Result<bool, SiftError> {
        self.file()?.read_unless_end(hdr)
    }

    fn file_read_exact(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        self.file()?.read(dst)
    }
}

/// Rows in the order in which they came. Their blocks count for the memory context.
#[derive(Debug)]
pub(crate) struct PackedRowFile<'c> {
    codec: RowCodec<'c>,
    driver: RowFileDriver<RowFileBlock<'c>>,
    file: Option<SpillFile>,
    rows: u64,
}

impl<'c> PackedRowFile<'c> {
    /// Rows with their versions if `versions`, in blocks of about `block` bytes.
    pub(crate) fn new(
        cx: McxtRef<'c>,
        columns: Columns<'c>,
        sink: Sink,
        block: usize,
        versions: bool,
    ) -> Result<Self, SiftError> {
        let file = if sink == Sink::File { Some(SpillFile::for_transaction()?) } else { None };
        let driver = RowFileDriver::new(block, sink == Sink::Memory, file.is_some(), versions, RowFileBlock::new(cx));
        Ok(Self { codec: RowCodec::new(columns), driver, file, rows: 0 })
    }

    /// # Safety
    /// The schema lives through the reset of the context that owns the file.
    pub(crate) unsafe fn in_context(
        cx: &'c sift_abi::HostMemCtx,
        schema: &'c crate::table::col::api::SiftColSchema,
        sink: Sink,
        block: usize,
    ) -> Result<*mut Self, SiftError> {
        unsafe {
            let file = Self::new(cx, Columns::of(schema), sink, block, false)?;
            let (file, _) = crate::pg::mcxt::pg_own_box(cx.as_ptr(), file)?;
            Ok(file)
        }
    }

    /// Adds a row. `packed` is room for its bytes, which many files can share.
    pub(crate) fn put(
        &mut self,
        row: &LeafRow<'_>,
        [xmin, cmin]: [u32; 2],
        packed: &mut Vec<u8>,
    ) -> Result<(), SiftError> {
        packed.clear();
        self.codec.pack(row, packed)?;
        self.driver.put_row(&mut Io::new(&self.file), packed, xmin, cmin)?;
        self.rows += 1;
        Ok(())
    }

    /// Ends the last block. Only [`next`](Self::next) may follow.
    pub(crate) fn seal(&mut self) -> Result<(), SiftError> {
        self.driver.seal(&mut Io::new(&self.file))?;
        self.file.as_ref().map_or(Ok(()), SpillFile::finish)
    }

    /// Removes the file, whose rows are read.
    pub(crate) fn close(&mut self) {
        self.file = None;
        self.driver = RowFileDriver::new(0, false, false, false, RowFileBlock::new(self.driver.blk.cx));
    }

    /// The bytes of the finished blocks.
    pub(crate) const fn bytes(&self) -> u64 {
        self.driver.bytes
    }

    pub(crate) const fn rows(&self) -> u64 {
        self.rows
    }

    /// The next row and its version. The values are in `buf`, or in the block that this value holds.
    pub(crate) fn next<'r>(&'r mut self, buf: &'r mut RowBuf) -> Result<Option<(LeafRow<'r>, [u32; 2])>, SiftError> {
        let Some((xmin, cmin, start)) = self.driver.next_row_prep(&mut Io::new(&self.file))? else {
            return Ok(None);
        };
        let (row, used) = self.codec.unpack(&self.driver.blk.bytes[start..], buf)?;
        self.driver.at = start + used;
        Ok(Some((row, [xmin, cmin])))
    }

    #[cfg(feature = "testing")]
    pub(crate) fn note_spilled(&self) {
        gucs::SIFT_TEST_COL_SPILL_BYTES.fetch_add(self.bytes() as i32, Ordering::Relaxed);
        gucs::SIFT_TEST_COL_SPILL_ROWS.fetch_add(self.rows() as i32, Ordering::Relaxed);
    }
}
