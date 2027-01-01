//! The records of a lookup dependencies section, and the lookup rows that a granule was built from.

use core::ffi::CStr;

use crate::le;
use crate::meas_mask::get_varint_u64_checked;

const TRAILER_BYTES: u64 = 16;
const PLAIN_HEAD_BYTES: usize = 24;
const TRUNCATED: &CStr = c"a pooled lookup dependencies ref record is truncated";
const BAD_STRING: &CStr = c"a pooled lookup dependencies ref string id is out of range";
const BAD_BOUNDS: &CStr = c"the lookup dependencies string pool bounds are invalid";

/// The head of a lookup dependencies section, 32 bytes.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LookupDepsHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub ngranules: u32,
    pub directory_off: u32,
    pub spec: u64,
    pub data_bytes: u64,
}

const _: () = assert!(core::mem::size_of::<LookupDepsHdr>() == 32);

impl LookupDepsHdr {
    pub const WIRE_SIZE: usize = 32;
}

crate::impl_seq_wire_codec!(LookupDepsHdr, LookupDepsHdr::WIRE_SIZE, {
    magic,
    version,
    flags,
    ngranules,
    directory_off,
    spec,
    data_bytes,
});

/// What one granule depends on, 64 bytes.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LookupDepsSlot {
    pub fk_min: i64,
    pub fk_max: i64,
    pub fk_bloom: u64,
    pub map_bloom: u64,
    pub nfks: u32,
    pub nmaps: u32,
    pub fk_off: u32,
    pub map_off: u32,
    pub refs_off: u32,
    pub refs_len: u32,
    pub fk_codec: u16,
    pub map_codec: u16,
    pub flags: u32,
}

const _: () = assert!(core::mem::size_of::<LookupDepsSlot>() == 64);

impl LookupDepsSlot {
    pub const WIRE_SIZE: usize = 64;
}

crate::impl_seq_wire_codec!(LookupDepsSlot, LookupDepsSlot::WIRE_SIZE, {
    fk_min,
    fk_max,
    fk_bloom,
    map_bloom,
    nfks,
    nmaps,
    fk_off,
    map_off,
    refs_off,
    refs_len,
    fk_codec,
    map_codec,
    flags,
});

/// The strings that the references of a section share. Code 0 is null, code `n` is string `n - 1`.
#[derive(Copy, Clone, Debug, Default)]
pub struct StringPool<'a> {
    offsets: &'a [[u8; 4]],
    bytes: &'a [u8],
}

impl<'a> StringPool<'a> {
    /// Reads the pool at the end of the `data_bytes` that follow `dir_end`, and says where it starts.
    pub fn parse(section: &'a [u8], dir_end: u64, data_bytes: u64) -> Result<(Self, u64), &'static CStr> {
        let before_trailer =
            data_bytes.checked_sub(TRAILER_BYTES).ok_or(c"the lookup dependencies string pool trailer is truncated")?;
        let end = dir_end.checked_add(before_trailer).ok_or(BAD_BOUNDS)?;
        let trailer =
            section.get(end as usize..).and_then(|rest| rest.get(..TRAILER_BYTES as usize)).ok_or(BAD_BOUNDS)?;
        let (start, len) = (le::u64_at(trailer, 0), le::u64_at(trailer, 8));
        if start < dir_end || !start.is_multiple_of(4) || len < 8 || start.checked_add(len) != Some(end) {
            return Err(BAD_BOUNDS);
        }
        let (count, rest) = section[start as usize..end as usize].split_at(4);
        let table_bytes = (le::u32_at(count, 0) as usize + 1) * 4;
        let (table, bytes) = rest
            .split_at_checked(table_bytes)
            .ok_or(c"the lookup dependencies string pool offset table is truncated")?;
        let pool = Self { offsets: table.as_chunks().0, bytes };
        if pool.offset(0) != Some(0) || pool.offset(pool.offsets.len() - 1) != Some(bytes.len()) {
            return Err(c"the lookup dependencies string pool offsets are inconsistent");
        }
        Ok((pool, start))
    }

    pub fn check_order(&self) -> Result<(), &'static CStr> {
        if self.offsets.is_sorted_by_key(|at| u32::from_le_bytes(*at)) {
            Ok(())
        } else {
            Err(c"the lookup dependencies string pool offsets are not monotonic")
        }
    }

    fn offset(&self, i: usize) -> Option<usize> {
        self.offsets.get(i).map(|at| u32::from_le_bytes(*at) as usize)
    }

    fn get(&self, code: u64) -> Option<Option<&'a [u8]>> {
        let Some(id) = code.checked_sub(1) else { return Some(None) };
        let id = usize::try_from(id).ok()?;
        self.bytes.get(self.offset(id)?..self.offset(id + 1)?).map(Some)
    }
}

/// One lookup row: the entity key, the key of the map and what the map gave.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DepRef<'a> {
    pub fk: i64,
    pub keys: [Option<&'a [u8]>; 2],
    pub outs: [Option<&'a [u8]>; 2],
}

/// Reads the references of one granule. Ends at the first damaged one.
#[derive(Clone, Debug)]
pub struct DepRefs<'a> {
    rest: &'a [u8],
    pool: Option<StringPool<'a>>,
    n_out: usize,
    prev_fk: i64,
}

impl<'a> DepRefs<'a> {
    /// References with a `pool` hold string codes, the others hold the strings.
    pub const fn new(bytes: &'a [u8], pool: Option<StringPool<'a>>, n_out: u16) -> Self {
        Self { rest: bytes, pool, n_out: n_out as usize, prev_fk: 0 }
    }

    /// The references not read yet, as stored.
    pub const fn bytes(&self) -> &'a [u8] {
        self.rest
    }

    pub const fn is_pooled(&self) -> bool {
        self.pool.is_some()
    }

    fn varint(&mut self) -> Result<u64, &'static CStr> {
        let mut used = 0;
        let value = get_varint_u64_checked(self.rest, &mut used).ok_or(TRUNCATED)?;
        self.rest = &self.rest[used..];
        Ok(value)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], &'static CStr> {
        let (head, rest) = self.rest.split_at_checked(len).ok_or(TRUNCATED)?;
        self.rest = rest;
        Ok(head)
    }

    fn pooled(&mut self, pool: StringPool<'a>) -> Result<DepRef<'a>, &'static CStr> {
        self.prev_fk = self.prev_fk.wrapping_add(sift_abi::varint::unzigzag(self.varint()?));
        let mut string = || pool.get(self.varint()?).ok_or(BAD_STRING);
        let keys = [string()?, string()?];
        let outs = [string()?, string()?];
        Ok(DepRef { fk: self.prev_fk, keys, outs })
    }

    fn plain(&mut self) -> Result<DepRef<'a>, &'static CStr> {
        let n_out = self.n_out;
        let head = self.take(PLAIN_HEAD_BYTES)?;
        let mut string = |i: usize| match le::u32_at(head, 8 + i * 4) {
            u32::MAX => Ok(None),
            len => self.take(len as usize).map(Some),
        };
        let keys = [string(0)?, string(1)?];
        let mut outs = [None; 2];
        for (i, out) in outs.iter_mut().enumerate().take(n_out) {
            *out = string(2 + i)?;
        }
        Ok(DepRef { fk: le::i64_at(head, 0), keys, outs })
    }
}

impl<'a> Iterator for DepRefs<'a> {
    type Item = Result<DepRef<'a>, &'static CStr>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let read = match self.pool {
            Some(pool) => self.pooled(pool),
            None => self.plain(),
        };
        if read.is_err() {
            self.rest = &[];
        }
        Some(read)
    }
}
