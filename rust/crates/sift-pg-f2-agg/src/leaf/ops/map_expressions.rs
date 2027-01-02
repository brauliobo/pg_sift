use crate::leaf::preaggregate;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use sift_abi::PgList;
use sift_pg_f2_storage::host::GranuleOffer;

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::abi::consts::SIFT_BUDGET_WORK_MEM;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::pg_try_call;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::shared::CSiftPreaggStored;
use sift_pg_f2_storage::storage::leaf::primitives;
pub(crate) fn sift_pg_map_pgexpr_vars(
    expr: Option<&sift_abi::PgNode>,
    vars_out: &mut *mut PgList,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_vars(
                expr.map_or(ptr::null(), ptr::from_ref).cast(),
                1,
                0,
                vars_out,
            )
        })
    }
}
pub(crate) fn sift_pg_map_month_invariant_derive(spec: &CSiftAggSpec, k: c_int) -> Result<bool, SiftError> {
    pg_try_call(|| sift_pg_agg_plan::plan::unnest::month_shift::sift_agg_month_invariant_derive(Some(spec), k))
}
pub(crate) fn sift_pg_map_pgexpr_of<S, D, I, P>(spec: &S, d: &D, it: &I, pin: &P) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_of(
                sift_pg_base::pg::mcxt_current().cast(),
                ptr::from_ref(spec).cast(),
                ptr::from_ref(d).cast(),
                ptr::from_ref(it).cast(),
                ptr::from_ref(pin).cast(),
            )
            .cast()
        })
    }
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
    unsafe {
        pg_try_call(|| {
            sift_pg_agg_plan::plan::unnest::month_shift::sift_agg_month_expr_jexpr(
                Some(spec),
                jslot,
                rdim,
                true,
                Some(u),
                Some(rc),
                Some(ivp),
                Some(&mut *ptr::from_mut(civ).cast()),
            )
        })
    }
}
pub(crate) fn sift_pg_map_month_expr_derive(
    spec: &CSiftAggSpec,
    didx: c_int,
    rdim: c_int,
    u: &mut u32,
    ivp: &mut c_int,
    civ: &mut sift_pg_agg_exec::unnest::leaf::CPgInterval,
) -> Result<bool, SiftError> {
    unsafe {
        let mut col: sift_pg_agg_exec::shared::exec_vexpr_expr_str::CSiftAggCol =
            sift_pg_base::zero::FromZeros::new_zeroed();
        pg_try_call(|| {
            sift_pg_agg_plan::plan::unnest::month_shift::sift_agg_month_expr_derive(
                Some(spec),
                didx,
                rdim,
                Some(u),
                Some(&mut col),
                Some(ivp),
                Some(&mut *ptr::from_mut(civ).cast()),
            )
        })
    }
}
pub(crate) fn sift_pg_map_elem_cells_ok_f2(
    spec: &CSiftAggSpec,
    eev: Option<&sift_abi::handles::SiftAggElemEval>,
    dims: &mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_pg_agg_plan::plan::unnest::cells::vqual::sift_agg_elem_cells_ok_f2(
                ptr::from_ref(spec).cast(),
                eev.map_or(ptr::null(), ptr::from_ref).cast(),
                dims,
                true,
                true,
            )
        })
    }
}
pub(crate) fn sift_pg_map_elem_eval_open(
    quals: Option<&mut PgList>,
) -> Result<*mut sift_abi::handles::SiftAggElemEval, SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_elem_eval_open(
                sift_pg_base::pg::mcxt_current(),
                quals.map_or(ptr::null(), |q| ptr::from_ref(q)),
            )
        })
    }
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
pub(crate) fn sift_pg_map_where_bin_mask(
    eev: Option<&sift_abi::handles::SiftAggElemEval>,
    bcol: c_int,
    cb: unsafe extern "C" fn(*const sift_pg_agg_exec::filter_eval::CSiftPred, *const c_void, *mut u8) -> bool,
    cd: &CSiftPreaggCubeDesc,
    out: &mut u8,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_elem_eval_where_mask(
                PgRef::from_raw(eev.map_or(ptr::null_mut(), |e| ptr::from_ref(e).cast_mut()).cast()),
                bcol,
                Some(cb),
                PgRef::from_raw(ptr::from_ref(cd).cast_mut().cast()),
                Some(out),
            )
        })
    }
}
pub(crate) fn sift_pg_map_vqual_bind<E, S, C>(
    eb: &mut E,
    spec: &S,
    o: &GranuleOffer<'_>,
    rdim: Option<&sift_pg_agg_plan::plan::abi::star::CSiftStarDim>,
    rl: c_int,
    np: c_int,
    vqe: Option<&mut PgList>,
    bcx: Option<&mut C>,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try_call(|| {
            crate::preagg::core::pred_vqual::sift_agg_preagg_map_vqual_bind(
                &mut *ptr::from_mut(eb).cast::<crate::preagg::dist::CSiftPreaggElemBind>(),
                &*ptr::from_ref(spec).cast::<CSiftAggSpec>(),
                o,
                rdim.and_then(|r| ptr::from_ref(r).cast::<sift_abi::handles::SiftStarDim>().as_ref()),
                rl,
                np,
                vqe.as_deref(),
                bcx.and_then(|c| ptr::from_mut(c).cast::<sift_abi::HostMemCtx>().as_ref()),
            )
        })
    }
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
    unsafe {
        pg_try_call(|| {
            crate::leaf::trampolines::sift_agg_preagg_map_injective(
                ptr::from_ref(spec).cast(),
                ptr::from_ref(em).cast_mut().cast(),
                eev.map_or(ptr::null_mut(), |e| ptr::from_ref(e).cast_mut()).cast(),
                ptr::from_ref(pipe).cast(),
                ptr::from_ref(dict).cast(),
                bcx.map_or(ptr::null_mut(), |c| ptr::from_mut(c)).cast(),
                keep.as_mut_ptr(),
            )
        })
    }
}
pub(crate) fn sift_pg_map_stored_open(
    st: &mut CSiftPreaggStored,
    heap: &HostRel,
    base: &HostRel,
    oid: u32,
    fq: Option<&PgList>,
    gl: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try_call(|| {
            crate::preagg::core::source::sift_preagg_stored_open(
                st,
                heap.as_ptr(),
                base.as_ptr(),
                oid,
                fq.map_or(ptr::null_mut(), |q| ptr::from_ref(q).cast_mut()),
                gl,
            )
        })
    }
}
pub(crate) fn sift_pg_map_derived_list_bind_part<L, O>(
    lb: &mut L,
    o: &GranuleOffer<'_>,
    rel: &HostRel,
    part: &sift_abi::handles::SiftPart,
    st: Option<&mut CSiftPreaggStored>,
    rec: Option<&SiftDerivedRecord>,
) -> Result<*mut O, SiftError> {
    unsafe {
        pg_try_call(|| {
            crate::two::fill::derived::sift_derived_list_bind_part(
                ptr::from_mut(lb).cast(),
                o,
                rel.as_ptr(),
                ptr::from_ref(part),
                st.map_or(ptr::null(), |s| ptr::from_ref(s).cast()),
                rec.map_or(ptr::null(), ptr::from_ref),
            )
            .cast()
        })
    }
}
pub(crate) unsafe fn sift_pg_map_record_open<O>(
    st: *const CSiftPreaggStored,
    rel: *mut HostRel,
    part: *const sift_abi::handles::SiftPart,
    rec: *const SiftDerivedRecord,
    o: &GranuleOffer<'_>,
) -> Result<*const O, SiftError> {
    unsafe {
        pg_try_call(|| {
            crate::preagg::core::source_live::sift_preagg_record_open(
                st.as_ref(),
                &*rel,
                part.cast::<sift_pg_f2_storage::storage::abi::structs::CSiftPart>().as_ref(),
                rec.as_ref(),
                o,
            )
            .cast_const()
            .cast()
        })
    }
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
