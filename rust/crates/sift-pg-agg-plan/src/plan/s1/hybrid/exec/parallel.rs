use super::*;
use crate::pg::NodeOpt;
use crate::plan::join::pg::u64_p;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgRefOpt;
pub fn fold_end(a0: HybShell<'_>, a1: u64, a3: u64, f: &mut [f64; 4]) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0.node().as_ptr(), crate::pg::node_ptr(a1), crate::pg::node_ptr(a3)],
        u[1] = [7, 1],
        i = [10, f[0] as i64]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn parallel_shape(
    a0: HybShell<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
    f: &mut [f64; 4],
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0.node().as_ptr(), a1.as_ptr(), a2.as_ptr(), a3.as_ptr(), a4.as_ptr()].map(|p| p.cast::<c_void>()),
        u[1] = [8, 0],
        i = [10]
    );
    let r = op_e(operations::star_exec, 4, ap)?;
    let g7 = snapshot::store_settings();
    *f = [
        r.rows,
        ((g7.slot_sizes >> 32) & 0xFFFF) as f64,
        ((g7.slot_sizes >> 16) & 0xFFFF) as f64,
        ((g7.slot_sizes >> 48) & 0xFFFF) as f64,
    ];
    Ok((r.action, r.value, r.flags, r.count))
}
pub fn parallel_initialize(
    a0: HybShell<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: u64,
    a4: NodeOpt<'_>,
    a5: u64,
    i2: i64,
    f: &mut [f64; 4],
) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0.node().as_ptr(), a1.as_ptr(), a2.as_ptr(), a4.as_ptr()].map(|p| p.cast::<c_void>()),
        u[1] = [8, 1, a3, a5],
        d = [f[0]],
        i = [10, i2]
    );
    Ok(op_e(operations::star_exec, 4, ap)?.action)
}
pub fn parallel_attach<'pg>(
    a0: HybShell<'_>,
    a2: NodeOpt<'pg>,
    a3: u64,
) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr(), a2.as_ptr()], u[1] = [8, 3, a3], i = [10]);
    let r = op_e(operations::star_exec, 4, ap)?;
    Ok(unsafe { (PgRef::from_raw(r.state.cast()), PgRef::from_raw(r.input.cast())) })
}
pub fn fold_begin(
    a0: HybShell<'_>,
    a1: u64,
    a3: u64,
    a4: NodeOpt<'_>,
    a5: u64,
    i2: i64,
    f: &mut [f64; 4],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let mut ap = operations::ApStarExec::default();
    out[0] = {
        pack!(
            ap,
            p = [u64_p(a0.node().as_ptr()), a1, a3, u64_p(a4.as_ptr()), a5, i2 as u64, 0].map(p_u64::<c_void>),
            u[1] = [7, 0],
            i = [10, f[0] as i64]
        );
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1..3].copy_from_slice(&[u64_p(r.input), r.action]);
        u64_p(r.state)
    };
    Ok(out)
}
pub fn rank_begin(a0: HybShell<'_>, a1: u64, a2: u64, a3: u64, a4: u64) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr(), p_u64::<PgNode>(a1).cast()], u[1] = [3, a3, a4], i = [10, a2 as i64]);
    Ok(u64_p(op_e(operations::star_exec, 4, ap)?.state))
}
pub fn parallel_end(a0: HybShell<'_>, a2: u64, a3: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = operations::ApStarExec::default();
    out[0] = {
        pack!(
            ap,
            p = [a0.node().as_ptr(), crate::pg::node_ptr(a2), a3.as_ptr()].map(|p| p.cast::<c_void>()),
            u[1] = [8, 4],
            i = [10]
        );
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.value;
        r.action
    };
    Ok((out[0], out[1]))
}
pub fn parallel_launch(
    a0: HybShell<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: u64,
    a4: NodeOpt<'_>,
    i2: i64,
) -> Result<(u64, u64, u64), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0.node().as_ptr(), a1.as_ptr(), a2.as_ptr(), a4.as_ptr()].map(|p| p.cast::<c_void>()),
        u[1] = [8, 2, a3],
        i = [10, i2]
    );
    let r = op_e(operations::star_exec, 4, ap)?;
    Ok((u64_p(r.state), u64_p(r.input), r.action))
}
pub fn fold_batch(
    a0: u64,
    a1: u64,
    a3: u64,
    a4: u64,
    a5: NodeOpt<'_>,
    i2: i64,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0, a1, a3, a4, u64_p(a5.as_ptr()), i2 as u64, 0].map(p_u64::<c_void>),
        u[1] = [7, 2],
        i = [10, f[0] as i64]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn fold_scored(
    a0: HybShell<'_>,
    a1: u64,
    a3: u64,
    a4: NodeOpt<'_>,
    a5: NodeOpt<'_>,
    i2: i64,
    i3: i64,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [u64_p(a0.node().as_ptr()), a1, a3, u64_p(a4.as_ptr()), u64_p(a5.as_ptr()), i2 as u64, i3 as u64]
            .map(p_u64::<c_void>),
        u[1] = [7, 3],
        i = [10, f[0] as i64]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn or_rows_next(a0: HybShell<'_>, a2: NodeOpt<'_>, a3: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0.node().as_ptr(), a2.as_ptr(), a3.as_ptr()].map(|p| p.cast::<c_void>()),
        u[1] = [8, 10, 4],
        i = [10]
    );
    Ok(op_e(operations::star_exec, 4, ap)?.action)
}
pub fn parallel_bind(a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0, a2, a3, a4, a5].map(p_u64::<c_void>), u[1] = [1, a1], i = [9]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn or_rows_put(a0: HybShell<'_>, a2: NodeOpt<'_>, a3: NodeOpt<'_>) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0.node().as_ptr(), a2.as_ptr(), a3.as_ptr()].map(|p| p.cast::<c_void>()),
        u[1] = [8, 10, 3],
        i = [10]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn plan_bind_bridge<'pg>(
    state: NodeOpt<'pg>,
    queries: NodeOpt<'_>,
    count: u64,
    bridge: NodeOpt<'_>,
    flags: i64,
) -> Result<Option<PgRef<'pg, sift_abi::handles::SiftPlan>>, SiftError> {
    use sift_pg_base::pg::entry::{CallScope, FromPgSlice};
    use sift_pg_bm25::eval_abi::{CSiftIndexState, CSiftQuery, CSiftTidBridge};
    let Some(bridge) = bridge else { return plan_bind(state, queries, count, flags) };
    let state = state.ok_or_else(|| SiftError::invariant("missing text index state"))?;
    unsafe {
        let scope = CallScope::default();
        let queries = <&[_]>::from_pg(queries.as_ptr().cast::<&CSiftQuery>(), count as i32, &scope)?;
        let state = &mut *state.as_ptr().cast::<CSiftIndexState>();
        let bridge = &*bridge.as_ptr().cast::<CSiftTidBridge>();
        let plan = pg_try_call(|| sift_plan_bind_bridge(state, queries, flags as i32, Some(bridge)))??;
        Ok(PgRef::from_raw(core::ptr::from_mut(plan).cast()))
    }
}
pub fn state_query<'pg>(
    state: NodeOpt<'pg>,
    text: NodeOpt<'_>,
    len: u64,
) -> Result<Option<PgRef<'pg, sift_abi::handles::SiftQuery>>, SiftError> {
    unsafe {
        pg_try_call(|| {
            PgRef::from_raw(sift_state_query(state.as_ptr().cast(), text.as_ptr().cast(), len as i32).cast())
        })
    }
}
pub fn plan_bind<'pg>(
    state: NodeOpt<'pg>,
    queries: NodeOpt<'_>,
    count: u64,
    flags: i64,
) -> Result<Option<PgRef<'pg, sift_abi::handles::SiftPlan>>, SiftError> {
    unsafe {
        pg_try_call(|| {
            PgRef::from_raw(
                sift_plan_bind(state.as_ptr().cast(), queries.as_ptr().cast(), count as i32, flags as i32).cast(),
            )
        })
    }
}
pub fn or_rows_end(a0: HybShell<'_>, a2: NodeOpt<'_>) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.node().as_ptr(), a2.as_ptr()], u[1] = [8, 10, 5], i = [10]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn rank_next(a0: HybShell<'_>, a1: NodeOpt<'_>, f: &mut [f64; 4]) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0.node().as_ptr(), a1.as_ptr()], u[1] = [8, 9], u[4] = [1], i = [10]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.value;
        f[0] = r.rows;
        r.action
    };
    Ok((out[0], out[1]))
}
pub fn group_free(a2: u64) -> Result<(), SiftError> {
    unsafe { crate::plan::group::driver::lifecycle::group_free_run(&mut *crate::pg::node_ptr(a2).cast()) }?;
    Ok(())
}
#[derive(Clone, Debug, Default)]
pub struct BoundQueries(std::rc::Rc<[Option<core::ptr::NonNull<sift_abi::handles::SiftQuery>>]>);

impl BoundQueries {
    pub fn parse(state: NodeOpt<'_>, texts: &[u64]) -> Result<Self, SiftError> {
        let mut queries = Vec::with_capacity(texts.len());
        for &value in texts {
            let text = pg::packed_bytes(value)?;
            let query =
                unsafe { pg_try_call(|| sift_state_query(state.as_ptr().cast(), text.data.cast(), text.len as i32)) }?;
            queries.push(core::ptr::NonNull::new(query.cast()));
        }
        Ok(Self(queries.into()))
    }

    pub fn bind<'pg>(
        &self,
        state: NodeOpt<'pg>,
        bridge: NodeOpt<'_>,
        flags: i64,
    ) -> Result<Option<PgRef<'pg, sift_abi::handles::SiftPlan>>, SiftError> {
        // SAFETY: the box holds the queries, and the pointer of a box is never null.
        let queries = unsafe { PgRef::from_raw(self.0.as_ptr().cast_mut().cast()) };
        plan_bind_bridge(state, queries, self.0.len() as u64, bridge, flags)
    }
}
pub fn rank_end(a2: NodeOpt<'_>) -> Result<(), SiftError> {
    invoke::caught!(sift_rank_end, a2.as_ptr().cast())?;
    Ok(())
}
pub fn state_close(a2: NodeOpt<'_>) -> Result<(), SiftError> {
    invoke::caught!(sift_state_close, a2.as_ptr().cast())?;
    Ok(())
}
