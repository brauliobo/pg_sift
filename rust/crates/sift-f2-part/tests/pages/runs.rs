use sift_f2_part::Codecs;
use sift_host::SiftError;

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
