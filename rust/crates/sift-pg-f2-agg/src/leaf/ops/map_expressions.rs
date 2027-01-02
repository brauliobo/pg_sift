use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use sift_pg_f2_storage::host::GranuleOffer;

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::abi::consts::SIFT_BUDGET_WORK_MEM;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::shared::CSiftPreaggStored;
use sift_pg_f2_storage::storage::leaf::{preaggregate, primitives};
pub(crate) fn sift_pg_map_pgexpr_vars(
    expr: Option<&sift_abi::PgNode>,
    vars_out: &mut *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    let mut a = preaggregate::AggPgexprVars::new(expr.map_or(ptr::null_mut(), |e| ptr::from_ref(e).cast_mut()).cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    *vars_out = a.arg1.cast();
    Ok(a.flag0)
}
pub(crate) fn sift_pg_map_month_invariant_derive(spec: &CSiftAggSpec, k: c_int) -> Result<bool, SiftError> {
    let mut a = preaggregate::AggMonthInvariantDerive::new(k, ptr::from_ref(spec).cast_mut().cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_pg_map_pgexpr_of<S, D, I, P>(spec: &S, d: &D, it: &I, pin: &P) -> Result<*mut c_void, SiftError> {
    let mut a = preaggregate::AggPgexprOf::new(
        ptr::from_ref(spec).cast_mut().cast(),
        ptr::from_ref(d).cast_mut().cast(),
        ptr::from_ref(it).cast_mut().cast(),
        ptr::from_ref(pin).cast_mut().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0)
}
pub(crate) fn sift_pg_map_month_expr_jexpr(
    spec: &CSiftAggSpec,
    jslot: c_int,
    rdim: c_int,
    u: &mut u32,
    rc: &mut c_int,
    ivp: &mut c_int,
    civ: &mut sift_pg_agg_exec::unnest::leaf::CPgInterval,
) -> Result<bool, SiftError> {
    let mut a = preaggregate::AggMonthExprJexpr::new(
        jslot,
        rdim,
        ptr::from_ref(spec).cast_mut().cast(),
        ptr::from_mut(u).cast(),
        rc,
        ivp,
        ptr::from_mut(civ).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_pg_map_month_expr_derive(
    spec: &CSiftAggSpec,
    didx: c_int,
    rdim: c_int,
    u: &mut u32,
    ivp: &mut c_int,
    civ: &mut sift_pg_agg_exec::unnest::leaf::CPgInterval,
) -> Result<bool, SiftError> {
    let mut a = preaggregate::AggMonthExprDerive::new(
        didx,
        rdim,
        ptr::from_ref(spec).cast_mut().cast(),
        ptr::from_mut(u).cast(),
        ptr::from_mut(ivp).cast(),
        ptr::from_mut(civ).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_pg_map_elem_cells_ok_f2(
    spec: &CSiftAggSpec,
    eev: Option<&sift_abi::handles::SiftAggElemEval>,
    dims: &mut u64,
) -> Result<bool, SiftError> {
    let mut a = preaggregate::AggElemCellsOkF2::new(
        ptr::from_ref(spec).cast_mut().cast(),
        eev.map_or(ptr::null_mut(), |e| ptr::from_ref(e).cast_mut()).cast(),
        ptr::from_mut(dims).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_pg_map_elem_eval_open(
    quals: Option<&mut sift_abi::PgList>,
) -> Result<*mut sift_abi::handles::SiftAggElemEval, SiftError> {
    let mut a = preaggregate::AggElemEvalOpen::new(quals.map_or(ptr::null_mut(), ptr::from_mut).cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) fn sift_pg_map_family_meta_read<O>(
    idx: &HostRel,
    part: &sift_abi::handles::SiftPart,
    out: &mut O,
) -> Result<bool, SiftError> {
    let mut a = preaggregate::PreaggFamilyMetaRead::new(
        idx.as_ptr().cast(),
        ptr::from_ref(part).cast_mut().cast(),
        ptr::from_mut(out).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_pg_map_where_bin_mask<P, C>(
    eev: Option<&sift_abi::handles::SiftAggElemEval>,
    bcol: c_int,
    cb: unsafe extern "C" fn(*const P, *const C, *mut u8) -> bool,
    cd: &CSiftPreaggCubeDesc,
    out: &mut u8,
) -> Result<bool, SiftError> {
    let mut a = preaggregate::AggElemEvalWhereMask::new(
        bcol,
        eev.map_or(ptr::null_mut(), |e| ptr::from_ref(e).cast_mut()).cast(),
        ptr::with_exposed_provenance_mut(cb as usize),
        ptr::from_ref(cd).cast_mut().cast(),
        ptr::from_mut(out).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_pg_map_vqual_bind<E, S, C>(
    eb: &mut E,
    spec: &S,
    o: &GranuleOffer<'_>,
    rdim: Option<&sift_pg_agg_plan::plan::abi::star::CSiftStarDim>,
    rl: c_int,
    np: c_int,
    vqe: Option<&mut sift_abi::PgList>,
    bcx: Option<&mut C>,
) -> Result<bool, SiftError> {
    let mut a = preaggregate::AggPreaggMapVqualBind {
        index1: rl,
        index2: np,
        arg0: ptr::from_mut(eb).cast(),
        arg1: ptr::from_ref(spec).cast_mut().cast(),
        arg2: ptr::from_ref(o.record()).cast_mut().cast(),
        arg3: rdim.map_or(ptr::null_mut(), |r| ptr::from_ref(r).cast_mut()).cast(),
        arg4: vqe.map_or(ptr::null_mut(), ptr::from_mut).cast(),
        arg5: bcx.map_or(ptr::null_mut(), ptr::from_mut).cast(),
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_pg_map_injective<E, P, D, C>(
    spec: &CSiftAggSpec,
    em: &E,
    eev: Option<&sift_abi::handles::SiftAggElemEval>,
    pipe: &P,
    dict: &D,
    bcx: Option<&mut C>,
    keep: &mut [u64],
) -> Result<bool, SiftError> {
    let mut a = preaggregate::AggPreaggMapInjective::new(
        ptr::from_ref(spec).cast_mut().cast(),
        ptr::from_ref(em).cast_mut().cast(),
        eev.map_or(ptr::null_mut(), |e| ptr::from_ref(e).cast_mut()).cast(),
        ptr::from_ref(pipe).cast_mut().cast(),
        ptr::from_ref(dict).cast_mut().cast(),
        bcx.map_or(ptr::null_mut(), ptr::from_mut).cast(),
        keep.as_mut_ptr().cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_pg_map_stored_open(
    st: &mut CSiftPreaggStored,
    heap: &HostRel,
    base: &HostRel,
    oid: u32,
    fq: Option<&sift_abi::PgList>,
    gl: c_int,
) -> Result<bool, SiftError> {
    let mut a = preaggregate::PreaggStoredOpen::new(
        oid,
        gl,
        ptr::from_mut(st).cast(),
        heap.as_ptr().cast(),
        base.as_ptr().cast(),
        fq.map_or(ptr::null_mut(), |q| ptr::from_ref(q).cast_mut()).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_pg_map_derived_list_bind_part<L, O>(
    lb: &mut L,
    o: &GranuleOffer<'_>,
    rel: &HostRel,
    part: &sift_abi::handles::SiftPart,
    st: Option<&mut CSiftPreaggStored>,
    rec: Option<&SiftDerivedRecord>,
) -> Result<*mut O, SiftError> {
    let mut a = preaggregate::DerivedListBindPart::new(
        ptr::from_mut(lb).cast(),
        ptr::from_ref(o.record()).cast_mut().cast(),
        rel.as_ptr().cast(),
        ptr::from_ref(part).cast_mut().cast(),
        st.map_or(ptr::null_mut(), ptr::from_mut).cast(),
        rec.map_or(ptr::null_mut(), |r| ptr::from_ref(r).cast_mut()).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_pg_map_record_open<O>(
    st: *const CSiftPreaggStored,
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    rec: *const SiftDerivedRecord,
    o: &GranuleOffer<'_>,
) -> Result<*const O, SiftError> {
    let (st_m, part_m, rec_m, o_m) =
        (st.cast_mut(), part.cast_mut(), rec.cast_mut(), core::ptr::from_ref(o.record()).cast_mut());
    let mut a = preaggregate::PreaggRecordOpen::new(st_m.cast(), rel.cast(), part_m.cast(), rec_m.cast(), o_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) fn sift_pg_map_two_filter_dims_ok<S, X>(
    spec: &S,
    ext: &mut X,
    ld: &mut u32,
    dl: &mut c_int,
    mr: &mut c_int,
) -> bool {
    unsafe {
        sift_pg_agg_plan::plan::unnest::cells::two_dead::sift_agg_two_filter_dims_ok(
            &*ptr::from_ref(spec).cast(),
            -1,
            &mut *ptr::from_mut(ext).cast(),
            ld,
            dl,
            mr,
        )
    }
}
pub(crate) use super::two_level_storage::sift_f2pg_two_stored_elem_record as sift_pg_map_stored_elem_record;
pub(crate) fn sift_pg_map_mem_init_validation(
    tr: &mut sift_pg_base::abi::engine::CMemTracker,
) -> Result<(), SiftError> {
    let name_m = c"sift map lookup validation".as_ptr().cast_mut();
    let mut a = primitives::MemInit::new(ptr::from_mut(tr).cast(), name_m.cast(), true, SIFT_BUDGET_WORK_MEM, 1, 1);
    pg_try(|eb| unsafe { a.call(eb) })
}
