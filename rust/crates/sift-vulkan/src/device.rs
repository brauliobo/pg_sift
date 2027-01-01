//! A device in use, and what it keeps between jobs.
use crate::adapter::{Kind, choose, list};
use crate::batch::LaneState;
use crate::cache::Arena;
use crate::driver::{Buffer, COPY_FROM, COPY_TO, Commands, Device, KERNEL, Layout, Place, Quiet};
use crate::kernels::Kernels;
use crate::ledger::{Charge, Ledger};
use crate::sys::*;
use sift_gpu::chunk_cache::slabs_for;
use sift_gpu::job::{Candidate, Fault, JobSpec, Status};
use sift_gpu::vk_consts::{
    HOUT_CHUNK, HT_RETAIN_MAX, MIN_SLABS, OUT_RETAIN_MAX, RES_MIN_WORDS, SIFT_VK_CACHE_MIN, SIFT_VK_HOST_MAX_BYTES,
    SIFT_VK_RES_ACC_OFF, SIFT_VK_VRAM_FIXED, SLAB_BYTES,
};
use sift_gpu::vk_types::SiftVkKey;
use std::rc::Rc;

/// The least size of a buffer that grows with the jobs.
const JOB_BUFFER_MIN: u64 = 1 << 20;

/// What the choice between the CPU and the device needs to know.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Caps {
    pub software: bool,
    /// The host writes to the memory of the device without a copy.
    pub rebar: bool,
    pub shared_bytes: u32,
    pub pcie_gbps: f64,
    /// What the tables of a job may take beside the least cache.
    pub table_bytes: u64,
    pub cache_bytes: u64,
    name: [u8; 128],
}
impl Default for Caps {
    fn default() -> Self {
        Self {
            software: false,
            rebar: false,
            shared_bytes: 0,
            pcie_gbps: 0.0,
            table_bytes: 0,
            cache_bytes: 0,
            name: [0; 128],
        }
    }
}
impl Caps {
    pub fn name(&self) -> String {
        let end = self.name.iter().position(|&byte| byte == 0).unwrap_or(self.name.len());
        String::from_utf8_lossy(&self.name[..end]).into_owned()
    }
}
/// Memory of the host that a job counts against its budget.
#[derive(Debug)]
pub(crate) struct HostVec<T> {
    pub items: Vec<T>,
    _charge: Charge,
}
/// The buffers that grow with the jobs.
#[derive(Debug, Default)]
pub(crate) struct JobBuffers {
    table: Option<Buffer>,
    out: Option<Buffer>,
    pub out_host: Option<Buffer>,
    state: Option<Buffer>,
    start: Option<Buffer>,
    pub state_host: Option<Buffer>,
}
/// They all, large enough for a job.
#[derive(Debug)]
pub(crate) struct Ready<'a> {
    /// The hash table.
    pub table: &'a mut Buffer,
    /// The groups or the candidates, and where the host reads them.
    pub out: &'a mut Buffer,
    /// The counters and the accumulators, what they start with, and where the host reads them.
    pub state: &'a mut Buffer,
    pub start: &'a mut Buffer,
    pub state_host: &'a mut Buffer,
}
/// The bytes that a job needs in them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Need {
    pub table: u64,
    pub out: u64,
    /// The words after the counters.
    pub state_words: u32,
}
/// The buffer in `slot`, made anew when it is too small.
pub(crate) fn grow<'a>(
    slot: &'a mut Option<Buffer>,
    device: &Device,
    ledger: &Ledger,
    bytes: u64,
    place: Place,
) -> Result<&'a mut Buffer, Fault> {
    if slot.as_ref().is_none_or(|buffer| buffer.bytes() < bytes) {
        *slot = None;
        *slot = Some(device.buffer(bytes, place, ledger)?);
    }
    slot.as_mut().ok_or_else(|| Fault::failed("a buffer is missing"))
}
impl JobBuffers {
    pub fn ready(&mut self, device: &Device, ledger: &Ledger, need: Need) -> Result<Ready<'_>, Fault> {
        let least = |bytes: u64| bytes.max(JOB_BUFFER_MIN);
        let state = (u64::from(SIFT_VK_RES_ACC_OFF) + u64::from(need.state_words)).max(RES_MIN_WORDS) * 8;
        grow(&mut self.out_host, device, ledger, least(need.out.min(HOUT_CHUNK)), Place::Readback)?;
        Ok(Ready {
            table: grow(&mut self.table, device, ledger, least(need.table), Place::Device)?,
            out: grow(&mut self.out, device, ledger, least(need.out), Place::Device)?,
            state: grow(&mut self.state, device, ledger, state, Place::Device)?,
            start: grow(&mut self.start, device, ledger, state, Place::Upload)?,
            state_host: grow(&mut self.state_host, device, ledger, state, Place::Readback)?,
        })
    }
    /// The results on the device and on the host.
    pub fn results(&mut self) -> Option<(&Buffer, &mut Buffer)> {
        self.out.as_ref().zip(self.out_host.as_mut())
    }
    pub fn states(&mut self) -> Option<(&Buffer, &mut Buffer)> {
        self.state.as_ref().zip(self.state_host.as_mut())
    }
    /// Gives back what only a large job needs.
    fn trim(&mut self) {
        self.table.take_if(|table| table.bytes() > HT_RETAIN_MAX);
        self.out.take_if(|out| out.bytes() > OUT_RETAIN_MAX);
    }
}

/// A device that runs jobs, one at a time.
#[derive(Debug)]
pub struct Gpu {
    pub(crate) lanes: [LaneState; 2],
    pub(crate) buffers: JobBuffers,
    /// `None` after [`Gpu::release`], until the next job.
    pub(crate) arena: Option<Arena>,
    pub(crate) kernels: Kernels,
    pub(crate) layout: Rc<Layout>,
    /// Results that are longer than the buffers of the host, and the best candidates of a top N.
    pub(crate) long: Option<HostVec<i64>>,
    pub(crate) best: Option<HostVec<Candidate>>,
    pub(crate) device: Device,
    pub(crate) ledger: Ledger,
    /// The part of the ledger that the budget of a job limits.
    pub(crate) work: Ledger,
    pub(crate) caps: Caps,
    /// What the device could lend when it was opened, all of it and the part that this one keeps to.
    pub(crate) free_bytes: u64,
    envelope: u64,
    cache_bytes: u64,
    /// What a job may take of the host when it does not say.
    pub host_budget: u64,
    /// For tests: makes the next answer end so, and leaves the fast kernels aside.
    pub fail_next: Option<Status>,
    pub only_machine: bool,
}
/// The family of the queue that computes, the one that copies, and whether the first has a clock.
fn pick_families(families: &[VkQueueFamilyProperties], tick: f32) -> Option<(u32, u32, bool)> {
    let last = |test: &dyn Fn(u32) -> bool| families.iter().rposition(|family| test(family.queueFlags));
    let own = |flags: u32| flags & VK_QUEUE_COMPUTE_BIT != 0 && flags & VK_QUEUE_GRAPHICS_BIT == 0;
    let compute = last(&own).or_else(|| families.iter().position(|f| f.queueFlags & VK_QUEUE_COMPUTE_BIT != 0))?;
    let busy = VK_QUEUE_COMPUTE_BIT | VK_QUEUE_GRAPHICS_BIT;
    let copy = last(&|flags| flags & VK_QUEUE_TRANSFER_BIT != 0 && flags & busy == 0).unwrap_or(compute);
    Some((compute as u32, copy as u32, families[compute].timestampValidBits > 0 && tick > 0.0))
}
impl Gpu {
    /// Opens the device that `selector` names, as [`choose`] does, with a cache of up to `cache_bytes`.
    pub fn open(selector: &str, software: bool, cache_bytes: u64) -> Result<Self, Fault> {
        let _quiet = Quiet::new();
        let found = list()?;
        let Some(found) = choose(&found, selector, software) else {
            return Err(Fault::failed(if selector.is_empty() {
                "no usable hardware Vulkan device (sift.gpu = on takes a software one)".into()
            } else {
                format!("no Vulkan device matches \"{selector}\"")
            }));
        };
        if let Some(why) = &found.refused {
            return Err(Fault::failed(format!("\"{}\": {why}", found.name)));
        }
        let (adapter, limits) = (&found.adapter, &found.adapter.properties.limits);
        let (compute, copy, timed) = pick_families(&adapter.queue_families(), limits.timestampPeriod)
            .ok_or_else(|| Fault::failed("device has no compute queue"))?;
        let device = Device::open(adapter, compute, copy)?;
        let ledger = Ledger::default();
        let shares_memory = matches!(found.kind, Kind::Integrated | Kind::Software);
        let envelope = adapter.free_bytes() / if shares_memory { 16 } else { 2 };
        let arena = Arena::open(&device, &ledger, envelope, cache_bytes)?;
        let layout = Rc::new(Layout::new(&device)?);
        let mut caps = Caps {
            software: found.kind == Kind::Software,
            rebar: has_rebar(&adapter.memory),
            shared_bytes: limits.maxComputeSharedMemorySize,
            pcie_gbps: found.link_gbps,
            table_bytes: envelope.saturating_sub(SIFT_VK_VRAM_FIXED + SIFT_VK_CACHE_MIN),
            cache_bytes: arena.buffer.bytes(),
            ..Caps::default()
        };
        caps.name.iter_mut().zip(found.name.bytes().take(127)).for_each(|(to, byte)| *to = byte);
        Ok(Self {
            lanes: [LaneState::new(&device, &layout, timed)?, LaneState::new(&device, &layout, timed)?],
            buffers: JobBuffers::default(),
            arena: Some(arena),
            kernels: Kernels::new(&device, &layout)?,
            layout,
            long: None,
            best: None,
            free_bytes: adapter.free_bytes(),
            device,
            work: ledger.part(),
            ledger,
            caps,
            envelope,
            cache_bytes,
            host_budget: SIFT_VK_HOST_MAX_BYTES,
            fail_next: None,
            only_machine: false,
        })
    }
    pub fn caps(&self) -> &Caps {
        &self.caps
    }
    pub fn is_usable(&self) -> bool {
        self.device.is_usable()
    }
    /// The bytes of the host that the device holds.
    pub fn host_ledger(&self) -> &Ledger {
        &self.ledger
    }
    /// Waits for every lane.
    pub(crate) fn settle(&mut self) -> Result<(), Fault> {
        self.lanes.iter_mut().try_for_each(|lane| lane.lane.wait(&|| false))
    }
    /// Runs commands that need no kernel, and waits for them.
    pub(crate) fn run_once(
        &mut self,
        cancelled: &dyn Fn() -> bool,
        record: impl FnOnce(&mut Commands<'_>, &mut JobBuffers, Option<&Arena>),
    ) -> Result<(), Fault> {
        let lane = &mut self.lanes[0].lane;
        lane.submit(|commands| {
            commands.barrier(KERNEL | COPY_TO, COPY_FROM);
            record(commands, &mut self.buffers, self.arena.as_ref());
        })?;
        lane.wait(cancelled)
    }
    pub(crate) fn budget(&self, spec: &JobSpec) -> u64 {
        if spec.host_budget > 0 { spec.host_budget } else { self.host_budget }
    }
    /// Counts `bytes` of the host for a job, when its budget has them.
    pub(crate) fn host_bytes(&self, spec: &JobSpec, bytes: u64) -> Option<Charge> {
        (self.work.bytes().saturating_add(bytes) <= self.budget(spec)).then(|| self.work.charge(bytes))
    }
    pub(crate) fn host_vec<T>(&self, spec: &JobSpec, items: usize, what: &str) -> Result<HostVec<T>, Fault> {
        let charge = self.host_bytes(spec, (items * size_of::<T>()) as u64);
        let charge = charge.ok_or_else(|| Fault::failed(format!("{what} exceeds the host memory budget")))?;
        Ok(HostVec { items: Vec::with_capacity(items), _charge: charge })
    }
    fn slabs(&self, bytes: u64) -> u32 {
        slabs_for(self.device.adapter().properties.limits.maxStorageBufferRange, self.envelope, bytes)
    }
    fn resize_cache(&mut self, slabs: u32) -> Result<(), Fault> {
        if self.arena.as_ref().is_none_or(|arena| arena.chunks.slabs() == slabs) {
            return Ok(());
        }
        if slabs < MIN_SLABS {
            return Err(Fault::failed("the cache would be too small"));
        }
        self.settle()?;
        let mut buffer = self.device.buffer(u64::from(slabs) * SLAB_BYTES, Place::Device, &self.ledger)?;
        let pieces = self.arena.as_ref().map_or_else(Vec::new, |arena| arena.pieces(slabs));
        if !pieces.is_empty() {
            self.run_once(&|| false, |commands, _, arena| {
                if let Some(arena) = arena {
                    commands.copy(&arena.buffer, &mut buffer, &pieces);
                }
            })?;
        }
        if let Some(arena) = &mut self.arena {
            arena.replace(buffer);
        }
        Ok(())
    }
    /// Sets the size of the cache; false when the device has no room for it.
    pub fn set_cache(&mut self, bytes: u64) -> bool {
        let slabs = self.slabs(bytes);
        if self.resize_cache(slabs).is_err() {
            return false;
        }
        self.cache_bytes = bytes;
        self.caps.cache_bytes = u64::from(slabs) * SLAB_BYTES;
        true
    }
    /// Shrinks the cache to what `tables` bytes of tables leave it, or lets it grow back.
    pub fn fit_cache(&mut self, tables: u64) -> bool {
        let room = self.caps.table_bytes.saturating_sub(tables) + SIFT_VK_CACHE_MIN;
        self.envelope == 0 || self.resize_cache((self.caps.cache_bytes.min(room) / SLAB_BYTES) as u32).is_ok()
    }
    /// For each chunk 1 when the device holds it, or 0.
    pub fn resident(&self, keys: &[SiftVkKey]) -> Vec<u8> {
        let holds = |key| self.arena.as_ref().is_some_and(|arena| arena.chunks.find(key).is_some());
        keys.iter().map(|key| u8::from(holds(key))).collect()
    }
    /// Gives back the buffers of the jobs, and with `cache` the chunks too; false while a job still runs.
    pub fn release(&mut self, cache: bool) -> bool {
        if self.settle().is_err() {
            return false;
        }
        self.buffers = JobBuffers::default();
        self.lanes.iter_mut().for_each(LaneState::release);
        (self.long, self.best) = (None, None);
        if cache {
            self.arena = None;
            self.caps.cache_bytes = 0;
        }
        true
    }
    /// The cache, opened again after [`Self::release`].
    pub(crate) fn revive(&mut self) -> Result<(), Fault> {
        if self.arena.is_none() {
            let arena = Arena::open(&self.device, &self.ledger, self.envelope, self.cache_bytes)?;
            self.caps.cache_bytes = arena.buffer.bytes();
            self.arena = Some(arena);
        }
        Ok(())
    }
    /// What is left to do after a job.
    pub(crate) fn tidy(&mut self) {
        if let Some(arena) = &mut self.arena {
            arena.chunks.release();
            arena.count_host_bytes();
        }
        if !self.lanes.iter().any(|lane| lane.lane.is_running()) {
            self.arena.iter_mut().for_each(Arena::drop_stale_tables);
            self.buffers.trim();
        }
    }
}
/// Whether the host sees a large part of the memory of the device itself.
fn has_rebar(memory: &VkPhysicalDeviceMemoryProperties) -> bool {
    let both = VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT | VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT;
    memory.memoryTypes[..memory.memoryTypeCount as usize]
        .iter()
        .any(|kind| kind.propertyFlags & both == both && memory.memoryHeaps[kind.heapIndex as usize].size >= 512 << 20)
}
