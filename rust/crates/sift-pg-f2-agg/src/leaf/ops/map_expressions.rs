use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::two::star_read::CSiftPreaggReadSpec;
use core::ffi::{c_int, c_void};
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::abi::consts::SIFT_BUDGET_WORK_MEM;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::storage::leaf;
pub(crate) unsafe fn sift_pg_map_pgexpr_vars(
    expr: *const sift_abi::PgNode,
    vars_out: &mut *mut c_void,
) -> Result<bool, SiftError> {
    let expr_m = expr.cast_mut();
    let mut a = leaf::preaggregate::AggPgexprVars::new(expr_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    *vars_out = a.arg1.cast();
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_month_invariant_derive(
    spec: *const CSiftAggSpec,
    k: c_int,
) -> Result<bool, SiftError> {
    let spec_m = spec.cast_mut();
    let mut a = leaf::preaggregate::AggMonthInvariantDerive::new(k, spec_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_pgexpr_of<S, I, P>(
    spec: *const S,
    d: *const c_void,
    it: *const I,
    pin: *const P,
) -> Result<*mut c_void, SiftError> {
    let (spec_m, d_m, it_m, pin_m) = (spec.cast_mut(), d.cast_mut(), it.cast_mut(), pin.cast_mut());
    let mut a = leaf::preaggregate::AggPgexprOf::new(
        spec_m.cast(),
        d_m.cast(),
        it_m.cast(),
        pin_m.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0)
}
pub(crate) unsafe fn sift_pg_map_month_expr_jexpr(
    spec: *const CSiftAggSpec,
    jslot: c_int,
    rdim: c_int,
    u: *mut u32,
    rc: *mut c_int,
    ivp: *mut c_int,
    civ: *mut u8,
) -> Result<bool, SiftError> {
    let spec_m = spec.cast_mut();
    let mut a = leaf::preaggregate::AggMonthExprJexpr::new(jslot, rdim, spec_m.cast(), u.cast(), rc.cast(), ivp.cast(), civ.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_month_expr_derive(
    spec: *const CSiftAggSpec,
    didx: c_int,
    rdim: c_int,
    u: *mut u32,
    ivp: *mut c_int,
    civ: *mut u8,
) -> Result<bool, SiftError> {
    let spec_m = spec.cast_mut();
    let mut a = leaf::preaggregate::AggMonthExprDerive::new(didx, rdim, spec_m.cast(), u.cast(), ivp.cast(), civ.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_elem_cells_ok_f2(
    spec: *const CSiftAggSpec,
    eev: *const sift_abi::handles::SiftAggElemEval,
    dims: *mut u64,
) -> Result<bool, SiftError> {
    let (spec_m, eev_m) = (spec.cast_mut(), eev.cast_mut());
    let mut a =
        leaf::preaggregate::AggElemCellsOkF2::new(spec_m.cast(), eev_m.cast(), dims.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_elem_eval_open(
    quals: *mut sift_abi::PgList,
) -> Result<*mut sift_abi::handles::SiftAggElemEval, SiftError> {
    let mut a = leaf::preaggregate::AggElemEvalOpen::new(quals.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_pg_map_family_meta_read<O>(
    idx: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    out: *mut O,
) -> Result<bool, SiftError> {
    let part_m = part.cast_mut();
    let mut a =
        leaf::preaggregate::PreaggFamilyMetaRead::new(idx.cast(), part_m.cast(), out.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_read_projected<G>(
    rel: *mut HostRel,
    pp: *const c_void,
    cube: c_int,
    slot: u32,
    rs: *const CSiftPreaggReadSpec,
    g: *mut G,
) -> Result<(), SiftError> {
    let (pp_m, rs_m) = (pp.cast_mut(), rs.cast_mut());
    let mut a = leaf::preaggregate::PreaggGranReadProjected::new(slot, cube, rel.cast(), pp_m.cast(), rs_m.cast(), g.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_pg_map_exceeds_budget(
    rel: *mut HostRel,
    pp: *const c_void,
    cube: c_int,
    slot: u32,
    ls: *const CSiftPreaggReadSpec,
) -> Result<bool, SiftError> {
    let (pp_m, ls_m) = (pp.cast_mut(), ls.cast_mut());
    let mut a = leaf::preaggregate::PreaggGranExceedsBudget::new(slot, cube, rel.cast(), pp_m.cast(), ls_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_where_bin_mask<P, C>(
    eev: *const sift_abi::handles::SiftAggElemEval,
    bcol: c_int,
    cb: unsafe extern "C" fn(*const P, *const C, *mut u8) -> bool,
    cd: *const CSiftPreaggCubeDesc,
    out: *mut u8,
) -> Result<bool, SiftError> {
    let (eev_m, cd_m) = (eev.cast_mut(), cd.cast_mut());
    let mut a = leaf::preaggregate::AggElemEvalWhereMask::new(
        bcol,
        eev_m.cast(),
        core::ptr::with_exposed_provenance_mut(cb as usize),
        cd_m.cast(),
        out.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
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
) -> Result<bool, SiftError> {
    let (spec_m, o_m, rdim_m) = (spec.cast_mut(), o.cast_mut(), rdim.cast_mut());
    let mut a = leaf::preaggregate::AggPreaggMapVqualBind {
        index1: rl,
        index2: np,
        arg0: eb.cast(),
        arg1: spec_m.cast(),
        arg2: o_m.cast(),
        arg3: rdim_m.cast(),
        arg4: vqe.cast(),
        arg5: bcx.cast(),
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_cube_skipped_grans(
    rel: *mut HostRel,
    cubes: *const c_void,
    k: c_int,
) -> Result<u32, SiftError> {
    let cubes_m = cubes.cast_mut();
    let mut a = leaf::preaggregate::PreaggCubeSkippedGrans::new(5, k, rel.cast(), cubes_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.oid0)
}
pub(crate) unsafe fn sift_pg_map_injective(
    spec: *const CSiftAggSpec,
    em: *const c_void,
    eev: *const sift_abi::handles::SiftAggElemEval,
    pipe: *const c_void,
    dict: *const c_void,
    bcx: *mut c_void,
    keep: *mut u64,
) -> Result<bool, SiftError> {
    let (spec_m, em_m, eev_m, pipe_m, dict_m) = (
        spec.cast_mut(),
        em.cast_mut(),
        eev.cast_mut(),
        pipe.cast_mut(),
        dict.cast_mut(),
    );
    let mut a = leaf::preaggregate::AggPreaggMapInjective::new(
        spec_m.cast(),
        em_m.cast(),
        eev_m.cast(),
        pipe_m.cast(),
        dict_m.cast(),
        bcx.cast(),
        keep.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_stored_open(
    st: *mut c_void,
    heap: *mut HostRel,
    base: *mut u8,
    oid: u32,
    fq: *mut c_void,
    gl: c_int,
) -> Result<bool, SiftError> {
    let mut a = leaf::preaggregate::PreaggStoredOpen::new(
        oid,
        gl,
        st.cast(),
        heap.cast(),
        base.cast(),
        fq.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_pg_map_derived_list_bind_part<O>(
    lb: *mut c_void,
    o: *const CSiftF2GranOffer,
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    st: *mut c_void,
    rec: *const SiftDerivedRecord,
) -> Result<*mut O, SiftError> {
    let (o_m, part_m, rec_m) = (o.cast_mut(), part.cast_mut(), rec.cast_mut());
    let mut a = leaf::preaggregate::DerivedListBindPart::new(lb, o_m.cast(), rel.cast(), part_m.cast(), st.cast(), rec_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_pg_map_record_open<S, O>(
    st: *const S,
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    rec: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> Result<*const O, SiftError> {
    let (st_m, part_m, rec_m, o_m) = (st.cast_mut(), part.cast_mut(), rec.cast_mut(), o.cast_mut());
    let mut a = leaf::preaggregate::PreaggRecordOpen::new(st_m.cast(), rel.cast(), part_m.cast(), rec_m.cast(), o_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_pg_map_two_filter_dims_ok<S, X>(
    spec: *const S,
    ext: *mut X,
    ld: &mut u32,
    dl: &mut c_int,
    mr: &mut c_int,
) -> bool {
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
) -> Result<*const SiftDerivedRecord, SiftError> {
    let o_m = o.cast_mut();
    let mut a = leaf::preaggregate::PreaggStoredElemRecord::new(st, o_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_pg_map_mem_init_validation(tr: *mut c_void) -> Result<(), SiftError> {
    let name_m = c"sift map lookup validation".as_ptr().cast_mut();
    let mut a = leaf::primitives::MemInit::new(
        tr.cast(),
        name_m.cast(),
        true,
        SIFT_BUDGET_WORK_MEM,
        1,
        1,
    );
    pg_try(|eb| unsafe { a.call(eb) })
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
) -> Result<*const c_void, SiftError> {
    let rtr_m = rtr.cast_mut();
    let mut a = leaf::preaggregate::PreaggCoverParts {
        arg0: heap.cast(),
        arg1: host.cast(),
        arg2: snap.cast(),
        arg3: rtr_m.cast(),
        arg4: st.cast(),
        arg5: sk.cast(),
        arg6: nsk.cast(),
        arg7: m.cast(),
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
