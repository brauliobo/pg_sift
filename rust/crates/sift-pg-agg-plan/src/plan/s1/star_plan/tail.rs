use super::*;
use crate::hooks;
use crate::plan::bridge::ast_helpers;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::client::list_ptr;
use crate::plan::host::inlines::pack;
use crate::plan::host::{invoke, pg};
use crate::plan::pb;
use core::ffi::c_void;
fn refuse_single(message: &str) -> Result<(), SiftError> {
    let reason = pb::pg_pstrdup(message)?;
    invoke::void_ptr_u32_ptr(
        sift_agg_arm_refused_by as *mut sift_abi::PgNode,
        c"single".as_ptr().cast_mut().cast(),
        12,
        reason.cast(),
    )?;
    Ok(())
}
pub fn freg_count(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let sp = ap_host::fd_addr(a0, FD_AGGPLAN_SPEC);
    let freg = fd_ptr(a0, FD_AGGPLAN_FREG);
    let nd = fd_get(sp, FD_SIFTAGGSPEC_NDERIVE);
    let nf = fd_get(sp, FD_SIFTAGGSPEC_NFCOLS);
    let nfl = fd_get(sp, FD_SIFTAGGSPEC_NFILTERS);
    let flt = fd_ptr(sp, FD_SIFTAGGSPEC_FILTER);
    let pgx = fd_ptr(sp, FD_SIFTAGGSPEC_PGEXPR);
    let jm = fd_ptr(sp, FD_SIFTAGGSPEC_JMEMBERS);
    let _ = flt;
    let dr = fd_get(a0, FD_AGGPLAN_DERIVE_RAISES);
    let jlo = fd_get(a0, FD_AGGPLAN_JEXPR_LAST_ORDER);
    let ju = fd_get(a0, FD_AGGPLAN_JEXPR_UNORDERED);
    let hr = fd_get(a0, FD_AGGPLAN_HEAP_ROWS);
    let nfr = invoke::int_ptr(sift_freg_count as *mut sift_abi::PgNode, freg)?;
    let npg = list_length(pgx.cast());
    let njm = list_length(jm.cast());
    let values = [nd, dr, nf, nfl, nfr, npg, njm, jlo];
    for base in [0, 4] {
        fd_set_batch(
            a1,
            core::array::from_fn::<_, 4, _>(|i| {
                (COMPILE_SNAPSHOT_FIELDS[base + i], values[base + i])
            }),
        );
    }
    fd_set(a1, FD_SIFTAGGCOMPILESNAP_JEXPR_UNORDERED, ju);
    fd_set(a1, FD_SIFTAGGCOMPILESNAP_HEAP_ROWS, hr);
    let ext = fd_ptr(a0, FD_AGGPLAN_SPEC_EXT);
    Ok(if !ext.is_null() {
        ext
    } else {
        fd_ptr(a0, FD_AGGPLAN_XSEED)
    })
}
pub fn truncate(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let sp = ap_host::fd_addr(a0, FD_AGGPLAN_SPEC);
    let freg = fd_ptr(a0, FD_AGGPLAN_FREG);
    let nd = fd_get(a1, FD_SIFTAGGCOMPILESNAP_NDERIVE);
    let dr = fd_get(a1, FD_SIFTAGGCOMPILESNAP_DERIVE_RAISES);
    let nf = fd_get(a1, FD_SIFTAGGCOMPILESNAP_NFCOLS);
    let nfl = fd_get(a1, FD_SIFTAGGCOMPILESNAP_NFILTERS);
    let nfr = fd_get(a1, FD_SIFTAGGCOMPILESNAP_NFREG);
    let npg = fd_get(a1, FD_SIFTAGGCOMPILESNAP_NPGEXPR);
    let njm = fd_get(a1, FD_SIFTAGGCOMPILESNAP_NJMEMBERS);
    let jlo = fd_get(a1, FD_SIFTAGGCOMPILESNAP_JEXPR_LAST_ORDER);
    let ju = fd_get(a1, FD_SIFTAGGCOMPILESNAP_JEXPR_UNORDERED);
    let hr = fd_get(a1, FD_SIFTAGGCOMPILESNAP_HEAP_ROWS);
    let flt = fd_ptr(sp, FD_SIFTAGGSPEC_FILTER);
    let pgx = fd_ptr(sp, FD_SIFTAGGSPEC_PGEXPR);
    let jm = fd_ptr(sp, FD_SIFTAGGSPEC_JMEMBERS);
    let flt2 = pg::truncate(flt, nfl as i32 as i64)?;
    invoke::void_ptr_u32(sift_freg_truncate as *mut sift_abi::PgNode, freg, nfr)?;
    let pgx2 = pg::truncate(pgx, npg as i32 as i64)?;
    let jm2 = pg::truncate(jm, njm as i32 as i64)?;
    fd_set(sp, FD_SIFTAGGSPEC_NDERIVE, nd);
    fd_set(sp, FD_SIFTAGGSPEC_NFCOLS, nf);
    fd_set(sp, FD_SIFTAGGSPEC_NFILTERS, nfl);
    fd_set_ptr(sp, FD_SIFTAGGSPEC_FILTER, flt2);
    fd_set_ptr(sp, FD_SIFTAGGSPEC_PGEXPR, pgx2);
    fd_set_ptr(sp, FD_SIFTAGGSPEC_JMEMBERS, jm2);
    fd_set(a0, FD_AGGPLAN_DERIVE_RAISES, dr);
    fd_set(a0, FD_AGGPLAN_JEXPR_LAST_ORDER, jlo);
    fd_set(a0, FD_AGGPLAN_JEXPR_UNORDERED, ju);
    fd_set(a0, FD_AGGPLAN_HEAP_ROWS, hr);
    let ext = fd_ptr(a0, FD_AGGPLAN_SPEC_EXT);
    Ok(if !ext.is_null() {
        ext
    } else {
        fd_ptr(a0, FD_AGGPLAN_XSEED)
    })
}
pub fn list_replace(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    i1: i64,
) -> Result<(), SiftError> {
    crate::plan::host::client::list_replace(a0.cast(), i1, a1);
    Ok(())
}
pub fn alloc_zero(a0: *mut sift_abi::PgNode, a1: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let sh = pg::alloc_zero(struct_size(SZ_SIFTAGGJOINSHAPE))?;
    fd_set_ptr(sh, FD_SIFTAGGJOINSHAPE_FACT, a0);
    fd_set(sh, FD_SIFTAGGJOINSHAPE_ND, a1);
    Ok(sh)
}
pub fn star_plan_alloc_zero() -> Result<*mut sift_abi::PgNode, SiftError> {
    let gd = pg::alloc_zero(16 * struct_size(SZ_SIFTAGGGUARDDIM))?;
    Ok(gd)
}
pub fn set_aggjoinshape_dim_fields(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: *mut sift_abi::PgNode,
    a3: u64,
    a4: u64,
) -> Result<(), SiftError> {
    let dm = fd_addr(a0, FD_SIFTAGGJOINSHAPE_DIM)
        .wrapping_byte_add((a1 * struct_size(SZ_SIFTAGGJOINDIM)) as usize);
    unsafe { ptr::write_bytes(dm.cast::<u8>(), 0, struct_size(SZ_SIFTAGGJOINDIM) as usize) };
    fd_set_batch(
        dm,
        [
            (FD_SIFTAGGJOINDIM_REL, (a2) as usize as u64),
            (FD_SIFTAGGJOINDIM_RELS, fd_get(a2, FD_RELOPTINFO_RELIDS)),
            (FD_SIFTAGGJOINDIM_MODE, a3),
            (FD_SIFTAGGJOINDIM_NKEYS, a4),
        ],
    );
    Ok(())
}
pub fn set_aggguarddim_rels_fields(
    a0: u64,
    a1: u64,
    a2: *mut sift_abi::PgNode,
    a3: u64,
    a4: u64,
) -> Result<(), SiftError> {
    let dm = u2p(a0 + a1 * struct_size(SZ_SIFTAGGGUARDDIM));
    unsafe { ptr::write_bytes(dm.cast::<u8>(), 0, struct_size(SZ_SIFTAGGGUARDDIM) as usize) };
    fd_set_batch(
        dm,
        [
            (FD_SIFTAGGGUARDDIM_RELS, fd_get(a2, FD_RELOPTINFO_RELIDS)),
            (FD_SIFTAGGGUARDDIM_MODE, a3),
            (FD_SIFTAGGGUARDDIM_NKEYS, a4),
        ],
    );
    Ok(())
}
pub fn aggjoinshape_dim_fields(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
    a5: u64,
) -> Result<(), SiftError> {
    let dm = fd_addr(a0, FD_SIFTAGGJOINSHAPE_DIM)
        .wrapping_byte_add((a1 * struct_size(SZ_SIFTAGGJOINDIM)) as usize);
    arr_rw(
        fd_addr(dm, FD_SIFTAGGJOINDIM_KEY),
        8,
        a2,
        true,
        (a3) as usize as u64,
    );
    arr_rw(
        fd_addr(dm, FD_SIFTAGGJOINDIM_PROBE),
        8,
        a2,
        true,
        (a4) as usize as u64,
    );
    arr_rw(
        fd_addr(dm, FD_SIFTAGGJOINDIM_KOPNO),
        4,
        a2,
        true,
        a5 & 0xFFFF_FFFF,
    );
    arr_rw(fd_addr(dm, FD_SIFTAGGJOINDIM_KCOLL), 4, a2, true, a5 >> 32);
    Ok(())
}
pub fn aggguarddim_keys(
    a0: u64,
    a1: u64,
    a2: u64,
    a3: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let dm = u2p(a0 + a1 * struct_size(SZ_SIFTAGGGUARDDIM));
    arr_rw(
        fd_addr(dm, FD_SIFTAGGGUARDDIM_KEYS),
        8,
        a2,
        true,
        (a3) as usize as u64,
    );
    Ok(())
}
pub fn join_fact_empty_reads(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let (reads, none_rels, equi_only) = hooks::join_fact_empty_reads(
            (a0) as usize as u64,
            (a1) as usize as u64,
            a2,
            (a3) as usize as u64,
            (a4) as usize as u64,
        )?;
        out[1..3].copy_from_slice(&[u64::from(equi_only), none_rels]);
        u64::from(reads)
    };
    Ok((out[0], out[1], out[2]))
}
pub fn join_dim_quals_raise(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: u64,
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let rids = fd_ptr(a2, FD_RELOPTINFO_RELIDS);
        if !crate::plan::pb::join_star::join_dim_quals_raise_rs(a0.cast(), rids.cast())? {
            return {
                out[0] = 1;
                Ok((out[0], out[1], out[2]))
            };
        }
        let (mut gd, mut ga) = (0u32, 0u32);
        let ok = invoke::bool_ptr_ptr_ptr_ptr_int_int_ptr_ptr(
            sift_agg_join_dim_guards as *mut sift_abi::PgNode,
            a0,
            a1,
            rids,
            a3,
            a4,
            a4,
            (&raw mut gd).cast(),
            (&raw mut ga).cast(),
        )?;
        if ok != 0 {
            out[1..3].copy_from_slice(&[u64::from(gd), u64::from(ga)]);
        }
        ok
    };
    Ok((out[0], out[1], out[2]))
}
pub fn var_type(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: u64,
    a5: u64,
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let dt = read::var_type(a3);
        let mut r_out = 0.0f64;
        let mut ok_out = false;
        let b = invoke::f64_ptr_ptr_u32_int_ptr_u32_u64_ptr_ptr(
            sift_agg_dim_dense_bytes as *mut sift_abi::PgNode,
            a0,
            a1,
            a5 & 0xFFFF_FFFF,
            a5 >> 32,
            a2,
            dt,
            a4,
            (&raw mut r_out).cast(),
            (&raw mut ok_out).cast(),
        )?;
        out[1..3].copy_from_slice(&[r_out.to_bits(), u64::from(ok_out)]);
        b
    };
    Ok((out[0], out[1], out[2]))
}
pub fn relopt_rows(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let rows = f64::from_bits(read::relopt_rows(a0));
    let msg = format!("a limited lookup table ({rows:.0} rows) passes its share of work_mem");
    refuse_single(&msg)?;
    Ok(())
}
pub fn dim_path(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
    a5: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(unsafe {
        sift_agg_dim_path(
            (a0).cast(),
            (a1).cast_const().cast(),
            (a2).cast(),
            (a5 & 0xFFFF_FFFF) as u32,
            (a5 >> 32) as i32,
            (a3).cast_const().cast(),
            (a4).cast_const().cast(),
        )
    }
    .map(|p| p.cast::<sift_abi::PgNode>())?)
}
pub fn fact_paths(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, p = [a0, a1, a2, a3].map(|p| p.cast::<u8>()), i = [9]);
    let _ = op_d(10, ap)?;
    Ok(())
}
pub fn plan_base_relids(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<*mut sift_abi::PgNode, SiftError> = {
        let pl = fd_get(a0, FD_PLANNERINFO_PLACEHOLDER_LIST);
        let jl = fd_get(a0, FD_PLANNERINFO_JOIN_INFO_LIST);
        let lat = fd_get(a0, FD_PLANNERINFO_HASLATERALRTES);
        let pc = fd_get(a0, FD_PLANNERINFO_HASPSEUDOCONSTANTQUALS);
        out[1..4].copy_from_slice(&[pl, jl, lat | (pc << 1)]);
        invoke::ptr_ptr_ptr(sift_agg_plan_base_relids as *mut sift_abi::PgNode, a0, a1)
    };
    out[0] = (value?) as usize as u64;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn placeholderinfo_ph_eval_at_fields(
    a0: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut out = [core::ptr::null_mut::<c_void>(); 4];

    out[0] = {
        let ev = fd_ptr(a0, FD_PLACEHOLDERINFO_PH_EVAL_AT);
        let pv = fd_ptr(a0, FD_PLACEHOLDERINFO_PH_VAR);
        out[1] = ev.cast();
        pv.cast()
    };
    Ok((out[0].cast(), out[1].cast()))
}
pub fn copy_target(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = pg::copy_target(field_pointer(a0, FD_PATH_PATHTARGET))?;
    Ok(ap)
}
pub fn copy(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let cp = pg::ast_copy(a1)?;
    pg::add_column(a0, cp, 0)?;
    Ok(crate::plan::host::client::list_length(
        field_pointer(a0, FD_PATHTARGET_EXPRS).cast(),
    ))
}
pub fn cost_target(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::cost_target(a0, a2)?;
    let ap = pg::project_path(a0, a1, a3, a2)?;
    let proj = ap;
    let psafe = fd_get(a3, FD_PATH_PARALLEL_SAFE) != 0 && {
        let ps = pg::parallel_safe(a0, field_pointer(a2, FD_PATHTARGET_EXPRS))?;
        ps != 0
    };
    fd_set(proj, FD_PATH_PARALLEL_SAFE, u64::from(psafe));
    Ok(proj)
}
pub fn plan_query_ok(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    i1: i64,
) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        if unsafe { sift_agg_plan_query_ok((a0).cast(), (a1).cast()) }.map(u64::from)? == 0 {
            return {
                out[0] = 0;
                Ok(out[0])
            };
        }
        if i1 > 0 {
            let msg = format!("{i1} tables, the fact table and up to 8 it looks up");
            refuse_single(&msg)?;
        }
        1
    };
    Ok(out[0])
}
pub fn query_target_list(a0: *mut sift_abi::PgNode, i1: i64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let gc = fd_ptr(a0, FD_PLANNERINFO_PROCESSED_GROUPCLAUSE);
        let parse = fd_ptr(a0, FD_PLANNERINFO_PARSE);
        if i1 >= list_length(gc.cast()) as i64 {
            return {
                out[0] = 0;
                Ok(out[0])
            };
        }
        let sgc = list_node(gc.cast(), i1).cast();
        let tl = read::query_target_list(parse).cast::<sift_abi::PgNode>();
        let ap = pg::sort_tle(sgc, tl)?;
        if ap.is_null() {
            0
        } else {
            fd_get(ap, FD_TARGETENTRY_RESNO)
        }
    };
    Ok(out[0])
}
pub fn join_key_op(a0: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let cl = fd_get(a0, FD_RESTRICTINFO_IS_CLONE);
        let pd = fd_get(a0, FD_RESTRICTINFO_IS_PUSHED_DOWN);
        let or = fd_ptr(a0, FD_RESTRICTINFO_OUTER_RELIDS);
        let op = if cl != 0 {
            core::ptr::null_mut::<c_void>()
        } else {
            (invoke::ptr_ptr_ptr(
                sift_agg_join_key_op as *mut sift_abi::PgNode,
                a0,
                core::ptr::null_mut(),
            )?)
            .cast()
        };
        let (va, vb, op_c) = if !op.is_null() {
            let args = fd_ptr(op.cast_const().cast(), FD_OPEXPR_ARGS);
            let opno = fd_get(op.cast_const().cast(), FD_OPEXPR_OPNO);
            let coll = fd_get(op.cast_const().cast(), FD_OPEXPR_INPUTCOLLID);
            let va = ast_helpers::plain_var_impl((list_ptr(args.cast(), 0)).cast());
            let vb = ast_helpers::plain_var_impl((list_ptr(args.cast(), 1)).cast());
            (va, vb, opno | (coll << 32))
        } else {
            (
                core::ptr::null_mut::<sift_abi::PgNode>(),
                core::ptr::null_mut::<sift_abi::PgNode>(),
                0,
            )
        };
        let am = !va.is_null()
            && crate::plan::host::client::bitmap(or.cast())
                .member((read::var_no(va) as i64) as i32);
        let bm = !vb.is_null()
            && crate::plan::host::client::bitmap(or.cast())
                .member((read::var_no(vb) as i64) as i32);
        out[1..4].copy_from_slice(&[(va) as usize as u64, (vb) as usize as u64, op_c]);

        cl | (u64::from(!op.is_null()) << 1)
            | (pd << 2)
            | (u64::from(am) << 5)
            | (u64::from(bm) << 6)
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn star_lift_rows(
    root: *mut sift_abi::PgNode,
    fact: *mut sift_abi::PgNode,
    output: *mut sift_abi::PgNode,
    atts: &[i16],
    dims: &[*mut sift_abi::PgNode],
    charge: *mut sift_abi::PgNode,
    input_rows: f64,
) -> Result<f64, SiftError> {
    let guess = invoke::f64_ptr_ptr_ptr_ptr_int_f64(
        sift_agg_lookups_guess as *mut sift_abi::PgNode,
        root,
        fact,
        atts.as_ptr().cast_mut().cast(),
        dims.as_ptr().cast_mut().cast(),
        dims.len() as u64,
        input_rows.to_bits(),
    )?;
    let lifted = invoke::f64_ptr_ptr_f64_f64_f64_ptr(
        sift_agg_join_charge_and_lift as *mut sift_abi::PgNode,
        fact,
        output,
        guess,
        0.0f64.to_bits(),
        input_rows.to_bits(),
        charge,
    )?;
    Ok(f64::from_bits(lifted))
}
const COMPILE_SNAPSHOT_FIELDS: [u16; 8] = [
    FD_SIFTAGGCOMPILESNAP_NDERIVE,
    FD_SIFTAGGCOMPILESNAP_DERIVE_RAISES,
    FD_SIFTAGGCOMPILESNAP_NFCOLS,
    FD_SIFTAGGCOMPILESNAP_NFILTERS,
    FD_SIFTAGGCOMPILESNAP_NFREG,
    FD_SIFTAGGCOMPILESNAP_NPGEXPR,
    FD_SIFTAGGCOMPILESNAP_NJMEMBERS,
    FD_SIFTAGGCOMPILESNAP_JEXPR_LAST_ORDER,
];
