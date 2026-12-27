//! The `KJRN` slot page of a key journal (`src/col/f2/journal.h`) as a view over
//! its payload, the transaction id order it is read with, and the pages a host
//! locks for the writer ([`write`]) and the readers ([`read`]).

pub mod dirty;
pub mod held;
pub mod identity;
pub mod read;
pub mod write;

use crate::le::{i64_at, put_i64_at, put_u16_at, put_u32_at, put_u64_at, u16_at, u32_at, u64_at};
use crate::page::SIFT_PAGE_PAYLOAD;

pub const SLOTS: usize = 16;
pub(crate) const VERSION_V2: u16 = 2;
const VER_MASK: u16 = 0x3FFF;
const SUMMARY: u16 = 0x4000;
const CLEAN: u16 = 0x8000;

pub const CHG: u32 = 1;
pub const ADD: u32 = 2;
pub(crate) const INS: u32 = 3;
pub const MAP: u32 = 4;
pub const MAP_COV: u32 = 5;

pub const OP_INSERT: u8 = 1;
pub const OP_UPDATE: u8 = 2;

pub const DOM_ENTITY: u8 = 1;
pub const DOM_MAPPING: u8 = 2;
pub const DOM_UNKEYED: u8 = 3;

pub const FL_BEFORE: u16 = 1;
pub const FL_AFTER: u16 = 2;
pub const FL_COMPLETE: u16 = 4;

const HDR: usize = 24;
const REC: usize = 16;
const EDIT: usize = 32;
const SUMMARY_SIZE: usize = 16;
pub const LEGACY_CAP: usize = (SIFT_PAGE_PAYLOAD - HDR) / REC;
pub(crate) const V2_CAP: usize = (SIFT_PAGE_PAYLOAD - HDR - SUMMARY_SIZE) / EDIT;

use sift_abi::pg::FIRST_NORMAL_XID;

#[inline]
pub(crate) const fn normal(xid: u32) -> bool {
    xid >= FIRST_NORMAL_XID
}

/// `TransactionIdPrecedes`: modulo 2^32 for normal ids, plain order otherwise.
#[inline]
pub const fn precedes(a: u32, b: u32) -> bool {
    if normal(a) && normal(b) {
        (a.wrapping_sub(b) as i32) < 0
    } else {
        a < b
    }
}

#[inline]
pub(crate) const fn later(a: u32, b: u32) -> u32 {
    if !normal(a) || (normal(b) && precedes(a, b)) {
        b
    } else {
        a
    }
}

const fn advance(xid: u32) -> u32 {
    let next = xid.wrapping_add(1);
    if normal(next) { next } else { FIRST_NORMAL_XID }
}

/// A record of a page as `SiftKeyJrnlEdit` lays it out.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Edit {
    pub xid: u32,
    pub flags: u16,
    pub operation: u8,
    pub domain: u8,
    pub spec: u64,
    pub before_key: i64,
    pub after_key: i64,
}

impl Edit {
    /// The v2 edit a legacy `{key, xid, kind}` record stands for.
    fn from_legacy(kind: u32, key: i64, xid: u32) -> Self {
        let sig = (kind >> 8) & 0x00FF_FFFF;
        let complete = if sig != 0 { FL_COMPLETE } else { 0 };
        let mut e = Self {
            xid,
            spec: u64::from(sig),
            ..Self::default()
        };
        let (operation, domain, flags) = match kind & 0xFF {
            ADD => (OP_INSERT, DOM_UNKEYED, FL_AFTER),
            INS => (OP_INSERT, DOM_ENTITY, FL_AFTER | complete),
            MAP => (OP_UPDATE, DOM_MAPPING, FL_BEFORE | FL_COMPLETE),
            MAP_COV => (OP_UPDATE, DOM_MAPPING, FL_COMPLETE),
            _ => (OP_UPDATE, DOM_ENTITY, FL_BEFORE | complete),
        };
        (e.operation, e.domain, e.flags) = (operation, domain, flags);
        if flags & FL_AFTER != 0 {
            e.after_key = key;
        }
        if flags & FL_BEFORE != 0 {
            e.before_key = key;
        }
        e
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Summary {
    pub min_xid: u32,
    pub max_xid: u32,
    pub attrs: u64,
}

impl Summary {
    pub fn add(&mut self, xid: u32, attrs: u64) {
        if !normal(self.min_xid) || precedes(xid, self.min_xid) {
            self.min_xid = xid;
        }
        self.max_xid = later(self.max_xid, xid);
        self.attrs |= attrs;
    }
}

/// The payload of a slot page. The host has validated its version and length.
#[derive(Debug)]
pub struct Slot<B>(pub B);

impl<B: AsRef<[u8]>> Slot<B> {
    fn bytes(&self) -> &[u8] {
        self.0.as_ref()
    }

    pub fn version(&self) -> u16 {
        u16_at(self.bytes(), 4)
    }

    pub fn is_v2(&self) -> bool {
        self.version() & VER_MASK == VERSION_V2
    }

    pub fn nrec(&self) -> usize {
        usize::from(u16_at(self.bytes(), 6))
    }

    pub fn trim(&self) -> u32 {
        u32_at(self.bytes(), 12)
    }

    pub fn lineage(&self) -> u64 {
        u64_at(self.bytes(), 16)
    }

    fn rec_size(&self) -> usize {
        if self.is_v2() { EDIT } else { REC }
    }

    /// A legacy page keeps one record free for its summary.
    pub fn cap(&self) -> usize {
        if self.is_v2() { V2_CAP } else { LEGACY_CAP - 1 }
    }

    fn at(&self, i: usize) -> usize {
        HDR + i * self.rec_size()
    }

    pub(crate) fn xid_at(&self, i: usize) -> u32 {
        u32_at(self.bytes(), self.at(i) + if self.is_v2() { 0 } else { 8 })
    }

    pub fn edit(&self, i: usize) -> Edit {
        let (b, at) = (self.bytes(), self.at(i));
        if !self.is_v2() {
            return Edit::from_legacy(u32_at(b, at + 12), i64_at(b, at), u32_at(b, at + 8));
        }
        Edit {
            xid: u32_at(b, at),
            flags: u16_at(b, at + 4),
            operation: b[at + 6],
            domain: b[at + 7],
            spec: u64_at(b, at + 8),
            before_key: i64_at(b, at + 16),
            after_key: i64_at(b, at + 24),
        }
    }

    fn stored_summary(&self) -> Summary {
        let at = self.at(self.nrec());
        Summary {
            min_xid: u32_at(self.bytes(), at),
            max_xid: u32_at(self.bytes(), at + 4),
            attrs: u64_at(self.bytes(), at + 8),
        }
    }

    /// The trailing summary, or for a page without one every attribute of its records.
    pub fn summary(&self) -> Summary {
        if self.version() & SUMMARY != 0 {
            return self.stored_summary();
        }
        Summary {
            attrs: if self.nrec() > 0 { u64::MAX } else { 0 },
            ..Summary::default()
        }
    }

    pub(crate) fn latest_xid(&self) -> u32 {
        (0..self.nrec()).fold(0, |last, i| later(last, self.xid_at(i)))
    }

    /// The newest xid a full page holds, which the oldest page is evicted by.
    pub(crate) fn newest_xid(&self) -> u32 {
        if self.version() & SUMMARY != 0 {
            self.stored_summary().max_xid
        } else {
            self.latest_xid()
        }
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> Slot<B> {
    fn set_nrec(&mut self, n: usize) {
        put_u16_at(self.0.as_mut(), 6, n as u16);
    }

    fn set_trim(&mut self, xid: u32) {
        put_u32_at(self.0.as_mut(), 12, xid);
    }

    fn reset(&mut self, version: u16, lineage: u64) {
        put_u16_at(self.0.as_mut(), 4, version);
        self.set_nrec(0);
        self.set_trim(0);
        put_u64_at(self.0.as_mut(), 16, lineage);
    }

    fn copy(&mut self, dst: usize, src: usize) {
        let (from, to, len) = (self.at(src), self.at(dst), self.rec_size());
        self.0.as_mut().copy_within(from..from + len, to);
    }

    fn push_edit(&mut self, e: &Edit) {
        let at = self.at(self.nrec());
        let b = self.0.as_mut();
        put_u32_at(b, at, e.xid);
        put_u16_at(b, at + 4, e.flags);
        b[at + 6] = e.operation;
        b[at + 7] = e.domain;
        put_u64_at(b, at + 8, e.spec);
        put_i64_at(b, at + 16, e.before_key);
        put_i64_at(b, at + 24, e.after_key);
        self.set_nrec(self.nrec() + 1);
    }

    fn push_legacy(&mut self, key: i64, xid: u32, kind: u32) {
        let at = self.at(self.nrec());
        let b = self.0.as_mut();
        put_i64_at(b, at, key);
        put_u32_at(b, at + 8, xid);
        put_u32_at(b, at + 12, kind);
        self.set_nrec(self.nrec() + 1);
    }

    /// Writes the summary behind the records; returns the payload bytes in use.
    pub fn finish(&mut self, summary: Summary, clean: bool) -> usize {
        let version = (self.version() & VER_MASK) | SUMMARY | if clean { CLEAN } else { 0 };
        put_u16_at(self.0.as_mut(), 4, version);
        let at = self.at(self.nrec());
        let b = self.0.as_mut();
        put_u32_at(b, at, summary.min_xid);
        put_u32_at(b, at + 4, summary.max_xid);
        put_u64_at(b, at + 8, summary.attrs);
        at + SUMMARY_SIZE
    }
}

/// The slot pages of one journal; at most one is locked at a time.
pub trait Pages {
    type Error;

    fn lock(&mut self, slot: usize, exclusive: bool) -> Result<(), Self::Error>;
    /// The payload of the locked page.
    fn page(&self) -> &[u8];
    fn release(&mut self);
}

/// The fate of a transaction, asked of the server.
pub trait Xids {
    type Error;

    /// Neither current, running nor committed.
    fn aborted(&mut self, xid: u32) -> Result<bool, Self::Error>;
}

/// [`Xids::aborted`] asked once for each of the ids last seen.
#[derive(Debug)]
pub(crate) struct XidMemo {
    xid: [u32; 64],
    aborted: [bool; 64],
}

impl Default for XidMemo {
    fn default() -> Self {
        Self {
            xid: [0; 64],
            aborted: [false; 64],
        }
    }
}

impl XidMemo {
    pub(crate) fn aborted<X: Xids>(&mut self, xids: &mut X, xid: u32) -> Result<bool, X::Error> {
        let s = xid as usize % self.xid.len();
        if self.xid[s] != xid {
            self.aborted[s] = xids.aborted(xid)?;
            self.xid[s] = xid;
        }
        Ok(self.aborted[s])
    }
}
