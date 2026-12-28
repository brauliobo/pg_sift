use crate::f2::storage::l0::rowbuf::CCell;
use core::ffi::{c_int, c_void};
use sift_abi::{HostRel, SiftErrBuf};
#[derive(Debug)]
pub struct SiftR3PaFlushRowsTryArgs<'a0, 'a1, 'a2> {
    pub index: *mut HostRel,
    pub layout_ptr: *const c_void,
    pub source_ptr: *const c_void,
    pub rows: *mut c_void,
    pub writer_slot: &'a0 mut *mut c_void,
    pub part_gen_slot: &'a1 mut u64,
    pub budget: u64,
    pub new_rows_out: &'a2 mut *mut c_void,
}

#[derive(Debug)]
pub struct SiftR3PaWriteSetupTryArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub base_ptr: *const c_void,
    pub layout_ptr: *const c_void,
    pub part_ptr: *const sift_pg_col::host::types::CSiftPart,
    pub part_id: u32,
    pub build_ptr: *mut c_void,
    pub cursor_out: &'a0 mut *mut c_void,
    pub pred_out: &'a1 mut *mut c_void,
    pub source_out: &'a2 mut *mut c_void,
    pub want_out: &'a3 mut *mut bool,
    pub ncols_out: &'a4 mut c_int,
    pub kinds_out: &'a5 mut *const c_int,
    pub budget_out: &'a6 mut u64,
}

#[derive(Debug)]
pub struct SiftR3PaEvalRowTryArgs<'a0, 'a1, 'a2> {
    pub pred: *mut c_void,
    pub base: *const u8,
    pub spec_ptr: *const c_void,
    pub layout_ptr: *const c_void,
    pub build_ptr: *mut c_void,
    pub rb_ptr: *const c_void,
    pub row: c_int,
    pub pass_out: &'a0 mut bool,
    pub where_exc_out: &'a1 mut bool,
    pub tid_out: &'a2 mut u64,
    pub key_out: *mut u8,
    pub cells_out: *mut CCell,
}

#[derive(Debug)]
pub struct SiftR3PaWriteFinishTryArgs {
    pub build_ptr: *mut c_void,
    pub part_ptr: *const sift_pg_col::host::types::CSiftPart,
    pub source_ptr: *const c_void,
    pub part_writer: *mut c_void,
    pub part_gen: u64,
    pub part_id: u32,
    pub where_exc: bool,
    pub pred: *mut c_void,
    pub want: *mut bool,
}

#[derive(Debug)]
pub struct SiftR3ProjCursorInitPgTryArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub rel: *mut HostRel,
    pub d: *const c_void,
    pub part_id: u32,
    pub read_in: *mut c_void,
    pub read_out: &'a0 mut *mut c_void,
    pub owned_out: &'a1 mut *mut sift_abi::HostMemCtx,
    pub gcx_out: &'a2 mut *mut sift_abi::HostMemCtx,
    pub io_out: &'a3 mut *mut c_void,
    pub ng_out: &'a4 mut u32,
}

#[derive(Debug)]
pub struct SiftR3ProjSeekTryArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub read_ptr: *mut c_void,
    pub ks: *const c_void,
    pub plan: *const sift_abi::handles::Plan,
    pub spans_out: &'a0 mut *mut [u32; 2],
    pub nspans_out: &'a1 mut c_int,
    pub ng_out: &'a2 mut u32,
    pub found_out: &'a3 mut bool,
    pub err: &'a4 mut SiftErrBuf,
}

#[derive(Debug)]
pub struct SiftR3ProjLoadWholeTryArgs<'a0, 'a1, 'a2> {
    pub gcx: *mut sift_abi::HostMemCtx,
    pub io_ptr: *mut c_void,
    pub spec_ptr: *const c_void,
    pub remap: *const c_void,
    pub want: *const bool,
    pub keyed: bool,
    pub key_lo: i64,
    pub key_hi: i64,
    pub gn: u16,
    pub rb_out: &'a0 mut *mut c_void,
    pub r0_out: &'a1 mut c_int,
    pub n_out: &'a2 mut c_int,
}

#[derive(Debug)]
pub struct SiftR3ProjLoadWindowTryArgs<'a0, 'a1, 'a2> {
    pub gcx: *mut sift_abi::HostMemCtx,
    pub io_ptr: *mut c_void,
    pub spec_ptr: *const c_void,
    pub remap: *const c_void,
    pub want: *const bool,
    pub lo: u16,
    pub hi: u16,
    pub gn: u16,
    pub use_point: bool,
    pub rb_out: &'a0 mut *mut c_void,
    pub n_out: &'a1 mut c_int,
    pub err: &'a2 mut SiftErrBuf,
}
