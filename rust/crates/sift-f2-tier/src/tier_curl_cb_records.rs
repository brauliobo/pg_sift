//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage-maint` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const GROW_MAX: u64 = 64u64 << 20;

pub const SC_READFUNC_ABORT: usize = 0x1000_0000;

pub const SC_INFO_RESPONSE_CODE: c_int = 0x20_0002;

pub const SC_WRITEDATA: c_int = 10001;

pub const SC_URL: c_int = 10002;

pub const SC_READDATA: c_int = 10009;

pub const SC_HEADERDATA: c_int = 10029;

pub const SC_USERAGENT: c_int = 10018;

pub const SC_HTTPHEADER: c_int = 10023;

pub const SC_CUSTOMREQUEST: c_int = 10036;

pub const SC_XFERINFODATA: c_int = 10057;

pub const SC_TIMEOUT: c_int = 13;

pub const SC_LOW_SPEED_LIMIT: c_int = 19;

pub const SC_LOW_SPEED_TIME: c_int = 20;

pub const SC_NOPROGRESS: c_int = 43;

pub const SC_NOBODY: c_int = 44;

pub const SC_UPLOAD: c_int = 46;

pub const SC_FOLLOWLOCATION: c_int = 52;

pub const SC_CONNECTTIMEOUT: c_int = 78;

pub const SC_PROTOCOLS: c_int = 181;

pub const SC_PROTO_HTTP_HTTPS: i64 = 3;

pub const SC_NOSIGNAL: c_int = 99;

pub const SC_WRITEFUNCTION: c_int = 20011;

pub const SC_READFUNCTION: c_int = 20012;

pub const SC_HEADERFUNCTION: c_int = 20079;

pub const SC_XFERINFOFUNCTION: c_int = 20219;

pub const SC_INFILESIZE_LARGE: c_int = 30115;
