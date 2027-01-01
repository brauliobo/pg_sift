//! The device that a session keeps open, as its settings name it.
use crate::device::Gpu;
use sift_gpu::vk_consts::SIFT_VK_RETRY_MS;
use std::time::Instant;

#[derive(Debug)]
pub struct Seat {
    pub gpu: Option<Gpu>,
    selector: String,
    software: bool,
    cache_bytes: u64,
    /// When the device could not be opened, and why.
    failed: Option<(Instant, String)>,
}
impl Default for Seat {
    fn default() -> Self {
        Self::new()
    }
}
impl Seat {
    pub const fn new() -> Self {
        Self { gpu: None, selector: String::new(), software: false, cache_bytes: 0, failed: None }
    }
    /// The device of these settings, opened when it is another one than before. It is not tried again soon after a failure.
    pub fn follow(&mut self, selector: &str, software: bool, cache_bytes: u64) -> Result<&mut Gpu, String> {
        let same = self.selector == selector && (self.software || !software);
        self.gpu.take_if(|gpu| !same || !gpu.is_usable());
        if self.gpu.is_none() {
            let asked = (self.selector.as_str(), self.software) == (selector, software);
            if let Some((when, why)) = &self.failed
                && asked
                && when.elapsed().as_secs_f64() * 1000.0 < SIFT_VK_RETRY_MS
            {
                return Err(why.clone());
            }
            (self.selector, self.software, self.cache_bytes) = (selector.into(), software, cache_bytes);
            let opened = Gpu::open(selector, software, cache_bytes);
            self.failed = opened.as_ref().err().map(|fault| (Instant::now(), fault.why.clone()));
            self.gpu = Some(opened.map_err(|fault| fault.why)?);
        }
        let gpu = self.gpu.as_mut().ok_or("no device is open")?;
        if cache_bytes != self.cache_bytes && gpu.set_cache(cache_bytes) {
            self.cache_bytes = cache_bytes;
        }
        Ok(gpu)
    }
}
