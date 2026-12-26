//! Internal `SiftVk` device state and OS `dlopen`/signal/clock externs.

use core::ffi::{c_char, c_int, c_void};

use crate::gpu::vk::abi::*;

// ---- Internal Rust structures for SiftVk ----
#[derive(Copy, Clone, Default)]
pub struct Buf {
    pub b: VkHandle,
    pub m: VkHandle,
    pub map: *mut c_void,
    pub size: u64,
    pub host: bool,
}

#[derive(Copy, Clone)]
pub struct Slab {
    pub used: u32,
    pub ent_head: u32,
    pub ent_count: u32,
    pub stamp: u64,
    pub pin: u64,
    pub slab_gen: u64,
    pub held: bool,
}

impl Default for Slab {
    fn default() -> Self {
        Self {
            used: 0,
            ent_head: VK_ENT_NONE,
            ent_count: 0,
            stamp: 0,
            pin: 0,
            slab_gen: 0,
            held: false,
        }
    }
}

#[derive(Copy, Clone, Default)]
pub struct Ent {
    pub key: SiftVkKey,
    pub desc: [u32; 8],
    pub hash: u32,
    pub slab: u32,
    pub slab_prev: u32,
    pub slab_next: u32,
    pub used: u8,
}

#[derive(Copy, Clone)]
pub struct FastPipe {
    pub pl: usize,
    pub sc: [u32; FAST_NSC],
    pub pipe: VkHandle,
    pub used: u64,
}

impl Default for FastPipe {
    fn default() -> Self {
        Self {
            pl: 0,
            sc: [0; FAST_NSC],
            pipe: VK_NULL,
            used: 0,
        }
    }
}

#[derive(Default)]
pub struct Tab {
    pub key: SiftVkTabKey,
    pub ngran: u32,
    pub ncols: u32,
    pub slab_gen: u64,
    pub used: u64,
    pub buf: Buf,
    pub slabs: Vec<u32>,
    pub sgen: Vec<u64>,
    pub host: Vec<u32>,
}

pub struct Slot {
    pub stage: Buf,
    pub work: Buf,
    pub ctl: Buf,
    pub dj: Buf,
    pub rstat: Buf,
    pub tcb: VkHandle,
    pub ccb: VkHandle,
    pub sem: VkHandle,
    pub fence: VkHandle,
    pub ds: VkHandle,
    pub qp: VkHandle,
    pub busy: bool,
    pub stamps: bool,
    pub up: u64,
    pub unw: u64,
    pub pend: Vec<SiftVkKey>,
}

impl Default for Slot {
    fn default() -> Self {
        Self {
            stage: Buf::default(),
            work: Buf::default(),
            ctl: Buf::default(),
            dj: Buf::default(),
            rstat: Buf::default(),
            tcb: VK_NULL,
            ccb: VK_NULL,
            sem: VK_NULL,
            fence: VK_NULL,
            ds: VK_NULL,
            qp: VK_NULL,
            busy: false,
            stamps: false,
            up: 0,
            unw: 0,
            pend: Vec::new(),
        }
    }
}

#[derive(Default)]
pub struct VkFns {
    pub gipa: Option<PfnGetInstanceProcAddr>,
    pub destroy_instance: Option<PfnDestroyInstance>,
    pub enum_phys_devs: Option<PfnEnumPhysDevs>,
    pub get_phys_props: Option<PfnGetPhysProps>,
    pub get_phys_props2: Option<PfnGetPhysProps2>,
    pub get_phys_feats2: Option<PfnGetPhysFeats2>,
    pub get_phys_mem_props2: Option<PfnGetPhysMemProps2>,
    pub get_phys_qfp: Option<PfnGetPhysQfp>,
    pub enum_dev_exts: Option<PfnEnumDevExts>,
    pub create_device: Option<PfnCreateDevice>,
    pub get_dev_proc_addr: Option<PfnGetDevProcAddr>,

    pub destroy_device: Option<PfnDestroyDevice>,
    pub get_dev_queue: Option<PfnGetDevQueue>,
    pub create_buffer: Option<PfnCreateBuffer>,
    pub destroy_buffer: Option<PfnDestroyBuffer>,
    pub get_buf_mem_req: Option<PfnGetBufMemReq>,
    pub alloc_mem: Option<PfnAllocMem>,
    pub free_mem: Option<PfnFreeMem>,
    pub bind_buf_mem: Option<PfnBindBufMem>,
    pub map_mem: Option<PfnMapMem>,
    pub unmap_mem: Option<PfnUnmapMem>,
    pub create_shader_mod: Option<PfnCreateShaderMod>,
    pub destroy_shader_mod: Option<PfnDestroyShaderMod>,
    pub create_dsl: Option<PfnCreateDsl>,
    pub destroy_dsl: Option<PfnDestroyDsl>,
    pub create_pl: Option<PfnCreatePl>,
    pub destroy_pl: Option<PfnDestroyPl>,
    pub create_pipe_cache: Option<PfnCreatePipeCache>,
    pub destroy_pipe_cache: Option<PfnDestroyPipeCache>,
    pub create_compute_pipes: Option<PfnCreateComputePipes>,
    pub destroy_pipe: Option<PfnDestroyPipe>,
    pub create_dpool: Option<PfnCreateDpool>,
    pub destroy_dpool: Option<PfnDestroyDpool>,
    pub alloc_ds: Option<PfnAllocDs>,
    pub update_ds: Option<PfnUpdateDs>,
    pub create_cpool: Option<PfnCreateCpool>,
    pub destroy_cpool: Option<PfnDestroyCpool>,
    pub alloc_cbs: Option<PfnAllocCbs>,
    pub begin_cb: Option<PfnBeginCb>,
    pub end_cb: Option<PfnEndCb>,
    pub reset_cb: Option<PfnResetCb>,
    pub cmd_bind_pipe: Option<PfnCmdBindPipe>,
    pub cmd_bind_ds: Option<PfnCmdBindDs>,
    pub cmd_push_const: Option<PfnCmdPushConst>,
    pub cmd_dispatch: Option<PfnCmdDispatch>,
    pub cmd_copy_buf: Option<PfnCmdCopyBuf>,
    pub cmd_fill_buf: Option<PfnCmdFillBuf>,
    pub cmd_barrier: Option<PfnCmdBarrier>,
    pub queue_submit: Option<PfnQueueSubmit>,
    pub create_fence: Option<PfnCreateFence>,
    pub destroy_fence: Option<PfnDestroyFence>,
    pub wait_fences: Option<PfnWaitFences>,
    pub reset_fences: Option<PfnResetFences>,
    pub create_sem: Option<PfnCreateSem>,
    pub destroy_sem: Option<PfnDestroySem>,
    pub create_qp: Option<PfnCreateQp>,
    pub destroy_qp: Option<PfnDestroyQp>,
    pub cmd_reset_qp: Option<PfnCmdResetQp>,
    pub cmd_write_ts: Option<PfnCmdWriteTs>,
    pub get_qp_res: Option<PfnGetQpRes>,
    pub dev_wait_idle: Option<PfnDevWaitIdle>,
}

/// Opaque device handle exported as `struct SiftVk` in `agg/vk/vk.h`.
pub struct SiftVk {
    pub lib: *mut c_void,
    pub fns: VkFns,
    pub inst: VkHandle,
    pub pd: VkHandle,
    pub dev: VkHandle,
    pub cq: VkHandle,
    pub tq: VkHandle,
    pub cf: u32,
    pub tf: u32,
    pub props: VkPhysicalDevicePropertiesRaw,
    pub mp: VkPhysicalDeviceMemoryProperties,
    pub caps: SiftVkCaps,
    pub lost: bool,
    pub inflight: bool,
    pub stamps: bool,
    pub split_queues: bool,
    pub test_lost: bool,
    pub test_timeout: bool,
    pub usable: bool,
    pub cancel: bool,
    pub err: [c_char; 256],
    pub account_fn: Option<unsafe extern "C" fn(*mut c_void, i64)>,
    pub account_arg: *mut c_void,
    pub accounted: i64,
    pub host_budget: u64,
    pub job_host_bytes: u64,
    pub cpool: VkHandle,
    pub tpool: VkHandle,
    pub shader_mod: [VkHandle; PL_N],
    pub dsl: VkHandle,
    pub pl: VkHandle,
    pub pipeline_cache: VkHandle,
    pub pipe: [VkHandle; PL_N],
    pub dpool: VkHandle,
    pub slot: [Slot; NSLOT],
    pub fast: [FastPipe; FAST_CACHE],
    pub tab: Vec<Tab>,
    pub tab_clock: u64,
    pub evict_gen: u64,
    pub verify_tabs: bool,
    pub no_fast: bool,
    pub arena: Buf,
    pub res: Buf,
    pub rinit: Buf,
    pub rhost: Buf,
    pub ht: Buf,
    pub out: Buf,
    pub hout: Buf,
    pub unbound: bool,
    pub res_words: u64,
    pub rbuf: Vec<u8>,
    pub released: bool,
    pub trimmed: bool,
    pub cache_want: u64,
    pub envelope: u64,
    pub topn_buf: Vec<u64>, // 2 u64s (16 bytes) per Cand
    pub nslab: u32,
    pub slab: Vec<Slab>,
    pub cur: i64,
    pub clock: u64,
    pub batch: u64,
    pub done_batch: u64,
    pub ent: Vec<Ent>,
    pub nent_max: u32,
    pub used: u32,
}

impl core::fmt::Debug for SiftVk {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftVk").finish_non_exhaustive()
    }
}

impl SiftVk {
    pub fn new_zeroed() -> Box<Self> {
        let mut tabs = Vec::with_capacity(TAB_MAX);
        for _ in 0..TAB_MAX {
            tabs.push(Tab::default());
        }
        Box::new(Self {
            lib: core::ptr::null_mut(),
            fns: VkFns::default(),
            inst: VK_NULL,
            pd: VK_NULL,
            dev: VK_NULL,
            cq: VK_NULL,
            tq: VK_NULL,
            cf: 0,
            tf: 0,
            props: VkPhysicalDevicePropertiesRaw::zeroed(),
            mp: VkPhysicalDeviceMemoryProperties {
                memory_type_count: 0,
                memory_types: [VkMemoryType::default(); VK_MAX_MEMORY_TYPES],
                memory_heap_count: 0,
                memory_heaps: [VkMemoryHeap::default(); VK_MAX_MEMORY_HEAPS],
            },
            caps: SiftVkCaps {
                name: [0; 128],
                software: false,
                rebar: false,
                uma: false,
                dedicated_transfer: false,
                ext_budget: false,
                ext_pci: false,
                subgroup_size: 0,
                shared_bytes: 0,
                pcie_gbps: 0.0,
                vram_gbps: 0.0,
                vram_bytes: 0,
                vram_budget_free: 0,
                table_bytes: 0,
                cache_bytes: 0,
                pci_bus: 0,
                pci_dev: 0,
            },
            lost: false,
            inflight: false,
            stamps: false,
            split_queues: false,
            test_lost: false,
            test_timeout: false,
            usable: false,
            cancel: false,
            err: [0; 256],
            account_fn: None,
            account_arg: core::ptr::null_mut(),
            accounted: 0,
            host_budget: 0,
            job_host_bytes: 0,
            cpool: VK_NULL,
            tpool: VK_NULL,
            shader_mod: [VK_NULL; PL_N],
            dsl: VK_NULL,
            pl: VK_NULL,
            pipeline_cache: VK_NULL,
            pipe: [VK_NULL; PL_N],
            dpool: VK_NULL,
            slot: [Slot::default(), Slot::default()],
            fast: [FastPipe::default(); FAST_CACHE],
            tab: tabs,
            tab_clock: 0,
            evict_gen: 0,
            verify_tabs: false,
            no_fast: false,
            arena: Buf::default(),
            res: Buf::default(),
            rinit: Buf::default(),
            rhost: Buf::default(),
            ht: Buf::default(),
            out: Buf::default(),
            hout: Buf::default(),
            unbound: false,
            res_words: 0,
            rbuf: Vec::new(),
            released: false,
            trimmed: false,
            cache_want: 0,
            envelope: 0,
            topn_buf: Vec::new(),
            nslab: 0,
            slab: Vec::new(),
            cur: -1,
            clock: 0,
            batch: 0,
            done_batch: 0,
            ent: Vec::new(),
            nent_max: 0,
            used: 0,
        })
    }
}

/// POSIX `sigset_t` buffer (128 bytes on Linux).
#[repr(C, align(8))]
#[derive(Copy, Clone)]
pub struct SigSet {
    pub raw: [u64; 16],
}

impl SigSet {
    pub const fn zeroed() -> Self {
        Self { raw: [0; 16] }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct Timespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

pub const RTLD_NOW: c_int = 2;
pub const RTLD_LOCAL: c_int = 0;
pub const CLOCK_MONOTONIC: c_int = 1;
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts::SIG_BLOCK;
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts::SIG_SETMASK;

unsafe extern "C" {
    #[link_name = "dlsym"]
    pub fn dlsym_gipa(handle: *mut c_void, symbol: *const c_char)
    -> Option<PfnGetInstanceProcAddr>;
    pub fn dlerror() -> *const c_char;
    pub fn clock_gettime(clk_id: c_int, tp: *mut Timespec) -> c_int;
    pub fn sift_vk_spv_shader(idx: c_int, bytes_out: *mut usize) -> *const u32;
}
#[allow(unused_imports)]
pub use sift_pg_base::abi::externs::dlclose;
#[allow(unused_imports)]
pub use sift_pg_base::abi::externs::dlopen;

#[inline]
pub unsafe fn sigfillset(set: *mut SigSet) -> c_int {
    unsafe { crate::pg::externs::sigfillset(set.cast()) }
}

#[inline]
pub unsafe fn pthread_sigmask(how: c_int, set: *const SigSet, oldset: *mut SigSet) -> c_int {
    unsafe { crate::pg::externs::pthread_sigmask(how, set.cast(), oldset.cast()) }
}
