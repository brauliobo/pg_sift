use crate::manifest::{CSiftExtent, CSiftFsmSlabTableHdr, CSiftTailCoarse, page_mut, page_ref};
use core::{ptr, slice};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_fsm::coalesce::{coalesce_extents, cut_into_classes, release_guard_check_batch};
use sift_f2_fsm::pages::{FsmListPage, FsmRootPage};
use sift_f2_fsm::quarantine::{TailCoarse, quarantine_note, summarize_queue_extents, tail_enough};
use sift_f2_fsm::slab::{slab_init, slab_used_count};
use sift_f2_fsm::wire::{
    INVALID_FULL_XID, SIFT_FSM_PAGE_DIRECTORY, SiftFsmExtent, SiftFsmRootV2, SiftFsmSlab,
    SiftQueueDirectory, class_floor,
};
use sift_host::{BlockNo, ExtentRange, SiftError};
pub fn sift_fsm_class_floor(nblocks: u64) -> i32 {
    class_floor(nblocks.max(1)) as i32
}
pub unsafe extern "C" fn sift_fsm_build_root(page: *mut u8, slab_start: u32) {
    if let Ok(buf) = unsafe { page_mut(page, "sift_fsm_build_root") } {
        let root = FsmRootPage::build_initial(BlockNo::new(slab_start));
        let _ = root.encode_into(buf, true);
    }
}
pub(crate) unsafe extern "C" fn sift_fsm_list_page_ok(page: *const u8, size_class: u16) -> bool {
    let Ok(buf) = (unsafe { page_ref(page, "sift_fsm_list_page_ok") }) else {
        return false;
    };
    FsmListPage::decode(buf, size_class).is_ok()
}
pub unsafe fn sift_fsm_slab_insert(
    t: *mut CSiftFsmSlabTableHdr,
    start: u32,
    nblocks: u32,
) -> *mut SiftFsmSlab {
    if t.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let n = (*t).nslabs as usize;
        let base = t.add(1).cast::<SiftFsmSlab>();
        let mut at = n;
        while at > 1 && (*base.add(at - 1)).start > start {
            at -= 1;
        }
        if n > at {
            ptr::copy(base.add(at), base.add(at + 1), n - at);
        }
        let Ok(init) = slab_init(BlockNo::new(start), nblocks) else {
            return ptr::null_mut();
        };
        *base.add(at) = init;
        (*t).nslabs = (n + 1) as u32;
        base.add(at)
    }
}
pub unsafe fn sift_fsm_slab_used(s: *const SiftFsmSlab) -> u32 {
    match unsafe { s.as_ref() } {
        Some(slab) => slab_used_count(slab),
        None => 0,
    }
}
pub unsafe fn sift_fsm_quarantine_note(v2: *mut SiftFsmRootV2, xid: u64) {
    if let Some(root_v2) = unsafe { v2.as_mut() } {
        quarantine_note(root_v2, xid);
    }
}
pub(crate) unsafe fn sift_fsm_queue_summarize(p: *mut u8) {
    if p.is_null() {
        return;
    }
    unsafe {
        let flags = ptr::read_unaligned(p.add(4).cast::<u16>());
        let nentries = ptr::read_unaligned(p.add(12).cast::<u32>()) as usize;
        let ext_base = p.add(24).cast::<SiftFsmExtent>();
        let exts = slice::from_raw_parts(ext_base, nentries);
        let (pad, min_xid) = summarize_queue_extents(exts);
        ptr::write_unaligned(p.add(20).cast::<u32>(), pad);
        if (flags & SIFT_FSM_PAGE_DIRECTORY) != 0 {
            let dir_ptr = ext_base.add(nentries).cast::<SiftQueueDirectory>();
            ptr::write_unaligned(dir_ptr.cast::<u64>(), min_xid);
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_fsm_tail_enough(blocks: u64, total: u32, relocated: bool) -> bool {
    tail_enough(blocks, total, relocated)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_tail_coarse_eligible(
    coarse: *const CSiftTailCoarse,
    hw: u32,
    relocated: bool,
) -> bool {
    let Some(c) = (unsafe { coarse.as_ref() }) else {
        return false;
    };
    let tc = TailCoarse {
        reusable: c.reusable,
        quarantine: c.quarantine,
        meta_free: c.meta_free,
        struct_pending: c.struct_pending,
        beyond_hw: c.beyond_hw,
        total: c.total,
    };
    tc.eligible(hw, relocated)
}
pub unsafe fn sift_rs_fsm_release_guard_check_batch(
    ext: *const CSiftExtent,
    n: i32,
) -> Result<(), sift_host::SiftError> {
    if n <= 0 {
        return Ok(());
    }
    if ext.is_null() {
        return Err(SiftError::InvalidParam {
            msg: "sift_rs_fsm_release_guard_check_batch: ext pointer must not be null".to_owned(),
        });
    }
    let slice = unsafe { slice::from_raw_parts(ext, n as usize) };
    let mut ranges = Vec::with_capacity(slice.len());
    for e in slice {
        if e.nblocks == 0 {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "A release of {} blocks at block {} is not a range of blocks that can be freed.",
                    e.nblocks, e.start
                ),
                detail: String::new(),
            });
        }
        let r = ExtentRange::new(BlockNo::new(e.start), e.nblocks).map_err(|_| {
                SiftError::CorruptIndex {
                    msg: format!(
                        "A release of {} blocks at block {} is not a range of blocks that can be freed.",
                        e.nblocks, e.start
                    ),
                    detail: String::new(),
                }
            })?;
        ranges.push(r);
    }
    release_guard_check_batch(&ranges)
}
pub unsafe extern "C" fn sift_rs_fsm_coalesce_and_cut(
    in_ext: *const SiftFsmExtent,
    n: usize,
    out_ext: *mut SiftFsmExtent,
    out_cap: usize,
    out_n: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if out_n.is_null() {
                return Err(SiftError::InvalidParam {
                    msg: "sift_rs_fsm_coalesce_and_cut: out_n must not be null".to_owned(),
                });
            }
            if n == 0 {
                *out_n = 0;
                return Ok(());
            }
            if in_ext.is_null() {
                return Err(SiftError::InvalidParam {
                    msg: "sift_rs_fsm_coalesce_and_cut: in_ext must not be null".to_owned(),
                });
            }
            let src = slice::from_raw_parts(in_ext, n);
            let mut ranges = Vec::with_capacity(n);
            for e in src {
                if e.nblocks > 0 {
                    ranges.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
                }
            }
            let runs = coalesce_extents(ranges)?;
            let mut pieces: Vec<SiftFsmExtent> = Vec::new();
            for run in runs {
                for (cls, blk) in cut_into_classes(run) {
                    pieces.push(SiftFsmExtent {
                        start: blk.start.as_u32(),
                        nblocks: 1u32 << cls,
                        fence: INVALID_FULL_XID,
                    });
                }
            }
            *out_n = pieces.len();
            if pieces.len() > out_cap {
                return Err(SiftError::Range {
                    msg: format!(
                        "coalesced piece count {} exceeds output capacity {}",
                        pieces.len(),
                        out_cap
                    ),
                });
            }
            if !pieces.is_empty() {
                if out_ext.is_null() {
                    return Err(SiftError::InvalidParam {
                        msg: "sift_rs_fsm_coalesce_and_cut: out_ext must not be null".to_owned(),
                    });
                }
                sift_pg_base::guard::write_slice(out_ext, pieces.as_ref());
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
