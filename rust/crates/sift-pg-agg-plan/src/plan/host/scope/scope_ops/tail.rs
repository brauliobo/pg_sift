#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::read_fields;
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

pub fn scope_catalog(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    match a.u[0] {
        3 if a.i[0] == 1 => {
            let in_u = |i: usize| -> u64 { unsafe { *a.p[2].cast::<u64>().add(i) } };
            let relation_attr = inspect::relation_attr(a.p[0], in_u(2) as i64);
            let ti = pg_leaf::type_layout(relation_attr.ty as u32)?;
            let (attlen, byval, align) = (ti.len, ti.byval != 0, ti.align as u8);
            let n = in_u(1) as usize;
            let mut elem = 0usize;
            if byval {
                elem = n * att_align_nom(attlen as usize, align);
            } else {
                let m = u2p(in_u(0)).cast::<u64>();
                for &d in unsafe { sift_pg_base::guard::opt_slice(m, n) } {
                    let add = if attlen > 0 {
                        attlen as usize
                    } else if attlen == -1 {
                        varlena_len(d as usize as *const u8)
                    } else {
                        unsafe { CStr::from_ptr(d as usize as *const core::ffi::c_char) }
                            .to_bytes()
                            .len()
                            + 1
                    };
                    elem = att_align_nom(elem + add, align);
                }
            }
            a.u[0] = elem as u64;
            Ok(true)
        }
        5 => {
            let p = a.p[0];
            let in_u = |i: usize| -> u64 { unsafe { *a.p[2].cast::<u64>().add(i) } };
            read_fields!(
                p,
                rt = FD_SCOPEPLAN_ROOT,
                fact = FD_SCOPEPLAN_FACT,
                lf = FD_SCOPEPLAN_LEAF,
                ix = FD_SCOPEPLAN_INDEX,
                irel = FD_SCOPEPLAN_IREL,
                rid = FD_SCOPEPLAN_SPEC_RELID,
                it = FD_SCOPEPLAN_SPEC_IS_TABLE,
                bk = FD_SCOPEPLAN_SPEC_BY_KEY
            );
            let ta = if it != 0 && lf != 0 {
                invoke::call!(sift_agg_table_attnos, ptr_ptr_ptr_ptr, rt, lf, fact)?
            } else {
                0
            };
            let f = pg_leaf::alloc_zero(struct_size(SZ_AGGPLAN))?;
            let init_fact = || {
                fd_set_batch(
                    f,
                    [
                        (FD_AGGPLAN_ROOT, rt),
                        (FD_AGGPLAN_REL, fact),
                        (FD_AGGPLAN_OUT, in_u(1)),
                        (FD_AGGPLAN_RELID, rid),
                    ],
                );
                fd_set_batch(f, [(FD_AGGPLAN_INDEX, ix), (FD_AGGPLAN_TAB_ATT, ta)]);
            };
            init_fact();
            let mut ok = invoke::call!(
                sift_agg_compile_fact_source,
                bool_ptr_ptr_ptr,
                p2u(f),
                in_u(0),
                irel
            )? != 0;
            if !ok && bk == 0 {
                let mc = fd_get(p, FD_SCOPEPLAN_SPEC_MEMBER_COL) as i64;
                let relation_attr = inspect::relation_attr(u2p(irel), mc);
                if invoke::call!(sift_agg_unnest_match_type, bool_u32, relation_attr.ty)? != 0 {
                    unsafe {
                        ptr::write_bytes(f.cast::<u8>(), 0, struct_size(SZ_AGGPLAN) as usize)
                    };
                    init_fact();
                    let bound = if ix != 0 {
                        crate::plan::cte::cols_api::plan_index_rs(p2u(f), irel)?;
                        true
                    } else {
                        crate::plan::cte::cols_api::plan_table_rs(p2u(f), rid as u32)?
                    };
                    let ops = fd_get(f, FD_AGGPLAN_OPS);
                    let jb = fd_get(u2p(ops), FD_SIFTSTOREOPS_JSONB);
                    let ur = fd_get(u2p(jb), FD_SIFTJSONBOPS_UNNEST_RUN);
                    if bound
                        && ur != 0
                        && invoke::call!(
                            sift_agg_unnest_exists_seed,
                            bool_ptr_ptr,
                            p2u(f),
                            in_u(0)
                        )? != 0
                    {
                        let ext = fd_get(fd_addr(f, FD_AGGPLAN_SPEC), FD_SIFTAGGSPEC_EXT);
                        let ti = fd_get(u2p(ext), FD_SIFTAGGEXT_TEST_INITS);
                        if ti == 0 {
                            let ge = invoke::call!(sift_agg_group_exprs_of, ptr_ptr, rt)?;
                            ok = invoke::call!(
                                sift_agg_unnest_exists_compile,
                                bool_ptr_ptr_ptr,
                                p2u(f),
                                in_u(0),
                                ge
                            )? != 0;
                        }
                    }
                }
            }
            let fsp = fd_addr(f, FD_AGGPLAN_SPEC);
            if !ok || (ta != 0 && invoke::call!(sift_agg_spec_renames, bool_ptr, p2u(fsp))? == 0) {
                a.u[0] = 0;
                return Ok(true);
            }
            let ssz = struct_size(SZ_SIFTAGGSPEC) as usize;
            fd_set(p, FD_SCOPEPLAN_FACT_TLIST, fd_get(f, FD_AGGPLAN_SCAN_TLIST));
            unsafe {
                ptr::copy_nonoverlapping(
                    fsp.cast::<u8>(),
                    fd_addr(p, FD_SCOPEPLAN_SCAN_TOP).cast::<u8>(),
                    ssz,
                );
                ptr::copy_nonoverlapping(
                    fsp.cast::<u8>(),
                    fd_addr(p, FD_SCOPEPLAN_SCAN_SPEC).cast::<u8>(),
                    ssz,
                );
            }
            if ta != 0 {
                let mut it_flag = true;
                let ma = fd_get(u2p(fact), FD_RELOPTINFO_MAX_ATTR);
                fd_set_batch(
                    fsp,
                    [
                        (FD_SIFTAGGSPEC_NPARTS, 1),
                        (
                            FD_SIFTAGGSPEC_PART_IS_TABLE,
                            p2u((&mut it_flag as *mut bool).cast()),
                        ),
                        (FD_SIFTAGGSPEC_PART_NCOLS, ma),
                        (FD_SIFTAGGSPEC_PART_ATTNO, ta),
                    ],
                );
                let src_sp = u2p(invoke::call!(
                    sift_agg_spec_of_source,
                    ptr_ptr_int,
                    p2u(fsp),
                    0
                )?);
                unsafe {
                    ptr::copy_nonoverlapping(
                        src_sp.cast::<u8>(),
                        fd_addr(p, FD_SCOPEPLAN_SCAN_SPEC).cast::<u8>(),
                        ssz,
                    )
                };
                fd_set(fd_addr(p, FD_SCOPEPLAN_SCAN_SPEC), FD_SIFTAGGSPEC_NPARTS, 0);
            }
            a.u[0] = 1;
            Ok(true)
        }
        6 if a.i[0] == 0 => {
            let mut ar = a.p[0];
            if a.u[2] != 0 {
                ar = pg_leaf::ast_copy(ar)?;
                fd_set(ar, FD_AGGREF_AGGFILTER, 0);
            }
            let mut k: u32 = 0;
            a.u[0] = invoke::call!(
                sift_agg_agg_kind,
                bool_ptr_ptr,
                p2u(ar),
                p2u((&mut k as *mut u32).cast())
            )?;
            a.u[1] = u64::from(k);
            Ok(true)
        }
        _ => Ok(false),
    }
}
