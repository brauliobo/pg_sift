use super::rel_handle;
use crate::c::CAbiHost;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::meta::MetaPage;
use sift_f2_manifest::scopedir::scope_dir_has_blocks_from;
use sift_host::BlockNo;
pub unsafe fn sift_rs_scopedir_from(rel: &HostRel, lo: u32, out: &mut bool, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let _f = || {
            let rel_h = rel_handle(rel);
            let meta = MetaPage::read(&CAbiHost, rel_h, None, false)?;
            let has_high = scope_dir_has_blocks_from(&CAbiHost, rel_h, &meta.data, BlockNo::new(lo))?;
            *out = has_high;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
