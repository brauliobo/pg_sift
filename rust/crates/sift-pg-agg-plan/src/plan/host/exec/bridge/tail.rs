use super::*;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer};
use crate::plan::host::inlines::scalar_array;
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, invoke, pg};
use crate::plan::node::datum;
use sift_pg_base::pg::pg_try_call;
pub fn bind_marker(
    spec: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
    flags: i64,
) -> Result<(), SiftError> {
    let s = spec;
    let es = estate;
    let m = field_pointer(s, FD_SIFTAGGSPEC_MARKER);
    if m.is_null() || (fd_get(m, FD_SIFTAGGMARKER_ORD) as i64) < 0 || (flags & 1) != 0 {
        return Ok(());
    }
    let relid = fd_get(s, FD_SIFTAGGSPEC_RELID);
    let ix = unsafe { pg_try_call(|| (index_open(relid as u32, 1)).cast::<sift_abi::PgNode>()) }?;
    let indrelid = fd_get(
        field_pointer(ix, FD_RELATIONDATA_RD_INDEX),
        FD_FORMDATA_PG_INDEX_INDRELID,
    );
    let hp =
        unsafe { pg_try_call(|| (table_open(indrelid as u32, 1)).cast::<sift_abi::PgNode>()) }?;
    let ord = fd_get(m, FD_SIFTAGGMARKER_ORD);
    let mcol = fd_get(m, FD_SIFTAGGMARKER_MEMBER_COL);
    let mks = fd_ptr(m, FD_SIFTAGGMARKER_KEYS);
    let relation_attr = inspect::relation_attr(ix, mcol as i64);
    let (at_ty, at_tm, at_coll) = (
        relation_attr.ty,
        relation_attr.typmod,
        relation_attr.collation,
    );
    let kty = fd_get(mks, FD_CONST_CONSTTYPE);
    let kval = fd_get(mks, FD_CONST_CONSTVALUE);
    let (ks, nk) = if kty != 1016 {
        let p = pg::alloc(8)?;
        unsafe { ptr::write_unaligned(p.cast::<u64>(), kval) };
        (p, 1i64)
    } else {
        let da = pg::array_info(kval)?;
        let dc = pg::array_values(da.array, 20, 8, 1, i64::from(b'd'))?;
        (dc.values, dc.count)
    };
    let ops = unsafe {
        pg_try_call(|| (sift_store_ops_require((relid) as u32, false)).cast::<sift_abi::PgNode>())
    }?;
    let sc = field_pointer(ops, FD_SIFTSTOREOPS_SCOPE);
    let snap = fd_ptr(es.cast(), FD_ESTATE_ES_SNAPSHOT);
    let qcx = fd_ptr(es.cast(), FD_ESTATE_ES_QUERY_CXT);
    let mut mm = SiftScopeMembers {
        n: 0,
        member: ptr::null_mut(),
        nkeys: ptr::null_mut(),
    };
    invoke::void_ptr_ptr_int_ptr_u32_ptr_int_u32_ptr_int_ptr_bool_ptr_ptr(
        field_pointer(sc, FD_SIFTSCOPEOPS_KEY_MEMBERS),
        hp,
        ix,
        ord,
        snap,
        20,
        ks,
        nk as u64,
        at_ty,
        core::ptr::null_mut(),
        0,
        qcx,
        0,
        (&raw mut mm).cast(),
        fd_addr(m, FD_SIFTAGGMARKER_ROUTER),
    )?;
    let g0 = snapshot::planner_settings();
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
    let tc = pg::type_cache(at_ty, 1)?;
    let eq = tc.eq;
    let oc = pg::operator_info(eq)?;
    let idx_var = sift_pg_sys::pg_layout().index_var as u32 as u64;
    let vr = pg::make_var(idx_var, mcol as i64, at_ty, at_tm as i64, at_coll, 0)?;
    let ti = pg::type_layout(at_ty as u32)?;
    let ca = pg::construct_array(
        mm.member.cast(),
        core::ptr::null_mut(),
        at_ty,
        (ti.byval & 1) | ((ti.align & 0xFF) << 8),
        i64::from(mm.n),
        ti.len,
    )?;
    let arr_ty = unsafe { pg_try_call(|| (get_array_type((at_ty) as u32)) as u64) }?;
    let cn = pg::make_const(arr_ty, -1, 0, -1, (ca) as usize as u64, 0, 0)?;
    let sa = scalar_array(vr, cn, eq, oc.function, at_coll)?;
    fd_set_ptr(m, FD_SIFTAGGMARKER_QUAL, sa);
    let iq = pg::append(field_pointer(s, FD_SIFTAGGSPEC_INDEXQUAL), sa)?;
    fd_set_ptr(s, FD_SIFTAGGSPEC_INDEXQUAL, iq);
    let rtr = fd_ptr(m, FD_SIFTAGGMARKER_ROUTER);
    if !rtr.is_null() {
        let (mut kp, mut tt) = (0i64, 0i64);
        invoke::void_ptr_ptr_ptr(
            field_pointer(sc, FD_SIFTSCOPEOPS_ROUTER_COUNTS),
            rtr,
            (&raw mut kp).cast(),
            (&raw mut tt).cast(),
        )?;
        fd_set(m, FD_SIFTAGGMARKER_UNITS_SKIPPED, (tt - kp) as u64);
    }
    unsafe {
        pg_try_call(|| {
            table_close(hp.cast(), 0);
        })
    }?;
    unsafe {
        pg_try_call(|| {
            index_close(ix.cast(), 0);
        })
    }?;
    Ok(())
}
pub fn set_key_spans(
    arm: *mut sift_abi::PgNode,
    lower: *mut sift_abi::PgNode,
    upper: *mut sift_abi::PgNode,
    count: i64,
) -> Result<(), SiftError> {
    unsafe {
        let ar = arm;
        fd_set(ar, FD_SIFTAGGFUSEARM_KEY_SET_N, count as u64);
        let sp = fd_addr(ar, FD_SIFTAGGFUSEARM_KEY_SET_SPAN).cast::<[i64; 2]>();
        for i in 0..count as usize {
            let (lo, hi) = (
                ptr::read_unaligned(lower.cast::<i64>().add(i)),
                ptr::read_unaligned(upper.cast::<i64>().add(i)),
            );
            *sp.add(i) = [lo, hi];
        }
        Ok(())
    }
}
pub fn star_keys(
    state: *mut sift_abi::PgNode,
    index: *mut sift_abi::PgNode,
    keys: *mut sift_abi::PgNode,
    count: *mut sift_abi::PgNode,
    limit: u64,
    key_count: i64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    const CAP: usize = 128; // SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS
    let mut att = [0i32; CAP];
    let mut key = [0i32; CAP];
    let mut xd = [ptr::null::<sift_abi::PgNode>(); CAP];
    let mut dm = [ptr::null::<sift_abi::PgNode>(); CAP];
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
    let np = unsafe {
        pg_try_call(|| {
            (sift_agg_star_attr_pushes(
                state.cast(),
                att.as_mut_ptr().cast(),
                xd.as_mut_ptr().cast(),
                dm.as_mut_ptr().cast(),
                key.as_mut_ptr().cast(),
                ps.as_mut_ptr().cast(),
            )) as i64 as u64
        })
    }? as usize;
    let nk = key_count as usize;
    let ix = index;
    let sk_sz = struct_size(SZ_SCANKEYDATA) as usize;
    let out = pg::alloc(((nk + 3 * np).max(1) * sk_sz) as u64)?;
    if nk > 0 {
        unsafe { sift_pg_base::guard::copy_opt(keys.cast::<u8>(), out.cast::<u8>(), nk * sk_sz) };
    }
    let mut no = nk;
    let mut fl = ptr::null_mut::<sift_abi::PgNode>();
    let rix = fd_ptr(ix, FD_RELATIONDATA_RD_INDEX);
    let opfs = fd_ptr(ix, FD_RELATIONDATA_RD_OPFAMILY);
    let colls = fd_ptr(ix, FD_RELATIONDATA_RD_INDCOLLATION);
    let indnatts = fd_get(rix, FD_FORMDATA_PG_INDEX_INDNATTS) as i64;
    for i in 0..np {
        let ki = key[i] as u64;
        let at = arr_rw(
            fd_addr(xd[i].cast_mut().cast(), FD_SIFTAGGXDIM_FATT),
            4,
            ki,
            false,
            1,
        ) as i64;
        let ty = arr_rw(
            fd_addr(xd[i].cast_mut().cast(), FD_SIFTAGGXDIM_FTYPE),
            4,
            ki,
            false,
            0,
        );
        let ii = arr_rw(
            fd_addr(dm[i].cast_mut().cast(), FD_SIFTSTARDIM_SHAPE_KCLS),
            4,
            ki,
            false,
            0,
        ) == 0;
        let fm = if at >= 1 && at <= indnatts {
            arr_rw(opfs, 4, (at - 1) as u64, false, 0)
        } else {
            0
        };
        let opf_mem = |st: i64| -> Result<u64, SiftError> {
            if fm == 0 {
                return Ok(0);
            }
            pg::family_member(fm, ty, ty, st)
        };
        let (eq, ge, le) = (opf_mem(3)?, opf_mem(4)?, opf_mem(2)?);
        let bd = ii && ps[i].kind != 0 && ge != 0 && le != 0;
        let in_ok = ps[i].kind == 1 && (!ii || u64::from(ps[i].nkeys) <= limit) && eq != 0;
        if !bd && !in_ok {
            continue;
        }
        let coll = arr_rw(colls, 4, (at - 1) as u64, false, 0);
        let opcode = |opno: u64| -> Result<u64, SiftError> {
            let oa = pg::operator_info(opno)?;
            Ok(oa.function)
        };
        if bd {
            for (strategy, operator, value) in [(4, ge, ps[i].lo), (2, le, ps[i].hi)] {
                let op_code = opcode(operator)? as u32;
                unsafe {
                    pg_try_call(|| {
                        ScanKeyEntryInitialize(
                            ((p2u(out) + (no * sk_sz) as u64) as usize as *mut sift_abi::PgNode)
                                .cast(),
                            0,
                            at as i16,
                            strategy as u16,
                            ty as u32,
                            coll as u32,
                            op_code,
                            int_key_datum(ty as u32, value),
                        );
                    })
                }?;
                no += 1;
            }
        }
        if in_ok {
            let nks = ps[i].nkeys as usize;
            let vl = pg::alloc((nks.max(1) * 8) as u64)?.cast::<u64>();
            let nat = if !ii {
                datum::type_native(ty as u32)?
            } else {
                false
            };
            let arena = if !ii {
                fd_get(dm[i].cast(), FD_SIFTSTARDIM_ARENA)
            } else {
                0
            };
            let column = |field| {
                if ii {
                    ptr::null()
                } else {
                    u2p(arr_rw(
                        fd_addr(dm[i].cast_mut().cast(), field),
                        8,
                        ki,
                        false,
                        0,
                    ))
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
                        (unsafe {
                            pg_try_call(|| {
                                (cstring_to_text_with_len(
                                    (ptr_j as usize as *mut sift_abi::PgNode).cast(),
                                    (u64::from(*len_arr.add(row))) as i32,
                                ))
                                .cast::<sift_abi::PgNode>()
                            })
                        }?) as usize as u64
                    } else {
                        ptr_j
                    }
                };
                unsafe { *vl.add(j) = d as usize as u64 };
            }
            let ti = pg::type_layout(ty as u32)?;
            let ca = pg::construct_array(
                vl.cast(),
                core::ptr::null_mut(),
                ty,
                (ti.byval & 1) | ((ti.align & 0xFF) << 8),
                nks as i64,
                ti.len,
            )?;
            let op_code = opcode(eq)? as u32;
            unsafe {
                pg_try_call(|| {
                    ScanKeyEntryInitialize(
                        ((p2u(out) + (no * sk_sz) as u64) as usize as *mut sift_abi::PgNode).cast(),
                        0x0020,
                        at as i16,
                        3,
                        ty as u32,
                        coll as u32,
                        op_code,
                        ca as usize as u64,
                    );
                })
            }?;
            no += 1;
        }
        fl = pg::bms_add_member(fl.cast(), i64::from(att[i]))?.cast();
    }
    unsafe { *count.cast::<c_int>() = no as i32 };
    let nfl = crate::plan::host::client::bitmap(fl.cast()).count();
    crate::plan::host::invoke::void_ptr_u32(
        sift_agg_star_set_key_filters as *mut sift_abi::PgNode,
        state,
        nfl,
    )?;
    let result = out;
    Ok(result)
}
pub fn scope_readable(
    plan: *mut sift_abi::PgNode,
    relation: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let sc = field_pointer(plan, FD_SCOPEPLAN_SCOPE);
    Ok(invoke::bool_ptr(
        field_pointer(sc, FD_SIFTSCOPEOPS_READABLE),
        relation,
    )?)
}
pub fn scope_readiness(
    plan: *mut sift_abi::PgNode,
    base: *mut sift_abi::PgNode,
    summary: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let sc = field_pointer(plan, FD_SCOPEPLAN_SCOPE);
    let dr = fd_ptr(sc, FD_SIFTSCOPEOPS_DERIVED_READINESS);
    let snap = unsafe {
        pg_try_call(|| {
            if ActiveSnapshotSet() {
                (GetActiveSnapshot()).cast::<sift_abi::PgNode>()
            } else {
                ptr::null_mut()
            }
        })
    }?;
    let result = if !dr.is_null() {
        invoke::u32_ptr_ptr_ptr(dr, base, summary, snap)?
    } else {
        invoke::u32_ptr_ptr(field_pointer(sc, FD_SIFTSCOPEOPS_READINESS), base, snap)?
    };
    Ok(result)
}
pub fn scope_count(
    plan: *mut sift_abi::PgNode,
    relation: *mut sift_abi::PgNode,
) -> Result<i64, SiftError> {
    let sc = field_pointer(plan, FD_SCOPEPLAN_SCOPE);
    Ok(invoke::int_ptr(field_pointer(sc, FD_SIFTSCOPEOPS_NSCOPES), relation)? as i64)
}
pub fn scope_flags(plan: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let sc = field_pointer(plan, FD_SCOPEPLAN_SCOPE);
    let result = u64::from(fd_get(sc, FD_SIFTSCOPEOPS_DERIVED_LAYOUT) != 0)
        | (u64::from(!fd_ptr(sc, FD_SIFTSCOPEOPS_DERIVED_READINESS).is_null()) << 1);
    Ok(result)
}
pub fn prune_fraction(
    store: *mut sift_abi::PgNode,
    quals: *mut sift_abi::PgNode,
    index_id: u64,
) -> Result<f64, SiftError> {
    let ops = store;
    let rp = if !ops.is_null() {
        fd_ptr(ops, FD_SIFTSTOREOPS_RANGE_PRUNE)
    } else {
        core::ptr::null_mut()
    };
    let result = if !rp.is_null() {
        f64::from_bits(invoke::f64_u32_ptr(rp, index_id, quals)?)
    } else {
        1.0
    };
    Ok(result)
}
pub fn preagg_flags(store: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let ops = store;
    let pa = if !ops.is_null() {
        fd_ptr(ops, FD_SIFTSTOREOPS_PREAGG)
    } else {
        core::ptr::null_mut()
    };
    let ans = fd_get(pa, FD_SIFTPREAGGOPS_ANSWERED);
    let jb = if !ops.is_null() {
        fd_ptr(ops, FD_SIFTSTOREOPS_JSONB)
    } else {
        core::ptr::null_mut()
    };
    let utl = fd_get(jb, FD_SIFTJSONBOPS_UNNEST_TWO_LEVEL);
    let result = if ans != 0 {
        1 | (u64::from(utl != 0) << 1)
    } else {
        0
    };
    Ok(result)
}
pub fn answer_fraction(
    store: *mut sift_abi::PgNode,
    spec: *mut sift_abi::PgNode,
    clauses: *mut sift_abi::PgList,
    index_id: u64,
) -> Result<f64, SiftError> {
    let ops = store;
    let pa = field_pointer(ops, FD_SIFTSTOREOPS_PREAGG);
    let result = f64::from_bits(invoke::f64_u32_bool_ptr_ptr(
        field_pointer(pa, FD_SIFTPREAGGOPS_ANSWERED),
        index_id,
        0,
        spec,
        clauses.cast(),
    )?);
    Ok(result)
}
pub fn json_flags(store: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let ops = store;
    let jb = if !ops.is_null() {
        fd_ptr(ops, FD_SIFTSTOREOPS_JSONB)
    } else {
        core::ptr::null_mut()
    };
    let result = if !jb.is_null() {
        let pc = fd_get(jb, FD_SIFTJSONBOPS_PATH_CASTS);
        let ic = fd_get(jb, FD_SIFTJSONBOPS_INT_CASTS);
        let ev = fd_get(jb, FD_SIFTJSONBOPS_EXACT_VALUES);
        u64::from(pc != 0) | (u64::from(ic != 0) << 1) | (u64::from(ev != 0) << 2)
    } else {
        0
    };
    Ok(result)
}
