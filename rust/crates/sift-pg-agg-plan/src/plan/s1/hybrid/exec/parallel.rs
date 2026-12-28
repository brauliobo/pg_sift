use super::*;
use crate::plan::join::pg::u64_p;
pub fn group_new(
    a2: *mut c_void,
    a3: *mut c_void,
    a4: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_ptr_ptr(
        sift_agg_group_new as *mut c_void,
        a2,
        a3,
        a4,
    )?)
}
pub fn fold_end(a0: *mut c_void, a1: u64, a3: u64, f: &mut [f64; 4]) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    pack!(
        ap,
        p = [
            a0,
            a1 as usize as *mut c_void,
            a3 as usize as *mut c_void,
            ptr::null_mut::<c_void>(),
            ptr::null_mut::<c_void>(),
            ptr::null_mut::<c_void>(),
            ptr::null_mut::<c_void>()
        ]
        .map(|p| p.cast::<c_void>()),
        u[1] = [7, 1],
        i = [10, f[0] as i64]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn group_finish(a2: *mut c_void) -> Result<(), SiftError> {
    invoke::void_ptr(sift_agg_group_finish as *mut c_void, a2)?;
    Ok(())
}
pub fn group_free(a2: u64) -> Result<(), SiftError> {
    invoke::void_ptr(
        sift_agg_group_free as *mut c_void,
        a2 as usize as *mut c_void,
    )?;
    Ok(())
}
pub fn parallel_shape(
    a0: *mut c_void,
    a1: *mut c_void,
    a2: *mut c_void,
    a3: *mut c_void,
    a4: *mut c_void,
    f: &mut [f64; 4],
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = SiftApArgs::default();
    out[0] = {
        pack!(
            ap,
            p = [a0, a1, a2, a3, a4].map(|p| p.cast::<c_void>()),
            u[1] = [8, 0],
            i = [10]
        );
        let r = op_e(operations::star_exec, 4, ap)?;
        let g7 = snapshot::store_settings();
        out[1..4].copy_from_slice(&[r.u[1], r.u[2], r.u[3]]);
        *f = [
            r.d[0],
            ((g7.slot_sizes >> 32) & 0xFFFF) as f64,
            ((g7.slot_sizes >> 16) & 0xFFFF) as f64,
            ((g7.slot_sizes >> 48) & 0xFFFF) as f64,
        ];
        r.u[0]
    };
    Ok((out[0], out[1], out[2], out[3]))
}
#[derive(Debug)]
pub struct ParallelInitializeArgs<'a0> {
    pub a0: *mut c_void,
    pub a1: *mut c_void,
    pub a2: *mut c_void,
    pub a3: u64,
    pub a4: *mut c_void,
    pub a5: u64,
    pub i2: i64,
    pub f: &'a0 mut [f64; 4],
}
pub fn parallel_initialize(
    ParallelInitializeArgs {
        a0,
        a1,
        a2,
        a3,
        a4,
        a5,
        i2,
        f,
    }: ParallelInitializeArgs<'_>,
) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    pack!(
        ap,
        p = [a0, a1, a2, a4].map(|p| p.cast::<c_void>()),
        u[1] = [8, 1, a3, a5],
        d = [f[0]],
        i = [10, i2]
    );
    Ok(op_e(operations::star_exec, 4, ap)?.u[0])
}
pub fn parallel_attach(
    a0: *mut c_void,
    a2: *mut c_void,
    a3: u64,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let mut out = [ptr::null_mut::<c_void>(); 4];
    let mut ap = SiftApArgs::default();
    out[0] = {
        pack!(ap, p = [a0, a2], u[1] = [8, 3, a3], i = [10]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.p[1];
        r.p[0]
    };
    Ok((out[0], out[1]))
}
pub fn fold_begin(
    a0: *mut c_void,
    a1: u64,
    a3: u64,
    a4: *mut c_void,
    a5: u64,
    i2: i64,
    f: &mut [f64; 4],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let mut ap = SiftApArgs::default();
    out[0] = {
        pack!(
            ap,
            p = [u64_p(a0), a1, a3, u64_p(a4), a5, i2 as u64, 0].map(p_u64::<c_void>),
            u[1] = [7, 0],
            i = [10, f[0] as i64]
        );
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1..3].copy_from_slice(&[u64_p(r.p[1]), r.u[0]]);
        u64_p(r.p[0])
    };
    Ok(out)
}
pub fn rank_begin(a0: *mut c_void, a1: u64, a2: u64, a3: u64, a4: u64) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    pack!(
        ap,
        p = [a0, p_u64::<c_void>(a1)],
        u[1] = [3, a3, a4],
        i = [10, a2 as i64]
    );
    Ok(u64_p(op_e(operations::star_exec, 4, ap)?.p[0]))
}
pub fn parallel_end(a0: *mut c_void, a2: u64, a3: *mut c_void) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = SiftApArgs::default();
    out[0] = {
        pack!(
            ap,
            p = [a0, a2 as usize as *mut c_void, a3].map(|p| p.cast::<c_void>()),
            u[1] = [8, 4],
            i = [10]
        );
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.u[1];
        r.u[0]
    };
    Ok((out[0], out[1]))
}
pub fn parallel_launch(
    a0: *mut c_void,
    a1: *mut c_void,
    a2: *mut c_void,
    a3: u64,
    a4: *mut c_void,
    i2: i64,
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = SiftApArgs::default();
    out[0] = {
        pack!(
            ap,
            p = [a0, a1, a2, a4].map(|p| p.cast::<c_void>()),
            u[1] = [8, 2, a3],
            i = [10, i2]
        );
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1..3].copy_from_slice(&[u64_p(r.p[1]), r.u[0]]);
        u64_p(r.p[0])
    };
    Ok((out[0], out[1], out[2]))
}
pub fn fold_batch(
    a0: u64,
    a1: u64,
    a3: u64,
    a4: u64,
    a5: *mut c_void,
    i2: i64,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    pack!(
        ap,
        p = [a0, a1, a3, a4, u64_p(a5), i2 as u64, 0].map(p_u64::<c_void>),
        u[1] = [7, 2],
        i = [10, f[0] as i64]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
#[derive(Debug)]
pub struct FoldScoredArgs<'a0> {
    pub a0: *mut c_void,
    pub a1: u64,
    pub a3: u64,
    pub a4: *mut c_void,
    pub a5: *mut c_void,
    pub i2: i64,
    pub i3: i64,
    pub f: &'a0 mut [f64; 4],
}
pub fn fold_scored(
    FoldScoredArgs {
        a0,
        a1,
        a3,
        a4,
        a5,
        i2,
        i3,
        f,
    }: FoldScoredArgs<'_>,
) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    pack!(
        ap,
        p = [
            u64_p(a0),
            a1,
            a3,
            u64_p(a4),
            u64_p(a5),
            i2 as u64,
            i3 as u64
        ]
        .map(p_u64::<c_void>),
        u[1] = [7, 3],
        i = [10, f[0] as i64]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn or_rows_next(a0: *mut c_void, a2: *mut c_void, a3: *mut c_void) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    pack!(
        ap,
        p = [a0, a2, a3].map(|p| p.cast::<c_void>()),
        u[1] = [8, 10, 4],
        i = [10]
    );
    Ok(op_e(operations::star_exec, 4, ap)?.u[0])
}
pub fn parallel_bind(
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    pack!(
        ap,
        p = [a0, a2, a3, a4, a5].map(p_u64::<c_void>),
        u[1] = [1, a1],
        i = [9]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn or_rows_put(a0: *mut c_void, a2: *mut c_void, a3: *mut c_void) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    pack!(
        ap,
        p = [a0, a2, a3].map(|p| p.cast::<c_void>()),
        u[1] = [8, 10, 3],
        i = [10]
    );
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn state_query(a2: *mut c_void, a3: *mut c_void, a4: u64) -> Result<*mut c_void, SiftError> {
    Ok(invoke::ptr_ptr_ptr_u32(
        sift_state_query as *mut c_void,
        a2,
        a3,
        a4,
    )?)
}
pub fn plan_bind(
    a2: *mut c_void,
    a3: *mut c_void,
    a4: u64,
    i2: i64,
) -> Result<*mut c_void, SiftError> {
    invoke::ptr_ptr_ptr_int_int(sift_plan_bind as *mut c_void, a2, a3, a4, i2 as u64)
}
pub fn plan_bind_bridge(
    a2: *mut c_void,
    a3: *mut c_void,
    a4: u64,
    a5: *mut c_void,
    i2: i64,
) -> Result<*mut c_void, SiftError> {
    if !a5.is_null() {
        invoke::ptr_ptr_ptr_int_int_ptr(
            sift_plan_bind_bridge as *mut c_void,
            a2,
            a3,
            a4,
            i2 as u64,
            a5,
        )
    } else {
        invoke::ptr_ptr_ptr_int_int(sift_plan_bind as *mut c_void, a2, a3, a4, i2 as u64)
    }
}
pub fn rank_end(a2: *mut c_void) -> Result<(), SiftError> {
    invoke::void_ptr(sift_rank_end as *mut c_void, a2)?;
    Ok(())
}
pub fn state_close(a2: *mut c_void) -> Result<(), SiftError> {
    invoke::void_ptr(sift_state_close as *mut c_void, a2)?;
    Ok(())
}
pub fn or_rows_end(a0: *mut c_void, a2: *mut c_void) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    pack!(ap, p = [a0, a2], u[1] = [8, 10, 5], i = [10]);
    op_e(operations::star_exec, 4, ap)?;
    Ok(())
}
pub fn rank_next(
    a0: *mut c_void,
    a1: *mut c_void,
    f: &mut [f64; 4],
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = SiftApArgs::default();
    out[0] = {
        pack!(ap, p = [a0, a1], u[1] = [8, 9], u[4] = [1], i = [10]);
        let r = op_e(operations::star_exec, 4, ap)?;
        out[1] = r.u[1];
        f[0] = r.d[0];
        r.u[0]
    };
    Ok((out[0], out[1]))
}
