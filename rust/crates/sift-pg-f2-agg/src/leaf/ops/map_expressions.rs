use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::two::star_read::CSiftPreaggReadSpec;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::abi::consts::SIFT_BUDGET_WORK_MEM;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::storage::leaf;
pub(crate) unsafe fn sift_pg_map_pgexpr_vars(
    expr: *const sift_abi::PgNode,
    vars_out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    #[allow(unused_unsafe)]
    let Some(a) = super::ok_opt(unsafe {
        (leaf::preaggregate::AggPgexprVars::new(expr.cast_mut().cast())).with_status(err)
    }) else {
        return false;
    };
    *vars_out = a.arg1.cast();
    a.flag0
}
pub(crate) unsafe fn sift_pg_map_month_invariant_derive(
    spec: *const CSiftAggSpec,
    k: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::AggMonthInvariantDerive::new(k, spec.cast_mut().cast());
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_pgexpr_of<S, I, P>(
    spec: *const S,
    d: *const c_void,
    it: *const I,
    pin: *const P,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    #[allow(unused_unsafe)]
    let Some(a) = super::ok_opt(unsafe {
        (leaf::preaggregate::AggPgexprOf::new(
            spec.cast_mut().cast(),
            d.cast_mut().cast(),
            it.cast_mut().cast(),
            pin.cast_mut().cast(),
        ))
        .with_status(err)
    }) else {
        return ptr::null_mut();
    };
    a.arg0
}
pub(crate) unsafe fn sift_pg_map_month_expr_jexpr(
    spec: *const CSiftAggSpec,
    jslot: c_int,
    rdim: c_int,
    u: *mut u32,
    rc: *mut c_int,
    ivp: *mut c_int,
    civ: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::AggMonthExprJexpr::new(
        jslot,
        rdim,
        spec.cast_mut().cast(),
        u.cast(),
        rc.cast(),
        ivp.cast(),
        civ.cast(),
    );
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_month_expr_derive(
    spec: *const CSiftAggSpec,
    didx: c_int,
    rdim: c_int,
    u: *mut u32,
    ivp: *mut c_int,
    civ: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::AggMonthExprDerive::new(
        didx,
        rdim,
        spec.cast_mut().cast(),
        u.cast(),
        ivp.cast(),
        civ.cast(),
    );
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_elem_cells_ok_f2(
    spec: *const CSiftAggSpec,
    eev: *const sift_abi::handles::SiftAggElemEval,
    dims: *mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::AggElemCellsOkF2::new(
        spec.cast_mut().cast(),
        eev.cast_mut().cast(),
        dims.cast(),
    );
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_elem_eval_open(
    quals: *mut sift_abi::PgList,
    err: *mut SiftErrBuf,
) -> *mut sift_abi::handles::SiftAggElemEval {
    #[allow(unused_unsafe)]
    let Some(a) = super::ok_opt(unsafe {
        (leaf::preaggregate::AggElemEvalOpen::new(quals.cast())).with_status(err)
    }) else {
        return ptr::null_mut();
    };
    a.arg0.cast()
}
pub(crate) unsafe fn sift_pg_map_family_meta_read<O>(
    idx: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    out: *mut O,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::PreaggFamilyMetaRead::new(
        idx.cast(),
        part.cast_mut().cast(),
        out.cast(),
    );
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_read_projected<G>(
    rel: *mut HostRel,
    pp: *const c_void,
    cube: c_int,
    slot: u32,
    rs: *const CSiftPreaggReadSpec,
    g: *mut G,
    err: *mut SiftErrBuf,
) {
    #[allow(unused_unsafe)]
    let (_, _a) = unsafe {
        (leaf::preaggregate::PreaggGranReadProjected::new(
            slot,
            cube,
            rel.cast(),
            pp.cast_mut().cast(),
            rs.cast_mut().cast(),
            g.cast(),
        ))
        .with_status(err)
    };
}
pub(crate) unsafe fn sift_pg_map_exceeds_budget(
    rel: *mut HostRel,
    pp: *const c_void,
    cube: c_int,
    slot: u32,
    ls: *const CSiftPreaggReadSpec,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::PreaggGranExceedsBudget::new(
        slot,
        cube,
        rel.cast(),
        pp.cast_mut().cast(),
        ls.cast_mut().cast(),
    );
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_where_bin_mask<P, C>(
    eev: *const sift_abi::handles::SiftAggElemEval,
    bcol: c_int,
    cb: unsafe extern "C" fn(*const P, *const C, *mut u8) -> bool,
    cd: *const CSiftPreaggCubeDesc,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::AggElemEvalWhereMask::new(
        bcol,
        eev.cast_mut().cast(),
        core::ptr::with_exposed_provenance_mut(cb as usize),
        cd.cast_mut().cast(),
        out.cast(),
    );
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_vqual_bind<E, S>(
    eb: *mut E,
    spec: *const S,
    o: *const CSiftF2GranOffer,
    rdim: *const c_void,
    rl: c_int,
    np: c_int,
    vqe: *mut c_void,
    bcx: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::AggPreaggMapVqualBind {
        index1: rl,
        index2: np,
        arg0: eb.cast(),
        arg1: spec.cast_mut().cast(),
        arg2: o.cast_mut().cast(),
        arg3: rdim.cast_mut().cast(),
        arg4: vqe.cast(),
        arg5: bcx.cast(),
        ..Default::default()
    };
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_cube_skipped_grans(
    rel: *mut HostRel,
    cubes: *const c_void,
    k: c_int,
    err: *mut SiftErrBuf,
) -> u32 {
    let mut a =
        leaf::preaggregate::PreaggCubeSkippedGrans::new(5, k, rel.cast(), cubes.cast_mut().cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return 0;
    }
    a.oid0
}
pub(crate) unsafe fn sift_pg_map_injective(
    spec: *const CSiftAggSpec,
    em: *const c_void,
    eev: *const sift_abi::handles::SiftAggElemEval,
    pipe: *const c_void,
    dict: *const c_void,
    bcx: *mut c_void,
    keep: *mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::AggPreaggMapInjective::new(
        spec.cast_mut().cast(),
        em.cast_mut().cast(),
        eev.cast_mut().cast(),
        pipe.cast_mut().cast(),
        dict.cast_mut().cast(),
        bcx.cast(),
        keep.cast(),
    );
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_stored_open(
    st: *mut c_void,
    heap: *mut HostRel,
    base: *mut u8,
    oid: u32,
    fq: *mut c_void,
    gl: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::PreaggStoredOpen::new(
        oid,
        gl,
        st.cast(),
        heap.cast(),
        base.cast(),
        fq.cast(),
    );
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_pg_map_derived_list_bind_part<O>(
    lb: *mut c_void,
    o: *const CSiftF2GranOffer,
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    st: *mut c_void,
    rec: *const SiftDerivedRecord,
    err: *mut SiftErrBuf,
) -> *mut O {
    #[allow(unused_unsafe)]
    let Some(a) = super::ok_opt(unsafe {
        (leaf::preaggregate::DerivedListBindPart::new(
            lb,
            o.cast_mut().cast(),
            rel.cast(),
            part.cast_mut().cast(),
            st.cast(),
            rec.cast_mut().cast(),
        ))
        .with_status(err)
    }) else {
        return ptr::null_mut();
    };
    a.arg0.cast()
}
pub(crate) unsafe fn sift_pg_map_record_open<S, O>(
    st: *const S,
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    rec: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> *const O {
    #[allow(unused_unsafe)]
    let Some(a) = super::ok_opt(unsafe {
        (leaf::preaggregate::PreaggRecordOpen::new(
            st.cast_mut().cast(),
            rel.cast(),
            part.cast_mut().cast(),
            rec.cast_mut().cast(),
            o.cast_mut().cast(),
        ))
        .with_status(err)
    }) else {
        return ptr::null();
    };
    a.arg0.cast()
}
pub(crate) unsafe fn sift_pg_map_two_filter_dims_ok<S, X>(
    spec: *const S,
    ext: *mut X,
    ld: &mut u32,
    dl: &mut c_int,
    mr: &mut c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let _ = err;
    unsafe {
        sift_pg_agg_plan::plan::unnest::cells::two_dead::sift_agg_two_filter_dims_ok(
            spec.cast(),
            -1,
            ext.cast(),
            ld,
            dl,
            mr,
        )
    }
}
pub(crate) unsafe fn sift_pg_map_stored_elem_record(
    st: *mut c_void,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> *const SiftDerivedRecord {
    #[allow(unused_unsafe)]
    let Some(a) = super::ok_opt(unsafe {
        (leaf::preaggregate::PreaggStoredElemRecord::new(st, o.cast_mut().cast())).with_status(err)
    }) else {
        return ptr::null();
    };
    a.arg0.cast()
}
pub(crate) unsafe fn sift_pg_map_mem_init_validation(tr: *mut c_void, err: *mut SiftErrBuf) {
    #[allow(unused_unsafe)]
    let (_, _a) = unsafe {
        (leaf::primitives::MemInit::new(
            tr.cast(),
            (c"sift map lookup validation".as_ptr().cast_mut()).cast(),
            true,
            SIFT_BUDGET_WORK_MEM,
            1,
            1,
        ))
        .with_status(err)
    };
}
pub(crate) unsafe fn sift_pg_map_cover_parts<M>(
    heap: *mut HostRel,
    host: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    rtr: *const c_void,
    st: *mut c_void,
    sk: *mut *const u64,
    nsk: *mut c_int,
    m: *mut M,
    err: *mut SiftErrBuf,
) -> *const c_void {
    #[allow(unused_unsafe)]
    let Some(a) = super::ok_opt(unsafe {
        (leaf::preaggregate::PreaggCoverParts {
            arg0: heap.cast(),
            arg1: host.cast(),
            arg2: snap.cast(),
            arg3: rtr.cast_mut().cast(),
            arg4: st.cast(),
            arg5: sk.cast(),
            arg6: nsk.cast(),
            arg7: m.cast(),
        })
        .with_status(err)
    }) else {
        return ptr::null();
    };
    a.arg0.cast()
}
