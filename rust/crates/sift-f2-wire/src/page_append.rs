use sift_host::SiftError;

use crate::le;
use crate::page::{
    BLCKSZ, PageReader, PageWriter, SIFT_PAGE_CRC_FROM, SIFT_PAGE_CRC_OFF, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD,
    SIFT_PAGE_SPECIAL_OFFSET, SiftPageType, crc32c,
};

const PD_LOWER_OFF: usize = 12;

/// The identity of a page which an append starts.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PageInit {
    pub page_type: SiftPageType,
    pub generation: u64,
    pub part_id: u32,
}

/// Bytes to put at the end of a page, their room checked before the page changes.
///
/// Every check happens in [`PageAppend::new`]; [`PageAppend::apply`] cannot fail and allocates
/// nothing, so it may run inside a critical section.
#[derive(Debug)]
pub struct PageAppend<'p, 'd> {
    page: &'p mut [u8; BLCKSZ],
    init: Option<PageInit>,
    used: usize,
    data: &'d [u8],
}

impl<'p, 'd> PageAppend<'p, 'd> {
    /// Finds room for `data` after what the page holds, or after a header of `header` bytes when
    /// `init` starts the page anew. The page stays as it is.
    pub fn new(
        page: &'p mut [u8; BLCKSZ],
        init: Option<PageInit>,
        header: usize,
        data: &'d [u8],
    ) -> Result<Self, SiftError> {
        let used = match init {
            Some(_) => header,
            None => PageReader::open(page)?.used(),
        };
        if used < header.max(SIFT_PAGE_CRC_FROM) || used.saturating_add(data.len()) > SIFT_PAGE_PAYLOAD {
            return Err(SiftError::corrupt_index("no room for an append to a page").with_detail(format!(
                "The page holds {used} bytes, {header} of them its header, and the append {}.",
                data.len()
            )));
        }
        Ok(Self { page, init, used, data })
    }

    /// The bytes used before the append.
    #[inline]
    pub const fn used(&self) -> usize {
        self.used
    }

    /// Starts the page if it is new, adds the data, lets `count` bring the header of the payload up
    /// to date, and seals the page.
    #[inline]
    pub fn apply(self, count: impl FnOnce(&mut [u8])) {
        if let Some(init) = self.init {
            PageWriter::init(self.page, init.page_type, init.generation, init.part_id);
        }
        let from = SIFT_PAGE_DATA_OFFSET + self.used;
        let end = from + self.data.len();
        self.page[from..end].copy_from_slice(self.data);
        count(&mut self.page[SIFT_PAGE_DATA_OFFSET..end]);
        le::put_u16_at(self.page, PD_LOWER_OFF, end as u16);
        let crc = crc32c(&self.page[SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_FROM..end]);
        le::put_u32_at(self.page, SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_OFF, crc);
    }
}

const _: () = assert!(SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_PAYLOAD == SIFT_PAGE_SPECIAL_OFFSET);
