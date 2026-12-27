//! Vulkan loader `dlopen`, device enumeration, PCIe link probing, and ranking (`agg/vk/dev.c`).

use crate::gpu::vk::abi;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::fs;

#[allow(unused_imports)]
use crate::gpu::vk::abi::*;
use crate::gpu::vk::mem::{cstr_to_str, sigs_block, sigs_restore, write_cstr, write_cstr_ptr};

pub const MAXDEV: usize = 16;

// ---- Device discovery, open, close (`agg/vk/dev.c`) ----

#[derive(Debug)]
pub struct Probe {
    pub pd: VkHandle,
    pub info: SiftVkDevInfo,
    pub budget: bool,
    pub pcibus: bool,
    pub subgroup: u32,
    pub shared_bytes: u32,
}

impl Default for Probe {
    fn default() -> Self {
        Self {
            pd: VK_NULL,
            info: SiftVkDevInfo {
                name: [0; 128],
                vendor: 0,
                device_id: 0,
                r#type: 0,
                pci: false,
                pci_domain: 0,
                pci_bus: 0,
                pci_dev: 0,
                pci_fn: 0,
                link_cur_gts: 0.0,
                link_max_gts: 0.0,
                link_cur_width: 0,
                link_max_width: 0,
                pcie_gbps: 0.0,
                vram_bytes: 0,
                usable: false,
                why: [0; 96],
            },
            budget: false,
            pcibus: false,
            subgroup: 0,
            shared_bytes: 0,
        }
    }
}

fn read_sysfs_f64(dir: &std::path::Path, file: &str) -> f64 {
    let Ok(s) = fs::read_to_string(dir.join(file)) else {
        return 0.0;
    };
    let tok = s.split_whitespace().next().unwrap_or("");
    tok.parse::<f64>().unwrap_or(0.0)
}

fn read_sysfs_u32(dir: &std::path::Path, file: &str) -> u32 {
    let Ok(s) = fs::read_to_string(dir.join(file)) else {
        return 0;
    };
    s.trim().parse::<u32>().unwrap_or(0)
}

fn link_gbps(gts: f64, width: u32) -> f64 {
    let coding = if gts <= 5.0 { 0.8 } else { 128.0 / 130.0 };
    gts * coding * f64::from(width) / 8.0 * 0.78
}

fn probe_link(d: &mut SiftVkDevInfo) {
    let dir = format!(
        "/sys/bus/pci/devices/{:04x}:{:02x}:{:02x}.{:x}",
        d.pci_domain, d.pci_bus, d.pci_dev, d.pci_fn
    );
    let Ok(real) = fs::canonicalize(dir) else {
        return;
    };
    d.link_cur_gts = read_sysfs_f64(&real, "current_link_speed");
    d.link_max_gts = read_sysfs_f64(&real, "max_link_speed");
    d.link_cur_width = read_sysfs_u32(&real, "current_link_width");
    d.link_max_width = read_sysfs_u32(&real, "max_link_width");
    let mut cap = d.link_max_gts.max(d.link_cur_gts);
    if let Some(parent) = real.parent() {
        let up = read_sysfs_f64(parent, "max_link_speed");
        if up > 0.0 && up < cap {
            cap = up;
        }
    }
    if cap > 0.0 && d.link_cur_width > 0 {
        d.pcie_gbps = link_gbps(cap, d.link_cur_width);
    }
}

fn type_rank(t: c_int) -> i32 {
    match t {
        2 => 0,
        1 => 1,
        3 => 2,
        _ => 3,
    }
}

fn better(a: &Probe, ia: usize, b: &Probe, ib: usize) -> bool {
    if a.info.usable != b.info.usable {
        return a.info.usable;
    }
    let (ra, rb) = (type_rank(a.info.r#type), type_rank(b.info.r#type));
    if ra != rb {
        return ra < rb;
    }
    let (ga, gb) = (a.info.vram_bytes >> 30, b.info.vram_bytes >> 30);
    if ga != gb {
        return ga > gb;
    }
    if a.info.pcie_gbps != b.info.pcie_gbps {
        return a.info.pcie_gbps > b.info.pcie_gbps;
    }
    ia < ib
}

fn bus_matches(d: &SiftVkDevInfo, sel: &str) -> bool {
    if !d.pci {
        return false;
    }
    let Some((b, dv)) = sel.split_once(':') else {
        return false;
    };
    let (Ok(bus), Ok(dev)) = (u32::from_str_radix(b, 16), u32::from_str_radix(dv, 16)) else {
        return false;
    };
    d.pci_bus == bus && d.pci_dev == dev
}

fn close_loader(vk: &mut SiftVk) {
    if !vk.lib.is_null() {
        // SAFETY: closes `dlopen` handle that created no Vulkan instance.
        unsafe { dlclose(vk.lib) };
    }
    vk.lib = ptr::null_mut();
    vk.fns.gipa = None;
}

macro_rules! load_inst_fn {
    ($gipa:expr, $inst:expr, $name:literal, $ty:ty) => {{
        #[allow(unused_unsafe)]
        let __r =
            unsafe { $gipa($inst, $name.as_ptr().cast::<c_char>()).map(|p| cast_vk_fn::<$ty>(p)) };
        __r
    }};
}

pub fn open_instance(vk: &mut SiftVk, err: *mut c_char, errlen: usize) -> bool {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        const LOADERS: [&CStr; 3] = [
            c"libvulkan.so.1",
            c"libvulkan.1.dylib",
            c"libMoltenVK.dylib",
        ];
        for l in LOADERS {
            if vk.lib.is_null() {
                vk.lib = dlopen(l.as_ptr(), RTLD_NOW | RTLD_LOCAL);
            }
        }
        if vk.lib.is_null() {
            let dl_msg = {
                let p = dlerror();
                if p.is_null() {
                    "unknown"
                } else {
                    CStr::from_ptr(p).to_str().unwrap_or("unknown")
                }
            };
            write_cstr_ptr(
                err,
                errlen,
                &format!("the Vulkan loader (libvulkan.so.1) cannot be loaded: {dl_msg}"),
            );
            return false;
        }
        let gipa: Option<PfnGetInstanceProcAddr> =
            dlsym_gipa(vk.lib, c"vkGetInstanceProcAddr".as_ptr());
        vk.fns.gipa = gipa;
        let create: Option<PfnCreateInstance> =
            gipa.and_then(|g| load_inst_fn!(g, VK_NULL, b"vkCreateInstance\0", PfnCreateInstance));
        let Some(create_fn) = create else {
            write_cstr_ptr(err, errlen, "the Vulkan loader has no vkCreateInstance");
            close_loader(vk);
            return false;
        };
        let app = VkApplicationInfo {
            s_type: VK_STYPE_APPLICATION_INFO,
            p_next: ptr::null(),
            p_application_name: c"pg_sift".as_ptr(),
            application_version: 0,
            p_engine_name: ptr::null(),
            engine_version: 0,
            api_version: VK_API_VERSION_1_2,
        };
        let ici = VkInstanceCreateInfo {
            s_type: VK_STYPE_INSTANCE_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            p_application_info: &app,
            enabled_layer_count: 0,
            pp_enabled_layer_names: ptr::null(),
            enabled_extension_count: 0,
            pp_enabled_extension_names: ptr::null(),
        };
        let old = sigs_block();
        let r = create_fn(&ici, ptr::null(), &mut vk.inst);
        if r != VK_SUCCESS {
            let msg = if r == VK_ERROR_INCOMPATIBLE_DRIVER {
                "no Vulkan driver is installed".to_owned()
            } else {
                format!("vkCreateInstance failed (VkResult {r})")
            };
            write_cstr_ptr(err, errlen, &msg);
        } else if let Some(g) = gipa {
            let inst = vk.inst;
            vk.fns.destroy_instance =
                load_inst_fn!(g, inst, b"vkDestroyInstance\0", abi::PfnDestroyInstance);
            vk.fns.enum_phys_devs = load_inst_fn!(
                g,
                inst,
                b"vkEnumeratePhysicalDevices\0",
                abi::PfnEnumPhysDevs
            );
            vk.fns.get_phys_props = load_inst_fn!(
                g,
                inst,
                b"vkGetPhysicalDeviceProperties\0",
                abi::PfnGetPhysProps
            );
            vk.fns.get_phys_props2 = load_inst_fn!(
                g,
                inst,
                b"vkGetPhysicalDeviceProperties2\0",
                abi::PfnGetPhysProps2
            );
            vk.fns.get_phys_feats2 = load_inst_fn!(
                g,
                inst,
                b"vkGetPhysicalDeviceFeatures2\0",
                abi::PfnGetPhysFeats2
            );
            vk.fns.get_phys_mem_props2 = load_inst_fn!(
                g,
                inst,
                b"vkGetPhysicalDeviceMemoryProperties2\0",
                abi::PfnGetPhysMemProps2
            );
            vk.fns.get_phys_qfp = load_inst_fn!(
                g,
                inst,
                b"vkGetPhysicalDeviceQueueFamilyProperties\0",
                abi::PfnGetPhysQfp
            );
            vk.fns.enum_dev_exts = load_inst_fn!(
                g,
                inst,
                b"vkEnumerateDeviceExtensionProperties\0",
                abi::PfnEnumDevExts
            );
            vk.fns.create_device =
                load_inst_fn!(g, inst, b"vkCreateDevice\0", abi::PfnCreateDevice);
            vk.fns.get_dev_proc_addr =
                load_inst_fn!(g, inst, b"vkGetDeviceProcAddr\0", abi::PfnGetDevProcAddr);
        }
        sigs_restore(&old);
        if r != VK_SUCCESS {
            close_loader(vk);
        }
        r == VK_SUCCESS
    }
}

fn has_ext(vk: &SiftVk, pd: VkHandle, name: &str) -> bool {
    let Some(enum_ext) = vk.fns.enum_dev_exts else {
        return false;
    };
    let mut n = 0u32;
    // SAFETY: queries extension count for physical device.
    unsafe { enum_ext(pd, ptr::null(), &mut n, ptr::null_mut()) };
    let mut ep = vec![
        VkExtensionProperties {
            extension_name: [0; 256],
            spec_version: 0,
        };
        n.max(1) as usize
    ];
    // SAFETY: populates extension list for physical device.
    unsafe { enum_ext(pd, ptr::null(), &mut n, ep.as_mut_ptr()) };
    ep[..n as usize]
        .iter()
        .any(|e| cstr_to_str(&e.extension_name) == name)
}

fn probe_device(vk: &SiftVk, pd: VkHandle, p: &mut Probe) {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        *p = Probe::default();
        p.pd = pd;
        p.pcibus = has_ext(vk, pd, "VK_EXT_pci_bus_info");
        p.budget = has_ext(vk, pd, "VK_EXT_memory_budget");

        let mut pci = VkPhysicalDevicePCIBusInfoPropertiesEXT {
            s_type: VK_STYPE_PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES_EXT,
            p_next: ptr::null_mut(),
            pci_domain: 0,
            pci_bus: 0,
            pci_device: 0,
            pci_function: 0,
        };
        let mut sg = VkPhysicalDeviceSubgroupProperties {
            s_type: VK_STYPE_PHYSICAL_DEVICE_SUBGROUP_PROPERTIES,
            p_next: if p.pcibus {
                (&raw mut pci).cast::<c_void>()
            } else {
                ptr::null_mut()
            },
            subgroup_size: 0,
            supported_stages: 0,
            supported_operations: 0,
            quad_operations_in_all_stages: 0,
        };
        let mut p2 = VkPhysicalDeviceProperties2Raw {
            s_type: VK_STYPE_PHYSICAL_DEVICE_PROPERTIES_2,
            p_next: (&raw mut sg).cast::<c_void>(),
            properties: VkPhysicalDevicePropertiesRaw::zeroed(),
        };
        let mut f11 = VkPhysicalDeviceVulkan11FeaturesRaw::zeroed(ptr::null_mut());
        let mut f12 = VkPhysicalDeviceVulkan12FeaturesRaw::zeroed((&raw mut f11).cast::<c_void>());
        let mut f2 = VkPhysicalDeviceFeatures2Raw::zeroed((&raw mut f12).cast::<c_void>());

        if let Some(f) = vk.fns.get_phys_props2 {
            f(pd, &mut p2);
        }
        if let Some(f) = vk.fns.get_phys_feats2 {
            f(pd, &mut f2);
        }

        let d = &mut p.info;
        let raw_name = p2.properties.device_name();
        let nul = raw_name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(raw_name.len());
        let name_str = core::str::from_utf8(&raw_name[..nul]).unwrap_or("");
        write_cstr(&mut d.name, name_str);
        d.vendor = p2.properties.vendor_id();
        d.device_id = p2.properties.device_id();
        d.r#type = match p2.properties.device_type() {
            VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU => 2,
            VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU => 1,
            VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU => 3,
            _ => 4,
        };
        p.subgroup = sg.subgroup_size;
        p.shared_bytes = p2.properties.max_compute_shared_memory_size();
        if p.pcibus {
            d.pci = true;
            d.pci_domain = pci.pci_domain;
            d.pci_bus = pci.pci_bus;
            d.pci_dev = pci.pci_device;
            d.pci_fn = pci.pci_function;
            if d.r#type == 2 {
                probe_link(d);
            }
        }
        let mut mp2 = VkPhysicalDeviceMemoryProperties2 {
            s_type: VK_STYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
            p_next: ptr::null_mut(),
            memory_properties: VkPhysicalDeviceMemoryProperties {
                memory_type_count: 0,
                memory_types: [VkMemoryType::default(); 32],
                memory_heap_count: 0,
                memory_heaps: [VkMemoryHeap::default(); 16],
            },
        };
        if let Some(f) = vk.fns.get_phys_mem_props2 {
            f(pd, &mut mp2);
        }
        for i in 0..mp2.memory_properties.memory_heap_count.min(16) as usize {
            let h = &mp2.memory_properties.memory_heaps[i];
            if (h.flags & VK_MEMORY_HEAP_DEVICE_LOCAL_BIT) != 0 && h.size > d.vram_bytes {
                d.vram_bytes = h.size;
            }
        }
        d.usable = true;
        if p2.properties.api_version() < VK_API_VERSION_1_2 {
            write_cstr(&mut d.why, "Vulkan 1.2 is needed");
            d.usable = false;
        } else if !f2.shader_int64()
            || !f2.shader_float64()
            || !f2.shader_int16()
            || !f12.shader_buffer_int64_atomics()
            || !f12.shader_shared_int64_atomics()
            || !f12.storage_buffer_8bit()
            || !f11.storage_buffer_16bit()
            || !f12.shader_int8()
            || !f12.shader_subgroup_extended_types()
        {
            write_cstr(
                &mut d.why,
                "no 64-bit shader arithmetic and atomics, 8 and 16 bit storage or extended subgroup types",
            );
            d.usable = false;
        } else if (sg.supported_operations & VK_SUBGROUP_FEATURE_ARITHMETIC_BIT) == 0
            || (sg.supported_operations & VK_SUBGROUP_FEATURE_BALLOT_BIT) == 0
            || (sg.supported_stages & VK_SHADER_STAGE_COMPUTE_BIT) == 0
        {
            write_cstr(
                &mut d.why,
                "no subgroup arithmetic and ballot in compute shaders",
            );
            d.usable = false;
        } else if sg.subgroup_size < 16 {
            write_cstr(
                &mut d.why,
                &format!(
                    "subgroups of {} invocations, below the 16 of the kernels",
                    sg.subgroup_size
                ),
            );
            d.usable = false;
        } else if p2.properties.max_compute_work_group_size_x() < 256
            || p2.properties.max_compute_shared_memory_size() < 32768
            || p2.properties.max_per_stage_descriptor_storage_buffers() < 12
            || p2.properties.max_push_constants_size() < 16
            || p2.properties.max_storage_buffer_range() < (64 << 20)
        {
            write_cstr(&mut d.why, "below the limits of the kernels");
            d.usable = false;
        }
    }
}

pub fn choose(pr: &[Probe], sel: &str, allow_software: bool) -> i32 {
    let mut best: Option<usize> = None;
    let all_digits = !sel.is_empty() && sel.bytes().all(|b| b.is_ascii_digit());
    let sel_lower = sel.to_ascii_lowercase();
    for (i, item) in pr.iter().enumerate() {
        if all_digits {
            if sel.parse::<usize>().ok() == Some(i) {
                return i as i32;
            }
        } else if !sel.is_empty() && sel.contains(':') {
            if bus_matches(&item.info, sel) {
                return i as i32;
            }
        } else if !sel.is_empty() {
            if cstr_to_str(&item.info.name)
                .to_ascii_lowercase()
                .contains(&sel_lower)
            {
                return i as i32;
            }
        } else if (item.info.r#type != 4 || allow_software)
            && item.info.usable
            && best.is_none_or(|b| better(item, i, &pr[b], b))
        {
            best = Some(i);
        }
    }
    if !sel.is_empty() {
        -1
    } else {
        best.map_or(-1, |i| i as i32)
    }
}

pub fn probe_all(vk: &SiftVk, pr: &mut Vec<Probe>, err: *mut c_char, errlen: usize) -> i32 {
    let Some(enum_pd) = vk.fns.enum_phys_devs else {
        write_cstr_ptr(err, errlen, "no Vulkan device");
        return -1;
    };
    let mut n = 0u32;
    // SAFETY: queries physical device count.
    let r = unsafe { enum_pd(vk.inst, &mut n, ptr::null_mut()) };
    if r != VK_SUCCESS || n == 0 {
        write_cstr_ptr(err, errlen, "no Vulkan device");
        return -1;
    }
    let n = n.min(MAXDEV as u32);
    let mut pd = [VK_NULL; MAXDEV];
    let mut cnt = n;
    // SAFETY: fills up to `MAXDEV` physical device handles.
    if unsafe { enum_pd(vk.inst, &mut cnt, pd.as_mut_ptr()) } < 0 {
        write_cstr_ptr(err, errlen, "vkEnumeratePhysicalDevices failed");
        return -1;
    }
    pr.clear();
    for &dev in &pd[..cnt as usize] {
        let mut p = Probe::default();
        probe_device(vk, dev, &mut p);
        pr.push(p);
    }
    cnt as i32
}

pub fn drop_instance(vk: &mut SiftVk) {
    let old = sigs_block();
    if !vk.inst.is_null()
        && let Some(f) = vk.fns.destroy_instance
    {
        // SAFETY: destroys live Vulkan instance.
        unsafe { f(vk.inst, ptr::null()) };
    }
    vk.inst = VK_NULL;
    sigs_restore(&old);
}

/// Enumerates and ranks Vulkan devices (`sift_vk_list_devices`).
///
/// # Safety
/// `out` (when `max > 0`), `chosen` (if non-null), `device` (if non-null), and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_list_devices(
    out: *mut SiftVkDevInfo,
    max: c_int,
    chosen: *mut c_int,
    device: *const c_char,
    allow_software: bool,
    err: *mut c_char,
    errlen: usize,
) -> c_int {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut vk = SiftVk::new_zeroed();
        if !open_instance(&mut vk, err, errlen) {
            if !vk.inst.is_null() {
                drop_instance(&mut vk);
            }
            return -1;
        }
        let mut pr = Vec::with_capacity(MAXDEV);
        let old = sigs_block();
        let n = probe_all(&vk, &mut pr, err, errlen);
        sigs_restore(&old);
        if n >= 0 {
            let copy_n = (n as usize).min(max.max(0) as usize);
            for (i, item) in pr[..copy_n].iter().enumerate() {
                *out.add(i) = item.info;
            }
            if !chosen.is_null() {
                let sel = if device.is_null() {
                    ""
                } else {
                    CStr::from_ptr(device).to_str().unwrap_or("")
                };
                *chosen = choose(&pr, sel, allow_software);
            }
        }
        drop_instance(&mut vk);
        n
    }
}
