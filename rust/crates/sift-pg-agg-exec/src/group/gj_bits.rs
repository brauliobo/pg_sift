use sift_host::SiftError;
use sift_pg_base::pg::{SpillFile, SpillPos};

const GB_WINDOW_BYTES: usize = 64 * 1024;
const GB_WINDOW_BITS: u64 = (GB_WINDOW_BYTES as u64) * 8;

#[derive(Debug)]
pub struct RsGjBits {
    file: SpillFile,
    window: Vec<u8>,
    cur: u64,
    nflushed: u64,
    dirty: bool,
}

impl RsGjBits {
    pub fn get(&mut self, ord: u64) -> Result<bool, SiftError> {
        self.select_window(ord)?;
        let idx = ((ord % GB_WINDOW_BITS) >> 3) as usize;
        Ok(self.window[idx] & (1 << (ord & 7)) != 0)
    }

    pub fn set(&mut self, ord: u64) -> Result<(), SiftError> {
        self.select_window(ord)?;
        let idx = ((ord % GB_WINDOW_BITS) >> 3) as usize;
        self.window[idx] |= 1 << (ord & 7);
        self.dirty = true;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        if !self.dirty {
            return Ok(());
        }
        self.file.seek(SpillPos::after(self.cur * GB_WINDOW_BYTES as u64))?;
        self.file.write(&self.window)?;
        self.nflushed = self.nflushed.max(self.cur + 1);
        self.dirty = false;
        Ok(())
    }

    fn select_window(&mut self, ord: u64) -> Result<(), SiftError> {
        let w = ord / GB_WINDOW_BITS;
        if w == self.cur {
            return Ok(());
        }
        self.flush()?;
        self.cur = w;
        if w < self.nflushed {
            self.file.seek(SpillPos::after(w * GB_WINDOW_BYTES as u64))?;
            self.file.read(&mut self.window)?;
        } else {
            self.window.fill(0);
        }
        Ok(())
    }
}

pub fn sift_rs_gj_bits_open() -> Result<Box<RsGjBits>, SiftError> {
    let file = SpillFile::for_query()?;
    Ok(Box::new(RsGjBits { file, window: vec![0u8; GB_WINDOW_BYTES], cur: 0, nflushed: 0, dirty: false }))
}
