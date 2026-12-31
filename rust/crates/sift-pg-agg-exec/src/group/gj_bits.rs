use sift_abi::{SiftErrBuf, SiftStatus};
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

pub unsafe fn sift_rs_gj_bits_get(b: *mut RsGjBits, ord: u64, val_out: *mut bool, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let gb = &mut *b;
        crate::common::status(
            gb.select_window(ord).map(|()| {
                let idx = ((ord % GB_WINDOW_BITS) >> 3) as usize;
                *val_out = ((gb.window[idx] >> (ord & 7)) & 1) != 0;
            }),
            err,
        )
    }
}

pub unsafe fn sift_rs_gj_bits_set(b: *mut RsGjBits, ord: u64, err: &mut SiftErrBuf) -> SiftStatus {
    let gb = unsafe { &mut *b };
    unsafe {
        crate::common::status(
            gb.select_window(ord).map(|()| {
                let idx = ((ord % GB_WINDOW_BITS) >> 3) as usize;
                gb.window[idx] |= 1u8 << (ord & 7);
                gb.dirty = true;
            }),
            err,
        )
    }
}

pub unsafe extern "C" fn sift_rs_gj_bits_drop(b: *mut RsGjBits) {
    unsafe { sift_pg_base::guard::drop_raw_box(b) };
}
