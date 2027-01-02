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

use core::{cell::Cell, fmt, mem::MaybeUninit, ptr::NonNull};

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
    HostBufFile,
    HostSnap,
    HostReadStream,
    HostRegex,
    HostBuildGuard,
    HostColSource,
    HostF1Log,
    HostF2Scan,
    HostIndexScan,
    HostLookupCache,
    HostMaintOps,
    HostParallelLeader,
    HostPendingIndex,
    HostPreaggBlock,
    HostRowBuf,
    HostScan,
    HostScopeBuildStats,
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

/// Defines a `#[repr($int)]` enum together with a `const fn` integer decoder.
#[macro_export]
macro_rules! int_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident : $int:ty => $fn_name:ident {
            $( $(#[$vmeta:meta])* $variant:ident = $val:literal ),* $(,)?
        }
    ) => {
        #[repr($int)]
        $(#[$meta])*
        $vis enum $name {
            $( $(#[$vmeta])* $variant = $val, )*
        }
        impl $name {
            #[inline]
            pub const fn $fn_name(raw: $int) -> Option<Self> {
                match raw {
                    $( $val => Some(Self::$variant), )*
                    _ => None,
                }
            }
        }
    };
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident : $int:ty => $fn_name:ident (default $def:ident) {
            $( $(#[$vmeta:meta])* $variant:ident = $val:literal ),* $(,)?
        }
    ) => {
        #[repr($int)]
        $(#[$meta])*
        $vis enum $name {
            $( $(#[$vmeta])* $variant = $val, )*
        }
        impl $name {
            #[inline]
            pub const fn $fn_name(raw: $int) -> Self {
                match raw {
                    $( $val => Self::$variant, )*
                    _ => Self::$def,
                }
            }
        }
    };
}

int_enum! {
    /// Error and status contract mirroring `enum SiftStatus` in `src/core/span.h`.
    #[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
    pub enum SiftStatus : u32 => from_u32 (default ErrInvariant) {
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
}

impl SiftStatus {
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
    msg_len: u32,
    detail_len: u32,
    hint_len: u32,
    msg: [MaybeUninit<u8>; SIFT_RS_ERR_MSG_CAP],
    detail: [MaybeUninit<u8>; SIFT_RS_ERR_DETAIL_CAP],
    hint: [MaybeUninit<u8>; SIFT_RS_ERR_HINT_CAP],
}

impl SiftErrBuf {
    /// Initializes only the 32-byte header and leading NUL bytes, avoiding a
    /// 1,312-byte `memset` on the hot path.
    #[inline]
    pub const fn uninit_header() -> Self {
        let mut msg = [const { MaybeUninit::uninit() }; SIFT_RS_ERR_MSG_CAP];
        let mut detail = [const { MaybeUninit::uninit() }; SIFT_RS_ERR_DETAIL_CAP];
        let mut hint = [const { MaybeUninit::uninit() }; SIFT_RS_ERR_HINT_CAP];
        msg[0] = MaybeUninit::new(0);
        detail[0] = MaybeUninit::new(0);
        hint[0] = MaybeUninit::new(0);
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

    #[inline]
    pub fn as_mut_ptr(&mut self) -> *mut Self {
        core::ptr::from_mut(self)
    }

    pub const REPORT_OFFSET: usize = core::mem::offset_of!(Self, report);

    pub const fn zero() -> Self {
        Self {
            report: Cell::new(core::ptr::null_mut()),
            status: SiftStatus::Ok as u32,
            arg0: 0,
            arg1: 0,
            msg_len: 0,
            detail_len: 0,
            hint_len: 0,
            msg: [MaybeUninit::new(0); SIFT_RS_ERR_MSG_CAP],
            detail: [MaybeUninit::new(0); SIFT_RS_ERR_DETAIL_CAP],
            hint: [MaybeUninit::new(0); SIFT_RS_ERR_HINT_CAP],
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
        self.msg[0].write(0);
        self.detail[0].write(0);
        self.hint[0].write(0);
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

    /// Includes space for the NUL that terminates the message for C.
    pub fn message_buffer(&self) -> &[MaybeUninit<u8>] {
        &self.msg
    }

    /// Each writer initializes the prefix it records. C writers must do the same.
    pub fn text_prefixes(&self) -> [&[MaybeUninit<u8>]; 3] {
        [
            &self.msg[..(self.msg_len as usize).min(self.msg.len() - 1)],
            &self.detail[..(self.detail_len as usize).min(self.detail.len() - 1)],
            &self.hint[..(self.hint_len as usize).min(self.hint.len() - 1)],
        ]
    }

    pub fn set_msg(&mut self, bytes: &[u8]) {
        self.msg_len = write_bytes(&mut self.msg, bytes);
    }

    pub fn set_detail(&mut self, bytes: &[u8]) {
        self.detail_len = write_bytes(&mut self.detail, bytes);
    }

    pub fn set_hint(&mut self, bytes: &[u8]) {
        self.hint_len = write_bytes(&mut self.hint, bytes);
    }
}

const _: () = {
    use core::mem::offset_of;
    assert!(offset_of!(SiftErrBuf, msg_len) == 20);
    assert!(offset_of!(SiftErrBuf, detail_len) == 24);
    assert!(offset_of!(SiftErrBuf, hint_len) == 28);
    assert!(offset_of!(SiftErrBuf, msg) == 32);
    assert!(offset_of!(SiftErrBuf, detail) == 32 + SIFT_RS_ERR_MSG_CAP);
    assert!(offset_of!(SiftErrBuf, hint) == 32 + SIFT_RS_ERR_MSG_CAP + SIFT_RS_ERR_DETAIL_CAP);
};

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
            .field("msg_len", &self.msg_len)
            .field("detail_len", &self.detail_len)
            .field("hint_len", &self.hint_len)
            .finish()
    }
}

fn write_c_utf8(dst: &mut [MaybeUninit<u8>], src: &str) -> u32 {
    let mut n = src.len().min(dst.len() - 1);
    while !src.is_char_boundary(n) {
        n -= 1;
    }
    write_bytes(dst, &src.as_bytes()[..n])
}

fn write_bytes(dst: &mut [MaybeUninit<u8>], src: &[u8]) -> u32 {
    let bytes = &src[..src.len().min(dst.len() - 1)];
    let n = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    dst[..n].write_copy_of_slice(&bytes[..n]);
    dst[n].write(0);
    n as u32
}

/// CPU capabilities snapshot matching `SiftRsCpu` in `src/core/span.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftRsCpu {
    pub flags: u32,
    pub detected: u32,
    pub active: u32,
}
