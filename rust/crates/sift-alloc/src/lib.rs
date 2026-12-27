#![no_std]
#![forbid(unsafe_code)]

//! Tier 1 scratch arena and memory budget primitives mirroring `src/core/par/portable.h`
//! and `src/core/memtrack.h`.

use core::fmt;

/// Memory budget class mirroring `SiftBudgetClass` in `src/core/memtrack.h`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum BudgetClass {
    WorkMem = 0,
    HashMem = 1,
    MaintMem = 2,
}

impl BudgetClass {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::WorkMem),
            1 => Some(Self::HashMem),
            2 => Some(Self::MaintMem),
            _ => None,
        }
    }
}

/// Memory pressure state mirroring `SiftMemPressure` in `src/core/memtrack.h`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum MemPressure {
    Ok = 0,
    Soft = 1,
    Hard = 2,
}

impl MemPressure {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Ok,
            1 => Self::Soft,
            _ => Self::Hard,
        }
    }
}

/// Returned when a `BumpArena` does not have enough remaining bytes for an allocation.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ArenaFull {
    pub requested: usize,
    pub remaining: usize,
}

impl fmt::Display for ArenaFull {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "scratch arena full (requested {} bytes, {} remaining)",
            self.requested, self.remaining
        )
    }
}

/// Saved bump offset for O(1) arena rewind.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ArenaMark {
    pos: usize,
}

/// Safe bump allocator over a caller-owned byte slice.
///
/// Zero `unsafe` code: alignment uses `slice.as_ptr().align_offset(align)` and
/// bounds-checked slice indexing.
#[derive(Debug)]
pub struct BumpArena<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> BumpArena<'a> {
    #[inline]
    pub fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    #[inline]
    pub const fn capacity(&self) -> usize {
        self.buf.len()
    }

    #[inline]
    pub const fn used(&self) -> usize {
        self.pos
    }

    #[inline]
    pub const fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    #[inline]
    pub const fn mark(&self) -> ArenaMark {
        ArenaMark { pos: self.pos }
    }

    #[inline]
    pub fn rewind(&mut self, mark: ArenaMark) {
        debug_assert!(mark.pos <= self.pos);
        if mark.pos <= self.pos {
            self.pos = mark.pos;
        }
    }

    #[inline]
    pub fn reset(&mut self) {
        self.pos = 0;
    }

    /// Allocates `len` bytes aligned to `align` (must be a power of two; clamped to >= 1).
    pub fn alloc_bytes(&mut self, len: usize, align: usize) -> Result<&mut [u8], ArenaFull> {
        let align = if align == 0 { 1 } else { align };
        debug_assert!(align.is_power_of_two(), "alignment must be a power of two");
        if !align.is_power_of_two() {
            return Err(ArenaFull {
                requested: len,
                remaining: self.remaining(),
            });
        }
        let tail = &self.buf[self.pos..];
        let pad = tail.as_ptr().align_offset(align);
        let Some(start) = self.pos.checked_add(pad) else {
            return Err(ArenaFull {
                requested: len,
                remaining: self.remaining(),
            });
        };
        let Some(end) = start.checked_add(len) else {
            return Err(ArenaFull {
                requested: len,
                remaining: self.remaining(),
            });
        };
        if end > self.buf.len() {
            return Err(ArenaFull {
                requested: len,
                remaining: self.remaining(),
            });
        }
        self.pos = end;
        Ok(&mut self.buf[start..end])
    }

    /// Allocates `len` zero-initialized bytes aligned to `align`.
    pub fn alloc_zeroed(&mut self, len: usize, align: usize) -> Result<&mut [u8], ArenaFull> {
        let out = self.alloc_bytes(len, align)?;
        out.fill(0);
        Ok(out)
    }

    /// Copies `src` into an aligned arena slice.
    pub fn alloc_copy(&mut self, src: &[u8], align: usize) -> Result<&mut [u8], ArenaFull> {
        let out = self.alloc_bytes(src.len(), align)?;
        out.copy_from_slice(src);
        Ok(out)
    }
}
