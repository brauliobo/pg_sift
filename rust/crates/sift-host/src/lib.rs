#![forbid(unsafe_code)]

//! Safe host abstraction (`Host` trait), typed error model (`SiftError`), and
//! pure-Rust deterministic test double (`MemHost`).

use core::fmt;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use sift_abi::{HostMemTracker, HostRel, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_alloc::{ArenaFull, BudgetClass, MemPressure};

pub mod page_guard;
pub mod shadow;

pub use page_guard::{
    AllocatedExtent, BlockNo, CommitProof, ExtentRange, ExtentReleaser, LeasedPage,
    MAX_GENERIC_XLOG_PAGES, NoopPageValidator, PageValidator, QuarantinedExtent,
    SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_OPAQUE_SIZE, SIFT_PAGE_PAYLOAD, SIFT_PAGE_SPECIAL_OFFSET,
    SIFT_PT_FSM_META, SiftPageValidator, UncommittedExtentGuard, XlogGuard, XlogHandle,
    XlogImageMode, XlogSlot, XlogTx, check_sift_page_layout, check_sift_page_write, init_sift_page,
    set_page_used,
};
pub use shadow::{BlockOwnerKind, BlockState, BlockStateCounts, ShadowDisk, StandbyView};

/// Typed Rust error matching `SiftStatus` and `scripts/check/errors.sh` policy.
///
/// `Limit`, `Unsupported`, and `Prereq` carry an explicit `hint` (or `detail`)
/// matching PostgreSQL SQLSTATE 54000 / 0A000 / 55000 requirements.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SiftError {
    CorruptIndex {
        msg: String,
        detail: String,
    },
    CorruptData {
        msg: String,
        detail: String,
    },
    CorruptOtherData {
        msg: String,
        detail: String,
    },
    CorruptOtherIndex {
        msg: String,
        detail: String,
    },
    Limit {
        msg: String,
        detail: String,
        hint: String,
    },
    Unsupported {
        msg: String,
        detail: String,
        hint: String,
    },
    Prereq {
        msg: String,
        detail: String,
        hint: String,
    },
    InvalidParam {
        msg: String,
    },
    Range {
        msg: String,
    },
    Syntax {
        msg: String,
    },
    Regex {
        msg: String,
    },
    Encoding {
        msg: String,
    },
    Serialization {
        msg: String,
    },
    Oom {
        msg: String,
        hint: String,
    },
    Canceled,
    ArenaFull {
        requested: u32,
        remaining: u32,
    },
    SerialFallback,
    WorkMem {
        msg: String,
    },
    HostPropagate {
        msg: String,
        detail: String,
        hint: String,
    },
    HostSqlState {
        sqlstate: u32,
        msg: String,
        detail: String,
        hint: String,
    },
    Invariant {
        msg: String,
    },
    Panic {
        msg: String,
    },
}

impl SiftError {
    pub fn corrupt_index(msg: impl Into<String>) -> Self {
        Self::CorruptIndex {
            msg: msg.into(),
            detail: String::new(),
        }
    }

    pub fn corrupt_data(msg: impl Into<String>) -> Self {
        Self::CorruptData {
            msg: msg.into(),
            detail: String::new(),
        }
    }

    pub fn corrupt_other_data(msg: impl Into<String>) -> Self {
        Self::CorruptOtherData {
            msg: msg.into(),
            detail: String::new(),
        }
    }

    pub fn corrupt_other_index(msg: impl Into<String>) -> Self {
        Self::CorruptOtherIndex {
            msg: msg.into(),
            detail: String::new(),
        }
    }

    pub fn invalid(msg: impl Into<String>) -> Self {
        Self::InvalidParam { msg: msg.into() }
    }

    pub fn range(msg: impl Into<String>) -> Self {
        Self::Range { msg: msg.into() }
    }

    pub fn syntax(msg: impl Into<String>) -> Self {
        Self::Syntax { msg: msg.into() }
    }

    pub fn oom(msg: impl Into<String>, hint: impl Into<String>) -> Self {
        Self::Oom {
            msg: msg.into(),
            hint: hint.into(),
        }
    }

    pub fn work_mem(msg: impl Into<String>) -> Self {
        Self::WorkMem { msg: msg.into() }
    }

    pub fn invariant(msg: impl Into<String>) -> Self {
        Self::Invariant { msg: msg.into() }
    }

    /// Attaches a PostgreSQL `errdetail` string to error variants that carry one.
    pub fn with_detail(mut self, new_detail: impl Into<String>) -> Self {
        let d = new_detail.into();
        match &mut self {
            Self::CorruptIndex { detail, .. }
            | Self::CorruptData { detail, .. }
            | Self::CorruptOtherData { detail, .. }
            | Self::CorruptOtherIndex { detail, .. }
            | Self::Limit { detail, .. }
            | Self::Unsupported { detail, .. }
            | Self::Prereq { detail, .. }
            | Self::HostPropagate { detail, .. }
            | Self::HostSqlState { detail, .. } => *detail = d,
            _ => {}
        }
        self
    }

    pub fn limit(msg: impl Into<String>, hint: impl Into<String>) -> Self {
        let hint = hint.into();
        debug_assert!(!hint.is_empty(), "54000 limit errors require a hint");
        Self::Limit {
            msg: msg.into(),
            detail: String::new(),
            hint,
        }
    }

    pub fn unsupported(msg: impl Into<String>, hint: impl Into<String>) -> Self {
        let hint = hint.into();
        debug_assert!(!hint.is_empty(), "0A000 unsupported errors require a hint");
        Self::Unsupported {
            msg: msg.into(),
            detail: String::new(),
            hint,
        }
    }

    pub fn prereq(msg: impl Into<String>, hint: impl Into<String>) -> Self {
        let hint = hint.into();
        debug_assert!(!hint.is_empty(), "55000 prereq errors require a hint");
        Self::Prereq {
            msg: msg.into(),
            detail: String::new(),
            hint,
        }
    }

    pub fn status(&self) -> SiftStatus {
        match self {
            Self::CorruptIndex { .. } => SiftStatus::ErrCorruptIndex,
            Self::CorruptData { .. } => SiftStatus::ErrCorruptData,
            Self::CorruptOtherData { .. } => SiftStatus::ErrCorruptOtherData,
            Self::CorruptOtherIndex { .. } => SiftStatus::ErrCorruptOtherIndex,
            Self::Limit { .. } => SiftStatus::ErrLimit,
            Self::Unsupported { .. } => SiftStatus::ErrUnsupported,
            Self::Prereq { .. } => SiftStatus::ErrPrereq,
            Self::InvalidParam { .. } => SiftStatus::ErrInvalidParam,
            Self::Range { .. } => SiftStatus::ErrRange,
            Self::Syntax { .. } => SiftStatus::ErrSyntax,
            Self::Regex { .. } => SiftStatus::ErrRegex,
            Self::Encoding { .. } => SiftStatus::ErrEncoding,
            Self::Serialization { .. } => SiftStatus::ErrSerialization,
            Self::Oom { .. } => SiftStatus::ErrOom,
            Self::Canceled => SiftStatus::ErrCanceled,
            Self::ArenaFull { .. } => SiftStatus::ErrArenaFull,
            Self::SerialFallback => SiftStatus::ErrSerialFallback,
            Self::WorkMem { .. } => SiftStatus::ErrWorkMem,
            Self::HostPropagate { .. } | Self::HostSqlState { .. } => SiftStatus::ErrHostPropagate,
            Self::Invariant { .. } => SiftStatus::ErrInvariant,
            Self::Panic { .. } => SiftStatus::ErrPanic,
        }
    }

    pub fn write_to_buf(&self, eb: &mut SiftErrBuf) {
        let st = self.status();
        match self {
            Self::CorruptIndex { msg, detail }
            | Self::CorruptData { msg, detail }
            | Self::CorruptOtherData { msg, detail }
            | Self::CorruptOtherIndex { msg, detail } => eb.set(st, msg, detail, ""),
            Self::Limit { msg, detail, hint }
            | Self::Unsupported { msg, detail, hint }
            | Self::Prereq { msg, detail, hint }
            | Self::HostPropagate { msg, detail, hint } => eb.set(st, msg, detail, hint),
            Self::HostSqlState {
                sqlstate,
                msg,
                detail,
                hint,
            } => {
                eb.set(st, msg, detail, hint);
                eb.set_args(*sqlstate, 0);
            }
            Self::InvalidParam { msg }
            | Self::Range { msg }
            | Self::Syntax { msg }
            | Self::Regex { msg }
            | Self::Encoding { msg }
            | Self::Serialization { msg }
            | Self::WorkMem { msg }
            | Self::Invariant { msg }
            | Self::Panic { msg } => eb.set(st, msg, "", ""),
            Self::Oom { msg, hint } => eb.set(st, msg, "", hint),
            Self::Canceled => eb.set(st, "canceling statement due to user request", "", ""),
            Self::ArenaFull {
                requested,
                remaining,
            } => {
                eb.set(st, "scratch arena exhausted", "", "");
                eb.set_args(*requested, *remaining);
            }
            Self::SerialFallback => eb.set(st, "parallel worker serial fallback", "", ""),
        }
    }

    pub fn from_err_buf(status: SiftStatus, eb: &SiftErrBuf) -> Self {
        let msg = eb.msg_str().to_owned();
        let detail = eb.detail_str().to_owned();
        let hint = eb.hint_str().to_owned();
        match status {
            SiftStatus::Ok => Self::Invariant {
                msg: "converted SiftStatus::Ok into SiftError".to_owned(),
            },
            SiftStatus::ErrCorruptIndex => Self::CorruptIndex { msg, detail },
            SiftStatus::ErrCorruptData => Self::CorruptData { msg, detail },
            SiftStatus::ErrCorruptOtherData => Self::CorruptOtherData { msg, detail },
            SiftStatus::ErrCorruptOtherIndex => Self::CorruptOtherIndex { msg, detail },
            SiftStatus::ErrLimit => Self::Limit { msg, detail, hint },
            SiftStatus::ErrUnsupported => Self::Unsupported { msg, detail, hint },
            SiftStatus::ErrPrereq => Self::Prereq { msg, detail, hint },
            SiftStatus::ErrInvalidParam => Self::InvalidParam { msg },
            SiftStatus::ErrRange => Self::Range { msg },
            SiftStatus::ErrSyntax => Self::Syntax { msg },
            SiftStatus::ErrRegex => Self::Regex { msg },
            SiftStatus::ErrEncoding => Self::Encoding { msg },
            SiftStatus::ErrSerialization => Self::Serialization { msg },
            SiftStatus::ErrOom => Self::Oom { msg, hint },
            SiftStatus::ErrCanceled => Self::Canceled,
            SiftStatus::ErrArenaFull => Self::ArenaFull {
                requested: eb.arg0,
                remaining: eb.arg1,
            },
            SiftStatus::ErrSerialFallback => Self::SerialFallback,
            SiftStatus::ErrWorkMem => Self::WorkMem { msg },
            SiftStatus::ErrHostPropagate => {
                if eb.arg0 != 0 {
                    Self::HostSqlState {
                        sqlstate: eb.arg0,
                        msg,
                        detail,
                        hint,
                    }
                } else {
                    Self::HostPropagate { msg, detail, hint }
                }
            }
            SiftStatus::ErrInvariant => Self::Invariant { msg },
            SiftStatus::ErrPanic => Self::Panic { msg },
        }
    }
}

impl From<ArenaFull> for SiftError {
    fn from(e: ArenaFull) -> Self {
        Self::ArenaFull {
            requested: u32::try_from(e.requested).unwrap_or(u32::MAX),
            remaining: u32::try_from(e.remaining).unwrap_or(u32::MAX),
        }
    }
}

impl fmt::Display for SiftError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CorruptIndex { msg, .. }
            | Self::CorruptData { msg, .. }
            | Self::CorruptOtherData { msg, .. }
            | Self::CorruptOtherIndex { msg, .. }
            | Self::Limit { msg, .. }
            | Self::Unsupported { msg, .. }
            | Self::Prereq { msg, .. }
            | Self::InvalidParam { msg }
            | Self::Range { msg }
            | Self::Syntax { msg }
            | Self::Regex { msg }
            | Self::Encoding { msg }
            | Self::Serialization { msg }
            | Self::Oom { msg, .. }
            | Self::WorkMem { msg }
            | Self::HostPropagate { msg, .. }
            | Self::HostSqlState { msg, .. }
            | Self::Invariant { msg }
            | Self::Panic { msg } => f.write_str(msg),
            Self::Canceled => f.write_str("canceling statement due to user request"),
            Self::ArenaFull {
                requested,
                remaining,
            } => write!(
                f,
                "scratch arena full (requested {requested} bytes, {remaining} remaining)"
            ),
            Self::SerialFallback => f.write_str("parallel worker serial fallback"),
        }
    }
}

impl std::error::Error for SiftError {}

/// Opaque handle to a host relation (`RelationData`), never dereferenced in safe Rust.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RelHandle(*mut HostRel);

impl RelHandle {
    #[inline]
    pub const fn from_raw(ptr: *mut HostRel) -> Self {
        Self(ptr)
    }

    #[inline]
    pub const fn null() -> Self {
        Self(core::ptr::null_mut())
    }

    #[inline]
    pub const fn as_raw(self) -> *mut HostRel {
        self.0
    }
}

/// Opaque handle to a host `SiftMemTracker`, never dereferenced in safe Rust.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TrackerHandle(*mut HostMemTracker);

impl TrackerHandle {
    #[inline]
    pub const fn from_raw(ptr: *mut HostMemTracker) -> Self {
        Self(ptr)
    }

    #[inline]
    pub const fn as_raw(self) -> *mut HostMemTracker {
        self.0
    }
}

/// Safe host interface implemented by `CAbiHost` (production PG/SQLite/MariaDB)
/// and `MemHost` (pure-Rust unit tests).
pub trait Host {
    fn interrupt_pending(&self) -> bool;
    fn check_interrupts_slow(&self) -> Result<(), SiftError>;

    fn mem_pressure(&self, tracker: Option<TrackerHandle>, exact: bool) -> MemPressure;
    fn mem_budget_bytes(&self, class: BudgetClass, npart: i32, nops: i32) -> usize;
    fn pin_heap(&self);

    fn read_page(
        &self,
        rel: RelHandle,
        blkno: u32,
        dst: &mut [u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError>;

    fn hash_bytes_ext(&self, data: &[u8], seed: u64) -> u64;
    fn hash_u32_ext(&self, k: u32, seed: u64) -> u64;

    fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError>;
    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError>;
    fn zstd_compress(&self, src: &[u8], level: i32, dst: &mut [u8]) -> Result<usize, SiftError>;
    fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError>;

    fn log(&self, level: u8, msg: &str);

    /// Starts a generic-WAL transaction. Hosts without WAL support inherit the
    /// default `Unsupported` error so existing `Host` implementations remain
    /// source-compatible.
    fn xlog_start(&self, _rel: RelHandle) -> Result<XlogHandle, SiftError> {
        Err(SiftError::unsupported(
            "host does not implement generic WAL transactions",
            "Use ShadowDisk, MemHost, or a WAL-capable Host implementation.",
        ))
    }

    /// Stages a validated dirty page into an active generic-WAL transaction.
    fn xlog_stage_page(
        &self,
        _xlog: XlogHandle,
        _rel: RelHandle,
        _blkno: BlockNo,
        _mode: XlogImageMode,
        _page: &[u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        Err(SiftError::unsupported(
            "host does not implement generic WAL page staging",
            "Use ShadowDisk, MemHost, or a WAL-capable Host implementation.",
        ))
    }

    /// Atomically commits all staged pages for `xlog` and returns the assigned LSN.
    fn xlog_finish(&self, _xlog: XlogHandle) -> Result<u64, SiftError> {
        Err(SiftError::unsupported(
            "host does not implement generic WAL commit",
            "Use ShadowDisk, MemHost, or a WAL-capable Host implementation.",
        ))
    }

    /// Infallibly aborts an uncommitted generic-WAL transaction.
    fn xlog_abort(&self, _xlog: XlogHandle) {}
}

#[cold]
#[inline(never)]
fn check_interrupts_cold<H: Host>(host: &H) -> Result<(), SiftError> {
    host.check_interrupts_slow()
}

/// Zero-`sigsetjmp` fast-path interrupt check.
#[inline(always)]
pub fn check_interrupts<H: Host>(host: &H) -> Result<(), SiftError> {
    if host.interrupt_pending() {
        check_interrupts_cold(host)
    } else {
        Ok(())
    }
}

#[derive(Debug)]
struct MemXlogState {
    next_id: u64,
    active: HashMap<u64, Vec<(BlockNo, [u8; SIFT_RS_BLCKSZ])>>,
}

/// Pure-Rust in-memory `Host` test double with deterministic fault injection.
#[derive(Debug)]
pub struct MemHost {
    pages: Mutex<HashMap<u32, [u8; SIFT_RS_BLCKSZ]>>,
    xlog: Mutex<MemXlogState>,
    lsn: AtomicU64,
    aborted_xlogs: AtomicU64,
    canceled: AtomicBool,
    fail_blkno: AtomicU32,
    pressure: AtomicU8,
    budget_bytes: AtomicUsize,
    logs: Mutex<Vec<(u8, String)>>,
}

impl MemHost {
    pub const NO_FAIL_BLK: u32 = u32::MAX;

    pub fn new() -> Self {
        Self {
            pages: Mutex::new(HashMap::new()),
            xlog: Mutex::new(MemXlogState {
                next_id: 1,
                active: HashMap::new(),
            }),
            lsn: AtomicU64::new(0),
            aborted_xlogs: AtomicU64::new(0),
            canceled: AtomicBool::new(false),
            fail_blkno: AtomicU32::new(Self::NO_FAIL_BLK),
            pressure: AtomicU8::new(MemPressure::Ok as u8),
            budget_bytes: AtomicUsize::new(4 * 1024 * 1024),
            logs: Mutex::new(Vec::new()),
        }
    }

    /// Current committed WAL LSN in `MemHost`.
    pub fn lsn(&self) -> u64 {
        self.lsn.load(Ordering::Acquire)
    }

    /// Number of aborted WAL transactions observed by `MemHost`.
    pub fn aborted_xlogs(&self) -> u64 {
        self.aborted_xlogs.load(Ordering::Acquire)
    }

    pub fn put_page(&self, blkno: u32, page: [u8; SIFT_RS_BLCKSZ]) {
        if let Ok(mut map) = self.pages.lock() {
            map.insert(blkno, page);
        }
    }

    pub fn set_canceled(&self, canceled: bool) {
        self.canceled.store(canceled, Ordering::Release);
    }

    pub fn set_fail_blkno(&self, blkno: u32) {
        self.fail_blkno.store(blkno, Ordering::Release);
    }

    pub fn set_pressure(&self, pressure: MemPressure) {
        self.pressure.store(pressure as u8, Ordering::Release);
    }

    pub fn set_budget_bytes(&self, bytes: usize) {
        self.budget_bytes.store(bytes, Ordering::Release);
    }

    pub fn take_logs(&self) -> Vec<(u8, String)> {
        match self.logs.lock() {
            Ok(mut guard) => core::mem::take(&mut *guard),
            Err(_) => Vec::new(),
        }
    }
}

impl Default for MemHost {
    fn default() -> Self {
        Self::new()
    }
}

/// Divides a base memory budget across `npart * nops` active operators.
pub(crate) fn scaled_budget_bytes(base: usize, npart: i32, nops: i32) -> usize {
    let div = usize::try_from(npart.max(1))
        .unwrap_or(1)
        .saturating_mul(usize::try_from(nops.max(1)).unwrap_or(1));
    base / div.max(1)
}

/// Deterministic 64-bit splitmix/FNV mixer for `MemHost` unit tests.
pub(crate) fn mem_hash_bytes(data: &[u8], seed: u64) -> u64 {
    let mut h = seed ^ 0xcbf2_9ce4_8422_2325u64;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3u64);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccdu64);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53u64);
    h ^ (h >> 33)
}

impl Host for MemHost {
    fn interrupt_pending(&self) -> bool {
        self.canceled.load(Ordering::Acquire)
    }

    fn check_interrupts_slow(&self) -> Result<(), SiftError> {
        if self.canceled.load(Ordering::Acquire) {
            Err(SiftError::Canceled)
        } else {
            Ok(())
        }
    }

    fn mem_pressure(&self, _tracker: Option<TrackerHandle>, _exact: bool) -> MemPressure {
        MemPressure::from_u8(self.pressure.load(Ordering::Acquire))
    }

    fn mem_budget_bytes(&self, _class: BudgetClass, npart: i32, nops: i32) -> usize {
        scaled_budget_bytes(self.budget_bytes.load(Ordering::Acquire), npart, nops)
    }

    fn pin_heap(&self) {}

    fn read_page(
        &self,
        _rel: RelHandle,
        blkno: u32,
        dst: &mut [u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        if blkno == self.fail_blkno.load(Ordering::Acquire) {
            return Err(SiftError::HostPropagate {
                msg: format!("injected read failure at block {blkno}"),
                detail: String::new(),
                hint: String::new(),
            });
        }
        let guard = self.pages.lock().map_err(|_| SiftError::Invariant {
            msg: "MemHost pages lock poisoned".to_owned(),
        })?;
        match guard.get(&blkno) {
            Some(page) => {
                dst.copy_from_slice(page);
                Ok(())
            }
            None => Err(SiftError::CorruptIndex {
                msg: format!("block {blkno} does not exist in MemHost"),
                detail: String::new(),
            }),
        }
    }

    fn hash_bytes_ext(&self, data: &[u8], seed: u64) -> u64 {
        mem_hash_bytes(data, seed)
    }

    fn hash_u32_ext(&self, k: u32, seed: u64) -> u64 {
        mem_hash_bytes(&k.to_le_bytes(), seed)
    }

    fn lz4_compress(&self, _src: &[u8], _dst: &mut [u8]) -> Result<usize, SiftError> {
        Err(SiftError::unsupported(
            "MemHost does not provide LZ4 compression",
            "Use CAbiHost for compression tests.",
        ))
    }

    fn lz4_decompress(&self, _src: &[u8], _dst: &mut [u8]) -> Result<(), SiftError> {
        Err(SiftError::unsupported(
            "MemHost does not provide LZ4 decompression",
            "Use CAbiHost for decompression tests.",
        ))
    }

    fn zstd_compress(&self, _src: &[u8], _level: i32, _dst: &mut [u8]) -> Result<usize, SiftError> {
        Err(SiftError::unsupported(
            "MemHost does not provide zstd compression",
            "Use CAbiHost for compression tests.",
        ))
    }

    fn zstd_decompress(&self, _src: &[u8], _dst: &mut [u8]) -> Result<(), SiftError> {
        Err(SiftError::unsupported(
            "MemHost does not provide zstd decompression",
            "Use CAbiHost for decompression tests.",
        ))
    }

    fn log(&self, level: u8, msg: &str) {
        if let Ok(mut guard) = self.logs.lock() {
            guard.push((level, msg.to_owned()));
        }
    }

    fn xlog_start(&self, _rel: RelHandle) -> Result<XlogHandle, SiftError> {
        let mut xlog = self.xlog.lock().map_err(|_| SiftError::Invariant {
            msg: "MemHost xlog lock poisoned".to_owned(),
        })?;
        let id = xlog.next_id;
        xlog.next_id = xlog.next_id.wrapping_add(1).max(1);
        xlog.active.insert(id, Vec::new());
        Ok(XlogHandle(id))
    }

    fn xlog_stage_page(
        &self,
        xlog_handle: XlogHandle,
        _rel: RelHandle,
        blkno: BlockNo,
        _mode: XlogImageMode,
        page: &[u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        let mut xlog = self.xlog.lock().map_err(|_| SiftError::Invariant {
            msg: "MemHost xlog lock poisoned".to_owned(),
        })?;
        let staged = xlog
            .active
            .get_mut(&xlog_handle.0)
            .ok_or_else(|| SiftError::Invariant {
                msg: format!(
                    "MemHost::xlog_stage_page called without active XlogTx (handle={})",
                    xlog_handle.0
                ),
            })?;
        staged.push((blkno, *page));
        Ok(())
    }

    fn xlog_finish(&self, xlog_handle: XlogHandle) -> Result<u64, SiftError> {
        let staged = {
            let mut xlog = self.xlog.lock().map_err(|_| SiftError::Invariant {
                msg: "MemHost xlog lock poisoned".to_owned(),
            })?;
            xlog.active
                .remove(&xlog_handle.0)
                .ok_or_else(|| SiftError::Invariant {
                    msg: format!(
                        "MemHost::xlog_finish called without active XlogTx (handle={})",
                        xlog_handle.0
                    ),
                })?
        };
        let mut pages = self.pages.lock().map_err(|_| SiftError::Invariant {
            msg: "MemHost pages lock poisoned".to_owned(),
        })?;
        for (blkno, page) in staged {
            pages.insert(blkno.as_u32(), page);
        }
        Ok(self.lsn.fetch_add(1, Ordering::AcqRel) + 1)
    }

    fn xlog_abort(&self, xlog_handle: XlogHandle) {
        if let Ok(mut xlog) = self.xlog.lock()
            && xlog.active.remove(&xlog_handle.0).is_some()
        {
            self.aborted_xlogs.fetch_add(1, Ordering::AcqRel);
        }
    }
}
