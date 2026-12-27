#![allow(unused_imports)]

#[cfg(feature = "host-pg")]
pub mod tail;
use super::*;
use crate::plan::host::inlines::read_fields;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

#[derive(Default)]
pub(crate) struct RangeDimension {
    pub(crate) root: *mut c_void,
    pub(crate) dimension: *mut c_void,
    pub(crate) variable: *mut c_void,
    pub(crate) found: u64,
}
impl RangeDimension {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [dm, rn] = [a.dimension, a.variable];
        read_fields!(
            dm,
            rk = FD_RELOPTINFO_RTEKIND,
            sr = FD_RELOPTINFO_SUBROOT,
            bri = FD_RELOPTINFO_BASERESTRICTINFO
        );
        let [rn_no, rn_att] = fd_batch(rn, [FD_VAR_VARNO, FD_VAR_VARATTNO]);
        if rk == 1 && sr != 0 {
            let q = u2p(read::planner_parse(sr));
            read_fields!(
                q,
                ha = FD_QUERY_HASAGGS,
                hwf = FD_QUERY_HASWINDOWFUNCS,
                hts = FD_QUERY_HASTARGETSRFS,
                so = FD_QUERY_SETOPERATIONS,
                lc = FD_QUERY_LIMITCOUNT,
                jt = FD_QUERY_JOINTREE,
                tl = FD_QUERY_TARGETLIST,
                rt = FD_QUERY_RTABLE
            );
            if ha == 0
                && hwf == 0
                && hts == 0
                && so == 0
                && lc == 0
                && jt != 0
                && fd_get(u2p(jt), FD_FROMEXPR_QUALS) == 0
                && crate::plan::host::client::list_length(
                    u2p(fd_get(u2p(jt), FD_FROMEXPR_FROMLIST)).cast(),
                ) == 1
            {
                let mut te = ptr::null_mut();
                for i in 0..list_length(u2p(tl).cast()) as i64 {
                    let t = u2p(list_ptr(u2p(tl).cast(), i));
                    if read::tle_resno(t as u64) == rn_att && read::tle_resjunk(t as u64) == 0 {
                        te = t;
                    }
                }
                if !te.is_null() {
                    let (_, tg, _, _, v) = node_tags(u2p(read::tle_expr(te as u64)), true);
                    if tg == 6 && read::var_levelsup(v as u64) == 0 {
                        let [vn, va] = fd_batch(v, [FD_VAR_VARNO, FD_VAR_VARATTNO]);
                        let rte = u2p(list_ptr(u2p(rt).cast(), vn as i64 - 1));
                        let mut ls = ptr::null_mut();
                        if invoke::call!(
                            sift_agg_range_join_list_vals,
                            bool_ptr_ptr_int_bool_ptr,
                            sr,
                            p2u(rte),
                            va,
                            1,
                            p2u((&mut ls as *mut *mut c_void).cast())
                        )? != 0
                        {
                            *a = Self {
                                root: ls,
                                found: 1,
                                ..Default::default()
                            };
                            return Ok(());
                        }
                    }
                }
            }
        }
        if rk == 0 {
            for i in 0..list_length(u2p(bri).cast()) as i64 {
                let cl = u2p(fd_get(
                    u2p(list_ptr(u2p(bri).cast(), i)),
                    FD_RESTRICTINFO_CLAUSE,
                ));
                let tg = node_tags(cl, false).1;
                if tg == 9 {
                    read_fields!(
                        cl,
                        args = FD_OPEXPR_ARGS,
                        on = FD_OPEXPR_OPNO,
                        fnid = FD_OPEXPR_OPFUNCID
                    );
                    if list_length(u2p(args).cast()) == 2 {
                        let na = u2p(list_ptr(u2p(args).cast(), 0));
                        let nb = u2p(list_ptr(u2p(args).cast(), 1));
                        let (_, mut vt, _, _, mut v) = node_tags(na, true);
                        let mut c = if node_tags(nb, false).1 == 7 {
                            nb
                        } else {
                            ptr::null_mut()
                        };
                        let oa = pg_leaf::operator_info(on)?;
                        let eq = oa.restriction == 101; // F_EQSEL == 101
                        // F_RANGE_CONTAINED_BY == 3861, F_RANGE_CONTAINS == 3859
                        let mut sb = fnid == 3861;
                        if (vt != 6 || read::var_levelsup(v as u64) != 0)
                            && node_tags(na, false).1 == 7
                        {
                            let (_, vt2, _, _, v2) = node_tags(nb, true);
                            vt = vt2;
                            v = v2;
                            c = na;
                            sb = fnid == 3859;
                        }
                        if vt == 6
                            && read::var_levelsup(v as u64) == 0
                            && !c.is_null()
                            && read::var_no(v as u64) == rn_no
                            && read::var_attno(v as u64) == rn_att
                            && (eq || sb)
                        {
                            let ls = constant_list(c)?;
                            *a = Self {
                                root: ls,
                                found: 1,
                                ..Default::default()
                            };
                            return Ok(());
                        }
                    }
                } else if tg == 14 {
                    read_fields!(
                        cl,
                        args = FD_SCALARARRAYOPEXPR_ARGS,
                        on = FD_SCALARARRAYOPEXPR_OPNO,
                        uo = FD_SCALARARRAYOPEXPR_USEOR
                    );
                    if uo != 0 && list_length(u2p(args).cast()) == 2 {
                        let (_, vt, _, _, v) = node_tags(u2p(list_ptr(u2p(args).cast(), 0)), true);
                        let ar = u2p(list_ptr(u2p(args).cast(), 1));
                        let oa = pg_leaf::operator_info(on)?;
                        if vt == 6
                            && read::var_levelsup(v as u64) == 0
                            && read::var_no(v as u64) == rn_no
                            && read::var_attno(v as u64) == rn_att
                            && oa.restriction == 101
                            && node_tags(ar, false).1 == 7
                            && read::const_isnull(ar as u64) == 0
                        {
                            let aa = pg_leaf::array_info(read::const_value(ar as u64))?;
                            let et = aa.element;
                            let ti = pg_leaf::type_layout(et as u32)?;
                            let da = pg_leaf::array_values(
                                aa.array,
                                et,
                                ti.len,
                                ti.byval as i64,
                                ti.align as i64,
                            )?;
                            let mut ls = ptr::null_mut();
                            for j in 0..da.count as usize {
                                if unsafe { *da.nulls.cast::<bool>().add(j) } {
                                    continue;
                                }
                                let val = unsafe { *da.values.cast::<u64>().add(j) };
                                let c = pg_leaf::make_const(et, -1, 0, ti.len, val, 0, ti.byval)?;
                                ls = pg_leaf::append(ls, c)?;
                            }
                            *a = Self {
                                root: ls,
                                found: 1,
                                ..Default::default()
                            };
                            return Ok(());
                        }
                    }
                }
            }
        }
        a.found = 0;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct RangeVar {
    pub(crate) root: *mut c_void,
    pub(crate) variable: *mut c_void,
    pub(crate) matches: u64,
}
impl RangeVar {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [rn_no, rn_att] = fd_batch(a.variable, [FD_VAR_VARNO, FD_VAR_VARATTNO]);
        let ecs = u2p(fd_get(a.root, FD_PLANNERINFO_EQ_CLASSES));
        for i in 0..list_length(ecs.cast()) as i64 {
            let ec = u2p(list_ptr(ecs.cast(), i));
            read_fields!(
                ec,
                hc = FD_EQUIVALENCECLASS_EC_HAS_CONST,
                br = FD_EQUIVALENCECLASS_EC_BROKEN,
                ms = FD_EQUIVALENCECLASS_EC_MEMBERS
            );
            if hc == 0 || br != 0 {
                continue;
            }
            let (mut hr, mut c) = (false, ptr::null_mut());
            for j in 0..list_length(u2p(ms).cast()) as i64 {
                let em = u2p(list_ptr(u2p(ms).cast(), j));
                let [ex, ic] = fd_batch(
                    em,
                    [
                        FD_EQUIVALENCEMEMBER_EM_EXPR,
                        FD_EQUIVALENCEMEMBER_EM_IS_CONST,
                    ],
                );
                let (_, vt, _, _, v) = node_tags(u2p(ex), true);
                if vt == 6
                    && read::var_levelsup(v as u64) == 0
                    && read::var_no(v as u64) == rn_no
                    && read::var_attno(v as u64) == rn_att
                {
                    hr = true;
                } else if ic != 0 && node_tags(u2p(ex), false).1 == 7 {
                    c = u2p(ex);
                }
            }
            if hr && !c.is_null() {
                let ls = constant_list(c)?;
                *a = Self {
                    root: ls,
                    matches: 1,
                    ..Default::default()
                };
                return Ok(());
            }
        }
        a.matches = 0;

        Ok(())
    }
}

fn constant_list(value: *mut c_void) -> Result<*mut c_void, SiftError> {
    if read::const_isnull(value as u64) != 0 {
        Ok(ptr::null_mut())
    } else {
        pg_leaf::list1(value)
    }
}
