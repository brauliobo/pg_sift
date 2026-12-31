use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sift_host::SiftError;
use sift_page::{ByteSink, ByteSource};

use super::workspace::{Spool, SpoolMark};

const WRITE_BUFFER: usize = 64 << 10;

/// Bytes in memory, and from `limit` bytes on in a file without a name.
#[derive(Debug)]
pub struct TemporaryFile {
    memory: Vec<u8>,
    limit: usize,
    dir: PathBuf,
    file: Option<File>,
    /// The bytes in the file. Those in memory follow them.
    written: u64,
}

impl TemporaryFile {
    /// Keeps up to `memory` bytes in memory, and the others in a file in `dir`.
    pub fn new(dir: &Path, memory: usize) -> Self {
        let (limit, dir) = (memory.max(WRITE_BUFFER), dir.to_owned());
        Self { memory: Vec::new(), limit, dir, file: None, written: 0 }
    }
}

/// The name goes as soon as the file is open, so nothing stays after a crash.
fn unnamed_file(dir: &Path) -> Result<File, SiftError> {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let path = dir.join(format!(".sift-{}-{}", std::process::id(), MADE.fetch_add(1, Ordering::Relaxed)));
    let file = OpenOptions::new().read(true).write(true).create_new(true).open(&path).map_err(failed("create"))?;
    fs::remove_file(&path).map_err(failed("unlink"))?;
    Ok(file)
}

fn failed(what: &'static str) -> impl Fn(io::Error) -> SiftError {
    move |why| SiftError::invalid(format!("sift: could not {what} a temporary file: {why}"))
}

impl ByteSink for TemporaryFile {
    fn tell(&self) -> u64 {
        self.written + self.memory.len() as u64
    }

    fn write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        self.memory.extend_from_slice(data);
        if self.memory.len() < self.limit {
            return Ok(());
        }
        let file = match &mut self.file {
            Some(file) => file,
            none => none.insert(unnamed_file(&self.dir)?),
        };
        file.write_all_at(&self.memory, self.written).map_err(failed("write"))?;
        self.written += self.memory.len() as u64;
        self.memory.clear();
        Ok(())
    }
}

impl Spool for TemporaryFile {
    type Reader<'s> = TemporaryReader<'s>;

    fn mark(&mut self) -> Result<SpoolMark, SiftError> {
        Ok(SpoolMark(self.tell()))
    }

    fn reader(&self, from: SpoolMark) -> Result<TemporaryReader<'_>, SiftError> {
        Ok(TemporaryReader { of: self, from: from.0 })
    }

    fn reader_memory(&self) -> usize {
        0
    }
}

#[derive(Debug)]
pub struct TemporaryReader<'s> {
    of: &'s TemporaryFile,
    from: u64,
}

impl ByteSource for TemporaryReader<'_> {
    fn len(&self) -> u64 {
        self.of.tell() - self.from
    }

    fn read(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let at = self.from + off;
        let (in_file, in_memory) = dst.split_at_mut(self.of.written.saturating_sub(at).min(dst.len() as u64) as usize);
        if let Some(file) = self.of.file.as_ref().filter(|_| !in_file.is_empty()) {
            file.read_exact_at(in_file, at).map_err(failed("read"))?;
        }
        if !in_memory.is_empty() {
            let start = (at + in_file.len() as u64 - self.of.written) as usize;
            let bytes = self.of.memory.get(start..start + in_memory.len());
            in_memory.copy_from_slice(
                bytes.ok_or_else(|| SiftError::invariant("sift: a temporary file is read after its end"))?,
            );
        }
        Ok(())
    }
}
