use super::u2p;
use crate::plan::host::client::{fd_batch, fd_get, fd_ptr, field_pointer};
use crate::plan::host::exec;
use crate::plan::host::fields::*;
use crate::plan::unnest::host::requests;
use core::ptr;
use sift_host::SiftError;
impl requests::PlannerInfo {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let parse = fd_ptr(r.arg0, FD_PLANNERINFO_PARSE);
        let glob = fd_ptr(r.arg0, FD_PLANNERINFO_GLOB);
        let br = fd_ptr(r.arg0, FD_PLANNERINFO_ALL_BASERELS);
        let oj = fd_ptr(r.arg0, FD_PLANNERINFO_OUTER_JOIN_RELS);
        let ji = fd_ptr(r.arg0, FD_PLANNERINFO_JOIN_INFO_LIST);
        let pr = fd_ptr(r.arg0, FD_PLANNERINFO_PARENT_ROOT);
        let pp = fd_ptr(r.arg0, FD_PLANNERINFO_PLAN_PARAMS);
        let sz = fd_get(r.arg0, FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE);
        let ip = fd_get(r.arg0, FD_PLANNERINFO_INIT_PLANS);
        let [sr, sp] = if !glob.is_null() {
            fd_batch(glob, [FD_PLANNERGLOBAL_SUBROOTS, FD_PLANNERGLOBAL_SUBPLANS])
        } else {
            [0, 0]
        };
        r = Self::default();
        [r.arg0, r.arg1, r.arg2, r.arg3, r.arg4, r.arg5, r.arg6, r.arg7] =
            [parse, u2p(sr), u2p(sp), br, oj, ji, pr, pp];
        r.i32s[0] = sz as i32;
        r.u64s[0] = (glob) as usize as u64;
        r.u64s[1] = ip;
        Ok(r)
    }
}
impl requests::RelationPaths {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        let rid = fd_get(r.arg0, FD_RELOPTINFO_RELID);
        let rok = fd_get(r.arg0, FD_RELOPTINFO_RELOPTKIND);
        let rk = fd_get(r.arg0, FD_RELOPTINFO_RTEKIND);
        let ts = fd_get(r.arg0, FD_RELOPTINFO_RELTABLESPACE);
        let rw = fd_get(r.arg0, FD_RELOPTINFO_ROWS);
        let tp = fd_get(r.arg0, FD_RELOPTINFO_TUPLES);
        let rids = fd_ptr(r.arg0, FD_RELOPTINFO_RELIDS);
        let lrel = fd_ptr(r.arg0, FD_RELOPTINFO_LATERAL_RELIDS);
        let ji = fd_ptr(r.arg0, FD_RELOPTINFO_JOININFO);
        let bri = fd_ptr(r.arg0, FD_RELOPTINFO_BASERESTRICTINFO);
        let rt = fd_ptr(r.arg0, FD_RELOPTINFO_RELTARGET);
        let ctp = fd_ptr(r.arg0, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH);
        let pl = fd_ptr(r.arg0, FD_RELOPTINFO_PATHLIST);
        let rtex = if !rt.is_null() { field_pointer(rt, FD_PATHTARGET_EXPRS) } else { ptr::null_mut() };
        r = Self::default();
        r.i32s[0..3].copy_from_slice(&[rid as i32, rok as i32, rk as i32]);
        r.u32s[0] = ts as u32;
        r.f64s[0] = f64::from_bits(rw);
        r.f64s[1] = f64::from_bits(tp);
        [r.arg0, r.arg1, r.arg2, r.arg3, r.arg4, r.arg5, r.arg6, r.arg7] = [rids, lrel, ji, bri, rt, rtex, ctp, pl];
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
impl requests::TupleExec {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        use exec::runtime;
        runtime::tuple_exec(&mut r)?;
        Ok(r)
    }
}
impl requests::RecordFunction {
    pub fn execute(self) -> Result<Self, SiftError> {
        let mut r = self;
        use exec::runtime;
        runtime::record_function(&mut r)?;
        Ok(r)
    }
}
