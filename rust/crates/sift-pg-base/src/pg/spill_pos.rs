/// A position in a file, which PostgreSQL splits into parts of 1 GB.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
#[repr(C)]
pub struct SpillPos {
    pub part: i32,
    pub at: i64,
}

impl SpillPos {
    /// The position after `bytes` bytes of the file.
    pub const fn after(bytes: u64) -> Self {
        Self { part: 0, at: bytes as i64 }
    }
}
