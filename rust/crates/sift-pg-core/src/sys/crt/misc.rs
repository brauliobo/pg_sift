use core::ffi::c_char;
pub use sift_host::adaptive_pipeline::{CAdaptOp, CAdaptivePipeline, SIFT_APIPE_MAX_OPS};

const SHRINK_BLOCK_NAMES: [&[u8]; 7] =
    [b"none\0", b"standby\0", b"lock\0", b"snapshot\0", b"tail_pinned\0", b"meta_slab_pinned\0", b"below_threshold\0"];

pub extern "C" fn sift_shrink_block_name(why: u32) -> *const c_char {
    let idx = (why as usize).min(SHRINK_BLOCK_NAMES.len() - 1);
    SHRINK_BLOCK_NAMES[idx].as_ptr().cast::<c_char>()
}

pub unsafe extern "C" fn sift_apipe_init(p: *mut CAdaptivePipeline) {
    if let Some(r) = unsafe { p.as_mut() } {
        r.init();
    }
}

pub unsafe extern "C" fn sift_apipe_add(
    p: *mut CAdaptivePipeline,
    op_idx: u16,
    col: i16,
    stage: i32,
    barrier_group: u8,
) -> u16 {
    unsafe { p.as_mut() }.map_or(0, |r| r.add(op_idx, col, stage, barrier_group))
}

pub unsafe extern "C" fn sift_apipe_start(p: *mut CAdaptivePipeline) {
    if let Some(r) = unsafe { p.as_mut() } {
        r.start();
    }
}

pub unsafe extern "C" fn sift_apipe_record(
    p: *mut CAdaptivePipeline,
    slot: u16,
    rows_in: u32,
    rows_out: u32,
    cpu_ns: f64,
    io_bytes: f64,
) {
    if let Some(r) = unsafe { p.as_mut() } {
        r.record(slot, rows_in, rows_out, cpu_ns, io_bytes);
    }
}

pub unsafe extern "C" fn sift_apipe_granule_done(p: *mut CAdaptivePipeline, survived: bool) {
    if let Some(r) = unsafe { p.as_mut() } {
        r.granule_done(survived);
    }
}

pub unsafe extern "C" fn sift_apipe_order(p: *const CAdaptivePipeline, n: *mut u16) -> *const u16 {
    unsafe {
        let Some(r) = p.as_ref() else {
            if let Some(out) = n.as_mut() {
                *out = 0;
            }
            return core::ptr::null();
        };
        if let Some(out) = n.as_mut() {
            *out = r.n_active;
        }
        r.next.as_ptr()
    }
}

pub unsafe extern "C" fn sift_apipe_dense(p: *const CAdaptivePipeline) -> bool {
    unsafe { p.as_ref() }.is_some_and(CAdaptivePipeline::is_dense)
}
