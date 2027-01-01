mod cursor;
mod match_iter;
pub(crate) use cursor::{rank_cursor, seg_cursor_rs};
pub use match_iter::{filter_page_mask, iter_filter_sb, sift_iter_end, sift_iter_ranges};
pub(crate) use match_iter::{iter_begin_rs, iter_next_rs};
#[cfg(feature = "host-pg")]
pub(crate) use match_iter::{iter_find_sb_rs, iter_start_at};
