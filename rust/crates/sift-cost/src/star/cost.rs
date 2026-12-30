//! Star-schema hash & dense dimension probe/load/spill costing
//! (`src/agg/star/cost.{h,c}`).

pub const STAR_MAX_DIMS: usize = 16;
