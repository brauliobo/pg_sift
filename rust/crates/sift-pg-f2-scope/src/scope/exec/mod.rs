pub(crate) mod cube;
pub mod dimension_filter;
pub mod dimensions;
pub mod lookup_dist;
pub mod lookup_exec;
pub mod lookup_prep;
pub mod map_dim;
pub mod map_each;
pub mod merge;
pub mod read;
pub mod run;
pub mod spec_pack;
pub mod two_scope;
pub mod views;

fn empty_cubes(count: usize) -> Vec<crate::shared::SiftScopeCubeAccC> {
    std::iter::repeat_with(crate::shared::SiftScopeCubeAccC::default).take(count).collect()
}
