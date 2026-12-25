//! Vulkan compute backend replacing `src/agg/vk/{cache,dev,fast,fin,job,mem,pipe,run,seat,tab,test}.c`.

pub mod abi;
pub mod cache;
pub mod dev;
pub mod dev_probe;
pub mod fast;
pub mod job;
pub mod mem;
pub mod pipe;
pub mod run;
pub mod run_finish;
#[allow(missing_debug_implementations)]
pub mod state;
#[allow(missing_debug_implementations)]
pub mod vk_raw;
