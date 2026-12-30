pub use super::consts_shared::*;
use core::ffi::c_int;
pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub use sift_abi::pg::{
    ARRAY_SUBLINK, BLCKSZ, INVALID_BLOCK_NUMBER, INVALID_BUFFER, INVALID_OID, INVALID_XID, NAMEDATALEN,
    PG_MAX_ALLOC_SIZE, USECS_PER_DAY, USECS_PER_SEC, VARHDRSZ,
};
pub use sift_host::pg_consts::*;
pub const BUFFER_LOCK_UNLOCK: c_int = sift_abi::SIFT_BUF_LOCK_NONE as i32;
pub const BUFFER_LOCK_SHARE: c_int = sift_abi::SIFT_BUF_LOCK_SHARE as i32;
pub const BUFFER_LOCK_EXCLUSIVE: c_int = sift_abi::SIFT_BUF_LOCK_EXCLUSIVE as i32;
pub use super::engine::SUPERBLOCK_PAGES as SIFT_SB_PAGES;
pub const SIFT_PAGEMASK_WORDS: usize = SIFT_SB_PAGES.div_ceil(64);
