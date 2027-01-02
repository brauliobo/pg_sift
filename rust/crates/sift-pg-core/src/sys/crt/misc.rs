use core::ffi::c_char;
pub use sift_host::adaptive_pipeline::{CAdaptOp, CAdaptivePipeline, SIFT_APIPE_MAX_OPS};

const SHRINK_BLOCK_NAMES: [&[u8]; 7] =
    [b"none\0", b"standby\0", b"lock\0", b"snapshot\0", b"tail_pinned\0", b"meta_slab_pinned\0", b"below_threshold\0"];

pub extern "C" fn sift_shrink_block_name(why: u32) -> *const c_char {
    let idx = (why as usize).min(SHRINK_BLOCK_NAMES.len() - 1);
    SHRINK_BLOCK_NAMES[idx].as_ptr().cast::<c_char>()
}

pub extern "C" fn sift_apipe_init(p: Option<&mut CAdaptivePipeline>) {
    if let Some(r) = p {
        r.init();
    }
}

pub extern "C" fn sift_apipe_add(
    p: Option<&mut CAdaptivePipeline>,
    op_idx: u16,
    col: i16,
    stage: i32,
    barrier_group: u8,
) -> u16 {
    p.map_or(0, |r| r.add(op_idx, col, stage, barrier_group))
}

pub extern "C" fn sift_apipe_start(p: Option<&mut CAdaptivePipeline>) {
    if let Some(r) = p {
        r.start();
    }
}

pub extern "C" fn sift_apipe_record(
    p: Option<&mut CAdaptivePipeline>,
    slot: u16,
    rows_in: u32,
    rows_out: u32,
    cpu_ns: f64,
    io_bytes: f64,
) {
    if let Some(r) = p {
        r.record(slot, rows_in, rows_out, cpu_ns, io_bytes);
    }
}

pub extern "C" fn sift_apipe_granule_done(p: Option<&mut CAdaptivePipeline>, survived: bool) {
    if let Some(r) = p {
        r.granule_done(survived);
    }
}

pub extern "C" fn sift_apipe_order(p: Option<&CAdaptivePipeline>, n: Option<&mut u16>) -> *const u16 {
    let Some(r) = p else {
        if let Some(out) = n {
            *out = 0;
        }
        return core::ptr::null();
    };
    if let Some(out) = n {
        *out = r.n_active;
    }
    r.next.as_ptr()
}

pub extern "C" fn sift_apipe_dense(p: Option<&CAdaptivePipeline>) -> bool {
    p.is_some_and(CAdaptivePipeline::is_dense)
}
