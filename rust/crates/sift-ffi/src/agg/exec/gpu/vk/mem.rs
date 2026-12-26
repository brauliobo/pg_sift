//! Vulkan device memory, buffers, host accounting, seat lifecycle, and float-sum checks
//! replacing `src/agg/vk/{mem,fin,seat}.c` and accessor hooks in `test.c`.

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use crate::agg::exec::gpu::vk::abi::{
    Buf, CLOCK_MONOTONIC, K_DEVICE, K_HOST, K_REBAR, SIFT_VK_AK_SUM_F, SIFT_VK_DENSE,
    SIFT_VK_FIN_GROUPS, SIFT_VK_FIN_TOPK, SIFT_VK_HASH, SIFT_VK_HOST_MAX_BYTES, SIFT_VK_LOST,
    SIFT_VK_RETRY_MS, SIFT_VK_TIMEOUT, SIFT_VK_UNGROUPED, SIG_BLOCK, SIG_SETMASK, SiftVk,
    SiftVkCaps, SiftVkJob, SiftVkResult, SiftVkSeat, SigSet, Timespec, VK_ERROR_DEVICE_LOST,
    VK_MEMORY_HEAP_DEVICE_LOCAL_BIT, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
    VK_MEMORY_PROPERTY_HOST_CACHED_BIT, VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
    VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, VK_NULL, VK_SHARING_MODE_CONCURRENT,
    VK_SHARING_MODE_EXCLUSIVE, VK_STYPE_BUFFER_CREATE_INFO, VK_STYPE_MEMORY_ALLOCATE_INFO,
    VK_STYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT,
    VK_STYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2, VK_SUCCESS, VK_WHOLE_SIZE, VkBufferCreateInfo,
    VkMemoryAllocateInfo, VkMemoryRequirements, VkPhysicalDeviceMemoryBudgetPropertiesEXT,
    VkPhysicalDeviceMemoryProperties2, VkResult, clock_gettime, pthread_sigmask, sigfillset,
};
use crate::agg::exec::gpu::vk::cache::sift_vk_set_cache;
use crate::agg::exec::gpu::vk::dev::{sift_vk_close, sift_vk_open};

pub fn write_cstr(dst: &mut [c_char], msg: &str) {
    if dst.is_empty() {
        return;
    }
    let bytes = msg.as_bytes();
    let n = bytes.len().min(dst.len() - 1);
    for (i, &b) in bytes[..n].iter().enumerate() {
        dst[i] = b as c_char;
    }
    dst[n] = 0;
}

pub(crate) fn write_cstr_ptr(dst: *mut c_char, len: usize, msg: &str) {
    if dst.is_null() || len == 0 {
        return;
    }
    // SAFETY: caller provides writable `dst[..len]`.
    let slice = unsafe { core::slice::from_raw_parts_mut(dst, len) };
    write_cstr(slice, msg);
}

pub fn cstr_to_str(buf: &[c_char]) -> &str {
    let bytes: &[u8] =
        // SAFETY: `c_char` and `u8` have identical size and alignment.
        unsafe { core::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), buf.len()) };
    let nul = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    core::str::from_utf8(&bytes[..nul]).unwrap_or("")
}

pub fn fail(vk: &mut SiftVk, what: &str, r: VkResult) -> bool {
    write_cstr(&mut vk.err, &format!("{what} failed (VkResult {r})"));
    if r == VK_ERROR_DEVICE_LOST {
        vk.lost = true;
    }
    false
}

pub fn now_ms() -> f64 {
    let mut ts = Timespec::default();
    // SAFETY: `clock_gettime` writes a valid `Timespec`.
    unsafe {
        clock_gettime(CLOCK_MONOTONIC, &mut ts);
    }
    (ts.tv_sec as f64) * 1e3 + (ts.tv_nsec as f64) / 1e6
}

pub fn sigs_block() -> SigSet {
    let mut all = SigSet::zeroed();
    let mut old = SigSet::zeroed();
    // SAFETY: standard POSIX signal mask calls on stack-allocated `SigSet`.
    unsafe {
        sigfillset(&mut all);
        pthread_sigmask(SIG_BLOCK, &all, &mut old);
    }
    old
}

pub fn sigs_restore(old: &SigSet) {
    // SAFETY: restores signal mask saved by `sigs_block`.
    unsafe {
        pthread_sigmask(SIG_SETMASK, old, ptr::null_mut());
    }
}

pub fn account(vk: &mut SiftVk, delta: i64) {
    vk.accounted = vk.accounted.wrapping_add(delta);
    if let Some(f) = vk.account_fn {
        // SAFETY: caller registered `account_fn` and `account_arg` via `sift_vk_set_account`.
        unsafe { f(vk.account_arg, delta) };
    }
}

pub fn account_job_host(vk: &mut SiftVk, delta: i64) {
    if delta == 0 {
        return;
    }
    if delta < 0 && delta.unsigned_abs() > vk.job_host_bytes {
        vk.job_host_bytes = 0;
    } else {
        vk.job_host_bytes = (vk.job_host_bytes as i64).wrapping_add(delta) as u64;
    }
    account(vk, delta);
}

pub fn job_host_budget(vk: &SiftVk, job: Option<&SiftVkJob>) -> u64 {
    if let Some(j) = job
        && j.host_budget > 0
    {
        return j.host_budget;
    }
    if vk.host_budget > 0 {
        return vk.host_budget;
    }
    SIFT_VK_HOST_MAX_BYTES
}

pub fn host_alloc_fits(vk: &SiftVk, job: Option<&SiftVkJob>, need: u64, replacing: u64) -> bool {
    let budget = job_host_budget(vk, job);
    let base = vk.job_host_bytes.saturating_sub(replacing);
    need <= budget && base <= budget - need
}

fn memtype(vk: &SiftVk, bits: u32, want: u32, avoid: u32) -> i32 {
    for i in 0..vk.mp.memory_type_count.min(32) {
        let f = vk.mp.memory_types[i as usize].property_flags;
        if (bits & (1u32 << i)) != 0 && (f & want) == want && (f & avoid) == 0 {
            return i as i32;
        }
    }
    -1
}

pub fn heap_budget_free(vk: &SiftVk) -> u64 {
    let mut heap_size = 0u64;
    let mut heap = u32::MAX;
    for i in 0..vk.mp.memory_heap_count.min(16) {
        let h = &vk.mp.memory_heaps[i as usize];
        if (h.flags & VK_MEMORY_HEAP_DEVICE_LOCAL_BIT) != 0 && h.size > heap_size {
            heap = i;
            heap_size = h.size;
        }
    }
    if heap == u32::MAX {
        return 0;
    }
    if !vk.caps.ext_budget {
        return (heap_size / 4) * 3;
    }
    let mut bud = VkPhysicalDeviceMemoryBudgetPropertiesEXT {
        s_type: VK_STYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT,
        p_next: ptr::null_mut(),
        heap_budget: [0; 16],
        heap_usage: [0; 16],
    };
    let mut mp2 = VkPhysicalDeviceMemoryProperties2 {
        s_type: VK_STYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
        p_next: (&raw mut bud).cast::<c_void>(),
        memory_properties: vk.mp,
    };
    if let Some(f) = vk.fns.get_phys_mem_props2 {
        // SAFETY: `vk.pd` and `mp2` are valid Vulkan handles/structs.
        unsafe { f(vk.pd, &mut mp2) };
    }
    let b = bud.heap_budget[heap as usize];
    let u = bud.heap_usage[heap as usize];
    b.saturating_sub(u)
}

pub fn buf_free(vk: &mut SiftVk, b: &mut Buf) {
    if b.host {
        account(vk, -(b.size as i64));
    }
    if !b.map.is_null()
        && let Some(f) = vk.fns.unmap_mem
    {
        // SAFETY: valid device and mapped memory handle.
        unsafe { f(vk.dev, b.m) };
    }
    crate::agg::exec::gpu::vk::pipe::destroy_vk_obj(vk.dev, &mut b.b, vk.fns.destroy_buffer);
    crate::agg::exec::gpu::vk::pipe::destroy_vk_obj(vk.dev, &mut b.m, vk.fns.free_mem);
    *b = Buf::default();
}

pub fn buf_new(vk: &mut SiftVk, b: &mut Buf, size: u64, usage: u32, kind: i32) -> bool {
    *b = Buf::default();
    let fams = [vk.cf, vk.tf];
    let bi = VkBufferCreateInfo {
        s_type: VK_STYPE_BUFFER_CREATE_INFO,
        p_next: ptr::null(),
        flags: 0,
        size,
        usage,
        sharing_mode: if vk.split_queues {
            VK_SHARING_MODE_CONCURRENT
        } else {
            VK_SHARING_MODE_EXCLUSIVE
        },
        queue_family_index_count: if vk.split_queues { 2 } else { 0 },
        p_queue_family_indices: if vk.split_queues {
            fams.as_ptr()
        } else {
            ptr::null()
        },
    };
    let Some(create_buf) = vk.fns.create_buffer else {
        return false;
    };
    // SAFETY: valid Vulkan device and `VkBufferCreateInfo`.
    let r = unsafe { create_buf(vk.dev, &bi, ptr::null(), &mut b.b) };
    if r != VK_SUCCESS {
        return fail(vk, "vkCreateBuffer", r);
    }

    let mut mr = VkMemoryRequirements::default();
    if let Some(get_req) = vk.fns.get_buf_mem_req {
        // SAFETY: valid device and buffer handle.
        unsafe { get_req(vk.dev, b.b, &mut mr) };
    }

    let hv = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    let dl = VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;
    let t = if kind == K_DEVICE {
        let mut x = memtype(
            vk,
            mr.memory_type_bits,
            dl,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT,
        );
        if x < 0 {
            x = memtype(vk, mr.memory_type_bits, dl, 0);
        }
        x
    } else if kind == K_REBAR {
        let mut x = memtype(vk, mr.memory_type_bits, hv | dl, 0);
        if x < 0 {
            x = memtype(vk, mr.memory_type_bits, hv, dl);
        }
        if x < 0 {
            x = memtype(vk, mr.memory_type_bits, hv, 0);
        }
        x
    } else if kind == K_HOST {
        let mut x = memtype(vk, mr.memory_type_bits, hv, dl);
        if x < 0 {
            x = memtype(vk, mr.memory_type_bits, hv, 0);
        }
        x
    } else {
        let mut x = memtype(
            vk,
            mr.memory_type_bits,
            hv | VK_MEMORY_PROPERTY_HOST_CACHED_BIT,
            0,
        );
        if x < 0 {
            x = memtype(vk, mr.memory_type_bits, hv, dl);
        }
        if x < 0 {
            x = memtype(vk, mr.memory_type_bits, hv, 0);
        }
        x
    };

    if t < 0 {
        write_cstr(
            &mut vk.err,
            &format!("no memory type for a buffer of kind {kind}"),
        );
        buf_free(vk, b);
        return false;
    }

    let ma = VkMemoryAllocateInfo {
        s_type: VK_STYPE_MEMORY_ALLOCATE_INFO,
        p_next: ptr::null(),
        allocation_size: mr.size,
        memory_type_index: t as u32,
    };
    let Some(alloc_mem) = vk.fns.alloc_mem else {
        buf_free(vk, b);
        return false;
    };
    // SAFETY: valid device and `VkMemoryAllocateInfo`.
    let r = unsafe { alloc_mem(vk.dev, &ma, ptr::null(), &mut b.m) };
    if r != VK_SUCCESS {
        b.m = VK_NULL;
        buf_free(vk, b);
        return fail(vk, "vkAllocateMemory", r);
    }

    let Some(bind_mem) = vk.fns.bind_buf_mem else {
        buf_free(vk, b);
        return false;
    };
    // SAFETY: valid device, buffer, and memory handle.
    let mut r = unsafe { bind_mem(vk.dev, b.b, b.m, 0) };
    let props = vk.mp.memory_types[t as usize].property_flags;
    if r == VK_SUCCESS
        && (props & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT) != 0
        && kind != K_DEVICE
        && let Some(map_mem) = vk.fns.map_mem
    {
        // SAFETY: mapping host-visible memory.
        r = unsafe { map_mem(vk.dev, b.m, 0, VK_WHOLE_SIZE, 0, &mut b.map) };
    }
    if r != VK_SUCCESS {
        buf_free(vk, b);
        return fail(vk, "binding a buffer", r);
    }
    b.size = size;
    b.host = (props & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT) == 0;
    if b.host {
        account(vk, b.size as i64);
    }
    true
}

// ---- Exported accessors & fin.c / seat.c ----

/// Sets per-job host memory budget (`sift_vk_set_host_budget`).
///
/// # Safety
/// `vk` must be null or a valid `SiftVk` pointer.
pub unsafe extern "C" fn sift_vk_set_host_budget(vk: *mut SiftVk, bytes: u64) {
    // SAFETY: checked non-null.
    if let Some(v) = unsafe { vk.as_mut() } {
        v.host_budget = bytes;
    }
}

/// Returns the last error string (`sift_vk_error`).
///
/// # Safety
/// `vk` must be null or a valid `SiftVk` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_error(vk: *const SiftVk) -> *const c_char {
    // SAFETY: checked non-null.
    match unsafe { vk.as_ref() } {
        Some(v) => v.err.as_ptr(),
        None => c"".as_ptr(),
    }
}

/// Returns device capabilities (`sift_vk_caps`).
///
/// # Safety
/// `vk` must be a valid non-null `SiftVk` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_caps(vk: *const SiftVk) -> *const SiftVkCaps {
    // SAFETY: caller guarantees valid `vk`.
    unsafe { &raw const (*vk).caps }
}

/// Returns whether the device is usable (`sift_vk_usable`).
///
/// # Safety
/// `vk` must be null or a valid `SiftVk` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_usable(vk: *const SiftVk) -> bool {
    // SAFETY: checked non-null.
    unsafe { vk.as_ref() }.is_some_and(|v| v.usable && !v.lost)
}

/// Registers host-memory accounting callback (`sift_vk_set_account`).
///
/// # Safety
/// `vk` must be a valid non-null `SiftVk` pointer.
pub(crate) unsafe extern "C" fn sift_vk_set_account(
    vk: *mut SiftVk,
    fn_cb: Option<unsafe extern "C" fn(*mut c_void, i64)>,
    arg: *mut c_void,
) {
    // SAFETY: caller guarantees valid `vk`.
    let v = unsafe { &mut *vk };
    if let Some(old) = v.account_fn
        && v.accounted != 0
    {
        // SAFETY: invokes previously registered callback.
        unsafe { old(v.account_arg, -v.accounted) };
    }
    v.account_fn = fn_cb;
    v.account_arg = arg;
    if let Some(new_fn) = fn_cb
        && v.accounted != 0
    {
        // SAFETY: invokes newly registered callback.
        unsafe { new_fn(arg, v.accounted) };
    }
}

/// Injects device-lost or timeout failure for testing (`sift_vk_test_inject`).
///
/// # Safety
/// `vk` must be a valid non-null `SiftVk` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_test_inject(vk: *mut SiftVk, status: u32) {
    // SAFETY: caller guarantees valid `vk`.
    let v = unsafe { &mut *vk };
    v.test_lost = status == SIFT_VK_LOST;
    v.test_timeout = status == SIFT_VK_TIMEOUT;
}

/// Disables fast specialized kernels for testing (`sift_vk_test_nofast`).
///
/// # Safety
/// `vk` must be a valid non-null `SiftVk` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_test_nofast(vk: *mut SiftVk, on: bool) {
    // SAFETY: caller guarantees valid `vk`.
    unsafe { (*vk).no_fast = on };
}

/// Enables descriptor-table verification for testing (`sift_vk_test_verify_tabs`).
///
/// # Safety
/// `vk` must be a valid non-null `SiftVk` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_test_verify_tabs(vk: *mut SiftVk, on: bool) {
    // SAFETY: caller guarantees valid `vk`.
    unsafe { (*vk).verify_tabs = on };
}

unsafe fn sums_finite_range(
    job: &SiftVkJob,
    acc: *const i64,
    groups: u32,
    first: u32,
    stride: u32,
) -> bool {
    for g in 0..u64::from(groups) {
        for i in 0..job.naggs {
            if job.agg[i as usize].kind != SIFT_VK_AK_SUM_F {
                continue;
            }
            let off = (g * u64::from(stride) + u64::from(first) + 3 * u64::from(i)) as usize;
            // SAFETY: caller guarantees `acc` holds `groups * stride` `i64` words.
            let bits = unsafe { *acc.add(off) } as u64;
            if !f64::from_bits(bits).is_finite() {
                return false;
            }
        }
    }
    true
}

/// Verifies all float sums in a Vulkan result are finite (`sift_vk_sums_finite`).
///
/// # Safety
/// `job` and `res` must be valid non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_sums_finite(
    job: *const SiftVkJob,
    res: *const SiftVkResult,
) -> bool {
    // SAFETY: caller guarantees valid `job` and `res`.
    let (j, r) = unsafe { (&*job, &*res) };
    if r.acc.is_null() || r.ngroups == 0 {
        return true;
    }
    if j.mode == SIFT_VK_UNGROUPED || j.mode == SIFT_VK_DENSE {
        // SAFETY: `r.acc` covers `r.ngroups * (1 + 3 * j.naggs)`.
        return unsafe { sums_finite_range(j, r.acc, r.ngroups, 1, 1 + 3 * j.naggs) };
    }
    if j.mode == SIFT_VK_HASH && (j.finish == SIFT_VK_FIN_GROUPS || j.finish == SIFT_VK_FIN_TOPK) {
        // SAFETY: `r.acc` covers `r.ngroups * r.rec_words`.
        return unsafe { sums_finite_range(j, r.acc, r.ngroups, j.nkeys + 2, r.rec_words) };
    }
    true
}

/// Follows requested Vulkan device settings on a seat (`sift_vk_seat_follow`).
///
/// # Safety
/// `seat` and `device` must be valid pointers.
pub(crate) unsafe extern "C" fn sift_vk_seat_follow(
    seat: *mut SiftVkSeat,
    device: *const c_char,
    software: bool,
    cache_bytes: u64,
) -> *mut SiftVk {
    // SAFETY: caller guarantees valid `seat` and C string `device`.
    let s = unsafe { &mut *seat };
    // SAFETY: caller passes valid NUL-terminated `device`.
    let dev_str = unsafe { CStr::from_ptr(device) }.to_str().unwrap_or("");
    let cur_dev = cstr_to_str(&s.device);

    if !s.vk.is_null() {
        // SAFETY: `s.vk` is valid when non-null.
        let usable = unsafe { sift_vk_usable(s.vk) };
        if !usable || cur_dev != dev_str || (software && !s.software) {
            // SAFETY: closes stale seat device.
            unsafe { sift_vk_seat_close(seat) };
        }
    }
    if s.vk.is_null() {
        if s.failed_ms > 0.0
            && s.software == software
            && cstr_to_str(&s.device) == dev_str
            && now_ms() - s.failed_ms < SIFT_VK_RETRY_MS
        {
            return ptr::null_mut();
        }
        // SAFETY: opens Vulkan device with seat's error buffer.
        s.vk = unsafe {
            sift_vk_open(
                device,
                software,
                cache_bytes,
                s.err.as_mut_ptr(),
                s.err.len(),
            )
        };
        write_cstr(&mut s.device, dev_str);
        s.software = software;
        s.failed_ms = if s.vk.is_null() { now_ms() } else { 0.0 };
        if s.vk.is_null() {
            return ptr::null_mut();
        }
        s.cache_bytes = cache_bytes;
        s.opens = s.opens.wrapping_add(1);
    } else if cache_bytes != s.cache_bytes {
        // SAFETY: resizes cache on live device.
        if unsafe { sift_vk_set_cache(s.vk, cache_bytes) } {
            s.cache_bytes = cache_bytes;
        }
    }
    s.vk
}

/// Closes a seat's Vulkan device (`sift_vk_seat_close`).
///
/// # Safety
/// `seat` must be a valid non-null pointer.
pub(crate) unsafe extern "C" fn sift_vk_seat_close(seat: *mut SiftVkSeat) {
    // SAFETY: caller guarantees valid `seat`.
    let s = unsafe { &mut *seat };
    // SAFETY: closes device handle if non-null.
    unsafe { sift_vk_close(s.vk) };
    s.vk = ptr::null_mut();
    s.cache_bytes = 0;
}
