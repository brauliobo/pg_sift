use super::*;
use crate::pg::NodeOpt;
use crate::plan::join::pg::u64_p;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgRefOpt;
pub fn fold_end(a0: *mut PgNode, a1: u64, a3: u64, f: &mut [f64; 4]) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(
        ap,
        p = [
            a0,
            crate::pg::node_ptr(a1),
            crate::pg::node_ptr(a3),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut()
        ]
        .map(|p| p.cast::<c_void>()),
        u[1] = [7, 1],
        i = [10, f[0] as i64]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn parallel_shape(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
    f: &mut [f64; 4],
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(
            ap,
            p = [a0.as_ptr(), a1.as_ptr(), a2.as_ptr(), a3.as_ptr(), a4.as_ptr()].map(|p| p.cast::<c_void>()),
            u[1] = [8, 0],
            i = [10]
        );
        let r = op_e(operations::star_exec, 4, ap)?;
        let g7 = snapshot::store_settings();
        out[1..4].copy_from_slice(&[r.value, r.flags, r.count]);
        *f = [
            r.rows,
            ((g7.slot_sizes >> 32) & 0xFFFF) as f64,
            ((g7.slot_sizes >> 16) & 0xFFFF) as f64,
            ((g7.slot_sizes >> 48) & 0xFFFF) as f64,
        ];
        r.action
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn parallel_initialize(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: u64,
    a4: NodeOpt<'_>,
    a5: u64,
    i2: i64,
    f: &mut [f64; 4],
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(
        ap,
        p = [a0.as_ptr(), a1.as_ptr(), a2.as_ptr(), a4.as_ptr()].map(|p| p.cast::<c_void>()),
        u[1] = [8, 1, a3, a5],
        d = [f[0]],
        i = [10, i2]
    );
    Ok(op_e(operations::star_exec, 4, ap)?.action)
}
pub fn parallel_attach(a0: NodeOpt<'_>, a2: NodeOpt<'_>, a3: u64) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let mut out = [ptr::null_mut::<PgNode>(); 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0.as_ptr(), a2.as_ptr()], u[1] = [8, 3, a3], i = [10]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.input.cast();
        r.state.cast()
    };
    Ok((out[0].cast(), out[1].cast()))
}
pub fn fold_begin(
    a0: *mut PgNode,
    a1: u64,
    a3: u64,
    a4: *mut PgNode,
    a5: u64,
    i2: i64,
    f: &mut [f64; 4],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(
            ap,
            p = [u64_p(a0), a1, a3, u64_p(a4), a5, i2 as u64, 0].map(p_u64::<c_void>),
            u[1] = [7, 0],
            i = [10, f[0] as i64]
        );
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1..3].copy_from_slice(&[u64_p(r.input), r.action]);
        u64_p(r.state)
    };
    Ok(out)
}
pub fn rank_begin(a0: *mut PgNode, a1: u64, a2: u64, a3: u64, a4: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0, p_u64::<PgNode>(a1).cast()], u[1] = [3, a3, a4], i = [10, a2 as i64]);
    Ok(u64_p(op_e(operations::star_exec, 4, ap)?.state))
}
pub fn parallel_end(a0: *mut PgNode, a2: u64, a3: *mut PgNode) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0, crate::pg::node_ptr(a2), a3].map(|p| p.cast::<c_void>()), u[1] = [8, 4], i = [10]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.value;
        r.action
    };
    Ok((out[0], out[1]))
}
pub fn parallel_launch(
    a0: *mut PgNode,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: u64,
    a4: *mut PgNode,
    i2: i64,
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0, a1.as_ptr(), a2.as_ptr(), a4].map(|p| p.cast::<c_void>()), u[1] = [8, 2, a3], i = [10, i2]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1..3].copy_from_slice(&[u64_p(r.input), r.action]);
        u64_p(r.state)
    };
    Ok((out[0], out[1], out[2]))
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
    let mut ap = crate::plan::host::operations::ApStarExec::default();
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
    a0: *mut PgNode,
    a1: u64,
    a3: u64,
    a4: *mut PgNode,
    a5: *mut PgNode,
    i2: i64,
    i3: i64,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(
        ap,
        p = [u64_p(a0), a1, a3, u64_p(a4), u64_p(a5), i2 as u64, i3 as u64].map(p_u64::<c_void>),
        u[1] = [7, 3],
        i = [10, f[0] as i64]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn or_rows_next(a0: *mut PgNode, a2: *mut PgNode, a3: *mut PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0, a2, a3].map(|p| p.cast::<c_void>()), u[1] = [8, 10, 4], i = [10]);
    Ok(op_e(operations::star_exec, 4, ap)?.action)
}
pub fn parallel_bind(a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0, a2, a3, a4, a5].map(p_u64::<c_void>), u[1] = [1, a1], i = [9]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn or_rows_put(a0: NodeOpt<'_>, a2: NodeOpt<'_>, a3: NodeOpt<'_>) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0.as_ptr(), a2.as_ptr(), a3.as_ptr()].map(|p| p.cast::<c_void>()), u[1] = [8, 10, 3], i = [10]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn plan_bind_bridge(
    a2: *mut PgNode,
    a3: *mut PgNode,
    a4: u64,
    a5: *mut PgNode,
    i2: i64,
) -> Result<*mut PgNode, SiftError> {
    if !a5.is_null() {
        Ok(invoke::caught!(sift_plan_bind_bridge, a2.cast(), a3.cast(), a4 as i32, i2 as i32, a5.cast())?.cast())
    } else {
        Ok(invoke::caught!(sift_plan_bind, a2.cast(), a3.cast(), a4 as i32, i2 as i32)?.cast())
    }
}
pub fn or_rows_end(a0: *mut PgNode, a2: *mut PgNode) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0, a2], u[1] = [8, 10, 5], i = [10]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn rank_next(a0: *mut PgNode, a1: *mut PgNode, f: &mut [f64; 4]) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0, a1], u[1] = [8, 9], u[4] = [1], i = [10]);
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
pub fn state_query(a2: *mut PgNode, a3: *mut PgNode, a4: u64) -> Result<*mut PgNode, SiftError> {
    Ok(invoke::caught!(sift_state_query, a2.cast(), a3.cast(), a4 as i32)?.cast())
}
pub fn plan_bind(a2: *mut PgNode, a3: *mut PgNode, a4: u64, i2: i64) -> Result<*mut PgNode, SiftError> {
    Ok(invoke::caught!(sift_plan_bind, a2.cast(), a3.cast(), a4 as i32, i2 as i32)?.cast())
}
pub fn rank_end(a2: *mut PgNode) -> Result<(), SiftError> {
    invoke::caught!(sift_rank_end, a2.cast())?;
    Ok(())
}
pub fn state_close(a2: *mut PgNode) -> Result<(), SiftError> {
    invoke::caught!(sift_state_close, a2.cast())?;
    Ok(())
}
