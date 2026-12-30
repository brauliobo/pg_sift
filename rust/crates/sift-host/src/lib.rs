#![forbid(unsafe_code)]

//! Safe host abstraction (`Host` trait), typed error model (`SiftError`), and
//! pure-Rust deterministic test double (`MemHost`).

use core::fmt;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use sift_abi::{HostMemTracker, HostRel, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_alloc::{ArenaFull, BudgetClass, MemPressure};

pub mod sys_root_col_wire_types;
pub mod shred_wire_types;
pub mod adaptive_pipeline;
pub mod agg_abi_types;
pub mod engine_abi_types;
pub mod lru_cache;
pub mod page_guard;
pub mod pg_consts;
pub mod pg_consts_shared;
pub mod shadow;
pub mod sift_abi_types;
pub mod small_str;
pub mod sort;
pub mod stack_vec;

pub use small_str::SmallStr;
pub use stack_vec::StackVec;

pub use page_guard::{
    AllocatedExtent, BlockNo, CommitProof, ExtentRange, ExtentReleaser, LeasedPage,
    MAX_GENERIC_XLOG_PAGES, QuarantinedExtent, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD,
    SIFT_PAGE_SPECIAL_OFFSET, SIFT_PT_FSM_META, SiftPageValidator, XlogGuard, XlogHandle,
    XlogImageMode, XlogTx, init_sift_page, set_page_used,
};
pub use shadow::{BlockOwnerKind, BlockState, ShadowDisk};

/// Typed Rust error variant payload matching `SiftStatus` and `scripts/check/errors.sh` policy.
///
/// `Limit`, `Unsupported`, and `Prereq` carry an explicit `hint` (or `detail`)
/// matching PostgreSQL SQLSTATE 54000 / 0A000 / 55000 requirements.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SiftErrorKind {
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

/// Boxed 8-byte handle (`NonNull` niche) around [`SiftErrorKind`] so `Result<T, SiftError>`
/// fits in registers (`8` bytes for `()`, `16` bytes for `u64`/`bool`/pointers) instead of
/// forcing 88-byte stack `sret` returns across the workspace.
#[derive(Clone, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct SiftError(Box<SiftErrorKind>);

const _: () = {
    assert!(core::mem::size_of::<SiftError>() == 8);
    assert!(core::mem::size_of::<Result<(), SiftError>>() == 8);
    assert!(core::mem::size_of::<Result<u64, SiftError>>() == 16);
    assert!(core::mem::size_of::<Result<bool, SiftError>>() == 16);
};

impl core::ops::Deref for SiftError {
    type Target = SiftErrorKind;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl core::ops::DerefMut for SiftError {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl From<SiftErrorKind> for SiftError {
    #[cold]
    #[inline(never)]
    fn from(kind: SiftErrorKind) -> Self {
        Self(Box::new(kind))
    }
}

impl SiftError {
    #[cold]
    #[inline(never)]
    pub fn new(kind: SiftErrorKind) -> Self {
        Self(Box::new(kind))
    }

    #[inline]
    pub fn kind(&self) -> &SiftErrorKind {
        &self.0
    }

    #[inline]
    pub fn into_kind(self) -> SiftErrorKind {
        *self.0
    }

    #[cold]
    #[inline(never)]
    pub fn corrupt_index(msg: impl Into<String>) -> Self {
        Self::new(SiftErrorKind::CorruptIndex {
            msg: msg.into(),
            detail: String::new(),
        })
    }

    #[cold]
    #[inline(never)]
    pub fn corrupt_data(msg: impl Into<String>) -> Self {
        Self::new(SiftErrorKind::CorruptData {
            msg: msg.into(),
            detail: String::new(),
        })
    }

    #[cold]
    #[inline(never)]
    pub fn corrupt_other_data(msg: impl Into<String>) -> Self {
        Self::new(SiftErrorKind::CorruptOtherData {
            msg: msg.into(),
            detail: String::new(),
        })
    }

    #[cold]
    #[inline(never)]
    pub fn invalid(msg: impl Into<String>) -> Self {
        Self::new(SiftErrorKind::InvalidParam { msg: msg.into() })
    }

    #[cold]
    #[inline(never)]
    pub fn range(msg: impl Into<String>) -> Self {
        Self::new(SiftErrorKind::Range { msg: msg.into() })
    }

    #[cold]
    #[inline(never)]
    pub fn syntax(msg: impl Into<String>) -> Self {
        Self::new(SiftErrorKind::Syntax { msg: msg.into() })
    }

    #[cold]
    #[inline(never)]
    pub fn oom(msg: impl Into<String>, hint: impl Into<String>) -> Self {
        Self::new(SiftErrorKind::Oom {
            msg: msg.into(),
            hint: hint.into(),
        })
    }

    #[cold]
    #[inline(never)]
    pub fn canceled() -> Self {
        Self::new(SiftErrorKind::Canceled)
    }

    #[cold]
    #[inline(never)]
    pub fn serial_fallback() -> Self {
        Self::new(SiftErrorKind::SerialFallback)
    }

    #[cold]
    #[inline(never)]
    pub fn arena_full(requested: u32, remaining: u32) -> Self {
        Self::new(SiftErrorKind::ArenaFull {
            requested,
            remaining,
        })
    }

    #[cold]
    #[inline(never)]
    pub fn work_mem(msg: impl Into<String>) -> Self {
        Self::new(SiftErrorKind::WorkMem { msg: msg.into() })
    }

    #[cold]
    #[inline(never)]
    pub fn invariant(msg: impl Into<String>) -> Self {
        Self::new(SiftErrorKind::Invariant { msg: msg.into() })
    }

    /// Attaches a PostgreSQL `errdetail` string to error variants that carry one.
    #[cold]
    #[inline(never)]
    pub fn with_detail(mut self, new_detail: impl Into<String>) -> Self {
        let d = new_detail.into();
        match &mut *self.0 {
            SiftErrorKind::CorruptIndex { detail, .. }
            | SiftErrorKind::CorruptData { detail, .. }
            | SiftErrorKind::CorruptOtherData { detail, .. }
            | SiftErrorKind::CorruptOtherIndex { detail, .. }
            | SiftErrorKind::Limit { detail, .. }
            | SiftErrorKind::Unsupported { detail, .. }
            | SiftErrorKind::Prereq { detail, .. }
            | SiftErrorKind::HostPropagate { detail, .. }
            | SiftErrorKind::HostSqlState { detail, .. } => *detail = d,
            _ => {}
        }
        self
    }

    #[cold]
    #[inline(never)]
    pub fn limit(msg: impl Into<String>, hint: impl Into<String>) -> Self {
        let hint = hint.into();
        debug_assert!(!hint.is_empty(), "54000 limit errors require a hint");
        Self::new(SiftErrorKind::Limit {
            msg: msg.into(),
            detail: String::new(),
            hint,
        })
    }

    #[cold]
    #[inline(never)]
    pub fn limit_with_detail(msg: impl Into<String>, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        debug_assert!(!detail.is_empty(), "54000 limit errors require a detail");
        Self::new(SiftErrorKind::Limit {
            msg: msg.into(),
            detail,
            hint: String::new(),
        })
    }

    #[cold]
    #[inline(never)]
    pub fn unsupported(msg: impl Into<String>, hint: impl Into<String>) -> Self {
        let hint = hint.into();
        debug_assert!(!hint.is_empty(), "0A000 unsupported errors require a hint");
        Self::new(SiftErrorKind::Unsupported {
            msg: msg.into(),
            detail: String::new(),
            hint,
        })
    }

    #[cold]
    #[inline(never)]
    pub fn prereq(msg: impl Into<String>, hint: impl Into<String>) -> Self {
        let hint = hint.into();
        debug_assert!(!hint.is_empty(), "55000 prereq errors require a hint");
        Self::new(SiftErrorKind::Prereq {
            msg: msg.into(),
            detail: String::new(),
            hint,
        })
    }
}

/// Free-function shorthand for [`SiftError::corrupt_index`] so crates can
/// `use sift_host::corrupt_index as corrupt;` without duplicating local wrappers.
#[inline]
pub fn corrupt_index(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_index(msg)
}

/// Free-function shorthand for [`SiftError::corrupt_data`].
#[inline]
pub fn corrupt_data(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_data(msg)
}

/// Free-function shorthand for [`SiftError::invalid`].
#[inline]
pub fn invalid_param(msg: impl Into<String>) -> SiftError {
    SiftError::invalid(msg)
}

/// Free-function shorthand for [`SiftError::unsupported`].
#[inline]
pub fn unsupported(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::unsupported(msg, hint)
}

impl SiftError {

    pub fn status(&self) -> SiftStatus {
        match self.kind() {
            SiftErrorKind::CorruptIndex { .. } => SiftStatus::ErrCorruptIndex,
            SiftErrorKind::CorruptData { .. } => SiftStatus::ErrCorruptData,
            SiftErrorKind::CorruptOtherData { .. } => SiftStatus::ErrCorruptOtherData,
            SiftErrorKind::CorruptOtherIndex { .. } => SiftStatus::ErrCorruptOtherIndex,
            SiftErrorKind::Limit { .. } => SiftStatus::ErrLimit,
            SiftErrorKind::Unsupported { .. } => SiftStatus::ErrUnsupported,
            SiftErrorKind::Prereq { .. } => SiftStatus::ErrPrereq,
            SiftErrorKind::InvalidParam { .. } => SiftStatus::ErrInvalidParam,
            SiftErrorKind::Range { .. } => SiftStatus::ErrRange,
            SiftErrorKind::Syntax { .. } => SiftStatus::ErrSyntax,
            SiftErrorKind::Regex { .. } => SiftStatus::ErrRegex,
            SiftErrorKind::Encoding { .. } => SiftStatus::ErrEncoding,
            SiftErrorKind::Serialization { .. } => SiftStatus::ErrSerialization,
            SiftErrorKind::Oom { .. } => SiftStatus::ErrOom,
            SiftErrorKind::Canceled => SiftStatus::ErrCanceled,
            SiftErrorKind::ArenaFull { .. } => SiftStatus::ErrArenaFull,
            SiftErrorKind::SerialFallback => SiftStatus::ErrSerialFallback,
            SiftErrorKind::WorkMem { .. } => SiftStatus::ErrWorkMem,
            SiftErrorKind::HostPropagate { .. } | SiftErrorKind::HostSqlState { .. } => {
                SiftStatus::ErrHostPropagate
            }
            SiftErrorKind::Invariant { .. } => SiftStatus::ErrInvariant,
            SiftErrorKind::Panic { .. } => SiftStatus::ErrPanic,
        }
    }

    pub fn write_to_buf(&self, eb: &mut SiftErrBuf) {
        let st = self.status();
        match self.kind() {
            SiftErrorKind::CorruptIndex { msg, detail }
            | SiftErrorKind::CorruptData { msg, detail }
            | SiftErrorKind::CorruptOtherData { msg, detail }
            | SiftErrorKind::CorruptOtherIndex { msg, detail } => eb.set(st, msg, detail, ""),
            SiftErrorKind::Limit { msg, detail, hint }
            | SiftErrorKind::Unsupported { msg, detail, hint }
            | SiftErrorKind::Prereq { msg, detail, hint }
            | SiftErrorKind::HostPropagate { msg, detail, hint } => eb.set(st, msg, detail, hint),
            SiftErrorKind::HostSqlState {
                sqlstate,
                msg,
                detail,
                hint,
            } => {
                eb.set(st, msg, detail, hint);
                eb.set_args(*sqlstate, 0);
            }
            SiftErrorKind::InvalidParam { msg }
            | SiftErrorKind::Range { msg }
            | SiftErrorKind::Syntax { msg }
            | SiftErrorKind::Regex { msg }
            | SiftErrorKind::Encoding { msg }
            | SiftErrorKind::Serialization { msg }
            | SiftErrorKind::WorkMem { msg }
            | SiftErrorKind::Invariant { msg }
            | SiftErrorKind::Panic { msg } => eb.set(st, msg, "", ""),
            SiftErrorKind::Oom { msg, hint } => eb.set(st, msg, "", hint),
            SiftErrorKind::Canceled => {
                eb.set(st, "canceling statement due to user request", "", "")
            }
            SiftErrorKind::ArenaFull {
                requested,
                remaining,
            } => {
                eb.set(st, "scratch arena exhausted", "", "");
                eb.set_args(*requested, *remaining);
            }
            SiftErrorKind::SerialFallback => eb.set(st, "parallel worker serial fallback", "", ""),
        }
    }

    #[cold]
    pub fn from_err_buf(status: SiftStatus, eb: &SiftErrBuf) -> Self {
        let msg = eb.msg_str().to_owned();
        let detail = eb.detail_str().to_owned();
        let hint = eb.hint_str().to_owned();
        Self::new(match status {
            SiftStatus::Ok => SiftErrorKind::Invariant {
                msg: "converted SiftStatus::Ok into SiftError".to_owned(),
            },
            SiftStatus::ErrCorruptIndex => SiftErrorKind::CorruptIndex { msg, detail },
            SiftStatus::ErrCorruptData => SiftErrorKind::CorruptData { msg, detail },
            SiftStatus::ErrCorruptOtherData => SiftErrorKind::CorruptOtherData { msg, detail },
            SiftStatus::ErrCorruptOtherIndex => SiftErrorKind::CorruptOtherIndex { msg, detail },
            SiftStatus::ErrLimit => SiftErrorKind::Limit { msg, detail, hint },
            SiftStatus::ErrUnsupported => SiftErrorKind::Unsupported { msg, detail, hint },
            SiftStatus::ErrPrereq => SiftErrorKind::Prereq { msg, detail, hint },
            SiftStatus::ErrInvalidParam => SiftErrorKind::InvalidParam { msg },
            SiftStatus::ErrRange => SiftErrorKind::Range { msg },
            SiftStatus::ErrSyntax => SiftErrorKind::Syntax { msg },
            SiftStatus::ErrRegex => SiftErrorKind::Regex { msg },
            SiftStatus::ErrEncoding => SiftErrorKind::Encoding { msg },
            SiftStatus::ErrSerialization => SiftErrorKind::Serialization { msg },
            SiftStatus::ErrOom => SiftErrorKind::Oom { msg, hint },
            SiftStatus::ErrCanceled => SiftErrorKind::Canceled,
            SiftStatus::ErrArenaFull => SiftErrorKind::ArenaFull {
                requested: eb.arg0,
                remaining: eb.arg1,
            },
            SiftStatus::ErrSerialFallback => SiftErrorKind::SerialFallback,
            SiftStatus::ErrWorkMem => SiftErrorKind::WorkMem { msg },
            SiftStatus::ErrHostPropagate => {
                if eb.arg0 != 0 {
                    SiftErrorKind::HostSqlState {
                        sqlstate: eb.arg0,
                        msg,
                        detail,
                        hint,
                    }
                } else {
                    SiftErrorKind::HostPropagate { msg, detail, hint }
                }
            }
            SiftStatus::ErrInvariant => SiftErrorKind::Invariant { msg },
            SiftStatus::ErrPanic => SiftErrorKind::Panic { msg },
        })
    }
}

impl From<ArenaFull> for SiftError {
    #[cold]
    #[inline(never)]
    fn from(e: ArenaFull) -> Self {
        Self::arena_full(
            u32::try_from(e.requested).unwrap_or(u32::MAX),
            u32::try_from(e.remaining).unwrap_or(u32::MAX),
        )
    }
}

impl fmt::Display for SiftError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind() {
            SiftErrorKind::CorruptIndex { msg, .. }
            | SiftErrorKind::CorruptData { msg, .. }
            | SiftErrorKind::CorruptOtherData { msg, .. }
            | SiftErrorKind::CorruptOtherIndex { msg, .. }
            | SiftErrorKind::Limit { msg, .. }
            | SiftErrorKind::Unsupported { msg, .. }
            | SiftErrorKind::Prereq { msg, .. }
            | SiftErrorKind::InvalidParam { msg }
            | SiftErrorKind::Range { msg }
            | SiftErrorKind::Syntax { msg }
            | SiftErrorKind::Regex { msg }
            | SiftErrorKind::Encoding { msg }
            | SiftErrorKind::Serialization { msg }
            | SiftErrorKind::Oom { msg, .. }
            | SiftErrorKind::WorkMem { msg }
            | SiftErrorKind::HostPropagate { msg, .. }
            | SiftErrorKind::HostSqlState { msg, .. }
            | SiftErrorKind::Invariant { msg }
            | SiftErrorKind::Panic { msg } => f.write_str(msg),
            SiftErrorKind::Canceled => f.write_str("canceling statement due to user request"),
            SiftErrorKind::ArenaFull {
                requested,
                remaining,
            } => write!(
                f,
                "scratch arena full (requested {requested} bytes, {remaining} remaining)"
            ),
            SiftErrorKind::SerialFallback => f.write_str("parallel worker serial fallback"),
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
            Err(SiftError::canceled())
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
            return Err(SiftError::new(SiftErrorKind::HostPropagate {
                msg: format!("injected read failure at block {blkno}"),
                detail: String::new(),
                hint: String::new(),
            }));
        }
        let guard = self
            .pages
            .lock()
            .map_err(|_| SiftError::invariant("MemHost pages lock poisoned"))?;
        match guard.get(&blkno) {
            Some(page) => {
                dst.copy_from_slice(page);
                Ok(())
            }
            None => Err(SiftError::corrupt_index(format!(
                "block {blkno} does not exist in MemHost"
            ))),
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
        let mut xlog = self
            .xlog
            .lock()
            .map_err(|_| SiftError::invariant("MemHost xlog lock poisoned"))?;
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
        let mut xlog = self
            .xlog
            .lock()
            .map_err(|_| SiftError::invariant("MemHost xlog lock poisoned"))?;
        let staged = xlog.active.get_mut(&xlog_handle.0).ok_or_else(|| {
            SiftError::invariant(format!(
                "MemHost::xlog_stage_page called without active XlogTx (handle={})",
                xlog_handle.0
            ))
        })?;
        staged.push((blkno, *page));
        Ok(())
    }

    fn xlog_finish(&self, xlog_handle: XlogHandle) -> Result<u64, SiftError> {
        let staged = {
            let mut xlog = self
                .xlog
                .lock()
                .map_err(|_| SiftError::invariant("MemHost xlog lock poisoned"))?;
            xlog.active.remove(&xlog_handle.0).ok_or_else(|| {
                SiftError::invariant(format!(
                    "MemHost::xlog_finish called without active XlogTx (handle={})",
                    xlog_handle.0
                ))
            })?
        };
        let mut pages = self
            .pages
            .lock()
            .map_err(|_| SiftError::invariant("MemHost pages lock poisoned"))?;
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
