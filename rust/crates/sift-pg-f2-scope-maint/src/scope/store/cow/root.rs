pub use crate::f2::scope::store::common::CScopeChunkExtent;

use core::mem::size_of;

pub(crate) use sift_f2_scope_store::hooks_exec2::root_crc;
const _: () = assert!(size_of::<CScopeChunkExtent>() == 24);

pub(crate) use crate::scope::store::cow::ext_rt::sift_f2b_hook_cow_part_blocks_run as sift_rs_f2b_scope_part_blocks;
pub(crate) use crate::scope::store::cow::ext_rt::sift_f2s_obj_limit;
pub(crate) use crate::scope::store::cow::ext_rt::{
    sift_f2b_hook_cow_extent_open_run as sift_rs_f2b_scope_extent_open,
    sift_f2b_hook_cow_extent_read_run as sift_rs_f2b_scope_extent_read,
    sift_f2b_hook_cow_write_root_hdr_run as sift_rs_f2b_write_root_header,
};
