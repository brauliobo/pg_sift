pub use sift_abi::format::{SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_INLINE_STREAM};
pub mod api;
pub mod dyn_part;
pub mod format;
pub mod format_abi;
pub mod read;
pub mod wide;
pub mod wide_write;
pub use crate::f2::consts::{SEC_WIDE_STREAMS, SIFT_WIDE_BLOCK_SIZE};
pub use crate::f2::consts::{SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED};
pub use crate::f2::storage::abi::base::CSecDirEntry;
pub use crate::f2::storage::abi::consts::SIFT_IOS_MAINT_SEQ;
pub use crate::f2::storage::abi::consts::{SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_NO_CRC};
use crate::f2::storage::part::sec_comp::CSecBlockDir;
use core::cell::Cell;
use core::ffi::c_void;
pub use format::*;
pub use sift_f2_part::wide_abi_types::*;
pub use sift_pg_col::host::types::{CBlockReq, CCopySlice};
pub use wide::*;
pub use wide_write::*;
/// What a part keeps of one section: all its bytes, or the directory of its blocks.
#[derive(Debug)]
pub(crate) struct SecDecoded {
    data: Cell<*const u8>,
    len: Cell<usize>,
    blk_dir: Cell<*const CSecBlockDir>,
}
const _: () = assert!(core::mem::size_of::<CSecDirEntry>() == 24);
const _: () = assert!(core::mem::size_of::<CBlockReq>() == 16);
const _: () = assert!(core::mem::size_of::<CCopySlice>() == 8);
const _: () = assert!(core::mem::size_of::<CWideMeta>() == 80);
const _: () = assert!(core::mem::size_of::<CWideIdxHdr>() == 32);
const _: () = assert!(core::mem::size_of::<CWideStreamLoc>() == 16);
const _: () = assert!(core::mem::size_of::<CWideStreamHdr>() == 40);
const _: () = assert!(core::mem::size_of::<CWideBlockDesc>() == 24);
const _: () = assert!(core::mem::size_of::<CWideNonGranSeg>() == 24);
const _: () = assert!(core::mem::size_of::<CWideGranIdx>() == 32);
const _: () = assert!(core::mem::size_of::<CWideChunkLoc>() == 24);
pub(crate) use crate::f2::storage::granule::part::part_ncols;
pub use crate::f2::storage::root::stor::{
    sift_r3_wide_colz_require_try, sift_r3_wide_note_disk, sift_r3_wide_note_stream,
};
sift_pg_base::ptr_field_accessors! { val;
    pub(crate) fn part_wide(p: *const sift_pg_col::host::types::CSiftPart) -> *mut c_void = @184;
}

fn store_part<'a>(
    part: sift_pg_col::host::types::CSiftPart,
) -> Result<sift_pg_base::pg::PgBox<'a, sift_pg_col::host::types::CSiftPart>, sift_host::SiftError> {
    use sift_pg_base::pg::{McxtOps as _, McxtRef, xact};
    let cx = unsafe { McxtRef::from_raw(xact::current_context()) };
    cx.boxed(part)
}
