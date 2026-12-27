#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::{copy_string, pack, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;

pub fn op_scope_part(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let sp = a.p[0];
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        14 => {
            let [sum, irel] = fd_batch(sp, [FD_SCOPEPLAN_SUMMARY, FD_SCOPEPLAN_IREL]);
            if sum != 0 {
                pg_leaf::index_close(u2p(sum), 0)?;
            }
            pg_leaf::relation_close(u2p(irel), 0)?;
        }
        15 => {
            let [sum, irel] = fd_batch(sp, [FD_SCOPEPLAN_SUMMARY, FD_SCOPEPLAN_IREL]);
            a.i[0] = if sum != 0 {
                1
            } else {
                pack!(ap, p = [sp, u2p(irel)], u[2] = [2]);
                op_e(1, 12, ap)?.i[0]
            };
        }
        16 => {
            let mut st = SiftStatus::Ok;
            let mut eb = SiftErrBuf::default();
            // SAFETY: the callback receives live node, context and error pointers.
            let hm = unsafe { holds_marker_walk(a.p[0], ptr::null_mut(), &mut st, &mut eb) };
            let im = is_marker(a.p[0])?;
            *a = SiftPbLeafArgs::default().with_u(&[u64::from(hm), u64::from(im)]);
        }
        17 => {
            let sp_addr = fd_addr(a.p[0], FD_AGGPLAN_SPEC);
            let mut mk = u2p(fd_get(sp_addr, FD_SIFTAGGSPEC_MARKER));
            if mk.is_null() {
                mk = pg_leaf::alloc_zero(64)?;
                fd_set(mk, FD_SIFTAGGMARKER_ORD, (-1i64) as u64);
                fd_set(sp_addr, FD_SIFTAGGSPEC_MARKER, p2u(mk));
            }
            if fd_get(mk, FD_SIFTAGGMARKER_WHY) == 0 {
                fd_set(mk, FD_SIFTAGGMARKER_WHY, p2u(a.p[1]));
            }
        }
        18 => {
            let [p, f] = [a.p[0], a.p[1]];
            read_fields!(
                p,
                ix = FD_AGGPLAN_INDEX,
                inf = FD_AGGPLAN_IN_FILTER,
                ops = FD_AGGPLAN_OPS,
                rl = FD_AGGPLAN_REL,
                rt = FD_AGGPLAN_ROOT,
                relid = FD_AGGPLAN_RELID
            );
            let rta = pg_leaf::planner_rte(u2p(rt), read::relopt_relid(rl))?;
            let rs = ix != 0
                && inf == 0
                && ops != 0
                && fd_get(u2p(ops), FD_SIFTSTOREOPS_SCOPE) != 0
                && fd_get(u2p(ops), FD_SIFTSTOREOPS_ZONE) != 0
                && (fd_get(rta, FD_RANGETBLENTRY_RELKIND) as u8) == b'r';
            let sp_addr = fd_addr(p, FD_AGGPLAN_SPEC);
            let mk = u2p(fd_get(sp_addr, FD_SIFTAGGSPEC_MARKER));
            let err_msg = |msg: &'static core::ffi::CStr| {
                SiftPbLeafArgs::default().with_p(&[msg.as_ptr().cast_mut().cast()])
            };
            if !rs {
                *a = err_msg(c"the scan reads no scope");
                return Ok(());
            }
            if a.u[1] == 0 {
                *a = err_msg(c"scope qual inside another expression");
                return Ok(());
            }
            if !mk.is_null() && (fd_get(mk, FD_SIFTAGGMARKER_ORD) as i64) >= 0 {
                if fd_get(mk, FD_SIFTAGGMARKER_LEFT) == 0 {
                    fd_set(
                        mk,
                        FD_SIFTAGGMARKER_LEFT,
                        p2u(c"second scope qual: a scan reads one scope".as_ptr().cast()),
                    );
                }
                *a = SiftPbLeafArgs::default();
                return Ok(());
            }
            let fargs = u2p(read::func_args(f as u64));
            let nth_s = |i| pg_leaf::ast_strip_relabel(u2p(list_ptr(fargs, i)));
            let (a0, a1, v, a3) = (nth_s(0), nth_s(1), nth_s(2), nth_s(3));
            let is_c = |n: *mut c_void| {
                !n.is_null() && node_tags(n, false).1 == 7 && read::const_isnull(n as u64) == 0
            };
            if !is_c(a0) || !is_c(a1) || !is_c(a3) {
                *a = err_msg(c"scope index, name or keys are not constants");
                return Ok(());
            }
            if (read::const_value(a0 as u64) & 0xFFFF_FFFF) != relid {
                *a = err_msg(c"scope index is not the scanned index");
                return Ok(());
            }
            if read::const_type(a3 as u64) == 1016 {
                let aa = pg_leaf::array_info(read::const_value(a3 as u64))?;
                if aa.has_nulls != 0 {
                    *a = err_msg(c"a scope key is NULL");
                    return Ok(());
                }
            }
            let mut col = 0i64;
            if !v.is_null()
                && node_tags(v, false).1 == 6
                && read::var_no(v as u64) == read::relopt_relid(rl)
                && read::var_levelsup(v as u64) == 0
            {
                let vatt = read::var_attno(v as u64) as i64;
                let [nc, ik] = fd_batch(
                    u2p(ix),
                    [FD_INDEXOPTINFO_NCOLUMNS, FD_INDEXOPTINFO_INDEXKEYS],
                );
                for i in 0..nc as i64 {
                    if arr_rw(u2p(ik), 4, i as u64, false, 1) as i64 == vatt {
                        col = i + 1;
                        break;
                    }
                }
            }
            if col == 0 {
                *a = err_msg(c"member key is not a column of the scanned index");
                return Ok(());
            }
            let io_a = pg_leaf::index_open(relid, 0)?;
            let ir = io_a;
            let sc_ops = fd_get(u2p(ops), FD_SIFTSTOREOPS_SCOPE);
            let mut ord = -1i64;
            if invoke::bool_ptr(u2p(fd_get(u2p(sc_ops), FD_SIFTSCOPEOPS_READABLE)), p2u(ir))? == 0 {
                ord = -2;
            } else {
                let ss = u2p(invoke::call!(sift_scope_specs, ptr_ptr, p2u(ir))?);
                let ta = pg_leaf::text_cstring(read::const_value(a1 as u64))?;
                let kn = unsafe { CStr::from_ptr(ta.cast()) }.to_bytes();
                let nsp = if ss.is_null() {
                    0
                } else {
                    fd_get(ss, FD_SIFTSCOPESPECS_N) as i64
                };
                for o in 0..nsp {
                    let s_o = u2p(arr_rw(
                        fd_addr(ss, FD_SIFTSCOPESPECS_S),
                        8,
                        o as u64,
                        false,
                        0,
                    ));
                    let sn = fd_get(s_o, FD_SIFTSCOPESPEC_KEY_NAME);
                    if sn != 0 && unsafe { CStr::from_ptr(u2p(sn).cast()) }.to_bytes() == kn {
                        let ly = pg_leaf::alloc_zero(crate::plan::host::client::struct_size(
                            SZ_SIFTSCOPELAYOUT,
                        ))?;
                        if invoke::scope_layout(sc_ops, p2u(ir), o as u64, p2u(ly))? != 0
                            && fd_get(ly, FD_SIFTSCOPELAYOUT_MEMBER_COL) as i64 == col
                        {
                            ord = o;
                        }
                        let _ = pg_leaf::free(ly)?;
                        break;
                    }
                }
            }
            pg_leaf::index_close(ir, 0)?;
            if ord < 0 {
                *a = err_msg(if ord == -2 {
                    c"the scope summary of the index is not current"
                } else {
                    c"no scope of that name is declared on the member key"
                });
            } else {
                let m = if mk.is_null() {
                    let nm = pg_leaf::alloc_zero(crate::plan::host::client::struct_size(
                        SZ_SIFTAGGMARKER,
                    ))?;
                    fd_set(sp_addr, FD_SIFTAGGSPEC_MARKER, p2u(nm));
                    nm
                } else {
                    mk
                };
                let ks_cp = pg_leaf::ast_copy(a3)?;
                fd_set_batch(
                    m,
                    [
                        (FD_SIFTAGGMARKER_ORD, ord as u64),
                        (FD_SIFTAGGMARKER_MEMBER_COL, col as u64),
                        (FD_SIFTAGGMARKER_KEYS, p2u(ks_cp)),
                    ],
                );
                a.u[0] = 1;
            }
        }
        19 => {
            read_fields!(
                a.p[0],
                ord = FD_SIFTAGGMARKER_ORD,
                mc = FD_SIFTAGGMARKER_MEMBER_COL,
                ks = FD_SIFTAGGMARKER_KEYS,
                why = FD_SIFTAGGMARKER_WHY,
                left = FD_SIFTAGGMARKER_LEFT
            );
            let l0 = pg_leaf::int_list(ord as i64)?;
            let l0 = pg_leaf::append_int(l0, mc as i64)?;
            let mk_s1 = |p: u64| -> Result<*mut c_void, SiftError> {
                if p == 0 {
                    return Ok(ptr::null_mut());
                }
                let s = pg_leaf::make_string(u2p(p), 1)?;
                Ok(pg_leaf::list1(s)?)
            };
            a.p[0] = pg_leaf::list5(
                l0,
                u2p(ks),
                mk_s1(why)?,
                mk_s1(left)?,
                core::ptr::null_mut(),
            )?;
        }
        20 => {
            let l = a.p[0];
            let m = pg_leaf::alloc_zero(64)?;
            let l0 = u2p(list_ptr(l, 0));
            let s_of = |idx: i64| -> u64 {
                let sub = u2p(list_ptr(l, idx));
                if sub.is_null() {
                    return 0;
                }
                inspect::string_value(u2p(list_ptr(sub, 0)))
            };
            fd_set_batch(
                m,
                [
                    (
                        FD_SIFTAGGMARKER_ORD,
                        crate::plan::host::client::list_int(l0, 0),
                    ),
                    (
                        FD_SIFTAGGMARKER_MEMBER_COL,
                        crate::plan::host::client::list_int(l0, 1),
                    ),
                    (FD_SIFTAGGMARKER_KEYS, list_ptr(l, 1)),
                    (FD_SIFTAGGMARKER_WHY, s_of(2)),
                ],
            );
            fd_set(m, FD_SIFTAGGMARKER_LEFT, s_of(3));
            a.p[0] = m;
        }
        21 => {
            ap.p = a.p;
            ap.i = a.i;
            let _ = op_e(1, 9, ap)?;
        }
        22 => {
            let [m, es] = [a.p[0], a.p[1]];
            if m.is_null() {
                return Ok(());
            }
            read_fields!(
                m,
                ord = FD_SIFTAGGMARKER_ORD,
                ks = FD_SIFTAGGMARKER_KEYS,
                qual = FD_SIFTAGGMARKER_QUAL,
                mems = FD_SIFTAGGMARKER_MEMBERS,
                us = FD_SIFTAGGMARKER_UNITS_SKIPPED,
                why = FD_SIFTAGGMARKER_WHY,
                left = FD_SIFTAGGMARKER_LEFT
            );
            let exp_txt = |k: &'static core::ffi::CStr, v: *mut c_void| -> Result<(), SiftError> {
                pg_leaf::explain_text(es, k.as_ptr().cast_mut().cast(), v)
            };
            let exp_int = |k: &'static core::ffi::CStr, v: i64| -> Result<(), SiftError> {
                pg_leaf::explain_integer(es, k.as_ptr().cast_mut().cast(), v)
            };
            if (ord as i64) >= 0 {
                let io_a = pg_leaf::index_open(a.u[1], 1)?;
                let ix = io_a;
                let mut rn = SiftApArgs::default();
                rn.u[0] = 6;
                rn.i[0] = 5;
                rn.u[2] = 27;
                rn.p[0] = ix;
                operations::scope_catalog(&mut rn)?;
                let ss = u2p(invoke::call!(sift_scope_specs, ptr_ptr, p2u(ix))?);
                let s_o = u2p(arr_rw(fd_addr(ss, FD_SIFTSCOPESPECS_S), 8, ord, false, 0));
                let rns = unsafe { CStr::from_ptr(u2p(rn.u[0]).cast()) }
                    .to_str()
                    .unwrap_or("");
                let kns =
                    unsafe { CStr::from_ptr(u2p(fd_get(s_o, FD_SIFTSCOPESPEC_KEY_NAME)).cast()) }
                        .to_str()
                        .unwrap_or("");
                let msg = format!("{rns} ({kns})\0");
                let mp = copy_string(msg.as_ptr().cast_mut().cast())?;
                exp_txt(c"Scope Index", mp)?;
                pg_leaf::index_close(ix, 1)?;
                let ck = invoke::call!(sift_agg_scope_const_keys, int_ptr, ks)? as i64;
                exp_int(c"Scope Key Count", ck)?;
                exp_txt(
                    c"Scope Row Matching",
                    c"Once per member".as_ptr().cast_mut().cast(),
                )?;
                if fd_get(es, FD_EXPLAINSTATE_ANALYZE) != 0 && qual != 0 {
                    exp_int(c"Scope Members", mems as i64)?;
                    exp_int(c"Scope Storage Units Skipped", us as i64)?;
                }
            }
            if (ord as i64) < 0 && why != 0 {
                exp_txt(c"Scope Fallback", u2p(why))?;
            }
            if left != 0 {
                exp_txt(c"Remaining Scope Filter", u2p(left))?;
            }
        }
        23 => {
            let br = pg_leaf::ast_strip_relabel(a.p[1]);
            let is_v = !br.is_null() && node_tags(br, false).1 == 6;
            let ic = if is_v {
                invoke::call!(sift_agg_scope_index_col, int_ptr_ptr, p2u(sp), p2u(br))? as i64
            } else {
                0
            };
            let pc =
                invoke::call!(sift_agg_scope_period_col, int_ptr_ptr, p2u(sp), p2u(a.p[1]))? as i64;
            *a = SiftPbLeafArgs::default()
                .with_u(&[u64::from(is_v)])
                .with_i(&[ic, pc]);
        }
        24 => fd_set(sp, FD_SCOPEPLAN_SPEC_MEMBER_ROLLUP, 1),
        25 => {
            let io_a = pg_leaf::index_open(a.u[1], 1)?;
            let buf = pg_leaf::alloc(192 * 8)?;
            let mut cnt = 0i64;
            let has_ss = collect_legs_buf(io_a, buf.cast(), &mut cnt)?;
            pg_leaf::index_close(io_a, 1)?;
            *a = SiftPbLeafArgs::default()
                .with_p(&[buf])
                .with_u(&[u64::from(has_ss)])
                .with_i(&[cnt]);
        }
        26 => {
            let ap = pg_leaf::has_subclass(a.u[1])?;
            a.u[0] = ap;
        }
        27 => {
            let rt = a.p[0];
            a.p[0] = ptr::null_mut();
            let ecs = u2p(fd_get(rt, FD_PLANNERINFO_EQ_CLASSES));
            let s2 = pg_leaf::bms_singleton(a.i[2])?;
            for i in 0..list_length(ecs) as i64 {
                let ms = u2p(fd_get(
                    u2p(list_ptr(ecs, i)),
                    FD_EQUIVALENCECLASS_EC_MEMBERS,
                ));
                let (mut ky, mut ot) = (ptr::null_mut(), ptr::null_mut());
                for j in 0..list_length(ms) as i64 {
                    let em = u2p(list_ptr(ms, j));
                    let [ex, er] = fd_batch(
                        em,
                        [FD_EQUIVALENCEMEMBER_EM_EXPR, FD_EQUIVALENCEMEMBER_EM_RELIDS],
                    );
                    let v = pg_leaf::ast_strip_relabel(u2p(ex));
                    if node_tags(v, false).1 == 6
                        && read::var_no(v as u64) == a.i[1] as u64
                        && read::var_attno(v as u64) as i64 == a.i[0]
                    {
                        ky = u2p(ex);
                    } else if crate::plan::host::client::bitmap(u2p(er))
                        .equals(crate::plan::host::client::bitmap(s2))
                        && node_tags(v, false).1 != 6
                    {
                        ot = u2p(ex);
                    }
                }
                if !ky.is_null() && !ot.is_null() {
                    let dk = u2p(invoke::call!(
                        sift_agg_deparse_planning,
                        ptr_ptr_ptr_bool,
                        p2u(rt),
                        p2u(ky),
                        1
                    )?);
                    let do_ = u2p(invoke::call!(
                        sift_agg_deparse_planning,
                        ptr_ptr_ptr_bool,
                        p2u(rt),
                        p2u(ot),
                        1
                    )?);
                    let s1 = unsafe { CStr::from_ptr(dk.cast()) }.to_str().unwrap_or("");
                    let s2s = unsafe { CStr::from_ptr(do_.cast()) }.to_str().unwrap_or("");
                    let msg = format!("({s1} = {s2s})\0");
                    a.p[0] = copy_string(msg.as_ptr().cast_mut().cast())?;
                    return Ok(());
                }
            }
        }
        28 => {
            let [ji, ab] = fd_batch(
                a.p[0],
                [FD_PLANNERINFO_JOIN_INFO_LIST, FD_PLANNERINFO_ALL_BASERELS],
            );
            *a = SiftPbLeafArgs::default().with_p(&[u2p(ji), u2p(ab)]);
        }
        29 => {
            let [sr, jt] = fd_batch(
                a.p[0],
                [
                    FD_SPECIALJOININFO_SYN_RIGHTHAND,
                    FD_SPECIALJOININFO_JOINTYPE,
                ],
            );
            *a = SiftPbLeafArgs::default().with_p(&[u2p(sr)]).with_u(&[jt]);
        }
        30 => {
            let ecs = u2p(fd_get(a.p[0], FD_PLANNERINFO_EQ_CLASSES));
            for i in 0..list_length(ecs) as i64 {
                let ec = u2p(list_ptr(ecs, i));
                read_fields!(
                    ec,
                    hc = FD_EQUIVALENCECLASS_EC_HAS_CONST,
                    hv = FD_EQUIVALENCECLASS_EC_HAS_VOLATILE,
                    ms = FD_EQUIVALENCECLASS_EC_MEMBERS
                );
                if hc != 0 || hv != 0 {
                    continue;
                }
                let (mut ky, mut ot) = (false, false);
                for j in 0..list_length(u2p(ms)) as i64 {
                    let v = pg_leaf::ast_strip_relabel(u2p(fd_get(
                        u2p(list_ptr(u2p(ms), j)),
                        FD_EQUIVALENCEMEMBER_EM_EXPR,
                    )));
                    if node_tags(v, false).1 == 6 && read::var_levelsup(v as u64) == 0 {
                        let [vn, va] = fd_batch(v, [FD_VAR_VARNO, FD_VAR_VARATTNO]);
                        ky |= vn == a.i[1] as u64 && va as i64 == a.i[0];
                        ot |= vn != a.i[1] as u64;
                    }
                }
                if ky && ot {
                    a.u[0] = 1;
                    return Ok(());
                }
            }
            a.u[0] = 0;
        }
        _ => {}
    }
    Ok(())
}
