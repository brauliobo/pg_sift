#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::client::list_ptr;
use crate::plan::host::inlines::{copy_string, pack, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

pub fn star_plan_leaf_part(io: &mut S1Io) -> Result<u64, SiftError> {
    let sub = io.i[0];
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let i1 = io.i[1];
    let mut ap = SiftApArgs::default();
    match sub {
        34 => {
            if i1 == 0 {
                let sh = pg_leaf::alloc_zero(struct_size(SZ_SIFTAGGJOINSHAPE))?;
                fd_set_batch(
                    sh,
                    [(FD_SIFTAGGJOINSHAPE_FACT, a0), (FD_SIFTAGGJOINSHAPE_ND, a1)],
                );
                Ok(p2u(sh))
            } else if i1 == 1 {
                let dm = u2p(p2u(fd_addr(u2p(a0), FD_SIFTAGGJOINSHAPE_DIM))
                    + a1 * struct_size(SZ_SIFTAGGJOINDIM));
                // SAFETY: `dm` points to a writable `SiftAggJoinDim` entry.
                unsafe {
                    ptr::write_bytes(dm.cast::<u8>(), 0, struct_size(SZ_SIFTAGGJOINDIM) as usize)
                };
                fd_set_batch(
                    dm,
                    [
                        (FD_SIFTAGGJOINDIM_REL, a2),
                        (
                            FD_SIFTAGGJOINDIM_RELS,
                            fd_get(u2p(a2), FD_RELOPTINFO_RELIDS),
                        ),
                        (FD_SIFTAGGJOINDIM_MODE, a3),
                        (FD_SIFTAGGJOINDIM_NKEYS, a4),
                    ],
                );
                Ok(0)
            } else if i1 == 2 {
                let dm = u2p(p2u(fd_addr(u2p(a0), FD_SIFTAGGJOINSHAPE_DIM))
                    + a1 * struct_size(SZ_SIFTAGGJOINDIM));
                arr_rw(fd_addr(dm, FD_SIFTAGGJOINDIM_KEY), 8, a2, true, a3);
                arr_rw(fd_addr(dm, FD_SIFTAGGJOINDIM_PROBE), 8, a2, true, a4);
                arr_rw(
                    fd_addr(dm, FD_SIFTAGGJOINDIM_KOPNO),
                    4,
                    a2,
                    true,
                    a5 & 0xFFFF_FFFF,
                );
                arr_rw(fd_addr(dm, FD_SIFTAGGJOINDIM_KCOLL), 4, a2, true, a5 >> 32);
                Ok(0)
            } else {
                let (reads, none_rels, equi_only) =
                    crate::hooks::join_fact_empty_reads(a0, a1, a2, a3, a4)?;
                io.out[1..3].copy_from_slice(&[u64::from(equi_only), none_rels]);
                Ok(u64::from(reads))
            }
        }
        35 => {
            if i1 == 0 {
                let gd = pg_leaf::alloc_zero(16 * struct_size(SZ_SIFTAGGGUARDDIM))?;
                Ok(p2u(gd))
            } else if i1 == 1 {
                let dm = u2p(a0 + a1 * struct_size(SZ_SIFTAGGGUARDDIM));
                // SAFETY: `dm` points to a writable `SiftAggGuardDim` entry.
                unsafe {
                    ptr::write_bytes(dm.cast::<u8>(), 0, struct_size(SZ_SIFTAGGGUARDDIM) as usize)
                };
                fd_set_batch(
                    dm,
                    [
                        (
                            FD_SIFTAGGGUARDDIM_RELS,
                            fd_get(u2p(a2), FD_RELOPTINFO_RELIDS),
                        ),
                        (FD_SIFTAGGGUARDDIM_MODE, a3),
                        (FD_SIFTAGGGUARDDIM_NKEYS, a4),
                    ],
                );
                Ok(0)
            } else if i1 == 2 {
                let dm = u2p(a0 + a1 * struct_size(SZ_SIFTAGGGUARDDIM));
                arr_rw(fd_addr(dm, FD_SIFTAGGGUARDDIM_KEYS), 8, a2, true, a3);
                Ok(0)
            } else {
                let rids = fd_get(u2p(a2), FD_RELOPTINFO_RELIDS);
                if invoke::call!(sift_agg_join_dim_quals_raise, bool_ptr_ptr, a0, rids)? == 0 {
                    return Ok(1);
                }
                let (mut gd, mut ga) = (0u32, 0u32);
                let ok = invoke::call!(
                    sift_agg_join_dim_guards,
                    bool_ptr_ptr_ptr_ptr_int_int_ptr_ptr,
                    a0,
                    a1,
                    rids,
                    a3,
                    a4,
                    a4,
                    p2u((&raw mut gd).cast()),
                    p2u((&raw mut ga).cast())
                )?;
                if ok != 0 {
                    io.out[1..3].copy_from_slice(&[u64::from(gd), u64::from(ga)]);
                }
                Ok(ok)
            }
        }
        36 => {
            let dt = read::var_type(a3);
            let mut r_out = 0.0f64;
            let mut ok_out = false;
            let b = invoke::call!(
                sift_agg_dim_dense_bytes,
                f64_ptr_ptr_u32_int_ptr_u32_u64_ptr_ptr,
                a0,
                a1,
                a5 & 0xFFFF_FFFF,
                a5 >> 32,
                a2,
                dt,
                a4,
                p2u((&raw mut r_out).cast()),
                p2u((&raw mut ok_out).cast())
            )?;
            io.out[1..3].copy_from_slice(&[r_out.to_bits(), u64::from(ok_out)]);
            Ok(b)
        }
        37 => {
            let rows = f64::from_bits(read::relopt_rows(a0));
            let msg =
                format!("a limited lookup table ({rows:.0} rows) passes its share of work_mem\0");
            let p = copy_string(msg.as_ptr().cast_mut().cast())?;
            invoke::call!(
                sift_agg_arm_refused_by,
                void_ptr_u32_ptr,
                p2u(c"single".as_ptr().cast()),
                12,
                p2u(p)
            )?;
            Ok(0)
        }
        38 => invoke::call!(
            sift_agg_dim_path,
            ptr_ptr_ptr_ptr_u32_int_ptr_ptr,
            a0,
            a1,
            a2,
            a5 & 0xFFFF_FFFF,
            a5 >> 32,
            a3,
            a4
        ),
        39 => {
            let g = invoke::call!(
                sift_agg_lookups_guess,
                f64_ptr_ptr_ptr_ptr_int_f64,
                a0,
                a1,
                a3,
                a4,
                i1 as u64,
                io.f[0].to_bits()
            )?;
            invoke::call!(
                sift_agg_join_charge_and_lift,
                f64_ptr_ptr_f64_f64_f64_ptr,
                a1,
                a2,
                g,
                0.0f64.to_bits(),
                io.f[0].to_bits(),
                a5
            )
        }
        40 => {
            pack!(ap, p = [a0, a1, a2, a3].map(u2p), i = [9]);
            let _ = op_d(10, ap)?;
            Ok(0)
        }
        41 => {
            let [pl, jl, lat, pc] = fd_batch(u2p(a0), PLANNER_JOINS_FIELDS);
            io.out[1..4].copy_from_slice(&[pl, jl, lat | (pc << 1)]);
            invoke::call!(sift_agg_plan_base_relids, ptr_ptr_ptr, a0, a1)
        }
        43 => match i1 {
            0 => {
                let ap = pg_leaf::copy_target(u2p(fd_get(u2p(a0), FD_PATH_PATHTARGET)))?;
                Ok(p2u(ap))
            }
            1 => {
                let cp = pg_leaf::ast_copy(u2p(a1))?;
                pg_leaf::add_column(u2p(a0), cp, 0)?;
                Ok(crate::plan::host::client::list_length(
                    u2p(fd_get(u2p(a0), FD_PATHTARGET_EXPRS)).cast(),
                ))
            }
            _ => {
                pg_leaf::cost_target(u2p(a0), u2p(a2))?;
                let ap = pg_leaf::project_path(u2p(a0), u2p(a1), u2p(a3), u2p(a2))?;
                let proj = ap;
                let psafe = fd_get(u2p(a3), FD_PATH_PARALLEL_SAFE) != 0 && {
                    let ps =
                        pg_leaf::parallel_safe(u2p(a0), u2p(fd_get(u2p(a2), FD_PATHTARGET_EXPRS)))?;
                    ps != 0
                };
                fd_set(proj, FD_PATH_PARALLEL_SAFE, u64::from(psafe));
                Ok(p2u(proj))
            }
        },
        44 => {
            if invoke::call!(sift_agg_plan_query_ok, bool_ptr_ptr, a0, a1)? == 0 {
                return Ok(0);
            }
            if i1 > 0 {
                let msg = format!("{i1} tables, the fact table and up to 8 it looks up\0");
                let p = copy_string(msg.as_ptr().cast_mut().cast())?;
                invoke::call!(
                    sift_agg_arm_refused_by,
                    void_ptr_u32_ptr,
                    p2u(c"single".as_ptr().cast()),
                    12,
                    p2u(p)
                )?;
            }
            Ok(1)
        }
        45 | 46 => {
            let sp = ap_host::fd_addr(u2p(a0), FD_AGGPLAN_SPEC);
            let freg = fd_get(u2p(a0), FD_AGGPLAN_FREG);
            if sub == 45 {
                read_fields!(
                    sp,
                    nd = FD_SIFTAGGSPEC_NDERIVE,
                    nf = FD_SIFTAGGSPEC_NFCOLS,
                    nfl = FD_SIFTAGGSPEC_NFILTERS,
                    flt = FD_SIFTAGGSPEC_FILTER,
                    pgx = FD_SIFTAGGSPEC_PGEXPR,
                    jm = FD_SIFTAGGSPEC_JMEMBERS
                );
                let _ = flt;
                read_fields!(
                    u2p(a0),
                    dr = FD_AGGPLAN_DERIVE_RAISES,
                    jlo = FD_AGGPLAN_JEXPR_LAST_ORDER,
                    ju = FD_AGGPLAN_JEXPR_UNORDERED,
                    hr = FD_AGGPLAN_HEAP_ROWS
                );
                let nfr = invoke::call!(sift_freg_count, int_ptr, freg)?;
                let npg = list_length(u2p(pgx).cast());
                let njm = list_length(u2p(jm).cast());
                let values = [nd, dr, nf, nfl, nfr, npg, njm, jlo];
                for base in [0, 4] {
                    fd_set_batch(
                        u2p(a1),
                        core::array::from_fn::<_, 4, _>(|i| {
                            (COMPILE_SNAPSHOT_FIELDS[base + i], values[base + i])
                        }),
                    );
                }
                fd_set_batch(
                    u2p(a1),
                    [
                        (FD_SIFTAGGCOMPILESNAP_JEXPR_UNORDERED, ju),
                        (FD_SIFTAGGCOMPILESNAP_HEAP_ROWS, hr),
                    ],
                );
            } else {
                let [nd, dr, nf, nfl, nfr, npg, njm, jlo] =
                    fd_batch(u2p(a1), COMPILE_SNAPSHOT_FIELDS);
                let [ju, hr] = fd_batch(
                    u2p(a1),
                    [
                        FD_SIFTAGGCOMPILESNAP_JEXPR_UNORDERED,
                        FD_SIFTAGGCOMPILESNAP_HEAP_ROWS,
                    ],
                );
                read_fields!(
                    sp,
                    flt = FD_SIFTAGGSPEC_FILTER,
                    pgx = FD_SIFTAGGSPEC_PGEXPR,
                    jm = FD_SIFTAGGSPEC_JMEMBERS
                );
                let flt2 = pg_leaf::truncate(u2p(flt), nfl as i32 as i64)?;
                invoke::call!(sift_freg_truncate, void_ptr_u32, freg, nfr)?;
                let pgx2 = pg_leaf::truncate(u2p(pgx), npg as i32 as i64)?;
                let jm2 = pg_leaf::truncate(u2p(jm), njm as i32 as i64)?;
                fd_set_batch(
                    sp,
                    [
                        (FD_SIFTAGGSPEC_NDERIVE, nd),
                        (FD_SIFTAGGSPEC_NFCOLS, nf),
                        (FD_SIFTAGGSPEC_NFILTERS, nfl),
                        (FD_SIFTAGGSPEC_FILTER, p2u(flt2)),
                    ],
                );
                fd_set_batch(
                    sp,
                    [
                        (FD_SIFTAGGSPEC_PGEXPR, p2u(pgx2)),
                        (FD_SIFTAGGSPEC_JMEMBERS, p2u(jm2)),
                    ],
                );
                fd_set_batch(
                    u2p(a0),
                    [
                        (FD_AGGPLAN_DERIVE_RAISES, dr),
                        (FD_AGGPLAN_JEXPR_LAST_ORDER, jlo),
                        (FD_AGGPLAN_JEXPR_UNORDERED, ju),
                        (FD_AGGPLAN_HEAP_ROWS, hr),
                    ],
                );
            }
            let ext = fd_get(u2p(a0), FD_AGGPLAN_SPEC_EXT);
            Ok(if ext != 0 {
                ext
            } else {
                fd_get(u2p(a0), FD_AGGPLAN_XSEED)
            })
        }
        47 => {
            let [gc, parse] = fd_batch(
                u2p(a0),
                [FD_PLANNERINFO_PROCESSED_GROUPCLAUSE, FD_PLANNERINFO_PARSE],
            );
            if i1 >= list_length(u2p(gc).cast()) as i64 {
                return Ok(0);
            }
            let sgc = u2p(list_ptr(u2p(gc).cast(), i1));
            let tl = u2p(read::query_target_list(parse));
            let ap = pg_leaf::sort_tle(sgc, tl)?;
            Ok(if ap.is_null() {
                0
            } else {
                fd_get(ap, FD_TARGETENTRY_RESNO)
            })
        }
        48 => {
            read_fields!(
                u2p(a0),
                cl = FD_RESTRICTINFO_IS_CLONE,
                pd = FD_RESTRICTINFO_IS_PUSHED_DOWN,
                or = FD_RESTRICTINFO_OUTER_RELIDS
            );
            let op = if cl != 0 {
                0
            } else {
                invoke::call!(sift_agg_join_key_op, ptr_ptr_ptr, a0, 0)?
            };
            let (va, vb, op_c) = if op != 0 {
                read_fields!(
                    u2p(op),
                    args = FD_OPEXPR_ARGS,
                    opno = FD_OPEXPR_OPNO,
                    coll = FD_OPEXPR_INPUTCOLLID
                );
                let va =
                    crate::plan::bridge::ast_helpers::plain_var_impl(list_ptr(u2p(args).cast(), 0));
                let vb =
                    crate::plan::bridge::ast_helpers::plain_var_impl(list_ptr(u2p(args).cast(), 1));
                (va, vb, opno | (coll << 32))
            } else {
                (0, 0, 0)
            };
            let am = va != 0
                && crate::plan::host::client::bitmap(u2p(or).cast())
                    .member((read::var_no(va) as i64) as i32);
            let bm = vb != 0
                && crate::plan::host::client::bitmap(u2p(or).cast())
                    .member((read::var_no(vb) as i64) as i32);
            io.out[1..4].copy_from_slice(&[va, vb, op_c]);
            Ok(cl
                | (u64::from(op != 0) << 1)
                | (pd << 2)
                | (u64::from(am) << 5)
                | (u64::from(bm) << 6))
        }
        49 => {
            let [ev, pv] = fd_batch(
                u2p(a0),
                [FD_PLACEHOLDERINFO_PH_EVAL_AT, FD_PLACEHOLDERINFO_PH_VAR],
            );
            io.out[1] = ev;
            Ok(pv)
        }
        50 => {
            crate::plan::host::client::list_replace(u2p(a0).cast(), i1, u2p(a1));
            Ok(0)
        }
        _ => Ok(inspect::simple_rel(u2p(a0), a1 as i64)),
    }
}

const PLANNER_JOINS_FIELDS: [u16; 4] = [
    FD_PLANNERINFO_PLACEHOLDER_LIST,
    FD_PLANNERINFO_JOIN_INFO_LIST,
    FD_PLANNERINFO_HASLATERALRTES,
    FD_PLANNERINFO_HASPSEUDOCONSTANTQUALS,
];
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
