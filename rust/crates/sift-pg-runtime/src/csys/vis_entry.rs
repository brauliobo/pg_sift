use crate::crt::pg_rs_call;
use crate::csys::vis::{
    CSiftVis, SiftTidTestFn, SiftVisNextFn, sift_rs_vis_begin, sift_rs_vis_blocks_allvisible,
    sift_rs_vis_count, sift_rs_vis_fetch, sift_rs_vis_filter_mask, sift_rs_vis_filter_page,
    sift_rs_vis_sb_mask, sift_rs_vis_stream_begin,
};
use core::ffi::{c_int, c_void};
use core::ptr;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_count(
    heap: *mut sift_abi::HostRel,
    nblocks: u32,
    visible: *mut u32,
    clean: *mut u32,
) {
    unsafe {
        pg_rs_call(heap, |eb| {
            sift_rs_vis_count(heap, nblocks, visible, clean, eb)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_begin(
    v: *mut CSiftVis,
    heap: *mut sift_abi::HostRel,
    snapshot: *mut sift_abi::HostSnap,
    index: *mut sift_abi::HostRel,
    dir_version: u32,
) {
    unsafe {
        pg_rs_call(heap, |eb| {
            sift_rs_vis_begin(v, heap, snapshot, index, dir_version, eb)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_sb_mask(v: *mut CSiftVis, sb: u32, pagemask: *mut u64) {
    unsafe {
        let heap = (*v).heap;
        pg_rs_call(heap, |eb| sift_rs_vis_sb_mask(v, sb, pagemask, eb));
    }
}
pub unsafe extern "C" fn sift_vis_blocks_allvisible(
    v: *mut CSiftVis,
    blocks: *const u32,
    n: u32,
    bits: *mut u64,
) {
    unsafe {
        let heap = (*v).heap;
        pg_rs_call(heap, |eb| {
            sift_rs_vis_blocks_allvisible(v, blocks, n, bits, eb)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_filter_mask(
    blk: u32,
    offmask: *mut u64,
    test: SiftTidTestFn,
    arg: *mut c_void,
) -> c_int {
    let mut left: c_int = 0;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_vis_filter_mask(blk, offmask, test, arg, &mut left, eb)
        });
    }
    left
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_stream_begin(
    v: *mut CSiftVis,
    next: SiftVisNextFn,
    arg: *mut c_void,
    whole: bool,
) {
    unsafe {
        let heap = (*v).heap;
        pg_rs_call(heap, |eb| sift_rs_vis_stream_begin(v, next, arg, whole, eb));
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_filter_page(
    v: *mut CSiftVis,
    blk: u32,
    offmask: *mut u64,
) -> c_int {
    unsafe {
        let mut left: c_int = 0;
        let heap = (*v).heap;
        pg_rs_call(heap, |eb| {
            sift_rs_vis_filter_page(v, blk, offmask, &mut left, eb)
        });
        left
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_fetch(
    v: *mut CSiftVis,
    tid: *mut c_void,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    unsafe {
        let (mut ok, heap) = (false, (*v).heap);
        pg_rs_call(heap, |eb| sift_rs_vis_fetch(v, tid, slot, &mut ok, eb));
        ok
    }
}
