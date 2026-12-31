use crate::consts::SIFT_SPILL_MIN_PARTS;
use crate::shared::plan::spill::SIFT_SPILL_MAX_PARTS;
use sift_agg_exec::spill_records::{RecordHeader, RecordReader};
use sift_host::{SiftError, SqlState};
use sift_pg_base::pg::{PgError, SpillFile, check_interrupts};
const ROWS_PER_CHECK: u32 = 1024;
/// Records that wait for one write to their file. A few of them already make the calls of PostgreSQL cheap.
const PART_STAGE_BYTES: usize = 1024;
/// What PostgreSQL holds for an open file.
const FILE_BYTES: u64 = 8192;
#[derive(Debug, Default)]
struct PartFile {
    file: Option<SpillFile>,
    /// Records that are not in the file yet.
    stage: Vec<u8>,
    records: u64,
    bytes: u64,
    was_read: bool,
}
/// Records in a power of two of partitions, each of which goes to a temporary file. One partition at a time
/// can be read, as often as needed, and is not written to after that.
#[derive(Debug)]
pub struct SpillPartitions {
    parts: Box<[PartFile]>,
    stage_bytes: usize,
    reading: u32,
    reader: RecordReader,
    calls: u32,
}
/// Says which partition ran out of disk space.
#[cold]
fn of_part(error: SiftError, part: u32, nparts: usize) -> SiftError {
    let full = [SqlState::new(b"53400"), SqlState::new(b"58030"), SqlState::new(b"53100")];
    if !full.contains(&error.sqlstate()) {
        return error;
    }
    let place =
        format!("partition {part} of {nparts} of the spill files of an aggregate scan; more work_mem spills less");
    PgError::from(error).inner_context(place).into()
}
pub fn sift_spill_nparts(expect_bytes: u64, budget_bytes: u64) -> u32 {
    let want = expect_bytes.checked_div(budget_bytes).map_or(u64::from(SIFT_SPILL_MAX_PARTS), |q| q + 1);
    let mut n = SIFT_SPILL_MIN_PARTS;
    for _ in 0..32 {
        if n >= SIFT_SPILL_MAX_PARTS || u64::from(n) >= want.saturating_mul(2) {
            break;
        }
        n <<= 1;
    }
    n
}
impl SpillPartitions {
    pub fn new(nparts: u32) -> Result<Self, SiftError> {
        Self::with_stage(nparts, PART_STAGE_BYTES)
    }
    /// A set that collects `stage_bytes` of a partition before it writes them.
    pub fn with_stage(nparts: u32, stage_bytes: usize) -> Result<Self, SiftError> {
        if nparts < 2 || !nparts.is_power_of_two() {
            return Err(SiftError::invariant("spill: partition count is no power of two"));
        }
        let parts = core::iter::repeat_with(PartFile::default).take(nparts as usize).collect();
        Ok(Self { parts, stage_bytes, reading: 0, reader: RecordReader::default(), calls: 0 })
    }
    pub fn nparts(&self) -> u32 {
        self.parts.len() as u32
    }
    pub fn records(&self, part: u32) -> u64 {
        self.parts[part as usize].records
    }
    pub fn bytes(&self, part: u32) -> u64 {
        self.parts[part as usize].bytes
    }
    pub fn total_records(&self) -> u64 {
        self.parts.iter().map(|part| part.records).sum()
    }
    pub fn total_bytes(&self) -> u64 {
        self.parts.iter().map(|part| part.bytes).sum()
    }
    pub fn memory(&self) -> u64 {
        let open = self.parts.iter().filter(|part| part.file.is_some()).count() as u64;
        let staged: usize = self.parts.iter().map(|part| part.stage.capacity()).sum();
        72 + self.parts.len() as u64 * 24 + open * FILE_BYTES + staged as u64
    }
    fn count_call(&mut self) -> Result<(), SiftError> {
        self.calls = self.calls.wrapping_add(1);
        if self.calls.is_multiple_of(ROWS_PER_CHECK) { check_interrupts() } else { Ok(()) }
    }
    /// Writes what waits for a partition, then `bytes`.
    fn write(&mut self, part: u32, bytes: &[&[u8]]) -> Result<(), SiftError> {
        let nparts = self.parts.len();
        let PartFile { file, stage, .. } = &mut self.parts[part as usize];
        let file = match file {
            Some(file) => file,
            none => none.insert(SpillFile::for_query()?),
        };
        for bytes in [stage.as_slice()].iter().chain(bytes).filter(|bytes| !bytes.is_empty()) {
            file.write(bytes).map_err(|error| of_part(error, part, nparts))?;
        }
        stage.clear();
        Ok(())
    }
    pub fn put(&mut self, part: u32, tag: u64, body: &[u8]) -> Result<(), SiftError> {
        self.count_call()?;
        let stage_bytes = self.stage_bytes;
        let len = u32::try_from(body.len()).map_err(|_| SiftError::limit("a spilled record exceeds 4 GB", ""))?;
        let header = RecordHeader::new(tag, len);
        let header = header.as_bytes();
        let size = header.len() + body.len();
        let to = &mut self.parts[part as usize];
        if to.was_read {
            return Err(SiftError::invariant("a spill partition is written after it was read"));
        }
        to.records += 1;
        to.bytes += size as u64;
        if size > stage_bytes {
            return self.write(part, &[header, body]);
        }
        if to.stage.len() + size > stage_bytes {
            self.write(part, &[])?;
        }
        let stage = &mut self.parts[part as usize].stage;
        stage.reserve_exact(stage_bytes - stage.len());
        stage.extend_from_slice(header);
        stage.extend_from_slice(body);
        Ok(())
    }
    /// Writes out what waits for a partition and gives its memory back.
    fn flush_part(&mut self, part: u32) -> Result<(), SiftError> {
        if !self.parts[part as usize].stage.is_empty() {
            self.write(part, &[])?;
        }
        self.parts[part as usize].stage = Vec::new();
        Ok(())
    }
    /// Writes out everything that waits and gives its memory back.
    pub fn flush(&mut self) -> Result<(), SiftError> {
        (0..self.nparts()).try_for_each(|part| self.flush_part(part))
    }
    /// Starts to read a partition from its first record.
    pub fn read(&mut self, part: u32) -> Result<(), SiftError> {
        self.flush_part(part)?;
        let nparts = self.parts.len();
        let from = &mut self.parts[part as usize];
        from.was_read = true;
        self.reading = part;
        self.reader.restart(if from.file.is_some() { from.bytes } else { 0 });
        from.file.as_ref().map_or(Ok(()), SpillFile::rewind).map_err(|error| of_part(error, part, nparts))
    }
    /// The tag and the bytes of the next record of the partition that is read.
    #[inline]
    pub fn next(&mut self) -> Result<Option<(u64, &[u8])>, SiftError> {
        self.count_call()?;
        match &self.parts[self.reading as usize].file {
            Some(file) => self.reader.next(|to| file.read(to)),
            None => Ok(None),
        }
    }
    /// Lets `next` return its last record again.
    pub fn unread(&mut self) {
        self.reader.unread();
    }
    /// Removes the records of a partition. Their number and size stay known.
    pub fn drop_part(&mut self, part: u32) {
        if self.reading == part {
            self.reader = RecordReader::default();
        }
        let part = &mut self.parts[part as usize];
        (part.file, part.stage) = (None, Vec::new());
    }
}
