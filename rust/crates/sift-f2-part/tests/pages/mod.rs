use sift_host::{BlockNo, SiftError};
use sift_page::{MemPages, PageAt, PageBytes, PageSink, PageSource, PinnedPage};

pub fn page_bytes(pages: &MemPages, block: u32) -> Result<Box<PageBytes>, SiftError> {
    Ok(Box::new(*pages.pin(PageAt::main(block))?.read()?))
}

pub fn put_page(pages: &MemPages, block: u32, page: Box<PageBytes>) -> Result<(), SiftError> {
    pages.clone().write(BlockNo::new(block), page)
}
