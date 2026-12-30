use sift_f2_part::Codecs;
use sift_f2_wire::page::{PageWriter, SiftPageType};
use sift_host::{BlockNo, SiftError};
use sift_page::{MemPages, PageAt, PageBytes, PageSink, PageSource, PinnedPage};

pub const GEN: u64 = 77;
pub const PART: u32 = 9;

/// Run-length coding under the name of LZ4; ZSTD is not built in.
#[derive(Debug)]
pub struct Runs;

impl Codecs for Runs {
    fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
        let runs = src.chunk_by(|a, b| a == b).flat_map(|run| run.chunks(255));
        let coded: Vec<u8> = runs.flat_map(|run| [run.len() as u8, run[0]]).collect();
        let room = dst.get_mut(..coded.len());
        room.ok_or_else(|| SiftError::invalid("no room"))?.copy_from_slice(&coded);
        Ok(coded.len())
    }

    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        let runs = src.as_chunks::<2>().0.iter();
        let raw: Vec<u8> = runs.flat_map(|&[n, byte]| vec![byte; usize::from(n)]).collect();
        if raw.len() != dst.len() {
            return Err(SiftError::corrupt_index("wrong length"));
        }
        dst.copy_from_slice(&raw);
        Ok(())
    }

    fn zstd_compress(&self, _: &[u8], _: i32, _: &mut [u8]) -> Result<usize, SiftError> {
        Err(SiftError::unsupported("no zstd", "Use LZ4."))
    }

    fn zstd_decompress(&self, _: &[u8], _: &mut [u8]) -> Result<(), SiftError> {
        Err(SiftError::unsupported("no zstd", "Use LZ4."))
    }
}

pub fn noise(len: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_u32;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as u8
    };
    (0..len).map(|_| next()).collect()
}

pub fn text(error: &SiftError) -> String {
    format!("{error:?}")
}

pub fn page_bytes(pages: &MemPages, block: u32) -> Result<Box<PageBytes>, SiftError> {
    Ok(Box::new(*pages.pin(PageAt::main(block))?.read()?))
}

pub fn put_page(pages: &MemPages, block: u32, page: Box<PageBytes>) -> Result<(), SiftError> {
    pages.clone().write(BlockNo::new(block), page)
}

/// Flips one byte of a page and leaves its checksum as it was.
pub fn damage(pages: &MemPages, block: u32, at: usize) -> Result<(), SiftError> {
    let mut page = page_bytes(pages, block)?;
    page[at] ^= 0x55;
    put_page(pages, block, page)
}

/// Writes a sealed page with this content.
pub fn put_payload(
    pages: &MemPages,
    block: u32,
    kind: SiftPageType,
    (generation, part): (u64, u32),
    payload: &[u8],
) -> Result<(), SiftError> {
    let mut page = pages.clone().new_page()?;
    let mut writer = PageWriter::init(&mut page, kind, generation, part);
    writer.write_payload_at(0, payload)?;
    writer.seal()?;
    put_page(pages, block, page)
}
