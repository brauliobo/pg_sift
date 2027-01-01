//! The device of a scan: the one of the worker that all sessions share, or one of this session alone.
use crate::gpu::shared::{Ask, GpuShared, Kind, Want, refused};
use crate::gpu::worker::TOO_LONG;
use crate::gpu::{device, settings};
use crate::host::gpu_shared;
use core::cell::RefCell;
use sift_gpu::job::{Job, Report, Status};
use sift_gpu::scan_exec::{GPU_MODE_AUTO, GpuConnCaps};
use sift_gpu::shm::SIFT_GPU_STAGE_BYTES;
use sift_gpu::vk_types::SiftVkKey;
use sift_gpu::wire::{JobShape, KEY_BYTES, Parcel};
use sift_gpu::worker_proto::local_host_budget;
use sift_host::SiftError;
use sift_pg_base::pg::check_interrupts;
use sift_pg_base::pg::latch;
use sift_vulkan::adapter::why_none;
use sift_vulkan::{Caps, IS_BUILT};

/// The chunks that a job on a device of this session brings at most.
const OWN_BATCH_BYTES: u64 = 128 << 20;
/// Whether the host has a device for `auto`, by the name of the device that was asked for.
type Probe = Option<(String, Option<String>)>;
sift_pg_base::pg_backend_local! {
    static PROBE: RefCell<Probe> = const { RefCell::new(None) };
}
fn why_no_device() -> Option<String> {
    let name = settings::device();
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        match &*probe {
            Some((asked, why)) if *asked == name => why.clone(),
            _ => {
                let why = why_none(&name);
                probe.insert((name, why)).1.clone()
            }
        }
    })
}

/// A device that runs the jobs of a scan.
#[derive(Debug)]
pub struct GpuConn {
    /// `None` for a device of this session alone.
    worker: Option<&'static GpuShared>,
    caps: Caps,
}
impl GpuConn {
    /// Finds the device that `sift.gpu` names, or says why there is none.
    pub fn open(allow_own: bool) -> Result<Result<Self, String>, SiftError> {
        if !IS_BUILT {
            return Ok(Err("this build has no Vulkan support (build with VULKAN=1)".into()));
        }
        if settings::mode() == GPU_MODE_AUTO
            && gpu_shared(false)?.is_none()
            && let Some(why) = why_no_device()
        {
            return Ok(Err(why));
        }
        let mut why = "there is no shared memory for the GPU worker".into();
        if let Some(shared) = gpu_shared(true)? {
            match shared.ensure_worker()? {
                Ok(caps) => return Ok(Ok(Self { worker: Some(shared), caps })),
                Err(no_worker) => why = no_worker,
            }
        }
        if !allow_own {
            return Ok(Err(why));
        }
        let opened = device::open_own(&Want::of_session(), local_host_budget(settings::work_mem_kb()));
        Ok(opened.map(|caps| Self { worker: None, caps }))
    }
    pub fn caps(&self) -> GpuConnCaps {
        let shared = self.worker.is_some();
        GpuConnCaps {
            software: self.caps.software,
            shared,
            rebar: self.caps.rebar,
            pcie_gbps: self.caps.pcie_gbps,
            cache_bytes: self.caps.cache_bytes,
            table_bytes: self.caps.table_bytes,
            batch_bytes: if shared { SIFT_GPU_STAGE_BYTES as u64 } else { OWN_BATCH_BYTES },
            shared_bytes: self.caps.shared_bytes,
            device_name: self.caps.name(),
        }
    }
    pub fn run(&self, job: &Job<'_>) -> Result<Report, SiftError> {
        let Some(shared) = self.worker else {
            let report = device::with(|gpu| Report::from(gpu.run(job, &latch::is_cancelled)));
            let report = report.unwrap_or_else(|| refused(Status::Failed, "no device is open"));
            if report.status == Status::Cancelled {
                check_interrupts()?;
            }
            return Ok(report);
        };
        let parcel = Parcel::job(job);
        if parcel.left() > crate::consts::MAX_ALLOC_SIZE {
            return Ok(refused(Status::Failed, TOO_LONG));
        }
        let (want, shape) = (Want::of_session(), JobShape::of(job));
        shared.ask(Ask { want, kind: Kind::Run, spec: job.spec, shape, ..Ask::default() }, parcel)
    }
    /// For each chunk 1 when the device holds it and can keep it beside `tables` bytes of tables, or 0.
    pub fn resident(&self, tables: u64, keys: &[SiftVkKey]) -> Result<Vec<u8>, SiftError> {
        let Some(shared) = self.worker else {
            let found = device::with(|gpu| gpu.fit_cache(tables).then(|| gpu.resident(keys))).flatten();
            return Ok(found.unwrap_or_else(|| vec![0; keys.len()]));
        };
        let mut found = Vec::with_capacity(keys.len());
        for keys in keys.chunks(SIFT_GPU_STAGE_BYTES / KEY_BYTES) {
            let ask = Ask { want: Want::of_session(), kind: Kind::Resident, tables, ..Ask::default() };
            let report = shared.ask(ask, Parcel::keys(keys))?;
            found.extend(report.bytes().chain(core::iter::repeat(0)).take(keys.len()));
        }
        Ok(found)
    }
}
