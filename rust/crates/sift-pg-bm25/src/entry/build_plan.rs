use sift_bm25::build_plan::ParallelBuildLayout;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftBuildParLayoutC {
    pub participants: usize,
    pub partitions: usize,
    pub unique_offset: usize,
    pub parts_offset: usize,
    pub spool_offset: usize,
    pub spool_budget: usize,
    pub queue_offset: usize,
    pub shared_size: usize,
    pub budget: usize,
    pub resident_budget: usize,
}
impl From<ParallelBuildLayout> for SiftBuildParLayoutC {
    fn from(r: ParallelBuildLayout) -> Self {
        Self {
            participants: r.participants,
            partitions: r.partitions,
            unique_offset: r.unique_offset,
            parts_offset: r.parts_offset,
            spool_offset: r.spool_offset,
            spool_budget: r.spool_budget,
            queue_offset: r.queue_offset,
            shared_size: r.shared_size,
            budget: r.budget,
            resident_budget: r.resident_budget,
        }
    }
}
