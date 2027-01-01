use sift_abi::SIFT_RS_BLCKSZ;
use sift_alloc::{BudgetClass, MemPressure};
use sift_host::{Host, RelHandle, SiftError, TrackerHandle};

/// How far back a byte is likely to have an equal one.
const PERIOD: usize = 32;

/// A host that packs runs of bytes equal to those before them.
#[derive(Copy, Clone, Debug)]
pub struct PackingHost;

fn unused<T>() -> Result<T, SiftError> {
    Err(SiftError::unsupported("this host only packs bytes", "Run the test against a server."))
}

impl Host for PackingHost {
    fn interrupt_pending(&self) -> bool {
        false
    }
    fn check_interrupts_slow(&self) -> Result<(), SiftError> {
        Ok(())
    }
    fn mem_pressure(&self, _: Option<TrackerHandle>, _: bool) -> MemPressure {
        MemPressure::from_u8(0)
    }
    fn mem_budget_bytes(&self, _: BudgetClass, _: i32, _: i32) -> usize {
        usize::MAX
    }
    fn pin_heap(&self) {}
    fn read_page(&self, _: RelHandle, _: u32, _: &mut [u8; SIFT_RS_BLCKSZ]) -> Result<(), SiftError> {
        unused()
    }
    fn hash_bytes_ext(&self, _: &[u8], seed: u64) -> u64 {
        seed
    }
    fn hash_u32_ext(&self, _: u32, seed: u64) -> u64 {
        seed
    }

    fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
        let differs = |at: usize| src[at] ^ if at < PERIOD { 0 } else { src[at - PERIOD] };
        let (mut at, mut end) = (0, 0);
        while at < src.len() {
            let run = (at..src.len()).take(255).take_while(|&at| differs(at) == 0).count();
            let packed = if run > 0 { [0, run as u8] } else { [1, differs(at)] };
            let Some(to) = dst.get_mut(end..end + 2) else {
                return Ok(0);
            };
            to.copy_from_slice(&packed);
            (at, end) = (at + run.max(1), end + 2);
        }
        Ok(end)
    }
    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        let mut at = 0;
        for packed in src.chunks_exact(2) {
            let (count, differs) = if packed[0] == 0 { (packed[1] as usize, 0) } else { (1, packed[1]) };
            for _ in 0..count {
                dst[at] = differs ^ if at < PERIOD { 0 } else { dst[at - PERIOD] };
                at += 1;
            }
        }
        Ok(())
    }
    fn zstd_compress(&self, _: &[u8], _: i32, _: &mut [u8]) -> Result<usize, SiftError> {
        unused()
    }
    fn zstd_decompress(&self, _: &[u8], _: &mut [u8]) -> Result<(), SiftError> {
        unused()
    }
    fn log(&self, _: u8, _: &str) {}
}
