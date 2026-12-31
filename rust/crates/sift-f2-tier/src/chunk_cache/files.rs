use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;

use super::CacheHost;
use crate::cache_engine::{CACHE_FDS, ChunkKey};

/// A file that counts among the open files of the process.
#[derive(Debug)]
pub(super) struct HeldFile {
    file: File,
    host: &'static dyn CacheHost,
}

impl HeldFile {
    pub(super) fn open(path: &str, host: &'static dyn CacheHost) -> Option<Self> {
        if !host.reserve_file() {
            return None;
        }
        match File::open(path) {
            Ok(file) => Some(Self { file, host }),
            Err(_) => {
                host.release_file();
                None
            }
        }
    }
}

impl core::ops::Deref for HeldFile {
    type Target = File;
    fn deref(&self) -> &File {
        &self.file
    }
}

impl Drop for HeldFile {
    fn drop(&mut self) {
        self.host.release_file();
    }
}

#[derive(Debug)]
struct OpenChunk {
    key: ChunkKey,
    file: HeldFile,
    used: u64,
}

/// The chunk files that stay open, the least recently used one closed first.
#[derive(Debug, Default)]
pub(super) struct OpenChunks {
    chunks: Vec<OpenChunk>,
    clock: u64,
}

impl OpenChunks {
    pub(super) fn get(&mut self, key: ChunkKey) -> Option<&File> {
        let chunk = self.chunks.iter_mut().find(|c| c.key == key)?;
        self.clock += 1;
        chunk.used = self.clock;
        Some(&chunk.file)
    }

    pub(super) fn make_room(&mut self) {
        if self.chunks.len() == CACHE_FDS
            && let Some(oldest) = (0..self.chunks.len()).min_by_key(|&i| self.chunks[i].used)
        {
            self.chunks.swap_remove(oldest);
        }
    }

    pub(super) fn insert(&mut self, key: ChunkKey, file: HeldFile) {
        self.clock += 1;
        self.chunks.push(OpenChunk { key, file, used: self.clock });
    }

    pub(super) fn close(&mut self, key: ChunkKey) {
        self.chunks.retain(|c| c.key != key);
    }

    pub(super) fn close_all(&mut self) {
        self.chunks.clear();
    }
}

pub(super) fn reads_exactly(f: &File, buf: &mut [u8], off: u64) -> bool {
    f.read_exact_at(buf, off).is_ok()
}

pub(super) fn new_file(path: &str) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}
