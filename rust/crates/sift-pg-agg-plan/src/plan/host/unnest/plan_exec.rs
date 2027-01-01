use crate::pg::required_node;
use crate::plan::host::exec;
use crate::plan::unnest::host::requests;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_sys::pg::{PlannerInfo, RelOptInfo};
impl requests::PlannerInfo {
    pub fn execute(self) -> Result<Self, SiftError> {
        let root = required_node::<PlannerInfo>(&self.arg0)?;
        let mut r = Self::default();
        r.arg0 = root.parse().as_ptr().cast();
        if let Some(global) = root.glob() {
            r.arg1 = global.subroots().as_ptr().cast();
            r.arg2 = global.subplans().as_ptr().cast();
            r.u64s[0] = global.as_ptr() as u64;
        }
        r.arg3 = root.all_baserels().as_ptr().cast();
        r.arg4 = root.outer_join_rels().as_ptr().cast();
        r.arg5 = root.join_info_list().as_ptr().cast();
        r.arg6 = root.parent_root().as_ptr().cast();
        r.arg7 = root.plan_params().as_ptr().cast();
        r.i32s[0] = root.simple_rel_array_size();
        r.u64s[1] = root.init_plans().as_ptr() as u64;
        Ok(r)
    }
}
impl requests::RelationPaths {
    pub fn execute(self) -> Result<Self, SiftError> {
        let rel = required_node::<RelOptInfo>(&self.arg0)?;
        let mut r = Self::default();
        r.i32s[..3].copy_from_slice(&[rel.relid() as i32, rel.reloptkind().0 as i32, rel.rtekind().0 as i32]);
        r.u32s[0] = rel.reltablespace();
        r.f64s[0] = rel.rows();
        r.f64s[1] = rel.tuples();
        r.arg0 = rel.relids().as_ptr().cast();
        r.arg1 = rel.lateral_relids().as_ptr().cast();
        r.arg2 = rel.joininfo().as_ptr().cast();
        r.arg3 = rel.baserestrictinfo().as_ptr().cast();
        if let Some(target) = rel.reltarget() {
            r.arg4 = target.as_ptr().cast();
            r.arg5 = target.exprs().as_ptr().cast();
        }
        r.arg6 = rel.cheapest_total_path().as_ptr().cast();
        r.arg7 = rel.pathlist().as_ptr().cast();
        Ok(r)
    }
}
impl requests::VectorExpr {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        use exec::runtime;
        runtime::vector_expr(&mut r)?;
        Ok(r)
    }
}
impl requests::PipeExec {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        use exec::runtime;
        runtime::pipe_exec(&mut r)?;
        Ok(r)
    }
}
