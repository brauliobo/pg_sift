//! Rust leaf wrappers & migrated orchestration for `map_*` (replacing `f2_agg_pg_f2e_map.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::two::star_read::CSiftPreaggReadSpec;
use sift_pg_agg_exec::compat::r3_aex_ffi::agg_abi::CSiftAggSpec;
use sift_pg_f2_scope::preagg::derived_abi::SiftDerivedRecord;
use sift_pg_f2_storage::storage::leaf_bridge::{A_MEM_TRACKER, F2AggLeafArgs, call_a, call_b};

use sift_pg_base::abi::consts::SIFT_BUDGET_WORK_MEM;

pub(crate) unsafe fn sift_pg_map_pgexpr_vars(
    expr: *const c_void,
    vars_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(2, 4).ps([expr.cast_mut()]);
    if unsafe { call_b(104, &mut a, err) } != SiftStatus::Ok {
        return false;
    }
    unsafe { *vars_out = a.p[1] };
    a.b[0]
}

pub(crate) unsafe fn sift_pg_map_month_invariant_derive(
    spec: *const CSiftAggSpec,
    k: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([2])
        .ss_arr([6, k])
        .ps([spec.cast_mut().cast()]);
    unsafe { call_b(104, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_pgexpr_of<S, I, P>(
    spec: *const S,
    d: *const c_void,
    it: *const I,
    pin: *const P,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::ws(2, 5).ps([
        spec.cast_mut().cast(),
        d.cast_mut().cast(),
        it.cast_mut().cast(),
        pin.cast_mut().cast(),
    ]);
    if unsafe { call_b(104, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}

#[allow(clippy::too_many_arguments)]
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
    let mut a = F2AggLeafArgs::default()
        .ws_arr([2])
        .ss_arr([7, jslot, rdim])
        .ps([
            spec.cast_mut().cast(),
            u.cast(),
            rc.cast(),
            ivp.cast(),
            civ.cast(),
        ]);
    unsafe { call_b(104, &mut a, err) == SiftStatus::Ok && a.b[0] }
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
    let mut a = F2AggLeafArgs::default()
        .ws_arr([2])
        .ss_arr([8, didx, rdim])
        .ps([spec.cast_mut().cast(), u.cast(), ivp.cast(), civ.cast()]);
    unsafe { call_b(104, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_elem_cells_ok_f2(
    spec: *const CSiftAggSpec,
    eev: *const c_void,
    dims: *mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(1, 3).ps([spec.cast_mut().cast(), eev.cast_mut(), dims.cast()]);
    unsafe { call_b(104, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_elem_eval_open(
    quals: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::ws(1, 2).ps([quals]);
    if unsafe { call_b(104, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}

pub(crate) unsafe fn sift_pg_map_family_meta_read<O>(
    idx: *mut c_void,
    part: *const c_void,
    out: *mut O,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(3, 3).ps([idx, part.cast_mut(), out.cast()]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_map_read_projected<G>(
    rel: *mut c_void,
    pp: *const c_void,
    cube: c_int,
    slot: u32,
    rs: *const CSiftPreaggReadSpec,
    g: *mut G,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5, slot])
        .ss_arr([12, cube])
        .ps([rel, pp.cast_mut().cast(), rs.cast_mut().cast(), g.cast()]);
    unsafe { call_b(103, &mut a, err) };
}

pub(crate) unsafe fn sift_pg_map_exceeds_budget(
    rel: *mut c_void,
    pp: *const c_void,
    cube: c_int,
    slot: u32,
    ls: *const CSiftPreaggReadSpec,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5, slot])
        .ss_arr([13, cube])
        .ps([rel, pp.cast_mut(), ls.cast_mut().cast()]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_where_bin_mask<P, C>(
    eev: *const c_void,
    bcol: c_int,
    cb: unsafe extern "C" fn(*const P, *const C, *mut u8) -> bool,
    cd: *const CSiftPreaggCubeDesc,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default().ws_arr([1]).ss_arr([4, bcol]).ps([
        eev.cast_mut(),
        cb as usize as *mut c_void,
        cd.cast_mut().cast(),
        out.cast(),
    ]);
    unsafe { call_b(104, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

#[allow(clippy::too_many_arguments)]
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
    let mut a = F2AggLeafArgs::default()
        .ws_arr([6])
        .ss_arr([5, rl, np])
        .ps([
            eb.cast(),
            spec.cast_mut().cast(),
            o.cast_mut().cast(),
            rdim.cast_mut(),
            vqe,
            bcx,
        ]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_cube_skipped_grans(
    rel: *mut c_void,
    cubes: *const c_void,
    k: c_int,
    err: *mut SiftErrBuf,
) -> u32 {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5])
        .ss_arr([14, k])
        .ps([rel, cubes.cast_mut()]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return 0;
    }
    a.w[0]
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_map_injective(
    spec: *const CSiftAggSpec,
    em: *const c_void,
    eev: *const c_void,
    pipe: *const c_void,
    dict: *const c_void,
    bcx: *mut c_void,
    keep: *mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(6, 6).ps([
        spec.cast_mut().cast(),
        em.cast_mut(),
        eev.cast_mut(),
        pipe.cast_mut(),
        dict.cast_mut(),
        bcx,
        keep.cast(),
    ]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_map_stored_open(
    st: *mut c_void,
    heap: *mut c_void,
    base: *mut c_void,
    oid: u32,
    fq: *mut c_void,
    gl: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5, oid])
        .ss_arr([15, gl])
        .ps([st, heap, base, fq]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_map_derived_list_bind_part<O>(
    lb: *mut c_void,
    o: *const CSiftF2GranOffer,
    rel: *mut c_void,
    part: *const c_void,
    st: *mut c_void,
    rec: *const SiftDerivedRecord,
    err: *mut SiftErrBuf,
) -> *mut O {
    let mut a = F2AggLeafArgs::ws(6, 2).ps([
        lb.cast(),
        o.cast_mut().cast(),
        rel,
        part.cast_mut(),
        st.cast(),
        rec.cast_mut().cast(),
    ]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0].cast()
}

pub(crate) unsafe fn sift_pg_map_record_open<S, O>(
    st: *const S,
    rel: *mut c_void,
    part: *const c_void,
    rec: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> *const O {
    let mut a = F2AggLeafArgs::ws(5, 16).ps([
        st.cast_mut().cast(),
        rel,
        part.cast_mut(),
        rec.cast_mut().cast(),
        o.cast_mut().cast(),
    ]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.p[0].cast()
}

pub(crate) unsafe fn sift_pg_map_two_filter_dims_ok<S, X>(
    spec: *const S,
    ext: *mut X,
    ld: *mut u32,
    dl: *mut c_int,
    mr: *mut c_int,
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
    let mut a = F2AggLeafArgs::ws(5, 17).ps([st, o.cast_mut().cast()]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.p[0].cast()
}

pub(crate) unsafe fn sift_pg_map_mem_init_validation(tr: *mut c_void, err: *mut SiftErrBuf) {
    let mut a = F2AggLeafArgs::default()
        .ps([tr, c"sift map lookup validation".as_ptr().cast_mut().cast()])
        .bs_arr([true])
        .ss_arr([SIFT_BUDGET_WORK_MEM, 1, 1]);
    unsafe { call_a(A_MEM_TRACKER, &mut a, err) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_map_cover_parts<M>(
    heap: *mut c_void,
    host: *mut c_void,
    snap: *mut c_void,
    rtr: *const c_void,
    st: *mut c_void,
    sk: *mut *const u64,
    nsk: *mut c_int,
    m: *mut M,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut a = F2AggLeafArgs::ws(5, 18).ps([
        heap,
        host,
        snap,
        rtr.cast_mut(),
        st,
        sk.cast(),
        nsk.cast(),
        m.cast(),
    ]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.p[0]
}
