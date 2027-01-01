use core::ffi::{c_int, c_void};
use sift_pg_base::zero::FromZeros;

pub mod cuts_api;
mod cuts_shrink;
pub mod entry;
mod io;
mod merge_docs;
mod merge_terms;
mod reader;
mod spool;
pub use spool::{RunFiles, RunSpool};
pub mod segs_api;
pub(super) use crate::consts::{MAX_MERGE_FANIN, SIFT_ATTR_MAXCOLS, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES};

pub(crate) use io::io_put_rs;
#[cfg(feature = "host-pg")]
pub(crate) use io::{io_put_attrs_rs, io_varint_rs};
pub use io::{sift_merge_fanin, sift_rs_r3_io_init_write, sift_runs_reader_mem};
pub(crate) use merge_terms::{sift_rs_r3_runs_merge_readers, sift_rs_r3_runs_merge_terms};
#[cfg(feature = "host-pg")]
pub(crate) use reader::run_sample_rs;
pub use reader::{sift_rs_r3_run_finish, sift_rs_r3_runs_open_readers};
pub(super) const BATCH: usize = 1024;
pub(super) const IO_BUF: usize = 65536;
pub(super) const RUN_LZ4_MAGIC: u32 = 0x5352_5A31;
/// C-ABI mirror of `SiftSpoolRef`.
pub use sift_pg_base::abi::engine::CSiftSpoolRef;
#[derive(Debug)]
pub struct CSiftRun {
    pub(crate) spool: Option<RunSpool>,
    pub files: RunFiles,
    pub storage: CSiftSpoolRef,
    pub resident_limit: usize,
    pub ndocs: u64,
    pub maxdf: u64,
    pub maxblob: u64,
    pub dict: u64,
    pub sum_dl: u64,
    pub trailer: u64,
    pub level: c_int,
    pub worker: c_int,
    pub id: c_int,
    pub nfields: c_int,
    pub sum_fdl: [u64; SIFT_MAX_FIELDS],
}
pub type CRunIO = RunIo<RunSpool>;
pub(super) type InputIo<'a> = RunIo<&'a RunSpool>;
#[derive(Debug)]
#[repr(C)]
pub struct RunIo<S> {
    pub(super) spool: Option<S>,
    pub buf: *mut u8,
    pub cbuf: *mut u8,
    pub cap: c_int,
    pub pos: c_int,
    pub len: c_int,
    pub lz4: bool,
    pub off: u64,
    pub phys_off: u64,
    pub slice_end: u64,
    pub(super) samples: Option<RunSpool>,
    pub nsmp: u32,
    pub smp_at: u64,
}
sift_pg_base::from_zeros!(CRunIO);
impl Default for CRunIO {
    fn default() -> Self {
        Self::new_zeroed()
    }
}
#[derive(Debug)]
#[repr(C)]
pub struct CRunReader<'a> {
    pub(super) io: InputIo<'a>,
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
    pub pos_value: u64,
    pub pos_left: u64,
    pub pos_shift: c_int,
    pub pos_header: bool,
    pub pos_count: bool,
    pub(super) sc: Option<&'a mut crate::livestream::CSiftSegCursor<'a>>,
    pub klo: u64,
    pub khi: u64,
}
/// C-ABI mirror of `RunHome` in `src/bm25/runs.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRunHome {
    pub fileset: *mut sift_pg_base::sys::pg::FileSet,
    pub arena: *mut c_void,
    pub worker: c_int,
    pub nfiles: c_int,
    pub resident_budget: usize,
    pub resident_used: usize,
    pub merge_done: u64,
    pub merge_total: u64,
    pub progress: Option<unsafe extern "C" fn(u64, u64)>,
}
sift_pg_base::from_zeros!(CRunHome);
pub(crate) enum MergeOutput<'a, 'cx> {
    Segment(&'a mut crate::writer::CSiftSegmentWriter<'cx>),
    Run { run: &'a mut CSiftRun, home: &'a CRunHome, io: &'a mut CRunIO, prev: u64 },
}
pub(super) use crate::dispatch::eval::{
    runs_limit_resident, runs_report_progress, runs_test_fanin, runs_test_merge_term, runs_test_sample_bytes,
    runs_visit_finish,
};
pub use sift_bm25::seg_read_plan::CTermCut as CSiftTermCut;
