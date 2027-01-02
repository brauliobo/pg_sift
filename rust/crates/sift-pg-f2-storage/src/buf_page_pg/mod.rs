use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

pub(crate) mod build;
pub(crate) mod pin;
pub(crate) mod relops;
pub(crate) mod track;

pub(super) fn write_status(err: Option<&mut SiftErrBuf>, res: Result<(), SiftError>) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => {
            if let Some(buf) = err {
                e.write_text_to_buf(buf);
            }
            e.status()
        }
    }
}
