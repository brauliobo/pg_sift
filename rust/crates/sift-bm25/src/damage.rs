//! What is wrong with a stored index. Each text is here once, for all readers.

use core::ffi::CStr;

pub const SUPERBLOCK_COUNT: &CStr = c"DOCMAP lists an invalid number of SBs.";
pub const NO_ATTRIBUTE_TRAILER: &CStr = c"DOCMAP has no INCLUDE trailer.";
pub const NO_FIELD_TRAILER: &CStr = c"DOCMAP has no field length trailer.";
pub const FIELD_TRAILER: &CStr = c"DOCMAP field length trailer is invalid.";
pub const ATTRIBUTE_COLUMNS: &CStr = c"DOCMAP lists invalid INCLUDE columns.";
pub const LONG_TRAILER: &CStr = c"DOCMAP trailer exceeds section length.";
pub const RECORDS_END: &CStr = c"DOCMAP INCLUDE records end offset is invalid.";
pub const FIELD_DIRECTORY: &CStr = c"DOCMAP field length directory offset is invalid.";
pub const LIVE_ROWS_HEADER: &CStr = c"Live rows region header is inconsistent.";
pub const LIVE_ROWS_LENGTH: &CStr = c"Live rows region has invalid length.";
pub const FIELD_SUMS: &CStr = c"The liveness field sums do not match segment format.";
pub const SECTIONS: &CStr = c"Sections do not tile the stream.";
pub const GROUP_ORDER: &CStr = c"postings of a group are not in page order";

pub(crate) const LIST_BLOCK_OVERRUNS_THE_BLOB: &str = "LIST block overruns the blob";
pub(crate) const LIST_BLOCK_HEADER_IS_OUT_OF_BOUNDS: &str = "LIST block header is out of bounds";
pub(crate) const LIST_BLOCK_POSTINGS_ARE_NOT_STRICTLY_INCREASING: &str =
    "LIST block postings are not strictly increasing";
pub(crate) const GROUPED_ARRAY_ENTRY_LIES_OUTSIDE_ITS_PAGE_BITMAP: &str =
    "GROUPED array entry lies outside its page bitmap";
pub(crate) const GROUPED_GROUP_EXTENTS_ARE_OUT_OF_ORDER: &str = "GROUPED group extents are out of order";
pub(crate) const GROUPED_ARRAY_GROUP_HAS_THE_WRONG_SIZE: &str = "GROUPED array group has the wrong size";
pub(crate) const GROUPED_BITMAP_GROUP_IS_SHORTER_THAN_ITS_PAGE_MASK: &str =
    "GROUPED bitmap group is shorter than its page mask";
pub(crate) const GROUPED_BITMAP_GROUP_DOES_NOT_MATCH_ITS_PAGE_MASK: &str =
    "GROUPED bitmap group does not match its page mask";
pub(crate) const GROUPED_PACKED_GROUP_HAS_THE_WRONG_SIZE: &str = "GROUPED packed group has the wrong size";
pub(crate) const GROUPED_PACKED_GROUP_DOES_NOT_MATCH_ITS_PAGE_MASK: &str =
    "GROUPED packed group does not match its page mask";
