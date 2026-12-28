use crate::abi::consts::SIFT_META_FAILURES_MASK;
use crate::consts::{SIFT_BLCKSZ, SIFT_TBL_SEG_TOMB};
use crate::store::shims::sift_f1i_verify_run_try;
use crate::store::types::CSiftSegEntry;
use core::ffi::c_void;
use core::slice;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::wire::SiftSegKind;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1DirSummary {
    pub data_bytes: i64,
    pub l0_open: i32,
    pub l0_sealed: i32,
    pub l1_parts: i32,
    pub maint_failures: u32,
}
pub unsafe fn sift_rs_f1_inspect_dir_summary(
    segs: *const CSiftSegEntry,
    nsegs: i32,
    meta_flags: u32,
    is_table: bool,
    out: *mut CF1DirSummary,
) {
    unsafe {
        let mut sum = CF1DirSummary {
            maint_failures: if is_table {
                0
            } else {
                meta_flags & SIFT_META_FAILURES_MASK
            },
            ..CF1DirSummary::default()
        };
        if nsegs > 0 && !segs.is_null() {
            let slice = slice::from_raw_parts(segs, nsegs as usize);
            for e in slice {
                if is_table && (e.flags & SIFT_TBL_SEG_TOMB) != 0 {
                    continue;
                }
                if e.kind == SiftSegKind::Immutable as u8 {
                    sum.data_bytes += e.bytes as i64;
                    sum.l1_parts += 1;
                } else if e.kind == SiftSegKind::WbufSealed as u8 {
                    sum.l0_sealed += 1;
                } else if e.kind == SiftSegKind::WbufOpen as u8 {
                    sum.l0_open += 1;
                }
            }
        }
        *out = sum;
    }
}
pub fn sift_rs_f1_inspect_progress_total(segs: &[CSiftSegEntry], nsegs: i32, promote: bool) -> i64 {
    if nsegs <= 0 || segs.is_empty() {
        return 0;
    }
    let want = if promote {
        SiftSegKind::WbufSealed as u8
    } else {
        SiftSegKind::Immutable as u8
    };
    let slice = segs;
    slice.iter().filter(|e| e.kind == want).count() as i64
}
pub fn sift_rs_f1_inspect_status_bytes(
    relation_blocks: i64,
    free_blocks: i64,
    data_bytes: i64,
    size_out: &mut i64,
    meta_out: &mut i64,
    used_out: &mut i64,
) {
    let size = relation_blocks * (SIFT_BLCKSZ as i64);
    let free = free_blocks * (SIFT_BLCKSZ as i64);
    let meta = (size - data_bytes - free).max(0);
    let used = size - free;

    *size_out = size;
    *meta_out = meta;
    *used_out = used;
}
pub(crate) struct SiftRsF1VerifyRunArgs<'a0> {
    pub(crate) ck: *mut c_void,
    pub(crate) index: *mut HostRel,
    pub(crate) heapallindexed: bool,
    pub(crate) ops: *const c_void,
    pub(crate) ctx: *mut c_void,
    pub(crate) snap_p: *mut *mut c_void,
    pub(crate) seg_p: *mut *const CSiftSegEntry,
    pub(crate) cxt_out: *mut *mut c_void,
    pub(crate) snap_out: *mut *mut sift_abi::HostSnap,
    pub(crate) errctx: *mut c_void,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f1_verify_run(
    SiftRsF1VerifyRunArgs {
        ck,
        index,
        heapallindexed,
        ops,
        ctx,
        snap_p,
        seg_p,
        cxt_out,
        snap_out,
        errctx,
        err,
    }: SiftRsF1VerifyRunArgs<'_>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f1i_verify_run_try(crate::store::inspect_ops::F1iVerifyRunRsArgs {
                ck,
                index,
                heapallindexed,
                ops_ptr: ops.cast(),
                ctx,
                snap_p,
                seg_p,
                cxt_out,
                snap_out,
                errctx,
                err: eb,
            })
        })
    }
}
