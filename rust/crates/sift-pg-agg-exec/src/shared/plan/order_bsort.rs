//! C-ABI data shared by aggregate execution and `sift-ffi` (plan order bsort).

use core::ffi::c_int;
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostBufFile;

pub type SiftBsRawCmp = unsafe extern "C" fn(
    a: *const u8,
    alen: u32,
    ak0: u64,
    b: *const u8,
    blen: u32,
    bk0: u64,
    arg: *mut c_void,
) -> c_int;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftBsStats {
    pub initial_runs: u64,
    pub peak_headers: u64,
    pub fan: u64,
    pub budget: u64,
    pub peak_bytes: u64,
    pub input_buffer: u64,
    pub run_comparisons: u64,
    pub merge_comparisons: u64,
    pub merge_rows: u64,
    pub run_bytes: u64,
    pub written: u64,
    pub read: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BsEntry {
    pub k0: u64,
    pub off: u64,
    pub len_flags: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BsRun {
    pub fileno: c_int,
    pub offset: i64,
    pub nrows: u64,
    pub bytes: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct BsTape {
    pub data: *mut HostBufFile,
    pub headers: *mut HostBufFile,
    pub nruns: u64,
}

impl Default for BsTape {
    fn default() -> Self {
        Self {
            data: ptr::null_mut(),
            headers: ptr::null_mut(),
            nruns: 0,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct BsMergeRun {
    pub run: BsRun,
    pub buf: *mut u8,
    pub buf_cap: u32,
    pub buf_pos: u32,
    pub buf_len: u32,
    pub cur_k0: u64,
    pub cur_len_flags: u32,
    pub cur_row: *mut u8,
    pub cur_cap: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BsRandPos {
    pub idx: u64,
    pub eof: bool,
    pub prev_fileno: c_int,
    pub prev_offset: i64,
    pub last_fileno: c_int,
    pub last_offset: i64,
    pub next_fileno: c_int,
    pub next_offset: i64,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct BsFirstKey {
    pub i32_key: bool,
    pub i64_key: bool,
    pub unsigned_key: bool,
    pub reverse: bool,
    pub nulls_first: bool,
    pub abbreviated: bool,
    pub single: bool,
}

#[repr(C)]
#[derive(Debug)]
pub struct CSiftBlockSort {
    pub cx: *mut c_void,
    pub tuple_ctx: *mut c_void,
    pub budget: u64,
    pub run_rows: u32,
    pub stats: CSiftBsStats,
    pub bound: i64,
    pub random_access: bool,
    pub parallel_safe: bool,
    pub is_tuple: bool,
    pub finished: bool,

    pub raw_cmp: Option<SiftBsRawCmp>,
    pub raw_arg: *mut c_void,

    pub entries: *mut BsEntry,
    pub nrows: u64,
    pub entries_cap: u64,
    pub arena: *mut u8,
    pub arena_used: u64,
    pub arena_cap: u64,

    pub tape: BsTape,
    pub output: BsRun,
    pub row_bytes: u32,
    pub spilled_bytes: u64,
    pub total_rows: u64,

    pub mruns: *mut BsMergeRun,
    pub nmruns: u32,
    pub heap: *mut u32,
    pub heap_n: u32,
    pub heap_pop_pending: bool,
    pub heap_top_run: u32,
    pub emitted: u64,

    pub rand_file: *mut HostBufFile,
    pub rpos: BsRandPos,
    pub rmark: BsRandPos,

    pub out_buf: *mut u8,
    pub out_cap: u32,
    pub first_key: BsFirstKey,
}
