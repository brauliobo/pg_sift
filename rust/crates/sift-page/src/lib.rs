#![forbid(unsafe_code)]

//! The one way to read and write pages: [`PageSource`] and [`PageSink`] move whole pages,
//! [`StreamReader`] and [`StreamWriter`] move bytes over a list of extents.

mod extents;
mod layout;
mod memory;
pub mod page;
mod read_ahead;
mod reader;
mod sink;
mod source;
mod writer;

pub use extents::{ExtentMap, MAX_BLOCK};
pub use layout::{PageId, init_page, payload, set_used};
pub use memory::{MemEdit, MemPage, MemPages};
pub use reader::{ByteSource, Lent, StreamReader, prefetch_ranges};
pub use sift_abi::ffi::CSiftExtent as Extent;
pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub use sift_host::BlockNo;
pub use sink::{EditSink, EditSlot, FreeBlocks, MAX_EDIT_PAGES, PageEdit, PageEditor, PageSink};
pub use source::{Fork, PageAt, PageBytes, PageSource, PinnedPage};
pub use writer::{ByteSink, StreamWriter};
