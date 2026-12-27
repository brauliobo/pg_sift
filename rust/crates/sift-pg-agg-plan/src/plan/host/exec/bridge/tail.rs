#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::{read_fields, scalar_array};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

pub fn handle_part(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let k = a.u[1];
    match k {
        9 => {
            let s = a.p[0];
            let es = a.p[1];
            let m = u2p(fd_get(s, FD_SIFTAGGSPEC_MARKER));
            if m.is_null() || (fd_get(m, FD_SIFTAGGMARKER_ORD) as i64) < 0 || (a.i[0] & 1) != 0 {
                return Ok(true);
            }
            let relid = fd_get(s, FD_SIFTAGGSPEC_RELID);
            let ix = u2p(invoke::call!(index_open, ptr_u32_u32, relid, 1)?);
            let indrelid = fd_get(
                u2p(fd_get(ix, FD_RELATIONDATA_RD_INDEX)),
                FD_FORMDATA_PG_INDEX_INDRELID,
            );
            let hp = u2p(invoke::call!(table_open, ptr_u32_u32, indrelid, 1)?);
            read_fields!(
                m,
                ord = FD_SIFTAGGMARKER_ORD,
                mcol = FD_SIFTAGGMARKER_MEMBER_COL,
                mks = FD_SIFTAGGMARKER_KEYS
            );
            let relation_attr = inspect::relation_attr(ix, mcol as i64);
            let (at_ty, at_tm, at_coll) = (
                relation_attr.ty,
                relation_attr.typmod,
                relation_attr.collation,
            );
            let [kty, kval] = fd_batch(u2p(mks), [FD_CONST_CONSTTYPE, FD_CONST_CONSTVALUE]);
            let (ks, nk) = if kty != 1016 {
                let p = pg_leaf::alloc(8)?;
                unsafe { *p.cast::<u64>() = kval };
                (p, 1i64)
            } else {
                let da = pg_leaf::array_info(kval)?;
                let dc = pg_leaf::array_values(da.array, 20, 8, 1, i64::from(b'd'))?;
                (dc.values, dc.count)
            };
            let ops = u2p(invoke::call!(
                sift_store_ops_require,
                ptr_u32_bool,
                relid,
                0
            )?);
            let sc = u2p(fd_get(ops, FD_SIFTSTOREOPS_SCOPE));
            let [snap, qcx] = fd_batch(es, [FD_ESTATE_ES_SNAPSHOT, FD_ESTATE_ES_QUERY_CXT]);
            let mut mm = SiftScopeMembers {
                n: 0,
                member: ptr::null_mut(),
                nkeys: ptr::null_mut(),
            };
            invoke::void_ptr_ptr_int_ptr_u32_ptr_int_u32_ptr_int_ptr_bool_ptr_ptr(
                u2p(fd_get(sc, FD_SIFTSCOPEOPS_KEY_MEMBERS)),
                p2u(hp),
                p2u(ix),
                ord,
                snap,
                20,
                p2u(ks),
                nk as u64,
                at_ty,
                0,
                0,
                qcx,
                0,
                p2u((&mut mm as *mut SiftScopeMembers).cast()),
                p2u(fd_addr(m, FD_SIFTAGGMARKER_ROUTER)),
            )?;
            let g0 = crate::plan::host::snapshot::planner_settings();
            let wm = g0.work_mem;
            let nd = (mm.n as usize) * 12;
            let chk = if mm.n > 0 && mm.member.is_null() {
                nd.max((wm as usize) * 1024 + 1)
            } else {
                nd
            };
            if chk > (wm as usize) * 1024 {
                crate::plan::host::inlines::sift_budget_check(
                    chk as u64,
                    wm,
                    c"the members of the scope keys".as_ptr(),
                    c"work_mem".as_ptr(),
                    ptr::null(),
                )?;
            }
            fd_set(m, FD_SIFTAGGMARKER_MEMBERS, u64::from(mm.n));
            let tc = pg_leaf::type_cache(at_ty, 1)?;
            let eq = tc.eq;
            let oc = pg_leaf::operator_info(eq)?;
            let idx_var = sift_pg_sys::pg_layout().index_var as u32 as u64;
            let vr = pg_leaf::make_var(idx_var, mcol as i64, at_ty, at_tm as i64, at_coll, 0)?;
            let ti = pg_leaf::type_layout(at_ty as u32)?;
            let ca = pg_leaf::construct_array(
                mm.member.cast(),
                core::ptr::null_mut(),
                at_ty,
                (ti.byval & 1) | ((ti.align & 0xFF) << 8),
                i64::from(mm.n),
                ti.len,
            )?;
            let arr_ty = invoke::call!(get_array_type, u32_u32, at_ty)?;
            let cn = pg_leaf::make_const(arr_ty, -1, 0, -1, p2u(ca), 0, 0)?;
            let sa = scalar_array(vr, cn, eq, oc.function, at_coll)?;
            fd_set(m, FD_SIFTAGGMARKER_QUAL, p2u(sa));
            let iq = pg_leaf::append(u2p(fd_get(s, FD_SIFTAGGSPEC_INDEXQUAL)), sa)?;
            fd_set(s, FD_SIFTAGGSPEC_INDEXQUAL, p2u(iq));
            let rtr = fd_get(m, FD_SIFTAGGMARKER_ROUTER);
            if rtr != 0 {
                let (mut kp, mut tt) = (0i64, 0i64);
                invoke::void_ptr_ptr_ptr(
                    u2p(fd_get(sc, FD_SIFTSCOPEOPS_ROUTER_COUNTS)),
                    rtr,
                    p2u((&mut kp as *mut i64).cast()),
                    p2u((&mut tt as *mut i64).cast()),
                )?;
                fd_set(m, FD_SIFTAGGMARKER_UNITS_SKIPPED, (tt - kp) as u64);
            }
            invoke::call!(table_close, void_ptr_u32, p2u(hp), 0)?;
            invoke::call!(index_close, void_ptr_u32, p2u(ix), 0)?;
        }
        10 => {
            let ar = a.p[0];
            fd_set(ar, FD_SIFTAGGFUSEARM_KEY_SET_N, a.i[0] as u64);
            let sp = fd_addr(ar, FD_SIFTAGGFUSEARM_KEY_SET_SPAN).cast::<[i64; 2]>();
            for i in 0..a.i[0] as usize {
                let lo = unsafe { *a.p[1].cast::<i64>().add(i) };
                let hi = unsafe { *a.p[2].cast::<i64>().add(i) };
                unsafe { *sp.add(i) = [lo, hi] };
            }
        }
        11 => {
            const CAP: usize = 128; // SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS
            let mut att = [0i32; CAP];
            let mut key = [0i32; CAP];
            let mut xd = [ptr::null::<c_void>(); CAP];
            let mut dm = [ptr::null::<c_void>(); CAP];
            let mut ps = [SiftStarPush {
                kind: 0,
                keys: ptr::null(),
                rows: ptr::null(),
                nkeys: 0,
                lo: 0,
                hi: 0,
                nranges: 0,
                ranges: ptr::null_mut(),
                empty: false,
            }; CAP];
            let np = invoke::call!(
                sift_agg_star_attr_pushes,
                int_ptr_ptr_ptr_ptr_ptr_ptr,
                p2u(a.p[0]),
                p2u(att.as_mut_ptr().cast()),
                p2u(xd.as_mut_ptr().cast()),
                p2u(dm.as_mut_ptr().cast()),
                p2u(key.as_mut_ptr().cast()),
                p2u(ps.as_mut_ptr().cast())
            )? as usize;
            let nk = a.i[0] as usize;
            let ix = a.p[1];
            let sk_sz = struct_size(SZ_SCANKEYDATA) as usize;
            let out = pg_leaf::alloc(((nk + 3 * np).max(1) * sk_sz) as u64)?;
            if nk > 0 {
                unsafe {
                    ptr::copy_nonoverlapping(a.p[2].cast::<u8>(), out.cast::<u8>(), nk * sk_sz)
                };
            }
            let mut no = nk;
            let mut fl = ptr::null_mut::<c_void>();
            read_fields!(
                ix,
                rix = FD_RELATIONDATA_RD_INDEX,
                opfs = FD_RELATIONDATA_RD_OPFAMILY,
                colls = FD_RELATIONDATA_RD_INDCOLLATION
            );
            let indnatts = fd_get(u2p(rix), FD_FORMDATA_PG_INDEX_INDNATTS) as i64;
            for i in 0..np {
                let ki = key[i] as u64;
                let at = arr_rw(
                    fd_addr(xd[i].cast_mut(), FD_SIFTAGGXDIM_FATT),
                    2,
                    ki,
                    false,
                    1,
                ) as i64;
                let ty = arr_rw(
                    fd_addr(xd[i].cast_mut(), FD_SIFTAGGXDIM_FTYPE),
                    4,
                    ki,
                    false,
                    0,
                );
                let ii = arr_rw(
                    fd_addr(dm[i].cast_mut(), FD_SIFTSTARDIM_SHAPE_KCLS),
                    4,
                    ki,
                    false,
                    0,
                ) == 0;
                let fm = if at >= 1 && at <= indnatts {
                    arr_rw(u2p(opfs), 4, (at - 1) as u64, false, 0)
                } else {
                    0
                };
                let opf_mem = |st: i64| -> Result<u64, SiftError> {
                    if fm == 0 {
                        return Ok(0);
                    }
                    let oa = pg_leaf::family_member(fm, ty, ty, st)?;
                    Ok(oa)
                };
                let (eq, ge, le) = (opf_mem(3)?, opf_mem(4)?, opf_mem(2)?);
                let bd = ii && ps[i].kind != 0 && ge != 0 && le != 0;
                let in_ok = ps[i].kind == 1 && (!ii || u64::from(ps[i].nkeys) <= a.u[2]) && eq != 0;
                if !bd && !in_ok {
                    continue;
                }
                let coll = arr_rw(u2p(colls), 4, (at - 1) as u64, false, 0);
                let opcode = |opno: u64| -> Result<u64, SiftError> {
                    let oa = pg_leaf::operator_info(opno)?;
                    Ok(oa.function)
                };
                if bd {
                    for (strategy, operator, value) in [(4, ge, ps[i].lo), (2, le, ps[i].hi)] {
                        invoke::call!(
                            ScanKeyEntryInitialize,
                            void_ptr_int_i16_u16_u32_u32_u32_u64,
                            p2u(out) + (no * sk_sz) as u64,
                            0,
                            at as u64,
                            strategy,
                            ty,
                            coll,
                            opcode(operator)?,
                            int_key_datum(ty as u32, value)
                        )?;
                        no += 1;
                    }
                }
                if in_ok {
                    let nks = ps[i].nkeys as usize;
                    let vl = pg_leaf::alloc((nks.max(1) * 8) as u64)?.cast::<u64>();
                    let nat = if !ii {
                        crate::plan::node::datum::type_native(ty as u32)?
                    } else {
                        false
                    };
                    let arena = if !ii {
                        fd_get(dm[i], FD_SIFTSTARDIM_ARENA)
                    } else {
                        0
                    };
                    let column = |field| {
                        if ii {
                            ptr::null()
                        } else {
                            u2p(arr_rw(fd_addr(dm[i].cast_mut(), field), 8, ki, false, 0))
                                .cast_const()
                        }
                    };
                    let col_arr = column(FD_SIFTSTARDIM_COL).cast::<u64>();
                    let len_arr = column(FD_SIFTSTARDIM_LEN).cast::<u32>();
                    for j in 0..nks {
                        let d = if ii {
                            int_key_datum(ty as u32, unsafe { *ps[i].keys.add(j) })
                        } else {
                            let row = unsafe { *ps[i].rows.add(j) } as usize;
                            let ptr_j = arena + unsafe { *col_arr.add(row) };
                            if nat {
                                invoke::call!(
                                    cstring_to_text_with_len,
                                    ptr_ptr_int,
                                    ptr_j,
                                    u64::from(unsafe { *len_arr.add(row) })
                                )?
                            } else {
                                ptr_j
                            }
                        };
                        unsafe { *vl.add(j) = d };
                    }
                    let ti = pg_leaf::type_layout(ty as u32)?;
                    let ca = pg_leaf::construct_array(
                        vl.cast(),
                        core::ptr::null_mut(),
                        ty,
                        (ti.byval & 1) | ((ti.align & 0xFF) << 8),
                        nks as i64,
                        ti.len,
                    )?;
                    // SK_SEARCHARRAY == 0x0020
                    invoke::call!(
                        ScanKeyEntryInitialize,
                        void_ptr_int_i16_u16_u32_u32_u32_u64,
                        p2u(out) + (no * sk_sz) as u64,
                        0x0020,
                        at as u64,
                        3,
                        ty,
                        coll,
                        opcode(eq)?,
                        p2u(ca)
                    )?;
                    no += 1;
                }
                fl = pg_leaf::bms_add_member(fl, i64::from(att[i]))?;
            }
            unsafe { *a.p[3].cast::<c_int>() = no as c_int };
            let nfl = crate::plan::host::client::bitmap(fl).count();
            invoke::call!(
                sift_agg_star_set_key_filters,
                void_ptr_u32,
                p2u(a.p[0]),
                nfl
            )?;
            a.p[0] = out;
        }
        12 => {
            let sc = u2p(fd_get(a.p[0], FD_SCOPEPLAN_SCOPE));
            match a.u[2] {
                0 => {
                    a.u[0] =
                        invoke::bool_ptr(u2p(fd_get(sc, FD_SIFTSCOPEOPS_READABLE)), p2u(a.p[1]))?
                }
                1 => {
                    let dr = fd_get(sc, FD_SIFTSCOPEOPS_DERIVED_READINESS);
                    let snap = invoke::call!(GetActiveSnapshot, ptr)?;
                    a.u[0] = if dr != 0 {
                        invoke::u32_ptr_ptr_ptr(u2p(dr), p2u(a.p[1]), p2u(a.p[2]), snap)?
                    } else {
                        invoke::u32_ptr_ptr(
                            u2p(fd_get(sc, FD_SIFTSCOPEOPS_READINESS)),
                            p2u(a.p[1]),
                            snap,
                        )?
                    };
                }
                2 => {
                    a.i[0] = invoke::int_ptr(u2p(fd_get(sc, FD_SIFTSCOPEOPS_NSCOPES)), p2u(a.p[1]))?
                        as i64
                }
                _ => {
                    a.u[0] = u64::from(fd_get(sc, FD_SIFTSCOPEOPS_DERIVED_LAYOUT) != 0)
                        | (u64::from(fd_get(sc, FD_SIFTSCOPEOPS_DERIVED_READINESS) != 0) << 1)
                }
            }
        }
        13 => {
            let ops = a.p[0];
            match a.u[2] {
                0 => {
                    let rp = if !ops.is_null() {
                        fd_get(ops, FD_SIFTSTOREOPS_RANGE_PRUNE)
                    } else {
                        0
                    };
                    a.d[0] = if rp != 0 {
                        f64::from_bits(invoke::f64_u32_ptr(u2p(rp), a.u[3], p2u(a.p[1]))?)
                    } else {
                        1.0
                    };
                }
                1 => {
                    let pa = if !ops.is_null() {
                        fd_get(ops, FD_SIFTSTOREOPS_PREAGG)
                    } else {
                        0
                    };
                    let ans = fd_get(u2p(pa), FD_SIFTPREAGGOPS_ANSWERED);
                    let jb = if !ops.is_null() {
                        fd_get(ops, FD_SIFTSTOREOPS_JSONB)
                    } else {
                        0
                    };
                    let utl = fd_get(u2p(jb), FD_SIFTJSONBOPS_UNNEST_TWO_LEVEL);
                    a.u[0] = if ans != 0 {
                        1 | (u64::from(utl != 0) << 1)
                    } else {
                        0
                    };
                }
                2 => {
                    let pa = u2p(fd_get(ops, FD_SIFTSTOREOPS_PREAGG));
                    a.d[0] = f64::from_bits(invoke::f64_u32_bool_ptr_ptr(
                        u2p(fd_get(pa, FD_SIFTPREAGGOPS_ANSWERED)),
                        a.u[3],
                        0,
                        p2u(a.p[1]),
                        p2u(a.p[2]),
                    )?);
                }
                _ => {
                    let jb = if !ops.is_null() {
                        fd_get(ops, FD_SIFTSTOREOPS_JSONB)
                    } else {
                        0
                    };
                    a.u[0] = if jb != 0 {
                        read_fields!(
                            u2p(jb),
                            pc = FD_SIFTJSONBOPS_PATH_CASTS,
                            ic = FD_SIFTJSONBOPS_INT_CASTS,
                            ev = FD_SIFTJSONBOPS_EXACT_VALUES
                        );
                        u64::from(pc != 0) | (u64::from(ic != 0) << 1) | (u64::from(ev != 0) << 2)
                    } else {
                        0
                    };
                }
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
