//! Vulkan pipelines, slots, device enumeration/open/close, and `sift_vk_test_dcol`
//! replacing `src/agg/vk/{pipe,dev,test}.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

#[allow(unused_imports)]
use crate::agg::exec::gpu::vk::abi::{
    Buf, CTL_CAP, DEC_WGS, DJ_MAX, K_DEVICE, K_HOST, K_READBACK, K_REBAR, NSLOT, PL_FIXED, PL_N,
    PfnCreateInstance, PfnGetInstanceProcAddr, RES_MIN_WORDS, RTLD_LOCAL, RTLD_NOW,
    SIFT_VK_CACHE_MIN, SIFT_VK_DC_ALL_NULL, SIFT_VK_DC_ALL_VALID, SIFT_VK_DEC_SCR_BYTES,
    SIFT_VK_DJ_WORDS, SIFT_VK_RES_DEC_CAP, SIFT_VK_VRAM_FIXED, SLACK, SiftVk, SiftVkDevInfo,
    SiftVkKey, UNW_CAP, UP_CAP, VK_ACCESS_TRANSFER_WRITE_BIT, VK_API_VERSION_1_2,
    VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, VK_BUFFER_USAGE_TRANSFER_DST_BIT,
    VK_BUFFER_USAGE_TRANSFER_SRC_BIT, VK_COMMAND_BUFFER_LEVEL_PRIMARY,
    VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT, VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
    VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, VK_ERROR_INCOMPATIBLE_DRIVER,
    VK_MEMORY_HEAP_DEVICE_LOCAL_BIT, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
    VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, VK_NULL, VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU,
    VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU, VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU,
    VK_PIPELINE_STAGE_TRANSFER_BIT, VK_QUERY_TYPE_TIMESTAMP, VK_QUEUE_COMPUTE_BIT,
    VK_QUEUE_GRAPHICS_BIT, VK_QUEUE_TRANSFER_BIT, VK_SHADER_STAGE_COMPUTE_BIT,
    VK_STYPE_APPLICATION_INFO, VK_STYPE_COMMAND_BUFFER_ALLOCATE_INFO,
    VK_STYPE_COMMAND_BUFFER_BEGIN_INFO, VK_STYPE_COMMAND_POOL_CREATE_INFO,
    VK_STYPE_COMPUTE_PIPELINE_CREATE_INFO, VK_STYPE_DESCRIPTOR_POOL_CREATE_INFO,
    VK_STYPE_DESCRIPTOR_SET_ALLOCATE_INFO, VK_STYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
    VK_STYPE_DEVICE_CREATE_INFO, VK_STYPE_DEVICE_QUEUE_CREATE_INFO, VK_STYPE_FENCE_CREATE_INFO,
    VK_STYPE_INSTANCE_CREATE_INFO, VK_STYPE_MEMORY_BARRIER,
    VK_STYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
    VK_STYPE_PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES_EXT, VK_STYPE_PHYSICAL_DEVICE_PROPERTIES_2,
    VK_STYPE_PHYSICAL_DEVICE_SUBGROUP_PROPERTIES, VK_STYPE_PIPELINE_CACHE_CREATE_INFO,
    VK_STYPE_PIPELINE_LAYOUT_CREATE_INFO, VK_STYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
    VK_STYPE_QUERY_POOL_CREATE_INFO, VK_STYPE_SEMAPHORE_CREATE_INFO,
    VK_STYPE_SHADER_MODULE_CREATE_INFO, VK_STYPE_SUBMIT_INFO, VK_STYPE_WRITE_DESCRIPTOR_SET,
    VK_SUBGROUP_FEATURE_ARITHMETIC_BIT, VK_SUBGROUP_FEATURE_BALLOT_BIT, VK_SUCCESS, VK_TRUE,
    VK_WHOLE_SIZE, VkApplicationInfo, VkBufferCopy, VkCommandBufferAllocateInfo,
    VkCommandBufferBeginInfo, VkCommandPoolCreateInfo, VkComputePipelineCreateInfo,
    VkDescriptorBufferInfo, VkDescriptorPoolCreateInfo, VkDescriptorPoolSize,
    VkDescriptorSetAllocateInfo, VkDescriptorSetLayoutBinding, VkDescriptorSetLayoutCreateInfo,
    VkDeviceCreateInfo, VkDeviceQueueCreateInfo, VkExtensionProperties, VkFenceCreateInfo,
    VkHandle, VkInstanceCreateInfo, VkMemoryBarrier, VkMemoryHeap, VkMemoryType,
    VkPhysicalDeviceFeatures2Raw, VkPhysicalDeviceMemoryProperties,
    VkPhysicalDeviceMemoryProperties2, VkPhysicalDevicePCIBusInfoPropertiesEXT,
    VkPhysicalDeviceProperties2Raw, VkPhysicalDevicePropertiesRaw,
    VkPhysicalDeviceSubgroupProperties, VkPhysicalDeviceVulkan11FeaturesRaw,
    VkPhysicalDeviceVulkan12FeaturesRaw, VkPipelineCacheCreateInfo, VkPipelineLayoutCreateInfo,
    VkPipelineShaderStageCreateInfo, VkPushConstantRange, VkQueryPoolCreateInfo,
    VkQueueFamilyProperties, VkSemaphoreCreateInfo, VkShaderModuleCreateInfo, VkSpecializationInfo,
    VkSubmitInfo, VkWriteDescriptorSet, dlclose, dlerror, dlopen, sift_vk_spv_shader,
};
use crate::agg::exec::gpu::vk::fast::free_fast;
use crate::agg::exec::gpu::vk::mem::{account_job_host, buf_free, buf_new, fail};

const NBIND: usize = 12;

// ---- Pipelines & slots (`agg/vk/pipe.c`) ----

pub fn make_pipelines(vk: &mut SiftVk) -> bool {
    let mut bind = [VkDescriptorSetLayoutBinding {
        binding: 0,
        descriptor_type: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        descriptor_count: 1,
        stage_flags: VK_SHADER_STAGE_COMPUTE_BIT,
        p_immutable_samplers: ptr::null(),
    }; NBIND];
    for (i, b) in bind.iter_mut().enumerate() {
        b.binding = i as u32;
    }
    let dli = VkDescriptorSetLayoutCreateInfo {
        s_type: VK_STYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        p_next: ptr::null(),
        flags: 0,
        binding_count: NBIND as u32,
        p_bindings: bind.as_ptr(),
    };
    let pcr = VkPushConstantRange {
        stage_flags: VK_SHADER_STAGE_COMPUTE_BIT,
        offset: 0,
        size: 16,
    };
    let ps = VkDescriptorPoolSize {
        r#type: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        descriptor_count: (NBIND * NSLOT) as u32,
    };
    let dpi = VkDescriptorPoolCreateInfo {
        s_type: VK_STYPE_DESCRIPTOR_POOL_CREATE_INFO,
        p_next: ptr::null(),
        flags: 0,
        max_sets: NSLOT as u32,
        pool_size_count: 1,
        p_pool_sizes: &ps,
    };
    let pci = VkPipelineCacheCreateInfo {
        s_type: VK_STYPE_PIPELINE_CACHE_CREATE_INFO,
        p_next: ptr::null(),
        flags: 0,
        initial_data_size: 0,
        p_initial_data: ptr::null(),
    };

    let (Some(mk_pc), Some(mk_dsl), Some(mk_pl), Some(mk_dp), Some(mk_sm), Some(mk_cp)) = (
        vk.fns.create_pipe_cache,
        vk.fns.create_dsl,
        vk.fns.create_pl,
        vk.fns.create_dpool,
        vk.fns.create_shader_mod,
        vk.fns.create_compute_pipes,
    ) else {
        return false;
    };

    // SAFETY: valid Vulkan device and create info structs.
    unsafe {
        let r = mk_pc(vk.dev, &pci, ptr::null(), &mut vk.pipeline_cache);
        if r != VK_SUCCESS {
            return fail(vk, "vkCreatePipelineCache", r);
        }
        let r = mk_dsl(vk.dev, &dli, ptr::null(), &mut vk.dsl);
        if r != VK_SUCCESS {
            return fail(vk, "vkCreateDescriptorSetLayout", r);
        }
        let pli = VkPipelineLayoutCreateInfo {
            s_type: VK_STYPE_PIPELINE_LAYOUT_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            set_layout_count: 1,
            p_set_layouts: &vk.dsl,
            push_constant_range_count: 1,
            p_push_constant_ranges: &pcr,
        };
        let r = mk_pl(vk.dev, &pli, ptr::null(), &mut vk.pl);
        if r != VK_SUCCESS {
            return fail(vk, "vkCreatePipelineLayout", r);
        }
        let r = mk_dp(vk.dev, &dpi, ptr::null(), &mut vk.dpool);
        if r != VK_SUCCESS {
            return fail(vk, "vkCreateDescriptorPool", r);
        }
        for i in 0..PL_N {
            let mut size = 0usize;
            let code = sift_vk_spv_shader(i as c_int, &mut size);
            let smi = VkShaderModuleCreateInfo {
                s_type: VK_STYPE_SHADER_MODULE_CREATE_INFO,
                p_next: ptr::null(),
                flags: 0,
                code_size: size,
                p_code: code,
            };
            let r = mk_sm(vk.dev, &smi, ptr::null(), &mut vk.shader_mod[i]);
            if r != VK_SUCCESS {
                return fail(vk, "vkCreateShaderModule", r);
            }
            if i < PL_FIXED {
                let cpi = compute_pipeline_ci(vk.shader_mod[i], vk.pl, ptr::null());
                let r = mk_cp(
                    vk.dev,
                    vk.pipeline_cache,
                    1,
                    &cpi,
                    ptr::null(),
                    &mut vk.pipe[i],
                );
                if r != VK_SUCCESS {
                    return fail(vk, "vkCreateComputePipelines", r);
                }
            }
        }
    }
    true
}

pub(crate) fn compute_pipeline_ci(
    module: VkHandle,
    layout: VkHandle,
    spec: *const VkSpecializationInfo,
) -> VkComputePipelineCreateInfo {
    VkComputePipelineCreateInfo {
        s_type: VK_STYPE_COMPUTE_PIPELINE_CREATE_INFO,
        p_next: ptr::null(),
        flags: 0,
        stage: VkPipelineShaderStageCreateInfo {
            s_type: VK_STYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            stage: VK_SHADER_STAGE_COMPUTE_BIT,
            module,
            p_name: c"main".as_ptr(),
            p_specialization_info: spec,
        },
        layout,
        base_pipeline_handle: VK_NULL,
        base_pipeline_index: 0,
    }
}

pub(crate) fn destroy_vk_obj(
    dev: VkHandle,
    handle: &mut VkHandle,
    destroy: Option<unsafe extern "C" fn(VkHandle, VkHandle, *const c_void)>,
) {
    if !handle.is_null()
        && let Some(f) = destroy
    {
        // SAFETY: valid device and Vulkan object handle.
        unsafe { f(dev, *handle, ptr::null()) };
    }
    *handle = VK_NULL;
}

pub(crate) fn release_host_vec<T>(vk: &mut SiftVk, v: &mut Vec<T>) {
    if !v.is_empty() {
        let cap = (v.len() * core::mem::size_of::<T>()) as i64;
        *v = Vec::new();
        account_job_host(vk, -cap);
    }
}

pub fn free_pipelines(vk: &mut SiftVk) {
    free_fast(vk);
    let dev = vk.dev;
    for i in 0..PL_N {
        destroy_vk_obj(dev, &mut vk.pipe[i], vk.fns.destroy_pipe);
        destroy_vk_obj(dev, &mut vk.shader_mod[i], vk.fns.destroy_shader_mod);
    }
    destroy_vk_obj(dev, &mut vk.pipeline_cache, vk.fns.destroy_pipe_cache);
    destroy_vk_obj(dev, &mut vk.dpool, vk.fns.destroy_dpool);
    destroy_vk_obj(dev, &mut vk.pl, vk.fns.destroy_pl);
    destroy_vk_obj(dev, &mut vk.dsl, vk.fns.destroy_dsl);
}

pub fn bind_buffers(vk: &mut SiftVk) -> bool {
    vk.unbound = false;
    let Some(update_ds) = vk.fns.update_ds else {
        return true;
    };
    for k in 0..NSLOT {
        let s = &vk.slot[k];
        if s.work.b.is_null() {
            continue;
        }
        let src = [
            vk.arena.b, vk.arena.b, vk.arena.b, vk.arena.b, s.work.b, s.work.b, s.work.b, s.dj.b,
            s.ctl.b, vk.res.b, vk.ht.b, vk.out.b,
        ];
        if src.iter().any(|h| h.is_null()) {
            vk.unbound = true;
            continue;
        }
        let mut bi = [VkDescriptorBufferInfo {
            buffer: VK_NULL,
            offset: 0,
            range: VK_WHOLE_SIZE,
        }; NBIND];
        for i in 0..NBIND {
            bi[i].buffer = src[i];
        }
        let mut w = [VkWriteDescriptorSet {
            s_type: VK_STYPE_WRITE_DESCRIPTOR_SET,
            p_next: ptr::null(),
            dst_set: s.ds,
            dst_binding: 0,
            dst_array_element: 0,
            descriptor_count: 1,
            descriptor_type: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
            p_image_info: ptr::null(),
            p_buffer_info: ptr::null(),
            p_texel_buffer_view: ptr::null(),
        }; NBIND];
        for i in 0..NBIND {
            w[i].dst_binding = i as u32;
            w[i].p_buffer_info = &bi[i];
        }
        // SAFETY: valid device and initialized write descriptor sets.
        unsafe { update_ds(vk.dev, NBIND as u32, w.as_ptr(), 0, ptr::null()) };
    }
    true
}

pub fn ensure_work(vk: &mut SiftVk, slot_idx: usize) -> bool {
    if !vk.slot[slot_idx].work.b.is_null() {
        return true;
    }
    let work = UP_CAP + UNW_CAP + u64::from(DEC_WGS) * SIFT_VK_DEC_SCR_BYTES + SLACK;
    let mut b = Buf::default();
    if !buf_new(
        vk,
        &mut b,
        work,
        VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
        K_DEVICE,
    ) {
        return false;
    }
    vk.slot[slot_idx].work = b;
    bind_buffers(vk)
}

pub fn ensure_res(vk: &mut SiftVk, mut words: u64) -> bool {
    if !vk.res.b.is_null() && words <= vk.res_words {
        return true;
    }
    if words < RES_MIN_WORDS {
        words = RES_MIN_WORDS;
    }
    let st = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT;
    let tsrc = VK_BUFFER_USAGE_TRANSFER_SRC_BIT;
    let tdst = VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    let mut res = core::mem::take(&mut vk.res);
    let mut rinit = core::mem::take(&mut vk.rinit);
    let mut rhost = core::mem::take(&mut vk.rhost);
    buf_free(vk, &mut res);
    buf_free(vk, &mut rinit);
    buf_free(vk, &mut rhost);
    vk.res_words = 0;

    if !buf_new(vk, &mut res, words * 8, st | tsrc | tdst, K_DEVICE)
        || !buf_new(vk, &mut rinit, words * 8, tsrc, K_HOST)
        || !buf_new(vk, &mut rhost, words * 8, tdst, K_READBACK)
    {
        buf_free(vk, &mut res);
        buf_free(vk, &mut rinit);
        buf_free(vk, &mut rhost);
        return false;
    }
    vk.res = res;
    vk.rinit = rinit;
    vk.rhost = rhost;
    vk.res_words = words;
    bind_buffers(vk)
}

fn alloc_buf_if_null(
    vk: &mut SiftVk,
    is_null: bool,
    bytes: u64,
    usage: u32,
    kind: i32,
) -> Option<Option<Buf>> {
    if !is_null {
        return Some(None);
    }
    let mut b = Buf::default();
    if !buf_new(vk, &mut b, bytes, usage, kind) {
        return None;
    }
    Some(Some(b))
}

pub fn slots_alloc(vk: &mut SiftVk) -> bool {
    let st = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT;
    let tsrc = VK_BUFFER_USAGE_TRANSFER_SRC_BIT;
    let tdst = VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    if !ensure_res(vk, RES_MIN_WORDS) {
        return false;
    }
    for (idx, (need, bytes, usage, kind)) in [
        (vk.ht.b.is_null(), 1u64 << 20, st | tsrc | tdst, K_DEVICE),
        (vk.out.b.is_null(), 1u64 << 20, st | tsrc | tdst, K_DEVICE),
        (vk.hout.b.is_null(), 1u64 << 20, tdst, K_READBACK),
    ]
    .into_iter()
    .enumerate()
    {
        let Some(b) = alloc_buf_if_null(vk, need, bytes, usage, kind) else {
            return false;
        };
        if let Some(b) = b {
            match idx {
                0 => vk.ht = b,
                1 => vk.out = b,
                _ => vk.hout = b,
            }
        }
    }
    for k in 0..NSLOT {
        let specs = [
            (vk.slot[k].stage.b.is_null(), UP_CAP + SLACK, tsrc, K_HOST),
            (vk.slot[k].ctl.b.is_null(), CTL_CAP, st | tdst, K_REBAR),
            (
                vk.slot[k].dj.b.is_null(),
                u64::from(DJ_MAX) * u64::from(SIFT_VK_DJ_WORDS) * 4,
                st,
                K_REBAR,
            ),
            (
                vk.slot[k].rstat.b.is_null(),
                u64::from(SIFT_VK_RES_DEC_CAP) * 8,
                tdst,
                K_READBACK,
            ),
        ];
        for (idx, (need, bytes, usage, kind)) in specs.into_iter().enumerate() {
            let Some(b) = alloc_buf_if_null(vk, need, bytes, usage, kind) else {
                return false;
            };
            if let Some(b) = b {
                match idx {
                    0 => vk.slot[k].stage = b,
                    1 => vk.slot[k].ctl = b,
                    2 => vk.slot[k].dj = b,
                    _ => vk.slot[k].rstat = b,
                }
            }
        }
    }
    bind_buffers(vk)
}

pub fn slots_release(vk: &mut SiftVk) {
    for k in 0..NSLOT {
        let mut bufs = [
            core::mem::take(&mut vk.slot[k].stage),
            core::mem::take(&mut vk.slot[k].work),
            core::mem::take(&mut vk.slot[k].ctl),
            core::mem::take(&mut vk.slot[k].dj),
            core::mem::take(&mut vk.slot[k].rstat),
        ];
        for b in &mut bufs {
            buf_free(vk, b);
        }
    }
    let mut gbufs = [
        core::mem::take(&mut vk.res),
        core::mem::take(&mut vk.rinit),
        core::mem::take(&mut vk.rhost),
        core::mem::take(&mut vk.ht),
        core::mem::take(&mut vk.out),
        core::mem::take(&mut vk.hout),
    ];
    for b in &mut gbufs {
        buf_free(vk, b);
    }
    let mut rbuf = core::mem::take(&mut vk.rbuf);
    release_host_vec(vk, &mut rbuf);
    let mut topn = core::mem::take(&mut vk.topn_buf);
    release_host_vec(vk, &mut topn);
    vk.res_words = 0;
}

pub fn make_slots(vk: &mut SiftVk) -> bool {
    let fi = VkFenceCreateInfo {
        s_type: VK_STYPE_FENCE_CREATE_INFO,
        p_next: ptr::null(),
        flags: 0,
    };
    let si = VkSemaphoreCreateInfo {
        s_type: VK_STYPE_SEMAPHORE_CREATE_INFO,
        p_next: ptr::null(),
        flags: 0,
    };
    let qci = VkQueryPoolCreateInfo {
        s_type: VK_STYPE_QUERY_POOL_CREATE_INFO,
        p_next: ptr::null(),
        flags: 0,
        query_type: VK_QUERY_TYPE_TIMESTAMP,
        query_count: 4,
        pipeline_statistics: 0,
    };
    let dai = VkDescriptorSetAllocateInfo {
        s_type: VK_STYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        p_next: ptr::null(),
        descriptor_pool: vk.dpool,
        descriptor_set_count: 1,
        p_set_layouts: &vk.dsl,
    };
    let (Some(alloc_cb), Some(mk_f), Some(mk_s), Some(mk_q), Some(alloc_ds)) = (
        vk.fns.alloc_cbs,
        vk.fns.create_fence,
        vk.fns.create_sem,
        vk.fns.create_qp,
        vk.fns.alloc_ds,
    ) else {
        return false;
    };
    for k in 0..NSLOT {
        let ai_c = VkCommandBufferAllocateInfo {
            s_type: VK_STYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            p_next: ptr::null(),
            command_pool: vk.cpool,
            level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            command_buffer_count: 1,
        };
        let ai_t = VkCommandBufferAllocateInfo {
            command_pool: vk.tpool,
            ..ai_c
        };
        let check = |vk: &mut SiftVk, op: &str, r: i32| r == VK_SUCCESS || fail(vk, op, r);
        // SAFETY: valid device and pool handles.
        unsafe {
            let r = alloc_cb(vk.dev, &ai_c, &mut vk.slot[k].ccb);
            if !check(vk, "vkAllocateCommandBuffers", r) {
                return false;
            }
            let r = alloc_cb(vk.dev, &ai_t, &mut vk.slot[k].tcb);
            if !check(vk, "vkAllocateCommandBuffers", r) {
                return false;
            }
            let r = mk_f(vk.dev, &fi, ptr::null(), &mut vk.slot[k].fence);
            if !check(vk, "vkCreateFence", r) {
                return false;
            }
            let r = mk_s(vk.dev, &si, ptr::null(), &mut vk.slot[k].sem);
            if !check(vk, "vkCreateSemaphore", r) {
                return false;
            }
            if vk.stamps {
                let r = mk_q(vk.dev, &qci, ptr::null(), &mut vk.slot[k].qp);
                if !check(vk, "vkCreateQueryPool", r) {
                    return false;
                }
            }
            vk.slot[k].stamps = vk.stamps;
            let r = alloc_ds(vk.dev, &dai, &mut vk.slot[k].ds);
            if !check(vk, "vkAllocateDescriptorSets", r) {
                return false;
            }
        }
    }
    slots_alloc(vk)
}

pub fn free_slots(vk: &mut SiftVk) {
    slots_release(vk);
    let dev = vk.dev;
    for k in 0..NSLOT {
        destroy_vk_obj(dev, &mut vk.slot[k].fence, vk.fns.destroy_fence);
        destroy_vk_obj(dev, &mut vk.slot[k].sem, vk.fns.destroy_sem);
        destroy_vk_obj(dev, &mut vk.slot[k].qp, vk.fns.destroy_qp);
        vk.slot[k].pend.clear();
    }
}
