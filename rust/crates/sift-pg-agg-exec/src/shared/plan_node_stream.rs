//! C-ABI data shared by aggregate execution and `sift-ffi` (plan node stream).

use core::ffi::c_int;
use core::ffi::c_void;
use core::ptr;
use sift_agg_vexpr::stream_ops::StreamAggSpec;
use sift_agg_vexpr::stream_ops::StreamValSpec;

/// C-ABI transfer struct for `SiftAggStreamVal` (`src/agg/stream.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CStreamValSpec {
    pub slot: c_int,
    pub filter: c_int,
    pub typid: u32,
    pub scale: c_int,
    pub is_f64: bool,
}

impl From<&StreamValSpec> for CStreamValSpec {
    fn from(v: &StreamValSpec) -> Self {
        Self {
            slot: v.slot,
            filter: v.filter,
            typid: v.typid,
            scale: v.scale,
            is_f64: v.is_f64,
        }
    }
}

impl From<&CStreamValSpec> for StreamValSpec {
    fn from(v: &CStreamValSpec) -> Self {
        Self {
            slot: v.slot,
            filter: v.filter,
            typid: v.typid,
            scale: v.scale,
            is_f64: v.is_f64,
        }
    }
}

/// C-ABI transfer struct for `SiftAggStreamAgg` (`src/agg/stream.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CStreamAggSpec {
    pub kind: c_int,
    pub restype: u32,
    pub val: c_int,
}

impl From<&StreamAggSpec> for CStreamAggSpec {
    fn from(g: &StreamAggSpec) -> Self {
        Self {
            kind: g.kind,
            restype: g.restype,
            val: g.val,
        }
    }
}

impl From<&CStreamAggSpec> for StreamAggSpec {
    fn from(a: &CStreamAggSpec) -> Self {
        Self {
            kind: a.kind,
            restype: a.restype,
            val: a.val,
        }
    }
}

/// C-ABI transfer struct for `SiftAggStreamBin` (`src/agg/stream.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CStreamBinSpec {
    pub key: c_int,
    pub stride_us: i64,
    pub origin: i64,
}

impl From<&sift_agg_vexpr::stream_ops::StreamBinSpec> for CStreamBinSpec {
    fn from(b: &sift_agg_vexpr::stream_ops::StreamBinSpec) -> Self {
        Self {
            key: b.key,
            stride_us: b.stride_us,
            origin: b.origin,
        }
    }
}

/// C-ABI argument/result block exchanged with `sift_agg_stream_host` (`SIFT_HOST_TRY`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStreamArgs {
    pub ctx: *mut c_void,
    pub ptr_a: *mut c_void,
    pub ptr_b: *mut c_void,
    pub ptr_c: *mut c_void,
    pub i32_a: i32,
    pub i32_b: i32,
    pub i32_c: i32,
    pub i32_d: i32,
    pub u32_a: u32,
    pub u32_b: u32,
    pub u32_c: u32,
    pub i64_a: i64,
    pub i64_b: i64,
    pub flag_a: bool,
    pub flag_b: bool,
}

impl Default for CStreamArgs {
    fn default() -> Self {
        Self {
            ctx: ptr::null_mut(),
            ptr_a: ptr::null_mut(),
            ptr_b: ptr::null_mut(),
            ptr_c: ptr::null_mut(),
            i32_a: 0,
            i32_b: 0,
            i32_c: 0,
            i32_d: 0,
            u32_a: 0,
            u32_b: 0,
            u32_c: 0,
            i64_a: 0,
            i64_b: 0,
            flag_a: false,
            flag_b: false,
        }
    }
}
