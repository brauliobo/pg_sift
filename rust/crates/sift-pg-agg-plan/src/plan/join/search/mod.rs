use crate::pg::{node_ptr, planner_list, planner_node, planner_oids};
use crate::plan::host::client;
use crate::plan::join::search::ext::{dg, rels, ro};
mod arms;
mod choices;
mod dense;
pub(crate) mod dimensions;
pub(crate) mod errors;
pub mod exports;
pub mod ext;
mod paths;
pub(crate) mod pg;
mod placeholder;
#[cfg(feature = "testing")]
pub use placeholder::column_free_safe;
mod probe;
mod reads;
pub(crate) mod relations;
mod residual;
mod seed_dims;
pub(crate) mod spec;
mod values;
use crate::plan::join::pg::{p_u64, pc_u64, u64_p};
use sift_col_api::agg_join::host::JoinHost;
use sift_host::SiftError;
pub(crate) const HOST: PgJoinHost = PgJoinHost;
pub(crate) struct PgJoinHost;
impl JoinHost for PgJoinHost {
    type Error = SiftError;
    #[inline]
    fn bms_read(&self, bms_ptr: u64) -> Result<sift_col_api::agg_join::host::RelSet, Self::Error> {
        if bms_ptr == 0 {
            return Ok(sift_col_api::agg_join::host::RelSet::empty());
        }
        // SAFETY: `bms_ptr` is a live PostgreSQL `Bitmapset` passed by the planner.
        let words = unsafe { sift_pg_sys::pg_bitmap_words(pc_u64(bms_ptr)) };
        Ok(sift_col_api::agg_join::host::RelSet::from_words(words))
    }
    #[inline]
    fn list_len(&self, list_ptr: u64) -> Result<usize, Self::Error> {
        Ok(client::list_length(pc_u64(list_ptr)) as usize)
    }
    #[inline]
    fn list_ptrs(&self, list_ptr: u64) -> Result<sift_host::StackVec<u64, 16>, Self::Error> {
        Ok(sift_host::StackVec::from_slice(client::ptr_list_slice(planner_list(&node_ptr(list_ptr)))))
    }
    #[inline]
    fn list_oids(&self, list_ptr: u64) -> Result<Vec<u32>, Self::Error> {
        Ok(planner_oids(&node_ptr(list_ptr)).iter().collect())
    }
    #[inline]
    fn pg_equal(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        if a == b {
            return Ok(true);
        }
        if a == 0 || b == 0 {
            return Ok(false);
        }
        Ok(crate::plan::host::join::equal(p_u64(a), p_u64(b))? != 0)
    }
    #[inline]
    fn node_tag(&self, node: u64) -> Result<u32, Self::Error> {
        if node == 0 {
            return Ok(0);
        }
        Ok(crate::plan::host::join::jpg_node_tag(planner_node(&node_ptr(node).cast()))? as u32)
    }
    #[inline]
    fn path_rels(&self, path: u64) -> Result<sift_col_api::agg_join::host::RelSet, Self::Error> {
        if path == 0 {
            return Ok(sift_col_api::agg_join::host::RelSet::empty());
        }
        // SAFETY: the host callback receives a live Path including its parent and relation sets.
        let path = unsafe { sift_pg_base::pg::planner::live::<sift_pg_sys::pg::Path, _>(pc_u64::<u8>(path))? };
        let Some(parent) = path.parent() else { return Ok(sift_col_api::agg_join::host::RelSet::empty()) };
        let relids = if matches!(parent.reloptkind().0, 2 | 3) { parent.top_parent_relids() } else { parent.relids() };
        self.bms_read(u64_p(relids.as_ptr()))
    }
    #[inline]
    fn path_whole_input(&self, path: u64) -> Result<u64, Self::Error> {
        if path == 0 {
            return Ok(0);
        }
        Ok(crate::plan::host::join::structs::path_whole_sub(planner_node(&node_ptr(path)), 0)?)
    }
    #[inline]
    fn path_info(&self, path: u64) -> Result<sift_col_api::agg_join::host::PathInfo, Self::Error> {
        if path == 0 {
            return Ok(sift_col_api::agg_join::host::PathInfo::default());
        }
        // SAFETY: the host callback supplies a live path.
        let p = unsafe { sift_pg_base::pg::planner::live::<sift_pg_sys::pg::Path, _>(pc_u64::<u8>(path))? };
        let (code, sub, scan) =
            crate::plan::host::join::complex::jpg_path_tag_and_sub(planner_node(&p.as_ptr().cast()));
        let rok = p.parent().map_or(99, |r| r.reloptkind().0);
        let pi = p.param_info().map_or(0, |info| u64_p(info.as_ptr()));
        Ok(sift_col_api::agg_join::host::PathInfo {
            tag: (code & 0xff) as u32,
            is_scan: scan,
            has_param_info: pi != 0,
            is_upper_rel: matches!(rok, 4 | 5),
            parallel_safe: p.parallel_safe(),
            parallel_aware: p.parallel_aware(),
            has_pathkeys: !p.pathkeys().is_empty(),
            parent_baserel: rok == 0,
            parent_other_member: rok == 2,
            subpath_or_list: sub,
            parent: p.parent().map_or(0, |r| u64_p(r.as_ptr())),
            param_info: pi,
        })
    }
    fn pg(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error> {
        crate::plan::join::search::pg::handle_pg(op, a, b, c)
    }
    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], Self::Error> {
        match op {
            220..=226 => rels::handle_td_ext(op, a, b, c, in_u64, in_i32, io_u8),
            240..=255 => ro::handle_ro_ext(op, a, b, c, in_u64),
            281..=288 => dg::handle_dg_ext(op, a, b, c, in_u64, in_i32, io_u8),
            _ => crate::plan::join::search::pg::handle_shared_ext(op, a, b, in_u64, in_i32),
        }
    }
}
