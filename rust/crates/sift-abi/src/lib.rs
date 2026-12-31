#![no_std]
#![forbid(unsafe_code)]

//! Version-invariant `#[repr(C)]` ABI definitions mirrored byte-for-byte in
//! `src/core/span.h`.

extern crate alloc;

pub mod acc;
pub mod agg;
pub mod align;
pub mod bits;
pub mod bytes;
pub mod calendar;
pub mod col;
pub mod datum;
pub mod engine;
pub mod ffi;
pub mod float;
pub mod format;
pub mod hash;
pub mod heap;
pub mod pg;
pub mod range;
pub mod sorted;
pub mod varint;
pub mod xid;

use core::{cell::Cell, fmt, ptr::NonNull};

pub const SIFT_RS_ABI_VERSION: u32 = 1;
pub const SIFT_RS_BLCKSZ: usize = 8192;
pub const SIFT_RS_ERR_MSG_CAP: usize = 512;
pub const SIFT_RS_ERR_DETAIL_CAP: usize = 512;
pub const SIFT_RS_ERR_HINT_CAP: usize = 256;

pub const SIFT_BUF_LOCK_NONE: u8 = 0;
pub const SIFT_BUF_LOCK_SHARE: u8 = 1;
pub const SIFT_BUF_LOCK_EXCLUSIVE: u8 = 2;

/// CPU capability bitmask mirroring `SIFT_CPU_*` in `src/core/cpu.h`.
pub const SIFT_CPU_POPCNT: u32 = 0x0001;
pub const SIFT_CPU_BMI2: u32 = 0x0002;
pub const SIFT_CPU_BMI2_FAST: u32 = 0x0004;
pub const SIFT_CPU_AVX2: u32 = 0x0008;
pub const SIFT_CPU_AVX512: u32 = 0x0010;
pub const SIFT_CPU_AVX512_VPOPCNT: u32 = 0x0020;
pub const SIFT_CPU_AVX512_VBMI2: u32 = 0x0040;
pub const SIFT_CPU_NEON: u32 = 0x0080;
pub const SIFT_CPU_AVX512_VBMI: u32 = 0x0100;
pub const SIFT_CPU_X86_V3: u32 = 0x0200;
pub const SIFT_CPU_X86_V4: u32 = 0x0400;
pub const SIFT_CPU_ARM_CRC32: u32 = 0x0800;
pub const SIFT_CPU_ARM_DOTPROD: u32 = 0x1000;
pub const SIFT_CPU_ARM_SVE: u32 = 0x2000;
pub const SIFT_CPU_ARM_SVE2: u32 = 0x4000;
pub const SIFT_CPU_SSE42: u32 = 0x8000;

/// SIMD level rank mirroring `SiftSimdLevel` in `src/core/cpu.h`.
pub const SIFT_SIMD_SCALAR: u32 = 0;
pub const SIFT_SIMD_AVX2: u32 = 1;
pub const SIFT_SIMD_AVX512: u32 = 2;
pub const SIFT_SIMD_NEON: u32 = SIFT_SIMD_AVX2;

/// Log levels for `sift_host_log`.
pub const SIFT_LOG_DEBUG1: u8 = 0;

macro_rules! opaque_handle {
    ($($name:ident),* $(,)?) => {
        $(
            #[repr(C)]
            pub struct $name {
                _changed_by_host: core::cell::UnsafeCell<[u8; 0]>,
                _backend_thread: core::marker::PhantomData<*mut ()>,
            }

            impl $name {
                /// The pointer that PostgreSQL and C take.
                #[inline(always)]
                pub const fn as_ptr(&self) -> *mut Self {
                    core::ptr::from_ref(self).cast_mut()
                }
            }

            impl fmt::Debug for $name {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str(stringify!($name))
                }
            }
        )*
    };
}

pub mod handles;

opaque_handle!(
    HostRel,
    HostCallInfo,
    HostPlannerInfo,
    HostRelOptInfo,
    HostIndexOptInfo,
    HostMemCtx,
    HostMemTracker,
    HostXlog,
    HostBufFile,
    HostSnap,
    HostReadStream,
    HostRegex,
    HostBuildGuard,
    HostColSource,
    HostF1Log,
    HostF2Build,
    HostF2Scan,
    HostIndexScan,
    HostLookupCache,
    HostMaintOps,
    HostMaintTable,
    HostParallelLeader,
    HostPendingIndex,
    HostPreaggBlock,
    HostRowBuf,
    HostScan,
    HostScope,
    HostScopeBuildStats,
    HostScopeEntity,
    HostSlot,
    PgCustomScanState,
    HostTableState,
    HostWriteTarget,
    PgBitmapset,
    PgDsaArea,
    PgErrorData,
    PgExecutorState,
    PgExplainState,
    PgExprContext,
    PgIndexInfo,
    PgGroupPathExtra,
    PgList,
    PgNode,
    PgSharedFileSet,
    PgTupleDesc,
);

/// Value-type buffer token matching `HostBuf` in `src/core/span.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct HostBuf {
    pub id: u64,
    pub page: *mut u8,
    pub blkno: u32,
    pub lock_mode: u8,
    pub flags: u8,
    pub _pad: u16,
}

impl HostBuf {
    pub const INVALID: Self =
        Self { id: 0, page: core::ptr::null_mut(), blkno: 0, lock_mode: SIFT_BUF_LOCK_NONE, flags: 0, _pad: 0 };

    #[inline]
    pub const fn is_valid(&self) -> bool {
        !self.page.is_null()
    }
}

/// Error and status contract mirroring `enum SiftStatus` in `src/core/span.h`.
#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SiftStatus {
    Ok = 0,
    ErrCorruptIndex = 1,
    ErrCorruptData = 2,
    ErrCorruptOtherData = 3,
    ErrCorruptOtherIndex = 4,
    ErrLimit = 5,
    ErrUnsupported = 6,
    ErrPrereq = 7,
    ErrInvalidParam = 8,
    ErrRange = 9,
    ErrSyntax = 10,
    ErrRegex = 11,
    ErrEncoding = 12,
    ErrSerialization = 13,
    ErrOom = 14,
    ErrCanceled = 15,
    ErrArenaFull = 16,
    ErrSerialFallback = 17,
    ErrWorkMem = 18,
    ErrHostPropagate = 19,
    ErrInvariant = 20,
    ErrPanic = 21,
}

impl SiftStatus {
    pub const fn from_u32(v: u32) -> Self {
        match v {
            0 => Self::Ok,
            1 => Self::ErrCorruptIndex,
            2 => Self::ErrCorruptData,
            3 => Self::ErrCorruptOtherData,
            4 => Self::ErrCorruptOtherIndex,
            5 => Self::ErrLimit,
            6 => Self::ErrUnsupported,
            7 => Self::ErrPrereq,
            8 => Self::ErrInvalidParam,
            9 => Self::ErrRange,
            10 => Self::ErrSyntax,
            11 => Self::ErrRegex,
            12 => Self::ErrEncoding,
            13 => Self::ErrSerialization,
            14 => Self::ErrOom,
            15 => Self::ErrCanceled,
            16 => Self::ErrArenaFull,
            17 => Self::ErrSerialFallback,
            18 => Self::ErrWorkMem,
            19 => Self::ErrHostPropagate,
            21 => Self::ErrPanic,
            _ => Self::ErrInvariant,
        }
    }

    #[inline]
    pub const fn into_result(self) -> Result<(), Self> {
        if self.is_ok() { Ok(()) } else { Err(self) }
    }

    #[inline]
    pub const fn is_ok(self) -> bool {
        matches!(self, Self::Ok)
    }
}

/// Caller-allocated fixed-size error buffer matching `SiftErrBuf` in `src/core/span.h`.
///
/// It owns `report`, the `ErrorData` of a PostgreSQL error, until the error is taken or raised.
#[repr(C)]
pub struct SiftErrBuf {
    report: Cell<*mut PgErrorData>,
    pub status: u32,
    pub arg0: u32,
    pub arg1: u32,
    pub msg_len: u32,
    pub detail_len: u32,
    pub hint_len: u32,
    pub msg: [u8; SIFT_RS_ERR_MSG_CAP],
    pub detail: [u8; SIFT_RS_ERR_DETAIL_CAP],
    pub hint: [u8; SIFT_RS_ERR_HINT_CAP],
}

/// Header-only uninitialized-payload backing slot with the exact ABI layout of
/// [`SiftErrBuf`] (32-byte header and leading NUL sentinels initialized; the
/// remaining 1,277 payload bytes stay `MaybeUninit<u8>`).
#[repr(C)]
pub struct SiftErrBufUninit {
    report: Cell<*mut PgErrorData>,
    pub status: u32,
    pub arg0: u32,
    pub arg1: u32,
    pub msg_len: u32,
    pub detail_len: u32,
    pub hint_len: u32,
    pub msg: [core::mem::MaybeUninit<u8>; SIFT_RS_ERR_MSG_CAP],
    pub detail: [core::mem::MaybeUninit<u8>; SIFT_RS_ERR_DETAIL_CAP],
    pub hint: [core::mem::MaybeUninit<u8>; SIFT_RS_ERR_HINT_CAP],
}

impl SiftErrBufUninit {
    /// Initializes only the 32-byte header and leading NUL bytes, avoiding a
    /// 1,312-byte `memset` on the hot path.
    #[inline]
    pub const fn new() -> Self {
        let mut msg = [const { core::mem::MaybeUninit::uninit() }; SIFT_RS_ERR_MSG_CAP];
        let mut detail = [const { core::mem::MaybeUninit::uninit() }; SIFT_RS_ERR_DETAIL_CAP];
        let mut hint = [const { core::mem::MaybeUninit::uninit() }; SIFT_RS_ERR_HINT_CAP];
        msg[0] = core::mem::MaybeUninit::new(0);
        detail[0] = core::mem::MaybeUninit::new(0);
        hint[0] = core::mem::MaybeUninit::new(0);
        Self {
            report: Cell::new(core::ptr::null_mut()),
            status: SiftStatus::Ok as u32,
            arg0: 0,
            arg1: 0,
            msg_len: 0,
            detail_len: 0,
            hint_len: 0,
            msg,
            detail,
            hint,
        }
    }

    /// Hands the report over to `full`.
    pub fn move_report_to(&self, full: &mut SiftErrBuf) {
        full.report = self.report.replace(core::ptr::null_mut()).into();
    }

    /// Raw `*mut SiftErrBuf` pointer for passing to C host callbacks.
    #[inline]
    pub fn as_mut_ptr(&mut self) -> *mut SiftErrBuf {
        core::ptr::from_mut(self).cast::<SiftErrBuf>()
    }
}

impl Default for SiftErrBufUninit {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for SiftErrBufUninit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SiftErrBufUninit")
            .field("status", &SiftStatus::from_u32(self.status))
            .field("arg0", &self.arg0)
            .field("arg1", &self.arg1)
            .field("msg_len", &self.msg_len)
            .field("detail_len", &self.detail_len)
            .field("hint_len", &self.hint_len)
            .finish()
    }
}

impl SiftErrBuf {
    /// Where the report is. Only code that hands one over may write there.
    pub const REPORT_OFFSET: usize = core::mem::offset_of!(Self, report);

    /// Allocates a header-only uninitialized-payload error buffer slot on the
    /// stack without zeroing the 1,280-byte text arrays.
    #[inline]
    pub const fn uninit_header() -> SiftErrBufUninit {
        SiftErrBufUninit::new()
    }

    pub const fn zero() -> Self {
        Self {
            report: Cell::new(core::ptr::null_mut()),
            status: SiftStatus::Ok as u32,
            arg0: 0,
            arg1: 0,
            msg_len: 0,
            detail_len: 0,
            hint_len: 0,
            msg: [0; SIFT_RS_ERR_MSG_CAP],
            detail: [0; SIFT_RS_ERR_DETAIL_CAP],
            hint: [0; SIFT_RS_ERR_HINT_CAP],
        }
    }

    #[inline]
    pub fn clear_header(&mut self) {
        self.report.set(core::ptr::null_mut());
        self.status = SiftStatus::Ok as u32;
        self.arg0 = 0;
        self.arg1 = 0;
        self.msg_len = 0;
        self.detail_len = 0;
        self.hint_len = 0;
        self.msg[0] = 0;
        self.detail[0] = 0;
        self.hint[0] = 0;
    }

    pub fn set(&mut self, status: SiftStatus, msg: &str, detail: &str, hint: &str) {
        self.report.set(core::ptr::null_mut());
        self.status = status as u32;
        self.arg0 = 0;
        self.arg1 = 0;
        self.msg_len = write_c_utf8(&mut self.msg, msg);
        self.detail_len = write_c_utf8(&mut self.detail, detail);
        self.hint_len = write_c_utf8(&mut self.hint, hint);
    }

    /// Whether this is an error of PostgreSQL, of which the text fields are only a part.
    pub fn has_report(&self) -> bool {
        !self.report.get().is_null()
    }

    /// The caller owns the report from here on.
    pub fn take_report(&self) -> Option<NonNull<PgErrorData>> {
        NonNull::new(self.report.replace(core::ptr::null_mut()))
    }

    pub fn set_args(&mut self, arg0: u32, arg1: u32) {
        self.arg0 = arg0;
        self.arg1 = arg1;
    }

    pub fn msg_str(&self) -> &str {
        read_c_utf8(&self.msg, self.msg_len)
    }

    pub fn detail_str(&self) -> &str {
        read_c_utf8(&self.detail, self.detail_len)
    }

    pub fn hint_str(&self) -> &str {
        read_c_utf8(&self.hint, self.hint_len)
    }
}

impl Default for SiftErrBuf {
    fn default() -> Self {
        Self::zero()
    }
}

impl fmt::Debug for SiftErrBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SiftErrBuf")
            .field("status", &SiftStatus::from_u32(self.status))
            .field("arg0", &self.arg0)
            .field("arg1", &self.arg1)
            .field("msg", &self.msg_str())
            .field("detail", &self.detail_str())
            .field("hint", &self.hint_str())
            .finish()
    }
}

fn write_c_utf8(dst: &mut [u8], src: &str) -> u32 {
    if dst.is_empty() {
        return 0;
    }
    let max_bytes = dst.len() - 1;
    let mut take = src.len().min(max_bytes);
    while take > 0 && !src.is_char_boundary(take) {
        take -= 1;
    }
    dst[..take].copy_from_slice(&src.as_bytes()[..take]);
    dst[take] = 0;
    take as u32
}

fn read_c_utf8(buf: &[u8], len: u32) -> &str {
    let max = buf.len().saturating_sub(1);
    let n = (len as usize).min(max);
    let slice = &buf[..n];
    let nul = slice.iter().position(|&b| b == 0).unwrap_or(n);
    core::str::from_utf8(&slice[..nul]).unwrap_or("")
}

/// CPU capabilities snapshot matching `SiftRsCpu` in `src/core/span.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftRsCpu {
    pub flags: u32,
    pub detected: u32,
    pub active: u32,
}

/// Batched block read request matching `SiftHostBlockRead` in `src/core/span.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftHostBlockRead {
    pub blkno: u32,
    pub lock_mode: u8,
    pub _pad: [u8; 3],
}

/// Batched slice copy descriptor matching `SiftHostSliceCopy` in `src/core/span.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftHostSliceCopy {
    pub blkno: u32,
    pub page_off: u16,
    pub len: u16,
    pub dst_off: u32,
    pub _pad: u32,
}
