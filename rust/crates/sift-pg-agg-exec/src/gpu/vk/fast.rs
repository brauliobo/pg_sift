use crate::gpu::vk::abi::{
    FAST_CACHE, FAST_NSC, FastShape, SIFT_VK_ACT_WORDS, SIFT_VK_CF_ALL_VALID, SiftVk, SiftVkJob,
    VK_NULL, VK_SUCCESS, VkHandle, VkSpecializationInfo, VkSpecializationMapEntry,
};
use crate::gpu::vk::mem::fail;
use core::ptr;
use sift_gpu::fast_shape::{FastJobView, analyze_fast_shape};

fn col_has_no_nulls(job: &SiftVkJob, slot: usize) -> bool {
    unsafe {
        if job.gran.is_null() {
            return false;
        }
        for gr in sift_pg_base::guard::opt_slice(job.gran, job.ngran as usize) {
            let c = gr.col[slot];
            if c.is_null() || ((*c).flags & SIFT_VK_CF_ALL_VALID) == 0 {
                return false;
            }
        }
        true
    }
}

pub fn fast_shape(j: &SiftVkJob, shared_bytes: u32, out: &mut FastShape) -> bool {
    let ops = if j.ops.is_null() || j.nops == 0 {
        &[][..]
    } else {
        unsafe { crate::guard::opt_slice(j.ops, (j.nops as usize) * SIFT_VK_ACT_WORDS) }
    };
    let view = FastJobView {
        mode: j.mode,
        ncols: j.ncols,
        where_slot: j.where_slot,
        nkeys: j.nkeys,
        key_reg: &j.key_reg,
        naggs: j.naggs,
        agg: &j.agg,
        dense_span: j.dense_span,
        ops,
        nops: j.nops as usize,
    };
    analyze_fast_shape(&view, shared_bytes, |slot| col_has_no_nulls(j, slot), out)
}

pub unsafe extern "C" fn sift_vk_job_is_fast(job: *const SiftVkJob, shared_bytes: u32) -> bool {
    let mut fs = FastShape::default();
    unsafe { fast_shape(&*job, shared_bytes, &mut fs) }
}

fn make_fast_pipeline(vk: &mut SiftVk, pl: usize, sc: &[u32; FAST_NSC]) -> VkHandle {
    let mut map = [VkSpecializationMapEntry::default(); FAST_NSC];
    for (i, m) in map.iter_mut().enumerate() {
        *m = VkSpecializationMapEntry {
            constant_id: i as u32,
            offset: (i * 4) as u32,
            size: 4,
        };
    }
    let si = VkSpecializationInfo {
        map_entry_count: FAST_NSC as u32,
        p_map_entries: map.as_ptr(),
        data_size: FAST_NSC * 4,
        p_data: sc.as_ptr().cast(),
    };
    let cpi = crate::gpu::vk::pipe::compute_pipeline_ci(vk.shader_mod[pl], vk.pl, &si);
    let mut p = VK_NULL;
    let Some(create_pipes) = vk.fns.create_compute_pipes else {
        return VK_NULL;
    };
    let r = unsafe { create_pipes(vk.dev, vk.pipeline_cache, 1, &cpi, ptr::null(), &mut p) };
    if r != VK_SUCCESS {
        fail(vk, "vkCreateComputePipelines", r);
        return VK_NULL;
    }
    p
}

pub fn fast_pipeline(vk: &mut SiftVk, pl: usize, fs: &FastShape) -> VkHandle {
    let mut victim_idx: Option<usize> = None;
    for i in 0..FAST_CACHE {
        if !vk.fast[i].pipe.is_null() && vk.fast[i].pl == pl && vk.fast[i].sc == fs.sc {
            vk.clock += 1;
            vk.fast[i].used = vk.clock;
            return vk.fast[i].pipe;
        }
        let take = match victim_idx {
            None => true,
            Some(vi) => {
                vk.fast[i].pipe.is_null()
                    || (!vk.fast[vi].pipe.is_null() && vk.fast[i].used < vk.fast[vi].used)
            }
        };
        if take {
            victim_idx = Some(i);
        }
    }
    let vi = victim_idx.unwrap_or(0);
    if !vk.fast[vi].pipe.is_null()
        && let Some(destroy) = vk.fns.destroy_pipe
    {
        unsafe { destroy(vk.dev, vk.fast[vi].pipe, ptr::null()) };
    }
    let pipe = make_fast_pipeline(vk, pl, &fs.sc);
    vk.clock += 1;
    vk.fast[vi].pipe = pipe;
    vk.fast[vi].pl = pl;
    vk.fast[vi].sc = fs.sc;
    vk.fast[vi].used = vk.clock;
    pipe
}

pub fn free_fast(vk: &mut SiftVk) {
    if let Some(destroy) = vk.fns.destroy_pipe {
        for i in 0..FAST_CACHE {
            if !vk.fast[i].pipe.is_null() {
                unsafe { destroy(vk.dev, vk.fast[i].pipe, ptr::null()) };
            }
        }
    }
    vk.fast = [crate::gpu::vk::abi::FastPipe::default(); FAST_CACHE];
}
