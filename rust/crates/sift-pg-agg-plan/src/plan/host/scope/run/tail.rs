use crate::plan::cte::cols_api;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::scope::run::*;
use crate::plan::host::{inspect, invoke, pg};
use core::ffi::c_void;
use sift_pg_base::guard;
pub fn scope_catalog(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    match a.u[0] {
        3 if a.i[0] == 1 => {
            let in_u = |i: usize| -> u64 { unsafe { *a.p[2].cast::<u64>().add(i) } };
            let relation_attr = inspect::relation_attr(a.p[0], in_u(2) as i64);
            let ti = pg::type_layout(relation_attr.ty as u32)?;
            let (attlen, byval, align) = (ti.len, ti.byval != 0, ti.align as u8);
            let n = in_u(1) as usize;
            let mut elem = 0usize;
            if byval {
                elem = n * att_align_nom(attlen as usize, align);
            } else {
                let m = u2p(in_u(0)).cast::<*mut c_void>();
                for &d in unsafe { guard::opt_slice(m, n) } {
                    let add = if attlen > 0 {
                        attlen as usize
                    } else if attlen == -1 {
                        varlena_len(d.cast())
                    } else {
                        unsafe { CStr::from_ptr(d.cast::<core::ffi::c_char>()) }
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
            let in_u =
                |i: usize| -> *mut c_void { unsafe { *a.p[2].cast::<*mut c_void>().add(i) } };
            let rt = fd_ptr(p, FD_SCOPEPLAN_ROOT);
            let fact = fd_ptr(p, FD_SCOPEPLAN_FACT);
            let lf = fd_ptr(p, FD_SCOPEPLAN_LEAF);
            let ix = fd_ptr(p, FD_SCOPEPLAN_INDEX);
            let irel = fd_ptr(p, FD_SCOPEPLAN_IREL);
            let rid = fd_get(p, FD_SCOPEPLAN_SPEC_RELID);
            let it = fd_get(p, FD_SCOPEPLAN_SPEC_IS_TABLE);
            let bk = fd_get(p, FD_SCOPEPLAN_SPEC_BY_KEY);
            let ta = if it != 0 && !lf.is_null() {
                invoke::ptr_ptr_ptr_ptr(sift_agg_table_attnos as *mut c_void, rt, lf, fact)?
            } else {
                core::ptr::null_mut::<c_void>()
            };
            let f = pg::alloc_zero(struct_size(SZ_AGGPLAN))?;
            let init_fact = || {
                fd_set_ptr(f, FD_AGGPLAN_ROOT, rt);
                fd_set_ptr(f, FD_AGGPLAN_REL, fact);
                fd_set_ptr(f, FD_AGGPLAN_OUT, in_u(1));
                fd_set(f, FD_AGGPLAN_RELID, rid);
                fd_set_ptr(f, FD_AGGPLAN_INDEX, ix);
                fd_set_ptr(f, FD_AGGPLAN_TAB_ATT, ta);
            };
            init_fact();
            let mut ok = invoke::bool_ptr_ptr_ptr(
                sift_agg_compile_fact_source as *mut c_void,
                f,
                in_u(0),
                irel,
            )? != 0;
            if !ok && bk == 0 {
                let mc = fd_get(p, FD_SCOPEPLAN_SPEC_MEMBER_COL) as i64;
                let relation_attr = inspect::relation_attr(irel, mc);
                if invoke::bool_u32(sift_agg_unnest_match_type as *mut c_void, relation_attr.ty)?
                    != 0
                {
                    unsafe {
                        ptr::write_bytes(f.cast::<u8>(), 0, struct_size(SZ_AGGPLAN) as usize)
                    };
                    init_fact();
                    let bound = if !ix.is_null() {
                        cols_api::plan_index_rs(f, irel)?;
                        true
                    } else {
                        cols_api::plan_table_rs(f, rid as u32)?
                    };
                    let ops = fd_ptr(f, FD_AGGPLAN_OPS);
                    let jb = fd_ptr(ops, FD_SIFTSTOREOPS_JSONB);
                    let ur = fd_get(jb, FD_SIFTJSONBOPS_UNNEST_RUN);
                    if bound
                        && ur != 0
                        && invoke::bool_ptr_ptr(
                            sift_agg_unnest_exists_seed as *mut c_void,
                            f,
                            in_u(0),
                        )? != 0
                    {
                        let ext = fd_ptr(fd_addr(f, FD_AGGPLAN_SPEC), FD_SIFTAGGSPEC_EXT);
                        let ti = fd_get(ext, FD_SIFTAGGEXT_TEST_INITS);
                        if ti == 0 {
                            let ge = invoke::ptr_ptr(sift_agg_group_exprs_of as *mut c_void, rt)?;
                            ok = invoke::bool_ptr_ptr_ptr(
                                sift_agg_unnest_exists_compile as *mut c_void,
                                f,
                                in_u(0),
                                ge,
                            )? != 0;
                        }
                    }
                }
            }
            let fsp = fd_addr(f, FD_AGGPLAN_SPEC);
            if !ok
                || (!ta.is_null()
                    && invoke::bool_ptr(sift_agg_spec_renames as *mut c_void, fsp)? == 0)
            {
                a.u[0] = 0;
                return Ok(true);
            }
            let ssz = struct_size(SZ_SIFTAGGSPEC) as usize;
            fd_set_ptr(p, FD_SCOPEPLAN_FACT_TLIST, fd_ptr(f, FD_AGGPLAN_SCAN_TLIST));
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
            if !ta.is_null() {
                let mut it_flag = true;
                let ma = fd_get(fact, FD_RELOPTINFO_MAX_ATTR);
                fd_set(fsp, FD_SIFTAGGSPEC_NPARTS, 1);
                fd_set_ptr(
                    fsp,
                    FD_SIFTAGGSPEC_PART_IS_TABLE,
                    (&raw mut it_flag).cast::<c_void>(),
                );
                fd_set(fsp, FD_SIFTAGGSPEC_PART_NCOLS, ma);
                fd_set_ptr(fsp, FD_SIFTAGGSPEC_PART_ATTNO, ta);
                let src_sp = invoke::ptr_ptr_int(sift_agg_spec_of_source as *mut c_void, fsp, 0)?;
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
                ar = pg::ast_copy(ar)?;
                fd_set(ar, FD_AGGREF_AGGFILTER, 0);
            }
            let mut k: u32 = 0;
            a.u[0] =
                invoke::bool_ptr_ptr(sift_agg_agg_kind as *mut c_void, ar, (&raw mut k).cast())?;
            a.u[1] = u64::from(k);
            Ok(true)
        }
        _ => Ok(false),
    }
}
