//! Raw Vulkan C-ABI structs and function pointer types (`agg/vk/min.h`).

use core::ffi::{c_char, c_void};

use crate::agg::exec::gpu::vk::abi::{
    VK_MAX_MEMORY_HEAPS, VK_MAX_MEMORY_TYPES, VK_STYPE_PHYSICAL_DEVICE_FEATURES_2,
    VK_STYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES, VK_STYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
    VK_TRUE, VkHandle, VkResult,
};

// ---- Vulkan C-ABI structs (`agg/vk/min.h`) ----
#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkCommandBufferAllocateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub command_pool: VkHandle,
    pub level: u32,
    pub command_buffer_count: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkDescriptorSetAllocateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub descriptor_pool: VkHandle,
    pub descriptor_set_count: u32,
    pub p_set_layouts: *const VkHandle,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkMemoryAllocateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub allocation_size: u64,
    pub memory_type_index: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkCommandBufferBeginInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub p_inheritance_info: *const c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct VkBufferCopy {
    pub src_offset: u64,
    pub dst_offset: u64,
    pub size: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkMemoryBarrier {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub src_access_mask: u32,
    pub dst_access_mask: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkBufferCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub size: u64,
    pub usage: u32,
    pub sharing_mode: u32,
    pub queue_family_index_count: u32,
    pub p_queue_family_indices: *const u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkCommandPoolCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub queue_family_index: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct VkSpecializationMapEntry {
    pub constant_id: u32,
    pub offset: u32,
    pub size: usize,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkSpecializationInfo {
    pub map_entry_count: u32,
    pub p_map_entries: *const VkSpecializationMapEntry,
    pub data_size: usize,
    pub p_data: *const c_void,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkPipelineShaderStageCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub stage: u32,
    pub module: VkHandle,
    pub p_name: *const c_char,
    pub p_specialization_info: *const VkSpecializationInfo,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkComputePipelineCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub stage: VkPipelineShaderStageCreateInfo,
    pub layout: VkHandle,
    pub base_pipeline_handle: VkHandle,
    pub base_pipeline_index: i32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkDescriptorPoolSize {
    pub r#type: u32,
    pub descriptor_count: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkDescriptorPoolCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub max_sets: u32,
    pub pool_size_count: u32,
    pub p_pool_sizes: *const VkDescriptorPoolSize,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkDescriptorSetLayoutBinding {
    pub binding: u32,
    pub descriptor_type: u32,
    pub descriptor_count: u32,
    pub stage_flags: u32,
    pub p_immutable_samplers: *const VkHandle,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkDescriptorSetLayoutCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub binding_count: u32,
    pub p_bindings: *const VkDescriptorSetLayoutBinding,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkDeviceQueueCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub queue_family_index: u32,
    pub queue_count: u32,
    pub p_queue_priorities: *const f32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkDeviceCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub queue_create_info_count: u32,
    pub p_queue_create_infos: *const VkDeviceQueueCreateInfo,
    pub enabled_layer_count: u32,
    pub pp_enabled_layer_names: *const *const c_char,
    pub enabled_extension_count: u32,
    pub pp_enabled_extension_names: *const *const c_char,
    pub p_enabled_features: *const c_void,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkFenceCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkApplicationInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub p_application_name: *const c_char,
    pub application_version: u32,
    pub p_engine_name: *const c_char,
    pub engine_version: u32,
    pub api_version: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkInstanceCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub p_application_info: *const VkApplicationInfo,
    pub enabled_layer_count: u32,
    pub pp_enabled_layer_names: *const *const c_char,
    pub enabled_extension_count: u32,
    pub pp_enabled_extension_names: *const *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkPipelineCacheCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub initial_data_size: usize,
    pub p_initial_data: *const c_void,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkPushConstantRange {
    pub stage_flags: u32,
    pub offset: u32,
    pub size: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkPipelineLayoutCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub set_layout_count: u32,
    pub p_set_layouts: *const VkHandle,
    pub push_constant_range_count: u32,
    pub p_push_constant_ranges: *const VkPushConstantRange,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkQueryPoolCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub query_type: u32,
    pub query_count: u32,
    pub pipeline_statistics: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkSemaphoreCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkShaderModuleCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub code_size: usize,
    pub p_code: *const u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkExtensionProperties {
    pub extension_name: [c_char; 256],
    pub spec_version: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct VkMemoryRequirements {
    pub size: u64,
    pub alignment: u64,
    pub memory_type_bits: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct VkMemoryType {
    pub property_flags: u32,
    pub heap_index: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct VkMemoryHeap {
    pub size: u64,
    pub flags: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkPhysicalDeviceMemoryProperties {
    pub memory_type_count: u32,
    pub memory_types: [VkMemoryType; VK_MAX_MEMORY_TYPES],
    pub memory_heap_count: u32,
    pub memory_heaps: [VkMemoryHeap; VK_MAX_MEMORY_HEAPS],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkPhysicalDeviceMemoryProperties2 {
    pub s_type: u32,
    pub p_next: *mut c_void,
    pub memory_properties: VkPhysicalDeviceMemoryProperties,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkPhysicalDeviceMemoryBudgetPropertiesEXT {
    pub s_type: u32,
    pub p_next: *mut c_void,
    pub heap_budget: [u64; VK_MAX_MEMORY_HEAPS],
    pub heap_usage: [u64; VK_MAX_MEMORY_HEAPS],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkPhysicalDevicePCIBusInfoPropertiesEXT {
    pub s_type: u32,
    pub p_next: *mut c_void,
    pub pci_domain: u32,
    pub pci_bus: u32,
    pub pci_device: u32,
    pub pci_function: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkPhysicalDeviceSubgroupProperties {
    pub s_type: u32,
    pub p_next: *mut c_void,
    pub subgroup_size: u32,
    pub supported_stages: u32,
    pub supported_operations: u32,
    pub quad_operations_in_all_stages: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkExtent3D {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkQueueFamilyProperties {
    pub queue_flags: u32,
    pub queue_count: u32,
    pub timestamp_valid_bits: u32,
    pub min_image_transfer_granularity: VkExtent3D,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkSubmitInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub wait_semaphore_count: u32,
    pub p_wait_semaphores: *const VkHandle,
    pub p_wait_dst_stage_mask: *const u32,
    pub command_buffer_count: u32,
    pub p_command_buffers: *const VkHandle,
    pub signal_semaphore_count: u32,
    pub p_signal_semaphores: *const VkHandle,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkDescriptorBufferInfo {
    pub buffer: VkHandle,
    pub offset: u64,
    pub range: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkWriteDescriptorSet {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub dst_set: VkHandle,
    pub dst_binding: u32,
    pub dst_array_element: u32,
    pub descriptor_count: u32,
    pub descriptor_type: u32,
    pub p_image_info: *const c_void,
    pub p_buffer_info: *const VkDescriptorBufferInfo,
    pub p_texel_buffer_view: *const VkHandle,
}

/// Raw byte-exact layout for `VkPhysicalDeviceProperties` (824 bytes, align 8).
#[repr(C, align(8))]
#[derive(Copy, Clone)]
pub struct VkPhysicalDevicePropertiesRaw {
    pub bytes: [u8; 824],
}

impl VkPhysicalDevicePropertiesRaw {
    pub const fn zeroed() -> Self {
        Self { bytes: [0u8; 824] }
    }
    #[inline]
    fn u32_at(&self, off: usize) -> u32 {
        u32::from_ne_bytes([
            self.bytes[off],
            self.bytes[off + 1],
            self.bytes[off + 2],
            self.bytes[off + 3],
        ])
    }
    #[inline]
    fn f32_at(&self, off: usize) -> f32 {
        f32::from_ne_bytes([
            self.bytes[off],
            self.bytes[off + 1],
            self.bytes[off + 2],
            self.bytes[off + 3],
        ])
    }
    pub fn api_version(&self) -> u32 {
        self.u32_at(0)
    }
    pub fn vendor_id(&self) -> u32 {
        self.u32_at(8)
    }
    pub fn device_id(&self) -> u32 {
        self.u32_at(12)
    }
    pub fn device_type(&self) -> u32 {
        self.u32_at(16)
    }
    pub fn device_name(&self) -> &[u8] {
        &self.bytes[20..276]
    }
    pub fn max_storage_buffer_range(&self) -> u32 {
        self.u32_at(296 + 28)
    }
    pub fn max_push_constants_size(&self) -> u32 {
        self.u32_at(296 + 32)
    }
    pub fn max_per_stage_descriptor_storage_buffers(&self) -> u32 {
        self.u32_at(296 + 76)
    }
    pub fn max_compute_shared_memory_size(&self) -> u32 {
        self.u32_at(296 + 216)
    }
    pub fn max_compute_work_group_size_x(&self) -> u32 {
        self.u32_at(296 + 236)
    }
    pub fn timestamp_period(&self) -> f32 {
        self.f32_at(296 + 424)
    }
    pub fn set_timestamp_period(&mut self, v: f32) {
        self.bytes[296 + 424..296 + 428].copy_from_slice(&v.to_ne_bytes());
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VkPhysicalDeviceProperties2Raw {
    pub s_type: u32,
    pub p_next: *mut c_void,
    pub properties: VkPhysicalDevicePropertiesRaw,
}

#[repr(C, align(8))]
#[derive(Copy, Clone)]
pub struct VkPhysicalDeviceFeatures2Raw {
    pub s_type: u32,
    pub p_next: *mut c_void,
    pub features: [u32; 55], // 220 bytes + 4 pad -> 240 total
}

impl VkPhysicalDeviceFeatures2Raw {
    pub const fn zeroed(p_next: *mut c_void) -> Self {
        Self {
            s_type: VK_STYPE_PHYSICAL_DEVICE_FEATURES_2,
            p_next,
            features: [0u32; 55],
        }
    }
    pub fn shader_float64(&self) -> bool {
        self.features[156 / 4] != 0
    }
    pub fn shader_int64(&self) -> bool {
        self.features[160 / 4] != 0
    }
    pub fn shader_int16(&self) -> bool {
        self.features[164 / 4] != 0
    }
    pub fn set_required(&mut self) {
        self.features[156 / 4] = VK_TRUE;
        self.features[160 / 4] = VK_TRUE;
        self.features[164 / 4] = VK_TRUE;
    }
}

#[repr(C, align(8))]
#[derive(Copy, Clone)]
pub struct VkPhysicalDeviceVulkan11FeaturesRaw {
    pub s_type: u32,
    pub p_next: *mut c_void,
    pub fields: [u32; 12],
}

impl VkPhysicalDeviceVulkan11FeaturesRaw {
    pub const fn zeroed(p_next: *mut c_void) -> Self {
        Self {
            s_type: VK_STYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES,
            p_next,
            fields: [0u32; 12],
        }
    }
    pub fn storage_buffer_16bit(&self) -> bool {
        self.fields[0] != 0
    }
    pub fn set_required(&mut self) {
        self.fields[0] = VK_TRUE;
    }
}

#[repr(C, align(8))]
#[derive(Copy, Clone)]
pub struct VkPhysicalDeviceVulkan12FeaturesRaw {
    pub s_type: u32,
    pub p_next: *mut c_void,
    pub fields: [u32; 47],
}

impl VkPhysicalDeviceVulkan12FeaturesRaw {
    pub const fn zeroed(p_next: *mut c_void) -> Self {
        Self {
            s_type: VK_STYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
            p_next,
            fields: [0u32; 47],
        }
    }
    pub fn storage_buffer_8bit(&self) -> bool {
        self.fields[(24 - 16) / 4] != 0
    }
    pub fn shader_buffer_int64_atomics(&self) -> bool {
        self.fields[(36 - 16) / 4] != 0
    }
    pub fn shader_shared_int64_atomics(&self) -> bool {
        self.fields[(40 - 16) / 4] != 0
    }
    pub fn shader_int8(&self) -> bool {
        self.fields[(48 - 16) / 4] != 0
    }
    pub fn shader_subgroup_extended_types(&self) -> bool {
        self.fields[(152 - 16) / 4] != 0
    }
    pub fn set_required(&mut self) {
        self.fields[(24 - 16) / 4] = VK_TRUE;
        self.fields[(36 - 16) / 4] = VK_TRUE;
        self.fields[(40 - 16) / 4] = VK_TRUE;
        self.fields[(48 - 16) / 4] = VK_TRUE;
        self.fields[(152 - 16) / 4] = VK_TRUE;
    }
}

const _: () = {
    assert!(core::mem::size_of::<VkPhysicalDeviceProperties2Raw>() == 840);
    assert!(core::mem::size_of::<VkPhysicalDeviceFeatures2Raw>() == 240);
    assert!(core::mem::size_of::<VkPhysicalDeviceVulkan11FeaturesRaw>() == 64);
    assert!(core::mem::size_of::<VkPhysicalDeviceVulkan12FeaturesRaw>() == 208);
    assert!(core::mem::size_of::<VkPhysicalDeviceMemoryProperties2>() == 536);
    assert!(core::mem::size_of::<VkPhysicalDeviceMemoryBudgetPropertiesEXT>() == 272);
    assert!(core::mem::size_of::<VkPhysicalDevicePCIBusInfoPropertiesEXT>() == 32);
    assert!(core::mem::size_of::<VkPhysicalDeviceSubgroupProperties>() == 32);
};

// ---- Vulkan function pointer types ----
pub type PfnVkVoid = unsafe extern "C" fn();

#[repr(C)]
union VkFnCast<F: Copy> {
    void_fn: PfnVkVoid,
    typed: F,
}

/// Reinterprets a non-null `PFN_vkVoidFunction` returned by Vulkan proc lookup as `F`.
///
/// # Safety
/// `p` must point to a Vulkan entry point whose C ABI signature matches `F`.
#[inline]
pub(crate) unsafe fn cast_vk_fn<F: Copy>(p: PfnVkVoid) -> F {
    const {
        assert!(core::mem::size_of::<PfnVkVoid>() == core::mem::size_of::<F>());
        assert!(core::mem::align_of::<PfnVkVoid>() == core::mem::align_of::<F>());
    }
    // SAFETY: caller guarantees `p` matches `F`; size and alignment verified above.
    unsafe { VkFnCast { void_fn: p }.typed }
}
pub type PfnGetInstanceProcAddr =
    unsafe extern "C" fn(VkHandle, *const c_char) -> Option<PfnVkVoid>;
pub type PfnCreateInstance =
    unsafe extern "C" fn(*const VkInstanceCreateInfo, *const c_void, *mut VkHandle) -> VkResult;
pub type PfnDestroyInstance = unsafe extern "C" fn(VkHandle, *const c_void);
pub type PfnEnumPhysDevs = unsafe extern "C" fn(VkHandle, *mut u32, *mut VkHandle) -> VkResult;
pub type PfnGetPhysProps = unsafe extern "C" fn(VkHandle, *mut VkPhysicalDevicePropertiesRaw);
pub type PfnGetPhysProps2 = unsafe extern "C" fn(VkHandle, *mut VkPhysicalDeviceProperties2Raw);
pub type PfnGetPhysFeats2 = unsafe extern "C" fn(VkHandle, *mut VkPhysicalDeviceFeatures2Raw);
pub type PfnGetPhysMemProps2 =
    unsafe extern "C" fn(VkHandle, *mut VkPhysicalDeviceMemoryProperties2);
pub type PfnGetPhysQfp = unsafe extern "C" fn(VkHandle, *mut u32, *mut VkQueueFamilyProperties);
pub type PfnEnumDevExts =
    unsafe extern "C" fn(VkHandle, *const c_char, *mut u32, *mut VkExtensionProperties) -> VkResult;
pub type PfnCreateDevice = unsafe extern "C" fn(
    VkHandle,
    *const VkDeviceCreateInfo,
    *const c_void,
    *mut VkHandle,
) -> VkResult;
pub type PfnGetDevProcAddr = unsafe extern "C" fn(VkHandle, *const c_char) -> Option<PfnVkVoid>;

pub type PfnDestroyDevice = unsafe extern "C" fn(VkHandle, *const c_void);
pub type PfnGetDevQueue = unsafe extern "C" fn(VkHandle, u32, u32, *mut VkHandle);
pub type PfnCreateBuffer = unsafe extern "C" fn(
    VkHandle,
    *const VkBufferCreateInfo,
    *const c_void,
    *mut VkHandle,
) -> VkResult;
pub type PfnDestroyBuffer = unsafe extern "C" fn(VkHandle, VkHandle, *const c_void);
pub type PfnGetBufMemReq = unsafe extern "C" fn(VkHandle, VkHandle, *mut VkMemoryRequirements);
pub type PfnAllocMem = unsafe extern "C" fn(
    VkHandle,
    *const VkMemoryAllocateInfo,
    *const c_void,
    *mut VkHandle,
) -> VkResult;
pub type PfnFreeMem = unsafe extern "C" fn(VkHandle, VkHandle, *const c_void);
pub type PfnBindBufMem = unsafe extern "C" fn(VkHandle, VkHandle, VkHandle, u64) -> VkResult;
pub type PfnMapMem =
    unsafe extern "C" fn(VkHandle, VkHandle, u64, u64, u32, *mut *mut c_void) -> VkResult;
pub type PfnUnmapMem = unsafe extern "C" fn(VkHandle, VkHandle);
pub type PfnCreateShaderMod = unsafe extern "C" fn(
    VkHandle,
    *const VkShaderModuleCreateInfo,
    *const c_void,
    *mut VkHandle,
) -> VkResult;
pub type PfnDestroyShaderMod = unsafe extern "C" fn(VkHandle, VkHandle, *const c_void);
pub type PfnCreateDsl = unsafe extern "C" fn(
    VkHandle,
    *const VkDescriptorSetLayoutCreateInfo,
    *const c_void,
    *mut VkHandle,
) -> VkResult;
pub type PfnDestroyDsl = unsafe extern "C" fn(VkHandle, VkHandle, *const c_void);
pub type PfnCreatePl = unsafe extern "C" fn(
    VkHandle,
    *const VkPipelineLayoutCreateInfo,
    *const c_void,
    *mut VkHandle,
) -> VkResult;
pub type PfnDestroyPl = unsafe extern "C" fn(VkHandle, VkHandle, *const c_void);
pub type PfnCreatePipeCache = unsafe extern "C" fn(
    VkHandle,
    *const VkPipelineCacheCreateInfo,
    *const c_void,
    *mut VkHandle,
) -> VkResult;
pub type PfnDestroyPipeCache = unsafe extern "C" fn(VkHandle, VkHandle, *const c_void);
pub type PfnCreateComputePipes = unsafe extern "C" fn(
    VkHandle,
    VkHandle,
    u32,
    *const VkComputePipelineCreateInfo,
    *const c_void,
    *mut VkHandle,
) -> VkResult;
pub type PfnDestroyPipe = unsafe extern "C" fn(VkHandle, VkHandle, *const c_void);
pub type PfnCreateDpool = unsafe extern "C" fn(
    VkHandle,
    *const VkDescriptorPoolCreateInfo,
    *const c_void,
    *mut VkHandle,
) -> VkResult;
pub type PfnDestroyDpool = unsafe extern "C" fn(VkHandle, VkHandle, *const c_void);
pub type PfnAllocDs =
    unsafe extern "C" fn(VkHandle, *const VkDescriptorSetAllocateInfo, *mut VkHandle) -> VkResult;
pub type PfnUpdateDs =
    unsafe extern "C" fn(VkHandle, u32, *const VkWriteDescriptorSet, u32, *const c_void);
pub type PfnCreateCpool = unsafe extern "C" fn(
    VkHandle,
    *const VkCommandPoolCreateInfo,
    *const c_void,
    *mut VkHandle,
) -> VkResult;
pub type PfnDestroyCpool = unsafe extern "C" fn(VkHandle, VkHandle, *const c_void);
pub type PfnAllocCbs =
    unsafe extern "C" fn(VkHandle, *const VkCommandBufferAllocateInfo, *mut VkHandle) -> VkResult;
pub type PfnBeginCb = unsafe extern "C" fn(VkHandle, *const VkCommandBufferBeginInfo) -> VkResult;
pub type PfnEndCb = unsafe extern "C" fn(VkHandle) -> VkResult;
pub type PfnResetCb = unsafe extern "C" fn(VkHandle, u32) -> VkResult;
pub type PfnCmdBindPipe = unsafe extern "C" fn(VkHandle, u32, VkHandle);
pub type PfnCmdBindDs =
    unsafe extern "C" fn(VkHandle, u32, VkHandle, u32, u32, *const VkHandle, u32, *const u32);
pub type PfnCmdPushConst = unsafe extern "C" fn(VkHandle, VkHandle, u32, u32, u32, *const c_void);
pub type PfnCmdDispatch = unsafe extern "C" fn(VkHandle, u32, u32, u32);
pub type PfnCmdCopyBuf =
    unsafe extern "C" fn(VkHandle, VkHandle, VkHandle, u32, *const VkBufferCopy);
pub type PfnCmdFillBuf = unsafe extern "C" fn(VkHandle, VkHandle, u64, u64, u32);
pub type PfnCmdBarrier = unsafe extern "C" fn(
    VkHandle,
    u32,
    u32,
    u32,
    u32,
    *const VkMemoryBarrier,
    u32,
    *const c_void,
    u32,
    *const c_void,
);
pub type PfnQueueSubmit =
    unsafe extern "C" fn(VkHandle, u32, *const VkSubmitInfo, VkHandle) -> VkResult;
pub type PfnCreateFence = unsafe extern "C" fn(
    VkHandle,
    *const VkFenceCreateInfo,
    *const c_void,
    *mut VkHandle,
) -> VkResult;
pub type PfnDestroyFence = unsafe extern "C" fn(VkHandle, VkHandle, *const c_void);
pub type PfnWaitFences = unsafe extern "C" fn(VkHandle, u32, *const VkHandle, u32, u64) -> VkResult;
pub type PfnResetFences = unsafe extern "C" fn(VkHandle, u32, *const VkHandle) -> VkResult;
pub type PfnCreateSem = unsafe extern "C" fn(
    VkHandle,
    *const VkSemaphoreCreateInfo,
    *const c_void,
    *mut VkHandle,
) -> VkResult;
pub type PfnDestroySem = unsafe extern "C" fn(VkHandle, VkHandle, *const c_void);
pub type PfnCreateQp = unsafe extern "C" fn(
    VkHandle,
    *const VkQueryPoolCreateInfo,
    *const c_void,
    *mut VkHandle,
) -> VkResult;
pub type PfnDestroyQp = unsafe extern "C" fn(VkHandle, VkHandle, *const c_void);
pub type PfnCmdResetQp = unsafe extern "C" fn(VkHandle, VkHandle, u32, u32);
pub type PfnCmdWriteTs = unsafe extern "C" fn(VkHandle, u32, VkHandle, u32);
pub type PfnGetQpRes =
    unsafe extern "C" fn(VkHandle, VkHandle, u32, u32, usize, *mut c_void, u64, u32) -> VkResult;
pub type PfnDevWaitIdle = unsafe extern "C" fn(VkHandle) -> VkResult;
