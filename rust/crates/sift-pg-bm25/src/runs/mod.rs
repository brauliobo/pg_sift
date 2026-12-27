//! Portable Rust replacement for `src/bm25/runs/reader.c` and `src/bm25/runs/merge.c` (deleted).
//!
//! Handles buffered/LZ4-framed sorted run I/O, term sampling, run trailers,
//! streaming position decoding, and k-way document & term/posting merges across
//! PostgreSQL, SQLite, and MariaDB with zero `longjmp` across Rust frames.

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

mod api;
pub mod cuts_api;
mod cuts_shrink;
pub mod entry;
mod io;
mod merge_docs;
mod merge_terms;
mod reader;
pub mod segs_api;

pub use cuts_shrink::{
    sift_rs_r3_dump_docs, sift_rs_r3_dump_postings, sift_rs_r3_dump_term, sift_rs_r3_runs_cuts,
    sift_rs_r3_runs_seek_range, sift_rs_r3_runs_shrink,
};

pub(crate) use io::{batch_pos_limit, io_put_rs};
#[cfg(feature = "host-pg")]
pub(crate) use io::{io_put_attrs_rs, io_varint_rs};
pub use io::{
    sift_merge_fanin, sift_rs_r3_io_flush, sift_rs_r3_io_init_write, sift_rs_r3_io_refill,
    sift_rs_r3_io_seek_phys, sift_rs_r3_io_write, sift_runs_reader_mem,
};
pub use merge_docs::{sift_rs_r3_batch_flush, sift_rs_r3_batch_put, sift_rs_r3_runs_merge_docs};
pub use merge_terms::{sift_rs_r3_runs_merge_readers, sift_rs_r3_runs_merge_terms};
pub use reader::{
    sift_rs_r3_run_finish, sift_rs_r3_run_sample, sift_rs_r3_runs_open_readers,
    sift_rs_r3_runs_post_next, sift_rs_r3_runs_post_read, sift_rs_r3_runs_reader_next_doc,
    sift_rs_r3_runs_reader_next_term,
};

pub(super) use crate::consts::{
    MAX_MERGE_FANIN, SIFT_ATTR_MAXCOLS, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES,
};
pub(super) const BATCH: usize = 1024;
pub(super) const IO_BUF: usize = 65536;
pub(super) const RUN_LZ4_MAGIC: u32 = 0x5352_5A31;

/// C-ABI mirror of `SiftSpoolRef`.
pub use sift_pg_base::abi::engine::CSiftSpoolRef;

/// C-ABI mirror of `SiftRun` (header up to flexible array `sum_fdl`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRun {
    pub spool: *mut c_void,
    pub arena: *mut c_void,
    pub storage: CSiftSpoolRef,
    pub resident_limit: usize,
    pub ndocs: u64,
    pub maxdf: u64,
    pub maxblob: u64,
    pub dict: u64,
    pub sum_dl: u64,
    pub trailer: u64,
    pub level: c_int,
    pub fileset: *mut c_void,
    pub worker: c_int,
    pub id: c_int,
    pub nfields: c_int,
}

/// C-ABI mirror of `RunIO` in `src/bm25/runs_int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRunIO {
    pub spool: *mut c_void,
    pub buf: *mut u8,
    pub cbuf: *mut u8,
    pub cap: c_int,
    pub pos: c_int,
    pub len: c_int,
    pub lz4: bool,
    pub off: u64,
    pub phys_off: u64,
    pub slice_end: u64,
    pub samples: *mut c_void,
    pub nsmp: u32,
    pub smp_at: u64,
}

/// C-ABI mirror of `RunReader` in `src/bm25/runs/int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRunReader {
    pub io: CRunIO,
    pub idx: c_int,
    pub term: [u8; SIFT_MAX_TERM_BYTES],
    pub len: c_int,
    pub df: u64,
    pub haspos: bool,
    pub thaspos: bool,
    pub dleft: u64,
    pub dkey: u64,
    pub ddl: u16,
    pub nf: c_int,
    pub dfdl: [u16; SIFT_MAX_FIELDS],
    pub attr_layout: u16,
    pub attrs: [i64; SIFT_ATTR_MAXCOLS],
    pub nulls: u8,
    pub pleft: u64,
    pub pkey: u64,
    pub ptf: u8,
    pub pdl: u16,
    pub prec: *mut u8,
    pub prlen: u32,
    pub pos_value: u64,
    pub pos_left: u64,
    pub pos_shift: c_int,
    pub pos_header: bool,
    pub pos_count: bool,
    pub sc: *mut c_void,
    pub klo: u64,
    pub khi: u64,
}

#[derive(Copy, Clone, Debug)]
pub struct CBatch {
    pub pw: *mut c_void,
    pub run: *mut CRunIO,
    pub prev: u64,
    pub n: c_int,
    pub keys: [u64; BATCH],
    pub tf: [u8; BATCH],
    pub dl: [u16; BATCH],
    pub haspos: bool,
    pub termpos: u64,
    pub pos: *mut u8,
    pub poslen: usize,
    pub poscap: usize,
    pub pos_limit: usize,
    pub plen: [u32; BATCH],
}

/// C-ABI mirror of `RunHome` in `src/bm25/runs.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRunHome {
    pub fileset: *mut c_void,
    pub arena: *mut c_void,
    pub worker: c_int,
    pub nfiles: c_int,
    pub resident_budget: usize,
    pub resident_used: usize,
    pub merge_done: u64,
    pub merge_total: u64,
    pub progress: Option<unsafe extern "C" fn(u64, u64)>,
}

/// C-ABI mirror of `MergeOut` in `src/bm25/runs/int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMergeOut {
    pub sw: *mut c_void,
    pub budget: usize,
    pub run: *mut CSiftRun,
    pub io: CRunIO,
    pub prev: u64,
    pub home: *mut CRunHome,
}

/// C-ABI mirror of `SiftTermCut` in `src/bm25/runs.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTermCut {
    pub len: c_int,
    pub term: [u8; SIFT_MAX_TERM_BYTES],
}

pub(super) use crate::dispatch::eval::runs_limit_resident;
pub(super) use crate::dispatch::eval::runs_report_progress;
pub(super) use crate::dispatch::eval::runs_test_fanin;
pub(super) use crate::dispatch::eval::runs_test_merge_term;
pub(super) use crate::dispatch::eval::runs_test_sample_bytes;
pub(super) use crate::dispatch::eval::runs_visit_finish;
pub(super) use crate::dispatch::io::runs_spool_export;

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn runs_postw_add_source(
    pw: *mut c_void,
    key: u64,
    tf: u8,
    dl: u16,
    head: *const u8,
    head_len: usize,
    rd: *mut CRunReader,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust-to-Rust call.
    unsafe {
        crate::postw_api::postw_add_source_status(
            pw.cast(),
            key,
            tf,
            dl,
            head,
            head_len,
            Some(api::runs_post_read),
            rd.cast(),
            err,
        )
    }
}

pub(super) unsafe fn runs_segw_begin_term(
    sw: *mut c_void,
    term: *const u8,
    len: c_int,
    df: u64,
    out_pw: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust-to-Rust call.
    unsafe {
        let mut pw = core::ptr::null_mut();
        let st = crate::writer::sift_rs_r3_segw_begin_term(sw.cast(), term, len, &mut pw, err);
        if st == SiftStatus::Ok {
            crate::postw_api::sift_postw_expect(pw.cast(), df);
            *out_pw = pw;
        }
        st
    }
}

pub(super) unsafe fn runs_seg_cursor_term(
    sc: *mut c_void,
    out_term: *mut *const u8,
    out_len: *mut c_int,
    out_df: *mut u64,
    out_haspos: *mut bool,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust-to-Rust call.
    unsafe {
        let mut info = core::mem::MaybeUninit::<crate::SiftTermInfo>::zeroed().assume_init();
        let mut ok = false;
        let st = crate::livestream::sift_rs_r3_seg_cursor_term(
            sc.cast(),
            out_term,
            out_len,
            &mut info,
            &mut ok,
            err,
        );
        if st == SiftStatus::Ok {
            *out_ok = ok;
            if ok {
                *out_df = u64::from(info.df);
                *out_haspos = (info.flags & crate::seg_abi::SIFT_TERM_POS) != 0;
            }
        }
        st
    }
}
