//! The files of an index directory: whole writes, synced, with the messages of the plugin.
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use sift_host::SiftError;

use crate::documents::{Change, Event};

/// The bytes of an event in the log.
pub const EVENT: usize = 24;

/// A number this process gives out once.
pub fn number() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

/// What the system says of an error, without its number.
pub fn reason(error: &io::Error) -> String {
    let text = error.to_string();
    text.split_once(" (os error").map_or(text.as_str(), |(what, _)| what).to_owned()
}

/// `sift: could not <what> <path>: <reason>`
pub fn failed<'a>(what: &'a str, path: &'a str) -> impl Fn(io::Error) -> SiftError + 'a {
    move |error| SiftError::invalid(format!("sift: could not {what} {path}: {}", reason(&error)))
}

/// After a rename the new name is in use whatever this says, so a file system without it is no failure of the call.
pub fn sync_dir(dir: &str) {
    let _ = File::open(dir).and_then(|dir| dir.sync_all());
}

/// Writes a new file and brings it to the disk.
pub fn write_new(path: &str, bytes: &[u8]) -> Result<(), SiftError> {
    let mut file = File::create(path).map_err(failed("create", path))?;
    file.write_all(bytes).map_err(failed("write", path))?;
    file.sync_all().map_err(failed("sync", path))
}

/// Puts the bytes into `dir/name` in one step: readers and a crash see the old file or the new one.
pub fn replace(dir: &str, name: &str, bytes: &[u8]) -> Result<(), SiftError> {
    let temporary = format!("{dir}/{name}.tmp");
    write_new(&temporary, bytes)?;
    rename(dir, &temporary, &format!("{dir}/{name}"))
}

pub fn rename(dir: &str, from: &str, to: &str) -> Result<(), SiftError> {
    fs::rename(from, to).map_err(failed("rename", from))?;
    sync_dir(dir);
    Ok(())
}

pub fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

/// A file nobody names any more. What cannot be removed now is removed when the index is opened again.
pub fn remove(path: &str) {
    let _ = fs::remove_file(path);
}

/// Writes events at the place of the file, some at a time, brings them to the disk and returns their bytes.
fn put_events(file: File, path: &str, events: impl Iterator<Item = Event>) -> Result<u64, SiftError> {
    let mut out = BufWriter::with_capacity(EVENT * 4096, file);
    let mut len = 0;
    for event in events {
        let change = match event.change {
            Change::Insert => b'I',
            Change::Delete => b'D',
        };
        for word in [event.doc, event.key, i64::from(change)] {
            out.write_all(&word.to_le_bytes()).map_err(failed("write", path))?;
        }
        len += EVENT as u64;
    }
    let file = out.into_inner().map_err(|error| failed("write", path)(error.into_error()))?;
    file.sync_all().map_err(failed("sync", path))?;
    Ok(len)
}

/// A new log of these events. Returns its length.
pub fn write_events(path: &str, events: impl Iterator<Item = Event>) -> Result<u64, SiftError> {
    put_events(File::create(path).map_err(failed("create", path))?, path, events)
}

/// Writes events after the first `len` bytes of the log: what follows them is left of a drain that did not finish.
pub fn append_events(path: &str, len: u64, events: &[Event]) -> Result<u64, SiftError> {
    let mut log =
        OpenOptions::new().create(true).truncate(false).write(true).open(path).map_err(failed("open", path))?;
    log.set_len(len).and_then(|()| log.seek(SeekFrom::Start(len))).map_err(failed("position", path))?;
    Ok(len + put_events(log, path, events.iter().copied())?)
}

/// The events in the first `len` bytes of the log.
pub fn read_events(path: &str, len: u64) -> Result<Vec<Result<Event, SiftError>>, SiftError> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let truncated = || SiftError::corrupt_index(format!("sift: event log {path} is truncated"));
    let log = File::open(path).map_err(|_| SiftError::corrupt_index(format!("sift: event log {path} is missing")))?;
    let mut bytes = Vec::new();
    log.take(len).read_to_end(&mut bytes).map_err(failed("read", path))?;
    if bytes.len() as u64 != len || !bytes.len().is_multiple_of(EVENT) {
        return Err(truncated());
    }
    let word = |record: &[u8], at: usize| sift_abi::bytes::u64_at(record, at).cast_signed();
    let events = bytes.chunks_exact(EVENT).map(|record| {
        let change = match u8::try_from(word(record, 16)) {
            Ok(b'I') => Change::Insert,
            Ok(b'D') => Change::Delete,
            _ => return Err(SiftError::corrupt_index(format!("sift: event log {path} is corrupted"))),
        };
        Ok(Event { doc: word(record, 0), key: word(record, 8), change })
    });
    Ok(events.collect())
}
