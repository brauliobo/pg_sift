use crate::c::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SEEK_SET;

const GB_WINDOW_BYTES: usize = 64 * 1024;
const GB_WINDOW_BITS: u64 = (GB_WINDOW_BYTES as u64) * 8;

#[derive(Debug)]
pub struct RsGjBits {
    file: *mut HostBufFile,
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
        let off = (self.cur * GB_WINDOW_BYTES as u64) as i64;
        crate::guard::call_host(|eb| unsafe {
            sift_host_buffile_seek(self.file, 0, off, SEEK_SET, eb)
        })?;
        crate::guard::call_host(|eb| unsafe {
            sift_host_buffile_write(self.file, self.window.as_ptr(), GB_WINDOW_BYTES, eb)
        })?;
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
            let off = (w * GB_WINDOW_BYTES as u64) as i64;
            crate::guard::call_host(|eb| unsafe {
                sift_host_buffile_seek(self.file, 0, off, SEEK_SET, eb)
            })?;
            crate::guard::call_host(|eb| unsafe {
                sift_host_buffile_read_exact(
                    self.file,
                    self.window.as_mut_ptr(),
                    GB_WINDOW_BYTES,
                    eb,
                )
            })?;
        } else {
            self.window.fill(0);
        }
        Ok(())
    }
}

pub unsafe fn sift_rs_gj_bits_open(out: &mut *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let mut file = ptr::null_mut();
        let st = sift_host_buffile_create_temp(false, &mut file, err);
        if !st.is_ok() {
            return st;
        }
        let b = Box::new(RsGjBits {
            file,
            window: vec![0u8; GB_WINDOW_BYTES],
            cur: 0,
            nflushed: 0,
            dirty: false,
        });
        *out = Box::into_raw(b).cast();
        SiftStatus::Ok
    }
}

pub unsafe fn sift_rs_gj_bits_get(
    b: *mut c_void,
    ord: u64,
    val_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let gb = &mut *b.cast::<RsGjBits>();
        crate::common::status(
            gb.select_window(ord).map(|()| {
                let idx = ((ord % GB_WINDOW_BITS) >> 3) as usize;
                *val_out = ((gb.window[idx] >> (ord & 7)) & 1) != 0;
            }),
            err,
        )
    }
}

pub unsafe fn sift_rs_gj_bits_set(b: *mut c_void, ord: u64, err: &mut SiftErrBuf) -> SiftStatus {
    let gb = unsafe { &mut *b.cast::<RsGjBits>() };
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

pub unsafe fn sift_rs_gj_bits_close(b: *mut c_void) {
    unsafe {
        let Some(gb) = sift_pg_base::guard::take_raw_box(b.cast::<RsGjBits>()) else {
            return;
        };
        if !gb.file.is_null() {
            sift_host_buffile_close(gb.file);
        }
    }
}

pub unsafe extern "C" fn sift_rs_gj_bits_drop_mem(b: *mut RsGjBits) {
    unsafe { sift_pg_base::guard::drop_raw_box(b) };
}
