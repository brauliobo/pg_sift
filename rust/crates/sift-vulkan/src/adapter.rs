//! The devices of the system: which of them can run the kernels, and which one a session takes.
use crate::driver::{Adapter, BINDINGS, Instance, Quiet};
use crate::sys::*;
use core::cmp::Reverse;
use sift_gpu::job::Fault;
use sift_gpu::vk_consts::{SIFT_VK_SUBGROUP_MIN, SIFT_VK_WG};
use std::fs;
use std::path::Path;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Kind {
    Discrete,
    Integrated,
    Virtual,
    Software,
}
/// A device that Vulkan knows.
#[derive(Clone, Debug)]
pub struct Found {
    pub(crate) adapter: Adapter,
    pub name: String,
    pub kind: Kind,
    /// The bus and the device on it.
    pub bus: Option<(u32, u32)>,
    pub memory: u64,
    /// What the link to the host carries; 0 when it is not known.
    pub link_gbps: f64,
    /// Why the kernels cannot run on it.
    pub refused: Option<String>,
}
/// The first word of a file of the system, as a number.
fn number(file: &Path) -> f64 {
    let text = fs::read_to_string(file).unwrap_or_default();
    text.split_whitespace().next().and_then(|word| word.parse().ok()).unwrap_or(0.0)
}
/// What the link of a device carries: at the speed that it reaches when it works, which the bridge above it may limit.
fn link_gbps(bus: &VkPhysicalDevicePCIBusInfoPropertiesEXT) -> f64 {
    let (domain, number_of_bus, device, function) = (bus.pciDomain, bus.pciBus, bus.pciDevice, bus.pciFunction);
    let device = format!("/sys/bus/pci/devices/{domain:04x}:{number_of_bus:02x}:{device:02x}.{function:x}");
    let Ok(device) = fs::canonicalize(device) else {
        return 0.0;
    };
    let speed = number(&device.join("max_link_speed")).max(number(&device.join("current_link_speed")));
    let bridge = device.parent().map_or(0.0, |bridge| number(&bridge.join("max_link_speed")));
    let speed = if bridge > 0.0 { speed.min(bridge) } else { speed };
    let coding = if speed <= 5.0 { 0.8 } else { 128.0 / 130.0 };
    speed * coding * number(&device.join("current_link_width")) / 8.0 * 0.78
}
/// Why the kernels cannot run on a device.
fn refusal(adapter: &Adapter) -> Option<String> {
    let (limits, subgroup) = (&adapter.properties.limits, &adapter.subgroup);
    let (base, v11, v12) = (&adapter.features, &adapter.features_1_1, &adapter.features_1_2);
    let features = [
        base.shaderInt64,
        base.shaderFloat64,
        base.shaderInt16,
        v11.storageBuffer16BitAccess,
        v12.storageBuffer8BitAccess,
        v12.shaderBufferInt64Atomics,
        v12.shaderSharedInt64Atomics,
        v12.shaderInt8,
        v12.shaderSubgroupExtendedTypes,
    ];
    let operations = VK_SUBGROUP_FEATURE_ARITHMETIC_BIT | VK_SUBGROUP_FEATURE_BALLOT_BIT;
    if adapter.properties.apiVersion < VK_API_VERSION_1_2 {
        Some("Vulkan 1.2 is needed".into())
    } else if features.contains(&VK_FALSE) {
        Some("no 64-bit shader arithmetic and atomics, 8 and 16 bit storage or extended subgroup types".into())
    } else if subgroup.supportedOperations & operations != operations
        || subgroup.supportedStages & VK_SHADER_STAGE_COMPUTE_BIT == 0
    {
        Some("no subgroup arithmetic and ballot in compute shaders".into())
    } else if adapter.narrowest < SIFT_VK_SUBGROUP_MIN {
        let narrowest = adapter.narrowest;
        Some(format!("subgroups of {narrowest} invocations, below the {SIFT_VK_SUBGROUP_MIN} of the kernels"))
    } else if limits.maxComputeWorkGroupSize[0] < SIFT_VK_WG
        || limits.maxComputeSharedMemorySize < 32768
        || limits.maxPerStageDescriptorStorageBuffers < BINDINGS as u32
        || limits.maxPushConstantsSize < 16
        || limits.maxStorageBufferRange < 64 << 20
    {
        Some("below the limits of the kernels".into())
    } else {
        None
    }
}
impl Found {
    fn new(adapter: Adapter) -> Self {
        let kind = match adapter.properties.deviceType {
            VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU => Kind::Discrete,
            VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU => Kind::Integrated,
            VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU => Kind::Virtual,
            _ => Kind::Software,
        };
        Self {
            name: adapter.name(),
            kind,
            bus: adapter.bus.map(|bus| (bus.pciBus, bus.pciDevice)),
            memory: adapter.own_heap().map_or(0, |(_, bytes)| bytes),
            link_gbps: adapter.bus.filter(|_| kind == Kind::Discrete).map_or(0.0, |bus| link_gbps(&bus)),
            refused: refusal(&adapter),
            adapter,
        }
    }
}
/// The devices of the system in the order of the driver, and the connection to it.
pub fn list() -> Result<Vec<Found>, Fault> {
    let _quiet = Quiet::new();
    Ok(Instance::open()?.adapters()?.into_iter().map(Found::new).collect())
}
/// The device that `selector` names: its number, a part of its name, or its bus and device as `0a:00`. Without one the best
/// that can run the kernels, a software one only when `software` allows it.
pub fn choose<'a>(found: &'a [Found], selector: &str, software: bool) -> Option<&'a Found> {
    if selector.is_empty() {
        let fit = found.iter().filter(|d| d.refused.is_none() && (software || d.kind != Kind::Software));
        return fit.min_by(|a, b| {
            let rank = |d: &Found| (d.kind, Reverse(d.memory >> 30));
            rank(a).cmp(&rank(b)).then(b.link_gbps.total_cmp(&a.link_gbps))
        });
    }
    if selector.bytes().all(|byte| byte.is_ascii_digit()) {
        return found.get(selector.parse::<usize>().ok()?);
    }
    if let Some((bus, device)) = selector.split_once(':') {
        let hex = |digits| u32::from_str_radix(digits, 16).ok();
        let bus = (hex(bus)?, hex(device)?);
        return found.iter().find(|d| d.bus == Some(bus));
    }
    let selector = selector.to_ascii_lowercase();
    found.iter().find(|d| d.name.to_ascii_lowercase().contains(&selector))
}
/// Why `auto` finds no device that it may take.
pub fn why_none(selector: &str) -> Option<String> {
    match list() {
        Err(fault) => Some(fault.why),
        Ok(found) => {
            let none = choose(&found, selector, false).is_none();
            none.then(|| "no Vulkan device that sift.gpu = auto may use".into())
        }
    }
}
