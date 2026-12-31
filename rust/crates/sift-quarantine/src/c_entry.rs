//! C-ABI quarantine entry and key mirrors implementing [`QuarSlot`]
//! (`#![forbid(unsafe_code)]`).

use crate::shm::QuarSlot;
use crate::types::{QuarEntry as RsQuarEntry, QuarKey as RsQuarKey};

pub const C_QUAR_REASON_LEN: usize = 192;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct CQuarKey {
    pub db: u32,
    pub spc: u32,
    pub rel: u32,
}

impl CQuarKey {
    #[inline]
    pub const fn to_rs(self) -> RsQuarKey {
        RsQuarKey::new(self.db, self.spc, self.rel)
    }

    #[inline]
    pub const fn from_rs(k: RsQuarKey) -> Self {
        Self { db: k.db, spc: k.spc, rel: k.rel }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CQuarEntry {
    pub used: bool,
    pub confirmed: bool,
    pub persisted: bool,
    pub unflaggable: bool,
    pub file: CQuarKey,
    pub indexoid: u32,
    pub detected_at: i64,
    pub asked_at: i64,
    pub sqlerrcode: i32,
    pub reason: [u8; C_QUAR_REASON_LEN],
    pub detections: u32,
    pub skipped_writes: u64,
    pub skipped_vacuums: u64,
    pub refused_scans: u64,
}

impl Default for CQuarEntry {
    fn default() -> Self {
        Self {
            used: false,
            confirmed: false,
            persisted: false,
            unflaggable: false,
            file: CQuarKey::default(),
            indexoid: 0,
            detected_at: 0,
            asked_at: 0,
            sqlerrcode: 0,
            reason: [0u8; C_QUAR_REASON_LEN],
            detections: 0,
            skipped_writes: 0,
            skipped_vacuums: 0,
            refused_scans: 0,
        }
    }
}

impl CQuarEntry {
    /// An index that is out of service since `now_us`.
    pub fn confirmed(file: CQuarKey, indexoid: u32, now_us: i64) -> Self {
        Self { used: true, confirmed: true, file, indexoid, detected_at: now_us, ..Self::default() }
    }
}

impl QuarSlot for CQuarEntry {
    #[inline]
    fn is_used(&self) -> bool {
        self.used
    }
    #[inline]
    fn is_confirmed(&self) -> bool {
        self.confirmed
    }
    #[inline]
    fn set_confirmed(&mut self, v: bool) {
        self.confirmed = v;
    }
    #[inline]
    fn is_persisted(&self) -> bool {
        self.persisted
    }
    #[inline]
    fn set_persisted(&mut self, v: bool) {
        self.persisted = v;
    }
    #[inline]
    fn is_unflaggable(&self) -> bool {
        self.unflaggable
    }
    #[inline]
    fn key(&self) -> RsQuarKey {
        self.file.to_rs()
    }
    #[inline]
    fn index_oid(&self) -> u32 {
        self.indexoid
    }
    #[inline]
    fn detected_at(&self) -> i64 {
        self.detected_at
    }
    #[inline]
    fn sqlerrcode(&self) -> i32 {
        self.sqlerrcode
    }
    #[inline]
    fn set_sqlerrcode(&mut self, v: i32) {
        self.sqlerrcode = v;
    }
    #[inline]
    fn reason_bytes(&self) -> &[u8] {
        &self.reason
    }
    #[inline]
    fn set_reason_from(&mut self, other: &Self) {
        self.reason = other.reason;
    }
    #[inline]
    fn detections(&self) -> u32 {
        self.detections
    }
    #[inline]
    fn set_detections(&mut self, v: u32) {
        self.detections = v;
    }
    #[inline]
    fn skipped_writes(&self) -> u64 {
        self.skipped_writes
    }
    #[inline]
    fn set_skipped_writes(&mut self, v: u64) {
        self.skipped_writes = v;
    }
    #[inline]
    fn skipped_vacuums(&self) -> u64 {
        self.skipped_vacuums
    }
    #[inline]
    fn set_skipped_vacuums(&mut self, v: u64) {
        self.skipped_vacuums = v;
    }
    #[inline]
    fn refused_scans(&self) -> u64 {
        self.refused_scans
    }
    #[inline]
    fn set_refused_scans(&mut self, v: u64) {
        self.refused_scans = v;
    }
    fn as_fsm_entry(&self) -> RsQuarEntry {
        RsQuarEntry {
            used: self.used,
            confirmed: self.confirmed,
            persisted: self.persisted,
            unflaggable: self.unflaggable,
            file: self.file.to_rs(),
            index_oid: self.indexoid,
            detected_at: self.detected_at,
            asked_at: self.asked_at,
            sqlerrcode: self.sqlerrcode,
            reason: String::new(),
            detections: self.detections,
            skipped_writes: self.skipped_writes,
            skipped_vacuums: self.skipped_vacuums,
            refused_scans: self.refused_scans,
        }
    }
}
