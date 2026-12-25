//! Vulkan device open, close, calibration, and `sift_vk_test_dcol` (`agg/vk/{dev,test}.c`).

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

#[allow(unused_imports)]
use super::abi::*;
use super::cache::{cache_find_idx, free_tabs, make_cache};
use super::dev_probe::{MAXDEV, choose, drop_instance, open_instance, probe_all};
use super::mem::{
    account, account_job_host, buf_free, cstr_to_str, fail, heap_budget_free, now_ms, sigs_block,
    sigs_restore, write_cstr, write_cstr_ptr,
};
use super::pipe::{free_pipelines, free_slots, make_pipelines, make_slots};
use super::run::{settle_all, wait_slot};

macro_rules! load_dev_fn {
    ($gdpa:expr, $dev:expr, $name:literal, $ty:ty) => {{
        // SAFETY: `gdpa` returns a Vulkan device function pointer matching `$ty`.
        unsafe { $gdpa($dev, $name.as_ptr().cast::<c_char>()).map(|p| cast_vk_fn::<$ty>(p)) }
    }};
}

fn pick_queues(vk: &mut SiftVk) -> bool {
    let Some(get_qfp) = vk.fns.get_phys_qfp else {
        return false;
    };
    let mut nq = 0u32;
    // SAFETY: queries queue family count.
    unsafe { get_qfp(vk.pd, &mut nq, ptr::null_mut()) };
    let mut nq = nq.min(32);
    let mut qfp = [VkQueueFamilyProperties {
        queue_flags: 0,
        queue_count: 0,
        timestamp_valid_bits: 0,
        min_image_transfer_granularity: super::abi::VkExtent3D {
            width: 0,
            height: 0,
            depth: 0,
        },
    }; 32];
    // SAFETY: reads queue family properties.
    unsafe { get_qfp(vk.pd, &mut nq, qfp.as_mut_ptr()) };
    vk.cf = u32::MAX;
    vk.tf = u32::MAX;
    for (i, q) in qfp[..nq as usize].iter().enumerate() {
        if (q.queue_flags & VK_QUEUE_COMPUTE_BIT) != 0
            && (vk.cf == u32::MAX || (q.queue_flags & VK_QUEUE_GRAPHICS_BIT) == 0)
        {
            vk.cf = i as u32;
            vk.stamps = q.timestamp_valid_bits > 0 && vk.props.timestamp_period() > 0.0;
        }
    }
    if vk.cf == u32::MAX {
        write_cstr(&mut vk.err, "device has no compute queue");
        return false;
    }
    for (i, q) in qfp[..nq as usize].iter().enumerate() {
        if (q.queue_flags & VK_QUEUE_TRANSFER_BIT) != 0
            && (q.queue_flags & (VK_QUEUE_COMPUTE_BIT | VK_QUEUE_GRAPHICS_BIT)) == 0
        {
            vk.tf = i as u32;
        }
    }
    vk.split_queues = vk.tf != u32::MAX;
    if !vk.split_queues {
        vk.tf = vk.cf;
    }
    vk.caps.dedicated_transfer = vk.split_queues;
    true
}

fn calibrate(vk: &mut SiftVk) {
    let ccb = vk.slot[0].ccb;
    let fence = vk.slot[0].fence;
    let span = vk.arena.size.min(256 << 20);
    let reps = 4;
    vk.caps.vram_gbps = 0.0;
    let bi = super::run::one_shot_begin_info();
    let si = super::run::one_shot_submit_info(&ccb);
    let (
        Some(reset_cb),
        Some(begin_cb),
        Some(fill_cb),
        Some(bar_cb),
        Some(end_cb),
        Some(submit_cb),
        Some(wait_f),
        Some(reset_f),
    ) = (
        vk.fns.reset_cb,
        vk.fns.begin_cb,
        vk.fns.cmd_fill_buf,
        vk.fns.cmd_barrier,
        vk.fns.end_cb,
        vk.fns.queue_submit,
        vk.fns.wait_fences,
        vk.fns.reset_fences,
    )
    else {
        return;
    };
    // SAFETY: valid device, command buffer, arena, and fence handles.
    unsafe {
        if reset_cb(ccb, 0) != VK_SUCCESS || begin_cb(ccb, &bi) != VK_SUCCESS {
            return;
        }
        for i in 0..=reps {
            fill_cb(ccb, vk.arena.b, 0, span, i as u32);
            let mb = VkMemoryBarrier {
                s_type: VK_STYPE_MEMORY_BARRIER,
                p_next: ptr::null(),
                src_access_mask: VK_ACCESS_TRANSFER_WRITE_BIT,
                dst_access_mask: VK_ACCESS_TRANSFER_WRITE_BIT,
            };
            bar_cb(
                ccb,
                VK_PIPELINE_STAGE_TRANSFER_BIT,
                VK_PIPELINE_STAGE_TRANSFER_BIT,
                0,
                1,
                &mb,
                0,
                ptr::null(),
                0,
                ptr::null(),
            );
        }
        end_cb(ccb);
        let t0 = now_ms();
        if submit_cb(vk.cq, 1, &si, fence) != VK_SUCCESS {
            return;
        }
        if wait_f(vk.dev, 1, &fence, VK_TRUE, 5_000_000_000) == VK_SUCCESS {
            vk.caps.vram_gbps = (span as f64) * f64::from(reps + 1) / ((now_ms() - t0) * 1e6);
        }
        reset_f(vk.dev, 1, &fence);
    }
}

fn load_device_fns(vk: &mut SiftVk) {
    let Some(gdpa) = vk.fns.get_dev_proc_addr else {
        return;
    };
    let d = vk.dev;
    vk.fns.destroy_device =
        load_dev_fn!(gdpa, d, b"vkDestroyDevice\0", super::abi::PfnDestroyDevice);
    vk.fns.get_dev_queue = load_dev_fn!(gdpa, d, b"vkGetDeviceQueue\0", super::abi::PfnGetDevQueue);
    vk.fns.create_buffer = load_dev_fn!(gdpa, d, b"vkCreateBuffer\0", super::abi::PfnCreateBuffer);
    vk.fns.destroy_buffer =
        load_dev_fn!(gdpa, d, b"vkDestroyBuffer\0", super::abi::PfnDestroyBuffer);
    vk.fns.get_buf_mem_req = load_dev_fn!(
        gdpa,
        d,
        b"vkGetBufferMemoryRequirements\0",
        super::abi::PfnGetBufMemReq
    );
    vk.fns.alloc_mem = load_dev_fn!(gdpa, d, b"vkAllocateMemory\0", super::abi::PfnAllocMem);
    vk.fns.free_mem = load_dev_fn!(gdpa, d, b"vkFreeMemory\0", super::abi::PfnFreeMem);
    vk.fns.bind_buf_mem = load_dev_fn!(gdpa, d, b"vkBindBufferMemory\0", super::abi::PfnBindBufMem);
    vk.fns.map_mem = load_dev_fn!(gdpa, d, b"vkMapMemory\0", super::abi::PfnMapMem);
    vk.fns.unmap_mem = load_dev_fn!(gdpa, d, b"vkUnmapMemory\0", super::abi::PfnUnmapMem);
    vk.fns.create_shader_mod = load_dev_fn!(
        gdpa,
        d,
        b"vkCreateShaderModule\0",
        super::abi::PfnCreateShaderMod
    );
    vk.fns.destroy_shader_mod = load_dev_fn!(
        gdpa,
        d,
        b"vkDestroyShaderModule\0",
        super::abi::PfnDestroyShaderMod
    );
    vk.fns.create_dsl = load_dev_fn!(
        gdpa,
        d,
        b"vkCreateDescriptorSetLayout\0",
        super::abi::PfnCreateDsl
    );
    vk.fns.destroy_dsl = load_dev_fn!(
        gdpa,
        d,
        b"vkDestroyDescriptorSetLayout\0",
        super::abi::PfnDestroyDsl
    );
    vk.fns.create_pl = load_dev_fn!(
        gdpa,
        d,
        b"vkCreatePipelineLayout\0",
        super::abi::PfnCreatePl
    );
    vk.fns.destroy_pl = load_dev_fn!(
        gdpa,
        d,
        b"vkDestroyPipelineLayout\0",
        super::abi::PfnDestroyPl
    );
    vk.fns.create_pipe_cache = load_dev_fn!(
        gdpa,
        d,
        b"vkCreatePipelineCache\0",
        super::abi::PfnCreatePipeCache
    );
    vk.fns.destroy_pipe_cache = load_dev_fn!(
        gdpa,
        d,
        b"vkDestroyPipelineCache\0",
        super::abi::PfnDestroyPipeCache
    );
    vk.fns.create_compute_pipes = load_dev_fn!(
        gdpa,
        d,
        b"vkCreateComputePipelines\0",
        super::abi::PfnCreateComputePipes
    );
    vk.fns.destroy_pipe = load_dev_fn!(gdpa, d, b"vkDestroyPipeline\0", super::abi::PfnDestroyPipe);
    vk.fns.create_dpool = load_dev_fn!(
        gdpa,
        d,
        b"vkCreateDescriptorPool\0",
        super::abi::PfnCreateDpool
    );
    vk.fns.destroy_dpool = load_dev_fn!(
        gdpa,
        d,
        b"vkDestroyDescriptorPool\0",
        super::abi::PfnDestroyDpool
    );
    vk.fns.alloc_ds = load_dev_fn!(
        gdpa,
        d,
        b"vkAllocateDescriptorSets\0",
        super::abi::PfnAllocDs
    );
    vk.fns.update_ds = load_dev_fn!(
        gdpa,
        d,
        b"vkUpdateDescriptorSets\0",
        super::abi::PfnUpdateDs
    );
    vk.fns.create_cpool = load_dev_fn!(
        gdpa,
        d,
        b"vkCreateCommandPool\0",
        super::abi::PfnCreateCpool
    );
    vk.fns.destroy_cpool = load_dev_fn!(
        gdpa,
        d,
        b"vkDestroyCommandPool\0",
        super::abi::PfnDestroyCpool
    );
    vk.fns.alloc_cbs = load_dev_fn!(
        gdpa,
        d,
        b"vkAllocateCommandBuffers\0",
        super::abi::PfnAllocCbs
    );
    vk.fns.begin_cb = load_dev_fn!(gdpa, d, b"vkBeginCommandBuffer\0", super::abi::PfnBeginCb);
    vk.fns.end_cb = load_dev_fn!(gdpa, d, b"vkEndCommandBuffer\0", super::abi::PfnEndCb);
    vk.fns.reset_cb = load_dev_fn!(gdpa, d, b"vkResetCommandBuffer\0", super::abi::PfnResetCb);
    vk.fns.cmd_bind_pipe =
        load_dev_fn!(gdpa, d, b"vkCmdBindPipeline\0", super::abi::PfnCmdBindPipe);
    vk.fns.cmd_bind_ds = load_dev_fn!(
        gdpa,
        d,
        b"vkCmdBindDescriptorSets\0",
        super::abi::PfnCmdBindDs
    );
    vk.fns.cmd_push_const = load_dev_fn!(
        gdpa,
        d,
        b"vkCmdPushConstants\0",
        super::abi::PfnCmdPushConst
    );
    vk.fns.cmd_dispatch = load_dev_fn!(gdpa, d, b"vkCmdDispatch\0", super::abi::PfnCmdDispatch);
    vk.fns.cmd_copy_buf = load_dev_fn!(gdpa, d, b"vkCmdCopyBuffer\0", super::abi::PfnCmdCopyBuf);
    vk.fns.cmd_fill_buf = load_dev_fn!(gdpa, d, b"vkCmdFillBuffer\0", super::abi::PfnCmdFillBuf);
    vk.fns.cmd_barrier = load_dev_fn!(
        gdpa,
        d,
        b"vkCmdPipelineBarrier\0",
        super::abi::PfnCmdBarrier
    );
    vk.fns.queue_submit = load_dev_fn!(gdpa, d, b"vkQueueSubmit\0", super::abi::PfnQueueSubmit);
    vk.fns.create_fence = load_dev_fn!(gdpa, d, b"vkCreateFence\0", super::abi::PfnCreateFence);
    vk.fns.destroy_fence = load_dev_fn!(gdpa, d, b"vkDestroyFence\0", super::abi::PfnDestroyFence);
    vk.fns.wait_fences = load_dev_fn!(gdpa, d, b"vkWaitForFences\0", super::abi::PfnWaitFences);
    vk.fns.reset_fences = load_dev_fn!(gdpa, d, b"vkResetFences\0", super::abi::PfnResetFences);
    vk.fns.create_sem = load_dev_fn!(gdpa, d, b"vkCreateSemaphore\0", super::abi::PfnCreateSem);
    vk.fns.destroy_sem = load_dev_fn!(gdpa, d, b"vkDestroySemaphore\0", super::abi::PfnDestroySem);
    vk.fns.create_qp = load_dev_fn!(gdpa, d, b"vkCreateQueryPool\0", super::abi::PfnCreateQp);
    vk.fns.destroy_qp = load_dev_fn!(gdpa, d, b"vkDestroyQueryPool\0", super::abi::PfnDestroyQp);
    vk.fns.cmd_reset_qp =
        load_dev_fn!(gdpa, d, b"vkCmdResetQueryPool\0", super::abi::PfnCmdResetQp);
    vk.fns.cmd_write_ts =
        load_dev_fn!(gdpa, d, b"vkCmdWriteTimestamp\0", super::abi::PfnCmdWriteTs);
    vk.fns.get_qp_res = load_dev_fn!(gdpa, d, b"vkGetQueryPoolResults\0", super::abi::PfnGetQpRes);
    vk.fns.dev_wait_idle = load_dev_fn!(gdpa, d, b"vkDeviceWaitIdle\0", super::abi::PfnDevWaitIdle);
}

fn make_device(vk: &mut SiftVk, cache_bytes: u64) -> bool {
    let prio = 1.0f32;
    let qi = [
        VkDeviceQueueCreateInfo {
            s_type: VK_STYPE_DEVICE_QUEUE_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            queue_family_index: vk.cf,
            queue_count: 1,
            p_queue_priorities: &prio,
        },
        VkDeviceQueueCreateInfo {
            s_type: VK_STYPE_DEVICE_QUEUE_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            queue_family_index: vk.tf,
            queue_count: 1,
            p_queue_priorities: &prio,
        },
    ];
    let mut f11 = VkPhysicalDeviceVulkan11FeaturesRaw::zeroed(ptr::null_mut());
    f11.set_required();
    let mut f12 = VkPhysicalDeviceVulkan12FeaturesRaw::zeroed((&raw mut f11).cast::<c_void>());
    f12.set_required();
    let mut f2 = VkPhysicalDeviceFeatures2Raw::zeroed((&raw mut f12).cast::<c_void>());
    f2.set_required();
    let exts = [c"VK_EXT_memory_budget".as_ptr()];
    let di = VkDeviceCreateInfo {
        s_type: VK_STYPE_DEVICE_CREATE_INFO,
        p_next: (&raw const f2).cast::<c_void>(),
        flags: 0,
        queue_create_info_count: if vk.split_queues { 2 } else { 1 },
        p_queue_create_infos: qi.as_ptr(),
        enabled_layer_count: 0,
        pp_enabled_layer_names: ptr::null(),
        enabled_extension_count: u32::from(vk.caps.ext_budget),
        pp_enabled_extension_names: exts.as_ptr(),
        p_enabled_features: ptr::null(),
    };
    let Some(mk_dev) = vk.fns.create_device else {
        return false;
    };
    // SAFETY: valid physical device and `VkDeviceCreateInfo`.
    let r = unsafe { mk_dev(vk.pd, &di, ptr::null(), &mut vk.dev) };
    if r != VK_SUCCESS {
        return fail(vk, "vkCreateDevice", r);
    }
    load_device_fns(vk);
    if let Some(get_q) = vk.fns.get_dev_queue {
        // SAFETY: valid logical device and queue family indices.
        unsafe {
            get_q(vk.dev, vk.cf, 0, &mut vk.cq);
            get_q(vk.dev, vk.tf, 0, &mut vk.tq);
        }
    }
    let Some(mk_cp) = vk.fns.create_cpool else {
        return false;
    };
    let ci_c = VkCommandPoolCreateInfo {
        s_type: VK_STYPE_COMMAND_POOL_CREATE_INFO,
        p_next: ptr::null(),
        flags: VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
        queue_family_index: vk.cf,
    };
    let ci_t = VkCommandPoolCreateInfo {
        queue_family_index: vk.tf,
        ..ci_c
    };
    // SAFETY: valid device and command pool create infos.
    unsafe {
        let r = mk_cp(vk.dev, &ci_c, ptr::null(), &mut vk.cpool);
        if r != VK_SUCCESS {
            return fail(vk, "vkCreateCommandPool", r);
        }
        let r = mk_cp(vk.dev, &ci_t, ptr::null(), &mut vk.tpool);
        if r != VK_SUCCESS {
            return fail(vk, "vkCreateCommandPool", r);
        }
    }
    vk.cache_want = cache_bytes;
    let div = if vk.caps.uma || vk.caps.software {
        16
    } else {
        2
    };
    vk.envelope = heap_budget_free(vk) / div;
    vk.caps.table_bytes = vk
        .envelope
        .saturating_sub(SIFT_VK_VRAM_FIXED + SIFT_VK_CACHE_MIN);
    if !make_cache(vk, cache_bytes) || !make_pipelines(vk) || !make_slots(vk) {
        return false;
    }
    calibrate(vk);
    true
}

fn release_dev(vk: &mut SiftVk) {
    if !vk.dev.is_null() {
        if !vk.lost
            && let Some(wait_idle) = vk.fns.dev_wait_idle
        {
            // SAFETY: waits for logical device before teardown.
            unsafe { wait_idle(vk.dev) };
        }
        free_tabs(vk);
        free_slots(vk);
        let mut arena = core::mem::take(&mut vk.arena);
        buf_free(vk, &mut arena);
        free_pipelines(vk);
        if !vk.cpool.is_null()
            && let Some(f) = vk.fns.destroy_cpool
        {
            // SAFETY: valid device and command pool.
            unsafe { f(vk.dev, vk.cpool, ptr::null()) };
        }
        if !vk.tpool.is_null()
            && let Some(f) = vk.fns.destroy_cpool
        {
            // SAFETY: valid device and command pool.
            unsafe { f(vk.dev, vk.tpool, ptr::null()) };
        }
        if let Some(f) = vk.fns.destroy_device {
            // SAFETY: valid logical device.
            unsafe { f(vk.dev, ptr::null()) };
        }
        vk.cpool = VK_NULL;
        vk.tpool = VK_NULL;
        vk.dev = VK_NULL;
    }
    if !vk.inst.is_null() {
        drop_instance(vk);
    }
    vk.slab.clear();
    vk.ent.clear();
    if !vk.topn_buf.is_empty() {
        let bytes = (vk.topn_buf.len() * 8) as i64;
        vk.topn_buf.clear();
        account_job_host(vk, -bytes);
    }
}

/// Closes a Vulkan device handle (`sift_vk_close`).
///
/// # Safety
/// `vk` must be null or a pointer returned by `sift_vk_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_close(vk: *mut SiftVk) {
    if vk.is_null() {
        return;
    }
    // SAFETY: `vk` was allocated via `Box::into_raw` in `sift_vk_open`.
    let mut b = unsafe { Box::from_raw(vk) };
    let old = sigs_block();
    if b.inflight {
        settle_all(&mut b);
    }
    release_dev(&mut b);
    sigs_restore(&old);
    let acc = b.accounted;
    account(&mut b, -acc);
}

/// Opens a Vulkan device and VRAM chunk cache (`sift_vk_open`).
///
/// # Safety
/// `device` (if non-null) and `err[..errlen]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_open(
    device: *const c_char,
    allow_software: bool,
    cache_bytes: u64,
    err: *mut c_char,
    errlen: usize,
) -> *mut SiftVk {
    let mut vk = SiftVk::new_zeroed();
    if !open_instance(&mut vk, err, errlen) {
        if !vk.inst.is_null() {
            drop_instance(&mut vk);
        }
        return ptr::null_mut();
    }
    let sel = if device.is_null() {
        ""
    } else {
        // SAFETY: caller passes valid NUL-terminated string.
        unsafe { CStr::from_ptr(device) }.to_str().unwrap_or("")
    };
    let mut pr = Vec::with_capacity(MAXDEV);
    let old = sigs_block();
    let mut probe_err: [c_char; 256] = [0; 256];
    let n = probe_all(&vk, &mut pr, probe_err.as_mut_ptr(), probe_err.len());
    if n < 0 {
        vk.err = probe_err;
    }
    let pick = if n < 0 {
        -1
    } else {
        choose(&pr, sel, allow_software)
    };
    let mut ok = false;
    if n >= 0 && pick < 0 {
        let msg = if !sel.is_empty() {
            format!("no Vulkan device matches \"{sel}\"")
        } else {
            "no usable hardware Vulkan device (sift.gpu = on takes a software one)".to_owned()
        };
        write_cstr(&mut vk.err, &msg);
    } else if pick >= 0 && !pr[pick as usize].info.usable {
        let p = &pr[pick as usize];
        write_cstr(
            &mut vk.err,
            &format!(
                "\"{}\": {}",
                cstr_to_str(&p.info.name),
                cstr_to_str(&p.info.why)
            ),
        );
    } else if pick >= 0 {
        let p = &pr[pick as usize];
        let d = &p.info;
        vk.pd = p.pd;
        vk.props.set_timestamp_period(0.0);
        if let Some(f) = vk.fns.get_phys_props {
            // SAFETY: valid physical device and props struct.
            unsafe { f(vk.pd, &mut vk.props) };
        }
        let mut mp2 = VkPhysicalDeviceMemoryProperties2 {
            s_type: VK_STYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
            p_next: ptr::null_mut(),
            memory_properties: vk.mp,
        };
        if let Some(f) = vk.fns.get_phys_mem_props2 {
            // SAFETY: valid physical device and mp2.
            unsafe { f(vk.pd, &mut mp2) };
            vk.mp = mp2.memory_properties;
        }
        write_cstr(&mut vk.caps.name, cstr_to_str(&d.name));
        vk.caps.software = d.r#type == 4;
        vk.caps.ext_budget = p.budget;
        vk.caps.ext_pci = p.pcibus;
        vk.caps.subgroup_size = p.subgroup;
        vk.caps.shared_bytes = p.shared_bytes;
        vk.caps.pcie_gbps = d.pcie_gbps;
        vk.caps.vram_bytes = d.vram_bytes;
        vk.caps.pci_bus = d.pci_bus;
        vk.caps.pci_dev = d.pci_dev;
        vk.caps.uma = d.r#type == 1;
        for i in 0..vk.mp.memory_type_count.min(32) as usize {
            let mt = vk.mp.memory_types[i];
            let both = VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT | VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT;
            if (mt.property_flags & both) == both
                && (mt.heap_index as usize) < 16
                && vk.mp.memory_heaps[mt.heap_index as usize].size >= (512 << 20)
            {
                vk.caps.rebar = true;
            }
        }
        ok = pick_queues(&mut vk) && make_device(&mut vk, cache_bytes);
        vk.caps.vram_budget_free = heap_budget_free(&vk);
    }
    sigs_restore(&old);
    if !ok {
        let msg = cstr_to_str(&vk.err);
        write_cstr_ptr(
            err,
            errlen,
            if msg.is_empty() {
                "the Vulkan device cannot be opened"
            } else {
                msg
            },
        );
        let old2 = sigs_block();
        release_dev(&mut vk);
        sigs_restore(&old2);
        return ptr::null_mut();
    }
    vk.usable = true;
    vk.batch = 1;
    Box::into_raw(vk)
}

/// Reads back a decoded cached column for testing (`sift_vk_test_dcol`).
///
/// # Safety
/// `vk`, `k`, `vals`, and `valid` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_test_dcol(
    vk: *mut SiftVk,
    k: *const SiftVkKey,
    vals: *mut i64,
    valid: *mut u8,
) -> bool {
    // SAFETY: caller guarantees valid `vk` and `k`.
    let (v, key) = unsafe { (&mut *vk, &*k) };
    if !settle_all(v) {
        return false;
    }
    let Some(idx) = cache_find_idx(v, key) else {
        return false;
    };
    let d = v.ent[idx].desc;
    let nrows = d[5];
    let w = d[4];
    let base = (u64::from(d[3]) << 32) | u64::from(d[2]);
    let dw = if w != 0 {
        (nrows * w).div_ceil(8) * 2
    } else {
        0
    };
    let vw = if d[1] != SIFT_VK_DC_ALL_VALID && d[1] != SIFT_VK_DC_ALL_NULL {
        nrows.div_ceil(32)
    } else {
        0
    };
    let cp = VkBufferCopy {
        src_offset: u64::from(d[0]) * 4,
        dst_offset: 0,
        size: (u64::from(dw + vw + 2) * 4 + 7) & !7u64,
    };
    let ccb = v.slot[0].ccb;
    let fence = v.slot[0].fence;
    let bi = super::run::one_shot_begin_info();
    let si = super::run::one_shot_submit_info(&ccb);
    let (Some(reset_cb), Some(begin_cb), Some(copy_cb), Some(end_cb), Some(submit_cb)) = (
        v.fns.reset_cb,
        v.fns.begin_cb,
        v.fns.cmd_copy_buf,
        v.fns.end_cb,
        v.fns.queue_submit,
    ) else {
        return false;
    };
    // SAFETY: valid device and command buffer handles.
    unsafe {
        if reset_cb(ccb, 0) != VK_SUCCESS || begin_cb(ccb, &bi) != VK_SUCCESS {
            return false;
        }
        copy_cb(ccb, v.arena.b, v.rhost.b, 1, &cp);
        end_cb(ccb);
        if submit_cb(v.cq, 1, &si, fence) != VK_SUCCESS {
            return false;
        }
    }
    v.slot[0].busy = true;
    v.inflight = true;
    if !wait_slot(v, 0, None) {
        return false;
    }
    let m = v.rhost.map.cast::<u8>();
    // SAFETY: `v.rhost.map` holds decoded bytes and validity words copied above.
    unsafe {
        let vbits = if vw != 0 {
            m.add(dw as usize * 4).cast::<u32>()
        } else {
            ptr::null()
        };
        for r in 0..nrows as usize {
            let f = match w {
                1 => u64::from(*m.add(r)),
                2 => u64::from(*m.cast::<u16>().add(r)),
                4 => u64::from(*m.cast::<u32>().add(r)),
                8 => *m.cast::<u64>().add(r),
                _ => 0,
            };
            *vals.add(r) = base.wrapping_add(f) as i64;
            *valid.add(r) = if d[1] == SIFT_VK_DC_ALL_VALID {
                1
            } else if d[1] == SIFT_VK_DC_ALL_NULL {
                0
            } else {
                ((*vbits.add(r >> 5) >> (r & 31)) & 1) as u8
            };
        }
    }
    true
}
