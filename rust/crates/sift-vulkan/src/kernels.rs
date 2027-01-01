//! The kernels: those that run any program, and those made for the shape of one.
use crate::driver::{Device, Layout, Pipeline, Shader};
use sift_gpu::fast_shape::{FastJobView, analyze_fast_shape};
use sift_gpu::job::{Fault, Job, JobSpec};
use sift_gpu::vk_consts::{FAST_CACHE, FastShape};
use sift_gpu::vk_types::{SIFT_VK_ACT_WORDS, SIFT_VK_CF_ALL_VALID, SIFT_VK_MAXKEYS};

/// Numbered as in [`SHADERS`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fixed {
    Unpack,
    Decode,
    Ungrouped,
    Dense,
    Hash,
    Compact,
    TopK,
    TopN,
}
const FIXED: usize = 8;
#[cfg(feature = "vulkan")]
macro_rules! shader {
    ($name:literal) => {
        &include!(concat!("../../../../shaders/vk/spv_", $name, ".inc"))
    };
}
/// The code of each kernel, the fast ones last in the order of the modes.
#[cfg(feature = "vulkan")]
static SHADERS: [&[u32]; FIXED + 3] = [
    shader!("lz4"),
    shader!("decode"),
    shader!("ungrouped"),
    shader!("dense"),
    shader!("hash"),
    shader!("ht_compact"),
    shader!("ht_topk"),
    shader!("topn"),
    shader!("fast_ungrouped"),
    shader!("fast_dense"),
    shader!("fast_hash"),
];
#[cfg(not(feature = "vulkan"))]
static SHADERS: [&[u32]; 0] = [];

#[derive(Debug)]
struct Fast {
    mode: usize,
    constants: [u32; sift_gpu::vk_consts::FAST_NSC],
    pipeline: Pipeline,
    used: u64,
}
#[derive(Clone, Copy, Debug)]
pub enum Kernel {
    Fixed(Fixed),
    Fast(usize),
}
#[derive(Debug)]
pub struct Kernels {
    fixed: Vec<Pipeline>,
    fast_code: Vec<Shader>,
    fast: Vec<Fast>,
    clock: u64,
}
impl Kernels {
    pub fn new(device: &Device, layout: &Layout) -> Result<Self, Fault> {
        let Some((fixed, fast)) = SHADERS.split_at_checked(FIXED) else {
            return Err(Fault::failed("this build has no Vulkan support (build with VULKAN=1)"));
        };
        let compile = |code: &&'static [u32]| layout.pipeline(&device.shader(code)?, &[]);
        Ok(Self {
            fixed: fixed.iter().map(compile).collect::<Result<_, _>>()?,
            fast_code: fast.iter().map(|code| device.shader(code)).collect::<Result<_, _>>()?,
            fast: Vec::new(),
            clock: 0,
        })
    }
    pub fn fixed(&self, kernel: Fixed) -> &Pipeline {
        &self.fixed[kernel as usize]
    }
    pub fn get(&self, kernel: Kernel) -> &Pipeline {
        match kernel {
            Kernel::Fixed(kernel) => self.fixed(kernel),
            Kernel::Fast(at) => &self.fast[at].pipeline,
        }
    }
    /// The kernel for a shape, compiled when it is not one of the last used.
    pub fn fast(&mut self, layout: &Layout, mode: u32, shape: &FastShape) -> Result<Kernel, Fault> {
        let mode = mode as usize;
        self.clock += 1;
        let known = self.fast.iter().position(|fast| fast.mode == mode && fast.constants == shape.sc);
        let at = known.map_or_else(
            || {
                let pipeline = layout.pipeline(&self.fast_code[mode], &shape.sc)?;
                if self.fast.len() == FAST_CACHE {
                    let oldest = (0..FAST_CACHE).min_by_key(|&i| self.fast[i].used);
                    oldest.map(|at| self.fast.swap_remove(at));
                }
                self.fast.push(Fast { mode, constants: shape.sc, pipeline, used: 0 });
                Ok(self.fast.len() - 1)
            },
            Ok,
        )?;
        self.fast[at].used = self.clock;
        Ok(Kernel::Fast(at))
    }
}
fn shape_of(spec: &JobSpec, ops: &[u32], shared_bytes: u32, no_nulls: impl Fn(usize) -> bool) -> Option<FastShape> {
    let view = FastJobView {
        mode: spec.mode,
        ncols: spec.ncols,
        where_slot: spec.where_slot,
        nkeys: spec.nkeys,
        key_reg: &spec.key_reg[..SIFT_VK_MAXKEYS],
        naggs: spec.naggs,
        agg: &spec.agg,
        dense_span: spec.dense_span,
        ops,
        nops: ops.len() / SIFT_VK_ACT_WORDS,
    };
    let mut shape = FastShape::default();
    analyze_fast_shape(&view, shared_bytes, no_nulls, &mut shape).then_some(shape)
}
/// Whether a kernel made for its shape can run the program `ops`, before its granules are known.
pub fn is_fast(spec: &JobSpec, ops: &[u32], shared_bytes: u32) -> bool {
    shape_of(spec, ops, shared_bytes, |_| false).is_some()
}
pub(crate) fn fast_shape(job: &Job<'_>, shared_bytes: u32) -> Option<FastShape> {
    shape_of(&job.spec, job.ops, shared_bytes, |column| {
        let valid = |chunk: &sift_gpu::job::Chunk<'_>| chunk.flags & SIFT_VK_CF_ALL_VALID != 0;
        job.granules.iter().all(|granule| job.chunk(granule, column).is_some_and(valid))
    })
}
