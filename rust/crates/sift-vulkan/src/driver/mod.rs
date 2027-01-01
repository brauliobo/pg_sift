//! The calls into Vulkan. The unsafe code of this crate is here and in the declarations: the types own what they make,
//! check the bounds of what they record, and give out host memory only while the device does not use it.
#![allow(unsafe_code)]
use crate::ledger::{Charge, Ledger};
use crate::sys::*;
mod lane;
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int};
use core::fmt;
use core::mem::size_of;
use core::ptr::{self, NonNull};
use core::slice;
use core::time::Duration;
pub use lane::{Commands, Lane};
use sift_gpu::job::{Fault, Status};
use std::rc::Rc;
use std::time::Instant;

/// How long one wait for the device lasts before a cancel is looked for, and how long all of them may.
const WAIT_SLICE: Duration = Duration::from_millis(5);
const WAIT_TOTAL: Duration = Duration::from_secs(10);
/// The storage buffers that a kernel sees.
pub const BINDINGS: usize = 12;
const PUSH_BYTES: u32 = 16;
const STAMPS: usize = 4;
const VISIBLE: u32 = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
const LOCAL: u32 = VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;

const RTLD_NOW: c_int = 2;
const SIG_BLOCK: c_int = if cfg!(target_os = "linux") { 0 } else { 1 };
const SIG_SETMASK: c_int = if cfg!(target_os = "linux") { 2 } else { 3 };
/// No signal comes while this lives, and none ever to the threads that the driver starts meanwhile.
pub struct Quiet(SignalSet);
impl fmt::Debug for Quiet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Quiet")
    }
}
impl Quiet {
    pub fn new() -> Self {
        let (mut all, mut old) = (SignalSet([0; 128]), SignalSet([0; 128]));
        // SAFETY: both sets have room for the one of the system.
        unsafe {
            sigfillset(&mut all);
            pthread_sigmask(SIG_BLOCK, &all, Some(&mut old));
        }
        Self(old)
    }
}
impl Default for Quiet {
    fn default() -> Self {
        Self::new()
    }
}
impl Drop for Quiet {
    fn drop(&mut self) {
        // SAFETY: the set is the one that `new` got.
        unsafe { pthread_sigmask(SIG_SETMASK, &self.0, None) };
    }
}

struct Library(NonNull<LoadedLibrary>);
impl Library {
    fn open() -> Result<Self, Fault> {
        [c"libvulkan.so.1", c"libvulkan.1.dylib", c"libMoltenVK.dylib"]
            .into_iter()
            // SAFETY: the name is a C string, and the loader runs no code of ours.
            .find_map(|name| unsafe { dlopen(name.as_ptr(), RTLD_NOW) })
            .map(Self)
            .ok_or_else(|| {
                // SAFETY: the message is null or a C string that stays until the next call.
                let why = unsafe { dlerror().as_ref().map(|why| CStr::from_ptr(why)) };
                let why = why.map_or("unknown".into(), CStr::to_string_lossy);
                Fault::failed(format!("the Vulkan loader (libvulkan.so.1) cannot be loaded: {why}"))
            })
    }
}
impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: the instance that used it is gone.
        unsafe { dlclose(self.0) };
    }
}

struct InstanceInner {
    raw: VkInstance,
    fns: InstanceFns,
    _library: Library,
}
impl Drop for InstanceInner {
    fn drop(&mut self) {
        let _quiet = Quiet::new();
        // SAFETY: every device of the instance holds it, so none is left.
        unsafe { (self.fns.vkDestroyInstance)(self.raw, ptr::null()) };
    }
}
/// A connection to the drivers of this system.
#[derive(Clone)]
pub struct Instance(Rc<InstanceInner>);
impl fmt::Debug for Instance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Instance")
    }
}
impl Instance {
    pub fn open() -> Result<Self, Fault> {
        let library = Library::open()?;
        // SAFETY: the loader has this function with this type, and the structures live over the calls.
        unsafe {
            let find = dlsym(library.0, c"vkGetInstanceProcAddr".as_ptr())
                .ok_or_else(|| Fault::failed("the Vulkan loader has no vkGetInstanceProcAddr"))?;
            let loader = Loader::load(|name| find(ptr::null_mut(), name.as_ptr()))?;
            let application = VkApplicationInfo {
                sType: VK_STRUCTURE_TYPE_APPLICATION_INFO,
                pApplicationName: c"pg_sift".as_ptr(),
                apiVersion: VK_API_VERSION_1_2,
                ..Default::default()
            };
            let info = VkInstanceCreateInfo {
                sType: VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                pApplicationInfo: &application,
                ..Default::default()
            };
            let mut raw = ptr::null_mut();
            match (loader.vkCreateInstance)(&info, ptr::null(), &mut raw) {
                VK_SUCCESS => {}
                VK_ERROR_INCOMPATIBLE_DRIVER => return Err(Fault::failed("no Vulkan driver is installed")),
                code => return Err(Fault::failed(format!("vkCreateInstance failed (VkResult {code})"))),
            }
            let fns = InstanceFns::load(|name| find(raw, name.as_ptr()))?;
            Ok(Self(Rc::new(InstanceInner { raw, fns, _library: library })))
        }
    }
    pub fn adapters(&self) -> Result<Vec<Adapter>, Fault> {
        const MOST: u32 = 16;
        let (mut count, mut raw) = (MOST, [ptr::null_mut(); MOST as usize]);
        // SAFETY: the array has room for `count` devices.
        let code = unsafe { (self.0.fns.vkEnumeratePhysicalDevices)(self.0.raw, &mut count, raw.as_mut_ptr()) };
        match code {
            VK_SUCCESS | VK_INCOMPLETE if count > 0 => {
                Ok(raw[..count as usize].iter().map(|&raw| Adapter::new(self, raw)).collect())
            }
            VK_SUCCESS => Err(Fault::failed("no Vulkan device")),
            code => Err(Fault::failed(format!("vkEnumeratePhysicalDevices failed (VkResult {code})"))),
        }
    }
}

/// A device of the system and what its driver says of it.
#[derive(Clone)]
pub struct Adapter {
    instance: Instance,
    raw: VkPhysicalDevice,
    pub properties: VkPhysicalDeviceProperties,
    pub features: VkPhysicalDeviceFeatures,
    pub features_1_1: VkPhysicalDeviceVulkan11Features,
    pub features_1_2: VkPhysicalDeviceVulkan12Features,
    pub subgroup: VkPhysicalDeviceSubgroupProperties,
    /// The narrowest subgroup that a kernel may get.
    pub narrowest: u32,
    pub bus: Option<VkPhysicalDevicePCIBusInfoPropertiesEXT>,
    pub memory: VkPhysicalDeviceMemoryProperties,
    pub tells_budget: bool,
}
impl fmt::Debug for Adapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Adapter").field(&self.name()).finish()
    }
}
/// The text of an array of C that ends with a zero byte.
fn text(chars: &[c_char]) -> String {
    let bytes: Vec<u8> = chars.iter().map(|&c| c as u8).take_while(|&c| c != 0).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}
impl Adapter {
    fn new(instance: &Instance, raw: VkPhysicalDevice) -> Self {
        let fns = &instance.0.fns;
        let extensions = Self::extensions(instance, raw);
        let has = |name: &str| extensions.iter().any(|have| have == name);
        let mut bus = VkPhysicalDevicePCIBusInfoPropertiesEXT {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES_EXT,
            ..Default::default()
        };
        let mut width = VkPhysicalDeviceSubgroupSizeControlProperties {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SUBGROUP_SIZE_CONTROL_PROPERTIES,
            ..Default::default()
        };
        let mut subgroup = VkPhysicalDeviceSubgroupProperties {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SUBGROUP_PROPERTIES,
            ..Default::default()
        };
        let (has_bus, varies) = (has("VK_EXT_pci_bus_info"), has("VK_EXT_subgroup_size_control"));
        if has_bus {
            subgroup.pNext = (&raw mut bus).cast();
        }
        if varies {
            width.pNext = subgroup.pNext;
            subgroup.pNext = (&raw mut width).cast();
        }
        let mut properties = VkPhysicalDeviceProperties2 {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
            pNext: (&raw mut subgroup).cast(),
            ..Default::default()
        };
        let mut features_1_1 = VkPhysicalDeviceVulkan11Features {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES,
            ..Default::default()
        };
        let mut features_1_2 = VkPhysicalDeviceVulkan12Features {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
            pNext: (&raw mut features_1_1).cast(),
            ..Default::default()
        };
        let mut features = VkPhysicalDeviceFeatures2 {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
            pNext: (&raw mut features_1_2).cast(),
            ..Default::default()
        };
        let mut memory = VkPhysicalDeviceMemoryProperties2 {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
            ..Default::default()
        };
        // SAFETY: each chain holds structures that live over the call, and those of extensions only when they are there.
        unsafe {
            (fns.vkGetPhysicalDeviceProperties2)(raw, &mut properties);
            (fns.vkGetPhysicalDeviceFeatures2)(raw, &mut features);
            (fns.vkGetPhysicalDeviceMemoryProperties2)(raw, &mut memory);
        }
        Self {
            instance: instance.clone(),
            raw,
            properties: properties.properties,
            features: features.features,
            features_1_1,
            features_1_2,
            subgroup,
            narrowest: if varies { width.minSubgroupSize } else { subgroup.subgroupSize },
            bus: has_bus.then_some(bus),
            memory: memory.memoryProperties,
            tells_budget: has("VK_EXT_memory_budget"),
        }
    }
    fn extensions(instance: &Instance, raw: VkPhysicalDevice) -> Vec<String> {
        let list = instance.0.fns.vkEnumerateDeviceExtensionProperties;
        let mut count = 0;
        // SAFETY: the first call only counts, and the vector then has room for that many.
        unsafe {
            list(raw, ptr::null(), &mut count, ptr::null_mut());
            let mut found = vec![VkExtensionProperties::default(); count as usize];
            list(raw, ptr::null(), &mut count, found.as_mut_ptr());
            found.iter().take(count as usize).map(|extension| text(&extension.extensionName)).collect()
        }
    }
    pub fn name(&self) -> String {
        text(&self.properties.deviceName)
    }
    pub fn queue_families(&self) -> Vec<VkQueueFamilyProperties> {
        let list = self.instance.0.fns.vkGetPhysicalDeviceQueueFamilyProperties;
        let mut count = 0;
        // SAFETY: the first call only counts, and the vector then has room for that many.
        unsafe {
            list(self.raw, &mut count, ptr::null_mut());
            let mut found = vec![VkQueueFamilyProperties::default(); count as usize];
            list(self.raw, &mut count, found.as_mut_ptr());
            found.truncate(count as usize);
            found
        }
    }
    /// The largest memory of the device itself: its number and its size.
    pub fn own_heap(&self) -> Option<(usize, u64)> {
        let heaps = &self.memory.memoryHeaps[..self.memory.memoryHeapCount as usize];
        let own = heaps.iter().enumerate().filter(|(_, heap)| heap.flags & VK_MEMORY_HEAP_DEVICE_LOCAL_BIT != 0);
        own.map(|(i, heap)| (i, heap.size)).rev().max_by_key(|&(_, size)| size)
    }
    /// The bytes of its own memory that the device can still give.
    pub fn free_bytes(&self) -> u64 {
        let Some((heap, size)) = self.own_heap() else {
            return 0;
        };
        if !self.tells_budget {
            return size / 4 * 3;
        }
        let mut budget = VkPhysicalDeviceMemoryBudgetPropertiesEXT {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT,
            ..Default::default()
        };
        let mut memory = VkPhysicalDeviceMemoryProperties2 {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
            pNext: (&raw mut budget).cast(),
            ..Default::default()
        };
        // SAFETY: the device has the extension, and both structures live over the call.
        unsafe { (self.instance.0.fns.vkGetPhysicalDeviceMemoryProperties2)(self.raw, &mut memory) };
        budget.heapBudget[heap].saturating_sub(budget.heapUsage[heap])
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Health {
    Good,
    /// A submission did not end in time.
    Hung,
    Lost,
}
struct DeviceOwner {
    raw: VkDevice,
    fns: DeviceFns,
    adapter: Adapter,
    /// The families of the queue that computes and of the one that copies, and the queues; the same one twice when no
    /// other family copies.
    families: [u32; 2],
    queues: [VkQueue; 2],
    health: Cell<Health>,
    /// The number of the last submission, and of the last one known to have ended.
    submitted: Cell<u64>,
    ended: Cell<u64>,
    next_buffer: Cell<u64>,
}
impl Drop for DeviceOwner {
    fn drop(&mut self) {
        let _quiet = Quiet::new();
        // SAFETY: everything made on the device holds it, so nothing is left.
        unsafe {
            if self.health.get() != Health::Lost {
                (self.fns.vkDeviceWaitIdle)(self.raw);
            }
            (self.fns.vkDestroyDevice)(self.raw, ptr::null());
        }
    }
}
/// A device in use. What is made on it keeps it open.
#[derive(Clone)]
pub struct Device(Rc<DeviceOwner>);
impl fmt::Debug for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Device").field(&self.0.adapter).finish()
    }
}
impl Device {
    /// Opens the device with a queue of the family `compute` and, when `copy` is another one, a queue of that.
    pub fn open(adapter: &Adapter, compute: u32, copy: u32) -> Result<Self, Fault> {
        let priority = 1.0;
        let queue = |family| VkDeviceQueueCreateInfo {
            sType: VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
            queueFamilyIndex: family,
            queueCount: 1,
            pQueuePriorities: &priority,
            ..Default::default()
        };
        let queues = [queue(compute), queue(copy)];
        let mut features_1_1 = VkPhysicalDeviceVulkan11Features {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES,
            storageBuffer16BitAccess: VK_TRUE,
            ..Default::default()
        };
        let mut features_1_2 = VkPhysicalDeviceVulkan12Features {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
            pNext: (&raw mut features_1_1).cast(),
            storageBuffer8BitAccess: VK_TRUE,
            shaderBufferInt64Atomics: VK_TRUE,
            shaderSharedInt64Atomics: VK_TRUE,
            shaderInt8: VK_TRUE,
            shaderSubgroupExtendedTypes: VK_TRUE,
            ..Default::default()
        };
        let features = VkPhysicalDeviceFeatures2 {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
            pNext: (&raw mut features_1_2).cast(),
            features: VkPhysicalDeviceFeatures {
                shaderFloat64: VK_TRUE,
                shaderInt64: VK_TRUE,
                shaderInt16: VK_TRUE,
                ..Default::default()
            },
        };
        let extensions = [c"VK_EXT_memory_budget".as_ptr()];
        let info = VkDeviceCreateInfo {
            sType: VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
            pNext: (&raw const features).cast(),
            queueCreateInfoCount: if copy == compute { 1 } else { 2 },
            pQueueCreateInfos: queues.as_ptr(),
            enabledExtensionCount: u32::from(adapter.tells_budget),
            ppEnabledExtensionNames: extensions.as_ptr(),
            ..Default::default()
        };
        let instance = &adapter.instance.0.fns;
        let mut raw = ptr::null_mut();
        // SAFETY: the chain, the queues and the names live over the calls, and the functions are those of the device.
        unsafe {
            let code = (instance.vkCreateDevice)(adapter.raw, &info, ptr::null(), &mut raw);
            if code != VK_SUCCESS {
                return Err(Fault::failed(format!("vkCreateDevice failed (VkResult {code})")));
            }
            let fns = DeviceFns::load(|name| (instance.vkGetDeviceProcAddr)(raw, name.as_ptr()))?;
            let mut queues = [ptr::null_mut(); 2];
            for (family, queue) in [compute, copy].into_iter().zip(&mut queues) {
                (fns.vkGetDeviceQueue)(raw, family, 0, queue);
            }
            Ok(Self(Rc::new(DeviceOwner {
                raw,
                fns,
                adapter: adapter.clone(),
                families: [compute, copy],
                queues,
                health: Cell::new(Health::Good),
                submitted: Cell::new(0),
                ended: Cell::new(0),
                next_buffer: Cell::new(1),
            })))
        }
    }
    pub fn adapter(&self) -> &Adapter {
        &self.0.adapter
    }
    /// Whether another queue than the one that computes does the copies to the device.
    pub fn splits_copies(&self) -> bool {
        self.0.families[0] != self.0.families[1]
    }
    pub fn is_usable(&self) -> bool {
        self.0.health.get() == Health::Good
    }
    pub fn is_lost(&self) -> bool {
        self.0.health.get() == Health::Lost
    }
    /// Takes the device for lost or hung from now on, as the driver would say.
    pub fn give_up(&self, status: Status) {
        self.0.health.set(if status == Status::Lost { Health::Lost } else { Health::Hung });
    }
    fn is_running(&self) -> bool {
        self.0.ended.get() < self.0.submitted.get()
    }
    fn check(&self, what: &str, code: VkResult) -> Result<(), Fault> {
        if code == VK_SUCCESS {
            return Ok(());
        }
        if code == VK_ERROR_DEVICE_LOST {
            self.0.health.set(Health::Lost);
        }
        let status = if self.is_lost() { Status::Lost } else { Status::Failed };
        Err(Fault { status, why: format!("{what} failed (VkResult {code})") })
    }
    /// Waits until the device runs nothing.
    pub fn wait_idle(&self) {
        if !self.is_lost() {
            // SAFETY: the device is open, and no other thread uses its queues.
            unsafe { (self.0.fns.vkDeviceWaitIdle)(self.0.raw) };
        }
        self.0.ended.set(self.0.submitted.get());
    }
    /// # Safety
    /// Everything that `info` points to lives and is what Vulkan asks for.
    unsafe fn make<H: Object>(&self, info: &H::Info) -> Result<Owned<H>, Fault> {
        // SAFETY: the caller answers for `info`.
        let (code, raw) = unsafe { H::create(&self.0, info) };
        self.check(H::CREATE, code)?;
        Ok(Owned { raw, device: self.clone() })
    }
    /// A memory type of `allowed` with every flag of `want` and none of `avoid`, for the first pair that has one.
    fn memory_type(&self, allowed: u32, choices: &[(u32, u32)]) -> Option<u32> {
        let memory = &self.0.adapter.memory;
        choices.iter().find_map(|&(want, avoid)| {
            (0..memory.memoryTypeCount).find(|&i| {
                let flags = memory.memoryTypes[i as usize].propertyFlags;
                allowed >> i & 1 != 0 && flags & want == want && flags & avoid == 0
            })
        })
    }
    pub fn buffer(&self, bytes: u64, place: Place, ledger: &Ledger) -> Result<Buffer, Fault> {
        let split = self.splits_copies();
        let info = VkBufferCreateInfo {
            sType: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
            size: bytes,
            usage: VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
                | VK_BUFFER_USAGE_TRANSFER_SRC_BIT
                | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            sharingMode: if split { VK_SHARING_MODE_CONCURRENT } else { VK_SHARING_MODE_EXCLUSIVE },
            queueFamilyIndexCount: if split { 2 } else { 0 },
            pQueueFamilyIndices: self.0.families.as_ptr(),
            ..Default::default()
        };
        // SAFETY: the families live as long as the device; the memory is as large and of a type as the driver asks, and it
        // is mapped only when the host can see it. `Owned` frees both after the last use.
        unsafe {
            let raw: Owned<VkBuffer> = self.make(&info)?;
            let mut need = VkMemoryRequirements::default();
            (self.0.fns.vkGetBufferMemoryRequirements)(self.0.raw, raw.raw, &mut need);
            let kind = self
                .memory_type(need.memoryTypeBits, place.choices())
                .ok_or_else(|| Fault::failed(format!("the device has no memory for a buffer of kind {place:?}")))?;
            let memory: Owned<VkDeviceMemory> = self.make(&VkMemoryAllocateInfo {
                sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                allocationSize: need.size,
                memoryTypeIndex: kind,
                ..Default::default()
            })?;
            let bind = (self.0.fns.vkBindBufferMemory)(self.0.raw, raw.raw, memory.raw, 0);
            self.check("vkBindBufferMemory", bind)?;
            let mut host = ptr::null_mut();
            if place != Place::Device {
                let map = (self.0.fns.vkMapMemory)(self.0.raw, memory.raw, 0, VK_WHOLE_SIZE as u64, 0, &mut host);
                self.check("vkMapMemory", map)?;
            }
            let flags = self.0.adapter.memory.memoryTypes[kind as usize].propertyFlags;
            let id = self.0.next_buffer.replace(self.0.next_buffer.get() + 1);
            Ok(Buffer {
                raw,
                _memory: memory,
                host: NonNull::new(host.cast()).map(|ptr| HostMapping { ptr, bytes: bytes as usize }),
                bytes,
                id,
                used: Cell::new(0),
                _charge: ledger.charge(if flags & LOCAL == 0 { bytes } else { 0 }),
            })
        }
    }
    pub fn shader(&self, code: &'static [u32]) -> Result<Shader, Fault> {
        let info = VkShaderModuleCreateInfo {
            sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
            codeSize: size_of_val(code),
            pCode: code.as_ptr(),
            ..Default::default()
        };
        // SAFETY: the code is one of the checked shaders of this crate.
        unsafe { self.make(&info) }.map(Shader)
    }
}

/// Where a buffer is: in the memory of the device, there but written by the host, or in the memory of the host, for
/// writing or for reading.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Place {
    Device,
    Shared,
    Upload,
    Readback,
}
impl Place {
    /// The flags to want and to avoid, best first.
    const fn choices(self) -> &'static [(u32, u32)] {
        match self {
            Self::Device => &[(LOCAL, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT), (LOCAL, 0)],
            Self::Shared => &[(VISIBLE | LOCAL, 0), (VISIBLE, LOCAL), (VISIBLE, 0)],
            Self::Upload => &[(VISIBLE, LOCAL), (VISIBLE, 0)],
            Self::Readback => &[(VISIBLE | VK_MEMORY_PROPERTY_HOST_CACHED_BIT, 0), (VISIBLE, LOCAL), (VISIBLE, 0)],
        }
    }
}

/// A handle that one function of the device makes and another one destroys.
trait Object: Copy {
    type Info;
    const CREATE: &'static str;
    /// # Safety
    /// What `info` points to is valid.
    unsafe fn create(device: &DeviceOwner, info: &Self::Info) -> (VkResult, Self);
    /// # Safety
    /// The handle is one of `device` that nothing uses any more.
    unsafe fn destroy(self, device: &DeviceOwner);
}
macro_rules! objects {
    ($($handle:ident($info:ident): $create:ident, $destroy:ident;)*) => {$(
        impl Object for $handle {
            type Info = $info;
            const CREATE: &'static str = stringify!($create);
            unsafe fn create(device: &DeviceOwner, info: &$info) -> (VkResult, Self) {
                let mut raw = ptr::null_mut();
                // SAFETY: the caller answers for `info`.
                (unsafe { (device.fns.$create)(device.raw, info, ptr::null(), &mut raw) }, raw)
            }
            unsafe fn destroy(self, device: &DeviceOwner) {
                // SAFETY: the caller gives the handle up.
                unsafe { (device.fns.$destroy)(device.raw, self, ptr::null()) }
            }
        }
    )*};
}
objects! {
    VkBuffer(VkBufferCreateInfo): vkCreateBuffer, vkDestroyBuffer;
    VkDeviceMemory(VkMemoryAllocateInfo): vkAllocateMemory, vkFreeMemory;
    VkShaderModule(VkShaderModuleCreateInfo): vkCreateShaderModule, vkDestroyShaderModule;
    VkDescriptorSetLayout(VkDescriptorSetLayoutCreateInfo): vkCreateDescriptorSetLayout, vkDestroyDescriptorSetLayout;
    VkPipelineLayout(VkPipelineLayoutCreateInfo): vkCreatePipelineLayout, vkDestroyPipelineLayout;
    VkPipelineCache(VkPipelineCacheCreateInfo): vkCreatePipelineCache, vkDestroyPipelineCache;
    VkDescriptorPool(VkDescriptorPoolCreateInfo): vkCreateDescriptorPool, vkDestroyDescriptorPool;
    VkCommandPool(VkCommandPoolCreateInfo): vkCreateCommandPool, vkDestroyCommandPool;
    VkFence(VkFenceCreateInfo): vkCreateFence, vkDestroyFence;
    VkSemaphore(VkSemaphoreCreateInfo): vkCreateSemaphore, vkDestroySemaphore;
    VkQueryPool(VkQueryPoolCreateInfo): vkCreateQueryPool, vkDestroyQueryPool;
}
/// A pipeline and the cache that keeps what was compiled for it.
impl Object for VkPipeline {
    type Info = (VkPipelineCache, VkComputePipelineCreateInfo);
    const CREATE: &'static str = "vkCreateComputePipelines";
    unsafe fn create(device: &DeviceOwner, (cache, info): &Self::Info) -> (VkResult, Self) {
        let mut raw = ptr::null_mut();
        // SAFETY: the caller answers for `info`.
        (unsafe { (device.fns.vkCreateComputePipelines)(device.raw, *cache, 1, info, ptr::null(), &mut raw) }, raw)
    }
    unsafe fn destroy(self, device: &DeviceOwner) {
        // SAFETY: the caller gives the handle up.
        unsafe { (device.fns.vkDestroyPipeline)(device.raw, self, ptr::null()) }
    }
}
struct Owned<H: Object> {
    raw: H,
    device: Device,
}
impl<H: Object> Drop for Owned<H> {
    fn drop(&mut self) {
        if self.device.is_running() {
            self.device.wait_idle();
        }
        // SAFETY: the device runs nothing, and this was the only owner.
        unsafe { self.raw.destroy(&self.device.0) };
    }
}
macro_rules! opaque_debug {
    ($($name:ty),*) => {$(
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($name)).finish_non_exhaustive()
            }
        }
    )*};
}
opaque_debug!(Buffer, Shader, Layout, Pipeline, Lane, Commands<'_>);

/// Numbers that any bytes are a value of.
///
/// # Safety
/// The type has no padding and no invalid bit pattern, and is aligned to 8 bytes at most.
pub unsafe trait Plain: Copy {}
// SAFETY: integers and arrays of them.
unsafe impl Plain for u8 {}
// SAFETY: as above.
unsafe impl Plain for u32 {}
// SAFETY: as above.
unsafe impl Plain for u64 {}
// SAFETY: as above.
unsafe impl Plain for i64 {}
// SAFETY: as above.
unsafe impl Plain for [i64; 2] {}

struct HostMapping {
    ptr: NonNull<u8>,
    bytes: usize,
}

impl HostMapping {
    fn read<T: Plain>(&self) -> &[T] {
        // SAFETY: the completed mapping is aligned to at least 64 and holds this many whole elements.
        unsafe { slice::from_raw_parts(self.ptr.as_ptr().cast(), self.bytes / size_of::<T>()) }
    }

    fn write<T: Plain>(&mut self) -> &mut [T] {
        // SAFETY: the idle buffer is exclusively borrowed for the lifetime of the slice.
        unsafe { slice::from_raw_parts_mut(self.ptr.as_ptr().cast(), self.bytes / size_of::<T>()) }
    }
}

/// Memory that kernels and copies use.
pub struct Buffer {
    raw: Owned<VkBuffer>,
    _memory: Owned<VkDeviceMemory>,
    host: Option<HostMapping>,
    bytes: u64,
    id: u64,
    /// The last submission that uses it.
    used: Cell<u64>,
    _charge: Charge,
}
impl Buffer {
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
    fn check_idle(&self) -> Result<(), Fault> {
        if self.used.get() > self.raw.device.0.ended.get() {
            return Err(Fault::failed("the device still uses a buffer of the host"));
        }
        Ok(())
    }
    pub fn read<T: Plain>(&self) -> Result<&[T], Fault> {
        self.check_idle()?;
        self.host.as_ref().map(HostMapping::read).ok_or_else(unmapped)
    }
    pub fn write<T: Plain>(&mut self) -> Result<&mut [T], Fault> {
        self.check_idle()?;
        self.host.as_mut().map(HostMapping::write).ok_or_else(unmapped)
    }
}

fn unmapped() -> Fault {
    Fault::failed("the host cannot see a buffer of the device")
}

/// The code of a kernel.
pub struct Shader(Owned<VkShaderModule>);
/// A kernel that can run.
pub struct Pipeline(Owned<VkPipeline>);
/// What every kernel gets: the buffers and four words.
pub struct Layout {
    pipeline: Owned<VkPipelineLayout>,
    set: Owned<VkDescriptorSetLayout>,
    cache: Owned<VkPipelineCache>,
}
impl Layout {
    pub fn new(device: &Device) -> Result<Self, Fault> {
        let bindings: [_; BINDINGS] = core::array::from_fn(|i| VkDescriptorSetLayoutBinding {
            binding: i as u32,
            descriptorType: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
            descriptorCount: 1,
            stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
            ..Default::default()
        });
        let words = VkPushConstantRange { stageFlags: VK_SHADER_STAGE_COMPUTE_BIT, offset: 0, size: PUSH_BYTES };
        // SAFETY: the arrays and the handles that the structures point to live over the calls.
        unsafe {
            let set: Owned<VkDescriptorSetLayout> = device.make(&VkDescriptorSetLayoutCreateInfo {
                sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
                bindingCount: BINDINGS as u32,
                pBindings: bindings.as_ptr(),
                ..Default::default()
            })?;
            let pipeline = device.make(&VkPipelineLayoutCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
                setLayoutCount: 1,
                pSetLayouts: &set.raw,
                pushConstantRangeCount: 1,
                pPushConstantRanges: &words,
                ..Default::default()
            })?;
            let cache = device.make(&VkPipelineCacheCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO,
                ..Default::default()
            })?;
            Ok(Self { pipeline, set, cache })
        }
    }
    /// Compiles `shader` with its first specialization constants set to `constants`.
    pub fn pipeline(&self, shader: &Shader, constants: &[u32]) -> Result<Pipeline, Fault> {
        let entries: Vec<_> = (0..constants.len() as u32)
            .map(|i| VkSpecializationMapEntry { constantID: i, offset: i * 4, size: 4 })
            .collect();
        let constants = VkSpecializationInfo {
            mapEntryCount: entries.len() as u32,
            pMapEntries: entries.as_ptr(),
            dataSize: size_of_val(constants),
            pData: constants.as_ptr().cast(),
        };
        let info = VkComputePipelineCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
            stage: VkPipelineShaderStageCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                stage: VK_SHADER_STAGE_COMPUTE_BIT,
                module: shader.0.raw,
                pName: c"main".as_ptr(),
                pSpecializationInfo: &constants,
                ..Default::default()
            },
            layout: self.pipeline.raw,
            ..Default::default()
        };
        // SAFETY: the shader, the layout and the constants live over the call and are of one device.
        unsafe { self.cache.device.make(&(self.cache.raw, info)) }.map(Pipeline)
    }
}

/// What must be done before a barrier, or wait for it.
#[derive(Clone, Copy, Debug)]
pub struct Sync {
    stages: u32,
    access: u32,
}
pub const KERNEL: Sync = Sync {
    stages: VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
    access: VK_ACCESS_SHADER_READ_BIT | VK_ACCESS_SHADER_WRITE_BIT,
};
pub const COPY_FROM: Sync = Sync { stages: VK_PIPELINE_STAGE_TRANSFER_BIT, access: VK_ACCESS_TRANSFER_READ_BIT };
pub const COPY_TO: Sync = Sync { stages: VK_PIPELINE_STAGE_TRANSFER_BIT, access: VK_ACCESS_TRANSFER_WRITE_BIT };
const HOST: Sync = Sync { stages: VK_PIPELINE_STAGE_HOST_BIT, access: VK_ACCESS_HOST_READ_BIT };
impl core::ops::BitOr for Sync {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self { stages: self.stages | other.stages, access: self.access | other.access }
    }
}

/// A piece of a copy.
pub fn piece(from: u64, to: u64, bytes: u64) -> VkBufferCopy {
    VkBufferCopy { srcOffset: from, dstOffset: to, size: bytes }
}
